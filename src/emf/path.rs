//! Clean-room GDI Path Engine and analytical vector geometry builders
//! (cubic Bezier approximations of ellipses, rounded rectangles, arcs, chords,
//! pies, angle arcs, cardinal splines, plus flattening and widening).

use crate::emf::gdi::ArcDirection;
use crate::paint::PathCmd;
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// Cubic Bezier control-point factor for a 90° circular arc: `4 * (sqrt(2) - 1) / 3`.
const KAPPA_90: f64 = 0.552_284_749_830_793_6;

/// Default maximum path commands / vertices per path buffer (DoS guard).
pub const MAX_PATH_CMDS: usize = 262_144;

/// Mode for GDI elliptical arc primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArcMode {
    OpenArc,
    Chord,
    Pie,
}

/// Stateful GDI Path recorder (`BeginPath` .. `EndPath` / `AbortPath` / `CloseFigure` /
/// `FlattenPath` / `WidenPath` / `FillPath` / `StrokePath` / `StrokeAndFillPath` / `SelectClipPath`).
#[derive(Debug, Clone)]
pub struct PathEngine {
    active: bool,
    frozen: bool,
    cmds: Vec<PathCmd>,
    subpath_start: Option<(f64, f64)>,
    current_pos: (f64, f64),
    max_cmds: usize,
}

impl Default for PathEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PathEngine {
    pub fn new() -> Self {
        Self {
            active: false,
            frozen: false,
            cmds: Vec::new(),
            subpath_start: None,
            current_pos: (0.0, 0.0),
            max_cmds: MAX_PATH_CMDS,
        }
    }

    #[inline]
    pub fn is_active(&self) -> bool {
        self.active
    }

    #[inline]
    pub fn has_frozen(&self) -> bool {
        self.frozen && !self.cmds.is_empty()
    }

    pub fn begin_path(&mut self, current_pos: (f64, f64)) {
        self.active = true;
        self.frozen = false;
        self.cmds.clear();
        self.subpath_start = None;
        self.current_pos = current_pos;
    }

    pub fn end_path(&mut self) {
        if self.active {
            self.active = false;
            self.frozen = true;
        }
    }

    pub fn abort_path(&mut self) {
        self.active = false;
        self.frozen = false;
        self.cmds.clear();
        self.subpath_start = None;
    }

    pub fn push_cmd(&mut self, cmd: PathCmd) {
        if self.cmds.len() >= self.max_cmds {
            return;
        }
        match cmd {
            PathCmd::MoveTo { x, y } => {
                self.subpath_start = Some((x, y));
                self.current_pos = (x, y);
            }
            PathCmd::LineTo { x, y }
            | PathCmd::QuadTo { x, y, .. }
            | PathCmd::CurveTo { x, y, .. } => {
                self.current_pos = (x, y);
            }
            PathCmd::Close => {
                if let Some(start) = self.subpath_start {
                    self.current_pos = start;
                }
            }
        }
        self.cmds.push(cmd);
    }

    pub fn extend_cmds(&mut self, cmds: impl IntoIterator<Item = PathCmd>) {
        for c in cmds {
            if self.cmds.len() >= self.max_cmds {
                break;
            }
            self.push_cmd(c);
        }
    }

    pub fn move_to(&mut self, x: f64, y: f64) {
        self.push_cmd(PathCmd::MoveTo { x, y });
    }

    pub fn line_to(&mut self, x: f64, y: f64) {
        if self.subpath_start.is_none() {
            let (cx, cy) = self.current_pos;
            self.push_cmd(PathCmd::MoveTo { x: cx, y: cy });
        }
        self.push_cmd(PathCmd::LineTo { x, y });
    }

    pub fn curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x: f64, y: f64) {
        if self.subpath_start.is_none() {
            let (cx, cy) = self.current_pos;
            self.push_cmd(PathCmd::MoveTo { x: cx, y: cy });
        }
        self.push_cmd(PathCmd::CurveTo {
            x1,
            y1,
            x2,
            y2,
            x,
            y,
        });
    }

    pub fn close_figure(&mut self) -> Option<(f64, f64)> {
        self.push_cmd(PathCmd::Close);
        self.subpath_start
    }

    /// Flatten all cubic and quadratic Beziers in the frozen path into line segments.
    pub fn flatten_path(&mut self, tolerance: f64) {
        if !self.frozen || self.cmds.is_empty() {
            return;
        }
        let tol = tolerance.max(0.1);
        let flattened = flatten_path_cmds(&self.cmds, tol, self.max_cmds);
        self.cmds = flattened;
    }

    /// Approximate `WidenPath` by flattening and offsetting strokes into closed ribbons.
    pub fn widen_path(&mut self, stroke_width: f64) {
        if !self.frozen || self.cmds.is_empty() {
            return;
        }
        let half_w = (stroke_width * 0.5).max(0.25);
        let flat = flatten_path_cmds(&self.cmds, 0.5, self.max_cmds);
        let mut widened = Vec::new();
        let mut cur = (0.0, 0.0);
        let mut start = (0.0, 0.0);
        for cmd in flat {
            match cmd {
                PathCmd::MoveTo { x, y } => {
                    cur = (x, y);
                    start = (x, y);
                }
                PathCmd::LineTo { x, y } => {
                    append_segment_ribbon(&mut widened, cur, (x, y), half_w, self.max_cmds);
                    cur = (x, y);
                }
                PathCmd::Close => {
                    if (cur.0 - start.0).hypot(cur.1 - start.1) > 1e-6 {
                        append_segment_ribbon(&mut widened, cur, start, half_w, self.max_cmds);
                    }
                    cur = start;
                }
                _ => {}
            }
        }
        if !widened.is_empty() {
            self.cmds = widened;
        }
    }

    /// Consume and return the frozen path commands (discarding the path per GDI contract).
    pub fn take_frozen(&mut self) -> Option<Vec<PathCmd>> {
        if !self.frozen {
            return None;
        }
        self.frozen = false;
        self.subpath_start = None;
        let cmds = std::mem::take(&mut self.cmds);
        (!cmds.is_empty()).then_some(cmds)
    }

    /// Peek at the currently recorded or frozen commands (used for testing/inspection).
    pub fn commands(&self) -> &[PathCmd] {
        &self.cmds
    }
}

fn append_segment_ribbon(
    out: &mut Vec<PathCmd>,
    a: (f64, f64),
    b: (f64, f64),
    half_w: f64,
    max_cmds: usize,
) {
    if out.len() + 5 > max_cmds {
        return;
    }
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = dx.hypot(dy);
    if len < 1e-6 {
        return;
    }
    let nx = -dy / len * half_w;
    let ny = dx / len * half_w;
    out.push(PathCmd::MoveTo {
        x: a.0 + nx,
        y: a.1 + ny,
    });
    out.push(PathCmd::LineTo {
        x: b.0 + nx,
        y: b.1 + ny,
    });
    out.push(PathCmd::LineTo {
        x: b.0 - nx,
        y: b.1 - ny,
    });
    out.push(PathCmd::LineTo {
        x: a.0 - nx,
        y: a.1 - ny,
    });
    out.push(PathCmd::Close);
}

/// Flatten cubic and quadratic Bezier commands into `LineTo` segments via recursive subdivision.
pub fn flatten_path_cmds(cmds: &[PathCmd], tolerance: f64, max_cmds: usize) -> Vec<PathCmd> {
    let mut out = Vec::with_capacity(cmds.len());
    let mut cur = (0.0, 0.0);
    let mut start = (0.0, 0.0);
    for &cmd in cmds {
        if out.len() >= max_cmds {
            break;
        }
        match cmd {
            PathCmd::MoveTo { x, y } => {
                cur = (x, y);
                start = (x, y);
                out.push(cmd);
            }
            PathCmd::LineTo { x, y } => {
                cur = (x, y);
                out.push(cmd);
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                // Elevate quadratic to cubic
                let c1x = cur.0 + (2.0 / 3.0) * (x1 - cur.0);
                let c1y = cur.1 + (2.0 / 3.0) * (y1 - cur.1);
                let c2x = x + (2.0 / 3.0) * (x1 - x);
                let c2y = y + (2.0 / 3.0) * (y1 - y);
                flatten_cubic(
                    cur,
                    (c1x, c1y),
                    (c2x, c2y),
                    (x, y),
                    tolerance,
                    0,
                    &mut out,
                    max_cmds,
                );
                cur = (x, y);
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                flatten_cubic(
                    cur,
                    (x1, y1),
                    (x2, y2),
                    (x, y),
                    tolerance,
                    0,
                    &mut out,
                    max_cmds,
                );
                cur = (x, y);
            }
            PathCmd::Close => {
                cur = start;
                out.push(PathCmd::Close);
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn flatten_cubic(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    tol: f64,
    depth: u32,
    out: &mut Vec<PathCmd>,
    max_cmds: usize,
) {
    if out.len() >= max_cmds {
        return;
    }
    // Flatness test: max distance of control points from chord p0..p3
    let dx = p3.0 - p0.0;
    let dy = p3.1 - p0.1;
    let len_sq = dx * dx + dy * dy;
    let flat = if len_sq < 1e-12 {
        (p1.0 - p0.0)
            .hypot(p1.1 - p0.1)
            .max((p2.0 - p0.0).hypot(p2.1 - p0.1))
            <= tol
    } else {
        let d1 = ((p1.0 - p0.0) * dy - (p1.1 - p0.1) * dx).abs() / len_sq.sqrt();
        let d2 = ((p2.0 - p0.0) * dy - (p2.1 - p0.1) * dx).abs() / len_sq.sqrt();
        d1.max(d2) <= tol
    };
    if flat || depth >= 8 {
        out.push(PathCmd::LineTo { x: p3.0, y: p3.1 });
        return;
    }
    let m01 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let m12 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let m23 = ((p2.0 + p3.0) * 0.5, (p2.1 + p3.1) * 0.5);
    let m012 = ((m01.0 + m12.0) * 0.5, (m01.1 + m12.1) * 0.5);
    let m123 = ((m12.0 + m23.0) * 0.5, (m12.1 + m23.1) * 0.5);
    let mid = ((m012.0 + m123.0) * 0.5, (m012.1 + m123.1) * 0.5);
    flatten_cubic(p0, m01, m012, mid, tol, depth + 1, out, max_cmds);
    flatten_cubic(mid, m123, m23, p3, tol, depth + 1, out, max_cmds);
}

// ============================================================================
// Analytical Cubic Bezier Geometry Builders
// ============================================================================

/// Convert an axis-aligned rectangle into a closed path.
pub fn rect_to_path(x: f64, y: f64, w: f64, h: f64) -> Vec<PathCmd> {
    vec![
        PathCmd::MoveTo { x, y },
        PathCmd::LineTo { x: x + w, y },
        PathCmd::LineTo { x: x + w, y: y + h },
        PathCmd::LineTo { x, y: y + h },
        PathCmd::Close,
    ]
}

/// Convert an ellipse centered at `(cx, cy)` with radii `(rx, ry)` into 4 cubic Bezier segments.
pub fn ellipse_to_beziers(cx: f64, cy: f64, rx: f64, ry: f64) -> Vec<PathCmd> {
    let rx = rx.abs();
    let ry = ry.abs();
    let kx = rx * KAPPA_90;
    let ky = ry * KAPPA_90;
    vec![
        PathCmd::MoveTo { x: cx + rx, y: cy },
        PathCmd::CurveTo {
            x1: cx + rx,
            y1: cy + ky,
            x2: cx + kx,
            y2: cy + ry,
            x: cx,
            y: cy + ry,
        },
        PathCmd::CurveTo {
            x1: cx - kx,
            y1: cy + ry,
            x2: cx - rx,
            y2: cy + ky,
            x: cx - rx,
            y: cy,
        },
        PathCmd::CurveTo {
            x1: cx - rx,
            y1: cy - ky,
            x2: cx - kx,
            y2: cy - ry,
            x: cx,
            y: cy - ry,
        },
        PathCmd::CurveTo {
            x1: cx + kx,
            y1: cy - ry,
            x2: cx + rx,
            y2: cy - ky,
            x: cx + rx,
            y: cy,
        },
        PathCmd::Close,
    ]
}

/// Convert a rounded rectangle `(x, y, w, h)` with corner radii `(rx, ry)` into cubic Beziers.
/// Radii are clamped to `w / 2` and `h / 2` per GDI `RoundRect` specification.
pub fn round_rect_to_beziers(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> Vec<PathCmd> {
    let w = w.abs();
    let h = h.abs();
    let rx = rx.abs().min(w * 0.5);
    let ry = ry.abs().min(h * 0.5);
    if rx < 1e-6 || ry < 1e-6 {
        return rect_to_path(x, y, w, h);
    }
    let kx = rx * (1.0 - KAPPA_90);
    let ky = ry * (1.0 - KAPPA_90);
    let x1 = x + w;
    let y1 = y + h;
    vec![
        PathCmd::MoveTo { x: x + rx, y },
        PathCmd::LineTo { x: x1 - rx, y },
        PathCmd::CurveTo {
            x1: x1 - kx,
            y1: y,
            x2: x1,
            y2: y + ky,
            x: x1,
            y: y + ry,
        },
        PathCmd::LineTo { x: x1, y: y1 - ry },
        PathCmd::CurveTo {
            x1,
            y1: y1 - ky,
            x2: x1 - kx,
            y2: y1,
            x: x1 - rx,
            y: y1,
        },
        PathCmd::LineTo { x: x + rx, y: y1 },
        PathCmd::CurveTo {
            x1: x + kx,
            y1,
            x2: x,
            y2: y1 - ky,
            x,
            y: y1 - ry,
        },
        PathCmd::LineTo { x, y: y + ry },
        PathCmd::CurveTo {
            x1: x,
            y1: y + ky,
            x2: x + kx,
            y2: y,
            x: x + rx,
            y,
        },
        PathCmd::Close,
    ]
}

/// Convert an elliptical arc `(cx, cy, rx, ry)` starting at `start_rad` sweeping by `sweep_rad`
/// (standard math angle where `x = cx + rx * cos(t)`, `y = cy + ry * sin(t)`) into cubic Beziers,
/// splitting into segments of at most 90°.
pub fn arc_to_beziers(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_rad: f64,
    sweep_rad: f64,
    emit_move_to: bool,
) -> Vec<PathCmd> {
    let rx = rx.abs();
    let ry = ry.abs();
    if rx < 1e-9 || ry < 1e-9 || !start_rad.is_finite() || !sweep_rad.is_finite() {
        return Vec::new();
    }
    let clamped_sweep = sweep_rad.clamp(-TAU, TAU);
    let segments = ((clamped_sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
    let step = clamped_sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (step / 4.0).tan();

    let mut cmds = Vec::with_capacity(segments + 1);
    let sx = cx + rx * start_rad.cos();
    let sy = cy + ry * start_rad.sin();
    if emit_move_to {
        cmds.push(PathCmd::MoveTo { x: sx, y: sy });
    } else {
        cmds.push(PathCmd::LineTo { x: sx, y: sy });
    }

    for i in 0..segments {
        let t0 = start_rad + step * (i as f64);
        let t1 = t0 + step;
        let (s0, c0) = t0.sin_cos();
        let (s1, c1) = t1.sin_cos();

        let p0x = cx + rx * c0;
        let p0y = cy + ry * s0;
        let p3x = cx + rx * c1;
        let p3y = cy + ry * s1;

        let c1x = p0x - alpha * rx * s0;
        let c1y = p0y + alpha * ry * c0;
        let c2x = p3x + alpha * rx * s1;
        let c2y = p3y - alpha * ry * c1;

        cmds.push(PathCmd::CurveTo {
            x1: c1x,
            y1: c1y,
            x2: c2x,
            y2: c2y,
            x: p3x,
            y: p3y,
        });
    }
    cmds
}

/// Build a GDI `Arc`, `ArcTo`, `Chord`, or `Pie` path in output screen coordinates (+Y down).
///
/// In screen coordinates (+Y down), GDI `AD_COUNTERCLOCKWISE` sweeps in the decreasing-angle
/// direction (`sweep < 0`), while `AD_CLOCKWISE` sweeps in the increasing-angle direction
/// (`sweep > 0`).
#[allow(clippy::too_many_arguments)]
pub fn gdi_arc_path(
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    start_pt: (f64, f64),
    end_pt: (f64, f64),
    dir: ArcDirection,
    mode: ArcMode,
    connect_from_current: bool,
) -> (Vec<PathCmd>, (f64, f64)) {
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let rx = (x1 - x0).abs() * 0.5;
    let ry = (y1 - y0).abs() * 0.5;
    if rx < 1e-9 || ry < 1e-9 {
        return (Vec::new(), end_pt);
    }

    // Parametric angle on the ellipse for each radial ray
    let a_start = ((start_pt.1 - cy) / ry).atan2((start_pt.0 - cx) / rx);
    let a_end = ((end_pt.1 - cy) / ry).atan2((end_pt.0 - cx) / rx);

    let sweep = match dir {
        ArcDirection::CounterClockwise => {
            // In +Y-down coordinates, visual CCW decreases atan2 angle
            let mut d = a_end - a_start;
            while d > 0.0 {
                d -= TAU;
            }
            if d.abs() < 1e-6 { -TAU } else { d }
        }
        ArcDirection::Clockwise => {
            // In +Y-down coordinates, visual CW increases atan2 angle
            let mut d = a_end - a_start;
            while d < 0.0 {
                d += TAU;
            }
            if d.abs() < 1e-6 { TAU } else { d }
        }
    };

    let mut cmds = Vec::new();
    match mode {
        ArcMode::OpenArc => {
            cmds.extend(arc_to_beziers(
                cx,
                cy,
                rx,
                ry,
                a_start,
                sweep,
                !connect_from_current,
            ));
        }
        ArcMode::Chord => {
            cmds.extend(arc_to_beziers(cx, cy, rx, ry, a_start, sweep, true));
            cmds.push(PathCmd::Close);
        }
        ArcMode::Pie => {
            cmds.push(PathCmd::MoveTo { x: cx, y: cy });
            cmds.extend(arc_to_beziers(cx, cy, rx, ry, a_start, sweep, false));
            cmds.push(PathCmd::Close);
        }
    }

    let final_angle = a_start + sweep;
    let final_pt = (cx + rx * final_angle.cos(), cy + ry * final_angle.sin());
    (cmds, final_pt)
}

/// Build an `EMR_ANGLEARC` path: line from current position to start of circular arc, then sweep.
/// GDI `eStartAngle` and `eSweepAngle` are counter-clockwise in degrees from +X axis.
pub fn angle_arc_path(
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_deg_ccw: f64,
    sweep_deg_ccw: f64,
) -> (Vec<PathCmd>, (f64, f64)) {
    // Convert GDI CCW degrees to screen (+Y down) radians
    let start_rad = -start_deg_ccw.to_radians();
    let sweep_rad = -sweep_deg_ccw.to_radians();
    let cmds = arc_to_beziers(cx, cy, rx, ry, start_rad, sweep_rad, false);
    let end_rad = start_rad + sweep_rad;
    let end_pt = (cx + rx.abs() * end_rad.cos(), cy + ry.abs() * end_rad.sin());
    (cmds, end_pt)
}

/// Convert a GDI+ / EMF+ cardinal spline into cubic Bezier segments.
pub fn cardinal_spline_to_beziers(pts: &[(f64, f64)], tension: f64, closed: bool) -> Vec<PathCmd> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let t = tension.clamp(0.0, 5.0);
    let n = pts.len();
    let mut cmds = Vec::with_capacity(n + 2);
    cmds.push(PathCmd::MoveTo {
        x: pts[0].0,
        y: pts[0].1,
    });
    if n == 2 {
        cmds.push(PathCmd::LineTo {
            x: pts[1].0,
            y: pts[1].1,
        });
        if closed {
            cmds.push(PathCmd::Close);
        }
        return cmds;
    }

    let seg_count = if closed { n } else { n - 1 };
    let factor = t / 3.0;
    for i in 0..seg_count {
        let p0 = if i == 0 {
            if closed { pts[n - 1] } else { pts[0] }
        } else {
            pts[i - 1]
        };
        let p1 = pts[i];
        let p2 = pts[(i + 1) % n];
        let p3 = if i + 2 < n {
            pts[i + 2]
        } else if closed {
            pts[(i + 2) % n]
        } else {
            pts[n - 1]
        };

        let c1x = p1.0 + (p2.0 - p0.0) * factor;
        let c1y = p1.1 + (p2.1 - p0.1) * factor;
        let c2x = p2.0 - (p3.0 - p1.0) * factor;
        let c2y = p2.1 - (p3.1 - p1.1) * factor;

        cmds.push(PathCmd::CurveTo {
            x1: c1x,
            y1: c1y,
            x2: c2x,
            y2: c2y,
            x: p2.0,
            y: p2.1,
        });
    }
    if closed {
        cmds.push(PathCmd::Close);
    }
    cmds
}

/// Normalize angle in radians into `[0, 2*PI)`.
#[inline]
pub fn normalize_rad(rad: f64) -> f64 {
    let m = rad % TAU;
    if m < 0.0 { m + TAU } else { m }
}

/// Helper constant re-export for degree conversions.
#[inline]
pub fn deg_to_rad(deg: f64) -> f64 {
    deg * PI / 180.0
}

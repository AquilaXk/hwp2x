//! Rich vector path, paint brush, stroke, text decoration, annotation, and command primitives
//! for the Paint IR v2 scene graph.

use crate::model::BorderLineKind;
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::text_source::TextSourceId;
use crate::paint::tree::{BlendMode, ClipShape, Transform2D};
use crate::paint::{HatchStyle, PathCmd};
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::fmt::Write as _;

/// Cubic Bezier approximation constant for a 90-degree circular arc: `(4/3) * (sqrt(2) - 1)`.
const KAPPA_90: f64 = 0.552_284_749_830_793_6;

/// Maximum recursion depth for adaptive Bezier flattening to guarantee termination.
const MAX_FLATTEN_DEPTH: usize = 16;

/// 8-bit sRGB color with alpha channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl PaintColor {
    pub const TRANSPARENT: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 0,
    };
    pub const BLACK: Self = Self {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    pub const WHITE: Self = Self {
        r: 255,
        g: 255,
        b: 255,
        a: 255,
    };

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }

    pub const fn to_color_ref(self) -> ColorRef {
        ColorRef::rgb(self.r, self.g, self.b)
    }

    pub fn alpha_f32(self) -> f32 {
        self.a as f32 / 255.0
    }

    /// Return a lightened color blended toward white by `factor` in `[0.0, 1.0]`.
    pub fn lighten(self, factor: f32) -> Self {
        let t = factor.clamp(0.0, 1.0);
        let mix = |c: u8| -> u8 {
            ((c as f32) + (255.0 - c as f32) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Self {
            r: mix(self.r),
            g: mix(self.g),
            b: mix(self.b),
            a: self.a,
        }
    }

    /// Return a darkened color blended toward black by `factor` in `[0.0, 1.0]`.
    pub fn darken(self, factor: f32) -> Self {
        let t = 1.0 - factor.clamp(0.0, 1.0);
        let mix = |c: u8| -> u8 { ((c as f32) * t).round().clamp(0.0, 255.0) as u8 };
        Self {
            r: mix(self.r),
            g: mix(self.g),
            b: mix(self.b),
            a: self.a,
        }
    }

    /// Linearly interpolate between two colors (`t` clamped to `[0.0, 1.0]`).
    pub fn lerp(self, other: Self, t: f64) -> Self {
        let k = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| -> u8 {
            ((a as f64) + ((b as f64) - (a as f64)) * k)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
            a: mix(self.a, other.a),
        }
    }

    /// Format as `#RRGGBB` (uppercase hex).
    pub fn to_hex_rgb(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }

    /// Format as CSS `rgba(r,g,b,a)` or `#RRGGBB` when opaque.
    pub fn to_css(self) -> String {
        if self.a == 255 {
            self.to_hex_rgb()
        } else {
            format!(
                "rgba({},{},{},{:.4})",
                self.r,
                self.g,
                self.b,
                self.a as f64 / 255.0
            )
        }
    }
}

impl From<ColorRef> for PaintColor {
    fn from(c: ColorRef) -> Self {
        Self::rgb(c.r, c.g, c.b)
    }
}

impl From<PaintColor> for ColorRef {
    fn from(c: PaintColor) -> Self {
        c.to_color_ref()
    }
}

/// Fill winding rule for paths and clip regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Vector path verb primitive.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "v", rename_all = "camelCase")]
pub enum PathVerb {
    MoveTo {
        x: f64,
        y: f64,
    },
    LineTo {
        x: f64,
        y: f64,
    },
    QuadTo {
        x1: f64,
        y1: f64,
        x: f64,
        y: f64,
    },
    CubicTo {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        x: f64,
        y: f64,
    },
    Close,
}

impl PathVerb {
    pub fn is_finite(&self) -> bool {
        match *self {
            Self::MoveTo { x, y } | Self::LineTo { x, y } => x.is_finite() && y.is_finite(),
            Self::QuadTo { x1, y1, x, y } => {
                x1.is_finite() && y1.is_finite() && x.is_finite() && y.is_finite()
            }
            Self::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                x1.is_finite()
                    && y1.is_finite()
                    && x2.is_finite()
                    && y2.is_finite()
                    && x.is_finite()
                    && y.is_finite()
            }
            Self::Close => true,
        }
    }
}

impl From<PathCmd> for PathVerb {
    fn from(cmd: PathCmd) -> Self {
        match cmd {
            PathCmd::MoveTo { x, y } => Self::MoveTo { x, y },
            PathCmd::LineTo { x, y } => Self::LineTo { x, y },
            PathCmd::QuadTo { x1, y1, x, y } => Self::QuadTo { x1, y1, x, y },
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => Self::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            },
            PathCmd::Close => Self::Close,
        }
    }
}

impl From<PathVerb> for PathCmd {
    fn from(verb: PathVerb) -> Self {
        match verb {
            PathVerb::MoveTo { x, y } => Self::MoveTo { x, y },
            PathVerb::LineTo { x, y } => Self::LineTo { x, y },
            PathVerb::QuadTo { x1, y1, x, y } => Self::QuadTo { x1, y1, x, y },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => Self::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            },
            PathVerb::Close => Self::Close,
        }
    }
}

/// Closure mode for elliptical arc construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ArcMode {
    #[default]
    Open,
    Pie,
    Chord,
}

/// Deterministic vector path with analytical builders, exact bounding box, SVG serializer,
/// and adaptive de Casteljau Bezier flattening.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VectorPath {
    pub verbs: Vec<PathVerb>,
}

impl VectorPath {
    pub fn new() -> Self {
        Self { verbs: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            verbs: Vec::with_capacity(cap),
        }
    }

    pub fn from_verbs(verbs: Vec<PathVerb>) -> Self {
        Self { verbs }
    }

    #[allow(dead_code)]
    pub(crate) fn from_path_cmds(cmds: &[PathCmd]) -> Self {
        Self {
            verbs: cmds.iter().copied().map(PathVerb::from).collect(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn to_path_cmds(&self) -> Vec<PathCmd> {
        self.verbs.iter().copied().map(PathCmd::from).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    pub fn len(&self) -> usize {
        self.verbs.len()
    }

    pub fn is_finite(&self) -> bool {
        self.verbs.iter().all(PathVerb::is_finite)
    }

    pub fn move_to(&mut self, x: f64, y: f64) -> &mut Self {
        self.verbs.push(PathVerb::MoveTo { x, y });
        self
    }

    pub fn line_to(&mut self, x: f64, y: f64) -> &mut Self {
        self.verbs.push(PathVerb::LineTo { x, y });
        self
    }

    pub fn quad_to(&mut self, x1: f64, y1: f64, x: f64, y: f64) -> &mut Self {
        self.verbs.push(PathVerb::QuadTo { x1, y1, x, y });
        self
    }

    pub fn cubic_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x: f64, y: f64) -> &mut Self {
        self.verbs.push(PathVerb::CubicTo {
            x1,
            y1,
            x2,
            y2,
            x,
            y,
        });
        self
    }

    pub fn close(&mut self) -> &mut Self {
        self.verbs.push(PathVerb::Close);
        self
    }

    /// Build a closed axis-aligned rectangle path.
    pub fn from_rect(x: f64, y: f64, width: f64, height: f64) -> Self {
        let mut p = Self::with_capacity(5);
        if width < 0.0 || height < 0.0 || !x.is_finite() || !y.is_finite() {
            return p;
        }
        p.move_to(x, y)
            .line_to(x + width, y)
            .line_to(x + width, y + height)
            .line_to(x, y + height)
            .close();
        p
    }

    /// Build a closed rounded rectangle using cubic Bezier quarter-ellipses at all four corners.
    pub fn from_rounded_rect(x: f64, y: f64, width: f64, height: f64, rx: f64, ry: f64) -> Self {
        if width <= 0.0 || height <= 0.0 || !x.is_finite() || !y.is_finite() {
            return Self::from_rect(x, y, width, height);
        }
        let rx = rx.max(0.0).min(width * 0.5);
        let ry = ry.max(0.0).min(height * 0.5);
        if rx <= 1e-9 || ry <= 1e-9 {
            return Self::from_rect(x, y, width, height);
        }
        let kx = rx * KAPPA_90;
        let ky = ry * KAPPA_90;
        let x2 = x + width;
        let y2 = y + height;

        let mut p = Self::with_capacity(10);
        p.move_to(x + rx, y)
            .line_to(x2 - rx, y)
            .cubic_to(x2 - rx + kx, y, x2, y + ry - ky, x2, y + ry)
            .line_to(x2, y2 - ry)
            .cubic_to(x2, y2 - ry + ky, x2 - rx + kx, y2, x2 - rx, y2)
            .line_to(x + rx, y2)
            .cubic_to(x + rx - kx, y2, x, y2 - ry + ky, x, y2 - ry)
            .line_to(x, y + ry)
            .cubic_to(x, y + ry - ky, x + rx - kx, y, x + rx, y)
            .close();
        p
    }

    /// Build a closed axis-aligned ellipse centered at `(cx, cy)` with radii `(rx, ry)`.
    pub fn from_ellipse(cx: f64, cy: f64, rx: f64, ry: f64) -> Self {
        let mut p = Self::with_capacity(6);
        if rx <= 0.0
            || ry <= 0.0
            || !cx.is_finite()
            || !cy.is_finite()
            || !rx.is_finite()
            || !ry.is_finite()
        {
            return p;
        }
        let kx = rx * KAPPA_90;
        let ky = ry * KAPPA_90;
        p.move_to(cx + rx, cy)
            .cubic_to(cx + rx, cy + ky, cx + kx, cy + ry, cx, cy + ry)
            .cubic_to(cx - kx, cy + ry, cx - rx, cy + ky, cx - rx, cy)
            .cubic_to(cx - rx, cy - ky, cx - kx, cy - ry, cx, cy - ry)
            .cubic_to(cx + kx, cy - ry, cx + rx, cy - ky, cx + rx, cy)
            .close();
        p
    }

    /// Build an analytical elliptical arc split into <= 90-degree cubic Bezier segments.
    ///
    /// Angles are in radians (0 = +X axis, increasing clockwise in screen Y-down coordinates).
    pub fn from_arc(
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        start_angle_rad: f64,
        sweep_angle_rad: f64,
        mode: ArcMode,
    ) -> Self {
        let mut p = Self::new();
        if rx <= 0.0
            || ry <= 0.0
            || sweep_angle_rad.abs() <= 1e-12
            || !cx.is_finite()
            || !cy.is_finite()
            || !rx.is_finite()
            || !ry.is_finite()
            || !start_angle_rad.is_finite()
            || !sweep_angle_rad.is_finite()
        {
            return p;
        }

        let sweep = sweep_angle_rad.clamp(-TAU, TAU);
        let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 4);
        let delta = sweep / (segments as f64);
        // Optimal cubic Bezier tangent scale for arc angle `delta`: `(4/3) * tan(delta / 4)`.
        let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

        let sx = cx + rx * start_angle_rad.cos();
        let sy = cy + ry * start_angle_rad.sin();

        match mode {
            ArcMode::Pie => {
                p.move_to(cx, cy).line_to(sx, sy);
            }
            ArcMode::Open | ArcMode::Chord => {
                p.move_to(sx, sy);
            }
        }

        for i in 0..segments {
            let a0 = start_angle_rad + delta * (i as f64);
            let a1 = a0 + delta;
            let (s0, c0) = a0.sin_cos();
            let (s1, c1) = a1.sin_cos();

            let p0x = cx + rx * c0;
            let p0y = cy + ry * s0;
            let p3x = cx + rx * c1;
            let p3y = cy + ry * s1;

            let c1x = p0x - alpha * rx * s0;
            let c1y = p0y + alpha * ry * c0;
            let c2x = p3x + alpha * rx * s1;
            let c2y = p3y - alpha * ry * c1;

            p.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
        }

        match mode {
            ArcMode::Pie | ArcMode::Chord => {
                p.close();
            }
            ArcMode::Open => {}
        }
        p
    }

    /// Build a polyline or closed polygon path from vertices.
    pub fn from_polygon(points: &[(f64, f64)], closed: bool) -> Self {
        let mut p = Self::with_capacity(points.len() + usize::from(closed));
        if let Some(&(x0, y0)) = points.first() {
            p.move_to(x0, y0);
            for &(x, y) in &points[1..] {
                p.line_to(x, y);
            }
            if closed {
                p.close();
            }
        }
        p
    }

    /// Build a smooth sinusoidal wave curve along the segment `(x1, y1) -> (x2, y2)` using
    /// cubic Bezier half-waves, matching Hancom `Wave` and `DoubleWave` border geometry.
    pub fn from_wave_line(
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        amplitude: f64,
        wavelength: f64,
    ) -> Self {
        let mut p = Self::new();
        if !x1.is_finite()
            || !y1.is_finite()
            || !x2.is_finite()
            || !y2.is_finite()
            || !amplitude.is_finite()
            || !wavelength.is_finite()
        {
            return p;
        }
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = dx.hypot(dy);
        if len <= 1e-9 {
            return p;
        }

        let wl = wavelength.abs().max(1.0);
        let amp = amplitude.abs();
        if amp <= 1e-9 {
            p.move_to(x1, y1).line_to(x2, y2);
            return p;
        }

        // Unit tangent (tx, ty) and unit normal (nx, ny).
        let tx = dx / len;
        let ty = dy / len;
        let nx = -ty;
        let ny = tx;

        let half_wl = wl * 0.5;
        let half_waves = ((len / half_wl).round().max(1.0)) as usize;
        let step = len / (half_waves as f64);
        // For a half-sine arch approximated by a single symmetric cubic Bezier,
        // placing control points at 1/3 and 2/3 along the chord with normal offset
        // `4/3 * amplitude` achieves peak height = `amplitude` at t = 0.5.
        let ctrl_amp = amp * (4.0 / 3.0);

        p.move_to(x1, y1);
        for i in 0..half_waves {
            let s0 = (i as f64) * step;
            let s1 = ((i + 1) as f64) * step;
            let sign = if i % 2 == 0 { 1.0 } else { -1.0 };

            let c1_s = s0 + step / 3.0;
            let c2_s = s0 + step * (2.0 / 3.0);

            let c1x = x1 + tx * c1_s + nx * (sign * ctrl_amp);
            let c1y = y1 + ty * c1_s + ny * (sign * ctrl_amp);
            let c2x = x1 + tx * c2_s + nx * (sign * ctrl_amp);
            let c2y = y1 + ty * c2_s + ny * (sign * ctrl_amp);
            let ex = x1 + tx * s1;
            let ey = y1 + ty * s1;

            p.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
        }
        p
    }

    /// Return a new path with every point transformed by `m`.
    pub fn transform(&self, m: &Transform2D) -> Self {
        let verbs = self
            .verbs
            .iter()
            .map(|&v| match v {
                PathVerb::MoveTo { x, y } => {
                    let (nx, ny) = m.transform_point(x, y);
                    PathVerb::MoveTo { x: nx, y: ny }
                }
                PathVerb::LineTo { x, y } => {
                    let (nx, ny) = m.transform_point(x, y);
                    PathVerb::LineTo { x: nx, y: ny }
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    let (nx1, ny1) = m.transform_point(x1, y1);
                    let (nx, ny) = m.transform_point(x, y);
                    PathVerb::QuadTo {
                        x1: nx1,
                        y1: ny1,
                        x: nx,
                        y: ny,
                    }
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let (nx1, ny1) = m.transform_point(x1, y1);
                    let (nx2, ny2) = m.transform_point(x2, y2);
                    let (nx, ny) = m.transform_point(x, y);
                    PathVerb::CubicTo {
                        x1: nx1,
                        y1: ny1,
                        x2: nx2,
                        y2: ny2,
                        x: nx,
                        y: ny,
                    }
                }
                PathVerb::Close => PathVerb::Close,
            })
            .collect();
        Self { verbs }
    }

    /// Compute tight axis-aligned bounding box including exact analytical Bezier extrema.
    pub fn bounding_box(&self) -> Option<RectPx> {
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut has_point = false;

        let mut cur_x = 0.0;
        let mut cur_y = 0.0;
        let mut start_x = 0.0;
        let mut start_y = 0.0;

        let mut include = |x: f64, y: f64| {
            if x.is_finite() && y.is_finite() {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                has_point = true;
            }
        };

        for &verb in &self.verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    include(x, y);
                    cur_x = x;
                    cur_y = y;
                    start_x = x;
                    start_y = y;
                }
                PathVerb::LineTo { x, y } => {
                    include(cur_x, cur_y);
                    include(x, y);
                    cur_x = x;
                    cur_y = y;
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    include(cur_x, cur_y);
                    include(x, y);
                    for t in quad_extrema_t(cur_x, x1, x) {
                        include(eval_quad(cur_x, x1, x, t), eval_quad(cur_y, y1, y, t));
                    }
                    for t in quad_extrema_t(cur_y, y1, y) {
                        include(eval_quad(cur_x, x1, x, t), eval_quad(cur_y, y1, y, t));
                    }
                    cur_x = x;
                    cur_y = y;
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    include(cur_x, cur_y);
                    include(x, y);
                    for t in cubic_extrema_t(cur_x, x1, x2, x) {
                        include(
                            eval_cubic(cur_x, x1, x2, x, t),
                            eval_cubic(cur_y, y1, y2, y, t),
                        );
                    }
                    for t in cubic_extrema_t(cur_y, y1, y2, y) {
                        include(
                            eval_cubic(cur_x, x1, x2, x, t),
                            eval_cubic(cur_y, y1, y2, y, t),
                        );
                    }
                    cur_x = x;
                    cur_y = y;
                }
                PathVerb::Close => {
                    cur_x = start_x;
                    cur_y = start_y;
                }
            }
        }

        if has_point {
            Some(crate::paint::rect_px(
                min_x,
                min_y,
                (max_x - min_x).max(0.0),
                (max_y - min_y).max(0.0),
            ))
        } else {
            None
        }
    }

    /// Serialize path to deterministic SVG `d` attribute syntax (no `-0.0`, no `NaN`/`Inf`).
    pub fn to_svg_path_d(&self) -> String {
        let mut out = String::new();
        for (idx, &verb) in self.verbs.iter().enumerate() {
            if idx > 0 && !out.is_empty() {
                out.push(' ');
            }
            match verb {
                PathVerb::MoveTo { x, y } => {
                    let _ = write!(out, "M{} {}", fmt_svg_num(x), fmt_svg_num(y));
                }
                PathVerb::LineTo { x, y } => {
                    let _ = write!(out, "L{} {}", fmt_svg_num(x), fmt_svg_num(y));
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    let _ = write!(
                        out,
                        "Q{} {} {} {}",
                        fmt_svg_num(x1),
                        fmt_svg_num(y1),
                        fmt_svg_num(x),
                        fmt_svg_num(y)
                    );
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    let _ = write!(
                        out,
                        "C{} {} {} {} {} {}",
                        fmt_svg_num(x1),
                        fmt_svg_num(y1),
                        fmt_svg_num(x2),
                        fmt_svg_num(y2),
                        fmt_svg_num(x),
                        fmt_svg_num(y)
                    );
                }
                PathVerb::Close => {
                    out.push('Z');
                }
            }
        }
        out
    }

    /// Flatten all quadratic and cubic Bezier curves into polyline contours with maximum
    /// chord deviation `<= tolerance`.
    pub fn flatten(&self, tolerance: f64) -> Vec<Vec<(f64, f64)>> {
        let tol = if tolerance.is_finite() && tolerance > 1e-6 {
            tolerance
        } else {
            0.25
        };
        let tol_sq = tol * tol;

        let mut contours: Vec<Vec<(f64, f64)>> = Vec::new();
        let mut current: Vec<(f64, f64)> = Vec::new();
        let mut cur = (0.0, 0.0);
        let mut start = (0.0, 0.0);

        for &verb in &self.verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    if !current.is_empty() {
                        contours.push(std::mem::take(&mut current));
                    }
                    cur = (x, y);
                    start = cur;
                    current.push(cur);
                }
                PathVerb::LineTo { x, y } => {
                    if current.is_empty() {
                        current.push(cur);
                    }
                    cur = (x, y);
                    current.push(cur);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    if current.is_empty() {
                        current.push(cur);
                    }
                    flatten_quad(cur, (x1, y1), (x, y), tol_sq, 0, &mut current);
                    cur = (x, y);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    if current.is_empty() {
                        current.push(cur);
                    }
                    flatten_cubic(cur, (x1, y1), (x2, y2), (x, y), tol_sq, 0, &mut current);
                    cur = (x, y);
                }
                PathVerb::Close => {
                    if !current.is_empty() {
                        if let Some(&last) = current.last()
                            && ((last.0 - start.0).abs() > 1e-9 || (last.1 - start.1).abs() > 1e-9)
                        {
                            current.push(start);
                        }
                        contours.push(std::mem::take(&mut current));
                    }
                    cur = start;
                }
            }
        }
        if !current.is_empty() {
            contours.push(current);
        }
        contours
    }
}

pub(crate) fn fmt_svg_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let clean = if v.abs() < 1e-9 { 0.0 } else { v };
    let rounded = (clean * 1000.0).round() / 1000.0;
    let rounded = if rounded == 0.0 { 0.0 } else { rounded };
    let s = format!("{rounded:.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn eval_quad(p0: f64, p1: f64, p2: f64, t: f64) -> f64 {
    let mt = 1.0 - t;
    mt * mt * p0 + 2.0 * mt * t * p1 + t * t * p2
}

fn eval_cubic(p0: f64, p1: f64, p2: f64, p3: f64, t: f64) -> f64 {
    let mt = 1.0 - t;
    mt * mt * mt * p0 + 3.0 * mt * mt * t * p1 + 3.0 * mt * t * t * p2 + t * t * t * p3
}

fn quad_extrema_t(p0: f64, p1: f64, p2: f64) -> Vec<f64> {
    let denom = p0 - 2.0 * p1 + p2;
    if denom.abs() > 1e-12 {
        let t = (p0 - p1) / denom;
        if t > 0.0 && t < 1.0 {
            return vec![t];
        }
    }
    Vec::new()
}

fn cubic_extrema_t(p0: f64, p1: f64, p2: f64, p3: f64) -> Vec<f64> {
    // Derivative: 3(a t^2 + 2 b t + c) = 0
    // where a = -p0 + 3 p1 - 3 p2 + p3, b = p0 - 2 p1 + p2, c = p1 - p0
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    let mut roots = Vec::new();
    if a.abs() <= 1e-12 {
        if b.abs() > 1e-12 {
            let t = -c / b;
            if t > 0.0 && t < 1.0 {
                roots.push(t);
            }
        }
        return roots;
    }
    let disc = b * b - 4.0 * a * c;
    if disc < 0.0 {
        return roots;
    }
    let sqrt_d = disc.sqrt();
    let t1 = (-b - sqrt_d) / (2.0 * a);
    let t2 = (-b + sqrt_d) / (2.0 * a);
    if t1 > 0.0 && t1 < 1.0 {
        roots.push(t1);
    }
    if t2 > 0.0 && t2 < 1.0 && (t2 - t1).abs() > 1e-12 {
        roots.push(t2);
    }
    roots
}

fn point_line_dist_sq(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-18 {
        let px = p.0 - a.0;
        let py = p.1 - a.1;
        return px * px + py * py;
    }
    let cross = (p.0 - a.0) * dy - (p.1 - a.1) * dx;
    (cross * cross) / len_sq
}

fn flatten_quad(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    tol_sq: f64,
    depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    // Midpoint deviation for quadratic Bezier is 1/2 of control point distance to chord.
    let mid_x = 0.5 * (p0.0 + p2.0) - p1.0;
    let mid_y = 0.5 * (p0.1 + p2.1) - p1.1;
    let err_sq = 0.25 * (mid_x * mid_x + mid_y * mid_y);
    if depth >= MAX_FLATTEN_DEPTH || err_sq <= tol_sq {
        out.push(p2);
        return;
    }
    let q0 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let q1 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
    let r = (0.5 * (q0.0 + q1.0), 0.5 * (q0.1 + q1.1));
    flatten_quad(p0, q0, r, tol_sq, depth + 1, out);
    flatten_quad(r, q1, p2, tol_sq, depth + 1, out);
}

fn flatten_cubic(
    p0: (f64, f64),
    p1: (f64, f64),
    p2: (f64, f64),
    p3: (f64, f64),
    tol_sq: f64,
    depth: usize,
    out: &mut Vec<(f64, f64)>,
) {
    let d1 = point_line_dist_sq(p1, p0, p3);
    let d2 = point_line_dist_sq(p2, p0, p3);
    // Conservative flatness bound: max control point distance to chord <= tolerance.
    if depth >= MAX_FLATTEN_DEPTH || (d1 <= tol_sq && d2 <= tol_sq) {
        out.push(p3);
        return;
    }
    let p01 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
    let p12 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
    let p23 = (0.5 * (p2.0 + p3.0), 0.5 * (p2.1 + p3.1));
    let p012 = (0.5 * (p01.0 + p12.0), 0.5 * (p01.1 + p12.1));
    let p123 = (0.5 * (p12.0 + p23.0), 0.5 * (p12.1 + p23.1));
    let p0123 = (0.5 * (p012.0 + p123.0), 0.5 * (p012.1 + p123.1));
    flatten_cubic(p0, p01, p012, p0123, tol_sq, depth + 1, out);
    flatten_cubic(p0123, p123, p23, p3, tol_sq, depth + 1, out);
}

/// Gradient stop `(offset in 0.0..=1.0, color)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GradientStop {
    pub offset: f64,
    pub color: PaintColor,
}

impl GradientStop {
    pub const fn new(offset: f64, color: PaintColor) -> Self {
        Self { offset, color }
    }
}

/// Sample a sorted/unsorted list of gradient stops at normalized position `t` in `[0.0, 1.0]`.
pub fn sample_gradient_stops(stops: &[GradientStop], t: f64) -> PaintColor {
    if stops.is_empty() {
        return PaintColor::TRANSPARENT;
    }
    if stops.len() == 1 {
        return stops[0].color;
    }
    let clamped = t.clamp(0.0, 1.0);
    let mut ordered: Vec<GradientStop> = stops.to_vec();
    ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));

    if clamped <= ordered[0].offset {
        return ordered[0].color;
    }
    for pair in ordered.windows(2) {
        let s0 = pair[0];
        let s1 = pair[1];
        if clamped <= s1.offset {
            let span = s1.offset - s0.offset;
            if span.abs() <= 1e-12 {
                return s1.color;
            }
            return s0.color.lerp(s1.color, (clamped - s0.offset) / span);
        }
    }
    ordered.last().map_or(PaintColor::TRANSPARENT, |s| s.color)
}

/// Gradient spread behavior outside `[0.0, 1.0]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpreadMode {
    #[default]
    Pad,
    Reflect,
    Repeat,
}

/// All 15 Hancom image fill tiling/scaling/alignment modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageFillMode {
    TileAll,
    TileHorzTop,
    TileHorzBottom,
    TileVertLeft,
    TileVertRight,
    #[default]
    Total,
    Zoom,
    Center,
    CenterTop,
    CenterBottom,
    LeftCenter,
    LeftTop,
    LeftBottom,
    RightCenter,
    RightTop,
    RightBottom,
}

/// Hancom image filter effect preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageEffectKind {
    #[default]
    RealPic,
    GrayScale,
    BlackWhite,
    Pattern8x8,
}

/// Image tone, watermark, and filter specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageEffectSpec {
    pub kind: ImageEffectKind,
    pub brightness: i8,
    pub contrast: i8,
    pub alpha: u8,
    pub watermark: bool,
}

impl Default for ImageEffectSpec {
    fn default() -> Self {
        Self {
            kind: ImageEffectKind::RealPic,
            brightness: 0,
            contrast: 0,
            alpha: 255,
            watermark: false,
        }
    }
}

/// Rich paint brush supporting solid colors, 4 gradient kinds, hatch tiles, and image patterns.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "brush", content = "data", rename_all = "camelCase")]
pub enum PaintBrush {
    Solid(PaintColor),
    LinearGradient {
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: Vec<GradientStop>,
        #[serde(default)]
        spread: SpreadMode,
    },
    RadialGradient {
        cx: f64,
        cy: f64,
        r: f64,
        fx: f64,
        fy: f64,
        stops: Vec<GradientStop>,
        #[serde(default)]
        spread: SpreadMode,
    },
    ConicalGradient {
        cx: f64,
        cy: f64,
        start_angle: f64,
        stops: Vec<GradientStop>,
    },
    SquareGradient {
        rect: RectPx,
        stops: Vec<GradientStop>,
    },
    HatchPattern {
        kind: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    },
    ImagePattern {
        resource_id: ImageResourceId,
        mode: ImageFillMode,
        opacity: f32,
        transform: Transform2D,
    },
}

impl PaintBrush {
    pub fn solid(color: PaintColor) -> Self {
        Self::Solid(color)
    }

    /// Construct a linear gradient over `rect` using Hancom `angle_deg` (`0°` = left-to-right).
    pub fn linear_from_angle(rect: RectPx, angle_deg: f64, stops: Vec<GradientStop>) -> Self {
        let rad = angle_deg.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        let half = 0.5 * (rect.width.abs() * cos_a.abs() + rect.height.abs() * sin_a.abs());
        Self::LinearGradient {
            x0: cx - cos_a * half,
            y0: cy - sin_a * half,
            x1: cx + cos_a * half,
            y1: cy + sin_a * half,
            stops,
            spread: SpreadMode::Pad,
        }
    }

    pub fn is_finite(&self) -> bool {
        match self {
            Self::Solid(_) => true,
            Self::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                ..
            } => {
                x0.is_finite()
                    && y0.is_finite()
                    && x1.is_finite()
                    && y1.is_finite()
                    && stops.iter().all(|s| s.offset.is_finite())
            }
            Self::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                ..
            } => {
                cx.is_finite()
                    && cy.is_finite()
                    && r.is_finite()
                    && *r >= 0.0
                    && fx.is_finite()
                    && fy.is_finite()
                    && stops.iter().all(|s| s.offset.is_finite())
            }
            Self::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                cx.is_finite()
                    && cy.is_finite()
                    && start_angle.is_finite()
                    && stops.iter().all(|s| s.offset.is_finite())
            }
            Self::SquareGradient { rect, stops } => {
                rect.x.is_finite()
                    && rect.y.is_finite()
                    && rect.width.is_finite()
                    && rect.height.is_finite()
                    && rect.width >= 0.0
                    && rect.height >= 0.0
                    && stops.iter().all(|s| s.offset.is_finite())
            }
            Self::HatchPattern {
                spacing_pt,
                line_width_pt,
                ..
            } => {
                spacing_pt.is_finite()
                    && *spacing_pt > 0.0
                    && line_width_pt.is_finite()
                    && *line_width_pt >= 0.0
            }
            Self::ImagePattern {
                opacity, transform, ..
            } => opacity.is_finite() && transform.is_finite(),
        }
    }
}

/// Stroke endpoint cap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// Stroke corner join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Vector stroke parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrokeStyle {
    pub width: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dash_array: Vec<f64>,
    #[serde(default)]
    pub dash_offset: f64,
    #[serde(default)]
    pub cap: LineCap,
    #[serde(default)]
    pub join: LineJoin,
    #[serde(default = "default_miter_limit")]
    pub miter_limit: f64,
}

fn default_miter_limit() -> f64 {
    4.0
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self::solid(1.0)
    }
}

impl StrokeStyle {
    pub fn solid(width: f64) -> Self {
        Self {
            width,
            dash_array: Vec::new(),
            dash_offset: 0.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        }
    }

    pub fn dashed(width: f64, dash_array: Vec<f64>) -> Self {
        Self {
            width,
            dash_array,
            dash_offset: 0.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
        }
    }

    pub fn is_finite(&self) -> bool {
        self.width.is_finite()
            && self.width >= 0.0
            && self.dash_offset.is_finite()
            && self.miter_limit.is_finite()
            && self.miter_limit >= 1.0
            && self.dash_array.iter().all(|d| d.is_finite() && *d >= 0.0)
    }
}

/// Complete 18-style Hancom border line catalog (HWP 5.0 / HWPX).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BorderLineStyle {
    #[default]
    None,
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
    LongDash,
    CircleDot,
    DoubleSlim,
    SlimThick,
    ThickSlim,
    SlimThickSlim,
    Wave,
    DoubleWave,
    Thick3D,
    Thick3DReverse,
    Slim3D,
    Slim3DReverse,
}

impl BorderLineStyle {
    /// All 18 canonical Hancom border line styles in specification order.
    pub const ALL: [Self; 18] = [
        Self::None,
        Self::Solid,
        Self::Dash,
        Self::Dot,
        Self::DashDot,
        Self::DashDotDot,
        Self::LongDash,
        Self::CircleDot,
        Self::DoubleSlim,
        Self::SlimThick,
        Self::ThickSlim,
        Self::SlimThickSlim,
        Self::Wave,
        Self::DoubleWave,
        Self::Thick3D,
        Self::Thick3DReverse,
        Self::Slim3D,
        Self::Slim3DReverse,
    ];

    /// Lossy projection onto the v1 `BorderLineKind` enum for legacy renderers.
    pub const fn to_border_line_kind(self) -> BorderLineKind {
        match self {
            Self::None => BorderLineKind::None,
            Self::Solid | Self::Wave | Self::Thick3D | Self::Thick3DReverse => {
                BorderLineKind::Solid
            }
            Self::Dash => BorderLineKind::Dash,
            Self::Dot => BorderLineKind::Dot,
            Self::DashDot => BorderLineKind::DashDot,
            Self::DashDotDot => BorderLineKind::DashDotDot,
            Self::LongDash => BorderLineKind::LongDash,
            Self::CircleDot => BorderLineKind::CircleDot,
            Self::DoubleSlim | Self::DoubleWave | Self::Slim3D | Self::Slim3DReverse => {
                BorderLineKind::DoubleSlim
            }
            Self::SlimThick => BorderLineKind::SlimThick,
            Self::ThickSlim => BorderLineKind::ThickSlim,
            Self::SlimThickSlim => BorderLineKind::SlimThickSlim,
        }
    }

    /// Resolve a Hancom border edge into concrete stroke primitives (handling single dashes,
    /// double/triple split strokes, sinusoidal wave paths, and 3D highlight/shadow bevel bands).
    pub(crate) fn resolve_stroke_plan(
        self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        width: f64,
        color: PaintColor,
    ) -> StrokePlan {
        if self == Self::None
            || width <= 0.0
            || !width.is_finite()
            || !x1.is_finite()
            || !y1.is_finite()
            || !x2.is_finite()
            || !y2.is_finite()
        {
            return StrokePlan {
                border_style: self,
                strokes: Vec::new(),
            };
        }

        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = dx.hypot(dy);
        let (nx, ny) = if len > 1e-9 {
            (-dy / len, dx / len)
        } else {
            (0.0, 1.0)
        };

        let offset_line = |offset: f64, w: f64, c: PaintColor| PlannedStroke {
            geometry: StrokeGeometry::Line {
                x1: x1 + nx * offset,
                y1: y1 + ny * offset,
                x2: x2 + nx * offset,
                y2: y2 + ny * offset,
            },
            style: StrokeStyle::solid(w),
            color: c,
        };

        let unit = width.max(0.75);
        let strokes = match self {
            Self::None => Vec::new(),
            Self::Solid => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::solid(width),
                color,
            }],
            Self::Dash => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::dashed(width, vec![3.0 * unit, 2.0 * unit]),
                color,
            }],
            Self::Dot => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::dashed(width, vec![unit, unit]),
                color,
            }],
            Self::DashDot => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::dashed(width, vec![4.0 * unit, 2.0 * unit, unit, 2.0 * unit]),
                color,
            }],
            Self::DashDotDot => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::dashed(
                    width,
                    vec![4.0 * unit, 1.5 * unit, unit, 1.5 * unit, unit, 1.5 * unit],
                ),
                color,
            }],
            Self::LongDash => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle::dashed(width, vec![6.0 * unit, 2.0 * unit]),
                color,
            }],
            Self::CircleDot => vec![PlannedStroke {
                geometry: StrokeGeometry::Line { x1, y1, x2, y2 },
                style: StrokeStyle {
                    width,
                    dash_array: vec![0.01, 2.5 * unit],
                    dash_offset: 0.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                },
                color,
            }],
            Self::DoubleSlim => {
                let w = (width / 3.0).max(0.4);
                let off = w;
                vec![offset_line(-off, w, color), offset_line(off, w, color)]
            }
            Self::SlimThick => {
                let slim = (width * 0.25).max(0.35);
                let thick = (width * 0.50).max(0.70);
                let half_total = width * 0.5;
                vec![
                    offset_line(-half_total + slim * 0.5, slim, color),
                    offset_line(half_total - thick * 0.5, thick, color),
                ]
            }
            Self::ThickSlim => {
                let thick = (width * 0.50).max(0.70);
                let slim = (width * 0.25).max(0.35);
                let half_total = width * 0.5;
                vec![
                    offset_line(-half_total + thick * 0.5, thick, color),
                    offset_line(half_total - slim * 0.5, slim, color),
                ]
            }
            Self::SlimThickSlim => {
                let slim = (width * 0.20).max(0.30);
                let thick = (width * 0.36).max(0.55);
                let half_total = width * 0.5;
                vec![
                    offset_line(-half_total + slim * 0.5, slim, color),
                    offset_line(0.0, thick, color),
                    offset_line(half_total - slim * 0.5, slim, color),
                ]
            }
            Self::Wave => {
                let amp = (width * 1.15).max(1.2);
                let wl = (width * 4.5).max(5.0);
                let path = VectorPath::from_wave_line(x1, y1, x2, y2, amp, wl);
                vec![PlannedStroke {
                    geometry: StrokeGeometry::Path(path),
                    style: StrokeStyle {
                        width: (width * 0.75).max(0.5),
                        cap: LineCap::Round,
                        join: LineJoin::Round,
                        ..StrokeStyle::solid(width)
                    },
                    color,
                }]
            }
            Self::DoubleWave => {
                let amp = (width * 0.90).max(1.0);
                let wl = (width * 4.5).max(5.0);
                let sep = (width * 0.85).max(1.2);
                let stroke_w = (width * 0.55).max(0.45);
                let p1 = VectorPath::from_wave_line(
                    x1 - nx * sep,
                    y1 - ny * sep,
                    x2 - nx * sep,
                    y2 - ny * sep,
                    amp,
                    wl,
                );
                let p2 = VectorPath::from_wave_line(
                    x1 + nx * sep,
                    y1 + ny * sep,
                    x2 + nx * sep,
                    y2 + ny * sep,
                    amp,
                    wl,
                );
                let st = StrokeStyle {
                    width: stroke_w,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    ..StrokeStyle::solid(stroke_w)
                };
                vec![
                    PlannedStroke {
                        geometry: StrokeGeometry::Path(p1),
                        style: st.clone(),
                        color,
                    },
                    PlannedStroke {
                        geometry: StrokeGeometry::Path(p2),
                        style: st,
                        color,
                    },
                ]
            }
            Self::Thick3D | Self::Thick3DReverse => {
                let reversed = self == Self::Thick3DReverse;
                let hi = color.lighten(0.55);
                let lo = color.darken(0.45);
                let (top_c, bot_c) = if reversed { (lo, hi) } else { (hi, lo) };
                let band = (width / 3.0).max(0.5);
                vec![
                    offset_line(-band, band, top_c),
                    offset_line(0.0, band, color),
                    offset_line(band, band, bot_c),
                ]
            }
            Self::Slim3D | Self::Slim3DReverse => {
                let reversed = self == Self::Slim3DReverse;
                let hi = color.lighten(0.60);
                let lo = color.darken(0.50);
                let (top_c, bot_c) = if reversed { (lo, hi) } else { (hi, lo) };
                let band = (width * 0.45).max(0.4);
                let off = band * 0.55;
                vec![
                    offset_line(-off, band, top_c),
                    offset_line(off, band, bot_c),
                ]
            }
        };

        StrokePlan {
            border_style: self,
            strokes,
        }
    }
}

impl From<BorderLineKind> for BorderLineStyle {
    fn from(kind: BorderLineKind) -> Self {
        match kind {
            BorderLineKind::None => Self::None,
            BorderLineKind::Solid => Self::Solid,
            BorderLineKind::Dash => Self::Dash,
            BorderLineKind::Dot => Self::Dot,
            BorderLineKind::DashDot => Self::DashDot,
            BorderLineKind::DashDotDot => Self::DashDotDot,
            BorderLineKind::LongDash => Self::LongDash,
            BorderLineKind::CircleDot => Self::CircleDot,
            BorderLineKind::DoubleSlim => Self::DoubleSlim,
            BorderLineKind::SlimThick => Self::SlimThick,
            BorderLineKind::ThickSlim => Self::ThickSlim,
            BorderLineKind::SlimThickSlim => Self::SlimThickSlim,
        }
    }
}

/// Geometry of a resolved stroke pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "camelCase")]
pub enum StrokeGeometry {
    Line { x1: f64, y1: f64, x2: f64, y2: f64 },
    Path(VectorPath),
}

/// A single concrete stroke pass produced by [`BorderLineStyle::resolve_stroke_plan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedStroke {
    pub geometry: StrokeGeometry,
    pub style: StrokeStyle,
    pub color: PaintColor,
}

/// Concrete multi-pass stroke plan for a Hancom border edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrokePlan {
    pub border_style: BorderLineStyle,
    pub strokes: Vec<PlannedStroke>,
}

impl StrokePlan {
    pub fn is_empty(&self) -> bool {
        self.strokes.is_empty()
    }
}

/// Underline/overline stroke style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Dotted,
    Dashed,
    DashDot,
    DashDotDot,
    Wave,
    DoubleWave,
    Thick,
}

/// Vertical anchor position for underline decorations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnderlinePosition {
    #[default]
    Bottom,
    Top,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnderlineSpec {
    pub style: UnderlineStyle,
    pub color: Option<PaintColor>,
    #[serde(default)]
    pub position: UnderlinePosition,
}

/// Strikeout stroke style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StrikeoutStyle {
    #[default]
    None,
    Single,
    Double,
    Dashed,
    Dotted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StrikeoutSpec {
    pub style: StrikeoutStyle,
    pub color: Option<PaintColor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverlineSpec {
    pub style: UnderlineStyle,
    pub color: Option<PaintColor>,
}

/// Hancom emphasis mark (`SymMark` / `강조점`) symbol variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SymMarkKind {
    #[default]
    None,
    DotAbove,
    RingAbove,
    Caron,
    Tilde,
    DotMiddle,
    Colon,
    Comma,
    SesameFilled,
    SesameOpen,
}

/// Positioned emphasis mark above (or beside in vertical writing) a single grapheme cluster.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SymMarkPosition {
    pub x: f64,
    pub y: f64,
    pub kind: SymMarkKind,
    pub size_px: f64,
    pub color: Option<PaintColor>,
}

/// Six canonical Hancom glyph outline styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextOutlineStyle {
    #[default]
    None,
    Solid,
    Dotted,
    ThickSolid,
    Dashed,
    DashDot,
    DashDotDot,
}

/// Hancom text shadow mode (`Drop` single offset vs `Continuous` extruded shadow).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextShadowKind {
    #[default]
    None,
    Drop,
    Continuous,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextShadow {
    pub kind: TextShadowKind,
    pub offset_x_px: f64,
    pub offset_y_px: f64,
    pub color: PaintColor,
}

/// Emboss / engrave dual-pass text bevel effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmbossMode {
    #[default]
    None,
    Emboss,
    Engrave,
}

/// Rotation specification for a text run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedText {
    pub angle_deg: f64,
    pub pivot_x: f64,
    pub pivot_y: f64,
}

/// Alignment of ruby / dutmal (`덧말`) annotation text relative to its base text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RubyAlign {
    Left,
    #[default]
    Center,
    Right,
    Distribute,
    Divide,
}

/// Attachment position of ruby / dutmal annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RubyPosition {
    #[default]
    Top,
    Bottom,
    Center,
}

/// Positioned ruby / dutmal (`덧말`) annotation attached to a text run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RubyRun {
    pub main_text: String,
    pub sub_text: String,
    pub position: RubyPosition,
    pub align: RubyAlign,
    pub sub_font_size_px: f64,
    pub sub_x: f64,
    pub sub_y: f64,
    pub sub_width_px: f64,
}

/// Complete Hancom text decorations and effects attached to a `DrawText` command.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextDecorations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub underline: Option<UnderlineSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strikeout: Option<StrikeoutSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overline: Option<OverlineSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sym_marks: Vec<SymMarkPosition>,
    #[serde(default)]
    pub outline: TextOutlineStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<TextShadow>,
    #[serde(default)]
    pub emboss: EmbossMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated: Option<RotatedText>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruby: Option<RubyRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shade_color: Option<PaintColor>,
}

impl TextDecorations {
    pub fn is_empty(&self) -> bool {
        self.underline.is_none()
            && self.strikeout.is_none()
            && self.overline.is_none()
            && self.sym_marks.is_empty()
            && self.outline == TextOutlineStyle::None
            && self.shadow.is_none()
            && self.emboss == EmbossMode::None
            && self.rotated.is_none()
            && self.ruby.is_none()
            && self.shade_color.is_none()
    }

    pub fn is_finite(&self) -> bool {
        let marks_ok = self.sym_marks.iter().all(|m| {
            m.x.is_finite() && m.y.is_finite() && m.size_px.is_finite() && m.size_px >= 0.0
        });
        let shadow_ok = self
            .shadow
            .is_none_or(|s| s.offset_x_px.is_finite() && s.offset_y_px.is_finite());
        let rot_ok = self.rotated.is_none_or(|r| {
            r.angle_deg.is_finite() && r.pivot_x.is_finite() && r.pivot_y.is_finite()
        });
        let ruby_ok = self.ruby.as_ref().is_none_or(|r| {
            r.sub_font_size_px.is_finite()
                && r.sub_font_size_px >= 0.0
                && r.sub_x.is_finite()
                && r.sub_y.is_finite()
                && r.sub_width_px.is_finite()
                && r.sub_width_px >= 0.0
        });
        marks_ok && shadow_ok && rot_ok && ruby_ok
    }
}

/// Editor-only control mark kinds (suppressed in `RenderProfile::Print`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ControlMarkKind {
    ParaEnd,
    LineBreak,
    Space,
    Tab,
    Field,
}

/// Destination of an interactive link annotation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum LinkTarget {
    Uri(String),
    InternalDest { page: usize, x: f64, y: f64 },
}

/// Interactive hyperlink annotation bounding box and target.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkAnnotation {
    pub rect: RectPx,
    pub target: LinkTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl LinkAnnotation {
    pub fn uri(rect: RectPx, url: impl Into<String>) -> Self {
        Self {
            rect,
            target: LinkTarget::Uri(url.into()),
            title: None,
        }
    }

    pub fn internal(rect: RectPx, page: usize, x: f64, y: f64) -> Self {
        Self {
            rect,
            target: LinkTarget::InternalDest { page, x, y },
            title: None,
        }
    }

    /// Reject unsafe URI schemes (`javascript:`, `vbscript:`, `data:text/html`) per security rules.
    pub fn is_safe_target(&self) -> bool {
        match &self.target {
            LinkTarget::InternalDest { x, y, .. } => x.is_finite() && y.is_finite(),
            LinkTarget::Uri(raw) => is_safe_uri_str(raw),
        }
    }
}

/// Check whether a hyperlink URI string uses an allowed safe scheme.
pub fn is_safe_uri_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('#') || trimmed.starts_with('/') {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("data:text/html")
    {
        return false;
    }
    if let Some((scheme, _)) = lower.split_once(':') {
        matches!(scheme, "http" | "https" | "mailto" | "tel" | "ftp")
    } else {
        true
    }
}

/// Hierarchical PDF/HTML5 document outline bookmark node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookmarkNode {
    pub title: String,
    pub page: usize,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<BookmarkNode>,
}

impl BookmarkNode {
    pub fn new(title: impl Into<String>, page: usize, y: f64) -> Self {
        Self {
            title: title.into(),
            page,
            y,
            children: Vec::new(),
        }
    }

    pub fn with_children(mut self, children: Vec<BookmarkNode>) -> Self {
        self.children = children;
        self
    }

    pub fn total_count(&self) -> usize {
        1 + self.children.iter().map(Self::total_count).sum::<usize>()
    }

    pub fn max_depth(&self) -> usize {
        1 + self.children.iter().map(Self::max_depth).max().unwrap_or(0)
    }
}

/// Rich backend-agnostic Paint IR v2 command stream element.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum PaintCommand {
    Save,
    Restore,
    ConcatTransform(Transform2D),
    PushClip {
        shape: ClipShape,
    },
    PopClip,
    PushOpacity {
        opacity: f32,
        blend_mode: BlendMode,
        isolated: bool,
    },
    PopOpacity,
    FillRect {
        rect: RectPx,
        brush: PaintBrush,
    },
    StrokeRect {
        rect: RectPx,
        stroke: StrokeStyle,
        color: PaintColor,
    },
    StrokeLine {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stroke: StrokeStyle,
        color: PaintColor,
        #[serde(default)]
        border_style: BorderLineStyle,
    },
    DrawEllipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        fill: Option<PaintBrush>,
        stroke: Option<(StrokeStyle, PaintColor)>,
    },
    FillPath {
        path: VectorPath,
        #[serde(default)]
        fill_rule: FillRule,
        brush: PaintBrush,
    },
    StrokePath {
        path: VectorPath,
        stroke: StrokeStyle,
        color: PaintColor,
    },
    DrawImage {
        rect: RectPx,
        resource_id: ImageResourceId,
        source_crop: Option<RectPx>,
        opacity: f32,
        #[serde(default)]
        effect: ImageEffectSpec,
    },
    DrawInlineImage {
        rect: RectPx,
        mime: String,
        data_base64: String,
        opacity: f32,
    },
    DrawText {
        x: f64,
        y: f64,
        text: String,
        font_family: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        font_resource_id: Option<FontResourceId>,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
        width_px: f64,
        ratio_percent: u16,
        spacing_percent: i16,
        decorations: Box<TextDecorations>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_id: Option<TextSourceId>,
        #[serde(default)]
        editor_only: bool,
    },
    DrawGlyphOutline {
        x: f64,
        y: f64,
        path: VectorPath,
        fill: Option<PaintColor>,
        stroke: Option<(StrokeStyle, PaintColor)>,
    },
    TabLeader {
        x1: f64,
        x2: f64,
        baseline_y: f64,
        style: BorderLineStyle,
        color: PaintColor,
        font_size_px: f64,
    },
    TextControlMark {
        rect: RectPx,
        kind: ControlMarkKind,
        color: PaintColor,
    },
    Annotation(LinkAnnotation),
    DebugBox {
        rect: RectPx,
        label: String,
        is_table: bool,
    },
}

/// Convert radians to degrees helper for brush/transform interoperability.
pub fn rad_to_deg(rad: f64) -> f64 {
    rad * (180.0 / PI)
}

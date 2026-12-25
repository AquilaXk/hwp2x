//! Analytical gradient mesh and RGBA rasterizers for EMF, PDF Type 4/6/7, and Hancom fills.
//!
//! Provides:
//! - [`RgbaBuffer`]: tightly packed RGBA8888 surface with direct pixel access and Porter-Duff over blending
//! - [`GouraudVertex`] & [`GouraudTriangle`]: barycentric edge-function Gouraud triangle interpolation
//!   with exact top-left fill convention (zero seams across shared edges)
//! - [`CoonsPatch`]: 4 boundary cubic Beziers + 4 corner colors (PDF Type 6 shading) with exact
//!   bilinearly blended Coons surface evaluation & adaptive Gouraud subdivision rasterization
//! - [`TensorPatch`]: 16-control-point bicubic Bernstein tensor-product patch (PDF Type 7 shading)
//! - 4-corner bilinear ([`rasterize_bilinear_rect`]), conical/sweep ([`rasterize_conical_gradient`]),
//!   and Chebyshev square ([`rasterize_square_gradient`]) RGBA rasterizers

use crate::paint::{GradientStop, PaintColor, sample_gradient_stops};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2};
use crate::units::RectPx;
use std::f64::consts::TAU;

/// Tightly packed RGBA8888 pixel buffer (`width * height * 4` bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl RgbaBuffer {
    /// Allocate a transparent-black RGBA buffer of size `width x height`.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            data: vec![0u8; len],
        }
    }

    /// Fill the entire buffer with `color`.
    pub fn fill(&mut self, color: PaintColor) {
        let px = [color.r, color.g, color.b, color.a];
        for chunk in self.data.as_chunks_mut::<4>().0 {
            *chunk = px;
        }
    }

    /// Read pixel `(x, y)` as [`PaintColor`], or `None` if out of bounds.
    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> Option<PaintColor> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Some(PaintColor::rgba(
            self.data[idx],
            self.data[idx + 1],
            self.data[idx + 2],
            self.data[idx + 3],
        ))
    }

    /// Overwrite pixel `(x, y)` directly if in bounds.
    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, color: PaintColor) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.data[idx] = color.r;
        self.data[idx + 1] = color.g;
        self.data[idx + 2] = color.b;
        self.data[idx + 3] = color.a;
    }

    /// Porter-Duff source-over composite `src` onto pixel `(x, y)` using straight alpha.
    #[inline]
    pub fn blend_pixel(&mut self, x: u32, y: u32, src: PaintColor) {
        if x >= self.width || y >= self.height || src.a == 0 {
            return;
        }
        if src.a == 255 {
            self.set_pixel(x, y, src);
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let sa = f64::from(src.a) / 255.0;
        let da = f64::from(self.data[idx + 3]) / 255.0;
        let out_a = sa + da * (1.0 - sa);
        if out_a <= 1e-9 {
            return;
        }
        let blend_ch = |s: u8, d: u8| -> u8 {
            let num = f64::from(s) * sa + f64::from(d) * da * (1.0 - sa);
            (num / out_a).round().clamp(0.0, 255.0) as u8
        };
        self.data[idx] = blend_ch(src.r, self.data[idx]);
        self.data[idx + 1] = blend_ch(src.g, self.data[idx + 1]);
        self.data[idx + 2] = blend_ch(src.b, self.data[idx + 2]);
        self.data[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

/// Vertex with 2D position and RGBA color for Gouraud shading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GouraudVertex {
    pub x: f64,
    pub y: f64,
    pub color: PaintColor,
}

impl GouraudVertex {
    #[inline]
    pub const fn new(x: f64, y: f64, color: PaintColor) -> Self {
        Self { x, y, color }
    }

    #[inline]
    pub const fn from_point(p: Point2, color: PaintColor) -> Self {
        Self {
            x: p.x,
            y: p.y,
            color,
        }
    }
}

/// Gouraud-shaded triangle using exact Pineda barycentric edge functions.
///
/// Suitable directly for EMF `GRADIENT_FILL_TRIANGLE` and PDF Type 4 free-form Gouraud meshes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GouraudTriangle {
    pub v0: GouraudVertex,
    pub v1: GouraudVertex,
    pub v2: GouraudVertex,
}

impl GouraudTriangle {
    #[inline]
    pub const fn new(v0: GouraudVertex, v1: GouraudVertex, v2: GouraudVertex) -> Self {
        Self { v0, v1, v2 }
    }

    /// Compute normalized barycentric coordinates `(w0, w1, w2)` at `(x, y)`, or `None` if the
    /// triangle is degenerate or `(x, y)` lies outside the triangle.
    pub fn barycentric(&self, x: f64, y: f64) -> Option<(f64, f64, f64)> {
        let area = edge_fn(
            self.v0.x, self.v0.y, self.v1.x, self.v1.y, self.v2.x, self.v2.y,
        );
        if area.abs() <= 1e-12 {
            return None;
        }
        let inv = 1.0 / area;
        let w0 = edge_fn(self.v1.x, self.v1.y, self.v2.x, self.v2.y, x, y) * inv;
        let w1 = edge_fn(self.v2.x, self.v2.y, self.v0.x, self.v0.y, x, y) * inv;
        let w2 = edge_fn(self.v0.x, self.v0.y, self.v1.x, self.v1.y, x, y) * inv;
        if w0 >= -1e-9 && w1 >= -1e-9 && w2 >= -1e-9 {
            Some((w0.clamp(0.0, 1.0), w1.clamp(0.0, 1.0), w2.clamp(0.0, 1.0)))
        } else {
            None
        }
    }

    /// Evaluate the Gouraud-interpolated RGBA color at `(x, y)`, or `None` if outside.
    pub fn sample(&self, x: f64, y: f64) -> Option<PaintColor> {
        let (w0, w1, w2) = self.barycentric(x, y)?;
        Some(barycentric_color(
            self.v0.color,
            self.v1.color,
            self.v2.color,
            w0,
            w1,
            w2,
        ))
    }

    /// Rasterize this Gouraud triangle into `buf` using barycentric edge functions and the
    /// exact top-left tie-breaking rule (preventing cracks or double-blending on shared mesh edges).
    pub fn rasterize(&self, buf: &mut RgbaBuffer) {
        if buf.width == 0 || buf.height == 0 {
            return;
        }

        let v0 = self.v0;
        let mut v1 = self.v1;
        let mut v2 = self.v2;

        let mut area = edge_fn(v0.x, v0.y, v1.x, v1.y, v2.x, v2.y);
        if area.abs() <= 1e-12 || !area.is_finite() {
            return;
        }
        // Canonicalize orientation so `area > 0`.
        if area < 0.0 {
            std::mem::swap(&mut v1, &mut v2);
            area = -area;
        }

        let min_x = v0.x.min(v1.x).min(v2.x).floor().max(0.0) as u32;
        let min_y = v0.y.min(v1.y).min(v2.y).floor().max(0.0) as u32;
        let max_x = (v0.x.max(v1.x).max(v2.x).ceil().max(0.0) as u32).min(buf.width);
        let max_y = (v0.y.max(v1.y).max(v2.y).ceil().max(0.0) as u32).min(buf.height);
        if min_x >= max_x || min_y >= max_y {
            return;
        }

        let tl0 = is_top_left_edge(v1.x, v1.y, v2.x, v2.y);
        let tl1 = is_top_left_edge(v2.x, v2.y, v0.x, v0.y);
        let tl2 = is_top_left_edge(v0.x, v0.y, v1.x, v1.y);
        let inv_area = 1.0 / area;

        for py in min_y..max_y {
            let y = f64::from(py) + 0.5;
            for px in min_x..max_x {
                let x = f64::from(px) + 0.5;
                let e0 = edge_fn(v1.x, v1.y, v2.x, v2.y, x, y);
                let e1 = edge_fn(v2.x, v2.y, v0.x, v0.y, x, y);
                let e2 = edge_fn(v0.x, v0.y, v1.x, v1.y, x, y);

                let in0 = e0 > 0.0 || (e0 == 0.0 && tl0);
                let in1 = e1 > 0.0 || (e1 == 0.0 && tl1);
                let in2 = e2 > 0.0 || (e2 == 0.0 && tl2);

                if in0 && in1 && in2 {
                    let w0 = (e0 * inv_area).clamp(0.0, 1.0);
                    let w1 = (e1 * inv_area).clamp(0.0, 1.0);
                    let w2 = (1.0 - w0 - w1).clamp(0.0, 1.0);
                    let color = barycentric_color(v0.color, v1.color, v2.color, w0, w1, w2);
                    buf.blend_pixel(px, py, color);
                }
            }
        }
    }
}

/// Rasterize a slice of [`GouraudTriangle`] primitives into `buf`.
pub fn rasterize_gouraud_mesh(buf: &mut RgbaBuffer, triangles: &[GouraudTriangle]) {
    for tri in triangles {
        tri.rasterize(buf);
    }
}

/// Coons patch defined by 4 boundary cubic Beziers and 4 corner colors (PDF Type 6 shading).
///
/// Parameter domain `(u, v) in [0, 1] x [0, 1]`:
/// - `top` (`C1(u)`, `v = 0`): runs from corner `P00` (`u = 0, v = 0`) to `P10` (`u = 1, v = 0`)
/// - `bottom` (`C2(u)`, `v = 1`): runs from corner `P01` (`u = 0, v = 1`) to `P11` (`u = 1, v = 1`)
/// - `left` (`D1(v)`, `u = 0`): runs from corner `P00` (`u = 0, v = 0`) to `P01` (`u = 0, v = 1`)
/// - `right` (`D2(v)`, `u = 1`): runs from corner `P10` (`u = 1, v = 0`) to `P11` (`u = 1, v = 1`)
/// - `colors`: `[c00, c10, c01, c11]` corresponding to `(0,0), (1,0), (0,1), (1,1)`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoonsPatch {
    pub top: CubicBezier,
    pub bottom: CubicBezier,
    pub left: CubicBezier,
    pub right: CubicBezier,
    pub colors: [PaintColor; 4],
}

impl CoonsPatch {
    #[inline]
    pub const fn new(
        top: CubicBezier,
        bottom: CubicBezier,
        left: CubicBezier,
        right: CubicBezier,
        colors: [PaintColor; 4],
    ) -> Self {
        Self {
            top,
            bottom,
            left,
            right,
            colors,
        }
    }

    /// Construct a Coons patch from the PDF Reference 1.7 (ISO 32000-1 Section 8.7.4.5.7)
    /// 12-control-point clockwise boundary loop `p[0..12]` and 4 corner colors
    /// `[c_p0, c_p3, c_p6, c_p9]`:
    /// - `D1(v) = (p0, p1, p2, p3)`
    /// - `C2(u) = (p3, p4, p5, p6)`
    /// - `D2(v) = (p9, p8, p7, p6)`
    /// - `C1(u) = (p0, p11, p10, p9)`
    pub const fn from_pdf_type6(p: [Point2; 12], pdf_colors: [PaintColor; 4]) -> Self {
        let top = CubicBezier::new(p[0], p[11], p[10], p[9]);
        let bottom = CubicBezier::new(p[3], p[4], p[5], p[6]);
        let left = CubicBezier::new(p[0], p[1], p[2], p[3]);
        let right = CubicBezier::new(p[9], p[8], p[7], p[6]);
        Self {
            top,
            bottom,
            left,
            right,
            // [c00 = p0, c10 = p9, c01 = p3, c11 = p6]
            colors: [pdf_colors[0], pdf_colors[3], pdf_colors[1], pdf_colors[2]],
        }
    }

    /// Evaluate the exact Coons bilinearly blended surface point `S(u, v)`:
    /// `S(u, v) = (1-v) C1(u) + v C2(u) + (1-u) D1(v) + u D2(v) - B(u, v)`.
    pub fn eval_point(&self, u: f64, v: f64) -> Point2 {
        let u = u.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let mu = 1.0 - u;
        let mv = 1.0 - v;

        let p00 = self.top.p0;
        let p10 = self.top.p3;
        let p01 = self.bottom.p0;
        let p11 = self.bottom.p3;

        let lc = self.top.eval(u) * mv + self.bottom.eval(u) * v;
        let ld = self.left.eval(v) * mu + self.right.eval(v) * u;
        let b = p00 * (mu * mv) + p10 * (u * mv) + p01 * (mu * v) + p11 * (u * v);

        lc + ld - b
    }

    /// Evaluate the exact bilinearly interpolated corner color `C(u, v)`.
    pub fn eval_color(&self, u: f64, v: f64) -> PaintColor {
        sample_bilinear(u, v, self.colors)
    }

    /// Estimate an adaptive grid subdivision count from boundary curve flatness (Wang's bound).
    pub fn recommended_subdivisions(&self, tolerance: f64) -> u32 {
        let n = self
            .top
            .wang_subdivisions(tolerance)
            .max(self.bottom.wang_subdivisions(tolerance))
            .max(self.left.wang_subdivisions(tolerance))
            .max(self.right.wang_subdivisions(tolerance));
        (n as u32).clamp(4, 64)
    }

    /// Tessellate the Coons patch into a grid of `subdivisions x subdivisions` quads split into
    /// `2 * subdivisions^2` [`GouraudTriangle`] primitives.
    pub fn to_gouraud_triangles(&self, subdivisions: u32) -> Vec<GouraudTriangle> {
        let n = subdivisions.clamp(1, 128) as usize;
        let stride = n + 1;
        let mut grid = Vec::with_capacity(stride * stride);

        for iy in 0..=n {
            let v = (iy as f64) / (n as f64);
            for ix in 0..=n {
                let u = (ix as f64) / (n as f64);
                let pt = self.eval_point(u, v);
                let color = self.eval_color(u, v);
                grid.push(GouraudVertex::from_point(pt, color));
            }
        }

        let mut tris = Vec::with_capacity(2 * n * n);
        for iy in 0..n {
            for ix in 0..n {
                let v00 = grid[iy * stride + ix];
                let v10 = grid[iy * stride + ix + 1];
                let v01 = grid[(iy + 1) * stride + ix];
                let v11 = grid[(iy + 1) * stride + ix + 1];
                tris.push(GouraudTriangle::new(v00, v10, v11));
                tris.push(GouraudTriangle::new(v00, v11, v01));
            }
        }
        tris
    }

    /// Rasterize the Coons patch into `buf` using `subdivisions` per axis (or adaptive default
    /// when `subdivisions == 0`).
    pub fn rasterize(&self, buf: &mut RgbaBuffer, subdivisions: u32) {
        let sub = if subdivisions == 0 {
            self.recommended_subdivisions(0.5)
        } else {
            subdivisions
        };
        let tris = self.to_gouraud_triangles(sub);
        rasterize_gouraud_mesh(buf, &tris);
    }
}

/// Bicubic tensor-product Bezier patch (PDF Type 7 shading): 4x4 control grid + 4 corner colors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TensorPatch {
    /// Control points `grid[row_v][col_u]` for `row_v in 0..4`, `col_u in 0..4`.
    pub grid: [[Point2; 4]; 4],
    /// Corner colors `[c00, c10, c01, c11]`.
    pub colors: [PaintColor; 4],
}

impl TensorPatch {
    pub const fn new(grid: [[Point2; 4]; 4], colors: [PaintColor; 4]) -> Self {
        Self { grid, colors }
    }

    /// Promote a [`CoonsPatch`] to its exact equivalent 16-control-point [`TensorPatch`].
    pub fn from_coons(patch: &CoonsPatch) -> Self {
        let p00 = patch.top.p0;
        let p01 = patch.top.p1;
        let p02 = patch.top.p2;
        let p03 = patch.top.p3;

        let p30 = patch.bottom.p0;
        let p31 = patch.bottom.p1;
        let p32 = patch.bottom.p2;
        let p33 = patch.bottom.p3;

        let p10 = patch.left.p1;
        let p20 = patch.left.p2;
        let p13 = patch.right.p1;
        let p23 = patch.right.p2;

        // Standard Farin / ISO 32000-1 interior tensor control points for exact Coons identity:
        let p11 =
            (-4.0 * p00 + 6.0 * (p10 + p01) - 2.0 * (p30 + p03) + 3.0 * (p31 + p13) - p33) / 9.0;
        let p12 =
            (-4.0 * p03 + 6.0 * (p02 + p13) - 2.0 * (p00 + p33) + 3.0 * (p32 + p10) - p30) / 9.0;
        let p21 =
            (-4.0 * p30 + 6.0 * (p20 + p31) - 2.0 * (p00 + p33) + 3.0 * (p01 + p23) - p03) / 9.0;
        let p22 =
            (-4.0 * p33 + 6.0 * (p32 + p23) - 2.0 * (p30 + p03) + 3.0 * (p20 + p02) - p00) / 9.0;

        Self {
            grid: [
                [p00, p01, p02, p03],
                [p10, p11, p12, p13],
                [p20, p21, p22, p23],
                [p30, p31, p32, p33],
            ],
            colors: patch.colors,
        }
    }

    /// Evaluate the bicubic Bernstein surface point `S(u, v)`.
    pub fn eval_point(&self, u: f64, v: f64) -> Point2 {
        let bu = bernstein3(u.clamp(0.0, 1.0));
        let bv = bernstein3(v.clamp(0.0, 1.0));
        let mut acc = Point2::ZERO;
        for (row_pts, &bv_j) in self.grid.iter().zip(bv.iter()) {
            let mut row = Point2::ZERO;
            for (&pt, &bu_i) in row_pts.iter().zip(bu.iter()) {
                row = row + pt * bu_i;
            }
            acc = acc + row * bv_j;
        }
        acc
    }

    /// Evaluate the bilinearly interpolated corner color `C(u, v)`.
    pub fn eval_color(&self, u: f64, v: f64) -> PaintColor {
        sample_bilinear(u, v, self.colors)
    }

    /// Rasterize the tensor patch into `buf` via a `subdivisions x subdivisions` Gouraud mesh.
    pub fn rasterize(&self, buf: &mut RgbaBuffer, subdivisions: u32) {
        let n = subdivisions.clamp(2, 128) as usize;
        let stride = n + 1;
        let mut grid = Vec::with_capacity(stride * stride);
        for iy in 0..=n {
            let v = (iy as f64) / (n as f64);
            for ix in 0..=n {
                let u = (ix as f64) / (n as f64);
                grid.push(GouraudVertex::from_point(
                    self.eval_point(u, v),
                    self.eval_color(u, v),
                ));
            }
        }
        for iy in 0..n {
            for ix in 0..n {
                let v00 = grid[iy * stride + ix];
                let v10 = grid[iy * stride + ix + 1];
                let v01 = grid[(iy + 1) * stride + ix];
                let v11 = grid[(iy + 1) * stride + ix + 1];
                GouraudTriangle::new(v00, v10, v11).rasterize(buf);
                GouraudTriangle::new(v00, v11, v01).rasterize(buf);
            }
        }
    }
}

/// Evaluate 4-corner bilinear RGBA interpolation at `(u, v) in [0, 1]^2`
/// where `corners = [top_left, top_right, bottom_left, bottom_right]`.
pub fn sample_bilinear(u: f64, v: f64, corners: [PaintColor; 4]) -> PaintColor {
    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let mu = 1.0 - u;
    let mv = 1.0 - v;
    let w00 = mu * mv;
    let w10 = u * mv;
    let w01 = mu * v;
    let w11 = u * v;

    let mix = |a: u8, b: u8, c: u8, d: u8| -> u8 {
        (f64::from(a) * w00 + f64::from(b) * w10 + f64::from(c) * w01 + f64::from(d) * w11)
            .round()
            .clamp(0.0, 255.0) as u8
    };

    PaintColor::rgba(
        mix(corners[0].r, corners[1].r, corners[2].r, corners[3].r),
        mix(corners[0].g, corners[1].g, corners[2].g, corners[3].g),
        mix(corners[0].b, corners[1].b, corners[2].b, corners[3].b),
        mix(corners[0].a, corners[1].a, corners[2].a, corners[3].a),
    )
}

/// Rasterize a 4-corner bilinear gradient over `rect` into `buf`
/// (`corners = [top_left, top_right, bottom_left, bottom_right]`).
pub fn rasterize_bilinear_rect(buf: &mut RgbaBuffer, rect: RectPx, corners: [PaintColor; 4]) {
    let Some((x0, y0, x1, y1)) = clipped_pixel_bounds(buf, rect) else {
        return;
    };
    let inv_w = if rect.width > 1e-12 {
        1.0 / rect.width
    } else {
        0.0
    };
    let inv_h = if rect.height > 1e-12 {
        1.0 / rect.height
    } else {
        0.0
    };

    for py in y0..y1 {
        let v = ((f64::from(py) + 0.5 - rect.y) * inv_h).clamp(0.0, 1.0);
        for px in x0..x1 {
            let u = ((f64::from(px) + 0.5 - rect.x) * inv_w).clamp(0.0, 1.0);
            let color = sample_bilinear(u, v, corners);
            buf.blend_pixel(px, py, color);
        }
    }
}

/// Sample a conical (angular sweep) gradient at `(x, y)` centered at `(cx, cy)`.
pub fn sample_conical_gradient(
    x: f64,
    y: f64,
    cx: f64,
    cy: f64,
    start_angle_rad: f64,
    stops: &[GradientStop],
) -> PaintColor {
    let angle = (y - cy).atan2(x - cx) - start_angle_rad;
    let norm = angle.rem_euclid(TAU) / TAU;
    sample_gradient_stops(stops, norm)
}

/// Rasterize a conical (sweep) gradient over `rect` into `buf`.
pub fn rasterize_conical_gradient(
    buf: &mut RgbaBuffer,
    rect: RectPx,
    cx: f64,
    cy: f64,
    start_angle_rad: f64,
    stops: &[GradientStop],
) {
    if stops.is_empty() {
        return;
    }
    let Some((x0, y0, x1, y1)) = clipped_pixel_bounds(buf, rect) else {
        return;
    };
    for py in y0..y1 {
        let y = f64::from(py) + 0.5;
        for px in x0..x1 {
            let x = f64::from(px) + 0.5;
            let color = sample_conical_gradient(x, y, cx, cy, start_angle_rad, stops);
            buf.blend_pixel(px, py, color);
        }
    }
}

/// Sample a Hancom-style square (Chebyshev / $L_\infty$ box-distance) gradient at `(x, y)`.
///
/// `center` defaults to the midpoint of `rect` when `None`. Returns `t = 0` at the center
/// and `t = 1` along the perimeter of `rect`.
pub fn sample_square_gradient(
    x: f64,
    y: f64,
    rect: RectPx,
    center: Option<(f64, f64)>,
    stops: &[GradientStop],
) -> PaintColor {
    let (cx, cy) = center.unwrap_or((rect.x + rect.width * 0.5, rect.y + rect.height * 0.5));
    let dx_span = if x >= cx {
        (rect.x + rect.width - cx).abs()
    } else {
        (cx - rect.x).abs()
    };
    let dy_span = if y >= cy {
        (rect.y + rect.height - cy).abs()
    } else {
        (cy - rect.y).abs()
    };
    let nx = if dx_span > 1e-12 {
        (x - cx).abs() / dx_span
    } else {
        0.0
    };
    let ny = if dy_span > 1e-12 {
        (y - cy).abs() / dy_span
    } else {
        0.0
    };
    let t = nx.max(ny).clamp(0.0, 1.0);
    sample_gradient_stops(stops, t)
}

/// Rasterize a Hancom-style square (Chebyshev box) gradient over `rect` into `buf`.
pub fn rasterize_square_gradient(
    buf: &mut RgbaBuffer,
    rect: RectPx,
    center: Option<(f64, f64)>,
    stops: &[GradientStop],
) {
    if stops.is_empty() {
        return;
    }
    let Some((x0, y0, x1, y1)) = clipped_pixel_bounds(buf, rect) else {
        return;
    };
    for py in y0..y1 {
        let y = f64::from(py) + 0.5;
        for px in x0..x1 {
            let x = f64::from(px) + 0.5;
            let color = sample_square_gradient(x, y, rect, center, stops);
            buf.blend_pixel(px, py, color);
        }
    }
}

#[inline]
fn edge_fn(ax: f64, ay: f64, bx: f64, by: f64, px: f64, py: f64) -> f64 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

#[inline]
fn is_top_left_edge(ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    (by > ay) || (by == ay && bx < ax)
}

#[inline]
fn barycentric_color(
    c0: PaintColor,
    c1: PaintColor,
    c2: PaintColor,
    w0: f64,
    w1: f64,
    w2: f64,
) -> PaintColor {
    let mix = |a: u8, b: u8, c: u8| -> u8 {
        (f64::from(a) * w0 + f64::from(b) * w1 + f64::from(c) * w2)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    PaintColor::rgba(
        mix(c0.r, c1.r, c2.r),
        mix(c0.g, c1.g, c2.g),
        mix(c0.b, c1.b, c2.b),
        mix(c0.a, c1.a, c2.a),
    )
}

#[inline]
fn bernstein3(t: f64) -> [f64; 4] {
    let mt = 1.0 - t;
    let mt2 = mt * mt;
    let t2 = t * t;
    [mt2 * mt, 3.0 * mt2 * t, 3.0 * mt * t2, t2 * t]
}

fn clipped_pixel_bounds(buf: &RgbaBuffer, rect: RectPx) -> Option<(u32, u32, u32, u32)> {
    if buf.width == 0
        || buf.height == 0
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.width.is_finite()
        || !rect.height.is_finite()
        || rect.width <= 0.0
        || rect.height <= 0.0
    {
        return None;
    }
    let x0 = rect.x.floor().max(0.0) as u32;
    let y0 = rect.y.floor().max(0.0) as u32;
    let x1 = ((rect.x + rect.width).ceil().max(0.0) as u32).min(buf.width);
    let y1 = ((rect.y + rect.height).ceil().max(0.0) as u32).min(buf.height);
    if x0 < x1 && y0 < y1 {
        Some((x0, y0, x1, y1))
    } else {
        None
    }
}

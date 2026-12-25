//! Software fragment shaders generating bit-packed `u32` premultiplied RGBA scanline spans:
//! - [`SolidShader`]
//! - [`LinearGradientShader`] (`Pad` / `Reflect` / `Repeat`)
//! - [`RadialGradientShader`] (full two-point conical + focal-point radial, `Pad` / `Reflect` / `Repeat`)
//! - [`SweepConicalShader`] (`Pad` / `Reflect` / `Repeat`)
//! - [`SquareGradientShader`] (`Pad` / `Reflect` / `Repeat`)
//! - [`HatchShader`] (all 6 anti-aliased [`HatchStyle`] patterns)
//! - [`ImagePatternShader`] (Nearest & Bilinear sampling with inverse [`Transform2D`])

use crate::paint::{GradientStop, HatchStyle, PaintColor, SpreadMode, Transform2D};
use crate::renderer::raster_2d::compositor::{
    modulate_premul, pack_premul, premultiply_color, premultiply_rgba, src_over_premul,
    unpack_premul,
};
use crate::units::RectPx;
use std::f64::consts::{FRAC_1_SQRT_2, TAU};

/// Points-to-CSS-pixels conversion factor (`96 / 72`).
const PT_TO_PX: f64 = 96.0 / 72.0;

/// Software fragment shader interface producing premultiplied RGBA `u32` scanline spans.
pub trait FragmentShader {
    /// Fill `out` with premultiplied RGBA `u32` values for horizontal span
    /// `x_start .. x_start + out.len()` at scanline `y`.
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]);

    /// Optional fast-path color when this shader is spatially invariant.
    fn constant_color(&self) -> Option<u32> {
        None
    }
}

/// Apply [`SpreadMode`] (`Pad`, `Reflect`, `Repeat`) to an unbounded gradient parameter `t`.
#[inline]
pub fn apply_spread(t: f64, spread: SpreadMode) -> f64 {
    if !t.is_finite() {
        return 0.0;
    }
    match spread {
        SpreadMode::Pad => t.clamp(0.0, 1.0),
        SpreadMode::Repeat => t.rem_euclid(1.0),
        SpreadMode::Reflect => {
            let m = t.rem_euclid(2.0);
            if m > 1.0 { 2.0 - m } else { m }
        }
    }
}

/// Pre-sorted premultiplied gradient color ramp supporting exact hard stops and smooth interpolation.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientRamp {
    /// Sorted `(offset in 0..=1, [pr, pg, pb, pa] in 0..=255)`.
    stops: Vec<(f64, [f64; 4])>,
    spread: SpreadMode,
}

impl GradientRamp {
    pub fn new(stops: &[GradientStop], spread: SpreadMode) -> Self {
        let mut parsed: Vec<(f64, [f64; 4])> = stops
            .iter()
            .filter(|s| s.offset.is_finite())
            .map(|s| {
                let offset = s.offset.clamp(0.0, 1.0);
                let a = f64::from(s.color.a);
                let af = a / 255.0;
                let pr = f64::from(s.color.r) * af;
                let pg = f64::from(s.color.g) * af;
                let pb = f64::from(s.color.b) * af;
                (offset, [pr, pg, pb, a])
            })
            .collect();
        parsed.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self {
            stops: parsed,
            spread,
        }
    }

    #[inline]
    pub fn spread(&self) -> SpreadMode {
        self.spread
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.stops.is_empty()
    }

    /// Sample the ramp at raw parameter `t` (applying `self.spread`) and return packed premul RGBA.
    #[inline]
    pub fn sample(&self, t: f64) -> u32 {
        let n = self.stops.len();
        if n == 0 {
            return 0;
        }
        if n == 1 {
            return pack_f64_premul(self.stops[0].1);
        }
        let u = apply_spread(t, self.spread);
        if u <= self.stops[0].0 {
            return pack_f64_premul(self.stops[0].1);
        }
        let last = &self.stops[n - 1];
        if u >= last.0 {
            return pack_f64_premul(last.1);
        }

        // Fast linear scan for typical small stop lists (<= 8 stops); binary search otherwise.
        let idx = if n <= 8 {
            let mut i = 1;
            while i < n && self.stops[i].0 < u {
                i += 1;
            }
            i
        } else {
            self.stops.partition_point(|s| s.0 < u)
        };
        let s0 = &self.stops[idx - 1];
        let s1 = &self.stops[idx];
        let span = s1.0 - s0.0;
        if span <= 1e-12 {
            return pack_f64_premul(s1.1);
        }
        let k = (u - s0.0) / span;
        let inv_k = 1.0 - k;
        pack_f64_premul([
            s0.1[0] * inv_k + s1.1[0] * k,
            s0.1[1] * inv_k + s1.1[1] * k,
            s0.1[2] * inv_k + s1.1[2] * k,
            s0.1[3] * inv_k + s1.1[3] * k,
        ])
    }

    /// Return the final stop color (used by degenerate zero-length gradients per SVG/Canvas2D spec).
    #[inline]
    pub fn last_color(&self) -> u32 {
        self.stops.last().map_or(0, |s| pack_f64_premul(s.1))
    }
}

#[inline(always)]
fn pack_f64_premul(c: [f64; 4]) -> u32 {
    let a = (c[3] + 0.5).clamp(0.0, 255.0) as u8;
    let r = ((c[0] + 0.5).clamp(0.0, 255.0) as u8).min(a);
    let g = ((c[1] + 0.5).clamp(0.0, 255.0) as u8).min(a);
    let b = ((c[2] + 0.5).clamp(0.0, 255.0) as u8).min(a);
    pack_premul(r, g, b, a)
}

/// Constant solid-color premultiplied RGBA fragment shader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SolidShader {
    color_premul: u32,
}

impl SolidShader {
    #[inline]
    pub const fn new(color: PaintColor) -> Self {
        Self {
            color_premul: premultiply_color(color),
        }
    }

    #[inline]
    pub const fn from_premul(color_premul: u32) -> Self {
        Self { color_premul }
    }
}

impl FragmentShader for SolidShader {
    #[inline]
    fn shade_span(&self, _x_start: u32, _y: u32, out: &mut [u32]) {
        out.fill(self.color_premul);
    }

    #[inline]
    fn constant_color(&self) -> Option<u32> {
        Some(self.color_premul)
    }
}

/// Linear gradient shader along `(x0, y0) -> (x1, y1)` supporting `Pad`, `Reflect`, and `Repeat`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinearGradientShader {
    x0: f64,
    y0: f64,
    dx: f64,
    dy: f64,
    inv_len_sq: f64,
    degenerate: bool,
    ramp: GradientRamp,
    inv_transform: Transform2D,
}

impl LinearGradientShader {
    pub fn new(
        x0: f64,
        y0: f64,
        x1: f64,
        y1: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;
        let degenerate = !len_sq.is_finite() || len_sq <= 1e-18;
        Self {
            x0,
            y0,
            dx,
            dy,
            inv_len_sq: if degenerate { 0.0 } else { 1.0 / len_sq },
            degenerate,
            ramp: GradientRamp::new(stops, spread),
            inv_transform: Transform2D::identity(),
        }
    }

    pub fn with_inv_transform(mut self, inv_transform: Transform2D) -> Self {
        self.inv_transform = inv_transform;
        self
    }

    /// Evaluate the raw gradient parameter `t` at pixel center `(px, py)` in canvas coordinates.
    #[inline]
    pub fn eval_t(&self, px: f64, py: f64) -> f64 {
        let (lx, ly) = self.inv_transform.transform_point(px, py);
        ((lx - self.x0) * self.dx + (ly - self.y0) * self.dy) * self.inv_len_sq
    }
}

impl FragmentShader for LinearGradientShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        if self.degenerate {
            out.fill(self.ramp.last_color());
            return;
        }
        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (lx0, ly0) = self.inv_transform.transform_point(px0, py);
        let mut t = ((lx0 - self.x0) * self.dx + (ly0 - self.y0) * self.dy) * self.inv_len_sq;
        let dt_dx =
            (self.inv_transform.a * self.dx + self.inv_transform.b * self.dy) * self.inv_len_sq;

        for dst in out.iter_mut() {
            *dst = self.ramp.sample(t);
            t += dt_dx;
        }
    }
}

/// Two-point conical radial gradient shader `(x0, y0, r0) -> (x1, y1, r1)` supporting both
/// general two-point conical cylinders/cones and standard focal-point radial gradients.
#[derive(Debug, Clone, PartialEq)]
pub struct RadialGradientShader {
    x0: f64,
    y0: f64,
    r0: f64,
    cdx: f64,
    cdy: f64,
    dr: f64,
    quad_a: f64,
    ramp: GradientRamp,
    inv_transform: Transform2D,
}

impl RadialGradientShader {
    /// Construct a general two-point conical gradient from start circle `(x0, y0, r0)`
    /// to end circle `(x1, y1, r1)`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_two_point(
        x0: f64,
        y0: f64,
        r0: f64,
        x1: f64,
        y1: f64,
        r1: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        let r0 = r0.max(0.0);
        let r1 = r1.max(0.0);
        let cdx = x1 - x0;
        let cdy = y1 - y0;
        let dr = r1 - r0;
        let quad_a = cdx * cdx + cdy * cdy - dr * dr;
        Self {
            x0,
            y0,
            r0,
            cdx,
            cdy,
            dr,
            quad_a,
            ramp: GradientRamp::new(stops, spread),
            inv_transform: Transform2D::identity(),
        }
    }

    /// Construct a focal-point radial gradient (`(fx, fy, 0) -> (cx, cy, r)`), matching
    /// [`crate::paint::PaintBrush::RadialGradient`].
    pub fn from_focal(
        cx: f64,
        cy: f64,
        r: f64,
        fx: f64,
        fy: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        Self::new_two_point(fx, fy, 0.0, cx, cy, r.max(0.0), stops, spread)
    }

    pub fn with_inv_transform(mut self, inv_transform: Transform2D) -> Self {
        self.inv_transform = inv_transform;
        self
    }

    /// Solve the two-point conical quadratic for the largest valid `t` where `r0 + t * dr >= 0`.
    #[inline]
    pub fn eval_t(&self, px: f64, py: f64) -> Option<f64> {
        let (lx, ly) = self.inv_transform.transform_point(px, py);
        self.solve_local(lx, ly)
    }

    #[inline]
    fn solve_local(&self, lx: f64, ly: f64) -> Option<f64> {
        let px0 = lx - self.x0;
        let py0 = ly - self.y0;
        let b = px0 * self.cdx + py0 * self.cdy + self.r0 * self.dr;
        let c = px0 * px0 + py0 * py0 - self.r0 * self.r0;

        if self.quad_a.abs() <= 1e-12 {
            // Degenerate parabolic/linear case: -2*B*t + C = 0.
            if b.abs() <= 1e-12 {
                return None;
            }
            let t = c / (2.0 * b);
            if self.r0 + t * self.dr >= -1e-9 {
                return Some(t);
            }
            return None;
        }

        let disc = b * b - self.quad_a * c;
        if disc < 0.0 {
            return None;
        }
        let sqrt_d = disc.sqrt();
        let inv_a = 1.0 / self.quad_a;
        let t1 = (b + sqrt_d) * inv_a;
        let t2 = (b - sqrt_d) * inv_a;
        let (t_hi, t_lo) = if t1 >= t2 { (t1, t2) } else { (t2, t1) };

        if self.r0 + t_hi * self.dr >= -1e-9 {
            Some(t_hi)
        } else if self.r0 + t_lo * self.dr >= -1e-9 {
            Some(t_lo)
        } else {
            None
        }
    }
}

impl FragmentShader for RadialGradientShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        // Degenerate zero-radius concentric circles -> last stop color.
        if self.cdx.abs() <= 1e-12
            && self.cdy.abs() <= 1e-12
            && self.r0 <= 1e-12
            && self.dr.abs() <= 1e-12
        {
            out.fill(self.ramp.last_color());
            return;
        }

        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (mut lx, mut ly) = self.inv_transform.transform_point(px0, py);
        let step_x = self.inv_transform.a;
        let step_y = self.inv_transform.b;

        for dst in out.iter_mut() {
            *dst = match self.solve_local(lx, ly) {
                Some(t) => self.ramp.sample(t),
                None => 0,
            };
            lx += step_x;
            ly += step_y;
        }
    }
}

/// Angular sweep (conical) gradient shader around `(cx, cy)` with configurable start/sweep angles
/// and `Pad` / `Reflect` / `Repeat` spread modes.
#[derive(Debug, Clone, PartialEq)]
pub struct SweepConicalShader {
    cx: f64,
    cy: f64,
    start_angle_rad: f64,
    inv_sweep_rad: f64,
    ramp: GradientRamp,
    inv_transform: Transform2D,
}

impl SweepConicalShader {
    /// Construct a full-360° sweep conical gradient starting at `start_angle_rad` (radians).
    pub fn new(
        cx: f64,
        cy: f64,
        start_angle_rad: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        Self::new_with_sweep(cx, cy, start_angle_rad, TAU, stops, spread)
    }

    /// Construct a sweep conical gradient from `start_angle_deg` (degrees, matching `PaintBrush::ConicalGradient`).
    pub fn from_degrees(
        cx: f64,
        cy: f64,
        start_angle_deg: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        Self::new_with_sweep(cx, cy, start_angle_deg.to_radians(), TAU, stops, spread)
    }

    /// Construct a sweep conical gradient spanning `sweep_angle_rad` radians (e.g. `PI` for 180°,
    /// with the rest of the circle governed by `spread`).
    pub fn new_with_sweep(
        cx: f64,
        cy: f64,
        start_angle_rad: f64,
        sweep_angle_rad: f64,
        stops: &[GradientStop],
        spread: SpreadMode,
    ) -> Self {
        let sweep = if sweep_angle_rad.is_finite() && sweep_angle_rad.abs() > 1e-12 {
            sweep_angle_rad
        } else {
            TAU
        };
        Self {
            cx,
            cy,
            start_angle_rad,
            inv_sweep_rad: 1.0 / sweep,
            ramp: GradientRamp::new(stops, spread),
            inv_transform: Transform2D::identity(),
        }
    }

    pub fn with_inv_transform(mut self, inv_transform: Transform2D) -> Self {
        self.inv_transform = inv_transform;
        self
    }

    #[inline]
    pub fn eval_t(&self, px: f64, py: f64) -> f64 {
        let (lx, ly) = self.inv_transform.transform_point(px, py);
        let angle = (ly - self.cy).atan2(lx - self.cx);
        let rel = (angle - self.start_angle_rad).rem_euclid(TAU);
        rel * self.inv_sweep_rad
    }
}

impl FragmentShader for SweepConicalShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (mut lx, mut ly) = self.inv_transform.transform_point(px0, py);
        let step_x = self.inv_transform.a;
        let step_y = self.inv_transform.b;

        for dst in out.iter_mut() {
            let angle = (ly - self.cy).atan2(lx - self.cx);
            let rel = (angle - self.start_angle_rad).rem_euclid(TAU);
            let t = rel * self.inv_sweep_rad;
            *dst = self.ramp.sample(t);
            lx += step_x;
            ly += step_y;
        }
    }
}

/// Square (Chebyshev / $L_\infty$ distance) gradient shader centered in `rect` with `t = 0` at center,
/// `t = 1` along the rectangle boundary, and `Pad` / `Reflect` / `Repeat` spread modes outside.
#[derive(Debug, Clone, PartialEq)]
pub struct SquareGradientShader {
    cx: f64,
    cy: f64,
    inv_hx: f64,
    inv_hy: f64,
    degenerate: bool,
    ramp: GradientRamp,
    inv_transform: Transform2D,
}

impl SquareGradientShader {
    pub fn new(rect: RectPx, stops: &[GradientStop], spread: SpreadMode) -> Self {
        let hx = rect.width * 0.5;
        let hy = rect.height * 0.5;
        let degenerate = !hx.is_finite() || !hy.is_finite() || hx <= 1e-12 || hy <= 1e-12;
        Self {
            cx: rect.x + hx,
            cy: rect.y + hy,
            inv_hx: if degenerate { 0.0 } else { 1.0 / hx },
            inv_hy: if degenerate { 0.0 } else { 1.0 / hy },
            degenerate,
            ramp: GradientRamp::new(stops, spread),
            inv_transform: Transform2D::identity(),
        }
    }

    pub fn with_inv_transform(mut self, inv_transform: Transform2D) -> Self {
        self.inv_transform = inv_transform;
        self
    }

    #[inline]
    pub fn eval_t(&self, px: f64, py: f64) -> f64 {
        let (lx, ly) = self.inv_transform.transform_point(px, py);
        let dx = ((lx - self.cx) * self.inv_hx).abs();
        let dy = ((ly - self.cy) * self.inv_hy).abs();
        dx.max(dy)
    }
}

impl FragmentShader for SquareGradientShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        if self.degenerate {
            out.fill(self.ramp.last_color());
            return;
        }
        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (mut lx, mut ly) = self.inv_transform.transform_point(px0, py);
        let step_x = self.inv_transform.a;
        let step_y = self.inv_transform.b;

        for dst in out.iter_mut() {
            let dx = ((lx - self.cx) * self.inv_hx).abs();
            let dy = ((ly - self.cy) * self.inv_hy).abs();
            *dst = self.ramp.sample(dx.max(dy));
            lx += step_x;
            ly += step_y;
        }
    }
}

/// Anti-aliased procedural hatch pattern shader supporting all 6 Hancom [`HatchStyle`] variants:
/// `Horizontal`, `Vertical`, `BackSlash`, `Slash`, `Cross`, and `CrossDiagonal`.
#[derive(Debug, Clone, PartialEq)]
pub struct HatchShader {
    style: HatchStyle,
    fg_premul: u32,
    bg_premul: u32,
    spacing_px: f64,
    half_width_px: f64,
    inv_transform: Transform2D,
}

impl HatchShader {
    /// Construct a hatch shader with spacing and line width specified in CSS pixels.
    pub fn new_px(
        style: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_px: f64,
        line_width_px: f64,
    ) -> Self {
        let spacing = if spacing_px.is_finite() && spacing_px > 0.5 {
            spacing_px
        } else {
            6.0
        };
        let lw = if line_width_px.is_finite() && line_width_px > 0.0 {
            line_width_px
        } else {
            1.0
        };
        Self {
            style,
            fg_premul: premultiply_color(fg),
            bg_premul: bg.map_or(0, premultiply_color),
            spacing_px: spacing,
            half_width_px: lw * 0.5,
            inv_transform: Transform2D::identity(),
        }
    }

    /// Construct a hatch shader from point measurements (matching `PaintBrush::HatchPattern`).
    pub fn from_pt(
        style: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    ) -> Self {
        Self::new_px(
            style,
            fg,
            bg,
            (spacing_pt * PT_TO_PX).max(1.5),
            (line_width_pt * PT_TO_PX).max(0.5),
        )
    }

    pub fn with_inv_transform(mut self, inv_transform: Transform2D) -> Self {
        self.inv_transform = inv_transform;
        self
    }

    /// Exact 1D analytical box-filter coverage of a periodic line of half-width `hw` at distance `d`.
    #[inline(always)]
    fn periodic_line_coverage(&self, coord: f64) -> f64 {
        let s = self.spacing_px;
        let r = coord.rem_euclid(s);
        let d = r.min(s - r);
        let hw = self.half_width_px;
        let lo = (d - 0.5).max(-hw);
        let hi = (d + 0.5).min(hw);
        (hi - lo).clamp(0.0, 1.0)
    }

    /// Compute analytical foreground hatch coverage in `[0.0, 1.0]` at local point `(lx, ly)`.
    #[inline]
    pub fn coverage_at_local(&self, lx: f64, ly: f64) -> f64 {
        match self.style {
            HatchStyle::Horizontal => self.periodic_line_coverage(ly - 0.5),
            HatchStyle::Vertical => self.periodic_line_coverage(lx - 0.5),
            HatchStyle::BackSlash => self.periodic_line_coverage((lx - ly) * FRAC_1_SQRT_2),
            HatchStyle::Slash => self.periodic_line_coverage((lx + ly) * FRAC_1_SQRT_2),
            HatchStyle::Cross => {
                let ch = self.periodic_line_coverage(ly - 0.5);
                let cv = self.periodic_line_coverage(lx - 0.5);
                ch + cv - ch * cv
            }
            HatchStyle::CrossDiagonal => {
                let c1 = self.periodic_line_coverage((lx - ly) * FRAC_1_SQRT_2);
                let c2 = self.periodic_line_coverage((lx + ly) * FRAC_1_SQRT_2);
                c1 + c2 - c1 * c2
            }
        }
    }
}

impl FragmentShader for HatchShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (mut lx, mut ly) = self.inv_transform.transform_point(px0, py);
        let step_x = self.inv_transform.a;
        let step_y = self.inv_transform.b;

        for dst in out.iter_mut() {
            let cov = self.coverage_at_local(lx, ly);
            let cov_u8 = (cov * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            *dst = if cov_u8 == 0 {
                self.bg_premul
            } else if cov_u8 == 255 {
                src_over_premul(self.fg_premul, self.bg_premul)
            } else {
                src_over_premul(modulate_premul(self.fg_premul, cov_u8), self.bg_premul)
            };
            lx += step_x;
            ly += step_y;
        }
    }
}

/// Texture sampling filter for [`ImagePatternShader`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageFilterMode {
    Nearest,
    #[default]
    Bilinear,
}

/// Affine-transformed image pattern shader supporting Nearest and Bilinear filtering,
/// independent X/Y [`SpreadMode`]s (or transparent out-of-bounds clamping), and opacity.
#[derive(Debug, Clone, PartialEq)]
pub struct ImagePatternShader {
    width: u32,
    height: u32,
    pixels_premul: Vec<u32>,
    filter: ImageFilterMode,
    spread_x: SpreadMode,
    spread_y: SpreadMode,
    clamp_transparent_outside: bool,
    opacity_u8: u8,
    inv_transform: Transform2D,
}

impl ImagePatternShader {
    /// Construct from straight RGBA8 bytes (`width * height * 4` bytes), premultiplying once upfront.
    pub fn from_rgba8(
        width: u32,
        height: u32,
        rgba: &[u8],
        filter: ImageFilterMode,
        spread_x: SpreadMode,
        spread_y: SpreadMode,
        inv_transform: Transform2D,
    ) -> Self {
        let count = width as usize * height as usize;
        let mut pixels_premul = Vec::with_capacity(count);
        for chunk in rgba.as_chunks::<4>().0.iter().take(count) {
            pixels_premul.push(premultiply_rgba(chunk[0], chunk[1], chunk[2], chunk[3]));
        }
        pixels_premul.resize(count, 0);
        Self {
            width,
            height,
            pixels_premul,
            filter,
            spread_x,
            spread_y,
            clamp_transparent_outside: false,
            opacity_u8: 255,
            inv_transform,
        }
    }

    /// Construct directly from premultiplied `u32` pixels.
    pub fn from_premul(
        width: u32,
        height: u32,
        pixels_premul: Vec<u32>,
        filter: ImageFilterMode,
        spread_x: SpreadMode,
        spread_y: SpreadMode,
        inv_transform: Transform2D,
    ) -> Self {
        let count = width as usize * height as usize;
        let mut pixels = pixels_premul;
        pixels.resize(count, 0);
        Self {
            width,
            height,
            pixels_premul: pixels,
            filter,
            spread_x,
            spread_y,
            clamp_transparent_outside: false,
            opacity_u8: 255,
            inv_transform,
        }
    }

    /// Construct using a forward image-to-canvas `Transform2D` (automatically inverted).
    pub fn with_forward_transform(mut self, forward: &Transform2D) -> Option<Self> {
        self.inv_transform = forward.invert()?;
        Some(self)
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity_u8 = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        self
    }

    /// When enabled, samples outside `[0, width) × [0, height)` evaluate to transparent (`0`)
    /// rather than tiling or padding edge texels.
    pub fn with_transparent_outside(mut self, enabled: bool) -> Self {
        self.clamp_transparent_outside = enabled;
        self
    }

    #[inline(always)]
    fn wrap_coord(coord: i64, dim: i64, spread: SpreadMode) -> usize {
        match spread {
            SpreadMode::Pad => coord.clamp(0, dim - 1) as usize,
            SpreadMode::Repeat => coord.rem_euclid(dim) as usize,
            SpreadMode::Reflect => {
                let period = dim * 2;
                let m = coord.rem_euclid(period);
                if m >= dim {
                    (period - 1 - m) as usize
                } else {
                    m as usize
                }
            }
        }
    }

    #[inline(always)]
    fn fetch_wrapped(&self, ix: i64, iy: i64) -> u32 {
        let w = i64::from(self.width);
        let h = i64::from(self.height);
        let sx = Self::wrap_coord(ix, w, self.spread_x);
        let sy = Self::wrap_coord(iy, h, self.spread_y);
        self.pixels_premul[sy * self.width as usize + sx]
    }

    #[inline]
    fn sample_local(&self, u: f64, v: f64) -> u32 {
        if self.width == 0 || self.height == 0 || !u.is_finite() || !v.is_finite() {
            return 0;
        }
        if self.clamp_transparent_outside
            && (u < 0.0 || u >= f64::from(self.width) || v < 0.0 || v >= f64::from(self.height))
        {
            return 0;
        }

        let raw = match self.filter {
            ImageFilterMode::Nearest => {
                let ix = u.floor() as i64;
                let iy = v.floor() as i64;
                self.fetch_wrapped(ix, iy)
            }
            ImageFilterMode::Bilinear => {
                let fx = u - 0.5;
                let fy = v - 0.5;
                let x0 = fx.floor() as i64;
                let y0 = fy.floor() as i64;
                let tx = fx - x0 as f64;
                let ty = fy - y0 as f64;

                let (c00, c10, c01, c11) = if self.clamp_transparent_outside {
                    let w = i64::from(self.width);
                    let h = i64::from(self.height);
                    let sx0 = x0.clamp(0, w - 1) as usize;
                    let sx1 = (x0 + 1).clamp(0, w - 1) as usize;
                    let sy0 = y0.clamp(0, h - 1) as usize;
                    let sy1 = (y0 + 1).clamp(0, h - 1) as usize;
                    let stride = self.width as usize;
                    (
                        self.pixels_premul[sy0 * stride + sx0],
                        self.pixels_premul[sy0 * stride + sx1],
                        self.pixels_premul[sy1 * stride + sx0],
                        self.pixels_premul[sy1 * stride + sx1],
                    )
                } else {
                    (
                        self.fetch_wrapped(x0, y0),
                        self.fetch_wrapped(x0 + 1, y0),
                        self.fetch_wrapped(x0, y0 + 1),
                        self.fetch_wrapped(x0 + 1, y0 + 1),
                    )
                };
                bilerp_premul(c00, c10, c01, c11, tx, ty)
            }
        };

        if self.opacity_u8 == 255 {
            raw
        } else {
            modulate_premul(raw, self.opacity_u8)
        }
    }
}

#[inline]
fn bilerp_premul(c00: u32, c10: u32, c01: u32, c11: u32, tx: f64, ty: f64) -> u32 {
    let wx0 = 1.0 - tx;
    let wy0 = 1.0 - ty;
    let w00 = wx0 * wy0;
    let w10 = tx * wy0;
    let w01 = wx0 * ty;
    let w11 = tx * ty;

    let (r00, g00, b00, a00) = unpack_premul(c00);
    let (r10, g10, b10, a10) = unpack_premul(c10);
    let (r01, g01, b01, a01) = unpack_premul(c01);
    let (r11, g11, b11, a11) = unpack_premul(c11);

    let a = (f64::from(a00) * w00
        + f64::from(a10) * w10
        + f64::from(a01) * w01
        + f64::from(a11) * w11
        + 0.5)
        .clamp(0.0, 255.0) as u8;
    let r = ((f64::from(r00) * w00
        + f64::from(r10) * w10
        + f64::from(r01) * w01
        + f64::from(r11) * w11
        + 0.5)
        .clamp(0.0, 255.0) as u8)
        .min(a);
    let g = ((f64::from(g00) * w00
        + f64::from(g10) * w10
        + f64::from(g01) * w01
        + f64::from(g11) * w11
        + 0.5)
        .clamp(0.0, 255.0) as u8)
        .min(a);
    let b = ((f64::from(b00) * w00
        + f64::from(b10) * w10
        + f64::from(b01) * w01
        + f64::from(b11) * w11
        + 0.5)
        .clamp(0.0, 255.0) as u8)
        .min(a);

    pack_premul(r, g, b, a)
}

impl FragmentShader for ImagePatternShader {
    fn shade_span(&self, x_start: u32, y: u32, out: &mut [u32]) {
        if out.is_empty() {
            return;
        }
        if self.width == 0 || self.height == 0 || self.opacity_u8 == 0 {
            out.fill(0);
            return;
        }
        let py = f64::from(y) + 0.5;
        let px0 = f64::from(x_start) + 0.5;
        let (mut u, mut v) = self.inv_transform.transform_point(px0, py);
        let step_u = self.inv_transform.a;
        let step_v = self.inv_transform.b;

        for dst in out.iter_mut() {
            *dst = self.sample_local(u, v);
            u += step_u;
            v += step_v;
        }
    }
}

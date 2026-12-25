//! 2D/3D Shape Visual Effects Engine: separable Gaussian & box blur RGBA kernels,
//! outer/inner/perspective drop shadows, soft edges, outer glow, mirror reflection with
//! alpha fade, and 3D bevel/extrusion geometry with Phong directional facet shading.

use crate::paint::LineJoin;
use crate::paint::{FillRule, PaintBrush, PaintColor, PaintCommand, VectorPath};
use crate::renderer::shapes::presets::boolean_ops::{
    WindingOrder, normalize_winding, offset_polygon, point_in_polygon_even_odd,
    polygon_winding_number,
};

// ── Straight-Alpha RGBA8 Surface ─────────────────────────────────────────────

/// Deterministic, WASM-safe straight-alpha RGBA8 pixel surface for 2D/3D shape effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaSurface {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaSurface {
    /// Allocate a fully transparent `width x height` surface.
    pub fn new_transparent(width: u32, height: u32) -> Self {
        let len = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        Self {
            width,
            height,
            pixels: vec![0u8; len],
        }
    }

    /// Construct from an existing pixel buffer, padding or truncating to `width * height * 4`.
    pub fn from_pixels(width: u32, height: u32, mut pixels: Vec<u8>) -> Self {
        let expected = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        pixels.resize(expected, 0);
        Self {
            width,
            height,
            pixels,
        }
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        if x >= self.width || y >= self.height {
            return [0, 0, 0, 0];
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        [
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ]
    }

    #[inline]
    pub fn set_pixel(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let idx = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        self.pixels[idx..idx + 4].copy_from_slice(&rgba);
    }

    /// Porter-Duff SrcOver composite of `src` onto `self` at integer offset `(dst_x, dst_y)`.
    pub fn composite_over(&mut self, src: &Self, dst_x: i32, dst_y: i32) {
        for sy in 0..src.height {
            let dy = sy as i32 + dst_y;
            if dy < 0 || dy >= self.height as i32 {
                continue;
            }
            for sx in 0..src.width {
                let dx = sx as i32 + dst_x;
                if dx < 0 || dx >= self.width as i32 {
                    continue;
                }
                let s = src.get_pixel(sx, sy);
                if s[3] == 0 {
                    continue;
                }
                let d = self.get_pixel(dx as u32, dy as u32);
                self.set_pixel(dx as u32, dy as u32, blend_src_over(s, d));
            }
        }
    }

    /// Count pixels with alpha > 0.
    pub fn count_non_transparent(&self) -> usize {
        self.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] > 0)
            .count()
    }

    /// Sum of all alpha values across the surface.
    pub fn alpha_sum(&self) -> u64 {
        self.pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[3]))
            .sum()
    }
}

#[inline]
fn blend_src_over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    if src[3] == 255 || dst[3] == 0 {
        return src;
    }
    if src[3] == 0 {
        return dst;
    }
    let sa = f64::from(src[3]) / 255.0;
    let da = f64::from(dst[3]) / 255.0;
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return [0, 0, 0, 0];
    }
    let mix = |sc: u8, dc: u8| -> u8 {
        let premul = f64::from(sc) * sa + f64::from(dc) * da * (1.0 - sa);
        (premul / out_a).clamp(0.0, 255.0).round() as u8
    };
    [
        mix(src[0], dst[0]),
        mix(src[1], dst[1]),
        mix(src[2], dst[2]),
        (out_a * 255.0).clamp(0.0, 255.0).round() as u8,
    ]
}

// ── Path Rasterizer (2x2 Supersampled Anti-Aliased Coverage) ─────────────────

/// Rasterize a [`VectorPath`] into an 8-bit coverage mask (`width * height`) using 2x2 subpixel
/// supersampling in local coordinates shifted by `(origin_x, origin_y)`.
pub fn rasterize_path_alpha(
    path: &VectorPath,
    width: u32,
    height: u32,
    origin_x: f64,
    origin_y: f64,
    fill_rule: FillRule,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut alpha = vec![0u8; w.saturating_mul(h)];
    if w == 0 || h == 0 || path.is_empty() {
        return alpha;
    }
    let contours: Vec<Vec<(f64, f64)>> = path
        .flatten(0.35)
        .into_iter()
        .filter(|c| c.len() >= 3)
        .collect();
    if contours.is_empty() {
        return alpha;
    }

    const OFFSETS: [(f64, f64); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];
    for py in 0..h {
        for px in 0..w {
            let mut hits = 0u32;
            for &(ox, oy) in &OFFSETS {
                let pt = (origin_x + (px as f64) + ox, origin_y + (py as f64) + oy);
                let inside = match fill_rule {
                    FillRule::EvenOdd => {
                        let mut odd = false;
                        for c in &contours {
                            if point_in_polygon_even_odd(pt, c) {
                                odd = !odd;
                            }
                        }
                        odd
                    }
                    FillRule::NonZero => {
                        let mut wn = 0i32;
                        for c in &contours {
                            wn += polygon_winding_number(pt, c);
                        }
                        wn != 0
                    }
                };
                if inside {
                    hits += 1;
                }
            }
            alpha[py * w + px] = ((hits * 255 + 2) / 4) as u8;
        }
    }
    alpha
}

/// Rasterize a [`VectorPath`] filled with solid `color` into an [`RgbaSurface`].
pub fn rasterize_path_rgba(
    path: &VectorPath,
    width: u32,
    height: u32,
    origin_x: f64,
    origin_y: f64,
    color: PaintColor,
    fill_rule: FillRule,
) -> RgbaSurface {
    let mask = rasterize_path_alpha(path, width, height, origin_x, origin_y, fill_rule);
    let mut surf = RgbaSurface::new_transparent(width, height);
    for (i, &cov) in mask.iter().enumerate() {
        if cov == 0 {
            continue;
        }
        let a = ((u32::from(cov) * u32::from(color.a) + 127) / 255) as u8;
        let idx = i * 4;
        surf.pixels[idx] = color.r;
        surf.pixels[idx + 1] = color.g;
        surf.pixels[idx + 2] = color.b;
        surf.pixels[idx + 3] = a;
    }
    surf
}

// ── Separable Gaussian & Box Blur Kernels ────────────────────────────────────

/// Generate a normalized symmetric 1D Gaussian kernel for `sigma > 0`.
pub fn gaussian_kernel_1d(sigma: f64) -> Vec<f64> {
    if !sigma.is_finite() || sigma <= 1e-4 {
        return vec![1.0];
    }
    let radius = (3.0 * sigma).ceil().clamp(1.0, 64.0) as usize;
    let len = radius * 2 + 1;
    let mut kernel = Vec::with_capacity(len);
    let inv_2sig2 = 1.0 / (2.0 * sigma * sigma);
    let mut sum = 0.0;
    for i in 0..len {
        let d = (i as isize - radius as isize) as f64;
        let w = (-d * d * inv_2sig2).exp();
        kernel.push(w);
        sum += w;
    }
    for w in &mut kernel {
        *w /= sum;
    }
    kernel
}

/// Apply a 2-pass separable Gaussian blur in premultiplied-alpha RGBA space.
pub fn gaussian_blur_rgba(surface: &RgbaSurface, sigma: f64) -> RgbaSurface {
    if surface.width == 0 || surface.height == 0 || !sigma.is_finite() || sigma <= 0.05 {
        return surface.clone();
    }
    let kernel = gaussian_kernel_1d(sigma);
    let radius = (kernel.len() / 2) as isize;
    let w = surface.width as usize;
    let h = surface.height as usize;

    // Convert to premultiplied float buffer
    let mut src_f = vec![[0.0_f64; 4]; w * h];
    for (slot, p) in src_f
        .iter_mut()
        .zip(surface.pixels.as_chunks::<4>().0.iter())
    {
        let a = f64::from(p[3]) / 255.0;
        *slot = [
            f64::from(p[0]) * a,
            f64::from(p[1]) * a,
            f64::from(p[2]) * a,
            a,
        ];
    }

    // Horizontal pass
    let mut tmp = vec![[0.0_f64; 4]; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f64; 4];
            for (k_idx, &kw) in kernel.iter().enumerate() {
                let sx = x as isize + k_idx as isize - radius;
                if sx >= 0 && sx < w as isize {
                    let s = src_f[row + sx as usize];
                    acc[0] += s[0] * kw;
                    acc[1] += s[1] * kw;
                    acc[2] += s[2] * kw;
                    acc[3] += s[3] * kw;
                }
            }
            tmp[row + x] = acc;
        }
    }

    // Vertical pass + unpremultiply back to straight RGBA8
    let mut out = RgbaSurface::new_transparent(surface.width, surface.height);
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f64; 4];
            for (k_idx, &kw) in kernel.iter().enumerate() {
                let sy = y as isize + k_idx as isize - radius;
                if sy >= 0 && sy < h as isize {
                    let s = tmp[sy as usize * w + x];
                    acc[0] += s[0] * kw;
                    acc[1] += s[1] * kw;
                    acc[2] += s[2] * kw;
                    acc[3] += s[3] * kw;
                }
            }
            let a = acc[3].clamp(0.0, 1.0);
            let idx = (y * w + x) * 4;
            if a > 1e-6 {
                out.pixels[idx] = (acc[0] / a).clamp(0.0, 255.0).round() as u8;
                out.pixels[idx + 1] = (acc[1] / a).clamp(0.0, 255.0).round() as u8;
                out.pixels[idx + 2] = (acc[2] / a).clamp(0.0, 255.0).round() as u8;
                out.pixels[idx + 3] = (a * 255.0).clamp(0.0, 255.0).round() as u8;
            }
        }
    }
    out
}

/// Apply a fast separable multi-pass box blur (`passes = 3` closely approximates Gaussian).
pub fn box_blur_rgba(surface: &RgbaSurface, radius: u32, passes: u32) -> RgbaSurface {
    if surface.width == 0 || surface.height == 0 || radius == 0 || passes == 0 {
        return surface.clone();
    }
    let w = surface.width as usize;
    let h = surface.height as usize;
    let r = (radius.min(64)) as isize;
    let inv_win = 1.0 / ((2 * r + 1) as f64);

    let mut cur = vec![[0.0_f64; 4]; w * h];
    for (slot, p) in cur.iter_mut().zip(surface.pixels.as_chunks::<4>().0.iter()) {
        let a = f64::from(p[3]) / 255.0;
        *slot = [
            f64::from(p[0]) * a,
            f64::from(p[1]) * a,
            f64::from(p[2]) * a,
            a,
        ];
    }
    let mut tmp = vec![[0.0_f64; 4]; w * h];

    for _ in 0..passes.min(6) {
        // Horizontal sliding window
        for y in 0..h {
            let row = y * w;
            let mut sum = [0.0_f64; 4];
            for dx in -r..=r {
                if dx >= 0 && dx < w as isize {
                    let s = cur[row + dx as usize];
                    for c in 0..4 {
                        sum[c] += s[c];
                    }
                }
            }
            for x in 0..w {
                for c in 0..4 {
                    tmp[row + x][c] = sum[c] * inv_win;
                }
                let out_x = x as isize - r;
                let in_x = x as isize + r + 1;
                if out_x >= 0 && out_x < w as isize {
                    let s = cur[row + out_x as usize];
                    for c in 0..4 {
                        sum[c] -= s[c];
                    }
                }
                if in_x >= 0 && in_x < w as isize {
                    let s = cur[row + in_x as usize];
                    for c in 0..4 {
                        sum[c] += s[c];
                    }
                }
            }
        }

        // Vertical sliding window
        for x in 0..w {
            let mut sum = [0.0_f64; 4];
            for dy in -r..=r {
                if dy >= 0 && dy < h as isize {
                    let s = tmp[dy as usize * w + x];
                    for c in 0..4 {
                        sum[c] += s[c];
                    }
                }
            }
            for y in 0..h {
                for c in 0..4 {
                    cur[y * w + x][c] = sum[c] * inv_win;
                }
                let out_y = y as isize - r;
                let in_y = y as isize + r + 1;
                if out_y >= 0 && out_y < h as isize {
                    let s = tmp[out_y as usize * w + x];
                    for c in 0..4 {
                        sum[c] -= s[c];
                    }
                }
                if in_y >= 0 && in_y < h as isize {
                    let s = tmp[in_y as usize * w + x];
                    for c in 0..4 {
                        sum[c] += s[c];
                    }
                }
            }
        }
    }

    let mut out = RgbaSurface::new_transparent(surface.width, surface.height);
    for (i, px) in cur.iter().enumerate() {
        let a = px[3].clamp(0.0, 1.0);
        if a > 1e-6 {
            let idx = i * 4;
            out.pixels[idx] = (px[0] / a).clamp(0.0, 255.0).round() as u8;
            out.pixels[idx + 1] = (px[1] / a).clamp(0.0, 255.0).round() as u8;
            out.pixels[idx + 2] = (px[2] / a).clamp(0.0, 255.0).round() as u8;
            out.pixels[idx + 3] = (a * 255.0).clamp(0.0, 255.0).round() as u8;
        }
    }
    out
}

fn dilate_alpha(alpha: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    if radius == 0 || width == 0 || height == 0 {
        return alpha.to_vec();
    }
    let r = radius.min(32) as isize;
    let mut horiz = vec![0u8; width * height];
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            let mut mx = 0u8;
            for dx in -r..=r {
                let sx = x as isize + dx;
                if sx >= 0 && sx < width as isize {
                    mx = mx.max(alpha[row + sx as usize]);
                }
            }
            horiz[row + x] = mx;
        }
    }
    let mut out = vec![0u8; width * height];
    for y in 0..height {
        for x in 0..width {
            let mut mx = 0u8;
            for dy in -r..=r {
                let sy = y as isize + dy;
                if sy >= 0 && sy < height as isize {
                    mx = mx.max(horiz[sy as usize * width + x]);
                }
            }
            out[y * width + x] = mx;
        }
    }
    out
}

fn tint_alpha_surface(alpha: &[u8], width: u32, height: u32, color: PaintColor) -> RgbaSurface {
    let mut surf = RgbaSurface::new_transparent(width, height);
    let ca = u32::from(color.a);
    for (i, &a) in alpha.iter().enumerate() {
        if a == 0 {
            continue;
        }
        let idx = i * 4;
        surf.pixels[idx] = color.r;
        surf.pixels[idx + 1] = color.g;
        surf.pixels[idx + 2] = color.b;
        surf.pixels[idx + 3] = ((u32::from(a) * ca + 127) / 255) as u8;
    }
    surf
}

// ── Drop Shadows (Outer, Inner, Perspective) ─────────────────────────────────

/// Outer drop shadow parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OuterShadowSpec {
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub spread: f64,
    pub color: PaintColor,
    pub use_box_blur: bool,
}

impl Default for OuterShadowSpec {
    fn default() -> Self {
        Self {
            offset_x: 4.0,
            offset_y: 4.0,
            blur_radius: 4.0,
            spread: 0.0,
            color: PaintColor::rgba(0, 0, 0, 128),
            use_box_blur: false,
        }
    }
}

/// Render an outer drop shadow behind `shape` using separable Gaussian or 3-pass box blur.
pub fn render_outer_shadow(shape: &RgbaSurface, spec: &OuterShadowSpec) -> RgbaSurface {
    let w = shape.width as usize;
    let h = shape.height as usize;
    let mut alpha: Vec<u8> = shape
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[3])
        .collect();
    if spec.spread > 0.5 {
        alpha = dilate_alpha(&alpha, w, h, spec.spread.round() as usize);
    }
    let tinted = tint_alpha_surface(&alpha, shape.width, shape.height, spec.color);
    let blurred = if spec.use_box_blur {
        let r = (spec.blur_radius * 0.6).round().max(1.0) as u32;
        box_blur_rgba(&tinted, r, 3)
    } else {
        gaussian_blur_rgba(&tinted, (spec.blur_radius * 0.5).max(0.0))
    };

    let mut out = RgbaSurface::new_transparent(shape.width, shape.height);
    out.composite_over(
        &blurred,
        spec.offset_x.round() as i32,
        spec.offset_y.round() as i32,
    );
    out.composite_over(shape, 0, 0);
    out
}

/// Inner shadow parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InnerShadowSpec {
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub color: PaintColor,
}

impl Default for InnerShadowSpec {
    fn default() -> Self {
        Self {
            offset_x: 3.0,
            offset_y: 3.0,
            blur_radius: 4.0,
            color: PaintColor::rgba(0, 0, 0, 140),
        }
    }
}

/// Render an inner shadow strictly clipped inside `shape`'s alpha silhouette.
pub fn render_inner_shadow(shape: &RgbaSurface, spec: &InnerShadowSpec) -> RgbaSurface {
    let w = shape.width as i32;
    let h = shape.height as i32;
    let dx = spec.offset_x.round() as i32;
    let dy = spec.offset_y.round() as i32;

    // Inverted shifted alpha mask: 255 outside shifted silhouette, 0 inside.
    let mut inv_surf = RgbaSurface::new_transparent(shape.width, shape.height);
    for y in 0..h {
        for x in 0..w {
            let sx = x - dx;
            let sy = y - dy;
            let src_a = if sx >= 0 && sx < w && sy >= 0 && sy < h {
                shape.get_pixel(sx as u32, sy as u32)[3]
            } else {
                0
            };
            let inv_a = 255u8.saturating_sub(src_a);
            inv_surf.set_pixel(
                x as u32,
                y as u32,
                [spec.color.r, spec.color.g, spec.color.b, inv_a],
            );
        }
    }

    let blurred = gaussian_blur_rgba(&inv_surf, (spec.blur_radius * 0.5).max(0.5));
    let mut out = shape.clone();
    let ca = f64::from(spec.color.a) / 255.0;

    for y in 0..shape.height {
        for x in 0..shape.width {
            let base = shape.get_pixel(x, y);
            if base[3] == 0 {
                continue;
            }
            let sh = blurred.get_pixel(x, y);
            // Clip shadow intensity to original shape alpha
            let sh_a = (f64::from(sh[3]) * ca * (f64::from(base[3]) / 255.0))
                .clamp(0.0, 255.0)
                .round() as u8;
            if sh_a > 0 {
                let over = [spec.color.r, spec.color.g, spec.color.b, sh_a];
                let mut blended = blend_src_over(over, base);
                blended[3] = base[3];
                out.set_pixel(x, y, blended);
            }
        }
    }
    out
}

/// Perspective ground-plane drop shadow parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerspectiveShadowSpec {
    /// Vertical compression factor (e.g. `0.35`).
    pub scale_y: f64,
    /// Horizontal skew per pixel of height above the baseline (e.g. `0.4`).
    pub skew_x: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius: f64,
    pub color: PaintColor,
    /// Distance falloff exponent (`>= 0.0`).
    pub fade_power: f64,
}

impl Default for PerspectiveShadowSpec {
    fn default() -> Self {
        Self {
            scale_y: 0.35,
            skew_x: 0.35,
            offset_x: 0.0,
            offset_y: 2.0,
            blur_radius: 4.0,
            color: PaintColor::rgba(0, 0, 0, 110),
            fade_power: 1.0,
        }
    }
}

/// Render a perspective skewed/compressed shadow anchored to the shape's bottom baseline.
pub fn render_perspective_shadow(shape: &RgbaSurface, spec: &PerspectiveShadowSpec) -> RgbaSurface {
    let w = shape.width;
    let h = shape.height;
    let mut base_y = 0u32;
    for y in 0..h {
        for x in 0..w {
            if shape.get_pixel(x, y)[3] > 0 {
                base_y = base_y.max(y);
            }
        }
    }
    if base_y == 0 && shape.count_non_transparent() == 0 {
        return shape.clone();
    }

    let sy = spec.scale_y.clamp(0.05, 1.5);
    let mut proj = RgbaSurface::new_transparent(w, h);
    let base_f = f64::from(base_y);

    for py in 0..h {
        let dy_from_base = f64::from(py) - (base_f + spec.offset_y);
        // Project upward rows downward (or upward) according to scale_y
        let src_dy = dy_from_base / sy;
        let src_y = base_f - src_dy.abs();
        if src_y < 0.0 || src_y >= f64::from(h) || dy_from_base < 0.0 {
            continue;
        }
        let dist_t = (dy_from_base / (f64::from(h) * sy).max(1.0)).clamp(0.0, 1.0);
        let fade = (1.0 - dist_t).powf(spec.fade_power.max(0.0));
        for px in 0..w {
            let src_x = f64::from(px) - spec.offset_x - spec.skew_x * dy_from_base;
            if src_x < 0.0 || src_x >= f64::from(w) {
                continue;
            }
            let sa = shape.get_pixel(src_x.floor() as u32, src_y.floor() as u32)[3];
            if sa > 0 {
                let a = (f64::from(sa) * (f64::from(spec.color.a) / 255.0) * fade)
                    .clamp(0.0, 255.0)
                    .round() as u8;
                proj.set_pixel(px, py, [spec.color.r, spec.color.g, spec.color.b, a]);
            }
        }
    }

    let blurred = gaussian_blur_rgba(&proj, (spec.blur_radius * 0.5).max(0.0));
    let mut out = blurred;
    out.composite_over(shape, 0, 0);
    out
}

// ── Soft Edges ───────────────────────────────────────────────────────────────

/// Soft-edge inward alpha feathering parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftEdgeSpec {
    pub radius: f64,
}

impl Default for SoftEdgeSpec {
    fn default() -> Self {
        Self { radius: 4.0 }
    }
}

/// Apply DrawingML-style soft-edge alpha feathering, dissolving shape borders smoothly inward.
pub fn apply_soft_edges(shape: &RgbaSurface, spec: &SoftEdgeSpec) -> RgbaSurface {
    if !spec.radius.is_finite() || spec.radius <= 0.1 {
        return shape.clone();
    }
    let w = shape.width;
    let h = shape.height;
    let alpha_surf = tint_alpha_surface(
        &shape
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| p[3])
            .collect::<Vec<_>>(),
        w,
        h,
        PaintColor::WHITE,
    );
    let blurred = gaussian_blur_rgba(&alpha_surf, (spec.radius * 0.55).max(0.5));
    let mut out = shape.clone();

    for y in 0..h {
        for x in 0..w {
            let base = shape.get_pixel(x, y);
            if base[3] == 0 {
                continue;
            }
            let ba = f64::from(blurred.get_pixel(x, y)[3]) / 255.0;
            // Remap blurred alpha [0.5 .. 1.0] -> [0.0 .. 1.0] with smoothstep for crisp inward feather.
            let t = ((ba - 0.5) * 2.0).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            let new_a = (f64::from(base[3]) * smooth).clamp(0.0, 255.0).round() as u8;
            out.set_pixel(x, y, [base[0], base[1], base[2], new_a]);
        }
    }
    out
}

// ── Outer Glow ───────────────────────────────────────────────────────────────

/// Outer glow halo parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OuterGlowSpec {
    pub radius: f64,
    pub color: PaintColor,
    /// Alpha amplification multiplier (default `1.35`).
    pub intensity: f64,
}

impl Default for OuterGlowSpec {
    fn default() -> Self {
        Self {
            radius: 6.0,
            color: PaintColor::rgba(255, 200, 40, 200),
            intensity: 1.35,
        }
    }
}

/// Render a luminous outer glow behind `shape`.
pub fn render_outer_glow(shape: &RgbaSurface, spec: &OuterGlowSpec) -> RgbaSurface {
    if !spec.radius.is_finite() || spec.radius <= 0.1 || spec.color.a == 0 {
        return shape.clone();
    }
    let w = shape.width as usize;
    let h = shape.height as usize;
    let raw_alpha: Vec<u8> = shape
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[3])
        .collect();
    let dil_r = (spec.radius * 0.35).round() as usize;
    let expanded = dilate_alpha(&raw_alpha, w, h, dil_r);
    let tinted = tint_alpha_surface(&expanded, shape.width, shape.height, spec.color);
    let mut halo = gaussian_blur_rgba(&tinted, (spec.radius * 0.5).max(0.5));

    let gain = spec.intensity.clamp(0.1, 4.0);
    for px in halo.pixels.as_chunks_mut::<4>().0 {
        if px[3] > 0 {
            px[3] = (f64::from(px[3]) * gain).clamp(0.0, 255.0).round() as u8;
        }
    }

    halo.composite_over(shape, 0, 0);
    halo
}

// ── Mirror Reflection ────────────────────────────────────────────────────────

/// Mirror reflection parameters (vertical flip + vertical alpha gradient fade).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReflectionSpec {
    /// Vertical gap in pixels between shape baseline and reflection start.
    pub distance_px: f64,
    /// Fraction of shape height to reflect (`(0.0, 1.0]`).
    pub fade_ratio: f64,
    /// Starting reflection opacity at top of reflection (`[0.0, 1.0]`).
    pub start_alpha: f64,
    /// Ending reflection opacity at bottom of reflection (`[0.0, 1.0]`).
    pub end_alpha: f64,
    /// Optional horizontal skew per reflected row.
    pub skew_x: f64,
    /// Optional blur sigma on reflection.
    pub blur_radius: f64,
}

impl Default for ReflectionSpec {
    fn default() -> Self {
        Self {
            distance_px: 2.0,
            fade_ratio: 0.55,
            start_alpha: 0.55,
            end_alpha: 0.0,
            skew_x: 0.0,
            blur_radius: 0.5,
        }
    }
}

/// Render `shape` with a vertically flipped mirror reflection fading downward beneath it.
pub fn render_reflection(shape: &RgbaSurface, spec: &ReflectionSpec) -> RgbaSurface {
    let w = shape.width;
    let h = shape.height;
    if w == 0 || h == 0 {
        return shape.clone();
    }

    // Find vertical opaque bounds of the source shape
    let mut min_y = h;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            if shape.get_pixel(x, y)[3] > 0 {
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                found = true;
            }
        }
    }
    if !found {
        return shape.clone();
    }

    let shape_h = max_y - min_y + 1;
    let refl_h = ((f64::from(shape_h) * spec.fade_ratio.clamp(0.05, 1.0)).ceil() as u32).max(1);
    let dist = spec.distance_px.max(0.0).round() as u32;
    let refl_start_y = max_y + 1 + dist;
    let out_h = h.max(refl_start_y + refl_h);

    let mut refl_layer = RgbaSurface::new_transparent(w, out_h);
    let sa = spec.start_alpha.clamp(0.0, 1.0);
    let ea = spec.end_alpha.clamp(0.0, 1.0);

    for row in 0..refl_h {
        let src_y = max_y.saturating_sub(row);
        if src_y < min_y {
            break;
        }
        let t = f64::from(row) / f64::from(refl_h.max(1));
        let alpha_scale = (sa + (ea - sa) * t).clamp(0.0, 1.0);
        let dy = refl_start_y + row;
        if dy >= out_h {
            break;
        }
        let x_shift = (spec.skew_x * f64::from(row)).round() as i32;
        for x in 0..w {
            let p = shape.get_pixel(x, src_y);
            if p[3] == 0 {
                continue;
            }
            let dx = x as i32 + x_shift;
            if dx < 0 || dx >= w as i32 {
                continue;
            }
            let new_a = (f64::from(p[3]) * alpha_scale).clamp(0.0, 255.0).round() as u8;
            refl_layer.set_pixel(dx as u32, dy, [p[0], p[1], p[2], new_a]);
        }
    }

    if spec.blur_radius > 0.1 {
        refl_layer = gaussian_blur_rgba(&refl_layer, spec.blur_radius * 0.5);
    }

    let mut out = RgbaSurface::new_transparent(w, out_h);
    out.composite_over(&refl_layer, 0, 0);
    out.composite_over(shape, 0, 0);
    out
}

// ── 3D Bevel / Extrusion Geometry & Phong Directional Lighting ───────────────

/// Cross-sectional height profile for 3D bevels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BevelProfile {
    Circle,
    Slope,
    Convex,
    Concave,
    HardEdge,
    Riblet,
}

impl BevelProfile {
    /// Evaluate normalized bevel height `h(t) in [0, 1]` for inward distance fraction `t in [0, 1]`.
    pub fn height_at(self, t: f64) -> f64 {
        let u = t.clamp(0.0, 1.0);
        match self {
            Self::Slope => u,
            Self::Circle => (1.0 - (1.0 - u) * (1.0 - u)).max(0.0).sqrt(),
            Self::Convex => (u * std::f64::consts::FRAC_PI_2).sin(),
            Self::Concave => 1.0 - (u * std::f64::consts::FRAC_PI_2).cos(),
            Self::HardEdge => {
                if u < 0.25 {
                    u * 4.0
                } else {
                    1.0
                }
            }
            Self::Riblet => {
                let base = u;
                let ripple = 0.12 * (u * std::f64::consts::TAU * 1.5).sin();
                (base + ripple).clamp(0.0, 1.0)
            }
        }
    }
}

/// Phong material coefficients for 3D facet and bevel shading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Material3D {
    pub ambient: f64,
    pub diffuse: f64,
    pub specular: f64,
    pub shininess: f64,
}

impl Material3D {
    pub const fn matte() -> Self {
        Self {
            ambient: 0.32,
            diffuse: 0.72,
            specular: 0.08,
            shininess: 8.0,
        }
    }

    pub const fn warm_matte() -> Self {
        Self {
            ambient: 0.38,
            diffuse: 0.68,
            specular: 0.12,
            shininess: 12.0,
        }
    }

    pub const fn plastic() -> Self {
        Self {
            ambient: 0.28,
            diffuse: 0.74,
            specular: 0.42,
            shininess: 28.0,
        }
    }

    pub const fn metal() -> Self {
        Self {
            ambient: 0.22,
            diffuse: 0.62,
            specular: 0.85,
            shininess: 64.0,
        }
    }
}

impl Default for Material3D {
    fn default() -> Self {
        Self::plastic()
    }
}

/// Directional light source in 3D space (`+X` right, `+Y` down, `+Z` toward viewer).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DirectionalLight {
    /// Direction pointing FROM surface TOWARD light source (normalized internally).
    pub direction: [f64; 3],
    pub color: PaintColor,
    pub intensity: f64,
}

/// Multi-light Phong lighting rig.
#[derive(Debug, Clone, PartialEq)]
pub struct LightRig {
    pub ambient_color: PaintColor,
    pub ambient_intensity: f64,
    pub lights: Vec<DirectionalLight>,
    pub view_dir: [f64; 3],
}

impl LightRig {
    /// Classic DrawingML three-point studio rig (key top-left, fill right, subtle rim).
    pub fn three_point() -> Self {
        Self {
            ambient_color: PaintColor::WHITE,
            ambient_intensity: 0.25,
            lights: vec![
                DirectionalLight {
                    direction: [-0.55, -0.60, 0.75],
                    color: PaintColor::WHITE,
                    intensity: 0.92,
                },
                DirectionalLight {
                    direction: [0.65, -0.25, 0.55],
                    color: PaintColor::rgb(230, 238, 255),
                    intensity: 0.35,
                },
                DirectionalLight {
                    direction: [0.15, 0.75, 0.45],
                    color: PaintColor::rgb(255, 245, 230),
                    intensity: 0.18,
                },
            ],
            view_dir: [0.0, 0.0, 1.0],
        }
    }

    /// High-contrast single directional key light.
    pub fn harsh() -> Self {
        Self {
            ambient_color: PaintColor::WHITE,
            ambient_intensity: 0.15,
            lights: vec![DirectionalLight {
                direction: [-0.6, -0.65, 0.6],
                color: PaintColor::WHITE,
                intensity: 1.15,
            }],
            view_dir: [0.0, 0.0, 1.0],
        }
    }
}

impl Default for LightRig {
    fn default() -> Self {
        Self::three_point()
    }
}

#[inline]
fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if len <= 1e-12 {
        [0.0, 0.0, 1.0]
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

#[inline]
fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Shade `base` surface color with normal `normal` under Phong directional illumination.
pub fn phong_shade_color(
    base: PaintColor,
    normal: [f64; 3],
    material: Material3D,
    rig: &LightRig,
) -> PaintColor {
    let n = normalize3(normal);
    let v = normalize3(rig.view_dir);
    let br = f64::from(base.r) / 255.0;
    let bg = f64::from(base.g) / 255.0;
    let bb = f64::from(base.b) / 255.0;

    let ar = (f64::from(rig.ambient_color.r) / 255.0) * rig.ambient_intensity * material.ambient;
    let ag = (f64::from(rig.ambient_color.g) / 255.0) * rig.ambient_intensity * material.ambient;
    let ab = (f64::from(rig.ambient_color.b) / 255.0) * rig.ambient_intensity * material.ambient;

    let mut r = br * ar;
    let mut g = bg * ag;
    let mut b = bb * ab;

    for light in &rig.lights {
        let l = normalize3(light.direction);
        let ndotl = dot3(n, l).max(0.0);
        if ndotl <= 0.0 {
            continue;
        }
        let lr = (f64::from(light.color.r) / 255.0) * light.intensity;
        let lg = (f64::from(light.color.g) / 255.0) * light.intensity;
        let lb = (f64::from(light.color.b) / 255.0) * light.intensity;

        // Diffuse term
        let diff = material.diffuse * ndotl;
        r += br * lr * diff;
        g += bg * lg * diff;
        b += bb * lb * diff;

        // Reflection vector R = 2(N·L)N - L
        let rx = 2.0 * ndotl * n[0] - l[0];
        let ry = 2.0 * ndotl * n[1] - l[1];
        let rz = 2.0 * ndotl * n[2] - l[2];
        let rdotv = dot3([rx, ry, rz], v).max(0.0);
        let spec = material.specular * rdotv.powf(material.shininess.max(1.0));
        r += lr * spec;
        g += lg * spec;
        b += lb * spec;
    }

    PaintColor::rgba(
        (r * 255.0).clamp(0.0, 255.0).round() as u8,
        (g * 255.0).clamp(0.0, 255.0).round() as u8,
        (b * 255.0).clamp(0.0, 255.0).round() as u8,
        base.a,
    )
}

/// 3D bevel and extrusion parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extrusion3DSpec {
    pub depth_px: f64,
    /// Projected 2D extrusion shift per unit depth in X (e.g. `0.5`).
    pub dir_x: f64,
    /// Projected 2D extrusion shift per unit depth in Y (e.g. `0.5`).
    pub dir_y: f64,
    pub bevel_width_px: f64,
    pub bevel_height_px: f64,
    pub bevel_profile: BevelProfile,
    pub material: Material3D,
    /// Optional distinct extrusion side-wall color (defaults to `base_color`).
    pub side_color: Option<PaintColor>,
}

impl Default for Extrusion3DSpec {
    fn default() -> Self {
        Self {
            depth_px: 14.0,
            dir_x: 0.45,
            dir_y: 0.45,
            bevel_width_px: 6.0,
            bevel_height_px: 5.0,
            bevel_profile: BevelProfile::Circle,
            material: Material3D::plastic(),
            side_color: None,
        }
    }
}

/// A single 3D shaded polygon facet with its projected 2D vector path and Phong color.
#[derive(Debug, Clone, PartialEq)]
pub struct Facet3D {
    pub vertices_3d: Vec<[f64; 3]>,
    pub normal: [f64; 3],
    pub path_2d: VectorPath,
    pub color: PaintColor,
    pub depth_z: f64,
}

/// Complete depth-sorted 3D extruded & beveled facet mesh + Paint IR v2 commands.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtrudedMesh3D {
    pub facets: Vec<Facet3D>,
    pub commands: Vec<PaintCommand>,
}

/// Build 3D extrusion side walls, top bevel facets, and front face for a closed [`VectorPath`],
/// shaded via Phong directional lighting and sorted back-to-front by painter's Z-depth.
pub fn build_3d_extruded_facets(
    path: &VectorPath,
    spec: &Extrusion3DSpec,
    rig: &LightRig,
    base_color: PaintColor,
    flatten_tol: f64,
) -> ExtrudedMesh3D {
    let contours = path.flatten(flatten_tol.max(0.25));
    let mut facets: Vec<Facet3D> = Vec::new();
    let depth = spec.depth_px.max(0.0);
    let side_base = spec.side_color.unwrap_or(base_color);
    let shift_x = depth * spec.dir_x;
    let shift_y = depth * spec.dir_y;

    for raw in contours {
        let ring = normalize_winding(&raw, WindingOrder::Ccw);
        let n = ring.len();
        if n < 3 {
            continue;
        }

        // 1. Extrusion side wall quads connecting front perimeter (z=0) to back (z=-depth)
        if depth > 1e-4 {
            for i in 0..n {
                let p0 = ring[i];
                let p1 = ring[(i + 1) % n];
                let q0 = (p0.0 + shift_x, p0.1 + shift_y);
                let q1 = (p1.0 + shift_x, p1.1 + shift_y);

                let v0 = [p0.0, p0.1, 0.0];
                let v1 = [p1.0, p1.1, 0.0];
                let v2 = [q1.0, q1.1, -depth];
                let v3 = [q0.0, q0.1, -depth];

                let e_edge = [v1[0] - v0[0], v1[1] - v0[1], 0.0];
                let e_depth = [v3[0] - v0[0], v3[1] - v0[1], -depth];
                // Outward normal for CCW front contour: cross(e_depth, e_edge)
                let mut normal = normalize3(cross3(e_depth, e_edge));
                // Ensure outward horizontal orientation aligns with edge outward normal (dy, -dx)
                let edge_out_x = p1.1 - p0.1;
                let edge_out_y = -(p1.0 - p0.0);
                if normal[0] * edge_out_x + normal[1] * edge_out_y < 0.0 {
                    normal = [-normal[0], -normal[1], -normal[2]];
                }

                let mut quad = VectorPath::with_capacity(5);
                quad.move_to(p0.0, p0.1)
                    .line_to(p1.0, p1.1)
                    .line_to(q1.0, q1.1)
                    .line_to(q0.0, q0.1)
                    .close();
                let color = phong_shade_color(side_base, normal, spec.material, rig);
                let avg_z = -depth * 0.5 + (p0.1 + p1.1) * 1e-4;
                facets.push(Facet3D {
                    vertices_3d: vec![v0, v1, v2, v3],
                    normal,
                    path_2d: quad,
                    color,
                    depth_z: avg_z,
                });
            }
        }

        // 2. Inset top bevel ring facets + elevated front face
        let bevel_w = spec.bevel_width_px.max(0.0);
        let bevel_h = spec.bevel_height_px.max(0.0);
        let inset_ring = if bevel_w > 0.25 {
            offset_polygon(&ring, -bevel_w, LineJoin::Miter, 3.0)
        } else {
            Vec::new()
        };

        if inset_ring.len() == n && bevel_h > 1e-4 {
            let slope_factor = match spec.bevel_profile {
                BevelProfile::Circle | BevelProfile::Convex => 1.15,
                BevelProfile::Concave => 0.75,
                BevelProfile::HardEdge => 1.6,
                BevelProfile::Slope | BevelProfile::Riblet => 1.0,
            };
            for i in 0..n {
                let p0 = ring[i];
                let p1 = ring[(i + 1) % n];
                let i0 = inset_ring[i];
                let i1 = inset_ring[(i + 1) % n];

                let v0 = [p0.0, p0.1, 0.0];
                let v1 = [p1.0, p1.1, 0.0];
                let v2 = [i1.0, i1.1, bevel_h];
                let v3 = [i0.0, i0.1, bevel_h];

                let ex = p1.0 - p0.0;
                let ey = p1.1 - p0.1;
                let elen = ex.hypot(ey).max(1e-9);
                let out_nx = ey / elen;
                let out_ny = -ex / elen;
                let normal = normalize3([
                    out_nx * bevel_h * slope_factor,
                    out_ny * bevel_h * slope_factor,
                    bevel_w,
                ]);

                let mut trap = VectorPath::with_capacity(5);
                trap.move_to(p0.0, p0.1)
                    .line_to(p1.0, p1.1)
                    .line_to(i1.0, i1.1)
                    .line_to(i0.0, i0.1)
                    .close();
                let color = phong_shade_color(base_color, normal, spec.material, rig);
                facets.push(Facet3D {
                    vertices_3d: vec![v0, v1, v2, v3],
                    normal,
                    path_2d: trap,
                    color,
                    depth_z: bevel_h * 0.5,
                });
            }

            // Elevated inner front cap
            let front_normal = [0.0, 0.0, 1.0];
            let front_color = phong_shade_color(base_color, front_normal, spec.material, rig);
            let mut front_path = VectorPath::with_capacity(n + 2);
            front_path.move_to(inset_ring[0].0, inset_ring[0].1);
            for &(x, y) in &inset_ring[1..] {
                front_path.line_to(x, y);
            }
            front_path.close();
            let verts_3d = inset_ring.iter().map(|&(x, y)| [x, y, bevel_h]).collect();
            facets.push(Facet3D {
                vertices_3d: verts_3d,
                normal: front_normal,
                path_2d: front_path,
                color: front_color,
                depth_z: bevel_h + 0.1,
            });
        } else {
            // Flat front cap without bevel ring
            let front_normal = [0.0, 0.0, 1.0];
            let front_color = phong_shade_color(base_color, front_normal, spec.material, rig);
            let mut front_path = VectorPath::with_capacity(n + 2);
            front_path.move_to(ring[0].0, ring[0].1);
            for &(x, y) in &ring[1..] {
                front_path.line_to(x, y);
            }
            front_path.close();
            let verts_3d = ring.iter().map(|&(x, y)| [x, y, 0.0]).collect();
            facets.push(Facet3D {
                vertices_3d: verts_3d,
                normal: front_normal,
                path_2d: front_path,
                color: front_color,
                depth_z: 0.1,
            });
        }
    }

    // Painter's depth sort: back-to-front (smaller Z first)
    facets.sort_by(|a, b| a.depth_z.total_cmp(&b.depth_z));

    let commands = facets
        .iter()
        .map(|f| PaintCommand::FillPath {
            path: f.path_2d.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(f.color),
        })
        .collect();

    ExtrudedMesh3D { facets, commands }
}

/// Render pixel-level 3D heightfield bevel shading with Phong lighting directly onto an [`RgbaSurface`].
pub fn render_bevel_3d_rgba(
    shape: &RgbaSurface,
    spec: &Extrusion3DSpec,
    rig: &LightRig,
) -> RgbaSurface {
    let w = shape.width as usize;
    let h = shape.height as usize;
    if w == 0 || h == 0 || spec.bevel_width_px <= 0.1 {
        return shape.clone();
    }

    // Compute approximate inward chamfer distance field (two-pass 3x3 distance transform)
    let inf = 1e6_f64;
    let mut dist = vec![inf; w * h];
    for y in 0..h {
        for x in 0..w {
            let a = shape.pixels[(y * w + x) * 4 + 3];
            if a < 128 {
                dist[y * w + x] = 0.0;
            }
        }
    }
    // Forward pass
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let mut d = dist[i];
            if x > 0 {
                d = d.min(dist[i - 1] + 1.0);
            }
            if y > 0 {
                d = d.min(dist[i - w] + 1.0);
                if x > 0 {
                    d = d.min(dist[i - w - 1] + std::f64::consts::SQRT_2);
                }
                if x + 1 < w {
                    d = d.min(dist[i - w + 1] + std::f64::consts::SQRT_2);
                }
            }
            dist[i] = d;
        }
    }
    // Backward pass
    for y in (0..h).rev() {
        for x in (0..w).rev() {
            let i = y * w + x;
            let mut d = dist[i];
            if x + 1 < w {
                d = d.min(dist[i + 1] + 1.0);
            }
            if y + 1 < h {
                d = d.min(dist[i + w] + 1.0);
                if x > 0 {
                    d = d.min(dist[i + w - 1] + std::f64::consts::SQRT_2);
                }
                if x + 1 < w {
                    d = d.min(dist[i + w + 1] + std::f64::consts::SQRT_2);
                }
            }
            dist[i] = d;
        }
    }

    // Build heightfield z(x, y)
    let bw = spec.bevel_width_px.max(1.0);
    let bh = spec.bevel_height_px.max(0.5);
    let mut z_map = vec![0.0_f64; w * h];
    for i in 0..(w * h) {
        let t = (dist[i] / bw).clamp(0.0, 1.0);
        z_map[i] = spec.bevel_profile.height_at(t) * bh;
    }

    let mut out = shape.clone();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let p = shape.get_pixel(x as u32, y as u32);
            if p[3] == 0 {
                continue;
            }
            let zl = if x > 0 { z_map[i - 1] } else { 0.0 };
            let zr = if x + 1 < w { z_map[i + 1] } else { 0.0 };
            let zu = if y > 0 { z_map[i - w] } else { 0.0 };
            let zd = if y + 1 < h { z_map[i + w] } else { 0.0 };
            let dz_dx = (zr - zl) * 0.5;
            let dz_dy = (zd - zu) * 0.5;
            let normal = normalize3([-dz_dx, -dz_dy, 1.0]);
            let shaded = phong_shade_color(
                PaintColor::rgba(p[0], p[1], p[2], p[3]),
                normal,
                spec.material,
                rig,
            );
            out.set_pixel(x as u32, y as u32, [shaded.r, shaded.g, shaded.b, shaded.a]);
        }
    }
    out
}

// ── Full Composable Shape Effect Stack ───────────────────────────────────────

/// Composable DrawingML shape effect pipeline applied to an [`RgbaSurface`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShapeEffectStack {
    pub soft_edges: Option<SoftEdgeSpec>,
    pub bevel_3d: Option<(Extrusion3DSpec, LightRig)>,
    pub inner_shadow: Option<InnerShadowSpec>,
    pub outer_glow: Option<OuterGlowSpec>,
    pub outer_shadow: Option<OuterShadowSpec>,
    pub perspective_shadow: Option<PerspectiveShadowSpec>,
    pub reflection: Option<ReflectionSpec>,
}

/// Apply all configured visual effects in canonical DrawingML layering order.
pub fn apply_shape_effects_rgba(shape: &RgbaSurface, stack: &ShapeEffectStack) -> RgbaSurface {
    let mut cur = shape.clone();
    if let Some(ref soft) = stack.soft_edges {
        cur = apply_soft_edges(&cur, soft);
    }
    if let Some((ref bevel, ref rig)) = stack.bevel_3d {
        cur = render_bevel_3d_rgba(&cur, bevel, rig);
    }
    if let Some(ref inner) = stack.inner_shadow {
        cur = render_inner_shadow(&cur, inner);
    }
    if let Some(ref glow) = stack.outer_glow {
        cur = render_outer_glow(&cur, glow);
    }
    if let Some(ref outer) = stack.outer_shadow {
        cur = render_outer_shadow(&cur, outer);
    }
    if let Some(ref persp) = stack.perspective_shadow {
        cur = render_perspective_shadow(&cur, persp);
    }
    if let Some(ref refl) = stack.reflection {
        cur = render_reflection(&cur, refl);
    }
    cur
}

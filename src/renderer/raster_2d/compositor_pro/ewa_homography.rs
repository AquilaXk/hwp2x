//! Perspective 3×3 Projective Homography, Analytical Jacobian, Heckbert Elliptical Weighted
//! Average (EWA) Texture Sampler (Jinc/Lanczos-3, Lanczos-3, Robidoux-Sharp, Mitchell-Netravali,
//! Catmull-Rom, Gaussian), plus Fast Separable Bicubic and Bilinear Warping/Resampling.
//!
//! Eliminates moiré aliasing on steeply rotated and 3D-perspective-warped HWP images, tables,
//! and PDF bitmaps in 16-bit linear-light space.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.

use std::f64::consts::{PI, SQRT_2};
use std::sync::OnceLock;

use crate::paint::Transform2D;
use crate::renderer::raster_2d::spans::ScissorRect;

use super::linear_blend16::{CompositeMode16, composite_pixel_16, f32_to_linear16};
use super::{CompositorError, CompositorResult, LinearSurface16, Rgba16Premul};

// ============================================================================
// 3×3 Projective Homography & Exact Analytical Jacobian
// ============================================================================

/// Result of projecting a destination pixel center `(x, y)` through a destination-to-source
/// [`Homography3x3`], including the exact analytical 2×2 Jacobian `∂(u, v) / ∂(x, y)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectiveSample {
    /// Projected source texture X coordinate (`u = u' / w`).
    pub u: f64,
    /// Projected source texture Y coordinate (`v = v' / w`).
    pub v: f64,
    /// Homogeneous denominator `w`.
    pub w: f64,
    /// Partial derivative `∂u / ∂x`.
    pub du_dx: f64,
    /// Partial derivative `∂u / ∂y`.
    pub du_dy: f64,
    /// Partial derivative `∂v / ∂x`.
    pub dv_dx: f64,
    /// Partial derivative `∂v / ∂y`.
    pub dv_dy: f64,
}

/// 3×3 projective homography matrix (row-major) mapping 2D homogeneous points:
///
/// `[u', v', w']^T = M * [x, y, 1]^T`, `(u, v) = (u' / w', v' / w')`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography3x3 {
    pub m: [[f64; 3]; 3],
}

impl Default for Homography3x3 {
    #[inline]
    fn default() -> Self {
        Self::identity()
    }
}

impl Homography3x3 {
    /// Identity projective transform.
    #[inline]
    pub const fn identity() -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Construct directly from three row vectors.
    #[inline]
    pub const fn from_rows(r0: [f64; 3], r1: [f64; 3], r2: [f64; 3]) -> Self {
        Self { m: [r0, r1, r2] }
    }

    /// Promote a 2D affine [`Transform2D`] (`x' = a*x + c*y + e`, `y' = b*x + d*y + f`) to 3×3.
    #[inline]
    pub const fn from_transform_2d(t: Transform2D) -> Self {
        Self {
            m: [[t.a, t.c, t.e], [t.b, t.d, t.f], [0.0, 0.0, 1.0]],
        }
    }

    /// Pure 2D translation by `(tx, ty)`.
    #[inline]
    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            m: [[1.0, 0.0, tx], [0.0, 1.0, ty], [0.0, 0.0, 1.0]],
        }
    }

    /// Pure 2D scale by `(sx, sy)`.
    #[inline]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            m: [[sx, 0.0, 0.0], [0.0, sy, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Counter-clockwise rotation by `radians` around the origin.
    #[inline]
    pub fn rotate(radians: f64) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            m: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Rotation by `radians` around an arbitrary pivot `(cx, cy)`.
    #[inline]
    pub fn rotate_around(radians: f64, cx: f64, cy: f64) -> Self {
        Self::translate(cx, cy)
            .mul(&Self::rotate(radians))
            .mul(&Self::translate(-cx, -cy))
    }

    /// 2D shear / skew transform.
    #[inline]
    pub const fn skew(kx: f64, ky: f64) -> Self {
        Self {
            m: [[1.0, kx, 0.0], [ky, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Pure perspective projection (`w = px * x + py * y + 1`).
    #[inline]
    pub const fn perspective(px: f64, py: f64) -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [px, py, 1.0]],
        }
    }

    /// Matrix composition `self * rhs` (applies `rhs` first, then `self`).
    #[inline]
    pub fn mul(&self, rhs: &Self) -> Self {
        let mut out = [[0.0_f64; 3]; 3];
        for (r, out_row) in out.iter_mut().enumerate() {
            for (c, slot) in out_row.iter_mut().enumerate() {
                *slot = self.m[r][0] * rhs.m[0][c]
                    + self.m[r][1] * rhs.m[1][c]
                    + self.m[r][2] * rhs.m[2][c];
            }
        }
        Self { m: out }
    }

    /// True if all 9 matrix entries are finite floating-point numbers.
    #[inline]
    pub fn is_finite(&self) -> bool {
        self.m.iter().flatten().all(|v| v.is_finite())
    }

    /// True if the projective row is affine (`m[2][0] == 0`, `m[2][1] == 0`, `m[2][2] != 0`).
    #[inline]
    pub fn is_affine(&self) -> bool {
        self.m[2][0].abs() <= 1e-12 && self.m[2][1].abs() <= 1e-12 && self.m[2][2].abs() > 1e-12
    }

    /// Exact 3×3 determinant.
    #[inline]
    pub fn determinant(&self) -> f64 {
        let m = &self.m;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    }

    /// Exact cofactor/adjugate matrix inverse, returning [`CompositorError::SingularHomography`]
    /// if the matrix is degenerate.
    pub fn invert(&self) -> CompositorResult<Self> {
        let m = &self.m;
        let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
        let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
        let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];

        let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
        if !det.is_finite() || det.abs() <= 1e-15 {
            return Err(CompositorError::SingularHomography);
        }
        let inv_det = 1.0 / det;

        let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
        let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
        let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);

        let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
        let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
        let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];

        Ok(Self {
            m: [
                [c00 * inv_det, c10 * inv_det, c20 * inv_det],
                [c01 * inv_det, c11 * inv_det, c21 * inv_det],
                [c02 * inv_det, c12 * inv_det, c22 * inv_det],
            ],
        })
    }

    /// Project a 2D point `(x, y)` through this homography, returning `None` if on the line at infinity.
    #[inline]
    pub fn project_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let m = &self.m;
        let w = m[2][0] * x + m[2][1] * y + m[2][2];
        if !w.is_finite() || w.abs() <= 1e-12 {
            return None;
        }
        let inv_w = 1.0 / w;
        let u = (m[0][0] * x + m[0][1] * y + m[0][2]) * inv_w;
        let v = (m[1][0] * x + m[1][1] * y + m[1][2]) * inv_w;
        if u.is_finite() && v.is_finite() {
            Some((u, v))
        } else {
            None
        }
    }

    /// Project `(x, y)` and evaluate the exact analytical Jacobian `∂(u, v) / ∂(x, y)` via the
    /// projective quotient rule.
    #[inline]
    pub fn project_point_with_jacobian(&self, x: f64, y: f64) -> Option<ProjectiveSample> {
        let m = &self.m;
        let w = m[2][0] * x + m[2][1] * y + m[2][2];
        if !w.is_finite() || w.abs() <= 1e-12 {
            return None;
        }
        let inv_w = 1.0 / w;
        let u = (m[0][0] * x + m[0][1] * y + m[0][2]) * inv_w;
        let v = (m[1][0] * x + m[1][1] * y + m[1][2]) * inv_w;
        if !u.is_finite() || !v.is_finite() {
            return None;
        }
        let du_dx = (m[0][0] - u * m[2][0]) * inv_w;
        let du_dy = (m[0][1] - u * m[2][1]) * inv_w;
        let dv_dx = (m[1][0] - v * m[2][0]) * inv_w;
        let dv_dy = (m[1][1] - v * m[2][1]) * inv_w;

        Some(ProjectiveSample {
            u,
            v,
            w,
            du_dx,
            du_dy,
            dv_dx,
            dv_dy,
        })
    }

    /// Solve the exact 8-DOF projective homography mapping 4 source points `src` to 4 destination
    /// points `dst` via Gaussian elimination with partial pivoting.
    pub fn from_quad_to_quad(src: [(f64, f64); 4], dst: [(f64, f64); 4]) -> CompositorResult<Self> {
        let mut a = [[0.0_f64; 9]; 8];
        for i in 0..4 {
            let (x, y) = src[i];
            let (u, v) = dst[i];
            if !x.is_finite() || !y.is_finite() || !u.is_finite() || !v.is_finite() {
                return Err(CompositorError::DegenerateQuad);
            }
            let r0 = i * 2;
            a[r0] = [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u];
            let r1 = r0 + 1;
            a[r1] = [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v];
        }

        // Gaussian elimination with partial pivoting on the 8×9 augmented matrix.
        for col in 0..8 {
            let mut pivot_row = col;
            let mut max_abs = a[col][col].abs();
            for (r, row) in a.iter().enumerate().skip(col + 1) {
                let val = row[col].abs();
                if val > max_abs {
                    max_abs = val;
                    pivot_row = r;
                }
            }
            if max_abs <= 1e-12 || !max_abs.is_finite() {
                return Err(CompositorError::DegenerateQuad);
            }
            if pivot_row != col {
                a.swap(col, pivot_row);
            }
            let pivot = a[col][col];
            for entry in &mut a[col][col..9] {
                *entry /= pivot;
            }
            let pivot_snapshot = a[col];
            for (r, row) in a.iter_mut().enumerate() {
                if r == col {
                    continue;
                }
                let factor = row[col];
                if factor != 0.0 {
                    for (dst_val, &piv_val) in row[col..9].iter_mut().zip(&pivot_snapshot[col..9]) {
                        *dst_val -= factor * piv_val;
                    }
                }
            }
        }

        let h = Self {
            m: [
                [a[0][8], a[1][8], a[2][8]],
                [a[3][8], a[4][8], a[5][8]],
                [a[6][8], a[7][8], 1.0],
            ],
        };
        if !h.is_finite() || h.determinant().abs() <= 1e-14 {
            return Err(CompositorError::DegenerateQuad);
        }
        Ok(h)
    }

    /// Solve the forward homography mapping the source rectangle `[0, src_w] × [0, src_h]`
    /// (top-left, top-right, bottom-right, bottom-left) onto `dst_quad`.
    pub fn from_rect_to_quad(
        src_w: f64,
        src_h: f64,
        dst_quad: [(f64, f64); 4],
    ) -> CompositorResult<Self> {
        if src_w <= 0.0 || src_h <= 0.0 || !src_w.is_finite() || !src_h.is_finite() {
            return Err(CompositorError::DegenerateQuad);
        }
        let src_quad = [(0.0, 0.0), (src_w, 0.0), (src_w, src_h), (0.0, src_h)];
        Self::from_quad_to_quad(src_quad, dst_quad)
    }

    /// Compute the axis-aligned integer bounding box of transforming `[0, w] × [0, h]`,
    /// clamped to `[0, dst_w) × [0, dst_h)`.
    pub fn transform_bounds(&self, src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> ScissorRect {
        let corners = [
            (0.0, 0.0),
            (f64::from(src_w), 0.0),
            (f64::from(src_w), f64::from(src_h)),
            (0.0, f64::from(src_h)),
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;

        for (cx, cy) in corners {
            let Some((px, py)) = self.project_point(cx, cy) else {
                // Vanishing corner: conservatively return full destination canvas.
                return ScissorRect::full(dst_w, dst_h);
            };
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }

        let x0 = (min_x.floor() - 1.0).clamp(0.0, f64::from(dst_w)) as u32;
        let y0 = (min_y.floor() - 1.0).clamp(0.0, f64::from(dst_h)) as u32;
        let x1 = (max_x.ceil() + 1.0).clamp(f64::from(x0), f64::from(dst_w)) as u32;
        let y1 = (max_y.ceil() + 1.0).clamp(f64::from(y0), f64::from(dst_h)) as u32;
        ScissorRect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0))
    }
}

// ============================================================================
// Elliptical Weighted Average (EWA) Analytical Footprint
// ============================================================================

/// Analytical EWA filter footprint ellipse in source texture space at a destination pixel.
///
/// Represents the quadratic form `r²(du, dv) = a·du² + b·du·dv + c·dv²` where `r² = 1.0`
/// is the unit-circle screen footprint mapped into texture space (clamped to reconstruction
/// radius `>= 1.0` texel and bounded anisotropy) and `r² <= R²` defines the support of an
/// EWA kernel with radius `R`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EwaEllipse {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    /// Bounding-box half-width in source texels for support radius `R`.
    pub half_width: f64,
    /// Bounding-box half-height in source texels for support radius `R`.
    pub half_height: f64,
    /// Clamped major semi-axis length (`>= 1.0`).
    pub major_sigma: f64,
    /// Clamped minor semi-axis length (`>= 1.0`).
    pub minor_sigma: f64,
    /// Effective anisotropy ratio `major_sigma / minor_sigma`.
    pub anisotropy: f64,
}

impl EwaEllipse {
    /// Maximum clamped semi-axis length in texels to guarantee bounded per-pixel work even
    /// directly adjacent to a projective horizon line.
    const MAX_SIGMA: f64 = 48.0;

    /// Construct the clamped analytical EWA ellipse from a [`ProjectiveSample`]'s 2×2 Jacobian,
    /// kernel support `radius`, and `max_anisotropy` ceiling.
    #[inline]
    pub fn from_jacobian(sample: &ProjectiveSample, radius: f64, max_anisotropy: f64) -> Self {
        let m00 = sample.du_dx * sample.du_dx + sample.du_dy * sample.du_dy;
        let m01 = sample.du_dx * sample.dv_dx + sample.du_dy * sample.dv_dy;
        let m11 = sample.dv_dx * sample.dv_dx + sample.dv_dy * sample.dv_dy;

        // Closed-form 2×2 symmetric eigendecomposition of M = J * J^T.
        let tr = m00 + m11;
        let diff = m00 - m11;
        let disc = diff.hypot(2.0 * m01);
        let lam_max = 0.5 * (tr + disc);
        let lam_min = (0.5 * (tr - disc)).max(0.0);

        // Principal unit eigenvector (ex, ey) corresponding to lam_max.
        let (ex, ey) = if disc > 1e-12 {
            let (vx, vy) = if m00 >= m11 {
                (lam_max - m11, m01)
            } else {
                (m01, lam_max - m00)
            };
            let len = vx.hypot(vy);
            if len > 1e-15 {
                (vx / len, vy / len)
            } else {
                (1.0, 0.0)
            }
        } else {
            (1.0, 0.0)
        };

        // Reconstruction clamp: both semi-axes >= 1.0 so magnification never aliases.
        let max_aniso = max_anisotropy.clamp(1.0, 64.0);
        let mut s_min = lam_min.sqrt().clamp(1.0, Self::MAX_SIGMA);
        let mut s_max = lam_max.sqrt().clamp(1.0, Self::MAX_SIGMA);

        // Anisotropy clamp: cap extreme elongation near grazing perspective horizons.
        if s_max > s_min * max_aniso {
            s_max = (s_min * max_aniso).min(Self::MAX_SIGMA);
        }
        if s_min > s_max {
            s_min = s_max;
        }

        let s_max2 = s_max * s_max;
        let s_min2 = s_min * s_min;
        let inv_l1 = 1.0 / s_max2;
        let inv_l2 = 1.0 / s_min2;

        // M_clamped^{-1} = inv_l1 * (e e^T) + inv_l2 * (e_perp e_perp^T)
        let ex2 = ex * ex;
        let ey2 = ey * ey;
        let a = inv_l1 * ex2 + inv_l2 * ey2;
        let b = 2.0 * (inv_l1 - inv_l2) * ex * ey;
        let c = inv_l1 * ey2 + inv_l2 * ex2;

        // Exact tight bounding-box half-extents of Q(du, dv) <= R^2:
        // half_w = R * sqrt(M_clamped[0][0]), half_h = R * sqrt(M_clamped[1][1]).
        let half_width = radius * (s_max2 * ex2 + s_min2 * ey2).sqrt();
        let half_height = radius * (s_max2 * ey2 + s_min2 * ex2).sqrt();

        Self {
            a,
            b,
            c,
            half_width,
            half_height,
            major_sigma: s_max,
            minor_sigma: s_min,
            anisotropy: s_max / s_min,
        }
    }

    /// Evaluate the squared elliptical radius `r²(du, dv) = a·du² + b·du·dv + c·dv²`.
    #[inline(always)]
    pub fn eval_r2(&self, du: f64, dv: f64) -> f64 {
        self.a * du * du + self.b * du * dv + self.c * dv * dv
    }
}

// ============================================================================
// Bessel J_1, Jinc, Sinc, Cubic BC-Splines & Radially Symmetric EWA Kernels
// ============================================================================

/// First positive root of `J_1(x)` (`x_1 ≈ 3.8317059702075125`).
const J1_ZERO_1: f64 = 3.831_705_970_207_512_5;

/// Third positive root of `J_1(x)` (`x_3 ≈ 10.173468135062722`).
const J1_ZERO_3: f64 = 10.173_468_135_062_722;

/// Support radius of the exact 3-lobe Jinc-windowed Jinc (EWA Lanczos-3) kernel (`x_3 / π`).
pub const EWA_JINC_LANCZOS3_RADIUS: f64 = J1_ZERO_3 / PI;

/// First-order Bessel function of the first kind `J_1(x)` accurate to `< 1e-10` across all real `x`.
///
/// Uses the exact alternating power series for `|x| <= 12.0` (covering the entire 3-lobe Jinc
/// support with full `f64` precision) and Hankel's asymptotic expansion for `|x| > 12.0`.
pub fn bessel_j1(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    if ax < 1e-12 {
        return 0.5 * x;
    }

    if ax <= 12.0 {
        // J_1(x) = (x / 2) * sum_{k=0}^inf (-1)^k * (x^2 / 4)^k / (k! * (k + 1)!)
        let neg_x2_4 = -0.25 * ax * ax;
        let mut term = 0.5 * ax;
        let mut sum = term;
        for k in 1..=36u32 {
            let kf = f64::from(k);
            term *= neg_x2_4 / (kf * (kf + 1.0));
            sum += term;
            if term.abs() <= 1e-16 * sum.abs() {
                break;
            }
        }
        return sign * sum;
    }

    // Hankel asymptotic expansion for |x| > 12.0 (error < 1e-10).
    let inv_x = 1.0 / ax;
    let inv_x2 = inv_x * inv_x;
    let p1 = 1.0 + inv_x2 * (0.117_187_5 - inv_x2 * 0.144_195_556_640_625);
    let q1 = inv_x * (0.375 - inv_x2 * 0.102_539_062_5);
    let theta = ax - 0.75 * PI;
    let amp = (2.0 / (PI * ax)).sqrt();
    sign * amp * (p1 * theta.cos() - q1 * theta.sin())
}

/// Normalized Jinc function: `2 · J_1(π·r) / (π·r)` with `jinc(0) = 1.0`.
#[inline]
pub fn jinc(r: f64) -> f64 {
    let ar = r.abs();
    if ar < 1e-9 {
        return 1.0;
    }
    let pr = PI * ar;
    2.0 * bessel_j1(pr) / pr
}

/// Normalized Sinc function: `sin(π·x) / (π·x)` with `sinc(0) = 1.0`.
#[inline]
pub fn sinc(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1e-9 {
        return 1.0;
    }
    let px = PI * ax;
    px.sin() / px
}

/// Mitchell-Netravali two-parameter `(B, C)` piecewise cubic filter kernel (support `|x| < 2`).
#[inline]
pub fn cubic_bc(x: f64, b: f64, c: f64) -> f64 {
    let ax = x.abs();
    if ax < 1.0 {
        let x2 = ax * ax;
        let x3 = x2 * ax;
        ((12.0 - 9.0 * b - 6.0 * c) * x3 + (-18.0 + 12.0 * b + 6.0 * c) * x2 + (6.0 - 2.0 * b))
            * (1.0 / 6.0)
    } else if ax < 2.0 {
        let x2 = ax * ax;
        let x3 = x2 * ax;
        ((-b - 6.0 * c) * x3
            + (6.0 * b + 30.0 * c) * x2
            + (-12.0 * b - 48.0 * c) * ax
            + (8.0 * b + 24.0 * c))
            * (1.0 / 6.0)
    } else {
        0.0
    }
}

/// Radially symmetric EWA filter kernel family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EwaKernel {
    /// 3-lobe Jinc windowed by 1-lobe Jinc (the gold-standard cylindrical EWA Lanczos-3 filter).
    #[default]
    JincLanczos3,
    /// Radially evaluated 3-lobe Sinc-Lanczos filter (`r < 3.0`).
    Lanczos3,
    /// Nicolas Robidoux's Keys-family EWA Robidoux-Sharp cubic (`B = 6/(13+7√2)`, `C = 7/(2+12√2)`).
    RobidouxSharp,
    /// Mitchell-Netravali balanced cubic (`B = 1/3`, `C = 1/3`).
    MitchellNetravali,
    /// Catmull-Rom interpolating cubic (`B = 0`, `C = 1/2`).
    CatmullRom,
    /// Non-ringing radially symmetric Gaussian (`exp(-2·r²)`, `r < 2.0`).
    Gaussian,
}

impl EwaKernel {
    /// All 6 supported EWA filter kernels.
    pub const ALL: [Self; 6] = [
        Self::JincLanczos3,
        Self::Lanczos3,
        Self::RobidouxSharp,
        Self::MitchellNetravali,
        Self::CatmullRom,
        Self::Gaussian,
    ];

    /// Radial support radius `R` beyond which `eval(r) == 0.0`.
    #[inline]
    pub const fn radius(self) -> f64 {
        match self {
            Self::JincLanczos3 => EWA_JINC_LANCZOS3_RADIUS,
            Self::Lanczos3 => 3.0,
            Self::RobidouxSharp | Self::MitchellNetravali | Self::CatmullRom | Self::Gaussian => {
                2.0
            }
        }
    }

    /// Evaluate the exact radial kernel weight at elliptical distance `r >= 0`.
    #[inline]
    pub fn eval(self, r: f64) -> f64 {
        let ar = r.abs();
        let rad = self.radius();
        if ar >= rad {
            return 0.0;
        }
        match self {
            Self::JincLanczos3 => {
                // Window hits its first zero right at r = J1_ZERO_3 / PI.
                let window_scale = J1_ZERO_1 / J1_ZERO_3;
                jinc(ar) * jinc(ar * window_scale)
            }
            Self::Lanczos3 => sinc(ar) * sinc(ar * (1.0 / 3.0)),
            Self::RobidouxSharp => {
                let b = 6.0 / (13.0 + 7.0 * SQRT_2);
                let c = 7.0 / (2.0 + 12.0 * SQRT_2);
                cubic_bc(ar, b, c)
            }
            Self::MitchellNetravali => cubic_bc(ar, 1.0 / 3.0, 1.0 / 3.0),
            Self::CatmullRom => cubic_bc(ar, 0.0, 0.5),
            Self::Gaussian => (-2.0 * ar * ar).exp(),
        }
    }

    /// Access the precomputed 1024-entry `r²` lookup table for this kernel.
    #[inline]
    pub fn lut(self) -> &'static EwaFilterLut {
        match self {
            Self::JincLanczos3 => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::JincLanczos3))
            }
            Self::Lanczos3 => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::Lanczos3))
            }
            Self::RobidouxSharp => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::RobidouxSharp))
            }
            Self::MitchellNetravali => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::MitchellNetravali))
            }
            Self::CatmullRom => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::CatmullRom))
            }
            Self::Gaussian => {
                static LUT: OnceLock<EwaFilterLut> = OnceLock::new();
                LUT.get_or_init(|| EwaFilterLut::build(Self::Gaussian))
            }
        }
    }
}

/// Precomputed 1024-segment lookup table indexed directly by squared elliptical distance `r²`
/// (`t = r² / R²` in `[0, 1]`), avoiding `sqrt` and Bessel calls inside the EWA tap loop.
#[derive(Debug)]
pub struct EwaFilterLut {
    pub radius: f64,
    pub radius_sq: f64,
    inv_radius_sq_scaled: f64,
    table: Box<[f32; Self::LEN]>,
}

impl EwaFilterLut {
    pub const SEGMENTS: usize = 1024;
    pub const LEN: usize = Self::SEGMENTS + 1;

    /// Precompute the `r²`-indexed weight table for `kernel`.
    pub fn build(kernel: EwaKernel) -> Self {
        let radius = kernel.radius();
        let radius_sq = radius * radius;
        let mut vec = vec![0.0_f32; Self::LEN];
        for (i, slot) in vec.iter_mut().enumerate() {
            let t = (i as f64) / (Self::SEGMENTS as f64);
            let r = (t * radius_sq).sqrt();
            *slot = kernel.eval(r) as f32;
        }
        vec[Self::SEGMENTS] = 0.0;
        let table: Box<[f32; Self::LEN]> = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("EWA LUT length is 1025"));
        Self {
            radius,
            radius_sq,
            inv_radius_sq_scaled: (Self::SEGMENTS as f64) / radius_sq,
            table,
        }
    }

    /// Fast interpolated kernel weight lookup from squared radius `r2`.
    #[inline(always)]
    pub fn lookup_r2(&self, r2: f64) -> f32 {
        if r2 >= self.radius_sq {
            return 0.0;
        }
        if r2 <= 0.0 {
            return self.table[0];
        }
        let pos = r2 * self.inv_radius_sq_scaled;
        let idx = (pos as usize).min(Self::SEGMENTS - 1);
        let frac = (pos - idx as f64) as f32;
        let w0 = self.table[idx];
        let w1 = self.table[idx + 1];
        w0 + (w1 - w0) * frac
    }
}

// ============================================================================
// Sampling Modes, Edge Addressing, Point Samplers & Full Surface Warpers
// ============================================================================

/// Texture reconstruction filter mode for projective warping and image resampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarpFilterMode {
    /// Nearest-neighbor point sampling.
    Nearest,
    /// Fast 2×2 bilinear interpolation in linear-light space.
    Bilinear,
    /// Fast 4×4 separable Catmull-Rom bicubic interpolation in linear-light space.
    SeparableBicubic,
    /// Exact Jacobian-driven Elliptical Weighted Average (EWA) filtering.
    Ewa(EwaKernel),
}

impl Default for WarpFilterMode {
    #[inline]
    fn default() -> Self {
        Self::Ewa(EwaKernel::JincLanczos3)
    }
}

/// Out-of-bounds texture coordinate addressing policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EdgeAddressMode {
    /// Return transparent black `(0, 0, 0, 0)` outside `[0, dim)`.
    #[default]
    TransparentBlack,
    /// Clamp coordinates to the edge texel `[0, dim - 1]`.
    Clamp,
    /// Wrap coordinates periodically (`x mod dim`).
    Repeat,
    /// Mirror coordinates symmetrically at boundaries.
    Mirror,
}

/// Configuration for homography warping and perspective image compositing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarpConfig {
    /// Reconstruction filter (Nearest, Bilinear, SeparableBicubic, or EWA kernel).
    pub filter: WarpFilterMode,
    /// Texture boundary handling policy.
    pub edge_mode: EdgeAddressMode,
    /// Maximum allowed EWA ellipse anisotropy ratio (default `16.0`).
    pub max_anisotropy: f64,
    /// Clamp negative-lobe EWA/bicubic overshoot to the local 2×2 texel min/max envelope.
    pub anti_ringing: bool,
    /// Compositing mode used when writing warped pixels into the destination surface.
    pub composite_mode: CompositeMode16,
    /// Global opacity multiplier in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Optional destination clip rectangle.
    pub clip: Option<ScissorRect>,
}

impl Default for WarpConfig {
    fn default() -> Self {
        Self {
            filter: WarpFilterMode::Ewa(EwaKernel::JincLanczos3),
            edge_mode: EdgeAddressMode::TransparentBlack,
            max_anisotropy: 16.0,
            anti_ringing: true,
            composite_mode: CompositeMode16::default(),
            opacity: 1.0,
            clip: None,
        }
    }
}

/// Resolve an integer coordinate `c` against dimension `dim` under `edge_mode`.
#[inline(always)]
fn resolve_tex_coord(c: i32, dim: i32, mode: EdgeAddressMode) -> Option<usize> {
    if c >= 0 && c < dim {
        return Some(c as usize);
    }
    if dim <= 0 {
        return None;
    }
    match mode {
        EdgeAddressMode::TransparentBlack => None,
        EdgeAddressMode::Clamp => Some(c.clamp(0, dim - 1) as usize),
        EdgeAddressMode::Repeat => Some(c.rem_euclid(dim) as usize),
        EdgeAddressMode::Mirror => {
            if dim == 1 {
                return Some(0);
            }
            let period = 2 * dim;
            let m = c.rem_euclid(period);
            let resolved = if m < dim { m } else { period - 1 - m };
            Some(resolved as usize)
        }
    }
}

/// Fetch a single texel from `src` honoring [`EdgeAddressMode`].
#[inline(always)]
fn fetch_texel(src: &LinearSurface16, x: i32, y: i32, mode: EdgeAddressMode) -> Rgba16Premul {
    let Some(rx) = resolve_tex_coord(x, src.width() as i32, mode) else {
        return Rgba16Premul::TRANSPARENT;
    };
    let Some(ry) = resolve_tex_coord(y, src.height() as i32, mode) else {
        return Rgba16Premul::TRANSPARENT;
    };
    src.row(ry as u32)[rx]
}

/// Nearest-neighbor sample at continuous source coordinates `(u, v)` (pixel-center convention:
/// texel `(ix, iy)` has center at `(ix + 0.5, iy + 0.5)`).
#[inline]
pub fn sample_nearest_16(
    src: &LinearSurface16,
    u: f64,
    v: f64,
    edge_mode: EdgeAddressMode,
) -> Rgba16Premul {
    let ix = u.floor() as i32;
    let iy = v.floor() as i32;
    fetch_texel(src, ix, iy, edge_mode)
}

/// Bilinear sample at continuous source coordinates `(u, v)` in linear-light space.
#[inline]
pub fn sample_bilinear_16(
    src: &LinearSurface16,
    u: f64,
    v: f64,
    edge_mode: EdgeAddressMode,
) -> Rgba16Premul {
    // Convert pixel-corner coordinates to texel-center grid (`u - 0.5`).
    let sx = u - 0.5;
    let sy = v - 0.5;
    let x0 = sx.floor() as i32;
    let y0 = sy.floor() as i32;
    let fx = (sx - f64::from(x0)) as f32;
    let fy = (sy - f64::from(y0)) as f32;

    let p00 = fetch_texel(src, x0, y0, edge_mode);
    let p10 = fetch_texel(src, x0 + 1, y0, edge_mode);
    let p01 = fetch_texel(src, x0, y0 + 1, edge_mode);
    let p11 = fetch_texel(src, x0 + 1, y0 + 1, edge_mode);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let r = f32::from(p00.r) * w00
        + f32::from(p10.r) * w10
        + f32::from(p01.r) * w01
        + f32::from(p11.r) * w11;
    let g = f32::from(p00.g) * w00
        + f32::from(p10.g) * w10
        + f32::from(p01.g) * w01
        + f32::from(p11.g) * w11;
    let b = f32::from(p00.b) * w00
        + f32::from(p10.b) * w10
        + f32::from(p01.b) * w01
        + f32::from(p11.b) * w11;
    let a = f32::from(p00.a) * w00
        + f32::from(p10.a) * w10
        + f32::from(p01.a) * w01
        + f32::from(p11.a) * w11;

    let au = (a + 0.5).clamp(0.0, 65_535.0) as u16;
    Rgba16Premul::new_clamped(
        (r + 0.5).clamp(0.0, 65_535.0) as u16,
        (g + 0.5).clamp(0.0, 65_535.0) as u16,
        (b + 0.5).clamp(0.0, 65_535.0) as u16,
        au,
    )
}

/// Evaluate 4 Catmull-Rom cubic weights for fractional offset `t` in `[0, 1]`.
#[inline(always)]
fn catmull_rom_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t + t2 - 0.5 * t3,
        1.0 - 2.5 * t2 + 1.5 * t3,
        0.5 * t + 2.0 * t2 - 1.5 * t3,
        -0.5 * t2 + 0.5 * t3,
    ]
}

/// 4×4 separable Catmull-Rom bicubic sample at continuous `(u, v)` with optional anti-ringing clamp.
pub fn sample_bicubic_16(
    src: &LinearSurface16,
    u: f64,
    v: f64,
    edge_mode: EdgeAddressMode,
    anti_ringing: bool,
) -> Rgba16Premul {
    let sx = u - 0.5;
    let sy = v - 0.5;
    let x0 = sx.floor() as i32;
    let y0 = sy.floor() as i32;
    let fx = (sx - f64::from(x0)) as f32;
    let fy = (sy - f64::from(y0)) as f32;

    let wx = catmull_rom_weights(fx);
    let wy = catmull_rom_weights(fy);

    let mut acc = [0.0_f32; 4];
    let mut min_c = [u16::MAX; 4];
    let mut max_c = [0u16; 4];

    for (j, &wy_j) in wy.iter().enumerate() {
        let ty = y0 + (j as i32) - 1;
        let mut row_acc = [0.0_f32; 4];
        for (i, &wx_i) in wx.iter().enumerate() {
            let tx = x0 + (i as i32) - 1;
            let p = fetch_texel(src, tx, ty, edge_mode);
            row_acc[0] += f32::from(p.r) * wx_i;
            row_acc[1] += f32::from(p.g) * wx_i;
            row_acc[2] += f32::from(p.b) * wx_i;
            row_acc[3] += f32::from(p.a) * wx_i;

            if anti_ringing && (i == 1 || i == 2) && (j == 1 || j == 2) {
                min_c[0] = min_c[0].min(p.r);
                min_c[1] = min_c[1].min(p.g);
                min_c[2] = min_c[2].min(p.b);
                min_c[3] = min_c[3].min(p.a);
                max_c[0] = max_c[0].max(p.r);
                max_c[1] = max_c[1].max(p.g);
                max_c[2] = max_c[2].max(p.b);
                max_c[3] = max_c[3].max(p.a);
            }
        }
        for c in 0..4 {
            acc[c] += row_acc[c] * wy_j;
        }
    }

    if anti_ringing {
        for c in 0..4 {
            acc[c] = acc[c].clamp(f32::from(min_c[c]), f32::from(max_c[c]));
        }
    }

    let a = (acc[3] + 0.5).clamp(0.0, 65_535.0) as u16;
    Rgba16Premul::new_clamped(
        (acc[0] + 0.5).clamp(0.0, 65_535.0) as u16,
        (acc[1] + 0.5).clamp(0.0, 65_535.0) as u16,
        (acc[2] + 0.5).clamp(0.0, 65_535.0) as u16,
        a,
    )
}

/// Evaluate a single destination pixel using full analytical Jacobian Elliptical Weighted
/// Average (EWA) filtering with the specified [`EwaKernel`].
pub fn sample_ewa_16(
    src: &LinearSurface16,
    sample: &ProjectiveSample,
    kernel: EwaKernel,
    edge_mode: EdgeAddressMode,
    max_anisotropy: f64,
    anti_ringing: bool,
) -> Rgba16Premul {
    let lut = kernel.lut();
    let ellipse = EwaEllipse::from_jacobian(sample, lut.radius, max_anisotropy);

    // Source center in texel-center coordinates (`tx + 0.5 == u`).
    let cx = sample.u - 0.5;
    let cy = sample.v - 0.5;

    let min_x = (cx - ellipse.half_width).floor() as i32;
    let max_x = (cx + ellipse.half_width).ceil() as i32;
    let min_y = (cy - ellipse.half_height).floor() as i32;
    let max_y = (cy + ellipse.half_height).ceil() as i32;

    // Fast reject when TransparentBlack and the entire EWA ellipse lies outside source bounds.
    let src_w = src.width() as i32;
    let src_h = src.height() as i32;
    if edge_mode == EdgeAddressMode::TransparentBlack
        && (max_x < 0 || min_x >= src_w || max_y < 0 || min_y >= src_h)
    {
        return Rgba16Premul::TRANSPARENT;
    }

    let mut acc_r = 0.0_f32;
    let mut acc_g = 0.0_f32;
    let mut acc_b = 0.0_f32;
    let mut acc_a = 0.0_f32;
    let mut weight_sum = 0.0_f32;

    let a_coeff = ellipse.a;
    let b_coeff = ellipse.b;
    let c_coeff = ellipse.c;
    let r2_limit = lut.radius_sq;

    // Evaluate elliptical footprint with incremental quadratic stepping along each scanline.
    for iy in min_y..=max_y {
        let dv = f64::from(iy) - cy;
        let c_dv2 = c_coeff * dv * dv;
        let b_dv = b_coeff * dv;

        let resolved_y = resolve_tex_coord(iy, src_h, edge_mode);
        let src_row = resolved_y.map(|ry| src.row(ry as u32));

        for ix in min_x..=max_x {
            let du = f64::from(ix) - cx;
            let r2 = a_coeff * du * du + b_dv * du + c_dv2;
            if r2 >= r2_limit {
                continue;
            }
            let w = lut.lookup_r2(r2);
            if w == 0.0 {
                continue;
            }
            weight_sum += w;

            if let Some(row) = src_row
                && let Some(rx) = resolve_tex_coord(ix, src_w, edge_mode)
            {
                let p = row[rx];
                acc_r += f32::from(p.r) * w;
                acc_g += f32::from(p.g) * w;
                acc_b += f32::from(p.b) * w;
                acc_a += f32::from(p.a) * w;
            }
        }
    }

    if weight_sum.abs() <= 1e-6 {
        return sample_bilinear_16(src, sample.u, sample.v, edge_mode);
    }

    let inv_w = 1.0 / weight_sum;
    let mut out_r = acc_r * inv_w;
    let mut out_g = acc_g * inv_w;
    let mut out_b = acc_b * inv_w;
    let mut out_a = acc_a * inv_w;

    // Optional anti-ringing guard: when magnifying (ellipse near 1×1) clamp negative-lobe
    // overshoot to the immediate 2×2 texel envelope. For strong minification, let the full
    // elliptical integral govern anti-aliasing without over-constraining to 2×2.
    if anti_ringing && ellipse.major_sigma <= 1.25 {
        let x0 = cx.floor() as i32;
        let y0 = cy.floor() as i32;
        let p00 = fetch_texel(src, x0, y0, edge_mode);
        let p10 = fetch_texel(src, x0 + 1, y0, edge_mode);
        let p01 = fetch_texel(src, x0, y0 + 1, edge_mode);
        let p11 = fetch_texel(src, x0 + 1, y0 + 1, edge_mode);

        let min_r = p00.r.min(p10.r).min(p01.r).min(p11.r);
        let max_r = p00.r.max(p10.r).max(p01.r).max(p11.r);
        let min_g = p00.g.min(p10.g).min(p01.g).min(p11.g);
        let max_g = p00.g.max(p10.g).max(p01.g).max(p11.g);
        let min_b = p00.b.min(p10.b).min(p01.b).min(p11.b);
        let max_b = p00.b.max(p10.b).max(p01.b).max(p11.b);
        let min_a = p00.a.min(p10.a).min(p01.a).min(p11.a);
        let max_a = p00.a.max(p10.a).max(p01.a).max(p11.a);

        out_r = out_r.clamp(f32::from(min_r), f32::from(max_r));
        out_g = out_g.clamp(f32::from(min_g), f32::from(max_g));
        out_b = out_b.clamp(f32::from(min_b), f32::from(max_b));
        out_a = out_a.clamp(f32::from(min_a), f32::from(max_a));
    }

    let a = (out_a + 0.5).clamp(0.0, 65_535.0) as u16;
    Rgba16Premul::new_clamped(
        (out_r + 0.5).clamp(0.0, 65_535.0) as u16,
        (out_g + 0.5).clamp(0.0, 65_535.0) as u16,
        (out_b + 0.5).clamp(0.0, 65_535.0) as u16,
        a,
    )
}

/// Warp `src` into `dst` using a **destination → source** projective [`Homography3x3`] and [`WarpConfig`].
///
/// For each destination pixel `(x + 0.5, y + 0.5)` inside the clipped bounds, projects into source
/// space (computing the exact analytical Jacobian when using [`WarpFilterMode::Ewa`]) and composites
/// the reconstructed 16-bit linear pixel onto `dst`.
pub fn warp_surface_homography(
    src: &LinearSurface16,
    dst: &mut LinearSurface16,
    dst_to_src: &Homography3x3,
    config: &WarpConfig,
) -> CompositorResult<()> {
    if !dst_to_src.is_finite() {
        return Err(CompositorError::SingularHomography);
    }
    let op16 = f32_to_linear16(config.opacity);
    if op16 == 0 {
        return Ok(());
    }
    let full = dst.full_bounds();
    let clip = config.clip.map_or(full, |c| c.intersect(&full));
    if clip.is_empty() {
        return Ok(());
    }

    for y in clip.y..clip.bottom() {
        let py = f64::from(y) + 0.5;
        let dst_row = dst.row_mut(y);
        for x in clip.x..clip.right() {
            let px = f64::from(x) + 0.5;
            let sampled = match config.filter {
                WarpFilterMode::Nearest => {
                    let Some((u, v)) = dst_to_src.project_point(px, py) else {
                        continue;
                    };
                    sample_nearest_16(src, u, v, config.edge_mode)
                }
                WarpFilterMode::Bilinear => {
                    let Some((u, v)) = dst_to_src.project_point(px, py) else {
                        continue;
                    };
                    sample_bilinear_16(src, u, v, config.edge_mode)
                }
                WarpFilterMode::SeparableBicubic => {
                    let Some((u, v)) = dst_to_src.project_point(px, py) else {
                        continue;
                    };
                    sample_bicubic_16(src, u, v, config.edge_mode, config.anti_ringing)
                }
                WarpFilterMode::Ewa(kernel) => {
                    let Some(proj) = dst_to_src.project_point_with_jacobian(px, py) else {
                        continue;
                    };
                    sample_ewa_16(
                        src,
                        &proj,
                        kernel,
                        config.edge_mode,
                        config.max_anisotropy,
                        config.anti_ringing,
                    )
                }
            };

            if sampled.a == 0
                && matches!(
                    config.composite_mode,
                    CompositeMode16::PorterDuff(super::linear_blend16::PorterDuffOp16::SrcOver)
                )
            {
                continue;
            }
            let xi = x as usize;
            dst_row[xi] = composite_pixel_16(sampled, dst_row[xi], op16, config.composite_mode);
        }
    }
    Ok(())
}

/// Warp `src` into `dst` using a **forward (source → destination)** [`Homography3x3`].
///
/// Automatically inverts `src_to_dst` and restricts iteration to the transformed bounding box
/// when [`EdgeAddressMode::TransparentBlack`] is active.
pub fn warp_surface_forward(
    src: &LinearSurface16,
    dst: &mut LinearSurface16,
    src_to_dst: &Homography3x3,
    config: &WarpConfig,
) -> CompositorResult<()> {
    let dst_to_src = src_to_dst.invert()?;
    let mut tight_cfg = *config;
    if config.edge_mode == EdgeAddressMode::TransparentBlack {
        let proj_bounds =
            src_to_dst.transform_bounds(src.width(), src.height(), dst.width(), dst.height());
        let clipped = match config.clip {
            Some(c) => c.intersect(&proj_bounds),
            None => proj_bounds,
        };
        tight_cfg.clip = Some(clipped);
    }
    warp_surface_homography(src, dst, &dst_to_src, &tight_cfg)
}

/// Warp `src` onto an arbitrary destination quadrilateral `dst_quad`
/// (`[top_left, top_right, bottom_right, bottom_left]`) in `dst` coordinates.
pub fn warp_surface_quad(
    src: &LinearSurface16,
    dst: &mut LinearSurface16,
    dst_quad: [(f64, f64); 4],
    config: &WarpConfig,
) -> CompositorResult<()> {
    let forward = Homography3x3::from_rect_to_quad(
        f64::from(src.width()),
        f64::from(src.height()),
        dst_quad,
    )?;
    warp_surface_forward(src, dst, &forward, config)
}

// ============================================================================
// Dedicated Separable Bicubic & EWA Surface Resizers
// ============================================================================

/// High-speed 2-pass separable Catmull-Rom bicubic surface resizer in 16-bit linear-light space.
///
/// Automatically widens the filter footprint when downscaling (`scale < 1.0`) to eliminate aliasing.
pub fn resize_surface_separable_bicubic(
    src: &LinearSurface16,
    dst_width: u32,
    dst_height: u32,
) -> CompositorResult<LinearSurface16> {
    if src.width() == dst_width && src.height() == dst_height {
        return Ok(src.clone());
    }
    let mut temp = LinearSurface16::new(dst_width, src.height())?;
    let mut out = LinearSurface16::new(dst_width, dst_height)?;

    // Pass 1: Horizontal resize (src.width -> dst_width).
    let scale_x = f64::from(dst_width) / f64::from(src.width());
    let inv_scale_x = 1.0 / scale_x;
    let filter_scale_x = if scale_x < 1.0 { scale_x } else { 1.0 };
    let support_x = 2.0 / filter_scale_x;

    // Precompute horizontal tap plans once for all rows.
    let mut h_plans: Vec<(i32, Vec<f32>)> = Vec::with_capacity(dst_width as usize);
    for dx in 0..dst_width {
        let center = (f64::from(dx) + 0.5) * inv_scale_x - 0.5;
        let left = (center - support_x).ceil() as i32;
        let right = (center + support_x).floor() as i32;
        let mut weights = Vec::with_capacity((right - left + 1).max(1) as usize);
        let mut w_sum = 0.0_f64;
        for sx in left..=right {
            let w = cubic_bc((f64::from(sx) - center) * filter_scale_x, 0.0, 0.5);
            weights.push(w as f32);
            w_sum += w;
        }
        if w_sum.abs() > 1e-12 {
            let inv = (1.0 / w_sum) as f32;
            for w in &mut weights {
                *w *= inv;
            }
        }
        h_plans.push((left, weights));
    }

    let src_w_i32 = src.width() as i32;
    for y in 0..src.height() {
        let src_row = src.row(y);
        let dst_row = temp.row_mut(y);
        for (dx, (left, weights)) in h_plans.iter().enumerate() {
            let mut r = 0.0_f32;
            let mut g = 0.0_f32;
            let mut b = 0.0_f32;
            let mut a = 0.0_f32;
            for (k, &w) in weights.iter().enumerate() {
                let sx = (left + k as i32).clamp(0, src_w_i32 - 1) as usize;
                let p = src_row[sx];
                r += f32::from(p.r) * w;
                g += f32::from(p.g) * w;
                b += f32::from(p.b) * w;
                a += f32::from(p.a) * w;
            }
            let au = (a + 0.5).clamp(0.0, 65_535.0) as u16;
            dst_row[dx] = Rgba16Premul::new_clamped(
                (r + 0.5).clamp(0.0, 65_535.0) as u16,
                (g + 0.5).clamp(0.0, 65_535.0) as u16,
                (b + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
        }
    }

    // Pass 2: Vertical resize (src.height -> dst_height).
    let scale_y = f64::from(dst_height) / f64::from(src.height());
    let inv_scale_y = 1.0 / scale_y;
    let filter_scale_y = if scale_y < 1.0 { scale_y } else { 1.0 };
    let support_y = 2.0 / filter_scale_y;
    let src_h_i32 = src.height() as i32;

    for dy in 0..dst_height {
        let center = (f64::from(dy) + 0.5) * inv_scale_y - 0.5;
        let top = (center - support_y).ceil() as i32;
        let bottom = (center + support_y).floor() as i32;
        let mut weights = Vec::with_capacity((bottom - top + 1).max(1) as usize);
        let mut w_sum = 0.0_f64;
        for sy in top..=bottom {
            let w = cubic_bc((f64::from(sy) - center) * filter_scale_y, 0.0, 0.5);
            weights.push(w as f32);
            w_sum += w;
        }
        if w_sum.abs() > 1e-12 {
            let inv = (1.0 / w_sum) as f32;
            for w in &mut weights {
                *w *= inv;
            }
        }

        let dst_row = out.row_mut(dy);
        for (dx, slot) in dst_row.iter_mut().enumerate() {
            let mut r = 0.0_f32;
            let mut g = 0.0_f32;
            let mut b = 0.0_f32;
            let mut a = 0.0_f32;
            for (k, &w) in weights.iter().enumerate() {
                let sy = (top + k as i32).clamp(0, src_h_i32 - 1) as u32;
                let p = temp.row(sy)[dx];
                r += f32::from(p.r) * w;
                g += f32::from(p.g) * w;
                b += f32::from(p.b) * w;
                a += f32::from(p.a) * w;
            }
            let au = (a + 0.5).clamp(0.0, 65_535.0) as u16;
            *slot = Rgba16Premul::new_clamped(
                (r + 0.5).clamp(0.0, 65_535.0) as u16,
                (g + 0.5).clamp(0.0, 65_535.0) as u16,
                (b + 0.5).clamp(0.0, 65_535.0) as u16,
                au,
            );
        }
    }

    Ok(out)
}

/// Resize a [`LinearSurface16`] to `dst_width × dst_height` using radially symmetric EWA filtering.
pub fn resize_surface_ewa(
    src: &LinearSurface16,
    dst_width: u32,
    dst_height: u32,
    kernel: EwaKernel,
) -> CompositorResult<LinearSurface16> {
    let mut dst = LinearSurface16::new(dst_width, dst_height)?;
    let sx = f64::from(src.width()) / f64::from(dst_width);
    let sy = f64::from(src.height()) / f64::from(dst_height);
    let dst_to_src = Homography3x3::scale(sx, sy);
    let cfg = WarpConfig {
        filter: WarpFilterMode::Ewa(kernel),
        edge_mode: EdgeAddressMode::Clamp,
        max_anisotropy: 16.0,
        anti_ringing: true,
        composite_mode: CompositeMode16::PorterDuff(super::linear_blend16::PorterDuffOp16::Src),
        opacity: 1.0,
        clip: None,
    };
    warp_surface_homography(src, &mut dst, &dst_to_src, &cfg)?;
    Ok(dst)
}

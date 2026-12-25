//! High-speed GPU path triangulator, Wang's-formula Bezier flattener, stroke expander,
//! and 1 px outer signed-distance AA alpha-fade feather skirt generator.
//!
//! Designed for zero-MSAA rendering on WebGL2 and WebGPU: every filled polygon and expanded
//! stroke perimeter emits a 1 px outward feather skirt whose vertex alpha ramps smoothly
//! from `1.0` (core interior) to `0.0` (outer skirt edge), providing crisp analytical
//! edge anti-aliasing in a single standard alpha-blended pass.

use crate::paint::commands::{FillRule, LineCap, LineJoin, PathVerb, StrokeStyle, VectorPath};
use crate::paint::tree::Transform2D;
use crate::renderer::canvas_bridge::{
    VERTEX_STRIDE_FLOATS, VFLAG_AA_INNER, VFLAG_AA_OUTER, VFLAG_NONE, pack_vertex_flags,
    rgba_u32_to_f32_bits, scale_packed_rgba_alpha,
};
use serde::{Deserialize, Serialize};
use std::f32::consts::{FRAC_PI_2, PI};

/// Lightweight 2D `f32` vector used throughout GPU path tessellation.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn from_f64(x: f64, y: f64) -> Self {
        Self {
            x: x as f32,
            y: y as f32,
        }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }

    #[inline]
    pub fn scale(self, s: f32) -> Self {
        Self {
            x: self.x * s,
            y: self.y * s,
        }
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn neg(self) -> Self {
        Self {
            x: -self.x,
            y: -self.y,
        }
    }

    #[inline]
    pub fn dot(self, rhs: Self) -> f32 {
        self.x * rhs.x + self.y * rhs.y
    }

    #[inline]
    pub fn cross(self, rhs: Self) -> f32 {
        self.x * rhs.y - self.y * rhs.x
    }

    #[inline]
    pub fn len_sq(self) -> f32 {
        self.x * self.x + self.y * self.y
    }

    #[inline]
    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    #[inline]
    pub fn dist_sq(self, other: Self) -> f32 {
        self.sub(other).len_sq()
    }

    #[inline]
    pub fn dist(self, other: Self) -> f32 {
        self.sub(other).len()
    }

    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let l = self.len();
        if l > 1e-7 && l.is_finite() {
            Self {
                x: self.x / l,
                y: self.y / l,
            }
        } else {
            Self::ZERO
        }
    }

    /// Outward-right normal `(y, -x)` in Y-down screen coordinates for positive-area contours.
    #[inline]
    pub fn outward_normal(self) -> Self {
        Self {
            x: self.y,
            y: -self.x,
        }
    }

    /// Perpendicular rotated 90° clockwise in Y-down screen coordinates `(-y, x)`.
    #[inline]
    pub fn perp_left(self) -> Self {
        Self {
            x: -self.y,
            y: self.x,
        }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            x: self.x + (other.x - self.x) * t,
            y: self.y + (other.y - self.y) * t,
        }
    }
}

/// Tessellation quality and AA feather skirt parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TessConfig {
    /// Maximum chord deviation tolerance in device pixels for Wang's formula (default `0.25`).
    pub tolerance_px: f32,
    /// Outer AA feather skirt width in device pixels (default `1.0`).
    pub aa_feather_px: f32,
    /// When `true`, emit a 1 px outer AA alpha-fade skirt on polygon fills and stroke contours.
    pub enable_aa_feather: bool,
    /// Upper clamp on Wang's formula segment counts per Bezier span (default `256`).
    pub max_wang_segments: u32,
    /// Minimum Euclidean distance between consecutive polyline points (default `1e-4`).
    pub min_segment_len: f32,
    /// Arc discretization density for round caps and round joins (segments per radian).
    pub round_join_segments_per_rad: f32,
}

impl Default for TessConfig {
    fn default() -> Self {
        Self {
            tolerance_px: 0.25,
            aa_feather_px: 1.0,
            enable_aa_feather: true,
            max_wang_segments: 256,
            min_segment_len: 1e-4,
            round_join_segments_per_rad: 8.0,
        }
    }
}

impl TessConfig {
    pub fn without_aa() -> Self {
        Self {
            enable_aa_feather: false,
            ..Self::default()
        }
    }

    #[inline]
    pub fn effective_tolerance(&self) -> f32 {
        if self.tolerance_px.is_finite() && self.tolerance_px > 1e-4 {
            self.tolerance_px
        } else {
            0.25
        }
    }

    #[inline]
    pub fn effective_feather(&self) -> f32 {
        if self.enable_aa_feather && self.aa_feather_px.is_finite() && self.aa_feather_px > 0.0 {
            self.aa_feather_px
        } else {
            0.0
        }
    }
}

/// Single intermediate vertex emitted by the GPU path tessellator before color packing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TessVertex {
    pub pos: Vec2,
    pub uv: Vec2,
    /// Coverage alpha multiplier: `1.0` for interior/core vertices, `0.0` for AA feather outer edge.
    pub alpha_scale: f32,
    pub flags: u32,
}

impl TessVertex {
    #[inline]
    pub const fn core(pos: Vec2, uv: Vec2) -> Self {
        Self {
            pos,
            uv,
            alpha_scale: 1.0,
            flags: VFLAG_NONE,
        }
    }

    #[inline]
    pub const fn inner_aa(pos: Vec2, uv: Vec2) -> Self {
        Self {
            pos,
            uv,
            alpha_scale: 1.0,
            flags: VFLAG_AA_INNER,
        }
    }

    #[inline]
    pub const fn outer_aa(pos: Vec2, uv: Vec2) -> Self {
        Self {
            pos,
            uv,
            alpha_scale: 0.0,
            flags: VFLAG_AA_OUTER,
        }
    }
}

/// Indexed triangle mesh produced by [`tessellate_path_fill`], [`tessellate_path_stroke`],
/// [`tessellate_polygon_fill`], or [`tessellate_rect_quad`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TessMesh {
    pub vertices: Vec<TessVertex>,
    pub indices: Vec<u32>,
    /// Number of vertices belonging to the core solid/interior triangulation.
    pub core_vertex_count: u32,
    /// Number of vertices emitted specifically for the outer AA feather skirt.
    pub feather_vertex_count: u32,
    /// Number of indices belonging to the core solid/interior triangles.
    pub core_index_count: u32,
    /// Number of indices emitted specifically for the outer AA feather skirt quads.
    pub feather_index_count: u32,
    /// Tight world/device-space bounding box `[min_x, min_y, max_x, max_y]`.
    pub bounds: [f32; 4],
}

impl TessMesh {
    pub fn new() -> Self {
        Self {
            vertices: Vec::new(),
            indices: Vec::new(),
            core_vertex_count: 0,
            feather_vertex_count: 0,
            core_index_count: 0,
            feather_index_count: 0,
            bounds: [
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ],
        }
    }

    pub fn with_capacity(verts: usize, idxs: usize) -> Self {
        Self {
            vertices: Vec::with_capacity(verts),
            indices: Vec::with_capacity(idxs),
            core_vertex_count: 0,
            feather_vertex_count: 0,
            core_index_count: 0,
            feather_index_count: 0,
            bounds: [
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ],
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty() || self.vertices.is_empty()
    }

    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    #[inline]
    pub fn push_core_vertex(&mut self, v: TessVertex) -> u32 {
        let idx = self.vertices.len() as u32;
        self.include_point(v.pos);
        self.vertices.push(v);
        self.core_vertex_count = self.core_vertex_count.saturating_add(1);
        idx
    }

    #[inline]
    pub fn push_feather_vertex(&mut self, v: TessVertex) -> u32 {
        let idx = self.vertices.len() as u32;
        self.include_point(v.pos);
        self.vertices.push(v);
        self.feather_vertex_count = self.feather_vertex_count.saturating_add(1);
        idx
    }

    #[inline]
    pub fn push_core_triangle(&mut self, i0: u32, i1: u32, i2: u32) {
        self.indices.push(i0);
        self.indices.push(i1);
        self.indices.push(i2);
        self.core_index_count = self.core_index_count.saturating_add(3);
    }

    #[inline]
    pub fn push_feather_triangle(&mut self, i0: u32, i1: u32, i2: u32) {
        self.indices.push(i0);
        self.indices.push(i1);
        self.indices.push(i2);
        self.feather_index_count = self.feather_index_count.saturating_add(3);
    }

    #[inline]
    fn include_point(&mut self, p: Vec2) {
        if p.is_finite() {
            self.bounds[0] = self.bounds[0].min(p.x);
            self.bounds[1] = self.bounds[1].min(p.y);
            self.bounds[2] = self.bounds[2].max(p.x);
            self.bounds[3] = self.bounds[3].max(p.y);
        }
    }

    /// Merge another [`TessMesh`] into `self`, rebasing indices automatically.
    pub fn append(&mut self, other: &Self) {
        if other.is_empty() {
            return;
        }
        let base = self.vertices.len() as u32;
        self.vertices.reserve(other.vertices.len());
        for &v in &other.vertices {
            self.include_point(v.pos);
            self.vertices.push(v);
        }
        self.indices.reserve(other.indices.len());
        for &idx in &other.indices {
            self.indices.push(base.saturating_add(idx));
        }
        self.core_vertex_count = self
            .core_vertex_count
            .saturating_add(other.core_vertex_count);
        self.feather_vertex_count = self
            .feather_vertex_count
            .saturating_add(other.feather_vertex_count);
        self.core_index_count = self.core_index_count.saturating_add(other.core_index_count);
        self.feather_index_count = self
            .feather_index_count
            .saturating_add(other.feather_index_count);
    }

    /// Compute total unsigned triangle area of the core triangulation (useful for verification).
    pub fn core_triangle_area(&self) -> f64 {
        let limit = (self.core_index_count as usize).min(self.indices.len());
        let mut total = 0.0f64;
        let mut i = 0usize;
        while i + 2 < limit {
            let a = self.vertices[self.indices[i] as usize].pos;
            let b = self.vertices[self.indices[i + 1] as usize].pos;
            let c = self.vertices[self.indices[i + 2] as usize].pos;
            let abx = f64::from(b.x) - f64::from(a.x);
            let aby = f64::from(b.y) - f64::from(a.y);
            let acx = f64::from(c.x) - f64::from(a.x);
            let acy = f64::from(c.y) - f64::from(a.y);
            total += 0.5 * (abx * acy - aby * acx).abs();
            i += 3;
        }
        total
    }

    /// Pack this mesh into flat GPU vertex (`6` floats/vertex) and index buffers, applying
    /// `base_rgba` modulated by each vertex's `alpha_scale` and `extra_flags`.
    ///
    /// Returns `(vertex_offset, vertex_count, index_offset, index_count)`.
    pub fn emit_into_gpu_buffers(
        &self,
        base_rgba: u32,
        extra_flags: u32,
        vertices_out: &mut Vec<f32>,
        indices_out: &mut Vec<u32>,
    ) -> (u32, u32, u32, u32) {
        if self.is_empty() {
            return (0, 0, 0, 0);
        }
        let vertex_offset = (vertices_out.len() / VERTEX_STRIDE_FLOATS) as u32;
        let index_offset = indices_out.len() as u32;

        vertices_out.reserve(self.vertices.len() * VERTEX_STRIDE_FLOATS);
        for v in &self.vertices {
            let rgba = if (v.alpha_scale - 1.0).abs() <= 1e-6 {
                base_rgba
            } else {
                scale_packed_rgba_alpha(base_rgba, v.alpha_scale)
            };
            vertices_out.push(v.pos.x);
            vertices_out.push(v.pos.y);
            vertices_out.push(v.uv.x);
            vertices_out.push(v.uv.y);
            vertices_out.push(rgba_u32_to_f32_bits(rgba));
            vertices_out.push(pack_vertex_flags(v.flags | extra_flags));
        }

        indices_out.reserve(self.indices.len());
        for &idx in &self.indices {
            indices_out.push(vertex_offset.saturating_add(idx));
        }

        (
            vertex_offset,
            self.vertices.len() as u32,
            index_offset,
            self.indices.len() as u32,
        )
    }
}

/// Flattened polyline contour produced by [`flatten_vector_path`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlattenedSubpath {
    pub points: Vec<Vec2>,
    pub closed: bool,
}

impl FlattenedSubpath {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

// ============================================================================
// Wang's Formula Analytical Bezier Flattening
// ============================================================================

/// Compute the analytical segment count required to flatten a quadratic Bezier `(p0, p1, p2)`
/// within `tolerance` pixels using Wang's formula:
/// `n = ceil(sqrt(0.25 * ||p0 - 2*p1 + p2|| / tolerance))`.
#[inline]
pub fn wang_quad_segments(p0: Vec2, p1: Vec2, p2: Vec2, tolerance: f32, max_segments: u32) -> u32 {
    let tol = if tolerance.is_finite() && tolerance > 1e-5 {
        tolerance
    } else {
        0.25
    };
    let cap = max_segments.max(1);
    let ddx = p0.x - 2.0 * p1.x + p2.x;
    let ddy = p0.y - 2.0 * p1.y + p2.y;
    let d = ddx.hypot(ddy);
    if !d.is_finite() || d <= 1e-6 {
        return 1;
    }
    let n = (0.25 * d / tol).sqrt().ceil();
    if !n.is_finite() || n <= 1.0 {
        1
    } else {
        (n as u32).clamp(1, cap)
    }
}

/// Compute the analytical segment count required to flatten a cubic Bezier `(p0, p1, p2, p3)`
/// within `tolerance` pixels using Wang's formula:
/// `n = ceil(sqrt(0.75 * max(||p0 - 2*p1 + p2||, ||p1 - 2*p2 + p3||) / tolerance))`.
#[inline]
pub fn wang_cubic_segments(
    p0: Vec2,
    p1: Vec2,
    p2: Vec2,
    p3: Vec2,
    tolerance: f32,
    max_segments: u32,
) -> u32 {
    let tol = if tolerance.is_finite() && tolerance > 1e-5 {
        tolerance
    } else {
        0.25
    };
    let cap = max_segments.max(1);
    let a = Vec2::new(p0.x - 2.0 * p1.x + p2.x, p0.y - 2.0 * p1.y + p2.y);
    let b = Vec2::new(p1.x - 2.0 * p2.x + p3.x, p1.y - 2.0 * p2.y + p3.y);
    let max_d = a.len().max(b.len());
    if !max_d.is_finite() || max_d <= 1e-6 {
        return 1;
    }
    let n = (0.75 * max_d / tol).sqrt().ceil();
    if !n.is_finite() || n <= 1.0 {
        1
    } else {
        (n as u32).clamp(1, cap)
    }
}

/// Flatten a quadratic Bezier `(p0, p1, p2)` into `out` (appending `1..=N` endpoints, excluding `p0`)
/// using Wang's formula and exact Horner evaluation.
pub fn flatten_quad_wang(
    p0: Vec2,
    p1: Vec2,
    p2: Vec2,
    tolerance: f32,
    max_segments: u32,
    out: &mut Vec<Vec2>,
) -> u32 {
    let n = wang_quad_segments(p0, p1, p2, tolerance, max_segments);
    if n <= 1 {
        out.push(p2);
        return 1;
    }
    let inv_n = 1.0 / (n as f32);
    // B(t) = a*t^2 + b*t + c
    let ax = p0.x - 2.0 * p1.x + p2.x;
    let ay = p0.y - 2.0 * p1.y + p2.y;
    let bx = 2.0 * (p1.x - p0.x);
    let by = 2.0 * (p1.y - p0.y);
    out.reserve(n as usize);
    for step in 1..n {
        let t = (step as f32) * inv_n;
        let x = (ax * t + bx) * t + p0.x;
        let y = (ay * t + by) * t + p0.y;
        out.push(Vec2::new(x, y));
    }
    out.push(p2);
    n
}

/// Flatten a cubic Bezier `(p0, p1, p2, p3)` into `out` (appending `1..=N` endpoints, excluding `p0`)
/// using Wang's formula and exact Horner evaluation.
pub fn flatten_cubic_wang(
    p0: Vec2,
    p1: Vec2,
    p2: Vec2,
    p3: Vec2,
    tolerance: f32,
    max_segments: u32,
    out: &mut Vec<Vec2>,
) -> u32 {
    let n = wang_cubic_segments(p0, p1, p2, p3, tolerance, max_segments);
    if n <= 1 {
        out.push(p3);
        return 1;
    }
    let inv_n = 1.0 / (n as f32);
    // B(t) = ((a*t + b)*t + c)*t + d
    let ax = -p0.x + 3.0 * p1.x - 3.0 * p2.x + p3.x;
    let ay = -p0.y + 3.0 * p1.y - 3.0 * p2.y + p3.y;
    let bx = 3.0 * (p0.x - 2.0 * p1.x + p2.x);
    let by = 3.0 * (p0.y - 2.0 * p1.y + p2.y);
    let cx = 3.0 * (p1.x - p0.x);
    let cy = 3.0 * (p1.y - p0.y);
    out.reserve(n as usize);
    for step in 1..n {
        let t = (step as f32) * inv_n;
        let x = ((ax * t + bx) * t + cx) * t + p0.x;
        let y = ((ay * t + by) * t + cy) * t + p0.y;
        out.push(Vec2::new(x, y));
    }
    out.push(p3);
    n
}

/// Transform and flatten a [`VectorPath`] into device-space polylines using Wang's formula.
pub fn flatten_vector_path(
    path: &VectorPath,
    transform: &Transform2D,
    config: &TessConfig,
) -> Vec<FlattenedSubpath> {
    let tol = config.effective_tolerance();
    let max_seg = config.max_wang_segments.max(1);
    let min_dist_sq = config.min_segment_len * config.min_segment_len;

    let mut subpaths: Vec<FlattenedSubpath> = Vec::new();
    let mut current: Vec<Vec2> = Vec::new();
    let mut cur = Vec2::ZERO;
    let mut start = Vec2::ZERO;
    let mut has_cur = false;

    let xform = |x: f64, y: f64| -> Vec2 {
        let (tx, ty) = transform.transform_point(x, y);
        Vec2::from_f64(tx, ty)
    };

    let push_dedup = |pts: &mut Vec<Vec2>, p: Vec2| {
        if !p.is_finite() {
            return;
        }
        if let Some(&last) = pts.last()
            && last.dist_sq(p) <= min_dist_sq
        {
            return;
        }
        pts.push(p);
    };

    let flush_subpath =
        |subpaths: &mut Vec<FlattenedSubpath>, pts: &mut Vec<Vec2>, closed: bool| {
            if pts.is_empty() {
                return;
            }
            if closed {
                while pts.len() > 1
                    && pts
                        .last()
                        .is_some_and(|&last| pts[0].dist_sq(last) <= min_dist_sq)
                {
                    pts.pop();
                }
            }
            if !pts.is_empty() {
                subpaths.push(FlattenedSubpath {
                    points: std::mem::take(pts),
                    closed,
                });
            }
        };

    let mut scratch: Vec<Vec2> = Vec::with_capacity(32);

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                flush_subpath(&mut subpaths, &mut current, false);
                let p = xform(x, y);
                if p.is_finite() {
                    current.push(p);
                    cur = p;
                    start = p;
                    has_cur = true;
                }
            }
            PathVerb::LineTo { x, y } => {
                let p = xform(x, y);
                if !has_cur {
                    if p.is_finite() {
                        current.push(p);
                        cur = p;
                        start = p;
                        has_cur = true;
                    }
                } else if p.is_finite() {
                    push_dedup(&mut current, p);
                    cur = p;
                }
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let p1 = xform(x1, y1);
                let p2 = xform(x, y);
                if !has_cur {
                    if p2.is_finite() {
                        current.push(p2);
                        cur = p2;
                        start = p2;
                        has_cur = true;
                    }
                    continue;
                }
                if p1.is_finite() && p2.is_finite() {
                    scratch.clear();
                    flatten_quad_wang(cur, p1, p2, tol, max_seg, &mut scratch);
                    for &pt in &scratch {
                        push_dedup(&mut current, pt);
                    }
                    cur = p2;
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
                let p1 = xform(x1, y1);
                let p2 = xform(x2, y2);
                let p3 = xform(x, y);
                if !has_cur {
                    if p3.is_finite() {
                        current.push(p3);
                        cur = p3;
                        start = p3;
                        has_cur = true;
                    }
                    continue;
                }
                if p1.is_finite() && p2.is_finite() && p3.is_finite() {
                    scratch.clear();
                    flatten_cubic_wang(cur, p1, p2, p3, tol, max_seg, &mut scratch);
                    for &pt in &scratch {
                        push_dedup(&mut current, pt);
                    }
                    cur = p3;
                }
            }
            PathVerb::Close => {
                flush_subpath(&mut subpaths, &mut current, true);
                cur = start;
                has_cur = false;
            }
        }
    }

    flush_subpath(&mut subpaths, &mut current, false);
    subpaths
}

// ============================================================================
// Polygon Geometry, Hole Bridging, Monotone & Ear-Clipping Fill Triangulation
// ============================================================================

/// Compute the signed area of a closed polygon ring (`> 0` for clockwise in screen Y-down coords).
pub fn signed_polygon_area(pts: &[Vec2]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for i in 0..n {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        sum += f64::from(a.x) * f64::from(b.y) - f64::from(b.x) * f64::from(a.y);
    }
    0.5 * sum
}

/// Remove consecutive duplicate and strictly collinear redundant vertices from a closed ring.
fn clean_closed_ring(pts: &[Vec2], min_dist_sq: f32) -> Vec<Vec2> {
    let mut dedup: Vec<Vec2> = Vec::with_capacity(pts.len());
    for &p in pts {
        if !p.is_finite() {
            continue;
        }
        if let Some(&last) = dedup.last()
            && last.dist_sq(p) <= min_dist_sq
        {
            continue;
        }
        dedup.push(p);
    }
    while dedup.len() > 1
        && dedup
            .last()
            .is_some_and(|&last| dedup[0].dist_sq(last) <= min_dist_sq)
    {
        dedup.pop();
    }
    if dedup.len() < 3 {
        return dedup;
    }

    // Remove zero-area spikes / strictly collinear interior vertices.
    let mut out: Vec<Vec2> = Vec::with_capacity(dedup.len());
    let n = dedup.len();
    for i in 0..n {
        let prev = dedup[(i + n - 1) % n];
        let curr = dedup[i];
        let next = dedup[(i + 1) % n];
        let d1 = curr.sub(prev);
        let d2 = next.sub(curr);
        let cross = d1.cross(d2);
        let scale = d1.len() * d2.len();
        if scale > 1e-10 && (cross.abs() > 1e-6 * scale || d1.dot(d2) < 0.0) {
            out.push(curr);
        }
    }
    if out.len() >= 3 { out } else { dedup }
}

/// Winding number test for a point relative to a closed polygon ring.
fn point_in_ring_winding(p: Vec2, ring: &[Vec2]) -> i32 {
    let n = ring.len();
    if n < 3 {
        return 0;
    }
    let mut winding = 0i32;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        if a.y <= p.y {
            if b.y > p.y && b.sub(a).cross(p.sub(a)) > 0.0 {
                winding += 1;
            }
        } else if b.y <= p.y && b.sub(a).cross(p.sub(a)) < 0.0 {
            winding -= 1;
        }
    }
    winding
}

/// Even-odd ray-casting test for point containment inside a closed polygon ring.
fn point_in_ring_even_odd(p: Vec2, ring: &[Vec2]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        if (a.y > p.y) != (b.y > p.y) {
            let denom = b.y - a.y;
            if denom.abs() > 1e-12 {
                let x_hit = a.x + (p.y - a.y) * (b.x - a.x) / denom;
                if p.x < x_hit {
                    inside = !inside;
                }
            }
        }
    }
    inside
}

/// Test whether point `p` lies inside or on the boundary of positively-oriented triangle `(a, b, c)`.
#[inline]
fn point_in_triangle_pos(p: Vec2, a: Vec2, b: Vec2, c: Vec2) -> bool {
    const EPS: f32 = -1e-6;
    let c1 = b.sub(a).cross(p.sub(a));
    let c2 = c.sub(b).cross(p.sub(b));
    let c3 = a.sub(c).cross(p.sub(c));
    c1 >= EPS && c2 >= EPS && c3 >= EPS
}

/// Test whether a simple positive-area ring is Y-monotone (has exactly one local `(y, x)` minimum).
fn is_y_monotone(ring: &[Vec2]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut local_min_count = 0usize;
    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];
        let lt_prev = curr.y < prev.y || (curr.y == prev.y && curr.x < prev.x);
        let lt_next = curr.y < next.y || (curr.y == next.y && curr.x < next.x);
        if lt_prev && lt_next {
            local_min_count += 1;
            if local_min_count > 1 {
                return false;
            }
        }
    }
    local_min_count == 1
}

/// Fast `O(n)` Garey-Johnson-Preparata-Tarjan stack triangulation for a Y-monotone
/// positive-signed-area polygon ring. Returns `None` if numerical degeneracy occurs.
fn triangulate_y_monotone_ring(ring: &[Vec2]) -> Option<Vec<[u32; 3]>> {
    let n = ring.len();
    if n < 3 {
        return Some(Vec::new());
    }
    if n == 3 {
        return Some(vec![[0, 1, 2]]);
    }

    let cmp_yx = |a: usize, b: usize| -> std::cmp::Ordering {
        ring[a]
            .y
            .total_cmp(&ring[b].y)
            .then_with(|| ring[a].x.total_cmp(&ring[b].x))
            .then_with(|| a.cmp(&b))
    };

    let mut top_idx = 0usize;
    let mut bot_idx = 0usize;
    for i in 1..n {
        if cmp_yx(i, top_idx).is_lt() {
            top_idx = i;
        }
        if cmp_yx(i, bot_idx).is_gt() {
            bot_idx = i;
        }
    }

    // Build right chain (forward from top_idx to bot_idx) and left chain (backward).
    let mut right_chain: Vec<usize> = Vec::new();
    let mut idx = (top_idx + 1) % n;
    while idx != bot_idx {
        right_chain.push(idx);
        idx = (idx + 1) % n;
        if right_chain.len() > n {
            return None;
        }
    }

    let mut left_chain: Vec<usize> = Vec::new();
    let mut idx_l = (top_idx + n - 1) % n;
    while idx_l != bot_idx {
        left_chain.push(idx_l);
        idx_l = (idx_l + n - 1) % n;
        if left_chain.len() > n {
            return None;
        }
    }

    // Merge the two monotone chains into top-to-bottom order with chain side tags.
    // `is_right = true` for right_chain, `false` for left_chain.
    let mut sorted: Vec<(usize, bool)> = Vec::with_capacity(n);
    sorted.push((top_idx, true));
    let mut ri = 0usize;
    let mut li = 0usize;
    while ri < right_chain.len() && li < left_chain.len() {
        if cmp_yx(right_chain[ri], left_chain[li]).is_le() {
            sorted.push((right_chain[ri], true));
            ri += 1;
        } else {
            sorted.push((left_chain[li], false));
            li += 1;
        }
    }
    while ri < right_chain.len() {
        sorted.push((right_chain[ri], true));
        ri += 1;
    }
    while li < left_chain.len() {
        sorted.push((left_chain[li], false));
        li += 1;
    }
    sorted.push((bot_idx, false));

    if sorted.len() != n {
        return None;
    }

    let mut tris: Vec<[u32; 3]> = Vec::with_capacity(n - 2);
    let mut stack: Vec<(usize, bool)> = Vec::with_capacity(n);
    stack.push(sorted[0]);
    stack.push(sorted[1]);
    let mut prev = sorted[1];

    for &(u_idx, u_right) in &sorted[2..n - 1] {
        let top_right = stack.last()?.1;
        if u_right != top_right {
            // Opposite chains: connect u_idx to every vertex on the stack except the bottom-most.
            while stack.len() > 1 {
                let (v1, _) = stack.pop()?;
                let (v2, _) = *stack.last()?;
                push_oriented_tri(&mut tris, ring, u_idx, v1, v2);
            }
            stack.pop();
            stack.push(prev);
            stack.push((u_idx, u_right));
        } else {
            // Same chain: pop vertices while the diagonal lies strictly inside the polygon.
            let mut last_popped = stack.pop()?;
            while let Some(&peek) = stack.last() {
                let a = ring[peek.0];
                let b = ring[last_popped.0];
                let c = ring[u_idx];
                let cross = b.sub(a).cross(c.sub(b));
                let is_inside = if u_right { cross > 1e-6 } else { cross < -1e-6 };
                if !is_inside {
                    break;
                }
                push_oriented_tri(&mut tris, ring, u_idx, last_popped.0, peek.0);
                last_popped = stack.pop()?;
            }
            stack.push(last_popped);
            stack.push((u_idx, u_right));
        }
        prev = (u_idx, u_right);
    }

    // Connect bottom vertex to every adjacent pair remaining on the stack.
    while stack.len() > 1 {
        let (v1, _) = stack.pop()?;
        let (v2, _) = *stack.last()?;
        push_oriented_tri(&mut tris, ring, bot_idx, v1, v2);
    }

    if tris.len() != n - 2 {
        return None;
    }

    // Verify area conservation against the analytical signed polygon area.
    let expected_area = signed_polygon_area(ring).abs();
    let mut tri_area = 0.0f64;
    for &[i0, i1, i2] in &tris {
        let a = ring[i0 as usize];
        let b = ring[i1 as usize];
        let c = ring[i2 as usize];
        let cross = (f64::from(b.x) - f64::from(a.x)) * (f64::from(c.y) - f64::from(a.y))
            - (f64::from(b.y) - f64::from(a.y)) * (f64::from(c.x) - f64::from(a.x));
        tri_area += 0.5 * cross.abs();
    }
    let area_tol = expected_area * 1e-3 + 1e-2;
    if (tri_area - expected_area).abs() <= area_tol {
        Some(tris)
    } else {
        None
    }
}

#[inline]
fn push_oriented_tri(tris: &mut Vec<[u32; 3]>, ring: &[Vec2], i0: usize, i1: usize, i2: usize) {
    let a = ring[i0];
    let b = ring[i1];
    let c = ring[i2];
    if b.sub(a).cross(c.sub(a)) >= 0.0 {
        tris.push([i0 as u32, i1 as u32, i2 as u32]);
    } else {
        tris.push([i0 as u32, i2 as u32, i1 as u32]);
    }
}

/// Robust ear-clipping triangulator for arbitrary simple positive-signed-area polygons
/// (including non-monotone shapes and hole-bridged rings).
fn triangulate_ear_clipping(ring: &[Vec2]) -> Vec<[u32; 3]> {
    let n = ring.len();
    if n < 3 {
        return Vec::new();
    }
    if n == 3 {
        return vec![[0, 1, 2]];
    }

    let mut active: Vec<usize> = (0..n).collect();
    let mut tris: Vec<[u32; 3]> = Vec::with_capacity(n - 2);
    let mut guard = n.saturating_mul(n).saturating_add(16);

    while active.len() > 3 && guard > 0 {
        guard -= 1;
        let m = active.len();
        let mut ear_found = false;

        for i in 0..m {
            let prev_idx = active[(i + m - 1) % m];
            let curr_idx = active[i];
            let next_idx = active[(i + 1) % m];
            let a = ring[prev_idx];
            let b = ring[curr_idx];
            let c = ring[next_idx];

            // Must be strictly convex in positive-area orientation.
            let cross = b.sub(a).cross(c.sub(a));
            if cross <= 1e-7 {
                continue;
            }

            // Ensure no other active vertex lies inside triangle (a, b, c).
            let mut blocked = false;
            for &other_idx in &active {
                if other_idx == prev_idx || other_idx == curr_idx || other_idx == next_idx {
                    continue;
                }
                let p = ring[other_idx];
                // Skip bridge-coincident vertices sharing exact coordinates with triangle corners.
                if p.dist_sq(a) <= 1e-10 || p.dist_sq(b) <= 1e-10 || p.dist_sq(c) <= 1e-10 {
                    continue;
                }
                if point_in_triangle_pos(p, a, b, c) {
                    blocked = true;
                    break;
                }
            }

            if !blocked {
                tris.push([prev_idx as u32, curr_idx as u32, next_idx as u32]);
                active.remove(i);
                ear_found = true;
                break;
            }
        }

        if !ear_found {
            // Relaxed pass for degenerate / collinear ears so triangulation always terminates cleanly.
            let mut best_idx = 0usize;
            let mut best_cross = f32::NEG_INFINITY;
            for i in 0..m {
                let a = ring[active[(i + m - 1) % m]];
                let b = ring[active[i]];
                let c = ring[active[(i + 1) % m]];
                let cr = b.sub(a).cross(c.sub(a));
                if cr > best_cross {
                    best_cross = cr;
                    best_idx = i;
                }
            }
            let prev_idx = active[(best_idx + m - 1) % m];
            let curr_idx = active[best_idx];
            let next_idx = active[(best_idx + 1) % m];
            if best_cross.abs() > 1e-9 {
                push_oriented_tri(&mut tris, ring, prev_idx, curr_idx, next_idx);
            }
            active.remove(best_idx);
        }
    }

    if active.len() == 3 {
        push_oriented_tri(&mut tris, ring, active[0], active[1], active[2]);
    }
    tris
}

/// Bridge a single negative-area hole ring into a positive-area outer polygon ring using
/// David Eberly's rightmost-vertex horizontal ray visibility bridge algorithm.
fn bridge_single_hole(outer: &mut Vec<Vec2>, hole: &[Vec2]) {
    if outer.len() < 3 || hole.len() < 3 {
        return;
    }

    // 1. Find the rightmost vertex M of the hole (tie-break lowest y).
    let mut hole_idx = 0usize;
    for (i, &p) in hole.iter().enumerate().skip(1) {
        if p.x > hole[hole_idx].x || (p.x == hole[hole_idx].x && p.y < hole[hole_idx].y) {
            hole_idx = i;
        }
    }
    let m = hole[hole_idx];

    // 2. Cast a horizontal ray from M in the +X direction to find the closest intersection I
    //    on an edge of `outer`.
    let n = outer.len();
    let mut best_x = f32::INFINITY;
    let mut best_edge = 0usize;
    let mut found_hit = false;

    for i in 0..n {
        let a = outer[i];
        let b = outer[(i + 1) % n];
        if (a.y <= m.y && b.y > m.y) || (b.y <= m.y && a.y > m.y) {
            let denom = b.y - a.y;
            if denom.abs() > 1e-12 {
                let x_hit = a.x + (m.y - a.y) * (b.x - a.x) / denom;
                if x_hit >= m.x - 1e-6 && x_hit < best_x {
                    best_x = x_hit;
                    best_edge = i;
                    found_hit = true;
                }
            }
        }
    }

    // 3. Choose the visible bridge endpoint P on `outer`.
    let bridge_outer_idx = if found_hit {
        let a_idx = best_edge;
        let b_idx = (best_edge + 1) % n;
        let p_cand_idx = if outer[a_idx].x >= outer[b_idx].x {
            a_idx
        } else {
            b_idx
        };
        let p_cand = outer[p_cand_idx];
        let hit_pt = Vec2::new(best_x, m.y);

        // Check if any reflex vertex of `outer` lies inside triangle (M, I, P_cand);
        // if so, pick the one minimizing angle from +X ray (tie-break closest to M).
        let mut chosen = p_cand_idx;
        let mut best_cos = f32::NEG_INFINITY;
        let mut best_dist = f32::INFINITY;

        // Orient triangle (M, hit_pt, p_cand) positively for containment test.
        let tri_area = hit_pt.sub(m).cross(p_cand.sub(m));
        if tri_area.abs() > 1e-6 {
            let (ta, tb, tc) = if tri_area > 0.0 {
                (m, hit_pt, p_cand)
            } else {
                (m, p_cand, hit_pt)
            };
            for (i, &v) in outer.iter().enumerate() {
                if i == p_cand_idx || v.x < m.x - 1e-6 {
                    continue;
                }
                if point_in_triangle_pos(v, ta, tb, tc) {
                    let prev = outer[(i + n - 1) % n];
                    let next = outer[(i + 1) % n];
                    // Reflex vertex in positive-area ring has negative turn.
                    if v.sub(prev).cross(next.sub(v)) < 0.0 {
                        let d = v.sub(m);
                        let dist = d.len();
                        if dist > 1e-6 {
                            let cos_ang = d.x / dist;
                            if cos_ang > best_cos + 1e-5
                                || ((cos_ang - best_cos).abs() <= 1e-5 && dist < best_dist)
                            {
                                best_cos = cos_ang;
                                best_dist = dist;
                                chosen = i;
                            }
                        }
                    }
                }
            }
        }
        chosen
    } else {
        // Fallback: closest vertex in outer.
        outer
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.dist_sq(m).total_cmp(&b.dist_sq(m)))
            .map_or(0, |(idx, _)| idx)
    };

    // 4. Splice `hole` (starting at `hole_idx`) into `outer` at `bridge_outer_idx`.
    let mut spliced = Vec::with_capacity(outer.len() + hole.len() + 2);
    spliced.extend_from_slice(&outer[..=bridge_outer_idx]);
    for k in 0..hole.len() {
        spliced.push(hole[(hole_idx + k) % hole.len()]);
    }
    spliced.push(hole[hole_idx]);
    spliced.push(outer[bridge_outer_idx]);
    if bridge_outer_idx + 1 < outer.len() {
        spliced.extend_from_slice(&outer[bridge_outer_idx + 1..]);
    }
    *outer = spliced;
}

/// Emit a 1 px outward signed-distance AA alpha-fade feather skirt around a closed polygon contour.
///
/// The contour `ring` must be oriented consistently (`signed_polygon_area > 0` for outer boundaries,
/// `< 0` for holes so `(ty, -tx)` points strictly outward into empty space).
///
/// For a contour of `N >= 3` vertices, emits:
/// - `N` inner perimeter vertices (`alpha_scale = 1.0`, `VFLAG_AA_INNER`)
/// - `N` outer feather vertices (`alpha_scale = 0.0`, `VFLAG_AA_OUTER`)
/// - `2 * N` triangles (`6 * N` indices) forming a watertight miter-clamped quad ring.
fn append_closed_contour_aa_skirt(
    mesh: &mut TessMesh,
    ring: &[Vec2],
    feather_px: f32,
    uv_bounds: [f32; 4],
) {
    let n = ring.len();
    if n < 3 || feather_px <= 0.0 {
        return;
    }

    let uv_of = |p: Vec2| -> Vec2 { compute_uv(p, uv_bounds) };
    let mut inner_indices = Vec::with_capacity(n);
    let mut outer_indices = Vec::with_capacity(n);

    const MAX_MITER: f32 = 2.5;

    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];

        let e0 = curr.sub(prev).normalize_or_zero();
        let e1 = next.sub(curr).normalize_or_zero();
        let n0 = e0.outward_normal();
        let n1 = e1.outward_normal();

        let bisect = n0.add(n1);
        let bisect_len = bisect.len();
        let offset = if bisect_len > 1e-4 {
            let dir = bisect.scale(1.0 / bisect_len);
            let denom = dir.dot(n0).max(1.0 / MAX_MITER);
            dir.scale((feather_px / denom).min(feather_px * MAX_MITER))
        } else {
            n0.scale(feather_px)
        };

        let outer_pos = curr.add(offset);
        inner_indices.push(mesh.push_core_vertex(TessVertex::inner_aa(curr, uv_of(curr))));
        outer_indices
            .push(mesh.push_feather_vertex(TessVertex::outer_aa(outer_pos, uv_of(outer_pos))));
    }

    for i in 0..n {
        let j = (i + 1) % n;
        let i0 = inner_indices[i];
        let i1 = inner_indices[j];
        let o0 = outer_indices[i];
        let o1 = outer_indices[j];
        mesh.push_feather_triangle(i0, o0, o1);
        mesh.push_feather_triangle(i0, o1, i1);
    }
}

/// Attach a 1 px outward AA feather skirt directly onto ALREADY-EMITTED core ring vertices
/// (adding `N` outer feather vertices and `6 * N` feather indices with zero duplicate inner vertices).
fn append_attached_aa_skirt(
    mesh: &mut TessMesh,
    ring: &[Vec2],
    inner_vertex_indices: &[u32],
    feather_px: f32,
    uv_bounds: [f32; 4],
) {
    let n = ring.len();
    if n < 3 || n != inner_vertex_indices.len() || feather_px <= 0.0 {
        return;
    }

    const MAX_MITER: f32 = 2.5;
    let mut outer_indices = Vec::with_capacity(n);

    for i in 0..n {
        let prev = ring[(i + n - 1) % n];
        let curr = ring[i];
        let next = ring[(i + 1) % n];

        let e0 = curr.sub(prev).normalize_or_zero();
        let e1 = next.sub(curr).normalize_or_zero();
        let n0 = e0.outward_normal();
        let n1 = e1.outward_normal();

        let bisect = n0.add(n1);
        let bisect_len = bisect.len();
        let offset = if bisect_len > 1e-4 {
            let dir = bisect.scale(1.0 / bisect_len);
            let denom = dir.dot(n0).max(1.0 / MAX_MITER);
            dir.scale((feather_px / denom).min(feather_px * MAX_MITER))
        } else {
            n0.scale(feather_px)
        };

        // Mark the existing core perimeter vertex with VFLAG_AA_INNER.
        let inner_v = inner_vertex_indices[i] as usize;
        if let Some(v) = mesh.vertices.get_mut(inner_v) {
            v.flags |= VFLAG_AA_INNER;
        }
        let outer_pos = curr.add(offset);
        outer_indices.push(mesh.push_feather_vertex(TessVertex::outer_aa(
            outer_pos,
            compute_uv(outer_pos, uv_bounds),
        )));
    }

    for i in 0..n {
        let j = (i + 1) % n;
        let i0 = inner_vertex_indices[i];
        let i1 = inner_vertex_indices[j];
        let o0 = outer_indices[i];
        let o1 = outer_indices[j];
        mesh.push_feather_triangle(i0, o0, o1);
        mesh.push_feather_triangle(i0, o1, i1);
    }
}

#[inline]
fn compute_uv(p: Vec2, bounds: [f32; 4]) -> Vec2 {
    let w = bounds[2] - bounds[0];
    let h = bounds[3] - bounds[1];
    let u = if w.abs() > 1e-6 {
        (p.x - bounds[0]) / w
    } else {
        0.0
    };
    let v = if h.abs() > 1e-6 {
        (p.y - bounds[1]) / h
    } else {
        0.0
    };
    Vec2::new(u, v)
}

fn compute_rings_bounds(rings: &[Vec<Vec2>]) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for ring in rings {
        for &p in ring {
            if p.is_finite() {
                min_x = min_x.min(p.x);
                min_y = min_y.min(p.y);
                max_x = max_x.max(p.x);
                max_y = max_y.max(p.y);
            }
        }
    }
    if min_x.is_finite() {
        [min_x, min_y, max_x, max_y]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// Triangulate a single simple polygon ring with optional 1 px outer AA alpha-fade feather skirt.
pub fn tessellate_polygon_fill(ring: &[Vec2], config: &TessConfig) -> TessMesh {
    let min_dist_sq = config.min_segment_len * config.min_segment_len;
    let mut cleaned = clean_closed_ring(ring, min_dist_sq);
    if cleaned.len() < 3 {
        return TessMesh::new();
    }
    let area = signed_polygon_area(&cleaned);
    if area.abs() <= 1e-6 {
        return TessMesh::new();
    }
    if area < 0.0 {
        cleaned.reverse();
    }

    let bounds = compute_rings_bounds(std::slice::from_ref(&cleaned));
    let tris = if is_y_monotone(&cleaned) {
        triangulate_y_monotone_ring(&cleaned).unwrap_or_else(|| triangulate_ear_clipping(&cleaned))
    } else {
        triangulate_ear_clipping(&cleaned)
    };

    let n = cleaned.len();
    let feather = config.effective_feather();
    let extra_v = if feather > 0.0 { n } else { 0 };
    let extra_i = if feather > 0.0 { n * 6 } else { 0 };
    let mut mesh = TessMesh::with_capacity(n + extra_v, tris.len() * 3 + extra_i);

    let mut ring_v_indices = Vec::with_capacity(n);
    for &p in &cleaned {
        ring_v_indices.push(mesh.push_core_vertex(TessVertex::core(p, compute_uv(p, bounds))));
    }
    for [i0, i1, i2] in tris {
        mesh.push_core_triangle(
            ring_v_indices[i0 as usize],
            ring_v_indices[i1 as usize],
            ring_v_indices[i2 as usize],
        );
    }

    if feather > 0.0 {
        append_attached_aa_skirt(&mut mesh, &cleaned, &ring_v_indices, feather, bounds);
    }

    mesh
}

/// Tessellate a full [`VectorPath`] fill (supporting multiple contours, holes, `NonZero` and
/// `EvenOdd` fill rules, Y-monotone & ear-clipping triangulation, and 1 px outer AA feather skirts).
pub fn tessellate_path_fill(
    path: &VectorPath,
    fill_rule: FillRule,
    transform: &Transform2D,
    config: &TessConfig,
) -> TessMesh {
    let subpaths = flatten_vector_path(path, transform, config);
    if subpaths.is_empty() {
        return TessMesh::new();
    }

    let min_dist_sq = config.min_segment_len * config.min_segment_len;
    let mut raw_rings: Vec<(Vec<Vec2>, f64)> = Vec::new();
    for sp in subpaths {
        let cleaned = clean_closed_ring(&sp.points, min_dist_sq);
        if cleaned.len() >= 3 {
            let area = signed_polygon_area(&cleaned);
            if area.abs() > 1e-6 {
                raw_rings.push((cleaned, area));
            }
        }
    }

    if raw_rings.is_empty() {
        return TessMesh::new();
    }

    // Fast path for single-contour paths (most rectangles, ellipses, rounded rects, polygons).
    if raw_rings.len() == 1 {
        return tessellate_polygon_fill(&raw_rings[0].0, config);
    }

    let all_rings: Vec<Vec<Vec2>> = raw_rings.iter().map(|(r, _)| r.clone()).collect();
    let uv_bounds = compute_rings_bounds(&all_rings);

    // Sort contours largest absolute area first so outer rings precede their holes.
    let mut ordered: Vec<(Vec<Vec2>, f64)> = raw_rings;
    ordered.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));

    // Classify each contour as outer or hole by testing a sample vertex against all larger contours.
    struct ContourGroup {
        outer: Vec<Vec2>,
        holes: Vec<Vec<Vec2>>,
    }

    let mut groups: Vec<ContourGroup> = Vec::new();

    for (ring, area) in &ordered {
        let area = *area;
        let sample = ring[0];
        let mut depth = 0i32;
        let mut parent_group: Option<usize> = None;

        for (g_idx, group) in groups.iter().enumerate() {
            let inside = match fill_rule {
                FillRule::EvenOdd => point_in_ring_even_odd(sample, &group.outer),
                FillRule::NonZero => point_in_ring_winding(sample, &group.outer) != 0,
            };
            if inside {
                depth += 1;
                parent_group = Some(g_idx);
            }
        }

        let is_hole = match fill_rule {
            FillRule::EvenOdd => (depth & 1) == 1,
            FillRule::NonZero => {
                if let Some(pg) = parent_group {
                    // For NonZero, opposite winding to enclosing outer ring defines a cutout hole.
                    let parent_area = signed_polygon_area(&groups[pg].outer);
                    (area > 0.0) != (parent_area > 0.0) || (depth & 1) == 1
                } else {
                    false
                }
            }
        };

        if is_hole && let Some(pg) = parent_group {
            let mut hole = ring.clone();
            if signed_polygon_area(&hole) > 0.0 {
                hole.reverse();
            }
            groups[pg].holes.push(hole);
        } else {
            let mut outer = ring.clone();
            if signed_polygon_area(&outer) < 0.0 {
                outer.reverse();
            }
            groups.push(ContourGroup {
                outer,
                holes: Vec::new(),
            });
        }
    }

    let feather = config.effective_feather();
    let mut mesh = TessMesh::new();

    for mut group in groups {
        // Keep original unbridged contours for clean AA feather skirts.
        let original_outer = group.outer.clone();
        let original_holes = group.holes.clone();

        // Sort holes rightmost-x descending before bridging (Eberly's ordering invariant).
        group.holes.sort_by(|a, b| {
            let max_x_a = a.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
            let max_x_b = b.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
            max_x_b.total_cmp(&max_x_a)
        });

        let has_holes = !group.holes.is_empty();
        for hole in &group.holes {
            bridge_single_hole(&mut group.outer, hole);
        }

        let tris = if !has_holes && is_y_monotone(&group.outer) {
            triangulate_y_monotone_ring(&group.outer)
                .unwrap_or_else(|| triangulate_ear_clipping(&group.outer))
        } else {
            triangulate_ear_clipping(&group.outer)
        };

        let base_v = mesh.vertices.len() as u32;
        let mut ring_v_indices = Vec::with_capacity(group.outer.len());
        for &p in &group.outer {
            ring_v_indices
                .push(mesh.push_core_vertex(TessVertex::core(p, compute_uv(p, uv_bounds))));
        }
        for [i0, i1, i2] in tris {
            mesh.push_core_triangle(base_v + i0, base_v + i1, base_v + i2);
        }

        if feather > 0.0 {
            if !has_holes {
                append_attached_aa_skirt(
                    &mut mesh,
                    &original_outer,
                    &ring_v_indices,
                    feather,
                    uv_bounds,
                );
            } else {
                append_closed_contour_aa_skirt(&mut mesh, &original_outer, feather, uv_bounds);
                for hole in &original_holes {
                    append_closed_contour_aa_skirt(&mut mesh, hole, feather, uv_bounds);
                }
            }
        }
    }

    mesh
}

// ============================================================================
// Fast Rect Quad Tessellation (Axis-Aligned & Transformed)
// ============================================================================

/// Fast quad tessellator for rectangles with optional 1 px outer AA feather skirt.
///
/// When `emit_aa_skirt == false`, emits exactly **4 vertices and 6 indices** (2 triangles).
/// When `emit_aa_skirt == true`, emits **4 core vertices + 4 outer feather vertices** (8 vertices)
/// and **6 core indices + 24 feather indices** (30 indices, 10 triangles).
#[allow(clippy::too_many_arguments)]
pub fn tessellate_rect_quad(
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    uv_rect: [f32; 4],
    transform: &Transform2D,
    feather_px: f32,
    emit_aa_skirt: bool,
) -> TessMesh {
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0
    {
        return TessMesh::new();
    }

    let c0 = {
        let (tx, ty) = transform.transform_point(x, y);
        Vec2::from_f64(tx, ty)
    };
    let c1 = {
        let (tx, ty) = transform.transform_point(x + w, y);
        Vec2::from_f64(tx, ty)
    };
    let c2 = {
        let (tx, ty) = transform.transform_point(x + w, y + h);
        Vec2::from_f64(tx, ty)
    };
    let c3 = {
        let (tx, ty) = transform.transform_point(x, y + h);
        Vec2::from_f64(tx, ty)
    };

    let mut corners = [c0, c1, c2, c3];
    let mut uvs = [
        Vec2::new(uv_rect[0], uv_rect[1]),
        Vec2::new(uv_rect[2], uv_rect[1]),
        Vec2::new(uv_rect[2], uv_rect[3]),
        Vec2::new(uv_rect[0], uv_rect[3]),
    ];

    // Ensure positive winding when transform includes reflection (det < 0).
    if signed_polygon_area(&corners) < 0.0 {
        corners.swap(1, 3);
        uvs.swap(1, 3);
    }

    let mut mesh = if emit_aa_skirt && feather_px > 0.0 {
        TessMesh::with_capacity(8, 30)
    } else {
        TessMesh::with_capacity(4, 6)
    };

    let v0 = mesh.push_core_vertex(TessVertex::core(corners[0], uvs[0]));
    let v1 = mesh.push_core_vertex(TessVertex::core(corners[1], uvs[1]));
    let v2 = mesh.push_core_vertex(TessVertex::core(corners[2], uvs[2]));
    let v3 = mesh.push_core_vertex(TessVertex::core(corners[3], uvs[3]));
    mesh.push_core_triangle(v0, v1, v2);
    mesh.push_core_triangle(v0, v2, v3);

    if emit_aa_skirt && feather_px > 0.0 {
        let ring = [corners[0], corners[1], corners[2], corners[3]];
        let bounds = compute_rings_bounds(&[ring.to_vec()]);
        append_attached_aa_skirt(&mut mesh, &ring, &[v0, v1, v2, v3], feather_px, bounds);
    }

    mesh
}

// ============================================================================
// Stroke Expansion: Dash Subdivision, Miter/Bevel/Round Joins, Caps, AA Skirt
// ============================================================================

/// Subdivide a polyline according to `dash_array` and `dash_offset` per SVG / Canvas2D rules.
fn apply_dash_pattern(
    subpath: &FlattenedSubpath,
    dash_array: &[f32],
    dash_offset: f32,
) -> Vec<FlattenedSubpath> {
    if dash_array.is_empty() || subpath.points.len() < 2 {
        return vec![subpath.clone()];
    }

    // Double odd-length dash arrays per SVG/Canvas2D specification.
    let mut pattern: Vec<f32> = Vec::with_capacity(dash_array.len() * 2);
    for &d in dash_array {
        if d.is_finite() && d >= 0.0 {
            pattern.push(d);
        }
    }
    if (pattern.len() & 1) == 1 {
        let copy = pattern.clone();
        pattern.extend_from_slice(&copy);
    }
    let period: f32 = pattern.iter().copied().sum();
    if pattern.is_empty() || period <= 1e-6 {
        return vec![subpath.clone()];
    }

    // Build explicit vertex sequence (closing the loop if `closed == true`).
    let mut poly = subpath.points.clone();
    if subpath.closed && poly.len() >= 2 {
        poly.push(poly[0]);
    }

    // Normalize dash_offset into `[0, period)`.
    let mut offset = dash_offset % period;
    if offset < 0.0 {
        offset += period;
    }

    let mut pat_idx = 0usize;
    let mut drawing = true;
    let mut rem_in_phase = pattern[0];
    while offset > 0.0 {
        if offset < rem_in_phase {
            rem_in_phase -= offset;
            offset = 0.0;
        } else {
            offset -= rem_in_phase;
            pat_idx = (pat_idx + 1) % pattern.len();
            drawing = !drawing;
            rem_in_phase = pattern[pat_idx];
        }
    }

    let mut result: Vec<FlattenedSubpath> = Vec::new();
    let mut cur_dash: Vec<Vec2> = Vec::new();

    for seg in poly.windows(2) {
        let a = seg[0];
        let b = seg[1];
        let mut seg_len = a.dist(b);
        if seg_len <= 1e-6 {
            continue;
        }
        let mut cursor_pos = a;
        let dir = b.sub(a).scale(1.0 / seg_len);

        while seg_len > 1e-6 {
            if drawing && cur_dash.is_empty() {
                cur_dash.push(cursor_pos);
            }
            let step = seg_len.min(rem_in_phase);
            let next_pos = if step >= seg_len - 1e-6 {
                b
            } else {
                cursor_pos.add(dir.scale(step))
            };
            if drawing {
                cur_dash.push(next_pos);
            }
            cursor_pos = next_pos;
            seg_len -= step;
            rem_in_phase -= step;

            if rem_in_phase <= 1e-6 {
                if drawing && cur_dash.len() >= 2 {
                    result.push(FlattenedSubpath {
                        points: std::mem::take(&mut cur_dash),
                        closed: false,
                    });
                } else {
                    cur_dash.clear();
                }
                pat_idx = (pat_idx + 1) % pattern.len();
                drawing = !drawing;
                rem_in_phase = pattern[pat_idx];
            }
        }
    }

    if drawing && cur_dash.len() >= 2 {
        result.push(FlattenedSubpath {
            points: cur_dash,
            closed: false,
        });
    }

    result
}

/// Compute average uniform linear scale factor of a `Transform2D` for scaling stroke width.
#[inline]
pub fn transform_average_scale(m: &Transform2D) -> f32 {
    let sx = m.a.hypot(m.b);
    let sy = m.c.hypot(m.d);
    let avg = 0.5 * (sx + sy);
    if avg.is_finite() && avg > 1e-6 {
        avg as f32
    } else {
        1.0
    }
}

/// Tessellate a stroked [`VectorPath`] with miter/bevel/round joins, butt/square/round caps,
/// optional dash pattern, hairline coverage preservation, and 1 px outer AA alpha-fade feather skirt.
pub fn tessellate_path_stroke(
    path: &VectorPath,
    stroke: &StrokeStyle,
    transform: &Transform2D,
    config: &TessConfig,
) -> TessMesh {
    if !stroke.width.is_finite() || stroke.width <= 0.0 {
        return TessMesh::new();
    }

    let scale = transform_average_scale(transform);
    let device_width = (stroke.width as f32) * scale;
    if !device_width.is_finite() || device_width <= 1e-5 {
        return TessMesh::new();
    }

    // Hairline preservation: clamp geometric width to 1.0 device px and attenuate alpha coverage.
    let (effective_width, hairline_alpha) = if device_width < 1.0 {
        (1.0f32, device_width.clamp(0.05, 1.0))
    } else {
        (device_width, 1.0f32)
    };
    let half_w = effective_width * 0.5;
    let miter_limit = if stroke.miter_limit.is_finite() && stroke.miter_limit >= 1.0 {
        stroke.miter_limit as f32
    } else {
        4.0
    };

    let subpaths = flatten_vector_path(path, transform, config);
    if subpaths.is_empty() {
        return TessMesh::new();
    }

    let scaled_dashes: Vec<f32> = stroke
        .dash_array
        .iter()
        .map(|&d| (d as f32) * scale)
        .collect();
    let scaled_offset = (stroke.dash_offset as f32) * scale;

    let mut mesh = TessMesh::new();

    for sp in &subpaths {
        let dashed_parts = if scaled_dashes.is_empty() {
            vec![sp.clone()]
        } else {
            apply_dash_pattern(sp, &scaled_dashes, scaled_offset)
        };
        for part in dashed_parts {
            let part_mesh = expand_stroke_subpath(
                &part,
                half_w,
                hairline_alpha,
                stroke.cap,
                stroke.join,
                miter_limit,
                config,
            );
            mesh.append(&part_mesh);
        }
    }

    mesh
}

/// Expand a single open or closed flattened polyline into a stroked triangle mesh with
/// exact joins, caps, and optional 1 px outer AA alpha-fade feather skirt.
fn expand_stroke_subpath(
    subpath: &FlattenedSubpath,
    half_w: f32,
    hairline_alpha: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    config: &TessConfig,
) -> TessMesh {
    let pts = &subpath.points;
    if pts.is_empty() {
        return TessMesh::new();
    }

    // Single-point degenerate stroke (e.g., CircleDot zero-length dash with Round/Square cap).
    if pts.len() == 1 {
        return match cap {
            LineCap::Butt => TessMesh::new(),
            LineCap::Square => {
                let p = pts[0];
                let ring = vec![
                    Vec2::new(p.x - half_w, p.y - half_w),
                    Vec2::new(p.x + half_w, p.y - half_w),
                    Vec2::new(p.x + half_w, p.y + half_w),
                    Vec2::new(p.x - half_w, p.y + half_w),
                ];
                let mut m = tessellate_polygon_fill(&ring, config);
                apply_hairline_alpha(&mut m, hairline_alpha);
                m
            }
            LineCap::Round => {
                let p = pts[0];
                let segs = ((half_w * 0.5).sqrt().ceil() as usize * 8).clamp(8, 32);
                let mut ring = Vec::with_capacity(segs);
                for i in 0..segs {
                    let ang = (i as f32) * (2.0 * PI / segs as f32);
                    ring.push(Vec2::new(
                        p.x + half_w * ang.cos(),
                        p.y + half_w * ang.sin(),
                    ));
                }
                let mut m = tessellate_polygon_fill(&ring, config);
                apply_hairline_alpha(&mut m, hairline_alpha);
                m
            }
        };
    }

    let feather = config.effective_feather();

    // Fast path for a single straight open segment with Butt or Square cap.
    if !subpath.closed && pts.len() == 2 && matches!(cap, LineCap::Butt | LineCap::Square) {
        let p0 = pts[0];
        let p1 = pts[1];
        let dir = p1.sub(p0).normalize_or_zero();
        if dir.len_sq() <= 1e-6 {
            return TessMesh::new();
        }
        let n = dir.outward_normal().scale(half_w);
        let ext = if cap == LineCap::Square {
            dir.scale(half_w)
        } else {
            Vec2::ZERO
        };
        let a = p0.sub(ext);
        let b = p1.add(ext);
        // Positive-area clockwise ring in screen Y-down coords.
        let ring = [a.add(n), b.add(n), b.sub(n), a.sub(n)];
        let mut m = tessellate_polygon_fill(&ring, config);
        apply_hairline_alpha(&mut m, hairline_alpha);
        return m;
    }

    // Build explicit left and right stroke boundary rails with miter/bevel/round joins.
    let seg_count = if subpath.closed {
        pts.len()
    } else {
        pts.len() - 1
    };

    let mut seg_dirs: Vec<Vec2> = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        seg_dirs.push(b.sub(a).normalize_or_zero());
    }

    // Positive-side rail (`+outward_normal`) and negative-side rail (`-outward_normal`).
    let mut rail_pos: Vec<Vec2> = Vec::with_capacity(pts.len() * 2);
    let mut rail_neg: Vec<Vec2> = Vec::with_capacity(pts.len() * 2);

    let emit_join = |center: Vec2,
                     d_prev: Vec2,
                     d_next: Vec2,
                     rail_pos: &mut Vec<Vec2>,
                     rail_neg: &mut Vec<Vec2>| {
        let n_prev = d_prev.outward_normal();
        let n_next = d_next.outward_normal();
        let p_prev = center.add(n_prev.scale(half_w));
        let p_next = center.add(n_next.scale(half_w));
        let q_prev = center.sub(n_prev.scale(half_w));
        let q_next = center.sub(n_next.scale(half_w));

        let turn = d_prev.cross(d_next);
        if turn.abs() <= 1e-4 {
            // Nearly collinear or 180-degree reversal.
            rail_pos.push(p_next);
            rail_neg.push(q_next);
            return;
        }

        // Compute miter vector along angle bisector.
        let bisect = n_prev.add(n_next);
        let bisect_len = bisect.len();
        let can_miter = bisect_len > 1e-5 && {
            let cos_half = bisect.scale(1.0 / bisect_len).dot(n_prev);
            cos_half > 1e-5 && (1.0 / cos_half) <= miter_limit
        };

        if turn > 0.0 {
            // Turning clockwise in Y-down: positive rail is the OUTER corner, negative rail is INNER.
            emit_outer_join_points(
                center,
                n_prev,
                n_next,
                p_prev,
                p_next,
                half_w,
                join,
                can_miter,
                config.round_join_segments_per_rad,
                rail_pos,
            );
            // Inner corner uses clipped intersection (clamped to avoid self-overlap spikes).
            if bisect_len > 1e-4 {
                let dir = bisect.scale(1.0 / bisect_len);
                let denom = dir.dot(n_prev).max(0.5);
                rail_neg.push(center.sub(dir.scale((half_w / denom).min(half_w * 2.0))));
            } else {
                rail_neg.push(q_next);
            }
        } else {
            // Turning counter-clockwise in Y-down: negative rail is OUTER, positive rail is INNER.
            if bisect_len > 1e-4 {
                let dir = bisect.scale(1.0 / bisect_len);
                let denom = dir.dot(n_prev).max(0.5);
                rail_pos.push(center.add(dir.scale((half_w / denom).min(half_w * 2.0))));
            } else {
                rail_pos.push(p_next);
            }
            emit_outer_join_points(
                center,
                n_prev.neg(),
                n_next.neg(),
                q_prev,
                q_next,
                half_w,
                join,
                can_miter,
                config.round_join_segments_per_rad,
                rail_neg,
            );
        }
    };

    if subpath.closed {
        for i in 0..pts.len() {
            let d_prev = seg_dirs[(i + seg_count - 1) % seg_count];
            let d_next = seg_dirs[i];
            if d_prev.len_sq() > 1e-6 && d_next.len_sq() > 1e-6 {
                emit_join(pts[i], d_prev, d_next, &mut rail_pos, &mut rail_neg);
            }
        }
        build_closed_stroke_mesh(&rail_pos, &rail_neg, feather, hairline_alpha, config)
    } else {
        // Start endpoint cap.
        let d0 = seg_dirs[0];
        let n0 = d0.outward_normal();
        let p0_start = pts[0];
        let mut start_cap_pts: Vec<Vec2> = Vec::new();
        match cap {
            LineCap::Butt => {
                rail_pos.push(p0_start.add(n0.scale(half_w)));
                rail_neg.push(p0_start.sub(n0.scale(half_w)));
            }
            LineCap::Square => {
                let ext = p0_start.sub(d0.scale(half_w));
                rail_pos.push(ext.add(n0.scale(half_w)));
                rail_neg.push(ext.sub(n0.scale(half_w)));
            }
            LineCap::Round => {
                rail_pos.push(p0_start.add(n0.scale(half_w)));
                rail_neg.push(p0_start.sub(n0.scale(half_w)));
                // Semicircle from `-n0` through `-d0` to `+n0`.
                let steps =
                    ((PI * config.round_join_segments_per_rad * 0.5).ceil() as usize).clamp(4, 24);
                for s in 1..steps {
                    let frac = (s as f32) / (steps as f32);
                    let ang = frac * PI;
                    // Interpolate: -n0 * cos(ang) - d0 * sin(ang)
                    let dir = n0.scale(-ang.cos()).add(d0.scale(-ang.sin())).scale(half_w);
                    start_cap_pts.push(p0_start.add(dir));
                }
            }
        }

        // Interior joins.
        for i in 1..(pts.len() - 1) {
            let d_prev = seg_dirs[i - 1];
            let d_next = seg_dirs[i];
            if d_prev.len_sq() > 1e-6 && d_next.len_sq() > 1e-6 {
                emit_join(pts[i], d_prev, d_next, &mut rail_pos, &mut rail_neg);
            }
        }

        // End endpoint cap.
        let dn = *seg_dirs.last().unwrap_or(&Vec2::new(1.0, 0.0));
        let nn = dn.outward_normal();
        let pn_end = pts.last().copied().unwrap_or(p0_start);
        let mut end_cap_pts: Vec<Vec2> = Vec::new();
        match cap {
            LineCap::Butt => {
                rail_pos.push(pn_end.add(nn.scale(half_w)));
                rail_neg.push(pn_end.sub(nn.scale(half_w)));
            }
            LineCap::Square => {
                let ext = pn_end.add(dn.scale(half_w));
                rail_pos.push(ext.add(nn.scale(half_w)));
                rail_neg.push(ext.sub(nn.scale(half_w)));
            }
            LineCap::Round => {
                rail_pos.push(pn_end.add(nn.scale(half_w)));
                rail_neg.push(pn_end.sub(nn.scale(half_w)));
                let steps =
                    ((PI * config.round_join_segments_per_rad * 0.5).ceil() as usize).clamp(4, 24);
                for s in 1..steps {
                    let frac = (s as f32) / (steps as f32);
                    let ang = frac * PI;
                    // Interpolate: +nn * cos(ang) + dn * sin(ang)
                    let dir = nn.scale(ang.cos()).add(dn.scale(ang.sin())).scale(half_w);
                    end_cap_pts.push(pn_end.add(dir));
                }
            }
        }

        // Assemble one closed perimeter polygon: rail_pos -> end_cap -> rail_neg.rev() -> start_cap.
        let mut perimeter = Vec::with_capacity(
            rail_pos.len() + end_cap_pts.len() + rail_neg.len() + start_cap_pts.len(),
        );
        perimeter.extend_from_slice(&rail_pos);
        perimeter.extend_from_slice(&end_cap_pts);
        for &p in rail_neg.iter().rev() {
            perimeter.push(p);
        }
        perimeter.extend_from_slice(&start_cap_pts);

        let mut m = tessellate_polygon_fill(&perimeter, config);
        apply_hairline_alpha(&mut m, hairline_alpha);
        m
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_outer_join_points(
    center: Vec2,
    n_prev: Vec2,
    n_next: Vec2,
    p_prev: Vec2,
    p_next: Vec2,
    half_w: f32,
    join: LineJoin,
    can_miter: bool,
    segs_per_rad: f32,
    rail: &mut Vec<Vec2>,
) {
    match join {
        LineJoin::Miter if can_miter => {
            let bisect = n_prev.add(n_next).normalize_or_zero();
            let denom = bisect.dot(n_prev).max(1e-4);
            rail.push(center.add(bisect.scale(half_w / denom)));
        }
        LineJoin::Bevel | LineJoin::Miter => {
            // Miter exceeding miter_limit automatically falls back to Bevel per SVG/Canvas2D spec.
            rail.push(p_prev);
            rail.push(p_next);
        }
        LineJoin::Round => {
            rail.push(p_prev);
            let dot = n_prev.dot(n_next).clamp(-1.0, 1.0);
            let angle = dot.acos();
            let steps = ((angle * segs_per_rad).ceil() as usize).clamp(2, 16);
            let start_ang = n_prev.y.atan2(n_prev.x);
            let cross = n_prev.cross(n_next);
            let signed_angle = if cross >= 0.0 { angle } else { -angle };
            for s in 1..steps {
                let a = start_ang + signed_angle * ((s as f32) / (steps as f32));
                rail.push(Vec2::new(
                    center.x + half_w * a.cos(),
                    center.y + half_w * a.sin(),
                ));
            }
            rail.push(p_next);
        }
    }
}

/// Build the triangulated ring mesh for a closed stroked loop (outer rail + inner rail)
/// plus 1 px outer AA alpha-fade feather skirts on BOTH the outer and inner stroke edges.
fn build_closed_stroke_mesh(
    rail_pos: &[Vec2],
    rail_neg: &[Vec2],
    feather_px: f32,
    hairline_alpha: f32,
    config: &TessConfig,
) -> TessMesh {
    let min_dist_sq = config.min_segment_len * config.min_segment_len;
    let ring_a = clean_closed_ring(rail_pos, min_dist_sq);
    let ring_b = clean_closed_ring(rail_neg, min_dist_sq);
    if ring_a.len() < 3 || ring_b.len() < 3 {
        return TessMesh::new();
    }

    let area_a = signed_polygon_area(&ring_a);
    let area_b = signed_polygon_area(&ring_b);

    // The larger-area ring is the outer boundary; the smaller-area ring is the inner cutout hole.
    let (mut outer, mut inner) = if area_a.abs() >= area_b.abs() {
        (ring_a, ring_b)
    } else {
        (ring_b, ring_a)
    };
    if signed_polygon_area(&outer) < 0.0 {
        outer.reverse();
    }
    if signed_polygon_area(&inner) > 0.0 {
        inner.reverse();
    }

    let uv_bounds = compute_rings_bounds(&[outer.clone(), inner.clone()]);
    let orig_outer = outer.clone();
    let orig_inner = inner.clone();

    // Bridge inner hole into outer ring and ear-clip the closed ribbon cleanly.
    bridge_single_hole(&mut outer, &inner);
    let tris = triangulate_ear_clipping(&outer);

    let mut mesh = TessMesh::with_capacity(
        outer.len() + orig_outer.len() * 2 + orig_inner.len() * 2,
        tris.len() * 3 + (orig_outer.len() + orig_inner.len()) * 6,
    );
    let base_v = mesh.vertices.len() as u32;
    for &p in &outer {
        mesh.push_core_vertex(TessVertex::core(p, compute_uv(p, uv_bounds)));
    }
    for [i0, i1, i2] in tris {
        mesh.push_core_triangle(base_v + i0, base_v + i1, base_v + i2);
    }

    if feather_px > 0.0 {
        append_closed_contour_aa_skirt(&mut mesh, &orig_outer, feather_px, uv_bounds);
        append_closed_contour_aa_skirt(&mut mesh, &orig_inner, feather_px, uv_bounds);
    }

    apply_hairline_alpha(&mut mesh, hairline_alpha);
    mesh
}

#[inline]
fn apply_hairline_alpha(mesh: &mut TessMesh, hairline_alpha: f32) {
    if (hairline_alpha - 1.0).abs() > 1e-6 {
        for v in &mut mesh.vertices {
            v.alpha_scale *= hairline_alpha;
        }
    }
}

/// Helper for building a quick rounded rectangle polygon ring without intermediate `VectorPath`
/// allocations when used for fast clip/fill operations.
pub fn rounded_rect_ring(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    rx: f32,
    ry: f32,
    corner_segs: u32,
) -> Vec<Vec2> {
    if w <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let rx = rx.max(0.0).min(w * 0.5);
    let ry = ry.max(0.0).min(h * 0.5);
    if rx <= 1e-4 || ry <= 1e-4 {
        return vec![
            Vec2::new(x, y),
            Vec2::new(x + w, y),
            Vec2::new(x + w, y + h),
            Vec2::new(x, y + h),
        ];
    }
    let segs = corner_segs.clamp(2, 32);
    let mut ring = Vec::with_capacity((segs as usize + 1) * 4);
    let corners = [
        (x + w - rx, y + ry, -FRAC_PI_2, 0.0f32),
        (x + w - rx, y + h - ry, 0.0f32, FRAC_PI_2),
        (x + rx, y + h - ry, FRAC_PI_2, PI),
        (x + rx, y + ry, PI, PI + FRAC_PI_2),
    ];
    for (cx, cy, a0, a1) in corners {
        for s in 0..=segs {
            let t = (s as f32) / (segs as f32);
            let ang = a0 + (a1 - a0) * t;
            ring.push(Vec2::new(cx + rx * ang.cos(), cy + ry * ang.sin()));
        }
    }
    ring
}

//! Pure-Rust 2D polygon & hole tessellator.
//!
//! Provides:
//! - [`TriangleMesh`]: indexed 2D triangle mesh (`Vec<[f32; 2]>`, `Vec<[u32; 3]>`)
//! - [`tessellate_polygon_ear_clip`]: Eberly hole-bridging + ear-clipping triangulation
//! - [`triangulate_y_monotone`]: $O(n)$ stack-based y-monotone polygon triangulation
//! - [`tessellate_contours_sweep`] & [`tessellate_path`]: exact sweep-line scanline trapezoidation
//!   supporting arbitrary concave, holed, and self-intersecting contours under both
//!   [`FillRule::NonZero`] and [`FillRule::EvenOdd`]

use crate::paint::{FillRule, PathVerb, VectorPath};
use crate::renderer::vector_engine::curves::{CubicBezier, Point2, QuadBezier};
use std::collections::HashMap;

/// Indexed 2D triangle mesh with `f32` vertex coordinates and `u32` CCW triangle indices.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TriangleMesh {
    pub vertices: Vec<[f32; 2]>,
    pub indices: Vec<[u32; 3]>,
}

impl TriangleMesh {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    #[inline]
    pub fn triangle_count(&self) -> usize {
        self.indices.len()
    }

    /// Sum of absolute areas of all triangles in the mesh.
    pub fn total_area(&self) -> f64 {
        let mut sum = 0.0;
        for &[i0, i1, i2] in &self.indices {
            let a = self.vertices[i0 as usize];
            let b = self.vertices[i1 as usize];
            let c = self.vertices[i2 as usize];
            let area2 = (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
                - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]));
            sum += 0.5 * area2.abs();
        }
        sum
    }

    /// Sum of signed CCW areas of all triangles in the mesh.
    pub fn signed_area(&self) -> f64 {
        let mut sum = 0.0;
        for &[i0, i1, i2] in &self.indices {
            let a = self.vertices[i0 as usize];
            let b = self.vertices[i1 as usize];
            let c = self.vertices[i2 as usize];
            let area2 = (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
                - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]));
            sum += 0.5 * area2;
        }
        sum
    }

    /// Structural validity check: all vertex coords finite, all indices in bounds and distinct.
    pub fn validate(&self) -> bool {
        let n = self.vertices.len() as u32;
        if !self
            .vertices
            .iter()
            .all(|v| v[0].is_finite() && v[1].is_finite())
        {
            return false;
        }
        self.indices
            .iter()
            .all(|&[a, b, c]| a < n && b < n && c < n && a != b && b != c && a != c)
    }
}

/// Vertex-welding mesh builder mapping quantized `f64` coordinates to deduplicated `u32` indices.
struct MeshBuilder {
    vertices: Vec<[f32; 2]>,
    indices: Vec<[u32; 3]>,
    lookup: HashMap<(i64, i64), u32>,
}

impl MeshBuilder {
    fn new() -> Self {
        Self {
            vertices: Vec::new(),
            indices: Vec::new(),
            lookup: HashMap::new(),
        }
    }

    fn add_vertex(&mut self, p: Point2) -> u32 {
        // Quantize to 1e-5 for stable vertex welding across adjacent slabs/triangles.
        let key = ((p.x * 1e5).round() as i64, (p.y * 1e5).round() as i64);
        if let Some(&idx) = self.lookup.get(&key) {
            return idx;
        }
        let idx = self.vertices.len() as u32;
        self.vertices.push(p.to_f32_array());
        self.lookup.insert(key, idx);
        idx
    }

    fn push_triangle(&mut self, a: Point2, b: Point2, c: Point2) {
        let area2 = (b - a).cross(c - a);
        if area2.abs() <= 1e-11 {
            return;
        }
        let (ia, ib, ic) = if area2 > 0.0 {
            (self.add_vertex(a), self.add_vertex(b), self.add_vertex(c))
        } else {
            (self.add_vertex(a), self.add_vertex(c), self.add_vertex(b))
        };
        if ia != ib && ib != ic && ia != ic {
            self.indices.push([ia, ib, ic]);
        }
    }

    fn finish(self) -> TriangleMesh {
        TriangleMesh {
            vertices: self.vertices,
            indices: self.indices,
        }
    }
}

/// Bridge all `holes` into `outer` using Eberly's mutually-visible bridge-vertex algorithm,
/// returning a single CCW simple polygon ring ready for ear-clipping.
pub fn bridge_holes(outer: &[Point2], holes: &[Vec<Point2>]) -> Vec<Point2> {
    let mut merged = clean_ring(outer);
    if merged.len() < 3 {
        return Vec::new();
    }
    if signed_area_pts(&merged) < 0.0 {
        merged.reverse();
    }

    let mut clean_holes: Vec<(f64, f64, usize, Vec<Point2>)> = Vec::with_capacity(holes.len());
    for h in holes {
        let mut ring = clean_ring(h);
        if ring.len() < 3 {
            continue;
        }
        // Holes must be CW (negative signed area) relative to CCW outer boundary.
        if signed_area_pts(&ring) > 0.0 {
            ring.reverse();
        }
        let (m_idx, m_pt) = rightmost_vertex(&ring);
        clean_holes.push((m_pt.x, m_pt.y, m_idx, ring));
    }

    // Process holes from rightmost to leftmost so bridge segments never cross unmerged holes.
    clean_holes.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)));

    for (_, _, m_idx, hole) in clean_holes {
        let m = hole[m_idx];
        if let Some(bridge_idx) = find_visible_bridge_vertex(&merged, m) {
            let mut spliced = Vec::with_capacity(merged.len() + hole.len() + 2);
            spliced.extend_from_slice(&merged[..=bridge_idx]);
            for k in 0..hole.len() {
                spliced.push(hole[(m_idx + k) % hole.len()]);
            }
            spliced.push(hole[m_idx]);
            spliced.push(merged[bridge_idx]);
            spliced.extend_from_slice(&merged[bridge_idx + 1..]);
            merged = spliced;
        }
    }

    merged
}

/// Triangulate a simple polygon with optional interior `holes` using Eberly hole-bridging
/// followed by ear-clipping.
pub fn tessellate_polygon_ear_clip(outer: &[Point2], holes: &[Vec<Point2>]) -> TriangleMesh {
    let ring = bridge_holes(outer, holes);
    let n = ring.len();
    if n < 3 {
        return TriangleMesh::new();
    }

    let mut prev: Vec<usize> = (0..n).map(|i| (i + n - 1) % n).collect();
    let mut next: Vec<usize> = (0..n).map(|i| (i + 1) % n).collect();
    let mut alive = vec![true; n];
    let mut remaining = n;

    let mut builder = MeshBuilder::new();
    let mut curr = 0usize;
    let mut guard = 0usize;
    let max_iters = n * n + 64;

    while remaining > 3 && guard < max_iters {
        guard += 1;
        if !alive[curr] {
            curr = next[curr];
            continue;
        }

        let p_idx = prev[curr];
        let n_idx = next[curr];

        if is_ear(&ring, p_idx, curr, n_idx, &prev, &next, &alive) {
            builder.push_triangle(ring[p_idx], ring[curr], ring[n_idx]);
            alive[curr] = false;
            next[p_idx] = n_idx;
            prev[n_idx] = p_idx;
            remaining -= 1;
            curr = n_idx;
            guard = 0;
        } else {
            curr = n_idx;
            if guard > remaining * 2 {
                // Relaxed fallback: remove a zero-area / collinear ear or best convex vertex
                // to guarantee termination on near-degenerate bridge geometry.
                if let Some(best) = find_fallback_ear(&ring, &prev, &next, &alive, curr, remaining)
                {
                    let bp = prev[best];
                    let bn = next[best];
                    builder.push_triangle(ring[bp], ring[best], ring[bn]);
                    alive[best] = false;
                    next[bp] = bn;
                    prev[bn] = bp;
                    remaining -= 1;
                    curr = bn;
                    guard = 0;
                } else {
                    break;
                }
            }
        }
    }

    if remaining == 3 {
        while !alive[curr] {
            curr = next[curr];
        }
        let p_idx = prev[curr];
        let n_idx = next[curr];
        builder.push_triangle(ring[p_idx], ring[curr], ring[n_idx]);
    }

    builder.finish()
}

/// Triangulate a single y-monotone polygon in $O(n)$ time using the classic reflex-chain stack
/// algorithm (de Berg et al., *Computational Geometry*, Ch. 3).
pub fn triangulate_y_monotone(ring: &[Point2]) -> TriangleMesh {
    let mut pts = clean_ring(ring);
    let n = pts.len();
    if n < 3 {
        return TriangleMesh::new();
    }
    if signed_area_pts(&pts) < 0.0 {
        pts.reverse();
    }
    if n == 3 {
        let mut b = MeshBuilder::new();
        b.push_triangle(pts[0], pts[1], pts[2]);
        return b.finish();
    }

    // Find topmost (max y, tie-break min x) and bottommost (min y, tie-break max x) vertices.
    let mut top_idx = 0usize;
    let mut bot_idx = 0usize;
    for i in 1..n {
        if is_higher(pts[i], pts[top_idx]) {
            top_idx = i;
        }
        if is_higher(pts[bot_idx], pts[i]) {
            bot_idx = i;
        }
    }

    // Classify vertices into Left chain (walking CCW from top -> bot) and Right chain (bot -> top).
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Chain {
        Left,
        Right,
    }

    let mut left_chain = Vec::new();
    let mut idx = top_idx;
    while idx != bot_idx {
        left_chain.push((idx, Chain::Left));
        idx = (idx + 1) % n;
    }

    let mut right_chain = Vec::new();
    idx = top_idx;
    while idx != bot_idx {
        idx = (idx + n - 1) % n;
        if idx != bot_idx {
            right_chain.push((idx, Chain::Right));
        }
    }

    // Merge the two descending chains in O(n) time.
    let mut sorted = Vec::with_capacity(n);
    let (mut li, mut ri) = (0usize, 0usize);
    while li < left_chain.len() && ri < right_chain.len() {
        if is_higher(pts[left_chain[li].0], pts[right_chain[ri].0]) {
            sorted.push(left_chain[li]);
            li += 1;
        } else {
            sorted.push(right_chain[ri]);
            ri += 1;
        }
    }
    sorted.extend_from_slice(&left_chain[li..]);
    sorted.extend_from_slice(&right_chain[ri..]);
    sorted.push((bot_idx, Chain::Left));

    let mut builder = MeshBuilder::new();
    let mut stack: Vec<(usize, Chain)> = Vec::with_capacity(n);
    stack.push(sorted[0]);
    stack.push(sorted[1]);

    for &(u_idx, u_chain) in &sorted[2..sorted.len() - 1] {
        let Some(&last_pushed) = stack.last() else {
            break;
        };
        let top_chain = last_pushed.1;
        if u_chain != top_chain {
            while stack.len() > 1 {
                let Some((v1, _)) = stack.pop() else {
                    break;
                };
                let Some(&(v2, _)) = stack.last() else {
                    break;
                };
                builder.push_triangle(pts[u_idx], pts[v1], pts[v2]);
            }
            stack.clear();
            stack.push(last_pushed);
            stack.push((u_idx, u_chain));
        } else {
            let Some(mut last_popped) = stack.pop() else {
                break;
            };
            while let Some(&prev_v) = stack.last() {
                let a = pts[prev_v.0];
                let b = pts[last_popped.0];
                let c = pts[u_idx];
                // Interior diagonal check depends on which chain we are walking down.
                let valid = match u_chain {
                    Chain::Left => orient2d(a, b, c) > 1e-11,
                    Chain::Right => orient2d(a, b, c) < -1e-11,
                };
                if !valid {
                    break;
                }
                builder.push_triangle(a, b, c);
                let Some(popped) = stack.pop() else {
                    break;
                };
                last_popped = popped;
            }
            stack.push(last_popped);
            stack.push((u_idx, u_chain));
        }
    }

    // Connect bottom vertex to all remaining stack vertices.
    let last_idx = sorted[sorted.len() - 1].0;
    while stack.len() > 1 {
        let Some((v1, _)) = stack.pop() else {
            break;
        };
        let Some(&(v2, _)) = stack.last() else {
            break;
        };
        builder.push_triangle(pts[last_idx], pts[v1], pts[v2]);
    }

    builder.finish()
}

/// Sweep-line scanline tessellator supporting arbitrary multi-contour, holed, overlapping,
/// and self-intersecting polygons under [`FillRule::NonZero`] or [`FillRule::EvenOdd`].
///
/// Decomposes the arrangement along all critical vertex and edge-intersection y-coordinates
/// into non-crossing horizontal slabs, applies exact winding-rule classification per slab,
/// merges adjacent filled spans, and emits a vertex-welded CCW [`TriangleMesh`].
pub fn tessellate_contours_sweep(contours: &[Vec<Point2>], fill_rule: FillRule) -> TriangleMesh {
    #[derive(Clone, Copy)]
    struct SweepEdge {
        y_min: f64,
        y_max: f64,
        x_at_min: f64,
        inv_slope: f64, // dx / dy
        x_min: f64,
        x_max: f64,
        dir: i32, // +1 if original a.y < b.y, -1 if original a.y > b.y
        a: Point2,
        b: Point2,
    }

    impl SweepEdge {
        fn x_at(&self, y: f64) -> f64 {
            self.x_at_min + (y - self.y_min) * self.inv_slope
        }
    }

    let mut edges: Vec<SweepEdge> = Vec::new();
    let mut y_events: Vec<f64> = Vec::new();

    for contour in contours {
        let cleaned = clean_ring_keep_collinear(contour);
        let n = cleaned.len();
        if n < 3 {
            continue;
        }
        for i in 0..n {
            let a = cleaned[i];
            let b = cleaned[(i + 1) % n];
            y_events.push(a.y);
            let dy = b.y - a.y;
            if dy.abs() <= 1e-11 {
                continue;
            }
            let (y_min, y_max, x_at_min, x_at_max, dir) = if a.y < b.y {
                (a.y, b.y, a.x, b.x, 1)
            } else {
                (b.y, a.y, b.x, a.x, -1)
            };
            let inv_slope = (x_at_max - x_at_min) / (y_max - y_min);
            edges.push(SweepEdge {
                y_min,
                y_max,
                x_at_min,
                inv_slope,
                x_min: x_at_min.min(x_at_max),
                x_max: x_at_min.max(x_at_max),
                dir,
                a,
                b,
            });
        }
    }

    if edges.is_empty() {
        return TriangleMesh::new();
    }

    // Collect all proper edge-edge intersection y-coordinates using AABB rejection.
    for i in 0..edges.len() {
        let ei = edges[i];
        for ej in &edges[i + 1..] {
            if ei.y_max <= ej.y_min + 1e-11
                || ej.y_max <= ei.y_min + 1e-11
                || ei.x_max < ej.x_min - 1e-9
                || ej.x_max < ei.x_min - 1e-9
            {
                continue;
            }
            if let Some(hit) = proper_segment_intersection(ei.a, ei.b, ej.a, ej.b) {
                y_events.push(hit.y);
            }
        }
    }

    y_events.sort_by(f64::total_cmp);
    y_events.dedup_by(|a, b| (*a - *b).abs() <= 1e-9);
    if y_events.len() < 2 {
        return TriangleMesh::new();
    }

    let mut builder = MeshBuilder::new();
    let mut active: Vec<(f64, f64, f64, i32)> = Vec::new();
    let mut spans: Vec<(f64, f64, f64, f64)> = Vec::new();

    for slab in y_events.windows(2) {
        let y0 = slab[0];
        let y1 = slab[1];
        if y1 - y0 <= 1e-10 {
            continue;
        }
        let y_mid = 0.5 * (y0 + y1);

        active.clear();
        for e in &edges {
            if e.y_min <= y0 + 1e-9 && e.y_max >= y1 - 1e-9 {
                let xb = e.x_at(y0);
                let xt = e.x_at(y1);
                let xm = e.x_at(y_mid);
                active.push((xm, xb, xt, e.dir));
            }
        }

        if active.len() < 2 {
            continue;
        }

        // No two edges cross inside (y0, y1), so sorting by x_mid (tie-breaking by xb, xt)
        // yields the exact topological left-to-right ordering across the entire slab.
        active.sort_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.total_cmp(&b.1))
                .then_with(|| a.2.total_cmp(&b.2))
        });

        spans.clear();
        let mut winding = 0i32;
        for i in 0..active.len() - 1 {
            winding += active[i].3;
            let filled = match fill_rule {
                FillRule::NonZero => winding != 0,
                FillRule::EvenOdd => winding.rem_euclid(2) != 0,
            };
            if filled {
                let x_lb = active[i].1;
                let x_lt = active[i].2;
                let x_rb = active[i + 1].1;
                let x_rt = active[i + 1].2;

                // Merge contiguous filled trapezoids that share an interior edge.
                if let Some(prev) = spans.last_mut()
                    && (prev.1 - x_lb).abs() <= 1e-8
                    && (prev.3 - x_lt).abs() <= 1e-8
                {
                    prev.1 = x_rb;
                    prev.3 = x_rt;
                    continue;
                }
                spans.push((x_lb, x_rb, x_lt, x_rt));
            }
        }

        for &(x_lb, x_rb, x_lt, x_rt) in &spans {
            let bl = Point2::new(x_lb, y0);
            let br = Point2::new(x_rb, y0);
            let tr = Point2::new(x_rt, y1);
            let tl = Point2::new(x_lt, y1);

            let bot_w = (x_rb - x_lb).abs();
            let top_w = (x_rt - x_lt).abs();
            if bot_w <= 1e-10 && top_w <= 1e-10 {
                continue;
            }
            if bot_w <= 1e-10 {
                builder.push_triangle(bl, tr, tl);
            } else if top_w <= 1e-10 {
                builder.push_triangle(bl, br, tl);
            } else {
                builder.push_triangle(bl, br, tr);
                builder.push_triangle(bl, tr, tl);
            }
        }
    }

    builder.finish()
}

/// Flatten a [`VectorPath`] with adaptive curve flatness `tolerance` and tessellate it
/// under `fill_rule` using [`tessellate_contours_sweep`].
pub fn tessellate_path(path: &VectorPath, fill_rule: FillRule, tolerance: f64) -> TriangleMesh {
    let contours = flatten_vector_path(path, tolerance);
    tessellate_contours_sweep(&contours, fill_rule)
}

/// Flatten a [`VectorPath`] into closed/open polyline contours using `curves.rs` adaptive flattening.
pub(crate) fn flatten_vector_path(path: &VectorPath, tolerance: f64) -> Vec<Vec<Point2>> {
    let tol = if tolerance.is_finite() && tolerance > 1e-6 {
        tolerance
    } else {
        0.25
    };
    let mut contours: Vec<Vec<Point2>> = Vec::new();
    let mut current: Vec<Point2> = Vec::new();
    let mut cur = Point2::ZERO;
    let mut start = Point2::ZERO;

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                if current.len() >= 3 {
                    contours.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                cur = Point2::new(x, y);
                start = cur;
                current.push(cur);
            }
            PathVerb::LineTo { x, y } => {
                if current.is_empty() {
                    current.push(cur);
                }
                cur = Point2::new(x, y);
                if current.last().is_none_or(|p| p.distance(cur) > 1e-9) {
                    current.push(cur);
                }
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                if current.is_empty() {
                    current.push(cur);
                }
                let q = QuadBezier::new(cur, Point2::new(x1, y1), Point2::new(x, y));
                let pts = q.flatten_adaptive(tol);
                for &p in &pts[1..] {
                    if current.last().is_none_or(|last| last.distance(p) > 1e-9) {
                        current.push(p);
                    }
                }
                cur = q.p2;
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
                let c = CubicBezier::new(
                    cur,
                    Point2::new(x1, y1),
                    Point2::new(x2, y2),
                    Point2::new(x, y),
                );
                let pts = c.flatten_adaptive(tol);
                for &p in &pts[1..] {
                    if current.last().is_none_or(|last| last.distance(p) > 1e-9) {
                        current.push(p);
                    }
                }
                cur = c.p3;
            }
            PathVerb::Close => {
                if current.len() >= 2
                    && let (Some(first), Some(&last)) = (current.first(), current.last())
                    && first.distance(last) <= 1e-9
                {
                    current.pop();
                }
                if current.len() >= 3 {
                    contours.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                cur = start;
            }
        }
    }

    if current.len() >= 2
        && let (Some(first), Some(&last)) = (current.first(), current.last())
        && first.distance(last) <= 1e-9
    {
        current.pop();
    }
    if current.len() >= 3 {
        contours.push(current);
    }

    contours
}

#[inline]
fn orient2d(a: Point2, b: Point2, c: Point2) -> f64 {
    (b - a).cross(c - a)
}

#[inline]
fn is_higher(a: Point2, b: Point2) -> bool {
    a.y > b.y + 1e-12 || ((a.y - b.y).abs() <= 1e-12 && a.x < b.x)
}

fn signed_area_pts(ring: &[Point2]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        sum += a.cross(b);
    }
    0.5 * sum
}

fn clean_ring_keep_collinear(ring: &[Point2]) -> Vec<Point2> {
    let mut pts: Vec<Point2> = Vec::with_capacity(ring.len());
    for &p in ring {
        if !p.is_finite() {
            continue;
        }
        if pts.last().is_none_or(|last| last.distance(p) > 1e-9) {
            pts.push(p);
        }
    }
    while pts.len() >= 2
        && let (Some(first), Some(&last)) = (pts.first(), pts.last())
        && first.distance(last) <= 1e-9
    {
        pts.pop();
    }
    pts
}

fn clean_ring(ring: &[Point2]) -> Vec<Point2> {
    let mut pts = clean_ring_keep_collinear(ring);
    // Remove redundant collinear vertices (preserving corners).
    let mut changed = true;
    while changed && pts.len() >= 3 {
        changed = false;
        let n = pts.len();
        let mut next_pts = Vec::with_capacity(n);
        for i in 0..n {
            let prev = pts[(i + n - 1) % n];
            let curr = pts[i];
            let next = pts[(i + 1) % n];
            let area2 = orient2d(prev, curr, next).abs();
            let dot = (curr - prev).dot(next - curr);
            if area2 <= 1e-11 && dot >= 0.0 {
                changed = true;
            } else {
                next_pts.push(curr);
            }
        }
        pts = next_pts;
    }
    pts
}

fn rightmost_vertex(ring: &[Point2]) -> (usize, Point2) {
    let mut best_i = 0;
    let mut best_p = ring[0];
    for (i, &p) in ring.iter().enumerate().skip(1) {
        if p.x > best_p.x + 1e-12 || ((p.x - best_p.x).abs() <= 1e-12 && p.y > best_p.y) {
            best_i = i;
            best_p = p;
        }
    }
    (best_i, best_p)
}

fn find_visible_bridge_vertex(outer: &[Point2], m: Point2) -> Option<usize> {
    let n = outer.len();
    let mut best_x = f64::INFINITY;
    let mut hit_edge: Option<(usize, usize, bool)> = None; // (i, next, exact_vertex_hit)

    for i in 0..n {
        let j = (i + 1) % n;
        let a = outer[i];
        let b = outer[j];

        // Upward edge spanning m.y (for CCW outer polygon, interior is to the LEFT of a -> b,
        // so +X ray from interior hits an upward edge).
        if a.y <= m.y + 1e-11 && b.y >= m.y - 1e-11 && b.y - a.y > 1e-11 {
            let t = ((m.y - a.y) / (b.y - a.y)).clamp(0.0, 1.0);
            let x_hit = a.x + t * (b.x - a.x);
            if x_hit >= m.x - 1e-9 && x_hit < best_x - 1e-9 {
                let exact = t <= 1e-9 || t >= 1.0 - 1e-9;
                best_x = x_hit;
                hit_edge = Some((i, j, exact));
            }
        } else if (a.y - m.y).abs() <= 1e-11 && (b.y - m.y).abs() <= 1e-11 {
            // Horizontal edge at m.y: check endpoints to the right of m.
            for &(idx, pt) in &[(i, a), (j, b)] {
                if pt.x >= m.x - 1e-9 && pt.x < best_x - 1e-9 {
                    best_x = pt.x;
                    hit_edge = Some((idx, idx, true));
                }
            }
        }
    }

    let (ei, ej, exact_vertex) = hit_edge?;
    let intersection = Point2::new(best_x, m.y);

    if exact_vertex {
        let target = if outer[ei].distance(intersection) <= outer[ej].distance(intersection) {
            ei
        } else {
            ej
        };
        return Some(target);
    }

    // Candidate P is the endpoint of the intersected edge with the larger x-coordinate.
    let mut p_idx = if outer[ei].x >= outer[ej].x { ei } else { ej };
    let p_pt = outer[p_idx];

    // Check if any reflex vertex R lies inside triangle (M, I, P); if so pick the one
    // minimizing angle from the +X ray (tie-breaking by closest distance to M).
    let mut best_angle = f64::INFINITY;
    let mut best_dist_sq = f64::INFINITY;

    for i in 0..n {
        if i == p_idx {
            continue;
        }
        let r = outer[i];
        if r.distance_sq(p_pt) <= 1e-18 || r.distance_sq(m) <= 1e-18 {
            continue;
        }
        let prev = outer[(i + n - 1) % n];
        let next = outer[(i + 1) % n];
        // Reflex vertex in CCW outer ring has orient2d(prev, r, next) < 0.
        if orient2d(prev, r, next) >= -1e-11 {
            continue;
        }
        if point_in_triangle_any_winding(r, m, intersection, p_pt) {
            let dx = r.x - m.x;
            let dy = (r.y - m.y).abs();
            let angle = dy.atan2(dx);
            let dist_sq = m.distance_sq(r);
            if angle < best_angle - 1e-12
                || ((angle - best_angle).abs() <= 1e-12 && dist_sq < best_dist_sq)
            {
                best_angle = angle;
                best_dist_sq = dist_sq;
                p_idx = i;
            }
        }
    }

    Some(p_idx)
}

fn is_ear(
    ring: &[Point2],
    p_idx: usize,
    c_idx: usize,
    n_idx: usize,
    prev: &[usize],
    next: &[usize],
    alive: &[bool],
) -> bool {
    let a = ring[p_idx];
    let b = ring[c_idx];
    let c = ring[n_idx];

    // Must be strictly convex for CCW polygon.
    if orient2d(a, b, c) <= 1e-12 {
        return false;
    }

    // Ensure diagonal a -> c lies locally inside the polygon at both endpoints
    // (protects against multi-bridge duplicate vertices).
    if !locally_inside(ring, prev, next, p_idx, n_idx)
        || !locally_inside(ring, prev, next, n_idx, p_idx)
    {
        return false;
    }

    // No other alive non-coincident vertex may lie inside or on the boundary of triangle (a, b, c).
    let mut k = next[n_idx];
    while k != p_idx {
        if alive[k] {
            let pt = ring[k];
            if pt.distance_sq(a) > 1e-18
                && pt.distance_sq(b) > 1e-18
                && pt.distance_sq(c) > 1e-18
                && point_in_ccw_triangle_inclusive(pt, a, b, c)
            {
                return false;
            }
        }
        k = next[k];
    }

    true
}

fn locally_inside(
    ring: &[Point2],
    prev: &[usize],
    next: &[usize],
    a_idx: usize,
    b_idx: usize,
) -> bool {
    let a_prev = ring[prev[a_idx]];
    let a = ring[a_idx];
    let a_next = ring[next[a_idx]];
    let b = ring[b_idx];

    if orient2d(a_prev, a, a_next) >= 0.0 {
        // Convex vertex: diagonal must lie inside both adjacent edge half-planes.
        orient2d(a, a_next, b) >= -1e-11 && orient2d(a, b, a_prev) >= -1e-11
    } else {
        // Reflex vertex: diagonal must NOT lie in the exterior wedge.
        orient2d(a, a_next, b) > -1e-11 || orient2d(a, b, a_prev) > -1e-11
    }
}

fn find_fallback_ear(
    ring: &[Point2],
    prev: &[usize],
    next: &[usize],
    alive: &[bool],
    start: usize,
    remaining: usize,
) -> Option<usize> {
    let mut cur = start;
    // First look for a zero-area / collinear vertex to collapse cleanly.
    for _ in 0..remaining {
        if alive[cur] {
            let a = ring[prev[cur]];
            let b = ring[cur];
            let c = ring[next[cur]];
            if orient2d(a, b, c).abs() <= 1e-11 {
                return Some(cur);
            }
        }
        cur = next[cur];
    }
    // Otherwise pick the convex vertex with smallest positive area.
    let mut best: Option<(f64, usize)> = None;
    cur = start;
    for _ in 0..remaining {
        if alive[cur] {
            let area2 = orient2d(ring[prev[cur]], ring[cur], ring[next[cur]]);
            if area2 > 0.0 && best.is_none_or(|(ba, _)| area2 < ba) {
                best = Some((area2, cur));
            }
        }
        cur = next[cur];
    }
    best.map(|(_, idx)| idx)
}

fn point_in_ccw_triangle_inclusive(p: Point2, a: Point2, b: Point2, c: Point2) -> bool {
    const EPS: f64 = -1e-11;
    orient2d(a, b, p) >= EPS && orient2d(b, c, p) >= EPS && orient2d(c, a, p) >= EPS
}

fn point_in_triangle_any_winding(p: Point2, a: Point2, b: Point2, c: Point2) -> bool {
    let area2 = orient2d(a, b, c);
    if area2.abs() <= 1e-12 {
        return false;
    }
    if area2 > 0.0 {
        point_in_ccw_triangle_inclusive(p, a, b, c)
    } else {
        point_in_ccw_triangle_inclusive(p, a, c, b)
    }
}

/// Proper interior intersection of two segments `(a, b)` and `(c, d)`.
fn proper_segment_intersection(a: Point2, b: Point2, c: Point2, d: Point2) -> Option<Point2> {
    let r = b - a;
    let s = d - c;
    let denom = r.cross(s);
    if denom.abs() <= 1e-12 {
        return None;
    }
    let qp = c - a;
    let t = qp.cross(s) / denom;
    let u = qp.cross(r) / denom;
    if t > 1e-9 && t < 1.0 - 1e-9 && u > 1e-9 && u < 1.0 - 1e-9 {
        Some(a + r * t)
    } else {
        None
    }
}

//! Metafile & Vector Scene Optimizer (`meta_opt`).
//!
//! Cleans and shrinks bloated CAD, WMF, EMF, and PDF vector scenes before export or
//! rasterization while preserving visual fidelity:
//! 1. **Duplicate Consecutive Vertex Removal** (`dedup_consecutive_vertices`)
//! 2. **Collinear Segment Merging** (`merge_collinear_segments`) without collapsing foldbacks
//! 3. **Iterative Ramer-Douglas-Peucker Polyline Simplification** (`douglas_peucker`,
//!    `douglas_peucker_closed`) — stack-safe for 100k+ vertex CAD drawings
//! 4. **Tiny Sub-Pixel Degenerate Primitive Culling** (zero-extent paths, sub-pixel rects,
//!    ellipses, zero-length strokes, and zero-alpha invisible commands)
//! 5. **Shared-Path Deduplication** backed by [`OutlineCache`] (content-addressed FNV-1a
//!    geometry interning across repeated CAD blocks, chart markers, and glyph outlines)
//!
//! 100% safe Rust (zero `unsafe`, zero `std::time`), deterministic, and WASM-compatible.

use crate::emf::codecs::outline_cache::OutlineCache;
use crate::emf::render::{MetafileElement, MetafileScene};
use crate::paint::{
    ClipShape, LayerNode, LineCap, PaintBrush, PaintCommand, PaintOp, PathCmd, PathVerb,
    SceneLayerTree, VectorPath,
};
use serde::{Deserialize, Serialize};

/// Tunable thresholds for [`optimize_vector_path`], [`optimize_scene_vector_geometry`],
/// and [`optimize_metafile_scene`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaOptConfig {
    /// Maximum perpendicular chord error for Douglas-Peucker simplification (`<= 0.0` disables).
    pub douglas_peucker_epsilon: f64,
    /// Perpendicular tolerance for merging collinear consecutive line segments.
    pub collinear_tolerance: f64,
    /// Euclidean distance threshold below which consecutive vertices are collapsed.
    pub duplicate_vertex_epsilon: f64,
    /// Minimum bounding-box extent (px) below which degenerate primitives are culled.
    pub min_primitive_extent_px: f64,
    /// Enable culling of tiny sub-pixel or invisible zero-alpha/zero-width primitives.
    pub cull_subpixel_primitives: bool,
    /// Enable shared-path content-addressed deduplication through [`OutlineCache`].
    pub deduplicate_shared_paths: bool,
    /// Remove exact back-to-back duplicate drawing commands.
    pub remove_consecutive_duplicate_commands: bool,
}

impl Default for MetaOptConfig {
    fn default() -> Self {
        Self {
            douglas_peucker_epsilon: 0.25,
            collinear_tolerance: 1e-3,
            duplicate_vertex_epsilon: 1e-4,
            min_primitive_extent_px: 0.1,
            cull_subpixel_primitives: true,
            deduplicate_shared_paths: true,
            remove_consecutive_duplicate_commands: true,
        }
    }
}

impl MetaOptConfig {
    /// Lossless cleanup preset: dedups vertices and merges exact collinear segments without
    /// Douglas-Peucker approximation error.
    pub fn lossless() -> Self {
        Self {
            douglas_peucker_epsilon: 0.0,
            collinear_tolerance: 1e-6,
            duplicate_vertex_epsilon: 1e-6,
            min_primitive_extent_px: 1e-4,
            cull_subpixel_primitives: true,
            deduplicate_shared_paths: true,
            remove_consecutive_duplicate_commands: true,
        }
    }
}

/// Telemetry counters summarizing vector & metafile optimization passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaOptReport {
    pub vertices_before: usize,
    pub vertices_after: usize,
    pub duplicate_vertices_removed: usize,
    pub collinear_vertices_merged: usize,
    pub dp_vertices_simplified: usize,
    pub subpixel_primitives_culled: usize,
    pub shared_paths_interned: usize,
    pub shared_paths_deduplicated: usize,
    pub duplicate_commands_removed: usize,
}

impl MetaOptReport {
    pub fn merge(&mut self, other: Self) {
        self.vertices_before += other.vertices_before;
        self.vertices_after += other.vertices_after;
        self.duplicate_vertices_removed += other.duplicate_vertices_removed;
        self.collinear_vertices_merged += other.collinear_vertices_merged;
        self.dp_vertices_simplified += other.dp_vertices_simplified;
        self.subpixel_primitives_culled += other.subpixel_primitives_culled;
        self.shared_paths_interned += other.shared_paths_interned;
        self.shared_paths_deduplicated += other.shared_paths_deduplicated;
        self.duplicate_commands_removed += other.duplicate_commands_removed;
    }
}

/// Remove consecutive vertices whose Euclidean distance is `<= epsilon`.
pub fn dedup_consecutive_vertices(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    if points.is_empty() {
        return Vec::new();
    }
    let eps = if epsilon.is_finite() && epsilon > 0.0 {
        epsilon
    } else {
        0.0
    };
    let eps_sq = eps * eps;
    let mut out = Vec::with_capacity(points.len());
    for &(x, y) in points {
        if !x.is_finite() || !y.is_finite() {
            continue;
        }
        if let Some(&(px, py)) = out.last() {
            let dx = x - px;
            let dy = y - py;
            if dx * dx + dy * dy <= eps_sq {
                continue;
            }
        }
        out.push((x, y));
    }
    out
}

/// Merge consecutive collinear segments while preserving 180-degree foldback spikes.
///
/// For `closed == true`, also checks seam collinearity across the wrap-around boundary
/// while preserving at least 3 vertices for non-degenerate polygons.
pub fn merge_collinear_segments(
    points: &[(f64, f64)],
    tolerance: f64,
    closed: bool,
) -> Vec<(f64, f64)> {
    if points.len() < 3 {
        return points.to_vec();
    }
    let tol = if tolerance.is_finite() && tolerance >= 0.0 {
        tolerance
    } else {
        0.0
    };
    let tol_sq = tol * tol;

    let mut out: Vec<(f64, f64)> = Vec::with_capacity(points.len());
    out.push(points[0]);
    for &pt in &points[1..] {
        while out.len() >= 2 {
            let prev = out[out.len() - 2];
            let mid = out[out.len() - 1];
            if is_collinear_between(prev, mid, pt, tol_sq) {
                out.pop();
            } else {
                break;
            }
        }
        out.push(pt);
    }

    if closed && out.len() >= 3 {
        // Check wrap-around collinearity at the seam without collapsing below a triangle.
        let mut changed = true;
        while changed && out.len() >= 4 {
            changed = false;
            let n = out.len();
            if is_collinear_between(out[n - 2], out[n - 1], out[0], tol_sq) {
                out.pop();
                changed = true;
            } else if is_collinear_between(out[n - 1], out[0], out[1], tol_sq) {
                out.remove(0);
                changed = true;
            }
        }
    }

    out
}

/// Iterative (stack-safe) Ramer-Douglas-Peucker simplification for an open polyline.
///
/// Guarantees every discarded vertex lies within perpendicular distance `<= epsilon`
/// of the simplified polyline while preserving both endpoints.
pub fn douglas_peucker(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    let n = points.len();
    if n <= 2 || !epsilon.is_finite() || epsilon <= 0.0 {
        return points.to_vec();
    }
    let eps_sq = epsilon * epsilon;
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;

    let mut stack = vec![(0usize, n - 1)];
    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = points[start];
        let b = points[end];
        let mut max_dist_sq = -1.0_f64;
        let mut best_idx = start;

        for (idx, &p) in points.iter().enumerate().take(end).skip(start + 1) {
            let d_sq = point_segment_dist_sq(p, a, b);
            if d_sq > max_dist_sq {
                max_dist_sq = d_sq;
                best_idx = idx;
            }
        }

        if max_dist_sq > eps_sq {
            keep[best_idx] = true;
            stack.push((start, best_idx));
            stack.push((best_idx, end));
        }
    }

    points
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| keep[i].then_some(p))
        .collect()
}

/// Seam-aware Ramer-Douglas-Peucker simplification for a closed polygon ring.
///
/// Splits the ring at the vertex farthest from vertex 0, simplifies both halves, and
/// rejoins them cleanly without creating a seam kink or collapsing below 3 vertices.
pub fn douglas_peucker_closed(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    let n = points.len();
    if n <= 3 || !epsilon.is_finite() || epsilon <= 0.0 {
        return points.to_vec();
    }

    let p0 = points[0];
    let mut far_idx = 1usize;
    let mut max_d2 = -1.0_f64;
    for (i, &(x, y)) in points.iter().enumerate().skip(1) {
        let dx = x - p0.0;
        let dy = y - p0.1;
        let d2 = dx * dx + dy * dy;
        if d2 > max_d2 {
            max_d2 = d2;
            far_idx = i;
        }
    }

    let first_half = douglas_peucker(&points[0..=far_idx], epsilon);
    let mut second_input = Vec::with_capacity(n - far_idx + 1);
    second_input.extend_from_slice(&points[far_idx..]);
    second_input.push(p0);
    let second_half = douglas_peucker(&second_input, epsilon);

    let mut out = Vec::with_capacity(first_half.len() + second_half.len());
    out.extend_from_slice(&first_half);
    if second_half.len() > 2 {
        out.extend_from_slice(&second_half[1..second_half.len() - 1]);
    }
    if out.len() < 3 { points.to_vec() } else { out }
}

/// Optimize a [`VectorPath`] by deduplicating vertices, merging collinear runs,
/// applying Douglas-Peucker polyline simplification, and dropping degenerate verbs.
pub fn optimize_vector_path(
    path: &VectorPath,
    config: &MetaOptConfig,
) -> (VectorPath, MetaOptReport) {
    let mut report = MetaOptReport::default();
    if path.verbs.is_empty() {
        return (VectorPath::new(), report);
    }

    let subpaths = split_subpaths(&path.verbs);
    let mut out = VectorPath::with_capacity(path.verbs.len());

    for sub in subpaths {
        optimize_subpath(&sub, config, &mut out, &mut report);
    }

    (out, report)
}

/// Optimize legacy [`PathCmd`] commands using the same pipeline as [`optimize_vector_path`].
pub fn optimize_path_cmds(
    cmds: &[PathCmd],
    config: &MetaOptConfig,
) -> (Vec<PathCmd>, MetaOptReport) {
    let vp = VectorPath::from_path_cmds(cmds);
    let (opt, report) = optimize_vector_path(&vp, config);
    (opt.to_path_cmds(), report)
}

/// Optimize all vector paths, cull tiny sub-pixel degenerate primitives, and deduplicate
/// shared vector geometry in a Paint IR v2 [`SceneLayerTree`].
pub fn optimize_scene_vector_geometry(
    tree: &mut SceneLayerTree,
    config: &MetaOptConfig,
    cache: &mut OutlineCache,
) -> MetaOptReport {
    let mut report = MetaOptReport::default();
    for plane in &mut tree.planes {
        let mut kept_nodes = Vec::with_capacity(plane.nodes.len());
        for mut node in std::mem::take(&mut plane.nodes) {
            if optimize_layer_node(&mut node, config, cache, &mut report) {
                kept_nodes.push(node);
            }
        }
        plane.nodes = kept_nodes;
    }
    report
}

/// Optimize a WMF/EMF [`MetafileScene`] in place (both structured `elements` and flat `paint_ops`).
pub fn optimize_metafile_scene(
    scene: &mut MetafileScene,
    config: &MetaOptConfig,
    cache: &mut OutlineCache,
) -> MetaOptReport {
    let mut report = MetaOptReport::default();
    let min_ext = config.min_primitive_extent_px.max(0.0);

    let mut new_elements = Vec::with_capacity(scene.elements.len());
    for el in std::mem::take(&mut scene.elements) {
        match el {
            MetafileElement::Path {
                cmds,
                fill,
                fill_rule,
                stroke,
                clip,
            } => {
                let (opt_cmds, sub_rep) = optimize_path_cmds(&cmds, config);
                report.merge(sub_rep);
                let vp = VectorPath::from_path_cmds(&opt_cmds);
                if config.cull_subpixel_primitives && is_subpixel_path(&vp, fill.is_some(), min_ext)
                {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                if config.deduplicate_shared_paths && !vp.is_empty() {
                    record_shared_path(cache, &vp, &mut report);
                }
                new_elements.push(MetafileElement::Path {
                    cmds: opt_cmds,
                    fill,
                    fill_rule,
                    stroke,
                    clip,
                });
            }
            MetafileElement::Ellipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                clip,
            } => {
                if config.cull_subpixel_primitives
                    && (rx.abs() * 2.0 < min_ext && ry.abs() * 2.0 < min_ext)
                {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_elements.push(MetafileElement::Ellipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                    clip,
                });
            }
            other => new_elements.push(other),
        }
    }
    scene.elements = new_elements;

    let mut new_ops = Vec::with_capacity(scene.paint_ops.len());
    for op in std::mem::take(&mut scene.paint_ops) {
        match op {
            PaintOp::FillPath { cmds, color } => {
                let (opt_cmds, sub_rep) = optimize_path_cmds(&cmds, config);
                report.merge(sub_rep);
                let vp = VectorPath::from_path_cmds(&opt_cmds);
                if config.cull_subpixel_primitives && is_subpixel_path(&vp, true, min_ext) {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_ops.push(PaintOp::FillPath {
                    cmds: opt_cmds,
                    color,
                });
            }
            PaintOp::StrokePath { cmds, width, color } => {
                let (opt_cmds, sub_rep) = optimize_path_cmds(&cmds, config);
                report.merge(sub_rep);
                let vp = VectorPath::from_path_cmds(&opt_cmds);
                if config.cull_subpixel_primitives
                    && (width <= 0.0 || is_subpixel_path(&vp, false, min_ext))
                {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_ops.push(PaintOp::StrokePath {
                    cmds: opt_cmds,
                    width,
                    color,
                });
            }
            PaintOp::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                width,
                color,
                style,
            } => {
                if config.cull_subpixel_primitives
                    && (width <= 0.0 || (x2 - x1).hypot(y2 - y1) < min_ext)
                {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_ops.push(PaintOp::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    width,
                    color,
                    style,
                });
            }
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                if config.cull_subpixel_primitives && width < min_ext && height < min_ext {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_ops.push(PaintOp::FillRect {
                    x,
                    y,
                    width,
                    height,
                    color,
                });
            }
            PaintOp::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                stroke_width,
            } => {
                if config.cull_subpixel_primitives
                    && rx.abs() * 2.0 < min_ext
                    && ry.abs() * 2.0 < min_ext
                {
                    report.subpixel_primitives_culled += 1;
                    continue;
                }
                new_ops.push(PaintOp::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                    stroke_width,
                });
            }
            other => new_ops.push(other),
        }
    }
    scene.paint_ops = new_ops;
    report
}

fn optimize_layer_node(
    node: &mut LayerNode,
    config: &MetaOptConfig,
    cache: &mut OutlineCache,
    report: &mut MetaOptReport,
) -> bool {
    match node {
        LayerNode::Group { clip, children, .. } => {
            if let Some(ClipShape::VectorPath { path, .. }) = clip {
                let (opt, sub_rep) = optimize_vector_path(path, config);
                report.merge(sub_rep);
                if !opt.is_empty() {
                    *path = opt;
                }
            }
            let mut kept = Vec::with_capacity(children.len());
            for mut ch in std::mem::take(children) {
                if optimize_layer_node(&mut ch, config, cache, report) {
                    kept.push(ch);
                }
            }
            *children = kept;
            !children.is_empty()
        }
        LayerNode::IsolationGroup { children, .. } => {
            let mut kept = Vec::with_capacity(children.len());
            for mut ch in std::mem::take(children) {
                if optimize_layer_node(&mut ch, config, cache, report) {
                    kept.push(ch);
                }
            }
            *children = kept;
            !children.is_empty()
        }
        LayerNode::Transform { child, .. } | LayerNode::Opacity { child, .. } => {
            optimize_layer_node(child, config, cache, report)
        }
        LayerNode::Clip { shape, child } => {
            if let ClipShape::VectorPath { path, .. } = shape {
                let (opt, sub_rep) = optimize_vector_path(path, config);
                report.merge(sub_rep);
                if !opt.is_empty() {
                    *path = opt;
                }
            }
            optimize_layer_node(child, config, cache, report)
        }
        LayerNode::Leaf { commands } => {
            let min_ext = config.min_primitive_extent_px.max(0.0);
            let mut kept = Vec::with_capacity(commands.len());

            for cmd in std::mem::take(commands) {
                let optimized = match cmd {
                    PaintCommand::FillPath {
                        path,
                        fill_rule,
                        brush,
                    } => {
                        let (opt, sub_rep) = optimize_vector_path(&path, config);
                        report.merge(sub_rep);
                        if config.cull_subpixel_primitives
                            && (is_transparent_brush(&brush)
                                || is_subpixel_path(&opt, true, min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        if config.deduplicate_shared_paths && !opt.is_empty() {
                            record_shared_path(cache, &opt, report);
                        }
                        PaintCommand::FillPath {
                            path: opt,
                            fill_rule,
                            brush,
                        }
                    }
                    PaintCommand::StrokePath {
                        path,
                        stroke,
                        color,
                    } => {
                        let (opt, sub_rep) = optimize_vector_path(&path, config);
                        report.merge(sub_rep);
                        if config.cull_subpixel_primitives
                            && (color.a == 0
                                || stroke.width <= 0.0
                                || is_subpixel_path(&opt, false, min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        if config.deduplicate_shared_paths && !opt.is_empty() {
                            record_shared_path(cache, &opt, report);
                        }
                        PaintCommand::StrokePath {
                            path: opt,
                            stroke,
                            color,
                        }
                    }
                    PaintCommand::DrawGlyphOutline {
                        x,
                        y,
                        path,
                        fill,
                        stroke,
                    } => {
                        let (opt, sub_rep) = optimize_vector_path(&path, config);
                        report.merge(sub_rep);
                        let visible_fill = fill.is_some_and(|c| c.a > 0);
                        let visible_stroke = stroke
                            .as_ref()
                            .is_some_and(|(s, c)| s.width > 0.0 && c.a > 0);
                        if config.cull_subpixel_primitives
                            && ((!visible_fill && !visible_stroke)
                                || is_subpixel_path(&opt, visible_fill && !visible_stroke, min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        if config.deduplicate_shared_paths && !opt.is_empty() {
                            let (handle, _) = cache.intern_glyph_or_marker(&opt);
                            report.shared_paths_interned += 1;
                            if cache.ref_count(handle) > 1 {
                                report.shared_paths_deduplicated += 1;
                            }
                        }
                        PaintCommand::DrawGlyphOutline {
                            x,
                            y,
                            path: opt,
                            fill,
                            stroke,
                        }
                    }
                    PaintCommand::StrokeLine {
                        x1,
                        y1,
                        x2,
                        y2,
                        stroke,
                        color,
                        border_style,
                    } => {
                        let len = (x2 - x1).hypot(y2 - y1);
                        let cap_dot = stroke.cap != LineCap::Butt && stroke.width >= min_ext;
                        if config.cull_subpixel_primitives
                            && (color.a == 0 || stroke.width <= 0.0 || (len < min_ext && !cap_dot))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        PaintCommand::StrokeLine {
                            x1,
                            y1,
                            x2,
                            y2,
                            stroke,
                            color,
                            border_style,
                        }
                    }
                    PaintCommand::FillRect { rect, brush } => {
                        if config.cull_subpixel_primitives
                            && (is_transparent_brush(&brush)
                                || rect.width <= 0.0
                                || rect.height <= 0.0
                                || (rect.width < min_ext && rect.height < min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        PaintCommand::FillRect { rect, brush }
                    }
                    PaintCommand::StrokeRect {
                        rect,
                        stroke,
                        color,
                    } => {
                        if config.cull_subpixel_primitives
                            && (color.a == 0
                                || stroke.width <= 0.0
                                || (rect.width < min_ext && rect.height < min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        PaintCommand::StrokeRect {
                            rect,
                            stroke,
                            color,
                        }
                    }
                    PaintCommand::DrawEllipse {
                        cx,
                        cy,
                        rx,
                        ry,
                        fill,
                        stroke,
                    } => {
                        let visible_fill = fill.as_ref().is_some_and(|b| !is_transparent_brush(b));
                        let visible_stroke = stroke
                            .as_ref()
                            .is_some_and(|(s, c)| s.width > 0.0 && c.a > 0);
                        if config.cull_subpixel_primitives
                            && ((!visible_fill && !visible_stroke)
                                || (rx * 2.0 < min_ext && ry * 2.0 < min_ext))
                        {
                            report.subpixel_primitives_culled += 1;
                            continue;
                        }
                        PaintCommand::DrawEllipse {
                            cx,
                            cy,
                            rx,
                            ry,
                            fill,
                            stroke,
                        }
                    }
                    PaintCommand::PushClip { shape } => {
                        let opt_shape = match shape {
                            ClipShape::VectorPath { path, fill_rule } => {
                                let (opt, sub_rep) = optimize_vector_path(&path, config);
                                report.merge(sub_rep);
                                ClipShape::VectorPath {
                                    path: if opt.is_empty() { path } else { opt },
                                    fill_rule,
                                }
                            }
                            other => other,
                        };
                        PaintCommand::PushClip { shape: opt_shape }
                    }
                    other => other,
                };

                if config.remove_consecutive_duplicate_commands
                    && is_deduplicable_draw_cmd(&optimized)
                    && kept.last() == Some(&optimized)
                {
                    report.duplicate_commands_removed += 1;
                    continue;
                }
                kept.push(optimized);
            }

            *commands = kept;
            !commands.is_empty()
        }
    }
}

fn record_shared_path(cache: &mut OutlineCache, path: &VectorPath, report: &mut MetaOptReport) {
    let (handle, _) = cache.intern_normalized(path);
    report.shared_paths_interned += 1;
    if cache.ref_count(handle) > 1 {
        report.shared_paths_deduplicated += 1;
    }
}

fn is_transparent_brush(brush: &PaintBrush) -> bool {
    matches!(brush, PaintBrush::Solid(c) if c.a == 0)
}

fn is_deduplicable_draw_cmd(cmd: &PaintCommand) -> bool {
    !matches!(
        cmd,
        PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::ConcatTransform(_)
            | PaintCommand::PushClip { .. }
            | PaintCommand::PopClip
            | PaintCommand::PushOpacity { .. }
            | PaintCommand::PopOpacity
    )
}

fn is_subpixel_path(path: &VectorPath, is_fill: bool, min_ext: f64) -> bool {
    let Some(bbox) = path.bounding_box() else {
        return true;
    };
    if is_fill {
        bbox.width < min_ext || bbox.height < min_ext
    } else {
        bbox.width < min_ext && bbox.height < min_ext
    }
}

#[inline]
fn is_collinear_between(a: (f64, f64), mid: (f64, f64), b: (f64, f64), tol_sq: f64) -> bool {
    let v1x = mid.0 - a.0;
    let v1y = mid.1 - a.1;
    let v2x = b.0 - mid.0;
    let v2y = b.1 - mid.1;
    // Reject 180-degree foldbacks / spikes where direction reverses.
    if v1x * v2x + v1y * v2y < 0.0 {
        return false;
    }
    point_segment_dist_sq(mid, a, b) <= tol_sq
}

#[inline]
fn point_segment_dist_sq(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= 1e-18 {
        let px = p.0 - a.0;
        let py = p.1 - a.1;
        return px * px + py * py;
    }
    let t = (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.0 + t * dx;
    let proj_y = a.1 + t * dy;
    let ex = p.0 - proj_x;
    let ey = p.1 - proj_y;
    ex * ex + ey * ey
}

fn split_subpaths(verbs: &[PathVerb]) -> Vec<Vec<PathVerb>> {
    let mut subpaths: Vec<Vec<PathVerb>> = Vec::new();
    let mut current: Vec<PathVerb> = Vec::new();

    for &v in verbs {
        if matches!(v, PathVerb::MoveTo { .. }) && !current.is_empty() {
            subpaths.push(std::mem::take(&mut current));
        }
        current.push(v);
        if matches!(v, PathVerb::Close) {
            subpaths.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        subpaths.push(current);
    }
    subpaths
}

fn optimize_subpath(
    sub: &[PathVerb],
    config: &MetaOptConfig,
    out: &mut VectorPath,
    report: &mut MetaOptReport,
) {
    if sub.is_empty() {
        return;
    }
    let has_curves = sub
        .iter()
        .any(|v| matches!(v, PathVerb::QuadTo { .. } | PathVerb::CubicTo { .. }));

    if !has_curves {
        let closed = matches!(sub.last(), Some(PathVerb::Close));
        let mut pts = Vec::with_capacity(sub.len());
        for &v in sub {
            match v {
                PathVerb::MoveTo { x, y } | PathVerb::LineTo { x, y } => pts.push((x, y)),
                _ => {}
            }
        }
        let orig_len = pts.len();
        report.vertices_before += orig_len;
        if pts.is_empty() {
            return;
        }

        // 1. Consecutive duplicate vertex removal (+ closing seam duplicate).
        let mut deduped = dedup_consecutive_vertices(&pts, config.duplicate_vertex_epsilon);
        if closed && deduped.len() > 1 {
            let first = deduped[0];
            let last = deduped[deduped.len() - 1];
            let eps = config.duplicate_vertex_epsilon.max(0.0);
            if (last.0 - first.0).hypot(last.1 - first.1) <= eps {
                deduped.pop();
            }
        }
        report.duplicate_vertices_removed += orig_len.saturating_sub(deduped.len());

        // 2. Collinear segment merging.
        let before_col = deduped.len();
        let merged = merge_collinear_segments(&deduped, config.collinear_tolerance, closed);
        report.collinear_vertices_merged += before_col.saturating_sub(merged.len());

        // 3. Douglas-Peucker simplification.
        let before_dp = merged.len();
        let simplified = if closed {
            douglas_peucker_closed(&merged, config.douglas_peucker_epsilon)
        } else {
            douglas_peucker(&merged, config.douglas_peucker_epsilon)
        };
        report.dp_vertices_simplified += before_dp.saturating_sub(simplified.len());
        report.vertices_after += simplified.len();

        if let Some(&(x0, y0)) = simplified.first() {
            out.move_to(x0, y0);
            for &(x, y) in &simplified[1..] {
                out.line_to(x, y);
            }
            if closed {
                out.close();
            }
        }
        return;
    }

    // Mixed curved + linear subpath: optimize each contiguous linear run while preserving curves.
    let mut linear_run: Vec<(f64, f64)> = Vec::new();
    let mut cur = (0.0, 0.0);
    let mut started = false;
    let eps = config.duplicate_vertex_epsilon.max(0.0);

    let flush_run =
        |run: &mut Vec<(f64, f64)>, out: &mut VectorPath, report: &mut MetaOptReport| {
            if run.len() <= 1 {
                run.clear();
                return;
            }
            let orig = run.len() - 1; // exclude anchor already emitted
            report.vertices_before += orig;
            let deduped = dedup_consecutive_vertices(run, config.duplicate_vertex_epsilon);
            report.duplicate_vertices_removed += run.len().saturating_sub(deduped.len());
            let before_col = deduped.len();
            let merged = merge_collinear_segments(&deduped, config.collinear_tolerance, false);
            report.collinear_vertices_merged += before_col.saturating_sub(merged.len());
            let before_dp = merged.len();
            let simp = douglas_peucker(&merged, config.douglas_peucker_epsilon);
            report.dp_vertices_simplified += before_dp.saturating_sub(simp.len());
            report.vertices_after += simp.len().saturating_sub(1);
            for &(x, y) in simp.iter().skip(1) {
                out.line_to(x, y);
            }
            run.clear();
        };

    for &v in sub {
        match v {
            PathVerb::MoveTo { x, y } => {
                flush_run(&mut linear_run, out, report);
                cur = (x, y);
                started = true;
                report.vertices_before += 1;
                report.vertices_after += 1;
                out.move_to(x, y);
            }
            PathVerb::LineTo { x, y } => {
                if !started {
                    cur = (x, y);
                    started = true;
                    out.move_to(x, y);
                    report.vertices_before += 1;
                    report.vertices_after += 1;
                } else {
                    if linear_run.is_empty() {
                        linear_run.push(cur);
                    }
                    linear_run.push((x, y));
                    cur = (x, y);
                }
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                flush_run(&mut linear_run, out, report);
                report.vertices_before += 1;
                if (x - cur.0).hypot(y - cur.1) <= eps && (x1 - cur.0).hypot(y1 - cur.1) <= eps {
                    report.duplicate_vertices_removed += 1;
                } else {
                    out.quad_to(x1, y1, x, y);
                    report.vertices_after += 1;
                    cur = (x, y);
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
                flush_run(&mut linear_run, out, report);
                report.vertices_before += 1;
                if (x - cur.0).hypot(y - cur.1) <= eps
                    && (x1 - cur.0).hypot(y1 - cur.1) <= eps
                    && (x2 - cur.0).hypot(y2 - cur.1) <= eps
                {
                    report.duplicate_vertices_removed += 1;
                } else {
                    out.cubic_to(x1, y1, x2, y2, x, y);
                    report.vertices_after += 1;
                    cur = (x, y);
                }
            }
            PathVerb::Close => {
                flush_run(&mut linear_run, out, report);
                out.close();
            }
        }
    }
    flush_run(&mut linear_run, out, report);
}

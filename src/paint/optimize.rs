//! Multi-pass deterministic Paint IR optimizer (`optimize_scene_tree`).
//!
//! Shrinks [`SceneLayerTree`] complexity before dispatching to SVG, PDF, PNG, or Canvas2D
//! while preserving pixel-exact visual output across all four [`crate::paint::PaintPlane`]s:
//!
//! 1. **Pass 1 — State & Identity Elision**: Drops empty leaves/groups, unwraps trivial
//!    identity `Transform`/`Opacity`/`Group` wrappers, composes nested compatible transforms,
//!    coalesces adjacent sibling `Leaf` nodes, and removes empty `Save`/`Restore` pairs.
//! 2. **Pass 2 — Proven-Bounds Clip Culling**: Tracks the active world-space clip bounding box
//!    top-down and prunes any leaf/subtree strictly disjoint from the active clip or page bounds,
//!    drops zero-area degenerate primitives, elides redundant inner `ClipRect`s, and expands text
//!    bounds conservatively (opting out for shadows/rotations/ruby/non-finite bounds) so glyph
//!    overhang is never falsely culled.
//! 3. **Pass 3 — Adjacent Fill/Stroke Batching**: Merges consecutive identical-style solid fills
//!    and solid strokes inside the same plane & clip into multi-subpath `FillPath`/`StrokePath`
//!    batches where z-order and alpha compositing are provably invariant.
//! 4. **Pass 4 — Exact Opaque Occlusion Culling**: Reverse-order (front-to-back) scan per plane
//!    tracking up to `max_occluders` proven opaque axis-aligned cover rectangles and culling
//!    strictly enclosed earlier visual geometry beneath them while preserving interactive links
//!    and (by default) searchable text runs.

use crate::paint::commands::{
    BorderLineStyle, FillRule, LineCap, PaintBrush, PaintColor, PaintCommand, StrokeStyle,
    VectorPath,
};
use crate::paint::rect_px;
use crate::paint::tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, SceneLayerTree, Transform2D,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const IDENTITY_EPS: f64 = 1e-9;
const OPACITY_EPS: f32 = 1e-6;
const CONTAIN_EPS: f64 = 1e-9;

/// Preset optimization levels for [`optimize_scene_tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OptimizeLevel {
    /// Pass-through (no modifications).
    None,
    /// Passes 1 + 2 (O(N), ideal for 60fps interactive WASM/Canvas2D editing).
    Fast,
    /// Passes 1 + 2 + 3 + 4 (ideal for PDF/SVG/PNG export).
    #[default]
    Aggressive,
}

/// Configuration knobs for [`optimize_scene_tree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeOptions {
    pub level: OptimizeLevel,
    pub elide_states: bool,
    pub clip_culling: bool,
    pub batch_adjacent: bool,
    pub occlusion_culling: bool,
    /// When `true`, groups carrying semantic role/id/label/editor_only metadata are not unwrapped.
    pub preserve_semantic_groups: bool,
    /// When `true`, Pass 4 never drops `DrawText` so PDF/SVG searchable text remains intact.
    pub preserve_searchable_text: bool,
    /// Maximum subpaths merged into a single batched `FillPath` or `StrokePath`.
    pub max_batch_subpaths: usize,
    /// Maximum opaque axis-aligned occluder rectangles tracked during Pass 4.
    pub max_occluders: usize,
}

impl Default for OptimizeOptions {
    fn default() -> Self {
        Self::from_level(OptimizeLevel::Aggressive)
    }
}

impl OptimizeOptions {
    pub fn from_level(level: OptimizeLevel) -> Self {
        match level {
            OptimizeLevel::None => Self {
                level,
                elide_states: false,
                clip_culling: false,
                batch_adjacent: false,
                occlusion_culling: false,
                preserve_semantic_groups: true,
                preserve_searchable_text: true,
                max_batch_subpaths: 256,
                max_occluders: 32,
            },
            OptimizeLevel::Fast => Self {
                level,
                elide_states: true,
                clip_culling: true,
                batch_adjacent: false,
                occlusion_culling: false,
                preserve_semantic_groups: true,
                preserve_searchable_text: true,
                max_batch_subpaths: 256,
                max_occluders: 32,
            },
            OptimizeLevel::Aggressive => Self {
                level,
                elide_states: true,
                clip_culling: true,
                batch_adjacent: true,
                occlusion_culling: true,
                preserve_semantic_groups: true,
                preserve_searchable_text: true,
                max_batch_subpaths: 256,
                max_occluders: 32,
            },
        }
    }

    pub fn none() -> Self {
        Self::from_level(OptimizeLevel::None)
    }

    pub fn fast() -> Self {
        Self::from_level(OptimizeLevel::Fast)
    }

    pub fn aggressive() -> Self {
        Self::from_level(OptimizeLevel::Aggressive)
    }
}

/// Telemetry emitted by [`optimize_scene_tree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeStats {
    pub nodes_before: usize,
    pub nodes_after: usize,
    pub commands_before: usize,
    pub commands_after: usize,
    pub elided_states: usize,
    pub groups_elided: usize,
    pub transforms_folded: usize,
    pub culled_by_clip: usize,
    pub batched_merges: usize,
    pub culled_by_occlusion: usize,
}

/// Conservative world-space ink bounds classification for a single [`PaintCommand`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum CommandInkBounds {
    /// Known conservative world-space bounding rectangle.
    Rect(RectPx),
    /// Provably produces zero pixels (0-area rect, 0-width stroke, empty path, 0 opacity).
    Degenerate,
    /// Cannot safely bound (e.g., text with shadow/rotation/ruby or non-finite coordinates):
    /// never cull in Pass 2; intersects entire active clip in `TileGrid`.
    Unbounded,
    /// Non-drawing state manipulation command (`Save`, `Restore`, `ConcatTransform`, clips, opacity).
    StateOp,
}

/// Convenience wrapper selecting a preset [`OptimizeLevel`].
pub fn optimize_scene_tree_with_level(
    tree: &mut SceneLayerTree,
    level: OptimizeLevel,
) -> OptimizeStats {
    optimize_scene_tree(tree, &OptimizeOptions::from_level(level))
}

/// Run the configured multi-pass Paint IR optimization pipeline in place on `tree`.
pub fn optimize_scene_tree(tree: &mut SceneLayerTree, opts: &OptimizeOptions) -> OptimizeStats {
    let mut stats = OptimizeStats {
        nodes_before: count_tree_nodes(tree),
        commands_before: count_tree_commands(tree),
        ..OptimizeStats::default()
    };

    if opts.level == OptimizeLevel::None
        && !opts.elide_states
        && !opts.clip_culling
        && !opts.batch_adjacent
        && !opts.occlusion_culling
    {
        stats.nodes_after = stats.nodes_before;
        stats.commands_after = stats.commands_before;
        return stats;
    }

    // Pass 1: Redundant State & Identity Transform Elision.
    if opts.elide_states {
        for plane in &mut tree.planes {
            plane.nodes = pass1_optimize_node_list(
                std::mem::take(&mut plane.nodes),
                opts.preserve_semantic_groups,
                &mut stats,
            );
        }
    }

    // Pass 2: Proven-Bounds Clip Culling & Degenerate Primitive Pruning.
    if opts.clip_culling {
        let page_clip = if tree.width_px.is_finite()
            && tree.height_px.is_finite()
            && tree.width_px > 0.0
            && tree.height_px > 0.0
        {
            Some(rect_px(0.0, 0.0, tree.width_px, tree.height_px))
        } else {
            None
        };

        for plane in &mut tree.planes {
            let mut kept = Vec::with_capacity(plane.nodes.len());
            for node in std::mem::take(&mut plane.nodes) {
                if let Some(opt_node) =
                    pass2_clip_cull_node(node, Transform2D::identity(), page_clip, &mut stats)
                {
                    kept.push(opt_node);
                }
            }
            plane.nodes = kept;
        }
    }

    // Pass 3: Adjacent Fill & Stroke Batching.
    if opts.batch_adjacent {
        let max_batch = opts.max_batch_subpaths.max(2);
        for plane in &mut tree.planes {
            coalesce_adjacent_leaves(&mut plane.nodes);
            for node in &mut plane.nodes {
                pass3_batch_node(node, max_batch, &mut stats);
            }
        }
    }

    // Pass 4: Exact Opaque Occlusion Culling (reverse paint order per plane).
    if opts.occlusion_culling && opts.max_occluders > 0 {
        for plane in &mut tree.planes {
            let mut occluders = OccluderRing::new(opts.max_occluders);
            pass4_occlude_list(
                &mut plane.nodes,
                Transform2D::identity(),
                None,
                false,
                1.0,
                BlendMode::Normal,
                opts.preserve_searchable_text,
                &mut occluders,
                &mut stats,
            );
        }
        // Clean up any leaves/groups emptied by occlusion culling.
        for plane in &mut tree.planes {
            plane.nodes = prune_empty_nodes(std::mem::take(&mut plane.nodes));
        }
    }

    stats.nodes_after = count_tree_nodes(tree);
    stats.commands_after = count_tree_commands(tree);
    stats
}

// ============================================================================
// Counting Helpers
// ============================================================================

fn count_tree_nodes(tree: &SceneLayerTree) -> usize {
    tree.planes
        .iter()
        .map(|p| p.nodes.iter().map(count_node_nodes).sum::<usize>())
        .sum()
}

fn count_node_nodes(node: &LayerNode) -> usize {
    match node {
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            1 + children.iter().map(count_node_nodes).sum::<usize>()
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => 1 + count_node_nodes(child),
        LayerNode::Leaf { .. } => 1,
    }
}

fn count_tree_commands(tree: &SceneLayerTree) -> usize {
    tree.planes
        .iter()
        .map(|p| p.nodes.iter().map(count_node_commands).sum::<usize>())
        .sum()
}

pub(crate) fn count_node_commands(node: &LayerNode) -> usize {
    match node {
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            children.iter().map(count_node_commands).sum()
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => count_node_commands(child),
        LayerNode::Leaf { commands } => commands.len(),
    }
}

// ============================================================================
// Geometry & Matrix Utilities (shared with tiles.rs)
// ============================================================================

#[inline]
pub(crate) fn is_near_identity(m: &Transform2D) -> bool {
    (m.a - 1.0).abs() <= IDENTITY_EPS
        && m.b.abs() <= IDENTITY_EPS
        && m.c.abs() <= IDENTITY_EPS
        && (m.d - 1.0).abs() <= IDENTITY_EPS
        && m.e.abs() <= IDENTITY_EPS
        && m.f.abs() <= IDENTITY_EPS
}

#[inline]
pub(crate) fn is_axis_aligned_transform(m: &Transform2D) -> bool {
    m.is_finite() && m.b.abs() <= IDENTITY_EPS && m.c.abs() <= IDENTITY_EPS
}

#[inline]
pub(crate) fn rect_is_finite(r: RectPx) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.width.is_finite() && r.height.is_finite()
}

#[inline]
pub(crate) fn rect_intersection(a: RectPx, b: RectPx) -> Option<RectPx> {
    if !rect_is_finite(a) || !rect_is_finite(b) {
        return None;
    }
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some(rect_px(x0, y0, x1 - x0, y1 - y0))
    }
}

#[inline]
pub(crate) fn rect_contains(outer: RectPx, inner: RectPx) -> bool {
    if !rect_is_finite(outer) || !rect_is_finite(inner) {
        return false;
    }
    inner.x >= outer.x - CONTAIN_EPS
        && inner.y >= outer.y - CONTAIN_EPS
        && inner.x + inner.width <= outer.x + outer.width + CONTAIN_EPS
        && inner.y + inner.height <= outer.y + outer.height + CONTAIN_EPS
}

#[inline]
pub(crate) fn rects_disjoint(a: RectPx, b: RectPx) -> bool {
    rect_intersection(a, b).is_none()
}

#[inline]
fn expand_rect(r: RectPx, pad: f64) -> RectPx {
    let p = pad.max(0.0);
    rect_px(r.x - p, r.y - p, r.width + 2.0 * p, r.height + 2.0 * p)
}

#[inline]
fn stroke_ink_pad(stroke: &StrokeStyle) -> f64 {
    stroke.width * stroke.miter_limit.max(1.0)
}

/// Compute the conservative world-space ink bounding box of `cmd` under `ctm`.
///
/// Mirrors the soundness rules of Campaign 2 §3.1 Pass 2:
/// - Expands strokes by `stroke_width * miter_limit`.
/// - Expands `DrawText` conservatively by `2.0 * max(height, font_size_px)` on every side,
///   and opts out (`Unbounded`) for text with shadows, rotation, ruby, emphasis marks, or
///   non-finite bounds so glyph overhang is never falsely culled.
pub(crate) fn command_proven_ink_aabb(cmd: &PaintCommand, ctm: &Transform2D) -> CommandInkBounds {
    if !ctm.is_finite() {
        return CommandInkBounds::Unbounded;
    }
    match cmd {
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushClip { .. }
        | PaintCommand::PopClip
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity => CommandInkBounds::StateOp,

        PaintCommand::FillRect { rect, brush } => {
            if !rect_is_finite(*rect) {
                return CommandInkBounds::Unbounded;
            }
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return CommandInkBounds::Degenerate;
            }
            if matches!(brush, PaintBrush::Solid(c) if c.a == 0) {
                return CommandInkBounds::Degenerate;
            }
            CommandInkBounds::Rect(ctm.transform_rect(*rect))
        }

        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            if !rect_is_finite(*rect) || !stroke.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if stroke.width <= 0.0 || color.a == 0 {
                return CommandInkBounds::Degenerate;
            }
            if rect.width < 0.0 || rect.height < 0.0 {
                return CommandInkBounds::Degenerate;
            }
            let local = expand_rect(*rect, stroke_ink_pad(stroke));
            CommandInkBounds::Rect(ctm.transform_rect(local))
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
            if !x1.is_finite()
                || !y1.is_finite()
                || !x2.is_finite()
                || !y2.is_finite()
                || !stroke.is_finite()
            {
                return CommandInkBounds::Unbounded;
            }
            if *border_style == BorderLineStyle::None || stroke.width <= 0.0 || color.a == 0 {
                return CommandInkBounds::Degenerate;
            }
            if (*x1 - *x2).abs() <= 1e-12
                && (*y1 - *y2).abs() <= 1e-12
                && stroke.cap == LineCap::Butt
            {
                return CommandInkBounds::Degenerate;
            }
            let base_pad = stroke_ink_pad(stroke);
            let pad = match border_style {
                BorderLineStyle::Wave | BorderLineStyle::DoubleWave => {
                    base_pad.max(stroke.width * 3.0 + 4.0)
                }
                _ => base_pad,
            };
            let min_x = x1.min(*x2);
            let min_y = y1.min(*y2);
            let w = (x2 - x1).abs();
            let h = (y2 - y1).abs();
            let local = expand_rect(rect_px(min_x, min_y, w, h), pad);
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            if !cx.is_finite() || !cy.is_finite() || !rx.is_finite() || !ry.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if *rx <= 0.0 || *ry <= 0.0 || (fill.is_none() && stroke.is_none()) {
                return CommandInkBounds::Degenerate;
            }
            let pad = match stroke {
                Some((s, _)) if s.is_finite() => stroke_ink_pad(s),
                Some(_) => return CommandInkBounds::Unbounded,
                None => 0.0,
            };
            let local = rect_px(
                cx - rx - pad,
                cy - ry - pad,
                2.0 * (rx + pad),
                2.0 * (ry + pad),
            );
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::FillPath { path, brush, .. } => {
            if !path.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if matches!(brush, PaintBrush::Solid(c) if c.a == 0) {
                return CommandInkBounds::Degenerate;
            }
            let Some(bb) = path.bounding_box() else {
                return CommandInkBounds::Degenerate;
            };
            if bb.width <= 0.0 || bb.height <= 0.0 {
                return CommandInkBounds::Degenerate;
            }
            CommandInkBounds::Rect(ctm.transform_rect(bb))
        }

        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            if !path.is_finite() || !stroke.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if stroke.width <= 0.0 || color.a == 0 {
                return CommandInkBounds::Degenerate;
            }
            let Some(bb) = path.bounding_box() else {
                return CommandInkBounds::Degenerate;
            };
            if bb.width <= 0.0 && bb.height <= 0.0 && stroke.cap == LineCap::Butt {
                return CommandInkBounds::Degenerate;
            }
            let local = expand_rect(bb, stroke_ink_pad(stroke));
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::DrawImage { rect, opacity, .. }
        | PaintCommand::DrawInlineImage { rect, opacity, .. } => {
            if !rect_is_finite(*rect) || !opacity.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if rect.width <= 0.0 || rect.height <= 0.0 || *opacity <= 0.0 {
                return CommandInkBounds::Degenerate;
            }
            CommandInkBounds::Rect(ctm.transform_rect(*rect))
        }

        PaintCommand::DrawText {
            x,
            y,
            text,
            font_size_px,
            width_px,
            ratio_percent,
            decorations,
            ..
        } => {
            if !x.is_finite()
                || !y.is_finite()
                || !font_size_px.is_finite()
                || !width_px.is_finite()
                || !decorations.is_finite()
            {
                return CommandInkBounds::Unbounded;
            }
            if text.is_empty() && decorations.is_empty() {
                return CommandInkBounds::Degenerate;
            }
            // Opt out of culling entirely for text runs with shadows, rotation, ruby, or emphasis marks.
            if decorations.shadow.is_some()
                || decorations.rotated.is_some()
                || decorations.ruby.is_some()
                || !decorations.sym_marks.is_empty()
            {
                return CommandInkBounds::Unbounded;
            }
            let fs = font_size_px.abs().max(1.0);
            let ratio_scale = (f64::from(*ratio_percent).max(100.0)) / 100.0;
            let nominal_w = width_px.abs().max(fs) * ratio_scale;
            let nominal_h = fs * 1.5;
            let margin = 2.0 * nominal_h.max(fs);
            let local = rect_px(
                x - margin,
                y - fs - margin,
                nominal_w + 2.0 * margin,
                nominal_h + 2.0 * margin,
            );
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            if !x.is_finite() || !y.is_finite() || !path.is_finite() {
                return CommandInkBounds::Unbounded;
            }
            if fill.is_none() && stroke.is_none() {
                return CommandInkBounds::Degenerate;
            }
            let Some(bb) = path.bounding_box() else {
                return CommandInkBounds::Degenerate;
            };
            let pad = match stroke {
                Some((s, _)) if s.is_finite() => stroke_ink_pad(s),
                Some(_) => return CommandInkBounds::Unbounded,
                None => 0.0,
            };
            // Include both the path's own bbox and its (x, y)-translated bbox conservatively
            // so callers passing either absolute or local glyph paths are handled safely.
            let raw = expand_rect(bb, pad);
            let shifted = expand_rect(rect_px(bb.x + x, bb.y + y, bb.width, bb.height), pad);
            let min_x = raw.x.min(shifted.x);
            let min_y = raw.y.min(shifted.y);
            let max_x = (raw.x + raw.width).max(shifted.x + shifted.width);
            let max_y = (raw.y + raw.height).max(shifted.y + shifted.height);
            let local = rect_px(min_x, min_y, max_x - min_x, max_y - min_y);
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            font_size_px,
            color,
        } => {
            if !x1.is_finite()
                || !x2.is_finite()
                || !baseline_y.is_finite()
                || !font_size_px.is_finite()
            {
                return CommandInkBounds::Unbounded;
            }
            if *style == BorderLineStyle::None || color.a == 0 {
                return CommandInkBounds::Degenerate;
            }
            let fs = font_size_px.abs().max(1.0);
            let min_x = x1.min(*x2);
            let w = (x2 - x1).abs();
            let local = rect_px(min_x - fs, baseline_y - fs, w + 2.0 * fs, 2.0 * fs);
            CommandInkBounds::Rect(ctm.transform_rect(local))
        }

        PaintCommand::TextControlMark { rect, .. } | PaintCommand::DebugBox { rect, .. } => {
            if !rect_is_finite(*rect) {
                return CommandInkBounds::Unbounded;
            }
            if rect.width <= 0.0 || rect.height <= 0.0 {
                return CommandInkBounds::Degenerate;
            }
            CommandInkBounds::Rect(ctm.transform_rect(*rect))
        }

        PaintCommand::Annotation(link) => {
            if !rect_is_finite(link.rect) {
                return CommandInkBounds::Unbounded;
            }
            CommandInkBounds::Rect(ctm.transform_rect(link.rect))
        }
    }
}

/// Compute a conservative bounding box for tile binning even when Pass 2 opts out of culling
/// (e.g. text with shadows/rotations/ruby). Returns `None` only when truly unbounded/non-finite.
pub(crate) fn command_tile_bounds(cmd: &PaintCommand, ctm: &Transform2D) -> Option<RectPx> {
    match command_proven_ink_aabb(cmd, ctm) {
        CommandInkBounds::Rect(r) => Some(r),
        CommandInkBounds::Degenerate | CommandInkBounds::StateOp => None,
        CommandInkBounds::Unbounded => {
            // Try to build a generous conservative box for rotated/shadowed/ruby DrawText
            // when all numbers are finite so TileGrid still isolates edits cleanly.
            if let PaintCommand::DrawText {
                x,
                y,
                font_size_px,
                width_px,
                ratio_percent,
                decorations,
                ..
            } = cmd
                && x.is_finite()
                && y.is_finite()
                && font_size_px.is_finite()
                && width_px.is_finite()
                && decorations.is_finite()
                && ctm.is_finite()
            {
                let fs = font_size_px.abs().max(1.0);
                let ratio_scale = (f64::from(*ratio_percent).max(100.0)) / 100.0;
                let nominal_w = width_px.abs().max(fs) * ratio_scale;
                let shadow_pad = decorations
                    .shadow
                    .map_or(0.0, |s| s.offset_x_px.abs().max(s.offset_y_px.abs()) + fs);
                let base_margin = 2.0 * (fs * 1.5) + shadow_pad;
                let mut min_x = x - base_margin;
                let mut min_y = y - fs - base_margin;
                let mut max_x = x + nominal_w + base_margin;
                let mut max_y = y + fs * 0.5 + base_margin;

                if let Some(ref ruby) = decorations.ruby {
                    let rm = ruby.sub_font_size_px.abs().max(1.0) * 2.0;
                    min_x = min_x.min(ruby.sub_x - rm);
                    min_y = min_y.min(ruby.sub_y - rm);
                    max_x = max_x.max(ruby.sub_x + ruby.sub_width_px.abs() + rm);
                    max_y = max_y.max(ruby.sub_y + rm);
                }
                for mark in &decorations.sym_marks {
                    let mm = mark.size_px.abs().max(2.0) * 2.0;
                    min_x = min_x.min(mark.x - mm);
                    min_y = min_y.min(mark.y - mm);
                    max_x = max_x.max(mark.x + mm);
                    max_y = max_y.max(mark.y + mm);
                }
                let base_rect = rect_px(min_x, min_y, max_x - min_x, max_y - min_y);
                let rotated_rect = if let Some(rot) = decorations.rotated {
                    let rot_m = Transform2D::rotate_around(
                        rot.angle_deg.to_radians(),
                        rot.pivot_x,
                        rot.pivot_y,
                    );
                    rot_m.transform_rect(base_rect)
                } else {
                    base_rect
                };
                return Some(ctm.transform_rect(rotated_rect));
            }
            None
        }
    }
}

// ============================================================================
// Pass 1: Redundant State & Identity Transform Elision
// ============================================================================

fn has_preserved_metadata(meta: &Option<GroupMetadata>, preserve_semantic: bool) -> bool {
    let Some(m) = meta else {
        return false;
    };
    if m.editor_only || m.z_order != 0 {
        return true;
    }
    if preserve_semantic && (m.role.is_some() || m.id.is_some() || m.label.is_some()) {
        return true;
    }
    false
}

fn pass1_optimize_node_list(
    nodes: Vec<LayerNode>,
    preserve_semantic: bool,
    stats: &mut OptimizeStats,
) -> Vec<LayerNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(opt) = pass1_optimize_node(node, preserve_semantic, stats) else {
            continue;
        };
        // Unwrap/splice trivial transparent groups into the parent list if all children
        // have z_order == 0 so sibling z-order sorting cannot interleave them differently.
        match opt {
            LayerNode::Group {
                transform: None,
                clip: None,
                opacity,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata,
                children,
            } if (opacity - 1.0).abs() <= OPACITY_EPS
                && !has_preserved_metadata(&metadata, preserve_semantic)
                && children.iter().all(|c| c.z_order() == 0) =>
            {
                stats.groups_elided += 1;
                stats.elided_states += 1;
                out.extend(children);
            }
            other => out.push(other),
        }
    }
    out
}

fn pass1_optimize_node(
    node: LayerNode,
    preserve_semantic: bool,
    stats: &mut OptimizeStats,
) -> Option<LayerNode> {
    match node {
        LayerNode::Leaf { commands } => {
            let cleaned = pass1_clean_leaf_commands(commands, stats);
            if cleaned.is_empty() {
                stats.elided_states += 1;
                None
            } else {
                Some(LayerNode::Leaf { commands: cleaned })
            }
        }

        LayerNode::Transform { matrix, child } => {
            let opt_child = pass1_optimize_node(*child, preserve_semantic, stats)?;
            if is_near_identity(&matrix) {
                stats.elided_states += 1;
                return Some(opt_child);
            }
            match opt_child {
                LayerNode::Transform {
                    matrix: inner,
                    child: grandchild,
                } => {
                    let composed = matrix.compose(&inner);
                    stats.transforms_folded += 1;
                    stats.elided_states += 1;
                    if is_near_identity(&composed) {
                        stats.elided_states += 1;
                        Some(*grandchild)
                    } else {
                        Some(LayerNode::Transform {
                            matrix: composed,
                            child: grandchild,
                        })
                    }
                }
                LayerNode::Group {
                    transform: inner_t,
                    clip,
                    opacity,
                    blend_mode,
                    isolation,
                    metadata,
                    children,
                } if metadata.as_ref().map_or(0, |m| m.z_order) == 0 => {
                    // Transform(M, Group{T, C, ...}) applies M, then T, then C in (M*T) space,
                    // which is identical to Group{M*T, C, ...} when Group has z_order == 0.
                    let composed = match inner_t {
                        Some(t) => matrix.compose(&t),
                        None => matrix,
                    };
                    stats.transforms_folded += 1;
                    stats.elided_states += 1;
                    let new_t = if is_near_identity(&composed) {
                        stats.elided_states += 1;
                        None
                    } else {
                        Some(composed)
                    };
                    Some(LayerNode::Group {
                        transform: new_t,
                        clip,
                        opacity,
                        blend_mode,
                        isolation,
                        metadata,
                        children,
                    })
                }
                other => Some(LayerNode::Transform {
                    matrix,
                    child: Box::new(other),
                }),
            }
        }

        LayerNode::Clip { shape, child } => {
            let opt_child = pass1_optimize_node(*child, preserve_semantic, stats)?;
            Some(LayerNode::Clip {
                shape,
                child: Box::new(opt_child),
            })
        }

        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            let opt_child = pass1_optimize_node(*child, preserve_semantic, stats)?;
            if (opacity - 1.0).abs() <= OPACITY_EPS && blend_mode == BlendMode::Normal {
                stats.elided_states += 1;
                Some(opt_child)
            } else {
                Some(LayerNode::Opacity {
                    opacity,
                    blend_mode,
                    child: Box::new(opt_child),
                })
            }
        }

        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let opt_children = pass1_optimize_node_list(children, preserve_semantic, stats);
            if opt_children.is_empty() {
                stats.groups_elided += 1;
                stats.elided_states += 1;
                None
            } else {
                Some(LayerNode::IsolationGroup {
                    opacity,
                    blend_mode,
                    metadata,
                    children: opt_children,
                })
            }
        }

        LayerNode::Group {
            mut transform,
            clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children,
        } => {
            if let Some(m) = transform
                && is_near_identity(&m)
            {
                transform = None;
                stats.elided_states += 1;
            }

            let mut opt_children = pass1_optimize_node_list(children, preserve_semantic, stats);
            if opt_children.is_empty() {
                stats.groups_elided += 1;
                stats.elided_states += 1;
                return None;
            }

            // Pass 1(c): Fold a single child Transform or Group transform into parent when
            // parent has no clip (so child transform cannot alter parent's clip geometry).
            if clip.is_none() && opt_children.len() == 1 {
                let can_fold_transform = matches!(&opt_children[0], LayerNode::Transform { .. });
                let can_fold_child_group = matches!(
                    &opt_children[0],
                    LayerNode::Group {
                        clip: None,
                        opacity: co,
                        blend_mode: BlendMode::Normal,
                        isolation: false,
                        metadata: cm,
                        ..
                    } if (*co - 1.0).abs() <= OPACITY_EPS && !has_preserved_metadata(cm, preserve_semantic)
                );

                if can_fold_transform {
                    if let LayerNode::Transform {
                        matrix: inner,
                        child: grandchild,
                    } = opt_children.remove(0)
                    {
                        let composed = match transform {
                            Some(t) => t.compose(&inner),
                            None => inner,
                        };
                        transform = if is_near_identity(&composed) {
                            stats.elided_states += 1;
                            None
                        } else {
                            Some(composed)
                        };
                        stats.transforms_folded += 1;
                        stats.elided_states += 1;
                        opt_children.push(*grandchild);
                    }
                } else if can_fold_child_group
                    && let LayerNode::Group {
                        transform: child_t,
                        children: grandchildren,
                        ..
                    } = opt_children.remove(0)
                {
                    if let Some(ct) = child_t {
                        let composed = match transform {
                            Some(t) => t.compose(&ct),
                            None => ct,
                        };
                        transform = if is_near_identity(&composed) {
                            stats.elided_states += 1;
                            None
                        } else {
                            Some(composed)
                        };
                        stats.transforms_folded += 1;
                    }
                    stats.groups_elided += 1;
                    stats.elided_states += 1;
                    opt_children = grandchildren;
                }
            }

            // Pass 1(b): If this Group is now completely trivial and wraps a single child with
            // compatible z_order, unwrap directly.
            let is_trivial = transform.is_none()
                && clip.is_none()
                && (opacity - 1.0).abs() <= OPACITY_EPS
                && blend_mode == BlendMode::Normal
                && !isolation
                && !has_preserved_metadata(&metadata, preserve_semantic);

            if is_trivial && opt_children.len() == 1 && opt_children[0].z_order() == 0 {
                stats.groups_elided += 1;
                stats.elided_states += 1;
                return Some(opt_children.remove(0));
            }

            Some(LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children: opt_children,
            })
        }
    }
}

/// Clean redundant state wrappers & identity/adjacent transforms inside a single `Leaf` slice.
fn pass1_clean_leaf_commands(
    commands: Vec<PaintCommand>,
    stats: &mut OptimizeStats,
) -> Vec<PaintCommand> {
    let mut cmds = commands;

    // 1. Fold adjacent ConcatTransform and drop identity ConcatTransform.
    let mut folded: Vec<PaintCommand> = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        match cmd {
            PaintCommand::ConcatTransform(m) => {
                if is_near_identity(&m) {
                    stats.elided_states += 1;
                    continue;
                }
                if let Some(PaintCommand::ConcatTransform(prev)) = folded.last_mut() {
                    let composed = prev.compose(&m);
                    stats.transforms_folded += 1;
                    stats.elided_states += 1;
                    if is_near_identity(&composed) {
                        folded.pop();
                        stats.elided_states += 1;
                    } else {
                        *prev = composed;
                    }
                } else {
                    folded.push(PaintCommand::ConcatTransform(m));
                }
            }
            other => folded.push(other),
        }
    }
    cmds = folded;

    // 2. Iteratively drop empty Save/Restore, empty PushClip/PopClip, empty or identity
    //    PushOpacity/PopOpacity pairs until a fixed point is reached.
    loop {
        let mut changed = false;
        let mut next: Vec<PaintCommand> = Vec::with_capacity(cmds.len());
        let mut i = 0;
        while i < cmds.len() {
            // Empty Save -> (optional ConcatTransform only) -> Restore.
            if matches!(cmds[i], PaintCommand::Save) {
                if i + 1 < cmds.len() && matches!(cmds[i + 1], PaintCommand::Restore) {
                    stats.elided_states += 1;
                    changed = true;
                    i += 2;
                    continue;
                }
                if i + 2 < cmds.len()
                    && matches!(cmds[i + 1], PaintCommand::ConcatTransform(_))
                    && matches!(cmds[i + 2], PaintCommand::Restore)
                {
                    stats.elided_states += 2;
                    changed = true;
                    i += 3;
                    continue;
                }
            }
            // Empty PushClip -> PopClip.
            if matches!(cmds[i], PaintCommand::PushClip { .. })
                && i + 1 < cmds.len()
                && matches!(cmds[i + 1], PaintCommand::PopClip)
            {
                stats.elided_states += 1;
                changed = true;
                i += 2;
                continue;
            }
            // Empty PushOpacity -> PopOpacity.
            if matches!(cmds[i], PaintCommand::PushOpacity { .. })
                && i + 1 < cmds.len()
                && matches!(cmds[i + 1], PaintCommand::PopOpacity)
            {
                stats.elided_states += 1;
                changed = true;
                i += 2;
                continue;
            }
            next.push(cmds[i].clone());
            i += 1;
        }

        // Remove matched no-op PushOpacity(1.0, Normal, isolated: false) ... PopOpacity pairs.
        let mut keep = vec![true; next.len()];
        let mut opacity_stack: Vec<(usize, bool)> = Vec::new();
        for (idx, cmd) in next.iter().enumerate() {
            match cmd {
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    isolated,
                } => {
                    let is_noop = (*opacity - 1.0).abs() <= OPACITY_EPS
                        && *blend_mode == BlendMode::Normal
                        && !*isolated;
                    opacity_stack.push((idx, is_noop));
                }
                PaintCommand::PopOpacity => {
                    if let Some((open_idx, true)) = opacity_stack.pop() {
                        keep[open_idx] = false;
                        keep[idx] = false;
                        stats.elided_states += 1;
                        changed = true;
                    }
                }
                _ => {}
            }
        }

        if changed {
            cmds = next
                .into_iter()
                .zip(keep)
                .filter_map(|(c, k)| k.then_some(c))
                .collect();
        } else {
            return next;
        }
    }
}

// ============================================================================
// Pass 2: Proven-Bounds Clip Culling & Degenerate Pruning
// ============================================================================

fn intersect_optional_clip(current: Option<RectPx>, incoming: RectPx) -> Option<RectPx> {
    match current {
        Some(cur) => rect_intersection(cur, incoming),
        None => {
            if rect_is_finite(incoming) && incoming.width > 0.0 && incoming.height > 0.0 {
                Some(incoming)
            } else {
                None
            }
        }
    }
}

fn pass2_clip_cull_node(
    node: LayerNode,
    ctm: Transform2D,
    active_clip: Option<RectPx>,
    stats: &mut OptimizeStats,
) -> Option<LayerNode> {
    match node {
        LayerNode::Leaf { commands } => {
            let culled = pass2_clip_cull_commands(commands, ctm, active_clip, stats);
            if culled.is_empty() {
                None
            } else {
                Some(LayerNode::Leaf { commands: culled })
            }
        }

        LayerNode::Transform { matrix, child } => {
            let next_ctm = ctm.compose(&matrix);
            let opt_child = pass2_clip_cull_node(*child, next_ctm, active_clip, stats)?;
            Some(LayerNode::Transform {
                matrix,
                child: Box::new(opt_child),
            })
        }

        LayerNode::Clip { shape, child } => {
            // Check redundant axis-aligned ClipRect strictly containing active_clip.
            if let (ClipShape::Rect(r), Some(cur_clip)) = (&shape, active_clip)
                && is_axis_aligned_transform(&ctm)
            {
                let world_r = ctm.transform_rect(*r);
                if rect_contains(world_r, cur_clip) {
                    stats.elided_states += 1;
                    return pass2_clip_cull_node(*child, ctm, active_clip, stats);
                }
            }

            let next_clip = if let Some(local_bb) = shape.bounding_box() {
                if !rect_is_finite(local_bb) {
                    active_clip
                } else {
                    let world_bb = ctm.transform_rect(local_bb);
                    match intersect_optional_clip(active_clip, world_bb) {
                        Some(inter) => Some(inter),
                        None => {
                            stats.culled_by_clip += count_node_commands(&child).max(1);
                            return None;
                        }
                    }
                }
            } else {
                // Empty VectorPath clip -> zero-area clip culls entire subtree.
                stats.culled_by_clip += count_node_commands(&child).max(1);
                return None;
            };

            let opt_child = pass2_clip_cull_node(*child, ctm, next_clip, stats)?;
            Some(LayerNode::Clip {
                shape,
                child: Box::new(opt_child),
            })
        }

        LayerNode::Opacity {
            opacity,
            blend_mode,
            child,
        } => {
            let opt_child = pass2_clip_cull_node(*child, ctm, active_clip, stats)?;
            Some(LayerNode::Opacity {
                opacity,
                blend_mode,
                child: Box::new(opt_child),
            })
        }

        LayerNode::IsolationGroup {
            opacity,
            blend_mode,
            metadata,
            children,
        } => {
            let mut kept = Vec::with_capacity(children.len());
            for child in children {
                if let Some(opt_child) = pass2_clip_cull_node(child, ctm, active_clip, stats) {
                    kept.push(opt_child);
                }
            }
            if kept.is_empty() {
                None
            } else {
                Some(LayerNode::IsolationGroup {
                    opacity,
                    blend_mode,
                    metadata,
                    children: kept,
                })
            }
        }

        LayerNode::Group {
            transform,
            mut clip,
            opacity,
            blend_mode,
            isolation,
            metadata,
            children,
        } => {
            let next_ctm = match transform {
                Some(m) => ctm.compose(&m),
                None => ctm,
            };

            let mut next_clip = active_clip;
            if let Some(ClipShape::Rect(r)) = &clip
                && let Some(cur_clip) = active_clip
                && is_axis_aligned_transform(&next_ctm)
            {
                let world_r = next_ctm.transform_rect(*r);
                if rect_contains(world_r, cur_clip) {
                    clip = None;
                    stats.elided_states += 1;
                }
            }

            if let Some(ref shape) = clip {
                if let Some(local_bb) = shape.bounding_box() {
                    if rect_is_finite(local_bb) {
                        let world_bb = next_ctm.transform_rect(local_bb);
                        match intersect_optional_clip(active_clip, world_bb) {
                            Some(inter) => next_clip = Some(inter),
                            None => {
                                let dropped: usize = children.iter().map(count_node_commands).sum();
                                stats.culled_by_clip += dropped.max(1);
                                return None;
                            }
                        }
                    }
                } else {
                    let dropped: usize = children.iter().map(count_node_commands).sum();
                    stats.culled_by_clip += dropped.max(1);
                    return None;
                }
            }

            let mut kept = Vec::with_capacity(children.len());
            for child in children {
                if let Some(opt_child) = pass2_clip_cull_node(child, next_ctm, next_clip, stats) {
                    kept.push(opt_child);
                }
            }
            if kept.is_empty() {
                None
            } else {
                Some(LayerNode::Group {
                    transform,
                    clip,
                    opacity,
                    blend_mode,
                    isolation,
                    metadata,
                    children: kept,
                })
            }
        }
    }
}

fn pass2_clip_cull_commands(
    commands: Vec<PaintCommand>,
    initial_ctm: Transform2D,
    initial_clip: Option<RectPx>,
    stats: &mut OptimizeStats,
) -> Vec<PaintCommand> {
    let mut out = Vec::with_capacity(commands.len());
    let mut ctm = initial_ctm;
    let mut ctm_stack: Vec<Transform2D> = Vec::new();
    // Each PushClip pushes (previous_clip, clipped_to_empty).
    let mut clip_stack: Vec<(Option<RectPx>, bool)> = Vec::new();
    let mut cur_clip = initial_clip;
    let mut empty_clip_depth: usize = 0;

    for cmd in commands {
        match &cmd {
            PaintCommand::Save => {
                ctm_stack.push(ctm);
                out.push(cmd);
            }
            PaintCommand::Restore => {
                if let Some(prev) = ctm_stack.pop() {
                    ctm = prev;
                }
                out.push(cmd);
            }
            PaintCommand::ConcatTransform(m) => {
                ctm = ctm.compose(m);
                out.push(cmd);
            }
            PaintCommand::PushClip { shape } => {
                let prev_clip = cur_clip;
                let became_empty = if empty_clip_depth > 0 {
                    true
                } else if let Some(local_bb) = shape.bounding_box() {
                    if rect_is_finite(local_bb) {
                        let world_bb = ctm.transform_rect(local_bb);
                        match intersect_optional_clip(cur_clip, world_bb) {
                            Some(inter) => {
                                cur_clip = Some(inter);
                                false
                            }
                            None => true,
                        }
                    } else {
                        false
                    }
                } else {
                    true
                };
                if became_empty {
                    empty_clip_depth += 1;
                }
                clip_stack.push((prev_clip, became_empty));
                out.push(cmd);
            }
            PaintCommand::PopClip => {
                if let Some((prev_clip, was_empty)) = clip_stack.pop() {
                    cur_clip = prev_clip;
                    if was_empty && empty_clip_depth > 0 {
                        empty_clip_depth -= 1;
                    }
                }
                out.push(cmd);
            }
            PaintCommand::PushOpacity { .. } | PaintCommand::PopOpacity => {
                out.push(cmd);
            }
            _ => {
                if empty_clip_depth > 0 {
                    stats.culled_by_clip += 1;
                    continue;
                }
                match command_proven_ink_aabb(&cmd, &ctm) {
                    CommandInkBounds::Degenerate => {
                        stats.culled_by_clip += 1;
                    }
                    CommandInkBounds::Rect(aabb) => {
                        if let Some(clip_rect) = cur_clip
                            && rects_disjoint(aabb, clip_rect)
                        {
                            stats.culled_by_clip += 1;
                            continue;
                        }
                        out.push(cmd);
                    }
                    CommandInkBounds::Unbounded | CommandInkBounds::StateOp => {
                        out.push(cmd);
                    }
                }
            }
        }
    }

    // Clean any now-empty Save/Restore or PushClip/PopClip wrappers left behind by culling.
    pass1_clean_leaf_commands(out, stats)
}

// ============================================================================
// Pass 3: Adjacent Fill & Stroke Batching
// ============================================================================

/// Merge consecutive sibling `LayerNode::Leaf` nodes so adjacent commands added via
/// `SceneLayerTree::push_command` can be batched cleanly in Pass 3.
fn coalesce_adjacent_leaves(nodes: &mut Vec<LayerNode>) {
    let mut merged: Vec<LayerNode> = Vec::with_capacity(nodes.len());
    for node in std::mem::take(nodes) {
        match (merged.last_mut(), node) {
            (Some(LayerNode::Leaf { commands: prev }), LayerNode::Leaf { commands: mut next }) => {
                prev.append(&mut next);
            }
            (_, mut other) => {
                match &mut other {
                    LayerNode::Group { children, .. }
                    | LayerNode::IsolationGroup { children, .. } => {
                        coalesce_adjacent_leaves(children);
                    }
                    LayerNode::Transform { child, .. }
                    | LayerNode::Clip { child, .. }
                    | LayerNode::Opacity { child, .. } => {
                        if let LayerNode::Group { children, .. }
                        | LayerNode::IsolationGroup { children, .. } = child.as_mut()
                        {
                            coalesce_adjacent_leaves(children);
                        }
                    }
                    LayerNode::Leaf { .. } => {}
                }
                merged.push(other);
            }
        }
    }
    *nodes = merged;
}

fn pass3_batch_node(node: &mut LayerNode, max_batch: usize, stats: &mut OptimizeStats) {
    match node {
        LayerNode::Leaf { commands } => {
            *commands = pass3_batch_commands(std::mem::take(commands), max_batch, stats);
        }
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            for child in children {
                pass3_batch_node(child, max_batch, stats);
            }
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => {
            pass3_batch_node(child, max_batch, stats);
        }
    }
}

struct FillBatch {
    color: PaintColor,
    fill_rule: FillRule,
    all_rects: bool,
    items: Vec<(PaintCommand, RectPx)>,
}

impl FillBatch {
    fn can_accept(
        &self,
        color: PaintColor,
        fill_rule: FillRule,
        is_rect: bool,
        bbox: RectPx,
        max_batch: usize,
    ) -> bool {
        if self.items.len() >= max_batch || self.color != color || self.fill_rule != fill_rule {
            return false;
        }
        // Opaque NonZero FillRects all share identical CW orientation and opaque fill is
        // idempotent, so overlapping rects stay pixel-exact. For all other cases (semi-transparent,
        // EvenOdd, or arbitrary FillPaths with unknown winding), require pairwise disjoint bboxes.
        if color.a == 255 && fill_rule == FillRule::NonZero && self.all_rects && is_rect {
            return true;
        }
        self.items
            .iter()
            .all(|(_, existing_bb)| rects_disjoint(*existing_bb, bbox))
    }

    fn flush(self, out: &mut Vec<PaintCommand>, stats: &mut OptimizeStats) {
        if self.items.len() <= 1 {
            for (cmd, _) in self.items {
                out.push(cmd);
            }
            return;
        }
        let count = self.items.len();
        let mut combined = VectorPath::with_capacity(count * 5);
        for (cmd, _) in self.items {
            match cmd {
                PaintCommand::FillRect { rect, .. } => {
                    let rp = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                    combined.verbs.extend(rp.verbs);
                }
                PaintCommand::FillPath { path, .. } => {
                    combined.verbs.extend(path.verbs);
                }
                _ => {}
            }
        }
        stats.batched_merges += count - 1;
        out.push(PaintCommand::FillPath {
            path: combined,
            fill_rule: self.fill_rule,
            brush: PaintBrush::Solid(self.color),
        });
    }
}

struct StrokeBatch {
    style: StrokeStyle,
    color: PaintColor,
    items: Vec<(PaintCommand, RectPx)>,
}

impl StrokeBatch {
    fn can_accept(
        &self,
        style: &StrokeStyle,
        color: PaintColor,
        bbox: RectPx,
        max_batch: usize,
    ) -> bool {
        if self.items.len() >= max_batch || self.color != color || self.style != *style {
            return false;
        }
        // Opaque solid strokes have identical coverage regardless of overlap; semi-transparent
        // strokes require disjoint ink bounds so alpha blending does not double-darken differently.
        if color.a == 255 {
            return true;
        }
        self.items
            .iter()
            .all(|(_, existing_bb)| rects_disjoint(*existing_bb, bbox))
    }

    fn flush(self, out: &mut Vec<PaintCommand>, stats: &mut OptimizeStats) {
        if self.items.len() <= 1 {
            for (cmd, _) in self.items {
                out.push(cmd);
            }
            return;
        }
        let count = self.items.len();
        let mut combined = VectorPath::with_capacity(count * 2);
        for (cmd, _) in self.items {
            match cmd {
                PaintCommand::StrokeLine { x1, y1, x2, y2, .. } => {
                    combined.move_to(x1, y1).line_to(x2, y2);
                }
                PaintCommand::StrokePath { path, .. } => {
                    combined.verbs.extend(path.verbs);
                }
                _ => {}
            }
        }
        stats.batched_merges += count - 1;
        out.push(PaintCommand::StrokePath {
            path: combined,
            stroke: self.style,
            color: self.color,
        });
    }
}

fn pass3_batch_commands(
    commands: Vec<PaintCommand>,
    max_batch: usize,
    stats: &mut OptimizeStats,
) -> Vec<PaintCommand> {
    let mut out = Vec::with_capacity(commands.len());
    let mut fill_batch: Option<FillBatch> = None;
    let mut stroke_batch: Option<StrokeBatch> = None;

    let flush_all = |fb: &mut Option<FillBatch>,
                     sb: &mut Option<StrokeBatch>,
                     out: &mut Vec<PaintCommand>,
                     stats: &mut OptimizeStats| {
        if let Some(b) = fb.take() {
            b.flush(out, stats);
        }
        if let Some(b) = sb.take() {
            b.flush(out, stats);
        }
    };

    for cmd in commands {
        match &cmd {
            PaintCommand::FillRect {
                rect,
                brush: PaintBrush::Solid(color),
            } if rect_is_finite(*rect) && rect.width > 0.0 && rect.height > 0.0 => {
                if let Some(sb) = stroke_batch.take() {
                    sb.flush(&mut out, stats);
                }
                let color = *color;
                let bbox = *rect;
                if let Some(ref mut fb) = fill_batch
                    && fb.can_accept(color, FillRule::NonZero, true, bbox, max_batch)
                {
                    fb.items.push((cmd, bbox));
                    continue;
                }
                if let Some(fb) = fill_batch.take() {
                    fb.flush(&mut out, stats);
                }
                fill_batch = Some(FillBatch {
                    color,
                    fill_rule: FillRule::NonZero,
                    all_rects: true,
                    items: vec![(cmd, bbox)],
                });
            }

            PaintCommand::FillPath {
                path,
                fill_rule,
                brush: PaintBrush::Solid(color),
            } if path.is_finite() => {
                if let Some(bbox) = path.bounding_box() {
                    if let Some(sb) = stroke_batch.take() {
                        sb.flush(&mut out, stats);
                    }
                    let color = *color;
                    let fill_rule = *fill_rule;
                    if let Some(ref mut fb) = fill_batch
                        && fb.can_accept(color, fill_rule, false, bbox, max_batch)
                    {
                        fb.all_rects = false;
                        fb.items.push((cmd, bbox));
                        continue;
                    }
                    if let Some(fb) = fill_batch.take() {
                        fb.flush(&mut out, stats);
                    }
                    fill_batch = Some(FillBatch {
                        color,
                        fill_rule,
                        all_rects: false,
                        items: vec![(cmd, bbox)],
                    });
                } else {
                    flush_all(&mut fill_batch, &mut stroke_batch, &mut out, stats);
                    out.push(cmd);
                }
            }

            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style: BorderLineStyle::Solid,
            } if x1.is_finite()
                && y1.is_finite()
                && x2.is_finite()
                && y2.is_finite()
                && stroke.is_finite()
                && stroke.dash_array.is_empty() =>
            {
                if let Some(fb) = fill_batch.take() {
                    fb.flush(&mut out, stats);
                }
                let pad = stroke_ink_pad(stroke);
                let bbox = expand_rect(
                    rect_px(x1.min(*x2), y1.min(*y2), (x2 - x1).abs(), (y2 - y1).abs()),
                    pad,
                );
                let style = stroke.clone();
                let color = *color;
                if let Some(ref mut sb) = stroke_batch
                    && sb.can_accept(&style, color, bbox, max_batch)
                {
                    sb.items.push((cmd, bbox));
                    continue;
                }
                if let Some(sb) = stroke_batch.take() {
                    sb.flush(&mut out, stats);
                }
                stroke_batch = Some(StrokeBatch {
                    style,
                    color,
                    items: vec![(cmd, bbox)],
                });
            }

            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } if path.is_finite() && stroke.is_finite() && stroke.dash_array.is_empty() => {
                if let Some(raw_bb) = path.bounding_box() {
                    if let Some(fb) = fill_batch.take() {
                        fb.flush(&mut out, stats);
                    }
                    let bbox = expand_rect(raw_bb, stroke_ink_pad(stroke));
                    let style = stroke.clone();
                    let color = *color;
                    if let Some(ref mut sb) = stroke_batch
                        && sb.can_accept(&style, color, bbox, max_batch)
                    {
                        sb.items.push((cmd, bbox));
                        continue;
                    }
                    if let Some(sb) = stroke_batch.take() {
                        sb.flush(&mut out, stats);
                    }
                    stroke_batch = Some(StrokeBatch {
                        style,
                        color,
                        items: vec![(cmd, bbox)],
                    });
                } else {
                    flush_all(&mut fill_batch, &mut stroke_batch, &mut out, stats);
                    out.push(cmd);
                }
            }

            _ => {
                flush_all(&mut fill_batch, &mut stroke_batch, &mut out, stats);
                out.push(cmd);
            }
        }
    }

    flush_all(&mut fill_batch, &mut stroke_batch, &mut out, stats);
    out
}

// ============================================================================
// Pass 4: Exact Opaque Occlusion Culling
// ============================================================================

struct OccluderRing {
    rects: Vec<RectPx>,
    capacity: usize,
}

impl OccluderRing {
    fn new(capacity: usize) -> Self {
        Self {
            rects: Vec::with_capacity(capacity),
            capacity,
        }
    }

    fn covers(&self, target: RectPx) -> bool {
        self.rects.iter().any(|&occ| rect_contains(occ, target))
    }

    fn insert(&mut self, rect: RectPx) {
        if self.capacity == 0 || !rect_is_finite(rect) || rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        // Already subsumed by an existing occluder.
        if self.covers(rect) {
            return;
        }
        // Remove any smaller occluders completely subsumed by the new one.
        self.rects
            .retain(|&existing| !rect_contains(rect, existing));
        if self.rects.len() < self.capacity {
            self.rects.push(rect);
            return;
        }
        // Evict the smallest-area occluder if the incoming occluder covers more area.
        let new_area = rect.width * rect.height;
        if let Some((min_idx, min_area)) = self
            .rects
            .iter()
            .enumerate()
            .map(|(i, r)| (i, r.width * r.height))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            && new_area > min_area
        {
            self.rects[min_idx] = rect;
        }
    }
}

fn is_proven_opaque_brush(brush: &PaintBrush) -> bool {
    match brush {
        PaintBrush::Solid(c) => c.a == 255,
        PaintBrush::LinearGradient { stops, .. }
        | PaintBrush::RadialGradient { stops, .. }
        | PaintBrush::ConicalGradient { stops, .. }
        | PaintBrush::SquareGradient { stops, .. } => {
            !stops.is_empty() && stops.iter().all(|s| s.color.a == 255)
        }
        PaintBrush::HatchPattern { bg: Some(c), .. } => c.a == 255,
        PaintBrush::HatchPattern { bg: None, .. } | PaintBrush::ImagePattern { .. } => false,
    }
}

fn is_occludable_command(cmd: &PaintCommand, preserve_searchable_text: bool) -> bool {
    match cmd {
        PaintCommand::FillRect { .. }
        | PaintCommand::StrokeRect { .. }
        | PaintCommand::StrokeLine { .. }
        | PaintCommand::DrawEllipse { .. }
        | PaintCommand::FillPath { .. }
        | PaintCommand::StrokePath { .. }
        | PaintCommand::DrawImage { .. }
        | PaintCommand::DrawInlineImage { .. }
        | PaintCommand::DrawGlyphOutline { .. }
        | PaintCommand::TabLeader { .. } => true,
        PaintCommand::DrawText { .. } => !preserve_searchable_text,
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushClip { .. }
        | PaintCommand::PopClip
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity
        | PaintCommand::TextControlMark { .. }
        | PaintCommand::Annotation(_)
        | PaintCommand::DebugBox { .. } => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn pass4_occlude_list(
    nodes: &mut [LayerNode],
    ctm: Transform2D,
    clip_rect: Option<RectPx>,
    has_non_rect_clip: bool,
    opacity: f32,
    blend_mode: BlendMode,
    preserve_searchable_text: bool,
    occluders: &mut OccluderRing,
    stats: &mut OptimizeStats,
) {
    // Process children in exact reverse paint order (respecting stable z_order).
    let mut order: Vec<usize> = (0..nodes.len()).collect();
    order.sort_by_key(|&idx| (nodes[idx].z_order(), idx));

    for &idx in order.iter().rev() {
        pass4_occlude_node(
            &mut nodes[idx],
            ctm,
            clip_rect,
            has_non_rect_clip,
            opacity,
            blend_mode,
            preserve_searchable_text,
            occluders,
            stats,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn pass4_occlude_node(
    node: &mut LayerNode,
    ctm: Transform2D,
    clip_rect: Option<RectPx>,
    has_non_rect_clip: bool,
    opacity: f32,
    blend_mode: BlendMode,
    preserve_searchable_text: bool,
    occluders: &mut OccluderRing,
    stats: &mut OptimizeStats,
) {
    match node {
        LayerNode::Leaf { commands } => {
            pass4_occlude_leaf(
                commands,
                ctm,
                clip_rect,
                has_non_rect_clip,
                opacity,
                blend_mode,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
        LayerNode::Transform { matrix, child } => {
            let next_ctm = ctm.compose(matrix);
            pass4_occlude_node(
                child,
                next_ctm,
                clip_rect,
                has_non_rect_clip,
                opacity,
                blend_mode,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
        LayerNode::Clip { shape, child } => {
            let (next_clip, next_non_rect) =
                apply_clip_for_occlusion(shape, &ctm, clip_rect, has_non_rect_clip);
            pass4_occlude_node(
                child,
                ctm,
                next_clip,
                next_non_rect,
                opacity,
                blend_mode,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
        LayerNode::Opacity {
            opacity: op,
            blend_mode: bm,
            child,
        } => {
            let next_op = (opacity * *op).clamp(0.0, 1.0);
            let next_bm = if blend_mode == BlendMode::Normal {
                *bm
            } else {
                blend_mode
            };
            pass4_occlude_node(
                child,
                ctm,
                clip_rect,
                has_non_rect_clip,
                next_op,
                next_bm,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
        LayerNode::IsolationGroup {
            opacity: op,
            blend_mode: bm,
            children,
            ..
        } => {
            let next_op = (opacity * *op).clamp(0.0, 1.0);
            let next_bm = if blend_mode == BlendMode::Normal {
                *bm
            } else {
                blend_mode
            };
            pass4_occlude_list(
                children,
                ctm,
                clip_rect,
                has_non_rect_clip,
                next_op,
                next_bm,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
        LayerNode::Group {
            transform,
            clip,
            opacity: op,
            blend_mode: bm,
            children,
            ..
        } => {
            let next_ctm = match transform {
                Some(m) => ctm.compose(m),
                None => ctm,
            };
            let (next_clip, next_non_rect) = match clip {
                Some(shape) => {
                    apply_clip_for_occlusion(shape, &next_ctm, clip_rect, has_non_rect_clip)
                }
                None => (clip_rect, has_non_rect_clip),
            };
            let next_op = (opacity * *op).clamp(0.0, 1.0);
            let next_bm = if blend_mode == BlendMode::Normal {
                *bm
            } else {
                blend_mode
            };
            pass4_occlude_list(
                children,
                next_ctm,
                next_clip,
                next_non_rect,
                next_op,
                next_bm,
                preserve_searchable_text,
                occluders,
                stats,
            );
        }
    }
}

fn apply_clip_for_occlusion(
    shape: &ClipShape,
    ctm: &Transform2D,
    clip_rect: Option<RectPx>,
    has_non_rect_clip: bool,
) -> (Option<RectPx>, bool) {
    match shape {
        ClipShape::Rect(r) if is_axis_aligned_transform(ctm) && rect_is_finite(*r) => {
            let world_r = ctm.transform_rect(*r);
            let inter = match clip_rect {
                Some(prev) => rect_intersection(prev, world_r),
                None => Some(world_r),
            };
            (inter, has_non_rect_clip)
        }
        _ => (clip_rect, true),
    }
}

#[derive(Clone, Copy)]
struct CmdGraphicsState {
    ctm: Transform2D,
    clip_rect: Option<RectPx>,
    has_non_rect_clip: bool,
    opacity: f32,
    blend_mode: BlendMode,
}

#[allow(clippy::too_many_arguments)]
fn pass4_occlude_leaf(
    commands: &mut Vec<PaintCommand>,
    initial_ctm: Transform2D,
    initial_clip: Option<RectPx>,
    initial_non_rect_clip: bool,
    initial_opacity: f32,
    initial_blend_mode: BlendMode,
    preserve_searchable_text: bool,
    occluders: &mut OccluderRing,
    stats: &mut OptimizeStats,
) {
    if commands.is_empty() {
        return;
    }

    // Forward pass: snapshot the active graphics state at each command index so the reverse
    // occlusion pass evaluates exact world bounds and exact clip/opacity eligibility.
    let mut states = Vec::with_capacity(commands.len());
    let mut ctm = initial_ctm;
    let mut ctm_stack: Vec<Transform2D> = Vec::new();
    let mut clip_rect = initial_clip;
    let mut has_non_rect_clip = initial_non_rect_clip;
    let mut clip_stack: Vec<(Option<RectPx>, bool)> = Vec::new();
    let mut opacity = initial_opacity;
    let mut blend_mode = initial_blend_mode;
    let mut op_stack: Vec<(f32, BlendMode)> = Vec::new();

    for cmd in commands.iter() {
        states.push(CmdGraphicsState {
            ctm,
            clip_rect,
            has_non_rect_clip,
            opacity,
            blend_mode,
        });
        match cmd {
            PaintCommand::Save => ctm_stack.push(ctm),
            PaintCommand::Restore => {
                if let Some(prev) = ctm_stack.pop() {
                    ctm = prev;
                }
            }
            PaintCommand::ConcatTransform(m) => {
                ctm = ctm.compose(m);
            }
            PaintCommand::PushClip { shape } => {
                clip_stack.push((clip_rect, has_non_rect_clip));
                let (next_c, next_nr) =
                    apply_clip_for_occlusion(shape, &ctm, clip_rect, has_non_rect_clip);
                clip_rect = next_c;
                has_non_rect_clip = next_nr;
            }
            PaintCommand::PopClip => {
                if let Some((prev_c, prev_nr)) = clip_stack.pop() {
                    clip_rect = prev_c;
                    has_non_rect_clip = prev_nr;
                }
            }
            PaintCommand::PushOpacity {
                opacity: op,
                blend_mode: bm,
                ..
            } => {
                op_stack.push((opacity, blend_mode));
                opacity = (opacity * *op).clamp(0.0, 1.0);
                if blend_mode == BlendMode::Normal {
                    blend_mode = *bm;
                }
            }
            PaintCommand::PopOpacity => {
                if let Some((prev_op, prev_bm)) = op_stack.pop() {
                    opacity = prev_op;
                    blend_mode = prev_bm;
                }
            }
            _ => {}
        }
    }

    // Reverse pass (front-to-back): cull commands strictly covered by a later opaque occluder,
    // and register new proven opaque axis-aligned occluders.
    let mut keep = vec![true; commands.len()];
    for i in (0..commands.len()).rev() {
        let cmd = &commands[i];
        let st = states[i];

        if is_occludable_command(cmd, preserve_searchable_text)
            && let CommandInkBounds::Rect(aabb) = command_proven_ink_aabb(cmd, &st.ctm)
            && occluders.covers(aabb)
        {
            keep[i] = false;
            stats.culled_by_occlusion += 1;
            continue;
        }

        // Register proven opaque axis-aligned occluder if eligible.
        if (st.opacity - 1.0).abs() <= OPACITY_EPS
            && st.blend_mode == BlendMode::Normal
            && !st.has_non_rect_clip
            && is_axis_aligned_transform(&st.ctm)
            && let PaintCommand::FillRect { rect, brush } = cmd
            && rect_is_finite(*rect)
            && rect.width > 0.0
            && rect.height > 0.0
            && is_proven_opaque_brush(brush)
        {
            let world_r = st.ctm.transform_rect(*rect);
            let effective_occ = match st.clip_rect {
                Some(c) => rect_intersection(world_r, c),
                None => Some(world_r),
            };
            if let Some(occ) = effective_occ {
                occluders.insert(occ);
            }
        }
    }

    if keep.iter().any(|&k| !k) {
        let filtered: Vec<PaintCommand> = std::mem::take(commands)
            .into_iter()
            .zip(keep)
            .filter_map(|(c, k)| k.then_some(c))
            .collect();
        *commands = pass1_clean_leaf_commands(filtered, stats);
    }
}

fn prune_empty_nodes(nodes: Vec<LayerNode>) -> Vec<LayerNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            LayerNode::Leaf { commands } => {
                if !commands.is_empty() {
                    out.push(LayerNode::Leaf { commands });
                }
            }
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                metadata,
                children,
            } => {
                let kept = prune_empty_nodes(children);
                if !kept.is_empty() {
                    out.push(LayerNode::Group {
                        transform,
                        clip,
                        opacity,
                        blend_mode,
                        isolation,
                        metadata,
                        children: kept,
                    });
                }
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                metadata,
                children,
            } => {
                let kept = prune_empty_nodes(children);
                if !kept.is_empty() {
                    out.push(LayerNode::IsolationGroup {
                        opacity,
                        blend_mode,
                        metadata,
                        children: kept,
                    });
                }
            }
            LayerNode::Transform { matrix, child } => {
                let mut kept = prune_empty_nodes(vec![*child]);
                if let Some(c) = kept.pop() {
                    out.push(LayerNode::Transform {
                        matrix,
                        child: Box::new(c),
                    });
                }
            }
            LayerNode::Clip { shape, child } => {
                let mut kept = prune_empty_nodes(vec![*child]);
                if let Some(c) = kept.pop() {
                    out.push(LayerNode::Clip {
                        shape,
                        child: Box::new(c),
                    });
                }
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                let mut kept = prune_empty_nodes(vec![*child]);
                if let Some(c) = kept.pop() {
                    out.push(LayerNode::Opacity {
                        opacity,
                        blend_mode,
                        child: Box::new(c),
                    });
                }
            }
        }
    }
    out
}

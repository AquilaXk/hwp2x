//! Hierarchical clip-stack compiler, redundant axis-aligned clip collapser, transform-aware
//! off-page culler, and compositor telemetry (`CompositorStats`).
//!
//! Compiles nested viewport / page-margin / column / table-cell / shape clip scopes and raw
//! [`PaintCommand`] streams into balanced `PushClip`/`PopClip` sequences inside a Paint IR v2
//! [`SceneLayerTree`].
//!
//! Key invariants guaranteed on every emitted [`LayerNode`]:
//! - Balanced `PushClip`/`PopClip`, `Save`/`Restore`, and `PushOpacity`/`PopOpacity` stacks
//!   (stray pops are dropped and unclosed pushes are auto-closed and recorded in telemetry).
//! - Consecutive nested axis-aligned `ClipShape::Rect` scopes collapse into a single exact
//!   rectangle intersection, eliminating redundant clip state transitions.
//! - Subtrees whose effective clip intersection collapses to zero area are pruned completely.
//! - Drawable commands whose world-space bounding boxes lie completely outside the active clip
//!   or page bounds are culled prior to emission.

use crate::paint::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintCommand, SceneLayerTree, Transform2D,
};
use crate::renderer::layout_v2::compositor::{
    CompositionPlane, plane_base_z, rect_bottom, rect_contains_rect, rect_intersect,
    rect_intersects, rect_is_empty, rect_is_valid, rect_outset, rect_px, rect_right, rect_union,
    sanitize_rect,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Semantic classification of a hierarchical clip scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClipScopeKind {
    Viewport,
    PageMargin,
    Column(usize),
    TableCell { row: u32, col: u32 },
    Shape(u64),
    BorderFill,
    Watermark,
    Custom(String),
}

/// Named clipping region attached to a batch of commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipScope {
    pub kind: ClipScopeKind,
    pub shape: ClipShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl ClipScope {
    pub fn rect(kind: ClipScopeKind, rect: RectPx) -> Self {
        Self {
            kind,
            shape: ClipShape::Rect(sanitize_rect(rect)),
            id: None,
        }
    }

    pub fn rounded_rect(kind: ClipScopeKind, rect: RectPx, rx: f64, ry: f64) -> Self {
        Self {
            kind,
            shape: ClipShape::RoundedRect {
                rect: sanitize_rect(rect),
                rx: if rx.is_finite() && rx >= 0.0 { rx } else { 0.0 },
                ry: if ry.is_finite() && ry >= 0.0 { ry } else { 0.0 },
            },
            id: None,
        }
    }

    pub fn shape(kind: ClipScopeKind, shape: ClipShape) -> Self {
        Self {
            kind,
            shape,
            id: None,
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }
}

/// Configuration controlling clip collapsing, off-page culling, and maximum nesting depth.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipPipelineConfig {
    pub page_bounds: RectPx,
    pub collapse_axis_aligned: bool,
    pub cull_offpage_commands: bool,
    pub cull_empty_clip_subtrees: bool,
    pub clip_epsilon_px: f64,
    pub max_clip_depth: usize,
}

impl ClipPipelineConfig {
    pub fn for_page(width_px: f64, height_px: f64) -> Self {
        Self {
            page_bounds: rect_px(0.0, 0.0, width_px.max(0.0), height_px.max(0.0)),
            collapse_axis_aligned: true,
            cull_offpage_commands: true,
            cull_empty_clip_subtrees: true,
            clip_epsilon_px: 1e-6,
            max_clip_depth: 32,
        }
    }
}

impl Default for ClipPipelineConfig {
    fn default() -> Self {
        Self::for_page(793.7, 1122.5)
    }
}

/// Aggregate telemetry produced by the page compositor and clip pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompositorStats {
    pub total_planes_evaluated: usize,
    pub visible_planes: usize,
    pub hidden_planes: usize,
    pub input_commands: usize,
    pub emitted_commands: usize,
    pub offpage_culled_commands: usize,
    pub empty_clip_culled_commands: usize,
    pub occluder_culled_items: usize,
    pub clips_requested: usize,
    pub clips_emitted: usize,
    pub clips_collapsed: usize,
    pub redundant_clips_elided: usize,
    pub max_clip_depth_seen: usize,
    pub unbalanced_clips_repaired: usize,
    pub nodes_emitted: usize,
}

impl CompositorStats {
    /// Accumulate another [`CompositorStats`] snapshot into `self`.
    pub fn merge(&mut self, other: &Self) {
        self.total_planes_evaluated += other.total_planes_evaluated;
        self.visible_planes += other.visible_planes;
        self.hidden_planes += other.hidden_planes;
        self.input_commands += other.input_commands;
        self.emitted_commands += other.emitted_commands;
        self.offpage_culled_commands += other.offpage_culled_commands;
        self.empty_clip_culled_commands += other.empty_clip_culled_commands;
        self.occluder_culled_items += other.occluder_culled_items;
        self.clips_requested += other.clips_requested;
        self.clips_emitted += other.clips_emitted;
        self.clips_collapsed += other.clips_collapsed;
        self.redundant_clips_elided += other.redundant_clips_elided;
        if other.max_clip_depth_seen > self.max_clip_depth_seen {
            self.max_clip_depth_seen = other.max_clip_depth_seen;
        }
        self.unbalanced_clips_repaired += other.unbalanced_clips_repaired;
        self.nodes_emitted += other.nodes_emitted;
    }

    /// Fraction of input commands eliminated by off-page or empty-clip culling (`0.0..=1.0`).
    pub fn cull_ratio(&self) -> f64 {
        if self.input_commands == 0 {
            return 0.0;
        }
        let culled = self.offpage_culled_commands + self.empty_clip_culled_commands;
        (culled as f64 / self.input_commands as f64).clamp(0.0, 1.0)
    }

    /// Fraction of requested clips avoided via intersection collapse or redundant elision.
    pub fn clip_collapse_ratio(&self) -> f64 {
        if self.clips_requested == 0 {
            return 0.0;
        }
        let saved = self.clips_collapsed + self.redundant_clips_elided;
        (saved as f64 / self.clips_requested as f64).clamp(0.0, 1.0)
    }
}

/// Target plane and group metadata descriptor for [`ClipStackCompiler::emit_into_scene_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct SceneEmitTarget {
    pub plane: CompositionPlane,
    pub sub_z: i32,
    pub metadata: GroupMetadata,
    pub transform: Option<Transform2D>,
    pub opacity: f32,
    pub blend_mode: BlendMode,
    pub isolated: bool,
}

impl SceneEmitTarget {
    pub fn new(plane: CompositionPlane, sub_z: i32) -> Self {
        let metadata = GroupMetadata {
            role: plane.semantic_role(),
            z_order: plane_base_z(plane).saturating_add(sub_z),
            ..GroupMetadata::default()
        };
        Self {
            plane,
            sub_z,
            metadata,
            transform: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolated: false,
        }
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.metadata.label = Some(label.into());
        self
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.metadata.id = Some(id.into());
        self
    }

    pub fn with_editor_only(mut self, editor_only: bool) -> Self {
        self.metadata.editor_only = editor_only;
        self
    }
}

/// Result of verifying graphics/clip/opacity stack balance on a flat command slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackBalanceReport {
    pub final_save_depth: i32,
    pub final_clip_depth: i32,
    pub final_opacity_depth: i32,
    pub min_save_depth: i32,
    pub min_clip_depth: i32,
    pub min_opacity_depth: i32,
    pub max_clip_depth: i32,
    pub total_push_clips: usize,
    pub total_pop_clips: usize,
}

impl StackBalanceReport {
    pub const fn is_balanced(&self) -> bool {
        self.final_save_depth == 0
            && self.final_clip_depth == 0
            && self.final_opacity_depth == 0
            && self.min_save_depth >= 0
            && self.min_clip_depth >= 0
            && self.min_opacity_depth >= 0
    }
}

/// Verify `Save`/`Restore`, `PushClip`/`PopClip`, and `PushOpacity`/`PopOpacity` balance.
pub fn verify_command_stream_balance(commands: &[PaintCommand]) -> StackBalanceReport {
    let mut rep = StackBalanceReport::default();
    for cmd in commands {
        match cmd {
            PaintCommand::Save => rep.final_save_depth += 1,
            PaintCommand::Restore => {
                rep.final_save_depth -= 1;
                if rep.final_save_depth < rep.min_save_depth {
                    rep.min_save_depth = rep.final_save_depth;
                }
            }
            PaintCommand::PushClip { .. } => {
                rep.final_clip_depth += 1;
                rep.total_push_clips += 1;
                if rep.final_clip_depth > rep.max_clip_depth {
                    rep.max_clip_depth = rep.final_clip_depth;
                }
            }
            PaintCommand::PopClip => {
                rep.final_clip_depth -= 1;
                rep.total_pop_clips += 1;
                if rep.final_clip_depth < rep.min_clip_depth {
                    rep.min_clip_depth = rep.final_clip_depth;
                }
            }
            PaintCommand::PushOpacity { .. } => rep.final_opacity_depth += 1,
            PaintCommand::PopOpacity => {
                rep.final_opacity_depth -= 1;
                if rep.final_opacity_depth < rep.min_opacity_depth {
                    rep.min_opacity_depth = rep.final_opacity_depth;
                }
            }
            _ => {}
        }
    }
    rep
}

/// Internal clip frame tracked during streaming compilation.
#[derive(Debug, Clone)]
struct ActiveClipFrame {
    effective_aabb: RectPx,
    is_empty: bool,
    emitted_push: bool,
    emitted_index: Option<usize>,
    is_rect: bool,
}

/// Hierarchical clip-stack compiler emitting balanced, collapsed, culled Paint IR v2 streams.
#[derive(Debug, Clone)]
pub struct ClipStackCompiler {
    config: ClipPipelineConfig,
    stats: CompositorStats,
}

impl ClipStackCompiler {
    pub fn new(config: ClipPipelineConfig) -> Self {
        Self {
            config,
            stats: CompositorStats::default(),
        }
    }

    pub fn config(&self) -> &ClipPipelineConfig {
        &self.config
    }

    pub fn stats(&self) -> CompositorStats {
        self.stats
    }

    pub fn take_stats(&mut self) -> CompositorStats {
        std::mem::take(&mut self.stats)
    }

    /// Collapse a sequence of outer [`ClipScope`]s (e.g. Viewport -> PageMargin -> Column -> Cell)
    /// into a minimal sequence of [`ClipShape`]s, returning `None` if their intersection is empty.
    pub fn collapse_clip_scopes(&mut self, scopes: &[ClipScope]) -> Option<Vec<ClipShape>> {
        if scopes.is_empty() {
            return Some(Vec::new());
        }

        self.stats.clips_requested += scopes.len();
        if !self.config.collapse_axis_aligned {
            return Some(scopes.iter().map(|s| s.shape.clone()).collect());
        }

        let eps = self.config.clip_epsilon_px.max(0.0);
        let mut collapsed: Vec<ClipShape> = Vec::with_capacity(scopes.len());
        let mut active_rect_bound: Option<RectPx> = None;

        for scope in scopes {
            match &scope.shape {
                ClipShape::Rect(raw_r) => {
                    let r = sanitize_rect(*raw_r);
                    if rect_is_empty(r) && self.config.cull_empty_clip_subtrees {
                        return None;
                    }
                    if let Some(prev_rect) = active_rect_bound {
                        // If new rect completely contains existing active rect, elide it cleanly.
                        if rect_contains_rect(r, prev_rect, eps) {
                            self.stats.redundant_clips_elided += 1;
                            continue;
                        }
                        match rect_intersect(prev_rect, r) {
                            Some(inter) => {
                                active_rect_bound = Some(inter);
                                // If the top of `collapsed` is a `Rect`, replace it in-place.
                                if let Some(ClipShape::Rect(top)) = collapsed.last_mut() {
                                    *top = inter;
                                    self.stats.clips_collapsed += 1;
                                } else {
                                    collapsed.push(ClipShape::Rect(inter));
                                }
                            }
                            None => {
                                if self.config.cull_empty_clip_subtrees {
                                    return None;
                                }
                                let empty = rect_px(prev_rect.x, prev_rect.y, 0.0, 0.0);
                                active_rect_bound = Some(empty);
                                if let Some(ClipShape::Rect(top)) = collapsed.last_mut() {
                                    *top = empty;
                                    self.stats.clips_collapsed += 1;
                                } else {
                                    collapsed.push(ClipShape::Rect(empty));
                                }
                            }
                        }
                    } else {
                        active_rect_bound = Some(r);
                        collapsed.push(ClipShape::Rect(r));
                    }
                }
                ClipShape::RoundedRect { rect, rx, ry } => {
                    let r = sanitize_rect(*rect);
                    if let Some(prev_rect) = active_rect_bound
                        && rect_intersect(prev_rect, r).is_none()
                        && self.config.cull_empty_clip_subtrees
                    {
                        return None;
                    }
                    if let Some(prev_rect) = active_rect_bound {
                        active_rect_bound = rect_intersect(prev_rect, r);
                    } else {
                        active_rect_bound = Some(r);
                    }
                    collapsed.push(ClipShape::RoundedRect {
                        rect: r,
                        rx: rx.max(0.0),
                        ry: ry.max(0.0),
                    });
                }
                ClipShape::VectorPath { path, fill_rule } => {
                    if let Some(bbox) = path.bounding_box() {
                        if let Some(prev_rect) = active_rect_bound
                            && rect_intersect(prev_rect, bbox).is_none()
                            && self.config.cull_empty_clip_subtrees
                        {
                            return None;
                        }
                        if let Some(prev_rect) = active_rect_bound {
                            active_rect_bound = rect_intersect(prev_rect, bbox);
                        } else {
                            active_rect_bound = Some(bbox);
                        }
                    }
                    collapsed.push(ClipShape::VectorPath {
                        path: path.clone(),
                        fill_rule: *fill_rule,
                    });
                }
            }
        }

        Some(collapsed)
    }

    /// Compile `clip_scopes` + `commands` into a balanced, collapsed, off-page-culled flat
    /// [`PaintCommand`] stream.
    pub fn compile_stream(
        &mut self,
        clip_scopes: &[ClipScope],
        commands: &[PaintCommand],
    ) -> Vec<PaintCommand> {
        let initial_drawable = count_drawable_commands(commands);
        self.stats.input_commands += commands.len();

        let Some(outer_clips) = self.collapse_clip_scopes(clip_scopes) else {
            self.stats.empty_clip_culled_commands += initial_drawable;
            return Vec::new();
        };

        // Determine initial effective clip AABB from outer scopes intersected with page bounds.
        let page_rect = sanitize_rect(self.config.page_bounds);
        let eps = self.config.clip_epsilon_px.max(0.0);

        let mut out: Vec<PaintCommand> = Vec::with_capacity(commands.len() + outer_clips.len() * 2);
        let mut clip_stack: Vec<ActiveClipFrame> = Vec::new();
        let mut transform_stack: Vec<Transform2D> = vec![Transform2D::identity()];
        let mut save_depth: usize = 0;
        let mut opacity_depth: usize = 0;

        // Push collapsed outer clip shapes onto the active stack.
        for shape in &outer_clips {
            let current_aabb = clip_stack.last().map_or(page_rect, |f| f.effective_aabb);
            let current_empty = clip_stack.last().is_some_and(|f| f.is_empty);
            let shape_bbox = shape.bounding_box().unwrap_or(page_rect);
            let (next_aabb, next_empty) = if current_empty {
                (rect_px(current_aabb.x, current_aabb.y, 0.0, 0.0), true)
            } else if let Some(inter) = rect_intersect(current_aabb, shape_bbox) {
                (inter, false)
            } else {
                (rect_px(current_aabb.x, current_aabb.y, 0.0, 0.0), true)
            };

            if next_empty && self.config.cull_empty_clip_subtrees {
                self.stats.empty_clip_culled_commands += initial_drawable;
                return Vec::new();
            }

            let emitted_index = out.len();
            out.push(PaintCommand::PushClip {
                shape: shape.clone(),
            });
            self.stats.clips_emitted += 1;

            clip_stack.push(ActiveClipFrame {
                effective_aabb: next_aabb,
                is_empty: next_empty,
                emitted_push: true,
                emitted_index: Some(emitted_index),
                is_rect: matches!(shape, ClipShape::Rect(_)),
            });
            if clip_stack.len() > self.stats.max_clip_depth_seen {
                self.stats.max_clip_depth_seen = clip_stack.len();
            }
        }

        // Stream inner commands with inline nested rect clip collapsing, transform tracking,
        // off-page / empty-clip culling, and stack balancing.
        let outer_clip_count = clip_stack.len();

        for (cmd_idx, cmd) in commands.iter().enumerate() {
            let cur_transform = *transform_stack.last().unwrap_or(&Transform2D::identity());
            let cur_empty = clip_stack.last().is_some_and(|f| f.is_empty);

            match cmd {
                PaintCommand::Save => {
                    save_depth += 1;
                    transform_stack.push(cur_transform);
                    out.push(PaintCommand::Save);
                }
                PaintCommand::Restore => {
                    if save_depth == 0 {
                        self.stats.unbalanced_clips_repaired += 1;
                        continue;
                    }
                    save_depth -= 1;
                    if transform_stack.len() > 1 {
                        transform_stack.pop();
                    }
                    out.push(PaintCommand::Restore);
                }
                PaintCommand::ConcatTransform(m) => {
                    if m.is_finite() {
                        if let Some(top) = transform_stack.last_mut() {
                            *top = top.compose(m);
                        }
                        if !m.is_identity() {
                            out.push(PaintCommand::ConcatTransform(*m));
                        }
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    isolated,
                } => {
                    opacity_depth += 1;
                    let safe_op = if opacity.is_finite() {
                        opacity.clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    out.push(PaintCommand::PushOpacity {
                        opacity: safe_op,
                        blend_mode: *blend_mode,
                        isolated: *isolated,
                    });
                }
                PaintCommand::PopOpacity => {
                    if opacity_depth == 0 {
                        self.stats.unbalanced_clips_repaired += 1;
                        continue;
                    }
                    opacity_depth -= 1;
                    out.push(PaintCommand::PopOpacity);
                }
                PaintCommand::PushClip { shape } => {
                    self.stats.clips_requested += 1;
                    if clip_stack.len() >= self.config.max_clip_depth {
                        // Guard against pathological nesting while preserving balance on PopClip.
                        let top_aabb = clip_stack.last().map_or(page_rect, |f| f.effective_aabb);
                        clip_stack.push(ActiveClipFrame {
                            effective_aabb: top_aabb,
                            is_empty: cur_empty,
                            emitted_push: false,
                            emitted_index: None,
                            is_rect: false,
                        });
                        self.stats.redundant_clips_elided += 1;
                        continue;
                    }

                    let current_aabb = clip_stack.last().map_or(page_rect, |f| f.effective_aabb);

                    let transformed_bbox = shape
                        .bounding_box()
                        .map(|r| cur_transform.transform_rect(sanitize_rect(r)))
                        .unwrap_or(page_rect);

                    let (next_aabb, next_empty) = if cur_empty {
                        (rect_px(current_aabb.x, current_aabb.y, 0.0, 0.0), true)
                    } else if let Some(inter) = rect_intersect(current_aabb, transformed_bbox) {
                        (inter, false)
                    } else {
                        (rect_px(current_aabb.x, current_aabb.y, 0.0, 0.0), true)
                    };

                    let is_identity_xform = cur_transform.is_identity();
                    let is_rect_shape = matches!(shape, ClipShape::Rect(_));

                    // Case 1: Empty clip intersection -> don't emit PushClip; cull subtree.
                    if next_empty && self.config.cull_empty_clip_subtrees {
                        clip_stack.push(ActiveClipFrame {
                            effective_aabb: next_aabb,
                            is_empty: true,
                            emitted_push: false,
                            emitted_index: None,
                            is_rect: is_rect_shape,
                        });
                        continue;
                    }

                    // Case 2: Redundant axis-aligned rect clip that contains active AABB -> elide!
                    if self.config.collapse_axis_aligned
                        && is_identity_xform
                        && let ClipShape::Rect(r) = shape
                        && !clip_stack.is_empty()
                        && rect_contains_rect(sanitize_rect(*r), current_aabb, eps)
                    {
                        self.stats.redundant_clips_elided += 1;
                        clip_stack.push(ActiveClipFrame {
                            effective_aabb: current_aabb,
                            is_empty: false,
                            emitted_push: false,
                            emitted_index: None,
                            is_rect: true,
                        });
                        continue;
                    }

                    // Case 3: Immediately consecutive axis-aligned rect PushClip sharing the exact
                    // same closing lifetime as its parent -> collapse parent PushClip in-place!
                    if self.config.collapse_axis_aligned
                        && is_identity_xform
                        && is_rect_shape
                        && let Some(parent) = clip_stack.last()
                        && parent.emitted_push
                        && parent.is_rect
                        && parent.emitted_index.is_some_and(|idx| idx + 1 == out.len())
                        && let Some(idx) = parent.emitted_index
                        && child_shares_parent_clip_lifetime(
                            commands,
                            cmd_idx,
                            clip_stack.len() == outer_clip_count,
                        )
                    {
                        out[idx] = PaintCommand::PushClip {
                            shape: ClipShape::Rect(next_aabb),
                        };
                        self.stats.clips_collapsed += 1;
                        clip_stack.push(ActiveClipFrame {
                            effective_aabb: next_aabb,
                            is_empty: false,
                            emitted_push: false,
                            emitted_index: None,
                            is_rect: true,
                        });
                        continue;
                    }

                    // Standard emit (use tightened intersected rect when axis-aligned & identity).
                    let emitted_index = out.len();
                    let emitted_shape =
                        if is_rect_shape && is_identity_xform && !clip_stack.is_empty() {
                            ClipShape::Rect(next_aabb)
                        } else {
                            sanitize_clip_shape(shape)
                        };
                    out.push(PaintCommand::PushClip {
                        shape: emitted_shape,
                    });
                    self.stats.clips_emitted += 1;
                    clip_stack.push(ActiveClipFrame {
                        effective_aabb: next_aabb,
                        is_empty: next_empty,
                        emitted_push: true,
                        emitted_index: Some(emitted_index),
                        is_rect: is_rect_shape && is_identity_xform,
                    });
                    if clip_stack.len() > self.stats.max_clip_depth_seen {
                        self.stats.max_clip_depth_seen = clip_stack.len();
                    }
                }
                PaintCommand::PopClip => {
                    if clip_stack.len() <= outer_clip_count {
                        // Stray PopClip trying to close beyond inner commands.
                        self.stats.unbalanced_clips_repaired += 1;
                        continue;
                    }
                    if let Some(frame) = clip_stack.pop()
                        && frame.emitted_push
                    {
                        out.push(PaintCommand::PopClip);
                    }
                }
                drawable => {
                    if cur_empty && self.config.cull_empty_clip_subtrees {
                        self.stats.empty_clip_culled_commands += 1;
                        continue;
                    }

                    if self.config.cull_offpage_commands
                        && let Some(local_bbox) = command_bounding_box(drawable)
                    {
                        let world_bbox = cur_transform.transform_rect(local_bbox);
                        let active_bounds =
                            clip_stack.last().map_or(page_rect, |f| f.effective_aabb);
                        let visible_in_page = rect_intersects(world_bbox, page_rect, eps);
                        let visible_in_clip = rect_intersects(world_bbox, active_bounds, eps);
                        if !visible_in_page || !visible_in_clip {
                            self.stats.offpage_culled_commands += 1;
                            continue;
                        }
                    }

                    out.push(drawable.clone());
                }
            }
        }

        // Repair any unclosed inner opacity, clip, or save frames before closing outer scopes.
        while opacity_depth > 0 {
            opacity_depth -= 1;
            self.stats.unbalanced_clips_repaired += 1;
            out.push(PaintCommand::PopOpacity);
        }
        while clip_stack.len() > outer_clip_count {
            self.stats.unbalanced_clips_repaired += 1;
            if let Some(frame) = clip_stack.pop()
                && frame.emitted_push
            {
                out.push(PaintCommand::PopClip);
            }
        }
        while save_depth > 0 {
            save_depth -= 1;
            self.stats.unbalanced_clips_repaired += 1;
            out.push(PaintCommand::Restore);
        }

        // Close outer scopes in reverse LIFO order.
        while let Some(frame) = clip_stack.pop() {
            if frame.emitted_push {
                out.push(PaintCommand::PopClip);
            }
        }

        // Strip empty PushClip/PopClip, Save/Restore, PushOpacity/PopOpacity pairs left behind
        // when every inner command was culled.
        prune_empty_state_pairs(&mut out);

        self.stats.emitted_commands += out.len();
        out
    }

    /// Compile `clip_scopes` + `commands` and emit a structured [`LayerNode`] into `tree` on the
    /// target [`CompositionPlane`] with guaranteed canonical ordering and stack balance.
    pub fn emit_into_scene_tree(
        &mut self,
        tree: &mut SceneLayerTree,
        target: SceneEmitTarget,
        clip_scopes: &[ClipScope],
        commands: &[PaintCommand],
    ) -> usize {
        let compiled = self.compile_stream(clip_scopes, commands);
        if compiled.is_empty() {
            return 0;
        }
        let emitted_len = compiled.len();
        let leaf = LayerNode::leaf(compiled);

        let safe_opacity = if target.opacity.is_finite() {
            target.opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let needs_isolation = target.isolated
            || (safe_opacity < 1.0 - 1e-6 && emitted_len > 1)
            || target.blend_mode != BlendMode::Normal;

        let node = LayerNode::Group {
            transform: target
                .transform
                .filter(|m| m.is_finite() && !m.is_identity()),
            clip: None,
            opacity: safe_opacity,
            blend_mode: target.blend_mode,
            isolation: needs_isolation,
            metadata: Some(target.metadata),
            children: vec![leaf],
        };

        tree.push_node(target.plane.to_paint_plane(), node);
        self.stats.nodes_emitted += 1;
        emitted_len
    }
}

/// Remove empty `PushClip`/`PopClip`, `Save`/`Restore`, `PushOpacity`/`PopOpacity`, and
/// `Save`/`ConcatTransform`/`Restore` sequences that wrap zero drawable commands.
pub fn prune_empty_state_pairs(commands: &mut Vec<PaintCommand>) {
    loop {
        let mut changed = false;
        let mut out = Vec::with_capacity(commands.len());
        let mut i = 0;
        while i < commands.len() {
            if i + 1 < commands.len() {
                let is_empty_pair = matches!(
                    (&commands[i], &commands[i + 1]),
                    (PaintCommand::PushClip { .. }, PaintCommand::PopClip)
                        | (PaintCommand::Save, PaintCommand::Restore)
                        | (PaintCommand::PushOpacity { .. }, PaintCommand::PopOpacity)
                );
                if is_empty_pair {
                    i += 2;
                    changed = true;
                    continue;
                }
            }
            if i + 2 < commands.len()
                && matches!(
                    (&commands[i], &commands[i + 1], &commands[i + 2]),
                    (
                        PaintCommand::Save,
                        PaintCommand::ConcatTransform(_),
                        PaintCommand::Restore
                    )
                )
            {
                i += 3;
                changed = true;
                continue;
            }
            out.push(commands[i].clone());
            i += 1;
        }
        *commands = out;
        if !changed {
            break;
        }
    }
}

/// Compute a conservative axis-aligned local bounding box for any drawable [`PaintCommand`].
/// Returns `None` for pure state-stack commands (`Save`, `Restore`, `PushClip`, etc.).
pub fn command_bounding_box(cmd: &PaintCommand) -> Option<RectPx> {
    match cmd {
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushClip { .. }
        | PaintCommand::PopClip
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity => None,
        PaintCommand::FillRect { rect, .. }
        | PaintCommand::DrawImage { rect, .. }
        | PaintCommand::DrawInlineImage { rect, .. }
        | PaintCommand::TextControlMark { rect, .. }
        | PaintCommand::DebugBox { rect, .. } => Some(sanitize_rect(*rect)),
        PaintCommand::Annotation(link) => Some(sanitize_rect(link.rect)),
        PaintCommand::StrokeRect { rect, stroke, .. } => {
            let pad = stroke.width.abs() * 0.5 + 0.5;
            Some(rect_outset(sanitize_rect(*rect), pad, pad, pad, pad))
        }
        PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
            ..
        } => {
            let min_x = x1.min(*x2);
            let min_y = y1.min(*y2);
            let max_x = x1.max(*x2);
            let max_y = y1.max(*y2);
            let pad = stroke.width.abs() * 0.5 + 1.0;
            Some(rect_px(
                min_x - pad,
                min_y - pad,
                (max_x - min_x) + pad * 2.0,
                (max_y - min_y) + pad * 2.0,
            ))
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            stroke,
            ..
        } => {
            let pad = stroke
                .as_ref()
                .map_or(0.0, |(st, _)| st.width.abs() * 0.5 + 0.5);
            let rx_p = rx.abs() + pad;
            let ry_p = ry.abs() + pad;
            Some(rect_px(cx - rx_p, cy - ry_p, rx_p * 2.0, ry_p * 2.0))
        }
        PaintCommand::FillPath { path, .. } => path.bounding_box().map(sanitize_rect),
        PaintCommand::StrokePath { path, stroke, .. } => path.bounding_box().map(|r| {
            let pad = stroke.width.abs() * 0.5 + 1.0;
            rect_outset(sanitize_rect(r), pad, pad, pad, pad)
        }),
        PaintCommand::DrawText {
            x,
            y,
            font_size_px,
            width_px,
            decorations,
            ..
        } => {
            let fs = font_size_px.abs().max(1.0);
            let w = width_px.abs().max(fs * 0.6);
            let base = rect_px(*x, *y - fs * 1.15, w, fs * 1.6);
            if let Some(rot) = decorations.rotated {
                let rad = rot.angle_deg.to_radians();
                let m = Transform2D::rotate_around(rad, rot.pivot_x, rot.pivot_y);
                Some(m.transform_rect(base))
            } else {
                Some(base)
            }
        }
        PaintCommand::DrawGlyphOutline {
            x, y, path, stroke, ..
        } => {
            let pad = stroke
                .as_ref()
                .map_or(0.5, |(st, _)| st.width.abs() * 0.5 + 0.5);
            let pt_rect = rect_px(*x - pad, *y - pad, pad * 2.0, pad * 2.0);
            if let Some(pb) = path.bounding_box() {
                let shifted = rect_px(pb.x + *x, pb.y + *y, pb.width, pb.height);
                let combined = rect_union(rect_union(pb, shifted), pt_rect);
                Some(rect_outset(combined, pad, pad, pad, pad))
            } else {
                Some(pt_rect)
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            font_size_px,
            ..
        } => {
            let min_x = x1.min(*x2);
            let max_x = x1.max(*x2);
            let h = font_size_px.abs().max(2.0);
            Some(rect_px(
                min_x,
                baseline_y - h,
                (max_x - min_x).max(1.0),
                h * 1.4,
            ))
        }
    }
}

/// Sanitize a [`ClipShape`] so it always passes `ClipShape::is_finite()`.
fn sanitize_clip_shape(shape: &ClipShape) -> ClipShape {
    match shape {
        ClipShape::Rect(r) => ClipShape::Rect(sanitize_rect(*r)),
        ClipShape::RoundedRect { rect, rx, ry } => ClipShape::RoundedRect {
            rect: sanitize_rect(*rect),
            rx: if rx.is_finite() && *rx >= 0.0 {
                *rx
            } else {
                0.0
            },
            ry: if ry.is_finite() && *ry >= 0.0 {
                *ry
            } else {
                0.0
            },
        },
        ClipShape::VectorPath { path, fill_rule } => ClipShape::VectorPath {
            path: path.clone(),
            fill_rule: *fill_rule,
        },
    }
}

/// Count commands that actually draw primitives (excluding state-stack directives).
fn count_drawable_commands(commands: &[PaintCommand]) -> usize {
    commands
        .iter()
        .filter(|c| command_bounding_box(c).is_some())
        .count()
}

/// Return `true` iff the `PushClip` at `push_idx` is closed at a matching `PopClip` immediately
/// followed by either the parent's `PopClip` or (when parent is an outer clip scope) end-of-stream.
fn child_shares_parent_clip_lifetime(
    commands: &[PaintCommand],
    push_idx: usize,
    parent_is_outer_scope: bool,
) -> bool {
    let mut depth: usize = 0;
    for (idx, cmd) in commands.iter().enumerate().skip(push_idx) {
        match cmd {
            PaintCommand::PushClip { .. } => depth += 1,
            PaintCommand::PopClip => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let next_idx = idx + 1;
                    if parent_is_outer_scope {
                        return next_idx == commands.len();
                    }
                    return matches!(commands.get(next_idx), Some(PaintCommand::PopClip));
                }
            }
            _ => {}
        }
    }
    // Unclosed inner clip — closes at end-of-stream alongside parent if outer scope.
    parent_is_outer_scope
}

/// Compute exact axis-aligned intersection of a slice of [`RectPx`] values.
/// Returns `None` if the slice is empty or the intersection collapses to zero area.
pub fn intersect_rect_chain(rects: &[RectPx]) -> Option<RectPx> {
    let mut iter = rects.iter().copied();
    let first = iter.next()?;
    if !rect_is_valid(first) || rect_is_empty(first) {
        return None;
    }
    let mut acc = first;
    for r in iter {
        acc = rect_intersect(acc, r)?;
        if rect_is_empty(acc) {
            return None;
        }
    }
    if rect_right(acc) > acc.x && rect_bottom(acc) > acc.y {
        Some(acc)
    } else {
        None
    }
}

//! Scene-graph to minimal GPU draw-call batch compiler (`batch_compiler`).
//!
//! Walks Paint IR v2 [`SceneLayerTree`] / [`PaintCommand`] streams with full transform,
//! opacity/blend, and clip stacks, lowering every primitive into packed 6-float vertices
//! (`[x, y, u, v, packed_rgba_u32_as_f32_bits, flags]`), triangle indices, instanced glyph
//! quads, deduplicated gradient uniforms, exact integer GPU scissor rects (for axis-aligned
//! clips), and stencil clip mask passes (for rotated rects, rounded rects, and vector paths).

use crate::paint::HatchStyle;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, FillRule, GradientStop, LineCap, LineJoin, PaintBrush,
    PaintColor, PaintCommand, StrikeoutStyle, StrokeGeometry, StrokeStyle, TextShadowKind,
    UnderlinePosition, UnderlineStyle, VectorPath, sample_gradient_stops,
};
use crate::paint::glyph_atlas::GlyphAtlas;
use crate::paint::resources::fnv1a_64;
use crate::paint::tree::{ClipShape, SceneLayerTree, Transform2D};
use crate::renderer::canvas_bridge::glyph_batcher::{
    DeltaAtlasTracker, GLYPH_INSTANCE_STRIDE_FLOATS, GlyphBatcher, GlyphSubpixelMode,
    TextRunBatchParams,
};
use crate::renderer::canvas_bridge::path_tess_gpu::{
    TessConfig, TessMesh, Vec2, tessellate_path_fill, tessellate_path_stroke, tessellate_rect_quad,
    transform_average_scale,
};
use crate::renderer::canvas_bridge::{
    ClipScissor, CompiledGpuFrame, DrawBatch, GpuBlendState, GpuBridgeConfig, GpuGradientStop,
    GpuPipelineKind, GradientUniformDesc, NO_UNIFORM_INDEX, StencilOpMode, VERTEX_STRIDE_FLOATS,
    VFLAG_GRADIENT_COORD, VFLAG_NONE, VFLAG_STENCIL_MASK, pack_paint_color, pack_rgba_u32,
    pack_vertex_flags, rgba_u32_to_f32_bits,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::f64::consts::TAU;

/// Returns `true` when `m` is purely axis-aligned (translation + independent X/Y scale,
/// zero rotation or shear).
#[inline]
pub fn is_axis_aligned_transform(m: &Transform2D) -> bool {
    const EPS: f64 = 1e-6;
    m.b.abs() <= EPS && m.c.abs() <= EPS
}

/// Transform a [`RectPx`] through `m` and return its tight device-space `[min_x, min_y, max_x, max_y]`.
#[inline]
fn transformed_rect_aabb(rect: RectPx, m: &Transform2D) -> [f32; 4] {
    let tr = m.transform_rect(rect);
    [
        tr.x as f32,
        tr.y as f32,
        (tr.x + tr.width) as f32,
        (tr.y + tr.height) as f32,
    ]
}

/// Stored stencil geometry for restoring the stencil buffer on `PopClip`.
#[derive(Debug, Clone)]
struct StencilClipRecord {
    path: VectorPath,
    fill_rule: FillRule,
    transform: Transform2D,
    scissor: ClipScissor,
}

#[derive(Debug, Clone)]
struct ClipStackFrame {
    prev_scissor: ClipScissor,
    prev_stencil_depth: u8,
    stencil_record: Option<StencilClipRecord>,
}

/// Outcome of pushing a [`ClipShape`] onto [`ScissorClipStack`].
#[derive(Debug, Clone)]
pub enum ClipPushOutcome {
    /// Axis-aligned clip handled purely via hardware GPU scissor rect (zero stencil overhead).
    ScissorOnly(ClipScissor),
    /// Rotated/rounded/path clip requiring a `StencilClipFill` write pass + tightened scissor.
    StencilMask {
        scissor: ClipScissor,
        path: VectorPath,
        fill_rule: FillRule,
        transform: Transform2D,
        new_depth: u8,
    },
}

/// Outcome of popping the top clip scope from [`ScissorClipStack`].
#[derive(Debug, Clone)]
pub enum ClipPopOutcome {
    ScissorRestored(ClipScissor),
    StencilClear {
        restored_scissor: ClipScissor,
        clear_scissor: ClipScissor,
        path: VectorPath,
        fill_rule: FillRule,
        transform: Transform2D,
        restored_depth: u8,
    },
}

/// Hierarchical clip stack computing exact integer GPU scissor intersections for axis-aligned
/// clips and emitting stencil clip mask push/pop descriptors for rotated/path clips.
#[derive(Debug, Clone)]
pub struct ScissorClipStack {
    viewport: ClipScissor,
    current_scissor: ClipScissor,
    stencil_depth: u8,
    frames: Vec<ClipStackFrame>,
}

impl ScissorClipStack {
    pub fn new(viewport_width: u32, viewport_height: u32) -> Self {
        let viewport = ClipScissor::full(viewport_width, viewport_height);
        Self {
            viewport,
            current_scissor: viewport,
            stencil_depth: 0,
            frames: Vec::new(),
        }
    }

    #[inline]
    pub const fn viewport(&self) -> ClipScissor {
        self.viewport
    }

    #[inline]
    pub const fn current_scissor(&self) -> ClipScissor {
        self.current_scissor
    }

    #[inline]
    pub const fn stencil_depth(&self) -> u8 {
        self.stencil_depth
    }

    #[inline]
    pub fn depth(&self) -> usize {
        self.frames.len()
    }

    #[inline]
    pub const fn is_empty_clip(&self) -> bool {
        self.current_scissor.is_empty()
    }

    /// Return the active `(StencilOpMode, stencil_ref)` for shaded draw calls at the current depth.
    #[inline]
    pub const fn active_stencil_state(&self) -> (StencilOpMode, u8) {
        if self.stencil_depth == 0 {
            (StencilOpMode::None, 0)
        } else {
            (StencilOpMode::TestEqual, self.stencil_depth)
        }
    }

    /// Push a [`ClipShape`] evaluated under `ctm`.
    ///
    /// - Axis-aligned `ClipShape::Rect` clips update `current_scissor` directly via exact integer
    ///   intersection (zero stencil passes).
    /// - Rotated rectangles, `ClipShape::RoundedRect`, and `ClipShape::VectorPath` clips tighten
    ///   `current_scissor` to their conservative bounding box AND emit a stencil write pass when
    ///   `enable_stencil` is `true` and the intersected scissor is non-empty.
    pub fn push_clip(
        &mut self,
        shape: &ClipShape,
        ctm: &Transform2D,
        enable_stencil: bool,
    ) -> ClipPushOutcome {
        let prev_scissor = self.current_scissor;
        let prev_stencil_depth = self.stencil_depth;

        let shape_bounds = match shape {
            ClipShape::Rect(r) | ClipShape::RoundedRect { rect: r, .. } => {
                Some(transformed_rect_aabb(*r, ctm))
            }
            ClipShape::VectorPath { path, .. } => {
                path.bounding_box().map(|r| transformed_rect_aabb(r, ctm))
            }
        };

        let next_scissor = match shape_bounds {
            Some([x0, y0, x1, y1]) => {
                let candidate = ClipScissor::from_f32_bounds(
                    x0,
                    y0,
                    x1,
                    y1,
                    self.viewport.width,
                    self.viewport.height,
                );
                prev_scissor.intersect(&candidate)
            }
            None => ClipScissor::empty(),
        };

        self.current_scissor = next_scissor;

        let needs_stencil = match shape {
            ClipShape::Rect(_) => !is_axis_aligned_transform(ctm),
            ClipShape::RoundedRect { rx, ry, .. } => {
                !is_axis_aligned_transform(ctm) || *rx > 1e-4 || *ry > 1e-4
            }
            ClipShape::VectorPath { .. } => true,
        };

        if needs_stencil && enable_stencil && !next_scissor.is_empty() && self.stencil_depth < 255 {
            let fill_rule = match shape {
                ClipShape::VectorPath { fill_rule, .. } => *fill_rule,
                ClipShape::Rect(_) | ClipShape::RoundedRect { .. } => FillRule::NonZero,
            };
            let path = shape.to_vector_path();
            self.stencil_depth = self.stencil_depth.saturating_add(1);
            let new_depth = self.stencil_depth;
            self.frames.push(ClipStackFrame {
                prev_scissor,
                prev_stencil_depth,
                stencil_record: Some(StencilClipRecord {
                    path: path.clone(),
                    fill_rule,
                    transform: *ctm,
                    scissor: next_scissor,
                }),
            });
            ClipPushOutcome::StencilMask {
                scissor: next_scissor,
                path,
                fill_rule,
                transform: *ctm,
                new_depth,
            }
        } else {
            self.frames.push(ClipStackFrame {
                prev_scissor,
                prev_stencil_depth,
                stencil_record: None,
            });
            ClipPushOutcome::ScissorOnly(next_scissor)
        }
    }

    /// Pop the innermost clip scope, restoring the previous scissor rect and stencil depth.
    pub fn pop_clip(&mut self) -> Option<ClipPopOutcome> {
        let frame = self.frames.pop()?;
        self.current_scissor = frame.prev_scissor;
        self.stencil_depth = frame.prev_stencil_depth;

        match frame.stencil_record {
            Some(rec) => Some(ClipPopOutcome::StencilClear {
                restored_scissor: frame.prev_scissor,
                clear_scissor: rec.scissor,
                path: rec.path,
                fill_rule: rec.fill_rule,
                transform: rec.transform,
                restored_depth: frame.prev_stencil_depth,
            }),
            None => Some(ClipPopOutcome::ScissorRestored(frame.prev_scissor)),
        }
    }
}

/// Summary telemetry emitted by [`BatchCompiler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchCompileStats {
    pub commands_processed: u32,
    pub commands_culled: u32,
    pub raw_batches_emitted: u32,
    pub merged_batches_final: u32,
    pub reordered_merges: u32,
    pub stencil_clip_pushes: u32,
    pub scissor_clip_pushes: u32,
}

/// Compiled draw batch compiler translating [`SceneLayerTree`] and [`PaintCommand`] streams
/// into minimal merged GPU draw calls.
#[derive(Debug, Clone)]
pub struct BatchCompiler {
    config: GpuBridgeConfig,
    tess_config: TessConfig,
    glyph_batcher: GlyphBatcher,
    last_stats: BatchCompileStats,
}

impl BatchCompiler {
    pub fn new(config: GpuBridgeConfig) -> Self {
        let tess_config = config.tess_config();
        Self {
            config,
            tess_config,
            glyph_batcher: GlyphBatcher::new(),
            last_stats: BatchCompileStats::default(),
        }
    }

    #[inline]
    pub const fn last_stats(&self) -> BatchCompileStats {
        self.last_stats
    }

    /// Flatten and compile a hierarchical Paint IR v2 [`SceneLayerTree`].
    pub fn compile_scene_tree(
        &mut self,
        tree: &SceneLayerTree,
        atlas: &mut GlyphAtlas,
        tracker: &mut DeltaAtlasTracker,
    ) -> CompiledGpuFrame {
        let cmds = tree.flatten_to_commands();
        self.compile_commands(tree.page_index as u32, tree.revision, &cmds, atlas, tracker)
    }

    /// Compile a flat [`PaintCommand`] slice into a [`CompiledGpuFrame`].
    pub fn compile_commands(
        &mut self,
        page_index: u32,
        revision: u64,
        commands: &[PaintCommand],
        atlas: &mut GlyphAtlas,
        tracker: &mut DeltaAtlasTracker,
    ) -> CompiledGpuFrame {
        self.glyph_batcher.begin_frame();
        self.last_stats = BatchCompileStats::default();

        let vp_w = self.config.device_width();
        let vp_h = self.config.device_height();
        let dpr = f64::from(self.config.device_pixel_ratio);

        let mut frame = CompiledGpuFrame::new(
            page_index,
            revision,
            self.config.viewport_width,
            self.config.viewport_height,
            self.config.device_pixel_ratio,
            atlas.page_width(),
            atlas.page_height(),
        );
        frame.atlas_uploads.atlas_generation = atlas.generation();

        let mut ctx = CompileContext {
            config: self.config,
            tess_config: self.tess_config,
            frame: &mut frame,
            atlas,
            tracker,
            glyph_batcher: &mut self.glyph_batcher,
            clip_stack: ScissorClipStack::new(vp_w, vp_h),
            scissor_map: HashMap::new(),
            ctm: Transform2D::scale(dpr, dpr),
            ctm_stack: Vec::new(),
            opacity: 1.0,
            blend_mode: GpuBlendState::Normal,
            opacity_stack: Vec::new(),
            batch_bounds: Vec::new(),
            stats: BatchCompileStats::default(),
        };

        // Pre-register the full-viewport scissor at index 0 so default batches share scissor_index 0.
        let full_scissor = ctx.clip_stack.current_scissor();
        ctx.intern_scissor(full_scissor);

        for cmd in commands {
            ctx.stats.commands_processed = ctx.stats.commands_processed.saturating_add(1);
            ctx.compile_command(cmd);
        }

        // Flush any trailing queued glyphs before post-pass batch coalescing.
        ctx.flush_pending_glyphs();

        // Coalesce adjacent atlas dirty rects to minimize GPU texSubImage2D calls.
        if ctx.frame.atlas_uploads.len() > 1 {
            ctx.frame
                .atlas_uploads
                .coalesce_with_atlas(ctx.atlas, ctx.config.dirty_rect_coalesce_waste_pct);
        }

        let culled = ctx.stats.commands_culled;
        let batch_bounds = std::mem::take(&mut ctx.batch_bounds);
        let mut final_stats = ctx.stats;
        let _ = ctx;

        // Optional safe z-preserving reordering pass to coalesce non-overlapping interleaved batches.
        if self.config.enable_batch_merging && self.config.enable_safe_reordering {
            let reordered =
                compact_non_overlapping_batches(&mut frame, &batch_bounds, &self.config);
            final_stats.reordered_merges = reordered;
        }

        final_stats.merged_batches_final = frame.batches.len() as u32;
        frame.recompute_stats(culled);
        self.last_stats = final_stats;
        frame
    }
}

struct CompileContext<'a> {
    config: GpuBridgeConfig,
    tess_config: TessConfig,
    frame: &'a mut CompiledGpuFrame,
    atlas: &'a mut GlyphAtlas,
    tracker: &'a mut DeltaAtlasTracker,
    glyph_batcher: &'a mut GlyphBatcher,
    clip_stack: ScissorClipStack,
    scissor_map: HashMap<ClipScissor, u32>,
    ctm: Transform2D,
    ctm_stack: Vec<Transform2D>,
    opacity: f32,
    blend_mode: GpuBlendState,
    opacity_stack: Vec<(f32, GpuBlendState)>,
    batch_bounds: Vec<[f32; 4]>,
    stats: BatchCompileStats,
}

impl CompileContext<'_> {
    fn intern_scissor(&mut self, scissor: ClipScissor) -> u32 {
        if let Some(&idx) = self.scissor_map.get(&scissor) {
            return idx;
        }
        let idx = self.frame.scissors.len() as u32;
        self.frame.scissors.push(scissor);
        self.scissor_map.insert(scissor, idx);
        idx
    }

    fn current_scissor_index(&mut self) -> u32 {
        let s = self.clip_stack.current_scissor();
        self.intern_scissor(s)
    }

    fn is_culled_aabb(&self, bounds: [f32; 4]) -> bool {
        if self.clip_stack.is_empty_clip() {
            return true;
        }
        if !self.config.enable_frustum_culling {
            return false;
        }
        !self
            .clip_stack
            .current_scissor()
            .intersects_aabb(bounds[0], bounds[1], bounds[2], bounds[3])
    }

    fn flush_pending_glyphs(&mut self) {
        if self.glyph_batcher.is_empty() {
            return;
        }
        let scissor_idx = self.current_scissor_index();
        let (stencil_mode, stencil_ref) = self.clip_stack.active_stencil_state();
        let blend = self.blend_mode;
        let before = self.frame.batches.len();

        let emitted = self.glyph_batcher.flush_into_frame(
            self.frame,
            scissor_idx,
            blend,
            stencil_mode,
            stencil_ref,
        );
        self.stats.raw_batches_emitted = self
            .stats
            .raw_batches_emitted
            .saturating_add(emitted as u32);

        // Compute bounds for each newly appended glyph batch and attempt adjacent merge.
        let mut pending: Vec<(DrawBatch, [f32; 4])> = Vec::with_capacity(emitted);
        for b in self.frame.batches.drain(before..) {
            let bounds = compute_glyph_batch_bounds(&self.frame.glyph_instances, &b);
            pending.push((b, bounds));
        }
        for (b, bounds) in pending {
            self.push_or_merge_batch(b, bounds);
        }
    }

    fn push_or_merge_batch(&mut self, batch: DrawBatch, bounds: [f32; 4]) {
        self.stats.raw_batches_emitted = self.stats.raw_batches_emitted.saturating_add(1);
        if self.config.enable_batch_merging
            && let Some(prev) = self.frame.batches.last_mut()
            && prev.can_merge_with(
                &batch,
                self.config.max_vertices_per_batch,
                self.config.max_indices_per_batch,
            )
        {
            prev.merge_from(&batch);
            if let Some(prev_b) = self.batch_bounds.last_mut() {
                *prev_b = union_aabb(*prev_b, bounds);
            }
            return;
        }
        self.frame.batches.push(batch);
        self.batch_bounds.push(bounds);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_mesh_batch(
        &mut self,
        mesh: &TessMesh,
        pipeline: GpuPipelineKind,
        base_rgba: u32,
        extra_flags: u32,
        texture_id: u32,
        uniform_index: u32,
        primitive_count: u32,
    ) {
        if mesh.is_empty() {
            return;
        }
        self.flush_pending_glyphs();

        let (v_off, v_cnt, i_off, i_cnt) = mesh.emit_into_gpu_buffers(
            base_rgba,
            extra_flags,
            &mut self.frame.vertices,
            &mut self.frame.indices,
        );
        if v_cnt == 0 || i_cnt == 0 {
            return;
        }

        let scissor_idx = self.current_scissor_index();
        let (stencil_mode, stencil_ref) = self.clip_stack.active_stencil_state();
        let batch = DrawBatch {
            pipeline,
            blend_mode: self.blend_mode,
            scissor_index: scissor_idx,
            stencil_mode,
            stencil_ref,
            texture_id,
            uniform_index,
            vertex_offset: v_off,
            vertex_count: v_cnt,
            index_offset: i_off,
            index_count: i_cnt,
            instance_offset: 0,
            instance_count: 0,
            primitive_count,
        };
        self.push_or_merge_batch(batch, mesh.bounds);
    }

    fn emit_stencil_pass(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        transform: &Transform2D,
        scissor: ClipScissor,
        stencil_mode: StencilOpMode,
        stencil_ref: u8,
    ) {
        self.flush_pending_glyphs();
        // Stencil mask geometry does not need an alpha feather skirt.
        let mut stencil_tess = self.tess_config;
        stencil_tess.enable_aa_feather = false;
        let mesh = tessellate_path_fill(path, fill_rule, transform, &stencil_tess);
        if mesh.is_empty() {
            return;
        }

        let (v_off, v_cnt, i_off, i_cnt) = mesh.emit_into_gpu_buffers(
            0xFFFF_FFFF,
            VFLAG_STENCIL_MASK,
            &mut self.frame.vertices,
            &mut self.frame.indices,
        );
        let scissor_idx = self.intern_scissor(scissor);
        let batch = DrawBatch {
            pipeline: GpuPipelineKind::StencilClipFill,
            blend_mode: GpuBlendState::Normal,
            scissor_index: scissor_idx,
            stencil_mode,
            stencil_ref,
            texture_id: 0,
            uniform_index: NO_UNIFORM_INDEX,
            vertex_offset: v_off,
            vertex_count: v_cnt,
            index_offset: i_off,
            index_count: i_cnt,
            instance_offset: 0,
            instance_count: 0,
            primitive_count: 1,
        };
        self.push_or_merge_batch(batch, mesh.bounds);
    }

    fn intern_gradient_uniform(
        &mut self,
        desc_template: GradientUniformDesc,
        stops: &[GradientStop],
    ) -> u32 {
        let mut packed_stops: Vec<GpuGradientStop> = Vec::with_capacity(stops.len().max(1));
        if stops.is_empty() {
            packed_stops.push(GpuGradientStop::new(0.0, 0));
        } else {
            let mut sorted = stops.to_vec();
            sorted.sort_by(|a, b| a.offset.total_cmp(&b.offset));
            for s in sorted {
                let off = if s.offset.is_finite() {
                    s.offset.clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                packed_stops.push(GpuGradientStop::new(
                    off,
                    pack_paint_color(s.color, self.opacity),
                ));
            }
        }

        // Check for an existing identical gradient uniform descriptor + stops to maximize merging.
        for (idx, existing) in self.frame.gradient_uniforms.iter().enumerate() {
            if existing.kind == desc_template.kind
                && existing.spread == desc_template.spread
                && usize::from(existing.stop_count) == packed_stops.len()
                && existing
                    .params
                    .iter()
                    .zip(desc_template.params.iter())
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            {
                let start = existing.stop_offset as usize;
                let end = start + packed_stops.len();
                if end <= self.frame.gradient_stops.len()
                    && self.frame.gradient_stops[start..end]
                        .iter()
                        .zip(packed_stops.iter())
                        .all(|(a, b)| a.bit_eq(b))
                {
                    return idx as u32;
                }
            }
        }

        let stop_offset = self.frame.gradient_stops.len() as u32;
        let stop_count = packed_stops.len().min(usize::from(u16::MAX)) as u16;
        self.frame
            .gradient_stops
            .extend_from_slice(&packed_stops[..usize::from(stop_count)]);

        let mut desc = desc_template;
        desc.stop_offset = stop_offset;
        desc.stop_count = stop_count;
        let idx = self.frame.gradient_uniforms.len() as u32;
        self.frame.gradient_uniforms.push(desc);
        idx
    }

    fn compile_command(&mut self, cmd: &PaintCommand) {
        match cmd {
            PaintCommand::Save => {
                self.ctm_stack.push(self.ctm);
            }
            PaintCommand::Restore => {
                if let Some(prev) = self.ctm_stack.pop() {
                    self.ctm = prev;
                }
            }
            PaintCommand::ConcatTransform(m) => {
                if m.is_finite() {
                    self.ctm = self.ctm.compose(m);
                }
            }
            PaintCommand::PushClip { shape } => {
                self.flush_pending_glyphs();
                let enable_stencil =
                    self.config.enable_stencil_clips && self.config.backend.supports_stencil();
                match self.clip_stack.push_clip(shape, &self.ctm, enable_stencil) {
                    ClipPushOutcome::ScissorOnly(_) => {
                        self.stats.scissor_clip_pushes =
                            self.stats.scissor_clip_pushes.saturating_add(1);
                    }
                    ClipPushOutcome::StencilMask {
                        scissor,
                        path,
                        fill_rule,
                        transform,
                        new_depth,
                    } => {
                        self.stats.stencil_clip_pushes =
                            self.stats.stencil_clip_pushes.saturating_add(1);
                        let mode = match fill_rule {
                            FillRule::NonZero => StencilOpMode::WriteNonZero,
                            FillRule::EvenOdd => StencilOpMode::WriteEvenOdd,
                        };
                        self.emit_stencil_pass(
                            &path, fill_rule, &transform, scissor, mode, new_depth,
                        );
                    }
                }
            }
            PaintCommand::PopClip => {
                self.flush_pending_glyphs();
                if let Some(ClipPopOutcome::StencilClear {
                    clear_scissor,
                    path,
                    fill_rule,
                    transform,
                    restored_depth,
                    ..
                }) = self.clip_stack.pop_clip()
                {
                    self.emit_stencil_pass(
                        &path,
                        fill_rule,
                        &transform,
                        clear_scissor,
                        StencilOpMode::ClearStencil,
                        restored_depth,
                    );
                }
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                ..
            } => {
                self.flush_pending_glyphs();
                self.opacity_stack.push((self.opacity, self.blend_mode));
                let op = if opacity.is_finite() {
                    opacity.clamp(0.0, 1.0)
                } else {
                    1.0
                };
                self.opacity *= op;
                self.blend_mode = GpuBlendState::from_blend_mode(*blend_mode);
            }
            PaintCommand::PopOpacity => {
                self.flush_pending_glyphs();
                if let Some((prev_op, prev_blend)) = self.opacity_stack.pop() {
                    self.opacity = prev_op;
                    self.blend_mode = prev_blend;
                }
            }
            PaintCommand::FillRect { rect, brush } => {
                self.compile_fill_rect(*rect, brush);
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.compile_stroke_path(&path, stroke, *color);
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
                self.compile_stroke_line(*x1, *y1, *x2, *y2, stroke, *color, *border_style);
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let path = VectorPath::from_ellipse(*cx, *cy, *rx, *ry);
                if let Some(brush) = fill {
                    self.compile_fill_path(&path, FillRule::NonZero, brush);
                }
                if let Some((st, col)) = stroke {
                    self.compile_stroke_path(&path, st, *col);
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                self.compile_fill_path(path, *fill_rule, brush);
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                self.compile_stroke_path(path, stroke, *color);
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                let eff_op =
                    self.opacity * opacity.clamp(0.0, 1.0) * (f32::from(effect.alpha) / 255.0);
                let uv = match source_crop {
                    Some(c)
                        if c.x.is_finite()
                            && c.y.is_finite()
                            && c.width.is_finite()
                            && c.height.is_finite()
                            && c.width > 0.0
                            && c.height > 0.0 =>
                    {
                        [
                            c.x.clamp(0.0, 1.0) as f32,
                            c.y.clamp(0.0, 1.0) as f32,
                            (c.x + c.width).clamp(0.0, 1.0) as f32,
                            (c.y + c.height).clamp(0.0, 1.0) as f32,
                        ]
                    }
                    _ => [0.0, 0.0, 1.0, 1.0],
                };
                self.compile_textured_rect(*rect, resource_id.0, uv, eff_op);
            }
            PaintCommand::DrawInlineImage {
                rect,
                mime,
                data_base64,
                opacity,
            } => {
                let mut key_bytes = Vec::with_capacity(mime.len() + data_base64.len() + 1);
                key_bytes.extend_from_slice(mime.as_bytes());
                key_bytes.push(0);
                key_bytes.extend_from_slice(data_base64.as_bytes());
                let tex_id = (fnv1a_64(&key_bytes) & 0xFFFF_FFFF) as u32;
                let eff_op = self.opacity * opacity.clamp(0.0, 1.0);
                self.compile_textured_rect(*rect, tex_id, [0.0, 0.0, 1.0, 1.0], eff_op);
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                decorations,
                ..
            } => {
                self.compile_draw_text(
                    *x,
                    *y,
                    text,
                    font_family,
                    font_resource_id.map(|id| id.0),
                    *font_size_px,
                    *bold,
                    *italic,
                    *color,
                    *width_px,
                    decorations,
                );
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                let saved = self.ctm;
                self.ctm = self.ctm.compose(&Transform2D::translate(*x, *y));
                if let Some(c) = fill {
                    self.compile_fill_path(path, FillRule::NonZero, &PaintBrush::Solid(*c));
                }
                if let Some((st, c)) = stroke {
                    self.compile_stroke_path(path, st, *c);
                }
                self.ctm = saved;
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                let stroke_w = (*font_size_px * 0.06).clamp(0.5, 2.0);
                let y = *baseline_y - *font_size_px * 0.15;
                self.compile_stroke_line(
                    *x1,
                    y,
                    *x2,
                    y,
                    &StrokeStyle::solid(stroke_w),
                    *color,
                    *style,
                );
            }
            PaintCommand::TextControlMark { rect, kind, color } => {
                self.compile_control_mark(*rect, *kind, *color);
            }
            PaintCommand::Annotation(_) => {
                // Metadata-only interactive link annotation; emits no GPU geometry.
                self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            }
            PaintCommand::DebugBox { rect, is_table, .. } => {
                let col = if *is_table {
                    PaintColor::rgba(30, 120, 220, 180)
                } else {
                    PaintColor::rgba(220, 60, 60, 160)
                };
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.compile_stroke_path(&path, &StrokeStyle::solid(1.0), col);
            }
        }
    }

    fn compile_fill_rect(&mut self, rect: RectPx, brush: &PaintBrush) {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || self.opacity <= 0.0
        {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        let aabb = transformed_rect_aabb(rect, &self.ctm);
        if self.is_culled_aabb(aabb) {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        let axis_aligned = is_axis_aligned_transform(&self.ctm);
        let emit_aa =
            self.config.enable_aa_feather && !(axis_aligned && self.config.fast_axis_aligned_rects);

        match brush {
            PaintBrush::Solid(color) => {
                if color.a == 0 {
                    self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
                    return;
                }
                let mesh = tessellate_rect_quad(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    [0.0, 0.0, 1.0, 1.0],
                    &self.ctm,
                    self.config.aa_feather_px,
                    emit_aa,
                );
                let rgba = pack_paint_color(*color, self.opacity);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::SolidTriangles,
                    rgba,
                    VFLAG_NONE,
                    0,
                    NO_UNIFORM_INDEX,
                    1,
                );
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                let (tx0, ty0) = self.ctm.transform_point(*x0, *y0);
                let (tx1, ty1) = self.ctm.transform_point(*x1, *y1);
                let desc = GradientUniformDesc::linear(
                    tx0 as f32, ty0 as f32, tx1 as f32, ty1 as f32, *spread, 0, 0,
                );
                let u_idx = self.intern_gradient_uniform(desc, stops);
                let mut mesh = tessellate_rect_quad(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    [0.0, 0.0, 1.0, 1.0],
                    &self.ctm,
                    self.config.aa_feather_px,
                    emit_aa,
                );
                set_mesh_uv_to_world_pos(&mut mesh);
                let rgba = pack_rgba_u32(255, 255, 255, (self.opacity * 255.0).round() as u8);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::LinearGradientQuads,
                    rgba,
                    VFLAG_GRADIENT_COORD,
                    0,
                    u_idx,
                    1,
                );
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                spread,
            } => {
                let (tcx, tcy) = self.ctm.transform_point(*cx, *cy);
                let (tfx, tfy) = self.ctm.transform_point(*fx, *fy);
                let scaled_r = (*r as f32) * transform_average_scale(&self.ctm);
                let desc = GradientUniformDesc::radial(
                    tcx as f32, tcy as f32, scaled_r, tfx as f32, tfy as f32, *spread, 0, 0,
                );
                let u_idx = self.intern_gradient_uniform(desc, stops);
                let mut mesh = tessellate_rect_quad(
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    [0.0, 0.0, 1.0, 1.0],
                    &self.ctm,
                    self.config.aa_feather_px,
                    emit_aa,
                );
                set_mesh_uv_to_world_pos(&mut mesh);
                let rgba = pack_rgba_u32(255, 255, 255, (self.opacity * 255.0).round() as u8);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::RadialGradientQuads,
                    rgba,
                    VFLAG_GRADIENT_COORD,
                    0,
                    u_idx,
                    1,
                );
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                self.compile_conical_gradient_rect(rect, *cx, *cy, *start_angle, stops);
            }
            PaintBrush::SquareGradient {
                rect: g_rect,
                stops,
            } => {
                self.compile_square_gradient_rect(*g_rect, stops);
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                self.compile_hatch_rect(rect, *kind, *fg, *bg, *spacing_pt, *line_width_pt);
            }
            PaintBrush::ImagePattern {
                resource_id,
                opacity,
                ..
            } => {
                let eff_op = self.opacity * opacity.clamp(0.0, 1.0);
                self.compile_textured_rect(rect, resource_id.0, [0.0, 0.0, 1.0, 1.0], eff_op);
            }
        }
    }

    fn compile_fill_path(&mut self, path: &VectorPath, fill_rule: FillRule, brush: &PaintBrush) {
        if path.is_empty() || self.opacity <= 0.0 {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }
        if let Some(bbox) = path.bounding_box() {
            let aabb = transformed_rect_aabb(bbox, &self.ctm);
            if self.is_culled_aabb(aabb) {
                self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
                return;
            }
        }

        let mut mesh = tessellate_path_fill(path, fill_rule, &self.ctm, &self.tess_config);
        if mesh.is_empty() {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        match brush {
            PaintBrush::Solid(color) => {
                if color.a == 0 {
                    return;
                }
                let rgba = pack_paint_color(*color, self.opacity);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::SolidTriangles,
                    rgba,
                    VFLAG_NONE,
                    0,
                    NO_UNIFORM_INDEX,
                    1,
                );
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                let (tx0, ty0) = self.ctm.transform_point(*x0, *y0);
                let (tx1, ty1) = self.ctm.transform_point(*x1, *y1);
                let desc = GradientUniformDesc::linear(
                    tx0 as f32, ty0 as f32, tx1 as f32, ty1 as f32, *spread, 0, 0,
                );
                let u_idx = self.intern_gradient_uniform(desc, stops);
                set_mesh_uv_to_world_pos(&mut mesh);
                let rgba = pack_rgba_u32(255, 255, 255, (self.opacity * 255.0).round() as u8);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::LinearGradientQuads,
                    rgba,
                    VFLAG_GRADIENT_COORD,
                    0,
                    u_idx,
                    1,
                );
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                spread,
            } => {
                let (tcx, tcy) = self.ctm.transform_point(*cx, *cy);
                let (tfx, tfy) = self.ctm.transform_point(*fx, *fy);
                let scaled_r = (*r as f32) * transform_average_scale(&self.ctm);
                let desc = GradientUniformDesc::radial(
                    tcx as f32, tcy as f32, scaled_r, tfx as f32, tfy as f32, *spread, 0, 0,
                );
                let u_idx = self.intern_gradient_uniform(desc, stops);
                set_mesh_uv_to_world_pos(&mut mesh);
                let rgba = pack_rgba_u32(255, 255, 255, (self.opacity * 255.0).round() as u8);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::RadialGradientQuads,
                    rgba,
                    VFLAG_GRADIENT_COORD,
                    0,
                    u_idx,
                    1,
                );
            }
            PaintBrush::ConicalGradient { stops, .. }
            | PaintBrush::SquareGradient { stops, .. } => {
                let avg = sample_gradient_stops(stops, 0.5);
                let rgba = pack_paint_color(avg, self.opacity);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::SolidTriangles,
                    rgba,
                    VFLAG_NONE,
                    0,
                    NO_UNIFORM_INDEX,
                    1,
                );
            }
            PaintBrush::HatchPattern { fg, bg, .. } => {
                let col = bg.unwrap_or(*fg);
                let rgba = pack_paint_color(col, self.opacity);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::SolidTriangles,
                    rgba,
                    VFLAG_NONE,
                    0,
                    NO_UNIFORM_INDEX,
                    1,
                );
            }
            PaintBrush::ImagePattern {
                resource_id,
                opacity,
                ..
            } => {
                let eff_a = (self.opacity * opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
                let rgba = pack_rgba_u32(255, 255, 255, eff_a);
                self.emit_mesh_batch(
                    &mesh,
                    GpuPipelineKind::TexturedQuads,
                    rgba,
                    VFLAG_NONE,
                    resource_id.0,
                    NO_UNIFORM_INDEX,
                    1,
                );
            }
        }
    }

    fn compile_stroke_path(&mut self, path: &VectorPath, stroke: &StrokeStyle, color: PaintColor) {
        if path.is_empty() || color.a == 0 || stroke.width <= 0.0 || self.opacity <= 0.0 {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }
        if let Some(bbox) = path.bounding_box() {
            let pad = stroke.width * stroke.miter_limit.max(1.0) + 2.0;
            let padded = RectPx {
                x: bbox.x - pad,
                y: bbox.y - pad,
                width: bbox.width + pad * 2.0,
                height: bbox.height + pad * 2.0,
            };
            let aabb = transformed_rect_aabb(padded, &self.ctm);
            if self.is_culled_aabb(aabb) {
                self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
                return;
            }
        }

        let mesh = tessellate_path_stroke(path, stroke, &self.ctm, &self.tess_config);
        if mesh.is_empty() {
            return;
        }
        let rgba = pack_paint_color(color, self.opacity);
        self.emit_mesh_batch(
            &mesh,
            GpuPipelineKind::SolidTriangles,
            rgba,
            VFLAG_NONE,
            0,
            NO_UNIFORM_INDEX,
            1,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_stroke_line(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stroke: &StrokeStyle,
        color: PaintColor,
        border_style: BorderLineStyle,
    ) {
        if border_style == BorderLineStyle::None || stroke.width <= 0.0 || color.a == 0 {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        if border_style == BorderLineStyle::Solid {
            let mut p = VectorPath::with_capacity(2);
            p.move_to(x1, y1).line_to(x2, y2);
            self.compile_stroke_path(&p, stroke, color);
            return;
        }

        let plan = border_style.resolve_stroke_plan(x1, y1, x2, y2, stroke.width, color);
        for planned in &plan.strokes {
            match &planned.geometry {
                StrokeGeometry::Line {
                    x1: lx1,
                    y1: ly1,
                    x2: lx2,
                    y2: ly2,
                } => {
                    let mut p = VectorPath::with_capacity(2);
                    p.move_to(*lx1, *ly1).line_to(*lx2, *ly2);
                    self.compile_stroke_path(&p, &planned.style, planned.color);
                }
                StrokeGeometry::Path(vp) => {
                    self.compile_stroke_path(vp, &planned.style, planned.color);
                }
            }
        }
    }

    fn compile_textured_rect(
        &mut self,
        rect: RectPx,
        texture_id: u32,
        uv_rect: [f32; 4],
        eff_opacity: f32,
    ) {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.width.is_finite()
            || !rect.height.is_finite()
            || rect.width <= 0.0
            || rect.height <= 0.0
            || eff_opacity <= 0.0
        {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        let aabb = transformed_rect_aabb(rect, &self.ctm);
        if self.is_culled_aabb(aabb) {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        let axis_aligned = is_axis_aligned_transform(&self.ctm);
        let emit_aa = self.config.enable_aa_feather && !axis_aligned;
        let mesh = tessellate_rect_quad(
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            uv_rect,
            &self.ctm,
            self.config.aa_feather_px,
            emit_aa,
        );
        let alpha_u8 = (eff_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let rgba = pack_rgba_u32(255, 255, 255, alpha_u8);
        self.emit_mesh_batch(
            &mesh,
            GpuPipelineKind::TexturedQuads,
            rgba,
            VFLAG_NONE,
            texture_id,
            NO_UNIFORM_INDEX,
            1,
        );
    }

    fn compile_conical_gradient_rect(
        &mut self,
        rect: RectPx,
        cx: f64,
        cy: f64,
        start_angle: f64,
        stops: &[GradientStop],
    ) {
        const WEDGES: usize = 36;
        let radius = rect.width.hypot(rect.height).max(1.0);
        let (tcx, tcy) = self.ctm.transform_point(cx, cy);
        let center = Vec2::from_f64(tcx, tcy);

        self.flush_pending_glyphs();
        let v_off = (self.frame.vertices.len() / VERTEX_STRIDE_FLOATS) as u32;
        let i_off = self.frame.indices.len() as u32;
        let mut bounds = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];

        for w in 0..WEDGES {
            let t0 = (w as f64) / (WEDGES as f64);
            let t1 = ((w + 1) as f64) / (WEDGES as f64);
            let a0 = start_angle + t0 * TAU;
            let a1 = start_angle + t1 * TAU;
            let (p0x, p0y) = self
                .ctm
                .transform_point(cx + radius * a0.cos(), cy + radius * a0.sin());
            let (p1x, p1y) = self
                .ctm
                .transform_point(cx + radius * a1.cos(), cy + radius * a1.sin());
            let p0 = Vec2::from_f64(p0x, p0y);
            let p1 = Vec2::from_f64(p1x, p1y);
            let col = sample_gradient_stops(stops, 0.5 * (t0 + t1));
            let rgba = rgba_u32_to_f32_bits(pack_paint_color(col, self.opacity));
            let flags = pack_vertex_flags(VFLAG_NONE);

            let base = (self.frame.vertices.len() / VERTEX_STRIDE_FLOATS) as u32;
            for p in [center, p0, p1] {
                bounds[0] = bounds[0].min(p.x);
                bounds[1] = bounds[1].min(p.y);
                bounds[2] = bounds[2].max(p.x);
                bounds[3] = bounds[3].max(p.y);
                self.frame
                    .vertices
                    .extend_from_slice(&[p.x, p.y, 0.0, 0.0, rgba, flags]);
            }
            self.frame
                .indices
                .extend_from_slice(&[base, base + 1, base + 2]);
        }

        let v_cnt = (self.frame.vertices.len() / VERTEX_STRIDE_FLOATS) as u32 - v_off;
        let i_cnt = (self.frame.indices.len() as u32) - i_off;
        let scissor_idx = self.current_scissor_index();
        let (stencil_mode, stencil_ref) = self.clip_stack.active_stencil_state();
        self.push_or_merge_batch(
            DrawBatch {
                pipeline: GpuPipelineKind::SolidTriangles,
                blend_mode: self.blend_mode,
                scissor_index: scissor_idx,
                stencil_mode,
                stencil_ref,
                texture_id: 0,
                uniform_index: NO_UNIFORM_INDEX,
                vertex_offset: v_off,
                vertex_count: v_cnt,
                index_offset: i_off,
                index_count: i_cnt,
                instance_offset: 0,
                instance_count: 0,
                primitive_count: 1,
            },
            bounds,
        );
    }

    fn compile_square_gradient_rect(&mut self, rect: RectPx, stops: &[GradientStop]) {
        const RINGS: usize = 8;
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        for step in (0..RINGS).rev() {
            let t = ((step + 1) as f64) / (RINGS as f64);
            let w = rect.width * t;
            let h = rect.height * t;
            let sub = RectPx {
                x: cx - w * 0.5,
                y: cy - h * 0.5,
                width: w,
                height: h,
            };
            let color = sample_gradient_stops(stops, t);
            let mesh = tessellate_rect_quad(
                sub.x,
                sub.y,
                sub.width,
                sub.height,
                [0.0, 0.0, 1.0, 1.0],
                &self.ctm,
                0.0,
                false,
            );
            let rgba = pack_paint_color(color, self.opacity);
            self.emit_mesh_batch(
                &mesh,
                GpuPipelineKind::SolidTriangles,
                rgba,
                VFLAG_NONE,
                0,
                NO_UNIFORM_INDEX,
                1,
            );
        }
    }

    fn compile_hatch_rect(
        &mut self,
        rect: RectPx,
        kind: HatchStyle,
        fg: PaintColor,
        bg: Option<PaintColor>,
        spacing_pt: f64,
        line_width_pt: f64,
    ) {
        if let Some(bg_col) = bg
            && bg_col.a > 0
        {
            self.compile_fill_rect(rect, &PaintBrush::Solid(bg_col));
        }
        let step = (spacing_pt * (96.0 / 72.0)).clamp(3.0, 64.0);
        let lw = (line_width_pt * (96.0 / 72.0)).clamp(0.5, 8.0);
        let style = StrokeStyle::solid(lw);
        let mut path = VectorPath::new();

        let add_horiz = |p: &mut VectorPath| {
            let mut y = rect.y + step * 0.5;
            while y < rect.y + rect.height {
                p.move_to(rect.x, y).line_to(rect.x + rect.width, y);
                y += step;
            }
        };
        let add_vert = |p: &mut VectorPath| {
            let mut x = rect.x + step * 0.5;
            while x < rect.x + rect.width {
                p.move_to(x, rect.y).line_to(x, rect.y + rect.height);
                x += step;
            }
        };
        let add_diag = |p: &mut VectorPath, forward: bool| {
            let max_span = rect.width + rect.height;
            let mut d = step * 0.5;
            while d < max_span {
                if forward {
                    let x0 = (rect.x + d - rect.height).max(rect.x);
                    let y0 = rect.y + (d - (x0 - rect.x)).min(rect.height);
                    let x1 = (rect.x + d).min(rect.x + rect.width);
                    let y1 = rect.y + (d - (x1 - rect.x)).max(0.0);
                    p.move_to(x0, y0).line_to(x1, y1);
                } else {
                    let x0 = (rect.x + d - rect.height).max(rect.x);
                    let y0 = rect.y + rect.height - (d - (x0 - rect.x)).min(rect.height);
                    let x1 = (rect.x + d).min(rect.x + rect.width);
                    let y1 = rect.y + rect.height - (d - (x1 - rect.x)).max(0.0);
                    p.move_to(x0, y0).line_to(x1, y1);
                }
                d += step;
            }
        };

        match kind {
            HatchStyle::Horizontal => add_horiz(&mut path),
            HatchStyle::Vertical => add_vert(&mut path),
            HatchStyle::Slash => add_diag(&mut path, true),
            HatchStyle::BackSlash => add_diag(&mut path, false),
            HatchStyle::Cross => {
                add_horiz(&mut path);
                add_vert(&mut path);
            }
            HatchStyle::CrossDiagonal => {
                add_diag(&mut path, true);
                add_diag(&mut path, false);
            }
        }
        self.compile_stroke_path(&path, &style, fg);
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_draw_text(
        &mut self,
        x: f64,
        y: f64,
        text: &str,
        font_family: &str,
        font_resource_id: Option<u32>,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
        width_px: f64,
        decorations: &crate::paint::commands::TextDecorations,
    ) {
        if text.is_empty()
            || !font_size_px.is_finite()
            || font_size_px <= 0.0
            || self.opacity <= 0.0
        {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        let est_w = if width_px.is_finite() && width_px > 0.0 {
            width_px
        } else {
            (text.chars().count() as f64) * font_size_px * 0.65
        };
        let text_rect = RectPx {
            x,
            y: y - font_size_px,
            width: est_w.max(font_size_px),
            height: font_size_px * 1.35,
        };
        if self.is_culled_aabb(transformed_rect_aabb(text_rect, &self.ctm)) {
            self.stats.commands_culled = self.stats.commands_culled.saturating_add(1);
            return;
        }

        // 1. Optional text background shading.
        if let Some(shade) = decorations.shade_color
            && shade.a > 0
        {
            self.compile_fill_rect(text_rect, &PaintBrush::Solid(shade));
        }

        let font_id = font_resource_id.map_or_else(
            || (fnv1a_64(font_family.as_bytes()) & 0xFFFF) as u16,
            |id| (id & 0xFFFF) as u16,
        );
        let scale = transform_average_scale(&self.ctm);
        let (tx, ty) = self.ctm.transform_point(x, y);
        let subpx_mode = GlyphSubpixelMode::from_subpixel_order(self.config.subpixel_order);

        // 2. Optional drop shadow pass.
        if let Some(shadow) = decorations.shadow
            && shadow.kind != TextShadowKind::None
            && shadow.color.a > 0
        {
            let sh_params = TextRunBatchParams {
                text,
                x: (tx + shadow.offset_x_px * f64::from(scale)) as f32 / scale,
                y: (ty + shadow.offset_y_px * f64::from(scale)) as f32 / scale,
                font_id,
                font_size_px: font_size_px as f32,
                width_px: est_w as f32,
                bold,
                italic,
                color: shadow.color,
                opacity: self.opacity,
                subpixel_mode: subpx_mode,
                device_scale: scale,
            };
            self.glyph_batcher.queue_text_run(
                self.atlas,
                self.tracker,
                &mut self.frame.atlas_uploads,
                &sh_params,
            );
        }

        // 3. Primary instanced glyph run.
        let run_params = TextRunBatchParams {
            text,
            x: (tx as f32) / scale,
            y: (ty as f32) / scale,
            font_id,
            font_size_px: font_size_px as f32,
            width_px: est_w as f32,
            bold,
            italic,
            color,
            opacity: self.opacity,
            subpixel_mode: subpx_mode,
            device_scale: scale,
        };
        self.glyph_batcher.queue_text_run(
            self.atlas,
            self.tracker,
            &mut self.frame.atlas_uploads,
            &run_params,
        );

        // 4. Optional underline / strikeout vector decorations.
        if let Some(ul) = decorations.underline
            && ul.style != UnderlineStyle::None
        {
            let uy = match ul.position {
                UnderlinePosition::Bottom => y + font_size_px * 0.14,
                UnderlinePosition::Center => y - font_size_px * 0.30,
                UnderlinePosition::Top => y - font_size_px * 0.88,
            };
            let lw = if ul.style == UnderlineStyle::Thick {
                (font_size_px * 0.10).max(1.2)
            } else {
                (font_size_px * 0.06).max(0.75)
            };
            let ul_border = match ul.style {
                UnderlineStyle::Double => BorderLineStyle::DoubleSlim,
                UnderlineStyle::Dotted => BorderLineStyle::Dot,
                UnderlineStyle::Dashed => BorderLineStyle::Dash,
                UnderlineStyle::DashDot => BorderLineStyle::DashDot,
                UnderlineStyle::DashDotDot => BorderLineStyle::DashDotDot,
                UnderlineStyle::Wave => BorderLineStyle::Wave,
                UnderlineStyle::DoubleWave => BorderLineStyle::DoubleWave,
                _ => BorderLineStyle::Solid,
            };
            self.compile_stroke_line(
                x,
                uy,
                x + est_w,
                uy,
                &StrokeStyle::solid(lw),
                ul.color.unwrap_or(color),
                ul_border,
            );
        }

        if let Some(so) = decorations.strikeout
            && so.style != StrikeoutStyle::None
        {
            let sy = y - font_size_px * 0.30;
            let lw = (font_size_px * 0.06).max(0.75);
            let so_border = match so.style {
                StrikeoutStyle::Double => BorderLineStyle::DoubleSlim,
                StrikeoutStyle::Dashed => BorderLineStyle::Dash,
                StrikeoutStyle::Dotted => BorderLineStyle::Dot,
                _ => BorderLineStyle::Solid,
            };
            self.compile_stroke_line(
                x,
                sy,
                x + est_w,
                sy,
                &StrokeStyle::solid(lw),
                so.color.unwrap_or(color),
                so_border,
            );
        }
    }

    fn compile_control_mark(&mut self, rect: RectPx, kind: ControlMarkKind, color: PaintColor) {
        let mut p = VectorPath::new();
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        match kind {
            ControlMarkKind::ParaEnd | ControlMarkKind::LineBreak => {
                p.move_to(rect.x + rect.width * 0.8, rect.y + rect.height * 0.2)
                    .line_to(rect.x + rect.width * 0.8, cy)
                    .line_to(rect.x + rect.width * 0.2, cy);
            }
            ControlMarkKind::Tab => {
                p.move_to(rect.x + rect.width * 0.15, cy)
                    .line_to(rect.x + rect.width * 0.85, cy);
            }
            ControlMarkKind::Space => {
                p.move_to(cx - 1.0, cy).line_to(cx + 1.0, cy);
            }
            ControlMarkKind::Field => {
                p = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
            }
        }
        let st = StrokeStyle {
            width: 1.0,
            cap: LineCap::Round,
            join: LineJoin::Round,
            ..StrokeStyle::solid(1.0)
        };
        self.compile_stroke_path(&p, &st, color);
    }
}

#[inline]
fn set_mesh_uv_to_world_pos(mesh: &mut TessMesh) {
    for v in &mut mesh.vertices {
        v.uv = v.pos;
    }
}

#[inline]
fn union_aabb(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[inline]
fn aabb_overlaps(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > b[0] && a[0] < b[2] && a[3] > b[1] && a[1] < b[3]
}

fn compute_glyph_batch_bounds(glyph_instances: &[f32], batch: &DrawBatch) -> [f32; 4] {
    let start = (batch.instance_offset as usize) * GLYPH_INSTANCE_STRIDE_FLOATS;
    let count = batch.instance_count as usize;
    let mut bounds = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for i in 0..count {
        let base = start + i * GLYPH_INSTANCE_STRIDE_FLOATS;
        if base + 4 > glyph_instances.len() {
            break;
        }
        let x = glyph_instances[base];
        let y = glyph_instances[base + 1];
        let w = glyph_instances[base + 2];
        let h = glyph_instances[base + 3];
        bounds[0] = bounds[0].min(x);
        bounds[1] = bounds[1].min(y);
        bounds[2] = bounds[2].max(x + w);
        bounds[3] = bounds[3].max(y + h);
    }
    if bounds[0].is_finite() {
        bounds
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// Safe painter's-order-preserving batch reordering & buffer compaction pass.
///
/// Within each uninterrupted non-stencil-write span, checks if a later batch `i` shares
/// identical GPU state with an earlier batch `j` AND has strictly disjoint world-space AABBs
/// with every intervening batch `(j+1..i)`. If so, moves `i` directly after `j` so they merge
/// into a single draw call, then compacts the vertex/index/instance buffers once at the end.
fn compact_non_overlapping_batches(
    frame: &mut CompiledGpuFrame,
    bounds: &[[f32; 4]],
    config: &GpuBridgeConfig,
) -> u32 {
    let n = frame.batches.len();
    if n <= 2 || n != bounds.len() {
        return 0;
    }

    let mut order: Vec<(DrawBatch, [f32; 4])> = frame
        .batches
        .iter()
        .copied()
        .zip(bounds.iter().copied())
        .collect();

    let mut reordered_any = false;
    let mut merges_gained = 0u32;

    let mut i = 1usize;
    while i < order.len() {
        let (cand_batch, cand_aabb) = order[i];
        if cand_batch.stencil_mode.is_write_pass() {
            i += 1;
            continue;
        }

        // Scan backward for a matching-state batch that we can legally slide behind without
        // crossing any stencil barrier or overlapping AABB.
        let mut target_pos: Option<usize> = None;
        let mut j = i;
        while j > 0 {
            j -= 1;
            let (prev_batch, prev_aabb) = order[j];
            if prev_batch.stencil_mode.is_write_pass() {
                break;
            }
            if prev_batch.same_state_key(&cand_batch) {
                if j + 1 < i {
                    target_pos = Some(j + 1);
                }
                break;
            }
            if aabb_overlaps(prev_aabb, cand_aabb) {
                break;
            }
        }

        if let Some(pos) = target_pos {
            let item = order.remove(i);
            order.insert(pos, item);
            reordered_any = true;
            merges_gained = merges_gained.saturating_add(1);
        }
        i += 1;
    }

    if !reordered_any {
        return 0;
    }

    let old_verts = std::mem::take(&mut frame.vertices);
    let old_indices = std::mem::take(&mut frame.indices);
    let old_instances = std::mem::take(&mut frame.glyph_instances);

    let mut new_verts: Vec<f32> = Vec::with_capacity(old_verts.len());
    let mut new_indices: Vec<u32> = Vec::with_capacity(old_indices.len());
    let mut new_instances: Vec<f32> = Vec::with_capacity(old_instances.len());
    let mut new_batches: Vec<DrawBatch> = Vec::with_capacity(order.len());
    let mut shared_unit_quad: Option<(u32, u32)> = None;

    for (mut batch, _) in order {
        if batch.pipeline.uses_instancing() {
            let (q_v_off, q_i_off) = match shared_unit_quad {
                Some(pair) => pair,
                None => {
                    let dst_v = (new_verts.len() / VERTEX_STRIDE_FLOATS) as u32;
                    let dst_i = new_indices.len() as u32;
                    let sv_start = (batch.vertex_offset as usize) * VERTEX_STRIDE_FLOATS;
                    let sv_end = sv_start + (batch.vertex_count as usize) * VERTEX_STRIDE_FLOATS;
                    if sv_end <= old_verts.len() {
                        new_verts.extend_from_slice(&old_verts[sv_start..sv_end]);
                    }
                    let si_start = batch.index_offset as usize;
                    let si_end = si_start + (batch.index_count as usize);
                    if si_end <= old_indices.len() {
                        for &idx in &old_indices[si_start..si_end] {
                            let rel = idx.saturating_sub(batch.vertex_offset);
                            new_indices.push(dst_v.saturating_add(rel));
                        }
                    }
                    shared_unit_quad = Some((dst_v, dst_i));
                    (dst_v, dst_i)
                }
            };
            let dst_inst = (new_instances.len() / GLYPH_INSTANCE_STRIDE_FLOATS) as u32;
            let src_start = (batch.instance_offset as usize) * GLYPH_INSTANCE_STRIDE_FLOATS;
            let src_end =
                src_start + (batch.instance_count as usize) * GLYPH_INSTANCE_STRIDE_FLOATS;
            if src_end <= old_instances.len() {
                new_instances.extend_from_slice(&old_instances[src_start..src_end]);
            }
            batch.vertex_offset = q_v_off;
            batch.index_offset = q_i_off;
            batch.instance_offset = dst_inst;
        } else {
            let dst_v = (new_verts.len() / VERTEX_STRIDE_FLOATS) as u32;
            let dst_i = new_indices.len() as u32;
            let sv_start = (batch.vertex_offset as usize) * VERTEX_STRIDE_FLOATS;
            let sv_end = sv_start + (batch.vertex_count as usize) * VERTEX_STRIDE_FLOATS;
            if sv_end <= old_verts.len() {
                new_verts.extend_from_slice(&old_verts[sv_start..sv_end]);
            }
            let si_start = batch.index_offset as usize;
            let si_end = si_start + (batch.index_count as usize);
            if si_end <= old_indices.len() {
                for &idx in &old_indices[si_start..si_end] {
                    let rel = idx.saturating_sub(batch.vertex_offset);
                    new_indices.push(dst_v.saturating_add(rel));
                }
            }
            batch.vertex_offset = dst_v;
            batch.index_offset = dst_i;
        }

        if let Some(prev) = new_batches.last_mut()
            && prev.can_merge_with(
                &batch,
                config.max_vertices_per_batch,
                config.max_indices_per_batch,
            )
        {
            prev.merge_from(&batch);
        } else {
            new_batches.push(batch);
        }
    }

    frame.vertices = new_verts;
    frame.indices = new_indices;
    frame.glyph_instances = new_instances;
    frame.batches = new_batches;
    merges_gained
}

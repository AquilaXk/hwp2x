//! Instanced glyph quad batcher connecting [`GlyphAtlas`] skyline rects into compact
//! 10-float GPU instance streams with quarter-pixel snapping and delta dirty-rect uploads.
//!
//! Each glyph instance is packed tightly as 10 `f32` values (40 bytes, 4-byte aligned for
//! zero-copy WASM→JS `Float32Array` transfer):
//! `[x, y, w, h, u0, v0, u1, v1, rgba_u32_bits, subpixel_mode_bits]`.
//!
//! Paired with [`DeltaAtlasTracker`], multi-frame text rendering uploads only newly inserted
//! or repacked glyph sub-rectangles to WebGL2 (`texSubImage2D`) / WebGPU (`queue.writeTexture`),
//! eliminating full-atlas stall spikes during scrolling and editing.

use crate::paint::commands::PaintColor;
use crate::paint::engine::subpixel::SubpixelOrder;
use crate::paint::glyph_atlas::{AtlasEntry, GlyphAtlas, GlyphAtlasKey};
use crate::renderer::canvas_bridge::{
    AtlasUploadQueue, CompiledGpuFrame, DrawBatch, GpuBlendState, GpuPipelineKind,
    NO_UNIFORM_INDEX, StencilOpMode, VERTEX_STRIDE_FLOATS, VFLAG_SDF_GLYPH, VFLAG_SUBPIXEL_LCD,
    f32_bits_to_rgba_u32, pack_paint_color, pack_vertex_flags, rgba_u32_to_f32_bits,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

/// Number of `f32` elements per packed GPU glyph instance:
/// `[x, y, w, h, u0, v0, u1, v1, rgba_u32_bits, subpixel_mode_bits]`.
pub const GLYPH_INSTANCE_STRIDE_FLOATS: usize = 10;

/// Byte size of one packed GPU glyph instance (`10 * 4 = 40` bytes).
pub const GLYPH_INSTANCE_STRIDE_BYTES: usize = GLYPH_INSTANCE_STRIDE_FLOATS * 4;

/// Shader reconstruction mode encoded in the low 4 bits of `subpixel_mode`.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GlyphSubpixelMode {
    /// Standard single-channel A8 coverage alpha atlas.
    #[default]
    GrayscaleAlpha = 0,
    /// Single-channel signed-distance field (SDF) glyph atlas for arbitrary zoom levels.
    SdfSingleChannel = 1,
    /// 3× horizontal RGB LCD subpixel coverage filtering.
    LcdRgb = 2,
    /// 3× horizontal BGR LCD subpixel coverage filtering.
    LcdBgr = 3,
}

impl GlyphSubpixelMode {
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v & 0x0F {
            0 => Some(Self::GrayscaleAlpha),
            1 => Some(Self::SdfSingleChannel),
            2 => Some(Self::LcdRgb),
            3 => Some(Self::LcdBgr),
            _ => None,
        }
    }

    #[inline]
    pub const fn from_subpixel_order(order: SubpixelOrder) -> Self {
        match order {
            SubpixelOrder::Rgb => Self::LcdRgb,
            SubpixelOrder::Bgr => Self::LcdBgr,
            SubpixelOrder::Grayscale => Self::GrayscaleAlpha,
        }
    }
}

/// Bit-pack `(mode, subpx_x, subpx_y, glyph_flags)` into the 32-bit `subpixel_mode` word:
/// `mode:4 | subpx_x:2 | subpx_y:2 | glyph_flags:14 | reserved:10`.
#[inline]
pub const fn pack_subpixel_mode_word(
    mode: GlyphSubpixelMode,
    subpx_x: u8,
    subpx_y: u8,
    glyph_flags: u16,
) -> u32 {
    (mode.as_u32() & 0x0F)
        | (((subpx_x as u32) & 0x03) << 4)
        | (((subpx_y as u32) & 0x03) << 6)
        | (((glyph_flags as u32) & 0x3FFF) << 8)
}

/// Unpack a 32-bit `subpixel_mode` word back into `(mode, subpx_x, subpx_y, glyph_flags)`.
#[inline]
pub const fn unpack_subpixel_mode_word(word: u32) -> (GlyphSubpixelMode, u8, u8, u16) {
    let mode = match word & 0x0F {
        1 => GlyphSubpixelMode::SdfSingleChannel,
        2 => GlyphSubpixelMode::LcdRgb,
        3 => GlyphSubpixelMode::LcdBgr,
        _ => GlyphSubpixelMode::GrayscaleAlpha,
    };
    let subpx_x = ((word >> 4) & 0x03) as u8;
    let subpx_y = ((word >> 6) & 0x03) as u8;
    let flags = ((word >> 8) & 0x3FFF) as u16;
    (mode, subpx_x, subpx_y, flags)
}

/// Compute subpixel-snapped device coordinates and quarter-pixel bins for a placed glyph.
///
/// Horizontal origin snaps to the nearest 1/4-pixel bin (`0.00, 0.25, 0.50, 0.75`) matching
/// [`GlyphAtlasKey::subpixel_bin`], while vertical baseline snaps to the nearest integer
/// device pixel to keep horizontal strokes and CJK stems razor sharp.
///
/// Returns `(snapped_x, snapped_y, subpx_x_bin, subpx_y_bin)`.
#[inline]
pub fn snap_glyph_position(
    pen_x: f32,
    pen_y: f32,
    bearing_x: i16,
    bearing_y: i16,
    scale: f32,
) -> (f32, f32, u8, u8) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let raw_x = if pen_x.is_finite() { pen_x } else { 0.0 } + f32::from(bearing_x) * s;
    let raw_y = if pen_y.is_finite() { pen_y } else { 0.0 } + f32::from(bearing_y) * s;

    // Quarter-pixel snap horizontally: floor to integer + quantized 0.25 step.
    let qx = (raw_x * 4.0).round();
    let snapped_x = qx * 0.25;
    let subpx_x = GlyphAtlasKey::subpixel_bin(snapped_x);

    // Integer pixel snap vertically for crisp baselines.
    let snapped_y = raw_y.round();
    let subpx_y = 0u8;

    (snapped_x, snapped_y, subpx_x, subpx_y)
}

/// Strongly typed representation of one 10-float packed GPU glyph quad instance.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphInstance {
    pub page_index: u16,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
    pub rgba: u32,
    pub subpixel_mode: u32,
}

impl GlyphInstance {
    /// Construct a [`GlyphInstance`] directly from an [`AtlasEntry`] and target device position.
    #[allow(clippy::too_many_arguments)]
    pub fn from_atlas_entry(
        entry: AtlasEntry,
        page_width: u16,
        page_height: u16,
        pen_x: f32,
        pen_y: f32,
        scale: f32,
        rgba: u32,
        mode: GlyphSubpixelMode,
        glyph_flags: u16,
    ) -> Self {
        let inv_w = 1.0 / f32::from(page_width.max(1));
        let inv_h = 1.0 / f32::from(page_height.max(1));
        let (sx, sy, subpx_x, subpx_y) =
            snap_glyph_position(pen_x, pen_y, entry.bearing_x, entry.bearing_y, scale);
        let eff_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let u0 = f32::from(entry.x) * inv_w;
        let v0 = f32::from(entry.y) * inv_h;
        let u1 = f32::from(entry.x.saturating_add(entry.w)) * inv_w;
        let v1 = f32::from(entry.y.saturating_add(entry.h)) * inv_h;
        Self {
            page_index: entry.page_index,
            x: sx,
            y: sy,
            w: f32::from(entry.w) * eff_scale,
            h: f32::from(entry.h) * eff_scale,
            u0,
            v0,
            u1,
            v1,
            rgba,
            subpixel_mode: pack_subpixel_mode_word(mode, subpx_x, subpx_y, glyph_flags),
        }
    }

    /// Pack this instance as 10 contiguous `f32` values into `dst`:
    /// `[x, y, w, h, u0, v0, u1, v1, rgba_u32_bits, subpixel_mode_bits]`.
    #[inline]
    pub fn pack_into(&self, dst: &mut Vec<f32>) {
        dst.reserve(GLYPH_INSTANCE_STRIDE_FLOATS);
        dst.push(self.x);
        dst.push(self.y);
        dst.push(self.w);
        dst.push(self.h);
        dst.push(self.u0);
        dst.push(self.v0);
        dst.push(self.u1);
        dst.push(self.v1);
        dst.push(rgba_u32_to_f32_bits(self.rgba));
        dst.push(f32::from_bits(self.subpixel_mode));
    }

    /// Unpack a 10-float slice back into a [`GlyphInstance`] (with `page_index` supplied by caller).
    pub fn unpack_from(slice: &[f32], page_index: u16) -> Option<Self> {
        if slice.len() < GLYPH_INSTANCE_STRIDE_FLOATS {
            return None;
        }
        Some(Self {
            page_index,
            x: slice[0],
            y: slice[1],
            w: slice[2],
            h: slice[3],
            u0: slice[4],
            v0: slice[5],
            u1: slice[6],
            v1: slice[7],
            rgba: f32_bits_to_rgba_u32(slice[8]),
            subpixel_mode: slice[9].to_bits(),
        })
    }

    /// Return the unpacked `(mode, subpx_x, subpx_y, glyph_flags)` metadata from `subpixel_mode`.
    #[inline]
    pub const fn decoded_subpixel_mode(&self) -> (GlyphSubpixelMode, u8, u8, u16) {
        unpack_subpixel_mode_word(self.subpixel_mode)
    }
}

/// Request describing a single shaped/positioned glyph to batch into the GPU instance stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedGlyphRequest {
    pub key: GlyphAtlasKey,
    pub pen_x: f32,
    pub pen_y: f32,
    pub color: PaintColor,
    pub opacity: f32,
    pub scale: f32,
    pub subpixel_mode: GlyphSubpixelMode,
}

impl PlacedGlyphRequest {
    pub const fn new(
        key: GlyphAtlasKey,
        pen_x: f32,
        pen_y: f32,
        color: PaintColor,
        opacity: f32,
        subpixel_mode: GlyphSubpixelMode,
    ) -> Self {
        Self {
            key,
            pen_x,
            pen_y,
            color,
            opacity,
            scale: 1.0,
            subpixel_mode,
        }
    }
}

/// Parameters for queuing an entire `PaintCommand::DrawText` run into the glyph batcher.
#[derive(Debug, Clone)]
pub struct TextRunBatchParams<'a> {
    pub text: &'a str,
    pub x: f32,
    pub y: f32,
    pub font_id: u16,
    pub font_size_px: f32,
    pub width_px: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: PaintColor,
    pub opacity: f32,
    pub subpixel_mode: GlyphSubpixelMode,
    pub device_scale: f32,
}

/// Snapshot of a glyph slot already uploaded to the GPU atlas texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UploadedGlyphSlot {
    page_index: u16,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

/// Stateful delta tracker recording which [`GlyphAtlas`] entries have already been uploaded
/// to GPU texture memory so subsequent frames emit zero redundant `texSubImage2D` uploads.
#[derive(Debug, Clone, Default)]
pub struct DeltaAtlasTracker {
    uploaded: HashMap<GlyphAtlasKey, UploadedGlyphSlot>,
    last_compactions: u64,
    last_evictions: u64,
    total_dirty_emitted: u64,
    total_cache_skipped: u64,
}

impl DeltaAtlasTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all GPU upload state (e.g., after WebGL context loss or WebGPU device reset).
    pub fn reset(&mut self) {
        self.uploaded.clear();
        self.last_compactions = 0;
        self.last_evictions = 0;
    }

    #[inline]
    pub fn uploaded_entry_count(&self) -> usize {
        self.uploaded.len()
    }

    #[inline]
    pub const fn total_dirty_emitted(&self) -> u64 {
        self.total_dirty_emitted
    }

    #[inline]
    pub const fn total_cache_skipped(&self) -> u64 {
        self.total_cache_skipped
    }

    /// Synchronize with `atlas.stats()`: if atlas compaction or LRU page eviction occurred since
    /// the last frame, prune invalidated GPU slot records so relocated glyphs re-upload cleanly.
    pub fn sync_with_atlas(&mut self, atlas: &GlyphAtlas) {
        let stats = atlas.stats();
        if stats.compactions != self.last_compactions || stats.evictions != self.last_evictions {
            self.uploaded.retain(|&key, slot| {
                atlas.peek(key).is_some_and(|e| {
                    e.page_index == slot.page_index
                        && e.x == slot.x
                        && e.y == slot.y
                        && e.w == slot.w
                        && e.h == slot.h
                })
            });
            self.last_compactions = stats.compactions;
            self.last_evictions = stats.evictions;
        }
    }

    /// Check whether `(key, entry)` needs to be uploaded to GPU memory; if so, extract its
    /// tightly packed A8 coverage pixels from `atlas`, enqueue an [`AtlasDirtyRect`] into
    /// `queue`, and return `true`. Returns `false` if already resident at the exact same slot.
    pub fn record_if_dirty(
        &mut self,
        atlas: &GlyphAtlas,
        key: GlyphAtlasKey,
        entry: AtlasEntry,
        queue: &mut AtlasUploadQueue,
    ) -> bool {
        if entry.w == 0 || entry.h == 0 {
            return false;
        }
        let slot = UploadedGlyphSlot {
            page_index: entry.page_index,
            x: entry.x,
            y: entry.y,
            w: entry.w,
            h: entry.h,
        };
        if self.uploaded.get(&key) == Some(&slot) {
            self.total_cache_skipped = self.total_cache_skipped.saturating_add(1);
            return false;
        }

        let Some(page_pixels) = atlas.page_pixels(usize::from(entry.page_index)) else {
            return false;
        };
        let stride = usize::from(atlas.page_width());
        let w_us = usize::from(entry.w);
        let h_us = usize::from(entry.h);
        let mut patch = Vec::with_capacity(w_us.saturating_mul(h_us));
        for row in 0..h_us {
            let src_start = (usize::from(entry.y) + row) * stride + usize::from(entry.x);
            let src_end = src_start + w_us;
            if src_end <= page_pixels.len() {
                patch.extend_from_slice(&page_pixels[src_start..src_end]);
            } else {
                patch.resize(patch.len() + w_us, 0u8);
            }
        }

        queue.page_width = atlas.page_width();
        queue.page_height = atlas.page_height();
        queue.atlas_generation = atlas.generation();
        queue.push_rect(
            entry.page_index,
            entry.x,
            entry.y,
            entry.w,
            entry.h,
            entry.last_used_generation,
            &patch,
        );

        self.uploaded.insert(key, slot);
        self.total_dirty_emitted = self.total_dirty_emitted.saturating_add(1);
        true
    }
}

/// Telemetry reported by [`GlyphBatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphBatcherStats {
    pub queued_instances: u32,
    pub flushed_instances: u32,
    pub flushed_batches: u32,
    pub dirty_rects_recorded: u32,
    pub skipped_whitespace_glyphs: u32,
    pub synthetic_glyphs_rasterized: u32,
}

/// Instanced glyph quad batcher grouping positioned [`GlyphInstance`]s by atlas page index
/// and flushing them into [`CompiledGpuFrame::glyph_instances`] + `SdfGlyphQuads` draw batches.
#[derive(Debug, Clone, Default)]
pub struct GlyphBatcher {
    /// Pending glyph instances partitioned by `page_index` for minimal texture switching.
    by_page: BTreeMap<u16, Vec<GlyphInstance>>,
    /// Cached shared unit-quad `(vertex_offset, index_offset)` in the current frame, if emitted.
    unit_quad_binding: Option<(u32, u32)>,
    stats: GlyphBatcherStats,
}

impl GlyphBatcher {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.by_page.values().all(Vec::is_empty)
    }

    #[inline]
    pub fn pending_count(&self) -> usize {
        self.by_page.values().map(Vec::len).sum()
    }

    #[inline]
    pub const fn stats(&self) -> GlyphBatcherStats {
        self.stats
    }

    /// Clear pending glyph queues and reset unit-quad frame binding for a new frame.
    pub fn begin_frame(&mut self) {
        self.by_page.clear();
        self.unit_quad_binding = None;
        self.stats = GlyphBatcherStats::default();
    }

    /// Queue a known [`AtlasEntry`] into the instanced glyph stream and record a delta dirty rect
    /// if the glyph is not yet resident in GPU atlas memory.
    pub fn queue_entry(
        &mut self,
        atlas: &GlyphAtlas,
        tracker: &mut DeltaAtlasTracker,
        upload_queue: &mut AtlasUploadQueue,
        key: GlyphAtlasKey,
        entry: AtlasEntry,
        req: &PlacedGlyphRequest,
    ) -> bool {
        if entry.w == 0 || entry.h == 0 || req.color.a == 0 || req.opacity <= 0.0 {
            self.stats.skipped_whitespace_glyphs =
                self.stats.skipped_whitespace_glyphs.saturating_add(1);
            return false;
        }

        if tracker.record_if_dirty(atlas, key, entry, upload_queue) {
            self.stats.dirty_rects_recorded = self.stats.dirty_rects_recorded.saturating_add(1);
        }

        let rgba = pack_paint_color(req.color, req.opacity);
        let inst = GlyphInstance::from_atlas_entry(
            entry,
            atlas.page_width(),
            atlas.page_height(),
            req.pen_x,
            req.pen_y,
            req.scale,
            rgba,
            req.subpixel_mode,
            key.flags(),
        );
        self.by_page.entry(entry.page_index).or_default().push(inst);
        self.stats.queued_instances = self.stats.queued_instances.saturating_add(1);
        true
    }

    /// Look up `req.key` in `atlas` (bumping LRU generation) and queue it if cached.
    pub fn queue_lookup(
        &mut self,
        atlas: &mut GlyphAtlas,
        tracker: &mut DeltaAtlasTracker,
        upload_queue: &mut AtlasUploadQueue,
        req: &PlacedGlyphRequest,
    ) -> bool {
        tracker.sync_with_atlas(atlas);
        let Some(entry) = atlas.get(req.key) else {
            return false;
        };
        self.queue_entry(atlas, tracker, upload_queue, req.key, entry, req)
    }

    /// Queue an entire `DrawText` run into the instanced glyph stream, inserting deterministic
    /// analytical A8 coverage bitmaps into `atlas` on cache misses so GPU text batching and
    /// delta dirty-rect uploads operate end-to-end without external font file I/O.
    pub fn queue_text_run(
        &mut self,
        atlas: &mut GlyphAtlas,
        tracker: &mut DeltaAtlasTracker,
        upload_queue: &mut AtlasUploadQueue,
        params: &TextRunBatchParams<'_>,
    ) -> usize {
        if params.text.is_empty()
            || !params.font_size_px.is_finite()
            || params.font_size_px <= 0.0
            || params.color.a == 0
            || params.opacity <= 0.0
        {
            return 0;
        }

        tracker.sync_with_atlas(atlas);

        let scale = if params.device_scale.is_finite() && params.device_scale > 0.0 {
            params.device_scale
        } else {
            1.0
        };
        let dev_size = (params.font_size_px * scale).clamp(4.0, 256.0);
        let mut flags = 0u16;
        if params.bold {
            flags |= GlyphAtlasKey::FLAG_SYNTH_BOLD;
        }
        if params.italic {
            flags |= GlyphAtlasKey::FLAG_SYNTH_ITALIC;
        }

        let char_count = params.text.chars().count().max(1);
        let fallback_step = if params.width_px.is_finite() && params.width_px > 0.0 {
            (params.width_px * scale) / (char_count as f32)
        } else {
            dev_size * 0.62
        };

        let mut pen_x = params.x * scale;
        let pen_y = params.y * scale;
        let mut queued = 0usize;

        for ch in params.text.chars() {
            let advance = estimate_char_advance(ch, dev_size, fallback_step);
            if ch.is_whitespace() || ch.is_control() {
                self.stats.skipped_whitespace_glyphs =
                    self.stats.skipped_whitespace_glyphs.saturating_add(1);
                pen_x += advance;
                continue;
            }

            let gid = (u32::from(ch) & 0xFFFF) as u16;
            let snapped_pen_x = (pen_x * 4.0).round() * 0.25;
            let key = GlyphAtlasKey::from_device_metrics(
                params.font_id,
                gid,
                dev_size,
                snapped_pen_x,
                pen_y.round(),
                flags,
            );

            let entry = if let Some(hit) = atlas.get(key) {
                hit
            } else {
                let (gw, gh, bx, by, bitmap) =
                    synthesize_analytical_glyph_alpha(ch, dev_size, params.bold, params.italic);
                self.stats.synthetic_glyphs_rasterized =
                    self.stats.synthetic_glyphs_rasterized.saturating_add(1);
                match atlas.insert(key, gw, gh, bx, by, &bitmap) {
                    Some(inserted) => {
                        tracker.sync_with_atlas(atlas);
                        inserted
                    }
                    None => {
                        pen_x += advance;
                        continue;
                    }
                }
            };

            let req = PlacedGlyphRequest {
                key,
                pen_x: snapped_pen_x,
                pen_y,
                color: params.color,
                opacity: params.opacity,
                scale: 1.0,
                subpixel_mode: params.subpixel_mode,
            };
            if self.queue_entry(atlas, tracker, upload_queue, key, entry, &req) {
                queued += 1;
            }
            pen_x += advance;
        }

        queued
    }

    /// Flush all pending glyph instances into `frame.glyph_instances`, emitting one instanced
    /// [`GpuPipelineKind::SdfGlyphQuads`] [`DrawBatch`] per atlas page referenced.
    ///
    /// Returns the number of draw batches emitted.
    pub fn flush_into_frame(
        &mut self,
        frame: &mut CompiledGpuFrame,
        scissor_index: u32,
        blend_mode: GpuBlendState,
        stencil_mode: StencilOpMode,
        stencil_ref: u8,
    ) -> usize {
        if self.is_empty() {
            return 0;
        }

        let (quad_v_off, quad_i_off) = self.ensure_unit_quad(frame);
        let mut emitted_batches = 0usize;

        let pages = std::mem::take(&mut self.by_page);
        for (page_index, instances) in pages {
            if instances.is_empty() {
                continue;
            }
            let inst_offset = frame.glyph_instance_count();
            let inst_count = instances.len() as u32;
            frame
                .glyph_instances
                .reserve(instances.len() * GLYPH_INSTANCE_STRIDE_FLOATS);
            for inst in &instances {
                inst.pack_into(&mut frame.glyph_instances);
            }

            frame.batches.push(DrawBatch {
                pipeline: GpuPipelineKind::SdfGlyphQuads,
                blend_mode,
                scissor_index,
                stencil_mode,
                stencil_ref,
                texture_id: u32::from(page_index),
                uniform_index: NO_UNIFORM_INDEX,
                vertex_offset: quad_v_off,
                vertex_count: 4,
                index_offset: quad_i_off,
                index_count: 6,
                instance_offset: inst_offset,
                instance_count: inst_count,
                primitive_count: inst_count,
            });

            self.stats.flushed_instances = self.stats.flushed_instances.saturating_add(inst_count);
            self.stats.flushed_batches = self.stats.flushed_batches.saturating_add(1);
            emitted_batches += 1;
        }

        emitted_batches
    }

    /// Lazily emit the shared unit quad (`[0..1] × [0..1]`, 4 vertices, 6 indices) used by
    /// hardware instanced `SdfGlyphQuads` draw calls (`drawElementsInstanced`).
    fn ensure_unit_quad(&mut self, frame: &mut CompiledGpuFrame) -> (u32, u32) {
        if let Some(binding) = self.unit_quad_binding {
            return binding;
        }
        let v_off = (frame.vertices.len() / VERTEX_STRIDE_FLOATS) as u32;
        let i_off = frame.indices.len() as u32;
        let white = rgba_u32_to_f32_bits(0xFFFF_FFFF);
        let flags = pack_vertex_flags(VFLAG_SDF_GLYPH | VFLAG_SUBPIXEL_LCD);
        let corners: [(f32, f32); 4] = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];
        frame.vertices.reserve(4 * VERTEX_STRIDE_FLOATS);
        for (x, y) in corners {
            frame.vertices.push(x);
            frame.vertices.push(y);
            frame.vertices.push(x);
            frame.vertices.push(y);
            frame.vertices.push(white);
            frame.vertices.push(flags);
        }
        frame.indices.extend_from_slice(&[
            v_off,
            v_off + 1,
            v_off + 2,
            v_off,
            v_off + 2,
            v_off + 3,
        ]);
        self.unit_quad_binding = Some((v_off, i_off));
        (v_off, i_off)
    }
}

/// Estimate horizontal glyph advance for Hangul/CJK full-width vs Latin/ASCII characters.
#[inline]
fn estimate_char_advance(ch: char, dev_size: f32, fallback_step: f32) -> f32 {
    let cp = u32::from(ch);
    let is_wide = (0x1100..=0x11FF).contains(&cp)
        || (0x3000..=0x9FFF).contains(&cp)
        || (0xAC00..=0xD7AF).contains(&cp)
        || (0xF900..=0xFAFF).contains(&cp)
        || (0xFF01..=0xFF60).contains(&cp);
    if is_wide {
        dev_size.max(fallback_step * 0.85)
    } else if ch == ' ' {
        dev_size * 0.30
    } else {
        fallback_step.clamp(dev_size * 0.35, dev_size * 0.90)
    }
}

/// Deterministic analytical A8 coverage rasterizer for fallback glyph caching when no external
/// font outline rasterizer was pre-loaded into [`GlyphAtlas`].
///
/// Produces crisp, reproducible anti-aliased stem/frame A8 bitmaps with accurate ascent/descent
/// bearings so atlas packing, UV computation, and delta dirty-rect uploads work identically
/// in headless WASM and unit tests.
fn synthesize_analytical_glyph_alpha(
    ch: char,
    dev_size: f32,
    bold: bool,
    italic: bool,
) -> (u16, u16, i16, i16, Vec<u8>) {
    let cp = u32::from(ch);
    let is_wide = (0x3000..=0x9FFF).contains(&cp) || (0xAC00..=0xD7AF).contains(&cp);
    let width_ratio = if is_wide { 0.86 } else { 0.56 };
    let w = (dev_size * width_ratio).round().clamp(4.0, 128.0) as u16;
    let h = (dev_size * 0.82).round().clamp(4.0, 128.0) as u16;
    let bearing_x = 1i16;
    let bearing_y = -((f32::from(h) * 0.82).round() as i16);

    let w_us = usize::from(w);
    let h_us = usize::from(h);
    let mut alpha = vec![0u8; w_us * h_us];

    let stroke = if bold {
        (dev_size * 0.14).max(1.5)
    } else {
        (dev_size * 0.09).max(1.0)
    };
    let shear = if italic { 0.18f32 } else { 0.0 };
    let seed = cp.wrapping_mul(2_654_435_761);
    let has_mid_bar = (seed & 1) == 0;
    let has_center_stem = ((seed >> 1) & 1) == 0;

    let wf = f32::from(w);
    let hf = f32::from(h);

    for py in 0..h_us {
        let fy = (py as f32) + 0.5;
        let ny = fy / hf;
        let skew_shift = (0.5 - ny) * hf * shear;
        for px in 0..w_us {
            let fx = (px as f32) + 0.5 - skew_shift;
            // Distance to outer glyph bounding frame (left/right stems, top/bottom bars).
            let d_left = (fx - stroke * 0.6).abs();
            let d_right = ((wf - stroke * 0.6) - fx).abs();
            let d_top = (fy - stroke * 0.6).abs();
            let d_bot = ((hf - stroke * 0.6) - fy).abs();
            let mut dist = d_left.min(d_right).min(d_top).min(d_bot);

            if has_mid_bar {
                dist = dist.min((fy - hf * 0.5).abs());
            }
            if has_center_stem {
                dist = dist.min((fx - wf * 0.5).abs());
            }

            // Smooth 1 px signed-distance coverage ramp.
            let half_s = stroke * 0.5;
            let cov = (half_s + 0.5 - dist).clamp(0.0, 1.0);
            alpha[py * w_us + px] = (cov * 255.0).round() as u8;
        }
    }

    (w, h, bearing_x, bearing_y, alpha)
}

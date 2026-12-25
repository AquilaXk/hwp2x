//! 256×256 tile-binning rasterizer, incremental dirty-tile cache, and lock-free parallel
//! tile scheduler (`AtomicUsize` work queue).
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe:
//! - On native targets (`#[cfg(not(target_arch = "wasm32"))]`), tiles are claimed dynamically from
//!   a lock-free [`AtomicUsize`] work queue across scoped worker threads (`std::thread::scope`).
//! - On `wasm32` targets, the exact same work queue executes deterministically on the single thread.
//!
//! Produces pixel-exact equivalence with full-frame [`SoftwareRasterizer`] for all transforms,
//! vector paths, clips, gradients, hatches, images, and isolated opacity/blend layers, while
//! optionally activating HiDPI LCD subpixel text rasterization for [`PaintCommand::DrawGlyphOutline`].

use crate::paint::optimize::{
    CommandInkBounds, command_proven_ink_aabb, command_tile_bounds, rect_intersection,
    rect_is_finite,
};
use crate::paint::tiles::{DirtyTiles, TILE_SIZE_PX, TileGrid, TileMask, diff_grids};
use crate::paint::tree::is_command_editor_only;
use crate::paint::{
    BlendMode, ClipShape, FillRule, LayerNode, PaintColor, PaintCommand, PaintPlane, RenderProfile,
    ResourceArena, SceneLayerTree, Transform2D,
};
use crate::renderer::png_pro::subpixel_text::{
    LcdFilterKernel, SubpixelGlyphRasterizer, SubpixelLayout,
};
use crate::renderer::raster_2d::{ImageFilterMode, SoftwareRasterizer};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Default tile size in device pixels (`256 × 256`), matching [`crate::paint::tiles::TILE_SIZE_PX`].
pub const DEFAULT_TILE_SIZE: u32 = TILE_SIZE_PX;

/// Pixel apron added to command AABBs in device pixels during tile binning so anti-aliased
/// edges and 5-tap LCD subpixel filter tails across tile boundaries are never culled.
const TILE_BIN_APRON_PX: f64 = 2.5;

/// Runtime configuration for tile-binned parallel rasterization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileRasterConfig {
    /// Target canvas width in device pixels (after DPI & supersample scaling).
    pub width: u32,
    /// Target canvas height in device pixels (after DPI & supersample scaling).
    pub height: u32,
    /// Uniform scale factor from CSS pixels to device raster pixels (`(dpi / 96.0) * supersample`).
    pub scale: f64,
    /// Tile edge length in device pixels (defaults to `256`).
    pub tile_size: u32,
    /// Background clear color for every tile before painting commands.
    pub background: PaintColor,
    /// LCD subpixel text layout (`None` uses standard grayscale AA via `SoftwareRasterizer`).
    pub subpixel_layout: SubpixelLayout,
    /// 5-tap FIR filter kernel when `subpixel_layout.is_lcd()` is `true`.
    pub lcd_filter: LcdFilterKernel,
    /// Maximum worker threads on native targets (`None` = auto-detect available parallelism).
    pub max_threads: Option<usize>,
    /// Enable multi-threaded execution on native targets (`false` forces deterministic sequential).
    pub enable_parallel: bool,
    /// Bilinear vs nearest image sampling mode.
    pub bilinear_images: bool,
}

impl Default for TileRasterConfig {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            scale: 1.0,
            tile_size: DEFAULT_TILE_SIZE,
            background: PaintColor::WHITE,
            subpixel_layout: SubpixelLayout::None,
            lcd_filter: LcdFilterKernel::default(),
            max_threads: None,
            enable_parallel: true,
            bilinear_images: true,
        }
    }
}

impl TileRasterConfig {
    /// Build a tile raster config sized to `tree` at `scale`.
    pub fn for_scene(tree: &SceneLayerTree, scale: f64, background: PaintColor) -> Self {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let w = (tree.width_px * s).ceil().max(1.0) as u32;
        let h = (tree.height_px * s).ceil().max(1.0) as u32;
        Self {
            width: w,
            height: h,
            scale: s,
            tile_size: DEFAULT_TILE_SIZE,
            background,
            ..Self::default()
        }
    }

    #[inline]
    pub fn effective_tile_size(&self) -> u32 {
        self.tile_size.max(16)
    }

    #[inline]
    pub fn grid_dims(&self) -> (u32, u32) {
        let ts = self.effective_tile_size();
        let cols = self.width.max(1).div_ceil(ts).max(1);
        let rows = self.height.max(1).div_ceil(ts).max(1);
        (cols, rows)
    }
}

/// Compact per-tile execution instruction referencing the shared immutable command table.
#[derive(Debug, Clone)]
pub enum TileOp {
    /// Set the tile rasterizer's CTM to `tile_origin_xform * world_ctm`.
    SetWorldTransform(Transform2D),
    /// Push a clip shape (evaluated under the immediately preceding transform).
    PushClip {
        shape: ClipShape,
        world_ctm: Transform2D,
    },
    /// Pop the most recent clip shape.
    PopClip,
    /// Push an isolated offscreen compositing layer.
    PushOpacity { opacity: f32, blend_mode: BlendMode },
    /// Pop and composite the active offscreen layer.
    PopOpacity,
    /// Execute shared `PaintCommand` at `cmd_index` under `world_ctm`.
    DrawCmd {
        cmd_index: usize,
        world_ctm: Transform2D,
    },
}

/// Command list and geometry for a single 256×256 tile `(tx, ty)`.
#[derive(Debug, Clone)]
pub struct TileBin {
    pub tile_index: usize,
    pub tx: u32,
    pub ty: u32,
    pub x0: u32,
    pub y0: u32,
    pub width: u32,
    pub height: u32,
    pub ops: Vec<TileOp>,
    pub draw_count: usize,
}

impl TileBin {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.draw_count == 0
    }
}

/// Complete tile-binned representation of a [`SceneLayerTree`] for zero-clone parallel execution.
#[derive(Debug, Clone)]
pub struct TileBinnedScene {
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub tile_size: u32,
    pub cols: u32,
    pub rows: u32,
    /// Shared immutable draw-command arena indexed by [`TileOp::DrawCmd`].
    pub commands: Vec<PaintCommand>,
    /// Per-command AABB tile bitmask (`len == commands.len()`).
    pub command_masks: Vec<TileMask>,
    /// Per-tile balanced command lists (`len == cols * rows`).
    pub tiles: Vec<TileBin>,
    /// Total draw commands binned across the scene.
    pub total_draw_commands: usize,
}

impl TileBinnedScene {
    /// Bin a [`SceneLayerTree`] into per-tile command lists via conservative AABB [`TileMask`]s.
    pub fn from_scene_tree(tree: &SceneLayerTree, config: &TileRasterConfig) -> Self {
        let width = config.width.max(1);
        let height = config.height.max(1);
        let scale = if config.scale.is_finite() && config.scale > 0.0 {
            config.scale
        } else {
            1.0
        };
        let tile_size = config.effective_tile_size();
        let cols = width.div_ceil(tile_size).max(1);
        let rows = height.div_ceil(tile_size).max(1);
        let tile_count = (cols as usize).saturating_mul(rows as usize);

        let mut tiles = Vec::with_capacity(tile_count);
        for ty in 0..rows {
            let y0 = ty.saturating_mul(tile_size);
            let th = height.saturating_sub(y0).min(tile_size);
            for tx in 0..cols {
                let x0 = tx.saturating_mul(tile_size);
                let tw = width.saturating_sub(x0).min(tile_size);
                let tile_index = (ty as usize) * (cols as usize) + (tx as usize);
                tiles.push(TileBin {
                    tile_index,
                    tx,
                    ty,
                    x0,
                    y0,
                    width: tw,
                    height: th,
                    ops: Vec::new(),
                    draw_count: 0,
                });
            }
        }

        let page_clip = if tree.width_px.is_finite()
            && tree.height_px.is_finite()
            && tree.width_px > 0.0
            && tree.height_px > 0.0
        {
            Some(RectPx {
                x: 0.0,
                y: 0.0,
                width: tree.width_px,
                height: tree.height_px,
            })
        } else {
            Some(RectPx {
                x: 0.0,
                y: 0.0,
                width: f64::from(width) / scale,
                height: f64::from(height) / scale,
            })
        };

        let mut builder = TileBinBuilder {
            width,
            height,
            scale,
            tile_size,
            cols,
            rows,
            profile: tree.profile,
            commands: Vec::new(),
            command_masks: Vec::new(),
            tiles,
            scope_stack: Vec::new(),
        };

        for plane in PaintPlane::ALL {
            if let Some(layer) = tree.plane(plane) {
                builder.visit_node_list(
                    &layer.nodes,
                    BinWalkState {
                        ctm: Transform2D::identity(),
                        active_clip: page_clip,
                        clip_empty: false,
                    },
                );
            }
        }

        builder.close_all_scopes();

        let total_draw_commands = builder.commands.len();
        Self {
            width,
            height,
            scale,
            tile_size,
            cols,
            rows,
            commands: builder.commands,
            command_masks: builder.command_masks,
            tiles: builder.tiles,
            total_draw_commands,
        }
    }

    #[inline]
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }

    #[inline]
    pub fn tile_index(&self, tx: u32, ty: u32) -> Option<usize> {
        if tx < self.cols && ty < self.rows {
            Some((ty as usize) * (self.cols as usize) + (tx as usize))
        } else {
            None
        }
    }

    /// Return a [`TileMask`] of all tiles that contain at least one draw command.
    pub fn non_empty_tile_mask(&self) -> TileMask {
        let mut mask = TileMask::new(self.cols, self.rows);
        for tile in &self.tiles {
            if !tile.is_empty() {
                mask.set(tile.tile_index);
            }
        }
        mask
    }
}

/// Rasterized premultiplied pixel buffer for a single tile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileBuffer {
    pub tile_index: usize,
    pub tx: u32,
    pub ty: u32,
    pub x0: u32,
    pub y0: u32,
    pub width: u32,
    pub height: u32,
    /// Premultiplied bit-packed RGBA `u32` pixels (`len == width * height`).
    pub pixels: Vec<u32>,
    /// Structural tile content hash from [`TileGrid`], when tracked incrementally.
    pub content_hash: u64,
}

impl TileBuffer {
    /// Allocate a tile buffer filled with `bg` premultiplied color.
    #[allow(clippy::too_many_arguments)]
    pub fn solid(
        tile_index: usize,
        tx: u32,
        ty: u32,
        x0: u32,
        y0: u32,
        width: u32,
        height: u32,
        bg: PaintColor,
    ) -> Self {
        let premul = crate::renderer::raster_2d::premultiply_color(bg);
        Self {
            tile_index,
            tx,
            ty,
            x0,
            y0,
            width,
            height,
            pixels: vec![premul; width as usize * height as usize],
            content_hash: 0,
        }
    }
}

/// Execution telemetry returned by [`execute_tile_jobs`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileScheduleStats {
    pub total_tiles: usize,
    pub tiles_executed: usize,
    pub tiles_skipped_empty: usize,
    pub commands_executed: usize,
    pub glyphs_subpixel_rasterized: usize,
    pub worker_threads_used: usize,
}

#[derive(Debug, Clone, Copy, Default)]
struct TileWorkerMetrics {
    tiles_executed: usize,
    tiles_skipped_empty: usize,
    commands_executed: usize,
    glyphs_subpixel_rasterized: usize,
}

/// Execute a set of tile indices from `binned` using a lock-free [`AtomicUsize`] work queue.
///
/// - On native targets (`#[cfg(not(target_arch = "wasm32"))]`), spawns scoped worker threads via
///   `std::thread::scope` when `config.enable_parallel && tile_indices.len() > 1`.
/// - On `wasm32`, executes deterministically on a single thread using the same `AtomicUsize` queue.
///
/// Returns `(rendered_tiles_in_job_order, schedule_stats)`.
pub fn execute_tile_jobs(
    binned: &TileBinnedScene,
    tile_indices: &[usize],
    resources: Option<&ResourceArena>,
    config: &TileRasterConfig,
) -> (Vec<TileBuffer>, TileScheduleStats) {
    let job_count = tile_indices.len();
    if job_count == 0 {
        return (
            Vec::new(),
            TileScheduleStats {
                total_tiles: binned.tile_count(),
                ..TileScheduleStats::default()
            },
        );
    }

    let worker_count = resolve_worker_count(config, job_count);
    let next_job = AtomicUsize::new(0);

    #[cfg(not(target_arch = "wasm32"))]
    let (mut indexed_results, metrics) = if worker_count > 1 {
        let mut per_worker_outputs: Vec<(Vec<(usize, TileBuffer)>, TileWorkerMetrics)> =
            Vec::with_capacity(worker_count);

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                let next_ref = &next_job;
                handles.push(scope.spawn(move || {
                    run_tile_worker_loop(binned, tile_indices, resources, config, next_ref)
                }));
            }
            for handle in handles {
                if let Ok(res) = handle.join() {
                    per_worker_outputs.push(res);
                }
            }
        });

        let mut combined = Vec::with_capacity(job_count);
        let mut total_metrics = TileWorkerMetrics::default();
        for (chunk, m) in per_worker_outputs {
            combined.extend(chunk);
            total_metrics.tiles_executed += m.tiles_executed;
            total_metrics.tiles_skipped_empty += m.tiles_skipped_empty;
            total_metrics.commands_executed += m.commands_executed;
            total_metrics.glyphs_subpixel_rasterized += m.glyphs_subpixel_rasterized;
        }
        (combined, total_metrics)
    } else {
        run_tile_worker_loop(binned, tile_indices, resources, config, &next_job)
    };

    #[cfg(target_arch = "wasm32")]
    let (mut indexed_results, metrics) =
        run_tile_worker_loop(binned, tile_indices, resources, config, &next_job);

    // Sort deterministically by original job index so output ordering is 100% reproducible.
    indexed_results.sort_by_key(|(job_pos, _)| *job_pos);
    let buffers: Vec<TileBuffer> = indexed_results.into_iter().map(|(_, buf)| buf).collect();

    let stats = TileScheduleStats {
        total_tiles: binned.tile_count(),
        tiles_executed: metrics.tiles_executed,
        tiles_skipped_empty: metrics.tiles_skipped_empty,
        commands_executed: metrics.commands_executed,
        glyphs_subpixel_rasterized: metrics.glyphs_subpixel_rasterized,
        worker_threads_used: worker_count,
    };

    (buffers, stats)
}

/// Rasterize an entire [`SceneLayerTree`] using 256×256 tile binning and parallel tile workers,
/// composing all tiles into a contiguous premultiplied RGBA `u32` framebuffer (`width * height`).
pub fn rasterize_scene_tiled(
    tree: &SceneLayerTree,
    resources: Option<&ResourceArena>,
    config: &TileRasterConfig,
) -> (Vec<u32>, TileScheduleStats, TileBinnedScene) {
    let binned = TileBinnedScene::from_scene_tree(tree, config);
    let all_indices: Vec<usize> = (0..binned.tile_count()).collect();
    let (tile_buffers, stats) = execute_tile_jobs(&binned, &all_indices, resources, config);
    let pixels = compose_tiles_to_frame(
        binned.width,
        binned.height,
        &tile_buffers,
        config.background,
    );
    (pixels, stats, binned)
}

/// Blit a slice of [`TileBuffer`]s into a contiguous `width × height` premultiplied RGBA `u32` buffer.
pub fn compose_tiles_to_frame(
    width: u32,
    height: u32,
    tiles: &[TileBuffer],
    fallback_bg: PaintColor,
) -> Vec<u32> {
    let w = width as usize;
    let h = height as usize;
    let bg = crate::renderer::raster_2d::premultiply_color(fallback_bg);
    let mut frame = vec![bg; w.saturating_mul(h)];
    blit_tiles_into_frame(&mut frame, width, height, tiles);
    frame
}

/// Blit one or more [`TileBuffer`]s directly into an existing `width × height` premultiplied framebuffer.
pub fn blit_tiles_into_frame(
    frame: &mut [u32],
    frame_width: u32,
    frame_height: u32,
    tiles: &[TileBuffer],
) {
    let fw = frame_width as usize;
    let fh = frame_height as usize;
    if frame.len() < fw.saturating_mul(fh) {
        return;
    }
    for tile in tiles {
        let tw = tile.width as usize;
        let th = tile.height as usize;
        if tw == 0 || th == 0 || tile.pixels.len() < tw * th {
            continue;
        }
        let x0 = tile.x0 as usize;
        let y0 = tile.y0 as usize;
        if x0 >= fw || y0 >= fh {
            continue;
        }
        let copy_w = tw.min(fw - x0);
        let copy_h = th.min(fh - y0);
        for row in 0..copy_h {
            let src_off = row * tw;
            let dst_off = (y0 + row) * fw + x0;
            frame[dst_off..dst_off + copy_w]
                .copy_from_slice(&tile.pixels[src_off..src_off + copy_w]);
        }
    }
}

/// Summary of an incremental dirty-tile update via [`IncrementalTileCache::update`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncrementalUpdateReport {
    pub total_tiles: usize,
    pub dirty_tiles: usize,
    pub reused_tiles: usize,
    pub full_invalidation: bool,
    pub dirty_mask: TileMask,
    pub schedule_stats: TileScheduleStats,
}

/// Persistent 256×256 tile raster cache supporting incremental dirty-tile re-rendering.
///
/// Compares each incoming [`SceneLayerTree`] against the previously cached [`TileGrid`] via
/// [`diff_grids`] and only re-rasterizes tiles whose structural content hash changed.
#[derive(Debug, Clone)]
pub struct IncrementalTileCache {
    width: u32,
    height: u32,
    scale: f64,
    cols: u32,
    rows: u32,
    background: PaintColor,
    prev_grid: Option<TileGrid>,
    tile_buffers: Vec<TileBuffer>,
}

impl IncrementalTileCache {
    /// Create an empty cache (first [`Self::update`] renders all tiles).
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            scale: 1.0,
            cols: 0,
            rows: 0,
            background: PaintColor::WHITE,
            prev_grid: None,
            tile_buffers: Vec::new(),
        }
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub const fn cols(&self) -> u32 {
        self.cols
    }

    #[inline]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    #[inline]
    pub fn tile_grid(&self) -> Option<&TileGrid> {
        self.prev_grid.as_ref()
    }

    #[inline]
    pub fn tile_buffers(&self) -> &[TileBuffer] {
        &self.tile_buffers
    }

    /// Invalidate the entire tile cache so the next update re-renders every tile.
    pub fn invalidate_all(&mut self) {
        self.prev_grid = None;
        self.tile_buffers.clear();
    }

    /// Incrementally update the cached tile buffers for `tree`.
    ///
    /// - On first render or whenever dimensions, scale, or background change, all tiles are rendered.
    /// - On subsequent updates with matching geometry, diffs `new_grid` against `prev_grid` via
    ///   [`diff_grids`] and re-rasterizes ONLY dirty tiles in parallel, preserving clean tiles intact.
    pub fn update(
        &mut self,
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
        config: &TileRasterConfig,
    ) -> IncrementalUpdateReport {
        // Incremental cache aligns strictly with TILE_SIZE_PX (256×256) used by `TileGrid`.
        let mut aligned_config = config.clone();
        aligned_config.tile_size = TILE_SIZE_PX;

        let new_grid = TileGrid::from_scene_tree_with_scale(tree, aligned_config.scale);
        let binned = TileBinnedScene::from_scene_tree(tree, &aligned_config);

        let geometry_or_bg_changed = self.prev_grid.is_none()
            || self.width != binned.width
            || self.height != binned.height
            || self.cols != binned.cols
            || self.rows != binned.rows
            || (self.scale - binned.scale).abs() > 1e-9
            || self.background != aligned_config.background
            || self.tile_buffers.len() != binned.tile_count();

        let (dirty_indices, dirty_mask, full_invalidation) = if geometry_or_bg_changed {
            let mut mask = TileMask::new(binned.cols, binned.rows);
            mask.mark_all();
            let indices: Vec<usize> = (0..binned.tile_count()).collect();
            (indices, mask, true)
        } else if let Some(prev) = &self.prev_grid {
            let diff: DirtyTiles = diff_grids(prev, &new_grid);
            if diff.full_invalidation
                || diff.mask.cols() != binned.cols
                || diff.mask.rows() != binned.rows
            {
                let mut mask = TileMask::new(binned.cols, binned.rows);
                mask.mark_all();
                let indices: Vec<usize> = (0..binned.tile_count()).collect();
                (indices, mask, true)
            } else {
                (diff.tile_indices, diff.mask, false)
            }
        } else {
            let mut mask = TileMask::new(binned.cols, binned.rows);
            mask.mark_all();
            let indices: Vec<usize> = (0..binned.tile_count()).collect();
            (indices, mask, true)
        };

        let (rendered_tiles, schedule_stats) =
            execute_tile_jobs(&binned, &dirty_indices, resources, &aligned_config);

        if full_invalidation {
            self.tile_buffers = rendered_tiles;
            for (idx, buf) in self.tile_buffers.iter_mut().enumerate() {
                if let Some(&h) = new_grid.tile_hashes.get(idx) {
                    buf.content_hash = h;
                }
            }
        } else {
            for mut buf in rendered_tiles {
                let idx = buf.tile_index;
                if let Some(&h) = new_grid.tile_hashes.get(idx) {
                    buf.content_hash = h;
                }
                if idx < self.tile_buffers.len() {
                    self.tile_buffers[idx] = buf;
                }
            }
        }

        self.width = binned.width;
        self.height = binned.height;
        self.scale = binned.scale;
        self.cols = binned.cols;
        self.rows = binned.rows;
        self.background = aligned_config.background;
        self.prev_grid = Some(new_grid);

        let total_tiles = binned.tile_count();
        let dirty_count = dirty_indices.len();
        let reused_tiles = total_tiles.saturating_sub(dirty_count);

        IncrementalUpdateReport {
            total_tiles,
            dirty_tiles: dirty_count,
            reused_tiles,
            full_invalidation,
            dirty_mask,
            schedule_stats,
        }
    }

    /// Compose all cached tiles into a full `width × height` premultiplied RGBA `u32` framebuffer.
    pub fn compose_full_frame(&self) -> Vec<u32> {
        compose_tiles_to_frame(self.width, self.height, &self.tile_buffers, self.background)
    }
}

impl Default for IncrementalTileCache {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Worker Execution Engine
// ============================================================================

fn resolve_worker_count(config: &TileRasterConfig, job_count: usize) -> usize {
    if job_count <= 1 || !config.enable_parallel {
        return 1;
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = config.max_threads;
        1
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let detected = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        let requested = config.max_threads.unwrap_or(detected).max(1);
        requested.min(job_count).max(1)
    }
}

fn run_tile_worker_loop(
    binned: &TileBinnedScene,
    tile_indices: &[usize],
    resources: Option<&ResourceArena>,
    config: &TileRasterConfig,
    next_job: &AtomicUsize,
) -> (Vec<(usize, TileBuffer)>, TileWorkerMetrics) {
    let mut local_out = Vec::new();
    let mut metrics = TileWorkerMetrics::default();
    let mut subpixel_opt = if config.subpixel_layout.is_lcd() {
        Some(SubpixelGlyphRasterizer::new(
            config.subpixel_layout,
            config.lcd_filter,
        ))
    } else {
        None
    };

    let job_count = tile_indices.len();
    loop {
        let job_pos = next_job.fetch_add(1, Ordering::Relaxed);
        if job_pos >= job_count {
            break;
        }
        let tile_idx = tile_indices[job_pos];
        if tile_idx >= binned.tiles.len() {
            continue;
        }
        let bin = &binned.tiles[tile_idx];
        let (buf, cmds, glyphs) = rasterize_single_tile(
            bin,
            &binned.commands,
            binned.scale,
            resources,
            config,
            subpixel_opt.as_mut(),
        );
        if bin.is_empty() {
            metrics.tiles_skipped_empty += 1;
        } else {
            metrics.tiles_executed += 1;
        }
        metrics.commands_executed += cmds;
        metrics.glyphs_subpixel_rasterized += glyphs;
        local_out.push((job_pos, buf));
    }

    (local_out, metrics)
}

fn rasterize_single_tile(
    bin: &TileBin,
    commands: &[PaintCommand],
    scale: f64,
    resources: Option<&ResourceArena>,
    config: &TileRasterConfig,
    mut subpixel: Option<&mut SubpixelGlyphRasterizer>,
) -> (TileBuffer, usize, usize) {
    if bin.width == 0 || bin.height == 0 || bin.is_empty() {
        return (
            TileBuffer::solid(
                bin.tile_index,
                bin.tx,
                bin.ty,
                bin.x0,
                bin.y0,
                bin.width,
                bin.height,
                config.background,
            ),
            0,
            0,
        );
    }

    let mut raster = SoftwareRasterizer::new_with_color(bin.width, bin.height, config.background);
    raster.set_image_filter(if config.bilinear_images {
        ImageFilterMode::Bilinear
    } else {
        ImageFilterMode::Nearest
    });

    // Base transform mapping CSS world coordinates into this tile's local device pixels:
    // tile_x = world_x * scale - x0, tile_y = world_y * scale - y0.
    let tile_base = Transform2D::translate(-f64::from(bin.x0), -f64::from(bin.y0))
        .compose(&Transform2D::scale(scale, scale));
    raster.set_transform(tile_base);

    let mut cmds_run = 0usize;
    let mut glyphs_subpx = 0usize;

    for op in &bin.ops {
        match op {
            TileOp::SetWorldTransform(world_ctm) => {
                raster.set_transform(tile_base.compose(world_ctm));
            }
            TileOp::PushClip { shape, world_ctm } => {
                raster.set_transform(tile_base.compose(world_ctm));
                raster.push_clip(shape);
            }
            TileOp::PopClip => {
                raster.pop_clip();
            }
            TileOp::PushOpacity {
                opacity,
                blend_mode,
            } => {
                raster.push_layer(*opacity, *blend_mode);
            }
            TileOp::PopOpacity => {
                raster.pop_layer();
            }
            TileOp::DrawCmd {
                cmd_index,
                world_ctm,
            } => {
                let Some(cmd) = commands.get(*cmd_index) else {
                    continue;
                };
                raster.set_transform(tile_base.compose(world_ctm));
                cmds_run += 1;

                // Intercept glyph outlines when LCD subpixel rendering is active.
                if let PaintCommand::DrawGlyphOutline {
                    x,
                    y,
                    path,
                    fill,
                    stroke,
                } = cmd
                    && let Some(sp) = subpixel.as_deref_mut()
                {
                    raster.save();
                    raster.concat_transform(Transform2D::translate(*x, *y));
                    if let Some(color) = fill {
                        let ctm = raster.current_transform();
                        let scissor = raster.current_scissor();
                        let mask_opt = raster.current_mask().cloned();
                        let rw = raster.width();
                        let rh = raster.height();
                        sp.rasterize_and_composite(
                            raster.pixels_premul_mut(),
                            rw,
                            rh,
                            path,
                            FillRule::NonZero,
                            &ctm,
                            *color,
                            scissor,
                            mask_opt.as_ref(),
                        );
                        glyphs_subpx += 1;
                    }
                    if let Some((style, color)) = stroke {
                        raster.stroke_path(path, style, *color);
                    }
                    raster.restore();
                    continue;
                }

                raster.render_commands(std::slice::from_ref(cmd), resources);
            }
        }
    }

    let buf = TileBuffer {
        tile_index: bin.tile_index,
        tx: bin.tx,
        ty: bin.ty,
        x0: bin.x0,
        y0: bin.y0,
        width: bin.width,
        height: bin.height,
        pixels: raster.pixels_premul().to_vec(),
        content_hash: 0,
    };

    (buf, cmds_run, glyphs_subpx)
}

// ============================================================================
// Scene-Graph Tile Binning Walker (AABB Bitmask + Lazy Balanced Scopes)
// ============================================================================

#[derive(Clone, Copy)]
struct BinWalkState {
    ctm: Transform2D,
    active_clip: Option<RectPx>,
    clip_empty: bool,
}

impl BinWalkState {
    fn apply_clip(self, shape: &ClipShape) -> Self {
        if self.clip_empty {
            return self;
        }
        let Some(local_bb) = shape.bounding_box() else {
            return Self {
                clip_empty: true,
                ..self
            };
        };
        if !rect_is_finite(local_bb) {
            return self;
        }
        let world_bb = self.ctm.transform_rect(local_bb);
        match self.active_clip {
            Some(cur) => match rect_intersection(cur, world_bb) {
                Some(inter) => Self {
                    active_clip: Some(inter),
                    ..self
                },
                None => Self {
                    clip_empty: true,
                    ..self
                },
            },
            None => {
                if world_bb.width > 0.0 && world_bb.height > 0.0 {
                    Self {
                        active_clip: Some(world_bb),
                        ..self
                    }
                } else {
                    Self {
                        clip_empty: true,
                        ..self
                    }
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
enum BinScopeKind {
    Clip {
        shape: ClipShape,
        world_ctm: Transform2D,
    },
    Opacity {
        opacity: f32,
        blend_mode: BlendMode,
    },
}

#[derive(Debug, Clone)]
struct BinScope {
    kind: BinScopeKind,
    opened_tiles: TileMask,
}

struct TileBinBuilder {
    width: u32,
    height: u32,
    scale: f64,
    tile_size: u32,
    cols: u32,
    rows: u32,
    profile: RenderProfile,
    commands: Vec<PaintCommand>,
    command_masks: Vec<TileMask>,
    tiles: Vec<TileBin>,
    scope_stack: Vec<BinScope>,
}

impl TileBinBuilder {
    fn push_scope(&mut self, kind: BinScopeKind) {
        self.scope_stack.push(BinScope {
            kind,
            opened_tiles: TileMask::new(self.cols, self.rows),
        });
    }

    fn pop_scope(&mut self) {
        let Some(scope) = self.scope_stack.pop() else {
            return;
        };
        match scope.kind {
            BinScopeKind::Clip { .. } => {
                for tile_idx in scope.opened_tiles.iter_dirty_indices() {
                    self.tiles[tile_idx].ops.push(TileOp::PopClip);
                }
            }
            BinScopeKind::Opacity { .. } => {
                for tile_idx in scope.opened_tiles.iter_dirty_indices() {
                    self.tiles[tile_idx].ops.push(TileOp::PopOpacity);
                }
            }
        }
    }

    /// Pop the nearest matching scope of the requested kind (`is_clip`), preserving any inner
    /// still-open scopes in case a raw leaf stream interleaved clip/opacity pops.
    fn pop_matching_scope(&mut self, is_clip: bool) {
        let pos = self
            .scope_stack
            .iter()
            .rposition(|s| matches!(s.kind, BinScopeKind::Clip { .. }) == is_clip);
        let Some(target) = pos else {
            return;
        };
        if target + 1 == self.scope_stack.len() {
            self.pop_scope();
            return;
        }
        // Temporarily unwind inner scopes above `target`, pop `target`, and re-push inner scopes.
        let mut suspended = Vec::new();
        while self.scope_stack.len() > target + 1 {
            if let Some(top) = self.scope_stack.last() {
                suspended.push(top.kind.clone());
            }
            self.pop_scope();
        }
        self.pop_scope();
        for kind in suspended.into_iter().rev() {
            self.push_scope(kind);
        }
    }

    fn close_all_scopes(&mut self) {
        while !self.scope_stack.is_empty() {
            self.pop_scope();
        }
    }

    fn materialize_scopes_for_tile(&mut self, tile_idx: usize) {
        for scope in &mut self.scope_stack {
            if !scope.opened_tiles.get(tile_idx) {
                scope.opened_tiles.set(tile_idx);
                match &scope.kind {
                    BinScopeKind::Clip { shape, world_ctm } => {
                        self.tiles[tile_idx].ops.push(TileOp::PushClip {
                            shape: shape.clone(),
                            world_ctm: *world_ctm,
                        });
                    }
                    BinScopeKind::Opacity {
                        opacity,
                        blend_mode,
                    } => {
                        self.tiles[tile_idx].ops.push(TileOp::PushOpacity {
                            opacity: *opacity,
                            blend_mode: *blend_mode,
                        });
                    }
                }
            }
        }
    }

    fn bin_draw_command(&mut self, cmd: &PaintCommand, st: BinWalkState) {
        if st.clip_empty {
            return;
        }
        let clipped_world = match command_tile_bounds(cmd, &st.ctm) {
            Some(bb) => match st.active_clip {
                Some(c) => rect_intersection(bb, c),
                None => Some(bb),
            },
            None => {
                if matches!(
                    command_proven_ink_aabb(cmd, &st.ctm),
                    CommandInkBounds::Degenerate
                ) {
                    None
                } else {
                    st.active_clip
                }
            }
        };

        let Some(world_rect) = clipped_world else {
            return;
        };

        let Some((tx0, ty0, tx1, ty1)) = self.world_rect_to_tile_range(world_rect) else {
            return;
        };

        let cmd_index = self.commands.len();
        self.commands.push(cmd.clone());

        let mut mask = TileMask::new(self.cols, self.rows);
        for ty in ty0..=ty1 {
            let row_base = (ty as usize) * (self.cols as usize);
            for tx in tx0..=tx1 {
                let tile_idx = row_base + (tx as usize);
                mask.set(tile_idx);
                self.materialize_scopes_for_tile(tile_idx);
                self.tiles[tile_idx].ops.push(TileOp::DrawCmd {
                    cmd_index,
                    world_ctm: st.ctm,
                });
                self.tiles[tile_idx].draw_count += 1;
            }
        }
        self.command_masks.push(mask);
    }

    fn world_rect_to_tile_range(&self, world: RectPx) -> Option<(u32, u32, u32, u32)> {
        if !rect_is_finite(world) {
            return None;
        }
        let dev_x0 = (world.x * self.scale - TILE_BIN_APRON_PX).max(0.0);
        let dev_y0 = (world.y * self.scale - TILE_BIN_APRON_PX).max(0.0);
        let dev_x1 =
            ((world.x + world.width) * self.scale + TILE_BIN_APRON_PX).min(f64::from(self.width));
        let dev_y1 =
            ((world.y + world.height) * self.scale + TILE_BIN_APRON_PX).min(f64::from(self.height));

        if dev_x1 <= dev_x0 || dev_y1 <= dev_y0 {
            return None;
        }

        let ts = f64::from(self.tile_size);
        let tx0 = ((dev_x0 / ts).floor() as i64).clamp(0, i64::from(self.cols - 1)) as u32;
        let ty0 = ((dev_y0 / ts).floor() as i64).clamp(0, i64::from(self.rows - 1)) as u32;
        let tx1 = (((dev_x1 / ts).ceil() as i64) - 1)
            .clamp(i64::from(tx0), i64::from(self.cols - 1)) as u32;
        let ty1 = (((dev_y1 / ts).ceil() as i64) - 1)
            .clamp(i64::from(ty0), i64::from(self.rows - 1)) as u32;
        Some((tx0, ty0, tx1, ty1))
    }

    fn visit_node_list(&mut self, nodes: &[LayerNode], state: BinWalkState) {
        let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
        if !needs_sort {
            for node in nodes {
                self.visit_node(node, state);
            }
        } else {
            let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, n)| (n.z_order(), *idx));
            for (_, node) in indexed {
                self.visit_node(node, state);
            }
        }
    }

    fn visit_node(&mut self, node: &LayerNode, state: BinWalkState) {
        if self.profile == RenderProfile::Print && node.is_editor_only() {
            return;
        }
        if state.clip_empty {
            return;
        }
        match node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                children,
                ..
            } => {
                let mut next = state;
                if let Some(m) = transform {
                    next.ctm = next.ctm.compose(m);
                }
                let pushed_clip = if let Some(shape) = clip {
                    self.push_scope(BinScopeKind::Clip {
                        shape: shape.clone(),
                        world_ctm: next.ctm,
                    });
                    next = next.apply_clip(shape);
                    true
                } else {
                    false
                };
                let has_opacity =
                    (*opacity - 1.0).abs() > 1e-6 || *blend_mode != BlendMode::Normal || *isolation;
                if has_opacity {
                    self.push_scope(BinScopeKind::Opacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                    });
                }

                self.visit_node_list(children, next);

                if has_opacity {
                    self.pop_scope();
                }
                if pushed_clip {
                    self.pop_scope();
                }
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                self.push_scope(BinScopeKind::Opacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                });
                self.visit_node_list(children, state);
                self.pop_scope();
            }
            LayerNode::Transform { matrix, child } => {
                let mut next = state;
                next.ctm = next.ctm.compose(matrix);
                self.visit_node(child, next);
            }
            LayerNode::Clip { shape, child } => {
                self.push_scope(BinScopeKind::Clip {
                    shape: shape.clone(),
                    world_ctm: state.ctm,
                });
                let next = state.apply_clip(shape);
                self.visit_node(child, next);
                self.pop_scope();
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                let has_opacity = (*opacity - 1.0).abs() > 1e-6 || *blend_mode != BlendMode::Normal;
                if has_opacity {
                    self.push_scope(BinScopeKind::Opacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                    });
                }
                self.visit_node(child, state);
                if has_opacity {
                    self.pop_scope();
                }
            }
            LayerNode::Leaf { commands } => {
                self.visit_leaf(commands, state);
            }
        }
    }

    fn visit_leaf(&mut self, commands: &[PaintCommand], initial: BinWalkState) {
        let mut st = initial;
        let mut ctm_stack: Vec<Transform2D> = Vec::new();
        let mut clip_state_stack: Vec<(Option<RectPx>, bool)> = Vec::new();
        let base_scope_depth = self.scope_stack.len();

        for cmd in commands {
            if self.profile == RenderProfile::Print && is_command_editor_only(cmd) {
                continue;
            }
            match cmd {
                PaintCommand::Save => ctm_stack.push(st.ctm),
                PaintCommand::Restore => {
                    if let Some(prev) = ctm_stack.pop() {
                        st.ctm = prev;
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    st.ctm = st.ctm.compose(m);
                }
                PaintCommand::PushClip { shape } => {
                    clip_state_stack.push((st.active_clip, st.clip_empty));
                    self.push_scope(BinScopeKind::Clip {
                        shape: shape.clone(),
                        world_ctm: st.ctm,
                    });
                    st = st.apply_clip(shape);
                }
                PaintCommand::PopClip => {
                    if let Some((prev_clip, prev_empty)) = clip_state_stack.pop() {
                        st.active_clip = prev_clip;
                        st.clip_empty = prev_empty;
                    }
                    if self.scope_stack.len() > base_scope_depth {
                        self.pop_matching_scope(true);
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    ..
                } => {
                    self.push_scope(BinScopeKind::Opacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                    });
                }
                PaintCommand::PopOpacity => {
                    if self.scope_stack.len() > base_scope_depth {
                        self.pop_matching_scope(false);
                    }
                }
                PaintCommand::DrawText { .. } | PaintCommand::Annotation(_) => {
                    // Metadata-only in raster pipeline (glyph outlines are `DrawGlyphOutline`).
                }
                _ => {
                    self.bin_draw_command(cmd, st);
                }
            }
        }

        // Balance any unclosed leaf-local scopes to guarantee well-formed per-tile command streams.
        while self.scope_stack.len() > base_scope_depth {
            self.pop_scope();
        }
    }
}

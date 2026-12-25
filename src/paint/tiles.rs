//! 256×256 [`TileGrid`] bitmask dirty-rect diff engine and incremental tile replay.
//!
//! Partitions a page canvas into 256×256 device-pixel tiles backed by a zero-allocation
//! inline bitmask [`TileMask`] (`[u64; 4]`, covering up to 256 tiles = 4096×4096 px) with
//! transparent `Vec<u64>` spill for oversized posters, deterministic per-tile structural
//! FNV-1a content hashing, row/column dirty-rect coalescing, viewport scheduling, and
//! minimal balanced [`PaintCommand`] partial replay for 60fps WASM/Canvas2D interactive editing.

use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget, PaintBrush,
    PaintColor, PaintCommand, PathVerb, RubyAlign, RubyPosition, SpreadMode, StrikeoutStyle,
    StrokeStyle, SymMarkKind, TextDecorations, TextOutlineStyle, TextShadowKind, UnderlinePosition,
    UnderlineStyle, VectorPath,
};
use crate::paint::optimize::{
    command_tile_bounds, is_near_identity, rect_intersection, rect_is_finite,
};
use crate::paint::rect_px;
use crate::paint::tree::{
    BlendMode, ClipShape, LayerNode, PaintPlane, SceneLayerTree, Transform2D,
    is_command_editor_only,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Canonical tile edge length in device pixels (`256 × 256 px`).
pub const TILE_SIZE_PX: u32 = 256;

/// Number of inline `u64` words in [`TileMask`] (`4 × 64 = 256` tiles = up to `4096 × 4096 px`).
const INLINE_WORDS: usize = 4;
const INLINE_MAX_TILES: usize = INLINE_WORDS * 64;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;
const ROLLING_PRIME: u64 = 0x9E37_79B9_7F4A_7C15;

/// Storage backing for [`TileMask`]: zero heap allocation up to 256 tiles, spilling to `Vec<u64>`
/// only for extreme poster/high-DPI canvases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum TileMaskStorage {
    Inline([u64; INLINE_WORDS]),
    Spill(Vec<u64>),
}

/// Compact bitmask over a `cols × rows` 256×256 tile grid.
///
/// Uses an inline `[u64; 4]` bitset for up to 256 tiles (0 heap allocations) and spills
/// automatically to `Vec<u64>` when `cols * rows > 256`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileMask {
    cols: u32,
    rows: u32,
    storage: TileMaskStorage,
}

/// Alias matching Campaign 2 §3.2 specification naming.
pub type TileDirtyMask = TileMask;

impl TileMask {
    /// Create an empty (all-clean) tile mask for a `cols × rows` grid.
    pub fn new(cols: u32, rows: u32) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let tile_count = (cols as usize).saturating_mul(rows as usize);
        let storage = if tile_count <= INLINE_MAX_TILES {
            TileMaskStorage::Inline([0u64; INLINE_WORDS])
        } else {
            let words = tile_count.div_ceil(64);
            TileMaskStorage::Spill(vec![0u64; words])
        };
        Self {
            cols,
            rows,
            storage,
        }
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
    pub fn tile_count(&self) -> usize {
        (self.cols as usize).saturating_mul(self.rows as usize)
    }

    /// Returns `true` when this mask lives entirely in inline `[u64; 4]` storage (no heap alloc).
    #[inline]
    pub fn is_inline(&self) -> bool {
        matches!(self.storage, TileMaskStorage::Inline(_))
    }

    #[inline]
    fn words(&self) -> &[u64] {
        match &self.storage {
            TileMaskStorage::Inline(arr) => arr,
            TileMaskStorage::Spill(vec) => vec,
        }
    }

    #[inline]
    fn words_mut(&mut self) -> &mut [u64] {
        match &mut self.storage {
            TileMaskStorage::Inline(arr) => arr,
            TileMaskStorage::Spill(vec) => vec,
        }
    }

    /// Mark linear tile index `tile_idx` as dirty.
    #[inline]
    pub fn set(&mut self, tile_idx: usize) {
        if tile_idx < self.tile_count() {
            let word = tile_idx >> 6;
            let bit = tile_idx & 63;
            self.words_mut()[word] |= 1u64 << bit;
        }
    }

    /// Clear linear tile index `tile_idx`.
    #[inline]
    pub fn unset(&mut self, tile_idx: usize) {
        if tile_idx < self.tile_count() {
            let word = tile_idx >> 6;
            let bit = tile_idx & 63;
            self.words_mut()[word] &= !(1u64 << bit);
        }
    }

    /// Test whether linear tile index `tile_idx` is dirty.
    #[inline]
    pub fn get(&self, tile_idx: usize) -> bool {
        if tile_idx >= self.tile_count() {
            return false;
        }
        let word = tile_idx >> 6;
        let bit = tile_idx & 63;
        ((self.words()[word] >> bit) & 1) != 0
    }

    /// Mark tile `(tx, ty)` as dirty.
    #[inline]
    pub fn mark_tile(&mut self, tx: u32, ty: u32) {
        if tx < self.cols && ty < self.rows {
            let idx = (ty as usize) * (self.cols as usize) + (tx as usize);
            self.set(idx);
        }
    }

    /// Clear tile `(tx, ty)`.
    #[inline]
    pub fn clear_tile(&mut self, tx: u32, ty: u32) {
        if tx < self.cols && ty < self.rows {
            let idx = (ty as usize) * (self.cols as usize) + (tx as usize);
            self.unset(idx);
        }
    }

    /// Test whether tile `(tx, ty)` is dirty.
    #[inline]
    pub fn is_dirty(&self, tx: u32, ty: u32) -> bool {
        if tx >= self.cols || ty >= self.rows {
            return false;
        }
        let idx = (ty as usize) * (self.cols as usize) + (tx as usize);
        self.get(idx)
    }

    /// Mark every valid tile `0..tile_count()` dirty while leaving trailing padding bits zeroed.
    pub fn mark_all(&mut self) {
        let count = self.tile_count();
        let full_words = count >> 6;
        let rem_bits = count & 63;
        let words = self.words_mut();
        for w in words.iter_mut() {
            *w = 0;
        }
        for w in words.iter_mut().take(full_words) {
            *w = u64::MAX;
        }
        if rem_bits > 0 && full_words < words.len() {
            words[full_words] = (1u64 << rem_bits) - 1;
        }
    }

    /// Clear all dirty bits.
    pub fn clear(&mut self) {
        for w in self.words_mut() {
            *w = 0;
        }
    }

    /// Mark all tiles intersecting `rect` (in device pixels).
    pub fn mark_rect_device(&mut self, rect: RectPx) {
        if let Some((tx0, ty0, tx1, ty1)) = device_rect_tile_range(rect, self.cols, self.rows) {
            for ty in ty0..=ty1 {
                let row_base = (ty as usize) * (self.cols as usize);
                for tx in tx0..=tx1 {
                    self.set(row_base + tx as usize);
                }
            }
        }
    }

    /// Test whether any tile intersecting `rect` (in device pixels) is dirty.
    pub fn intersects_rect_device(&self, rect: RectPx) -> bool {
        if let Some((tx0, ty0, tx1, ty1)) = device_rect_tile_range(rect, self.cols, self.rows) {
            for ty in ty0..=ty1 {
                let row_base = (ty as usize) * (self.cols as usize);
                for tx in tx0..=tx1 {
                    if self.get(row_base + tx as usize) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Bitwise union (`self | other`). Grids with differing dimensions retain `self`'s dimensions.
    pub fn union(&self, other: &Self) -> Self {
        let mut out = self.clone();
        out.union_in_place(other);
        out
    }

    /// In-place bitwise union (`self |= other`).
    pub fn union_in_place(&mut self, other: &Self) {
        if self.cols == other.cols && self.rows == other.rows {
            for (dst, &src) in self.words_mut().iter_mut().zip(other.words()) {
                *dst |= src;
            }
        } else {
            for (tx, ty) in other.iter_dirty_coords() {
                self.mark_tile(tx, ty);
            }
        }
    }

    /// Bitwise intersection (`self & other`).
    pub fn intersect(&self, other: &Self) -> Self {
        let mut out = Self::new(self.cols, self.rows);
        if self.cols == other.cols && self.rows == other.rows {
            for ((dst, &a), &b) in out
                .words_mut()
                .iter_mut()
                .zip(self.words())
                .zip(other.words())
            {
                *dst = a & b;
            }
        } else {
            for (tx, ty) in self.iter_dirty_coords() {
                if other.is_dirty(tx, ty) {
                    out.mark_tile(tx, ty);
                }
            }
        }
        out
    }

    /// Bitwise difference (`self & !other`).
    pub fn difference(&self, other: &Self) -> Self {
        let mut out = Self::new(self.cols, self.rows);
        if self.cols == other.cols && self.rows == other.rows {
            for ((dst, &a), &b) in out
                .words_mut()
                .iter_mut()
                .zip(self.words())
                .zip(other.words())
            {
                *dst = a & !b;
            }
        } else {
            for (tx, ty) in self.iter_dirty_coords() {
                if !other.is_dirty(tx, ty) {
                    out.mark_tile(tx, ty);
                }
            }
        }
        out
    }

    /// Hardware `POPCNT` count of dirty tiles.
    #[inline]
    pub fn count_dirty(&self) -> usize {
        self.words().iter().map(|w| w.count_ones() as usize).sum()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words().iter().all(|&w| w == 0)
    }

    /// Hardware `TZCNT` (`trailing_zeros`) iterator yielding dirty linear tile indices in ascending order.
    pub fn iter_dirty_indices(&self) -> TileMaskIter<'_> {
        let words = self.words();
        let cur_word = words.first().copied().unwrap_or(0);
        TileMaskIter {
            words,
            word_idx: 0,
            cur_word,
            tile_count: self.tile_count(),
        }
    }

    /// Iterator yielding dirty `(tx, ty)` coordinates in row-major order.
    pub fn iter_dirty_coords(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        let cols = self.cols as usize;
        self.iter_dirty_indices()
            .map(move |idx| ((idx % cols) as u32, (idx / cols) as u32))
    }

    /// Coalesce contiguous dirty tiles into minimal axis-aligned rectangles in device pixels.
    ///
    /// Merges horizontally contiguous tiles into row spans, then merges vertically adjacent
    /// spans sharing identical `(tx0, tx1)` boundaries.
    pub fn coalesce_dirty_rects_device(
        &self,
        max_width_dev: f64,
        max_height_dev: f64,
    ) -> Vec<RectPx> {
        // Active open vertical bands: (tx0, tx1_inclusive, ty0, ty1_inclusive).
        let mut active: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut finished: Vec<(u32, u32, u32, u32)> = Vec::new();
        let mut row_spans: Vec<(u32, u32)> = Vec::new();

        for ty in 0..self.rows {
            row_spans.clear();
            let mut tx = 0;
            while tx < self.cols {
                if self.is_dirty(tx, ty) {
                    let start = tx;
                    while tx + 1 < self.cols && self.is_dirty(tx + 1, ty) {
                        tx += 1;
                    }
                    row_spans.push((start, tx));
                }
                tx += 1;
            }

            let mut next_active: Vec<(u32, u32, u32, u32)> = Vec::new();
            let mut consumed = vec![false; row_spans.len()];

            for band in active.drain(..) {
                if let Some(pos) = row_spans
                    .iter()
                    .enumerate()
                    .position(|(i, &(s0, s1))| !consumed[i] && s0 == band.0 && s1 == band.1)
                {
                    consumed[pos] = true;
                    next_active.push((band.0, band.1, band.2, ty));
                } else {
                    finished.push(band);
                }
            }

            for (i, &(s0, s1)) in row_spans.iter().enumerate() {
                if !consumed[i] {
                    next_active.push((s0, s1, ty, ty));
                }
            }
            active = next_active;
        }
        finished.extend(active);
        finished.sort_by_key(|&(tx0, _tx1, ty0, _ty1)| (ty0, tx0));

        let tile = f64::from(TILE_SIZE_PX);
        let max_w = if max_width_dev.is_finite() && max_width_dev > 0.0 {
            max_width_dev
        } else {
            f64::from(self.cols) * tile
        };
        let max_h = if max_height_dev.is_finite() && max_height_dev > 0.0 {
            max_height_dev
        } else {
            f64::from(self.rows) * tile
        };

        finished
            .into_iter()
            .filter_map(|(tx0, tx1, ty0, ty1)| {
                let x0 = f64::from(tx0) * tile;
                let y0 = f64::from(ty0) * tile;
                let x1 = (f64::from(tx1 + 1) * tile).min(max_w);
                let y1 = (f64::from(ty1 + 1) * tile).min(max_h);
                if x1 > x0 && y1 > y0 {
                    Some(rect_px(x0, y0, x1 - x0, y1 - y0))
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Zero-allocation bit-scanning (`TZCNT`) iterator over dirty tile indices in a [`TileMask`].
pub struct TileMaskIter<'a> {
    words: &'a [u64],
    word_idx: usize,
    cur_word: u64,
    tile_count: usize,
}

impl Iterator for TileMaskIter<'_> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.cur_word == 0 {
            self.word_idx += 1;
            if self.word_idx >= self.words.len() {
                return None;
            }
            self.cur_word = self.words[self.word_idx];
        }
        let tz = self.cur_word.trailing_zeros() as usize;
        // Clear lowest set bit (BLSR).
        self.cur_word &= self.cur_word - 1;
        let idx = (self.word_idx << 6) + tz;
        if idx < self.tile_count {
            Some(idx)
        } else {
            None
        }
    }
}

/// Viewport-prioritized dirty tile partition for 60fps Canvas2D / WASM frame scheduling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewportTileSchedule {
    /// Dirty tiles intersecting the visible viewport (repaint immediately).
    pub immediate: TileMask,
    /// Dirty tiles within a 1-tile apron around the viewport (repaint during idle).
    pub prefetch: TileMask,
    /// Off-screen dirty tiles deferred until scrolled into view.
    pub deferred: TileMask,
}

/// Result of diffing two [`TileGrid`] snapshots via [`diff_grids`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirtyTiles {
    pub mask: TileMask,
    pub tile_indices: Vec<usize>,
    pub tile_coords: Vec<(u32, u32)>,
    pub dirty_rects_device: Vec<RectPx>,
    pub dirty_rects_css: Vec<RectPx>,
    pub full_invalidation: bool,
}

impl DirtyTiles {
    pub fn is_empty(&self) -> bool {
        self.mask.is_empty()
    }

    pub fn count(&self) -> usize {
        self.tile_indices.len()
    }
}

/// 256×256 per-tile content-hashed spatial index built from a [`SceneLayerTree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileGrid {
    pub cols: u32,
    pub rows: u32,
    pub dpi: f64,
    pub scale: f64,
    pub page_width_px: f64,
    pub page_height_px: f64,
    pub profile: RenderProfile,
    /// Deterministic order-sensitive FNV-1a rolling hash per tile (`len == cols * rows`).
    pub tile_hashes: Vec<u64>,
    /// Global flattened paint-order command indices intersecting each tile.
    pub tile_bins: Vec<Vec<usize>>,
    pub total_commands: usize,
}

impl TileGrid {
    /// Build a [`TileGrid`] from `tree` at `dpi` (CSS pixels are 96 DPI, so `scale = dpi / 96.0`).
    pub fn from_scene_tree(tree: &SceneLayerTree, dpi: f64) -> Self {
        let effective_dpi = if dpi.is_finite() && dpi > 0.0 {
            dpi
        } else {
            96.0
        };
        let scale = (effective_dpi / 96.0).max(1e-3);
        let mut grid = Self::from_scene_tree_with_scale(tree, scale);
        grid.dpi = effective_dpi;
        grid
    }

    /// Build a [`TileGrid`] from `tree` using an explicit `scale = zoom * dpr` factor.
    pub fn from_scene_tree_with_scale(tree: &SceneLayerTree, scale: f64) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let page_w = if tree.width_px.is_finite() && tree.width_px > 0.0 {
            tree.width_px
        } else {
            0.0
        };
        let page_h = if tree.height_px.is_finite() && tree.height_px > 0.0 {
            tree.height_px
        } else {
            0.0
        };
        let cols = ((page_w * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;
        let rows = ((page_h * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;
        let tile_count = (cols as usize).saturating_mul(rows as usize);

        let mut tile_hashes = vec![FNV_OFFSET_BASIS; tile_count];
        let mut tile_bins: Vec<Vec<usize>> = vec![Vec::new(); tile_count];
        let mut total_commands = 0usize;

        let page_clip = if page_w > 0.0 && page_h > 0.0 {
            Some(rect_px(0.0, 0.0, page_w, page_h))
        } else {
            None
        };

        let mut walker = TileBinWalker {
            cols,
            rows,
            scale,
            profile: tree.profile,
            tile_hashes: &mut tile_hashes,
            tile_bins: &mut tile_bins,
            cmd_counter: &mut total_commands,
        };

        for plane in PaintPlane::ALL {
            if let Some(layer) = tree.plane(plane) {
                walker.visit_node_list(
                    plane,
                    &layer.nodes,
                    WalkState {
                        ctm: Transform2D::identity(),
                        active_clip: page_clip,
                        clip_empty: false,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        isolated: false,
                    },
                );
            }
        }

        Self {
            cols,
            rows,
            dpi: scale * 96.0,
            scale,
            page_width_px: page_w,
            page_height_px: page_h,
            profile: tree.profile,
            tile_hashes,
            tile_bins,
            total_commands,
        }
    }

    #[inline]
    pub fn tile_count(&self) -> usize {
        self.tile_hashes.len()
    }

    #[inline]
    pub fn tile_index(&self, tx: u32, ty: u32) -> Option<usize> {
        if tx < self.cols && ty < self.rows {
            Some((ty as usize) * (self.cols as usize) + (tx as usize))
        } else {
            None
        }
    }

    #[inline]
    pub fn tile_hash(&self, tx: u32, ty: u32) -> Option<u64> {
        self.tile_index(tx, ty).map(|idx| self.tile_hashes[idx])
    }

    /// Bounding rectangle of tile `(tx, ty)` in device pixels, clamped to page device bounds.
    pub fn tile_device_rect(&self, tx: u32, ty: u32) -> RectPx {
        let tile = f64::from(TILE_SIZE_PX);
        let x0 = f64::from(tx) * tile;
        let y0 = f64::from(ty) * tile;
        let x1 = (x0 + tile).min((self.page_width_px * self.scale).ceil().max(x0));
        let y1 = (y0 + tile).min((self.page_height_px * self.scale).ceil().max(y0));
        rect_px(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    /// Bounding rectangle of tile `(tx, ty)` in CSS pixels.
    pub fn tile_css_rect(&self, tx: u32, ty: u32) -> RectPx {
        let dev = self.tile_device_rect(tx, ty);
        let inv = 1.0 / self.scale;
        rect_px(dev.x * inv, dev.y * inv, dev.width * inv, dev.height * inv)
    }

    /// Build a [`TileMask`] covering all tiles intersecting `viewport_css`.
    pub fn viewport_mask(&self, viewport_css: RectPx) -> TileMask {
        let mut mask = TileMask::new(self.cols, self.rows);
        if rect_is_finite(viewport_css) {
            let dev = scale_rect(viewport_css, self.scale);
            mask.mark_rect_device(dev);
        }
        mask
    }

    /// Partition `dirty` into `immediate` (in viewport), `prefetch` (1-tile apron), and `deferred`.
    pub fn partition_viewport(
        &self,
        dirty: &TileMask,
        viewport_css: RectPx,
    ) -> ViewportTileSchedule {
        let vis = self.viewport_mask(viewport_css);
        let immediate = dirty.intersect(&vis);

        let mut apron = TileMask::new(self.cols, self.rows);
        if rect_is_finite(viewport_css) {
            let tile_css = f64::from(TILE_SIZE_PX) / self.scale;
            let expanded = rect_px(
                viewport_css.x - tile_css,
                viewport_css.y - tile_css,
                viewport_css.width + 2.0 * tile_css,
                viewport_css.height + 2.0 * tile_css,
            );
            apron.mark_rect_device(scale_rect(expanded, self.scale));
        }
        let prefetch = dirty.intersect(&apron).difference(&immediate);
        let deferred = dirty.difference(&apron);
        ViewportTileSchedule {
            immediate,
            prefetch,
            deferred,
        }
    }
}

/// Compare two [`TileGrid`] snapshots and return the exact changed tiles, merged dirty bounding
/// rects (in both device and CSS pixels), and compact [`TileMask`].
pub fn diff_grids(old: &TileGrid, new: &TileGrid) -> DirtyTiles {
    let mut mask = TileMask::new(new.cols, new.rows);
    let geometry_changed = old.cols != new.cols
        || old.rows != new.rows
        || old.profile != new.profile
        || (old.scale - new.scale).abs() > 1e-9
        || (old.page_width_px - new.page_width_px).abs() > 1e-9
        || (old.page_height_px - new.page_height_px).abs() > 1e-9;

    if geometry_changed {
        mask.mark_all();
    } else {
        for (idx, (&h_old, &h_new)) in old
            .tile_hashes
            .iter()
            .zip(new.tile_hashes.iter())
            .enumerate()
        {
            if h_old != h_new {
                mask.set(idx);
            }
        }
    }

    let tile_indices: Vec<usize> = mask.iter_dirty_indices().collect();
    let tile_coords: Vec<(u32, u32)> = mask.iter_dirty_coords().collect();
    let max_w_dev = (new.page_width_px * new.scale).ceil();
    let max_h_dev = (new.page_height_px * new.scale).ceil();
    let dirty_rects_device = mask.coalesce_dirty_rects_device(max_w_dev, max_h_dev);
    let inv_scale = 1.0 / new.scale;
    let dirty_rects_css = dirty_rects_device
        .iter()
        .map(|r| {
            rect_px(
                r.x * inv_scale,
                r.y * inv_scale,
                (r.width * inv_scale).min(new.page_width_px),
                (r.height * inv_scale).min(new.page_height_px),
            )
        })
        .collect();

    DirtyTiles {
        mask,
        tile_indices,
        tile_coords,
        dirty_rects_device,
        dirty_rects_css,
        full_invalidation: geometry_changed,
    }
}

/// Emit ONLY [`PaintCommand`]s from `tree` that intersect at least one dirty tile in `dirty_mask`,
/// preserving exact global paint order and minimal balanced state wrappers (`Save`/`Restore`,
/// `PushClip`/`PopClip`, `PushOpacity`/`PopOpacity`) for 60fps WASM/Canvas2D partial redraw.
pub fn replay_dirty_tiles(
    tree: &SceneLayerTree,
    dirty_mask: &TileMask,
    dpi: f64,
) -> Vec<PaintCommand> {
    let effective_dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        96.0
    };
    let scale = (effective_dpi / 96.0).max(1e-3);
    replay_dirty_tiles_with_scale(tree, dirty_mask, scale)
}

/// Same as [`replay_dirty_tiles`], accepting an explicit `scale = zoom * dpr` factor.
pub fn replay_dirty_tiles_with_scale(
    tree: &SceneLayerTree,
    dirty_mask: &TileMask,
    scale: f64,
) -> Vec<PaintCommand> {
    if dirty_mask.is_empty() {
        return Vec::new();
    }
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let page_clip = if tree.width_px.is_finite()
        && tree.height_px.is_finite()
        && tree.width_px > 0.0
        && tree.height_px > 0.0
    {
        Some(rect_px(0.0, 0.0, tree.width_px, tree.height_px))
    } else {
        None
    };

    let mut replayer = DirtyReplayWalker {
        dirty_mask,
        scale,
        profile: tree.profile,
        scope_stack: Vec::new(),
        out: Vec::new(),
    };

    for plane in PaintPlane::ALL {
        if let Some(layer) = tree.plane(plane) {
            replayer.visit_node_list(
                &layer.nodes,
                WalkState {
                    ctm: Transform2D::identity(),
                    active_clip: page_clip,
                    clip_empty: false,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    isolated: false,
                },
            );
        }
    }

    replayer.out
}

// ============================================================================
// Internal Tile Range & Tree Traversal Helpers
// ============================================================================

#[inline]
fn scale_rect(r: RectPx, scale: f64) -> RectPx {
    rect_px(r.x * scale, r.y * scale, r.width * scale, r.height * scale)
}

fn device_rect_tile_range(rect: RectPx, cols: u32, rows: u32) -> Option<(u32, u32, u32, u32)> {
    if !rect_is_finite(rect) || rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    let tile = f64::from(TILE_SIZE_PX);
    let max_x = f64::from(cols) * tile;
    let max_y = f64::from(rows) * tile;

    let x0 = rect.x.max(0.0);
    let y0 = rect.y.max(0.0);
    let x1 = (rect.x + rect.width).min(max_x);
    let y1 = (rect.y + rect.height).min(max_y);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    let tx0 = ((x0 / tile).floor() as i64).clamp(0, i64::from(cols - 1)) as u32;
    let ty0 = ((y0 / tile).floor() as i64).clamp(0, i64::from(rows - 1)) as u32;
    let tx1 = (((x1 / tile).ceil() as i64) - 1).clamp(i64::from(tx0), i64::from(cols - 1)) as u32;
    let ty1 = (((y1 / tile).ceil() as i64) - 1).clamp(i64::from(ty0), i64::from(rows - 1)) as u32;
    Some((tx0, ty0, tx1, ty1))
}

#[derive(Clone, Copy)]
struct WalkState {
    ctm: Transform2D,
    active_clip: Option<RectPx>,
    clip_empty: bool,
    opacity: f32,
    blend_mode: BlendMode,
    isolated: bool,
}

impl WalkState {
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

    fn state_hash(&self, plane: PaintPlane) -> u64 {
        let mut h = FnvHasher::new();
        h.write_u8(plane as u8);
        h.write_transform(&self.ctm);
        h.write_f64_q64(f64::from(self.opacity));
        h.write_u8(self.blend_mode as u8);
        h.write_u8(u8::from(self.isolated));
        if let Some(c) = self.active_clip {
            h.write_u8(1);
            h.write_rect(c);
        } else {
            h.write_u8(0);
        }
        h.finish()
    }
}

struct TileBinWalker<'a> {
    cols: u32,
    rows: u32,
    scale: f64,
    profile: RenderProfile,
    tile_hashes: &'a mut [u64],
    tile_bins: &'a mut [Vec<usize>],
    cmd_counter: &'a mut usize,
}

impl TileBinWalker<'_> {
    fn visit_node_list(&mut self, plane: PaintPlane, nodes: &[LayerNode], state: WalkState) {
        let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
        if !needs_sort {
            for node in nodes {
                self.visit_node(plane, node, state);
            }
        } else {
            let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, n)| (n.z_order(), *idx));
            for (_, node) in indexed {
                self.visit_node(plane, node, state);
            }
        }
    }

    fn visit_node(&mut self, plane: PaintPlane, node: &LayerNode, state: WalkState) {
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
                if let Some(shape) = clip {
                    next = next.apply_clip(shape);
                }
                next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                if next.blend_mode == BlendMode::Normal {
                    next.blend_mode = *blend_mode;
                }
                next.isolated |= *isolation;
                self.visit_node_list(plane, children, next);
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                let mut next = state;
                next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                if next.blend_mode == BlendMode::Normal {
                    next.blend_mode = *blend_mode;
                }
                next.isolated = true;
                self.visit_node_list(plane, children, next);
            }
            LayerNode::Transform { matrix, child } => {
                let mut next = state;
                next.ctm = next.ctm.compose(matrix);
                self.visit_node(plane, child, next);
            }
            LayerNode::Clip { shape, child } => {
                let next = state.apply_clip(shape);
                self.visit_node(plane, child, next);
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                let mut next = state;
                next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                if next.blend_mode == BlendMode::Normal {
                    next.blend_mode = *blend_mode;
                }
                self.visit_node(plane, child, next);
            }
            LayerNode::Leaf { commands } => {
                self.visit_leaf(plane, commands, state);
            }
        }
    }

    fn visit_leaf(&mut self, plane: PaintPlane, commands: &[PaintCommand], initial: WalkState) {
        let mut st = initial;
        let mut ctm_stack: Vec<Transform2D> = Vec::new();
        let mut clip_stack: Vec<(Option<RectPx>, bool)> = Vec::new();
        let mut op_stack: Vec<(f32, BlendMode, bool)> = Vec::new();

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
                    clip_stack.push((st.active_clip, st.clip_empty));
                    st = st.apply_clip(shape);
                }
                PaintCommand::PopClip => {
                    if let Some((prev_clip, prev_empty)) = clip_stack.pop() {
                        st.active_clip = prev_clip;
                        st.clip_empty = prev_empty;
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    isolated,
                } => {
                    op_stack.push((st.opacity, st.blend_mode, st.isolated));
                    st.opacity = (st.opacity * *opacity).clamp(0.0, 1.0);
                    if st.blend_mode == BlendMode::Normal {
                        st.blend_mode = *blend_mode;
                    }
                    st.isolated |= *isolated;
                }
                PaintCommand::PopOpacity => {
                    if let Some((prev_op, prev_bm, prev_iso)) = op_stack.pop() {
                        st.opacity = prev_op;
                        st.blend_mode = prev_bm;
                        st.isolated = prev_iso;
                    }
                }
                _ => {
                    let cmd_idx = *self.cmd_counter;
                    *self.cmd_counter += 1;
                    if st.clip_empty {
                        continue;
                    }

                    let clipped_world = match command_tile_bounds(cmd, &st.ctm) {
                        Some(bb) => match st.active_clip {
                            Some(c) => rect_intersection(bb, c),
                            None => Some(bb),
                        },
                        None => {
                            // Degenerate vs genuinely unbounded: degenerate produces no ink,
                            // unbounded falls back to active_clip.
                            if matches!(
                                crate::paint::optimize::command_proven_ink_aabb(cmd, &st.ctm),
                                crate::paint::optimize::CommandInkBounds::Degenerate
                            ) {
                                None
                            } else {
                                st.active_clip
                            }
                        }
                    };

                    let Some(world_rect) = clipped_world else {
                        continue;
                    };
                    let dev_rect = scale_rect(world_rect, self.scale);
                    let Some((tx0, ty0, tx1, ty1)) =
                        device_rect_tile_range(dev_rect, self.cols, self.rows)
                    else {
                        continue;
                    };

                    let cmd_hash = hash_command(st.state_hash(plane), cmd);
                    let cols = self.cols as usize;
                    for ty in ty0..=ty1 {
                        let row_base = (ty as usize) * cols;
                        for tx in tx0..=tx1 {
                            let idx = row_base + tx as usize;
                            self.tile_hashes[idx] = self.tile_hashes[idx]
                                .rotate_left(7)
                                .wrapping_mul(ROLLING_PRIME)
                                ^ cmd_hash;
                            self.tile_bins[idx].push(cmd_idx);
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Dirty-Tile Filtered Command Replayer (Lazy Balanced Scope Stack)
// ============================================================================

struct ScopeFrame {
    open_cmds: Vec<PaintCommand>,
    close_cmds: Vec<PaintCommand>,
    emitted: bool,
}

struct DirtyReplayWalker<'a> {
    dirty_mask: &'a TileMask,
    scale: f64,
    profile: RenderProfile,
    scope_stack: Vec<ScopeFrame>,
    out: Vec<PaintCommand>,
}

impl DirtyReplayWalker<'_> {
    fn push_scope(&mut self, open_cmds: Vec<PaintCommand>, close_cmds: Vec<PaintCommand>) {
        self.scope_stack.push(ScopeFrame {
            open_cmds,
            close_cmds,
            emitted: false,
        });
    }

    fn pop_scope(&mut self) {
        if let Some(frame) = self.scope_stack.pop()
            && frame.emitted
        {
            self.out.extend(frame.close_cmds);
        }
    }

    fn emit_draw_command(&mut self, cmd: PaintCommand) {
        for frame in &mut self.scope_stack {
            if !frame.emitted {
                self.out.extend(frame.open_cmds.iter().cloned());
                frame.emitted = true;
            }
        }
        self.out.push(cmd);
    }

    fn visit_node_list(&mut self, nodes: &[LayerNode], state: WalkState) {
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

    fn visit_node(&mut self, node: &LayerNode, state: WalkState) {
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
                let has_transform = transform.is_some_and(|m| !is_near_identity(&m));
                let has_opacity =
                    (*opacity - 1.0).abs() > 1e-6 || *blend_mode != BlendMode::Normal || *isolation;
                let has_clip = clip.is_some();

                let mut open = Vec::new();
                let mut close = Vec::new();
                if has_transform && let Some(m) = transform {
                    next.ctm = next.ctm.compose(m);
                    open.push(PaintCommand::Save);
                    open.push(PaintCommand::ConcatTransform(*m));
                }
                if let Some(shape) = clip {
                    next = next.apply_clip(shape);
                    open.push(PaintCommand::PushClip {
                        shape: shape.clone(),
                    });
                }
                if has_opacity {
                    next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                    if next.blend_mode == BlendMode::Normal {
                        next.blend_mode = *blend_mode;
                    }
                    next.isolated |= *isolation;
                    open.push(PaintCommand::PushOpacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        isolated: *isolation,
                    });
                }

                // Close in strict LIFO order.
                if has_opacity {
                    close.push(PaintCommand::PopOpacity);
                }
                if has_clip {
                    close.push(PaintCommand::PopClip);
                }
                if has_transform {
                    close.push(PaintCommand::Restore);
                }

                // Quick subtree reject when clip rect misses all dirty tiles.
                if !next.clip_empty
                    && let Some(c) = next.active_clip
                    && !self
                        .dirty_mask
                        .intersects_rect_device(scale_rect(c, self.scale))
                {
                    return;
                }

                if !open.is_empty() {
                    self.push_scope(open, close);
                    self.visit_node_list(children, next);
                    self.pop_scope();
                } else {
                    self.visit_node_list(children, next);
                }
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                let mut next = state;
                next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                if next.blend_mode == BlendMode::Normal {
                    next.blend_mode = *blend_mode;
                }
                next.isolated = true;
                self.push_scope(
                    vec![PaintCommand::PushOpacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        isolated: true,
                    }],
                    vec![PaintCommand::PopOpacity],
                );
                self.visit_node_list(children, next);
                self.pop_scope();
            }
            LayerNode::Transform { matrix, child } => {
                if is_near_identity(matrix) {
                    self.visit_node(child, state);
                } else {
                    let mut next = state;
                    next.ctm = next.ctm.compose(matrix);
                    self.push_scope(
                        vec![PaintCommand::Save, PaintCommand::ConcatTransform(*matrix)],
                        vec![PaintCommand::Restore],
                    );
                    self.visit_node(child, next);
                    self.pop_scope();
                }
            }
            LayerNode::Clip { shape, child } => {
                let next = state.apply_clip(shape);
                if next.clip_empty {
                    return;
                }
                if let Some(c) = next.active_clip
                    && !self
                        .dirty_mask
                        .intersects_rect_device(scale_rect(c, self.scale))
                {
                    return;
                }
                self.push_scope(
                    vec![PaintCommand::PushClip {
                        shape: shape.clone(),
                    }],
                    vec![PaintCommand::PopClip],
                );
                self.visit_node(child, next);
                self.pop_scope();
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                let mut next = state;
                next.opacity = (next.opacity * *opacity).clamp(0.0, 1.0);
                if next.blend_mode == BlendMode::Normal {
                    next.blend_mode = *blend_mode;
                }
                self.push_scope(
                    vec![PaintCommand::PushOpacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        isolated: false,
                    }],
                    vec![PaintCommand::PopOpacity],
                );
                self.visit_node(child, next);
                self.pop_scope();
            }
            LayerNode::Leaf { commands } => {
                self.visit_leaf(commands, state);
            }
        }
    }

    fn visit_leaf(&mut self, commands: &[PaintCommand], initial: WalkState) {
        let mut st = initial;
        let mut ctm_stack: Vec<Transform2D> = Vec::new();
        let mut clip_stack: Vec<(Option<RectPx>, bool)> = Vec::new();
        let mut op_stack: Vec<(f32, BlendMode, bool)> = Vec::new();
        let base_scope_depth = self.scope_stack.len();

        for cmd in commands {
            if self.profile == RenderProfile::Print && is_command_editor_only(cmd) {
                continue;
            }
            match cmd {
                PaintCommand::Save => {
                    ctm_stack.push(st.ctm);
                    self.push_scope(vec![PaintCommand::Save], vec![PaintCommand::Restore]);
                }
                PaintCommand::Restore => {
                    if let Some(prev) = ctm_stack.pop() {
                        st.ctm = prev;
                    }
                    if self.scope_stack.len() > base_scope_depth {
                        self.pop_scope();
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    st.ctm = st.ctm.compose(m);
                    if self.scope_stack.len() > base_scope_depth
                        && let Some(top) = self.scope_stack.last_mut()
                        && !top.emitted
                    {
                        top.open_cmds.push(PaintCommand::ConcatTransform(*m));
                    } else {
                        self.emit_draw_command(PaintCommand::ConcatTransform(*m));
                    }
                }
                PaintCommand::PushClip { shape } => {
                    clip_stack.push((st.active_clip, st.clip_empty));
                    st = st.apply_clip(shape);
                    self.push_scope(
                        vec![PaintCommand::PushClip {
                            shape: shape.clone(),
                        }],
                        vec![PaintCommand::PopClip],
                    );
                }
                PaintCommand::PopClip => {
                    if let Some((prev_clip, prev_empty)) = clip_stack.pop() {
                        st.active_clip = prev_clip;
                        st.clip_empty = prev_empty;
                    }
                    if self.scope_stack.len() > base_scope_depth {
                        self.pop_scope();
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    isolated,
                } => {
                    op_stack.push((st.opacity, st.blend_mode, st.isolated));
                    st.opacity = (st.opacity * *opacity).clamp(0.0, 1.0);
                    if st.blend_mode == BlendMode::Normal {
                        st.blend_mode = *blend_mode;
                    }
                    st.isolated |= *isolated;
                    self.push_scope(
                        vec![PaintCommand::PushOpacity {
                            opacity: *opacity,
                            blend_mode: *blend_mode,
                            isolated: *isolated,
                        }],
                        vec![PaintCommand::PopOpacity],
                    );
                }
                PaintCommand::PopOpacity => {
                    if let Some((prev_op, prev_bm, prev_iso)) = op_stack.pop() {
                        st.opacity = prev_op;
                        st.blend_mode = prev_bm;
                        st.isolated = prev_iso;
                    }
                    if self.scope_stack.len() > base_scope_depth {
                        self.pop_scope();
                    }
                }
                _ => {
                    if st.clip_empty {
                        continue;
                    }
                    let clipped_world = match command_tile_bounds(cmd, &st.ctm) {
                        Some(bb) => match st.active_clip {
                            Some(c) => rect_intersection(bb, c),
                            None => Some(bb),
                        },
                        None => {
                            if matches!(
                                crate::paint::optimize::command_proven_ink_aabb(cmd, &st.ctm),
                                crate::paint::optimize::CommandInkBounds::Degenerate
                            ) {
                                None
                            } else {
                                st.active_clip
                            }
                        }
                    };
                    if let Some(world_rect) = clipped_world
                        && self
                            .dirty_mask
                            .intersects_rect_device(scale_rect(world_rect, self.scale))
                    {
                        self.emit_draw_command(cmd.clone());
                    }
                }
            }
        }

        // Balance any unclosed scopes left by malformed input leaves.
        while self.scope_stack.len() > base_scope_depth {
            self.pop_scope();
        }
    }
}

// ============================================================================
// Zero-Allocation Canonical FNV-1a Command Hasher
// ============================================================================

struct FnvHasher {
    state: u64,
}

impl FnvHasher {
    #[inline]
    const fn new() -> Self {
        Self {
            state: FNV_OFFSET_BASIS,
        }
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.state ^= u64::from(b);
            self.state = self.state.wrapping_mul(FNV_PRIME);
        }
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    #[inline]
    fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_i16(&mut self, v: i16) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_str(&mut self, s: &str) {
        self.write_u64(s.len() as u64);
        self.write_bytes(s.as_bytes());
    }

    /// Quantize float to 1/64 units (canonicalizing `-0.0` to `0` and NaN to sentinel)
    /// so `-0.0` vs `+0.0` or sub-1/128-px noise never causes spurious tile diffs.
    #[inline]
    fn write_f64_q64(&mut self, v: f64) {
        if !v.is_finite() {
            self.write_u8(0xFF);
            return;
        }
        let clean = if v == 0.0 { 0.0 } else { v };
        let q = (clean * 64.0).round() as i64;
        self.write_u8(0);
        self.write_i64(q);
    }

    #[inline]
    fn write_rect(&mut self, r: RectPx) {
        self.write_f64_q64(r.x);
        self.write_f64_q64(r.y);
        self.write_f64_q64(r.width);
        self.write_f64_q64(r.height);
    }

    #[inline]
    fn write_transform(&mut self, m: &Transform2D) {
        self.write_f64_q64(m.a);
        self.write_f64_q64(m.b);
        self.write_f64_q64(m.c);
        self.write_f64_q64(m.d);
        self.write_f64_q64(m.e);
        self.write_f64_q64(m.f);
    }

    #[inline]
    fn write_color(&mut self, c: PaintColor) {
        self.write_bytes(&[c.r, c.g, c.b, c.a]);
    }

    fn write_stops(&mut self, stops: &[GradientStop]) {
        self.write_u64(stops.len() as u64);
        for s in stops {
            self.write_f64_q64(s.offset * 1024.0);
            self.write_color(s.color);
        }
    }

    fn write_brush(&mut self, brush: &PaintBrush) {
        match brush {
            PaintBrush::Solid(c) => {
                self.write_u8(1);
                self.write_color(*c);
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                self.write_u8(2);
                self.write_f64_q64(*x0);
                self.write_f64_q64(*y0);
                self.write_f64_q64(*x1);
                self.write_f64_q64(*y1);
                self.write_u8(spread_tag(*spread));
                self.write_stops(stops);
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
                self.write_u8(3);
                self.write_f64_q64(*cx);
                self.write_f64_q64(*cy);
                self.write_f64_q64(*r);
                self.write_f64_q64(*fx);
                self.write_f64_q64(*fy);
                self.write_u8(spread_tag(*spread));
                self.write_stops(stops);
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                self.write_u8(4);
                self.write_f64_q64(*cx);
                self.write_f64_q64(*cy);
                self.write_f64_q64(*start_angle);
                self.write_stops(stops);
            }
            PaintBrush::SquareGradient { rect, stops } => {
                self.write_u8(5);
                self.write_rect(*rect);
                self.write_stops(stops);
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                self.write_u8(6);
                self.write_u8(*kind as u8);
                self.write_color(*fg);
                if let Some(b) = bg {
                    self.write_u8(1);
                    self.write_color(*b);
                } else {
                    self.write_u8(0);
                }
                self.write_f64_q64(*spacing_pt);
                self.write_f64_q64(*line_width_pt);
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            } => {
                self.write_u8(7);
                self.write_u32(resource_id.0);
                self.write_u8(image_fill_mode_tag(*mode));
                self.write_f64_q64(f64::from(*opacity));
                self.write_transform(transform);
            }
        }
    }

    fn write_stroke(&mut self, s: &StrokeStyle) {
        self.write_f64_q64(s.width);
        self.write_u64(s.dash_array.len() as u64);
        for &d in &s.dash_array {
            self.write_f64_q64(d);
        }
        self.write_f64_q64(s.dash_offset);
        self.write_u8(line_cap_tag(s.cap));
        self.write_u8(line_join_tag(s.join));
        self.write_f64_q64(s.miter_limit);
    }

    fn write_path(&mut self, p: &VectorPath) {
        self.write_u64(p.verbs.len() as u64);
        for verb in &p.verbs {
            match *verb {
                PathVerb::MoveTo { x, y } => {
                    self.write_u8(1);
                    self.write_f64_q64(x);
                    self.write_f64_q64(y);
                }
                PathVerb::LineTo { x, y } => {
                    self.write_u8(2);
                    self.write_f64_q64(x);
                    self.write_f64_q64(y);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    self.write_u8(3);
                    self.write_f64_q64(x1);
                    self.write_f64_q64(y1);
                    self.write_f64_q64(x);
                    self.write_f64_q64(y);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    self.write_u8(4);
                    self.write_f64_q64(x1);
                    self.write_f64_q64(y1);
                    self.write_f64_q64(x2);
                    self.write_f64_q64(y2);
                    self.write_f64_q64(x);
                    self.write_f64_q64(y);
                }
                PathVerb::Close => {
                    self.write_u8(5);
                }
            }
        }
    }

    fn write_image_effect(&mut self, e: &ImageEffectSpec) {
        self.write_u8(image_effect_tag(e.kind));
        self.write_u8(e.brightness as u8);
        self.write_u8(e.contrast as u8);
        self.write_u8(e.alpha);
        self.write_u8(u8::from(e.watermark));
    }

    fn write_decorations(&mut self, d: &TextDecorations) {
        if let Some(u) = d.underline {
            self.write_u8(1);
            self.write_u8(underline_style_tag(u.style));
            self.write_u8(underline_pos_tag(u.position));
            if let Some(c) = u.color {
                self.write_u8(1);
                self.write_color(c);
            } else {
                self.write_u8(0);
            }
        } else {
            self.write_u8(0);
        }
        if let Some(s) = d.strikeout {
            self.write_u8(1);
            self.write_u8(strikeout_style_tag(s.style));
            if let Some(c) = s.color {
                self.write_u8(1);
                self.write_color(c);
            } else {
                self.write_u8(0);
            }
        } else {
            self.write_u8(0);
        }
        if let Some(o) = d.overline {
            self.write_u8(1);
            self.write_u8(underline_style_tag(o.style));
            if let Some(c) = o.color {
                self.write_u8(1);
                self.write_color(c);
            } else {
                self.write_u8(0);
            }
        } else {
            self.write_u8(0);
        }
        self.write_u64(d.sym_marks.len() as u64);
        for m in &d.sym_marks {
            self.write_f64_q64(m.x);
            self.write_f64_q64(m.y);
            self.write_u8(sym_mark_tag(m.kind));
            self.write_f64_q64(m.size_px);
            if let Some(c) = m.color {
                self.write_u8(1);
                self.write_color(c);
            } else {
                self.write_u8(0);
            }
        }
        self.write_u8(outline_style_tag(d.outline));
        if let Some(c) = d.outline_color {
            self.write_u8(1);
            self.write_color(c);
        } else {
            self.write_u8(0);
        }
        if let Some(sh) = d.shadow {
            self.write_u8(1);
            self.write_u8(shadow_kind_tag(sh.kind));
            self.write_f64_q64(sh.offset_x_px);
            self.write_f64_q64(sh.offset_y_px);
            self.write_color(sh.color);
        } else {
            self.write_u8(0);
        }
        self.write_u8(emboss_tag(d.emboss));
        if let Some(rot) = d.rotated {
            self.write_u8(1);
            self.write_f64_q64(rot.angle_deg);
            self.write_f64_q64(rot.pivot_x);
            self.write_f64_q64(rot.pivot_y);
        } else {
            self.write_u8(0);
        }
        if let Some(ref ruby) = d.ruby {
            self.write_u8(1);
            self.write_str(&ruby.main_text);
            self.write_str(&ruby.sub_text);
            self.write_u8(ruby_pos_tag(ruby.position));
            self.write_u8(ruby_align_tag(ruby.align));
            self.write_f64_q64(ruby.sub_font_size_px);
            self.write_f64_q64(ruby.sub_x);
            self.write_f64_q64(ruby.sub_y);
            self.write_f64_q64(ruby.sub_width_px);
        } else {
            self.write_u8(0);
        }
        if let Some(c) = d.shade_color {
            self.write_u8(1);
            self.write_color(c);
        } else {
            self.write_u8(0);
        }
    }

    fn write_annotation(&mut self, link: &LinkAnnotation) {
        self.write_rect(link.rect);
        match &link.target {
            LinkTarget::Uri(u) => {
                self.write_u8(1);
                self.write_str(u);
            }
            LinkTarget::InternalDest { page, x, y } => {
                self.write_u8(2);
                self.write_u64(*page as u64);
                self.write_f64_q64(*x);
                self.write_f64_q64(*y);
            }
        }
        if let Some(ref title) = link.title {
            self.write_u8(1);
            self.write_str(title);
        } else {
            self.write_u8(0);
        }
    }

    #[inline]
    const fn finish(self) -> u64 {
        self.state
    }
}

fn hash_command(state_hash: u64, cmd: &PaintCommand) -> u64 {
    let mut h = FnvHasher::new();
    h.write_u64(state_hash);
    match cmd {
        PaintCommand::FillRect { rect, brush } => {
            h.write_u8(10);
            h.write_rect(*rect);
            h.write_brush(brush);
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            h.write_u8(11);
            h.write_rect(*rect);
            h.write_stroke(stroke);
            h.write_color(*color);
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
            h.write_u8(12);
            h.write_f64_q64(*x1);
            h.write_f64_q64(*y1);
            h.write_f64_q64(*x2);
            h.write_f64_q64(*y2);
            h.write_stroke(stroke);
            h.write_color(*color);
            h.write_u8(border_style_tag(*border_style));
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            h.write_u8(13);
            h.write_f64_q64(*cx);
            h.write_f64_q64(*cy);
            h.write_f64_q64(*rx);
            h.write_f64_q64(*ry);
            if let Some(b) = fill {
                h.write_u8(1);
                h.write_brush(b);
            } else {
                h.write_u8(0);
            }
            if let Some((s, c)) = stroke {
                h.write_u8(1);
                h.write_stroke(s);
                h.write_color(*c);
            } else {
                h.write_u8(0);
            }
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            h.write_u8(14);
            h.write_path(path);
            h.write_u8(fill_rule_tag(*fill_rule));
            h.write_brush(brush);
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            h.write_u8(15);
            h.write_path(path);
            h.write_stroke(stroke);
            h.write_color(*color);
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            h.write_u8(16);
            h.write_rect(*rect);
            h.write_u32(resource_id.0);
            if let Some(crop) = source_crop {
                h.write_u8(1);
                h.write_rect(*crop);
            } else {
                h.write_u8(0);
            }
            h.write_f64_q64(f64::from(*opacity));
            h.write_image_effect(effect);
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            h.write_u8(17);
            h.write_rect(*rect);
            h.write_str(mime);
            h.write_str(data_base64);
            h.write_f64_q64(f64::from(*opacity));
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
            ratio_percent,
            spacing_percent,
            decorations,
            source_id,
            editor_only,
        } => {
            h.write_u8(18);
            h.write_f64_q64(*x);
            h.write_f64_q64(*y);
            h.write_str(text);
            h.write_str(font_family);
            if let Some(fid) = font_resource_id {
                h.write_u8(1);
                h.write_u32(fid.0);
            } else {
                h.write_u8(0);
            }
            h.write_f64_q64(*font_size_px);
            h.write_u8(u8::from(*bold) | (u8::from(*italic) << 1) | (u8::from(*editor_only) << 2));
            h.write_color(*color);
            h.write_f64_q64(*width_px);
            h.write_u16(*ratio_percent);
            h.write_i16(*spacing_percent);
            h.write_decorations(decorations);
            if let Some(sid) = source_id {
                h.write_u8(1);
                h.write_u32(sid.0);
            } else {
                h.write_u8(0);
            }
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            h.write_u8(19);
            h.write_f64_q64(*x);
            h.write_f64_q64(*y);
            h.write_path(path);
            if let Some(c) = fill {
                h.write_u8(1);
                h.write_color(*c);
            } else {
                h.write_u8(0);
            }
            if let Some((s, c)) = stroke {
                h.write_u8(1);
                h.write_stroke(s);
                h.write_color(*c);
            } else {
                h.write_u8(0);
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            font_size_px,
        } => {
            h.write_u8(20);
            h.write_f64_q64(*x1);
            h.write_f64_q64(*x2);
            h.write_f64_q64(*baseline_y);
            h.write_u8(border_style_tag(*style));
            h.write_color(*color);
            h.write_f64_q64(*font_size_px);
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            h.write_u8(21);
            h.write_rect(*rect);
            h.write_u8(control_mark_tag(*kind));
            h.write_color(*color);
        }
        PaintCommand::Annotation(link) => {
            h.write_u8(22);
            h.write_annotation(link);
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            h.write_u8(23);
            h.write_rect(*rect);
            h.write_str(label);
            h.write_u8(u8::from(*is_table));
        }
        _ => {
            h.write_u8(0);
        }
    }
    h.finish()
}

const fn spread_tag(s: SpreadMode) -> u8 {
    match s {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

const fn image_fill_mode_tag(m: ImageFillMode) -> u8 {
    match m {
        ImageFillMode::TileAll => 0,
        ImageFillMode::TileHorzTop => 1,
        ImageFillMode::TileHorzBottom => 2,
        ImageFillMode::TileVertLeft => 3,
        ImageFillMode::TileVertRight => 4,
        ImageFillMode::Total => 5,
        ImageFillMode::Zoom => 6,
        ImageFillMode::Center => 7,
        ImageFillMode::CenterTop => 8,
        ImageFillMode::CenterBottom => 9,
        ImageFillMode::LeftCenter => 10,
        ImageFillMode::LeftTop => 11,
        ImageFillMode::LeftBottom => 12,
        ImageFillMode::RightCenter => 13,
        ImageFillMode::RightTop => 14,
        ImageFillMode::RightBottom => 15,
    }
}

const fn image_effect_tag(k: ImageEffectKind) -> u8 {
    match k {
        ImageEffectKind::RealPic => 0,
        ImageEffectKind::GrayScale => 1,
        ImageEffectKind::BlackWhite => 2,
        ImageEffectKind::Pattern8x8 => 3,
    }
}

const fn line_cap_tag(c: LineCap) -> u8 {
    match c {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

const fn line_join_tag(j: LineJoin) -> u8 {
    match j {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    }
}

const fn fill_rule_tag(r: FillRule) -> u8 {
    match r {
        FillRule::NonZero => 0,
        FillRule::EvenOdd => 1,
    }
}

const fn border_style_tag(b: BorderLineStyle) -> u8 {
    match b {
        BorderLineStyle::None => 0,
        BorderLineStyle::Solid => 1,
        BorderLineStyle::Dash => 2,
        BorderLineStyle::Dot => 3,
        BorderLineStyle::DashDot => 4,
        BorderLineStyle::DashDotDot => 5,
        BorderLineStyle::LongDash => 6,
        BorderLineStyle::CircleDot => 7,
        BorderLineStyle::DoubleSlim => 8,
        BorderLineStyle::SlimThick => 9,
        BorderLineStyle::ThickSlim => 10,
        BorderLineStyle::SlimThickSlim => 11,
        BorderLineStyle::Wave => 12,
        BorderLineStyle::DoubleWave => 13,
        BorderLineStyle::Thick3D => 14,
        BorderLineStyle::Thick3DReverse => 15,
        BorderLineStyle::Slim3D => 16,
        BorderLineStyle::Slim3DReverse => 17,
    }
}

const fn underline_style_tag(s: UnderlineStyle) -> u8 {
    match s {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Dotted => 3,
        UnderlineStyle::Dashed => 4,
        UnderlineStyle::DashDot => 5,
        UnderlineStyle::DashDotDot => 6,
        UnderlineStyle::Wave => 7,
        UnderlineStyle::DoubleWave => 8,
        UnderlineStyle::Thick => 9,
    }
}

const fn underline_pos_tag(p: UnderlinePosition) -> u8 {
    match p {
        UnderlinePosition::Bottom => 0,
        UnderlinePosition::Top => 1,
        UnderlinePosition::Center => 2,
    }
}

const fn strikeout_style_tag(s: StrikeoutStyle) -> u8 {
    match s {
        StrikeoutStyle::None => 0,
        StrikeoutStyle::Single => 1,
        StrikeoutStyle::Double => 2,
        StrikeoutStyle::Dashed => 3,
        StrikeoutStyle::Dotted => 4,
    }
}

const fn sym_mark_tag(k: SymMarkKind) -> u8 {
    match k {
        SymMarkKind::None => 0,
        SymMarkKind::DotAbove => 1,
        SymMarkKind::RingAbove => 2,
        SymMarkKind::Caron => 3,
        SymMarkKind::Tilde => 4,
        SymMarkKind::DotMiddle => 5,
        SymMarkKind::Colon => 6,
        SymMarkKind::Comma => 7,
        SymMarkKind::SesameFilled => 8,
        SymMarkKind::SesameOpen => 9,
    }
}

const fn outline_style_tag(s: TextOutlineStyle) -> u8 {
    match s {
        TextOutlineStyle::None => 0,
        TextOutlineStyle::Solid => 1,
        TextOutlineStyle::Dotted => 2,
        TextOutlineStyle::ThickSolid => 3,
        TextOutlineStyle::Dashed => 4,
        TextOutlineStyle::DashDot => 5,
        TextOutlineStyle::DashDotDot => 6,
    }
}

const fn shadow_kind_tag(k: TextShadowKind) -> u8 {
    match k {
        TextShadowKind::None => 0,
        TextShadowKind::Drop => 1,
        TextShadowKind::Continuous => 2,
    }
}

const fn emboss_tag(e: EmbossMode) -> u8 {
    match e {
        EmbossMode::None => 0,
        EmbossMode::Emboss => 1,
        EmbossMode::Engrave => 2,
    }
}

const fn ruby_pos_tag(p: RubyPosition) -> u8 {
    match p {
        RubyPosition::Top => 0,
        RubyPosition::Bottom => 1,
        RubyPosition::Center => 2,
    }
}

const fn ruby_align_tag(a: RubyAlign) -> u8 {
    match a {
        RubyAlign::Left => 0,
        RubyAlign::Center => 1,
        RubyAlign::Right => 2,
        RubyAlign::Distribute => 3,
        RubyAlign::Divide => 4,
    }
}

const fn control_mark_tag(k: ControlMarkKind) -> u8 {
    match k {
        ControlMarkKind::ParaEnd => 0,
        ControlMarkKind::LineBreak => 1,
        ControlMarkKind::Space => 2,
        ControlMarkKind::Tab => 3,
        ControlMarkKind::Field => 4,
    }
}

//! Skyline Bottom-Left 2D bin-packing [`GlyphAtlas`] with bit-packed [`GlyphAtlasKey`],
//! O(1) zero-allocation cache hits, generation-stamped LRU eviction/compaction, and
//! RGBA/alpha glyph blitting helpers.

use crate::paint::commands::PaintColor;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Bit-packed 64-bit glyph atlas cache key:
/// `font_id:16 | gid:16 | size_q4:14 | subpx_x:2 | subpx_y:2 | flags:14`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GlyphAtlasKey(pub u64);

/// Alias matching Campaign 2 §3.3 specification naming.
pub type AtlasGlyphKey = GlyphAtlasKey;

impl GlyphAtlasKey {
    pub const FLAG_SYNTH_BOLD: u16 = 1 << 0;
    pub const FLAG_SYNTH_ITALIC: u16 = 1 << 1;
    pub const FLAG_OUTLINE_ONLY: u16 = 1 << 2;

    const SIZE_MASK: u64 = (1 << 14) - 1;
    const SUBPX_MASK: u64 = (1 << 2) - 1;
    const FLAGS_MASK: u64 = (1 << 14) - 1;

    /// Pack `(font_id, gid, size_q4, subpx_x, subpx_y, flags)` into a single collision-free `u64`.
    #[inline]
    pub const fn new(
        font_id: u16,
        gid: u16,
        size_q4: u16,
        subpx_x: u8,
        subpx_y: u8,
        flags: u16,
    ) -> Self {
        let bits = (font_id as u64)
            | ((gid as u64) << 16)
            | (((size_q4 as u64) & Self::SIZE_MASK) << 32)
            | (((subpx_x as u64) & Self::SUBPX_MASK) << 46)
            | (((subpx_y as u64) & Self::SUBPX_MASK) << 48)
            | (((flags as u64) & Self::FLAGS_MASK) << 50);
        Self(bits)
    }

    /// Quantize a floating-point device pixel size (in quarter-pixels) and subpixel position
    /// into a [`GlyphAtlasKey`].
    #[inline]
    pub fn from_device_metrics(
        font_id: u16,
        gid: u16,
        device_size_px: f32,
        x_dev: f32,
        y_dev: f32,
        flags: u16,
    ) -> Self {
        let size_q4 = if device_size_px.is_finite() && device_size_px > 0.0 {
            (device_size_px * 4.0).round().clamp(1.0, 16_383.0) as u16
        } else {
            1
        };
        Self::new(
            font_id,
            gid,
            size_q4,
            Self::subpixel_bin(x_dev),
            Self::subpixel_bin(y_dev),
            flags,
        )
    }

    /// Quantize the fractional part of a device coordinate into one of 4 quarter-pixel bins (`0..=3`).
    #[inline]
    pub fn subpixel_bin(coord: f32) -> u8 {
        if !coord.is_finite() {
            return 0;
        }
        let frac = coord - coord.floor();
        (frac * 4.0).floor().clamp(0.0, 3.0) as u8
    }

    #[inline]
    pub const fn font_id(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    #[inline]
    pub const fn gid(self) -> u16 {
        ((self.0 >> 16) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn size_q4(self) -> u16 {
        ((self.0 >> 32) & Self::SIZE_MASK) as u16
    }

    #[inline]
    pub const fn subpx_x(self) -> u8 {
        ((self.0 >> 46) & Self::SUBPX_MASK) as u8
    }

    #[inline]
    pub const fn subpx_y(self) -> u8 {
        ((self.0 >> 48) & Self::SUBPX_MASK) as u8
    }

    #[inline]
    pub const fn flags(self) -> u16 {
        ((self.0 >> 50) & Self::FLAGS_MASK) as u16
    }

    #[inline]
    pub const fn subpx_offset_x(self) -> f32 {
        (self.subpx_x() as f32) * 0.25
    }

    #[inline]
    pub const fn subpx_offset_y(self) -> f32 {
        (self.subpx_y() as f32) * 0.25
    }
}

/// Cached glyph placement and bearings inside a [`GlyphAtlas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasEntry {
    pub page_index: u16,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub bearing_x: i16,
    pub bearing_y: i16,
    pub last_used_generation: u64,
}

/// Horizontal span in the Skyline Bottom-Left envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkylineNode {
    pub x: u16,
    pub y: u16,
    pub width: u16,
}

/// Telemetry reported by [`GlyphAtlas::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphAtlasStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub compactions: u64,
    pub entry_count: usize,
    pub page_count: usize,
    pub used_pixels: usize,
    pub total_pixels: usize,
}

impl GlyphAtlasStats {
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }

    pub fn occupancy_ratio(&self) -> f64 {
        if self.total_pixels == 0 {
            0.0
        } else {
            self.used_pixels as f64 / self.total_pixels as f64
        }
    }
}

/// Single A8 coverage texture page managed by a Skyline Bottom-Left bin packer.
#[derive(Debug, Clone)]
struct AtlasPage {
    width: u16,
    height: u16,
    skyline: Vec<SkylineNode>,
    pixels: Vec<u8>,
    used_pixels: usize,
    last_used_generation: u64,
}

impl AtlasPage {
    fn new(width: u16, height: u16, generation: u64) -> Self {
        let total = (width as usize).saturating_mul(height as usize);
        Self {
            width,
            height,
            skyline: vec![SkylineNode { x: 0, y: 0, width }],
            pixels: vec![0u8; total],
            used_pixels: 0,
            last_used_generation: generation,
        }
    }

    fn reset(&mut self, generation: u64) {
        self.skyline.clear();
        self.skyline.push(SkylineNode {
            x: 0,
            y: 0,
            width: self.width,
        });
        self.pixels.fill(0);
        self.used_pixels = 0;
        self.last_used_generation = generation;
    }

    /// Skyline Bottom-Left Best-Fit allocation for a rectangle of `(alloc_w, alloc_h)`.
    /// Minimizes `(top_y, wasted_area, x)`.
    fn allocate(&mut self, alloc_w: u16, alloc_h: u16) -> Option<(u16, u16)> {
        if alloc_w == 0 || alloc_h == 0 || alloc_w > self.width || alloc_h > self.height {
            return None;
        }

        let mut best: Option<(usize, u16, u16, u32)> = None; // (node_idx, x, y, waste)
        let mut best_top = u32::MAX;
        let mut best_waste = u32::MAX;
        let mut best_x = u16::MAX;

        for i in 0..self.skyline.len() {
            let start_x = self.skyline[i].x;
            if u32::from(start_x) + u32::from(alloc_w) > u32::from(self.width) {
                break;
            }
            if let Some((y, waste)) = self.fit_at(i, alloc_w, alloc_h) {
                let top = u32::from(y) + u32::from(alloc_h);
                let is_better = top < best_top
                    || (top == best_top && waste < best_waste)
                    || (top == best_top && waste == best_waste && start_x < best_x);
                if is_better {
                    best_top = top;
                    best_waste = waste;
                    best_x = start_x;
                    best = Some((i, start_x, y, waste));
                }
            }
        }

        let (best_idx, x, y, _waste) = best?;
        self.add_skyline_level(best_idx, x, y, alloc_w, alloc_h);
        self.used_pixels = self
            .used_pixels
            .saturating_add((alloc_w as usize).saturating_mul(alloc_h as usize));
        Some((x, y))
    }

    /// Evaluate placing `(alloc_w, alloc_h)` starting at skyline segment `index`.
    /// Returns `Some((base_y, wasted_area))` if it fits inside page height.
    fn fit_at(&self, index: usize, alloc_w: u16, alloc_h: u16) -> Option<(u16, u32)> {
        let start_x = self.skyline[index].x;
        let end_x = u32::from(start_x) + u32::from(alloc_w);
        if end_x > u32::from(self.width) {
            return None;
        }

        let mut width_left = i32::from(alloc_w);
        let mut i = index;
        let mut max_y = self.skyline[index].y;

        while width_left > 0 {
            let node = self.skyline.get(i)?;
            if node.y > max_y {
                max_y = node.y;
            }
            if u32::from(max_y) + u32::from(alloc_h) > u32::from(self.height) {
                return None;
            }
            width_left -= i32::from(node.width);
            i += 1;
        }

        // Compute wasted gap area under the candidate rectangle.
        let mut waste: u32 = 0;
        let mut rem = u32::from(alloc_w);
        let mut j = index;
        while rem > 0 {
            let node = self.skyline[j];
            let span = rem.min(u32::from(node.width));
            waste = waste.saturating_add(span.saturating_mul(u32::from(max_y - node.y)));
            rem -= span;
            j += 1;
        }

        Some((max_y, waste))
    }

    fn add_skyline_level(&mut self, index: usize, x: u16, y: u16, w: u16, h: u16) {
        let new_node = SkylineNode {
            x,
            y: y + h,
            width: w,
        };
        self.skyline.insert(index, new_node);

        let new_right = u32::from(x) + u32::from(w);
        let i = index + 1;
        while i < self.skyline.len() {
            let cur_x = u32::from(self.skyline[i].x);
            let cur_right = cur_x + u32::from(self.skyline[i].width);
            if cur_x < new_right {
                if cur_right <= new_right {
                    self.skyline.remove(i);
                    continue;
                }
                let shrink = (new_right - cur_x) as u16;
                self.skyline[i].x += shrink;
                self.skyline[i].width -= shrink;
                break;
            }
            break;
        }

        self.merge_skyline();
    }

    /// Coalesce adjacent skyline segments with identical `y` into single spans.
    fn merge_skyline(&mut self) {
        let mut i = 0;
        while i + 1 < self.skyline.len() {
            if self.skyline[i].y == self.skyline[i + 1].y {
                self.skyline[i].width = self.skyline[i]
                    .width
                    .saturating_add(self.skyline[i + 1].width);
                self.skyline.remove(i + 1);
            } else {
                i += 1;
            }
        }
    }

    fn copy_glyph_in(&mut self, x: u16, y: u16, w: u16, h: u16, alpha_bitmap: &[u8]) {
        let stride = self.width as usize;
        let w_us = w as usize;
        let h_us = h as usize;
        for row in 0..h_us {
            let src_start = row * w_us;
            let src_end = src_start + w_us;
            if src_start >= alpha_bitmap.len() {
                break;
            }
            let copy_len = src_end.min(alpha_bitmap.len()) - src_start;
            let dst_start = (y as usize + row) * stride + x as usize;
            if dst_start + copy_len <= self.pixels.len() {
                self.pixels[dst_start..dst_start + copy_len]
                    .copy_from_slice(&alpha_bitmap[src_start..src_start + copy_len]);
            }
        }
    }

    fn extract_glyph(&self, x: u16, y: u16, w: u16, h: u16) -> Vec<u8> {
        let stride = self.width as usize;
        let w_us = w as usize;
        let h_us = h as usize;
        let mut out = vec![0u8; w_us * h_us];
        for row in 0..h_us {
            let src_start = (y as usize + row) * stride + x as usize;
            let dst_start = row * w_us;
            if src_start + w_us <= self.pixels.len() {
                out[dst_start..dst_start + w_us]
                    .copy_from_slice(&self.pixels[src_start..src_start + w_us]);
            }
        }
        out
    }
}

/// Skyline Bottom-Left 2D bin-packing single-channel A8 glyph coverage atlas.
///
/// Supports O(1) zero-allocation cache hits, 1 px transparent anti-bleed padding gutters,
/// multi-page LRU page eviction, single-page generation-stamped LRU compaction, and fast
/// tinted RGBA/alpha blitting.
#[derive(Debug, Clone)]
pub struct GlyphAtlas {
    page_width: u16,
    page_height: u16,
    padding: u16,
    max_pages: usize,
    generation: u64,
    pages: Vec<AtlasPage>,
    entries: HashMap<GlyphAtlasKey, AtlasEntry>,
    hits: u64,
    misses: u64,
    evictions: u64,
    compactions: u64,
}

impl GlyphAtlas {
    /// Create a single-page `width × height` A8 glyph atlas with a 1 px padding gutter
    /// (e.g. `GlyphAtlas::new(2048, 2048)`).
    pub fn new(width: u16, height: u16) -> Self {
        Self::with_options(width, height, 1, 1)
    }

    /// Create a multi-page glyph atlas (e.g. `1024 × 1024 × 8` pages = 8 MiB cap).
    pub fn with_max_pages(width: u16, height: u16, max_pages: usize) -> Self {
        Self::with_options(width, height, max_pages, 1)
    }

    /// Create a glyph atlas with explicit dimensions, page pool cap, and pixel gutter padding.
    pub fn with_options(width: u16, height: u16, max_pages: usize, padding: u16) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let max_pages = max_pages.max(1);
        Self {
            page_width: w,
            page_height: h,
            padding,
            max_pages,
            generation: 1,
            pages: vec![AtlasPage::new(w, h, 1)],
            entries: HashMap::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
            compactions: 0,
        }
    }

    #[inline]
    pub const fn page_width(&self) -> u16 {
        self.page_width
    }

    #[inline]
    pub const fn page_height(&self) -> u16 {
        self.page_height
    }

    #[inline]
    pub const fn padding(&self) -> u16 {
        self.padding
    }

    #[inline]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Advance the frame/epoch generation stamp used by LRU eviction & compaction.
    #[inline]
    pub fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.generation
    }

    /// O(1) zero-allocation cache-hit query. Stamps the entry & its page with the current generation.
    #[inline]
    pub fn get(&mut self, key: GlyphAtlasKey) -> Option<AtlasEntry> {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used_generation = self.generation;
            if let Some(page) = self.pages.get_mut(entry.page_index as usize) {
                page.last_used_generation = self.generation;
            }
            self.hits += 1;
            Some(*entry)
        } else {
            self.misses += 1;
            None
        }
    }

    /// Immutable O(1) lookup without mutating hit/miss counters or LRU timestamps.
    #[inline]
    pub fn peek(&self, key: GlyphAtlasKey) -> Option<AtlasEntry> {
        self.entries.get(&key).copied()
    }

    #[inline]
    pub fn contains(&self, key: GlyphAtlasKey) -> bool {
        self.entries.contains_key(&key)
    }

    /// Inspect skyline segments of `page_index` (useful for packing diagnostics and tests).
    pub fn page_skyline(&self, page_index: usize) -> Option<&[SkylineNode]> {
        self.pages.get(page_index).map(|p| p.skyline.as_slice())
    }

    /// Borrow the raw single-channel A8 coverage buffer of `page_index`.
    pub fn page_pixels(&self, page_index: usize) -> Option<&[u8]> {
        self.pages.get(page_index).map(|p| p.pixels.as_slice())
    }

    /// Read a single cached alpha coverage texel from `entry` at `(local_x, local_y)`.
    #[inline]
    pub fn glyph_alpha(&self, entry: &AtlasEntry, local_x: u16, local_y: u16) -> u8 {
        if local_x >= entry.w || local_y >= entry.h {
            return 0;
        }
        let Some(page) = self.pages.get(entry.page_index as usize) else {
            return 0;
        };
        let px = entry.x as usize + local_x as usize;
        let py = entry.y as usize + local_y as usize;
        page.pixels
            .get(py * (page.width as usize) + px)
            .copied()
            .unwrap_or(0)
    }

    /// Insert (or return existing) glyph bitmap into the atlas using Skyline Bottom-Left packing.
    ///
    /// Automatically allocates a new page (up to `max_pages`), evicts the LRU page (when
    /// `max_pages > 1`), or compacts/evicts stale generation entries (when `max_pages == 1`)
    /// if the current skyline is full. Returns `None` only if `w + 2*padding > page_width` or
    /// `h + 2*padding > page_height`.
    pub fn insert(
        &mut self,
        key: GlyphAtlasKey,
        w: u16,
        h: u16,
        bearing_x: i16,
        bearing_y: i16,
        alpha_bitmap: &[u8],
    ) -> Option<AtlasEntry> {
        if let Some(existing) = self.entries.get_mut(&key) {
            existing.last_used_generation = self.generation;
            if let Some(page) = self.pages.get_mut(existing.page_index as usize) {
                page.last_used_generation = self.generation;
            }
            return Some(*existing);
        }

        // Zero-area glyphs (e.g. whitespace) cache cleanly without consuming skyline area.
        if w == 0 || h == 0 {
            let entry = AtlasEntry {
                page_index: 0,
                x: 0,
                y: 0,
                w: 0,
                h: 0,
                bearing_x,
                bearing_y,
                last_used_generation: self.generation,
            };
            self.entries.insert(key, entry);
            return Some(entry);
        }

        let pad2 = self.padding.checked_mul(2)?;
        let alloc_w = w.checked_add(pad2)?;
        let alloc_h = h.checked_add(pad2)?;
        if alloc_w > self.page_width || alloc_h > self.page_height {
            return None;
        }

        // 1. Try existing pages in deterministic order.
        if let Some((page_idx, ox, oy)) = self.try_allocate_existing(alloc_w, alloc_h) {
            return Some(self.commit_entry(
                key,
                page_idx,
                ox,
                oy,
                w,
                h,
                bearing_x,
                bearing_y,
                alpha_bitmap,
            ));
        }

        // 2. Allocate a fresh page if under max_pages budget.
        if self.pages.len() < self.max_pages {
            let page_idx = self.pages.len();
            self.pages.push(AtlasPage::new(
                self.page_width,
                self.page_height,
                self.generation,
            ));
            if let Some((ox, oy)) = self.pages[page_idx].allocate(alloc_w, alloc_h) {
                return Some(self.commit_entry(
                    key,
                    page_idx,
                    ox,
                    oy,
                    w,
                    h,
                    bearing_x,
                    bearing_y,
                    alpha_bitmap,
                ));
            }
        }

        // 3. Multi-page LRU page eviction.
        if self.pages.len() > 1 {
            let victim = self.select_lru_page();
            self.evict_page(victim);
            if let Some((ox, oy)) = self.pages[victim].allocate(alloc_w, alloc_h) {
                return Some(self.commit_entry(
                    key,
                    victim,
                    ox,
                    oy,
                    w,
                    h,
                    bearing_x,
                    bearing_y,
                    alpha_bitmap,
                ));
            }
        }

        // 4. Single-page generation-stamped LRU eviction + skyline compaction.
        self.evict_lru_and_compact_page0();
        if let Some((ox, oy)) = self.pages[0].allocate(alloc_w, alloc_h) {
            return Some(self.commit_entry(
                key,
                0,
                ox,
                oy,
                w,
                h,
                bearing_x,
                bearing_y,
                alpha_bitmap,
            ));
        }

        // 5. Fallback: if surviving hot entries still prevented fit, clear page 0 completely.
        self.evict_page(0);
        let (ox, oy) = self.pages[0].allocate(alloc_w, alloc_h)?;
        Some(self.commit_entry(key, 0, ox, oy, w, h, bearing_x, bearing_y, alpha_bitmap))
    }

    /// Proactively evict all entries with `last_used_generation < min_generation` and compact
    /// surviving entries into fresh dense skylines.
    pub fn compact_older_than(&mut self, min_generation: u64) -> usize {
        let mut evicted = 0usize;
        for page_idx in 0..self.pages.len() {
            let mut survivors: Vec<(GlyphAtlasKey, AtlasEntry, Vec<u8>)> = Vec::new();
            let mut to_remove: Vec<GlyphAtlasKey> = Vec::new();
            for (&k, &entry) in &self.entries {
                if entry.page_index as usize != page_idx {
                    continue;
                }
                if entry.last_used_generation < min_generation {
                    to_remove.push(k);
                } else if entry.w > 0 && entry.h > 0 {
                    let pixels =
                        self.pages[page_idx].extract_glyph(entry.x, entry.y, entry.w, entry.h);
                    survivors.push((k, entry, pixels));
                }
            }
            if to_remove.is_empty() {
                continue;
            }
            for k in to_remove {
                self.entries.remove(&k);
                evicted += 1;
            }
            self.repack_page(page_idx, survivors);
        }
        self.evictions += evicted as u64;
        evicted
    }

    /// Clear all pages and cached glyph entries while keeping allocated backing buffers.
    pub fn clear(&mut self) {
        self.entries.clear();
        for page in &mut self.pages {
            page.reset(self.generation);
        }
    }

    pub fn stats(&self) -> GlyphAtlasStats {
        let used_pixels = self.pages.iter().map(|p| p.used_pixels).sum();
        let total_pixels = self
            .pages
            .iter()
            .map(|p| (p.width as usize).saturating_mul(p.height as usize))
            .sum();
        GlyphAtlasStats {
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
            compactions: self.compactions,
            entry_count: self.entries.len(),
            page_count: self.pages.len(),
            used_pixels,
            total_pixels,
        }
    }

    /// Blit a cached glyph onto a **premultiplied** RGBA8 buffer (`[R, G, B, A]` per pixel,
    /// matching `tiny-skia::Pixmap`) using Porter-Duff `SrcOver` compositing tinted by `color`.
    ///
    /// Destination origin is `(pen_x + entry.bearing_x, pen_y + entry.bearing_y)`.
    /// Optional `clip` is `(clip_x0, clip_y0, clip_x1, clip_y1)` in destination pixel coordinates.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_rgba_premul(
        &self,
        entry: &AtlasEntry,
        color: PaintColor,
        pen_x: i32,
        pen_y: i32,
        dst_rgba: &mut [u8],
        dst_width: u32,
        dst_height: u32,
        clip: Option<(i32, i32, i32, i32)>,
    ) {
        if entry.w == 0 || entry.h == 0 || color.a == 0 || dst_width == 0 || dst_height == 0 {
            return;
        }
        let Some(page) = self.pages.get(entry.page_index as usize) else {
            return;
        };
        let dst_x0 = pen_x + i32::from(entry.bearing_x);
        let dst_y0 = pen_y + i32::from(entry.bearing_y);
        let (cx0, cy0, cx1, cy1) = match clip {
            Some((x0, y0, x1, y1)) => (
                x0.max(0),
                y0.max(0),
                x1.min(dst_width as i32),
                y1.min(dst_height as i32),
            ),
            None => (0, 0, dst_width as i32, dst_height as i32),
        };

        let rx0 = dst_x0.max(cx0);
        let ry0 = dst_y0.max(cy0);
        let rx1 = (dst_x0 + i32::from(entry.w)).min(cx1);
        let ry1 = (dst_y0 + i32::from(entry.h)).min(cy1);
        if rx1 <= rx0 || ry1 <= ry0 {
            return;
        }

        let src_stride = page.width as usize;
        let dst_stride = (dst_width as usize) * 4;
        let sr = u32::from(color.r);
        let sg = u32::from(color.g);
        let sb = u32::from(color.b);
        let sa = u32::from(color.a);

        for dy in ry0..ry1 {
            let sy = (entry.y as usize) + (dy - dst_y0) as usize;
            let src_row = sy * src_stride;
            let dst_row = (dy as usize) * dst_stride;

            for dx in rx0..rx1 {
                let sx = (entry.x as usize) + (dx - dst_x0) as usize;
                let cov = u32::from(page.pixels[src_row + sx]);
                if cov == 0 {
                    continue;
                }
                let eff_a = div255(cov * sa);
                if eff_a == 0 {
                    continue;
                }
                let inv_a = 255 - eff_a;
                let sp_r = div255(sr * eff_a);
                let sp_g = div255(sg * eff_a);
                let sp_b = div255(sb * eff_a);

                let off = dst_row + (dx as usize) * 4;
                if off + 4 > dst_rgba.len() {
                    break;
                }
                dst_rgba[off] = (sp_r + div255(u32::from(dst_rgba[off]) * inv_a)).min(255) as u8;
                dst_rgba[off + 1] =
                    (sp_g + div255(u32::from(dst_rgba[off + 1]) * inv_a)).min(255) as u8;
                dst_rgba[off + 2] =
                    (sp_b + div255(u32::from(dst_rgba[off + 2]) * inv_a)).min(255) as u8;
                dst_rgba[off + 3] =
                    (eff_a + div255(u32::from(dst_rgba[off + 3]) * inv_a)).min(255) as u8;
            }
        }
    }

    /// Blit a cached glyph onto a **straight-alpha** RGBA8 buffer (`[R, G, B, A]`) using
    /// Porter-Duff `SrcOver` compositing tinted by `color`.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_rgba_over(
        &self,
        entry: &AtlasEntry,
        color: PaintColor,
        pen_x: i32,
        pen_y: i32,
        dst_rgba: &mut [u8],
        dst_width: u32,
        dst_height: u32,
        clip: Option<(i32, i32, i32, i32)>,
    ) {
        if entry.w == 0 || entry.h == 0 || color.a == 0 || dst_width == 0 || dst_height == 0 {
            return;
        }
        let Some(page) = self.pages.get(entry.page_index as usize) else {
            return;
        };
        let dst_x0 = pen_x + i32::from(entry.bearing_x);
        let dst_y0 = pen_y + i32::from(entry.bearing_y);
        let (cx0, cy0, cx1, cy1) = match clip {
            Some((x0, y0, x1, y1)) => (
                x0.max(0),
                y0.max(0),
                x1.min(dst_width as i32),
                y1.min(dst_height as i32),
            ),
            None => (0, 0, dst_width as i32, dst_height as i32),
        };

        let rx0 = dst_x0.max(cx0);
        let ry0 = dst_y0.max(cy0);
        let rx1 = (dst_x0 + i32::from(entry.w)).min(cx1);
        let ry1 = (dst_y0 + i32::from(entry.h)).min(cy1);
        if rx1 <= rx0 || ry1 <= ry0 {
            return;
        }

        let src_stride = page.width as usize;
        let dst_stride = (dst_width as usize) * 4;
        let sr = f32::from(color.r);
        let sg = f32::from(color.g);
        let sb = f32::from(color.b);
        let sa = f32::from(color.a) / 255.0;

        for dy in ry0..ry1 {
            let sy = (entry.y as usize) + (dy - dst_y0) as usize;
            let src_row = sy * src_stride;
            let dst_row = (dy as usize) * dst_stride;

            for dx in rx0..rx1 {
                let sx = (entry.x as usize) + (dx - dst_x0) as usize;
                let cov = page.pixels[src_row + sx];
                if cov == 0 {
                    continue;
                }
                let src_a = (f32::from(cov) / 255.0) * sa;
                if src_a <= 0.0 {
                    continue;
                }
                let off = dst_row + (dx as usize) * 4;
                if off + 4 > dst_rgba.len() {
                    break;
                }
                let dst_a = f32::from(dst_rgba[off + 3]) / 255.0;
                let out_a = src_a + dst_a * (1.0 - src_a);
                if out_a <= 0.0 {
                    continue;
                }
                let inv_out = 1.0 / out_a;
                let dst_w = dst_a * (1.0 - src_a);
                dst_rgba[off] = ((sr * src_a + f32::from(dst_rgba[off]) * dst_w) * inv_out)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                dst_rgba[off + 1] = ((sg * src_a + f32::from(dst_rgba[off + 1]) * dst_w) * inv_out)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                dst_rgba[off + 2] = ((sb * src_a + f32::from(dst_rgba[off + 2]) * dst_w) * inv_out)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                dst_rgba[off + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    /// Blit a cached glyph's raw A8 coverage directly into a single-channel alpha buffer using
    /// saturating `SrcOver` alpha compositing (`out_a = src + dst * (1 - src)`).
    #[allow(clippy::too_many_arguments)]
    pub fn blit_alpha(
        &self,
        entry: &AtlasEntry,
        pen_x: i32,
        pen_y: i32,
        dst_alpha: &mut [u8],
        dst_width: u32,
        dst_height: u32,
        clip: Option<(i32, i32, i32, i32)>,
    ) {
        if entry.w == 0 || entry.h == 0 || dst_width == 0 || dst_height == 0 {
            return;
        }
        let Some(page) = self.pages.get(entry.page_index as usize) else {
            return;
        };
        let dst_x0 = pen_x + i32::from(entry.bearing_x);
        let dst_y0 = pen_y + i32::from(entry.bearing_y);
        let (cx0, cy0, cx1, cy1) = match clip {
            Some((x0, y0, x1, y1)) => (
                x0.max(0),
                y0.max(0),
                x1.min(dst_width as i32),
                y1.min(dst_height as i32),
            ),
            None => (0, 0, dst_width as i32, dst_height as i32),
        };
        let rx0 = dst_x0.max(cx0);
        let ry0 = dst_y0.max(cy0);
        let rx1 = (dst_x0 + i32::from(entry.w)).min(cx1);
        let ry1 = (dst_y0 + i32::from(entry.h)).min(cy1);
        if rx1 <= rx0 || ry1 <= ry0 {
            return;
        }
        let src_stride = page.width as usize;
        let dst_stride = dst_width as usize;
        for dy in ry0..ry1 {
            let sy = (entry.y as usize) + (dy - dst_y0) as usize;
            let src_row = sy * src_stride;
            let dst_row = (dy as usize) * dst_stride;
            for dx in rx0..rx1 {
                let sx = (entry.x as usize) + (dx - dst_x0) as usize;
                let src = u32::from(page.pixels[src_row + sx]);
                if src == 0 {
                    continue;
                }
                let off = dst_row + (dx as usize);
                if off >= dst_alpha.len() {
                    break;
                }
                let dst = u32::from(dst_alpha[off]);
                dst_alpha[off] = (src + div255(dst * (255 - src))).min(255) as u8;
            }
        }
    }

    // ------------------------------------------------------------------------
    // Internal allocation, eviction & compaction helpers
    // ------------------------------------------------------------------------

    fn try_allocate_existing(&mut self, alloc_w: u16, alloc_h: u16) -> Option<(usize, u16, u16)> {
        for (idx, page) in self.pages.iter_mut().enumerate() {
            if let Some((ox, oy)) = page.allocate(alloc_w, alloc_h) {
                return Some((idx, ox, oy));
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_entry(
        &mut self,
        key: GlyphAtlasKey,
        page_idx: usize,
        ox: u16,
        oy: u16,
        w: u16,
        h: u16,
        bearing_x: i16,
        bearing_y: i16,
        alpha_bitmap: &[u8],
    ) -> AtlasEntry {
        let gx = ox + self.padding;
        let gy = oy + self.padding;
        self.pages[page_idx].copy_glyph_in(gx, gy, w, h, alpha_bitmap);
        self.pages[page_idx].last_used_generation = self.generation;
        let entry = AtlasEntry {
            page_index: page_idx as u16,
            x: gx,
            y: gy,
            w,
            h,
            bearing_x,
            bearing_y,
            last_used_generation: self.generation,
        };
        self.entries.insert(key, entry);
        entry
    }

    fn select_lru_page(&self) -> usize {
        self.pages
            .iter()
            .enumerate()
            .min_by_key(|&(idx, p)| (p.last_used_generation, idx))
            .map_or(0, |(idx, _)| idx)
    }

    fn evict_page(&mut self, page_idx: usize) {
        let before = self.entries.len();
        self.entries
            .retain(|_, e| e.page_index as usize != page_idx);
        self.evictions += (before - self.entries.len()) as u64;
        self.pages[page_idx].reset(self.generation);
    }

    fn evict_lru_and_compact_page0(&mut self) {
        let mut page0_items: Vec<(GlyphAtlasKey, AtlasEntry)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.page_index == 0 && e.w > 0 && e.h > 0)
            .map(|(&k, &e)| (k, e))
            .collect();

        if page0_items.is_empty() {
            self.pages[0].reset(self.generation);
            return;
        }

        // Deterministic LRU ordering: oldest generation first, then key value.
        page0_items.sort_by_key(|&(k, e)| (e.last_used_generation, k.0));

        // Evict all entries strictly older than current generation if any exist;
        // otherwise evict the oldest half of entries so the most recently used glyphs survive.
        let older_count = page0_items
            .iter()
            .take_while(|(_, e)| e.last_used_generation < self.generation)
            .count();
        let evict_count = if older_count > 0 {
            older_count
        } else {
            (page0_items.len() / 2).max(1)
        };

        for &(k, _) in &page0_items[..evict_count] {
            self.entries.remove(&k);
            self.evictions += 1;
        }

        let mut survivors: Vec<(GlyphAtlasKey, AtlasEntry, Vec<u8>)> =
            Vec::with_capacity(page0_items.len() - evict_count);
        for &(k, e) in &page0_items[evict_count..] {
            let pixels = self.pages[0].extract_glyph(e.x, e.y, e.w, e.h);
            survivors.push((k, e, pixels));
        }

        self.repack_page(0, survivors);
    }

    fn repack_page(
        &mut self,
        page_idx: usize,
        mut survivors: Vec<(GlyphAtlasKey, AtlasEntry, Vec<u8>)>,
    ) {
        // Sort survivors tallest-first (deterministic tie-break by width, then key) for tight
        // skyline repacking.
        survivors.sort_by(|a, b| {
            b.1.h
                .cmp(&a.1.h)
                .then_with(|| b.1.w.cmp(&a.1.w))
                .then_with(|| a.0.0.cmp(&b.0.0))
        });

        self.pages[page_idx].reset(self.generation);
        let pad2 = self.padding.saturating_mul(2);
        for (k, mut entry, pixels) in survivors {
            let alloc_w = entry.w.saturating_add(pad2);
            let alloc_h = entry.h.saturating_add(pad2);
            if let Some((ox, oy)) = self.pages[page_idx].allocate(alloc_w, alloc_h) {
                entry.x = ox + self.padding;
                entry.y = oy + self.padding;
                self.pages[page_idx].copy_glyph_in(entry.x, entry.y, entry.w, entry.h, &pixels);
                self.entries.insert(k, entry);
            } else {
                self.entries.remove(&k);
                self.evictions += 1;
            }
        }
        self.compactions += 1;
    }
}

/// Fast exact division by 255 for `v` in `0..=65025` (`(v + 128 + ((v + 128) >> 8)) >> 8`).
#[inline]
const fn div255(v: u32) -> u32 {
    let t = v + 128;
    (t + (t >> 8)) >> 8
}

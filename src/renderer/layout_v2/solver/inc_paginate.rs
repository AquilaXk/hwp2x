//! Incremental diff-based re-pagination bridge connecting [`PageCheckpoint`] early termination
//! with [`TileMask`] / [`TileGrid`] 256×256 dirty-rectangle computation (Wave 16, 100% WASM-safe).

use crate::paint::tiles::{TILE_SIZE_PX, TileGrid, TileMask, diff_grids};
use crate::renderer::layout_v2::checkpoint::{
    IncrementalRelayoutStats, PageCheckpoint, find_dirty_start_page, quantize_px,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;

/// Structural edit span describing a modified paragraph range in a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentEditSpan {
    pub section_idx: usize,
    /// First edited paragraph index (0-based, inclusive).
    pub para_start: usize,
    /// Last edited paragraph index (0-based, inclusive).
    pub para_end: usize,
    /// Step back 1 page inside the same section when `keep_with_next` or `widow_orphan`
    /// constraints may span the preceding page boundary.
    pub affects_keep_chain: bool,
    /// Invalidate starting from the first page of `section_idx` (e.g. margin/orientation change).
    pub affects_section_geometry: bool,
}

impl DocumentEditSpan {
    /// Single-paragraph content edit without section geometry changes.
    #[inline]
    pub const fn single_paragraph(section_idx: usize, para_idx: usize) -> Self {
        Self {
            section_idx,
            para_start: para_idx,
            para_end: para_idx,
            affects_keep_chain: false,
            affects_section_geometry: false,
        }
    }

    /// Single-paragraph edit that also triggers keep-chain step-back.
    #[inline]
    pub const fn single_paragraph_with_keep(section_idx: usize, para_idx: usize) -> Self {
        Self {
            section_idx,
            para_start: para_idx,
            para_end: para_idx,
            affects_keep_chain: true,
            affects_section_geometry: false,
        }
    }
}

/// Visual bounding box and content fingerprint of one laid-out block/line slice on a page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BlockVisualRect {
    pub section_idx: usize,
    pub para_idx: usize,
    pub line_start: usize,
    pub line_end: usize,
    /// Bounding box in CSS pixels (origin at top-left of the page).
    pub rect_css: RectPx,
    /// Deterministic structural/content hash of this visual slice.
    pub content_hash: u64,
}

impl BlockVisualRect {
    #[inline]
    fn key(&self) -> (usize, usize, usize, usize) {
        (
            self.section_idx,
            self.para_idx,
            self.line_start,
            self.line_end,
        )
    }

    #[inline]
    fn quantized_signature(&self) -> (u64, i64, i64, i64, i64) {
        (
            self.content_hash,
            quantize_px(self.rect_css.x),
            quantize_px(self.rect_css.y),
            quantize_px(self.rect_css.width),
            quantize_px(self.rect_css.height),
        )
    }
}

/// Cached layout + tile metadata snapshot for a single rendered page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageLayoutSnapshot {
    pub page_index: usize,
    pub entry_checkpoint: PageCheckpoint,
    pub exit_checkpoint: PageCheckpoint,
    pub width_px: f64,
    pub height_px: f64,
    /// Device-to-CSS pixel scale (`zoom * dpr`, default `1.0`).
    pub scale: f64,
    /// Whether this page contains dynamic `TotalPage` fields that must repaint if page count changes.
    pub has_total_page_field: bool,
    /// Optional full 256×256 [`TileGrid`] hash index from `paint::tiles`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tile_grid: Option<TileGrid>,
    /// Lightweight per-block visual bounding boxes for sub-page dirty-rect tile masking when
    /// a full [`TileGrid`] is not attached.
    #[serde(default)]
    pub block_rects: Vec<BlockVisualRect>,
}

impl PageLayoutSnapshot {
    /// Compute `(cols, rows)` of the 256×256 device-pixel tile grid matching [`TileGrid`].
    pub fn tile_grid_dims(&self) -> (u32, u32) {
        if let Some(ref grid) = self.tile_grid {
            return (grid.cols, grid.rows);
        }
        let scale = sanitize_scale(self.scale);
        let w = sanitize_dim(self.width_px);
        let h = sanitize_dim(self.height_px);
        let cols = ((w * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;
        let rows = ((h * scale) / f64::from(TILE_SIZE_PX)).ceil().max(1.0) as u32;
        (cols, rows)
    }
}

/// Why a page was marked dirty during incremental re-pagination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PageDirtyReason {
    /// Page content or block geometry changed within existing page bounds.
    ContentModified,
    /// Page dimensions, orientation, or render scale changed (full tile invalidation).
    GeometryChanged,
    /// Brand-new page appended/inserted beyond prior page count.
    PageInserted,
    /// Reused page carried a dynamic `TotalPage` field and document page count changed.
    TotalPageFieldUpdated,
}

/// Minimal dirty-tile delta for a single changed page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageTileDiff {
    pub page_index: usize,
    pub mask: TileMask,
    pub tile_indices: Vec<usize>,
    pub tile_coords: Vec<(u32, u32)>,
    pub dirty_rects_device: Vec<RectPx>,
    pub dirty_rects_css: Vec<RectPx>,
    pub full_invalidation: bool,
    pub reason: PageDirtyReason,
}

impl PageTileDiff {
    #[inline]
    pub fn dirty_tile_count(&self) -> usize {
        self.tile_indices.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.mask.is_empty()
    }
}

/// Pre-flight re-pagination plan derived from cached checkpoints and incoming edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncrementalPaginatePlan {
    /// Earliest 0-based page index that must be re-laid-out.
    pub dirty_start_page: usize,
    /// Highest `(section_idx, para_end)` across all edits; early termination cannot trigger
    /// until pagination has progressed past this structural coordinate.
    pub max_edit_cursor: (usize, usize),
    /// `true` when section geometry changed or no prior checkpoints existed.
    pub requires_section_reset: bool,
}

/// Complete output of incremental diff-based re-pagination.
#[derive(Debug, Clone, PartialEq)]
pub struct IncrementalPaginateResult {
    /// Exact minimal contiguous range of pages whose rendered output changed (`None` if unchanged).
    pub changed_page_range: Option<Range<usize>>,
    /// Contiguous range of pages that were actively re-laid-out before early termination.
    pub relaid_out_page_range: Option<Range<usize>>,
    /// Tail page range removed if the document shrank (`None` if page count stayed same or grew).
    pub removed_page_range: Option<Range<usize>>,
    /// Per-page minimal dirty [`TileMask`] + coalesced dirty rectangles for every dirty page
    /// (sorted by ascending `page_index`).
    pub page_tile_diffs: Vec<PageTileDiff>,
    /// Telemetry matching [`IncrementalRelayoutStats`].
    pub stats: IncrementalRelayoutStats,
    /// Updated full page snapshot vector `[reused_prefix, relaid_pages, reused_suffix]`.
    pub new_pages: Vec<PageLayoutSnapshot>,
}

impl IncrementalPaginateResult {
    /// Total count of dirty 256×256 tiles across all changed pages.
    pub fn total_dirty_tiles(&self) -> usize {
        self.page_tile_diffs
            .iter()
            .map(PageTileDiff::dirty_tile_count)
            .sum()
    }
}

#[inline]
fn sanitize_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 1e-3 {
        scale
    } else {
        1.0
    }
}

#[inline]
fn sanitize_dim(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn scale_rect(r: RectPx, scale: f64) -> RectPx {
    RectPx {
        x: r.x * scale,
        y: r.y * scale,
        width: r.width * scale,
        height: r.height * scale,
    }
}

/// Compute the optimal starting page and structural edit watermark from cached page snapshots.
pub fn plan_incremental_repagination(
    old_pages: &[PageLayoutSnapshot],
    edits: &[DocumentEditSpan],
) -> IncrementalPaginatePlan {
    if old_pages.is_empty() || edits.is_empty() {
        let max_c = edits
            .iter()
            .map(|e| (e.section_idx, e.para_end.max(e.para_start)))
            .max()
            .unwrap_or((0, 0));
        return IncrementalPaginatePlan {
            dirty_start_page: 0,
            max_edit_cursor: max_c,
            requires_section_reset: old_pages.is_empty()
                || edits.iter().any(|e| e.affects_section_geometry),
        };
    }

    let entry_cps: Vec<PageCheckpoint> = old_pages
        .iter()
        .map(|p| p.entry_checkpoint.clone())
        .collect();

    let mut dirty_start = old_pages.len().saturating_sub(1);
    let mut max_cursor = (0usize, 0usize);
    let mut requires_section_reset = false;

    for edit in edits {
        let mut p = find_dirty_start_page(
            &entry_cps,
            edit.section_idx,
            edit.para_start,
            edit.affects_keep_chain,
        );
        if edit.affects_section_geometry {
            requires_section_reset = true;
            // Rewind to the earliest page belonging to `edit.section_idx`.
            if let Some(first_sec_page) = old_pages
                .iter()
                .position(|pg| pg.entry_checkpoint.cursor.section_idx == edit.section_idx)
            {
                p = p.min(first_sec_page);
            }
        }
        dirty_start = dirty_start.min(p);
        let hi = (edit.section_idx, edit.para_end.max(edit.para_start));
        if hi > max_cursor {
            max_cursor = hi;
        }
    }

    IncrementalPaginatePlan {
        dirty_start_page: dirty_start,
        max_edit_cursor: max_cursor,
        requires_section_reset,
    }
}

/// Compute the minimal 256×256 [`TileMask`] and coalesced dirty rectangles between an optional
/// previous page snapshot and a newly laid-out page snapshot.
pub fn diff_page_tiles(old: Option<&PageLayoutSnapshot>, new: &PageLayoutSnapshot) -> PageTileDiff {
    let scale = sanitize_scale(new.scale);
    let page_w = sanitize_dim(new.width_px);
    let page_h = sanitize_dim(new.height_px);
    let (cols, rows) = new.tile_grid_dims();

    let Some(old_pg) = old else {
        let mut mask = TileMask::new(cols, rows);
        mask.mark_all();
        return finalize_tile_diff(
            new.page_index,
            mask,
            page_w,
            page_h,
            scale,
            true,
            PageDirtyReason::PageInserted,
        );
    };

    // Fast exact path: both snapshots carry full per-tile content-hashed `TileGrid`s.
    if let (Some(old_grid), Some(new_grid)) = (&old_pg.tile_grid, &new.tile_grid) {
        let dirty = diff_grids(old_grid, new_grid);
        let reason = if dirty.full_invalidation {
            PageDirtyReason::GeometryChanged
        } else {
            PageDirtyReason::ContentModified
        };
        return PageTileDiff {
            page_index: new.page_index,
            mask: dirty.mask,
            tile_indices: dirty.tile_indices,
            tile_coords: dirty.tile_coords,
            dirty_rects_device: dirty.dirty_rects_device,
            dirty_rects_css: dirty.dirty_rects_css,
            full_invalidation: dirty.full_invalidation,
            reason,
        };
    }

    // Geometry or scale mismatch requires full-page tile invalidation.
    let (old_cols, old_rows) = old_pg.tile_grid_dims();
    let geometry_changed = old_cols != cols
        || old_rows != rows
        || (sanitize_scale(old_pg.scale) - scale).abs() > 1e-9
        || (sanitize_dim(old_pg.width_px) - page_w).abs() > 1e-9
        || (sanitize_dim(old_pg.height_px) - page_h).abs() > 1e-9;

    if geometry_changed {
        let mut mask = TileMask::new(cols, rows);
        mask.mark_all();
        return finalize_tile_diff(
            new.page_index,
            mask,
            page_w,
            page_h,
            scale,
            true,
            PageDirtyReason::GeometryChanged,
        );
    }

    // Sub-page block-rect diff: mark ONLY tiles touched by modified, moved, added, or removed blocks.
    let mut mask = TileMask::new(cols, rows);

    if old_pg.block_rects.is_empty() && new.block_rects.is_empty() {
        let cp_changed = old_pg.entry_checkpoint != new.entry_checkpoint
            || old_pg.exit_checkpoint != new.exit_checkpoint;
        if cp_changed {
            mask.mark_all();
        }
        return finalize_tile_diff(
            new.page_index,
            mask,
            page_w,
            page_h,
            scale,
            cp_changed,
            PageDirtyReason::ContentModified,
        );
    }

    let mut old_by_key: BTreeMap<(usize, usize, usize, usize), Vec<BlockVisualRect>> =
        BTreeMap::new();
    for &b in &old_pg.block_rects {
        old_by_key.entry(b.key()).or_default().push(b);
    }

    let mut new_by_key: BTreeMap<(usize, usize, usize, usize), Vec<BlockVisualRect>> =
        BTreeMap::new();
    for &b in &new.block_rects {
        new_by_key.entry(b.key()).or_default().push(b);
    }

    // Check every key in `new_by_key` against `old_by_key`.
    for (key, new_list) in &new_by_key {
        match old_by_key.get(key) {
            None => {
                for b in new_list {
                    mask.mark_rect_device(scale_rect(b.rect_css, scale));
                }
            }
            Some(old_list) => {
                if old_list.len() == new_list.len() {
                    for (ob, nb) in old_list.iter().zip(new_list.iter()) {
                        if ob.quantized_signature() != nb.quantized_signature() {
                            mask.mark_rect_device(scale_rect(ob.rect_css, scale));
                            mask.mark_rect_device(scale_rect(nb.rect_css, scale));
                        }
                    }
                } else {
                    for ob in old_list {
                        mask.mark_rect_device(scale_rect(ob.rect_css, scale));
                    }
                    for nb in new_list {
                        mask.mark_rect_device(scale_rect(nb.rect_css, scale));
                    }
                }
            }
        }
    }

    // Check blocks removed from this page.
    for (key, old_list) in &old_by_key {
        if !new_by_key.contains_key(key) {
            for ob in old_list {
                mask.mark_rect_device(scale_rect(ob.rect_css, scale));
            }
        }
    }

    // Also check if page furniture changed (header/footer/page-num/master-page hashes).
    let furniture_changed = old_pg.entry_checkpoint.furniture != new.entry_checkpoint.furniture;
    if furniture_changed && mask.is_empty() {
        mask.mark_all();
    }

    finalize_tile_diff(
        new.page_index,
        mask,
        page_w,
        page_h,
        scale,
        furniture_changed,
        PageDirtyReason::ContentModified,
    )
}

fn finalize_tile_diff(
    page_index: usize,
    mask: TileMask,
    page_w: f64,
    page_h: f64,
    scale: f64,
    full_invalidation: bool,
    reason: PageDirtyReason,
) -> PageTileDiff {
    let tile_indices: Vec<usize> = mask.iter_dirty_indices().collect();
    let tile_coords: Vec<(u32, u32)> = mask.iter_dirty_coords().collect();
    let max_w_dev = (page_w * scale).ceil();
    let max_h_dev = (page_h * scale).ceil();
    let dirty_rects_device = mask.coalesce_dirty_rects_device(max_w_dev, max_h_dev);
    let inv_scale = 1.0 / scale;
    let dirty_rects_css = dirty_rects_device
        .iter()
        .map(|r| RectPx {
            x: r.x * inv_scale,
            y: r.y * inv_scale,
            width: (r.width * inv_scale).min(page_w),
            height: (r.height * inv_scale).min(page_h),
        })
        .collect();

    PageTileDiff {
        page_index,
        mask,
        tile_indices,
        tile_coords,
        dirty_rects_device,
        dirty_rects_css,
        full_invalidation,
        reason,
    }
}

/// Drive incremental diff-based re-pagination from the earliest dirty [`PageCheckpoint`],
/// terminating early the instant a re-laid-out page's exit checkpoint matches the cached entry
/// checkpoint of the next page (after all edit spans have been passed).
///
/// The `layout_next_page` callback receives `(page_index, &entry_checkpoint)` and returns
/// `Some(PageLayoutSnapshot)` for that page or `None` once the end of the document is reached.
pub fn repaginate_incremental<F>(
    old_pages: &[PageLayoutSnapshot],
    edits: &[DocumentEditSpan],
    mut layout_next_page: F,
) -> IncrementalPaginateResult
where
    F: FnMut(usize, &PageCheckpoint) -> Option<PageLayoutSnapshot>,
{
    if edits.is_empty() {
        let total = old_pages.len();
        return IncrementalPaginateResult {
            changed_page_range: None,
            relaid_out_page_range: None,
            removed_page_range: None,
            page_tile_diffs: Vec::new(),
            stats: IncrementalRelayoutStats {
                total_pages: total,
                pages_reused_prefix: total,
                pages_relayout: 0,
                pages_reused_suffix: 0,
                early_terminated: true,
                start_page_idx: total,
                converged_at_page_idx: None,
            },
            new_pages: old_pages.to_vec(),
        };
    }

    let plan = plan_incremental_repagination(old_pages, edits);
    let start_page = plan.dirty_start_page.min(old_pages.len());

    let mut new_pages: Vec<PageLayoutSnapshot> = Vec::with_capacity(old_pages.len());
    new_pages.extend_from_slice(&old_pages[..start_page]);
    let pages_reused_prefix = start_page;

    let mut cur_entry_cp = old_pages
        .get(start_page)
        .map(|p| p.entry_checkpoint.clone())
        .unwrap_or_default();

    let mut page_tile_diffs: Vec<PageTileDiff> = Vec::new();
    let mut pages_relayout = 0usize;
    let mut pages_reused_suffix = 0usize;
    let mut early_terminated = false;
    let mut converged_at_page_idx: Option<usize> = None;

    let mut page_idx = start_page;
    while let Some(new_page) = layout_next_page(page_idx, &cur_entry_cp) {
        pages_relayout += 1;

        let tile_diff = diff_page_tiles(old_pages.get(page_idx), &new_page);
        if !tile_diff.is_empty() || old_pages.get(page_idx).is_none() {
            page_tile_diffs.push(tile_diff);
        }

        let exit_cp = new_page.exit_checkpoint.clone();
        new_pages.push(new_page);

        // Early-termination check:
        // 1. We have a cached next page at `page_idx + 1`.
        // 2. The next page's entry cursor lies strictly after the highest edited paragraph.
        // 3. The newly produced exit checkpoint matches the cached next entry checkpoint bit-for-bit.
        if let Some(next_cached) = old_pages.get(page_idx + 1) {
            let next_c = (
                next_cached.entry_checkpoint.cursor.section_idx,
                next_cached.entry_checkpoint.cursor.para_idx,
            );
            if next_c > plan.max_edit_cursor
                && exit_cp.matches_for_early_termination(&next_cached.entry_checkpoint)
            {
                let suffix = &old_pages[page_idx + 1..];
                pages_reused_suffix = suffix.len();
                new_pages.extend_from_slice(suffix);
                early_terminated = true;
                converged_at_page_idx = Some(page_idx + 1);
                break;
            }
        }

        cur_entry_cp = exit_cp;
        page_idx += 1;
    }

    // If total page count changed, any reused page displaying a `TotalPage` field must repaint.
    let page_count_changed = new_pages.len() != old_pages.len();
    if page_count_changed {
        let already_dirty: Vec<usize> = page_tile_diffs.iter().map(|d| d.page_index).collect();
        for pg in &new_pages {
            if pg.has_total_page_field && !already_dirty.contains(&pg.page_index) {
                let (cols, rows) = pg.tile_grid_dims();
                let mut mask = TileMask::new(cols, rows);
                mask.mark_all();
                page_tile_diffs.push(finalize_tile_diff(
                    pg.page_index,
                    mask,
                    sanitize_dim(pg.width_px),
                    sanitize_dim(pg.height_px),
                    sanitize_scale(pg.scale),
                    true,
                    PageDirtyReason::TotalPageFieldUpdated,
                ));
            }
        }
        page_tile_diffs.sort_by_key(|d| d.page_index);
    }

    let changed_page_range = if let (Some(first), Some(last)) = (
        page_tile_diffs.first().map(|d| d.page_index),
        page_tile_diffs.last().map(|d| d.page_index),
    ) {
        Some(first..last + 1)
    } else {
        None
    };

    let relaid_out_page_range = if pages_relayout > 0 {
        Some(start_page..start_page + pages_relayout)
    } else {
        None
    };

    let removed_page_range = if new_pages.len() < old_pages.len() {
        Some(new_pages.len()..old_pages.len())
    } else {
        None
    };

    let stats = IncrementalRelayoutStats {
        total_pages: new_pages.len(),
        pages_reused_prefix,
        pages_relayout,
        pages_reused_suffix,
        early_terminated,
        start_page_idx: start_page,
        converged_at_page_idx,
    };

    IncrementalPaginateResult {
        changed_page_range,
        relaid_out_page_range,
        removed_page_range,
        page_tile_diffs,
        stats,
        new_pages,
    }
}

/// Diff two complete page snapshot arrays directly (useful when full or incremental layout has
/// already produced `new_pages`) and return the exact changed page range + minimal dirty tiles.
pub fn diff_page_snapshots(
    old_pages: &[PageLayoutSnapshot],
    new_pages: &[PageLayoutSnapshot],
) -> IncrementalPaginateResult {
    let mut page_tile_diffs = Vec::new();
    let mut prefix_reused = 0usize;
    let mut in_prefix = true;
    let mut suffix_reused = 0usize;

    for (idx, new_pg) in new_pages.iter().enumerate() {
        let old_opt = old_pages.get(idx);
        let diff = diff_page_tiles(old_opt, new_pg);
        let unchanged = old_opt.is_some()
            && diff.is_empty()
            && old_opt.is_some_and(|o| {
                o.entry_checkpoint == new_pg.entry_checkpoint
                    && o.exit_checkpoint == new_pg.exit_checkpoint
            });
        if unchanged {
            if in_prefix {
                prefix_reused += 1;
            } else {
                suffix_reused += 1;
            }
        } else {
            in_prefix = false;
            suffix_reused = 0;
            page_tile_diffs.push(diff);
        }
    }

    let changed_page_range = if let (Some(first), Some(last)) = (
        page_tile_diffs.first().map(|d| d.page_index),
        page_tile_diffs.last().map(|d| d.page_index),
    ) {
        Some(first..last + 1)
    } else {
        None
    };

    let removed_page_range = if new_pages.len() < old_pages.len() {
        Some(new_pages.len()..old_pages.len())
    } else {
        None
    };

    let relayout_count = new_pages
        .len()
        .saturating_sub(prefix_reused)
        .saturating_sub(suffix_reused);
    let converged_at = if suffix_reused > 0 {
        Some(new_pages.len() - suffix_reused)
    } else {
        None
    };

    IncrementalPaginateResult {
        changed_page_range: changed_page_range.clone(),
        relaid_out_page_range: changed_page_range,
        removed_page_range,
        page_tile_diffs,
        stats: IncrementalRelayoutStats {
            total_pages: new_pages.len(),
            pages_reused_prefix: prefix_reused,
            pages_relayout: relayout_count,
            pages_reused_suffix: suffix_reused,
            early_terminated: suffix_reused > 0,
            start_page_idx: prefix_reused,
            converged_at_page_idx: converged_at,
        },
        new_pages: new_pages.to_vec(),
    }
}

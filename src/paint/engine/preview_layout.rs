//! Interactive multi-page print-preview and facing-page viewport geometry engine.
//!
//! Supports `SinglePage`, `ContinuousScroll`, `TwoPageSpread` (with optional solo cover-page
//! offset and RTL binding), and saddle-stitch `BookletPreview`, with `FitWidth`, `FitPage`,
//! `ActualSize`, and `Custom` zoom modes plus `O(log P)` scroll-offset ↔ `(page_idx, page_x, page_y)`
//! coordinate mapping and visible-page culling.

use crate::paint::rect_px;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Minimum allowed preview zoom factor (5%).
pub const MIN_PREVIEW_ZOOM: f64 = 0.05;
/// Maximum allowed preview zoom factor (1600%).
pub const MAX_PREVIEW_ZOOM: f64 = 16.0;

/// Unscaled CSS-pixel dimensions of a single document page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageSize {
    pub width_px: f64,
    pub height_px: f64,
}

impl PageSize {
    pub const A4_PORTRAIT: Self = Self {
        width_px: 793.700_787_4,
        height_px: 1_122.519_685,
    };

    pub const fn new(width_px: f64, height_px: f64) -> Self {
        Self {
            width_px,
            height_px,
        }
    }

    fn sanitized(self) -> Self {
        let w = if self.width_px.is_finite() && self.width_px > 0.0 {
            self.width_px
        } else {
            Self::A4_PORTRAIT.width_px
        };
        let h = if self.height_px.is_finite() && self.height_px > 0.0 {
            self.height_px
        } else {
            Self::A4_PORTRAIT.height_px
        };
        Self {
            width_px: w,
            height_px: h,
        }
    }
}

/// Interactive preview zoom sizing mode.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ZoomMode {
    #[default]
    FitWidth,
    FitPage,
    ActualSize,
    Custom(f64),
}

/// Multi-page print-preview layout mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewMode {
    SinglePage,
    #[default]
    ContinuousScroll,
    TwoPageSpread,
    BookletPreview,
}

/// Slot alignment side within a facing-page spread or booklet sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SpreadSlotSide {
    Single,
    Left,
    Right,
}

/// Physical saddle-stitch sheet metadata for [`PreviewMode::BookletPreview`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletSheetInfo {
    /// Zero-based physical paper sheet index (`0 .. padded_pages / 4`).
    pub sheet_index: usize,
    /// `false` for the front side of the folded sheet, `true` for the back side.
    pub is_back_side: bool,
}

/// Configuration for computing a [`PreviewLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewConfig {
    pub mode: PreviewMode,
    pub zoom_mode: ZoomMode,
    pub viewport_width_px: f64,
    pub viewport_height_px: f64,
    /// Focused page index (used by `SinglePage` mode and as zoom reference).
    pub active_page: usize,
    /// When `true` in `TwoPageSpread`, page 0 sits solo on the right (recto) cover slot,
    /// followed by facing spreads `(1, 2)`, `(3, 4)`, etc.
    pub cover_page_offset: bool,
    /// Horizontal gap between facing pages in `TwoPageSpread` / `BookletPreview` (px).
    pub spread_gutter_px: f64,
    /// Vertical gap between consecutive pages or spreads (px).
    pub page_gap_px: f64,
    /// Outer margin around the document canvas inside the viewport (px).
    pub padding_px: f64,
    /// Right-to-left binding direction (for vertical CJK/booklet reading order).
    pub rtl_binding: bool,
}

impl Default for PreviewConfig {
    fn default() -> Self {
        Self {
            mode: PreviewMode::ContinuousScroll,
            zoom_mode: ZoomMode::FitWidth,
            viewport_width_px: 1280.0,
            viewport_height_px: 800.0,
            active_page: 0,
            cover_page_offset: true,
            spread_gutter_px: 16.0,
            page_gap_px: 24.0,
            padding_px: 24.0,
            rtl_binding: false,
        }
    }
}

/// Screen-canvas geometry for a single placed page inside a [`PreviewRow`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedPage {
    pub page_index: usize,
    pub row_index: usize,
    pub side: SpreadSlotSide,
    /// Page bounding box in zoomed scroll-canvas coordinates (`0..content_width_px`, `0..content_height_px`).
    pub rect: RectPx,
    /// Original unscaled page dimensions in CSS pixels.
    pub unscaled_size: PageSize,
}

/// A single horizontal row (one page or one two-page spread / booklet side) in the preview canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRow {
    pub row_index: usize,
    pub y_px: f64,
    pub height_px: f64,
    /// Pages placed in this row, ordered left-to-right by `rect.x`.
    pub slots: Vec<PlacedPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_info: Option<BookletSheetInfo>,
}

/// Result of hit-testing a canvas or viewport coordinate onto a document page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageHit {
    pub page_index: usize,
    pub page_x: f64,
    pub page_y: f64,
    pub row_index: usize,
    pub side: SpreadSlotSide,
}

/// Result of resolving a vertical scroll offset into document page coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageScrollPosition {
    pub page_index: usize,
    pub page_y: f64,
    pub row_index: usize,
}

/// Viewport-relative visibility slice for a page intersecting the active viewport.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisiblePage {
    pub page_index: usize,
    pub row_index: usize,
    pub side: SpreadSlotSide,
    /// Full page rectangle relative to the viewport top-left (`canvas_rect - scroll`).
    pub viewport_rect: RectPx,
    /// Visible portion of the page in unscaled page-local CSS coordinates.
    pub visible_page_rect: RectPx,
}

/// Computed multi-page print-preview layout with `O(log P)` spatial queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewLayout {
    pub mode: PreviewMode,
    pub zoom: f64,
    pub viewport_width_px: f64,
    pub viewport_height_px: f64,
    pub content_width_px: f64,
    pub content_height_px: f64,
    pub page_count: usize,
    /// Strictly ascending non-overlapping rows sorted by `y_px` for `O(log P)` binary search.
    pub rows: Vec<PreviewRow>,
    /// `O(1)` lookup table mapping `page_index -> Option<(row_index, slot_index)>`.
    page_to_location: Vec<Option<(usize, usize)>>,
}

struct RowSpec {
    left: Option<usize>,
    right: Option<usize>,
    is_spread: bool,
    sheet_info: Option<BookletSheetInfo>,
}

impl PreviewLayout {
    /// Compute the complete preview geometry for `pages` under `config`.
    pub fn compute(pages: &[PageSize], config: &PreviewConfig) -> Self {
        let viewport_w = sanitize_positive(config.viewport_width_px, 1280.0);
        let viewport_h = sanitize_positive(config.viewport_height_px, 800.0);
        let padding = sanitize_non_negative(config.padding_px);
        let page_gap = sanitize_non_negative(config.page_gap_px);
        let gutter = sanitize_non_negative(config.spread_gutter_px);

        if pages.is_empty() {
            return Self {
                mode: config.mode,
                zoom: resolve_fallback_zoom(config.zoom_mode),
                viewport_width_px: viewport_w,
                viewport_height_px: viewport_h,
                content_width_px: viewport_w,
                content_height_px: viewport_h,
                page_count: 0,
                rows: Vec::new(),
                page_to_location: Vec::new(),
            };
        }

        let clean_pages: Vec<PageSize> = pages.iter().copied().map(PageSize::sanitized).collect();
        let row_specs = build_row_specs(&clean_pages, config);

        // Compute unscaled row dimensions so `FitWidth` and `FitPage` account for facing spreads.
        let mut max_unscaled_row_w = 0.0f64;
        let mut max_unscaled_row_h = 0.0f64;
        let mut has_two_col_spread = false;
        for spec in &row_specs {
            let (rw, rh) = unscaled_row_extent(&clean_pages, spec);
            max_unscaled_row_w = max_unscaled_row_w.max(rw);
            max_unscaled_row_h = max_unscaled_row_h.max(rh);
            if spec.is_spread {
                has_two_col_spread = true;
            }
        }

        let ref_page_idx = config.active_page.min(clean_pages.len() - 1);
        let ref_h = match config.mode {
            PreviewMode::SinglePage => clean_pages[ref_page_idx].height_px,
            _ => max_unscaled_row_h.max(1.0),
        };
        let ref_w = max_unscaled_row_w.max(1.0);
        let effective_gutter = if has_two_col_spread { gutter } else { 0.0 };

        let avail_w = (viewport_w - 2.0 * padding).max(1.0);
        let avail_h = (viewport_h - 2.0 * padding).max(1.0);
        let zoom = match config.zoom_mode {
            ZoomMode::ActualSize => 1.0,
            ZoomMode::Custom(z) => {
                if z.is_finite() && z > 0.0 {
                    z.clamp(MIN_PREVIEW_ZOOM, MAX_PREVIEW_ZOOM)
                } else {
                    1.0
                }
            }
            ZoomMode::FitWidth => {
                let w_budget = (avail_w - effective_gutter).max(1.0);
                (w_budget / ref_w).clamp(MIN_PREVIEW_ZOOM, MAX_PREVIEW_ZOOM)
            }
            ZoomMode::FitPage => {
                let w_budget = (avail_w - effective_gutter).max(1.0);
                let zw = w_budget / ref_w;
                let zh = avail_h / ref_h;
                zw.min(zh).clamp(MIN_PREVIEW_ZOOM, MAX_PREVIEW_ZOOM)
            }
        };

        // Determine total canvas width (at least viewport_w so rows center cleanly).
        let max_scaled_row_w = row_specs
            .iter()
            .map(|spec| {
                let (rw, _) = unscaled_row_extent(&clean_pages, spec);
                rw * zoom + if spec.is_spread { gutter } else { 0.0 }
            })
            .fold(0.0f64, f64::max);

        let content_width_px = (max_scaled_row_w + 2.0 * padding).max(viewport_w);

        let mut rows = Vec::with_capacity(row_specs.len());
        let mut page_to_location = vec![None; clean_pages.len()];

        // In SinglePage mode, center vertically when the single page fits inside viewport_h.
        let mut cursor_y = if config.mode == PreviewMode::SinglePage && row_specs.len() == 1 {
            let (_, rh) = unscaled_row_extent(&clean_pages, &row_specs[0]);
            let scaled_h = rh * zoom;
            let centered = (viewport_h - scaled_h) * 0.5;
            centered.max(padding)
        } else {
            padding
        };

        for (row_index, spec) in row_specs.iter().enumerate() {
            let mut slots = Vec::with_capacity(2);
            let row_h: f64;

            if !spec.is_spread {
                let Some(idx) = spec.left else {
                    continue;
                };
                let sz = clean_pages[idx];
                let w = sz.width_px * zoom;
                let h = sz.height_px * zoom;
                let x = ((content_width_px - w) * 0.5).max(padding);
                row_h = h;
                slots.push(PlacedPage {
                    page_index: idx,
                    row_index,
                    side: SpreadSlotSide::Single,
                    rect: rect_px(x, cursor_y, w, h),
                    unscaled_size: sz,
                });
                page_to_location[idx] = Some((row_index, 0));
            } else {
                // Two-column spread: maintain consistent spine alignment even when one slot is empty
                // (e.g., cover page solo on right, or back cover solo on left).
                let left_sz = spec.left.map(|i| clean_pages[i]);
                let right_sz = spec.right.map(|i| clean_pages[i]);
                let fallback_sz = left_sz.or(right_sz).unwrap_or(clean_pages[0]);
                let left_w = left_sz.unwrap_or(fallback_sz).width_px * zoom;
                let right_w = right_sz.unwrap_or(fallback_sz).width_px * zoom;
                let left_h = left_sz.map_or(0.0, |s| s.height_px * zoom);
                let right_h = right_sz.map_or(0.0, |s| s.height_px * zoom);
                row_h = left_h.max(right_h).max(fallback_sz.height_px * zoom);

                let total_w = left_w + gutter + right_w;
                let spread_x = ((content_width_px - total_w) * 0.5).max(padding);

                if let Some(li) = spec.left {
                    let sz = clean_pages[li];
                    let w = sz.width_px * zoom;
                    let h = sz.height_px * zoom;
                    let y = cursor_y + (row_h - h) * 0.5;
                    let slot_idx = slots.len();
                    slots.push(PlacedPage {
                        page_index: li,
                        row_index,
                        side: SpreadSlotSide::Left,
                        rect: rect_px(spread_x, y, w, h),
                        unscaled_size: sz,
                    });
                    page_to_location[li] = Some((row_index, slot_idx));
                }
                if let Some(ri) = spec.right {
                    let sz = clean_pages[ri];
                    let w = sz.width_px * zoom;
                    let h = sz.height_px * zoom;
                    let x = spread_x + left_w + gutter;
                    let y = cursor_y + (row_h - h) * 0.5;
                    let slot_idx = slots.len();
                    slots.push(PlacedPage {
                        page_index: ri,
                        row_index,
                        side: SpreadSlotSide::Right,
                        rect: rect_px(x, y, w, h),
                        unscaled_size: sz,
                    });
                    page_to_location[ri] = Some((row_index, slot_idx));
                }
            }

            rows.push(PreviewRow {
                row_index,
                y_px: cursor_y,
                height_px: row_h,
                slots,
                sheet_info: spec.sheet_info,
            });
            cursor_y += row_h + page_gap;
        }

        let raw_content_h = if rows.is_empty() {
            viewport_h
        } else {
            (cursor_y - page_gap) + padding
        };
        let content_height_px = raw_content_h.max(viewport_h);

        Self {
            mode: config.mode,
            zoom,
            viewport_width_px: viewport_w,
            viewport_height_px: viewport_h,
            content_width_px,
            content_height_px,
            page_count: clean_pages.len(),
            rows,
            page_to_location,
        }
    }

    /// Maximum valid horizontal scroll offset.
    #[inline]
    pub fn max_scroll_x(&self) -> f64 {
        (self.content_width_px - self.viewport_width_px).max(0.0)
    }

    /// Maximum valid vertical scroll offset.
    #[inline]
    pub fn max_scroll_y(&self) -> f64 {
        (self.content_height_px - self.viewport_height_px).max(0.0)
    }

    /// Look up the placed geometry of `page_index` in `O(1)` time.
    #[inline]
    pub fn placed_page(&self, page_index: usize) -> Option<&PlacedPage> {
        let (row_idx, slot_idx) = (*self.page_to_location.get(page_index)?)?;
        self.rows.get(row_idx)?.slots.get(slot_idx)
    }

    /// Map document-local `(page_index, page_x, page_y)` to scroll-canvas coordinates `(canvas_x, canvas_y)` in `O(1)`.
    pub fn page_to_canvas(
        &self,
        page_index: usize,
        page_x: f64,
        page_y: f64,
    ) -> Option<(f64, f64)> {
        let placed = self.placed_page(page_index)?;
        Some((
            placed.rect.x + page_x * self.zoom,
            placed.rect.y + page_y * self.zoom,
        ))
    }

    /// Map document-local `(page_index, page_x, page_y)` to viewport coordinates at `(scroll_x, scroll_y)` in `O(1)`.
    pub fn page_to_viewport(
        &self,
        page_index: usize,
        page_x: f64,
        page_y: f64,
        scroll_x: f64,
        scroll_y: f64,
    ) -> Option<(f64, f64)> {
        let (cx, cy) = self.page_to_canvas(page_index, page_x, page_y)?;
        Some((cx - scroll_x, cy - scroll_y))
    }

    /// Exact unclamped vertical canvas coordinate corresponding to `(page_index, page_y)` in `O(1)`.
    pub fn canvas_y_for_page(&self, page_index: usize, page_y: f64) -> Option<f64> {
        let placed = self.placed_page(page_index)?;
        Some(placed.rect.y + page_y * self.zoom)
    }

    /// Clamped vertical scroll offset positioning `(page_index, page_y)` at the top of the viewport in `O(1)`.
    pub fn scroll_offset_for_page(&self, page_index: usize, page_y: f64) -> Option<f64> {
        let cy = self.canvas_y_for_page(page_index, page_y)?;
        Some(cy.clamp(0.0, self.max_scroll_y()))
    }

    /// Hit-test a scroll-canvas point `(canvas_x, canvas_y)` into `(page_index, page_x, page_y)` in `O(log P)`.
    pub fn canvas_to_page(&self, canvas_x: f64, canvas_y: f64) -> Option<PageHit> {
        if !canvas_x.is_finite() || !canvas_y.is_finite() || self.rows.is_empty() {
            return None;
        }
        // Binary search for the first row whose bottom edge is >= canvas_y.
        let row_idx = self
            .rows
            .partition_point(|r| r.y_px + r.height_px < canvas_y);
        let row = self.rows.get(row_idx)?;
        if canvas_y < row.y_px || canvas_y > row.y_px + row.height_px {
            return None;
        }
        for slot in &row.slots {
            let r = slot.rect;
            if canvas_x >= r.x
                && canvas_x <= r.x + r.width
                && canvas_y >= r.y
                && canvas_y <= r.y + r.height
            {
                let page_x = (canvas_x - r.x) / self.zoom;
                let page_y = (canvas_y - r.y) / self.zoom;
                return Some(PageHit {
                    page_index: slot.page_index,
                    page_x,
                    page_y,
                    row_index: row.row_index,
                    side: slot.side,
                });
            }
        }
        None
    }

    /// Hit-test a viewport point `(view_x, view_y)` given scroll position `(scroll_x, scroll_y)` in `O(log P)`.
    pub fn viewport_to_page(
        &self,
        view_x: f64,
        view_y: f64,
        scroll_x: f64,
        scroll_y: f64,
    ) -> Option<PageHit> {
        self.canvas_to_page(view_x + scroll_x, view_y + scroll_y)
    }

    /// Resolve a vertical scroll offset `scroll_y` to the active page and page-local Y in `O(log P)`.
    ///
    /// If `scroll_y` lands inside a gap between rows, snaps cleanly to the nearest row so
    /// toolbar page indicators remain stable while scrolling.
    pub fn page_at_scroll_offset(&self, scroll_y: f64) -> Option<PageScrollPosition> {
        if !scroll_y.is_finite() || self.rows.is_empty() {
            return None;
        }
        let idx = self
            .rows
            .partition_point(|r| r.y_px + r.height_px < scroll_y);
        let row_idx = if idx >= self.rows.len() {
            self.rows.len() - 1
        } else if idx > 0 && scroll_y < self.rows[idx].y_px {
            let prev = &self.rows[idx - 1];
            let cur = &self.rows[idx];
            let dist_prev = scroll_y - (prev.y_px + prev.height_px);
            let dist_cur = cur.y_px - scroll_y;
            if dist_prev <= dist_cur { idx - 1 } else { idx }
        } else {
            idx
        };
        let row = &self.rows[row_idx];
        let slot = row.slots.first()?;
        let page_y =
            ((scroll_y - slot.rect.y) / self.zoom).clamp(0.0, slot.unscaled_size.height_px);
        Some(PageScrollPosition {
            page_index: slot.page_index,
            page_y,
            row_index: row.row_index,
        })
    }

    /// Return all pages intersecting the viewport `[scroll_x, scroll_y, viewport_w, viewport_h]`
    /// in `O(log P + K)` time (where `K` is the number of visible pages).
    pub fn visible_pages(&self, scroll_x: f64, scroll_y: f64) -> Vec<VisiblePage> {
        if !scroll_x.is_finite() || !scroll_y.is_finite() || self.rows.is_empty() {
            return Vec::new();
        }
        let view_x0 = scroll_x;
        let view_y0 = scroll_y;
        let view_x1 = scroll_x + self.viewport_width_px;
        let view_y1 = scroll_y + self.viewport_height_px;

        let start_row = self
            .rows
            .partition_point(|r| r.y_px + r.height_px <= view_y0);

        let mut out = Vec::new();
        for row in &self.rows[start_row..] {
            if row.y_px >= view_y1 {
                break;
            }
            for slot in &row.slots {
                let r = slot.rect;
                let ix0 = r.x.max(view_x0);
                let iy0 = r.y.max(view_y0);
                let ix1 = (r.x + r.width).min(view_x1);
                let iy1 = (r.y + r.height).min(view_y1);
                if ix1 > ix0 && iy1 > iy0 {
                    let vis_px = (ix0 - r.x) / self.zoom;
                    let vis_py = (iy0 - r.y) / self.zoom;
                    let vis_pw = (ix1 - ix0) / self.zoom;
                    let vis_ph = (iy1 - iy0) / self.zoom;
                    out.push(VisiblePage {
                        page_index: slot.page_index,
                        row_index: slot.row_index,
                        side: slot.side,
                        viewport_rect: rect_px(r.x - scroll_x, r.y - scroll_y, r.width, r.height),
                        visible_page_rect: rect_px(vis_px, vis_py, vis_pw, vis_ph),
                    });
                }
            }
        }
        out
    }

    /// Compute the new `(scroll_x, scroll_y)` for `new_layout` that keeps the exact document
    /// point under cursor `(view_x, view_y)` anchored during interactive zoom transitions.
    pub fn scroll_for_zoom_anchor(
        &self,
        new_layout: &Self,
        old_scroll_x: f64,
        old_scroll_y: f64,
        anchor_view_x: f64,
        anchor_view_y: f64,
    ) -> (f64, f64) {
        if let Some(hit) =
            self.viewport_to_page(anchor_view_x, anchor_view_y, old_scroll_x, old_scroll_y)
            && let Some((new_cx, new_cy)) =
                new_layout.page_to_canvas(hit.page_index, hit.page_x, hit.page_y)
        {
            return (
                (new_cx - anchor_view_x).clamp(0.0, new_layout.max_scroll_x()),
                (new_cy - anchor_view_y).clamp(0.0, new_layout.max_scroll_y()),
            );
        }
        // Fallback: proportional scroll scaling when cursor is over margin/gap.
        let rx = if self.content_width_px > 0.0 {
            (old_scroll_x + anchor_view_x) / self.content_width_px
        } else {
            0.0
        };
        let ry = if self.content_height_px > 0.0 {
            (old_scroll_y + anchor_view_y) / self.content_height_px
        } else {
            0.0
        };
        (
            (rx * new_layout.content_width_px - anchor_view_x)
                .clamp(0.0, new_layout.max_scroll_x()),
            (ry * new_layout.content_height_px - anchor_view_y)
                .clamp(0.0, new_layout.max_scroll_y()),
        )
    }
}

fn build_row_specs(pages: &[PageSize], config: &PreviewConfig) -> Vec<RowSpec> {
    let n = pages.len();
    match config.mode {
        PreviewMode::SinglePage => {
            let active = config.active_page.min(n - 1);
            vec![RowSpec {
                left: Some(active),
                right: None,
                is_spread: false,
                sheet_info: None,
            }]
        }
        PreviewMode::ContinuousScroll => (0..n)
            .map(|i| RowSpec {
                left: Some(i),
                right: None,
                is_spread: false,
                sheet_info: None,
            })
            .collect(),
        PreviewMode::TwoPageSpread => {
            let mut rows = Vec::new();
            let mut cursor = 0usize;
            if config.cover_page_offset {
                // Solo cover page on right (recto) for LTR, or left for RTL binding.
                let (left, right) = if config.rtl_binding {
                    (Some(0), None)
                } else {
                    (None, Some(0))
                };
                rows.push(RowSpec {
                    left,
                    right,
                    is_spread: true,
                    sheet_info: None,
                });
                cursor = 1;
            }
            while cursor < n {
                let first = Some(cursor);
                let second = (cursor + 1 < n).then_some(cursor + 1);
                let (left, right) = if config.rtl_binding {
                    (second, first)
                } else {
                    (first, second)
                };
                rows.push(RowSpec {
                    left,
                    right,
                    is_spread: true,
                    sheet_info: None,
                });
                cursor += 2;
            }
            rows
        }
        PreviewMode::BookletPreview => {
            // Saddle-stitch imposition: pad total pages up to a multiple of 4.
            let padded = n.div_ceil(4) * 4;
            let sheets = padded / 4;
            let opt_page = |idx: usize| (idx < n).then_some(idx);
            let mut rows = Vec::with_capacity(sheets * 2);
            for s in 0..sheets {
                // Front side of sheet `s`: (padded - 1 - 2s, 2s)
                let f_a = opt_page(padded - 1 - 2 * s);
                let f_b = opt_page(2 * s);
                let (f_left, f_right) = if config.rtl_binding {
                    (f_b, f_a)
                } else {
                    (f_a, f_b)
                };
                rows.push(RowSpec {
                    left: f_left,
                    right: f_right,
                    is_spread: true,
                    sheet_info: Some(BookletSheetInfo {
                        sheet_index: s,
                        is_back_side: false,
                    }),
                });
                // Back side of sheet `s`: (2s + 1, padded - 2 - 2s)
                let b_a = opt_page(2 * s + 1);
                let b_b = opt_page(padded - 2 - 2 * s);
                let (b_left, b_right) = if config.rtl_binding {
                    (b_b, b_a)
                } else {
                    (b_a, b_b)
                };
                rows.push(RowSpec {
                    left: b_left,
                    right: b_right,
                    is_spread: true,
                    sheet_info: Some(BookletSheetInfo {
                        sheet_index: s,
                        is_back_side: true,
                    }),
                });
            }
            rows
        }
    }
}

fn unscaled_row_extent(pages: &[PageSize], spec: &RowSpec) -> (f64, f64) {
    if !spec.is_spread {
        let sz = spec.left.map_or(PageSize::A4_PORTRAIT, |i| pages[i]);
        return (sz.width_px, sz.height_px);
    }
    let left_sz = spec.left.map(|i| pages[i]);
    let right_sz = spec.right.map(|i| pages[i]);
    let fallback = left_sz.or(right_sz).unwrap_or(pages[0]);
    let lw = left_sz.unwrap_or(fallback).width_px;
    let rw = right_sz.unwrap_or(fallback).width_px;
    let lh = left_sz.map_or(fallback.height_px, |s| s.height_px);
    let rh = right_sz.map_or(fallback.height_px, |s| s.height_px);
    (lw + rw, lh.max(rh))
}

fn sanitize_positive(v: f64, fallback: f64) -> f64 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
}

fn sanitize_non_negative(v: f64) -> f64 {
    if v.is_finite() && v >= 0.0 { v } else { 0.0 }
}

fn resolve_fallback_zoom(mode: ZoomMode) -> f64 {
    match mode {
        ZoomMode::Custom(z) if z.is_finite() && z > 0.0 => {
            z.clamp(MIN_PREVIEW_ZOOM, MAX_PREVIEW_ZOOM)
        }
        _ => 1.0,
    }
}

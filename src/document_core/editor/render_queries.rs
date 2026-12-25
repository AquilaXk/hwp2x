//! Real-Time Viewport Window Queries, 256×256 `TileMask` Dirty-Tile Tracking,
//! Floating Object Scene Hit-Testing, and 8-Point Resize + Rotation Handle Geometry.
//!
//! Pure deterministic floating-point geometry — 100% WASM-safe.

use crate::document_core::editor::cursor::{EditorPosition, NodePath};
use crate::document_core::editor::selection::EditorSelection;
use crate::paint::tiles::{TILE_SIZE_PX, TileMask};
use crate::paint::{SelectionRect, TextSourceTable};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Default rotation handle stem length in CSS pixels at 1.0x zoom.
pub const DEFAULT_ROTATE_STEM_PX: f64 = 24.0;
/// Default resize/rotate handle hit-test radius in screen pixels.
pub const DEFAULT_HANDLE_HIT_RADIUS_PX: f64 = 6.0;

/// Active editor scroll viewport configuration.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewportState {
    pub scroll_y_px: f64,
    pub viewport_height_px: f64,
    pub zoom_scale: f64,
    pub page_gap_px: f64,
    pub overscan_pages: usize,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self {
            scroll_y_px: 0.0,
            viewport_height_px: 800.0,
            zoom_scale: 1.0,
            page_gap_px: 16.0,
            overscan_pages: 1,
        }
    }
}

/// Computed visible & overscan page window for virtualized multi-page rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisiblePageWindow {
    /// First page intersecting `[scroll_y, scroll_y + viewport_h]`.
    pub first_visible: usize,
    /// Last page (inclusive) intersecting `[scroll_y, scroll_y + viewport_h]`.
    pub last_visible: usize,
    /// Overscan window start (for eager layout/prefetch).
    pub overscan_first: usize,
    /// Overscan window end (inclusive).
    pub overscan_last: usize,
    pub total_pages: usize,
    pub total_scroll_height_px: f64,
    /// Top Y coordinate (in zoomed scroll-space px) of every page.
    pub page_y_offsets_px: Vec<f64>,
}

impl VisiblePageWindow {
    pub fn visible_range(&self) -> std::ops::Range<usize> {
        if self.total_pages == 0 {
            0..0
        } else {
            self.first_visible..(self.last_visible + 1)
        }
    }

    pub fn overscan_range(&self) -> std::ops::Range<usize> {
        if self.total_pages == 0 {
            0..0
        } else {
            self.overscan_first..(self.overscan_last + 1)
        }
    }
}

/// Compute the visible page window for pages with CSS heights `page_heights_px` at `(scroll_y, viewport_h, zoom)`.
pub fn visible_pages(
    page_heights_px: &[f64],
    scroll_y: f64,
    viewport_h: f64,
    zoom: f64,
) -> VisiblePageWindow {
    visible_pages_with_state(
        page_heights_px,
        ViewportState {
            scroll_y_px: scroll_y,
            viewport_height_px: viewport_h,
            zoom_scale: zoom,
            ..ViewportState::default()
        },
    )
}

/// Compute the visible + overscan page window using full [`ViewportState`] options.
pub fn visible_pages_with_state(page_heights_px: &[f64], vp: ViewportState) -> VisiblePageWindow {
    let total_pages = page_heights_px.len();
    if total_pages == 0 {
        return VisiblePageWindow {
            first_visible: 0,
            last_visible: 0,
            overscan_first: 0,
            overscan_last: 0,
            total_pages: 0,
            total_scroll_height_px: 0.0,
            page_y_offsets_px: Vec::new(),
        };
    }

    let zoom = if vp.zoom_scale.is_finite() && vp.zoom_scale > 1e-4 {
        vp.zoom_scale
    } else {
        1.0
    };
    let gap = vp.page_gap_px.max(0.0);
    let view_top = vp.scroll_y_px.max(0.0);
    let view_bottom = view_top + vp.viewport_height_px.max(1.0);

    let mut page_y_offsets_px = Vec::with_capacity(total_pages);
    let mut y_cursor = 0.0f64;
    let mut first_vis: Option<usize> = None;
    let mut last_vis: Option<usize> = None;

    for (idx, &raw_h) in page_heights_px.iter().enumerate() {
        let h = raw_h.max(1.0) * zoom;
        let top = y_cursor;
        let bottom = top + h;
        page_y_offsets_px.push(top);

        if bottom > view_top && top < view_bottom {
            if first_vis.is_none() {
                first_vis = Some(idx);
            }
            last_vis = Some(idx);
        }
        y_cursor = bottom + if idx + 1 < total_pages { gap } else { 0.0 };
    }

    let (first_visible, last_visible) = match (first_vis, last_vis) {
        (Some(f), Some(l)) => (f, l),
        _ => {
            // Clamped beyond end or before start
            if view_top >= y_cursor {
                (total_pages - 1, total_pages - 1)
            } else {
                (0, 0)
            }
        }
    };

    let overscan_first = first_visible.saturating_sub(vp.overscan_pages);
    let overscan_last = (last_visible + vp.overscan_pages).min(total_pages - 1);

    VisiblePageWindow {
        first_visible,
        last_visible,
        overscan_first,
        overscan_last,
        total_pages,
        total_scroll_height_px: y_cursor,
        page_y_offsets_px,
    }
}

// ---------------------------------------------------------------------------
// 256×256 Dirty Tile Bitmask Integration (`crate::paint::tiles::TileMask`)
// ---------------------------------------------------------------------------

/// Per-page 256×256 dirty tile report ready for incremental WASM/Canvas2D repaint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirtyTileMaskReport {
    pub page_idx: usize,
    pub cols: u32,
    pub rows: u32,
    pub tile_mask: TileMask,
    pub dirty_tile_indices: Vec<usize>,
    pub dirty_rects_css: Vec<RectPx>,
    pub full_page_dirty: bool,
}

/// Compute tile grid `(cols, rows)` for a page of CSS dimensions `(page_w_px, page_h_px)` at `scale`.
pub fn page_tile_grid_dims(page_w_px: f64, page_h_px: f64, scale: f64) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 1e-4 {
        scale
    } else {
        1.0
    };
    let cols = ((page_w_px.max(1.0) * s) / f64::from(TILE_SIZE_PX))
        .ceil()
        .max(1.0) as u32;
    let rows = ((page_h_px.max(1.0) * s) / f64::from(TILE_SIZE_PX))
        .ceil()
        .max(1.0) as u32;
    (cols, rows)
}

/// Build a [`DirtyTileMaskReport`] from a set of CSS-pixel dirty rectangles on `page_idx`.
pub fn compute_dirty_tile_mask_for_rects(
    page_idx: usize,
    page_w_px: f64,
    page_h_px: f64,
    scale: f64,
    dirty_rects_css: &[RectPx],
) -> DirtyTileMaskReport {
    let s = if scale.is_finite() && scale > 1e-4 {
        scale
    } else {
        1.0
    };
    let (cols, rows) = page_tile_grid_dims(page_w_px, page_h_px, s);
    let mut mask = TileMask::new(cols, rows);
    for r in dirty_rects_css {
        if r.width > 0.0 && r.height > 0.0 && r.x.is_finite() && r.y.is_finite() {
            mask.mark_rect_device(RectPx {
                x: r.x * s,
                y: r.y * s,
                width: r.width * s,
                height: r.height * s,
            });
        }
    }
    build_dirty_tile_report(page_idx, page_w_px, page_h_px, s, mask)
}

/// Build a [`DirtyTileMaskReport`] covering ONLY the symmetric difference (XOR) of tiles
/// between `old_rects` and `new_rects` (optimal for 60fps selection drag repaint!).
pub fn compute_selection_diff_tile_mask(
    page_idx: usize,
    page_w_px: f64,
    page_h_px: f64,
    scale: f64,
    old_rects: &[SelectionRect],
    new_rects: &[SelectionRect],
) -> DirtyTileMaskReport {
    let s = if scale.is_finite() && scale > 1e-4 {
        scale
    } else {
        1.0
    };
    let (cols, rows) = page_tile_grid_dims(page_w_px, page_h_px, s);
    let mut diff_mask = TileMask::new(cols, rows);

    let mark_if_changed = |a: &[SelectionRect], b: &[SelectionRect], mask: &mut TileMask| {
        for r in a {
            if r.page_idx != page_idx {
                continue;
            }
            let same_in_b = b.iter().any(|o| {
                o.page_idx == r.page_idx
                    && (o.x - r.x).abs() < 0.25
                    && (o.y - r.y).abs() < 0.25
                    && (o.width - r.width).abs() < 0.25
                    && (o.height - r.height).abs() < 0.25
            });
            if !same_in_b {
                mask.mark_rect_device(RectPx {
                    x: r.x * s,
                    y: r.y * s,
                    width: r.width * s,
                    height: r.height * s,
                });
            }
        }
    };

    mark_if_changed(old_rects, new_rects, &mut diff_mask);
    mark_if_changed(new_rects, old_rects, &mut diff_mask);
    build_dirty_tile_report(page_idx, page_w_px, page_h_px, s, diff_mask)
}

pub(crate) fn build_dirty_tile_report(
    page_idx: usize,
    page_w_px: f64,
    page_h_px: f64,
    scale: f64,
    mask: TileMask,
) -> DirtyTileMaskReport {
    let cols = mask.cols();
    let rows = mask.rows();
    let dirty_tile_indices: Vec<usize> = mask.iter_dirty_indices().collect();
    let full_page_dirty =
        !dirty_tile_indices.is_empty() && dirty_tile_indices.len() == mask.tile_count();
    let max_w_dev = (page_w_px * scale).ceil();
    let max_h_dev = (page_h_px * scale).ceil();
    let inv_s = 1.0 / scale.max(1e-4);
    let dirty_rects_css = mask
        .coalesce_dirty_rects_device(max_w_dev, max_h_dev)
        .into_iter()
        .map(|r| RectPx {
            x: r.x * inv_s,
            y: r.y * inv_s,
            width: (r.width * inv_s).min(page_w_px),
            height: (r.height * inv_s).min(page_h_px),
        })
        .collect();

    DirtyTileMaskReport {
        page_idx,
        cols,
        rows,
        tile_mask: mask,
        dirty_tile_indices,
        dirty_rects_css,
        full_page_dirty,
    }
}

// ---------------------------------------------------------------------------
// Floating Object Hit-Testing & 8-Point Resize + Rotation Handle Geometry
// ---------------------------------------------------------------------------

/// Eight canonical bounding-box resize handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResizeHandleKind {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
}

impl ResizeHandleKind {
    pub const ALL: [Self; 8] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
    ];

    /// Canonical unrotated angle (degrees clockwise from North = 0°).
    const fn base_angle_deg(self) -> f64 {
        match self {
            Self::N => 0.0,
            Self::NE => 45.0,
            Self::E => 90.0,
            Self::SE => 135.0,
            Self::S => 180.0,
            Self::SW => 225.0,
            Self::W => 270.0,
            Self::NW => 315.0,
        }
    }

    /// Orientation-adjusted CSS cursor hint taking object rotation into account.
    pub fn cursor_css(self, rotation_deg: f64) -> &'static str {
        let angle = (self.base_angle_deg() + rotation_deg).rem_euclid(180.0);
        if !(22.5..157.5).contains(&angle) {
            "ns-resize"
        } else if angle < 67.5 {
            "nesw-resize"
        } else if angle < 112.5 {
            "ew-resize"
        } else {
            "nwse-resize"
        }
    }

    /// Returns `(has_left, has_right, has_top, has_bottom)` edge flags.
    const fn edge_flags(self) -> (bool, bool, bool, bool) {
        match self {
            Self::NW => (true, false, true, false),
            Self::N => (false, false, true, false),
            Self::NE => (false, true, true, false),
            Self::E => (false, true, false, false),
            Self::SE => (false, true, false, true),
            Self::S => (false, false, false, true),
            Self::SW => (true, false, false, true),
            Self::W => (true, false, false, false),
        }
    }

    pub const fn is_corner(self) -> bool {
        matches!(self, Self::NW | Self::NE | Self::SE | Self::SW)
    }
}

/// Visual paint z-plane of a floating or inline scene object.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum ObjectZPlane {
    BehindText = 0,
    #[default]
    Body = 1,
    InFrontOfText = 2,
}

/// Interactive object classification for scene hit-testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SceneObjectKind {
    Picture,
    Shape,
    TextBox,
    Equation,
    Chart,
    TableFrame,
    Ole,
    GroupShape,
}

/// Page-space bounding box and rotation of a selectable scene object.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectBounds {
    pub object_id: u32,
    pub page_idx: usize,
    pub kind: SceneObjectKind,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub rotation_deg: f64,
    pub z_plane: ObjectZPlane,
}

impl ObjectBounds {
    #[inline]
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    /// Transform a local point `(lx, ly)` relative to top-left `(0, 0)` into page coordinates
    /// by rotating around `(cx, cy)` by `rotation_deg`.
    pub fn local_to_page(&self, lx: f64, ly: f64) -> (f64, f64) {
        let (cx, cy) = self.center();
        let dx = lx - self.width * 0.5;
        let dy = ly - self.height * 0.5;
        let rad = self.rotation_deg.to_radians();
        let (sin_t, cos_t) = rad.sin_cos();
        (cx + dx * cos_t - dy * sin_t, cy + dx * sin_t + dy * cos_t)
    }

    /// Transform a page-space point `(px, py)` into the object's unrotated local frame
    /// where the box spans `[0..width, 0..height]`.
    pub fn page_to_local(&self, px: f64, py: f64) -> (f64, f64) {
        let (cx, cy) = self.center();
        let dx = px - cx;
        let dy = py - cy;
        let rad = (-self.rotation_deg).to_radians();
        let (sin_t, cos_t) = rad.sin_cos();
        let lx = dx * cos_t - dy * sin_t + self.width * 0.5;
        let ly = dx * sin_t + dy * cos_t + self.height * 0.5;
        (lx, ly)
    }

    /// Hit-test whether page-space point `(px, py)` falls inside this (possibly rotated) box
    /// inflated by `tolerance_px`.
    pub fn contains_point(&self, px: f64, py: f64, tolerance_px: f64) -> bool {
        let (lx, ly) = self.page_to_local(px, py);
        lx >= -tolerance_px
            && lx <= self.width + tolerance_px
            && ly >= -tolerance_px
            && ly <= self.height + tolerance_px
    }
}

/// One computed resize handle in page coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandlePoint {
    pub kind: ResizeHandleKind,
    pub x: f64,
    pub y: f64,
    pub hit_radius: f64,
    pub cursor_css: String,
}

/// Computed rotation stem & handle in page coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotateHandlePoint {
    pub x: f64,
    pub y: f64,
    pub stem_origin_x: f64,
    pub stem_origin_y: f64,
    pub hit_radius: f64,
}

/// Complete 8-point resize handle + 1-point rotation handle geometry for a selected object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectHandles {
    pub object_id: u32,
    pub bounds: ObjectBounds,
    pub resize_handles: [HandlePoint; 8],
    pub rotate_handle: RotateHandlePoint,
}

/// Compute all 8 resize handles (`NW, N, NE, E, SE, S, SW, W`) and the top-center rotation handle
/// transformed into page space by `bounds.rotation_deg` at `zoom_scale`.
pub fn compute_object_handles(bounds: ObjectBounds, zoom_scale: f64) -> ObjectHandles {
    let zoom = if zoom_scale.is_finite() && zoom_scale > 1e-4 {
        zoom_scale
    } else {
        1.0
    };
    let hit_radius = DEFAULT_HANDLE_HIT_RADIUS_PX / zoom;
    let stem_len = DEFAULT_ROTATE_STEM_PX / zoom;

    let w = bounds.width;
    let h = bounds.height;
    let local_pts: [(ResizeHandleKind, f64, f64); 8] = [
        (ResizeHandleKind::NW, 0.0, 0.0),
        (ResizeHandleKind::N, w * 0.5, 0.0),
        (ResizeHandleKind::NE, w, 0.0),
        (ResizeHandleKind::E, w, h * 0.5),
        (ResizeHandleKind::SE, w, h),
        (ResizeHandleKind::S, w * 0.5, h),
        (ResizeHandleKind::SW, 0.0, h),
        (ResizeHandleKind::W, 0.0, h * 0.5),
    ];

    let resize_handles = local_pts.map(|(kind, lx, ly)| {
        let (px, py) = bounds.local_to_page(lx, ly);
        HandlePoint {
            kind,
            x: px,
            y: py,
            hit_radius,
            cursor_css: kind.cursor_css(bounds.rotation_deg).to_string(),
        }
    });

    let (stem_origin_x, stem_origin_y) = bounds.local_to_page(w * 0.5, 0.0);
    let (rot_x, rot_y) = bounds.local_to_page(w * 0.5, -stem_len);

    ObjectHandles {
        object_id: bounds.object_id,
        bounds,
        resize_handles,
        rotate_handle: RotateHandlePoint {
            x: rot_x,
            y: rot_y,
            stem_origin_x,
            stem_origin_y,
            hit_radius,
        },
    }
}

/// Interactive drag-resize geometry preview preserving the opposite anchor stationary in page space
/// even when the object is arbitrarily rotated!
pub fn compute_resize_preview(
    bounds: &ObjectBounds,
    handle: ResizeHandleKind,
    delta_x_px: f64,
    delta_y_px: f64,
    lock_aspect_ratio: bool,
    resize_from_center: bool,
    min_size_px: f64,
) -> ObjectBounds {
    let min_dim = min_size_px.max(1.0);
    let rad = (-bounds.rotation_deg).to_radians();
    let (sin_neg, cos_neg) = rad.sin_cos();
    // Project page-space pointer delta into the object's unrotated local frame R(-theta).
    let local_dx = delta_x_px * cos_neg - delta_y_px * sin_neg;
    let local_dy = delta_x_px * sin_neg + delta_y_px * cos_neg;

    let (has_l, has_r, has_t, has_b) = handle.edge_flags();
    let mut new_w = bounds.width;
    let mut new_h = bounds.height;
    let scale_factor = if resize_from_center { 2.0 } else { 1.0 };

    if has_l {
        new_w = (bounds.width - local_dx * scale_factor).max(min_dim);
    } else if has_r {
        new_w = (bounds.width + local_dx * scale_factor).max(min_dim);
    }

    if has_t {
        new_h = (bounds.height - local_dy * scale_factor).max(min_dim);
    } else if has_b {
        new_h = (bounds.height + local_dy * scale_factor).max(min_dim);
    }

    if lock_aspect_ratio && handle.is_corner() && bounds.width > 1e-6 && bounds.height > 1e-6 {
        let aspect = bounds.width / bounds.height;
        if (new_w / bounds.width - 1.0).abs() >= (new_h / bounds.height - 1.0).abs() {
            new_h = (new_w / aspect).max(min_dim);
            new_w = new_h * aspect;
        } else {
            new_w = (new_h * aspect).max(min_dim);
            new_h = new_w / aspect;
        }
    }

    if resize_from_center {
        let (cx, cy) = bounds.center();
        return ObjectBounds {
            x: cx - new_w * 0.5,
            y: cy - new_h * 0.5,
            width: new_w,
            height: new_h,
            ..*bounds
        };
    }

    // Keep the opposite anchor corner/edge stationary in page space!
    let anchor_local_x_old = if has_l {
        bounds.width
    } else if has_r {
        0.0
    } else {
        bounds.width * 0.5
    };
    let anchor_local_y_old = if has_t {
        bounds.height
    } else if has_b {
        0.0
    } else {
        bounds.height * 0.5
    };
    let (anchor_page_x, anchor_page_y) =
        bounds.local_to_page(anchor_local_x_old, anchor_local_y_old);

    let anchor_local_x_new = if has_l {
        new_w
    } else if has_r {
        0.0
    } else {
        new_w * 0.5
    };
    let anchor_local_y_new = if has_t {
        new_h
    } else if has_b {
        0.0
    } else {
        new_h * 0.5
    };

    // Solve for new center (new_cx, new_cy) such that local_to_page(anchor_local_new) == anchor_page!
    let dx_a = anchor_local_x_new - new_w * 0.5;
    let dy_a = anchor_local_y_new - new_h * 0.5;
    let fwd_rad = bounds.rotation_deg.to_radians();
    let (sin_t, cos_t) = fwd_rad.sin_cos();
    let rot_dx = dx_a * cos_t - dy_a * sin_t;
    let rot_dy = dx_a * sin_t + dy_a * cos_t;

    let new_cx = anchor_page_x - rot_dx;
    let new_cy = anchor_page_y - rot_dy;

    ObjectBounds {
        x: new_cx - new_w * 0.5,
        y: new_cy - new_h * 0.5,
        width: new_w,
        height: new_h,
        ..*bounds
    }
}

/// Compute interactive rotation angle (degrees clockwise) from pointer position around object center,
/// optionally snapping to 15° increments (`Shift` drag).
pub fn compute_rotate_preview(
    bounds: &ObjectBounds,
    pointer_x_px: f64,
    pointer_y_px: f64,
    snap_15_deg: bool,
) -> f64 {
    let (cx, cy) = bounds.center();
    let dx = pointer_x_px - cx;
    let dy = pointer_y_px - cy;
    // Handle starts straight up (0, -1), which corresponds to 0° rotation.
    let mut deg = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
    if snap_15_deg {
        deg = (deg / 15.0).round() * 15.0;
        deg = deg.rem_euclid(360.0);
    }
    deg
}

/// Axis of a draggable table grid border line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "axis", rename_all = "camelCase")]
pub enum TableBorderAxis {
    ColEdge { col: usize },
    RowEdge { row: usize },
}

/// Interactive hit-test classification across all visual layers in reverse paint order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SceneHitTest {
    ResizeHandle {
        object_id: u32,
        handle: ResizeHandleKind,
    },
    RotateHandle {
        object_id: u32,
    },
    ObjectBody {
        object_id: u32,
        object_kind: SceneObjectKind,
    },
    TableCellBorder {
        table_id: u32,
        edge: TableBorderAxis,
    },
    TextCaret(EditorPosition),
    Hyperlink {
        pos: EditorPosition,
        url: String,
    },
    FootnoteRef {
        pos: EditorPosition,
        note_id: u16,
    },
    PageMargin,
}

/// Hit-test a page coordinate `(x_px, y_px)` in strict reverse visual paint order:
/// `SelectedHandles` -> `InFrontOfText` -> `Body objects & Text` -> `BehindText` -> `PageMargin`.
#[allow(clippy::too_many_arguments)]
pub fn hit_test_scene(
    page_idx: usize,
    x_px: f64,
    y_px: f64,
    tolerance_px: f64,
    zoom_scale: f64,
    selection: &EditorSelection,
    scene_objects: &[ObjectBounds],
    text_source: Option<&TextSourceTable>,
) -> SceneHitTest {
    // 1. Selected object handles (highest visual priority!)
    if let EditorSelection::ObjectSelection(obj_sel) = selection {
        for obj_id in obj_sel.all_ids() {
            if let Some(bounds) = scene_objects
                .iter()
                .find(|o| o.object_id == obj_id && o.page_idx == page_idx)
            {
                let handles = compute_object_handles(*bounds, zoom_scale);
                let r_rot = handles.rotate_handle.hit_radius + tolerance_px;
                if dist_sq(x_px, y_px, handles.rotate_handle.x, handles.rotate_handle.y)
                    <= r_rot * r_rot
                {
                    return SceneHitTest::RotateHandle { object_id: obj_id };
                }
                for hp in &handles.resize_handles {
                    let r = hp.hit_radius + tolerance_px;
                    if dist_sq(x_px, y_px, hp.x, hp.y) <= r * r {
                        return SceneHitTest::ResizeHandle {
                            object_id: obj_id,
                            handle: hp.kind,
                        };
                    }
                }
            }
        }
    }

    // 2. `InFrontOfText` floating objects (reverse paint order)
    for obj in scene_objects
        .iter()
        .rev()
        .filter(|o| o.page_idx == page_idx && o.z_plane == ObjectZPlane::InFrontOfText)
    {
        if obj.contains_point(x_px, y_px, tolerance_px) {
            return SceneHitTest::ObjectBody {
                object_id: obj.object_id,
                object_kind: obj.kind,
            };
        }
    }

    // 3. `Body` plane inline objects (reverse paint order)
    for obj in scene_objects
        .iter()
        .rev()
        .filter(|o| o.page_idx == page_idx && o.z_plane == ObjectZPlane::Body)
    {
        if obj.contains_point(x_px, y_px, tolerance_px) {
            return SceneHitTest::ObjectBody {
                object_id: obj.object_id,
                object_kind: obj.kind,
            };
        }
    }

    // 4. Body text runs via `TextSourceTable`
    if let Some(ts) = text_source
        && let Some(hit) = ts.hit_test(page_idx, x_px, y_px)
        && (hit.exact_hit || hit.distance_px <= tolerance_px.max(12.0))
    {
        let lp = hit.logical_pos;
        return SceneHitTest::TextCaret(EditorPosition::new(
            NodePath::body(lp.section_idx, lp.para_idx),
            lp.char_offset,
        ));
    }

    // 5. `BehindText` objects (reverse paint order)
    for obj in scene_objects
        .iter()
        .rev()
        .filter(|o| o.page_idx == page_idx && o.z_plane == ObjectZPlane::BehindText)
    {
        if obj.contains_point(x_px, y_px, tolerance_px) {
            return SceneHitTest::ObjectBody {
                object_id: obj.object_id,
                object_kind: obj.kind,
            };
        }
    }

    SceneHitTest::PageMargin
}

#[inline]
fn dist_sq(x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
    let dx = x0 - x1;
    let dy = y0 - y1;
    dx * dx + dy * dy
}

//! Multi-Object Magnetic Snap, Smart Guides, Align/Distribute & 2D Skyline/Shelf Auto-Packing.
//!
//! Provides WYSIWYG interactive positioning and automatic de-overlapping for floating objects:
//! - **Multi-Object Alignment ([`align_items`])**: `Left`, `CenterH`, `Right`, `Top`, `MiddleV`,
//!   `Bottom` relative to selection bounds, a key object, or a page/column container.
//! - **Multi-Object Distribution & Size Matching ([`distribute_items`], [`match_item_sizes`])**:
//!   equal center/edge spacing, equal clear gaps, fixed inter-object gaps, and width/height matching.
//! - **Magnetic Drag & Resize Snapping ([`snap_drag_rect`], [`snap_resize_rect`])**:
//!   R-Tree-accelerated neighborhood snapping against page margins, page centers, column edges &
//!   gutters, baseline grids, horizontal layout grids, neighbor edges/centers, user ruler guides,
//!   and equal-spacing triple brackets, emitting exact deltas and active [`SmartGuideSegment`]s.
//! - **2D Skyline & Shelf Auto-Packer ([`SkylinePacker`], [`ShelfPacker`], [`auto_pack_floats`])**:
//!   packs arbitrary sets of overlapping floats into a container with configurable padding and
//!   guaranteed zero pairwise overlap among non-overflowing items.

use crate::renderer::float_placement::solver_pro::FloatItemId;
use crate::renderer::float_placement::solver_pro::rtree_index::{
    Aabb2D, RTreeConfig, RTreeIndex, SPATIAL_EPS,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Default magnetic snap capture threshold for edges and centers (in px).
pub const DEFAULT_MAGNETIC_THRESHOLD_PX: f64 = 6.0;

/// Default horizontal/baseline grid snap threshold (in px).
pub const DEFAULT_GRID_SNAP_THRESHOLD_PX: f64 = 4.0;

/// 2D translation vector in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Delta2D {
    pub dx: f64,
    pub dy: f64,
}

impl Delta2D {
    pub const ZERO: Self = Self { dx: 0.0, dy: 0.0 };

    #[inline]
    pub const fn new(dx: f64, dy: f64) -> Self {
        Self { dx, dy }
    }
}

/// Alignment axis & anchor edge for [`align_items`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AlignMode {
    Left,
    CenterH,
    Right,
    Top,
    MiddleV,
    Bottom,
}

/// Reference frame used when aligning a selection.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum AlignTarget {
    /// Align against the union bounding box of the selected objects.
    #[default]
    SelectionBounds,
    /// Align against a specific key object (which remains stationary).
    KeyObject(FloatItemId),
    /// Align against an explicit container rectangle (page margins, column, or paper).
    Container(RectPx),
}

/// Distribution spacing rule for [`distribute_items`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DistributeMode {
    HorizontalCenters,
    HorizontalLefts,
    HorizontalRights,
    /// Equal clear horizontal gap between consecutive objects spanning the outermost edges.
    HorizontalGaps,
    /// Place consecutive objects horizontally with an exact fixed clear gap (in px).
    HorizontalFixedGap(f64),
    VerticalCenters,
    VerticalTops,
    VerticalBottoms,
    /// Equal clear vertical gap between consecutive objects spanning the outermost edges.
    VerticalGaps,
    /// Place consecutive objects vertically with an exact fixed clear gap (in px).
    VerticalFixedGap(f64),
}

/// Dimension(s) to harmonize in [`match_item_sizes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SizeMatchMode {
    Width,
    Height,
    Both,
}

/// Strategy for selecting the target dimension in [`match_item_sizes`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SizeMatchTarget {
    Min,
    Max,
    Average,
    KeyObject(FloatItemId),
}

/// Per-item output produced by [`align_items`], [`distribute_items`], and [`match_item_sizes`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AlignedItemResult {
    pub id: FloatItemId,
    pub original: RectPx,
    pub updated: RectPx,
    pub delta: Delta2D,
}

/// Orientation of an active WYSIWYG smart alignment guide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SmartGuideAxis {
    /// Constant X line (`x = position`), drawn vertically from `span_start` to `span_end`.
    Vertical,
    /// Constant Y line (`y = position`), drawn horizontally from `span_start` to `span_end`.
    Horizontal,
}

/// Semantic source of a [`SmartGuideSegment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SmartGuideKind {
    NeighborEdge,
    NeighborCenter,
    PageMargin,
    PageCenter,
    ColumnEdge,
    ColumnGutter,
    BaselineGrid,
    HorzGrid,
    UserGuide,
    EqualSpacing,
}

impl SmartGuideKind {
    /// Lower priority value wins tie-breaks when two snap targets are equally close.
    pub const fn priority(self) -> u8 {
        match self {
            Self::NeighborEdge => 0,
            Self::NeighborCenter => 1,
            Self::UserGuide => 2,
            Self::PageMargin => 3,
            Self::ColumnEdge => 4,
            Self::ColumnGutter => 5,
            Self::PageCenter => 6,
            Self::EqualSpacing => 7,
            Self::BaselineGrid => 8,
            Self::HorzGrid => 9,
        }
    }
}

/// Visual guide line segment emitted when a dragged or resized float snaps magnetically.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmartGuideSegment {
    pub axis: SmartGuideAxis,
    pub position: f64,
    pub span_start: f64,
    pub span_end: f64,
    pub kind: SmartGuideKind,
    pub source_id: Option<FloatItemId>,
}

/// Equal-spacing dimension bracket emitted when a dragged object creates matching clear gaps
/// between two neighbor floats along an axis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqualGapBracket {
    pub axis: SmartGuideAxis,
    pub gap_px: f64,
    pub first_start: f64,
    pub first_end: f64,
    pub second_start: f64,
    pub second_end: f64,
    pub cross_position: f64,
    pub neighbor_ids: (FloatItemId, FloatItemId),
}

/// Configuration controlling magnetic snap thresholds and active guide sources.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MagneticSnapConfig {
    pub edge_threshold_px: f64,
    pub center_threshold_px: f64,
    pub grid_threshold_px: f64,
    pub baseline_threshold_px: f64,
    pub equal_gap_threshold_px: f64,
    pub snap_margins: bool,
    pub snap_page_center: bool,
    pub snap_column_gutters: bool,
    pub snap_baseline_grid: bool,
    pub snap_horz_grid: bool,
    pub snap_neighbor_edges: bool,
    pub snap_neighbor_centers: bool,
    pub snap_equal_spacing: bool,
    pub snap_user_guides: bool,
}

impl Default for MagneticSnapConfig {
    fn default() -> Self {
        Self {
            edge_threshold_px: DEFAULT_MAGNETIC_THRESHOLD_PX,
            center_threshold_px: DEFAULT_MAGNETIC_THRESHOLD_PX,
            grid_threshold_px: DEFAULT_GRID_SNAP_THRESHOLD_PX,
            baseline_threshold_px: DEFAULT_GRID_SNAP_THRESHOLD_PX,
            equal_gap_threshold_px: DEFAULT_MAGNETIC_THRESHOLD_PX,
            snap_margins: true,
            snap_page_center: true,
            snap_column_gutters: true,
            snap_baseline_grid: true,
            snap_horz_grid: true,
            snap_neighbor_edges: true,
            snap_neighbor_centers: true,
            snap_equal_spacing: true,
            snap_user_guides: true,
        }
    }
}

/// Spatial environment of a page for magnetic snapping, indexed by [`RTreeIndex`] for fast
/// neighbor queries on pages with hundreds of floats.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapEnvironment {
    pub paper_rect: RectPx,
    pub page_rect: RectPx,
    /// Active column rectangles (left-to-right); gutters are derived automatically between adjacent columns.
    pub columns: Vec<RectPx>,
    pub baseline_origin_y: f64,
    pub baseline_pitch_px: f64,
    pub grid_origin_x: f64,
    pub grid_pitch_x: f64,
    pub user_vertical_guides: Vec<f64>,
    pub user_horizontal_guides: Vec<f64>,
    neighbors: Vec<(FloatItemId, RectPx)>,
    neighbor_tree: RTreeIndex<usize>,
}

impl SnapEnvironment {
    /// Construct a page snap environment and STR-pack all neighbor floats into an R-Tree.
    pub fn new(
        paper_rect: RectPx,
        page_rect: RectPx,
        columns: Vec<RectPx>,
        neighbors: Vec<(FloatItemId, RectPx)>,
    ) -> Self {
        let items: Vec<(Aabb2D, usize)> = neighbors
            .iter()
            .enumerate()
            .map(|(i, (_, r))| (Aabb2D::from_rect_px(*r), i))
            .collect();
        let neighbor_tree = RTreeIndex::bulk_load_str(items, RTreeConfig::default());
        Self {
            paper_rect,
            page_rect,
            columns,
            baseline_origin_y: page_rect.y,
            baseline_pitch_px: 16.0,
            grid_origin_x: page_rect.x,
            grid_pitch_x: 8.0,
            user_vertical_guides: Vec::new(),
            user_horizontal_guides: Vec::new(),
            neighbors,
            neighbor_tree,
        }
    }

    pub fn with_baseline_grid(mut self, origin_y: f64, pitch_px: f64) -> Self {
        self.baseline_origin_y = origin_y;
        self.baseline_pitch_px = pitch_px.max(0.0);
        self
    }

    pub fn with_horz_grid(mut self, origin_x: f64, pitch_px: f64) -> Self {
        self.grid_origin_x = origin_x;
        self.grid_pitch_x = pitch_px.max(0.0);
        self
    }

    pub fn neighbors(&self) -> &[(FloatItemId, RectPx)] {
        &self.neighbors
    }

    /// Derive column gutter midlines and edge X-positions between consecutive columns.
    pub fn column_gutter_midlines(&self) -> Vec<(f64, f64, f64)> {
        if self.columns.len() < 2 {
            return Vec::new();
        }
        let mut sorted = self.columns.clone();
        sorted.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut gutters = Vec::with_capacity(sorted.len() - 1);
        for pair in sorted.windows(2) {
            let left_end = pair[0].x + pair[0].width;
            let right_start = pair[1].x;
            if right_start >= left_end - SPATIAL_EPS {
                let mid_x = 0.5 * (left_end + right_start);
                let top = pair[0].y.min(pair[1].y);
                let bot = (pair[0].y + pair[0].height).max(pair[1].y + pair[1].height);
                gutters.push((mid_x, top, bot));
            }
        }
        gutters
    }
}

/// Result of magnetic drag or resize snapping.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MagneticSnapOutcome {
    pub proposed: RectPx,
    pub snapped: RectPx,
    pub delta: Delta2D,
    pub snapped_x: bool,
    pub snapped_y: bool,
    pub guides: Vec<SmartGuideSegment>,
    pub gap_brackets: Vec<EqualGapBracket>,
}

/// Interactive resize handle for [`snap_resize_rect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ResizeHandleKind {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// Request parameters for [`snap_resize_rect`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResizeSnapRequest {
    pub id: FloatItemId,
    pub original: RectPx,
    pub proposed: RectPx,
    pub handle: ResizeHandleKind,
    pub lock_aspect_ratio: bool,
    pub min_width: f64,
    pub min_height: f64,
}

/// Align a selection of objects according to `mode` and `target`.
pub fn align_items(
    items: &[(FloatItemId, RectPx)],
    mode: AlignMode,
    target: AlignTarget,
) -> Vec<AlignedItemResult> {
    if items.is_empty() {
        return Vec::new();
    }

    let ref_box = match target {
        AlignTarget::SelectionBounds => union_rect_slice(items),
        AlignTarget::KeyObject(key_id) => items
            .iter()
            .find(|(id, _)| *id == key_id)
            .map(|(_, r)| Aabb2D::from_rect_px(*r))
            .unwrap_or_else(|| union_rect_slice(items)),
        AlignTarget::Container(c) => Aabb2D::from_rect_px(c),
    };

    items
        .iter()
        .map(|&(id, orig)| {
            let mut updated = orig;
            match mode {
                AlignMode::Left => updated.x = ref_box.min_x,
                AlignMode::CenterH => updated.x = ref_box.center_x() - orig.width * 0.5,
                AlignMode::Right => updated.x = ref_box.max_x - orig.width,
                AlignMode::Top => updated.y = ref_box.min_y,
                AlignMode::MiddleV => updated.y = ref_box.center_y() - orig.height * 0.5,
                AlignMode::Bottom => updated.y = ref_box.max_y - orig.height,
            }
            AlignedItemResult {
                id,
                original: orig,
                updated,
                delta: Delta2D::new(updated.x - orig.x, updated.y - orig.y),
            }
        })
        .collect()
}

/// Distribute objects evenly by edges, centers, equal clear gaps, or fixed gaps.
///
/// Output ordering preserves the input `items` order; internal spatial sorting breaks ties
/// deterministically by [`FloatItemId`].
pub fn distribute_items(
    items: &[(FloatItemId, RectPx)],
    mode: DistributeMode,
) -> Vec<AlignedItemResult> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let mut updated_rects: Vec<RectPx> = items.iter().map(|(_, r)| *r).collect();

    let is_fixed = matches!(
        mode,
        DistributeMode::HorizontalFixedGap(_) | DistributeMode::VerticalFixedGap(_)
    );
    if (n < 3 && !is_fixed) || (n < 2 && is_fixed) {
        return items
            .iter()
            .map(|&(id, r)| AlignedItemResult {
                id,
                original: r,
                updated: r,
                delta: Delta2D::ZERO,
            })
            .collect();
    }

    let mut order: Vec<usize> = (0..n).collect();
    match mode {
        DistributeMode::HorizontalCenters => {
            order.sort_by(|&a, &b| {
                let ca = items[a].1.x + items[a].1.width * 0.5;
                let cb = items[b].1.x + items[b].1.width * 0.5;
                ca.total_cmp(&cb).then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_c = items[order[0]].1.x + items[order[0]].1.width * 0.5;
            let last_c = items[order[n - 1]].1.x + items[order[n - 1]].1.width * 0.5;
            let step = (last_c - first_c) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                let target_c = first_c + step * (rank as f64);
                updated_rects[idx].x = target_c - updated_rects[idx].width * 0.5;
            }
        }
        DistributeMode::HorizontalLefts => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .x
                    .total_cmp(&items[b].1.x)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_x = items[order[0]].1.x;
            let last_x = items[order[n - 1]].1.x;
            let step = (last_x - first_x) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                updated_rects[idx].x = first_x + step * (rank as f64);
            }
        }
        DistributeMode::HorizontalRights => {
            order.sort_by(|&a, &b| {
                let ra = items[a].1.x + items[a].1.width;
                let rb = items[b].1.x + items[b].1.width;
                ra.total_cmp(&rb).then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_r = items[order[0]].1.x + items[order[0]].1.width;
            let last_r = items[order[n - 1]].1.x + items[order[n - 1]].1.width;
            let step = (last_r - first_r) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                let target_r = first_r + step * (rank as f64);
                updated_rects[idx].x = target_r - updated_rects[idx].width;
            }
        }
        DistributeMode::HorizontalGaps => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .x
                    .total_cmp(&items[b].1.x)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let min_x = items[order[0]].1.x;
            let max_x = items[order[n - 1]].1.x + items[order[n - 1]].1.width;
            let total_w: f64 = order.iter().map(|&idx| items[idx].1.width).sum();
            let gap = (max_x - min_x - total_w) / ((n - 1) as f64);
            let mut cursor = min_x;
            for &idx in &order {
                updated_rects[idx].x = cursor;
                cursor += updated_rects[idx].width + gap;
            }
        }
        DistributeMode::HorizontalFixedGap(gap) => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .x
                    .total_cmp(&items[b].1.x)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let mut cursor = items[order[0]].1.x;
            for &idx in &order {
                updated_rects[idx].x = cursor;
                cursor += updated_rects[idx].width + gap;
            }
        }
        DistributeMode::VerticalCenters => {
            order.sort_by(|&a, &b| {
                let ca = items[a].1.y + items[a].1.height * 0.5;
                let cb = items[b].1.y + items[b].1.height * 0.5;
                ca.total_cmp(&cb).then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_c = items[order[0]].1.y + items[order[0]].1.height * 0.5;
            let last_c = items[order[n - 1]].1.y + items[order[n - 1]].1.height * 0.5;
            let step = (last_c - first_c) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                let target_c = first_c + step * (rank as f64);
                updated_rects[idx].y = target_c - updated_rects[idx].height * 0.5;
            }
        }
        DistributeMode::VerticalTops => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .y
                    .total_cmp(&items[b].1.y)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_y = items[order[0]].1.y;
            let last_y = items[order[n - 1]].1.y;
            let step = (last_y - first_y) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                updated_rects[idx].y = first_y + step * (rank as f64);
            }
        }
        DistributeMode::VerticalBottoms => {
            order.sort_by(|&a, &b| {
                let ba = items[a].1.y + items[a].1.height;
                let bb = items[b].1.y + items[b].1.height;
                ba.total_cmp(&bb).then_with(|| items[a].0.cmp(&items[b].0))
            });
            let first_b = items[order[0]].1.y + items[order[0]].1.height;
            let last_b = items[order[n - 1]].1.y + items[order[n - 1]].1.height;
            let step = (last_b - first_b) / ((n - 1) as f64);
            for (rank, &idx) in order.iter().enumerate() {
                let target_b = first_b + step * (rank as f64);
                updated_rects[idx].y = target_b - updated_rects[idx].height;
            }
        }
        DistributeMode::VerticalGaps => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .y
                    .total_cmp(&items[b].1.y)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let min_y = items[order[0]].1.y;
            let max_y = items[order[n - 1]].1.y + items[order[n - 1]].1.height;
            let total_h: f64 = order.iter().map(|&idx| items[idx].1.height).sum();
            let gap = (max_y - min_y - total_h) / ((n - 1) as f64);
            let mut cursor = min_y;
            for &idx in &order {
                updated_rects[idx].y = cursor;
                cursor += updated_rects[idx].height + gap;
            }
        }
        DistributeMode::VerticalFixedGap(gap) => {
            order.sort_by(|&a, &b| {
                items[a]
                    .1
                    .y
                    .total_cmp(&items[b].1.y)
                    .then_with(|| items[a].0.cmp(&items[b].0))
            });
            let mut cursor = items[order[0]].1.y;
            for &idx in &order {
                updated_rects[idx].y = cursor;
                cursor += updated_rects[idx].height + gap;
            }
        }
    }

    items
        .iter()
        .zip(updated_rects)
        .map(|(&(id, orig), upd)| AlignedItemResult {
            id,
            original: orig,
            updated: upd,
            delta: Delta2D::new(upd.x - orig.x, upd.y - orig.y),
        })
        .collect()
}

/// Harmonize widths, heights, or both across a selection of objects.
pub fn match_item_sizes(
    items: &[(FloatItemId, RectPx)],
    mode: SizeMatchMode,
    target: SizeMatchTarget,
) -> Vec<AlignedItemResult> {
    if items.is_empty() {
        return Vec::new();
    }
    let target_w = match target {
        SizeMatchTarget::Min => items
            .iter()
            .map(|(_, r)| r.width)
            .fold(f64::INFINITY, f64::min),
        SizeMatchTarget::Max => items.iter().map(|(_, r)| r.width).fold(0.0_f64, f64::max),
        SizeMatchTarget::Average => {
            items.iter().map(|(_, r)| r.width).sum::<f64>() / (items.len() as f64)
        }
        SizeMatchTarget::KeyObject(k) => items
            .iter()
            .find(|(id, _)| *id == k)
            .map_or(items[0].1.width, |(_, r)| r.width),
    };
    let target_h = match target {
        SizeMatchTarget::Min => items
            .iter()
            .map(|(_, r)| r.height)
            .fold(f64::INFINITY, f64::min),
        SizeMatchTarget::Max => items.iter().map(|(_, r)| r.height).fold(0.0_f64, f64::max),
        SizeMatchTarget::Average => {
            items.iter().map(|(_, r)| r.height).sum::<f64>() / (items.len() as f64)
        }
        SizeMatchTarget::KeyObject(k) => items
            .iter()
            .find(|(id, _)| *id == k)
            .map_or(items[0].1.height, |(_, r)| r.height),
    };

    items
        .iter()
        .map(|&(id, orig)| {
            let mut upd = orig;
            match mode {
                SizeMatchMode::Width => upd.width = target_w.max(0.0),
                SizeMatchMode::Height => upd.height = target_h.max(0.0),
                SizeMatchMode::Both => {
                    upd.width = target_w.max(0.0);
                    upd.height = target_h.max(0.0);
                }
            }
            AlignedItemResult {
                id,
                original: orig,
                updated: upd,
                delta: Delta2D::ZERO,
            }
        })
        .collect()
}

/// Candidate snap offset along a single axis.
#[derive(Debug, Clone, Copy)]
struct AxisSnapCandidate {
    delta: f64,
    abs_dist: f64,
    priority: u8,
}

impl AxisSnapCandidate {
    fn is_better_than(&self, other: &Self) -> bool {
        let self_is_grid = self.priority >= SmartGuideKind::BaselineGrid.priority();
        let other_is_grid = other.priority >= SmartGuideKind::BaselineGrid.priority();
        if self_is_grid != other_is_grid {
            return !self_is_grid;
        }
        if (self.abs_dist - other.abs_dist).abs() > 1e-6 {
            self.abs_dist < other.abs_dist
        } else {
            self.priority < other.priority
        }
    }
}

/// Snap a dragged rectangle magnetically against page margins, column gutters, baseline/horizontal
/// grids, user guides, neighbor edges/centers, and equal-spacing gaps.
pub fn snap_drag_rect(
    env: &SnapEnvironment,
    config: MagneticSnapConfig,
    dragged_id: FloatItemId,
    proposed: RectPx,
) -> MagneticSnapOutcome {
    let p_left = proposed.x;
    let p_right = proposed.x + proposed.width;
    let p_cx = proposed.x + proposed.width * 0.5;
    let p_top = proposed.y;
    let p_bottom = proposed.y + proposed.height;
    let p_cy = proposed.y + proposed.height * 0.5;

    let mut best_x: Option<AxisSnapCandidate> = None;
    let mut best_y: Option<AxisSnapCandidate> = None;

    let mut consider_x = |delta: f64, thresh: f64, kind: SmartGuideKind| {
        let abs_dist = delta.abs();
        if abs_dist <= thresh + SPATIAL_EPS {
            let cand = AxisSnapCandidate {
                delta,
                abs_dist,
                priority: kind.priority(),
            };
            if best_x.is_none_or(|b| cand.is_better_than(&b)) {
                best_x = Some(cand);
            }
        }
    };

    let mut consider_y = |delta: f64, thresh: f64, kind: SmartGuideKind| {
        let abs_dist = delta.abs();
        if abs_dist <= thresh + SPATIAL_EPS {
            let cand = AxisSnapCandidate {
                delta,
                abs_dist,
                priority: kind.priority(),
            };
            if best_y.is_none_or(|b| cand.is_better_than(&b)) {
                best_y = Some(cand);
            }
        }
    };

    let page_l = env.page_rect.x;
    let page_r = env.page_rect.x + env.page_rect.width;
    let page_cx = env.page_rect.x + env.page_rect.width * 0.5;
    let page_t = env.page_rect.y;
    let page_b = env.page_rect.y + env.page_rect.height;
    let page_cy = env.page_rect.y + env.page_rect.height * 0.5;

    // 1. Page margins
    if config.snap_margins {
        for &target_x in &[page_l, page_r] {
            consider_x(
                target_x - p_left,
                config.edge_threshold_px,
                SmartGuideKind::PageMargin,
            );
            consider_x(
                target_x - p_right,
                config.edge_threshold_px,
                SmartGuideKind::PageMargin,
            );
        }
        for &target_y in &[page_t, page_b] {
            consider_y(
                target_y - p_top,
                config.edge_threshold_px,
                SmartGuideKind::PageMargin,
            );
            consider_y(
                target_y - p_bottom,
                config.edge_threshold_px,
                SmartGuideKind::PageMargin,
            );
        }
    }

    // 2. Page centers
    if config.snap_page_center {
        consider_x(
            page_cx - p_cx,
            config.center_threshold_px,
            SmartGuideKind::PageCenter,
        );
        consider_y(
            page_cy - p_cy,
            config.center_threshold_px,
            SmartGuideKind::PageCenter,
        );
    }

    // 3. Column edges & column gutters
    if config.snap_column_gutters {
        for col in &env.columns {
            let cl = col.x;
            let cr = col.x + col.width;
            let cc = col.x + col.width * 0.5;
            for &tx in &[cl, cr] {
                consider_x(
                    tx - p_left,
                    config.edge_threshold_px,
                    SmartGuideKind::ColumnEdge,
                );
                consider_x(
                    tx - p_right,
                    config.edge_threshold_px,
                    SmartGuideKind::ColumnEdge,
                );
            }
            consider_x(
                cc - p_cx,
                config.center_threshold_px,
                SmartGuideKind::ColumnEdge,
            );
        }
        for (mid_x, _, _) in env.column_gutter_midlines() {
            consider_x(
                mid_x - p_left,
                config.edge_threshold_px,
                SmartGuideKind::ColumnGutter,
            );
            consider_x(
                mid_x - p_right,
                config.edge_threshold_px,
                SmartGuideKind::ColumnGutter,
            );
            consider_x(
                mid_x - p_cx,
                config.center_threshold_px,
                SmartGuideKind::ColumnGutter,
            );
        }
    }

    // 4. User ruler guides
    if config.snap_user_guides {
        for &gx in &env.user_vertical_guides {
            consider_x(
                gx - p_left,
                config.edge_threshold_px,
                SmartGuideKind::UserGuide,
            );
            consider_x(
                gx - p_right,
                config.edge_threshold_px,
                SmartGuideKind::UserGuide,
            );
            consider_x(
                gx - p_cx,
                config.center_threshold_px,
                SmartGuideKind::UserGuide,
            );
        }
        for &gy in &env.user_horizontal_guides {
            consider_y(
                gy - p_top,
                config.edge_threshold_px,
                SmartGuideKind::UserGuide,
            );
            consider_y(
                gy - p_bottom,
                config.edge_threshold_px,
                SmartGuideKind::UserGuide,
            );
            consider_y(
                gy - p_cy,
                config.center_threshold_px,
                SmartGuideKind::UserGuide,
            );
        }
    }

    // 5. Baseline vertical grid & horizontal layout grid
    if config.snap_baseline_grid && env.baseline_pitch_px > SPATIAL_EPS {
        let p = env.baseline_pitch_px;
        let o = env.baseline_origin_y;
        let snap_top = o + ((p_top - o) / p).round() * p;
        let snap_bot = o + ((p_bottom - o) / p).round() * p;
        consider_y(
            snap_top - p_top,
            config.baseline_threshold_px,
            SmartGuideKind::BaselineGrid,
        );
        consider_y(
            snap_bot - p_bottom,
            config.baseline_threshold_px,
            SmartGuideKind::BaselineGrid,
        );
    }
    if config.snap_horz_grid && env.grid_pitch_x > SPATIAL_EPS {
        let p = env.grid_pitch_x;
        let o = env.grid_origin_x;
        let snap_l = o + ((p_left - o) / p).round() * p;
        let snap_r = o + ((p_right - o) / p).round() * p;
        consider_x(
            snap_l - p_left,
            config.grid_threshold_px,
            SmartGuideKind::HorzGrid,
        );
        consider_x(
            snap_r - p_right,
            config.grid_threshold_px,
            SmartGuideKind::HorzGrid,
        );
    }

    // 6. Neighbor edges & centers (using R-Tree band query for scalability).
    let max_thresh = config
        .edge_threshold_px
        .max(config.center_threshold_px)
        .max(config.equal_gap_threshold_px);
    let band_x = Aabb2D::new(
        p_left - max_thresh,
        env.paper_rect.y - 1e6,
        p_right + max_thresh,
        env.paper_rect.y + env.paper_rect.height + 1e6,
    );
    let band_y = Aabb2D::new(
        env.paper_rect.x - 1e6,
        p_top - max_thresh,
        env.paper_rect.x + env.paper_rect.width + 1e6,
        p_bottom + max_thresh,
    );

    if config.snap_neighbor_edges || config.snap_neighbor_centers {
        for hit in env.neighbor_tree.query_rect(band_x) {
            let (nid, nr) = env.neighbors[hit.value];
            if nid == dragged_id {
                continue;
            }
            let nl = nr.x;
            let nr_r = nr.x + nr.width;
            let ncx = nr.x + nr.width * 0.5;
            if config.snap_neighbor_edges {
                for &tx in &[nl, nr_r] {
                    consider_x(
                        tx - p_left,
                        config.edge_threshold_px,
                        SmartGuideKind::NeighborEdge,
                    );
                    consider_x(
                        tx - p_right,
                        config.edge_threshold_px,
                        SmartGuideKind::NeighborEdge,
                    );
                }
            }
            if config.snap_neighbor_centers {
                consider_x(
                    ncx - p_cx,
                    config.center_threshold_px,
                    SmartGuideKind::NeighborCenter,
                );
            }
        }

        for hit in env.neighbor_tree.query_rect(band_y) {
            let (nid, nr) = env.neighbors[hit.value];
            if nid == dragged_id {
                continue;
            }
            let nt = nr.y;
            let nb = nr.y + nr.height;
            let ncy = nr.y + nr.height * 0.5;
            if config.snap_neighbor_edges {
                for &ty in &[nt, nb] {
                    consider_y(
                        ty - p_top,
                        config.edge_threshold_px,
                        SmartGuideKind::NeighborEdge,
                    );
                    consider_y(
                        ty - p_bottom,
                        config.edge_threshold_px,
                        SmartGuideKind::NeighborEdge,
                    );
                }
            }
            if config.snap_neighbor_centers {
                consider_y(
                    ncy - p_cy,
                    config.center_threshold_px,
                    SmartGuideKind::NeighborCenter,
                );
            }
        }
    }

    // 7. Equal-spacing candidates among vertically overlapping (for X) or horizontally overlapping (for Y) neighbors.
    if config.snap_equal_spacing {
        let same_row: Vec<(FloatItemId, RectPx)> = env
            .neighbors
            .iter()
            .copied()
            .filter(|&(nid, nr)| {
                nid != dragged_id
                    && nr.y < p_bottom - SPATIAL_EPS
                    && nr.y + nr.height > p_top + SPATIAL_EPS
            })
            .collect();
        for cand_dx in
            equal_spacing_candidates_x(&same_row, proposed, config.equal_gap_threshold_px)
        {
            consider_x(
                cand_dx,
                config.equal_gap_threshold_px,
                SmartGuideKind::EqualSpacing,
            );
        }

        let same_col: Vec<(FloatItemId, RectPx)> = env
            .neighbors
            .iter()
            .copied()
            .filter(|&(nid, nr)| {
                nid != dragged_id
                    && nr.x < p_right - SPATIAL_EPS
                    && nr.x + nr.width > p_left + SPATIAL_EPS
            })
            .collect();
        for cand_dy in
            equal_spacing_candidates_y(&same_col, proposed, config.equal_gap_threshold_px)
        {
            consider_y(
                cand_dy,
                config.equal_gap_threshold_px,
                SmartGuideKind::EqualSpacing,
            );
        }
    }

    let dx = best_x.map_or(0.0, |c| c.delta);
    let dy = best_y.map_or(0.0, |c| c.delta);
    let snapped = RectPx {
        x: proposed.x + dx,
        y: proposed.y + dy,
        width: proposed.width,
        height: proposed.height,
    };

    let (guides, gap_brackets) = collect_active_guides(env, config, dragged_id, snapped);

    MagneticSnapOutcome {
        proposed,
        snapped,
        delta: Delta2D::new(dx, dy),
        snapped_x: best_x.is_some(),
        snapped_y: best_y.is_some(),
        guides,
        gap_brackets,
    }
}

/// Snap an interactive 8-handle resize operation, preserving anchor corner, minimum dimensions,
/// and optional aspect-ratio lock.
pub fn snap_resize_rect(
    env: &SnapEnvironment,
    config: MagneticSnapConfig,
    req: ResizeSnapRequest,
) -> MagneticSnapOutcome {
    let min_w = req.min_width.max(1.0);
    let min_h = req.min_height.max(1.0);
    let mut left = req.proposed.x;
    let mut right = req.proposed.x + req.proposed.width;
    let mut top = req.proposed.y;
    let mut bottom = req.proposed.y + req.proposed.height;

    let moves_left = matches!(
        req.handle,
        ResizeHandleKind::West | ResizeHandleKind::NorthWest | ResizeHandleKind::SouthWest
    );
    let moves_right = matches!(
        req.handle,
        ResizeHandleKind::East | ResizeHandleKind::NorthEast | ResizeHandleKind::SouthEast
    );
    let moves_top = matches!(
        req.handle,
        ResizeHandleKind::North | ResizeHandleKind::NorthWest | ResizeHandleKind::NorthEast
    );
    let moves_bottom = matches!(
        req.handle,
        ResizeHandleKind::South | ResizeHandleKind::SouthWest | ResizeHandleKind::SouthEast
    );

    let mut snapped_x = false;
    let mut snapped_y = false;

    if moves_left {
        if let Some(d) = snap_single_edge_x(env, config, req.id, left) {
            left += d;
            snapped_x = true;
        }
        if right - left < min_w {
            left = right - min_w;
        }
    } else if moves_right {
        if let Some(d) = snap_single_edge_x(env, config, req.id, right) {
            right += d;
            snapped_x = true;
        }
        if right - left < min_w {
            right = left + min_w;
        }
    }

    if moves_top {
        if let Some(d) = snap_single_edge_y(env, config, req.id, top) {
            top += d;
            snapped_y = true;
        }
        if bottom - top < min_h {
            top = bottom - min_h;
        }
    } else if moves_bottom {
        if let Some(d) = snap_single_edge_y(env, config, req.id, bottom) {
            bottom += d;
            snapped_y = true;
        }
        if bottom - top < min_h {
            bottom = top + min_h;
        }
    }

    // Apply aspect-ratio lock if requested on a corner handle.
    if req.lock_aspect_ratio
        && req.original.width > SPATIAL_EPS
        && req.original.height > SPATIAL_EPS
    {
        let aspect = req.original.width / req.original.height;
        let w = (right - left).max(min_w);
        let h = (bottom - top).max(min_h);
        if (moves_left || moves_right) && (moves_top || moves_bottom) {
            let target_h = (w / aspect).max(min_h);
            let target_w = (target_h * aspect).max(min_w);
            if moves_left {
                left = right - target_w;
            } else {
                right = left + target_w;
            }
            if moves_top {
                top = bottom - target_h;
            } else {
                bottom = top + target_h;
            }
        } else if moves_left || moves_right {
            let new_h = (w / aspect).max(min_h);
            let cy = 0.5 * (top + bottom);
            top = cy - 0.5 * new_h;
            bottom = cy + 0.5 * new_h;
        } else if moves_top || moves_bottom {
            let new_w = (h * aspect).max(min_w);
            let cx = 0.5 * (left + right);
            left = cx - 0.5 * new_w;
            right = cx + 0.5 * new_w;
        }
    }

    let snapped = RectPx {
        x: left,
        y: top,
        width: (right - left).max(min_w),
        height: (bottom - top).max(min_h),
    };
    let (guides, gap_brackets) = collect_active_guides(env, config, req.id, snapped);

    MagneticSnapOutcome {
        proposed: req.proposed,
        snapped,
        delta: Delta2D::new(snapped.x - req.proposed.x, snapped.y - req.proposed.y),
        snapped_x,
        snapped_y,
        guides,
        gap_brackets,
    }
}

fn snap_single_edge_x(
    env: &SnapEnvironment,
    config: MagneticSnapConfig,
    exclude_id: FloatItemId,
    edge_x: f64,
) -> Option<f64> {
    let mut best: Option<AxisSnapCandidate> = None;
    let mut check = |target: f64, thresh: f64, kind: SmartGuideKind| {
        let delta = target - edge_x;
        let abs_dist = delta.abs();
        if abs_dist <= thresh + SPATIAL_EPS {
            let c = AxisSnapCandidate {
                delta,
                abs_dist,
                priority: kind.priority(),
            };
            if best.is_none_or(|b| c.is_better_than(&b)) {
                best = Some(c);
            }
        }
    };

    if config.snap_margins {
        check(
            env.page_rect.x,
            config.edge_threshold_px,
            SmartGuideKind::PageMargin,
        );
        check(
            env.page_rect.x + env.page_rect.width,
            config.edge_threshold_px,
            SmartGuideKind::PageMargin,
        );
    }
    if config.snap_column_gutters {
        for col in &env.columns {
            check(col.x, config.edge_threshold_px, SmartGuideKind::ColumnEdge);
            check(
                col.x + col.width,
                config.edge_threshold_px,
                SmartGuideKind::ColumnEdge,
            );
        }
        for (mid_x, _, _) in env.column_gutter_midlines() {
            check(
                mid_x,
                config.edge_threshold_px,
                SmartGuideKind::ColumnGutter,
            );
        }
    }
    if config.snap_user_guides {
        for &gx in &env.user_vertical_guides {
            check(gx, config.edge_threshold_px, SmartGuideKind::UserGuide);
        }
    }
    if config.snap_horz_grid && env.grid_pitch_x > SPATIAL_EPS {
        let snap = env.grid_origin_x
            + ((edge_x - env.grid_origin_x) / env.grid_pitch_x).round() * env.grid_pitch_x;
        check(snap, config.grid_threshold_px, SmartGuideKind::HorzGrid);
    }
    if config.snap_neighbor_edges {
        for &(nid, nr) in &env.neighbors {
            if nid == exclude_id {
                continue;
            }
            check(nr.x, config.edge_threshold_px, SmartGuideKind::NeighborEdge);
            check(
                nr.x + nr.width,
                config.edge_threshold_px,
                SmartGuideKind::NeighborEdge,
            );
        }
    }
    best.map(|c| c.delta)
}

fn snap_single_edge_y(
    env: &SnapEnvironment,
    config: MagneticSnapConfig,
    exclude_id: FloatItemId,
    edge_y: f64,
) -> Option<f64> {
    let mut best: Option<AxisSnapCandidate> = None;
    let mut check = |target: f64, thresh: f64, kind: SmartGuideKind| {
        let delta = target - edge_y;
        let abs_dist = delta.abs();
        if abs_dist <= thresh + SPATIAL_EPS {
            let c = AxisSnapCandidate {
                delta,
                abs_dist,
                priority: kind.priority(),
            };
            if best.is_none_or(|b| c.is_better_than(&b)) {
                best = Some(c);
            }
        }
    };

    if config.snap_margins {
        check(
            env.page_rect.y,
            config.edge_threshold_px,
            SmartGuideKind::PageMargin,
        );
        check(
            env.page_rect.y + env.page_rect.height,
            config.edge_threshold_px,
            SmartGuideKind::PageMargin,
        );
    }
    if config.snap_user_guides {
        for &gy in &env.user_horizontal_guides {
            check(gy, config.edge_threshold_px, SmartGuideKind::UserGuide);
        }
    }
    if config.snap_baseline_grid && env.baseline_pitch_px > SPATIAL_EPS {
        let snap = env.baseline_origin_y
            + ((edge_y - env.baseline_origin_y) / env.baseline_pitch_px).round()
                * env.baseline_pitch_px;
        check(
            snap,
            config.baseline_threshold_px,
            SmartGuideKind::BaselineGrid,
        );
    }
    if config.snap_neighbor_edges {
        for &(nid, nr) in &env.neighbors {
            if nid == exclude_id {
                continue;
            }
            check(nr.y, config.edge_threshold_px, SmartGuideKind::NeighborEdge);
            check(
                nr.y + nr.height,
                config.edge_threshold_px,
                SmartGuideKind::NeighborEdge,
            );
        }
    }
    best.map(|c| c.delta)
}

/// Find horizontal delta candidates that make `proposed` equally spaced between or adjacent to
/// a pair of row-aligned neighbors.
fn equal_spacing_candidates_x(
    same_row: &[(FloatItemId, RectPx)],
    proposed: RectPx,
    thresh: f64,
) -> Vec<f64> {
    let mut cands = Vec::new();
    let n = same_row.len();
    if n < 2 {
        return cands;
    }
    let mut sorted = same_row.to_vec();
    sorted.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));

    for i in 0..n {
        for j in (i + 1)..n {
            let a = sorted[i].1;
            let b = sorted[j].1;
            let a_r = a.x + a.width;
            let b_l = b.x;
            let b_r = b.x + b.width;
            if b_l < a_r - SPATIAL_EPS {
                continue;
            }
            // Case 1: proposed sits BETWEEN a and b -> equal gaps: (x - a_r) == (b_l - (x + w))
            let target_mid_x = 0.5 * (a_r + b_l - proposed.width);
            if target_mid_x >= a_r - SPATIAL_EPS
                && target_mid_x + proposed.width <= b_l + SPATIAL_EPS
            {
                let d = target_mid_x - proposed.x;
                if d.abs() <= thresh + SPATIAL_EPS {
                    cands.push(d);
                }
            }
            // Case 2: proposed sits to the RIGHT of b with same gap as between a and b.
            let ab_gap = b_l - a_r;
            if ab_gap > SPATIAL_EPS {
                let target_right_x = b_r + ab_gap;
                let d = target_right_x - proposed.x;
                if d.abs() <= thresh + SPATIAL_EPS {
                    cands.push(d);
                }
                // Case 3: proposed sits to the LEFT of a with same gap.
                let target_left_x = a.x - ab_gap - proposed.width;
                let dl = target_left_x - proposed.x;
                if dl.abs() <= thresh + SPATIAL_EPS {
                    cands.push(dl);
                }
            }
        }
    }
    cands
}

/// Find vertical delta candidates for equal vertical spacing.
fn equal_spacing_candidates_y(
    same_col: &[(FloatItemId, RectPx)],
    proposed: RectPx,
    thresh: f64,
) -> Vec<f64> {
    let mut cands = Vec::new();
    let n = same_col.len();
    if n < 2 {
        return cands;
    }
    let mut sorted = same_col.to_vec();
    sorted.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));

    for i in 0..n {
        for j in (i + 1)..n {
            let a = sorted[i].1;
            let b = sorted[j].1;
            let a_b = a.y + a.height;
            let b_t = b.y;
            let b_b = b.y + b.height;
            if b_t < a_b - SPATIAL_EPS {
                continue;
            }
            let target_mid_y = 0.5 * (a_b + b_t - proposed.height);
            if target_mid_y >= a_b - SPATIAL_EPS
                && target_mid_y + proposed.height <= b_t + SPATIAL_EPS
            {
                let d = target_mid_y - proposed.y;
                if d.abs() <= thresh + SPATIAL_EPS {
                    cands.push(d);
                }
            }
            let ab_gap = b_t - a_b;
            if ab_gap > SPATIAL_EPS {
                let target_below_y = b_b + ab_gap;
                let d = target_below_y - proposed.y;
                if d.abs() <= thresh + SPATIAL_EPS {
                    cands.push(d);
                }
                let target_above_y = a.y - ab_gap - proposed.height;
                let da = target_above_y - proposed.y;
                if da.abs() <= thresh + SPATIAL_EPS {
                    cands.push(da);
                }
            }
        }
    }
    cands
}

/// Collect all visual [`SmartGuideSegment`]s and [`EqualGapBracket`]s coinciding with `snapped`.
fn collect_active_guides(
    env: &SnapEnvironment,
    config: MagneticSnapConfig,
    active_id: FloatItemId,
    snapped: RectPx,
) -> (Vec<SmartGuideSegment>, Vec<EqualGapBracket>) {
    let eps = 1e-4;
    let mut guides = Vec::new();
    let mut brackets = Vec::new();

    let sl = snapped.x;
    let sr = snapped.x + snapped.width;
    let scx = snapped.x + snapped.width * 0.5;
    let st = snapped.y;
    let sb = snapped.y + snapped.height;
    let scy = snapped.y + snapped.height * 0.5;

    let pl = env.page_rect.x;
    let pr = env.page_rect.x + env.page_rect.width;
    let pt = env.page_rect.y;
    let pb = env.page_rect.y + env.page_rect.height;
    let pcx = pl + env.page_rect.width * 0.5;
    let pcy = pt + env.page_rect.height * 0.5;

    if config.snap_margins {
        for &mx in &[pl, pr] {
            if (sl - mx).abs() <= eps || (sr - mx).abs() <= eps {
                guides.push(SmartGuideSegment {
                    axis: SmartGuideAxis::Vertical,
                    position: mx,
                    span_start: pt.min(st),
                    span_end: pb.max(sb),
                    kind: SmartGuideKind::PageMargin,
                    source_id: None,
                });
            }
        }
        for &my in &[pt, pb] {
            if (st - my).abs() <= eps || (sb - my).abs() <= eps {
                guides.push(SmartGuideSegment {
                    axis: SmartGuideAxis::Horizontal,
                    position: my,
                    span_start: pl.min(sl),
                    span_end: pr.max(sr),
                    kind: SmartGuideKind::PageMargin,
                    source_id: None,
                });
            }
        }
    }

    if config.snap_page_center {
        if (scx - pcx).abs() <= eps {
            guides.push(SmartGuideSegment {
                axis: SmartGuideAxis::Vertical,
                position: pcx,
                span_start: pt.min(st),
                span_end: pb.max(sb),
                kind: SmartGuideKind::PageCenter,
                source_id: None,
            });
        }
        if (scy - pcy).abs() <= eps {
            guides.push(SmartGuideSegment {
                axis: SmartGuideAxis::Horizontal,
                position: pcy,
                span_start: pl.min(sl),
                span_end: pr.max(sr),
                kind: SmartGuideKind::PageCenter,
                source_id: None,
            });
        }
    }

    if config.snap_column_gutters {
        for col in &env.columns {
            let cl = col.x;
            let cr = col.x + col.width;
            let ct = col.y;
            let cb = col.y + col.height;
            for &cx_edge in &[cl, cr] {
                if (sl - cx_edge).abs() <= eps || (sr - cx_edge).abs() <= eps {
                    guides.push(SmartGuideSegment {
                        axis: SmartGuideAxis::Vertical,
                        position: cx_edge,
                        span_start: ct.min(st),
                        span_end: cb.max(sb),
                        kind: SmartGuideKind::ColumnEdge,
                        source_id: None,
                    });
                }
            }
        }
        for (mid_x, g_top, g_bot) in env.column_gutter_midlines() {
            if (sl - mid_x).abs() <= eps || (sr - mid_x).abs() <= eps || (scx - mid_x).abs() <= eps
            {
                guides.push(SmartGuideSegment {
                    axis: SmartGuideAxis::Vertical,
                    position: mid_x,
                    span_start: g_top.min(st),
                    span_end: g_bot.max(sb),
                    kind: SmartGuideKind::ColumnGutter,
                    source_id: None,
                });
            }
        }
    }

    if config.snap_baseline_grid && env.baseline_pitch_px > SPATIAL_EPS {
        let p = env.baseline_pitch_px;
        let o = env.baseline_origin_y;
        let nearest_top = o + ((st - o) / p).round() * p;
        if (st - nearest_top).abs() <= eps {
            guides.push(SmartGuideSegment {
                axis: SmartGuideAxis::Horizontal,
                position: nearest_top,
                span_start: pl.min(sl),
                span_end: pr.max(sr),
                kind: SmartGuideKind::BaselineGrid,
                source_id: None,
            });
        }
        let nearest_bot = o + ((sb - o) / p).round() * p;
        if (sb - nearest_bot).abs() <= eps && (nearest_bot - nearest_top).abs() > eps {
            guides.push(SmartGuideSegment {
                axis: SmartGuideAxis::Horizontal,
                position: nearest_bot,
                span_start: pl.min(sl),
                span_end: pr.max(sr),
                kind: SmartGuideKind::BaselineGrid,
                source_id: None,
            });
        }
    }

    if config.snap_neighbor_edges || config.snap_neighbor_centers {
        for &(nid, nr) in &env.neighbors {
            if nid == active_id {
                continue;
            }
            let nl = nr.x;
            let nr_r = nr.x + nr.width;
            let ncx = nr.x + nr.width * 0.5;
            let nt = nr.y;
            let nb = nr.y + nr.height;
            let ncy = nr.y + nr.height * 0.5;

            if config.snap_neighbor_edges {
                for &tx in &[nl, nr_r] {
                    if (sl - tx).abs() <= eps || (sr - tx).abs() <= eps {
                        guides.push(SmartGuideSegment {
                            axis: SmartGuideAxis::Vertical,
                            position: tx,
                            span_start: st.min(nt),
                            span_end: sb.max(nb),
                            kind: SmartGuideKind::NeighborEdge,
                            source_id: Some(nid),
                        });
                    }
                }
                for &ty in &[nt, nb] {
                    if (st - ty).abs() <= eps || (sb - ty).abs() <= eps {
                        guides.push(SmartGuideSegment {
                            axis: SmartGuideAxis::Horizontal,
                            position: ty,
                            span_start: sl.min(nl),
                            span_end: sr.max(nr_r),
                            kind: SmartGuideKind::NeighborEdge,
                            source_id: Some(nid),
                        });
                    }
                }
            }
            if config.snap_neighbor_centers {
                if (scx - ncx).abs() <= eps {
                    guides.push(SmartGuideSegment {
                        axis: SmartGuideAxis::Vertical,
                        position: ncx,
                        span_start: st.min(nt),
                        span_end: sb.max(nb),
                        kind: SmartGuideKind::NeighborCenter,
                        source_id: Some(nid),
                    });
                }
                if (scy - ncy).abs() <= eps {
                    guides.push(SmartGuideSegment {
                        axis: SmartGuideAxis::Horizontal,
                        position: ncy,
                        span_start: sl.min(nl),
                        span_end: sr.max(nr_r),
                        kind: SmartGuideKind::NeighborCenter,
                        source_id: Some(nid),
                    });
                }
            }
        }
    }

    // Emit EqualGapBracket for horizontal and vertical equal-spacing alignments.
    if config.snap_equal_spacing {
        let mut row_items: Vec<(FloatItemId, RectPx)> = env
            .neighbors
            .iter()
            .copied()
            .filter(|&(nid, nr)| {
                nid != active_id && nr.y < sb - SPATIAL_EPS && nr.y + nr.height > st + SPATIAL_EPS
            })
            .collect();
        row_items.push((active_id, snapped));
        row_items.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
        for w in row_items.windows(3) {
            let involves_active = w[0].0 == active_id || w[1].0 == active_id || w[2].0 == active_id;
            if !involves_active {
                continue;
            }
            let g1 = w[1].1.x - (w[0].1.x + w[0].1.width);
            let g2 = w[2].1.x - (w[1].1.x + w[1].1.width);
            if g1 > SPATIAL_EPS && (g1 - g2).abs() <= 1e-3 {
                let others: Vec<FloatItemId> = w
                    .iter()
                    .map(|x| x.0)
                    .filter(|&id| id != active_id)
                    .collect();
                if others.len() == 2 {
                    brackets.push(EqualGapBracket {
                        axis: SmartGuideAxis::Horizontal,
                        gap_px: 0.5 * (g1 + g2),
                        first_start: w[0].1.x + w[0].1.width,
                        first_end: w[1].1.x,
                        second_start: w[1].1.x + w[1].1.width,
                        second_end: w[2].1.x,
                        cross_position: scy,
                        neighbor_ids: (others[0], others[1]),
                    });
                }
            }
        }
    }

    (guides, brackets)
}

fn union_rect_slice(items: &[(FloatItemId, RectPx)]) -> Aabb2D {
    let mut b = Aabb2D::from_rect_px(items[0].1);
    for &(_, r) in items.iter().skip(1) {
        b = b.union(Aabb2D::from_rect_px(r));
    }
    b
}

// ============================================================================
// 2D Skyline & Shelf Auto-Packing Engine for Overlapping Floats
// ============================================================================

/// Bin-packing algorithm used by [`auto_pack_floats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PackAlgorithm {
    /// Skyline Top-Left (minimum Y, tie-broken by minimum X) with skyline segment coalescing.
    #[default]
    SkylineTopLeft,
    /// Shelf Best-Height Fit: reuses the tightest existing shelf before opening a new row.
    ShelfBestHeight,
    /// Shelf Next-Fit: sequential left-to-right row packing preserving visual reading order.
    ShelfNextFit,
}

/// Pre-packing sort heuristic for float items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PackSortHeuristic {
    OriginalOrder,
    #[default]
    HeightDesc,
    AreaDesc,
    WidthDesc,
    PerimeterDesc,
}

/// Configuration for [`auto_pack_floats`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoPackConfig {
    pub algorithm: PackAlgorithm,
    pub sort: PackSortHeuristic,
    /// Minimum horizontal clear gap between packed objects (in px).
    pub gap_x: f64,
    /// Minimum vertical clear gap between packed objects (in px).
    pub gap_y: f64,
}

impl Default for AutoPackConfig {
    fn default() -> Self {
        Self {
            algorithm: PackAlgorithm::SkylineTopLeft,
            sort: PackSortHeuristic::HeightDesc,
            gap_x: 8.0,
            gap_y: 8.0,
        }
    }
}

/// Packed placement record for a single float item.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PackedItemPlacement {
    pub id: FloatItemId,
    pub original: RectPx,
    pub packed: RectPx,
    /// `true` if the packed rectangle extends beyond the container's bottom edge.
    pub overflowed: bool,
}

/// Output of [`auto_pack_floats`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoPackResult {
    pub placements: Vec<PackedItemPlacement>,
    pub used_height: f64,
    pub overflow_count: usize,
    /// Ratio of total item area to `container.width * used_height` in `[0.0, 1.0]`.
    pub packing_efficiency: f64,
}

/// Horizontal segment of the active 2D skyline envelope.
#[derive(Debug, Clone, Copy, PartialEq)]
struct SkylineNode {
    x: f64,
    y: f64,
    width: f64,
}

/// Pure-Rust 2D Skyline Top-Left bin packer with segment merging.
#[derive(Debug, Clone)]
pub struct SkylinePacker {
    container: RectPx,
    gap_x: f64,
    gap_y: f64,
    skyline: Vec<SkylineNode>,
}

impl SkylinePacker {
    pub fn new(container: RectPx, gap_x: f64, gap_y: f64) -> Self {
        let w = container.width.max(0.0);
        Self {
            container,
            gap_x: gap_x.max(0.0),
            gap_y: gap_y.max(0.0),
            skyline: vec![SkylineNode {
                x: container.x,
                y: container.y,
                width: w,
            }],
        }
    }

    /// Place a rectangle of size `(width, height)` at the lowest-Y (tie-break leftmost-X)
    /// non-overlapping skyline slot. Returns `(placed_rect, overflowed_bottom)`.
    pub fn insert(&mut self, width: f64, height: f64) -> (RectPx, bool) {
        let w = width.max(0.0);
        let h = height.max(0.0);
        let container_right = self.container.x + self.container.width;
        let container_bottom = self.container.y + self.container.height;

        let mut best_y = f64::INFINITY;
        let mut best_x = self.container.x;
        let mut best_idx: Option<usize> = None;

        for i in 0..self.skyline.len() {
            let start_x = self.skyline[i].x;
            if start_x + w > container_right + SPATIAL_EPS {
                continue;
            }
            if let Some(y_level) = self.fit_y_at(i, w) {
                let better = y_level < best_y - 1e-6
                    || ((y_level - best_y).abs() <= 1e-6 && start_x < best_x - 1e-6);
                if better {
                    best_y = y_level;
                    best_x = start_x;
                    best_idx = Some(i);
                }
            }
        }

        let (placed_x, placed_y) = if let Some(idx) = best_idx {
            // Add spacing reservation along right and bottom edges.
            let reserve_w = (w + self.gap_x).min(container_right - best_x);
            let reserve_h = h + self.gap_y;
            self.raise_skyline(idx, best_x, reserve_w, best_y + reserve_h);
            (best_x, best_y)
        } else {
            // Item wider than container: place at left edge below max skyline Y.
            let max_y = self
                .skyline
                .iter()
                .map(|n| n.y)
                .fold(self.container.y, f64::max);
            self.skyline.clear();
            self.skyline.push(SkylineNode {
                x: self.container.x,
                y: max_y + h + self.gap_y,
                width: self.container.width.max(0.0),
            });
            (self.container.x, max_y)
        };

        let rect = RectPx {
            x: placed_x,
            y: placed_y,
            width: w,
            height: h,
        };
        let overflowed = placed_y + h > container_bottom + SPATIAL_EPS;
        (rect, overflowed)
    }

    fn fit_y_at(&self, start_idx: usize, width: f64) -> Option<f64> {
        let start_x = self.skyline[start_idx].x;
        let end_x = start_x + width;
        let container_right = self.container.x + self.container.width;
        if end_x > container_right + SPATIAL_EPS {
            return None;
        }
        let mut max_y = self.skyline[start_idx].y;
        let mut covered = self.skyline[start_idx].width;
        let mut idx = start_idx + 1;
        while covered + SPATIAL_EPS < width {
            if idx >= self.skyline.len() {
                return None;
            }
            max_y = max_y.max(self.skyline[idx].y);
            covered += self.skyline[idx].width;
            idx += 1;
        }
        Some(max_y)
    }

    fn raise_skyline(&mut self, start_idx: usize, x: f64, width: f64, new_y: f64) {
        let end_x = x + width;
        let new_node = SkylineNode { x, y: new_y, width };
        self.skyline.insert(start_idx, new_node);

        let i = start_idx + 1;
        while i < self.skyline.len() {
            let node = self.skyline[i];
            if node.x < end_x - SPATIAL_EPS {
                let shrink = end_x - node.x;
                if node.width <= shrink + SPATIAL_EPS {
                    self.skyline.remove(i);
                    continue;
                } else {
                    self.skyline[i].x = end_x;
                    self.skyline[i].width -= shrink;
                    break;
                }
            } else {
                break;
            }
        }

        // Merge consecutive skyline nodes that share the same height.
        let mut m = 0usize;
        while m + 1 < self.skyline.len() {
            if (self.skyline[m].y - self.skyline[m + 1].y).abs() <= 1e-6 {
                self.skyline[m].width += self.skyline[m + 1].width;
                self.skyline.remove(m + 1);
            } else {
                m += 1;
            }
        }
    }

    /// Maximum Y reached across the skyline (excluding trailing gap where possible).
    pub fn max_y(&self) -> f64 {
        self.skyline
            .iter()
            .map(|n| n.y)
            .fold(self.container.y, f64::max)
    }
}

/// Active horizontal shelf row inside [`ShelfPacker`].
#[derive(Debug, Clone, Copy)]
struct ShelfRow {
    y: f64,
    height: f64,
    cursor_x: f64,
}

/// 2D Shelf bin packer (`ShelfNextFit` and `ShelfBestHeight`).
#[derive(Debug, Clone)]
pub struct ShelfPacker {
    container: RectPx,
    gap_x: f64,
    gap_y: f64,
    best_height: bool,
    shelves: Vec<ShelfRow>,
    next_shelf_y: f64,
}

impl ShelfPacker {
    pub fn new(container: RectPx, gap_x: f64, gap_y: f64, best_height: bool) -> Self {
        Self {
            container,
            gap_x: gap_x.max(0.0),
            gap_y: gap_y.max(0.0),
            best_height,
            shelves: Vec::new(),
            next_shelf_y: container.y,
        }
    }

    pub fn insert(&mut self, width: f64, height: f64) -> (RectPx, bool) {
        let w = width.max(0.0);
        let h = height.max(0.0);
        let container_right = self.container.x + self.container.width;
        let container_bottom = self.container.y + self.container.height;

        let chosen_shelf = if self.best_height {
            let mut best: Option<(usize, f64)> = None;
            for (i, shelf) in self.shelves.iter().enumerate() {
                if shelf.cursor_x + w <= container_right + SPATIAL_EPS
                    && h <= shelf.height + SPATIAL_EPS
                {
                    let waste = shelf.height - h;
                    if best.is_none_or(|(_, bw)| waste < bw) {
                        best = Some((i, waste));
                    }
                }
            }
            best.map(|(i, _)| i)
        } else if let Some(last) = self.shelves.last() {
            if last.cursor_x + w <= container_right + SPATIAL_EPS {
                Some(self.shelves.len() - 1)
            } else {
                None
            }
        } else {
            None
        };

        let (px, py) = if let Some(idx) = chosen_shelf {
            let shelf = &mut self.shelves[idx];
            let x = shelf.cursor_x;
            let y = shelf.y;
            shelf.cursor_x += w + self.gap_x;
            if h > shelf.height {
                let extra = h - shelf.height;
                shelf.height = h;
                if idx + 1 == self.shelves.len() {
                    self.next_shelf_y += extra;
                }
            }
            (x, y)
        } else {
            let y = self.next_shelf_y;
            let x = self.container.x;
            self.shelves.push(ShelfRow {
                y,
                height: h,
                cursor_x: x + w + self.gap_x,
            });
            self.next_shelf_y = y + h + self.gap_y;
            (x, y)
        };

        let rect = RectPx {
            x: px,
            y: py,
            width: w,
            height: h,
        };
        let overflowed = py + h > container_bottom + SPATIAL_EPS;
        (rect, overflowed)
    }
}

/// Automatically pack overlapping floats into `container` using Skyline or Shelf packing.
pub fn auto_pack_floats(
    container: RectPx,
    items: &[(FloatItemId, RectPx)],
    config: AutoPackConfig,
) -> AutoPackResult {
    if items.is_empty() {
        return AutoPackResult {
            placements: Vec::new(),
            used_height: 0.0,
            overflow_count: 0,
            packing_efficiency: 1.0,
        };
    }

    let mut order: Vec<usize> = (0..items.len()).collect();
    match config.sort {
        PackSortHeuristic::OriginalOrder => {}
        PackSortHeuristic::HeightDesc => order.sort_by(|&a, &b| {
            items[b]
                .1
                .height
                .total_cmp(&items[a].1.height)
                .then_with(|| items[b].1.width.total_cmp(&items[a].1.width))
                .then_with(|| items[a].0.cmp(&items[b].0))
        }),
        PackSortHeuristic::AreaDesc => order.sort_by(|&a, &b| {
            let aa = items[a].1.width * items[a].1.height;
            let ab = items[b].1.width * items[b].1.height;
            ab.total_cmp(&aa).then_with(|| items[a].0.cmp(&items[b].0))
        }),
        PackSortHeuristic::WidthDesc => order.sort_by(|&a, &b| {
            items[b]
                .1
                .width
                .total_cmp(&items[a].1.width)
                .then_with(|| items[b].1.height.total_cmp(&items[a].1.height))
                .then_with(|| items[a].0.cmp(&items[b].0))
        }),
        PackSortHeuristic::PerimeterDesc => order.sort_by(|&a, &b| {
            let pa = items[a].1.width + items[a].1.height;
            let pb = items[b].1.width + items[b].1.height;
            pb.total_cmp(&pa).then_with(|| items[a].0.cmp(&items[b].0))
        }),
    }

    let mut placed_by_idx: Vec<Option<PackedItemPlacement>> = vec![None; items.len()];
    let mut overflow_count = 0usize;
    let mut max_bottom = container.y;
    let mut total_item_area = 0.0;

    match config.algorithm {
        PackAlgorithm::SkylineTopLeft => {
            let mut packer = SkylinePacker::new(container, config.gap_x, config.gap_y);
            for &idx in &order {
                let (id, orig) = items[idx];
                let (packed, overflowed) = packer.insert(orig.width, orig.height);
                if overflowed {
                    overflow_count += 1;
                }
                max_bottom = max_bottom.max(packed.y + packed.height);
                total_item_area += packed.width * packed.height;
                placed_by_idx[idx] = Some(PackedItemPlacement {
                    id,
                    original: orig,
                    packed,
                    overflowed,
                });
            }
        }
        PackAlgorithm::ShelfBestHeight | PackAlgorithm::ShelfNextFit => {
            let best_h = config.algorithm == PackAlgorithm::ShelfBestHeight;
            let mut packer = ShelfPacker::new(container, config.gap_x, config.gap_y, best_h);
            for &idx in &order {
                let (id, orig) = items[idx];
                let (packed, overflowed) = packer.insert(orig.width, orig.height);
                if overflowed {
                    overflow_count += 1;
                }
                max_bottom = max_bottom.max(packed.y + packed.height);
                total_item_area += packed.width * packed.height;
                placed_by_idx[idx] = Some(PackedItemPlacement {
                    id,
                    original: orig,
                    packed,
                    overflowed,
                });
            }
        }
    }

    let placements: Vec<PackedItemPlacement> = placed_by_idx.into_iter().flatten().collect();
    let used_height = (max_bottom - container.y).max(0.0);
    let container_used_area = container.width.max(0.0) * used_height;
    let packing_efficiency = if container_used_area > SPATIAL_EPS {
        (total_item_area / container_used_area).clamp(0.0, 1.0)
    } else {
        0.0
    };

    AutoPackResult {
        placements,
        used_height,
        overflow_count,
        packing_efficiency,
    }
}

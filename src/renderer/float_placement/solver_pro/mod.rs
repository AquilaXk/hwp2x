//! Wave 19 High-Performance 2D Float Placement Solver Pro (`solver_pro`).
//!
//! Combines four specialized geometric and pagination engines into one unified, 100% safe,
//! `wasm32`-compatible facade ([`FloatSolverPro`]):
//! - [`rtree_index`]: Pure-Rust 2D Spatial R-Tree & STR (Sort-Tile-Recursive) bulk-packed index
//!   with bit-packed 16-bit quantized bounds ([`PackedBounds16`]), quadratic-split dynamic
//!   insert/delete, `O(log N + k)` rectangle queries, best-first `k`-NN, raycasting, and dual-tree
//!   spatial joins.
//! - [`contour_offset`]: Anisotropic Minkowski outward/inward polygon offsetter (`Miter`, `Bevel`,
//!   `Round`), planar-arrangement self-intersection resolver, and exact continuous-band horizontal
//!   text-wrap scanline slicer supporting `BothSides`, `LeftOnly`, `RightOnly`, `LargestOnly`, and
//!   inner-hole `Through` wrapping.
//! - [`magnetic_align`]: Multi-object alignment (`Left`/`CenterH`/`Right`/`Top`/`MiddleV`/`Bottom`),
//!   distribution (edges/centers/equal-gap/fixed-gap), size-matching, R-Tree-accelerated magnetic
//!   drag/resize smart guides (page margins, column gutters, baseline grid, neighbors, equal-spacing
//!   brackets), and 2D Skyline/Shelf auto-packing for overlapping floats.
//! - [`anchor_migration`]: Cross-page float anchor migration, guaranteed-terminating Hancom/Word
//!   `allow_overlap = false` displacement, `layout_in_cell` clipping & scope isolation, `lock_anchor`
//!   retention policies, and multi-column top/bottom/spanning [`FloatQueue`] scheduling.

pub mod anchor_migration;
pub mod contour_offset;
pub mod magnetic_align;
pub mod rtree_index;

#[cfg(test)]
mod tests;

pub use anchor_migration::{
    AnchorMigrationConfig, AnchorMigrationResult, AnchorMigrationSolver, ColumnFloatAllocation,
    ColumnLayoutFrame, ConvergenceReport, DEFAULT_FOOTNOTE_CLEARANCE_PX,
    DEFAULT_MAX_BOTTOM_FLOAT_FRACTION, DEFAULT_MAX_MIGRATION_HOPS, DEFAULT_MAX_OVERLAP_ITERS,
    DEFAULT_MAX_TOP_FLOAT_FRACTION, DEFAULT_MIN_BODY_HEIGHT_PX, DisplacementStrategy, FloatQueue,
    FloatQueueZone, LockAnchorPolicy, MigratedFloatPlacement, MigrationEvent, MigrationReason,
    OverlapResolutionRecord, PageLayoutFrame, PageQueueAllocation, ParagraphAnchorState,
    QueuedFloatEntry, clip_rect_to_cell, resolve_page_overlaps, verify_zero_overlap_postcondition,
};
pub use contour_offset::{
    AnisotropicMetric, ContourOffsetConfig, ContourWrapSlice, DEFAULT_MIN_WRAP_LANE_PX,
    DEFAULT_OFFSET_MITER_LIMIT, DEFAULT_ROUND_ARC_SEGMENTS, IndexedFloatContour,
    OffsetContourResult, OffsetJoinKind, PageContourWrapIndex, WrapBandQuery, WrapInterval,
    WrapLane, band_blocked_intervals, build_raw_offset_ring, clean_ring,
    directional_margin_distance, has_self_intersections, merge_intervals,
    normalize_ring_orientation, offset_contour_polygon, point_in_ring_evenodd,
    point_winding_number, resolve_self_intersections, ring_bounds, ring_signed_area,
    scanline_ring_crossings, scanline_solid_intervals, segment_intersection,
    slice_contour_wrap_lanes, subtract_intervals,
};
pub use magnetic_align::{
    AlignMode, AlignTarget, AlignedItemResult, AutoPackConfig, AutoPackResult,
    DEFAULT_GRID_SNAP_THRESHOLD_PX, DEFAULT_MAGNETIC_THRESHOLD_PX, Delta2D, DistributeMode,
    EqualGapBracket, MagneticSnapConfig, MagneticSnapOutcome, PackAlgorithm, PackSortHeuristic,
    PackedItemPlacement, ResizeHandleKind, ResizeSnapRequest, ShelfPacker, SizeMatchMode,
    SizeMatchTarget, SkylinePacker, SmartGuideAxis, SmartGuideKind, SmartGuideSegment,
    SnapEnvironment, align_items, auto_pack_floats, distribute_items, match_item_sizes,
    snap_drag_rect, snap_resize_rect,
};
pub use rtree_index::{
    Aabb2D, DEFAULT_RTREE_MAX_ENTRIES, DEFAULT_RTREE_MIN_ENTRIES, NearestHit, PACKED_COORD_MAX,
    PackedBounds16, PackedQuantizer, Point2D, RTreeConfig, RTreeEntry, RTreeIndex, RTreeStats,
    Ray2D, RaycastHit, SPATIAL_EPS, Segment2D,
};

use crate::model::shapes::TextFlowSide;
use crate::renderer::float_placement::anchor::{
    AnchorContext, ContourPolygon, FloatBox, FloatMargins, FloatPlacementRequest, FloatWrapMode,
    resolve_float_rect,
};
use crate::renderer::float_placement::exclusion::FloatExclusionField;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// Strongly typed unique identifier for a floating object inside [`FloatSolverPro`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct FloatItemId(pub u32);

impl FloatItemId {
    #[inline]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

impl From<u32> for FloatItemId {
    #[inline]
    fn from(value: u32) -> Self {
        Self(value)
    }
}

impl From<FloatItemId> for u32 {
    #[inline]
    fn from(value: FloatItemId) -> Self {
        value.0
    }
}

impl fmt::Display for FloatItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "float#{}", self.0)
    }
}

/// Unified configuration for [`FloatSolverPro`] combining spatial index, contour offsetting,
/// magnetic guide snapping, auto-packing, and cross-page anchor migration parameters.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FloatSolverProConfig {
    pub rtree: RTreeConfig,
    pub contour_offset: ContourOffsetConfig,
    pub magnetic_snap: MagneticSnapConfig,
    pub auto_pack: AutoPackConfig,
    pub anchor_migration: AnchorMigrationConfig,
}

/// Complete input specification for a floating object managed by [`FloatSolverPro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FloatItemSpec {
    pub id: FloatItemId,
    /// Target page index where the float initially originates.
    pub page_index: usize,
    /// Target column index within `page_index`.
    pub column_index: usize,
    /// Initial painted bounding box of the floating object (in page coordinates).
    pub rect: RectPx,
    /// Text wrapping mode (`Square`, `Tight`, `Through`, `TopAndBottom`, `BehindText`, `InFrontOfText`).
    pub wrap_mode: FloatWrapMode,
    /// Side-filtering rule for text flow (`BothSides`, `LeftOnly`, `RightOnly`, `LargestOnly`).
    pub text_flow: TextFlowSide,
    /// Anisotropic wrap margins (`left`, `right`, `top`, `bottom`) expanded around the contour/rect.
    pub wrap_margins: FloatMargins,
    /// Optional polygonal wrap contour (in page coordinates matching `rect`) for `Tight`/`Through`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contour: Option<ContourPolygon>,
    /// Stacking order (higher values paint on top).
    pub z_order: i32,
    /// Queue scheduling priority (higher values scheduled first inside [`FloatQueue`]).
    pub priority: i32,
    /// Hancom/Word `allow_overlap` flag (`false` triggers deterministic non-overlapping displacement).
    pub allow_overlap: bool,
    /// Hancom/Word `lock_anchor` flag (binds float strictly to its anchor paragraph's page).
    pub lock_anchor: bool,
    /// Whether this float is permitted to migrate to subsequent pages on overflow or anchor reflow.
    pub can_migrate_page: bool,
    /// Table-cell float flag (`true` clips strictly inside `cell_bounds` and isolates collisions).
    pub layout_in_cell: bool,
    /// Bounding rectangle of the host table cell when `layout_in_cell` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_bounds: Option<RectPx>,
    /// Identifier of the host table cell when `layout_in_cell` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_id: Option<u32>,
    /// Identifier of the host anchor paragraph for cross-page anchor tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_para_id: Option<u32>,
    /// Original Y coordinate of the anchor paragraph when `rect` was initially computed.
    pub anchor_y: f64,
    /// Queue zone (`InlineAnchor`, `Top`, `Bottom`, `SpanningTop`, `SpanningBottom`).
    pub queue_zone: FloatQueueZone,
}

impl FloatItemSpec {
    /// Create a minimal inline-anchored `Square` float specification on page 0, column 0.
    pub fn new(id: FloatItemId, rect: RectPx) -> Self {
        Self {
            id,
            page_index: 0,
            column_index: 0,
            rect,
            wrap_mode: FloatWrapMode::Square,
            text_flow: TextFlowSide::BothSides,
            wrap_margins: FloatMargins::ZERO,
            contour: None,
            z_order: 0,
            priority: 0,
            allow_overlap: false,
            lock_anchor: false,
            can_migrate_page: true,
            layout_in_cell: false,
            cell_bounds: None,
            cell_id: None,
            anchor_para_id: None,
            anchor_y: rect.y,
            queue_zone: FloatQueueZone::InlineAnchor,
        }
    }

    /// Construct a [`FloatItemSpec`] directly from an existing crate [`FloatBox`].
    pub fn from_float_box(page_index: usize, column_index: usize, fb: &FloatBox) -> Self {
        let rect = fb.composite_rect();
        Self {
            id: FloatItemId(fb.id),
            page_index,
            column_index,
            rect,
            wrap_mode: fb.wrap_mode,
            text_flow: fb.text_flow,
            wrap_margins: fb.outer_margin,
            contour: fb.contour.clone(),
            z_order: fb.z_order,
            priority: 0,
            allow_overlap: fb.allow_overlap,
            lock_anchor: false,
            can_migrate_page: fb.flow_with_text,
            layout_in_cell: false,
            cell_bounds: None,
            cell_id: None,
            anchor_para_id: None,
            anchor_y: rect.y,
            queue_zone: FloatQueueZone::InlineAnchor,
        }
    }

    /// Resolve a crate [`FloatPlacementRequest`] against `ctx` and wrap it as a [`FloatItemSpec`].
    pub fn from_placement_request(
        page_index: usize,
        column_index: usize,
        req: &FloatPlacementRequest,
        ctx: &AnchorContext,
    ) -> Self {
        let resolved = resolve_float_rect(req, ctx, &[]);
        Self::from_float_box(page_index, column_index, &resolved.float_box)
    }

    pub fn with_page(mut self, page_index: usize, column_index: usize) -> Self {
        self.page_index = page_index;
        self.column_index = column_index;
        self
    }

    pub fn with_wrap(
        mut self,
        wrap_mode: FloatWrapMode,
        text_flow: TextFlowSide,
        margins: FloatMargins,
    ) -> Self {
        self.wrap_mode = wrap_mode;
        self.text_flow = text_flow;
        self.wrap_margins = margins;
        self
    }

    pub fn with_contour(mut self, contour: ContourPolygon) -> Self {
        self.contour = Some(contour);
        self
    }

    pub fn with_anchor(mut self, para_id: u32, anchor_y: f64, lock_anchor: bool) -> Self {
        self.anchor_para_id = Some(para_id);
        self.anchor_y = anchor_y;
        self.lock_anchor = lock_anchor;
        self
    }

    pub fn with_cell(mut self, cell_id: u32, cell_bounds: RectPx) -> Self {
        self.layout_in_cell = true;
        self.cell_id = Some(cell_id);
        self.cell_bounds = Some(cell_bounds);
        self.can_migrate_page = false;
        self
    }

    pub fn with_queue_zone(mut self, zone: FloatQueueZone, priority: i32) -> Self {
        self.queue_zone = zone;
        self.priority = priority;
        self
    }
}

/// Final solved placement for a single float, including its offset wrap contour and provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedFloatPlacement {
    pub id: FloatItemId,
    pub page_index: usize,
    pub column_index: usize,
    pub rect: RectPx,
    pub exclusion_rect: RectPx,
    pub wrap_mode: FloatWrapMode,
    pub text_flow: TextFlowSide,
    pub wrap_margins: FloatMargins,
    pub queue_zone: FloatQueueZone,
    pub z_order: i32,
    pub allow_overlap: bool,
    pub lock_anchor: bool,
    pub layout_in_cell: bool,
    pub cell_id: Option<u32>,
    pub clipped_to_cell: bool,
    pub migrated_from_page: Option<usize>,
    pub displaced_by: Vec<FloatItemId>,
    pub force_placed: bool,
    pub keep_anchor_together: bool,
    /// Offset polygon contour translated to match final solved `rect`.
    pub offset_contour: OffsetContourResult,
}

impl SolvedFloatPlacement {
    /// Convert back to the crate's canonical [`FloatBox`] representation.
    pub fn to_float_box(&self) -> FloatBox {
        let contour = if matches!(
            self.wrap_mode,
            FloatWrapMode::Tight | FloatWrapMode::Through
        ) {
            self.offset_contour.to_primary_contour_polygon()
        } else {
            None
        };
        FloatBox {
            id: self.id.raw(),
            rect: self.rect,
            outer_margin: self.wrap_margins,
            wrap_mode: self.wrap_mode,
            text_flow: self.text_flow,
            z_order: self.z_order,
            allow_overlap: self.allow_overlap,
            flow_with_text: !self.lock_anchor && !self.layout_in_cell,
            contour,
            caption: None,
        }
    }
}

/// High-level diagnostics summarizing a [`SolvedFloatLayout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolverDiagnostics {
    pub convergence: ConvergenceReport,
    pub total_pages: usize,
    pub total_intersections_resolved: usize,
    pub total_holes_collapsed: usize,
    pub rtree_stats_by_page: BTreeMap<usize, RTreeStats>,
}

/// Solved multi-page float layout with per-page STR R-Trees and exact contour wrap-lane indices.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolvedFloatLayout {
    pub placements: Vec<SolvedFloatPlacement>,
    pub migrations: Vec<MigrationEvent>,
    pub overlap_records: Vec<OverlapResolutionRecord>,
    pub page_allocations: Vec<PageQueueAllocation>,
    pub diagnostics: SolverDiagnostics,
    index_by_id: HashMap<FloatItemId, usize>,
    page_rtrees: BTreeMap<usize, RTreeIndex<FloatItemId>>,
    page_wrap_indices: BTreeMap<usize, PageContourWrapIndex>,
}

impl SolvedFloatLayout {
    /// Look up a solved float placement by its [`FloatItemId`].
    pub fn get(&self, id: FloatItemId) -> Option<&SolvedFloatPlacement> {
        let &idx = self.index_by_id.get(&id)?;
        self.placements.get(idx)
    }

    /// Return all solved float placements located on `page_index`.
    pub fn placements_on_page(&self, page_index: usize) -> Vec<&SolvedFloatPlacement> {
        self.placements
            .iter()
            .filter(|p| p.page_index == page_index)
            .collect()
    }

    /// Access the STR-packed 2D [`RTreeIndex`] for `page_index`.
    pub fn page_rtree(&self, page_index: usize) -> Option<&RTreeIndex<FloatItemId>> {
        self.page_rtrees.get(&page_index)
    }

    /// Query all floats on `page_index` intersecting `query_rect` in `O(log N + k)` time.
    pub fn query_rect(&self, page_index: usize, query_rect: RectPx) -> Vec<&SolvedFloatPlacement> {
        let Some(tree) = self.page_rtrees.get(&page_index) else {
            return Vec::new();
        };
        tree.query_rect(Aabb2D::from_rect_px(query_rect))
            .into_iter()
            .filter_map(|e| self.get(e.value))
            .collect()
    }

    /// Topmost hit-test at point `(x, y)` on `page_index`, breaking ties by highest `z_order`.
    pub fn hit_test_topmost(
        &self,
        page_index: usize,
        x: f64,
        y: f64,
    ) -> Option<&SolvedFloatPlacement> {
        let tree = self.page_rtrees.get(&page_index)?;
        let mut best: Option<&SolvedFloatPlacement> = None;
        for entry in tree.query_point(x, y) {
            if let Some(pl) = self.get(entry.value) {
                let contains =
                    if matches!(pl.wrap_mode, FloatWrapMode::Tight | FloatWrapMode::Through) {
                        pl.offset_contour.contains_point(Point2D::new(x, y))
                    } else {
                        Aabb2D::from_rect_px(pl.rect).contains_point(x, y)
                    };
                if contains && best.is_none_or(|b| pl.z_order >= b.z_order) {
                    best = Some(pl);
                }
            }
        }
        best
    }

    /// Find the `k` nearest floats to `(x, y)` on `page_index`.
    pub fn nearest_k(
        &self,
        page_index: usize,
        x: f64,
        y: f64,
        k: usize,
    ) -> Vec<NearestHit<&SolvedFloatPlacement>> {
        let Some(tree) = self.page_rtrees.get(&page_index) else {
            return Vec::new();
        };
        tree.nearest_k(x, y, k)
            .into_iter()
            .filter_map(|hit| {
                self.get(hit.item.value).map(|pl| NearestHit {
                    item: pl,
                    distance_sq: hit.distance_sq,
                    distance: hit.distance,
                })
            })
            .collect()
    }

    /// Raycast across floats on `page_index`, returning hits sorted by ascending entry parameter `t`.
    pub fn raycast(
        &self,
        page_index: usize,
        ray: Ray2D,
        max_t: f64,
    ) -> Vec<RaycastHit<&SolvedFloatPlacement>> {
        let Some(tree) = self.page_rtrees.get(&page_index) else {
            return Vec::new();
        };
        tree.raycast(ray, max_t)
            .into_iter()
            .filter_map(|hit| {
                self.get(hit.item.value).map(|pl| RaycastHit {
                    item: pl,
                    t_enter: hit.t_enter,
                    t_exit: hit.t_exit,
                    hit_point: hit.hit_point,
                })
            })
            .collect()
    }

    /// Query exact horizontal text-wrap lanes across line band `[y0, y1]` inside `[lane_min_x, lane_max_x]`
    /// on `page_index`.
    pub fn query_wrap_lanes(
        &self,
        page_index: usize,
        y0: f64,
        y1: f64,
        lane_min_x: f64,
        lane_max_x: f64,
    ) -> ContourWrapSlice {
        if let Some(index) = self.page_wrap_indices.get(&page_index) {
            index.query_lanes(y0, y1, lane_min_x, lane_max_x)
        } else {
            let base_min = lane_min_x.min(lane_max_x);
            let base_max = lane_min_x.max(lane_max_x);
            ContourWrapSlice {
                y0,
                y1,
                blocked_spans: Vec::new(),
                lanes: if base_max > base_min + SPATIAL_EPS {
                    vec![WrapLane {
                        min_x: base_min,
                        max_x: base_max,
                        inside_hole: false,
                    }]
                } else {
                    Vec::new()
                },
            }
        }
    }

    /// Export all floats on `page_index` into the crate's [`FloatExclusionField`] for direct
    /// interoperability with the core text line-breaker.
    pub fn to_exclusion_field(&self, page_index: usize) -> FloatExclusionField {
        let boxes: Vec<FloatBox> = self
            .placements_on_page(page_index)
            .into_iter()
            .map(SolvedFloatPlacement::to_float_box)
            .collect();
        FloatExclusionField::from_floats(boxes)
    }

    /// Build a [`SnapEnvironment`] for interactive WYSIWYG dragging/resizing on `page_index`.
    pub fn build_snap_environment(&self, frame: &PageLayoutFrame) -> SnapEnvironment {
        let cols: Vec<RectPx> = frame.columns.iter().map(|c| c.rect).collect();
        let neighbors: Vec<(FloatItemId, RectPx)> = self
            .placements_on_page(frame.page_index)
            .into_iter()
            .map(|p| (p.id, p.rect))
            .collect();
        SnapEnvironment::new(frame.paper_rect, frame.page_rect, cols, neighbors)
            .with_baseline_grid(frame.page_rect.y, frame.baseline_pitch_px)
    }
}

/// Top-level unified facade orchestrating R-Tree indexing, Minkowski contour offsetting,
/// magnetic alignment/snapping, skyline auto-packing, and cross-page float anchor migration.
#[derive(Debug, Clone, Default)]
pub struct FloatSolverPro {
    config: FloatSolverProConfig,
}

impl FloatSolverPro {
    pub const fn new(config: FloatSolverProConfig) -> Self {
        Self { config }
    }

    pub const fn config(&self) -> FloatSolverProConfig {
        self.config
    }

    /// Solve a full multi-page document float layout, returning STR-packed R-Trees and exact
    /// offset contour wrap-lane indices for every page.
    pub fn solve_document(
        &self,
        pages: &[PageLayoutFrame],
        items: &[FloatItemSpec],
        paragraph_anchors: &[ParagraphAnchorState],
    ) -> SolvedFloatLayout {
        let migration_solver = AnchorMigrationSolver::new(self.config.anchor_migration);
        let mig_res = migration_solver.solve(pages, items, paragraph_anchors);

        let spec_by_id: HashMap<FloatItemId, &FloatItemSpec> =
            items.iter().map(|s| (s.id, s)).collect();

        let mut placements: Vec<SolvedFloatPlacement> =
            Vec::with_capacity(mig_res.placements.len());
        let mut index_by_id: HashMap<FloatItemId, usize> =
            HashMap::with_capacity(mig_res.placements.len());
        let mut total_intersections_resolved = 0usize;
        let mut total_holes_collapsed = 0usize;

        let mut rtree_items_by_page: BTreeMap<usize, Vec<(Aabb2D, FloatItemId)>> = BTreeMap::new();
        let mut wrap_entries_by_page: BTreeMap<usize, Vec<IndexedFloatContour>> = BTreeMap::new();

        for mp in mig_res.placements {
            let orig_spec = spec_by_id.get(&mp.id).copied();
            let text_flow = orig_spec.map_or(TextFlowSide::BothSides, |s| s.text_flow);
            let wrap_margins = orig_spec.map_or(FloatMargins::ZERO, |s| s.wrap_margins);

            let offset_contour = if let Some(spec) = orig_spec
                && let Some(raw_contour) = &spec.contour
                && raw_contour.is_valid()
                && matches!(mp.wrap_mode, FloatWrapMode::Tight | FloatWrapMode::Through)
            {
                let dx = mp.rect.x - spec.rect.x;
                let dy = mp.rect.y - spec.rect.y;
                let moved = raw_contour.translated(dx, dy);
                let res = offset_contour_polygon(&moved, wrap_margins, self.config.contour_offset);
                total_intersections_resolved += res.resolved_intersections;
                total_holes_collapsed += res.collapsed_holes;
                if res.is_empty() {
                    OffsetContourResult::from_aabb(Aabb2D::from_rect_px(mp.exclusion_rect))
                } else {
                    res
                }
            } else {
                OffsetContourResult::from_aabb(Aabb2D::from_rect_px(mp.exclusion_rect))
            };

            let indexed_bounds =
                Aabb2D::from_rect_px(mp.exclusion_rect).union(offset_contour.bounds);
            rtree_items_by_page
                .entry(mp.page_index)
                .or_default()
                .push((indexed_bounds, mp.id));

            wrap_entries_by_page
                .entry(mp.page_index)
                .or_default()
                .push(IndexedFloatContour {
                    id: mp.id.raw(),
                    wrap_mode: mp.wrap_mode,
                    text_flow,
                    contour: offset_contour.clone(),
                });

            let idx = placements.len();
            index_by_id.insert(mp.id, idx);
            placements.push(SolvedFloatPlacement {
                id: mp.id,
                page_index: mp.page_index,
                column_index: mp.column_index,
                rect: mp.rect,
                exclusion_rect: mp.exclusion_rect,
                wrap_mode: mp.wrap_mode,
                text_flow,
                wrap_margins,
                queue_zone: mp.queue_zone,
                z_order: mp.z_order,
                allow_overlap: mp.allow_overlap,
                lock_anchor: mp.lock_anchor,
                layout_in_cell: mp.layout_in_cell,
                cell_id: mp.cell_id,
                clipped_to_cell: mp.clipped_to_cell,
                migrated_from_page: mp.migrated_from_page,
                displaced_by: mp.displaced_by,
                force_placed: mp.force_placed,
                keep_anchor_together: mp.keep_anchor_together,
                offset_contour,
            });
        }

        let mut page_rtrees: BTreeMap<usize, RTreeIndex<FloatItemId>> = BTreeMap::new();
        let mut rtree_stats_by_page: BTreeMap<usize, RTreeStats> = BTreeMap::new();
        for (p_idx, rtree_items) in rtree_items_by_page {
            let tree = RTreeIndex::bulk_load_str(rtree_items, self.config.rtree);
            rtree_stats_by_page.insert(p_idx, tree.stats());
            page_rtrees.insert(p_idx, tree);
        }

        let mut page_wrap_indices: BTreeMap<usize, PageContourWrapIndex> = BTreeMap::new();
        for (p_idx, entries) in wrap_entries_by_page {
            page_wrap_indices.insert(
                p_idx,
                PageContourWrapIndex::build(entries, self.config.contour_offset.min_lane_width),
            );
        }

        let diagnostics = SolverDiagnostics {
            convergence: mig_res.convergence,
            total_pages: mig_res.total_pages,
            total_intersections_resolved,
            total_holes_collapsed,
            rtree_stats_by_page,
        };

        SolvedFloatLayout {
            placements,
            migrations: mig_res.migrations,
            overlap_records: mig_res.overlap_records,
            page_allocations: mig_res.page_allocations,
            diagnostics,
            index_by_id,
            page_rtrees,
            page_wrap_indices,
        }
    }

    /// Solve floats on a single page with no external anchor-paragraph moves.
    pub fn solve_single_page(
        &self,
        frame: &PageLayoutFrame,
        items: &[FloatItemSpec],
    ) -> SolvedFloatLayout {
        self.solve_document(std::slice::from_ref(frame), items, &[])
    }

    /// Compute the outward-offset Minkowski contour for any polygon and anisotropic margins.
    pub fn offset_contour(
        &self,
        contour: &ContourPolygon,
        margins: FloatMargins,
    ) -> OffsetContourResult {
        offset_contour_polygon(contour, margins, self.config.contour_offset)
    }

    /// Perform magnetic drag snapping for `dragged_id` against all other floats on `frame.page_index`.
    pub fn snap_drag(
        &self,
        layout: &SolvedFloatLayout,
        frame: &PageLayoutFrame,
        dragged_id: FloatItemId,
        proposed: RectPx,
    ) -> MagneticSnapOutcome {
        let env = layout.build_snap_environment(frame);
        snap_drag_rect(&env, self.config.magnetic_snap, dragged_id, proposed)
    }

    /// Perform magnetic handle resize snapping for a float on `frame.page_index`.
    pub fn snap_resize(
        &self,
        layout: &SolvedFloatLayout,
        frame: &PageLayoutFrame,
        request: ResizeSnapRequest,
    ) -> MagneticSnapOutcome {
        let env = layout.build_snap_environment(frame);
        snap_resize_rect(&env, self.config.magnetic_snap, request)
    }

    /// Align a selected set of float IDs from `layout`.
    pub fn align_selection(
        &self,
        layout: &SolvedFloatLayout,
        selected_ids: &[FloatItemId],
        mode: AlignMode,
        target: AlignTarget,
    ) -> Vec<AlignedItemResult> {
        let items: Vec<(FloatItemId, RectPx)> = selected_ids
            .iter()
            .filter_map(|&id| layout.get(id).map(|p| (id, p.rect)))
            .collect();
        align_items(&items, mode, target)
    }

    /// Distribute a selected set of float IDs from `layout`.
    pub fn distribute_selection(
        &self,
        layout: &SolvedFloatLayout,
        selected_ids: &[FloatItemId],
        mode: DistributeMode,
    ) -> Vec<AlignedItemResult> {
        let items: Vec<(FloatItemId, RectPx)> = selected_ids
            .iter()
            .filter_map(|&id| layout.get(id).map(|p| (id, p.rect)))
            .collect();
        distribute_items(&items, mode)
    }

    /// Auto-pack a set of overlapping float rectangles inside `container`.
    pub fn auto_pack(&self, container: RectPx, items: &[(FloatItemId, RectPx)]) -> AutoPackResult {
        auto_pack_floats(container, items, self.config.auto_pack)
    }
}

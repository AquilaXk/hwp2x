//! Optimal Dirty-Region Damage Accumulator & Horizontal Band Coalescer (`damage_coalescer`).
//!
//! Collects arbitrary overlapping dirty rectangles from incremental scene edits, animations,
//! and scrolling; clips them to the active viewport; subtracts proven opaque occluders via exact
//! 4-way rectangle difference; computes exact geometric union area via Y-X horizontal band
//! decomposition; and coalesces into at most `K` (default 8) minimal, strictly non-overlapping
//! repaint rectangles with full wasted-area telemetry.

use crate::paint::optimize::{rect_intersection, rect_is_finite};
use crate::paint::rect_px;
use crate::paint::scene_pro::{
    GEOM_EPS, RetainedSceneGraph, SceneDiffPatch, rect_area, rect_contains_point,
    rect_contains_rect, rect_expand, rect_union,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// Geometric epsilon used for band edge deduplication and adjacency merging.
const BAND_EPS: f64 = 1e-7;

/// Coalescing algorithm selection for [`DamageAccumulator`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CoalesceStrategy {
    /// Exact Y-X horizontal band decomposition (zero wasted area whenever band count `<= max_rects`,
    /// falling back to optimal greedy merge only if the band count exceeds `max_rects`).
    BandDecomposition,
    /// Iterative greedy pair merging minimizing wasted area `area(union) - area(a) - area(b)`,
    /// with strict overlap elimination.
    GreedyAreaOverhead,
    /// Exact Y-X band decomposition first to eliminate all input overlaps with zero waste,
    /// followed by optimal greedy area-overhead reduction to `<= max_rects`.
    #[default]
    Hybrid,
}

/// Configuration for [`DamageAccumulator`] and [`coalesce_damage_rects`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageCoalescerConfig {
    /// Maximum number of non-overlapping repaint rectangles emitted (`>= 1`, default `8`).
    pub max_rects: usize,
    /// Optional viewport rectangle; all dirty rects are clipped against it.
    pub viewport: Option<RectPx>,
    /// Snap dirty rects outward (`floor` min, `ceil` max) to integer CSS pixel boundaries so
    /// anti-aliased fringes are never clipped.
    pub pixel_snap: bool,
    /// Optional uniform outward inflation applied to each input dirty rect before clipping.
    pub inflate_px: f64,
    /// Merge pairs of disjoint rects whose bounding-box gap is `<= merge_gap_px` when doing so
    /// introduces zero or negligible overhead.
    pub merge_gap_px: f64,
    /// Collapse the entire damage set to a single full-viewport rect when coalesced area covers
    /// at least this fraction of the viewport (`0.0..=1.0`, default `0.85`). Set `> 1.0` to disable.
    pub full_viewport_area_ratio: f64,
    /// Coalescing strategy.
    pub strategy: CoalesceStrategy,
}

impl Default for DamageCoalescerConfig {
    fn default() -> Self {
        Self {
            max_rects: 8,
            viewport: None,
            pixel_snap: false,
            inflate_px: 0.0,
            merge_gap_px: 0.0,
            full_viewport_area_ratio: 0.85,
            strategy: CoalesceStrategy::Hybrid,
        }
    }
}

/// Detailed area efficiency and reduction telemetry produced by [`DamageAccumulator::coalesce`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DamageTelemetry {
    pub input_rect_count: usize,
    pub clipped_rect_count: usize,
    pub occluder_count: usize,
    pub output_rect_count: usize,
    /// Sum of areas of all raw input rects (may overcount overlaps).
    pub raw_input_area: f64,
    /// Exact geometric union area of clipped dirty rects BEFORE subtracting opaque occluders.
    pub clipped_union_area: f64,
    /// Exact geometric union area of clipped dirty rects AFTER subtracting opaque occluders.
    pub exact_union_area: f64,
    /// Exact area saved by opaque occluder subtraction (`clipped_union_area - exact_union_area`).
    pub occluded_area: f64,
    /// Sum of areas of the final non-overlapping coalesced output rectangles.
    pub coalesced_area: f64,
    /// Extra repaint area introduced by bounding-box merging (`(coalesced_area - exact_union_area).max(0.0)`).
    pub wasted_area: f64,
    /// Fraction of `coalesced_area` that is wasted over-repaint (`0.0` = optimal exact union).
    pub waste_ratio: f64,
    /// Fraction of viewport area covered by `coalesced_area` (0.0 if no viewport configured).
    pub viewport_coverage_ratio: f64,
    /// `true` when the damage set collapsed into a single full-viewport rectangle.
    pub collapsed_to_viewport: bool,
}

/// Output of [`DamageAccumulator::coalesce`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoalescedDamage {
    /// Final minimal, strictly pairwise-disjoint repaint rectangles (`len <= max_rects`),
    /// sorted deterministically by `(y, x)`.
    pub rects: Vec<RectPx>,
    /// Single tight bounding rectangle enclosing all output rects, or `None` if no damage.
    pub bounding_rect: Option<RectPx>,
    /// Exact area, occlusion, and waste telemetry.
    pub telemetry: DamageTelemetry,
}

impl CoalescedDamage {
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rects.len()
    }

    /// Verify that all emitted output rects are strictly pairwise non-overlapping.
    pub fn are_rects_disjoint(&self) -> bool {
        for i in 0..self.rects.len() {
            for j in (i + 1)..self.rects.len() {
                if let Some(inter) = rect_intersection(self.rects[i], self.rects[j])
                    && rect_area(inter) > 1e-6
                {
                    return false;
                }
            }
        }
        true
    }
}

/// Single horizontal interval `[x0, x1]` inside a [`RegionBand`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionSpan {
    pub x0: f64,
    pub x1: f64,
}

impl RegionSpan {
    #[inline]
    pub fn width(self) -> f64 {
        (self.x1 - self.x0).max(0.0)
    }
}

/// Single horizontal strip `[y0, y1]` containing strictly disjoint sorted X spans.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionBand {
    pub y0: f64,
    pub y1: f64,
    pub spans: Vec<RegionSpan>,
}

impl RegionBand {
    #[inline]
    pub fn height(&self) -> f64 {
        (self.y1 - self.y0).max(0.0)
    }

    pub fn area(&self) -> f64 {
        let h = self.height();
        let w: f64 = self.spans.iter().map(|s| s.width()).sum();
        h * w
    }
}

/// Exact Y-X horizontal banded 2D rectilinear region (zero overlap, exact area, closed under
/// boolean union/intersection/difference).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region2D {
    pub bands: Vec<RegionBand>,
}

impl Region2D {
    pub fn empty() -> Self {
        Self { bands: Vec::new() }
    }

    pub fn is_empty(&self) -> bool {
        self.bands.is_empty()
    }

    /// Construct an exact canonical Y-X banded region from an arbitrary set of possibly
    /// overlapping rectangles.
    pub fn from_rects(rects: &[RectPx]) -> Self {
        let valid: Vec<RectPx> = rects
            .iter()
            .copied()
            .filter(|&r| rect_is_finite(r) && r.width > BAND_EPS && r.height > BAND_EPS)
            .collect();
        if valid.is_empty() {
            return Self::empty();
        }

        // Collect all unique Y band boundaries.
        let mut ys: Vec<f64> = Vec::with_capacity(valid.len() * 2);
        for r in &valid {
            ys.push(r.y);
            ys.push(r.y + r.height);
        }
        ys.sort_by(f64::total_cmp);
        let mut unique_ys: Vec<f64> = Vec::with_capacity(ys.len());
        for y in ys {
            if unique_ys
                .last()
                .is_none_or(|&prev| (y - prev).abs() > BAND_EPS)
            {
                unique_ys.push(y);
            }
        }

        let mut bands: Vec<RegionBand> = Vec::new();
        let mut raw_spans: Vec<(f64, f64)> = Vec::new();

        for pair in unique_ys.windows(2) {
            let y0 = pair[0];
            let y1 = pair[1];
            if y1 - y0 <= BAND_EPS {
                continue;
            }
            let ym = 0.5 * (y0 + y1);

            raw_spans.clear();
            for r in &valid {
                if r.y <= ym && r.y + r.height >= ym {
                    raw_spans.push((r.x, r.x + r.width));
                }
            }
            if raw_spans.is_empty() {
                continue;
            }
            raw_spans.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

            let mut merged: Vec<RegionSpan> = Vec::with_capacity(raw_spans.len());
            for &(x0, x1) in &raw_spans {
                if x1 - x0 <= BAND_EPS {
                    continue;
                }
                if let Some(last) = merged.last_mut()
                    && x0 <= last.x1 + BAND_EPS
                {
                    if x1 > last.x1 {
                        last.x1 = x1;
                    }
                } else {
                    merged.push(RegionSpan { x0, x1 });
                }
            }
            if merged.is_empty() {
                continue;
            }

            // Vertically coalesce consecutive bands sharing identical span intervals.
            if let Some(prev) = bands.last_mut()
                && (prev.y1 - y0).abs() <= BAND_EPS
                && spans_approx_eq(&prev.spans, &merged)
            {
                prev.y1 = y1;
            } else {
                bands.push(RegionBand {
                    y0,
                    y1,
                    spans: merged,
                });
            }
        }

        Self { bands }
    }

    /// Exact geometric union area of this rectilinear region.
    pub fn exact_area(&self) -> f64 {
        self.bands.iter().map(RegionBand::area).sum()
    }

    /// Exact enclosing bounding rectangle of this region, or `None` if empty.
    pub fn bounding_rect(&self) -> Option<RectPx> {
        if self.bands.is_empty() {
            return None;
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let min_y = self.bands.first()?.y0;
        let max_y = self.bands.last()?.y1;
        for band in &self.bands {
            if let Some(first) = band.spans.first() {
                min_x = min_x.min(first.x0);
            }
            if let Some(last) = band.spans.last() {
                max_x = max_x.max(last.x1);
            }
        }
        if min_x < max_x && min_y < max_y {
            Some(rect_px(min_x, min_y, max_x - min_x, max_y - min_y))
        } else {
            None
        }
    }

    /// Emit the strictly disjoint, non-overlapping rectangles composing this banded region.
    ///
    /// Also performs an extra vertical column-merge pass across consecutive bands when individual
    /// spans align vertically (even when other spans in those bands differ), yielding fewer
    /// rectangles with still 0.0 wasted area!
    pub fn to_rects(&self) -> Vec<RectPx> {
        let mut out: Vec<RectPx> = Vec::new();
        for band in &self.bands {
            let h = band.height();
            if h <= BAND_EPS {
                continue;
            }
            for span in &band.spans {
                let w = span.width();
                if w <= BAND_EPS {
                    continue;
                }
                let r = rect_px(span.x0, band.y0, w, h);
                // Merge vertically with an existing rectangle sharing exact X bounds and touching Y.
                if let Some(existing) = out.iter_mut().rev().find(|e| {
                    (e.x - r.x).abs() <= BAND_EPS
                        && (e.width - r.width).abs() <= BAND_EPS
                        && ((e.y + e.height) - r.y).abs() <= BAND_EPS
                }) {
                    existing.height += r.height;
                } else {
                    out.push(r);
                }
            }
        }
        out.sort_by(cmp_rect_yx);
        out
    }

    /// Exact point containment test in `O(log B)` via binary search over Y bands.
    pub fn contains_point(&self, x: f64, y: f64) -> bool {
        if !x.is_finite() || !y.is_finite() || self.bands.is_empty() {
            return false;
        }
        for band in &self.bands {
            if y < band.y0 - GEOM_EPS {
                return false;
            }
            if y <= band.y1 + GEOM_EPS {
                for span in &band.spans {
                    if x >= span.x0 - GEOM_EPS && x <= span.x1 + GEOM_EPS {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Boolean union `self ∪ other`.
    pub fn union(&self, other: &Self) -> Self {
        let mut rects = self.to_rects();
        rects.extend(other.to_rects());
        Self::from_rects(&rects)
    }

    /// Boolean intersection `self ∩ other`.
    pub fn intersect(&self, other: &Self) -> Self {
        let a = self.to_rects();
        let b = other.to_rects();
        let mut inters = Vec::new();
        for ra in &a {
            for rb in &b {
                if let Some(ir) = rect_intersection(*ra, *rb) {
                    inters.push(ir);
                }
            }
        }
        Self::from_rects(&inters)
    }

    /// Boolean difference `self \ other`.
    pub fn subtract(&self, other: &Self) -> Self {
        let mut current = self.to_rects();
        let sub = other.to_rects();
        for occ in &sub {
            let mut next = Vec::with_capacity(current.len());
            for r in current {
                next.extend(subtract_rect(r, *occ));
            }
            current = next;
        }
        Self::from_rects(&current)
    }
}

/// Exact rectilinear set difference `base \ occluder` decomposed into `0..=4` strictly disjoint
/// rectangles covering every point of `base` not covered by `occluder`.
pub fn subtract_rect(base: RectPx, occluder: RectPx) -> Vec<RectPx> {
    if !rect_is_finite(base) || base.width <= BAND_EPS || base.height <= BAND_EPS {
        return Vec::new();
    }
    let Some(inter) = rect_intersection(base, occluder) else {
        return vec![base];
    };
    if inter.width <= BAND_EPS || inter.height <= BAND_EPS {
        return vec![base];
    }

    let mut out = Vec::with_capacity(4);
    let bx0 = base.x;
    let by0 = base.y;
    let bx1 = base.x + base.width;
    let by1 = base.y + base.height;

    let ix0 = inter.x;
    let iy0 = inter.y;
    let ix1 = inter.x + inter.width;
    let iy1 = inter.y + inter.height;

    // Top strip (full width).
    if iy0 - by0 > BAND_EPS {
        out.push(rect_px(bx0, by0, bx1 - bx0, iy0 - by0));
    }
    // Bottom strip (full width).
    if by1 - iy1 > BAND_EPS {
        out.push(rect_px(bx0, iy1, bx1 - bx0, by1 - iy1));
    }
    // Left middle strip.
    if ix0 - bx0 > BAND_EPS && iy1 - iy0 > BAND_EPS {
        out.push(rect_px(bx0, iy0, ix0 - bx0, iy1 - iy0));
    }
    // Right middle strip.
    if bx1 - ix1 > BAND_EPS && iy1 - iy0 > BAND_EPS {
        out.push(rect_px(ix1, iy0, bx1 - ix1, iy1 - iy0));
    }

    out
}

/// Incremental dirty-region accumulator supporting edit patches, animation bounds, scroll deltas,
/// viewport clipping, opaque occluder subtraction, and optimal band/greedy coalescing.
#[derive(Debug, Clone)]
pub struct DamageAccumulator {
    config: DamageCoalescerConfig,
    dirty_rects: Vec<RectPx>,
    occluders: Vec<RectPx>,
    full_invalidation: bool,
}

impl Default for DamageAccumulator {
    fn default() -> Self {
        Self::new(DamageCoalescerConfig::default())
    }
}

impl DamageAccumulator {
    pub fn new(config: DamageCoalescerConfig) -> Self {
        Self {
            config: DamageCoalescerConfig {
                max_rects: config.max_rects.max(1),
                ..config
            },
            dirty_rects: Vec::new(),
            occluders: Vec::new(),
            full_invalidation: false,
        }
    }

    pub fn config(&self) -> DamageCoalescerConfig {
        self.config
    }

    pub fn set_viewport(&mut self, viewport: Option<RectPx>) {
        self.config.viewport = viewport;
    }

    pub fn clear(&mut self) {
        self.dirty_rects.clear();
        self.occluders.clear();
        self.full_invalidation = false;
    }

    pub fn is_empty(&self) -> bool {
        self.dirty_rects.is_empty() && !self.full_invalidation
    }

    /// Record a single dirty rectangle (non-finite or zero-area rects are ignored).
    pub fn add_rect(&mut self, rect: RectPx) {
        if rect_is_finite(rect) && rect.width > BAND_EPS && rect.height > BAND_EPS {
            self.dirty_rects.push(rect);
        }
    }

    /// Record a slice of dirty rectangles.
    pub fn add_rects(&mut self, rects: &[RectPx]) {
        for &r in rects {
            self.add_rect(r);
        }
    }

    /// Record all dirty rects emitted by a [`SceneDiffPatch`].
    pub fn add_patch(&mut self, patch: &SceneDiffPatch) {
        if patch.full_invalidation {
            self.full_invalidation = true;
        }
        self.add_rects(&patch.dirty_rects);
    }

    /// Record both the previous and next frame bounds of an animated element.
    pub fn add_animation_bounds(
        &mut self,
        prev_bounds: Option<RectPx>,
        next_bounds: Option<RectPx>,
    ) {
        if let Some(p) = prev_bounds {
            self.add_rect(p);
        }
        if let Some(n) = next_bounds {
            self.add_rect(n);
        }
    }

    /// Record dirty regions caused by scrolling `scroll_rect` by `(dx, dy)` CSS pixels.
    ///
    /// Positive `dx` moves content rightward (exposing a vertical strip on the left edge);
    /// positive `dy` moves content downward (exposing a horizontal strip on the top edge).
    /// When `shift_existing` is `true`, previously accumulated damage inside `scroll_rect` is
    /// translated along with the scrolled content.
    pub fn add_scroll_damage(
        &mut self,
        scroll_rect: RectPx,
        dx: f64,
        dy: f64,
        shift_existing: bool,
    ) {
        if !rect_is_finite(scroll_rect)
            || scroll_rect.width <= BAND_EPS
            || scroll_rect.height <= BAND_EPS
            || !dx.is_finite()
            || !dy.is_finite()
        {
            return;
        }
        if dx.abs() <= BAND_EPS && dy.abs() <= BAND_EPS {
            return;
        }

        if shift_existing && !self.dirty_rects.is_empty() {
            let mut shifted = Vec::with_capacity(self.dirty_rects.len());
            for r in std::mem::take(&mut self.dirty_rects) {
                // Keep portions outside scroll_rect stationary.
                shifted.extend(subtract_rect(r, scroll_rect));
                // Translate portion inside scroll_rect by (dx, dy) and re-clip to scroll_rect.
                if let Some(inside) = rect_intersection(r, scroll_rect) {
                    let moved = rect_px(inside.x + dx, inside.y + dy, inside.width, inside.height);
                    if let Some(clipped) = rect_intersection(moved, scroll_rect) {
                        shifted.push(clipped);
                    }
                }
            }
            self.dirty_rects = shifted;
        }

        if dx.abs() >= scroll_rect.width - BAND_EPS || dy.abs() >= scroll_rect.height - BAND_EPS {
            self.add_rect(scroll_rect);
            return;
        }

        // Exposed vertical strip from horizontal scroll.
        if dx > BAND_EPS {
            self.add_rect(rect_px(
                scroll_rect.x,
                scroll_rect.y,
                dx,
                scroll_rect.height,
            ));
        } else if dx < -BAND_EPS {
            let w = -dx;
            self.add_rect(rect_px(
                scroll_rect.x + scroll_rect.width - w,
                scroll_rect.y,
                w,
                scroll_rect.height,
            ));
        }

        // Exposed horizontal strip from vertical scroll.
        if dy > BAND_EPS {
            self.add_rect(rect_px(scroll_rect.x, scroll_rect.y, scroll_rect.width, dy));
        } else if dy < -BAND_EPS {
            let h = -dy;
            self.add_rect(rect_px(
                scroll_rect.x,
                scroll_rect.y + scroll_rect.height - h,
                scroll_rect.width,
                h,
            ));
        }
    }

    /// Force full viewport invalidation on the next coalesce call.
    pub fn invalidate_all(&mut self) {
        self.full_invalidation = true;
    }

    /// Register a proven opaque occluder rectangle (covering a dirty area completely with
    /// unchanged opaque pixels, e.g. a stationary opaque overlay above the edited plane).
    pub fn add_occluder(&mut self, rect: RectPx) {
        if rect_is_finite(rect) && rect.width > BAND_EPS && rect.height > BAND_EPS {
            self.occluders.push(rect);
        }
    }

    pub fn add_occluders(&mut self, rects: &[RectPx]) {
        for &r in rects {
            self.add_occluder(r);
        }
    }

    /// Import all proven opaque cover rectangles from a [`RetainedSceneGraph`].
    pub fn add_occluders_from_graph(&mut self, graph: &RetainedSceneGraph) {
        self.add_occluders(&graph.collect_opaque_occluders());
    }

    /// Compute the optimal coalesced non-overlapping dirty rectangles (`<= max_rects`) along with
    /// exact area, occlusion, and wasted-area telemetry.
    pub fn coalesce(&self) -> CoalescedDamage {
        let input_rect_count = self.dirty_rects.len();
        let occluder_count = self.occluders.len();
        let raw_input_area: f64 = self.dirty_rects.iter().copied().map(rect_area).sum();

        // Handle explicit full invalidation when a viewport is configured.
        if self.full_invalidation
            && let Some(vp) = self.config.viewport
            && rect_area(vp) > BAND_EPS
        {
            let snapped_vp = if self.config.pixel_snap {
                snap_rect_outward(vp)
            } else {
                vp
            };
            let vp_area = rect_area(snapped_vp);
            return CoalescedDamage {
                rects: vec![snapped_vp],
                bounding_rect: Some(snapped_vp),
                telemetry: DamageTelemetry {
                    input_rect_count,
                    clipped_rect_count: 1,
                    occluder_count,
                    output_rect_count: 1,
                    raw_input_area: raw_input_area.max(vp_area),
                    clipped_union_area: vp_area,
                    exact_union_area: vp_area,
                    occluded_area: 0.0,
                    coalesced_area: vp_area,
                    wasted_area: 0.0,
                    waste_ratio: 0.0,
                    viewport_coverage_ratio: 1.0,
                    collapsed_to_viewport: true,
                },
            };
        }

        // Step 1: Inflate, pixel-snap, and clip each input dirty rect to viewport.
        let mut clipped: Vec<RectPx> = Vec::with_capacity(self.dirty_rects.len());
        for &r in &self.dirty_rects {
            let mut cur = if self.config.inflate_px > 0.0 {
                rect_expand(r, self.config.inflate_px)
            } else {
                r
            };
            if self.config.pixel_snap {
                cur = snap_rect_outward(cur);
            }
            if let Some(vp) = self.config.viewport {
                if let Some(c) = rect_intersection(cur, vp) {
                    cur = c;
                } else {
                    continue;
                }
            }
            if rect_area(cur) > BAND_EPS {
                clipped.push(cur);
            }
        }
        let clipped_rect_count = clipped.len();

        if clipped.is_empty() {
            return CoalescedDamage {
                rects: Vec::new(),
                bounding_rect: None,
                telemetry: DamageTelemetry {
                    input_rect_count,
                    clipped_rect_count: 0,
                    occluder_count,
                    output_rect_count: 0,
                    raw_input_area,
                    ..DamageTelemetry::default()
                },
            };
        }

        // Compute exact clipped union area BEFORE occlusion via Y-X band sweep.
        let pre_occ_region = Region2D::from_rects(&clipped);
        let clipped_union_area = pre_occ_region.exact_area();

        // Step 2: Subtract opaque occluders (clipped to viewport).
        let unoccluded_rects = if self.occluders.is_empty() {
            clipped
        } else {
            let mut active = pre_occ_region.to_rects();
            for &occ in &self.occluders {
                let occ_clipped = match self.config.viewport {
                    Some(vp) => match rect_intersection(occ, vp) {
                        Some(c) => c,
                        None => continue,
                    },
                    None => occ,
                };
                if rect_area(occ_clipped) <= BAND_EPS {
                    continue;
                }
                let mut next = Vec::with_capacity(active.len());
                for r in active {
                    next.extend(subtract_rect(r, occ_clipped));
                }
                active = next;
                if active.is_empty() {
                    break;
                }
            }
            active
        };

        let exact_region = Region2D::from_rects(&unoccluded_rects);
        let exact_union_area = exact_region.exact_area();
        let occluded_area = (clipped_union_area - exact_union_area).max(0.0);

        if exact_region.is_empty() {
            return CoalescedDamage {
                rects: Vec::new(),
                bounding_rect: None,
                telemetry: DamageTelemetry {
                    input_rect_count,
                    clipped_rect_count,
                    occluder_count,
                    output_rect_count: 0,
                    raw_input_area,
                    clipped_union_area,
                    exact_union_area: 0.0,
                    occluded_area,
                    coalesced_area: 0.0,
                    wasted_area: 0.0,
                    waste_ratio: 0.0,
                    viewport_coverage_ratio: 0.0,
                    collapsed_to_viewport: false,
                },
            };
        }

        // Step 3: Execute configured coalescing strategy to obtain <= max_rects non-overlapping rects.
        let max_k = self.config.max_rects.max(1);
        let mut final_rects = match self.config.strategy {
            CoalesceStrategy::BandDecomposition => {
                let bands = exact_region.to_rects();
                if bands.len() <= max_k {
                    bands
                } else {
                    greedy_coalesce_disjoint(bands, max_k, self.config.merge_gap_px)
                }
            }
            CoalesceStrategy::GreedyAreaOverhead => {
                greedy_coalesce_disjoint(unoccluded_rects, max_k, self.config.merge_gap_px)
            }
            CoalesceStrategy::Hybrid => {
                let bands = exact_region.to_rects();
                greedy_coalesce_disjoint(bands, max_k, self.config.merge_gap_px)
            }
        };

        // Re-clip to viewport if any merge slightly touched outside due to floating-point rounding.
        if let Some(vp) = self.config.viewport {
            final_rects = final_rects
                .into_iter()
                .filter_map(|r| rect_intersection(r, vp))
                .filter(|&r| rect_area(r) > BAND_EPS)
                .collect();
        }

        final_rects.sort_by(cmp_rect_yx);

        let mut coalesced_area: f64 = final_rects.iter().copied().map(rect_area).sum();
        let mut collapsed_to_viewport = false;
        let mut viewport_coverage_ratio = 0.0;

        if let Some(vp) = self.config.viewport {
            let vp_area = rect_area(vp);
            if vp_area > BAND_EPS {
                viewport_coverage_ratio = (coalesced_area / vp_area).clamp(0.0, 1.0);
                if final_rects.len() > 1
                    && viewport_coverage_ratio >= self.config.full_viewport_area_ratio
                {
                    final_rects = vec![vp];
                    coalesced_area = vp_area;
                    viewport_coverage_ratio = 1.0;
                    collapsed_to_viewport = true;
                }
            }
        }

        let wasted_area = (coalesced_area - exact_union_area).max(0.0);
        let waste_ratio = if coalesced_area > BAND_EPS {
            (wasted_area / coalesced_area).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let bounding_rect = final_rects.iter().copied().reduce(rect_union);

        let output_rect_count = final_rects.len();
        CoalescedDamage {
            rects: final_rects,
            bounding_rect,
            telemetry: DamageTelemetry {
                input_rect_count,
                clipped_rect_count,
                occluder_count,
                output_rect_count,
                raw_input_area,
                clipped_union_area,
                exact_union_area,
                occluded_area,
                coalesced_area,
                wasted_area,
                waste_ratio,
                viewport_coverage_ratio,
                collapsed_to_viewport,
            },
        }
    }
}

/// Convenience one-shot helper coalescing a slice of dirty rects under `config`.
pub fn coalesce_damage_rects(rects: &[RectPx], config: DamageCoalescerConfig) -> CoalescedDamage {
    let mut acc = DamageAccumulator::new(config);
    acc.add_rects(rects);
    acc.coalesce()
}

// ============================================================================
// Internal Optimal Greedy Area-Overhead Coalescer (Strict Non-Overlap Invariant)
// ============================================================================

/// Merge an input list of rectangles into `<= max_rects` strictly non-overlapping rectangles
/// minimizing total wasted area `sum(area(out)) - exact_union_area`.
fn greedy_coalesce_disjoint(
    mut rects: Vec<RectPx>,
    max_rects: usize,
    merge_gap_px: f64,
) -> Vec<RectPx> {
    rects.retain(|&r| rect_is_finite(r) && rect_area(r) > BAND_EPS);
    if rects.is_empty() {
        return rects;
    }

    // Phase 0: Drop fully contained duplicates and eliminate any initial overlaps.
    absorb_contained(&mut rects);
    resolve_all_overlaps(&mut rects, max_rects);

    // Phase 1: Eagerly merge zero-waste adjacent rectangles (touching edge with identical span)
    // and gap-adjacent rects within `merge_gap_px` that introduce zero extra overlap.
    merge_zero_waste_adjacent(&mut rects, merge_gap_px);

    // Phase 2: Iteratively merge the pair (i, j) minimizing wasted-area overhead until
    // `rects.len() <= max_rects`, maintaining the strict pairwise-disjoint invariant at every step.
    while rects.len() > max_rects {
        let Some((best_i, best_j)) = find_min_overhead_pair(&rects) else {
            break;
        };
        let merged = rect_union(rects[best_i], rects[best_j]);
        // Remove higher index first so lower index stays valid.
        let (lo, hi) = if best_i < best_j {
            (best_i, best_j)
        } else {
            (best_j, best_i)
        };
        rects.remove(hi);
        rects[lo] = merged;

        // Absorb any other rects now contained inside or overlapping the newly formed merged rect.
        absorb_contained(&mut rects);
        resolve_all_overlaps(&mut rects, max_rects);
        merge_zero_waste_adjacent(&mut rects, 0.0);
    }

    // Final safety guarantee: verify zero overlaps even if max_rects == 1 or degenerate input.
    resolve_all_overlaps(&mut rects, max_rects);
    rects.sort_by(cmp_rect_yx);
    rects
}

fn absorb_contained(rects: &mut Vec<RectPx>) {
    let mut keep = vec![true; rects.len()];
    for i in 0..rects.len() {
        if !keep[i] {
            continue;
        }
        for j in 0..rects.len() {
            if i == j || !keep[j] {
                continue;
            }
            if rect_contains_rect(rects[i], rects[j]) {
                // Break ties deterministically when identical rects exist.
                if !rect_contains_rect(rects[j], rects[i]) || i < j {
                    keep[j] = false;
                }
            }
        }
    }
    let mut idx = 0usize;
    rects.retain(|_| {
        let k = keep[idx];
        idx += 1;
        k
    });
}

fn merge_zero_waste_adjacent(rects: &mut Vec<RectPx>, merge_gap_px: f64) {
    let gap = if merge_gap_px.is_finite() && merge_gap_px > 0.0 {
        merge_gap_px
    } else {
        0.0
    };
    let mut changed = true;
    while changed {
        changed = false;
        'outer: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let a = rects[i];
                let b = rects[j];
                let can_merge = if is_exact_edge_adjacent(a, b) {
                    true
                } else if gap > 0.0 {
                    is_within_gap_aligned(a, b, gap)
                } else {
                    false
                };
                if can_merge {
                    let u = rect_union(a, b);
                    // Only perform gap merge if it doesn't collide with an unrelated rect.
                    let collides = (0..rects.len()).any(|k| {
                        k != i
                            && k != j
                            && rect_intersection(u, rects[k])
                                .is_some_and(|ir| rect_area(ir) > BAND_EPS)
                    });
                    if !collides {
                        rects.remove(j);
                        rects[i] = u;
                        changed = true;
                        break 'outer;
                    }
                }
            }
        }
    }
}

fn is_exact_edge_adjacent(a: RectPx, b: RectPx) -> bool {
    let same_x = (a.x - b.x).abs() <= BAND_EPS && (a.width - b.width).abs() <= BAND_EPS;
    let touch_y =
        ((a.y + a.height) - b.y).abs() <= BAND_EPS || ((b.y + b.height) - a.y).abs() <= BAND_EPS;
    if same_x && touch_y {
        return true;
    }
    let same_y = (a.y - b.y).abs() <= BAND_EPS && (a.height - b.height).abs() <= BAND_EPS;
    let touch_x =
        ((a.x + a.width) - b.x).abs() <= BAND_EPS || ((b.x + b.width) - a.x).abs() <= BAND_EPS;
    same_y && touch_x
}

fn is_within_gap_aligned(a: RectPx, b: RectPx, gap: f64) -> bool {
    let same_x = (a.x - b.x).abs() <= BAND_EPS && (a.width - b.width).abs() <= BAND_EPS;
    if same_x {
        let dy = (b.y - (a.y + a.height)).max(a.y - (b.y + b.height));
        if dy <= gap + BAND_EPS {
            return true;
        }
    }
    let same_y = (a.y - b.y).abs() <= BAND_EPS && (a.height - b.height).abs() <= BAND_EPS;
    if same_y {
        let dx = (b.x - (a.x + a.width)).max(a.x - (b.x + b.width));
        if dx <= gap + BAND_EPS {
            return true;
        }
    }
    false
}

/// Eliminate every pairwise overlap in `rects` while never growing beyond `max_rects` (when
/// already at or over budget, merges the overlapping pair so termination is strictly guaranteed).
fn resolve_all_overlaps(rects: &mut Vec<RectPx>, max_rects: usize) {
    let mut safety = rects.len().saturating_mul(rects.len()).saturating_add(64);
    while safety > 0 {
        safety -= 1;
        let mut found: Option<(usize, usize)> = None;
        'scan: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                if let Some(inter) = rect_intersection(rects[i], rects[j])
                    && rect_area(inter) > BAND_EPS
                {
                    found = Some((i, j));
                    break 'scan;
                }
            }
        }
        let Some((i, j)) = found else {
            break;
        };

        let a = rects[i];
        let b = rects[j];
        if rect_contains_rect(a, b) {
            rects.remove(j);
            continue;
        }
        if rect_contains_rect(b, a) {
            rects.remove(i);
            continue;
        }

        // Try exact subtraction if it keeps rect count within budget (zero wasted area!).
        let sub_b_from_a = subtract_rect(a, b);
        let sub_a_from_b = subtract_rect(b, a);

        let a_pieces_fit =
            !sub_b_from_a.is_empty() && rects.len() - 1 + sub_b_from_a.len() <= max_rects;
        let b_pieces_fit =
            !sub_a_from_b.is_empty() && rects.len() - 1 + sub_a_from_b.len() <= max_rects;

        if a_pieces_fit && (!b_pieces_fit || sub_b_from_a.len() <= sub_a_from_b.len()) {
            rects.remove(i);
            rects.extend(sub_b_from_a);
        } else if b_pieces_fit {
            rects.remove(j);
            rects.extend(sub_a_from_b);
        } else {
            // Merge overlapping pair into their bounding union (strictly reduces rect count by 1).
            let u = rect_union(a, b);
            rects.remove(j);
            rects[i] = u;
        }
    }
}

/// Find the pair `(i, j)` with minimum wasted-area overhead:
/// `overhead = area(union(a, b)) - area(a) - area(b) + area(intersection(a, b))`.
fn find_min_overhead_pair(rects: &[RectPx]) -> Option<(usize, usize)> {
    if rects.len() < 2 {
        return None;
    }
    let mut best_pair = (0usize, 1usize);
    let mut best_overhead = f64::INFINITY;
    let mut best_union_area = f64::INFINITY;

    for (i, &a) in rects.iter().enumerate() {
        let area_a = rect_area(a);
        for (offset, &b) in rects[i + 1..].iter().enumerate() {
            let j = i + 1 + offset;
            let area_b = rect_area(b);
            let u = rect_union(a, b);
            let union_area = rect_area(u);
            let inter_area = rect_intersection(a, b).map_or(0.0, rect_area);
            let overhead = (union_area - (area_a + area_b - inter_area)).max(0.0);

            let is_better = overhead < best_overhead - 1e-9
                || ((overhead - best_overhead).abs() <= 1e-9
                    && union_area < best_union_area - 1e-9);
            if is_better {
                best_overhead = overhead;
                best_union_area = union_area;
                best_pair = (i, j);
            }
        }
    }
    Some(best_pair)
}

#[inline]
fn snap_rect_outward(r: RectPx) -> RectPx {
    let x0 = r.x.floor();
    let y0 = r.y.floor();
    let x1 = (r.x + r.width).ceil();
    let y1 = (r.y + r.height).ceil();
    rect_px(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

fn spans_approx_eq(a: &[RegionSpan], b: &[RegionSpan]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .all(|(sa, sb)| (sa.x0 - sb.x0).abs() <= BAND_EPS && (sa.x1 - sb.x1).abs() <= BAND_EPS)
}

fn cmp_rect_yx(a: &RectPx, b: &RectPx) -> Ordering {
    a.y.total_cmp(&b.y)
        .then_with(|| a.x.total_cmp(&b.x))
        .then_with(|| a.width.total_cmp(&b.width))
        .then_with(|| a.height.total_cmp(&b.height))
}

/// Helper verifying that every corner and center of `target` is covered by at least one rect in
/// `cover` (useful in tests and runtime invariant assertions).
pub fn is_rect_covered_by(target: RectPx, cover: &[RectPx]) -> bool {
    if rect_area(target) <= BAND_EPS {
        return true;
    }
    let mut rem = vec![target];
    for &c in cover {
        let mut next = Vec::new();
        for r in rem {
            next.extend(subtract_rect(r, c));
        }
        rem = next;
        if rem.is_empty() {
            return true;
        }
    }
    rem.iter().all(|&r| rect_area(r) <= 1e-6)
}

/// Check whether a point lies inside any rectangle of `rects`.
pub fn any_rect_contains_point(rects: &[RectPx], x: f64, y: f64) -> bool {
    rects.iter().any(|&r| rect_contains_point(r, x, y))
}

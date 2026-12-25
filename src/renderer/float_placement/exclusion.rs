//! Exact 2D float exclusion-zone algebra (`FloatExclusionField`).
//!
//! Computes surviving horizontal text lanes via exact 1D interval subtraction across
//! overlapping floats, supporting:
//! - `Square` bounding-box exclusion
//! - `Tight` polygonal outer-hull scanline exclusion
//! - `Through` multi-span concave/hole contour scanline exclusion
//! - `TopAndBottom` full-band skip with `next_clear_y`
//! - `TextFlowSide` side-filtering (`BothSides`, `LeftOnly`, `RightOnly`, `LargestOnly`)
//! - `BehindText` / `InFrontOfText` non-exclusion

use crate::model::shapes::TextFlowSide;
use crate::paint::{PaintPlane, ReplayPlane};
use crate::renderer::float_placement::anchor::{
    ContourPolygon, FloatBox, FloatMargins, FloatWrapMode, GEOM_EPS,
};
use serde::{Deserialize, Serialize};

/// Vertical quantization band size in typographic points (`16 pt`).
pub const EXCLUSION_BAND_HEIGHT_PT: f64 = 16.0;

/// Vertical quantization band size in 96-DPI CSS pixels (`16 pt × 96 / 72 = 21.3333... px`).
/// 64 bits cover `0..1024 pt` (`~1365.3 px`, exceeding A4/Letter/Legal page heights), with
/// bit 0 catching `<= 0` and bit 63 acting as a saturating catch-all for extreme heights.
pub const EXCLUSION_BAND_HEIGHT_PX: f64 = EXCLUSION_BAND_HEIGHT_PT * (96.0 / 72.0);

/// Compute the conservative 64-bit vertical band bitmask for vertical span `[y0, y1]` (in px).
///
/// Guarantees zero false negatives: if `[a0, a1]` overlaps `[b0, b1]` within `GEOM_EPS`, then
/// `(vertical_band_mask(a0, a1) & vertical_band_mask(b0, b1)) != 0`.
#[inline]
pub fn vertical_band_mask(y0: f64, y1: f64) -> u64 {
    if !y0.is_finite() || !y1.is_finite() {
        return u64::MAX;
    }
    let lo = y0.min(y1) - GEOM_EPS;
    let hi = y0.max(y1) + GEOM_EPS;
    let b0 = (lo / EXCLUSION_BAND_HEIGHT_PX).floor().clamp(0.0, 63.0) as u32;
    let b1 = (hi / EXCLUSION_BAND_HEIGHT_PX).floor().clamp(0.0, 63.0) as u32;
    let span = b1 - b0 + 1;
    if span >= 64 {
        u64::MAX
    } else {
        ((1u64 << span) - 1) << b0
    }
}

/// Compute the 64-bit vertical band bitmask for a [`FloatBox`] (`0` for non-excluding floats).
#[inline]
pub fn float_vertical_band_mask(float_box: &FloatBox) -> u64 {
    if !float_box.wrap_mode.excludes_text() {
        return 0;
    }
    let excl = float_box.exclusion_rect();
    vertical_band_mask(excl.y, excl.y + excl.height.max(0.0))
}

/// Page- or column-scoped 2D float exclusion field with O(1) `u64` vertical band bitmask
/// fast-path filtering (`band_mask & float_mask != 0`) before interval subtraction.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FloatExclusionField {
    floats: Vec<FloatBox>,
    /// Per-float 64-bit vertical band occupancy masks (synchronized with `floats`).
    #[serde(default)]
    float_band_masks: Vec<u64>,
    /// Union bitmask of all text-excluding floats in this field for O(1) empty-band skip.
    #[serde(default)]
    field_band_mask: u64,
}

impl FloatExclusionField {
    pub fn new() -> Self {
        Self {
            floats: Vec::new(),
            float_band_masks: Vec::new(),
            field_band_mask: 0,
        }
    }

    pub fn from_floats(floats: Vec<FloatBox>) -> Self {
        let mut field = Self {
            floats,
            float_band_masks: Vec::new(),
            field_band_mask: 0,
        };
        field.rebuild_band_masks();
        field
    }

    /// Recompute all vertical band bitmasks from `self.floats` (useful after deserializing legacy payloads).
    pub fn rebuild_band_masks(&mut self) {
        self.float_band_masks.clear();
        self.float_band_masks.reserve(self.floats.len());
        let mut union = 0u64;
        for f in &self.floats {
            let m = float_vertical_band_mask(f);
            self.float_band_masks.push(m);
            union |= m;
        }
        self.field_band_mask = union;
    }

    pub fn push(&mut self, float_box: FloatBox) {
        let mask = float_vertical_band_mask(&float_box);
        if self.float_band_masks.len() != self.floats.len() {
            self.rebuild_band_masks();
        }
        self.floats.push(float_box);
        self.float_band_masks.push(mask);
        self.field_band_mask |= mask;
    }

    pub fn clear(&mut self) {
        self.floats.clear();
        self.float_band_masks.clear();
        self.field_band_mask = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.floats.is_empty()
    }

    pub fn len(&self) -> usize {
        self.floats.len()
    }

    pub fn floats(&self) -> &[FloatBox] {
        &self.floats
    }

    /// Return the combined 64-bit vertical band occupancy mask of all text-excluding floats.
    #[inline]
    pub fn band_mask(&self) -> u64 {
        if self.float_band_masks.len() == self.floats.len() {
            self.field_band_mask
        } else {
            self.floats
                .iter()
                .fold(0u64, |acc, f| acc | float_vertical_band_mask(f))
        }
    }

    /// Return the precomputed 64-bit vertical band occupancy mask for float `index`.
    #[inline]
    pub fn float_band_mask(&self, index: usize) -> Option<u64> {
        if self.float_band_masks.len() == self.floats.len() {
            self.float_band_masks.get(index).copied()
        } else {
            self.floats.get(index).map(float_vertical_band_mask)
        }
    }

    /// Return all floats assigned to `plane`, sorted stably by `z_order` ascending.
    pub fn z_sorted_for_replay_plane(&self, plane: ReplayPlane) -> Vec<&FloatBox> {
        let mut items: Vec<(usize, &FloatBox)> = self
            .floats
            .iter()
            .enumerate()
            .filter(|(_, f)| f.replay_plane() == plane)
            .collect();
        items.sort_by_key(|(idx, f)| (f.z_order, *idx));
        items.into_iter().map(|(_, f)| f).collect()
    }

    /// Return all floats assigned to Paint IR v2 `plane`, sorted stably by `z_order` ascending.
    pub fn z_sorted_for_paint_plane(&self, plane: PaintPlane) -> Vec<&FloatBox> {
        let mut items: Vec<(usize, &FloatBox)> = self
            .floats
            .iter()
            .enumerate()
            .filter(|(_, f)| f.paint_plane() == plane)
            .collect();
        items.sort_by_key(|(idx, f)| (f.z_order, *idx));
        items.into_iter().map(|(_, f)| f).collect()
    }

    /// Compute the exact sorted, disjoint available horizontal segments `(left, right)`
    /// inside `[band_left, band_right]` for a line occupying vertical band `[y, y + line_height]`,
    /// accelerated by O(1) `u64` band-bitmask pre-filtering.
    pub fn available_segments(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
    ) -> Vec<(f64, f64)> {
        self.available_segments_impl(y, line_height, band_left, band_right, true)
    }

    /// Brute-force unindexed reference query (bypassing band bitmasks) for differential equivalence verification.
    pub fn available_segments_unindexed(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
    ) -> Vec<(f64, f64)> {
        self.available_segments_impl(y, line_height, band_left, band_right, false)
    }

    fn available_segments_impl(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
        use_band_bitmask: bool,
    ) -> Vec<(f64, f64)> {
        if !y.is_finite()
            || !line_height.is_finite()
            || !band_left.is_finite()
            || !band_right.is_finite()
            || band_right <= band_left + GEOM_EPS
        {
            return Vec::new();
        }
        let y0 = y;
        let y1 = y + line_height.max(0.0);
        let mut segments = vec![(band_left, band_right)];

        let masks_ready = use_band_bitmask && self.float_band_masks.len() == self.floats.len();
        let query_mask = if masks_ready {
            let qm = vertical_band_mask(y0, y1);
            if (self.field_band_mask & qm) == 0 {
                // O(1) whole-field fast-path: zero floats overlap this vertical band!
                return segments;
            }
            qm
        } else {
            u64::MAX
        };

        for (idx, float_box) in self.floats.iter().enumerate() {
            if masks_ready && (self.float_band_masks[idx] & query_mask) == 0 {
                // O(1) per-float bitwise AND skip!
                continue;
            }
            if !float_box.wrap_mode.excludes_text() {
                // BehindText / InFrontOfText never exclude text.
                continue;
            }

            let excl = float_box.exclusion_rect();
            let excl_top = excl.y;
            let excl_bottom = excl.y + excl.height;
            let excl_left = excl.x;
            let excl_right = excl.x + excl.width;

            // Vertical intersection check: strictly overlapping [y0, y1] and [excl_top, excl_bottom].
            let vertically_overlaps = if line_height <= GEOM_EPS {
                y0 >= excl_top - GEOM_EPS && y0 < excl_bottom - GEOM_EPS
            } else {
                y1 > excl_top + GEOM_EPS && y0 < excl_bottom - GEOM_EPS
            };
            if !vertically_overlaps {
                continue;
            }

            // Horizontal overlap with the active band.
            if excl_right <= band_left + GEOM_EPS || excl_left >= band_right - GEOM_EPS {
                continue;
            }

            match float_box.wrap_mode {
                FloatWrapMode::BehindText | FloatWrapMode::InFrontOfText => continue,
                FloatWrapMode::TopAndBottom => {
                    // Full-band vertical exclusion: no horizontal lane survives.
                    segments.clear();
                    return segments;
                }
                FloatWrapMode::Square => {
                    let (cut_l, cut_r) = apply_text_flow_side(
                        excl_left,
                        excl_right,
                        band_left,
                        band_right,
                        float_box.text_flow,
                    );
                    subtract_interval(&mut segments, cut_l, cut_r);
                }
                FloatWrapMode::Tight => {
                    let raw_span = float_box
                        .contour
                        .as_ref()
                        .filter(|c| c.is_valid())
                        .and_then(|c| contour_tight_span(c, y0, y1, float_box.outer_margin))
                        .or_else(|| {
                            // If a caption is present outside the contour or no contour exists,
                            // fall back to bounding exclusion rect when vertical band overlaps.
                            if float_box.contour.as_ref().is_some_and(|c| c.is_valid()) {
                                caption_only_span(float_box, y0, y1)
                            } else {
                                Some((excl_left, excl_right))
                            }
                        });

                    if let Some((span_l, span_r)) = raw_span {
                        let (merged_l, merged_r) =
                            merge_with_caption_span(float_box, y0, y1, span_l, span_r);
                        let (cut_l, cut_r) = apply_text_flow_side(
                            merged_l,
                            merged_r,
                            band_left,
                            band_right,
                            float_box.text_flow,
                        );
                        subtract_interval(&mut segments, cut_l, cut_r);
                    }
                }
                FloatWrapMode::Through => {
                    let mut spans = if let Some(contour) =
                        float_box.contour.as_ref().filter(|c| c.is_valid())
                    {
                        contour_through_spans(contour, y0, y1, float_box.outer_margin)
                    } else {
                        vec![(excl_left, excl_right)]
                    };

                    if let Some(cap_span) = caption_only_span(float_box, y0, y1) {
                        spans.push(cap_span);
                        merge_intervals(&mut spans);
                    }

                    if spans.is_empty() {
                        continue;
                    }

                    match float_box.text_flow {
                        TextFlowSide::BothSides => {
                            for (sl, sr) in spans {
                                subtract_interval(&mut segments, sl, sr);
                            }
                        }
                        TextFlowSide::LeftOnly
                        | TextFlowSide::RightOnly
                        | TextFlowSide::LargestOnly => {
                            // Apply side-filtering against the outer envelope of active spans,
                            // while still subtracting every interior span.
                            let min_l = spans.first().map_or(excl_left, |s| s.0);
                            let max_r = spans.last().map_or(excl_right, |s| s.1);
                            let (env_l, env_r) = apply_text_flow_side(
                                min_l,
                                max_r,
                                band_left,
                                band_right,
                                float_box.text_flow,
                            );
                            if env_l < min_l {
                                subtract_interval(&mut segments, env_l, min_l);
                            }
                            if env_r > max_r {
                                subtract_interval(&mut segments, max_r, env_r);
                            }
                            for (sl, sr) in spans {
                                subtract_interval(&mut segments, sl, sr);
                            }
                        }
                    }
                }
            }

            if segments.is_empty() {
                break;
            }
        }

        segments
    }

    /// Filter [`Self::available_segments`] to lanes at least `min_lane_width` wide.
    pub fn viable_segments(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
        min_lane_width: f64,
    ) -> Vec<(f64, f64)> {
        let min_w = min_lane_width.max(GEOM_EPS);
        self.available_segments(y, line_height, band_left, band_right)
            .into_iter()
            .filter(|&(l, r)| (r - l) >= min_w - GEOM_EPS)
            .collect()
    }

    /// Return the earliest vertical coordinate `>= y` where at least one horizontal lane of
    /// width `>= min_lane_width` is available for a line of height `line_height`.
    ///
    /// - For `TopAndBottom` floats overlapping `[cur_y, cur_y + line_height]`, jumps directly
    ///   past `max(zone.bottom)`.
    /// - For blocking `Square`/`Tight`/`Through` floats, steps monotonically to the smallest
    ///   candidate clearance Y strictly greater than `cur_y`.
    pub fn next_clear_y(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
        min_lane_width: f64,
    ) -> Option<f64> {
        if !y.is_finite()
            || !line_height.is_finite()
            || !band_left.is_finite()
            || !band_right.is_finite()
            || band_right - band_left < min_lane_width - GEOM_EPS
        {
            return None;
        }

        let mut cur_y = y;
        let max_steps = self.floats.len().saturating_mul(8).saturating_add(32);
        let masks_ready = self.float_band_masks.len() == self.floats.len();

        for _ in 0..max_steps {
            let y1 = cur_y + line_height.max(0.0);
            let query_mask = if masks_ready {
                let qm = vertical_band_mask(cur_y, y1);
                if (self.field_band_mask & qm) == 0 {
                    // O(1) whole-field fast-path: entire band [cur_y, y1] is clear of all floats!
                    return Some(cur_y);
                }
                qm
            } else {
                u64::MAX
            };

            // Fast path: check overlapping TopAndBottom zones first and skip straight past max bottom.
            let mut top_and_bottom_jump: Option<f64> = None;
            for (idx, f) in self.floats.iter().enumerate() {
                if masks_ready && (self.float_band_masks[idx] & query_mask) == 0 {
                    continue;
                }
                if f.wrap_mode != FloatWrapMode::TopAndBottom {
                    continue;
                }
                let excl = f.exclusion_rect();
                if excl.x + excl.width <= band_left + GEOM_EPS || excl.x >= band_right - GEOM_EPS {
                    continue;
                }
                if y1 > excl.y + GEOM_EPS && cur_y < excl.y + excl.height - GEOM_EPS {
                    let bottom = excl.y + excl.height;
                    top_and_bottom_jump = Some(match top_and_bottom_jump {
                        Some(prev) => prev.max(bottom),
                        None => bottom,
                    });
                }
            }
            if let Some(jump_y) = top_and_bottom_jump
                && jump_y > cur_y + GEOM_EPS
            {
                cur_y = jump_y;
                continue;
            }

            let lanes =
                self.viable_segments(cur_y, line_height, band_left, band_right, min_lane_width);
            if !lanes.is_empty() {
                return Some(cur_y);
            }

            // No viable lane survived at cur_y: advance to the smallest blocking bottom > cur_y.
            let mut next_y: Option<f64> = None;
            for (idx, f) in self.floats.iter().enumerate() {
                if masks_ready && (self.float_band_masks[idx] & query_mask) == 0 {
                    continue;
                }
                if !f.wrap_mode.excludes_text() {
                    continue;
                }
                let excl = f.exclusion_rect();
                if excl.x + excl.width <= band_left + GEOM_EPS || excl.x >= band_right - GEOM_EPS {
                    continue;
                }
                let bottom = excl.y + excl.height;
                if y1 > excl.y + GEOM_EPS && bottom > cur_y + GEOM_EPS {
                    next_y = Some(match next_y {
                        Some(prev) => prev.min(bottom),
                        None => bottom,
                    });
                }
            }

            match next_y {
                Some(ny) if ny > cur_y + GEOM_EPS => cur_y = ny,
                _ => return Some(cur_y),
            }
        }

        Some(cur_y)
    }

    /// Combined helper returning `(clear_y, viable_segments)` for the next placeable line band.
    pub fn find_next_band(
        &self,
        y: f64,
        line_height: f64,
        band_left: f64,
        band_right: f64,
        min_lane_width: f64,
    ) -> Option<(f64, Vec<(f64, f64)>)> {
        let clear_y = self.next_clear_y(y, line_height, band_left, band_right, min_lane_width)?;
        let lanes =
            self.viable_segments(clear_y, line_height, band_left, band_right, min_lane_width);
        if lanes.is_empty() {
            None
        } else {
            Some((clear_y, lanes))
        }
    }
}

/// Apply `TextFlowSide` policy to a horizontal exclusion interval `[ex_l, ex_r]` inside `[band_l, band_r]`.
pub fn apply_text_flow_side(
    ex_l: f64,
    ex_r: f64,
    band_l: f64,
    band_r: f64,
    side: TextFlowSide,
) -> (f64, f64) {
    match side {
        TextFlowSide::BothSides => (ex_l, ex_r),
        TextFlowSide::LeftOnly => (ex_l, band_r.max(ex_r)),
        TextFlowSide::RightOnly => (band_l.min(ex_l), ex_r),
        TextFlowSide::LargestOnly => {
            let left_gap = (ex_l - band_l).max(0.0);
            let right_gap = (band_r - ex_r).max(0.0);
            if left_gap >= right_gap {
                // Keep left side; exclude right side.
                (ex_l, band_r.max(ex_r))
            } else {
                // Keep right side; exclude left side.
                (band_l.min(ex_l), ex_r)
            }
        }
    }
}

/// Exact 1D interval subtraction: removes `[ex_l, ex_r]` from a sorted disjoint list of segments.
pub fn subtract_interval(segments: &mut Vec<(f64, f64)>, ex_l: f64, ex_r: f64) {
    if ex_r <= ex_l + GEOM_EPS || segments.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(segments.len() + 1);
    for &(seg_l, seg_r) in segments.iter() {
        if ex_r <= seg_l + GEOM_EPS || ex_l >= seg_r - GEOM_EPS {
            // Disjoint
            out.push((seg_l, seg_r));
        } else {
            // Left surviving piece
            if ex_l > seg_l + GEOM_EPS {
                out.push((seg_l, ex_l));
            }
            // Right surviving piece
            if ex_r < seg_r - GEOM_EPS {
                out.push((ex_r, seg_r));
            }
        }
    }
    *segments = out;
}

/// Sort and coalesce overlapping/touching 1D intervals.
fn merge_intervals(intervals: &mut Vec<(f64, f64)>) {
    if intervals.len() <= 1 {
        return;
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(intervals.len());
    for (l, r) in intervals.drain(..) {
        if r <= l + GEOM_EPS {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && l <= last.1 + GEOM_EPS
        {
            last.1 = last.1.max(r);
            continue;
        }
        merged.push((l, r));
    }
    *intervals = merged;
}

/// If `float_box` has an attached caption overlapping `[y0, y1]`, return its expanded X-span.
fn caption_only_span(float_box: &FloatBox, y0: f64, y1: f64) -> Option<(f64, f64)> {
    let cap = float_box.caption.as_ref()?;
    let cap_excl = float_box.outer_margin.expand_rect(cap.caption_rect);
    if y1 > cap_excl.y + GEOM_EPS && y0 < cap_excl.y + cap_excl.height - GEOM_EPS {
        Some((cap_excl.x, cap_excl.x + cap_excl.width))
    } else {
        None
    }
}

fn merge_with_caption_span(
    float_box: &FloatBox,
    y0: f64,
    y1: f64,
    span_l: f64,
    span_r: f64,
) -> (f64, f64) {
    if let Some((cl, cr)) = caption_only_span(float_box, y0, y1) {
        (span_l.min(cl), span_r.max(cr))
    } else {
        (span_l, span_r)
    }
}

/// Collect half-open scanline X-crossings of a closed polygon ring at horizontal line `y = scan_y`.
fn ring_scanline_crossings(ring: &[(f64, f64)], scan_y: f64, out: &mut Vec<f64>) {
    let n = ring.len();
    if n < 3 {
        return;
    }
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        // Half-open interval test [min_y, max_y) avoids double-counting shared vertices.
        let crosses = (y0 <= scan_y && scan_y < y1) || (y1 <= scan_y && scan_y < y0);
        if crosses {
            let t = (scan_y - y0) / (y1 - y0);
            out.push(x0 + t * (x1 - x0));
        }
    }
}

/// Compute the tight single outer horizontal span `[min_x - m_l, max_x + m_r]` of `contour`
/// intersected with vertical band `[band_y0, band_y1]` (expanded vertically by `margin.top/bottom`).
pub fn contour_tight_span(
    contour: &ContourPolygon,
    band_y0: f64,
    band_y1: f64,
    margin: FloatMargins,
) -> Option<(f64, f64)> {
    let ring = &contour.outer;
    let n = ring.len();
    if n < 3 {
        return None;
    }
    // Expand the query band vertically by outer_margin so vertical wrap clearance is respected.
    let q_y0 = band_y0 - margin.bottom.max(0.0);
    let q_y1 = band_y1 + margin.top.max(0.0);

    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut hit = false;

    let mut record_x = |x: f64| {
        if x.is_finite() {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            hit = true;
        }
    };

    // 1. Any polygon vertex lying inside [q_y0, q_y1].
    for &(vx, vy) in ring {
        if vy >= q_y0 - GEOM_EPS && vy <= q_y1 + GEOM_EPS {
            record_x(vx);
        }
    }

    // 2. Any edge crossing y = q_y0 or y = q_y1.
    for i in 0..n {
        let (x0, y0) = ring[i];
        let (x1, y1) = ring[(i + 1) % n];
        let dy = y1 - y0;
        if dy.abs() <= GEOM_EPS {
            if y0 >= q_y0 - GEOM_EPS && y0 <= q_y1 + GEOM_EPS {
                record_x(x0);
                record_x(x1);
            }
            continue;
        }
        let lo = y0.min(y1);
        let hi = y0.max(y1);
        for target_y in [q_y0, q_y1] {
            if target_y >= lo - GEOM_EPS && target_y <= hi + GEOM_EPS {
                let t = ((target_y - y0) / dy).clamp(0.0, 1.0);
                record_x(x0 + t * (x1 - x0));
            }
        }
    }

    if !hit {
        return None;
    }
    Some((min_x - margin.left.max(0.0), max_x + margin.right.max(0.0)))
}

/// Compute the conservative union of occupied horizontal spans across `[band_y0, band_y1]`
/// for `FloatWrapMode::Through`, respecting concave bays and interior `holes` via even-odd
/// scanline winding.
pub fn contour_through_spans(
    contour: &ContourPolygon,
    band_y0: f64,
    band_y1: f64,
    margin: FloatMargins,
) -> Vec<(f64, f64)> {
    if !contour.is_valid() {
        return Vec::new();
    }

    let q_y0 = band_y0 - margin.bottom.max(0.0);
    let q_y1 = band_y1 + margin.top.max(0.0);
    if q_y1 <= q_y0 + GEOM_EPS {
        let mut xs = Vec::new();
        ring_scanline_crossings(&contour.outer, q_y0, &mut xs);
        for hole in &contour.holes {
            ring_scanline_crossings(hole, q_y0, &mut xs);
        }
        xs.sort_by(f64::total_cmp);
        let mut spans = Vec::new();
        for pair in xs.as_chunks::<2>().0 {
            spans.push((
                pair[0] - margin.left.max(0.0),
                pair[1] + margin.right.max(0.0),
            ));
        }
        merge_intervals(&mut spans);
        return spans;
    }

    // Collect all critical Y levels inside [q_y0, q_y1] (endpoints + interior vertices).
    let mut crit_ys = vec![q_y0, q_y1];
    for &(_, vy) in &contour.outer {
        if vy > q_y0 + GEOM_EPS && vy < q_y1 - GEOM_EPS {
            crit_ys.push(vy);
        }
    }
    for hole in &contour.holes {
        for &(_, vy) in hole {
            if vy > q_y0 + GEOM_EPS && vy < q_y1 - GEOM_EPS {
                crit_ys.push(vy);
            }
        }
    }
    crit_ys.sort_by(f64::total_cmp);
    crit_ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);

    // Sample the near-top, midpoint, and near-bottom of every critical sub-slab so sloped edges
    // achieve their exact conservative horizontal envelope without leaking across holes/bays.
    let mut sample_ys = Vec::with_capacity(crit_ys.len() * 3);
    for win in crit_ys.windows(2) {
        let a = win[0];
        let b = win[1];
        let span = b - a;
        if span <= 1e-7 {
            continue;
        }
        let eps = (span * 0.01).min(1e-3);
        sample_ys.push(a + eps);
        sample_ys.push(0.5 * (a + b));
        sample_ys.push(b - eps);
    }

    let m_l = margin.left.max(0.0);
    let m_r = margin.right.max(0.0);
    let mut spans = Vec::new();
    let mut xs = Vec::new();

    for sy in sample_ys {
        xs.clear();
        ring_scanline_crossings(&contour.outer, sy, &mut xs);
        for hole in &contour.holes {
            ring_scanline_crossings(hole, sy, &mut xs);
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            if pair[1] > pair[0] + GEOM_EPS {
                spans.push((pair[0] - m_l, pair[1] + m_r));
            }
        }
    }

    merge_intervals(&mut spans);
    spans
}

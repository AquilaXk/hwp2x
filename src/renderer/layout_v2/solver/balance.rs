//! Multi-pass vertical justification (feathering), facing-page spread baseline alignment,
//! and exact multi-column height balancing with footnote & `keep_with_next` constraints
//! (Wave 16, 100% WASM-safe).

use crate::model::FootnotePlacement;
use serde::{Deserialize, Serialize};

const EPS: f64 = 1e-6;

// ============================================================================
// Part 1: Multi-Pass Column & Facing-Page Vertical Justification (Feathering)
// ============================================================================

/// Configuration for multi-pass vertical justification (feathering) of a column or page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalJustifyConfig {
    /// Target vertical height to justify down to (bottom margin in px).
    pub target_height_px: f64,
    /// Acceptable residual distance to bottom margin (px, default `0.5`).
    pub tolerance_px: f64,
    /// Minimum natural fill ratio `original_height / target_height` required before feathering
    /// engages (prevents absurdly stretching a sparsely filled trailing page; default `0.65`).
    pub min_fill_ratio: f64,
    /// Maximum extra space added to any single inter-paragraph gap (px, default `18.0`).
    pub max_para_gap_stretch_px: f64,
    /// Maximum extra leading added between any two consecutive lines within a paragraph (px, default `4.0`).
    pub max_leading_stretch_px: f64,
    /// Relative stretch weight for space immediately preceding a heading (default `1.5`).
    pub heading_before_weight: f64,
    /// Maximum convergence passes (default `4`).
    pub max_passes: usize,
    /// Optional baseline grid pitch in px for facing-page bottom harmonization.
    pub baseline_grid_px: Option<f64>,
    /// Maximum acceptable bottom-margin difference between facing verso/recto pages (px, default `2.0`).
    pub facing_spread_tolerance_px: f64,
}

impl Default for VerticalJustifyConfig {
    fn default() -> Self {
        Self {
            target_height_px: 700.0,
            tolerance_px: 0.5,
            min_fill_ratio: 0.65,
            max_para_gap_stretch_px: 18.0,
            max_leading_stretch_px: 4.0,
            heading_before_weight: 1.5,
            max_passes: 4,
            baseline_grid_px: None,
            facing_spread_tolerance_px: 2.0,
        }
    }
}

/// Input block for vertical justification / feathering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalJustifyBlock {
    pub id: usize,
    /// Natural visual heights of each line inside this block.
    pub line_heights: Vec<f64>,
    /// Space before block (collapsed to `0.0` for the first block at column top).
    pub space_before_px: f64,
    /// Space after block.
    pub space_after_px: f64,
    /// Headings keep `space_after_px` locked so they remain visually bound to following body text.
    pub is_heading: bool,
    /// Whether inter-line leading inside this block may be feathered (false for tables/images/footnotes).
    pub allow_leading_stretch: bool,
    /// When `true`, the gap immediately following this block is locked (no stretch added).
    pub keep_with_next: bool,
}

impl VerticalJustifyBlock {
    /// Natural height of this block's lines alone (without `space_before`/`space_after`).
    pub fn lines_height_px(&self) -> f64 {
        self.line_heights.iter().map(|h| sanitize_nonneg(*h)).sum()
    }

    /// Number of stretchable inter-line intervals inside this block (`line_count - 1`).
    pub fn stretchable_line_intervals(&self) -> usize {
        if self.allow_leading_stretch {
            self.line_heights.len().saturating_sub(1)
        } else {
            0
        }
    }
}

/// Final vertical placement of a single block after multi-pass feathering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JustifiedBlockPlacement {
    pub id: usize,
    /// Top Y offset of this block's first line relative to the column top (after `space_before`).
    pub y_offset_px: f64,
    pub adjusted_space_before_px: f64,
    pub adjusted_space_after_px: f64,
    pub extra_leading_per_line_px: f64,
    /// Total height consumed by this block including its lines and internal feathered leading.
    pub content_height_px: f64,
    /// Y offset of every line relative to column top.
    pub line_y_offsets_px: Vec<f64>,
}

/// Output of [`justify_vertical_column`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerticalJustifyResult {
    pub blocks: Vec<JustifiedBlockPlacement>,
    pub original_height_px: f64,
    pub final_height_px: f64,
    pub target_height_px: f64,
    /// `target_height_px - final_height_px` (positive if short of target, `<= 0` if full/over).
    pub residual_px: f64,
    pub para_gap_added_px: f64,
    pub leading_added_px: f64,
    pub passes_executed: usize,
    pub feathered: bool,
    pub converged_within_tolerance: bool,
}

/// Output of [`justify_facing_pages`] synchronizing left (verso) and right (recto) pages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacingPageJustifyResult {
    pub verso: VerticalJustifyResult,
    pub recto: VerticalJustifyResult,
    pub harmonized_target_px: f64,
    pub spread_bottom_delta_px: f64,
    pub aligned_within_tolerance: bool,
}

#[inline]
fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Compute natural unfeathered height and maximum reachable height (within config stretch caps).
fn compute_vertical_bounds(
    blocks: &[VerticalJustifyBlock],
    config: &VerticalJustifyConfig,
) -> (f64, f64) {
    if blocks.is_empty() {
        return (0.0, 0.0);
    }
    let mut natural = 0.0;
    let mut max_extra = 0.0;
    let max_gap = sanitize_nonneg(config.max_para_gap_stretch_px);
    let max_lead = sanitize_nonneg(config.max_leading_stretch_px);

    for (i, b) in blocks.iter().enumerate() {
        if i > 0 {
            natural += sanitize_nonneg(b.space_before_px);
        }
        natural += b.lines_height_px();
        if i + 1 < blocks.len() {
            natural += sanitize_nonneg(b.space_after_px);
            if !b.is_heading && !b.keep_with_next {
                max_extra += max_gap;
            }
        }
        max_extra += (b.stretchable_line_intervals() as f64) * max_lead;
    }
    (natural, natural + max_extra)
}

/// Weighted water-filling distribution of `budget` across slots with per-slot `(weight, capacity)`.
/// Updates `alloc[i]` in place and returns the total amount actually distributed.
fn water_fill_distribute(
    budget: f64,
    weights: &[f64],
    capacities: &[f64],
    alloc: &mut [f64],
) -> f64 {
    if budget <= EPS || weights.is_empty() {
        return 0.0;
    }
    let mut remaining = budget;
    let mut total_added = 0.0;

    // Up to `weights.len()` iterations guarantees exact water-filling convergence even when some
    // slots saturate their individual capacity cap.
    for _ in 0..weights.len() {
        if remaining <= EPS {
            break;
        }
        let mut active_weight = 0.0;
        for i in 0..weights.len() {
            let cap_left = (capacities[i] - alloc[i]).max(0.0);
            if cap_left > EPS && weights[i] > EPS {
                active_weight += weights[i];
            }
        }
        if active_weight <= EPS {
            break;
        }

        let mut step_added = 0.0;
        let mut any_capped = false;
        for i in 0..weights.len() {
            let cap_left = (capacities[i] - alloc[i]).max(0.0);
            if cap_left <= EPS || weights[i] <= EPS {
                continue;
            }
            let share = remaining * (weights[i] / active_weight);
            if share >= cap_left - EPS {
                alloc[i] = capacities[i];
                step_added += cap_left;
                any_capped = true;
            } else {
                alloc[i] += share;
                step_added += share;
            }
        }
        total_added += step_added;
        remaining = (remaining - step_added).max(0.0);
        if !any_capped || step_added <= EPS {
            break;
        }
    }

    total_added
}

/// Perform multi-pass vertical justification (feathering) of a single column/page to reach
/// `config.target_height_px` smoothly within `config.tolerance_px`.
///
/// Pass ordering:
/// - Pass 1: Distribute vertical slack smoothly across eligible inter-paragraph gaps (weighted,
///   capped by `max_para_gap_stretch_px`, keeping headings bound to following body text).
/// - Pass 2: Distribute any remaining slack uniformly across eligible inter-line leading intervals
///   (capped by `max_leading_stretch_px`).
/// - Pass 3+: Micro-convergence passes up to `config.max_passes` if residual exceeds `tolerance_px`
///   and any headroom remains.
pub fn justify_vertical_column(
    blocks: &[VerticalJustifyBlock],
    config: &VerticalJustifyConfig,
) -> VerticalJustifyResult {
    let target = sanitize_nonneg(config.target_height_px);
    let tol = sanitize_nonneg(config.tolerance_px).max(1e-4);
    let (original_h, _max_h) = compute_vertical_bounds(blocks, config);

    if blocks.is_empty() {
        return VerticalJustifyResult {
            blocks: Vec::new(),
            original_height_px: 0.0,
            final_height_px: 0.0,
            target_height_px: target,
            residual_px: target,
            para_gap_added_px: 0.0,
            leading_added_px: 0.0,
            passes_executed: 0,
            feathered: false,
            converged_within_tolerance: target <= tol,
        };
    }

    let gap_count = blocks.len().saturating_sub(1);
    let mut gap_extra = vec![0.0; gap_count];
    let mut lead_extra_per_block = vec![0.0; blocks.len()];

    let min_fill = config.min_fill_ratio.clamp(0.0, 1.0);
    let initial_slack = target - original_h;
    let should_feather =
        target > EPS && initial_slack > tol && (original_h / target) >= min_fill - EPS;

    let mut passes_executed = 0usize;
    let mut para_gap_added = 0.0;
    let mut leading_added = 0.0;

    if should_feather {
        let max_gap = sanitize_nonneg(config.max_para_gap_stretch_px);
        let max_lead = sanitize_nonneg(config.max_leading_stretch_px);
        let heading_w = config.heading_before_weight.max(0.5);

        let mut gap_weights = vec![0.0; gap_count];
        let mut gap_caps = vec![0.0; gap_count];
        for i in 0..gap_count {
            if !blocks[i].is_heading && !blocks[i].keep_with_next && max_gap > EPS {
                gap_weights[i] = if blocks[i + 1].is_heading {
                    heading_w
                } else {
                    1.0
                };
                gap_caps[i] = max_gap;
            }
        }

        let mut lead_weights = vec![0.0; blocks.len()];
        let mut lead_caps = vec![0.0; blocks.len()];
        for (i, b) in blocks.iter().enumerate() {
            let intervals = b.stretchable_line_intervals();
            if intervals > 0 && max_lead > EPS {
                lead_weights[i] = intervals as f64;
                lead_caps[i] = (intervals as f64) * max_lead;
            }
        }
        let mut lead_total_alloc = vec![0.0; blocks.len()];

        let max_passes = config.max_passes.max(1);
        let mut remaining = initial_slack;

        for pass in 0..max_passes {
            if remaining <= tol * 0.1 {
                break;
            }
            passes_executed = pass + 1;

            // Phase A: Inter-paragraph gap feathering.
            let added_gaps =
                water_fill_distribute(remaining, &gap_weights, &gap_caps, &mut gap_extra);
            para_gap_added += added_gaps;
            remaining = (remaining - added_gaps).max(0.0);

            // Phase B: Inter-line leading feathering when gap budget is exhausted or slack remains.
            if remaining > tol * 0.1 {
                let added_lead = water_fill_distribute(
                    remaining,
                    &lead_weights,
                    &lead_caps,
                    &mut lead_total_alloc,
                );
                leading_added += added_lead;
                remaining = (remaining - added_lead).max(0.0);
            }

            if added_gaps <= EPS && remaining > tol * 0.1 {
                // Both pools saturated; further passes cannot add height.
                let lead_cap_left: f64 = lead_caps
                    .iter()
                    .zip(lead_total_alloc.iter())
                    .map(|(c, a)| (c - a).max(0.0))
                    .sum();
                if lead_cap_left <= EPS {
                    break;
                }
            }
        }

        for (i, b) in blocks.iter().enumerate() {
            let intervals = b.stretchable_line_intervals();
            if intervals > 0 {
                lead_extra_per_block[i] = lead_total_alloc[i] / (intervals as f64);
            }
        }
    }

    // Materialize exact Y offsets for every block and every line.
    let mut placements = Vec::with_capacity(blocks.len());
    let mut cursor_y = 0.0;
    for (i, b) in blocks.iter().enumerate() {
        let base_sb = if i == 0 {
            0.0
        } else {
            sanitize_nonneg(b.space_before_px)
        };
        let extra_before = if i > 0 { gap_extra[i - 1] * 0.5 } else { 0.0 };
        let extra_after = if i < gap_count {
            gap_extra[i] * 0.5
        } else {
            0.0
        };
        let adj_sb = base_sb + extra_before;
        let adj_sa = if i + 1 < blocks.len() {
            sanitize_nonneg(b.space_after_px) + extra_after
        } else {
            0.0
        };

        cursor_y += adj_sb;
        let block_y = cursor_y;
        let extra_lead = lead_extra_per_block[i];
        let mut line_ys = Vec::with_capacity(b.line_heights.len());
        let mut content_h = 0.0;
        for (li, &lh) in b.line_heights.iter().enumerate() {
            if li > 0 {
                cursor_y += extra_lead;
                content_h += extra_lead;
            }
            line_ys.push(cursor_y);
            let h = sanitize_nonneg(lh);
            cursor_y += h;
            content_h += h;
        }
        cursor_y += adj_sa;

        placements.push(JustifiedBlockPlacement {
            id: b.id,
            y_offset_px: block_y,
            adjusted_space_before_px: adj_sb,
            adjusted_space_after_px: adj_sa,
            extra_leading_per_line_px: extra_lead,
            content_height_px: content_h,
            line_y_offsets_px: line_ys,
        });
    }

    let final_h = cursor_y;
    let residual = target - final_h;
    let converged = residual.abs() <= tol || (final_h >= target - tol && final_h <= target + tol);

    VerticalJustifyResult {
        blocks: placements,
        original_height_px: original_h,
        final_height_px: final_h,
        target_height_px: target,
        residual_px: residual,
        para_gap_added_px: para_gap_added,
        leading_added_px: leading_added,
        passes_executed,
        feathered: should_feather && (para_gap_added > EPS || leading_added > EPS),
        converged_within_tolerance: converged,
    }
}

/// Synchronize and vertically justify a pair of facing spread pages (verso/left + recto/right)
/// so their bottom baselines align within `config.facing_spread_tolerance_px`.
pub fn justify_facing_pages(
    verso_blocks: &[VerticalJustifyBlock],
    recto_blocks: &[VerticalJustifyBlock],
    config: &VerticalJustifyConfig,
) -> FacingPageJustifyResult {
    let target = sanitize_nonneg(config.target_height_px);
    let (v_nat, v_max) = compute_vertical_bounds(verso_blocks, config);
    let (r_nat, r_max) = compute_vertical_bounds(recto_blocks, config);

    let min_fill = config.min_fill_ratio.clamp(0.0, 1.0);
    let v_eligible = target > EPS && (v_nat / target) >= min_fill - EPS;
    let r_eligible = target > EPS && (r_nat / target) >= min_fill - EPS;

    // Pick a common harmonized target reachable by both pages when both qualify for feathering:
    // - Ideal target is `config.target_height_px`.
    // - If both can reach `target`, use `target`.
    // - Otherwise, clamp down to the maximum height mutually reachable by both pages (provided it
    //   is at least `max(v_nat, r_nat)`), and optionally snap to `baseline_grid_px`.
    let mut harmonized = target;
    if v_eligible && r_eligible {
        let mutual_upper = v_max.min(r_max).min(target);
        let mutual_lower = v_nat.max(r_nat);
        if mutual_upper >= mutual_lower - EPS {
            harmonized = mutual_upper;
        } else {
            // One page's natural height already exceeds the other's max stretch; aim for target
            // so the shorter page stretches as close as its caps allow.
            harmonized = target;
        }
        if let Some(grid) = config.baseline_grid_px
            && grid.is_finite()
            && grid > EPS
        {
            let snapped = (harmonized / grid).floor() * grid;
            if snapped >= mutual_lower - EPS && snapped > EPS {
                harmonized = snapped;
            }
        }
    }

    let mut synced_cfg = config.clone();
    synced_cfg.target_height_px = harmonized;

    let verso = justify_vertical_column(verso_blocks, &synced_cfg);
    let recto = justify_vertical_column(recto_blocks, &synced_cfg);
    let spread_delta = (verso.final_height_px - recto.final_height_px).abs();
    let aligned = spread_delta <= config.facing_spread_tolerance_px.max(config.tolerance_px) + EPS;

    FacingPageJustifyResult {
        verso,
        recto,
        harmonized_target_px: harmonized,
        spread_bottom_delta_px: spread_delta,
        aligned_within_tolerance: aligned,
    }
}

// ============================================================================
// Part 2: Exact Multi-Column Height Balancing with Footnote & Keep Constraints
// ============================================================================

/// A flow item participating in multi-column height balancing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnBalanceItem {
    pub id: usize,
    /// Visual body height of this item (excluding `space_before` and `space_after`).
    pub height_px: f64,
    /// Leading space before this item (collapses to `0.0` at the top of a column when enabled).
    pub space_before_px: f64,
    /// Trailing space after this item.
    pub space_after_px: f64,
    /// Must remain in the same column as the immediately following item unless the combined
    /// keep-chain exceeds `max_column_height_px`.
    pub keep_with_next: bool,
    /// Height of footnotes anchored inside this item (0.0 if none).
    pub footnote_height_px: f64,
    /// Explicit column break before this item.
    pub force_column_break_before: bool,
}

impl ColumnBalanceItem {
    /// Convenience constructor for a simple item without footnotes or keep flags.
    pub const fn simple(id: usize, height_px: f64) -> Self {
        Self {
            id,
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        }
    }
}

/// Configuration for [`balance_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnBalanceConfig {
    /// Number of columns in the band (`>= 1`).
    pub column_count: usize,
    /// Maximum allowable height of each column in pixels.
    pub max_column_height_px: f64,
    /// Footnote placement policy affecting per-column vs merged vs rightmost height accounting.
    pub footnote_placement: FootnotePlacement,
    /// Separator rule + margin overhead added once whenever a footnote region is non-empty (px).
    pub footnote_separator_height_px: f64,
    /// Collapse `space_before_px` of the first item placed at the top of each column (default `true`).
    pub collapse_space_before_at_column_top: bool,
}

impl Default for ColumnBalanceConfig {
    fn default() -> Self {
        Self {
            column_count: 2,
            max_column_height_px: 700.0,
            footnote_placement: FootnotePlacement::EachColumn,
            footnote_separator_height_px: 12.0,
            collapse_space_before_at_column_top: true,
        }
    }
}

/// Placement summary for a single balanced column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalancedColumn {
    pub column_index: usize,
    /// Original item indices (`0..items.len()`) assigned to this column.
    pub item_indices: Vec<usize>,
    /// Original item IDs assigned to this column.
    pub item_ids: Vec<usize>,
    /// Stacked body height of items in this column (with top `space_before` collapsed if enabled).
    pub body_height_px: f64,
    /// Footnote region height hosted at the bottom of this column (0 in `MergedColumn` mode,
    /// where the merged footnote band spans beneath all columns).
    pub footnote_height_px: f64,
    /// Effective total height `body_height_px + footnote_height_px`.
    pub total_height_px: f64,
}

/// Complete output of [`balance_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnBalanceResult {
    pub columns: Vec<BalancedColumn>,
    /// Height of the merged footnote region spanning below all columns (`MergedColumn` mode only).
    pub merged_footnote_height_px: f64,
    /// Effective per-column maximum height after subtracting any merged footnote band.
    pub effective_max_height_px: f64,
    /// Tallest column height across all columns (`max(col.total_height_px)`).
    pub max_column_height_used_px: f64,
    /// Shortest non-empty column height (`0.0` if all columns are empty).
    pub min_column_height_used_px: f64,
    /// Height imbalance `max_column_height_used_px - min_column_height_used_px`.
    pub height_imbalance_px: f64,
    /// Indices of items that could not fit within `max_column_height_px` and spill to next page.
    pub overflow_item_indices: Vec<usize>,
    /// `true` if an oversized `keep_with_next` chain had to be relaxed for forward progress.
    pub keep_chain_relaxed: bool,
}

/// Indivisible atomic group formed by merging `keep_with_next` runs.
#[derive(Debug, Clone)]
struct AtomicCluster {
    item_start: usize,
    item_end: usize, // exclusive
    /// Body height when placed NOT at column top (includes first item's `space_before_px`).
    body_height_with_sb: f64,
    /// First item's `space_before_px` (subtracted when cluster is first in a column).
    first_space_before: f64,
    /// Last item's `space_after_px` (subtracted if trailing space after last item is ignored?
    /// We keep internal spacing exact; trailing `space_after` of last item in a column is omitted
    /// from column height for crisp bottom alignment!).
    last_space_after: f64,
    /// Sum of footnote heights referenced by items in this cluster.
    footnote_sum: f64,
    /// Explicit column break before this cluster.
    force_break_before: bool,
}

/// Compute exact stacked body height for a contiguous slice of items `items[start..end]`.
fn slice_body_height(
    items: &[ColumnBalanceItem],
    start: usize,
    end: usize,
    collapse_top_sb: bool,
) -> f64 {
    if start >= end {
        return 0.0;
    }
    let mut h = 0.0;
    for (offset, item) in items[start..end].iter().enumerate() {
        if offset > 0 || !collapse_top_sb {
            h += sanitize_nonneg(item.space_before_px);
        }
        h += sanitize_nonneg(item.height_px);
        if start + offset + 1 < end {
            h += sanitize_nonneg(item.space_after_px);
        }
    }
    h
}

/// Group consecutive `keep_with_next` items into atomic clusters, relaxing any chain whose
/// standalone height would exceed `effective_cap`.
fn build_atomic_clusters(
    items: &[ColumnBalanceItem],
    config: &ColumnBalanceConfig,
    effective_cap: f64,
) -> (Vec<AtomicCluster>, bool) {
    let mut clusters = Vec::new();
    let mut relaxed = false;
    let sep = sanitize_nonneg(config.footnote_separator_height_px);

    let mut i = 0;
    while i < items.len() {
        let start = i;
        let mut end = i + 1;
        let mut fn_sum = sanitize_nonneg(items[start].footnote_height_px);

        while end < items.len()
            && items[end - 1].keep_with_next
            && !items[end].force_column_break_before
        {
            let next_fn_sum = fn_sum + sanitize_nonneg(items[end].footnote_height_px);
            let candidate_body = slice_body_height(
                items,
                start,
                end + 1,
                config.collapse_space_before_at_column_top,
            );
            let candidate_fn = match config.footnote_placement {
                FootnotePlacement::EachColumn | FootnotePlacement::RightMostColumn => {
                    if next_fn_sum > EPS {
                        sep + next_fn_sum
                    } else {
                        0.0
                    }
                }
                FootnotePlacement::MergedColumn => 0.0,
            };
            if candidate_body + candidate_fn > effective_cap + EPS {
                relaxed = true;
                break;
            }
            fn_sum = next_fn_sum;
            end += 1;
        }

        let body_with_sb = slice_body_height(items, start, end, false);
        clusters.push(AtomicCluster {
            item_start: start,
            item_end: end,
            body_height_with_sb: body_with_sb,
            first_space_before: sanitize_nonneg(items[start].space_before_px),
            last_space_after: sanitize_nonneg(items[end - 1].space_after_px),
            footnote_sum: fn_sum,
            force_break_before: items[start].force_column_break_before,
        });
        i = end;
    }

    (clusters, relaxed)
}

/// Precomputed prefix sums over clusters for O(1) range height evaluation.
struct ClusterMetrics<'a> {
    clusters: &'a [AtomicCluster],
    /// Cumulative sum of `body_height_with_sb + last_space_after` across clusters `0..i`.
    prefix_full_body: Vec<f64>,
    /// Cumulative sum of `footnote_sum` across clusters `0..i`.
    prefix_fn: Vec<f64>,
    /// Cumulative count of `force_break_before` flags in `0..i`.
    prefix_forced_breaks: Vec<usize>,
    collapse_top_sb: bool,
    footnote_placement: FootnotePlacement,
    sep_h: f64,
    total_fn_area_rightmost: f64,
}

impl<'a> ClusterMetrics<'a> {
    fn new(
        clusters: &'a [AtomicCluster],
        config: &ColumnBalanceConfig,
        total_band_fn_sum: f64,
    ) -> Self {
        let n = clusters.len();
        let mut prefix_full_body = Vec::with_capacity(n + 1);
        let mut prefix_fn = Vec::with_capacity(n + 1);
        let mut prefix_forced_breaks = Vec::with_capacity(n + 1);
        prefix_full_body.push(0.0);
        prefix_fn.push(0.0);
        prefix_forced_breaks.push(0);

        let (mut cb, mut cf, mut cbrk) = (0.0, 0.0, 0usize);
        for c in clusters {
            cb += c.body_height_with_sb + c.last_space_after;
            cf += c.footnote_sum;
            if c.force_break_before {
                cbrk += 1;
            }
            prefix_full_body.push(cb);
            prefix_fn.push(cf);
            prefix_forced_breaks.push(cbrk);
        }

        let sep_h = sanitize_nonneg(config.footnote_separator_height_px);
        let total_fn_area_rightmost = if matches!(
            config.footnote_placement,
            FootnotePlacement::RightMostColumn
        ) && total_band_fn_sum > EPS
        {
            sep_h + total_band_fn_sum
        } else {
            0.0
        };

        Self {
            clusters,
            prefix_full_body,
            prefix_fn,
            prefix_forced_breaks,
            collapse_top_sb: config.collapse_space_before_at_column_top,
            footnote_placement: config.footnote_placement,
            sep_h,
            total_fn_area_rightmost,
        }
    }

    /// Returns `true` if clusters `l..r` contain an internal `force_column_break_before`
    /// (at any index `idx` with `l < idx < r`).
    #[inline]
    fn has_internal_forced_break(&self, l: usize, r: usize) -> bool {
        if r <= l + 1 {
            return false;
        }
        self.prefix_forced_breaks[r] - self.prefix_forced_breaks[l + 1] > 0
    }

    /// Compute `(body_height, footnote_height, total_height)` for placing clusters `l..r` in
    /// column `col_idx` (out of `total_cols`).
    #[inline]
    fn range_heights(
        &self,
        l: usize,
        r: usize,
        col_idx: usize,
        total_cols: usize,
    ) -> (f64, f64, f64) {
        let body = if l >= r {
            0.0
        } else {
            let raw = self.prefix_full_body[r] - self.prefix_full_body[l];
            let trailing_sa = self.clusters[r - 1].last_space_after;
            let leading_sb = if self.collapse_top_sb {
                self.clusters[l].first_space_before
            } else {
                0.0
            };
            (raw - trailing_sa - leading_sb).max(0.0)
        };

        let fn_h = match self.footnote_placement {
            FootnotePlacement::EachColumn => {
                let sum_fn = self.prefix_fn[r] - self.prefix_fn[l];
                if sum_fn > EPS {
                    self.sep_h + sum_fn
                } else {
                    0.0
                }
            }
            FootnotePlacement::MergedColumn => 0.0,
            FootnotePlacement::RightMostColumn => {
                if col_idx + 1 == total_cols {
                    self.total_fn_area_rightmost
                } else {
                    0.0
                }
            }
        };

        (body, fn_h, body + fn_h)
    }
}

/// Solve exact minimax + minimum-variance partition of clusters `0..m` into `k` columns subject to
/// `cap` height limit and internal forced-break constraints.
/// Returns `Some(split_boundaries)` of length `k + 1` (`0 = b[0] <= b[1] <= ... <= b[k] = m`),
/// or `None` if no valid partition fits within `cap`.
fn solve_exact_dp_partition(
    metrics: &ClusterMetrics<'_>,
    m: usize,
    k: usize,
    cap: f64,
    allow_single_overflow: bool,
) -> Option<Vec<usize>> {
    // Ideal mean height for secondary variance tie-breaker.
    let total_est: f64 = (0..m)
        .map(|i| {
            let (b, f, _) = metrics.range_heights(i, i + 1, 0, k);
            b + f
        })
        .sum::<f64>()
        + metrics.total_fn_area_rightmost;
    let ideal_mean = total_est / (k.max(1) as f64);

    // State per `(col_count_used, end_cluster)`: `(max_col_h, variance_score, prev_split)`.
    const INF: f64 = f64::INFINITY;
    let mut dp = vec![vec![(INF, INF, 0usize); m + 1]; k + 1];
    dp[0][0] = (0.0, 0.0, 0);

    for c in 1..=k {
        let col_idx = c - 1;
        for r in 0..=m {
            let mut best_max = INF;
            let mut best_var = INF;
            let mut best_l = 0usize;

            for (l, &(prev_max, prev_var, _)) in dp[c - 1].iter().enumerate().take(r + 1) {
                if !prev_max.is_finite() {
                    continue;
                }
                if metrics.has_internal_forced_break(l, r) {
                    continue;
                }
                let (_body, _fnh, col_h) = metrics.range_heights(l, r, col_idx, k);

                let single_atomic_ok = allow_single_overflow && r == l + 1;
                if col_h > cap + EPS && !single_atomic_ok {
                    continue;
                }

                let cand_max = prev_max.max(col_h);
                // Variance + slight preference against later columns exceeding earlier columns.
                let dev = col_h - ideal_mean;
                let right_bias = (col_idx as f64) * 1e-3 * col_h;
                let cand_var = prev_var + dev * dev + right_bias;

                let better = if (cand_max - best_max).abs() > 0.25 {
                    cand_max < best_max
                } else {
                    cand_var < best_var - 1e-6
                        || ((cand_var - best_var).abs() <= 1e-6 && cand_max < best_max)
                };
                if better {
                    best_max = cand_max;
                    best_var = cand_var;
                    best_l = l;
                }
            }

            if best_max.is_finite() {
                dp[c][r] = (best_max, best_var, best_l);
            }
        }
    }

    if !dp[k][m].0.is_finite() {
        return None;
    }

    let mut bounds = vec![0usize; k + 1];
    bounds[k] = m;
    let mut cur = m;
    for c in (1..=k).rev() {
        let prev = dp[c][cur].2;
        bounds[c - 1] = prev;
        cur = prev;
    }
    Some(bounds)
}

/// Fast greedy feasibility check used for very large cluster counts (`M > 400`) inside minimax
/// binary search.
fn greedy_partition_within_cap(
    metrics: &ClusterMetrics<'_>,
    m: usize,
    k: usize,
    cap: f64,
) -> Option<Vec<usize>> {
    let mut bounds = vec![0usize; k + 1];
    let mut cur = 0usize;
    for c in 0..k {
        let start = cur;
        while cur < m {
            let next = cur + 1;
            if metrics.has_internal_forced_break(start, next) {
                break;
            }
            let (_b, _f, h) = metrics.range_heights(start, next, c, k);
            if h <= cap + EPS {
                cur = next;
            } else {
                break;
            }
        }
        bounds[c + 1] = cur;
    }
    if cur == m {
        // Verify last column with RightMostColumn footnotes fits cap.
        let (_b, _f, last_h) = metrics.range_heights(bounds[k - 1], bounds[k], k - 1, k);
        if last_h <= cap + EPS {
            return Some(bounds);
        }
    }
    None
}

/// Partition `0..m` into `k` balanced columns using exact DP for `m <= 400` and binary-search
/// minimax for oversized bands.
fn partition_clusters(
    metrics: &ClusterMetrics<'_>,
    m: usize,
    k: usize,
    cap: f64,
    allow_single_overflow: bool,
) -> Option<Vec<usize>> {
    if m <= 400 {
        solve_exact_dp_partition(metrics, m, k, cap, allow_single_overflow)
    } else {
        // Binary search on minimum feasible cap `H <= cap`.
        greedy_partition_within_cap(metrics, m, k, cap)?;
        let mut lo = 0.0;
        let mut hi = cap;
        let mut best = greedy_partition_within_cap(metrics, m, k, cap)?;
        for _ in 0..28 {
            let mid = 0.5 * (lo + hi);
            if let Some(part) = greedy_partition_within_cap(metrics, m, k, mid) {
                best = part;
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Some(best)
    }
}

/// Exact multi-column height balancing solver respecting `keep_with_next`, explicit column breaks,
/// top-of-column `space_before` collapsing, and all 3 Hancom footnote placement policies
/// (`EachColumn`, `MergedColumn`, `RightMostColumn`).
pub fn balance_columns(
    items: &[ColumnBalanceItem],
    config: &ColumnBalanceConfig,
) -> ColumnBalanceResult {
    let k = config.column_count.max(1);
    let max_h = sanitize_nonneg(config.max_column_height_px).max(1.0);
    let sep_h = sanitize_nonneg(config.footnote_separator_height_px);

    if items.is_empty() {
        let columns = (0..k)
            .map(|c| BalancedColumn {
                column_index: c,
                item_indices: Vec::new(),
                item_ids: Vec::new(),
                body_height_px: 0.0,
                footnote_height_px: 0.0,
                total_height_px: 0.0,
            })
            .collect();
        return ColumnBalanceResult {
            columns,
            merged_footnote_height_px: 0.0,
            effective_max_height_px: max_h,
            max_column_height_used_px: 0.0,
            min_column_height_used_px: 0.0,
            height_imbalance_px: 0.0,
            overflow_item_indices: Vec::new(),
            keep_chain_relaxed: false,
        };
    }

    // Determine effective per-column height cap (subtracting merged footnote band if active).
    let total_all_fn: f64 = items
        .iter()
        .map(|it| sanitize_nonneg(it.footnote_height_px))
        .sum();
    let initial_merged_fn = if matches!(config.footnote_placement, FootnotePlacement::MergedColumn)
        && total_all_fn > EPS
    {
        sep_h + total_all_fn
    } else {
        0.0
    };
    let mut effective_cap = (max_h - initial_merged_fn).max(1.0);

    let (clusters, keep_chain_relaxed) = build_atomic_clusters(items, config, effective_cap);
    let total_clusters = clusters.len();

    // First attempt to fit all clusters into `k` columns.
    let all_metrics = ClusterMetrics::new(&clusters, config, total_all_fn);
    let (fit_clusters, bounds, final_merged_fn) = if let Some(b) =
        partition_clusters(&all_metrics, total_clusters, k, effective_cap, false)
    {
        (total_clusters, b, initial_merged_fn)
    } else {
        // Band overflows `k` columns: binary-search the largest prefix `1..=total_clusters`
        // that fits cleanly (recomputing merged/rightmost footnote totals for that prefix!).
        let mut lo = 1usize;
        let mut hi = total_clusters;
        let mut best_fit = 0usize;
        let mut best_bounds: Option<Vec<usize>> = None;
        let mut best_merged_fn = 0.0;

        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let prefix_fn_sum: f64 = clusters[..mid].iter().map(|c| c.footnote_sum).sum();
            let merged_fn = if matches!(config.footnote_placement, FootnotePlacement::MergedColumn)
                && prefix_fn_sum > EPS
            {
                sep_h + prefix_fn_sum
            } else {
                0.0
            };
            let cap_mid = (max_h - merged_fn).max(1.0);
            let m_mid = ClusterMetrics::new(&clusters[..mid], config, prefix_fn_sum);
            if let Some(b) = partition_clusters(&m_mid, mid, k, cap_mid, false) {
                best_fit = mid;
                best_bounds = Some(b);
                best_merged_fn = merged_fn;
                lo = mid + 1;
            } else {
                if mid == 0 {
                    break;
                }
                hi = mid - 1;
            }
        }

        if let Some(b) = best_bounds {
            effective_cap = (max_h - best_merged_fn).max(1.0);
            (best_fit, b, best_merged_fn)
        } else {
            // Guaranteed forward progress: place at least cluster 0 even if taller than `max_h`.
            let fn0 = clusters[0].footnote_sum;
            let merged0 = if matches!(config.footnote_placement, FootnotePlacement::MergedColumn)
                && fn0 > EPS
            {
                sep_h + fn0
            } else {
                0.0
            };
            effective_cap = (max_h - merged0).max(1.0);
            let mut b = vec![1usize; k + 1];
            b[0] = 0;
            (1, b, merged0)
        }
    };

    // Materialize `BalancedColumn` outputs.
    let fit_fn_sum: f64 = clusters[..fit_clusters]
        .iter()
        .map(|c| c.footnote_sum)
        .sum();
    let final_metrics = ClusterMetrics::new(&clusters[..fit_clusters], config, fit_fn_sum);

    let mut columns = Vec::with_capacity(k);
    for c in 0..k {
        let cl_l = bounds[c];
        let cl_r = bounds[c + 1];
        let mut item_indices = Vec::new();
        let mut item_ids = Vec::new();
        for cl in &clusters[cl_l..cl_r] {
            for (idx, item) in items
                .iter()
                .enumerate()
                .take(cl.item_end)
                .skip(cl.item_start)
            {
                item_indices.push(idx);
                item_ids.push(item.id);
            }
        }
        let (body_h, fn_h, total_h) = final_metrics.range_heights(cl_l, cl_r, c, k);
        columns.push(BalancedColumn {
            column_index: c,
            item_indices,
            item_ids,
            body_height_px: body_h,
            footnote_height_px: fn_h,
            total_height_px: total_h,
        });
    }

    let overflow_item_indices: Vec<usize> = if fit_clusters < total_clusters {
        let first_overflow_item = clusters[fit_clusters].item_start;
        (first_overflow_item..items.len()).collect()
    } else {
        Vec::new()
    };

    let max_used = columns
        .iter()
        .map(|c| c.total_height_px)
        .fold(0.0_f64, f64::max);
    let min_used = columns
        .iter()
        .filter(|c| !c.item_indices.is_empty() || c.footnote_height_px > EPS)
        .map(|c| c.total_height_px)
        .fold(f64::INFINITY, f64::min);
    let min_used = if min_used.is_finite() { min_used } else { 0.0 };

    ColumnBalanceResult {
        columns,
        merged_footnote_height_px: final_merged_fn,
        effective_max_height_px: effective_cap,
        max_column_height_used_px: max_used,
        min_column_height_used_px: min_used,
        height_imbalance_px: (max_used - min_used).max(0.0),
        overflow_item_indices,
        keep_chain_relaxed,
    }
}

//! Cross-page vertically merged cell content balancer, automatic continuation markers
//! (`"(계속)"`, `"(continued)"`, or custom templates), split-row height redistribution,
//! and footnote-inside-cell bubbling to the bottom of the containing page slice.

use crate::renderer::table_layout::sizing::PositionedTable;
use crate::renderer::table_layout::splitting::{SplitBorderFlags, TablePageSlice};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;

const MERGE_EPS: f64 = 1e-6;

/// Localization and template policy for cross-page continuation markers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ContinuationMarkerStyle {
    /// Korean institutional standard: `"(계속)"` (or `"{label} (계속)"`).
    #[default]
    Korean,
    /// English institutional standard: `"(continued)"` (or `"{label} (continued)"`).
    English,
    /// Korean numbered continuation: `"(계속 {part}/{parts})"`.
    KoreanNumbered,
    /// Custom template supporting `{label}`, `{part}`, `{parts}` placeholders.
    Custom(String),
}

impl ContinuationMarkerStyle {
    /// Format the standalone continuation marker text (without a cell heading label).
    pub fn marker_text(&self, part: usize, total_parts: usize) -> String {
        match self {
            Self::Korean => "(계속)".to_string(),
            Self::English => "(continued)".to_string(),
            Self::KoreanNumbered => format!("(계속 {part}/{total_parts})"),
            Self::Custom(tpl) => tpl
                .replace("{label}", "")
                .replace("{part}", &part.to_string())
                .replace("{parts}", &total_parts.to_string())
                .trim()
                .to_string(),
        }
    }

    /// Format a continuation heading combining an optional cell label with the continuation marker.
    pub fn format_heading(&self, label: &str, part: usize, total_parts: usize) -> String {
        let trimmed = label.trim();
        match self {
            Self::Korean => {
                if trimmed.is_empty() {
                    "(계속)".to_string()
                } else {
                    format!("{trimmed} (계속)")
                }
            }
            Self::English => {
                if trimmed.is_empty() {
                    "(continued)".to_string()
                } else {
                    format!("{trimmed} (continued)")
                }
            }
            Self::KoreanNumbered => {
                if trimmed.is_empty() {
                    format!("(계속 {part}/{total_parts})")
                } else {
                    format!("{trimmed} (계속 {part}/{total_parts})")
                }
            }
            Self::Custom(tpl) => {
                if tpl.contains("{label}") {
                    tpl.replace("{label}", trimmed)
                        .replace("{part}", &part.to_string())
                        .replace("{parts}", &total_parts.to_string())
                        .trim()
                        .to_string()
                } else {
                    let rendered = self.marker_text(part, total_parts);
                    if trimmed.is_empty() {
                        rendered
                    } else {
                        format!("{trimmed} {rendered}")
                    }
                }
            }
        }
    }
}

/// Where continuation markers are injected on split vertically merged cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ContinuationMarkerPlacement {
    /// Inject continuation label at the top of each resumed cell fragment (`part >= 2`).
    #[default]
    TopOfContinuation,
    /// Inject continuation cue at the bottom of each truncated head fragment (`part < total_parts`).
    BottomOfHead,
    /// Inject both bottom-of-head and top-of-continuation cues.
    Both,
}

/// Footnote anchored inside a table cell that must bubble out to the bottom of the page slice
/// containing its anchor line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellFootnote {
    pub footnote_id: u32,
    /// Reference marker shown in text & footnote margin (e.g. `"1)"`, `"주1)"`, `"*"`).
    pub marker: String,
    pub body_text: String,
    /// Measured vertical height (px) required in the page-bottom footnote area.
    pub height_px: f64,
    pub source_cell_index: usize,
    pub source_row: usize,
    /// 0-based visual line index inside `source_cell_index` where the footnote anchor appears.
    pub anchor_line_index: usize,
}

/// A footnote that bubbled out of a table cell onto the bottom of a specific page slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BubbledPageFootnote {
    pub slice_index: usize,
    pub footnote: CellFootnote,
    /// Vertical offset inside the slice's page-bottom footnote region (below separator).
    pub y_in_footnote_area: f64,
}

/// Per-cell content metadata supplied to [`balance_cross_page_merges`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MergedCellContentInput {
    pub cell_index: usize,
    /// Optional cell heading/title prepended to top continuation markers (e.g. `"제1항 사업비"`).
    pub label: String,
    /// Visual paragraph line heights inside this cell.
    pub line_heights: Vec<f64>,
    /// Footnotes anchored inside this cell.
    pub footnotes: Vec<CellFootnote>,
}

/// Configuration for [`balance_cross_page_merges`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossPageMergeConfig {
    pub marker_style: ContinuationMarkerStyle,
    pub marker_placement: ContinuationMarkerPlacement,
    /// Vertical height (px) reserved for a rendered continuation marker banner inside a split cell.
    pub marker_height_px: f64,
    /// Minimum lines preserved on the leading fragment when balancing a multi-page merged cell.
    pub min_orphan_lines: usize,
    /// Minimum lines preserved on the trailing fragment when balancing a multi-page merged cell.
    pub min_widow_lines: usize,
    /// Proportionally balance content lines across all page fragments of a vertically merged cell.
    pub balance_merged_content: bool,
    /// Height of the horizontal footnote separator rule + top spacing at page bottom (px).
    pub footnote_separator_height_px: f64,
    /// Maximum fraction of `page_height_px` allowed for page-bottom bubbled footnotes.
    pub max_footnote_area_ratio: f64,
    /// Whether to close interior horizontal borders at split cuts (`break_cell_separate_line`).
    pub close_split_borders: bool,
}

impl Default for CrossPageMergeConfig {
    fn default() -> Self {
        Self {
            marker_style: ContinuationMarkerStyle::Korean,
            marker_placement: ContinuationMarkerPlacement::TopOfContinuation,
            marker_height_px: 14.0,
            min_orphan_lines: 1,
            min_widow_lines: 1,
            balance_merged_content: true,
            footnote_separator_height_px: 10.0,
            max_footnote_area_ratio: 0.35,
            close_split_borders: false,
        }
    }
}

/// Reason a split row's height was adjusted during cross-page balancing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HeightAdjustmentReason {
    /// Additional height added to accommodate an injected continuation marker.
    ContinuationMarkerAdded,
    /// Row height redistributed so balanced merged-cell lines fit cleanly without clipping.
    MergedContentBalanced,
    /// Page body budget reduced because cell footnotes bubbled to the bottom of the page.
    FootnoteBudgetReserved,
}

/// Diagnostic record of a height adjustment applied during cross-page merge balancing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitRowHeightAdjustment {
    pub slice_index: usize,
    pub row_index: usize,
    pub original_height_px: f64,
    pub adjusted_height_px: f64,
    pub reason: HeightAdjustmentReason,
}

/// Balanced cell fragment inside a [`BalancedPageSlice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalancedCellFragment {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub slice_index: usize,
    /// 1-based fragment sequence index (`1..=total_parts`).
    pub part_index: usize,
    /// Total number of page slices spanned by this cell (`1` if unsplit).
    pub total_parts: usize,
    pub local_rect: RectPx,
    /// Balanced visual line range `[start..end)` painted inside this fragment.
    pub line_range: Range<usize>,
    /// Optional continuation banner painted at the top of resumed fragments (`part_index > 1`).
    pub top_continuation_marker: Option<String>,
    /// Optional continuation cue painted at the bottom of truncated head fragments (`part_index < total_parts`).
    pub bottom_continuation_marker: Option<String>,
    pub border_flags: SplitBorderFlags,
    pub is_repeated_header: bool,
    /// Net height increase applied to this fragment after marker insertion & row redistribution.
    pub height_delta_px: f64,
}

/// One balanced page slice combining table fragments, redistributed heights, and page-bottom footnotes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalancedPageSlice {
    pub slice_index: usize,
    pub row_range: Range<usize>,
    pub repeated_header_rows: usize,
    pub header_height_px: f64,
    pub table_body_height_px: f64,
    pub footnote_area_height_px: f64,
    pub total_used_height_px: f64,
    pub fragments: Vec<BalancedCellFragment>,
    pub bubbled_footnotes: Vec<BubbledPageFootnote>,
    pub row_height_adjustments: Vec<SplitRowHeightAdjustment>,
}

/// Full output of [`balance_cross_page_merges`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrossPageMergeResult {
    pub pages: Vec<BalancedPageSlice>,
    pub total_continued_cells: usize,
    pub total_bubbled_footnotes: usize,
    /// Footnotes that could not fit even on the final page slice due to `max_footnote_area_ratio`.
    pub deferred_footnotes: Vec<CellFootnote>,
}

/// Redistribute height deficit across `spanned_rows` in `row_heights` proportionally to their
/// existing heights (or equally if all zero), returning the total height delta added.
pub fn redistribute_split_row_heights(
    row_heights: &mut [f64],
    spanned_rows: Range<usize>,
    required_height: f64,
    cell_spacing: f64,
) -> f64 {
    let start = spanned_rows.start.min(row_heights.len());
    let end = spanned_rows.end.min(row_heights.len());
    if start >= end {
        return 0.0;
    }
    let span_n = end - start;
    let internal_spacing = 2.0 * cell_spacing.max(0.0) * (span_n.saturating_sub(1) as f64);
    let cur_sum: f64 = row_heights[start..end].iter().sum();
    let cur_total = cur_sum + internal_spacing;
    if required_height <= cur_total + MERGE_EPS {
        return 0.0;
    }
    let deficit = required_height - cur_total;
    if cur_sum > MERGE_EPS {
        for h in &mut row_heights[start..end] {
            *h += deficit * (*h / cur_sum);
        }
    } else {
        let share = deficit / (span_n as f64);
        for h in &mut row_heights[start..end] {
            *h += share;
        }
    }
    deficit
}

/// Bubble footnotes anchored in `slice_index` to the bottom of the page, capping total footnote
/// height at `max_footnote_height_px`. Returns `(placed_footnotes, footnote_area_height_px, overflow)`.
pub fn bubble_cell_footnotes_for_slice(
    slice_index: usize,
    mut candidates: Vec<CellFootnote>,
    separator_height_px: f64,
    max_footnote_height_px: f64,
) -> (Vec<BubbledPageFootnote>, f64, Vec<CellFootnote>) {
    if candidates.is_empty() {
        return (Vec::new(), 0.0, Vec::new());
    }
    candidates.sort_by_key(|f| (f.footnote_id, f.source_row, f.source_cell_index));

    let sep = separator_height_px.max(0.0);
    let cap = max_footnote_height_px.max(0.0);

    let mut placed = Vec::with_capacity(candidates.len());
    let mut overflow = Vec::new();
    let mut used_h = 0.0f64;

    for fn_item in candidates {
        let fh = fn_item.height_px.max(0.0);
        let projected = if placed.is_empty() {
            sep + fh
        } else {
            used_h + fh
        };
        if placed.is_empty() && cap > MERGE_EPS && projected > cap + MERGE_EPS {
            // Always allow at least one footnote if it does not vastly exceed zero budget,
            // unless cap is strictly too small; defer if strictly over cap.
            overflow.push(fn_item);
            continue;
        }
        if !placed.is_empty() && projected > cap + MERGE_EPS {
            overflow.push(fn_item);
            continue;
        }
        let y_in_area = if placed.is_empty() {
            used_h = sep + fh;
            sep
        } else {
            let y = used_h;
            used_h += fh;
            y
        };
        placed.push(BubbledPageFootnote {
            slice_index,
            footnote: fn_item,
            y_in_footnote_area: y_in_area,
        });
    }

    (placed, used_h, overflow)
}

/// Balance vertically merged cells across pre-computed [`TablePageSlice`]s, inject continuation
/// markers (`"(계속)"` / `"(continued)"` / custom), redistribute split-row heights when
/// markers or balanced lines require extra vertical room, and bubble in-cell footnotes to each
/// page slice's bottom footnote area.
pub fn balance_cross_page_merges(
    table: &PositionedTable,
    slices: &[TablePageSlice],
    contents: &[MergedCellContentInput],
    page_height_px: f64,
    config: &CrossPageMergeConfig,
) -> CrossPageMergeResult {
    let content_by_cell: BTreeMap<usize, &MergedCellContentInput> =
        contents.iter().map(|c| (c.cell_index, c)).collect();

    // 1. Index every non-header fragment occurrence per `cell_index` in slice order.
    let mut occurrences: BTreeMap<usize, Vec<(usize, usize)>> = BTreeMap::new();
    for (s_idx, slice) in slices.iter().enumerate() {
        for (f_idx, frag) in slice.cells.iter().enumerate() {
            if !frag.is_repeated_header {
                occurrences
                    .entry(frag.cell_index)
                    .or_default()
                    .push((s_idx, f_idx));
            }
        }
    }

    // 2. For every cell spanning `>= 2` slices, compute balanced line partitions & marker texts.
    //    Map `(slice_index, frag_index) -> (part_index, total_parts, line_range, top_marker, bottom_marker)`.
    type FragmentPlan = (usize, usize, Range<usize>, Option<String>, Option<String>);
    let mut planned: BTreeMap<(usize, usize), FragmentPlan> = BTreeMap::new();
    let mut total_continued_cells = 0usize;

    for (&cell_index, occs) in &occurrences {
        let total_parts = occs.len();
        let content = content_by_cell.get(&cell_index).copied();
        let label = content.map_or("", |c| c.label.as_str());

        if total_parts <= 1 {
            let &(s_idx, f_idx) = &occs[0];
            let orig_range = slices[s_idx].cells[f_idx].line_range.clone();
            let final_range = if orig_range.is_empty() {
                content.map_or(0..0, |c| 0..c.line_heights.len())
            } else {
                orig_range
            };
            planned.insert((s_idx, f_idx), (1, 1, final_range, None, None));
            continue;
        }

        total_continued_cells += 1;

        // Determine continuation markers per part.
        let mut top_markers = Vec::with_capacity(total_parts);
        let mut bot_markers = Vec::with_capacity(total_parts);
        let mut capacities = Vec::with_capacity(total_parts);

        let pad_v = table
            .grid
            .cells
            .get(cell_index)
            .map_or(0.0, |c| c.padding.vert());

        for (p_zero, &(s_idx, f_idx)) in occs.iter().enumerate() {
            let part = p_zero + 1;
            let top_m = if part > 1
                && matches!(
                    config.marker_placement,
                    ContinuationMarkerPlacement::TopOfContinuation
                        | ContinuationMarkerPlacement::Both
                ) {
                Some(config.marker_style.format_heading(label, part, total_parts))
            } else {
                None
            };
            let bot_m = if part < total_parts
                && matches!(
                    config.marker_placement,
                    ContinuationMarkerPlacement::BottomOfHead | ContinuationMarkerPlacement::Both
                ) {
                Some(config.marker_style.marker_text(part, total_parts))
            } else {
                None
            };

            let marker_overhead = (if top_m.is_some() {
                config.marker_height_px.max(0.0)
            } else {
                0.0
            }) + (if bot_m.is_some() {
                config.marker_height_px.max(0.0)
            } else {
                0.0
            });
            let frag_h = slices[s_idx].cells[f_idx].local_rect.height.max(0.0);
            let usable_h = (frag_h - pad_v - marker_overhead).max(1.0);
            capacities.push(usable_h);
            top_markers.push(top_m);
            bot_markers.push(bot_m);
        }

        // Partition lines proportionally across slices if `balance_merged_content` is enabled.
        let line_ranges: Vec<Range<usize>> = if config.balance_merged_content
            && let Some(c) = content
            && !c.line_heights.is_empty()
        {
            partition_lines_proportionally(
                &c.line_heights,
                &capacities,
                config.min_orphan_lines,
                config.min_widow_lines,
            )
        } else {
            occs.iter()
                .map(|&(s_idx, f_idx)| slices[s_idx].cells[f_idx].line_range.clone())
                .collect()
        };

        for (p_zero, &(s_idx, f_idx)) in occs.iter().enumerate() {
            planned.insert(
                (s_idx, f_idx),
                (
                    p_zero + 1,
                    total_parts,
                    line_ranges[p_zero].clone(),
                    top_markers[p_zero].clone(),
                    bot_markers[p_zero].clone(),
                ),
            );
        }
    }

    // 3. Build balanced page slices, redistribute split-row heights, and bubble footnotes.
    let mut pages = Vec::with_capacity(slices.len());
    let mut pending_overflow_footnotes: Vec<CellFootnote> = Vec::new();
    let mut total_bubbled_footnotes = 0usize;
    let max_fn_h = page_height_px.max(0.0) * config.max_footnote_area_ratio.clamp(0.05, 0.85);

    for (s_idx, slice) in slices.iter().enumerate() {
        let mut row_adjustments: Vec<SplitRowHeightAdjustment> = Vec::new();
        let mut slice_fragments: Vec<BalancedCellFragment> = Vec::with_capacity(slice.cells.len());

        // Local row heights for body rows in this slice so height increases redistribute cleanly.
        let slice_row_start = slice.row_range.start;
        let slice_row_end = slice.row_range.end.min(table.row_heights.len());
        let local_row_count = slice_row_end.saturating_sub(slice_row_start);
        let original_local_rows: Vec<f64> = if slice_row_start < slice_row_end {
            table.row_heights[slice_row_start..slice_row_end].to_vec()
        } else {
            Vec::new()
        };
        let mut adjusted_local_rows = original_local_rows.clone();

        // Pass A: determine required height for every non-header fragment in this slice and
        // redistribute any deficit across its covered local rows.
        let mut per_frag_required: Vec<f64> = Vec::with_capacity(slice.cells.len());

        for (f_idx, frag) in slice.cells.iter().enumerate() {
            if frag.is_repeated_header {
                per_frag_required.push(frag.local_rect.height);
                continue;
            }
            let (_, _, line_range, top_m, bot_m) = planned
                .get(&(s_idx, f_idx))
                .cloned()
                .unwrap_or((1, 1, frag.line_range.clone(), None, None));

            let content_lines_h = content_by_cell
                .get(&frag.cell_index)
                .map_or(0.0, |c| sum_line_heights(&c.line_heights, &line_range));
            let pad_v = table
                .grid
                .cells
                .get(frag.cell_index)
                .map_or(0.0, |c| c.padding.vert());
            let marker_h = (if top_m.is_some() {
                config.marker_height_px.max(0.0)
            } else {
                0.0
            }) + (if bot_m.is_some() {
                config.marker_height_px.max(0.0)
            } else {
                0.0
            });

            let needed_h = (content_lines_h + pad_v + marker_h).max(frag.local_rect.height);
            let reason = if needed_h > frag.local_rect.height + MERGE_EPS {
                if marker_h > MERGE_EPS
                    && content_lines_h + pad_v <= frag.local_rect.height + MERGE_EPS
                {
                    Some(HeightAdjustmentReason::ContinuationMarkerAdded)
                } else {
                    Some(HeightAdjustmentReason::MergedContentBalanced)
                }
            } else {
                None
            };

            if let Some(adj_reason) = reason
                && local_row_count > 0
            {
                let cell_r0 = table
                    .grid
                    .cells
                    .get(frag.cell_index)
                    .map_or(frag.origin_row, |c| c.origin_row);
                let cell_r1 = table
                    .grid
                    .cells
                    .get(frag.cell_index)
                    .map_or(frag.origin_row + 1, |c| c.end_row());
                let clamped_r0 = cell_r0.max(slice_row_start);
                let clamped_r1 = cell_r1.min(slice_row_end);
                if clamped_r0 < clamped_r1 {
                    let local_span = (clamped_r0 - slice_row_start)..(clamped_r1 - slice_row_start);
                    let before = adjusted_local_rows[local_span.clone()].to_vec();
                    let delta = redistribute_split_row_heights(
                        &mut adjusted_local_rows,
                        local_span.clone(),
                        needed_h,
                        table.cell_spacing,
                    );
                    if delta > MERGE_EPS {
                        for (offset, old_h) in before.into_iter().enumerate() {
                            let local_r = local_span.start + offset;
                            let new_h = adjusted_local_rows[local_r];
                            if (new_h - old_h).abs() > MERGE_EPS {
                                row_adjustments.push(SplitRowHeightAdjustment {
                                    slice_index: s_idx,
                                    row_index: slice_row_start + local_r,
                                    original_height_px: old_h,
                                    adjusted_height_px: new_h,
                                    reason: adj_reason,
                                });
                            }
                        }
                    }
                }
            }

            per_frag_required.push(needed_h);
        }

        // Compute updated cumulative local row Y positions below repeated header.
        let mut local_row_ys = Vec::with_capacity(local_row_count);
        let mut cur_y = slice.header_height;
        for (idx, &rh) in adjusted_local_rows.iter().enumerate() {
            if idx > 0 {
                cur_y += 2.0 * table.cell_spacing.max(0.0);
            }
            local_row_ys.push(cur_y);
            cur_y += rh.max(0.0);
        }
        let adjusted_body_total_h = if local_row_count > 0 {
            (cur_y - slice.header_height).max(slice.total_height - slice.header_height)
        } else {
            (slice.total_height - slice.header_height).max(0.0)
        };

        // Pass B: emit balanced fragments with updated rectangles & collect cell footnotes.
        let mut slice_footnote_candidates: Vec<CellFootnote> =
            std::mem::take(&mut pending_overflow_footnotes);

        for (f_idx, frag) in slice.cells.iter().enumerate() {
            if frag.is_repeated_header {
                slice_fragments.push(BalancedCellFragment {
                    cell_index: frag.cell_index,
                    origin_row: frag.origin_row,
                    origin_col: frag.origin_col,
                    slice_index: s_idx,
                    part_index: 1,
                    total_parts: 1,
                    local_rect: frag.local_rect,
                    line_range: frag.line_range.clone(),
                    top_continuation_marker: None,
                    bottom_continuation_marker: None,
                    border_flags: frag.border_flags,
                    is_repeated_header: true,
                    height_delta_px: 0.0,
                });
                continue;
            }

            let (part_index, total_parts, line_range, top_m, bot_m) = planned
                .get(&(s_idx, f_idx))
                .cloned()
                .unwrap_or((1, 1, frag.line_range.clone(), None, None));

            let mut rect = frag.local_rect;
            if local_row_count > 0 && !row_adjustments.is_empty() {
                let cell_r0 = table
                    .grid
                    .cells
                    .get(frag.cell_index)
                    .map_or(frag.origin_row, |c| c.origin_row);
                let cell_r1 = table
                    .grid
                    .cells
                    .get(frag.cell_index)
                    .map_or(frag.origin_row + 1, |c| c.end_row());
                let clamped_r0 = cell_r0.max(slice_row_start);
                let clamped_r1 = cell_r1.min(slice_row_end);
                if clamped_r0 < clamped_r1 {
                    let lr0 = clamped_r0 - slice_row_start;
                    let lr1 = clamped_r1 - slice_row_start;
                    let span_h: f64 = adjusted_local_rows[lr0..lr1].iter().sum();
                    let inner_gaps = (lr1 - lr0).saturating_sub(1);
                    let new_h = span_h + 2.0 * table.cell_spacing.max(0.0) * (inner_gaps as f64);
                    rect.y = local_row_ys[lr0];
                    rect.height = new_h.max(per_frag_required[f_idx]);
                }
            } else if per_frag_required[f_idx] > rect.height + MERGE_EPS {
                rect.height = per_frag_required[f_idx];
            }

            let height_delta_px = (rect.height - frag.local_rect.height).max(0.0);

            let mut border_flags = frag.border_flags;
            if total_parts > 1 {
                border_flags.top = part_index == 1 || config.close_split_borders;
                border_flags.bottom = part_index == total_parts || config.close_split_borders;
            }

            // Collect footnotes anchored to lines present in this fragment.
            if let Some(content) = content_by_cell.get(&frag.cell_index) {
                for fn_item in &content.footnotes {
                    let in_range = if !line_range.is_empty() {
                        fn_item.anchor_line_index >= line_range.start
                            && fn_item.anchor_line_index < line_range.end
                    } else {
                        part_index == 1
                    };
                    // Also capture out-of-range footnote anchors on the last part so none are dropped.
                    let trailing_fallback = part_index == total_parts
                        && fn_item.anchor_line_index >= content.line_heights.len()
                        && !content.line_heights.is_empty();
                    if in_range || trailing_fallback {
                        slice_footnote_candidates.push(fn_item.clone());
                    }
                }
            }

            slice_fragments.push(BalancedCellFragment {
                cell_index: frag.cell_index,
                origin_row: frag.origin_row,
                origin_col: frag.origin_col,
                slice_index: s_idx,
                part_index,
                total_parts,
                local_rect: rect,
                line_range,
                top_continuation_marker: top_m,
                bottom_continuation_marker: bot_m,
                border_flags,
                is_repeated_header: false,
                height_delta_px,
            });
        }

        // Pass C: bubble in-cell footnotes to page bottom.
        let (bubbled_footnotes, footnote_area_height_px, overflow_fns) =
            bubble_cell_footnotes_for_slice(
                s_idx,
                slice_footnote_candidates,
                config.footnote_separator_height_px,
                max_fn_h,
            );
        total_bubbled_footnotes += bubbled_footnotes.len();
        pending_overflow_footnotes = overflow_fns;

        let total_used_height_px =
            slice.header_height + adjusted_body_total_h + footnote_area_height_px;
        if footnote_area_height_px > MERGE_EPS
            && page_height_px > MERGE_EPS
            && total_used_height_px > page_height_px + MERGE_EPS
            && let Some(last_row) = slice_row_end.checked_sub(1)
        {
            let orig_h = adjusted_local_rows.last().copied().unwrap_or(0.0);
            let reserved =
                (page_height_px - footnote_area_height_px - slice.header_height).max(0.0);
            row_adjustments.push(SplitRowHeightAdjustment {
                slice_index: s_idx,
                row_index: last_row,
                original_height_px: orig_h,
                adjusted_height_px: reserved.min(orig_h),
                reason: HeightAdjustmentReason::FootnoteBudgetReserved,
            });
        }

        pages.push(BalancedPageSlice {
            slice_index: s_idx,
            row_range: slice.row_range.clone(),
            repeated_header_rows: slice.repeated_header_rows,
            header_height_px: slice.header_height,
            table_body_height_px: adjusted_body_total_h,
            footnote_area_height_px,
            total_used_height_px,
            fragments: slice_fragments,
            bubbled_footnotes,
            row_height_adjustments: row_adjustments,
        });
    }

    CrossPageMergeResult {
        pages,
        total_continued_cells,
        total_bubbled_footnotes,
        deferred_footnotes: pending_overflow_footnotes,
    }
}

/// Partition `line_heights` contiguously across `capacities.len()` fragments proportionally to
/// each fragment's vertical capacity while honoring `min_orphan_lines` and `min_widow_lines`.
fn partition_lines_proportionally(
    line_heights: &[f64],
    capacities: &[f64],
    min_orphan_lines: usize,
    min_widow_lines: usize,
) -> Vec<Range<usize>> {
    let n_parts = capacities.len();
    let n_lines = line_heights.len();
    if n_parts == 0 {
        return Vec::new();
    }
    if n_parts == 1 {
        return std::iter::once(0..n_lines).collect();
    }
    if n_lines == 0 {
        return vec![0..0; n_parts];
    }

    let total_cap: f64 = capacities.iter().map(|c| c.max(1.0)).sum();
    let total_line_h: f64 = line_heights.iter().map(|h| h.max(0.0)).sum();

    let mut ranges = Vec::with_capacity(n_parts);
    let mut cursor = 0usize;
    let mut accum_cap = 0.0f64;
    let mut accum_line_h = 0.0f64;

    for (p, &cap) in capacities.iter().enumerate() {
        if p + 1 == n_parts {
            ranges.push(cursor..n_lines);
            break;
        }
        accum_cap += cap.max(1.0);
        let target_h = total_line_h * (accum_cap / total_cap);

        let remaining_parts_after = n_parts - 1 - p;
        let reserve_tail = if remaining_parts_after == 1 {
            min_widow_lines.min(n_lines.saturating_sub(cursor))
        } else {
            remaining_parts_after.min(n_lines.saturating_sub(cursor))
        };
        let max_end = n_lines.saturating_sub(reserve_tail);
        let min_end = if p == 0 {
            (cursor + min_orphan_lines).min(max_end)
        } else {
            cursor.min(max_end)
        };

        let mut end = cursor;
        while end < max_end {
            let next_h = line_heights[end].max(0.0);
            let before_diff = (target_h - accum_line_h).abs();
            let after_diff = (target_h - (accum_line_h + next_h)).abs();
            if end < min_end
                || accum_line_h + next_h <= target_h + MERGE_EPS
                || after_diff < before_diff
            {
                accum_line_h += next_h;
                end += 1;
            } else {
                break;
            }
        }

        ranges.push(cursor..end);
        cursor = end;
    }

    ranges
}

fn sum_line_heights(line_heights: &[f64], range: &Range<usize>) -> f64 {
    if range.start >= range.end || range.start >= line_heights.len() {
        return 0.0;
    }
    let end = range.end.min(line_heights.len());
    line_heights[range.start..end]
        .iter()
        .map(|h| h.max(0.0))
        .sum()
}

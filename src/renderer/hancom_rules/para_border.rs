//! Hancom Consecutive Identical-Border Paragraph Merging (`connect` / `ignore_margin`).
//!
//! Implements Hancom HWP/OWPML paragraph border & shading rules (`ParaShape.border_connect`
//! = `attr1 bit 28`, `ParaShape.border_ignore_margin` = `attr1 bit 29`, `border_fill_id`,
//! `border_spacing`):
//! - Collapses shared internal top/bottom borders across consecutive paragraphs with identical
//!   `border_fill_id` and `border_connect == true` into a single unified callout box.
//! - Fills inter-paragraph vertical gaps (`space_after` / `space_before`) seamlessly with one
//!   continuous background fill rect.
//! - Honors `border_ignore_margin == true` (extending box X bounds to full column width so
//!   indented child paragraphs share a flush outer frame) vs `border_ignore_margin == false`
//!   (respecting paragraph left/right margins and splitting boxes when margins diverge).
//! - Cleanly splits merged boxes across page or column boundaries with continuation metadata.

use crate::model::{BorderLineStyle, FillBrush, ParaShape, RichBorderEdge, RichBorderFill};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Horizontal alignment tolerance (px) when checking whether two adjacent paragraphs have
/// matching border box X-bounds under `border_ignore_margin == false`.
const HORZ_MATCH_EPSILON_PX: f64 = 0.5;

/// Policy for horizontal edges where a merged callout box splits across a page or column break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PageSplitBorderPolicy {
    /// Leave the split seam open (no bottom border on page N, no top border on page N+1),
    /// matching classic Hancom continuous callout boxes.
    #[default]
    OpenSeam,
    /// Close both halves with their horizontal borders at the page/column boundary.
    ClosedBox,
}

/// Laid-out paragraph geometry input for paragraph-border merging.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParaBorderInput {
    /// Paragraph index in the section/document.
    pub para_index: usize,
    /// 0-based page index where this paragraph fragment sits.
    pub page_index: usize,
    /// 0-based column index on the page.
    pub column_index: usize,
    /// Column content left X (px).
    pub column_x_px: f64,
    /// Column content width (px).
    pub column_width_px: f64,
    /// Top Y of this paragraph's first line (px).
    pub content_top_y_px: f64,
    /// Bottom Y of this paragraph's last line (px).
    pub content_bottom_y_px: f64,
    pub border_fill_id: u16,
    pub border_connect: bool,
    pub border_ignore_margin: bool,
    pub margin_left_px: f64,
    pub margin_right_px: f64,
    pub spacing_left_px: f64,
    pub spacing_right_px: f64,
    pub spacing_top_px: f64,
    pub spacing_bottom_px: f64,
}

impl ParaBorderInput {
    /// Construct a [`ParaBorderInput`] directly from a [`ParaShape`] and laid-out vertical bounds.
    #[allow(clippy::too_many_arguments)]
    pub fn from_para_shape(
        para_index: usize,
        page_index: usize,
        column_index: usize,
        column_x_px: f64,
        column_width_px: f64,
        content_top_y_px: f64,
        content_bottom_y_px: f64,
        para_shape: &ParaShape,
    ) -> Self {
        Self {
            para_index,
            page_index,
            column_index,
            column_x_px,
            column_width_px,
            content_top_y_px,
            content_bottom_y_px,
            border_fill_id: para_shape.border_fill_id,
            border_connect: para_shape.border_connect,
            border_ignore_margin: para_shape.border_ignore_margin,
            margin_left_px: para_shape.margin_left.to_px().max(0.0),
            margin_right_px: para_shape.margin_right.to_px().max(0.0),
            spacing_left_px: para_shape.border_spacing.left.to_px().max(0.0),
            spacing_right_px: para_shape.border_spacing.right.to_px().max(0.0),
            spacing_top_px: para_shape.border_spacing.top.to_px().max(0.0),
            spacing_bottom_px: para_shape.border_spacing.bottom.to_px().max(0.0),
        }
    }

    /// Compute horizontal `(box_x, box_width)` respecting `border_ignore_margin` and `border_spacing`.
    pub fn horizontal_box_bounds(&self) -> (f64, f64) {
        let col_x = self.column_x_px;
        let col_w = self.column_width_px.max(1.0);
        if self.border_ignore_margin {
            (col_x, col_w)
        } else {
            let left = (col_x + self.margin_left_px - self.spacing_left_px).max(col_x);
            let right =
                (col_x + col_w - self.margin_right_px + self.spacing_right_px).min(col_x + col_w);
            (left, (right - left).max(1.0))
        }
    }

    /// Compute vertical `(box_top, box_bottom)` expanding by `spacing_top` / `spacing_bottom`.
    pub fn vertical_box_bounds(&self) -> (f64, f64) {
        let top = (self.content_top_y_px - self.spacing_top_px).min(self.content_top_y_px);
        let bottom =
            (self.content_bottom_y_px + self.spacing_bottom_px).max(self.content_bottom_y_px);
        (top, bottom.max(top))
    }
}

/// Per-paragraph resolved border edge visibility mask (showing collapsed internal edges).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ParaBorderEdgeMask {
    pub para_index: usize,
    /// Index of the owning [`MergedParaBox`] in [`ParaBorderMergeResult::boxes`].
    pub box_index: usize,
    pub draw_top: bool,
    pub draw_bottom: bool,
    pub draw_left: bool,
    pub draw_right: bool,
}

/// Active resolved edges for a unified callout box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResolvedBoxEdges {
    pub top: Option<RichBorderEdge>,
    pub bottom: Option<RichBorderEdge>,
    pub left: Option<RichBorderEdge>,
    pub right: Option<RichBorderEdge>,
}

/// A unified paragraph border & background callout box spanning one or more consecutive paragraphs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MergedParaBox {
    pub page_index: usize,
    pub column_index: usize,
    pub border_fill_id: u16,
    /// Constituent paragraph indices in document order.
    pub para_indices: Vec<usize>,
    /// Unified outer bounding rectangle covering all merged paragraphs and inter-paragraph gaps.
    pub outer_rect: RectPx,
    /// Active borders to stroke (respecting page-split policy).
    pub edges: ResolvedBoxEdges,
    /// Background fill brush for the entire unified box.
    pub fill: FillBrush,
    /// `true` if this box continues a `connect=true` run from the previous page/column.
    pub continued_from_prev_container: bool,
    /// `true` if this box continues a `connect=true` run onto the next page/column.
    pub continues_to_next_container: bool,
    /// `true` if `border_ignore_margin` was active for this box.
    pub ignored_margin: bool,
}

impl MergedParaBox {
    /// Number of paragraphs collapsed into this unified callout box.
    pub fn paragraph_count(&self) -> usize {
        self.para_indices.len()
    }
}

/// Complete output of consecutive paragraph border merging.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ParaBorderMergeResult {
    /// Unified callout boxes ready for background fill + outer border painting.
    pub boxes: Vec<MergedParaBox>,
    /// Per-paragraph edge masks (`draw_top`/`draw_bottom` collapsed on internal shared seams).
    pub per_paragraph_masks: Vec<ParaBorderEdgeMask>,
}

/// Returns `true` when `bf` has at least one visible border stroke or background fill.
pub fn border_fill_is_visible(bf: &RichBorderFill) -> bool {
    !matches!(bf.top.style, BorderLineStyle::None)
        || !matches!(bf.bottom.style, BorderLineStyle::None)
        || !matches!(bf.left.style, BorderLineStyle::None)
        || !matches!(bf.right.style, BorderLineStyle::None)
        || !matches!(bf.fill, FillBrush::None)
}

/// Check whether two consecutive paragraphs qualify to connect into the same logical border run
/// (ignoring page/column boundary, which is checked separately for split continuation flags).
fn can_connect_logically(prev: &ParaBorderInput, curr: &ParaBorderInput) -> bool {
    if prev.border_fill_id == 0 || prev.border_fill_id != curr.border_fill_id {
        return false;
    }
    if !prev.border_connect || !curr.border_connect {
        return false;
    }
    if prev.border_ignore_margin != curr.border_ignore_margin {
        return false;
    }
    let (px, pw) = prev.horizontal_box_bounds();
    let (cx, cw) = curr.horizontal_box_bounds();
    (px - cx).abs() <= HORZ_MATCH_EPSILON_PX && (pw - cw).abs() <= HORZ_MATCH_EPSILON_PX
}

/// Merge consecutive paragraphs sharing identical visible `BorderFill` + `border_connect`
/// into unified callout boxes, collapsing internal top/bottom seams and bridging vertical gaps.
pub fn merge_paragraph_borders(
    inputs: &[ParaBorderInput],
    border_fills: &BTreeMap<u16, RichBorderFill>,
    split_policy: PageSplitBorderPolicy,
) -> ParaBorderMergeResult {
    let mut boxes: Vec<MergedParaBox> = Vec::new();
    let mut per_paragraph_masks: Vec<ParaBorderEdgeMask> = Vec::new();

    // Filter out paragraphs without a visible border/fill, keeping track of adjacency breaks!
    // An intervening borderless paragraph breaks any `border_connect` run.
    let mut active_run: Vec<(usize, &ParaBorderInput, &RichBorderFill)> = Vec::new();

    let flush_run = |run: &mut Vec<(usize, &ParaBorderInput, &RichBorderFill)>,
                     boxes: &mut Vec<MergedParaBox>,
                     masks: &mut Vec<ParaBorderEdgeMask>| {
        if run.is_empty() {
            return;
        }
        // Split the logical connected run into per-(page, column) segments.
        let mut seg_start = 0usize;
        let mut segments: Vec<(usize, usize)> = Vec::new();
        while seg_start < run.len() {
            let page = run[seg_start].1.page_index;
            let col = run[seg_start].1.column_index;
            let mut seg_end = seg_start + 1;
            while seg_end < run.len()
                && run[seg_end].1.page_index == page
                && run[seg_end].1.column_index == col
            {
                seg_end += 1;
            }
            segments.push((seg_start, seg_end));
            seg_start = seg_end;
        }

        let seg_count = segments.len();
        for (seg_idx, (s, e)) in segments.into_iter().enumerate() {
            let slice = &run[s..e];
            let first = slice[0].1;
            let last = slice[slice.len() - 1].1;
            let bf = slice[0].2;

            let continued_from_prev = seg_idx > 0;
            let continues_to_next = seg_idx + 1 < seg_count;

            let (box_x, box_w) = first.horizontal_box_bounds();
            let mut min_top = f64::INFINITY;
            let mut max_bottom = f64::NEG_INFINITY;
            let mut para_indices = Vec::with_capacity(slice.len());

            for &(_, inp, _) in slice {
                let (t, b) = inp.vertical_box_bounds();
                min_top = min_top.min(t);
                max_bottom = max_bottom.max(b);
                para_indices.push(inp.para_index);
            }

            let show_top = match split_policy {
                PageSplitBorderPolicy::OpenSeam => !continued_from_prev,
                PageSplitBorderPolicy::ClosedBox => true,
            };
            let show_bottom = match split_policy {
                PageSplitBorderPolicy::OpenSeam => !continues_to_next,
                PageSplitBorderPolicy::ClosedBox => true,
            };

            let active_edge = |edge: RichBorderEdge, enabled: bool| -> Option<RichBorderEdge> {
                if enabled && !matches!(edge.style, BorderLineStyle::None) {
                    Some(edge)
                } else {
                    None
                }
            };

            let edges = ResolvedBoxEdges {
                top: active_edge(bf.top, show_top),
                bottom: active_edge(bf.bottom, show_bottom),
                left: active_edge(bf.left, true),
                right: active_edge(bf.right, true),
            };

            let box_index = boxes.len();
            let last_idx = slice.len() - 1;
            for (local_i, &(_, inp, _)) in slice.iter().enumerate() {
                let draw_top = local_i == 0 && edges.top.is_some();
                let draw_bottom = local_i == last_idx && edges.bottom.is_some();
                masks.push(ParaBorderEdgeMask {
                    para_index: inp.para_index,
                    box_index,
                    draw_top,
                    draw_bottom,
                    draw_left: edges.left.is_some(),
                    draw_right: edges.right.is_some(),
                });
            }

            let outer_rect = RectPx {
                x: box_x,
                y: min_top,
                width: box_w,
                height: (max_bottom - min_top).max(1.0),
            };

            boxes.push(MergedParaBox {
                page_index: first.page_index,
                column_index: first.column_index,
                border_fill_id: first.border_fill_id,
                para_indices,
                outer_rect,
                edges,
                fill: bf.fill.clone(),
                continued_from_prev_container: continued_from_prev,
                continues_to_next_container: continues_to_next,
                ignored_margin: first.border_ignore_margin && last.border_ignore_margin,
            });
        }

        run.clear();
    };

    for (idx, inp) in inputs.iter().enumerate() {
        let visible_bf = if inp.border_fill_id != 0 {
            border_fills
                .get(&inp.border_fill_id)
                .filter(|bf| border_fill_is_visible(bf))
        } else {
            None
        };

        let Some(bf) = visible_bf else {
            flush_run(&mut active_run, &mut boxes, &mut per_paragraph_masks);
            continue;
        };

        if let Some(&(_, prev_inp, _)) = active_run.last()
            && !can_connect_logically(prev_inp, inp)
        {
            flush_run(&mut active_run, &mut boxes, &mut per_paragraph_masks);
        }
        active_run.push((idx, inp, bf));
    }

    flush_run(&mut active_run, &mut boxes, &mut per_paragraph_masks);

    ParaBorderMergeResult {
        boxes,
        per_paragraph_masks,
    }
}

//! Multi-column layout engine (`ColDef`) supporting:
//! - Equal-width & unequal-width columns (explicit widths/gaps + HWP 5.0 32768 proportional weights)
//! - Column progression directions (`LeftToRight`, `RightToLeft`, `Mirror` for facing pages)
//! - `Newspaper` (sequential flow col 0 -> col N-1 -> next page)
//! - `BalancedNewspaper` (binary-search height balancing so trailing partial columns end evenly)
//! - `Parallel` (side-by-side synchronized row bands across sibling columns)
//! - Explicit column breaks and styled inter-column separator rules (all 18 Hancom border styles)

use crate::model::{
    BorderLineKind, BorderLineStyle, ColDef, ColumnDef, ColumnDirection, ColumnType, RichBorderEdge,
};
use crate::paint::{PaintCommand, PaintOp, ReplayPlane};
use crate::renderer::table_layout::borders::emit_border_edge_commands;
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

const COL_EPS: f64 = 1e-4;

/// Resolved pixel geometry of a single column within a page's content area.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnSpan {
    /// Logical column index (`0..count`) in reading order.
    pub col_index: usize,
    /// Left X coordinate in page pixels.
    pub x_px: f64,
    /// Column width in pixels (always `>= 1.0`).
    pub width_px: f64,
    /// Horizontal gap after this column toward the next visual column.
    pub gap_after_px: f64,
}

impl ColumnSpan {
    pub fn right_px(&self) -> f64 {
        self.x_px + self.width_px
    }
}

/// Complete resolved multi-column geometry for a section or mid-page column band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnGeometry {
    pub column_type: ColumnType,
    pub direction: ColumnDirection,
    /// Logical columns in reading order (`col_index = 0..count`).
    pub columns: Vec<ColumnSpan>,
    /// Inter-column separator X center coordinates (strictly sorted left-to-right, `count - 1` entries).
    pub separator_xs: Vec<f64>,
    pub content_x0: f64,
    pub content_width: f64,
}

impl ColumnGeometry {
    /// Resolve `ColDef` into exact pixel spans for `page_index_0_based` inside `[content_x0, content_x0 + content_width]`.
    pub fn from_col_def(
        col_def: &ColDef,
        content_x0: f64,
        content_width: f64,
        page_index_0_based: usize,
    ) -> Self {
        let count = usize::from(col_def.count.max(1));
        let safe_content_w = if content_width.is_finite() {
            content_width.max(40.0)
        } else {
            400.0
        };
        let safe_x0 = if content_x0.is_finite() {
            content_x0
        } else {
            0.0
        };

        if count == 1 {
            return Self {
                column_type: col_def.column_type,
                direction: col_def.direction,
                columns: vec![ColumnSpan {
                    col_index: 0,
                    x_px: safe_x0,
                    width_px: safe_content_w,
                    gap_after_px: 0.0,
                }],
                separator_xs: Vec::new(),
                content_x0: safe_x0,
                content_width: safe_content_w,
            };
        }

        // Resolve physical left-to-right spans via `ColDef::resolve_column_spans`
        // (supports equal width, explicit `widths`/`gaps`, and HWP 5.0 32768 proportional weights).
        let raw_spans = col_def.resolve_column_spans(HwpUnit::from_px(safe_content_w));
        let mut phys_spans: Vec<(f64, f64)> = raw_spans
            .into_iter()
            .map(|(ox, ow)| (ox.to_px().max(0.0), ow.to_px().max(16.0)))
            .collect();

        // Normalize total span if explicit widths exceed content width wildly? Keep declared widths
        // unless zero/invalid, computing inter-column gaps from adjacent physical edges.
        if phys_spans.len() != count {
            let gap = col_def.gap.to_px().max(0.0);
            let col_w = ((safe_content_w - gap * ((count - 1) as f64)) / (count as f64)).max(16.0);
            phys_spans = (0..count)
                .map(|i| ((i as f64) * (col_w + gap), col_w))
                .collect();
        }

        let mut separator_xs = Vec::with_capacity(count.saturating_sub(1));
        for i in 0..count.saturating_sub(1) {
            let left_edge = safe_x0 + phys_spans[i].0 + phys_spans[i].1;
            let right_edge = safe_x0 + phys_spans[i + 1].0;
            separator_xs.push((left_edge + right_edge) * 0.5);
        }

        let reverse_order = match col_def.direction {
            ColumnDirection::LeftToRight => false,
            ColumnDirection::RightToLeft => true,
            // Facing pages: odd pages (1-based: 1, 3, ...) flow LTR; even pages (2, 4, ...) mirror RTL.
            ColumnDirection::Mirror => (page_index_0_based + 1).is_multiple_of(2),
        };

        let mut columns = Vec::with_capacity(count);
        for logical_idx in 0..count {
            let phys_idx = if reverse_order {
                count - 1 - logical_idx
            } else {
                logical_idx
            };
            let (ox, ow) = phys_spans[phys_idx];
            let gap_after = if phys_idx + 1 < count {
                (phys_spans[phys_idx + 1].0 - (ox + ow)).max(0.0)
            } else {
                0.0
            };
            columns.push(ColumnSpan {
                col_index: logical_idx,
                x_px: safe_x0 + ox,
                width_px: ow,
                gap_after_px: gap_after,
            });
        }

        Self {
            column_type: col_def.column_type,
            direction: col_def.direction,
            columns,
            separator_xs,
            content_x0: safe_x0,
            content_width: safe_content_w,
        }
    }

    /// Convenience constructor from legacy `ColumnDef`.
    pub fn from_legacy(
        col_def: ColumnDef,
        content_x0: f64,
        content_width: f64,
        page_index_0_based: usize,
    ) -> Self {
        let rich = ColDef::from(col_def);
        Self::from_col_def(&rich, content_x0, content_width, page_index_0_based)
    }

    pub fn count(&self) -> usize {
        self.columns.len().max(1)
    }

    pub fn col(&self, idx: usize) -> ColumnSpan {
        self.columns
            .get(idx)
            .copied()
            .unwrap_or_else(|| self.columns[0])
    }

    /// Physical rightmost column (used by `FootnotePlacement::RightMostColumn`).
    pub fn rightmost_column(&self) -> ColumnSpan {
        self.columns
            .iter()
            .copied()
            .max_by(|a, b| a.x_px.total_cmp(&b.x_px))
            .unwrap_or(self.columns[0])
    }
}

/// Flow item placed into a multi-column band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnBandItem {
    /// Caller-supplied index identifying this block/line.
    pub item_index: usize,
    /// Vertical extent of the item in pixels.
    pub height_px: f64,
    /// When `true`, forces a break into the next column before placing this item.
    pub explicit_column_break: bool,
    /// Optional explicit target column for `Parallel` column bands (`None` = sequential/break-driven).
    pub parallel_col: Option<usize>,
}

impl ColumnBandItem {
    pub fn new(item_index: usize, height_px: f64) -> Self {
        Self {
            item_index,
            height_px: height_px.max(0.0),
            explicit_column_break: false,
            parallel_col: None,
        }
    }

    pub fn with_column_break(mut self, brk: bool) -> Self {
        self.explicit_column_break = brk;
        self
    }

    pub fn with_parallel_col(mut self, col: usize) -> Self {
        self.parallel_col = Some(col);
        self
    }
}

/// Computed placement of a single flow item inside a multi-column band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnPlacement {
    pub item_index: usize,
    pub col_index: usize,
    pub x_px: f64,
    pub y_px: f64,
    pub width_px: f64,
    pub height_px: f64,
}

/// Result of laying out one multi-column band on a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnBandResult {
    pub placements: Vec<ColumnPlacement>,
    pub band_top_y: f64,
    pub band_bottom_y: f64,
    /// Column bottom Y for each column `0..count` in this band.
    pub column_bottoms: Vec<f64>,
    /// Index into the input `items` slice of the first item that overflowed this page band, if any.
    pub overflow_start_index: Option<usize>,
}

impl ColumnBandResult {
    pub fn band_height(&self) -> f64 {
        (self.band_bottom_y - self.band_top_y).max(0.0)
    }
}

/// Sequential `Newspaper` column flow: fill column 0 down to `max_bottom_y`, then column 1, etc.
/// Stops and reports `overflow_start_index` when the last column overflows `max_bottom_y`.
pub fn layout_newspaper_columns(
    geom: &ColumnGeometry,
    items: &[ColumnBandItem],
    band_top_y: f64,
    max_bottom_y: f64,
) -> ColumnBandResult {
    let count = geom.count();
    let max_h = (max_bottom_y - band_top_y).max(1.0);
    let mut placements = Vec::with_capacity(items.len());
    let mut col_bottoms = vec![band_top_y; count];
    let mut cur_col = 0usize;
    let mut cur_h = 0.0f64;
    let mut overflow_start_index = None;

    for (idx, item) in items.iter().enumerate() {
        let h = item.height_px.max(0.0);

        if item.explicit_column_break && (cur_h > COL_EPS || cur_col > 0) {
            if cur_col + 1 < count {
                cur_col += 1;
                cur_h = 0.0;
            } else {
                overflow_start_index = Some(idx);
                break;
            }
        }

        if cur_h > COL_EPS && cur_h + h > max_h + COL_EPS {
            if cur_col + 1 < count {
                cur_col += 1;
                cur_h = 0.0;
            } else {
                overflow_start_index = Some(idx);
                break;
            }
        }

        let span = geom.col(cur_col);
        let y = band_top_y + cur_h;
        placements.push(ColumnPlacement {
            item_index: item.item_index,
            col_index: cur_col,
            x_px: span.x_px,
            y_px: y,
            width_px: span.width_px,
            height_px: h,
        });
        cur_h += h;
        col_bottoms[cur_col] = col_bottoms[cur_col].max(band_top_y + cur_h);
    }

    let band_bottom_y = col_bottoms.iter().copied().fold(band_top_y, f64::max);

    ColumnBandResult {
        placements,
        band_top_y,
        band_bottom_y,
        column_bottoms: col_bottoms,
        overflow_start_index,
    }
}

/// Predicate for `BalancedNewspaper` binary search: returns `true` iff all `items` fit into
/// `<= col_count` columns when each column's height budget is `limit_h`.
fn fits_in_balanced_height(items: &[ColumnBandItem], col_count: usize, limit_h: f64) -> bool {
    let mut col = 0usize;
    let mut cur_h = 0.0f64;

    for item in items {
        let h = item.height_px.max(0.0);
        if item.explicit_column_break && cur_h > COL_EPS {
            col += 1;
            if col >= col_count {
                return false;
            }
            cur_h = 0.0;
        }
        if cur_h > COL_EPS && cur_h + h > limit_h + COL_EPS {
            col += 1;
            if col >= col_count {
                return false;
            }
            cur_h = 0.0;
        }
        if h > limit_h + COL_EPS {
            return false;
        }
        cur_h += h;
    }
    true
}

/// `BalancedNewspaper` (`배분 다단`) column layout using binary search to find the minimum
/// balanced band height `H_bal` so trailing partial columns end evenly!
///
/// If all items cannot fit within `max_bottom_y`, behaves like `Newspaper` up to `max_bottom_y`
/// and returns `overflow_start_index` for the next page (where the trailing page band will balance).
pub fn layout_balanced_newspaper_columns(
    geom: &ColumnGeometry,
    items: &[ColumnBandItem],
    band_top_y: f64,
    max_bottom_y: f64,
) -> ColumnBandResult {
    let count = geom.count();
    if items.is_empty() || count <= 1 {
        return layout_newspaper_columns(geom, items, band_top_y, max_bottom_y);
    }

    let max_avail_h = (max_bottom_y - band_top_y).max(1.0);
    // If all items do not even fit inside the full page height, fill page normally and spill tail.
    if !fits_in_balanced_height(items, count, max_avail_h) {
        return layout_newspaper_columns(geom, items, band_top_y, max_bottom_y);
    }

    let total_h: f64 = items.iter().map(|it| it.height_px.max(0.0)).sum();
    let max_item_h: f64 = items
        .iter()
        .map(|it| it.height_px.max(0.0))
        .fold(0.0, f64::max);

    let mut lo = (total_h / (count as f64)).max(max_item_h);
    let mut hi = max_avail_h.min(total_h.max(max_item_h));

    // 32 iterations of binary search converge to < 1e-6 px precision.
    for _ in 0..32 {
        let mid = 0.5 * (lo + hi);
        if fits_in_balanced_height(items, count, mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    let balanced_h = hi + 0.01;
    layout_newspaper_columns(geom, items, band_top_y, band_top_y + balanced_h)
}

/// `Parallel` (`평행 다단`) column layout:
/// Columns stay horizontally synchronized row-by-row.
/// - Items accumulate in the active column of the current row band (`band_y`).
/// - An `explicit_column_break` (or changing `parallel_col`) advances to the sibling column at the
///   exact same `band_y` top baseline.
/// - Wrapping past the last column (or moving to a `parallel_col <= cur_col`) commits the synchronized
///   band and starts the next band at `max(column_bottoms)`!
/// - Stops and sets `overflow_start_index` if a new band would cross `max_bottom_y`.
pub fn layout_parallel_columns(
    geom: &ColumnGeometry,
    items: &[ColumnBandItem],
    band_top_y: f64,
    max_bottom_y: f64,
) -> ColumnBandResult {
    let count = geom.count();
    let mut placements = Vec::with_capacity(items.len());
    let mut col_bottoms = vec![band_top_y; count];

    let mut cur_band_y = band_top_y;
    let mut cur_col = 0usize;
    let mut cur_col_y = vec![band_top_y; count];
    let mut band_has_items = false;
    let mut overflow_start_index = None;

    for (idx, item) in items.iter().enumerate() {
        let h = item.height_px.max(0.0);

        if let Some(target) = item.parallel_col {
            let clamped = target.min(count - 1);
            if band_has_items && clamped < cur_col {
                // Start a new synchronized row band below the tallest column of the previous band.
                let next_band_y = cur_col_y.iter().copied().fold(cur_band_y, f64::max);
                if next_band_y + h > max_bottom_y + COL_EPS && next_band_y > band_top_y + COL_EPS {
                    overflow_start_index = Some(idx);
                    break;
                }
                cur_band_y = next_band_y;
                cur_col_y.fill(cur_band_y);
            }
            cur_col = clamped;
        } else if item.explicit_column_break && band_has_items {
            if cur_col + 1 < count {
                cur_col += 1;
            } else {
                // Completed the last column of this parallel row -> advance to next synchronized band.
                let next_band_y = cur_col_y.iter().copied().fold(cur_band_y, f64::max);
                if next_band_y + h > max_bottom_y + COL_EPS && next_band_y > band_top_y + COL_EPS {
                    overflow_start_index = Some(idx);
                    break;
                }
                cur_band_y = next_band_y;
                cur_col_y.fill(cur_band_y);
                cur_col = 0;
            }
        }

        let item_y = cur_col_y[cur_col];
        if item_y + h > max_bottom_y + COL_EPS && item_y > band_top_y + COL_EPS {
            overflow_start_index = Some(idx);
            break;
        }

        let span = geom.col(cur_col);
        placements.push(ColumnPlacement {
            item_index: item.item_index,
            col_index: cur_col,
            x_px: span.x_px,
            y_px: item_y,
            width_px: span.width_px,
            height_px: h,
        });
        cur_col_y[cur_col] = item_y + h;
        col_bottoms[cur_col] = col_bottoms[cur_col].max(cur_col_y[cur_col]);
        band_has_items = true;
    }

    let band_bottom_y = col_bottoms.iter().copied().fold(band_top_y, f64::max);

    ColumnBandResult {
        placements,
        band_top_y,
        band_bottom_y,
        column_bottoms: col_bottoms,
        overflow_start_index,
    }
}

/// Dispatch to the configured `ColumnType` flow algorithm (`Newspaper`, `BalancedNewspaper`, `Parallel`).
pub fn layout_column_band(
    geom: &ColumnGeometry,
    items: &[ColumnBandItem],
    band_top_y: f64,
    max_bottom_y: f64,
) -> ColumnBandResult {
    match geom.column_type {
        ColumnType::Newspaper => layout_newspaper_columns(geom, items, band_top_y, max_bottom_y),
        ColumnType::BalancedNewspaper => {
            layout_balanced_newspaper_columns(geom, items, band_top_y, max_bottom_y)
        }
        ColumnType::Parallel => layout_parallel_columns(geom, items, band_top_y, max_bottom_y),
    }
}

/// Emit styled Paint IR v2 vertical column separator rules centered in each inter-column gap,
/// spanning strictly `[band_top_y, band_bottom_y]` (never blindly full page height in mid-page bands).
///
/// Supports all 18 Hancom `BorderLineStyle` variants via `emit_border_edge_commands`.
pub fn emit_column_separators(
    geom: &ColumnGeometry,
    separator: &RichBorderEdge,
    band_top_y: f64,
    band_bottom_y: f64,
) -> Vec<PaintCommand> {
    if geom.separator_xs.is_empty()
        || separator.style == BorderLineStyle::None
        || !band_top_y.is_finite()
        || !band_bottom_y.is_finite()
        || band_bottom_y <= band_top_y + COL_EPS
    {
        return Vec::new();
    }

    let mut edge = *separator;
    if edge.width.raw() <= 0 {
        edge.width = HwpUnit::from_mm(0.12);
    }

    let mut out = Vec::new();
    for &sep_x in &geom.separator_xs {
        emit_border_edge_commands(
            sep_x,
            band_top_y,
            sep_x,
            band_bottom_y,
            edge,
            false,
            0.0,
            &mut out,
        );
    }
    out
}

/// Emit legacy v1 `PaintOp::StrokeLine` column separators for backward-compatible `LayoutPage`.
pub fn emit_column_separators_v1(
    geom: &ColumnGeometry,
    separator: &RichBorderEdge,
    band_top_y: f64,
    band_bottom_y: f64,
) -> Vec<(ReplayPlane, PaintOp)> {
    if geom.separator_xs.is_empty()
        || separator.style == BorderLineStyle::None
        || band_bottom_y <= band_top_y + COL_EPS
    {
        return Vec::new();
    }
    let width = separator.width.to_px().clamp(0.5, 4.0);
    let style = separator.style.to_legacy_kind();
    let color = if separator.color == ColorRef::BLACK {
        ColorRef::rgb(148, 163, 184)
    } else {
        separator.color
    };
    geom.separator_xs
        .iter()
        .map(|&sep_x| {
            (
                ReplayPlane::Background,
                PaintOp::StrokeLine {
                    x1: sep_x,
                    y1: band_top_y,
                    x2: sep_x,
                    y2: band_bottom_y,
                    width,
                    color,
                    style: if style == BorderLineKind::None {
                        BorderLineKind::Solid
                    } else {
                        style
                    },
                },
            )
        })
        .collect()
}

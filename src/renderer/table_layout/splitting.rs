//! Multi-page table splitting engine (`CellBreakMode::None`, `RowBreak`, `CellBreak`)
//! with straddling `row_span` continuation support and overflow-guarded `repeat_header`.

use crate::model::table::CellBreakMode;
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::ops::Range;

const SPLIT_EPS: f64 = 1e-6;

/// Laid-out paragraph line heights for a single cell (used by [`CellBreakMode::CellBreak`]
/// to split tall cells cleanly between visual lines without ever cutting mid-line).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CellLineSlice {
    pub line_heights: Vec<f64>,
}

impl CellLineSlice {
    pub fn new(line_heights: Vec<f64>) -> Self {
        Self { line_heights }
    }

    pub fn total_height(&self) -> f64 {
        self.line_heights.iter().copied().filter(|h| *h > 0.0).sum()
    }

    pub fn len(&self) -> usize {
        self.line_heights.len()
    }

    pub fn is_empty(&self) -> bool {
        self.line_heights.is_empty()
    }
}

/// Which edges of a fragment cell should be drawn (used to leave continuation splits open
/// unless Hancom `break_cell_separate_line` / `close_split_borders` is requested).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitBorderFlags {
    pub top: bool,
    pub bottom: bool,
    pub left: bool,
    pub right: bool,
}

impl Default for SplitBorderFlags {
    fn default() -> Self {
        Self {
            top: true,
            bottom: true,
            left: true,
            right: true,
        }
    }
}

/// A single cell (or continuation fragment of a cell) placed inside a [`TablePageSlice`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableFragmentCell {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    /// Bounding rectangle in slice-local coordinates (`y = 0` at top of this page slice).
    pub local_rect: RectPx,
    /// Paragraph line index range `[start..end)` painted inside this fragment.
    pub line_range: Range<usize>,
    /// Vertical scroll offset into the cell's full content (for clipped viewport rendering).
    pub content_y_offset: f64,
    /// `true` if this fragment continues onto the next page (bottom edge was cut).
    pub is_continuation_head: bool,
    /// `true` if this fragment resumes a cell started on an earlier page (top edge was cut).
    pub is_continuation_tail: bool,
    pub border_flags: SplitBorderFlags,
    pub is_repeated_header: bool,
}

/// One page's slice of a split table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TablePageSlice {
    pub slice_index: usize,
    /// Body row range `[start..end)` covered (fully or partially) by this slice.
    pub row_range: Range<usize>,
    /// Number of header rows (`0..repeated_header_rows`) repeated at the top of this slice.
    pub repeated_header_rows: usize,
    /// Height occupied by the repeated header block at the top of this slice.
    pub header_height: f64,
    /// Total height of this slice (repeated header + body rows/fragments).
    pub total_height: f64,
    /// `true` when the very first slice did not fit in `first_page_available_height` and
    /// moved atomically to the top of the next page.
    pub pushed_to_next_page: bool,
    pub cells: Vec<TableFragmentCell>,
}

/// Configuration for [`split_table_across_pages`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitConfig {
    pub break_mode: CellBreakMode,
    pub repeat_header: bool,
    /// Remaining vertical space on the page where the table starts.
    pub first_page_available_height: f64,
    /// Full content height available on every continuation page.
    pub continuation_page_height: f64,
    /// Under `RowBreak`: when `true`, slice straddling `row_span > 1` cells cleanly with
    /// open bottom/top continuation borders; when `false`, pull cut back to keep the
    /// straddling row-span block intact (atomic row group).
    pub row_break_split_straddling_spans: bool,
    /// Hancom `break_cell_separate_line` policy: draw closing horizontal borders at split cuts.
    pub close_split_borders: bool,
    /// Infinite-loop overflow guard: suppress `repeat_header` whenever
    /// `header_height >= max_header_page_ratio * continuation_page_height` (default `0.5`).
    pub max_header_page_ratio: f64,
}

impl Default for SplitConfig {
    fn default() -> Self {
        Self {
            break_mode: CellBreakMode::CellBreak,
            repeat_header: true,
            first_page_available_height: 600.0,
            continuation_page_height: 600.0,
            row_break_split_straddling_spans: false,
            close_split_borders: false,
            max_header_page_ratio: 0.5,
        }
    }
}

/// Complete multi-page split plan produced by [`split_table_across_pages`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSplitResult {
    pub slices: Vec<TablePageSlice>,
    /// Number of contiguous header rows detected (`0..header_row_count`).
    pub header_row_count: usize,
    /// `true` if `config.repeat_header` was requested and headers exist, but repetition was
    /// automatically suppressed because `header_height >= max_header_page_ratio * continuation_page_height`.
    pub header_repeat_suppressed: bool,
}

/// Split a [`PositionedTable`] across one or more pages honoring `CellBreakMode`,
/// straddling `row_span` cells, cell-level line breaks, and guarded `repeat_header`.
pub fn split_table_across_pages(
    table: &PositionedTable,
    cell_lines: &[CellLineSlice],
    config: &SplitConfig,
) -> TableSplitResult {
    let nrows = table.grid.row_count;
    let header_row_count = table.grid.header_row_count();
    let header_h = table.header_height();
    let cont_h = config.continuation_page_height.max(1.0);
    let ratio = config.max_header_page_ratio.clamp(0.05, 0.99);

    let header_repeat_suppressed =
        config.repeat_header && header_row_count > 0 && header_h >= ratio * cont_h - SPLIT_EPS;
    let effective_repeat_header =
        config.repeat_header && header_row_count > 0 && !header_repeat_suppressed;

    // Fast path: empty table or entire table fits on the first page.
    if nrows == 0 || table.total_height <= config.first_page_available_height + SPLIT_EPS {
        return TableSplitResult {
            slices: vec![build_whole_table_slice(table, cell_lines, false)],
            header_row_count,
            header_repeat_suppressed,
        };
    }

    // Mode 1: CellBreakMode::None — atomic move to next page (never split, never loop).
    if config.break_mode == CellBreakMode::None {
        return TableSplitResult {
            slices: vec![build_whole_table_slice(table, cell_lines, true)],
            header_row_count,
            header_repeat_suppressed,
        };
    }

    // Mode 2 & 3: RowBreak and CellBreak.
    let mut slices: Vec<TablePageSlice> = Vec::new();
    let mut cur_row = 0usize;
    let mut is_first_page = true;
    let mut pushed_first_slice = false;

    // Per-cell line cursor for CellBreak continuation of a partially-emitted row.
    // Maps cell_index -> (next_line_idx, consumed_content_height).
    let mut partial_row_state: Option<PartialRowContinuation> = None;

    let max_pages = nrows.saturating_mul(64).saturating_add(128);
    for _ in 0..max_pages {
        if cur_row >= nrows && partial_row_state.is_none() {
            break;
        }

        let slice_index = slices.len();
        let raw_budget = if is_first_page {
            config.first_page_available_height
        } else {
            cont_h
        };

        let attach_header =
            effective_repeat_header && slice_index >= 1 && cur_row >= header_row_count;
        let rep_header_rows = if attach_header { header_row_count } else { 0 };
        let rep_header_h = if attach_header { header_h } else { 0.0 };

        let body_budget = (raw_budget - rep_header_h).max(0.0);

        let mut slice_cells: Vec<TableFragmentCell> = Vec::new();
        let mut cursor_y = 0.0;

        if attach_header {
            emit_repeated_header_cells(table, cell_lines, header_row_count, &mut slice_cells);
            cursor_y = rep_header_h;
        }

        // First, if we have a pending partial row from a previous CellBreak split, drain it here.
        if let Some(mut pending) = partial_row_state.take() {
            let row_idx = pending.row_index;
            let (frag_h, still_remaining) = emit_cell_break_row_fragment(
                table,
                cell_lines,
                row_idx,
                cursor_y,
                body_budget,
                &mut pending,
                config.close_split_borders,
                true, // guarantee at least one line progresses on a fresh continuation page
                &mut slice_cells,
            );
            cursor_y += frag_h;

            if still_remaining {
                // Still more lines left in this tall row — close this slice and continue on next page.
                partial_row_state = Some(pending);
                slices.push(TablePageSlice {
                    slice_index,
                    row_range: row_idx..row_idx + 1,
                    repeated_header_rows: rep_header_rows,
                    header_height: rep_header_h,
                    total_height: cursor_y,
                    pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                    cells: slice_cells,
                });
                is_first_page = false;
                continue;
            } else {
                // Finished the partial row! Advance cur_row past it and see if more rows fit below.
                cur_row = row_idx + 1;
                let rem_budget = (raw_budget - cursor_y).max(0.0);
                let extra_end = accumulate_fitting_rows(
                    table,
                    cur_row,
                    rem_budget,
                    config.break_mode == CellBreakMode::RowBreak
                        && !config.row_break_split_straddling_spans,
                );
                if extra_end > cur_row {
                    let body_h = emit_row_range_cells(
                        table,
                        cell_lines,
                        cur_row,
                        extra_end,
                        cursor_y,
                        config.close_split_borders,
                        &mut slice_cells,
                    );
                    cursor_y += body_h;
                    let start_r = row_idx;
                    cur_row = extra_end;
                    slices.push(TablePageSlice {
                        slice_index,
                        row_range: start_r..cur_row,
                        repeated_header_rows: rep_header_rows,
                        header_height: rep_header_h,
                        total_height: cursor_y,
                        pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                        cells: slice_cells,
                    });
                } else {
                    slices.push(TablePageSlice {
                        slice_index,
                        row_range: row_idx..row_idx + 1,
                        repeated_header_rows: rep_header_rows,
                        header_height: rep_header_h,
                        total_height: cursor_y,
                        pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                        cells: slice_cells,
                    });
                }
                is_first_page = false;
                continue;
            }
        }

        // Accumulate as many whole rows as fit in `body_budget`.
        let atomic_spans = config.break_mode == CellBreakMode::RowBreak
            && !config.row_break_split_straddling_spans;
        let mut end_row = accumulate_fitting_rows(table, cur_row, body_budget, atomic_spans);

        // If 0 whole rows fit on the first page, check if CellBreak can split row 0 into remaining space,
        // or if we should push to the top of the next page.
        if end_row == cur_row {
            if config.break_mode == CellBreakMode::CellBreak && body_budget > SPLIT_EPS {
                let mut pending = PartialRowContinuation::new(table, cur_row);
                let row_idx = pending.row_index;
                let (frag_h, still_remaining) = emit_cell_break_row_fragment(
                    table,
                    cell_lines,
                    cur_row,
                    cursor_y,
                    body_budget,
                    &mut pending,
                    config.close_split_borders,
                    !is_first_page, // force progress if we are already on a fresh page
                    &mut slice_cells,
                );
                if frag_h > SPLIT_EPS {
                    cursor_y += frag_h;
                    if still_remaining {
                        partial_row_state = Some(pending);
                    } else {
                        cur_row += 1;
                    }
                    slices.push(TablePageSlice {
                        slice_index,
                        row_range: row_idx..row_idx + 1,
                        repeated_header_rows: rep_header_rows,
                        header_height: rep_header_h,
                        total_height: cursor_y,
                        pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                        cells: slice_cells,
                    });
                    is_first_page = false;
                    continue;
                }
            }

            if is_first_page && cont_h > config.first_page_available_height + SPLIT_EPS {
                // Retry at the top of a fresh page before forcing anything.
                is_first_page = false;
                pushed_first_slice = true;
                continue;
            }

            // On a fresh page where even a single row exceeds full page height:
            if config.break_mode == CellBreakMode::CellBreak {
                let mut pending = PartialRowContinuation::new(table, cur_row);
                let row_idx = pending.row_index;
                let (frag_h, still_remaining) = emit_cell_break_row_fragment(
                    table,
                    cell_lines,
                    cur_row,
                    cursor_y,
                    body_budget,
                    &mut pending,
                    config.close_split_borders,
                    true,
                    &mut slice_cells,
                );
                cursor_y += frag_h;
                if still_remaining {
                    partial_row_state = Some(pending);
                } else {
                    cur_row += 1;
                }
                slices.push(TablePageSlice {
                    slice_index,
                    row_range: row_idx..row_idx + 1,
                    repeated_header_rows: rep_header_rows,
                    header_height: rep_header_h,
                    total_height: cursor_y,
                    pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                    cells: slice_cells,
                });
                is_first_page = false;
                continue;
            } else {
                // RowBreak: force at least 1 row (or the smallest atomic span block if it fits,
                // otherwise 1 row sliced) to guarantee forward pagination progress!
                end_row = (cur_row + 1).min(nrows);
            }
        }

        // Emit the accumulated whole rows [cur_row..end_row).
        let emitted_h = emit_row_range_cells(
            table,
            cell_lines,
            cur_row,
            end_row,
            cursor_y,
            config.close_split_borders,
            &mut slice_cells,
        );
        cursor_y += emitted_h;
        let slice_start = cur_row;
        cur_row = end_row;

        // Under CellBreak: if there is still meaningful remaining height on this page and a
        // next row exists, attempt to place the head lines of `cur_row` onto this page too!
        if config.break_mode == CellBreakMode::CellBreak && cur_row < nrows {
            let rem_budget = (raw_budget - cursor_y).max(0.0);
            if rem_budget > SPLIT_EPS && !row_has_straddling_entry_from_earlier(table, cur_row) {
                let mut pending = PartialRowContinuation::new(table, cur_row);
                let (frag_h, still_remaining) = emit_cell_break_row_fragment(
                    table,
                    cell_lines,
                    cur_row,
                    cursor_y,
                    rem_budget,
                    &mut pending,
                    config.close_split_borders,
                    false, // don't force if zero lines fit
                    &mut slice_cells,
                );
                if frag_h > SPLIT_EPS {
                    cursor_y += frag_h;
                    if still_remaining {
                        partial_row_state = Some(pending);
                        slices.push(TablePageSlice {
                            slice_index,
                            row_range: slice_start..cur_row + 1,
                            repeated_header_rows: rep_header_rows,
                            header_height: rep_header_h,
                            total_height: cursor_y,
                            pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                            cells: slice_cells,
                        });
                        is_first_page = false;
                        continue;
                    } else {
                        cur_row += 1;
                    }
                }
            }
        }

        slices.push(TablePageSlice {
            slice_index,
            row_range: slice_start..cur_row,
            repeated_header_rows: rep_header_rows,
            header_height: rep_header_h,
            total_height: cursor_y,
            pushed_to_next_page: slice_index == 0 && pushed_first_slice,
            cells: slice_cells,
        });
        is_first_page = false;
    }

    TableSplitResult {
        slices,
        header_row_count,
        header_repeat_suppressed,
    }
}

/// Build a single atomic slice containing the entire table without splitting.
fn build_whole_table_slice(
    table: &PositionedTable,
    cell_lines: &[CellLineSlice],
    pushed_to_next_page: bool,
) -> TablePageSlice {
    let mut cells = Vec::with_capacity(table.grid.cells.len());
    for cell in &table.grid.cells {
        let rect = table.cell_rects[cell.cell_index];
        let line_cnt = cell_lines
            .get(cell.cell_index)
            .map_or(0, CellLineSlice::len);
        cells.push(TableFragmentCell {
            cell_index: cell.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            local_rect: rect,
            line_range: 0..line_cnt,
            content_y_offset: 0.0,
            is_continuation_head: false,
            is_continuation_tail: false,
            border_flags: SplitBorderFlags::default(),
            is_repeated_header: false,
        });
    }
    TablePageSlice {
        slice_index: 0,
        row_range: 0..table.grid.row_count,
        repeated_header_rows: 0,
        header_height: 0.0,
        total_height: table.total_height,
        pushed_to_next_page,
        cells,
    }
}

/// Emit repeated header cells `0..header_row_count` at the top (`y = 0`) of a continuation slice.
fn emit_repeated_header_cells(
    table: &PositionedTable,
    cell_lines: &[CellLineSlice],
    header_row_count: usize,
    out: &mut Vec<TableFragmentCell>,
) {
    let base_y = table.row_y(0);
    for cell in &table.grid.cells {
        if cell.origin_row >= header_row_count {
            continue;
        }
        let mut rect = table.cell_rects[cell.cell_index];
        rect.y -= base_y;
        // Clamp header cells that might span past header_row_count.
        let max_h = table.rows_span_height(cell.origin_row, header_row_count.min(cell.end_row()));
        rect.height = rect.height.min(max_h);
        let line_cnt = cell_lines
            .get(cell.cell_index)
            .map_or(0, CellLineSlice::len);
        out.push(TableFragmentCell {
            cell_index: cell.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            local_rect: rect,
            line_range: 0..line_cnt,
            content_y_offset: 0.0,
            is_continuation_head: false,
            is_continuation_tail: false,
            border_flags: SplitBorderFlags::default(),
            is_repeated_header: true,
        });
    }
}

/// Greedily find the largest `end_row` (`start_row..=nrows`) whose cumulative height fits in `budget`.
///
/// When `keep_straddling_spans_intact` is true, pulls `end_row` back to avoid cutting through
/// any `row_span > 1` cell that starts at/after `start_row` and extends beyond `end_row`.
fn accumulate_fitting_rows(
    table: &PositionedTable,
    start_row: usize,
    budget: f64,
    keep_straddling_spans_intact: bool,
) -> usize {
    let nrows = table.grid.row_count;
    let mut end_row = start_row;
    while end_row < nrows {
        let next_h = table.rows_span_height(start_row, end_row + 1);
        if next_h <= budget + SPLIT_EPS {
            end_row += 1;
        } else {
            break;
        }
    }

    if keep_straddling_spans_intact && end_row > start_row && end_row < nrows {
        // Pull cut line upward past any straddling row_span cell whose origin_row >= start_row.
        let mut adjusted = end_row;
        loop {
            let mut pulled = adjusted;
            for cell in &table.grid.cells {
                if cell.row_span > 1 && cell.origin_row >= start_row && cell.straddles_row(adjusted)
                {
                    pulled = pulled.min(cell.origin_row);
                }
            }
            if pulled < adjusted {
                adjusted = pulled;
            } else {
                break;
            }
        }
        // Only apply pull-back if it keeps at least one row OR if the straddling block starts
        // at start_row (meaning pulling back to start_row signals caller to defer/force cleanly).
        end_row = adjusted;
    }

    end_row
}

fn row_has_straddling_entry_from_earlier(table: &PositionedTable, row: usize) -> bool {
    table
        .grid
        .cells
        .iter()
        .any(|c| c.row_span > 1 && c.origin_row < row && c.end_row() > row)
}

/// Emit all cells intersecting `[start_row..end_row)`, cleanly slicing any `row_span > 1` cell
/// that straddles `start_row` (tail continuation) or `end_row` (head continuation).
fn emit_row_range_cells(
    table: &PositionedTable,
    cell_lines: &[CellLineSlice],
    start_row: usize,
    end_row: usize,
    y_offset: f64,
    close_split_borders: bool,
    out: &mut Vec<TableFragmentCell>,
) -> f64 {
    if start_row >= end_row {
        return 0.0;
    }
    let slice_top_src_y = table.row_y(start_row);
    let slice_h = table.rows_span_height(start_row, end_row);
    let slice_bot_src_y = slice_top_src_y + slice_h;

    for cell in &table.grid.cells {
        if cell.end_row() <= start_row || cell.origin_row >= end_row {
            continue;
        }
        let full_rect = table.cell_rects[cell.cell_index];
        let is_tail = cell.origin_row < start_row;
        let is_head = cell.end_row() > end_row;

        let clipped_top = full_rect.y.max(slice_top_src_y);
        let clipped_bot = (full_rect.y + full_rect.height).min(slice_bot_src_y);
        let local_rect = RectPx {
            x: full_rect.x,
            y: y_offset + (clipped_top - slice_top_src_y),
            width: full_rect.width,
            height: (clipped_bot - clipped_top).max(0.0),
        };
        let content_y_offset = (clipped_top - full_rect.y).max(0.0);
        let line_range = if let Some(slice) = cell_lines.get(cell.cell_index) {
            if !is_tail && !is_head {
                0..slice.len()
            } else {
                let valign = table
                    .cell_valign_offsets
                    .get(cell.cell_index)
                    .copied()
                    .unwrap_or(0.0);
                let top_origin = cell.padding.top.max(0.0) + valign.max(0.0);
                let win_start = content_y_offset;
                let win_end = content_y_offset + local_rect.height;
                let mut acc = top_origin;
                let mut range_start = slice.len();
                let mut range_end = 0usize;
                for (idx, &lh) in slice.line_heights.iter().enumerate() {
                    let line_top = acc;
                    let line_bot = acc + lh.max(0.0);
                    acc = line_bot;
                    // Assign each line deterministically to the slice containing its bottom edge
                    // (or start of first slice / end of final slice) so zero lines duplicate or drop.
                    let in_slice = if !is_tail && !is_head {
                        true
                    } else if !is_tail {
                        line_bot <= win_end + SPLIT_EPS
                    } else if !is_head {
                        line_bot > win_start + SPLIT_EPS
                    } else {
                        line_bot > win_start + SPLIT_EPS && line_bot <= win_end + SPLIT_EPS
                    };
                    if in_slice {
                        range_start = range_start.min(idx);
                        range_end = range_end.max(idx + 1);
                    }
                    let _ = line_top;
                }
                if range_start < range_end {
                    range_start..range_end
                } else {
                    let cursor = slice
                        .line_heights
                        .iter()
                        .scan(top_origin, |y, &lh| {
                            *y += lh.max(0.0);
                            Some(*y)
                        })
                        .take_while(|&bot| bot <= win_start + SPLIT_EPS)
                        .count();
                    cursor..cursor
                }
            }
        } else {
            0..0
        };

        let border_flags = SplitBorderFlags {
            top: !is_tail || close_split_borders,
            bottom: !is_head || close_split_borders,
            left: true,
            right: true,
        };

        out.push(TableFragmentCell {
            cell_index: cell.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            local_rect,
            line_range,
            content_y_offset,
            is_continuation_head: is_head,
            is_continuation_tail: is_tail,
            border_flags,
            is_repeated_header: false,
        });
    }

    slice_h
}

/// Tracks per-cell line progress while splitting a single tall row across pages under `CellBreak`.
#[derive(Debug, Clone)]
struct PartialRowContinuation {
    row_index: usize,
    /// `(cell_index, next_line_idx, consumed_height, is_tail_started)`
    cells: Vec<(usize, usize, f64, bool)>,
}

impl PartialRowContinuation {
    fn new(table: &PositionedTable, row_index: usize) -> Self {
        let cells = table
            .grid
            .cells_covering_row(row_index)
            .into_iter()
            .map(|c| (c.cell_index, 0usize, 0.0f64, false))
            .collect();
        Self { row_index, cells }
    }
}

/// Emit one vertical page fragment of a tall row under [`CellBreakMode::CellBreak`], splitting
/// each cell strictly between visual lines so no glyph line is ever bisected.
///
/// Returns `(fragment_height, has_remaining_tail_lines)`.
#[allow(clippy::too_many_arguments)]
fn emit_cell_break_row_fragment(
    table: &PositionedTable,
    cell_lines: &[CellLineSlice],
    row_index: usize,
    y_offset: f64,
    budget: f64,
    state: &mut PartialRowContinuation,
    close_split_borders: bool,
    force_at_least_one_line: bool,
    out: &mut Vec<TableFragmentCell>,
) -> (f64, bool) {
    let mut cell_plans: Vec<(usize, Range<usize>, f64, f64, bool, bool)> =
        Vec::with_capacity(state.cells.len());
    let mut max_frag_h = 0.0f64;
    let mut any_remaining = false;

    for &(cell_idx, start_line, consumed_y, already_tail) in &state.cells {
        let cell = &table.grid.cells[cell_idx];
        let pad_top = if already_tail {
            0.0
        } else {
            cell.padding.top.max(0.0)
        };
        let pad_bot = cell.padding.bottom.max(0.0);
        let lines = cell_lines
            .get(cell_idx)
            .map(|s| s.line_heights.as_slice())
            .unwrap_or(&[]);

        if lines.is_empty() {
            // Cell has no discrete line breakdown: fit remaining row height directly or clip.
            let full_h = table.row_height(row_index);
            let rem_h = (full_h - consumed_y).max(0.0);
            let take_h = if rem_h <= budget + SPLIT_EPS {
                rem_h
            } else if force_at_least_one_line {
                budget.max(1.0).min(rem_h)
            } else {
                0.0
            };
            let is_head = consumed_y + take_h < full_h - SPLIT_EPS;
            if is_head {
                any_remaining = true;
            }
            max_frag_h = max_frag_h.max(take_h);
            cell_plans.push((cell_idx, 0..0, consumed_y, take_h, is_head, already_tail));
            continue;
        }

        if start_line >= lines.len() {
            // This cell finished on an earlier fragment; render empty continuation box spanning fragment height.
            cell_plans.push((
                cell_idx,
                start_line..start_line,
                consumed_y,
                0.0,
                false,
                already_tail,
            ));
            continue;
        }

        let mut acc_h = pad_top;
        let mut end_line = start_line;
        while end_line < lines.len() {
            let lh = lines[end_line].max(0.0);
            let extra_bot = if end_line + 1 == lines.len() {
                pad_bot
            } else {
                0.0
            };
            if acc_h + lh + extra_bot <= budget + SPLIT_EPS {
                acc_h += lh;
                end_line += 1;
            } else {
                break;
            }
        }

        if end_line == start_line && force_at_least_one_line {
            // Guarantee forward progress even if a single line is taller than a full page!
            acc_h += lines[end_line].max(1.0);
            end_line += 1;
        }

        let is_head = end_line < lines.len();
        let taken_h = if end_line > start_line {
            if is_head { acc_h } else { acc_h + pad_bot }
        } else {
            0.0
        };

        if is_head {
            any_remaining = true;
        }
        max_frag_h = max_frag_h.max(taken_h);
        cell_plans.push((
            cell_idx,
            start_line..end_line,
            consumed_y,
            taken_h,
            is_head,
            already_tail,
        ));
    }

    if max_frag_h <= SPLIT_EPS && !force_at_least_one_line {
        return (0.0, true);
    }

    // Commit state updates and emit aligned cells across the fragment height `max_frag_h`.
    for (slot_state, (cell_idx, line_range, content_y_offset, taken_h, is_head, is_tail)) in
        state.cells.iter_mut().zip(cell_plans)
    {
        let cell = &table.grid.cells[cell_idx];
        let full_rect = table.cell_rects[cell_idx];
        slot_state.1 = line_range.end;
        slot_state.2 += taken_h;
        slot_state.3 = true;

        let border_flags = SplitBorderFlags {
            top: !is_tail || close_split_borders,
            bottom: !is_head || close_split_borders,
            left: true,
            right: true,
        };

        out.push(TableFragmentCell {
            cell_index: cell_idx,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            local_rect: RectPx {
                x: full_rect.x,
                y: y_offset,
                width: full_rect.width,
                height: max_frag_h,
            },
            line_range,
            content_y_offset,
            is_continuation_head: is_head,
            is_continuation_tail: is_tail,
            border_flags,
            is_repeated_header: false,
        });
    }

    (max_frag_h, any_remaining)
}

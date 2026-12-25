//! Multi-page 3+-page straddling `row_span` state machine and recursive nested-table
//! `CellBreak` splitting engine (Campaign 2, §2.2.4).
//!
//! Extends [`crate::renderer::table_layout::splitting`] with:
//! - Arbitrary $N \ge 3$ page straddling `row_span` continuation tracking (`ActiveStraddleState`)
//!   producing open-bottom page 1, open-top + open-bottom middle pages ($2 \dots N-1$), and
//!   open-top + closed-bottom final page $N$ (respecting `close_split_borders`) with monotonic
//!   `consumed_y_px` and zero duplicated or dropped lines.
//! - Recursive splitting of [`CellContentAtom::NestedTable`] inside split outer cells, safely
//!   propagating both outer and inner `repeat_header` with the 50% anti-oscillation guard
//!   (`max_header_page_ratio`) and `MAX_NESTED_SPLIT_DEPTH` (16) termination cap.

use crate::model::table::CellBreakMode;
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::renderer::table_layout::splitting::{
    CellLineSlice, SplitBorderFlags, SplitConfig, TableFragmentCell, TablePageSlice,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const SPLIT_EPS: f64 = 1e-6;

/// Maximum recursive nested-table split depth (spec §2.2.4 / §4.3).
pub const MAX_NESTED_SPLIT_DEPTH: usize = 16;

/// Splitting options attached to a nested table inside an outer cell.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NestedTableSplitOptions {
    pub break_mode: CellBreakMode,
    pub repeat_header: bool,
    pub close_split_borders: bool,
    pub max_header_page_ratio: f64,
    pub row_break_split_straddling_spans: bool,
}

impl Default for NestedTableSplitOptions {
    fn default() -> Self {
        Self {
            break_mode: CellBreakMode::CellBreak,
            repeat_header: true,
            close_split_borders: false,
            max_header_page_ratio: 0.5,
            row_break_split_straddling_spans: true,
        }
    }
}

/// Ordered content atom inside a table cell for line-level and nested-table `CellBreak` splitting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CellContentAtom {
    /// A single laid-out visual paragraph line.
    ParagraphLine {
        para_idx: usize,
        line_idx: usize,
        height_px: f64,
    },
    /// A nested table hosted inside this cell, eligible for recursive splitting.
    NestedTable {
        nested_table_idx: usize,
        positioned: Box<PositionedTable>,
        cell_atoms: Vec<Vec<CellContentAtom>>,
        options: NestedTableSplitOptions,
    },
}

impl CellContentAtom {
    /// Convert legacy [`CellLineSlice`] arrays into per-cell [`CellContentAtom`] vectors.
    pub fn from_line_slices(cell_lines: &[CellLineSlice]) -> Vec<Vec<Self>> {
        cell_lines
            .iter()
            .map(|slice| {
                slice
                    .line_heights
                    .iter()
                    .enumerate()
                    .map(|(idx, &h)| Self::ParagraphLine {
                        para_idx: 0,
                        line_idx: idx,
                        height_px: h.max(0.0),
                    })
                    .collect()
            })
            .collect()
    }

    /// Count total `ParagraphLine` atoms in a cell atom slice.
    pub fn count_lines(atoms: &[Self]) -> usize {
        atoms
            .iter()
            .filter(|a| matches!(a, Self::ParagraphLine { .. }))
            .count()
    }
}

/// Remaining continuation slices of a nested table split across outer-cell page breaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableSplitContinuation {
    pub nested_table_idx: usize,
    pub remaining_slices: Vec<DeepTablePageSlice>,
    pub next_slice_idx: usize,
    pub header_repeat_suppressed: bool,
}

impl TableSplitContinuation {
    pub fn has_remaining(&self) -> bool {
        self.next_slice_idx < self.remaining_slices.len()
    }

    pub fn peek_next(&self) -> Option<&DeepTablePageSlice> {
        self.remaining_slices.get(self.next_slice_idx)
    }

    pub fn take_next(&mut self) -> Option<DeepTablePageSlice> {
        if self.next_slice_idx < self.remaining_slices.len() {
            let slice = self.remaining_slices[self.next_slice_idx].clone();
            self.next_slice_idx += 1;
            Some(slice)
        } else {
            None
        }
    }
}

/// Per-cell straddle continuation state persisted across arbitrary $N \ge 3$ page slices
/// (spec §2.2.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveStraddleState {
    pub cell_index: usize,
    pub origin_row: usize,
    pub end_row: usize,
    pub origin_col: usize,
    pub col_span: usize,
    pub total_height_px: f64,
    pub consumed_y_px: f64,
    pub next_atom_idx: usize,
    pub next_line_idx: usize,
    pub nested_table_tail: Option<Box<TableSplitContinuation>>,
    pub first_slice_emitted: bool,
}

impl ActiveStraddleState {
    fn for_cell(table: &PositionedTable, cell_index: usize) -> Self {
        let cell = &table.grid.cells[cell_index];
        let total_height_px = table
            .cell_rects
            .get(cell_index)
            .map_or(0.0, |r| r.height.max(0.0));
        Self {
            cell_index,
            origin_row: cell.origin_row,
            end_row: cell.end_row(),
            origin_col: cell.origin_col,
            col_span: cell.col_span,
            total_height_px,
            consumed_y_px: 0.0,
            next_atom_idx: 0,
            next_line_idx: 0,
            nested_table_tail: None,
            first_slice_emitted: false,
        }
    }

    fn has_unconsumed_content(&self, atoms: &[CellContentAtom]) -> bool {
        self.nested_table_tail
            .as_ref()
            .is_some_and(|t| t.has_remaining())
            || self.next_atom_idx < atoms.len()
    }
}

/// A nested table slice placed inside an outer [`TableFragmentCell`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestedFragmentPlacement {
    pub outer_cell_index: usize,
    pub nested_table_idx: usize,
    /// Vertical offset inside the outer fragment cell (below cell top / preceding lines).
    pub y_offset_in_cell: f64,
    pub slice: DeepTablePageSlice,
    pub header_repeat_suppressed: bool,
}

/// Structured diagnostics emitted by [`split_table_deep`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CellSplitDiagnostic {
    /// Header repetition was suppressed by the anti-oscillation overflow guard (`header_h >= ratio * cont_h`).
    HeaderRepeatSuppressed {
        depth: usize,
        header_height: f64,
        continuation_budget: f64,
    },
    /// Nested table splitting reached `max_nesting_depth` and fell back to atomic placement.
    MaxNestedDepthReached { depth: usize, max_depth: usize },
    /// A single oversized atom forced minimum forward progress on a fresh page.
    ForcedSingleAtomProgress { depth: usize, row_index: usize },
}

/// Configuration for [`split_table_deep`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DeepSplitConfig {
    pub base: SplitConfig,
    /// Hancom `LayoutCompatibility` table flag (`do_not_break_nested_table`): when `true`,
    /// nested tables inside `CellBreak` cells stay atomic rather than splitting across pages.
    pub do_not_break_nested_table: bool,
    /// Maximum recursive nested-table split depth (defaults to [`MAX_NESTED_SPLIT_DEPTH`] = 16).
    pub max_nesting_depth: usize,
}

impl Default for DeepSplitConfig {
    fn default() -> Self {
        Self {
            base: SplitConfig::default(),
            do_not_break_nested_table: false,
            max_nesting_depth: MAX_NESTED_SPLIT_DEPTH,
        }
    }
}

impl From<SplitConfig> for DeepSplitConfig {
    fn from(base: SplitConfig) -> Self {
        Self {
            base,
            ..Self::default()
        }
    }
}

/// One page slice produced by [`split_table_deep`], bundling the standard [`TablePageSlice`]
/// with any recursively split nested-table fragments and active straddle cell indices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeepTablePageSlice {
    pub base: TablePageSlice,
    pub nested_fragments: Vec<NestedFragmentPlacement>,
    /// Cell indices whose `row_span` straddles across the bottom boundary of this slice onto the next page.
    pub continuing_straddle_cells: Vec<usize>,
}

/// Complete multi-page split result produced by [`split_table_deep`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeepTableSplitResult {
    pub slices: Vec<DeepTablePageSlice>,
    pub header_row_count: usize,
    pub header_repeat_suppressed: bool,
    pub diagnostics: Vec<CellSplitDiagnostic>,
}

/// Split a [`PositionedTable`] across arbitrary pages with full 3+-page straddling `row_span`
/// continuation state and recursive nested-table splitting inside `CellBreak` cells.
pub fn split_table_deep(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    config: &DeepSplitConfig,
) -> DeepTableSplitResult {
    split_table_deep_at_depth(table, cell_atoms, config, 0)
}

fn split_table_deep_at_depth(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    config: &DeepSplitConfig,
    depth: usize,
) -> DeepTableSplitResult {
    let nrows = table.grid.row_count;
    let header_row_count = table.grid.header_row_count();
    let header_h = table.header_height();
    let cont_h = config.base.continuation_page_height.max(1.0);
    let ratio = config.base.max_header_page_ratio.clamp(0.05, 0.99);
    let mut diagnostics = Vec::new();

    let header_repeat_suppressed = config.base.repeat_header
        && header_row_count > 0
        && (header_h >= ratio * cont_h - SPLIT_EPS || cont_h - header_h <= SPLIT_EPS);
    if header_repeat_suppressed {
        diagnostics.push(CellSplitDiagnostic::HeaderRepeatSuppressed {
            depth,
            header_height: header_h,
            continuation_budget: cont_h,
        });
    }
    let effective_repeat_header =
        config.base.repeat_header && header_row_count > 0 && !header_repeat_suppressed;

    // Fast path: empty table or entire table fits on first page.
    if nrows == 0 || table.total_height <= config.base.first_page_available_height + SPLIT_EPS {
        return DeepTableSplitResult {
            slices: vec![build_whole_deep_slice(table, cell_atoms, false)],
            header_row_count,
            header_repeat_suppressed,
            diagnostics,
        };
    }

    // Mode 1: CellBreakMode::None — atomic move to next page.
    if config.base.break_mode == CellBreakMode::None {
        return DeepTableSplitResult {
            slices: vec![build_whole_deep_slice(table, cell_atoms, true)],
            header_row_count,
            header_repeat_suppressed,
            diagnostics,
        };
    }

    let mut slices: Vec<DeepTablePageSlice> = Vec::new();
    let mut active_straddles: BTreeMap<usize, ActiveStraddleState> = BTreeMap::new();
    let mut cur_row = 0usize;
    let mut partial_row: Option<usize> = None;
    let mut is_first_page = true;
    let mut pushed_first_slice = false;

    let max_pages = nrows.saturating_mul(64).saturating_add(256);
    for _ in 0..max_pages {
        if cur_row >= nrows && partial_row.is_none() {
            break;
        }

        let slice_index = slices.len();
        let raw_budget = if is_first_page {
            config.base.first_page_available_height
        } else {
            cont_h
        };

        let effective_row = partial_row.unwrap_or(cur_row);
        let attach_header =
            effective_repeat_header && slice_index >= 1 && effective_row >= header_row_count;
        let rep_header_rows = if attach_header { header_row_count } else { 0 };
        let rep_header_h = if attach_header { header_h } else { 0.0 };
        let body_budget = (raw_budget - rep_header_h).max(0.0);

        let mut slice_cells: Vec<TableFragmentCell> = Vec::new();
        let mut nested_fragments: Vec<NestedFragmentPlacement> = Vec::new();
        let mut cursor_y = 0.0;

        if attach_header {
            emit_repeated_header_cells_deep(
                table,
                cell_atoms,
                header_row_count,
                &mut slice_cells,
                &mut nested_fragments,
            );
            cursor_y = rep_header_h;
        }

        // Case A: Resume a partially split CellBreak row from the previous slice.
        if let Some(row_idx) = partial_row.take() {
            let cont_inner_budget = if effective_repeat_header {
                (cont_h - header_h).max(1.0)
            } else {
                cont_h
            };
            let (frag_h, still_remaining) = emit_cell_break_front(
                table,
                cell_atoms,
                row_idx,
                cursor_y,
                body_budget,
                cont_inner_budget,
                config,
                depth,
                true, // always make forward progress on a continuation page
                &mut active_straddles,
                &mut slice_cells,
                &mut nested_fragments,
                &mut diagnostics,
            );
            cursor_y += frag_h;

            if still_remaining {
                partial_row = Some(row_idx);
                let continuing = collect_continuing_straddles(&slice_cells);
                slices.push(DeepTablePageSlice {
                    base: TablePageSlice {
                        slice_index,
                        row_range: row_idx..row_idx + 1,
                        repeated_header_rows: rep_header_rows,
                        header_height: rep_header_h,
                        total_height: cursor_y,
                        pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                        cells: slice_cells,
                    },
                    nested_fragments,
                    continuing_straddle_cells: continuing,
                });
                is_first_page = false;
                continue;
            }

            // Finished `row_idx`; advance cur_row and greedily pack any additional whole rows.
            cur_row = row_idx + 1;
            let rem_budget = (raw_budget - cursor_y).max(0.0);
            let atomic_spans = config.base.break_mode == CellBreakMode::RowBreak
                && !config.base.row_break_split_straddling_spans;
            let extra_end = accumulate_fitting_rows(table, cur_row, rem_budget, atomic_spans);
            if extra_end > cur_row {
                let extra_h = emit_row_range_deep(
                    table,
                    cell_atoms,
                    cur_row,
                    extra_end,
                    cursor_y,
                    if effective_repeat_header {
                        (cont_h - header_h).max(1.0)
                    } else {
                        cont_h
                    },
                    config,
                    depth,
                    &mut active_straddles,
                    &mut slice_cells,
                    &mut nested_fragments,
                    &mut diagnostics,
                );
                cursor_y += extra_h;
                cur_row = extra_end;
            }

            let continuing = collect_continuing_straddles(&slice_cells);
            slices.push(DeepTablePageSlice {
                base: TablePageSlice {
                    slice_index,
                    row_range: row_idx..cur_row,
                    repeated_header_rows: rep_header_rows,
                    header_height: rep_header_h,
                    total_height: cursor_y,
                    pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                    cells: slice_cells,
                },
                nested_fragments,
                continuing_straddle_cells: continuing,
            });
            is_first_page = false;
            continue;
        }

        // Case B: Accumulate as many whole rows as fit in `body_budget`.
        let atomic_spans = config.base.break_mode == CellBreakMode::RowBreak
            && !config.base.row_break_split_straddling_spans;
        let mut end_row = accumulate_fitting_rows(table, cur_row, body_budget, atomic_spans);

        // If 0 whole rows fit in `body_budget`:
        if end_row == cur_row {
            let cont_inner_budget = if effective_repeat_header {
                (cont_h - header_h).max(1.0)
            } else {
                cont_h
            };

            if config.base.break_mode == CellBreakMode::CellBreak && body_budget > SPLIT_EPS {
                let (frag_h, still_remaining) = emit_cell_break_front(
                    table,
                    cell_atoms,
                    cur_row,
                    cursor_y,
                    body_budget,
                    cont_inner_budget,
                    config,
                    depth,
                    !is_first_page,
                    &mut active_straddles,
                    &mut slice_cells,
                    &mut nested_fragments,
                    &mut diagnostics,
                );
                if frag_h > SPLIT_EPS {
                    cursor_y += frag_h;
                    let row_start = cur_row;
                    if still_remaining {
                        partial_row = Some(cur_row);
                    } else {
                        cur_row += 1;
                    }
                    let continuing = collect_continuing_straddles(&slice_cells);
                    slices.push(DeepTablePageSlice {
                        base: TablePageSlice {
                            slice_index,
                            row_range: row_start..row_start + 1,
                            repeated_header_rows: rep_header_rows,
                            header_height: rep_header_h,
                            total_height: cursor_y,
                            pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                            cells: slice_cells,
                        },
                        nested_fragments,
                        continuing_straddle_cells: continuing,
                    });
                    is_first_page = false;
                    continue;
                }
            }

            if is_first_page && cont_h > config.base.first_page_available_height + SPLIT_EPS {
                is_first_page = false;
                pushed_first_slice = true;
                continue;
            }

            if config.base.break_mode == CellBreakMode::CellBreak {
                let (frag_h, still_remaining) = emit_cell_break_front(
                    table,
                    cell_atoms,
                    cur_row,
                    cursor_y,
                    body_budget,
                    cont_inner_budget,
                    config,
                    depth,
                    true,
                    &mut active_straddles,
                    &mut slice_cells,
                    &mut nested_fragments,
                    &mut diagnostics,
                );
                cursor_y += frag_h;
                let row_start = cur_row;
                if still_remaining {
                    partial_row = Some(cur_row);
                } else {
                    cur_row += 1;
                }
                let continuing = collect_continuing_straddles(&slice_cells);
                slices.push(DeepTablePageSlice {
                    base: TablePageSlice {
                        slice_index,
                        row_range: row_start..row_start + 1,
                        repeated_header_rows: rep_header_rows,
                        header_height: rep_header_h,
                        total_height: cursor_y,
                        pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                        cells: slice_cells,
                    },
                    nested_fragments,
                    continuing_straddle_cells: continuing,
                });
                is_first_page = false;
                continue;
            } else {
                // RowBreak forced progress: emit at least 1 row.
                end_row = (cur_row + 1).min(nrows);
            }
        }

        // Emit accumulated whole rows [cur_row..end_row).
        let cont_inner_budget = if effective_repeat_header {
            (cont_h - header_h).max(1.0)
        } else {
            cont_h
        };
        let emitted_h = emit_row_range_deep(
            table,
            cell_atoms,
            cur_row,
            end_row,
            cursor_y,
            cont_inner_budget,
            config,
            depth,
            &mut active_straddles,
            &mut slice_cells,
            &mut nested_fragments,
            &mut diagnostics,
        );
        cursor_y += emitted_h;
        let slice_start = cur_row;
        cur_row = end_row;

        // Under CellBreak: attempt to fit the head of `cur_row` into remaining space on this page!
        if config.base.break_mode == CellBreakMode::CellBreak && cur_row < nrows {
            let rem_budget = (raw_budget - cursor_y).max(0.0);
            if rem_budget > SPLIT_EPS {
                let mut trial_straddles = active_straddles.clone();
                let mut trial_cells = Vec::new();
                let mut trial_nested = Vec::new();
                let mut trial_diags = Vec::new();
                let (frag_h, still_remaining) = emit_cell_break_front(
                    table,
                    cell_atoms,
                    cur_row,
                    cursor_y,
                    rem_budget,
                    cont_inner_budget,
                    config,
                    depth,
                    false,
                    &mut trial_straddles,
                    &mut trial_cells,
                    &mut trial_nested,
                    &mut trial_diags,
                );
                if frag_h > SPLIT_EPS {
                    // Merge trial cells cleanly: for any straddling cell already emitted in this
                    // slice's whole-row range, merge its extension into the existing fragment so
                    // there is never a duplicate fragment for the same cell on the same page!
                    active_straddles = trial_straddles;
                    diagnostics.extend(trial_diags);
                    merge_tail_extension_into_slice(
                        &mut slice_cells,
                        &mut nested_fragments,
                        trial_cells,
                        trial_nested,
                        config.base.close_split_borders,
                    );
                    cursor_y += frag_h;
                    if still_remaining {
                        partial_row = Some(cur_row);
                        let continuing = collect_continuing_straddles(&slice_cells);
                        slices.push(DeepTablePageSlice {
                            base: TablePageSlice {
                                slice_index,
                                row_range: slice_start..cur_row + 1,
                                repeated_header_rows: rep_header_rows,
                                header_height: rep_header_h,
                                total_height: cursor_y,
                                pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                                cells: slice_cells,
                            },
                            nested_fragments,
                            continuing_straddle_cells: continuing,
                        });
                        is_first_page = false;
                        continue;
                    } else {
                        cur_row += 1;
                    }
                }
            }
        }

        let continuing = collect_continuing_straddles(&slice_cells);
        slices.push(DeepTablePageSlice {
            base: TablePageSlice {
                slice_index,
                row_range: slice_start..cur_row,
                repeated_header_rows: rep_header_rows,
                header_height: rep_header_h,
                total_height: cursor_y,
                pushed_to_next_page: slice_index == 0 && pushed_first_slice,
                cells: slice_cells,
            },
            nested_fragments,
            continuing_straddle_cells: continuing,
        });
        is_first_page = false;
    }

    DeepTableSplitResult {
        slices,
        header_row_count,
        header_repeat_suppressed,
        diagnostics,
    }
}

fn collect_continuing_straddles(cells: &[TableFragmentCell]) -> Vec<usize> {
    cells
        .iter()
        .filter(|c| !c.is_repeated_header && c.is_continuation_head)
        .map(|c| c.cell_index)
        .collect()
}

/// Merge fragments from a trailing `CellBreak` row extension into the current slice's already-emitted
/// fragments so a straddling cell that spanned both whole rows and the partial row appears as one
/// contiguous fragment on this page.
fn merge_tail_extension_into_slice(
    slice_cells: &mut Vec<TableFragmentCell>,
    nested_fragments: &mut Vec<NestedFragmentPlacement>,
    trial_cells: Vec<TableFragmentCell>,
    trial_nested: Vec<NestedFragmentPlacement>,
    close_split_borders: bool,
) {
    let mut cell_y_deltas: BTreeMap<usize, f64> = BTreeMap::new();
    for tc in trial_cells {
        if let Some(existing) = slice_cells
            .iter_mut()
            .find(|c| !c.is_repeated_header && c.cell_index == tc.cell_index)
        {
            let prev_h = existing.local_rect.height;
            cell_y_deltas.insert(tc.cell_index, prev_h);
            existing.local_rect.height += tc.local_rect.height;
            if tc.line_range.end > existing.line_range.end {
                if existing.line_range.is_empty() {
                    existing.line_range = tc.line_range;
                } else {
                    existing.line_range.end = tc.line_range.end;
                }
            }
            existing.is_continuation_head = tc.is_continuation_head;
            existing.border_flags.bottom = !tc.is_continuation_head || close_split_borders;
        } else {
            slice_cells.push(tc);
        }
    }
    for mut nf in trial_nested {
        if let Some(&dy) = cell_y_deltas.get(&nf.outer_cell_index) {
            nf.y_offset_in_cell += dy;
        }
        nested_fragments.push(nf);
    }
}

fn build_whole_deep_slice(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    pushed_to_next_page: bool,
) -> DeepTablePageSlice {
    let mut cells = Vec::with_capacity(table.grid.cells.len());
    let mut nested_fragments = Vec::new();
    for cell in &table.grid.cells {
        let rect = table.cell_rects[cell.cell_index];
        let atoms = cell_atoms
            .get(cell.cell_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let line_cnt = CellContentAtom::count_lines(atoms);
        let mut y_in_cell = cell.padding.top.max(0.0);
        for atom in atoms {
            match atom {
                CellContentAtom::ParagraphLine { height_px, .. } => {
                    y_in_cell += height_px.max(0.0);
                }
                CellContentAtom::NestedTable {
                    nested_table_idx,
                    positioned,
                    cell_atoms: inner_atoms,
                    ..
                } => {
                    let inner_slice = build_whole_deep_slice(positioned, inner_atoms, false);
                    let h = inner_slice.base.total_height;
                    nested_fragments.push(NestedFragmentPlacement {
                        outer_cell_index: cell.cell_index,
                        nested_table_idx: *nested_table_idx,
                        y_offset_in_cell: y_in_cell,
                        slice: inner_slice,
                        header_repeat_suppressed: false,
                    });
                    y_in_cell += h;
                }
            }
        }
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
    DeepTablePageSlice {
        base: TablePageSlice {
            slice_index: 0,
            row_range: 0..table.grid.row_count,
            repeated_header_rows: 0,
            header_height: 0.0,
            total_height: table.total_height,
            pushed_to_next_page,
            cells,
        },
        nested_fragments,
        continuing_straddle_cells: Vec::new(),
    }
}

fn emit_repeated_header_cells_deep(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    header_row_count: usize,
    out_cells: &mut Vec<TableFragmentCell>,
    out_nested: &mut Vec<NestedFragmentPlacement>,
) {
    let base_y = table.row_y(0);
    for cell in &table.grid.cells {
        if cell.origin_row >= header_row_count {
            continue;
        }
        let mut rect = table.cell_rects[cell.cell_index];
        rect.y -= base_y;
        let max_h = table.rows_span_height(cell.origin_row, header_row_count.min(cell.end_row()));
        rect.height = rect.height.min(max_h);
        let atoms = cell_atoms
            .get(cell.cell_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let line_cnt = CellContentAtom::count_lines(atoms);
        let mut y_in_cell = cell.padding.top.max(0.0);
        for atom in atoms {
            match atom {
                CellContentAtom::ParagraphLine { height_px, .. } => {
                    y_in_cell += height_px.max(0.0);
                }
                CellContentAtom::NestedTable {
                    nested_table_idx,
                    positioned,
                    cell_atoms: inner_atoms,
                    ..
                } => {
                    let inner_slice = build_whole_deep_slice(positioned, inner_atoms, false);
                    let h = inner_slice.base.total_height;
                    out_nested.push(NestedFragmentPlacement {
                        outer_cell_index: cell.cell_index,
                        nested_table_idx: *nested_table_idx,
                        y_offset_in_cell: y_in_cell,
                        slice: inner_slice,
                        header_repeat_suppressed: false,
                    });
                    y_in_cell += h;
                }
            }
        }
        out_cells.push(TableFragmentCell {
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
        end_row = adjusted;
    }

    end_row
}

/// Consume atoms from `state` inside a vertical window of height `avail_h`, optionally
/// splitting any encountered nested table recursively.
///
/// Returns `(consumed_height_px, line_range, emitted_nested_fragments)`.
#[allow(clippy::too_many_arguments)]
fn consume_cell_atoms_for_budget(
    table: &PositionedTable,
    cell_index: usize,
    atoms: &[CellContentAtom],
    avail_h: f64,
    cont_outer_budget: f64,
    is_final_physical_slice: bool,
    force_one_atom: bool,
    config: &DeepSplitConfig,
    depth: usize,
    state: &mut ActiveStraddleState,
    diagnostics: &mut Vec<CellSplitDiagnostic>,
) -> (f64, std::ops::Range<usize>, Vec<NestedFragmentPlacement>) {
    let cell = &table.grid.cells[cell_index];
    let pad_top = if state.first_slice_emitted {
        0.0
    } else {
        cell.padding.top.max(0.0)
    };
    let pad_bot = cell.padding.bottom.max(0.0);
    let start_line = state.next_line_idx;
    let mut end_line = start_line;
    let mut acc_h = pad_top;
    let mut emitted_nested = Vec::new();
    let mut consumed_any = false;

    // 1. Drain pending nested table continuation tail first.
    if let Some(mut tail) = state.nested_table_tail.take() {
        while let Some(next_slice) = tail.peek_next() {
            let slice_h = next_slice.base.total_height;
            let fits = is_final_physical_slice
                || acc_h + slice_h <= avail_h + SPLIT_EPS
                || (force_one_atom && !consumed_any);
            if fits && let Some(taken) = tail.take_next() {
                emitted_nested.push(NestedFragmentPlacement {
                    outer_cell_index: cell_index,
                    nested_table_idx: tail.nested_table_idx,
                    y_offset_in_cell: acc_h,
                    slice: taken,
                    header_repeat_suppressed: tail.header_repeat_suppressed,
                });
                acc_h += slice_h;
                consumed_any = true;
                // A continuation slice represents one page worth of the nested table; if more
                // slices remain and we aren't finishing the cell, leave the rest for the next page.
                if !is_final_physical_slice && tail.has_remaining() {
                    break;
                }
            } else {
                break;
            }
        }
        if tail.has_remaining() {
            state.nested_table_tail = Some(tail);
            let total_taken = if consumed_any { acc_h } else { 0.0 };
            return (total_taken, start_line..end_line, emitted_nested);
        }
    }

    // 2. Walk remaining atoms in order.
    while state.next_atom_idx < atoms.len() {
        let is_last_atom = state.next_atom_idx + 1 == atoms.len();
        let trailing_pad = if is_last_atom { pad_bot } else { 0.0 };

        match &atoms[state.next_atom_idx] {
            CellContentAtom::ParagraphLine { height_px, .. } => {
                let lh = height_px.max(0.0);
                let fits = is_final_physical_slice
                    || acc_h + lh + trailing_pad <= avail_h + SPLIT_EPS
                    || (force_one_atom && !consumed_any);
                if fits {
                    if !is_final_physical_slice
                        && acc_h + lh + trailing_pad > avail_h + SPLIT_EPS
                        && force_one_atom
                    {
                        diagnostics.push(CellSplitDiagnostic::ForcedSingleAtomProgress {
                            depth,
                            row_index: cell.origin_row,
                        });
                    }
                    acc_h += lh;
                    end_line += 1;
                    state.next_atom_idx += 1;
                    consumed_any = true;
                } else {
                    break;
                }
            }
            CellContentAtom::NestedTable {
                nested_table_idx,
                positioned,
                cell_atoms: inner_atoms,
                options,
            } => {
                let rem_in_cell = (avail_h - acc_h).max(0.0);
                let nt_h = positioned.total_height;

                // Fits completely without splitting (or final physical slice drains remainder).
                if is_final_physical_slice || nt_h + trailing_pad <= rem_in_cell + SPLIT_EPS {
                    let whole = build_whole_deep_slice(positioned, inner_atoms, false);
                    emitted_nested.push(NestedFragmentPlacement {
                        outer_cell_index: cell_index,
                        nested_table_idx: *nested_table_idx,
                        y_offset_in_cell: acc_h,
                        slice: whole,
                        header_repeat_suppressed: false,
                    });
                    acc_h += nt_h;
                    state.next_atom_idx += 1;
                    consumed_any = true;
                    continue;
                }

                // Check nesting depth limit & LayoutCompatibility do_not_break_nested_table flag.
                let can_split_nested = !config.do_not_break_nested_table
                    && options.break_mode != CellBreakMode::None
                    && depth < config.max_nesting_depth;

                if depth >= config.max_nesting_depth {
                    diagnostics.push(CellSplitDiagnostic::MaxNestedDepthReached {
                        depth: depth + 1,
                        max_depth: config.max_nesting_depth,
                    });
                }

                if can_split_nested && rem_in_cell > SPLIT_EPS {
                    let nested_cont_h = (cont_outer_budget - cell.padding.vert()).max(1.0);
                    let nested_cfg = DeepSplitConfig {
                        base: SplitConfig {
                            break_mode: options.break_mode,
                            repeat_header: options.repeat_header,
                            first_page_available_height: rem_in_cell,
                            continuation_page_height: nested_cont_h,
                            row_break_split_straddling_spans: options
                                .row_break_split_straddling_spans,
                            close_split_borders: options.close_split_borders,
                            max_header_page_ratio: options.max_header_page_ratio,
                        },
                        do_not_break_nested_table: config.do_not_break_nested_table,
                        max_nesting_depth: config.max_nesting_depth,
                    };
                    let nested_res =
                        split_table_deep_at_depth(positioned, inner_atoms, &nested_cfg, depth + 1);
                    diagnostics.extend(nested_res.diagnostics);

                    if let Some(first_slice) = nested_res.slices.first() {
                        if !first_slice.base.pushed_to_next_page
                            || (force_one_atom && !consumed_any)
                        {
                            let mut slices_iter = nested_res.slices.into_iter();
                            let Some(head) = slices_iter.next() else {
                                break;
                            };
                            let head_h = head.base.total_height;
                            let tail_slices: Vec<DeepTablePageSlice> = slices_iter.collect();

                            emitted_nested.push(NestedFragmentPlacement {
                                outer_cell_index: cell_index,
                                nested_table_idx: *nested_table_idx,
                                y_offset_in_cell: acc_h,
                                slice: head,
                                header_repeat_suppressed: nested_res.header_repeat_suppressed,
                            });
                            acc_h += head_h;
                            state.next_atom_idx += 1;
                            consumed_any = true;

                            if !tail_slices.is_empty() {
                                state.nested_table_tail = Some(Box::new(TableSplitContinuation {
                                    nested_table_idx: *nested_table_idx,
                                    remaining_slices: tail_slices,
                                    next_slice_idx: 0,
                                    header_repeat_suppressed: nested_res.header_repeat_suppressed,
                                }));
                            }
                            break;
                        } else {
                            // Nested table couldn't fit any part in remaining space; defer to next page.
                            break;
                        }
                    } else {
                        state.next_atom_idx += 1;
                        continue;
                    }
                } else if force_one_atom && !consumed_any {
                    // Atomic nested table taller than a fresh page: place whole to guarantee progress.
                    diagnostics.push(CellSplitDiagnostic::ForcedSingleAtomProgress {
                        depth,
                        row_index: cell.origin_row,
                    });
                    let whole = build_whole_deep_slice(positioned, inner_atoms, false);
                    emitted_nested.push(NestedFragmentPlacement {
                        outer_cell_index: cell_index,
                        nested_table_idx: *nested_table_idx,
                        y_offset_in_cell: acc_h,
                        slice: whole,
                        header_repeat_suppressed: false,
                    });
                    acc_h += nt_h;
                    state.next_atom_idx += 1;
                    consumed_any = true;
                    break;
                } else {
                    break;
                }
            }
        }
    }

    state.next_line_idx = end_line;
    let finished_all = !state.has_unconsumed_content(atoms);
    let total_taken = if consumed_any {
        if finished_all { acc_h + pad_bot } else { acc_h }
    } else {
        0.0
    };

    (total_taken, start_line..end_line, emitted_nested)
}

/// Emit all cells intersecting whole row range `[start_row..end_row)`, tracking persistent
/// `ActiveStraddleState` across arbitrary $N \ge 3$ pages.
#[allow(clippy::too_many_arguments)]
fn emit_row_range_deep(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    start_row: usize,
    end_row: usize,
    y_offset: f64,
    cont_outer_budget: f64,
    config: &DeepSplitConfig,
    depth: usize,
    active_straddles: &mut BTreeMap<usize, ActiveStraddleState>,
    out_cells: &mut Vec<TableFragmentCell>,
    out_nested: &mut Vec<NestedFragmentPlacement>,
    diagnostics: &mut Vec<CellSplitDiagnostic>,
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
        let cell_idx = cell.cell_index;
        let full_rect = table.cell_rects[cell_idx];
        let atoms = cell_atoms.get(cell_idx).map(Vec::as_slice).unwrap_or(&[]);

        let mut state = active_straddles
            .remove(&cell_idx)
            .unwrap_or_else(|| ActiveStraddleState::for_cell(table, cell_idx));

        let is_tail = state.first_slice_emitted || cell.origin_row < start_row;
        let is_head = cell.end_row() > end_row;

        let clipped_top = full_rect.y.max(slice_top_src_y);
        let clipped_bot = (full_rect.y + full_rect.height).min(slice_bot_src_y);
        let frag_h = (clipped_bot - clipped_top).max(0.0);
        let local_rect = RectPx {
            x: full_rect.x,
            y: y_offset + (clipped_top - slice_top_src_y),
            width: full_rect.width,
            height: frag_h,
        };

        let content_y_offset = state.consumed_y_px;
        let (_taken_h, line_range, nested) = consume_cell_atoms_for_budget(
            table,
            cell_idx,
            atoms,
            frag_h,
            cont_outer_budget,
            !is_head,
            false,
            config,
            depth,
            &mut state,
            diagnostics,
        );
        out_nested.extend(nested);

        state.consumed_y_px += frag_h;
        state.first_slice_emitted = true;

        let border_flags = SplitBorderFlags {
            top: !is_tail || config.base.close_split_borders,
            bottom: !is_head || config.base.close_split_borders,
            left: true,
            right: true,
        };

        out_cells.push(TableFragmentCell {
            cell_index: cell_idx,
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

        if is_head {
            active_straddles.insert(cell_idx, state);
        }
    }

    slice_h
}

/// Emit one vertical fragment across all cells covering `row_index` under `CellBreak`,
/// handling straddling `row_span` cells and recursive nested-table splits cleanly.
///
/// Returns `(fragment_height, row_has_remaining_content)`.
#[allow(clippy::too_many_arguments)]
fn emit_cell_break_front(
    table: &PositionedTable,
    cell_atoms: &[Vec<CellContentAtom>],
    row_index: usize,
    y_offset: f64,
    budget: f64,
    cont_outer_budget: f64,
    config: &DeepSplitConfig,
    depth: usize,
    force_progress: bool,
    active_straddles: &mut BTreeMap<usize, ActiveStraddleState>,
    out_cells: &mut Vec<TableFragmentCell>,
    out_nested: &mut Vec<NestedFragmentPlacement>,
    diagnostics: &mut Vec<CellSplitDiagnostic>,
) -> (f64, bool) {
    let covering = table.grid.cells_covering_row(row_index);
    if covering.is_empty() {
        return (0.0, false);
    }

    struct CellPlan {
        cell_index: usize,
        state: ActiveStraddleState,
        line_range: std::ops::Range<usize>,
        content_y_offset: f64,
        taken_h: f64,
        is_tail: bool,
        still_has_content: bool,
        spans_past_row: bool,
        nested: Vec<NestedFragmentPlacement>,
    }

    let mut plans = Vec::with_capacity(covering.len());
    let mut max_frag_h = 0.0f64;

    for cell in &covering {
        let cell_idx = cell.cell_index;
        let atoms = cell_atoms.get(cell_idx).map(Vec::as_slice).unwrap_or(&[]);
        let mut state = active_straddles
            .get(&cell_idx)
            .cloned()
            .unwrap_or_else(|| ActiveStraddleState::for_cell(table, cell_idx));

        let is_tail = state.first_slice_emitted || cell.origin_row < row_index;
        let spans_past_row = cell.end_row() > row_index + 1;
        let content_y_offset = state.consumed_y_px;

        let (taken_h, line_range, nested) = if atoms.is_empty() && state.nested_table_tail.is_none()
        {
            // Cell has no discrete atom breakdown: slice remaining height directly.
            let target_h = if spans_past_row {
                table.row_height(row_index)
            } else {
                (state.total_height_px - state.consumed_y_px).max(0.0)
            };
            let take = if target_h <= budget + SPLIT_EPS {
                target_h
            } else if force_progress {
                budget.max(1.0).min(target_h)
            } else {
                0.0
            };
            let still =
                !spans_past_row && (state.consumed_y_px + take < state.total_height_px - SPLIT_EPS);
            max_frag_h = max_frag_h.max(take);
            plans.push(CellPlan {
                cell_index: cell_idx,
                state,
                line_range: 0..0,
                content_y_offset,
                taken_h: take,
                is_tail,
                still_has_content: still,
                spans_past_row,
                nested: Vec::new(),
            });
            continue;
        } else {
            consume_cell_atoms_for_budget(
                table,
                cell_idx,
                atoms,
                budget,
                cont_outer_budget,
                false,
                force_progress && !spans_past_row,
                config,
                depth,
                &mut state,
                diagnostics,
            )
        };

        let still_has_content = state.has_unconsumed_content(atoms);
        max_frag_h = max_frag_h.max(taken_h);
        plans.push(CellPlan {
            cell_index: cell_idx,
            state,
            line_range,
            content_y_offset,
            taken_h,
            is_tail,
            still_has_content,
            spans_past_row,
            nested,
        });
    }

    // If force_progress is true and every covering cell was a straddling cell whose force flag was false,
    // retry forcing at least one atom on the first cell with remaining content to guarantee termination.
    if max_frag_h <= SPLIT_EPS && force_progress {
        for plan in &mut plans {
            let cell_idx = plan.cell_index;
            let atoms = cell_atoms.get(cell_idx).map(Vec::as_slice).unwrap_or(&[]);
            if plan.state.has_unconsumed_content(atoms) {
                let (taken_h, lr, nested) = consume_cell_atoms_for_budget(
                    table,
                    cell_idx,
                    atoms,
                    budget,
                    cont_outer_budget,
                    false,
                    true,
                    config,
                    depth,
                    &mut plan.state,
                    diagnostics,
                );
                plan.taken_h = taken_h;
                plan.line_range = lr;
                plan.nested = nested;
                plan.still_has_content = plan.state.has_unconsumed_content(atoms);
                max_frag_h = max_frag_h.max(taken_h);
                break;
            }
        }
        if max_frag_h <= SPLIT_EPS {
            max_frag_h = table.row_height(row_index).min(budget.max(1.0));
        }
    }

    if max_frag_h <= SPLIT_EPS && !force_progress {
        return (0.0, true);
    }

    // Row still has remaining content if any cell ending at `row_index + 1` still has unconsumed content,
    // OR if all cells covering `row_index` span past `row_index + 1` and haven't finished row_index's share.
    let row_still_remaining = plans
        .iter()
        .any(|p| !p.spans_past_row && p.still_has_content);

    for mut plan in plans {
        let cell = &table.grid.cells[plan.cell_index];
        let full_rect = table.cell_rects[plan.cell_index];
        let is_head = plan.spans_past_row || plan.still_has_content || row_still_remaining;

        plan.state.consumed_y_px += max_frag_h;
        plan.state.first_slice_emitted = true;

        let border_flags = SplitBorderFlags {
            top: !plan.is_tail || config.base.close_split_borders,
            bottom: !is_head || config.base.close_split_borders,
            left: true,
            right: true,
        };

        out_nested.extend(plan.nested);
        out_cells.push(TableFragmentCell {
            cell_index: plan.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            local_rect: RectPx {
                x: full_rect.x,
                y: y_offset,
                width: full_rect.width,
                height: max_frag_h,
            },
            line_range: plan.line_range,
            content_y_offset: plan.content_y_offset,
            is_continuation_head: is_head,
            is_continuation_tail: plan.is_tail,
            border_flags,
            is_repeated_header: false,
        });

        if is_head {
            active_straddles.insert(plan.cell_index, plan.state);
        } else {
            active_straddles.remove(&plan.cell_index);
        }
    }

    (max_frag_h, row_still_remaining)
}

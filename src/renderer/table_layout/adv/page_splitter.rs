//! Advanced Cross-Page & Cross-Column Table Splitter.
//!
//! Supports:
//! - All three Hancom/OOXML break modes via [`PageBreakMode`] (`None`, `Cell`, `Table`).
//! - `cant_split` row preservation (keeps designated rows atomic across page/column breaks).
//! - Orphan-header prevention (never strands a repeating header alone at the bottom of a page/column).
//! - Multi-page (`3+` pages) straddling `row_span` slicing with exact line-range partitioning,
//!   monotonic `consumed_content_height`, open/closed continuation borders, and automatic remaining
//!   content height redistribution across downstream spanned rows.
//! - Repeating continuation footers (`계속`), per-page/cumulative numeric subtotals (`소계`),
//!   and optional next-page carry-forward rows (`이월`).
//! - Seamless cross-column newspaper pagination (`col 0 -> col 1 -> next page col 0`).

use crate::model::table::{CellBreakMode, TablePageBreak};
use crate::renderer::table_layout::grid::CellPadding;
use crate::renderer::table_layout::splitting::SplitBorderFlags;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Range;

use super::nested_solver::SolvedNestedTable;

const SPLIT_EPS: f64 = 1e-6;

/// Default maximum safety page/region limit to guarantee termination on pathological inputs.
pub const DEFAULT_MAX_SPLIT_REGIONS: usize = 1000;

/// Multi-page / multi-column table break policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PageBreakMode {
    /// Keep the entire table atomic; push to the next page/column if it does not fit.
    None,
    /// Allow splitting rows AND breaking inside tall cells/row-spans along visual line boundaries.
    #[default]
    Cell,
    /// Allow splitting between whole rows only (never cut inside a single row's text).
    Table,
}

impl From<TablePageBreak> for PageBreakMode {
    fn from(value: TablePageBreak) -> Self {
        match value {
            TablePageBreak::None => Self::None,
            TablePageBreak::Cell => Self::Cell,
            TablePageBreak::Table => Self::Table,
        }
    }
}

impl From<CellBreakMode> for PageBreakMode {
    fn from(value: CellBreakMode) -> Self {
        match value {
            CellBreakMode::None => Self::None,
            CellBreakMode::CellBreak => Self::Cell,
            CellBreakMode::RowBreak => Self::Table,
        }
    }
}

impl PageBreakMode {
    /// Convert back to legacy [`TablePageBreak`].
    pub const fn to_table_page_break(self) -> TablePageBreak {
        match self {
            Self::None => TablePageBreak::None,
            Self::Cell => TablePageBreak::Cell,
            Self::Table => TablePageBreak::Table,
        }
    }

    /// Convert back to lossless [`CellBreakMode`].
    pub const fn to_cell_break_mode(self) -> CellBreakMode {
        match self {
            Self::None => CellBreakMode::None,
            Self::Cell => CellBreakMode::CellBreak,
            Self::Table => CellBreakMode::RowBreak,
        }
    }
}

/// Target pagination container kind for a table slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SplitRegionKind {
    #[default]
    Page,
    Column,
}

/// Geometry and vertical height budget of a single destination page or newspaper column.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SplitRegionBudget {
    pub page_index: usize,
    pub column_index: usize,
    pub region_kind: SplitRegionKind,
    /// Vertical height currently available in this region (may be less than `full_height` on slice 0).
    pub available_height: f64,
    /// Full clean vertical height of this region when starting from the top.
    pub full_height: f64,
    pub width: f64,
    pub origin_x: f64,
    pub origin_y: f64,
}

impl SplitRegionBudget {
    /// Convenience constructor for a single-column page budget.
    pub const fn page(
        page_index: usize,
        available_height: f64,
        full_height: f64,
        width: f64,
    ) -> Self {
        Self {
            page_index,
            column_index: 0,
            region_kind: SplitRegionKind::Page,
            available_height,
            full_height,
            width,
            origin_x: 0.0,
            origin_y: 0.0,
        }
    }
}

/// Generator describing a sequence of pages or multi-column regions for cross-page/column flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionSequenceSpec {
    /// Number of newspaper columns per page (`>= 1`).
    pub columns_per_page: usize,
    /// Starting 0-based page index.
    pub start_page: usize,
    /// Starting 0-based column index on `start_page`.
    pub start_column: usize,
    /// Remaining height available in the very first `(start_page, start_column)` slot.
    pub first_region_available_height: f64,
    /// Full clean height of every subsequent column/page slot.
    pub full_region_height: f64,
    /// Horizontal origins `(x, width)` for each column `0..columns_per_page`.
    pub column_geometries: Vec<(f64, f64)>,
    /// Top Y origin of every clean column/page.
    pub top_y: f64,
    /// Initial Y origin in the very first slot.
    pub first_origin_y: f64,
}

impl RegionSequenceSpec {
    /// Single-column page stream starting at page 0.
    pub fn single_column(
        first_page_available_height: f64,
        continuation_page_height: f64,
        page_width: f64,
    ) -> Self {
        Self {
            columns_per_page: 1,
            start_page: 0,
            start_column: 0,
            first_region_available_height: first_page_available_height.max(0.0),
            full_region_height: continuation_page_height.max(1.0),
            column_geometries: vec![(0.0, page_width.max(1.0))],
            top_y: 0.0,
            first_origin_y: 0.0,
        }
    }

    /// Multi-column newspaper page stream with uniform columns and gutter.
    pub fn multi_column(
        columns_per_page: usize,
        column_width: f64,
        gutter_px: f64,
        first_col_available_height: f64,
        full_col_height: f64,
    ) -> Self {
        let cols = columns_per_page.max(1);
        let cw = column_width.max(1.0);
        let g = gutter_px.max(0.0);
        let mut geoms = Vec::with_capacity(cols);
        for c in 0..cols {
            geoms.push(((c as f64) * (cw + g), cw));
        }
        Self {
            columns_per_page: cols,
            start_page: 0,
            start_column: 0,
            first_region_available_height: first_col_available_height.max(0.0),
            full_region_height: full_col_height.max(1.0),
            column_geometries: geoms,
            top_y: 0.0,
            first_origin_y: 0.0,
        }
    }

    /// Compute the [`SplitRegionBudget`] for sequential slot index `step` (`0` = starting slot).
    pub fn region_at(&self, step: usize) -> SplitRegionBudget {
        let cols = self.columns_per_page.max(1);
        let linear = self
            .start_page
            .saturating_mul(cols)
            .saturating_add(self.start_column.min(cols - 1))
            .saturating_add(step);
        let page_index = linear / cols;
        let column_index = linear % cols;
        let (origin_x, width) = self
            .column_geometries
            .get(column_index)
            .copied()
            .unwrap_or((0.0, 480.0));
        let kind = if cols > 1 {
            SplitRegionKind::Column
        } else {
            SplitRegionKind::Page
        };
        if step == 0 {
            SplitRegionBudget {
                page_index,
                column_index,
                region_kind: kind,
                available_height: self.first_region_available_height.max(0.0),
                full_height: self.full_region_height.max(1.0),
                width,
                origin_x,
                origin_y: self.first_origin_y,
            }
        } else {
            SplitRegionBudget {
                page_index,
                column_index,
                region_kind: kind,
                available_height: self.full_region_height.max(1.0),
                full_height: self.full_region_height.max(1.0),
                width,
                origin_x,
                origin_y: self.top_y,
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Continuation Footer / Subtotal Configuration & Output
// ─────────────────────────────────────────────────────────────────────────────

/// Kind of synthesized continuation/subtotal row attached to a split slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContinuationRowKind {
    /// Bottom continuation indicator (e.g., `"계속"` / `"continued"`).
    ContinuationNotice,
    /// Page-bottom running subtotal row (e.g., `"소계"` with summed numeric columns).
    Subtotal,
    /// Top-of-continuation-page carry-forward row (e.g., `"이월"` bringing forward prior subtotals).
    CarryForward,
}

/// Configuration for repeating continuation footer, subtotal, and carry-forward rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuationRowConfig {
    /// Emit a `"계속"` continuation notice row at the bottom of every non-final slice.
    pub enable_continuation_footer: bool,
    /// Text label for the continuation notice (default `"계속"`).
    pub continuation_label: String,
    /// Height in px of the continuation notice row.
    pub continuation_row_height: f64,
    /// Emit a `"소계"` running subtotal row at the bottom of every non-final slice.
    pub enable_subtotal_row: bool,
    /// Text label for the subtotal row (default `"소계"`).
    pub subtotal_label: String,
    /// Height in px of the subtotal row.
    pub subtotal_row_height: f64,
    /// Emit an `"이월"` carry-forward row below the repeated header on continuation slices `>= 1`.
    pub emit_carry_forward_header: bool,
    /// Text label for the carry-forward row (default `"이월"`).
    pub carry_forward_label: String,
    /// Height in px of the carry-forward row.
    pub carry_forward_row_height: f64,
    /// 0-based column indices whose numeric values are accumulated into subtotals.
    pub subtotal_columns: Vec<usize>,
    /// When `true`, subtotals are cumulative from slice 0; when `false`, per-slice subtotals only.
    pub cumulative_subtotals: bool,
    /// Decimal places used when formatting subtotal cell text.
    pub decimal_places: usize,
}

impl Default for ContinuationRowConfig {
    fn default() -> Self {
        Self {
            enable_continuation_footer: false,
            continuation_label: "계속".to_string(),
            continuation_row_height: 20.0,
            enable_subtotal_row: false,
            subtotal_label: "소계".to_string(),
            subtotal_row_height: 24.0,
            emit_carry_forward_header: false,
            carry_forward_label: "이월".to_string(),
            carry_forward_row_height: 22.0,
            subtotal_columns: Vec::new(),
            cumulative_subtotals: true,
            decimal_places: 0,
        }
    }
}

impl ContinuationRowConfig {
    /// Total height reserved at the bottom of a non-final slice for continuation/subtotal rows.
    pub fn bottom_reserve_height(&self) -> f64 {
        let mut h = 0.0;
        if self.enable_subtotal_row {
            h += self.subtotal_row_height.max(0.0);
        }
        if self.enable_continuation_footer {
            h += self.continuation_row_height.max(0.0);
        }
        h
    }

    /// Height reserved at the top of continuation slices (`slice_index >= 1`) for carry-forward.
    pub fn top_carry_forward_height(&self) -> f64 {
        if self.emit_carry_forward_header && self.enable_subtotal_row {
            self.carry_forward_row_height.max(0.0)
        } else {
            0.0
        }
    }
}

/// A synthesized continuation, subtotal, or carry-forward row placed inside a slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuationRowSlice {
    pub kind: ContinuationRowKind,
    pub label: String,
    pub y_offset: f64,
    pub height: f64,
    /// Accumulated numeric values per subtotal column `(col_index, sum)`.
    pub column_values: Vec<(usize, f64)>,
    /// Pre-formatted cell strings `(col_index, formatted_text)` for direct rendering.
    pub formatted_cells: Vec<(usize, String)>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Splitter Input & Config
// ─────────────────────────────────────────────────────────────────────────────

/// Row-level metadata consumed by the page splitter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitRowSpec {
    pub row_index: usize,
    pub height: f64,
    pub is_header: bool,
    pub cant_split: bool,
    pub keep_with_next: bool,
    /// Numeric values per column `(col_index, value)` for running subtotal accumulation.
    pub numeric_values: Vec<(usize, f64)>,
}

/// Cell-level geometry and visual line breakdown consumed by the page splitter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitCellContent {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub x: f64,
    pub width: f64,
    pub padding: CellPadding,
    pub is_header: bool,
    pub cant_split: bool,
    /// Per-visual-line heights inside this cell (for exact line-boundary slicing).
    pub line_heights: Vec<f64>,
    /// Total height of content inside the cell (excluding padding).
    pub total_content_height: f64,
}

impl SplitCellContent {
    #[inline]
    pub const fn end_row(&self) -> usize {
        self.origin_row + if self.row_span == 0 { 1 } else { self.row_span }
    }

    /// Ensure at least one synthetic line exists if `total_content_height > 0` and `line_heights` is empty.
    pub fn effective_lines(&self) -> Vec<f64> {
        if !self.line_heights.is_empty() {
            return self.line_heights.clone();
        }
        if self.total_content_height > SPLIT_EPS {
            vec![self.total_content_height]
        } else {
            Vec::new()
        }
    }
}

/// Complete normalized table input passed to [`split_table_advanced`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitTableInput {
    pub row_count: usize,
    pub col_count: usize,
    pub total_width: f64,
    pub cell_spacing: f64,
    pub header_row_count: usize,
    pub rows: Vec<SplitRowSpec>,
    pub cells: Vec<SplitCellContent>,
}

impl SplitTableInput {
    /// Convert a [`SolvedNestedTable`] directly into a [`SplitTableInput`].
    pub fn from_solved_nested(
        solved: &SolvedNestedTable,
        cant_split_rows: &[bool],
        header_row_count: usize,
    ) -> Self {
        let nrows = solved.row_count;
        let clamped_headers = header_row_count.min(nrows);
        let mut row_numeric: Vec<Vec<(usize, f64)>> = vec![Vec::new(); nrows];

        let mut cells = Vec::with_capacity(solved.cells.len());
        for c in &solved.cells {
            if let Some(val) = c.numeric_value
                && c.origin_row < nrows
            {
                row_numeric[c.origin_row].push((c.origin_col, val));
            }
            let mut lines = c.line_heights.clone();
            if c.nested_height > SPLIT_EPS {
                lines.push(c.nested_height);
            }
            cells.push(SplitCellContent {
                cell_index: c.cell_index,
                origin_row: c.origin_row,
                origin_col: c.origin_col,
                row_span: c.row_span.max(1),
                col_span: c.col_span.max(1),
                x: c.rect.x,
                width: c.rect.width,
                padding: c.padding,
                is_header: c.is_header || c.origin_row < clamped_headers,
                cant_split: c.cant_split,
                line_heights: lines,
                total_content_height: c.resolved_content_height,
            });
        }

        let mut rows = Vec::with_capacity(nrows);
        for (r, nums) in row_numeric.into_iter().enumerate() {
            let row_cant_split = cant_split_rows.get(r).copied().unwrap_or(false)
                || solved
                    .cells
                    .iter()
                    .any(|c| c.cant_split && c.origin_row == r && c.row_span <= 1);
            rows.push(SplitRowSpec {
                row_index: r,
                height: solved.row_heights.get(r).copied().unwrap_or(0.0),
                is_header: r < clamped_headers,
                cant_split: row_cant_split,
                keep_with_next: false,
                numeric_values: nums,
            });
        }

        Self {
            row_count: nrows,
            col_count: solved.col_count,
            total_width: solved.total_width,
            cell_spacing: solved.cell_spacing,
            header_row_count: clamped_headers,
            rows,
            cells,
        }
    }

    /// Compute total height of contiguous rows `start..end` using `working_heights`.
    pub fn rows_span_height(&self, working_heights: &[f64], start: usize, end: usize) -> f64 {
        if start >= end || start >= working_heights.len() {
            return 0.0;
        }
        let e = end.min(working_heights.len());
        let sum: f64 = working_heights[start..e].iter().sum();
        let gaps = e.saturating_sub(start).saturating_sub(1);
        sum + (gaps as f64) * 2.0 * self.cell_spacing.max(0.0)
    }

    /// Compute the total unsplit table height including outer cell spacing.
    pub fn total_height(&self, working_heights: &[f64]) -> f64 {
        if working_heights.is_empty() {
            return 0.0;
        }
        let sum: f64 = working_heights.iter().sum();
        sum + 2.0 * self.cell_spacing.max(0.0) * (working_heights.len() as f64)
    }
}

/// Configuration for [`split_table_advanced`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageSplitConfig {
    pub break_mode: PageBreakMode,
    /// Repeat header rows (`0..header_row_count`) at the top of continuation slices.
    pub repeat_header: bool,
    /// Maximum fraction of a continuation region's height that repeated headers may consume.
    pub max_header_page_ratio: f64,
    /// Prevent leaving repeating header rows stranded alone at the bottom of a page/column.
    pub orphan_header_guard: bool,
    /// Minimum body height (px) that must accompany header rows on the initial slice.
    pub min_body_height_with_header: f64,
    /// Minimum number of lines required to open a cell fragment when slicing mid-cell.
    pub min_lines_per_cell_fragment: usize,
    /// Close horizontal borders at synthetic page-break cuts (Hancom `break_cell_separate_line`).
    pub close_split_borders: bool,
    /// Reserved vertical space at the bottom of the final slice to keep a bottom caption attached.
    pub bottom_caption_reserve_height: f64,
    /// Continuation footer (`계속`), subtotal (`소계`), and carry-forward (`이월`) settings.
    pub continuation: ContinuationRowConfig,
    /// Safety cap on emitted slices.
    pub max_regions: usize,
}

impl Default for PageSplitConfig {
    fn default() -> Self {
        Self {
            break_mode: PageBreakMode::Cell,
            repeat_header: true,
            max_header_page_ratio: 0.5,
            orphan_header_guard: true,
            min_body_height_with_header: 16.0,
            min_lines_per_cell_fragment: 1,
            close_split_borders: false,
            bottom_caption_reserve_height: 0.0,
            continuation: ContinuationRowConfig::default(),
            max_regions: DEFAULT_MAX_SPLIT_REGIONS,
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Split Output Types
// ─────────────────────────────────────────────────────────────────────────────

/// A single cell (or continuation fragment of a split cell / straddling row-span) inside a slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitCellFragment {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// Slice-local bounding rectangle (`y = 0` at top of slice).
    pub local_rect: RectPx,
    /// Visual line range `[start..end)` painted inside this fragment.
    pub line_range: Range<usize>,
    /// Cumulative content vertical scroll offset (px) into this cell prior to this fragment.
    pub content_y_offset: f64,
    /// `true` if this fragment continues onto the next slice (cut at bottom).
    pub is_continuation_head: bool,
    /// `true` if this fragment resumes a cell started on an earlier slice (cut at top).
    pub is_continuation_tail: bool,
    /// `true` if this fragment belongs to a repeated header row block.
    pub is_repeated_header: bool,
    /// `true` if this fragment came from a straddling `row_span > 1` cell.
    pub is_row_span_slice: bool,
    pub border_flags: SplitBorderFlags,
}

/// Record of height redistribution applied to downstream spanned rows when a `row_span` cell
/// splits across pages and has leftover content exceeding nominal remaining row heights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowSpanRedistribution {
    pub cell_index: usize,
    pub after_slice_index: usize,
    pub remaining_rows: Range<usize>,
    pub remaining_content_height: f64,
    pub nominal_remaining_height: f64,
    pub added_deficit_height: f64,
}

/// One page or column slice produced by [`split_table_advanced`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvSplitSlice {
    pub slice_index: usize,
    pub page_index: usize,
    pub column_index: usize,
    pub region_kind: SplitRegionKind,
    /// Body row range `[start..end)` touched (fully or partially) by this slice.
    pub row_range: Range<usize>,
    pub repeated_header_rows: usize,
    pub header_height: f64,
    pub carry_forward_row: Option<ContinuationRowSlice>,
    pub body_height: f64,
    pub subtotal_row: Option<ContinuationRowSlice>,
    pub continuation_notice_row: Option<ContinuationRowSlice>,
    pub total_height: f64,
    pub pushed_to_next_region: bool,
    pub cells: Vec<SplitCellFragment>,
    /// Active straddling `row_span` cell indices continuing past the bottom of this slice.
    pub outgoing_straddle_cells: Vec<usize>,
}

/// Full result of [`split_table_advanced`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvSplitResult {
    pub slices: Vec<AdvSplitSlice>,
    pub header_row_count: usize,
    pub header_repeat_suppressed: bool,
    pub orphan_header_prevented: bool,
    pub bottom_caption_pulled_last_row: bool,
    pub forced_overflow_breaks: usize,
    pub redistributions: Vec<RowSpanRedistribution>,
    pub final_row_heights: Vec<f64>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Active Multi-Page Row-Span & Mid-Row State Machine
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct ActiveCellState {
    consumed_lines: usize,
    consumed_content_height: f64,
    total_content_height: f64,
    pages_spanned: usize,
}

impl ActiveCellState {
    fn from_cell(cell: &SplitCellContent) -> Self {
        let lines = cell.effective_lines();
        let total_h: f64 = if !lines.is_empty() {
            lines.iter().sum()
        } else {
            cell.total_content_height.max(0.0)
        };
        Self {
            consumed_lines: 0,
            consumed_content_height: 0.0,
            total_content_height: total_h,
            pages_spanned: 0,
        }
    }

    fn remaining_content_height(&self) -> f64 {
        (self.total_content_height - self.consumed_content_height).max(0.0)
    }
}

/// Split a table across an arbitrary sequence of pages or newspaper columns.
pub fn split_table_advanced(
    input: &SplitTableInput,
    regions: &RegionSequenceSpec,
    config: &PageSplitConfig,
) -> AdvSplitResult {
    let nrows = input.row_count;
    let mut working_heights: Vec<f64> = (0..nrows)
        .map(|r| input.rows.get(r).map_or(0.0, |row| row.height.max(0.0)))
        .collect();

    if nrows == 0 {
        return AdvSplitResult {
            slices: Vec::new(),
            header_row_count: 0,
            header_repeat_suppressed: false,
            orphan_header_prevented: false,
            bottom_caption_pulled_last_row: false,
            forced_overflow_breaks: 0,
            redistributions: Vec::new(),
            final_row_heights: working_heights,
        };
    }

    let header_rows = input.header_row_count.min(nrows);
    let header_h = input.rows_span_height(&working_heights, 0, header_rows);
    let full_h = regions.full_region_height.max(1.0);
    let ratio = config.max_header_page_ratio.clamp(0.05, 0.99);

    let header_repeat_suppressed =
        config.repeat_header && header_rows > 0 && header_h >= ratio * full_h - SPLIT_EPS;
    let effective_repeat_header =
        config.repeat_header && header_rows > 0 && !header_repeat_suppressed;

    let total_unsplit_h = input.total_height(&working_heights);
    let first_region = regions.region_at(0);
    let bottom_cap_reserve = config.bottom_caption_reserve_height.max(0.0);

    // Fast path 1: PageBreakMode::None (keep entire table atomic).
    if config.break_mode == PageBreakMode::None {
        let fits_first =
            total_unsplit_h + bottom_cap_reserve <= first_region.available_height + SPLIT_EPS;
        let target_step = if fits_first { 0 } else { 1 };
        let reg = regions.region_at(target_step);
        let slice = build_atomic_single_slice(input, &working_heights, reg, !fits_first);
        return AdvSplitResult {
            slices: vec![slice],
            header_row_count: header_rows,
            header_repeat_suppressed,
            orphan_header_prevented: false,
            bottom_caption_pulled_last_row: false,
            forced_overflow_breaks: 0,
            redistributions: Vec::new(),
            final_row_heights: working_heights,
        };
    }

    // Fast path 2: Entire table + optional bottom caption reserve fits on first region.
    if total_unsplit_h + bottom_cap_reserve <= first_region.available_height + SPLIT_EPS {
        let slice = build_atomic_single_slice(input, &working_heights, first_region, false);
        return AdvSplitResult {
            slices: vec![slice],
            header_row_count: header_rows,
            header_repeat_suppressed,
            orphan_header_prevented: false,
            bottom_caption_pulled_last_row: false,
            forced_overflow_breaks: 0,
            redistributions: Vec::new(),
            final_row_heights: working_heights,
        };
    }

    // Orphan-header guard check on region 0 before committing any rows.
    let mut region_step = 0usize;
    let mut pushed_first = false;
    let mut orphan_header_prevented = false;

    let first_body_row = header_rows;
    let has_body_rows = first_body_row < nrows;

    if has_body_rows {
        let first_body_h = working_heights[first_body_row];
        let first_body_cant_split = input.rows.get(first_body_row).is_some_and(|r| r.cant_split);
        let footer_reserve = config.continuation.bottom_reserve_height();
        let min_body_needed = if config.break_mode == PageBreakMode::Table || first_body_cant_split
        {
            first_body_h
        } else {
            let min_line_h = first_row_min_line_height(input, first_body_row)
                .max(config.min_body_height_with_header);
            min_line_h.min(first_body_h)
        };

        let header_plus_min_body = header_h + min_body_needed + footer_reserve;
        let would_orphan_header = config.orphan_header_guard
            && header_rows > 0
            && first_region.available_height < header_plus_min_body - SPLIT_EPS
            && first_region.available_height < regions.full_region_height - SPLIT_EPS;

        let cannot_fit_even_start = first_region.available_height
            < (if header_rows > 0 {
                header_h + min_body_needed
            } else {
                min_body_needed
            }) - SPLIT_EPS
            && first_region.available_height < regions.full_region_height - SPLIT_EPS;

        if would_orphan_header {
            orphan_header_prevented = true;
            pushed_first = true;
            region_step = 1;
        } else if cannot_fit_even_start {
            pushed_first = true;
            region_step = 1;
        }
    }

    // Initialize cell line/height states across all cells.
    let mut cell_states: BTreeMap<usize, ActiveCellState> = BTreeMap::new();
    for cell in &input.cells {
        cell_states.insert(cell.cell_index, ActiveCellState::from_cell(cell));
    }

    // Running subtotal state across pages (`col_index -> cumulative_sum`).
    let mut cumulative_subtotals: BTreeMap<usize, f64> = BTreeMap::new();
    for &col in &config.continuation.subtotal_columns {
        cumulative_subtotals.insert(col, 0.0);
    }
    let mut counted_rows: Vec<bool> = vec![false; nrows];

    let mut slices = Vec::new();
    let mut redistributions = Vec::new();
    let mut forced_overflow_breaks = 0usize;
    let mut bottom_caption_pulled_last_row = false;

    let mut cur_row = if header_rows > 0 { header_rows } else { 0 };
    // When a single row (row_span == 1) is split mid-row across pages under Cell mode,
    // `mid_row_remaining_h` tracks the remaining height of `cur_row` not yet consumed.
    let mut mid_row_remaining_h: Option<f64> = None;

    let max_regions = config.max_regions.max(1);
    let cs = input.cell_spacing.max(0.0);

    // Edge case: table consists ONLY of header rows (no body rows).
    if !has_body_rows {
        let reg = regions.region_at(region_step);
        let slice = build_atomic_single_slice(input, &working_heights, reg, pushed_first);
        return AdvSplitResult {
            slices: vec![slice],
            header_row_count: header_rows,
            header_repeat_suppressed,
            orphan_header_prevented,
            bottom_caption_pulled_last_row: false,
            forced_overflow_breaks: 0,
            redistributions,
            final_row_heights: working_heights,
        };
    }

    while cur_row < nrows && slices.len() < max_regions {
        let slice_index = slices.len();
        let region = regions.region_at(region_step);
        let is_first_slice = slice_index == 0;

        let include_header = header_rows > 0 && (is_first_slice || effective_repeat_header);
        let slice_header_rows = if include_header { header_rows } else { 0 };
        let slice_header_h = if include_header { header_h } else { 0.0 };

        let include_carry_forward = !is_first_slice
            && config.continuation.emit_carry_forward_header
            && config.continuation.enable_subtotal_row;
        let carry_forward_h = if include_carry_forward {
            config.continuation.carry_forward_row_height.max(0.0)
        } else {
            0.0
        };

        // Check if ALL remaining body rows fit on this slice without needing continuation footers!
        let remaining_body_h =
            remaining_height_from(&working_heights, cur_row, mid_row_remaining_h, cs);
        let top_overhead = slice_header_h + carry_forward_h;
        let full_avail = region.available_height.max(1.0);

        let all_remaining_fit_with_caption =
            top_overhead + remaining_body_h + bottom_cap_reserve <= full_avail + SPLIT_EPS;

        let footer_reserve = if all_remaining_fit_with_caption {
            0.0
        } else {
            config.continuation.bottom_reserve_height()
        };

        let body_budget = (full_avail - top_overhead - footer_reserve).max(1.0);

        // Determine how many rows (and optional partial tail row) fit into `body_budget`.
        let mut slice_rows_end = cur_row;
        let mut consumed_body_h = 0.0_f64;
        let mut partial_last_row: Option<(usize, f64)> = None; // (row_idx, allocated_height_on_this_slice)
        let mut next_mid_row_remaining: Option<f64> = None;

        let mut r = cur_row;
        while r < nrows {
            let row_h = if r == cur_row {
                mid_row_remaining_h.unwrap_or(working_heights[r])
            } else {
                working_heights[r]
            };
            let gap = if r > cur_row { 2.0 * cs } else { 0.0 };
            let row_cant_split = input.rows.get(r).is_some_and(|spec| spec.cant_split);

            if consumed_body_h + gap + row_h <= body_budget + SPLIT_EPS {
                consumed_body_h += gap + row_h;
                slice_rows_end = r + 1;
                r += 1;
            } else {
                // Row `r` does NOT fit whole inside `body_budget`.
                let space_left = (body_budget - consumed_body_h - gap).max(0.0);

                let can_split_row = config.break_mode == PageBreakMode::Cell && !row_cant_split;

                if can_split_row && space_left > SPLIT_EPS {
                    // Check whether at least `min_lines_per_cell_fragment` fits in every active cell on row `r`,
                    // or if we can slice cleanly at a visual line boundary.
                    let slice_h = compute_row_line_split_height(
                        input,
                        &cell_states,
                        r,
                        space_left,
                        config.min_lines_per_cell_fragment,
                    );
                    if slice_h > SPLIT_EPS && slice_h < row_h - SPLIT_EPS {
                        consumed_body_h += gap + slice_h;
                        partial_last_row = Some((r, slice_h));
                        next_mid_row_remaining = Some((row_h - slice_h).max(0.0));
                        slice_rows_end = r + 1;
                        break;
                    }
                }

                // If we placed ZERO rows so far on this slice, force forward progress to avoid infinite loop!
                if slice_rows_end == cur_row {
                    forced_overflow_breaks = forced_overflow_breaks.saturating_add(1);
                    if can_split_row && row_h > body_budget + SPLIT_EPS {
                        // Force-consume at least 1 line or body_budget.
                        let forced_h = body_budget.min(row_h).max(1.0);
                        consumed_body_h = forced_h;
                        partial_last_row = Some((r, forced_h));
                        next_mid_row_remaining = Some((row_h - forced_h).max(0.0));
                        slice_rows_end = r + 1;
                    } else {
                        // Whole cant_split / Table-mode row placed atomically despite overflow.
                        consumed_body_h = row_h;
                        slice_rows_end = r + 1;
                    }
                }
                break;
            }
        }

        // Bottom-caption keep-with-table check: if we reached the very end of the table (`slice_rows_end == nrows`
        // and no partial row), verify there is room for `bottom_caption_reserve_height`. If not, and we have
        // at least 2 body rows on this slice, pull the final row onto the next page so it travels with the caption!
        let reached_table_end = slice_rows_end == nrows && partial_last_row.is_none();
        if reached_table_end
            && bottom_cap_reserve > SPLIT_EPS
            && top_overhead + consumed_body_h + bottom_cap_reserve > full_avail + SPLIT_EPS
            && slice_rows_end > cur_row + 1
        {
            slice_rows_end -= 1;
            bottom_caption_pulled_last_row = true;
        }

        // Also enforce `keep_with_next` on the final complete row of a non-final slice (when >= 2 rows present).
        let is_final_slice = slice_rows_end == nrows && partial_last_row.is_none();
        if !is_final_slice
            && partial_last_row.is_none()
            && slice_rows_end > cur_row + 1
            && input
                .rows
                .get(slice_rows_end - 1)
                .is_some_and(|spec| spec.keep_with_next)
        {
            slice_rows_end -= 1;
        }

        // Under `PageBreakMode::Table`, if a straddling `row_span > 1` cell has `cant_split == true`
        // and starts after `cur_row`, pull `slice_rows_end` back to its `origin_row` to keep it atomic.
        if !is_final_slice
            && config.break_mode == PageBreakMode::Table
            && partial_last_row.is_none()
        {
            let mut pull_back = slice_rows_end;
            for cell in &input.cells {
                if cell.cant_split
                    && cell.row_span > 1
                    && cell.origin_row >= cur_row
                    && cell.origin_row < pull_back
                    && cell.end_row() > pull_back
                {
                    pull_back = cell.origin_row;
                }
            }
            if pull_back > cur_row && pull_back < slice_rows_end {
                slice_rows_end = pull_back;
            }
        }

        // Emit slice fragments!
        let mut fragments = Vec::new();
        let mut cursor_y = 0.0_f64;

        // 1. Header fragments.
        if include_header {
            emit_header_fragments(
                input,
                &working_heights,
                header_rows,
                !is_first_slice,
                &mut fragments,
            );
            cursor_y += slice_header_h;
        }

        // 2. Carry-forward row (`이월`) below repeated header on continuation pages.
        let carry_forward_row = if include_carry_forward {
            let cf = build_continuation_row(
                ContinuationRowKind::CarryForward,
                &config.continuation.carry_forward_label,
                cursor_y,
                carry_forward_h,
                &config.continuation.subtotal_columns,
                &cumulative_subtotals,
                config.continuation.decimal_places,
            );
            cursor_y += carry_forward_h;
            Some(cf)
        } else {
            None
        };

        let body_top_y = cursor_y;

        // Compute per-row local Y & local height within this slice (`cur_row..slice_rows_end`).
        let mut local_row_ys: Vec<(usize, f64, f64)> =
            Vec::with_capacity(slice_rows_end.saturating_sub(cur_row));
        let mut ry = body_top_y;
        for (offset, &wh) in working_heights[cur_row..slice_rows_end].iter().enumerate() {
            let row_idx = cur_row + offset;
            let h = if let Some((pr, ph)) = partial_last_row
                && pr == row_idx
            {
                ph
            } else if row_idx == cur_row {
                mid_row_remaining_h.unwrap_or(wh)
            } else {
                wh
            };
            local_row_ys.push((row_idx, ry, h));
            ry += h + 2.0 * cs;
        }
        let actual_body_h = if let Some(&(_, last_y, last_h)) = local_row_ys.last() {
            (last_y + last_h - body_top_y).max(0.0)
        } else {
            0.0
        };

        // Accumulate per-slice and cumulative subtotals for rows newly covered on this slice.
        let mut slice_subtotals: BTreeMap<usize, f64> = BTreeMap::new();
        for &col in &config.continuation.subtotal_columns {
            slice_subtotals.insert(col, 0.0);
        }
        for &(row_idx, _, _) in &local_row_ys {
            if !counted_rows[row_idx] {
                counted_rows[row_idx] = true;
                if let Some(row_spec) = input.rows.get(row_idx) {
                    for &(col_idx, val) in &row_spec.numeric_values {
                        if let Some(slot) = slice_subtotals.get_mut(&col_idx) {
                            *slot += val;
                        }
                        if let Some(cum) = cumulative_subtotals.get_mut(&col_idx) {
                            *cum += val;
                        }
                    }
                }
            }
        }

        // 3. Emit body cell fragments (including straddling `row_span > 1` cells across 3+ pages!).
        let mut outgoing_straddle_cells = Vec::new();
        let slice_end_exclusive = slice_rows_end;
        let is_last_row_partial = partial_last_row.is_some();

        for cell in &input.cells {
            if cell.origin_row < header_rows {
                continue;
            }
            let c_start = cell.origin_row;
            let c_end = cell.end_row();
            // Cell intersects `[cur_row, slice_end_exclusive)`?
            if c_end <= cur_row || c_start >= slice_end_exclusive {
                continue;
            }

            let overlap_start = c_start.max(cur_row);
            let overlap_end = c_end.min(slice_end_exclusive);

            let frag_top_y = local_row_ys
                .iter()
                .find(|&&(ri, _, _)| ri == overlap_start)
                .map_or(body_top_y, |&(_, y, _)| y);
            let frag_bottom_y = local_row_ys
                .iter()
                .find(|&&(ri, _, _)| ri == overlap_end.saturating_sub(1))
                .map_or(frag_top_y, |&(_, y, h)| y + h);
            let frag_h = (frag_bottom_y - frag_top_y).max(0.0);

            let is_continuation_tail =
                c_start < cur_row || (c_start == cur_row && mid_row_remaining_h.is_some());
            let continues_past_bottom = c_end > slice_end_exclusive
                || (is_last_row_partial
                    && c_end == slice_end_exclusive
                    && partial_last_row.is_some_and(|(pr, _)| pr == c_end - 1));

            let lines = cell.effective_lines();
            let state = cell_states
                .entry(cell.cell_index)
                .or_insert_with(|| ActiveCellState::from_cell(cell));

            let content_y_offset = state.consumed_content_height;
            let line_start = state.consumed_lines;

            let line_end = if !continues_past_bottom {
                // Final fragment of this cell: consume all remaining lines!
                lines.len()
            } else {
                // Intermediate/head fragment: fit as many lines as fit within available fragment height.
                let pad_top = if !is_continuation_tail {
                    cell.padding.top
                } else {
                    0.0
                };
                let avail_content_h = (frag_h - pad_top).max(0.0);
                take_fitting_lines(
                    &lines,
                    line_start,
                    avail_content_h,
                    if state.pages_spanned == 0 {
                        config
                            .min_lines_per_cell_fragment
                            .min(lines.len().saturating_sub(line_start))
                    } else {
                        0
                    },
                )
            };

            let slice_content_h: f64 = lines[line_start..line_end].iter().sum();
            state.consumed_lines = line_end;
            state.consumed_content_height += slice_content_h;
            state.pages_spanned = state.pages_spanned.saturating_add(1);
            if continues_past_bottom && cell.row_span > 1 {
                outgoing_straddle_cells.push(cell.cell_index);
            }

            let border_flags = SplitBorderFlags {
                top: !is_continuation_tail || config.close_split_borders,
                bottom: !continues_past_bottom || config.close_split_borders,
                left: true,
                right: true,
            };

            fragments.push(SplitCellFragment {
                cell_index: cell.cell_index,
                origin_row: cell.origin_row,
                origin_col: cell.origin_col,
                row_span: cell.row_span,
                col_span: cell.col_span,
                local_rect: RectPx {
                    x: cell.x,
                    y: frag_top_y,
                    width: cell.width,
                    height: frag_h,
                },
                line_range: line_start..line_end,
                content_y_offset,
                is_continuation_head: continues_past_bottom,
                is_continuation_tail,
                is_repeated_header: false,
                is_row_span_slice: cell.row_span > 1
                    && (is_continuation_tail || continues_past_bottom),
                border_flags,
            });
        }

        cursor_y = body_top_y + actual_body_h;

        // 4. Redistribute remaining content height for any outgoing straddling `row_span > 1` cells
        //    onto their remaining downstream spanned rows (`slice_end_exclusive..cell.end_row()`)!
        if !outgoing_straddle_cells.is_empty() && !is_last_row_partial {
            for &cid in &outgoing_straddle_cells {
                if let Some(cell) = input.cells.iter().find(|c| c.cell_index == cid)
                    && let Some(state) = cell_states.get(&cid)
                {
                    let rem_start = slice_end_exclusive;
                    let rem_end = cell.end_row().min(nrows);
                    if rem_start < rem_end {
                        let rem_content_h = state.remaining_content_height() + cell.padding.bottom;
                        let nominal_rem_h =
                            input.rows_span_height(&working_heights, rem_start, rem_end);
                        if rem_content_h > nominal_rem_h + SPLIT_EPS {
                            let deficit = rem_content_h - nominal_rem_h;
                            redistribute_deficit_across_rows(
                                &mut working_heights[rem_start..rem_end],
                                deficit,
                            );
                            redistributions.push(RowSpanRedistribution {
                                cell_index: cid,
                                after_slice_index: slice_index,
                                remaining_rows: rem_start..rem_end,
                                remaining_content_height: rem_content_h,
                                nominal_remaining_height: nominal_rem_h,
                                added_deficit_height: deficit,
                            });
                        }
                    }
                }
            }
        }

        // 5. Synthesize bottom subtotal (`소계`) and continuation (`계속`) rows on non-final slices.
        let actually_final = slice_end_exclusive == nrows && !is_last_row_partial;
        let subtotal_row = if !actually_final && config.continuation.enable_subtotal_row {
            let map_ref = if config.continuation.cumulative_subtotals {
                &cumulative_subtotals
            } else {
                &slice_subtotals
            };
            let sh = config.continuation.subtotal_row_height.max(0.0);
            let row = build_continuation_row(
                ContinuationRowKind::Subtotal,
                &config.continuation.subtotal_label,
                cursor_y,
                sh,
                &config.continuation.subtotal_columns,
                map_ref,
                config.continuation.decimal_places,
            );
            cursor_y += sh;
            Some(row)
        } else {
            None
        };

        let continuation_notice_row =
            if !actually_final && config.continuation.enable_continuation_footer {
                let ch = config.continuation.continuation_row_height.max(0.0);
                let row = build_continuation_row(
                    ContinuationRowKind::ContinuationNotice,
                    &config.continuation.continuation_label,
                    cursor_y,
                    ch,
                    &[],
                    &cumulative_subtotals,
                    config.continuation.decimal_places,
                );
                cursor_y += ch;
                Some(row)
            } else {
                None
            };

        slices.push(AdvSplitSlice {
            slice_index,
            page_index: region.page_index,
            column_index: region.column_index,
            region_kind: region.region_kind,
            row_range: cur_row..slice_end_exclusive,
            repeated_header_rows: slice_header_rows,
            header_height: slice_header_h,
            carry_forward_row,
            body_height: actual_body_h,
            subtotal_row,
            continuation_notice_row,
            total_height: cursor_y,
            pushed_to_next_region: is_first_slice && pushed_first,
            cells: fragments,
            outgoing_straddle_cells,
        });

        // Advance cursors to next region.
        if let Some((pr, _)) = partial_last_row {
            cur_row = pr;
            mid_row_remaining_h = next_mid_row_remaining;
            if mid_row_remaining_h.is_some_and(|rem| rem <= SPLIT_EPS) {
                cur_row = pr + 1;
                mid_row_remaining_h = None;
            }
        } else {
            cur_row = slice_end_exclusive;
            mid_row_remaining_h = None;
        }
        region_step = region_step.saturating_add(1);
    }

    AdvSplitResult {
        slices,
        header_row_count: header_rows,
        header_repeat_suppressed,
        orphan_header_prevented,
        bottom_caption_pulled_last_row,
        forced_overflow_breaks,
        redistributions,
        final_row_heights: working_heights,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Helper Functions
// ─────────────────────────────────────────────────────────────────────────────

fn build_atomic_single_slice(
    input: &SplitTableInput,
    working_heights: &[f64],
    region: SplitRegionBudget,
    pushed_to_next_region: bool,
) -> AdvSplitSlice {
    let cs = input.cell_spacing.max(0.0);
    let mut row_ys = Vec::with_capacity(working_heights.len());
    let mut cursor = cs;
    for &h in working_heights {
        row_ys.push(cursor);
        cursor += h + 2.0 * cs;
    }

    let header_rows = input.header_row_count.min(working_heights.len());
    let header_h = input.rows_span_height(working_heights, 0, header_rows);
    let total_h = input.total_height(working_heights);
    let body_h = (total_h - header_h).max(0.0);

    let mut fragments = Vec::with_capacity(input.cells.len());
    for cell in &input.cells {
        let r0 = cell.origin_row.min(working_heights.len().saturating_sub(1));
        let y = row_ys.get(r0).copied().unwrap_or(cs);
        let h = input.rows_span_height(working_heights, r0, cell.end_row());
        let line_count = cell.effective_lines().len();
        fragments.push(SplitCellFragment {
            cell_index: cell.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            row_span: cell.row_span,
            col_span: cell.col_span,
            local_rect: RectPx {
                x: cell.x,
                y,
                width: cell.width,
                height: h,
            },
            line_range: 0..line_count,
            content_y_offset: 0.0,
            is_continuation_head: false,
            is_continuation_tail: false,
            is_repeated_header: false,
            is_row_span_slice: false,
            border_flags: SplitBorderFlags::default(),
        });
    }

    AdvSplitSlice {
        slice_index: 0,
        page_index: region.page_index,
        column_index: region.column_index,
        region_kind: region.region_kind,
        row_range: header_rows..working_heights.len(),
        repeated_header_rows: header_rows,
        header_height: header_h,
        carry_forward_row: None,
        body_height: body_h,
        subtotal_row: None,
        continuation_notice_row: None,
        total_height: total_h,
        pushed_to_next_region,
        cells: fragments,
        outgoing_straddle_cells: Vec::new(),
    }
}

fn emit_header_fragments(
    input: &SplitTableInput,
    working_heights: &[f64],
    header_rows: usize,
    is_repeated: bool,
    out: &mut Vec<SplitCellFragment>,
) {
    let cs = input.cell_spacing.max(0.0);
    let mut row_ys = Vec::with_capacity(header_rows);
    let mut y = 0.0_f64;
    for &h in working_heights.iter().take(header_rows) {
        row_ys.push(y);
        y += h + 2.0 * cs;
    }

    for cell in &input.cells {
        if cell.origin_row >= header_rows {
            continue;
        }
        let r0 = cell.origin_row;
        let r1 = cell.end_row().min(header_rows);
        let top = row_ys.get(r0).copied().unwrap_or(0.0);
        let h = input.rows_span_height(working_heights, r0, r1);
        let lines = cell.effective_lines().len();
        out.push(SplitCellFragment {
            cell_index: cell.cell_index,
            origin_row: cell.origin_row,
            origin_col: cell.origin_col,
            row_span: r1.saturating_sub(r0).max(1),
            col_span: cell.col_span,
            local_rect: RectPx {
                x: cell.x,
                y: top,
                width: cell.width,
                height: h,
            },
            line_range: 0..lines,
            content_y_offset: 0.0,
            is_continuation_head: false,
            is_continuation_tail: false,
            is_repeated_header: is_repeated,
            is_row_span_slice: false,
            border_flags: SplitBorderFlags::default(),
        });
    }
}

fn remaining_height_from(
    working_heights: &[f64],
    cur_row: usize,
    mid_row_remaining_h: Option<f64>,
    cs: f64,
) -> f64 {
    if cur_row >= working_heights.len() {
        return 0.0;
    }
    let mut total = 0.0_f64;
    for (offset, &rh) in working_heights[cur_row..].iter().enumerate() {
        if offset > 0 {
            total += 2.0 * cs;
        }
        if offset == 0 {
            total += mid_row_remaining_h.unwrap_or(rh);
        } else {
            total += rh;
        }
    }
    total
}

fn first_row_min_line_height(input: &SplitTableInput, row_idx: usize) -> f64 {
    let mut min_needed = 0.0_f64;
    for cell in &input.cells {
        if cell.origin_row == row_idx {
            let lines = cell.effective_lines();
            if let Some(&first_lh) = lines.first() {
                min_needed = min_needed.max(first_lh + cell.padding.top);
            }
        }
    }
    min_needed
}

fn compute_row_line_split_height(
    input: &SplitTableInput,
    states: &BTreeMap<usize, ActiveCellState>,
    row_idx: usize,
    space_left: f64,
    min_lines: usize,
) -> f64 {
    let mut best_h = 0.0_f64;
    let mut found_splittable = false;
    for cell in &input.cells {
        if cell.origin_row != row_idx || cell.row_span > 1 {
            continue;
        }
        let lines = cell.effective_lines();
        if lines.is_empty() {
            continue;
        }
        let start = states.get(&cell.cell_index).map_or(0, |s| s.consumed_lines);
        if start >= lines.len() {
            continue;
        }
        let pad_top = if start == 0 { cell.padding.top } else { 0.0 };
        let avail = (space_left - pad_top).max(0.0);
        let end = take_fitting_lines(&lines, start, avail, 0);
        let taken = end.saturating_sub(start);
        if taken >= min_lines.max(1) {
            found_splittable = true;
            let content_h: f64 = lines[start..end].iter().sum();
            best_h = best_h.max(pad_top + content_h);
        }
    }
    if found_splittable {
        best_h.min(space_left)
    } else {
        0.0
    }
}

fn take_fitting_lines(lines: &[f64], start: usize, avail_height: f64, min_lines: usize) -> usize {
    if start >= lines.len() {
        return lines.len();
    }
    let mut acc = 0.0_f64;
    let mut end = start;
    while end < lines.len() {
        let lh = lines[end].max(0.0);
        if acc + lh <= avail_height + SPLIT_EPS {
            acc += lh;
            end += 1;
        } else {
            break;
        }
    }
    if end.saturating_sub(start) < min_lines {
        end = (start + min_lines).min(lines.len());
    }
    end
}

fn redistribute_deficit_across_rows(slice: &mut [f64], deficit: f64) {
    if slice.is_empty() || deficit <= SPLIT_EPS {
        return;
    }
    let sum: f64 = slice.iter().sum();
    if sum > SPLIT_EPS {
        for h in slice.iter_mut() {
            *h += deficit * (*h / sum);
        }
    } else {
        let share = deficit / (slice.len() as f64);
        for h in slice.iter_mut() {
            *h += share;
        }
    }
}

fn build_continuation_row(
    kind: ContinuationRowKind,
    label: &str,
    y_offset: f64,
    height: f64,
    columns: &[usize],
    values: &BTreeMap<usize, f64>,
    decimal_places: usize,
) -> ContinuationRowSlice {
    let mut column_values = Vec::with_capacity(columns.len());
    let mut formatted_cells = Vec::with_capacity(columns.len() + 1);
    formatted_cells.push((0, label.to_string()));
    for &col in columns {
        let val = values.get(&col).copied().unwrap_or(0.0);
        column_values.push((col, val));
        let formatted = format_subtotal_number(val, decimal_places);
        if col == 0 {
            formatted_cells[0].1 = format!("{label}: {formatted}");
        } else {
            formatted_cells.push((col, formatted));
        }
    }
    ContinuationRowSlice {
        kind,
        label: label.to_string(),
        y_offset,
        height,
        column_values,
        formatted_cells,
    }
}

fn format_subtotal_number(val: f64, decimal_places: usize) -> String {
    let rounded = if decimal_places == 0 {
        format!("{val:.0}")
    } else {
        let prec = decimal_places.min(6);
        format!("{val:.prec$}")
    };
    let (neg, body) = if let Some(stripped) = rounded.strip_prefix('-') {
        (true, stripped)
    } else {
        (false, rounded.as_str())
    };
    let (int_part, frac_part) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let mut with_commas = String::with_capacity(int_part.len() + int_part.len() / 3 + 2);
    if neg {
        with_commas.push('-');
    }
    for (idx, ch) in int_part.chars().enumerate() {
        let rem = int_part.len() - idx;
        if idx > 0 && rem % 3 == 0 {
            with_commas.push(',');
        }
        with_commas.push(ch);
    }
    if let Some(frac) = frac_part {
        with_commas.push('.');
        with_commas.push_str(frac);
    }
    with_commas
}

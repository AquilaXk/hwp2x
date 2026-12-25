//! Cache-line-aligned (`#[repr(C, align(64))]`) bit-packed Structure-of-Arrays (SoA)
//! table solver (`FastTableGrid`) with O(words) sparse occupancy and Fenwick Tree
//! (Binary Indexed Tree) incremental row-height prefix sums.
//!
//! Designed for 1,000+ row × 50+ col institutional tables (government budgets, statistical
//! yearbooks, financial ledgers):
//! - `BitPackedOccupancy`: 64-bit word bitmap with O(words) free-slot scans (`trailing_ones`),
//!   multi-row bitmask collision detection, and span clamping.
//! - `FenwickRowHeights`: O(log R) incremental row-height updates, O(log R) `row_y` / range
//!   queries, and O(log R) Fenwick binary lifting for `find_row_at_y` and `find_page_break_row`.
//! - 100% safe, deterministic Rust & WebAssembly compatible (zero `unsafe`).

use crate::renderer::table_layout::grid::TableGrid;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const GRID_EPS: f64 = 1e-9;

/// Bit flags packed into `FastTableGrid::cell_flags`.
pub const CELL_FLAG_HEADER: u8 = 1 << 0;
pub const CELL_FLAG_CLAMPED: u8 = 1 << 1;

/// Cache-line-aligned (`64`-byte) bit-packed 2D occupancy bitmap (`1` bit per `(row, col)` slot).
#[repr(C, align(64))]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BitPackedOccupancy {
    rows: usize,
    cols: usize,
    words_per_row: usize,
    occupied_slots: usize,
    bits: Vec<u64>,
}

impl BitPackedOccupancy {
    /// Allocate an empty `rows × cols` bit-packed occupancy grid.
    pub fn new(rows: usize, cols: usize) -> Self {
        let words_per_row = cols.div_ceil(64);
        Self {
            rows,
            cols,
            words_per_row,
            occupied_slots: 0,
            bits: vec![0u64; rows.saturating_mul(words_per_row)],
        }
    }

    pub const fn rows(&self) -> usize {
        self.rows
    }

    pub const fn cols(&self) -> usize {
        self.cols
    }

    pub const fn words_per_row(&self) -> usize {
        self.words_per_row
    }

    pub const fn occupied_slots(&self) -> usize {
        self.occupied_slots
    }

    /// O(1) slot occupancy query.
    #[inline]
    pub fn is_occupied(&self, row: usize, col: usize) -> bool {
        if row >= self.rows || col >= self.cols {
            return true;
        }
        let word_idx = row * self.words_per_row + (col >> 6);
        ((self.bits[word_idx] >> (col & 63)) & 1) != 0
    }

    /// O(words) scan returning the first unoccupied column `>= start_col` in `row`.
    pub fn next_free_col(&self, row: usize, start_col: usize) -> Option<usize> {
        if row >= self.rows || start_col >= self.cols {
            return None;
        }
        let row_base = row * self.words_per_row;
        let mut word_off = start_col >> 6;
        let bit_off = start_col & 63;

        while word_off < self.words_per_row {
            let mut word = self.bits[row_base + word_off];
            if word_off == (start_col >> 6) && bit_off > 0 {
                // Force bits below `bit_off` to occupied (`1`) so `trailing_ones` skips them.
                word |= (1u64 << bit_off) - 1;
            }
            if word != u64::MAX {
                let col = (word_off << 6) + (word.trailing_ones() as usize);
                return (col < self.cols).then_some(col);
            }
            word_off += 1;
        }
        None
    }

    /// O(r_span * span_words) bitmask collision test for rectangle `[r0..r0+r_span) × [c0..c0+c_span)`.
    pub fn is_rect_free(&self, r0: usize, c0: usize, r_span: usize, c_span: usize) -> bool {
        if r_span == 0 || c_span == 0 {
            return false;
        }
        let r1 = r0.saturating_add(r_span);
        let c1 = c0.saturating_add(c_span);
        if r1 > self.rows || c1 > self.cols {
            return false;
        }
        let w_start = c0 >> 6;
        let w_end = (c1 - 1) >> 6;
        let start_bit = c0 & 63;
        let end_bit = (c1 - 1) & 63;

        for r in r0..r1 {
            let row_base = r * self.words_per_row;
            if w_start == w_end {
                let mask = range_mask_u64(start_bit, end_bit);
                if (self.bits[row_base + w_start] & mask) != 0 {
                    return false;
                }
            } else {
                let first_mask = !0u64 << start_bit;
                if (self.bits[row_base + w_start] & first_mask) != 0 {
                    return false;
                }
                for w in (w_start + 1)..w_end {
                    if self.bits[row_base + w] != 0 {
                        return false;
                    }
                }
                let last_mask = range_mask_u64(0, end_bit);
                if (self.bits[row_base + w_end] & last_mask) != 0 {
                    return false;
                }
            }
        }
        true
    }

    /// Clamp a requested `(req_r_span, req_c_span)` anchored at `(r0, c0)` to the largest
    /// collision-free rectangle inside bounds. Returns `(clamped_r_span, clamped_c_span, was_clamped)`.
    pub fn clamp_span(
        &self,
        r0: usize,
        c0: usize,
        req_r_span: usize,
        req_c_span: usize,
    ) -> (usize, usize, bool) {
        if r0 >= self.rows || c0 >= self.cols || self.is_occupied(r0, c0) {
            return (0, 0, true);
        }
        let max_c_bound = req_c_span.max(1).min(self.cols - c0);
        let mut eff_c = 1usize;
        while eff_c < max_c_bound && !self.is_occupied(r0, c0 + eff_c) {
            eff_c += 1;
        }

        let max_r_bound = req_r_span.max(1).min(self.rows - r0);
        let mut eff_r = 1usize;
        while eff_r < max_r_bound && self.is_rect_free(r0 + eff_r, c0, 1, eff_c) {
            eff_r += 1;
        }

        let clamped = eff_r != req_r_span.max(1) || eff_c != req_c_span.max(1);
        (eff_r, eff_c, clamped)
    }

    /// Mark rectangle `[r0..r0+r_span) × [c0..c0+c_span)` occupied in O(r_span * span_words).
    pub fn mark_rect(&mut self, r0: usize, c0: usize, r_span: usize, c_span: usize) {
        if r_span == 0 || c_span == 0 {
            return;
        }
        let r1 = (r0 + r_span).min(self.rows);
        let c1 = (c0 + c_span).min(self.cols);
        if r0 >= r1 || c0 >= c1 {
            return;
        }
        let w_start = c0 >> 6;
        let w_end = (c1 - 1) >> 6;
        let start_bit = c0 & 63;
        let end_bit = (c1 - 1) & 63;

        for r in r0..r1 {
            let row_base = r * self.words_per_row;
            if w_start == w_end {
                let mask = range_mask_u64(start_bit, end_bit);
                let prev = self.bits[row_base + w_start];
                let newly = (mask & !prev).count_ones() as usize;
                self.bits[row_base + w_start] = prev | mask;
                self.occupied_slots += newly;
            } else {
                let first_mask = !0u64 << start_bit;
                let prev_f = self.bits[row_base + w_start];
                self.occupied_slots += (first_mask & !prev_f).count_ones() as usize;
                self.bits[row_base + w_start] = prev_f | first_mask;

                for w in (w_start + 1)..w_end {
                    let prev_m = self.bits[row_base + w];
                    self.occupied_slots += (!prev_m).count_ones() as usize;
                    self.bits[row_base + w] = u64::MAX;
                }

                let last_mask = range_mask_u64(0, end_bit);
                let prev_l = self.bits[row_base + w_end];
                self.occupied_slots += (last_mask & !prev_l).count_ones() as usize;
                self.bits[row_base + w_end] = prev_l | last_mask;
            }
        }
    }
}

#[inline]
const fn range_mask_u64(lo: usize, hi: usize) -> u64 {
    let width = hi - lo + 1;
    let ones = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    ones << lo
}

/// Cache-line-aligned (`64`-byte) Fenwick Tree (Binary Indexed Tree) maintaining
/// incremental row-height prefix sums with exact `cell_spacing` accounting.
///
/// Internally stores `stride[r] = row_height[r] + 2.0 * cell_spacing` in the BIT so:
/// - `row_y(r) = cell_spacing + stride_prefix(r)` in **O(log R)**
/// - `range_height(r0, r1) = stride_prefix(r1) - stride_prefix(r0) - 2.0 * cell_spacing` in **O(log R)**
/// - `find_row_at_y(y)` via single-pass Fenwick binary lifting in **O(log R)**
/// - `find_page_break_row(start_row, available_height)` via Fenwick binary lifting in **O(log R)**
#[repr(C, align(64))]
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FenwickRowHeights {
    row_count: usize,
    cell_spacing: f64,
    total_stride_sum: f64,
    heights: Vec<f64>,
    /// 1-indexed Binary Indexed Tree of length `row_count + 1` storing `h[r] + 2 * cs`.
    tree: Vec<f64>,
}

impl FenwickRowHeights {
    /// Create a Fenwick tree for `row_count` zero-height rows in O(R).
    pub fn new(row_count: usize, cell_spacing: f64) -> Self {
        Self::from_heights(&vec![0.0_f64; row_count], cell_spacing)
    }

    /// Build a Fenwick tree from initial `heights` in **O(R)** time.
    pub fn from_heights(heights: &[f64], cell_spacing: f64) -> Self {
        let row_count = heights.len();
        let cs = cell_spacing.max(0.0);
        let two_cs = 2.0 * cs;
        let clean_heights: Vec<f64> = heights.iter().map(|&h| h.max(0.0)).collect();
        let mut tree = vec![0.0_f64; row_count + 1];
        let mut total_stride_sum = 0.0_f64;

        // O(R) bottom-up Fenwick tree construction.
        for (i, &h) in clean_heights.iter().enumerate() {
            let stride = h + two_cs;
            total_stride_sum += stride;
            let idx = i + 1;
            tree[idx] += stride;
            let parent = idx + (idx & idx.wrapping_neg());
            if parent <= row_count {
                tree[parent] += tree[idx];
            }
        }

        Self {
            row_count,
            cell_spacing: cs,
            total_stride_sum,
            heights: clean_heights,
            tree,
        }
    }

    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    pub const fn cell_spacing(&self) -> f64 {
        self.cell_spacing
    }

    /// O(1) lookup of a single physical row's height.
    #[inline]
    pub fn row_height(&self, row: usize) -> f64 {
        self.heights.get(row).copied().unwrap_or(0.0)
    }

    /// Read-only slice of current physical row heights.
    pub fn heights(&self) -> &[f64] {
        &self.heights
    }

    /// O(log R) incremental row-height replacement (`new_height >= 0.0`).
    pub fn set_row_height(&mut self, row: usize, new_height: f64) {
        if row >= self.row_count {
            return;
        }
        let clamped = new_height.max(0.0);
        let delta = clamped - self.heights[row];
        if delta.abs() <= 0.0 {
            return;
        }
        self.heights[row] = clamped;
        self.add_tree_delta(row, delta);
    }

    /// O(log R) incremental row-height delta update (clamped so row height stays `>= 0.0`).
    pub fn add_row_height(&mut self, row: usize, delta: f64) {
        if row >= self.row_count {
            return;
        }
        let target = (self.heights[row] + delta).max(0.0);
        self.set_row_height(row, target);
    }

    /// Rebuild the Fenwick tree in O(R) to eliminate accumulated floating-point rounding drift.
    pub fn rebuild(&mut self) {
        let rebuilt = Self::from_heights(&self.heights, self.cell_spacing);
        self.tree = rebuilt.tree;
        self.total_stride_sum = rebuilt.total_stride_sum;
    }

    #[inline]
    fn add_tree_delta(&mut self, row: usize, delta: f64) {
        self.total_stride_sum += delta;
        let mut idx = row + 1;
        while idx <= self.row_count {
            self.tree[idx] += delta;
            idx += idx & idx.wrapping_neg();
        }
    }

    /// O(log R) prefix sum of `h[0..count] + 2 * cs * count`.
    #[inline]
    pub fn stride_prefix_sum(&self, count: usize) -> f64 {
        let mut idx = count.min(self.row_count);
        let mut sum = 0.0_f64;
        while idx > 0 {
            sum += self.tree[idx];
            idx -= idx & idx.wrapping_neg();
        }
        sum
    }

    /// O(log R) prefix sum of pure row heights `sum_{i=0..count} heights[i]` (excluding spacing).
    #[inline]
    pub fn prefix_height_sum(&self, count: usize) -> f64 {
        let k = count.min(self.row_count);
        (self.stride_prefix_sum(k) - 2.0 * self.cell_spacing * (k as f64)).max(0.0)
    }

    /// O(log R) vertical Y offset of `row` relative to table top (`0.0`), matching
    /// [`crate::renderer::table_layout::sizing::compute_axis_offsets`].
    #[inline]
    pub fn row_y(&self, row: usize) -> f64 {
        if self.row_count == 0 {
            return 0.0;
        }
        if row >= self.row_count {
            return self.total_height();
        }
        self.cell_spacing + self.stride_prefix_sum(row)
    }

    /// O(log R) vertical height spanned by contiguous rows `start_row..end_row`
    /// (including internal `2 * cell_spacing` gutters between spanned rows).
    #[inline]
    pub fn range_height(&self, start_row: usize, end_row: usize) -> f64 {
        if start_row >= end_row || start_row >= self.row_count {
            return 0.0;
        }
        let end = end_row.min(self.row_count);
        let stride_diff = self.stride_prefix_sum(end) - self.stride_prefix_sum(start_row);
        (stride_diff - 2.0 * self.cell_spacing).max(0.0)
    }

    /// O(1) total table height including top/bottom outer spacing (`cs`) and all internal gutters.
    #[inline]
    pub fn total_height(&self) -> f64 {
        if self.row_count == 0 {
            0.0
        } else {
            self.total_stride_sum.max(0.0)
        }
    }

    /// O(log R) Fenwick binary lifting query returning the row index containing vertical
    /// coordinate `y` (`0.0 <= y < total_height()`). Returns `None` if `row_count == 0`
    /// or `y >= total_height()`.
    pub fn find_row_at_y(&self, y: f64) -> Option<usize> {
        if self.row_count == 0 || !y.is_finite() || y < 0.0 || y >= self.total_height() {
            return None;
        }
        if y < self.cell_spacing {
            return Some(0);
        }
        let target = y - self.cell_spacing;
        let idx = self.binary_lift_upper_bound(target, self.row_count - 1);
        Some(idx)
    }

    /// O(log R) Fenwick binary lifting page-break search:
    /// Given `start_row` and `available_height`, returns the exclusive `end_row` (`>= start_row`)
    /// representing the maximal prefix `start_row..end_row` whose `range_height` fits within
    /// `available_height`.
    pub fn find_page_break_row(&self, start_row: usize, available_height: f64) -> usize {
        if start_row >= self.row_count || !available_height.is_finite() || available_height < 0.0 {
            return start_row.min(self.row_count);
        }
        let base_stride = self.stride_prefix_sum(start_row);
        // Condition: range_height(start, end) <= available_height
        // <=> stride_prefix(end) - base_stride - 2*cs <= available_height
        // <=> stride_prefix(end) <= base_stride + available_height + 2*cs
        let limit = base_stride + available_height + 2.0 * self.cell_spacing + GRID_EPS;
        let mut end_row = self.binary_lift_upper_bound(limit, self.row_count);
        if end_row < start_row {
            end_row = start_row;
        }
        // Guard against floating-point boundary over-inclusion.
        while end_row > start_row && self.range_height(start_row, end_row) > available_height + 1e-7
        {
            end_row -= 1;
        }
        // Guard against under-inclusion by 1 row at exact equality.
        while end_row < self.row_count
            && self.range_height(start_row, end_row + 1) <= available_height + 1e-9
        {
            end_row += 1;
        }
        end_row
    }

    /// Single-pass O(log R) Fenwick binary lifting returning the largest `idx <= max_idx`
    /// such that `stride_prefix_sum(idx) <= limit`.
    #[inline]
    fn binary_lift_upper_bound(&self, limit: f64, max_idx: usize) -> usize {
        let cap = max_idx.min(self.row_count);
        if cap == 0 || limit < 0.0 {
            return 0;
        }
        let mut bit = 1usize << (usize::BITS - 1 - cap.leading_zeros());
        let mut idx = 0usize;
        let mut acc = 0.0_f64;

        while bit > 0 {
            let next = idx + bit;
            if next <= cap && acc + self.tree[next] <= limit {
                idx = next;
                acc += self.tree[next];
            }
            bit >>= 1;
        }
        idx
    }
}

/// Compact cell descriptor pushed into [`FastTableGrid`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FastCellInput {
    pub row: u32,
    /// Explicit column index, or `None` to auto-place at the first free column in `row`.
    pub col: Option<u16>,
    pub row_span: u16,
    pub col_span: u16,
    pub border_fill_id: u16,
    pub is_header: bool,
    pub declared_width: f32,
    pub declared_height: f32,
}

impl FastCellInput {
    pub const fn new(row: u32, col: u16, declared_width: f32, declared_height: f32) -> Self {
        Self {
            row,
            col: Some(col),
            row_span: 1,
            col_span: 1,
            border_fill_id: 1,
            is_header: row == 0,
            declared_width,
            declared_height,
        }
    }
}

/// Page row-range slice emitted by [`FastTableGrid::paginate_rows`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FastPageSlice {
    pub page_index: usize,
    pub start_row: usize,
    pub end_row: usize,
    pub repeats_header: bool,
    pub slice_height: f64,
}

/// Cache-line-aligned (`#[repr(C, align(64))]`) Structure-of-Arrays (SoA) high-throughput
/// table grid solver built for 1,000+ row × 50+ col institutional tables.
#[repr(C, align(64))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FastTableGrid {
    row_count: usize,
    col_count: usize,
    cell_spacing: f64,
    header_rows: usize,
    occupancy: BitPackedOccupancy,
    row_heights: FenwickRowHeights,
    col_widths: Vec<f64>,
    col_xs: Vec<f64>,
    // Contiguous Structure-of-Arrays cell storage for cache-friendly hot-loop scans.
    cell_origin_rows: Vec<u32>,
    cell_origin_cols: Vec<u16>,
    cell_row_spans: Vec<u16>,
    cell_col_spans: Vec<u16>,
    cell_border_fill_ids: Vec<u16>,
    cell_flags: Vec<u8>,
    cell_declared_widths: Vec<f32>,
    cell_declared_heights: Vec<f32>,
}

impl FastTableGrid {
    /// Allocate an empty `row_count × col_count` SoA table grid.
    pub fn new(row_count: usize, col_count: usize, cell_spacing: f64) -> Self {
        let cs = cell_spacing.max(0.0);
        let default_col_w = vec![0.0_f64; col_count];
        let col_xs = compute_col_xs(&default_col_w, cs);
        Self {
            row_count,
            col_count,
            cell_spacing: cs,
            header_rows: 0,
            occupancy: BitPackedOccupancy::new(row_count, col_count),
            row_heights: FenwickRowHeights::new(row_count, cs),
            col_widths: default_col_w,
            col_xs,
            cell_origin_rows: Vec::new(),
            cell_origin_cols: Vec::new(),
            cell_row_spans: Vec::new(),
            cell_col_spans: Vec::new(),
            cell_border_fill_ids: Vec::new(),
            cell_flags: Vec::new(),
            cell_declared_widths: Vec::new(),
            cell_declared_heights: Vec::new(),
        }
    }

    /// Pre-reserve SoA cell capacity to avoid reallocations when ingesting large tables.
    pub fn with_cell_capacity(mut self, cap: usize) -> Self {
        self.cell_origin_rows.reserve(cap);
        self.cell_origin_cols.reserve(cap);
        self.cell_row_spans.reserve(cap);
        self.cell_col_spans.reserve(cap);
        self.cell_border_fill_ids.reserve(cap);
        self.cell_flags.reserve(cap);
        self.cell_declared_widths.reserve(cap);
        self.cell_declared_heights.reserve(cap);
        self
    }

    /// Convert an existing [`TableGrid`] into a [`FastTableGrid`] in linear time.
    pub fn from_table_grid(grid: &TableGrid, cell_spacing: f64) -> Self {
        let mut fast = Self::new(grid.row_count, grid.col_count, cell_spacing)
            .with_cell_capacity(grid.cells.len());
        fast.header_rows = grid.header_row_count();
        for c in &grid.cells {
            fast.push_cell(FastCellInput {
                row: c.origin_row as u32,
                col: Some(c.origin_col as u16),
                row_span: c.row_span as u16,
                col_span: c.col_span as u16,
                border_fill_id: c.border_fill_id,
                is_header: c.is_header,
                declared_width: c.declared_width as f32,
                declared_height: c.declared_height as f32,
            });
        }
        fast.solve_row_heights_from_declared();
        fast
    }

    pub const fn row_count(&self) -> usize {
        self.row_count
    }

    pub const fn col_count(&self) -> usize {
        self.col_count
    }

    pub const fn cell_spacing(&self) -> f64 {
        self.cell_spacing
    }

    pub fn cell_count(&self) -> usize {
        self.cell_origin_rows.len()
    }

    pub const fn header_rows(&self) -> usize {
        self.header_rows
    }

    pub fn set_header_rows(&mut self, header_rows: usize) {
        self.header_rows = header_rows.min(self.row_count);
    }

    pub fn occupancy(&self) -> &BitPackedOccupancy {
        &self.occupancy
    }

    pub fn fenwick(&self) -> &FenwickRowHeights {
        &self.row_heights
    }

    /// Push and place a cell using O(words) bit-packed occupancy collision detection & clamping.
    /// Returns the assigned `cell_index`, or `None` if no free slot exists in `input.row`.
    pub fn push_cell(&mut self, input: FastCellInput) -> Option<usize> {
        let r0 = input.row as usize;
        if r0 >= self.row_count || self.col_count == 0 {
            return None;
        }
        let c0 = match input.col {
            Some(c) => {
                let cu = usize::from(c);
                if cu < self.col_count && !self.occupancy.is_occupied(r0, cu) {
                    cu
                } else {
                    self.occupancy
                        .next_free_col(r0, cu.min(self.col_count - 1))?
                }
            }
            None => self.occupancy.next_free_col(r0, 0)?,
        };

        let req_r = usize::from(input.row_span.max(1));
        let req_c = usize::from(input.col_span.max(1));
        let (eff_r, eff_c, clamped) = self.occupancy.clamp_span(r0, c0, req_r, req_c);
        if eff_r == 0 || eff_c == 0 {
            return None;
        }

        self.occupancy.mark_rect(r0, c0, eff_r, eff_c);

        let mut flags = 0u8;
        if input.is_header {
            flags |= CELL_FLAG_HEADER;
            if r0 == self.header_rows {
                self.header_rows = (r0 + eff_r).min(self.row_count);
            }
        }
        if clamped {
            flags |= CELL_FLAG_CLAMPED;
        }

        let cell_idx = self.cell_origin_rows.len();
        self.cell_origin_rows.push(r0 as u32);
        self.cell_origin_cols.push(c0 as u16);
        self.cell_row_spans.push(eff_r as u16);
        self.cell_col_spans.push(eff_c as u16);
        self.cell_border_fill_ids.push(input.border_fill_id);
        self.cell_flags.push(flags);
        self.cell_declared_widths
            .push(input.declared_width.max(0.0));
        self.cell_declared_heights
            .push(input.declared_height.max(0.0));
        Some(cell_idx)
    }

    /// Set solved column widths and update cached column X offsets.
    pub fn set_col_widths(&mut self, widths: &[f64]) {
        self.col_widths.resize(self.col_count, 0.0);
        for (i, slot) in self.col_widths.iter_mut().enumerate() {
            *slot = widths.get(i).copied().unwrap_or(0.0).max(0.0);
        }
        self.col_xs = compute_col_xs(&self.col_widths, self.cell_spacing);
    }

    /// Solve initial row heights directly from contiguous SoA declared heights (single-row pass
    /// followed by `row_span > 1` deficit pass) and build the Fenwick tree in O(N + R).
    pub fn solve_row_heights_from_declared(&mut self) {
        let mut heights = vec![0.0_f64; self.row_count];
        let mut spanned = Vec::new();
        let n = self.cell_origin_rows.len();

        for i in 0..n {
            let r0 = self.cell_origin_rows[i] as usize;
            let rs = usize::from(self.cell_row_spans[i]);
            let dh = f64::from(self.cell_declared_heights[i]).max(0.0);
            if rs == 1 {
                if r0 < self.row_count && dh > heights[r0] {
                    heights[r0] = dh;
                }
            } else if rs > 1 {
                spanned.push(i);
            }
        }

        let two_cs = 2.0 * self.cell_spacing;
        for i in spanned {
            let r0 = self.cell_origin_rows[i] as usize;
            let rs = usize::from(self.cell_row_spans[i]);
            let r1 = (r0 + rs).min(self.row_count);
            if r0 >= r1 {
                continue;
            }
            let span_n = r1 - r0;
            let cur_sum: f64 = heights[r0..r1].iter().sum();
            let cur_total = cur_sum + two_cs * (span_n.saturating_sub(1) as f64);
            let dh = f64::from(self.cell_declared_heights[i]).max(0.0);
            if dh > cur_total + GRID_EPS {
                let deficit = dh - cur_total;
                if cur_sum > GRID_EPS {
                    for h in &mut heights[r0..r1] {
                        *h += deficit * (*h / cur_sum);
                    }
                } else {
                    let share = deficit / (span_n as f64);
                    for h in &mut heights[r0..r1] {
                        *h += share;
                    }
                }
            }
        }

        self.row_heights = FenwickRowHeights::from_heights(&heights, self.cell_spacing);
    }

    /// O(log R) incremental update of a single row's height.
    #[inline]
    pub fn set_row_height(&mut self, row: usize, height: f64) {
        self.row_heights.set_row_height(row, height);
    }

    /// O(log R) incremental delta update of a single row's height.
    #[inline]
    pub fn add_row_height(&mut self, row: usize, delta: f64) {
        self.row_heights.add_row_height(row, delta);
    }

    /// O(1) lookup of a row's current height.
    #[inline]
    pub fn row_height(&self, row: usize) -> f64 {
        self.row_heights.row_height(row)
    }

    /// O(log R) row Y-coordinate lookup.
    #[inline]
    pub fn row_y(&self, row: usize) -> f64 {
        self.row_heights.row_y(row)
    }

    /// O(log R) vertical span height for `start_row..end_row`.
    #[inline]
    pub fn range_height(&self, start_row: usize, end_row: usize) -> f64 {
        self.row_heights.range_height(start_row, end_row)
    }

    /// O(1) total table height.
    #[inline]
    pub fn total_height(&self) -> f64 {
        self.row_heights.total_height()
    }

    /// O(log R) row hit-test at vertical coordinate `y`.
    #[inline]
    pub fn find_row_at_y(&self, y: f64) -> Option<usize> {
        self.row_heights.find_row_at_y(y)
    }

    /// O(log R) page-break binary search from `start_row` within `available_height`.
    #[inline]
    pub fn find_page_break_row(&self, start_row: usize, available_height: f64) -> usize {
        self.row_heights
            .find_page_break_row(start_row, available_height)
    }

    /// Paginate the entire table in **O(P log R)** time using Fenwick binary lifting,
    /// applying the standard 50%-height safety guard for `repeat_header`.
    pub fn paginate_rows(&self, page_height: f64, repeat_header: bool) -> Vec<FastPageSlice> {
        if self.row_count == 0 || page_height <= GRID_EPS {
            return Vec::new();
        }
        let header_h = if repeat_header && self.header_rows > 0 {
            self.range_height(0, self.header_rows)
        } else {
            0.0
        };
        let can_repeat_header =
            repeat_header && self.header_rows > 0 && header_h < page_height * 0.5;

        let mut pages = Vec::new();
        let mut cursor = 0usize;
        let mut page_idx = 0usize;

        while cursor < self.row_count {
            let repeats_this_page = can_repeat_header && page_idx > 0 && cursor >= self.header_rows;
            let budget = if repeats_this_page {
                (page_height - header_h - 2.0 * self.cell_spacing).max(0.0)
            } else {
                page_height
            };
            let mut end_row = self.find_page_break_row(cursor, budget);
            // Guarantee forward progress even if a single row exceeds page height.
            if end_row <= cursor {
                end_row = (cursor + 1).min(self.row_count);
            }
            let body_h = self.range_height(cursor, end_row);
            let slice_height = if repeats_this_page {
                header_h + 2.0 * self.cell_spacing + body_h
            } else {
                body_h
            };
            pages.push(FastPageSlice {
                page_index: page_idx,
                start_row: cursor,
                end_row,
                repeats_header: repeats_this_page,
                slice_height,
            });
            cursor = end_row;
            page_idx += 1;
        }
        pages
    }

    /// Compute the outer [`RectPx`] of `cell_index` in O(log R) using column offsets and Fenwick sums.
    pub fn cell_rect(&self, cell_index: usize) -> Option<RectPx> {
        if cell_index >= self.cell_origin_rows.len() {
            return None;
        }
        let r0 = self.cell_origin_rows[cell_index] as usize;
        let c0 = usize::from(self.cell_origin_cols[cell_index]);
        let r1 = (r0 + usize::from(self.cell_row_spans[cell_index])).min(self.row_count);
        let c1 = (c0 + usize::from(self.cell_col_spans[cell_index])).min(self.col_count);

        let x = self.col_xs.get(c0).copied().unwrap_or(0.0);
        let w = if c0 < c1 && c1 <= self.col_widths.len() {
            let sum: f64 = self.col_widths[c0..c1].iter().sum();
            sum + 2.0 * self.cell_spacing * ((c1 - c0).saturating_sub(1) as f64)
        } else {
            0.0
        };
        let y = self.row_y(r0);
        let h = self.range_height(r0, r1);
        Some(RectPx {
            x,
            y,
            width: w,
            height: h,
        })
    }

    /// SoA accessors for zero-copy hot-loop inspection.
    pub fn origin_rows(&self) -> &[u32] {
        &self.cell_origin_rows
    }

    pub fn origin_cols(&self) -> &[u16] {
        &self.cell_origin_cols
    }

    pub fn row_spans(&self) -> &[u16] {
        &self.cell_row_spans
    }

    pub fn col_spans(&self) -> &[u16] {
        &self.cell_col_spans
    }

    pub fn border_fill_ids(&self) -> &[u16] {
        &self.cell_border_fill_ids
    }

    pub fn cell_flags(&self) -> &[u8] {
        &self.cell_flags
    }
}

fn compute_col_xs(col_widths: &[f64], cell_spacing: f64) -> Vec<f64> {
    let cs = cell_spacing.max(0.0);
    let mut xs = Vec::with_capacity(col_widths.len());
    let mut cursor = cs;
    for (i, &w) in col_widths.iter().enumerate() {
        if i > 0 {
            cursor += 2.0 * cs;
        }
        xs.push(cursor);
        cursor += w.max(0.0);
    }
    xs
}

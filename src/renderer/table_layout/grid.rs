//! 2D table occupancy grid solver (`TableGrid`).
//!
//! Resolves `col_span`/`row_span`, irregular/per-row cell widths (sub-column split unification),
//! nested table depth tracking (up to [`MAX_NESTED_TABLE_DEPTH`] = 8), and safe non-overlapping
//! cell-index lookup.

use crate::model::fills::{DiagonalSpec, RichBorderEdge};
use crate::model::table::{CellRotation, RichTable, Table, VerticalAlign};
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::units::Margins;
use serde::{Deserialize, Serialize};

/// Maximum supported nested table recursion depth.
pub const MAX_NESTED_TABLE_DEPTH: usize = 8;

/// Tolerance in pixels for merging nearly coincident column boundaries across irregular rows.
const BOUNDARY_MERGE_EPS_PX: f64 = 0.5;

/// Cell inner padding in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CellPadding {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

impl CellPadding {
    pub const ZERO: Self = Self {
        left: 0.0,
        right: 0.0,
        top: 0.0,
        bottom: 0.0,
    };

    pub const fn new(left: f64, right: f64, top: f64, bottom: f64) -> Self {
        Self {
            left,
            right,
            top,
            bottom,
        }
    }

    pub fn from_hwp_margins(m: Margins) -> Self {
        Self {
            left: hwp_unit_to_px(m.left).max(0.0),
            right: hwp_unit_to_px(m.right).max(0.0),
            top: hwp_unit_to_px(m.top).max(0.0),
            bottom: hwp_unit_to_px(m.bottom).max(0.0),
        }
    }

    pub fn horiz(self) -> f64 {
        self.left.max(0.0) + self.right.max(0.0)
    }

    pub fn vert(self) -> f64 {
        self.top.max(0.0) + self.bottom.max(0.0)
    }
}

/// Error returned when nested table depth exceeds [`MAX_NESTED_TABLE_DEPTH`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableDepthError {
    pub requested_depth: usize,
    pub max_depth: usize,
}

impl std::fmt::Display for TableDepthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "nested table depth {} exceeds maximum allowed depth {}",
            self.requested_depth, self.max_depth
        )
    }
}

impl std::error::Error for TableDepthError {}

/// Single slot in the 2D occupancy matrix mapping `(row, col)` back to its owning cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GridSlot {
    pub origin_row: usize,
    pub origin_col: usize,
    pub cell_index: usize,
}

/// Canonical normalized cell descriptor inside a [`TableGrid`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridCellEntry {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub is_header: bool,
    pub declared_width: f64,
    pub declared_height: f64,
    pub border_fill_id: u16,
    pub rotation: CellRotation,
    pub vertical_align: VerticalAlign,
    pub padding: CellPadding,
    pub source_row: usize,
    pub source_col: usize,
    pub nested_table_count: usize,
    pub diagonal_slash: DiagonalSpec,
    pub diagonal_backslash: DiagonalSpec,
    pub diagonal_edge: Option<RichBorderEdge>,
}

impl GridCellEntry {
    pub const fn end_row(&self) -> usize {
        self.origin_row + self.row_span
    }

    pub const fn end_col(&self) -> usize {
        self.origin_col + self.col_span
    }

    /// Return `true` if this cell spans across the horizontal cut between `cut_row - 1` and `cut_row`.
    pub const fn straddles_row(&self, cut_row: usize) -> bool {
        self.origin_row < cut_row && self.end_row() > cut_row
    }
}

/// Simplified cell descriptor for constructing irregular/per-row-width grids directly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IrregularCellInput {
    pub width: f64,
    pub height: f64,
    pub row_span: usize,
    pub is_header: bool,
    pub border_fill_id: u16,
}

impl IrregularCellInput {
    pub const fn new(width: f64, height: f64) -> Self {
        Self {
            width,
            height,
            row_span: 1,
            is_header: false,
            border_fill_id: 1,
        }
    }
}

/// Raw cell input used internally to unify `Table` and `RichTable` grid building.
#[derive(Debug, Clone)]
struct RawCell {
    col: usize,
    row: usize,
    col_span: usize,
    row_span: usize,
    declared_width: f64,
    declared_height: f64,
    is_header: bool,
    border_fill_id: u16,
    rotation: CellRotation,
    vertical_align: VerticalAlign,
    padding: CellPadding,
    source_row: usize,
    source_col: usize,
    nested_table_count: usize,
    diagonal_slash: DiagonalSpec,
    diagonal_backslash: DiagonalSpec,
    diagonal_edge: Option<RichBorderEdge>,
}

/// Compact bit-packed 2D occupancy bitmap (`Vec<u64>`, 1 bit per `(row, col)` slot)
/// enabling O(1)-word collision queries and fast free-column scans on large 100+ row tables.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BitOccupancyMask {
    rows: usize,
    cols: usize,
    words_per_row: usize,
    bits: Vec<u64>,
}

impl BitOccupancyMask {
    /// Create an empty occupancy mask of dimension `rows × cols`.
    pub fn new(rows: usize, cols: usize) -> Self {
        let words_per_row = cols.div_ceil(64).max(usize::from(cols > 0));
        Self {
            rows,
            cols,
            words_per_row,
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

    /// Raw backing words (row-major, `words_per_row` `u64`s per row).
    pub fn words(&self) -> &[u64] {
        &self.bits
    }

    /// Return `true` if `(row, col)` is marked occupied.
    #[inline]
    pub fn is_occupied(&self, row: usize, col: usize) -> bool {
        if row >= self.rows || col >= self.cols {
            return false;
        }
        let word_idx = row * self.words_per_row + (col >> 6);
        let bit = 1u64 << (col & 63);
        (self.bits[word_idx] & bit) != 0
    }

    /// Mark `(row, col)` as occupied.
    #[inline]
    pub fn set(&mut self, row: usize, col: usize) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let word_idx = row * self.words_per_row + (col >> 6);
        self.bits[word_idx] |= 1u64 << (col & 63);
    }

    /// Compute the bitmask covering columns `[start_col..end_col)` within a single `u64` word.
    #[inline]
    fn word_range_mask(start_bit: usize, end_bit: usize) -> u64 {
        let len = end_bit.saturating_sub(start_bit);
        if len == 0 {
            0
        } else if len >= 64 {
            u64::MAX
        } else {
            ((1u64 << len) - 1) << start_bit
        }
    }

    /// Return `true` iff every slot in `[r0..r1) × [c0..c1)` is unoccupied, using O(words) bitwise AND.
    pub fn is_rect_free(&self, r0: usize, r1: usize, c0: usize, c1: usize) -> bool {
        if r0 >= r1 || c0 >= c1 {
            return true;
        }
        let r_end = r1.min(self.rows);
        let c_end = c1.min(self.cols);
        if r0 >= r_end || c0 >= c_end {
            return true;
        }
        let first_word = c0 >> 6;
        let last_word = (c_end - 1) >> 6;

        for r in r0..r_end {
            let row_base = r * self.words_per_row;
            if first_word == last_word {
                let mask = Self::word_range_mask(c0 & 63, ((c_end - 1) & 63) + 1);
                if (self.bits[row_base + first_word] & mask) != 0 {
                    return false;
                }
            } else {
                let first_mask = Self::word_range_mask(c0 & 63, 64);
                if (self.bits[row_base + first_word] & first_mask) != 0 {
                    return false;
                }
                for w in (first_word + 1)..last_word {
                    if self.bits[row_base + w] != 0 {
                        return false;
                    }
                }
                let last_mask = Self::word_range_mask(0, ((c_end - 1) & 63) + 1);
                if (self.bits[row_base + last_word] & last_mask) != 0 {
                    return false;
                }
            }
        }
        true
    }

    /// Return `true` iff every slot on `row` in `[c0..c1)` is unoccupied.
    #[inline]
    pub fn is_row_span_free(&self, row: usize, c0: usize, c1: usize) -> bool {
        self.is_rect_free(row, row + 1, c0, c1)
    }

    /// Mark every slot in `[r0..r1) × [c0..c1)` as occupied using O(words) bitwise OR.
    pub fn mark_rect(&mut self, r0: usize, r1: usize, c0: usize, c1: usize) {
        if r0 >= r1 || c0 >= c1 {
            return;
        }
        let r_end = r1.min(self.rows);
        let c_end = c1.min(self.cols);
        if r0 >= r_end || c0 >= c_end {
            return;
        }
        let first_word = c0 >> 6;
        let last_word = (c_end - 1) >> 6;

        for r in r0..r_end {
            let row_base = r * self.words_per_row;
            if first_word == last_word {
                let mask = Self::word_range_mask(c0 & 63, ((c_end - 1) & 63) + 1);
                self.bits[row_base + first_word] |= mask;
            } else {
                self.bits[row_base + first_word] |= Self::word_range_mask(c0 & 63, 64);
                for w in (first_word + 1)..last_word {
                    self.bits[row_base + w] = u64::MAX;
                }
                self.bits[row_base + last_word] |= Self::word_range_mask(0, ((c_end - 1) & 63) + 1);
            }
        }
    }

    /// Find the smallest unoccupied column index in `row` using hardware `trailing_zeros()`.
    pub fn first_free_col(&self, row: usize) -> Option<usize> {
        if row >= self.rows || self.cols == 0 {
            return None;
        }
        let row_base = row * self.words_per_row;
        for w in 0..self.words_per_row {
            let inv = !self.bits[row_base + w];
            if inv != 0 {
                let col = (w << 6) + (inv.trailing_zeros() as usize);
                if col < self.cols {
                    return Some(col);
                }
                return None;
            }
        }
        None
    }

    /// Append one empty column to every row (expanding word stride only across 64-column boundaries).
    pub fn push_col(&mut self) {
        let new_cols = self.cols + 1;
        let new_wpr = new_cols.div_ceil(64);
        if new_wpr != self.words_per_row {
            let mut new_bits = vec![0u64; self.rows.saturating_mul(new_wpr)];
            for r in 0..self.rows {
                let old_start = r * self.words_per_row;
                let new_start = r * new_wpr;
                new_bits[new_start..new_start + self.words_per_row]
                    .copy_from_slice(&self.bits[old_start..old_start + self.words_per_row]);
            }
            self.bits = new_bits;
            self.words_per_row = new_wpr;
        }
        self.cols = new_cols;
    }

    /// Count total occupied grid slots using hardware `POPCNT` (`count_ones()`).
    pub fn occupied_count(&self) -> usize {
        self.bits.iter().map(|w| w.count_ones() as usize).sum()
    }
}

/// Canonical 2D occupancy grid for a table, guaranteeing overlap-free cell mapping,
/// unified elementary sub-columns for irregular rows, and nested depth tracking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableGrid {
    pub row_count: usize,
    pub col_count: usize,
    /// Nesting depth (`0` = top-level table, up to [`MAX_NESTED_TABLE_DEPTH`] = 8).
    pub depth: usize,
    /// 2D occupancy grid indexed as `occupancy[row][col]`.
    pub occupancy: Vec<Vec<Option<GridSlot>>>,
    /// Compact bit-packed occupancy mask (`Vec<u64>`) synchronized with `occupancy` for fast collision checks.
    #[serde(default)]
    pub bit_occupancy: BitOccupancyMask,
    /// Normalized cells indexed by `GridCellEntry::cell_index`.
    pub cells: Vec<GridCellEntry>,
    /// Elementary sub-column widths discovered by irregular-row boundary unification (empty if regular).
    pub unified_col_widths: Vec<f64>,
    /// `true` when sub-column split unification expanded or re-mapped irregular per-row widths.
    pub had_irregular_splits: bool,
    /// Number of malformed/overlapping span conflicts safely clamped or relocated.
    pub overlap_conflicts_resolved: usize,
}

impl TableGrid {
    /// Validate nesting depth against [`MAX_NESTED_TABLE_DEPTH`].
    pub const fn validate_depth(depth: usize) -> Result<usize, TableDepthError> {
        if depth <= MAX_NESTED_TABLE_DEPTH {
            Ok(depth)
        } else {
            Err(TableDepthError {
                requested_depth: depth,
                max_depth: MAX_NESTED_TABLE_DEPTH,
            })
        }
    }

    /// Return `true` if a child nested table at `self.depth + 1` is allowed.
    pub const fn can_nest_deeper(&self) -> bool {
        self.depth < MAX_NESTED_TABLE_DEPTH
    }

    /// Return the next nesting depth if permitted, or `Err(TableDepthError)` at the limit.
    pub const fn next_depth(&self) -> Result<usize, TableDepthError> {
        Self::validate_depth(self.depth + 1)
    }

    /// Build a [`TableGrid`] from a legacy [`Table`] at nesting `depth` (`0..=8`).
    pub fn from_table(table: &Table, depth: usize) -> Result<Self, TableDepthError> {
        let depth = Self::validate_depth(depth)?;
        let declared_rows = (table.row_count as usize).max(table.rows.len()).max(1);
        let declared_cols = (table.col_count as usize).max(1);

        let mut raw_rows: Vec<Vec<RawCell>> = Vec::with_capacity(table.rows.len());
        for (r_idx, row) in table.rows.iter().enumerate() {
            let mut raw_row = Vec::with_capacity(row.cells.len());
            for (c_idx, cell) in row.cells.iter().enumerate() {
                raw_row.push(RawCell {
                    col: cell.col as usize,
                    row: cell.row as usize,
                    col_span: (cell.col_span as usize).max(1),
                    row_span: (cell.row_span as usize).max(1),
                    declared_width: hwp_unit_to_px(cell.width).max(0.0),
                    declared_height: hwp_unit_to_px(cell.height).max(0.0),
                    is_header: cell.is_header,
                    border_fill_id: cell.border_fill_id,
                    rotation: CellRotation::Deg0,
                    vertical_align: cell.vertical_align,
                    padding: CellPadding::from_hwp_margins(cell.margin),
                    source_row: r_idx,
                    source_col: c_idx,
                    nested_table_count: cell.nested_tables().count(),
                    diagonal_slash: DiagonalSpec::default(),
                    diagonal_backslash: DiagonalSpec::default(),
                    diagonal_edge: None,
                });
            }
            raw_rows.push(raw_row);
        }

        Ok(Self::build_from_raw(
            declared_rows,
            declared_cols,
            raw_rows,
            depth,
        ))
    }

    /// Build a [`TableGrid`] from a lossless [`RichTable`] at nesting `depth` (`0..=8`).
    pub fn from_rich_table(table: &RichTable, depth: usize) -> Result<Self, TableDepthError> {
        let depth = Self::validate_depth(depth)?;
        let declared_rows = (table.row_count as usize).max(table.rows.len()).max(1);
        let declared_cols = (table.col_count as usize).max(1);

        let mut raw_rows: Vec<Vec<RawCell>> = Vec::with_capacity(table.rows.len());
        for (r_idx, row) in table.rows.iter().enumerate() {
            let mut raw_row = Vec::with_capacity(row.len());
            for (c_idx, rc) in row.iter().enumerate() {
                let cell = &rc.cell;
                let padding = if rc.apply_inner_margin {
                    CellPadding::from_hwp_margins(cell.margin)
                } else {
                    CellPadding::from_hwp_margins(table.inner_margin)
                };
                raw_row.push(RawCell {
                    col: cell.col as usize,
                    row: cell.row as usize,
                    col_span: (cell.col_span as usize).max(1),
                    row_span: (cell.row_span as usize).max(1),
                    declared_width: hwp_unit_to_px(cell.width).max(0.0),
                    declared_height: hwp_unit_to_px(cell.height).max(0.0),
                    is_header: cell.is_header,
                    border_fill_id: cell.border_fill_id,
                    rotation: rc.rotation(),
                    vertical_align: cell.vertical_align,
                    padding,
                    source_row: r_idx,
                    source_col: c_idx,
                    nested_table_count: cell.nested_tables().count(),
                    diagonal_slash: rc.diagonal_slash,
                    diagonal_backslash: rc.diagonal_backslash,
                    diagonal_edge: rc.diagonal_edge,
                });
            }
            raw_rows.push(raw_row);
        }

        Ok(Self::build_from_raw(
            declared_rows,
            declared_cols,
            raw_rows,
            depth,
        ))
    }

    /// Build a [`TableGrid`] directly from irregular per-row cell width lists, automatically
    /// performing sub-column split unification across all rows.
    pub fn from_irregular_rows(
        rows: &[Vec<IrregularCellInput>],
        depth: usize,
    ) -> Result<Self, TableDepthError> {
        let depth = Self::validate_depth(depth)?;
        let row_count = rows.len().max(1);
        let mut raw_rows: Vec<Vec<RawCell>> = Vec::with_capacity(rows.len());
        let mut max_cells = 1usize;

        for (r_idx, row) in rows.iter().enumerate() {
            max_cells = max_cells.max(row.len());
            let mut raw_row = Vec::with_capacity(row.len());
            for (c_idx, c) in row.iter().enumerate() {
                raw_row.push(RawCell {
                    col: c_idx,
                    row: r_idx,
                    col_span: 1,
                    row_span: c.row_span.max(1),
                    declared_width: c.width.max(0.0),
                    declared_height: c.height.max(0.0),
                    is_header: c.is_header,
                    border_fill_id: c.border_fill_id,
                    rotation: CellRotation::Deg0,
                    vertical_align: VerticalAlign::Center,
                    padding: CellPadding::ZERO,
                    source_row: r_idx,
                    source_col: c_idx,
                    nested_table_count: 0,
                    diagonal_slash: DiagonalSpec::default(),
                    diagonal_backslash: DiagonalSpec::default(),
                    diagonal_edge: None,
                });
            }
            raw_rows.push(raw_row);
        }

        if let Some(unified) = try_unify_irregular_subcolumns(row_count, &raw_rows, depth) {
            Ok(unified)
        } else {
            Ok(Self::build_regular(row_count, max_cells, raw_rows, depth))
        }
    }

    /// Core grid builder: detects irregular per-row width splits and runs sub-column unification
    /// when applicable; otherwise constructs the exact overlap-safe 2D occupancy grid.
    fn build_from_raw(
        declared_rows: usize,
        declared_cols: usize,
        raw_rows: Vec<Vec<RawCell>>,
        depth: usize,
    ) -> Self {
        let row_count = declared_rows.max(raw_rows.len()).max(1);

        // Check if rows exhibit irregular per-row widths (interior X splits not aligned with
        // declared_cols, e.g., row 0 = [60, 40], row 1 = [30, 70]).
        if has_irregular_per_row_widths(&raw_rows, declared_cols)
            && let Some(unified) = try_unify_irregular_subcolumns(row_count, &raw_rows, depth)
        {
            return unified;
        }

        Self::build_regular(row_count, declared_cols, raw_rows, depth)
    }

    fn build_regular(
        declared_rows: usize,
        declared_cols: usize,
        raw_rows: Vec<Vec<RawCell>>,
        depth: usize,
    ) -> Self {
        // Compute required grid extents from all cells' declared coordinates and spans.
        let mut row_count = declared_rows.max(raw_rows.len()).max(1);
        let mut col_count = declared_cols.max(1);

        for (r_idx, row) in raw_rows.iter().enumerate() {
            let mut cursor_c = 0usize;
            for raw in row {
                let r = raw.row.max(r_idx);
                let c = raw.col.max(cursor_c);
                row_count = row_count.max(r + raw.row_span.max(1));
                col_count = col_count.max(c + raw.col_span.max(1));
                cursor_c = c + raw.col_span.max(1);
            }
        }

        let mut occupancy: Vec<Vec<Option<GridSlot>>> = vec![vec![None; col_count]; row_count];
        let mut bit_occupancy = BitOccupancyMask::new(row_count, col_count);
        let mut cells: Vec<GridCellEntry> = Vec::new();
        let mut conflicts = 0usize;

        for (r_idx, row) in raw_rows.into_iter().enumerate() {
            for raw in row {
                let base_r = if raw.row < row_count { raw.row } else { r_idx };
                if base_r >= row_count {
                    continue;
                }

                // Choose origin_col: honor raw.col if free, otherwise scan right via O(words) bitmask.
                let mut origin_col = raw.col.min(col_count - 1);
                if bit_occupancy.is_occupied(base_r, origin_col) {
                    conflicts += 1;
                    if let Some(free_c) = bit_occupancy.first_free_col(base_r) {
                        origin_col = free_c;
                    } else {
                        // Row completely saturated — expand grid by 1 column to preserve cell without overlap.
                        origin_col = col_count;
                        col_count += 1;
                        for occ_row in &mut occupancy {
                            occ_row.push(None);
                        }
                        bit_occupancy.push_col();
                    }
                }

                // Clamp col_span so it never overflows grid or collides with an already-occupied slot.
                let max_c_span = col_count - origin_col;
                let mut col_span = raw.col_span.max(1).min(max_c_span);
                if col_span < raw.col_span.max(1) {
                    conflicts += 1;
                }
                while col_span > 1
                    && !bit_occupancy.is_row_span_free(base_r, origin_col, origin_col + col_span)
                {
                    col_span -= 1;
                    conflicts += 1;
                }

                // Clamp row_span so the full rectangle [base_r..base_r+row_span, origin_col..origin_col+col_span]
                // is completely unoccupied using O(words) bitwise AND.
                let max_r_span = row_count - base_r;
                let mut row_span = raw.row_span.max(1).min(max_r_span);
                if row_span < raw.row_span.max(1) {
                    conflicts += 1;
                }
                while row_span > 1
                    && !bit_occupancy.is_rect_free(
                        base_r,
                        base_r + row_span,
                        origin_col,
                        origin_col + col_span,
                    )
                {
                    row_span -= 1;
                    conflicts += 1;
                }

                let cell_index = cells.len();
                let slot = GridSlot {
                    origin_row: base_r,
                    origin_col,
                    cell_index,
                };
                bit_occupancy.mark_rect(
                    base_r,
                    base_r + row_span,
                    origin_col,
                    origin_col + col_span,
                );
                for occ_row in &mut occupancy[base_r..base_r + row_span] {
                    for slot_ref in &mut occ_row[origin_col..origin_col + col_span] {
                        *slot_ref = Some(slot);
                    }
                }

                cells.push(GridCellEntry {
                    cell_index,
                    origin_row: base_r,
                    origin_col,
                    row_span,
                    col_span,
                    is_header: raw.is_header,
                    declared_width: raw.declared_width,
                    declared_height: raw.declared_height,
                    border_fill_id: raw.border_fill_id,
                    rotation: raw.rotation,
                    vertical_align: raw.vertical_align,
                    padding: raw.padding,
                    source_row: raw.source_row,
                    source_col: raw.source_col,
                    nested_table_count: raw.nested_table_count,
                    diagonal_slash: raw.diagonal_slash,
                    diagonal_backslash: raw.diagonal_backslash,
                    diagonal_edge: raw.diagonal_edge,
                });
            }
        }

        Self {
            row_count,
            col_count,
            depth,
            occupancy,
            bit_occupancy,
            cells,
            unified_col_widths: Vec::new(),
            had_irregular_splits: false,
            overlap_conflicts_resolved: conflicts,
        }
    }

    /// Look up the [`GridSlot`] occupying `(row, col)`.
    pub fn slot_at(&self, row: usize, col: usize) -> Option<GridSlot> {
        self.occupancy.get(row)?.get(col).copied().flatten()
    }

    /// Fast O(1) bit-packed check returning whether `(row, col)` is occupied.
    #[inline]
    pub fn is_slot_occupied(&self, row: usize, col: usize) -> bool {
        if self.bit_occupancy.rows() == self.row_count
            && self.bit_occupancy.cols() == self.col_count
        {
            self.bit_occupancy.is_occupied(row, col)
        } else {
            self.slot_at(row, col).is_some()
        }
    }

    /// Fast O(words) bit-packed check returning whether `[r0..r1) × [c0..c1)` is completely unoccupied.
    #[inline]
    pub fn is_region_free(&self, r0: usize, r1: usize, c0: usize, c1: usize) -> bool {
        if self.bit_occupancy.rows() == self.row_count
            && self.bit_occupancy.cols() == self.col_count
        {
            self.bit_occupancy.is_rect_free(r0, r1, c0, c1)
        } else {
            (r0..r1.min(self.row_count))
                .all(|r| (c0..c1.min(self.col_count)).all(|c| self.slot_at(r, c).is_none()))
        }
    }

    /// Access the compact bit-packed occupancy bitmap.
    pub fn bit_occupancy(&self) -> &BitOccupancyMask {
        &self.bit_occupancy
    }

    /// Look up the [`GridCellEntry`] occupying `(row, col)`.
    pub fn cell_at(&self, row: usize, col: usize) -> Option<&GridCellEntry> {
        let slot = self.slot_at(row, col)?;
        self.cells.get(slot.cell_index)
    }

    /// Return `true` iff `(row, col)` is the top-left origin of its owning cell.
    pub fn is_origin(&self, row: usize, col: usize) -> bool {
        self.slot_at(row, col)
            .is_some_and(|s| s.origin_row == row && s.origin_col == col)
    }

    /// Count the contiguous prefix of rows (`0..H`) where every occupying cell is marked `is_header`.
    pub fn header_row_count(&self) -> usize {
        let mut count = 0usize;
        for r in 0..self.row_count {
            let mut saw_any = false;
            let mut all_header = true;
            for c in 0..self.col_count {
                if let Some(cell) = self.cell_at(r, c) {
                    saw_any = true;
                    if !cell.is_header {
                        all_header = false;
                        break;
                    }
                }
            }
            if saw_any && all_header {
                count += 1;
            } else {
                break;
            }
        }
        count
    }

    /// Return all cells that originate in `row`, ordered left-to-right by `origin_col`.
    pub fn cells_starting_in_row(&self, row: usize) -> Vec<&GridCellEntry> {
        let mut out: Vec<&GridCellEntry> =
            self.cells.iter().filter(|c| c.origin_row == row).collect();
        out.sort_by_key(|c| c.origin_col);
        out
    }

    /// Return all cells that cover any part of `row` (including cells starting on earlier rows
    /// with `row_span > 1`), deduplicated and ordered left-to-right.
    pub fn cells_covering_row(&self, row: usize) -> Vec<&GridCellEntry> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        if row >= self.row_count {
            return out;
        }
        for c in 0..self.col_count {
            if let Some(slot) = self.slot_at(row, c)
                && !seen.contains(&slot.cell_index)
            {
                seen.push(slot.cell_index);
                if let Some(cell) = self.cells.get(slot.cell_index) {
                    out.push(cell);
                }
            }
        }
        out
    }
}

/// Detect whether per-row cell widths introduce mismatched column boundaries across rows
/// (e.g., row 0 `[60, 40]` vs row 1 `[30, 70]` or differing row widths requiring sub-column splits).
fn has_irregular_per_row_widths(raw_rows: &[Vec<RawCell>], declared_cols: usize) -> bool {
    if raw_rows.len() <= 1 {
        return false;
    }
    // Require all cells to have positive declared widths and no row_span > 1 for clean X-sweep,
    // OR check per-row cumulative X coordinates when row_span == 1 everywhere.
    let mut all_positive = true;
    let mut any_row_span = false;
    for row in raw_rows {
        if row.is_empty() {
            return false;
        }
        for c in row {
            if c.declared_width <= BOUNDARY_MERGE_EPS_PX {
                all_positive = false;
            }
            if c.row_span > 1 {
                any_row_span = true;
            }
        }
    }
    if !all_positive {
        return false;
    }

    // Collect cumulative X boundaries per row (if no row_span > 1, straightforward prefix sums;
    // if row_span > 1 exists, we still test whether prefix sums produce > declared_cols boundaries).
    let mut boundaries = Vec::new();
    let mut ref_boundaries: Option<Vec<f64>> = None;
    let mut mismatch_found = false;

    for row in raw_rows {
        let mut x = 0.0;
        let mut row_xs = vec![0.0];
        for c in row {
            x += c.declared_width;
            row_xs.push(x);
        }
        if !any_row_span {
            if let Some(ref first) = ref_boundaries {
                if first.len() == row_xs.len() {
                    if first
                        .iter()
                        .zip(&row_xs)
                        .any(|(a, b)| (a - b).abs() > BOUNDARY_MERGE_EPS_PX)
                    {
                        mismatch_found = true;
                    }
                } else {
                    mismatch_found = true;
                }
            } else {
                ref_boundaries = Some(row_xs.clone());
            }
        }
        boundaries.extend(row_xs);
    }

    if any_row_span && !mismatch_found {
        return false;
    }
    let unified = deduplicate_boundaries(boundaries);
    mismatch_found && unified.len().saturating_sub(1) > declared_cols
}

/// Deduplicate sorted X boundary coordinates within [`BOUNDARY_MERGE_EPS_PX`].
fn deduplicate_boundaries(mut xs: Vec<f64>) -> Vec<f64> {
    xs.retain(|v| v.is_finite() && *v >= -BOUNDARY_MERGE_EPS_PX);
    xs.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::with_capacity(xs.len());
    for x in xs {
        let clean = x.max(0.0);
        if let Some(&last) = out.last()
            && (clean - last).abs() <= BOUNDARY_MERGE_EPS_PX
        {
            continue;
        }
        out.push(clean);
    }
    out
}

/// Find the closest boundary index in `boundaries` to `target_x`.
fn snap_boundary_index(boundaries: &[f64], target_x: f64) -> usize {
    let mut best_idx = 0usize;
    let mut best_diff = f64::INFINITY;
    for (i, &bx) in boundaries.iter().enumerate() {
        let diff = (bx - target_x).abs();
        if diff < best_diff {
            best_diff = diff;
            best_idx = i;
        }
    }
    best_idx
}

/// Unify irregular per-row cell widths into canonical elementary sub-columns.
///
/// Handles both single-row cells and `row_span > 1` cells by sweeping X-intervals per row
/// around already-occupied vertical spans.
fn try_unify_irregular_subcolumns(
    row_count: usize,
    raw_rows: &[Vec<RawCell>],
    depth: usize,
) -> Option<TableGrid> {
    if raw_rows.is_empty() {
        return None;
    }
    // Every cell needs a positive width for geometric boundary unification.
    for row in raw_rows {
        for c in row {
            if !c.declared_width.is_finite() || c.declared_width <= BOUNDARY_MERGE_EPS_PX {
                return None;
            }
        }
    }

    // Pass 1: Place each cell horizontally on its row, skipping X intervals already occupied
    // by vertical row_spans from earlier rows.
    let mut row_blocked: Vec<Vec<(f64, f64)>> = vec![Vec::new(); row_count];
    let mut placed_spans: Vec<(usize, &RawCell, f64, f64, usize)> = Vec::new();
    let mut all_xs: Vec<f64> = vec![0.0];

    for (r_idx, row) in raw_rows.iter().enumerate() {
        if r_idx >= row_count {
            break;
        }
        // Sort blocked intervals for this row.
        row_blocked[r_idx].sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut cursor_x = 0.0;
        for raw in row {
            // Advance cursor_x past any blocked interval containing or immediately at cursor_x.
            loop {
                let mut advanced = false;
                for &(bl, br) in &row_blocked[r_idx] {
                    if cursor_x >= bl - BOUNDARY_MERGE_EPS_PX
                        && cursor_x < br - BOUNDARY_MERGE_EPS_PX
                    {
                        cursor_x = br;
                        advanced = true;
                    }
                }
                if !advanced {
                    break;
                }
            }

            let start_x = cursor_x;
            let end_x = start_x + raw.declared_width;
            let r_span = raw.row_span.max(1).min(row_count - r_idx);

            all_xs.push(start_x);
            all_xs.push(end_x);
            placed_spans.push((r_idx, raw, start_x, end_x, r_span));

            // Mark downstream rows occupied by this vertical span.
            for blocked in &mut row_blocked[r_idx + 1..r_idx + r_span] {
                blocked.push((start_x, end_x));
            }
            cursor_x = end_x;
        }
    }

    let boundaries = deduplicate_boundaries(all_xs);
    if boundaries.len() < 2 {
        return None;
    }
    let col_count = boundaries.len() - 1;
    let unified_col_widths: Vec<f64> = boundaries
        .windows(2)
        .map(|w| (w[1] - w[0]).max(0.0))
        .collect();

    let mut occupancy: Vec<Vec<Option<GridSlot>>> = vec![vec![None; col_count]; row_count];
    let mut bit_occupancy = BitOccupancyMask::new(row_count, col_count);
    let mut cells: Vec<GridCellEntry> = Vec::with_capacity(placed_spans.len());
    let mut conflicts = 0usize;

    for (r_idx, raw, start_x, end_x, mut row_span) in placed_spans {
        let origin_col = snap_boundary_index(&boundaries, start_x).min(col_count - 1);
        let end_col = snap_boundary_index(&boundaries, end_x).clamp(origin_col + 1, col_count);
        let mut col_span = (end_col - origin_col).max(1);

        // Safety: guard against any unexpected slot overlap via O(words) bitmask.
        while col_span > 1
            && !bit_occupancy.is_row_span_free(r_idx, origin_col, origin_col + col_span)
        {
            col_span -= 1;
            conflicts += 1;
        }
        while row_span > 1
            && !bit_occupancy.is_rect_free(
                r_idx,
                r_idx + row_span,
                origin_col,
                origin_col + col_span,
            )
        {
            row_span -= 1;
            conflicts += 1;
        }
        if bit_occupancy.is_occupied(r_idx, origin_col) {
            conflicts += 1;
            continue;
        }

        let cell_index = cells.len();
        let slot = GridSlot {
            origin_row: r_idx,
            origin_col,
            cell_index,
        };
        bit_occupancy.mark_rect(r_idx, r_idx + row_span, origin_col, origin_col + col_span);
        for occ_row in &mut occupancy[r_idx..r_idx + row_span] {
            for slot_ref in &mut occ_row[origin_col..origin_col + col_span] {
                *slot_ref = Some(slot);
            }
        }

        cells.push(GridCellEntry {
            cell_index,
            origin_row: r_idx,
            origin_col,
            row_span,
            col_span,
            is_header: raw.is_header,
            declared_width: raw.declared_width,
            declared_height: raw.declared_height,
            border_fill_id: raw.border_fill_id,
            rotation: raw.rotation,
            vertical_align: raw.vertical_align,
            padding: raw.padding,
            source_row: raw.source_row,
            source_col: raw.source_col,
            nested_table_count: raw.nested_table_count,
            diagonal_slash: raw.diagonal_slash,
            diagonal_backslash: raw.diagonal_backslash,
            diagonal_edge: raw.diagonal_edge,
        });
    }

    Some(TableGrid {
        row_count,
        col_count,
        depth,
        occupancy,
        bit_occupancy,
        cells,
        unified_col_widths,
        had_irregular_splits: true,
        overlap_conflicts_resolved: conflicts,
    })
}

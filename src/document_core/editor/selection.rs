//! Multi-Range Text Selection, Rectangular Table Cell Selection with Fixed-Point
//! Merged-Cell Bounding-Box Closure, Object Selection, and Geometry Projection.

use crate::document_core::editor::cursor::{
    CellStep, EditorPosition, NodePath, TextCoordinateMap, editable_text, resolve_paragraph,
    resolve_table, resolve_table_mut,
};
use crate::model::{Document, Table};
use crate::paint::{LogicalPos, SelectionRect, TextSourceTable};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Address uniquely identifying a (possibly nested) [`Table`] inside a [`Document`].
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableAddress {
    pub section: usize,
    pub paragraph: usize,
    /// Ancestor cell steps when addressing a nested table (empty for top-level body tables).
    #[serde(default)]
    pub cell_path_prefix: Vec<CellStep>,
    /// 0-based index among `InlineControl::Table` controls in the owning paragraph.
    pub table_idx: usize,
}

impl TableAddress {
    pub fn top_level(section: usize, paragraph: usize, table_idx: usize) -> Self {
        Self {
            section,
            paragraph,
            cell_path_prefix: Vec::new(),
            table_idx,
        }
    }

    pub fn nested(
        section: usize,
        paragraph: usize,
        cell_path_prefix: Vec<CellStep>,
        table_idx: usize,
    ) -> Self {
        Self {
            section,
            paragraph,
            cell_path_prefix,
            table_idx,
        }
    }

    pub fn resolve<'a>(&self, doc: &'a Document) -> Option<&'a Table> {
        resolve_table(
            doc,
            self.section,
            self.paragraph,
            &self.cell_path_prefix,
            self.table_idx,
        )
    }

    pub fn resolve_mut<'a>(&self, doc: &'a mut Document) -> Option<&'a mut Table> {
        resolve_table_mut(
            doc,
            self.section,
            self.paragraph,
            &self.cell_path_prefix,
            self.table_idx,
        )
    }

    /// Construct a [`NodePath::TableCell`] addressing `(row, col, cell_para)` inside this table.
    pub fn cell_node_path(&self, row: usize, col: usize, cell_para: usize) -> NodePath {
        let mut path = self.cell_path_prefix.clone();
        let owner_para = if path.is_empty() { self.paragraph } else { 0 };
        path.push(CellStep::at_para(owner_para, self.table_idx, row, col));
        NodePath::TableCell {
            section: self.section,
            paragraph: self.paragraph,
            cell_path: path,
            cell_para,
        }
    }

    /// Extract the owning [`TableAddress`] and `(row, col)` from a [`NodePath::TableCell`].
    pub fn from_cell_node_path(path: &NodePath) -> Option<(Self, usize, usize)> {
        if let NodePath::TableCell {
            section,
            paragraph,
            cell_path,
            ..
        } = path
            && let Some(last) = cell_path.last()
        {
            let addr = Self {
                section: *section,
                paragraph: *paragraph,
                cell_path_prefix: cell_path[..cell_path.len() - 1].to_vec(),
                table_idx: last.table_idx,
            };
            return Some((addr, last.row, last.col));
        }
        None
    }
}

/// Directed logical text selection range preserving distinct `anchor` and `focus`
/// so `Shift+Arrow` continues shrinking/expanding from `focus` without flipping `anchor`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSelectionRange {
    pub anchor: EditorPosition,
    pub focus: EditorPosition,
}

impl TextSelectionRange {
    pub fn collapsed(pos: EditorPosition) -> Self {
        Self {
            anchor: pos.clone(),
            focus: pos,
        }
    }

    pub fn new(anchor: EditorPosition, focus: EditorPosition) -> Self {
        Self { anchor, focus }
    }

    pub fn is_collapsed(&self) -> bool {
        self.anchor.same_logical(&self.focus)
    }

    pub fn is_backward(&self) -> bool {
        self.focus.cmp_logical(&self.anchor).is_lt()
    }

    /// Returns `(start, end)` ordered in canonical document order (`start <= end`).
    pub fn ordered(&self) -> (&EditorPosition, &EditorPosition) {
        if self.is_backward() {
            (&self.focus, &self.anchor)
        } else {
            (&self.anchor, &self.focus)
        }
    }

    /// Returns owned `(start, end)` ordered in canonical document order.
    pub fn ordered_owned(&self) -> (EditorPosition, EditorPosition) {
        let (s, e) = self.ordered();
        (s.clone(), e.clone())
    }

    /// Returns `true` if `self` and `other` overlap or are directly adjacent inside the same container.
    pub fn overlaps_or_touches(&self, other: &Self) -> bool {
        let (s1, e1) = self.ordered();
        let (s2, e2) = other.ordered();
        // Two distinct collapsed carets should NOT be merged unless they are at the exact same offset.
        if self.is_collapsed() && other.is_collapsed() {
            return s1.same_logical(s2);
        }
        s1.cmp_logical(e2).is_le() && s2.cmp_logical(e1).is_le()
    }

    /// Merge two overlapping/touching ranges into their union while preserving forward direction.
    pub fn union(&self, other: &Self) -> Self {
        let (s1, e1) = self.ordered();
        let (s2, e2) = other.ordered();
        let start = if s1.cmp_logical(s2).is_le() {
            s1.clone()
        } else {
            s2.clone()
        };
        let end = if e1.cmp_logical(e2).is_ge() {
            e1.clone()
        } else {
            e2.clone()
        };
        Self {
            anchor: start,
            focus: end,
        }
    }
}

/// Non-empty normalized collection of disjoint [`TextSelectionRange`]s supporting multi-cursor
/// and multi-range batch formatting/editing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionSet {
    ranges: Vec<TextSelectionRange>,
    primary: usize,
}

impl Default for SelectionSet {
    fn default() -> Self {
        Self::single(TextSelectionRange::default())
    }
}

impl SelectionSet {
    pub fn single(range: TextSelectionRange) -> Self {
        Self {
            ranges: vec![range],
            primary: 0,
        }
    }

    pub fn from_ranges(ranges: Vec<TextSelectionRange>, primary: usize) -> Self {
        if ranges.is_empty() {
            return Self::default();
        }
        let mut set = Self {
            primary: primary.min(ranges.len() - 1),
            ranges,
        };
        set.normalize();
        set
    }

    pub fn ranges(&self) -> &[TextSelectionRange] {
        &self.ranges
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn primary(&self) -> &TextSelectionRange {
        &self.ranges[self.primary]
    }

    pub fn len(&self) -> usize {
        self.ranges.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Add a new selection range, merging overlapping/adjacent ranges in canonical document order
    /// and updating `primary` to point to the range absorbing the newly added selection.
    pub fn add_range(&mut self, range: TextSelectionRange) {
        self.ranges.push(range);
        self.primary = self.ranges.len() - 1;
        self.normalize();
    }

    /// Canonicalize ranges: sort by `(start, end)` in document order and merge overlapping/touching
    /// intervals while tracking the primary range index.
    pub fn normalize(&mut self) {
        if self.ranges.is_empty() {
            self.ranges.push(TextSelectionRange::default());
            self.primary = 0;
            return;
        }
        let tagged: Vec<(TextSelectionRange, bool)> = self
            .ranges
            .drain(..)
            .enumerate()
            .map(|(i, r)| (r, i == self.primary))
            .collect();
        let mut sorted = tagged;
        sorted.sort_by(|(a, _), (b, _)| {
            let (as_, ae) = a.ordered();
            let (bs, be) = b.ordered();
            as_.cmp_logical(bs).then_with(|| ae.cmp_logical(be))
        });

        let mut merged: Vec<(TextSelectionRange, bool)> = Vec::with_capacity(sorted.len());
        for (range, is_prim) in sorted {
            if let Some((last, last_prim)) = merged.last_mut()
                && last.overlaps_or_touches(&range)
            {
                *last = last.union(&range);
                *last_prim = *last_prim || is_prim;
                continue;
            }
            merged.push((range, is_prim));
        }

        self.primary = merged.iter().position(|(_, p)| *p).unwrap_or(0);
        self.ranges = merged.into_iter().map(|(r, _)| r).collect();
    }

    /// Return ranges in strictly **reverse document order** so multi-range edits applied sequentially
    /// inside a single atomic transaction never invalidate earlier offsets.
    pub fn ranges_in_reverse_doc_order(&self) -> Vec<TextSelectionRange> {
        let mut out = self.ranges.clone();
        out.sort_by(|a, b| {
            let (as_, ae) = a.ordered();
            let (bs, be) = b.ordered();
            bs.cmp_logical(as_).then_with(|| be.cmp_logical(ae))
        });
        out
    }
}

// ---------------------------------------------------------------------------
// Merged-Cell Ownership Matrix & Fixed-Point Rectangular Closure Algorithm
// ---------------------------------------------------------------------------

/// Inclusive 0-based rectangular grid bounds `[min_row..=max_row, min_col..=max_col]`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridRect {
    pub min_row: usize,
    pub max_row: usize,
    pub min_col: usize,
    pub max_col: usize,
}

impl GridRect {
    pub const fn new(min_row: usize, max_row: usize, min_col: usize, max_col: usize) -> Self {
        Self {
            min_row,
            max_row,
            min_col,
            max_col,
        }
    }

    pub const fn row_count(self) -> usize {
        self.max_row.saturating_sub(self.min_row) + 1
    }

    pub const fn col_count(self) -> usize {
        self.max_col.saturating_sub(self.min_col) + 1
    }

    pub const fn contains(self, row: usize, col: usize) -> bool {
        row >= self.min_row && row <= self.max_row && col >= self.min_col && col <= self.max_col
    }
}

/// Ownership metadata for one logical cell anchor in a [`Table`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellSpanEntry {
    pub anchor_row: usize,
    pub anchor_col: usize,
    pub row_span: usize,
    pub col_span: usize,
}

/// Precomputed `rows × cols` ownership matrix mapping every grid slot `(r, c)` to its owning
/// top-left cell anchor, handling arbitrary `row_span`/`col_span` merged groups safely.
#[derive(Debug, Clone)]
pub struct CellOwnershipGrid {
    pub rows: usize,
    pub cols: usize,
    /// Flat row-major grid of owning `(anchor_row, anchor_col)` pairs.
    owners: Vec<Option<(usize, usize)>>,
    /// Unique sorted top-left cell span entries in reading order.
    entries: Vec<CellSpanEntry>,
}

impl CellOwnershipGrid {
    pub fn build(table: &Table) -> Self {
        let rows = table.rows.len().max(usize::from(table.row_count));
        let mut cols = usize::from(table.col_count);
        let mut raw_entries: Vec<CellSpanEntry> = Vec::new();

        for (r_idx, row) in table.rows.iter().enumerate() {
            for cell in &row.cells {
                let cr = usize::from(cell.row).min(r_idx);
                let cc = usize::from(cell.col);
                let rs = usize::from(cell.row_span.max(1));
                let cs = usize::from(cell.col_span.max(1));
                cols = cols.max(cc + cs);
                raw_entries.push(CellSpanEntry {
                    anchor_row: cr,
                    anchor_col: cc,
                    row_span: rs,
                    col_span: cs,
                });
            }
        }
        let rows = rows.max(
            raw_entries
                .iter()
                .map(|e| e.anchor_row + e.row_span)
                .max()
                .unwrap_or(0),
        );
        let cols = cols.max(1);

        let mut owners = vec![None; rows.saturating_mul(cols)];
        let mut dedup_entries: Vec<CellSpanEntry> = Vec::new();
        let mut seen_anchors = BTreeSet::new();

        raw_entries.sort_by_key(|e| (e.anchor_row, e.anchor_col));
        for e in raw_entries {
            if !seen_anchors.insert((e.anchor_row, e.anchor_col)) {
                continue;
            }
            dedup_entries.push(e);
            for r in e.anchor_row..(e.anchor_row + e.row_span).min(rows) {
                for c in e.anchor_col..(e.anchor_col + e.col_span).min(cols) {
                    owners[r * cols + c] = Some((e.anchor_row, e.anchor_col));
                }
            }
        }

        Self {
            rows,
            cols,
            owners,
            entries: dedup_entries,
        }
    }

    /// Resolve the owning top-left anchor `(anchor_row, anchor_col)` of slot `(row, col)`.
    pub fn owner_of(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        if row >= self.rows || col >= self.cols {
            return None;
        }
        self.owners[row * self.cols + col]
    }

    /// Unique cell anchors in visual reading order (top-to-bottom, left-to-right),
    /// guaranteed never to visit covered shadow slots of merged cells.
    pub fn reading_order_anchors(&self) -> Vec<(usize, usize)> {
        self.entries
            .iter()
            .map(|e| (e.anchor_row, e.anchor_col))
            .collect()
    }

    pub fn entries(&self) -> &[CellSpanEntry] {
        &self.entries
    }

    /// Returns the next unique cell anchor in reading order after `(row, col)`, or `None` if at last cell.
    pub fn next_cell_in_reading_order(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        let anchor = self.owner_of(row, col).unwrap_or((row, col));
        let idx = self
            .entries
            .iter()
            .position(|e| (e.anchor_row, e.anchor_col) == anchor)?;
        self.entries
            .get(idx + 1)
            .map(|e| (e.anchor_row, e.anchor_col))
    }

    /// Returns the previous unique cell anchor in reading order before `(row, col)`, or `None` if at first cell.
    pub fn prev_cell_in_reading_order(&self, row: usize, col: usize) -> Option<(usize, usize)> {
        let anchor = self.owner_of(row, col).unwrap_or((row, col));
        let idx = self
            .entries
            .iter()
            .position(|e| (e.anchor_row, e.anchor_col) == anchor)?;
        if idx == 0 {
            None
        } else {
            let e = self.entries[idx - 1];
            Some((e.anchor_row, e.anchor_col))
        }
    }
}

/// Result of fixed-point merged-cell bounding-box expansion (`expand_cell_range_for_spans`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpandedCellRange {
    pub bounds: GridRect,
    /// Sorted unique top-left anchors `(row, col)` of all cells covered by `bounds`.
    pub covered_anchors: Vec<(usize, usize)>,
    /// Number of fixed-point closure passes executed (always `<= rows + cols`).
    pub iterations: usize,
}

/// Fixed-point merged-cell bounding-box expansion algorithm.
///
/// Whenever the rectangular selection `[r0..=r1, c0..=c1]` touches ANY slot of a merged cell
/// `(r .. r + row_span, c .. c + col_span)`, iteratively expands the bounding rectangle until
/// every overlapped merged group is 100% contained (never slicing a merged cell in half).
pub fn expand_cell_range_for_spans(
    table: &Table,
    start_row: usize,
    start_col: usize,
    end_row: usize,
    end_col: usize,
) -> ExpandedCellRange {
    let grid = CellOwnershipGrid::build(table);
    if grid.rows == 0 || grid.cols == 0 {
        return ExpandedCellRange {
            bounds: GridRect::default(),
            covered_anchors: Vec::new(),
            iterations: 0,
        };
    }

    let max_r_bound = grid.rows - 1;
    let max_c_bound = grid.cols - 1;
    let mut min_row = start_row.min(end_row).min(max_r_bound);
    let mut max_row = start_row.max(end_row).min(max_r_bound);
    let mut min_col = start_col.min(end_col).min(max_c_bound);
    let mut max_col = start_col.max(end_col).min(max_c_bound);

    let max_iters = grid.rows + grid.cols + 2;
    let mut iterations = 0usize;

    loop {
        iterations += 1;
        let mut changed = false;

        for entry in grid.entries() {
            let r_start = entry.anchor_row;
            let r_end = (entry.anchor_row + entry.row_span)
                .saturating_sub(1)
                .min(max_r_bound);
            let c_start = entry.anchor_col;
            let c_end = (entry.anchor_col + entry.col_span)
                .saturating_sub(1)
                .min(max_c_bound);

            let row_overlaps = r_start <= max_row && r_end >= min_row;
            let col_overlaps = c_start <= max_col && c_end >= min_col;
            if row_overlaps && col_overlaps {
                if r_start < min_row {
                    min_row = r_start;
                    changed = true;
                }
                if r_end > max_row {
                    max_row = r_end;
                    changed = true;
                }
                if c_start < min_col {
                    min_col = c_start;
                    changed = true;
                }
                if c_end > max_col {
                    max_col = c_end;
                    changed = true;
                }
            }
        }

        if !changed || iterations >= max_iters {
            break;
        }
    }

    let bounds = GridRect::new(min_row, max_row, min_col, max_col);
    let covered_anchors: Vec<(usize, usize)> = grid
        .entries()
        .iter()
        .filter(|e| {
            let r_end = (e.anchor_row + e.row_span).saturating_sub(1);
            let c_end = (e.anchor_col + e.col_span).saturating_sub(1);
            e.anchor_row <= max_row
                && r_end >= min_row
                && e.anchor_col <= max_col
                && c_end >= min_col
        })
        .map(|e| (e.anchor_row, e.anchor_col))
        .collect();

    ExpandedCellRange {
        bounds,
        covered_anchors,
        iterations,
    }
}

/// Rectangular table cell selection with fixed-point merged-cell closure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCellRange {
    pub table_path: TableAddress,
    /// Top-left anchor where selection began.
    pub anchor_cell: (usize, usize),
    /// Top-left anchor currently under pointer/keyboard focus.
    pub focus_cell: (usize, usize),
    /// Resolved inclusive top row after fixed-point span expansion.
    pub start_row: usize,
    /// Resolved inclusive left column after fixed-point span expansion.
    pub start_col: usize,
    /// Resolved inclusive bottom row after fixed-point span expansion.
    pub end_row: usize,
    /// Resolved inclusive right column after fixed-point span expansion.
    pub end_col: usize,
    /// Sorted unique top-left cell anchors fully contained in `[start_row..=end_row, start_col..=end_col]`.
    pub covered_anchors: Vec<(usize, usize)>,
}

/// Spec alias for [`TableCellRange`].
pub type CellRange = TableCellRange;

impl TableCellRange {
    /// Build a structurally valid [`TableCellRange`] by applying fixed-point merged-cell closure
    /// between `anchor` and `focus` on `table`.
    pub fn from_anchor_focus(
        table: &Table,
        table_path: TableAddress,
        anchor: (usize, usize),
        focus: (usize, usize),
    ) -> Self {
        let grid = CellOwnershipGrid::build(table);
        let anchor_cell = grid.owner_of(anchor.0, anchor.1).unwrap_or(anchor);
        let focus_cell = grid.owner_of(focus.0, focus.1).unwrap_or(focus);
        let expanded = expand_cell_range_for_spans(
            table,
            anchor_cell.0,
            anchor_cell.1,
            focus_cell.0,
            focus_cell.1,
        );
        Self {
            table_path,
            anchor_cell,
            focus_cell,
            start_row: expanded.bounds.min_row,
            start_col: expanded.bounds.min_col,
            end_row: expanded.bounds.max_row,
            end_col: expanded.bounds.max_col,
            covered_anchors: expanded.covered_anchors,
        }
    }

    /// Select a single cell (expanded to its full merged span if merged) — Hancom `F5` twice.
    pub fn single_cell(table: &Table, table_path: TableAddress, row: usize, col: usize) -> Self {
        Self::from_anchor_focus(table, table_path, (row, col), (row, col))
    }

    /// Select the entire table grid — Hancom `F5` three times.
    pub fn entire_table(table: &Table, table_path: TableAddress) -> Self {
        let max_r = table.rows.len().saturating_sub(1);
        let max_c = usize::from(table.col_count.max(1)) - 1;
        Self::from_anchor_focus(table, table_path, (0, 0), (max_r, max_c))
    }

    pub const fn resolved_bounds(&self) -> GridRect {
        GridRect::new(self.start_row, self.end_row, self.start_col, self.end_col)
    }

    /// Extend the current selection to a new `focus` cell, recomputing fixed-point closure.
    pub fn extend_to(&self, table: &Table, new_focus: (usize, usize)) -> Self {
        Self::from_anchor_focus(table, self.table_path.clone(), self.anchor_cell, new_focus)
    }
}

/// Selected floating or inline object(s) (`Picture`, `Shape`, `TextBox`, `Equation`, `Chart`, `Table` frame).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectSelection {
    /// Primary selected object ID.
    pub object_id: u32,
    /// Additional multi-selected object IDs (`Shift+Click` for group/align/distribute).
    #[serde(default)]
    pub extra_object_ids: Vec<u32>,
}

impl ObjectSelection {
    pub const fn single(object_id: u32) -> Self {
        Self {
            object_id,
            extra_object_ids: Vec::new(),
        }
    }

    pub fn all_ids(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(1 + self.extra_object_ids.len());
        out.push(self.object_id);
        out.extend_from_slice(&self.extra_object_ids);
        out
    }

    pub fn contains(&self, id: u32) -> bool {
        self.object_id == id || self.extra_object_ids.contains(&id)
    }

    /// Toggle an object in/out of a multi-object selection (`Shift+Click`).
    /// Returns `None` if removing `id` leaves zero objects selected.
    pub fn toggle(mut self, id: u32) -> Option<Self> {
        if self.object_id == id {
            if self.extra_object_ids.is_empty() {
                return None;
            }
            self.object_id = self.extra_object_ids.remove(0);
            return Some(self);
        }
        if let Some(pos) = self.extra_object_ids.iter().position(|&x| x == id) {
            self.extra_object_ids.remove(pos);
        } else {
            self.extra_object_ids.push(id);
        }
        Some(self)
    }
}

/// Unified interactive editor selection model covering single caret, directed text range,
/// multi-range text selection, merged-cell-aware rectangular table cell ranges, and object selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum EditorSelection {
    Caret(EditorPosition),
    TextRange(TextSelectionRange),
    MultiRange(SelectionSet),
    TableCellRange(TableCellRange),
    ObjectSelection(ObjectSelection),
}

impl Default for EditorSelection {
    fn default() -> Self {
        Self::Caret(EditorPosition::default())
    }
}

impl EditorSelection {
    pub fn caret(pos: EditorPosition) -> Self {
        Self::Caret(pos)
    }

    pub fn text_range(anchor: EditorPosition, focus: EditorPosition) -> Self {
        if anchor.same_logical(&focus) {
            Self::Caret(focus)
        } else {
            Self::TextRange(TextSelectionRange { anchor, focus })
        }
    }

    pub fn multi_range(set: SelectionSet) -> Self {
        if set.len() == 1 {
            let r = set.primary().clone();
            if r.is_collapsed() {
                Self::Caret(r.focus)
            } else {
                Self::TextRange(r)
            }
        } else {
            Self::MultiRange(set)
        }
    }

    pub fn object(object_id: u32) -> Self {
        Self::ObjectSelection(ObjectSelection::single(object_id))
    }

    pub fn is_collapsed_caret(&self) -> bool {
        match self {
            Self::Caret(_) => true,
            Self::TextRange(r) => r.is_collapsed(),
            Self::MultiRange(set) => set.len() == 1 && set.primary().is_collapsed(),
            Self::TableCellRange(_) | Self::ObjectSelection(_) => false,
        }
    }

    /// Returns the primary [`EditorPosition`] (focus position) for text/caret selections,
    /// or the top-left cell start `(start_row, start_col, 0)` for a `TableCellRange`.
    pub fn primary_position(&self) -> Option<EditorPosition> {
        match self {
            Self::Caret(p) => Some(p.clone()),
            Self::TextRange(r) => Some(r.focus.clone()),
            Self::MultiRange(set) => Some(set.primary().focus.clone()),
            Self::TableCellRange(cr) => Some(EditorPosition::new(
                cr.table_path.cell_node_path(cr.start_row, cr.start_col, 0),
                0,
            )),
            Self::ObjectSelection(_) => None,
        }
    }

    /// Converts any text/caret selection into a normalized [`SelectionSet`].
    pub fn as_selection_set(&self) -> Option<SelectionSet> {
        match self {
            Self::Caret(p) => Some(SelectionSet::single(TextSelectionRange::collapsed(
                p.clone(),
            ))),
            Self::TextRange(r) => Some(SelectionSet::single(r.clone())),
            Self::MultiRange(set) => Some(set.clone()),
            Self::TableCellRange(_) | Self::ObjectSelection(_) => None,
        }
    }

    /// Extend the active text/caret selection to `new_focus` while keeping `anchor` fixed.
    pub fn extend_text_to(&self, new_focus: EditorPosition) -> Self {
        let anchor = match self {
            Self::Caret(p) => p.clone(),
            Self::TextRange(r) => r.anchor.clone(),
            Self::MultiRange(set) => set.primary().anchor.clone(),
            _ => new_focus.clone(),
        };
        Self::text_range(anchor, new_focus)
    }

    /// Project body-level text selections onto visual [`SelectionRect`]s via [`TextSourceTable`].
    pub fn project_selection_rects(
        &self,
        doc: &Document,
        table: &TextSourceTable,
    ) -> Vec<SelectionRect> {
        let Some(set) = self.as_selection_set() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for range in set.ranges() {
            if range.is_collapsed() {
                continue;
            }
            let (start, end) = range.ordered();
            if let (
                NodePath::Body {
                    section: s0,
                    paragraph: p0,
                },
                NodePath::Body {
                    section: s1,
                    paragraph: p1,
                },
            ) = (&start.path, &end.path)
            {
                let c0 = resolve_paragraph(doc, &start.path)
                    .map(|p| {
                        TextCoordinateMap::build(&editable_text(p))
                            .utf8_to_char_index(start.byte_offset)
                    })
                    .unwrap_or(0);
                let c1 = resolve_paragraph(doc, &end.path)
                    .map(|p| {
                        TextCoordinateMap::build(&editable_text(p))
                            .utf8_to_char_index(end.byte_offset)
                    })
                    .unwrap_or(0);
                out.extend(
                    table.selection_rects(
                        LogicalPos::new(*s0, *p0, c0),
                        LogicalPos::new(*s1, *p1, c1),
                    ),
                );
            }
        }
        out
    }
}

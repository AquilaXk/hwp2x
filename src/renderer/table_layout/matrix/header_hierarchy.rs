//! Multi-row nested header hierarchy resolver, height-budgeted header repetition planner,
//! and accessible HTML `<th scope="colgroup">` / PDF `/TH` header map generator.
//!
//! Designed for institutional financial, statistical, and government tables where column
//! headers span 2–5 nested levels (e.g., `2025년 > 분기별 실적 > Q1`) alongside vertical
//! row-spanning stub headers (`항목`, `row_span = 3`).

use crate::renderer::table_layout::grid::{GridCellEntry, TableGrid};
use crate::renderer::table_layout::sizing::PositionedTable;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;

const HEADER_EPS: f64 = 1e-6;

/// Accessible semantic scope for a table header cell (HTML5 `scope` & PDF/UA `/Scope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HeaderScope {
    /// Leaf column header (`<th scope="col">`, PDF `/Scope /Column`).
    #[default]
    Col,
    /// Multi-column parent group header (`<th scope="colgroup">`, PDF `/Scope /Column` with `/ColSpan`).
    ColGroup,
    /// Leaf row header (`<th scope="row">`, PDF `/Scope /Row`).
    Row,
    /// Multi-row parent group header (`<th scope="rowgroup">`, PDF `/Scope /Row` with `/RowSpan`).
    RowGroup,
}

impl HeaderScope {
    /// HTML5 `<th scope="...">` attribute value.
    pub const fn to_html_attr(self) -> &'static str {
        match self {
            Self::Col => "col",
            Self::ColGroup => "colgroup",
            Self::Row => "row",
            Self::RowGroup => "rowgroup",
        }
    }

    /// PDF/UA Tagged PDF `/Table` attribute `/Scope` name.
    pub const fn to_pdf_scope(self) -> &'static str {
        match self {
            Self::Col | Self::ColGroup => "/Column",
            Self::Row | Self::RowGroup => "/Row",
        }
    }

    /// Return `true` if this scope represents a column or column-group header.
    pub const fn is_column_scope(self) -> bool {
        matches!(self, Self::Col | Self::ColGroup)
    }

    /// Return `true` if this scope represents a row or row-group header.
    pub const fn is_row_scope(self) -> bool {
        matches!(self, Self::Row | Self::RowGroup)
    }
}

/// One node in the resolved multi-row header hierarchy tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderCellNode {
    /// Index into `TableGrid::cells`.
    pub cell_index: usize,
    /// Deterministic unique identifier used in HTML `id`/`headers` and PDF `/ID`/`/Headers`.
    pub id: String,
    /// Normalized human-readable header text label.
    pub label: String,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// 0-based depth in the header hierarchy (`0` = top-level root header).
    pub level: usize,
    /// Immediate enclosing ancestor header cell index, if nested under a parent group.
    pub parent_cell_index: Option<usize>,
    /// Direct child header cell indices nested beneath this header cell.
    pub children_cell_indices: Vec<usize>,
    /// Semantic scope (`Col`, `ColGroup`, `Row`, `RowGroup`).
    pub scope: HeaderScope,
    /// `true` when no child header cells sit beneath this cell inside the header block.
    pub is_leaf: bool,
}

impl HeaderCellNode {
    /// Exclusive ending row index (`origin_row + row_span`).
    pub const fn end_row(&self) -> usize {
        self.origin_row + self.row_span
    }

    /// Exclusive ending column index (`origin_col + col_span`).
    pub const fn end_col(&self) -> usize {
        self.origin_col + self.col_span
    }
}

/// Top-to-bottom hierarchical header chain resolving a single physical column `col`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnHeaderPath {
    pub col: usize,
    /// Ordered top-to-bottom `cell_index` chain of column headers covering `col`.
    pub cell_indices: Vec<usize>,
    /// Ordered top-to-bottom header IDs for HTML `headers="..."` and PDF `/Headers [...]`.
    pub header_ids: Vec<String>,
    /// Ordered top-to-bottom non-empty labels covering `col`.
    pub labels: Vec<String>,
}

impl ColumnHeaderPath {
    /// Join non-empty hierarchical labels using `separator` (e.g. `" > "` or `" / "`).
    pub fn joined_path(&self, separator: &str) -> String {
        self.labels.join(separator)
    }

    /// Return the deepest (leaf) header cell index for this column, if any.
    pub fn leaf_cell_index(&self) -> Option<usize> {
        self.cell_indices.last().copied()
    }

    /// Depth of the header path for this column.
    pub fn depth(&self) -> usize {
        self.cell_indices.len()
    }
}

/// Accessible HTML5 `<th>` attribute descriptor emitted from a [`HeaderHierarchy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlHeaderCellAttr {
    pub cell_index: usize,
    pub id: String,
    pub scope: HeaderScope,
    pub col_span: usize,
    pub row_span: usize,
    /// Ancestor header IDs (from root to immediate parent) for nested `<th>` cells.
    pub ancestor_headers: Vec<String>,
}

impl HtmlHeaderCellAttr {
    /// Render an accessible HTML5 opening `<th ...>` tag with properly escaped attributes.
    pub fn to_opening_tag(&self) -> String {
        let mut out = String::with_capacity(96);
        out.push_str("<th id=\"");
        push_xml_attr_escaped(&mut out, &self.id);
        out.push_str("\" scope=\"");
        out.push_str(self.scope.to_html_attr());
        out.push('"');
        if self.col_span > 1 {
            out.push_str(" colspan=\"");
            out.push_str(&self.col_span.to_string());
            out.push('"');
        }
        if self.row_span > 1 {
            out.push_str(" rowspan=\"");
            out.push_str(&self.row_span.to_string());
            out.push('"');
        }
        if !self.ancestor_headers.is_empty() {
            out.push_str(" headers=\"");
            for (idx, hid) in self.ancestor_headers.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                push_xml_attr_escaped(&mut out, hid);
            }
            out.push('"');
        }
        out.push('>');
        out
    }
}

/// PDF/UA Tagged PDF `/TH` structure element descriptor emitted from a [`HeaderHierarchy`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfThEntry {
    pub cell_index: usize,
    pub id: String,
    pub scope: &'static str,
    pub col_span: usize,
    pub row_span: usize,
    pub row: usize,
    pub col: usize,
    /// Parent header `/ID` list for nested multi-row headers.
    pub parent_headers: Vec<String>,
}

impl PdfThEntry {
    /// Render a PDF/UA `/TH` structure dictionary fragment suitable for tagged PDF emission.
    pub fn to_pdf_dict_fragment(&self) -> String {
        let mut out = String::with_capacity(140);
        out.push_str("<< /S /TH /ID (");
        push_pdf_literal_escaped(&mut out, &self.id);
        out.push_str(") /A << /O /Table /Scope ");
        out.push_str(self.scope);
        if self.col_span > 1 {
            out.push_str(" /ColSpan ");
            out.push_str(&self.col_span.to_string());
        }
        if self.row_span > 1 {
            out.push_str(" /RowSpan ");
            out.push_str(&self.row_span.to_string());
        }
        if !self.parent_headers.is_empty() {
            out.push_str(" /Headers [");
            for (idx, hid) in self.parent_headers.iter().enumerate() {
                if idx > 0 {
                    out.push(' ');
                }
                out.push('(');
                push_pdf_literal_escaped(&mut out, hid);
                out.push(')');
            }
            out.push(']');
        }
        out.push_str(" >> >>");
        out
    }
}

/// Accessible header ID binding for a body (`<td>` / `/TD`) data cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataCellHeaderBinding {
    pub cell_index: usize,
    pub origin_row: usize,
    pub origin_col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// Ordered deduplicated list of covering column and row header IDs.
    pub header_ids: Vec<String>,
}

impl DataCellHeaderBinding {
    /// Format HTML5 `headers="..."` attribute value (space-delimited IDs).
    pub fn html_headers_attr(&self) -> String {
        self.header_ids.join(" ")
    }

    /// Render a PDF/UA `/TD` `/Headers [(id1) (id2)]` array fragment.
    pub fn to_pdf_headers_array(&self) -> String {
        let mut out = String::with_capacity(self.header_ids.len() * 16 + 4);
        out.push('[');
        for (idx, hid) in self.header_ids.iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            out.push('(');
            push_pdf_literal_escaped(&mut out, hid);
            out.push(')');
        }
        out.push(']');
        out
    }
}

/// Budget policy governing multi-row `is_header` repetition on continuation pages.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeaderRepeatBudget {
    /// Maximum fraction of continuation page height consumable by repeated headers (default `0.45`).
    pub max_header_ratio: f64,
    /// Minimum vertical height (px) strictly reserved for body rows below the repeated header (default `36.0`).
    pub min_body_height_px: f64,
    /// When `true` and the full multi-row header block exceeds the height budget, attempt to
    /// repeat a clean bottom-most suffix of leaf header rows that fits within budget before suppressing.
    pub allow_partial_header_trim: bool,
}

impl Default for HeaderRepeatBudget {
    fn default() -> Self {
        Self {
            max_header_ratio: 0.45,
            min_body_height_px: 36.0,
            allow_partial_header_trim: true,
        }
    }
}

/// Planned multi-row header repetition block for continuation pages under a height budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderRepeatPlan {
    /// Total contiguous header rows detected at the top of the table (`0..total_header_rows`).
    pub total_header_rows: usize,
    /// Row range repeated at the top of each continuation page (empty when suppressed).
    pub repeated_row_range: Range<usize>,
    /// Total vertical height (px) occupied by `repeated_row_range` including internal cell spacing.
    pub repeated_height_px: f64,
    /// Effective maximum vertical header budget (px) derived from page height & policy.
    pub allowed_budget_px: f64,
    /// `true` if repetition had to be suppressed because even the trimmed header exceeded budget.
    pub suppressed: bool,
    /// `true` if the multi-row header was trimmed to a bottom-most suffix to stay within budget.
    pub trimmed_to_leaf_rows: bool,
    /// Ordered cell indices belonging to the repeated block.
    pub repeated_cell_indices: Vec<usize>,
}

/// Complete resolved multi-row nested header hierarchy for a [`TableGrid`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HeaderHierarchy {
    /// Contiguous top header row block count (`0..header_row_count`).
    pub header_row_count: usize,
    /// Number of leading row-header columns detected in the body (`0` if none).
    pub row_header_col_count: usize,
    /// Resolved header nodes (column headers first in reading order, followed by row headers).
    pub nodes: Vec<HeaderCellNode>,
    /// Per-column hierarchical header path indexed by physical column `0..col_count`.
    pub column_paths: Vec<ColumnHeaderPath>,
    /// Accessible header bindings for every non-header body cell.
    pub data_bindings: Vec<DataCellHeaderBinding>,
}

impl HeaderHierarchy {
    /// Resolve multi-row nested header hierarchy from `grid` and optional per-cell labels
    /// (indexed by `GridCellEntry::cell_index`), using the default `"th"` ID prefix.
    pub fn resolve(grid: &TableGrid, cell_labels: &[String]) -> Self {
        Self::resolve_with_options(grid, cell_labels, "th", false)
    }

    /// Resolve multi-row nested header hierarchy with custom HTML/PDF ID prefix and optional
    /// detection of leading body-row stub headers (`is_header` cells in body rows).
    pub fn resolve_with_options(
        grid: &TableGrid,
        cell_labels: &[String],
        id_prefix: &str,
        detect_row_headers: bool,
    ) -> Self {
        let prefix = if id_prefix.trim().is_empty() {
            "th"
        } else {
            id_prefix.trim()
        };
        let header_row_count = detect_header_block_rows(grid);

        // 1. Collect all column-header cells originating inside `0..header_row_count`.
        let mut col_header_cells: Vec<&GridCellEntry> = grid
            .cells
            .iter()
            .filter(|c| c.origin_row < header_row_count)
            .collect();
        col_header_cells.sort_by_key(|c| (c.origin_row, c.origin_col, c.cell_index));

        let mut cell_to_node_idx: HashMap<usize, usize> =
            HashMap::with_capacity(col_header_cells.len());
        let mut nodes: Vec<HeaderCellNode> = Vec::with_capacity(col_header_cells.len());

        for cell in &col_header_cells {
            let label = normalized_cell_label(cell_labels, cell.cell_index);
            let id = format!("{prefix}-r{}-c{}", cell.origin_row, cell.origin_col);
            let scope = if cell.col_span > 1 {
                HeaderScope::ColGroup
            } else {
                HeaderScope::Col
            };
            let node_idx = nodes.len();
            cell_to_node_idx.insert(cell.cell_index, node_idx);
            nodes.push(HeaderCellNode {
                cell_index: cell.cell_index,
                id,
                label,
                origin_row: cell.origin_row,
                origin_col: cell.origin_col,
                row_span: cell.row_span,
                col_span: cell.col_span,
                level: 0,
                parent_cell_index: None,
                children_cell_indices: Vec::new(),
                scope,
                is_leaf: true,
            });
        }

        // 2. Link each nested column-header cell to its immediate enclosing parent in an earlier row.
        for i in 0..nodes.len() {
            let child_row = nodes[i].origin_row;
            if child_row == 0 {
                continue;
            }
            let child_c0 = nodes[i].origin_col;
            let child_c1 = nodes[i].end_col();
            let child_cell_idx = nodes[i].cell_index;

            if let Some(parent_cell_idx) =
                find_enclosing_parent_cell(grid, child_row, child_c0, child_c1, child_cell_idx)
                && let Some(&parent_node_idx) = cell_to_node_idx.get(&parent_cell_idx)
            {
                nodes[i].parent_cell_index = Some(parent_cell_idx);
                nodes[parent_node_idx]
                    .children_cell_indices
                    .push(child_cell_idx);
                nodes[parent_node_idx].is_leaf = false;
                if nodes[parent_node_idx].col_span > 1
                    || !nodes[parent_node_idx].children_cell_indices.is_empty()
                {
                    nodes[parent_node_idx].scope = HeaderScope::ColGroup;
                }
            }
        }

        // 3. Compute deterministic nesting level (`0` for roots, `parent.level + 1` for children).
        //    Because `nodes` are sorted by ascending `origin_row`, parents always precede children.
        for i in 0..nodes.len() {
            if let Some(parent_cell_idx) = nodes[i].parent_cell_index
                && let Some(&p_idx) = cell_to_node_idx.get(&parent_cell_idx)
            {
                nodes[i].level = nodes[p_idx].level + 1;
            }
        }

        // 4. Optional body row-header detection: contiguous leading columns where body cells have `is_header`.
        let mut row_header_col_count = 0usize;
        if detect_row_headers && header_row_count < grid.row_count {
            for c in 0..grid.col_count {
                let mut saw_body_cell = false;
                let mut all_marked_header = true;
                for r in header_row_count..grid.row_count {
                    if let Some(cell) = grid.cell_at(r, c) {
                        saw_body_cell = true;
                        if !cell.is_header {
                            all_marked_header = false;
                            break;
                        }
                    }
                }
                if saw_body_cell && all_marked_header {
                    row_header_col_count += 1;
                } else {
                    break;
                }
            }
        }

        if row_header_col_count > 0 {
            let mut row_header_cells: Vec<&GridCellEntry> = grid
                .cells
                .iter()
                .filter(|c| c.origin_row >= header_row_count && c.origin_col < row_header_col_count)
                .collect();
            row_header_cells.sort_by_key(|c| (c.origin_row, c.origin_col, c.cell_index));

            for cell in row_header_cells {
                let label = normalized_cell_label(cell_labels, cell.cell_index);
                let id = format!("{prefix}-r{}-c{}", cell.origin_row, cell.origin_col);
                let scope = if cell.row_span > 1 {
                    HeaderScope::RowGroup
                } else {
                    HeaderScope::Row
                };
                let node_idx = nodes.len();
                cell_to_node_idx.insert(cell.cell_index, node_idx);
                nodes.push(HeaderCellNode {
                    cell_index: cell.cell_index,
                    id,
                    label,
                    origin_row: cell.origin_row,
                    origin_col: cell.origin_col,
                    row_span: cell.row_span,
                    col_span: cell.col_span,
                    level: cell.origin_col,
                    parent_cell_index: None,
                    children_cell_indices: Vec::new(),
                    scope,
                    is_leaf: cell.origin_col + cell.col_span >= row_header_col_count,
                });
            }
        }

        // 5. Extract per-column top-to-bottom header paths (`0..grid.col_count`).
        let mut column_paths = Vec::with_capacity(grid.col_count);
        for c in 0..grid.col_count {
            let mut cell_indices = Vec::new();
            let mut header_ids = Vec::new();
            let mut labels = Vec::new();
            for r in 0..header_row_count {
                if let Some(cell) = grid.cell_at(r, c) {
                    if cell_indices.last().copied() == Some(cell.cell_index) {
                        continue;
                    }
                    if let Some(&node_idx) = cell_to_node_idx.get(&cell.cell_index) {
                        let node = &nodes[node_idx];
                        cell_indices.push(node.cell_index);
                        header_ids.push(node.id.clone());
                        if !node.label.is_empty() {
                            labels.push(node.label.clone());
                        }
                    }
                }
            }
            column_paths.push(ColumnHeaderPath {
                col: c,
                cell_indices,
                header_ids,
                labels,
            });
        }

        // 6. Bind every non-header body cell to its covering column headers + row headers.
        let mut body_cells: Vec<&GridCellEntry> = grid
            .cells
            .iter()
            .filter(|c| !cell_to_node_idx.contains_key(&c.cell_index))
            .collect();
        body_cells.sort_by_key(|c| (c.origin_row, c.origin_col, c.cell_index));

        let mut data_bindings = Vec::with_capacity(body_cells.len());
        for cell in body_cells {
            let mut ids: Vec<String> = Vec::new();
            let c_end = cell.end_col().min(column_paths.len());
            for path in &column_paths[cell.origin_col.min(c_end)..c_end] {
                for hid in &path.header_ids {
                    if !ids.contains(hid) {
                        ids.push(hid.clone());
                    }
                }
            }
            if row_header_col_count > 0 {
                let r_end = cell.end_row().min(grid.row_count);
                for r in cell.origin_row..r_end {
                    for rc in 0..row_header_col_count {
                        if let Some(rh_cell) = grid.cell_at(r, rc)
                            && let Some(&node_idx) = cell_to_node_idx.get(&rh_cell.cell_index)
                        {
                            let hid = &nodes[node_idx].id;
                            if !ids.contains(hid) {
                                ids.push(hid.clone());
                            }
                        }
                    }
                }
            }

            data_bindings.push(DataCellHeaderBinding {
                cell_index: cell.cell_index,
                origin_row: cell.origin_row,
                origin_col: cell.origin_col,
                row_span: cell.row_span,
                col_span: cell.col_span,
                header_ids: ids,
            });
        }

        Self {
            header_row_count,
            row_header_col_count,
            nodes,
            column_paths,
            data_bindings,
        }
    }

    /// Look up the hierarchical column header path for physical column `col`.
    pub fn column_path(&self, col: usize) -> Option<&ColumnHeaderPath> {
        self.column_paths.get(col)
    }

    /// Look up the [`HeaderCellNode`] corresponding to `cell_index`.
    pub fn node_for_cell(&self, cell_index: usize) -> Option<&HeaderCellNode> {
        self.nodes.iter().find(|n| n.cell_index == cell_index)
    }

    /// Look up the [`DataCellHeaderBinding`] for body cell `cell_index`.
    pub fn data_binding_for_cell(&self, cell_index: usize) -> Option<&DataCellHeaderBinding> {
        self.data_bindings
            .iter()
            .find(|b| b.cell_index == cell_index)
    }

    /// Maximum nesting depth (number of header levels, `0` when no headers exist).
    pub fn max_depth(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.scope.is_column_scope())
            .map(|n| n.level + 1)
            .max()
            .unwrap_or(0)
    }

    /// Plan multi-row `is_header` block repetition on continuation pages with strict height
    /// budget enforcement (and optional safe leaf-row suffix trimming).
    pub fn plan_repeated_headers(
        &self,
        table: &PositionedTable,
        continuation_page_height: f64,
        budget: &HeaderRepeatBudget,
    ) -> HeaderRepeatPlan {
        let h_rows = self.header_row_count.min(table.grid.row_count);
        let page_h = continuation_page_height.max(0.0);
        let ratio = budget.max_header_ratio.clamp(0.05, 0.95);
        let max_by_ratio = page_h * ratio;
        let max_by_body_reserve = (page_h - budget.min_body_height_px.max(0.0)).max(0.0);
        let allowed_budget_px = max_by_ratio.min(max_by_body_reserve);

        if h_rows == 0 || allowed_budget_px <= HEADER_EPS {
            return HeaderRepeatPlan {
                total_header_rows: h_rows,
                repeated_row_range: 0..0,
                repeated_height_px: 0.0,
                allowed_budget_px,
                suppressed: h_rows > 0,
                trimmed_to_leaf_rows: false,
                repeated_cell_indices: Vec::new(),
            };
        }

        let full_height = table.rows_span_height(0, h_rows);
        if full_height <= allowed_budget_px + HEADER_EPS {
            let cell_indices = collect_cells_covering_row_range(&table.grid, 0..h_rows);
            return HeaderRepeatPlan {
                total_header_rows: h_rows,
                repeated_row_range: 0..h_rows,
                repeated_height_px: full_height,
                allowed_budget_px,
                suppressed: false,
                trimmed_to_leaf_rows: false,
                repeated_cell_indices: cell_indices,
            };
        }

        // Full multi-row header exceeds budget: optionally try trimming to the tallest
        // clean bottom-most suffix `start..h_rows` that fits within `allowed_budget_px`.
        if budget.allow_partial_header_trim {
            for start in 1..h_rows {
                let suffix_h = table.rows_span_height(start, h_rows);
                if suffix_h <= allowed_budget_px + HEADER_EPS {
                    let cell_indices = collect_cells_covering_row_range(&table.grid, start..h_rows);
                    return HeaderRepeatPlan {
                        total_header_rows: h_rows,
                        repeated_row_range: start..h_rows,
                        repeated_height_px: suffix_h,
                        allowed_budget_px,
                        suppressed: false,
                        trimmed_to_leaf_rows: true,
                        repeated_cell_indices: cell_indices,
                    };
                }
            }
        }

        HeaderRepeatPlan {
            total_header_rows: h_rows,
            repeated_row_range: 0..0,
            repeated_height_px: 0.0,
            allowed_budget_px,
            suppressed: true,
            trimmed_to_leaf_rows: false,
            repeated_cell_indices: Vec::new(),
        }
    }

    /// Generate accessible HTML5 `<th scope="colgroup" | "col" | "row" | "rowgroup">` attributes
    /// for every header node in the hierarchy.
    pub fn build_html_header_map(&self) -> Vec<HtmlHeaderCellAttr> {
        let index_by_cell: HashMap<usize, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(idx, node)| (node.cell_index, idx))
            .collect();

        self.nodes
            .iter()
            .map(|node| {
                let ancestors = collect_ancestor_header_ids(node, &self.nodes, &index_by_cell);
                HtmlHeaderCellAttr {
                    cell_index: node.cell_index,
                    id: node.id.clone(),
                    scope: node.scope,
                    col_span: node.col_span,
                    row_span: node.row_span,
                    ancestor_headers: ancestors,
                }
            })
            .collect()
    }

    /// Generate PDF/UA Tagged PDF `/TH` structure descriptors for every header node.
    pub fn build_pdf_th_map(&self) -> Vec<PdfThEntry> {
        let index_by_cell: HashMap<usize, usize> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(idx, node)| (node.cell_index, idx))
            .collect();

        self.nodes
            .iter()
            .map(|node| {
                let parents = collect_ancestor_header_ids(node, &self.nodes, &index_by_cell);
                PdfThEntry {
                    cell_index: node.cell_index,
                    id: node.id.clone(),
                    scope: node.scope.to_pdf_scope(),
                    col_span: node.col_span,
                    row_span: node.row_span,
                    row: node.origin_row,
                    col: node.origin_col,
                    parent_headers: parents,
                }
            })
            .collect()
    }
}

/// Detect the contiguous header row block `0..H` at the top of `grid`, automatically extending
/// across any `row_span` header cell that originates inside the header block so nested
/// vertical header spans are never truncated mid-block.
fn detect_header_block_rows(grid: &TableGrid) -> usize {
    let base = grid.header_row_count();
    if base == 0 {
        return 0;
    }
    let mut end = base;
    let mut changed = true;
    while changed {
        changed = false;
        for cell in &grid.cells {
            if cell.origin_row < end && cell.is_header && cell.end_row() > end {
                end = cell.end_row().min(grid.row_count);
                changed = true;
            }
        }
    }
    end
}

/// Locate the immediate enclosing ancestor header cell above `(child_row, child_c0..child_c1)`.
fn find_enclosing_parent_cell(
    grid: &TableGrid,
    child_row: usize,
    child_c0: usize,
    child_c1: usize,
    child_cell_idx: usize,
) -> Option<usize> {
    // Walk upward from `child_row - 1` down to `0`, preferring the closest strictly enclosing
    // header cell; fall back to the immediately abutting header cell directly above `child_c0`.
    let mut fallback: Option<usize> = None;
    for r in (0..child_row).rev() {
        if let Some(candidate) = grid.cell_at(r, child_c0) {
            if candidate.cell_index == child_cell_idx {
                continue;
            }
            if candidate.origin_col <= child_c0 && candidate.end_col() >= child_c1 {
                return Some(candidate.cell_index);
            }
            if fallback.is_none() && candidate.end_row() <= child_row {
                fallback = Some(candidate.cell_index);
            }
        }
    }
    fallback
}

/// Collect top-to-bottom ancestor header IDs (root -> immediate parent) for a nested header node.
fn collect_ancestor_header_ids(
    node: &HeaderCellNode,
    nodes: &[HeaderCellNode],
    index_by_cell: &HashMap<usize, usize>,
) -> Vec<String> {
    let mut rev_ids = Vec::new();
    let mut cur_parent = node.parent_cell_index;
    let mut guard = 0usize;
    while let Some(p_cell) = cur_parent {
        if guard >= nodes.len() {
            break;
        }
        guard += 1;
        if let Some(&p_idx) = index_by_cell.get(&p_cell) {
            rev_ids.push(nodes[p_idx].id.clone());
            cur_parent = nodes[p_idx].parent_cell_index;
        } else {
            break;
        }
    }
    rev_ids.reverse();
    rev_ids
}

fn collect_cells_covering_row_range(grid: &TableGrid, rows: Range<usize>) -> Vec<usize> {
    let mut out = Vec::new();
    for r in rows {
        for cell in grid.cells_covering_row(r) {
            if !out.contains(&cell.cell_index) {
                out.push(cell.cell_index);
            }
        }
    }
    out
}

fn normalized_cell_label(labels: &[String], cell_index: usize) -> String {
    labels
        .get(cell_index)
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

fn push_xml_attr_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            other => out.push(other),
        }
    }
}

fn push_pdf_literal_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            other => out.push(other),
        }
    }
}

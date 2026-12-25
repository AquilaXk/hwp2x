//! WCAG 2.1 / PDF-UA / Screen-Reader Accessible Table Linearizer & Scope Graph.
//!
//! Provides:
//! - Automatic multi-level column & row header hierarchy inference (`scope="col"`,
//!   `scope="colgroup"`, `scope="row"`, `scope="rowgroup"`) and cycle-safe explicit
//!   `id` / `headers` graph resolution matching HTML5 Table Algorithm §4.9.12.2 and
//!   PDF/UA ISO 14289-1.
//! - Multi-signal Layout-Only vs Semantic Data Table classifier with calibrated confidence
//!   scores and structured evidence diagnostics.
//! - Natural Korean & English screen-reader cell announcements
//!   (e.g., `"2026년 1분기, 매출액: 1,250억원"` / `"2026 Q1, Revenue: 1,250"`).
//! - PDF/UA ISO 14289-1 structure tag tree generation (`Table`, `Caption`, `THead`, `TBody`,
//!   `TFoot`, `TR`, `TH`, `TD`).
//! - Structured RFC 4180 CSV, GFM Markdown, and XSS-safe HTML5 + WAI-ARIA table exporters.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// Output language for screen-reader announcements and table summaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum A11yLanguage {
    #[default]
    Korean,
    English,
    Bilingual,
}

/// HTML5 / WCAG 2.1 / PDF-UA header scope attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HeaderScope {
    Col,
    Row,
    ColGroup,
    RowGroup,
    #[default]
    Auto,
}

impl HeaderScope {
    /// Canonical HTML5 `scope` attribute value (`None` when `Auto` was not resolved).
    pub const fn html_attr(self) -> Option<&'static str> {
        match self {
            Self::Col => Some("col"),
            Self::Row => Some("row"),
            Self::ColGroup => Some("colgroup"),
            Self::RowGroup => Some("rowgroup"),
            Self::Auto => None,
        }
    }

    /// Canonical PDF/UA `/Scope` name (`Column`, `Row`, `Both`).
    pub const fn pdf_ua_scope(self) -> &'static str {
        match self {
            Self::Col | Self::ColGroup => "Column",
            Self::Row | Self::RowGroup => "Row",
            Self::Auto => "Both",
        }
    }
}

/// Semantic role inferred for a single table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CellSemanticRole {
    ColumnHeader,
    RowHeader,
    CornerHeader,
    #[default]
    DataCell,
    SummaryFooterCell,
    EmptySpacer,
}

impl CellSemanticRole {
    #[inline]
    pub const fn is_header(self) -> bool {
        matches!(
            self,
            Self::ColumnHeader | Self::RowHeader | Self::CornerHeader
        )
    }
}

/// High-level semantic purpose inferred for a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TablePurpose {
    /// Standard structured relational / financial / statistical data table.
    #[default]
    SemanticData,
    /// Two-axis cross-tabulation matrix with both column headers and row headers.
    MatrixCrossTab,
    /// 2-column or repeating key-value form / metadata sheet.
    KeyValueForm,
    /// Calendar or timetable grid (days of week / time slots).
    CalendarOrSchedule,
    /// Presentational layout-only grid (`role="presentation"`).
    LayoutOnly,
}

/// Reading traversal order for linearized screen-reader output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinearizationOrder {
    #[default]
    RowMajor,
    ColumnMajor,
    SmartKeyValue,
}

/// How spanned cells (`col_span > 1` or `row_span > 1`) are materialized in CSV export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CsvSpanMode {
    /// Repeat the cell text across every slot covered by its span (best for downstream analytics).
    RepeatValue,
    /// Place value only in the origin `(row, col)` slot and leave covered slots empty.
    #[default]
    TopLeftOnly,
    /// Place value in origin slot and emit `""` continuation markers.
    EmptyContinuation,
}

/// Single cell input descriptor for accessibility linearization & classification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A11yCellInput {
    pub cell_index: usize,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub text: String,
    pub explicit_is_header: bool,
    pub explicit_scope: Option<HeaderScope>,
    pub explicit_id: Option<String>,
    pub explicit_headers: Vec<String>,
    pub is_bold: bool,
    pub has_shaded_bg: bool,
    pub has_borders: bool,
    pub is_footer_summary: bool,
    pub formula: Option<String>,
    pub numeric_value: Option<f64>,
}

impl A11yCellInput {
    /// Convenience constructor for a standard data cell.
    pub fn data(cell_index: usize, row: usize, col: usize, text: impl Into<String>) -> Self {
        let s = text.into();
        let num = parse_numeric_value(&s);
        Self {
            cell_index,
            row,
            col,
            row_span: 1,
            col_span: 1,
            text: s,
            explicit_is_header: false,
            explicit_scope: None,
            explicit_id: None,
            explicit_headers: Vec::new(),
            is_bold: false,
            has_shaded_bg: false,
            has_borders: true,
            is_footer_summary: false,
            formula: None,
            numeric_value: num,
        }
    }

    /// Convenience constructor for a header cell with optional spans and explicit scope.
    pub fn header(
        cell_index: usize,
        row: usize,
        col: usize,
        row_span: usize,
        col_span: usize,
        text: impl Into<String>,
        scope: Option<HeaderScope>,
    ) -> Self {
        Self {
            cell_index,
            row,
            col,
            row_span: row_span.max(1),
            col_span: col_span.max(1),
            text: text.into(),
            explicit_is_header: true,
            explicit_scope: scope,
            explicit_id: None,
            explicit_headers: Vec::new(),
            is_bold: true,
            has_shaded_bg: true,
            has_borders: true,
            is_footer_summary: false,
            formula: None,
            numeric_value: None,
        }
    }

    /// Normalized trimmed single-line display label.
    pub fn clean_text(&self) -> String {
        normalize_whitespace(&self.text)
    }

    #[inline]
    pub fn end_row(&self, row_count: usize) -> usize {
        self.row.saturating_add(self.row_span.max(1)).min(row_count)
    }

    #[inline]
    pub fn end_col(&self, col_count: usize) -> usize {
        self.col.saturating_add(self.col_span.max(1)).min(col_count)
    }
}

/// Complete table input for accessibility analysis, scope resolution, and export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A11yTableInput {
    pub table_id: String,
    pub caption: Option<String>,
    pub summary: Option<String>,
    pub row_count: usize,
    pub col_count: usize,
    /// Number of explicitly declared header rows (`0` allows heuristic inference).
    pub declared_header_rows: usize,
    /// Number of explicitly declared header columns (`0` allows heuristic inference).
    pub declared_header_cols: usize,
    pub cells: Vec<A11yCellInput>,
    pub nested_depth: usize,
    pub has_zebra_striping: bool,
    /// Fraction of table edges carrying visible borders (`0.0..=1.0`).
    pub border_coverage_ratio: f64,
}

impl A11yTableInput {
    /// Construct a minimal [`A11yTableInput`] with default border coverage `1.0`.
    pub fn new(
        table_id: impl Into<String>,
        row_count: usize,
        col_count: usize,
        cells: Vec<A11yCellInput>,
    ) -> Self {
        Self {
            table_id: table_id.into(),
            caption: None,
            summary: None,
            row_count,
            col_count,
            declared_header_rows: 0,
            declared_header_cols: 0,
            cells,
            nested_depth: 0,
            has_zebra_striping: false,
            border_coverage_ratio: 1.0,
        }
    }
}

/// Configuration for [`linearize_table_a11y`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A11yLinearizerConfig {
    pub language: A11yLanguage,
    pub reading_order: LinearizationOrder,
    /// Prefix announcements with `"3행 2열, "` / `"Row 3, Column 2, "`.
    pub include_coordinates_in_announcement: bool,
    /// Append span metadata (`" (2열 병합)"` / `" (spans 2 columns)"`) when `span > 1`.
    pub include_span_in_announcement: bool,
    /// Emit announcements for empty data cells (`"비어 있음"` / `"empty"`).
    pub announce_empty_cells: bool,
    pub csv_span_mode: CsvSpanMode,
    /// Prefix used for generated cell `id` attributes (defaults to `table_id`).
    pub id_prefix: Option<String>,
}

impl Default for A11yLinearizerConfig {
    fn default() -> Self {
        Self {
            language: A11yLanguage::Korean,
            reading_order: LinearizationOrder::RowMajor,
            include_coordinates_in_announcement: false,
            include_span_in_announcement: false,
            announce_empty_cells: true,
            csv_span_mode: CsvSpanMode::TopLeftOnly,
            id_prefix: None,
        }
    }
}

/// A single resolved header node in [`HeaderScopeGraph`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedHeaderNode {
    pub cell_index: usize,
    pub id: String,
    pub text: String,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub scope: HeaderScope,
    pub role: CellSemanticRole,
    /// Depth level within its header band (`0` = outermost group header, `1` = leaf header, ...).
    pub level: usize,
    /// Parent header IDs in outer-to-inner order (e.g., `"2026년"` is parent of `"1분기"`).
    pub parent_header_ids: Vec<String>,
}

/// Resolved header binding for any cell (data, summary, or header) in the table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellScopeBinding {
    pub cell_index: usize,
    pub id: String,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub role: CellSemanticRole,
    pub scope: Option<HeaderScope>,
    pub col_header_ids: Vec<String>,
    pub row_header_ids: Vec<String>,
    pub all_header_ids: Vec<String>,
    pub col_header_texts: Vec<String>,
    pub row_header_texts: Vec<String>,
}

/// Complete inferred & explicit header hierarchy graph for a table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeaderScopeGraph {
    pub headers: Vec<ResolvedHeaderNode>,
    pub bindings: Vec<CellScopeBinding>,
    /// Number of top rows forming the multi-level column header band.
    pub header_row_band: usize,
    /// Number of leading columns forming the multi-level row header band.
    pub header_col_band: usize,
    /// Number of footer summary rows detected at the bottom of the table.
    pub footer_row_count: usize,
    /// Count of cyclic explicit `headers` references broken safely.
    pub cycles_broken: usize,
}

impl HeaderScopeGraph {
    /// Lookup a cell's [`CellScopeBinding`] by `cell_index`.
    pub fn binding_for_cell(&self, cell_index: usize) -> Option<&CellScopeBinding> {
        self.bindings.iter().find(|b| b.cell_index == cell_index)
    }

    /// Lookup a header node by its assigned `id`.
    pub fn header_by_id(&self, id: &str) -> Option<&ResolvedHeaderNode> {
        self.headers.iter().find(|h| h.id == id)
    }
}

/// Individual auditable heuristic signal contributing to [`TablePurposeAssessment`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClassificationSignal {
    pub name: String,
    pub weight: f64,
    pub score_delta: f64,
    pub explanation: String,
}

/// Result of classifying whether a table is semantic data vs layout-only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TablePurposeAssessment {
    pub purpose: TablePurpose,
    pub is_layout_table: bool,
    /// Calibrated classification confidence in `[0.50, 0.99]`.
    pub confidence: f64,
    /// Raw aggregate semantic data score (`> 0` leans semantic data, `< 0` leans layout-only).
    pub data_score: f64,
    pub signals: Vec<ClassificationSignal>,
}

/// Screen-reader announcement generated for a single table cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellAnnouncement {
    pub cell_index: usize,
    pub row: usize,
    pub col: usize,
    pub role: CellSemanticRole,
    pub korean_text: String,
    pub english_text: String,
    pub active_text: String,
    pub col_headers: Vec<String>,
    pub row_headers: Vec<String>,
    pub value_text: String,
}

/// PDF/UA ISO 14289-1 structure element kind for tagged tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PdfUaTagKind {
    Table,
    Caption,
    THead,
    TBody,
    TFoot,
    Tr,
    Th,
    Td,
}

/// Recursive PDF/UA tagged structure tree node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfUaTableTag {
    pub kind: PdfUaTagKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    pub col_span: usize,
    pub row_span: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<PdfUaTableTag>,
}

/// Complete accessibility linearization result produced by [`linearize_table_a11y`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct A11yLinearizationResult {
    pub table_overview_ko: String,
    pub table_overview_en: String,
    pub table_overview: String,
    pub assessment: TablePurposeAssessment,
    pub scope_graph: HeaderScopeGraph,
    pub announcements: Vec<CellAnnouncement>,
    pub pdf_ua_tree: PdfUaTableTag,
}

// ─────────────────────────────────────────────────────────────────────────────
// Parsing & Content Classification Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn normalize_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

/// Detect whether a cell string represents a numeric / currency / percentage / unit figure
/// (handles Korean units like `"1,250억원"`, `"35.4%"`, `"₩12,000"`, `"$42.5M"`, `"-18.2"`).
pub fn parse_numeric_value(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Strip common currency symbols, commas, parentheses (accounting negative), and Korean/EN units.
    let neg_parens = s.starts_with('(') && s.ends_with(')');
    let core = if neg_parens { &s[1..s.len() - 1] } else { s };
    let mut cleaned = String::new();
    let mut saw_digit = false;
    let mut saw_dot = false;
    let mut alpha_other = 0usize;

    let stripped = core
        .trim_start_matches(['₩', '$', '€', '£', '¥', '￦', ' '])
        .trim_end_matches([
            '%', '원', '억', '만', '천', '조', '건', '명', '개', '호', '일', '월', '년', ' ',
        ]);
    // Also strip trailing multi-char Korean unit suffixes such as "억원", "만원", "백만원", "천원".
    let stripped = stripped
        .trim_end_matches("백만원")
        .trim_end_matches("천만원")
        .trim_end_matches("억원")
        .trim_end_matches("만원")
        .trim_end_matches("천원")
        .trim_end_matches("조원")
        .trim_end_matches("KRW")
        .trim_end_matches("USD")
        .trim();

    for (idx, ch) in stripped.chars().enumerate() {
        if ch.is_ascii_digit() {
            cleaned.push(ch);
            saw_digit = true;
        } else if ch == ',' {
            continue;
        } else if ch == '.' && !saw_dot {
            cleaned.push('.');
            saw_dot = true;
        } else if (ch == '-' || ch == '+') && idx == 0 {
            cleaned.push(ch);
        } else if ch.is_whitespace() {
            continue;
        } else {
            alpha_other += 1;
        }
    }

    if !saw_digit || alpha_other > 0 {
        return None;
    }
    let val = cleaned.parse::<f64>().ok()?;
    Some(if neg_parens { -val.abs() } else { val })
}

fn is_summary_keyword(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "합계"
            | "총계"
            | "소계"
            | "계"
            | "평균"
            | "총합"
            | "합"
            | "total"
            | "subtotal"
            | "grand total"
            | "sum"
            | "average"
            | "avg"
            | "mean"
    ) || lower.starts_with("합계")
        || lower.starts_with("소계")
        || lower.starts_with("총계")
        || lower.starts_with("total")
        || lower.starts_with("subtotal")
}

fn is_calendar_header(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "월" | "화"
            | "수"
            | "목"
            | "금"
            | "토"
            | "일"
            | "월요일"
            | "화요일"
            | "수요일"
            | "목요일"
            | "금요일"
            | "토요일"
            | "일요일"
            | "mon"
            | "tue"
            | "wed"
            | "thu"
            | "fri"
            | "sat"
            | "sun"
            | "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
    )
}

/// Build a 2D occupancy map `grid[r][c] = Option<index into input.cells>`.
fn build_occupancy(input: &A11yTableInput) -> Vec<Vec<Option<usize>>> {
    let mut grid = vec![vec![None; input.col_count]; input.row_count];
    for (idx, cell) in input.cells.iter().enumerate() {
        let r0 = cell.row.min(input.row_count);
        let c0 = cell.col.min(input.col_count);
        let r1 = cell.end_row(input.row_count);
        let c1 = cell.end_col(input.col_count);
        for row_vec in &mut grid[r0..r1] {
            for slot in &mut row_vec[c0..c1] {
                if slot.is_none() {
                    *slot = Some(idx);
                }
            }
        }
    }
    grid
}

// ─────────────────────────────────────────────────────────────────────────────
// Header Hierarchy & Scope Graph Builder
// ─────────────────────────────────────────────────────────────────────────────

/// Infer the top column-header band height (`header_row_band`) and left row-header band width
/// (`header_col_band`), then construct the complete [`HeaderScopeGraph`].
pub fn build_header_scope_graph(
    input: &A11yTableInput,
    id_prefix: Option<&str>,
) -> HeaderScopeGraph {
    let rows = input.row_count;
    let cols = input.col_count;
    if rows == 0 || cols == 0 || input.cells.is_empty() {
        return HeaderScopeGraph {
            headers: Vec::new(),
            bindings: Vec::new(),
            header_row_band: 0,
            header_col_band: 0,
            footer_row_count: 0,
            cycles_broken: 0,
        };
    }

    let prefix = id_prefix.filter(|s| !s.is_empty()).unwrap_or_else(|| {
        if input.table_id.is_empty() {
            "tbl"
        } else {
            &input.table_id
        }
    });
    let grid = build_occupancy(input);

    // 1. Determine multi-level column header band depth (`header_row_band`).
    let mut header_row_band = input.declared_header_rows.min(rows);
    if header_row_band == 0 {
        for (r, grid_row) in grid.iter().enumerate().take(rows) {
            let row_cells: Vec<&A11yCellInput> =
                input.cells.iter().filter(|c| c.row == r).collect();
            if row_cells.is_empty() {
                // Row might be spanned over from above; keep extending if every slot belongs to a header above.
                let all_above_header = grid_row.iter().take(cols).all(|slot| {
                    slot.map(|idx| input.cells[idx].row < r && input.cells[idx].explicit_is_header)
                        .unwrap_or(false)
                });
                if all_above_header && r < rows.saturating_sub(1) {
                    header_row_band = r + 1;
                    continue;
                }
                break;
            }
            let explicit_hdr_count = row_cells
                .iter()
                .filter(|c| {
                    c.explicit_is_header
                        || matches!(
                            c.explicit_scope,
                            Some(HeaderScope::Col | HeaderScope::ColGroup)
                        )
                })
                .count();
            let styled_hdr_count = row_cells
                .iter()
                .filter(|c| (c.is_bold || c.has_shaded_bg) && c.numeric_value.is_none())
                .count();
            let has_col_group_span = row_cells
                .iter()
                .any(|c| c.col_span > 1 && c.numeric_value.is_none());

            if explicit_hdr_count * 2 >= row_cells.len() {
                header_row_band = r + 1;
                // Also extend through any row_span of header cells starting in this row.
                let max_end = row_cells
                    .iter()
                    .filter(|c| c.explicit_is_header)
                    .map(|c| c.end_row(rows))
                    .max()
                    .unwrap_or(r + 1);
                if max_end < rows {
                    header_row_band = header_row_band.max(max_end);
                }
            } else if r == 0
                && rows >= 2
                && (styled_hdr_count * 2 >= row_cells.len() || has_col_group_span)
            {
                header_row_band = 1;
            } else if r < header_row_band {
                // Already included via row_span from an earlier header row.
            } else {
                break;
            }
        }
        // Guard: never consume the entire table as column headers if there are >= 2 rows.
        if rows >= 2 && header_row_band >= rows {
            header_row_band = rows - 1;
        }
    }

    // 2. Determine multi-level row header band width (`header_col_band`).
    let mut header_col_band = input.declared_header_cols.min(cols);
    if header_col_band == 0 && cols >= 2 {
        for c in 0..cols.saturating_sub(1) {
            let body_col_cells: Vec<&A11yCellInput> = input
                .cells
                .iter()
                .filter(|cell| cell.row >= header_row_band && cell.col == c)
                .collect();
            if body_col_cells.is_empty() {
                break;
            }
            let explicit_row_hdr = body_col_cells
                .iter()
                .filter(|cell| {
                    cell.explicit_is_header
                        || matches!(
                            cell.explicit_scope,
                            Some(HeaderScope::Row | HeaderScope::RowGroup)
                        )
                })
                .count();
            let non_numeric_text = body_col_cells
                .iter()
                .filter(|cell| {
                    let t = cell.clean_text();
                    !t.is_empty()
                        && cell.numeric_value.is_none()
                        && parse_numeric_value(&t).is_none()
                })
                .count();
            let styled_count = body_col_cells
                .iter()
                .filter(|cell| cell.is_bold || cell.has_shaded_bg || cell.row_span > 1)
                .count();

            // Check if columns to the right in the body contain numeric data.
            let right_has_numeric = input.cells.iter().any(|cell| {
                cell.row >= header_row_band
                    && cell.col > c
                    && (cell.numeric_value.is_some()
                        || parse_numeric_value(&cell.clean_text()).is_some())
            });

            if explicit_row_hdr * 2 >= body_col_cells.len() {
                header_col_band = c + 1;
            } else if c == 0
                && non_numeric_text * 2 >= body_col_cells.len()
                && (styled_count * 2 >= body_col_cells.len() || right_has_numeric)
            {
                header_col_band = 1;
            } else {
                break;
            }
        }
    }

    // 3. Detect footer summary rows at the bottom of the table.
    let mut footer_row_count = 0usize;
    for r in (header_row_band..rows).rev() {
        let row_cells: Vec<&A11yCellInput> = input.cells.iter().filter(|c| c.row == r).collect();
        let is_footer = row_cells.iter().any(|c| {
            c.is_footer_summary || (c.col <= header_col_band && is_summary_keyword(&c.clean_text()))
        });
        if is_footer {
            footer_row_count += 1;
        } else {
            break;
        }
    }
    let footer_start_row = rows.saturating_sub(footer_row_count);

    // 4. Assign stable deterministic IDs and classify each cell's semantic role & scope.
    let mut cell_ids: Vec<String> = Vec::with_capacity(input.cells.len());
    let mut id_to_pos: HashMap<String, usize> = HashMap::with_capacity(input.cells.len());
    for (pos, cell) in input.cells.iter().enumerate() {
        let id = cell
            .explicit_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("{prefix}-r{}-c{}", cell.row, cell.col));
        id_to_pos.insert(id.clone(), pos);
        cell_ids.push(id);
    }

    let mut roles: Vec<CellSemanticRole> = Vec::with_capacity(input.cells.len());
    let mut scopes: Vec<Option<HeaderScope>> = Vec::with_capacity(input.cells.len());

    for cell in &input.cells {
        let in_col_hdr_band = cell.row < header_row_band;
        let in_row_hdr_band = cell.col < header_col_band;
        let is_empty = cell.clean_text().is_empty();

        let (role, scope) = if let Some(exp_scope) = cell.explicit_scope {
            match exp_scope {
                HeaderScope::Col | HeaderScope::ColGroup => {
                    (CellSemanticRole::ColumnHeader, Some(exp_scope))
                }
                HeaderScope::Row | HeaderScope::RowGroup => {
                    (CellSemanticRole::RowHeader, Some(exp_scope))
                }
                HeaderScope::Auto => {
                    if in_col_hdr_band && in_row_hdr_band {
                        (CellSemanticRole::CornerHeader, Some(HeaderScope::Col))
                    } else if in_col_hdr_band {
                        let sc = if cell.col_span > 1 {
                            HeaderScope::ColGroup
                        } else {
                            HeaderScope::Col
                        };
                        (CellSemanticRole::ColumnHeader, Some(sc))
                    } else if in_row_hdr_band {
                        let sc = if cell.row_span > 1 {
                            HeaderScope::RowGroup
                        } else {
                            HeaderScope::Row
                        };
                        (CellSemanticRole::RowHeader, Some(sc))
                    } else {
                        (CellSemanticRole::DataCell, None)
                    }
                }
            }
        } else if in_col_hdr_band && in_row_hdr_band {
            // Top-left corner header spanning row-header columns.
            let sc = if cell.col_span > 1 {
                HeaderScope::ColGroup
            } else {
                HeaderScope::Col
            };
            (CellSemanticRole::CornerHeader, Some(sc))
        } else if in_col_hdr_band {
            let sc = if cell.col_span > 1 {
                HeaderScope::ColGroup
            } else {
                HeaderScope::Col
            };
            (CellSemanticRole::ColumnHeader, Some(sc))
        } else if in_row_hdr_band {
            let sc = if cell.row_span > 1 {
                HeaderScope::RowGroup
            } else {
                HeaderScope::Row
            };
            (CellSemanticRole::RowHeader, Some(sc))
        } else if cell.explicit_is_header {
            let sc = if cell.col_span > 1 {
                HeaderScope::ColGroup
            } else if cell.row_span > 1 {
                HeaderScope::RowGroup
            } else {
                HeaderScope::Col
            };
            (CellSemanticRole::ColumnHeader, Some(sc))
        } else if cell.row >= footer_start_row && footer_row_count > 0 {
            (CellSemanticRole::SummaryFooterCell, None)
        } else if is_empty {
            (CellSemanticRole::EmptySpacer, None)
        } else {
            (CellSemanticRole::DataCell, None)
        };

        roles.push(role);
        scopes.push(scope);
    }

    // 5. Build header nodes with outer-to-inner parent links.
    let mut headers: Vec<ResolvedHeaderNode> = Vec::new();
    for (pos, cell) in input.cells.iter().enumerate() {
        if !roles[pos].is_header() {
            continue;
        }
        let mut parent_ids = Vec::new();
        match roles[pos] {
            CellSemanticRole::ColumnHeader => {
                // Collect ancestor column headers strictly above this row overlapping `cell.col`.
                let mut seen = HashSet::new();
                for grid_row in &grid[..cell.row] {
                    if let Some(above_pos) = grid_row[cell.col]
                        && above_pos != pos
                        && matches!(roles[above_pos], CellSemanticRole::ColumnHeader)
                        && seen.insert(above_pos)
                    {
                        parent_ids.push(cell_ids[above_pos].clone());
                    }
                }
            }
            CellSemanticRole::RowHeader => {
                // Collect ancestor row headers strictly left of this col overlapping `cell.row`.
                let mut seen = HashSet::new();
                for &slot in &grid[cell.row][..cell.col] {
                    if let Some(left_pos) = slot
                        && left_pos != pos
                        && matches!(roles[left_pos], CellSemanticRole::RowHeader)
                        && seen.insert(left_pos)
                    {
                        parent_ids.push(cell_ids[left_pos].clone());
                    }
                }
            }
            _ => {}
        }

        let level = match roles[pos] {
            CellSemanticRole::ColumnHeader | CellSemanticRole::CornerHeader => cell.row,
            CellSemanticRole::RowHeader => cell.col,
            _ => 0,
        };

        headers.push(ResolvedHeaderNode {
            cell_index: cell.cell_index,
            id: cell_ids[pos].clone(),
            text: cell.clean_text(),
            row: cell.row,
            col: cell.col,
            row_span: cell.row_span.max(1),
            col_span: cell.col_span.max(1),
            scope: scopes[pos].unwrap_or(HeaderScope::Auto),
            role: roles[pos],
            level,
            parent_header_ids: parent_ids,
        });
    }

    // 6. Resolve every cell's full column-header and row-header chains (explicit `headers` + inferred).
    let mut bindings = Vec::with_capacity(input.cells.len());
    let mut cycles_broken = 0usize;

    for (pos, cell) in input.cells.iter().enumerate() {
        let mut col_hdr_ids: Vec<String> = Vec::new();
        let mut row_hdr_ids: Vec<String> = Vec::new();
        let mut col_hdr_texts: Vec<String> = Vec::new();
        let mut row_hdr_texts: Vec<String> = Vec::new();

        if !cell.explicit_headers.is_empty() {
            // Follow explicit `headers` attribute chain with cycle detection!
            let mut visited = HashSet::new();
            visited.insert(cell_ids[pos].clone());
            let mut stack: Vec<String> = cell.explicit_headers.iter().rev().cloned().collect();
            let mut resolved_explicit: Vec<usize> = Vec::new();

            while let Some(hid) = stack.pop() {
                if !visited.insert(hid.clone()) {
                    cycles_broken += 1;
                    continue;
                }
                if let Some(&hpos) = id_to_pos.get(&hid) {
                    resolved_explicit.push(hpos);
                    for parent in input.cells[hpos].explicit_headers.iter().rev() {
                        if !visited.contains(parent) {
                            stack.push(parent.clone());
                        } else {
                            cycles_broken += 1;
                        }
                    }
                }
            }

            // Sort outer-to-inner by (row, col) for natural reading hierarchy.
            resolved_explicit.sort_by_key(|&p| (input.cells[p].row, input.cells[p].col));
            for hpos in resolved_explicit {
                let htext = input.cells[hpos].clean_text();
                let hid = cell_ids[hpos].clone();
                if matches!(roles[hpos], CellSemanticRole::RowHeader) {
                    row_hdr_ids.push(hid);
                    if !htext.is_empty() {
                        row_hdr_texts.push(htext);
                    }
                } else {
                    col_hdr_ids.push(hid);
                    if !htext.is_empty() {
                        col_hdr_texts.push(htext);
                    }
                }
            }
        } else if !roles[pos].is_header() {
            // HTML5 §4.9.12.2 automatic header assignment:
            // Scan upward across `0..cell.row` for all column headers covering `cell.col..cell.end_col`.
            let mut seen_col = HashSet::new();
            let c_end = cell.end_col(cols);
            for grid_row in &grid[..cell.row] {
                for &slot in &grid_row[cell.col..c_end] {
                    if let Some(hpos) = slot
                        && matches!(
                            roles[hpos],
                            CellSemanticRole::ColumnHeader | CellSemanticRole::CornerHeader
                        )
                        && seen_col.insert(hpos)
                    {
                        col_hdr_ids.push(cell_ids[hpos].clone());
                        let t = input.cells[hpos].clean_text();
                        if !t.is_empty() {
                            col_hdr_texts.push(t);
                        }
                    }
                }
            }

            // Scan leftward across `0..cell.col` for all row headers covering `cell.row..cell.end_row`.
            let mut seen_row = HashSet::new();
            let r_end = cell.end_row(rows);
            for c in 0..cell.col {
                for grid_row in &grid[cell.row..r_end] {
                    if let Some(hpos) = grid_row[c]
                        && matches!(roles[hpos], CellSemanticRole::RowHeader)
                        && seen_row.insert(hpos)
                    {
                        row_hdr_ids.push(cell_ids[hpos].clone());
                        let t = input.cells[hpos].clean_text();
                        if !t.is_empty() {
                            row_hdr_texts.push(t);
                        }
                    }
                }
            }
        }

        let mut all_header_ids = Vec::with_capacity(col_hdr_ids.len() + row_hdr_ids.len());
        all_header_ids.extend(col_hdr_ids.iter().cloned());
        for rid in &row_hdr_ids {
            if !all_header_ids.contains(rid) {
                all_header_ids.push(rid.clone());
            }
        }

        bindings.push(CellScopeBinding {
            cell_index: cell.cell_index,
            id: cell_ids[pos].clone(),
            row: cell.row,
            col: cell.col,
            row_span: cell.row_span.max(1),
            col_span: cell.col_span.max(1),
            role: roles[pos],
            scope: scopes[pos],
            col_header_ids: col_hdr_ids,
            row_header_ids: row_hdr_ids,
            all_header_ids,
            col_header_texts: col_hdr_texts,
            row_header_texts: row_hdr_texts,
        });
    }

    HeaderScopeGraph {
        headers,
        bindings,
        header_row_band,
        header_col_band,
        footer_row_count,
        cycles_broken,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Layout-Only vs Semantic Data Table Classifier
// ─────────────────────────────────────────────────────────────────────────────

/// Classify whether `input` is a semantic data table, cross-tab matrix, key-value form,
/// calendar/schedule, or presentational layout-only table, returning a calibrated confidence score.
pub fn classify_table_purpose(
    input: &A11yTableInput,
    graph: &HeaderScopeGraph,
) -> TablePurposeAssessment {
    let mut signals = Vec::new();
    let mut score = 0.0_f64;

    let mut add_signal = |name: &str, weight: f64, delta: f64, explanation: String| {
        score += delta;
        signals.push(ClassificationSignal {
            name: name.to_string(),
            weight,
            score_delta: delta,
            explanation,
        });
    };

    let total_cells = input.cells.len().max(1);
    let non_empty_cells = input
        .cells
        .iter()
        .filter(|c| !c.clean_text().is_empty())
        .count();
    let empty_ratio = 1.0 - (non_empty_cells as f64 / total_cells as f64);

    // Signal 1: Single-row or single-column wrapper tables are overwhelmingly layout tables.
    if input.row_count <= 1 || input.col_count <= 1 {
        add_signal(
            "single_axis_grid",
            0.45,
            -0.45,
            format!(
                "Single-axis {}x{} table strongly indicates visual layout wrapper",
                input.row_count, input.col_count
            ),
        );
    } else if input.row_count >= 3 && input.col_count >= 2 {
        add_signal(
            "multi_row_multi_col",
            0.20,
            0.20,
            format!(
                "{}x{} tabular grid supports structured relational data",
                input.row_count, input.col_count
            ),
        );
    }

    // Signal 2: Caption or summary attribute present.
    if input.caption.as_ref().is_some_and(|c| !c.trim().is_empty())
        || input.summary.as_ref().is_some_and(|s| !s.trim().is_empty())
    {
        add_signal(
            "caption_or_summary",
            0.25,
            0.25,
            "Explicit table caption or accessibility summary present".to_string(),
        );
    }

    // Signal 3: Header band presence (column headers and/or row headers).
    if graph.header_row_band > 0 || graph.header_col_band > 0 {
        let delta = if graph.header_row_band > 0 && graph.header_col_band > 0 {
            0.35
        } else {
            0.25
        };
        add_signal(
            "header_hierarchy",
            delta,
            delta,
            format!(
                "Detected {} header row(s) and {} header column(s)",
                graph.header_row_band, graph.header_col_band
            ),
        );
    } else {
        add_signal(
            "no_headers_detected",
            0.25,
            -0.25,
            "No explicit or styled column/row headers detected".to_string(),
        );
    }

    // Signal 4: Numeric / financial / typed data density in non-header cells.
    let data_cells: Vec<&A11yCellInput> = input
        .cells
        .iter()
        .filter(|c| c.row >= graph.header_row_band && c.col >= graph.header_col_band)
        .collect();
    let numeric_count = data_cells
        .iter()
        .filter(|c| c.numeric_value.is_some() || parse_numeric_value(&c.clean_text()).is_some())
        .count();
    let numeric_ratio = if data_cells.is_empty() {
        0.0
    } else {
        numeric_count as f64 / data_cells.len() as f64
    };
    if numeric_ratio >= 0.40 {
        add_signal(
            "numeric_column_density",
            0.30,
            0.30,
            format!(
                "{:.0}% of data cells hold numeric/currency/percentage values",
                numeric_ratio * 100.0
            ),
        );
    } else if numeric_ratio > 0.10 {
        add_signal(
            "moderate_numeric_density",
            0.12,
            0.12,
            format!(
                "{:.0}% of data cells hold numeric values",
                numeric_ratio * 100.0
            ),
        );
    }

    // Signal 5: Summary/total footer rows or cell formulas.
    let has_formula = input.cells.iter().any(|c| c.formula.is_some());
    if graph.footer_row_count > 0 || has_formula {
        add_signal(
            "summary_or_formula",
            0.20,
            0.20,
            "Summary/total row or table formula detected".to_string(),
        );
    }

    // Signal 6: Border coverage and zebra striping.
    let bc = input.border_coverage_ratio.clamp(0.0, 1.0);
    if bc >= 0.50 || input.has_zebra_striping {
        add_signal(
            "visual_grid_structure",
            0.12,
            0.12,
            format!(
                "Visible grid borders ({:.0}% coverage) reinforce tabular structure",
                bc * 100.0
            ),
        );
    } else if bc < 0.15 {
        add_signal(
            "borderless_layout_hint",
            0.25,
            -0.25,
            format!(
                "Near-borderless grid ({:.0}% coverage) is a strong layout-table indicator",
                bc * 100.0
            ),
        );
    }

    // Signal 7: Sparse empty-spacer ratio.
    if empty_ratio >= 0.50 {
        add_signal(
            "high_empty_spacer_ratio",
            0.25,
            -0.25,
            format!("{:.0}% of cells are empty spacers", empty_ratio * 100.0),
        );
    }

    // Signal 8: Long multi-sentence prose blocks inside cells (classic page-column layout hack).
    let long_prose_cells = input
        .cells
        .iter()
        .filter(|c| c.clean_text().chars().count() > 140)
        .count();
    if long_prose_cells > 0 && (long_prose_cells as f64 / total_cells as f64) >= 0.40 {
        add_signal(
            "long_prose_columns",
            0.30,
            -0.30,
            format!(
                "{long_prose_cells} cell(s) contain long prose blocks (>140 chars), suggesting page layout"
            ),
        );
    }

    // Signal 9: Deeply nested table penalty.
    if input.nested_depth >= 2 {
        add_signal(
            "deep_nesting",
            0.12,
            -0.12,
            format!(
                "Nested depth {} reduces likelihood of primary standalone data table",
                input.nested_depth
            ),
        );
    }

    // Calibrate confidence via smooth logistic mapping of |score|.
    let confidence = (1.0 / (1.0 + (-score.abs() * 3.2).exp())).clamp(0.50, 0.99);
    let is_layout_table = score < 0.0;

    let purpose = if is_layout_table {
        TablePurpose::LayoutOnly
    } else {
        // Distinguish Calendar, CrossTab, KeyValueForm, and general SemanticData.
        let cal_hdr_hits = graph
            .headers
            .iter()
            .filter(|h| is_calendar_header(&h.text))
            .count();
        if cal_hdr_hits >= 5 {
            TablePurpose::CalendarOrSchedule
        } else if graph.header_row_band > 0 && graph.header_col_band > 0 {
            TablePurpose::MatrixCrossTab
        } else if input.col_count == 2 && graph.header_row_band == 0 && graph.header_col_band == 1 {
            TablePurpose::KeyValueForm
        } else {
            TablePurpose::SemanticData
        }
    };

    TablePurposeAssessment {
        purpose,
        is_layout_table,
        confidence,
        data_score: score,
        signals,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Natural Korean & English Screen-Reader Cell Announcements
// ─────────────────────────────────────────────────────────────────────────────

fn format_cell_announcement(
    cell: &A11yCellInput,
    binding: &CellScopeBinding,
    config: &A11yLinearizerConfig,
) -> CellAnnouncement {
    let raw_val = cell.clean_text();
    let is_empty = raw_val.is_empty();
    let val_ko = if is_empty {
        "비어 있음".to_string()
    } else {
        raw_val.clone()
    };
    let val_en = if is_empty {
        "empty".to_string()
    } else {
        raw_val.clone()
    };

    let col_chain = binding.col_header_texts.join(" ");
    let row_chain = binding.row_header_texts.join(" ");

    let build_header_prefix = |col_s: &str, row_s: &str| -> String {
        match (col_s.is_empty(), row_s.is_empty()) {
            (true, true) => String::new(),
            (false, true) => col_s.to_string(),
            (true, false) => row_s.to_string(),
            (false, false) => format!("{col_s}, {row_s}"),
        }
    };

    let header_prefix = build_header_prefix(&col_chain, &row_chain);

    let mut ko = if header_prefix.is_empty() {
        val_ko.clone()
    } else {
        format!("{header_prefix}: {val_ko}")
    };
    let mut en = if header_prefix.is_empty() {
        val_en.clone()
    } else {
        format!("{header_prefix}: {val_en}")
    };

    if config.include_coordinates_in_announcement {
        ko = format!("{}행 {}열, {ko}", cell.row + 1, cell.col + 1);
        en = format!("Row {}, Column {}, {en}", cell.row + 1, cell.col + 1);
    }

    if config.include_span_in_announcement && (cell.row_span > 1 || cell.col_span > 1) {
        let mut ko_parts = Vec::new();
        let mut en_parts = Vec::new();
        if cell.row_span > 1 {
            ko_parts.push(format!("{}행 병합", cell.row_span));
            en_parts.push(format!("spans {} rows", cell.row_span));
        }
        if cell.col_span > 1 {
            ko_parts.push(format!("{}열 병합", cell.col_span));
            en_parts.push(format!("spans {} columns", cell.col_span));
        }
        let _ = write!(ko, " ({})", ko_parts.join(", "));
        let _ = write!(en, " ({})", en_parts.join(", "));
    }

    let active_text = match config.language {
        A11yLanguage::Korean => ko.clone(),
        A11yLanguage::English => en.clone(),
        A11yLanguage::Bilingual => format!("{ko} | {en}"),
    };

    CellAnnouncement {
        cell_index: cell.cell_index,
        row: cell.row,
        col: cell.col,
        role: binding.role,
        korean_text: ko,
        english_text: en,
        active_text,
        col_headers: binding.col_header_texts.clone(),
        row_headers: binding.row_header_texts.clone(),
        value_text: raw_val,
    }
}

/// Build the PDF/UA ISO 14289-1 structure tag tree (`Table`, `Caption`, `THead`, `TBody`,
/// `TFoot`, `TR`, `TH`, `TD`) from `input` and `graph`.
pub fn build_pdf_ua_table_tree(input: &A11yTableInput, graph: &HeaderScopeGraph) -> PdfUaTableTag {
    let mut table_children = Vec::new();

    if let Some(ref cap) = input.caption
        && !cap.trim().is_empty()
    {
        table_children.push(PdfUaTableTag {
            kind: PdfUaTagKind::Caption,
            id: None,
            scope: None,
            headers: Vec::new(),
            col_span: 1,
            row_span: 1,
            actual_text: Some(normalize_whitespace(cap)),
            children: Vec::new(),
        });
    }

    let footer_start = input.row_count.saturating_sub(graph.footer_row_count);
    let mut thead_rows = Vec::new();
    let mut tbody_rows = Vec::new();
    let mut tfoot_rows = Vec::new();

    for r in 0..input.row_count {
        let mut row_cells: Vec<(usize, &A11yCellInput)> = input
            .cells
            .iter()
            .enumerate()
            .filter(|(_, c)| c.row == r)
            .collect();
        row_cells.sort_by_key(|(_, c)| c.col);

        let mut tr_children = Vec::with_capacity(row_cells.len());
        for (pos, cell) in row_cells {
            let binding = &graph.bindings[pos];
            let is_th = binding.role.is_header();
            tr_children.push(PdfUaTableTag {
                kind: if is_th {
                    PdfUaTagKind::Th
                } else {
                    PdfUaTagKind::Td
                },
                id: Some(binding.id.clone()),
                scope: if is_th {
                    Some(
                        binding
                            .scope
                            .unwrap_or(HeaderScope::Auto)
                            .pdf_ua_scope()
                            .to_string(),
                    )
                } else {
                    None
                },
                headers: if is_th {
                    Vec::new()
                } else {
                    binding.all_header_ids.clone()
                },
                col_span: cell.col_span.max(1),
                row_span: cell.row_span.max(1),
                actual_text: Some(cell.clean_text()),
                children: Vec::new(),
            });
        }

        let tr_node = PdfUaTableTag {
            kind: PdfUaTagKind::Tr,
            id: None,
            scope: None,
            headers: Vec::new(),
            col_span: 1,
            row_span: 1,
            actual_text: None,
            children: tr_children,
        };

        if r < graph.header_row_band {
            thead_rows.push(tr_node);
        } else if graph.footer_row_count > 0 && r >= footer_start {
            tfoot_rows.push(tr_node);
        } else {
            tbody_rows.push(tr_node);
        }
    }

    if !thead_rows.is_empty() {
        table_children.push(PdfUaTableTag {
            kind: PdfUaTagKind::THead,
            id: None,
            scope: None,
            headers: Vec::new(),
            col_span: 1,
            row_span: 1,
            actual_text: None,
            children: thead_rows,
        });
    }
    if !tbody_rows.is_empty() {
        table_children.push(PdfUaTableTag {
            kind: PdfUaTagKind::TBody,
            id: None,
            scope: None,
            headers: Vec::new(),
            col_span: 1,
            row_span: 1,
            actual_text: None,
            children: tbody_rows,
        });
    }
    if !tfoot_rows.is_empty() {
        table_children.push(PdfUaTableTag {
            kind: PdfUaTagKind::TFoot,
            id: None,
            scope: None,
            headers: Vec::new(),
            col_span: 1,
            row_span: 1,
            actual_text: None,
            children: tfoot_rows,
        });
    }

    PdfUaTableTag {
        kind: PdfUaTagKind::Table,
        id: Some(input.table_id.clone()),
        scope: None,
        headers: Vec::new(),
        col_span: input.col_count,
        row_span: input.row_count,
        actual_text: input.summary.clone(),
        children: table_children,
    }
}

/// Complete entry point: infer header scope graph, classify layout vs semantic data table,
/// generate natural Korean & English cell announcements, and construct the PDF/UA tag tree.
pub fn linearize_table_a11y(
    input: &A11yTableInput,
    config: &A11yLinearizerConfig,
) -> A11yLinearizationResult {
    let scope_graph = build_header_scope_graph(input, config.id_prefix.as_deref());
    let assessment = classify_table_purpose(input, &scope_graph);

    // Order cells for reading traversal.
    let mut order: Vec<usize> = (0..input.cells.len()).collect();
    match config.reading_order {
        LinearizationOrder::RowMajor | LinearizationOrder::SmartKeyValue => {
            order.sort_by_key(|&i| (input.cells[i].row, input.cells[i].col));
        }
        LinearizationOrder::ColumnMajor => {
            order.sort_by_key(|&i| (input.cells[i].col, input.cells[i].row));
        }
    }

    let mut announcements = Vec::with_capacity(order.len());
    for pos in order {
        let cell = &input.cells[pos];
        let binding = &scope_graph.bindings[pos];
        if !config.announce_empty_cells
            && binding.role == CellSemanticRole::EmptySpacer
            && cell.clean_text().is_empty()
        {
            continue;
        }
        announcements.push(format_cell_announcement(cell, binding, config));
    }

    let cap_label = input
        .caption
        .as_deref()
        .map(normalize_whitespace)
        .filter(|s| !s.is_empty());

    let table_overview_ko = if assessment.is_layout_table {
        format!(
            "레이아웃 표 ({}행 {}열, role=presentation)",
            input.row_count, input.col_count
        )
    } else if let Some(ref cap) = cap_label {
        format!(
            "표 \"{cap}\", {}행 {}열 (머리글 {}행 {}열)",
            input.row_count,
            input.col_count,
            scope_graph.header_row_band,
            scope_graph.header_col_band
        )
    } else {
        format!(
            "데이터 표, {}행 {}열 (머리글 {}행 {}열)",
            input.row_count,
            input.col_count,
            scope_graph.header_row_band,
            scope_graph.header_col_band
        )
    };

    let table_overview_en = if assessment.is_layout_table {
        format!(
            "Layout table ({} rows by {} columns, role=presentation)",
            input.row_count, input.col_count
        )
    } else if let Some(ref cap) = cap_label {
        format!(
            "Table \"{cap}\", {} rows by {} columns ({} header row(s), {} header column(s))",
            input.row_count,
            input.col_count,
            scope_graph.header_row_band,
            scope_graph.header_col_band
        )
    } else {
        format!(
            "Data table, {} rows by {} columns ({} header row(s), {} header column(s))",
            input.row_count,
            input.col_count,
            scope_graph.header_row_band,
            scope_graph.header_col_band
        )
    };

    let table_overview = match config.language {
        A11yLanguage::Korean => table_overview_ko.clone(),
        A11yLanguage::English => table_overview_en.clone(),
        A11yLanguage::Bilingual => format!("{table_overview_ko} | {table_overview_en}"),
    };

    let pdf_ua_tree = build_pdf_ua_table_tree(input, &scope_graph);

    A11yLinearizationResult {
        table_overview_ko,
        table_overview_en,
        table_overview,
        assessment,
        scope_graph,
        announcements,
        pdf_ua_tree,
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Structured Exporters: RFC 4180 CSV, GFM Markdown, HTML5 + WAI-ARIA
// ─────────────────────────────────────────────────────────────────────────────

fn escape_csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        let escaped = s.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        s.to_string()
    }
}

/// Export a table as RFC 4180 compliant CSV with configurable span materialization.
pub fn export_table_csv(input: &A11yTableInput, span_mode: CsvSpanMode) -> String {
    if input.row_count == 0 || input.col_count == 0 {
        return String::new();
    }
    let grid = build_occupancy(input);
    let mut out = String::new();

    for (r, grid_row) in grid.iter().enumerate().take(input.row_count) {
        for (c, &slot) in grid_row.iter().enumerate().take(input.col_count) {
            if c > 0 {
                out.push(',');
            }
            let val = match slot {
                None => String::new(),
                Some(idx) => {
                    let cell = &input.cells[idx];
                    let is_origin = cell.row == r && cell.col == c;
                    match span_mode {
                        CsvSpanMode::RepeatValue => cell.clean_text(),
                        CsvSpanMode::TopLeftOnly | CsvSpanMode::EmptyContinuation => {
                            if is_origin {
                                cell.clean_text()
                            } else {
                                String::new()
                            }
                        }
                    }
                }
            };
            out.push_str(&escape_csv_field(&val));
        }
        if r + 1 < input.row_count {
            out.push('\n');
        }
    }
    out
}

fn escape_markdown_cell(s: &str) -> String {
    s.replace('|', "\\|")
        .replace('\r', "")
        .replace('\n', "<br>")
        .trim()
        .to_string()
}

/// Export a table as GitHub-Flavored Markdown (GFM), flattening multi-level column headers
/// with `" / "` separators and inferring numeric right-alignment (`---:`).
pub fn export_table_markdown(input: &A11yTableInput, graph: &HeaderScopeGraph) -> String {
    if input.row_count == 0 || input.col_count == 0 {
        return String::new();
    }
    let grid = build_occupancy(input);
    let hdr_rows = graph.header_row_band.max(1).min(input.row_count);

    // Flatten multi-level header band per column (`"2026년 / 1분기"`).
    let mut flat_headers = Vec::with_capacity(input.col_count);
    for c in 0..input.col_count {
        let mut parts: Vec<String> = Vec::new();
        let mut last_idx: Option<usize> = None;
        for row_vec in &grid[0..hdr_rows] {
            if let Some(idx) = row_vec[c] {
                if last_idx == Some(idx) {
                    continue;
                }
                last_idx = Some(idx);
                let t = escape_markdown_cell(&input.cells[idx].clean_text());
                if !t.is_empty() && parts.last().is_none_or(|p| p != &t) {
                    parts.push(t);
                }
            }
        }
        flat_headers.push(parts.join(" / "));
    }

    // Infer column alignment: right-align columns where >= 60% of non-empty body cells are numeric.
    let mut alignments = Vec::with_capacity(input.col_count);
    for c in 0..input.col_count {
        let mut non_empty = 0usize;
        let mut numeric = 0usize;
        for row_vec in &grid[hdr_rows..input.row_count] {
            if let Some(idx) = row_vec[c] {
                let cell = &input.cells[idx];
                let t = cell.clean_text();
                if !t.is_empty() {
                    non_empty += 1;
                    if cell.numeric_value.is_some() || parse_numeric_value(&t).is_some() {
                        numeric += 1;
                    }
                }
            }
        }
        if non_empty > 0 && numeric * 5 >= non_empty * 3 {
            alignments.push("---:");
        } else {
            alignments.push(":---");
        }
    }

    let mut out = String::new();
    // Header row
    out.push('|');
    for h in &flat_headers {
        let _ = write!(out, " {h} |");
    }
    out.push('\n');

    // Separator row
    out.push('|');
    for a in &alignments {
        let _ = write!(out, " {a} |");
    }

    // Body rows
    for (r, grid_row) in grid.iter().enumerate().take(input.row_count).skip(hdr_rows) {
        out.push('\n');
        out.push('|');
        for (c, &slot) in grid_row.iter().enumerate().take(input.col_count) {
            let txt = match slot {
                Some(idx) => {
                    let cell = &input.cells[idx];
                    if cell.row == r && cell.col == c {
                        escape_markdown_cell(&cell.clean_text())
                    } else {
                        String::new()
                    }
                }
                None => String::new(),
            };
            let _ = write!(out, " {txt} |");
        }
    }

    out
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Export a WCAG 2.1 + WAI-ARIA HTML5 `<table>` with `role`, `<caption>`, `<thead>`/`<tbody>`/
/// `<tfoot>`, `id`, `scope`, `headers`, `colspan`, `rowspan`, `aria-rowcount`, `aria-colcount`,
/// `aria-rowindex`, `aria-colindex`, and `aria-label` (100% HTML-escaped / XSS-safe).
pub fn export_table_html_aria(input: &A11yTableInput, result: &A11yLinearizationResult) -> String {
    let graph = &result.scope_graph;
    let role = if result.assessment.is_layout_table {
        "presentation"
    } else {
        "table"
    };

    let ann_by_cell: HashMap<usize, &CellAnnouncement> = result
        .announcements
        .iter()
        .map(|a| (a.cell_index, a))
        .collect();

    let mut out = String::new();
    let _ = write!(
        out,
        "<table id=\"{}\" role=\"{role}\" aria-rowcount=\"{}\" aria-colcount=\"{}\"",
        escape_html(&input.table_id),
        input.row_count,
        input.col_count
    );
    if let Some(ref sum) = input.summary
        && !sum.trim().is_empty()
    {
        let _ = write!(out, " aria-description=\"{}\"", escape_html(sum.trim()));
    }
    out.push_str(">\n");

    if let Some(ref cap) = input.caption
        && !cap.trim().is_empty()
    {
        let _ = writeln!(out, "  <caption>{}</caption>", escape_html(cap.trim()));
    }

    let footer_start = input.row_count.saturating_sub(graph.footer_row_count);

    let emit_rows = |out: &mut String, section_tag: &str, r_start: usize, r_end: usize| {
        if r_start >= r_end {
            return;
        }
        let _ = writeln!(out, "  <{section_tag}>");
        for r in r_start..r_end {
            let _ = writeln!(out, "    <tr aria-rowindex=\"{}\">", r + 1);
            let mut row_cells: Vec<(usize, &A11yCellInput)> = input
                .cells
                .iter()
                .enumerate()
                .filter(|(_, c)| c.row == r)
                .collect();
            row_cells.sort_by_key(|(_, c)| c.col);

            for (pos, cell) in row_cells {
                let binding = &graph.bindings[pos];
                let is_th = !result.assessment.is_layout_table && binding.role.is_header();
                let tag = if is_th { "th" } else { "td" };

                let _ = write!(
                    out,
                    "      <{tag} id=\"{}\" aria-colindex=\"{}\"",
                    escape_html(&binding.id),
                    cell.col + 1
                );
                if is_th && let Some(sc_str) = binding.scope.and_then(HeaderScope::html_attr) {
                    let _ = write!(out, " scope=\"{sc_str}\"");
                }
                if !is_th && !binding.all_header_ids.is_empty() {
                    let hdrs = binding.all_header_ids.join(" ");
                    let _ = write!(out, " headers=\"{}\"", escape_html(&hdrs));
                }
                if cell.col_span > 1 {
                    let _ = write!(out, " colspan=\"{}\"", cell.col_span);
                }
                if cell.row_span > 1 {
                    let _ = write!(out, " rowspan=\"{}\"", cell.row_span);
                }
                if !is_th
                    && !result.assessment.is_layout_table
                    && let Some(ann) = ann_by_cell.get(&cell.cell_index)
                {
                    let _ = write!(out, " aria-label=\"{}\"", escape_html(&ann.active_text));
                }
                let _ = writeln!(out, ">{}</{tag}>", escape_html(&cell.clean_text()));
            }
            out.push_str("    </tr>\n");
        }
        let _ = writeln!(out, "  </{section_tag}>");
    };

    if result.assessment.is_layout_table {
        emit_rows(&mut out, "tbody", 0, input.row_count);
    } else {
        emit_rows(&mut out, "thead", 0, graph.header_row_band);
        emit_rows(&mut out, "tbody", graph.header_row_band, footer_start);
        emit_rows(&mut out, "tfoot", footer_start, input.row_count);
    }

    out.push_str("</table>");
    out
}

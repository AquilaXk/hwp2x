//! Wave 20 Pro Table Grid Solver (`grid_solver`):
//! Constrained Table Column-Width Optimizer, Exact Border-Collapse Conflict Matrix,
//! Rotated-Text Cell Layout Engine, and WCAG 2.1 / PDF-UA Accessible Table Linearizer.
//!
//! Modularized into:
//! - [`constrained_cols`]: Primal-Dual Active-Set + Dykstra Quadratic Program column-width
//!   optimizer handling arbitrary overlapping `col_span` width constraints, mixed
//!   `Fixed`/`Percent`/`Auto`/`MinContent`/`MaxContent`/`MinMax`/`Fr` tracks, CSS Tables
//!   Level 3 + Hancom proportional slack distribution, zero-width collapse guards, and
//!   exact-sum integer `HWPUNIT` rounding (Largest-Remainder & Bresenham error diffusion).
//! - [`border_conflict`]: Strict 6-tier CSS 2.1 / Hancom border-collapse conflict matrix
//!   (`Hidden > VisibleOverNone > StylePriority > Width > ElementOrigin > ReadingOrder`),
//!   exact 4-way corner `Miter`/`Bevel`/`Notch` junction polygon solver for differing widths
//!   and colors, and Liang-Barsky diagonal-border clipping.
//! - [`rotated_cells`]: `90°` / `270°` / `VerticalRlTb` / `Skewed` cell layout engine with
//!   axis transposition, binary-search minimum intrinsic height solving, 3×3 transposed
//!   alignment, and balanced Paint IR v2 [`PaintCommand`] transform emission.
//! - [`a11y_linearizer`]: WCAG 2.1 / PDF-UA / screen-reader accessible table linearizer with
//!   multi-level header scope graph inference (`scope`, `id`, `headers`), layout-vs-data
//!   classification with confidence scores, natural Korean & English cell announcements,
//!   PDF/UA tag trees, and RFC 4180 CSV / GFM Markdown / HTML5-ARIA exporters.

pub mod a11y_linearizer;
pub mod border_conflict;
pub mod constrained_cols;
pub mod rotated_cells;

#[cfg(test)]
mod tests;

pub use a11y_linearizer::{
    A11yCellInput, A11yLanguage, A11yLinearizationResult, A11yLinearizerConfig, A11yTableInput,
    CellAnnouncement, CellScopeBinding, CellSemanticRole, ClassificationSignal, CsvSpanMode,
    HeaderScope, HeaderScopeGraph, LinearizationOrder, PdfUaTableTag, PdfUaTagKind,
    ResolvedHeaderNode, TablePurpose, TablePurposeAssessment, build_header_scope_graph,
    build_pdf_ua_table_tree, classify_table_purpose, export_table_csv, export_table_html_aria,
    export_table_markdown, linearize_table_a11y, parse_numeric_value,
};
pub use border_conflict::{
    BorderCandidate, BorderCellSpec, BorderCollapseInput, BorderCollapseMatrix, BorderMatrixStats,
    BorderOriginLevel, ClippedCellDiagonals, ClippedDiagonalSegment, CollapseBorderStyle,
    ConflictPrecedenceMode, CornerJoinStyle, CornerJunctionPolygon, CornerJunctionSolution,
    DiagonalClipSpec, DiagonalSegmentKind, EdgeSide, FourSideBorderSpec, GroupBorderSpec,
    JunctionArm, JunctionTopology, ReadingOrderKey, ResolvedBorderEdge, WinningTier,
    classify_junction_topology, clip_cell_diagonals, compare_visible_candidates,
    compute_inner_border_clip_rect, emit_clipped_diagonal_commands, liang_barsky_clip_segment,
    polygon_area, resolve_border_conflict, solve_4way_corner_junction,
    solve_border_collapse_matrix,
};
pub use constrained_cols::{
    ColTrackSpec, ColumnIntrinsicBounds, ColumnSolveInput, ConstrainedColConfig,
    ConstrainedColResult, EffectiveTrackSummary, KktResiduals, PercentOverflowPolicy,
    RoundedHwpWidths, RoundingStrategy, SlackDistributionPolicy, SpanConstraintStatus,
    SpanWidthConstraint, ZeroWidthGuardPolicy, cholesky_ldlt_solve, compute_column_xs_px,
    project_dykstra_weighted, round_widths_to_hwp_units, solve_constrained_columns,
    solve_fr_tracks, spanned_width_px,
};
pub use rotated_cells::{
    CellWritingMode, HorzAlign, LogicalPadding, RotatedCellInput, RotatedCellLayout,
    RotatedCellMetrics, RotatedCellStyle, TransposedAxes, VertAlign, VerticalLatinMode,
    VerticalRunSegment, VerticalSegmentKind, WrappedRotatedLine, compute_block_align_offset,
    compute_inline_align_offset, compute_min_intrinsic_height_for_width, compute_skewed_cell_quad,
    compute_transposed_axes, emit_rotated_cell_paint_commands, estimate_char_advance_px,
    is_cjk_or_hangul, layout_rotated_cell, measure_text_inline_px, transpose_padding,
};

use crate::model::fills::CenterLineKind;
use crate::model::section::VerticalTextMode;
use crate::model::table::{CellRotation, RichTable, Table};
use crate::paint::commands::PaintCommand;
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::renderer::table_layout::grid::{CellPadding, TableGrid};
use crate::units::{ColorRef, HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::fmt;

const MOD_EPS: f64 = 1e-6;

/// Complete per-cell specification combining sizing constraints, writing mode, typography,
/// border declarations, diagonal lines, and accessibility metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCellConstraint {
    pub cell_index: usize,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub text: String,
    /// Optional explicit minimum width demand for this cell (for `col_span >= 1`) in `px`.
    pub min_width_px: Option<f64>,
    /// Optional explicit preferred width target for this cell in `px`.
    pub preferred_width_px: Option<f64>,
    /// Optional explicit hard maximum width cap for this cell in `px`.
    pub max_width_px: Option<f64>,
    /// Soft quadratic weight when this cell spans multiple columns.
    pub span_soft_weight: f64,
    /// Optional explicit minimum height floor for this cell in `px`.
    pub min_height_px: f64,
    /// Text writing mode, alignment, typography, and padding.
    pub text_style: RotatedCellStyle,
    /// Cell-level 4-sided border declarations (`BorderOriginLevel::Cell`).
    pub borders: FourSideBorderSpec,
    /// Optional diagonal / center-line border specification.
    pub diagonal: Option<DiagonalClipSpec>,
    // Accessibility & semantic hints
    pub is_header: bool,
    pub explicit_scope: Option<HeaderScope>,
    pub explicit_id: Option<String>,
    pub explicit_headers: Vec<String>,
    pub has_shaded_bg: bool,
    pub is_footer_summary: bool,
    pub formula: Option<String>,
}

impl TableCellConstraint {
    /// Construct a standard 1×1 body cell with sensible defaults.
    pub fn simple(cell_index: usize, row: usize, col: usize, text: impl Into<String>) -> Self {
        let default_border = FourSideBorderSpec::uniform(
            CollapseBorderStyle::Solid,
            HwpUnit::from_pt(0.5),
            ColorRef::BLACK,
        );
        Self {
            cell_index,
            row,
            col,
            row_span: 1,
            col_span: 1,
            text: text.into(),
            min_width_px: None,
            preferred_width_px: None,
            max_width_px: None,
            span_soft_weight: 1.0,
            min_height_px: 0.0,
            text_style: RotatedCellStyle::default(),
            borders: default_border,
            diagonal: None,
            is_header: false,
            explicit_scope: None,
            explicit_id: None,
            explicit_headers: Vec::new(),
            has_shaded_bg: false,
            is_footer_summary: false,
            formula: None,
        }
    }

    /// Construct a header cell with bold styling, shaded flag, and optional span/scope.
    pub fn header(
        cell_index: usize,
        row: usize,
        col: usize,
        row_span: usize,
        col_span: usize,
        text: impl Into<String>,
        scope: Option<HeaderScope>,
    ) -> Self {
        let mut cell = Self::simple(cell_index, row, col, text);
        cell.row_span = row_span.max(1);
        cell.col_span = col_span.max(1);
        cell.is_header = true;
        cell.explicit_scope = scope;
        cell.text_style.bold = true;
        cell.text_style.horz_align = HorzAlign::Center;
        cell.has_shaded_bg = true;
        cell
    }

    /// Attach a [`CellWritingMode`] (e.g., `Rotate90Cw`, `Rotate270Cw`, `VerticalRlTb`, `Skewed`).
    pub fn with_writing_mode(mut self, mode: CellWritingMode) -> Self {
        self.text_style.writing_mode = mode;
        self
    }

    /// Set `(row_span, col_span)` clamped to `>= 1`.
    pub fn with_span(mut self, row_span: usize, col_span: usize) -> Self {
        self.row_span = row_span.max(1);
        self.col_span = col_span.max(1);
        self
    }

    /// Set explicit width constraint bounds `(min_px, preferred_px, max_px)`.
    pub fn with_width_bounds(
        mut self,
        min_px: Option<f64>,
        preferred_px: Option<f64>,
        max_px: Option<f64>,
    ) -> Self {
        self.min_width_px = min_px;
        self.preferred_width_px = preferred_px;
        self.max_width_px = max_px;
        self
    }

    /// Set cell-level four-sided border declaration.
    pub fn with_borders(mut self, borders: FourSideBorderSpec) -> Self {
        self.borders = borders;
        self
    }

    /// Set cell-level diagonal border specification.
    pub fn with_diagonal(mut self, diagonal: DiagonalClipSpec) -> Self {
        self.diagonal = Some(diagonal);
        self
    }
}

/// Optional row-level minimum/exact height and row-level border declarations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableRowConstraint {
    pub row_index: usize,
    pub min_height_px: f64,
    pub exact_height_px: Option<f64>,
    pub borders: Option<FourSideBorderSpec>,
}

/// Complete declarative table specification fed into [`TableGridSolverPro::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableConstraintSpec {
    pub table_id: String,
    pub caption: Option<String>,
    pub summary: Option<String>,
    pub row_count: usize,
    pub col_count: usize,
    /// Per-column track sizing specifications (`len == col_count`).
    pub col_tracks: Vec<ColTrackSpec>,
    /// Optional per-column intrinsic overrides (`len <= col_count`; auto-derived from cells if empty).
    pub col_intrinsics: Vec<ColumnIntrinsicBounds>,
    /// Optional explicit extra span constraints in addition to those derived from `cells`.
    pub extra_span_constraints: Vec<SpanWidthConstraint>,
    /// All cells in the table.
    pub cells: Vec<TableCellConstraint>,
    /// Optional row-level height & border declarations.
    pub row_constraints: Vec<TableRowConstraint>,
    /// Optional row-group border declarations (`BorderOriginLevel::RowGroup`).
    pub row_group_borders: Vec<GroupBorderSpec>,
    /// Optional column border declarations (`BorderOriginLevel::Column`).
    pub col_borders: Vec<(usize, FourSideBorderSpec)>,
    /// Optional column-group border declarations (`BorderOriginLevel::ColumnGroup`).
    pub col_group_borders: Vec<GroupBorderSpec>,
    /// Optional table-level frame border declarations (`BorderOriginLevel::Table`).
    pub table_borders: Option<FourSideBorderSpec>,
    /// Explicit header row count (`0` enables automatic inference in accessibility engine).
    pub declared_header_rows: usize,
    /// Explicit header column count (`0` enables automatic inference in accessibility engine).
    pub declared_header_cols: usize,
    /// Available horizontal container width budget in `px`.
    pub container_width_px: f64,
    /// Hancom cell spacing half-gutter in `px`.
    pub cell_spacing_px: f64,
    /// Nesting depth of this table inside enclosing tables (`0` = top-level).
    pub nested_depth: usize,
    /// Right-to-left table reading direction (`false` = LTR, `true` = RTL).
    pub rtl: bool,
    /// True if body rows carry alternating zebra shading.
    pub has_zebra_striping: bool,
}

impl TableConstraintSpec {
    /// Construct an empty specification with `Auto` column tracks.
    pub fn new(
        table_id: impl Into<String>,
        row_count: usize,
        col_count: usize,
        container_width_px: f64,
    ) -> Self {
        Self {
            table_id: table_id.into(),
            caption: None,
            summary: None,
            row_count,
            col_count,
            col_tracks: vec![ColTrackSpec::Auto; col_count],
            col_intrinsics: Vec::new(),
            extra_span_constraints: Vec::new(),
            cells: Vec::new(),
            row_constraints: Vec::new(),
            row_group_borders: Vec::new(),
            col_borders: Vec::new(),
            col_group_borders: Vec::new(),
            table_borders: None,
            declared_header_rows: 0,
            declared_header_cols: 0,
            container_width_px,
            cell_spacing_px: 0.0,
            nested_depth: 0,
            rtl: false,
            has_zebra_striping: false,
        }
    }

    /// Convert a legacy model [`Table`] into a [`TableConstraintSpec`].
    pub fn from_table(table: &Table, container_width_px: f64) -> Self {
        let rows = table.row_count.max(table.rows.len() as u16) as usize;
        let cols = table.col_count.max(1) as usize;
        let mut spec = Self::new(format!("tbl{}", table.id), rows, cols, container_width_px);
        spec.cell_spacing_px = hwp_unit_to_px(table.cell_spacing).max(0.0);

        let mut col_fixed: Vec<Option<f64>> = vec![None; cols];
        let mut cell_idx = 0usize;
        for (r_idx, row) in table.rows.iter().enumerate() {
            for cell in &row.cells {
                let c_row = (cell.row as usize).min(rows.saturating_sub(1));
                let c_col = (cell.col as usize).min(cols.saturating_sub(1));
                let r_span = (cell.row_span.max(1) as usize).min(rows.saturating_sub(c_row).max(1));
                let c_span = (cell.col_span.max(1) as usize).min(cols.saturating_sub(c_col).max(1));
                let w_px = hwp_unit_to_px(cell.width).max(0.0);
                let h_px = hwp_unit_to_px(cell.height).max(0.0);
                if c_span == 1 && w_px > MOD_EPS {
                    col_fixed[c_col] = Some(col_fixed[c_col].map_or(w_px, |p| p.max(w_px)));
                }
                let mut tc = TableCellConstraint::simple(cell_idx, c_row, c_col, cell.plain_text());
                tc.row_span = r_span;
                tc.col_span = c_span;
                tc.min_height_px = h_px;
                tc.text_style.vert_align = VertAlign::from(cell.vertical_align);
                tc.text_style.padding = CellPadding::from_hwp_margins(cell.margin);
                tc.is_header = cell.is_header;
                tc.formula = cell.formula.clone();
                if c_span > 1 && w_px > MOD_EPS {
                    tc.min_width_px = Some(w_px);
                    tc.preferred_width_px = Some(w_px);
                }
                if r_idx == 0 && cell.is_header {
                    spec.declared_header_rows = spec.declared_header_rows.max(c_row + r_span);
                }
                spec.cells.push(tc);
                cell_idx += 1;
            }
        }

        spec.col_tracks = col_fixed
            .into_iter()
            .map(|opt| opt.map_or(ColTrackSpec::Auto, ColTrackSpec::Fixed))
            .collect();
        spec
    }

    /// Convert a lossless [`RichTable`] (preserving cell rotations, vertical text direction,
    /// and cell diagonals) into a [`TableConstraintSpec`].
    pub fn from_rich_table(table: &RichTable, container_width_px: f64) -> Self {
        let rows = table.row_count.max(table.rows.len() as u16) as usize;
        let cols = table.col_count.max(1) as usize;
        let mut spec = Self::new(format!("rtbl{}", table.id), rows, cols, container_width_px);
        spec.cell_spacing_px = hwp_unit_to_px(table.cell_spacing).max(0.0);

        let mut col_fixed: Vec<Option<f64>> = vec![None; cols];
        let mut cell_idx = 0usize;
        for row in &table.rows {
            for rcell in row {
                let cell = &rcell.cell;
                let c_row = (cell.row as usize).min(rows.saturating_sub(1));
                let c_col = (cell.col as usize).min(cols.saturating_sub(1));
                let r_span = (cell.row_span.max(1) as usize).min(rows.saturating_sub(c_row).max(1));
                let c_span = (cell.col_span.max(1) as usize).min(cols.saturating_sub(c_col).max(1));
                let w_px = hwp_unit_to_px(cell.width).max(0.0);
                let h_px = hwp_unit_to_px(cell.height).max(0.0);
                if c_span == 1 && w_px > MOD_EPS {
                    col_fixed[c_col] = Some(col_fixed[c_col].map_or(w_px, |p| p.max(w_px)));
                }

                let rot = CellRotation::from_degrees(rcell.rotation_deg);
                let wmode = CellWritingMode::from_model(rot, rcell.text_direction);
                let vlatin = match rcell.text_direction {
                    VerticalTextMode::VerticalUprightLatin => VerticalLatinMode::Upright,
                    VerticalTextMode::VerticalRotateLatin => VerticalLatinMode::Rotate90Cw,
                    VerticalTextMode::Horizontal => VerticalLatinMode::default(),
                };

                let mut tc = TableCellConstraint::simple(cell_idx, c_row, c_col, cell.plain_text());
                tc.row_span = r_span;
                tc.col_span = c_span;
                tc.min_height_px = h_px;
                tc.text_style.writing_mode = wmode;
                tc.text_style.vertical_latin_mode = vlatin;
                tc.text_style.vert_align = VertAlign::from(cell.vertical_align);
                tc.text_style.padding = CellPadding::from_hwp_margins(cell.margin);
                tc.is_header = cell.is_header;
                tc.formula = cell.formula.clone();

                if let Some(diag_edge) = rcell.diagonal_edge
                    && (rcell.diagonal_slash.is_active() || rcell.diagonal_backslash.is_active())
                {
                    tc.diagonal = Some(DiagonalClipSpec {
                        cell_index: cell_idx,
                        slash: rcell.diagonal_slash,
                        backslash: rcell.diagonal_backslash,
                        center_line: CenterLineKind::None,
                        edge: diag_edge,
                        extra_inset_px: 0.0,
                        emit_clip_commands: true,
                    });
                }

                if c_span > 1 && w_px > MOD_EPS {
                    tc.min_width_px = Some(w_px);
                    tc.preferred_width_px = Some(w_px);
                }
                if cell.is_header && c_row == 0 {
                    spec.declared_header_rows = spec.declared_header_rows.max(c_row + r_span);
                }
                spec.cells.push(tc);
                cell_idx += 1;
            }
        }

        spec.col_tracks = col_fixed
            .into_iter()
            .map(|opt| opt.map_or(ColTrackSpec::Auto, ColTrackSpec::Fixed))
            .collect();
        spec
    }

    /// Construct a [`TableConstraintSpec`] directly from an already-normalized [`TableGrid`]
    /// and a slice of per-cell text strings indexed by `GridCellEntry::cell_index`.
    pub fn from_table_grid(
        table_id: impl Into<String>,
        grid: &TableGrid,
        cell_texts: &[String],
        container_width_px: f64,
        cell_spacing_px: f64,
    ) -> Self {
        let mut spec = Self::new(table_id, grid.row_count, grid.col_count, container_width_px);
        spec.cell_spacing_px = cell_spacing_px.max(0.0);

        if grid.unified_col_widths.len() == grid.col_count {
            spec.col_tracks = grid
                .unified_col_widths
                .iter()
                .map(|&w| {
                    if w > MOD_EPS {
                        ColTrackSpec::Fixed(w)
                    } else {
                        ColTrackSpec::Auto
                    }
                })
                .collect();
        }

        for entry in &grid.cells {
            let txt = cell_texts
                .get(entry.cell_index)
                .cloned()
                .unwrap_or_default();
            let mut tc = TableCellConstraint::simple(
                entry.cell_index,
                entry.origin_row,
                entry.origin_col,
                txt,
            );
            tc.row_span = entry.row_span.max(1);
            tc.col_span = entry.col_span.max(1);
            tc.is_header = entry.is_header;
            tc.min_height_px = entry.declared_height.max(0.0);
            tc.text_style.writing_mode =
                CellWritingMode::from_model(entry.rotation, VerticalTextMode::Horizontal);
            tc.text_style.vert_align = VertAlign::from(entry.vertical_align);
            tc.text_style.padding = entry.padding;
            if entry.col_span > 1 && entry.declared_width > MOD_EPS {
                tc.min_width_px = Some(entry.declared_width);
                tc.preferred_width_px = Some(entry.declared_width);
            }
            if let Some(diag_edge) = entry.diagonal_edge
                && (entry.diagonal_slash.is_active() || entry.diagonal_backslash.is_active())
            {
                tc.diagonal = Some(DiagonalClipSpec {
                    cell_index: entry.cell_index,
                    slash: entry.diagonal_slash,
                    backslash: entry.diagonal_backslash,
                    center_line: CenterLineKind::None,
                    edge: diag_edge,
                    extra_inset_px: 0.0,
                    emit_clip_commands: true,
                });
            }
            spec.cells.push(tc);
        }

        spec
    }
}

/// Strategy for distributing `row_span > 1` cell height deficit across spanned rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RowSpanHeightPolicy {
    #[default]
    Proportional,
    LastSpannedRow,
    Equal,
}

/// Unified configuration for [`TableGridSolverPro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridSolverConfig {
    pub cols: ConstrainedColConfig,
    pub border_precedence: ConflictPrecedenceMode,
    pub corner_join_style: CornerJoinStyle,
    pub miter_limit: f64,
    pub row_span_height_policy: RowSpanHeightPolicy,
    pub default_min_row_height_px: f64,
    pub a11y: A11yLinearizerConfig,
}

impl Default for GridSolverConfig {
    fn default() -> Self {
        Self {
            cols: ConstrainedColConfig::default(),
            border_precedence: ConflictPrecedenceMode::StrictSixTier,
            corner_join_style: CornerJoinStyle::Miter,
            miter_limit: 4.0,
            row_span_height_policy: RowSpanHeightPolicy::Proportional,
            default_min_row_height_px: 18.0,
            a11y: A11yLinearizerConfig::default(),
        }
    }
}

/// Hard validation error returned by [`TableGridSolverPro::solve`].
#[derive(Debug, Clone, PartialEq)]
pub enum GridSolverError {
    ZeroColumns,
    ZeroRows,
    InvalidContainerWidth {
        width: f64,
    },
    TrackCountMismatch {
        expected: usize,
        actual: usize,
    },
    CellOutOfBounds {
        cell_index: usize,
        row: usize,
        col: usize,
    },
}

impl fmt::Display for GridSolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroColumns => write!(f, "table must have at least 1 column"),
            Self::ZeroRows => write!(f, "table must have at least 1 row"),
            Self::InvalidContainerWidth { width } => {
                write!(
                    f,
                    "container_width_px must be finite and positive, got {width}"
                )
            }
            Self::TrackCountMismatch { expected, actual } => {
                write!(f, "expected {expected} column tracks, got {actual}")
            }
            Self::CellOutOfBounds {
                cell_index,
                row,
                col,
            } => write!(
                f,
                "cell #{cell_index} at ({row}, {col}) is out of grid bounds"
            ),
        }
    }
}

impl std::error::Error for GridSolverError {}

/// Structured non-fatal diagnostic produced during table grid solving.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GridSolverDiagnostic {
    HorizontalOverflow {
        overflow_px: f64,
    },
    ColumnRescuedFromCollapse {
        col_index: usize,
    },
    SpanConstraintViolated {
        span_id: usize,
        violated_by_px: f64,
    },
    BorderHiddenSuppressed {
        count: usize,
    },
    RotatedCellOverflow {
        cell_index: usize,
        overflow_inline_px: f64,
        overflow_block_px: f64,
    },
    A11yHeaderCycleBroken {
        count: usize,
    },
    LayoutTableDetected {
        confidence: f64,
    },
}

/// Solved geometry & rotated layout for a single cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolvedCellGeometry {
    pub cell_index: usize,
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    pub outer_rect_px: RectPx,
    pub outer_x_hwp: HwpUnit,
    pub outer_y_hwp: HwpUnit,
    pub outer_width_hwp: HwpUnit,
    pub outer_height_hwp: HwpUnit,
    pub rotated_layout: RotatedCellLayout,
    pub text_style: RotatedCellStyle,
}

/// Aggregated telemetry across all four sub-engines of [`TableGridSolverPro`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridSolverStats {
    pub row_count: usize,
    pub col_count: usize,
    pub cell_count: usize,
    pub exact_hwp_width_preserved: bool,
    pub active_set_iterations: usize,
    pub dykstra_iterations: usize,
    pub border_stats: BorderMatrixStats,
    pub rotated_cell_count: usize,
    pub a11y_header_count: usize,
    pub a11y_is_layout_table: bool,
    pub a11y_confidence: f64,
}

/// Complete orchestrated output of [`TableGridSolverPro::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GridSolverResult {
    pub table_id: String,
    pub col_solution: ConstrainedColResult,
    pub row_heights_px: Vec<f64>,
    pub row_heights_hwp: Vec<HwpUnit>,
    pub row_ys_px: Vec<f64>,
    pub row_ys_hwp: Vec<HwpUnit>,
    pub total_width_px: f64,
    pub total_height_px: f64,
    pub total_width_hwp: HwpUnit,
    pub total_height_hwp: HwpUnit,
    pub cells: Vec<SolvedCellGeometry>,
    pub border_matrix: BorderCollapseMatrix,
    pub a11y: A11yLinearizationResult,
    pub a11y_input: A11yTableInput,
    pub diagnostics: Vec<GridSolverDiagnostic>,
    pub stats: GridSolverStats,
}

impl GridSolverResult {
    /// Emit complete Paint IR v2 commands for this solved table (rotated/normal cell text
    /// + collapsed border strokes + 4-way corner miter polygons + clipped diagonals).
    pub fn emit_paint_commands(&self, origin_x: f64, origin_y: f64) -> Vec<PaintCommand> {
        let mut cmds = Vec::new();
        for cell in &self.cells {
            let text_cmds = emit_rotated_cell_paint_commands(
                &cell.rotated_layout,
                &cell.text_style,
                origin_x,
                origin_y,
            );
            cmds.extend(text_cmds);
        }
        cmds.extend(self.border_matrix.emit_paint_commands(origin_x, origin_y));
        cmds
    }

    /// Export solved table as RFC 4180 CSV.
    pub fn export_csv(&self, span_mode: CsvSpanMode) -> String {
        export_table_csv(&self.a11y_input, span_mode)
    }

    /// Export solved table as GFM Markdown.
    pub fn export_markdown(&self) -> String {
        export_table_markdown(&self.a11y_input, &self.a11y.scope_graph)
    }

    /// Export solved table as WCAG 2.1 / WAI-ARIA HTML5.
    pub fn export_html_aria(&self) -> String {
        export_table_html_aria(&self.a11y_input, &self.a11y)
    }

    /// Lookup a solved cell by its origin `(row, col)`.
    pub fn cell_at(&self, row: usize, col: usize) -> Option<&SolvedCellGeometry> {
        self.cells.iter().find(|c| c.row == row && c.col == col)
    }
}

/// High-level unified orchestrator coordinating constrained column optimization,
/// rotated-cell intrinsic height & text layout, exact 6-tier border collapse & 4-way
/// corner mitering, and WCAG 2.1 / PDF-UA accessible table linearization.
#[derive(Debug, Clone, Default)]
pub struct TableGridSolverPro {
    config: GridSolverConfig,
}

impl TableGridSolverPro {
    /// Create a new [`TableGridSolverPro`] with custom [`GridSolverConfig`].
    pub fn new(config: GridSolverConfig) -> Self {
        Self { config }
    }

    /// Read current solver configuration.
    pub const fn config(&self) -> &GridSolverConfig {
        &self.config
    }

    /// Mutably borrow solver configuration.
    pub fn config_mut(&mut self) -> &mut GridSolverConfig {
        &mut self.config
    }

    /// Execute the full 4-phase table grid solve pipeline on `spec`.
    pub fn solve(&self, spec: &TableConstraintSpec) -> Result<GridSolverResult, GridSolverError> {
        if spec.col_count == 0 {
            return Err(GridSolverError::ZeroColumns);
        }
        if spec.row_count == 0 {
            return Err(GridSolverError::ZeroRows);
        }
        if !spec.container_width_px.is_finite() || spec.container_width_px <= MOD_EPS {
            return Err(GridSolverError::InvalidContainerWidth {
                width: spec.container_width_px,
            });
        }
        if spec.col_tracks.len() != spec.col_count {
            return Err(GridSolverError::TrackCountMismatch {
                expected: spec.col_count,
                actual: spec.col_tracks.len(),
            });
        }
        for cell in &spec.cells {
            if cell.row >= spec.row_count || cell.col >= spec.col_count {
                return Err(GridSolverError::CellOutOfBounds {
                    cell_index: cell.cell_index,
                    row: cell.row,
                    col: cell.col,
                });
            }
        }

        let mut diagnostics = Vec::new();
        let cs = spec.cell_spacing_px.max(0.0);

        // ── Phase 1: Derive per-column intrinsics & multi-span constraints, then solve columns ──
        let (intrinsics, spans) = derive_column_constraints(spec);
        let mut col_cfg = self.config.cols;
        col_cfg.container_width_px = spec.container_width_px;
        col_cfg.cell_spacing_px = cs;

        let col_input = ColumnSolveInput {
            tracks: spec.col_tracks.clone(),
            intrinsics,
            spans,
            config: col_cfg,
        };
        let col_solution = solve_constrained_columns(&col_input);

        if col_solution.overflow_px > MOD_EPS {
            diagnostics.push(GridSolverDiagnostic::HorizontalOverflow {
                overflow_px: col_solution.overflow_px,
            });
        }
        for &c in &col_solution.rescued_columns {
            diagnostics.push(GridSolverDiagnostic::ColumnRescuedFromCollapse { col_index: c });
        }
        for sp in &col_solution.span_reports {
            if sp.violated_by_px > 1e-3 {
                diagnostics.push(GridSolverDiagnostic::SpanConstraintViolated {
                    span_id: sp.id,
                    violated_by_px: sp.violated_by_px,
                });
            }
        }

        // ── Phase 2: Two-pass row-height solve driven by rotated & normal cell intrinsic heights ──
        let (row_heights_px, row_ys_px, row_heights_hwp, row_ys_hwp) =
            solve_row_heights_with_rotated(
                spec,
                &col_solution.col_widths_px,
                cs,
                self.config.default_min_row_height_px,
                self.config.row_span_height_policy,
            );

        let total_height_px =
            row_heights_px.iter().sum::<f64>() + 2.0 * cs * (spec.row_count as f64);
        let total_height_hwp = HwpUnit::new(
            row_heights_hwp
                .iter()
                .map(|h| h.raw())
                .sum::<i32>()
                .saturating_add(
                    HwpUnit::from_px(cs)
                        .raw()
                        .saturating_mul(2)
                        .saturating_mul(spec.row_count as i32),
                ),
        );

        // Layout every cell inside its solved outer rectangle (handling 90°/270°/VerticalRlTb/Skewed).
        let mut solved_cells = Vec::with_capacity(spec.cells.len());
        let mut rotated_cell_count = 0usize;
        for cell in &spec.cells {
            let r0 = cell.row;
            let c0 = cell.col;
            let r1 = r0.saturating_add(cell.row_span.max(1)).min(spec.row_count);
            let c1 = c0.saturating_add(cell.col_span.max(1)).min(spec.col_count);
            let w_px = spanned_width_px(&col_solution.col_widths_px, c0, c1 - c0, cs);
            let h_px = spanned_extent_px(&row_heights_px, r0, r1 - r0, cs);
            let outer_rect_px = RectPx {
                x: col_solution.col_xs_px[c0],
                y: row_ys_px[r0],
                width: w_px,
                height: h_px,
            };

            let rot_in = RotatedCellInput {
                cell_index: cell.cell_index,
                text: cell.text.clone(),
                style: cell.text_style.clone(),
            };
            let rotated_layout = layout_rotated_cell(&rot_in, outer_rect_px);
            if !matches!(
                cell.text_style.writing_mode,
                CellWritingMode::HorizontalLrTb
            ) {
                rotated_cell_count += 1;
            }
            if !rotated_layout.metrics.fits_without_overflow {
                diagnostics.push(GridSolverDiagnostic::RotatedCellOverflow {
                    cell_index: cell.cell_index,
                    overflow_inline_px: rotated_layout.metrics.overflow_inline_px,
                    overflow_block_px: rotated_layout.metrics.overflow_block_px,
                });
            }

            let outer_x_hwp = col_solution
                .hwp_widths
                .col_xs_hwp
                .get(c0)
                .copied()
                .unwrap_or(HwpUnit::ZERO);
            let outer_y_hwp = row_ys_hwp.get(r0).copied().unwrap_or(HwpUnit::ZERO);
            let outer_width_hwp = spanned_hwp_extent(
                &col_solution.hwp_widths.col_widths_hwp,
                c0,
                c1 - c0,
                col_solution.hwp_widths.cell_spacing_hwp,
            );
            let outer_height_hwp =
                spanned_hwp_extent(&row_heights_hwp, r0, r1 - r0, HwpUnit::from_px(cs));

            solved_cells.push(SolvedCellGeometry {
                cell_index: cell.cell_index,
                row: r0,
                col: c0,
                row_span: r1 - r0,
                col_span: c1 - c0,
                outer_rect_px,
                outer_x_hwp,
                outer_y_hwp,
                outer_width_hwp,
                outer_height_hwp,
                rotated_layout,
                text_style: cell.text_style.clone(),
            });
        }

        // ── Phase 3: Exact 6-tier Border-Collapse Matrix, 4-Way Corner Miters & Clipped Diagonals ──
        let col_lines_x = build_grid_lines(&col_solution.col_widths_px, cs);
        let row_lines_y = build_grid_lines(&row_heights_px, cs);
        let border_cells: Vec<BorderCellSpec> = spec
            .cells
            .iter()
            .map(|c| BorderCellSpec {
                cell_index: c.cell_index,
                row: c.row,
                col: c.col,
                row_span: c.row_span.max(1),
                col_span: c.col_span.max(1),
                borders: c.borders,
                diagonal: c.diagonal,
            })
            .collect();
        let row_borders: Vec<(usize, FourSideBorderSpec)> = spec
            .row_constraints
            .iter()
            .filter_map(|rc| rc.borders.map(|b| (rc.row_index, b)))
            .collect();

        let border_input = BorderCollapseInput {
            row_count: spec.row_count,
            col_count: spec.col_count,
            col_lines_x,
            row_lines_y,
            cells: border_cells,
            row_borders,
            row_group_borders: spec.row_group_borders.clone(),
            col_borders: spec.col_borders.clone(),
            col_group_borders: spec.col_group_borders.clone(),
            table_borders: spec.table_borders,
            precedence_mode: self.config.border_precedence,
            corner_join_style: self.config.corner_join_style,
            miter_limit: self.config.miter_limit,
            rtl: spec.rtl,
        };
        let border_matrix = solve_border_collapse_matrix(&border_input);
        if border_matrix.stats.hidden_suppressed_edges > 0 {
            diagnostics.push(GridSolverDiagnostic::BorderHiddenSuppressed {
                count: border_matrix.stats.hidden_suppressed_edges,
            });
        }

        // ── Phase 4: WCAG 2.1 / PDF-UA / Screen-Reader Accessible Table Linearization ──
        let total_possible_edges = (border_matrix.stats.total_horizontal_edges
            + border_matrix.stats.total_vertical_edges)
            .saturating_sub(border_matrix.stats.internal_merged_edges)
            .max(1);
        let border_coverage =
            (border_matrix.stats.visible_edges as f64) / (total_possible_edges as f64);

        let a11y_cells: Vec<A11yCellInput> = spec
            .cells
            .iter()
            .map(|c| {
                let has_any_border = [
                    EdgeSide::Top,
                    EdgeSide::Right,
                    EdgeSide::Bottom,
                    EdgeSide::Left,
                ]
                .iter()
                .any(|&s| {
                    c.borders
                        .side(s)
                        .is_some_and(|(st, w, _)| st.is_visible() && w.raw() > 0)
                });
                A11yCellInput {
                    cell_index: c.cell_index,
                    row: c.row,
                    col: c.col,
                    row_span: c.row_span.max(1),
                    col_span: c.col_span.max(1),
                    text: c.text.clone(),
                    explicit_is_header: c.is_header,
                    explicit_scope: c.explicit_scope,
                    explicit_id: c.explicit_id.clone(),
                    explicit_headers: c.explicit_headers.clone(),
                    is_bold: c.text_style.bold,
                    has_shaded_bg: c.has_shaded_bg,
                    has_borders: has_any_border,
                    is_footer_summary: c.is_footer_summary,
                    formula: c.formula.clone(),
                    numeric_value: parse_numeric_value(&c.text),
                }
            })
            .collect();

        let a11y_input = A11yTableInput {
            table_id: spec.table_id.clone(),
            caption: spec.caption.clone(),
            summary: spec.summary.clone(),
            row_count: spec.row_count,
            col_count: spec.col_count,
            declared_header_rows: spec.declared_header_rows,
            declared_header_cols: spec.declared_header_cols,
            cells: a11y_cells,
            nested_depth: spec.nested_depth,
            has_zebra_striping: spec.has_zebra_striping,
            border_coverage_ratio: border_coverage,
        };
        let a11y = linearize_table_a11y(&a11y_input, &self.config.a11y);

        if a11y.scope_graph.cycles_broken > 0 {
            diagnostics.push(GridSolverDiagnostic::A11yHeaderCycleBroken {
                count: a11y.scope_graph.cycles_broken,
            });
        }
        if a11y.assessment.is_layout_table {
            diagnostics.push(GridSolverDiagnostic::LayoutTableDetected {
                confidence: a11y.assessment.confidence,
            });
        }

        let stats = GridSolverStats {
            row_count: spec.row_count,
            col_count: spec.col_count,
            cell_count: solved_cells.len(),
            exact_hwp_width_preserved: col_solution.hwp_widths.exact_sum_preserved,
            active_set_iterations: col_solution.kkt.active_set_iterations,
            dykstra_iterations: col_solution.kkt.dykstra_iterations,
            border_stats: border_matrix.stats,
            rotated_cell_count,
            a11y_header_count: a11y.scope_graph.headers.len(),
            a11y_is_layout_table: a11y.assessment.is_layout_table,
            a11y_confidence: a11y.assessment.confidence,
        };

        let total_width_px = col_solution.total_width_px;
        let total_width_hwp = col_solution.hwp_widths.total_table_width_hwp;

        Ok(GridSolverResult {
            table_id: spec.table_id.clone(),
            col_solution,
            row_heights_px,
            row_heights_hwp,
            row_ys_px,
            row_ys_hwp,
            total_width_px,
            total_height_px,
            total_width_hwp,
            total_height_hwp,
            cells: solved_cells,
            border_matrix,
            a11y,
            a11y_input,
            diagnostics,
            stats,
        })
    }

    /// Convenience helper to run only Phase 1 (constrained column-width optimization).
    pub fn solve_columns_only(&self, input: &ColumnSolveInput) -> ConstrainedColResult {
        solve_constrained_columns(input)
    }

    /// Convenience helper to run only Phase 3 (border-collapse conflict matrix & corner miters).
    pub fn solve_borders_only(&self, input: &BorderCollapseInput) -> BorderCollapseMatrix {
        solve_border_collapse_matrix(input)
    }

    /// Convenience helper to run only Phase 4 (accessible table linearization & scope graph).
    pub fn linearize_only(&self, input: &A11yTableInput) -> A11yLinearizationResult {
        linearize_table_a11y(input, &self.config.a11y)
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Internal Phase Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn derive_column_constraints(
    spec: &TableConstraintSpec,
) -> (Vec<ColumnIntrinsicBounds>, Vec<SpanWidthConstraint>) {
    let ncols = spec.col_count;
    let mut intrinsics = if spec.col_intrinsics.len() == ncols {
        spec.col_intrinsics.clone()
    } else {
        let mut base = vec![ColumnIntrinsicBounds::default(); ncols];
        for (i, intr) in spec.col_intrinsics.iter().take(ncols).enumerate() {
            base[i] = *intr;
        }
        base
    };

    let mut spans = spec.extra_span_constraints.clone();

    for cell in &spec.cells {
        let c0 = cell.col.min(ncols.saturating_sub(1));
        let c_span = cell.col_span.max(1).min(ncols - c0);
        let pad_h = cell.text_style.padding.horiz();

        // Estimate cell intrinsic horizontal demand (accounting for rotated vs horizontal modes).
        let (cell_min_w, cell_max_w) = if cell.text_style.writing_mode.is_transposed_axes() {
            let lh = cell.text_style.line_height_px();
            let para_cnt = cell.text.split('\n').count().max(1) as f64;
            let req = para_cnt * lh + pad_h;
            (req, req)
        } else {
            let single_line = cell
                .text
                .split('\n')
                .map(|line| measure_text_inline_px(line, &cell.text_style))
                .fold(0.0_f64, f64::max);
            let longest_word = cell
                .text
                .split_whitespace()
                .map(|w| measure_text_inline_px(w, &cell.text_style))
                .fold(0.0_f64, f64::max);
            (longest_word + pad_h, single_line + pad_h)
        };

        let eff_min = cell.min_width_px.unwrap_or(cell_min_w).max(0.0);
        let eff_pref = cell.preferred_width_px.unwrap_or(cell_max_w).max(eff_min);

        if c_span == 1 {
            intrinsics[c0].min_content_px = intrinsics[c0].min_content_px.max(eff_min);
            intrinsics[c0].max_content_px = intrinsics[c0].max_content_px.max(eff_pref);
            if let Some(mx) = cell.max_width_px {
                intrinsics[c0].hard_max_px =
                    Some(intrinsics[c0].hard_max_px.map_or(mx, |prev| prev.min(mx)));
            }
        } else {
            let mut sc = SpanWidthConstraint::new(cell.cell_index, c0, c_span, eff_min, eff_pref)
                .with_soft_weight(cell.span_soft_weight);
            if let Some(mx) = cell.max_width_px {
                sc = sc.with_max_span(mx);
            }
            spans.push(sc);
        }
    }

    (intrinsics, spans)
}

fn solve_row_heights_with_rotated(
    spec: &TableConstraintSpec,
    col_widths_px: &[f64],
    cell_spacing_px: f64,
    default_min_row_h: f64,
    policy: RowSpanHeightPolicy,
) -> (Vec<f64>, Vec<f64>, Vec<HwpUnit>, Vec<HwpUnit>) {
    let nrows = spec.row_count;
    let ncols = spec.col_count;
    let cs = cell_spacing_px.max(0.0);
    let mut heights = vec![default_min_row_h.max(1.0); nrows];
    let mut locked_exact = vec![false; nrows];

    for rc in &spec.row_constraints {
        if rc.row_index < nrows {
            if let Some(exact) = rc.exact_height_px {
                heights[rc.row_index] = exact.max(1.0);
                locked_exact[rc.row_index] = true;
            } else {
                heights[rc.row_index] = heights[rc.row_index].max(rc.min_height_px);
            }
        }
    }

    // Pass 1: Single-row cells (`row_span == 1`), computing exact rotated/horizontal intrinsic height.
    let mut multi_row_demands: Vec<(usize, usize, f64)> = Vec::new();
    for cell in &spec.cells {
        let r0 = cell.row.min(nrows.saturating_sub(1));
        let c0 = cell.col.min(ncols.saturating_sub(1));
        let r_span = cell.row_span.max(1).min(nrows - r0);
        let c_span = cell.col_span.max(1).min(ncols - c0);

        let assigned_w = spanned_width_px(col_widths_px, c0, c_span, cs);
        let rot_in = RotatedCellInput {
            cell_index: cell.cell_index,
            text: cell.text.clone(),
            style: cell.text_style.clone(),
        };
        let metrics = compute_min_intrinsic_height_for_width(&rot_in, assigned_w);
        let demand_h = metrics.min_intrinsic_height_px.max(cell.min_height_px);

        if r_span == 1 {
            if !locked_exact[r0] {
                heights[r0] = heights[r0].max(demand_h);
            }
        } else {
            multi_row_demands.push((r0, r0 + r_span, demand_h));
        }
    }

    // Pass 2: Distribute `row_span > 1` height deficits in ascending span length order.
    multi_row_demands.sort_by_key(|&(r0, r1, _)| (r1 - r0, r0));
    for (r0, r1, demand_h) in multi_row_demands {
        let cur_span = spanned_extent_px(&heights, r0, r1 - r0, cs);
        let deficit = demand_h - cur_span;
        if deficit <= MOD_EPS {
            continue;
        }
        let unlocked: Vec<usize> = (r0..r1).filter(|&r| !locked_exact[r]).collect();
        let targets: Vec<usize> = if unlocked.is_empty() {
            (r0..r1).collect()
        } else {
            unlocked
        };
        match policy {
            RowSpanHeightPolicy::LastSpannedRow => {
                if let Some(&last_r) = targets.last() {
                    heights[last_r] += deficit;
                }
            }
            RowSpanHeightPolicy::Equal => {
                let share = deficit / (targets.len() as f64);
                for r in targets {
                    heights[r] += share;
                }
            }
            RowSpanHeightPolicy::Proportional => {
                let sum_h: f64 = targets.iter().map(|&r| heights[r]).sum();
                if sum_h > MOD_EPS {
                    for r in targets {
                        heights[r] += deficit * (heights[r] / sum_h);
                    }
                } else {
                    let share = deficit / (targets.len() as f64);
                    for r in targets {
                        heights[r] += share;
                    }
                }
            }
        }
    }

    // Compute Y positions and exact-sum integer HWPUNIT row heights.
    let mut row_ys_px = Vec::with_capacity(nrows);
    let mut cursor_y = cs;
    for &h in &heights {
        row_ys_px.push(cursor_y);
        cursor_y += h + 2.0 * cs;
    }

    let total_h_px = heights.iter().sum::<f64>() + 2.0 * cs * (nrows as f64);
    let rounded_rows = round_widths_to_hwp_units(
        &heights,
        cs,
        total_h_px,
        RoundingStrategy::LargestRemainder,
        &[],
        false,
    );

    (
        heights,
        row_ys_px,
        rounded_rows.col_widths_hwp,
        rounded_rows.col_xs_hwp,
    )
}

fn spanned_extent_px(sizes: &[f64], start: usize, span: usize, cs: f64) -> f64 {
    if start >= sizes.len() {
        return 0.0;
    }
    let end = start.saturating_add(span.max(1)).min(sizes.len());
    let sum: f64 = sizes[start..end].iter().sum();
    let gaps = end.saturating_sub(start).saturating_sub(1);
    sum + (gaps as f64) * 2.0 * cs.max(0.0)
}

fn spanned_hwp_extent(sizes: &[HwpUnit], start: usize, span: usize, cs_hwp: HwpUnit) -> HwpUnit {
    if start >= sizes.len() {
        return HwpUnit::ZERO;
    }
    let end = start.saturating_add(span.max(1)).min(sizes.len());
    let sum: i32 = sizes[start..end].iter().map(|u| u.raw()).sum();
    let gaps = end.saturating_sub(start).saturating_sub(1) as i32;
    HwpUnit::new(sum.saturating_add(gaps.saturating_mul(2).saturating_mul(cs_hwp.raw())))
}

/// Build `(n + 1)` grid boundary coordinates along an axis for border-collapse geometry.
fn build_grid_lines(sizes: &[f64], cs: f64) -> Vec<f64> {
    let mut lines = Vec::with_capacity(sizes.len() + 1);
    let mut cursor = 0.0;
    lines.push(cursor);
    for &s in sizes {
        cursor += s.max(0.0) + 2.0 * cs.max(0.0);
        lines.push(cursor);
    }
    lines
}

//! Rich Table Cell Data-Visualization, Conditional-Formatting Painter, Diagonal Split-Header
//! & 12-Zone Banded Style Resolver (`renderer::table_layout::visual_fx`).
//!
//! Modularized into:
//! - [`data_bars_scales`]: In-cell Data Bars (solid & gradient, automatic/midpoint/fixed zero-axis
//!   split, negative red fill + axis line, `show_value` toggle) + 2-Color & 3-Color Scales with
//!   sRGB/Linear-sRGB/Oklab/Oklch perceptual interpolation and automatic WCAG 2.1 contrast text flip.
//! - [`icon_sets`]: Pure-vector Conditional Formatting Icon Sets painter emitting resolution-
//!   independent Paint IR v2 glyphs for all 10 families (`Arrows3`, `Arrows4`, `Arrows5`,
//!   `TrafficLights3`, `TrafficLightsRimmed`, `Signs3`, `Flags3`, `Stars3`, `Ratings4`,
//!   `HarveyQuarters5`) with Percent/Percentile/Number thresholds, `reverse`, and `icon_only` modes.
//! - [`cell_sparklines`]: Embedded In-Cell Micro-Sparklines (`Line`, `Column`, `WinLoss`) with
//!   high/low/first/last/negative markers, zero-baseline axis, shared-range group scaling across
//!   rows/columns, missing-value policies, and inset-safe padding.
//! - [`diagonal_and_bands`]: Diagonal Split-Cell Multi-Label Geometry (2/3/4-label partitions with
//!   exact convex-polygon insetting & provably non-overlapping label safe-boxes), Office/Hancom
//!   12-Zone Banded Table Style Resolver with strict priority cascade, and Cell Overflow
//!   Red-Triangle / Hancom `+` Markers.

pub mod cell_sparklines;
pub mod data_bars_scales;
pub mod diagonal_and_bands;
pub mod icon_sets;

#[cfg(test)]
mod tests;

pub use cell_sparklines::{
    EmptyCellPolicy, MarkerShape, ResolvedSparkline, SparklineAxisBounds, SparklineBarLayout,
    SparklineGroup, SparklineGroupAxisMode, SparklineGroupMember, SparklineKind,
    SparklineMarkerConfig, SparklinePadding, SparklinePointLayout, SparklinePointRole,
    SparklineSeries, SparklineStyle, compute_series_bounds, compute_sparkline_plot_rect,
    emit_sparkline_commands, layout_sparkline, layout_sparkline_group,
    solve_sparkline_group_bounds,
};
pub use data_bars_scales::{
    ColorInterpolationSpace, ColorScale2Spec, ColorScale3Spec, ColorScaleSpec, ContrastTextPolicy,
    ContrastTextResolution, DataBarAxisGeometry, DataBarAxisMode, DataBarDirection,
    DataBarFillMode, DataBarGeometry, DataBarSpec, OklabColor, OklchColor, ResolvedColorScaleCell,
    ResolvedDataBarCell, ScaleBound, WcagContrastLevel, choose_contrasting_text_color,
    color_ref_with_alpha, composite_over, compute_data_bar_geometry,
    compute_data_bar_geometry_from_fill, compute_data_bar_track_rect, compute_percentile_sorted,
    emit_color_scale_commands, emit_data_bar_commands, evaluate_color_scale_range,
    evaluate_data_bar_range, interpolate_paint_color, interpolate_paint_color_3, linear_to_srgb_u8,
    oklab_to_oklch, oklab_to_paint_color, oklch_to_oklab, paint_color_to_oklab, relative_luminance,
    resolve_scale_bound, sorted_finite_values, srgb_u8_to_linear, wcag_contrast_ratio,
};
pub use diagonal_and_bands::{
    BandedTableStyle, DiagonalDividerLine, DiagonalHeaderSpec, DiagonalLabelRegion,
    DiagonalLabelSpec, DiagonalSplitMode, OverflowMarkerCorner, OverflowMarkerSpec,
    OverflowMarkerStyle, ResolvedBandedCellStyle, SolvedDiagonalHeader, SplitLabelAlign,
    TableBandOptions, TableBandZone, ZoneBorderSet, ZoneBorderSpec, ZoneStylePatch,
    cell_matches_band_zone, compute_overflow_triangle_vertices, convex_polygon_centroid,
    convex_polygon_signed_area, emit_banded_cell_commands, emit_diagonal_header_commands,
    emit_overflow_marker_commands, estimate_split_label_width, horizontal_interval_at_y,
    inset_cw_convex_polygon, max_inscribed_rect_in_convex_polygon, partition_diagonal_cell,
    point_in_cw_convex_polygon, rect_intersection_area, resolve_banded_cell_style,
    resolve_banded_table, solve_diagonal_header,
};
pub use icon_sets::{
    IconAlignment, IconPalette, IconSetFamily, IconSetSpec, IconThreshold, IconThresholdKind,
    IconThresholdOperator, ResolvedIconCell, arrow_angle_deg, classify_icon_tier,
    compute_icon_slot_rect, deg_to_rad, emit_icon_glyph_commands, emit_resolved_icon_cell,
    evaluate_icon_set_range, five_point_star_vertices, icon_family_and_tier_from_cond_format,
};

use crate::document_core::tables_pro::cond_format::{
    CellFormatEval, CellRange, ConditionalFormatReport,
};
use crate::paint::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintColor, PaintCommand, PaintPlane,
    PaintValidationReport, SceneLayerTree, SemanticRole, validate_scene_tree,
};
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Top-level rendering configuration for [`TableVisualFxRenderer`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableVisualFxConfig {
    /// Target page index stamped onto newly created [`SceneLayerTree`] instances.
    pub page_index: usize,
    /// Target page width in CSS px (96 DPI).
    pub page_width_px: f64,
    /// Target page height in CSS px (96 DPI).
    pub page_height_px: f64,
    /// Horizontal offset applied to cell rects when translating table-local coordinates into page space.
    pub origin_x: f64,
    /// Vertical offset applied to cell rects when translating table-local coordinates into page space.
    pub origin_y: f64,
    /// Baseline text color used when computing WCAG contrast flips over color scales / data bars.
    pub default_text_color: PaintColor,
    /// Whether to emit 12-zone border strokes alongside banded cell fills.
    pub emit_banded_borders: bool,
    /// Wrap per-cell data-vis layers (data bars, sparklines, icons) in a tight cell `ClipShape::Rect`.
    pub clip_cells_to_bounds: bool,
    /// Automatically run [`validate_scene_tree`] after rendering a standalone tree.
    pub validate_output: bool,
    /// Base `z_order` assigned to the lowest visual-fx layer group (`bands = base + 0`, ...).
    pub z_order_base: i32,
    /// Optional semantic table identifier attached to emitted [`GroupMetadata`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_id: Option<String>,
}

impl Default for TableVisualFxConfig {
    fn default() -> Self {
        Self {
            page_index: 0,
            page_width_px: 793.70, // A4 portrait at 96 DPI
            page_height_px: 1122.52,
            origin_x: 0.0,
            origin_y: 0.0,
            default_text_color: PaintColor::rgb(17, 24, 39),
            emit_banded_borders: true,
            clip_cells_to_bounds: true,
            validate_output: true,
            z_order_base: 10,
            table_id: None,
        }
    }
}

impl TableVisualFxConfig {
    pub fn for_page(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            page_index,
            page_width_px: width_px.max(0.0),
            page_height_px: height_px.max(0.0),
            ..Self::default()
        }
    }

    pub fn with_origin(mut self, x: f64, y: f64) -> Self {
        self.origin_x = if x.is_finite() { x } else { 0.0 };
        self.origin_y = if y.is_finite() { y } else { 0.0 };
        self
    }

    pub fn with_default_text_color(mut self, color: PaintColor) -> Self {
        self.default_text_color = color;
        self
    }

    pub fn with_clip_cells(mut self, clip: bool) -> Self {
        self.clip_cells_to_bounds = clip;
        self
    }

    pub fn with_banded_borders(mut self, emit: bool) -> Self {
        self.emit_banded_borders = emit;
        self
    }

    pub fn with_table_id(mut self, id: impl Into<String>) -> Self {
        self.table_id = Some(id.into());
        self
    }
}

// ---------------------------------------------------------------------------
// Inclusive Cell Range Selector & Range Rules
// ---------------------------------------------------------------------------

/// Inclusive rectangular `(row, col)` selector inside a [`TableVisualFxPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FxCellRange {
    pub start_row: usize,
    pub end_row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

impl FxCellRange {
    pub const fn new(r0: usize, c0: usize, r1: usize, c1: usize) -> Self {
        let (start_row, end_row) = if r0 <= r1 { (r0, r1) } else { (r1, r0) };
        let (start_col, end_col) = if c0 <= c1 { (c0, c1) } else { (c1, c0) };
        Self {
            start_row,
            end_row,
            start_col,
            end_col,
        }
    }

    pub const fn column(col: usize, start_row: usize, end_row: usize) -> Self {
        Self::new(start_row, col, end_row, col)
    }

    pub const fn row(row: usize, start_col: usize, end_col: usize) -> Self {
        Self::new(row, start_col, row, end_col)
    }

    pub const fn contains(self, row: usize, col: usize) -> bool {
        row >= self.start_row && row <= self.end_row && col >= self.start_col && col <= self.end_col
    }

    pub const fn from_cond_format_range(range: CellRange) -> Self {
        Self::new(
            range.start_row,
            range.start_col,
            range.end_row,
            range.end_col,
        )
    }
}

/// Table-wide range conditional formatting rule evaluated across matching cells in a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "camelCase")]
pub enum TableVisualFxRule {
    ColorScale {
        range: FxCellRange,
        spec: ColorScaleSpec,
    },
    DataBar {
        range: FxCellRange,
        spec: DataBarSpec,
    },
    IconSet {
        range: FxCellRange,
        spec: IconSetSpec,
    },
}

// ---------------------------------------------------------------------------
// Per-Cell Visual Effects Descriptor
// ---------------------------------------------------------------------------

/// Direct pre-evaluated icon assignment attached to a single cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellIconAssignment {
    pub family: IconSetFamily,
    pub tier: usize,
    #[serde(default)]
    pub spec: IconSetSpec,
}

/// Direct pre-evaluated data bar assignment attached to a single cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellDataBarAssignment {
    pub geometry: DataBarGeometry,
    #[serde(default)]
    pub spec: DataBarSpec,
}

/// Complete per-cell visual effects payload participating in a [`TableVisualFxPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellVisualFx {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// Outer cell rectangle in table-local coordinates (shifted by `config.origin_x/y`).
    pub rect: RectPx,
    /// Optional parsed numeric value of this cell used by range-level ColorScale/DataBar/IconSet rules.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub numeric_value: Option<f64>,
    /// Optional explicit text color before contrast flipping (overrides `config.default_text_color`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_text_color: Option<PaintColor>,
    /// Optional direct cell style override cascading above all 12 banded table zones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_style_override: Option<ZoneStylePatch>,
    /// Optional explicit color-scale fill color (if pre-evaluated outside range rules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_scale_fill: Option<PaintColor>,
    /// Corner radius (px) for `explicit_scale_fill`.
    #[serde(default)]
    pub explicit_scale_corner_radius_px: f64,
    /// Optional contrast policy applied to `explicit_scale_fill`.
    #[serde(default)]
    pub explicit_scale_contrast_policy: ContrastTextPolicy,
    /// Optional pre-resolved in-cell Data Bar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_bar: Option<CellDataBarAssignment>,
    /// Optional pre-resolved vector icon glyph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<CellIconAssignment>,
    /// Optional standalone in-cell micro-sparkline (for group-scaled sparklines, prefer
    /// `TableVisualFxPlan::add_sparkline_group`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sparkline: Option<SparklineSeries>,
    /// Optional diagonal split-cell multi-label header specification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagonal_header: Option<DiagonalHeaderSpec>,
    /// Optional cell overflow red-triangle / Hancom `+` badge marker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overflow_marker: Option<OverflowMarkerSpec>,
}

impl CellVisualFx {
    pub fn new(row: usize, col: usize, rect: RectPx) -> Self {
        Self {
            row,
            col,
            row_span: 1,
            col_span: 1,
            rect,
            numeric_value: None,
            base_text_color: None,
            direct_style_override: None,
            explicit_scale_fill: None,
            explicit_scale_corner_radius_px: 0.0,
            explicit_scale_contrast_policy: ContrastTextPolicy::default(),
            data_bar: None,
            icon: None,
            sparkline: None,
            diagonal_header: None,
            overflow_marker: None,
        }
    }

    pub fn with_span(mut self, row_span: usize, col_span: usize) -> Self {
        self.row_span = row_span.max(1);
        self.col_span = col_span.max(1);
        self
    }

    pub fn with_numeric_value(mut self, value: f64) -> Self {
        self.numeric_value = value.is_finite().then_some(value);
        self
    }

    pub fn with_base_text_color(mut self, color: PaintColor) -> Self {
        self.base_text_color = Some(color);
        self
    }

    pub fn with_direct_style_override(mut self, patch: ZoneStylePatch) -> Self {
        self.direct_style_override = Some(patch);
        self
    }

    pub fn with_explicit_scale_fill(mut self, color: PaintColor) -> Self {
        self.explicit_scale_fill = Some(color);
        self
    }

    pub fn with_data_bar(mut self, geometry: DataBarGeometry, spec: DataBarSpec) -> Self {
        self.data_bar = Some(CellDataBarAssignment { geometry, spec });
        self
    }

    pub fn with_icon(mut self, family: IconSetFamily, tier: usize, spec: IconSetSpec) -> Self {
        self.icon = Some(CellIconAssignment { family, tier, spec });
        self
    }

    pub fn with_sparkline(mut self, series: SparklineSeries) -> Self {
        self.sparkline = Some(series);
        self
    }

    pub fn with_diagonal_header(mut self, header: DiagonalHeaderSpec) -> Self {
        self.diagonal_header = Some(header);
        self
    }

    pub fn with_overflow_marker(mut self, marker: OverflowMarkerSpec) -> Self {
        self.overflow_marker = Some(marker);
        self
    }
}

// ---------------------------------------------------------------------------
// Table Visual FX Plan
// ---------------------------------------------------------------------------

/// Complete visual-effects plan for a table, combining 12-zone banding, range conditional rules,
/// shared-axis sparkline groups, and per-cell overrides/decorations.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableVisualFxPlan {
    pub row_count: usize,
    pub col_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banded_style: Option<BandedTableStyle>,
    #[serde(default)]
    pub cells: Vec<CellVisualFx>,
    #[serde(default)]
    pub range_rules: Vec<TableVisualFxRule>,
    #[serde(default)]
    pub sparkline_groups: Vec<SparklineGroup>,
}

impl TableVisualFxPlan {
    pub fn new(row_count: usize, col_count: usize) -> Self {
        Self {
            row_count,
            col_count,
            banded_style: None,
            cells: Vec::new(),
            range_rules: Vec::new(),
            sparkline_groups: Vec::new(),
        }
    }

    /// Construct a plan directly from a laid-out [`PositionedTable`], populating every cell's
    /// outer rectangle, origin coordinates, and span metadata.
    pub fn from_positioned_table(table: &PositionedTable) -> Self {
        let mut plan = Self::new(table.grid.row_count, table.grid.col_count);
        for entry in &table.grid.cells {
            if let Some(&rect) = table.cell_rects.get(entry.cell_index) {
                plan.cells.push(
                    CellVisualFx::new(entry.origin_row, entry.origin_col, rect)
                        .with_span(entry.row_span, entry.col_span),
                );
            }
        }
        plan
    }

    /// Build a uniform synthetic grid of `rows x cols` cells of size `col_w x row_h` starting at
    /// `(origin_x, origin_y)` — convenient for programmatic dashboards and unit verification.
    pub fn from_uniform_grid(
        rows: usize,
        cols: usize,
        origin_x: f64,
        origin_y: f64,
        col_w: f64,
        row_h: f64,
    ) -> Self {
        let mut plan = Self::new(rows, cols);
        let cw = col_w.max(0.0);
        let rh = row_h.max(0.0);
        for r in 0..rows {
            for c in 0..cols {
                let rect = RectPx {
                    x: origin_x + (c as f64) * cw,
                    y: origin_y + (r as f64) * rh,
                    width: cw,
                    height: rh,
                };
                plan.cells.push(CellVisualFx::new(r, c, rect));
            }
        }
        plan
    }

    pub fn with_banded_style(mut self, style: BandedTableStyle) -> Self {
        self.banded_style = Some(style);
        self
    }

    pub fn add_cell(&mut self, cell: CellVisualFx) -> &mut Self {
        self.row_count = self.row_count.max(cell.row + cell.row_span.max(1));
        self.col_count = self.col_count.max(cell.col + cell.col_span.max(1));
        self.cells.push(cell);
        self
    }

    /// Look up a mutable cell by its `(row, col)` anchor coordinates.
    pub fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut CellVisualFx> {
        self.cells
            .iter_mut()
            .find(|cell| cell.row == row && cell.col == col)
    }

    /// Look up an immutable cell by its `(row, col)` anchor coordinates.
    pub fn cell(&self, row: usize, col: usize) -> Option<&CellVisualFx> {
        self.cells
            .iter()
            .find(|cell| cell.row == row && cell.col == col)
    }

    pub fn add_color_scale_rule(&mut self, range: FxCellRange, spec: ColorScaleSpec) -> &mut Self {
        self.range_rules
            .push(TableVisualFxRule::ColorScale { range, spec });
        self
    }

    pub fn add_data_bar_rule(&mut self, range: FxCellRange, spec: DataBarSpec) -> &mut Self {
        self.range_rules
            .push(TableVisualFxRule::DataBar { range, spec });
        self
    }

    pub fn add_icon_set_rule(&mut self, range: FxCellRange, spec: IconSetSpec) -> &mut Self {
        self.range_rules
            .push(TableVisualFxRule::IconSet { range, spec });
        self
    }

    pub fn add_sparkline_group(&mut self, group: SparklineGroup) -> &mut Self {
        self.sparkline_groups.push(group);
        self
    }

    /// Import evaluated conditional formatting results from
    /// `document_core::tables_pro::cond_format::ConditionalFormatReport` directly into matching
    /// cells of this plan (bridging background color scales, data bars, vector icons, and text
    /// highlight overrides).
    pub fn apply_cond_format_report(&mut self, report: &ConditionalFormatReport) -> usize {
        let mut applied = 0usize;
        for (&(r, c), eval) in &report.cells {
            if let Some(cell) = self.cell_mut(r, c) {
                apply_single_cond_format_eval(cell, eval);
                applied += 1;
            }
        }
        applied
    }
}

fn apply_single_cond_format_eval(cell: &mut CellVisualFx, eval: &CellFormatEval) {
    if let Some(bg) = eval.background_color {
        cell.explicit_scale_fill = Some(PaintColor::from(bg));
    }
    if eval.text_color.is_some() || eval.bold.is_some() || eval.italic.is_some() {
        let mut patch = cell.direct_style_override.unwrap_or_default();
        if let Some(tc) = eval.text_color {
            patch.text_color = Some(PaintColor::from(tc));
        }
        if let Some(b) = eval.bold {
            patch.bold = Some(b);
        }
        if let Some(it) = eval.italic {
            patch.italic = Some(it);
        }
        cell.direct_style_override = Some(patch);
    }
    if let Some(ref db_fill) = eval.data_bar {
        let geom = compute_data_bar_geometry_from_fill(cell.rect, db_fill);
        let mut spec = DataBarSpec::blue_gradient();
        spec.fill_mode = geom.fill_mode;
        spec.show_value = geom.show_value;
        cell.data_bar = Some(CellDataBarAssignment {
            geometry: geom,
            spec,
        });
    }
    if let Some(glyph) = eval.icon {
        let (family, tier) = icon_family_and_tier_from_cond_format(glyph);
        let spec = IconSetSpec::new(family);
        cell.icon = Some(CellIconAssignment { family, tier, spec });
    }
}

// ---------------------------------------------------------------------------
// Text Layout Adjustments & Render Diagnostics
// ---------------------------------------------------------------------------

/// Downstream text rendering adjustments emitted alongside painted visual effects so table text
/// runs respect WCAG contrast flips, `show_value = false` / `icon_only = true` suppression, and
/// horizontal icon slot reservations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellTextAdjustment {
    pub row: usize,
    pub col: usize,
    /// Recommended text color after banded cascade + WCAG contrast flip resolution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_text_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    /// `true` when `DataBarSpec::show_value == false` or `IconSetSpec::icon_only == true` or
    /// the cell is replaced by a diagonal split header.
    pub suppress_value_text: bool,
    /// Left horizontal padding (px) reserved for a left-aligned vector icon.
    pub text_inset_left_px: f64,
    /// Right horizontal padding (px) reserved for a right-aligned vector icon.
    pub text_inset_right_px: f64,
    /// `true` when WCAG contrast resolution flipped the text color for legibility.
    pub contrast_flipped: bool,
}

impl CellTextAdjustment {
    fn new(row: usize, col: usize) -> Self {
        Self {
            row,
            col,
            resolved_text_color: None,
            bold: None,
            italic: None,
            suppress_value_text: false,
            text_inset_left_px: 0.0,
            text_inset_right_px: 0.0,
            contrast_flipped: false,
        }
    }
}

/// Summary telemetry produced by [`TableVisualFxRenderer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableVisualFxStats {
    pub total_cells: usize,
    pub banded_cells: usize,
    pub color_scale_cells: usize,
    pub data_bar_cells: usize,
    pub icon_cells: usize,
    pub sparkline_cells: usize,
    pub diagonal_header_cells: usize,
    pub overflow_marker_cells: usize,
    pub contrast_flipped_cells: usize,
    pub suppressed_value_cells: usize,
    pub total_commands: usize,
    pub validation_errors: usize,
    pub validation_warnings: usize,
}

/// Complete output bundle from [`TableVisualFxRenderer::render_plan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableVisualFxOutput {
    pub scene_tree: SceneLayerTree,
    pub validation: PaintValidationReport,
    pub text_adjustments: BTreeMap<(usize, usize), CellTextAdjustment>,
    pub stats: TableVisualFxStats,
}

// ---------------------------------------------------------------------------
// TableVisualFxRenderer
// ---------------------------------------------------------------------------

/// High-level visual-effects compositor emitting validated Paint IR v2 [`SceneLayerTree`] layers
/// for rich table cell decorations.
#[derive(Debug, Clone, Default)]
pub struct TableVisualFxRenderer {
    pub config: TableVisualFxConfig,
}

impl TableVisualFxRenderer {
    pub fn new(config: TableVisualFxConfig) -> Self {
        Self { config }
    }

    /// Render `plan` into a brand-new, structurally validated [`SceneLayerTree`] with full
    /// text adjustment metadata and diagnostics.
    pub fn render_plan(&self, plan: &TableVisualFxPlan) -> TableVisualFxOutput {
        let mut tree = SceneLayerTree::new(
            self.config.page_index,
            self.config.page_width_px.max(0.0),
            self.config.page_height_px.max(0.0),
        );
        let mut text_adjustments: BTreeMap<(usize, usize), CellTextAdjustment> = BTreeMap::new();
        let mut stats =
            self.render_into_scene_tree_with_adjustments(plan, &mut tree, &mut text_adjustments);

        let validation = if self.config.validate_output {
            validate_scene_tree(&tree, None)
        } else {
            PaintValidationReport::new()
        };
        stats.validation_errors = validation.error_count();
        stats.validation_warnings = validation.warning_count();

        TableVisualFxOutput {
            scene_tree: tree,
            validation,
            text_adjustments,
            stats,
        }
    }

    /// Append all visual-fx layer groups for `plan` into an existing `target` [`SceneLayerTree`].
    pub fn render_into_scene_tree(
        &self,
        plan: &TableVisualFxPlan,
        target: &mut SceneLayerTree,
    ) -> TableVisualFxStats {
        let mut adjustments = BTreeMap::new();
        self.render_into_scene_tree_with_adjustments(plan, target, &mut adjustments)
    }

    /// Convenience helper rendering `plan` directly to a flattened deterministic `Vec<PaintCommand>`.
    pub fn render_to_commands(&self, plan: &TableVisualFxPlan) -> Vec<PaintCommand> {
        self.render_plan(plan).scene_tree.flatten_to_commands()
    }

    /// Core composition pipeline emitting ordered z-layers into `target` and populating
    /// `text_adjustments`.
    pub fn render_into_scene_tree_with_adjustments(
        &self,
        plan: &TableVisualFxPlan,
        target: &mut SceneLayerTree,
        text_adjustments: &mut BTreeMap<(usize, usize), CellTextAdjustment>,
    ) -> TableVisualFxStats {
        let mut stats = TableVisualFxStats {
            total_cells: plan.cells.len(),
            ..TableVisualFxStats::default()
        };

        let ox = if self.config.origin_x.is_finite() {
            self.config.origin_x
        } else {
            0.0
        };
        let oy = if self.config.origin_y.is_finite() {
            self.config.origin_y
        } else {
            0.0
        };

        let translate_rect = |r: RectPx| -> RectPx {
            RectPx {
                x: if r.x.is_finite() { r.x + ox } else { ox },
                y: if r.y.is_finite() { r.y + oy } else { oy },
                width: if r.width.is_finite() {
                    r.width.max(0.0)
                } else {
                    0.0
                },
                height: if r.height.is_finite() {
                    r.height.max(0.0)
                } else {
                    0.0
                },
            }
        };

        let page_rects: Vec<RectPx> = plan.cells.iter().map(|c| translate_rect(c.rect)).collect();

        // Evaluate range-level rules into per-cell overlays.
        let mut range_scale_fills: BTreeMap<
            (usize, usize),
            (PaintColor, f64, ContrastTextResolution),
        > = BTreeMap::new();
        let mut range_data_bars: BTreeMap<(usize, usize), (DataBarGeometry, DataBarSpec)> =
            BTreeMap::new();
        let mut range_icons: BTreeMap<(usize, usize), (ResolvedIconCell, IconSetSpec)> =
            BTreeMap::new();

        for rule in &plan.range_rules {
            match rule {
                TableVisualFxRule::ColorScale { range, spec } => {
                    let samples: Vec<(usize, usize, f64)> = plan
                        .cells
                        .iter()
                        .filter(|c| range.contains(c.row, c.col))
                        .filter_map(|c| c.numeric_value.map(|v| (c.row, c.col, v)))
                        .collect();
                    let resolved =
                        evaluate_color_scale_range(spec, &samples, self.config.default_text_color);
                    let radius = spec.corner_radius_px();
                    for item in resolved {
                        range_scale_fills.insert(
                            (item.row, item.col),
                            (item.fill_color, radius, item.text_resolution),
                        );
                    }
                }
                TableVisualFxRule::DataBar { range, spec } => {
                    let samples: Vec<(usize, usize, RectPx, f64)> = plan
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| range.contains(c.row, c.col))
                        .filter_map(|(idx, c)| {
                            c.numeric_value.map(|v| (c.row, c.col, page_rects[idx], v))
                        })
                        .collect();
                    let resolved =
                        evaluate_data_bar_range(spec, &samples, self.config.default_text_color);
                    for item in resolved {
                        range_data_bars.insert((item.row, item.col), (item.geometry, spec.clone()));
                    }
                }
                TableVisualFxRule::IconSet { range, spec } => {
                    let samples: Vec<(usize, usize, RectPx, f64)> = plan
                        .cells
                        .iter()
                        .enumerate()
                        .filter(|(_, c)| range.contains(c.row, c.col))
                        .filter_map(|(idx, c)| {
                            c.numeric_value.map(|v| (c.row, c.col, page_rects[idx], v))
                        })
                        .collect();
                    let resolved = evaluate_icon_set_range(spec, &samples);
                    for item in resolved {
                        range_icons.insert((item.row, item.col), (item, spec.clone()));
                    }
                }
            }
        }

        // Layer buckets (strict z-order cascade).
        let mut band_nodes: Vec<LayerNode> = Vec::new();
        let mut scale_nodes: Vec<LayerNode> = Vec::new();
        let mut data_bar_nodes: Vec<LayerNode> = Vec::new();
        let mut sparkline_nodes: Vec<LayerNode> = Vec::new();
        let mut icon_nodes: Vec<LayerNode> = Vec::new();
        let mut diagonal_nodes: Vec<LayerNode> = Vec::new();
        let mut overflow_nodes: Vec<LayerNode> = Vec::new();
        let mut overflow_editor_nodes: Vec<LayerNode> = Vec::new();

        // Track cells already rendered by a SparklineGroup to prevent double-drawing.
        let mut group_sparkline_coords: BTreeMap<(usize, usize), ()> = BTreeMap::new();

        // Layer 1: 12-Zone Banded Table Styles
        if let Some(ref banded_style) = plan.banded_style {
            for (idx, cell) in plan.cells.iter().enumerate() {
                let rect = page_rects[idx];
                let resolved = resolve_banded_cell_style(
                    cell.row,
                    cell.col,
                    cell.row_span,
                    cell.col_span,
                    plan.row_count.max(1),
                    plan.col_count.max(1),
                    banded_style,
                    cell.direct_style_override.as_ref(),
                );
                let cmds =
                    emit_banded_cell_commands(rect, &resolved, self.config.emit_banded_borders);
                if !cmds.is_empty() {
                    stats.banded_cells += 1;
                    stats.total_commands += cmds.len();
                    band_nodes.push(LayerNode::leaf(cmds));
                }
                let adj = text_adjustments
                    .entry((cell.row, cell.col))
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.resolved_text_color = Some(resolved.text_color);
                adj.bold = Some(resolved.bold);
                adj.italic = Some(resolved.italic);
            }
        }

        // Layer 2–6: Per-Cell Visual Effects (Color Scales, Data Bars, Standalone Sparklines,
        // Vector Icons, Diagonal Split Headers, Overflow Red-Triangle Markers)
        for (idx, cell) in plan.cells.iter().enumerate() {
            let key = (cell.row, cell.col);
            let rect = page_rects[idx];
            let base_text = cell
                .base_text_color
                .or_else(|| {
                    text_adjustments
                        .get(&key)
                        .and_then(|a| a.resolved_text_color)
                })
                .unwrap_or(self.config.default_text_color);

            // 2. Color Scale Fill (explicit cell fill takes precedence over range rule)
            if let Some(explicit_fill) = cell.explicit_scale_fill {
                let cmds = emit_color_scale_commands(
                    rect,
                    explicit_fill,
                    cell.explicit_scale_corner_radius_px,
                );
                if !cmds.is_empty() {
                    stats.color_scale_cells += 1;
                    stats.total_commands += cmds.len();
                    scale_nodes.push(self.wrap_cell_node(rect, cmds, "color-scale"));
                }
                let res = choose_contrasting_text_color(
                    explicit_fill,
                    base_text,
                    cell.explicit_scale_contrast_policy,
                );
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.resolved_text_color = Some(res.text_color);
                if res.flipped {
                    adj.contrast_flipped = true;
                    stats.contrast_flipped_cells += 1;
                }
            } else if let Some(&(fill_color, radius, text_res)) = range_scale_fills.get(&key) {
                let cmds = emit_color_scale_commands(rect, fill_color, radius);
                if !cmds.is_empty() {
                    stats.color_scale_cells += 1;
                    stats.total_commands += cmds.len();
                    scale_nodes.push(self.wrap_cell_node(rect, cmds, "color-scale"));
                }
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.resolved_text_color = Some(text_res.text_color);
                if text_res.flipped {
                    adj.contrast_flipped = true;
                    stats.contrast_flipped_cells += 1;
                }
            }

            // 3. In-Cell Data Bars (explicit assignment overrides range rule)
            let active_bar: Option<(DataBarGeometry, DataBarSpec)> =
                if let Some(ref db) = cell.data_bar {
                    // Translate pre-computed geometry by config origin offset if needed.
                    let mut g = db.geometry.clone();
                    if ox.abs() > 1e-9 || oy.abs() > 1e-9 {
                        g.cell_rect = translate_rect(g.cell_rect);
                        g.track_rect = translate_rect(g.track_rect);
                        g.bar_rect = translate_rect(g.bar_rect);
                        g.axis.x += ox;
                        g.axis.y1 += oy;
                        g.axis.y2 += oy;
                    }
                    Some((g, db.spec.clone()))
                } else {
                    range_data_bars.get(&key).cloned()
                };

            if let Some((geom, spec)) = active_bar {
                let cmds = emit_data_bar_commands(&geom, &spec);
                if !cmds.is_empty() {
                    stats.data_bar_cells += 1;
                    stats.total_commands += cmds.len();
                    data_bar_nodes.push(self.wrap_cell_node(rect, cmds, "data-bar"));
                }
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                if geom.suppress_value_text {
                    adj.suppress_value_text = true;
                }
                if let Some(tr) = geom.text_resolution {
                    adj.resolved_text_color = Some(tr.text_color);
                    if tr.flipped {
                        adj.contrast_flipped = true;
                        stats.contrast_flipped_cells += 1;
                    }
                }
            }

            // 4. Vector Icon Sets (explicit assignment overrides range rule)
            if let Some(ref assigned) = cell.icon {
                let (icon_box, res_l, res_r) = compute_icon_slot_rect(rect, &assigned.spec);
                let cmds = emit_icon_glyph_commands(
                    assigned.family,
                    assigned.tier,
                    icon_box,
                    &assigned.spec.palette,
                    assigned.spec.stroke_width_px,
                );
                if !cmds.is_empty() {
                    stats.icon_cells += 1;
                    stats.total_commands += cmds.len();
                    icon_nodes.push(self.wrap_cell_node(rect, cmds, "icon-set"));
                }
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.text_inset_left_px = adj.text_inset_left_px.max(res_l);
                adj.text_inset_right_px = adj.text_inset_right_px.max(res_r);
                if assigned.spec.icon_only {
                    adj.suppress_value_text = true;
                }
            } else if let Some((resolved_icon, spec)) = range_icons.get(&key) {
                let cmds =
                    emit_resolved_icon_cell(resolved_icon, &spec.palette, spec.stroke_width_px);
                if !cmds.is_empty() {
                    stats.icon_cells += 1;
                    stats.total_commands += cmds.len();
                    icon_nodes.push(self.wrap_cell_node(rect, cmds, "icon-set"));
                }
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.text_inset_left_px = adj
                    .text_inset_left_px
                    .max(resolved_icon.reserved_text_inset_left);
                adj.text_inset_right_px = adj
                    .text_inset_right_px
                    .max(resolved_icon.reserved_text_inset_right);
                if resolved_icon.suppress_value_text {
                    adj.suppress_value_text = true;
                }
            }

            // 5. Diagonal Split-Cell Multi-Label Header
            if let Some(ref diag_spec) = cell.diagonal_header {
                let solved = solve_diagonal_header(rect, diag_spec);
                let cmds = emit_diagonal_header_commands(&solved, diag_spec);
                if !cmds.is_empty() {
                    stats.diagonal_header_cells += 1;
                    stats.total_commands += cmds.len();
                    diagonal_nodes.push(self.wrap_cell_node(rect, cmds, "diagonal-header"));
                }
                let adj = text_adjustments
                    .entry(key)
                    .or_insert_with(|| CellTextAdjustment::new(cell.row, cell.col));
                adj.suppress_value_text = true;
            }

            // 6. Cell Overflow Red-Triangle / Hancom `+` Marker
            if let Some(ref marker_spec) = cell.overflow_marker {
                let cmds = emit_overflow_marker_commands(rect, marker_spec);
                if !cmds.is_empty() {
                    stats.overflow_marker_cells += 1;
                    stats.total_commands += cmds.len();
                    let node = LayerNode::leaf(cmds);
                    if marker_spec.editor_only {
                        overflow_editor_nodes.push(node);
                    } else {
                        overflow_nodes.push(node);
                    }
                }
            }
        }

        // Layer 3b: Shared-Range Sparkline Groups
        for group in &plan.sparkline_groups {
            let mut shifted_group = group.clone();
            for member in &mut shifted_group.members {
                member.cell_rect = translate_rect(member.cell_rect);
                group_sparkline_coords.insert((member.row, member.col), ());
            }
            let layouts = layout_sparkline_group(&shifted_group);
            for (layout, member) in layouts.iter().zip(shifted_group.members.iter()) {
                let cmds = emit_sparkline_commands(layout, &member.series.style);
                if !cmds.is_empty() {
                    stats.sparkline_cells += 1;
                    stats.total_commands += cmds.len();
                    sparkline_nodes.push(self.wrap_cell_node(member.cell_rect, cmds, "sparkline"));
                }
            }
        }

        // Layer 3c: Standalone Per-Cell Sparklines (not already part of a group)
        for (idx, cell) in plan.cells.iter().enumerate() {
            if group_sparkline_coords.contains_key(&(cell.row, cell.col)) {
                continue;
            }
            let Some(ref series) = cell.sparkline else {
                continue;
            };
            let rect = page_rects[idx];
            let layout = layout_sparkline(cell.row, cell.col, rect, series, None);
            let cmds = emit_sparkline_commands(&layout, &series.style);
            if !cmds.is_empty() {
                stats.sparkline_cells += 1;
                stats.total_commands += cmds.len();
                sparkline_nodes.push(self.wrap_cell_node(rect, cmds, "sparkline"));
            }
        }

        // Count suppressed-value cells across all resolved adjustments.
        stats.suppressed_value_cells = text_adjustments
            .values()
            .filter(|a| a.suppress_value_text)
            .count();

        // Assemble canonical z-ordered LayerNode groups into the SceneLayerTree.
        let base_z = self.config.z_order_base;
        let table_id = self.config.table_id.clone();

        let push_group = |tree: &mut SceneLayerTree,
                          plane: PaintPlane,
                          label: &str,
                          role: SemanticRole,
                          z_offset: i32,
                          editor_only: bool,
                          children: Vec<LayerNode>| {
            if children.is_empty() {
                return;
            }
            tree.push_node(
                plane,
                LayerNode::Group {
                    transform: None,
                    clip: None,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    isolation: false,
                    metadata: Some(GroupMetadata {
                        role: Some(role),
                        id: table_id.as_ref().map(|tid| format!("{tid}-{label}")),
                        label: Some(label.to_string()),
                        z_order: base_z.saturating_add(z_offset),
                        editor_only,
                    }),
                    children,
                },
            );
        };

        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-bands",
            SemanticRole::Table,
            0,
            false,
            band_nodes,
        );
        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-color-scales",
            SemanticRole::Cell,
            1,
            false,
            scale_nodes,
        );
        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-data-bars",
            SemanticRole::Chart,
            2,
            false,
            data_bar_nodes,
        );
        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-sparklines",
            SemanticRole::Chart,
            3,
            false,
            sparkline_nodes,
        );
        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-icons",
            SemanticRole::Shape,
            4,
            false,
            icon_nodes,
        );
        push_group(
            target,
            PaintPlane::FlowContent,
            "table-visual-fx-diagonal-headers",
            SemanticRole::Header,
            5,
            false,
            diagonal_nodes,
        );
        push_group(
            target,
            PaintPlane::FloatOverlay,
            "table-visual-fx-overflow-markers",
            SemanticRole::Shape,
            6,
            false,
            overflow_nodes,
        );
        push_group(
            target,
            PaintPlane::PageForeground,
            "table-visual-fx-overflow-markers-editor",
            SemanticRole::Shape,
            7,
            true,
            overflow_editor_nodes,
        );

        stats
    }

    fn wrap_cell_node(
        &self,
        cell_rect: RectPx,
        commands: Vec<PaintCommand>,
        label: &str,
    ) -> LayerNode {
        if self.config.clip_cells_to_bounds
            && cell_rect.width > 0.0
            && cell_rect.height > 0.0
            && cell_rect.x.is_finite()
            && cell_rect.y.is_finite()
        {
            LayerNode::Group {
                transform: None,
                clip: Some(ClipShape::Rect(cell_rect)),
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Cell),
                    id: None,
                    label: Some(label.to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(commands)],
            }
        } else {
            LayerNode::leaf(commands)
        }
    }
}

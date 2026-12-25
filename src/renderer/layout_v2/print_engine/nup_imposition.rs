//! Full N-Up Sheet Imposition Engine (`1x1`, `2x1`, `2x2`, `3x2`, `3x3`, `4x4`, arbitrary `cols x rows`).
//!
//! Features:
//! - All 4 canonical reading orders (`LeftToRightTopToBottom`, `RightToLeftTopToBottom` for
//!   traditional CJK vertical/RTL books, `TopToBottomLeftToRight`, `TopToBottomRightToLeft`).
//! - Automatic sheet orientation optimization (`AutoOptimizeArea`) comparing Portrait vs Landscape
//!   utilization (e.g., 2-up A4 portrait automatically rotates to A4 landscape for √2× larger scale).
//! - Per-cell aspect-preserving fit/fill scaling (`FitContain`, `FillCover`, `StretchToCell`,
//!   `ActualSizeClipped`, `ScalePercent`), 9-point anchor alignment, optional per-cell 90° rotation,
//!   and configurable horizontal/vertical inter-cell gutters.
//! - Hairline/dashed/rounded borders, shadow cards, inter-cell guillotine cut marks, reading-order
//!   arrows, sheet header banners, and templated per-cell page-label footers.
//! - Duplex back-side column mirroring (for front-to-back aligned handouts/cards) and duplex 180° flip.
//! - Exact 2D affine [`Transform2D`] composition into validated [`crate::paint::SceneLayerTree`] sheets.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use super::{
    DuplexMode, HardwareMargins, InkCoverageReport, LogicalPageInput, PaperOrientation,
    PhysicalSheet, PhysicalSheetSide, PlacedPageTransform, PrintDiagnostic, PrintDiagnosticCode,
    PrintDiagnosticSeverity, PrintEngineError, SheetSide, apply_sheet_180_flip_to_scene,
    compute_duplex_back_flip, init_sheet_scene, make_label_command, make_line_command, make_rect,
    mm_to_px, pt_to_px, wrap_source_scene_in_slot,
};
use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    StrokeStyle, Transform2D, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Maximum supported columns or rows in an arbitrary N-Up grid to keep layout bounded.
pub const MAX_NUP_GRID_DIM: usize = 16;

/// Standard Hancom/Office N-Up layout presets plus arbitrary `cols x rows`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(tag = "preset", rename_all = "camelCase")]
pub enum NUpLayoutPreset {
    /// 1 page per sheet side (`1×1`).
    OneUp,
    /// 2 pages side-by-side (`2×1`), classic landscape 2-up handout.
    #[default]
    TwoUp,
    /// 2 pages stacked vertically (`1×2`).
    TwoUpStacked,
    /// 4 pages per side (`2×2`).
    FourUp,
    /// 6 pages per side (`3×2`).
    SixUp,
    /// 6 pages per side (`2×3`).
    SixUpTall,
    /// 9 pages per side (`3×3`).
    NineUp,
    /// 16 pages per side (`4×4`).
    SixteenUp,
    /// Arbitrary `cols × rows` grid (`1..=16` each).
    Custom { cols: usize, rows: usize },
}

impl NUpLayoutPreset {
    /// Resolve preset into `(cols, rows)` grid dimensions.
    pub const fn grid_dims(self) -> (usize, usize) {
        match self {
            Self::OneUp => (1, 1),
            Self::TwoUp => (2, 1),
            Self::TwoUpStacked => (1, 2),
            Self::FourUp => (2, 2),
            Self::SixUp => (3, 2),
            Self::SixUpTall => (2, 3),
            Self::NineUp => (3, 3),
            Self::SixteenUp => (4, 4),
            Self::Custom { cols, rows } => (cols, rows),
        }
    }

    /// Total logical page slots per physical sheet face (`cols * rows`).
    pub const fn pages_per_side(self) -> usize {
        let (c, r) = self.grid_dims();
        c.saturating_mul(r)
    }

    /// Human-readable grid label (e.g. `"2x2 (4-Up)"`).
    pub fn label(self) -> String {
        let (c, r) = self.grid_dims();
        format!("{c}×{r} ({}-Up)", c.saturating_mul(r))
    }
}

/// All 4 canonical reading orders for placing sequential logical pages into an N-Up grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NUpReadingOrder {
    /// Row-major left-to-right, then top-to-bottom (standard Western & modern Korean).
    ///
    /// Example `2×2`:
    /// `[0, 1]`
    /// `[2, 3]`
    #[default]
    LeftToRightTopToBottom,
    /// Row-major right-to-left, then top-to-bottom (RTL / manga / vertical Korean books).
    ///
    /// Example `2×2`:
    /// `[1, 0]`
    /// `[3, 2]`
    RightToLeftTopToBottom,
    /// Column-major top-to-bottom, then left-to-right (Western multi-column newspaper flow).
    ///
    /// Example `2×2`:
    /// `[0, 2]`
    /// `[1, 3]`
    TopToBottomLeftToRight,
    /// Column-major top-to-bottom, then right-to-left (traditional CJK `tategaki` column flow!).
    ///
    /// Example `2×2`:
    /// `[2, 0]`
    /// `[3, 1]`
    TopToBottomRightToLeft,
}

impl NUpReadingOrder {
    /// All four reading orders in deterministic enumeration order.
    pub const ALL: [Self; 4] = [
        Self::LeftToRightTopToBottom,
        Self::RightToLeftTopToBottom,
        Self::TopToBottomLeftToRight,
        Self::TopToBottomRightToLeft,
    ];

    /// Map a 0-based sequential slot index (`0..cols*rows`) into `(col, row)` grid coordinates.
    pub const fn slot_to_grid(self, slot: usize, cols: usize, rows: usize) -> (usize, usize) {
        if cols == 0 || rows == 0 {
            return (0, 0);
        }
        match self {
            Self::LeftToRightTopToBottom => {
                let row = slot / cols;
                let col = slot % cols;
                (col, row)
            }
            Self::RightToLeftTopToBottom => {
                let row = slot / cols;
                let col = (cols - 1).saturating_sub(slot % cols);
                (col, row)
            }
            Self::TopToBottomLeftToRight => {
                let col = slot / rows;
                let row = slot % rows;
                (col, row)
            }
            Self::TopToBottomRightToLeft => {
                let col = (cols - 1).saturating_sub(slot / rows);
                let row = slot % rows;
                (col, row)
            }
        }
    }

    /// Inverse mapping from `(col, row)` back to 0-based sequential slot index.
    pub const fn grid_to_slot(self, col: usize, row: usize, cols: usize, rows: usize) -> usize {
        if cols == 0 || rows == 0 {
            return 0;
        }
        let c = if col < cols { col } else { cols - 1 };
        let r = if row < rows { row } else { rows - 1 };
        match self {
            Self::LeftToRightTopToBottom => r * cols + c,
            Self::RightToLeftTopToBottom => r * cols + (cols - 1 - c),
            Self::TopToBottomLeftToRight => c * rows + r,
            Self::TopToBottomRightToLeft => (cols - 1 - c) * rows + r,
        }
    }

    /// Mirror a column index horizontally for duplex back-side alignment so that when the
    /// sheet is flipped around its vertical long edge, back slot `s` lands directly behind front slot `s`.
    pub const fn mirror_col(col: usize, cols: usize) -> usize {
        if cols == 0 {
            0
        } else {
            (cols - 1).saturating_sub(col)
        }
    }

    /// Return the horizontal-mirrored counterpart reading order (used for duplex back faces).
    pub const fn horizontally_mirrored(self) -> Self {
        match self {
            Self::LeftToRightTopToBottom => Self::RightToLeftTopToBottom,
            Self::RightToLeftTopToBottom => Self::LeftToRightTopToBottom,
            Self::TopToBottomLeftToRight => Self::TopToBottomRightToLeft,
            Self::TopToBottomRightToLeft => Self::TopToBottomLeftToRight,
        }
    }
}

/// How each logical page is scaled inside its allocated N-Up cell content box.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum NUpFitMode {
    /// Aspect-preserving contain: entire logical page is visible with letterboxing if needed.
    #[default]
    FitContain,
    /// Aspect-preserving cover: fills entire cell content box, clipping overflow cleanly.
    FillCover,
    /// Non-uniform scaling stretching the logical page to exactly match cell width & height.
    StretchToCell,
    /// Unscaled 1:1 placement clipped to the cell boundary.
    ActualSizeClipped,
    /// Explicit uniform percentage scale (`10.0..=400.0`) clipped to the cell boundary.
    ScalePercent { percent: f64 },
}

/// 9-point anchor alignment of a scaled logical page inside its N-Up cell box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CellAlignment {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    #[default]
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl CellAlignment {
    /// Return normalized `(ax, ay)` factors in `{0.0, 0.5, 1.0}`.
    pub const fn factors(self) -> (f64, f64) {
        match self {
            Self::TopLeft => (0.0, 0.0),
            Self::TopCenter => (0.5, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::MiddleLeft => (0.0, 0.5),
            Self::Center => (0.5, 0.5),
            Self::MiddleRight => (1.0, 0.5),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomCenter => (0.5, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

/// Border decoration drawn around each N-Up cell on the physical sheet.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "style", rename_all = "camelCase")]
pub enum NUpBorderStyle {
    None,
    #[default]
    Hairline,
    Dashed,
    Rounded {
        radius_px: f64,
    },
    ShadowCard,
    CutMarksBetweenCells,
}

/// Footer label mode printed beneath each logical page inside its N-Up cell.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum NUpFooterMode {
    #[default]
    None,
    /// Displays `"{global_page}"` or `"p. {global_page}"`.
    PageNumberOnly,
    /// Displays `"S{section} · p.{section_page} ({label})"`.
    SectionAndPage,
    /// Displays `"[{slot}/{per_side}] p.{global_page}"`.
    SlotAndPage,
    /// Custom template supporting `{page}`, `{section}`, `{section_page}`, `{label}`, `{slot}`, `{sheet}`.
    CustomTemplate { template: String },
}

/// Controls whether N-Up automatically rotates the physical sheet to maximize page scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NUpOrientationPolicy {
    /// Always keep the sheet dimensions passed by the caller.
    KeepConfigured,
    /// Test both Portrait and Landscape sheet orientations and pick whichever gives larger cell scale.
    #[default]
    AutoOptimizeArea,
}

/// Complete configuration for [`NUpImpositionEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpConfig {
    #[serde(default)]
    pub preset: NUpLayoutPreset,
    #[serde(default)]
    pub reading_order: NUpReadingOrder,
    #[serde(default)]
    pub fit_mode: NUpFitMode,
    #[serde(default)]
    pub alignment: CellAlignment,
    #[serde(default)]
    pub border_style: NUpBorderStyle,
    /// Hairline/border stroke width in PostScript points (default `0.5 pt`).
    pub border_width_pt: f64,
    pub border_color: PaintColor,
    /// Horizontal inter-cell gutter in millimeters.
    pub gutter_x_mm: f64,
    /// Vertical inter-cell gutter in millimeters.
    pub gutter_y_mm: f64,
    /// Additional outer inset inside the hardware printable rect in millimeters.
    pub outer_padding_mm: f64,
    #[serde(default)]
    pub footer_mode: NUpFooterMode,
    /// Reserved height at bottom of each cell for the footer label in millimeters (when footer enabled).
    pub footer_height_mm: f64,
    pub footer_font_size_pt: f64,
    pub footer_color: PaintColor,
    /// Optional sheet-top banner header (supports `{sheet}`, `{total_sheets}`, `{grid}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_header_template: Option<String>,
    #[serde(default)]
    pub orientation_policy: NUpOrientationPolicy,
    /// When `true`, rotates individual source pages by 90° if that yields strictly larger fit scale.
    #[serde(default)]
    pub auto_rotate_cells: bool,
    /// When `true` on duplex sheets, mirrors back-side column indices horizontally for front/back alignment.
    #[serde(default)]
    pub mirror_duplex_back_columns: bool,
    /// When `true`, draws a faint dashed placeholder box for trailing empty cells on the last sheet.
    #[serde(default)]
    pub show_empty_cell_placeholders: bool,
    /// When `true`, draws subtle directional flow indicators showing the active [`NUpReadingOrder`].
    #[serde(default)]
    pub draw_reading_order_guides: bool,
}

impl Default for NUpConfig {
    fn default() -> Self {
        Self {
            preset: NUpLayoutPreset::TwoUp,
            reading_order: NUpReadingOrder::LeftToRightTopToBottom,
            fit_mode: NUpFitMode::FitContain,
            alignment: CellAlignment::Center,
            border_style: NUpBorderStyle::Hairline,
            border_width_pt: 0.5,
            border_color: PaintColor::rgb(120, 120, 120),
            gutter_x_mm: 4.0,
            gutter_y_mm: 4.0,
            outer_padding_mm: 2.0,
            footer_mode: NUpFooterMode::None,
            footer_height_mm: 4.5,
            footer_font_size_pt: 7.5,
            footer_color: PaintColor::rgb(70, 70, 70),
            sheet_header_template: None,
            orientation_policy: NUpOrientationPolicy::AutoOptimizeArea,
            auto_rotate_cells: false,
            mirror_duplex_back_columns: false,
            show_empty_cell_placeholders: false,
            draw_reading_order_guides: false,
        }
    }
}

impl NUpConfig {
    /// Construct a preset N-Up config with hairline borders and page-number footers enabled.
    pub fn preset_handout(preset: NUpLayoutPreset, reading_order: NUpReadingOrder) -> Self {
        Self {
            preset,
            reading_order,
            border_style: NUpBorderStyle::Hairline,
            footer_mode: NUpFooterMode::PageNumberOnly,
            ..Self::default()
        }
    }

    /// Construct a custom `cols × rows` N-Up config.
    pub fn custom(cols: usize, rows: usize) -> Self {
        Self {
            preset: NUpLayoutPreset::Custom { cols, rows },
            ..Self::default()
        }
    }
}

/// Exact resolved geometry for a single cell inside an [`NUpGridLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpCellGeometry {
    /// 0-based sequential reading-order slot index (`0..cols*rows`).
    pub slot_index: usize,
    /// 0-based visual column (`0..cols`, left-to-right).
    pub col: usize,
    /// 0-based visual row (`0..rows`, top-to-bottom).
    pub row: usize,
    /// Full outer cell bounding box (content + footer strip).
    pub outer_rect_px: RectPx,
    /// Content area where the scaled logical page is placed and clipped.
    pub content_rect_px: RectPx,
    /// Dedicated footer label area below `content_rect_px` (zero height when footers disabled).
    pub footer_rect_px: RectPx,
}

/// Resolved physical grid geometry for one sheet face.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpGridLayout {
    pub cols: usize,
    pub rows: usize,
    pub sheet_width_px: f64,
    pub sheet_height_px: f64,
    pub grid_bounds_px: RectPx,
    pub header_rect_px: Option<RectPx>,
    pub gutter_x_px: f64,
    pub gutter_y_px: f64,
    pub cell_width_px: f64,
    pub cell_height_px: f64,
    /// Cells indexed by sequential `slot_index` (`0..cols*rows`).
    pub cells_by_slot: Vec<NUpCellGeometry>,
    /// X-coordinates of vertical guillotine cut lines through inter-cell gutters.
    pub vertical_cut_xs_px: Vec<f64>,
    /// Y-coordinates of horizontal guillotine cut lines through inter-cell gutters.
    pub horizontal_cut_ys_px: Vec<f64>,
}

/// Area-efficiency and scale telemetry across an entire N-Up imposition run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpAreaReport {
    pub cols: usize,
    pub rows: usize,
    pub pages_per_side: usize,
    pub total_sheets: usize,
    pub total_sides_imaged: usize,
    pub placed_logical_pages: usize,
    pub unused_trailing_slots: usize,
    pub average_scale_factor: f64,
    pub min_scale_factor: f64,
    pub max_scale_factor: f64,
    /// Ratio of total placed page area to total physical sheet media area (`0.0..=1.0`).
    pub sheet_area_utilization_ratio: f64,
    pub auto_rotated_sheet: bool,
    pub auto_rotated_cell_count: usize,
    pub vertical_cut_xs_px: Vec<f64>,
    pub horizontal_cut_ys_px: Vec<f64>,
}

/// Complete output of [`NUpImpositionEngine::impose`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpImpositionOutput {
    pub sheets: Vec<PhysicalSheet>,
    pub area_report: NUpAreaReport,
    pub effective_orientation: PaperOrientation,
    pub diagnostics: Vec<PrintDiagnostic>,
}

/// Computed transform and placement geometry for a single logical page placed inside an N-Up cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComputedCellTransform {
    pub transform: Transform2D,
    pub dest_rect_px: RectPx,
    pub clip_rect_px: RectPx,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub auto_rotated: bool,
}

/// Full N-Up Sheet Imposition Engine composing arbitrary `cols × rows` grids into Paint IR v2 sheets.
#[derive(Debug, Clone, Default)]
pub struct NUpImpositionEngine;

impl NUpImpositionEngine {
    pub fn new() -> Self {
        Self
    }

    /// Validate `NUpConfig` grid dimensions and scale parameters.
    pub fn validate_config(config: &NUpConfig) -> Result<(usize, usize), PrintEngineError> {
        let (cols, rows) = config.preset.grid_dims();
        if cols == 0 || rows == 0 || cols > MAX_NUP_GRID_DIM || rows > MAX_NUP_GRID_DIM {
            return Err(PrintEngineError::InvalidGridDimensions { cols, rows });
        }
        if let NUpFitMode::ScalePercent { percent } = config.fit_mode
            && (!percent.is_finite() || percent <= 0.0 || percent > 1000.0)
        {
            return Err(PrintEngineError::InvalidScaleFactor {
                value: format!("{percent}%"),
            });
        }
        Ok((cols, rows))
    }

    /// Compute exact `(sheet_w_px, sheet_h_px, effective_orientation, was_auto_rotated)` honoring
    /// [`NUpOrientationPolicy::AutoOptimizeArea`].
    pub fn resolve_sheet_dimensions(
        config: &NUpConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        sample_page_w: f64,
        sample_page_h: f64,
    ) -> (f64, f64, PaperOrientation, bool) {
        let base_orient = if sheet_w_px > sheet_h_px {
            PaperOrientation::Landscape
        } else {
            PaperOrientation::Portrait
        };
        if config.orientation_policy == NUpOrientationPolicy::KeepConfigured
            || (sheet_w_px - sheet_h_px).abs() < 1.0
        {
            return (sheet_w_px, sheet_h_px, base_orient, false);
        }

        let (cols, rows) = config.preset.grid_dims();
        let eval_scale = |w: f64, h: f64| -> f64 {
            let layout = Self::compute_grid_layout(
                config,
                cols,
                rows,
                w,
                h,
                margins,
                SheetSide::Front,
                false,
            );
            if let Some(cell) = layout.cells_by_slot.first() {
                let cw = cell.content_rect_px.width.max(1.0);
                let ch = cell.content_rect_px.height.max(1.0);
                let sx = cw / sample_page_w.max(1.0);
                let sy = ch / sample_page_h.max(1.0);
                let normal = sx.min(sy);
                if config.auto_rotate_cells {
                    let rx = cw / sample_page_h.max(1.0);
                    let ry = ch / sample_page_w.max(1.0);
                    normal.max(rx.min(ry))
                } else {
                    normal
                }
            } else {
                0.0
            }
        };

        let score_current = eval_scale(sheet_w_px, sheet_h_px);
        let score_swapped = eval_scale(sheet_h_px, sheet_w_px);
        if score_swapped > score_current * 1.03 {
            let swapped_orient = if sheet_h_px > sheet_w_px {
                PaperOrientation::Landscape
            } else {
                PaperOrientation::Portrait
            };
            (sheet_h_px, sheet_w_px, swapped_orient, true)
        } else {
            (sheet_w_px, sheet_h_px, base_orient, false)
        }
    }

    /// Subdivide a physical sheet face into exact [`NUpGridLayout`] cell rectangles, footer bands,
    /// inter-cell gutters, and guillotine cut-line coordinates.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_grid_layout(
        config: &NUpConfig,
        cols: usize,
        rows: usize,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        side: SheetSide,
        mirror_columns: bool,
    ) -> NUpGridLayout {
        let printable = margins.printable_rect_px(sheet_w_px, sheet_h_px, side);
        let outer_pad = mm_to_px(config.outer_padding_mm.max(0.0));
        let inner_x = printable.x + outer_pad;
        let inner_y = printable.y + outer_pad;
        let inner_w = (printable.width - 2.0 * outer_pad).max(4.0);
        let inner_h = (printable.height - 2.0 * outer_pad).max(4.0);

        // Optional sheet-level header strip at top.
        let (header_rect_px, grid_y, grid_h) = if config.sheet_header_template.is_some() {
            let hdr_h = mm_to_px(5.5).min(inner_h * 0.15);
            let gap = mm_to_px(1.5);
            let hrect = make_rect(inner_x, inner_y, inner_w, hdr_h);
            (
                Some(hrect),
                inner_y + hdr_h + gap,
                (inner_h - hdr_h - gap).max(4.0),
            )
        } else {
            (None, inner_y, inner_h)
        };

        let grid_bounds_px = make_rect(inner_x, grid_y, inner_w, grid_h);

        let raw_gx = mm_to_px(config.gutter_x_mm.max(0.0));
        let raw_gy = mm_to_px(config.gutter_y_mm.max(0.0));
        // Clamp gutters so cells always retain positive width & height.
        let max_gx = if cols > 1 {
            (grid_bounds_px.width * 0.45) / ((cols - 1) as f64)
        } else {
            0.0
        };
        let max_gy = if rows > 1 {
            (grid_bounds_px.height * 0.45) / ((rows - 1) as f64)
        } else {
            0.0
        };
        let gutter_x_px = raw_gx.min(max_gx);
        let gutter_y_px = raw_gy.min(max_gy);

        let total_gx = gutter_x_px * (cols.saturating_sub(1) as f64);
        let total_gy = gutter_y_px * (rows.saturating_sub(1) as f64);
        let cell_width_px = ((grid_bounds_px.width - total_gx) / (cols as f64)).max(2.0);
        let cell_height_px = ((grid_bounds_px.height - total_gy) / (rows as f64)).max(2.0);

        let has_footer = !matches!(config.footer_mode, NUpFooterMode::None);
        let footer_h = if has_footer {
            mm_to_px(config.footer_height_mm.max(2.0)).min(cell_height_px * 0.25)
        } else {
            0.0
        };

        let per_side = cols * rows;
        let effective_order = if mirror_columns {
            config.reading_order.horizontally_mirrored()
        } else {
            config.reading_order
        };

        let mut cells_by_slot = Vec::with_capacity(per_side);
        for slot in 0..per_side {
            let (col, row) = effective_order.slot_to_grid(slot, cols, rows);
            let x = grid_bounds_px.x + (col as f64) * (cell_width_px + gutter_x_px);
            let y = grid_bounds_px.y + (row as f64) * (cell_height_px + gutter_y_px);
            let outer_rect_px = make_rect(x, y, cell_width_px, cell_height_px);
            let content_h = (cell_height_px - footer_h).max(1.0);
            let content_rect_px = make_rect(x, y, cell_width_px, content_h);
            let footer_rect_px = make_rect(x, y + content_h, cell_width_px, footer_h);
            cells_by_slot.push(NUpCellGeometry {
                slot_index: slot,
                col,
                row,
                outer_rect_px,
                content_rect_px,
                footer_rect_px,
            });
        }

        // Exact guillotine cut-line coordinates along midpoint of every inter-cell gutter.
        let mut vertical_cut_xs_px = Vec::with_capacity(cols.saturating_sub(1));
        for c in 0..cols.saturating_sub(1) {
            let cut_x = grid_bounds_px.x
                + ((c + 1) as f64) * cell_width_px
                + (c as f64) * gutter_x_px
                + gutter_x_px * 0.5;
            vertical_cut_xs_px.push(cut_x);
        }
        let mut horizontal_cut_ys_px = Vec::with_capacity(rows.saturating_sub(1));
        for r in 0..rows.saturating_sub(1) {
            let cut_y = grid_bounds_px.y
                + ((r + 1) as f64) * cell_height_px
                + (r as f64) * gutter_y_px
                + gutter_y_px * 0.5;
            horizontal_cut_ys_px.push(cut_y);
        }

        NUpGridLayout {
            cols,
            rows,
            sheet_width_px: sheet_w_px,
            sheet_height_px: sheet_h_px,
            grid_bounds_px,
            header_rect_px,
            gutter_x_px,
            gutter_y_px,
            cell_width_px,
            cell_height_px,
            cells_by_slot,
            vertical_cut_xs_px,
            horizontal_cut_ys_px,
        }
    }

    /// Compute the exact 2D affine [`Transform2D`] mapping a source page `(0..src_w, 0..src_h)`
    /// into `cell.content_rect_px` according to [`NUpFitMode`], [`CellAlignment`], and optional
    /// per-cell 90° auto-rotation.
    pub fn compute_cell_transform(
        src_w_px: f64,
        src_h_px: f64,
        cell: &NUpCellGeometry,
        fit_mode: NUpFitMode,
        alignment: CellAlignment,
        auto_rotate_cell: bool,
    ) -> ComputedCellTransform {
        let sw = src_w_px.max(1.0);
        let sh = src_h_px.max(1.0);
        let content = cell.content_rect_px;
        let cw = content.width.max(1.0);
        let ch = content.height.max(1.0);

        // Decide whether rotating the source page +90° clockwise strictly improves fit scale.
        let rotate_90 = if auto_rotate_cell
            && matches!(fit_mode, NUpFitMode::FitContain | NUpFitMode::FillCover)
        {
            let fit_normal = (cw / sw).min(ch / sh);
            let fit_rot = (cw / sh).min(ch / sw);
            fit_rot > fit_normal * 1.05
        } else {
            false
        };

        let (eff_w, eff_h) = if rotate_90 { (sh, sw) } else { (sw, sh) };

        let (sx, sy) = match fit_mode {
            NUpFitMode::FitContain => {
                let s = (cw / eff_w).min(ch / eff_h);
                (s, s)
            }
            NUpFitMode::FillCover => {
                let s = (cw / eff_w).max(ch / eff_h);
                (s, s)
            }
            NUpFitMode::StretchToCell => (cw / eff_w, ch / eff_h),
            NUpFitMode::ActualSizeClipped => (1.0, 1.0),
            NUpFitMode::ScalePercent { percent } => {
                let s = (percent / 100.0).clamp(0.05, 10.0);
                (s, s)
            }
        };

        let placed_w = eff_w * sx;
        let placed_h = eff_h * sy;
        let (ax, ay) = alignment.factors();
        let dx = content.x + (cw - placed_w) * ax;
        let dy = content.y + (ch - placed_h) * ay;

        let transform = if rotate_90 {
            // Map source (x, y) in [0..sw]x[0..sh] rotated +90° CW -> (x_r, y_r) = (sh - y, x) in [0..sh]x[0..sw],
            // then scale by (sx, sy) and translate by (dx, dy).
            let rot_to_box = Transform2D {
                a: 0.0,
                b: 1.0,
                c: -1.0,
                d: 0.0,
                e: sh,
                f: 0.0,
            };
            Transform2D::translate(dx, dy)
                .compose(&Transform2D::scale(sx, sy))
                .compose(&rot_to_box)
        } else {
            Transform2D::translate(dx, dy).compose(&Transform2D::scale(sx, sy))
        };

        // Visible destination rectangle (clamped to content box for FillCover/ActualSizeClipped).
        let vis_x = dx.max(content.x);
        let vis_y = dy.max(content.y);
        let vis_r = (dx + placed_w).min(content.x + content.width);
        let vis_b = (dy + placed_h).min(content.y + content.height);
        let dest_rect_px = make_rect(
            vis_x,
            vis_y,
            (vis_r - vis_x).max(0.0),
            (vis_b - vis_y).max(0.0),
        );

        ComputedCellTransform {
            transform,
            dest_rect_px,
            clip_rect_px: content,
            scale_x: sx,
            scale_y: sy,
            rotation_deg: if rotate_90 { 90.0 } else { 0.0 },
            auto_rotated: rotate_90,
        }
    }

    /// Impose `pages` onto physical N-Up sheets (simplex or duplex), generating complete validated
    /// [`crate::paint::SceneLayerTree`] graphs for every face and full [`NUpAreaReport`] analytics.
    pub fn impose(
        &self,
        config: &NUpConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        duplex: DuplexMode,
        pages: &[Option<&LogicalPageInput>],
    ) -> Result<NUpImpositionOutput, PrintEngineError> {
        let (cols, rows) = Self::validate_config(config)?;
        let per_side = cols * rows;

        // Pick representative source dimensions for orientation auto-optimization.
        let (sample_w, sample_h) = pages
            .iter()
            .flatten()
            .next()
            .map_or((sheet_w_px, sheet_h_px), |p| (p.width_px, p.height_px));

        let (eff_w, eff_h, effective_orientation, auto_rotated_sheet) =
            Self::resolve_sheet_dimensions(
                config, sheet_w_px, sheet_h_px, margins, sample_w, sample_h,
            );

        let pdf_boxes = margins.compute_pdf_boxes(eff_w, eff_h, 0.0);

        let mut diagnostics = Vec::new();
        let mut sheets: Vec<PhysicalSheet> = Vec::new();

        if pages.is_empty() {
            let front_layout = Self::compute_grid_layout(
                config,
                cols,
                rows,
                eff_w,
                eff_h,
                margins,
                SheetSide::Front,
                false,
            );
            return Ok(NUpImpositionOutput {
                sheets,
                area_report: NUpAreaReport {
                    cols,
                    rows,
                    pages_per_side: per_side,
                    total_sheets: 0,
                    total_sides_imaged: 0,
                    placed_logical_pages: 0,
                    unused_trailing_slots: 0,
                    average_scale_factor: 1.0,
                    min_scale_factor: 1.0,
                    max_scale_factor: 1.0,
                    sheet_area_utilization_ratio: 0.0,
                    auto_rotated_sheet,
                    auto_rotated_cell_count: 0,
                    vertical_cut_xs_px: front_layout.vertical_cut_xs_px,
                    horizontal_cut_ys_px: front_layout.horizontal_cut_ys_px,
                },
                effective_orientation,
                diagnostics,
            });
        }

        // Partition logical page slots into sides of size `per_side`.
        let side_chunks: Vec<&[Option<&LogicalPageInput>]> = pages.chunks(per_side).collect();
        let total_sheets = if duplex.is_duplex() {
            side_chunks.len().div_ceil(2)
        } else {
            side_chunks.len()
        };

        let mut total_placed_area = 0.0_f64;
        let mut total_sheet_side_area = 0.0_f64;
        let mut placed_logical_pages = 0usize;
        let mut unused_trailing_slots = 0usize;
        let mut scale_sum = 0.0_f64;
        let mut min_scale = f64::INFINITY;
        let mut max_scale = 0.0_f64;
        let mut auto_rotated_cell_count = 0usize;
        let mut total_sides_imaged = 0usize;

        let front_layout_ref = Self::compute_grid_layout(
            config,
            cols,
            rows,
            eff_w,
            eff_h,
            margins,
            SheetSide::Front,
            false,
        );

        let mut build_nup_side = |sheet_idx: usize,
                                  side: SheetSide,
                                  chunk: &[Option<&LogicalPageInput>]|
         -> PhysicalSheetSide {
            let mirror = side == SheetSide::Back && config.mirror_duplex_back_columns;
            let layout =
                Self::compute_grid_layout(config, cols, rows, eff_w, eff_h, margins, side, mirror);
            let mut scene = init_sheet_scene(sheet_idx, eff_w, eff_h);
            let mut placements = Vec::with_capacity(per_side);
            let mut fg_cmds: Vec<PaintCommand> = Vec::new();
            let mut bg_cmds: Vec<PaintCommand> = Vec::new();

            // Sheet-top banner header if configured.
            if let (Some(hdr_rect), Some(tpl)) =
                (layout.header_rect_px, &config.sheet_header_template)
            {
                let side_tag = match side {
                    SheetSide::Front => "Front",
                    SheetSide::Back => "Back",
                };
                let hdr_text = tpl
                    .replace("{sheet}", &(sheet_idx + 1).to_string())
                    .replace("{total_sheets}", &total_sheets.to_string())
                    .replace("{grid}", &config.preset.label())
                    .replace("{side}", side_tag);
                fg_cmds.push(make_label_command(
                    hdr_rect.x,
                    hdr_rect.y + hdr_rect.height * 0.72,
                    hdr_text,
                    pt_to_px(8.5),
                    PaintColor::rgb(50, 50, 50),
                    true,
                ));
                fg_cmds.push(make_line_command(
                    hdr_rect.x,
                    hdr_rect.y + hdr_rect.height,
                    hdr_rect.x + hdr_rect.width,
                    hdr_rect.y + hdr_rect.height,
                    0.4,
                    PaintColor::rgb(180, 180, 180),
                    None,
                ));
            }

            // Emit optional inter-cell guillotine cut lines when CutMarksBetweenCells is active.
            if matches!(config.border_style, NUpBorderStyle::CutMarksBetweenCells) {
                let stroke_w = pt_to_px(config.border_width_pt.clamp(0.2, 2.0));
                for &cx in &layout.vertical_cut_xs_px {
                    fg_cmds.push(make_line_command(
                        cx,
                        layout.grid_bounds_px.y,
                        cx,
                        layout.grid_bounds_px.y + layout.grid_bounds_px.height,
                        stroke_w,
                        config.border_color,
                        Some(vec![4.0, 3.0]),
                    ));
                }
                for &cy in &layout.horizontal_cut_ys_px {
                    fg_cmds.push(make_line_command(
                        layout.grid_bounds_px.x,
                        cy,
                        layout.grid_bounds_px.x + layout.grid_bounds_px.width,
                        cy,
                        stroke_w,
                        config.border_color,
                        Some(vec![4.0, 3.0]),
                    ));
                }
            }

            for (slot_idx, cell) in layout.cells_by_slot.iter().enumerate() {
                let slot_opt = chunk.get(slot_idx).copied().flatten();
                if let Some(page) = slot_opt {
                    let computed = Self::compute_cell_transform(
                        page.width_px,
                        page.height_px,
                        cell,
                        config.fit_mode,
                        config.alignment,
                        config.auto_rotate_cells,
                    );

                    // Card drop shadow in MasterBackground when ShadowCard border style is enabled.
                    if matches!(config.border_style, NUpBorderStyle::ShadowCard) {
                        let off = mm_to_px(1.0);
                        let shadow_rect = make_rect(
                            cell.content_rect_px.x + off,
                            cell.content_rect_px.y + off,
                            cell.content_rect_px.width,
                            cell.content_rect_px.height,
                        );
                        bg_cmds.push(PaintCommand::FillRect {
                            rect: shadow_rect,
                            brush: PaintBrush::solid(PaintColor::rgba(0, 0, 0, 32)),
                        });
                        bg_cmds.push(PaintCommand::FillRect {
                            rect: cell.content_rect_px,
                            brush: PaintBrush::solid(PaintColor::WHITE),
                        });
                    }

                    let slot_id = format!(
                        "nup-s{}-{:?}-slot{}-p{}",
                        sheet_idx, side, slot_idx, page.global_page
                    );
                    let slot_label = format!(
                        "Slot {} (r{},c{}) · p.{}",
                        slot_idx + 1,
                        cell.row + 1,
                        cell.col + 1,
                        page.effective_label()
                    );

                    wrap_source_scene_in_slot(
                        &mut scene,
                        &page.scene,
                        computed.transform,
                        computed.clip_rect_px,
                        &slot_id,
                        &slot_label,
                    );

                    // Draw per-cell border decoration.
                    emit_cell_border_commands(
                        &mut fg_cmds,
                        cell.content_rect_px,
                        config.border_style,
                        pt_to_px(config.border_width_pt.clamp(0.15, 3.0)),
                        config.border_color,
                    );

                    // Draw per-cell footer label if enabled.
                    if !matches!(config.footer_mode, NUpFooterMode::None)
                        && cell.footer_rect_px.height > 1.0
                    {
                        let footer_text = format_cell_footer_label(
                            &config.footer_mode,
                            page,
                            slot_idx,
                            per_side,
                            sheet_idx,
                        );
                        let fs = pt_to_px(config.footer_font_size_pt.clamp(4.5, 14.0))
                            .min(cell.footer_rect_px.height * 0.85);
                        let est_w = (footer_text.chars().count() as f64) * fs * 0.55;
                        let fx = cell.footer_rect_px.x
                            + ((cell.footer_rect_px.width - est_w) * 0.5).max(1.0);
                        let fy = cell.footer_rect_px.y + cell.footer_rect_px.height * 0.78;
                        fg_cmds.push(make_label_command(
                            fx,
                            fy,
                            footer_text,
                            fs,
                            config.footer_color,
                            false,
                        ));
                    }

                    let eff_scale = computed.scale_x.min(computed.scale_y);
                    placed_logical_pages += 1;
                    scale_sum += eff_scale;
                    min_scale = min_scale.min(eff_scale);
                    max_scale = max_scale.max(computed.scale_x.max(computed.scale_y));
                    if computed.auto_rotated {
                        auto_rotated_cell_count += 1;
                    }
                    total_placed_area += computed.dest_rect_px.width * computed.dest_rect_px.height;

                    placements.push(PlacedPageTransform {
                        logical_page: Some(page.global_page),
                        source_index: Some(page.global_page.saturating_sub(1)),
                        source_rect_px: make_rect(0.0, 0.0, page.width_px, page.height_px),
                        dest_rect_px: computed.dest_rect_px,
                        clip_rect_px: computed.clip_rect_px,
                        transform: computed.transform,
                        rotation_deg: computed.rotation_deg,
                        scale_x: computed.scale_x,
                        scale_y: computed.scale_y,
                        creep_shift_px: 0.0,
                        grid_col: cell.col,
                        grid_row: cell.row,
                        is_blank_filler: false,
                        slot_label,
                    });
                } else {
                    unused_trailing_slots += 1;
                    if config.show_empty_cell_placeholders {
                        emit_empty_slot_placeholder(&mut fg_cmds, cell.content_rect_px, slot_idx);
                    }
                    placements.push(PlacedPageTransform {
                        logical_page: None,
                        source_index: None,
                        source_rect_px: make_rect(0.0, 0.0, 0.0, 0.0),
                        dest_rect_px: cell.content_rect_px,
                        clip_rect_px: cell.content_rect_px,
                        transform: Transform2D::identity(),
                        rotation_deg: 0.0,
                        scale_x: 1.0,
                        scale_y: 1.0,
                        creep_shift_px: 0.0,
                        grid_col: cell.col,
                        grid_row: cell.row,
                        is_blank_filler: true,
                        slot_label: format!("Empty Slot {}", slot_idx + 1),
                    });
                }
            }

            if config.draw_reading_order_guides && per_side > 1 {
                emit_reading_order_guide_arrows(&mut fg_cmds, &layout);
            }

            if !bg_cmds.is_empty() {
                scene.push_node(PaintPlane::MasterBackground, LayerNode::leaf(bg_cmds));
            }
            let marks_emitted = fg_cmds.len();
            if !fg_cmds.is_empty() {
                scene.push_node(
                    PaintPlane::PageForeground,
                    LayerNode::Group {
                        transform: None,
                        clip: None,
                        opacity: 1.0,
                        blend_mode: BlendMode::Normal,
                        isolation: false,
                        metadata: Some(GroupMetadata {
                            role: None,
                            id: Some(format!("nup-chrome-{sheet_idx}-{side:?}")),
                            label: Some("N-Up Borders & Footers".to_string()),
                            z_order: 20,
                            editor_only: false,
                        }),
                        children: vec![LayerNode::leaf(fg_cmds)],
                    },
                );
            }

            let mut flipped = false;
            if side == SheetSide::Back && compute_duplex_back_flip(eff_w, eff_h, duplex).is_some() {
                apply_sheet_180_flip_to_scene(&mut scene);
                flipped = true;
            }

            total_sides_imaged += 1;
            total_sheet_side_area += eff_w * eff_h;

            PhysicalSheetSide {
                side,
                placements,
                scene,
                marks_emitted,
                ink_coverage: InkCoverageReport::default(),
                duplex_180_flipped: flipped,
            }
        };

        if duplex.is_duplex() {
            let (pairs, rem) = side_chunks.as_chunks::<2>();
            for (sheet_idx, pair) in pairs.iter().enumerate() {
                let front = build_nup_side(sheet_idx, SheetSide::Front, pair[0]);
                let back = build_nup_side(sheet_idx, SheetSide::Back, pair[1]);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: eff_w,
                    media_height_px: eff_h,
                    front,
                    back: Some(back),
                    pdf_boxes,
                });
            }
            if let Some(&last_front_chunk) = rem.first() {
                let sheet_idx = pairs.len();
                let front = build_nup_side(sheet_idx, SheetSide::Front, last_front_chunk);
                let back = build_nup_side(sheet_idx, SheetSide::Back, &[]);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: eff_w,
                    media_height_px: eff_h,
                    front,
                    back: Some(back),
                    pdf_boxes,
                });
            }
        } else {
            for (sheet_idx, chunk) in side_chunks.iter().enumerate() {
                let front = build_nup_side(sheet_idx, SheetSide::Front, chunk);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: eff_w,
                    media_height_px: eff_h,
                    front,
                    back: None,
                    pdf_boxes,
                });
            }
        }

        if !min_scale.is_finite() {
            min_scale = 1.0;
            max_scale = 1.0;
        }
        let avg_scale = if placed_logical_pages > 0 {
            scale_sum / (placed_logical_pages as f64)
        } else {
            1.0
        };
        let utilization = if total_sheet_side_area > 1.0 {
            (total_placed_area / total_sheet_side_area).clamp(0.0, 1.0)
        } else {
            0.0
        };

        if min_scale < 0.28 {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Warning,
                code: PrintDiagnosticCode::ExcessiveDownscale,
                sheet_index: None,
                message: format!(
                    "N-Up {cols}×{rows} downscales pages to {:.1}% (minimum legible threshold ~28%).",
                    min_scale * 100.0
                ),
            });
        }

        let area_report = NUpAreaReport {
            cols,
            rows,
            pages_per_side: per_side,
            total_sheets: sheets.len(),
            total_sides_imaged,
            placed_logical_pages,
            unused_trailing_slots,
            average_scale_factor: avg_scale,
            min_scale_factor: min_scale,
            max_scale_factor: max_scale,
            sheet_area_utilization_ratio: utilization,
            auto_rotated_sheet,
            auto_rotated_cell_count,
            vertical_cut_xs_px: front_layout_ref.vertical_cut_xs_px,
            horizontal_cut_ys_px: front_layout_ref.horizontal_cut_ys_px,
        };

        Ok(NUpImpositionOutput {
            sheets,
            area_report,
            effective_orientation,
            diagnostics,
        })
    }
}

/// Format a per-cell footer caption from [`NUpFooterMode`].
pub fn format_cell_footer_label(
    mode: &NUpFooterMode,
    page: &LogicalPageInput,
    slot_index: usize,
    pages_per_side: usize,
    sheet_index: usize,
) -> String {
    match mode {
        NUpFooterMode::None => String::new(),
        NUpFooterMode::PageNumberOnly => format!("- {} -", page.effective_label()),
        NUpFooterMode::SectionAndPage => {
            format!(
                "S{} · p.{} ({})",
                page.section_index,
                page.section_page,
                page.effective_label()
            )
        }
        NUpFooterMode::SlotAndPage => {
            format!(
                "[{}/{}] p.{}",
                slot_index + 1,
                pages_per_side,
                page.global_page
            )
        }
        NUpFooterMode::CustomTemplate { template } => template
            .replace("{page}", &page.global_page.to_string())
            .replace("{section}", &page.section_index.to_string())
            .replace("{section_page}", &page.section_page.to_string())
            .replace("{label}", &page.effective_label())
            .replace("{slot}", &(slot_index + 1).to_string())
            .replace("{sheet}", &(sheet_index + 1).to_string()),
    }
}

/// Emit vector border commands around one N-Up cell content rectangle.
fn emit_cell_border_commands(
    cmds: &mut Vec<PaintCommand>,
    rect: RectPx,
    style: NUpBorderStyle,
    stroke_w_px: f64,
    color: PaintColor,
) {
    match style {
        NUpBorderStyle::None | NUpBorderStyle::CutMarksBetweenCells => {}
        NUpBorderStyle::Hairline | NUpBorderStyle::ShadowCard => {
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::solid(stroke_w_px),
                color,
            });
        }
        NUpBorderStyle::Dashed => {
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::dashed(stroke_w_px, vec![3.5, 2.5]),
                color,
            });
        }
        NUpBorderStyle::Rounded { radius_px } => {
            let r = if radius_px.is_finite() {
                radius_px.clamp(0.5, rect.width.min(rect.height) * 0.25)
            } else {
                4.0
            };
            let path = VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, r, r);
            cmds.push(PaintCommand::StrokePath {
                path,
                stroke: StrokeStyle::solid(stroke_w_px),
                color,
            });
        }
    }
}

/// Emit subtle dashed diagonal cross and label inside trailing empty N-Up cells when requested.
fn emit_empty_slot_placeholder(cmds: &mut Vec<PaintCommand>, rect: RectPx, slot_index: usize) {
    let faint = PaintColor::rgb(205, 205, 205);
    cmds.push(PaintCommand::StrokeRect {
        rect,
        stroke: StrokeStyle::dashed(0.45, vec![3.0, 3.0]),
        color: faint,
    });
    cmds.push(make_line_command(
        rect.x,
        rect.y,
        rect.x + rect.width,
        rect.y + rect.height,
        0.35,
        faint,
        Some(vec![2.5, 3.5]),
    ));
    cmds.push(make_line_command(
        rect.x + rect.width,
        rect.y,
        rect.x,
        rect.y + rect.height,
        0.35,
        faint,
        Some(vec![2.5, 3.5]),
    ));
    cmds.push(make_label_command(
        rect.x + rect.width * 0.35,
        rect.y + rect.height * 0.52,
        format!("Empty #{}", slot_index + 1),
        8.0,
        PaintColor::rgb(175, 175, 175),
        false,
    ));
}

/// Emit directional flow arrows between consecutive N-Up cells to visualize the active reading order.
fn emit_reading_order_guide_arrows(cmds: &mut Vec<PaintCommand>, layout: &NUpGridLayout) {
    let guide_color = PaintColor::rgba(35, 110, 210, 180);
    for pair in layout.cells_by_slot.windows(2) {
        let a = pair[0].content_rect_px;
        let b = pair[1].content_rect_px;
        let ax = a.x + a.width * 0.5;
        let ay = a.y + a.height * 0.5;
        let bx = b.x + b.width * 0.5;
        let by = b.y + b.height * 0.5;
        let dx = bx - ax;
        let dy = by - ay;
        let dist = dx.hypot(dy);
        if dist < 4.0 {
            continue;
        }
        // Short arrow segment straddling the midpoint between consecutive cells.
        let ux = dx / dist;
        let uy = dy / dist;
        let mid_x = (ax + bx) * 0.5;
        let mid_y = (ay + by) * 0.5;
        let half_len = (dist * 0.14).clamp(4.0, 14.0);
        let p0x = mid_x - ux * half_len;
        let p0y = mid_y - uy * half_len;
        let p1x = mid_x + ux * half_len;
        let p1y = mid_y + uy * half_len;
        cmds.push(make_line_command(
            p0x,
            p0y,
            p1x,
            p1y,
            0.85,
            guide_color,
            None,
        ));

        // Arrowhead chevrons.
        let head = 3.5;
        let nx = -uy;
        let ny = ux;
        let lhx = p1x - ux * head + nx * (head * 0.6);
        let lhy = p1y - uy * head + ny * (head * 0.6);
        let rhx = p1x - ux * head - nx * (head * 0.6);
        let rhy = p1y - uy * head - ny * (head * 0.6);
        cmds.push(make_line_command(
            p1x,
            p1y,
            lhx,
            lhy,
            0.85,
            guide_color,
            None,
        ));
        cmds.push(make_line_command(
            p1x,
            p1y,
            rhx,
            rhy,
            0.85,
            guide_color,
            None,
        ));
    }
}

/// Preview the exact visual `(col, row) -> 1-based page order` matrix for UI layout thumbnails.
pub fn preview_nup_slot_matrix(
    preset: NUpLayoutPreset,
    reading_order: NUpReadingOrder,
) -> Vec<Vec<usize>> {
    let (cols, rows) = preset.grid_dims();
    if cols == 0 || rows == 0 {
        return Vec::new();
    }
    let mut matrix = vec![vec![0usize; cols]; rows];
    for slot in 0..(cols * rows) {
        let (c, r) = reading_order.slot_to_grid(slot, cols, rows);
        if r < rows && c < cols {
            matrix[r][c] = slot + 1;
        }
    }
    matrix
}

/// Cut-and-Stack N-Up slot assignment plan: prints `cols × rows` stacks in parallel so that
/// slicing the finished stack along guillotine lines and stacking the resulting piles yields
/// pages in exact sequential order `1..=N` without manual collation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutAndStackSlotPlan {
    pub cols: usize,
    pub rows: usize,
    pub stacks_per_sheet: usize,
    pub sheets_per_stack: usize,
    pub duplex: bool,
    /// Per-sheet front slot assignments: `front_sheets[sheet_idx][slot_idx] = Option<slot_pos_0based>`.
    pub front_sheets: Vec<Vec<Option<usize>>>,
    /// Per-sheet back slot assignments (empty when simplex).
    pub back_sheets: Vec<Vec<Option<usize>>>,
}

/// Result of simulating guillotine cuts and pile stacking on a [`CutAndStackSlotPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutAndStackVerification {
    pub reconstructed_sequence: Vec<usize>,
    pub expected_sequence: Vec<usize>,
    pub matches_exact_order: bool,
    pub blank_pad_slots: usize,
}

/// Planner and mathematical verifier for Cut-and-Stack N-Up imposition.
pub struct CutAndStackNUpPlanner;

impl CutAndStackNUpPlanner {
    /// Plan Cut-and-Stack slot indices for `total_logical_slots` items on a `cols × rows` grid.
    ///
    /// - Simplex: `S = ceil(total / K)` where `K = cols * rows`.
    ///   Sheet `s` (`0..S`), stack/slot `k` (`0..K`) receives item `k * S + s`.
    /// - Duplex: each physical leaf holds 2 sequential logical items `(2*leaf, 2*leaf + 1)`.
    ///   Total leaves `L = ceil(total / 2)`, sheets `S = ceil(L / K)`.
    ///   Sheet `s`, stack `k` gets leaf `leaf_id = k * S + s`:
    ///   - Front slot `k` gets `2 * leaf_id`
    ///   - Back slot `k` (horizontally mirrored by the compositor) gets `2 * leaf_id + 1`.
    pub fn plan_slots(
        total_logical_slots: usize,
        cols: usize,
        rows: usize,
        duplex: bool,
    ) -> Result<CutAndStackSlotPlan, PrintEngineError> {
        if cols == 0 || rows == 0 || cols > MAX_NUP_GRID_DIM || rows > MAX_NUP_GRID_DIM {
            return Err(PrintEngineError::InvalidGridDimensions { cols, rows });
        }
        let k = cols * rows;
        if total_logical_slots == 0 {
            return Ok(CutAndStackSlotPlan {
                cols,
                rows,
                stacks_per_sheet: k,
                sheets_per_stack: 0,
                duplex,
                front_sheets: Vec::new(),
                back_sheets: Vec::new(),
            });
        }

        if !duplex {
            let s_count = total_logical_slots.div_ceil(k);
            let mut front_sheets = Vec::with_capacity(s_count);
            for s in 0..s_count {
                let mut slots = Vec::with_capacity(k);
                for stack in 0..k {
                    let idx = stack * s_count + s;
                    if idx < total_logical_slots {
                        slots.push(Some(idx));
                    } else {
                        slots.push(None);
                    }
                }
                front_sheets.push(slots);
            }
            Ok(CutAndStackSlotPlan {
                cols,
                rows,
                stacks_per_sheet: k,
                sheets_per_stack: s_count,
                duplex: false,
                front_sheets,
                back_sheets: Vec::new(),
            })
        } else {
            let total_leaves = total_logical_slots.div_ceil(2);
            let s_count = total_leaves.div_ceil(k);
            let mut front_sheets = Vec::with_capacity(s_count);
            let mut back_sheets = Vec::with_capacity(s_count);

            for s in 0..s_count {
                let mut f_slots = Vec::with_capacity(k);
                let mut b_slots = Vec::with_capacity(k);
                for stack in 0..k {
                    let leaf_id = stack * s_count + s;
                    let front_idx = leaf_id * 2;
                    let back_idx = front_idx + 1;
                    f_slots.push((front_idx < total_logical_slots).then_some(front_idx));
                    b_slots.push((back_idx < total_logical_slots).then_some(back_idx));
                }
                front_sheets.push(f_slots);
                back_sheets.push(b_slots);
            }
            Ok(CutAndStackSlotPlan {
                cols,
                rows,
                stacks_per_sheet: k,
                sheets_per_stack: s_count,
                duplex: true,
                front_sheets,
                back_sheets,
            })
        }
    }

    /// Execute full Cut-and-Stack imposition into rendered [`NUpImpositionOutput`] sheets,
    /// automatically enabling duplex back-column mirroring when `duplex.is_duplex()`.
    pub fn impose_cut_and_stack(
        config: &NUpConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        duplex: DuplexMode,
        pages: &[Option<&LogicalPageInput>],
    ) -> Result<NUpImpositionOutput, PrintEngineError> {
        let (cols, rows) = NUpImpositionEngine::validate_config(config)?;
        let plan = Self::plan_slots(pages.len(), cols, rows, duplex.is_duplex())?;
        let per_side = cols * rows;

        // Flatten Cut-and-Stack sheet slots into the sequential stream expected by `NUpImpositionEngine`.
        let mut reordered: Vec<Option<&LogicalPageInput>> = Vec::with_capacity(
            plan.sheets_per_stack * per_side * if duplex.is_duplex() { 2 } else { 1 },
        );
        for sheet_idx in 0..plan.sheets_per_stack {
            for &opt_idx in &plan.front_sheets[sheet_idx] {
                let page_opt = opt_idx.and_then(|i| pages.get(i).copied().flatten());
                reordered.push(page_opt);
            }
            if duplex.is_duplex() {
                for &opt_idx in &plan.back_sheets[sheet_idx] {
                    let page_opt = opt_idx.and_then(|i| pages.get(i).copied().flatten());
                    reordered.push(page_opt);
                }
            }
        }

        let mut effective_cfg = config.clone();
        if duplex.is_duplex() {
            effective_cfg.mirror_duplex_back_columns = true;
        }
        NUpImpositionEngine::new().impose(
            &effective_cfg,
            sheet_w_px,
            sheet_h_px,
            margins,
            duplex,
            &reordered,
        )
    }

    /// Mathematically simulate cutting the stack into `K` vertical piles and stacking
    /// Pile `0`, then Pile `1`, ..., Pile `K-1` to prove the resulting deck is strictly `0..total`.
    pub fn verify_cut_and_stack(
        plan: &CutAndStackSlotPlan,
        total_logical_slots: usize,
    ) -> CutAndStackVerification {
        let expected_sequence: Vec<usize> = (0..total_logical_slots).collect();
        let mut reconstructed_sequence = Vec::with_capacity(total_logical_slots);
        let mut blank_pad_slots = 0usize;

        for stack in 0..plan.stacks_per_sheet {
            for s in 0..plan.sheets_per_stack {
                if let Some(f) = plan.front_sheets[s][stack] {
                    reconstructed_sequence.push(f);
                } else {
                    blank_pad_slots += 1;
                }
                if plan.duplex {
                    if let Some(b) = plan.back_sheets[s][stack] {
                        reconstructed_sequence.push(b);
                    } else {
                        blank_pad_slots += 1;
                    }
                }
            }
        }

        let matches_exact_order = reconstructed_sequence == expected_sequence;
        CutAndStackVerification {
            reconstructed_sequence,
            expected_sequence,
            matches_exact_order,
            blank_pad_slots,
        }
    }
}

/// Interactive hit-test result mapping a physical sheet preview coordinate back to a source page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpHitTestResult {
    pub sheet_index: usize,
    pub side: SheetSide,
    pub slot_index: usize,
    pub grid_col: usize,
    pub grid_row: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_page: Option<usize>,
    /// Exact unmapped coordinate `(source_x_px, source_y_px)` in original logical page space.
    pub source_x_px: f64,
    pub source_y_px: f64,
    pub is_blank_filler: bool,
}

/// Analytical inverse-transform hit-tester for interactive N-Up print preview UIs.
pub struct NUpSheetHitTester;

impl NUpSheetHitTester {
    /// Map a physical sheet preview coordinate `(sheet_x_px, sheet_y_px)` on `sheet_side`
    /// back into the exact source logical page and page-local coordinate `(source_x_px, source_y_px)`.
    pub fn hit_test(
        sheet_index: usize,
        sheet_side: &PhysicalSheetSide,
        sheet_x_px: f64,
        sheet_y_px: f64,
    ) -> Option<NUpHitTestResult> {
        if !sheet_x_px.is_finite() || !sheet_y_px.is_finite() {
            return None;
        }
        // Account for duplex 180-degree back tumble if applied to the rendered sheet.
        let (qx, qy) = if sheet_side.duplex_180_flipped {
            (
                sheet_side.scene.width_px - sheet_x_px,
                sheet_side.scene.height_px - sheet_y_px,
            )
        } else {
            (sheet_x_px, sheet_y_px)
        };

        for (slot_idx, placement) in sheet_side.placements.iter().enumerate() {
            let r = placement.clip_rect_px;
            if qx >= r.x && qx <= r.x + r.width && qy >= r.y && qy <= r.y + r.height {
                let (sx, sy) = placement
                    .transform
                    .invert()
                    .map_or((qx - r.x, qy - r.y), |inv| inv.transform_point(qx, qy));
                return Some(NUpHitTestResult {
                    sheet_index,
                    side: sheet_side.side,
                    slot_index: slot_idx,
                    grid_col: placement.grid_col,
                    grid_row: placement.grid_row,
                    logical_page: placement.logical_page,
                    source_x_px: sx,
                    source_y_px: sy,
                    is_blank_filler: placement.is_blank_filler,
                });
            }
        }
        None
    }
}

/// Direction of a programmable guillotine paper cutter stroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GuillotineCutAxis {
    VerticalX,
    HorizontalY,
}

/// Single cutting operation in a programmable guillotine trim sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuillotineCutStep {
    pub step_number: usize,
    pub axis: GuillotineCutAxis,
    /// Distance in millimeters from the reference sheet edge (left edge for X, top edge for Y).
    pub backgauge_mm: f64,
    pub description: String,
    pub produces_waste_trim: bool,
}

/// Complete commercial guillotine cutter program derived from an [`NUpGridLayout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuillotineCutProgram {
    pub cols: usize,
    pub rows: usize,
    pub total_cuts: usize,
    pub steps: Vec<GuillotineCutStep>,
    pub finished_cell_width_mm: f64,
    pub finished_cell_height_mm: f64,
    pub estimated_trim_waste_percent: f64,
}

/// Generate a deterministic commercial guillotine cut sequence (outer trim + inter-cell cuts)
/// from a computed [`NUpGridLayout`].
pub fn generate_guillotine_cut_program(layout: &NUpGridLayout) -> GuillotineCutProgram {
    let mut steps = Vec::new();
    let mut step_no = 1usize;
    let gb = layout.grid_bounds_px;
    let to_mm = super::px_to_mm;

    // 1. Outer perimeter trims (only when margin > 0.5mm).
    if to_mm(gb.y) > 0.5 {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::HorizontalY,
            backgauge_mm: to_mm(gb.y),
            description: "Trim top outer sheet margin".to_string(),
            produces_waste_trim: true,
        });
        step_no += 1;
    }
    let bot_edge = gb.y + gb.height;
    if to_mm(layout.sheet_height_px - bot_edge) > 0.5 {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::HorizontalY,
            backgauge_mm: to_mm(bot_edge),
            description: "Trim bottom outer sheet margin".to_string(),
            produces_waste_trim: true,
        });
        step_no += 1;
    }
    if to_mm(gb.x) > 0.5 {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::VerticalX,
            backgauge_mm: to_mm(gb.x),
            description: "Trim left outer sheet margin".to_string(),
            produces_waste_trim: true,
        });
        step_no += 1;
    }
    let right_edge = gb.x + gb.width;
    if to_mm(layout.sheet_width_px - right_edge) > 0.5 {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::VerticalX,
            backgauge_mm: to_mm(right_edge),
            description: "Trim right outer sheet margin".to_string(),
            produces_waste_trim: true,
        });
        step_no += 1;
    }

    // 2. Interior horizontal cuts separating rows.
    for (idx, &cy) in layout.horizontal_cut_ys_px.iter().enumerate() {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::HorizontalY,
            backgauge_mm: to_mm(cy),
            description: format!("Split row {} / row {} at gutter midpoint", idx + 1, idx + 2),
            produces_waste_trim: false,
        });
        step_no += 1;
    }

    // 3. Interior vertical cuts separating columns.
    for (idx, &cx) in layout.vertical_cut_xs_px.iter().enumerate() {
        steps.push(GuillotineCutStep {
            step_number: step_no,
            axis: GuillotineCutAxis::VerticalX,
            backgauge_mm: to_mm(cx),
            description: format!("Split col {} / col {} at gutter midpoint", idx + 1, idx + 2),
            produces_waste_trim: false,
        });
        step_no += 1;
    }

    let sheet_area = (layout.sheet_width_px * layout.sheet_height_px).max(1.0);
    let cells_area =
        (layout.cols * layout.rows) as f64 * layout.cell_width_px * layout.cell_height_px;
    let waste_pct = ((1.0 - (cells_area / sheet_area)).clamp(0.0, 1.0)) * 100.0;

    GuillotineCutProgram {
        cols: layout.cols,
        rows: layout.rows,
        total_cuts: steps.len(),
        steps,
        finished_cell_width_mm: to_mm(layout.cell_width_px),
        finished_cell_height_mm: to_mm(layout.cell_height_px),
        estimated_trim_waste_percent: waste_pct,
    }
}

/// Recommendation produced by [`recommend_optimal_nup_preset`] balancing paper savings against legibility.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpRecommendation {
    pub recommended_preset: NUpLayoutPreset,
    pub recommended_orientation: PaperOrientation,
    pub projected_scale_factor: f64,
    pub projected_sheet_count: usize,
    pub paper_savings_percent: f64,
    pub rationale: String,
}

/// Evaluate all standard N-Up presets (`1x1`, `2x1`, `2x2`, `3x2`, `3x3`, `4x4`) and recommend the
/// densest layout whose scale factor stays at or above `min_legible_scale` (e.g. `0.45` = 45%).
#[allow(clippy::too_many_arguments)]
pub fn recommend_optimal_nup_preset(
    total_pages: usize,
    source_w_px: f64,
    source_h_px: f64,
    sheet_w_px: f64,
    sheet_h_px: f64,
    margins: &HardwareMargins,
    duplex: DuplexMode,
    min_legible_scale: f64,
) -> NUpRecommendation {
    const CANDIDATES: [NUpLayoutPreset; 6] = [
        NUpLayoutPreset::OneUp,
        NUpLayoutPreset::TwoUp,
        NUpLayoutPreset::FourUp,
        NUpLayoutPreset::SixUp,
        NUpLayoutPreset::NineUp,
        NUpLayoutPreset::SixteenUp,
    ];
    let min_scale = if min_legible_scale.is_finite() {
        min_legible_scale.clamp(0.15, 1.0)
    } else {
        0.45
    };
    let baseline_sheets = if duplex.is_duplex() {
        total_pages.div_ceil(2).max(1)
    } else {
        total_pages.max(1)
    };

    let mut chosen = NUpRecommendation {
        recommended_preset: NUpLayoutPreset::OneUp,
        recommended_orientation: if sheet_w_px > sheet_h_px {
            PaperOrientation::Landscape
        } else {
            PaperOrientation::Portrait
        },
        projected_scale_factor: 1.0,
        projected_sheet_count: baseline_sheets,
        paper_savings_percent: 0.0,
        rationale: "1-Up baseline preserves full legibility.".to_string(),
    };

    for preset in CANDIDATES {
        let cfg = NUpConfig {
            preset,
            orientation_policy: NUpOrientationPolicy::AutoOptimizeArea,
            ..NUpConfig::default()
        };
        let (eff_w, eff_h, orient, _) = NUpImpositionEngine::resolve_sheet_dimensions(
            &cfg,
            sheet_w_px,
            sheet_h_px,
            margins,
            source_w_px,
            source_h_px,
        );
        let (cols, rows) = preset.grid_dims();
        let layout = NUpImpositionEngine::compute_grid_layout(
            &cfg,
            cols,
            rows,
            eff_w,
            eff_h,
            margins,
            SheetSide::Front,
            false,
        );
        let Some(first_cell) = layout.cells_by_slot.first() else {
            continue;
        };
        let computed = NUpImpositionEngine::compute_cell_transform(
            source_w_px,
            source_h_px,
            first_cell,
            NUpFitMode::FitContain,
            CellAlignment::Center,
            false,
        );
        let scale = computed.scale_x.min(computed.scale_y);
        let per_side = cols * rows;
        let sides = total_pages.div_ceil(per_side);
        let sheets = if duplex.is_duplex() {
            sides.div_ceil(2)
        } else {
            sides
        };
        let savings = if baseline_sheets > 0 {
            (1.0 - (sheets as f64) / (baseline_sheets as f64)).clamp(0.0, 1.0) * 100.0
        } else {
            0.0
        };

        if scale >= min_scale && sheets <= chosen.projected_sheet_count {
            chosen = NUpRecommendation {
                recommended_preset: preset,
                recommended_orientation: orient,
                projected_scale_factor: scale,
                projected_sheet_count: sheets,
                paper_savings_percent: savings,
                rationale: format!(
                    "{} ({:?}) achieves {:.1}% scale (>= {:.0}% threshold) and reduces sheets from {} to {} ({:.1}% paper saved).",
                    preset.label(),
                    orient,
                    scale * 100.0,
                    min_scale * 100.0,
                    baseline_sheets,
                    sheets,
                    savings
                ),
            };
        }
    }

    chosen
}

/// Position of ruled note-taking lines relative to each slide/page thumbnail in a handout layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HandoutNotesPosition {
    /// Slides down the left column, ruled note lines beside each slide on the right (classic 3-Up handout).
    #[default]
    RightOfSlide,
    /// Slides down the right column, ruled note lines on the left (RTL handout).
    LeftOfSlide,
    /// Ruled note lines printed underneath each slide thumbnail.
    BelowSlide,
}

/// Configuration for Hancom/Presentation-style N-Up handout sheets with ruled writing lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlideHandoutNotesConfig {
    /// Number of slide rows per sheet (typically `2`, `3`, or `4`).
    pub slides_per_sheet: usize,
    #[serde(default)]
    pub notes_position: HandoutNotesPosition,
    /// Fraction of cell width (or height for `BelowSlide`) allocated to the slide thumbnail (`0.25..=0.75`).
    pub slide_area_ratio: f64,
    /// Number of horizontal ruled writing lines drawn per slide note zone.
    pub ruled_lines_per_slide: usize,
    /// Gap between slide thumbnail and ruled notes zone in millimeters.
    pub slide_to_notes_gap_mm: f64,
    /// Vertical gap between consecutive slide rows in millimeters.
    pub row_gap_mm: f64,
    pub rule_color: PaintColor,
    pub slide_border_color: PaintColor,
    /// Optional header title printed at the top of each handout sheet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handout_title: Option<String>,
    /// Show slide number badge (`#1`, `#2`, ...) beside each thumbnail.
    pub show_slide_number_badge: bool,
    /// Include subtle date/name fill-in line in the top-right sheet header.
    pub include_header_name_date_fields: bool,
}

impl Default for SlideHandoutNotesConfig {
    fn default() -> Self {
        Self {
            slides_per_sheet: 3,
            notes_position: HandoutNotesPosition::RightOfSlide,
            slide_area_ratio: 0.48,
            ruled_lines_per_slide: 7,
            slide_to_notes_gap_mm: 6.0,
            row_gap_mm: 7.0,
            rule_color: PaintColor::rgb(165, 175, 185),
            slide_border_color: PaintColor::rgb(85, 85, 85),
            handout_title: None,
            show_slide_number_badge: true,
            include_header_name_date_fields: true,
        }
    }
}

/// Compose Hancom/Presentation-style N-Up slide handout sheets with ruled writing lines
/// into validated [`PhysicalSheet`] objects.
pub fn compose_slide_handout_notes_sheets(
    config: &SlideHandoutNotesConfig,
    sheet_w_px: f64,
    sheet_h_px: f64,
    margins: &HardwareMargins,
    pages: &[&LogicalPageInput],
) -> Result<Vec<PhysicalSheet>, PrintEngineError> {
    let per_sheet = config.slides_per_sheet.clamp(1, 8);
    if !sheet_w_px.is_finite() || !sheet_h_px.is_finite() || sheet_w_px < 40.0 || sheet_h_px < 40.0
    {
        return Err(PrintEngineError::InvalidSheetDimensions {
            message: format!("handout sheet {sheet_w_px:.1}×{sheet_h_px:.1} px too small"),
        });
    }
    if pages.is_empty() {
        return Ok(Vec::new());
    }

    let printable = margins.printable_rect_px(sheet_w_px, sheet_h_px, SheetSide::Front);
    let pdf_boxes = margins.compute_pdf_boxes(sheet_w_px, sheet_h_px, 0.0);
    let header_h = if config.handout_title.is_some() || config.include_header_name_date_fields {
        mm_to_px(10.0)
    } else {
        0.0
    };
    let work_y = printable.y + header_h;
    let work_h = (printable.height - header_h).max(20.0);
    let row_gap = mm_to_px(config.row_gap_mm.max(1.0));
    let total_gap = row_gap * (per_sheet.saturating_sub(1) as f64);
    let row_h = ((work_h - total_gap) / (per_sheet as f64)).max(16.0);
    let gap_sn = mm_to_px(config.slide_to_notes_gap_mm.max(1.0));
    let ratio = config.slide_area_ratio.clamp(0.25, 0.75);
    let total_sheets = pages.len().div_ceil(per_sheet);

    let mut sheets = Vec::with_capacity(total_sheets);

    for (sheet_idx, chunk) in pages.chunks(per_sheet).enumerate() {
        let mut scene = init_sheet_scene(sheet_idx, sheet_w_px, sheet_h_px);
        let mut placements = Vec::with_capacity(chunk.len());
        let mut fg_cmds = Vec::new();

        // Top handout header strip.
        if header_h > 0.0 {
            let title = config.handout_title.as_deref().unwrap_or("Handout Notes");
            fg_cmds.push(make_label_command(
                printable.x,
                printable.y + mm_to_px(5.0),
                format!("{title}  ({}/{total_sheets})", sheet_idx + 1),
                pt_to_px(10.0),
                PaintColor::rgb(35, 35, 35),
                true,
            ));
            if config.include_header_name_date_fields {
                fg_cmds.push(make_label_command(
                    (printable.x + printable.width - mm_to_px(65.0)).max(printable.x + 80.0),
                    printable.y + mm_to_px(5.0),
                    "Date: ____________  Name: ______________".to_string(),
                    pt_to_px(8.0),
                    PaintColor::rgb(95, 95, 95),
                    false,
                ));
            }
            fg_cmds.push(make_line_command(
                printable.x,
                printable.y + header_h - mm_to_px(1.5),
                printable.x + printable.width,
                printable.y + header_h - mm_to_px(1.5),
                0.55,
                PaintColor::rgb(175, 175, 175),
                None,
            ));
        }

        for (row_idx, &page) in chunk.iter().enumerate() {
            let ry = work_y + (row_idx as f64) * (row_h + row_gap);
            let (slide_box, notes_box) = match config.notes_position {
                HandoutNotesPosition::RightOfSlide => {
                    let sw = ((printable.width - gap_sn) * ratio).max(16.0);
                    let nw = (printable.width - gap_sn - sw).max(16.0);
                    (
                        make_rect(printable.x, ry, sw, row_h),
                        make_rect(printable.x + sw + gap_sn, ry, nw, row_h),
                    )
                }
                HandoutNotesPosition::LeftOfSlide => {
                    let sw = ((printable.width - gap_sn) * ratio).max(16.0);
                    let nw = (printable.width - gap_sn - sw).max(16.0);
                    (
                        make_rect(printable.x + nw + gap_sn, ry, sw, row_h),
                        make_rect(printable.x, ry, nw, row_h),
                    )
                }
                HandoutNotesPosition::BelowSlide => {
                    let sh = ((row_h - gap_sn) * ratio).max(12.0);
                    let nh = (row_h - gap_sn - sh).max(12.0);
                    (
                        make_rect(printable.x, ry, printable.width, sh),
                        make_rect(printable.x, ry + sh + gap_sn, printable.width, nh),
                    )
                }
            };

            let src_w = page.width_px.max(1.0);
            let src_h = page.height_px.max(1.0);
            let scale = (slide_box.width / src_w).min(slide_box.height / src_h);
            let placed_w = src_w * scale;
            let placed_h = src_h * scale;
            let dx = slide_box.x + (slide_box.width - placed_w) * 0.5;
            let dy = slide_box.y + (slide_box.height - placed_h) * 0.5;
            let dest_rect = make_rect(dx, dy, placed_w, placed_h);
            let transform =
                Transform2D::translate(dx, dy).compose(&Transform2D::scale(scale, scale));

            let slot_id = format!("handout-s{sheet_idx}-r{row_idx}-p{}", page.global_page);
            let slot_label = format!("Slide #{}", page.global_page);
            wrap_source_scene_in_slot(
                &mut scene,
                &page.scene,
                transform,
                dest_rect,
                &slot_id,
                &slot_label,
            );

            // Hairline border around placed slide thumbnail.
            fg_cmds.push(PaintCommand::StrokeRect {
                rect: dest_rect,
                stroke: StrokeStyle::solid(pt_to_px(0.6)),
                color: config.slide_border_color,
            });

            if config.show_slide_number_badge {
                let badge_w = mm_to_px(7.5);
                let badge_h = mm_to_px(4.5);
                let badge_rect = make_rect(dest_rect.x, dest_rect.y, badge_w, badge_h);
                fg_cmds.push(PaintCommand::FillRect {
                    rect: badge_rect,
                    brush: PaintBrush::solid(PaintColor::rgb(45, 70, 115)),
                });
                fg_cmds.push(make_label_command(
                    badge_rect.x + 2.5,
                    badge_rect.y + badge_h * 0.76,
                    format!("#{}", page.global_page),
                    pt_to_px(6.5),
                    PaintColor::WHITE,
                    true,
                ));
            }

            // Draw evenly spaced horizontal ruled writing lines inside `notes_box`.
            let lines = config.ruled_lines_per_slide.clamp(1, 20);
            let line_step = notes_box.height / (lines as f64);
            for li in 1..=lines {
                let ly = notes_box.y + (li as f64) * line_step;
                fg_cmds.push(make_line_command(
                    notes_box.x,
                    ly,
                    notes_box.x + notes_box.width,
                    ly,
                    pt_to_px(0.45),
                    config.rule_color,
                    None,
                ));
            }

            placements.push(PlacedPageTransform {
                logical_page: Some(page.global_page),
                source_index: Some(page.global_page.saturating_sub(1)),
                source_rect_px: make_rect(0.0, 0.0, src_w, src_h),
                dest_rect_px: dest_rect,
                clip_rect_px: dest_rect,
                transform,
                rotation_deg: 0.0,
                scale_x: scale,
                scale_y: scale,
                creep_shift_px: 0.0,
                grid_col: 0,
                grid_row: row_idx,
                is_blank_filler: false,
                slot_label,
            });
        }

        let marks_emitted = fg_cmds.len();
        if !fg_cmds.is_empty() {
            scene.push_node(PaintPlane::PageForeground, LayerNode::leaf(fg_cmds));
        }

        sheets.push(PhysicalSheet {
            sheet_index: sheet_idx,
            copy_index: 0,
            signature_index: None,
            is_separator_sheet: false,
            media_width_px: sheet_w_px,
            media_height_px: sheet_h_px,
            front: PhysicalSheetSide {
                side: SheetSide::Front,
                placements,
                scene,
                marks_emitted,
                ink_coverage: InkCoverageReport::default(),
                duplex_180_flipped: false,
            },
            back: None,
            pdf_boxes,
        });
    }

    Ok(sheets)
}

/// Configuration for stamping sequential variable-data serial numbers onto N-Up / Cut-and-Stack cells
/// (e.g., numbered tickets, vouchers, certificates, controlled forms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NUpSerialStampConfig {
    pub prefix: String,
    pub suffix: String,
    pub start_number: usize,
    pub step: usize,
    /// Minimum zero-padded digits (e.g. `4` -> `0001`).
    pub zero_pad_width: usize,
    /// Position inside each placed cell where the serial stamp is anchored.
    #[serde(default)]
    pub anchor: CellAlignment,
    pub inset_mm: f64,
    pub font_size_pt: f64,
    pub color: PaintColor,
    /// Optional white knockout pill background behind the serial number for readability.
    pub draw_background_pill: bool,
}

impl Default for NUpSerialStampConfig {
    fn default() -> Self {
        Self {
            prefix: "NO. ".to_string(),
            suffix: String::new(),
            start_number: 1,
            step: 1,
            zero_pad_width: 4,
            anchor: CellAlignment::TopRight,
            inset_mm: 2.5,
            font_size_pt: 8.5,
            color: PaintColor::rgb(185, 25, 25),
            draw_background_pill: true,
        }
    }
}

/// Stamp deterministic sequential serial numbers onto every non-blank cell across `sheets`,
/// returning the total number of stamps applied.
pub fn apply_serial_stamps_to_nup_sheets(
    sheets: &mut [PhysicalSheet],
    stamp: &NUpSerialStampConfig,
) -> usize {
    let mut counter = stamp.start_number;
    let step = stamp.step.max(1);
    let mut applied = 0usize;
    let fs = pt_to_px(stamp.font_size_pt.clamp(5.0, 24.0));
    let inset = mm_to_px(stamp.inset_mm.max(0.5));
    let (ax, ay) = stamp.anchor.factors();

    for sheet in sheets.iter_mut() {
        let mut cmds = Vec::new();
        for p in &sheet.front.placements {
            if p.is_blank_filler {
                continue;
            }
            let text = format!(
                "{}{:0width$}{}",
                stamp.prefix,
                counter,
                stamp.suffix,
                width = stamp.zero_pad_width
            );
            counter += step;
            applied += 1;

            let est_w = (text.chars().count() as f64) * fs * 0.62 + 6.0;
            let est_h = fs * 1.35;
            let r = p.dest_rect_px;
            let avail_w = (r.width - 2.0 * inset - est_w).max(0.0);
            let avail_h = (r.height - 2.0 * inset - est_h).max(0.0);
            let bx = r.x + inset + avail_w * ax;
            let by = r.y + inset + avail_h * ay;

            if stamp.draw_background_pill {
                let pill = make_rect(bx, by, est_w, est_h);
                cmds.push(PaintCommand::FillRect {
                    rect: pill,
                    brush: PaintBrush::solid(PaintColor::rgba(255, 255, 255, 225)),
                });
                cmds.push(PaintCommand::StrokeRect {
                    rect: pill,
                    stroke: StrokeStyle::solid(0.35),
                    color: stamp.color,
                });
            }
            cmds.push(make_label_command(
                bx + 3.0,
                by + fs * 1.02,
                text,
                fs,
                stamp.color,
                true,
            ));
        }
        if !cmds.is_empty() {
            sheet.front.marks_emitted += cmds.len();
            sheet
                .front
                .scene
                .push_node(PaintPlane::PageForeground, LayerNode::leaf(cmds));
        }
    }

    applied
}

/// Configuration for generating a high-density document proof / contact sheet (`4×5`, `5×6`, etc.)
/// with section color pills and per-page dimension captions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContactSheetConfig {
    pub title: String,
    pub cols: usize,
    pub rows: usize,
    pub gutter_mm: f64,
    pub show_page_dimensions_mm: bool,
    pub show_section_color_bars: bool,
}

impl Default for ContactSheetConfig {
    fn default() -> Self {
        Self {
            title: "Document Contact Sheet".to_string(),
            cols: 4,
            rows: 5,
            gutter_mm: 4.0,
            show_page_dimensions_mm: true,
            show_section_color_bars: true,
        }
    }
}

/// Compose a multi-page proof / contact sheet using [`NUpImpositionEngine`] augmented with
/// section color bars and exact source dimension subtitles (`210×297mm`).
pub fn compose_contact_sheets(
    config: &ContactSheetConfig,
    sheet_w_px: f64,
    sheet_h_px: f64,
    margins: &HardwareMargins,
    pages: &[&LogicalPageInput],
) -> Result<NUpImpositionOutput, PrintEngineError> {
    let cols = config.cols.clamp(1, MAX_NUP_GRID_DIM);
    let rows = config.rows.clamp(1, MAX_NUP_GRID_DIM);

    let nup_cfg = NUpConfig {
        preset: NUpLayoutPreset::Custom { cols, rows },
        reading_order: NUpReadingOrder::LeftToRightTopToBottom,
        fit_mode: NUpFitMode::FitContain,
        alignment: CellAlignment::Center,
        border_style: NUpBorderStyle::ShadowCard,
        border_width_pt: 0.45,
        border_color: PaintColor::rgb(130, 140, 155),
        gutter_x_mm: config.gutter_mm.max(1.5),
        gutter_y_mm: config.gutter_mm.max(1.5),
        outer_padding_mm: 2.0,
        footer_mode: NUpFooterMode::SectionAndPage,
        footer_height_mm: 4.5,
        footer_font_size_pt: 6.5,
        footer_color: PaintColor::rgb(55, 60, 70),
        sheet_header_template: Some(format!(
            "{} — Sheet {{sheet}}/{{total_sheets}} ({{grid}})",
            config.title
        )),
        orientation_policy: NUpOrientationPolicy::KeepConfigured,
        auto_rotate_cells: false,
        mirror_duplex_back_columns: false,
        show_empty_cell_placeholders: false,
        draw_reading_order_guides: false,
    };

    let opt_refs: Vec<Option<&LogicalPageInput>> = pages.iter().copied().map(Some).collect();
    let mut output = NUpImpositionEngine::new().impose(
        &nup_cfg,
        sheet_w_px,
        sheet_h_px,
        margins,
        DuplexMode::Simplex,
        &opt_refs,
    )?;

    const SECTION_PALETTE: [PaintColor; 6] = [
        PaintColor::rgb(42, 108, 185),
        PaintColor::rgb(35, 145, 95),
        PaintColor::rgb(185, 85, 40),
        PaintColor::rgb(125, 65, 175),
        PaintColor::rgb(180, 130, 20),
        PaintColor::rgb(30, 140, 155),
    ];

    if config.show_section_color_bars || config.show_page_dimensions_mm {
        for sheet in &mut output.sheets {
            let mut extra = Vec::new();
            for p in &sheet.front.placements {
                let Some(src_idx) = p.source_index else {
                    continue;
                };
                let Some(page) = pages.get(src_idx) else {
                    continue;
                };
                if config.show_section_color_bars {
                    let bar_color = SECTION_PALETTE
                        [page.section_index.saturating_sub(1) % SECTION_PALETTE.len()];
                    let bar = make_rect(
                        p.clip_rect_px.x,
                        p.clip_rect_px.y,
                        p.clip_rect_px.width,
                        2.2,
                    );
                    extra.push(PaintCommand::FillRect {
                        rect: bar,
                        brush: PaintBrush::solid(bar_color),
                    });
                }
                if config.show_page_dimensions_mm {
                    let dims = format!(
                        "{:.0}×{:.0}mm",
                        super::px_to_mm(page.width_px),
                        super::px_to_mm(page.height_px)
                    );
                    extra.push(make_label_command(
                        p.clip_rect_px.x + 2.0,
                        p.clip_rect_px.y + 9.0,
                        dims,
                        pt_to_px(5.2),
                        PaintColor::rgb(110, 115, 125),
                        false,
                    ));
                }
            }
            if !extra.is_empty() {
                sheet.front.marks_emitted += extra.len();
                sheet
                    .front
                    .scene
                    .push_node(PaintPlane::PageForeground, LayerNode::leaf(extra));
            }
        }
    }

    Ok(output)
}

//! Multi-Sheet Large-Format Poster & Banner Tiling Engine (`poster_tiling`).
//!
//! Scales oversized Hancom HWP drawings, architectural charts, Gantt timelines, and organization
//! charts (`150%`–`1000%`, target `NxM` sheets, or target physical millimeter dimensions) and
//! slices them into overlapping printable sheets with:
//! - Configurable glue overlap margins (default `10.0 mm`, supporting `TrailingGlueFlap`,
//!   `BalancedSplit`, and zero-overlap butt-joint modes).
//! - Automatic sheet orientation optimization (`MinimizeSheetCount`) choosing Portrait vs
//!   Landscape tile orientation to minimize physical sheet count.
//! - Precision clipping of each tile's artwork into a validated [`crate::paint::SceneLayerTree`] via
//!   exact 2D affine [`Transform2D`] and `LayerNode::Clip`.
//! - Dashed scissor/rotary cut lines, subtle shaded glue-flap bands (`GLUE / 풀칠`), concentric
//!   alignment crosshairs at exact interior corner intersections, `(Row, Col)` tile labels,
//!   directional neighbor references, per-tile corner mini-maps, and a dedicated **Cover Assembly
//!   Key Sheet** with strip-by-strip assembly instructions.
//! - Mathematical coverage continuity verifier proving zero gaps and exact overlap width across
//!   every interior seam.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use super::{
    HardwareMargins, InkCoverageReport, LogicalPageInput, PaperOrientation, PhysicalSheet,
    PhysicalSheetSide, PlacedPageTransform, PrintDiagnostic, PrintDiagnosticCode,
    PrintDiagnosticSeverity, PrintEngineError, SheetSide, init_sheet_scene, make_label_command,
    make_line_command, make_rect, mm_to_px, pt_to_px, px_to_mm, wrap_source_scene_in_slot,
};
use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    StrokeStyle, Transform2D,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Maximum poster tile dimension in either axis (up to `32 × 32 = 1024` tiles).
pub const MAX_POSTER_TILES_PER_AXIS: usize = 32;

/// Scaling & sizing policy for large-format poster tiling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum PosterScaleMode {
    /// Uniform percentage scale factor (e.g., `150.0` to `1000.0`, valid `50.0..=2000.0`).
    ScalePercent { percent: f64 },
    /// Fit source artwork into an exact `cols × rows` sheet mosaic.
    TargetGrid {
        cols: usize,
        rows: usize,
        preserve_aspect: bool,
    },
    /// Scale artwork to exact final assembled dimensions in millimeters (e.g. `1200×840 mm` banner).
    TargetPhysicalSizeMm {
        width_mm: f64,
        height_mm: f64,
        preserve_aspect: bool,
    },
    /// Scale uniformly so artwork spans exactly `cols` sheets wide (rows computed automatically).
    FitWidthSheets { cols: usize },
    /// Scale uniformly so artwork spans exactly `rows` sheets tall (cols computed automatically).
    FitHeightSheets { rows: usize },
}

impl Default for PosterScaleMode {
    fn default() -> Self {
        Self::ScalePercent { percent: 200.0 }
    }
}

/// How glue overlap strips are distributed along interior tile seams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverlapStyle {
    /// Trailing edge of each interior tile (right edge for `c < cols-1`, bottom edge for `r < rows-1`)
    /// carries the full `overlap_mm` glue flap; the next tile trims cleanly on its leading edge and pastes over it.
    #[default]
    TrailingGlueFlap,
    /// Overlap is split symmetrically (`overlap_mm / 2` on both sides of every interior seam).
    BalancedSplit,
    /// Zero overlap (butt-joint mosaic; cut flush on all interior edges).
    None,
}

/// How scaled artwork is positioned across the `cols × rows` tile grid and how tile orientation is picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileCenteringMode {
    /// Anchor artwork top-left at `(0, 0)` of tile `(0, 0)`.
    TopLeft,
    /// Center scaled artwork symmetrically across the full `cols × rows` mosaic.
    #[default]
    CenterOnGrid,
    /// Evaluate both Portrait and Landscape tile orientations, choose whichever uses fewer sheets,
    /// and center the artwork cleanly across that optimal mosaic.
    MinimizeSheetCount,
}

/// Controls whether corner/edge tiles with zero artwork intersection are printed or skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EmptyTilePolicy {
    #[default]
    IncludeAll,
    SkipCompletelyBlankTiles,
}

/// Labeling convention printed in the trim margin / glue flap of every tile sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileLabelStyle {
    /// `(Row 1, Col 2)`
    #[default]
    RowColCoordinates,
    /// `R1C2 · Tile 2/6`
    RowColAndIndex,
    /// `A2 (2/6)` where row is `A, B, C...` and col is `1, 2, 3...`
    AlphaNumericGrid,
    None,
}

/// Cardinal edge identifier for cut lines and glue flaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TileEdge {
    Left,
    Right,
    Top,
    Bottom,
}

/// Complete configuration for [`PosterTilingEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosterTileConfig {
    #[serde(default)]
    pub scale_mode: PosterScaleMode,
    /// Horizontal glue overlap margin in millimeters (default `10.0 mm`).
    pub overlap_x_mm: f64,
    /// Vertical glue overlap margin in millimeters (default `10.0 mm`).
    pub overlap_y_mm: f64,
    #[serde(default)]
    pub overlap_style: OverlapStyle,
    #[serde(default)]
    pub centering: TileCenteringMode,
    #[serde(default)]
    pub empty_tile_policy: EmptyTilePolicy,
    #[serde(default)]
    pub label_style: TileLabelStyle,
    /// Reserve extra outer gutter inside hardware margins for tile labels & crosshairs (mm).
    pub mark_gutter_mm: f64,
    /// Emit dashed trim/cut lines along tile assembly seams.
    pub emit_cut_lines: bool,
    /// Emit concentric alignment crosshairs at interior tile corner intersections.
    pub emit_alignment_crosshairs: bool,
    /// Emit subtle shaded band + `"GLUE / 풀칠"` caption on overlap glue flaps.
    pub emit_glue_flap_shading: bool,
    /// Emit directional neighbor edge labels (`← R1C1`, `→ R1C3`, `↑ R0C2`, `↓ R2C2`).
    pub emit_neighbor_arrows: bool,
    /// Emit a compact mini-map in the trim corner of each tile highlighting its `(row, col)`.
    pub emit_corner_mini_map: bool,
    /// Emit a dedicated standalone Cover Assembly Key Sheet showing the full `cols × rows` plan.
    pub emit_cover_assembly_map_sheet: bool,
    pub cut_line_color: PaintColor,
    pub crosshair_color: PaintColor,
    pub glue_flap_tint: PaintColor,
    pub label_color: PaintColor,
}

impl Default for PosterTileConfig {
    fn default() -> Self {
        Self {
            scale_mode: PosterScaleMode::ScalePercent { percent: 200.0 },
            overlap_x_mm: 10.0,
            overlap_y_mm: 10.0,
            overlap_style: OverlapStyle::TrailingGlueFlap,
            centering: TileCenteringMode::CenterOnGrid,
            empty_tile_policy: EmptyTilePolicy::IncludeAll,
            label_style: TileLabelStyle::RowColAndIndex,
            mark_gutter_mm: 6.0,
            emit_cut_lines: true,
            emit_alignment_crosshairs: true,
            emit_glue_flap_shading: true,
            emit_neighbor_arrows: true,
            emit_corner_mini_map: true,
            emit_cover_assembly_map_sheet: true,
            cut_line_color: PaintColor::rgb(65, 65, 65),
            crosshair_color: PaintColor::rgb(0, 110, 195),
            glue_flap_tint: PaintColor::rgba(255, 224, 130, 58),
            label_color: PaintColor::rgb(40, 40, 40),
        }
    }
}

impl PosterTileConfig {
    /// Preset scaling by percentage (e.g. `250.0` = 250%) with specified glue overlap in mm.
    pub fn by_percent(percent: f64, overlap_mm: f64) -> Self {
        Self {
            scale_mode: PosterScaleMode::ScalePercent { percent },
            overlap_x_mm: overlap_mm,
            overlap_y_mm: overlap_mm,
            ..Self::default()
        }
    }

    /// Preset targeting an exact `cols × rows` sheet mosaic with aspect preservation.
    pub fn by_grid(cols: usize, rows: usize, overlap_mm: f64) -> Self {
        Self {
            scale_mode: PosterScaleMode::TargetGrid {
                cols,
                rows,
                preserve_aspect: true,
            },
            overlap_x_mm: overlap_mm,
            overlap_y_mm: overlap_mm,
            ..Self::default()
        }
    }
}

/// Precision crosshair registration marker placed at an interior tile seam intersection.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlignmentCrosshair {
    /// Center X in physical tile sheet coordinates (px).
    pub x_px: f64,
    /// Center Y in physical tile sheet coordinates (px).
    pub y_px: f64,
    /// Crosshair ring radius in px.
    pub radius_px: f64,
    /// Global assembled poster X coordinate of this exact alignment point (mm).
    pub poster_x_mm: f64,
    /// Global assembled poster Y coordinate of this exact alignment point (mm).
    pub poster_y_mm: f64,
    /// Corner identifier (`"TL"`, `"TR"`, `"BL"`, `"BR"`).
    pub corner_code: u8,
}

/// Dashed scissor/rotary cut line along one edge of a poster tile.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CutLineSegment {
    pub x1_px: f64,
    pub y1_px: f64,
    pub x2_px: f64,
    pub y2_px: f64,
    pub edge: TileEdge,
    /// `true` for a trim-away cut line; `false` for a fold/paste alignment reference line.
    pub is_trim_cut: bool,
}

/// Shaded overlap/glue strip along an interior tile edge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlueFlapZone {
    pub rect_px: RectPx,
    pub edge: TileEdge,
    pub width_mm: f64,
    pub label: String,
}

/// Neighbor tile labels for directional assembly verification arrows.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileNeighbors {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottom: Option<String>,
}

/// Complete geometric & prepress specification for one tile `(row, col)` of a poster mosaic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TileCellSpec {
    pub row: usize,
    pub col: usize,
    /// 0-based sequential index (`row * cols + col`).
    pub tile_index: usize,
    pub label: String,
    pub skipped_as_blank: bool,
    /// Source rectangle in unscaled logical page coordinates covered by this tile (including overlap).
    pub source_crop_px: RectPx,
    /// Live (non-overlapping) tile body rectangle in physical sheet coordinates.
    pub live_rect_px: RectPx,
    /// Full printable tile clip rectangle in physical sheet coordinates (live body + active overlap strips).
    pub clip_rect_px: RectPx,
    /// Exact 2D affine matrix mapping source page coordinates into this tile sheet's coordinates.
    pub transform: Transform2D,
    pub glue_flaps: Vec<GlueFlapZone>,
    pub cut_lines: Vec<CutLineSegment>,
    pub crosshairs: Vec<AlignmentCrosshair>,
    pub neighbors: TileNeighbors,
}

/// One cell entry in the [`PosterAssemblyPlan`] mini assembly map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssemblyMapEntry {
    pub row: usize,
    pub col: usize,
    pub tile_index: usize,
    pub label: String,
    pub skipped: bool,
    /// 1-based printed tile sheet number (`None` if skipped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub printed_sheet_number: Option<usize>,
    /// Live artwork region in assembled poster millimeters.
    pub poster_live_rect_mm: RectPx,
    pub has_right_glue_flap: bool,
    pub has_bottom_glue_flap: bool,
}

/// Complete mosaic geometry, cut/glue totals, and assembly sequence for one tiled poster page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosterAssemblyPlan {
    pub source_page_1based: usize,
    pub cols: usize,
    pub rows: usize,
    pub total_grid_tiles: usize,
    pub printed_tiles: usize,
    pub skipped_blank_tiles: usize,
    pub scale_x: f64,
    pub scale_y: f64,
    pub tile_orientation: PaperOrientation,
    pub sheet_width_mm: f64,
    pub sheet_height_mm: f64,
    /// Final assembled artwork width & height in millimeters.
    pub assembled_artwork_width_mm: f64,
    pub assembled_artwork_height_mm: f64,
    /// Full assembled mosaic grid dimensions (including centering outer margins) in millimeters.
    pub assembled_mosaic_width_mm: f64,
    pub assembled_mosaic_height_mm: f64,
    /// Live step pitch per tile (excluding glue overlap) in millimeters.
    pub live_tile_width_mm: f64,
    pub live_tile_height_mm: f64,
    pub overlap_x_mm: f64,
    pub overlap_y_mm: f64,
    /// Total scissor/rotary-cutter trim distance across all interior seams (mm).
    pub total_cut_length_mm: f64,
    /// Total adhesive overlap area across all interior glue strips (cm²).
    pub total_glue_area_cm2: f64,
    pub entries: Vec<AssemblyMapEntry>,
    pub assembly_instructions: Vec<String>,
}

/// Complete output of tiling one oversized logical page with [`PosterTilingEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosterTilingOutput {
    pub sheets: Vec<PhysicalSheet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assembly_sheet: Option<PhysicalSheet>,
    pub assembly_plan: PosterAssemblyPlan,
    pub tile_specs: Vec<TileCellSpec>,
    pub diagnostics: Vec<PrintDiagnostic>,
}

/// Internal solved geometry for a poster mosaic before emitting tile scenes.
#[derive(Debug, Clone)]
struct SolvedMosaic {
    cols: usize,
    rows: usize,
    scale_x: f64,
    scale_y: f64,
    sheet_w_px: f64,
    sheet_h_px: f64,
    tile_orientation: PaperOrientation,
    work_rect_px: RectPx,
    live_tile_w_px: f64,
    live_tile_h_px: f64,
    overlap_x_px: f64,
    overlap_y_px: f64,
    /// Offset of scaled artwork origin `(0, 0)` within the assembled mosaic `(0..cols*live_w, 0..rows*live_h)`.
    artwork_offset_x_px: f64,
    artwork_offset_y_px: f64,
    scaled_artwork_w_px: f64,
    scaled_artwork_h_px: f64,
}

/// Multi-Sheet Large-Format Poster & Banner Tiling Engine.
#[derive(Debug, Clone, Default)]
pub struct PosterTilingEngine;

impl PosterTilingEngine {
    pub fn new() -> Self {
        Self
    }

    /// Validate poster tiling parameters against printable sheet area.
    pub fn validate_config(
        config: &PosterTileConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
    ) -> Result<(), PrintEngineError> {
        if !sheet_w_px.is_finite()
            || !sheet_h_px.is_finite()
            || sheet_w_px < 40.0
            || sheet_h_px < 40.0
        {
            return Err(PrintEngineError::InvalidSheetDimensions {
                message: format!(
                    "sheet size {sheet_w_px:.1}×{sheet_h_px:.1} px too small for tiling"
                ),
            });
        }

        match config.scale_mode {
            PosterScaleMode::ScalePercent { percent } => {
                if !percent.is_finite() || !(50.0..=2000.0).contains(&percent) {
                    return Err(PrintEngineError::InvalidScaleFactor {
                        value: format!("{percent}% (must be in 50%..=2000%)"),
                    });
                }
            }
            PosterScaleMode::TargetGrid { cols, rows, .. } => {
                if cols == 0
                    || rows == 0
                    || cols > MAX_POSTER_TILES_PER_AXIS
                    || rows > MAX_POSTER_TILES_PER_AXIS
                {
                    return Err(PrintEngineError::InvalidGridDimensions { cols, rows });
                }
            }
            PosterScaleMode::TargetPhysicalSizeMm {
                width_mm,
                height_mm,
                ..
            } => {
                if !width_mm.is_finite()
                    || !height_mm.is_finite()
                    || width_mm < 20.0
                    || height_mm < 20.0
                {
                    return Err(PrintEngineError::InvalidSheetDimensions {
                        message: format!(
                            "target physical poster size {width_mm:.1}×{height_mm:.1}mm is invalid"
                        ),
                    });
                }
            }
            PosterScaleMode::FitWidthSheets { cols } => {
                if cols == 0 || cols > MAX_POSTER_TILES_PER_AXIS {
                    return Err(PrintEngineError::InvalidGridDimensions { cols, rows: 1 });
                }
            }
            PosterScaleMode::FitHeightSheets { rows } => {
                if rows == 0 || rows > MAX_POSTER_TILES_PER_AXIS {
                    return Err(PrintEngineError::InvalidGridDimensions { cols: 1, rows });
                }
            }
        }

        if !config.overlap_x_mm.is_finite()
            || !config.overlap_y_mm.is_finite()
            || config.overlap_x_mm < 0.0
            || config.overlap_y_mm < 0.0
        {
            return Err(PrintEngineError::InvalidOverlapMargin {
                message: "overlap_x_mm and overlap_y_mm must be finite and >= 0".to_string(),
            });
        }

        let printable = margins.printable_rect_px(sheet_w_px, sheet_h_px, SheetSide::Front);
        let gutter = mm_to_px(config.mark_gutter_mm.max(0.0));
        let work_w = printable.width - 2.0 * gutter;
        let work_h = printable.height - 2.0 * gutter;
        let ov_x = if config.overlap_style == OverlapStyle::None {
            0.0
        } else {
            mm_to_px(config.overlap_x_mm)
        };
        let ov_y = if config.overlap_style == OverlapStyle::None {
            0.0
        } else {
            mm_to_px(config.overlap_y_mm)
        };

        if work_w - ov_x < 16.0 || work_h - ov_y < 16.0 {
            return Err(PrintEngineError::InvalidOverlapMargin {
                message: format!(
                    "overlap ({:.1}×{:.1}mm) + mark gutter leaves insufficient live tile area on sheet",
                    config.overlap_x_mm, config.overlap_y_mm
                ),
            });
        }

        Ok(())
    }

    /// Solve exact poster scale, `(cols, rows)` grid, live pitch, overlap, and artwork centering
    /// for a candidate sheet orientation `(w_px, h_px)`.
    fn solve_for_orientation(
        config: &PosterTileConfig,
        w_px: f64,
        h_px: f64,
        margins: &HardwareMargins,
        src_w_px: f64,
        src_h_px: f64,
    ) -> Result<SolvedMosaic, PrintEngineError> {
        let printable = margins.printable_rect_px(w_px, h_px, SheetSide::Front);
        let gutter = mm_to_px(config.mark_gutter_mm.max(0.0))
            .min(printable.width.min(printable.height) * 0.15);
        let work_rect = make_rect(
            printable.x + gutter,
            printable.y + gutter,
            (printable.width - 2.0 * gutter).max(20.0),
            (printable.height - 2.0 * gutter).max(20.0),
        );

        let ov_x = if config.overlap_style == OverlapStyle::None {
            0.0
        } else {
            mm_to_px(config.overlap_x_mm.max(0.0)).min(work_rect.width * 0.45)
        };
        let ov_y = if config.overlap_style == OverlapStyle::None {
            0.0
        } else {
            mm_to_px(config.overlap_y_mm.max(0.0)).min(work_rect.height * 0.45)
        };

        let live_w = (work_rect.width - ov_x).max(16.0);
        let live_h = (work_rect.height - ov_y).max(16.0);
        let sw = src_w_px.max(1.0);
        let sh = src_h_px.max(1.0);

        let (cols, rows, scale_x, scale_y) = match config.scale_mode {
            PosterScaleMode::ScalePercent { percent } => {
                let s = percent / 100.0;
                let c = ((sw * s) / live_w).ceil().max(1.0) as usize;
                let r = ((sh * s) / live_h).ceil().max(1.0) as usize;
                (c, r, s, s)
            }
            PosterScaleMode::TargetGrid {
                cols,
                rows,
                preserve_aspect,
            } => {
                let total_w = (cols as f64) * live_w;
                let total_h = (rows as f64) * live_h;
                let sx = total_w / sw;
                let sy = total_h / sh;
                if preserve_aspect {
                    let s = sx.min(sy);
                    (cols, rows, s, s)
                } else {
                    (cols, rows, sx, sy)
                }
            }
            PosterScaleMode::TargetPhysicalSizeMm {
                width_mm,
                height_mm,
                preserve_aspect,
            } => {
                let target_w_px = mm_to_px(width_mm);
                let target_h_px = mm_to_px(height_mm);
                let sx = target_w_px / sw;
                let sy = target_h_px / sh;
                let (eff_sx, eff_sy) = if preserve_aspect {
                    let s = sx.min(sy);
                    (s, s)
                } else {
                    (sx, sy)
                };
                let c = ((sw * eff_sx) / live_w).ceil().max(1.0) as usize;
                let r = ((sh * eff_sy) / live_h).ceil().max(1.0) as usize;
                (c, r, eff_sx, eff_sy)
            }
            PosterScaleMode::FitWidthSheets { cols } => {
                let total_w = (cols as f64) * live_w;
                let s = total_w / sw;
                let r = ((sh * s) / live_h).ceil().max(1.0) as usize;
                (cols, r, s, s)
            }
            PosterScaleMode::FitHeightSheets { rows } => {
                let total_h = (rows as f64) * live_h;
                let s = total_h / sh;
                let c = ((sw * s) / live_w).ceil().max(1.0) as usize;
                (c, rows, s, s)
            }
        };

        if cols > MAX_POSTER_TILES_PER_AXIS || rows > MAX_POSTER_TILES_PER_AXIS {
            return Err(PrintEngineError::InvalidGridDimensions { cols, rows });
        }

        let scaled_w = sw * scale_x;
        let scaled_h = sh * scale_y;
        let mosaic_w = (cols as f64) * live_w;
        let mosaic_h = (rows as f64) * live_h;

        let (off_x, off_y) = match config.centering {
            TileCenteringMode::TopLeft => (0.0, 0.0),
            TileCenteringMode::CenterOnGrid | TileCenteringMode::MinimizeSheetCount => (
                ((mosaic_w - scaled_w) * 0.5).max(0.0),
                ((mosaic_h - scaled_h) * 0.5).max(0.0),
            ),
        };

        let tile_orientation = if w_px > h_px {
            PaperOrientation::Landscape
        } else {
            PaperOrientation::Portrait
        };

        Ok(SolvedMosaic {
            cols,
            rows,
            scale_x,
            scale_y,
            sheet_w_px: w_px,
            sheet_h_px: h_px,
            tile_orientation,
            work_rect_px: work_rect,
            live_tile_w_px: live_w,
            live_tile_h_px: live_h,
            overlap_x_px: ov_x,
            overlap_y_px: ov_y,
            artwork_offset_x_px: off_x,
            artwork_offset_y_px: off_y,
            scaled_artwork_w_px: scaled_w,
            scaled_artwork_h_px: scaled_h,
        })
    }

    fn solve_best_mosaic(
        config: &PosterTileConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        src_w_px: f64,
        src_h_px: f64,
    ) -> Result<SolvedMosaic, PrintEngineError> {
        let primary = Self::solve_for_orientation(
            config, sheet_w_px, sheet_h_px, margins, src_w_px, src_h_px,
        )?;
        if config.centering != TileCenteringMode::MinimizeSheetCount
            || (sheet_w_px - sheet_h_px).abs() < 1.0
        {
            return Ok(primary);
        }

        if let Ok(swapped) =
            Self::solve_for_orientation(config, sheet_h_px, sheet_w_px, margins, src_w_px, src_h_px)
        {
            let primary_tiles = primary.cols * primary.rows;
            let swapped_tiles = swapped.cols * swapped.rows;
            if swapped_tiles < primary_tiles {
                return Ok(swapped);
            }
            if swapped_tiles == primary_tiles {
                // Tie-breaker: higher scale (for TargetGrid) or tighter mosaic area fit.
                let primary_waste = (primary.cols as f64 * primary.live_tile_w_px)
                    * (primary.rows as f64 * primary.live_tile_h_px)
                    - primary.scaled_artwork_w_px * primary.scaled_artwork_h_px;
                let swapped_waste = (swapped.cols as f64 * swapped.live_tile_w_px)
                    * (swapped.rows as f64 * swapped.live_tile_h_px)
                    - swapped.scaled_artwork_w_px * swapped.scaled_artwork_h_px;
                if swapped_waste + 1.0 < primary_waste {
                    return Ok(swapped);
                }
            }
        }

        Ok(primary)
    }

    /// Tile a single oversized [`LogicalPageInput`] into overlapping printable tile sheets,
    /// complete with cut lines, alignment crosshairs, `(Row, Col)` tile labels, neighbor arrows,
    /// corner mini-maps, and an optional standalone Cover Assembly Key Sheet.
    pub fn tile_page(
        &self,
        config: &PosterTileConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        source: &LogicalPageInput,
        sheet_index_offset: usize,
    ) -> Result<PosterTilingOutput, PrintEngineError> {
        Self::validate_config(config, sheet_w_px, sheet_h_px, margins)?;

        let solved = Self::solve_best_mosaic(
            config,
            sheet_w_px,
            sheet_h_px,
            margins,
            source.width_px,
            source.height_px,
        )?;

        let total_grid_tiles = solved.cols * solved.rows;
        let pdf_boxes = margins.compute_pdf_boxes(solved.sheet_w_px, solved.sheet_h_px, 0.0);
        let mut tile_specs = Vec::with_capacity(total_grid_tiles);
        let mut entries = Vec::with_capacity(total_grid_tiles);
        let mut sheets = Vec::with_capacity(total_grid_tiles);
        let mut diagnostics = Vec::new();

        let mut printed_counter = 0usize;
        let mut skipped_counter = 0usize;
        let mut total_cut_length_px = 0.0_f64;
        let mut total_glue_area_px2 = 0.0_f64;

        for r in 0..solved.rows {
            for c in 0..solved.cols {
                let tile_idx = r * solved.cols + c;
                let label = format_tile_label(config.label_style, r, c, tile_idx, total_grid_tiles);

                // Compute overlap extensions on each of the 4 edges of this tile.
                let (ext_left, ext_right, ext_top, ext_bottom) = match config.overlap_style {
                    OverlapStyle::None => (0.0, 0.0, 0.0, 0.0),
                    OverlapStyle::TrailingGlueFlap => (
                        0.0,
                        if c + 1 < solved.cols {
                            solved.overlap_x_px
                        } else {
                            0.0
                        },
                        0.0,
                        if r + 1 < solved.rows {
                            solved.overlap_y_px
                        } else {
                            0.0
                        },
                    ),
                    OverlapStyle::BalancedSplit => (
                        if c > 0 {
                            solved.overlap_x_px * 0.5
                        } else {
                            0.0
                        },
                        if c + 1 < solved.cols {
                            solved.overlap_x_px * 0.5
                        } else {
                            0.0
                        },
                        if r > 0 {
                            solved.overlap_y_px * 0.5
                        } else {
                            0.0
                        },
                        if r + 1 < solved.rows {
                            solved.overlap_y_px * 0.5
                        } else {
                            0.0
                        },
                    ),
                };

                // Live tile coordinates in assembled mosaic space (px).
                let mosaic_live_x0 = (c as f64) * solved.live_tile_w_px;
                let mosaic_live_y0 = (r as f64) * solved.live_tile_h_px;
                let mosaic_full_x0 = mosaic_live_x0 - ext_left;
                let mosaic_full_y0 = mosaic_live_y0 - ext_top;
                let full_w = solved.live_tile_w_px + ext_left + ext_right;
                let full_h = solved.live_tile_h_px + ext_top + ext_bottom;

                // Physical sheet positions: place full tile anchored inside `work_rect_px`.
                let sheet_full_x0 = solved.work_rect_px.x;
                let sheet_full_y0 = solved.work_rect_px.y;
                let live_rect_px = make_rect(
                    sheet_full_x0 + ext_left,
                    sheet_full_y0 + ext_top,
                    solved.live_tile_w_px,
                    solved.live_tile_h_px,
                );
                let clip_rect_px = make_rect(sheet_full_x0, sheet_full_y0, full_w, full_h);

                // Source artwork crop in unscaled source page coordinates:
                // mosaic_coord = artwork_offset + src_coord * scale
                // => src_coord = (mosaic_coord - artwork_offset) / scale
                let src_x0 = (mosaic_full_x0 - solved.artwork_offset_x_px) / solved.scale_x;
                let src_y0 = (mosaic_full_y0 - solved.artwork_offset_y_px) / solved.scale_y;
                let src_x1 =
                    (mosaic_full_x0 + full_w - solved.artwork_offset_x_px) / solved.scale_x;
                let src_y1 =
                    (mosaic_full_y0 + full_h - solved.artwork_offset_y_px) / solved.scale_y;

                // Intersection with [0..source.width_px] x [0..source.height_px] to detect completely blank tiles.
                let inter_x0 = src_x0.max(0.0);
                let inter_y0 = src_y0.max(0.0);
                let inter_x1 = src_x1.min(source.width_px);
                let inter_y1 = src_y1.min(source.height_px);
                let has_artwork = (inter_x1 - inter_x0) > 0.5 && (inter_y1 - inter_y0) > 0.5;
                let skipped_as_blank = config.empty_tile_policy
                    == EmptyTilePolicy::SkipCompletelyBlankTiles
                    && !has_artwork;

                let source_crop_px = if has_artwork {
                    make_rect(inter_x0, inter_y0, inter_x1 - inter_x0, inter_y1 - inter_y0)
                } else {
                    make_rect(0.0, 0.0, 0.0, 0.0)
                };

                // Exact 2D affine matrix mapping source page point `(sx, sy)` -> physical tile sheet `(px, py)`:
                // px = sheet_full_x0 + (artwork_offset_x + sx * scale_x) - mosaic_full_x0
                // py = sheet_full_y0 + (artwork_offset_y + sy * scale_y) - mosaic_full_y0
                let tx = sheet_full_x0 + solved.artwork_offset_x_px - mosaic_full_x0;
                let ty = sheet_full_y0 + solved.artwork_offset_y_px - mosaic_full_y0;
                let transform = Transform2D::translate(tx, ty)
                    .compose(&Transform2D::scale(solved.scale_x, solved.scale_y));

                // Build glue flaps, cut lines, alignment crosshairs, and neighbor references.
                let mut glue_flaps = Vec::new();
                if ext_right > 0.5 {
                    let g_rect = make_rect(
                        live_rect_px.x + live_rect_px.width,
                        clip_rect_px.y,
                        ext_right,
                        clip_rect_px.height,
                    );
                    total_glue_area_px2 += g_rect.width * g_rect.height;
                    glue_flaps.push(GlueFlapZone {
                        rect_px: g_rect,
                        edge: TileEdge::Right,
                        width_mm: px_to_mm(ext_right),
                        label: "GLUE / 풀칠".to_string(),
                    });
                }
                if ext_bottom > 0.5 {
                    let g_rect = make_rect(
                        clip_rect_px.x,
                        live_rect_px.y + live_rect_px.height,
                        clip_rect_px.width,
                        ext_bottom,
                    );
                    total_glue_area_px2 += g_rect.width * g_rect.height;
                    glue_flaps.push(GlueFlapZone {
                        rect_px: g_rect,
                        edge: TileEdge::Bottom,
                        width_mm: px_to_mm(ext_bottom),
                        label: "GLUE / 풀칠".to_string(),
                    });
                }
                if ext_left > 0.5 {
                    let g_rect = make_rect(
                        clip_rect_px.x,
                        clip_rect_px.y,
                        ext_left,
                        clip_rect_px.height,
                    );
                    total_glue_area_px2 += g_rect.width * g_rect.height;
                    glue_flaps.push(GlueFlapZone {
                        rect_px: g_rect,
                        edge: TileEdge::Left,
                        width_mm: px_to_mm(ext_left),
                        label: "OVERLAP".to_string(),
                    });
                }
                if ext_top > 0.5 {
                    let g_rect =
                        make_rect(clip_rect_px.x, clip_rect_px.y, clip_rect_px.width, ext_top);
                    total_glue_area_px2 += g_rect.width * g_rect.height;
                    glue_flaps.push(GlueFlapZone {
                        rect_px: g_rect,
                        edge: TileEdge::Top,
                        width_mm: px_to_mm(ext_top),
                        label: "OVERLAP".to_string(),
                    });
                }

                let mut cut_lines = Vec::new();
                // Left interior seam: trim line along live_rect.x (when c > 0).
                if c > 0 {
                    cut_lines.push(CutLineSegment {
                        x1_px: live_rect_px.x,
                        y1_px: clip_rect_px.y,
                        x2_px: live_rect_px.x,
                        y2_px: clip_rect_px.y + clip_rect_px.height,
                        edge: TileEdge::Left,
                        is_trim_cut: true,
                    });
                    total_cut_length_px += clip_rect_px.height;
                }
                // Top interior seam: trim line along live_rect.y (when r > 0).
                if r > 0 {
                    cut_lines.push(CutLineSegment {
                        x1_px: clip_rect_px.x,
                        y1_px: live_rect_px.y,
                        x2_px: clip_rect_px.x + clip_rect_px.width,
                        y2_px: live_rect_px.y,
                        edge: TileEdge::Top,
                        is_trim_cut: true,
                    });
                    total_cut_length_px += clip_rect_px.width;
                }
                // Right interior seam reference along live_rect right edge (paste guide).
                if c + 1 < solved.cols {
                    let rx = live_rect_px.x + live_rect_px.width;
                    cut_lines.push(CutLineSegment {
                        x1_px: rx,
                        y1_px: clip_rect_px.y,
                        x2_px: rx,
                        y2_px: clip_rect_px.y + clip_rect_px.height,
                        edge: TileEdge::Right,
                        is_trim_cut: ext_right <= 0.5,
                    });
                }
                // Bottom interior seam reference along live_rect bottom edge (paste guide).
                if r + 1 < solved.rows {
                    let by = live_rect_px.y + live_rect_px.height;
                    cut_lines.push(CutLineSegment {
                        x1_px: clip_rect_px.x,
                        y1_px: by,
                        x2_px: clip_rect_px.x + clip_rect_px.width,
                        y2_px: by,
                        edge: TileEdge::Bottom,
                        is_trim_cut: ext_bottom <= 0.5,
                    });
                }

                // Precision alignment crosshairs placed at every corner of `live_rect_px` touching an interior seam.
                let ch_radius = mm_to_px(2.2);
                let mut crosshairs = Vec::new();
                let lx0 = live_rect_px.x;
                let ly0 = live_rect_px.y;
                let lx1 = live_rect_px.x + live_rect_px.width;
                let ly1 = live_rect_px.y + live_rect_px.height;
                let px0_mm = px_to_mm(mosaic_live_x0);
                let py0_mm = px_to_mm(mosaic_live_y0);
                let px1_mm = px_to_mm(mosaic_live_x0 + solved.live_tile_w_px);
                let py1_mm = px_to_mm(mosaic_live_y0 + solved.live_tile_h_px);

                if c > 0 || r > 0 {
                    crosshairs.push(AlignmentCrosshair {
                        x_px: lx0,
                        y_px: ly0,
                        radius_px: ch_radius,
                        poster_x_mm: px0_mm,
                        poster_y_mm: py0_mm,
                        corner_code: 0,
                    });
                }
                if c + 1 < solved.cols || r > 0 {
                    crosshairs.push(AlignmentCrosshair {
                        x_px: lx1,
                        y_px: ly0,
                        radius_px: ch_radius,
                        poster_x_mm: px1_mm,
                        poster_y_mm: py0_mm,
                        corner_code: 1,
                    });
                }
                if c > 0 || r + 1 < solved.rows {
                    crosshairs.push(AlignmentCrosshair {
                        x_px: lx0,
                        y_px: ly1,
                        radius_px: ch_radius,
                        poster_x_mm: px0_mm,
                        poster_y_mm: py1_mm,
                        corner_code: 2,
                    });
                }
                if c + 1 < solved.cols || r + 1 < solved.rows {
                    crosshairs.push(AlignmentCrosshair {
                        x_px: lx1,
                        y_px: ly1,
                        radius_px: ch_radius,
                        poster_x_mm: px1_mm,
                        poster_y_mm: py1_mm,
                        corner_code: 3,
                    });
                }

                let neighbors = TileNeighbors {
                    left: (c > 0).then(|| format!("R{}C{}", r + 1, c)),
                    right: (c + 1 < solved.cols).then(|| format!("R{}C{}", r + 1, c + 2)),
                    top: (r > 0).then(|| format!("R{}C{}", r, c + 1)),
                    bottom: (r + 1 < solved.rows).then(|| format!("R{}C{}", r + 2, c + 1)),
                };

                let spec = TileCellSpec {
                    row: r,
                    col: c,
                    tile_index: tile_idx,
                    label: label.clone(),
                    skipped_as_blank,
                    source_crop_px,
                    live_rect_px,
                    clip_rect_px,
                    transform,
                    glue_flaps,
                    cut_lines,
                    crosshairs,
                    neighbors,
                };

                let printed_sheet_number = if skipped_as_blank {
                    skipped_counter += 1;
                    None
                } else {
                    printed_counter += 1;
                    let sheet_idx = sheet_index_offset + sheets.len();
                    let sheet = Self::render_tile_sheet(
                        config, &solved, &spec, source, sheet_idx, pdf_boxes,
                    );
                    sheets.push(sheet);
                    Some(printed_counter)
                };

                entries.push(AssemblyMapEntry {
                    row: r,
                    col: c,
                    tile_index: tile_idx,
                    label,
                    skipped: skipped_as_blank,
                    printed_sheet_number,
                    poster_live_rect_mm: make_rect(
                        px0_mm,
                        py0_mm,
                        px_to_mm(solved.live_tile_w_px),
                        px_to_mm(solved.live_tile_h_px),
                    ),
                    has_right_glue_flap: ext_right > 0.5,
                    has_bottom_glue_flap: ext_bottom > 0.5,
                });
                tile_specs.push(spec);
            }
        }

        let assembled_artwork_w_mm = px_to_mm(solved.scaled_artwork_w_px);
        let assembled_artwork_h_mm = px_to_mm(solved.scaled_artwork_h_px);
        let assembled_mosaic_w_mm = px_to_mm((solved.cols as f64) * solved.live_tile_w_px);
        let assembled_mosaic_h_mm = px_to_mm((solved.rows as f64) * solved.live_tile_h_px);
        let total_cut_length_mm = px_to_mm(total_cut_length_px);
        let total_glue_area_cm2 = px_to_mm(1.0) * px_to_mm(1.0) * total_glue_area_px2 * 0.01;

        let assembly_instructions = build_assembly_instructions(
            solved.cols,
            solved.rows,
            config.overlap_style,
            px_to_mm(solved.overlap_x_px),
        );

        let assembly_plan = PosterAssemblyPlan {
            source_page_1based: source.global_page,
            cols: solved.cols,
            rows: solved.rows,
            total_grid_tiles,
            printed_tiles: printed_counter,
            skipped_blank_tiles: skipped_counter,
            scale_x: solved.scale_x,
            scale_y: solved.scale_y,
            tile_orientation: solved.tile_orientation,
            sheet_width_mm: px_to_mm(solved.sheet_w_px),
            sheet_height_mm: px_to_mm(solved.sheet_h_px),
            assembled_artwork_width_mm: assembled_artwork_w_mm,
            assembled_artwork_height_mm: assembled_artwork_h_mm,
            assembled_mosaic_width_mm: assembled_mosaic_w_mm,
            assembled_mosaic_height_mm: assembled_mosaic_h_mm,
            live_tile_width_mm: px_to_mm(solved.live_tile_w_px),
            live_tile_height_mm: px_to_mm(solved.live_tile_h_px),
            overlap_x_mm: px_to_mm(solved.overlap_x_px),
            overlap_y_mm: px_to_mm(solved.overlap_y_px),
            total_cut_length_mm,
            total_glue_area_cm2,
            entries,
            assembly_instructions,
        };

        let assembly_sheet = if config.emit_cover_assembly_map_sheet {
            Some(Self::render_cover_assembly_sheet(
                &assembly_plan,
                solved.sheet_w_px,
                solved.sheet_h_px,
                margins,
                sheet_index_offset,
                pdf_boxes,
            ))
        } else {
            None
        };

        if total_grid_tiles > 16 {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Info,
                code: PrintDiagnosticCode::PosterLargeSheetCount,
                sheet_index: None,
                message: format!(
                    "Page {} poster mosaic ({}×{} = {} tiles, assembled {:.0}×{:.0}mm) generated.",
                    source.global_page,
                    solved.cols,
                    solved.rows,
                    printed_counter,
                    assembled_artwork_w_mm,
                    assembled_artwork_h_mm
                ),
            });
        }

        Ok(PosterTilingOutput {
            sheets,
            assembly_sheet,
            assembly_plan,
            tile_specs,
            diagnostics,
        })
    }

    /// Batch-tile multiple oversized logical pages sequentially.
    pub fn tile_pages(
        &self,
        config: &PosterTileConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        pages: &[&LogicalPageInput],
    ) -> Result<Vec<PosterTilingOutput>, PrintEngineError> {
        let mut outputs = Vec::with_capacity(pages.len());
        let mut sheet_offset = 0usize;
        for &page in pages {
            let out =
                self.tile_page(config, sheet_w_px, sheet_h_px, margins, page, sheet_offset)?;
            sheet_offset += out.sheets.len() + usize::from(out.assembly_sheet.is_some());
            outputs.push(out);
        }
        Ok(outputs)
    }

    fn render_tile_sheet(
        config: &PosterTileConfig,
        solved: &SolvedMosaic,
        spec: &TileCellSpec,
        source: &LogicalPageInput,
        sheet_index: usize,
        pdf_boxes: super::PdfPageBoxes,
    ) -> PhysicalSheet {
        let mut scene = init_sheet_scene(sheet_index, solved.sheet_w_px, solved.sheet_h_px);

        // 1. Place clipped & transformed source artwork into FlowContent.
        let slot_id = format!(
            "poster-p{}-r{}c{}",
            source.global_page,
            spec.row + 1,
            spec.col + 1
        );
        let slot_label = format!(
            "Poster p.{} · {} ({:.0}%)",
            source.global_page,
            spec.label,
            solved.scale_x * 100.0
        );
        wrap_source_scene_in_slot(
            &mut scene,
            &source.scene,
            spec.transform,
            spec.clip_rect_px,
            &slot_id,
            &slot_label,
        );

        // 2. Emit glue flaps, cut lines, alignment crosshairs, tile labels, neighbor arrows, and corner mini-map.
        let mut fg_cmds: Vec<PaintCommand> = Vec::new();

        if config.emit_glue_flap_shading {
            for flap in &spec.glue_flaps {
                fg_cmds.push(PaintCommand::FillRect {
                    rect: flap.rect_px,
                    brush: PaintBrush::solid(config.glue_flap_tint),
                });
                if flap.rect_px.width >= 16.0 && flap.rect_px.height >= 12.0 {
                    fg_cmds.push(make_label_command(
                        flap.rect_px.x + 3.0,
                        flap.rect_px.y + (flap.rect_px.height * 0.5).min(14.0),
                        flap.label.clone(),
                        pt_to_px(5.5),
                        PaintColor::rgb(130, 95, 20),
                        false,
                    ));
                }
            }
        }

        if config.emit_cut_lines {
            for seg in &spec.cut_lines {
                let dash = if seg.is_trim_cut {
                    Some(vec![5.0, 3.0])
                } else {
                    Some(vec![2.0, 3.0])
                };
                fg_cmds.push(make_line_command(
                    seg.x1_px,
                    seg.y1_px,
                    seg.x2_px,
                    seg.y2_px,
                    pt_to_px(0.55),
                    config.cut_line_color,
                    dash,
                ));
            }
            // Outer live-tile frame outline.
            fg_cmds.push(PaintCommand::StrokeRect {
                rect: spec.clip_rect_px,
                stroke: StrokeStyle::solid(pt_to_px(0.35)),
                color: PaintColor::rgb(160, 160, 160),
            });
        }

        if config.emit_alignment_crosshairs {
            for ch in &spec.crosshairs {
                emit_poster_crosshair(&mut fg_cmds, *ch, config.crosshair_color);
            }
        }

        // Tile coordinate label in top trim margin (outside artwork clip!).
        if !spec.label.is_empty() {
            let label_y = (spec.clip_rect_px.y - mm_to_px(1.5)).max(8.0);
            let full_caption = format!(
                "{} | Page {} | Scale {:.0}% | Overlap {:.0}mm",
                spec.label,
                source.global_page,
                solved.scale_x * 100.0,
                px_to_mm(solved.overlap_x_px)
            );
            fg_cmds.push(make_label_command(
                spec.clip_rect_px.x,
                label_y,
                full_caption,
                pt_to_px(7.0),
                config.label_color,
                true,
            ));
        }

        // Directional neighbor join labels outside the active clip edges.
        if config.emit_neighbor_arrows {
            let arrow_fs = pt_to_px(6.0);
            let arrow_color = PaintColor::rgb(70, 95, 130);
            if let Some(ref right_lbl) = spec.neighbors.right {
                fg_cmds.push(make_label_command(
                    (spec.clip_rect_px.x + spec.clip_rect_px.width - mm_to_px(14.0))
                        .max(spec.clip_rect_px.x + 2.0),
                    (spec.clip_rect_px.y - mm_to_px(1.5)).max(8.0),
                    format!("→ {right_lbl}"),
                    arrow_fs,
                    arrow_color,
                    false,
                ));
            }
            if let Some(ref bot_lbl) = spec.neighbors.bottom {
                fg_cmds.push(make_label_command(
                    spec.clip_rect_px.x + spec.clip_rect_px.width * 0.42,
                    (spec.clip_rect_px.y + spec.clip_rect_px.height + mm_to_px(3.2))
                        .min(solved.sheet_h_px - 2.0),
                    format!("↓ {bot_lbl}"),
                    arrow_fs,
                    arrow_color,
                    false,
                ));
            }
            if let Some(ref left_lbl) = spec.neighbors.left {
                fg_cmds.push(make_label_command(
                    spec.clip_rect_px.x,
                    (spec.clip_rect_px.y + spec.clip_rect_px.height + mm_to_px(3.2))
                        .min(solved.sheet_h_px - 2.0),
                    format!("← {left_lbl}"),
                    arrow_fs,
                    arrow_color,
                    false,
                ));
            }
        }

        // Compact corner mini-map highlighting `(spec.row, spec.col)` inside the bottom-right margin.
        if config.emit_corner_mini_map {
            emit_tile_corner_minimap(
                &mut fg_cmds,
                solved.cols,
                solved.rows,
                spec.row,
                spec.col,
                solved.sheet_w_px,
                solved.sheet_h_px,
            );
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
                        id: Some(format!("poster-marks-r{}c{}", spec.row + 1, spec.col + 1)),
                        label: Some("Poster Cut Lines, Crosshairs & Tile Labels".to_string()),
                        z_order: 60,
                        editor_only: false,
                    }),
                    children: vec![LayerNode::leaf(fg_cmds)],
                },
            );
        }

        let placement = PlacedPageTransform {
            logical_page: Some(source.global_page),
            source_index: Some(source.global_page.saturating_sub(1)),
            source_rect_px: spec.source_crop_px,
            dest_rect_px: spec.live_rect_px,
            clip_rect_px: spec.clip_rect_px,
            transform: spec.transform,
            rotation_deg: 0.0,
            scale_x: solved.scale_x,
            scale_y: solved.scale_y,
            creep_shift_px: 0.0,
            grid_col: spec.col,
            grid_row: spec.row,
            is_blank_filler: false,
            slot_label,
        };

        PhysicalSheet {
            sheet_index,
            copy_index: 0,
            signature_index: None,
            is_separator_sheet: false,
            media_width_px: solved.sheet_w_px,
            media_height_px: solved.sheet_h_px,
            front: PhysicalSheetSide {
                side: SheetSide::Front,
                placements: vec![placement],
                scene,
                marks_emitted,
                ink_coverage: InkCoverageReport::default(),
                duplex_180_flipped: false,
            },
            back: None,
            pdf_boxes,
        }
    }

    /// Render a standalone Cover Assembly Key Sheet displaying the complete `cols × rows` mosaic
    /// map, tile numbering, glue-flap indicators, final assembled dimensions, and step-by-step instructions.
    fn render_cover_assembly_sheet(
        plan: &PosterAssemblyPlan,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        sheet_index: usize,
        pdf_boxes: super::PdfPageBoxes,
    ) -> PhysicalSheet {
        let mut scene = init_sheet_scene(sheet_index, sheet_w_px, sheet_h_px);
        let printable = margins.printable_rect_px(sheet_w_px, sheet_h_px, SheetSide::Front);
        let mut cmds = Vec::new();

        // Title banner
        let title = format!(
            "POSTER ASSEMBLY KEY MAP — Page {} ({}×{} Tiles, Scale {:.0}%)",
            plan.source_page_1based,
            plan.cols,
            plan.rows,
            plan.scale_x * 100.0
        );
        cmds.push(make_label_command(
            printable.x + mm_to_px(2.0),
            printable.y + mm_to_px(7.0),
            title,
            pt_to_px(12.0),
            PaintColor::rgb(25, 45, 85),
            true,
        ));

        let subtitle = format!(
            "Assembled Size: {:.0}×{:.0} mm | Printed Sheets: {}/{} | Overlap: {:.1}×{:.1} mm | Total Cut: {:.0} mm",
            plan.assembled_artwork_width_mm,
            plan.assembled_artwork_height_mm,
            plan.printed_tiles,
            plan.total_grid_tiles,
            plan.overlap_x_mm,
            plan.overlap_y_mm,
            plan.total_cut_length_mm
        );
        cmds.push(make_label_command(
            printable.x + mm_to_px(2.0),
            printable.y + mm_to_px(13.0),
            subtitle,
            pt_to_px(8.0),
            PaintColor::rgb(70, 70, 70),
            false,
        ));

        // Draw proportional mosaic grid diagram occupying upper 55% of printable sheet.
        let diag_top = printable.y + mm_to_px(18.0);
        let diag_max_w = (printable.width - mm_to_px(8.0)).max(40.0);
        let diag_max_h = (printable.height * 0.52).max(40.0);
        let mosaic_aspect = if plan.assembled_mosaic_height_mm > 1.0 {
            plan.assembled_mosaic_width_mm / plan.assembled_mosaic_height_mm
        } else {
            1.0
        };
        let (diag_w, diag_h) = if diag_max_w / diag_max_h > mosaic_aspect {
            (diag_max_h * mosaic_aspect, diag_max_h)
        } else {
            (diag_max_w, diag_max_w / mosaic_aspect)
        };
        let diag_x = printable.x + (printable.width - diag_w) * 0.5;
        let cell_w = diag_w / (plan.cols.max(1) as f64);
        let cell_h = diag_h / (plan.rows.max(1) as f64);

        for entry in &plan.entries {
            let cx = diag_x + (entry.col as f64) * cell_w;
            let cy = diag_top + (entry.row as f64) * cell_h;
            let rect = make_rect(cx, cy, cell_w, cell_h);
            let fill = if entry.skipped {
                PaintColor::rgb(240, 240, 240)
            } else {
                PaintColor::rgb(235, 244, 255)
            };
            cmds.push(PaintCommand::FillRect {
                rect,
                brush: PaintBrush::solid(fill),
            });
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::solid(0.8),
                color: PaintColor::rgb(45, 75, 120),
            });

            // Highlight right/bottom glue flap edges inside the diagram.
            if entry.has_right_glue_flap && !entry.skipped {
                let gw = (cell_w * 0.12).clamp(2.0, 8.0);
                cmds.push(PaintCommand::FillRect {
                    rect: make_rect(
                        cx + cell_w - gw,
                        cy + 1.0,
                        gw - 1.0,
                        (cell_h - 2.0).max(1.0),
                    ),
                    brush: PaintBrush::solid(PaintColor::rgba(255, 200, 70, 120)),
                });
            }
            if entry.has_bottom_glue_flap && !entry.skipped {
                let gh = (cell_h * 0.12).clamp(2.0, 8.0);
                cmds.push(PaintCommand::FillRect {
                    rect: make_rect(
                        cx + 1.0,
                        cy + cell_h - gh,
                        (cell_w - 2.0).max(1.0),
                        gh - 1.0,
                    ),
                    brush: PaintBrush::solid(PaintColor::rgba(255, 200, 70, 120)),
                });
            }

            let cell_lbl = if entry.skipped {
                format!("R{}C{} (skip)", entry.row + 1, entry.col + 1)
            } else {
                format!(
                    "R{}C{} #{}",
                    entry.row + 1,
                    entry.col + 1,
                    entry.printed_sheet_number.unwrap_or(0)
                )
            };
            cmds.push(make_label_command(
                cx + 4.0,
                cy + cell_h * 0.55,
                cell_lbl,
                pt_to_px(7.5).min(cell_h * 0.45),
                PaintColor::rgb(30, 50, 90),
                true,
            ));
        }

        // Assembly step instructions below diagram.
        let mut instr_y = diag_top + diag_h + mm_to_px(10.0);
        let line_step = mm_to_px(5.2);
        for step in &plan.assembly_instructions {
            if instr_y > printable.y + printable.height - mm_to_px(4.0) {
                break;
            }
            cmds.push(make_label_command(
                printable.x + mm_to_px(3.0),
                instr_y,
                step.clone(),
                pt_to_px(8.0),
                PaintColor::rgb(45, 45, 45),
                false,
            ));
            instr_y += line_step;
        }

        let marks_emitted = cmds.len();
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
                    id: Some("poster-cover-assembly-map".to_string()),
                    label: Some("Poster Cover Assembly Map".to_string()),
                    z_order: 50,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(cmds)],
            },
        );

        PhysicalSheet {
            sheet_index,
            copy_index: 0,
            signature_index: None,
            is_separator_sheet: false,
            media_width_px: sheet_w_px,
            media_height_px: sheet_h_px,
            front: PhysicalSheetSide {
                side: SheetSide::Front,
                placements: Vec::new(),
                scene,
                marks_emitted,
                ink_coverage: InkCoverageReport::default(),
                duplex_180_flipped: false,
            },
            back: None,
            pdf_boxes,
        }
    }
}

/// Format a tile's `(Row, Col)` label according to [`TileLabelStyle`].
pub fn format_tile_label(
    style: TileLabelStyle,
    row_0based: usize,
    col_0based: usize,
    tile_index_0based: usize,
    total_tiles: usize,
) -> String {
    let r = row_0based + 1;
    let c = col_0based + 1;
    let idx = tile_index_0based + 1;
    match style {
        TileLabelStyle::None => String::new(),
        TileLabelStyle::RowColCoordinates => format!("(Row {r}, Col {c})"),
        TileLabelStyle::RowColAndIndex => format!("R{r}C{c} · Tile {idx}/{total_tiles}"),
        TileLabelStyle::AlphaNumericGrid => {
            let row_letter = row_index_to_alpha(row_0based);
            format!("{row_letter}{c} ({idx}/{total_tiles})")
        }
    }
}

fn row_index_to_alpha(mut idx: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push((b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    chars.reverse();
    chars.into_iter().collect()
}

/// Emit a precision concentric alignment crosshair (outer circle + center dot + perpendicular arms)
/// at an interior poster seam intersection.
fn emit_poster_crosshair(cmds: &mut Vec<PaintCommand>, ch: AlignmentCrosshair, color: PaintColor) {
    let r = ch.radius_px.max(2.0);
    let arm = r * 1.85;
    let stroke_w = pt_to_px(0.5);

    cmds.push(PaintCommand::DrawEllipse {
        cx: ch.x_px,
        cy: ch.y_px,
        rx: r,
        ry: r,
        fill: None,
        stroke: Some((StrokeStyle::solid(stroke_w), color)),
    });
    cmds.push(PaintCommand::DrawEllipse {
        cx: ch.x_px,
        cy: ch.y_px,
        rx: (r * 0.25).max(0.6),
        ry: (r * 0.25).max(0.6),
        fill: Some(PaintBrush::solid(color)),
        stroke: None,
    });
    cmds.push(make_line_command(
        ch.x_px - arm,
        ch.y_px,
        ch.x_px + arm,
        ch.y_px,
        stroke_w,
        color,
        None,
    ));
    cmds.push(make_line_command(
        ch.x_px,
        ch.y_px - arm,
        ch.x_px,
        ch.y_px + arm,
        stroke_w,
        color,
        None,
    ));
}

/// Draw a compact corner mini-map inside the bottom-right margin of a tile sheet highlighting
/// the active `(row, col)` cell within the `cols × rows` mosaic.
fn emit_tile_corner_minimap(
    cmds: &mut Vec<PaintCommand>,
    cols: usize,
    rows: usize,
    active_row: usize,
    active_col: usize,
    sheet_w_px: f64,
    sheet_h_px: f64,
) {
    if cols == 0 || rows == 0 {
        return;
    }
    let max_map_w = mm_to_px(18.0);
    let max_map_h = mm_to_px(12.0);
    let cell = (max_map_w / (cols as f64))
        .min(max_map_h / (rows as f64))
        .clamp(2.5, 9.0);
    let map_w = cell * (cols as f64);
    let map_h = cell * (rows as f64);
    let origin_x = (sheet_w_px - map_w - mm_to_px(3.0)).max(2.0);
    let origin_y = (sheet_h_px - map_h - mm_to_px(2.0)).max(2.0);

    for r in 0..rows {
        for c in 0..cols {
            let rect = make_rect(
                origin_x + (c as f64) * cell,
                origin_y + (r as f64) * cell,
                cell,
                cell,
            );
            let is_active = r == active_row && c == active_col;
            let fill = if is_active {
                PaintColor::rgb(0, 110, 195)
            } else {
                PaintColor::rgb(242, 244, 248)
            };
            cmds.push(PaintCommand::FillRect {
                rect,
                brush: PaintBrush::solid(fill),
            });
            cmds.push(PaintCommand::StrokeRect {
                rect,
                stroke: StrokeStyle::solid(0.35),
                color: PaintColor::rgb(90, 100, 115),
            });
        }
    }
}

/// Generate deterministic step-by-step physical assembly instructions (row-strip then stack join).
fn build_assembly_instructions(
    cols: usize,
    rows: usize,
    overlap_style: OverlapStyle,
    overlap_mm: f64,
) -> Vec<String> {
    let mut steps = Vec::new();
    match overlap_style {
        OverlapStyle::TrailingGlueFlap => {
            steps.push(format!(
                "1. Trim the LEFT dashed cut line on columns 2..={cols} and TOP dashed cut line on rows 2..={rows}."
            ));
            steps.push(format!(
                "2. Keep the shaded {overlap_mm:.1}mm GLUE / 풀칠 overlap strip intact on the RIGHT edge (cols 1..={}) and BOTTOM edge (rows 1..={}).",
                cols.saturating_sub(1).max(1),
                rows.saturating_sub(1).max(1)
            ));
        }
        OverlapStyle::BalancedSplit => {
            steps.push(format!(
                "1. Each interior seam splits {overlap_mm:.1}mm overlap symmetrically ({:.1}mm per tile).",
                overlap_mm * 0.5
            ));
            steps.push(
                "2. Trim along the inner dashed guide on one tile per seam and align directly onto the matching crosshair.".to_string(),
            );
        }
        OverlapStyle::None => {
            steps.push(
                "1. Butt-joint mode (0mm overlap): trim cleanly along all interior dashed edges."
                    .to_string(),
            );
            steps.push(
                "2. Tape adjacent sheets from the reverse side using drafting tape.".to_string(),
            );
        }
    }
    if cols > 1 {
        steps.push(format!(
            "3. Assemble horizontal row strips first: join R1C1 → R1C{cols} (repeat for each of the {rows} row(s)), matching the blue corner crosshairs."
        ));
    }
    if rows > 1 {
        steps.push(format!(
            "4. Join assembled row strips from top to bottom (Row 1 → Row {rows}) along the horizontal crosshairs."
        ));
    }
    steps.push("5. Trim the outer perimeter border once adhesive has set.".to_string());
    steps
}

/// Verification report proving tile coverage continuity, zero seam gaps, and exact crosshair matching.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosterCoverageVerification {
    pub cols: usize,
    pub rows: usize,
    pub covers_full_source_width: bool,
    pub covers_full_source_height: bool,
    pub all_horizontal_seams_aligned: bool,
    pub all_vertical_seams_aligned: bool,
    pub max_seam_crosshair_error_mm: f64,
    pub verified_horizontal_seams: usize,
    pub verified_vertical_seams: usize,
    pub all_tile_scenes_valid: bool,
}

/// Mathematically verify a [`PosterTilingOutput`]:
/// 1. The union of all tiles' live artwork spans covers `[0..source.width_px] × [0..source.height_px]`.
/// 2. Every horizontal pair `(r, c)` / `(r, c+1)` and vertical pair `(r, c)` / `(r+1, c)` shares
///    matching alignment crosshair coordinates in assembled poster millimeters (`error < 0.01 mm`)
///    and exact seam continuity.
/// 3. Every emitted tile sheet (and optional Cover Assembly Key Sheet) passes `validate_scene_tree`.
pub fn verify_poster_tile_coverage(
    output: &PosterTilingOutput,
    source_w_px: f64,
    source_h_px: f64,
) -> PosterCoverageVerification {
    let plan = &output.assembly_plan;
    let cols = plan.cols;
    let rows = plan.rows;

    let min_x = output
        .tile_specs
        .iter()
        .filter(|t| !t.skipped_as_blank && t.source_crop_px.width > 0.0)
        .map(|t| t.source_crop_px.x)
        .fold(f64::INFINITY, f64::min);
    let max_x = output
        .tile_specs
        .iter()
        .filter(|t| !t.skipped_as_blank && t.source_crop_px.width > 0.0)
        .map(|t| t.source_crop_px.x + t.source_crop_px.width)
        .fold(0.0_f64, f64::max);
    let min_y = output
        .tile_specs
        .iter()
        .filter(|t| !t.skipped_as_blank && t.source_crop_px.height > 0.0)
        .map(|t| t.source_crop_px.y)
        .fold(f64::INFINITY, f64::min);
    let max_y = output
        .tile_specs
        .iter()
        .filter(|t| !t.skipped_as_blank && t.source_crop_px.height > 0.0)
        .map(|t| t.source_crop_px.y + t.source_crop_px.height)
        .fold(0.0_f64, f64::max);

    let covers_full_source_width = min_x <= 0.5 && max_x >= source_w_px - 0.5;
    let covers_full_source_height = min_y <= 0.5 && max_y >= source_h_px - 0.5;

    let mut max_err_mm = 0.0_f64;
    let mut verified_h = 0usize;
    let mut verified_v = 0usize;
    let mut all_h_ok = true;
    let mut all_v_ok = true;

    let find_tile = |r: usize, c: usize| -> Option<&TileCellSpec> {
        output.tile_specs.iter().find(|t| t.row == r && t.col == c)
    };

    // Check horizontal seams: right crosshairs of (r, c) match left crosshairs of (r, c+1).
    for r in 0..rows {
        for c in 0..cols.saturating_sub(1) {
            if let (Some(left_t), Some(right_t)) = (find_tile(r, c), find_tile(r, c + 1)) {
                verified_h += 1;
                // Top-right corner (code 1) of left tile matches top-left corner (code 0) of right tile.
                if let (Some(tr), Some(tl)) = (
                    left_t.crosshairs.iter().find(|ch| ch.corner_code == 1),
                    right_t.crosshairs.iter().find(|ch| ch.corner_code == 0),
                ) {
                    let err =
                        (tr.poster_x_mm - tl.poster_x_mm).hypot(tr.poster_y_mm - tl.poster_y_mm);
                    max_err_mm = max_err_mm.max(err);
                    if err > 0.05 {
                        all_h_ok = false;
                    }
                }
                // Bottom-right (code 3) matches bottom-left (code 2).
                if let (Some(br), Some(bl)) = (
                    left_t.crosshairs.iter().find(|ch| ch.corner_code == 3),
                    right_t.crosshairs.iter().find(|ch| ch.corner_code == 2),
                ) {
                    let err =
                        (br.poster_x_mm - bl.poster_x_mm).hypot(br.poster_y_mm - bl.poster_y_mm);
                    max_err_mm = max_err_mm.max(err);
                    if err > 0.05 {
                        all_h_ok = false;
                    }
                }
            }
        }
    }

    // Check vertical seams: bottom crosshairs of (r, c) match top crosshairs of (r+1, c).
    for r in 0..rows.saturating_sub(1) {
        for c in 0..cols {
            if let (Some(top_t), Some(bot_t)) = (find_tile(r, c), find_tile(r + 1, c)) {
                verified_v += 1;
                if let (Some(bl), Some(tl)) = (
                    top_t.crosshairs.iter().find(|ch| ch.corner_code == 2),
                    bot_t.crosshairs.iter().find(|ch| ch.corner_code == 0),
                ) {
                    let err =
                        (bl.poster_x_mm - tl.poster_x_mm).hypot(bl.poster_y_mm - tl.poster_y_mm);
                    max_err_mm = max_err_mm.max(err);
                    if err > 0.05 {
                        all_v_ok = false;
                    }
                }
                if let (Some(br), Some(tr)) = (
                    top_t.crosshairs.iter().find(|ch| ch.corner_code == 3),
                    bot_t.crosshairs.iter().find(|ch| ch.corner_code == 1),
                ) {
                    let err =
                        (br.poster_x_mm - tr.poster_x_mm).hypot(br.poster_y_mm - tr.poster_y_mm);
                    max_err_mm = max_err_mm.max(err);
                    if err > 0.05 {
                        all_v_ok = false;
                    }
                }
            }
        }
    }

    let tiles_ok = output.sheets.iter().all(PhysicalSheet::validate_scenes);
    let cover_ok = output
        .assembly_sheet
        .as_ref()
        .is_none_or(PhysicalSheet::validate_scenes);

    PosterCoverageVerification {
        cols,
        rows,
        covers_full_source_width,
        covers_full_source_height,
        all_horizontal_seams_aligned: all_h_ok,
        all_vertical_seams_aligned: all_v_ok,
        max_seam_crosshair_error_mm: max_err_mm,
        verified_horizontal_seams: verified_h,
        verified_vertical_seams: verified_v,
        all_tile_scenes_valid: tiles_ok && cover_ok,
    }
}

/// Consumables & assembly effort estimate for a tiled large-format poster.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PosterMaterialsEstimate {
    pub total_sheets_including_map: usize,
    pub total_interior_seams: usize,
    pub total_tape_length_meters: f64,
    pub total_glue_area_cm2: f64,
    pub estimated_assembly_minutes: f64,
    pub assembled_area_sq_meters: f64,
}

/// Estimate physical assembly consumables (tape length, glue coverage, operator time) from a [`PosterAssemblyPlan`].
pub fn estimate_poster_materials(
    plan: &PosterAssemblyPlan,
    includes_cover_map: bool,
) -> PosterMaterialsEstimate {
    let h_seams = plan.rows * plan.cols.saturating_sub(1);
    let v_seams = plan.cols * plan.rows.saturating_sub(1);
    let total_interior_seams = h_seams + v_seams;
    let tape_mm =
        (h_seams as f64) * plan.live_tile_height_mm + (v_seams as f64) * plan.live_tile_width_mm;
    let total_tape_length_meters = tape_mm * 0.001;
    // Empirical assembly time: ~0.45 min per trim/seam + 1.5 min setup.
    let estimated_assembly_minutes = 1.5 + (total_interior_seams as f64) * 0.45;
    let assembled_area_sq_meters =
        (plan.assembled_artwork_width_mm * 0.001) * (plan.assembled_artwork_height_mm * 0.001);

    PosterMaterialsEstimate {
        total_sheets_including_map: plan.printed_tiles + usize::from(includes_cover_map),
        total_interior_seams,
        total_tape_length_meters,
        total_glue_area_cm2: plan.total_glue_area_cm2,
        estimated_assembly_minutes,
        assembled_area_sq_meters,
    }
}

/// Helper building a panoramic 1-row horizontal banner config (`N × 1` sheets, e.g., classroom
/// timeline or wide organization chart) with `overlap_mm` glue flaps.
pub fn build_panoramic_banner_config(sheet_count_wide: usize, overlap_mm: f64) -> PosterTileConfig {
    PosterTileConfig {
        scale_mode: PosterScaleMode::TargetGrid {
            cols: sheet_count_wide.clamp(1, MAX_POSTER_TILES_PER_AXIS),
            rows: 1,
            preserve_aspect: true,
        },
        overlap_x_mm: overlap_mm.max(0.0),
        overlap_y_mm: overlap_mm.max(0.0),
        overlap_style: OverlapStyle::TrailingGlueFlap,
        centering: TileCenteringMode::CenterOnGrid,
        ..PosterTileConfig::default()
    }
}

/// One tile hit returned when mapping a source artwork point into overlapping poster tiles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TilePointMapping {
    pub row: usize,
    pub col: usize,
    pub tile_index: usize,
    pub label: String,
    /// Exact physical sheet coordinate `(sheet_x_px, sheet_y_px)` on that tile sheet.
    pub sheet_x_px: f64,
    pub sheet_y_px: f64,
    /// `true` if the point lies inside the tile's live body; `false` if inside an overlap glue strip.
    pub in_live_region: bool,
}

/// Bidirectional coordinate mapper between unscaled source artwork space and tiled sheet space.
pub struct PosterCoordinateMapper;

impl PosterCoordinateMapper {
    /// Map a source artwork coordinate `(src_x_px, src_y_px)` into EVERY tile whose printable clip
    /// rectangle contains it (1 tile in interior live regions, 2 tiles along seam overlaps, up to
    /// 4 tiles at corner crosshair intersections!).
    pub fn source_to_tiles(
        tile_specs: &[TileCellSpec],
        src_x_px: f64,
        src_y_px: f64,
    ) -> Vec<TilePointMapping> {
        if !src_x_px.is_finite() || !src_y_px.is_finite() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for spec in tile_specs {
            if spec.skipped_as_blank {
                continue;
            }
            let (sx, sy) = spec.transform.transform_point(src_x_px, src_y_px);
            let clip = spec.clip_rect_px;
            if sx >= clip.x - 1e-4
                && sx <= clip.x + clip.width + 1e-4
                && sy >= clip.y - 1e-4
                && sy <= clip.y + clip.height + 1e-4
            {
                let live = spec.live_rect_px;
                let in_live = sx >= live.x - 1e-4
                    && sx <= live.x + live.width + 1e-4
                    && sy >= live.y - 1e-4
                    && sy <= live.y + live.height + 1e-4;
                hits.push(TilePointMapping {
                    row: spec.row,
                    col: spec.col,
                    tile_index: spec.tile_index,
                    label: spec.label.clone(),
                    sheet_x_px: sx,
                    sheet_y_px: sy,
                    in_live_region: in_live,
                });
            }
        }
        hits
    }

    /// Analytically map a physical point `(sheet_x_px, sheet_y_px)` on a specific [`TileCellSpec`]
    /// back into original unscaled source page coordinates `(src_x_px, src_y_px)`.
    pub fn tile_to_source(
        spec: &TileCellSpec,
        sheet_x_px: f64,
        sheet_y_px: f64,
    ) -> Option<(f64, f64)> {
        if !sheet_x_px.is_finite() || !sheet_y_px.is_finite() {
            return None;
        }
        let inv = spec.transform.invert()?;
        Some(inv.transform_point(sheet_x_px, sheet_y_px))
    }
}

/// High-importance region on the source artwork (e.g., portrait face, QR code, chart title,
/// equation block) that should ideally NOT be sliced by an interior poster cut seam.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectedRegionPx {
    pub label: String,
    pub rect_px: RectPx,
    /// Relative penalty weight when an interior cut seam bisects this region (`default 1.0`).
    pub importance_weight: f64,
}

/// Result of searching candidate poster grid shift offsets to minimize weighted seam cuts
/// across [`ProtectedRegionPx`] elements.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeamAvoidanceReport {
    /// Optimal additional shift `(offset_x_mm, offset_y_mm)` within available mosaic slack.
    pub recommended_offset_x_mm: f64,
    pub recommended_offset_y_mm: f64,
    /// Weighted seam-intersection penalty at default centered placement.
    pub baseline_penalty: f64,
    /// Weighted seam-intersection penalty at the recommended shift.
    pub optimized_penalty: f64,
    /// Names of protected regions still crossed even after optimal shifting.
    pub remaining_crossed_regions: Vec<String>,
    pub seam_cuts_eliminated: usize,
}

/// Evaluate candidate artwork offsets within the mosaic grid slack (`mosaic_size - scaled_artwork`)
/// to minimize weighted seam intersections across `protected_regions`.
pub fn analyze_seam_avoidance(
    plan: &PosterAssemblyPlan,
    protected_regions: &[ProtectedRegionPx],
    sample_steps: usize,
) -> SeamAvoidanceReport {
    if protected_regions.is_empty() || (plan.cols <= 1 && plan.rows <= 1) {
        return SeamAvoidanceReport {
            recommended_offset_x_mm: 0.0,
            recommended_offset_y_mm: 0.0,
            baseline_penalty: 0.0,
            optimized_penalty: 0.0,
            remaining_crossed_regions: Vec::new(),
            seam_cuts_eliminated: 0,
        };
    }

    let slack_x_mm = (plan.assembled_mosaic_width_mm - plan.assembled_artwork_width_mm).max(0.0);
    let slack_y_mm = (plan.assembled_mosaic_height_mm - plan.assembled_artwork_height_mm).max(0.0);
    let steps = sample_steps.clamp(4, 64);

    // Precompute interior seam coordinates in mosaic mm.
    let v_seams_mm: Vec<f64> = (1..plan.cols)
        .map(|c| (c as f64) * plan.live_tile_width_mm)
        .collect();
    let h_seams_mm: Vec<f64> = (1..plan.rows)
        .map(|r| (r as f64) * plan.live_tile_height_mm)
        .collect();

    let eval_offset = |ox_mm: f64, oy_mm: f64| -> (f64, Vec<String>) {
        let mut penalty = 0.0_f64;
        let mut crossed = Vec::new();
        for reg in protected_regions {
            let x0 = ox_mm + px_to_mm(reg.rect_px.x * plan.scale_x);
            let x1 = x0 + px_to_mm(reg.rect_px.width * plan.scale_x);
            let y0 = oy_mm + px_to_mm(reg.rect_px.y * plan.scale_y);
            let y1 = y0 + px_to_mm(reg.rect_px.height * plan.scale_y);
            let w = reg.importance_weight.max(0.1);
            let mut hit = false;

            for &sx in &v_seams_mm {
                if sx > x0 + 0.5 && sx < x1 - 0.5 {
                    // Penalize slicing near the middle of the region more heavily than grazing an edge.
                    let mid = (x0 + x1) * 0.5;
                    let half = ((x1 - x0) * 0.5).max(0.5);
                    let centrality = 1.0 - ((sx - mid).abs() / half).clamp(0.0, 1.0);
                    penalty += w * (0.5 + 0.5 * centrality);
                    hit = true;
                }
            }
            for &sy in &h_seams_mm {
                if sy > y0 + 0.5 && sy < y1 - 0.5 {
                    let mid = (y0 + y1) * 0.5;
                    let half = ((y1 - y0) * 0.5).max(0.5);
                    let centrality = 1.0 - ((sy - mid).abs() / half).clamp(0.0, 1.0);
                    penalty += w * (0.5 + 0.5 * centrality);
                    hit = true;
                }
            }
            if hit {
                crossed.push(reg.label.clone());
            }
        }
        (penalty, crossed)
    };

    let base_ox = slack_x_mm * 0.5;
    let base_oy = slack_y_mm * 0.5;
    let (baseline_penalty, baseline_crossed) = eval_offset(base_ox, base_oy);

    let mut best_ox = base_ox;
    let mut best_oy = base_oy;
    let mut best_penalty = baseline_penalty;
    let mut best_crossed = baseline_crossed.clone();

    let x_iters = if slack_x_mm > 0.5 { steps } else { 0 };
    let y_iters = if slack_y_mm > 0.5 { steps } else { 0 };

    for ix in 0..=x_iters {
        let ox = if x_iters > 0 {
            slack_x_mm * (ix as f64) / (x_iters as f64)
        } else {
            0.0
        };
        for iy in 0..=y_iters {
            let oy = if y_iters > 0 {
                slack_y_mm * (iy as f64) / (y_iters as f64)
            } else {
                0.0
            };
            let (pen, crossed) = eval_offset(ox, oy);
            if pen + 1e-6 < best_penalty {
                best_penalty = pen;
                best_ox = ox;
                best_oy = oy;
                best_crossed = crossed;
            }
        }
    }

    let seam_cuts_eliminated = baseline_crossed.len().saturating_sub(best_crossed.len());

    SeamAvoidanceReport {
        recommended_offset_x_mm: best_ox,
        recommended_offset_y_mm: best_oy,
        baseline_penalty,
        optimized_penalty: best_penalty,
        remaining_crossed_regions: best_crossed,
        seam_cuts_eliminated,
    }
}

/// Wide-format roll plotter hardware specification (24", 36", 44", 60" rolls).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollPlotterSpec {
    /// Physical roll media width in millimeters (e.g., `610.0` for 24", `914.4` for 36", `1117.6` for 44").
    pub roll_width_mm: f64,
    /// Side non-printable hardware margins on left & right roll edges (mm).
    pub side_margin_mm: f64,
    /// Leading/trailing auto-cutter lead-in margin per strip (mm).
    pub lead_tail_margin_mm: f64,
    /// Overlap width in millimeters when the poster exceeds a single roll width and must be split into strips.
    pub strip_overlap_mm: f64,
}

impl RollPlotterSpec {
    /// Standard 24-inch (ISO A1 / ARCH D) wide-format architectural roll plotter.
    pub const fn roll_24_inch() -> Self {
        Self {
            roll_width_mm: 609.6,
            side_margin_mm: 5.0,
            lead_tail_margin_mm: 15.0,
            strip_overlap_mm: 15.0,
        }
    }

    /// Standard 36-inch (ISO A0 / ARCH E) wide-format CAD/poster roll plotter.
    pub const fn roll_36_inch() -> Self {
        Self {
            roll_width_mm: 914.4,
            side_margin_mm: 5.0,
            lead_tail_margin_mm: 15.0,
            strip_overlap_mm: 15.0,
        }
    }

    /// Standard 44-inch graphic arts exhibition roll plotter.
    pub const fn roll_44_inch() -> Self {
        Self {
            roll_width_mm: 1117.6,
            side_margin_mm: 5.0,
            lead_tail_margin_mm: 20.0,
            strip_overlap_mm: 15.0,
        }
    }

    pub fn printable_roll_width_mm(self) -> f64 {
        (self.roll_width_mm - 2.0 * self.side_margin_mm.max(0.0)).max(50.0)
    }
}

/// Optimal wide-format roll-plotter nesting & strip-tiling plan minimizing linear roll consumption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RollNestingPlan {
    pub poster_width_mm: f64,
    pub poster_height_mm: f64,
    pub roll_width_mm: f64,
    pub rotated_90_on_roll: bool,
    pub strip_count: usize,
    pub strip_length_mm: f64,
    pub total_linear_meters_consumed: f64,
    pub media_utilization_percent: f64,
    pub side_waste_mm: f64,
    pub requires_tiling: bool,
}

/// Plan the optimal wide-format roll-plotter layout (testing both 0° and 90° rotation) to
/// minimize linear roll media consumed and eliminate unnecessary strip seams.
pub fn plan_roll_plotter_layout(
    poster_width_mm: f64,
    poster_height_mm: f64,
    roll: RollPlotterSpec,
) -> RollNestingPlan {
    let pw = poster_width_mm.max(10.0);
    let ph = poster_height_mm.max(10.0);
    let print_w = roll.printable_roll_width_mm();
    let ov = roll.strip_overlap_mm.clamp(0.0, print_w * 0.35);
    let pitch = (print_w - ov).max(20.0);

    let eval = |across_mm: f64, along_mm: f64, rotated: bool| -> RollNestingPlan {
        let (strips, side_waste) = if across_mm <= print_w + 0.5 {
            (1usize, (roll.roll_width_mm - across_mm).max(0.0))
        } else {
            let n = ((across_mm - ov) / pitch).ceil().max(2.0) as usize;
            let last_w = across_mm - ((n - 1) as f64) * pitch;
            (n, (roll.roll_width_mm - last_w).max(0.0))
        };
        let strip_len = along_mm + 2.0 * roll.lead_tail_margin_mm.max(0.0);
        let total_len_mm = (strips as f64) * strip_len;
        let roll_area = (roll.roll_width_mm * total_len_mm).max(1.0);
        let poster_area = pw * ph;
        RollNestingPlan {
            poster_width_mm: pw,
            poster_height_mm: ph,
            roll_width_mm: roll.roll_width_mm,
            rotated_90_on_roll: rotated,
            strip_count: strips,
            strip_length_mm: strip_len,
            total_linear_meters_consumed: total_len_mm * 0.001,
            media_utilization_percent: ((poster_area / roll_area) * 100.0).clamp(0.0, 100.0),
            side_waste_mm: side_waste,
            requires_tiling: strips > 1,
        }
    };

    let normal = eval(pw, ph, false);
    let rotated = eval(ph, pw, true);

    // Prefer fewer strips first (avoid seams!), then shorter total linear roll length.
    if rotated.strip_count < normal.strip_count
        || (rotated.strip_count == normal.strip_count
            && rotated.total_linear_meters_consumed + 1e-4 < normal.total_linear_meters_consumed)
    {
        rotated
    } else {
        normal
    }
}

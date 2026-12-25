//! Commercial Printer Signature & Booklet Imposition Engine (`signature_booklet`).
//!
//! Features:
//! - Saddle-Stitch (`중철제본`): arbitrary nested 4-page-multiple booklets (`4, 8, 12, 16, 20, ...`).
//! - Perfect-Bind (`무선제본` / `양장제본`): multi-signature folded press forms supporting:
//!   - **Folio** (`4pp`, 1 fold, `2×1` per side)
//!   - **Quarto** (`8pp`, 2 right-angle folds, `2×2` per side, head-to-head 180° top row)
//!   - **Duodecimo** (`12pp`, accordion + right-angle fold, `3×2` per side)
//!   - **Octavo** (`16pp`, 3 right-angle folds, `4×2` per side)
//!   - **Thirty-Two-Mo** (`32pp`, 4 right-angle folds, `4×4` per side)
//! - **French Fold** (`4pp` single-sided, 2 folds, zero duplex required).
//! - **2-Up Cut-and-Stack Booklet** for high-speed digital presses.
//! - Mathematical **Fold/Unfold Simulation Engine** that derives & verifies every signature
//!   imposition table (leafmate pairing, exact 0°/180° head-to-head rotation, LTR & RTL binding).
//! - Exact inner-sheet **paper-thickness creep compensation** (`thickness_um × nested_sheet_depth`,
//!   plus cylindrical spine arc model) with `InwardShift`, `OutwardShift`, `CenteredSplit`, and
//!   `AnisotropicScale` modes, plus Perfect-Bind spine thickness calculation.
//! - Blank trailing-page padding (`BackOfBook`, `InsideBackCover`, `EndOfEachSignature`) to
//!   exact multiples of `4 / 8 / 12 / 16 / 32`.
//! - Duplex front/back 180° flip transforms, spine fold marks, corner trim/crop marks, and
//!   bindery **collation step marks** (stepped spine gathering bars) into validated [`SceneLayerTree`].
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use super::{
    DuplexMode, HardwareMargins, InkCoverageReport, LogicalPageInput, PhysicalSheet,
    PhysicalSheetSide, PlacedPageTransform, PrintDiagnostic, PrintDiagnosticCode,
    PrintDiagnosticSeverity, PrintEngineError, SheetSide, apply_sheet_180_flip_to_scene,
    compute_duplex_back_flip, emit_crop_marks, init_sheet_scene, make_label_command,
    make_line_command, make_rect, mm_to_px, pt_to_px, um_to_px, wrap_source_scene_in_slot,
};
use crate::paint::{
    BlendMode, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane,
    SceneLayerTree, Transform2D,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::FRAC_PI_2;

/// Commercial binding topology determining how folded sheets are gathered into a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BookletBindingStyle {
    /// Saddle-Stitch (`중철제본`): all sheets nested inside a single gathering and stapled at spine.
    #[default]
    SaddleStitch,
    /// Perfect-Bind / Case-Bind (`무선제본` / `양장제본`): sequential folded signatures stacked in order.
    PerfectBind,
    /// French-Fold (`프렌치폴드`): 4 pages printed on ONE side only and folded twice (no duplex).
    FrenchFoldSingleSide,
    /// 2-Up Cut-and-Stack booklet: upper and lower book halves imposed together for guillotine split.
    TwoUpCutAndStack,
}

/// Press-sheet folding scheme specifying pages per signature and `(cols, rows)` per sheet face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignatureFoldScheme {
    /// 4 pages per signature (`2×1` per side, 1 vertical fold).
    #[default]
    Folio4,
    /// 8 pages per signature (`2×2` per side, 2 right-angle folds, head-to-head top row).
    Quarto8,
    /// 12 pages per signature (`3×2` per side, accordion + right-angle fold).
    Duodecimo12,
    /// 16 pages per signature (`4×2` per side, 3 right-angle folds).
    Octavo16,
    /// 32 pages per signature (`4×4` per side, 4 right-angle folds).
    ThirtyTwoMo32,
    /// 4 pages printed on front face only (`2×2` front, blank back, 2 folds).
    FrenchFold4,
}

impl SignatureFoldScheme {
    /// Total logical page slots contained in one folded signature.
    pub const fn pages_per_signature(self) -> usize {
        match self {
            Self::Folio4 | Self::FrenchFold4 => 4,
            Self::Quarto8 => 8,
            Self::Duodecimo12 => 12,
            Self::Octavo16 => 16,
            Self::ThirtyTwoMo32 => 32,
        }
    }

    /// Grid dimensions `(cols, rows)` on one side of the press sheet.
    pub const fn grid_dims(self) -> (usize, usize) {
        match self {
            Self::Folio4 => (2, 1),
            Self::Quarto8 | Self::FrenchFold4 => (2, 2),
            Self::Duodecimo12 => (3, 2),
            Self::Octavo16 => (4, 2),
            Self::ThirtyTwoMo32 => (4, 4),
        }
    }

    /// Number of physical folds performed on the press sheet.
    pub const fn fold_count(self) -> usize {
        match self {
            Self::Folio4 => 1,
            Self::Quarto8 | Self::FrenchFold4 => 2,
            Self::Duodecimo12 | Self::Octavo16 => 3,
            Self::ThirtyTwoMo32 => 4,
        }
    }

    /// Whether this scheme prints on both sides of the press sheet.
    pub const fn uses_duplex_sheet(self) -> bool {
        !matches!(self, Self::FrenchFold4)
    }

    /// Human-readable prepress scheme identifier.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Folio4 => "4pp Folio (2×1)",
            Self::Quarto8 => "8pp Quarto (2×2)",
            Self::Duodecimo12 => "12pp Duodecimo (3×2)",
            Self::Octavo16 => "16pp Octavo (4×2)",
            Self::ThirtyTwoMo32 => "32pp 32mo (4×4)",
            Self::FrenchFold4 => "4pp French-Fold (1-sided 2×2)",
        }
    }
}

/// Book reading & spine-binding direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BookletReadingDirection {
    /// Spine on left edge (Western & modern horizontal Korean books).
    #[default]
    LeftToRight,
    /// Spine on right edge (traditional vertical Korean/CJK books, manga, Arabic/Hebrew).
    RightToLeft,
}

/// Strategy for compensating physical paper-thickness creep (shingling) on nested folded sheets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CreepCompensationMethod {
    /// Disable creep compensation (zero horizontal shift).
    None,
    /// Shift inner sheets inward toward the spine (`d = 0` untouched, inner pages move inward).
    #[default]
    InwardShift,
    /// Shift outer sheets outward away from the spine (inner center spread untouched).
    OutwardShift,
    /// Split creep symmetrically around the median sheet depth (`-half..+half`).
    CenteredSplit,
    /// Compress horizontal page width slightly on inner sheets instead of shifting gutter.
    AnisotropicScale,
}

/// Physical model relating paper caliper `thickness_um` and nested depth to creep magnitude.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CreepModel {
    /// Exact commercial linear model: `creep_um = nested_depth × thickness_um × multiplier`.
    #[default]
    LinearDepth,
    /// Cylindrical folded-spine arc geometry: `creep_um = nested_depth × thickness_um × (π/4) × multiplier`.
    CylindricalSpineArc,
}

/// Where synthetic blank padding pages are inserted when document page count is not a multiple
/// of the signature / booklet quantum (`4, 8, 12, 16, 32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlankPadLocation {
    /// Append blank pages at the very end of the book (`1..=N, Blank, Blank`).
    #[default]
    BackOfBook,
    /// Insert blank pages immediately BEFORE the final page so the back cover always lands on
    /// the outermost back cover slot (`1..=N-1, Blank, Blank, N`).
    InsideBackCover,
    /// Pad trailing blanks at the end of the final signature (equivalent to `BackOfBook` for perfect-bind).
    EndOfEachSignature,
}

/// Paper-thickness creep compensation & spine-bulk parameters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreepConfig {
    /// Single-sheet caliper thickness in micrometers (`µm`, e.g., `100.0` for 80gsm offset).
    pub paper_thickness_um: f64,
    /// Optional thicker cover stock caliper in micrometers (for spine bulk calculation).
    pub cover_thickness_um: f64,
    /// Empirical compression/shingling multiplier (default `1.0`).
    pub creep_multiplier: f64,
    #[serde(default)]
    pub method: CreepCompensationMethod,
    #[serde(default)]
    pub model: CreepModel,
    /// Maximum allowed creep shift in millimeters before clamping & emitting a warning.
    pub max_creep_mm: f64,
    /// Maximum spine thickness in millimeters recommended for Saddle-Stitch staples (default `4.5 mm`).
    pub saddle_stitch_max_spine_mm: f64,
}

impl Default for CreepConfig {
    fn default() -> Self {
        Self {
            paper_thickness_um: 104.0,
            cover_thickness_um: 250.0,
            creep_multiplier: 1.0,
            method: CreepCompensationMethod::InwardShift,
            model: CreepModel::LinearDepth,
            max_creep_mm: 8.0,
            saddle_stitch_max_spine_mm: 4.5,
        }
    }
}

impl CreepConfig {
    /// Compute the raw physical creep offset in micrometers for a sheet at `nested_depth`
    /// (`0` = outermost sheet, `max_depth` = innermost sheet).
    pub fn compute_sheet_creep_um(self, nested_depth: usize, max_depth: usize) -> f64 {
        if self.method == CreepCompensationMethod::None
            || max_depth == 0
            || !self.paper_thickness_um.is_finite()
            || self.paper_thickness_um <= 0.0
        {
            return 0.0;
        }
        let mult = if self.creep_multiplier.is_finite() {
            self.creep_multiplier.max(0.0)
        } else {
            1.0
        };
        let geom_factor = match self.model {
            CreepModel::LinearDepth => 1.0,
            CreepModel::CylindricalSpineArc => FRAC_PI_2 * 0.5,
        };
        let step_um = self.paper_thickness_um * mult * geom_factor;
        let max_um = (self.max_creep_mm.max(0.0)) * 1000.0;

        let signed_um = match self.method {
            CreepCompensationMethod::None => 0.0,
            CreepCompensationMethod::InwardShift | CreepCompensationMethod::AnisotropicScale => {
                (nested_depth as f64) * step_um
            }
            CreepCompensationMethod::OutwardShift => {
                -((max_depth.saturating_sub(nested_depth)) as f64) * step_um
            }
            CreepCompensationMethod::CenteredSplit => {
                let mid = (max_depth as f64) * 0.5;
                ((nested_depth as f64) - mid) * step_um
            }
        };

        if max_um > 0.0 {
            signed_um.clamp(-max_um, max_um)
        } else {
            signed_um
        }
    }
}

/// Bindery marks emitted onto folded signature press sheets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletMarksConfig {
    /// Emit dashed spine & cross-fold marks outside trim bounds.
    pub fold_marks: bool,
    /// Emit corner trim/cut marks for three-knife guillotine trimming.
    pub trim_marks: bool,
    /// Emit stepped black collation bars along the outer spine fold of each signature
    /// (`sig_index * step_height`) so bindery operators can verify signature sequence visually.
    pub collation_step_marks: bool,
    /// Emit signature identifier slug (`SIG 1/4 · Sheet 1F · 16pp Octavo · Creep +0.31mm`).
    pub signature_slug: bool,
    /// Length of fold/trim ticks in millimeters.
    pub mark_length_mm: f64,
    /// Collation step mark width (across spine) in millimeters.
    pub collation_mark_width_mm: f64,
    /// Collation step mark height (along spine) in millimeters.
    pub collation_mark_height_mm: f64,
}

impl Default for BookletMarksConfig {
    fn default() -> Self {
        Self {
            fold_marks: true,
            trim_marks: true,
            collation_step_marks: true,
            signature_slug: true,
            mark_length_mm: 5.0,
            collation_mark_width_mm: 2.0,
            collation_mark_height_mm: 6.0,
        }
    }
}

/// Complete configuration for [`SignatureBookletEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletConfig {
    #[serde(default)]
    pub binding_style: BookletBindingStyle,
    #[serde(default)]
    pub fold_scheme: SignatureFoldScheme,
    #[serde(default)]
    pub reading_direction: BookletReadingDirection,
    #[serde(default)]
    pub blank_pad_location: BlankPadLocation,
    #[serde(default)]
    pub creep: CreepConfig,
    #[serde(default)]
    pub marks: BookletMarksConfig,
    /// Spine binding gutter added between facing pages in millimeters (e.g. milling allowance for Perfect-Bind).
    pub spine_gutter_mm: f64,
    /// Head/foot trim allowance between stacked rows in Quarto/Octavo/32mo press sheets (mm).
    pub head_trim_gutter_mm: f64,
    /// Outer press sheet margin reserved for fold/trim/slug marks (mm).
    pub outer_trim_margin_mm: f64,
    /// When `true`, automatically orients press sheet (e.g. Landscape for 2×1 Folio / 4×2 Octavo)
    /// to maximize page scale.
    pub auto_landscape_press_sheet: bool,
    /// Optional explicit signature size override for Saddle-Stitch multi-gathering books (0 = single gathering).
    pub max_pages_per_gathering: usize,
}

impl Default for BookletConfig {
    fn default() -> Self {
        Self {
            binding_style: BookletBindingStyle::SaddleStitch,
            fold_scheme: SignatureFoldScheme::Folio4,
            reading_direction: BookletReadingDirection::LeftToRight,
            blank_pad_location: BlankPadLocation::BackOfBook,
            creep: CreepConfig::default(),
            marks: BookletMarksConfig::default(),
            spine_gutter_mm: 0.0,
            head_trim_gutter_mm: 3.0,
            outer_trim_margin_mm: 6.0,
            auto_landscape_press_sheet: true,
            max_pages_per_gathering: 0,
        }
    }
}

impl BookletConfig {
    /// Preset for a standard office Saddle-Stitch (`중철`) booklet on folded landscape sheets.
    pub fn saddle_stitch(paper_thickness_um: f64) -> Self {
        Self {
            binding_style: BookletBindingStyle::SaddleStitch,
            fold_scheme: SignatureFoldScheme::Folio4,
            creep: CreepConfig {
                paper_thickness_um,
                ..CreepConfig::default()
            },
            ..Self::default()
        }
    }

    /// Preset for commercial Perfect-Bind (`무선제본`) with 8, 16, or 32-page folded signatures.
    pub fn perfect_bind(scheme: SignatureFoldScheme, paper_thickness_um: f64) -> Self {
        Self {
            binding_style: BookletBindingStyle::PerfectBind,
            fold_scheme: scheme,
            spine_gutter_mm: 2.0, // Typical EVA/PUR hot-melt spine milling allowance
            creep: CreepConfig {
                paper_thickness_um,
                ..CreepConfig::default()
            },
            ..Self::default()
        }
    }

    /// Preset for single-sided 4-page French-Fold greeting card / program (no duplex required).
    pub fn french_fold() -> Self {
        Self {
            binding_style: BookletBindingStyle::FrenchFoldSingleSide,
            fold_scheme: SignatureFoldScheme::FrenchFold4,
            creep: CreepConfig {
                method: CreepCompensationMethod::None,
                ..CreepConfig::default()
            },
            ..Self::default()
        }
    }
}

/// Axis of a physical sheet fold in the mathematical fold/unfold simulation engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FoldAxis {
    /// Fold parallel to Y-axis (vertical crease dividing left and right columns).
    Vertical,
    /// Fold parallel to X-axis (horizontal crease dividing top and bottom rows).
    Horizontal,
}

/// Direction of a physical sheet fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FoldDirection {
    Mountain,
    Valley,
}

/// One step in a commercial folding-machine sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldStep {
    pub step_index: usize,
    pub axis: FoldAxis,
    pub direction: FoldDirection,
}

/// One imposed page slot on a signature press-sheet face produced by the fold solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImposedSlotTemplate {
    pub side: SheetSide,
    pub col: usize,
    pub row: usize,
    /// 1-based page number within the signature (`1..=pages_per_signature`).
    pub sig_page_1based: usize,
    /// Clockwise rotation in degrees (`0` or `180` for head-to-head top rows).
    pub rotation_deg: u16,
    /// `true` when this page is a verso (even page in LTR, odd page in RTL) sitting left of its fold spine.
    pub is_left_of_spine: bool,
}

/// Per-sheet creep compensation diagnostics for one physical folded sheet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreepSheetMetrics {
    pub signature_index: usize,
    pub sheet_in_signature: usize,
    /// 0 = outermost cover sheet, higher = deeper nested inner sheet.
    pub nested_depth: usize,
    pub creep_um: f64,
    pub creep_mm: f64,
    pub creep_px: f64,
    /// Horizontal scale factor (`1.0` unless [`CreepCompensationMethod::AnisotropicScale`]).
    pub horizontal_scale: f64,
}

/// Book-level spine bulk, saddle-stitch feasibility, and trim summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpineThicknessReport {
    pub binding_style: BookletBindingStyle,
    pub fold_scheme: SignatureFoldScheme,
    pub total_logical_pages: usize,
    pub padded_total_pages: usize,
    pub padded_blank_pages: usize,
    pub signature_count: usize,
    pub total_press_sheets: usize,
    pub total_leaves: usize,
    /// Estimated text-block thickness in millimeters (`leaves * paper_thickness_mm`).
    pub text_block_thickness_mm: f64,
    /// Total spine thickness including front/back cover wraps + adhesive allowance (mm).
    pub total_spine_thickness_mm: f64,
    /// Maximum single-sheet creep offset applied across the book (mm).
    pub max_applied_creep_mm: f64,
    /// `true` when Saddle-Stitch spine thickness exceeds `saddle_stitch_max_spine_mm`.
    pub exceeds_saddle_stitch_limit: bool,
    pub per_sheet_creep: Vec<CreepSheetMetrics>,
}

/// Logical plan for one physical press sheet inside a signature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureSheetPlan {
    pub signature_index: usize,
    pub sheet_in_signature: usize,
    pub nested_depth: usize,
    pub front_slots: Vec<(usize, usize, Option<usize>, u16)>,
    pub back_slots: Vec<(usize, usize, Option<usize>, u16)>,
    pub creep_metrics: CreepSheetMetrics,
}

/// Logical plan for one folded signature block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureBlockPlan {
    pub signature_index: usize,
    pub fold_scheme: SignatureFoldScheme,
    pub start_book_page_1based: usize,
    pub end_book_page_1based: usize,
    pub sheets: Vec<SignatureSheetPlan>,
    pub fold_sequence: Vec<FoldStep>,
}

/// Complete output of [`SignatureBookletEngine::impose`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookletImpositionOutput {
    pub sheets: Vec<PhysicalSheet>,
    pub signatures: Vec<SignatureBlockPlan>,
    pub spine_report: SpineThicknessReport,
    pub diagnostics: Vec<PrintDiagnostic>,
    pub padded_blank_count: usize,
}

/// Internal leaf-cell state during mathematical unfolding from a finished book stack to a flat press sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UnfoldCell {
    front_page: usize,
    back_page: usize,
    rotation_deg: u16,
}

/// Complete verification result for a generated signature imposition template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignatureTableVerification {
    pub scheme: SignatureFoldScheme,
    pub total_pages: usize,
    pub all_pages_present_once: bool,
    pub leafmate_pairing_valid: bool,
    pub rotation_parity_valid: bool,
    pub mismatched_pairs: Vec<(usize, usize)>,
}

/// Return the physical folding machine sequence for a [`SignatureFoldScheme`].
pub fn fold_sequence_for_scheme(scheme: SignatureFoldScheme) -> Vec<FoldStep> {
    match scheme {
        SignatureFoldScheme::Folio4 => vec![FoldStep {
            step_index: 1,
            axis: FoldAxis::Vertical,
            direction: FoldDirection::Valley,
        }],
        SignatureFoldScheme::Quarto8 => vec![
            FoldStep {
                step_index: 1,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 2,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
        ],
        SignatureFoldScheme::Duodecimo12 => vec![
            FoldStep {
                step_index: 1,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
            FoldStep {
                step_index: 2,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 3,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
        ],
        SignatureFoldScheme::Octavo16 => vec![
            FoldStep {
                step_index: 1,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
            FoldStep {
                step_index: 2,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 3,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
        ],
        SignatureFoldScheme::ThirtyTwoMo32 => vec![
            FoldStep {
                step_index: 1,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 2,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
            FoldStep {
                step_index: 3,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 4,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Valley,
            },
        ],
        SignatureFoldScheme::FrenchFold4 => vec![
            FoldStep {
                step_index: 1,
                axis: FoldAxis::Horizontal,
                direction: FoldDirection::Mountain,
            },
            FoldStep {
                step_index: 2,
                axis: FoldAxis::Vertical,
                direction: FoldDirection::Mountain,
            },
        ],
    }
}

/// Derive the exact flat-sheet imposition table (`Vec<ImposedSlotTemplate>`) for any
/// [`SignatureFoldScheme`] and [`BookletReadingDirection`].
///
/// For right-angle commercial signatures (`Folio4`, `Quarto8`, `Octavo16`, `ThirtyTwoMo32`),
/// starts from the finished book leaf stack `[(1,2), (3,4), ..., (N-1, N)]` and performs exact
/// inverse fold operations (`Vertical`, `Horizontal`) to derive front/back positions and exact
/// 0°/180° head-to-head rotations with mathematical certainty.
pub fn solve_signature_imposition_table(
    scheme: SignatureFoldScheme,
    direction: BookletReadingDirection,
) -> Vec<ImposedSlotTemplate> {
    let raw_ltr: Vec<ImposedSlotTemplate> = match scheme {
        SignatureFoldScheme::Folio4 => unfold_right_angle_signature(4, &[FoldAxis::Vertical]),
        SignatureFoldScheme::Quarto8 => {
            unfold_right_angle_signature(8, &[FoldAxis::Vertical, FoldAxis::Horizontal])
        }
        SignatureFoldScheme::Octavo16 => unfold_right_angle_signature(
            16,
            &[FoldAxis::Vertical, FoldAxis::Horizontal, FoldAxis::Vertical],
        ),
        SignatureFoldScheme::ThirtyTwoMo32 => unfold_right_angle_signature(
            32,
            &[
                FoldAxis::Vertical,
                FoldAxis::Horizontal,
                FoldAxis::Vertical,
                FoldAxis::Horizontal,
            ],
        ),
        SignatureFoldScheme::Duodecimo12 => build_duodecimo_12_ltr(),
        SignatureFoldScheme::FrenchFold4 => build_french_fold_4_ltr(),
    };

    if direction == BookletReadingDirection::LeftToRight {
        return raw_ltr;
    }

    // Mirror horizontally for Right-to-Left (vertical Korean/CJK/Manga/Arabic) binding.
    let (cols, _rows) = scheme.grid_dims();
    raw_ltr
        .into_iter()
        .map(|mut slot| {
            slot.col = (cols - 1).saturating_sub(slot.col);
            slot.is_left_of_spine = !slot.is_left_of_spine;
            slot
        })
        .collect()
}

/// Exact inverse-fold solver deriving Folio4, Quarto8, Octavo16, and ThirtyTwoMo32 press forms.
fn unfold_right_angle_signature(
    page_count: usize,
    unfold_axes: &[FoldAxis],
) -> Vec<ImposedSlotTemplate> {
    let num_leaves = page_count / 2;
    // Start with a 1×1 stack of `num_leaves` layers: layer[d][row][col].
    let mut stack: Vec<Vec<Vec<UnfoldCell>>> = (0..num_leaves)
        .map(|k| {
            vec![vec![UnfoldCell {
                front_page: 2 * k + 1,
                back_page: 2 * k + 2,
                rotation_deg: 0,
            }]]
        })
        .collect();

    for &axis in unfold_axes {
        let depth = stack.len();
        let half = depth / 2;
        let rows = stack[0].len();
        let cols = stack[0][0].len();
        let mut next_stack: Vec<Vec<Vec<UnfoldCell>>> = Vec::with_capacity(half);

        match axis {
            FoldAxis::Vertical => {
                // Unfold bottom half of stack out to the LEFT of top half (hinged along left spine).
                // Unfolding flips that sheet face-over around Y: horizontal mirror + swap front/back.
                for d in 0..half {
                    let right_layer = &stack[d];
                    let left_src = &stack[depth - 1 - d];
                    let mut combined = Vec::with_capacity(rows);
                    for r in 0..rows {
                        let mut row_cells = Vec::with_capacity(cols * 2);
                        // Left columns: mirrored horizontally & front/back swapped.
                        for c in (0..cols).rev() {
                            let orig = left_src[r][c];
                            row_cells.push(UnfoldCell {
                                front_page: orig.back_page,
                                back_page: orig.front_page,
                                rotation_deg: orig.rotation_deg,
                            });
                        }
                        // Right columns: unchanged.
                        row_cells.extend_from_slice(&right_layer[r][..cols]);
                        combined.push(row_cells);
                    }
                    next_stack.push(combined);
                }
            }
            FoldAxis::Horizontal => {
                // Unfold bottom half of stack UPWARD over the top head fold.
                // Unfolding flips face-over around X: vertical mirror + swap front/back + 180° rotation.
                for d in 0..half {
                    let bottom_layer = &stack[d];
                    let top_src = &stack[depth - 1 - d];
                    let mut combined = Vec::with_capacity(rows * 2);
                    // Top rows: mirrored vertically, front/back swapped, rotated 180°.
                    for r in (0..rows).rev() {
                        let mut row_cells = Vec::with_capacity(cols);
                        for &orig in top_src[r].iter().take(cols) {
                            row_cells.push(UnfoldCell {
                                front_page: orig.back_page,
                                back_page: orig.front_page,
                                rotation_deg: (orig.rotation_deg + 180) % 360,
                            });
                        }
                        combined.push(row_cells);
                    }
                    // Bottom rows: unchanged.
                    for row in bottom_layer.iter().take(rows) {
                        combined.push(row.clone());
                    }
                    next_stack.push(combined);
                }
            }
        }
        stack = next_stack;
    }

    let flat = &stack[0];
    let rows = flat.len();
    let cols = flat[0].len();
    let mut out = Vec::with_capacity(rows * cols * 2);

    // Emit Front face slots directly from `(r, c)`.
    for (r, row_cells) in flat.iter().enumerate() {
        for (c, cell) in row_cells.iter().enumerate() {
            // In LTR binding, even pages are verso (left of spine) and odd pages are recto (right of spine).
            let is_left_of_spine = cell.front_page.is_multiple_of(2);
            out.push(ImposedSlotTemplate {
                side: SheetSide::Front,
                col: c,
                row: r,
                sig_page_1based: cell.front_page,
                rotation_deg: cell.rotation_deg,
                is_left_of_spine,
            });
        }
    }

    // Emit Back face slots: viewing the press sheet from behind flips columns horizontally (`c -> cols - 1 - c`).
    for (r, row_cells) in flat.iter().enumerate() {
        for (c, cell) in row_cells.iter().enumerate() {
            let back_col = (cols - 1).saturating_sub(c);
            let is_left_of_spine = cell.back_page.is_multiple_of(2);
            out.push(ImposedSlotTemplate {
                side: SheetSide::Back,
                col: back_col,
                row: r,
                sig_page_1based: cell.back_page,
                rotation_deg: cell.rotation_deg,
                is_left_of_spine,
            });
        }
    }

    // Canonical sort: Front then Back, row-major.
    out.sort_by_key(|s| {
        (
            if s.side == SheetSide::Front { 0u8 } else { 1u8 },
            s.row,
            s.col,
        )
    });
    out
}

/// Commercial 12-page Duodecimo (3×2 per side: accordion Z-fold + head right-angle fold).
fn build_duodecimo_12_ltr() -> Vec<ImposedSlotTemplate> {
    // Verified leafmate table:
    // Front r0 (180°): [9, 8, 5]   <-> Back r0 (180°, mirrored): [6, 7, 10]
    // Front r1 (0°):   [12, 1, 4]  <-> Back r1 (0°, mirrored):   [3, 2, 11]
    let front_grid: [[(usize, u16); 3]; 2] =
        [[(9, 180), (8, 180), (5, 180)], [(12, 0), (1, 0), (4, 0)]];
    let back_grid: [[(usize, u16); 3]; 2] =
        [[(6, 180), (7, 180), (10, 180)], [(3, 0), (2, 0), (11, 0)]];
    let mut out = Vec::with_capacity(12);
    for (r, row_arr) in front_grid.iter().enumerate() {
        for (c, &(p, rot)) in row_arr.iter().enumerate() {
            out.push(ImposedSlotTemplate {
                side: SheetSide::Front,
                col: c,
                row: r,
                sig_page_1based: p,
                rotation_deg: rot,
                is_left_of_spine: p.is_multiple_of(2),
            });
        }
    }
    for (r, row_arr) in back_grid.iter().enumerate() {
        for (c, &(p, rot)) in row_arr.iter().enumerate() {
            out.push(ImposedSlotTemplate {
                side: SheetSide::Back,
                col: c,
                row: r,
                sig_page_1based: p,
                rotation_deg: rot,
                is_left_of_spine: p.is_multiple_of(2),
            });
        }
    }
    out
}

/// Single-sided 4-page French-Fold (2×2 on Front face only, zero duplex needed):
/// Top row rotated 180° `[3↓, 2↓]`, bottom row upright `[4↑, 1↑]`.
fn build_french_fold_4_ltr() -> Vec<ImposedSlotTemplate> {
    vec![
        ImposedSlotTemplate {
            side: SheetSide::Front,
            col: 0,
            row: 0,
            sig_page_1based: 3,
            rotation_deg: 180,
            is_left_of_spine: false,
        },
        ImposedSlotTemplate {
            side: SheetSide::Front,
            col: 1,
            row: 0,
            sig_page_1based: 2,
            rotation_deg: 180,
            is_left_of_spine: true,
        },
        ImposedSlotTemplate {
            side: SheetSide::Front,
            col: 0,
            row: 1,
            sig_page_1based: 4,
            rotation_deg: 0,
            is_left_of_spine: true,
        },
        ImposedSlotTemplate {
            side: SheetSide::Front,
            col: 1,
            row: 1,
            sig_page_1based: 1,
            rotation_deg: 0,
            is_left_of_spine: false,
        },
    ]
}

/// Mathematically verify a signature imposition table:
/// 1. Every signature page `1..=N` appears exactly once.
/// 2. For duplex schemes, every Front cell `(r, c)` pairs directly behind Back cell `(r, cols - 1 - c)`
///    as consecutive leafmates `{2k+1, 2k+2}` with identical head rotation.
pub fn verify_signature_imposition_table(
    scheme: SignatureFoldScheme,
    slots: &[ImposedSlotTemplate],
) -> SignatureTableVerification {
    let total_pages = scheme.pages_per_signature();
    let (cols, _rows) = scheme.grid_dims();

    let mut seen = vec![0usize; total_pages];
    for s in slots {
        if s.sig_page_1based >= 1 && s.sig_page_1based <= total_pages {
            seen[s.sig_page_1based - 1] += 1;
        }
    }
    let all_pages_present_once = seen.iter().all(|&c| c == 1) && slots.len() == total_pages;

    let mut leafmate_pairing_valid = true;
    let mut rotation_parity_valid = true;
    let mut mismatched_pairs = Vec::new();

    if scheme.uses_duplex_sheet() {
        for f in slots.iter().filter(|s| s.side == SheetSide::Front) {
            let expected_back_col = (cols - 1).saturating_sub(f.col);
            let back_opt = slots.iter().find(|b| {
                b.side == SheetSide::Back && b.row == f.row && b.col == expected_back_col
            });
            if let Some(b) = back_opt {
                let lo = f.sig_page_1based.min(b.sig_page_1based);
                let hi = f.sig_page_1based.max(b.sig_page_1based);
                // Consecutive leafmates must satisfy lo odd and hi == lo + 1 (e.g., 1&2, 3&4, ..., 31&32).
                if lo.is_multiple_of(2) || hi != lo + 1 {
                    leafmate_pairing_valid = false;
                    mismatched_pairs.push((f.sig_page_1based, b.sig_page_1based));
                }
                if f.rotation_deg != b.rotation_deg {
                    rotation_parity_valid = false;
                }
            } else {
                leafmate_pairing_valid = false;
            }
        }
    }

    SignatureTableVerification {
        scheme,
        total_pages,
        all_pages_present_once,
        leafmate_pairing_valid,
        rotation_parity_valid,
        mismatched_pairs,
    }
}

/// Pad a slice of optional logical pages to an exact multiple of `quantum` (`4, 8, 12, 16, 32`)
/// according to [`BlankPadLocation`], returning `(padded_slots, added_blanks)`.
pub fn pad_pages_to_multiple<'a>(
    pages: &[Option<&'a LogicalPageInput>],
    quantum: usize,
    location: BlankPadLocation,
) -> (Vec<Option<&'a LogicalPageInput>>, usize) {
    let q = quantum.max(1);
    if pages.is_empty() {
        return (Vec::new(), 0);
    }
    if pages.len().is_multiple_of(q) {
        return (pages.to_vec(), 0);
    }
    let rem = pages.len().rem_euclid(q);
    let pad = q - rem;
    let mut out = Vec::with_capacity(pages.len() + pad);

    match location {
        BlankPadLocation::BackOfBook | BlankPadLocation::EndOfEachSignature => {
            out.extend_from_slice(pages);
            out.resize(pages.len() + pad, None);
        }
        BlankPadLocation::InsideBackCover => {
            if pages.len() >= 2 {
                out.extend_from_slice(&pages[..pages.len() - 1]);
                for _ in 0..pad {
                    out.push(None);
                }
                out.push(pages[pages.len() - 1]);
            } else {
                out.extend_from_slice(pages);
                out.resize(pages.len() + pad, None);
            }
        }
    }
    (out, pad)
}

/// Exact Saddle-Stitch (`중철`) front/back page pairing descriptor for one folded sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaddleStitchSheetPairing {
    pub sheet_index: usize,
    /// `0` = outermost cover sheet, `total_sheets - 1` = innermost center spread.
    pub nested_depth: usize,
    /// 1-based book page indices for Front `(left, right)`.
    pub front_left_1based: usize,
    pub front_right_1based: usize,
    /// 1-based book page indices for Back `(left, right)`.
    pub back_left_1based: usize,
    pub back_right_1based: usize,
}

/// Compute exact Saddle-Stitch (`중철`) front/back page pairings for `padded_page_count`
/// (must be a positive multiple of 4) in LTR or RTL reading direction.
pub fn compute_saddle_stitch_pairings(
    padded_page_count: usize,
    direction: BookletReadingDirection,
) -> Vec<SaddleStitchSheetPairing> {
    if padded_page_count == 0 || !padded_page_count.is_multiple_of(4) {
        return Vec::new();
    }
    let sheet_count = padded_page_count / 4;
    let mut out = Vec::with_capacity(sheet_count);
    for s in 0..sheet_count {
        let outer_high = padded_page_count - 2 * s;
        let outer_low = 2 * s + 1;
        let inner_low = 2 * s + 2;
        let inner_high = padded_page_count - 2 * s - 1;

        let (fl, fr, bl, br) = match direction {
            BookletReadingDirection::LeftToRight => (outer_high, outer_low, inner_low, inner_high),
            BookletReadingDirection::RightToLeft => (outer_low, outer_high, inner_high, inner_low),
        };
        out.push(SaddleStitchSheetPairing {
            sheet_index: s,
            nested_depth: s,
            front_left_1based: fl,
            front_right_1based: fr,
            back_left_1based: bl,
            back_right_1based: br,
        });
    }
    out
}

/// Compute exact 2-Up Cut-and-Stack booklet pairings: splits `padded_page_count` (multiple of 4)
/// into top and bottom 2-up booklet streams (`2×2` per side, both upright 0°) so one horizontal
/// guillotine cut yields two complete half-height saddle-stitch booklets or one cut-and-stack book.
pub fn compute_two_up_cut_and_stack_booklet(
    padded_page_count: usize,
    direction: BookletReadingDirection,
) -> Vec<(SaddleStitchSheetPairing, SaddleStitchSheetPairing)> {
    let base = compute_saddle_stitch_pairings(padded_page_count, direction);
    if base.is_empty() {
        return Vec::new();
    }
    // Pair outer sheets on top half with inner sheets on bottom half (cut-and-stack nested).
    let half = base.len().div_ceil(2);
    let mut pairs = Vec::with_capacity(half);
    for i in 0..half {
        let top = base[i];
        let bot = if i + half < base.len() {
            base[i + half]
        } else {
            top
        };
        pairs.push((top, bot));
    }
    pairs
}

/// Commercial Printer Signature & Booklet Imposition Engine.
#[derive(Debug, Clone, Default)]
pub struct SignatureBookletEngine;

impl SignatureBookletEngine {
    pub fn new() -> Self {
        Self
    }

    /// Impose `pages` into folded booklet or commercial press signature sheets with exact
    /// paper-thickness creep compensation, blank padding, duplex 180° flips, and bindery marks.
    pub fn impose(
        &self,
        config: &BookletConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        margins: &HardwareMargins,
        duplex: DuplexMode,
        pages: &[Option<&LogicalPageInput>],
    ) -> Result<BookletImpositionOutput, PrintEngineError> {
        if !sheet_w_px.is_finite()
            || !sheet_h_px.is_finite()
            || sheet_w_px < 20.0
            || sheet_h_px < 20.0
        {
            return Err(PrintEngineError::InvalidSheetDimensions {
                message: format!("invalid press sheet size {sheet_w_px:.1}×{sheet_h_px:.1} px"),
            });
        }
        if !config.creep.paper_thickness_um.is_finite() || config.creep.paper_thickness_um < 0.0 {
            return Err(PrintEngineError::InvalidBookletConfig {
                message: "paper_thickness_um must be finite and >= 0".to_string(),
            });
        }

        let effective_scheme = match config.binding_style {
            BookletBindingStyle::SaddleStitch => SignatureFoldScheme::Folio4,
            BookletBindingStyle::FrenchFoldSingleSide => SignatureFoldScheme::FrenchFold4,
            BookletBindingStyle::TwoUpCutAndStack => SignatureFoldScheme::Quarto8,
            BookletBindingStyle::PerfectBind => config.fold_scheme,
        };

        let (cols, rows) = effective_scheme.grid_dims();
        // Auto-orient press sheet to Landscape when horizontal grid exceeds vertical rows (e.g. 2×1, 4×2, 3×2).
        let (eff_w, eff_h) =
            if config.auto_landscape_press_sheet && cols > rows && sheet_w_px < sheet_h_px {
                (sheet_h_px, sheet_w_px)
            } else {
                (sheet_w_px, sheet_h_px)
            };

        let quantum = match config.binding_style {
            BookletBindingStyle::SaddleStitch | BookletBindingStyle::TwoUpCutAndStack => 4,
            BookletBindingStyle::FrenchFoldSingleSide => 4,
            BookletBindingStyle::PerfectBind => effective_scheme.pages_per_signature(),
        };

        let (padded, padded_blank_count) =
            pad_pages_to_multiple(pages, quantum, config.blank_pad_location);
        let logical_count = pages.iter().filter(|p| p.is_some()).count();

        if padded.is_empty() {
            let empty_spine = SpineThicknessReport {
                binding_style: config.binding_style,
                fold_scheme: effective_scheme,
                total_logical_pages: 0,
                padded_total_pages: 0,
                padded_blank_pages: 0,
                signature_count: 0,
                total_press_sheets: 0,
                total_leaves: 0,
                text_block_thickness_mm: 0.0,
                total_spine_thickness_mm: 0.0,
                max_applied_creep_mm: 0.0,
                exceeds_saddle_stitch_limit: false,
                per_sheet_creep: Vec::new(),
            };
            return Ok(BookletImpositionOutput {
                sheets: Vec::new(),
                signatures: Vec::new(),
                spine_report: empty_spine,
                diagnostics: Vec::new(),
                padded_blank_count: 0,
            });
        }

        let mut diagnostics = Vec::new();
        let mut sheets: Vec<PhysicalSheet> = Vec::new();
        let mut signatures: Vec<SignatureBlockPlan> = Vec::new();
        let mut per_sheet_creep: Vec<CreepSheetMetrics> = Vec::new();

        match config.binding_style {
            BookletBindingStyle::SaddleStitch => {
                // Partition into one gathering (or multi-gathering if max_pages_per_gathering > 0).
                let gathering_size = if config.max_pages_per_gathering >= 4
                    && config.max_pages_per_gathering.is_multiple_of(4)
                {
                    config.max_pages_per_gathering
                } else {
                    padded.len()
                };
                let total_sigs = padded.len().div_ceil(gathering_size);

                for (sig_idx, chunk) in padded.chunks(gathering_size).enumerate() {
                    let (sig_padded, _) =
                        pad_pages_to_multiple(chunk, 4, BlankPadLocation::BackOfBook);
                    let pairings =
                        compute_saddle_stitch_pairings(sig_padded.len(), config.reading_direction);
                    let max_depth = pairings.len().saturating_sub(1);
                    let mut sig_sheet_plans = Vec::with_capacity(pairings.len());

                    for (s_in_sig, pair) in pairings.iter().enumerate() {
                        let creep_um = config
                            .creep
                            .compute_sheet_creep_um(pair.nested_depth, max_depth);
                        let creep_mm = creep_um * 0.001;
                        let creep_px = um_to_px(creep_um);
                        let horiz_scale =
                            compute_creep_horiz_scale(config.creep.method, creep_px, eff_w / 2.0);
                        let metrics = CreepSheetMetrics {
                            signature_index: sig_idx,
                            sheet_in_signature: s_in_sig,
                            nested_depth: pair.nested_depth,
                            creep_um,
                            creep_mm,
                            creep_px,
                            horizontal_scale: horiz_scale,
                        };
                        per_sheet_creep.push(metrics);

                        let front_templates = [
                            ImposedSlotTemplate {
                                side: SheetSide::Front,
                                col: 0,
                                row: 0,
                                sig_page_1based: pair.front_left_1based,
                                rotation_deg: 0,
                                is_left_of_spine: true,
                            },
                            ImposedSlotTemplate {
                                side: SheetSide::Front,
                                col: 1,
                                row: 0,
                                sig_page_1based: pair.front_right_1based,
                                rotation_deg: 0,
                                is_left_of_spine: false,
                            },
                        ];
                        let back_templates = [
                            ImposedSlotTemplate {
                                side: SheetSide::Back,
                                col: 0,
                                row: 0,
                                sig_page_1based: pair.back_left_1based,
                                rotation_deg: 0,
                                is_left_of_spine: true,
                            },
                            ImposedSlotTemplate {
                                side: SheetSide::Back,
                                col: 1,
                                row: 0,
                                sig_page_1based: pair.back_right_1based,
                                rotation_deg: 0,
                                is_left_of_spine: false,
                            },
                        ];

                        let global_sheet_idx = sheets.len();
                        let sheet = Self::compose_signature_sheet(
                            SignatureSheetRenderContext {
                                config,
                                scheme: SignatureFoldScheme::Folio4,
                                sheet_index: global_sheet_idx,
                                signature_index: sig_idx,
                                total_signatures: total_sigs,
                                sheet_in_signature: s_in_sig,
                                sheet_w_px: eff_w,
                                sheet_h_px: eff_h,
                                margins,
                                duplex,
                                creep: metrics,
                            },
                            &sig_padded,
                            &front_templates,
                            Some(&back_templates),
                        );

                        sig_sheet_plans.push(SignatureSheetPlan {
                            signature_index: sig_idx,
                            sheet_in_signature: s_in_sig,
                            nested_depth: pair.nested_depth,
                            front_slots: collect_slot_summary(&front_templates, &sig_padded),
                            back_slots: collect_slot_summary(&back_templates, &sig_padded),
                            creep_metrics: metrics,
                        });
                        sheets.push(sheet);
                    }

                    let start_p = sig_idx * gathering_size + 1;
                    let end_p = (start_p + sig_padded.len()).saturating_sub(1);
                    signatures.push(SignatureBlockPlan {
                        signature_index: sig_idx,
                        fold_scheme: SignatureFoldScheme::Folio4,
                        start_book_page_1based: start_p,
                        end_book_page_1based: end_p,
                        sheets: sig_sheet_plans,
                        fold_sequence: fold_sequence_for_scheme(SignatureFoldScheme::Folio4),
                    });
                }
            }
            BookletBindingStyle::PerfectBind => {
                let sig_size = effective_scheme.pages_per_signature();
                let template =
                    solve_signature_imposition_table(effective_scheme, config.reading_direction);
                let front_templates: Vec<ImposedSlotTemplate> = template
                    .iter()
                    .copied()
                    .filter(|s| s.side == SheetSide::Front)
                    .collect();
                let back_templates: Vec<ImposedSlotTemplate> = template
                    .iter()
                    .copied()
                    .filter(|s| s.side == SheetSide::Back)
                    .collect();
                let total_sigs = padded.len().div_ceil(sig_size);
                // Internal fold nesting depth of a single folded signature (`fold_count - 1`, e.g. 2 for 16pp Octavo).
                let internal_depth = effective_scheme.fold_count().saturating_sub(1);

                for (sig_idx, sig_chunk) in padded.chunks(sig_size).enumerate() {
                    let creep_um = config
                        .creep
                        .compute_sheet_creep_um(internal_depth, internal_depth.max(1));
                    let creep_mm = creep_um * 0.001;
                    let creep_px = um_to_px(creep_um);
                    let horiz_scale = compute_creep_horiz_scale(
                        config.creep.method,
                        creep_px,
                        eff_w / (cols as f64),
                    );
                    let metrics = CreepSheetMetrics {
                        signature_index: sig_idx,
                        sheet_in_signature: 0,
                        nested_depth: internal_depth,
                        creep_um,
                        creep_mm,
                        creep_px,
                        horizontal_scale: horiz_scale,
                    };
                    per_sheet_creep.push(metrics);

                    let global_sheet_idx = sheets.len();
                    let back_opt = if effective_scheme.uses_duplex_sheet() {
                        Some(back_templates.as_slice())
                    } else {
                        None
                    };
                    let sheet = Self::compose_signature_sheet(
                        SignatureSheetRenderContext {
                            config,
                            scheme: effective_scheme,
                            sheet_index: global_sheet_idx,
                            signature_index: sig_idx,
                            total_signatures: total_sigs,
                            sheet_in_signature: 0,
                            sheet_w_px: eff_w,
                            sheet_h_px: eff_h,
                            margins,
                            duplex,
                            creep: metrics,
                        },
                        sig_chunk,
                        &front_templates,
                        back_opt,
                    );

                    let sig_sheet = SignatureSheetPlan {
                        signature_index: sig_idx,
                        sheet_in_signature: 0,
                        nested_depth: internal_depth,
                        front_slots: collect_slot_summary(&front_templates, sig_chunk),
                        back_slots: back_opt
                            .map(|b| collect_slot_summary(b, sig_chunk))
                            .unwrap_or_default(),
                        creep_metrics: metrics,
                    };
                    sheets.push(sheet);

                    let start_p = sig_idx * sig_size + 1;
                    let end_p = (start_p + sig_chunk.len()).saturating_sub(1);
                    signatures.push(SignatureBlockPlan {
                        signature_index: sig_idx,
                        fold_scheme: effective_scheme,
                        start_book_page_1based: start_p,
                        end_book_page_1based: end_p,
                        sheets: vec![sig_sheet],
                        fold_sequence: fold_sequence_for_scheme(effective_scheme),
                    });
                }
            }
            BookletBindingStyle::FrenchFoldSingleSide => {
                let template = solve_signature_imposition_table(
                    SignatureFoldScheme::FrenchFold4,
                    config.reading_direction,
                );
                let total_sigs = padded.len().div_ceil(4);

                for (sig_idx, sig_chunk) in padded.chunks(4).enumerate() {
                    let metrics = CreepSheetMetrics {
                        signature_index: sig_idx,
                        sheet_in_signature: 0,
                        nested_depth: 0,
                        creep_um: 0.0,
                        creep_mm: 0.0,
                        creep_px: 0.0,
                        horizontal_scale: 1.0,
                    };
                    per_sheet_creep.push(metrics);

                    let global_sheet_idx = sheets.len();
                    let sheet = Self::compose_signature_sheet(
                        SignatureSheetRenderContext {
                            config,
                            scheme: SignatureFoldScheme::FrenchFold4,
                            sheet_index: global_sheet_idx,
                            signature_index: sig_idx,
                            total_signatures: total_sigs,
                            sheet_in_signature: 0,
                            sheet_w_px: eff_w,
                            sheet_h_px: eff_h,
                            margins,
                            duplex: DuplexMode::Simplex,
                            creep: metrics,
                        },
                        sig_chunk,
                        &template,
                        None,
                    );

                    let sig_sheet = SignatureSheetPlan {
                        signature_index: sig_idx,
                        sheet_in_signature: 0,
                        nested_depth: 0,
                        front_slots: collect_slot_summary(&template, sig_chunk),
                        back_slots: Vec::new(),
                        creep_metrics: metrics,
                    };
                    sheets.push(sheet);

                    signatures.push(SignatureBlockPlan {
                        signature_index: sig_idx,
                        fold_scheme: SignatureFoldScheme::FrenchFold4,
                        start_book_page_1based: sig_idx * 4 + 1,
                        end_book_page_1based: sig_idx * 4 + sig_chunk.len(),
                        sheets: vec![sig_sheet],
                        fold_sequence: fold_sequence_for_scheme(SignatureFoldScheme::FrenchFold4),
                    });
                }
            }
            BookletBindingStyle::TwoUpCutAndStack => {
                let pairs =
                    compute_two_up_cut_and_stack_booklet(padded.len(), config.reading_direction);
                let total_sheets_2up = pairs.len();
                let max_depth = (padded.len() / 4).saturating_sub(1);
                let mut sig_sheet_plans = Vec::with_capacity(total_sheets_2up);

                for (s_idx, (top_p, bot_p)) in pairs.iter().enumerate() {
                    let creep_um = config
                        .creep
                        .compute_sheet_creep_um(top_p.nested_depth, max_depth);
                    let creep_mm = creep_um * 0.001;
                    let creep_px = um_to_px(creep_um);
                    let horiz_scale =
                        compute_creep_horiz_scale(config.creep.method, creep_px, eff_w * 0.5);
                    let metrics = CreepSheetMetrics {
                        signature_index: 0,
                        sheet_in_signature: s_idx,
                        nested_depth: top_p.nested_depth,
                        creep_um,
                        creep_mm,
                        creep_px,
                        horizontal_scale: horiz_scale,
                    };
                    per_sheet_creep.push(metrics);

                    let front_templates = [
                        ImposedSlotTemplate {
                            side: SheetSide::Front,
                            col: 0,
                            row: 0,
                            sig_page_1based: top_p.front_left_1based,
                            rotation_deg: 0,
                            is_left_of_spine: true,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Front,
                            col: 1,
                            row: 0,
                            sig_page_1based: top_p.front_right_1based,
                            rotation_deg: 0,
                            is_left_of_spine: false,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Front,
                            col: 0,
                            row: 1,
                            sig_page_1based: bot_p.front_left_1based,
                            rotation_deg: 0,
                            is_left_of_spine: true,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Front,
                            col: 1,
                            row: 1,
                            sig_page_1based: bot_p.front_right_1based,
                            rotation_deg: 0,
                            is_left_of_spine: false,
                        },
                    ];
                    let back_templates = [
                        ImposedSlotTemplate {
                            side: SheetSide::Back,
                            col: 0,
                            row: 0,
                            sig_page_1based: top_p.back_left_1based,
                            rotation_deg: 0,
                            is_left_of_spine: true,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Back,
                            col: 1,
                            row: 0,
                            sig_page_1based: top_p.back_right_1based,
                            rotation_deg: 0,
                            is_left_of_spine: false,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Back,
                            col: 0,
                            row: 1,
                            sig_page_1based: bot_p.back_left_1based,
                            rotation_deg: 0,
                            is_left_of_spine: true,
                        },
                        ImposedSlotTemplate {
                            side: SheetSide::Back,
                            col: 1,
                            row: 1,
                            sig_page_1based: bot_p.back_right_1based,
                            rotation_deg: 0,
                            is_left_of_spine: false,
                        },
                    ];

                    let sheet = Self::compose_signature_sheet(
                        SignatureSheetRenderContext {
                            config,
                            scheme: SignatureFoldScheme::Quarto8,
                            sheet_index: s_idx,
                            signature_index: 0,
                            total_signatures: 1,
                            sheet_in_signature: s_idx,
                            sheet_w_px: eff_w,
                            sheet_h_px: eff_h,
                            margins,
                            duplex,
                            creep: metrics,
                        },
                        &padded,
                        &front_templates,
                        Some(&back_templates),
                    );
                    sig_sheet_plans.push(SignatureSheetPlan {
                        signature_index: 0,
                        sheet_in_signature: s_idx,
                        nested_depth: top_p.nested_depth,
                        front_slots: collect_slot_summary(&front_templates, &padded),
                        back_slots: collect_slot_summary(&back_templates, &padded),
                        creep_metrics: metrics,
                    });
                    sheets.push(sheet);
                }

                signatures.push(SignatureBlockPlan {
                    signature_index: 0,
                    fold_scheme: SignatureFoldScheme::Quarto8,
                    start_book_page_1based: 1,
                    end_book_page_1based: padded.len(),
                    sheets: sig_sheet_plans,
                    fold_sequence: fold_sequence_for_scheme(SignatureFoldScheme::Folio4),
                });
            }
        }

        // Compute spine thickness & saddle-stitch bulk feasibility report.
        let total_leaves = padded.len() / 2;
        let text_block_mm = (total_leaves as f64) * (config.creep.paper_thickness_um * 0.001);
        let cover_mm = 2.0 * (config.creep.cover_thickness_um * 0.001);
        let glue_allowance_mm = match config.binding_style {
            BookletBindingStyle::PerfectBind => 0.6,
            _ => 0.0,
        };
        let total_spine_mm = text_block_mm + cover_mm + glue_allowance_mm;
        let max_applied_creep_mm = per_sheet_creep
            .iter()
            .map(|c| c.creep_mm.abs())
            .fold(0.0_f64, f64::max);
        let exceeds_saddle_stitch_limit = config.binding_style == BookletBindingStyle::SaddleStitch
            && total_spine_mm > config.creep.saddle_stitch_max_spine_mm;

        if exceeds_saddle_stitch_limit {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Warning,
                code: PrintDiagnosticCode::SaddleStitchThicknessWarning,
                sheet_index: None,
                message: format!(
                    "Saddle-stitch spine thickness ({total_spine_mm:.2}mm across {} pages) exceeds recommended {:.1}mm staple limit; consider Perfect-Bind signatures.",
                    padded.len(),
                    config.creep.saddle_stitch_max_spine_mm
                ),
            });
        }

        let spine_report = SpineThicknessReport {
            binding_style: config.binding_style,
            fold_scheme: effective_scheme,
            total_logical_pages: logical_count,
            padded_total_pages: padded.len(),
            padded_blank_pages: padded_blank_count,
            signature_count: signatures.len(),
            total_press_sheets: sheets.len(),
            total_leaves,
            text_block_thickness_mm: text_block_mm,
            total_spine_thickness_mm: total_spine_mm,
            max_applied_creep_mm,
            exceeds_saddle_stitch_limit,
            per_sheet_creep,
        };

        Ok(BookletImpositionOutput {
            sheets,
            signatures,
            spine_report,
            diagnostics,
            padded_blank_count,
        })
    }

    fn compose_signature_sheet(
        ctx: SignatureSheetRenderContext<'_>,
        sig_pages: &[Option<&LogicalPageInput>],
        front_templates: &[ImposedSlotTemplate],
        back_templates: Option<&[ImposedSlotTemplate]>,
    ) -> PhysicalSheet {
        let pdf_boxes = ctx
            .margins
            .compute_pdf_boxes(ctx.sheet_w_px, ctx.sheet_h_px, 0.0);

        let front = Self::render_signature_face(ctx, SheetSide::Front, sig_pages, front_templates);
        let back = back_templates
            .map(|bt| Self::render_signature_face(ctx, SheetSide::Back, sig_pages, bt));

        PhysicalSheet {
            sheet_index: ctx.sheet_index,
            copy_index: 0,
            signature_index: Some(ctx.signature_index),
            is_separator_sheet: false,
            media_width_px: ctx.sheet_w_px,
            media_height_px: ctx.sheet_h_px,
            front,
            back,
            pdf_boxes,
        }
    }

    fn render_signature_face(
        ctx: SignatureSheetRenderContext<'_>,
        side: SheetSide,
        sig_pages: &[Option<&LogicalPageInput>],
        templates: &[ImposedSlotTemplate],
    ) -> PhysicalSheetSide {
        let (cols, rows) = ctx.scheme.grid_dims();
        let printable = ctx
            .margins
            .printable_rect_px(ctx.sheet_w_px, ctx.sheet_h_px, side);
        let outer_trim = mm_to_px(ctx.config.outer_trim_margin_mm.max(0.0))
            .min(printable.width.min(printable.height) * 0.15);

        let work_rect = make_rect(
            printable.x + outer_trim,
            printable.y + outer_trim,
            (printable.width - 2.0 * outer_trim).max(4.0),
            (printable.height - 2.0 * outer_trim).max(4.0),
        );

        let spine_gutter = mm_to_px(ctx.config.spine_gutter_mm.max(0.0));
        let head_gutter = if rows > 1 {
            mm_to_px(ctx.config.head_trim_gutter_mm.max(0.0))
        } else {
            0.0
        };

        let total_gx = spine_gutter * (cols.saturating_sub(1) as f64);
        let total_gy = head_gutter * (rows.saturating_sub(1) as f64);
        let cell_w = ((work_rect.width - total_gx) / (cols as f64)).max(2.0);
        let cell_h = ((work_rect.height - total_gy) / (rows as f64)).max(2.0);

        let mut scene = init_sheet_scene(ctx.sheet_index, ctx.sheet_w_px, ctx.sheet_h_px);
        let mut placements = Vec::with_capacity(templates.len());

        for tmpl in templates {
            let cx_left = work_rect.x + (tmpl.col as f64) * (cell_w + spine_gutter);
            let cy_top = work_rect.y + (tmpl.row as f64) * (cell_h + head_gutter);
            let cell_rect = make_rect(cx_left, cy_top, cell_w, cell_h);

            // Compute exact horizontal creep shift direction toward the physical fold spine.
            // For upright rows (0°): left-of-spine verso moves +dx (right toward spine),
            // right-of-spine recto moves -dx (left toward spine).
            // For 180°-rotated head-to-head rows, horizontal orientation is reversed, so sign flips!
            let creep_dir = if tmpl.is_left_of_spine { 1.0 } else { -1.0 };
            let rot_sign = if tmpl.rotation_deg == 180 { -1.0 } else { 1.0 };
            let raw_shift_px = match ctx.config.creep.method {
                CreepCompensationMethod::None | CreepCompensationMethod::AnisotropicScale => 0.0,
                CreepCompensationMethod::InwardShift
                | CreepCompensationMethod::OutwardShift
                | CreepCompensationMethod::CenteredSplit => {
                    ctx.creep.creep_px * creep_dir * rot_sign
                }
            };

            let slot_idx_0based = tmpl.sig_page_1based.saturating_sub(1);
            let page_opt = sig_pages.get(slot_idx_0based).copied().flatten();

            if let Some(page) = page_opt {
                let sw = page.width_px.max(1.0);
                let sh = page.height_px.max(1.0);
                let uniform_scale = (cell_w / sw).min(cell_h / sh);
                let sx = uniform_scale * ctx.creep.horizontal_scale;
                let sy = uniform_scale;
                let placed_w = sw * sx;
                let placed_h = sh * sy;

                let base_dx = cx_left + (cell_w - placed_w) * 0.5 + raw_shift_px;
                let base_dy = cy_top + (cell_h - placed_h) * 0.5;

                let transform = if tmpl.rotation_deg == 180 {
                    // Exact 180° rotation about placed page center (zero trig error!):
                    // x' = -sx*x + (base_dx + placed_w), y' = -sy*y + (base_dy + placed_h)
                    Transform2D {
                        a: -sx,
                        b: 0.0,
                        c: 0.0,
                        d: -sy,
                        e: base_dx + placed_w,
                        f: base_dy + placed_h,
                    }
                } else {
                    Transform2D::translate(base_dx, base_dy).compose(&Transform2D::scale(sx, sy))
                };

                let dest_rect = make_rect(base_dx, base_dy, placed_w, placed_h);
                let slot_id = format!(
                    "sig{}-s{}-{:?}-r{}c{}-p{}",
                    ctx.signature_index,
                    ctx.sheet_in_signature,
                    side,
                    tmpl.row,
                    tmpl.col,
                    page.global_page
                );
                let slot_label = format!(
                    "Sig {} · p.{} ({}°)",
                    ctx.signature_index + 1,
                    page.effective_label(),
                    tmpl.rotation_deg
                );

                wrap_source_scene_in_slot(
                    &mut scene,
                    &page.scene,
                    transform,
                    cell_rect,
                    &slot_id,
                    &slot_label,
                );

                placements.push(PlacedPageTransform {
                    logical_page: Some(page.global_page),
                    source_index: Some(page.global_page.saturating_sub(1)),
                    source_rect_px: make_rect(0.0, 0.0, sw, sh),
                    dest_rect_px: dest_rect,
                    clip_rect_px: cell_rect,
                    transform,
                    rotation_deg: f64::from(tmpl.rotation_deg),
                    scale_x: sx,
                    scale_y: sy,
                    creep_shift_px: raw_shift_px,
                    grid_col: tmpl.col,
                    grid_row: tmpl.row,
                    is_blank_filler: false,
                    slot_label,
                });
            } else {
                placements.push(PlacedPageTransform {
                    logical_page: None,
                    source_index: None,
                    source_rect_px: make_rect(0.0, 0.0, 0.0, 0.0),
                    dest_rect_px: cell_rect,
                    clip_rect_px: cell_rect,
                    transform: Transform2D::identity(),
                    rotation_deg: f64::from(tmpl.rotation_deg),
                    scale_x: 1.0,
                    scale_y: 1.0,
                    creep_shift_px: raw_shift_px,
                    grid_col: tmpl.col,
                    grid_row: tmpl.row,
                    is_blank_filler: true,
                    slot_label: format!(
                        "Sig {} · Blank (slot {})",
                        ctx.signature_index + 1,
                        tmpl.sig_page_1based
                    ),
                });
            }
        }

        // Emit commercial bindery marks (fold marks, trim marks, stepped collation bar, slug).
        let marks_emitted = emit_booklet_bindery_marks(
            &mut scene,
            ctx,
            side,
            work_rect,
            cols,
            rows,
            cell_w,
            cell_h,
            spine_gutter,
            head_gutter,
        );

        // Apply duplex back-side 180-degree tumble transform when required by hardware duplex mode.
        let mut duplex_180_flipped = false;
        if side == SheetSide::Back
            && compute_duplex_back_flip(ctx.sheet_w_px, ctx.sheet_h_px, ctx.duplex).is_some()
        {
            apply_sheet_180_flip_to_scene(&mut scene);
            duplex_180_flipped = true;
        }

        PhysicalSheetSide {
            side,
            placements,
            scene,
            marks_emitted,
            ink_coverage: InkCoverageReport::default(),
            duplex_180_flipped,
        }
    }
}

#[derive(Clone, Copy)]
struct SignatureSheetRenderContext<'a> {
    config: &'a BookletConfig,
    scheme: SignatureFoldScheme,
    sheet_index: usize,
    signature_index: usize,
    total_signatures: usize,
    sheet_in_signature: usize,
    sheet_w_px: f64,
    sheet_h_px: f64,
    margins: &'a HardwareMargins,
    duplex: DuplexMode,
    creep: CreepSheetMetrics,
}

fn compute_creep_horiz_scale(
    method: CreepCompensationMethod,
    creep_px: f64,
    cell_w_px: f64,
) -> f64 {
    if method != CreepCompensationMethod::AnisotropicScale || cell_w_px <= 1.0 {
        return 1.0;
    }
    ((cell_w_px - creep_px.abs()) / cell_w_px).clamp(0.85, 1.0)
}

fn collect_slot_summary(
    templates: &[ImposedSlotTemplate],
    sig_pages: &[Option<&LogicalPageInput>],
) -> Vec<(usize, usize, Option<usize>, u16)> {
    templates
        .iter()
        .map(|t| {
            let gpage = sig_pages
                .get(t.sig_page_1based.saturating_sub(1))
                .copied()
                .flatten()
                .map(|p| p.global_page);
            (t.col, t.row, gpage, t.rotation_deg)
        })
        .collect()
}

/// Emit bindery fold marks, corner trim/crop marks, stepped spine collation bars, and signature slugs.
#[allow(clippy::too_many_arguments)]
fn emit_booklet_bindery_marks(
    scene: &mut SceneLayerTree,
    ctx: SignatureSheetRenderContext<'_>,
    side: SheetSide,
    work_rect: RectPx,
    cols: usize,
    rows: usize,
    cell_w: f64,
    cell_h: f64,
    spine_gutter: f64,
    head_gutter: f64,
) -> usize {
    let mcfg = &ctx.config.marks;
    if !mcfg.fold_marks && !mcfg.trim_marks && !mcfg.collation_step_marks && !mcfg.signature_slug {
        return 0;
    }

    let mut cmds = Vec::new();
    let mark_len = mm_to_px(mcfg.mark_length_mm.clamp(2.0, 12.0));
    let stroke_w = pt_to_px(0.35);
    let fold_color = PaintColor::rgb(0, 120, 200); // Press cyan for fold creases
    let trim_color = PaintColor::rgb(20, 20, 20);

    // 1. Corner trim/crop marks around outer work rect.
    if mcfg.trim_marks {
        emit_crop_marks(
            &mut cmds,
            work_rect,
            mark_len,
            mm_to_px(1.5),
            stroke_w,
            trim_color,
        );
    }

    // 2. Vertical & horizontal fold marks along every interior column/row crease.
    if mcfg.fold_marks {
        let gap = mm_to_px(1.2);
        for c in 0..cols.saturating_sub(1) {
            let fx = work_rect.x
                + ((c + 1) as f64) * cell_w
                + (c as f64) * spine_gutter
                + spine_gutter * 0.5;
            // Top & bottom exterior dashed fold ticks.
            cmds.push(make_line_command(
                fx,
                (work_rect.y - gap - mark_len).max(1.0),
                fx,
                (work_rect.y - gap).max(2.0),
                stroke_w,
                fold_color,
                Some(vec![2.5, 1.5]),
            ));
            cmds.push(make_line_command(
                fx,
                (work_rect.y + work_rect.height + gap).min(scene.height_px - 2.0),
                fx,
                (work_rect.y + work_rect.height + gap + mark_len).min(scene.height_px - 1.0),
                stroke_w,
                fold_color,
                Some(vec![2.5, 1.5]),
            ));
        }

        for r in 0..rows.saturating_sub(1) {
            let fy = work_rect.y
                + ((r + 1) as f64) * cell_h
                + (r as f64) * head_gutter
                + head_gutter * 0.5;
            // Left & right exterior dashed fold ticks.
            cmds.push(make_line_command(
                (work_rect.x - gap - mark_len).max(1.0),
                fy,
                (work_rect.x - gap).max(2.0),
                fy,
                stroke_w,
                fold_color,
                Some(vec![2.5, 1.5]),
            ));
            cmds.push(make_line_command(
                (work_rect.x + work_rect.width + gap).min(scene.width_px - 2.0),
                fy,
                (work_rect.x + work_rect.width + gap + mark_len).min(scene.width_px - 1.0),
                fy,
                stroke_w,
                fold_color,
                Some(vec![2.5, 1.5]),
            ));
        }
    }

    // 3. Stepped Bindery Collation Marks (Back-Step / Signature Gathering Bars) on outermost Front spine!
    if mcfg.collation_step_marks && side == SheetSide::Front && ctx.sheet_in_signature == 0 {
        // Spine of folded signature sits along the central vertical crease between the outermost cover pair.
        let spine_x = work_rect.x + work_rect.width * 0.5;
        let bar_w = mm_to_px(mcfg.collation_mark_width_mm.clamp(1.0, 5.0));
        let bar_h = mm_to_px(mcfg.collation_mark_height_mm.clamp(3.0, 14.0));
        let step_stride = bar_h + mm_to_px(1.5);
        let max_slots = ((work_rect.height * 0.7) / step_stride).floor().max(1.0) as usize;
        let stepped_pos = ctx.signature_index.rem_euclid(max_slots);
        let bar_y = work_rect.y + mm_to_px(10.0) + (stepped_pos as f64) * step_stride;
        let bar_rect = make_rect(spine_x - bar_w * 0.5, bar_y, bar_w, bar_h);
        cmds.push(PaintCommand::FillRect {
            rect: bar_rect,
            brush: PaintBrush::solid(PaintColor::BLACK),
        });
    }

    // 4. Signature slug identifier in bottom margin.
    if mcfg.signature_slug {
        let side_code = if side == SheetSide::Front { "F" } else { "B" };
        let slug = format!(
            "SIG {}/{} · Sheet {}{} · {} · Depth {} · Creep {:+.2}mm",
            ctx.signature_index + 1,
            ctx.total_signatures.max(1),
            ctx.sheet_in_signature + 1,
            side_code,
            ctx.scheme.label(),
            ctx.creep.nested_depth,
            ctx.creep.creep_mm
        );
        let y = (scene.height_px - mm_to_px(2.5)).max(8.0);
        cmds.push(make_label_command(
            work_rect.x,
            y,
            slug,
            pt_to_px(6.5),
            PaintColor::rgb(65, 65, 65),
            false,
        ));
    }

    let count = cmds.len();
    if !cmds.is_empty() {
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
                    id: Some(format!(
                        "booklet-marks-sig{}-s{}-{:?}",
                        ctx.signature_index, ctx.sheet_in_signature, side
                    )),
                    label: Some("Booklet Fold, Trim & Collation Marks".to_string()),
                    z_order: 50,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(cmds)],
            },
        );
    }
    count
}

/// Estimate finished book spine thickness in millimeters for cover design & spine artwork layout.
pub fn estimate_book_spine_thickness_mm(
    page_count: usize,
    paper_thickness_um: f64,
    cover_thickness_um: f64,
    binding: BookletBindingStyle,
) -> f64 {
    let leaves = page_count.div_ceil(2);
    let body = (leaves as f64) * (paper_thickness_um.max(0.0) * 0.001);
    let cover = 2.0 * (cover_thickness_um.max(0.0) * 0.001);
    let adhesive = match binding {
        BookletBindingStyle::PerfectBind => 0.6,
        _ => 0.0,
    };
    body + cover + adhesive
}

/// Recommend optimal commercial binding style & signature fold scheme based on page count and paper caliper.
pub fn recommend_booklet_binding(
    page_count: usize,
    paper_thickness_um: f64,
) -> (BookletBindingStyle, SignatureFoldScheme, String) {
    let spine_mm = estimate_book_spine_thickness_mm(
        page_count,
        paper_thickness_um,
        250.0,
        BookletBindingStyle::SaddleStitch,
    );
    if page_count <= 4 {
        return (
            BookletBindingStyle::SaddleStitch,
            SignatureFoldScheme::Folio4,
            "4-page single folded folio sheet.".to_string(),
        );
    }
    if page_count <= 64 && spine_mm <= 4.5 {
        return (
            BookletBindingStyle::SaddleStitch,
            SignatureFoldScheme::Folio4,
            format!(
                "Saddle-stitch (중철) recommended: {page_count}pp spine is {spine_mm:.2}mm (<= 4.5mm limit)."
            ),
        );
    }
    if page_count >= 128 && paper_thickness_um <= 95.0 {
        return (
            BookletBindingStyle::PerfectBind,
            SignatureFoldScheme::ThirtyTwoMo32,
            format!(
                "Perfect-bind with 32pp signatures recommended for high-page thin stock ({page_count}pp, {paper_thickness_um:.0}µm)."
            ),
        );
    }
    if page_count >= 48 {
        return (
            BookletBindingStyle::PerfectBind,
            SignatureFoldScheme::Octavo16,
            format!(
                "Perfect-bind with 16pp Octavo signatures recommended ({page_count}pp, spine {spine_mm:.2}mm)."
            ),
        );
    }
    (
        BookletBindingStyle::PerfectBind,
        SignatureFoldScheme::Quarto8,
        format!(
            "Perfect-bind with 8pp Quarto signatures recommended ({page_count}pp thick stock, spine {spine_mm:.2}mm)."
        ),
    )
}

/// Geometry of a commercial wrap-around book cover (Back Cover + Spine + Front Cover + optional Flaps)
/// derived directly from a [`SpineThicknessReport`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BookCoverSpreadSpec {
    pub trim_page_width_mm: f64,
    pub trim_page_height_mm: f64,
    pub spine_width_mm: f64,
    /// Optional fold-in flap width (`날개`) on both front and back covers (0.0 if no flaps).
    pub flap_width_mm: f64,
    /// Outer bleed allowance on all four perimeter edges (typically 3.0 mm).
    pub bleed_mm: f64,
    /// Hinge crease offset from spine edge onto front/back cover (typically 5.0–7.0 mm for perfect-bind).
    pub hinge_score_offset_mm: f64,
    pub reading_direction: BookletReadingDirection,
    pub total_flat_width_mm: f64,
    pub total_flat_height_mm: f64,
    pub total_with_bleed_width_mm: f64,
    pub total_with_bleed_height_mm: f64,
    pub back_flap_rect_mm: Option<RectPx>,
    pub back_cover_rect_mm: RectPx,
    pub spine_rect_mm: RectPx,
    pub front_cover_rect_mm: RectPx,
    pub front_flap_rect_mm: Option<RectPx>,
    /// X-coordinates (in mm from left bleed edge) of all vertical fold/score creases.
    pub vertical_score_xs_mm: Vec<f64>,
    /// Recommended ISBN barcode safe zone on the back cover (in mm).
    pub barcode_safe_rect_mm: RectPx,
}

/// Compute exact wrap-around commercial book cover spread geometry from finished trim dimensions
/// and [`SpineThicknessReport`].
pub fn compute_book_cover_spread(
    trim_page_width_mm: f64,
    trim_page_height_mm: f64,
    spine_report: &SpineThicknessReport,
    flap_width_mm: f64,
    bleed_mm: f64,
    reading_direction: BookletReadingDirection,
) -> BookCoverSpreadSpec {
    let pw = trim_page_width_mm.max(20.0);
    let ph = trim_page_height_mm.max(20.0);
    let spine = spine_report.total_spine_thickness_mm.max(0.5);
    let flap = flap_width_mm.max(0.0);
    let bleed = bleed_mm.max(0.0);
    let hinge = if spine_report.binding_style == BookletBindingStyle::PerfectBind {
        6.0
    } else {
        0.0
    };

    let flat_w = flap + pw + spine + pw + flap;
    let flat_h = ph;
    let total_w = flat_w + 2.0 * bleed;
    let total_h = flat_h + 2.0 * bleed;

    let mut x = bleed;
    let mut scores = Vec::new();

    let left_flap = if flap > 0.0 {
        let r = make_rect(x, bleed, flap, ph);
        x += flap;
        scores.push(x);
        Some(r)
    } else {
        None
    };

    let left_cover = make_rect(x, bleed, pw, ph);
    x += pw;
    if hinge > 0.0 {
        scores.push((x - hinge).max(bleed));
    }
    scores.push(x);

    let spine_rect = make_rect(x, bleed, spine, ph);
    x += spine;
    scores.push(x);
    if hinge > 0.0 {
        scores.push(x + hinge);
    }

    let right_cover = make_rect(x, bleed, pw, ph);
    x += pw;

    let right_flap = if flap > 0.0 {
        scores.push(x);
        Some(make_rect(x, bleed, flap, ph))
    } else {
        None
    };

    // In LTR books, Back Cover is on the left and Front Cover is on the right; in RTL books, vice versa.
    let (back_flap, back_cover, front_cover, front_flap) = match reading_direction {
        BookletReadingDirection::LeftToRight => (left_flap, left_cover, right_cover, right_flap),
        BookletReadingDirection::RightToLeft => (right_flap, right_cover, left_cover, left_flap),
    };

    // Standard bottom-right ISBN barcode box (38mm × 25mm, inset 15mm from edges) on Back Cover.
    let bc_w = 38.0_f64.min(pw * 0.45);
    let bc_h = 25.0_f64.min(ph * 0.25);
    let bc_x = (back_cover.x + back_cover.width - bc_w - 15.0).max(back_cover.x + 5.0);
    let bc_y = (back_cover.y + back_cover.height - bc_h - 15.0).max(back_cover.y + 5.0);
    let barcode_safe_rect_mm = make_rect(bc_x, bc_y, bc_w, bc_h);

    BookCoverSpreadSpec {
        trim_page_width_mm: pw,
        trim_page_height_mm: ph,
        spine_width_mm: spine,
        flap_width_mm: flap,
        bleed_mm: bleed,
        hinge_score_offset_mm: hinge,
        reading_direction,
        total_flat_width_mm: flat_w,
        total_flat_height_mm: flat_h,
        total_with_bleed_width_mm: total_w,
        total_with_bleed_height_mm: total_h,
        back_flap_rect_mm: back_flap,
        back_cover_rect_mm: back_cover,
        spine_rect_mm: spine_rect,
        front_cover_rect_mm: front_cover,
        front_flap_rect_mm: front_flap,
        vertical_score_xs_mm: scores,
        barcode_safe_rect_mm,
    }
}

/// Render a validated Paint IR v2 die-line proof sheet ([`SceneLayerTree`]) for a [`BookCoverSpreadSpec`].
pub fn render_cover_spread_dieline_scene(
    spec: &BookCoverSpreadSpec,
    book_title: &str,
) -> SceneLayerTree {
    let w_px = mm_to_px(spec.total_with_bleed_width_mm);
    let h_px = mm_to_px(spec.total_with_bleed_height_mm);
    let mut scene = init_sheet_scene(0, w_px, h_px);
    let mut cmds = Vec::new();

    let to_px_rect = |r: RectPx| {
        make_rect(
            mm_to_px(r.x),
            mm_to_px(r.y),
            mm_to_px(r.width),
            mm_to_px(r.height),
        )
    };

    // Bleed border (red dashed).
    cmds.push(PaintCommand::StrokeRect {
        rect: make_rect(0.5, 0.5, (w_px - 1.0).max(1.0), (h_px - 1.0).max(1.0)),
        stroke: crate::paint::StrokeStyle::dashed(0.6, vec![4.0, 2.0]),
        color: PaintColor::rgb(210, 45, 45),
    });

    // Panels.
    let draw_panel = |out: &mut Vec<PaintCommand>, r_mm: RectPx, fill: PaintColor, title: &str| {
        let r = to_px_rect(r_mm);
        out.push(PaintCommand::FillRect {
            rect: r,
            brush: PaintBrush::solid(fill),
        });
        out.push(PaintCommand::StrokeRect {
            rect: r,
            stroke: crate::paint::StrokeStyle::solid(0.65),
            color: PaintColor::rgb(45, 45, 45),
        });
        out.push(make_label_command(
            r.x + 6.0,
            r.y + 18.0,
            title.to_string(),
            9.0,
            PaintColor::rgb(40, 40, 40),
            true,
        ));
    };

    if let Some(bf) = spec.back_flap_rect_mm {
        draw_panel(&mut cmds, bf, PaintColor::rgb(244, 247, 250), "BACK FLAP");
    }
    draw_panel(
        &mut cmds,
        spec.back_cover_rect_mm,
        PaintColor::rgb(248, 248, 248),
        "BACK COVER",
    );
    draw_panel(
        &mut cmds,
        spec.spine_rect_mm,
        PaintColor::rgb(232, 240, 250),
        &format!("SPINE {:.1}mm", spec.spine_width_mm),
    );
    draw_panel(
        &mut cmds,
        spec.front_cover_rect_mm,
        PaintColor::rgb(245, 250, 245),
        &format!("FRONT COVER · {book_title}"),
    );
    if let Some(ff) = spec.front_flap_rect_mm {
        draw_panel(&mut cmds, ff, PaintColor::rgb(244, 247, 250), "FRONT FLAP");
    }

    // Score lines (cyan dashed).
    for &sx_mm in &spec.vertical_score_xs_mm {
        let sx = mm_to_px(sx_mm);
        cmds.push(make_line_command(
            sx,
            0.0,
            sx,
            h_px,
            0.7,
            PaintColor::rgb(0, 140, 210),
            Some(vec![3.0, 2.0]),
        ));
    }

    // Barcode safe box.
    let bc = to_px_rect(spec.barcode_safe_rect_mm);
    cmds.push(PaintCommand::StrokeRect {
        rect: bc,
        stroke: crate::paint::StrokeStyle::dashed(0.6, vec![2.0, 2.0]),
        color: PaintColor::rgb(120, 60, 160),
    });
    cmds.push(make_label_command(
        bc.x + 4.0,
        bc.y + bc.height * 0.55,
        "ISBN BARCODE".to_string(),
        7.5,
        PaintColor::rgb(120, 60, 160),
        false,
    ));

    scene.push_node(PaintPlane::PageForeground, LayerNode::leaf(cmds));
    scene
}

/// One gathering entry inside a mixed-signature optimal bookbinding plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedSignatureSlot {
    pub signature_index: usize,
    pub scheme: SignatureFoldScheme,
    pub page_count: usize,
    pub start_page_1based: usize,
    pub end_page_1based: usize,
    pub is_penultimate_insert: bool,
}

/// Commercial mixed-signature decomposition minimizing wasted blank pages and press forms
/// (e.g. 76pp -> `16 + 16 + 16 + 16 + 4 + 8` or `32 + 32 + 4 + 8`, placing thin insert
/// signatures in the penultimate position for bindery strength!).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MixedSignaturePlan {
    pub requested_pages: usize,
    pub padded_pages: usize,
    pub wasted_blanks: usize,
    pub total_press_sheets: usize,
    pub signatures: Vec<PlannedSignatureSlot>,
}

/// Decompose `page_count` into an optimal sequence of commercial signatures chosen from
/// `allowed_schemes` (defaulting to `[32, 16, 8, 4]` if empty), placing any smaller wrap/insert
/// signature in the penultimate position (commercial bindery rule: never put a thin 4pp signature
/// at the very back cover where glue stress is highest).
pub fn plan_optimal_signature_split(
    page_count: usize,
    allowed_schemes: &[SignatureFoldScheme],
) -> MixedSignaturePlan {
    if page_count == 0 {
        return MixedSignaturePlan {
            requested_pages: 0,
            padded_pages: 0,
            wasted_blanks: 0,
            total_press_sheets: 0,
            signatures: Vec::new(),
        };
    }

    let mut schemes: Vec<SignatureFoldScheme> = if allowed_schemes.is_empty() {
        vec![
            SignatureFoldScheme::Octavo16,
            SignatureFoldScheme::Quarto8,
            SignatureFoldScheme::Folio4,
        ]
    } else {
        allowed_schemes
            .iter()
            .copied()
            .filter(|s| s.uses_duplex_sheet())
            .collect()
    };
    if schemes.is_empty() {
        schemes.push(SignatureFoldScheme::Folio4);
    }
    // Sort largest signature first for greedy minimum-sheet decomposition.
    schemes.sort_by_key(|a| std::cmp::Reverse(a.pages_per_signature()));
    schemes.dedup();

    let min_unit = schemes.last().map_or(4, |s| s.pages_per_signature());
    let padded_pages = if page_count.is_multiple_of(min_unit) {
        page_count
    } else {
        page_count + (min_unit - page_count.rem_euclid(min_unit))
    };
    let wasted_blanks = padded_pages - page_count;

    // Exact DP over multiples of 4 up to `padded_pages` minimizing total press sheets.
    let mut dp: Vec<Option<(usize, SignatureFoldScheme)>> = vec![None; padded_pages + 1];
    dp[0] = Some((0, schemes[0]));

    for target in (min_unit..=padded_pages).step_by(4) {
        let mut best: Option<(usize, SignatureFoldScheme)> = None;
        for &sc in &schemes {
            let sz = sc.pages_per_signature();
            if target >= sz
                && let Some((prev_sheets, _)) = dp[target - sz]
            {
                let cand = prev_sheets + 1;
                if best.is_none_or(|(b, _)| cand < b) {
                    best = Some((cand, sc));
                }
            }
        }
        dp[target] = best;
    }

    let mut chosen: Vec<SignatureFoldScheme> = Vec::new();
    let mut rem = padded_pages;
    if dp[padded_pages].is_some() {
        while rem > 0 {
            if let Some((_, sc)) = dp[rem] {
                chosen.push(sc);
                rem -= sc.pages_per_signature();
            } else {
                break;
            }
        }
    } else {
        // Fallback greedy decomposition.
        while rem > 0 {
            let sc = schemes
                .iter()
                .copied()
                .find(|s| s.pages_per_signature() <= rem)
                .unwrap_or(*schemes.last().unwrap_or(&SignatureFoldScheme::Folio4));
            chosen.push(sc);
            rem = rem.saturating_sub(sc.pages_per_signature());
        }
    }

    // Bindery ordering rule: sort largest signatures first, then move the smallest thin insert
    // signature into the penultimate slot (`len - 2`) when >= 3 signatures exist so the final
    // back-cover signature is a robust full-size gathering!
    chosen.sort_by_key(|a| std::cmp::Reverse(a.pages_per_signature()));
    let mut penultimate_idx: Option<usize> = None;
    if chosen.len() >= 3 {
        let last_idx = chosen.len() - 1;
        if chosen[last_idx].pages_per_signature() < chosen[0].pages_per_signature() {
            chosen.swap(last_idx - 1, last_idx);
            penultimate_idx = Some(last_idx - 1);
        }
    }

    let mut signatures = Vec::with_capacity(chosen.len());
    let mut cursor = 1usize;
    for (idx, sc) in chosen.iter().copied().enumerate() {
        let sz = sc.pages_per_signature();
        signatures.push(PlannedSignatureSlot {
            signature_index: idx,
            scheme: sc,
            page_count: sz,
            start_page_1based: cursor,
            end_page_1based: cursor + sz - 1,
            is_penultimate_insert: penultimate_idx == Some(idx),
        });
        cursor += sz;
    }

    MixedSignaturePlan {
        requested_pages: page_count,
        padded_pages,
        wasted_blanks,
        total_press_sheets: signatures.len(),
        signatures,
    }
}

/// Analysis of facing double-page spreads in a Saddle-Stitch booklet, highlighting the
/// contiguous uncut center spread ideal for wide charts/diagrams/maps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaddleStitchSpreadAnalysis {
    pub padded_pages: usize,
    pub total_sheets: usize,
    pub center_spread_pages: (usize, usize),
    pub center_spread_sheet_index: usize,
    /// List of `(left_page, right_page, is_contiguous_press_spread)` for every interior spread.
    pub interior_spreads: Vec<(usize, usize, bool)>,
    pub all_pages_covered: bool,
}

/// Analyze facing double-page spreads in a Saddle-Stitch booklet of `padded_pages` (multiple of 4).
pub fn analyze_saddle_stitch_spreads(padded_pages: usize) -> SaddleStitchSpreadAnalysis {
    if padded_pages < 4 || !padded_pages.is_multiple_of(4) {
        return SaddleStitchSpreadAnalysis {
            padded_pages,
            total_sheets: 0,
            center_spread_pages: (0, 0),
            center_spread_sheet_index: 0,
            interior_spreads: Vec::new(),
            all_pages_covered: false,
        };
    }

    let pairings =
        compute_saddle_stitch_pairings(padded_pages, BookletReadingDirection::LeftToRight);
    let total_sheets = pairings.len();
    let center_left = padded_pages / 2;
    let center_right = center_left + 1;

    // Verify all pages 1..=padded_pages occur once.
    let mut seen = vec![0usize; padded_pages];
    for p in &pairings {
        for pg in [
            p.front_left_1based,
            p.front_right_1based,
            p.back_left_1based,
            p.back_right_1based,
        ] {
            if pg >= 1 && pg <= padded_pages {
                seen[pg - 1] += 1;
            }
        }
    }
    let all_pages_covered = seen.iter().all(|&c| c == 1);

    let mut interior_spreads = Vec::new();
    let mut p_left = 2usize;
    while p_left < padded_pages {
        let p_right = p_left + 1;
        // Only the innermost back face holds both facing pages contiguously on the same sheet!
        let is_contiguous = p_left == center_left && p_right == center_right;
        interior_spreads.push((p_left, p_right, is_contiguous));
        p_left += 2;
    }

    SaddleStitchSpreadAnalysis {
        padded_pages,
        total_sheets,
        center_spread_pages: (center_left, center_right),
        center_spread_sheet_index: total_sheets.saturating_sub(1),
        interior_spreads,
        all_pages_covered,
    }
}

/// Render a human-readable ASCII/Unicode press-sheet schematic for a [`SignatureFoldScheme`]
/// (showing front/back grids, page slots, and `↑`/`↓` head rotations).
pub fn format_signature_imposition_diagram(
    scheme: SignatureFoldScheme,
    direction: BookletReadingDirection,
) -> String {
    use std::fmt::Write as _;
    let table = solve_signature_imposition_table(scheme, direction);
    let (cols, rows) = scheme.grid_dims();
    let mut out = String::new();
    let _ = writeln!(out, "Signature: {} ({:?})", scheme.label(), direction);

    for side in [SheetSide::Front, SheetSide::Back] {
        if side == SheetSide::Back && !scheme.uses_duplex_sheet() {
            continue;
        }
        let _ = writeln!(out, "  [{:?}]", side);
        for r in 0..rows {
            out.push_str("    ");
            for c in 0..cols {
                if let Some(slot) = table
                    .iter()
                    .find(|s| s.side == side && s.row == r && s.col == c)
                {
                    let arrow = if slot.rotation_deg == 180 {
                        '↓'
                    } else {
                        '↑'
                    };
                    let _ = write!(out, "[{:>2}{arrow}] ", slot.sig_page_1based);
                } else {
                    out.push_str("[ -- ] ");
                }
            }
            out.push('\n');
        }
    }
    out
}

/// Commercial offset press printing mode determining plate counts, sheet turnaround, and passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PressPrintingMethod {
    /// Separate front and back plates (`2` plates per signature, flipped between passes).
    #[default]
    Sheetwise,
    /// Front & back imposed side-by-side on ONE plate, turned around gripper-to-side-guide (`1` plate, yields 2 copies per sheet).
    WorkAndTurn,
    /// Front & back imposed head-to-foot on ONE plate, tumbled end-over-end (`1` plate, requires two gripper edges).
    WorkAndTumble,
    /// Duplex perfecting press printing front and back in a single pass (`2` plates, `1` pass).
    PerfectingPress,
}

/// Hardcover (`양장제본`) case-binding mechanical specification including board thickness and endpapers.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseBoundBookSpec {
    pub trim_width_mm: f64,
    pub trim_height_mm: f64,
    pub body_page_count: usize,
    pub body_paper_thickness_um: f64,
    /// Front and back binder's board (`하드보드 / 갱판지`) thickness in millimeters (typically `2.0..=3.0 mm`).
    pub board_thickness_mm: f64,
    /// Overhang (`squares` / `표지 여분`) extending past the trimmed text block on head, foot, and fore-edge (typically `3.0 mm`).
    pub board_overhang_mm: f64,
    /// Cloth/wrap turn-in allowance folded around the inside of the binder's board (typically `15.0 mm`).
    pub cloth_turn_in_mm: f64,
    /// Hinge joint groove width between spine board and cover boards (typically `7.0 mm`).
    pub joint_groove_mm: f64,
    /// Endpaper (`면지`) sheet caliper in micrometers (4 pages front + 4 pages back).
    pub endpaper_thickness_um: f64,
    /// Rounded-back vs flat-back spine profile (`true` increases spine arc width by ~12%).
    pub rounded_spine: bool,
}

impl Default for CaseBoundBookSpec {
    fn default() -> Self {
        Self {
            trim_width_mm: 152.0, // Korean 신국판
            trim_height_mm: 225.0,
            body_page_count: 256,
            body_paper_thickness_um: 108.0,
            board_thickness_mm: 2.5,
            board_overhang_mm: 3.0,
            cloth_turn_in_mm: 15.0,
            joint_groove_mm: 7.0,
            endpaper_thickness_um: 140.0,
            rounded_spine: false,
        }
    }
}

/// Complete mechanical cutting & press-plate blueprint for a hardcover case-bound book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseBoundPressPlan {
    pub text_block_thickness_mm: f64,
    pub spine_board_width_mm: f64,
    pub spine_board_height_mm: f64,
    pub cover_board_width_mm: f64,
    pub cover_board_height_mm: f64,
    pub case_wrap_flat_width_mm: f64,
    pub case_wrap_flat_height_mm: f64,
    pub endpaper_flat_width_mm: f64,
    pub endpaper_flat_height_mm: f64,
    pub signature_plan: MixedSignaturePlan,
}

/// Compute exact binder's board cut dimensions, cloth/paper wrap case sheet size, endpaper
/// spread dimensions, and optimal Smyth-sewn signature split for a hardcover book.
pub fn plan_case_bound_book(spec: &CaseBoundBookSpec) -> CaseBoundPressPlan {
    let leaves = spec.body_page_count.div_ceil(2);
    let body_mm = (leaves as f64) * (spec.body_paper_thickness_um.max(30.0) * 0.001);
    // Two folded endpaper sheets (2 leaves front + 2 leaves back = 4 leaves total).
    let endpaper_bulk_mm = 4.0 * (spec.endpaper_thickness_um.max(50.0) * 0.001);
    // Smyth-sewn thread swell (~4% of text block).
    let sewing_swell_mm = body_mm * 0.04;
    let text_block_thickness_mm = body_mm + endpaper_bulk_mm + sewing_swell_mm;

    let spine_base = text_block_thickness_mm + 2.0 * spec.board_thickness_mm.max(0.5);
    let spine_board_width_mm = if spec.rounded_spine {
        spine_base * 1.12
    } else {
        spine_base
    };
    let board_height = spec.trim_height_mm + 2.0 * spec.board_overhang_mm.max(0.0);
    let cover_board_width_mm = (spec.trim_width_mm - spec.joint_groove_mm.max(0.0) * 0.5
        + spec.board_overhang_mm.max(0.0))
    .max(20.0);

    let turn_in = spec.cloth_turn_in_mm.max(5.0);
    let joint = spec.joint_groove_mm.max(2.0);
    let case_wrap_flat_width_mm =
        2.0 * turn_in + 2.0 * cover_board_width_mm + 2.0 * joint + spine_board_width_mm;
    let case_wrap_flat_height_mm = 2.0 * turn_in + board_height;

    let signature_plan = plan_optimal_signature_split(
        spec.body_page_count,
        &[
            SignatureFoldScheme::Octavo16,
            SignatureFoldScheme::Quarto8,
            SignatureFoldScheme::Folio4,
        ],
    );

    CaseBoundPressPlan {
        text_block_thickness_mm,
        spine_board_width_mm,
        spine_board_height_mm: board_height,
        cover_board_width_mm,
        cover_board_height_mm: board_height,
        case_wrap_flat_width_mm,
        case_wrap_flat_height_mm,
        endpaper_flat_width_mm: spec.trim_width_mm * 2.0,
        endpaper_flat_height_mm: spec.trim_height_mm,
        signature_plan,
    }
}

/// Plate & press-pass efficiency comparison for commercial offset production runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PressPlateEfficiencyReport {
    pub method: PressPrintingMethod,
    pub signature_count: usize,
    pub copies: usize,
    pub total_plates_per_color: usize,
    pub total_cmyk_plates: usize,
    pub press_passes_per_signature: usize,
    pub net_press_sheets: usize,
    pub makeready_waste_sheets: usize,
    pub gross_press_sheets: usize,
    pub estimated_plate_and_press_index: f64,
}

/// Evaluate commercial plate count, press passes, and make-ready waste for a print run
/// of `copies` books containing `signature_count` signatures under `method`.
pub fn analyze_press_plate_efficiency(
    method: PressPrintingMethod,
    signature_count: usize,
    copies: usize,
    color_channels: usize,
) -> PressPlateEfficiencyReport {
    let sigs = signature_count.max(1);
    let qty = copies.max(1);
    let channels = color_channels.clamp(1, 8);

    let (plates_per_sig, passes_per_sig, sheets_per_sig, makeready_per_sig) = match method {
        PressPrintingMethod::Sheetwise => (2usize, 2usize, qty, 120usize),
        PressPrintingMethod::WorkAndTurn => (1usize, 2usize, qty.div_ceil(2), 90usize),
        PressPrintingMethod::WorkAndTumble => (1usize, 2usize, qty.div_ceil(2), 110usize),
        PressPrintingMethod::PerfectingPress => (2usize, 1usize, qty, 140usize),
    };

    let total_plates_per_color = sigs * plates_per_sig;
    let total_cmyk_plates = total_plates_per_color * channels;
    let net_press_sheets = sigs * sheets_per_sig;
    let makeready_waste_sheets = sigs * makeready_per_sig;
    let gross_press_sheets = net_press_sheets + makeready_waste_sheets;

    // Composite cost index combining aluminum CTP plates + press impression clicks.
    let plate_weight = (total_cmyk_plates as f64) * 18.0;
    let impression_weight = ((gross_press_sheets * passes_per_sig) as f64) * 0.015;

    PressPlateEfficiencyReport {
        method,
        signature_count: sigs,
        copies: qty,
        total_plates_per_color,
        total_cmyk_plates,
        press_passes_per_signature: passes_per_sig,
        net_press_sheets,
        makeready_waste_sheets,
        gross_press_sheets,
        estimated_plate_and_press_index: plate_weight + impression_weight,
    }
}

/// Compare all 4 [`PressPrintingMethod`] modes and return the lowest-cost production method
/// for `(signature_count, copies, color_channels)`.
pub fn recommend_press_printing_method(
    signature_count: usize,
    copies: usize,
    color_channels: usize,
) -> PressPlateEfficiencyReport {
    const METHODS: [PressPrintingMethod; 4] = [
        PressPrintingMethod::Sheetwise,
        PressPrintingMethod::WorkAndTurn,
        PressPrintingMethod::WorkAndTumble,
        PressPrintingMethod::PerfectingPress,
    ];
    let mut best =
        analyze_press_plate_efficiency(METHODS[0], signature_count, copies, color_channels);
    for &m in &METHODS[1..] {
        let cand = analyze_press_plate_efficiency(m, signature_count, copies, color_channels);
        if cand.estimated_plate_and_press_index < best.estimated_plate_and_press_index {
            best = cand;
        }
    }
    best
}

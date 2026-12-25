//! Complete Print-Driver, Sheet Imposition, Poster-Tiling & Booklet Signature Layout Engine
//! (`print_engine`, Wave 21).
//!
//! Modular architecture:
//! - [`page_range_selector`]: Complete Hancom HWP / Office page-range expression lexer, AST,
//!   recursive-descent parser (`"1, 3-5, 9-, -4, even, odd, s1p2-s2p4, reverse"`), section
//!   numbering resolver, duplicate/overlap normalization, chapter-recto blank-sheet insertion,
//!   and deterministic face-up / face-down printer tray permutation with physical stack verifier.
//! - [`nup_imposition`]: Full N-Up sheet imposition engine (`1x1`, `2x1`, `2x2`, `3x2`, `3x3`,
//!   `4x4`, arbitrary `cols x rows`), all 4 reading orders (`LeftToRightTopToBottom`,
//!   `RightToLeftTopToBottom`, `TopToBottomLeftToRight`, `TopToBottomRightToLeft`), aspect-preserving
//!   fit/fill scaling, inter-cell gutters, hairline borders, page-label footers, duplex column
//!   mirroring, and exact `Transform2D` composition into [`crate::paint::SceneLayerTree`].
//! - [`signature_booklet`]: Commercial printer signature & booklet imposition engine supporting
//!   Saddle-Stitch (`중철`), Perfect-Bind (`무선제본`) 4/8/12/16/32-page folded signatures,
//!   French-Fold single-side sheets, exact inner-sheet paper-thickness creep compensation
//!   (`thickness_um` × nested depth), blank trailing-page padding, duplex front/back 180° flip
//!   transforms, and fold/cut/collation step marks.
//! - [`poster_tiling`]: Multi-sheet large-format poster & banner tiling engine scaling oversized
//!   HWP drawings/charts (`150%`–`1000%` or target `NxM` sheets), slicing into overlapping printable
//!   tiles with configurable glue overlap margin, cut lines, alignment crosshairs, `(Row, Col)`
//!   tile labels, and mini assembly maps.
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

pub mod nup_imposition;
pub mod page_range_selector;
pub mod poster_tiling;
pub mod signature_booklet;

#[cfg(test)]
mod tests;

pub use nup_imposition::{
    CellAlignment, NUpAreaReport, NUpBorderStyle, NUpCellGeometry, NUpConfig, NUpFitMode,
    NUpFooterMode, NUpGridLayout, NUpImpositionEngine, NUpImpositionOutput, NUpLayoutPreset,
    NUpOrientationPolicy, NUpReadingOrder,
};
pub use page_range_selector::{
    BlankInsertReason, BlankInsertionRecord, DocumentPageMap, DuplexRefeedInstruction,
    DuplicatePolicy, ManualDuplexPass, OutOfBoundsPolicy, PageEndpoint, PageLookupInfo,
    PageRangeErrorKind, PageRangeExpr, PageRangeParseError, PageRangeParser, PageRangeSelection,
    PageRangeSelector, PageSelectionDiff, ParityFilter, PhysicalSheetSpec, PrintBatchChunk,
    QuickRangePreset, RangeItem, RangeModifier, RectoChapterPolicy, SectionDescriptor,
    SectionPageNumberStyle, SectionPageRef, SelectedPageSlot, SelectionPolicy, SelectionStatistics,
    StackVerificationResult, TokenSpan, TrayFeedStep, TrayOrderPlanner, TrayOutputOrder,
    TrayPermutationPlan, build_preset_expression, compute_selection_statistics, diff_selections,
    format_canonical_page_range, format_page_number_styled, format_section_qualified_range,
    format_selection_audit_table, parse_page_range_expr, permute_sheets_for_tray,
    ranges_equivalent, select_pages, split_selection_into_batches, verify_tray_stack_reading_order,
};
pub use poster_tiling::{
    AlignmentCrosshair, AssemblyMapEntry, CutLineSegment, EmptyTilePolicy, GlueFlapZone,
    OverlapStyle, PosterAssemblyPlan, PosterScaleMode, PosterTileConfig, PosterTilingEngine,
    PosterTilingOutput, TileCellSpec, TileCenteringMode, TileLabelStyle,
};
pub use signature_booklet::{
    BlankPadLocation, BookletBindingStyle, BookletConfig, BookletImpositionOutput,
    BookletMarksConfig, BookletReadingDirection, CreepCompensationMethod, CreepConfig, CreepModel,
    CreepSheetMetrics, FoldAxis, FoldDirection, FoldStep, ImposedSlotTemplate, SignatureBlockPlan,
    SignatureBookletEngine, SignatureFoldScheme, SignatureSheetPlan, SpineThicknessReport,
};

use crate::paint::{
    BlendMode, BorderLineStyle, ClipShape, GroupMetadata, LayerNode, PaintBrush, PaintColor,
    PaintCommand, PaintPlane, RenderProfile, SceneLayerTree, StrokeStyle, TextDecorations,
    Transform2D, validate_scene_tree,
};
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// CSS reference pixels per inch (standard across Paint IR v2 and `HwpUnit::PER_PX = 75.0`).
pub const CSS_DPI: f64 = 96.0;

/// Millimeters per inch (exact international definition).
pub const MM_PER_INCH: f64 = 25.4;

/// PostScript points per inch (exact DTP definition).
pub const PT_PER_INCH: f64 = 72.0;

/// Convert millimeters to Paint IR v2 pixels (`96.0 / 25.4`).
#[inline]
pub fn mm_to_px(mm: f64) -> f64 {
    if !mm.is_finite() {
        return 0.0;
    }
    mm * (CSS_DPI / MM_PER_INCH)
}

/// Convert Paint IR v2 pixels to millimeters (`25.4 / 96.0`).
#[inline]
pub fn px_to_mm(px: f64) -> f64 {
    if !px.is_finite() {
        return 0.0;
    }
    px * (MM_PER_INCH / CSS_DPI)
}

/// Convert PostScript points (`pt`) to Paint IR v2 pixels (`96.0 / 72.0`).
#[inline]
pub fn pt_to_px(pt: f64) -> f64 {
    if !pt.is_finite() {
        return 0.0;
    }
    pt * (CSS_DPI / PT_PER_INCH)
}

/// Convert Paint IR v2 pixels to PostScript points (`72.0 / 96.0`).
#[inline]
pub fn px_to_pt(px: f64) -> f64 {
    if !px.is_finite() {
        return 0.0;
    }
    px * (PT_PER_INCH / CSS_DPI)
}

/// Convert micrometers (`µm`) to Paint IR v2 pixels.
#[inline]
pub fn um_to_px(um: f64) -> f64 {
    mm_to_px(um * 0.001)
}

/// Convert [`HwpUnit`] to Paint IR v2 pixels (`1 px = 75 HWPUNIT`).
#[inline]
pub fn hwpunit_to_px(unit: HwpUnit) -> f64 {
    unit.to_px()
}

/// Convert Paint IR v2 pixels to [`HwpUnit`].
#[inline]
pub fn px_to_hwpunit(px: f64) -> HwpUnit {
    HwpUnit::from_px(if px.is_finite() { px } else { 0.0 })
}

/// Construct a sanitized [`RectPx`] guaranteed to have finite coordinates and non-negative dimensions.
#[inline]
pub fn make_rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x: if x.is_finite() { x } else { 0.0 },
        y: if y.is_finite() { y } else { 0.0 },
        width: if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        },
        height: if height.is_finite() {
            height.max(0.0)
        } else {
            0.0
        },
    }
}

/// Standard paper stock taxonomy grouping ISO, JIS, Korean publishing, North American, and custom media.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaperCategory {
    IsoA,
    IsoB,
    IsoEnvelope,
    JisB,
    KoreanStandard,
    NorthAmerican,
    Architectural,
    Photo,
    Custom,
}

/// Exact physical paper stock dimensions in millimeters (always portrait `short_mm <= long_mm` by convention
/// for standard stocks, or exact `(width_mm, height_mm)` for custom stocks).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperDimensionsMm {
    pub width_mm: f64,
    pub height_mm: f64,
}

impl PaperDimensionsMm {
    pub const fn new(width_mm: f64, height_mm: f64) -> Self {
        Self {
            width_mm,
            height_mm,
        }
    }

    pub fn width_px(self) -> f64 {
        mm_to_px(self.width_mm)
    }

    pub fn height_px(self) -> f64 {
        mm_to_px(self.height_mm)
    }

    pub fn width_pt(self) -> f64 {
        self.width_mm * (PT_PER_INCH / MM_PER_INCH)
    }

    pub fn height_pt(self) -> f64 {
        self.height_mm * (PT_PER_INCH / MM_PER_INCH)
    }

    pub fn width_hwpunit(self) -> HwpUnit {
        HwpUnit::from_mm(self.width_mm)
    }

    pub fn height_hwpunit(self) -> HwpUnit {
        HwpUnit::from_mm(self.height_mm)
    }

    pub fn area_sq_meters(self) -> f64 {
        (self.width_mm * 0.001) * (self.height_mm * 0.001)
    }

    pub fn aspect_ratio(self) -> f64 {
        if self.height_mm > 1e-9 {
            self.width_mm / self.height_mm
        } else {
            1.0
        }
    }

    pub fn swapped(self) -> Self {
        Self {
            width_mm: self.height_mm,
            height_mm: self.width_mm,
        }
    }

    pub fn oriented(self, orientation: PaperOrientation) -> Self {
        match orientation {
            PaperOrientation::Portrait => {
                if self.width_mm <= self.height_mm {
                    self
                } else {
                    self.swapped()
                }
            }
            PaperOrientation::Landscape => {
                if self.width_mm >= self.height_mm {
                    self
                } else {
                    self.swapped()
                }
            }
            PaperOrientation::AutoBestFit => self,
        }
    }
}

/// Complete catalog of ISO, JIS, Korean publishing (`국배판`, `신국판`, `46배판`, `국판`, `46판`,
/// `크라운판`, `문고판`), US/North American, Architectural, Photo, and Custom HWPUNIT/mm/pt stocks.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "stock", rename_all = "camelCase")]
pub enum PaperStock {
    // ISO 216 A-series
    IsoA0,
    IsoA1,
    IsoA2,
    IsoA3,
    #[default]
    IsoA4,
    IsoA5,
    IsoA6,
    // ISO 216 B-series
    IsoB3,
    IsoB4,
    IsoB5,
    IsoB6,
    // ISO 269 Envelopes
    IsoC4,
    IsoC5,
    IsoC6,
    IsoDl,
    // JIS P 0138 B-series (widely used in Korea & Japan Hancom printers!)
    JisB4,
    JisB5,
    JisB6,
    // Korean publishing & Hancom HWP canonical stocks
    /// 국배판 (210 × 297 mm, standard Korean government / A4 equivalent; commercial untrimmed 215 × 300).
    KoreanGukbaePan,
    /// 신국판 (152 × 225 mm, standard Korean trade book & academic monograph size).
    KoreanSingukPan,
    /// 46배판 (188 × 257 mm, standard Korean textbook / journal / workbook size).
    Korean46BaePan,
    /// 46판 (128 × 188 mm, standard Korean novel & paperback size).
    Korean46Pan,
    /// 국판 (148 × 210 mm, A5 equivalent).
    KoreanGukPan,
    /// 크라운판 (176 × 248 mm, Korean illustrated book / reference manual).
    KoreanCrownPan,
    /// 문고판 (105 × 148 mm, Korean pocket edition).
    KoreanMungoPan,
    /// 대학노트 / 타블로이드 소형 (190 × 260 mm).
    KoreanDaehakNote,
    /// 대봉투 (245 × 330 mm, Korean standard A4 flat mailing envelope).
    KoreanDaeBongtu,
    /// 소봉투 / 장3봉투 (105 × 220 mm).
    KoreanSoBongtu,
    // US / North American ANSI & traditional stocks
    UsLetter,
    UsLegal,
    UsTabloid,
    UsExecutive,
    UsStatement,
    UsFolio,
    // Architectural large-format stocks (poster/CAD)
    ArchC,
    ArchD,
    ArchE,
    // Photo stocks
    Photo4x6,
    Photo5x7,
    Photo8x10,
    // Custom stocks in mm, PostScript pt, or exact Hancom HWPUNIT
    CustomMm {
        width_mm: f64,
        height_mm: f64,
    },
    CustomPt {
        width_pt: f64,
        height_pt: f64,
    },
    CustomHwpUnit {
        width: HwpUnit,
        height: HwpUnit,
    },
}

impl PaperStock {
    /// All built-in standard (non-custom) paper stocks in deterministic catalog order.
    pub const STANDARD_CATALOG: [Self; 35] = [
        Self::IsoA0,
        Self::IsoA1,
        Self::IsoA2,
        Self::IsoA3,
        Self::IsoA4,
        Self::IsoA5,
        Self::IsoA6,
        Self::IsoB3,
        Self::IsoB4,
        Self::IsoB5,
        Self::IsoB6,
        Self::IsoC4,
        Self::IsoC5,
        Self::IsoC6,
        Self::IsoDl,
        Self::JisB4,
        Self::JisB5,
        Self::JisB6,
        Self::KoreanGukbaePan,
        Self::KoreanSingukPan,
        Self::Korean46BaePan,
        Self::Korean46Pan,
        Self::KoreanGukPan,
        Self::KoreanCrownPan,
        Self::KoreanMungoPan,
        Self::KoreanDaehakNote,
        Self::KoreanDaeBongtu,
        Self::KoreanSoBongtu,
        Self::UsLetter,
        Self::UsLegal,
        Self::UsTabloid,
        Self::UsExecutive,
        Self::UsStatement,
        Self::UsFolio,
        Self::Photo4x6,
    ];

    /// Return the exact physical portrait dimensions in millimeters (`width_mm, height_mm`).
    pub fn dimensions_mm(self) -> PaperDimensionsMm {
        match self {
            Self::IsoA0 => PaperDimensionsMm::new(841.0, 1189.0),
            Self::IsoA1 => PaperDimensionsMm::new(594.0, 841.0),
            Self::IsoA2 => PaperDimensionsMm::new(420.0, 594.0),
            Self::IsoA3 => PaperDimensionsMm::new(297.0, 420.0),
            Self::IsoA4 => PaperDimensionsMm::new(210.0, 297.0),
            Self::IsoA5 => PaperDimensionsMm::new(148.0, 210.0),
            Self::IsoA6 => PaperDimensionsMm::new(105.0, 148.0),
            Self::IsoB3 => PaperDimensionsMm::new(353.0, 500.0),
            Self::IsoB4 => PaperDimensionsMm::new(250.0, 353.0),
            Self::IsoB5 => PaperDimensionsMm::new(176.0, 250.0),
            Self::IsoB6 => PaperDimensionsMm::new(125.0, 176.0),
            Self::IsoC4 => PaperDimensionsMm::new(229.0, 324.0),
            Self::IsoC5 => PaperDimensionsMm::new(162.0, 229.0),
            Self::IsoC6 => PaperDimensionsMm::new(114.0, 162.0),
            Self::IsoDl => PaperDimensionsMm::new(110.0, 220.0),
            Self::JisB4 => PaperDimensionsMm::new(257.0, 364.0),
            Self::JisB5 => PaperDimensionsMm::new(182.0, 257.0),
            Self::JisB6 => PaperDimensionsMm::new(128.0, 182.0),
            Self::KoreanGukbaePan => PaperDimensionsMm::new(210.0, 297.0),
            Self::KoreanSingukPan => PaperDimensionsMm::new(152.0, 225.0),
            Self::Korean46BaePan => PaperDimensionsMm::new(188.0, 257.0),
            Self::Korean46Pan => PaperDimensionsMm::new(128.0, 188.0),
            Self::KoreanGukPan => PaperDimensionsMm::new(148.0, 210.0),
            Self::KoreanCrownPan => PaperDimensionsMm::new(176.0, 248.0),
            Self::KoreanMungoPan => PaperDimensionsMm::new(105.0, 148.0),
            Self::KoreanDaehakNote => PaperDimensionsMm::new(190.0, 260.0),
            Self::KoreanDaeBongtu => PaperDimensionsMm::new(245.0, 330.0),
            Self::KoreanSoBongtu => PaperDimensionsMm::new(105.0, 220.0),
            Self::UsLetter => PaperDimensionsMm::new(215.9, 279.4),
            Self::UsLegal => PaperDimensionsMm::new(215.9, 355.6),
            Self::UsTabloid => PaperDimensionsMm::new(279.4, 431.8),
            Self::UsExecutive => PaperDimensionsMm::new(184.15, 266.7),
            Self::UsStatement => PaperDimensionsMm::new(139.7, 215.9),
            Self::UsFolio => PaperDimensionsMm::new(215.9, 330.2),
            Self::ArchC => PaperDimensionsMm::new(457.2, 609.6),
            Self::ArchD => PaperDimensionsMm::new(609.6, 914.4),
            Self::ArchE => PaperDimensionsMm::new(914.4, 1219.2),
            Self::Photo4x6 => PaperDimensionsMm::new(101.6, 152.4),
            Self::Photo5x7 => PaperDimensionsMm::new(127.0, 177.8),
            Self::Photo8x10 => PaperDimensionsMm::new(203.2, 254.0),
            Self::CustomMm {
                width_mm,
                height_mm,
            } => PaperDimensionsMm::new(
                if width_mm.is_finite() {
                    width_mm.max(10.0)
                } else {
                    210.0
                },
                if height_mm.is_finite() {
                    height_mm.max(10.0)
                } else {
                    297.0
                },
            ),
            Self::CustomPt {
                width_pt,
                height_pt,
            } => {
                let scale = MM_PER_INCH / PT_PER_INCH;
                let w = if width_pt.is_finite() {
                    (width_pt * scale).max(10.0)
                } else {
                    210.0
                };
                let h = if height_pt.is_finite() {
                    (height_pt * scale).max(10.0)
                } else {
                    297.0
                };
                PaperDimensionsMm::new(w, h)
            }
            Self::CustomHwpUnit { width, height } => {
                PaperDimensionsMm::new(width.to_mm().max(10.0), height.to_mm().max(10.0))
            }
        }
    }

    /// Return dimensions in Paint IR v2 pixels after applying `orientation`.
    pub fn dimensions_px(self, orientation: PaperOrientation) -> (f64, f64) {
        let dims = self.dimensions_mm().oriented(orientation);
        (dims.width_px(), dims.height_px())
    }

    /// Return the paper category taxonomy.
    pub const fn category(self) -> PaperCategory {
        match self {
            Self::IsoA0
            | Self::IsoA1
            | Self::IsoA2
            | Self::IsoA3
            | Self::IsoA4
            | Self::IsoA5
            | Self::IsoA6 => PaperCategory::IsoA,
            Self::IsoB3 | Self::IsoB4 | Self::IsoB5 | Self::IsoB6 => PaperCategory::IsoB,
            Self::IsoC4 | Self::IsoC5 | Self::IsoC6 | Self::IsoDl => PaperCategory::IsoEnvelope,
            Self::JisB4 | Self::JisB5 | Self::JisB6 => PaperCategory::JisB,
            Self::KoreanGukbaePan
            | Self::KoreanSingukPan
            | Self::Korean46BaePan
            | Self::Korean46Pan
            | Self::KoreanGukPan
            | Self::KoreanCrownPan
            | Self::KoreanMungoPan
            | Self::KoreanDaehakNote
            | Self::KoreanDaeBongtu
            | Self::KoreanSoBongtu => PaperCategory::KoreanStandard,
            Self::UsLetter
            | Self::UsLegal
            | Self::UsTabloid
            | Self::UsExecutive
            | Self::UsStatement
            | Self::UsFolio => PaperCategory::NorthAmerican,
            Self::ArchC | Self::ArchD | Self::ArchE => PaperCategory::Architectural,
            Self::Photo4x6 | Self::Photo5x7 | Self::Photo8x10 => PaperCategory::Photo,
            Self::CustomMm { .. } | Self::CustomPt { .. } | Self::CustomHwpUnit { .. } => {
                PaperCategory::Custom
            }
        }
    }

    /// Canonical English/Korean display name suitable for UI dropdowns and sheet slug bars.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::IsoA0 => "ISO A0 (841×1189mm)",
            Self::IsoA1 => "ISO A1 (594×841mm)",
            Self::IsoA2 => "ISO A2 (420×594mm)",
            Self::IsoA3 => "ISO A3 (297×420mm)",
            Self::IsoA4 => "ISO A4 (210×297mm)",
            Self::IsoA5 => "ISO A5 (148×210mm)",
            Self::IsoA6 => "ISO A6 (105×148mm)",
            Self::IsoB3 => "ISO B3 (353×500mm)",
            Self::IsoB4 => "ISO B4 (250×353mm)",
            Self::IsoB5 => "ISO B5 (176×250mm)",
            Self::IsoB6 => "ISO B6 (125×176mm)",
            Self::IsoC4 => "ISO C4 Envelope (229×324mm)",
            Self::IsoC5 => "ISO C5 Envelope (162×229mm)",
            Self::IsoC6 => "ISO C6 Envelope (114×162mm)",
            Self::IsoDl => "ISO DL Envelope (110×220mm)",
            Self::JisB4 => "JIS B4 (257×364mm)",
            Self::JisB5 => "JIS B5 (182×257mm)",
            Self::JisB6 => "JIS B6 (128×182mm)",
            Self::KoreanGukbaePan => "국배판 / A4 (210×297mm)",
            Self::KoreanSingukPan => "신국판 (152×225mm)",
            Self::Korean46BaePan => "46배판 (188×257mm)",
            Self::Korean46Pan => "46판 (128×188mm)",
            Self::KoreanGukPan => "국판 (148×210mm)",
            Self::KoreanCrownPan => "크라운판 (176×248mm)",
            Self::KoreanMungoPan => "문고판 (105×148mm)",
            Self::KoreanDaehakNote => "대학노트 (190×260mm)",
            Self::KoreanDaeBongtu => "대봉투 (245×330mm)",
            Self::KoreanSoBongtu => "소봉투 (105×220mm)",
            Self::UsLetter => "US Letter (8.5×11in)",
            Self::UsLegal => "US Legal (8.5×14in)",
            Self::UsTabloid => "US Tabloid (11×17in)",
            Self::UsExecutive => "US Executive (7.25×10.5in)",
            Self::UsStatement => "US Statement (5.5×8.5in)",
            Self::UsFolio => "US Folio (8.5×13in)",
            Self::ArchC => "ARCH C (18×24in)",
            Self::ArchD => "ARCH D (24×36in)",
            Self::ArchE => "ARCH E (36×48in)",
            Self::Photo4x6 => "Photo 4×6in",
            Self::Photo5x7 => "Photo 5×7in",
            Self::Photo8x10 => "Photo 8×10in",
            Self::CustomMm { .. } => "Custom (mm)",
            Self::CustomPt { .. } => "Custom (pt)",
            Self::CustomHwpUnit { .. } => "Custom (HWPUNIT)",
        }
    }

    /// Match a measured page dimension in millimeters to the closest standard stock within `tolerance_mm`.
    pub fn match_from_mm(
        width_mm: f64,
        height_mm: f64,
        tolerance_mm: f64,
    ) -> Option<(Self, PaperOrientation)> {
        if !width_mm.is_finite() || !height_mm.is_finite() || width_mm <= 0.0 || height_mm <= 0.0 {
            return None;
        }
        let tol = tolerance_mm.abs();
        let (short_in, long_in, orient) = if width_mm <= height_mm {
            (width_mm, height_mm, PaperOrientation::Portrait)
        } else {
            (height_mm, width_mm, PaperOrientation::Landscape)
        };

        let mut best: Option<(Self, f64)> = None;
        for stock in Self::STANDARD_CATALOG {
            let d = stock.dimensions_mm();
            let err = (d.width_mm - short_in)
                .abs()
                .max((d.height_mm - long_in).abs());
            if err <= tol && best.is_none_or(|(_, best_err)| err < best_err) {
                best = Some((stock, err));
            }
        }
        best.map(|(s, _)| (s, orient))
    }

    /// Return the standard parent press sheet twice the area (e.g. A4 -> A3, A5 -> A4, JIS B5 -> JIS B4,
    /// US Letter -> US Tabloid) for 2-up / saddle-stitch booklet printing.
    pub fn doubled_sheet_stock(self) -> Self {
        match self {
            Self::IsoA6 => Self::IsoA5,
            Self::IsoA5 | Self::KoreanGukPan => Self::IsoA4,
            Self::IsoA4 | Self::KoreanGukbaePan => Self::IsoA3,
            Self::IsoA3 => Self::IsoA2,
            Self::IsoA2 => Self::IsoA1,
            Self::IsoA1 => Self::IsoA0,
            Self::IsoB6 => Self::IsoB5,
            Self::IsoB5 => Self::IsoB4,
            Self::IsoB4 => Self::IsoB3,
            Self::JisB6 => Self::JisB5,
            Self::JisB5 => Self::JisB4,
            Self::UsStatement => Self::UsLetter,
            Self::UsLetter => Self::UsTabloid,
            other => {
                let d = other.dimensions_mm();
                Self::CustomMm {
                    width_mm: d.height_mm,
                    height_mm: d.width_mm * 2.0,
                }
            }
        }
    }
}

/// Sheet orientation setting for a print job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaperOrientation {
    #[default]
    Portrait,
    Landscape,
    /// Automatically choose Portrait or Landscape based on source page dimensions / imposition grid.
    AutoBestFit,
}

/// Commercial paper substrate family used to estimate caliper thickness, sheet weight, and spine bulk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaperSubstrate {
    /// Standard 80 gsm office copy / bond paper (~104 µm).
    #[default]
    OfficeBond80,
    /// Premium 100 gsm uncoated offset / 백상지 (~122 µm).
    UncoatedOffset100,
    /// Korean book paper / 미색 모조지 80 gsm (~108 µm).
    CreamBookPaper80,
    /// Matte coated art paper / 스노우지 120 gsm (~108 µm, denser).
    SnowMatte120,
    /// Glossy art paper / 아트지 150 gsm (~130 µm).
    ArtGloss150,
    /// Heavy cover cardstock / 랑데뷰·아르떼 250 gsm (~290 µm).
    CoverCardstock250,
    /// Thin Bible / dictionary paper 50 gsm (~65 µm).
    ThinDictionary50,
    /// Recycled newsprint 55 gsm (~82 µm).
    Newsprint55,
    /// Custom user-specified GSM and caliper thickness.
    Custom,
}

/// Physical paper caliper & basis-weight parameters for creep compensation and shipping/spine math.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperThicknessSpec {
    pub substrate: PaperSubstrate,
    /// Basis weight in grams per square meter (`g/m²`).
    pub gsm: f64,
    /// Single-sheet caliper thickness in micrometers (`µm`).
    pub thickness_um: f64,
    /// Bulk factor (`thickness_um / gsm`), typically `0.85` (gloss coated) to `1.45` (bulky book).
    pub bulk_factor: f64,
}

impl Default for PaperThicknessSpec {
    fn default() -> Self {
        Self::from_substrate(PaperSubstrate::OfficeBond80)
    }
}

impl PaperThicknessSpec {
    pub const fn from_substrate(substrate: PaperSubstrate) -> Self {
        match substrate {
            PaperSubstrate::OfficeBond80 => Self {
                substrate,
                gsm: 80.0,
                thickness_um: 104.0,
                bulk_factor: 1.30,
            },
            PaperSubstrate::UncoatedOffset100 => Self {
                substrate,
                gsm: 100.0,
                thickness_um: 122.0,
                bulk_factor: 1.22,
            },
            PaperSubstrate::CreamBookPaper80 => Self {
                substrate,
                gsm: 80.0,
                thickness_um: 108.0,
                bulk_factor: 1.35,
            },
            PaperSubstrate::SnowMatte120 => Self {
                substrate,
                gsm: 120.0,
                thickness_um: 108.0,
                bulk_factor: 0.90,
            },
            PaperSubstrate::ArtGloss150 => Self {
                substrate,
                gsm: 150.0,
                thickness_um: 130.0,
                bulk_factor: 0.87,
            },
            PaperSubstrate::CoverCardstock250 => Self {
                substrate,
                gsm: 250.0,
                thickness_um: 290.0,
                bulk_factor: 1.16,
            },
            PaperSubstrate::ThinDictionary50 => Self {
                substrate,
                gsm: 50.0,
                thickness_um: 65.0,
                bulk_factor: 1.30,
            },
            PaperSubstrate::Newsprint55 => Self {
                substrate,
                gsm: 55.0,
                thickness_um: 82.0,
                bulk_factor: 1.49,
            },
            PaperSubstrate::Custom => Self {
                substrate,
                gsm: 80.0,
                thickness_um: 100.0,
                bulk_factor: 1.25,
            },
        }
    }

    pub fn custom(gsm: f64, thickness_um: f64) -> Self {
        let g = if gsm.is_finite() {
            gsm.clamp(20.0, 600.0)
        } else {
            80.0
        };
        let t = if thickness_um.is_finite() {
            thickness_um.clamp(25.0, 1200.0)
        } else {
            100.0
        };
        Self {
            substrate: PaperSubstrate::Custom,
            gsm: g,
            thickness_um: t,
            bulk_factor: t / g,
        }
    }

    /// Thickness of one sheet in millimeters.
    pub fn thickness_mm(self) -> f64 {
        self.thickness_um * 0.001
    }

    /// Weight of a single sheet of `stock` in grams.
    pub fn sheet_weight_grams(self, stock: PaperStock) -> f64 {
        stock.dimensions_mm().area_sq_meters() * self.gsm
    }

    /// Total stack height in millimeters for `sheet_count` flat sheets.
    pub fn stack_height_mm(self, sheet_count: usize) -> f64 {
        (sheet_count as f64) * self.thickness_mm()
    }
}

/// Duplexing mode controlling single-sided vs double-sided printing and back-side flip orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplexMode {
    /// Single-sided printing (front face only).
    #[default]
    Simplex,
    /// Double-sided, bound/flipped along the long edge (book style for Portrait, calendar for Landscape).
    DuplexLongEdge,
    /// Double-sided, bound/flipped along the short edge (notepad/calendar for Portrait, landscape booklet!).
    DuplexShortEdge,
}

impl DuplexMode {
    pub const fn is_duplex(self) -> bool {
        !matches!(self, Self::Simplex)
    }

    /// Returns `true` when the back face requires a 180° rotation in sheet coordinates relative to
    /// standard long-edge portrait feeding (i.e. short-edge tumble on portrait, or long-edge on landscape).
    pub fn requires_back_180_rotation(self, sheet_width_px: f64, sheet_height_px: f64) -> bool {
        let is_landscape = sheet_width_px > sheet_height_px;
        match self {
            Self::Simplex => false,
            Self::DuplexLongEdge => is_landscape,
            Self::DuplexShortEdge => !is_landscape,
        }
    }
}

/// Which physical face of a sheet is being rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SheetSide {
    Front,
    Back,
}

/// Multi-copy collation behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CollationMode {
    /// Complete sets in order: `(1, 2, 3), (1, 2, 3)`.
    #[default]
    Collated,
    /// Grouped by sheet: `(1, 1), (2, 2), (3, 3)`.
    Uncollated,
    /// Collated sets in reverse sheet order: `(3, 2, 1), (3, 2, 1)`.
    ReverseCollated,
    /// Collated sets with a blank slip/separator sheet inserted between consecutive copies.
    SetSeparator,
}

/// Paper feed edge entering the printer transport path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FeedDirection {
    /// Short edge enters fuser first (typical desktop A4/Letter portrait tray).
    #[default]
    ShortEdgeFirst,
    /// Long edge enters fuser first (high-speed production A4R/A3 press).
    LongEdgeFirst,
}

/// Unprintable hardware margins of a physical printer device (in millimeters).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareMargins {
    pub left_mm: f64,
    pub right_mm: f64,
    pub top_mm: f64,
    pub bottom_mm: f64,
    /// Additional binding gutter reserved on the inner binding edge (mirrored on duplex back).
    #[serde(default)]
    pub binding_gutter_mm: f64,
}

impl Default for HardwareMargins {
    fn default() -> Self {
        Self::standard_laser()
    }
}

impl HardwareMargins {
    /// Typical 4.23 mm (12 pt) laser printer unprintable margin on all four edges.
    pub const fn standard_laser() -> Self {
        Self {
            left_mm: 4.23,
            right_mm: 4.23,
            top_mm: 4.23,
            bottom_mm: 4.23,
            binding_gutter_mm: 0.0,
        }
    }

    /// Typical consumer inkjet margins (larger bottom tail gripper margin).
    pub const fn standard_inkjet() -> Self {
        Self {
            left_mm: 3.4,
            right_mm: 3.4,
            top_mm: 3.0,
            bottom_mm: 12.7,
            binding_gutter_mm: 0.0,
        }
    }

    /// Full-bleed borderless photo / commercial press sheet (zero hardware margin).
    pub const fn borderless() -> Self {
        Self {
            left_mm: 0.0,
            right_mm: 0.0,
            top_mm: 0.0,
            bottom_mm: 0.0,
            binding_gutter_mm: 0.0,
        }
    }

    /// Uniform hardware margin in millimeters.
    pub fn uniform_mm(mm: f64) -> Self {
        let m = if mm.is_finite() { mm.max(0.0) } else { 0.0 };
        Self {
            left_mm: m,
            right_mm: m,
            top_mm: m,
            bottom_mm: m,
            binding_gutter_mm: 0.0,
        }
    }

    /// Compute the printable rectangle in Paint IR v2 pixels for a sheet of `(sheet_w_px, sheet_h_px)`.
    /// On [`SheetSide::Back`], `binding_gutter_mm` is mirrored to the right edge so recto/verso gutters align!
    pub fn printable_rect_px(&self, sheet_w_px: f64, sheet_h_px: f64, side: SheetSide) -> RectPx {
        let gutter_px = mm_to_px(self.binding_gutter_mm.max(0.0));
        let (extra_left, extra_right) = match side {
            SheetSide::Front => (gutter_px, 0.0),
            SheetSide::Back => (0.0, gutter_px),
        };
        let left = mm_to_px(self.left_mm.max(0.0)) + extra_left;
        let right = mm_to_px(self.right_mm.max(0.0)) + extra_right;
        let top = mm_to_px(self.top_mm.max(0.0));
        let bottom = mm_to_px(self.bottom_mm.max(0.0));

        let avail_w = (sheet_w_px - left - right).max(1.0);
        let avail_h = (sheet_h_px - top - bottom).max(1.0);
        make_rect(
            left.min((sheet_w_px - 1.0).max(0.0)),
            top.min((sheet_h_px - 1.0).max(0.0)),
            avail_w,
            avail_h,
        )
    }

    /// Compute the complete ISO 32000 PDF Page Box Model (`MediaBox`, `CropBox`, `BleedBox`, `TrimBox`, `ArtBox`).
    pub fn compute_pdf_boxes(
        &self,
        sheet_w_px: f64,
        sheet_h_px: f64,
        bleed_mm: f64,
    ) -> PdfPageBoxes {
        let media_box = make_rect(0.0, 0.0, sheet_w_px, sheet_h_px);
        let trim_box = self.printable_rect_px(sheet_w_px, sheet_h_px, SheetSide::Front);
        let bleed_px = mm_to_px(bleed_mm.max(0.0));
        let bleed_x = (trim_box.x - bleed_px).max(0.0);
        let bleed_y = (trim_box.y - bleed_px).max(0.0);
        let bleed_r = (trim_box.x + trim_box.width + bleed_px).min(sheet_w_px);
        let bleed_b = (trim_box.y + trim_box.height + bleed_px).min(sheet_h_px);
        let bleed_box = make_rect(
            bleed_x,
            bleed_y,
            (bleed_r - bleed_x).max(0.0),
            (bleed_b - bleed_y).max(0.0),
        );
        let art_inset = mm_to_px(2.0);
        let art_box = make_rect(
            trim_box.x + art_inset,
            trim_box.y + art_inset,
            (trim_box.width - 2.0 * art_inset).max(0.0),
            (trim_box.height - 2.0 * art_inset).max(0.0),
        );
        PdfPageBoxes {
            media_box,
            crop_box: media_box,
            bleed_box,
            trim_box,
            art_box,
        }
    }
}

/// ISO 32000-1 PDF five-box prepress geometry for a physical press sheet.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfPageBoxes {
    pub media_box: RectPx,
    pub crop_box: RectPx,
    pub bleed_box: RectPx,
    pub trim_box: RectPx,
    pub art_box: RectPx,
}

/// Color management / toner-saving output profile for the print pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColorManagementMode {
    #[default]
    FullColorSrgb,
    GrayscaleLuminance,
    MonochromeHighContrast,
    CmykPressSimulation,
    InkSaverDraft,
}

/// Standard 1-Up scaling policy when logical page dimensions differ from target [`PaperStock`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "fit", rename_all = "camelCase")]
pub enum PageScalingPolicy {
    /// Preserve exact 100% physical scale, centered on the sheet (clipping if oversized).
    ActualSize,
    /// Scale down oversized pages to fit printable area; never enlarge smaller pages.
    #[default]
    ShrinkToPrintableArea,
    /// Scale either up or down (aspect-preserving) to maximize fit inside printable area.
    FitToPrintableArea,
    /// Explicit uniform percentage scale (`10.0..=1000.0`).
    CustomPercent { percent: f64 },
}

/// Commercial prepress marks emitted in `PageForeground` of each physical sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintMarksConfig {
    /// Emit L-shaped trim/crop marks around the trim box corners.
    pub crop_marks: bool,
    /// Emit CMYK-style circle-and-crosshair registration targets on all 4 midpoints.
    pub registration_targets: bool,
    /// Emit CMYK + grayscale density calibration bar along top/side margin.
    pub color_calibration_bars: bool,
    /// Emit bottom slug line with job title, paper stock, sheet number, and imposition summary.
    pub sheet_info_slug: bool,
    /// Bleed allowance in millimeters used to offset crop marks outside trim box.
    pub bleed_mm: f64,
    /// Stroke width of hairline prepress marks in points (default `0.25 pt`).
    pub mark_stroke_pt: f64,
}

impl Default for PrintMarksConfig {
    fn default() -> Self {
        Self {
            crop_marks: false,
            registration_targets: false,
            color_calibration_bars: false,
            sheet_info_slug: false,
            bleed_mm: 3.0,
            mark_stroke_pt: 0.25,
        }
    }
}

impl PrintMarksConfig {
    /// Enable all standard commercial press marks (crop + registration + color bar + slug).
    pub fn commercial_press() -> Self {
        Self {
            crop_marks: true,
            registration_targets: true,
            color_calibration_bars: true,
            sheet_info_slug: true,
            bleed_mm: 3.0,
            mark_stroke_pt: 0.25,
        }
    }

    pub fn any_enabled(&self) -> bool {
        self.crop_marks
            || self.registration_targets
            || self.color_calibration_bars
            || self.sheet_info_slug
    }
}

/// Optional diagonal stamp / confidentiality watermark overlaid on every printed sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatermarkStampConfig {
    pub text: String,
    pub font_family: String,
    pub font_size_px: f64,
    pub color: PaintColor,
    pub angle_deg: f64,
    pub opacity: f32,
    pub front_only: bool,
}

impl WatermarkStampConfig {
    pub fn confidential(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            font_family: "Malgun Gothic".to_string(),
            font_size_px: 54.0,
            color: PaintColor::rgba(200, 40, 40, 255),
            angle_deg: -35.0,
            opacity: 0.18,
            front_only: false,
        }
    }
}

/// Gang-up Step-and-Repeat imposition configuration (business cards, labels, postcards, tickets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRepeatConfig {
    /// Horizontal repeat count (or `0` to auto-pack maximum columns that fit on sheet).
    pub cols: usize,
    /// Vertical repeat count (or `0` to auto-pack maximum rows that fit on sheet).
    pub rows: usize,
    /// Horizontal gap between repeated items in millimeters.
    pub gap_x_mm: f64,
    /// Vertical gap between repeated items in millimeters.
    pub gap_y_mm: f64,
    /// Center the gang-up grid on the physical sheet.
    pub center_on_sheet: bool,
    /// Emit guillotine cut marks between every repeated item.
    pub emit_cut_marks: bool,
    /// Allow rotating the source item 90° if it fits strictly more copies per sheet.
    pub auto_rotate_for_max_yield: bool,
}

impl Default for StepRepeatConfig {
    fn default() -> Self {
        Self {
            cols: 0,
            rows: 0,
            gap_x_mm: 2.0,
            gap_y_mm: 2.0,
            center_on_sheet: true,
            emit_cut_marks: true,
            auto_rotate_for_max_yield: true,
        }
    }
}

/// Top-level imposition mode dispatched by [`PrintEnginePro`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ImpositionMode {
    #[default]
    Standard1Up,
    NUp(NUpConfig),
    Booklet(BookletConfig),
    PosterTiling(PosterTileConfig),
    StepAndRepeat(StepRepeatConfig),
}

/// Master print job configuration unifying media, duplex, collation, page selection, imposition,
/// color management, tray behavior, and commercial prepress marks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintJobConfig {
    pub job_name: String,
    #[serde(default)]
    pub paper_stock: PaperStock,
    #[serde(default)]
    pub orientation: PaperOrientation,
    #[serde(default)]
    pub paper_thickness: PaperThicknessSpec,
    #[serde(default)]
    pub hardware_margins: HardwareMargins,
    #[serde(default)]
    pub duplex: DuplexMode,
    #[serde(default)]
    pub collation: CollationMode,
    /// Number of complete copies (`>= 1`).
    pub copies: usize,
    #[serde(default)]
    pub tray_order: TrayOutputOrder,
    #[serde(default)]
    pub feed_direction: FeedDirection,
    /// When `true`, plans two-pass manual duplex feed order when `duplex.is_duplex()`.
    #[serde(default)]
    pub manual_duplex: bool,
    /// Hancom/Office page-range expression (e.g. `"all"`, `"1, 3-5, 9-, -4, even, reverse"`, `"s1p2-s2p4"`).
    pub page_range: String,
    #[serde(default)]
    pub selection_policy: SelectionPolicy,
    #[serde(default)]
    pub imposition: ImpositionMode,
    #[serde(default)]
    pub scaling: PageScalingPolicy,
    #[serde(default)]
    pub color_mode: ColorManagementMode,
    #[serde(default)]
    pub print_marks: PrintMarksConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<WatermarkStampConfig>,
    /// Target output DPI for telemetry & preflight resolution checks (default 600 DPI).
    pub target_dpi: u32,
}

impl Default for PrintJobConfig {
    fn default() -> Self {
        Self {
            job_name: "Untitled HWP Print Job".to_string(),
            paper_stock: PaperStock::IsoA4,
            orientation: PaperOrientation::Portrait,
            paper_thickness: PaperThicknessSpec::default(),
            hardware_margins: HardwareMargins::standard_laser(),
            duplex: DuplexMode::Simplex,
            collation: CollationMode::Collated,
            copies: 1,
            tray_order: TrayOutputOrder::FaceDownStandard,
            feed_direction: FeedDirection::ShortEdgeFirst,
            manual_duplex: false,
            page_range: "all".to_string(),
            selection_policy: SelectionPolicy::default(),
            imposition: ImpositionMode::Standard1Up,
            scaling: PageScalingPolicy::ShrinkToPrintableArea,
            color_mode: ColorManagementMode::FullColorSrgb,
            print_marks: PrintMarksConfig::default(),
            watermark: None,
            target_dpi: 600,
        }
    }
}

impl PrintJobConfig {
    /// Builder helper setting the paper stock and orientation.
    pub fn with_media(mut self, stock: PaperStock, orientation: PaperOrientation) -> Self {
        self.paper_stock = stock;
        self.orientation = orientation;
        self
    }

    /// Builder helper setting the imposition mode.
    pub fn with_imposition(mut self, imposition: ImpositionMode) -> Self {
        self.imposition = imposition;
        self
    }

    /// Builder helper setting page-range expression.
    pub fn with_page_range(mut self, expr: impl Into<String>) -> Self {
        self.page_range = expr.into();
        self
    }

    /// Builder helper setting duplex mode.
    pub fn with_duplex(mut self, duplex: DuplexMode) -> Self {
        self.duplex = duplex;
        self
    }

    /// Builder helper setting copy count and collation mode.
    pub fn with_copies(mut self, copies: usize, collation: CollationMode) -> Self {
        self.copies = copies.max(1);
        self.collation = collation;
        self
    }
}

/// A single laid-out logical document page entering the print/imposition pipeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogicalPageInput {
    /// 1-based global page number within the document.
    pub global_page: usize,
    /// 1-based section index.
    pub section_index: usize,
    /// 1-based page number inside the section (honoring `NewNumber` restarts).
    pub section_page: usize,
    /// Logical page width in Paint IR v2 pixels (`96 DPI`).
    pub width_px: f64,
    /// Logical page height in Paint IR v2 pixels (`96 DPI`).
    pub height_px: f64,
    /// True if this page begins a chapter requesting recto placement.
    #[serde(default)]
    pub starts_chapter: bool,
    /// True if the source page contains no visible paint commands.
    #[serde(default)]
    pub is_blank: bool,
    /// Optional human-readable page label (e.g. `"iv"`, `"2-3"`, `"가"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Complete Paint IR v2 hierarchical scene graph of this logical page.
    pub scene: SceneLayerTree,
}

impl LogicalPageInput {
    /// Build a [`LogicalPageInput`] from a [`SceneLayerTree`] using single-section defaults.
    pub fn from_scene(global_page: usize, scene: SceneLayerTree) -> Self {
        let width_px = if scene.width_px.is_finite() && scene.width_px > 0.0 {
            scene.width_px
        } else {
            PaperStock::IsoA4.dimensions_mm().width_px()
        };
        let height_px = if scene.height_px.is_finite() && scene.height_px > 0.0 {
            scene.height_px
        } else {
            PaperStock::IsoA4.dimensions_mm().height_px()
        };
        Self {
            global_page,
            section_index: 1,
            section_page: global_page,
            width_px,
            height_px,
            starts_chapter: false,
            is_blank: false,
            label: Some(global_page.to_string()),
            scene,
        }
    }

    /// Return the formatted page label or default Arabic global page number.
    pub fn effective_label(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| self.global_page.to_string())
    }
}

/// Exact geometric placement & affine transform of one logical page (or tile/blank slot)
/// onto a physical sheet face.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedPageTransform {
    /// 1-based logical global page number (`None` if synthetic blank filler).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_page: Option<usize>,
    /// 0-based index into the caller's `pages` slice (`None` if synthetic blank).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_index: Option<usize>,
    /// Source crop rectangle in logical page coordinates.
    pub source_rect_px: RectPx,
    /// Destination rectangle in physical sheet coordinates.
    pub dest_rect_px: RectPx,
    /// Clipping rectangle enforced in physical sheet coordinates.
    pub clip_rect_px: RectPx,
    /// Exact 2D affine matrix mapping source page coordinates into physical sheet coordinates.
    pub transform: Transform2D,
    /// Effective clockwise rotation applied to this logical page in degrees (`0`, `90`, `180`, `270`).
    pub rotation_deg: f64,
    /// Effective horizontal scale factor.
    pub scale_x: f64,
    /// Effective vertical scale factor.
    pub scale_y: f64,
    /// Horizontal creep compensation shift applied in pixels (nonzero for inner booklet sheets).
    pub creep_shift_px: f64,
    /// Grid/slot coordinates `(col, row)` when placed in N-Up, signature, or poster mosaic.
    pub grid_col: usize,
    pub grid_row: usize,
    /// True when this slot is a synthetic blank filler page.
    pub is_blank_filler: bool,
    /// Descriptive label (e.g. `"Slot 1 (p.3)"`, `"R1C2"`, `"Sig 1 · p.16"`).
    pub slot_label: String,
}

/// Estimated ink/toner area coverage metrics for one rendered sheet face.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InkCoverageReport {
    /// Fraction `[0.0, 1.0]` of sheet area covered by non-white paint commands.
    pub total_coverage_ratio: f64,
    /// Approximate Cyan channel coverage `[0.0, 1.0]`.
    pub cyan_ratio: f64,
    /// Approximate Magenta channel coverage `[0.0, 1.0]`.
    pub magenta_ratio: f64,
    /// Approximate Yellow channel coverage `[0.0, 1.0]`.
    pub yellow_ratio: f64,
    /// Approximate Black (Key) channel coverage `[0.0, 1.0]`.
    pub black_ratio: f64,
    /// Total Ink Limit (TIL) peak percentage estimate (`0.0..=400.0`).
    pub peak_til_percent: f64,
    /// Number of non-background paint commands analyzed.
    pub analyzed_command_count: usize,
}

/// One rendered face (Front or Back) of a physical press/printer sheet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalSheetSide {
    pub side: SheetSide,
    pub placements: Vec<PlacedPageTransform>,
    pub scene: SceneLayerTree,
    pub marks_emitted: usize,
    pub ink_coverage: InkCoverageReport,
    pub duplex_180_flipped: bool,
}

/// One physical piece of paper media in the print plan (carrying front and optional back faces).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhysicalSheet {
    /// 0-based canonical sheet index across the job.
    pub sheet_index: usize,
    /// 0-based copy index (`0..copies`).
    pub copy_index: usize,
    /// Optional 0-based signature index for booklet jobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_index: Option<usize>,
    /// True when this sheet is a slip/separator sheet inserted between copies.
    pub is_separator_sheet: bool,
    /// Physical sheet width in Paint IR v2 pixels.
    pub media_width_px: f64,
    /// Physical sheet height in Paint IR v2 pixels.
    pub media_height_px: f64,
    /// Front face (always present).
    pub front: PhysicalSheetSide,
    /// Back face (`Some` for duplex sheets, `None` for simplex or single-side French-fold/poster).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back: Option<PhysicalSheetSide>,
    /// ISO 32000-1 five-box geometry for this sheet.
    pub pdf_boxes: PdfPageBoxes,
}

impl PhysicalSheet {
    /// Validate both front and optional back [`SceneLayerTree`] using [`validate_scene_tree`].
    pub fn validate_scenes(&self) -> bool {
        let front_ok = validate_scene_tree(&self.front.scene, None).is_valid();
        let back_ok = self
            .back
            .as_ref()
            .is_none_or(|b| validate_scene_tree(&b.scene, None).is_valid());
        front_ok && back_ok
    }
}

/// Severity of a print preflight or planning diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrintDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// Machine-readable diagnostic codes emitted by [`PrintEnginePro`] preflight & layout checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PrintDiagnosticCode {
    MarginClippingRisk,
    ExcessiveDownscale,
    ExcessiveUpscale,
    MixedSourceOrientations,
    SaddleStitchThicknessWarning,
    BleedExceedsHardwareMargin,
    HighInkCoverageTil,
    ManualDuplexRequired,
    BlankPagesInserted,
    PosterLargeSheetCount,
    EmptySelectionFallback,
    SceneValidationIssue,
}

/// Single diagnostic message produced during print planning or preflight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintDiagnostic {
    pub severity: PrintDiagnosticSeverity,
    pub code: PrintDiagnosticCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sheet_index: Option<usize>,
    pub message: String,
}

/// Fatal errors preventing construction of a [`PrintSheetPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "error", rename_all = "camelCase")]
pub enum PrintEngineError {
    PageRangeError(PageRangeParseError),
    EmptyInputDocument,
    InvalidSheetDimensions { message: String },
    InvalidGridDimensions { cols: usize, rows: usize },
    InvalidScaleFactor { value: String },
    InvalidOverlapMargin { message: String },
    InvalidCopyCount,
    InvalidBookletConfig { message: String },
}

impl fmt::Display for PrintEngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PageRangeError(e) => write!(f, "{e}"),
            Self::EmptyInputDocument => write!(f, "cannot plan print job for an empty document"),
            Self::InvalidSheetDimensions { message } => {
                write!(f, "invalid sheet dimensions: {message}")
            }
            Self::InvalidGridDimensions { cols, rows } => {
                write!(
                    f,
                    "invalid imposition grid {cols}x{rows}; cols and rows must be >= 1"
                )
            }
            Self::InvalidScaleFactor { value } => write!(f, "invalid scale factor: {value}"),
            Self::InvalidOverlapMargin { message } => {
                write!(f, "invalid poster overlap margin: {message}")
            }
            Self::InvalidCopyCount => write!(f, "copy count must be >= 1"),
            Self::InvalidBookletConfig { message } => {
                write!(f, "invalid booklet configuration: {message}")
            }
        }
    }
}

impl std::error::Error for PrintEngineError {}

impl From<PageRangeParseError> for PrintEngineError {
    fn from(err: PageRangeParseError) -> Self {
        Self::PageRangeError(err)
    }
}

/// Preflight summary checking physical press readiness of a planned print job.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightReport {
    pub passed: bool,
    pub warning_count: usize,
    pub error_count: usize,
    pub all_scenes_valid: bool,
    pub min_scale_factor: f64,
    pub max_scale_factor: f64,
    pub max_ink_coverage_ratio: f64,
    pub mixed_source_sizes: bool,
    pub estimated_stack_height_mm: f64,
    pub estimated_total_weight_grams: f64,
}

/// Cost parameters for print budgeting & toner/media estimation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintCostModel {
    /// Currency cost per single physical sheet of paper media.
    pub paper_cost_per_sheet: f64,
    /// Cost per mono impression at 5% standard ISO/IEC 19752 coverage.
    pub mono_impression_cost_at_5pct: f64,
    /// Cost per color impression at 20% combined CMYK coverage.
    pub color_impression_cost_at_20pct: f64,
    /// Optional finishing/binding surcharge per copy (e.g. saddle-stitch / perfect-bind).
    pub binding_cost_per_copy: f64,
}

impl Default for PrintCostModel {
    fn default() -> Self {
        Self {
            paper_cost_per_sheet: 0.012,
            mono_impression_cost_at_5pct: 0.018,
            color_impression_cost_at_20pct: 0.085,
            binding_cost_per_copy: 0.0,
        }
    }
}

/// Estimated resource & financial budget for a planned print job.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintCostEstimate {
    pub physical_sheets: usize,
    pub total_impressions: usize,
    pub media_cost: f64,
    pub toner_ink_cost: f64,
    pub finishing_cost: f64,
    pub total_cost: f64,
    pub paper_weight_grams: f64,
}

/// High-level summary counters of a planned [`PrintSheetPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintJobSummary {
    pub job_name: String,
    pub paper_stock_name: String,
    pub effective_orientation: PaperOrientation,
    pub source_page_count: usize,
    pub selected_logical_pages: usize,
    pub inserted_blank_pages: usize,
    pub unique_sheets_per_copy: usize,
    pub copies: usize,
    pub total_physical_sheets: usize,
    pub total_impressions: usize,
    pub duplex_mode: DuplexMode,
    pub collation_mode: CollationMode,
}

/// Complete, validated, tray-ordered output produced by [`PrintEnginePro`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintSheetPlan {
    pub summary: PrintJobSummary,
    pub selection: PageRangeSelection,
    pub sheets: Vec<PhysicalSheet>,
    pub tray_plan: TrayPermutationPlan,
    pub stack_verification: StackVerificationResult,
    pub preflight: PreflightReport,
    pub cost_estimate: PrintCostEstimate,
    pub diagnostics: Vec<PrintDiagnostic>,
    /// Populated when `imposition` is [`ImpositionMode::NUp`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nup_area_report: Option<NUpAreaReport>,
    /// Populated when `imposition` is [`ImpositionMode::Booklet`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spine_report: Option<SpineThicknessReport>,
    /// Populated when `imposition` is [`ImpositionMode::PosterTiling`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub poster_assembly_plans: Vec<PosterAssemblyPlan>,
}

impl PrintSheetPlan {
    /// Returns `true` when every rendered front and back [`SceneLayerTree`] passes `validate_scene_tree`.
    pub fn all_scenes_valid(&self) -> bool {
        self.sheets.iter().all(PhysicalSheet::validate_scenes)
    }

    /// Iterate sheets in the exact physical tray feed sequence (`tray_plan.feed_order`).
    pub fn sheets_in_tray_order(&self) -> Vec<&PhysicalSheet> {
        self.tray_plan
            .feed_order
            .iter()
            .filter_map(|&idx| self.sheets.get(idx))
            .collect()
    }
}

/// Build a sanitized [`PaintCommand::DrawText`] label guaranteed to pass [`validate_scene_tree`].
pub fn make_label_command(
    x: f64,
    y: f64,
    text: String,
    font_size_px: f64,
    color: PaintColor,
    bold: bool,
) -> PaintCommand {
    let fs = if font_size_px.is_finite() {
        font_size_px.max(1.0)
    } else {
        8.0
    };
    let approx_w = (text.chars().count() as f64 * fs * 0.58).max(1.0);
    PaintCommand::DrawText {
        x: if x.is_finite() { x } else { 0.0 },
        y: if y.is_finite() { y } else { 0.0 },
        text,
        font_family: "Malgun Gothic".to_string(),
        font_resource_id: None,
        font_size_px: fs,
        bold,
        italic: false,
        color,
        width_px: approx_w,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Build a sanitized [`PaintCommand::StrokeLine`] command (solid or dashed).
pub fn make_line_command(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    width: f64,
    color: PaintColor,
    dash: Option<Vec<f64>>,
) -> PaintCommand {
    let w = if width.is_finite() {
        width.max(0.1)
    } else {
        0.5
    };
    let stroke = match dash {
        Some(pattern) if !pattern.is_empty() => StrokeStyle::dashed(
            w,
            pattern
                .into_iter()
                .map(|d| if d.is_finite() { d.max(0.1) } else { 2.0 })
                .collect(),
        ),
        _ => StrokeStyle::solid(w),
    };
    PaintCommand::StrokeLine {
        x1: if x1.is_finite() { x1 } else { 0.0 },
        y1: if y1.is_finite() { y1 } else { 0.0 },
        x2: if x2.is_finite() { x2 } else { 0.0 },
        y2: if y2.is_finite() { y2 } else { 0.0 },
        stroke,
        color,
        border_style: BorderLineStyle::Solid,
    }
}

/// Initialize a clean physical sheet [`SceneLayerTree`] with `RenderProfile::Print` and a white media backdrop.
pub fn init_sheet_scene(page_index: usize, width_px: f64, height_px: f64) -> SceneLayerTree {
    let w = if width_px.is_finite() {
        width_px.max(1.0)
    } else {
        793.7
    };
    let h = if height_px.is_finite() {
        height_px.max(1.0)
    } else {
        1122.5
    };
    let mut tree = SceneLayerTree::new(page_index, w, h);
    tree.profile = RenderProfile::Print;
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: make_rect(0.0, 0.0, w, h),
            brush: PaintBrush::solid(PaintColor::WHITE),
        },
    );
    tree
}

/// Embed a source logical page's [`SceneLayerTree`] into `target` sheet's `FlowContent` plane,
/// clipped to `sheet_clip_rect` in physical sheet coordinates and transformed by `transform`.
///
/// Preserves the source page's internal 4-plane z-order (`MasterBackground -> FlowContent ->
/// FloatOverlay -> PageForeground`) inside its isolated clipped cell group so adjacent cells
/// on an N-Up, signature, or poster sheet never interleave or bleed across clip boundaries.
pub fn wrap_source_scene_in_slot(
    target: &mut SceneLayerTree,
    source: &SceneLayerTree,
    transform: Transform2D,
    sheet_clip_rect: RectPx,
    slot_id: &str,
    slot_label: &str,
) {
    let mut ordered_children: Vec<LayerNode> = Vec::new();
    for plane in PaintPlane::ALL {
        if let Some(layer) = source.plane(plane)
            && !layer.nodes.is_empty()
        {
            ordered_children.extend(layer.nodes.iter().cloned());
        }
    }

    let safe_transform = if transform.is_finite() {
        transform
    } else {
        Transform2D::identity()
    };
    let safe_clip = make_rect(
        sheet_clip_rect.x,
        sheet_clip_rect.y,
        sheet_clip_rect.width,
        sheet_clip_rect.height,
    );

    let transformed_group = LayerNode::Group {
        transform: Some(safe_transform),
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: None,
            id: Some(slot_id.to_string()),
            label: Some(slot_label.to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: ordered_children,
    };

    target.push_node(
        PaintPlane::FlowContent,
        LayerNode::Clip {
            shape: ClipShape::Rect(safe_clip),
            child: Box::new(transformed_group),
        },
    );
}

/// Compute the 180-degree rotation transform around the sheet center `(sheet_w/2, sheet_h/2)`
/// when a duplex back face requires tumble inversion, or `None` when upright.
pub fn compute_duplex_back_flip(
    sheet_w_px: f64,
    sheet_h_px: f64,
    duplex: DuplexMode,
) -> Option<Transform2D> {
    if !duplex.requires_back_180_rotation(sheet_w_px, sheet_h_px) {
        return None;
    }
    // Exact 180° rotation about (W/2, H/2): x' = -x + W, y' = -y + H (zero trigonometric drift!).
    Some(Transform2D {
        a: -1.0,
        b: 0.0,
        c: 0.0,
        d: -1.0,
        e: sheet_w_px,
        f: sheet_h_px,
    })
}

/// Apply an exact 180-degree rotation around `(sheet_w/2, sheet_h/2)` to every non-background
/// node in `scene` for duplex back-side tumble alignment.
pub fn apply_sheet_180_flip_to_scene(scene: &mut SceneLayerTree) {
    let flip = Transform2D {
        a: -1.0,
        b: 0.0,
        c: 0.0,
        d: -1.0,
        e: scene.width_px,
        f: scene.height_px,
    };
    for plane in [
        PaintPlane::FlowContent,
        PaintPlane::FloatOverlay,
        PaintPlane::PageForeground,
    ] {
        let layer = scene.plane_mut(plane);
        if !layer.nodes.is_empty() {
            let children = std::mem::take(&mut layer.nodes);
            layer.nodes.push(LayerNode::Group {
                transform: Some(flip),
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: None,
                    id: Some("duplex-back-180-flip".to_string()),
                    label: Some("Duplex 180-deg Tumble".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children,
            });
        }
    }
}

/// Emit 8 L-shaped corner crop/trim marks around `trim` box (two perpendicular strokes per corner).
pub fn emit_crop_marks(
    cmds: &mut Vec<PaintCommand>,
    trim: RectPx,
    mark_len_px: f64,
    mark_offset_px: f64,
    stroke_w_px: f64,
    color: PaintColor,
) {
    let len = mark_len_px.max(2.0);
    let off = mark_offset_px.max(1.0);
    let x0 = trim.x;
    let y0 = trim.y;
    let x1 = trim.x + trim.width;
    let y1 = trim.y + trim.height;

    // Top-left corner
    cmds.push(make_line_command(
        x0 - off - len,
        y0,
        x0 - off,
        y0,
        stroke_w_px,
        color,
        None,
    ));
    cmds.push(make_line_command(
        x0,
        y0 - off - len,
        x0,
        y0 - off,
        stroke_w_px,
        color,
        None,
    ));
    // Top-right corner
    cmds.push(make_line_command(
        x1 + off,
        y0,
        x1 + off + len,
        y0,
        stroke_w_px,
        color,
        None,
    ));
    cmds.push(make_line_command(
        x1,
        y0 - off - len,
        x1,
        y0 - off,
        stroke_w_px,
        color,
        None,
    ));
    // Bottom-left corner
    cmds.push(make_line_command(
        x0 - off - len,
        y1,
        x0 - off,
        y1,
        stroke_w_px,
        color,
        None,
    ));
    cmds.push(make_line_command(
        x0,
        y1 + off,
        x0,
        y1 + off + len,
        stroke_w_px,
        color,
        None,
    ));
    // Bottom-right corner
    cmds.push(make_line_command(
        x1 + off,
        y1,
        x1 + off + len,
        y1,
        stroke_w_px,
        color,
        None,
    ));
    cmds.push(make_line_command(
        x1,
        y1 + off,
        x1,
        y1 + off + len,
        stroke_w_px,
        color,
        None,
    ));
}

/// Emit a commercial offset-press registration bullseye target (concentric circle + crosshair).
pub fn emit_registration_target(
    cmds: &mut Vec<PaintCommand>,
    cx: f64,
    cy: f64,
    radius_px: f64,
    stroke_w_px: f64,
    color: PaintColor,
) {
    let r = radius_px.max(2.0);
    let w = stroke_w_px.max(0.2);
    let arm = r * 1.55;
    cmds.push(PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: r,
        ry: r,
        fill: None,
        stroke: Some((StrokeStyle::solid(w), color)),
    });
    cmds.push(PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: r * 0.45,
        ry: r * 0.45,
        fill: Some(PaintBrush::solid(color)),
        stroke: None,
    });
    cmds.push(make_line_command(
        cx - arm,
        cy,
        cx + arm,
        cy,
        w,
        color,
        None,
    ));
    cmds.push(make_line_command(
        cx,
        cy - arm,
        cx,
        cy + arm,
        w,
        color,
        None,
    ));
}

/// Emit an 11-patch CMYK + RGB + Grayscale density calibration strip for press densitometry.
pub fn emit_color_calibration_bar(
    cmds: &mut Vec<PaintCommand>,
    origin_x: f64,
    origin_y: f64,
    swatch_w_px: f64,
    swatch_h_px: f64,
) {
    const PATCHES: [PaintColor; 11] = [
        PaintColor::rgb(0, 174, 239),   // Cyan 100%
        PaintColor::rgb(236, 0, 140),   // Magenta 100%
        PaintColor::rgb(255, 242, 0),   // Yellow 100%
        PaintColor::rgb(0, 0, 0),       // Key Black 100%
        PaintColor::rgb(237, 28, 36),   // Overprint M+Y Red
        PaintColor::rgb(0, 166, 81),    // Overprint C+Y Green
        PaintColor::rgb(46, 49, 146),   // Overprint C+M Blue
        PaintColor::rgb(51, 51, 51),    // 80% K
        PaintColor::rgb(128, 128, 128), // 50% K
        PaintColor::rgb(191, 191, 191), // 25% K
        PaintColor::rgb(230, 230, 230), // 10% K
    ];
    let sw = swatch_w_px.max(4.0);
    let sh = swatch_h_px.max(3.0);
    for (idx, color) in PATCHES.iter().enumerate() {
        let rx = origin_x + (idx as f64) * sw;
        let rect = make_rect(rx, origin_y, sw, sh);
        cmds.push(PaintCommand::FillRect {
            rect,
            brush: PaintBrush::solid(*color),
        });
        cmds.push(PaintCommand::StrokeRect {
            rect,
            stroke: StrokeStyle::solid(0.3),
            color: PaintColor::rgb(64, 64, 64),
        });
    }
}

/// Emit bottom sheet-info slug bar (job name, stock, sheet number, side, imposition tag).
pub fn emit_sheet_slug_bar(
    cmds: &mut Vec<PaintCommand>,
    sheet_w_px: f64,
    sheet_h_px: f64,
    margin_bottom_px: f64,
    slug_text: &str,
) {
    let font_size = 7.0;
    let y =
        (sheet_h_px - (margin_bottom_px * 0.35).max(6.0)).clamp(font_size + 2.0, sheet_h_px - 2.0);
    let x = mm_to_px(4.5).min(sheet_w_px * 0.25);
    cmds.push(make_label_command(
        x,
        y,
        slug_text.to_string(),
        font_size,
        PaintColor::rgb(55, 55, 55),
        false,
    ));
}

/// Emit a diagonal watermark stamp centered on the sheet inside `PageForeground`.
pub fn emit_watermark_stamp(
    scene: &mut SceneLayerTree,
    cfg: &WatermarkStampConfig,
    side: SheetSide,
) {
    if cfg.front_only && side == SheetSide::Back {
        return;
    }
    if cfg.text.trim().is_empty() {
        return;
    }
    let cx = scene.width_px * 0.5;
    let cy = scene.height_px * 0.5;
    let fs = if cfg.font_size_px.is_finite() {
        cfg.font_size_px.clamp(8.0, 240.0)
    } else {
        48.0
    };
    let approx_w = (cfg.text.chars().count() as f64 * fs * 0.62).max(1.0);
    let opacity = if cfg.opacity.is_finite() {
        cfg.opacity.clamp(0.02, 1.0)
    } else {
        0.18
    };
    let angle_rad = if cfg.angle_deg.is_finite() {
        cfg.angle_deg.to_radians()
    } else {
        (-35.0_f64).to_radians()
    };
    let rot = Transform2D::rotate_around(angle_rad, cx, cy);
    let cmd = PaintCommand::DrawText {
        x: cx - approx_w * 0.5,
        y: cy + fs * 0.35,
        text: cfg.text.clone(),
        font_family: cfg.font_family.clone(),
        font_resource_id: None,
        font_size_px: fs,
        bold: true,
        italic: false,
        color: cfg.color,
        width_px: approx_w,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    };

    scene.push_node(
        PaintPlane::PageForeground,
        LayerNode::Group {
            transform: Some(rot),
            clip: None,
            opacity,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(crate::paint::SemanticRole::Watermark),
                id: Some("print-watermark".to_string()),
                label: Some(cfg.text.clone()),
                z_order: 100,
                editor_only: false,
            }),
            children: vec![LayerNode::leaf(vec![cmd])],
        },
    );
}

/// Apply all configured [`PrintMarksConfig`] elements onto `scene`'s `PageForeground` plane and
/// return the number of mark primitives emitted.
pub fn apply_print_marks_to_scene(
    scene: &mut SceneLayerTree,
    marks: &PrintMarksConfig,
    boxes: &PdfPageBoxes,
    slug_text: &str,
) -> usize {
    if !marks.any_enabled() {
        return 0;
    }
    let mut cmds = Vec::new();
    let stroke_px = pt_to_px(marks.mark_stroke_pt.clamp(0.15, 3.0));
    let reg_black = PaintColor::rgb(18, 18, 18);

    if marks.crop_marks {
        let len_px = mm_to_px(4.5);
        let offset_px = mm_to_px(marks.bleed_mm.clamp(1.0, 10.0) * 0.5);
        emit_crop_marks(
            &mut cmds,
            boxes.trim_box,
            len_px,
            offset_px,
            stroke_px,
            reg_black,
        );
    }

    if marks.registration_targets {
        let r = mm_to_px(1.8);
        let mid_x = scene.width_px * 0.5;
        let mid_y = scene.height_px * 0.5;
        let top_y = (boxes.trim_box.y * 0.5).max(r + 1.0);
        let bot_y = (scene.height_px
            - (scene.height_px - (boxes.trim_box.y + boxes.trim_box.height)) * 0.5)
            .min(scene.height_px - r - 1.0);
        let left_x = (boxes.trim_box.x * 0.5).max(r + 1.0);
        let right_x = (scene.width_px
            - (scene.width_px - (boxes.trim_box.x + boxes.trim_box.width)) * 0.5)
            .min(scene.width_px - r - 1.0);
        emit_registration_target(&mut cmds, mid_x, top_y, r, stroke_px, reg_black);
        emit_registration_target(&mut cmds, mid_x, bot_y, r, stroke_px, reg_black);
        emit_registration_target(&mut cmds, left_x, mid_y, r, stroke_px, reg_black);
        emit_registration_target(&mut cmds, right_x, mid_y, r, stroke_px, reg_black);
    }

    if marks.color_calibration_bars {
        let sw = mm_to_px(4.0);
        let sh = mm_to_px(2.4);
        let total_bar_w = sw * 11.0;
        let ox =
            (boxes.trim_box.x + mm_to_px(2.0)).min((scene.width_px - total_bar_w - 2.0).max(2.0));
        let oy = (boxes.trim_box.y - sh - mm_to_px(1.0)).max(1.5);
        emit_color_calibration_bar(&mut cmds, ox, oy, sw, sh);
    }

    if marks.sheet_info_slug {
        let margin_b = (scene.height_px - (boxes.trim_box.y + boxes.trim_box.height)).max(8.0);
        emit_sheet_slug_bar(
            &mut cmds,
            scene.width_px,
            scene.height_px,
            margin_b,
            slug_text,
        );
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
                    id: Some("prepress-print-marks".to_string()),
                    label: Some("Prepress Print Marks".to_string()),
                    z_order: 90,
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(cmds)],
            },
        );
    }
    count
}

/// Approximate RGB -> CMYK conversion for ink coverage & Total Ink Limit (TIL) preflight telemetry.
fn rgb_to_cmyk(color: PaintColor) -> (f64, f64, f64, f64) {
    let alpha = f64::from(color.a) / 255.0;
    if alpha <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let r = f64::from(color.r) / 255.0;
    let g = f64::from(color.g) / 255.0;
    let b = f64::from(color.b) / 255.0;
    let k = 1.0 - r.max(g).max(b);
    if (1.0 - k) <= 1e-6 {
        return (0.0, 0.0, 0.0, alpha);
    }
    let inv = 1.0 / (1.0 - k);
    let c = ((1.0 - r - k) * inv).clamp(0.0, 1.0) * alpha;
    let m = ((1.0 - g - k) * inv).clamp(0.0, 1.0) * alpha;
    let y = ((1.0 - b - k) * inv).clamp(0.0, 1.0) * alpha;
    (c, m, y, k * alpha)
}

/// Analyze a rendered [`SceneLayerTree`] to estimate ink/toner area coverage & CMYK channel ratios.
pub fn estimate_scene_ink_coverage(tree: &SceneLayerTree) -> InkCoverageReport {
    let sheet_area = (tree.width_px * tree.height_px).max(1.0);
    let mut sum_area = 0.0_f64;
    let mut sum_c = 0.0_f64;
    let mut sum_m = 0.0_f64;
    let mut sum_y = 0.0_f64;
    let mut sum_k = 0.0_f64;
    let mut peak_til = 0.0_f64;
    let mut cmd_count = 0usize;

    let mut acc_color = |area: f64, color: PaintColor| {
        if color == PaintColor::WHITE || color.a == 0 {
            return;
        }
        let a = area.clamp(0.0, sheet_area);
        let (c, m, y, k) = rgb_to_cmyk(color);
        let til = (c + m + y + k) * 100.0;
        if til > peak_til {
            peak_til = til;
        }
        sum_area += a;
        sum_c += a * c;
        sum_m += a * m;
        sum_y += a * y;
        sum_k += a * k;
    };

    for plane in [
        PaintPlane::FlowContent,
        PaintPlane::FloatOverlay,
        PaintPlane::PageForeground,
    ] {
        let Some(layer) = tree.plane(plane) else {
            continue;
        };
        let mut flat = Vec::new();
        for node in &layer.nodes {
            node.flatten_into(RenderProfile::Print, &mut flat);
        }
        for cmd in &flat {
            match cmd {
                PaintCommand::FillRect { rect, brush } => {
                    cmd_count += 1;
                    let color = match brush {
                        PaintBrush::Solid(c) => *c,
                        PaintBrush::HatchPattern { fg, .. } => *fg,
                        _ => PaintColor::rgb(120, 120, 120),
                    };
                    acc_color(rect.width * rect.height, color);
                }
                PaintCommand::StrokeRect {
                    rect,
                    stroke,
                    color,
                } => {
                    cmd_count += 1;
                    let perim = 2.0 * (rect.width + rect.height);
                    acc_color(perim * stroke.width, *color);
                }
                PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke,
                    color,
                    ..
                } => {
                    cmd_count += 1;
                    let len = (x2 - x1).hypot(y2 - y1);
                    acc_color(len * stroke.width, *color);
                }
                PaintCommand::DrawEllipse {
                    rx,
                    ry,
                    fill,
                    stroke,
                    ..
                } => {
                    cmd_count += 1;
                    if let Some(PaintBrush::Solid(c)) = fill {
                        acc_color(std::f64::consts::PI * rx * ry, *c);
                    }
                    if let Some((st, c)) = stroke {
                        let approx_c = std::f64::consts::TAU * ((rx * rx + ry * ry) * 0.5).sqrt();
                        acc_color(approx_c * st.width, *c);
                    }
                }
                PaintCommand::DrawText {
                    font_size_px,
                    width_px,
                    color,
                    ..
                } => {
                    cmd_count += 1;
                    // Empirical glyph ink fill factor ~22% of text bounding box.
                    acc_color(width_px * font_size_px * 0.22, *color);
                }
                PaintCommand::FillPath { path, brush, .. } => {
                    cmd_count += 1;
                    if let Some(bb) = path.bounding_box() {
                        let color = match brush {
                            PaintBrush::Solid(c) => *c,
                            _ => PaintColor::rgb(110, 110, 110),
                        };
                        acc_color(bb.width * bb.height * 0.5, color);
                    }
                }
                PaintCommand::StrokePath {
                    path,
                    stroke,
                    color,
                } => {
                    cmd_count += 1;
                    if let Some(bb) = path.bounding_box() {
                        acc_color((bb.width + bb.height) * stroke.width, *color);
                    }
                }
                PaintCommand::DrawImage { rect, .. }
                | PaintCommand::DrawInlineImage { rect, .. } => {
                    cmd_count += 1;
                    acc_color(
                        rect.width * rect.height * 0.45,
                        PaintColor::rgb(100, 110, 120),
                    );
                }
                _ => {}
            }
        }
    }

    InkCoverageReport {
        total_coverage_ratio: (sum_area / sheet_area).clamp(0.0, 1.0),
        cyan_ratio: (sum_c / sheet_area).clamp(0.0, 1.0),
        magenta_ratio: (sum_m / sheet_area).clamp(0.0, 1.0),
        yellow_ratio: (sum_y / sheet_area).clamp(0.0, 1.0),
        black_ratio: (sum_k / sheet_area).clamp(0.0, 1.0),
        peak_til_percent: peak_til.clamp(0.0, 400.0),
        analyzed_command_count: cmd_count,
    }
}

/// Transform a [`PaintColor`] according to the requested [`ColorManagementMode`].
pub fn transform_color_for_mode(color: PaintColor, mode: ColorManagementMode) -> PaintColor {
    match mode {
        ColorManagementMode::FullColorSrgb => color,
        ColorManagementMode::GrayscaleLuminance => {
            let luma = (0.2126 * f64::from(color.r)
                + 0.7152 * f64::from(color.g)
                + 0.0722 * f64::from(color.b))
            .round()
            .clamp(0.0, 255.0) as u8;
            PaintColor::rgba(luma, luma, luma, color.a)
        }
        ColorManagementMode::MonochromeHighContrast => {
            let luma = 0.2126 * f64::from(color.r)
                + 0.7152 * f64::from(color.g)
                + 0.0722 * f64::from(color.b);
            let v = if luma >= 148.0 { 255 } else { 0 };
            PaintColor::rgba(v, v, v, color.a)
        }
        ColorManagementMode::CmykPressSimulation => {
            // Gamut compression toward FOGRA39 coated CMYK gamut (desaturates extreme RGB primaries).
            let (c, m, y, k) = rgb_to_cmyk(color);
            let r = ((1.0 - c.min(1.0)) * (1.0 - k.min(1.0)) * 246.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            let g = ((1.0 - m.min(1.0)) * (1.0 - k.min(1.0)) * 244.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = ((1.0 - y.min(1.0)) * (1.0 - k.min(1.0)) * 240.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            PaintColor::rgba(r, g, b, color.a)
        }
        ColorManagementMode::InkSaverDraft => {
            // Lightens dark ink by ~25% toward white to conserve toner in draft mode.
            color.lighten(0.25)
        }
    }
}

/// Recursively transform paint command colors inside a [`SceneLayerTree`] for `mode`.
pub fn apply_color_management_to_scene(tree: &mut SceneLayerTree, mode: ColorManagementMode) {
    if mode == ColorManagementMode::FullColorSrgb {
        return;
    }
    for plane in &mut tree.planes {
        if plane.plane == PaintPlane::MasterBackground {
            continue;
        }
        for node in &mut plane.nodes {
            transform_node_colors(node, mode);
        }
    }
}

fn transform_node_colors(node: &mut LayerNode, mode: ColorManagementMode) {
    match node {
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            for ch in children {
                transform_node_colors(ch, mode);
            }
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => {
            transform_node_colors(child, mode);
        }
        LayerNode::Leaf { commands } => {
            for cmd in commands {
                match cmd {
                    PaintCommand::FillRect { brush, .. } | PaintCommand::FillPath { brush, .. } => {
                        transform_brush_colors(brush, mode);
                    }
                    PaintCommand::StrokeRect { color, .. }
                    | PaintCommand::StrokeLine { color, .. }
                    | PaintCommand::StrokePath { color, .. }
                    | PaintCommand::DrawText { color, .. }
                    | PaintCommand::TabLeader { color, .. }
                    | PaintCommand::TextControlMark { color, .. } => {
                        *color = transform_color_for_mode(*color, mode);
                    }
                    PaintCommand::DrawEllipse { fill, stroke, .. } => {
                        if let Some(b) = fill {
                            transform_brush_colors(b, mode);
                        }
                        if let Some((_, c)) = stroke {
                            *c = transform_color_for_mode(*c, mode);
                        }
                    }
                    PaintCommand::DrawGlyphOutline { fill, stroke, .. } => {
                        if let Some(c) = fill {
                            *c = transform_color_for_mode(*c, mode);
                        }
                        if let Some((_, c)) = stroke {
                            *c = transform_color_for_mode(*c, mode);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn transform_brush_colors(brush: &mut PaintBrush, mode: ColorManagementMode) {
    match brush {
        PaintBrush::Solid(c) => *c = transform_color_for_mode(*c, mode),
        PaintBrush::LinearGradient { stops, .. }
        | PaintBrush::RadialGradient { stops, .. }
        | PaintBrush::ConicalGradient { stops, .. }
        | PaintBrush::SquareGradient { stops, .. } => {
            for st in stops {
                st.color = transform_color_for_mode(st.color, mode);
            }
        }
        PaintBrush::HatchPattern { fg, bg, .. } => {
            *fg = transform_color_for_mode(*fg, mode);
            if let Some(b) = bg {
                *b = transform_color_for_mode(*b, mode);
            }
        }
        PaintBrush::ImagePattern { .. } => {}
    }
}

/// Master print-driver & sheet imposition engine orchestrating page selection, N-Up,
/// signature booklet imposition, poster tiling, step-and-repeat gang-up, collation,
/// tray permutation, prepress marks, color management, preflight, and cost estimation.
#[derive(Debug, Clone, Default)]
pub struct PrintEnginePro {
    pub cost_model: PrintCostModel,
}

impl PrintEnginePro {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_cost_model(cost_model: PrintCostModel) -> Self {
        Self { cost_model }
    }

    /// Construct a [`DocumentPageMap`] directly from a slice of [`LogicalPageInput`] pages.
    pub fn build_document_page_map(pages: &[LogicalPageInput]) -> DocumentPageMap {
        if pages.is_empty() {
            return DocumentPageMap::single_section(0);
        }

        let mut sections: Vec<SectionDescriptor> = Vec::new();
        let mut chapter_starts = std::collections::BTreeSet::new();
        let mut source_blanks = std::collections::BTreeSet::new();

        for (idx, p) in pages.iter().enumerate() {
            let gpage = idx + 1;
            let sec_id = p.section_index.max(1);
            if p.starts_chapter {
                chapter_starts.insert(gpage);
            }
            if p.is_blank {
                source_blanks.insert(gpage);
            }

            if let Some(last) = sections.last_mut()
                && last.section_index == sec_id
            {
                last.page_count += 1;
            } else {
                sections.push(SectionDescriptor {
                    section_index: sec_id,
                    first_global_page: gpage,
                    page_count: 1,
                    starting_page_number: p.section_page.max(1),
                    number_style: SectionPageNumberStyle::Arabic,
                    title: None,
                    starts_chapter_recto: p.starts_chapter,
                });
            }
        }

        let mut map = DocumentPageMap::from_sections(sections);
        map.total_pages = pages.len();
        map.chapter_start_pages = chapter_starts;
        map.source_blank_pages = source_blanks;
        map.current_page = Some(1);
        map
    }

    /// Execute the full print-driver pipeline: select pages, impose into physical sheets,
    /// apply prepress marks / color management / watermarks, expand copies with collation,
    /// permute for the target printer tray, verify output stack order, and run preflight.
    pub fn plan_and_compose(
        &self,
        config: &PrintJobConfig,
        pages: &[LogicalPageInput],
    ) -> Result<PrintSheetPlan, PrintEngineError> {
        let doc_map = Self::build_document_page_map(pages);
        self.plan_and_compose_with_map(config, pages, &doc_map)
    }

    /// Execute the full print-driver pipeline using an explicit [`DocumentPageMap`] (preserving
    /// custom section titles, Roman/Korean numbering styles, or explicit cursor page).
    pub fn plan_and_compose_with_map(
        &self,
        config: &PrintJobConfig,
        pages: &[LogicalPageInput],
        doc_map: &DocumentPageMap,
    ) -> Result<PrintSheetPlan, PrintEngineError> {
        if pages.is_empty() {
            return Err(PrintEngineError::EmptyInputDocument);
        }
        if config.copies == 0 {
            return Err(PrintEngineError::InvalidCopyCount);
        }

        // 1. Evaluate page-range expression + recto blank-sheet insertion.
        let expr = if config.page_range.trim().is_empty() {
            "all"
        } else {
            config.page_range.as_str()
        };
        let selection = PageRangeSelector::select(expr, doc_map, &config.selection_policy)?;

        let mut diagnostics: Vec<PrintDiagnostic> = Vec::new();
        if !selection.inserted_blanks.is_empty() {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Info,
                code: PrintDiagnosticCode::BlankPagesInserted,
                sheet_index: None,
                message: format!(
                    "Inserted {} synthetic blank page(s) for recto/alignment policy ({:?}).",
                    selection.inserted_blanks.len(),
                    config.selection_policy.recto_policy
                ),
            });
        }

        // Build slot reference list mapping SelectedPageSlot -> Option<&LogicalPageInput>.
        let slot_refs: Vec<Option<&LogicalPageInput>> = selection
            .slots
            .iter()
            .map(|slot| slot.source_index().and_then(|idx| pages.get(idx)))
            .collect();

        // 2. Resolve base physical sheet orientation and dimensions.
        let effective_orientation = Self::resolve_effective_orientation(config, &slot_refs);
        let (sheet_w_px, sheet_h_px) = config.paper_stock.dimensions_px(effective_orientation);
        if !sheet_w_px.is_finite()
            || !sheet_h_px.is_finite()
            || sheet_w_px < 20.0
            || sheet_h_px < 20.0
        {
            return Err(PrintEngineError::InvalidSheetDimensions {
                message: format!(
                    "resolved sheet size {sheet_w_px:.1}×{sheet_h_px:.1} px is too small"
                ),
            });
        }

        // 3. Impose selected pages into a single canonical copy of physical sheets.
        let mut nup_area_report: Option<NUpAreaReport> = None;
        let mut spine_report: Option<SpineThicknessReport> = None;
        let mut poster_assembly_plans: Vec<PosterAssemblyPlan> = Vec::new();

        let (mut base_sheets, final_orientation) = match &config.imposition {
            ImpositionMode::Standard1Up => {
                let sheets = Self::compose_standard_1up(
                    config,
                    sheet_w_px,
                    sheet_h_px,
                    &slot_refs,
                    &mut diagnostics,
                );
                (sheets, effective_orientation)
            }
            ImpositionMode::NUp(nup_cfg) => {
                let engine = NUpImpositionEngine;
                let out = engine.impose(
                    nup_cfg,
                    sheet_w_px,
                    sheet_h_px,
                    &config.hardware_margins,
                    config.duplex,
                    &slot_refs,
                )?;
                nup_area_report = Some(out.area_report);
                diagnostics.extend(out.diagnostics);
                (out.sheets, out.effective_orientation)
            }
            ImpositionMode::Booklet(booklet_cfg) => {
                let engine = SignatureBookletEngine;
                let out = engine.impose(
                    booklet_cfg,
                    sheet_w_px,
                    sheet_h_px,
                    &config.hardware_margins,
                    config.duplex,
                    &slot_refs,
                )?;
                spine_report = Some(out.spine_report);
                diagnostics.extend(out.diagnostics);
                let orient = if out
                    .sheets
                    .first()
                    .is_some_and(|s| s.media_width_px > s.media_height_px)
                {
                    PaperOrientation::Landscape
                } else {
                    PaperOrientation::Portrait
                };
                (out.sheets, orient)
            }
            ImpositionMode::PosterTiling(poster_cfg) => {
                let logical_only: Vec<&LogicalPageInput> =
                    slot_refs.iter().filter_map(|&opt| opt).collect();
                if logical_only.is_empty() {
                    diagnostics.push(PrintDiagnostic {
                        severity: PrintDiagnosticSeverity::Warning,
                        code: PrintDiagnosticCode::EmptySelectionFallback,
                        sheet_index: None,
                        message: "Poster tiling received zero non-blank pages.".to_string(),
                    });
                    (Vec::new(), effective_orientation)
                } else {
                    let engine = PosterTilingEngine;
                    let outputs = engine.tile_pages(
                        poster_cfg,
                        sheet_w_px,
                        sheet_h_px,
                        &config.hardware_margins,
                        &logical_only,
                    )?;
                    let mut all_sheets = Vec::new();
                    for out in outputs {
                        if let Some(map_sheet) = out.assembly_sheet {
                            all_sheets.push(map_sheet);
                        }
                        all_sheets.extend(out.sheets);
                        poster_assembly_plans.push(out.assembly_plan);
                        diagnostics.extend(out.diagnostics);
                    }
                    // Renumber canonical sheet indices cleanly.
                    for (idx, sh) in all_sheets.iter_mut().enumerate() {
                        sh.sheet_index = idx;
                        sh.front.scene.page_index = idx;
                    }
                    if all_sheets.len() > 24 {
                        diagnostics.push(PrintDiagnostic {
                            severity: PrintDiagnosticSeverity::Info,
                            code: PrintDiagnosticCode::PosterLargeSheetCount,
                            sheet_index: None,
                            message: format!(
                                "Large poster mosaic spans {} physical sheet(s).",
                                all_sheets.len()
                            ),
                        });
                    }
                    (all_sheets, effective_orientation)
                }
            }
            ImpositionMode::StepAndRepeat(sr_cfg) => {
                let sheets = Self::compose_step_and_repeat(
                    config,
                    sr_cfg,
                    sheet_w_px,
                    sheet_h_px,
                    &slot_refs,
                    &mut diagnostics,
                )?;
                (sheets, effective_orientation)
            }
        };

        // 4. Apply sheet-level prepress marks, watermark stamp, color management, and ink coverage.
        let total_base = base_sheets.len();
        for sheet in &mut base_sheets {
            let slug_front = format!(
                "{} | {} | Sheet {}/{} [FRONT] | {:?}",
                config.job_name,
                config.paper_stock.display_name(),
                sheet.sheet_index + 1,
                total_base.max(1),
                config.duplex
            );
            let front_marks = apply_print_marks_to_scene(
                &mut sheet.front.scene,
                &config.print_marks,
                &sheet.pdf_boxes,
                &slug_front,
            );
            sheet.front.marks_emitted += front_marks;
            if let Some(ref wm) = config.watermark {
                emit_watermark_stamp(&mut sheet.front.scene, wm, SheetSide::Front);
            }
            apply_color_management_to_scene(&mut sheet.front.scene, config.color_mode);
            sheet.front.ink_coverage = estimate_scene_ink_coverage(&sheet.front.scene);

            if let Some(ref mut back) = sheet.back {
                let slug_back = format!(
                    "{} | {} | Sheet {}/{} [BACK] | {:?}",
                    config.job_name,
                    config.paper_stock.display_name(),
                    sheet.sheet_index + 1,
                    total_base.max(1),
                    config.duplex
                );
                let back_marks = apply_print_marks_to_scene(
                    &mut back.scene,
                    &config.print_marks,
                    &sheet.pdf_boxes,
                    &slug_back,
                );
                back.marks_emitted += back_marks;
                if let Some(ref wm) = config.watermark {
                    emit_watermark_stamp(&mut back.scene, wm, SheetSide::Back);
                }
                apply_color_management_to_scene(&mut back.scene, config.color_mode);
                back.ink_coverage = estimate_scene_ink_coverage(&back.scene);
            }
        }

        // 5. Expand multi-copy collation (`Collated`, `Uncollated`, `ReverseCollated`, `SetSeparator`).
        let unique_sheets_per_copy = base_sheets.len();
        let expanded_sheets = Self::expand_copies_with_collation(
            base_sheets,
            config.copies,
            config.collation,
            config.print_marks.bleed_mm,
            &config.hardware_margins,
        );

        // 6. Plan deterministic tray delivery order & verify stack physics.
        let sheet_specs: Vec<PhysicalSheetSpec> = expanded_sheets
            .iter()
            .map(|sh| PhysicalSheetSpec {
                sheet_index: sh.sheet_index,
                copy_index: sh.copy_index,
                front_pages: sh.front.placements.iter().map(|p| p.logical_page).collect(),
                back_pages: sh
                    .back
                    .as_ref()
                    .map(|b| b.placements.iter().map(|p| p.logical_page).collect())
                    .unwrap_or_default(),
                is_separator: sh.is_separator_sheet,
            })
            .collect();

        let short_edge_tumble = config.duplex == DuplexMode::DuplexShortEdge;
        let tray_plan = if config.manual_duplex && config.duplex.is_duplex() {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Info,
                code: PrintDiagnosticCode::ManualDuplexRequired,
                sheet_index: None,
                message: "Two-pass manual duplex feed plan generated.".to_string(),
            });
            TrayOrderPlanner::plan_manual_duplex(&sheet_specs, config.tray_order, short_edge_tumble)
        } else {
            TrayOrderPlanner::plan_single_pass(&sheet_specs, config.tray_order, short_edge_tumble)
        };
        let stack_verification = TrayOrderPlanner::verify_stack(&tray_plan);

        // 7. Run full preflight & cost estimator.
        let preflight = Self::run_preflight(config, pages, &expanded_sheets, &mut diagnostics);
        let cost_estimate = self.estimate_cost(config, &expanded_sheets);

        let total_impressions = expanded_sheets
            .iter()
            .map(|s| if s.back.is_some() { 2 } else { 1 })
            .sum();

        let summary = PrintJobSummary {
            job_name: config.job_name.clone(),
            paper_stock_name: config.paper_stock.display_name().to_string(),
            effective_orientation: final_orientation,
            source_page_count: pages.len(),
            selected_logical_pages: selection.logical_page_count(),
            inserted_blank_pages: selection.inserted_blank_count(),
            unique_sheets_per_copy,
            copies: config.copies,
            total_physical_sheets: expanded_sheets.len(),
            total_impressions,
            duplex_mode: config.duplex,
            collation_mode: config.collation,
        };

        Ok(PrintSheetPlan {
            summary,
            selection,
            sheets: expanded_sheets,
            tray_plan,
            stack_verification,
            preflight,
            cost_estimate,
            diagnostics,
            nup_area_report,
            spine_report,
            poster_assembly_plans,
        })
    }

    fn resolve_effective_orientation(
        config: &PrintJobConfig,
        slots: &[Option<&LogicalPageInput>],
    ) -> PaperOrientation {
        match config.orientation {
            PaperOrientation::Portrait => PaperOrientation::Portrait,
            PaperOrientation::Landscape => PaperOrientation::Landscape,
            PaperOrientation::AutoBestFit => {
                // Majority vote across selected logical pages.
                let mut landscape_votes = 0usize;
                let mut portrait_votes = 0usize;
                for p in slots.iter().flatten() {
                    if p.width_px > p.height_px {
                        landscape_votes += 1;
                    } else {
                        portrait_votes += 1;
                    }
                }
                if landscape_votes > portrait_votes {
                    PaperOrientation::Landscape
                } else {
                    PaperOrientation::Portrait
                }
            }
        }
    }

    fn compose_standard_1up(
        config: &PrintJobConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        slots: &[Option<&LogicalPageInput>],
        diagnostics: &mut Vec<PrintDiagnostic>,
    ) -> Vec<PhysicalSheet> {
        let mut sheets = Vec::new();
        let pdf_boxes = config.hardware_margins.compute_pdf_boxes(
            sheet_w_px,
            sheet_h_px,
            config.print_marks.bleed_mm,
        );

        let build_side = |sheet_idx: usize,
                          side: SheetSide,
                          slot: Option<&LogicalPageInput>,
                          diags: &mut Vec<PrintDiagnostic>|
         -> PhysicalSheetSide {
            let mut scene = init_sheet_scene(sheet_idx, sheet_w_px, sheet_h_px);
            let printable = config
                .hardware_margins
                .printable_rect_px(sheet_w_px, sheet_h_px, side);
            let mut placements = Vec::new();

            if let Some(page) = slot {
                let src_w = page.width_px.max(1.0);
                let src_h = page.height_px.max(1.0);
                let fit_scale = (printable.width / src_w).min(printable.height / src_h);
                let scale = match config.scaling {
                    PageScalingPolicy::ActualSize => 1.0,
                    PageScalingPolicy::ShrinkToPrintableArea => fit_scale.min(1.0),
                    PageScalingPolicy::FitToPrintableArea => fit_scale,
                    PageScalingPolicy::CustomPercent { percent } => {
                        if percent.is_finite() {
                            (percent / 100.0).clamp(0.05, 10.0)
                        } else {
                            1.0
                        }
                    }
                };

                let dest_w = src_w * scale;
                let dest_h = src_h * scale;
                let dest_x = printable.x + (printable.width - dest_w) * 0.5;
                let dest_y = printable.y + (printable.height - dest_h) * 0.5;

                if dest_w > printable.width + 0.5 || dest_h > printable.height + 0.5 {
                    diags.push(PrintDiagnostic {
                        severity: PrintDiagnosticSeverity::Warning,
                        code: PrintDiagnosticCode::MarginClippingRisk,
                        sheet_index: Some(sheet_idx),
                        message: format!(
                            "Page {} ({:.1}×{:.1} px scaled) exceeds printable area ({:.1}×{:.1} px) and will be clipped.",
                            page.global_page, dest_w, dest_h, printable.width, printable.height
                        ),
                    });
                }

                let transform = Transform2D::translate(dest_x, dest_y)
                    .compose(&Transform2D::scale(scale, scale));
                let dest_rect = make_rect(dest_x, dest_y, dest_w, dest_h);
                let slot_id = format!("sheet-{sheet_idx}-{:?}-p{}", side, page.global_page);
                let slot_label = format!("Page {}", page.effective_label());

                wrap_source_scene_in_slot(
                    &mut scene,
                    &page.scene,
                    transform,
                    printable,
                    &slot_id,
                    &slot_label,
                );

                placements.push(PlacedPageTransform {
                    logical_page: Some(page.global_page),
                    source_index: Some(page.global_page.saturating_sub(1)),
                    source_rect_px: make_rect(0.0, 0.0, src_w, src_h),
                    dest_rect_px: dest_rect,
                    clip_rect_px: printable,
                    transform,
                    rotation_deg: 0.0,
                    scale_x: scale,
                    scale_y: scale,
                    creep_shift_px: 0.0,
                    grid_col: 0,
                    grid_row: 0,
                    is_blank_filler: false,
                    slot_label,
                });
            } else {
                placements.push(PlacedPageTransform {
                    logical_page: None,
                    source_index: None,
                    source_rect_px: make_rect(0.0, 0.0, 0.0, 0.0),
                    dest_rect_px: printable,
                    clip_rect_px: printable,
                    transform: Transform2D::identity(),
                    rotation_deg: 0.0,
                    scale_x: 1.0,
                    scale_y: 1.0,
                    creep_shift_px: 0.0,
                    grid_col: 0,
                    grid_row: 0,
                    is_blank_filler: true,
                    slot_label: "Blank".to_string(),
                });
            }

            let mut flipped = false;
            if side == SheetSide::Back
                && compute_duplex_back_flip(sheet_w_px, sheet_h_px, config.duplex).is_some()
            {
                apply_sheet_180_flip_to_scene(&mut scene);
                flipped = true;
            }

            PhysicalSheetSide {
                side,
                placements,
                scene,
                marks_emitted: 0,
                ink_coverage: InkCoverageReport::default(),
                duplex_180_flipped: flipped,
            }
        };

        if config.duplex.is_duplex() {
            let (pairs, rem) = slots.as_chunks::<2>();
            for (sheet_idx, pair) in pairs.iter().enumerate() {
                let front = build_side(sheet_idx, SheetSide::Front, pair[0], diagnostics);
                let back = build_side(sheet_idx, SheetSide::Back, pair[1], diagnostics);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: sheet_w_px,
                    media_height_px: sheet_h_px,
                    front,
                    back: Some(back),
                    pdf_boxes,
                });
            }
            if let Some(&last_slot) = rem.first() {
                let sheet_idx = pairs.len();
                let front = build_side(sheet_idx, SheetSide::Front, last_slot, diagnostics);
                let back = build_side(sheet_idx, SheetSide::Back, None, diagnostics);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: sheet_w_px,
                    media_height_px: sheet_h_px,
                    front,
                    back: Some(back),
                    pdf_boxes,
                });
            }
        } else {
            for (sheet_idx, &slot) in slots.iter().enumerate() {
                let front = build_side(sheet_idx, SheetSide::Front, slot, diagnostics);
                sheets.push(PhysicalSheet {
                    sheet_index: sheet_idx,
                    copy_index: 0,
                    signature_index: None,
                    is_separator_sheet: false,
                    media_width_px: sheet_w_px,
                    media_height_px: sheet_h_px,
                    front,
                    back: None,
                    pdf_boxes,
                });
            }
        }

        sheets
    }

    fn compose_step_and_repeat(
        config: &PrintJobConfig,
        sr: &StepRepeatConfig,
        sheet_w_px: f64,
        sheet_h_px: f64,
        slots: &[Option<&LogicalPageInput>],
        diagnostics: &mut Vec<PrintDiagnostic>,
    ) -> Result<Vec<PhysicalSheet>, PrintEngineError> {
        let printable =
            config
                .hardware_margins
                .printable_rect_px(sheet_w_px, sheet_h_px, SheetSide::Front);
        let pdf_boxes = config.hardware_margins.compute_pdf_boxes(
            sheet_w_px,
            sheet_h_px,
            config.print_marks.bleed_mm,
        );
        let gap_x = mm_to_px(sr.gap_x_mm.max(0.0));
        let gap_y = mm_to_px(sr.gap_y_mm.max(0.0));
        let mut sheets = Vec::new();

        for (sheet_idx, slot) in slots.iter().enumerate() {
            let Some(page) = slot else {
                continue;
            };
            let src_w = page.width_px.max(1.0);
            let src_h = page.height_px.max(1.0);

            // Auto-pack count in normal vs 90-degree rotated orientation.
            let calc_fit = |item_w: f64, item_h: f64| -> (usize, usize) {
                let max_c =
                    (((printable.width + gap_x) / (item_w + gap_x)).floor() as usize).max(1);
                let max_r =
                    (((printable.height + gap_y) / (item_h + gap_y)).floor() as usize).max(1);
                let c = if sr.cols == 0 { max_c } else { sr.cols };
                let r = if sr.rows == 0 { max_r } else { sr.rows };
                (c, r)
            };

            let (c_norm, r_norm) = calc_fit(src_w, src_h);
            let (c_rot, r_rot) = calc_fit(src_h, src_w);
            let rotate_90 = sr.auto_rotate_for_max_yield
                && sr.cols == 0
                && sr.rows == 0
                && (c_rot * r_rot) > (c_norm * r_norm);

            let (cols, rows, cell_w, cell_h) = if rotate_90 {
                (c_rot, r_rot, src_h, src_w)
            } else {
                (c_norm, r_norm, src_w, src_h)
            };

            let total_w = (cols as f64) * cell_w + (cols.saturating_sub(1) as f64) * gap_x;
            let total_h = (rows as f64) * cell_h + (rows.saturating_sub(1) as f64) * gap_y;

            let scale = if total_w > printable.width || total_h > printable.height {
                let s = (printable.width / total_w).min(printable.height / total_h);
                diagnostics.push(PrintDiagnostic {
                    severity: PrintDiagnosticSeverity::Warning,
                    code: PrintDiagnosticCode::ExcessiveDownscale,
                    sheet_index: Some(sheet_idx),
                    message: format!(
                        "Step-and-repeat {cols}×{rows} grid scaled by {:.1}% to fit printable sheet.",
                        s * 100.0
                    ),
                });
                s
            } else {
                1.0
            };

            let eff_cw = cell_w * scale;
            let eff_ch = cell_h * scale;
            let eff_gx = gap_x * scale;
            let eff_gy = gap_y * scale;
            let grid_w = (cols as f64) * eff_cw + (cols.saturating_sub(1) as f64) * eff_gx;
            let grid_h = (rows as f64) * eff_ch + (rows.saturating_sub(1) as f64) * eff_gy;
            let start_x = if sr.center_on_sheet {
                printable.x + (printable.width - grid_w) * 0.5
            } else {
                printable.x
            };
            let start_y = if sr.center_on_sheet {
                printable.y + (printable.height - grid_h) * 0.5
            } else {
                printable.y
            };

            let mut scene = init_sheet_scene(sheet_idx, sheet_w_px, sheet_h_px);
            let mut placements = Vec::with_capacity(cols * rows);
            let mut cut_cmds = Vec::new();

            for r in 0..rows {
                for c in 0..cols {
                    let x = start_x + (c as f64) * (eff_cw + eff_gx);
                    let y = start_y + (r as f64) * (eff_ch + eff_gy);
                    let dest_rect = make_rect(x, y, eff_cw, eff_ch);
                    let transform = if rotate_90 {
                        // Rotate +90° clockwise: (0..src_w, 0..src_h) -> (0..src_h, 0..src_w)
                        // x' = -y + src_h, y' = x
                        Transform2D::translate(x, y)
                            .compose(&Transform2D::scale(scale, scale))
                            .compose(&Transform2D {
                                a: 0.0,
                                b: 1.0,
                                c: -1.0,
                                d: 0.0,
                                e: src_h,
                                f: 0.0,
                            })
                    } else {
                        Transform2D::translate(x, y).compose(&Transform2D::scale(scale, scale))
                    };
                    let slot_id = format!("sr-{sheet_idx}-r{r}-c{c}");
                    let slot_label = format!("Repeat ({},{}) p.{}", r + 1, c + 1, page.global_page);
                    wrap_source_scene_in_slot(
                        &mut scene,
                        &page.scene,
                        transform,
                        dest_rect,
                        &slot_id,
                        &slot_label,
                    );
                    if sr.emit_cut_marks {
                        emit_crop_marks(
                            &mut cut_cmds,
                            dest_rect,
                            mm_to_px(2.5),
                            mm_to_px(0.5),
                            0.35,
                            PaintColor::rgb(60, 60, 60),
                        );
                    }
                    placements.push(PlacedPageTransform {
                        logical_page: Some(page.global_page),
                        source_index: Some(page.global_page.saturating_sub(1)),
                        source_rect_px: make_rect(0.0, 0.0, src_w, src_h),
                        dest_rect_px: dest_rect,
                        clip_rect_px: dest_rect,
                        transform,
                        rotation_deg: if rotate_90 { 90.0 } else { 0.0 },
                        scale_x: scale,
                        scale_y: scale,
                        creep_shift_px: 0.0,
                        grid_col: c,
                        grid_row: r,
                        is_blank_filler: false,
                        slot_label,
                    });
                }
            }

            let marks_emitted = cut_cmds.len();
            if !cut_cmds.is_empty() {
                scene.push_node(PaintPlane::PageForeground, LayerNode::leaf(cut_cmds));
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

    fn expand_copies_with_collation(
        base_sheets: Vec<PhysicalSheet>,
        copies: usize,
        collation: CollationMode,
        bleed_mm: f64,
        margins: &HardwareMargins,
    ) -> Vec<PhysicalSheet> {
        if base_sheets.is_empty() {
            return Vec::new();
        }
        let n = copies.max(1);
        let mut out = Vec::with_capacity(base_sheets.len() * n + n);

        match collation {
            CollationMode::Collated => {
                for copy_idx in 0..n {
                    for base in &base_sheets {
                        let mut cloned = base.clone();
                        cloned.copy_index = copy_idx;
                        out.push(cloned);
                    }
                }
            }
            CollationMode::ReverseCollated => {
                for copy_idx in 0..n {
                    for base in base_sheets.iter().rev() {
                        let mut cloned = base.clone();
                        cloned.copy_index = copy_idx;
                        out.push(cloned);
                    }
                }
            }
            CollationMode::Uncollated => {
                for base in &base_sheets {
                    for copy_idx in 0..n {
                        let mut cloned = base.clone();
                        cloned.copy_index = copy_idx;
                        out.push(cloned);
                    }
                }
            }
            CollationMode::SetSeparator => {
                let sample_w = base_sheets[0].media_width_px;
                let sample_h = base_sheets[0].media_height_px;
                let sep_boxes = margins.compute_pdf_boxes(sample_w, sample_h, bleed_mm);
                for copy_idx in 0..n {
                    for base in &base_sheets {
                        let mut cloned = base.clone();
                        cloned.copy_index = copy_idx;
                        out.push(cloned);
                    }
                    if copy_idx + 1 < n {
                        let mut sep_scene = init_sheet_scene(out.len(), sample_w, sample_h);
                        sep_scene.push_command(
                            PaintPlane::PageForeground,
                            make_label_command(
                                sample_w * 0.35,
                                sample_h * 0.5,
                                format!("--- Copy {} / {} Separator ---", copy_idx + 1, n),
                                12.0,
                                PaintColor::rgb(130, 130, 130),
                                false,
                            ),
                        );
                        out.push(PhysicalSheet {
                            sheet_index: out.len(),
                            copy_index: copy_idx,
                            signature_index: None,
                            is_separator_sheet: true,
                            media_width_px: sample_w,
                            media_height_px: sample_h,
                            front: PhysicalSheetSide {
                                side: SheetSide::Front,
                                placements: Vec::new(),
                                scene: sep_scene,
                                marks_emitted: 1,
                                ink_coverage: InkCoverageReport::default(),
                                duplex_180_flipped: false,
                            },
                            back: None,
                            pdf_boxes: sep_boxes,
                        });
                    }
                }
            }
        }

        // Reassign canonical sequential sheet indices.
        for (idx, sh) in out.iter_mut().enumerate() {
            sh.sheet_index = idx;
            sh.front.scene.page_index = idx;
            if let Some(ref mut b) = sh.back {
                b.scene.page_index = idx;
            }
        }
        out
    }

    fn run_preflight(
        config: &PrintJobConfig,
        pages: &[LogicalPageInput],
        sheets: &[PhysicalSheet],
        diagnostics: &mut Vec<PrintDiagnostic>,
    ) -> PreflightReport {
        let mut min_scale = f64::INFINITY;
        let mut max_scale = 0.0_f64;
        let mut max_ink = 0.0_f64;
        let mut all_valid = true;

        // Check mixed source orientations / dimensions.
        let mut mixed_sizes = false;
        if let Some(first) = pages.first() {
            for p in &pages[1..] {
                if (p.width_px - first.width_px).abs() > 2.0
                    || (p.height_px - first.height_px).abs() > 2.0
                {
                    mixed_sizes = true;
                    break;
                }
            }
        }
        if mixed_sizes {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Info,
                code: PrintDiagnosticCode::MixedSourceOrientations,
                sheet_index: None,
                message: "Source document contains mixed page sizes or orientations.".to_string(),
            });
        }

        // Bleed vs hardware margin check.
        let min_hw_margin = config
            .hardware_margins
            .left_mm
            .min(config.hardware_margins.right_mm)
            .min(config.hardware_margins.top_mm)
            .min(config.hardware_margins.bottom_mm);
        if config.print_marks.crop_marks && config.print_marks.bleed_mm > min_hw_margin + 0.01 {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Warning,
                code: PrintDiagnosticCode::BleedExceedsHardwareMargin,
                sheet_index: None,
                message: format!(
                    "Bleed ({:.1}mm) exceeds minimum hardware margin ({:.1}mm); crop marks may clip.",
                    config.print_marks.bleed_mm, min_hw_margin
                ),
            });
        }

        for sh in sheets {
            if !sh.validate_scenes() {
                all_valid = false;
                diagnostics.push(PrintDiagnostic {
                    severity: PrintDiagnosticSeverity::Error,
                    code: PrintDiagnosticCode::SceneValidationIssue,
                    sheet_index: Some(sh.sheet_index),
                    message: format!(
                        "Sheet {} failed Paint IR scene validation.",
                        sh.sheet_index + 1
                    ),
                });
            }

            let mut inspect_side = |side: &PhysicalSheetSide| {
                max_ink = max_ink.max(side.ink_coverage.total_coverage_ratio);
                if side.ink_coverage.peak_til_percent > 300.0 {
                    diagnostics.push(PrintDiagnostic {
                        severity: PrintDiagnosticSeverity::Warning,
                        code: PrintDiagnosticCode::HighInkCoverageTil,
                        sheet_index: Some(sh.sheet_index),
                        message: format!(
                            "Sheet {} ({:?}) peak Total Ink Limit {:.0}% exceeds 300% press limit.",
                            sh.sheet_index + 1,
                            side.side,
                            side.ink_coverage.peak_til_percent
                        ),
                    });
                }
                for p in &side.placements {
                    if !p.is_blank_filler {
                        let s = p.scale_x.min(p.scale_y);
                        let s_hi = p.scale_x.max(p.scale_y);
                        min_scale = min_scale.min(s);
                        max_scale = max_scale.max(s_hi);
                    }
                }
            };
            inspect_side(&sh.front);
            if let Some(ref b) = sh.back {
                inspect_side(b);
            }
        }

        if !min_scale.is_finite() {
            min_scale = 1.0;
            max_scale = 1.0;
        }

        if min_scale < 0.25 {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Warning,
                code: PrintDiagnosticCode::ExcessiveDownscale,
                sheet_index: None,
                message: format!(
                    "Minimum logical page scale {:.1}% may render body text illegible.",
                    min_scale * 100.0
                ),
            });
        }
        if max_scale > 4.0 && !matches!(config.imposition, ImpositionMode::PosterTiling(_)) {
            diagnostics.push(PrintDiagnostic {
                severity: PrintDiagnosticSeverity::Warning,
                code: PrintDiagnosticCode::ExcessiveUpscale,
                sheet_index: None,
                message: format!(
                    "Maximum scale {:.1}% may cause raster image pixelation at {} DPI.",
                    max_scale * 100.0,
                    config.target_dpi
                ),
            });
        }

        let warning_count = diagnostics
            .iter()
            .filter(|d| d.severity == PrintDiagnosticSeverity::Warning)
            .count();
        let error_count = diagnostics
            .iter()
            .filter(|d| d.severity == PrintDiagnosticSeverity::Error)
            .count();

        let stack_height_mm = config.paper_thickness.stack_height_mm(sheets.len());
        let weight_g = config
            .paper_thickness
            .sheet_weight_grams(config.paper_stock)
            * (sheets.len() as f64);

        PreflightReport {
            passed: error_count == 0 && all_valid,
            warning_count,
            error_count,
            all_scenes_valid: all_valid,
            min_scale_factor: min_scale,
            max_scale_factor: max_scale,
            max_ink_coverage_ratio: max_ink,
            mixed_source_sizes: mixed_sizes,
            estimated_stack_height_mm: stack_height_mm,
            estimated_total_weight_grams: weight_g,
        }
    }

    fn estimate_cost(
        &self,
        config: &PrintJobConfig,
        sheets: &[PhysicalSheet],
    ) -> PrintCostEstimate {
        let physical_sheets = sheets.len();
        let mut total_impressions = 0usize;
        let mut toner_cost = 0.0_f64;

        let is_mono = matches!(
            config.color_mode,
            ColorManagementMode::GrayscaleLuminance | ColorManagementMode::MonochromeHighContrast
        );

        let side_cost = |cov: InkCoverageReport| -> f64 {
            let effective_cov = cov.total_coverage_ratio.max(0.02);
            if is_mono {
                self.cost_model.mono_impression_cost_at_5pct * (effective_cov / 0.05)
            } else {
                let cmyk_sum =
                    (cov.cyan_ratio + cov.magenta_ratio + cov.yellow_ratio + cov.black_ratio)
                        .max(0.04);
                self.cost_model.color_impression_cost_at_20pct * (cmyk_sum / 0.20)
            }
        };

        for sh in sheets {
            total_impressions += 1;
            toner_cost += side_cost(sh.front.ink_coverage);
            if let Some(ref b) = sh.back {
                total_impressions += 1;
                toner_cost += side_cost(b.ink_coverage);
            }
        }

        if config.color_mode == ColorManagementMode::InkSaverDraft {
            toner_cost *= 0.72;
        }

        let media_cost = (physical_sheets as f64) * self.cost_model.paper_cost_per_sheet;
        let finishing_cost = (config.copies as f64) * self.cost_model.binding_cost_per_copy;
        let total_cost = media_cost + toner_cost + finishing_cost;
        let paper_weight_grams = config
            .paper_thickness
            .sheet_weight_grams(config.paper_stock)
            * (physical_sheets as f64);

        PrintCostEstimate {
            physical_sheets,
            total_impressions,
            media_cost,
            toner_ink_cost: toner_cost,
            finishing_cost,
            total_cost,
            paper_weight_grams,
        }
    }
}

/// Physical paper cassette/tray installed on a printer device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaTray {
    pub tray_id: String,
    pub display_name: String,
    pub loaded_stock: PaperStock,
    pub substrate: PaperSubstrate,
    pub remaining_sheets: usize,
    pub supports_duplex: bool,
    pub feed_direction: FeedDirection,
}

/// Hardware profile describing a physical printer's installed trays, duplexer, and color capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterProfile {
    pub printer_name: String,
    pub hardware_margins: HardwareMargins,
    pub tray_output_order: TrayOutputOrder,
    pub supports_auto_duplex: bool,
    pub supports_color: bool,
    pub max_dpi: u32,
    pub trays: Vec<MediaTray>,
}

impl PrinterProfile {
    /// Standard Korean/Enterprise office multifunction laser printer (A4 + A3 + B5 trays, auto-duplex).
    pub fn enterprise_office_mfp(name: impl Into<String>) -> Self {
        Self {
            printer_name: name.into(),
            hardware_margins: HardwareMargins::standard_laser(),
            tray_output_order: TrayOutputOrder::FaceDownStandard,
            supports_auto_duplex: true,
            supports_color: true,
            max_dpi: 1200,
            trays: vec![
                MediaTray {
                    tray_id: "tray-1".to_string(),
                    display_name: "Cassette 1 (A4)".to_string(),
                    loaded_stock: PaperStock::IsoA4,
                    substrate: PaperSubstrate::OfficeBond80,
                    remaining_sheets: 500,
                    supports_duplex: true,
                    feed_direction: FeedDirection::LongEdgeFirst,
                },
                MediaTray {
                    tray_id: "tray-2".to_string(),
                    display_name: "Cassette 2 (JIS B5)".to_string(),
                    loaded_stock: PaperStock::JisB5,
                    substrate: PaperSubstrate::UncoatedOffset100,
                    remaining_sheets: 250,
                    supports_duplex: true,
                    feed_direction: FeedDirection::ShortEdgeFirst,
                },
                MediaTray {
                    tray_id: "tray-3".to_string(),
                    display_name: "Cassette 3 (A3)".to_string(),
                    loaded_stock: PaperStock::IsoA3,
                    substrate: PaperSubstrate::OfficeBond80,
                    remaining_sheets: 250,
                    supports_duplex: true,
                    feed_direction: FeedDirection::ShortEdgeFirst,
                },
                MediaTray {
                    tray_id: "bypass".to_string(),
                    display_name: "Multipurpose Bypass".to_string(),
                    loaded_stock: PaperStock::KoreanSingukPan,
                    substrate: PaperSubstrate::CoverCardstock250,
                    remaining_sheets: 50,
                    supports_duplex: false,
                    feed_direction: FeedDirection::ShortEdgeFirst,
                },
            ],
        }
    }

    /// Automatically pick the best-matching media tray for `config` and required sheet count.
    pub fn select_best_tray(
        &self,
        config: &PrintJobConfig,
        required_sheets: usize,
    ) -> Option<TraySelectionMatch> {
        let target_mm = config.paper_stock.dimensions_mm();
        let mut best: Option<(i32, &MediaTray, bool)> = None;

        for tray in &self.trays {
            let tray_mm = tray.loaded_stock.dimensions_mm();
            let exact_match = (tray_mm.width_mm - target_mm.width_mm).abs() <= 1.5
                && (tray_mm.height_mm - target_mm.height_mm).abs() <= 1.5;
            let fits_larger = tray_mm.width_mm + 0.5 >= target_mm.width_mm
                && tray_mm.height_mm + 0.5 >= target_mm.height_mm;

            if !exact_match && !fits_larger {
                continue;
            }

            let mut score = 0i32;
            if exact_match {
                score += 1000;
            } else {
                // Penalize excess wasted area when falling back to larger stock.
                let excess =
                    ((tray_mm.area_sq_meters() - target_mm.area_sq_meters()) * 1000.0) as i32;
                score += (500 - excess).max(10);
            }
            if tray.remaining_sheets >= required_sheets {
                score += 300;
            } else if tray.remaining_sheets > 0 {
                score += 50;
            }
            if config.duplex.is_duplex() && tray.supports_duplex {
                score += 200;
            }
            if tray.substrate == config.paper_thickness.substrate {
                score += 80;
            }

            if best.is_none_or(|(best_s, _, _)| score > best_s) {
                best = Some((score, tray, exact_match));
            }
        }

        best.map(|(score, tray, exact_match)| TraySelectionMatch {
            tray_id: tray.tray_id.clone(),
            tray_name: tray.display_name.clone(),
            exact_stock_match: exact_match,
            has_sufficient_paper: tray.remaining_sheets >= required_sheets,
            requires_manual_duplex_fallback: config.duplex.is_duplex()
                && (!self.supports_auto_duplex || !tray.supports_duplex),
            match_score: score,
        })
    }
}

/// Result of matching a [`PrintJobConfig`] against a [`PrinterProfile`]'s installed trays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraySelectionMatch {
    pub tray_id: String,
    pub tray_name: String,
    pub exact_stock_match: bool,
    pub has_sufficient_paper: bool,
    pub requires_manual_duplex_fallback: bool,
    pub match_score: i32,
}

/// Priority tier for multi-job print spooler scheduling.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum SpoolJobPriority {
    Urgent = 0,
    High = 1,
    #[default]
    Normal = 2,
    BatchBackground = 3,
}

/// One scheduled print job entry inside [`PrintSpoolQueue`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedPrintJob {
    pub job_id: u64,
    pub priority: SpoolJobPriority,
    pub stock_key: String,
    pub physical_sheets: usize,
    pub total_impressions: usize,
    pub estimated_cost: f64,
    pub plan_summary: PrintJobSummary,
}

/// Batch of spooled jobs grouped onto the same paper stock to minimize media-tray swaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpoolBatchGroup {
    pub stock_key: String,
    pub job_ids: Vec<u64>,
    pub total_sheets: usize,
    pub total_impressions: usize,
    pub total_cost: f64,
}

/// Multi-job deterministic print spooler managing job prioritization, media-stock batching,
/// and cumulative paper/cost budgets.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintSpoolQueue {
    next_job_id: u64,
    jobs: Vec<QueuedPrintJob>,
}

impl PrintSpoolQueue {
    pub fn new() -> Self {
        Self {
            next_job_id: 1,
            jobs: Vec::new(),
        }
    }

    pub fn enqueue(&mut self, priority: SpoolJobPriority, plan: &PrintSheetPlan) -> u64 {
        let id = self.next_job_id;
        self.next_job_id += 1;
        self.jobs.push(QueuedPrintJob {
            job_id: id,
            priority,
            stock_key: plan.summary.paper_stock_name.clone(),
            physical_sheets: plan.summary.total_physical_sheets,
            total_impressions: plan.summary.total_impressions,
            estimated_cost: plan.cost_estimate.total_cost,
            plan_summary: plan.summary.clone(),
        });
        id
    }

    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Return jobs ordered by `(priority, job_id)` (stable deterministic FIFO per tier).
    pub fn prioritized_schedule(&self) -> Vec<&QueuedPrintJob> {
        let mut refs: Vec<&QueuedPrintJob> = self.jobs.iter().collect();
        refs.sort_by_key(|j| (j.priority, j.job_id));
        refs
    }

    /// Group spooled jobs by paper stock so commercial presses avoid unnecessary tray reloads.
    pub fn group_by_paper_stock(&self) -> Vec<SpoolBatchGroup> {
        let mut by_stock: BTreeMap<String, Vec<&QueuedPrintJob>> = BTreeMap::new();
        for job in self.prioritized_schedule() {
            by_stock.entry(job.stock_key.clone()).or_default().push(job);
        }
        by_stock
            .into_iter()
            .map(|(stock_key, items)| {
                let job_ids = items.iter().map(|j| j.job_id).collect();
                let total_sheets = items.iter().map(|j| j.physical_sheets).sum();
                let total_impressions = items.iter().map(|j| j.total_impressions).sum();
                let total_cost = items.iter().map(|j| j.estimated_cost).sum();
                SpoolBatchGroup {
                    stock_key,
                    job_ids,
                    total_sheets,
                    total_impressions,
                    total_cost,
                }
            })
            .collect()
    }

    pub fn total_queued_sheets(&self) -> usize {
        self.jobs.iter().map(|j| j.physical_sheets).sum()
    }

    pub fn total_queued_cost(&self) -> f64 {
        self.jobs.iter().map(|j| j.estimated_cost).sum()
    }
}

//! Table Style & Conditional Banding Cascade with 10 Institutional Presets.
//!
//! Implements the full OOXML / Hancom conditional table formatting cascade:
//! 1. `WholeTable` (base layer)
//! 2. `OddColBanding` / `EvenColBanding` (vertical stripe bands of width `1..N`)
//! 3. `OddRowBanding` / `EvenRowBanding` (horizontal stripe bands of height `1..N`)
//! 4. `FirstCol` / `LastCol`
//! 5. `FirstRow` / `LastRow`
//! 6. Corner cells: `TopLeft`, `TopRight`, `BottomLeft`, `BottomRight`
//! 7. Direct cell-level overrides (optional explicit cell `RichBorderFill` / text overrides)
//!
//! Includes 10 built-in Hancom / Office institutional presets tailored for Korean
//! government documents, parliamentary budget sheets, academic papers, financial
//! ledgers, legal contracts, clinical charts, and engineering specification matrices.

use crate::model::fills::{BorderLineStyle, FillBrush, RichBorderEdge, RichBorderFill, SolidFill};
use crate::renderer::table_layout::grid::{GridCellEntry, TableGrid};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

/// Canonical conditional formatting regions of a table style in ascending cascade priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum TableStyleRegion {
    WholeTable = 0,
    OddColBanding = 1,
    EvenColBanding = 2,
    OddRowBanding = 3,
    EvenRowBanding = 4,
    FirstCol = 5,
    LastCol = 6,
    FirstRow = 7,
    LastRow = 8,
    TopLeftCorner = 9,
    TopRightCorner = 10,
    BottomLeftCorner = 11,
    BottomRightCorner = 12,
}

impl TableStyleRegion {
    /// Total number of conditional regions in the cascade.
    pub const COUNT: usize = 13;

    /// Canonical ascending cascade order from lowest priority (`WholeTable`) to
    /// highest priority (corner cells).
    pub const CASCADE_ORDER: [Self; Self::COUNT] = [
        Self::WholeTable,
        Self::OddColBanding,
        Self::EvenColBanding,
        Self::OddRowBanding,
        Self::EvenRowBanding,
        Self::FirstCol,
        Self::LastCol,
        Self::FirstRow,
        Self::LastRow,
        Self::TopLeftCorner,
        Self::TopRightCorner,
        Self::BottomLeftCorner,
        Self::BottomRightCorner,
    ];

    /// Deterministic cascade rank (`0..=12`, higher overrides lower).
    pub const fn priority_rank(self) -> u8 {
        self as u8
    }

    /// Array index matching `CASCADE_ORDER`.
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Active conditional look toggles and band sizes (`1..N`) applied to a table instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableStyleLook {
    pub first_row: bool,
    pub last_row: bool,
    pub first_col: bool,
    pub last_col: bool,
    pub row_banding: bool,
    pub col_banding: bool,
    /// Number of rows per alternating horizontal band (`>= 1`).
    pub row_band_size: usize,
    /// Number of columns per alternating vertical band (`>= 1`).
    pub col_band_size: usize,
}

impl Default for TableStyleLook {
    fn default() -> Self {
        Self {
            first_row: true,
            last_row: false,
            first_col: false,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        }
    }
}

impl TableStyleLook {
    pub const fn with_band_sizes(mut self, row_band_size: usize, col_band_size: usize) -> Self {
        self.row_band_size = if row_band_size == 0 { 1 } else { row_band_size };
        self.col_band_size = if col_band_size == 0 { 1 } else { col_band_size };
        self
    }

    pub const fn effective_row_band_size(&self) -> usize {
        if self.row_band_size == 0 {
            1
        } else {
            self.row_band_size
        }
    }

    pub const fn effective_col_band_size(&self) -> usize {
        if self.col_band_size == 0 {
            1
        } else {
            self.col_band_size
        }
    }
}

/// Optional border overrides for a conditional table style region, separating outer
/// perimeter edges from interior grid edges (`inside_h`, `inside_v`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableStyleBorders {
    pub top: Option<RichBorderEdge>,
    pub bottom: Option<RichBorderEdge>,
    pub left: Option<RichBorderEdge>,
    pub right: Option<RichBorderEdge>,
    pub inside_h: Option<RichBorderEdge>,
    pub inside_v: Option<RichBorderEdge>,
}

impl TableStyleBorders {
    /// Apply uniform outer and inner borders.
    pub const fn uniform(edge: RichBorderEdge) -> Self {
        Self {
            top: Some(edge),
            bottom: Some(edge),
            left: Some(edge),
            right: Some(edge),
            inside_h: Some(edge),
            inside_v: Some(edge),
        }
    }

    /// Apply distinct outer frame and inner grid borders.
    pub const fn frame_and_grid(outer: RichBorderEdge, inner: RichBorderEdge) -> Self {
        Self {
            top: Some(outer),
            bottom: Some(outer),
            left: Some(outer),
            right: Some(outer),
            inside_h: Some(inner),
            inside_v: Some(inner),
        }
    }
}

/// Optional text style overrides contributed by a table style region.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TableCellTextPatch {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub text_color: Option<ColorRef>,
    /// Optional relative font-size multiplier (e.g., `1.05` for headers).
    pub font_scale: Option<f32>,
}

/// Resolved concrete text style after cascading all matching regions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCellTextStyle {
    pub bold: bool,
    pub italic: bool,
    pub text_color: ColorRef,
    pub font_scale: f32,
}

impl Default for ResolvedCellTextStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            text_color: ColorRef::BLACK,
            font_scale: 1.0,
        }
    }
}

/// Style patch attached to a single [`TableStyleRegion`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TableStylePatch {
    pub fill: Option<FillBrush>,
    pub borders: TableStyleBorders,
    pub text: TableCellTextPatch,
}

impl TableStylePatch {
    pub fn with_solid_bg(mut self, color: ColorRef) -> Self {
        self.fill = Some(solid_fill(color));
        self
    }

    pub fn with_borders(mut self, borders: TableStyleBorders) -> Self {
        self.borders = borders;
        self
    }

    pub fn with_bold_color(mut self, bold: bool, color: ColorRef) -> Self {
        self.text.bold = Some(bold);
        self.text.text_color = Some(color);
        self
    }
}

/// Complete table style definition holding per-region patches and default look flags.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableStyle {
    pub id: String,
    pub name: String,
    pub default_look: TableStyleLook,
    /// Fixed-size array indexed by `TableStyleRegion::index()`.
    regions: [Option<TableStylePatch>; TableStyleRegion::COUNT],
}

impl Default for TableStyle {
    fn default() -> Self {
        Self::new("default", "Default Table")
    }
}

impl TableStyle {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            default_look: TableStyleLook::default(),
            regions: std::array::from_fn(|_| None),
        }
    }

    pub fn set_region(&mut self, region: TableStyleRegion, patch: TableStylePatch) -> &mut Self {
        self.regions[region.index()] = Some(patch);
        self
    }

    pub fn with_region(mut self, region: TableStyleRegion, patch: TableStylePatch) -> Self {
        self.set_region(region, patch);
        self
    }

    pub fn with_default_look(mut self, look: TableStyleLook) -> Self {
        self.default_look = look;
        self
    }

    pub fn region(&self, region: TableStyleRegion) -> Option<&TableStylePatch> {
        self.regions[region.index()].as_ref()
    }

    /// Construct one of the 10 built-in institutional presets.
    pub fn preset(kind: InstitutionalTablePreset) -> Self {
        kind.build()
    }

    /// Return all 10 built-in Hancom / Office institutional table style presets.
    pub fn all_presets() -> Vec<Self> {
        InstitutionalTablePreset::ALL
            .iter()
            .copied()
            .map(InstitutionalTablePreset::build)
            .collect()
    }
}

/// Optional direct cell-level overrides applied above all conditional style layers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct DirectCellOverride {
    pub fill: Option<FillBrush>,
    pub left: Option<RichBorderEdge>,
    pub right: Option<RichBorderEdge>,
    pub top: Option<RichBorderEdge>,
    pub bottom: Option<RichBorderEdge>,
    pub text: TableCellTextPatch,
}

/// Fully cascaded visual style for a single cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedCellStyle {
    pub border_fill: RichBorderFill,
    pub text_style: ResolvedCellTextStyle,
    /// Active regions that contributed to this cell in ascending priority order.
    pub active_regions: Vec<TableStyleRegion>,
}

/// Determine whether a cell at `(row, col)` with span `(row_span, col_span)` inside a
/// `total_rows × total_cols` grid matches a given [`TableStyleRegion`] under `look`.
#[allow(clippy::too_many_arguments)]
pub fn cell_matches_region(
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
    total_rows: usize,
    total_cols: usize,
    look: &TableStyleLook,
    region: TableStyleRegion,
) -> bool {
    if total_rows == 0 || total_cols == 0 {
        return false;
    }
    let r_end = (row + row_span.max(1)).min(total_rows);
    let c_end = (col + col_span.max(1)).min(total_cols);
    let is_first_row = look.first_row && row == 0;
    let is_last_row = look.last_row && r_end == total_rows && (!look.first_row || total_rows > 1);
    let is_first_col = look.first_col && col == 0;
    let is_last_col = look.last_col && c_end == total_cols && (!look.first_col || total_cols > 1);

    match region {
        TableStyleRegion::WholeTable => true,
        TableStyleRegion::FirstRow => is_first_row,
        TableStyleRegion::LastRow => is_last_row,
        TableStyleRegion::FirstCol => is_first_col,
        TableStyleRegion::LastCol => is_last_col,
        TableStyleRegion::TopLeftCorner => is_first_row && is_first_col,
        TableStyleRegion::TopRightCorner => is_first_row && is_last_col,
        TableStyleRegion::BottomLeftCorner => is_last_row && is_first_col,
        TableStyleRegion::BottomRightCorner => is_last_row && is_last_col,
        TableStyleRegion::OddRowBanding | TableStyleRegion::EvenRowBanding => {
            if !look.row_banding || is_first_row || is_last_row {
                return false;
            }
            let body_r = if look.first_row {
                row.saturating_sub(1)
            } else {
                row
            };
            let band_idx = body_r / look.effective_row_band_size();
            let is_odd_band = band_idx.is_multiple_of(2);
            if region == TableStyleRegion::OddRowBanding {
                is_odd_band
            } else {
                !is_odd_band
            }
        }
        TableStyleRegion::OddColBanding | TableStyleRegion::EvenColBanding => {
            if !look.col_banding || is_first_col || is_last_col {
                return false;
            }
            let body_c = if look.first_col {
                col.saturating_sub(1)
            } else {
                col
            };
            let band_idx = body_c / look.effective_col_band_size();
            let is_odd_band = band_idx.is_multiple_of(2);
            if region == TableStyleRegion::OddColBanding {
                is_odd_band
            } else {
                !is_odd_band
            }
        }
    }
}

/// Compute which sides `(is_top, is_bottom, is_left, is_right)` of cell `(row..r_end, col..c_end)`
/// lie on the outer perimeter of `region` versus its interior.
#[allow(clippy::too_many_arguments)]
fn region_boundary_flags(
    row: usize,
    col: usize,
    r_end: usize,
    c_end: usize,
    total_rows: usize,
    total_cols: usize,
    look: &TableStyleLook,
    region: TableStyleRegion,
) -> (bool, bool, bool, bool) {
    match region {
        TableStyleRegion::WholeTable => {
            (row == 0, r_end == total_rows, col == 0, c_end == total_cols)
        }
        TableStyleRegion::FirstRow => (true, true, col == 0, c_end == total_cols),
        TableStyleRegion::LastRow => (true, true, col == 0, c_end == total_cols),
        TableStyleRegion::FirstCol => (row == 0, r_end == total_rows, true, true),
        TableStyleRegion::LastCol => (row == 0, r_end == total_rows, true, true),
        TableStyleRegion::TopLeftCorner
        | TableStyleRegion::TopRightCorner
        | TableStyleRegion::BottomLeftCorner
        | TableStyleRegion::BottomRightCorner => (true, true, true, true),
        TableStyleRegion::OddRowBanding | TableStyleRegion::EvenRowBanding => {
            let band = look.effective_row_band_size();
            let offset = usize::from(look.first_row);
            let max_body_end = total_rows.saturating_sub(usize::from(look.last_row));
            let body_r = row.saturating_sub(offset);
            let band_start = offset + (body_r / band) * band;
            let band_end = (band_start + band).min(max_body_end);
            (
                row == band_start,
                r_end >= band_end,
                col == 0,
                c_end == total_cols,
            )
        }
        TableStyleRegion::OddColBanding | TableStyleRegion::EvenColBanding => {
            let band = look.effective_col_band_size();
            let offset = usize::from(look.first_col);
            let max_body_end = total_cols.saturating_sub(usize::from(look.last_col));
            let body_c = col.saturating_sub(offset);
            let band_start = offset + (body_c / band) * band;
            let band_end = (band_start + band).min(max_body_end);
            (
                row == 0,
                r_end == total_rows,
                col == band_start,
                c_end >= band_end,
            )
        }
    }
}

/// Resolve the full cascaded style for a single cell at `(row, col)` with `(row_span, col_span)`
/// in a `total_rows × total_cols` table.
#[allow(clippy::too_many_arguments)]
pub fn resolve_cell_style(
    style: &TableStyle,
    look: &TableStyleLook,
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
    total_rows: usize,
    total_cols: usize,
    direct_override: Option<&DirectCellOverride>,
) -> ResolvedCellStyle {
    let mut bf = RichBorderFill::default();
    let mut text_style = ResolvedCellTextStyle::default();
    let mut active_regions = Vec::with_capacity(6);

    let r_end = (row + row_span.max(1)).min(total_rows.max(1));
    let c_end = (col + col_span.max(1)).min(total_cols.max(1));

    for region in TableStyleRegion::CASCADE_ORDER {
        if !cell_matches_region(
            row, col, row_span, col_span, total_rows, total_cols, look, region,
        ) {
            continue;
        }
        active_regions.push(region);

        let Some(patch) = style.region(region) else {
            continue;
        };

        if let Some(fill) = &patch.fill {
            bf.fill = fill.clone();
        }

        let (on_top, on_bottom, on_left, on_right) =
            region_boundary_flags(row, col, r_end, c_end, total_rows, total_cols, look, region);

        let b = &patch.borders;
        if on_top {
            if let Some(edge) = b.top {
                bf.top = edge;
            }
        } else if let Some(edge) = b.inside_h {
            bf.top = edge;
        }

        if on_bottom {
            if let Some(edge) = b.bottom {
                bf.bottom = edge;
            }
        } else if let Some(edge) = b.inside_h {
            bf.bottom = edge;
        }

        if on_left {
            if let Some(edge) = b.left {
                bf.left = edge;
            }
        } else if let Some(edge) = b.inside_v {
            bf.left = edge;
        }

        if on_right {
            if let Some(edge) = b.right {
                bf.right = edge;
            }
        } else if let Some(edge) = b.inside_v {
            bf.right = edge;
        }

        apply_text_patch(&mut text_style, &patch.text);
    }

    if let Some(ov) = direct_override {
        if let Some(fill) = &ov.fill {
            bf.fill = fill.clone();
        }
        if let Some(e) = ov.left {
            bf.left = e;
        }
        if let Some(e) = ov.right {
            bf.right = e;
        }
        if let Some(e) = ov.top {
            bf.top = e;
        }
        if let Some(e) = ov.bottom {
            bf.bottom = e;
        }
        apply_text_patch(&mut text_style, &ov.text);
    }

    ResolvedCellStyle {
        border_fill: bf,
        text_style,
        active_regions,
    }
}

/// Resolve cascaded styles for every cell in a [`TableGrid`], indexed by `GridCellEntry::cell_index`.
pub fn resolve_grid_styles(
    grid: &TableGrid,
    style: &TableStyle,
    look: Option<TableStyleLook>,
    direct_overrides: Option<&[Option<DirectCellOverride>]>,
) -> Vec<ResolvedCellStyle> {
    let eff_look = look.unwrap_or(style.default_look);
    grid.cells
        .iter()
        .map(|cell: &GridCellEntry| {
            let ov = direct_overrides
                .and_then(|slice| slice.get(cell.cell_index))
                .and_then(|o| o.as_ref());
            resolve_cell_style(
                style,
                &eff_look,
                cell.origin_row,
                cell.origin_col,
                cell.row_span,
                cell.col_span,
                grid.row_count,
                grid.col_count,
                ov,
            )
        })
        .collect()
}

fn apply_text_patch(dst: &mut ResolvedCellTextStyle, patch: &TableCellTextPatch) {
    if let Some(bold) = patch.bold {
        dst.bold = bold;
    }
    if let Some(italic) = patch.italic {
        dst.italic = italic;
    }
    if let Some(color) = patch.text_color {
        dst.text_color = color;
    }
    if let Some(scale) = patch.font_scale
        && scale.is_finite()
        && scale > 0.0
    {
        dst.font_scale = scale;
    }
}

fn solid_fill(color: ColorRef) -> FillBrush {
    FillBrush::Solid(SolidFill {
        background_color: Some(color),
        pattern_color: None,
        hatch_style: None,
        alpha: 0,
    })
}

fn edge(style: BorderLineStyle, mm: f64, color: ColorRef) -> RichBorderEdge {
    RichBorderEdge {
        style,
        width: HwpUnit::from_mm(mm),
        color,
    }
}

fn none_edge() -> RichBorderEdge {
    RichBorderEdge {
        style: BorderLineStyle::None,
        width: HwpUnit::ZERO,
        color: ColorRef::BLACK,
    }
}

/// Ten built-in Hancom & Office institutional table style presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InstitutionalTablePreset {
    /// 1. 대한민국 공문서 표준 (Korean Government Official Document Standard)
    KoreanGovStandard,
    /// 2. 국회·예산서 결산표 (National Assembly / Budget Report)
    NationalAssemblyBudget,
    /// 3. 학술논문 3선표 (Academic Three-Line / Booktabs)
    AcademicPaperThreeLine,
    /// 4. 기업 보고서 블루 그리드 (Corporate Blue Medium Grid)
    CorporateBlueGrid,
    /// 5. 재무제표·회계 원장 (Financial Ledger & Audit Statement)
    FinancialLedger,
    /// 6. 법률·계약서 모노크롬 (Legal Contract Monochrome Print)
    LegalContractPlain,
    /// 7. 행정부처 웜그레이 보고서 (Ministry Warm Gray Executive)
    MinistryWarmGray,
    /// 8. 의료·임상 차트 틸 (Medical Clinical Chart Teal)
    MedicalClinicalChart,
    /// 9. 기술규격·설계 매트릭스 (Engineering Spec Dual-Band Matrix)
    EngineeringSpecMatrix,
    /// 10. 한컴 기본 표 스타일 (Classic Hancom Default Grid)
    ClassicHancomDefault,
}

impl InstitutionalTablePreset {
    pub const ALL: [Self; 10] = [
        Self::KoreanGovStandard,
        Self::NationalAssemblyBudget,
        Self::AcademicPaperThreeLine,
        Self::CorporateBlueGrid,
        Self::FinancialLedger,
        Self::LegalContractPlain,
        Self::MinistryWarmGray,
        Self::MedicalClinicalChart,
        Self::EngineeringSpecMatrix,
        Self::ClassicHancomDefault,
    ];

    /// Build the full [`TableStyle`] definition for this preset.
    pub fn build(self) -> TableStyle {
        match self {
            Self::KoreanGovStandard => build_korean_gov_standard(),
            Self::NationalAssemblyBudget => build_national_assembly_budget(),
            Self::AcademicPaperThreeLine => build_academic_three_line(),
            Self::CorporateBlueGrid => build_corporate_blue_grid(),
            Self::FinancialLedger => build_financial_ledger(),
            Self::LegalContractPlain => build_legal_contract_plain(),
            Self::MinistryWarmGray => build_ministry_warm_gray(),
            Self::MedicalClinicalChart => build_medical_clinical_chart(),
            Self::EngineeringSpecMatrix => build_engineering_spec_matrix(),
            Self::ClassicHancomDefault => build_classic_hancom_default(),
        }
    }
}

fn build_korean_gov_standard() -> TableStyle {
    let outer_tb = edge(BorderLineStyle::DoubleSlim, 0.5, ColorRef::rgb(28, 53, 94));
    let outer_lr = none_edge();
    let grid = edge(BorderLineStyle::Solid, 0.12, ColorRef::rgb(148, 163, 184));
    let header_bottom = edge(BorderLineStyle::Solid, 0.4, ColorRef::rgb(28, 53, 94));
    TableStyle::new("korean-gov-standard", "대한민국 공문서 표준")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: true,
            first_col: true,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders {
                    top: Some(outer_tb),
                    bottom: Some(outer_tb),
                    left: Some(outer_lr),
                    right: Some(outer_lr),
                    inside_h: Some(grid),
                    inside_v: Some(grid),
                }),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(245, 248, 252)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(238, 243, 250))
                .with_bold_color(true, ColorRef::rgb(20, 36, 62)),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(217, 226, 243))
                .with_borders(TableStyleBorders {
                    top: Some(outer_tb),
                    bottom: Some(header_bottom),
                    ..Default::default()
                })
                .with_bold_color(true, ColorRef::rgb(17, 34, 64)),
        )
        .with_region(
            TableStyleRegion::LastRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(232, 238, 247))
                .with_borders(TableStyleBorders {
                    top: Some(edge(BorderLineStyle::Solid, 0.3, ColorRef::rgb(28, 53, 94))),
                    bottom: Some(outer_tb),
                    ..Default::default()
                })
                .with_bold_color(true, ColorRef::rgb(17, 34, 64)),
        )
        .with_region(
            TableStyleRegion::TopLeftCorner,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(198, 213, 238))
                .with_bold_color(true, ColorRef::rgb(17, 34, 64)),
        )
}

fn build_national_assembly_budget() -> TableStyle {
    let navy = ColorRef::rgb(27, 54, 93);
    let border_light = edge(BorderLineStyle::Solid, 0.15, ColorRef::rgb(180, 194, 214));
    let total_top = edge(BorderLineStyle::DoubleSlim, 0.5, navy);
    TableStyle::new("national-assembly-budget", "국회·예산서 결산표")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: true,
            first_col: true,
            last_col: true,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(
                    edge(BorderLineStyle::Solid, 0.5, navy),
                    border_light,
                )),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(242, 245, 250)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default().with_bold_color(true, navy),
        )
        .with_region(
            TableStyleRegion::LastCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(236, 241, 248))
                .with_bold_color(true, navy),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(navy)
                .with_bold_color(true, ColorRef::WHITE),
        )
        .with_region(
            TableStyleRegion::LastRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(225, 233, 245))
                .with_borders(TableStyleBorders {
                    top: Some(total_top),
                    bottom: Some(edge(BorderLineStyle::Solid, 0.6, navy)),
                    ..Default::default()
                })
                .with_bold_color(true, navy),
        )
        .with_region(
            TableStyleRegion::BottomRightCorner,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(206, 220, 240))
                .with_bold_color(true, navy),
        )
}

fn build_academic_three_line() -> TableStyle {
    let thick = edge(BorderLineStyle::Solid, 0.6, ColorRef::BLACK);
    let mid = edge(BorderLineStyle::Solid, 0.3, ColorRef::BLACK);
    let none = none_edge();
    TableStyle::new("academic-three-line", "학술논문 3선표")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: false,
            last_col: false,
            row_banding: false,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders {
                    top: Some(thick),
                    bottom: Some(thick),
                    left: Some(none),
                    right: Some(none),
                    inside_h: Some(none),
                    inside_v: Some(none),
                }),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_borders(TableStyleBorders {
                    top: Some(thick),
                    bottom: Some(mid),
                    ..Default::default()
                })
                .with_bold_color(true, ColorRef::BLACK),
        )
}

fn build_corporate_blue_grid() -> TableStyle {
    let accent = ColorRef::rgb(47, 85, 151);
    let border = edge(BorderLineStyle::Solid, 0.2, ColorRef::rgb(142, 169, 219));
    TableStyle::new("corporate-blue-grid", "기업 보고서 블루 그리드")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: true,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::uniform(border)),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(217, 225, 242)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default().with_bold_color(true, ColorRef::rgb(31, 56, 100)),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(accent)
                .with_bold_color(true, ColorRef::WHITE),
        )
}

fn build_financial_ledger() -> TableStyle {
    let forest = ColorRef::rgb(31, 78, 61);
    let thin = edge(BorderLineStyle::Solid, 0.12, ColorRef::rgb(176, 200, 190));
    TableStyle::new("financial-ledger", "재무제표·회계 원장")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: true,
            first_col: true,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(
                    edge(BorderLineStyle::Solid, 0.4, forest),
                    thin,
                )),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(242, 248, 245)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(233, 243, 238))
                .with_bold_color(true, forest),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(forest)
                .with_bold_color(true, ColorRef::WHITE),
        )
        .with_region(
            TableStyleRegion::LastRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(224, 238, 232))
                .with_borders(TableStyleBorders {
                    top: Some(edge(BorderLineStyle::Solid, 0.3, forest)),
                    bottom: Some(edge(BorderLineStyle::DoubleSlim, 0.5, forest)),
                    ..Default::default()
                })
                .with_bold_color(true, forest),
        )
}

fn build_legal_contract_plain() -> TableStyle {
    let outer = edge(BorderLineStyle::Solid, 0.4, ColorRef::BLACK);
    let inner = edge(BorderLineStyle::Solid, 0.15, ColorRef::BLACK);
    TableStyle::new("legal-contract-plain", "법률·계약서 모노크롬")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: true,
            last_col: false,
            row_banding: false,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(outer, inner)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(242, 242, 242))
                .with_bold_color(true, ColorRef::BLACK),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(230, 230, 230))
                .with_bold_color(true, ColorRef::BLACK),
        )
}

fn build_ministry_warm_gray() -> TableStyle {
    let charcoal = ColorRef::rgb(64, 60, 56);
    let rule = edge(BorderLineStyle::Solid, 0.15, ColorRef::rgb(196, 190, 182));
    TableStyle::new("ministry-warm-gray", "행정부처 웜그레이 보고서")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: true,
            first_col: false,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders {
                    top: Some(edge(BorderLineStyle::Solid, 0.6, charcoal)),
                    bottom: Some(edge(BorderLineStyle::Solid, 0.6, charcoal)),
                    left: Some(none_edge()),
                    right: Some(none_edge()),
                    inside_h: Some(rule),
                    inside_v: Some(rule),
                }),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(246, 244, 240)),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(charcoal)
                .with_bold_color(true, ColorRef::WHITE),
        )
        .with_region(
            TableStyleRegion::LastRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(236, 232, 226))
                .with_bold_color(true, charcoal),
        )
}

fn build_medical_clinical_chart() -> TableStyle {
    let teal = ColorRef::rgb(0, 109, 119);
    let rule = edge(BorderLineStyle::Solid, 0.15, ColorRef::rgb(131, 197, 190));
    TableStyle::new("medical-clinical-chart", "의료·임상 차트 틸")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: true,
            last_col: false,
            row_banding: true,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(
                    edge(BorderLineStyle::Solid, 0.4, teal),
                    rule,
                )),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(237, 246, 249)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(222, 240, 242))
                .with_bold_color(true, ColorRef::rgb(0, 77, 85)),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(teal)
                .with_bold_color(true, ColorRef::WHITE),
        )
}

fn build_engineering_spec_matrix() -> TableStyle {
    let slate = ColorRef::rgb(51, 65, 85);
    let rule = edge(BorderLineStyle::Solid, 0.15, ColorRef::rgb(148, 163, 184));
    TableStyle::new("engineering-spec-matrix", "기술규격·설계 매트릭스")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: true,
            last_col: false,
            row_banding: true,
            col_banding: true,
            row_band_size: 2,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(
                    edge(BorderLineStyle::Solid, 0.4, slate),
                    rule,
                )),
        )
        .with_region(
            TableStyleRegion::OddColBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(248, 250, 252)),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(ColorRef::rgb(241, 245, 249)),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(226, 232, 240))
                .with_bold_color(true, slate),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(slate)
                .with_bold_color(true, ColorRef::WHITE),
        )
        .with_region(
            TableStyleRegion::TopLeftCorner,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(30, 41, 59))
                .with_bold_color(true, ColorRef::WHITE),
        )
}

fn build_classic_hancom_default() -> TableStyle {
    let outer = edge(BorderLineStyle::Solid, 0.4, ColorRef::BLACK);
    let inner = edge(BorderLineStyle::Solid, 0.12, ColorRef::BLACK);
    TableStyle::new("classic-hancom-default", "한컴 기본 표 스타일")
        .with_default_look(TableStyleLook {
            first_row: true,
            last_row: false,
            first_col: false,
            last_col: false,
            row_banding: false,
            col_banding: false,
            row_band_size: 1,
            col_band_size: 1,
        })
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::WHITE)
                .with_borders(TableStyleBorders::frame_and_grid(outer, inner)),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default()
                .with_solid_bg(ColorRef::rgb(229, 229, 229))
                .with_bold_color(true, ColorRef::BLACK),
        )
}

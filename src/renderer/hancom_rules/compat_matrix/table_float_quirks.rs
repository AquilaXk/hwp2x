//! Hancom Table Border Collapse, Nested Cell Clamping, `treat_as_char` Baseline Shift,
//! Footnote Separator & Header/Footer Overlap Quirk Engine (`table_float_quirks`).
//!
//! Models exact geometric differences across Hancom Hangul versions (`HWP 97`..`HWP 2024` &
//! `KS X 6101`) in deterministic integer `i32` HWPUNITs:
//! - Shared cell border collapse priority (HWP 97–2007 cell-first vs HWP 2014+ visual-weight /
//!   style / luminance / perimeter / `TableZone` precedence).
//! - Multi-stroke (`DoubleSlim`, `SlimThick`, `ThickSlim`, `SlimThickSlim`) sub-stroke widths
//!   and seam outset/inset offsets.
//! - Diagonal / anti-diagonal cell stroke clearance padding.
//! - Table-in-cell margin & width clamping (`NESTED_TABLE_CLAMPS_CELL_MARGIN`) and vertical
//!   row-height cell margin clamping (`CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT`).
//! - `treat_as_char` inline object baseline shift (Picture, Equation math-axis centering, Table,
//!   Shape/TextBox/Chart).
//! - Footnote separator width resolution & top-margin inclusion rules.
//! - Header/footer expansion overlap vs body push-down rules.

use crate::model::{
    BorderLineStyle, DiagonalShape, DiagonalSpec, FootnoteShape, PageDef, RichBorderEdge,
    SeparatorLength, Table,
};
use crate::renderer::hancom_rules::compat_matrix::line_metrics::{round_div_i64, scale_permille};
use crate::renderer::hancom_rules::compat_matrix::{CompatProfile, QuirkFlags};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};

/// Minimum hairline thickness (0.1 mm ≈ 28 HWPUNIT) promoted for visible zero-width edges in HWP 2002+.
const HAIRLINE_HWP: i32 = 28;
/// Minimum protected body height (20 mm ≈ 5669 HWPUNIT) when headers/footers push body inward.
const MIN_BODY_HEIGHT_HWP: i32 = 5669;

/// Edge orientation of a table cell seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BorderEdgeSide {
    Top,
    Bottom,
    Left,
    Right,
}

/// Winning provenance of a collapsed table border seam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BorderSource {
    /// First cell (`left` on vertical seams, `top` on horizontal seams).
    CellA,
    /// Adjacent second cell (`right` on vertical seams, `bottom` on horizontal seams).
    CellB,
    /// Table-level perimeter border (`Table.border_fill_id`).
    TablePerimeter,
    /// Styled `TableZone` border override (`HWP 2005+`).
    TableZone,
    /// No visible border on any candidate.
    DefaultNone,
}

/// Input bundle for [`resolve_shared_cell_border`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderResolveInput {
    pub side: BorderEdgeSide,
    pub cell_a_edge: RichBorderEdge,
    pub cell_b_edge: Option<RichBorderEdge>,
    pub table_perimeter_edge: Option<RichBorderEdge>,
    pub zone_edge: Option<RichBorderEdge>,
    pub is_perimeter: bool,
    pub cell_spacing: HwpUnit,
}

impl BorderResolveInput {
    /// Build an interior shared-seam query between two adjacent cells.
    pub const fn interior_seam(
        side: BorderEdgeSide,
        cell_a_edge: RichBorderEdge,
        cell_b_edge: RichBorderEdge,
    ) -> Self {
        Self {
            side,
            cell_a_edge,
            cell_b_edge: Some(cell_b_edge),
            table_perimeter_edge: None,
            zone_edge: None,
            is_perimeter: false,
            cell_spacing: HwpUnit::ZERO,
        }
    }

    /// Build a table outer-perimeter border query comparing cell edge vs table border.
    pub const fn perimeter_seam(
        side: BorderEdgeSide,
        cell_edge: RichBorderEdge,
        table_perimeter_edge: RichBorderEdge,
    ) -> Self {
        Self {
            side,
            cell_a_edge: cell_edge,
            cell_b_edge: None,
            table_perimeter_edge: Some(table_perimeter_edge),
            zone_edge: None,
            is_perimeter: true,
            cell_spacing: HwpUnit::ZERO,
        }
    }
}

/// Exact stroke decomposition for single, double, and triple Hancom border styles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DoubleLineGeometry {
    /// Number of parallel strokes (`0`, `1`, `2`, or `3`).
    pub stroke_count: u8,
    /// Individual stroke thicknesses `[s0, s1, s2]` in HWPUNIT.
    pub stroke_widths: [HwpUnit; 3],
    /// Clear gap between adjacent parallel strokes in HWPUNIT (`0` for single line).
    pub inter_stroke_gap: HwpUnit,
    /// Total combined paint span from outer edge to inner edge in HWPUNIT.
    pub total_paint_width: HwpUnit,
    /// Half-width extending into Cell A (or outward on perimeter) in HWPUNIT.
    pub seam_offset_a: HwpUnit,
    /// Half-width extending into Cell B (or inward on perimeter) in HWPUNIT.
    pub seam_offset_b: HwpUnit,
}

/// Complete collapsed border decision and geometric paint recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollapsedBorderResult {
    pub winning_edge: RichBorderEdge,
    pub winner: BorderSource,
    pub effective_paint_width: HwpUnit,
    pub seam_offset_a: HwpUnit,
    pub seam_offset_b: HwpUnit,
    pub double_line_gap: HwpUnit,
    pub stroke_widths: [HwpUnit; 3],
    pub stroke_count: u8,
    pub outer_spacing_included: bool,
}

/// Inner padding adjustments and triangle bounds for cells bearing diagonal lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagonalCellClearance {
    pub has_slash: bool,
    pub has_backslash: bool,
    pub extra_padding: Margins,
    pub effective_margin: Margins,
    /// `(usable_width, usable_height)` for the upper-right / upper diagonal text region.
    pub upper_triangle_bounds: (HwpUnit, HwpUnit),
    /// `(usable_width, usable_height)` for the lower-left / lower diagonal text region.
    pub lower_triangle_bounds: (HwpUnit, HwpUnit),
}

/// Clamping solution for a nested table embedded inside a parent table cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NestedTableMarginSolution {
    pub effective_outer_margin: Margins,
    pub effective_inner_width: HwpUnit,
    pub parent_usable_width: HwpUnit,
    pub clamped_left: bool,
    pub clamped_right: bool,
    pub clamped_top: bool,
    pub clamped_bottom: bool,
    /// Positive overflow past parent cell inner box when clamping is disabled or table is wider.
    pub overflow_delta: HwpUnit,
}

/// Category of inline object anchored with `treat_as_char = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum InlineObjectKind {
    Picture,
    Equation,
    Table,
    Shape,
    TextBox,
    Chart,
    Emf,
}

/// Solved vertical baseline alignment & line-box contribution for a `treat_as_char` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineObjectBaselineSolution {
    pub kind: InlineObjectKind,
    pub object_height: HwpUnit,
    pub ascent_contribution: HwpUnit,
    pub descent_contribution: HwpUnit,
    /// Vertical baseline displacement in HWPUNIT (positive = object bottom below text baseline).
    pub baseline_shift_y: HwpUnit,
    /// Whether this object's height participates in `Percent` line-spacing multiplication.
    pub expands_percent_leading: bool,
}

/// Solved footnote separator bar geometry and vertical clearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FootnoteSeparatorLayout {
    pub separator_width: HwpUnit,
    pub separator_thickness: HwpUnit,
    pub margin_above_line: HwpUnit,
    pub margin_below_line: HwpUnit,
    pub total_clearance_height: HwpUnit,
    pub inter_note_gap: HwpUnit,
    pub can_split_across_pages: bool,
    pub anchored_to_column_bottom: bool,
}

/// Solved page body bounds and overlap diagnostics for headers & footers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeaderFooterOverlapSolution {
    pub header_box_top: HwpUnit,
    pub header_box_bottom: HwpUnit,
    pub footer_box_top: HwpUnit,
    pub footer_box_bottom: HwpUnit,
    pub effective_body_top: HwpUnit,
    pub effective_body_bottom: HwpUnit,
    pub effective_body_height: HwpUnit,
    pub header_overlaps_body: bool,
    pub footer_overlaps_body: bool,
    pub body_pushed_down_by: HwpUnit,
    pub body_pushed_up_by: HwpUnit,
}

/// Return Hancom's border-style visual precedence rank (`0..=14`).
///
/// Higher ranks win border collapse ties when widths are equal. Legacy HWP 97–2007 uses a
/// flatter hierarchy where `DoubleSlim`, `SlimThick`, and `ThickSlim` share the same tier.
pub const fn border_style_precedence_rank(style: BorderLineStyle, legacy: bool) -> u8 {
    match style {
        BorderLineStyle::None => 0,
        BorderLineStyle::Dot => 2,
        BorderLineStyle::CircleDot => 3,
        BorderLineStyle::DashDotDot => 4,
        BorderLineStyle::DashDot => 5,
        BorderLineStyle::Dash => 6,
        BorderLineStyle::LongDash => 7,
        BorderLineStyle::Wave => {
            if legacy {
                7
            } else {
                8
            }
        }
        BorderLineStyle::Solid => 9,
        BorderLineStyle::DoubleWave => 10,
        BorderLineStyle::DoubleSlim => 11,
        BorderLineStyle::SlimThick | BorderLineStyle::ThickSlim => {
            if legacy {
                11
            } else {
                12
            }
        }
        BorderLineStyle::SlimThickSlim
        | BorderLineStyle::Slim3D
        | BorderLineStyle::Slim3DReverse => 13,
        BorderLineStyle::Thick3D | BorderLineStyle::Thick3DReverse => 14,
    }
}

/// Decompose a Hancom border style and nominal width into parallel sub-stroke widths,
/// inter-stroke gap, total paint span, and seam offsets.
pub fn compute_double_line_geometry(
    style: BorderLineStyle,
    nominal_width: HwpUnit,
    profile: &CompatProfile,
) -> DoubleLineGeometry {
    let quirks = profile.quirks;
    if matches!(style, BorderLineStyle::None) {
        return DoubleLineGeometry::default();
    }

    let raw_w = nominal_width.raw();
    if raw_w <= 0 && quirks.contains(QuirkFlags::ZERO_WIDTH_BORDER_INVISIBLE) {
        return DoubleLineGeometry::default();
    }
    let w = if raw_w <= 0 { HAIRLINE_HWP } else { raw_w };
    let gap_base = w.max(HAIRLINE_HWP);

    let (count, widths, gap, total) = match style {
        BorderLineStyle::DoubleSlim | BorderLineStyle::DoubleWave => {
            let s = w;
            let g = scale_permille(gap_base, 1000).max(HAIRLINE_HWP);
            (
                2u8,
                [HwpUnit::new(s), HwpUnit::new(s), HwpUnit::ZERO],
                g,
                s.saturating_mul(2).saturating_add(g),
            )
        }
        BorderLineStyle::SlimThick => {
            let thin = scale_permille(w, 600).max(HAIRLINE_HWP);
            let thick = scale_permille(w, 1400).max(thin.saturating_mul(2));
            let g = thin.max(HAIRLINE_HWP);
            (
                2u8,
                [HwpUnit::new(thin), HwpUnit::new(thick), HwpUnit::ZERO],
                g,
                thin.saturating_add(thick).saturating_add(g),
            )
        }
        BorderLineStyle::ThickSlim => {
            let thin = scale_permille(w, 600).max(HAIRLINE_HWP);
            let thick = scale_permille(w, 1400).max(thin.saturating_mul(2));
            let g = thin.max(HAIRLINE_HWP);
            (
                2u8,
                [HwpUnit::new(thick), HwpUnit::new(thin), HwpUnit::ZERO],
                g,
                thick.saturating_add(thin).saturating_add(g),
            )
        }
        BorderLineStyle::SlimThickSlim => {
            let thin = scale_permille(w, 550).max(HAIRLINE_HWP);
            let thick = scale_permille(w, 1300).max(thin.saturating_mul(2));
            let g = thin.max(HAIRLINE_HWP);
            (
                3u8,
                [HwpUnit::new(thin), HwpUnit::new(thick), HwpUnit::new(thin)],
                g,
                thin.saturating_mul(2)
                    .saturating_add(thick)
                    .saturating_add(g.saturating_mul(2)),
            )
        }
        _ => (1u8, [HwpUnit::new(w), HwpUnit::ZERO, HwpUnit::ZERO], 0, w),
    };

    let (offset_a, offset_b) = if quirks.contains(QuirkFlags::DOUBLE_BORDER_SEAM_OUTSET) {
        let half_a = total / 2;
        let half_b = total.saturating_sub(half_a);
        (half_a, half_b)
    } else {
        // HWP 97 legacy: full stroke pushed inward onto owning cell A
        (total, 0)
    };

    DoubleLineGeometry {
        stroke_count: count,
        stroke_widths: widths,
        inter_stroke_gap: HwpUnit::new(gap),
        total_paint_width: HwpUnit::new(total),
        seam_offset_a: HwpUnit::new(offset_a),
        seam_offset_b: HwpUnit::new(offset_b),
    }
}

/// Resolve the winning border edge on a shared cell seam or table perimeter according to
/// Hancom version compatibility rules.
pub fn resolve_shared_cell_border(
    input: &BorderResolveInput,
    profile: &CompatProfile,
) -> CollapsedBorderResult {
    let quirks = profile.quirks;
    let legacy = quirks.contains(QuirkFlags::LEGACY_TABLE_BORDER_PRECEDENCE);
    let outer_spacing_included = input.is_perimeter
        && input.cell_spacing.raw() > 0
        && quirks.contains(QuirkFlags::CELL_SPACING_IN_OUTER_BORDER);

    // Collect candidate edges in evaluation order
    let mut candidates: Vec<(BorderSource, RichBorderEdge)> = Vec::with_capacity(4);
    if is_edge_visible(input.cell_a_edge, quirks) {
        candidates.push((BorderSource::CellA, input.cell_a_edge));
    }
    if let Some(edge_b) = input.cell_b_edge
        && is_edge_visible(edge_b, quirks)
    {
        candidates.push((BorderSource::CellB, edge_b));
    }
    if let Some(zone_edge) = input.zone_edge
        && quirks.contains(QuirkFlags::TABLE_ZONE_OVERRIDES_CELL_FILL)
        && is_edge_visible(zone_edge, quirks)
    {
        candidates.push((BorderSource::TableZone, zone_edge));
    }
    if input.is_perimeter
        && let Some(tbl_edge) = input.table_perimeter_edge
        && is_edge_visible(tbl_edge, quirks)
    {
        candidates.push((BorderSource::TablePerimeter, tbl_edge));
    }

    if candidates.is_empty() {
        return CollapsedBorderResult {
            winning_edge: RichBorderEdge::default(),
            winner: BorderSource::DefaultNone,
            effective_paint_width: HwpUnit::ZERO,
            seam_offset_a: HwpUnit::ZERO,
            seam_offset_b: HwpUnit::ZERO,
            double_line_gap: HwpUnit::ZERO,
            stroke_widths: [HwpUnit::ZERO; 3],
            stroke_count: 0,
            outer_spacing_included,
        };
    }

    let mut best = candidates[0];
    for &cand in candidates.iter().skip(1) {
        if candidate_beats(cand, best, profile, legacy) {
            best = cand;
        }
    }

    let geom = compute_double_line_geometry(best.1.style, best.1.width, profile);
    CollapsedBorderResult {
        winning_edge: best.1,
        winner: best.0,
        effective_paint_width: geom.total_paint_width,
        seam_offset_a: geom.seam_offset_a,
        seam_offset_b: geom.seam_offset_b,
        double_line_gap: geom.inter_stroke_gap,
        stroke_widths: geom.stroke_widths,
        stroke_count: geom.stroke_count,
        outer_spacing_included,
    }
}

/// Compute diagonal / anti-diagonal cell stroke clearance padding and triangular text bounds.
pub fn compute_diagonal_cell_clearance(
    cell_width: HwpUnit,
    cell_height: HwpUnit,
    base_margin: Margins,
    slash: DiagonalSpec,
    backslash: DiagonalSpec,
    profile: &CompatProfile,
) -> DiagonalCellClearance {
    let has_slash = slash.is_active();
    let has_backslash = backslash.is_active();
    let cw = cell_width.raw().max(100);
    let ch = cell_height.raw().max(100);

    if (!has_slash && !has_backslash) || !profile.has_quirk(QuirkFlags::DIAGONAL_CELL_INSET_PADDING)
    {
        let inner_w = cw
            .saturating_sub(base_margin.left.raw())
            .saturating_sub(base_margin.right.raw())
            .max(100);
        let inner_h = ch
            .saturating_sub(base_margin.top.raw())
            .saturating_sub(base_margin.bottom.raw())
            .max(100);
        return DiagonalCellClearance {
            has_slash,
            has_backslash,
            extra_padding: Margins::default(),
            effective_margin: base_margin,
            upper_triangle_bounds: (HwpUnit::new(inner_w), HwpUnit::new(inner_h)),
            lower_triangle_bounds: (HwpUnit::new(inner_w), HwpUnit::new(inner_h)),
        };
    }

    let min_dim = cw.min(ch);
    let base_inset = scale_permille(min_dim, 80).clamp(140, 600);
    let fan_extra = if is_fan_diagonal(slash.shape) || is_fan_diagonal(backslash.shape) {
        scale_permille(base_inset, 350)
    } else {
        0
    };
    let h_inset = base_inset.saturating_add(fan_extra);
    let v_inset = scale_permille(base_inset, 750).saturating_add(fan_extra / 2);

    let extra_padding = Margins {
        left: HwpUnit::new(h_inset),
        right: HwpUnit::new(h_inset),
        top: HwpUnit::new(v_inset),
        bottom: HwpUnit::new(v_inset),
    };

    let effective_margin = Margins {
        left: HwpUnit::new(base_margin.left.raw().saturating_add(h_inset)),
        right: HwpUnit::new(base_margin.right.raw().saturating_add(h_inset)),
        top: HwpUnit::new(base_margin.top.raw().saturating_add(v_inset)),
        bottom: HwpUnit::new(base_margin.bottom.raw().saturating_add(v_inset)),
    };

    let inner_w = cw
        .saturating_sub(effective_margin.left.raw())
        .saturating_sub(effective_margin.right.raw())
        .max(100);
    let inner_h = ch
        .saturating_sub(effective_margin.top.raw())
        .saturating_sub(effective_margin.bottom.raw())
        .max(100);

    // Diagonal splits cell into two triangular zones; usable rectangular core is ~55% width × 45% height
    let tri_w = scale_permille(inner_w, 550).max(100);
    let tri_h = scale_permille(inner_h, 450).max(100);

    DiagonalCellClearance {
        has_slash,
        has_backslash,
        extra_padding,
        effective_margin,
        upper_triangle_bounds: (HwpUnit::new(tri_w), HwpUnit::new(tri_h)),
        lower_triangle_bounds: (HwpUnit::new(tri_w), HwpUnit::new(tri_h)),
    }
}

/// Clamp a nested table's outer margins and inner width against its parent table cell box.
pub fn clamp_nested_table_margins(
    parent_cell_width: HwpUnit,
    parent_cell_margin: Margins,
    nested_table: &Table,
    profile: &CompatProfile,
) -> NestedTableMarginSolution {
    let usable_w = parent_cell_width
        .raw()
        .saturating_sub(parent_cell_margin.left.raw().max(0))
        .saturating_sub(parent_cell_margin.right.raw().max(0))
        .max(100);
    let raw_m = nested_table.outer_margin;
    let raw_tbl_w = nested_table.width.raw().max(100);

    if !profile.has_quirk(QuirkFlags::NESTED_TABLE_CLAMPS_CELL_MARGIN) {
        let total_span = raw_tbl_w
            .saturating_add(raw_m.left.raw().max(0))
            .saturating_add(raw_m.right.raw().max(0));
        let overflow = total_span.saturating_sub(usable_w).max(0);
        return NestedTableMarginSolution {
            effective_outer_margin: raw_m,
            effective_inner_width: HwpUnit::new(raw_tbl_w),
            parent_usable_width: HwpUnit::new(usable_w),
            clamped_left: false,
            clamped_right: false,
            clamped_top: false,
            clamped_bottom: false,
            overflow_delta: HwpUnit::new(overflow),
        };
    }

    // Clamp top/bottom outer margins to parent cell vertical padding cap (max 5mm = 1417 HWPUNIT)
    let v_cap = parent_cell_margin
        .top
        .raw()
        .max(parent_cell_margin.bottom.raw())
        .max(283);
    let eff_top = raw_m.top.raw().clamp(0, v_cap);
    let eff_bottom = raw_m.bottom.raw().clamp(0, v_cap);
    let clamped_top = eff_top != raw_m.top.raw();
    let clamped_bottom = eff_bottom != raw_m.bottom.raw();

    // Horizontal budget: try preserving table width by trimming outer margins first, then clamp width
    let mut eff_left = raw_m.left.raw().max(0);
    let mut eff_right = raw_m.right.raw().max(0);
    let mut clamped_left = eff_left != raw_m.left.raw();
    let mut clamped_right = eff_right != raw_m.right.raw();

    let available_for_margins = usable_w.saturating_sub(raw_tbl_w).max(0);
    let lr_sum = eff_left.saturating_add(eff_right);
    if lr_sum > available_for_margins && lr_sum > 0 {
        let new_left = round_div_i64(
            i64::from(eff_left) * i64::from(available_for_margins),
            i64::from(lr_sum),
        );
        let new_right = available_for_margins.saturating_sub(new_left);
        if new_left != eff_left {
            clamped_left = true;
            eff_left = new_left;
        }
        if new_right != eff_right {
            clamped_right = true;
            eff_right = new_right;
        }
    }

    let remaining_for_table = usable_w
        .saturating_sub(eff_left)
        .saturating_sub(eff_right)
        .max(100);
    let eff_width = raw_tbl_w.min(remaining_for_table);
    let overflow = raw_tbl_w.saturating_sub(eff_width).max(0);

    NestedTableMarginSolution {
        effective_outer_margin: Margins {
            left: HwpUnit::new(eff_left),
            right: HwpUnit::new(eff_right),
            top: HwpUnit::new(eff_top),
            bottom: HwpUnit::new(eff_bottom),
        },
        effective_inner_width: HwpUnit::new(eff_width),
        parent_usable_width: HwpUnit::new(usable_w),
        clamped_left,
        clamped_right,
        clamped_top,
        clamped_bottom,
        overflow_delta: HwpUnit::new(overflow),
    }
}

/// Clamp cell top and bottom padding so cell inner content height never falls below
/// `min_line_height` inside a fixed `row_height`.
pub fn clamp_cell_vertical_margins(
    row_height: HwpUnit,
    cell_margin: Margins,
    min_line_height: HwpUnit,
    profile: &CompatProfile,
) -> Margins {
    if !profile.has_quirk(QuirkFlags::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT) {
        return cell_margin;
    }
    let rh = row_height.raw().max(1);
    let min_h = min_line_height.raw().clamp(1, rh);
    let budget = rh.saturating_sub(min_h);
    let top = cell_margin.top.raw().max(0);
    let bottom = cell_margin.bottom.raw().max(0);
    let sum = top.saturating_add(bottom);
    if sum <= budget || sum == 0 {
        return cell_margin;
    }
    let scaled_top = round_div_i64(i64::from(top) * i64::from(budget), i64::from(sum));
    let scaled_bottom = budget.saturating_sub(scaled_top);
    Margins {
        left: cell_margin.left,
        right: cell_margin.right,
        top: HwpUnit::new(scaled_top),
        bottom: HwpUnit::new(scaled_bottom),
    }
}

/// Solve baseline shift and ascent/descent contributions for a `treat_as_char` inline object.
pub fn solve_treat_as_char_baseline(
    kind: InlineObjectKind,
    obj_height: HwpUnit,
    line_ascent: HwpUnit,
    line_descent: HwpUnit,
    base_font_size: HwpUnit,
    profile: &CompatProfile,
) -> InlineObjectBaselineSolution {
    let quirks = profile.quirks;
    let h = obj_height.raw().max(1);
    let desc_line = line_descent.raw().max(0);
    let em = base_font_size.raw().max(100);
    let _ = line_ascent;

    let expands_percent_leading =
        !quirks.contains(QuirkFlags::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING);

    match kind {
        InlineObjectKind::Equation => {
            if quirks.contains(QuirkFlags::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT) {
                // Optical math-axis alignment: drop fraction/equation box so center axis aligns
                // with x-height midpoint (~38% below baseline in HWP 97–2007, ~32% in HWP 2010+)
                let drop_ratio = if profile.engine_version.is_pre_hamchorom() {
                    380
                } else {
                    320
                };
                let raw_drop = scale_permille(h, drop_ratio);
                let x_mid = scale_permille(em, 260);
                let descent = raw_drop.saturating_sub(x_mid / 4).max(desc_line);
                let ascent = h.saturating_sub(descent).max(1);
                InlineObjectBaselineSolution {
                    kind,
                    object_height: HwpUnit::new(h),
                    ascent_contribution: HwpUnit::new(ascent),
                    descent_contribution: HwpUnit::new(descent),
                    baseline_shift_y: HwpUnit::new(descent),
                    expands_percent_leading,
                }
            } else {
                InlineObjectBaselineSolution {
                    kind,
                    object_height: HwpUnit::new(h),
                    ascent_contribution: HwpUnit::new(h),
                    descent_contribution: HwpUnit::ZERO,
                    baseline_shift_y: HwpUnit::ZERO,
                    expands_percent_leading,
                }
            }
        }
        InlineObjectKind::Picture
        | InlineObjectKind::Table
        | InlineObjectKind::Shape
        | InlineObjectKind::TextBox
        | InlineObjectKind::Chart
        | InlineObjectKind::Emf => {
            if quirks.contains(QuirkFlags::TREAT_AS_CHAR_BASELINE_BOTTOM) {
                // HWP 2010+: bottom sits squarely on text baseline
                InlineObjectBaselineSolution {
                    kind,
                    object_height: HwpUnit::new(h),
                    ascent_contribution: HwpUnit::new(h),
                    descent_contribution: HwpUnit::ZERO,
                    baseline_shift_y: HwpUnit::ZERO,
                    expands_percent_leading,
                }
            } else {
                // HWP 97–2007: bottom aligns with line descender bottom
                let descent = desc_line.min(h);
                let ascent = h.saturating_sub(descent).max(1);
                InlineObjectBaselineSolution {
                    kind,
                    object_height: HwpUnit::new(h),
                    ascent_contribution: HwpUnit::new(ascent),
                    descent_contribution: HwpUnit::new(descent),
                    baseline_shift_y: HwpUnit::new(descent),
                    expands_percent_leading,
                }
            }
        }
    }
}

/// Compute exact footnote separator width, clearance height, and splitting policy for a section.
pub fn solve_footnote_separator(
    shape: &FootnoteShape,
    column_width: HwpUnit,
    profile: &CompatProfile,
) -> FootnoteSeparatorLayout {
    let quirks = profile.quirks;
    let col_w = column_width.raw().max(1000);

    let sep_width = match shape.separator_length {
        SeparatorLength::Custom(u) if u.raw() <= 0 => {
            if quirks.contains(QuirkFlags::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT) {
                HwpUnit::from_mm(50.0).min(column_width)
            } else {
                HwpUnit::new(col_w / 3)
            }
        }
        other => other.resolve_width(column_width),
    };

    let thickness = if matches!(shape.separator_line.style, BorderLineStyle::None) {
        0
    } else {
        let geom = compute_double_line_geometry(
            shape.separator_line.style,
            shape.separator_line.width,
            profile,
        );
        geom.total_paint_width.raw()
    };

    let above = shape.separator_margin_top.raw().max(0);
    let below = shape.separator_margin_bottom.raw().max(0);
    let total_clearance = if quirks.contains(QuirkFlags::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN) {
        // Legacy HWP 97/2002: separator thickness counted inside top margin
        above.max(thickness).saturating_add(below)
    } else {
        above.saturating_add(thickness).saturating_add(below)
    };

    FootnoteSeparatorLayout {
        separator_width: sep_width,
        separator_thickness: HwpUnit::new(thickness),
        margin_above_line: HwpUnit::new(above),
        margin_below_line: HwpUnit::new(below),
        total_clearance_height: HwpUnit::new(total_clearance),
        inter_note_gap: shape.note_spacing.max(HwpUnit::ZERO),
        can_split_across_pages: !quirks.contains(QuirkFlags::FOOTNOTE_ATOMIC_NO_SPLIT),
        anchored_to_column_bottom: !shape.beneath_text,
    }
}

/// Resolve header/footer bounding boxes and whether oversized headers or footers overlap body
/// text (HWP 97–2010) or push the body area inward (HWP 2014+ / KS X 6101).
pub fn solve_header_footer_overlap(
    page_def: &PageDef,
    measured_header_height: HwpUnit,
    measured_footer_height: HwpUnit,
    profile: &CompatProfile,
) -> HeaderFooterOverlapSolution {
    let quirks = profile.quirks;
    let eff_h = page_def.effective_height().raw().max(MIN_BODY_HEIGHT_HWP);
    let nominal_body_top = page_def.content_top().raw();
    let nominal_body_bottom = page_def.content_bottom().raw();

    let header_top = page_def.margins.top.raw().max(0);
    let header_h = measured_header_height.raw().max(0);
    let header_bottom = header_top.saturating_add(header_h);

    let footer_bottom = eff_h.saturating_sub(page_def.margins.bottom.raw().max(0));
    let footer_h = measured_footer_height.raw().max(0);
    let footer_top = footer_bottom.saturating_sub(footer_h);

    let header_excess = header_bottom.saturating_sub(nominal_body_top).max(0);
    let footer_excess = nominal_body_bottom.saturating_sub(footer_top).max(0);

    let pushes_body = quirks.contains(QuirkFlags::HEADER_FOOTER_PUSHES_BODY)
        && !quirks.contains(QuirkFlags::HEADER_FOOTER_OVERLAPS_BODY);

    if pushes_body {
        let mut eff_top = nominal_body_top.saturating_add(header_excess);
        let mut eff_bottom = nominal_body_bottom.saturating_sub(footer_excess);

        // Protect minimum body height so extreme headers/footers never invert content_top > content_bottom
        if eff_bottom.saturating_sub(eff_top) < MIN_BODY_HEIGHT_HWP {
            let max_top = eff_bottom.saturating_sub(MIN_BODY_HEIGHT_HWP);
            if max_top >= nominal_body_top {
                eff_top = eff_top.min(max_top);
            } else {
                eff_top = nominal_body_top;
                eff_bottom = nominal_body_top.saturating_add(MIN_BODY_HEIGHT_HWP);
            }
        }

        let pushed_down = eff_top.saturating_sub(nominal_body_top).max(0);
        let pushed_up = nominal_body_bottom.saturating_sub(eff_bottom).max(0);
        let header_still_overlaps = header_bottom > eff_top;
        let footer_still_overlaps = footer_top < eff_bottom;

        HeaderFooterOverlapSolution {
            header_box_top: HwpUnit::new(header_top),
            header_box_bottom: HwpUnit::new(header_bottom),
            footer_box_top: HwpUnit::new(footer_top),
            footer_box_bottom: HwpUnit::new(footer_bottom),
            effective_body_top: HwpUnit::new(eff_top),
            effective_body_bottom: HwpUnit::new(eff_bottom),
            effective_body_height: HwpUnit::new(eff_bottom.saturating_sub(eff_top).max(1)),
            header_overlaps_body: header_still_overlaps,
            footer_overlaps_body: footer_still_overlaps,
            body_pushed_down_by: HwpUnit::new(pushed_down),
            body_pushed_up_by: HwpUnit::new(pushed_up),
        }
    } else {
        HeaderFooterOverlapSolution {
            header_box_top: HwpUnit::new(header_top),
            header_box_bottom: HwpUnit::new(header_bottom),
            footer_box_top: HwpUnit::new(footer_top),
            footer_box_bottom: HwpUnit::new(footer_bottom),
            effective_body_top: HwpUnit::new(nominal_body_top),
            effective_body_bottom: HwpUnit::new(nominal_body_bottom),
            effective_body_height: HwpUnit::new(
                nominal_body_bottom.saturating_sub(nominal_body_top).max(1),
            ),
            header_overlaps_body: header_excess > 0,
            footer_overlaps_body: footer_excess > 0,
            body_pushed_down_by: HwpUnit::ZERO,
            body_pushed_up_by: HwpUnit::ZERO,
        }
    }
}

// ── Internal helpers ─────────────────────────────────────────────────────────

const fn is_edge_visible(edge: RichBorderEdge, quirks: QuirkFlags) -> bool {
    if matches!(edge.style, BorderLineStyle::None) {
        return false;
    }
    if edge.width.raw() <= 0 && quirks.contains(QuirkFlags::ZERO_WIDTH_BORDER_INVISIBLE) {
        return false;
    }
    true
}

const fn is_fan_diagonal(shape: DiagonalShape) -> bool {
    matches!(
        shape,
        DiagonalShape::LeftTopToBottomEdge
            | DiagonalShape::LeftTopToRightEdge
            | DiagonalShape::LeftTopToBothEdges
    )
}

const fn color_darkness_score(c: ColorRef) -> u32 {
    // Rec.601 integer luma inverted: darker borders score higher (black = 255_000, white = 0)
    let luma = ((c.r as u32) * 299) + ((c.g as u32) * 587) + ((c.b as u32) * 114);
    255_000u32.saturating_sub(luma)
}

fn candidate_beats(
    challenger: (BorderSource, RichBorderEdge),
    incumbent: (BorderSource, RichBorderEdge),
    profile: &CompatProfile,
    legacy: bool,
) -> bool {
    let quirks = profile.quirks;
    let (c_src, c_edge) = challenger;
    let (i_src, i_edge) = incumbent;

    // Perimeter priority override: in HWP 2014+ table outer border wins perimeter ties;
    // in legacy HWP 97–2007 explicit cell edge beats table perimeter unless table edge is strictly thicker.
    if matches!(c_src, BorderSource::TablePerimeter) && matches!(i_src, BorderSource::CellA) {
        if quirks.contains(QuirkFlags::TABLE_OUTER_BORDER_WINS_PERIMETER) {
            let c_w = compute_double_line_geometry(c_edge.style, c_edge.width, profile)
                .total_paint_width
                .raw();
            let i_w = compute_double_line_geometry(i_edge.style, i_edge.width, profile)
                .total_paint_width
                .raw();
            if c_w >= i_w {
                return true;
            }
        } else if legacy {
            return c_edge.width.raw() > i_edge.width.raw();
        }
    }

    // TableZone override: in HWP 2014+ zone border wins ties over cell edge
    if matches!(c_src, BorderSource::TableZone)
        && matches!(i_src, BorderSource::CellA | BorderSource::CellB)
        && !legacy
    {
        let c_w = compute_double_line_geometry(c_edge.style, c_edge.width, profile)
            .total_paint_width
            .raw();
        let i_w = compute_double_line_geometry(i_edge.style, i_edge.width, profile)
            .total_paint_width
            .raw();
        if c_w >= i_w {
            return true;
        }
    }

    let c_paint = compute_double_line_geometry(c_edge.style, c_edge.width, profile)
        .total_paint_width
        .raw();
    let i_paint = compute_double_line_geometry(i_edge.style, i_edge.width, profile)
        .total_paint_width
        .raw();
    let c_rank = border_style_precedence_rank(c_edge.style, legacy);
    let i_rank = border_style_precedence_rank(i_edge.style, legacy);

    if legacy {
        // HWP 97–2007: nominal width first, then legacy style rank; ties stay with CellA (incumbent)
        if c_edge.width.raw() != i_edge.width.raw() {
            return c_edge.width.raw() > i_edge.width.raw();
        }
        c_rank > i_rank
    } else {
        // HWP 2014+: effective total paint width -> style rank -> darkness -> painter's order (CellB wins tie)
        if c_paint != i_paint {
            return c_paint > i_paint;
        }
        if c_rank != i_rank {
            return c_rank > i_rank;
        }
        let c_dark = color_darkness_score(c_edge.color);
        let i_dark = color_darkness_score(i_edge.color);
        if c_dark != i_dark {
            return c_dark > i_dark;
        }
        matches!(
            c_src,
            BorderSource::CellB | BorderSource::TableZone | BorderSource::TablePerimeter
        )
    }
}

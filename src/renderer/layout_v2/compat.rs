//! 20-Byte `LayoutCompatibility` Bitflag Engine & Exact 4-Mode Hancom Line-Height / Grid-Snap Calculator.
//!
//! Decodes and enforces Hancom HWP 5.0 (`HWPTAG_LAYOUT_COMPATIBILITY`, tag `0x1F`) and HWPX
//! (`<hh:compatibleDocument><hh:layoutCompatibility>`) 20-byte compatibility bitfields paired with
//! [`CompatibleTargetProgram`] presets, plus exact 4-mode Hancom line-height & baseline placement
//! (`Percent`, `Fixed`, `BetweenLines`, `AtLeast`) and `line_grid` / `char_grid` snapping.

use crate::model::{
    CompatibleDocument, CompatibleTargetProgram, LayoutCompatibility, LineSpacingKind,
};
use crate::paint::fnv1a_64;
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

/// Container scope for `line_grid` / `char_grid` exemption checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum GridContainerScope {
    #[default]
    Body,
    TableCell,
    HeaderFooter,
    TextBox,
}

/// Zero-cost 20-byte bit-packed Hancom `LayoutCompatibility` policy flags.
///
/// Mirrors the five 32-bit little-endian words of `HWPTAG_LAYOUT_COMPATIBILITY` (`0x1F`):
/// `char_flags`, `para_flags`, `object_flags`, `table_flags`, and `footnote_flags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(C)]
pub struct CompatFlags {
    pub char_flags: u32,
    pub para_flags: u32,
    pub object_flags: u32,
    pub table_flags: u32,
    pub footnote_flags: u32,
}

impl CompatFlags {
    // ── Character compatibility flags (`char_flags`, word 0) ─────────────────

    /// Apply synthetic font weight when rendering bold glyphs.
    pub const CHAR_APPLY_FONT_WEIGHT_TO_BOLD: u32 = 1 << 0;
    /// Draw underline closer to baseline (inside descent box).
    pub const CHAR_USE_INNER_UNDERLINE: u32 = 1 << 1;
    /// Lock underline stroke width to a fixed thickness rather than scaling with font size.
    pub const CHAR_FIXED_UNDERLINE_WIDTH: u32 = 1 << 2;
    /// Suppress strikeout when underline is simultaneously active on the same run.
    pub const CHAR_DO_NOT_APPLY_STRIKEOUT_WITH_UNDERLINE: u32 = 1 << 3;
    /// Position strikeout at lowercase x-height midpoint.
    pub const CHAR_USE_LOWERCASE_STRIKEOUT: u32 = 1 << 4;
    /// Include vertical `CharShape.offset` shifts when expanding line ascent/descent.
    pub const CHAR_EXTEND_LINEHEIGHT_TO_OFFSET: u32 = 1 << 5;
    /// Treat quotation marks as Latin script for font/spacing dispatch.
    pub const CHAR_TREAT_QUOTATION_AS_LATIN: u32 = 1 << 6;
    /// Allow trailing whitespace on right-aligned/justified lines to overhang past right margin.
    pub const CHAR_DO_NOT_ALIGN_WHITESPACE_ON_RIGHT: u32 = 1 << 7;
    /// Restrict `Justify` expansion strictly to inter-word spaces (MS Word compatible).
    pub const CHAR_DO_NOT_ADJUST_WORD_IN_JUSTIFY: u32 = 1 << 8;
    /// Interpret character-unit indents using East Asian fullwidth em instead of Latin half-em.
    pub const CHAR_BASE_CHAR_UNIT_ON_EASIAN: u32 = 1 << 9;
    /// Base indent character unit on the paragraph's first character font size.
    pub const CHAR_BASE_CHAR_UNIT_OF_INDENT_ON_FIRST_CHAR: u32 = 1 << 10;
    /// Compute nominal line height from resolved font `ascent + descent + lineGap` rather than legacy 1.0-em.
    pub const CHAR_ADJUST_LINEHEIGHT_TO_FONT: u32 = 1 << 11;
    /// Anchor baseline proportionally inside `Fixed` line-height boxes when line height < ink height.
    pub const CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING: u32 = 1 << 12;
    /// Exclude superscript/subscript/accent glyph overhang from line-box ascent/descent inflation.
    pub const CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT: u32 = 1 << 13;
    /// Legacy condensed spacing compression factor.
    pub const CHAR_CONDENSED_SPACING_LEGACY: u32 = 1 << 14;

    // ── Paragraph compatibility flags (`para_flags`, word 1) ─────────────────

    /// Collapse `ParaShape.space_before` to 0 at the very top of a page or column.
    pub const PARA_ADJUST_SPACING_AT_TOP_OF_PAGE: u32 = 1 << 0;
    /// Exempt paragraphs inside table cells from snapping to section `line_grid`.
    pub const PARA_DO_NOT_APPLY_GRID_IN_TABLE: u32 = 1 << 1;
    /// Exempt paragraphs inside headers/footers from snapping to section `line_grid`.
    pub const PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER: u32 = 1 << 2;
    /// Exempt paragraphs inside textboxes from snapping to section `line_grid`.
    pub const PARA_DO_NOT_APPLY_GRID_IN_TEXTBOX: u32 = 1 << 3;
    /// Push body content down when header/footer box expands past margin boundary.
    pub const PARA_ADJUST_HEADER_FOOTER_OVERLAP: u32 = 1 << 4;
    /// Ignore first-line indent on soft-wrapped continuation lines after explicit line break.
    pub const PARA_IGNORE_FIRST_LINE_INDENT_ON_WRAP: u32 = 1 << 5;

    // ── Object compatibility flags (`object_flags`, word 2) ──────────────────

    /// Align `treat_as_char` inline objects with bottom edge sitting on text baseline.
    pub const OBJ_ADJUST_BASELINE_TO_BOTTOM: u32 = 1 << 0;
    /// Keep empty host paragraph anchoring a `TopAndBottom`/`Square` float at zero extra advance.
    pub const OBJ_DO_NOT_ADJUST_EMPTY_ANCHOR_LINE: u32 = 1 << 1;
    /// Allow two floats to overlap only when BOTH set `allow_overlap == true`.
    pub const OBJ_OVERLAP_BOTH_ALLOW_OVERLAP: u32 = 1 << 2;
    /// Ignore inline object heights when computing `Percent` line height.
    pub const OBJ_DO_NOT_ADJUST_LINE_HEIGHT_FOR_INLINE: u32 = 1 << 3;
    /// Allow header/footer objects to overlap main body text without pushing body margin.
    pub const OBJ_HEADER_FOOTER_OVERLAP_BODY: u32 = 1 << 4;

    // ── Table compatibility flags (`table_flags`, word 3) ────────────────────

    /// Treat nested tables inside `CellBreak` outer cells as atomic unbreakable units.
    pub const TABLE_DO_NOT_BREAK_NESTED_TABLE: u32 = 1 << 0;
    /// Include outer `cell_spacing` margin inside the table's outer border box.
    pub const TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER: u32 = 1 << 1;
    /// Clamp cell top/bottom margins so they cannot push cell content height below minimum row height.
    pub const TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT: u32 = 1 << 2;
    /// Use legacy HWP 2002/2007 shared-edge border priority ordering.
    pub const TABLE_LEGACY_BORDER_PRIORITY: u32 = 1 << 3;

    // ── Footnote compatibility flags (`footnote_flags`, word 4) ──────────────

    /// Keep each footnote atomic on its anchor page (pushing referencing body line to next page).
    pub const FOOTNOTE_DO_NOT_SPLIT: u32 = 1 << 0;
    /// Anchor footnotes strictly to the physical bottom of the column/content area.
    pub const FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN: u32 = 1 << 1;
    /// Legacy footnote inter-note vertical spacing rule.
    pub const FOOTNOTE_LEGACY_SPACING: u32 = 1 << 2;
    /// Count separator margin inside footnote top spacing rather than stacking additively.
    pub const FOOTNOTE_INCLUDE_SEPARATOR_IN_SPACING: u32 = 1 << 3;

    /// Decode directly from a raw 20-byte little-endian `HWPTAG_LAYOUT_COMPATIBILITY` payload.
    #[inline]
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let lc = LayoutCompatibility::from_bytes(bytes)?;
        Some(Self::from_layout_compatibility(lc))
    }

    /// Encode back to the canonical 20-byte little-endian payload.
    #[inline]
    pub fn to_bytes(self) -> [u8; 20] {
        LayoutCompatibility {
            char_flags: self.char_flags,
            para_flags: self.para_flags,
            object_flags: self.object_flags,
            table_flags: self.table_flags,
            footnote_flags: self.footnote_flags,
        }
        .to_bytes()
    }

    /// Construct directly from model [`LayoutCompatibility`].
    #[inline]
    pub const fn from_layout_compatibility(lc: LayoutCompatibility) -> Self {
        Self {
            char_flags: lc.char_flags,
            para_flags: lc.para_flags,
            object_flags: lc.object_flags,
            table_flags: lc.table_flags,
            footnote_flags: lc.footnote_flags,
        }
    }

    /// Convert to model [`LayoutCompatibility`].
    #[inline]
    pub const fn to_layout_compatibility(self) -> LayoutCompatibility {
        LayoutCompatibility {
            char_flags: self.char_flags,
            para_flags: self.para_flags,
            object_flags: self.object_flags,
            table_flags: self.table_flags,
            footnote_flags: self.footnote_flags,
        }
    }

    /// Preset compatibility policy for each Hancom [`CompatibleTargetProgram`].
    pub const fn for_target_program(program: CompatibleTargetProgram) -> Self {
        match program {
            CompatibleTargetProgram::HwpCurrent => Self {
                char_flags: Self::CHAR_ADJUST_LINEHEIGHT_TO_FONT
                    | Self::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT,
                para_flags: Self::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_TABLE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_TEXTBOX,
                object_flags: Self::OBJ_ADJUST_BASELINE_TO_BOTTOM
                    | Self::OBJ_OVERLAP_BOTH_ALLOW_OVERLAP,
                table_flags: Self::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER,
                footnote_flags: Self::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN,
            },
            CompatibleTargetProgram::Hwp2010 => Self {
                char_flags: Self::CHAR_ADJUST_LINEHEIGHT_TO_FONT
                    | Self::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING,
                para_flags: Self::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_TABLE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER,
                object_flags: Self::OBJ_ADJUST_BASELINE_TO_BOTTOM
                    | Self::OBJ_OVERLAP_BOTH_ALLOW_OVERLAP
                    | Self::OBJ_DO_NOT_ADJUST_EMPTY_ANCHOR_LINE,
                table_flags: Self::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER
                    | Self::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT,
                footnote_flags: Self::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN,
            },
            CompatibleTargetProgram::Hwp2007 => Self {
                char_flags: Self::CHAR_USE_INNER_UNDERLINE
                    | Self::CHAR_FIXED_UNDERLINE_WIDTH
                    | Self::CHAR_DO_NOT_APPLY_STRIKEOUT_WITH_UNDERLINE
                    | Self::CHAR_CONDENSED_SPACING_LEGACY,
                para_flags: Self::PARA_DO_NOT_APPLY_GRID_IN_TABLE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER,
                object_flags: Self::OBJ_ADJUST_BASELINE_TO_BOTTOM
                    | Self::OBJ_DO_NOT_ADJUST_EMPTY_ANCHOR_LINE
                    | Self::OBJ_HEADER_FOOTER_OVERLAP_BODY,
                table_flags: Self::TABLE_DO_NOT_BREAK_NESTED_TABLE
                    | Self::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER
                    | Self::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT
                    | Self::TABLE_LEGACY_BORDER_PRIORITY,
                footnote_flags: Self::FOOTNOTE_DO_NOT_SPLIT
                    | Self::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN
                    | Self::FOOTNOTE_LEGACY_SPACING,
            },
            CompatibleTargetProgram::MsWord => Self {
                char_flags: Self::CHAR_DO_NOT_ALIGN_WHITESPACE_ON_RIGHT
                    | Self::CHAR_DO_NOT_ADJUST_WORD_IN_JUSTIFY
                    | Self::CHAR_ADJUST_LINEHEIGHT_TO_FONT
                    | Self::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING
                    | Self::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT,
                para_flags: Self::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_TABLE
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER
                    | Self::PARA_DO_NOT_APPLY_GRID_IN_TEXTBOX
                    | Self::PARA_ADJUST_HEADER_FOOTER_OVERLAP,
                object_flags: Self::OBJ_ADJUST_BASELINE_TO_BOTTOM,
                table_flags: Self::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT,
                footnote_flags: Self::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN,
            },
            CompatibleTargetProgram::Unknown(_) => {
                Self::for_target_program(CompatibleTargetProgram::HwpCurrent)
            }
        }
    }

    /// Resolve effective compatibility flags from optional `CompatibleDocument` and `SourceProvenance`
    /// `LayoutCompatibility`.
    ///
    /// Starts from the declared `CompatibleTargetProgram` preset and overlays any explicit
    /// 20-byte `LayoutCompatibility` bitfield when present (explicit bits take precedence if
    /// any word is non-zero; otherwise preset defaults apply).
    pub fn resolve(
        compatible_doc: Option<&CompatibleDocument>,
        provenance_lc: Option<LayoutCompatibility>,
    ) -> Self {
        let base = compatible_doc
            .map(|cd| Self::for_target_program(cd.target_program))
            .unwrap_or_else(|| Self::for_target_program(CompatibleTargetProgram::HwpCurrent));

        let explicit = compatible_doc
            .and_then(|cd| cd.layout_compatibility)
            .or(provenance_lc);

        match explicit {
            Some(lc)
                if (lc.char_flags
                    | lc.para_flags
                    | lc.object_flags
                    | lc.table_flags
                    | lc.footnote_flags)
                    != 0 =>
            {
                Self {
                    char_flags: base.char_flags | lc.char_flags,
                    para_flags: base.para_flags | lc.para_flags,
                    object_flags: base.object_flags | lc.object_flags,
                    table_flags: base.table_flags | lc.table_flags,
                    footnote_flags: base.footnote_flags | lc.footnote_flags,
                }
            }
            _ => base,
        }
    }

    /// Deterministic 64-bit FNV-1a fingerprint of the 20-byte compatibility bitfield.
    #[inline]
    pub fn fingerprint(self) -> u64 {
        fnv1a_64(&self.to_bytes())
    }

    // ── Zero-cost bit accessors ──────────────────────────────────────────────

    #[inline]
    pub const fn apply_font_weight_to_bold(self) -> bool {
        (self.char_flags & Self::CHAR_APPLY_FONT_WEIGHT_TO_BOLD) != 0
    }

    #[inline]
    pub const fn use_inner_underline(self) -> bool {
        (self.char_flags & Self::CHAR_USE_INNER_UNDERLINE) != 0
    }

    #[inline]
    pub const fn fixed_underline_width(self) -> bool {
        (self.char_flags & Self::CHAR_FIXED_UNDERLINE_WIDTH) != 0
    }

    #[inline]
    pub const fn do_not_apply_strikeout_with_underline(self) -> bool {
        (self.char_flags & Self::CHAR_DO_NOT_APPLY_STRIKEOUT_WITH_UNDERLINE) != 0
    }

    #[inline]
    pub const fn extend_lineheight_to_offset(self) -> bool {
        (self.char_flags & Self::CHAR_EXTEND_LINEHEIGHT_TO_OFFSET) != 0
    }

    #[inline]
    pub const fn do_not_align_whitespace_on_right(self) -> bool {
        (self.char_flags & Self::CHAR_DO_NOT_ALIGN_WHITESPACE_ON_RIGHT) != 0
    }

    #[inline]
    pub const fn do_not_adjust_word_in_justify(self) -> bool {
        (self.char_flags & Self::CHAR_DO_NOT_ADJUST_WORD_IN_JUSTIFY) != 0
    }

    #[inline]
    pub const fn base_char_unit_on_easian(self) -> bool {
        (self.char_flags & Self::CHAR_BASE_CHAR_UNIT_ON_EASIAN) != 0
    }

    #[inline]
    pub const fn adjust_lineheight_to_font(self) -> bool {
        (self.char_flags & Self::CHAR_ADJUST_LINEHEIGHT_TO_FONT) != 0
    }

    #[inline]
    pub const fn adjust_baseline_in_fixed_linespacing(self) -> bool {
        (self.char_flags & Self::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING) != 0
    }

    #[inline]
    pub const fn exclude_overhang_from_lineheight(self) -> bool {
        (self.char_flags & Self::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT) != 0
    }

    #[inline]
    pub const fn condensed_spacing_legacy(self) -> bool {
        (self.char_flags & Self::CHAR_CONDENSED_SPACING_LEGACY) != 0
    }

    #[inline]
    pub const fn adjust_para_spacing_at_top_of_page(self) -> bool {
        (self.para_flags & Self::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE) != 0
    }

    #[inline]
    pub const fn do_not_apply_grid_in(self, scope: GridContainerScope) -> bool {
        match scope {
            GridContainerScope::Body => false,
            GridContainerScope::TableCell => {
                (self.para_flags & Self::PARA_DO_NOT_APPLY_GRID_IN_TABLE) != 0
            }
            GridContainerScope::HeaderFooter => {
                (self.para_flags & Self::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER) != 0
            }
            GridContainerScope::TextBox => {
                (self.para_flags & Self::PARA_DO_NOT_APPLY_GRID_IN_TEXTBOX) != 0
            }
        }
    }

    #[inline]
    pub const fn adjust_header_footer_overlap(self) -> bool {
        (self.para_flags & Self::PARA_ADJUST_HEADER_FOOTER_OVERLAP) != 0
    }

    #[inline]
    pub const fn adjust_baseline_of_object_to_bottom(self) -> bool {
        (self.object_flags & Self::OBJ_ADJUST_BASELINE_TO_BOTTOM) != 0
    }

    #[inline]
    pub const fn do_not_adjust_empty_anchor_line(self) -> bool {
        (self.object_flags & Self::OBJ_DO_NOT_ADJUST_EMPTY_ANCHOR_LINE) != 0
    }

    #[inline]
    pub const fn overlap_both_allow_overlap(self) -> bool {
        (self.object_flags & Self::OBJ_OVERLAP_BOTH_ALLOW_OVERLAP) != 0
    }

    #[inline]
    pub const fn do_not_adjust_line_height_for_inline(self) -> bool {
        (self.object_flags & Self::OBJ_DO_NOT_ADJUST_LINE_HEIGHT_FOR_INLINE) != 0
    }

    #[inline]
    pub const fn header_footer_overlap_body(self) -> bool {
        (self.object_flags & Self::OBJ_HEADER_FOOTER_OVERLAP_BODY) != 0
    }

    #[inline]
    pub const fn do_not_break_nested_table(self) -> bool {
        (self.table_flags & Self::TABLE_DO_NOT_BREAK_NESTED_TABLE) != 0
    }

    #[inline]
    pub const fn apply_cell_spacing_to_outer_border(self) -> bool {
        (self.table_flags & Self::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER) != 0
    }

    #[inline]
    pub const fn clamp_cell_margin_to_row_height(self) -> bool {
        (self.table_flags & Self::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT) != 0
    }

    #[inline]
    pub const fn do_not_split_footnote(self) -> bool {
        (self.footnote_flags & Self::FOOTNOTE_DO_NOT_SPLIT) != 0
    }

    #[inline]
    pub const fn place_footnote_at_bottom_of_column(self) -> bool {
        (self.footnote_flags & Self::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN) != 0
    }

    #[inline]
    pub const fn legacy_footnote_spacing(self) -> bool {
        (self.footnote_flags & Self::FOOTNOTE_LEGACY_SPACING) != 0
    }
}

/// Input parameters for exact 4-mode Hancom line-height & baseline calculation (Spec §2.2.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetricsInput {
    /// Maximum resolved font ascent across all runs on the line (px).
    pub font_ascent_px: f64,
    /// Maximum resolved font descent across all runs on the line (px).
    pub font_descent_px: f64,
    /// Font external lineGap contribution (px).
    pub font_line_gap_px: f64,
    /// Maximum nominal font em-size on the line (px).
    pub nominal_font_size_px: f64,
    /// Signed vertical character offset from `CharShape.offset` (positive = raised, negative = lowered, px).
    pub char_offset_px: f64,
    /// Extra ascent overhang from superscripts/accents (px).
    pub overhang_above_px: f64,
    /// Extra descent overhang from subscripts/descenders (px).
    pub overhang_below_px: f64,
    /// Ascent contribution above baseline of any `treat_as_char` inline objects (px).
    pub inline_obj_above_px: f64,
    /// Descent contribution below baseline of any `treat_as_char` inline objects (px).
    pub inline_obj_below_px: f64,
    /// Whether inline objects participate in `Percent` line-height expansion (`affect_line_spacing`).
    pub inline_affect_line_spacing: bool,
    /// Paragraph `LineSpacingKind` (`Percent`, `Fixed`, `BetweenLines`, `AtLeast`).
    pub spacing_kind: LineSpacingKind,
    /// Raw spacing value (`Percent`: integer e.g. `160`; `Fixed`/`BetweenLines`/`AtLeast`: `HwpUnit`).
    pub spacing_value: i32,
    /// Whether `ParaShape.snap_to_grid` is enabled.
    pub snap_to_grid: bool,
    /// Section vertical `line_grid` pitch in CSS pixels (`0.0` = disabled).
    pub line_grid_pitch_px: f64,
    /// Container scope for `do_not_apply_grid_in_*` exemptions.
    pub container_scope: GridContainerScope,
}

impl LineMetricsInput {
    /// Construct a standard horizontal text line input from nominal font size and `ParaShape` spacing.
    pub fn from_font_size(
        font_size_px: f64,
        spacing_kind: LineSpacingKind,
        spacing_value: i32,
    ) -> Self {
        let fs = font_size_px.max(1.0);
        Self {
            font_ascent_px: fs * 0.85,
            font_descent_px: fs * 0.15,
            font_line_gap_px: 0.0,
            nominal_font_size_px: fs,
            char_offset_px: 0.0,
            overhang_above_px: 0.0,
            overhang_below_px: 0.0,
            inline_obj_above_px: 0.0,
            inline_obj_below_px: 0.0,
            inline_affect_line_spacing: true,
            spacing_kind,
            spacing_value,
            snap_to_grid: false,
            line_grid_pitch_px: 0.0,
            container_scope: GridContainerScope::Body,
        }
    }
}

/// Computed vertical line-box geometry (Spec §2.2.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComputedLineBox {
    /// Effective ink height (`max_ascent + max_descent`, px).
    pub ink_height_px: f64,
    /// Line advance before optional `line_grid` quantization (px).
    pub unsnapped_line_height_px: f64,
    /// Final line advance after applying spacing mode and `line_grid` snap (px).
    pub line_height_px: f64,
    /// Distance from top of line box to text baseline (px).
    pub baseline_offset_px: f64,
    /// Number of vertical grid slots occupied (`0` when grid snapping is inactive).
    pub grid_slots_used: u32,
    /// `true` if `line_grid` snapping modified or quantized this line.
    pub snapped_to_grid: bool,
}

/// Exact 4-mode Hancom line-height, baseline, and `line_grid` calculator (Spec §2.2.2).
pub fn compute_line_metrics(input: &LineMetricsInput, compat: CompatFlags) -> ComputedLineBox {
    let nominal_fs = if input.nominal_font_size_px.is_finite() {
        input.nominal_font_size_px.max(1.0)
    } else {
        13.33
    };

    // 1. Resolve base font ascent & descent per `adjust_lineheight_to_font`.
    let (mut max_ascent, mut max_descent) = if compat.adjust_lineheight_to_font() {
        let gap_half = input.font_line_gap_px.max(0.0) * 0.5;
        (
            input.font_ascent_px.max(0.5) + gap_half,
            input.font_descent_px.max(0.0) + gap_half,
        )
    } else {
        // Legacy 1.0-em Hancom fixed-ratio metrics (85% ascent / 15% descent)
        (nominal_fs * 0.85, nominal_fs * 0.15)
    };

    // 2. Apply vertical `CharShape.offset` expansion if enabled in compat flags.
    if compat.extend_lineheight_to_offset() && input.char_offset_px.is_finite() {
        if input.char_offset_px > 0.0 {
            max_ascent += input.char_offset_px;
        } else if input.char_offset_px < 0.0 {
            max_descent += -input.char_offset_px;
        }
    }

    // 3. Apply superscript/subscript/accent overhang unless excluded by compat flags.
    if !compat.exclude_overhang_from_lineheight() {
        max_ascent += input.overhang_above_px.max(0.0);
        max_descent += input.overhang_below_px.max(0.0);
    }

    // 4. Incorporate `treat_as_char` inline object metrics when enabled.
    let use_inline =
        input.inline_affect_line_spacing && !compat.do_not_adjust_line_height_for_inline();
    let eff_ascent = if use_inline {
        max_ascent.max(input.inline_obj_above_px.max(0.0))
    } else {
        max_ascent
    };
    let eff_descent = if use_inline {
        max_descent.max(input.inline_obj_below_px.max(0.0))
    } else {
        max_descent
    };

    let ink_height_px = (eff_ascent + eff_descent).max(1.0);

    // 5. Four Hancom `LineSpacingKind` modes.
    let unsnapped_line_height_px = match input.spacing_kind {
        LineSpacingKind::Percent => {
            let pct = if input.spacing_value <= 0 {
                160.0
            } else {
                (input.spacing_value as f64).clamp(20.0, 2000.0)
            };
            (ink_height_px * (pct / 100.0)).max(1.0)
        }
        LineSpacingKind::Fixed => {
            let v = HwpUnit(input.spacing_value.max(100)).to_px();
            v.max(1.0)
        }
        LineSpacingKind::BetweenLines => {
            let gap = HwpUnit(input.spacing_value.max(0)).to_px();
            (ink_height_px + gap).max(1.0)
        }
        LineSpacingKind::AtLeast => {
            let min_h = HwpUnit(input.spacing_value.max(0)).to_px();
            ink_height_px.max(min_h).max(1.0)
        }
    };

    // 6. Baseline placement inside the unsnapped line box.
    let mut baseline_offset_px = match input.spacing_kind {
        LineSpacingKind::Fixed if unsnapped_line_height_px < ink_height_px => {
            if compat.adjust_baseline_in_fixed_linespacing() {
                unsnapped_line_height_px * (eff_ascent / ink_height_px)
            } else {
                (unsnapped_line_height_px - eff_descent)
                    .max(eff_ascent.min(unsnapped_line_height_px))
            }
        }
        _ => {
            let half_leading = (unsnapped_line_height_px - ink_height_px) * 0.5;
            half_leading + eff_ascent
        }
    };

    // 7. Vertical document `line_grid` quantization (Spec §2.2.2).
    let (line_height_px, grid_slots_used, snapped_to_grid) = if input.snap_to_grid
        && input.line_grid_pitch_px.is_finite()
        && input.line_grid_pitch_px > 0.5
        && !compat.do_not_apply_grid_in(input.container_scope)
    {
        let slots = (unsnapped_line_height_px / input.line_grid_pitch_px)
            .ceil()
            .max(1.0);
        let snapped_h = slots * input.line_grid_pitch_px;
        // Re-center baseline vertically inside snapped grid box.
        baseline_offset_px += (snapped_h - unsnapped_line_height_px) * 0.5;
        (snapped_h, slots as u32, true)
    } else {
        (unsnapped_line_height_px, 0, false)
    };

    ComputedLineBox {
        ink_height_px,
        unsnapped_line_height_px,
        line_height_px,
        baseline_offset_px,
        grid_slots_used,
        snapped_to_grid,
    }
}

/// Quantize an East Asian fullwidth cluster advance to `SectionDef.char_grid` pitch when active.
pub fn snap_char_grid_advance(
    advance_px: f64,
    char_grid_pitch_px: f64,
    snap_to_grid: bool,
    is_easian: bool,
    compat: CompatFlags,
    scope: GridContainerScope,
) -> f64 {
    if !snap_to_grid
        || !is_easian
        || !char_grid_pitch_px.is_finite()
        || char_grid_pitch_px <= 0.5
        || compat.do_not_apply_grid_in(scope)
    {
        return advance_px;
    }
    let slots = (advance_px / char_grid_pitch_px).ceil().max(1.0);
    slots * char_grid_pitch_px
}

/// Compute effective `space_before` honoring `adjust_para_spacing_at_top_of_page`.
#[inline]
pub fn effective_space_before_px(
    space_before_px: f64,
    is_at_top_of_page_or_col: bool,
    after_explicit_page_break: bool,
    compat: CompatFlags,
) -> f64 {
    let raw = space_before_px.max(0.0);
    if is_at_top_of_page_or_col
        && !after_explicit_page_break
        && compat.adjust_para_spacing_at_top_of_page()
    {
        0.0
    } else {
        raw
    }
}

/// Compute effective condensed spacing scale factor honoring `condensed_spacing_legacy`.
#[inline]
pub fn effective_condense_scale(condense_pct: u8, compat: CompatFlags) -> f64 {
    let pct = f64::from(condense_pct.min(75));
    if compat.condensed_spacing_legacy() {
        (1.0 - pct / 100.0).max(0.35)
    } else {
        (1.0 - (pct * 0.85) / 100.0).max(0.4)
    }
}

/// Clamp table cell vertical padding against row height when `clamp_cell_margin_to_row_height` is set.
#[inline]
pub fn clamp_table_cell_margins(
    margin_top_px: f64,
    margin_bottom_px: f64,
    row_height_px: f64,
    compat: CompatFlags,
) -> (f64, f64) {
    let mt = margin_top_px.max(0.0);
    let mb = margin_bottom_px.max(0.0);
    if !compat.clamp_cell_margin_to_row_height() || row_height_px <= 0.0 {
        return (mt, mb);
    }
    let max_pad = (row_height_px * 0.45).max(0.0);
    let sum = mt + mb;
    if sum > max_pad && sum > 1e-6 {
        let scale = max_pad / sum;
        (mt * scale, mb * scale)
    } else {
        (mt, mb)
    }
}

/// Resolve effective header/footer clearance against body margins per compat flags.
#[inline]
pub fn effective_body_vertical_bounds(
    content_y0: f64,
    content_y1: f64,
    header_bottom_y: Option<f64>,
    footer_top_y: Option<f64>,
    compat: CompatFlags,
) -> (f64, f64) {
    if !compat.adjust_header_footer_overlap() || compat.header_footer_overlap_body() {
        return (content_y0, content_y1);
    }
    let y0 = header_bottom_y
        .map(|hb| content_y0.max(hb))
        .unwrap_or(content_y0);
    let y1 = footer_top_y
        .map(|ft| content_y1.min(ft))
        .unwrap_or(content_y1);
    if y1 > y0 + 24.0 {
        (y0, y1)
    } else {
        (content_y0, content_y1)
    }
}

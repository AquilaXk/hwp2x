//! Hancom Version Compatibility & Layout Quirk Engine (`compat_matrix`).
//!
//! Models exact version-by-version layout behavior across the full lineage of Hancom Hangul
//! engines (`HWP 97` through `HWP 2024` and `KS X 6101` OWPML/HWPX):
//! - [`HancomEngineVersion`]: 11 canonical Hancom engine generations with version mapping,
//!   release chronology, and default compatibility presets.
//! - [`QuirkFlags`]: Bit-packed `u64` capability & quirk bitset (48 named quirk flags across
//!   line metrics, tabs/indents, table borders, floats/furniture, and font metrics) with
//!   bidirectional bridging to `HWPTAG_LAYOUT_COMPATIBILITY` / [`CompatFlags`].
//! - [`CompatProfile`] & [`detect_version_profile`]: Automatic document version & quirk
//!   fingerprinting from header version, format, font signatures, paragraph/character features,
//!   and layout diagnostics.
//! - [`line_metrics`]: Deterministic `i32` HWPUNIT (1/7200 in) 4-mode line-height, Hangul/Latin
//!   ascent/descent blending, superscript/subscript grid interaction, empty-paragraph height,
//!   and half-leading rounding solver.
//! - [`tab_indent`]: Full `AutoTabLeft` / `AutoTabRight`, custom Left/Right/Center/Decimal tab
//!   stops, phase-quantized leader glyph placement, list hanging-indent interaction, and
//!   HWP5 vs HWPX 2x margin/indent normalization verifier.
//! - [`table_float_quirks`]: Table border collapse priority, double/triple-line seam offsets,
//!   diagonal cell clearance, nested table-in-cell margin clamping, `treat_as_char` inline
//!   baseline shift, footnote separator geometry, and header/footer overlap solver.
//! - [`font_compat`]: Legacy Hancom font metric & substitution matrix (`바탕`, `함초롬바탕`,
//!   `맑은 고딕`, `굴림`, `돋움`, `궁서`, `휴먼명조`, `신명조`, `HY견고딕`, etc.), synthetic
//!   bold/oblique factors per version, and [`CompatReport`] diffing two engine versions on a
//!   [`Document`].
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time` (fully `wasm32`-safe).

pub mod font_compat;
pub mod line_metrics;
pub mod tab_indent;
pub mod table_float_quirks;

#[cfg(test)]
mod tests;

pub use font_compat::{
    CompatDiffItem, CompatReport, FontCategory, HANCOM_FONT_MATRIX, HancomFontMetricsEntry,
    ResolvedFontCompat, SyntheticStyleFactors, diff_document_versions, estimate_run_width_hwp,
    lookup_hancom_font_metrics, resolve_font_compat, synthetic_style_factors,
};
pub use line_metrics::{
    FontVerticalMetricsHwp, HalfLeadingSplit, InlineRunMetricInput, LineMetricRequest,
    LineMetricSolution, LineSegDeltaReport, ScriptLineRole, SolvedRunPlacement,
    blend_hangul_latin_metrics, compare_with_lineseg, distribute_half_leading, round_div_i64,
    scale_permille, solve_empty_paragraph_height, solve_line_metrics,
    solve_paragraph_metrics_from_model, solve_superscript_subscript_shift,
};
pub use tab_indent::{
    EffectiveTabStop, HangingIndentGeometry, HwpxMarginScaleCheck, LeaderGlyphPattern,
    LeaderPlacement, ResolvedTabTarget, TabSegmentAlignment, TabSourceKind, align_tab_segment,
    audit_document_margin_scaling, collect_effective_tab_stops, compute_leader_placement,
    find_decimal_split_index, resolve_hanging_indent, resolve_next_tab_stop,
    verify_hwp5_hwpx_margin_normalization,
};
pub use table_float_quirks::{
    BorderEdgeSide, BorderResolveInput, BorderSource, CollapsedBorderResult, DiagonalCellClearance,
    DoubleLineGeometry, FootnoteSeparatorLayout, HeaderFooterOverlapSolution,
    InlineObjectBaselineSolution, InlineObjectKind, NestedTableMarginSolution,
    border_style_precedence_rank, clamp_cell_vertical_margins, clamp_nested_table_margins,
    compute_diagonal_cell_clearance, compute_double_line_geometry, resolve_shared_cell_border,
    solve_footnote_separator, solve_header_footer_overlap, solve_treat_as_char_baseline,
};

use crate::model::{
    CompatibleTargetProgram, Document, DocumentFormat, DocumentLossless, DocumentVersion,
    InlineControl, LayoutCompatibility, LineSpacingKind,
};
use crate::renderer::layout_v2::compat::CompatFlags;
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign, BitXor, BitXorAssign, Not};

/// Canonical Hancom Hangul layout engine generations spanning HWP 97 (3.x) through HWP 2024
/// and the Korean national standard KS X 6101 (OWPML / HWPX).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub enum HancomEngineVersion {
    /// Hangul 97 (HWP 3.00 legacy engine, fixed 1.0em metrics & HFT bitmap rounding).
    Hwp97,
    /// Hangul 2002 (HWP 5.0.0.x inaugural CFB/HWP5 engine).
    Hwp2002,
    /// Hangul 2005 (HWP 5.0.1.x, introduced table cell zones & expanded border styles).
    Hwp2005,
    /// Hangul 2007 (HWP 5.0.2.x, classic pre-Hamchorom baseline & 85:15 Hangul em-box).
    Hwp2007,
    /// Hangul 2010 (HWP 5.0.3.x, introduced 함초롬바탕/함초롬돋움 & phase-quantized leaders).
    Hwp2010,
    /// Hangul 2014 (HWP 5.0.4.x–5.0.5.x, font-metric line height & modern border collapse).
    Hwp2014,
    /// Hangul 2018 (HWP 5.1.0.x, refined header/footer push-down & OpenType metrics).
    Hwp2018,
    /// Hangul 2020 (HWP 5.1.0.1+, HWPX parity defaults).
    Hwp2020,
    /// Hangul 2022 (HWP 5.1.1.x, 한컴바탕 default option & refined table-in-cell clamping).
    Hwp2022,
    /// Hangul 2024 (HWP 5.1.1.x / modern HWPX default engine).
    #[default]
    Hwp2024,
    /// KS X 6101 strict OWPML/HWPX standard layout profile.
    HwpxKsX6101,
}

impl HancomEngineVersion {
    /// Complete ordered list of all 11 supported Hancom engine generations.
    pub const ALL: [Self; 11] = [
        Self::Hwp97,
        Self::Hwp2002,
        Self::Hwp2005,
        Self::Hwp2007,
        Self::Hwp2010,
        Self::Hwp2014,
        Self::Hwp2018,
        Self::Hwp2020,
        Self::Hwp2022,
        Self::Hwp2024,
        Self::HwpxKsX6101,
    ];

    /// Human-readable display label for diagnostics and reports.
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Hwp97 => "HWP 97 (3.x)",
            Self::Hwp2002 => "HWP 2002 (5.0.0)",
            Self::Hwp2005 => "HWP 2005 (5.0.1)",
            Self::Hwp2007 => "HWP 2007 (5.0.2)",
            Self::Hwp2010 => "HWP 2010 (5.0.3)",
            Self::Hwp2014 => "HWP 2014 (5.0.4/5.0.5)",
            Self::Hwp2018 => "HWP 2018 (5.1.0)",
            Self::Hwp2020 => "HWP 2020 (5.1.0+)",
            Self::Hwp2022 => "HWP 2022 (5.1.1)",
            Self::Hwp2024 => "HWP 2024 (5.1.1+)",
            Self::HwpxKsX6101 => "HWPX (KS X 6101)",
        }
    }

    /// Approximate release / standard publication year.
    pub const fn release_year(self) -> u16 {
        match self {
            Self::Hwp97 => 1997,
            Self::Hwp2002 => 2002,
            Self::Hwp2005 => 2005,
            Self::Hwp2007 => 2007,
            Self::Hwp2010 => 2010,
            Self::Hwp2014 => 2014,
            Self::Hwp2018 => 2018,
            Self::Hwp2020 => 2020,
            Self::Hwp2022 => 2022,
            Self::Hwp2024 => 2024,
            Self::HwpxKsX6101 => 2021,
        }
    }

    /// Canonical binary/container [`DocumentVersion`] emitted by this engine.
    pub const fn canonical_hwp_version(self) -> DocumentVersion {
        match self {
            Self::Hwp97 => DocumentVersion {
                major: 3,
                minor: 0,
                build: 0,
                revision: 0,
            },
            Self::Hwp2002 => DocumentVersion {
                major: 5,
                minor: 0,
                build: 0,
                revision: 6,
            },
            Self::Hwp2005 => DocumentVersion {
                major: 5,
                minor: 0,
                build: 1,
                revision: 7,
            },
            Self::Hwp2007 => DocumentVersion {
                major: 5,
                minor: 0,
                build: 2,
                revision: 5,
            },
            Self::Hwp2010 => DocumentVersion {
                major: 5,
                minor: 0,
                build: 3,
                revision: 4,
            },
            Self::Hwp2014 => DocumentVersion {
                major: 5,
                minor: 0,
                build: 5,
                revision: 0,
            },
            Self::Hwp2018 => DocumentVersion {
                major: 5,
                minor: 1,
                build: 0,
                revision: 0,
            },
            Self::Hwp2020 => DocumentVersion {
                major: 5,
                minor: 1,
                build: 0,
                revision: 1,
            },
            Self::Hwp2022 => DocumentVersion {
                major: 5,
                minor: 1,
                build: 1,
                revision: 0,
            },
            Self::Hwp2024 => DocumentVersion {
                major: 5,
                minor: 1,
                build: 1,
                revision: 1,
            },
            Self::HwpxKsX6101 => DocumentVersion {
                major: 1,
                minor: 2,
                build: 0,
                revision: 0,
            },
        }
    }

    /// Map a container format + numeric header version to the closest [`HancomEngineVersion`].
    pub const fn from_document_version(format: DocumentFormat, v: DocumentVersion) -> Self {
        match format {
            DocumentFormat::Hwp3 => Self::Hwp97,
            DocumentFormat::Hwpx => {
                if v.major == 1 && v.minor <= 1 {
                    Self::HwpxKsX6101
                } else if v.major == 5 && v.minor == 0 {
                    Self::Hwp2014
                } else if v.major == 5 && v.minor == 1 && v.build == 0 {
                    Self::Hwp2020
                } else {
                    Self::HwpxKsX6101
                }
            }
            DocumentFormat::Hml => {
                if v.major < 2 {
                    Self::Hwp2007
                } else if v.minor <= 8 {
                    Self::Hwp2010
                } else {
                    Self::Hwp2014
                }
            }
            DocumentFormat::Hwp5 => {
                if v.major < 5 {
                    Self::Hwp97
                } else if v.minor == 0 {
                    match v.build {
                        0 => Self::Hwp2002,
                        1 => Self::Hwp2005,
                        2 => Self::Hwp2007,
                        3 => Self::Hwp2010,
                        _ => Self::Hwp2014,
                    }
                } else if v.minor == 1 {
                    match (v.build, v.revision) {
                        (0, 0) => Self::Hwp2018,
                        (0, _) => Self::Hwp2020,
                        (1, 0) => Self::Hwp2022,
                        _ => Self::Hwp2024,
                    }
                } else {
                    Self::Hwp2024
                }
            }
            DocumentFormat::Synthetic => Self::Hwp2024,
        }
    }

    /// Map a declared `HWPTAG_COMPATIBLE_DOCUMENT` target program to an engine generation.
    pub const fn from_compatible_target(target: CompatibleTargetProgram) -> Self {
        match target {
            CompatibleTargetProgram::Hwp2007 => Self::Hwp2007,
            CompatibleTargetProgram::Hwp2010 => Self::Hwp2010,
            CompatibleTargetProgram::MsWord => Self::Hwp2018,
            CompatibleTargetProgram::HwpCurrent | CompatibleTargetProgram::Unknown(_) => {
                Self::Hwp2024
            }
        }
    }

    /// Returns `true` for pre-2014 engines (`Hwp97`..=`Hwp2010`) that predate the full
    /// OpenType font-metric line-box rewrite introduced in HWP 2014.
    pub const fn is_legacy_pre_2014(self) -> bool {
        matches!(
            self,
            Self::Hwp97 | Self::Hwp2002 | Self::Hwp2005 | Self::Hwp2007 | Self::Hwp2010
        )
    }

    /// Returns `true` for HWP 2014 and later engines (including `HwpxKsX6101`).
    pub const fn is_modern_2014_plus(self) -> bool {
        !self.is_legacy_pre_2014()
    }

    /// Returns `true` for engines prior to the HWP 2010 Hamchorom font transition.
    pub const fn is_pre_hamchorom(self) -> bool {
        matches!(
            self,
            Self::Hwp97 | Self::Hwp2002 | Self::Hwp2005 | Self::Hwp2007
        )
    }

    /// Returns `true` when this engine's serialized XML representation uses the OWPML/HWPX
    /// 2x half-unit margin/indent convention (`left`, `right`, `indent` scaled by 2).
    pub const fn uses_hwpx_double_unit_convention(self) -> bool {
        matches!(
            self,
            Self::HwpxKsX6101 | Self::Hwp2020 | Self::Hwp2022 | Self::Hwp2024
        )
    }

    /// Default body typeface shipped with this Hancom version.
    pub const fn default_body_font(self) -> &'static str {
        match self {
            Self::Hwp97 => "신명조",
            Self::Hwp2002 | Self::Hwp2005 | Self::Hwp2007 => "바탕",
            Self::Hwp2010
            | Self::Hwp2014
            | Self::Hwp2018
            | Self::Hwp2020
            | Self::Hwp2022
            | Self::Hwp2024
            | Self::HwpxKsX6101 => "함초롬바탕",
        }
    }

    /// Default tab grid interval in `HwpUnit` (40pt = 4000 HWPUNIT across all versions).
    pub const fn default_tab_interval(self) -> HwpUnit {
        let _ = self;
        HwpUnit::new(4000)
    }

    /// Canonical [`QuirkFlags`] preset for this Hancom engine version.
    pub const fn default_quirks(self) -> QuirkFlags {
        QuirkFlags::for_version(self)
    }

    /// Bridge to the 20-byte `HWPTAG_LAYOUT_COMPATIBILITY` [`CompatFlags`] preset.
    pub const fn default_compat_flags(self) -> CompatFlags {
        self.default_quirks().to_compat_flags()
    }
}

impl fmt::Display for HancomEngineVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

/// Bit-packed 64-bit Hancom layout compatibility quirk bitset.
///
/// Each bit models a concrete, measurable typographic or geometric divergence observed across
/// Hancom Hangul versions (`HWP 97` .. `HWP 2024` and `KS X 6101`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(transparent)]
pub struct QuirkFlags(u64);

impl QuirkFlags {
    /// Empty bitset (no quirk flags active).
    pub const EMPTY: Self = Self(0);

    // ── Domain 1: Line Metrics & Baseline Quirks (bits 0..=11) ───────────────

    /// HWP 97–2007: Use nominal 1.0× em-box height rather than OS/2 `ascent + descent + lineGap`.
    pub const LEGACY_1EM_LINE_HEIGHT: Self = Self(1 << 0);
    /// HWP 2014+: Compute line box from font typographic `ascent + descent + lineGap`.
    pub const FONT_METRIC_LINE_HEIGHT: Self = Self(1 << 1);
    /// HWP 97–2007: Treat Hangul (850‰/150‰) and Latin (800‰/200‰) baselines independently
    /// without cross-inflating Hangul ascent unless Latin strictly exceeds it.
    pub const SEPARATE_CJK_LATIN_BASELINE: Self = Self(1 << 2);
    /// HWP 97–2007: Floor positive half-leading (placing odd 1 HWPUNIT at bottom) instead of
    /// HWP 2014+ top-biased symmetric rounding (`(total + 1) / 2` on top).
    pub const LEGACY_HALF_LEADING_FLOOR: Self = Self(1 << 3);
    /// Allow superscript/subscript baseline shifts to expand the line box ascent/descent.
    pub const SUPERSCRIPT_EXPANDS_LINE_BOX: Self = Self(1 << 4);
    /// When `snap_to_grid` is active, suppress superscript/subscript overhang from bumping
    /// a single-grid-row line into 2 grid pitches (HWP 2014+ default).
    pub const SNAP_TO_GRID_IGNORES_SUPERSCRIPT: Self = Self(1 << 5);
    /// Empty paragraphs derive height from resolved font metrics rather than raw `base_size`.
    pub const EMPTY_PARA_USES_FONT_METRICS: Self = Self(1 << 6);
    /// HWP 97/2002: Trailing empty paragraph inside a table cell collapses to 1.0× base size
    /// ignoring percentage line spacing above 100%.
    pub const EMPTY_PARA_COLLAPSES_IN_CELL: Self = Self(1 << 7);
    /// In `LineSpacingKind::Fixed` when fixed height < glyph height, scale baseline proportionally.
    pub const FIXED_SPACING_CLAMPS_BASELINE: Self = Self(1 << 8);
    /// `LineSpacingKind::BetweenLines` adds spacing to resolved ink height rather than bare em.
    pub const BETWEEN_LINES_USES_TEXT_HEIGHT: Self = Self(1 << 9);
    /// Collapse `ParaShape.space_before` to `0` on the first paragraph of a page or column.
    pub const TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE: Self = Self(1 << 10);
    /// `LineSpacingKind::AtLeast` compares target minimum against font height including lineGap.
    pub const AT_LEAST_RESPECTS_FONT_LINE_GAP: Self = Self(1 << 11);

    // ── Domain 2: Tab Stop & Hanging-Indent Quirks (bits 12..=21) ────────────

    /// HWPX/OWPML stores paragraph `left`, `right`, and `indent` in 2× HWPUNIT half-scale units.
    pub const HWPX_DOUBLE_MARGIN_UNITS: Self = Self(1 << 12);
    /// `TabDef.auto_tab_left` injects an implicit left tab stop at the hanging-indent position.
    pub const AUTO_TAB_LEFT_AT_HANGING_INDENT: Self = Self(1 << 13);
    /// `TabDef.auto_tab_right` injects an implicit right tab stop at `content_width - margin_right`.
    pub const AUTO_TAB_RIGHT_AT_COLUMN_EDGE: Self = Self(1 << 14);
    /// When no explicit stop lies ahead of cursor, advance to next multiple of 40pt (4000 HWPUNIT).
    pub const LEGACY_TAB_DEFAULT_40PT: Self = Self(1 << 15);
    /// Decimal tab stops anchor on `.` (and localized `,` when no period appears in token).
    pub const DECIMAL_TAB_ALIGN_COMMA_AND_DOT: Self = Self(1 << 16);
    /// HWP 2010+: Quantize tab leader dots/dashes to a global column phase grid so consecutive
    /// TOC lines align leader glyphs vertically.
    pub const LEADER_GLYPH_CELL_QUANTIZED: Self = Self(1 << 17);
    /// List (`Number`/`Bullet`/`Outline`) auto-indent overrides `ParaShape.indent` rather than
    /// combining additively.
    pub const LIST_HANGING_OVERRIDES_PARA_INDENT: Self = Self(1 << 18);
    /// HWP 97–2005: Clamp negative hanging outdent so first-line X never goes below `0`.
    pub const OUTDENT_CLAMPED_TO_LEFT_MARGIN: Self = Self(1 << 19);
    /// Tab whose resolved target exceeds right margin wraps to the next line instead of clamping.
    pub const TAB_PAST_RIGHT_MARGIN_WRAPS: Self = Self(1 << 20);
    /// HWP 2002/2007: Re-apply first-line indent after soft line breaks (`Shift+Enter`).
    pub const FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK: Self = Self(1 << 21);

    // ── Domain 3: Table Border & Nested Cell Quirks (bits 22..=31) ───────────

    /// HWP 97–2007: Legacy shared-border precedence (top/left cell wins ties regardless of color).
    pub const LEGACY_TABLE_BORDER_PRECEDENCE: Self = Self(1 << 22);
    /// Table-level `border_fill_id` overrides outer cell edges on the table perimeter when visible.
    pub const TABLE_OUTER_BORDER_WINS_PERIMETER: Self = Self(1 << 23);
    /// Double/SlimThick/Triple borders center symmetrically with half-gap seam outset.
    pub const DOUBLE_BORDER_SEAM_OUTSET: Self = Self(1 << 24);
    /// Diagonal/anti-diagonal cell lines inset inner text padding to prevent stroke collision.
    pub const DIAGONAL_CELL_INSET_PADDING: Self = Self(1 << 25);
    /// Table-in-cell clamps nested table outer margins and width to parent cell inner box.
    pub const NESTED_TABLE_CLAMPS_CELL_MARGIN: Self = Self(1 << 26);
    /// Include `cell_spacing` margin inside the table's outer border frame.
    pub const CELL_SPACING_IN_OUTER_BORDER: Self = Self(1 << 27);
    /// Clamp cell top/bottom padding so inner height never collapses below one minimum text line.
    pub const CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT: Self = Self(1 << 28);
    /// HWP 97/2002: Merged cell shared border inspects only the top-left origin cell.
    pub const LEGACY_MERGED_CELL_BORDER_SPLIT: Self = Self(1 << 29);
    /// HWP 97: A `Solid` border with `width == 0` is treated as invisible rather than 0.1mm hairline.
    pub const ZERO_WIDTH_BORDER_INVISIBLE: Self = Self(1 << 30);
    /// HWP 2005+: `TableZone` style definitions override individual cell border/fill defaults.
    pub const TABLE_ZONE_OVERRIDES_CELL_FILL: Self = Self(1 << 31);

    // ── Domain 4: Inline Objects, Footnotes & Header/Footer Quirks (bits 32..=40)

    /// HWP 2010+: Align `treat_as_char` inline objects bottom-on-baseline (vs bottom-on-descent).
    pub const TREAT_AS_CHAR_BASELINE_BOTTOM: Self = Self(1 << 32);
    /// Shift inline `Equation` objects downward so their math axis aligns with text x-height.
    pub const TREAT_AS_CHAR_EQUATION_CENTER_SHIFT: Self = Self(1 << 33);
    /// Exclude tall `treat_as_char` inline objects from percentage leading multiplication.
    pub const INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING: Self = Self(1 << 34);
    /// Count footnote separator stroke thickness inside `separator_margin_top` rather than adding.
    pub const FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN: Self = Self(1 << 35);
    /// Legacy HWP 97–2007: Use 5cm separator fallback when custom length is zero (vs 1/3 column).
    pub const FOOTNOTE_LEGACY_FIVE_CM_DEFAULT: Self = Self(1 << 36);
    /// HWP 97–2007: Oversized header/footer overlaps body content without moving `content_top`.
    pub const HEADER_FOOTER_OVERLAPS_BODY: Self = Self(1 << 37);
    /// HWP 2014+: Oversized header/footer pushes body `content_top` / `content_bottom` inward.
    pub const HEADER_FOOTER_PUSHES_BODY: Self = Self(1 << 38);
    /// Exempt paragraphs inside header/footer regions from snapping to section `line_grid`.
    pub const HEADER_FOOTER_GRID_EXEMPT: Self = Self(1 << 39);
    /// HWP 97–2007: Footnotes are atomic and never split across consecutive pages.
    pub const FOOTNOTE_ATOMIC_NO_SPLIT: Self = Self(1 << 40);

    // ── Domain 5: Font Metrics & Synthetic Styling Quirks (bits 41..=47) ─────

    /// HWP 97/2002: Round HFT bitmap font metrics to 10-HWPUNIT (0.1pt) increments.
    pub const HFT_BITMAP_METRIC_ROUNDING: Self = Self(1 << 41);
    /// Synthetic (faux) bold widens glyph advance width when no native bold face exists.
    pub const SYNTHETIC_BOLD_WIDENS_ADVANCE: Self = Self(1 << 42);
    /// HWP 97–2007: Synthetic oblique uses legacy 16° shear instead of modern 12° shear.
    pub const SYNTHETIC_OBLIQUE_SHEAR_LEGACY: Self = Self(1 << 43);
    /// HWP 2010+: Default body font metric profile uses `함초롬바탕` instead of `바탕`/`신명조`.
    pub const HAMCHOROM_METRIC_PROFILE: Self = Self(1 << 44);
    /// Default space advance uses font-native `U+0020` width rather than fixed 0.5em.
    pub const USE_FONT_SPACE_BY_DEFAULT: Self = Self(1 << 45);
    /// HWP 2014+: Compress fullwidth CJK opening/closing punctuation advance widths.
    pub const CJK_PROPORTIONAL_PUNCTUATION_COMPRESS: Self = Self(1 << 46);
    /// Enable automatic legacy Hancom font substitution (`신명조`/`휴먼명조`/`HY견고딕` -> modern).
    pub const LEGACY_GULIM_BATANG_SUBSTITUTION: Self = Self(1 << 47);

    /// Construct directly from raw `u64` bits.
    #[inline]
    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Return underlying `u64` bitmask.
    #[inline]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Returns `true` if no quirk bits are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns the number of active quirk flags.
    #[inline]
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// Returns `true` if every bit in `other` is set in `self`.
    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set in `self`.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Set all bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clear all bits in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Set or clear `other` based on `enabled`.
    #[inline]
    pub fn set(&mut self, other: Self, enabled: bool) {
        if enabled {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }

    /// Bitwise union (`self | other`).
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Bitwise intersection (`self & other`).
    #[inline]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// Bits present in `self` but not in `other` (`self & !other`).
    #[inline]
    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Bits present in exactly one of `self` or `other` (`self ^ other`).
    #[inline]
    pub const fn symmetric_difference(self, other: Self) -> Self {
        Self(self.0 ^ other.0)
    }

    /// Canonical version preset for each of the 11 [`HancomEngineVersion`] generations.
    pub const fn for_version(version: HancomEngineVersion) -> Self {
        let common_tabs = Self::AUTO_TAB_LEFT_AT_HANGING_INDENT
            .union(Self::AUTO_TAB_RIGHT_AT_COLUMN_EDGE)
            .union(Self::LEGACY_TAB_DEFAULT_40PT);

        match version {
            HancomEngineVersion::Hwp97 => Self::LEGACY_1EM_LINE_HEIGHT
                .union(Self::SEPARATE_CJK_LATIN_BASELINE)
                .union(Self::LEGACY_HALF_LEADING_FLOOR)
                .union(Self::SUPERSCRIPT_EXPANDS_LINE_BOX)
                .union(Self::EMPTY_PARA_COLLAPSES_IN_CELL)
                .union(common_tabs)
                .union(Self::OUTDENT_CLAMPED_TO_LEFT_MARGIN)
                .union(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK)
                .union(Self::LEGACY_TABLE_BORDER_PRECEDENCE)
                .union(Self::LEGACY_MERGED_CELL_BORDER_SPLIT)
                .union(Self::ZERO_WIDTH_BORDER_INVISIBLE)
                .union(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT)
                .union(Self::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN)
                .union(Self::FOOTNOTE_ATOMIC_NO_SPLIT)
                .union(Self::HEADER_FOOTER_OVERLAPS_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::HFT_BITMAP_METRIC_ROUNDING)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::SYNTHETIC_OBLIQUE_SHEAR_LEGACY)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2002 => Self::LEGACY_1EM_LINE_HEIGHT
                .union(Self::SEPARATE_CJK_LATIN_BASELINE)
                .union(Self::LEGACY_HALF_LEADING_FLOOR)
                .union(Self::SUPERSCRIPT_EXPANDS_LINE_BOX)
                .union(Self::EMPTY_PARA_COLLAPSES_IN_CELL)
                .union(common_tabs)
                .union(Self::OUTDENT_CLAMPED_TO_LEFT_MARGIN)
                .union(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK)
                .union(Self::LEGACY_TABLE_BORDER_PRECEDENCE)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT)
                .union(Self::LEGACY_MERGED_CELL_BORDER_SPLIT)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT)
                .union(Self::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN)
                .union(Self::FOOTNOTE_ATOMIC_NO_SPLIT)
                .union(Self::HEADER_FOOTER_OVERLAPS_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::HFT_BITMAP_METRIC_ROUNDING)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::SYNTHETIC_OBLIQUE_SHEAR_LEGACY)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2005 => Self::LEGACY_1EM_LINE_HEIGHT
                .union(Self::SEPARATE_CJK_LATIN_BASELINE)
                .union(Self::LEGACY_HALF_LEADING_FLOOR)
                .union(Self::SUPERSCRIPT_EXPANDS_LINE_BOX)
                .union(Self::BETWEEN_LINES_USES_TEXT_HEIGHT)
                .union(common_tabs)
                .union(Self::OUTDENT_CLAMPED_TO_LEFT_MARGIN)
                .union(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK)
                .union(Self::LEGACY_TABLE_BORDER_PRECEDENCE)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT)
                .union(Self::TABLE_ZONE_OVERRIDES_CELL_FILL)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT)
                .union(Self::FOOTNOTE_ATOMIC_NO_SPLIT)
                .union(Self::HEADER_FOOTER_OVERLAPS_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::SYNTHETIC_OBLIQUE_SHEAR_LEGACY)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2007 => Self::LEGACY_1EM_LINE_HEIGHT
                .union(Self::SEPARATE_CJK_LATIN_BASELINE)
                .union(Self::LEGACY_HALF_LEADING_FLOOR)
                .union(Self::SUPERSCRIPT_EXPANDS_LINE_BOX)
                .union(Self::BETWEEN_LINES_USES_TEXT_HEIGHT)
                .union(common_tabs)
                .union(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK)
                .union(Self::LEGACY_TABLE_BORDER_PRECEDENCE)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::DIAGONAL_CELL_INSET_PADDING)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT)
                .union(Self::TABLE_ZONE_OVERRIDES_CELL_FILL)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT)
                .union(Self::FOOTNOTE_ATOMIC_NO_SPLIT)
                .union(Self::HEADER_FOOTER_OVERLAPS_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::SYNTHETIC_OBLIQUE_SHEAR_LEGACY)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2010 => Self::FONT_METRIC_LINE_HEIGHT
                .union(Self::FIXED_SPACING_CLAMPS_BASELINE)
                .union(Self::BETWEEN_LINES_USES_TEXT_HEIGHT)
                .union(Self::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE)
                .union(Self::EMPTY_PARA_USES_FONT_METRICS)
                .union(common_tabs)
                .union(Self::LEADER_GLYPH_CELL_QUANTIZED)
                .union(Self::LIST_HANGING_OVERRIDES_PARA_INDENT)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::DIAGONAL_CELL_INSET_PADDING)
                .union(Self::NESTED_TABLE_CLAMPS_CELL_MARGIN)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT)
                .union(Self::TABLE_ZONE_OVERRIDES_CELL_FILL)
                .union(Self::TREAT_AS_CHAR_BASELINE_BOTTOM)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::HEADER_FOOTER_OVERLAPS_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::HAMCHOROM_METRIC_PROFILE)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2014 => Self::FONT_METRIC_LINE_HEIGHT
                .union(Self::SNAP_TO_GRID_IGNORES_SUPERSCRIPT)
                .union(Self::EMPTY_PARA_USES_FONT_METRICS)
                .union(Self::FIXED_SPACING_CLAMPS_BASELINE)
                .union(Self::BETWEEN_LINES_USES_TEXT_HEIGHT)
                .union(Self::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE)
                .union(Self::AT_LEAST_RESPECTS_FONT_LINE_GAP)
                .union(common_tabs)
                .union(Self::LEADER_GLYPH_CELL_QUANTIZED)
                .union(Self::LIST_HANGING_OVERRIDES_PARA_INDENT)
                .union(Self::TAB_PAST_RIGHT_MARGIN_WRAPS)
                .union(Self::TABLE_OUTER_BORDER_WINS_PERIMETER)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::DIAGONAL_CELL_INSET_PADDING)
                .union(Self::NESTED_TABLE_CLAMPS_CELL_MARGIN)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::TABLE_ZONE_OVERRIDES_CELL_FILL)
                .union(Self::TREAT_AS_CHAR_BASELINE_BOTTOM)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING)
                .union(Self::HEADER_FOOTER_PUSHES_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE)
                .union(Self::HAMCHOROM_METRIC_PROFILE)
                .union(Self::CJK_PROPORTIONAL_PUNCTUATION_COMPRESS)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),

            HancomEngineVersion::Hwp2018 => Self::for_version(HancomEngineVersion::Hwp2014)
                .union(Self::DECIMAL_TAB_ALIGN_COMMA_AND_DOT),

            HancomEngineVersion::Hwp2020 => Self::for_version(HancomEngineVersion::Hwp2018)
                .union(Self::HWPX_DOUBLE_MARGIN_UNITS),

            HancomEngineVersion::Hwp2022 => Self::for_version(HancomEngineVersion::Hwp2020)
                .union(Self::USE_FONT_SPACE_BY_DEFAULT),

            HancomEngineVersion::Hwp2024 => Self::for_version(HancomEngineVersion::Hwp2022),

            HancomEngineVersion::HwpxKsX6101 => Self::FONT_METRIC_LINE_HEIGHT
                .union(Self::SNAP_TO_GRID_IGNORES_SUPERSCRIPT)
                .union(Self::EMPTY_PARA_USES_FONT_METRICS)
                .union(Self::FIXED_SPACING_CLAMPS_BASELINE)
                .union(Self::BETWEEN_LINES_USES_TEXT_HEIGHT)
                .union(Self::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE)
                .union(Self::AT_LEAST_RESPECTS_FONT_LINE_GAP)
                .union(Self::HWPX_DOUBLE_MARGIN_UNITS)
                .union(common_tabs)
                .union(Self::DECIMAL_TAB_ALIGN_COMMA_AND_DOT)
                .union(Self::LEADER_GLYPH_CELL_QUANTIZED)
                .union(Self::LIST_HANGING_OVERRIDES_PARA_INDENT)
                .union(Self::TAB_PAST_RIGHT_MARGIN_WRAPS)
                .union(Self::TABLE_OUTER_BORDER_WINS_PERIMETER)
                .union(Self::DOUBLE_BORDER_SEAM_OUTSET)
                .union(Self::DIAGONAL_CELL_INSET_PADDING)
                .union(Self::NESTED_TABLE_CLAMPS_CELL_MARGIN)
                .union(Self::CELL_SPACING_IN_OUTER_BORDER)
                .union(Self::TABLE_ZONE_OVERRIDES_CELL_FILL)
                .union(Self::TREAT_AS_CHAR_BASELINE_BOTTOM)
                .union(Self::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT)
                .union(Self::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING)
                .union(Self::HEADER_FOOTER_PUSHES_BODY)
                .union(Self::HEADER_FOOTER_GRID_EXEMPT)
                .union(Self::HAMCHOROM_METRIC_PROFILE)
                .union(Self::USE_FONT_SPACE_BY_DEFAULT)
                .union(Self::CJK_PROPORTIONAL_PUNCTUATION_COMPRESS)
                .union(Self::LEGACY_GULIM_BATANG_SUBSTITUTION),
        }
    }

    /// Overlay explicit 20-byte `HWPTAG_LAYOUT_COMPATIBILITY` bits on top of a version preset.
    pub fn from_layout_compatibility(
        lc: LayoutCompatibility,
        base_version: HancomEngineVersion,
    ) -> Self {
        let mut flags = Self::for_version(base_version);
        let cf = CompatFlags::from_layout_compatibility(lc);

        if (cf.char_flags & CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT) != 0 {
            flags.insert(Self::FONT_METRIC_LINE_HEIGHT);
            flags.remove(Self::LEGACY_1EM_LINE_HEIGHT);
        }
        if (cf.char_flags & CompatFlags::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING) != 0 {
            flags.insert(Self::FIXED_SPACING_CLAMPS_BASELINE);
        }
        if (cf.char_flags & CompatFlags::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT) != 0 {
            flags.insert(Self::SNAP_TO_GRID_IGNORES_SUPERSCRIPT);
            flags.remove(Self::SUPERSCRIPT_EXPANDS_LINE_BOX);
        }
        if (cf.char_flags & CompatFlags::CHAR_APPLY_FONT_WEIGHT_TO_BOLD) != 0 {
            flags.insert(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE);
        }

        if (cf.para_flags & CompatFlags::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE) != 0 {
            flags.insert(Self::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE);
        }
        if (cf.para_flags & CompatFlags::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER) != 0 {
            flags.insert(Self::HEADER_FOOTER_GRID_EXEMPT);
        }
        if (cf.para_flags & CompatFlags::PARA_ADJUST_HEADER_FOOTER_OVERLAP) != 0 {
            flags.insert(Self::HEADER_FOOTER_PUSHES_BODY);
            flags.remove(Self::HEADER_FOOTER_OVERLAPS_BODY);
        }
        if (cf.para_flags & CompatFlags::PARA_IGNORE_FIRST_LINE_INDENT_ON_WRAP) != 0 {
            flags.remove(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK);
        }

        if (cf.object_flags & CompatFlags::OBJ_ADJUST_BASELINE_TO_BOTTOM) != 0 {
            flags.insert(Self::TREAT_AS_CHAR_BASELINE_BOTTOM);
        }
        if (cf.object_flags & CompatFlags::OBJ_DO_NOT_ADJUST_LINE_HEIGHT_FOR_INLINE) != 0 {
            flags.insert(Self::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING);
        }
        if (cf.object_flags & CompatFlags::OBJ_HEADER_FOOTER_OVERLAP_BODY) != 0 {
            flags.insert(Self::HEADER_FOOTER_OVERLAPS_BODY);
            flags.remove(Self::HEADER_FOOTER_PUSHES_BODY);
        }

        if (cf.table_flags & CompatFlags::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER) != 0 {
            flags.insert(Self::CELL_SPACING_IN_OUTER_BORDER);
        }
        if (cf.table_flags & CompatFlags::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT) != 0 {
            flags.insert(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT);
        }
        if (cf.table_flags & CompatFlags::TABLE_LEGACY_BORDER_PRIORITY) != 0 {
            flags.insert(Self::LEGACY_TABLE_BORDER_PRECEDENCE);
            flags.remove(Self::TABLE_OUTER_BORDER_WINS_PERIMETER);
        }

        if (cf.footnote_flags & CompatFlags::FOOTNOTE_DO_NOT_SPLIT) != 0 {
            flags.insert(Self::FOOTNOTE_ATOMIC_NO_SPLIT);
        }
        if (cf.footnote_flags & CompatFlags::FOOTNOTE_INCLUDE_SEPARATOR_IN_SPACING) != 0 {
            flags.insert(Self::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN);
        }

        flags
    }

    /// Project this `QuirkFlags` bitset into the 20-byte `layout_v2::compat::CompatFlags`.
    pub const fn to_compat_flags(self) -> CompatFlags {
        let mut char_flags = 0u32;
        if self.contains(Self::SYNTHETIC_BOLD_WIDENS_ADVANCE) {
            char_flags |= CompatFlags::CHAR_APPLY_FONT_WEIGHT_TO_BOLD;
        }
        if self.contains(Self::FONT_METRIC_LINE_HEIGHT) {
            char_flags |= CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT;
        }
        if self.contains(Self::FIXED_SPACING_CLAMPS_BASELINE) {
            char_flags |= CompatFlags::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING;
        }
        if self.contains(Self::SNAP_TO_GRID_IGNORES_SUPERSCRIPT) {
            char_flags |= CompatFlags::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT;
        }

        let mut para_flags = CompatFlags::PARA_DO_NOT_APPLY_GRID_IN_TABLE;
        if self.contains(Self::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE) {
            para_flags |= CompatFlags::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE;
        }
        if self.contains(Self::HEADER_FOOTER_GRID_EXEMPT) {
            para_flags |= CompatFlags::PARA_DO_NOT_APPLY_GRID_IN_HEADER_FOOTER;
        }
        if self.contains(Self::HEADER_FOOTER_PUSHES_BODY) {
            para_flags |= CompatFlags::PARA_ADJUST_HEADER_FOOTER_OVERLAP;
        }
        if !self.contains(Self::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK) {
            para_flags |= CompatFlags::PARA_IGNORE_FIRST_LINE_INDENT_ON_WRAP;
        }

        let mut object_flags = 0u32;
        if self.contains(Self::TREAT_AS_CHAR_BASELINE_BOTTOM) {
            object_flags |= CompatFlags::OBJ_ADJUST_BASELINE_TO_BOTTOM;
        }
        if self.contains(Self::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING) {
            object_flags |= CompatFlags::OBJ_DO_NOT_ADJUST_LINE_HEIGHT_FOR_INLINE;
        }
        if self.contains(Self::HEADER_FOOTER_OVERLAPS_BODY) {
            object_flags |= CompatFlags::OBJ_HEADER_FOOTER_OVERLAP_BODY;
        }

        let mut table_flags = 0u32;
        if self.contains(Self::CELL_SPACING_IN_OUTER_BORDER) {
            table_flags |= CompatFlags::TABLE_APPLY_CELL_SPACING_TO_OUTER_BORDER;
        }
        if self.contains(Self::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT) {
            table_flags |= CompatFlags::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT;
        }
        if self.contains(Self::LEGACY_TABLE_BORDER_PRECEDENCE) {
            table_flags |= CompatFlags::TABLE_LEGACY_BORDER_PRIORITY;
        }

        let mut footnote_flags = CompatFlags::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN;
        if self.contains(Self::FOOTNOTE_ATOMIC_NO_SPLIT) {
            footnote_flags |= CompatFlags::FOOTNOTE_DO_NOT_SPLIT;
        }
        if self.contains(Self::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN) {
            footnote_flags |= CompatFlags::FOOTNOTE_INCLUDE_SEPARATOR_IN_SPACING;
        }

        CompatFlags {
            char_flags,
            para_flags,
            object_flags,
            table_flags,
            footnote_flags,
        }
    }

    /// Return canonical names of all active flags in ascending bit order.
    pub fn flag_names(self) -> Vec<&'static str> {
        const NAMED: [(QuirkFlags, &str); 48] = [
            (QuirkFlags::LEGACY_1EM_LINE_HEIGHT, "LEGACY_1EM_LINE_HEIGHT"),
            (
                QuirkFlags::FONT_METRIC_LINE_HEIGHT,
                "FONT_METRIC_LINE_HEIGHT",
            ),
            (
                QuirkFlags::SEPARATE_CJK_LATIN_BASELINE,
                "SEPARATE_CJK_LATIN_BASELINE",
            ),
            (
                QuirkFlags::LEGACY_HALF_LEADING_FLOOR,
                "LEGACY_HALF_LEADING_FLOOR",
            ),
            (
                QuirkFlags::SUPERSCRIPT_EXPANDS_LINE_BOX,
                "SUPERSCRIPT_EXPANDS_LINE_BOX",
            ),
            (
                QuirkFlags::SNAP_TO_GRID_IGNORES_SUPERSCRIPT,
                "SNAP_TO_GRID_IGNORES_SUPERSCRIPT",
            ),
            (
                QuirkFlags::EMPTY_PARA_USES_FONT_METRICS,
                "EMPTY_PARA_USES_FONT_METRICS",
            ),
            (
                QuirkFlags::EMPTY_PARA_COLLAPSES_IN_CELL,
                "EMPTY_PARA_COLLAPSES_IN_CELL",
            ),
            (
                QuirkFlags::FIXED_SPACING_CLAMPS_BASELINE,
                "FIXED_SPACING_CLAMPS_BASELINE",
            ),
            (
                QuirkFlags::BETWEEN_LINES_USES_TEXT_HEIGHT,
                "BETWEEN_LINES_USES_TEXT_HEIGHT",
            ),
            (
                QuirkFlags::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE,
                "TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE",
            ),
            (
                QuirkFlags::AT_LEAST_RESPECTS_FONT_LINE_GAP,
                "AT_LEAST_RESPECTS_FONT_LINE_GAP",
            ),
            (
                QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS,
                "HWPX_DOUBLE_MARGIN_UNITS",
            ),
            (
                QuirkFlags::AUTO_TAB_LEFT_AT_HANGING_INDENT,
                "AUTO_TAB_LEFT_AT_HANGING_INDENT",
            ),
            (
                QuirkFlags::AUTO_TAB_RIGHT_AT_COLUMN_EDGE,
                "AUTO_TAB_RIGHT_AT_COLUMN_EDGE",
            ),
            (
                QuirkFlags::LEGACY_TAB_DEFAULT_40PT,
                "LEGACY_TAB_DEFAULT_40PT",
            ),
            (
                QuirkFlags::DECIMAL_TAB_ALIGN_COMMA_AND_DOT,
                "DECIMAL_TAB_ALIGN_COMMA_AND_DOT",
            ),
            (
                QuirkFlags::LEADER_GLYPH_CELL_QUANTIZED,
                "LEADER_GLYPH_CELL_QUANTIZED",
            ),
            (
                QuirkFlags::LIST_HANGING_OVERRIDES_PARA_INDENT,
                "LIST_HANGING_OVERRIDES_PARA_INDENT",
            ),
            (
                QuirkFlags::OUTDENT_CLAMPED_TO_LEFT_MARGIN,
                "OUTDENT_CLAMPED_TO_LEFT_MARGIN",
            ),
            (
                QuirkFlags::TAB_PAST_RIGHT_MARGIN_WRAPS,
                "TAB_PAST_RIGHT_MARGIN_WRAPS",
            ),
            (
                QuirkFlags::FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK,
                "FIRST_LINE_INDENT_APPLIES_AFTER_SOFT_BREAK",
            ),
            (
                QuirkFlags::LEGACY_TABLE_BORDER_PRECEDENCE,
                "LEGACY_TABLE_BORDER_PRECEDENCE",
            ),
            (
                QuirkFlags::TABLE_OUTER_BORDER_WINS_PERIMETER,
                "TABLE_OUTER_BORDER_WINS_PERIMETER",
            ),
            (
                QuirkFlags::DOUBLE_BORDER_SEAM_OUTSET,
                "DOUBLE_BORDER_SEAM_OUTSET",
            ),
            (
                QuirkFlags::DIAGONAL_CELL_INSET_PADDING,
                "DIAGONAL_CELL_INSET_PADDING",
            ),
            (
                QuirkFlags::NESTED_TABLE_CLAMPS_CELL_MARGIN,
                "NESTED_TABLE_CLAMPS_CELL_MARGIN",
            ),
            (
                QuirkFlags::CELL_SPACING_IN_OUTER_BORDER,
                "CELL_SPACING_IN_OUTER_BORDER",
            ),
            (
                QuirkFlags::CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT,
                "CELL_MARGIN_CLAMPED_TO_ROW_HEIGHT",
            ),
            (
                QuirkFlags::LEGACY_MERGED_CELL_BORDER_SPLIT,
                "LEGACY_MERGED_CELL_BORDER_SPLIT",
            ),
            (
                QuirkFlags::ZERO_WIDTH_BORDER_INVISIBLE,
                "ZERO_WIDTH_BORDER_INVISIBLE",
            ),
            (
                QuirkFlags::TABLE_ZONE_OVERRIDES_CELL_FILL,
                "TABLE_ZONE_OVERRIDES_CELL_FILL",
            ),
            (
                QuirkFlags::TREAT_AS_CHAR_BASELINE_BOTTOM,
                "TREAT_AS_CHAR_BASELINE_BOTTOM",
            ),
            (
                QuirkFlags::TREAT_AS_CHAR_EQUATION_CENTER_SHIFT,
                "TREAT_AS_CHAR_EQUATION_CENTER_SHIFT",
            ),
            (
                QuirkFlags::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING,
                "INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING",
            ),
            (
                QuirkFlags::FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN,
                "FOOTNOTE_SEP_INCLUDED_IN_TOP_MARGIN",
            ),
            (
                QuirkFlags::FOOTNOTE_LEGACY_FIVE_CM_DEFAULT,
                "FOOTNOTE_LEGACY_FIVE_CM_DEFAULT",
            ),
            (
                QuirkFlags::HEADER_FOOTER_OVERLAPS_BODY,
                "HEADER_FOOTER_OVERLAPS_BODY",
            ),
            (
                QuirkFlags::HEADER_FOOTER_PUSHES_BODY,
                "HEADER_FOOTER_PUSHES_BODY",
            ),
            (
                QuirkFlags::HEADER_FOOTER_GRID_EXEMPT,
                "HEADER_FOOTER_GRID_EXEMPT",
            ),
            (
                QuirkFlags::FOOTNOTE_ATOMIC_NO_SPLIT,
                "FOOTNOTE_ATOMIC_NO_SPLIT",
            ),
            (
                QuirkFlags::HFT_BITMAP_METRIC_ROUNDING,
                "HFT_BITMAP_METRIC_ROUNDING",
            ),
            (
                QuirkFlags::SYNTHETIC_BOLD_WIDENS_ADVANCE,
                "SYNTHETIC_BOLD_WIDENS_ADVANCE",
            ),
            (
                QuirkFlags::SYNTHETIC_OBLIQUE_SHEAR_LEGACY,
                "SYNTHETIC_OBLIQUE_SHEAR_LEGACY",
            ),
            (
                QuirkFlags::HAMCHOROM_METRIC_PROFILE,
                "HAMCHOROM_METRIC_PROFILE",
            ),
            (
                QuirkFlags::USE_FONT_SPACE_BY_DEFAULT,
                "USE_FONT_SPACE_BY_DEFAULT",
            ),
            (
                QuirkFlags::CJK_PROPORTIONAL_PUNCTUATION_COMPRESS,
                "CJK_PROPORTIONAL_PUNCTUATION_COMPRESS",
            ),
            (
                QuirkFlags::LEGACY_GULIM_BATANG_SUBSTITUTION,
                "LEGACY_GULIM_BATANG_SUBSTITUTION",
            ),
        ];

        let mut names = Vec::with_capacity(self.count() as usize);
        for &(flag, name) in &NAMED {
            if self.contains(flag) {
                names.push(name);
            }
        }
        names
    }
}

impl BitOr for QuirkFlags {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for QuirkFlags {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for QuirkFlags {
    type Output = Self;
    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for QuirkFlags {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

impl BitXor for QuirkFlags {
    type Output = Self;
    #[inline]
    fn bitxor(self, rhs: Self) -> Self::Output {
        Self(self.0 ^ rhs.0)
    }
}

impl BitXorAssign for QuirkFlags {
    #[inline]
    fn bitxor_assign(&mut self, rhs: Self) {
        self.0 ^= rhs.0;
    }
}

impl Not for QuirkFlags {
    type Output = Self;
    #[inline]
    fn not(self) -> Self::Output {
        Self(!self.0)
    }
}

/// Severity classification for a compatibility diagnostic or version diff finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum CompatSeverity {
    Info,
    Warning,
    Breaking,
}

/// Functional domain of a compatibility diagnostic or version diff finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CompatCategory {
    VersionHeader,
    LineMetrics,
    TabIndent,
    TableBorder,
    FloatAndFurniture,
    FontMetrics,
}

/// Structured compatibility diagnostic emitted during version detection or layout auditing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatDiagnostic {
    pub code: String,
    pub severity: CompatSeverity,
    pub category: CompatCategory,
    pub section_index: Option<usize>,
    pub paragraph_index: Option<usize>,
    pub message: String,
    pub delta_hwpunit: Option<i32>,
    pub affected_quirk: Option<String>,
}

impl CompatDiagnostic {
    pub fn info(
        code: impl Into<String>,
        category: CompatCategory,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: CompatSeverity::Info,
            category,
            section_index: None,
            paragraph_index: None,
            message: message.into(),
            delta_hwpunit: None,
            affected_quirk: None,
        }
    }

    pub fn warning(
        code: impl Into<String>,
        category: CompatCategory,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: CompatSeverity::Warning,
            category,
            section_index: None,
            paragraph_index: None,
            message: message.into(),
            delta_hwpunit: None,
            affected_quirk: None,
        }
    }

    pub fn breaking(
        code: impl Into<String>,
        category: CompatCategory,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity: CompatSeverity::Breaking,
            category,
            section_index: None,
            paragraph_index: None,
            message: message.into(),
            delta_hwpunit: None,
            affected_quirk: None,
        }
    }

    pub fn at_location(mut self, section_idx: usize, para_idx: Option<usize>) -> Self {
        self.section_index = Some(section_idx);
        self.paragraph_index = para_idx;
        self
    }

    pub fn with_delta(mut self, delta_hwpunit: i32) -> Self {
        self.delta_hwpunit = Some(delta_hwpunit);
        self
    }

    pub fn with_quirk(mut self, quirk: impl Into<String>) -> Self {
        self.affected_quirk = Some(quirk.into());
        self
    }
}

/// Individual forensic evidence signal collected by [`detect_version_profile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectionSignal {
    pub source: String,
    pub hinted_version: HancomEngineVersion,
    pub weight: u8,
    pub detail: String,
}

/// Resolved Hancom engine compatibility profile driving every quirk solver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatProfile {
    pub engine_version: HancomEngineVersion,
    pub source_format: DocumentFormat,
    pub document_version: DocumentVersion,
    pub quirks: QuirkFlags,
    pub confidence_percent: u8,
    pub default_body_font: String,
    pub default_tab_interval: HwpUnit,
    pub signals: Vec<DetectionSignal>,
    pub diagnostics: Vec<CompatDiagnostic>,
}

impl Default for CompatProfile {
    fn default() -> Self {
        Self::for_version(HancomEngineVersion::Hwp2024)
    }
}

impl CompatProfile {
    /// Construct a clean canonical profile for an explicit [`HancomEngineVersion`].
    pub fn for_version(version: HancomEngineVersion) -> Self {
        let source_format = match version {
            HancomEngineVersion::Hwp97 => DocumentFormat::Hwp3,
            HancomEngineVersion::HwpxKsX6101 => DocumentFormat::Hwpx,
            _ => DocumentFormat::Hwp5,
        };
        Self {
            engine_version: version,
            source_format,
            document_version: version.canonical_hwp_version(),
            quirks: QuirkFlags::for_version(version),
            confidence_percent: 100,
            default_body_font: version.default_body_font().to_string(),
            default_tab_interval: version.default_tab_interval(),
            signals: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    /// Return a copy with `flag` enabled.
    pub fn with_quirk(mut self, flag: QuirkFlags) -> Self {
        self.quirks.insert(flag);
        self
    }

    /// Return a copy with `flag` disabled.
    pub fn without_quirk(mut self, flag: QuirkFlags) -> Self {
        self.quirks.remove(flag);
        self
    }

    /// Check whether `flag` is active in this profile.
    #[inline]
    pub const fn has_quirk(&self, flag: QuirkFlags) -> bool {
        self.quirks.contains(flag)
    }

    /// Compute `(only_in_self, only_in_other)` quirk differences against another profile.
    pub const fn diff_quirks(&self, other: &Self) -> (QuirkFlags, QuirkFlags) {
        (
            self.quirks.difference(other.quirks),
            other.quirks.difference(self.quirks),
        )
    }

    /// Build a profile from a full [`DocumentLossless`] envelope, honoring explicit
    /// `HWPTAG_COMPATIBLE_DOCUMENT` / `HWPTAG_LAYOUT_COMPATIBILITY` records when present.
    pub fn from_lossless(lossless: &DocumentLossless) -> Self {
        let mut profile = detect_version_profile(&lossless.document);
        if let Some(compat_doc) = &lossless.doc_info_ext.compatible_document {
            let target_ver = HancomEngineVersion::from_compatible_target(compat_doc.target_program);
            profile.signals.push(DetectionSignal {
                source: "HWPTAG_COMPATIBLE_DOCUMENT".to_string(),
                hinted_version: target_ver,
                weight: 95,
                detail: format!(
                    "Explicit target program {:?} -> {}",
                    compat_doc.target_program, target_ver
                ),
            });
            profile.engine_version = target_ver;
            profile.quirks = match compat_doc.layout_compatibility {
                Some(lc) => QuirkFlags::from_layout_compatibility(lc, target_ver),
                None => QuirkFlags::for_version(target_ver),
            };
            profile.confidence_percent = 98;
        } else if let Some(lc) = lossless.provenance.layout_compatibility {
            profile.quirks = QuirkFlags::from_layout_compatibility(lc, profile.engine_version);
            profile.confidence_percent = profile.confidence_percent.max(95);
        }
        profile
    }
}

/// Fingerprint a [`Document`] to determine its originating Hancom engine version, active
/// [`QuirkFlags`], confidence score, evidence signals, and compatibility diagnostics.
pub fn detect_version_profile(doc: &Document) -> CompatProfile {
    let mut signals: Vec<DetectionSignal> = Vec::new();
    let mut diagnostics: Vec<CompatDiagnostic> = Vec::new();

    // 1. Primary signal: container format + header version
    let header_version = HancomEngineVersion::from_document_version(doc.format, doc.version);
    let header_weight: u8 = match doc.format {
        DocumentFormat::Hwp3 => 95,
        DocumentFormat::Hwp5 => 85,
        DocumentFormat::Hwpx => 80,
        DocumentFormat::Hml => 70,
        DocumentFormat::Synthetic => 60,
    };
    signals.push(DetectionSignal {
        source: "DocumentHeader".to_string(),
        hinted_version: header_version,
        weight: header_weight,
        detail: format!("format={:?}, version={}", doc.format, doc.version),
    });

    // 2. Font table fingerprint (함초롬 = 2010+, 신명조/휴먼명조/HY = 97..2007, 맑은 고딕 = 2014+, 한컴바탕 = 2022+)
    let mut has_hamchorom = false;
    let mut has_hancom_modern = false;
    let mut has_legacy_batang_myeongjo = false;
    let mut has_malgun = false;
    let mut has_hft_font = false;
    let mut primary_font_name: Option<String> = None;

    for face in &doc.doc_info.fonts {
        if primary_font_name.is_none() && !face.name.trim().is_empty() {
            primary_font_name = Some(face.name.clone());
        }
        if matches!(face.font_type, crate::model::FontType::Hft) {
            has_hft_font = true;
        }
        let lower = face.name.to_lowercase();
        if lower.contains("함초롬") || lower.contains("hcr ") {
            has_hamchorom = true;
        }
        if lower.contains("한컴바탕") || lower.contains("한컴돋움") || lower.contains("hancom")
        {
            has_hancom_modern = true;
        }
        if lower.contains("신명조")
            || lower.contains("휴먼명조")
            || lower.contains("hy견고딕")
            || lower.contains("hy신명조")
            || lower == "바탕"
            || lower == "batang"
            || lower == "굴림"
            || lower == "gulim"
        {
            has_legacy_batang_myeongjo = true;
        }
        if lower.contains("맑은 고딕") || lower.contains("malgun") {
            has_malgun = true;
        }
    }

    if has_hft_font {
        signals.push(DetectionSignal {
            source: "FontType::Hft".to_string(),
            hinted_version: HancomEngineVersion::Hwp2002,
            weight: 45,
            detail: "Document declares legacy HFT bitmap/vector font type".to_string(),
        });
        diagnostics.push(
            CompatDiagnostic::warning(
                "COMPAT_HFT_FONT",
                CompatCategory::FontMetrics,
                "Legacy HFT font face detected; applying 0.1pt metric rounding and substitution",
            )
            .with_quirk("HFT_BITMAP_METRIC_ROUNDING"),
        );
    }

    if has_hancom_modern {
        signals.push(DetectionSignal {
            source: "FontSignature::HancomModern".to_string(),
            hinted_version: HancomEngineVersion::Hwp2022,
            weight: 30,
            detail: "Modern 한컴바탕/한컴돋움 typeface present".to_string(),
        });
    } else if has_hamchorom {
        signals.push(DetectionSignal {
            source: "FontSignature::Hamchorom".to_string(),
            hinted_version: HancomEngineVersion::Hwp2010,
            weight: 25,
            detail: "함초롬 (HCR) typeface introduced in HWP 2010+ present".to_string(),
        });
    } else if has_legacy_batang_myeongjo && !has_malgun {
        signals.push(DetectionSignal {
            source: "FontSignature::LegacyKorean".to_string(),
            hinted_version: HancomEngineVersion::Hwp2007,
            weight: 30,
            detail: "Pre-2010 바탕/신명조/휴먼명조/HY typeface profile without 함초롬".to_string(),
        });
    }

    // 3. ParaShape & CharShape feature probes
    let mut uses_at_least = false;
    let mut uses_font_line_height = false;
    let mut uses_border_connect = false;
    let mut uses_auto_space = false;
    let mut has_hwpx_char_provenance = false;

    for ps in &doc.doc_info.para_shapes {
        if matches!(ps.line_spacing_kind, LineSpacingKind::AtLeast) {
            uses_at_least = true;
        }
        if ps.font_line_height {
            uses_font_line_height = true;
        }
        if ps.border_connect {
            uses_border_connect = true;
        }
        if ps.auto_space_ea_en || ps.auto_space_ea_num {
            uses_auto_space = true;
        }
        if ps.unit_provenance.is_some() {
            has_hwpx_char_provenance = true;
        }
    }

    let mut uses_kerning = false;
    let mut uses_font_space = false;
    let mut uses_char_border = false;
    for cs in &doc.doc_info.char_shapes {
        if cs.use_kerning {
            uses_kerning = true;
        }
        if cs.use_font_space {
            uses_font_space = true;
        }
        if cs.border_fill_id.is_some() {
            uses_char_border = true;
        }
    }

    if uses_at_least {
        signals.push(DetectionSignal {
            source: "ParaShape::AtLeast".to_string(),
            hinted_version: HancomEngineVersion::Hwp2007,
            weight: 20,
            detail: "LineSpacingKind::AtLeast requires HWP 5.0.2.5+ (HWP 2007 or newer)"
                .to_string(),
        });
        if matches!(
            header_version,
            HancomEngineVersion::Hwp97
                | HancomEngineVersion::Hwp2002
                | HancomEngineVersion::Hwp2005
        ) {
            diagnostics.push(
                CompatDiagnostic::warning(
                    "COMPAT_AT_LEAST_IN_LEGACY",
                    CompatCategory::LineMetrics,
                    format!(
                        "Header reports {} but document uses LineSpacingKind::AtLeast (introduced in HWP 2007)",
                        header_version
                    ),
                )
                .with_quirk("AT_LEAST_RESPECTS_FONT_LINE_GAP"),
            );
        }
    }

    if uses_font_line_height {
        signals.push(DetectionSignal {
            source: "ParaShape::font_line_height".to_string(),
            hinted_version: HancomEngineVersion::Hwp2014,
            weight: 25,
            detail: "Explicit font-based line-height flag enabled".to_string(),
        });
    }

    if uses_char_border {
        signals.push(DetectionSignal {
            source: "CharShape::border_fill_id".to_string(),
            hinted_version: HancomEngineVersion::Hwp2007,
            weight: 15,
            detail: "Character-level border_fill_id requires HWP 5.0.2.1+".to_string(),
        });
    }

    if uses_kerning || uses_font_space {
        signals.push(DetectionSignal {
            source: "CharShape::OpenTypeFlags".to_string(),
            hinted_version: HancomEngineVersion::Hwp2014,
            weight: 20,
            detail: format!(
                "use_kerning={}, use_font_space={}",
                uses_kerning, uses_font_space
            ),
        });
    }

    if has_hwpx_char_provenance {
        signals.push(DetectionSignal {
            source: "ParaShape::HwpUnitCharProvenance".to_string(),
            hinted_version: HancomEngineVersion::HwpxKsX6101,
            weight: 35,
            detail: "HWPX <hp:switch> CHAR/HWPUNIT provenance detected".to_string(),
        });
    }

    if uses_border_connect {
        signals.push(DetectionSignal {
            source: "ParaShape::border_connect".to_string(),
            hinted_version: HancomEngineVersion::Hwp2005,
            weight: 10,
            detail: "Paragraph border connection flag active".to_string(),
        });
    }

    if uses_auto_space {
        signals.push(DetectionSignal {
            source: "ParaShape::auto_space".to_string(),
            hinted_version: HancomEngineVersion::Hwp2007,
            weight: 10,
            detail: "East-Asian / Latin or numeric auto-spacing enabled".to_string(),
        });
    }

    // 4. Resolve effective engine version combining header anchor and feature signals
    let resolved_version = resolve_version_from_signals(
        doc.format,
        header_version,
        has_hamchorom,
        has_legacy_batang_myeongjo,
        has_hancom_modern,
        uses_font_line_height,
    );

    let mut quirks = QuirkFlags::for_version(resolved_version);

    // Apply document-specific quirk refinements discovered during scan
    if has_hft_font {
        quirks.insert(QuirkFlags::HFT_BITMAP_METRIC_ROUNDING);
    }
    if uses_font_line_height {
        quirks.insert(QuirkFlags::FONT_METRIC_LINE_HEIGHT);
        quirks.remove(QuirkFlags::LEGACY_1EM_LINE_HEIGHT);
    }
    if uses_font_space {
        quirks.insert(QuirkFlags::USE_FONT_SPACE_BY_DEFAULT);
    }
    if matches!(doc.format, DocumentFormat::Hwpx) {
        quirks.insert(QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS);
    }

    // 5. Structural layout risk diagnostics across sections
    let mut table_count = 0usize;
    let mut footnote_count = 0usize;

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        if (!sec.headers.is_empty() || !sec.footers.is_empty())
            && quirks.contains(QuirkFlags::HEADER_FOOTER_OVERLAPS_BODY)
        {
            diagnostics.push(
                CompatDiagnostic::info(
                    "COMPAT_HF_OVERLAP_LEGACY",
                    CompatCategory::FloatAndFurniture,
                    format!(
                        "{} allows oversized headers/footers to overlap body content rather than pushing content_top",
                        resolved_version
                    ),
                )
                .at_location(sec_idx, None)
                .with_quirk("HEADER_FOOTER_OVERLAPS_BODY"),
            );
        }
        for (para_idx, para) in sec.paragraphs.iter().enumerate() {
            for run in &para.runs {
                if let Some(ctrl) = &run.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            table_count += 1;
                            let nested = tbl
                                .rows
                                .iter()
                                .flat_map(|r| r.cells.iter())
                                .map(|c| c.nested_tables().count())
                                .sum::<usize>();
                            if nested > 0 {
                                diagnostics.push(
                                    CompatDiagnostic::info(
                                        "COMPAT_NESTED_TABLE",
                                        CompatCategory::TableBorder,
                                        format!(
                                            "Nested table(s) ({nested}) inside table {} subject to version-dependent cell margin clamping",
                                            tbl.id
                                        ),
                                    )
                                    .at_location(sec_idx, Some(para_idx))
                                    .with_quirk("NESTED_TABLE_CLAMPS_CELL_MARGIN"),
                                );
                            }
                        }
                        InlineControl::Footnote(_) => {
                            footnote_count += 1;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    if table_count > 0 && quirks.contains(QuirkFlags::LEGACY_TABLE_BORDER_PRECEDENCE) {
        diagnostics.push(
            CompatDiagnostic::info(
                "COMPAT_LEGACY_TABLE_BORDER",
                CompatCategory::TableBorder,
                format!(
                    "Detected {table_count} table(s) under legacy {} cell-first border precedence",
                    resolved_version
                ),
            )
            .with_quirk("LEGACY_TABLE_BORDER_PRECEDENCE"),
        );
    }

    if footnote_count > 0 && quirks.contains(QuirkFlags::FOOTNOTE_ATOMIC_NO_SPLIT) {
        diagnostics.push(
            CompatDiagnostic::info(
                "COMPAT_FOOTNOTE_ATOMIC",
                CompatCategory::FloatAndFurniture,
                format!(
                    "Detected {footnote_count} footnote(s) under atomic non-splitting {} rules",
                    resolved_version
                ),
            )
            .with_quirk("FOOTNOTE_ATOMIC_NO_SPLIT"),
        );
    }

    let confidence_percent = compute_detection_confidence(doc.format, &signals, resolved_version);
    let default_body_font =
        primary_font_name.unwrap_or_else(|| resolved_version.default_body_font().to_string());

    CompatProfile {
        engine_version: resolved_version,
        source_format: doc.format,
        document_version: doc.version,
        quirks,
        confidence_percent,
        default_body_font,
        default_tab_interval: resolved_version.default_tab_interval(),
        signals,
        diagnostics,
    }
}

fn resolve_version_from_signals(
    format: DocumentFormat,
    header_version: HancomEngineVersion,
    has_hamchorom: bool,
    has_legacy_batang_myeongjo: bool,
    has_hancom_modern: bool,
    uses_font_line_height: bool,
) -> HancomEngineVersion {
    match format {
        DocumentFormat::Hwp3 => HancomEngineVersion::Hwp97,
        DocumentFormat::Hwpx => {
            if has_hancom_modern {
                HancomEngineVersion::Hwp2024
            } else {
                header_version
            }
        }
        DocumentFormat::Hwp5 => {
            // Respect explicit HWP5 build version, refining ambiguous 5.0.x or 5.1.x cases
            if (header_version == HancomEngineVersion::Hwp2007 && has_hamchorom
                || header_version == HancomEngineVersion::Hwp2010)
                && uses_font_line_height
            {
                HancomEngineVersion::Hwp2014
            } else if header_version == HancomEngineVersion::Hwp2020 && has_hancom_modern {
                HancomEngineVersion::Hwp2022
            } else {
                header_version
            }
        }
        DocumentFormat::Hml => {
            if has_legacy_batang_myeongjo && !has_hamchorom {
                HancomEngineVersion::Hwp2007
            } else if uses_font_line_height {
                HancomEngineVersion::Hwp2014
            } else {
                header_version
            }
        }
        DocumentFormat::Synthetic => {
            if has_legacy_batang_myeongjo && !has_hamchorom && !uses_font_line_height {
                HancomEngineVersion::Hwp2007
            } else {
                HancomEngineVersion::Hwp2024
            }
        }
    }
}

fn compute_detection_confidence(
    format: DocumentFormat,
    signals: &[DetectionSignal],
    resolved: HancomEngineVersion,
) -> u8 {
    let base: u32 = match format {
        DocumentFormat::Hwp3 => 94,
        DocumentFormat::Hwp5 => 88,
        DocumentFormat::Hwpx => 90,
        DocumentFormat::Hml => 76,
        DocumentFormat::Synthetic => 70,
    };
    let mut bonus = 0u32;
    let mut penalty = 0u32;
    for sig in signals.iter().skip(1) {
        if sig.hinted_version == resolved
            || sig.hinted_version.is_modern_2014_plus() == resolved.is_modern_2014_plus()
        {
            bonus += 3;
        } else {
            penalty += 4;
        }
    }
    base.saturating_add(bonus)
        .saturating_sub(penalty)
        .clamp(40, 99) as u8
}

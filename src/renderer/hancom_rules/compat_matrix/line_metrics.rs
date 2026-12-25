//! Exact Hancom Version-by-Version Line-Height & Baseline Solver (`line_metrics`).
//!
//! Computes deterministic integer `i32` HWPUNIT (1/7200 inch = 100 HWPUNIT/pt) vertical line
//! geometry across all 11 Hancom engine generations (`HWP 97` through `HWP 2024` & `KS X 6101`):
//! - All 4 `LineSpacingKind` modes (`Percent`, `Fixed`, `BetweenLines`, `AtLeast`).
//! - HWP 97–2007 1.0em + 85:15 Hangul/Latin ascent/descent mixing vs HWP 2014+ OS/2 font-metric
//!   typographic envelope blending.
//! - `snap_to_grid` interaction with superscript/subscript overhang (single-row clamping vs
//!   2-row expansion).
//! - Empty-paragraph height rules (body vs legacy table-cell collapse).
//! - Deterministic `i32`/`i64` half-leading distribution (HWP 97–2007 floor vs HWP 2014+
//!   top-biased symmetric rounding) and HWP 5.0 `PARA_LINE_SEG` delta auditing.

use crate::model::{
    CharShape, Document, InlineControl, LineSeg, LineSpacingKind, ParaVerticalAlign, Paragraph,
    ScriptGroup,
};
use crate::renderer::hancom_rules::compat_matrix::font_compat::lookup_hancom_font_metrics;
use crate::renderer::hancom_rules::compat_matrix::{
    CompatProfile, HancomEngineVersion, QuirkFlags,
};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

/// Dominant script role observed on a line for CJK/Latin baseline blending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ScriptLineRole {
    #[default]
    Hangul,
    Latin,
    Hanja,
    Japanese,
    Symbol,
    Mixed,
}

impl ScriptLineRole {
    /// Convert a [`ScriptGroup`] into a [`ScriptLineRole`].
    pub const fn from_script_group(group: ScriptGroup) -> Self {
        match group {
            ScriptGroup::Hangul => Self::Hangul,
            ScriptGroup::Latin => Self::Latin,
            ScriptGroup::Hanja => Self::Hanja,
            ScriptGroup::Japanese => Self::Japanese,
            ScriptGroup::Symbol | ScriptGroup::Other | ScriptGroup::User => Self::Symbol,
        }
    }

    /// Returns `true` for East Asian square em-box scripts.
    pub const fn is_cjk(self) -> bool {
        matches!(self, Self::Hangul | Self::Hanja | Self::Japanese)
    }
}

/// Resolved font vertical metrics scaled to deterministic integer `i32` HWPUNITs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontVerticalMetricsHwp {
    /// Em-square size in HWPUNIT (e.g., 10pt = `1000`).
    pub em_hwp: i32,
    /// Typographic ascent above baseline in HWPUNIT (positive).
    pub ascent_hwp: i32,
    /// Typographic descent below baseline in HWPUNIT (positive magnitude).
    pub descent_hwp: i32,
    /// External leading / OS/2 `sTypoLineGap` in HWPUNIT (non-negative).
    pub line_gap_hwp: i32,
    /// Lowercase x-height in HWPUNIT.
    pub x_height_hwp: i32,
    /// Uppercase cap-height in HWPUNIT.
    pub cap_height_hwp: i32,
    /// CJK ascent ratio in permille (e.g., `850` for HWP 2007, `880` for 함초롬바탕).
    pub cjk_ascent_ratio_permille: i32,
    /// Latin ascent ratio in permille (e.g., `800` for classic Latin).
    pub latin_ascent_ratio_permille: i32,
}

impl FontVerticalMetricsHwp {
    /// Build classic Hancom HWP 97–2007 85:15 em-box metrics for a given em size.
    pub fn legacy_85_15(em_size: HwpUnit) -> Self {
        let em = em_size.raw().max(1);
        let ascent = scale_permille(em, 850);
        let descent = em.saturating_sub(ascent).max(1);
        Self {
            em_hwp: em,
            ascent_hwp: ascent,
            descent_hwp: descent,
            line_gap_hwp: 0,
            x_height_hwp: scale_permille(em, 500),
            cap_height_hwp: scale_permille(em, 720),
            cjk_ascent_ratio_permille: 850,
            latin_ascent_ratio_permille: 800,
        }
    }

    /// Build modern HWP 2010+/2014+ `함초롬바탕` typographic metrics for a given em size.
    pub fn modern_hamchorom(em_size: HwpUnit) -> Self {
        let em = em_size.raw().max(1);
        let ascent = scale_permille(em, 880);
        let descent = scale_permille(em, 120).max(1);
        let line_gap = scale_permille(em, 150);
        Self {
            em_hwp: em,
            ascent_hwp: ascent,
            descent_hwp: descent,
            line_gap_hwp: line_gap,
            x_height_hwp: scale_permille(em, 520),
            cap_height_hwp: scale_permille(em, 740),
            cjk_ascent_ratio_permille: 880,
            latin_ascent_ratio_permille: 815,
        }
    }

    /// Build metrics from permille ratios and an em size in HWPUNIT.
    pub fn from_permille(
        em_size: HwpUnit,
        ascent_permille: i32,
        descent_permille: i32,
        line_gap_permille: i32,
        x_height_permille: i32,
        cap_height_permille: i32,
    ) -> Self {
        let em = em_size.raw().max(1);
        Self {
            em_hwp: em,
            ascent_hwp: scale_permille(em, ascent_permille).max(1),
            descent_hwp: scale_permille(em, descent_permille).max(0),
            line_gap_hwp: scale_permille(em, line_gap_permille).max(0),
            x_height_hwp: scale_permille(em, x_height_permille).max(0),
            cap_height_hwp: scale_permille(em, cap_height_permille).max(0),
            cjk_ascent_ratio_permille: ascent_permille,
            latin_ascent_ratio_permille: (ascent_permille - 60).clamp(650, 900),
        }
    }

    /// Total ink height (`ascent_hwp + descent_hwp`).
    #[inline]
    pub const fn ink_height(self) -> i32 {
        self.ascent_hwp.saturating_add(self.descent_hwp)
    }

    /// Total typographic line box including external leading (`ascent + descent + line_gap`).
    #[inline]
    pub const fn full_line_box_height(self) -> i32 {
        self.ink_height().saturating_add(self.line_gap_hwp)
    }
}

/// Metric input describing a single run (or inline `treat_as_char` object) on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineRunMetricInput {
    pub base_size: HwpUnit,
    pub script: ScriptGroup,
    pub rel_size_percent: u8,
    pub char_offset_percent: i8,
    pub superscript: bool,
    pub subscript: bool,
    pub font_metrics: Option<FontVerticalMetricsHwp>,
    pub inline_object_height: Option<HwpUnit>,
    pub inline_object_descent: HwpUnit,
}

impl Default for InlineRunMetricInput {
    fn default() -> Self {
        Self {
            base_size: HwpUnit::new(1000),
            script: ScriptGroup::Hangul,
            rel_size_percent: 100,
            char_offset_percent: 0,
            superscript: false,
            subscript: false,
            font_metrics: None,
            inline_object_height: None,
            inline_object_descent: HwpUnit::ZERO,
        }
    }
}

impl InlineRunMetricInput {
    /// Create a plain text run for a script and font size.
    pub fn text(base_size: HwpUnit, script: ScriptGroup) -> Self {
        Self {
            base_size,
            script,
            ..Self::default()
        }
    }

    /// Construct from a [`CharShape`], target [`ScriptGroup`], and optional resolved font metrics.
    pub fn from_char_shape(
        cs: &CharShape,
        script: ScriptGroup,
        font_metrics: Option<FontVerticalMetricsHwp>,
    ) -> Self {
        Self {
            base_size: cs.base_size,
            script,
            rel_size_percent: cs.rel_size_for_script(script).max(1),
            char_offset_percent: cs.offset_for_script(script),
            superscript: cs.superscript,
            subscript: cs.subscript,
            font_metrics,
            inline_object_height: None,
            inline_object_descent: HwpUnit::ZERO,
        }
    }

    /// Create an inline `treat_as_char` object run (picture, equation, or inline table).
    pub fn inline_object(base_size: HwpUnit, height: HwpUnit, descent: HwpUnit) -> Self {
        Self {
            base_size,
            script: ScriptGroup::Other,
            inline_object_height: Some(height),
            inline_object_descent: descent,
            ..Self::default()
        }
    }
}

/// Complete line-metric calculation request for [`solve_line_metrics`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineMetricRequest {
    pub runs: Vec<InlineRunMetricInput>,
    pub line_spacing_kind: LineSpacingKind,
    pub line_spacing_value: i32,
    pub vertical_align: ParaVerticalAlign,
    pub snap_to_grid: bool,
    pub line_grid_pitch: HwpUnit,
    pub font_line_height: bool,
    pub is_empty_paragraph: bool,
    pub empty_para_base_size: HwpUnit,
    pub in_table_cell: bool,
    pub in_header_footer: bool,
    pub at_page_or_column_top: bool,
    pub space_before: HwpUnit,
    pub space_after: HwpUnit,
}

impl Default for LineMetricRequest {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            line_spacing_kind: LineSpacingKind::Percent,
            line_spacing_value: 160,
            vertical_align: ParaVerticalAlign::Baseline,
            snap_to_grid: false,
            line_grid_pitch: HwpUnit::ZERO,
            font_line_height: false,
            is_empty_paragraph: false,
            empty_para_base_size: HwpUnit::new(1000),
            in_table_cell: false,
            in_header_footer: false,
            at_page_or_column_top: false,
            space_before: HwpUnit::ZERO,
            space_after: HwpUnit::ZERO,
        }
    }
}

/// Exact integer split of net leading into top and bottom half-leading components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HalfLeadingSplit {
    pub top_leading: HwpUnit,
    pub bottom_leading: HwpUnit,
    pub total_leading: HwpUnit,
}

/// Solved vertical coordinates for an individual run within the solved line box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SolvedRunPlacement {
    pub run_index: usize,
    pub effective_size: HwpUnit,
    pub ascent: HwpUnit,
    pub descent: HwpUnit,
    /// Distance from line top to this run's baseline.
    pub baseline_y: HwpUnit,
    /// Distance from line top to this run's top edge.
    pub glyph_top_y: HwpUnit,
    /// Distance from line top to this run's bottom edge.
    pub glyph_bottom_y: HwpUnit,
    /// Vertical baseline displacement from primary line baseline (negative = raised).
    pub script_shift: HwpUnit,
}

/// Complete deterministic `i32` HWPUNIT vertical line layout solution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineMetricSolution {
    /// Total vertical line advance in HWPUNIT (including leading and grid snap).
    pub line_height: HwpUnit,
    /// Net ink/text box height (`max_ascent + max_descent`).
    pub text_height: HwpUnit,
    /// Distance from line top to primary text baseline.
    pub baseline_distance: HwpUnit,
    /// Net leading (`line_height - text_height`).
    pub line_spacing_gap: HwpUnit,
    pub half_leading: HalfLeadingSplit,
    pub max_ascent: HwpUnit,
    pub max_descent: HwpUnit,
    pub effective_space_before: HwpUnit,
    pub effective_space_after: HwpUnit,
    pub dominant_script: ScriptLineRole,
    pub snapped_to_grid: bool,
    pub grid_lines_consumed: u32,
    pub was_empty_paragraph: bool,
    pub run_placements: Vec<SolvedRunPlacement>,
}

/// Parity audit report comparing a [`LineMetricSolution`] against a stored HWP 5.0 [`LineSeg`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineSegDeltaReport {
    pub line_height_delta: i32,
    pub text_height_delta: i32,
    pub baseline_delta: i32,
    pub spacing_delta: i32,
    pub within_one_pt_tolerance: bool,
    pub exact_match: bool,
}

/// Deterministic integer round-half-away-from-zero division (`num / den`), clamped to `i32`.
///
/// Guarantees bit-identical results across x86_64, ARM64, and `wasm32` targets without any
/// floating-point rounding drift.
#[inline]
pub const fn round_div_i64(num: i64, den: i64) -> i32 {
    if den == 0 {
        return 0;
    }
    let (n, d) = if den < 0 {
        (num.saturating_neg(), den.saturating_neg())
    } else {
        (num, den)
    };
    let half = d / 2;
    let q = if n >= 0 {
        n.saturating_add(half) / d
    } else {
        n.saturating_sub(half) / d
    };
    if q > i32::MAX as i64 {
        i32::MAX
    } else if q < i32::MIN as i64 {
        i32::MIN
    } else {
        q as i32
    }
}

/// Scale `value` by `permille / 1000` with deterministic integer half-away-from-zero rounding.
#[inline]
pub const fn scale_permille(value: i32, permille: i32) -> i32 {
    round_div_i64((value as i64) * (permille as i64), 1000)
}

/// Round a raw HWPUNIT value to the nearest 10-HWPUNIT (0.1pt) grid when HFT bitmap rounding
/// is active (HWP 97 / HWP 2002).
#[inline]
const fn apply_hft_rounding(raw_hwp: i32, quirks: QuirkFlags) -> i32 {
    if quirks.contains(QuirkFlags::HFT_BITMAP_METRIC_ROUNDING) {
        round_div_i64(raw_hwp as i64, 10).saturating_mul(10)
    } else {
        raw_hwp
    }
}

/// Distribute `total_leading` into deterministic integer top and bottom half-leading values.
///
/// Invariant: `split.top_leading.raw() + split.bottom_leading.raw() == total_leading`.
/// - HWP 97–2007 (`LEGACY_HALF_LEADING_FLOOR`): floor division (`div_euclid(2)`) puts the
///   odd 1 HWPUNIT remainder into `bottom_leading` (e.g., `+5 -> top=2, bottom=3`).
/// - HWP 2010+/2014+: top-biased symmetric split puts the odd 1 HWPUNIT into `top_leading`
///   for positive leading (e.g., `+5 -> top=3, bottom=2`) and balances negative leading
///   conservatively (`-5 -> top=-2, bottom=-3`).
pub const fn distribute_half_leading(total_leading: i32, quirks: QuirkFlags) -> HalfLeadingSplit {
    let top = if quirks.contains(QuirkFlags::LEGACY_HALF_LEADING_FLOOR) {
        total_leading.div_euclid(2)
    } else if total_leading >= 0 {
        total_leading.saturating_add(1) / 2
    } else {
        total_leading / 2
    };
    let bottom = total_leading.saturating_sub(top);
    HalfLeadingSplit {
        top_leading: HwpUnit::new(top),
        bottom_leading: HwpUnit::new(bottom),
        total_leading: HwpUnit::new(total_leading),
    }
}

/// Blend Hangul/CJK ascent & descent with Latin ascent & descent according to engine quirks.
///
/// - Under `SEPARATE_CJK_LATIN_BASELINE` (HWP 97–2007): Hangul em-box anchors the line;
///   Latin descenders undergo mild optical damping (`80%` of excess) so mixed Korean+English
///   paragraphs keep classic tight Hancom 2007 pagination.
/// - Under modern HWP 2010+/2014+: full typographic envelope `max(ascent)` and `max(descent)`.
pub const fn blend_hangul_latin_metrics(
    cjk_ascent: i32,
    cjk_descent: i32,
    latin_ascent: i32,
    latin_descent: i32,
    quirks: QuirkFlags,
) -> (i32, i32) {
    if quirks.contains(QuirkFlags::SEPARATE_CJK_LATIN_BASELINE) {
        let ascent = if latin_ascent > cjk_ascent {
            latin_ascent
        } else {
            cjk_ascent
        };
        let descent = if latin_descent > cjk_descent {
            let excess = latin_descent.saturating_sub(cjk_descent);
            cjk_descent.saturating_add(round_div_i64((excess as i64) * 80, 100))
        } else {
            cjk_descent
        };
        (ascent, descent)
    } else {
        let ascent = if cjk_ascent >= latin_ascent {
            cjk_ascent
        } else {
            latin_ascent
        };
        let descent = if cjk_descent >= latin_descent {
            cjk_descent
        } else {
            latin_descent
        };
        (ascent, descent)
    }
}

/// Compute `(scaled_size_hwp, baseline_shift_hwp)` for superscript or subscript runs.
///
/// Negative `baseline_shift_hwp` raises the glyph above the primary baseline (superscript);
/// positive `baseline_shift_hwp` lowers it below the primary baseline (subscript).
pub const fn solve_superscript_subscript_shift(
    base_size_hwp: i32,
    is_superscript: bool,
    is_subscript: bool,
    version: HancomEngineVersion,
) -> (i32, i32) {
    let base = if base_size_hwp < 1 { 1 } else { base_size_hwp };
    if !is_superscript && !is_subscript {
        return (base, 0);
    }
    let (scale_pm, sup_shift_pm, sub_shift_pm) = if version.is_pre_hamchorom() {
        // HWP 97–2007: 60% size, -35% sup raise, +16% sub drop
        (600, -350, 160)
    } else {
        // HWP 2010–2024 & KS X 6101: 58% size, -33% sup raise, +14% sub drop
        (580, -330, 140)
    };
    let scaled = scale_permille(base, scale_pm);
    let scaled_clamped = if scaled < 1 { 1 } else { scaled };
    let shift = if is_superscript {
        scale_permille(base, sup_shift_pm)
    } else {
        scale_permille(base, sub_shift_pm)
    };
    (scaled_clamped, shift)
}

/// Compute vertical metrics for an empty paragraph (zero text runs and zero inline controls).
///
/// Handles three distinct Hancom version regimes:
/// 1. Legacy table-cell collapse (`EMPTY_PARA_COLLAPSES_IN_CELL` in HWP 97/2002): ignores
///    percentage line spacing above 100% inside table cells, locking height to 1.0× em.
/// 2. HWP 2005–2007 (`LEGACY_1EM_LINE_HEIGHT`): applies `LineSpacingKind` to bare 1.0em with
///    classic 85:15 ascent/descent split.
/// 3. HWP 2010–2024 (`EMPTY_PARA_USES_FONT_METRICS`): applies `LineSpacingKind` to resolved
///    font typographic box (`ascent + descent + lineGap`).
pub fn solve_empty_paragraph_height(
    base_size: HwpUnit,
    line_spacing_kind: LineSpacingKind,
    line_spacing_value: i32,
    in_table_cell: bool,
    font_metrics: Option<FontVerticalMetricsHwp>,
    profile: &CompatProfile,
) -> LineMetricSolution {
    let quirks = profile.quirks;
    let em = base_size.raw().max(100);
    let metrics = font_metrics.unwrap_or_else(|| default_metrics_for_profile(base_size, profile));

    let (ascent, descent, basis_for_percent, line_gap) =
        if quirks.contains(QuirkFlags::EMPTY_PARA_USES_FONT_METRICS) {
            (
                metrics.ascent_hwp,
                metrics.descent_hwp,
                metrics.full_line_box_height(),
                metrics.line_gap_hwp,
            )
        } else {
            let legacy = FontVerticalMetricsHwp::legacy_85_15(HwpUnit::new(em));
            (legacy.ascent_hwp, legacy.descent_hwp, em, 0)
        };

    let text_height = ascent.saturating_add(descent).max(1);
    let raw_line_height = if in_table_cell
        && quirks.contains(QuirkFlags::EMPTY_PARA_COLLAPSES_IN_CELL)
        && matches!(line_spacing_kind, LineSpacingKind::Percent)
    {
        let clamped_pct = line_spacing_value.clamp(10, 100);
        round_div_i64(i64::from(em) * i64::from(clamped_pct), 100).max(1)
    } else {
        compute_mode_line_height(
            line_spacing_kind,
            line_spacing_value,
            basis_for_percent,
            text_height,
            em,
            line_gap,
            quirks,
        )
    };

    let line_height = apply_hft_rounding(raw_line_height, quirks).max(1);
    let total_leading = line_height.saturating_sub(text_height);
    let half_leading = distribute_half_leading(total_leading, quirks);
    let baseline_distance = compute_primary_baseline(
        line_height,
        text_height,
        ascent,
        half_leading,
        line_spacing_kind,
        quirks,
    );

    LineMetricSolution {
        line_height: HwpUnit::new(line_height),
        text_height: HwpUnit::new(text_height),
        baseline_distance: HwpUnit::new(baseline_distance),
        line_spacing_gap: HwpUnit::new(total_leading),
        half_leading,
        max_ascent: HwpUnit::new(ascent),
        max_descent: HwpUnit::new(descent),
        effective_space_before: HwpUnit::ZERO,
        effective_space_after: HwpUnit::ZERO,
        dominant_script: ScriptLineRole::Hangul,
        snapped_to_grid: false,
        grid_lines_consumed: 0,
        was_empty_paragraph: true,
        run_placements: Vec::new(),
    }
}

/// Solve full vertical line geometry and per-run baseline placements in deterministic `i32` HWPUNITs.
pub fn solve_line_metrics(req: &LineMetricRequest, profile: &CompatProfile) -> LineMetricSolution {
    let quirks = profile.quirks;
    let effective_space_before = if req.at_page_or_column_top
        && quirks.contains(QuirkFlags::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE)
    {
        HwpUnit::ZERO
    } else {
        req.space_before
    };
    let effective_space_after = req.space_after;

    // Empty paragraph fast-path (preserving grid snap and paragraph spacing)
    if req.is_empty_paragraph || req.runs.is_empty() {
        let mut sol = solve_empty_paragraph_height(
            req.empty_para_base_size,
            req.line_spacing_kind,
            req.line_spacing_value,
            req.in_table_cell,
            None,
            profile,
        );
        sol.effective_space_before = effective_space_before;
        sol.effective_space_after = effective_space_after;
        let base_lh = sol.line_height.raw();
        apply_vertical_grid_snap(&mut sol, req, base_lh, quirks);
        return sol;
    }

    // Determine whether font-metric line-height mode is active for this request
    let use_font_metrics = req.font_line_height
        || (quirks.contains(QuirkFlags::FONT_METRIC_LINE_HEIGHT)
            && !quirks.contains(QuirkFlags::LEGACY_1EM_LINE_HEIGHT));

    let mut has_cjk = false;
    let mut has_latin = false;
    let mut cjk_max_ascent = 0i32;
    let mut cjk_max_descent = 0i32;
    let mut latin_max_ascent = 0i32;
    let mut latin_max_descent = 0i32;
    let mut other_max_ascent = 0i32;
    let mut other_max_descent = 0i32;

    let mut max_em_size = 0i32;
    let mut max_font_box_no_sup = 0i32;
    let mut max_line_gap = 0i32;
    let mut max_text_only_ascent_no_sup = 0i32;
    let mut max_text_only_descent_no_sup = 0i32;
    let mut max_inline_obj_ascent = 0i32;
    let mut max_inline_obj_descent = 0i32;
    let mut has_inline_object = false;

    let mut run_intermediates: Vec<RunIntermediate> = Vec::with_capacity(req.runs.len());

    for (idx, run) in req.runs.iter().enumerate() {
        let rel_em = round_div_i64(
            i64::from(run.base_size.raw().max(1)) * i64::from(run.rel_size_percent.max(1)),
            100,
        )
        .max(1);
        max_em_size = max_em_size.max(rel_em);

        if let Some(obj_h) = run.inline_object_height {
            has_inline_object = true;
            let obj_h_raw = obj_h.raw().max(1);
            let obj_desc = if quirks.contains(QuirkFlags::TREAT_AS_CHAR_BASELINE_BOTTOM) {
                run.inline_object_descent.raw().max(0)
            } else {
                // Pre-2010 legacy: bottom aligned to text descent line
                let fallback_desc = scale_permille(rel_em, 150);
                run.inline_object_descent.raw().max(fallback_desc)
            };
            let obj_asc = obj_h_raw.saturating_sub(obj_desc).max(0);
            max_inline_obj_ascent = max_inline_obj_ascent.max(obj_asc);
            max_inline_obj_descent = max_inline_obj_descent.max(obj_desc);
            run_intermediates.push(RunIntermediate {
                run_index: idx,
                effective_size: obj_h_raw,
                ascent: obj_asc,
                descent: obj_desc,
                script_shift: 0,
            });
            continue;
        }

        let (eff_size, sup_sub_shift) = solve_superscript_subscript_shift(
            rel_em,
            run.superscript,
            run.subscript,
            profile.engine_version,
        );
        // Explicit CharShape.char_offset_percent shifts baseline (positive = up in Hancom -> negative Y)
        let explicit_offset_shift =
            -round_div_i64(i64::from(rel_em) * i64::from(run.char_offset_percent), 100);
        let total_shift = sup_sub_shift.saturating_add(explicit_offset_shift);

        let role = ScriptLineRole::from_script_group(run.script);
        let base_metrics = run.font_metrics.unwrap_or_else(|| {
            if use_font_metrics {
                FontVerticalMetricsHwp::modern_hamchorom(HwpUnit::new(eff_size))
            } else {
                FontVerticalMetricsHwp::legacy_85_15(HwpUnit::new(eff_size))
            }
        });

        let (raw_asc, raw_desc, raw_gap) = if use_font_metrics {
            let asc = if base_metrics.em_hwp > 0 && base_metrics.em_hwp != eff_size {
                round_div_i64(
                    i64::from(base_metrics.ascent_hwp) * i64::from(eff_size),
                    i64::from(base_metrics.em_hwp),
                )
            } else {
                base_metrics.ascent_hwp
            };
            let desc = if base_metrics.em_hwp > 0 && base_metrics.em_hwp != eff_size {
                round_div_i64(
                    i64::from(base_metrics.descent_hwp) * i64::from(eff_size),
                    i64::from(base_metrics.em_hwp),
                )
            } else {
                base_metrics.descent_hwp
            };
            let gap = if base_metrics.em_hwp > 0 && base_metrics.em_hwp != eff_size {
                round_div_i64(
                    i64::from(base_metrics.line_gap_hwp) * i64::from(eff_size),
                    i64::from(base_metrics.em_hwp),
                )
            } else {
                base_metrics.line_gap_hwp
            };
            (asc.max(1), desc.max(0), gap.max(0))
        } else {
            // Legacy 1.0em metrics: 850:150 for CJK, 800:200 for Latin
            let ratio = if role.is_cjk() { 850 } else { 800 };
            let asc = scale_permille(eff_size, ratio).max(1);
            let desc = eff_size.saturating_sub(asc).max(0);
            (asc, desc, 0)
        };

        max_line_gap = max_line_gap.max(raw_gap);

        // Unshifted metrics (for snap_to_grid when SNAP_TO_GRID_IGNORES_SUPERSCRIPT is set)
        let unshifted_metrics = if run.superscript || run.subscript {
            let unshifted_base = run.font_metrics.unwrap_or_else(|| {
                if use_font_metrics {
                    FontVerticalMetricsHwp::modern_hamchorom(HwpUnit::new(rel_em))
                } else {
                    FontVerticalMetricsHwp::legacy_85_15(HwpUnit::new(rel_em))
                }
            });
            (
                unshifted_base.ascent_hwp,
                unshifted_base.descent_hwp,
                unshifted_base.full_line_box_height(),
            )
        } else {
            (
                raw_asc,
                raw_desc,
                raw_asc.saturating_add(raw_desc).saturating_add(raw_gap),
            )
        };
        max_text_only_ascent_no_sup = max_text_only_ascent_no_sup.max(unshifted_metrics.0);
        max_text_only_descent_no_sup = max_text_only_descent_no_sup.max(unshifted_metrics.1);
        max_font_box_no_sup = max_font_box_no_sup.max(unshifted_metrics.2);

        // Apply superscript/subscript & offset expansion if quirk allows
        let expands_box = (!run.superscript && !run.subscript)
            || quirks.contains(QuirkFlags::SUPERSCRIPT_EXPANDS_LINE_BOX);
        let eff_asc = if expands_box {
            raw_asc.saturating_sub(total_shift).max(raw_asc)
        } else {
            raw_asc
        };
        let eff_desc = if expands_box {
            raw_desc.saturating_add(total_shift).max(raw_desc)
        } else {
            raw_desc
        };

        if role.is_cjk() {
            has_cjk = true;
            cjk_max_ascent = cjk_max_ascent.max(eff_asc);
            cjk_max_descent = cjk_max_descent.max(eff_desc);
        } else if matches!(role, ScriptLineRole::Latin) {
            has_latin = true;
            latin_max_ascent = latin_max_ascent.max(eff_asc);
            latin_max_descent = latin_max_descent.max(eff_desc);
        } else {
            other_max_ascent = other_max_ascent.max(eff_asc);
            other_max_descent = other_max_descent.max(eff_desc);
        }

        run_intermediates.push(RunIntermediate {
            run_index: idx,
            effective_size: eff_size,
            ascent: raw_asc,
            descent: raw_desc,
            script_shift: total_shift,
        });
    }

    // Blend CJK and Latin metrics per version rule
    let (blended_asc, blended_desc) = if has_cjk && has_latin {
        blend_hangul_latin_metrics(
            cjk_max_ascent,
            cjk_max_descent,
            latin_max_ascent,
            latin_max_descent,
            quirks,
        )
    } else if has_cjk {
        (cjk_max_ascent, cjk_max_descent)
    } else if has_latin {
        (latin_max_ascent, latin_max_descent)
    } else {
        (other_max_ascent, other_max_descent)
    };

    let (text_only_ascent, text_only_descent) = if has_cjk || has_latin || other_max_ascent > 0 {
        (
            blended_asc.max(other_max_ascent).max(1),
            blended_desc.max(other_max_descent).max(0),
        )
    } else {
        let fallback = default_metrics_for_profile(HwpUnit::new(max_em_size.max(1)), profile);
        max_line_gap = max_line_gap.max(fallback.line_gap_hwp);
        (fallback.ascent_hwp.max(1), fallback.descent_hwp.max(0))
    };
    let max_ascent = text_only_ascent.max(max_inline_obj_ascent);
    let max_descent = text_only_descent.max(max_inline_obj_descent);
    let text_height = max_ascent.saturating_add(max_descent).max(1);

    let dominant_script = if has_cjk && has_latin {
        ScriptLineRole::Mixed
    } else if has_cjk {
        ScriptLineRole::Hangul
    } else if has_latin {
        ScriptLineRole::Latin
    } else {
        ScriptLineRole::Symbol
    };

    // Basis height for Percent line spacing depends on version (1.0em vs font ascent+descent+lineGap)
    let text_only_height = text_only_ascent.saturating_add(text_only_descent).max(1);
    let basis_for_percent = if use_font_metrics {
        if has_inline_object
            && quirks.contains(QuirkFlags::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING)
        {
            text_only_height.saturating_add(max_line_gap)
        } else {
            text_height.saturating_add(max_line_gap)
        }
    } else if has_inline_object
        && quirks.contains(QuirkFlags::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING)
    {
        max_em_size.max(1)
    } else {
        max_em_size.max(text_height)
    };

    let mut raw_line_height = compute_mode_line_height(
        req.line_spacing_kind,
        req.line_spacing_value,
        basis_for_percent,
        text_height,
        max_em_size.max(1),
        max_line_gap,
        quirks,
    );

    // When inline objects are excluded from percentage leading, add excess object overhang directly
    if has_inline_object
        && matches!(req.line_spacing_kind, LineSpacingKind::Percent)
        && quirks.contains(QuirkFlags::INLINE_OBJECT_EXCLUDED_FROM_PERCENT_LEADING)
    {
        let obj_overhang = text_height.saturating_sub(text_only_height).max(0);
        raw_line_height = raw_line_height.saturating_add(obj_overhang);
    }

    // Compute unsuperscripted candidate line height for snap_to_grid check
    let unsuperscripted_text_height = max_text_only_ascent_no_sup
        .saturating_add(max_text_only_descent_no_sup)
        .max(1);
    let unsuperscripted_basis = if use_font_metrics {
        max_font_box_no_sup.max(unsuperscripted_text_height)
    } else {
        max_em_size.max(1)
    };
    let unsuperscripted_line_height = compute_mode_line_height(
        req.line_spacing_kind,
        req.line_spacing_value,
        unsuperscripted_basis,
        unsuperscripted_text_height,
        max_em_size.max(1),
        max_line_gap,
        quirks,
    );

    let line_height = apply_hft_rounding(raw_line_height, quirks).max(1);
    let total_leading = line_height.saturating_sub(text_height);
    let half_leading = distribute_half_leading(total_leading, quirks);
    let baseline_distance = compute_primary_baseline(
        line_height,
        text_height,
        max_ascent,
        half_leading,
        req.line_spacing_kind,
        quirks,
    );

    let mut solution = LineMetricSolution {
        line_height: HwpUnit::new(line_height),
        text_height: HwpUnit::new(text_height),
        baseline_distance: HwpUnit::new(baseline_distance),
        line_spacing_gap: HwpUnit::new(total_leading),
        half_leading,
        max_ascent: HwpUnit::new(max_ascent),
        max_descent: HwpUnit::new(max_descent),
        effective_space_before,
        effective_space_after,
        dominant_script,
        snapped_to_grid: false,
        grid_lines_consumed: 0,
        was_empty_paragraph: false,
        run_placements: Vec::with_capacity(run_intermediates.len()),
    };

    // Apply document line_grid snapping (honoring container exemptions & superscript quirk)
    let grid_height_probe = if quirks.contains(QuirkFlags::SNAP_TO_GRID_IGNORES_SUPERSCRIPT) {
        unsuperscripted_line_height
    } else {
        line_height
    };
    apply_vertical_grid_snap(&mut solution, req, grid_height_probe, quirks);

    // Resolve per-run baselines under ParaVerticalAlign (Baseline / Top / Center / Bottom)
    let final_baseline = solution.baseline_distance.raw();
    let content_top = solution.half_leading.top_leading.raw();
    let content_bottom = content_top.saturating_add(solution.text_height.raw());

    for inter in run_intermediates {
        let run_baseline_y = match req.vertical_align {
            ParaVerticalAlign::Baseline => final_baseline.saturating_add(inter.script_shift),
            ParaVerticalAlign::Top => content_top
                .saturating_add(inter.ascent)
                .saturating_add(inter.script_shift),
            ParaVerticalAlign::Center => {
                let run_h = inter.ascent.saturating_add(inter.descent);
                let top_off = (solution.text_height.raw().saturating_sub(run_h)) / 2;
                content_top
                    .saturating_add(top_off)
                    .saturating_add(inter.ascent)
                    .saturating_add(inter.script_shift)
            }
            ParaVerticalAlign::Bottom => content_bottom
                .saturating_sub(inter.descent)
                .saturating_add(inter.script_shift),
        };
        let glyph_top_y = run_baseline_y.saturating_sub(inter.ascent);
        let glyph_bottom_y = run_baseline_y.saturating_add(inter.descent);

        solution.run_placements.push(SolvedRunPlacement {
            run_index: inter.run_index,
            effective_size: HwpUnit::new(inter.effective_size),
            ascent: HwpUnit::new(inter.ascent),
            descent: HwpUnit::new(inter.descent),
            baseline_y: HwpUnit::new(run_baseline_y),
            glyph_top_y: HwpUnit::new(glyph_top_y),
            glyph_bottom_y: HwpUnit::new(glyph_bottom_y),
            script_shift: HwpUnit::new(inter.script_shift),
        });
    }

    solution
}

/// Compare a solved [`LineMetricSolution`] against a stored HWP 5.0 [`LineSeg`] entry.
pub fn compare_with_lineseg(solution: &LineMetricSolution, seg: &LineSeg) -> LineSegDeltaReport {
    let line_height_delta = solution
        .line_height
        .raw()
        .saturating_sub(seg.line_height.raw());
    let text_height_delta = solution
        .text_height
        .raw()
        .saturating_sub(seg.text_height.raw());
    let baseline_delta = solution
        .baseline_distance
        .raw()
        .saturating_sub(seg.baseline_distance.raw());
    let spacing_delta = solution
        .line_spacing_gap
        .raw()
        .saturating_sub(seg.line_spacing.raw());

    let exact_match = line_height_delta == 0
        && text_height_delta == 0
        && baseline_delta == 0
        && spacing_delta == 0;
    // 1.0 pt = 100 HWPUNIT tolerance
    let within_one_pt_tolerance = line_height_delta.abs() <= 100
        && text_height_delta.abs() <= 100
        && baseline_delta.abs() <= 100;

    LineSegDeltaReport {
        line_height_delta,
        text_height_delta,
        baseline_delta,
        spacing_delta,
        within_one_pt_tolerance,
        exact_match,
    }
}

/// Build a [`LineMetricRequest`] directly from a model [`Document`] + [`Paragraph`] and solve it.
pub fn solve_paragraph_metrics_from_model(
    doc: &Document,
    para: &Paragraph,
    profile: &CompatProfile,
    line_grid: HwpUnit,
    in_table_cell: bool,
) -> LineMetricSolution {
    let ps = doc.doc_info.para_shape(para.para_shape_id);
    let mut runs = Vec::new();
    let mut first_base_size = HwpUnit::new(1000);

    for (idx, run) in para.runs.iter().enumerate() {
        let cs = doc.doc_info.char_shape(run.char_shape_id);
        if idx == 0 {
            first_base_size = cs.base_size;
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Picture(pic) if pic.treat_as_char => {
                    runs.push(InlineRunMetricInput::inline_object(
                        cs.base_size,
                        pic.height,
                        HwpUnit::ZERO,
                    ));
                }
                InlineControl::Equation(eq) if eq.treat_as_char => {
                    let h = if eq.height.raw() > 0 {
                        eq.height
                    } else {
                        HwpUnit::new(scale_permille(eq.base_size.raw().max(1000), 1400))
                    };
                    let desc = scale_permille(h.raw(), 250);
                    runs.push(InlineRunMetricInput::inline_object(
                        cs.base_size,
                        h,
                        HwpUnit::new(desc),
                    ));
                }
                InlineControl::Table(_) => {
                    // Block tables manage their own row heights and outer margins rather than
                    // multiplying total multi-row table height by paragraph percent line-spacing.
                }
                InlineControl::Shape(sh) if sh.treat_as_char => {
                    runs.push(InlineRunMetricInput::inline_object(
                        cs.base_size,
                        sh.height,
                        HwpUnit::ZERO,
                    ));
                }
                _ => {}
            }
        }
        if !run.text.is_empty() {
            let mut saw_hangul = false;
            let mut saw_latin = false;
            let mut saw_hanja = false;
            for ch in run.text.chars() {
                match ScriptGroup::classify_char(ch) {
                    ScriptGroup::Hangul => saw_hangul = true,
                    ScriptGroup::Latin => saw_latin = true,
                    ScriptGroup::Hanja => saw_hanja = true,
                    _ => {}
                }
            }
            let emit_script = |script: ScriptGroup, out: &mut Vec<InlineRunMetricInput>| {
                let face_name = doc.doc_info.font_name(cs.font_id_for_script(script));
                let font_metrics = lookup_hancom_font_metrics(face_name).map(|entry| {
                    FontVerticalMetricsHwp::from_permille(
                        cs.base_size,
                        entry.ascent_permille,
                        entry.descent_permille,
                        entry.line_gap_permille,
                        entry.x_height_permille,
                        entry.cap_height_permille,
                    )
                });
                out.push(InlineRunMetricInput::from_char_shape(
                    &cs,
                    script,
                    font_metrics,
                ));
            };
            if saw_hangul {
                emit_script(ScriptGroup::Hangul, &mut runs);
            }
            if saw_latin {
                emit_script(ScriptGroup::Latin, &mut runs);
            }
            if saw_hanja {
                emit_script(ScriptGroup::Hanja, &mut runs);
            }
            if !saw_hangul && !saw_latin && !saw_hanja {
                emit_script(ScriptGroup::Hangul, &mut runs);
            }
        }
    }

    let req = LineMetricRequest {
        runs,
        line_spacing_kind: ps.line_spacing_kind,
        line_spacing_value: ps.line_spacing_value,
        vertical_align: ps.vertical_align,
        snap_to_grid: ps.snap_to_grid,
        line_grid_pitch: line_grid,
        font_line_height: ps.font_line_height,
        is_empty_paragraph: para.should_omit_hwp5_para_text(),
        empty_para_base_size: first_base_size,
        in_table_cell,
        in_header_footer: false,
        at_page_or_column_top: false,
        space_before: ps.space_before,
        space_after: ps.space_after,
    };

    solve_line_metrics(&req, profile)
}

// ── Internal helpers ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct RunIntermediate {
    run_index: usize,
    effective_size: i32,
    ascent: i32,
    descent: i32,
    script_shift: i32,
}

fn default_metrics_for_profile(
    base_size: HwpUnit,
    profile: &CompatProfile,
) -> FontVerticalMetricsHwp {
    if profile.has_quirk(QuirkFlags::HAMCHOROM_METRIC_PROFILE) {
        FontVerticalMetricsHwp::modern_hamchorom(base_size)
    } else {
        FontVerticalMetricsHwp::legacy_85_15(base_size)
    }
}

const fn compute_mode_line_height(
    kind: LineSpacingKind,
    value: i32,
    basis_for_percent: i32,
    text_height: i32,
    max_em_size: i32,
    line_gap: i32,
    quirks: QuirkFlags,
) -> i32 {
    match kind {
        LineSpacingKind::Percent => {
            let pct = if value <= 0 { 160 } else { value };
            let h = round_div_i64((basis_for_percent as i64) * (pct as i64), 100);
            if h < 1 { 1 } else { h }
        }
        LineSpacingKind::Fixed => {
            if value < 1 {
                1
            } else {
                value
            }
        }
        LineSpacingKind::BetweenLines => {
            let gap = if value < 0 { 0 } else { value };
            let base = if quirks.contains(QuirkFlags::BETWEEN_LINES_USES_TEXT_HEIGHT) {
                text_height
            } else {
                max_em_size
            };
            base.saturating_add(gap)
        }
        LineSpacingKind::AtLeast => {
            let target = if value < 0 { 0 } else { value };
            let natural = if quirks.contains(QuirkFlags::AT_LEAST_RESPECTS_FONT_LINE_GAP) {
                text_height.saturating_add(line_gap)
            } else {
                text_height
            };
            if target >= natural { target } else { natural }
        }
    }
}

const fn compute_primary_baseline(
    line_height: i32,
    text_height: i32,
    max_ascent: i32,
    half_leading: HalfLeadingSplit,
    kind: LineSpacingKind,
    quirks: QuirkFlags,
) -> i32 {
    if matches!(kind, LineSpacingKind::Fixed)
        && line_height < text_height
        && quirks.contains(QuirkFlags::FIXED_SPACING_CLAMPS_BASELINE)
        && text_height > 0
    {
        // Proportionally anchor baseline inside tight Fixed line box
        round_div_i64(
            (max_ascent as i64) * (line_height as i64),
            text_height as i64,
        )
    } else {
        half_leading.top_leading.raw().saturating_add(max_ascent)
    }
}

fn apply_vertical_grid_snap(
    solution: &mut LineMetricSolution,
    req: &LineMetricRequest,
    probe_height: i32,
    quirks: QuirkFlags,
) {
    let pitch = req.line_grid_pitch.raw();
    if !req.snap_to_grid || pitch <= 0 {
        return;
    }
    if req.in_table_cell {
        return;
    }
    if req.in_header_footer && quirks.contains(QuirkFlags::HEADER_FOOTER_GRID_EXEMPT) {
        return;
    }

    let h = probe_height.max(1);
    let slots = ((h.saturating_add(pitch).saturating_sub(1)) / pitch).max(1);
    let snapped_height = slots.saturating_mul(pitch);

    if snapped_height != solution.line_height.raw() {
        let total_leading = snapped_height.saturating_sub(solution.text_height.raw());
        let half_leading = distribute_half_leading(total_leading, quirks);
        let baseline = compute_primary_baseline(
            snapped_height,
            solution.text_height.raw(),
            solution.max_ascent.raw(),
            half_leading,
            req.line_spacing_kind,
            quirks,
        );
        solution.line_height = HwpUnit::new(snapped_height);
        solution.line_spacing_gap = HwpUnit::new(total_leading);
        solution.half_leading = half_leading;
        solution.baseline_distance = HwpUnit::new(baseline);
    }
    solution.snapped_to_grid = true;
    solution.grid_lines_consumed = slots as u32;
}

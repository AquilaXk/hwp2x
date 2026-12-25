//! Exact Hancom Optical Justification Solver & 4-Tier Stretch/Shrink Cascade.
//!
//! Supports all 6 canonical Hancom paragraph alignments:
//! - [`Alignment::Left`] (`왼쪽 정렬`)
//! - [`Alignment::Right`] (`오른쪽 정렬`)
//! - [`Alignment::Center`] (`가운데 정렬`)
//! - [`Alignment::Justify`] (`양쪽 정렬`)
//! - [`Alignment::Distribute`] (`배분 정렬`)
//! - [`Alignment::DistributeSpace`] / `DIVIDE` (`나눔 정렬`)
//!
//! # 4-Tier Hancom Optical Stretch / Shrink Priority Cascade
//! When solving `Justify` on an eligible line with slack `Δ = target_width - natural_width`
//! (either positive stretch `Δ > 0` or negative condensation `Δ < 0`), the solver allocates
//! `Δ` strictly in descending typographic quality order:
//!
//! 1. **Tier 1 — Inter-word Space (`어간`)**: stretches or shrinks whitespace clusters within
//!    comfortable optical bounds (`[0.68×, 1.85×]` natural space width by default, modulated
//!    by `ParaShape.condense` on compression).
//! 2. **Tier 2 — CJK–Latin `aki` Boundaries**: modulates quarter-em inter-script `aki` buffers
//!    within `[min_aki_em, max_aki_em]` (`[0.125em, 0.375em]`) and elastic yakumono bearings.
//! 3. **Tier 3 — CJK–CJK / Hangul Inter-Character Micro-Tracking (`자간`)**: distributes
//!    residual delta across eligible Hangul/Hanja/Kana inter-character boundaries while
//!    honoring [`LatinBreakPolicy`] (`KeepWord`/`Hyphenate`/`BreakWord`) and
//!    [`NonLatinBreakPolicy`] (`KeepWord`/`BreakChar`).
//! 4. **Tier 4 — `char_ratio` Subtle Hz Micro-Expansion (`±2%`)**: applies discrete
//!    `0.25%`-quantized horizontal glyph scaling strictly clamped to `[-2.0%, +2.0%]`,
//!    weighted by [`HzStretchWeights`] so Hangul/Latin letters absorb distortion cleanly
//!    while digits and punctuation remain optically crisp.
//!
//! If extreme line geometry still leaves a residual delta after all 4 tiers saturate, an
//! optional emergency pass distributes the remainder deterministically across spaces (or
//! CJK gaps if zero spaces exist) and flags `TierCascadeStatus::EmergencyFallback`.

use crate::model::{Alignment, BreakLatinWord, BreakNonLatinWord, ParaShape, ScriptGroup};
use crate::renderer::typeset::line_break::{BrokenLine, LineBreakKind};
use crate::renderer::typeset::micro_pro::cjk_aki_yakumono::{
    YakumonoClass, classify_yakumono_char,
};
use crate::renderer::typeset::optical::expansion::{
    HzConfig, HzStretchWeights, StretchClass, classify_stretch_class, quantize_hz_step,
};
use serde::{Deserialize, Serialize};

// ============================================================================
// Word-Break Policy Adapters & Last-Line Threshold Rules
// ============================================================================

/// Ergonomic Latin word-breaking policy mirroring Hancom `BreakLatinWord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LatinBreakPolicy {
    /// Keep contiguous Latin words intact (`BreakLatinWord::KeepWord`).
    #[default]
    KeepWord,
    /// Allow syllable/dictionary hyphenation (`BreakLatinWord::Hyphenation`).
    Hyphenate,
    /// Allow breaking between any two Latin characters (`BreakLatinWord::BreakWord`).
    BreakWord,
}

impl From<BreakLatinWord> for LatinBreakPolicy {
    #[inline]
    fn from(v: BreakLatinWord) -> Self {
        match v {
            BreakLatinWord::KeepWord => Self::KeepWord,
            BreakLatinWord::Hyphenation => Self::Hyphenate,
            BreakLatinWord::BreakWord => Self::BreakWord,
        }
    }
}

impl From<LatinBreakPolicy> for BreakLatinWord {
    #[inline]
    fn from(v: LatinBreakPolicy) -> Self {
        match v {
            LatinBreakPolicy::KeepWord => Self::KeepWord,
            LatinBreakPolicy::Hyphenate => Self::Hyphenation,
            LatinBreakPolicy::BreakWord => Self::BreakWord,
        }
    }
}

/// Ergonomic Non-Latin (Hangul / CJK) word-breaking policy mirroring Hancom `BreakNonLatinWord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum NonLatinBreakPolicy {
    /// Preserve Korean/CJK `어절` (whitespace-delimited words, `BreakNonLatinWord::Word`).
    #[default]
    KeepWord,
    /// Allow character/syllable-level breaking (`글자`, `BreakNonLatinWord::Char`).
    BreakChar,
}

impl From<BreakNonLatinWord> for NonLatinBreakPolicy {
    #[inline]
    fn from(v: BreakNonLatinWord) -> Self {
        match v {
            BreakNonLatinWord::Word => Self::KeepWord,
            BreakNonLatinWord::Char => Self::BreakChar,
        }
    }
}

impl From<NonLatinBreakPolicy> for BreakNonLatinWord {
    #[inline]
    fn from(v: NonLatinBreakPolicy) -> Self {
        match v {
            NonLatinBreakPolicy::KeepWord => Self::Word,
            NonLatinBreakPolicy::BreakChar => Self::Char,
        }
    }
}

/// Governs how `Alignment::Justify` treats the final line of a paragraph (`EndOfParagraph`)
/// or lines terminated by an explicit hard break (`ExplicitBreak`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum LastLineJustifyRule {
    /// Strict Hancom default: never justify `EndOfParagraph` or `ExplicitBreak`; align
    /// using `last_line_fallback_align` (typically `Alignment::Left`).
    #[default]
    NeverJustify,
    /// Publication snap-justify: if the last line fills at least `threshold` (in `[0.50, 0.99]`,
    /// e.g. `0.85` for 85%) of `available_width_px`, justify it flush to the right margin;
    /// otherwise use `last_line_fallback_align`.
    JustifyAboveThreshold(f64),
    /// Force full justification on the last line as well (e.g. narrow box headings).
    AlwaysJustify,
}

/// High-level saturation state reached by the 4-tier cascade on a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TierCascadeStatus {
    /// Line did not require justification (e.g. Left/Right/Center or uneligible last line).
    #[default]
    NotJustified,
    /// Fully absorbed by Tier 1 (inter-word spaces `어간`) alone.
    SatisfiedAtTier1Space,
    /// Fully absorbed by Tiers 1–2 (`어간` + CJK–Latin `aki`).
    SatisfiedAtTier2Aki,
    /// Fully absorbed by Tiers 1–3 (`어간` + `aki` + CJK/Hangul `자간`).
    SatisfiedAtTier3Tracking,
    /// Fully absorbed by Tiers 1–4 (including `±2%` Hz `char_ratio` micro-scaling).
    SatisfiedAtTier4Hz,
    /// All 4 optical tiers saturated; emergency proportional distribution absorbed residual.
    EmergencyFallback,
}

// ============================================================================
// Configuration
// ============================================================================

/// Complete configuration for the Hancom 4-tier optical justification solver.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HancomJustifyConfig {
    /// Paragraph alignment mode (all 6 Hancom alignments supported).
    pub alignment: Alignment,
    /// Latin word-breaking and intra-word tracking protection policy.
    pub break_latin_word: LatinBreakPolicy,
    /// Non-Latin (Hangul / CJK) `어절` vs `글자` policy.
    pub break_non_latin_word: NonLatinBreakPolicy,
    /// Last-line / explicit-break justification threshold rule.
    pub last_line_rule: LastLineJustifyRule,
    /// Fallback alignment for un-justified last lines (`Left`, `Right`, or `Center`).
    pub last_line_fallback_align: Alignment,
    /// Hancom `ParaShape.condense` percentage (`0..=75`), relaxing minimum space shrink floor.
    pub condense_percent: u8,

    // --- Tier 1: Inter-word space (`어간`) limits ---
    /// Maximum comfortable space stretch multiplier (`1.85` = +85% of natural space width).
    pub tier1_max_space_ratio: f64,
    /// Minimum comfortable space shrink multiplier (`0.68` = -32% of natural space width).
    pub tier1_min_space_ratio: f64,

    // --- Tier 2: CJK–Latin `aki` limits ---
    /// Enable Tier 2 `aki` boundary stretch/shrink before CJK micro-tracking.
    pub enable_tier2_aki: bool,
    /// Maximum additional stretch per `aki` boundary in em units (`0.125em` = `0.25 -> 0.375em`).
    pub tier2_max_aki_stretch_em: f64,
    /// Maximum shrink per `aki` boundary in em units (`0.125em` = `0.25 -> 0.125em`).
    pub tier2_max_aki_shrink_em: f64,

    // --- Tier 3: CJK–CJK / Hangul micro-tracking (`자간`) limits ---
    /// Enable Tier 3 inter-character micro-tracking.
    pub enable_tier3_tracking: bool,
    /// Maximum positive CJK/Hangul inter-character tracking in em units (`0.08em` default).
    pub tier3_max_cjk_tracking_em: f64,
    /// Maximum negative CJK/Hangul inter-character compression in em units (`0.03em` default).
    pub tier3_max_cjk_shrink_em: f64,
    /// Relative tracking weight for intra-`어절` Hangul pairs when `break_non_latin_word == KeepWord`.
    pub tier3_keep_word_hangul_weight: f64,
    /// Relative tracking weight for intra-word Latin pairs when `break_latin_word == BreakWord`.
    pub tier3_break_word_latin_weight: f64,

    // --- Tier 4: `char_ratio` Hz micro-expansion (`±2%`) ---
    /// Enable Tier 4 Hz micro-expansion (`char_ratio` within `±2%`).
    pub enable_tier4_hz: bool,
    /// Maximum Hz glyph horizontal stretch percentage (`<= 2.0%`).
    pub tier4_max_hz_stretch_percent: f64,
    /// Maximum Hz glyph horizontal shrink percentage (`>= -2.0%`).
    pub tier4_max_hz_shrink_percent: f64,
    /// Discrete Hz quantization step (`0.25%` default).
    pub tier4_hz_step_percent: f64,
    /// Allow emergency residual distribution when all 4 tiers saturate.
    pub enable_emergency_fallback: bool,
}

impl Default for HancomJustifyConfig {
    fn default() -> Self {
        Self::hancom_publication()
    }
}

impl HancomJustifyConfig {
    /// Publication-grade Hancom optical justification preset with all 4 tiers active
    /// and strict `±2%` Hz clamping.
    pub const fn hancom_publication() -> Self {
        Self {
            alignment: Alignment::Justify,
            break_latin_word: LatinBreakPolicy::KeepWord,
            break_non_latin_word: NonLatinBreakPolicy::BreakChar,
            last_line_rule: LastLineJustifyRule::NeverJustify,
            last_line_fallback_align: Alignment::Left,
            condense_percent: 0,
            tier1_max_space_ratio: 1.85,
            tier1_min_space_ratio: 0.68,
            enable_tier2_aki: true,
            tier2_max_aki_stretch_em: 0.125,
            tier2_max_aki_shrink_em: 0.125,
            enable_tier3_tracking: true,
            tier3_max_cjk_tracking_em: 0.08,
            tier3_max_cjk_shrink_em: 0.03,
            tier3_keep_word_hangul_weight: 0.35,
            tier3_break_word_latin_weight: 0.50,
            enable_tier4_hz: true,
            tier4_max_hz_stretch_percent: 2.0,
            tier4_max_hz_shrink_percent: -2.0,
            tier4_hz_step_percent: 0.25,
            enable_emergency_fallback: true,
        }
    }

    /// Strict book preset enabling last-line snap-justify at `85%` fill ratio and
    /// slightly tighter space caps (`1.60×`) to aggressively prevent rivers.
    pub const fn book_strict() -> Self {
        Self {
            alignment: Alignment::Justify,
            break_latin_word: LatinBreakPolicy::Hyphenate,
            break_non_latin_word: NonLatinBreakPolicy::BreakChar,
            last_line_rule: LastLineJustifyRule::JustifyAboveThreshold(0.85),
            last_line_fallback_align: Alignment::Left,
            condense_percent: 10,
            tier1_max_space_ratio: 1.60,
            tier1_min_space_ratio: 0.72,
            enable_tier2_aki: true,
            tier2_max_aki_stretch_em: 0.125,
            tier2_max_aki_shrink_em: 0.125,
            enable_tier3_tracking: true,
            tier3_max_cjk_tracking_em: 0.06,
            tier3_max_cjk_shrink_em: 0.025,
            tier3_keep_word_hangul_weight: 0.30,
            tier3_break_word_latin_weight: 0.40,
            enable_tier4_hz: true,
            tier4_max_hz_stretch_percent: 2.0,
            tier4_max_hz_shrink_percent: -2.0,
            tier4_hz_step_percent: 0.25,
            enable_emergency_fallback: true,
        }
    }

    /// Construct a [`HancomJustifyConfig`] directly from a Hancom IR [`ParaShape`].
    pub fn from_para_shape(para_shape: &ParaShape) -> Self {
        Self {
            alignment: para_shape.alignment,
            break_latin_word: LatinBreakPolicy::from(para_shape.break_latin_word),
            break_non_latin_word: NonLatinBreakPolicy::from(para_shape.break_non_latin_word),
            condense_percent: para_shape.condense.min(75),
            ..Self::hancom_publication()
        }
    }

    /// Effective minimum space ratio after honoring `ParaShape.condense` (`0..=75%`).
    #[inline]
    pub fn effective_min_space_ratio(&self) -> f64 {
        let base = self.tier1_min_space_ratio.clamp(0.25, 1.0);
        let condense_floor = 1.0 - (f64::from(self.condense_percent.min(75)) / 100.0);
        base.min(condense_floor).max(0.25)
    }

    /// Build the clamped [`HzConfig`] (`±2.0%` hard ceiling) for Tier 4 micro-scaling.
    #[inline]
    pub fn tier4_hz_config(&self) -> HzConfig {
        HzConfig {
            max_shrink_percent: self.tier4_max_hz_shrink_percent.clamp(-2.0, 0.0),
            max_stretch_percent: self.tier4_max_hz_stretch_percent.clamp(0.0, 2.0),
            step_percent: self.tier4_hz_step_percent.clamp(0.05, 1.0),
            weights: HzStretchWeights::balanced(),
            ideal_space_min_ratio: 0.80,
            ideal_space_max_ratio: 1.35,
            distortion_penalty: 0.35,
        }
    }
}

// ============================================================================
// Input / Output Glyph & Tier Accounting Types
// ============================================================================

/// Per-glyph input descriptor fed into [`HancomJustifySolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct JustifyGlyphInput {
    /// Primary Unicode scalar value of this cluster.
    pub ch: char,
    /// Hancom 7-script slot (Hangul, Latin, Hanja, Japanese, Other, Symbol, User).
    pub script: ScriptGroup,
    /// Effective em-square size in CSS px.
    pub em_size_px: f64,
    /// Natural glyph ink/body advance before justification (px).
    pub glyph_advance_px: f64,
    /// Pre-existing `aki` buffer BEFORE this glyph from the JLREQ/KLREQ FSM (px).
    pub aki_before_px: f64,
    /// Available stretch headroom on `aki_before_px` (px).
    pub aki_stretch_cap_px: f64,
    /// Available shrink headroom on `aki_before_px` (px).
    pub aki_shrink_cap_px: f64,
    /// Pre-existing kerning + tracking + yakumono trim delta (px).
    pub fixed_delta_px: f64,
    /// True if this cluster is an inter-word expandable whitespace (`U+0020`).
    pub is_whitespace: bool,
    /// True if this cluster is a non-visible trailing soft-wrap space or break control.
    pub is_trailing_invisible: bool,
    /// True if this glyph can participate in Tier 4 Hz horizontal scaling.
    pub hz_scalable: bool,
}

impl JustifyGlyphInput {
    /// Total natural advance of this glyph prior to justification (px).
    #[inline]
    pub fn natural_advance_px(&self) -> f64 {
        (self.glyph_advance_px + self.aki_before_px + self.fixed_delta_px).max(0.0)
    }
}

/// Detailed horizontal width accounting broken down by each of Hancom's 4 cascade tiers.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TierBreakdown {
    /// Initial slack `target_width - natural_width` (`> 0` stretch, `< 0` shrink).
    pub initial_delta_px: f64,
    /// Delta absorbed by Tier 1 (inter-word spaces `어간`).
    pub tier1_space_px: f64,
    /// Delta absorbed by Tier 2 (CJK–Latin `aki` boundaries).
    pub tier2_aki_px: f64,
    /// Delta absorbed by Tier 3 (CJK/Hangul inter-character micro-tracking `자간`).
    pub tier3_tracking_px: f64,
    /// Delta absorbed by Tier 4 (`char_ratio` Hz scaling within `±2%`).
    pub tier4_hz_px: f64,
    /// Delta absorbed by emergency fallback (when Tiers 1–4 saturated).
    pub emergency_px: f64,
    /// Unabsorbed residual delta remaining after solving (ideally `0.0`).
    pub residual_px: f64,
    /// Number of Tier 1 spaces adjusted.
    pub tier1_space_count: usize,
    /// Number of Tier 2 `aki` boundaries adjusted.
    pub tier2_aki_count: usize,
    /// Number of Tier 3 character gaps adjusted.
    pub tier3_gap_count: usize,
    /// Number of Tier 4 glyphs scaled by Hz `char_ratio`.
    pub tier4_hz_glyph_count: usize,
    /// Effective quantized Hz scaling percentage applied at Tier 4 (in `[-2.0, +2.0]`).
    pub tier4_hz_percent: f64,
    /// Highest tier reached by the cascade.
    pub status: TierCascadeStatus,
}

impl TierBreakdown {
    /// Total delta successfully absorbed across all tiers + emergency fallback.
    #[inline]
    pub fn total_applied_px(&self) -> f64 {
        self.tier1_space_px
            + self.tier2_aki_px
            + self.tier3_tracking_px
            + self.tier4_hz_px
            + self.emergency_px
    }
}

/// Per-glyph justification output emitted by [`HancomJustifySolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct JustifyGlyphResult {
    /// Index in the input slice.
    pub glyph_index: usize,
    /// Final visual X position (relative to container origin, starting at `content_origin_x`).
    pub x_px: f64,
    /// Scaled glyph body width after Tier 4 Hz `char_ratio` (px).
    pub scaled_glyph_width_px: f64,
    /// Tier 1 inter-word space delta applied to this whitespace cluster (px).
    pub space_delta_px: f64,
    /// Tier 2 `aki` delta applied BEFORE this glyph (px).
    pub aki_delta_before_px: f64,
    /// Tier 3 inter-character micro-tracking delta applied AFTER this glyph (px).
    pub tracking_delta_after_px: f64,
    /// Tier 4 `char_ratio` multiplier in `[0.98, 1.02]` (`1.0` = unscaled).
    pub char_ratio_scale: f64,
    /// Total final advance occupied by this glyph (px).
    pub final_advance_px: f64,
}

/// Complete line justification output from [`HancomJustifySolver`].
#[derive(Debug, Clone, PartialEq)]
pub struct HancomJustifyResult {
    /// Effective alignment executed (may differ from config on un-justified last line).
    pub effective_alignment: Alignment,
    /// Leftmost X coordinate of the first visible glyph.
    pub content_origin_x: f64,
    /// Natural width of visible glyphs prior to justification (px).
    pub natural_width_px: f64,
    /// Final ink/content width of visible glyphs after justification (px).
    pub final_width_px: f64,
    /// Available target width of the line slot (px).
    pub available_width_px: f64,
    /// Natural fill ratio `natural_width_px / available_width_px`.
    pub natural_fill_ratio: f64,
    /// True if the line was actively justified / distributed.
    pub was_justified: bool,
    /// True if the last-line threshold rule triggered justification on a terminal line.
    pub last_line_threshold_triggered: bool,
    /// Exact 4-tier cascade width accounting.
    pub breakdown: TierBreakdown,
    /// Per-glyph positioned results aligned 1-to-1 with input glyphs.
    pub glyphs: Vec<JustifyGlyphResult>,
    /// Mean space stretch ratio (`final_space / natural_space`, `1.0` when no spaces).
    pub mean_space_ratio: f64,
    /// Dimensionless optical adjustment ratio `r` used by fitness-class analysis:
    /// `0.0` = ideal, `> 0` = stretched, `< 0` = compressed.
    pub optical_adjustment_ratio: f64,
}

/// Context metadata for a single line passed into [`HancomJustifySolver::solve_line`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JustifyLineContext {
    /// Horizontal slot X origin for this line (px).
    pub slot_x: f64,
    /// Available line measure width (px).
    pub available_width_px: f64,
    /// How this line terminated (`SoftWrap`, `HyphenatedWrap`, `ExplicitBreak`, `EndOfParagraph`).
    pub break_kind: LineBreakKind,
    /// True if a `Right`/`Center`/`Decimal` tab stop locked justification on this line.
    pub has_tab_alignment_lock: bool,
}

impl JustifyLineContext {
    /// Standard soft-wrapped body line context.
    pub const fn soft_wrapped(slot_x: f64, available_width_px: f64) -> Self {
        Self {
            slot_x,
            available_width_px,
            break_kind: LineBreakKind::SoftWrap,
            has_tab_alignment_lock: false,
        }
    }

    /// Final line of a paragraph (`EndOfParagraph`).
    pub const fn end_of_paragraph(slot_x: f64, available_width_px: f64) -> Self {
        Self {
            slot_x,
            available_width_px,
            break_kind: LineBreakKind::EndOfParagraph,
            has_tab_alignment_lock: false,
        }
    }
}

// ============================================================================
// Hancom Optical Justification Solver
// ============================================================================

/// Exact Hancom 4-tier optical justification solver.
#[derive(Debug, Clone)]
pub struct HancomJustifySolver {
    config: HancomJustifyConfig,
}

impl Default for HancomJustifySolver {
    fn default() -> Self {
        Self::new(HancomJustifyConfig::default())
    }
}

impl HancomJustifySolver {
    /// Construct a solver with the supplied [`HancomJustifyConfig`].
    pub fn new(config: HancomJustifyConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    #[inline]
    pub fn config(&self) -> &HancomJustifyConfig {
        &self.config
    }

    /// Solve horizontal alignment and 4-tier optical justification for a single visual line.
    pub fn solve_line(
        &self,
        inputs: &[JustifyGlyphInput],
        line_ctx: JustifyLineContext,
    ) -> HancomJustifyResult {
        let total_n = inputs.len();
        let mut visible_n = total_n;
        while visible_n > 0 && inputs[visible_n - 1].is_trailing_invisible {
            visible_n -= 1;
        }

        if visible_n == 0 {
            return HancomJustifyResult {
                effective_alignment: self.config.alignment,
                content_origin_x: line_ctx.slot_x,
                natural_width_px: 0.0,
                final_width_px: 0.0,
                available_width_px: line_ctx.available_width_px.max(0.0),
                natural_fill_ratio: 0.0,
                was_justified: false,
                last_line_threshold_triggered: false,
                breakdown: TierBreakdown::default(),
                glyphs: Vec::new(),
                mean_space_ratio: 1.0,
                optical_adjustment_ratio: 0.0,
            };
        }

        let avail = line_ctx.available_width_px.max(1.0);
        let natural_width_px: f64 = inputs[..visible_n]
            .iter()
            .map(JustifyGlyphInput::natural_advance_px)
            .sum();
        let natural_fill_ratio = natural_width_px / avail;
        let delta = avail - natural_width_px;

        // Per-glyph mutable adjustment accumulators
        let mut space_deltas = vec![0.0f64; total_n];
        let mut aki_deltas = vec![0.0f64; total_n];
        let mut tracking_deltas = vec![0.0f64; total_n];
        let mut hz_ratios = vec![1.0f64; total_n];

        let mut origin_x = line_ctx.slot_x;
        let mut effective_alignment = self.config.alignment;
        let mut was_justified = false;
        let mut last_line_threshold_triggered = false;
        let mut breakdown = TierBreakdown {
            initial_delta_px: delta,
            residual_px: delta,
            status: TierCascadeStatus::NotJustified,
            ..TierBreakdown::default()
        };

        match self.config.alignment {
            Alignment::Left => {
                origin_x = line_ctx.slot_x;
                breakdown.residual_px = 0.0;
            }
            Alignment::Right => {
                origin_x = line_ctx.slot_x + delta.max(0.0);
                breakdown.residual_px = 0.0;
            }
            Alignment::Center => {
                origin_x = line_ctx.slot_x + delta.max(0.0) * 0.5;
                breakdown.residual_px = 0.0;
            }
            Alignment::Justify => {
                let (eligible, threshold_hit) =
                    self.is_justify_eligible(line_ctx, natural_fill_ratio, delta);
                last_line_threshold_triggered = threshold_hit;

                if eligible {
                    was_justified = true;
                    breakdown = self.run_four_tier_cascade(
                        &inputs[..visible_n],
                        delta,
                        &mut space_deltas[..visible_n],
                        &mut aki_deltas[..visible_n],
                        &mut tracking_deltas[..visible_n],
                        &mut hz_ratios[..visible_n],
                    );
                } else {
                    // Apply fallback alignment on un-justified last line / explicit break
                    let fallback = match self.config.last_line_fallback_align {
                        Alignment::Right => Alignment::Right,
                        Alignment::Center => Alignment::Center,
                        _ => Alignment::Left,
                    };
                    effective_alignment = fallback;
                    origin_x = match fallback {
                        Alignment::Right => line_ctx.slot_x + delta.max(0.0),
                        Alignment::Center => line_ctx.slot_x + delta.max(0.0) * 0.5,
                        _ => line_ctx.slot_x,
                    };
                    breakdown.residual_px = 0.0;
                }
            }
            Alignment::Distribute => {
                // Hancom `배분 정렬`: distributes across ALL lines including last line.
                if delta > 1e-6 {
                    was_justified = true;
                    if visible_n == 1 {
                        origin_x = line_ctx.slot_x + delta * 0.5;
                        breakdown.residual_px = 0.0;
                        breakdown.status = TierCascadeStatus::SatisfiedAtTier3Tracking;
                    } else {
                        let gap_count = visible_n - 1;
                        let per_gap = delta / gap_count as f64;
                        for td in tracking_deltas.iter_mut().take(gap_count) {
                            *td += per_gap;
                        }
                        breakdown.tier3_tracking_px = delta;
                        breakdown.tier3_gap_count = gap_count;
                        breakdown.residual_px = 0.0;
                        breakdown.status = TierCascadeStatus::SatisfiedAtTier3Tracking;
                    }
                } else if delta < -1e-6 {
                    // Overflow on Distribute: shrink cleanly via 4-tier cascade
                    was_justified = true;
                    breakdown = self.run_four_tier_cascade(
                        &inputs[..visible_n],
                        delta,
                        &mut space_deltas[..visible_n],
                        &mut aki_deltas[..visible_n],
                        &mut tracking_deltas[..visible_n],
                        &mut hz_ratios[..visible_n],
                    );
                } else {
                    breakdown.residual_px = 0.0;
                }
            }
            Alignment::DistributeSpace => {
                // Hancom `나눔 정렬` (`DIVIDE`): expands inter-word whitespace gaps across ALL
                // lines including last line while keeping words strictly intact.
                if delta > 1e-6 {
                    let space_indices: Vec<usize> = (0..visible_n)
                        .filter(|&i| inputs[i].is_whitespace)
                        .collect();
                    if !space_indices.is_empty() {
                        was_justified = true;
                        let per_space = delta / space_indices.len() as f64;
                        for &idx in &space_indices {
                            space_deltas[idx] += per_space;
                        }
                        breakdown.tier1_space_px = delta;
                        breakdown.tier1_space_count = space_indices.len();
                        breakdown.residual_px = 0.0;
                        breakdown.status = TierCascadeStatus::SatisfiedAtTier1Space;
                    } else {
                        // Zero spaces on line: falls back to Left alignment per Hancom spec.
                        effective_alignment = Alignment::Left;
                        origin_x = line_ctx.slot_x;
                        breakdown.residual_px = 0.0;
                    }
                } else if delta < -1e-6 {
                    was_justified = true;
                    breakdown = self.run_four_tier_cascade(
                        &inputs[..visible_n],
                        delta,
                        &mut space_deltas[..visible_n],
                        &mut aki_deltas[..visible_n],
                        &mut tracking_deltas[..visible_n],
                        &mut hz_ratios[..visible_n],
                    );
                } else {
                    breakdown.residual_px = 0.0;
                }
            }
        }

        // Assemble exact per-glyph positions & summary metrics
        let mut glyphs = Vec::with_capacity(total_n);
        let mut pen_x = origin_x;
        let mut natural_space_sum = 0.0;
        let mut final_space_sum = 0.0;

        for idx in 0..total_n {
            let inp = &inputs[idx];
            let ratio = hz_ratios[idx];
            let scaled_glyph_w = (inp.glyph_advance_px * ratio).max(0.0);
            let aki_total = (inp.aki_before_px + aki_deltas[idx]).max(0.0);
            let final_adv = (scaled_glyph_w
                + aki_total
                + inp.fixed_delta_px
                + space_deltas[idx]
                + tracking_deltas[idx])
                .max(0.0);

            if idx < visible_n && inp.is_whitespace {
                natural_space_sum += inp.natural_advance_px().max(1.0);
                final_space_sum += final_adv;
            }

            let glyph_x = pen_x + aki_total;
            glyphs.push(JustifyGlyphResult {
                glyph_index: idx,
                x_px: glyph_x,
                scaled_glyph_width_px: scaled_glyph_w,
                space_delta_px: space_deltas[idx],
                aki_delta_before_px: aki_deltas[idx],
                tracking_delta_after_px: tracking_deltas[idx],
                char_ratio_scale: ratio,
                final_advance_px: final_adv,
            });
            pen_x += final_adv;
        }

        let final_width_px: f64 = glyphs[..visible_n].iter().map(|g| g.final_advance_px).sum();
        let mean_space_ratio = if natural_space_sum > 1e-6 {
            final_space_sum / natural_space_sum
        } else {
            1.0
        };
        let optical_adjustment_ratio =
            compute_optical_adjustment_ratio(inputs, visible_n, &breakdown, mean_space_ratio);

        HancomJustifyResult {
            effective_alignment,
            content_origin_x: origin_x,
            natural_width_px,
            final_width_px,
            available_width_px: avail,
            natural_fill_ratio,
            was_justified,
            last_line_threshold_triggered,
            breakdown,
            glyphs,
            mean_space_ratio,
            optical_adjustment_ratio,
        }
    }

    /// Evaluate whether `Alignment::Justify` should actively justify this line, honoring
    /// tab-alignment locks, break kind, and last-line threshold rules.
    fn is_justify_eligible(
        &self,
        line_ctx: JustifyLineContext,
        natural_fill_ratio: f64,
        delta: f64,
    ) -> (bool, bool) {
        if line_ctx.has_tab_alignment_lock {
            return (false, false);
        }
        if delta.abs() <= 1e-6 {
            return (false, false);
        }
        // Always compress an overflowing line (delta < 0) to keep ink inside margin
        if delta < -1e-6 {
            return (true, false);
        }

        match line_ctx.break_kind {
            LineBreakKind::SoftWrap | LineBreakKind::HyphenatedWrap => (true, false),
            LineBreakKind::EndOfParagraph | LineBreakKind::ExplicitBreak => {
                match self.config.last_line_rule {
                    LastLineJustifyRule::NeverJustify => (false, false),
                    LastLineJustifyRule::AlwaysJustify => (true, true),
                    LastLineJustifyRule::JustifyAboveThreshold(thresh) => {
                        let clamped = thresh.clamp(0.50, 0.99);
                        if natural_fill_ratio >= clamped {
                            (true, true)
                        } else {
                            (false, false)
                        }
                    }
                }
            }
        }
    }

    /// Execute the exact 4-tier Hancom optical stretch/shrink cascade on `visible` glyphs.
    fn run_four_tier_cascade(
        &self,
        visible: &[JustifyGlyphInput],
        delta: f64,
        space_deltas: &mut [f64],
        aki_deltas: &mut [f64],
        tracking_deltas: &mut [f64],
        hz_ratios: &mut [f64],
    ) -> TierBreakdown {
        let n = visible.len();
        let mut bd = TierBreakdown {
            initial_delta_px: delta,
            residual_px: delta,
            status: TierCascadeStatus::NotJustified,
            ..TierBreakdown::default()
        };

        if n == 0 || delta.abs() <= 1e-6 {
            bd.residual_px = 0.0;
            return bd;
        }

        let mut remaining = delta;

        // ------------------------------------------------------------------
        // TIER 1: Inter-Word Spaces (`어간`)
        // ------------------------------------------------------------------
        let space_indices: Vec<usize> = (0..n).filter(|&i| visible[i].is_whitespace).collect();
        if !space_indices.is_empty() && remaining.abs() > 1e-6 {
            let max_ratio = self.config.tier1_max_space_ratio.max(1.0);
            let min_ratio = self.config.effective_min_space_ratio();

            let mut cap_sum = 0.0;
            let mut caps = Vec::with_capacity(space_indices.len());
            for &idx in &space_indices {
                let nat = visible[idx].natural_advance_px().max(2.0);
                let cap = if remaining > 0.0 {
                    nat * (max_ratio - 1.0)
                } else {
                    nat * (1.0 - min_ratio)
                };
                caps.push(cap);
                cap_sum += cap;
            }

            if cap_sum > 1e-6 {
                let absorb = if remaining > 0.0 {
                    remaining.min(cap_sum)
                } else {
                    remaining.max(-cap_sum)
                };
                let frac = absorb / cap_sum;
                for (&idx, &cap) in space_indices.iter().zip(caps.iter()) {
                    space_deltas[idx] += cap * frac;
                }
                bd.tier1_space_px = absorb;
                bd.tier1_space_count = space_indices.len();
                remaining -= absorb;
            }
        }

        if remaining.abs() <= 1e-5 {
            bd.residual_px = 0.0;
            bd.status = TierCascadeStatus::SatisfiedAtTier1Space;
            return bd;
        }

        // ------------------------------------------------------------------
        // TIER 2: CJK–Latin `aki` Boundaries
        // ------------------------------------------------------------------
        if self.config.enable_tier2_aki && remaining.abs() > 1e-6 {
            let mut aki_entries: Vec<(usize, f64)> = Vec::new();
            let mut cap_sum = 0.0;

            for i in 1..n {
                let inp = &visible[i];
                let is_aki_boundary = inp.aki_before_px > 1e-6
                    || is_implicit_cjk_latin_boundary(visible[i - 1].ch, inp.ch);
                if !is_aki_boundary {
                    continue;
                }
                let em = inp.em_size_px.max(1.0);
                let cap = if remaining > 0.0 {
                    let configured = em * self.config.tier2_max_aki_stretch_em.clamp(0.0, 0.35);
                    if inp.aki_stretch_cap_px > 1e-6 {
                        inp.aki_stretch_cap_px.min(configured)
                    } else {
                        configured
                    }
                } else {
                    let configured = em * self.config.tier2_max_aki_shrink_em.clamp(0.0, 0.25);
                    let max_available = inp.aki_before_px.max(0.0);
                    let cap_raw = if inp.aki_shrink_cap_px > 1e-6 {
                        inp.aki_shrink_cap_px.min(configured)
                    } else {
                        configured
                    };
                    cap_raw.min(max_available)
                };

                if cap > 1e-6 {
                    aki_entries.push((i, cap));
                    cap_sum += cap;
                }
            }

            if cap_sum > 1e-6 {
                let absorb = if remaining > 0.0 {
                    remaining.min(cap_sum)
                } else {
                    remaining.max(-cap_sum)
                };
                let frac = absorb / cap_sum;
                for &(idx, cap) in &aki_entries {
                    aki_deltas[idx] += cap * frac;
                }
                bd.tier2_aki_px = absorb;
                bd.tier2_aki_count = aki_entries.len();
                remaining -= absorb;
            }
        }

        if remaining.abs() <= 1e-5 {
            bd.residual_px = 0.0;
            bd.status = TierCascadeStatus::SatisfiedAtTier2Aki;
            return bd;
        }

        // ------------------------------------------------------------------
        // TIER 3: CJK–CJK / Hangul Inter-Character Micro-Tracking (`자간`)
        // ------------------------------------------------------------------
        if self.config.enable_tier3_tracking && n > 1 && remaining.abs() > 1e-6 {
            let mut gap_entries: Vec<(usize, f64)> = Vec::new();
            let mut cap_sum = 0.0;

            for i in 0..(n - 1) {
                let weight = self.tier3_boundary_weight(&visible[i], &visible[i + 1]);
                if weight <= 1e-6 {
                    continue;
                }
                let em = visible[i]
                    .em_size_px
                    .max(visible[i + 1].em_size_px)
                    .max(1.0);
                let max_em = if remaining > 0.0 {
                    self.config.tier3_max_cjk_tracking_em.clamp(0.0, 0.25)
                } else {
                    self.config.tier3_max_cjk_shrink_em.clamp(0.0, 0.10)
                };
                let cap = em * max_em * weight;
                if cap > 1e-6 {
                    gap_entries.push((i, cap));
                    cap_sum += cap;
                }
            }

            if cap_sum > 1e-6 {
                let absorb = if remaining > 0.0 {
                    remaining.min(cap_sum)
                } else {
                    remaining.max(-cap_sum)
                };
                let frac = absorb / cap_sum;
                for &(idx, cap) in &gap_entries {
                    tracking_deltas[idx] += cap * frac;
                }
                bd.tier3_tracking_px = absorb;
                bd.tier3_gap_count = gap_entries.len();
                remaining -= absorb;
            }
        }

        if remaining.abs() <= 1e-5 {
            bd.residual_px = 0.0;
            bd.status = TierCascadeStatus::SatisfiedAtTier3Tracking;
            return bd;
        }

        // ------------------------------------------------------------------
        // TIER 4: `char_ratio` Subtle Hz Micro-Expansion (`±2%`)
        // ------------------------------------------------------------------
        if self.config.enable_tier4_hz && remaining.abs() > 1e-6 {
            let hz_cfg = self.config.tier4_hz_config();
            let weights = hz_cfg.weights;

            // Compute weighted scalable glyph width sum
            let mut weighted_adv_sum = 0.0;
            let mut per_glyph_weight = vec![0.0f64; n];
            for (i, inp) in visible.iter().enumerate() {
                if inp.is_whitespace || !inp.hz_scalable || inp.glyph_advance_px <= 1e-6 {
                    continue;
                }
                let s_cls = classify_stretch_class(inp.ch);
                let w = weights.weight_for(s_cls);
                if w > 1e-6 {
                    per_glyph_weight[i] = w;
                    weighted_adv_sum += inp.glyph_advance_px * w;
                }
            }

            if weighted_adv_sum > 1e-6 {
                let raw_percent = (remaining / weighted_adv_sum) * 100.0;
                // Quantize strictly inside [-2.0%, +2.0%] in discrete steps
                let quantized_percent = quantize_hz_step(raw_percent, &hz_cfg);
                if quantized_percent.abs() > 1e-9 {
                    let mut applied_hz = 0.0;
                    let mut scaled_count = 0usize;
                    for (i, inp) in visible.iter().enumerate() {
                        let w = per_glyph_weight[i];
                        if w <= 1e-6 {
                            continue;
                        }
                        let glyph_pct = (quantized_percent * w).clamp(-2.0, 2.0);
                        let factor = 1.0 + glyph_pct / 100.0;
                        let delta_i = inp.glyph_advance_px * (factor - 1.0);
                        hz_ratios[i] = factor;
                        applied_hz += delta_i;
                        scaled_count += 1;
                    }
                    bd.tier4_hz_px = applied_hz;
                    bd.tier4_hz_glyph_count = scaled_count;
                    bd.tier4_hz_percent = quantized_percent;
                    remaining -= applied_hz;
                }
            }
        }

        if remaining.abs() <= 0.25 {
            bd.residual_px = remaining;
            bd.status = TierCascadeStatus::SatisfiedAtTier4Hz;
            return bd;
        }

        // ------------------------------------------------------------------
        // EMERGENCY FALLBACK: Saturate remaining slack/overflow cleanly
        // ------------------------------------------------------------------
        if self.config.enable_emergency_fallback && remaining.abs() > 1e-5 {
            if !space_indices.is_empty() && remaining > 0.0 {
                let per_sp = remaining / space_indices.len() as f64;
                for &idx in &space_indices {
                    space_deltas[idx] += per_sp;
                }
                bd.emergency_px = remaining;
                remaining = 0.0;
            } else if n > 1 {
                // Distribute across non-whitespace gaps (preferring CJK gaps first, else all gaps)
                let mut cjk_gaps: Vec<usize> = Vec::new();
                let mut all_gaps: Vec<usize> = Vec::new();
                for i in 0..(n - 1) {
                    if !visible[i].is_whitespace && !visible[i + 1].is_whitespace {
                        all_gaps.push(i);
                        if self.tier3_boundary_weight(&visible[i], &visible[i + 1]) > 0.0 {
                            cjk_gaps.push(i);
                        }
                    }
                }
                let target_gaps = if !cjk_gaps.is_empty() {
                    &cjk_gaps
                } else {
                    &all_gaps
                };
                if !target_gaps.is_empty() {
                    let per_gap = remaining / target_gaps.len() as f64;
                    for &idx in target_gaps {
                        let clamp_min = -(visible[idx].glyph_advance_px * 0.20);
                        let applied = per_gap.max(clamp_min);
                        tracking_deltas[idx] += applied;
                        bd.emergency_px += applied;
                        remaining -= applied;
                    }
                }
            }
            bd.residual_px = remaining;
            bd.status = TierCascadeStatus::EmergencyFallback;
            return bd;
        }

        bd.residual_px = remaining;
        bd.status = if bd.tier4_hz_glyph_count > 0 {
            TierCascadeStatus::SatisfiedAtTier4Hz
        } else if bd.tier3_gap_count > 0 {
            TierCascadeStatus::SatisfiedAtTier3Tracking
        } else if bd.tier2_aki_count > 0 {
            TierCascadeStatus::SatisfiedAtTier2Aki
        } else {
            TierCascadeStatus::SatisfiedAtTier1Space
        };
        bd
    }

    /// Compute the Tier 3 micro-tracking eligibility weight `[0.0, 1.0]` between `left` and `right`,
    /// honoring `break_latin_word` (`KeepWord`/`Hyphenate`/`BreakWord`) and `break_non_latin_word`
    /// (`KeepWord`/`BreakChar`).
    fn tier3_boundary_weight(&self, left: &JustifyGlyphInput, right: &JustifyGlyphInput) -> f64 {
        if left.is_whitespace || right.is_whitespace {
            return 0.0;
        }
        let left_cls = classify_yakumono_char(left.ch);
        let right_cls = classify_yakumono_char(right.ch);

        // Never inject tracking inside inseparable runs (`——`, `……`, `₩100`, `50%`, `3.14`)
        if matches!(
            (left_cls, right_cls),
            (YakumonoClass::Inseparable, YakumonoClass::Inseparable)
                | (YakumonoClass::PrefixSymbol, YakumonoClass::WesternDigit)
                | (YakumonoClass::WesternDigit, YakumonoClass::PostfixUnit)
                | (YakumonoClass::WesternDigit, YakumonoClass::NumericUnit)
                | (YakumonoClass::NumericUnit, YakumonoClass::WesternDigit)
        ) {
            return 0.0;
        }

        let both_latin = left.script == ScriptGroup::Latin && right.script == ScriptGroup::Latin;
        if both_latin {
            return match self.config.break_latin_word {
                LatinBreakPolicy::KeepWord => 0.0,
                LatinBreakPolicy::Hyphenate => 0.0,
                LatinBreakPolicy::BreakWord => {
                    self.config.tier3_break_word_latin_weight.clamp(0.0, 1.0)
                }
            };
        }

        let both_hangul_or_cjk = left_cls.is_cjk_body() && right_cls.is_cjk_body();
        if both_hangul_or_cjk {
            return match self.config.break_non_latin_word {
                NonLatinBreakPolicy::BreakChar => 1.0,
                NonLatinBreakPolicy::KeepWord => {
                    self.config.tier3_keep_word_hangul_weight.clamp(0.0, 1.0)
                }
            };
        }

        // Cross-script non-whitespace boundaries (e.g. CJK + punctuation, CJK + symbol)
        if left_cls.is_cjk_body() || right_cls.is_cjk_body() {
            return 0.65;
        }

        // Other scripts (Greek, Cyrillic, Symbol): treat similarly to Latin policy
        match self.config.break_latin_word {
            LatinBreakPolicy::KeepWord | LatinBreakPolicy::Hyphenate => 0.0,
            LatinBreakPolicy::BreakWord => 0.40,
        }
    }
}

/// Detect whether `(prev, next)` forms a CJK ↔ Latin/Digit boundary eligible for Tier 2 `aki`.
#[inline]
pub fn is_implicit_cjk_latin_boundary(prev: char, next: char) -> bool {
    let p = classify_yakumono_char(prev);
    let n = classify_yakumono_char(next);
    (p.is_cjk_body() && n.is_western_alnum()) || (p.is_western_alnum() && n.is_cjk_body())
}

/// Compute a TeX-like dimensionless optical adjustment ratio `r` for fitness-class analysis:
/// `0.0` = natural width, `+1.0` = fully stretched to Tier 1+2 comfortable limit,
/// `-1.0` = fully compressed to comfortable limit.
fn compute_optical_adjustment_ratio(
    inputs: &[JustifyGlyphInput],
    visible_n: usize,
    breakdown: &TierBreakdown,
    mean_space_ratio: f64,
) -> f64 {
    if breakdown.status == TierCascadeStatus::NotJustified {
        return 0.0;
    }

    let delta = breakdown.initial_delta_px;
    if delta.abs() <= 1e-6 {
        return 0.0;
    }

    // Estimate total comfortable stretch/shrink budget across spaces + CJK gaps
    let mut comfortable_budget = 0.0;
    for (i, inp) in inputs[..visible_n].iter().enumerate() {
        if inp.is_whitespace {
            let nat = inp.natural_advance_px().max(2.0);
            comfortable_budget += if delta > 0.0 { nat * 0.55 } else { nat * 0.30 };
        } else if i + 1 < visible_n && classify_yakumono_char(inp.ch).is_cjk_body() {
            comfortable_budget += if delta > 0.0 {
                inp.em_size_px * 0.04
            } else {
                inp.em_size_px * 0.02
            };
        }
    }

    if comfortable_budget <= 1e-6 {
        return (mean_space_ratio - 1.0) * 2.0;
    }

    (delta / comfortable_budget).clamp(-2.5, 4.0)
}

// ============================================================================
// Word-Break Boundary & Deterministic Latin Hyphenation Engine
// ============================================================================

/// Result of querying whether a line break is allowed between two adjacent characters
/// under Hancom's `(break_latin_word, break_non_latin_word)` policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WordBreakPermission {
    /// Clean whitespace or explicit break opportunity.
    SpaceBreak,
    /// Character-level CJK/Hangul break allowed (`BreakNonLatinWord::Char`).
    CjkCharBreak,
    /// Latin word break allowed only with an inserted hyphen (`BreakLatinWord::Hyphenation`).
    HyphenBreak,
    /// Hard character break inside a Latin word (`BreakLatinWord::BreakWord`).
    LatinCharBreak,
    /// Line break prohibited between these two characters.
    Forbidden,
}

/// Evaluate Hancom line-break permission between `left` and `right` inside a word run.
pub fn evaluate_word_break_boundary(
    left: char,
    right: char,
    latin_policy: LatinBreakPolicy,
    non_latin_policy: NonLatinBreakPolicy,
) -> WordBreakPermission {
    if left.is_whitespace() {
        return WordBreakPermission::SpaceBreak;
    }
    if right.is_whitespace() {
        return WordBreakPermission::Forbidden;
    }
    if left == '\u{00AD}' || left == '-' || left == '\u{2010}' {
        return WordBreakPermission::HyphenBreak;
    }

    let left_cls = classify_yakumono_char(left);
    let right_cls = classify_yakumono_char(right);

    // Line-start / line-end kinsoku prohibitions
    if matches!(
        right_cls,
        YakumonoClass::CloseBracket
            | YakumonoClass::FullStop
            | YakumonoClass::Comma
            | YakumonoClass::MiddleDot
            | YakumonoClass::ColonSemicolon
            | YakumonoClass::DividedPunct
            | YakumonoClass::PostfixUnit
    ) {
        return WordBreakPermission::Forbidden;
    }
    if matches!(
        left_cls,
        YakumonoClass::OpenBracket | YakumonoClass::PrefixSymbol
    ) {
        return WordBreakPermission::Forbidden;
    }

    // Both Western alphanumeric
    if left_cls.is_western_alnum() && right_cls.is_western_alnum() {
        return match latin_policy {
            LatinBreakPolicy::KeepWord => WordBreakPermission::Forbidden,
            LatinBreakPolicy::Hyphenate => WordBreakPermission::HyphenBreak,
            LatinBreakPolicy::BreakWord => WordBreakPermission::LatinCharBreak,
        };
    }

    // Either side CJK / Hangul body
    if left_cls.is_cjk_body() || right_cls.is_cjk_body() {
        return match non_latin_policy {
            NonLatinBreakPolicy::BreakChar => WordBreakPermission::CjkCharBreak,
            NonLatinBreakPolicy::KeepWord => {
                // Under `어절` KeepWord, allow break at CJK↔Latin transition if Latin isn't locked,
                // otherwise forbid mid-어절 breaks.
                if left_cls.is_cjk_body() && right_cls.is_cjk_body() {
                    WordBreakPermission::Forbidden
                } else if latin_policy == LatinBreakPolicy::BreakWord {
                    WordBreakPermission::CjkCharBreak
                } else {
                    WordBreakPermission::Forbidden
                }
            }
        };
    }

    WordBreakPermission::Forbidden
}

/// Deterministic, clean-room English/Latin syllable hyphenation point finder for
/// `LatinBreakPolicy::Hyphenate` (`BreakLatinWord::Hyphenation`).
///
/// Returns sorted 0-based char indices `k` indicating valid hyphen splits `word[..k] + "-" + word[k..]`.
/// Honors explicit soft hyphens (`U+00AD`), common English prefixes/suffixes, double-consonant
/// boundaries, and V-C-V / V-CC-V syllabification rules while enforcing `min_prefix >= 2` and
/// `min_suffix >= 3` (standard TeX `lefthyphenmin = 2`, `righthyphenmin = 3`).
pub fn find_latin_hyphen_points(word: &str) -> Vec<usize> {
    let chars: Vec<char> = word.chars().collect();
    let n = chars.len();
    if n < 5 {
        return Vec::new();
    }

    let mut points = Vec::new();

    // 1. Honor explicit U+00AD soft hyphens immediately if present
    for (i, &c) in chars.iter().enumerate() {
        if c == '\u{00AD}' && i >= 2 && i + 2 < n {
            points.push(i + 1);
        }
    }
    if !points.is_empty() {
        return points;
    }

    // Only hyphenate pure ASCII/Latin alphabetic words
    if !chars.iter().all(|c| c.is_ascii_alphabetic()) {
        return points;
    }

    let lower: String = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let bytes = lower.as_bytes();

    // 2. Common morphological prefixes
    const PREFIXES: &[&str] = &[
        "anti", "auto", "circum", "contra", "counter", "de", "dis", "extra", "hyper", "inter",
        "intra", "macro", "micro", "multi", "non", "over", "photo", "post", "pre", "pro", "pseudo",
        "re", "semi", "sub", "super", "tele", "trans", "ultra", "under", "un",
    ];
    for &pfx in PREFIXES {
        let len = pfx.len();
        if lower.starts_with(pfx) && len >= 2 && n >= len + 3 {
            points.push(len);
            break;
        }
    }

    // 3. Common morphological suffixes
    const SUFFIXES: &[&str] = &[
        "tion", "sion", "ment", "ness", "able", "ible", "ical", "ious", "eous", "less", "ful",
        "ing", "ize", "ise", "ity", "ous", "ive", "ary", "ory", "ship", "hood", "ward",
    ];
    for &sfx in SUFFIXES {
        let len = sfx.len();
        if lower.ends_with(sfx) && n >= len + 3 {
            let split = n - len;
            if split >= 2 && !points.contains(&split) {
                points.push(split);
            }
            break;
        }
    }

    // 4. Syllable-boundary heuristic: V-CC-V (split between consonants) and double consonants
    for i in 2..(n.saturating_sub(2)) {
        if n - i < 3 {
            continue;
        }
        let b_prev = bytes[i - 1];
        let b_curr = bytes[i];
        let prev_is_c = is_ascii_consonant(b_prev);
        let curr_is_c = is_ascii_consonant(b_curr);

        // Double consonant split (e.g. `let-ter`, `but-ton`, `com-mit`)
        if prev_is_c && curr_is_c && b_prev == b_curr && is_ascii_vowel(bytes[i - 2]) {
            if !points.contains(&i) {
                points.push(i);
            }
            continue;
        }

        // V-CC-V split (avoiding indivisible digraphs `th`, `ch`, `sh`, `ph`, `wh`, `ck`, `qu`, `tr`, `pr`, `br`, `cr`, `dr`, `fr`, `gr`, `pl`, `bl`, `cl`, `fl`, `gl`, `st`, `sp`, `sc`)
        if i >= 2
            && i + 1 < n
            && prev_is_c
            && curr_is_c
            && is_ascii_vowel(bytes[i - 2])
            && is_ascii_vowel(bytes[i + 1])
            && !is_indivisible_digraph(b_prev, b_curr)
            && !points.contains(&i)
        {
            points.push(i);
        }
    }

    points.sort_unstable();
    points.dedup();
    // Enforce minimum 2-char spacing between adjacent hyphen candidates
    let mut filtered: Vec<usize> = Vec::with_capacity(points.len());
    for p in points {
        if filtered.last().is_none_or(|&prev| p >= prev + 2) {
            filtered.push(p);
        }
    }
    filtered
}

#[inline]
fn is_ascii_vowel(b: u8) -> bool {
    matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y')
}

#[inline]
fn is_ascii_consonant(b: u8) -> bool {
    b.is_ascii_lowercase() && !is_ascii_vowel(b)
}

#[inline]
fn is_indivisible_digraph(a: u8, b: u8) -> bool {
    matches!(
        (a, b),
        (b't', b'h')
            | (b'c', b'h')
            | (b's', b'h')
            | (b'p', b'h')
            | (b'w', b'h')
            | (b'c', b'k')
            | (b'q', b'u')
            | (b't', b'r')
            | (b'p', b'r')
            | (b'b', b'r')
            | (b'c', b'r')
            | (b'd', b'r')
            | (b'f', b'r')
            | (b'g', b'r')
            | (b'p', b'l')
            | (b'b', b'l')
            | (b'c', b'l')
            | (b'f', b'l')
            | (b'g', b'l')
            | (b's', b't')
            | (b's', b'p')
            | (b's', b'c')
    )
}

// ============================================================================
// BrokenLine / ShapedCluster Direct Integration Adapter
// ============================================================================

/// Apply the full 4-tier Hancom optical justification solver directly to an existing
/// [`BrokenLine`] in place, updating each `ShapedCluster`'s `extra_justify_px`,
/// `auto_space_before_px`, `glyph_advance_px`, and `style.ratio` (for Tier 4 Hz scaling).
pub fn justify_broken_line_optical(
    line: &mut BrokenLine,
    para_shape: &ParaShape,
    config_override: Option<&HancomJustifyConfig>,
) -> HancomJustifyResult {
    let config = match config_override {
        Some(cfg) => *cfg,
        None => HancomJustifyConfig::from_para_shape(para_shape),
    };

    // Reset prior justification expansion before solving
    for c in &mut line.clusters {
        c.extra_justify_px = 0.0;
    }
    line.recompute_widths();

    let visible_n = line.visible_cluster_count();
    let mut inputs = Vec::with_capacity(line.clusters.len());
    for (idx, c) in line.clusters.iter().enumerate() {
        let ch = c.primary_char().unwrap_or(' ');
        let em = c.style.effective_size_px.max(1.0);
        let fixed = c.kerning_px + c.tracking_px + c.condense_delta_px;
        let is_trail = idx >= visible_n;
        let hz_scalable = !c.is_whitespace()
            && !c.is_tab()
            && !c.is_hard_break()
            && !c.is_soft_hyphen()
            && classify_stretch_class(ch) != StretchClass::NonScalable;
        inputs.push(JustifyGlyphInput {
            ch,
            script: c.script,
            em_size_px: em,
            glyph_advance_px: c.glyph_advance_px.max(0.0),
            aki_before_px: c.auto_space_before_px.max(0.0),
            aki_stretch_cap_px: if c.auto_space_before_px > 1e-6 {
                em * config.tier2_max_aki_stretch_em
            } else {
                0.0
            },
            aki_shrink_cap_px: if c.auto_space_before_px > 1e-6 {
                (em * config.tier2_max_aki_shrink_em).min(c.auto_space_before_px)
            } else {
                0.0
            },
            fixed_delta_px: fixed,
            is_whitespace: c.is_whitespace(),
            is_trailing_invisible: is_trail,
            hz_scalable,
        });
    }

    let line_ctx = JustifyLineContext {
        slot_x: line.slot_x,
        available_width_px: line.available_width_px,
        break_kind: line.break_kind,
        has_tab_alignment_lock: line.has_tab_alignment_lock,
    };

    let solver = HancomJustifySolver::new(config);
    let result = solver.solve_line(&inputs, line_ctx);

    for (cluster, res) in line.clusters.iter_mut().zip(result.glyphs.iter()) {
        if res.aki_delta_before_px.abs() > 1e-9 {
            cluster.auto_space_before_px =
                (cluster.auto_space_before_px + res.aki_delta_before_px).max(0.0);
        }
        cluster.extra_justify_px = res.space_delta_px + res.tracking_delta_after_px;
        if (res.char_ratio_scale - 1.0).abs() > 1e-9 {
            cluster.glyph_advance_px *= res.char_ratio_scale;
            cluster.style.ratio = (cluster.style.ratio * res.char_ratio_scale).clamp(0.50, 2.00);
        }
    }
    line.recompute_widths();

    result
}

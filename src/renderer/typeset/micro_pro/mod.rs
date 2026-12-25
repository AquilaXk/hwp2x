//! Publication Micro-Typography, Hancom Optical Justification, CJK-Latin
//! `aki`/Yakumono State Machine, River/Ladder Quality Optimizer & Multi-Script
//! Font-Fallback Chain Engine (Wave 20).
//!
//! Pure-Rust, Edition 2024, zero `unsafe`, zero `std::time` (100% `wasm32`-safe)
//! publication micro-typography suite composed of four tightly integrated engines:
//!
//! - [`hancom_justify`]: Exact **Hancom Optical Justification Solver** supporting all 6
//!   Hancom alignments (`Left`, `Right`, `Center`, `Justify`, `Distribute`, `DistributeSpace`),
//!   Hancom's 4-tier stretch/shrink priority cascade (1. inter-word space `어간`,
//!   2. CJK–Latin `aki` boundaries, 3. CJK/Hangul micro-tracking `자간`, 4. `char_ratio`
//!   subtle Hz expansion within `±2%`), `break_latin_word` (`KeepWord`/`Hyphenate`/`BreakWord`),
//!   `break_non_latin_word` (`KeepWord`/`BreakChar`), and last-line threshold rules.
//! - [`cjk_aki_yakumono`]: Complete **18-Class JLREQ / KLREQ CJK–Latin `aki` & Punctuation
//!   Compression (`약물 압축`) Finite-State Machine** automatically inserting 1/4-em
//!   CJK–Latin buffers and collapsing consecutive adjacent punctuation (`」「` → `0.5em`,
//!   `。」` → `0.5em`, `・`/`·` → `0.25em`, line-edge brackets) with strict non-clipping floors.
//! - [`river_ladder_opt`]: **Typographic Quality Analyzer & Deterministic Penalty Optimizer**
//!   detecting visual word-space rivers across `3+` consecutive lines, hyphenation ladders
//!   (`3+` consecutive hyphens), edge-token stacks, orphan short last-word runt lines, and
//!   tight/loose adjacent line fitness contrast jumps (`|diff| > 1`), emitting bounded
//!   deterministic micro-adjustments to break defects cleanly.
//! - [`font_fallback_chain`]: **Multi-Script Font Fallback & Metric-Matched Cascade Resolver**
//!   routing 17 Unicode script/block categories through Hancom's 7-language [`FontRef`]
//!   (`hangul`/`latin`/`hanja`/`japanese`/`other`/`symbol`/`user`) and style-preserving OS
//!   fallback stacks with x-height/cap-height/em-box/math-axis optical `size-adjust` alignment.

pub mod cjk_aki_yakumono;
pub mod font_fallback_chain;
pub mod hancom_justify;
pub mod river_ladder_opt;

#[cfg(test)]
mod tests;

pub use cjk_aki_yakumono::{
    AKI_HANCOM_SIXTH_EM, AKI_QUARTER_EM, AKI_YAKUMONO_MATRIX, AkiGlyphAdjustment, AkiGlyphInput,
    AkiYakumonoConfig, AkiYakumonoFsm, AkiYakumonoReport, DEFAULT_FULL_GLYPH_MIN_INK_EM,
    DEFAULT_YAKUMONO_MIN_INK_EM, FsmTransitionRecord, PairTransitionAction, PairTransitionRule,
    YAKUMONO_HALF_EM, YAKUMONO_QUARTER_EM, YakumonoClass, YakumonoMode,
    apply_aki_yakumono_to_clusters, classify_yakumono_char, classify_yakumono_with_context,
    estimate_canonical_advance_px, is_fullwidth_yakumono_char, lookup_pair_rule,
    solve_aki_yakumono_glyphs, text_to_aki_inputs, validate_aki_yakumono_matrix,
};
pub use font_fallback_chain::{
    FONT_METRIC_CATALOG, FallbackCascadeSummary, FontFallbackConfig, FontFallbackResolver,
    FontMetricProfile, FontRef, FontSlotSpec, FontStyleClass, MetricAdjustmentResult,
    MetricMatchMode, OsPlatformProfile, ResolvedFallbackRun, ResolvedFontChoice,
    UnicodeScriptBlock, classify_unicode_script_block, compute_metric_matched_adjustment,
    fallback_metric_profile, format_css_font_stack, infer_font_style_class,
    lookup_font_metric_profile, normalize_font_alias, os_fallback_stack,
};
pub use hancom_justify::{
    HancomJustifyConfig, HancomJustifyResult, HancomJustifySolver, JustifyGlyphInput,
    JustifyGlyphResult, JustifyLineContext, LastLineJustifyRule, LatinBreakPolicy,
    NonLatinBreakPolicy, TierBreakdown, TierCascadeStatus, WordBreakPermission,
    evaluate_word_break_boundary, find_latin_hyphen_points, is_implicit_cjk_latin_boundary,
    justify_broken_line_optical,
};
pub use river_ladder_opt::{
    EdgeStackDefect, FitnessJumpDefect, HyphenLadder, LineFitnessClass, LineMicroAdjustment,
    MicroAdjustmentReason, MicroQualityOptimizer, ParagraphQualityReport, ParagraphQualitySnapshot,
    QualityLineSnapshot, RiverLadderConfig, RiverNode, RiverSeverity, RuntLineDefect,
    RuntMitigationStrategy, WordSpaceGap, WordSpaceRiver, detect_edge_stacks, detect_fitness_jumps,
    detect_hyphen_ladders, detect_runt_line, detect_word_space_rivers, evaluate_paragraph_quality,
};

use crate::model::{Alignment, CharShape, DocInfo, ParaShape, ScriptGroup};
use crate::renderer::typeset::line_break::{BrokenLine, LineBreakKind};
use crate::renderer::typeset::optical::expansion::{StretchClass, classify_stretch_class};
use crate::renderer::typeset::optical::kerning_pairs::OpticalKerningTable;
use crate::renderer::typeset::optical::protrusion::{ProtrusionConfig, solve_line_protrusion};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ============================================================================
// Unified Micro-Typography Script Class
// ============================================================================

/// Unified publication micro-typography script bucket bridging [`UnicodeScriptBlock`],
/// Hancom's 7-language [`ScriptGroup`], and the 18-class [`YakumonoClass`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum TypoScriptClass {
    /// Korean Hangul syllables and Jamo.
    #[default]
    Hangul = 0,
    /// Hanja / CJK Unified Ideographs.
    Hanja = 1,
    /// Japanese Hiragana & Katakana.
    Kana = 2,
    /// Latin alphabetic & digits.
    Latin = 3,
    /// Greek & Cyrillic alphabets.
    GreekCyrillic = 4,
    /// Arabic & Hebrew RTL scripts.
    ArabicHebrew = 5,
    /// Devanagari, Thai, and South/Southeast Asian scripts.
    IndicThai = 6,
    /// Mathematical operators & symbols.
    MathSymbol = 7,
    /// Box Drawing, Block Elements & Geometric Shapes.
    BoxDrawing = 8,
    /// Emoji & Pictographs.
    Emoji = 9,
    /// Fullwidth East Asian yakumono punctuation (`「」『』。、・`).
    YakumonoPunct = 10,
    /// Western ASCII / general punctuation.
    WesternPunct = 11,
    /// Whitespace (`U+0020`, `U+3000`, NBSP).
    Whitespace = 12,
    /// Control / invisible break characters.
    Control = 13,
}

impl TypoScriptClass {
    /// Classify a Unicode scalar value directly into its [`TypoScriptClass`].
    pub fn classify_char(ch: char) -> Self {
        if ch.is_control() || ch == '\u{00AD}' {
            return Self::Control;
        }
        if ch.is_whitespace() || ch == '\u{00A0}' || ch == '\u{3000}' {
            return Self::Whitespace;
        }
        if is_fullwidth_yakumono_char(ch) {
            return Self::YakumonoPunct;
        }
        Self::from_unicode_block(classify_unicode_script_block(ch))
    }

    /// Map a [`UnicodeScriptBlock`] into a [`TypoScriptClass`].
    #[inline]
    pub const fn from_unicode_block(block: UnicodeScriptBlock) -> Self {
        match block {
            UnicodeScriptBlock::Hangul => Self::Hangul,
            UnicodeScriptBlock::Hanja => Self::Hanja,
            UnicodeScriptBlock::Kana => Self::Kana,
            UnicodeScriptBlock::Latin => Self::Latin,
            UnicodeScriptBlock::Greek | UnicodeScriptBlock::Cyrillic => Self::GreekCyrillic,
            UnicodeScriptBlock::Arabic | UnicodeScriptBlock::Hebrew => Self::ArabicHebrew,
            UnicodeScriptBlock::Devanagari | UnicodeScriptBlock::Thai => Self::IndicThai,
            UnicodeScriptBlock::MathSymbols => Self::MathSymbol,
            UnicodeScriptBlock::BoxDrawing => Self::BoxDrawing,
            UnicodeScriptBlock::Emoji => Self::Emoji,
            UnicodeScriptBlock::CjkPunctuation => Self::YakumonoPunct,
            UnicodeScriptBlock::CommonPunctuation => Self::WesternPunct,
            UnicodeScriptBlock::PrivateUse => Self::Hangul,
            UnicodeScriptBlock::Unknown => Self::WesternPunct,
        }
    }

    /// Convert into Hancom's 7-language [`ScriptGroup`].
    #[inline]
    pub const fn to_script_group(self) -> ScriptGroup {
        match self {
            Self::Hangul | Self::YakumonoPunct => ScriptGroup::Hangul,
            Self::Hanja => ScriptGroup::Hanja,
            Self::Kana => ScriptGroup::Japanese,
            Self::Latin | Self::WesternPunct | Self::Whitespace | Self::Control => {
                ScriptGroup::Latin
            }
            Self::GreekCyrillic | Self::ArabicHebrew | Self::IndicThai => ScriptGroup::Other,
            Self::MathSymbol | Self::BoxDrawing | Self::Emoji => ScriptGroup::Symbol,
        }
    }

    /// Returns `true` if this script class is East Asian square-em prose (`Hangul`/`Hanja`/`Kana`).
    #[inline]
    pub const fn is_east_asian_prose(self) -> bool {
        matches!(self, Self::Hangul | Self::Hanja | Self::Kana)
    }
}

// ============================================================================
// Master Configuration (`MicroTypoConfig`)
// ============================================================================

/// Master configuration governing every stage of the [`MicroTypoEngine`] pipeline.
#[derive(Debug, Clone, PartialEq)]
pub struct MicroTypoConfig {
    /// 18-class JLREQ/KLREQ `aki` & yakumono punctuation compression settings.
    pub aki_yakumono: AkiYakumonoConfig,
    /// Hancom 4-tier optical justification cascade settings.
    pub justify: HancomJustifyConfig,
    /// River, hyphenation ladder, runt, and fitness-contrast optimizer settings.
    pub river_ladder: RiverLadderConfig,
    /// Multi-script 7-language `FontRef` & metric-matched `size-adjust` settings.
    pub font_fallback: FontFallbackConfig,
    /// Enable optical pair kerning (`OpticalKerningTable`) prior to justification.
    pub enable_optical_kerning: bool,
    /// Multiplier on optical pair kerning (`1.0` = standard).
    pub kerning_strength: f64,
    /// Enable optical margin protrusion (hanging punctuation on left/right edges).
    pub enable_margin_protrusion: bool,
    /// Margin protrusion profile from [`crate::renderer::typeset::optical::protrusion`].
    pub protrusion: ProtrusionConfig,
    /// Enable second-pass multi-line quality optimization (rivers, ladders, runts, fitness jumps).
    pub enable_quality_optimizer: bool,
}

impl Default for MicroTypoConfig {
    fn default() -> Self {
        Self::publication_book()
    }
}

impl MicroTypoConfig {
    /// Flagship publication-quality book typesetting preset: JLREQ/KLREQ 1/4-em `aki`,
    /// 0.5-em yakumono compression, 4-tier Hancom optical justification (`±2%` Hz),
    /// optical pair kerning, margin protrusion, and full river/ladder optimization.
    pub fn publication_book() -> Self {
        Self {
            aki_yakumono: AkiYakumonoConfig::klreq_hangul(),
            justify: HancomJustifyConfig::hancom_publication(),
            river_ladder: RiverLadderConfig::publication_standard(),
            font_fallback: FontFallbackConfig::publication_default(),
            enable_optical_kerning: true,
            kerning_strength: 1.0,
            enable_margin_protrusion: true,
            protrusion: ProtrusionConfig::standard(),
            enable_quality_optimizer: true,
        }
    }

    /// Strict Hancom Office compatibility preset (`1/6em` classic `aki`, `NeverJustify` last line,
    /// Windows Hancom fallback stack).
    pub fn hancom_strict() -> Self {
        Self {
            aki_yakumono: AkiYakumonoConfig::hancom_classic(),
            justify: HancomJustifyConfig::hancom_publication(),
            river_ladder: RiverLadderConfig::publication_standard(),
            font_fallback: FontFallbackConfig::windows_hancom(),
            enable_optical_kerning: true,
            kerning_strength: 1.0,
            enable_margin_protrusion: false,
            protrusion: ProtrusionConfig::disabled(),
            enable_quality_optimizer: true,
        }
    }

    /// Narrow multi-column editorial / newspaper preset: enables Latin hyphenation,
    /// 85% last-line snap-justify threshold, and strict river/ladder breaking.
    pub fn newspaper_narrow() -> Self {
        Self {
            aki_yakumono: AkiYakumonoConfig::jlreq_standard(),
            justify: HancomJustifyConfig::book_strict(),
            river_ladder: RiverLadderConfig::strict_book(),
            font_fallback: FontFallbackConfig::publication_default(),
            enable_optical_kerning: true,
            kerning_strength: 1.0,
            enable_margin_protrusion: true,
            protrusion: ProtrusionConfig::editorial(),
            enable_quality_optimizer: true,
        }
    }

    /// Fast draft preset disabling second-pass quality optimization and margin protrusion.
    pub fn fast_draft() -> Self {
        Self {
            aki_yakumono: AkiYakumonoConfig::hancom_classic(),
            justify: HancomJustifyConfig::hancom_publication(),
            river_ladder: RiverLadderConfig::publication_standard(),
            font_fallback: FontFallbackConfig::publication_default(),
            enable_optical_kerning: false,
            kerning_strength: 0.0,
            enable_margin_protrusion: false,
            protrusion: ProtrusionConfig::disabled(),
            enable_quality_optimizer: false,
        }
    }

    /// Adapt `self` to honor an HWP/HWPX [`ParaShape`]'s alignment, word-break, condense,
    /// and auto-space flags.
    pub fn adapted_for_para_shape(&self, para_shape: &ParaShape) -> Self {
        let mut cfg = self.clone();
        cfg.justify.alignment = para_shape.alignment;
        cfg.justify.break_latin_word = LatinBreakPolicy::from(para_shape.break_latin_word);
        cfg.justify.break_non_latin_word =
            NonLatinBreakPolicy::from(para_shape.break_non_latin_word);
        cfg.justify.condense_percent = para_shape.condense.min(75);
        cfg.aki_yakumono.enable_cjk_latin_aki =
            para_shape.auto_space_ea_en || cfg.aki_yakumono.enable_cjk_latin_aki;
        cfg.aki_yakumono.enable_cjk_digit_aki =
            para_shape.auto_space_ea_num || cfg.aki_yakumono.enable_cjk_digit_aki;
        cfg
    }
}

// ============================================================================
// Core Output Structures (`MicroAdjustedGlyph`, `MicroLineMetrics`, `MicroParagraphResult`)
// ============================================================================

/// Fully micro-adjusted glyph cell emitted by [`MicroTypoEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct MicroAdjustedGlyph {
    /// 0-based index of this glyph on the line.
    pub glyph_index: usize,
    /// Original UTF-8 cluster slice.
    pub text: String,
    /// Primary Unicode scalar value.
    pub primary_char: char,
    /// Unified micro-typography script bucket.
    pub script_class: TypoScriptClass,
    /// Detailed Unicode script/block classification.
    pub unicode_block: UnicodeScriptBlock,
    /// 18-class JLREQ/KLREQ yakumono classification.
    pub yakumono_class: YakumonoClass,
    /// Resolved Hancom 7-language [`ScriptGroup`] slot.
    pub hancom_slot: ScriptGroup,
    /// Resolved primary font family name.
    pub resolved_font_family: String,
    /// Full CSS fallback font-family declaration.
    pub css_font_family: String,
    /// Nominal font em size before optical `size-adjust` (px).
    pub base_em_size_px: f64,
    /// Optical `size-adjust` multiplier from metric matching.
    pub optical_size_adjust: f64,
    /// Effective rendered font size (`base_em_size_px * rel_size * optical_size_adjust`, px).
    pub effective_font_size_px: f64,
    /// Optical vertical baseline shift in CSS px (negative = raised upward in Y-down coordinates).
    pub baseline_shift_px: f64,
    /// Unadjusted base glyph advance (px).
    pub base_advance_px: f64,
    /// CJK–Latin `aki` micro-buffer inserted BEFORE this glyph (including Tier 2 delta, px).
    pub aki_before_px: f64,
    /// Left-bearing trim removed from this glyph by yakumono compression (px, `>= 0.0`).
    pub yakumono_trim_left_px: f64,
    /// Right-bearing trim removed from this glyph by yakumono compression (px, `>= 0.0`).
    pub yakumono_trim_right_px: f64,
    /// Pairwise optical kerning applied BEFORE this glyph (px).
    pub kerning_px: f64,
    /// Tier 1 inter-word space justification delta (px).
    pub justify_space_delta_px: f64,
    /// Tier 3 + quality-optimizer inter-character micro-tracking delta AFTER this glyph (px).
    pub justify_tracking_delta_px: f64,
    /// Tier 4 + quality-optimizer Hz `char_ratio` scale factor (clamped inside `[0.98, 1.02]`).
    pub hz_scale_ratio: f64,
    /// Margin protrusion horizontal offset applied to this glyph (px).
    pub protrusion_offset_px: f64,
    /// Final absolute X origin of the glyph box (px).
    pub final_x_px: f64,
    /// Final visual ink/glyph width (`base_advance_px * hz_scale_ratio`, px).
    pub final_glyph_width_px: f64,
    /// Final total advance to the next glyph (px).
    pub final_advance_px: f64,
    /// True if this glyph is inter-word whitespace.
    pub is_whitespace: bool,
    /// True if this glyph is a hyphen character.
    pub is_hyphen: bool,
}

/// Complete micro-typography metrics and positioned glyph stream for a single visual line.
#[derive(Debug, Clone, PartialEq)]
pub struct MicroLineMetrics {
    /// 0-based line index within the paragraph.
    pub line_index: usize,
    /// Nominal left margin X origin (px).
    pub slot_x_px: f64,
    /// Effective left X origin after margin protrusion (px).
    pub effective_origin_x_px: f64,
    /// Nominal available line width (px).
    pub available_width_px: f64,
    /// Effective target width including left+right optical margin hangs (px).
    pub effective_target_width_px: f64,
    /// Natural width after fallback metric-sizing, kerning, and aki/yakumono (before justify, px).
    pub natural_width_px: f64,
    /// Final rendered width after 4-tier justification and quality micro-adjustments (px).
    pub final_width_px: f64,
    /// Natural fill ratio `natural_width_px / available_width_px`.
    pub natural_fill_ratio: f64,
    /// Effective alignment executed for this line.
    pub effective_alignment: Alignment,
    /// How this line terminated.
    pub break_kind: LineBreakKind,
    /// Detailed 4-tier Hancom justification cascade breakdown.
    pub tier_breakdown: TierBreakdown,
    /// Total positive `aki` spacing inserted by the JLREQ/KLREQ FSM (px).
    pub aki_added_px: f64,
    /// Total yakumono punctuation bearing collapsed (including line edges, px).
    pub yakumono_collapsed_px: f64,
    /// Total pairwise optical kerning delta across the line (px).
    pub kerning_total_px: f64,
    /// Left margin optical protrusion hang (px).
    pub protrusion_left_px: f64,
    /// Right margin optical protrusion hang (px).
    pub protrusion_right_px: f64,
    /// Mean Hz `char_ratio` scale factor across visible scalable glyphs (`1.0` = unscaled).
    pub mean_hz_scale: f64,
    /// Mean space stretch multiplier (`1.0` = natural).
    pub mean_space_ratio: f64,
    /// Dimensionless optical adjustment ratio used by fitness classification.
    pub optical_adjustment_ratio: f64,
    /// TeX/Knuth-Plass 4-level optical density fitness class.
    pub fitness_class: LineFitnessClass,
    /// True if all yakumono trims satisfied non-clipping ink floors.
    pub verified_no_clipping: bool,
    /// Fully positioned micro-adjusted glyphs for this line.
    pub glyphs: Vec<MicroAdjustedGlyph>,
}

impl MicroLineMetrics {
    /// Extract all inter-word whitespace intervals (`WordSpaceGap`) for river analysis.
    pub fn extract_word_gaps(&self) -> Vec<WordSpaceGap> {
        let mut gaps = Vec::new();
        let mut gap_idx = 0usize;
        for g in &self.glyphs {
            if g.is_whitespace && g.final_advance_px > 0.25 {
                gaps.push(WordSpaceGap::new(
                    self.line_index,
                    gap_idx,
                    g.glyph_index,
                    g.final_x_px,
                    g.final_advance_px,
                ));
                gap_idx += 1;
            }
        }
        gaps
    }

    /// Build a [`QualityLineSnapshot`] from this line for [`MicroQualityOptimizer`].
    pub fn to_quality_snapshot(&self, line_height_px: f64) -> QualityLineSnapshot {
        let visible_char_count = self.glyphs.iter().filter(|g| !g.is_whitespace).count();
        let em_size_px = self
            .glyphs
            .iter()
            .map(|g| g.base_em_size_px)
            .fold(0.0f64, f64::max)
            .max(12.0);

        let full_text: String = self.glyphs.iter().map(|g| g.text.as_str()).collect();
        let trimmed = full_text.trim();
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        let word_count = words.len();
        let leading_token = words.first().copied().unwrap_or("").to_string();
        let trailing_token = words.last().copied().unwrap_or("").to_string();

        let ends_with_hyphen = self.break_kind == LineBreakKind::HyphenatedWrap
            || self
                .glyphs
                .iter()
                .rev()
                .find(|g| !g.is_whitespace)
                .is_some_and(|g| g.is_hyphen);

        // Estimate first & last word pixel widths accurately from positioned glyphs
        let first_word_width_px = measure_edge_word_width(&self.glyphs, false);
        let last_word_width_px = measure_edge_word_width(&self.glyphs, true);

        QualityLineSnapshot {
            line_index: self.line_index,
            slot_x: self.slot_x_px,
            available_width_px: self.available_width_px,
            final_width_px: self.final_width_px,
            em_size_px,
            line_height_px: line_height_px.max(em_size_px),
            visible_char_count,
            word_count,
            last_word_width_px,
            first_word_width_px,
            break_kind: self.break_kind,
            ends_with_hyphen,
            leading_token,
            trailing_token,
            optical_adjustment_ratio: self.optical_adjustment_ratio,
            word_gaps: self.extract_word_gaps(),
        }
    }
}

fn measure_edge_word_width(glyphs: &[MicroAdjustedGlyph], from_end: bool) -> f64 {
    let mut sum = 0.0;
    let mut started = false;
    if from_end {
        for g in glyphs.iter().rev() {
            if g.is_whitespace {
                if started {
                    break;
                }
                continue;
            }
            started = true;
            sum += g.final_advance_px;
        }
    } else {
        for g in glyphs {
            if g.is_whitespace {
                if started {
                    break;
                }
                continue;
            }
            started = true;
            sum += g.final_advance_px;
        }
    }
    sum
}

/// Input descriptor for one pre-wrapped line in standalone paragraph micro-typography.
#[derive(Debug, Clone, PartialEq)]
pub struct MicroParagraphInputLine {
    pub text: String,
    pub slot_x_px: f64,
    pub available_width_px: f64,
    pub line_height_px: f64,
    pub break_kind: LineBreakKind,
    pub has_tab_alignment_lock: bool,
}

impl MicroParagraphInputLine {
    /// Construct a standard soft-wrapped body line.
    pub fn soft_wrapped(text: impl Into<String>, available_width_px: f64) -> Self {
        Self {
            text: text.into(),
            slot_x_px: 0.0,
            available_width_px,
            line_height_px: 20.0,
            break_kind: LineBreakKind::SoftWrap,
            has_tab_alignment_lock: false,
        }
    }

    /// Construct a paragraph-ending line (`EndOfParagraph`).
    pub fn end_of_paragraph(text: impl Into<String>, available_width_px: f64) -> Self {
        Self {
            text: text.into(),
            slot_x_px: 0.0,
            available_width_px,
            line_height_px: 20.0,
            break_kind: LineBreakKind::EndOfParagraph,
            has_tab_alignment_lock: false,
        }
    }

    /// Construct a hyphenated wrapped line (`HyphenatedWrap`).
    pub fn hyphenated(text: impl Into<String>, available_width_px: f64) -> Self {
        Self {
            text: text.into(),
            slot_x_px: 0.0,
            available_width_px,
            line_height_px: 20.0,
            break_kind: LineBreakKind::HyphenatedWrap,
            has_tab_alignment_lock: false,
        }
    }
}

/// Complete multi-line paragraph output produced by [`MicroTypoEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct MicroParagraphResult {
    /// Micro-adjusted metrics and positioned glyphs for every visual line.
    pub lines: Vec<MicroLineMetrics>,
    /// Multi-line quality analysis & deterministic optimization report (before/after defects).
    pub quality_report: ParagraphQualityReport,
    /// Aggregate font fallback cascade summary across the entire paragraph.
    pub fallback_summary: FallbackCascadeSummary,
    /// Total `aki` spacing added across all lines (px).
    pub total_aki_added_px: f64,
    /// Total yakumono bearing collapsed across all lines (px).
    pub total_yakumono_collapsed_px: f64,
    /// Total typographic demerits prior to quality optimization.
    pub total_demerits_before: f64,
    /// Total typographic demerits after quality optimization.
    pub total_demerits_after: f64,
    /// True if second-pass deterministic quality adjustments were applied to any line.
    pub quality_pass_applied: bool,
}

// ============================================================================
// High-Level Publication Micro-Typography Engine (`MicroTypoEngine`)
// ============================================================================

/// Orchestrator unifying all 4 publication micro-typography subsystems:
/// Font Fallback + Optical `size-adjust`, 18-class JLREQ/KLREQ `aki`/Yakumono FSM,
/// Optical Kerning + Margin Protrusion, Hancom 4-Tier Justification Cascade, and
/// Multi-Line River/Ladder/Runt/Fitness Quality Optimization.
#[derive(Debug, Clone)]
pub struct MicroTypoEngine {
    config: MicroTypoConfig,
    kerning_table: OpticalKerningTable,
    fallback_resolver: FontFallbackResolver,
    justify_solver: HancomJustifySolver,
    quality_optimizer: MicroQualityOptimizer,
}

impl Default for MicroTypoEngine {
    fn default() -> Self {
        Self::new(MicroTypoConfig::default())
    }
}

impl MicroTypoEngine {
    /// Create a new [`MicroTypoEngine`] initialized with `config`.
    pub fn new(config: MicroTypoConfig) -> Self {
        let fallback_resolver = FontFallbackResolver::new(config.font_fallback.clone());
        let justify_solver = HancomJustifySolver::new(config.justify);
        let quality_optimizer = MicroQualityOptimizer::new(config.river_ladder);
        Self {
            config,
            kerning_table: OpticalKerningTable::builtin(),
            fallback_resolver,
            justify_solver,
            quality_optimizer,
        }
    }

    /// Replace the default built-in [`OpticalKerningTable`] with a custom override table.
    pub fn with_kerning_table(mut self, table: OpticalKerningTable) -> Self {
        self.kerning_table = table;
        self
    }

    /// Borrow the active [`MicroTypoConfig`].
    #[inline]
    pub fn config(&self) -> &MicroTypoConfig {
        &self.config
    }

    /// Borrow the underlying [`FontFallbackResolver`].
    #[inline]
    pub fn fallback_resolver(&self) -> &FontFallbackResolver {
        &self.fallback_resolver
    }

    /// Borrow the underlying [`HancomJustifySolver`].
    #[inline]
    pub fn justify_solver(&self) -> &HancomJustifySolver {
        &self.justify_solver
    }

    /// Borrow the underlying [`MicroQualityOptimizer`].
    #[inline]
    pub fn quality_optimizer(&self) -> &MicroQualityOptimizer {
        &self.quality_optimizer
    }

    /// Run the full single-line micro-typography pipeline on a UTF-8 text line:
    /// 1. Multi-script 7-language [`FontRef`] resolution + optical `size-adjust` & baseline shift.
    /// 2. 18-class JLREQ/KLREQ `aki` & yakumono punctuation compression FSM.
    /// 3. Optical pair kerning (`OpticalKerningTable`) & margin protrusion (`solve_line_protrusion`).
    /// 4. Hancom 4-tier optical justification cascade (`어간` → `aki` → `자간` → `±2%` Hz `char_ratio`).
    pub fn process_text_line(
        &self,
        line_index: usize,
        input: &MicroParagraphInputLine,
        font_ref: &FontRef,
        base_size_px: f64,
    ) -> MicroLineMetrics {
        let chars: Vec<char> = input.text.chars().collect();
        let n = chars.len();
        let em = base_size_px.max(1.0);

        if n == 0 {
            return MicroLineMetrics {
                line_index,
                slot_x_px: input.slot_x_px,
                effective_origin_x_px: input.slot_x_px,
                available_width_px: input.available_width_px.max(0.0),
                effective_target_width_px: input.available_width_px.max(0.0),
                natural_width_px: 0.0,
                final_width_px: 0.0,
                natural_fill_ratio: 0.0,
                effective_alignment: self.config.justify.alignment,
                break_kind: input.break_kind,
                tier_breakdown: TierBreakdown::default(),
                aki_added_px: 0.0,
                yakumono_collapsed_px: 0.0,
                kerning_total_px: 0.0,
                protrusion_left_px: 0.0,
                protrusion_right_px: 0.0,
                mean_hz_scale: 1.0,
                mean_space_ratio: 1.0,
                optical_adjustment_ratio: 0.0,
                fitness_class: LineFitnessClass::Decent,
                verified_no_clipping: true,
                glyphs: Vec::new(),
            };
        }

        // Stage 1: Font Fallback + Optical `size-adjust` per character
        let mut choices = Vec::with_capacity(n);
        let mut inherited_block: Option<UnicodeScriptBlock> = None;
        for &ch in &chars {
            let choice = self
                .fallback_resolver
                .resolve_char(ch, font_ref, em, inherited_block);
            if choice.script_block != UnicodeScriptBlock::CommonPunctuation {
                inherited_block = Some(choice.script_block);
            }
            choices.push(choice);
        }

        // Stage 2: 18-Class JLREQ/KLREQ `aki` & Yakumono FSM
        let mut aki_inputs = Vec::with_capacity(n);
        for (i, (&ch, choice)) in chars.iter().zip(choices.iter()).enumerate() {
            let eff_size = choice.metric_adjustment.effective_size_px;
            let raw_adv = estimate_canonical_advance_px(ch, eff_size);
            aki_inputs.push(AkiGlyphInput {
                ch,
                em_size_px: eff_size,
                advance_px: raw_adv,
                at_line_start: i == 0,
                at_line_end: i + 1 == n,
            });
        }
        let mut fsm = AkiYakumonoFsm::new(self.config.aki_yakumono);
        let aki_report = fsm.process_line(&aki_inputs);
        let verified_no_clipping = aki_report.verify_no_clipping();

        // Stage 3: Optical Pair Kerning & Margin Protrusion
        let mut kerning_px_vec = vec![0.0f64; n];
        let mut kerning_total_px = 0.0;
        if self.config.enable_optical_kerning && self.config.kerning_strength.abs() > 1e-6 {
            let strength = self.config.kerning_strength.clamp(0.0, 2.0);
            for i in 1..n {
                let left = chars[i - 1];
                let right = chars[i];
                if left.is_whitespace() || right.is_whitespace() {
                    continue;
                }
                let pair_sz = choices[i]
                    .metric_adjustment
                    .effective_size_px
                    .max(choices[i - 1].metric_adjustment.effective_size_px);
                let kern = self.kerning_table.lookup_px(left, right, pair_sz) * strength;
                // Avoid double-compressing fullwidth pairs already collapsed by yakumono FSM
                let adj_k = if aki_report.adjustments[i].incoming_action
                    == PairTransitionAction::CollapseHalfEm
                {
                    0.0
                } else {
                    kern
                };
                kerning_px_vec[i] = adj_k;
                kerning_total_px += adj_k;
            }
        }

        let first_vis = chars
            .iter()
            .enumerate()
            .find(|&(_, c)| !c.is_whitespace())
            .map(|(i, &c)| (c, choices[i].metric_adjustment.effective_size_px));
        let last_vis = chars
            .iter()
            .enumerate()
            .rev()
            .find(|&(_, c)| !c.is_whitespace())
            .map(|(i, &c)| (c, choices[i].metric_adjustment.effective_size_px));

        let protrusion_sol = if self.config.enable_margin_protrusion {
            solve_line_protrusion(
                first_vis,
                last_vis,
                input.slot_x_px,
                input.available_width_px,
                &self.config.protrusion,
            )
        } else {
            solve_line_protrusion(
                None,
                None,
                input.slot_x_px,
                input.available_width_px,
                &ProtrusionConfig::disabled(),
            )
        };

        // Stage 4: Hancom 4-Tier Optical Justification Cascade
        let mut visible_n = n;
        while visible_n > 0 && chars[visible_n - 1].is_whitespace() {
            visible_n -= 1;
        }

        let mut justify_inputs = Vec::with_capacity(n);
        for i in 0..n {
            let ch = chars[i];
            let adj = &aki_report.adjustments[i];
            let eff_size = choices[i].metric_adjustment.effective_size_px;
            let base_adv = aki_inputs[i].advance_px;
            let fixed_delta = kerning_px_vec[i] - adj.trim_left_px - adj.trim_right_px;
            let is_ws = ch.is_whitespace() && ch != '\u{3000}';
            let hz_scalable = !is_ws && classify_stretch_class(ch) != StretchClass::NonScalable;
            justify_inputs.push(JustifyGlyphInput {
                ch,
                script: choices[i].hancom_slot,
                em_size_px: eff_size,
                glyph_advance_px: base_adv,
                aki_before_px: adj.aki_before_px,
                aki_stretch_cap_px: adj.aki_before_stretch_px,
                aki_shrink_cap_px: adj.aki_before_shrink_px,
                fixed_delta_px: fixed_delta,
                is_whitespace: is_ws,
                is_trailing_invisible: i >= visible_n,
                hz_scalable,
            });
        }

        let line_ctx = JustifyLineContext {
            slot_x: protrusion_sol.effective_origin_x,
            available_width_px: protrusion_sol.effective_target_width_px,
            break_kind: input.break_kind,
            has_tab_alignment_lock: input.has_tab_alignment_lock,
        };
        let justify_res = self.justify_solver.solve_line(&justify_inputs, line_ctx);

        // Assemble MicroAdjustedGlyph stream
        let mut glyphs = Vec::with_capacity(n);
        let mut hz_sum = 0.0;
        let mut hz_count = 0usize;

        for i in 0..n {
            let ch = chars[i];
            let choice = &choices[i];
            let aki_adj = &aki_report.adjustments[i];
            let j_res = &justify_res.glyphs[i];
            let is_ws = justify_inputs[i].is_whitespace;
            let is_hyph = is_hyphen_char(ch);

            if !is_ws && i < visible_n {
                hz_sum += j_res.char_ratio_scale;
                hz_count += 1;
            }

            let mut s = String::new();
            s.push(ch);

            glyphs.push(MicroAdjustedGlyph {
                glyph_index: i,
                text: s,
                primary_char: ch,
                script_class: TypoScriptClass::classify_char(ch),
                unicode_block: choice.script_block,
                yakumono_class: aki_adj.class,
                hancom_slot: choice.hancom_slot,
                resolved_font_family: choice.primary_family.clone(),
                css_font_family: choice.css_font_family.clone(),
                base_em_size_px: em,
                optical_size_adjust: choice.metric_adjustment.size_adjust_factor,
                effective_font_size_px: choice.metric_adjustment.effective_size_px,
                baseline_shift_px: choice.metric_adjustment.baseline_shift_px,
                base_advance_px: aki_inputs[i].advance_px,
                aki_before_px: (aki_adj.aki_before_px + j_res.aki_delta_before_px).max(0.0),
                yakumono_trim_left_px: aki_adj.trim_left_px,
                yakumono_trim_right_px: aki_adj.trim_right_px,
                kerning_px: kerning_px_vec[i],
                justify_space_delta_px: j_res.space_delta_px,
                justify_tracking_delta_px: j_res.tracking_delta_after_px,
                hz_scale_ratio: j_res.char_ratio_scale,
                protrusion_offset_px: -protrusion_sol.left_hang_px,
                final_x_px: j_res.x_px,
                final_glyph_width_px: j_res.scaled_glyph_width_px,
                final_advance_px: j_res.final_advance_px,
                is_whitespace: is_ws,
                is_hyphen: is_hyph,
            });
        }

        let mean_hz_scale = if hz_count > 0 {
            hz_sum / hz_count as f64
        } else {
            1.0
        };
        let fitness_class =
            LineFitnessClass::from_adjustment_ratio(justify_res.optical_adjustment_ratio);

        MicroLineMetrics {
            line_index,
            slot_x_px: input.slot_x_px,
            effective_origin_x_px: justify_res.content_origin_x,
            available_width_px: input.available_width_px.max(0.0),
            effective_target_width_px: protrusion_sol.effective_target_width_px,
            natural_width_px: justify_res.natural_width_px,
            final_width_px: justify_res.final_width_px,
            natural_fill_ratio: justify_res.natural_fill_ratio,
            effective_alignment: justify_res.effective_alignment,
            break_kind: input.break_kind,
            tier_breakdown: justify_res.breakdown,
            aki_added_px: aki_report.total_aki_added_px,
            yakumono_collapsed_px: aki_report.total_yakumono_collapsed_px
                + aki_report.total_edge_trimmed_px,
            kerning_total_px,
            protrusion_left_px: protrusion_sol.left_hang_px,
            protrusion_right_px: protrusion_sol.right_hang_px,
            mean_hz_scale,
            mean_space_ratio: justify_res.mean_space_ratio,
            optical_adjustment_ratio: justify_res.optical_adjustment_ratio,
            fitness_class,
            verified_no_clipping,
            glyphs,
        }
    }

    /// Process a full multi-line paragraph:
    /// 1. Runs single-line micro-typography across all lines.
    /// 2. Evaluates visual word-space rivers, hyphenation ladders, edge stacks, orphan runts,
    ///    and tight/loose fitness contrast jumps via [`MicroQualityOptimizer`].
    /// 3. Applies deterministic [`LineMicroAdjustment`] micro-tracking / Hz / phase nudges back
    ///    onto affected lines (keeping Hz strictly within `[0.98, 1.02]` and preserving flush
    ///    margins on justified lines).
    pub fn process_paragraph(
        &self,
        input_lines: &[MicroParagraphInputLine],
        font_ref: &FontRef,
        base_size_px: f64,
    ) -> MicroParagraphResult {
        let mut lines = Vec::with_capacity(input_lines.len());
        let mut snapshots = Vec::with_capacity(input_lines.len());

        for (idx, line_in) in input_lines.iter().enumerate() {
            let metrics = self.process_text_line(idx, line_in, font_ref, base_size_px);
            snapshots.push(metrics.to_quality_snapshot(line_in.line_height_px));
            lines.push(metrics);
        }

        let quality_report = if self.config.enable_quality_optimizer {
            self.quality_optimizer.analyze_and_optimize(&snapshots)
        } else {
            let snap = evaluate_paragraph_quality(&snapshots, &self.config.river_ladder);
            ParagraphQualityReport {
                after: snap.clone(),
                before: snap,
                adjustments: Vec::new(),
                iterations_executed: 0,
                demerits_saved: 0.0,
            }
        };

        let mut quality_pass_applied = false;
        if self.config.enable_quality_optimizer {
            for adj in &quality_report.adjustments {
                if adj.is_active() && adj.line_index < lines.len() {
                    apply_micro_adjustment_to_line(&mut lines[adj.line_index], adj);
                    quality_pass_applied = true;
                }
            }
        }

        let fallback_summary = summarize_paragraph_fallbacks(&lines);
        let total_aki_added_px: f64 = lines.iter().map(|l| l.aki_added_px).sum();
        let total_yakumono_collapsed_px: f64 = lines.iter().map(|l| l.yakumono_collapsed_px).sum();
        let total_demerits_before = quality_report.before.total_demerits;
        let total_demerits_after = quality_report.after.total_demerits;

        MicroParagraphResult {
            lines,
            quality_report,
            fallback_summary,
            total_aki_added_px,
            total_yakumono_collapsed_px,
            total_demerits_before,
            total_demerits_after,
            quality_pass_applied,
        }
    }

    /// Direct integration bridge over existing renderer [`BrokenLine`] slices with Hancom
    /// [`ParaShape`], [`CharShape`], and optional [`DocInfo`].
    ///
    /// Mutates each [`BrokenLine`]'s clusters in place with the 18-class `aki`/yakumono FSM and
    /// Hancom 4-tier optical justification cascade, then evaluates paragraph-wide river/ladder/
    /// runt/fitness quality and returns a full [`MicroParagraphResult`].
    pub fn process_broken_lines(
        &self,
        broken_lines: &mut [BrokenLine],
        para_shape: &ParaShape,
        char_shape: &CharShape,
        doc_info: Option<&DocInfo>,
    ) -> MicroParagraphResult {
        let adapted = self.config.adapted_for_para_shape(para_shape);
        let adapted_engine =
            Self::new(adapted.clone()).with_kerning_table(self.kerning_table.clone());
        let font_ref = FontRef::from_char_shape(char_shape, doc_info);
        let base_size_px =
            crate::renderer::typeset::script::hwp_to_px(char_shape.base_size).max(1.0);

        let mut input_lines = Vec::with_capacity(broken_lines.len());
        for line in broken_lines.iter_mut() {
            let _aki_rep =
                apply_aki_yakumono_to_clusters(&mut line.clusters, &adapted.aki_yakumono);
            let _just_rep = justify_broken_line_optical(line, para_shape, Some(&adapted.justify));

            let vis_n = line.visible_cluster_count();
            let text: String = line.clusters[..vis_n]
                .iter()
                .map(|c| c.text.as_str())
                .collect();
            let line_h = (base_size_px * 1.45).max(14.0);
            input_lines.push(MicroParagraphInputLine {
                text,
                slot_x_px: line.slot_x,
                available_width_px: line.available_width_px,
                line_height_px: line_h,
                break_kind: line.break_kind,
                has_tab_alignment_lock: line.has_tab_alignment_lock,
            });
        }

        adapted_engine.process_paragraph(&input_lines, &font_ref, base_size_px)
    }
}

/// Apply a deterministic [`LineMicroAdjustment`] (river-breaking phase shift, subtle tracking
/// delta, and `±2%` bounded Hz `char_ratio` nudge) onto a [`MicroLineMetrics`] in place while
/// re-computing exact glyph X coordinates.
fn apply_micro_adjustment_to_line(line: &mut MicroLineMetrics, adj: &LineMicroAdjustment) {
    let n = line.glyphs.len();
    if n == 0 {
        return;
    }

    let hz_delta_factor = (adj.hz_scale_delta_percent.clamp(-2.0, 2.0)) / 100.0;
    let phase = adj.gap_phase_bias.clamp(-1.0, 1.0);

    // Apply subtle Hz nudge strictly clamped to [0.98, 1.02] + asymmetric micro-tracking phase
    // so river-aligned spaces shift horizontally while the overall line stays flush!
    let mut pen_x = line.effective_origin_x_px;
    let mut hz_sum = 0.0;
    let mut hz_cnt = 0usize;

    for (i, g) in line.glyphs.iter_mut().enumerate() {
        let pos_t = if n > 1 {
            (i as f64 / (n - 1) as f64) * 2.0 - 1.0 // [-1.0 at left .. +1.0 at right]
        } else {
            0.0
        };

        if !g.is_whitespace {
            let new_hz = (g.hz_scale_ratio + hz_delta_factor).clamp(0.98, 1.02);
            g.hz_scale_ratio = new_hz;
            g.final_glyph_width_px = (g.base_advance_px * new_hz).max(0.0);
            hz_sum += new_hz;
            hz_cnt += 1;

            // Asymmetric micro-tracking: positive on left half & negative on right half (or vice versa)
            // sums to ~0 net width delta while cleanly shifting interior space centers!
            let track_em = if phase.abs() > 1e-6 {
                -pos_t * phase * adj.tracking_delta_em.abs().max(0.012)
            } else {
                adj.tracking_delta_em
            };
            let track_px = g.base_em_size_px * track_em;
            g.justify_tracking_delta_px += track_px;
        }

        let adv = (g.final_glyph_width_px + g.aki_before_px + g.kerning_px
            - g.yakumono_trim_left_px
            - g.yakumono_trim_right_px
            + g.justify_space_delta_px
            + g.justify_tracking_delta_px)
            .max(0.0);

        g.final_x_px = pen_x + g.aki_before_px;
        g.final_advance_px = adv;
        pen_x += adv;
    }

    line.final_width_px = (pen_x - line.effective_origin_x_px).max(0.0);
    if hz_cnt > 0 {
        line.mean_hz_scale = hz_sum / hz_cnt as f64;
    }
}

/// Aggregate [`FallbackCascadeSummary`] across all glyphs in a processed paragraph.
fn summarize_paragraph_fallbacks(lines: &[MicroLineMetrics]) -> FallbackCascadeSummary {
    let mut chars_by_script: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen_slots = [false; ScriptGroup::COUNT];
    let mut run_count = 0usize;
    let mut min_sa = f64::INFINITY;
    let mut max_sa = 0.0f64;

    for line in lines {
        let mut prev_key: Option<(UnicodeScriptBlock, ScriptGroup, &str)> = None;
        for g in &line.glyphs {
            *chars_by_script
                .entry(g.unicode_block.tag().to_string())
                .or_insert(0) += 1;
            seen_slots[g.hancom_slot.index()] = true;
            if g.optical_size_adjust < min_sa {
                min_sa = g.optical_size_adjust;
            }
            if g.optical_size_adjust > max_sa {
                max_sa = g.optical_size_adjust;
            }
            let key = (
                g.unicode_block,
                g.hancom_slot,
                g.resolved_font_family.as_str(),
            );
            if prev_key != Some(key) {
                run_count += 1;
                prev_key = Some(key);
            }
        }
    }

    FallbackCascadeSummary {
        run_count,
        distinct_script_blocks: chars_by_script.len(),
        distinct_hancom_slots: seen_slots.iter().filter(|&&b| b).count(),
        min_size_adjust: if min_sa.is_finite() { min_sa } else { 1.0 },
        max_size_adjust: if max_sa > 0.0 { max_sa } else { 1.0 },
        chars_by_script,
    }
}

#[inline]
fn is_hyphen_char(ch: char) -> bool {
    matches!(ch, '-' | '\u{00AD}' | '\u{2010}' | '\u{2011}' | '\u{2013}')
}

//! Comprehensive 20-test unit suite for Wave 20 `renderer::typeset::micro_pro`.
//!
//! Covers:
//! - Hancom 4-tier optical justification cascade (`어간` → `aki` → `자간` → `±2%` Hz `char_ratio`)
//! - All 6 Hancom alignments (`Left`, `Right`, `Center`, `Justify`, `Distribute`, `DistributeSpace`)
//!   and last-line threshold rules
//! - `break_latin_word` (`KeepWord` / `Hyphenate` / `BreakWord`) & `break_non_latin_word`
//!   (`KeepWord` / `BreakChar`) + English/Latin hyphenation point detection
//! - 18-class JLREQ / KLREQ `aki` & yakumono punctuation compression FSM + 324-cell matrix invariants
//! - Consecutive bracket/stop collapsing (`」「`, `。」`, `、「`, `「（『`), line-edge half-em trim,
//!   middle-dot compression, and non-clipping safety floors
//! - Visual word-space river detection (3+ lines) + deterministic river breaking
//! - Hyphenation ladder (3+ consecutive hyphens) + edge-stack detection & mitigation
//! - Orphan short last-word (runt line) detection & pull-up/push-down mitigation
//! - Tight/loose fitness class contrast jump (`|diff| > 1`) detection & smoothing
//! - All 13+ Unicode script/block classifications + 7-language Hancom `FontRef` routing +
//!   OS fallback stacks + metric-matched optical `size-adjust` & baseline alignment
//! - End-to-end `MicroTypoEngine` paragraph pipeline, `BrokenLine` integration, and determinism.

use super::*;
use crate::model::{
    Alignment, BreakLatinWord, BreakNonLatinWord, CharShape, DocInfo, FontFace, ParaShape,
    ScriptGroup,
};
use crate::renderer::font_env::FontEnvironment;
use crate::renderer::typeset::line_break::{KinsokuRules, LineBreakKind, break_into_lines};
use crate::renderer::typeset::script::shape_text_run;
use crate::units::HwpUnit;

// ============================================================================
// Test Helpers
// ============================================================================

/// Helper constructing a clean `JustifyGlyphInput` vector from text with deterministic widths:
/// Hangul/CJK = `em_px`, Latin = `em_px * 0.5`, Space = `space_px`.
fn make_justify_inputs(
    text: &str,
    em_px: f64,
    space_px: f64,
    aki_em: f64,
) -> Vec<JustifyGlyphInput> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    for (i, &ch) in chars.iter().enumerate() {
        let is_ws = ch == ' ';
        let script = if is_ws {
            ScriptGroup::Hangul
        } else {
            classify_unicode_script_block(ch).to_hancom_script_group()
        };
        let glyph_adv = if is_ws {
            space_px
        } else if classify_yakumono_char(ch).is_cjk_body() {
            em_px
        } else {
            em_px * 0.5
        };

        let mut aki_before = 0.0;
        let mut aki_stretch = 0.0;
        let mut aki_shrink = 0.0;
        if i > 0 && aki_em > 0.0 && is_implicit_cjk_latin_boundary(chars[i - 1], ch) {
            aki_before = em_px * aki_em;
            aki_stretch = em_px * 0.125;
            aki_shrink = em_px * (aki_em * 0.5);
        }

        out.push(JustifyGlyphInput {
            ch,
            script,
            em_size_px: em_px,
            glyph_advance_px: glyph_adv,
            aki_before_px: aki_before,
            aki_stretch_cap_px: aki_stretch,
            aki_shrink_cap_px: aki_shrink,
            fixed_delta_px: 0.0,
            is_whitespace: is_ws,
            is_trailing_invisible: false,
            hz_scalable: !is_ws,
        });
    }
    out
}

/// Helper building a synthetic `QualityLineSnapshot` for river/ladder/runt/fitness tests.
#[allow(clippy::too_many_arguments)]
fn make_quality_line(
    line_index: usize,
    available_width_px: f64,
    final_width_px: f64,
    gap_centers: &[f64],
    gap_width_px: f64,
    optical_ratio: f64,
    break_kind: LineBreakKind,
    ends_with_hyphen: bool,
) -> QualityLineSnapshot {
    let word_gaps: Vec<WordSpaceGap> = gap_centers
        .iter()
        .enumerate()
        .map(|(gi, &cx)| {
            WordSpaceGap::new(
                line_index,
                gi,
                gi * 5 + 3,
                (cx - gap_width_px * 0.5).max(0.0),
                gap_width_px,
            )
        })
        .collect();
    let word_count = gap_centers.len() + 1;
    let visible_chars = (final_width_px / 9.0).round().max(1.0) as usize;
    QualityLineSnapshot {
        line_index,
        slot_x: 0.0,
        available_width_px,
        final_width_px,
        em_size_px: 14.0,
        line_height_px: 20.0,
        visible_char_count: visible_chars,
        word_count,
        last_word_width_px: 42.0,
        first_word_width_px: 38.0,
        break_kind,
        ends_with_hyphen,
        leading_token: format!("lead{line_index}"),
        trailing_token: format!("tail{line_index}"),
        optical_adjustment_ratio: optical_ratio,
        word_gaps,
    }
}

// ============================================================================
// Tests 1–6: Hancom Optical Justification 4-Tier Cascade & Alignment Rules
// ============================================================================

#[test]
fn test_hancom_justify_tier1_interword_space_only() {
    // 6 Hangul chars (6 * 12 = 72px) + 2 spaces (2 * 4 = 8px) = 80px natural
    // Tier 1 cap = 2 * 4.0 * (1.85 - 1.0) = 6.8px -> delta +4.0px fits completely in Tier 1!
    let inputs = make_justify_inputs("한글 문장 정렬", 12.0, 4.0, 0.0);
    let solver = HancomJustifySolver::new(HancomJustifyConfig::hancom_publication());
    let res = solver.solve_line(&inputs, JustifyLineContext::soft_wrapped(0.0, 84.0));

    assert!(res.was_justified);
    assert_eq!(
        res.breakdown.status,
        TierCascadeStatus::SatisfiedAtTier1Space
    );
    assert_eq!(res.breakdown.tier1_space_count, 2);
    assert!((res.breakdown.tier1_space_px - 4.0).abs() < 1e-6);
    assert!(res.breakdown.tier2_aki_px.abs() < 1e-9);
    assert!(res.breakdown.tier3_tracking_px.abs() < 1e-9);
    assert!(res.breakdown.tier4_hz_px.abs() < 1e-9);
    assert!((res.final_width_px - 84.0).abs() < 1e-5);
    assert!((res.mean_space_ratio - 1.5).abs() < 1e-5);
}

#[test]
fn test_hancom_justify_tier2_cjk_latin_aki_cascade() {
    // 1 space (4px -> Tier 1 cap = 3.4px) + 4 CJK-Latin aki boundaries (`글→R`, `t→문`, `서→A`, `I→테`)
    // Each aki stretch cap = 12 * 0.125 = 1.5px -> Tier 2 cap = 6.0px.
    // Request delta = +6.4px: Tier 1 saturates at 3.4px, Tier 2 absorbs remaining 3.0px cleanly!
    let inputs = make_justify_inputs("한글 Rust문서API테스트", 12.0, 4.0, 0.25);
    let natural: f64 = inputs
        .iter()
        .map(JustifyGlyphInput::natural_advance_px)
        .sum();
    let target = natural + 6.4;

    let solver = HancomJustifySolver::new(HancomJustifyConfig::hancom_publication());
    let res = solver.solve_line(&inputs, JustifyLineContext::soft_wrapped(10.0, target));

    assert!(res.was_justified);
    assert_eq!(res.breakdown.status, TierCascadeStatus::SatisfiedAtTier2Aki);
    assert!((res.breakdown.tier1_space_px - 3.4).abs() < 1e-5);
    assert!((res.breakdown.tier2_aki_px - 3.0).abs() < 1e-5);
    assert!(res.breakdown.tier2_aki_count >= 3);
    assert!(res.breakdown.tier3_tracking_px.abs() < 1e-9);
    assert!(res.breakdown.tier4_hz_px.abs() < 1e-9);
    assert!((res.final_width_px - target).abs() < 1e-4);
}

#[test]
fn test_hancom_justify_tier3_hangul_cjk_micro_tracking() {
    // 1 space (4px -> Tier 1 cap = 3.4px), zero CJK-Latin aki (space separates Hangul and Latin),
    // 5 Hangul-Hangul gaps (`한-글-문-서-작-성`) * 0.96px = 4.8px Tier 3 cap.
    // Latin word `"Rust"` must stay strictly unbroken under `LatinBreakPolicy::KeepWord`!
    let inputs = make_justify_inputs("한글문서작성 Rust", 12.0, 4.0, 0.0);
    let natural: f64 = inputs
        .iter()
        .map(JustifyGlyphInput::natural_advance_px)
        .sum();
    let target = natural + 6.0; // 3.4px Tier 1 + 2.6px Tier 3

    let mut cfg = HancomJustifyConfig::hancom_publication();
    cfg.break_latin_word = LatinBreakPolicy::KeepWord;
    cfg.break_non_latin_word = NonLatinBreakPolicy::BreakChar;

    let solver = HancomJustifySolver::new(cfg);
    let res = solver.solve_line(&inputs, JustifyLineContext::soft_wrapped(0.0, target));

    assert_eq!(
        res.breakdown.status,
        TierCascadeStatus::SatisfiedAtTier3Tracking
    );
    assert!((res.breakdown.tier1_space_px - 3.4).abs() < 1e-5);
    assert!((res.breakdown.tier3_tracking_px - 2.6).abs() < 1e-5);
    assert!(res.breakdown.tier4_hz_px.abs() < 1e-9);
    assert!((res.final_width_px - target).abs() < 1e-4);

    // Verify interior Latin word gaps (`R` idx 7, `u` idx 8, `s` idx 9) received ZERO tracking
    for (idx, g) in res.glyphs.iter().enumerate().take(10).skip(7) {
        assert!(
            g.tracking_delta_after_px.abs() < 1e-9,
            "interior Latin glyph {idx} must not receive tracking under KeepWord"
        );
    }
    // Verify Hangul gaps (`한`..`작`, indices 0..5) received positive micro-tracking
    for (idx, g) in res.glyphs.iter().enumerate().take(5) {
        assert!(
            g.tracking_delta_after_px > 0.4,
            "Hangul boundary {idx} should absorb Tier 3 micro-tracking"
        );
    }
}

#[test]
fn test_hancom_justify_tier4_hz_char_ratio_within_2_percent() {
    // Pure 10-syllable Hangul run (120px), zero spaces, zero aki, tight Tier 3 cap (0.02em -> 2.16px).
    // Delta = +4.0px -> Tier 3 takes 2.16px, Tier 4 Hz absorbs ~1.80px (+1.50% quantized within ±2%).
    let inputs = make_justify_inputs("대한민족출판조판엔진", 12.0, 4.0, 0.0);
    let natural: f64 = inputs
        .iter()
        .map(JustifyGlyphInput::natural_advance_px)
        .sum();
    let target = natural + 4.0;

    let mut cfg = HancomJustifyConfig::hancom_publication();
    cfg.tier3_max_cjk_tracking_em = 0.02;
    cfg.tier4_max_hz_stretch_percent = 2.0;
    cfg.tier4_max_hz_shrink_percent = -2.0;
    cfg.tier4_hz_step_percent = 0.25;

    let solver = HancomJustifySolver::new(cfg);
    let res = solver.solve_line(&inputs, JustifyLineContext::soft_wrapped(0.0, target));

    assert_eq!(res.breakdown.status, TierCascadeStatus::SatisfiedAtTier4Hz);
    assert!(res.breakdown.tier4_hz_px > 1.0);
    assert!(res.breakdown.tier4_hz_glyph_count == 10);
    assert!(res.breakdown.tier4_hz_percent > 0.0 && res.breakdown.tier4_hz_percent <= 2.0);
    for g in &res.glyphs {
        assert!(
            g.char_ratio_scale >= 0.98 - 1e-9 && g.char_ratio_scale <= 1.02 + 1e-9,
            "Hz char_ratio {} exceeded strict ±2% ceiling",
            g.char_ratio_scale
        );
    }

    // Also verify negative compression (overflow line) stays strictly >= 0.98 (-2%)
    let tight_target = natural - 5.0;
    let res_shrink =
        solver.solve_line(&inputs, JustifyLineContext::soft_wrapped(0.0, tight_target));
    assert!(res_shrink.breakdown.tier4_hz_px < 0.0);
    assert!(
        res_shrink.breakdown.tier4_hz_percent >= -2.0
            && res_shrink.breakdown.tier4_hz_percent < 0.0
    );
    for g in &res_shrink.glyphs {
        assert!(g.char_ratio_scale >= 0.98 - 1e-9 && g.char_ratio_scale <= 1.0 + 1e-9);
    }
}

#[test]
fn test_hancom_all_six_alignments_and_last_line_thresholds() {
    let inputs = make_justify_inputs("한글 정렬 시험", 12.0, 4.0, 0.0); // 6*12 + 2*4 = 80px
    let avail = 100.0;

    // 1. Left
    let mut cfg = HancomJustifyConfig::hancom_publication();
    cfg.alignment = Alignment::Left;
    let r_left = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::soft_wrapped(5.0, avail));
    assert!((r_left.content_origin_x - 5.0).abs() < 1e-6);
    assert!(!r_left.was_justified);

    // 2. Right
    cfg.alignment = Alignment::Right;
    let r_right = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::soft_wrapped(5.0, avail));
    assert!((r_right.content_origin_x - 25.0).abs() < 1e-6);

    // 3. Center
    cfg.alignment = Alignment::Center;
    let r_center = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::soft_wrapped(5.0, avail));
    assert!((r_center.content_origin_x - 15.0).abs() < 1e-6);

    // 4. Justify on EndOfParagraph: NeverJustify vs JustifyAboveThreshold(0.85)
    cfg.alignment = Alignment::Justify;
    cfg.last_line_rule = LastLineJustifyRule::NeverJustify;
    let r_last_never = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::end_of_paragraph(0.0, 90.0)); // 80/90 = 88.9%
    assert!(!r_last_never.was_justified);
    assert!(!r_last_never.last_line_threshold_triggered);

    cfg.last_line_rule = LastLineJustifyRule::JustifyAboveThreshold(0.85);
    let r_last_snap = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::end_of_paragraph(0.0, 90.0)); // 88.9% >= 85%
    assert!(r_last_snap.was_justified);
    assert!(r_last_snap.last_line_threshold_triggered);
    assert!((r_last_snap.final_width_px - 90.0).abs() < 0.25);

    let r_last_below = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::end_of_paragraph(0.0, 120.0)); // 66.7% < 85%
    assert!(!r_last_below.was_justified);
    assert!(!r_last_below.last_line_threshold_triggered);

    // 5. Distribute (`배분 정렬`): justifies EndOfParagraph AND centers single-char line
    cfg.alignment = Alignment::Distribute;
    let r_dist = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::end_of_paragraph(0.0, avail));
    assert!(r_dist.was_justified);
    assert!((r_dist.final_width_px - avail).abs() < 1e-4);

    let single = make_justify_inputs("한", 12.0, 4.0, 0.0);
    let r_dist_single = HancomJustifySolver::new(cfg)
        .solve_line(&single, JustifyLineContext::end_of_paragraph(0.0, avail));
    assert!((r_dist_single.content_origin_x - 44.0).abs() < 1e-5);

    // 6. DistributeSpace (`나눔 정렬` / DIVIDE): expands spaces on EndOfParagraph, falls back to Left if 0 spaces
    cfg.alignment = Alignment::DistributeSpace;
    let r_div = HancomJustifySolver::new(cfg)
        .solve_line(&inputs, JustifyLineContext::end_of_paragraph(0.0, avail));
    assert!(r_div.was_justified);
    assert_eq!(r_div.breakdown.tier1_space_count, 2);
    assert!((r_div.final_width_px - avail).abs() < 1e-4);

    let no_space = make_justify_inputs("한글문장", 12.0, 4.0, 0.0);
    let r_div_nospace = HancomJustifySolver::new(cfg)
        .solve_line(&no_space, JustifyLineContext::end_of_paragraph(0.0, avail));
    assert!(!r_div_nospace.was_justified);
    assert_eq!(r_div_nospace.effective_alignment, Alignment::Left);
}

#[test]
fn test_hancom_break_latin_and_non_latin_word_policies() {
    // Bidirectional model enum conversions
    assert_eq!(
        LatinBreakPolicy::from(BreakLatinWord::KeepWord),
        LatinBreakPolicy::KeepWord
    );
    assert_eq!(
        LatinBreakPolicy::from(BreakLatinWord::Hyphenation),
        LatinBreakPolicy::Hyphenate
    );
    assert_eq!(
        LatinBreakPolicy::from(BreakLatinWord::BreakWord),
        LatinBreakPolicy::BreakWord
    );
    assert_eq!(
        BreakLatinWord::from(LatinBreakPolicy::Hyphenate),
        BreakLatinWord::Hyphenation
    );
    assert_eq!(
        NonLatinBreakPolicy::from(BreakNonLatinWord::Word),
        NonLatinBreakPolicy::KeepWord
    );
    assert_eq!(
        NonLatinBreakPolicy::from(BreakNonLatinWord::Char),
        NonLatinBreakPolicy::BreakChar
    );
    assert_eq!(
        BreakNonLatinWord::from(NonLatinBreakPolicy::BreakChar),
        BreakNonLatinWord::Char
    );

    // Boundary permissions
    assert_eq!(
        evaluate_word_break_boundary(
            'a',
            'b',
            LatinBreakPolicy::KeepWord,
            NonLatinBreakPolicy::BreakChar
        ),
        WordBreakPermission::Forbidden
    );
    assert_eq!(
        evaluate_word_break_boundary(
            'a',
            'b',
            LatinBreakPolicy::Hyphenate,
            NonLatinBreakPolicy::BreakChar
        ),
        WordBreakPermission::HyphenBreak
    );
    assert_eq!(
        evaluate_word_break_boundary(
            'a',
            'b',
            LatinBreakPolicy::BreakWord,
            NonLatinBreakPolicy::BreakChar
        ),
        WordBreakPermission::LatinCharBreak
    );
    assert_eq!(
        evaluate_word_break_boundary(
            '한',
            '글',
            LatinBreakPolicy::KeepWord,
            NonLatinBreakPolicy::KeepWord
        ),
        WordBreakPermission::Forbidden
    );
    assert_eq!(
        evaluate_word_break_boundary(
            '한',
            '글',
            LatinBreakPolicy::KeepWord,
            NonLatinBreakPolicy::BreakChar
        ),
        WordBreakPermission::CjkCharBreak
    );
    // Kinsoku closing punctuation is always forbidden at line start
    assert_eq!(
        evaluate_word_break_boundary(
            '글',
            '。',
            LatinBreakPolicy::BreakWord,
            NonLatinBreakPolicy::BreakChar
        ),
        WordBreakPermission::Forbidden
    );

    // Deterministic English/Latin hyphenation points
    let pts_doc = find_latin_hyphen_points("documentation");
    assert!(
        !pts_doc.is_empty(),
        "documentation must expose valid hyphenation points"
    );
    let pts_letter = find_latin_hyphen_points("letter");
    assert!(
        pts_letter.contains(&3),
        "double consonant split `let-ter` expected at index 3"
    );
    let pts_soft = find_latin_hyphen_points("hy\u{00AD}phen");
    assert_eq!(
        pts_soft,
        vec![3],
        "explicit U+00AD soft hyphen must be honored directly"
    );
}

// ============================================================================
// Tests 7–10: 18-Class JLREQ / KLREQ `aki` & Yakumono Compression FSM
// ============================================================================

#[test]
fn test_aki_yakumono_18_class_classification_completeness() {
    assert_eq!(YakumonoClass::COUNT, 18);
    assert_eq!(YakumonoClass::ALL.len(), 18);
    for (idx, &cls) in YakumonoClass::ALL.iter().enumerate() {
        assert_eq!(cls.index(), idx);
        assert_eq!(YakumonoClass::from_index(idx), Some(cls));
        assert!(!cls.short_label().is_empty());
    }
    assert_eq!(YakumonoClass::from_index(18), None);

    // Verify canonical sample characters map to every single one of the 18 classes
    let samples: [(char, YakumonoClass); 18] = [
        ('「', YakumonoClass::OpenBracket),
        ('」', YakumonoClass::CloseBracket),
        ('。', YakumonoClass::FullStop),
        ('、', YakumonoClass::Comma),
        ('・', YakumonoClass::MiddleDot),
        ('：', YakumonoClass::ColonSemicolon),
        ('！', YakumonoClass::DividedPunct),
        ('—', YakumonoClass::Inseparable),
        ('₩', YakumonoClass::PrefixSymbol),
        ('℃', YakumonoClass::PostfixUnit),
        ('한', YakumonoClass::HangulSyllable),
        ('韓', YakumonoClass::HanjaIdeograph),
        ('あ', YakumonoClass::HiraganaKatakana),
        ('A', YakumonoClass::WesternAlpha),
        ('7', YakumonoClass::WesternDigit),
        ('±', YakumonoClass::NumericUnit),
        ('\u{3000}', YakumonoClass::IdeographicSpace),
        (' ', YakumonoClass::WordSpace),
    ];
    for (ch, expected) in samples {
        assert_eq!(
            classify_yakumono_char(ch),
            expected,
            "character `{ch}` misclassified"
        );
    }

    // Verify all 324 cells (`18 × 18`) satisfy `min <= nominal <= max` and `[-0.5, +0.5]` bounds
    assert!(validate_aki_yakumono_matrix());
}

#[test]
fn test_aki_quarter_em_cjk_latin_and_numeric_context() {
    let em = 16.0;
    let inputs = text_to_aki_inputs("한글Rust2026년", em);
    let report = solve_aki_yakumono_glyphs(&inputs, &AkiYakumonoConfig::klreq_hangul());

    // Exact 1/4-em (4.0px) aki at `글` -> `R` (idx 2) and `6` -> `년` (idx 10)
    assert_eq!(report.aki_boundary_count, 2);
    assert!((report.adjustments[2].aki_before_px - 4.0).abs() < 1e-6);
    assert!((report.adjustments[10].aki_before_px - 4.0).abs() < 1e-6);
    assert!((report.total_aki_added_px - 8.0).abs() < 1e-6);
    // Zero aki inside Latin `"Rust"` or between `"Rust"` and `"2026"`
    for adj in &report.adjustments[3..10] {
        assert!(adj.aki_before_px.abs() < 1e-9);
    }
    assert!(report.verify_no_clipping());

    // Numeric context promotion: `.`, `,`, `:` flanked by digits become NumericUnit with zero spurious aki/collapse
    let num_inputs = text_to_aki_inputs("원주율3.14와1,000원12:30분", em);
    let num_rep = solve_aki_yakumono_glyphs(&num_inputs, &AkiYakumonoConfig::klreq_hangul());
    let dot_idx = "원주율3.14와1,000원12:30분"
        .chars()
        .position(|c| c == '.')
        .unwrap();
    let comma_idx = "원주율3.14와1,000원12:30분"
        .chars()
        .position(|c| c == ',')
        .unwrap();
    let colon_idx = "원주율3.14와1,000원12:30분"
        .chars()
        .position(|c| c == ':')
        .unwrap();
    assert_eq!(
        num_rep.adjustments[dot_idx].class,
        YakumonoClass::NumericUnit
    );
    assert_eq!(
        num_rep.adjustments[comma_idx].class,
        YakumonoClass::NumericUnit
    );
    assert_eq!(
        num_rep.adjustments[colon_idx].class,
        YakumonoClass::NumericUnit
    );
    assert!(num_rep.adjustments[dot_idx].aki_before_px.abs() < 1e-9);
    assert!(num_rep.adjustments[dot_idx].total_trim_px().abs() < 1e-9);
    assert!(num_rep.verify_no_clipping());
}

#[test]
fn test_yakumono_consecutive_bracket_and_fullstop_collapsing() {
    let em = 16.0;
    let cfg = AkiYakumonoConfig::jlreq_standard();

    // 1. `」「` -> 0.5em (8.0px) collapse split cleanly across facing bearings without clipping
    let rep_close_open = solve_aki_yakumono_glyphs(&text_to_aki_inputs("가」「나", em), &cfg);
    assert!((rep_close_open.total_yakumono_collapsed_px - 8.0).abs() < 1e-6);
    assert_eq!(rep_close_open.collapse_pair_count, 1);
    assert!(rep_close_open.verify_no_clipping());

    // 2. `。」` -> 0.5em (8.0px) collapse
    let rep_stop_close = solve_aki_yakumono_glyphs(&text_to_aki_inputs("가。」나", em), &cfg);
    assert!((rep_stop_close.total_yakumono_collapsed_px - 8.0).abs() < 1e-6);
    assert!(rep_stop_close.verify_no_clipping());

    // 3. `、「` -> 0.5em (8.0px) collapse
    let rep_comma_open = solve_aki_yakumono_glyphs(&text_to_aki_inputs("가、「나", em), &cfg);
    assert!((rep_comma_open.total_yakumono_collapsed_px - 8.0).abs() < 1e-6);
    assert!(rep_comma_open.verify_no_clipping());

    // 4. Deep triple nested brackets `가「（『나』）」다`: must collapse multiple pairs cleanly with ZERO clipping!
    let rep_triple = solve_aki_yakumono_glyphs(&text_to_aki_inputs("가「（『나』）」다", em), &cfg);
    assert!(rep_triple.collapse_pair_count >= 4);
    assert!(rep_triple.total_yakumono_collapsed_px >= 24.0);
    assert!(rep_triple.verify_no_clipping());
    for adj in &rep_triple.adjustments {
        assert!(
            adj.adjusted_advance_px + 1e-6 >= adj.min_non_clipping_advance_px,
            "glyph `{}` clipped below floor: {} < {}",
            adj.ch,
            adj.adjusted_advance_px,
            adj.min_non_clipping_advance_px
        );
    }
}

#[test]
fn test_yakumono_line_edge_half_em_trim_and_middle_dot() {
    let em = 16.0;
    let inputs = text_to_aki_inputs("「한국어・일본어」", em);
    let rep = solve_aki_yakumono_glyphs(&inputs, &AkiYakumonoConfig::jlreq_standard());

    // Line-start `「` trims 0.5em (8.0px) left bearing; line-end `」` trims 0.5em (8.0px) right bearing
    assert!((rep.adjustments[0].trim_left_px - 8.0).abs() < 1e-6);
    let last = rep.adjustments.len() - 1;
    assert!((rep.adjustments[last].trim_right_px - 8.0).abs() < 1e-6);
    assert!((rep.total_edge_trimmed_px - 16.0).abs() < 1e-6);

    // Middle dot `・` (idx 4) compresses bearings without violating 0.5em ink floor (8.0px)
    assert_eq!(rep.adjustments[4].class, YakumonoClass::MiddleDot);
    assert!(rep.adjustments[4].total_trim_px() > 0.0);
    assert!(rep.adjustments[4].adjusted_advance_px >= 8.0 - 1e-6);
    assert!(rep.verify_no_clipping());

    // FixedFullWidth disables all aki and yakumono trims
    let rep_fixed = solve_aki_yakumono_glyphs(&inputs, &AkiYakumonoConfig::fixed_fullwidth());
    assert!(rep_fixed.total_aki_added_px.abs() < 1e-9);
    assert!(rep_fixed.total_yakumono_collapsed_px.abs() < 1e-9);
    assert!(rep_fixed.total_edge_trimmed_px.abs() < 1e-9);
}

// ============================================================================
// Tests 11–15: River, Hyphen-Ladder, Orphan Runt & Fitness Contrast Optimizer
// ============================================================================

#[test]
fn test_river_detection_across_3_plus_lines() {
    let cfg = RiverLadderConfig::publication_standard();

    // 4 lines with a clear vertical word-space river around x = 120px
    let aligned_lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[60.0, 120.0, 210.0],
            6.5,
            0.3,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[45.0, 121.0, 235.0],
            7.0,
            0.3,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[75.0, 119.5, 195.0],
            6.8,
            0.3,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            3,
            300.0,
            300.0,
            &[55.0, 121.5, 220.0],
            6.2,
            0.3,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];
    let rivers = detect_word_space_rivers(&aligned_lines, &cfg);
    assert_eq!(rivers.len(), 1);
    assert_eq!(rivers[0].line_span(), 4);
    assert_eq!(rivers[0].start_line, 0);
    assert_eq!(rivers[0].end_line, 3);
    assert!((rivers[0].mean_center_x - 120.5).abs() < 2.0);
    assert!(rivers[0].demerits > 0.0);
    assert!(rivers[0].severity >= RiverSeverity::Severe);

    // 4 lines with cleanly staggered spaces -> zero rivers
    let staggered_lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[50.0, 110.0, 200.0],
            5.5,
            0.2,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[75.0, 145.0, 235.0],
            5.5,
            0.2,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[40.0, 175.0, 255.0],
            5.5,
            0.2,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            3,
            300.0,
            300.0,
            &[95.0, 130.0, 215.0],
            5.5,
            0.2,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];
    let no_rivers = detect_word_space_rivers(&staggered_lines, &cfg);
    assert!(
        no_rivers.is_empty(),
        "staggered spaces must not trigger false-positive rivers"
    );
}

#[test]
fn test_river_mitigation_breaks_alignment_deterministically() {
    let opt = MicroQualityOptimizer::new(RiverLadderConfig::publication_standard());
    let lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[60.0, 120.0, 210.0],
            7.0,
            0.35,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[45.0, 120.5, 235.0],
            7.0,
            0.35,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[75.0, 119.5, 195.0],
            7.0,
            0.35,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            3,
            300.0,
            300.0,
            &[55.0, 120.0, 220.0],
            7.0,
            0.35,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];

    let rep1 = opt.analyze_and_optimize(&lines);
    let rep2 = opt.analyze_and_optimize(&lines);

    // Deterministic repeatability
    assert_eq!(rep1, rep2);
    assert_eq!(rep1.before.rivers.len(), 1);
    assert!(
        rep1.after.rivers.is_empty(),
        "optimizer must eliminate the 4-line river"
    );
    assert!(rep1.improved());
    assert!(rep1.demerits_saved > 0.0);
    // Alternating interior lines received BreakRiver micro-adjustments within ±2% Hz
    assert!(
        rep1.adjustments[1]
            .reasons
            .contains(&MicroAdjustmentReason::BreakRiver)
    );
    assert!(rep1.adjustments[1].hz_scale_delta_percent.abs() <= 2.0);
}

#[test]
fn test_hyphenation_ladder_detection_and_mitigation() {
    let opt = MicroQualityOptimizer::new(RiverLadderConfig::publication_standard());
    let mut lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[80.0, 180.0],
            4.5,
            0.1,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[60.0, 150.0],
            4.5,
            0.2,
            LineBreakKind::HyphenatedWrap,
            true,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[95.0, 210.0],
            4.5,
            0.05,
            LineBreakKind::HyphenatedWrap,
            true,
        ),
        make_quality_line(
            3,
            300.0,
            300.0,
            &[50.0, 165.0],
            4.5,
            0.25,
            LineBreakKind::HyphenatedWrap,
            true,
        ),
        make_quality_line(
            4,
            300.0,
            210.0,
            &[70.0, 140.0],
            4.5,
            0.0,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];
    // Also add 3 identical trailing tokens on lines 0..=2 to test edge-stack detection
    lines[0].trailing_token = "에서".to_string();
    lines[1].trailing_token = "에서".to_string();
    lines[2].trailing_token = "에서".to_string();

    let stacks = detect_edge_stacks(&lines, opt.config());
    assert_eq!(stacks.len(), 1);
    assert_eq!(stacks[0].repeated_token, "에서");
    assert!(stacks[0].is_trailing_edge);

    let rep = opt.analyze_and_optimize(&lines);
    assert_eq!(rep.before.hyphen_ladders.len(), 1);
    assert_eq!(rep.before.hyphen_ladders[0].start_line, 1);
    assert_eq!(rep.before.hyphen_ladders[0].end_line, 3);
    assert_eq!(rep.before.hyphen_ladders[0].target_break_line, 2);
    assert!(
        rep.after.hyphen_ladders.is_empty(),
        "middle line perturbation must break the 3-hyphen ladder"
    );
    assert!(
        rep.adjustments[2]
            .reasons
            .contains(&MicroAdjustmentReason::BreakHyphenLadder)
    );
    assert!(rep.improved());
}

#[test]
fn test_orphan_runt_line_detection_and_mitigation() {
    let opt = MicroQualityOptimizer::new(RiverLadderConfig::publication_standard());
    let mut lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[70.0, 150.0, 230.0],
            4.5,
            0.1,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[55.0, 135.0, 215.0],
            4.5,
            0.1,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[85.0, 165.0, 245.0],
            4.5,
            0.1,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            3,
            300.0,
            22.0,
            &[],
            4.0,
            0.0,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];
    lines[3].visible_char_count = 2;
    lines[3].word_count = 1;

    let runt = detect_runt_line(&lines, opt.config())
        .expect("short 2-char final line must be flagged as runt");
    assert_eq!(runt.line_index, 3);
    assert!(runt.fill_ratio < 0.10);
    assert_eq!(
        runt.recommended_strategy,
        RuntMitigationStrategy::PullUpIntoPreviousLines
    );

    let rep = opt.analyze_and_optimize(&lines);
    assert!(rep.before.runt_defect.is_some());
    assert!(
        rep.after.runt_defect.is_none(),
        "optimizer must mitigate the orphan runt line"
    );
    assert!(rep.demerits_saved > 0.0);
    assert!(
        rep.adjustments[2]
            .reasons
            .contains(&MicroAdjustmentReason::MitigateRuntPullUp)
    );
}

#[test]
fn test_fitness_class_tight_loose_contrast_detection() {
    assert_eq!(
        LineFitnessClass::from_adjustment_ratio(-0.8),
        LineFitnessClass::Tight
    );
    assert_eq!(
        LineFitnessClass::from_adjustment_ratio(0.0),
        LineFitnessClass::Decent
    );
    assert_eq!(
        LineFitnessClass::from_adjustment_ratio(0.75),
        LineFitnessClass::Loose
    );
    assert_eq!(
        LineFitnessClass::from_adjustment_ratio(1.35),
        LineFitnessClass::VeryLoose
    );
    assert!(LineFitnessClass::Tight.has_contrast_jump(LineFitnessClass::Loose));
    assert!(!LineFitnessClass::Decent.has_contrast_jump(LineFitnessClass::Loose));

    let opt = MicroQualityOptimizer::new(RiverLadderConfig::publication_standard());
    let lines = vec![
        make_quality_line(
            0,
            300.0,
            300.0,
            &[70.0, 180.0],
            3.5,
            -0.80,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            1,
            300.0,
            300.0,
            &[90.0, 210.0],
            7.5,
            1.35,
            LineBreakKind::SoftWrap,
            false,
        ),
        make_quality_line(
            2,
            300.0,
            300.0,
            &[55.0, 155.0],
            3.5,
            -0.75,
            LineBreakKind::EndOfParagraph,
            false,
        ),
    ];

    let jumps = detect_fitness_jumps(&lines, opt.config());
    assert_eq!(jumps.len(), 2);
    assert_eq!(jumps[0].upper_fitness, LineFitnessClass::Tight);
    assert_eq!(jumps[0].lower_fitness, LineFitnessClass::VeryLoose);
    assert_eq!(jumps[0].class_distance, 3);

    let rep = opt.analyze_and_optimize(&lines);
    assert!(rep.before.fitness_jumps.len() == 2);
    assert!(
        rep.after.total_demerits < rep.before.total_demerits,
        "smoothing tight/loose contrast must reduce total demerits"
    );
    assert!(
        rep.adjustments[1]
            .reasons
            .contains(&MicroAdjustmentReason::SmoothFitnessContrast)
    );
}

// ============================================================================
// Tests 16–18: Multi-Script Fallback Chain & Metric-Matched Size-Adjust
// ============================================================================

#[test]
fn test_font_fallback_unicode_script_block_routing() {
    let cases: [(char, UnicodeScriptBlock, ScriptGroup); 14] = [
        ('한', UnicodeScriptBlock::Hangul, ScriptGroup::Hangul),
        ('韓', UnicodeScriptBlock::Hanja, ScriptGroup::Hanja),
        ('あ', UnicodeScriptBlock::Kana, ScriptGroup::Japanese),
        ('ア', UnicodeScriptBlock::Kana, ScriptGroup::Japanese),
        ('A', UnicodeScriptBlock::Latin, ScriptGroup::Latin),
        ('Ω', UnicodeScriptBlock::Greek, ScriptGroup::Other),
        ('Ж', UnicodeScriptBlock::Cyrillic, ScriptGroup::Other),
        ('ع', UnicodeScriptBlock::Arabic, ScriptGroup::Other),
        ('א', UnicodeScriptBlock::Hebrew, ScriptGroup::Other),
        ('अ', UnicodeScriptBlock::Devanagari, ScriptGroup::Other),
        ('ก', UnicodeScriptBlock::Thai, ScriptGroup::Other),
        ('∑', UnicodeScriptBlock::MathSymbols, ScriptGroup::Symbol),
        ('┌', UnicodeScriptBlock::BoxDrawing, ScriptGroup::Symbol),
        ('🚀', UnicodeScriptBlock::Emoji, ScriptGroup::Symbol),
    ];

    for (ch, expected_block, expected_slot) in cases {
        let block = classify_unicode_script_block(ch);
        assert_eq!(
            block, expected_block,
            "char `{ch}` wrong UnicodeScriptBlock"
        );
        assert_eq!(
            block.to_hancom_script_group(),
            expected_slot,
            "block `{block:?}` wrong Hancom 7-language slot"
        );
    }

    assert!(UnicodeScriptBlock::Arabic.is_rtl());
    assert!(UnicodeScriptBlock::Hebrew.is_rtl());
    assert!(!UnicodeScriptBlock::Hangul.is_rtl());
    assert!(UnicodeScriptBlock::Hangul.is_cjk_em_box());
}

#[test]
fn test_font_fallback_hancom_7_language_font_ref() {
    let doc_info = DocInfo {
        fonts: vec![
            FontFace::new(0, "함초롬바탕").with_script(ScriptGroup::Hangul),
            FontFace::new(1, "Georgia").with_script(ScriptGroup::Latin),
            FontFace::new(2, "Noto Serif CJK KR").with_script(ScriptGroup::Hanja),
            FontFace::new(3, "Yu Mincho").with_script(ScriptGroup::Japanese),
            FontFace::new(4, "Noto Serif").with_script(ScriptGroup::Other),
            FontFace::new(5, "STIX Two Math").with_script(ScriptGroup::Symbol),
            FontFace::new(6, "DejaVu Sans Mono").with_script(ScriptGroup::User),
        ],
        ..DocInfo::default()
    };
    let cs = CharShape {
        font_ids: [0, 1, 2, 3, 4, 5, 6],
        rel_sizes: [100, 100, 95, 100, 100, 105, 100],
        ..CharShape::default()
    };

    let font_ref = FontRef::from_char_shape(&cs, Some(&doc_info));
    assert_eq!(font_ref.hangul.font_name, "함초롬바탕");
    assert_eq!(font_ref.latin.font_name, "Georgia");
    assert_eq!(font_ref.hanja.font_name, "Noto Serif CJK KR");
    assert_eq!(font_ref.hanja.rel_size_percent, 95);
    assert_eq!(font_ref.japanese.font_name, "Yu Mincho");
    assert_eq!(font_ref.other.font_name, "Noto Serif");
    assert_eq!(font_ref.symbol.font_name, "STIX Two Math");
    assert_eq!(font_ref.user.font_name, "DejaVu Sans Mono");

    // Verify OS fallback stacks adapt cleanly across Windows, macOS, and Linux
    let win_hangul = os_fallback_stack(
        UnicodeScriptBlock::Hangul,
        FontStyleClass::Sans,
        OsPlatformProfile::Windows,
    );
    let mac_hangul = os_fallback_stack(
        UnicodeScriptBlock::Hangul,
        FontStyleClass::Sans,
        OsPlatformProfile::MacOs,
    );
    let lin_hangul = os_fallback_stack(
        UnicodeScriptBlock::Hangul,
        FontStyleClass::Sans,
        OsPlatformProfile::Linux,
    );
    assert_eq!(win_hangul[0], "맑은 고딕");
    assert_eq!(mac_hangul[0], "Apple SD Gothic Neo");
    assert_eq!(lin_hangul[0], "Noto Sans CJK KR");

    // Verify full mixed-script run segmentation activates all specialized stacks
    let resolver = FontFallbackResolver::new(FontFallbackConfig::publication_default());
    let (runs, summary) = resolver.resolve_runs("한글English漢字かなΩЖعאअก∑┌🚀", &font_ref, 16.0);
    assert!(runs.len() >= 10);
    assert!(summary.distinct_script_blocks >= 10);
    assert!(summary.distinct_hancom_slots >= 5);
}

#[test]
fn test_font_fallback_metric_matched_size_adjust_alignment() {
    let font_ref = FontRef::hancom_batang_serif(); // 함초롬바탕 (x=0.520, cap=0.740) + Times New Roman (x=0.448, cap=0.662) + Cambria Math
    let resolver = FontFallbackResolver::new(FontFallbackConfig::publication_default());

    let hangul_ch = resolver.resolve_char('한', &font_ref, 16.0, None);
    let latin_ch = resolver.resolve_char('A', &font_ref, 16.0, Some(UnicodeScriptBlock::Hangul));
    let math_ch = resolver.resolve_char('∑', &font_ref, 16.0, Some(UnicodeScriptBlock::Hangul));

    // Anchor font matches itself at exact 1.0
    assert!((hangul_ch.metric_adjustment.size_adjust_factor - 1.0).abs() < 1e-9);
    // Times New Roman has notably smaller x-height/cap-height than 함초롬바탕 -> positive optical boost (> 1.08)
    assert!(
        latin_ch.metric_adjustment.size_adjust_factor > 1.08
            && latin_ch.metric_adjustment.size_adjust_factor <= 1.28,
        "Times New Roman inside 함초롬바탕 must receive optical size-adjust boost, got {}",
        latin_ch.metric_adjustment.size_adjust_factor
    );
    assert!(latin_ch.metric_adjustment.effective_size_px > 17.0);

    // Math symbols use MathAxisCenter and compute optical vertical alignment shift
    assert_eq!(
        math_ch.metric_adjustment.mode_used,
        MetricMatchMode::MathAxisCenter
    );
    assert!(math_ch.metric_adjustment.baseline_shift_px.abs() > 0.1);
    assert!(math_ch.css_font_family.contains("math"));

    // Disabled metric match mode returns exact 1.0 size-adjust
    let mut disabled_cfg = FontFallbackConfig::publication_default();
    disabled_cfg.metric_match_mode = MetricMatchMode::Disabled;
    let disabled_resolver = FontFallbackResolver::new(disabled_cfg);
    let latin_raw = disabled_resolver.resolve_char('A', &font_ref, 16.0, None);
    assert!((latin_raw.metric_adjustment.size_adjust_factor - 1.0).abs() < 1e-9);
}

// ============================================================================
// Tests 19–20: End-to-End MicroTypoEngine Pipeline & BrokenLine Integration
// ============================================================================

#[test]
fn test_micro_typo_engine_end_to_end_paragraph_pipeline() {
    let engine = MicroTypoEngine::new(MicroTypoConfig::publication_book());
    let font_ref = FontRef::hancom_batang_serif();
    let em = 14.0;

    let paragraph = vec![
        MicroParagraphInputLine::soft_wrapped("「한글Rust2026년 출판 조판」의 핵심은", 290.0),
        MicroParagraphInputLine::soft_wrapped("약물 압축（「예시。」）과 ∑=α 수식 정렬,", 290.0),
        MicroParagraphInputLine::end_of_paragraph("그리고 균일한 시각 밀도 유지이다.", 290.0),
    ];

    let result = engine.process_paragraph(&paragraph, &font_ref, em);
    assert_eq!(result.lines.len(), 3);
    assert!(
        result.total_aki_added_px > 0.0,
        "CJK-Latin aki must be inserted"
    );
    assert!(
        result.total_yakumono_collapsed_px > 0.0,
        "consecutive yakumono brackets/stops must collapse"
    );
    assert!(result.fallback_summary.distinct_script_blocks >= 4);

    // Verify all lines passed clipping check and Hz stays strictly inside [0.98, 1.02]
    for line in &result.lines {
        assert!(line.verified_no_clipping);
        for g in &line.glyphs {
            assert!(
                g.hz_scale_ratio >= 0.98 - 1e-9 && g.hz_scale_ratio <= 1.02 + 1e-9,
                "Hz ratio out of ±2% bounds on glyph `{}`: {}",
                g.primary_char,
                g.hz_scale_ratio
            );
        }
    }

    // Body soft-wrapped lines (0 and 1) should be justified; final line (2) stays flush-left
    assert_ne!(
        result.lines[0].tier_breakdown.status,
        TierCascadeStatus::NotJustified
    );
    assert_eq!(result.lines[2].effective_alignment, Alignment::Left);
}

#[test]
fn test_micro_typo_engine_broken_line_integration_and_determinism() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(11.0),
        ..CharShape::default()
    };
    let ps = ParaShape {
        alignment: Alignment::Justify,
        auto_space_ea_en: true,
        auto_space_ea_num: true,
        break_latin_word: BreakLatinWord::KeepWord,
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };

    let text = "한컴 오피스 MicroTypography 엔진은 2026년 표준 「JLREQ」「KLREQ」 규칙을 준수하며 균형 잡힌 단락을 생성합니다.";
    let clusters = shape_text_run(text, 0, &cs, &ps, &doc_info, None, font_env, 0, None);
    let kinsoku = KinsokuRules::hancom_default();

    let mut broken_a = break_into_lines(&clusters, 220.0, &ps, &kinsoku);
    let mut broken_b = broken_a.clone();
    assert!(
        broken_a.len() >= 2,
        "paragraph should wrap into multiple lines"
    );

    let engine = MicroTypoEngine::new(MicroTypoConfig::publication_book());
    let res_a = engine.process_broken_lines(&mut broken_a, &ps, &cs, Some(&doc_info));
    let res_b = engine.process_broken_lines(&mut broken_b, &ps, &cs, Some(&doc_info));

    // Bit-for-bit deterministic output across repeated invocations
    assert_eq!(res_a, res_b);
    assert_eq!(res_a.lines.len(), broken_a.len());
    assert!(res_a.total_aki_added_px > 0.0);
    assert!(res_a.total_yakumono_collapsed_px > 0.0);
    assert!(res_a.total_demerits_after <= res_a.total_demerits_before + 1e-9);
}

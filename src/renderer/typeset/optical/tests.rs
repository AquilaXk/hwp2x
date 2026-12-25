//! Thorough unit test suite for Wave 17 optical micro-typography (`renderer::typeset::optical`).

use super::*;
use crate::model::{RubyAlign, RubyPosition, ScriptGroup};
use crate::paint::{PaintColor, PaintCommand};
use crate::renderer::font_env::{FontCategory, OpenTypeFontMetrics, SyntheticFontStyle};
use crate::renderer::typeset::justify::PositionedCluster;
use crate::renderer::typeset::script::{ClusterKind, ResolvedScriptStyle, ShapedCluster};

/// Build a deterministic synthetic `ShapedCluster` for optical pipeline unit tests.
fn make_cluster(ch: char, advance_px: f64, font_size_px: f64) -> ShapedCluster {
    let script = ScriptGroup::classify_char(ch);
    let kind = if ch.is_whitespace() {
        ClusterKind::Whitespace
    } else {
        ClusterKind::Normal
    };
    let category = match script {
        ScriptGroup::Hangul | ScriptGroup::Hanja | ScriptGroup::Japanese => FontCategory::CjkSerif,
        _ => FontCategory::LatinSerif,
    };
    let style = ResolvedScriptStyle {
        script,
        font_id: 0,
        font_name: "TestFont".to_string(),
        font_family_css: "TestFont".to_string(),
        category,
        base_size_px: font_size_px,
        effective_size_px: font_size_px,
        ratio: 1.0,
        spacing_percent: 0,
        rel_size_percent: 100,
        char_offset_percent: 0,
        baseline_shift_px: 0.0,
        use_kerning: true,
        use_font_space: false,
        bold: false,
        italic: false,
        synthetic: SyntheticFontStyle {
            synthetic_bold: false,
            synthetic_italic: false,
            italic_shear_deg: 0.0,
        },
        metrics: OpenTypeFontMetrics::fallback_for(category),
    };
    ShapedCluster {
        text: ch.to_string(),
        original_text: ch.to_string(),
        logical_start: 0,
        char_len: 1,
        script,
        kind,
        char_shape_id: 0,
        style,
        glyph_advance_px: advance_px,
        kerning_px: 0.0,
        tracking_px: 0.0,
        auto_space_before_px: 0.0,
        extra_justify_px: 0.0,
        condense_delta_px: 0.0,
        inline_ascent_px: None,
        inline_descent_px: None,
    }
}

// ============================================================================
// 1. Optical Margin Alignment (Protrusion) Tests
// ============================================================================

#[test]
fn latin_protrusion_covers_punctuation_quotes_and_guillemets() {
    let cfg = ProtrusionConfig::standard();
    for ch in ['-', '.', ',', ';', ':', '\'', '"', '!', '?', ')', '»'] {
        let f = lookup_protrusion(ch, &cfg);
        assert!(
            f.right_em > 0.0,
            "Latin character {ch:?} should have positive right protrusion"
        );
    }
    for ch in ['(', '[', '{', '\'', '"', '«', '“', '‘'] {
        let f = lookup_protrusion(ch, &cfg);
        assert!(
            f.left_em > 0.0,
            "Latin character {ch:?} should have positive left protrusion"
        );
    }

    // Period & hyphen hang more strongly than exclamation marks on the right edge
    let period_px = protrusion_px('.', ProtrusionSide::Right, 16.0, &cfg);
    let hyphen_px = protrusion_px('-', ProtrusionSide::Right, 16.0, &cfg);
    let excl_px = protrusion_px('!', ProtrusionSide::Right, 16.0, &cfg);
    assert!((period_px - 11.2).abs() < 1e-6);
    assert!((hyphen_px - 11.2).abs() < 1e-6);
    assert!(period_px > excl_px);
}

#[test]
fn cjk_korean_protrusion_hangs_brackets_and_stops_cleanly() {
    let cfg = ProtrusionConfig::standard();
    for open in ['「', '『', '（', '【', '《', '〈'] {
        let f = lookup_protrusion(open, &cfg);
        assert!(
            (f.left_em - 0.5).abs() < 1e-6 && f.right_em == 0.0,
            "CJK opening bracket {open:?} should hang 0.5em left only"
        );
    }
    for close in ['」', '』', '）', '】', '》', '〉'] {
        let f = lookup_protrusion(close, &cfg);
        assert!(
            (f.right_em - 0.5).abs() < 1e-6 && f.left_em == 0.0,
            "CJK closing bracket {close:?} should hang 0.5em right only"
        );
    }
    for stop in ['。', '、', '，', '．'] {
        let f = lookup_protrusion(stop, &cfg);
        assert!(
            (f.right_em - 0.6).abs() < 1e-6,
            "CJK stop/comma {stop:?} should hang 0.6em right"
        );
    }

    // Solve line starting with 「 and ending with 。 at 16px
    let sol = solve_line_protrusion(Some(('「', 16.0)), Some(('。', 16.0)), 40.0, 400.0, &cfg);
    assert!((sol.left_hang_px - 8.0).abs() < 1e-6);
    assert!((sol.right_hang_px - 9.6).abs() < 1e-6);
    assert!((sol.effective_origin_x - 32.0).abs() < 1e-6);
    assert!((sol.effective_target_width_px - 417.6).abs() < 1e-6);

    // Shifting positioned clusters moves x left by left_hang_px
    let mut positions = vec![
        PositionedCluster {
            x: 40.0,
            glyph_width_px: 16.0,
            advance_px: 16.0,
            cluster_index: 0,
        },
        PositionedCluster {
            x: 56.0,
            glyph_width_px: 16.0,
            advance_px: 16.0,
            cluster_index: 1,
        },
    ];
    apply_protrusion_to_positions(&mut positions, &sol);
    assert!((positions[0].x - 32.0).abs() < 1e-6);
    assert!((positions[1].x - 48.0).abs() < 1e-6);
}

#[test]
fn protrusion_presets_and_disabled_mode_respect_bounds() {
    let off = ProtrusionConfig::disabled();
    assert_eq!(lookup_protrusion('.', &off), ProtrusionFactor::default());
    assert_eq!(lookup_protrusion('「', &off), ProtrusionFactor::default());

    let subtle = ProtrusionConfig::subtle();
    let standard = ProtrusionConfig::standard();
    let editorial = ProtrusionConfig::editorial();

    // Subtle disables optical letters, standard/editorial enable them
    assert_eq!(lookup_protrusion('V', &subtle).left_em, 0.0);
    assert!(lookup_protrusion('V', &standard).left_em > 0.0);
    assert!(
        lookup_protrusion('。', &subtle).right_em < lookup_protrusion('。', &standard).right_em
    );
    assert!(
        lookup_protrusion('。', &standard).right_em < lookup_protrusion('。', &editorial).right_em
    );
}

// ============================================================================
// 2. Hz-Program Font Micro-Expansion Tests
// ============================================================================

#[test]
fn hz_quantization_snaps_to_discrete_quarter_percent_steps_within_bounds() {
    let cfg = HzConfig::standard();
    assert_eq!(quantize_hz_step(0.0, &cfg), 0.0);
    assert!((quantize_hz_step(0.13, &cfg) - 0.25).abs() < 1e-9);
    assert!((quantize_hz_step(1.37, &cfg) - 1.25).abs() < 1e-9);
    assert!((quantize_hz_step(-1.64, &cfg) - (-1.75)).abs() < 1e-9);
    assert!((quantize_hz_step(4.5, &cfg) - 2.0).abs() < 1e-9);
    assert!((quantize_hz_step(-3.8, &cfg) - (-2.0)).abs() < 1e-9);
}

#[test]
fn hz_reduces_justification_whitespace_rivers_with_discrete_steps() {
    // A sparse justified Latin line with 3 word spaces and 10px of extra slack:
    // without Hz each 4px space would jump by +3.33px (ratio ~1.83x -> river!).
    let text = "Typography minimizes rivers today.";
    let glyphs: Vec<HzGlyphInput> = text
        .chars()
        .map(|ch| {
            let adv = if ch == ' ' { 4.0 } else { 9.0 };
            HzGlyphInput::new(ch, adv)
        })
        .collect();
    let nat_w: f64 = glyphs.iter().map(|g| g.advance_px).sum();
    let target_w = nat_w + 10.0;

    let cfg = HzConfig::standard();
    let sol = solve_hz_expansion(&glyphs, target_w, &cfg);

    assert!(sol.line_scale_percent > 0.0 && sol.line_scale_percent <= 2.0);
    // Must be an exact multiple of 0.25%
    let step_mult = (sol.line_scale_percent / 0.25).round();
    assert!((sol.line_scale_percent - step_mult * 0.25).abs() < 1e-9);

    assert!(sol.width_delta_px > 0.0);
    assert!(sol.residual_slack_px < sol.original_slack_px);
    assert!(sol.space_expansion_after_px < sol.space_expansion_before_px);
    assert!(sol.river_score_after < sol.river_score_before);

    // Every individual glyph scale must ALSO be quantized to 0.25% steps
    for gs in &sol.glyph_scales {
        let m = (gs.scale_percent / 0.25).round();
        assert!((gs.scale_percent - m * 0.25).abs() < 1e-9);
        assert!(gs.scale_percent >= -2.0 && gs.scale_percent <= 2.0);
    }
}

#[test]
fn hz_respects_stretchability_weights_for_hangul_digits_punctuation_and_spaces() {
    // Mix Hangul, Latin letter, digit, punctuation, and whitespace
    let glyphs = vec![
        HzGlyphInput::new('한', 14.0),
        HzGlyphInput::new('글', 14.0),
        HzGlyphInput::new(' ', 4.0),
        HzGlyphInput::new('A', 10.0),
        HzGlyphInput::new('B', 10.0),
        HzGlyphInput::new('2', 9.0),
        HzGlyphInput::new('0', 9.0),
        HzGlyphInput::new('.', 5.0),
        HzGlyphInput::new(' ', 4.0),
        HzGlyphInput::new('문', 14.0),
        HzGlyphInput::new('서', 14.0),
        HzGlyphInput::new('작', 14.0),
        HzGlyphInput::new('성', 14.0),
    ];
    let nat_w: f64 = glyphs.iter().map(|g| g.advance_px).sum();
    let sol = solve_hz_expansion(&glyphs, nat_w + 8.0, &HzConfig::standard());

    assert!(sol.line_scale_percent >= 1.5);
    let hangul_scale = sol.glyph_scales[0].scale_percent;
    let space_scale = sol.glyph_scales[2].scale_percent;
    let latin_scale = sol.glyph_scales[3].scale_percent;
    let digit_scale = sol.glyph_scales[5].scale_percent;
    let punct_scale = sol.glyph_scales[7].scale_percent;

    assert_eq!(sol.glyph_scales[0].stretch_class, StretchClass::Hangul);
    assert_eq!(sol.glyph_scales[2].stretch_class, StretchClass::Whitespace);
    assert_eq!(sol.glyph_scales[3].stretch_class, StretchClass::LatinLetter);
    assert_eq!(sol.glyph_scales[5].stretch_class, StretchClass::Digit);
    assert_eq!(sol.glyph_scales[7].stretch_class, StretchClass::Punctuation);

    assert_eq!(space_scale, 0.0);
    assert!(hangul_scale >= latin_scale);
    assert!(latin_scale > digit_scale);
    assert!(digit_scale >= punct_scale);
    assert!(punct_scale > 0.0);
}

#[test]
fn hz_shrinks_slightly_overfull_line_with_negative_discrete_steps() {
    let glyphs: Vec<HzGlyphInput> = "한글 조판 엔진 미세 축소 테스트"
        .chars()
        .map(|ch| HzGlyphInput::new(ch, if ch == ' ' { 5.0 } else { 14.0 }))
        .collect();
    let nat_w: f64 = glyphs.iter().map(|g| g.advance_px).sum();
    // Target width is 4px tighter than natural width -> Hz should apply negative shrinkage!
    let sol = solve_hz_expansion(&glyphs, nat_w - 4.0, &HzConfig::standard());

    assert!(sol.line_scale_percent < 0.0 && sol.line_scale_percent >= -2.0);
    assert!(sol.width_delta_px < 0.0);
    assert!(sol.river_score_after < sol.river_score_before);
}

#[test]
fn hz_apply_to_clusters_mutates_ratio_and_advance_in_place() {
    let mut clusters: Vec<ShapedCluster> = "Optical kerning typography"
        .chars()
        .map(|ch| make_cluster(ch, if ch == ' ' { 4.0 } else { 9.0 }, 14.0))
        .collect();
    let before_w: f64 = clusters.iter().map(ShapedCluster::natural_advance_px).sum();
    let sol = apply_hz_to_clusters(&mut clusters, before_w + 6.0, &HzConfig::standard());
    let after_w: f64 = clusters.iter().map(ShapedCluster::natural_advance_px).sum();

    assert!(sol.line_scale_percent > 0.0);
    assert!(after_w > before_w);
    assert!(clusters[0].style.ratio > 1.0);
    // Space cluster keeps ratio == 1.0
    let space_cluster = clusters.iter().find(|c| c.is_whitespace()).unwrap();
    assert!((space_cluster.style.ratio - 1.0).abs() < 1e-9);
}

// ============================================================================
// 3. Bit-Packed Optical Kerning Pair Table Tests
// ============================================================================

#[test]
fn kerning_table_is_strictly_sorted_and_bit_packing_round_trips() {
    assert!(OPTICAL_KERNING_PAIRS.len() >= 180);
    for w in OPTICAL_KERNING_PAIRS.windows(2) {
        assert!(
            w[0].0 < w[1].0,
            "Keys must be strictly ascending: {:#010X} vs {:#010X}",
            w[0].0,
            w[1].0
        );
    }
    let packed = pack_kerning_key(0x0041, 0x0056);
    assert_eq!(unpack_kerning_key(packed), (0x0041, 0x0056));
    let cjk_packed = pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300D);
    assert_eq!(
        unpack_kerning_key(cjk_packed),
        (CLASS_HANGUL_SYLLABLE, 0x300D)
    );
}

#[test]
fn latin_optical_kerning_pairs_match_classic_negative_and_positive_values() {
    let table = OpticalKerningTable::builtin();
    for (l, r) in [
        ('A', 'V'),
        ('T', 'o'),
        ('W', 'a'),
        ('L', 'T'),
        ('Y', 'e'),
        ('V', 'A'),
        ('P', '.'),
        ('T', ','),
    ] {
        let milli = table.lookup_milli_em(l, r);
        assert!(
            milli < 0,
            "Latin pair {l}{r} should tighten (negative milli-em), got {milli}"
        );
    }

    // Positive optical separation for overhanging lowercase `f` + `)` / `'`
    assert!(table.lookup_milli_em('f', ')') > 0);
    assert!(table.lookup_milli_em('f', '\'') > 0);

    // Unpaired normal pair returns 0
    assert_eq!(table.lookup_milli_em('H', 'H'), 0);

    // Pixel scaling at 20px: AV = -95 milli-em -> -1.9px
    assert!((table.lookup_px('A', 'V', 20.0) - (-1.9)).abs() < 1e-9);
}

#[test]
fn cjk_hangul_punctuation_optical_kerning_and_custom_overrides_work() {
    let mut table = OpticalKerningTable::builtin();

    // Hangul + opening/closing brackets and middle dot (works for ANY Hangul syllable!)
    assert!(table.lookup_milli_em('한', '「') < -150);
    assert!(table.lookup_milli_em('글', '」') < -50);
    assert!(table.lookup_milli_em('「', '한') < -50);
    assert!(table.lookup_milli_em('」', '글') < -150);
    assert!(table.lookup_milli_em('가', '·') < -100);
    assert!(table.lookup_milli_em('·', '나') < -100);
    assert!(table.lookup_milli_em('」', '「') <= -450);
    assert!(table.lookup_milli_em('。', '「') <= -450);

    // Custom exact override beats built-in table
    table.insert_pair('A', 'V', -120);
    assert_eq!(table.lookup_milli_em('A', 'V'), -120);
    assert_eq!(table.override_len(), 1);
}

// ============================================================================
// 4. Multi-Script Baseline Alignment & Grid Tests
// ============================================================================

#[test]
fn multi_script_baseline_mixes_12pt_hangul_9pt_latin_superscript_and_16pt_devanagari() {
    // Exact scenario from specification:
    // Dominant line = 12pt Hangul (16.0px at 96 DPI), Ideographic baseline
    // Run 0: 12pt Hangul
    // Run 1: 9pt Latin superscript
    // Run 2: 16pt Devanagari (Hanging shirorekha baseline!)
    let dom_size_px = 12.0 * (96.0 / 72.0); // 16.0 px
    let dom_metrics = ScriptBaselineMetrics::for_script(BaselineScript::Hangul);

    let runs = [
        BaselineRunSpec::from_pt(BaselineScript::Hangul, 12.0),
        BaselineRunSpec::from_pt(BaselineScript::Latin, 9.0)
            .with_shift(VerticalScriptShift::Superscript),
        BaselineRunSpec::from_pt(BaselineScript::Devanagari, 16.0),
    ];

    let sol = solve_line_baselines(&runs, BaselineKind::Ideographic, dom_size_px, dom_metrics);
    assert_eq!(sol.runs.len(), 3);

    // 1. 12pt Hangul aligns on Ideographic with 0.0px shift relative to the 12pt Hangul line
    assert_eq!(sol.runs[0].alignment_baseline, BaselineKind::Ideographic);
    assert!(sol.runs[0].baseline_shift_px.abs() < 1e-6);

    // 2. 9pt Latin superscript aligns on Roman + raised upward (negative Y-down shift!)
    assert_eq!(sol.runs[1].alignment_baseline, BaselineKind::Roman);
    assert!(
        sol.runs[1].baseline_shift_px < -5.0,
        "9pt Latin superscript must shift upward (negative Y-down), got {}",
        sol.runs[1].baseline_shift_px
    );

    // 3. 16pt Devanagari aligns its Hanging top-bar (0.74 * 21.333 = 15.787px) with the 12pt
    //    line's Hanging top-bar (0.72 * 16.0 = 11.52px), so its Roman baseline drops DOWN
    //    (positive Y-down shift ~ +4.267px)!
    assert_eq!(sol.runs[2].alignment_baseline, BaselineKind::Hanging);
    let expected_deva_shift = 0.74 * (16.0 * 96.0 / 72.0) - 0.72 * 16.0;
    assert!(
        (sol.runs[2].baseline_shift_px - expected_deva_shift).abs() < 1e-6,
        "Expected Devanagari shift {expected_deva_shift}, got {}",
        sol.runs[2].baseline_shift_px
    );
    assert!(sol.runs[2].baseline_shift_px > 0.0);

    // Line descent expands to accommodate the lowered 16pt Devanagari without clipping!
    assert!(sol.max_descent_px > dom_metrics.descent_em * dom_size_px);
    // Line ascent accommodates raised 9pt Latin superscript!
    assert!(sol.max_ascent_px >= sol.runs[1].visual_ascent_px);
    assert!((sol.total_line_height_px - (sol.max_ascent_px + sol.max_descent_px)).abs() < 1e-9);
}

#[test]
fn all_six_baseline_kinds_and_grid_snapping_behave_accurately() {
    let dom_metrics = ScriptBaselineMetrics::for_script(BaselineScript::Hangul);
    let dom_fs = 16.0;

    // Larger 24px run aligned across all 6 BaselineKind variants
    let kinds = [
        BaselineKind::Roman,
        BaselineKind::Alphabetic,
        BaselineKind::Ideographic,
        BaselineKind::Hanging,
        BaselineKind::Central,
        BaselineKind::Mathematical,
    ];
    let runs: Vec<BaselineRunSpec> = kinds
        .iter()
        .map(|&k| BaselineRunSpec::new(BaselineScript::Hangul, 24.0).with_alignment(k))
        .collect();

    let sol = solve_line_baselines(&runs, BaselineKind::Ideographic, dom_fs, dom_metrics);
    assert_eq!(sol.runs.len(), 6);

    // Roman & Alphabetic share 0.0 offset -> shift == 0.0
    assert!(sol.runs[0].baseline_shift_px.abs() < 1e-9);
    assert!(sol.runs[1].baseline_shift_px.abs() < 1e-9);
    // Ideographic (-0.12em): larger font shifts slightly UP (negative) so bottom edges align
    assert!(sol.runs[2].baseline_shift_px < 0.0);
    // Hanging (+0.72em): larger font shifts DOWN (positive) so top bars align
    assert!(sol.runs[3].baseline_shift_px > 0.0);
    // Central (+0.38em): larger font shifts DOWN (positive) so vertical centers align
    assert!(sol.runs[4].baseline_shift_px > 0.0);
    // Mathematical (+0.35em): larger font shifts DOWN (positive) so math axes align
    assert!(sol.runs[5].baseline_shift_px > 0.0);

    // Script detection & dominant baseline lookup
    assert_eq!(detect_baseline_script('한'), BaselineScript::Hangul);
    assert_eq!(detect_baseline_script('क'), BaselineScript::Devanagari);
    assert_eq!(detect_baseline_script('∑'), BaselineScript::Mathematical);
    assert_eq!(
        dominant_baseline_for_script(BaselineScript::Devanagari),
        BaselineKind::Hanging
    );

    // Baseline grid snapping
    assert!((snap_to_baseline_grid(18.0, 0.0, 16.0) - 32.0).abs() < 1e-9);
    assert!((snap_to_baseline_grid(32.0, 0.0, 16.0) - 32.0).abs() < 1e-9);
}

// ============================================================================
// 5. Advanced Group, Mono, and Jukugo Ruby (`그룹/모노/숙어 덧말`) Tests
// ============================================================================

#[test]
fn mono_ruby_overhangs_hiragana_and_hangul_up_to_half_em_without_distorting_base() {
    // Single Kanji `漢` (16px) with 3-char ruby `かんじ` (~24px at 8px ruby) -> excess ~8px = 0.5em.
    // Surrounded by Hiragana `の` on left and Hangul `가` on right -> each allows up to 8px (0.5em).
    let pairs = [RubyPairInput::new("漢", "かんじ")];
    let cfg = AdvancedRubyConfig::jlreq_klreq(RubyMode::Mono);
    let ctx = OverhangContext {
        left: Some(RubyNeighbor::new('の', 16.0)),
        right: Some(RubyNeighbor::new('가', 16.0)),
        at_line_start: false,
        at_line_end: false,
    };

    let layout = solve_advanced_ruby(&pairs, 16.0, FontCategory::CjkSerif, false, &cfg, &ctx);
    assert_eq!(layout.mode, RubyMode::Mono);
    assert!(layout.ruby_natural_width_px > layout.base_natural_width_px);
    assert!(
        layout.base_expansion_px < 1e-6,
        "Overhang over Hiragana/Hangul should prevent base distortion, got expansion {}",
        layout.base_expansion_px
    );
    assert!((layout.effective_box_width_px - layout.base_natural_width_px).abs() < 1e-6);
    assert!(layout.left_overhang_px > 0.0 && layout.left_overhang_px <= 8.0 + 1e-6);
    assert!(layout.right_overhang_px > 0.0 && layout.right_overhang_px <= 8.0 + 1e-6);
}

#[test]
fn group_ruby_blocks_overhang_over_kanji_line_edges_and_adjacent_ruby() {
    let pairs = [RubyPairInput::new("韓", "대한민국")];
    let cfg = AdvancedRubyConfig::jlreq_klreq(RubyMode::Group);

    // 1. Kanji neighbors on both sides -> JLREQ prohibits overhang -> base must expand!
    let kanji_ctx = OverhangContext {
        left: Some(RubyNeighbor::new('大', 16.0)),
        right: Some(RubyNeighbor::new('國', 16.0)),
        at_line_start: false,
        at_line_end: false,
    };
    let kanji_layout = solve_advanced_ruby(
        &pairs,
        16.0,
        FontCategory::CjkSerif,
        false,
        &cfg,
        &kanji_ctx,
    );
    assert_eq!(kanji_layout.left_overhang_px, 0.0);
    assert_eq!(kanji_layout.right_overhang_px, 0.0);
    assert!(kanji_layout.base_expansion_px > 0.0);

    // 2. Punctuation on right + line start on left -> left blocked, right overhangs up to 0.5em
    let edge_ctx = OverhangContext {
        left: Some(RubyNeighbor::new('の', 16.0)),
        right: Some(RubyNeighbor::new('、', 16.0)),
        at_line_start: true,
        at_line_end: false,
    };
    let edge_layout =
        solve_advanced_ruby(&pairs, 16.0, FontCategory::CjkSerif, false, &cfg, &edge_ctx);
    assert_eq!(edge_layout.left_overhang_px, 0.0);
    assert!((edge_layout.right_overhang_px - 8.0).abs() < 1e-6);
    assert!(edge_layout.base_expansion_px < kanji_layout.base_expansion_px);

    // 3. Adjacent Hangul that ALREADY carries ruby -> overhang blocked!
    let busy_ctx = OverhangContext {
        left: Some(RubyNeighbor::new('가', 16.0).with_ruby()),
        right: Some(RubyNeighbor::new('나', 16.0).with_ruby()),
        at_line_start: false,
        at_line_end: false,
    };
    let busy_layout =
        solve_advanced_ruby(&pairs, 16.0, FontCategory::CjkSerif, false, &cfg, &busy_ctx);
    assert_eq!(busy_layout.left_overhang_px, 0.0);
    assert_eq!(busy_layout.right_overhang_px, 0.0);
}

#[test]
fn jukugo_ruby_borrows_sibling_slack_internally_where_mono_ruby_must_expand() {
    // Real compound `日本` (`に` + `っぽん`): pair 0 has 1-char ruby (0.5em) and pair 1 has
    // 3-char ruby (1.5em), totaling 2.0em over a 2.0em base, surrounded by Kanji neighbors!
    let pairs = [
        RubyPairInput::new("日", "に"),
        RubyPairInput::new("本", "っぽん"),
    ];
    let kanji_ctx = OverhangContext {
        left: Some(RubyNeighbor::new('大', 16.0)),
        right: Some(RubyNeighbor::new('語', 16.0)),
        at_line_start: false,
        at_line_end: false,
    };

    let mono_cfg = AdvancedRubyConfig::jlreq_klreq(RubyMode::Mono);
    let jukugo_cfg = AdvancedRubyConfig::jlreq_klreq(RubyMode::Jukugo);

    let mono = solve_advanced_ruby(
        &pairs,
        16.0,
        FontCategory::CjkSerif,
        false,
        &mono_cfg,
        &kanji_ctx,
    );
    let jukugo = solve_advanced_ruby(
        &pairs,
        16.0,
        FontCategory::CjkSerif,
        false,
        &jukugo_cfg,
        &kanji_ctx,
    );

    // Mono ruby cannot borrow slack from `日`, so `本` expands base width!
    assert!(mono.base_expansion_px > 0.0);
    assert!(!mono.jukugo_spilled_internally);

    // Jukugo ruby borrows slack above `日`, keeping the compound narrower than Mono!
    assert!(jukugo.effective_box_width_px < mono.effective_box_width_px);
    assert!(jukugo.jukugo_spilled_internally);

    // Ruby segments in Jukugo must never overlap each other
    for w in jukugo.ruby_segments.windows(2) {
        assert!(
            w[0].x_px + w[0].width_px <= w[1].x_px + 1e-6,
            "Jukugo ruby segments must not overlap"
        );
    }

    // Paint IR emission emits one DrawText per base + ruby segment
    let cmds = jukugo.emit_paint_commands(10.0, 100.0, "Batang", PaintColor::BLACK, false, false);
    assert_eq!(
        cmds.len(),
        jukugo.base_segments.len() + jukugo.ruby_segments.len()
    );
    assert!(matches!(cmds[0], PaintCommand::DrawText { .. }));
}

#[test]
fn jukugo_ruby_combines_internal_spill_with_external_half_em_overhang_and_bottom_position() {
    // `東京` -> `とう` (2 ruby chars) + `きょう` (3 ruby chars) = 5 ruby chars (~2.5em) over ~2.0em base.
    // Right neighbor is Hiragana `に` (allows 0.5em overhang) -> ~2.0em + 0.5em absorbs excess cleanly.
    let pairs = [
        RubyPairInput::new("東", "とう"),
        RubyPairInput::new("京", "きょう"),
    ];
    let cfg = AdvancedRubyConfig {
        position: RubyPosition::Bottom,
        align: RubyAlign::Center,
        ..AdvancedRubyConfig::jlreq_klreq(RubyMode::Jukugo)
    };
    let ctx = OverhangContext {
        left: Some(RubyNeighbor::new('新', 16.0)), // Kanji -> blocked
        right: Some(RubyNeighbor::new('に', 16.0)), // Hiragana -> up to 0.5em allowed
        at_line_start: false,
        at_line_end: false,
    };

    let layout = solve_advanced_ruby(&pairs, 16.0, FontCategory::CjkSerif, false, &cfg, &ctx);
    assert_eq!(layout.position, RubyPosition::Bottom);
    assert!(layout.ruby_baseline_offset_y > 0.0);
    assert!(layout.visual_descent_px > layout.main_font_size_px * 0.5);
    assert_eq!(layout.left_overhang_px, 0.0);
    assert!(layout.right_overhang_px > 0.0 && layout.right_overhang_px <= 8.0 + 1e-6);
    assert!(layout.base_expansion_px <= 2.0);
}

// ============================================================================
// 6. End-to-End Combined Optical Line Pass Test
// ============================================================================

#[test]
fn combined_optical_line_pass_applies_kerning_protrusion_and_hz_together() {
    // Line starts with CJK opening bracket 「, contains Latin AV/To kerning pairs and Hangul·punct,
    // and ends with CJK stop 。
    let text = "「AV To 한글·조판。」";
    let mut clusters: Vec<ShapedCluster> = text
        .chars()
        .map(|ch| {
            let adv = if ch == ' ' {
                4.5
            } else if ch.is_ascii() {
                9.5
            } else {
                16.0
            };
            make_cluster(ch, adv, 16.0)
        })
        .collect();

    let natural_w: f64 = clusters.iter().map(ShapedCluster::natural_advance_px).sum();
    let table = OpticalKerningTable::builtin();
    let cfg = OpticalLineConfig::default();

    let outcome = apply_optical_line_pass(&mut clusters, 50.0, natural_w, &table, &cfg);

    // 1. Optical kerning tightened AV, To, 한글·조판, 。」
    assert!(outcome.kerning_delta_px < 0.0);
    // 2. Protrusion hung leading 「 left by 8px and trailing 」 right by 8px
    assert!((outcome.protrusion.left_hang_px - 8.0).abs() < 1e-6);
    assert!((outcome.protrusion.right_hang_px - 8.0).abs() < 1e-6);
    assert!((outcome.protrusion.effective_origin_x - 42.0).abs() < 1e-6);
    // 3. Hz responded to the expanded effective target width with valid discrete scaling
    assert!(outcome.hz.line_scale_percent >= 0.0 && outcome.hz.line_scale_percent <= 2.0);
}

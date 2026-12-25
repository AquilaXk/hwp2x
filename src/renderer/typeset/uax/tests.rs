use super::*;
use crate::model::{BreakLatinWord, BreakNonLatinWord, CharShape, DocInfo, ParaShape, SymMark};
use crate::paint::{PaintColor, PaintCommand};
use crate::renderer::font_env::FontEnvironment;
use crate::renderer::typeset::script::shape_text_run;

// ============================================================================
// 1. Bit-Packed Two-Stage Property Tables Tests
// ============================================================================

#[test]
fn tables_pack_roundtrip_all_43_line_break_classes() {
    for raw in 0..LineBreakClass::COUNT as u8 {
        let lb = LineBreakClass::from_u8(raw);
        assert_eq!(lb as u8, raw);
        let packed = PackedCharProps::pack(
            lb,
            WordBreakClass::ALetter,
            SentenceBreakClass::Upper,
            EastAsianWidth::Wide,
            CjkPunctClass::Open,
            true,
            true,
            false,
        );
        assert_eq!(packed.line_break(), lb);
        assert_eq!(packed.word_break(), WordBreakClass::ALetter);
        assert_eq!(packed.sentence_break(), SentenceBreakClass::Upper);
        assert_eq!(packed.east_asian_width(), EastAsianWidth::Wide);
        assert_eq!(packed.cjk_punct(), CjkPunctClass::Open);
        assert!(packed.is_extended_pictographic());
        assert!(packed.is_hangul());
        assert!(!packed.is_cjk_ideograph());
    }
}

#[test]
fn tables_two_stage_deduplication_is_compact() {
    let stats = property_table().stats();
    assert_eq!(stats.bmp_stage1_entries, 1024);
    // Significant deduplication across 1,024 BMP pages (uniform CJK/Hangul/PUA pages merge)
    assert!(
        stats.bmp_unique_stage2_pages < 260,
        "Expected compact deduplicated BMP stage2 pages, got {}",
        stats.bmp_unique_stage2_pages
    );
    assert!(
        stats.total_bytes < 80_000,
        "Two-stage property table should stay under 80 KB, got {} bytes",
        stats.total_bytes
    );
}

#[test]
fn tables_core_unicode_classifications() {
    // Hangul syllables: H2 (LV, no batchim) vs H3 (LVT, with batchim)
    assert_eq!(line_break_class('가'), LineBreakClass::H2);
    assert_eq!(line_break_class('각'), LineBreakClass::H3);
    assert!(char_props('가').is_hangul());
    assert_eq!(east_asian_width('가'), EastAsianWidth::Wide);
    assert_eq!(word_break_class('가'), WordBreakClass::ALetter);

    // Hangul Jamo
    assert_eq!(line_break_class('\u{1100}'), LineBreakClass::JL);
    assert_eq!(line_break_class('\u{1161}'), LineBreakClass::JV);
    assert_eq!(line_break_class('\u{11A8}'), LineBreakClass::JT);

    // CJK Ideographs (BMP & SIP Extension B)
    assert_eq!(line_break_class('漢'), LineBreakClass::ID);
    assert!(char_props('漢').is_cjk_ideograph());
    assert_eq!(word_break_class('漢'), WordBreakClass::Other);
    let sip_cjk = char::from_u32(0x20000).unwrap();
    assert_eq!(line_break_class(sip_cjk), LineBreakClass::ID);
    assert!(char_props(sip_cjk).is_cjk_ideograph());

    // CJK punctuation & small kana
    assert_eq!(line_break_class('「'), LineBreakClass::OP);
    assert_eq!(cjk_punct_class('「'), CjkPunctClass::Open);
    assert_eq!(line_break_class('」'), LineBreakClass::CL);
    assert_eq!(cjk_punct_class('」'), CjkPunctClass::Close);
    assert_eq!(line_break_class('。'), LineBreakClass::CL);
    assert_eq!(cjk_punct_class('。'), CjkPunctClass::FullStop);
    assert_eq!(line_break_class('、'), LineBreakClass::CL);
    assert_eq!(cjk_punct_class('、'), CjkPunctClass::Comma);
    assert_eq!(line_break_class('・'), LineBreakClass::NS);
    assert_eq!(cjk_punct_class('・'), CjkPunctClass::MiddleDot);
    assert_eq!(line_break_class('…'), LineBreakClass::IN);
    assert_eq!(cjk_punct_class('…'), CjkPunctClass::Inseparable);
    assert_eq!(line_break_class('っ'), LineBreakClass::CJ);
    assert_eq!(line_break_class('ァ'), LineBreakClass::CJ);

    // Emoji & Regional Indicators & Surrogates
    assert_eq!(line_break_class('👍'), LineBreakClass::EB);
    assert_eq!(line_break_class('\u{1F3FD}'), LineBreakClass::EM);
    assert_eq!(line_break_class('🇰'), LineBreakClass::RI);
    assert_eq!(
        property_table().lookup_u32(0xD800).line_break(),
        LineBreakClass::SG
    );

    // Currency & ASCII parens
    assert_eq!(line_break_class('$'), LineBreakClass::PR);
    assert_eq!(line_break_class('₩'), LineBreakClass::PR);
    assert_eq!(line_break_class('%'), LineBreakClass::PO);
    assert_eq!(line_break_class(')'), LineBreakClass::CP);
    assert_eq!(line_break_class(']'), LineBreakClass::CP);
    assert_eq!(line_break_class('}'), LineBreakClass::CL);
}

// ============================================================================
// 2. UAX #14 Unicode Line Breaking Algorithm Tests
// ============================================================================

fn allowed_break_chars(text: &str, cfg: &Uax14Config) -> Vec<usize> {
    line_break_opportunities_with_config(text, cfg)
        .into_iter()
        .map(|pt| pt.char_offset)
        .collect()
}

#[test]
fn uax14_pair_table_core_entries() {
    use LineBreakClass::*;
    use PairBreakAction::*;

    assert_eq!(pair_break_action(BK, AL), Mandatory);
    assert_eq!(pair_break_action(CR, LF), Prohibited);
    assert_eq!(pair_break_action(CR, AL), Mandatory);
    assert_eq!(pair_break_action(LF, AL), Mandatory);
    assert_eq!(pair_break_action(OP, AL), Prohibited);
    assert_eq!(pair_break_action(AL, CP), Prohibited);
    assert_eq!(pair_break_action(SP, AL), Direct);
    assert_eq!(pair_break_action(AL, AL), Indirect);
    assert_eq!(pair_break_action(ID, ID), Direct);
    assert_eq!(pair_break_action(H2, H3), Direct);
    assert_eq!(pair_break_action(JL, JV), Indirect);
    assert_eq!(pair_break_action(JV, JT), Indirect);
    assert_eq!(pair_break_action(EB, EM), Indirect);
    assert_eq!(pair_break_action(PR, NU), Indirect);
    assert_eq!(pair_break_action(NU, PO), Indirect);
}

#[test]
fn uax14_hard_breaks_crlf_and_spaces() {
    let cfg = Uax14Config::standard_uax14();
    let pts = evaluate_all_boundaries("ab\r\ncd", &cfg);
    // Boundary 1: a|b -> Prohibited (LB28)
    assert_eq!(pts[0].opportunity, LineBreakOpportunity::Prohibited);
    // Boundary 2: b|\r -> Prohibited (LB6)
    assert_eq!(pts[1].opportunity, LineBreakOpportunity::Prohibited);
    // Boundary 3: \r|\n -> Prohibited (LB5)
    assert_eq!(pts[2].opportunity, LineBreakOpportunity::Prohibited);
    // Boundary 4: \n|c -> Mandatory (LB5)
    assert_eq!(pts[3].opportunity, LineBreakOpportunity::Mandatory);
    // Boundary 5: c|d -> Prohibited (LB28)
    assert_eq!(pts[4].opportunity, LineBreakOpportunity::Prohibited);
    // Boundary 6: eot -> Mandatory (LB3)
    assert_eq!(pts[5].opportunity, LineBreakOpportunity::Mandatory);
}

#[test]
fn uax14_zwsp_wj_nbsp_and_combining_marks() {
    let cfg = Uax14Config::standard_uax14();

    // LB8: ZW SP* ÷
    assert_eq!(allowed_break_chars("a\u{200B}  b", &cfg), vec![4, 5]);
    // LB11: WJ prohibits break on both sides
    assert_eq!(allowed_break_chars("a\u{2060}b", &cfg), vec![3]);
    assert_eq!(allowed_break_chars("a \u{2060}b", &cfg), vec![4]);
    // LB12 / LB12a: NBSP glues both sides
    assert_eq!(allowed_break_chars("a\u{00A0}b", &cfg), vec![3]);
    // LB9: combining acute accent stays glued to 'e' and 'x'
    assert_eq!(allowed_break_chars("e\u{0301}x", &cfg), vec![3]);
}

#[test]
fn uax14_punctuation_quotes_and_kinsoku() {
    let cfg = Uax14Config::standard_uax14();

    // LB14: OP SP* × (no break after '(' even with spaces)
    assert_eq!(allowed_break_chars("(  foo)", &cfg), vec![7]);
    // LB13: × CP even after space
    assert_eq!(allowed_break_chars("foo )", &cfg), vec![5]);
    // LB15: QU SP* × OP
    assert_eq!(allowed_break_chars("\" (", &cfg), vec![3]);
    // LB17: B2 SP* × B2 (em-dash pair stays unbroken)
    assert_eq!(allowed_break_chars("— —", &cfg), vec![3]);
    // LB19: Quotes stick to adjacent text
    assert_eq!(allowed_break_chars("\"hello\"", &cfg), vec![7]);
    // LB22: No break before ellipsis `…`
    assert_eq!(allowed_break_chars("한글…", &cfg), vec![1, 3]);
    // LB20a: Word-initial hyphen stays glued (`-flag`)
    assert_eq!(allowed_break_chars("-flag", &cfg), vec![5]);
}

#[test]
fn uax14_numbers_currency_and_decimals() {
    let cfg = Uax14Config::standard_uax14();
    // Entire currency + thousand-separated decimal + percent stays unbroken (LB25)
    assert_eq!(allowed_break_chars("$1,234.56%", &cfg), vec![10]);
    assert_eq!(allowed_break_chars("₩50,000", &cfg), vec![7]);
    assert_eq!(allowed_break_chars("$-5", &cfg), vec![3]);
    // LB30: non-East-Asian parens attach to alphanumerics, whereas fullwidth parens allow break before `（`
    assert_eq!(allowed_break_chars("foo(bar)", &cfg), vec![8]);
    assert_eq!(allowed_break_chars("foo（bar）", &cfg), vec![3, 8]);
}

#[test]
fn uax14_hangul_jamo_cjk_and_small_kana() {
    let strict = Uax14Config::standard_uax14();
    let loose = Uax14Config::loose_cjk();

    // LB26: Conjoining Hangul Jamo L + V + T must stay together as one syllable
    assert_eq!(
        allowed_break_chars("\u{1100}\u{1161}\u{11A8}", &strict),
        vec![3]
    );
    // Standard UAX #14 breaks between precomposed Hangul syllables
    assert_eq!(allowed_break_chars("가나다", &strict), vec![1, 2, 3]);
    // LB27: Hangul + postfix `%` stays unbroken
    assert_eq!(allowed_break_chars("가%", &strict), vec![2]);
    // CJK Ideographs + closing full stop `。` (no break before `。`)
    assert_eq!(allowed_break_chars("漢字。", &strict), vec![1, 3]);

    // CJ (small kana `っ`): prohibited under strict (CJ -> NS), allowed under loose (CJ -> ID)
    assert_eq!(allowed_break_chars("あっ", &strict), vec![2]);
    assert_eq!(allowed_break_chars("あっ", &loose), vec![1, 2]);
}

#[test]
fn uax14_emoji_zwj_skin_tone_and_regional_indicator_flags() {
    let cfg = Uax14Config::standard_uax14();

    // LB8a + LB9: Family ZWJ emoji stays completely unbroken
    let family = "👨\u{200D}👩\u{200D}👧";
    assert_eq!(allowed_break_chars(family, &cfg), vec![5]);

    // LB30b: Emoji Base + Skin Tone Modifier stays unbroken
    let thumbs = "👍\u{1F3FD}";
    assert_eq!(allowed_break_chars(thumbs, &cfg), vec![2]);

    // LB30a: Regional Indicator flag pairs break BETWEEN flags, NEVER inside a flag
    let flags = "🇰🇷🇺🇸🇯🇵";
    assert_eq!(allowed_break_chars(flags, &cfg), vec![2, 4, 6]);
}

#[test]
fn uax14_url_aware_and_hancom_para_shape_integration() {
    // URL-aware mode: never break inside `://`, allow break after `/`, `?`, `&`, `=`
    let url_cfg = Uax14Config {
        url_aware: true,
        ..Uax14Config::standard_uax14()
    };
    let url = "https://example.com/docs?a=1&b=2";
    let scheme_slash = url.find("://").unwrap();
    // Never break inside `:` | `/` or `:/` | `/` or `://` | `e`
    assert_eq!(
        break_opportunity_at_byte(url, scheme_slash + 1, &url_cfg),
        LineBreakOpportunity::Prohibited
    );
    assert_eq!(
        break_opportunity_at_byte(url, scheme_slash + 2, &url_cfg),
        LineBreakOpportunity::Prohibited
    );
    assert_eq!(
        break_opportunity_at_byte(url, scheme_slash + 3, &url_cfg),
        LineBreakOpportunity::Prohibited
    );
    // Allow break after `/docs` separator, `?`, `=`, `&`
    let path_slash = url.find("/docs").unwrap();
    assert_eq!(
        break_opportunity_at_byte(url, path_slash + 1, &url_cfg),
        LineBreakOpportunity::Allowed
    );
    let q_pos = url.find('?').unwrap();
    assert_eq!(
        break_opportunity_at_byte(url, q_pos + 1, &url_cfg),
        LineBreakOpportunity::Allowed
    );
    let amp_pos = url.find('&').unwrap();
    assert_eq!(
        break_opportunity_at_byte(url, amp_pos + 1, &url_cfg),
        LineBreakOpportunity::Allowed
    );

    // Hancom BreakNonLatinWord::Word (어절 단위) keeps Hangul words unbroken
    let ps_word = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Word,
        break_latin_word: BreakLatinWord::KeepWord,
        ..ParaShape::default()
    };
    let pts_word: Vec<usize> = line_breaks_for_para_shape("대한민국 만세", &ps_word)
        .into_iter()
        .map(|p| p.char_offset)
        .collect();
    assert_eq!(pts_word, vec![5, 7]);

    // Hancom BreakNonLatinWord::Char (글자 단위) allows breaking between Hangul syllables
    let ps_char = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };
    let pts_char: Vec<usize> = line_breaks_for_para_shape("대한민국 만세", &ps_char)
        .into_iter()
        .map(|p| p.char_offset)
        .collect();
    assert_eq!(pts_char, vec![1, 2, 3, 5, 6, 7]);

    // Hancom BreakLatinWord::BreakWord allows mid-word Latin breaks
    let ps_latin_break = ParaShape {
        break_latin_word: BreakLatinWord::BreakWord,
        ..ParaShape::default()
    };
    let pts_lb: Vec<usize> = line_breaks_for_para_shape("Hello", &ps_latin_break)
        .into_iter()
        .map(|p| p.char_offset)
        .collect();
    assert_eq!(pts_lb, vec![1, 2, 3, 4, 5]);
}

// ============================================================================
// 3. UAX #29 Word & Sentence Segmentation Tests
// ============================================================================

#[test]
fn uax29_word_segmentation_rules() {
    let text = "Don't spend $1,234.56 on 漢字語, カタカナ, 대한민국, or 👨‍👩‍👧 🇰🇷🇺🇸!";
    let words: Vec<&str> = segment_words(text).into_iter().map(|s| s.text).collect();

    assert!(
        words.contains(&"Don't"),
        "WB6/WB7 contraction failed: {words:?}"
    );
    assert!(
        words.contains(&"1,234.56"),
        "WB11/WB12 decimal/thousands failed: {words:?}"
    );
    assert!(words.contains(&"漢") && words.contains(&"字") && words.contains(&"語"));
    assert!(
        words.contains(&"カタカナ"),
        "WB13 Katakana run failed: {words:?}"
    );
    assert!(
        words.contains(&"대한민국"),
        "WB5 Hangul eojeol failed: {words:?}"
    );
    assert!(
        words.contains(&"👨\u{200D}👩\u{200D}👧"),
        "WB3c ZWJ emoji failed: {words:?}"
    );
    assert!(
        words.contains(&"🇰🇷") && words.contains(&"🇺🇸"),
        "WB15/WB16 flags failed: {words:?}"
    );

    // Word counter excludes whitespace and punctuation
    assert_eq!(count_words("Hello, world! 3.14 대한민국"), 4);
    assert_eq!(count_words("漢字語"), 3);

    // Double-click word selection
    let sample = "hello_world 3.14 don't";
    assert_eq!(double_click_word_range(sample, 3), 0..11); // "hello_world"
    assert_eq!(double_click_word_range(sample, 13), 12..16); // "3.14"
    assert_eq!(double_click_word_range(sample, 19), 17..22); // "don't"
}

#[test]
fn uax29_korean_eojeol_particle_splitting() {
    assert_eq!(
        segment_korean_eojeol("대한민국은"),
        KoreanEojeolSplit {
            stem: "대한민국",
            particle: Some("은"),
        }
    );
    assert_eq!(
        segment_korean_eojeol("학교에서"),
        KoreanEojeolSplit {
            stem: "학교",
            particle: Some("에서"),
        }
    );
    assert_eq!(
        segment_korean_eojeol("서울로"),
        KoreanEojeolSplit {
            stem: "서울",
            particle: Some("로"),
        }
    );
    assert_eq!(
        segment_korean_eojeol("부산으로"),
        KoreanEojeolSplit {
            stem: "부산",
            particle: Some("으로"),
        }
    );
    assert_eq!(
        segment_korean_eojeol("나무는"),
        KoreanEojeolSplit {
            stem: "나무",
            particle: Some("는"),
        }
    );
    // Batchim mismatch: `나무` has no batchim so `은` cannot attach to it
    assert_eq!(
        segment_korean_eojeol("나무은"),
        KoreanEojeolSplit {
            stem: "나무은",
            particle: None,
        }
    );
}

#[test]
fn uax29_sentence_segmentation_and_abbreviations() {
    // Basic sentences + decimals + quotes + CJK full stop
    let s1: Vec<&str> = segment_sentences("Pi is 3.14. He said \"Hi!\" Then left.")
        .into_iter()
        .map(|s| s.text)
        .collect();
    assert_eq!(s1, vec!["Pi is 3.14. ", "He said \"Hi!\" ", "Then left."]);

    // Korean & CJK sentence breaks
    let s2: Vec<&str> = segment_sentences("첫 번째 문장입니다. 두 번째 문장！세 번째。")
        .into_iter()
        .map(|s| s.text)
        .collect();
    assert_eq!(
        s2,
        vec!["첫 번째 문장입니다. ", "두 번째 문장！", "세 번째。"]
    );

    // Abbreviation suppression: default keeps "Dr. Kim" together, strict UAX #29 splits it
    let abbr_text = "Dr. Kim met Mr. Park at Fig. 2. They left.";
    let default_sents: Vec<&str> = segment_sentences(abbr_text)
        .into_iter()
        .map(|s| s.text)
        .collect();
    assert_eq!(
        default_sents,
        vec!["Dr. Kim met Mr. Park at Fig. 2. ", "They left."]
    );

    let strict_sents: Vec<&str> =
        segment_sentences_with_config(abbr_text, &SentenceBreakConfig::strict_uax29())
            .into_iter()
            .map(|s| s.text)
            .collect();
    assert!(strict_sents.len() > default_sents.len());

    // SB8: lowercase continuation after period stays in same sentence
    let sb8: Vec<&str> = segment_sentences_with_config(
        "etc. more text. Next.",
        &SentenceBreakConfig::strict_uax29(),
    )
    .into_iter()
    .map(|s| s.text)
    .collect();
    assert_eq!(sb8, vec!["etc. more text. ", "Next."]);
}

// ============================================================================
// 4. CJK Punctuation Squeeze (`약물 압축`) & Optical Hanging Tests
// ============================================================================

fn make_glyphs(text: &str, font_size_px: f64) -> Vec<SqueezeGlyph> {
    text.chars()
        .map(|ch| {
            let adv = if east_asian_width(ch).is_full_em() || is_fullwidth_cjk_punct(ch) {
                font_size_px
            } else {
                font_size_px * 0.5
            };
            SqueezeGlyph {
                ch,
                advance_px: adv,
                font_size_px,
            }
        })
        .collect()
}

#[test]
fn cjk_squeeze_adjacent_pairs_and_line_start() {
    let cfg = CjkSqueezeConfig::hancom_default();
    let em = 16.0;

    // Pairwise em checks
    assert!((adjacent_squeeze_em('」', '「', SqueezeStrength::Normal) - 0.5).abs() < 1e-6);
    assert!((adjacent_squeeze_em('）', '（', SqueezeStrength::Normal) - 0.5).abs() < 1e-6);
    assert!((adjacent_squeeze_em('。', '「', SqueezeStrength::Normal) - 0.5).abs() < 1e-6);
    assert!((adjacent_squeeze_em('、', '「', SqueezeStrength::Normal) - 0.5).abs() < 1e-6);
    assert!((adjacent_squeeze_em('・', '「', SqueezeStrength::Normal) - 0.25).abs() < 1e-6);
    assert!((adjacent_squeeze_em('」', '「', SqueezeStrength::Tight) - 0.75).abs() < 1e-6);

    // Line starting with `「`: line-start saves 0.5em, plus 3 adjacent pairs (`」「`, `」。`, `。「`) save 1.5em = 2.0em total
    let glyphs = make_glyphs("「안녕」「세상」。「끝」", em);
    let outcome = compute_cjk_squeeze(&glyphs, 0, &cfg);
    assert!((outcome.line_start_saved_px - 0.5 * em).abs() < 1e-6);
    assert_eq!(outcome.adjacent_pairs_squeezed, 3); // `」「`, `」。`, and `。「`
    assert!((outcome.total_width_saved_px - 2.0 * em).abs() < 1e-6);
    assert!(outcome.squeezed_width_px < outcome.original_width_px);

    // ParagraphFirstFullRestHalf: line 0 has no line-start reduction, line 1 reduces by 0.5em
    let para_cfg = CjkSqueezeConfig {
        line_start_open: LineStartOpenMode::ParagraphFirstFullRestHalf,
        ..cfg
    };
    let g_open = make_glyphs("「시작", em);
    assert!((compute_cjk_squeeze(&g_open, 0, &para_cfg).line_start_saved_px).abs() < 1e-6);
    assert!(
        (compute_cjk_squeeze(&g_open, 1, &para_cfg).line_start_saved_px - 0.5 * em).abs() < 1e-6
    );
}

#[test]
fn cjk_squeeze_full_half_kerning_and_optical_hanging() {
    let cfg = CjkSqueezeConfig::hancom_default();
    let em = 16.0;

    // Optical full/half kerning pairs
    assert!((optical_full_half_kerning_em('。', ' ') - (-0.25)).abs() < 1e-6);
    assert!((optical_full_half_kerning_em('」', ')') - (-0.25)).abs() < 1e-6);
    assert!((optical_full_half_kerning_em('(', '「') - (-0.25)).abs() < 1e-6);

    // Optical hanging punctuation: 5 CJK glyphs = 80px, available = 72px (8px = 0.5em overflow)
    // Trailing `。` hangs by 0.5em (8px) -> fits within margin!
    let glyphs = make_glyphs("대한민국。", em);
    let hang = compute_optical_hanging(&glyphs, 72.0, &cfg);
    assert_eq!(hang.hung_glyph_count, 1);
    assert!((hang.hang_width_px - 8.0).abs() < 1e-6);
    assert!(hang.fits_within_margin);

    // FullBurasage allows full 1.0em (16px) hanging on `。` -> fits even in 64px!
    let tight_cfg = CjkSqueezeConfig::jlreq_tight();
    let full_hang = compute_optical_hanging(&glyphs, 64.0, &tight_cfg);
    assert!((full_hang.hang_width_px - 16.0).abs() < 1e-6);
    assert!(full_hang.fits_within_margin);

    // Disabled hanging rejects 8px overflow
    let off_hang = compute_optical_hanging(&glyphs, 72.0, &CjkSqueezeConfig::disabled());
    assert_eq!(off_hang.hung_glyph_count, 0);
    assert!(!off_hang.fits_within_margin);
}

#[test]
fn cjk_squeeze_applies_to_shaped_clusters() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default();
    let cs = CharShape::default();
    let ps = ParaShape::default();

    let mut clusters = shape_text_run(
        "「가」「나」",
        0,
        &cs,
        &ps,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    let before_w: f64 = clusters.iter().map(|c| c.total_advance_px()).sum();
    let report =
        apply_cjk_squeeze_to_clusters(&mut clusters, 0, &CjkSqueezeConfig::hancom_default());
    let after_w: f64 = clusters.iter().map(|c| c.total_advance_px()).sum();

    assert!(report.total_width_saved_px > 0.0);
    assert!(report.line_start_saved_px > 0.0);
    assert_eq!(report.adjacent_pairs_squeezed, 1);
    assert!((before_w - after_w - report.total_width_saved_px).abs() < 1e-3);
}

// ============================================================================
// 5. Warichu (`주석 두줄쓰기`) & Bouten (`방점`) Tests
// ============================================================================

#[test]
fn warichu_balanced_two_row_split_and_geometry() {
    let cfg = WarichuConfig::hancom_default(16.0);
    let box_layout = layout_warichu("대한민국 헌법 제1조 주석입니다.", &cfg);

    assert!((box_layout.warichu_font_size_px - 8.0).abs() < 1e-6);
    assert!(!box_layout.top_row.text.is_empty());
    assert!(!box_layout.bottom_row.text.is_empty());
    // Top row is visually above bottom row in Y-down coordinates
    assert!(box_layout.top_row.rel_baseline_y < box_layout.bottom_row.rel_baseline_y);
    // JLREQ/KLREQ: top row should be roughly balanced and not drastically shorter than bottom row
    assert!(
        box_layout.top_row.width_px + 12.0 >= box_layout.bottom_row.width_px,
        "Unbalanced warichu rows: top='{}' ({}) vs bot='{}' ({})",
        box_layout.top_row.text,
        box_layout.top_row.width_px,
        box_layout.bottom_row.text,
        box_layout.bottom_row.width_px
    );
    // Never orphans a trailing period alone on row 2
    assert_ne!(box_layout.bottom_row.text, ".");
    assert!(
        (box_layout.box_width_px
            - (box_layout.open_bracket_width_px
                + box_layout.inner_width_px
                + box_layout.close_bracket_width_px))
            .abs()
            < 1e-6
    );

    // Emit PaintCommands: open bracket + top row + bottom row + close bracket = 4 DrawText commands
    let cmds = emit_warichu_paint_commands(
        &box_layout,
        100.0,
        200.0,
        "Batang",
        false,
        false,
        PaintColor::BLACK,
    );
    assert_eq!(cmds.len(), 4);
    assert!(
        cmds.iter()
            .all(|c| matches!(c, PaintCommand::DrawText { .. }))
    );
}

#[test]
fn warichu_multi_line_wrapping_splits_brackets_properly() {
    let cfg = WarichuConfig::hancom_default(16.0);
    let boxes = layout_warichu_wrapped(
        "이것은 줄 바꿈이 필요한 아주 긴 주석 두줄쓰기 텍스트입니다.",
        60.0,
        80.0,
        &cfg,
    );
    assert!(
        boxes.len() >= 2,
        "Long warichu should wrap into multiple boxes"
    );
    assert_eq!(boxes.first().unwrap().open_bracket, Some('（'));
    assert_eq!(boxes.first().unwrap().close_bracket, None);
    assert_eq!(boxes.last().unwrap().open_bracket, None);
    assert_eq!(boxes.last().unwrap().close_bracket, Some('）'));
}

#[test]
fn bouten_horizontal_and_vertical_placement() {
    let anchors = vec![
        BoutenGlyphAnchor {
            ch: '한',
            x: 10.0,
            top_y: 50.0,
            width_px: 16.0,
            height_px: 16.0,
        },
        BoutenGlyphAnchor {
            ch: ' ',
            x: 26.0,
            top_y: 50.0,
            width_px: 8.0,
            height_px: 16.0,
        },
        BoutenGlyphAnchor {
            ch: '글',
            x: 34.0,
            top_y: 50.0,
            width_px: 16.0,
            height_px: 16.0,
        },
        BoutenGlyphAnchor {
            ch: '。',
            x: 50.0,
            top_y: 50.0,
            width_px: 16.0,
            height_px: 16.0,
        },
    ];

    // Horizontal: skips space and `。`, places dots centered above '한' and '글'
    let h_cfg = BoutenConfig::horizontal(BoutenStyle::FilledSesame, 16.0);
    let h_marks = layout_bouten(&anchors, &h_cfg);
    assert_eq!(h_marks.len(), 2);
    assert_eq!(h_marks[0].glyph_index, 0);
    assert_eq!(h_marks[1].glyph_index, 2);
    assert!((h_marks[0].center_x - 18.0).abs() < 1e-6);
    assert!(h_marks[0].center_y < 50.0);

    // Vertical: places dots to the right flank of '한' and '글'
    let v_cfg = BoutenConfig::vertical(BoutenStyle::FilledDot, 16.0);
    let v_marks = layout_bouten(&anchors, &v_cfg);
    assert_eq!(v_marks.len(), 2);
    assert!(v_marks[0].center_x > 26.0);
    assert!((v_marks[0].center_y - 58.0).abs() < 1e-6);

    // Hancom SymMark conversion & PaintCommand emission
    assert_eq!(
        BoutenStyle::from_sym_mark(SymMark::SesameFilled),
        Some(BoutenStyle::FilledSesame)
    );
    assert_eq!(BoutenStyle::from_sym_mark(SymMark::None), None);
    let cmds = emit_bouten_paint_commands(&h_marks, "Batang", PaintColor::BLACK);
    assert_eq!(cmds.len(), 2);
}

// ============================================================================
// 6. Arabic Kashida (`Tatweel` U+0640) Justification Tests
// ============================================================================

#[test]
fn kashida_joining_classes_and_lam_alef_protection() {
    assert_eq!(arabic_joining_type('ب'), ArabicJoiningType::DualJoining);
    assert_eq!(arabic_joining_type('س'), ArabicJoiningType::DualJoining);
    assert_eq!(arabic_joining_type('ا'), ArabicJoiningType::RightJoining);
    assert_eq!(arabic_joining_type('د'), ArabicJoiningType::RightJoining);
    assert_eq!(arabic_joining_type('ر'), ArabicJoiningType::RightJoining);
    assert_eq!(arabic_joining_type('و'), ArabicJoiningType::RightJoining);
    assert_eq!(arabic_joining_type('ة'), ArabicJoiningType::RightJoining);
    assert_eq!(arabic_joining_type('ـ'), ArabicJoiningType::JoinCausing);
    assert_eq!(
        arabic_joining_type('\u{064E}'),
        ArabicJoiningType::Transparent
    ); // Fatha
    assert_eq!(arabic_joining_type('ء'), ArabicJoiningType::NonJoining);

    // Mandatory Lam-Alef (`لا`, `لأ`, `لإ`, `لآ`) must produce ZERO kashida opportunities
    for lig in ["لا", "لأ", "لإ", "لآ"] {
        assert!(
            find_kashida_opportunities(lig).is_empty(),
            "Lam-Alef ligature '{lig}' must never be split by kashida"
        );
    }

    // Word made exclusively of RightJoining letters (`أدور`) has ZERO legal joins
    assert!(find_kashida_opportunities("أدور").is_empty());
}

#[test]
fn kashida_harakat_transparency_priority_and_justification() {
    // Word with Seen (`س`) and harakat (Fatha U+064E, Kasra U+0650): `بِسْم`
    // Seen (`س`) -> Meem (`م`) has higher calligraphic priority (AfterSeenSad) than Beh -> Seen!
    let vocalized = "ب\u{0650}س\u{0652}م";
    let ops = find_kashida_opportunities(vocalized);
    assert_eq!(ops.len(), 2);
    // Seen+Sukun -> Meem must have AfterSeenSad priority and insert AFTER Sukun (before `م`)
    let seen_op = ops.iter().find(|o| o.prev_base == 'س').unwrap();
    assert_eq!(seen_op.priority, KashidaPriority::AfterSeenSad);
    assert_eq!(&vocalized[seen_op.byte_offset..], "م");

    // Multi-word justification: "بسم الله الرحمن" with 30px slack, 6px per kashida = 5 kashidas
    let text = "بسم الله الرحمن";
    let res = justify_with_kashida(text, 30.0, 6.0, &KashidaConfig::default());
    assert_eq!(res.total_kashidas, 5);
    assert!((res.absorbed_width_px - 30.0).abs() < 1e-6);
    assert!((res.remaining_slack_px).abs() < 1e-6);
    assert_eq!(
        res.justified_text
            .chars()
            .filter(|&c| c == KASHIDA_CHAR)
            .count(),
        5
    );
    // Removing all inserted kashidas recovers the exact original Arabic text losslessly
    let stripped: String = res
        .justified_text
        .chars()
        .filter(|&c| c != KASHIDA_CHAR)
        .collect();
    assert_eq!(stripped, text);
}

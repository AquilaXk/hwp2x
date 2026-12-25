//! Thorough test suite for Wave 16 international typesetting (`renderer::typeset::intl`).

use super::arabic_shaping::*;
use super::hangul_old::*;
use super::hyphenation::*;
use super::indic_sea::*;

// ============================================================================
// 1. Arabic Contextual Joining, Presentation Forms, Lam-Alef & Harakat Tests
// ============================================================================

#[test]
fn arabic_joining_types_cover_all_six_unicode_classes() {
    assert_eq!(joining_type('\u{0627}'), JoiningType::Right); // Alef ا
    assert_eq!(joining_type('\u{062F}'), JoiningType::Right); // Dal د
    assert_eq!(joining_type('\u{0648}'), JoiningType::Right); // Waw و
    assert_eq!(joining_type('\u{0628}'), JoiningType::Dual); // Beh ب
    assert_eq!(joining_type('\u{0644}'), JoiningType::Dual); // Lam ل
    assert_eq!(joining_type('\u{0645}'), JoiningType::Dual); // Meem م
    assert_eq!(joining_type('\u{A872}'), JoiningType::Left); // Phags-pa superfixed Wa (L)
    assert_eq!(joining_type('\u{0621}'), JoiningType::NonJoining); // Hamza ء
    assert_eq!(joining_type('\u{200C}'), JoiningType::NonJoining); // ZWNJ
    assert_eq!(joining_type('\u{064E}'), JoiningType::Transparent); // Fatha َ
    assert_eq!(joining_type('\u{0651}'), JoiningType::Transparent); // Shadda ّ
    assert_eq!(joining_type('\u{0640}'), JoiningType::JoinCausing); // Tatweel ـ
    assert_eq!(joining_type('\u{200D}'), JoiningType::JoinCausing); // ZWJ
}

#[test]
fn arabic_contextual_shaping_isolated_initial_medial_final() {
    // "مرحبا" (Marhaban: م ر ح ب ا)
    // م (Dual -> Initial), ر (Right -> Final), ح (Dual -> Initial), ب (Dual -> Medial), ا (Right -> Final)
    let shaped = shape_arabic("مرحبا");
    assert_eq!(shaped.len(), 5);
    assert_eq!(shaped[0].form, ContextualForm::Initial);
    assert_eq!(shaped[0].glyph, '\u{FEE3}'); // Meem Initial
    assert_eq!(shaped[1].form, ContextualForm::Final);
    assert_eq!(shaped[1].glyph, '\u{FEAE}'); // Reh Final
    assert_eq!(shaped[2].form, ContextualForm::Initial);
    assert_eq!(shaped[2].glyph, '\u{FEA3}'); // Hah Initial
    assert_eq!(shaped[3].form, ContextualForm::Medial);
    assert_eq!(shaped[3].glyph, '\u{FE92}'); // Beh Medial
    assert_eq!(shaped[4].form, ContextualForm::Final);
    assert_eq!(shaped[4].glyph, '\u{FE8E}'); // Alef Final

    // Standalone single letter -> Isolated
    let single = shape_arabic("س");
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].form, ContextualForm::Isolated);
    assert_eq!(single[0].glyph, '\u{FEB1}'); // Seen Isolated

    // ZWNJ breaks joining between two dual-joining letters (ب + ZWNJ + ب)
    let zwnj = shape_arabic("ب\u{200C}ب");
    assert_eq!(zwnj[0].form, ContextualForm::Isolated);
    assert_eq!(zwnj[2].form, ContextualForm::Isolated);

    // ZWJ forces joining (ب + ZWJ -> Initial)
    let zwj = shape_arabic("ب\u{200D}");
    assert_eq!(zwj[0].form, ContextualForm::Initial);
    assert_eq!(zwj[0].glyph, '\u{FE91}');

    // Extended Persian/Urdu letters (پ چ گ ک ی)
    let persian = shape_arabic("پچگ");
    assert_eq!(persian[0].glyph, '\u{FB58}'); // Peh Initial
    assert_eq!(persian[1].glyph, '\u{FB7D}'); // Tcheh Medial
    assert_eq!(persian[2].glyph, '\u{FB93}'); // Gaf Final
}

#[test]
fn arabic_mandatory_lam_alef_ligatures_isolated_and_final() {
    // Isolated mandatory Lam-Alef ligatures: لا, لأ, لإ, لآ
    let cases = [
        ("لا", '\u{FEFB}', '\u{FEFC}'),
        ("لأ", '\u{FEF7}', '\u{FEF8}'),
        ("لإ", '\u{FEF9}', '\u{FEFA}'),
        ("لآ", '\u{FEF5}', '\u{FEF6}'),
    ];
    for (pair, expected_iso, expected_fin) in cases {
        let iso = shape_arabic(pair);
        assert_eq!(iso.len(), 1, "expected single ligature glyph for {pair}");
        assert!(iso[0].is_ligature);
        assert_eq!(iso[0].form, ContextualForm::Isolated);
        assert_eq!(iso[0].glyph, expected_iso);
        assert_eq!(iso[0].source_chars.len(), 2);

        // Preceded by dual-joining Beh (ب) -> Final Lam-Alef ligature!
        let connected_str = format!("ب{pair}");
        let fin = shape_arabic(&connected_str);
        assert_eq!(fin.len(), 2);
        assert_eq!(fin[0].form, ContextualForm::Initial);
        assert!(fin[1].is_ligature);
        assert_eq!(fin[1].form, ContextualForm::Final);
        assert_eq!(fin[1].glyph, expected_fin);
    }

    // "سلام" (Salam): س (Initial) + لا (Final ligature) + م (Isolated after Alef)
    let salam = shape_arabic("سلام");
    assert_eq!(salam.len(), 3);
    assert_eq!(salam[0].glyph, '\u{FEB3}'); // Seen Initial
    assert!(salam[1].is_ligature);
    assert_eq!(salam[1].glyph, '\u{FEFC}'); // Lam-Alef Final
    assert_eq!(salam[2].form, ContextualForm::Isolated);
    assert_eq!(salam[2].glyph, '\u{FEE1}'); // Meem Isolated
}

#[test]
fn arabic_harakat_transparency_and_diacritic_positioning() {
    // Harakat between letters MUST NOT break joining or Lam-Alef ligature formation.
    // "بِلَا" = ب + Kasra + ل + Fatha + ا
    let shaped = shape_arabic("ب\u{0650}ل\u{064E}ا");
    assert_eq!(shaped.len(), 2);
    assert_eq!(shaped[0].form, ContextualForm::Initial);
    assert_eq!(shaped[0].marks.len(), 1);
    assert_eq!(shaped[0].marks[0].placement, HarakatPlacement::Below);
    assert!(shaped[0].marks[0].dy_em > 0.0); // Below baseline

    // Lam-Alef ligature formed across intervening Fatha, with Fatha anchored on Lam's half (right ~0.72)
    assert!(shaped[1].is_ligature);
    assert_eq!(shaped[1].glyph, '\u{FEFC}');
    assert_eq!(shaped[1].marks.len(), 1);
    assert!(shaped[1].marks[0].on_ligature_first);
    assert!((shaped[1].marks[0].dx_em - 0.72).abs() < 1e-6);
    assert!(shaped[1].marks[0].dy_em < 0.0); // Above baseline

    // Shadda + Fatha stacking on a base letter ("رَبَّ")
    let stacked = shape_arabic("ب\u{064E}\u{0651}"); // non-canonical Fatha before Shadda
    assert_eq!(stacked.len(), 1);
    assert_eq!(stacked[0].marks.len(), 2);
    // Shadda normalized to stack_level 0, Fatha stacked higher at stack_level 1
    assert_eq!(stacked[0].marks[0].placement, HarakatPlacement::Shadda);
    assert_eq!(stacked[0].marks[0].stack_level, 0);
    assert_eq!(stacked[0].marks[1].placement, HarakatPlacement::Above);
    assert_eq!(stacked[0].marks[1].stack_level, 1);
    assert!(stacked[0].marks[1].dy_em < stacked[0].marks[0].dy_em);
}

// ============================================================================
// 2. Indic & Southeast Asian Orthographic Cluster Segmentation Tests
// ============================================================================

#[test]
fn devanagari_bengali_tamil_virama_akshar_clusters_stay_intact() {
    // Devanagari "क्ष" (क + ् + ष) -> single conjunct akshar
    let ksha = segment_indic_sea_clusters("क्ष");
    assert_eq!(ksha.len(), 1);
    assert_eq!(ksha[0].text, "क्ष");
    assert_eq!(ksha[0].script, Some(IndicSeaScript::Devanagari));
    assert!(ksha[0].has_conjunct);
    assert_eq!(indic_sea_break_opportunities("क्ष"), Vec::<usize>::new());

    // Devanagari triple conjunct "स्त्री" (स + ् + त + ् + र + ी) -> single akshar!
    let stri = segment_indic_sea_clusters("स्त्री");
    assert_eq!(stri.len(), 1);
    assert_eq!(stri[0].text, "स्त्री");
    assert!(stri[0].has_conjunct);

    // Devanagari word "नमस्ते" -> ["न", "म", "स्ते"], no mid-word break, break allowed after space
    let namaste = segment_indic_sea_clusters("नमस्ते दुनिया");
    let texts: Vec<&str> = namaste.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, vec!["न", "म", "स्ते", " ", "दु", "नि", "या"]);
    assert!(namaste[2].has_conjunct);
    let breaks = indic_sea_break_opportunities("नमस्ते दुनिया");
    assert_eq!(breaks.len(), 1);
    assert_eq!(&"नमस्ते दुनिया"[breaks[0]..], "दुनिया");

    // Bengali conjunct "ক্ষ" (ক + ্ + ষ)
    let ben = segment_indic_sea_clusters("ক্ষ");
    assert_eq!(ben.len(), 1);
    assert_eq!(ben[0].script, Some(IndicSeaScript::Bengali));
    assert!(ben[0].has_conjunct);

    // Tamil conjunct "க்ஷ" (க + ் + ஷ)
    let tam = segment_indic_sea_clusters("க்ஷ");
    assert_eq!(tam.len(), 1);
    assert_eq!(tam[0].script, Some(IndicSeaScript::Tamil));
    assert!(tam[0].has_conjunct);
}

#[test]
fn thai_lao_khmer_myanmar_syllable_level_word_breaks() {
    // Thai: "ประเทศไทย" -> ["ประ", "เทศ", "ไทย"]
    let thailand = segment_indic_sea_clusters("ประเทศไทย");
    let thai_syllables: Vec<&str> = thailand.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(thai_syllables, vec!["ประ", "เทศ", "ไทย"]);
    // Wrapping allowed between syllables, NEVER between leading vowel เ/ไ and its consonant!
    let breaks = indic_sea_break_opportunities("ประเทศไทย");
    assert_eq!(breaks.len(), 2);
    assert_eq!(&"ประเทศไทย"[breaks[0]..], "เทศไทย");
    assert_eq!(&"ประเทศไทย"[breaks[1]..], "ไทย");
    // Byte offset right after leading vowel 'เ' must NOT be a wrap boundary
    let after_sara_e = breaks[0] + 'เ'.len_utf8();
    assert!(!can_wrap_between_indic_sea("ประเทศไทย", after_sara_e));

    // Thai: "สวัสดี" -> ["ส", "วัส", "ดี"]
    let sawasdee: Vec<String> = segment_indic_sea_clusters("สวัสดี")
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(sawasdee, vec!["ส", "วัส", "ดี"]);

    // Thai: "กรุงเทพฯ" -> ["กรุง", "เทพฯ"] (Paiyannoi ฯ stays attached to เทพ)
    let bkk: Vec<String> = segment_indic_sea_clusters("กรุงเทพฯ")
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(bkk, vec!["กรุง", "เทพฯ"]);

    // Thai: "อาจารย์" -> ["อา", "จารย์"] (Thanthakhat ย + ์ stays attached)
    let ajarn: Vec<String> = segment_indic_sea_clusters("อาจารย์")
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(ajarn, vec!["อา", "จารย์"]);

    // Lao: "ສະບາຍດີ" -> ["ສະ", "ບາຍ", "ດີ"]
    let lao: Vec<String> = segment_indic_sea_clusters("ສະບາຍດີ")
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(lao, vec!["ສະ", "ບາຍ", "ດີ"]);

    // Khmer Coeng (U+17D2): "ខ្មែរ" -> ["ខ្មែ", "រ"] (ខ្មែ has subjoined ម via Coeng)
    let khmer = segment_indic_sea_clusters("ខ្មែរ");
    assert_eq!(khmer[0].script, Some(IndicSeaScript::Khmer));
    assert!(khmer[0].has_conjunct);
    assert_eq!(khmer[0].text, "ខ្មែ");

    // Myanmar: "မြန်မာ" -> ["မြန်", "မာ"] (killed coda န + ် stays attached to မြ!)
    let myanmar: Vec<String> = segment_indic_sea_clusters("မြန်မာ")
        .into_iter()
        .map(|c| c.text)
        .collect();
    assert_eq!(myanmar, vec!["မြန်", "မာ"]);
}

// ============================================================================
// 3. Old Hangul (옛한글), Bangjeom, 6-Way Geometry & Hancom PUA Round-Trip Tests
// ============================================================================

#[test]
fn old_hangul_jamo_complete_bijective_coverage() {
    // All 125 Old Choseong (U+1100..=U+115F [96] + U+A960..=U+A97C [29])
    let mut cho_count = 0usize;
    for cp in (0x1100u32..=0x115F).chain(0xA960u32..=0xA97C) {
        let ch = char::from_u32(cp).unwrap();
        assert!(is_choseong(ch));
        let idx = choseong_to_index(ch).expect("valid choseong index");
        assert_eq!(index_to_choseong(idx), Some(ch));
        cho_count += 1;
    }
    assert_eq!(cho_count, OLD_CHOSEONG_COUNT);
    assert_eq!(cho_count, 125);

    // All 95 Old Jungseong (U+1160..=U+11A7 [72] + U+D7B0..=U+D7C6 [23])
    let mut jung_count = 0usize;
    for cp in (0x1160u32..=0x11A7).chain(0xD7B0u32..=0xD7C6) {
        let ch = char::from_u32(cp).unwrap();
        assert!(is_jungseong(ch));
        let idx = jungseong_to_index(ch).expect("valid jungseong index");
        assert_eq!(index_to_jungseong(idx), Some(ch));
        jung_count += 1;
    }
    assert_eq!(jung_count, OLD_JUNGSEONG_COUNT);
    assert_eq!(jung_count, 95);

    // All 137 Old Jongseong (U+11A8..=U+11FF [88] + U+D7CB..=U+D7FB [49])
    let mut jong_count = 0usize;
    for cp in (0x11A8u32..=0x11FF).chain(0xD7CBu32..=0xD7FB) {
        let ch = char::from_u32(cp).unwrap();
        assert!(is_jongseong(ch));
        let idx = jongseong_to_index(ch).expect("valid jongseong index");
        assert_eq!(index_to_jongseong(idx), Some(ch));
        jong_count += 1;
    }
    assert_eq!(jong_count, OLD_JONGSEONG_COUNT);
    assert_eq!(jong_count, 137);
}

#[test]
fn old_hangul_naratmalssami_araea_and_bangjeom_geometric_layout() {
    // Historic Hunminjeongeum Eonhae opening with Araea (ㆍ U+119E) and Bangjeom (〮/〯):
    // 나 + 랏〮 + 말〯 + ᄊᆞ (U+110A + U+119E) + 미
    let text = "나랏\u{302E}말\u{302F}\u{110A}\u{119E}미";
    let layouts = compose_old_hangul_text(text);
    assert_eq!(layouts.len(), 5);

    // 1. 나 (LeftRight, no jong, no bangjeom)
    assert_eq!(layouts[0].layout_kind, SyllableLayoutKind::LeftRight);
    assert!(layouts[0].jongseong_box.is_none());
    assert!(layouts[0].bangjeom_box.is_none());
    assert!(layouts[0].choseong_box.right() <= layouts[0].jungseong_box.x + 1e-6);

    // 2. 랏〮 (LeftRightWithJong + SingleDot Geoseong Bangjeom)
    assert_eq!(
        layouts[1].layout_kind,
        SyllableLayoutKind::LeftRightWithJong
    );
    assert_eq!(layouts[1].syllable.bangjeom, Some(BangjeomTone::SingleDot));
    assert!(layouts[1].bangjeom_box.is_some());
    assert!(layouts[1].bangjeom_box.unwrap().x < 0.0); // Left gutter of syllable
    let jong1 = layouts[1].jongseong_box.unwrap();
    assert!(layouts[1].choseong_box.bottom() <= jong1.y + 1e-6);

    // 3. 말〯 (LeftRightWithJong + DoubleDot Sangseong Bangjeom)
    assert_eq!(
        layouts[2].layout_kind,
        SyllableLayoutKind::LeftRightWithJong
    );
    assert_eq!(layouts[2].syllable.bangjeom, Some(BangjeomTone::DoubleDot));
    let bj2 = layouts[2].bangjeom_box.unwrap();
    let bj1 = layouts[1].bangjeom_box.unwrap();
    assert!(bj2.height > bj1.height); // Double-dot box is taller than single-dot box

    // 4. ᄊᆞ (Old Hangul with Araea ㆍ U+119E -> TopBottom horizontal vowel, no NFC)
    assert!(layouts[3].syllable.is_old_hangul());
    assert!(layouts[3].syllable.has_araea());
    assert_eq!(layouts[3].orientation, VowelOrientation::Horizontal);
    assert_eq!(layouts[3].layout_kind, SyllableLayoutKind::TopBottom);
    assert!(layouts[3].choseong_box.bottom() <= layouts[3].jungseong_box.y + 1e-6);

    // 5. 미 (LeftRight)
    assert_eq!(layouts[4].layout_kind, SyllableLayoutKind::LeftRight);
}

#[test]
fn old_hangul_six_way_geometric_layouts_and_scaling() {
    // Verify all 6 geometric layout classes:
    // 1. LeftRight: 가
    // 2. TopBottom: 고 (and Araea ᄆᆞ)
    // 3. MixedNoJong: 과 (and Araea-I ᄀᆡ U+1100 U+11A1)
    // 4. LeftRightWithJong: 간
    // 5. TopBottomWithJong: ᄆᆞᆯ (U+1106 U+119E U+11AF)
    // 6. MixedWithJong: 광
    let sample = "가고과간\u{1106}\u{119E}\u{11AF}광";
    let layouts = compose_old_hangul_text(sample);
    assert_eq!(layouts.len(), 6);
    assert_eq!(layouts[0].layout_kind, SyllableLayoutKind::LeftRight);
    assert_eq!(layouts[1].layout_kind, SyllableLayoutKind::TopBottom);
    assert_eq!(layouts[2].layout_kind, SyllableLayoutKind::MixedNoJong);
    assert_eq!(
        layouts[3].layout_kind,
        SyllableLayoutKind::LeftRightWithJong
    );
    assert_eq!(
        layouts[4].layout_kind,
        SyllableLayoutKind::TopBottomWithJong
    );
    assert_eq!(layouts[5].layout_kind, SyllableLayoutKind::MixedWithJong);

    // Mixed layouts provide both horizontal and vertical vowel sub-boxes cleanly outside Choseong
    let mixed = &layouts[5];
    let h_box = mixed.jungseong_horizontal_box.unwrap();
    let v_box = mixed.jungseong_vertical_box.unwrap();
    let j_box = mixed.jongseong_box.unwrap();
    assert!(mixed.choseong_box.bottom() <= h_box.y + 1e-6);
    assert!(mixed.choseong_box.right() <= v_box.x + 1e-6);
    assert!(h_box.bottom() <= j_box.y + 1e-6);
    assert!(v_box.bottom() <= j_box.y + 1e-6);

    // Pixel scaling
    let scaled = mixed.scale(100.0, 200.0, 20.0, 20.0);
    assert!((scaled.choseong_box.x - (100.0 + mixed.choseong_box.x * 20.0)).abs() < 1e-9);
    assert!((scaled.choseong_box.y - (200.0 + mixed.choseong_box.y * 20.0)).abs() < 1e-9);
}

#[test]
fn hancom_pua_lossless_roundtrip_entire_range_and_jamo_bijection() {
    // Exhaustive round-trip across ALL 6,204 Hancom PUA codepoints (U+E0BC..=U+F8F7)!
    let mut total = 0usize;
    let mut canonical_syl = 0usize;
    let mut canonical_jamo = 0usize;
    for cp in HANCOM_PUA_START..=HANCOM_PUA_END {
        let pua_ch = char::from_u32(cp).unwrap();
        assert!(is_hancom_pua(pua_ch));
        let decoded = decode_hancom_pua(pua_ch).expect("within Hancom PUA range");
        assert_eq!(encode_hancom_pua(&decoded), pua_ch);

        match decoded {
            HancomPuaMapped::CanonicalSyllable {
                choseong,
                jungseong,
                jongseong,
                ..
            } => {
                assert_eq!(
                    jamo_syllable_to_hancom_pua(choseong, jungseong, jongseong),
                    Some(pua_ch)
                );
                canonical_syl += 1;
            }
            HancomPuaMapped::CanonicalJamo { jamo, .. } => {
                assert_eq!(jamo_char_to_hancom_pua(jamo), Some(pua_ch));
                canonical_jamo += 1;
            }
            HancomPuaMapped::PreservedPua(preserved) => {
                assert_eq!(preserved, pua_ch);
            }
        }
        total += 1;
    }

    assert_eq!(total, (HANCOM_PUA_END - HANCOM_PUA_START + 1) as usize);
    assert!(canonical_syl >= 60);
    assert_eq!(
        canonical_jamo,
        OLD_CHOSEONG_COUNT + OLD_JUNGSEONG_COUNT + OLD_JONGSEONG_COUNT
    );

    // Classic Hunminjeongeum PUA syllable ᄊᆞ (U+E0D4) composes into TopBottom Araea geometry
    let pua_ssa = jamo_syllable_to_hancom_pua('\u{110A}', '\u{119E}', None).unwrap();
    let composed = compose_old_hangul_text(&pua_ssa.to_string());
    assert_eq!(composed.len(), 1);
    assert!(composed[0].syllable.has_araea());
    assert_eq!(composed[0].layout_kind, SyllableLayoutKind::TopBottom);
}

// ============================================================================
// 4. Liang Pattern Hyphenation Engine Tests
// ============================================================================

#[test]
fn liang_hyphenation_hyphenation_word_and_english_core() {
    let hyph = default_english_hyphenator();
    let stats = hyph.trie_stats();
    assert!(stats.pattern_count >= 200);
    assert!(stats.node_count > 100);
    assert!(stats.point_count >= stats.pattern_count);

    // Signature test case: "hyphenation" -> "hy-phen-a-tion"
    assert_eq!(
        hyph.hyphenate_with_marker("hyphenation", "-"),
        "hy-phen-a-tion"
    );
    assert_eq!(
        hyph.hyphenate_with_marker("Hyphenation", "-"),
        "Hy-phen-a-tion"
    );

    // Core English words with left_hyphen_min = 2, right_hyphen_min = 3
    assert_eq!(hyph.hyphenate_with_marker("algorithm", "-"), "al-go-rithm");
    assert_eq!(hyph.hyphenate_with_marker("computer", "-"), "com-pu-ter");
    assert_eq!(hyph.hyphenate_with_marker("document", "-"), "doc-u-ment");
    assert_eq!(
        hyph.hyphenate_with_marker("information", "-"),
        "in-for-ma-tion"
    );
    assert_eq!(
        hyph.hyphenate_with_marker("development", "-"),
        "de-vel-op-ment"
    );
    assert_eq!(hyph.hyphenate_with_marker("example", "-"), "ex-am-ple");
    assert_eq!(hyph.hyphenate_with_marker("table", "-"), "ta-ble");
    assert_eq!(
        hyph.hyphenate_with_marker("international", "-"),
        "in-ter-na-tional"
    );
}

#[test]
fn liang_hyphenation_min_bounds_soft_hyphen_override_and_exceptions() {
    let mut hyph = Hyphenator::english();
    assert_eq!(hyph.left_hyphen_min, 2);
    assert_eq!(hyph.right_hyphen_min, 3);

    // Words shorter than left_hyphen_min + right_hyphen_min (= 5) never break
    assert!(hyph.hyphenate_positions("word").is_empty());
    assert!(hyph.hyphenate_positions("cat").is_empty());

    // Explicit soft hyphen (U+00AD) overrides Liang rules completely!
    let soft = format!("hy{SOFT_HYPHEN}phenation");
    let breaks = hyph.find_breaks(&soft);
    assert_eq!(breaks.len(), 1);
    assert!(breaks[0].from_soft_hyphen);
    assert_eq!(hyph.hyphenate_with_marker(&soft, "-"), "hy-phenation");

    // HWP inline soft hyphen (U+0018) also overrides cleanly
    let hwp_soft = format!("doc{HWP_SOFT_HYPHEN}ument");
    assert_eq!(hyph.hyphenate_with_marker(&hwp_soft, "-"), "doc-ument");

    // Custom exception dictionary overrides Liang patterns (case-insensitive)
    hyph.add_exception("pro-ject");
    let exc_breaks = hyph.find_breaks("Project");
    assert_eq!(exc_breaks.len(), 1);
    assert!(exc_breaks[0].from_exception);
    assert_eq!(hyph.hyphenate_with_marker("Project", "-"), "Pro-ject");

    // Custom relaxed bounds allow tighter breaks when explicitly requested
    let tight = Hyphenator::english().with_min_bounds(1, 2);
    assert_eq!(tight.left_hyphen_min, 1);
    assert_eq!(tight.right_hyphen_min, 2);
}

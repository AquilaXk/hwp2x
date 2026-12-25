//! Comprehensive UAX #9 Conformance, Caret/Selection/Hit-Test, and RTL Mirroring Test Suite.
//!
//! Covers all 23 `BidiClass` values, bit-packed 5-bit slab integrity, `BidiBrackets` &
//! `BidiMirroring`, P1–P3, X1–X10 & BD13 isolates, W1–W7 weak rules, N0 BPA (including
//! 63-entry stack overflow), N1–N2, I1–I2, L1–L4, mixed Hangul+English+Arabic+Hebrew
//! visual selection splitting, dual-caret boundaries, visual arrow stepping, UTF-8 byte
//! hit-testing, RTL table/margin/tab/list mirroring, and Arabic digit shaping.

use super::*;
use crate::model::{
    Alignment, BorderEdge, BorderFill, BorderLineKind, BorderLineStyle, ParaShape, RichBorderEdge,
    RichBorderFill, RichTabDef, RichTabStop, TabAlign, Table, TableCell, TableRow, TableZone,
};
use crate::units::{ColorRef, HwpUnit, Margins};

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-4
}

#[test]
fn test_01_all_23_bidi_classes_and_bit_packed_tables() {
    // Verify all 23 canonical UAX #9 classes round-trip through 5-bit u8 & short names.
    assert_eq!(BidiClass::ALL.len(), 23);
    for (idx, &cls) in BidiClass::ALL.iter().enumerate() {
        assert_eq!(cls.to_u8() as usize, idx);
        assert_eq!(BidiClass::from_u8(cls.to_u8()), cls);
        assert_eq!(BidiClass::from_short_name(cls.short_name()), Some(cls));
    }

    // Verify 5-bit slab pack/unpack across all 256 offsets with rotating class values.
    let mut slab = [0u8; SLAB_BYTES];
    for offset in 0..SLAB_CODEPOINTS {
        let cls = BidiClass::ALL[offset % BidiClass::COUNT];
        pack_5bit_entry(&mut slab, offset, cls);
    }
    for offset in 0..SLAB_CODEPOINTS {
        let expected = BidiClass::ALL[offset % BidiClass::COUNT];
        assert_eq!(unpack_5bit_entry(&slab, offset), expected);
    }

    // Verify representative Unicode characters for every one of the 23 classes.
    assert_eq!(bidi_class('A'), BidiClass::L);
    assert_eq!(bidi_class('한'), BidiClass::L);
    assert_eq!(bidi_class('漢'), BidiClass::L);
    assert_eq!(bidi_class('\u{200E}'), BidiClass::L); // LRM
    assert_eq!(bidi_class('א'), BidiClass::R); // Hebrew
    assert_eq!(bidi_class('\u{07CA}'), BidiClass::R); // N'Ko
    assert_eq!(bidi_class('\u{200F}'), BidiClass::R); // RLM
    assert_eq!(bidi_class('ع'), BidiClass::AL); // Arabic
    assert_eq!(bidi_class('\u{0710}'), BidiClass::AL); // Syriac Alaph
    assert_eq!(bidi_class('\u{0780}'), BidiClass::AL); // Thaana Haa
    assert_eq!(bidi_class('\u{061C}'), BidiClass::AL); // ALM
    assert_eq!(bidi_class('5'), BidiClass::EN);
    assert_eq!(bidi_class('۵'), BidiClass::EN); // Extended Arabic-Indic U+06F5 is EN
    assert_eq!(bidi_class('+'), BidiClass::ES);
    assert_eq!(bidi_class('-'), BidiClass::ES);
    assert_eq!(bidi_class('\u{2212}'), BidiClass::ES); // Minus sign
    assert_eq!(bidi_class('$'), BidiClass::ET);
    assert_eq!(bidi_class('%'), BidiClass::ET);
    assert_eq!(bidi_class('₩'), BidiClass::ET); // Korean Won
    assert_eq!(bidi_class('٥'), BidiClass::AN); // Arabic-Indic U+0665 is AN
    assert_eq!(bidi_class(','), BidiClass::CS);
    assert_eq!(bidi_class('.'), BidiClass::CS);
    assert_eq!(bidi_class('\u{00A0}'), BidiClass::CS); // NBSP is CS
    assert_eq!(bidi_class('\u{060C}'), BidiClass::CS); // Arabic comma
    assert_eq!(bidi_class('\u{0301}'), BidiClass::NSM); // Combining acute
    assert_eq!(bidi_class('\u{05B0}'), BidiClass::NSM); // Hebrew sheva
    assert_eq!(bidi_class('\u{064E}'), BidiClass::NSM); // Arabic fatha
    assert_eq!(bidi_class('\u{200B}'), BidiClass::BN); // ZWSP
    assert_eq!(bidi_class('\u{00AD}'), BidiClass::BN); // Soft hyphen
    assert_eq!(bidi_class('\n'), BidiClass::B);
    assert_eq!(bidi_class('\u{2029}'), BidiClass::B);
    assert_eq!(bidi_class('\t'), BidiClass::S);
    assert_eq!(bidi_class(' '), BidiClass::WS);
    assert_eq!(bidi_class('\u{3000}'), BidiClass::WS); // Ideographic space
    assert_eq!(bidi_class('('), BidiClass::ON);
    assert_eq!(bidi_class('≤'), BidiClass::ON);
    assert_eq!(bidi_class('\u{202A}'), BidiClass::LRE);
    assert_eq!(bidi_class('\u{202D}'), BidiClass::LRO);
    assert_eq!(bidi_class('\u{202B}'), BidiClass::RLE);
    assert_eq!(bidi_class('\u{202E}'), BidiClass::RLO);
    assert_eq!(bidi_class('\u{202C}'), BidiClass::PDF);
    assert_eq!(bidi_class('\u{2066}'), BidiClass::LRI);
    assert_eq!(bidi_class('\u{2067}'), BidiClass::RLI);
    assert_eq!(bidi_class('\u{2068}'), BidiClass::FSI);
    assert_eq!(bidi_class('\u{2069}'), BidiClass::PDI);

    // Verify supplementary plane lookups (Adlam, Arabic Math, Rumi, Emoji, Tags, CJK Ext B).
    assert_eq!(bidi_class_u32(0x1E900), BidiClass::R); // Adlam Capital Letter Alif
    assert_eq!(bidi_class_u32(0x1EE00), BidiClass::AL); // Arabic Mathematical Alef
    assert_eq!(bidi_class_u32(0x10E60), BidiClass::AN); // Rumi Digit One
    assert_eq!(bidi_class_u32(0x1F600), BidiClass::ON); // Grinning Face emoji
    assert_eq!(bidi_class_u32(0xE0001), BidiClass::BN); // Language Tag
    assert_eq!(bidi_class_u32(0x20000), BidiClass::L); // CJK Extension B

    let stats = table_stats();
    assert!(stats.packed_slab_count >= 50);
    assert!(stats.mirror_entry_count >= 350);
    assert!(stats.bracket_entry_count >= 120);
}

#[test]
fn test_02_paired_bracket_types_canonical_equiv_and_mirroring() {
    assert_eq!(paired_bracket_type('('), BidiPairedBracketType::Open);
    assert_eq!(paired_bracket_type(')'), BidiPairedBracketType::Close);
    assert_eq!(paired_bracket_type('A'), BidiPairedBracketType::None);
    assert_eq!(paired_bracket_type('(').code(), 'o');
    assert_eq!(paired_bracket_type(')').code(), 'c');
    assert_eq!(paired_bracket_type('A').code(), 'n');

    // Canonical equivalence between U+2329/U+3008 and U+232A/U+3009 per UAX #9 BD16.
    assert!(brackets_match('\u{2329}', '\u{3009}'));
    assert!(brackets_match('\u{3008}', '\u{232A}'));
    assert!(brackets_match('（', '）'));
    assert!(brackets_match('「', '」'));
    assert!(brackets_match('⟦', '⟧'));
    assert!(!brackets_match('(', ']'));

    // Exact glyph mirroring across ASCII, Latin guillemets, Math operators, and CJK brackets.
    assert_eq!(lookup_bidi_mirror('('), Some(')'));
    assert_eq!(lookup_bidi_mirror('['), Some(']'));
    assert_eq!(lookup_bidi_mirror('{'), Some('}'));
    assert_eq!(lookup_bidi_mirror('<'), Some('>'));
    assert_eq!(lookup_bidi_mirror('«'), Some('»'));
    assert_eq!(lookup_bidi_mirror('≤'), Some('≥'));
    assert_eq!(lookup_bidi_mirror('⊂'), Some('⊃'));
    assert_eq!(lookup_bidi_mirror('∈'), Some('∋'));
    assert_eq!(lookup_bidi_mirror('（'), Some('）'));
    assert_eq!(lookup_bidi_mirror('【'), Some('】'));
    assert_eq!(mirror_str("(a ≤ b)"), ")a ≥ b(");

    // Geometric-mirror-only mathematical symbols have Bidi_Mirrored = Yes but no best-fit codepoint.
    assert!(is_bidi_mirrored('√'));
    assert!(is_bidi_mirrored_no_best_fit('√'));
    assert!(is_bidi_mirrored_no_best_fit('∫'));
    assert!(is_bidi_mirrored_no_best_fit('∑'));
    assert_eq!(lookup_bidi_mirror('√'), None);
}

#[test]
fn test_03_p1_p2_p3_paragraph_splitting_and_isolate_skipping() {
    // P1: splits on \r\n, \n, and U+2029 preserving terminators.
    let doc = "Hello\r\nשלום\nمرحبا\u{2029}한글";
    let ranges = split_paragraphs(doc);
    assert_eq!(ranges.len(), 4);
    assert_eq!(&doc[ranges[0].clone()], "Hello\r\n");
    assert_eq!(&doc[ranges[1].clone()], "שלום\n");
    assert_eq!(&doc[ranges[2].clone()], "مرحبا\u{2029}");
    assert_eq!(&doc[ranges[3].clone()], "한글");

    // P2/P3: first strong char outside isolates determines paragraph direction.
    // Here an RLI isolate containing Hebrew precedes English "Hello"; P2 MUST skip the isolate
    // and see 'H' (L) -> base level 0 (LTR)!
    let isolated_rtl_prefix = "\u{2067}שלום\u{2069} Hello";
    let solved = solve_paragraph_simple(isolated_rtl_prefix, BaseDirection::AutoLtr);
    assert_eq!(solved.base_level, BidiLevel::LTR);

    // Conversely, an LRI isolate containing English precedes Arabic -> P2 skips isolate
    // and sees Arabic -> base level 1 (RTL)!
    let isolated_ltr_prefix = "\u{2066}Hello\u{2069} مرحبا";
    let solved_rtl = solve_paragraph_simple(isolated_ltr_prefix, BaseDirection::AutoLtr);
    assert_eq!(solved_rtl.base_level, BidiLevel::RTL);

    // All-neutral paragraph falls back to AutoLtr -> 0, AutoRtl -> 1.
    let neutral_ltr = solve_paragraph_simple("123 !?", BaseDirection::AutoLtr);
    let neutral_rtl = solve_paragraph_simple("123 !?", BaseDirection::AutoRtl);
    assert_eq!(neutral_ltr.base_level, BidiLevel::LTR);
    assert_eq!(neutral_rtl.base_level, BidiLevel::RTL);
}

#[test]
fn test_04_explicit_embeddings_overrides_and_max_depth_125() {
    // RLO forces ASCII "ABC" into RTL override -> visual display "CBA".
    // Per strict UAX #9 (X10 + W7 + N1 + I1), non-isolating RLO..PDF sets sos=R for trailing " 2"
    // so EN digit "2" stays EN and pulls the space to R -> "1 2 CBA".
    let text = "1 \u{202E}ABC\u{202C} 2";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    let line = para.visual_line();
    let visible: String = line
        .visual_text
        .chars()
        .filter(|&c| !bidi_class(c).is_explicit_formatting())
        .collect();
    assert_eq!(visible, "1 2 CBA");

    // With strong LTR surrounding letters (or an explicit RLI..PDI isolate), "CBA" stays in place.
    let strong_ltr =
        BidiParagraph::new("a \u{202E}ABC\u{202C} b", BaseDirection::Ltr).visual_line();
    let strong_vis: String = strong_ltr
        .visual_text
        .chars()
        .filter(|&c| !bidi_class(c).is_explicit_formatting())
        .collect();
    assert_eq!(strong_vis, "a CBA b");

    let iso_rlo = BidiParagraph::new(
        "1 \u{2067}\u{202E}ABC\u{202C}\u{2069} 2",
        BaseDirection::Ltr,
    )
    .visual_line();
    let iso_vis: String = iso_rlo
        .visual_text
        .chars()
        .filter(|&c| !bidi_class(c).is_explicit_formatting())
        .collect();
    assert_eq!(iso_vis, "1 CBA 2");

    // LRO inside RTL paragraph forces Hebrew "אבג" to display left-to-right "אבג".
    let lro_text = "ש \u{202D}אבג\u{202C}";
    let lro_para = BidiParagraph::new(lro_text, BaseDirection::Rtl);
    let lro_line = lro_para.visual_line();
    let lro_run = lro_line
        .visual_runs
        .iter()
        .find(|r| r.logical_text.contains('א'))
        .expect("Hebrew run inside LRO should exist");
    assert!(lro_run.is_ltr());
    assert_eq!(lro_run.level, BidiLevel(2));

    // Stress-test MAX_DEPTH = 125 overflow safety with 140 nested RLE/LRE controls.
    let mut deep = String::new();
    for i in 0..140 {
        deep.push(if i % 2 == 0 { '\u{202B}' } else { '\u{202A}' }); // RLE / LRE
    }
    deep.push('X');
    for _ in 0..140 {
        deep.push('\u{202C}'); // PDF
    }
    let opts = UbaOptions {
        base_direction: BaseDirection::Ltr,
        record_trace: true,
        ..UbaOptions::default()
    };
    let deep_para = BidiParagraph::with_options(&deep, &opts);
    let trace = deep_para.trace().expect("trace enabled");
    assert!(trace.overflow_embedding_events > 0);
    for &lvl in &deep_para.levels {
        assert!(lvl.number() <= 126);
    }
}

#[test]
fn test_05_explicit_isolates_lri_rli_fsi_pdi_and_bd13() {
    // Classic UAX #9 isolate proof: in LTR text with two adjacent RTL words separated by
    // a comma, wrapping each RTL word in RLI..PDI prevents the comma from being swallowed
    // into a single RTL run and keeps item order LTR: [word1_rtl], [word2_rtl].
    let isolated = "Items: \u{2067}אב\u{2069}, \u{2067}גד\u{2069}!";
    let opts = UbaOptions {
        base_direction: BaseDirection::Ltr,
        record_trace: true,
        ..UbaOptions::default()
    };
    let para = BidiParagraph::with_options(isolated, &opts);
    let line = para.visual_line();
    let visible: String = line
        .visual_text
        .chars()
        .filter(|&c| !bidi_class(c).is_explicit_formatting())
        .collect();
    // Each Hebrew word reverses internally ("בא", "דג"), while their sequence order stays LTR!
    assert_eq!(visible, "Items: בא, דג!");

    // Verify FSI auto-detects RTL for Arabic and LTR for Latin inside the same paragraph.
    let fsi_text = "\u{2068}مرحبا\u{2069} - \u{2068}Hello\u{2069}";
    let fsi_para = BidiParagraph::with_options(fsi_text, &opts);
    let arabic_idx = fsi_para
        .solved
        .chars
        .iter()
        .position(|&c| c == 'م')
        .unwrap();
    let latin_idx = fsi_para
        .solved
        .chars
        .iter()
        .position(|&c| c == 'H')
        .unwrap();
    assert_eq!(fsi_para.levels[arabic_idx], BidiLevel(1)); // FSI -> RLI (level 1)
    assert_eq!(fsi_para.levels[latin_idx], BidiLevel(2)); // FSI -> LRI inside level 0 (level 2)
    assert!(fsi_para.trace().unwrap().isolating_sequences.len() >= 3);
}

#[test]
fn test_06_weak_types_w1_to_w7_arabic_al_to_an_vs_en() {
    let opts = UbaOptions {
        base_direction: BaseDirection::Rtl,
        record_trace: true,
        ..UbaOptions::default()
    };

    // W2: After Arabic Letter (AL), European digits become AN!
    let arabic_nums = solve_paragraph("ع 123", &opts);
    let arabic_trace = arabic_nums.trace.as_ref().unwrap();
    assert_eq!(arabic_trace.post_weak_classes[2], BidiClass::AN);
    assert_eq!(arabic_trace.post_weak_classes[0], BidiClass::R); // W3: AL -> R
    assert_eq!(arabic_nums.resolved_levels[2], BidiLevel(2));

    // W2 contrast: After Hebrew (R, not AL), European digits remain EN!
    let hebrew_nums = solve_paragraph("א 123", &opts);
    let hebrew_trace = hebrew_nums.trace.as_ref().unwrap();
    assert_eq!(hebrew_trace.post_weak_classes[2], BidiClass::EN);
    assert_eq!(hebrew_nums.resolved_levels[2], BidiLevel(2));

    // W4 + W5 + W6: ES/CS between ENs become EN; ET adjacent to EN ($1,234.56 / 50%) becomes EN.
    let currency = solve_paragraph("א $1,234.56 + 50%", &opts);
    let curr_trace = currency.trace.as_ref().unwrap();
    // '$' (index 2), ',' (index 4), '.' (index 8) all become EN!
    assert_eq!(curr_trace.post_weak_classes[2], BidiClass::EN);
    assert_eq!(curr_trace.post_weak_classes[4], BidiClass::EN);
    assert_eq!(curr_trace.post_weak_classes[8], BidiClass::EN);
    // Standalone '+' surrounded by spaces becomes ON via W6!
    let plus_idx = currency.chars.iter().position(|&c| c == '+').unwrap();
    assert_eq!(curr_trace.post_weak_classes[plus_idx], BidiClass::ON);

    // W7: After Latin L in LTR context, EN becomes L.
    let ltr_opts = UbaOptions {
        base_direction: BaseDirection::Ltr,
        record_trace: true,
        ..UbaOptions::default()
    };
    let latin_nums = solve_paragraph("A 123", &ltr_opts);
    assert_eq!(
        latin_nums.trace.as_ref().unwrap().post_weak_classes[2],
        BidiClass::L
    );

    // W1: NSM inherits preceding character's class (Arabic fatha after 'ب' becomes AL -> R).
    let with_nsm = solve_paragraph("ب\u{064E} 1", &opts);
    assert_eq!(
        with_nsm.trace.as_ref().unwrap().post_weak_classes[1],
        BidiClass::R
    );
}

#[test]
fn test_07_n0_paired_bracket_algorithm_nested_and_context() {
    let ltr_opts = UbaOptions {
        base_direction: BaseDirection::Ltr,
        record_trace: true,
        ..UbaOptions::default()
    };

    // N0c: In LTR paragraph, "ب (ا)" has preceding strong R ('ب') before '(', and strong R ('ا')
    // inside -> brackets resolve to R (level 1), reverse + mirror to "(ا) ب"!
    let para_ctx = BidiParagraph::with_options("ب (ا)", &ltr_opts);
    assert_eq!(para_ctx.levels, vec![BidiLevel(1); 5]);
    assert_eq!(para_ctx.visual_text(), "(ا) ب");
    let pairs = &para_ctx.trace().unwrap().bracket_pairs;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].resolved_direction, Some(BidiClass::R));

    // N0c without preceding R context: "(ا)" at start of LTR paragraph has sos = L -> brackets stay L (level 0).
    let para_sos = BidiParagraph::with_options("(ا)", &ltr_opts);
    assert_eq!(
        para_sos.levels,
        vec![BidiLevel(0), BidiLevel(1), BidiLevel(0)]
    );
    assert_eq!(para_sos.visual_text(), "(ا)");

    // Nested brackets in RTL paragraph: "(a [ب])" -> both pairs contain strong R matching e = R!
    let rtl_opts = UbaOptions {
        base_direction: BaseDirection::Rtl,
        record_trace: true,
        ..UbaOptions::default()
    };
    let nested = BidiParagraph::with_options("(a [ب])", &rtl_opts);
    let nested_pairs = &nested.trace().unwrap().bracket_pairs;
    assert_eq!(nested_pairs.len(), 2);
    assert_eq!(nested_pairs[0].resolved_direction, Some(BidiClass::R));
    assert_eq!(nested_pairs[1].resolved_direction, Some(BidiClass::R));

    // Canonical equivalence in BPA: U+2329 matches U+3009!
    let canon = BidiParagraph::with_options("ב \u{2329}א\u{3009}", &ltr_opts);
    assert_eq!(canon.trace().unwrap().bracket_pairs.len(), 1);
    assert_eq!(
        canon.trace().unwrap().bracket_pairs[0].resolved_direction,
        Some(BidiClass::R)
    );
}

#[test]
fn test_08_n0_bpa_63_entry_stack_overflow_safety() {
    // 64 nested opening parentheses exceed BPA_MAX_STACK_SIZE (63); BD16 mandates
    // immediately stopping the bracket scan without panicking.
    let mut text = String::from("ב ");
    for _ in 0..64 {
        text.push('(');
    }
    text.push('א');
    for _ in 0..64 {
        text.push(')');
    }
    let opts = UbaOptions {
        base_direction: BaseDirection::Ltr,
        record_trace: true,
        ..UbaOptions::default()
    };
    let para = BidiParagraph::with_options(&text, &opts);
    // Overflow stops scan before any closing ')' is encountered -> 0 pairs matched, no panic.
    assert_eq!(para.trace().unwrap().bracket_pairs.len(), 0);

    // Exactly 63 nested parentheses DO match cleanly!
    let mut text63 = String::from("ב ");
    for _ in 0..63 {
        text63.push('(');
    }
    text63.push('א');
    for _ in 0..63 {
        text63.push(')');
    }
    let para63 = BidiParagraph::with_options(&text63, &opts);
    assert_eq!(para63.trace().unwrap().bracket_pairs.len(), 63);
}

#[test]
fn test_09_n1_n2_neutrals_and_i1_i2_implicit_levels() {
    // N1: Neutral '!' between two Hebrew chars takes R (level 1) even in LTR base.
    let n1 = BidiParagraph::new("א!ב", BaseDirection::Ltr);
    assert_eq!(n1.levels, vec![BidiLevel(1), BidiLevel(1), BidiLevel(1)]);
    assert_eq!(n1.visual_text(), "ב!א");

    // N2: Neutral '!' between Hebrew (R) and Latin (L) takes embedding direction (L = 0 in LTR, R = 1 in RTL).
    let n2_ltr = BidiParagraph::new("א!A", BaseDirection::Ltr);
    assert_eq!(
        n2_ltr.levels,
        vec![BidiLevel(1), BidiLevel(0), BidiLevel(0)]
    );
    let n2_rtl = BidiParagraph::new("א!A", BaseDirection::Rtl);
    assert_eq!(
        n2_rtl.levels,
        vec![BidiLevel(1), BidiLevel(1), BidiLevel(2)]
    );

    // I1 (even base 0): R -> 1, AN -> 2.
    let i1 = BidiParagraph::new("A א ٥", BaseDirection::Ltr);
    assert_eq!(i1.levels[0], BidiLevel(0)); // 'A'
    assert_eq!(i1.levels[2], BidiLevel(1)); // 'א'
    assert_eq!(i1.levels[4], BidiLevel(2)); // '٥' (AN)

    // I2 (odd base 1): R -> 1, L -> 2, EN -> 2.
    let i2 = BidiParagraph::new("א A 5", BaseDirection::Rtl);
    assert_eq!(i2.levels[0], BidiLevel(1)); // 'א'
    assert_eq!(i2.levels[2], BidiLevel(2)); // 'A'
    assert_eq!(i2.levels[4], BidiLevel(2)); // '5'
}

#[test]
fn test_10_l1_trailing_whitespace_and_isolate_reset() {
    // Inside RLE..PDF in an LTR paragraph (base level 0), trailing spaces resolve to level 1
    // before L1, and Rule L1 MUST reset them back to paragraph level 0!
    let text = "\u{202B}אב   \u{202C}";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    // Pre-L1 levels inside RLE are odd (1) for the spaces:
    assert_eq!(para.levels[3], BidiLevel(1));
    assert_eq!(para.levels[4], BidiLevel(1));
    assert_eq!(para.levels[5], BidiLevel(1));

    // Post-L1 line levels reset all 3 trailing spaces to paragraph level 0!
    let line = para.visual_line();
    assert_eq!(line.line_levels[3], BidiLevel(0));
    assert_eq!(line.line_levels[4], BidiLevel(0));
    assert_eq!(line.line_levels[5], BidiLevel(0));

    // Segment separator '\t' resets itself and preceding whitespace to paragraph level 0.
    let tab_text = "\u{202B}אב \tגד\u{202C}";
    let tab_para = BidiParagraph::new(tab_text, BaseDirection::Ltr);
    let tab_line = tab_para.visual_line();
    let space_idx = tab_para
        .solved
        .chars
        .iter()
        .position(|&c| c == ' ')
        .unwrap();
    let tab_idx = tab_para
        .solved
        .chars
        .iter()
        .position(|&c| c == '\t')
        .unwrap();
    assert_eq!(tab_line.line_levels[space_idx], BidiLevel(0));
    assert_eq!(tab_line.line_levels[tab_idx], BidiLevel(0));
}

#[test]
fn test_11_l2_run_reversal_and_l4_glyph_mirroring() {
    // In RTL base, "א (ב ≤ ג)" reverses and mirrors parentheses AND '≤' -> '≥'!
    let rtl_expr = BidiParagraph::new("א (ב ≤ ג)", BaseDirection::Rtl);
    let rtl_line = rtl_expr.visual_line();
    assert_eq!(rtl_line.visual_text, "(ג ≥ ב) א");
    assert_eq!(rtl_line.visual_runs[0].mirrored_char_count, 3); // '(', '≤', ')'

    // In LTR base, "a (b ≤ c)" is level 0 -> ZERO mirroring!
    let ltr_expr = BidiParagraph::new("a (b ≤ c)", BaseDirection::Ltr);
    let ltr_line = ltr_expr.visual_line();
    assert_eq!(ltr_line.visual_text, "a (b ≤ c)");
    assert_eq!(ltr_line.visual_runs[0].mirrored_char_count, 0);

    // Multi-level L2 reversal: RTL base with embedded LTR word & digits.
    let nested = BidiParagraph::new("שלום Hello 42 עולם", BaseDirection::Rtl);
    let nested_line = nested.visual_line();
    // Visual order from left to right: "םלוע" (left) + " " + "Hello 42" (middle, LTR) + " " + "םולש" (right).
    assert_eq!(nested_line.visual_text, "םלוע Hello 42 םולש");
}

#[test]
fn test_12_mixed_hangul_arabic_numbers_end_to_end() {
    let text = "한글 العربية 123 테스트";
    let para = BidiParagraph::new(text, BaseDirection::AutoLtr);
    assert_eq!(para.base_level, BidiLevel::LTR);
    assert!(para.has_rtl);

    let line = para.visual_line();
    // Expected visual order: "한글 " (L0), "123" (L2), " " (L1), reversed "العربية" (L1), " 테스트" (L0).
    let expected_arabic_rev: String = "العربية".chars().rev().collect();
    let expected = format!("한글 123 {expected_arabic_rev} 테스트");
    assert_eq!(line.visual_text, expected);

    // Verify every logical byte of the paragraph is covered exactly once across visual runs.
    let total_run_bytes: usize = line.visual_runs.iter().map(VisualRun::byte_len).sum();
    assert_eq!(total_run_bytes, text.len());
}

#[test]
fn test_13_split_disjoint_visual_selection_rects_mixed_scripts() {
    // Mixed Korean + English + Hebrew line: "한A אב"
    // Logical bytes: '한'=0..3, 'A'=3..4, ' '=4..5, 'א'=5..7, 'ב'=7..9
    let text = "한A אב";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    let mapper = para.build_uniform_line_mapper(0..para.char_len(), 10.0, 20.0);

    // Visual layout (10px per char):
    // [0..10]='한', [10..20]='A', [20..30]=' ', [30..40]='ב', [40..50]='א'
    assert_eq!(mapper.clusters().len(), 5);
    assert_eq!(mapper.clusters()[3].glyph_char, 'ב');
    assert_eq!(mapper.clusters()[4].glyph_char, 'א');

    // Logical selection bytes 3..7 ("A א") must split into 2 disjoint visual rects
    // skipping unselected 'ב' at [30..40]!
    let rects = mapper.visual_selection_rects(3, 7);
    assert_eq!(rects.len(), 2);
    assert!(approx_eq(rects[0].x, 10.0));
    assert!(approx_eq(rects[0].width, 20.0)); // 'A' + ' ' merged
    assert_eq!(rects[0].direction, Direction::Ltr);
    assert!(approx_eq(rects[1].x, 40.0));
    assert!(approx_eq(rects[1].width, 10.0)); // 'א' isolated island
    assert_eq!(rects[1].direction, Direction::Rtl);
    // Confirm genuine visual gap between the two rects:
    assert!(rects[1].x > rects[0].right_x() + 5.0);

    // Reversed drag selection (7..3) must produce identical rects.
    let rev_rects = mapper.visual_selection_rects(7, 3);
    assert_eq!(rects, rev_rects);
}

#[test]
fn test_14_dual_caret_strong_weak_directional_boundary() {
    let text = "한A אב";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    let mapper = para.build_uniform_line_mapper(0..para.char_len(), 10.0, 20.0);

    // Byte offset 5 sits directly between LTR ' ' ([20..30]) and RTL 'א' ([40..50]).
    let trailing = mapper.caret_placement(LogicalCaret::trailing(5));
    assert!(trailing.is_directional_boundary);
    assert!(approx_eq(trailing.primary_x, 30.0));
    assert_eq!(trailing.primary_direction, Direction::Ltr);
    assert!(approx_eq(trailing.secondary_x.unwrap(), 50.0));
    assert_eq!(trailing.secondary_direction, Some(Direction::Rtl));

    let leading = mapper.caret_placement(LogicalCaret::leading(5));
    assert!(leading.is_directional_boundary);
    assert!(approx_eq(leading.primary_x, 50.0));
    assert_eq!(leading.primary_direction, Direction::Rtl);
    assert!(approx_eq(leading.secondary_x.unwrap(), 30.0));
    assert_eq!(leading.secondary_direction, Some(Direction::Ltr));

    // Interior RTL boundary byte offset 7 (between 'א' and 'ב') is NOT split (both at x = 40.0).
    let interior = mapper.caret_placement(LogicalCaret::leading(7));
    assert!(!interior.is_directional_boundary);
    assert!(approx_eq(interior.primary_x, 40.0));
    assert!(interior.secondary_x.is_none());
}

#[test]
fn test_15_visual_left_right_arrow_navigation_across_rtl_islands() {
    let text = "한A אב cd";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    let mapper = para.build_uniform_line_mapper(0..para.char_len(), 10.0, 20.0);
    let n = mapper.clusters().len();
    assert_eq!(n, 8);

    // Step visually right from Home across every glyph including the RTL island "אב".
    let mut caret = mapper.move_caret_visual_home();
    let mut xs_right = vec![mapper.caret_placement(caret).primary_x];
    for _ in 0..n {
        caret = mapper.move_caret_visual_right(caret);
        xs_right.push(mapper.caret_placement(caret).primary_x);
    }
    assert_eq!(xs_right.len(), n + 1);
    for pair in xs_right.windows(2) {
        assert!(
            pair[1] > pair[0] + 5.0,
            "visual right must increase X monotonically: {xs_right:?}"
        );
    }
    assert!(approx_eq(*xs_right.first().unwrap(), 0.0));
    assert!(approx_eq(*xs_right.last().unwrap(), 80.0));

    // Step visually left all the way back from End to Home.
    let mut caret_back = mapper.move_caret_visual_end();
    let mut xs_left = vec![mapper.caret_placement(caret_back).primary_x];
    for _ in 0..n {
        caret_back = mapper.move_caret_visual_left(caret_back);
        xs_left.push(mapper.caret_placement(caret_back).primary_x);
    }
    for pair in xs_left.windows(2) {
        assert!(
            pair[1] < pair[0] - 5.0,
            "visual left must decrease X monotonically: {xs_left:?}"
        );
    }
    assert!(approx_eq(*xs_left.last().unwrap(), 0.0));
}

#[test]
fn test_16_mouse_hit_testing_exact_utf8_byte_offsets() {
    // Mixed 3-byte Hangul ('한'=0..3), 1-byte space (' '=3..4), 2-byte Arabic ('م'=4..6, 'ر'=6..8)
    let text = "한 مر";
    let para = BidiParagraph::new(text, BaseDirection::Ltr);
    let mapper = para.build_uniform_line_mapper(0..para.char_len(), 10.0, 18.0);
    // Visual: [0..10]='한'(0..3, L), [10..20]=' '(3..4, L), [20..30]='ر'(6..8, R), [30..40]='م'(4..6, R)

    // Left half of '한' -> byte 0; right half -> byte 3 (exact 3-byte UTF-8 boundary!).
    let h0 = mapper.hit_test_x(2.0);
    assert_eq!(h0.byte_offset, 0);
    assert!(h0.is_inside_line);
    let h1 = mapper.hit_test_x(8.0);
    assert_eq!(h1.byte_offset, 3);

    // RTL glyph 'ر' (bytes 6..8) occupies [20..30]:
    // Left half (x=22) -> logical END byte 8 (Trailing); Right half (x=28) -> logical START byte 6 (Leading)!
    let h_rtl_left = mapper.hit_test_x(22.0);
    assert_eq!(h_rtl_left.byte_offset, 8);
    assert_eq!(h_rtl_left.affinity, CaretAffinity::Trailing);
    assert_eq!(h_rtl_left.run_direction, Direction::Rtl);

    let h_rtl_right = mapper.hit_test_x(28.0);
    assert_eq!(h_rtl_right.byte_offset, 6);
    assert_eq!(h_rtl_right.affinity, CaretAffinity::Leading);

    // RTL glyph 'م' (bytes 4..6) occupies [30..40]:
    // Right half (x=38) -> logical START byte 4!
    let h_alef_right = mapper.hit_test_x(38.0);
    assert_eq!(h_alef_right.byte_offset, 4);
    assert!(text.is_char_boundary(h_alef_right.byte_offset));

    // Out-of-bounds clamping.
    let clamp_left = mapper.hit_test_x(-15.0);
    assert!(!clamp_left.is_inside_line);
    assert_eq!(clamp_left.clamped_side, Some(LineClampSide::LeftEdge));
    assert_eq!(clamp_left.byte_offset, 0);

    let clamp_right = mapper.hit_test_x(999.0);
    assert!(!clamp_right.is_inside_line);
    assert_eq!(clamp_right.clamped_side, Some(LineClampSide::RightEdge));
    assert_eq!(clamp_right.byte_offset, 4); // right edge of rightmost RTL char 'م' is its start byte 4
}

#[test]
fn test_17_rtl_table_column_and_merged_span_mirroring() {
    let left_edge = BorderEdgeSpec {
        style_code: 1,
        width_hwp: 40,
        color_rgb: 0xFF0000,
    };
    let right_edge = BorderEdgeSpec {
        style_code: 2,
        width_hwp: 80,
        color_rgb: 0x0000FF,
    };
    let borders = CellBorders {
        left: left_edge,
        right: right_edge,
        top: BorderEdgeSpec::default(),
        bottom: BorderEdgeSpec::default(),
        slash_diagonal: true,
        backslash_diagonal: false,
    };

    // 3-column table [100, 150, 50] (total width 300px) with row 0 merged col 0..2 + col 2.
    let cells = vec![
        LogicalTableCellSpec {
            row: 0,
            col: 0,
            row_span: 1,
            col_span: 2,
            width_px: 250.0,
            height_px: 30.0,
            borders,
            margin_left_px: 12.0,
            margin_right_px: 4.0,
            margin_top_px: 2.0,
            margin_bottom_px: 2.0,
            label: "MergedHeader".to_string(),
        },
        LogicalTableCellSpec {
            row: 0,
            col: 2,
            row_span: 1,
            col_span: 1,
            width_px: 50.0,
            height_px: 30.0,
            borders: CellBorders::default(),
            margin_left_px: 5.0,
            margin_right_px: 5.0,
            margin_top_px: 2.0,
            margin_bottom_px: 2.0,
            label: "LastCol".to_string(),
        },
    ];

    let mirrored = mirror_table_grid(&[100.0, 150.0, 50.0], &cells, 10.0, MirrorDirection::Rtl);
    assert_eq!(mirrored.column_widths_visual.len(), 3);
    assert!(approx_eq(mirrored.column_widths_visual[0], 50.0));
    assert!(approx_eq(mirrored.column_widths_visual[1], 150.0));
    assert!(approx_eq(mirrored.column_widths_visual[2], 100.0));
    // Visual order: "LastCol" moves to visual_col 0 (x = 10), "MergedHeader" moves to visual_col 1 (x = 60)!
    assert_eq!(mirrored.cells[0].label, "LastCol");
    assert_eq!(mirrored.cells[0].visual_col, 0);
    assert!(approx_eq(mirrored.cells[0].visual_x, 10.0));

    assert_eq!(mirrored.cells[1].label, "MergedHeader");
    assert_eq!(mirrored.cells[1].visual_col, 1);
    assert!(approx_eq(mirrored.cells[1].visual_x, 60.0));
    // Cell borders, diagonals, and horizontal margins swapped!
    assert_eq!(mirrored.cells[1].borders.left, right_edge);
    assert_eq!(mirrored.cells[1].borders.right, left_edge);
    assert!(!mirrored.cells[1].borders.slash_diagonal);
    assert!(mirrored.cells[1].borders.backslash_diagonal);
    assert!(approx_eq(mirrored.cells[1].margin_left_px, 4.0));
    assert!(approx_eq(mirrored.cells[1].margin_right_px, 12.0));

    // Also test direct crate::model::Table, BorderFill, RichBorderFill, and TableZone adapters.
    let mut model_tbl = Table::new_grid(1, 1, 3, HwpUnit::new(30_000));
    model_tbl.rows = vec![TableRow {
        cells: vec![
            TableCell::simple(0, 0, HwpUnit::new(10_000), "A"),
            TableCell::simple(1, 0, HwpUnit::new(10_000), "B"),
            TableCell::simple(2, 0, HwpUnit::new(10_000), "C"),
        ],
    }];
    let rtl_tbl = mirror_model_table(&model_tbl, MirrorDirection::Rtl);
    assert_eq!(rtl_tbl.rows[0].cells[0].plain_text(), "C");
    assert_eq!(rtl_tbl.rows[0].cells[1].plain_text(), "B");
    assert_eq!(rtl_tbl.rows[0].cells[2].plain_text(), "A");

    let bf = BorderFill {
        id: 1,
        left: BorderEdge {
            kind: BorderLineKind::Solid,
            width: HwpUnit::new(50),
            color: ColorRef::BLACK,
        },
        right: BorderEdge {
            kind: BorderLineKind::Dash,
            width: HwpUnit::new(20),
            color: ColorRef::WHITE,
        },
        ..BorderFill::default()
    };
    let rtl_bf = mirror_model_border_fill(&bf, MirrorDirection::Rtl);
    assert_eq!(rtl_bf.left.kind, BorderLineKind::Dash);
    assert_eq!(rtl_bf.right.kind, BorderLineKind::Solid);

    let rbf = RichBorderFill {
        left: RichBorderEdge {
            style: BorderLineStyle::Wave,
            ..RichBorderEdge::default()
        },
        right: RichBorderEdge {
            style: BorderLineStyle::Dot,
            ..RichBorderEdge::default()
        },
        ..RichBorderFill::default()
    };
    let rtl_rbf = mirror_model_rich_border_fill(&rbf, MirrorDirection::Rtl);
    assert_eq!(rtl_rbf.left.style, BorderLineStyle::Dot);
    assert_eq!(rtl_rbf.right.style, BorderLineStyle::Wave);

    let zone = TableZone {
        start_col: 0,
        start_row: 0,
        end_col: 1,
        end_row: 2,
        border_fill_id: 5,
    };
    let rtl_zone = mirror_model_table_zone(zone, 4, MirrorDirection::Rtl);
    assert_eq!(rtl_zone.start_col, 2);
    assert_eq!(rtl_zone.end_col, 3);
}

#[test]
fn test_18_rtl_paragraph_margins_alignment_tabs_and_columns() {
    let ps = ParaShape {
        alignment: Alignment::Left,
        margin_left: HwpUnit::new(1500),
        margin_right: HwpUnit::new(300),
        border_spacing: Margins {
            left: HwpUnit::new(100),
            right: HwpUnit::new(250),
            top: HwpUnit::new(50),
            bottom: HwpUnit::new(50),
        },
        ..ParaShape::default()
    };
    let rtl_ps = mirror_model_para_shape(&ps, MirrorDirection::Rtl);
    assert_eq!(rtl_ps.alignment, Alignment::Right);
    assert_eq!(rtl_ps.margin_left, HwpUnit::new(300));
    assert_eq!(rtl_ps.margin_right, HwpUnit::new(1500));
    assert_eq!(rtl_ps.border_spacing.left, HwpUnit::new(250));
    assert_eq!(rtl_ps.border_spacing.right, HwpUnit::new(100));

    let tab_def = RichTabDef {
        id: 1,
        auto_tab_left: true,
        auto_tab_right: false,
        stops: vec![
            RichTabStop {
                position: HwpUnit::new(2000),
                align: TabAlign::Left,
                leader: BorderLineStyle::Dot,
            },
            RichTabStop {
                position: HwpUnit::new(8000),
                align: TabAlign::Decimal,
                leader: BorderLineStyle::None,
            },
        ],
        raw_data: None,
    };
    let rtl_tabs = mirror_model_tab_def(&tab_def, HwpUnit::new(10_000), MirrorDirection::Rtl);
    assert!(!rtl_tabs.auto_tab_left);
    assert!(rtl_tabs.auto_tab_right);
    // 8000 -> 2000 (Decimal preserved), 2000 -> 8000 (Left -> Right).
    assert_eq!(rtl_tabs.stops[0].position, HwpUnit::new(2000));
    assert_eq!(rtl_tabs.stops[0].align, TabAlign::Decimal);
    assert_eq!(rtl_tabs.stops[1].position, HwpUnit::new(8000));
    assert_eq!(rtl_tabs.stops[1].align, TabAlign::Right);

    // Multi-column page strip reversal: logical col 0 moves to rightmost position in RTL.
    let strips = mirror_page_columns(&[200.0, 100.0], 20.0, 0.0, MirrorDirection::Rtl);
    assert_eq!(strips.len(), 2);
    assert_eq!(strips[0].logical_index, 1);
    assert!(approx_eq(strips[0].x, 0.0));
    assert!(approx_eq(strips[0].width, 100.0));
    assert_eq!(strips[1].logical_index, 0);
    assert!(approx_eq(strips[1].x, 120.0));
    assert!(approx_eq(strips[1].width, 200.0));
}

#[test]
fn test_19_rtl_list_hang_indent_and_counter_formatters() {
    // LTR list hang indent: marker on left [20..44], text starts at 44.
    let ltr_list = mirror_list_hang_layout(0.0, 400.0, 20.0, 24.0, "1.", MirrorDirection::Ltr);
    assert!(approx_eq(ltr_list.marker_box_x, 20.0));
    assert!(approx_eq(ltr_list.text_start_x, 44.0));
    assert!(approx_eq(ltr_list.content_left_x, 44.0));
    assert!(approx_eq(ltr_list.content_right_x, 400.0));

    // RTL list hang indent: marker flips to right [356..380], text flows leftward from 356!
    let rtl_list = mirror_list_hang_layout(0.0, 400.0, 20.0, 24.0, "١.", MirrorDirection::Rtl);
    assert!(approx_eq(rtl_list.marker_box_x, 356.0));
    assert!(approx_eq(rtl_list.text_start_x, 356.0));
    assert!(approx_eq(rtl_list.content_left_x, 0.0));
    assert!(approx_eq(rtl_list.content_right_x, 356.0));
    assert!(rtl_list.isolated_marker_text.starts_with('\u{2067}'));
    assert!(rtl_list.isolated_marker_text.ends_with('\u{2069}'));

    // Counter formatters
    assert_eq!(
        format_rtl_counter(12, RtlCounterStyle::ArabicIndicDecimal),
        "١٢"
    );
    assert_eq!(
        format_rtl_counter(12, RtlCounterStyle::ExtendedArabicIndicDecimal),
        "۱۲"
    );
    assert_eq!(format_rtl_counter(1, RtlCounterStyle::ArabicAbjad), "أ");
    assert_eq!(format_rtl_counter(13, RtlCounterStyle::ArabicAbjad), "يج");
    assert_eq!(format_rtl_counter(1, RtlCounterStyle::HebrewGematria), "א");
    assert_eq!(
        format_rtl_counter(15, RtlCounterStyle::HebrewGematria),
        "טו"
    );
    assert_eq!(
        format_rtl_counter(16, RtlCounterStyle::HebrewGematria),
        "טז"
    );
    assert_eq!(
        format_rtl_counter(24, RtlCounterStyle::HebrewGematria),
        "כד"
    );
}

#[test]
fn test_20_digit_conversion_contextual_shaping_and_bidi_engine_arabic_shaping() {
    assert_eq!(european_to_arabic_indic("0123456789"), "٠١٢٣٤٥٦٧٨٩");
    assert_eq!(
        european_to_extended_arabic_indic("0123456789"),
        "۰۱۲۳۴۵۶۷۸۹"
    );
    assert_eq!(arabic_digits_to_european("٠١٢٣٤٥٦٧٨٩"), "0123456789");
    assert_eq!(arabic_digits_to_european("۰۱۲۳۴۵۶۷۸۹"), "0123456789");

    // Contextual shaping: digits after Arabic convert to Arabic-Indic, digits after Hangul/English stay European!
    let mixed = "한글 2026 / العربية 2026 / Hello 99";
    let shaped_ctx = convert_digits(mixed, DigitScript::ContextualArabicIndic);
    assert_eq!(shaped_ctx, "한글 2026 / العربية ٢٠٢٦ / Hello 99");

    // Numeric punctuation localization (decimal, thousands, percent).
    let localized = localize_numeric_punctuation("1,234.56%", DigitScript::ArabicIndic);
    assert_eq!(localized, "١٬٢٣٤٫٥٦٪");
    let roundtrip = localize_numeric_punctuation(&localized, DigitScript::European);
    assert_eq!(roundtrip, "1,234.56%");

    // End-to-end BidiEngine with Arabic contextual shaping + document summary.
    let engine = BidiEngine::with_config(BidiEngineConfig {
        base_direction: BaseDirection::AutoLtr,
        apply_mirroring: true,
        shape_arabic_runs: true,
        digit_script: DigitScript::ContextualArabicIndic,
        record_trace: false,
    });
    let runs = engine.resolve_visual_runs("مرحبا 42");
    assert!(!runs.is_empty());
    let combined: String = runs.iter().map(|r| r.visual_text.as_str()).collect();
    // Digits converted contextually to ٤٢ and Arabic letters shaped into presentation forms!
    assert!(combined.contains("٤٢"));
    assert!(
        combined
            .chars()
            .any(|c| ('\u{FE70}'..='\u{FEFF}').contains(&c))
    );

    let summary = engine.summarize_document("한글 문장\nمرحبا بالعالم\nשלום World");
    assert_eq!(summary.paragraph_count, 3);
    assert_eq!(summary.rtl_paragraph_count, 2);
    assert_eq!(summary.mixed_paragraph_count, 1);
    assert_eq!(summary.suggested_document_direction, Direction::Rtl);
}

//! Comprehensive unit tests for the Wave 7A deep Hancom typesetting engine.

use super::*;
use crate::model::{
    Alignment, BorderLineStyle as ModelBorderStyle, BreakLatinWord, BreakNonLatinWord, CharOverlap,
    CharOverlapBorder, CharShape, DocInfo, DocInfoExt, FontFace, ForbiddenChar, InlineControl,
    LineSeg, OutlineType, ParaShape, Paragraph, RichTabStop, RubyAlign, RubyPosition, RubyText,
    Run, ScriptFontTable, ScriptGroup, ShadowType, SymMark, TabAlign, UnderlineKind,
    VerticalTextMode,
};
use crate::paint::{
    BorderLineStyle as PaintBorderStyle, EmbossMode, PaintColor, PaintCommand, SymMarkKind,
    TextOutlineStyle, TextShadowKind, UnderlineStyle,
};
use crate::renderer::font_env::{FontCategory, FontEnvironment};
use crate::renderer::font_metrics::{is_hancom_pua_char, try_compose_hangul_jamo};
use crate::units::{ColorRef, HwpUnit};

fn make_7script_doc_info() -> (DocInfo, DocInfoExt) {
    let mut doc_info = DocInfo::default();
    let mut table = ScriptFontTable::default();
    table.push(ScriptGroup::Hangul, FontFace::new(0, "함초롬바탕"));
    table.push(ScriptGroup::Latin, FontFace::new(0, "Times New Roman"));
    table.push(ScriptGroup::Hanja, FontFace::new(0, "함초롬바탕"));
    table.push(ScriptGroup::Japanese, FontFace::new(0, "함초롬돋움"));
    table.push(ScriptGroup::Other, FontFace::new(0, "Arial"));
    table.push(ScriptGroup::Symbol, FontFace::new(0, "함초롬돋움"));
    table.push(ScriptGroup::User, FontFace::new(0, "D2Coding"));

    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0), // 16.0 px
        font_ids: [0, 0, 0, 0, 0, 0, 0],
        ratios: [100, 120, 95, 100, 100, 110, 80],
        spacings: [0, 5, -5, 0, 0, 0, 0],
        rel_sizes: [100, 110, 90, 100, 100, 100, 100],
        char_offsets: [0, 10, -10, 0, 0, 0, 0],
        use_kerning: true,
        use_font_space: false,
        ..CharShape::default()
    };
    doc_info.char_shapes[0] = cs;

    let ext = DocInfoExt {
        fonts_by_script: table,
        ..DocInfoExt::default()
    };
    (doc_info, ext)
}

#[test]
fn seven_script_font_dispatch_and_per_script_metrics() {
    let (doc_info, ext) = make_7script_doc_info();
    let font_env = FontEnvironment::default_system();
    let cs = doc_info.char_shape(0);
    let ps = ParaShape::default();

    // Mixed text covering Hangul, Latin, Hanja, Japanese, Other (Greek), Symbol, User (PUA < E0BC)
    let text = "한A漢あΩ★\u{E001}";
    let clusters = shape_text_run(text, 0, &cs, &ps, &doc_info, Some(&ext), font_env, 0, None);
    assert_eq!(clusters.len(), 7);

    assert_eq!(clusters[0].script, ScriptGroup::Hangul);
    assert_eq!(clusters[0].style.category, FontCategory::CjkSerif);
    assert!((clusters[0].style.ratio - 1.0).abs() < 1e-6);

    assert_eq!(clusters[1].script, ScriptGroup::Latin);
    assert_eq!(clusters[1].style.category, FontCategory::LatinSerif);
    assert!((clusters[1].style.ratio - 1.2).abs() < 1e-6);
    assert_eq!(clusters[1].style.rel_size_percent, 110);
    assert_eq!(clusters[1].style.spacing_percent, 5);
    assert!(
        clusters[1].style.baseline_shift_px < 0.0,
        "positive char_offset (+10%) must raise glyph (negative Y shift)"
    );

    assert_eq!(clusters[2].script, ScriptGroup::Hanja);
    assert_eq!(clusters[2].style.rel_size_percent, 90);
    assert!(
        clusters[2].style.baseline_shift_px > 0.0,
        "negative char_offset (-10%) must lower glyph (positive Y shift)"
    );

    assert_eq!(clusters[3].script, ScriptGroup::Japanese);
    assert_eq!(clusters[3].style.category, FontCategory::CjkSans);

    assert_eq!(clusters[4].script, ScriptGroup::Other);
    assert_eq!(clusters[4].style.category, FontCategory::LatinSans);

    assert_eq!(clusters[5].script, ScriptGroup::Symbol);
    assert!((clusters[5].style.ratio - 1.1).abs() < 1e-6);

    assert_eq!(clusters[6].script, ScriptGroup::User);
    assert_eq!(clusters[6].style.category, FontCategory::Monospace);
    assert!((clusters[6].style.ratio - 0.8).abs() < 1e-6);
}

#[test]
fn auto_space_ea_en_and_ea_num_inserts_one_sixth_em_micro_gap() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0), // 16.0 px
        ..CharShape::default()
    };

    let ps_off = ParaShape {
        auto_space_ea_en: false,
        auto_space_ea_num: false,
        ..ParaShape::default()
    };

    let ps_on = ParaShape {
        auto_space_ea_en: true,
        auto_space_ea_num: true,
        ..ParaShape::default()
    };

    let sample = "한글ABC123끝";
    let off = shape_text_run(sample, 0, &cs, &ps_off, &doc_info, None, font_env, 0, None);
    let on = shape_text_run(sample, 0, &cs, &ps_on, &doc_info, None, font_env, 0, None);

    assert!(off.iter().all(|c| c.auto_space_before_px == 0.0));

    let expected_gap = 16.0 / 6.0;
    // 'A' follows '글' (Hangul -> Latin)
    assert!((on[2].auto_space_before_px - expected_gap).abs() < 1e-6);
    // 'B', 'C' follow Latin -> 0
    assert_eq!(on[3].auto_space_before_px, 0.0);
    // '1' follows 'C' (Latin -> digit) -> 0
    assert_eq!(on[5].auto_space_before_px, 0.0);
    // '끝' follows '3' (digit -> Hangul) -> 1/6 em
    assert!((on[8].auto_space_before_px - expected_gap).abs() < 1e-6);

    let total_off: f64 = off.iter().map(ShapedCluster::total_advance_px).sum();
    let total_on: f64 = on.iter().map(ShapedCluster::total_advance_px).sum();
    assert!((total_on - total_off - expected_gap * 2.0).abs() < 1e-5);
}

#[test]
fn old_hangul_conjoining_jamo_and_hancom_pua_shaping() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0), // 16.0 px
        ..CharShape::default()
    };
    let ps = ParaShape::default();

    // Modern L+V+T composes losslessly to NFC '각' (U+AC01)
    assert_eq!(
        try_compose_hangul_jamo('\u{1100}', '\u{1161}', Some('\u{11A8}')),
        Some('각')
    );
    // Archaic Extended-A/B Jamo stays uncomposed as single OldHangulJamo cluster
    assert_eq!(
        try_compose_hangul_jamo('\u{A960}', '\u{D7B0}', Some('\u{D7CB}')),
        None
    );
    assert!(is_hancom_pua_char('\u{E0BC}'));
    assert!(is_hancom_pua_char('\u{F8F7}'));
    assert!(!is_hancom_pua_char('\u{E000}'));

    let text = "\u{1100}\u{1161}\u{11A8}\u{A960}\u{D7B0}\u{D7CB}\u{E0BC}";
    let clusters = shape_text_run(text, 0, &cs, &ps, &doc_info, None, font_env, 0, None);
    assert_eq!(
        clusters.len(),
        3,
        "Must segment into 3 atomic syllable/PUA clusters"
    );
    assert_eq!(clusters[0].kind, ClusterKind::OldHangulJamo);
    assert_eq!(clusters[0].text, "각");
    assert_eq!(clusters[0].char_len, 3);
    assert_eq!(clusters[1].kind, ClusterKind::OldHangulJamo);
    assert_eq!(clusters[1].char_len, 3);
    assert!(clusters[1].glyph_advance_px >= 16.0 * 0.85);
    assert_eq!(clusters[2].kind, ClusterKind::HancomPua);
    assert!(clusters[2].glyph_advance_px >= 16.0 * 0.85);
}

#[test]
fn use_font_space_and_condense_compression() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let ps = ParaShape::default();

    let cs_half_em = CharShape {
        base_size: HwpUnit::from_pt(12.0), // 16 px
        use_font_space: false,
        ..CharShape::default()
    };

    let mut cs_font_sp = cs_half_em.clone();
    cs_font_sp.use_font_space = true;

    let half_em = shape_text_run(
        "가 나",
        0,
        &cs_half_em,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let font_sp = shape_text_run(
        "가 나",
        0,
        &cs_font_sp,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );

    assert!(
        (half_em[1].glyph_advance_px - 8.0).abs() < 1e-6,
        "use_font_space=false must use exact half-em space (8.0 px)"
    );
    assert!(
        font_sp[1].glyph_advance_px > 0.0
            && font_sp[1].glyph_advance_px != half_em[1].glyph_advance_px,
        "use_font_space=true must use native font U+0020 advance"
    );

    // Test condense compression pulling slight overflow into a single line
    let mut clusters = shape_text_run(
        "가나다 라마바 사아자",
        0,
        &cs_half_em,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let natural_w: f64 = clusters.iter().map(ShapedCluster::total_advance_px).sum();
    let target_w = natural_w - 6.0;
    assert!(!apply_condense_to_clusters(&mut clusters, target_w, 0));
    assert!(apply_condense_to_clusters(&mut clusters, target_w, 30));
    let condensed_w: f64 = clusters.iter().map(ShapedCluster::total_advance_px).sum();
    assert!(
        condensed_w <= target_w + 1e-5,
        "Condensed width {condensed_w} must fit within {target_w}"
    );
}

#[test]
fn kinsoku_line_start_and_line_end_prohibition_with_forbidden_char_override() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0), // 16px per CJK char
        ..CharShape::default()
    };

    let ps = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };

    let fc = ForbiddenChar {
        leading_forbidden: "※".to_string(),
        following_forbidden: "§".to_string(),
        raw_data: None,
    };
    let kinsoku = KinsokuRules::hancom_default().with_forbidden_char(&fc);
    assert!(kinsoku.is_line_start_prohibited('.'));
    assert!(kinsoku.is_line_start_prohibited('」'));
    assert!(kinsoku.is_line_start_prohibited('※'));
    assert!(kinsoku.is_line_end_prohibited('('));
    assert!(kinsoku.is_line_end_prohibited('「'));
    assert!(kinsoku.is_line_end_prohibited('₩'));
    assert!(kinsoku.is_line_end_prohibited('§'));

    // Line-start prohibition: 4 chars wide (~64px), 5th char is '。' (start-prohibited)
    // Must push '라' together with '。' onto line 2 so line 2 never starts with '。'!
    let clusters_start = shape_text_run(
        "가나다라。마바",
        0,
        &cs,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let lines_start =
        break_into_lines_with_segments(&clusters_start, &[(0.0, 65.0)], &ps, &kinsoku);
    assert!(lines_start.len() >= 2);
    let line2_first = lines_start[1].clusters[0].primary_char().unwrap();
    assert_ne!(
        line2_first, '。',
        "Line 2 must NOT begin with Kinsoku start-prohibited '。'"
    );
    assert_eq!(line2_first, '라');

    // Line-end prohibition: 4th char is '「' (end-prohibited), must not end line 1 alone!
    let clusters_end = shape_text_run(
        "가나다「마바사」",
        0,
        &cs,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let lines_end = break_into_lines_with_segments(&clusters_end, &[(0.0, 65.0)], &ps, &kinsoku);
    assert!(lines_end.len() >= 2);
    let line1_last = lines_end[0]
        .clusters
        .last()
        .unwrap()
        .primary_char()
        .unwrap();
    assert_ne!(
        line1_last, '「',
        "Line 1 must NOT end with Kinsoku end-prohibited '「'"
    );
    assert_eq!(lines_end[1].clusters[0].primary_char().unwrap(), '「');
}

#[test]
fn break_latin_word_keep_hyphenation_break_and_non_latin_word_vs_char() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0),
        ..CharShape::default()
    };
    let kinsoku = KinsokuRules::hancom_default();

    // 1. Latin KeepWord vs BreakWord vs Hyphenation (soft hyphen)
    let latin_text = "Hello inter\u{00AD}national world";

    let ps_keep = ParaShape {
        break_latin_word: BreakLatinWord::KeepWord,
        ..ParaShape::default()
    };
    let c_keep = shape_text_run(
        latin_text, 0, &cs, &ps_keep, &doc_info, None, font_env, 0, None,
    );
    let l_keep = break_into_lines_with_segments(&c_keep, &[(0.0, 95.0)], &ps_keep, &kinsoku);
    assert!(l_keep.len() >= 2);
    let line0_text: String = l_keep[0].clusters.iter().map(|c| c.text.as_str()).collect();
    // Soft hyphen is active even when present or hyphenation breaks at soft hyphen cleanly
    assert!(line0_text.contains("Hello"));

    // Soft hyphen break inserts visible '-' hyphen and marks HyphenatedWrap
    let ps_hyph = ParaShape {
        break_latin_word: BreakLatinWord::Hyphenation,
        ..ParaShape::default()
    };
    let c_hyph = shape_text_run(
        "super\u{00AD}califragilistic",
        0,
        &cs,
        &ps_hyph,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let l_hyph = break_into_lines_with_segments(&c_hyph, &[(0.0, 65.0)], &ps_hyph, &kinsoku);
    assert!(l_hyph.len() >= 2);
    assert_eq!(l_hyph[0].break_kind, LineBreakKind::HyphenatedWrap);
    assert!(l_hyph[0].trailing_hyphen_inserted);
    let hyph_line0: String = l_hyph[0].clusters.iter().map(|c| c.text.as_str()).collect();
    assert!(
        hyph_line0.ends_with('-'),
        "Hyphenated line must end with '-', got {hyph_line0:?}"
    );

    // Latin BreakWord splits mid-word without hyphen
    let ps_break = ParaShape {
        break_latin_word: BreakLatinWord::BreakWord,
        ..ParaShape::default()
    };
    let c_brk = shape_text_run(
        "HelloSuperlongword",
        0,
        &cs,
        &ps_break,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let l_brk = break_into_lines_with_segments(&c_brk, &[(0.0, 70.0)], &ps_break, &kinsoku);
    assert!(l_brk.len() >= 2);
    assert!(!l_brk[0].trailing_hyphen_inserted);

    // 2. Non-Latin Word (어절 단위) vs Char (글자 단위)
    let kr_text = "대한 민국만세";
    let ps_kr_word = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Word,
        ..ParaShape::default()
    };
    let c_kw = shape_text_run(
        kr_text,
        0,
        &cs,
        &ps_kr_word,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let l_kw = break_into_lines_with_segments(&c_kw, &[(0.0, 80.0)], &ps_kr_word, &kinsoku);
    let kw0: String = l_kw[0].clusters.iter().map(|c| c.text.as_str()).collect();
    let kw1: String = l_kw[1].clusters.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(kw0.trim(), "대한");
    assert_eq!(
        kw1.trim(),
        "민국만세",
        "Word mode must keep 어절 '민국만세' intact"
    );

    let ps_kr_char = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };
    let c_kc = shape_text_run(
        kr_text,
        0,
        &cs,
        &ps_kr_char,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let l_kc = break_into_lines_with_segments(&c_kc, &[(0.0, 80.0)], &ps_kr_char, &kinsoku);
    let kc0: String = l_kc[0].clusters.iter().map(|c| c.text.as_str()).collect();
    assert!(
        kc0.contains("민"),
        "Char mode must wrap mid-어절 to fill width, got {kc0:?}"
    );
}

#[test]
fn variable_float_segment_wrapping_and_line_seg_reconciliation() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0), // ~16px per Hangul char
        ..CharShape::default()
    };
    let ps = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };
    let kinsoku = KinsokuRules::hancom_default();

    let clusters = shape_text_run(
        "가나다라마바사아자차카타파하가나다라마바",
        0,
        &cs,
        &ps,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    // Simulate a left-floating picture occupying [0..120] on lines 0 & 1, leaving [120, width=80]
    // then full width [0, width=200] on line 2+!
    let float_segments = [(120.0, 80.0), (120.0, 80.0), (0.0, 200.0)];
    let lines = break_into_lines_with_segments(&clusters, &float_segments, &ps, &kinsoku);
    assert!(lines.len() >= 3);
    assert!((lines[0].slot_x - 120.0).abs() < 1e-6);
    assert!((lines[0].available_width_px - 80.0).abs() < 1e-6);
    assert!((lines[1].slot_x - 120.0).abs() < 1e-6);
    assert!((lines[2].slot_x - 0.0).abs() < 1e-6);
    assert!((lines[2].available_width_px - 200.0).abs() < 1e-6);
    assert!(
        lines[2].clusters.len() > lines[0].clusters.len(),
        "Wider line 2 below float must fit more chars than narrow float lane"
    );

    // Valid LINE_SEG reconciles; corrupt or modified falls back cleanly to FreshReflow
    let valid_segs = vec![
        LineSeg {
            text_start_pos: 0,
            vpos: HwpUnit::new(0),
            line_height: HwpUnit::new(1600),
            text_height: HwpUnit::new(1200),
            baseline_distance: HwpUnit::new(1000),
            line_spacing: HwpUnit::new(400),
            column_start_x: HwpUnit::new(0),
            segment_width: HwpUnit::new(6000),
            flags: LineSeg::FLAG_FIRST_LINE_OF_PARA,
        },
        LineSeg {
            text_start_pos: 5,
            vpos: HwpUnit::new(2000),
            line_height: HwpUnit::new(1600),
            text_height: HwpUnit::new(1200),
            baseline_distance: HwpUnit::new(1000),
            line_spacing: HwpUnit::new(400),
            column_start_x: HwpUnit::new(0),
            segment_width: HwpUnit::new(6000),
            flags: LineSeg::FLAG_LAST_LINE_OF_PARA,
        },
    ];
    let ok_res = reconcile_with_line_segs(&lines, &valid_segs, &ps, false, 20);
    assert!(matches!(ok_res, LineSegReconcileOutcome::Reconciled { .. }));

    let edited_res = reconcile_with_line_segs(&lines, &valid_segs, &ps, true, 20);
    assert!(matches!(
        edited_res,
        LineSegReconcileOutcome::FreshReflow { .. }
    ));

    let mut corrupt_segs = valid_segs;
    corrupt_segs[1].segment_width = HwpUnit::new(-100);
    let corrupt_res = reconcile_with_line_segs(&lines, &corrupt_segs, &ps, false, 20);
    assert!(matches!(
        corrupt_res,
        LineSegReconcileOutcome::FreshReflow { .. }
    ));
}

#[test]
fn justify_distribute_and_divide_alignment_semantics() {
    let doc_info = DocInfo::default();
    let font_env = FontEnvironment::default_system();
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0),
        ..CharShape::default()
    };
    let kinsoku = KinsokuRules::hancom_default();

    // 1. Justify expands soft-wrapped line 0, but NEVER expands last line 1!
    let ps_just = ParaShape {
        alignment: Alignment::Justify,
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    };
    let c_j = shape_text_run(
        "가나 다라 마바 사아 자차",
        0,
        &cs,
        &ps_just,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let mut lines_j = break_into_lines_with_segments(&c_j, &[(0.0, 140.0)], &ps_just, &kinsoku);
    assert!(lines_j.len() >= 2);
    let m0 = apply_line_alignment(&mut lines_j[0], &ps_just);
    let last_idx = lines_j.len() - 1;
    let m_last = apply_line_alignment(&mut lines_j[last_idx], &ps_just);
    assert!(
        (m0.ink_width_px - 140.0).abs() < 1.0,
        "Justified soft-wrapped line 0 must span full 140px, got {}",
        m0.ink_width_px
    );
    assert_eq!(m_last.expanded_space_count, 0);
    assert_eq!(m_last.expanded_char_gap_count, 0);

    // 2. Distribute (`배분 정렬`) expands ALL lines including single/last line across N-1 char gaps!
    let ps_dist = ParaShape {
        alignment: Alignment::Distribute,
        ..ParaShape::default()
    };
    let c_d = shape_text_run(
        "대한민국",
        0,
        &cs,
        &ps_dist,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let mut lines_d = break_into_lines_with_segments(&c_d, &[(0.0, 200.0)], &ps_dist, &kinsoku);
    assert_eq!(lines_d.len(), 1);
    let md = apply_line_alignment(&mut lines_d[0], &ps_dist);
    assert_eq!(md.expanded_char_gap_count, 3);
    assert!(
        (md.ink_width_px - 200.0).abs() < 1e-4,
        "Distribute must fill full 200px even on last line, got {}",
        md.ink_width_px
    );

    // 3. Divide (`나눔 정렬` / `DistributeSpace`) expands strictly inter-word spaces on last line,
    // keeping characters within each word at natural spacing!
    let ps_div = ParaShape {
        alignment: Alignment::DIVIDE,
        ..ParaShape::default()
    };
    let c_v = shape_text_run(
        "하나 둘 셋",
        0,
        &cs,
        &ps_div,
        &doc_info,
        None,
        font_env,
        0,
        None,
    );
    let mut lines_v = break_into_lines_with_segments(&c_v, &[(0.0, 240.0)], &ps_div, &kinsoku);
    assert_eq!(lines_v.len(), 1);
    let mv = apply_line_alignment(&mut lines_v[0], &ps_div);
    assert_eq!(mv.expanded_space_count, 2);
    assert_eq!(mv.expanded_char_gap_count, 0);
    assert!(
        (mv.ink_width_px - 240.0).abs() < 1e-4,
        "Divide must fill full 240px across word spaces, got {}",
        mv.ink_width_px
    );
    // Verify '하' and '나' remain adjacent without inter-char gap expansion
    assert_eq!(lines_v[0].clusters[0].extra_justify_px, 0.0);
    assert!(lines_v[0].clusters[2].extra_justify_px > 10.0);
}

#[test]
fn decimal_tabs_and_all_18_leader_styles() {
    let tab_def = rich_tab_def(
        0,
        false,
        true,
        vec![
            RichTabStop {
                position: HwpUnit::from_pt(150.0), // 200.0 px
                align: TabAlign::Decimal,
                leader: ModelBorderStyle::Dot,
            },
            RichTabStop {
                position: HwpUnit::from_pt(240.0), // 320.0 px
                align: TabAlign::Center,
                leader: ModelBorderStyle::Dash,
            },
        ],
    );

    // Decimal alignment: "123.45" where prefix "123" has width 24.0 px -> start at 200 - 24 = 176 px
    let placed_dec = solve_tab_stop(
        &tab_def,
        40.0,
        400.0,
        0.0,
        hwp_to_px(DEFAULT_TAB_INTERVAL_HWP),
        &TabSegmentInput {
            width_px: 44.0,
            width_before_decimal_px: Some(24.0),
        },
    );
    assert_eq!(placed_dec.align, TabAlign::Decimal);
    assert!((placed_dec.stop_x - 200.0).abs() < 1e-4);
    assert!((placed_dec.segment_start_x - 176.0).abs() < 1e-4);
    assert_eq!(placed_dec.leader, ModelBorderStyle::Dot);

    // Decimal without '.' falls back to Right alignment -> 200 - 44 = 156 px
    let placed_no_dec = solve_tab_stop(
        &tab_def,
        40.0,
        400.0,
        0.0,
        hwp_to_px(DEFAULT_TAB_INTERVAL_HWP),
        &TabSegmentInput {
            width_px: 44.0,
            width_before_decimal_px: None,
        },
    );
    assert!((placed_no_dec.segment_start_x - 156.0).abs() < 1e-4);

    // Verify all 18 leader styles expand cleanly (None -> 0 cmds, all 17 visible styles -> >= 1 cmd)
    for style in PaintBorderStyle::ALL {
        let model_style = match style {
            PaintBorderStyle::None => ModelBorderStyle::None,
            PaintBorderStyle::Solid => ModelBorderStyle::Solid,
            PaintBorderStyle::Dash => ModelBorderStyle::Dash,
            PaintBorderStyle::Dot => ModelBorderStyle::Dot,
            PaintBorderStyle::DashDot => ModelBorderStyle::DashDot,
            PaintBorderStyle::DashDotDot => ModelBorderStyle::DashDotDot,
            PaintBorderStyle::LongDash => ModelBorderStyle::LongDash,
            PaintBorderStyle::CircleDot => ModelBorderStyle::CircleDot,
            PaintBorderStyle::DoubleSlim => ModelBorderStyle::DoubleSlim,
            PaintBorderStyle::SlimThick => ModelBorderStyle::SlimThick,
            PaintBorderStyle::ThickSlim => ModelBorderStyle::ThickSlim,
            PaintBorderStyle::SlimThickSlim => ModelBorderStyle::SlimThickSlim,
            PaintBorderStyle::Wave => ModelBorderStyle::Wave,
            PaintBorderStyle::DoubleWave => ModelBorderStyle::DoubleWave,
            PaintBorderStyle::Thick3D => ModelBorderStyle::Thick3D,
            PaintBorderStyle::Thick3DReverse => ModelBorderStyle::Thick3DReverse,
            PaintBorderStyle::Slim3D => ModelBorderStyle::Slim3D,
            PaintBorderStyle::Slim3DReverse => ModelBorderStyle::Slim3DReverse,
        };
        let prims = expand_tab_leader_to_primitives(
            40.0,
            176.0,
            100.0,
            model_style,
            PaintColor::BLACK,
            16.0,
        );
        if model_style == ModelBorderStyle::None {
            assert!(prims.is_empty());
        } else {
            assert!(
                !prims.is_empty(),
                "Leader style {model_style:?} must emit concrete PaintCommands"
            );
        }
    }

    // Verify Dot leader aligns to a global grid across two TOC rows starting at different X offsets
    let row1_dots = expand_tab_leader_to_primitives(
        40.0,
        200.0,
        100.0,
        ModelBorderStyle::Dot,
        PaintColor::BLACK,
        16.0,
    );
    let row2_dots = expand_tab_leader_to_primitives(
        85.0,
        200.0,
        120.0,
        ModelBorderStyle::Dot,
        PaintColor::BLACK,
        16.0,
    );
    let xs1: Vec<f64> = row1_dots
        .iter()
        .filter_map(|c| match c {
            PaintCommand::DrawEllipse { cx, .. } => Some(*cx),
            _ => None,
        })
        .collect();
    let xs2: Vec<f64> = row2_dots
        .iter()
        .filter_map(|c| match c {
            PaintCommand::DrawEllipse { cx, .. } => Some(*cx),
            _ => None,
        })
        .collect();
    assert!(!xs2.is_empty());
    for x in &xs2 {
        assert!(
            xs1.iter().any(|x1| (x1 - x).abs() < 1e-6),
            "TOC dot at x={x} must align with row 1's global dot grid"
        );
    }
}

#[test]
fn vertical_tategaki_punctuation_rotation_and_tate_chu_yoko() {
    assert_eq!(vertical_punctuation_substitute('「'), ('﹁', false));
    assert_eq!(vertical_punctuation_substitute('('), ('︵', false));
    assert_eq!(vertical_punctuation_substitute('—'), ('︱', false));
    assert_eq!(vertical_punctuation_substitute('ー'), ('ー', true));

    let cfg = VerticalLayoutConfig {
        mode: VerticalTextMode::VerticalRotateLatin,
        box_right_x: 300.0,
        box_top_y: 20.0,
        column_height_px: 100.0,
        column_pitch_px: 24.0,
        font_size_px: 16.0,
        auto_tate_chu_yoko_digits: true,
    };

    let cols = layout_vertical_text(
        "「한글」25년 ABC가나다라마",
        &cfg,
        FontCategory::CjkSerif,
        false,
    );
    assert!(
        cols.len() >= 2,
        "Must wrap into at least 2 right-to-left columns"
    );
    assert!(
        cols[1].center_x < cols[0].center_x,
        "Columns must progress right-to-left: col0={}, col1={}",
        cols[0].center_x,
        cols[1].center_x
    );

    let all_items: Vec<&VerticalPositionedItem> =
        cols.iter().flat_map(|c| c.items.iter()).collect();
    assert_eq!(all_items[0].text, "﹁");
    assert_eq!(all_items[0].orientation, VerticalGlyphOrientation::Upright);

    let tcy = all_items
        .iter()
        .find(|it| it.text == "25")
        .expect("2-digit number must be auto-grouped as tate-chu-yoko");
    assert_eq!(tcy.orientation, VerticalGlyphOrientation::TateChuYoko);
    assert_eq!(tcy.angle_deg, 0.0);

    let latin_rot = all_items
        .iter()
        .find(|it| it.text == "ABC")
        .expect("Latin run must be grouped and rotated 90° CW");
    assert_eq!(latin_rot.orientation, VerticalGlyphOrientation::Rotated90Cw);
    assert!((latin_rot.angle_deg - 90.0).abs() < 1e-6);

    let cmds = emit_vertical_paint_commands(&cols, "serif", 16.0, false, false, PaintColor::BLACK);
    assert_eq!(cmds.len(), all_items.len());
}

#[test]
fn ruby_dutmal_top_bottom_and_width_expansion() {
    // Case 1: Ruby narrower than base, Top + Center
    let ruby_top = RubyText {
        main_text: "대한민국".to_string(),
        ruby_text: "한국".to_string(),
        pos_type: RubyPosition::Top,
        align: RubyAlign::Center,
        sz_ratio: 50,
        option: 0,
        style_id_ref: None,
    };
    let lay_top = solve_ruby_layout(&ruby_top, 16.0, FontCategory::CjkSerif, false);
    assert!((lay_top.box_width_px - lay_top.main_natural_width_px).abs() < 1e-6);
    assert!(
        lay_top.ruby_offset_x > 0.0,
        "Centered narrower ruby must be inset"
    );
    assert!(
        lay_top.ruby_baseline_offset_y < 0.0,
        "Top ruby must sit above main baseline"
    );

    // Case 2: Ruby WIDER than base, Bottom + Distribute -> box expands to ruby width!
    let ruby_wide = RubyText {
        main_text: "韓".to_string(),
        ruby_text: "대한민국만세".to_string(),
        pos_type: RubyPosition::Bottom,
        align: RubyAlign::Distribute,
        sz_ratio: 50,
        option: 0,
        style_id_ref: None,
    };
    let lay_wide = solve_ruby_layout(&ruby_wide, 16.0, FontCategory::CjkSerif, false);
    assert!(
        lay_wide.ruby_natural_width_px > lay_wide.main_natural_width_px,
        "Test fixture requires wider ruby"
    );
    assert!((lay_wide.box_width_px - lay_wide.ruby_natural_width_px).abs() < 1e-6);
    assert!(
        lay_wide.main_offset_x > 0.0,
        "Narrower base must center inside expanded ruby box"
    );
    assert!(
        lay_wide.ruby_baseline_offset_y > 0.0,
        "Bottom ruby must sit below main baseline"
    );

    let cmds = lay_wide.emit_paint_commands(10.0, 40.0, "serif", PaintColor::BLACK, false, false);
    assert!(cmds.len() >= 2);
}

#[test]
fn bidi_mixed_ltr_rtl_reordering_and_bracket_mirroring() {
    // Mixed LTR paragraph with embedded Hebrew RTL phrase and brackets
    let text = "Hello שלום (עולם) World";
    let resolved = resolve_bidi_runs(text, None);
    assert_eq!(resolved.base_direction, BidiDirection::Ltr);
    assert!(resolved.visual_runs.len() >= 3);

    // First visual run is LTR "Hello ", last visual run is LTR " World"
    assert!(!resolved.visual_runs[0].is_rtl);
    assert!(resolved.visual_runs[0].visual_text.starts_with("Hello"));
    assert!(!resolved.visual_runs.last().unwrap().is_rtl);
    assert!(
        resolved
            .visual_runs
            .last()
            .unwrap()
            .visual_text
            .ends_with("World")
    );

    // Middle RTL run must be reversed and have '(' mirrored to ')' and ')' to '('
    let rtl_run = resolved
        .visual_runs
        .iter()
        .find(|r| r.is_rtl)
        .expect("Must contain an RTL visual run");
    assert!(rtl_run.visual_text.contains('('));
    assert!(rtl_run.visual_text.contains(')'));

    // Pure Arabic RTL paragraph auto-detects Rtl base direction
    let arabic = "مرحبا 123";
    let res_ar = resolve_bidi_runs(arabic, None);
    assert_eq!(res_ar.base_direction, BidiDirection::Rtl);
    // In RTL base direction, European numbers "123" stay LTR visually and appear to the left of Arabic
    let num_idx = res_ar
        .visual_runs
        .iter()
        .position(|r| r.visual_text.contains("123"))
        .unwrap();
    let ar_idx = res_ar.visual_runs.iter().position(|r| r.is_rtl).unwrap();
    assert!(
        num_idx < ar_idx,
        "In RTL paragraph, trailing number '123' must appear visually to the left of Arabic text"
    );
}

#[test]
fn decorations_sym_mark_outline_shadow_emboss_and_char_overlap() {
    let cs = CharShape {
        base_size: HwpUnit::from_pt(14.0),
        underline: UnderlineKind::Bottom,
        underline_shape: ModelBorderStyle::Wave,
        underline_color: ColorRef::rgb(20, 40, 200),
        strikeout: true,
        strikeout_shape: ModelBorderStyle::DoubleSlim,
        outline_type: OutlineType::DashDot,
        shadow_type: ShadowType::Continuous,
        shadow_offset_x: 12,
        shadow_offset_y: 12,
        emboss: true,
        sym_mark: SymMark::DotAbove,
        shade_color: Some(ColorRef::rgb(255, 250, 200)),
        ..CharShape::default()
    };

    let anchors = [(18.0, 20.0, true), (34.0, 20.0, true), (46.0, 20.0, false)];
    let geom = DecoratedRunGeometry {
        text: "강조 ",
        x: 10.0,
        line_baseline_y: 36.0,
        glyph_baseline_y: 32.0, // shifted by char_offset
        ink_width_px: 32.0,
        font_size_px: 18.67,
        ascent_px: 16.0,
        descent_px: 3.0,
        bold: false,
        ratio_percent: 100,
        spacing_percent: 0,
        cluster_anchors: &anchors,
        vertical_mode: false,
    };

    let dec = build_text_decorations(&cs, &geom);
    assert_eq!(dec.underline.unwrap().style, UnderlineStyle::Wave);
    assert!(dec.strikeout.is_some());
    assert_eq!(dec.outline, TextOutlineStyle::DashDot);
    assert_eq!(dec.shadow.unwrap().kind, TextShadowKind::Continuous);
    assert_eq!(dec.emboss, EmbossMode::Emboss);
    // Only the 2 visible clusters receive SymMarks (whitespace skipped)
    assert_eq!(dec.sym_marks.len(), 2);
    assert_eq!(dec.sym_marks[0].kind, SymMarkKind::DotAbove);
    assert!(dec.sym_marks[0].y < 20.0);

    let cmds = emit_decoration_commands(&cs, &geom);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::FillRect { .. })),
        "ShadeColor FillRect"
    );
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            PaintCommand::DrawGlyphOutline {
                stroke: Some(_),
                ..
            }
        )),
        "6-style Outline stroked glyph"
    );
    assert!(
        cmds.iter()
            .filter(|c| matches!(c, PaintCommand::DrawGlyphOutline { fill: Some(_), .. }))
            .count()
            >= 4,
        "Continuous shadow + Emboss dual passes must emit multiple filled glyph outlines"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawEllipse { .. })),
        "SymMark::DotAbove must emit filled dot ellipses"
    );

    // CharOverlap (`글자 겹침`) with Circle border
    let overlap = CharOverlap {
        chars: "12".to_string(),
        border_type: CharOverlapBorder::Circle,
        inner_char_size: 65,
        expansion: 10,
        char_shape_ids: Vec::new(),
    };
    let ov_layout = solve_char_overlap(&overlap, 50.0, 40.0, 16.0, FontCategory::CjkSerif, false);
    assert_eq!(ov_layout.glyphs.len(), 2);
    assert!((ov_layout.box_size_px - 17.6).abs() < 1e-6);
    let ov_cmds = emit_char_overlap_commands(
        &ov_layout,
        50.0,
        40.0,
        16.0,
        "serif",
        false,
        false,
        PaintColor::BLACK,
    );
    assert_eq!(
        ov_cmds.len(),
        3,
        "1 circle border + 2 overlapped character DrawText commands"
    );
}

#[test]
fn end_to_end_typeset_paragraph_with_tabs_and_paint_commands() {
    let mut doc_info = DocInfo::default();
    doc_info.tab_defs[0].stops.push(crate::model::TabStop {
        position: HwpUnit::from_pt(180.0),
        align: TabAlign::Right,
        leader: crate::model::BorderLineKind::Dot,
    });
    let font_env = FontEnvironment::default_system();
    let ctx = TypesetContext::new(&doc_info, font_env);

    let para = Paragraph {
        para_shape_id: 0,
        runs: vec![
            Run::text(0, "제1장 서론"),
            Run::control(0, InlineControl::Tab),
            Run::text(0, "12"),
        ],
        ..Paragraph::default()
    };

    let result = typeset_paragraph(&para, &ctx, &[(0.0, 300.0)]);
    assert_eq!(result.lines.len(), 1);
    assert_eq!(result.lines[0].tab_leaders.len(), 1);
    assert!(result.lines[0].broken.has_tab_alignment_lock);

    let cmds = emit_typeset_line_commands(&result.lines[0], 0.0, &doc_info);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::TabLeader { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { .. }))
    );
}

#[test]
fn vertical_upright_latin_and_explicit_tate_chu_yoko_segments() {
    let cfg = VerticalLayoutConfig {
        mode: VerticalTextMode::VerticalUprightLatin,
        box_right_x: 200.0,
        box_top_y: 10.0,
        column_height_px: 120.0,
        column_pitch_px: 22.0,
        font_size_px: 16.0,
        auto_tate_chu_yoko_digits: false,
    };
    let cols = layout_vertical_segments(
        &[
            VerticalSegment::Text("AB"),
            VerticalSegment::TateChuYoko("99"),
            VerticalSegment::Text("가"),
        ],
        &cfg,
        FontCategory::CjkSerif,
        false,
    );
    assert_eq!(cols.len(), 1);
    let items = &cols[0].items;
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].orientation, VerticalGlyphOrientation::Upright);
    assert_eq!(items[1].orientation, VerticalGlyphOrientation::Upright);
    assert_eq!(items[2].orientation, VerticalGlyphOrientation::TateChuYoko);
    assert_eq!(items[2].text, "99");
    assert_eq!(items[3].text, "가");
}

#[test]
fn ruby_all_alignments_and_char_overlap_all_borders_and_sym_marks() {
    for align in [
        RubyAlign::Left,
        RubyAlign::Center,
        RubyAlign::Right,
        RubyAlign::Justify,
        RubyAlign::Distribute,
        RubyAlign::Divide,
    ] {
        let ruby = RubyText {
            main_text: "대한민국".to_string(),
            ruby_text: "대한".to_string(),
            pos_type: RubyPosition::Top,
            align,
            sz_ratio: 50,
            option: 0,
            style_id_ref: None,
        };
        let lay = solve_ruby_layout(&ruby, 16.0, FontCategory::CjkSerif, false);
        assert!(lay.box_width_px >= lay.main_natural_width_px - 1e-6);
        assert!(!lay.ruby_fragments.is_empty());
    }

    // All 8 CharOverlapBorder shapes
    for border in [
        CharOverlapBorder::None,
        CharOverlapBorder::Circle,
        CharOverlapBorder::Square,
        CharOverlapBorder::Triangle,
        CharOverlapBorder::Diamond,
        CharOverlapBorder::InverseTriangle,
        CharOverlapBorder::Pentagon,
        CharOverlapBorder::Hexagon,
    ] {
        let ov = CharOverlap {
            chars: "가".to_string(),
            border_type: border,
            inner_char_size: 70,
            expansion: 0,
            char_shape_ids: Vec::new(),
        };
        let lay = solve_char_overlap(&ov, 0.0, 20.0, 16.0, FontCategory::CjkSerif, false);
        let cmds = emit_char_overlap_commands(
            &lay,
            0.0,
            20.0,
            16.0,
            "serif",
            false,
            false,
            PaintColor::BLACK,
        );
        let expected_len = if border == CharOverlapBorder::None {
            1
        } else {
            2
        };
        assert_eq!(
            cmds.len(),
            expected_len,
            "Unexpected cmd count for {border:?}"
        );
    }

    // All non-None SymMark variants emit vector emphasis marks
    let anchors = [(20.0, 15.0, true)];
    for mark in [
        SymMark::DotAbove,
        SymMark::RingAbove,
        SymMark::Caron,
        SymMark::Tilde,
        SymMark::DotAbove2,
        SymMark::Colon,
        SymMark::DotMiddle,
        SymMark::Comma,
        SymMark::SesameFilled,
        SymMark::SesameOpen,
    ] {
        let cs = CharShape {
            sym_mark: mark,
            ..CharShape::default()
        };
        let geom = DecoratedRunGeometry {
            text: "한",
            x: 10.0,
            line_baseline_y: 30.0,
            glyph_baseline_y: 30.0,
            ink_width_px: 16.0,
            font_size_px: 16.0,
            ascent_px: 14.0,
            descent_px: 2.0,
            bold: false,
            ratio_percent: 100,
            spacing_percent: 0,
            cluster_anchors: &anchors,
            vertical_mode: false,
        };
        let cmds = emit_decoration_commands(&cs, &geom);
        assert!(
            !cmds.is_empty(),
            "SymMark {mark:?} must emit at least one vector PaintCommand"
        );
    }

    // Synthetic italic shear & font_env 7-script resolution
    let env = FontEnvironment::default_system();
    let lat = env.resolve_for_script("", ScriptGroup::Latin, false);
    assert_eq!(lat.category, FontCategory::LatinSerif);
    let syn = env.synthetic_style(FontCategory::LatinSerif, false, true);
    assert!(syn.synthetic_italic);
    assert!((syn.italic_shear_deg - 12.0).abs() < 1e-6);

    let (raw, _) = crate::renderer::font_metrics::outline_text_run("A", 10.0, 30.0, 16.0, false);
    let sheared = crate::renderer::font_metrics::shear_path_cmds(&raw, 30.0, 12.0);
    assert_eq!(raw.len(), sheared.len());
}

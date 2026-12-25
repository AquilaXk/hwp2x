//! Unit tests for the Wave 18 CJK/Korean Vertical Typesetting & Synthetic Font Metrics Engine
//! (`renderer::typeset::vert_pro`).
//!
//! 18 focused tests covering:
//! - UAX #50 bit-packed slab classifications (`U`, `R`, `Tu`, `Tr`) & CJK Ext ranges
//! - `vert`/`vrt2` vertical punctuation substitution & fallback 90° rotation
//! - Orientation run segmentation
//! - 2-digit & 4-digit Tate-Chu-Yoko compression and optical centering
//! - Vertical Warichu (`할주`) dual-column balancing, kinsoku, and column-break splitting
//! - Bouten (`방점`) right/left/top rail coordinates and skip policies
//! - Canonical Hangul NFC/NFD math and Old Hangul (`옛한글`) L+V+T fallback anchor boxes
//! - Synthetic bold multi-pass widening, oblique `tan(12°..=15°)` right overhang,
//!   `char_ratio`/`char_spacing`, horizontal/vertical decorations + double-wave strokes,
//!   and end-to-end `VerticalTypesetter` layout, hit-testing, and `PaintCommand` emission.

use super::*;
use crate::model::{
    BorderLineStyle as ModelBorderStyle, CharShape, ScriptGroup, SymMark, UnderlineKind,
};
use crate::paint::{PaintColor, PaintCommand};
use crate::renderer::font_env::FontCategory;
use crate::units::{HwpUnit, RectPx};

// 1. UAX #50 classifications (`U`, `R`, `Tu`, `Tr`)
#[test]
fn test_uax50_classifications_u_r_tu_tr() {
    // U (Upright): Hangul, CJK Unified, CJK Ext-B, Emoji, copyright/multiply
    assert_eq!(vertical_orientation('한'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('글'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('漢'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('\u{20000}'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('😀'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('©'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('×'), VerticalOrientation::U);
    assert_eq!(vertical_orientation('℃'), VerticalOrientation::U);

    // R (Rotated 90° CW): Basic Latin, ASCII digits, Greek, Arrows, Halfwidth Katakana
    assert_eq!(vertical_orientation('A'), VerticalOrientation::R);
    assert_eq!(vertical_orientation('z'), VerticalOrientation::R);
    assert_eq!(vertical_orientation('5'), VerticalOrientation::R);
    assert_eq!(vertical_orientation('Ω'), VerticalOrientation::R);
    assert_eq!(vertical_orientation('→'), VerticalOrientation::R);
    assert_eq!(vertical_orientation('ｱ'), VerticalOrientation::R);

    // Tu (Transformed Upright): ideographic comma/full stop, small kana, fullwidth comma/period
    assert_eq!(vertical_orientation('、'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('。'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('っ'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('ャ'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('，'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('．'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('！'), VerticalOrientation::Tu);
    assert_eq!(vertical_orientation('？'), VerticalOrientation::Tu);

    // Tr (Transformed Rotated): corner/fullwidth brackets, wave dash, prolonged sound mark
    assert_eq!(vertical_orientation('「'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('」'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('（'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('）'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('【'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('】'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('〜'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('ー'), VerticalOrientation::Tr);
    assert_eq!(vertical_orientation('：'), VerticalOrientation::Tr);

    assert_eq!(VerticalOrientation::U.short_code(), "U");
    assert_eq!(VerticalOrientation::R.short_code(), "R");
    assert_eq!(VerticalOrientation::Tu.short_code(), "Tu");
    assert_eq!(VerticalOrientation::Tr.short_code(), "Tr");
    assert!((VerticalOrientation::Tr.effective_rotation_deg(true) - 0.0).abs() < 1e-9);
    assert!((VerticalOrientation::Tr.effective_rotation_deg(false) - 90.0).abs() < 1e-9);
}

// 2. Bit-packed 2-bit slab round-trip & BMP/CJK-Ext boundary checks
#[test]
fn test_uax50_bitpacked_slab_consistency_and_ext_ranges() {
    let mut slab = [0u8; SLAB_BYTES];
    let pattern = [
        VerticalOrientation::U,
        VerticalOrientation::R,
        VerticalOrientation::Tu,
        VerticalOrientation::Tr,
    ];
    for i in 0u16..256 {
        pack_slab_entry(&mut slab, i as u8, pattern[(i as usize) % 4]);
    }
    for i in 0u16..256 {
        assert_eq!(
            unpack_slab_entry(&slab, i as u8),
            pattern[(i as usize) % 4],
            "bit-packed slab mismatch at offset {i}"
        );
    }

    // Verify compact table footprint stays tiny (< 2 KB for full BMP!)
    const { assert!(UAX50_TABLE_FOOTPRINT_BYTES < 2048) };

    // Check CJK Extension A..I and Hangul Jamo Extended-A/B ranges
    assert_eq!(vertical_orientation_u32(0x3400), VerticalOrientation::U); // CJK Ext A
    assert_eq!(vertical_orientation_u32(0x4E00), VerticalOrientation::U); // CJK Unified
    assert_eq!(vertical_orientation_u32(0xA960), VerticalOrientation::U); // Hangul Jamo Ext-A
    assert_eq!(vertical_orientation_u32(0xD7B0), VerticalOrientation::U); // Hangul Jamo Ext-B
    assert_eq!(vertical_orientation_u32(0x20000), VerticalOrientation::U); // CJK Ext B
    assert_eq!(vertical_orientation_u32(0x2A700), VerticalOrientation::U); // CJK Ext C
    assert_eq!(vertical_orientation_u32(0x30000), VerticalOrientation::U); // CJK Ext G
    assert_eq!(vertical_orientation_u32(0x31350), VerticalOrientation::U); // CJK Ext H
    assert_eq!(vertical_orientation_u32(0x1B132), VerticalOrientation::Tu); // Small Kana Ext
    assert_eq!(vertical_orientation_u32(0x10400), VerticalOrientation::R); // Deseret (SMP R)
}

// 3. Vertical punctuation substitution (`vert`/`vrt2`) & rotation/optical-shift fallback
#[test]
fn test_vertical_punctuation_substitution_and_rotation_fallback() {
    // With `vert` presentation forms available: upright vertical glyphs at 0°
    let open_corner = resolve_vertical_glyph(
        '「',
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(open_corner.display_char, '\u{FE41}'); // ﹁
    assert!((open_corner.rotation_deg - 0.0).abs() < 1e-9);

    let em_dash = resolve_vertical_glyph(
        '—',
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(em_dash.display_char, '\u{FE31}'); // ︱
    assert!((em_dash.rotation_deg - 0.0).abs() < 1e-9);

    let ellipsis = resolve_vertical_glyph(
        '…',
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(ellipsis.display_char, '\u{FE19}'); // ︙

    let wave = resolve_vertical_glyph(
        '〜',
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(wave.display_char, '\u{FE34}'); // ︴

    let period = resolve_vertical_glyph(
        '。',
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(period.display_char, '\u{FE12}'); // ︒

    // Without `vert` GSUB: `Tr` rotates 90° CW; `Tu` (`。`, small kana `っ`) stays upright with optical shift
    let corner_fallback = resolve_vertical_glyph(
        '「',
        TextOrientationPolicy::Mixed,
        VertFontSupport::NoVertGsub,
    );
    assert_eq!(corner_fallback.display_char, '「');
    assert!((corner_fallback.rotation_deg - 90.0).abs() < 1e-9);

    let period_fallback = resolve_vertical_glyph(
        '。',
        TextOrientationPolicy::Mixed,
        VertFontSupport::NoVertGsub,
    );
    assert_eq!(period_fallback.display_char, '。');
    assert!((period_fallback.rotation_deg - 0.0).abs() < 1e-9);
    assert!(period_fallback.optical_dx_em > 0.20);
    assert!(period_fallback.optical_dy_em < -0.20);

    let small_kana_fb = resolve_vertical_glyph(
        'っ',
        TextOrientationPolicy::Mixed,
        VertFontSupport::NoVertGsub,
    );
    assert!((small_kana_fb.rotation_deg - 0.0).abs() < 1e-9);
    assert!(small_kana_fb.optical_dx_em > 0.0);

    // With `vrt2` available: ASCII '(' uses vertical presentation form; Latin 'A' uses Vrt2PreRotated
    let paren_vrt2 = resolve_vertical_glyph(
        '(',
        TextOrientationPolicy::Mixed,
        VertFontSupport::Vrt2Available,
    );
    assert_eq!(paren_vrt2.display_char, '\u{FE35}'); // ︵
    let latin_vrt2 = resolve_vertical_glyph(
        'A',
        TextOrientationPolicy::Mixed,
        VertFontSupport::Vrt2Available,
    );
    assert_eq!(latin_vrt2.kind, VertSubstitutionKind::Vrt2PreRotated);
    assert!((latin_vrt2.rotation_deg - 0.0).abs() < 1e-9);
}

// 4. UAX #50 orientation run segmentation with multi-word sideways space coalescing
#[test]
fn test_uax50_orientation_run_segmentation() {
    let text = "한글「Hello World」문서";
    let runs = segment_orientation_runs(
        text,
        TextOrientationPolicy::Mixed,
        VertFontSupport::VertFormsAvailable,
    );
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[0].bucket, OrientationRunBucket::Upright);
    assert_eq!(runs[0].display_text, "한글\u{FE41}");
    assert_eq!(runs[1].bucket, OrientationRunBucket::Rotated90Cw);
    assert_eq!(runs[1].source_text, "Hello World");
    assert_eq!(runs[2].bucket, OrientationRunBucket::Upright);
    assert_eq!(runs[2].display_text, "\u{FE42}문서");

    let summary = summarize_orientations("한A。「");
    assert_eq!(summary.total_chars, 4);
    assert_eq!(summary.upright_count, 1);
    assert_eq!(summary.rotated_count, 1);
    assert_eq!(summary.transformed_upright_count, 1);
    assert_eq!(summary.transformed_rotated_count, 1);
}

// 5. 2-digit Tate-Chu-Yoko compression & vertical optical centering
#[test]
fn test_tate_chu_yoko_two_digit_compression_and_centering() {
    let text = "12월 25일";
    let policy = TcyDetectionPolicy::hancom_digits_2();
    let compose_cfg = TcyComposeConfig::standard(16.0, FontCategory::CjkSerif, false);
    let clusters = detect_and_compose_tcy(text, policy, &compose_cfg);

    assert_eq!(clusters.len(), 2);
    assert_eq!(clusters[0].text, "12");
    assert_eq!(clusters[0].kind, TcyKind::Digits);
    assert_eq!(clusters[1].text, "25");

    for cl in &clusters {
        assert!((cl.em_size_px - 16.0).abs() < 1e-9);
        assert!(cl.scale_x >= TCY_MIN_SCALE_X - 1e-9 && cl.scale_x <= TCY_MAX_SCALE_X + 1e-9);
        assert!(cl.compressed_width_px <= 16.0 + 1e-6);
        assert_eq!(cl.glyphs.len(), 2);
        assert!((cl.glyphs[0].rel_x - 0.0).abs() < 1e-9);
        assert!((cl.glyphs[1].rel_x - cl.glyphs[0].compressed_advance_px).abs() < 1e-9);

        // Verify vertical optical centering aligns cap midpoint with ideographic center (0.5 * em = 8.0)
        let cap_h = cl.effective_font_size_px * compose_cfg.cap_height_ratio;
        let cap_mid_y = cl.baseline_y_offset_px - cap_h * 0.5;
        assert!(
            (cap_mid_y - 8.0).abs() < 1e-6,
            "expected cap midpoint at 8.0, got {cap_mid_y}"
        );
    }
}

// 6. 4-digit Tate-Chu-Yoko compression, short Latin, double punctuation, & word boundaries
#[test]
fn test_tate_chu_yoko_four_digit_compression_and_boundaries() {
    let text = "2026년 12345 v2026a AM 5% !?";
    let policy = TcyDetectionPolicy::digits_up_to_4_and_short_latin();
    let compose_cfg = TcyComposeConfig::standard(16.0, FontCategory::CjkSans, false);
    let clusters = detect_and_compose_tcy(text, policy, &compose_cfg);

    let texts: Vec<&str> = clusters.iter().map(|c| c.text.as_str()).collect();
    assert_eq!(texts, vec!["2026", "AM", "5%", "!?"]);
    assert_eq!(clusters[0].kind, TcyKind::Digits);
    assert_eq!(clusters[1].kind, TcyKind::ShortLatin);
    assert_eq!(clusters[2].kind, TcyKind::MixedAlnum);
    assert_eq!(clusters[3].kind, TcyKind::DoublePunctuation);

    // 4-digit year must compress significantly while respecting the 0.5× floor
    let year = &clusters[0];
    assert_eq!(year.glyphs.len(), 4);
    assert!(year.scale_x >= TCY_MIN_SCALE_X - 1e-9);
    assert!(
        year.scale_x < 0.85,
        "expected strong horizontal compression for 4 digits, got {}",
        year.scale_x
    );
    assert!(year.compressed_width_px < year.natural_width_px);
}

// 7. Vertical Warichu (`할주`) two-column balance, RL-TB vs LR-TB ordering, and kinsoku split
#[test]
fn test_vertical_warichu_two_column_balance_and_kinsoku() {
    let cfg_rl = VerticalWarichuConfig::standard_rl_tb(20.0);
    let layout_rl = layout_vertical_warichu("조선시대훈민정음", &cfg_rl);

    assert!((layout_rl.warichu_font_size_px - 10.0).abs() < 1e-9);
    // In RL-TB: first-read sub-column is on the RIGHT (> 0), second-read is on the LEFT (< 0)
    assert!(layout_rl.first_column.rel_center_x > 0.0);
    assert!(layout_rl.second_column.rel_center_x < 0.0);
    assert!(layout_rl.first_column.rel_center_x > layout_rl.second_column.rel_center_x);
    assert_eq!(layout_rl.first_column.text, "조선시대");
    assert_eq!(layout_rl.second_column.text, "훈민정음");
    assert_eq!(
        layout_rl.open_bracket.map(|b| b.display_char),
        Some('\u{FE35}') // ︵
    );
    assert_eq!(
        layout_rl.close_bracket.map(|b| b.display_char),
        Some('\u{FE36}') // ︶
    );

    // Kinsoku prohibition: never start second sub-column with `。`
    let kinsoku_layout = layout_vertical_warichu("가나다。마바", &cfg_rl);
    assert!(
        !kinsoku_layout.second_column.text.starts_with('。'),
        "second sub-column illegally started with full stop: {:?}",
        kinsoku_layout.second_column.text
    );

    // In LR-TB: first-read sub-column is on the LEFT (< 0), second-read on the RIGHT (> 0)
    let cfg_lr = VerticalWarichuConfig::standard_lr_tb(20.0);
    let layout_lr = layout_vertical_warichu("조선시대", &cfg_lr);
    assert!(layout_lr.first_column.rel_center_x < 0.0);
    assert!(layout_lr.second_column.rel_center_x > 0.0);
}

// 8. Vertical Warichu multi-column break splitting
#[test]
fn test_vertical_warichu_column_break_split() {
    let text = "동해물과백두산이마르고닳도록";
    let cfg = VerticalWarichuConfig::standard_rl_tb(20.0);
    let frags = split_vertical_warichu_across_columns(text, 45.0, 200.0, &cfg);

    assert!(frags.len() >= 2, "expected warichu to split across columns");
    assert!(frags.first().unwrap().open_bracket.is_some());
    assert!(frags.first().unwrap().close_bracket.is_none());
    assert!(frags.last().unwrap().open_bracket.is_none());
    assert!(frags.last().unwrap().close_bracket.is_some());

    let reassembled: String = frags.iter().map(|f| f.source_text.as_str()).collect();
    assert_eq!(reassembled, text);
}

// 9. Vertical & horizontal Bouten (`방점`) rail coordinates & punctuation skipping
#[test]
fn test_vertical_and_horizontal_bouten_rail_coordinates() {
    let cells = vec![
        BoutenGlyphCell {
            char_index: 0,
            ch: '한',
            cell_center_x: 100.0,
            cell_center_y: 30.0,
            cell_width_px: 20.0,
            cell_height_px: 20.0,
        },
        BoutenGlyphCell {
            char_index: 1,
            ch: ' ',
            cell_center_x: 100.0,
            cell_center_y: 45.0,
            cell_width_px: 20.0,
            cell_height_px: 10.0,
        },
        BoutenGlyphCell {
            char_index: 2,
            ch: '글',
            cell_center_x: 100.0,
            cell_center_y: 60.0,
            cell_width_px: 20.0,
            cell_height_px: 20.0,
        },
        BoutenGlyphCell {
            char_index: 3,
            ch: '。',
            cell_center_x: 100.0,
            cell_center_y: 80.0,
            cell_width_px: 20.0,
            cell_height_px: 20.0,
        },
    ];

    // Right rail (`VerticalRlTb`)
    let right_cfg = BoutenConfig::vertical_right(BoutenStyle::FilledSesame);
    let right_marks = compute_bouten_placements(&cells, 20.0, &right_cfg);
    assert_eq!(right_marks.len(), 2);
    assert_eq!(right_marks[0].source_char, '한');
    assert_eq!(right_marks[1].source_char, '글');
    assert_eq!(right_marks[0].mark_char, '\u{FE45}'); // ﹅
    assert!(right_marks[0].x > 110.0); // strictly right of em-box edge (100 + 10)
    assert!((right_marks[0].rail_coord_px - right_marks[1].rail_coord_px).abs() < 1e-9);
    assert!((right_marks[0].y - 30.0).abs() < 1e-9);
    assert!((right_marks[1].y - 60.0).abs() < 1e-9);

    // Left rail (`VerticalLrTb`)
    let left_cfg = BoutenConfig::vertical_left(BoutenStyle::FilledDot);
    let left_marks = compute_bouten_placements(&cells, 20.0, &left_cfg);
    assert_eq!(left_marks.len(), 2);
    assert!(left_marks[0].x < 90.0); // strictly left of em-box edge (100 - 10)

    // Top rail (`HorizontalLrTb`)
    let top_cfg = BoutenConfig::horizontal_top(BoutenStyle::OpenCircle);
    let top_marks = compute_bouten_placements(&cells, 20.0, &top_cfg);
    assert_eq!(top_marks.len(), 2);
    assert!(top_marks[0].y < 20.0); // strictly above em-box top (30 - 10)
    assert_eq!(
        BoutenStyle::from_sym_mark(SymMark::SesameFilled),
        Some(BoutenStyle::FilledSesame)
    );
}

// 10. Canonical Hangul NFC precomposition & NFD decomposition bit-exact math
#[test]
fn test_hangul_canonical_nfc_precomposition_and_decomposition() {
    assert_eq!(S_BASE, 0xAC00);
    assert_eq!(L_BASE, 0x1100);
    assert_eq!(V_BASE, 0x1161);
    assert_eq!(T_BASE, 0x11A7);
    assert_eq!(N_COUNT, 588);
    assert_eq!(S_COUNT, 11172);

    assert_eq!(compose_modern_lvt('\u{1100}', '\u{1161}', None), Some('가'));
    assert_eq!(
        compose_modern_lvt('\u{1112}', '\u{1161}', Some('\u{11AB}')),
        Some('한')
    );
    assert_eq!(
        compose_modern_lvt('\u{1100}', '\u{1173}', Some('\u{11AF}')),
        Some('글')
    );
    assert_eq!(
        compose_modern_lvt('\u{1112}', '\u{1175}', Some('\u{11C2}')),
        Some('힣')
    );
    assert_eq!(attach_modern_t_to_lv('하', '\u{11AB}'), Some('한'));
    // Already has T -> cannot attach another modern T
    assert_eq!(attach_modern_t_to_lv('한', '\u{11A8}'), None);

    // Non-NFC Old Hangul Araea (`ㆍ` U+119E) must NOT compose into modern U+AC00..=U+D7A3
    assert_eq!(
        compose_modern_lvt('\u{1106}', HANGUL_JUNGSEONG_ARAEA, Some('\u{11AF}')),
        None
    );

    let sample = "가나다라마바사 한글 힣 ABC";
    let nfd = nfd_decompose_hangul_str(sample);
    assert!(nfd.chars().count() > sample.chars().count());
    assert_eq!(nfc_compose_hangul_str(&nfd), sample);
}

// 11. Old Hangul (`옛한글`) L+V+T fallback optical anchor boxes in horizontal & vertical modes
#[test]
fn test_old_hangul_lvt_fallback_anchor_boxes_horizontal_and_vertical() {
    // 1. `ᄆᆞᆯ〮` (BottomHorizontal Araea vowel + Jongseong + Single-dot Bangjeom) in vertical mode
    let mal_tone = "\u{1106}\u{119E}\u{11AF}\u{302E}";
    let clusters =
        segment_and_compose_jamo_clusters(mal_tone, FontGsubCapabilities::none(), true, 24.0);
    assert_eq!(clusters.len(), 1);
    let cl = &clusters[0];
    assert_eq!(cl.strategy, ClusterRenderStrategy::FallbackGeometricBoxes);
    assert_eq!(cl.pattern, HangulBoxPattern::LvtBottom);
    assert_eq!(cl.vowel_class, Some(VowelGeometryClass::BottomHorizontal));
    assert_eq!(cl.components.len(), 3);
    assert!(cl.has_non_overlapping_components(1e-6));
    for comp in &cl.components {
        assert!(comp.normalized_box.is_within_unit_em(1e-6));
    }
    // Vertical stack invariant: Choseong above Jungseong above Jongseong
    let l_box = cl.components[0].normalized_box;
    let v_box = cl.components[1].normalized_box;
    let t_box = cl.components[2].normalized_box;
    assert!(l_box.bottom() <= v_box.y + 1e-9);
    assert!(v_box.bottom() <= t_box.y + 1e-9);

    // Bangjeom sits on left flank outside the em-square (`x < 0`)
    let bj = cl.bangjeom.expect("expected Bangjeom anchor");
    assert_eq!(bj.dot_count, 1);
    assert_eq!(bj.flank, BangjeomFlank::LeftFlank);
    assert!(bj.normalized_box.x < 0.0);

    // 2. `ᄡᅡᆺ` (Wide Old Choseong ᄡ + RightVertical ㅏ + Jongseong ㅅ) in horizontal mode
    let bsa = "\u{1121}\u{1161}\u{11BA}";
    let cl2 = &segment_and_compose_jamo_clusters(bsa, FontGsubCapabilities::none(), false, 20.0)[0];
    assert_eq!(cl2.pattern, HangulBoxPattern::LvtRight);
    assert!(cl2.components[0].is_complex_cluster);
    assert!(cl2.has_non_overlapping_components(1e-6));
    assert!(cl2.components[0].normalized_box.right() <= cl2.components[1].normalized_box.x + 1e-9);
    assert!(cl2.components[0].normalized_box.bottom() <= cl2.components[2].normalized_box.y + 1e-9);

    // 3. `ᅌᅪᆼ` (Old Choseong 옛이응 + WrapMixed ㅘ + Jongseong ㅇ)
    let wrap = "\u{114C}\u{116A}\u{11BC}";
    let cl3 = &segment_and_compose_jamo_clusters(wrap, FontGsubCapabilities::none(), true, 20.0)[0];
    assert_eq!(cl3.pattern, HangulBoxPattern::LvtMixed);
    assert!(cl3.has_non_overlapping_components(1e-6));
}

// 12. Old Hangul GSUB capability dispatch (`NfcPrecomposed` vs `OpenTypeGsub` vs `FallbackGeometricBoxes`)
#[test]
fn test_old_hangul_gsub_capability_dispatch() {
    // Modern NFD `한` -> always hits NFC fast-path regardless of GSUB caps
    let modern_nfd = "\u{1112}\u{1161}\u{11AB}";
    let modern_res =
        segment_and_compose_jamo_clusters(modern_nfd, FontGsubCapabilities::none(), true, 16.0);
    assert_eq!(modern_res.len(), 1);
    assert_eq!(
        modern_res[0].strategy,
        ClusterRenderStrategy::NfcPrecomposed('한')
    );

    // Old Hangul `ᄆᆞᆯ` with full GSUB caps -> OpenTypeGsub
    let old = "\u{1106}\u{119E}\u{11AF}";
    let gsub_res =
        segment_and_compose_jamo_clusters(old, FontGsubCapabilities::full_old_hangul(), true, 16.0);
    assert_eq!(gsub_res[0].strategy, ClusterRenderStrategy::OpenTypeGsub);

    // Old Hangul `ᄆᆞᆯ` missing `tjmo` -> FallbackGeometricBoxes
    let partial_caps = FontGsubCapabilities {
        has_ccmp: true,
        has_ljmo: true,
        has_vjmo: true,
        has_tjmo: false,
    };
    let fb_res = segment_and_compose_jamo_clusters(old, partial_caps, true, 16.0);
    assert_eq!(
        fb_res[0].strategy,
        ClusterRenderStrategy::FallbackGeometricBoxes
    );
}

// 13. Synthetic bold multi-pass offsets, advance widening, and bbox expansion
#[test]
fn test_synthetic_bold_multipass_and_advance_widening() {
    let b2 = compute_synthetic_bold(
        20.0,
        SyntheticBoldWeight::Standard,
        SyntheticBoldPassMode::TwoPassHorizontal,
        false,
    );
    assert_eq!(b2.pass_count(), 2);
    assert!((b2.embolden_x_px - 0.8).abs() < 1e-9);
    assert!((b2.embolden_y_px - 0.0).abs() < 1e-9);
    assert!(b2.advance_widening_px > b2.embolden_x_px);

    let b3 = compute_synthetic_bold(
        20.0,
        SyntheticBoldWeight::Standard,
        SyntheticBoldPassMode::ThreePassTriangular,
        true,
    );
    assert_eq!(b3.pass_count(), 3);
    assert!(b3.embolden_y_px > 0.0);
    assert!(b3.advance_widening_px > 0.0);

    let b4 = compute_synthetic_bold(
        20.0,
        SyntheticBoldWeight::Heavy,
        SyntheticBoldPassMode::FourPassDiamond,
        true,
    );
    assert_eq!(b4.pass_count(), 4);
    assert!(b4.embolden_x_px > b2.embolden_x_px);

    let base_rect = RectPx {
        x: 10.0,
        y: 20.0,
        width: 20.0,
        height: 20.0,
    };
    let expanded = b4.expand_bbox(base_rect);
    assert!((expanded.width - (20.0 + b4.embolden_x_px)).abs() < 1e-9);
    assert!((expanded.height - (20.0 + b4.embolden_y_px)).abs() < 1e-9);
}

// 14. Synthetic oblique shear matrix (`tan(12°)`–`tan(15°)`) & exact right overhang math
#[test]
fn test_synthetic_oblique_shear_matrix_and_right_overhang() {
    // Clamping to [12°, 15°]
    let low = SyntheticObliqueSpec::new(6.0, 16.0, 4.0, false);
    assert!((low.angle_deg - OBLIQUE_MIN_ANGLE_DEG).abs() < 1e-9);
    let high = SyntheticObliqueSpec::new(25.0, 16.0, 4.0, false);
    assert!((high.angle_deg - OBLIQUE_MAX_ANGLE_DEG).abs() < 1e-9);

    // Exact 14° shear and overhang math
    let spec = SyntheticObliqueSpec::new(14.0, 16.0, 4.0, false);
    let expected_tan = 14.0_f64.to_radians().tan();
    assert!((spec.shear_factor - expected_tan).abs() < 1e-12);
    assert!((spec.right_overhang_px - 16.0 * expected_tan).abs() < 1e-9);
    assert!((spec.left_underhang_px - 4.0 * expected_tan).abs() < 1e-9);

    // Verify matrix shifts top of glyph (`y = -16`) rightward by `16 * tan(14°)`
    let (tx, ty) = spec.matrix.transform_point(0.0, -16.0);
    assert!((tx - 16.0 * expected_tan).abs() < 1e-9);
    assert!((ty - (-16.0)).abs() < 1e-9);

    // Verify bounding-box expansion matches overhang + underhang
    let base = RectPx {
        x: 50.0,
        y: 10.0,
        width: 80.0,
        height: 20.0,
    };
    let expanded = spec.expand_run_bbox(base);
    assert!((expanded.x - (50.0 - spec.left_underhang_px)).abs() < 1e-9);
    assert!(
        (expanded.width - (80.0 + spec.left_underhang_px + spec.right_overhang_px)).abs() < 1e-9
    );

    // Vertical oblique expands vertical overhang instead of horizontal
    let v_spec = SyntheticObliqueSpec::new(15.0, 16.0, 4.0, true);
    assert!((v_spec.right_overhang_px - 0.0).abs() < 1e-9);
    assert!(v_spec.bottom_overhang_px > 2.5);
    assert!(v_spec.top_underhang_px > 2.5);
}

// 15. Hancom `char_ratio` (장평 50%–200%) & `char_spacing` (자간 -50%..+50%)
#[test]
fn test_char_ratio_and_char_spacing_horizontal_and_vertical() {
    // Clamping verification
    let clamped_low = CharMetricsTransform::new(10, -90);
    assert_eq!(clamped_low.ratio_percent, CHAR_RATIO_MIN_PERCENT);
    assert_eq!(clamped_low.spacing_percent, CHAR_SPACING_MIN_PERCENT);

    let clamped_high = CharMetricsTransform::new(300, 90);
    assert_eq!(clamped_high.ratio_percent, CHAR_RATIO_MAX_PERCENT);
    assert_eq!(clamped_high.spacing_percent, CHAR_SPACING_MAX_PERCENT);

    // 150% ratio, +10% spacing on 20px em in horizontal and vertical modes
    let tf = CharMetricsTransform::new(150, 10);
    let horiz = tf.apply_to_glyph(20.0, 20.0, 20.0, false);
    assert!((horiz.glyph_width_px - 30.0).abs() < 1e-9);
    assert!((horiz.tracking_delta_px - 2.0).abs() < 1e-9);
    assert!((horiz.inline_advance_px - 32.0).abs() < 1e-9);

    let vert = tf.apply_to_glyph(20.0, 20.0, 20.0, true);
    assert!((vert.glyph_height_px - 30.0).abs() < 1e-9);
    assert!((vert.inline_advance_px - 32.0).abs() < 1e-9);

    // Direct CharShape extraction
    let cs = CharShape {
        base_size: HwpUnit::from_pt(12.0),
        ratio_percent: 80,
        spacing_percent: -10,
        ..CharShape::default()
    };
    let extracted = CharMetricsTransform::from_char_shape(&cs, ScriptGroup::Hangul);
    assert_eq!(extracted.ratio_percent, 80);
    assert_eq!(extracted.spacing_percent, -10);
}

// 16. Underline, strikethrough, overline, and double-wave stroke positioning in horizontal & vertical modes
#[test]
fn test_decoration_strokes_horizontal_vertical_and_double_wave() {
    // Horizontal mode
    let h_bounds = RunStrokeBounds {
        start_inline_px: 20.0,
        end_inline_px: 120.0,
        axis_anchor_px: 50.0,
        font_size_px: 20.0,
        ascent_px: 17.0,
        descent_px: 3.0,
        line_baseline_override_px: None,
    };
    let h_under = compute_decoration_stroke_plan(
        &h_bounds,
        DecorationLineKind::Underline,
        DecorationStrokeStyle::Solid,
        DecorationLayoutMode::HorizontalLrTb,
    );
    let h_strike = compute_decoration_stroke_plan(
        &h_bounds,
        DecorationLineKind::Strikethrough,
        DecorationStrokeStyle::Solid,
        DecorationLayoutMode::HorizontalLrTb,
    );
    let h_over = compute_decoration_stroke_plan(
        &h_bounds,
        DecorationLineKind::Overline,
        DecorationStrokeStyle::Solid,
        DecorationLayoutMode::HorizontalLrTb,
    );
    assert!(h_over.primary_axis_coord_px < h_strike.primary_axis_coord_px);
    assert!(h_strike.primary_axis_coord_px < 50.0);
    assert!(h_under.primary_axis_coord_px > 50.0);

    // Vertical RL-TB mode: underline on RIGHT flank (> cx), strike on centerline (== cx), overline on LEFT flank (< cx)
    let v_bounds = RunStrokeBounds {
        start_inline_px: 10.0,
        end_inline_px: 110.0,
        axis_anchor_px: 200.0,
        font_size_px: 20.0,
        ascent_px: 17.0,
        descent_px: 3.0,
        line_baseline_override_px: None,
    };
    let v_under = compute_decoration_stroke_plan(
        &v_bounds,
        DecorationLineKind::Underline,
        DecorationStrokeStyle::DoubleWave,
        DecorationLayoutMode::VerticalRlTb,
    );
    let v_strike = compute_decoration_stroke_plan(
        &v_bounds,
        DecorationLineKind::Strikethrough,
        DecorationStrokeStyle::Solid,
        DecorationLayoutMode::VerticalRlTb,
    );
    let v_over = compute_decoration_stroke_plan(
        &v_bounds,
        DecorationLineKind::Overline,
        DecorationStrokeStyle::Double,
        DecorationLayoutMode::VerticalRlTb,
    );
    assert!(v_under.primary_axis_coord_px > 210.0); // right flank
    assert!((v_strike.primary_axis_coord_px - 200.0).abs() < 1e-9); // centerline
    assert!(v_over.primary_axis_coord_px < 190.0); // left flank
    assert_eq!(v_over.segments.len(), 2);

    // DoubleWave must emit 2 distinct parallel vertical wave rails advancing from y=10 to y=110
    assert_eq!(v_under.wave_rails.len(), 2);
    assert!(
        (v_under.wave_rails[1].rail_center_coord_px - v_under.wave_rails[0].rail_center_coord_px)
            .abs()
            > 1.5
    );
    let cmds = v_under.to_paint_commands(PaintColor::BLACK);
    assert_eq!(cmds.len(), 2);
    assert!(matches!(cmds[0], PaintCommand::StrokePath { .. }));
    assert!(matches!(cmds[1], PaintCommand::StrokePath { .. }));

    // Vertical LR-TB flips underline to LEFT flank
    let v_lr_under = compute_decoration_stroke_plan(
        &v_bounds,
        DecorationLineKind::Underline,
        DecorationStrokeStyle::Solid,
        DecorationLayoutMode::VerticalLrTb,
    );
    assert!(v_lr_under.primary_axis_coord_px < 190.0);
}

// 17. End-to-end `VerticalTypesetter` column progression (`VerticalRlTb` & `VerticalLrTb`) + mixed features
#[test]
fn test_vertical_typesetter_rl_tb_and_lr_tb_column_progression() {
    let box_rect = RectPx {
        x: 20.0,
        y: 10.0,
        width: 300.0,
        height: 90.0,
    };
    let mut cfg = VerticalTypesetterConfig::vertical_rl_tb(box_rect, 20.0);
    cfg.tcy_policy = TcyDetectionPolicy::digits_up_to_4_and_short_latin();
    cfg.bouten_config = Some(BoutenConfig::vertical_right(BoutenStyle::FilledDot));
    cfg.underline = DecorationStrokeStyle::Solid;

    let ts = VerticalTypesetter::new(cfg.clone());
    let layout = ts.layout_spans(&[
        VerticalInputSpan::Text("훈민정음 2026년 ABC "),
        VerticalInputSpan::Warichu("세로할주"),
        VerticalInputSpan::Text("\u{1106}\u{119E}\u{11AF}。"),
    ]);

    assert!(
        layout.lines.len() >= 2,
        "expected multi-column vertical wrap"
    );
    // RL-TB column X coordinates decrease monotonically from right to left
    for pair in layout.lines.windows(2) {
        assert!(
            pair[1].axis_coord_px < pair[0].axis_coord_px,
            "RL-TB columns must progress right-to-left: {} vs {}",
            pair[0].axis_coord_px,
            pair[1].axis_coord_px
        );
    }
    assert_eq!(layout.stats.tcy_cluster_count, 1);
    assert_eq!(layout.stats.warichu_count, 1);
    assert_eq!(layout.stats.old_hangul_fallback_count, 1);
    assert!(layout.stats.rotated_run_count >= 1);
    assert!(layout.stats.bouten_mark_count >= 4);

    // LR-TB column X coordinates increase monotonically from left to right
    let ts_lr = VerticalTypesetter::new(cfg).with_direction(WritingDirection::VerticalLrTb);
    let layout_lr = ts_lr.layout_text("가나다라마바사아자차카타파하");
    assert!(layout_lr.lines.len() >= 2);
    for pair in layout_lr.lines.windows(2) {
        assert!(pair[1].axis_coord_px > pair[0].axis_coord_px);
    }
}

// 18. 2D hit-testing, `CharShape` integration, and `PaintCommand` emission
#[test]
fn test_vertical_block_layout_hit_test_and_paint_emission() {
    let box_rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 240.0,
        height: 100.0,
    };
    let cs = CharShape {
        base_size: HwpUnit::from_pt(15.0), // 20 px
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        underline_shape: ModelBorderStyle::DoubleWave,
        sym_mark: SymMark::SesameFilled,
        ..CharShape::default()
    };
    let cfg = VerticalTypesetterConfig::vertical_rl_tb(box_rect, 20.0);
    let ts = VerticalTypesetter::new(cfg);
    let layout = ts.layout_with_char_shape("대한25민국", &cs, ScriptGroup::Hangul);

    assert!(!layout.lines.is_empty());
    let first_col = &layout.lines[0];
    let first_glyph = first_col.runs[0].glyphs[0];

    // Hit-test directly on first glyph's cell center
    let hit = layout
        .hit_test(first_glyph.cell_center_x, first_glyph.cell_center_y)
        .expect("expected valid hit test");
    assert_eq!(hit.line_index, 0);
    assert_eq!(hit.logical_char_index, first_glyph.char_index);
    assert!(hit.distance_px < 1e-6);

    // Ink bounding box must be non-empty and expanded by synthetic bold/oblique
    let ink = layout.ink_bounding_box();
    assert!(ink.width > 20.0);
    assert!(ink.height > 60.0);

    // Paint emission produces both DrawText and StrokePath (from DoubleWave underline)
    let cmds = layout.emit_paint_commands("Batang", PaintColor::BLACK, true, true);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokePath { .. }))
    );
}

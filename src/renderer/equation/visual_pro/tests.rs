//! Comprehensive unit tests for `renderer::equation::visual_pro` covering:
//! - Knuth TeX Appendix G 8-style math sizing & cramped transitions
//! - 8x8 inter-atom spacing matrix & contextual `Bin -> Ord` demotion
//! - Italic correction & optical super/subscript kerning
//! - Multi-piece optical delimiter assembly from 10pt to 200pt & stereochemical 3D bonds
//! - Multi-line equation auto-breaking & automatic equation numbering with overflow drop-down
//! - Bilingual Korean & English math-to-speech accessibility narrator

use super::*;
use crate::paint::{PaintOp, PathCmd};
use crate::renderer::equation::{EqNode, parse_equation};
use crate::units::ColorRef;

fn count_curve_cmds(ops: &[PaintOp]) -> usize {
    ops.iter()
        .map(|op| match op {
            PaintOp::FillPath { cmds, .. } | PaintOp::StrokePath { cmds, .. } => cmds
                .iter()
                .filter(|c| matches!(c, PathCmd::CurveTo { .. }))
                .count(),
            _ => 0,
        })
        .sum()
}

// ---------------------------------------------------------------------------
// 1. TeX Appendix G 8-Style Sizing & Spacing Matrix Tests
// ---------------------------------------------------------------------------

#[test]
fn tex_eight_styles_and_cramped_transitions() {
    assert_eq!(MathStyle::ALL.len(), 8);

    // Cramping transitions
    assert_eq!(MathStyle::Display.cramp(), MathStyle::DisplayCramped);
    assert_eq!(MathStyle::Text.cramp(), MathStyle::TextCramped);
    assert_eq!(MathStyle::Script.cramp(), MathStyle::ScriptCramped);
    assert_eq!(
        MathStyle::ScriptScript.cramp(),
        MathStyle::ScriptScriptCramped
    );
    assert!(MathStyle::DisplayCramped.is_cramped());
    assert!(!MathStyle::Display.is_cramped());

    // Appendix G Rule 15a: numerator and denominator styles
    assert_eq!(MathStyle::Display.numerator_style(), MathStyle::Text);
    assert_eq!(
        MathStyle::Display.denominator_style(),
        MathStyle::TextCramped
    );
    assert_eq!(MathStyle::Text.numerator_style(), MathStyle::Script);
    assert_eq!(
        MathStyle::Text.denominator_style(),
        MathStyle::ScriptCramped
    );
    assert_eq!(MathStyle::Script.numerator_style(), MathStyle::ScriptScript);
    assert_eq!(
        MathStyle::Script.denominator_style(),
        MathStyle::ScriptScriptCramped
    );

    // Appendix G Rule 18: superscript vs subscript (subscript always cramped)
    assert_eq!(MathStyle::Display.superscript_style(), MathStyle::Script);
    assert_eq!(
        MathStyle::DisplayCramped.superscript_style(),
        MathStyle::ScriptCramped
    );
    assert_eq!(
        MathStyle::Display.subscript_style(),
        MathStyle::ScriptCramped
    );
    assert_eq!(
        MathStyle::Script.subscript_style(),
        MathStyle::ScriptScriptCramped
    );

    // Appendix G Rule 11: radical radicand is cramped
    assert_eq!(
        MathStyle::Display.radical_style(),
        MathStyle::DisplayCramped
    );
    assert_eq!(MathStyle::Text.radical_style(), MathStyle::TextCramped);

    // Optical scale factors monotonically decrease D/T (1.0) > S (0.70) > SS (0.50)
    let base = 16.0;
    assert!((MathStyle::Display.font_size_px(base) - 16.0).abs() < 1e-6);
    assert!((MathStyle::Script.font_size_px(base) - 11.2).abs() < 1e-6);
    assert!((MathStyle::ScriptScript.font_size_px(base) - 8.0).abs() < 1e-6);
}

#[test]
fn tex_atom_spacing_matrix_and_script_suppression() {
    use MathAtomClass::{Bin, Close, Inner, Op, Open, Ord, Punct, Rel};

    // Ord <-> Bin gets 4mu in Display/Text, 0mu in Script/ScriptScript
    let ord_bin = atom_spacing(Ord, Bin);
    assert_eq!(ord_bin, Muskip::MedNonScript);
    assert!((ord_bin.resolve_mu(MathStyle::Display) - 4.0).abs() < 1e-6);
    assert!((ord_bin.resolve_mu(MathStyle::Text) - 4.0).abs() < 1e-6);
    assert!((ord_bin.resolve_mu(MathStyle::Script) - 0.0).abs() < 1e-6);
    assert!((ord_bin.resolve_mu(MathStyle::ScriptScriptCramped) - 0.0).abs() < 1e-6);

    // Ord <-> Rel gets 5mu thick space in Display/Text, suppressed in scripts
    let ord_rel = atom_spacing(Ord, Rel);
    assert_eq!(ord_rel, Muskip::ThickNonScript);
    assert!((ord_rel.resolve_mu(MathStyle::Display) - 5.0).abs() < 1e-6);
    assert!((ord_rel.resolve_mu(MathStyle::Script) - 0.0).abs() < 1e-6);

    // Ord <-> Op and Op <-> Ord get unconditional 3mu thin space EVEN in scripts!
    assert_eq!(atom_spacing(Ord, Op), Muskip::Thin);
    assert_eq!(atom_spacing(Op, Ord), Muskip::Thin);
    assert!((atom_spacing(Op, Ord).resolve_mu(MathStyle::Script) - 3.0).abs() < 1e-6);
    assert!((atom_spacing(Op, Ord).resolve_mu(MathStyle::ScriptScript) - 3.0).abs() < 1e-6);

    // Open inserts zero space after itself; Punct inserts non-script thin space
    assert_eq!(atom_spacing(Open, Ord), Muskip::None);
    assert_eq!(atom_spacing(Open, Op), Muskip::None);
    assert_eq!(atom_spacing(Punct, Ord), Muskip::ThinNonScript);
    assert_eq!(atom_spacing(Close, Inner), Muskip::ThinNonScript);

    // Contextual Bin -> Ord demotion (Rules 5 & 6): "-x = -a + b"
    let raw = [Bin, Ord, Rel, Bin, Ord, Bin, Ord];
    let resolved = resolve_atom_classes(&raw);
    assert_eq!(resolved, vec![Ord, Ord, Rel, Ord, Ord, Bin, Ord]);
}

#[test]
fn italic_correction_and_cramped_optical_script_kerning() {
    // Italic 'f' and integral glyph have pronounced positive italic correction; upright has 0
    assert!(italic_correction_em('f', true) > 0.15);
    assert!((italic_correction_em('f', false) - 0.0).abs() < 1e-6);
    assert!(italic_correction_em('∫', false) > 0.2);

    // Optical subscript kerning tucks subscripts left under 'V', 'f', '∫'
    assert!(optical_script_kern_em('V', false, true) < -0.10);
    assert!(optical_script_kern_em('f', false, true) < -0.05);
    assert!(optical_script_kern_em('∫', false, false) < -0.15);
    assert!(optical_script_kern_em('f', true, true) > 0.10);

    // Cramped style lowers superscript shift compared to uncramped display style (Rule 18c)
    let sup_only = SubSupInput {
        base_width: 10.0,
        base_ascent: 12.0,
        base_descent: 3.0,
        base_char: Some('f'),
        base_is_italic: true,
        sup_size: Some((6.0, 8.0, 1.5)),
        sub_size: None,
    };
    let disp_sup = compute_subsup_placement(&sup_only, 16.0, MathStyle::Display);
    let cramped_sup = compute_subsup_placement(&sup_only, 16.0, MathStyle::DisplayCramped);
    assert!(
        cramped_sup.sup_shift_up < disp_sup.sup_shift_up,
        "Cramped style must lower superscript ({} vs {})",
        cramped_sup.sup_shift_up,
        disp_sup.sup_shift_up
    );

    // Combined tall sub+sup enforces Rule 18e minimum 4*theta gap & italic correction kerning
    let input = SubSupInput {
        base_width: 10.0,
        base_ascent: 12.0,
        base_descent: 3.0,
        base_char: Some('f'),
        base_is_italic: true,
        sup_size: Some((6.0, 8.0, 1.5)),
        sub_size: Some((6.0, 7.0, 2.0)),
    };
    let disp = compute_subsup_placement(&input, 16.0, MathStyle::Display);
    let metrics = TexMathMetrics::for_style(16.0, MathStyle::Display);
    let gap = (disp.sup_shift_up - 1.5) - (7.0 - disp.sub_shift_down);
    assert!(
        gap >= 4.0 * metrics.rule_thickness - 1e-6,
        "Rule 18e must preserve >= 4*theta vertical gap ({gap})"
    );
    // Superscript shifts further right than subscript on italic 'f' due to italic correction + negative sub kern
    assert!(
        disp.sup_x > disp.sub_x,
        "Expected sup_x ({}) > sub_x ({}) on italic 'f'",
        disp.sup_x,
        disp.sub_x
    );
}

#[test]
fn tex_box_layout_renders_cramped_radical_and_spaced_equation() {
    let disp = layout_equation_tex("x^2 + y^2 = r^2", 16.0, MathStyle::Display, ColorRef::BLACK);
    let script = layout_equation_tex("x^2 + y^2 = r^2", 16.0, MathStyle::Script, ColorRef::BLACK);
    assert!(
        disp.width > script.width * 1.25,
        "Display equation ({}) should be significantly wider than Script ({})",
        disp.width,
        script.width
    );

    let rad = layout_equation_tex("sqrt{x^2 + 1}", 16.0, MathStyle::Display, ColorRef::BLACK);
    assert!(
        rad.ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );
    assert!(rad.width > 30.0 && rad.height > 16.0);
}

// ---------------------------------------------------------------------------
// 2. Multi-Piece Optical Delimiter & Stereochemical 3D Bond Tests
// ---------------------------------------------------------------------------

#[test]
fn tall_delimiters_scale_cleanly_from_10pt_to_200pt_with_cubic_beziers() {
    let h_10pt = pt_to_px(10.0);
    let h_60pt = pt_to_px(60.0);
    let h_200pt = pt_to_px(200.0);

    // Parentheses: single-piece at 10pt -> 3-piece with extender at 200pt
    let lp_small =
        assemble_vertical_delimiter(DelimiterKind::LParen, 0.0, 0.0, h_10pt, ColorRef::BLACK);
    let lp_mid =
        assemble_vertical_delimiter(DelimiterKind::LParen, 0.0, 0.0, h_60pt, ColorRef::BLACK);
    let lp_tall =
        assemble_vertical_delimiter(DelimiterKind::LParen, 0.0, 0.0, h_200pt, ColorRef::BLACK);

    assert_eq!(lp_small.piece_count, 1);
    assert!((lp_small.extender_length_px - 0.0).abs() < 1e-6);
    assert_eq!(lp_tall.piece_count, 3);
    assert!(lp_tall.extender_length_px > 100.0);
    assert!(lp_small.width_px < lp_mid.width_px && lp_mid.width_px < lp_tall.width_px);
    assert!(lp_small.stroke_width_px < lp_tall.stroke_width_px);
    assert!(count_curve_cmds(&lp_small.ops) >= 2);
    assert!(count_curve_cmds(&lp_tall.ops) >= 4);

    // Braces: 1-piece at 10pt -> 5-piece with dual extenders and middle cusp at 200pt
    let lb_small =
        assemble_vertical_delimiter(DelimiterKind::LBrace, 0.0, 0.0, h_10pt, ColorRef::BLACK);
    let lb_tall =
        assemble_vertical_delimiter(DelimiterKind::LBrace, 0.0, 0.0, h_200pt, ColorRef::BLACK);
    assert_eq!(lb_small.piece_count, 1);
    assert_eq!(lb_tall.piece_count, 5);
    assert!(lb_tall.extender_length_px > 100.0);
    assert!(count_curve_cmds(&lb_tall.ops) >= 4);

    // Angles, Brackets, Radical, Overbrace, Underbrace all emit valid vector geometry
    for kind in [
        DelimiterKind::RParen,
        DelimiterKind::RBrace,
        DelimiterKind::LBracket,
        DelimiterKind::RBracket,
        DelimiterKind::LAngle,
        DelimiterKind::RAngle,
        DelimiterKind::DoubleVert,
    ] {
        let asm = assemble_vertical_delimiter(kind, 10.0, 5.0, h_200pt, ColorRef::BLACK);
        assert!(asm.width_px > 4.0 && (asm.height_px - h_200pt).abs() < 1e-3);
        assert!(!asm.ops.is_empty());
    }

    let rad_tall = assemble_radical(0.0, 0.0, 80.0, h_200pt, ColorRef::BLACK);
    assert_eq!(rad_tall.piece_count, 3);
    assert!(rad_tall.extender_length_px > 100.0);
    assert!(count_curve_cmds(&rad_tall.ops) >= 1);

    let over = assemble_horizontal_brace(true, 0.0, 0.0, 140.0, ColorRef::BLACK);
    let under = assemble_horizontal_brace(false, 0.0, 0.0, 140.0, ColorRef::BLACK);
    assert_eq!(over.piece_count, 5);
    assert_eq!(under.piece_count, 5);
    assert!(count_curve_cmds(&over.ops) >= 4);
    assert!(count_curve_cmds(&under.ops) >= 4);
}

#[test]
fn stereochemical_3d_wedge_hashed_wedge_and_wavy_bonds() {
    let spec = StereoBondSpec::new(10.0, 20.0, 46.0, 38.0, ColorRef::BLACK);

    // Solid wedge emits a closed 4-vertex filled polygon
    let solid = draw_stereo_bond(StereoBondKind::SolidWedge, &spec);
    assert_eq!(solid.len(), 1);
    assert!(matches!(
        &solid[0],
        PaintOp::FillPath { cmds, .. } if cmds.len() == 5 && matches!(cmds[4], PathCmd::Close)
    ));

    // Hashed wedge emits graduated transverse bars widening toward the base
    let hashed = draw_stereo_bond(StereoBondKind::HashedWedge, &spec);
    assert_eq!(hashed.len(), spec.hash_count);
    let bar_lengths: Vec<f64> = hashed
        .iter()
        .map(|op| match op {
            PaintOp::StrokeLine { x1, y1, x2, y2, .. } => (x2 - x1).hypot(y2 - y1),
            _ => panic!("Expected StrokeLine for hashed wedge"),
        })
        .collect();
    assert!(
        *bar_lengths.last().unwrap() > bar_lengths.first().unwrap() * 2.0,
        "Hashed wedge bars must widen from apex to base: {bar_lengths:?}"
    );

    // Wavy stereobond emits smooth cubic Bezier oscillations
    let wavy = draw_stereo_bond(StereoBondKind::Wavy, &spec);
    assert_eq!(wavy.len(), 1);
    assert!(count_curve_cmds(&wavy) >= 4);

    // Tetrahedral stereocenter combines in-plane + solid wedge + hashed wedge
    let center = draw_tetrahedral_center(50.0, 50.0, 24.0, ColorRef::BLACK);
    assert!(
        center
            .iter()
            .any(|op| matches!(op, PaintOp::FillPath { .. }))
    );
    assert!(
        center
            .iter()
            .filter(|op| matches!(op, PaintOp::StrokeLine { .. }))
            .count()
            >= 8
    );
}

// ---------------------------------------------------------------------------
// 3. Multi-Line Auto-Breaking & Automatic Equation Numbering Tests
// ---------------------------------------------------------------------------

#[test]
fn multiline_equation_autobreaks_at_top_level_operators_with_indent() {
    let long_eq = "f(x) = a + b + c + d + e + g + h + k + m + n";
    let cfg = LineBreakConfig::new(150.0, 14.0, ColorRef::BLACK);
    let broken = break_equation_script(long_eq, &cfg);

    assert!(broken.did_wrap, "Long equation must wrap within 150px");
    assert!(
        broken.lines.len() >= 2,
        "Expected at least 2 wrapped lines, got {}",
        broken.lines.len()
    );
    assert!((broken.lines[0].indent_px - 0.0).abs() < 1e-6);
    assert!(
        broken.lines[1].indent_px > 0.0,
        "Continuation line must be indented"
    );
    assert!(
        broken.lines[1].break_operator.is_some(),
        "Continuation line should record its breaking operator"
    );
    assert!(broken.lines[1].y_offset_px > broken.lines[0].y_offset_px);
    assert!(!broken.ops.is_empty());

    // Never splits inside a parenthesized or fraction expression when no top-level operator exists
    let atomic_eq = "{a + b + c + d + e} over {x + y + z}";
    let unbroken = break_equation_script(atomic_eq, &cfg);
    assert_eq!(
        unbroken.lines.len(),
        1,
        "Single fraction must not be split internally"
    );
    assert!(!unbroken.did_wrap);
}

#[test]
fn equation_numbering_flush_right_flush_left_and_overflow_dropdown() {
    // Counter formats (1), (2) and sectioned (2.1), (2.2)
    let mut simple = EqNumberCounter::new();
    assert_eq!(simple.next_tag(), "(1)");
    assert_eq!(simple.next_tag(), "(2)");

    let mut sec = EqNumberCounter::with_section(2);
    assert_eq!(sec.next_tag(), "(2.1)");
    assert_eq!(sec.next_tag(), "(2.2)");
    sec.reset_section(3);
    assert_eq!(sec.next_tag(), "(3.1)");

    // Flush-right short equation fits inline without drop-down
    let cfg_right = NumberedEquationConfig::new(360.0, 14.0, ColorRef::BLACK);
    let right_res = layout_numbered_equation("x^2 + y^2 = r^2", "(2.1)", &cfg_right);
    assert!(!right_res.tag_dropped_below);
    assert!(
        right_res.tag_x > 300.0,
        "Flush-right tag should sit near right edge, got {}",
        right_res.tag_x
    );
    assert!(right_res.equation_box.ops.iter().any(|op| matches!(
        op,
        PaintOp::TextRun { text, .. } if text == "(2.1)"
    )));

    // Flush-left placement (`leqno`) puts tag at x = 0
    let mut cfg_left = NumberedEquationConfig::new(360.0, 14.0, ColorRef::BLACK);
    cfg_left.side = EqNumberSide::Left;
    let left_res = layout_numbered_equation("E = m c^2", "(1)", &cfg_left);
    assert!(!left_res.tag_dropped_below);
    assert!((left_res.tag_x - 0.0).abs() < 1e-6);

    // Overflow drop-down: unbreakable wide fraction in a narrow column drops tag below
    let cfg_narrow = NumberedEquationConfig::new(110.0, 16.0, ColorRef::BLACK);
    let wide_atomic = "{alpha + beta + gamma + delta + epsilon} over {omega + theta}";
    let dropped = layout_numbered_equation(wide_atomic, "(4.12)", &cfg_narrow);
    assert!(
        dropped.tag_dropped_below,
        "Wide unbreakable equation in narrow column must drop tag below"
    );
    assert!(
        dropped.tag_baseline_y > dropped.broken.total_height_px,
        "Dropped tag baseline ({}) must lie below equation height ({})",
        dropped.tag_baseline_y,
        dropped.broken.total_height_px
    );
}

// ---------------------------------------------------------------------------
// 4. Bilingual Korean & English Math-to-Speech Accessibility Tests
// ---------------------------------------------------------------------------

#[test]
fn speech_pythagorean_circle_exact_ko_and_en() {
    let ko = equation_to_speech("x^2 + y^2 = r^2", SpeechLocale::Ko);
    let en = equation_to_speech("x^2 + y^2 = r^2", SpeechLocale::En);

    assert_eq!(ko, "엑스 제곱 더하기 와이 제곱은 알 제곱");
    assert_eq!(en, "x squared plus y squared equals r squared");
}

#[test]
fn speech_quadratic_formula_fractions_roots_and_unary_minus() {
    let script = "x = {-b +- sqrt{b^2 - 4ac}} over {2a}";
    let ko = equation_to_speech(script, SpeechLocale::Ko);
    let en = equation_to_speech(script, SpeechLocale::En);

    assert!(ko.starts_with("엑스는 분자"), "ko={ko}");
    assert!(ko.contains("마이너스 비"), "ko={ko}");
    assert!(ko.contains("플러스 마이너스"), "ko={ko}");
    assert!(ko.contains("제곱근 비 제곱 빼기 사 에이 씨"), "ko={ko}");
    assert!(ko.contains("나누기 분모 이 에이"), "ko={ko}");

    assert!(en.starts_with("x equals fraction"), "en={en}");
    assert!(en.contains("negative b plus or minus"), "en={en}");
    assert!(
        en.contains("square root of b squared minus 4 a c"),
        "en={en}"
    );
    assert!(en.ends_with("over 2 a"), "en={en}");
}

#[test]
fn speech_integrals_summations_and_limits_ko_and_en() {
    let int_ko = equation_to_speech("INT FROM 0 TO inf e^{-x^2} dx", SpeechLocale::Ko);
    let int_en = equation_to_speech("INT FROM 0 TO inf e^{-x^2} dx", SpeechLocale::En);

    assert!(
        int_ko.contains("적분 영 부터 무한대 까지"),
        "int_ko={int_ko}"
    );
    assert!(int_ko.contains("디 엑스"), "int_ko={int_ko}");
    assert!(
        int_en.contains("integral from 0 to infinity"),
        "int_en={int_en}"
    );
    assert!(int_en.contains("negative x squared"), "int_en={int_en}");

    let sum_ko = equation_to_speech("SUM FROM {i=1} TO n i^2", SpeechLocale::Ko);
    let sum_en = equation_to_speech("SUM FROM {i=1} TO n i^2", SpeechLocale::En);
    assert!(
        sum_ko.contains("합 아이는 일 부터 엔 까지"),
        "sum_ko={sum_ko}"
    );
    assert!(
        sum_en.contains("sum from i equals 1 to n i squared"),
        "sum_en={sum_en}"
    );
}

#[test]
fn speech_matrices_cases_nth_roots_and_greek_letters() {
    let mat_ko = equation_to_speech("MATRIX { a & b # c & d }", SpeechLocale::Ko);
    let mat_en = equation_to_speech("MATRIX { a & b # c & d }", SpeechLocale::En);
    assert!(mat_ko.contains("2행 2열 행렬"), "mat_ko={mat_ko}");
    assert!(mat_ko.contains("1행 에이, 비"), "mat_ko={mat_ko}");
    assert!(mat_ko.contains("2행 씨, 디"), "mat_ko={mat_ko}");
    assert!(mat_en.contains("2 by 2 matrix"), "mat_en={mat_en}");
    assert!(mat_en.contains("row 1: a, b"), "mat_en={mat_en}");
    assert!(mat_en.contains("row 2: c, d"), "mat_en={mat_en}");

    let greek_ko = equation_to_speech("alpha + beta = gamma", SpeechLocale::Ko);
    let greek_en = equation_to_speech("alpha + beta = gamma", SpeechLocale::En);
    assert_eq!(greek_ko, "알파 더하기 베타는 감마");
    assert_eq!(greek_en, "alpha plus beta equals gamma");

    let cube_ko = equation_to_speech("ROOT 3 OF x", SpeechLocale::Ko);
    let cube_en = equation_to_speech("ROOT 3 OF x", SpeechLocale::En);
    assert_eq!(cube_ko, "세제곱근 엑스");
    assert_eq!(cube_en, "cube root of x");
}

#[test]
fn speech_delimiters_decorations_and_pdf_ua_aria_bundle() {
    let abs_ko = equation_to_speech("LEFT | x - y RIGHT |", SpeechLocale::Ko);
    let abs_en = equation_to_speech("LEFT | x - y RIGHT |", SpeechLocale::En);
    assert_eq!(abs_ko, "절댓값 엑스 빼기 와이");
    assert_eq!(abs_en, "absolute value of x minus y");

    let vec_ko = equation_to_speech("VEC F = m a", SpeechLocale::Ko);
    let vec_en = equation_to_speech("VEC F = m a", SpeechLocale::En);
    assert_eq!(vec_ko, "벡터 에프는 엠 에이");
    assert_eq!(vec_en, "vector F equals m a");

    let attrs = equation_accessibility_attrs("sin theta = y over r", SpeechLocale::Ko);
    assert_eq!(attrs.locale, SpeechLocale::Ko);
    assert_eq!(attrs.pdf_ua_alt, attrs.aria_label);
    assert!(attrs.pdf_ua_alt.contains("사인 세타는"));
    assert!(attrs.pdf_ua_alt.contains("분자 와이 나누기 분모 알"));

    // Direct AST node_to_speech matches script-based entry point
    let ast: EqNode = parse_equation("x^3 + 1");
    assert_eq!(node_to_speech(&ast, SpeechLocale::En), "x cubed plus 1");
    assert_eq!(
        node_to_speech(&ast, SpeechLocale::Ko),
        "엑스 세제곱 더하기 일"
    );
}

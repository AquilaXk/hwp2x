use super::*;
use crate::paint::{LayerNode, PaintCommand, PaintOp};
use crate::units::ColorRef;

#[test]
fn parses_and_lays_out_left_right_delimiters_and_atop() {
    let ast =
        parse_equation("LEFT ( n ATOP k RIGHT ) + LEFT { x OVER y RIGHT } + LEFT | z RIGHT |");
    let rendered = layout_equation(
        "LEFT ( n ATOP k RIGHT ) + LEFT [ {a} OVER {b} RIGHT ] + LEFT { x RIGHT } + LEFT | z RIGHT |",
        14.0,
        ColorRef::BLACK,
    );
    assert!(rendered.width > 80.0);
    assert!(rendered.height > 20.0);
    let stroke_paths = rendered
        .ops
        .iter()
        .filter(|op| matches!(op, PaintOp::StrokePath { .. }))
        .count();
    assert!(
        stroke_paths >= 6,
        "Expected vector delimiter paths, got {stroke_paths}"
    );
    assert!(matches!(ast, EqNode::Row(_)));
}

#[test]
fn stacked_from_to_limits_place_to_above_and_from_below() {
    let ast = parse_equation("SUM FROM {i=1} TO n x_i");
    if let EqNode::Row(items) = &ast {
        assert!(matches!(items[0], EqNode::Limits { .. }));
    } else {
        panic!("Expected Row starting with Limits, got {ast:?}");
    }

    let box_sum = layout_equation("SUM FROM {i=1} TO n", 16.0, ColorRef::BLACK);
    let mut y_to = None;
    let mut y_op = None;
    let mut y_from = None;
    for op in &box_sum.ops {
        if let PaintOp::TextRun { y, text, .. } = op {
            if text == "n" {
                y_to = Some(*y);
            } else if text == "∑" {
                y_op = Some(*y);
            } else if text == "i" {
                y_from = Some(*y);
            }
        }
    }
    assert!(y_to.unwrap() < y_op.unwrap(), "TO limit must be above SUM");
    assert!(
        y_op.unwrap() < y_from.unwrap(),
        "FROM limit must be below SUM"
    );

    // PROD, INT, LIM also parse as Limits
    assert!(matches!(
        parse_equation("PROD FROM {k=1} TO m"),
        EqNode::Limits { .. }
    ));
    assert!(matches!(
        parse_equation("INT FROM 0 TO inf"),
        EqNode::Limits { .. }
    ));
    assert!(matches!(
        parse_equation("LIM FROM {x -> 0}"),
        EqNode::Limits { .. }
    ));
}

#[test]
fn cases_draws_left_curly_brace_and_longdiv_draws_bracket() {
    let cases_ast = parse_equation("CASES { x & x >= 0 # -x & x < 0 }");
    assert!(matches!(
        cases_ast,
        EqNode::Matrix {
            kind: MatrixKind::Cases,
            ..
        }
    ));
    let cases_box = layout_equation("CASES { x & x >= 0 # -x & x < 0 }", 14.0, ColorRef::BLACK);
    assert!(
        cases_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );

    let ld_ast = parse_equation("LONGDIV {x+1} {x^2 + 2x + 1}");
    assert!(matches!(ld_ast, EqNode::LongDiv(_, _)));
    let ld_box = layout_equation("LONGDIV {x+1} {x^2 + 2x + 1}", 14.0, ColorRef::BLACK);
    assert!(
        ld_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );
}

#[test]
fn all_decorations_and_font_modifiers_render() {
    let decos = [
        "HAT x",
        "BAR x",
        "VEC v",
        "TILDE a",
        "DOT x",
        "DDOT x",
        "UNDER {x+y}",
        "UNDERLINE {x+y}",
        "OVERLINE {AB}",
        "BOX {E=mc^2}",
        "CHECK c",
        "ACUTE e",
        "GRAVE a",
        "BREVE u",
        "ARCH {AB}",
        "DYAD T",
        "CANCEL {x+1}",
        "STRIKE {y}",
        "PRIME f",
        "DPRIME f",
        "TPRIME f",
    ];
    for expr in decos {
        let ast = parse_equation(expr);
        assert!(
            matches!(ast, EqNode::Decorated { .. }),
            "Failed to parse decoration: {expr}"
        );
        let laid = layout_equation(expr, 14.0, ColorRef::BLACK);
        assert!(
            laid.ops.len() >= 2,
            "Decoration {expr} should emit body + decoration ops"
        );
    }

    let bold_box = layout_equation("BOLD x", 14.0, ColorRef::BLACK);
    assert!(
        bold_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::TextRun { bold: true, .. }))
    );

    let rm_box = layout_equation("RM x", 14.0, ColorRef::BLACK);
    assert!(
        rm_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::TextRun { italic: false, .. }))
    );

    let it_box = layout_equation("IT {123}", 14.0, ColorRef::BLACK);
    assert!(
        it_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::TextRun { italic: true, .. }))
    );
}

#[test]
fn all_eight_font_styles_including_blackboard_cal_frak_sans_mono() {
    let bb = layout_equation("BB {R Z N Q C}", 14.0, ColorRef::BLACK);
    let texts: String = bb
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.contains('ℝ'));
    assert!(texts.contains('ℤ'));
    assert!(texts.contains('ℕ'));
    assert!(texts.contains('ℚ'));
    assert!(texts.contains('ℂ'));

    let cal = layout_equation("CAL {F L}", 14.0, ColorRef::BLACK);
    let cal_texts: String = cal
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(cal_texts.contains('ℱ'));
    assert!(cal_texts.contains('ℒ'));

    let frak = layout_equation("FRAK {R I Z}", 14.0, ColorRef::BLACK);
    let frak_texts: String = frak
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(frak_texts.contains('ℜ'));
    assert!(frak_texts.contains('ℑ'));
    assert!(frak_texts.contains('ℨ'));

    let sf = layout_equation("SF {abc}", 14.0, ColorRef::BLACK);
    assert!(sf.ops.iter().any(|op| matches!(
        op,
        PaintOp::TextRun { font_family, .. } if font_family.contains("Sans")
    )));

    let tt = layout_equation("TT {code}", 14.0, ColorRef::BLACK);
    assert!(tt.ops.iter().any(|op| matches!(
        op,
        PaintOp::TextRun { font_family, .. } if font_family.contains("Mono")
    )));
}

#[test]
fn binom_choose_prescripts_and_rel_buildrel_overset_underset() {
    let choose_ast = parse_equation("n CHOOSE k");
    assert!(matches!(choose_ast, EqNode::Binom(_, _)));
    let binom_box = layout_equation("BINOM {n} {k}", 14.0, ColorRef::BLACK);
    assert!(
        binom_box
            .ops
            .iter()
            .filter(|op| matches!(op, PaintOp::StrokePath { .. }))
            .count()
            >= 2
    );

    // Pre-scripts (isotope notation: both postfix and prefix forms)
    let iso_post = parse_equation("C LSUB {6} LSUP {12}");
    assert!(matches!(iso_post, EqNode::PreScript { .. }));
    let iso_box = layout_equation("C LSUB {6} LSUP {12}", 14.0, ColorRef::BLACK);
    let mut x_pre = None;
    let mut x_base = None;
    for op in &iso_box.ops {
        if let PaintOp::TextRun { x, text, .. } = op {
            if text == "12" {
                x_pre = Some(*x);
            } else if text == "C" {
                x_base = Some(*x);
            }
        }
    }
    assert!(
        x_pre.unwrap() < x_base.unwrap(),
        "LSUP pre-script must lie to the left of base atom"
    );

    let iso_pre = parse_equation("LSUB {92} LSUP {235} U");
    assert!(matches!(
        iso_pre,
        EqNode::PreScript {
            lsub: Some(_),
            lsup: Some(_),
            ..
        }
    ));

    // Bounded termination at MAX_PARSE_DEPTH - 1 (no infinite loop on odd-depth SQRT nesting)
    let deep_sqrt = format!("{}1{}", "SQRT { ".repeat(200), " }".repeat(200));
    let deep_box = layout_equation(&deep_sqrt, 14.0, ColorRef::BLACK);
    assert!(deep_box.width.is_finite() && deep_box.height.is_finite());

    // REL / BUILDREL / OVERSET / UNDERSET with extensible arrow
    let rel_ast = parse_equation("REL -> {catalyst} {heat}");
    assert!(matches!(rel_ast, EqNode::Rel { .. }));
    let rel_box = layout_equation("REL -> {catalyst} {heat}", 14.0, ColorRef::BLACK);
    assert!(
        rel_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokeLine { .. })),
        "Wide annotation over arrow should draw extensible vector arrow"
    );

    assert!(matches!(
        parse_equation("BUILDREL -> {f}"),
        EqNode::Rel { .. }
    ));
    assert!(matches!(
        parse_equation("\\overset{def}{=}"),
        EqNode::Rel { .. }
    ));
    assert!(matches!(
        parse_equation("\\underset{x \\to 0}{\\lim}"),
        EqNode::Rel { .. }
    ));
}

#[test]
fn eqalign_cmatrix_piles_ladder_and_benzene() {
    let eq_ast = parse_equation("EQALIGN { a + b & = c # d & = e + f }");
    assert!(matches!(
        eq_ast,
        EqNode::Matrix {
            kind: MatrixKind::EqAlign,
            ..
        }
    ));
    let eq_box = layout_equation(
        "EQALIGN { a + b & = c # d & = e + f }",
        14.0,
        ColorRef::BLACK,
    );
    assert!(eq_box.width > 40.0 && eq_box.height > 20.0);

    let cm_ast = parse_equation("CMATRIX { 1 & 0 # 0 & 1 }");
    assert!(matches!(
        cm_ast,
        EqNode::Matrix {
            kind: MatrixKind::Brace,
            ..
        }
    ));
    let cm_box = layout_equation("CMATRIX { 1 & 0 # 0 & 1 }", 14.0, ColorRef::BLACK);
    assert!(
        cm_box
            .ops
            .iter()
            .filter(|op| matches!(op, PaintOp::StrokePath { .. }))
            .count()
            >= 2
    );

    assert!(matches!(
        parse_equation("LPILE { x # y + z }"),
        EqNode::AlignedPile {
            align: PileAlign::Left,
            ..
        }
    ));
    assert!(matches!(
        parse_equation("RPILE { x # y + z }"),
        EqNode::AlignedPile {
            align: PileAlign::Right,
            ..
        }
    ));
    assert!(matches!(
        parse_equation("COL { a # b # c }"),
        EqNode::AlignedPile {
            align: PileAlign::Center,
            ..
        }
    ));

    // LADDER and SLADDER
    let lad_ast = parse_equation("LADDER { 2 & 12 & 18 # 3 & 6 & 9 # & 2 & 3 }");
    assert!(matches!(
        lad_ast,
        EqNode::Ladder {
            synthetic: false,
            ..
        }
    ));
    let lad_box = layout_equation(
        "LADDER { 2 & 12 & 18 # 3 & 6 & 9 # & 2 & 3 }",
        14.0,
        ColorRef::BLACK,
    );
    assert!(
        lad_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );

    let slad_box = layout_equation(
        "SLADDER { 2 & 1 & -3 & 2 # & & 2 & -2 # & 1 & -1 & 0 }",
        14.0,
        ColorRef::BLACK,
    );
    assert!(
        slad_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokeLine { .. }))
    );

    // BENZENE ring (alternating double bonds + substituents + circle style)
    let benz_ast = parse_equation("BENZENE { 1 = OH # 4 = CH_3 }");
    assert!(matches!(benz_ast, EqNode::Benzene { .. }));
    let benz_box = layout_equation("BENZENE { 1 = OH # 4 = CH_3 }", 14.0, ColorRef::BLACK);
    // Hexagon outer StrokePath + 3 inner alternating double bonds + 2 substituent bonds
    let stroke_lines = benz_box
        .ops
        .iter()
        .filter(|op| matches!(op, PaintOp::StrokeLine { .. }))
        .count();
    assert!(
        stroke_lines >= 5,
        "Expected 3 double bonds + 2 substituent bonds, got {stroke_lines}"
    );
    assert!(
        benz_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );

    let benz_circle = layout_equation("BENZENE { CIRCLE }", 14.0, ColorRef::BLACK);
    assert!(
        benz_circle
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::DrawEllipse { .. }))
    );
}

#[test]
fn color_scale_phantom_space_and_extensible_floor_ceil_delimiters() {
    let col_box = layout_equation("COLOR {RED} {x + y}", 14.0, ColorRef::BLACK);
    assert!(col_box.ops.iter().all(|op| match op {
        PaintOp::TextRun { color, .. } => *color == ColorRef::rgb(220, 38, 38),
        _ => true,
    }));

    let rgb_box = layout_equation("COLOR {10, 20, 30} {z}", 14.0, ColorRef::BLACK);
    assert!(rgb_box.ops.iter().any(|op| matches!(
        op,
        PaintOp::TextRun { color, .. } if *color == ColorRef::rgb(10, 20, 30)
    )));

    let big_box = layout_equation("SCALE {200} {x}", 14.0, ColorRef::BLACK);
    let norm_box = layout_equation("x", 14.0, ColorRef::BLACK);
    assert!(big_box.height > norm_box.height * 1.5);

    // PHANTOM reserves exact size while emitting zero ops
    let ph_box = layout_equation("PHANTOM {x^2 + y^2}", 14.0, ColorRef::BLACK);
    let real_box = layout_equation("x^2 + y^2", 14.0, ColorRef::BLACK);
    assert!(ph_box.ops.is_empty());
    assert!((ph_box.width - real_box.width).abs() < 1e-6);
    assert!((ph_box.height - real_box.height).abs() < 1e-6);

    let hph = layout_equation("HPHANTOM {abc}", 14.0, ColorRef::BLACK);
    assert!(hph.ops.is_empty() && hph.width > 10.0 && hph.height == 0.0);

    let vph = layout_equation("VPHANTOM {a OVER b}", 14.0, ColorRef::BLACK);
    assert!(vph.ops.is_empty() && vph.width == 0.0 && vph.height > 20.0);

    // Spacing commands
    let sp = layout_equation("a ~ b ` c SPACE d QUAD e", 14.0, ColorRef::BLACK);
    assert!(sp.width > 50.0);

    // Extensible floor, ceiling, double-vert, angle, invisible `.`
    let delims = layout_equation(
        "LEFT lfloor {x OVER y} RIGHT rfloor + LEFT lceil z RIGHT rceil + LEFT || v RIGHT || + LEFT langle u , v RIGHT rangle + LEFT ( a RIGHT .",
        14.0,
        ColorRef::BLACK,
    );
    assert!(delims.width > 100.0);
    assert!(delims.height > 24.0);
}

#[test]
fn full_symbol_catalog_roman_functions_integrals_and_depth_guard() {
    let required_symbols = [
        ("alpha", "α"),
        ("varphi", "φ"),
        ("varepsilon", "ε"),
        ("vartheta", "ϑ"),
        ("varpi", "ϖ"),
        ("varrho", "ϱ"),
        ("varsigma", "ς"),
        ("Gamma", "Γ"),
        ("Omega", "Ω"),
        ("int", "∫"),
        ("dint", "∬"),
        ("tint", "∭"),
        ("oint", "∮"),
        ("odint", "∯"),
        ("otint", "∰"),
        ("sum", "∑"),
        ("prod", "∏"),
        ("coprod", "∐"),
        ("bigcup", "⋃"),
        ("bigcap", "⋂"),
        ("bigsqcup", "⨆"),
        ("bigoplus", "⨁"),
        ("bigotimes", "⨂"),
        ("inf", "∞"),
        ("partial", "∂"),
        ("nabla", "∇"),
        ("pm", "±"),
        ("mp", "∓"),
        ("times", "×"),
        ("cdot", "·"),
        ("div", "÷"),
        ("le", "≤"),
        ("ge", "≥"),
        ("ne", "≠"),
        ("approx", "≈"),
        ("equiv", "≡"),
        ("sim", "∼"),
        ("cong", "≅"),
        ("propto", "∝"),
        ("perp", "⊥"),
        ("parallel", "∥"),
        ("angle", "∠"),
        ("triangle", "△"),
        ("deg", "°"),
        ("aleph", "ℵ"),
        ("hbar", "ℏ"),
        ("ell", "ℓ"),
        ("wp", "℘"),
        ("Re", "ℜ"),
        ("Im", "ℑ"),
        ("forall", "∀"),
        ("exists", "∃"),
        ("in", "∈"),
        ("notin", "∉"),
        ("subset", "⊂"),
        ("supset", "⊃"),
        ("subseteq", "⊆"),
        ("supseteq", "⊇"),
        ("emptyset", "∅"),
        ("therefore", "∴"),
        ("because", "∵"),
        ("ldots", "…"),
        ("cdots", "⋯"),
        ("vdots", "⋮"),
        ("ddots", "⋱"),
        ("->", "→"),
        ("<-", "←"),
        ("<->", "↔"),
        ("=>", "⇒"),
        ("<=>", "⇔"),
    ];
    for (kw, expected) in required_symbols {
        assert_eq!(
            lookup_math_symbol(kw),
            Some(expected),
            "Symbol mismatch for `{kw}`"
        );
    }

    // Upright Roman trig & calculus functions
    for func in [
        "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh",
        "tanh", "log", "ln", "exp", "det", "gcd", "max", "min",
    ] {
        let bx = layout_equation(func, 14.0, ColorRef::BLACK);
        assert!(
            bx.ops.iter().any(
                |op| matches!(op, PaintOp::TextRun { text, italic: false, .. } if text == func)
            ),
            "Function `{func}` must render upright Roman"
        );
    }

    // Integrals with `_`/`^` attach side scripts (`SubSup`), whereas `FROM`/`TO` uses `Limits`
    assert!(matches!(
        parse_equation("INT_0^1 x dx"),
        EqNode::Row(ref v) if matches!(v[0], EqNode::SubSup { .. })
    ));

    // Recursion depth guard must not stack-overflow on deeply nested braces
    let deep = "{".repeat(200) + "x" + &"}".repeat(200);
    let _ast = parse_equation(&deep);
    let deep_box = layout_equation(&deep, 14.0, ColorRef::BLACK);
    assert!(deep_box.width > 0.0);

    // Paint IR v2 emission
    let (bx, cmds) = render_equation_to_paint("{a+b} OVER c", 10.0, 20.0, 14.0, ColorRef::BLACK);
    assert!(bx.width > 10.0);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::DrawText { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );

    let (_, layer) = layout_equation_to_layer("x^2 + y^2", 0.0, 0.0, 14.0, ColorRef::BLACK);
    assert!(matches!(layer, LayerNode::Group { .. }));
}

#[test]
fn overbrace_and_underbrace_draw_curly_braces_and_position_annotations() {
    let over_ast = parse_equation("OVERBRACE {x + y + z} ^ {3}");
    assert!(matches!(
        over_ast,
        EqNode::BraceAnnotation {
            over: true,
            annotation: Some(_),
            ..
        }
    ));
    let over_box = layout_equation("OVERBRACE {x + y + z} ^ {3}", 14.0, ColorRef::BLACK);
    assert!(
        over_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. })),
        "OVERBRACE must draw a cubic-Bezier horizontal curly brace"
    );
    let mut y_ann = None;
    let mut y_body = None;
    for op in &over_box.ops {
        if let PaintOp::TextRun { y, text, .. } = op {
            if text == "3" {
                y_ann = Some(*y);
            } else if text == "x" {
                y_body = Some(*y);
            }
        }
    }
    assert!(
        y_ann.unwrap() < y_body.unwrap(),
        "OVERBRACE annotation must be placed above body"
    );

    let under_ast = parse_equation("\\underbrace{a + b + c}_{n}");
    assert!(matches!(
        under_ast,
        EqNode::BraceAnnotation {
            over: false,
            annotation: Some(_),
            ..
        }
    ));
    let under_box = layout_equation("\\underbrace{a + b + c}_{n}", 14.0, ColorRef::BLACK);
    let mut uy_ann = None;
    let mut uy_body = None;
    for op in &under_box.ops {
        if let PaintOp::TextRun { y, text, .. } = op {
            if text == "n" {
                uy_ann = Some(*y);
            } else if text == "a" {
                uy_body = Some(*y);
            }
        }
    }
    assert!(
        uy_ann.unwrap() > uy_body.unwrap(),
        "UNDERBRACE annotation must be placed below body"
    );
}

#[test]
fn extensible_labeled_arrows_xarrow_xrightarrow_xleftarrow() {
    let xr_ast = parse_equation("\\xrightarrow[cool]{catalyst + heat}");
    assert!(matches!(
        xr_ast,
        EqNode::ExtArrow {
            dir: ExtArrowDir::Right,
            over: Some(_),
            under: Some(_),
        }
    ));
    let xr_box = layout_equation(
        "\\xrightarrow[cool]{catalyst + heat}",
        14.0,
        ColorRef::BLACK,
    );
    let short_box = layout_equation("XRIGHTARROW {f}", 14.0, ColorRef::BLACK);
    assert!(
        xr_box.width > short_box.width * 1.8,
        "Extensible arrow must stretch to accommodate wide labels ({} vs {})",
        xr_box.width,
        short_box.width
    );
    assert!(
        xr_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokeLine { .. }))
    );
    assert!(
        xr_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );

    let xl_ast = parse_equation("XLEFTARROW {g} {h}");
    assert!(matches!(
        xl_ast,
        EqNode::ExtArrow {
            dir: ExtArrowDir::Left,
            over: Some(_),
            under: Some(_),
        }
    ));

    let xboth = layout_equation("XARROW <-> {forward} {reverse}", 14.0, ColorRef::BLACK);
    let heads = xboth
        .ops
        .iter()
        .filter(|op| matches!(op, PaintOp::StrokePath { .. }))
        .count();
    assert_eq!(
        heads, 2,
        "Bidirectional XARROW <-> must emit two arrowheads"
    );
}

#[test]
fn matrix_per_column_alignment_and_eqalign_numbering() {
    let mat_ast = parse_equation("MATRIX [lcr] { a & b & c # longleft & mid & longright }");
    if let EqNode::Matrix { col_aligns, .. } = &mat_ast {
        assert_eq!(
            col_aligns,
            &[
                MatrixColAlign::Left,
                MatrixColAlign::Center,
                MatrixColAlign::Right
            ]
        );
    } else {
        panic!("Expected Matrix, got {mat_ast:?}");
    }

    let mat_box = layout_equation(
        "MATRIX [lcr] { a & b & c # longleft & mediummid & longright }",
        14.0,
        ColorRef::BLACK,
    );
    let find_x = |needle: &str| -> f64 {
        mat_box
            .ops
            .iter()
            .find_map(|op| match op {
                PaintOp::TextRun { x, text, .. } if text == needle => Some(*x),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing `{needle}`"))
    };
    // Column 0 (left-aligned): `a` and `longleft` share the same left x.
    assert!((find_x("a") - find_x("longleft")).abs() < 1e-6);
    // Column 1 (centered): `b` starts to the right of `mediummid`.
    assert!(find_x("b") > find_x("mediummid") + 5.0);
    // Column 2 (right-aligned): `c` starts well to the right of `longright`.
    assert!(find_x("c") > find_x("longright") + 15.0);

    // LaTeX \begin{array}{lcr}
    let arr_ast = parse_equation("\\begin{array}{lcr} 1 & 2 & 3 \\end{array}");
    if let EqNode::Matrix { col_aligns, .. } = &arr_ast {
        assert_eq!(col_aligns.len(), 3);
    } else {
        panic!("Expected Matrix for array");
    }

    // Multi-line EQALIGN automatic numbering `(1)`, `(2)` + `\notag` + explicit `TAG`
    let eq_box = layout_equation(
        "EQALIGNN { a & = b # c & = d \\notag # e & = f # g & = h TAG {4a} }",
        14.0,
        ColorRef::BLACK,
    );
    let texts: Vec<&str> = eq_box
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"(1)"), "missing (1) in {texts:?}");
    assert!(texts.contains(&"(2)"), "missing (2) in {texts:?}");
    assert!(texts.contains(&"(4a)"), "missing (4a) in {texts:?}");
    assert!(!texts.contains(&"(3)"), "notag row must not advance to (3)");
}

#[test]
fn chemical_ring_primitives_ring_hexagon_cyclo() {
    let hex_ast = parse_equation("HEXAGON { 1 = OH # 4 = NO_2 }");
    assert!(matches!(
        hex_ast,
        EqNode::ChemRing {
            sides: 6,
            style: ChemRingStyle::Plain,
            ..
        }
    ));
    let hex_box = layout_equation("HEXAGON { 1 = OH # 4 = NO_2 }", 14.0, ColorRef::BLACK);
    assert!(
        hex_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );

    let cyclo5 = parse_equation("CYCLO { 5 # DOUBLE # 1 = O }");
    assert!(matches!(
        cyclo5,
        EqNode::ChemRing {
            sides: 5,
            style: ChemRingStyle::AlternatingBonds,
            ..
        }
    ));
    let c5_box = layout_equation("CYCLO { 5 # DOUBLE # 1 = O }", 14.0, ColorRef::BLACK);
    assert!(c5_box.width > 20.0 && c5_box.height > 20.0);

    let ring_circle = layout_equation("RING { CIRCLE # 1 = CH_3 }", 14.0, ColorRef::BLACK);
    assert!(
        ring_circle
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::DrawEllipse { .. }))
    );
}

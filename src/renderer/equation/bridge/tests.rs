use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::paint::{PaintOp, PathVerb};
use crate::renderer::equation::{EqNode, MatrixKind, parse_equation};
use crate::units::ColorRef;

// ============================================================================
// 1. Bidirectional Hancom EqEdit v6.0 <-> LaTeX Tests
// ============================================================================

#[test]
fn quadratic_formula_eqedit_latex_round_trip() {
    let eq = "x = {-b +- SQRT {b^2 - 4ac}} OVER {2a}";
    let latex = eqedit_to_latex(eq);
    assert!(latex.contains("\\frac"), "expected \\frac, got: {latex}");
    assert!(latex.contains("\\pm"), "expected \\pm, got: {latex}");
    assert!(latex.contains("\\sqrt"), "expected \\sqrt, got: {latex}");

    let back = latex_to_eqedit(&latex);
    assert!(back.contains("OVER"), "expected OVER, got: {back}");
    assert!(back.contains("SQRT"), "expected SQRT, got: {back}");
    assert!(back.contains("+-"), "expected +-, got: {back}");

    // Re-exporting the round-tripped EqEdit produces valid canonical LaTeX again
    let latex2 = eqedit_to_latex(&back);
    assert!(latex2.contains("\\frac"));
    assert!(latex2.contains("\\sqrt"));
}

#[test]
fn calculus_integrals_sums_products_limits_latex_round_trip() {
    let cases = [
        ("SUM FROM {i=1} TO n i^2", "\\sum", "SUM"),
        ("PROD FROM {k=1} TO m a_k", "\\prod", "PROD"),
        ("INT FROM 0 TO inf e^{-x^2} dx", "\\int", "INT"),
        ("DINT FROM D f(x,y) dA", "\\iint", "DINT"),
        ("TINT FROM V rho dV", "\\iiint", "TINT"),
        ("OINT FROM C F cdot dr", "\\oint", "OINT"),
        ("LIM FROM {x -> 0} {sin x} OVER x", "\\lim", "lim"),
    ];
    for (eq, expected_latex, expected_eq_kw) in cases {
        let latex = eqedit_to_latex(eq);
        assert!(
            latex.contains(expected_latex),
            "eq `{eq}` -> latex `{latex}` missing `{expected_latex}`"
        );
        let back = latex_to_eqedit(&latex);
        assert!(
            back.contains(expected_eq_kw),
            "latex `{latex}` -> eq `{back}` missing `{expected_eq_kw}`"
        );
    }
}

#[test]
fn fractions_atop_binomials_and_roots_round_trip() {
    let latex_binom = eqedit_to_latex("{n} CHOOSE {k}");
    assert_eq!(latex_binom, "\\binom{n}{k}");
    assert_eq!(latex_to_eqedit("\\binom{n}{k}"), "{n} CHOOSE {k}");

    let latex_atop = eqedit_to_latex("{n} ATOP {k}");
    assert!(latex_atop.contains("\\genfrac"));
    assert_eq!(latex_to_eqedit(&latex_atop), "{n} ATOP {k}");
    assert_eq!(latex_to_eqedit("{a \\atop b}"), "{a} ATOP {b}");

    let latex_root = eqedit_to_latex("ROOT 3 OF {x^2 + 1}");
    assert!(latex_root.contains("\\sqrt[3]"), "got: {latex_root}");
    let back_root = latex_to_eqedit(&latex_root);
    assert!(back_root.contains("ROOT {3} OF"), "got: {back_root}");

    // dfrac and tfrac parsing
    assert_eq!(latex_to_eqedit("\\dfrac{a+b}{c}"), "{a + b} OVER {c}");
    assert!(latex_to_eqedit("\\tfrac{1}{2}").contains("OVER"));
}

#[test]
fn matrices_cases_eqalign_piles_and_array_round_trip() {
    let cases = [
        ("MATRIX { a & b # c & d }", "\\begin{matrix}", "MATRIX"),
        ("PMATRIX { 1 & 0 # 0 & 1 }", "\\begin{pmatrix}", "PMATRIX"),
        ("BMATRIX { a & b # c & d }", "\\begin{bmatrix}", "BMATRIX"),
        ("CMATRIX { x # y }", "\\begin{Bmatrix}", "CMATRIX"),
        ("DMATRIX { a & b # c & d }", "\\begin{vmatrix}", "DMATRIX"),
        (
            "CASES { x & x >= 0 # -x & x < 0 }",
            "\\begin{cases}",
            "CASES",
        ),
        (
            "EQALIGN { a &= b + c # &= d }",
            "\\begin{aligned}",
            "EQALIGN",
        ),
        ("EQALIGNN { x &= 1 # y &= 2 }", "\\begin{align}", "EQALIGNN"),
        ("PILE { a # b # c }", "\\begin{gathered}", "PILE"),
        ("LPILE { a # b }", "\\begin{array}{l}", "LPILE"),
        ("RPILE { a # b }", "\\begin{array}{r}", "RPILE"),
    ];
    for (eq, expected_env, expected_kw) in cases {
        let latex = eqedit_to_latex(eq);
        assert!(
            latex.contains(expected_env),
            "eq `{eq}` -> latex `{latex}` missing `{expected_env}`"
        );
        let back = latex_to_eqedit(&latex);
        assert!(
            back.contains(expected_kw),
            "latex `{latex}` -> eq `{back}` missing `{expected_kw}`"
        );
    }

    // Vmatrix (double bars) and multi-column array alignment
    let vmat_eq = latex_to_eqedit("\\begin{Vmatrix} a & b \\\\ c & d \\end{Vmatrix}");
    assert!(vmat_eq.contains("LEFT ||") && vmat_eq.contains("RIGHT ||"));
    let arr_eq = latex_to_eqedit("\\begin{array}{lcr} a & b & c \\\\ d & e & f \\end{array}");
    assert!(arr_eq.contains("MATRIX [lcr]"), "got: {arr_eq}");
}

#[test]
fn prescripts_overbrace_underbrace_relations_and_ext_arrows_round_trip() {
    // Isotope prescript
    let pre_latex = eqedit_to_latex("LSUB 6 LSUP {14} C");
    assert_eq!(pre_latex, "{}_{6}^{14}C");
    let pre_back = latex_to_eqedit(&pre_latex);
    assert_eq!(pre_back, "LSUB {6} LSUP {14} C");
    assert_eq!(
        latex_to_eqedit("\\prescript{238}{92}{U}"),
        "LSUB {92} LSUP {238} U"
    );

    // Overbrace & Underbrace
    let ob_latex = eqedit_to_latex("OVERBRACE {a + b + c}^{3}");
    assert_eq!(ob_latex, "\\overbrace{a + b + c}^{3}");
    assert_eq!(latex_to_eqedit(&ob_latex), "OVERBRACE {a + b + c}^{3}");

    let ub_latex = eqedit_to_latex("UNDERBRACE {x_1 + cdots + x_n}_{n}");
    assert!(ub_latex.contains("\\underbrace{"));
    assert!(ub_latex.ends_with("_{n}"));
    let ub_back = latex_to_eqedit(&ub_latex);
    assert!(ub_back.starts_with("UNDERBRACE {") && ub_back.ends_with("_{n}"));

    // Stacked relations: \overset, \underset, \stackrel, REL
    let rel_latex = eqedit_to_latex("REL {=} {\"def\"} {?}");
    assert!(rel_latex.contains("\\overset{\\text{def}}{\\underset{?}{=}}"));
    let rel_back = latex_to_eqedit(&rel_latex);
    assert!(
        rel_back.contains("REL {=} {\"def\"} {?}"),
        "got: {rel_back}"
    );
    assert_eq!(
        latex_to_eqedit("\\stackrel{\\text{def}}{=}"),
        "BUILDREL {=} {\"def\"}"
    );

    // Extensible arrows
    let xarr_latex = eqedit_to_latex("XRIGHTARROW [T] {k}");
    assert_eq!(xarr_latex, "\\xrightarrow[T]{k}");
    let xarr_back = latex_to_eqedit(&xarr_latex);
    assert_eq!(xarr_back, "XRIGHTARROW [T] {k}");
}

#[test]
fn all_decorations_font_styles_color_phantom_and_delimiters_latex() {
    // Decorations
    let deco_pairs = [
        ("HAT x", "\\hat{x}"),
        ("BAR x", "\\bar{x}"),
        ("VEC v", "\\vec{v}"),
        ("TILDE a", "\\tilde{a}"),
        ("DOT x", "\\dot{x}"),
        ("DDOT x", "\\ddot{x}"),
        ("UNDERLINE {x+y}", "\\underline{x + y}"),
        ("OVERLINE {AB}", "\\overline{AB}"),
        ("BOX {E=mc^2}", "\\boxed{E = mc^{2}}"),
        ("CHECK c", "\\check{c}"),
        ("ACUTE e", "\\acute{e}"),
        ("GRAVE a", "\\grave{a}"),
        ("BREVE u", "\\breve{u}"),
        ("ARCH {AB}", "\\overset{\\frown}{AB}"),
        ("DYAD T", "\\overleftrightarrow{T}"),
        ("CANCEL x", "\\cancel{x}"),
    ];
    for (eq, expected_latex) in deco_pairs {
        let latex = eqedit_to_latex(eq);
        assert_eq!(latex, expected_latex, "eqedit_to_latex({eq})");
        let back = latex_to_eqedit(&latex);
        assert!(
            !back.is_empty(),
            "latex_to_eqedit({latex}) produced empty string"
        );
    }

    // All 8 font styles
    let style_pairs = [
        ("BOLD x", "\\mathbf{x}", "BOLD"),
        ("RM x", "\\mathrm{x}", "RM"),
        ("IT x", "\\mathit{x}", "IT"),
        ("SF x", "\\mathsf{x}", "SF"),
        ("TT x", "\\mathtt{x}", "TT"),
        ("CAL L", "\\mathcal{L}", "CAL"),
        ("FRAK g", "\\mathfrak{g}", "FRAK"),
        ("BB R", "\\mathbb{R}", "BB"),
    ];
    for (eq, expected_latex, expected_kw) in style_pairs {
        let latex = eqedit_to_latex(eq);
        assert_eq!(latex, expected_latex);
        let back = latex_to_eqedit(&latex);
        assert!(back.contains(expected_kw), "got: {back}");
    }

    // Color, phantom, text, delimiters
    assert_eq!(eqedit_to_latex("COLOR {RED} {x}"), "\\textcolor{red}{x}");
    assert_eq!(
        latex_to_eqedit("\\textcolor{blue}{x + 1}"),
        "COLOR {BLUE} {x + 1}"
    );
    assert_eq!(
        latex_to_eqedit("\\textcolor[HTML]{123456}{z}"),
        "COLOR {#123456} {z}"
    );
    assert_eq!(eqedit_to_latex("PHANTOM {xy}"), "\\phantom{xy}");
    assert_eq!(
        latex_to_eqedit("\\hphantom{a}\\vphantom{b}"),
        "HPHANTOM {a} VPHANTOM {b}"
    );
    assert_eq!(
        latex_to_eqedit("\\text{for all } x \\in \\mathbb{R}"),
        "\"for all \" x in BB {R}"
    );
    assert_eq!(
        eqedit_to_latex("LEFT langle x , y RIGHT rangle"),
        "\\left\\langle x, y \\right\\rangle"
    );
    assert_eq!(
        latex_to_eqedit("$$\\left\\{ x \\in \\mathbb{Z} \\middle| x > 0 \\right\\}$$"),
        "LEFT { x in BB {Z} | x > 0 RIGHT }"
    );
}

#[test]
fn latex_parser_handles_deep_nesting_without_stack_overflow() {
    let deep = format!("{}{}", "{".repeat(200), "}".repeat(200));
    let _ = latex_to_eqedit(&deep);
    let deep_frac = format!("{}x{}", "\\frac{1}{".repeat(120), "}".repeat(120));
    let _ = latex_to_eqedit(&deep_frac);
}

// ============================================================================
// 2. Bidirectional Hancom EqEdit v6.0 <-> W3C MathML 3.0 & OMML Tests
// ============================================================================

#[test]
fn mathml_block_and_inline_wrappers_and_core_elements() {
    let block = eqedit_to_mathml("x = {-b +- SQRT {b^2 - 4ac}} OVER {2a}");
    assert!(
        block.starts_with("<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"block\">")
    );
    assert!(block.ends_with("</math>"));
    assert!(block.contains("<mfrac>"));
    assert!(block.contains("<msqrt>"));
    assert!(block.contains("<msup>"));
    assert!(block.contains("<mo>±</mo>"));

    let inline = eqedit_to_mathml_inline("a^2 + b^2 = c^2");
    assert!(inline.contains("display=\"inline\""));

    let back = mathml_to_eqedit(&block).expect("valid MathML should parse");
    assert!(back.contains("OVER"), "got: {back}");
    assert!(back.contains("SQRT"), "got: {back}");
    assert!(back.contains("+-"), "got: {back}");
}

#[test]
fn mathml_mroot_argument_order_and_mmultiscripts_round_trip() {
    // W3C MathML 3.0: <mroot> takes <base> FIRST and <index> SECOND!
    let mml_root = eqedit_to_mathml("ROOT 3 OF {x + 1}");
    assert!(
        mml_root.contains("<mroot><mrow><mi>x</mi><mo>+</mo><mn>1</mn></mrow><mn>3</mn></mroot>"),
        "wrong <mroot> child order: {mml_root}"
    );
    let back_root = mathml_to_eqedit(&mml_root).unwrap();
    assert_eq!(back_root, "ROOT {3} OF {x + 1}");

    // <mmultiscripts> with <mprescripts/> and <none/>
    let mml_pre = eqedit_to_mathml("LSUB 6 LSUP {14} C");
    assert!(mml_pre.contains("<mmultiscripts>"));
    assert!(mml_pre.contains("<mprescripts/>"));
    let back_pre = mathml_to_eqedit(&mml_pre).unwrap();
    assert_eq!(back_pre, "LSUB {6} LSUP {14} C");

    let mml_pre_only_sup = eqedit_to_mathml("LSUP {14} C");
    assert!(mml_pre_only_sup.contains("<none/>"));
    assert_eq!(mathml_to_eqedit(&mml_pre_only_sup).unwrap(), "LSUP {14} C");
}

#[test]
fn mathml_matrices_cases_limits_overbrace_decorations_and_styles_round_trip() {
    // Matrix with stretchy parentheses
    let mml_pmat = eqedit_to_mathml("PMATRIX { a & b # c & d }");
    assert!(mml_pmat.contains("<mtable>"));
    assert!(mml_pmat.contains("<mtr>"));
    assert!(mml_pmat.contains("<mtd>"));
    assert!(mml_pmat.contains("<mo stretchy=\"true\">(</mo>"));
    let back_pmat = mathml_to_eqedit(&mml_pmat).unwrap();
    assert!(back_pmat.starts_with("PMATRIX"), "got: {back_pmat}");

    // Cases
    let mml_cases = eqedit_to_mathml("CASES { x & x >= 0 # -x & x < 0 }");
    let ast_cases = mathml_to_ast(&mml_cases).unwrap();
    assert!(matches!(
        ast_cases,
        EqNode::Matrix {
            kind: MatrixKind::Cases,
            ..
        }
    ));

    // Summation with munderover & definite integral with msubsup
    let mml_sum = eqedit_to_mathml("SUM FROM {i=1} TO n x_i");
    assert!(mml_sum.contains("<munderover>"));
    let back_sum = mathml_to_eqedit(&mml_sum).unwrap();
    assert!(
        back_sum.contains("SUM FROM") && back_sum.contains("TO {n}"),
        "got: {back_sum}"
    );

    let mml_int = eqedit_to_mathml("INT FROM 0 TO inf f(x) dx");
    assert!(mml_int.contains("<msubsup>"));
    let back_int = mathml_to_eqedit(&mml_int).unwrap();
    assert!(
        back_int.contains("INT FROM {0} TO {inf}"),
        "got: {back_int}"
    );

    // Overbrace, menclose box/cancel/longdiv, mphantom, mstyle color & mathvariant
    let mml_ob = eqedit_to_mathml("OVERBRACE {a + b}^{2}");
    assert!(mml_ob.contains('\u{23DE}'));
    assert_eq!(mathml_to_eqedit(&mml_ob).unwrap(), "OVERBRACE {a + b}^{2}");

    let mml_box = eqedit_to_mathml("BOX {x} + CANCEL {y} + PHANTOM {z}");
    assert!(mml_box.contains("<menclose notation=\"box\">"));
    assert!(mml_box.contains("<menclose notation=\"updiagonalstrike\">"));
    assert!(mml_box.contains("<mphantom>"));
    let back_box = mathml_to_eqedit(&mml_box).unwrap();
    assert!(back_box.contains("BOX {x}"));
    assert!(back_box.contains("CANCEL {y}"));
    assert!(back_box.contains("PHANTOM {z}"));

    let mml_style = eqedit_to_mathml("COLOR {RED} {BB R}");
    assert!(mml_style.contains("mathcolor=\"#DC2626\""));
    assert!(mml_style.contains("mathvariant=\"double-struck\""));
    let back_style = mathml_to_eqedit(&mml_style).unwrap();
    assert!(back_style.contains("COLOR {RED}") && back_style.contains("BB {R}"));

    // Named MathML entities + <mfenced>
    let entity_xml = "<math xmlns=\"http://www.w3.org/1998/Math/MathML\"><mrow><mi>&alpha;</mi><mo>&le;</mo><mfenced open=\"[\" close=\"]\"><mi>x</mi><mi>&infin;</mi></mfenced></mrow></math>";
    let parsed_entity = mathml_to_eqedit(entity_xml).unwrap();
    assert!(
        parsed_entity.contains("alpha")
            && parsed_entity.contains("<=")
            && parsed_entity.contains("inf")
    );
}

#[test]
fn ooxml_omml_adapter_converts_fractions_radicals_nary_prescripts_and_matrices() {
    let omml = r#"
    <m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
      <m:f>
        <m:num>
          <m:nary>
            <m:naryPr><m:chr m:val="∑"/></m:naryPr>
            <m:sub><m:r><m:t>i=1</m:t></m:r></m:sub>
            <m:sup><m:r><m:t>n</m:t></m:r></m:sup>
            <m:e>
              <m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup>
            </m:e>
          </m:nary>
        </m:num>
        <m:den>
          <m:rad>
            <m:deg><m:r><m:t>3</m:t></m:r></m:deg>
            <m:e><m:r><m:t>n</m:t></m:r></m:e>
          </m:rad>
        </m:den>
      </m:f>
    </m:oMath>"#;

    // Auto-detected via mathml_to_eqedit AND explicit omml_to_eqedit
    let eq1 = mathml_to_eqedit(omml).unwrap();
    let eq2 = omml_to_eqedit(omml).unwrap();
    assert_eq!(eq1, eq2);
    assert!(eq1.contains("SUM FROM"), "got: {eq1}");
    assert!(eq1.contains("OVER"), "got: {eq1}");
    assert!(eq1.contains("ROOT {3} OF {n}"), "got: {eq1}");

    // Empty / malformed XML fails gracefully
    assert!(mathml_to_eqedit("").is_err());
    assert!(mathml_to_eqedit("<math><mfrac></math>").is_err());
}

// ============================================================================
// 3. OpenType MATH Binary Table Parser & Optical Assembly Tests
// ============================================================================

fn build_rich_synthetic_math_table() -> MathTable {
    let mut constants = MathConstants::computer_modern_defaults(1000);
    // Customize distinct sentinel values across all sections to prove all 56 fields round-trip
    constants.script_percent_scale_down = 72;
    constants.script_script_percent_scale_down = 54;
    constants.delimited_sub_formula_min_height = 1520;
    constants.display_operator_min_height = 1380;
    constants.axis_height = 258;
    constants.fraction_rule_thickness = 46;
    constants.radical_kern_before_degree = 285;
    constants.radical_kern_after_degree = -540;
    constants.radical_degree_bottom_raise_percent = 63;

    let mut italics_correction = BTreeMap::new();
    italics_correction.insert(42, 115); // italic 'f'
    italics_correction.insert(90, 220); // integral glyph

    let mut top_accent_attachment = BTreeMap::new();
    top_accent_attachment.insert(42, 310);
    top_accent_attachment.insert(43, 275);

    let mut extended_shapes = BTreeSet::new();
    extended_shapes.insert(90);
    extended_shapes.insert(100);

    let mut math_kern = BTreeMap::new();
    math_kern.insert(
        42,
        MathKernInfoRecord {
            top_right: Some(MathKern {
                correction_heights: vec![200, 500],
                kern_values: vec![-80, -30, 10],
            }),
            top_left: None,
            bottom_right: Some(MathKern {
                correction_heights: vec![150],
                kern_values: vec![-120, -40],
            }),
            bottom_left: None,
        },
    );

    // Vertical construction for left curly brace (GID 100):
    // 3 size variants (1000, 1400, 1800) + 5-part assembly (bottom, extender, middle, extender, top)
    let mut vert_constructions = BTreeMap::new();
    vert_constructions.insert(
        100,
        MathGlyphConstruction {
            variants: vec![
                MathGlyphVariantRecord {
                    variant_glyph: 100,
                    advance_measurement: 1000,
                },
                MathGlyphVariantRecord {
                    variant_glyph: 101,
                    advance_measurement: 1400,
                },
                MathGlyphVariantRecord {
                    variant_glyph: 102,
                    advance_measurement: 1800,
                },
            ],
            assembly: Some(GlyphAssembly {
                italics_correction: 0,
                parts: vec![
                    GlyphPartRecord {
                        glyph_id: 200, // bottom hook
                        start_connector_length: 0,
                        end_connector_length: 150,
                        full_advance: 600,
                        part_flags: 0,
                    },
                    GlyphPartRecord {
                        glyph_id: 201, // vertical extender
                        start_connector_length: 150,
                        end_connector_length: 150,
                        full_advance: 500,
                        part_flags: ot_math::GLYPH_PART_EXTENDER_FLAG,
                    },
                    GlyphPartRecord {
                        glyph_id: 202, // middle cusp
                        start_connector_length: 150,
                        end_connector_length: 150,
                        full_advance: 700,
                        part_flags: 0,
                    },
                    GlyphPartRecord {
                        glyph_id: 201, // vertical extender
                        start_connector_length: 150,
                        end_connector_length: 150,
                        full_advance: 500,
                        part_flags: ot_math::GLYPH_PART_EXTENDER_FLAG,
                    },
                    GlyphPartRecord {
                        glyph_id: 203, // top hook
                        start_connector_length: 150,
                        end_connector_length: 0,
                        full_advance: 600,
                        part_flags: 0,
                    },
                ],
            }),
        },
    );

    // Horizontal construction for extensible right arrow (GID 300)
    let mut horiz_constructions = BTreeMap::new();
    horiz_constructions.insert(
        300,
        MathGlyphConstruction {
            variants: vec![MathGlyphVariantRecord {
                variant_glyph: 300,
                advance_measurement: 1000,
            }],
            assembly: Some(GlyphAssembly {
                italics_correction: 35,
                parts: vec![
                    GlyphPartRecord {
                        glyph_id: 310, // shaft extender
                        start_connector_length: 120,
                        end_connector_length: 120,
                        full_advance: 500,
                        part_flags: ot_math::GLYPH_PART_EXTENDER_FLAG,
                    },
                    GlyphPartRecord {
                        glyph_id: 311, // arrowhead end
                        start_connector_length: 120,
                        end_connector_length: 0,
                        full_advance: 600,
                        part_flags: 0,
                    },
                ],
            }),
        },
    );

    MathTable {
        major_version: 1,
        minor_version: 0,
        units_per_em: 1000,
        constants,
        glyph_info: MathGlyphInfo {
            italics_correction,
            top_accent_attachment,
            extended_shapes,
            math_kern,
        },
        variants: MathVariants {
            min_connector_overlap: 50,
            vert_constructions,
            horiz_constructions,
        },
    }
}

#[test]
fn opentype_math_binary_round_trip_all_56_constants_glyph_info_and_variants() {
    let original = build_rich_synthetic_math_table();
    let binary = original.to_binary();
    let parsed = MathTable::parse(&binary, 1000).expect("synthetic MATH table must parse cleanly");

    assert_eq!(parsed, original);
    assert_eq!(parsed.constants.axis_height, 258);
    assert_eq!(parsed.constants.radical_degree_bottom_raise_percent, 63);
    assert_eq!(parsed.glyph_info.italics_correction_for(42), 115);
    assert_eq!(parsed.glyph_info.top_accent_attachment_for(42), Some(310));
    assert!(parsed.glyph_info.is_extended_shape(90));
    assert!(!parsed.glyph_info.is_extended_shape(42));

    // Staircase MathKern evaluation across height buckets (<200 -> -80, [200,500) -> -30, >=500 -> +10)
    assert_eq!(
        parsed.glyph_info.kern_at(42, MathKernCorner::TopRight, 100),
        -80
    );
    assert_eq!(
        parsed.glyph_info.kern_at(42, MathKernCorner::TopRight, 200),
        -30
    );
    assert_eq!(
        parsed.glyph_info.kern_at(42, MathKernCorner::TopRight, 499),
        -30
    );
    assert_eq!(
        parsed.glyph_info.kern_at(42, MathKernCorner::TopRight, 500),
        10
    );
    assert_eq!(
        parsed
            .glyph_info
            .kern_at(42, MathKernCorner::BottomRight, 149),
        -120
    );
    assert_eq!(
        parsed
            .glyph_info
            .kern_at(42, MathKernCorner::BottomRight, 150),
        -40
    );
}

#[test]
fn opentype_math_optical_size_ladder_and_glyph_assembly_solver() {
    let table = build_rich_synthetic_math_table();

    // Small -> Variant 1 (advance 1000)
    assert_eq!(
        table.select_vertical_size(100, 950),
        OpticalSelection::Variant {
            glyph_id: 100,
            advance: 1000
        }
    );
    // Medium -> Variant 2 (advance 1400)
    assert_eq!(
        table.select_vertical_size(100, 1300),
        OpticalSelection::Variant {
            glyph_id: 101,
            advance: 1400
        }
    );
    // Large -> Variant 3 (advance 1800)
    assert_eq!(
        table.select_vertical_size(100, 1750),
        OpticalSelection::Variant {
            glyph_id: 102,
            advance: 1800
        }
    );
    // Extra tall (3200 FUnits) -> exceeds all variants -> GlyphAssembly with repeated extenders!
    let OpticalSelection::Assembly(asm) = table.select_vertical_size(100, 3200) else {
        panic!("expected GlyphAssembly for tall brace");
    };
    assert!(
        asm.total_advance >= 3190 && asm.total_advance <= 3300,
        "assembled advance {} should closely match target 3200",
        asm.total_advance
    );
    assert_eq!(asm.parts.first().unwrap().glyph_id, 200);
    assert_eq!(asm.parts.last().unwrap().glyph_id, 203);
    assert!(asm.parts.iter().any(|p| p.glyph_id == 202));
    assert!(asm.parts.iter().filter(|p| p.is_extender).count() >= 4);
    // Offsets strictly ascending
    for pair in asm.parts.windows(2) {
        assert!(pair[1].offset > pair[0].offset);
    }

    // Horizontal extensible arrow (width 2400 FUnits)
    let OpticalSelection::Assembly(arrow_asm) = table.select_horizontal_size(300, 2400) else {
        panic!("expected horizontal GlyphAssembly for wide arrow");
    };
    assert_eq!(arrow_asm.italics_correction, 35);
    assert_eq!(arrow_asm.parts.last().unwrap().glyph_id, 311);
    assert!(arrow_asm.total_advance >= 2390);

    // Unknown glyph falls back to analytical vector drawing
    assert_eq!(
        table.select_vertical_size(999, 2000),
        OpticalSelection::FallbackVector
    );
}

#[test]
fn opentype_math_sfnt_extraction_defaults_and_error_handling() {
    let table = build_rich_synthetic_math_table();
    let math_bytes = table.to_binary();

    // Synthesize minimal SFNT with `head` (upm = 2048) and `MATH` tables
    let mut head_bytes = vec![0u8; 54];
    head_bytes[18..20].copy_from_slice(&2048u16.to_be_bytes());

    let header_size = 12 + 2 * 16;
    let head_offset = header_size;
    let math_offset = head_offset + head_bytes.len();

    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(b"OTTO");
    sfnt.extend_from_slice(&2u16.to_be_bytes()); // numTables
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    // Record 0: MATH
    sfnt.extend_from_slice(b"MATH");
    sfnt.extend_from_slice(&0u32.to_be_bytes());
    sfnt.extend_from_slice(&(math_offset as u32).to_be_bytes());
    sfnt.extend_from_slice(&(math_bytes.len() as u32).to_be_bytes());
    // Record 1: head
    sfnt.extend_from_slice(b"head");
    sfnt.extend_from_slice(&0u32.to_be_bytes());
    sfnt.extend_from_slice(&(head_offset as u32).to_be_bytes());
    sfnt.extend_from_slice(&(head_bytes.len() as u32).to_be_bytes());
    sfnt.extend_from_slice(&head_bytes);
    sfnt.extend_from_slice(&math_bytes);

    let (extracted, upm) = extract_math_table_from_sfnt(&sfnt).expect("SFNT should yield MATH");
    assert_eq!(upm, 2048);
    let parsed = MathTable::parse(extracted, upm).unwrap();
    assert_eq!(parsed.units_per_em, 2048);
    assert_eq!(parsed.constants.axis_height, 258);

    // Default Computer-Modern & Cambria-Math fallbacks
    let cm = MathTable::default_computer_modern();
    let cambria = MathTable::default_cambria_math();
    assert!((cm.metric_px(cm.constants.axis_height, 16.0) - 4.0).abs() < 0.1);
    assert!((cambria.metric_px(cambria.constants.axis_height, 16.0) - 4.156).abs() < 0.05);

    // Truncated / invalid version buffers return Err cleanly
    assert!(MathTable::parse(&[0, 1, 0, 0], 1000).is_err());
    assert!(MathTable::parse(&[0, 2, 0, 0, 0, 0, 0, 0, 0, 0], 1000).is_err());
}

// ============================================================================
// 4. Chemical Formula & Molecular Ring VectorPath Layout Tests
// ============================================================================

#[test]
fn chemical_formulas_ions_isotopes_and_reactions_parse_and_format() {
    let acid = parse_chem_expression("H_2SO_4");
    assert_eq!(acid.nodes.len(), 3);
    assert_eq!(
        acid.nodes[0],
        ChemNode::Element {
            symbol: "H".to_string(),
            count: Some("2".to_string()),
            charge: None,
            isotope_mass: None,
            isotope_atomic: None,
        }
    );
    // Implicit shorthand `H2SO4` parses identically to `H_2SO_4`
    assert_eq!(parse_chem_expression("H2SO4"), acid);

    // Ion formatting
    assert_eq!(chem_to_eqedit("Fe^{3+}"), "RM {Fe}^{3+}");
    assert_eq!(chem_to_latex("Fe^{3+}"), "\\mathrm{Fe}^{3+}");
    assert!(
        chem_to_mathml("Fe^{3+}")
            .contains("<msup><mi mathvariant=\"normal\">Fe</mi><mtext>3+</mtext></msup>")
    );

    // Isotope formatting
    let iso_eq = chem_to_eqedit("^{14}_{6}C");
    assert_eq!(iso_eq, "LSUB {6} LSUP {14} RM {C}");
    assert!(chem_to_mathml("^{14}_{6}C").contains("<mmultiscripts>"));

    // Balanced reaction with forward arrow and equilibrium arrow with conditions
    let rxn_eq = chem_to_eqedit("2 H_2(g) + O_2(g) -> 2 H_2O(l)");
    assert!(rxn_eq.contains("->") && rxn_eq.contains("RM {H}_{2}") && rxn_eq.contains("RM {(g)}"));

    let eq_rxn_latex = chem_to_latex("N_2 + 3 H_2 <=>[Fe][450 C] 2 NH_3");
    assert!(eq_rxn_latex.contains("\\xLeftrightarrow"));
    assert!(eq_rxn_latex.contains("Fe"));
    assert!(eq_rxn_latex.contains("450 C"));

    let eq_rxn_mml = chem_to_mathml("N_2 + 3 H_2 <=> 2 NH_3");
    assert!(eq_rxn_mml.contains("⇌"));
}

#[test]
fn molecular_rings_emit_valid_vector_paths_for_benzene_cyclo_and_naphthalene() {
    // 1. Benzene with Kekulé alternating bonds + OH at vertex 1 + =O double bond at vertex 4
    let benzene_spec = MolecularRingSpec::benzene(100.0, 100.0, 24.0, false)
        .with_substituent(1, "OH", BondOrder::Single)
        .with_substituent(4, "O", BondOrder::Double)
        .with_heteroatom(2, "N");
    let benzene = layout_molecular_ring(&benzene_spec);
    assert_eq!(benzene.vertices.len(), 6);
    assert!(benzene.combined_path.is_finite());
    assert!(!benzene.combined_path.is_empty());
    // 6 ring bonds + 2 exocyclic substituent bonds = 8 bond paths
    assert_eq!(benzene.bond_paths.len(), 8);
    // 1 heteroatom + 2 substituent labels
    assert_eq!(benzene.labels.len(), 3);

    // 2. Benzene with inscribed aromatic circle uses cubic Beziers
    let circle_benzene = layout_molecular_ring(&MolecularRingSpec::benzene(50.0, 50.0, 20.0, true));
    assert!(
        circle_benzene
            .combined_path
            .verbs
            .iter()
            .any(|v| matches!(v, PathVerb::CubicTo { .. })),
        "inscribed aromatic circle should emit CubicTo Bezier curves"
    );

    // 3. Cyclopentane & Cyclohexane
    let pent = layout_molecular_ring(&MolecularRingSpec {
        template: RingTemplate::Cyclopentane,
        center_x: 0.0,
        center_y: 0.0,
        bond_length_px: 20.0,
        rotation_deg: 0.0,
        substituents: vec![],
        heteroatoms: vec![],
    });
    assert_eq!(pent.vertices.len(), 5);
    assert_eq!(pent.bond_paths.len(), 5);

    // 4. Naphthalene: 10 distinct vertices, 11 bonds, exact shared edge length = bond_length_px
    let naph = layout_molecular_ring(&MolecularRingSpec::naphthalene(100.0, 100.0, 24.0, false));
    assert_eq!(naph.vertices.len(), 10);
    assert_eq!(naph.bond_paths.len(), 11);
    assert!(naph.combined_path.is_finite());
    let shared_dx = naph.vertices[8].0 - naph.vertices[9].0;
    let shared_dy = naph.vertices[8].1 - naph.vertices[9].1;
    let shared_len = (shared_dx * shared_dx + shared_dy * shared_dy).sqrt();
    assert!((shared_len - 24.0).abs() < 1e-6);

    // 5. Bridge directly from parsed Hancom EqEdit AST `BENZENE` -> VectorPath -> PaintOps
    let ast = parse_equation("BENZENE { CIRCLE # 1 = OH # 4 = CH_3 }");
    let layout = layout_eq_node_ring(&ast, 60.0, 60.0, 20.0).expect("BENZENE node must lay out");
    let ops = ring_to_paint_ops(&layout, 1.4, 11.0, ColorRef::BLACK);
    assert!(
        ops.iter()
            .any(|op| matches!(op, PaintOp::StrokePath { .. }))
    );
    assert_eq!(
        ops.iter()
            .filter(|op| matches!(op, PaintOp::TextRun { .. }))
            .count(),
        2
    );
}

#[test]
fn opentype_math_coverage_format_2_range_records() {
    // Hand-craft a minimal MATH table with MathGlyphInfo using Coverage Format 2 (range 50..=52)
    let mut buf = Vec::new();
    let push_u16 = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
    let push_i16 = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());

    // Header: v1.0, constants=0 (defaults), glyph_info=10, variants=0
    push_u16(&mut buf, 1);
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 10);
    push_u16(&mut buf, 0);

    // MathGlyphInfo at offset 10: italics=8, accent=0, ext_shape=34, kern=0
    push_u16(&mut buf, 8);
    push_u16(&mut buf, 0);
    push_u16(&mut buf, 34);
    push_u16(&mut buf, 0);

    // MathItalicsCorrectionInfo at 10 + 8 = 18: cov_off=16, count=3, 3*MVR (12B), CovFmt2 (10B)
    push_u16(&mut buf, 16); // cov offset from 18 -> 34
    push_u16(&mut buf, 3);
    for val in [70i16, 85, 110] {
        push_i16(&mut buf, val);
        push_u16(&mut buf, 0);
    }
    // Coverage Format 2 at offset 34 (10 + 24? wait: 18 + 16 = 34!): 1 range [50..=52], startCovIdx=0
    push_u16(&mut buf, 2);
    push_u16(&mut buf, 1);
    push_u16(&mut buf, 50);
    push_u16(&mut buf, 52);
    push_u16(&mut buf, 0);
    // Offset now = 44 == 10 + 34: ExtendedShape Coverage Format 2: range [90..=91]
    push_u16(&mut buf, 2);
    push_u16(&mut buf, 1);
    push_u16(&mut buf, 90);
    push_u16(&mut buf, 91);
    push_u16(&mut buf, 0);

    let parsed = MathTable::parse(&buf, 1000).expect("Format 2 Coverage MATH table must parse");
    assert_eq!(parsed.glyph_info.italics_correction_for(50), 70);
    assert_eq!(parsed.glyph_info.italics_correction_for(51), 85);
    assert_eq!(parsed.glyph_info.italics_correction_for(52), 110);
    assert!(parsed.glyph_info.is_extended_shape(90));
    assert!(parsed.glyph_info.is_extended_shape(91));
    assert!(!parsed.glyph_info.is_extended_shape(92));
}

#[test]
fn greek_sets_logic_arrows_full_round_trip() {
    let expr = "forall x in A cup B => exists y notin emptyset land alpha + beta <= Gamma * Omega";
    let latex = eqedit_to_latex(expr);
    for cmd in [
        "\\forall",
        "\\in",
        "\\cup",
        "\\Rightarrow",
        "\\exists",
        "\\notin",
        "\\emptyset",
        "\\land",
        "\\alpha",
        "\\beta",
        "\\leq",
        "\\Gamma",
        "\\Omega",
    ] {
        assert!(latex.contains(cmd), "missing `{cmd}` in `{latex}`");
    }
    let back_from_latex = latex_to_eqedit(&latex);
    assert!(back_from_latex.contains("forall") && back_from_latex.contains("Gamma"));

    let mml = eqedit_to_mathml(expr);
    let back_from_mml = mathml_to_eqedit(&mml).unwrap();
    assert!(back_from_mml.contains("forall") && back_from_mml.contains("Omega"));
}

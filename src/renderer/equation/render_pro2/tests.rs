//! Unit tests for Wave 20 `renderer::equation::render_pro2`.
//!
//! Covers:
//! - Binary OpenType `MATH` v1.0 56-constant parsing/encoding, DeviceTables, Coverage Format 1/2,
//!   4-corner staircase `MathKernInfo` cut-in kerning, `MathVariants` + `GlyphAssembly` solver,
//!   and SFNT extraction/safety
//! - Pure-vector calligraphic radicals (`√`, `ⁿ√`), all 11 wide stretchy accents, and all 12
//!   scalable big operators with `validate_scene_tree`
//! - Narrow-column TeX / MathML 3 equation line-wrapper breakpoint scoring, paren-depth
//!   penalties, Hancom / ISO 80000 operator duplication, and continuation alignment
//! - Bidirectional Hancom EqEdit ↔ Typst Math ↔ AsciiMath ↔ SymPy/Python round-trips
//! - End-to-end `EqRenderPro2Engine` integration and adversarial edge cases.

use super::*;
use crate::paint::{PaintColor, validate_scene_tree};
use crate::renderer::equation::{EqNode, MatrixKind};

#[test]
fn test_01_opentype_math_all_56_constants_binary_roundtrip() {
    assert_eq!(MathConstantId::ALL.len(), 56);

    let table = MathTableBuilder::new(1000)
        .edit_constants(|c| {
            c.script_percent_scale_down = 73;
            c.script_script_percent_scale_down = 55;
            c.delimited_sub_formula_min_height = 1620;
            c.display_operator_min_height = 1440;
            c.axis_height = MathValueRecord::new(264);
            c.fraction_rule_thickness = MathValueRecord::new(58);
            c.radical_vertical_gap = MathValueRecord::new(72);
            c.radical_display_style_vertical_gap = MathValueRecord::new(168);
            c.radical_rule_thickness = MathValueRecord::new(52);
            c.radical_kern_before_degree = MathValueRecord::new(260);
            c.radical_kern_after_degree = MathValueRecord::new(-540);
            c.radical_degree_bottom_raise_percent = 64;
        })
        .build();

    let raw = table.to_bytes().expect("serialize MATH table");
    assert!(raw.len() >= MATH_HEADER_LEN + MATH_CONSTANTS_BODY_LEN);
    // Verify OpenType MATH v1.0 header bytes (major=1, minor=0)
    assert_eq!(&raw[0..4], &[0x00, 0x01, 0x00, 0x00]);

    let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse MATH table");
    assert_eq!(parsed.major_version, 1);
    assert_eq!(parsed.minor_version, 0);
    assert_eq!(parsed.constants, table.constants);

    // Check every single one of the 56 constants matches raw & scaled!
    for id in MathConstantId::ALL {
        assert_eq!(
            parsed.constants.get_raw(id),
            table.constants.get_raw(id),
            "constant mismatch for {}",
            id.spec_name()
        );
        let scaled_val = parsed.constants.get_scaled(id, 20.0, 1000);
        assert!(scaled_val.is_finite(), "non-finite {}", id.spec_name());
    }

    let sc = parsed.scaled_constants(20.0);
    assert!((sc.script_scale - 0.73).abs() < 1e-9);
    assert!((sc.script_script_scale - 0.55).abs() < 1e-9);
    assert!((sc.axis_height - 5.28).abs() < 1e-9);
    assert!((sc.radical_rule_thickness - 1.04).abs() < 1e-9);
    assert!((sc.radical_degree_bottom_raise_ratio - 0.64).abs() < 1e-9);
}

#[test]
fn test_02_opentype_math_device_tables_formats_1_2_3_and_variation() {
    let dt_fmt1 = MathDeviceTable::Device {
        start_size: 10,
        end_size: 13,
        delta_format: 1,
        deltas: vec![-2, -1, 0, 1],
    };
    let dt_fmt2 = MathDeviceTable::Device {
        start_size: 12,
        end_size: 15,
        delta_format: 2,
        deltas: vec![-6, -2, 3, 7],
    };
    let dt_fmt3 = MathDeviceTable::Device {
        start_size: 16,
        end_size: 18,
        delta_format: 3,
        deltas: vec![-25, 0, 42],
    };
    let dt_var = MathDeviceTable::VariationIndex {
        delta_set_outer_index: 4,
        delta_set_inner_index: 19,
    };

    let table = MathTableBuilder::new(1000)
        .edit_constants(|c| {
            c.axis_height = MathValueRecord::with_device(250, dt_fmt1.clone());
            c.fraction_rule_thickness = MathValueRecord::with_device(40, dt_fmt2.clone());
            c.radical_rule_thickness = MathValueRecord::with_device(45, dt_fmt3.clone());
            c.overbar_rule_thickness = MathValueRecord::with_device(50, dt_var.clone());
        })
        .add_italic_correction_record(42, MathValueRecord::with_device(120, dt_fmt2.clone()))
        .build();

    let raw = table.to_bytes().expect("serialize with DeviceTables");
    let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse with DeviceTables");

    assert_eq!(parsed.constants.axis_height.device_table, Some(dt_fmt1));
    assert_eq!(
        parsed.constants.fraction_rule_thickness.device_table,
        Some(dt_fmt2.clone())
    );
    assert_eq!(
        parsed.constants.radical_rule_thickness.device_table,
        Some(dt_fmt3)
    );
    assert_eq!(
        parsed.constants.overbar_rule_thickness.device_table,
        Some(dt_var)
    );
    assert_eq!(
        parsed
            .glyph_info
            .italics_correction
            .get(&42)
            .and_then(|r| r.device_table.clone()),
        Some(dt_fmt2)
    );

    // At ppem = 14, dt_fmt2 delta is +3 px on top of 40/1000 * 14 = 0.56 px => 3.56 px.
    let rule_px = parsed.constants.fraction_rule_thickness.to_px(14.0, 1000);
    assert!((rule_px - 3.56).abs() < 1e-6);
    // Outside ppem range (ppem = 20), delta is 0 => 40/1000 * 20 = 0.80 px.
    let rule_px_20 = parsed.constants.fraction_rule_thickness.to_px(20.0, 1000);
    assert!((rule_px_20 - 0.80).abs() < 1e-6);
}

#[test]
fn test_03_opentype_math_glyph_info_coverage_italics_accent_extended() {
    // Include both contiguous runs (favoring Coverage Format 2) and sparse glyphs (Format 1).
    let mut builder = MathTableBuilder::new(1000)
        .add_italic_correction(10, 85)
        .add_italic_correction(45, 190)
        .add_italic_correction(120, 310)
        .add_top_accent_attachment(10, 295)
        .add_top_accent_attachment(11, 315)
        .add_top_accent_attachment(12, 340)
        .add_top_accent_attachment(13, 360)
        .add_top_accent_attachment(14, 380);

    for gid in 200..=225 {
        builder = builder.add_extended_shape(gid);
    }

    let table = builder.build();
    let raw = table.to_bytes().expect("serialize MathGlyphInfo");
    let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse MathGlyphInfo");

    assert_eq!(parsed.glyph_info.italic_correction_funits(10), 85);
    assert_eq!(parsed.glyph_info.italic_correction_funits(45), 190);
    assert_eq!(parsed.glyph_info.italic_correction_funits(120), 310);
    assert_eq!(parsed.glyph_info.italic_correction_funits(999), 0);

    assert_eq!(
        parsed.glyph_info.top_accent_attachment_funits(10),
        Some(295)
    );
    assert_eq!(
        parsed.glyph_info.top_accent_attachment_funits(14),
        Some(380)
    );
    assert_eq!(parsed.glyph_info.top_accent_attachment_funits(15), None);

    assert!(parsed.glyph_info.is_extended_shape(200));
    assert!(parsed.glyph_info.is_extended_shape(212));
    assert!(parsed.glyph_info.is_extended_shape(225));
    assert!(!parsed.glyph_info.is_extended_shape(199));
}

#[test]
fn test_04_opentype_math_4_corner_staircase_kerning_binary_parse_and_eval() {
    // Base glyph `f` (gid 70) has cut-in at bottom-right and top-right;
    // Script glyph `A` (gid 65) has cut-in at bottom-left and top-left.
    let base_tr = MathKernStaircase::from_funits(&[300, 650], &[-40, 10, 60]).expect("tr");
    let base_br = MathKernStaircase::from_funits(&[100, 350], &[-180, -90, 0]).expect("br");
    let base_tl = MathKernStaircase::constant(-35);
    let base_bl = MathKernStaircase::from_funits(&[200], &[-60, -10]).expect("bl");

    let script_bl = MathKernStaircase::from_funits(&[250, 500], &[-70, -25, 0]).expect("s_bl");
    let script_tl = MathKernStaircase::from_funits(&[150, 400], &[-15, -65, -120]).expect("s_tl");

    let table = MathTableBuilder::new(1000)
        .add_kern_corners(
            70,
            MathKernCorners {
                top_right: Some(base_tr.clone()),
                top_left: Some(base_tl.clone()),
                bottom_right: Some(base_br.clone()),
                bottom_left: Some(base_bl.clone()),
            },
        )
        .add_kern_corners(
            65,
            MathKernCorners {
                top_right: None,
                top_left: Some(script_tl.clone()),
                bottom_right: None,
                bottom_left: Some(script_bl.clone()),
            },
        )
        .build();

    let raw = table.to_bytes().expect("serialize MathKernInfo");
    let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse MathKernInfo");

    let g70 = parsed
        .glyph_info
        .kern_info
        .get(&70)
        .expect("glyph 70 kerns");
    assert_eq!(g70.top_right.as_ref(), Some(&base_tr));
    assert_eq!(g70.top_left.as_ref(), Some(&base_tl));
    assert_eq!(g70.bottom_right.as_ref(), Some(&base_br));
    assert_eq!(g70.bottom_left.as_ref(), Some(&base_bl));

    // Verify exact OpenType staircase step evaluation
    assert_eq!(
        g70.evaluate_corner_funits(StaircaseCorner::BottomRight, 50),
        -180
    );
    assert_eq!(
        g70.evaluate_corner_funits(StaircaseCorner::BottomRight, 100),
        -90
    );
    assert_eq!(
        g70.evaluate_corner_funits(StaircaseCorner::BottomRight, 349),
        -90
    );
    assert_eq!(
        g70.evaluate_corner_funits(StaircaseCorner::BottomRight, 350),
        0
    );

    // Pairwise superscript cut-in evaluation (TopRight of 70 + BottomLeft of 65)
    let sup_kern = parsed
        .glyph_info
        .compute_script_cut_in_funits(70, 65, true, 700, 0, 420);
    // At h1: base(420)=10 + script(0)=-70 => -60; At h2: base(700)=60 + script(280)=-25 => 35; min = -60
    assert_eq!(sup_kern, -60);

    // Pairwise subscript cut-in evaluation (BottomRight of 70 + TopLeft of 65)
    let sub_kern = parsed
        .glyph_info
        .compute_script_cut_in_funits(70, 65, false, 0, 500, -250);
    assert!(
        sub_kern < 0,
        "expected negative subscript cut-in kern, got {sub_kern}"
    );
}

#[test]
fn test_05_opentype_math_variants_and_glyph_assembly_overlap_solver() {
    // Vertical left parenthesis construction (gid 40) with 3 optical sizes + 3-part assembly.
    let vert_paren = OpenTypeGlyphConstruction {
        variants: vec![
            MathVariantRecord {
                variant_glyph: 40,
                advance_measurement: 1000,
            },
            MathVariantRecord {
                variant_glyph: 501,
                advance_measurement: 1500,
            },
            MathVariantRecord {
                variant_glyph: 502,
                advance_measurement: 2100,
            },
        ],
        glyph_assembly: Some(MathGlyphAssembly {
            italics_correction: MathValueRecord::new(35),
            parts: vec![
                MathGlyphPartRecord {
                    glyph_id: 601, // bottom hook
                    start_connector_length: 0,
                    end_connector_length: 200,
                    full_advance: 900,
                    part_flags: 0,
                },
                MathGlyphPartRecord {
                    glyph_id: 602, // vertical extender
                    start_connector_length: 200,
                    end_connector_length: 200,
                    full_advance: 600,
                    part_flags: EXTENDER_PART_FLAG,
                },
                MathGlyphPartRecord {
                    glyph_id: 603, // top hook
                    start_connector_length: 200,
                    end_connector_length: 0,
                    full_advance: 900,
                    part_flags: 0,
                },
            ],
        }),
    };

    // Horizontal overbrace construction (gid 9182)
    let horiz_brace = OpenTypeGlyphConstruction {
        variants: vec![MathVariantRecord {
            variant_glyph: 700,
            advance_measurement: 1200,
        }],
        glyph_assembly: Some(MathGlyphAssembly {
            italics_correction: MathValueRecord::new(0),
            parts: vec![
                MathGlyphPartRecord {
                    glyph_id: 710,
                    start_connector_length: 0,
                    end_connector_length: 120,
                    full_advance: 500,
                    part_flags: 0,
                },
                MathGlyphPartRecord {
                    glyph_id: 711,
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 400,
                    part_flags: EXTENDER_PART_FLAG,
                },
                MathGlyphPartRecord {
                    glyph_id: 712, // center cusp
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 500,
                    part_flags: 0,
                },
                MathGlyphPartRecord {
                    glyph_id: 711,
                    start_connector_length: 120,
                    end_connector_length: 120,
                    full_advance: 400,
                    part_flags: EXTENDER_PART_FLAG,
                },
                MathGlyphPartRecord {
                    glyph_id: 713,
                    start_connector_length: 120,
                    end_connector_length: 0,
                    full_advance: 500,
                    part_flags: 0,
                },
            ],
        }),
    };

    let table = MathTableBuilder::new(1000)
        .with_min_connector_overlap(60)
        .add_vertical_construction(40, vert_paren)
        .add_horizontal_construction(9182, horiz_brace)
        .build();

    let raw = table.to_bytes().expect("serialize MathVariants");
    let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse MathVariants");

    // 1. Medium target -> picks pre-designed size variant 501 (1500 FUnits)
    assert_eq!(
        parsed.variants.resolve_vertical(40, 1400),
        OpticalGlyphPlan::SingleVariant {
            glyph_id: 501,
            advance_funits: 1500,
        }
    );

    // 2. Tall target (3400 FUnits) -> multi-piece assembly with extenders
    match parsed.variants.resolve_vertical(40, 3400) {
        OpticalGlyphPlan::Assembled {
            pieces,
            total_advance_funits,
            extender_repeats,
            italics_correction_funits,
        } => {
            assert!(extender_repeats >= 3);
            assert!(total_advance_funits >= 3350);
            assert_eq!(italics_correction_funits, 35);
            assert_eq!(pieces.first().map(|p| p.glyph_id), Some(601));
            assert_eq!(pieces.last().map(|p| p.glyph_id), Some(603));
            for pair in pieces.windows(2) {
                assert!(pair[1].axis_offset_funits > pair[0].axis_offset_funits);
            }
        }
        other => panic!("expected vertical Assembled plan, got {other:?}"),
    }

    // 3. Wide horizontal overbrace (3000 FUnits)
    match parsed.variants.resolve_horizontal(9182, 3000) {
        OpticalGlyphPlan::Assembled {
            pieces,
            total_advance_funits,
            extender_repeats,
            ..
        } => {
            assert!(extender_repeats >= 2);
            assert!(total_advance_funits >= 2950);
            assert!(pieces.iter().any(|p| p.glyph_id == 712));
        }
        other => panic!("expected horizontal Assembled plan, got {other:?}"),
    }

    // 4. Unknown glyph falls back to pure-vector synthesis
    assert_eq!(
        parsed.variants.resolve_vertical(9999, 2000),
        OpticalGlyphPlan::FallbackToVector
    );
}

#[test]
fn test_06_sfnt_extraction_and_malformed_binary_safety() {
    let cambria = OpenTypeMathTable::cambria_default();
    let sfnt = cambria.to_minimal_sfnt().expect("build minimal SFNT");

    let parsed = OpenTypeMathTable::parse_from_sfnt(&sfnt).expect("parse SFNT");
    assert_eq!(parsed.units_per_em, 2048);
    assert_eq!(parsed.constants, cambria.constants);

    let auto_parsed = OpenTypeMathTable::parse_auto(&sfnt, 1000).expect("auto-detect SFNT");
    assert_eq!(auto_parsed.units_per_em, 2048);

    // Malformed / adversarial binary checks: zero panics, clean errors.
    assert!(matches!(
        OpenTypeMathTable::parse_raw(&[], 1000),
        Err(MathTableError::Truncated { .. })
    ));
    assert!(matches!(
        OpenTypeMathTable::parse_raw(&[0, 1, 0, 0, 0, 0, 0, 0, 0, 0], 0),
        Err(MathTableError::ZeroUnitsPerEm)
    ));
    assert!(matches!(
        OpenTypeMathTable::parse_raw(&[0, 2, 0, 0, 0, 0, 0, 0, 0, 0], 1000),
        Err(MathTableError::InvalidVersion { major: 2, minor: 0 })
    ));
    assert!(matches!(
        OpenTypeMathTable::parse_from_sfnt(b"NOT_AN_SFNT_FILE"),
        Err(MathTableError::MalformedSfnt(_))
    ));
    assert!(matches!(
        MathKernStaircase::from_funits(&[100, 200], &[10, 20]),
        Err(MathTableError::InvalidStaircaseLength {
            heights: 2,
            kerns: 2
        })
    ));
}

#[test]
fn test_07_vector_radical_surd_degree_and_vinculum_validation() {
    let metrics = VectorConstructMetrics::default_for_font_size(20.0);

    let sq_spec = RadicalSpec::square_root(64.0, 18.0, 6.0).with_color(PaintColor::BLACK);
    let sq = synthesize_radical(&sq_spec, &metrics);
    assert!(!sq.surd_outline.is_empty());
    assert!(sq.surd_outline.is_finite());
    assert!(!sq.vinculum_path.is_empty());
    assert!(sq.vinculum_path.is_finite());
    assert!((sq.vinculum_thickness_px - metrics.radical_rule_px).abs() < 1e-6);
    assert!(sq.degree_origin.is_none());
    assert!(sq.radicand_origin.0 >= sq.surd_width_px);
    assert!(sq.radicand_origin.1 > sq.vinculum_y_px + sq.vinculum_thickness_px);

    let sq_tree = sq.to_scene_tree(4.0);
    let sq_report = validate_scene_tree(&sq_tree, None);
    assert!(sq_report.is_valid(), "issues: {:?}", sq_report.issues);

    // Nth root (cube root) with textbook right end-hook
    let nth_spec = RadicalSpec::square_root(72.0, 22.0, 8.0)
        .with_degree(9.0, 10.0)
        .with_right_end_hook(true);
    let nth = synthesize_radical(&nth_spec, &metrics);
    let (deg_x, deg_y) = nth.degree_origin.expect("expected degree_origin");
    assert!(deg_x < nth.radicand_origin.0);
    assert!(deg_y < nth.height_px * 0.65);

    let nth_tree = nth.to_scene_tree(4.0);
    let nth_report = validate_scene_tree(&nth_tree, None);
    assert!(nth_report.is_valid(), "issues: {:?}", nth_report.issues);
}

#[test]
fn test_08_vector_all_11_wide_stretchy_accents_and_scene_validation() {
    assert_eq!(WideAccentKind::ALL.len(), 11);
    let metrics = VectorConstructMetrics::default_for_font_size(18.0);

    for kind in WideAccentKind::ALL {
        let narrow = synthesize_wide_accent(&WideAccentSpec::new(kind, 20.0), &metrics);
        let wide = synthesize_wide_accent(&WideAccentSpec::new(kind, 220.0), &metrics);

        assert!(!narrow.paths.is_empty(), "{kind:?} narrow empty");
        assert!(!wide.paths.is_empty(), "{kind:?} wide empty");
        assert!(wide.width_px > narrow.width_px);
        for p in &wide.paths {
            assert!(p.is_finite(), "{kind:?} has non-finite curve");
        }
        assert!((wide.annotation_anchor.0 - wide.width_px * 0.5).abs() < 1e-6);

        let tree = wide.to_scene_tree(3.0);
        let report = validate_scene_tree(&tree, None);
        assert!(
            report.is_valid(),
            "accent {kind:?} scene invalid: {:?}",
            report.issues
        );
    }

    // Verify WideHat optical height grows sub-linearly (never cartoonishly tall at 320px).
    let hat_wide = synthesize_wide_accent(
        &WideAccentSpec::new(WideAccentKind::WideHat, 320.0),
        &metrics,
    );
    assert!(hat_wide.height_px < metrics.font_size_px * 0.65);
}

#[test]
fn test_09_vector_all_12_scalable_big_operators_and_scene_validation() {
    assert_eq!(BigOperatorKind::ALL.len(), 12);
    let metrics = VectorConstructMetrics::default_for_font_size(18.0);

    for kind in BigOperatorKind::ALL {
        let op = synthesize_big_operator(&BigOperatorSpec::new(kind, true), &metrics);
        assert!(!op.paths.is_empty(), "{kind:?} paths empty");
        assert!(op.width_px > 0.0 && op.height_px > metrics.font_size_px);
        for p in &op.paths {
            assert!(p.is_finite(), "{kind:?} non-finite path");
        }
        if kind.is_integral() {
            assert!(op.italic_correction_px > 0.0);
        }
        let tree = op.to_scene_tree(3.0);
        let report = validate_scene_tree(&tree, None);
        assert!(
            report.is_valid(),
            "big op {kind:?} scene invalid: {:?}",
            report.issues
        );
    }

    let i1 = synthesize_big_operator(
        &BigOperatorSpec::new(BigOperatorKind::Integral, true),
        &metrics,
    );
    let i2 = synthesize_big_operator(
        &BigOperatorSpec::new(BigOperatorKind::DoubleIntegral, true),
        &metrics,
    );
    let i3 = synthesize_big_operator(
        &BigOperatorSpec::new(BigOperatorKind::TripleIntegral, true),
        &metrics,
    );
    assert!(i2.width_px > i1.width_px);
    assert!(i3.width_px > i2.width_px);
}

#[test]
fn test_10_line_wrapper_operator_class_penalty_hierarchy() {
    let cfg = EqWrapConfig::new(160.0, 16.0);
    // Build AST: -a + b · c = d ⇒ e
    let ast = EqNode::Row(vec![
        EqNode::Symbol("−".to_string()), // unary minus: MUST NOT be breakable!
        EqNode::Symbol("a".to_string()),
        EqNode::Symbol("+".to_string()),
        EqNode::Symbol("b".to_string()),
        EqNode::Symbol("·".to_string()),
        EqNode::Symbol("c".to_string()),
        EqNode::Symbol("=".to_string()),
        EqNode::Symbol("d".to_string()),
        EqNode::Symbol("⇒".to_string()),
        EqNode::Symbol("e".to_string()),
    ]);

    let cands = score_equation_breakpoints(&ast, &cfg);
    // Leading unary minus must not appear as a break candidate
    assert!(!cands.iter().any(|c| c.item_index == 0));

    let p_imp = cands
        .iter()
        .find(|c| c.op_class == BreakOpClass::Implication)
        .expect("implication")
        .total_penalty;
    let p_rel = cands
        .iter()
        .find(|c| c.op_class == BreakOpClass::Relation)
        .expect("relation")
        .total_penalty;
    let p_add = cands
        .iter()
        .find(|c| c.op_class == BreakOpClass::Additive)
        .expect("additive")
        .total_penalty;
    let p_mul = cands
        .iter()
        .find(|c| c.op_class == BreakOpClass::Multiplicative)
        .expect("multiplicative")
        .total_penalty;

    assert!(
        p_imp < p_rel,
        "expected implication < relation: {p_imp} vs {p_rel}"
    );
    assert!(
        p_rel < p_add,
        "expected relation < additive: {p_rel} vs {p_add}"
    );
    assert!(
        p_add < p_mul,
        "expected additive < multiplicative: {p_add} vs {p_mul}"
    );
}

#[test]
fn test_11_line_wrapper_paren_depth_penalty_protects_grouped_subexpressions() {
    // `(a + b + c) + (d + e + f)` with narrow column width that fits one parenthesized group per line
    let group1 = EqNode::Delimited {
        left: "(".to_string(),
        right: ")".to_string(),
        body: Box::new(EqNode::Row(vec![
            EqNode::Symbol("a".to_string()),
            EqNode::Symbol("+".to_string()),
            EqNode::Symbol("b".to_string()),
            EqNode::Symbol("+".to_string()),
            EqNode::Symbol("c".to_string()),
        ])),
    };
    let group2 = EqNode::Delimited {
        left: "(".to_string(),
        right: ")".to_string(),
        body: Box::new(EqNode::Row(vec![
            EqNode::Symbol("d".to_string()),
            EqNode::Symbol("+".to_string()),
            EqNode::Symbol("e".to_string()),
            EqNode::Symbol("+".to_string()),
            EqNode::Symbol("f".to_string()),
        ])),
    };
    let ast = EqNode::Row(vec![group1, EqNode::Symbol("+".to_string()), group2]);

    let cfg = EqWrapConfig::new(135.0, 16.0);
    let wrapped = wrap_equation_ast(&ast, &cfg);

    let nested_cands: Vec<&BreakCandidate> = wrapped
        .all_candidates
        .iter()
        .filter(|c| c.paren_depth > 0)
        .collect();
    let top_cands: Vec<&BreakCandidate> = wrapped
        .all_candidates
        .iter()
        .filter(|c| c.paren_depth == 0)
        .collect();
    assert!(!nested_cands.is_empty());
    assert_eq!(top_cands.len(), 1);
    assert!(nested_cands[0].total_penalty > top_cands[0].total_penalty);

    // The optimal solver must break at the top-level `+` (paren_depth == 0)!
    assert_eq!(wrapped.lines.len(), 2);
    assert_eq!(wrapped.chosen_breaks.len(), 1);
    assert_eq!(wrapped.chosen_breaks[0].paren_depth, 0);
}

#[test]
fn test_12_line_wrapper_hancom_iso_80000_operator_duplication_vs_ams() {
    let script = "y = a + b + c + d + e + f + g + h";

    // 1. AMS / TeX default (AfterBreak)
    let ams_cfg =
        EqWrapConfig::new(125.0, 16.0).with_operator_style(OperatorBreakStyle::AfterBreak);
    let ams = wrap_equation_script(script, &ams_cfg);
    assert!(ams.lines.len() >= 2);
    assert!(ams.lines[0].trailing_op.is_none());
    assert!(ams.lines[1].leading_op.is_some());
    assert!(!ams.lines[1].has_duplicated_leading_op);

    // 2. BeforeBreak
    let bef_cfg =
        EqWrapConfig::new(125.0, 16.0).with_operator_style(OperatorBreakStyle::BeforeBreak);
    let bef = wrap_equation_script(script, &bef_cfg);
    assert!(bef.lines.len() >= 2);
    assert!(bef.lines[0].trailing_op.is_some());
    assert!(bef.lines[1].leading_op.is_none());

    // 3. Hancom / Korean / ISO 80000-2 DuplicateBoth
    let iso_cfg = EqWrapConfig::new(125.0, 16.0)
        .with_operator_style(OperatorBreakStyle::iso_80000_duplicate());
    let iso = wrap_equation_script(script, &iso_cfg);
    assert!(iso.lines.len() >= 2);
    assert_eq!(iso.lines[0].trailing_op, iso.lines[1].leading_op);
    assert!(iso.lines[1].has_duplicated_leading_op);
    assert!(iso.chosen_breaks[0].duplicated);
}

#[test]
fn test_13_line_wrapper_alignment_modes_and_scene_tree_validation() {
    let script = "f(x) = a_1 + a_2 + a_3 + a_4 + a_5 + a_6 + a_7";

    // AlignToFirstRelation
    let align_rel = wrap_equation_script(
        script,
        &EqWrapConfig::new(150.0, 16.0).with_alignment(WrapAlignmentMode::AlignToFirstRelation {
            align_rhs_past_op: false,
            fallback_indent_em: 2.0,
        }),
    );
    assert!(align_rel.lines.len() >= 2);
    let rel_x = align_rel
        .aligned_relation_x_px
        .expect("should detect `=` alignment column");
    assert!(rel_x > 0.0);
    assert!(align_rel.lines[1].indent_x_px > 0.0);
    assert!(validate_scene_tree(&align_rel.to_scene_tree(4.0), None).is_valid());

    // HangingIndent
    let hanging = wrap_equation_script(
        script,
        &EqWrapConfig::new(150.0, 16.0)
            .with_alignment(WrapAlignmentMode::HangingIndent { indent_em: 1.5 }),
    );
    assert!(hanging.lines.len() >= 2);
    assert!(
        (hanging.lines[1].indent_x_px - 24.0).abs() < 1e-6 || hanging.lines[1].indent_x_px > 0.0
    );
    assert!(validate_scene_tree(&hanging.to_scene_tree(4.0), None).is_valid());

    // Multline
    let multline = wrap_equation_script(
        script,
        &EqWrapConfig::new(150.0, 16.0).with_alignment(WrapAlignmentMode::Multline),
    );
    assert!(multline.lines.len() >= 2);
    assert!((multline.lines[0].indent_x_px - 0.0).abs() < 1e-6);
    assert!(validate_scene_tree(&multline.to_scene_tree(4.0), None).is_valid());
}

#[test]
fn test_14_multi_syntax_hancom_typst_bidirectional_roundtrip() {
    // 1. Fraction `{a+b} over {c}` <-> `(a + b)/c`
    let typst_frac = hancom_to_typst("{a + b} over {c}");
    assert_eq!(typst_frac, "(a + b)/c");
    let ast_back = typst_to_ast(&typst_frac);
    assert!(matches!(ast_back, EqNode::Frac(_, _)));
    assert!(typst_to_hancom(&typst_frac).contains("OVER"));

    // 2. Integral with infinity limit `INT FROM 0 TO inf` <-> `integral_0^infinity`
    let typst_int = hancom_to_typst("INT FROM 0 TO inf");
    assert_eq!(typst_int, "integral_0^infinity");
    let ast_int = typst_to_ast(&typst_int);
    assert!(matches!(ast_int, EqNode::Limits { .. }));
    assert!(typst_to_hancom(&typst_int).contains("INT"));
    assert!(typst_to_hancom(&typst_int).contains("inf"));

    // 3. Square root & nth root
    assert_eq!(hancom_to_typst("sqrt{x}"), "sqrt(x)");
    assert!(matches!(typst_to_ast("sqrt(x)"), EqNode::Sqrt(_)));
    assert_eq!(hancom_to_typst("root{3}{x}"), "root(3, x)");
    assert!(matches!(typst_to_ast("root(3, x)"), EqNode::Root(_, _)));

    // 4. Matrix round-trip
    let typst_mat = hancom_to_typst("PMATRIX { 1 & 2 # 3 & 4 }");
    assert_eq!(typst_mat, "mat(1, 2; 3, 4)");
    match typst_to_ast(&typst_mat) {
        EqNode::Matrix { rows, .. } => {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].len(), 2);
            assert_eq!(rows[1].len(), 2);
        }
        other => panic!("expected Matrix from Typst mat(...), got {other:?}"),
    }
}

#[test]
fn test_15_multi_syntax_hancom_asciimath_bidirectional_roundtrip() {
    // Fraction
    let am_frac = hancom_to_asciimath("{a + b} over {c}");
    assert_eq!(am_frac, "(a + b)/c");
    assert!(matches!(asciimath_to_ast(&am_frac), EqNode::Frac(_, _)));
    assert!(asciimath_to_hancom(&am_frac).contains("OVER"));

    // Integral with infinity
    let am_int = hancom_to_asciimath("INT FROM 0 TO inf");
    assert_eq!(am_int, "int_0^oo");
    assert!(matches!(asciimath_to_ast(&am_int), EqNode::Limits { .. }));
    assert!(asciimath_to_hancom(&am_int).contains("inf"));

    // Roots
    assert_eq!(hancom_to_asciimath("sqrt{x + 1}"), "sqrt(x + 1)");
    assert_eq!(hancom_to_asciimath("root{3}{x}"), "root(3)(x)");
    assert!(matches!(asciimath_to_ast("root(3)(x)"), EqNode::Root(_, _)));

    // Bracket matrix `[[1, 2], [3, 4]]`
    let am_mat = hancom_to_asciimath("BMATRIX { 1 & 2 # 3 & 4 }");
    assert_eq!(am_mat, "[[1, 2], [3, 4]]");
    match asciimath_to_ast(&am_mat) {
        EqNode::Matrix { kind, rows, .. } => {
            assert_eq!(kind, MatrixKind::Bracket);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].len(), 2);
        }
        other => panic!("expected Bracket Matrix from AsciiMath, got {other:?}"),
    }

    // Greek + relations + accents
    let am_expr = hancom_to_asciimath("alpha + beta <= gamma");
    assert_eq!(am_expr, "alpha + beta <= gamma");
    assert!(asciimath_to_hancom("hat(x) + vec(v)").contains("HAT"));
    assert!(asciimath_to_hancom("hat(x) + vec(v)").contains("VEC"));
}

#[test]
fn test_16_multi_syntax_hancom_sympy_bidirectional_and_executable_script() {
    // Fraction
    assert_eq!(hancom_to_sympy("{a + b} over {c}"), "(a + b)/c");
    assert!(matches!(sympy_to_ast("(a + b)/c"), EqNode::Frac(_, _)));

    // Square root, nth root, power
    assert_eq!(hancom_to_sympy("sqrt{x}"), "sp.sqrt(x)");
    assert_eq!(hancom_to_sympy("root{3}{x}"), "sp.root(x, 3)");
    assert_eq!(hancom_to_sympy("x^2 + 2 x + 1"), "x**2 + 2*x + 1");

    // Integral & Sum & Matrix & Eq
    let sym_int = hancom_to_sympy("INT FROM 0 TO inf x^2 d x");
    assert_eq!(sym_int, "sp.Integral(x**2, (x, 0, sp.oo))");
    let ast_int_back = sympy_to_ast(&sym_int);
    assert!(ast_to_typst(&ast_int_back).contains("integral_0^infinity"));

    let sym_sum = hancom_to_sympy("SUM FROM {i = 1} TO n i^2");
    assert_eq!(sym_sum, "sp.Sum(i**2, (i, 1, n))");

    let sym_mat = hancom_to_sympy("BMATRIX { 1 & 2 # 3 & 4 }");
    assert_eq!(sym_mat, "sp.Matrix([[1, 2], [3, 4]])");
    match sympy_to_ast(&sym_mat) {
        EqNode::Matrix { rows, .. } => {
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].len(), 2);
        }
        other => panic!("expected Matrix from sp.Matrix, got {other:?}"),
    }

    let sym_eq = hancom_to_sympy("y = m x + b");
    assert_eq!(sym_eq, "sp.Eq(y, m*x + b)");
    assert!(sympy_to_hancom(&sym_eq).contains('='));

    // Executable Python script generation
    let ast = parse_math_syntax("{a + b} over {c} + sqrt{x}", MathSyntaxFormat::HancomEqEdit)
        .expect("parse");
    let py = emit_sympy_script(&ast, &SymPyConfig::default());
    assert!(py.contains("import sympy as sp"));
    assert!(py.contains("sp.symbols("));
    assert!(py.contains("expr = (a + b)/c + sp.sqrt(x)"));
}

#[test]
fn test_17_multi_syntax_cross_format_matrix_and_normalization() {
    // Typst -> SymPy
    let t2s = convert_math_syntax(
        "(a + b)/c + sqrt(x)",
        MathSyntaxFormat::Typst,
        MathSyntaxFormat::SymPy,
    )
    .expect("typst->sympy");
    assert_eq!(t2s, "(a + b)/c + sp.sqrt(x)");

    // AsciiMath -> Typst
    let a2t = convert_math_syntax(
        "int_0^oo alpha/beta",
        MathSyntaxFormat::AsciiMath,
        MathSyntaxFormat::Typst,
    )
    .expect("ascii->typst");
    assert_eq!(a2t, "integral_0^infinity alpha/beta");

    // SymPy -> AsciiMath
    let s2a = convert_math_syntax(
        "sp.sqrt(x**2 + 1)",
        MathSyntaxFormat::SymPy,
        MathSyntaxFormat::AsciiMath,
    )
    .expect("sympy->ascii");
    assert_eq!(s2a, "sqrt(x^2 + 1)");

    // AST normalization flattens nested Rows and normalizes PUA glyphs
    let nested = EqNode::Row(vec![
        EqNode::Row(vec![EqNode::Symbol("\u{F0E5}".to_string())]),
        EqNode::Row(vec![EqNode::Symbol("-".to_string())]),
    ]);
    let norm = normalize_eq_ast(&nested);
    assert_eq!(
        norm,
        EqNode::Row(vec![
            EqNode::Symbol("∑".to_string()),
            EqNode::Symbol("−".to_string()),
        ])
    );
}

#[test]
fn test_18_engine_pro2_custom_opentype_table_and_vector_constructs() {
    let custom_sfnt = MathTableBuilder::hancom()
        .edit_constants(|c| {
            c.fraction_rule_thickness = MathValueRecord::new(62);
            c.radical_rule_thickness = MathValueRecord::new(58);
        })
        .build()
        .to_minimal_sfnt()
        .expect("build SFNT");

    let engine = EqRenderPro2Engine::from_math_table_bytes(&custom_sfnt, 18.0)
        .expect("init engine from SFNT");

    let out = engine
        .render_hancom("INT FROM 0 TO inf {sqrt{x^2 + 1}} OVER {hat{x} + 1}")
        .expect("render complex equation");

    assert!(
        out.is_valid(),
        "validation issues: {:?}",
        out.validation.issues
    );
    assert_eq!(out.line_count, 1);
    // Synthesized at least: vector integral + vector radical + vector widehat
    assert!(
        out.vector_construct_count >= 3,
        "expected >= 3 vector constructs, got {}",
        out.vector_construct_count
    );
    assert!(out.width_px > 20.0 && out.height_px > 20.0);
    assert!(
        out.typst
            .as_deref()
            .is_some_and(|s| s.contains("integral_0^infinity"))
    );
    assert!(
        out.asciimath
            .as_deref()
            .is_some_and(|s| s.contains("int_0^oo"))
    );
    assert!(
        out.sympy
            .as_deref()
            .is_some_and(|s| s.contains("sp.Integral"))
    );
    assert!(!out.flatten_commands().is_empty());
}

#[test]
fn test_19_engine_pro2_narrow_column_wrapping_with_scene_validation() {
    let cfg = EqRenderPro2Config::new(16.0)
        .with_max_column_width(Some(135.0))
        .with_operator_break_style(OperatorBreakStyle::iso_80000_duplicate())
        .with_background(Some(PaintColor::WHITE))
        .with_padding(6.0);
    let engine = EqRenderPro2Engine::new(cfg);

    let inputs = [
        (
            MathSyntaxFormat::HancomEqEdit,
            "P(x) = c_0 + c_1 x + c_2 x^2 + c_3 x^3 + c_4 x^4",
        ),
        (
            MathSyntaxFormat::Typst,
            "y = alpha + beta + gamma + delta + epsilon + zeta",
        ),
        (
            MathSyntaxFormat::AsciiMath,
            "S = a + b + c + d + e + f + g + h",
        ),
        (
            MathSyntaxFormat::SymPy,
            "sp.Eq(y, a + b + c + d + e + f + g)",
        ),
    ];

    for (fmt, src) in inputs {
        let out = engine.render_syntax(src, fmt).expect("render wrapped");
        assert!(
            out.is_valid(),
            "{fmt:?} wrapped scene invalid: {:?}",
            out.validation.issues
        );
        assert!(
            out.line_count >= 2,
            "{fmt:?} expected wrapping into >=2 lines, got {}",
            out.line_count
        );
        assert!(out.wrapped.is_some());
        assert!(out.height_px > 30.0);
    }
}

#[test]
fn test_20_engine_pro2_edge_cases_and_adversarial_inputs() {
    // Non-finite font size, ultra-narrow column, empty input
    let weird_cfg = EqRenderPro2Config::new(f64::NAN)
        .with_max_column_width(Some(10.0))
        .with_padding(f64::INFINITY);
    let engine = EqRenderPro2Engine::new(weird_cfg);

    let empty_out = engine.render_hancom("").expect("empty hancom");
    assert!(empty_out.is_valid());
    assert!(empty_out.width_px >= 1.0 && empty_out.height_px >= 1.0);

    // Deeply nested Typst & SymPy expressions (DoS guard must terminate cleanly without stack overflow)
    let deep_typst = format!("{}x{}", "(".repeat(96), ")".repeat(96));
    let deep_out = engine.render_typst(&deep_typst).expect("deep typst");
    assert!(deep_out.is_valid());

    let deep_sympy = format!("{}x{}", "sp.sqrt(".repeat(96), ")".repeat(96));
    let deep_sym_out = engine.render_sympy(&deep_sympy).expect("deep sympy");
    assert!(deep_sym_out.is_valid());

    // Ultra-wide overbrace + radical stress test
    let metrics = VectorConstructMetrics::default_for_font_size(24.0);
    let huge_brace = synthesize_wide_accent(
        &WideAccentSpec::new(WideAccentKind::OverBrace, 520.0),
        &metrics,
    );
    assert!(validate_scene_tree(&huge_brace.to_scene_tree(2.0), None).is_valid());

    let tall_rad = synthesize_radical(
        &RadicalSpec::square_root(240.0, 110.0, 45.0).with_degree(14.0, 16.0),
        &metrics,
    );
    assert!(validate_scene_tree(&tall_rad.to_scene_tree(2.0), None).is_valid());
}

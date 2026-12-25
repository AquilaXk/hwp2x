//! Comprehensive test suite for `renderer::equation::engine_pro`.
//!
//! Covers all 5 subsystems (aligned systems, partitioned/bordered matrices,
//! commutative diagrams with crossing whiteout masks, Dirac bra-ket / staggered tensors /
//! Feynman slash / derivation annotations / chemical equilibrium arrows, and unified
//! MathML/OMML/LaTeX/Hancom Script rendering) plus strict Paint IR v2 `validate_scene_tree`
//! structural verification.

use super::*;
use crate::paint::{PaintColor, PaintCommand, validate_scene_tree};
use crate::renderer::equation::bridge::latex_to_ast;
use crate::renderer::equation::visual_pro::EqNumberSide;
use crate::renderer::equation::{EqNode, MatrixColAlign};

fn assert_scene_valid(scene: &AdvEquationScene, label: &str) {
    let report = validate_scene_tree(&scene.tree, None);
    assert!(
        report.is_valid(),
        "{label}: SceneLayerTree failed Paint IR validation: {:?}",
        report.issues
    );
    assert!(scene.width_px.is_finite() && scene.width_px > 0.0);
    assert!(scene.height_px.is_finite() && scene.height_px > 0.0);
    assert!(scene.baseline_px.is_finite());
    assert!(scene.math_axis_px.is_finite());
    assert!(
        !scene.flatten_commands().is_empty(),
        "{label}: expected non-empty commands"
    );
}

#[test]
fn test_align_multi_column_rl_widths_and_alignment() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = AlignedSystemSpec::new(
        AlignedEnvKind::Align,
        vec![
            AlignedRow::from_scripts(&["a + b + c", "= x", "u", "= 1"]),
            AlignedRow::from_scripts(&["d", "= y + z + w", "v + t", "= 200"]),
        ],
    );

    let layout = solve_aligned_system(&spec, &engine.ctx);
    assert_eq!(layout.columns.len(), 4);
    assert_eq!(layout.rows.len(), 2);

    // Alternating R-L-R-L column alignments.
    assert_eq!(layout.columns[0].align, MatrixColAlign::Right);
    assert_eq!(layout.columns[1].align, MatrixColAlign::Left);
    assert_eq!(layout.columns[2].align, MatrixColAlign::Right);
    assert_eq!(layout.columns[3].align, MatrixColAlign::Left);

    // Column 0 is right-aligned: both rows' col-0 right edges match `col[0].x_end_px`.
    let r0_c0 = layout.rows[0].cell_rects[0];
    let r1_c0 = layout.rows[1].cell_rects[0];
    assert!(r0_c0.width > r1_c0.width);
    assert!(((r0_c0.x + r0_c0.width) - layout.columns[0].x_end_px).abs() < 1e-6);
    assert!(((r1_c0.x + r1_c0.width) - layout.columns[0].x_end_px).abs() < 1e-6);

    // Column 1 is left-aligned: both rows' col-1 left edges match `col[1].x_start_px`.
    let r0_c1 = layout.rows[0].cell_rects[1];
    let r1_c1 = layout.rows[1].cell_rects[1];
    assert!((r0_c1.x - layout.columns[1].x_start_px).abs() < 1e-6);
    assert!((r1_c1.x - layout.columns[1].x_start_px).abs() < 1e-6);

    // Pair gap between pair (0,1) and pair (2,3) exceeds intra-pair gap.
    let pair_gap = layout.columns[2].x_start_px - layout.columns[1].x_end_px;
    let intra_gap = layout.columns[1].x_start_px - layout.columns[0].x_end_px;
    assert!(pair_gap >= spec.col_pair_gap_px - 1e-6);
    assert!(pair_gap > intra_gap);

    let scene = engine.render_aligned_system(&spec);
    assert_scene_valid(&scene, "align-4col");
}

#[test]
fn test_align_equation_numbers_sectioned_and_subequations() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // Sectioned numbering (1.1), (1.2), suppressed row, explicit tag (1.2a).
    let spec = AlignedSystemSpec::new(
        AlignedEnvKind::Align,
        vec![
            AlignedRow::from_scripts(&["E", "= m c^2"]),
            AlignedRow::from_scripts(&["p", "= m v"]).nonumber(),
            AlignedRow::from_scripts(&["F", "= m a"]),
            AlignedRow::from_scripts(&["W", "= F d"]).with_tag(EqTagSpec::SubEquation {
                base: "1.2".to_string(),
                sub_index: 0,
            }),
        ],
    )
    .with_numbering(AlignedTagNumbering::Sectioned {
        section: 1,
        start: 1,
    })
    .with_display_width(420.0);

    let layout = solve_aligned_system(&spec, &engine.ctx);
    assert_eq!(layout.rows[0].resolved_tag.as_deref(), Some("(1.1)"));
    assert_eq!(layout.rows[1].resolved_tag, None);
    assert_eq!(layout.rows[2].resolved_tag.as_deref(), Some("(1.2)"));
    assert_eq!(layout.rows[3].resolved_tag.as_deref(), Some("(1.2a)"));
    assert!(layout.rows[0].tag_rect.is_some());
    assert!(layout.rows[1].tag_rect.is_none());

    // Automatic sub-equation sequence (1.2a), (1.2b), (1.2c).
    let sub_spec = AlignedSystemSpec::new(
        AlignedEnvKind::Align,
        vec![
            AlignedRow::from_scripts(&["x", "= 1"]),
            AlignedRow::from_scripts(&["y", "= 2"]),
            AlignedRow::from_scripts(&["z", "= 3"]),
        ],
    )
    .with_numbering(AlignedTagNumbering::SubEquations {
        section: Some(1),
        equation: 2,
        start_letter: 0,
    });
    let sub_layout = solve_aligned_system(&sub_spec, &engine.ctx);
    assert_eq!(sub_layout.rows[0].resolved_tag.as_deref(), Some("(1.2a)"));
    assert_eq!(sub_layout.rows[1].resolved_tag.as_deref(), Some("(1.2b)"));
    assert_eq!(sub_layout.rows[2].resolved_tag.as_deref(), Some("(1.2c)"));

    assert_eq!(format_subequation_letter(0), "a");
    assert_eq!(format_subequation_letter(25), "z");
    assert_eq!(format_subequation_letter(26), "aa");
}

#[test]
fn test_align_tag_left_and_overflow_dropdown() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // Flush-left numbering (`leqno`) on wide line.
    let left_spec = AlignedSystemSpec::new(
        AlignedEnvKind::Align,
        vec![AlignedRow::from_scripts(&["a", "= b + c"])],
    )
    .with_tag_side(EqNumberSide::Left)
    .with_display_width(360.0);
    let left_layout = solve_aligned_system(&left_spec, &engine.ctx);
    let tag_r = left_layout.rows[0].tag_rect.expect("left tag rect");
    assert!((tag_r.x - 0.0).abs() < 1e-6);
    assert!(!left_layout.rows[0].tag_overflowed);
    assert!(tag_r.x + tag_r.width < left_layout.rows[0].cell_rects[0].x);

    // Tight display width triggers tag collision drop-down.
    let tight_spec = AlignedSystemSpec::new(
        AlignedEnvKind::Align,
        vec![AlignedRow::from_scripts(&[
            "x_1 + x_2 + x_3 + x_4",
            "= y_1 + y_2 + y_3 + y_4",
        ])],
    )
    .with_display_width(80.0);
    let tight_layout = solve_aligned_system(&tight_spec, &engine.ctx);
    assert!(tight_layout.rows[0].tag_overflowed);
    let drop_tag = tight_layout.rows[0].tag_rect.expect("dropped tag rect");
    assert!(drop_tag.y > tight_layout.rows[0].baseline_y_px);

    let scene = engine.render_aligned_system(&tight_spec);
    assert_scene_valid(&scene, "align-overflow-dropdown");
}

#[test]
fn test_cases_and_rcases_extensible_brace_height() {
    let engine = EquationEnginePro::with_font_size(16.0);

    let latex_cases = r"\begin{cases} \frac{1}{x^2 + 1} & x > 0 \\ 0 & x = 0 \\ -\frac{1}{x^2 + 1} & x < 0 \end{cases}";
    let cases_spec = parse_latex_aligned_env(latex_cases).expect("parse cases");
    assert_eq!(cases_spec.env, AlignedEnvKind::Cases);
    assert_eq!(cases_spec.rows.len(), 3);

    let cases_layout = solve_aligned_system(&cases_spec, &engine.ctx);
    let brace = cases_layout.brace_rect.expect("left curly brace for cases");
    let first_top = cases_layout.rows[0].y_top_px;
    let last_bot = cases_layout.rows[2].y_top_px + cases_layout.rows[2].height_px;
    let rows_span = last_bot - first_top;

    // Brace must span the entire 3-row block (including optical overhang) and sit left of col 0.
    assert!(
        cases_layout.brace_height_px >= rows_span,
        "cases brace height {} should be >= row span {}",
        cases_layout.brace_height_px,
        rows_span
    );
    assert!(brace.x + brace.width <= cases_layout.columns[0].x_start_px + 0.5);

    // Right-braced `rcases` places curly brace to the right of last column.
    let rcases_spec = AlignedSystemSpec::new(
        AlignedEnvKind::RCases,
        vec![
            AlignedRow::from_scripts(&["x + y = 5", ""]),
            AlignedRow::from_scripts(&["x - y = 1", ""]),
        ],
    );
    let rcases_layout = solve_aligned_system(&rcases_spec, &engine.ctx);
    let rbrace = rcases_layout
        .brace_rect
        .expect("right curly brace for rcases");
    let last_col_end = rcases_layout.columns.last().expect("col").x_end_px;
    assert!(rbrace.x >= last_col_end);
    assert!(rcases_layout.brace_height_px > 30.0);

    let scene = engine.render_aligned_system(&cases_spec);
    assert_scene_valid(&scene, "cases-brace");
    let rscene = engine.render_aligned_system(&rcases_spec);
    assert_scene_valid(&rscene, "rcases-brace");
}

#[test]
fn test_gather_split_eqnarray_and_hancom_piles() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // `eqnarray` uses 3-column R-C-L alignment.
    let eqn_spec =
        parse_latex_aligned_env(r"\begin{eqnarray} a + b &=& c \\ d &=& e + f \end{eqnarray}")
            .expect("parse eqnarray");
    assert_eq!(eqn_spec.env, AlignedEnvKind::EqnArray);
    let eqn_layout = solve_aligned_system(&eqn_spec, &engine.ctx);
    assert_eq!(eqn_layout.columns[0].align, MatrixColAlign::Right);
    assert_eq!(eqn_layout.columns[1].align, MatrixColAlign::Center);
    assert_eq!(eqn_layout.columns[2].align, MatrixColAlign::Left);

    // `gather` uses centered single-column alignment.
    let gather_spec =
        parse_latex_aligned_env(r"\begin{gather} x^2 + y^2 = 1 \\ \sin\theta = y \end{gather}")
            .expect("parse gather");
    let gather_layout = solve_aligned_system(&gather_spec, &engine.ctx);
    assert_eq!(gather_layout.columns[0].align, MatrixColAlign::Center);
    assert_eq!(gather_layout.rows[0].resolved_tag.as_deref(), Some("(1)"));
    assert_eq!(gather_layout.rows[1].resolved_tag.as_deref(), Some("(2)"));

    // Hancom `eqalign`, `pile`, `lpile`, `rpile`.
    let eqalign_spec =
        parse_hancom_aligned_env("eqalign { a & = b + c # x + y & = z }").expect("eqalign");
    assert_eq!(eqalign_spec.env, AlignedEnvKind::HancomEqAlign);
    let eqalign_layout = solve_aligned_system(&eqalign_spec, &engine.ctx);
    assert_eq!(eqalign_layout.columns[0].align, MatrixColAlign::Right);
    assert_eq!(eqalign_layout.columns[1].align, MatrixColAlign::Left);

    for (script, expected_align) in [
        ("pile { a # b + c }", MatrixColAlign::Center),
        ("lpile { a # b + c }", MatrixColAlign::Left),
        ("rpile { a # b + c }", MatrixColAlign::Right),
    ] {
        let pspec = parse_hancom_aligned_env(script).expect("hancom pile");
        let playout = solve_aligned_system(&pspec, &engine.ctx);
        assert_eq!(playout.columns[0].align, expected_align);
        let scene = engine.render_hancom_script(script);
        assert_scene_valid(&scene, script);
    }
}

#[test]
fn test_flalign_column_gap_balancing_and_intertext() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = AlignedSystemSpec::new(
        AlignedEnvKind::FlAlign,
        vec![
            AlignedRow::from_scripts(&["x", "= 1", "y", "= 2"]),
            AlignedRow::intertext("and substituting into the boundary condition yields"),
            AlignedRow::from_scripts(&["x + y", "= 3", "xy", "= 2"]),
        ],
    )
    .with_display_width(480.0);

    let layout = solve_aligned_system(&spec, &engine.ctx);
    assert_eq!(layout.rows.len(), 3);
    assert!(layout.rows[1].is_intertext);
    assert_eq!(layout.rows[1].resolved_tag, None);
    // In `flalign`, inter-pair gap stretches far beyond natural 24px gap to balance across 480px.
    let stretched_gap = layout.columns[2].x_start_px - layout.columns[1].x_end_px;
    assert!(
        stretched_gap > 100.0,
        "flalign should stretch pair gap, got {stretched_gap}"
    );
    // Row 0 and row 2 align on the exact same column 1 start despite the intertext row between them.
    assert!((layout.rows[0].cell_rects[1].x - layout.rows[2].cell_rects[1].x).abs() < 1e-6);

    let scene = engine.render_aligned_system(&spec);
    assert_scene_valid(&scene, "flalign-intertext");
}

#[test]
fn test_augmented_matrix_solid_vertical_partition_rule() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let left_a = vec![
        vec![
            MatrixCellContent::script("1"),
            MatrixCellContent::script("2"),
        ],
        vec![
            MatrixCellContent::script("3"),
            MatrixCellContent::script("4"),
        ],
        vec![
            MatrixCellContent::script("5"),
            MatrixCellContent::script("6"),
        ],
    ];
    let right_b = vec![
        vec![MatrixCellContent::script("7")],
        vec![MatrixCellContent::script("8")],
        vec![MatrixCellContent::script("9")],
    ];

    let spec = PartitionedMatrixSpec::augmented(
        left_a,
        right_b,
        MatrixDelimiterStyle::Bracket,
        PartitionRuleStyle::Solid,
    );
    let layout = solve_partitioned_matrix(&spec, &engine.ctx);

    assert_eq!(layout.col_widths.len(), 3);
    assert_eq!(layout.row_heights.len(), 3);
    assert_eq!(layout.vertical_rules.len(), 1);

    let rule = layout.vertical_rules[0];
    assert!(rule.is_vertical);
    assert_eq!(rule.boundary_index, 2);
    assert_eq!(rule.style, PartitionRuleStyle::Solid);
    assert!((rule.x1 - rule.x2).abs() < 1e-6);

    // Partition rule sits strictly between column 1 right edge and column 2 left edge.
    let col1_right = layout.col_x_offsets[1] + layout.col_widths[1];
    let col2_left = layout.col_x_offsets[2];
    assert!(rule.x1 > col1_right && rule.x1 < col2_left);

    // Vertical rule spans interior body height cleanly inside delimiters.
    assert!(rule.y1 >= layout.body_rect.y);
    assert!(rule.y2 <= layout.body_rect.y + layout.body_rect.height);
    assert!(rule.y2 - rule.y1 > layout.body_rect.height * 0.8);

    // Outer brackets present and enclose body.
    let ldelim = layout.left_delim_rect.expect("left bracket");
    let rdelim = layout.right_delim_rect.expect("right bracket");
    assert!(ldelim.x + ldelim.width <= layout.body_rect.x + 0.5);
    assert!(rdelim.x >= layout.body_rect.x + layout.body_rect.width - 0.5);

    let scene = engine.render_partitioned_matrix(&spec);
    assert_scene_valid(&scene, "augmented-matrix");
}

#[test]
fn test_block_matrix_dashed_and_double_partition_rules() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // 2x2 block matrix with dashed vertical + dashed horizontal partition rules + double right rule.
    let spec = PartitionedMatrixSpec::new(
        vec![
            vec![
                MatrixCellContent::script("A"),
                MatrixCellContent::script("B"),
                MatrixCellContent::script("x_1"),
            ],
            vec![
                MatrixCellContent::script("C"),
                MatrixCellContent::script("D"),
                MatrixCellContent::script("x_2"),
            ],
        ],
        MatrixDelimiterStyle::Paren,
    )
    .with_col_spec("c:c||r")
    .with_h_rule(1, PartitionRuleStyle::Dashed);

    let layout = solve_partitioned_matrix(&spec, &engine.ctx);
    assert_eq!(layout.vertical_rules.len(), 2);
    assert_eq!(layout.horizontal_rules.len(), 1);

    assert_eq!(layout.vertical_rules[0].style, PartitionRuleStyle::Dashed);
    assert_eq!(layout.vertical_rules[1].style, PartitionRuleStyle::Double);
    assert!(layout.vertical_rules[1].secondary_line.is_some());

    let hrule = layout.horizontal_rules[0];
    assert!(!hrule.is_vertical);
    assert_eq!(hrule.style, PartitionRuleStyle::Dashed);
    assert!((hrule.y1 - hrule.y2).abs() < 1e-6);
    assert!(hrule.y1 > layout.row_y_offsets[0] + layout.row_heights[0]);
    assert!(hrule.y1 < layout.row_y_offsets[1]);

    // Verify dashed stroke commands have non-empty dash_array.
    let has_dashed_stroke = layout.commands.iter().any(|cmd| {
        matches!(
            cmd,
            PaintCommand::StrokeLine { stroke, .. } if !stroke.dash_array.is_empty()
        )
    });
    assert!(has_dashed_stroke, "expected dashed StrokeLine command");

    let scene = engine.render_partitioned_matrix(&spec);
    assert_scene_valid(&scene, "block-matrix-dashed-double");
}

#[test]
fn test_bordermatrix_row_and_column_labels_outside_delimiters() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let latex = r"\bordermatrix{ & c_1 & c_2 \cr r_1 & 1 & 0 \cr r_2 & 0 & 1 }";
    let spec = parse_latex_matrix_env(latex).expect("parse bordermatrix");
    let layout = solve_partitioned_matrix(&spec, &engine.ctx);

    let ldelim = layout.left_delim_rect.expect("left paren");
    assert_eq!(layout.top_label_rects.len(), 2);
    assert_eq!(layout.left_label_rects.len(), 2);

    // Top column labels sit strictly above `body_rect.y`.
    for (c, opt_r) in layout.top_label_rects.iter().enumerate() {
        let r = opt_r.expect("top col label");
        assert!(
            r.y + r.height <= layout.body_rect.y + 0.5,
            "top label {c} overlaps matrix body"
        );
        // Horizontally centered over column `c`.
        let label_cx = r.x + r.width * 0.5;
        let col_cx = layout.col_x_offsets[c] + layout.col_widths[c] * 0.5;
        assert!((label_cx - col_cx).abs() < 1.0);
    }

    // Left row labels sit strictly left of the left delimiter.
    for (r_idx, opt_r) in layout.left_label_rects.iter().enumerate() {
        let r = opt_r.expect("left row label");
        assert!(
            r.x + r.width <= ldelim.x + 0.5,
            "left label {r_idx} overlaps left delimiter"
        );
    }

    let scene = engine.render_partitioned_matrix(&spec);
    assert_scene_valid(&scene, "bordermatrix");
}

#[test]
fn test_matrix_ellipsis_dots_geometry_and_slopes() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = PartitionedMatrixSpec::new(
        vec![
            vec![
                MatrixCellContent::script("a_{11}"),
                MatrixCellContent::ellipsis(MatrixEllipsisKind::Hdots),
                MatrixCellContent::script("a_{1n}"),
            ],
            vec![
                MatrixCellContent::ellipsis(MatrixEllipsisKind::Vdots),
                MatrixCellContent::ellipsis(MatrixEllipsisKind::Ddots),
                MatrixCellContent::ellipsis(MatrixEllipsisKind::Iddots),
            ],
            vec![MatrixCellContent::ellipsis(MatrixEllipsisKind::HdotsFor {
                cols: 3,
            })],
        ],
        MatrixDelimiterStyle::Bracket,
    );

    let layout = solve_partitioned_matrix(&spec, &engine.ctx);

    let hdots: Vec<&EllipsisDot> = layout
        .ellipsis_dots
        .iter()
        .filter(|d| d.kind == MatrixEllipsisKind::Hdots)
        .collect();
    assert_eq!(hdots.len(), 3);
    assert!((hdots[0].cy - hdots[2].cy).abs() < 1e-6);
    assert!(hdots[0].cx < hdots[1].cx && hdots[1].cx < hdots[2].cx);

    let vdots: Vec<&EllipsisDot> = layout
        .ellipsis_dots
        .iter()
        .filter(|d| d.kind == MatrixEllipsisKind::Vdots)
        .collect();
    assert_eq!(vdots.len(), 3);
    assert!((vdots[0].cx - vdots[2].cx).abs() < 1e-6);
    assert!(vdots[0].cy < vdots[1].cy && vdots[1].cy < vdots[2].cy);

    // `\ddots`: top-left to bottom-right (x increases AND y increases).
    let ddots: Vec<&EllipsisDot> = layout
        .ellipsis_dots
        .iter()
        .filter(|d| d.kind == MatrixEllipsisKind::Ddots)
        .collect();
    assert_eq!(ddots.len(), 3);
    assert!(ddots[0].cx < ddots[2].cx && ddots[0].cy < ddots[2].cy);

    // `\iddots`: bottom-left to top-right (x increases AND y decreases).
    let iddots: Vec<&EllipsisDot> = layout
        .ellipsis_dots
        .iter()
        .filter(|d| d.kind == MatrixEllipsisKind::Iddots)
        .collect();
    assert_eq!(iddots.len(), 3);
    assert!(iddots[0].cx < iddots[2].cx && iddots[0].cy > iddots[2].cy);

    // `\hdotsfor{3}` emits >= 3 dots spanning across columns 0..3.
    let hdotsfor: Vec<&EllipsisDot> = layout
        .ellipsis_dots
        .iter()
        .filter(|d| matches!(d.kind, MatrixEllipsisKind::HdotsFor { cols: 3 }))
        .collect();
    assert!(hdotsfor.len() >= 3);
    let span_x = hdotsfor.last().expect("last").cx - hdotsfor.first().expect("first").cx;
    assert!(span_x > layout.col_widths[0]);

    let scene = engine.render_partitioned_matrix(&spec);
    assert_scene_valid(&scene, "matrix-ellipsis-dots");
}

#[test]
fn test_commutative_diagram_cardinal_diagonal_and_arrow_styles() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = CommutativeDiagramSpec::new()
        .add_node(DiagramNode::from_script(0, 0, "A"))
        .add_node(DiagramNode::from_script(0, 1, "B"))
        .add_node(DiagramNode::from_script(1, 0, "C"))
        .add_node(DiagramNode::from_script(1, 1, "D"))
        .add_arrow(DiagramArrow::hook((0, 0), (0, 1)).with_label_script("i", ArrowLabelSide::Above))
        .add_arrow(
            DiagramArrow::two_head((0, 1), (1, 1)).with_label_script("p", ArrowLabelSide::Right),
        )
        .add_arrow(
            DiagramArrow::double((0, 0), (1, 0)).with_label_script("\\alpha", ArrowLabelSide::Left),
        )
        .add_arrow(
            DiagramArrow::dashed((1, 0), (1, 1)).with_label_script("u", ArrowLabelSide::Below),
        )
        .add_arrow(DiagramArrow::new((0, 0), (1, 1)).with_label_script("d", ArrowLabelSide::Auto));

    let layout = solve_commutative_diagram(&spec, &engine.ctx);
    assert_eq!(layout.rows, 2);
    assert_eq!(layout.cols, 2);
    assert_eq!(layout.nodes.len(), 4);
    assert_eq!(layout.arrows.len(), 5);

    // Every arrow has positive shaft length and non-empty arrowhead geometry.
    for ag in &layout.arrows {
        assert!(ag.shaft_length_px > 10.0);
        assert!(!ag.arrowhead_points.is_empty());
    }

    // Two-headed epimorphism arrow emits two arrowheads (8 vertices total).
    let two_head_arrow = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 1)
        .expect("two-head arrow");
    assert_eq!(two_head_arrow.arrowhead_points.len(), 8);

    // Ray-box clipping: top arrow starts strictly right of node (0,0) rect and ends left of (0,1).
    let node_a = layout
        .nodes
        .iter()
        .find(|n| (n.row, n.col) == (0, 0))
        .expect("A");
    let node_b = layout
        .nodes
        .iter()
        .find(|n| (n.row, n.col) == (0, 1))
        .expect("B");
    let top_arrow = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 0)
        .expect("top arrow");
    assert!(top_arrow.start.0 >= node_a.rect.x + node_a.rect.width);
    assert!(top_arrow.end.0 <= node_b.rect.x);

    let scene = engine.render_commutative_diagram(&spec);
    assert_scene_valid(&scene, "commutative-square-styles");
}

#[test]
fn test_commutative_diagram_bent_and_parallel_shifted_arrows() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = CommutativeDiagramSpec::new()
        .add_node(DiagramNode::from_script(0, 0, "X"))
        .add_node(DiagramNode::from_script(0, 1, "Y"))
        .add_arrow(
            DiagramArrow::new((0, 0), (0, 1))
                .with_bend(28.0)
                .with_label_script("f", ArrowLabelSide::Above),
        )
        .add_arrow(
            DiagramArrow::new((0, 0), (0, 1))
                .with_bend(-28.0)
                .with_label_script("g", ArrowLabelSide::Below),
        )
        .add_arrow(DiagramArrow::new((0, 0), (0, 1)).with_shift(4.0))
        .add_arrow(DiagramArrow::new((0, 0), (0, 1)).with_shift(-4.0));

    let layout = solve_commutative_diagram(&spec, &engine.ctx);
    let f_arr = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 0)
        .expect("f");
    let g_arr = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 1)
        .expect("g");
    assert!(f_arr.is_curved);
    assert!(g_arr.is_curved);
    // Positive bend curves upward (smaller y), negative bend curves downward (larger y).
    assert!(f_arr.control.1 < g_arr.control.1 - 5.0);

    // Parallel shifted straight arrows are vertically separated.
    let p1 = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 2)
        .expect("p1");
    let p2 = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 3)
        .expect("p2");
    assert!((p1.start.1 - p2.start.1).abs() > 6.0);

    let scene = engine.render_commutative_diagram(&spec);
    assert_scene_valid(&scene, "commutative-bent-parallel");
}

#[test]
fn test_commutative_diagram_crossing_detection_and_whiteout_mask() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = CommutativeDiagramSpec::new()
        .add_node(DiagramNode::from_script(0, 0, "A"))
        .add_node(DiagramNode::from_script(0, 1, "B"))
        .add_node(DiagramNode::from_script(1, 0, "C"))
        .add_node(DiagramNode::from_script(1, 1, "D"))
        // Diagonal 0: top-left -> bottom-right (passes UNDER)
        .add_arrow(DiagramArrow::new((0, 0), (1, 1)).with_z_priority(0))
        // Diagonal 1: bottom-left -> top-right (passes OVER with whiteout mask)
        .add_arrow(DiagramArrow::new((1, 0), (0, 1)).with_crossing_over(true));

    let layout = solve_commutative_diagram(&spec, &engine.ctx);
    assert_eq!(
        layout.crossings.len(),
        1,
        "expected exact 1 diagonal crossing"
    );
    let crossing = layout.crossings[0];
    assert_eq!(crossing.under_arrow_idx, 0);
    assert_eq!(crossing.over_arrow_idx, 1);
    assert!((0.35..=0.65).contains(&crossing.t_under));
    assert!((0.35..=0.65).contains(&crossing.t_over));

    let over_geom = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 1)
        .expect("over arrow");
    assert!(over_geom.emitted_whiteout);

    // Verify whiteout mask command (PaintColor::WHITE StrokePath) appears in emitted command stream
    // AFTER the under-arrow stroke and BEFORE the over-arrow stroke.
    let whiteout_pos = layout
        .commands
        .iter()
        .position(|cmd| matches!(cmd, PaintCommand::StrokePath { color, .. } if *color == PaintColor::WHITE))
        .expect("expected whiteout StrokePath command");
    let first_black_line = layout
        .commands
        .iter()
        .position(|cmd| matches!(cmd, PaintCommand::StrokeLine { color, .. } if *color == PaintColor::BLACK))
        .expect("expected under-arrow black StrokeLine");
    let last_black_line = layout
        .commands
        .iter()
        .rposition(|cmd| matches!(cmd, PaintCommand::StrokeLine { color, .. } if *color == PaintColor::BLACK))
        .expect("expected over-arrow black StrokeLine");
    assert!(first_black_line < whiteout_pos && whiteout_pos < last_black_line);

    let scene = engine.render_commutative_diagram(&spec);
    assert_eq!(scene.metrics.crossing_count, 1);
    assert_scene_valid(&scene, "commutative-crossing-whiteout");
}

#[test]
fn test_commutative_diagram_auto_labels_collision_free() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = CommutativeDiagramSpec::new()
        .add_node(DiagramNode::from_script(0, 0, "A"))
        .add_node(DiagramNode::from_script(0, 1, "B"))
        .add_node(DiagramNode::from_script(1, 0, "C"))
        .add_arrow(
            DiagramArrow::new((0, 0), (0, 1))
                .with_label_script("f", ArrowLabelSide::Above)
                .with_secondary_label(latex_to_ast("g"), ArrowLabelSide::Below),
        )
        .add_arrow(
            DiagramArrow::new((0, 0), (1, 0))
                .with_label_script("h", ArrowLabelSide::Left)
                .with_secondary_label(latex_to_ast("k"), ArrowLabelSide::Right),
        )
        .add_arrow(
            DiagramArrow::new((0, 1), (1, 0)).with_label_script("m", ArrowLabelSide::Center),
        );

    let layout = solve_commutative_diagram(&spec, &engine.ctx);
    let horiz = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 0)
        .expect("horiz");
    let above = horiz.primary_label_rect.expect("above");
    let below = horiz.secondary_label_rect.expect("below");
    let shaft_y = horiz.start.1;
    assert!(
        above.y + above.height < shaft_y,
        "above label must clear shaft"
    );
    assert!(below.y > shaft_y, "below label must clear shaft");

    let vert = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 1)
        .expect("vert");
    let left_lbl = vert.primary_label_rect.expect("left");
    let right_lbl = vert.secondary_label_rect.expect("right");
    let shaft_x = vert.start.0;
    assert!(
        left_lbl.x + left_lbl.width < shaft_x,
        "left label must clear vertical shaft"
    );
    assert!(
        right_lbl.x > shaft_x,
        "right label must clear vertical shaft"
    );

    let diag = layout
        .arrows
        .iter()
        .find(|a| a.arrow_index == 2)
        .expect("diag");
    assert!(diag.primary_label_rect.is_some());

    let scene = engine.render_commutative_diagram(&spec);
    assert_scene_valid(&scene, "commutative-labels");
}

#[test]
fn test_dirac_braket_and_mel_auto_scaling() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // Small ket vs tall fraction ket: delimiter bar height must auto-scale significantly taller!
    let small_ket = layout_dirac(&DiracKind::Ket(latex_to_ast("\\psi")), &engine.ctx);
    let tall_ket = layout_dirac(
        &DiracKind::Ket(latex_to_ast("\\frac{\\partial \\psi}{\\partial t}")),
        &engine.ctx,
    );
    assert!(
        tall_ket.bar_height_px > small_ket.bar_height_px * 1.35,
        "tall ket bar ({}) should auto-scale above small ket ({})",
        tall_ket.bar_height_px,
        small_ket.bar_height_px
    );

    // Matrix element `<n| H |m>` has left angle, 2 inner bars, right angle, and 3 content slots.
    let mel = layout_dirac(
        &DiracKind::MatrixElement(
            latex_to_ast("n"),
            latex_to_ast("\\frac{\\hat{p}^2}{2m}"),
            latex_to_ast("m"),
        ),
        &engine.ctx,
    );
    assert!(mel.left_delim_rect.is_some());
    assert!(mel.right_delim_rect.is_some());
    assert_eq!(mel.inner_bar_rects.len(), 2);
    assert_eq!(mel.content_rects.len(), 3);
    // All bars share uniform auto-scaled height.
    let l_h = mel.left_delim_rect.expect("left").height;
    let r_h = mel.right_delim_rect.expect("right").height;
    assert!((l_h - r_h).abs() < 1e-6);
    assert!((mel.inner_bar_rects[0].height - l_h).abs() < 1e-6);
    assert!((mel.inner_bar_rects[1].height - l_h).abs() < 1e-6);

    // Verify LaTeX physics macro parser + scene validation for `\mel` and `\braket`.
    let scene = engine.render_latex(r"\mel{a}{\frac{H}{2}}{b}");
    assert_scene_valid(&scene, "latex-mel");
    let braket_scene = engine.render_latex(r"\braket{\phi}{\psi}");
    assert_scene_valid(&braket_scene, "latex-braket");
}

#[test]
fn test_staggered_tensor_index_advances_and_phantoms() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // ExplicitSlots mode: `T^{\mu\nu}_{\phantom{\mu}\rho\sigma}`
    let explicit_spec = TensorSpec::from_script(
        "T",
        vec![
            TensorIndex::upper_script("\\mu"),
            TensorIndex::upper_script("\\nu"),
            TensorIndex::phantom_lower(latex_to_ast("\\mu")),
            TensorIndex::lower_script("\\rho"),
            TensorIndex::lower_script("\\sigma"),
        ],
    )
    .with_mode(TensorStaggerMode::ExplicitSlots);

    let ex_layout = layout_tensor(&explicit_spec, &engine.ctx);
    assert_eq!(ex_layout.placements.len(), 5);
    assert!(ex_layout.placements[2].is_phantom);
    assert!(!ex_layout.placements[3].is_phantom);

    // Upper indices sit above base baseline; lower indices sit below base baseline.
    assert!(ex_layout.placements[0].baseline_y_px < ex_layout.baseline_px);
    assert!(ex_layout.placements[3].baseline_y_px > ex_layout.baseline_px);

    // Because of `\phantom{\mu}` in lower slot 0, `\rho` (index 3) starts right of phantom width.
    assert!(ex_layout.placements[3].rect.x > ex_layout.placements[2].rect.x + 2.0);
    // `\sigma` starts right of `\rho`.
    assert!(
        ex_layout.placements[4].rect.x
            >= ex_layout.placements[3].rect.x + ex_layout.placements[3].rect.width
    );

    // Staggered mode: strict left-to-right monotonic non-overlapping horizontal advance across all slots.
    let staggered_spec = TensorSpec::from_script(
        "R",
        vec![
            TensorIndex::upper_script("\\mu"),
            TensorIndex::lower_script("\\nu"),
            TensorIndex::lower_script("\\rho"),
            TensorIndex::lower_script("\\sigma"),
        ],
    )
    .with_mode(TensorStaggerMode::Staggered);
    let st_layout = layout_tensor(&staggered_spec, &engine.ctx);
    for pair in st_layout.placements.windows(2) {
        assert!(
            pair[1].rect.x >= pair[0].rect.x + pair[0].rect.width,
            "staggered tensor slots must advance monotonically without horizontal overlap"
        );
    }

    let scene = engine.render_physics_expression(&PhysicsExpr::Tensor(explicit_spec));
    assert_scene_valid(&scene, "staggered-tensor");
}

#[test]
fn test_feynman_slash_and_derivation_annotations() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // Feynman slash `\slashed{\partial}` has positive-slope forward diagonal through optical center.
    let slash_spec = FeynmanSlashSpec::from_script("\\partial");
    let slash_layout = layout_feynman_slash(&slash_spec, &engine.ctx);
    assert!(slash_layout.slash_start.0 < slash_layout.slash_end.0);
    assert!(slash_layout.slash_start.1 > slash_layout.slash_end.1);
    let mid_x = 0.5 * (slash_layout.slash_start.0 + slash_layout.slash_end.0);
    let body_cx = slash_layout.body_rect.x + slash_layout.body_rect.width * 0.5;
    assert!((mid_x - body_cx).abs() < 1e-6);

    // `\boxed`, `\colorbox`, `\cancelto{0}{x}`, `\bcancel`, `\xcancel`, `\underbrace`.
    let boxed = layout_annotated_expr(
        &AnnotatedExprSpec::boxed(latex_to_ast("E = mc^2")),
        &engine.ctx,
    );
    assert!(boxed.width_px > boxed.body_rect.width);
    assert!(boxed.height_px > boxed.body_rect.height);

    let cancelto = layout_annotated_expr(
        &AnnotatedExprSpec::cancel(latex_to_ast("k_B T"), Some(latex_to_ast("0"))),
        &engine.ctx,
    );
    assert_eq!(cancelto.cancel_segments.len(), 1);
    assert!(cancelto.to_value_rect.is_some());

    let bcancel =
        layout_annotated_expr(&AnnotatedExprSpec::bcancel(latex_to_ast("x")), &engine.ctx);
    assert_eq!(bcancel.cancel_segments.len(), 1);
    // Backward slash goes top-left -> bottom-right.
    let (bp0, bp1) = bcancel.cancel_segments[0];
    assert!(bp0.0 < bp1.0 && bp0.1 < bp1.1);

    let xcancel = layout_annotated_expr(
        &AnnotatedExprSpec::xcancel(latex_to_ast("x + y")),
        &engine.ctx,
    );
    assert_eq!(xcancel.cancel_segments.len(), 2);

    let underbrace = layout_annotated_expr(
        &AnnotatedExprSpec {
            body: latex_to_ast("a + b + c"),
            annotation: DerivationAnnotationKind::UnderBrace {
                label: Box::new(latex_to_ast("= 0")),
            },
        },
        &engine.ctx,
    );
    assert!(underbrace.height_px > underbrace.body_rect.height);

    // Composite physics derivation row with all elements combined + scene validation.
    let combined = PhysicsExpr::Row(vec![
        PhysicsExpr::FeynmanSlash(FeynmanSlashSpec::from_script("D")),
        PhysicsExpr::Node(latex_to_ast("\\psi =")),
        PhysicsExpr::Annotated(AnnotatedExprSpec::boxed(latex_to_ast("0"))),
    ]);
    let scene = engine.render_physics_expression(&combined);
    assert_scene_valid(&scene, "feynman-and-annotations");
}

#[test]
fn test_chemical_reaction_equilibrium_arrows_with_conditions() {
    let engine = EquationEnginePro::with_font_size(16.0);

    // Long above/below conditions must auto-stretch the equilibrium shaft past `min_length_px`.
    let eq_arrow = ChemArrowSpec::new(EquilibriumArrowKind::Equilibrium)
        .with_conditions(Some("Pt, 500 K"), Some("1 atm, H_2SO_4"));
    let rxn = ChemReactionSpec::simple("2 H_2 + O_2", eq_arrow, "2 H_2O");
    let layout = layout_chem_reaction(&rxn, &engine.ctx);
    assert_eq!(layout.term_rects.len(), 3);
    assert_eq!(layout.arrows.len(), 1);

    let ag = layout.arrows[0];
    let above_r = ag.above_rect.expect("above condition rect");
    let below_r = ag.below_rect.expect("below condition rect");
    assert!(ag.shaft_length_px > above_r.width);
    assert!(ag.shaft_length_px > below_r.width);
    // Above condition sits strictly above shaft band; below sits strictly below.
    assert!(above_r.y + above_r.height <= ag.shaft_rect.y + 0.5);
    assert!(below_r.y >= ag.shaft_rect.y + ag.shaft_rect.height - 0.5);

    // Check forward-biased equilibrium, resonance, and no-reaction variants all validate cleanly.
    for kind in [
        EquilibriumArrowKind::Forward,
        EquilibriumArrowKind::Backward,
        EquilibriumArrowKind::EquilibriumForwardBiased,
        EquilibriumArrowKind::EquilibriumBackwardBiased,
        EquilibriumArrowKind::Resonance,
        EquilibriumArrowKind::NoReaction,
    ] {
        let s = ChemReactionSpec::simple("A", ChemArrowSpec::new(kind), "B");
        let sc = engine.render_chemical_reaction(&s);
        assert_scene_valid(&sc, "chem-reaction-variant");
    }

    let scene = engine.render_chemical_reaction(&rxn);
    assert_scene_valid(&scene, "chem-equilibrium-conditions");
}

#[test]
fn test_engine_pro_unified_mathml_omml_latex_hancom_scene_validation() {
    let engine = EquationEnginePro::new(
        MathStyleContext::new(16.0)
            .with_background(Some(PaintColor::WHITE))
            .with_padding(6.0),
    );

    // 1. W3C Presentation MathML 3.0
    let mathml = r#"<math xmlns="http://www.w3.org/1998/Math/MathML"><mfrac><mrow><mi>a</mi><mo>+</mo><mi>b</mi></mrow><mn>2</mn></mfrac></math>"#;
    let mml_scene = engine.render_mathml(mathml).expect("render mathml");
    assert_eq!(mml_scene.kind, AdvEquationKind::MathMl);
    assert_scene_valid(&mml_scene, "mathml");
    assert!(mml_scene.speech.is_some());

    // 2. Office Open XML Math (OMML)
    let omml = r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><m:f><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f></m:oMath>"#;
    let omml_scene = engine.render_omml(omml).expect("render omml");
    assert_eq!(omml_scene.kind, AdvEquationKind::Omml);
    assert_scene_valid(&omml_scene, "omml");

    // 3. LaTeX dispatch (aligned, matrix, physics, general)
    for latex in [
        r"\begin{align} x &= 1 \\ y &= 2 \end{align}",
        r"\begin{bmatrix} 1 & 2 \\ 3 & 4 \end{bmatrix}",
        r"\slashed{p}",
        r"\cancel{x}",
        r"\boxed{a^2 + b^2 = c^2}",
        r"\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}",
    ] {
        let sc = engine.render_latex(latex);
        assert_eq!(sc.kind, AdvEquationKind::Latex);
        assert_scene_valid(&sc, latex);
    }

    // 4. Hancom script dispatch
    let h_scene = engine.render_hancom_script("sqrt { x^2 + y^2 } over 2");
    assert_eq!(h_scene.kind, AdvEquationKind::HancomScript);
    assert_scene_valid(&h_scene, "hancom-script");

    // 5. Unified enum dispatch + v1 PageLayerTree lowering interop
    let unified = engine
        .render_unified(&AdvEquationInput::Ast(EqNode::Symbol("Ω".to_string())))
        .expect("render unified");
    assert_scene_valid(&unified, "unified-ast");
    let v1_page = unified.to_v1_page();
    assert!((v1_page.width_px - unified.width_px).abs() < 1e-6);
    assert!((v1_page.height_px - unified.height_px).abs() < 1e-6);
}

#[test]
fn test_latex_column_spec_parser_all_rule_styles() {
    let (aligns, vrules) = parse_column_spec("|l:c||r.");
    assert_eq!(
        aligns,
        vec![
            MatrixColAlign::Left,
            MatrixColAlign::Center,
            MatrixColAlign::Right
        ]
    );
    assert_eq!(
        vrules,
        vec![
            PartitionRuleStyle::Solid,
            PartitionRuleStyle::Dashed,
            PartitionRuleStyle::Double,
            PartitionRuleStyle::Dotted,
        ]
    );
}

#[test]
fn test_latex_array_with_hline_hdashline_and_multicolumn() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let latex = r"\begin{array}{cc|r} \hline \multicolumn{2}{c}{Header} & Total \\ \hdashline 1 & 2 & 3 \\ 4 & 5 & 9 \\ \hline \end{array}";
    let spec = parse_latex_matrix_env(latex).expect("parse array");
    let layout = solve_partitioned_matrix(&spec, &engine.ctx);

    assert_eq!(layout.col_widths.len(), 3);
    assert_eq!(layout.row_heights.len(), 3);
    assert_eq!(layout.vertical_rules.len(), 1);
    assert_eq!(layout.horizontal_rules.len(), 3);
    assert_eq!(layout.horizontal_rules[0].style, PartitionRuleStyle::Solid);
    assert_eq!(layout.horizontal_rules[1].style, PartitionRuleStyle::Dashed);
    assert_eq!(layout.horizontal_rules[2].style, PartitionRuleStyle::Solid);

    let scene = engine.render_partitioned_matrix(&spec);
    assert_scene_valid(&scene, "latex-array-multicolumn");
}

#[test]
fn test_commutative_diagram_self_loop_and_squiggly_arrow() {
    let engine = EquationEnginePro::with_font_size(16.0);
    let spec = CommutativeDiagramSpec::new()
        .add_node(DiagramNode::from_script(0, 0, "M"))
        .add_node(DiagramNode::from_script(0, 1, "N"))
        .add_arrow(DiagramArrow::new((0, 0), (0, 0)).with_label_script("e", ArrowLabelSide::Above))
        .add_arrow(
            DiagramArrow::new((0, 0), (0, 1))
                .with_shaft(ArrowShaftKind::Squiggly)
                .with_tail(ArrowTailKind::Bar)
                .with_label_script("\\phi", ArrowLabelSide::Below),
        );

    let layout = solve_commutative_diagram(&spec, &engine.ctx);
    assert_eq!(layout.arrows.len(), 2);
    assert!(layout.arrows[0].is_curved);
    assert!(layout.arrows[1].shaft_length_px > 10.0);

    let scene = engine.render_commutative_diagram(&spec);
    assert_scene_valid(&scene, "commutative-self-loop-squiggly");
}

#[test]
fn test_physics_colorbox_and_outer_product_macros() {
    let engine = EquationEnginePro::with_font_size(16.0);

    let cb = engine.render_latex(r"\colorbox{yellow}{x + 1}");
    assert_scene_valid(&cb, "colorbox");
    let has_fill_rect = cb
        .flatten_commands()
        .iter()
        .any(|c| matches!(c, PaintCommand::FillRect { .. }));
    assert!(has_fill_rect, "colorbox should emit FillRect background");

    let op = engine.render_latex(r"\ketbra{\psi}{\phi}");
    assert_scene_valid(&op, "ketbra");
    assert!(op.metrics.vector_path_count > 0 || op.metrics.line_count > 0);
}

#[test]
fn test_empty_and_non_finite_resilience_validates_cleanly() {
    // Non-finite font size, padding, and empty environments must never produce NaN or invalid SceneLayerTree.
    let ctx = MathStyleContext::new(f64::NAN)
        .with_padding(f64::INFINITY)
        .with_column_width(Some(f64::NEG_INFINITY));
    let engine = EquationEnginePro::new(ctx);

    let empty_align =
        engine.render_aligned_system(&AlignedSystemSpec::new(AlignedEnvKind::Align, Vec::new()));
    assert!(validate_scene_tree(&empty_align.tree, None).is_valid());

    let empty_matrix = engine.render_partitioned_matrix(&PartitionedMatrixSpec::new(
        Vec::new(),
        MatrixDelimiterStyle::Bracket,
    ));
    assert!(validate_scene_tree(&empty_matrix.tree, None).is_valid());

    let empty_diag = engine.render_commutative_diagram(&CommutativeDiagramSpec::new());
    assert!(validate_scene_tree(&empty_diag.tree, None).is_valid());

    let empty_rxn = engine.render_chemical_reaction(&ChemReactionSpec::new(Vec::new()));
    assert!(validate_scene_tree(&empty_rxn.tree, None).is_valid());
}

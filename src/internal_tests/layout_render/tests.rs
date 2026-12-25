//! Comprehensive Layout & Rendering Integration Test Suite (`tests/layout_render_suite.rs`).
//!
//! Covers behavioral contracts, geometric invariants, edge cases, and full E2E pipelines across:
//! 1. Deep Typesetting (`renderer::typeset`)
//! 2. Deep 2D Float Placement & Table Layout (`renderer::float_placement`, `renderer::table_layout`)
//! 3. Equation Script v6.0 & Drawing Shapes (`renderer::equation`, `renderer::shapes`)
//! 4. Deep Pagination & Paint IR v2 Backends (`renderer::pagination`, `paint`, `svg`, `png`, `pdf`, `html_export`)

use crate::model::fills::{
    BorderLineStyle, CenterLineKind, DiagonalShape, DiagonalSpec, FillBrush, GradientFill,
    GradientKind, HatchStyle as ModelHatchStyle, ImageEffect, ImageFill, ImageFillMode,
    RichBorderEdge, RichBorderFill, SolidFill,
};
use crate::model::shapes::{
    ArrowSize, ArrowSpec, ArrowStyle, CaptionSide, CheckState, CommonObjAttr, ContainerShape,
    CurveSegmentType, CurveShape, DrawingGeometry, FormControlKind, FormObject, HorzObjAlign,
    HorzRelTo, PolygonShape, RectShape, RichShapeObject, ScrollBarOrientation, ShapeBorderLine,
    ShapeComponentAttr, ShapeShadow, ShapeShadowType, TextArtAlign, TextArtShape, TextArtShapeType,
    TextFlowSide, VertObjAlign, VertRelTo,
};
use crate::model::table::{CellBreakMode, CellRotation, RichTable, RichTableCell};
use crate::model::{
    Alignment, ApplyPageTarget, BinDataItem, BookmarkControl, BreakLatinWord, BreakNonLatinWord,
    CharOverlap, CharOverlapBorder, CharShape, ColDef, ColumnDirection, ColumnType, DocInfo,
    DocInfoExt, Document, DocumentLossless, EndnoteShape, EquationObject, FieldControl, FieldKind,
    FontFace, FootnoteObject, FootnoteShape, ForbiddenChar, HeadingKind, HiddenComment,
    HyperlinkControl, InlineControl, LineNumberRestart, LineNumberShape, MasterPageTarget,
    MemoEntry, NoteNumberingRule, OutlineType, PageBorderBasis, PageBorderFill, PageDef,
    PageFillArea, PageHidingFlags, ParaShape, Paragraph, ParagraphExt, PictureObject,
    RichHeaderFooter, RichInlineControl, RichMasterPage, RichTabDef, RichTabStop, RubyAlign,
    RubyPosition, RubyText, Run, ScriptGroup, SectionDef, ShadowType, SymMark, TabAlign, Table,
    TableCell, TablePageBreak, TableRow, TextWrapMode, TrackChange, TrackChangeAuthor,
    TrackChangeKind, TrackChangeMarker, TrackChangeMarkerKind, TrackChangeViewMode, UnderlineKind,
    VerticalTextMode, WatermarkSpec,
};
use crate::paint::{
    BorderLineStyle as PaintBorderStyle, EmbossMode, LayerNode, LinkTarget, PaintBrush, PaintColor,
    PaintCommand, PaintOp, PaintPlane, PaintValidator, PathVerb, ReplayPlane, ResourceArena,
    SemanticRole, TextShadowKind, UnderlinePosition,
};
use crate::parser;
use crate::renderer::equation::{
    BenzeneStyle, EqDecoration, EqFontStyle, MatrixKind, PhantomKind, layout_equation,
    layout_equation_to_commands, layout_equation_to_layer, parse_equation,
};
use crate::renderer::float_placement::{
    AnchorContext, CaptionSpec, ContourPolygon, FloatBox, FloatExclusionField, FloatMargins,
    FloatPlacementEngine, FloatPlacementRequest, FloatWrapMode, compute_caption_layout,
    rects_overlap, resolve_float_rect, resolve_horz_align, union_rects,
};
use crate::renderer::font_env::{FontCategory, FontEnvironment};
use crate::renderer::html_export::{
    FixedHtmlOptions, SemanticHtmlOptions, render_document_lossless_to_semantic_html,
    render_document_to_semantic_html, render_paint_document_to_fixed_html,
};
use crate::renderer::layout::{
    RenderProfile, layout_document_to_paint_document, layout_lossless_to_paint_document,
};
use crate::renderer::pagination::{
    BodyLineNoteRef, ColumnBandItem, ColumnGeometry, EndnoteCollector, LineNumberState,
    MeasuredNote, MeasuredNoteLine, MemoCalloutInput, NoteCounterState, TRACK_CHANGE_ALL_MARKUP,
    TrackedSegmentKind, compute_page_border_and_fill_rects, converge_page_footnotes,
    effective_page_hiding, emit_column_separators, emit_endnotes_paginated,
    emit_hidden_comment_indicator, emit_line_number_command, emit_margin_change_bar,
    emit_page_border_fill, emit_page_footnotes, emit_tracked_line_commands, emit_watermark,
    layout_and_emit_memo_balloons, layout_balanced_newspaper_columns, layout_newspaper_columns,
    layout_parallel_columns, master_page_paint_plane, resolve_track_change_segments,
    select_footer_for_page, select_header_for_page, select_master_pages_for_page,
    should_suppress_clickhere_field,
};
use crate::renderer::pdf::{PdfRenderOptions, render_paint_document_to_pdf};
use crate::renderer::png::render_paint_document_to_pngs;
use crate::renderer::shapes::arrows::{
    arrow_dimensions, build_arrow_commands, compute_arrow_trim_px, trim_line_segment,
};
use crate::renderer::shapes::forms::{FormTypography, render_form_object};
use crate::renderer::shapes::textart::{TextArtWarp, warp_point};
use crate::renderer::shapes::{ShapeRenderContext, render_shape, render_shape_to_commands};
use crate::renderer::svg::render_paint_document_to_svg;
use crate::renderer::table_layout::{
    CellContentMetrics, CellLineSlice, CellPadding, ColumnSizingMode, IrregularCellInput,
    MAX_NESTED_TABLE_DEPTH, ResolvedImageFillAsset, RowHeightDistribution, SplitConfig,
    TableDepthError, TableGrid, apply_hwp5_alpha, border_style_priority, build_gradient_brush,
    compute_cell_text_box, emit_border_edge_commands, emit_cell_diagonals, emit_fill_brush,
    emit_table_fills, layout_table, position_table, resolve_shared_edge, split_table_across_pages,
};
use crate::renderer::typeset::{
    BidiDirection, DecoratedRunGeometry, HANCOM_PRINT_QUANTUM_PX, KinsokuRules, LineBreakKind,
    TabSegmentInput, TypesetContext, VerticalGlyphOrientation, VerticalLayoutConfig,
    VerticalSegment, apply_condense_to_clusters, apply_line_alignment, break_into_lines,
    build_outline_stroke_style, build_text_decorations, can_break_between,
    emit_char_overlap_commands, emit_decoration_commands, emit_tab_leader_command,
    emit_vertical_paint_commands, expand_tab_leader_to_primitives, layout_vertical_segments,
    model_to_paint_border_style, resolve_bidi_runs, resolve_script_style, shape_text_run,
    solve_char_overlap, solve_ruby_layout, solve_tab_stop, vertical_punctuation_substitute,
};
use crate::units::{ColorRef, HwpUnit, Margins, RectPx};
use std::path::PathBuf;

// ── Shared Helpers ────────────────────────────────────────────────────────────

/// Build a valid, tiny RGBA PNG byte buffer (`w × h`, solid color) using the `png` crate.
fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut buf, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let pixels: Vec<u8> = std::iter::repeat_n(rgba, (w * h) as usize)
            .flatten()
            .collect();
        writer.write_image_data(&pixels).expect("png data");
    }
    buf
}

/// Decode a PNG buffer and return `(width, height, non_white_pixel_count)`.
fn decode_png_non_white_pixels(bytes: &[u8]) -> (u32, u32, usize) {
    assert!(
        bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "PNG must start with canonical 8-byte signature"
    );
    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("valid PNG stream");
    let mut img = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut img).expect("decode PNG frame");
    let stride = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        _ => 4,
    };
    let mut non_white = 0usize;
    for px in img[..info.buffer_size()].chunks_exact(stride) {
        let is_white = match stride {
            4 => px[0] >= 252 && px[1] >= 252 && px[2] >= 252,
            3 => px[0] >= 252 && px[1] >= 252 && px[2] >= 252,
            _ => px[0] >= 252,
        };
        if !is_white {
            non_white += 1;
        }
    }
    (info.width, info.height, non_white)
}

/// Helper constructor for a blank `Table` with custom rows.
fn make_table(row_count: u16, col_count: u16, repeat_header: bool, rows: Vec<TableRow>) -> Table {
    Table {
        id: 1,
        row_count,
        col_count,
        width: HwpUnit::from_px(240.0),
        height: HwpUnit::ZERO,
        cell_spacing: HwpUnit::ZERO,
        page_break: TablePageBreak::Cell,
        repeat_header,
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        outer_margin: Margins::default(),
        border_fill_id: 0,
        rows,
    }
}

/// Verify all coordinates inside a PaintCommand slice are finite and Save/Restore/Clip are balanced.
fn assert_commands_finite_and_balanced(cmds: &[PaintCommand], label: &str) {
    let mut save_depth: i32 = 0;
    let mut clip_depth: i32 = 0;
    for cmd in cmds {
        match cmd {
            PaintCommand::Save => save_depth += 1,
            PaintCommand::Restore => {
                save_depth -= 1;
                assert!(save_depth >= 0, "{label}: unbalanced Restore");
            }
            PaintCommand::PushClip { .. } => clip_depth += 1,
            PaintCommand::PopClip => {
                clip_depth -= 1;
                assert!(clip_depth >= 0, "{label}: unbalanced PopClip");
            }
            PaintCommand::StrokeLine { x1, y1, x2, y2, .. } => {
                assert!(
                    x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite(),
                    "{label}: non-finite StrokeLine"
                );
            }
            PaintCommand::FillRect { rect, .. } | PaintCommand::StrokeRect { rect, .. } => {
                assert!(
                    rect.x.is_finite()
                        && rect.y.is_finite()
                        && rect.width.is_finite()
                        && rect.height.is_finite(),
                    "{label}: non-finite rect"
                );
            }
            PaintCommand::DrawText {
                x,
                y,
                font_size_px,
                width_px,
                ..
            } => {
                assert!(
                    x.is_finite()
                        && y.is_finite()
                        && font_size_px.is_finite()
                        && width_px.is_finite(),
                    "{label}: non-finite DrawText"
                );
            }
            PaintCommand::DrawEllipse { cx, cy, rx, ry, .. } => {
                assert!(
                    cx.is_finite() && cy.is_finite() && rx.is_finite() && ry.is_finite(),
                    "{label}: non-finite DrawEllipse"
                );
            }
            PaintCommand::FillPath { path, .. } | PaintCommand::StrokePath { path, .. } => {
                for v in &path.verbs {
                    match *v {
                        PathVerb::MoveTo { x, y } | PathVerb::LineTo { x, y } => {
                            assert!(
                                x.is_finite() && y.is_finite(),
                                "{label}: non-finite path pt"
                            );
                        }
                        PathVerb::QuadTo { x1, y1, x, y } => {
                            assert!(
                                x1.is_finite() && y1.is_finite() && x.is_finite() && y.is_finite(),
                                "{label}: non-finite QuadTo"
                            );
                        }
                        PathVerb::CubicTo {
                            x1,
                            y1,
                            x2,
                            y2,
                            x,
                            y,
                        } => {
                            assert!(
                                x1.is_finite()
                                    && y1.is_finite()
                                    && x2.is_finite()
                                    && y2.is_finite()
                                    && x.is_finite()
                                    && y.is_finite(),
                                "{label}: non-finite CubicTo"
                            );
                        }
                        PathVerb::Close => {}
                    }
                }
            }
            _ => {}
        }
    }
    assert_eq!(save_depth, 0, "{label}: unclosed Save commands");
    assert_eq!(clip_depth, 0, "{label}: unclosed PushClip commands");
}

/// Recursively collect all leaf PaintCommands inside a `LayerNode` and verify finiteness/balance.
fn collect_layer_commands(node: &LayerNode, out: &mut Vec<PaintCommand>) {
    match node {
        LayerNode::Leaf { commands } => out.extend(commands.iter().cloned()),
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            for c in children {
                collect_layer_commands(c, out);
            }
        }
        LayerNode::Transform { child, .. }
        | LayerNode::Clip { child, .. }
        | LayerNode::Opacity { child, .. } => collect_layer_commands(child, out),
    }
}

fn assert_layer_node_valid(node: &LayerNode, label: &str) -> usize {
    let mut cmds = Vec::new();
    collect_layer_commands(node, &mut cmds);
    assert_commands_finite_and_balanced(&cmds, label);
    cmds.len()
}

/// Build a 7-script `DocInfo` + `CharShape` with distinct font IDs, ratios, spacings,
/// relative sizes, and vertical offsets for each of the 7 Hancom script slots.
fn build_seven_script_doc_info() -> (DocInfo, CharShape) {
    let cs = CharShape {
        id: 0,
        font_ids: [0, 1, 2, 3, 4, 5, 6],
        base_size: HwpUnit::from_pt(12.0),
        ratios: [100, 110, 95, 105, 90, 120, 85],
        spacings: [0, 5, -5, 10, 2, 0, -3],
        rel_sizes: [100, 90, 110, 95, 85, 125, 80],
        char_offsets: [0, 10, -10, 5, 0, -15, 20],
        ..Default::default()
    };
    let doc_info = DocInfo {
        fonts: vec![
            FontFace::new(0, "Batang").with_script(ScriptGroup::Hangul),
            FontFace::new(1, "Times New Roman").with_script(ScriptGroup::Latin),
            FontFace::new(2, "HanjaSerif").with_script(ScriptGroup::Hanja),
            FontFace::new(3, "MS Mincho").with_script(ScriptGroup::Japanese),
            FontFace::new(4, "Noto Sans").with_script(ScriptGroup::Other),
            FontFace::new(5, "Cambria Math").with_script(ScriptGroup::Symbol),
            FontFace::new(6, "Haansoft Dotum").with_script(ScriptGroup::User),
        ],
        char_shapes: vec![cs.clone()],
        ..Default::default()
    };
    (doc_info, cs)
}

// ============================================================================
// 1. DEEP TYPESETTING (`src/renderer/typeset/**`)
// ============================================================================

#[test]
fn typeset_seven_script_dispatch_per_script_metrics_autospace_and_condense() {
    let (doc_info, cs) = build_seven_script_doc_info();
    let font_env = FontEnvironment::default();

    // Verify resolve_script_style maps every single ScriptGroup slot accurately.
    let expected_slots = [
        (
            ScriptGroup::Hangul,
            0u16,
            "Batang",
            100u8,
            1.00f64,
            0i16,
            0i8,
        ),
        (ScriptGroup::Latin, 1, "Times New Roman", 90, 1.10, 5, 10),
        (ScriptGroup::Hanja, 2, "HanjaSerif", 110, 0.95, -5, -10),
        (ScriptGroup::Japanese, 3, "MS Mincho", 95, 1.05, 10, 5),
        (ScriptGroup::Other, 4, "Noto Sans", 85, 0.90, 2, 0),
        (ScriptGroup::Symbol, 5, "Cambria Math", 125, 1.20, 0, -15),
        (ScriptGroup::User, 6, "Haansoft Dotum", 80, 0.85, -3, 20),
    ];
    for (script, fid, fname, rel_sz, ratio, spacing, offset) in expected_slots {
        let st = resolve_script_style(&doc_info, None, &font_env, &cs, script);
        assert_eq!(st.script, script);
        assert_eq!(st.font_id, fid, "wrong font_id for {script:?}");
        assert_eq!(st.font_name, fname, "wrong font_name for {script:?}");
        assert_eq!(st.rel_size_percent, rel_sz);
        assert!((st.ratio - ratio).abs() < 1e-6);
        assert_eq!(st.spacing_percent, spacing);
        assert_eq!(st.char_offset_percent, offset);
        let expected_eff = st.base_size_px * (f64::from(rel_sz) / 100.0);
        assert!(
            (st.effective_size_px - expected_eff).abs() < 1e-6,
            "effective size mismatch for {script:?}"
        );
        if offset > 0 {
            assert!(
                st.baseline_shift_px < 0.0,
                "positive char_offset must raise baseline (negative Y-down shift)"
            );
        } else if offset < 0 {
            assert!(
                st.baseline_shift_px > 0.0,
                "negative char_offset must lower baseline (positive Y-down shift)"
            );
        }
    }

    // Shape a single run containing all 7 scripts simultaneously:
    // Hangul('가') + Latin('A') + Hanja('漢') + Japanese('あ') + Other('Ж') + Symbol('★') + User('\u{E000}')
    let mixed = "가A漢あЖ★\u{E000}";
    let ps_auto = ParaShape {
        auto_space_ea_en: true,
        auto_space_ea_num: true,
        ..Default::default()
    };
    let shaped = shape_text_run(mixed, 0, &cs, &ps_auto, &doc_info, None, &font_env, 0, None);
    assert_eq!(shaped.len(), 7);
    let scripts: Vec<ScriptGroup> = shaped.iter().map(|c| c.script).collect();
    assert_eq!(
        scripts,
        vec![
            ScriptGroup::Hangul,
            ScriptGroup::Latin,
            ScriptGroup::Hanja,
            ScriptGroup::Japanese,
            ScriptGroup::Other,
            ScriptGroup::Symbol,
            ScriptGroup::User,
        ]
    );

    // Auto-space between East Asian ('가') and Latin ('A') must be strictly positive when enabled
    // and strictly zero when disabled.
    assert!(
        shaped[1].auto_space_before_px > 0.0,
        "auto_space_ea_en must insert micro-gap between '가' and 'A'"
    );
    let ps_no_auto = ParaShape {
        auto_space_ea_en: false,
        auto_space_ea_num: false,
        ..Default::default()
    };
    let shaped_no_auto = shape_text_run(
        "가A한9",
        0,
        &cs,
        &ps_no_auto,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    assert_eq!(shaped_no_auto[1].auto_space_before_px, 0.0);
    assert_eq!(shaped_no_auto[3].auto_space_before_px, 0.0);

    let shaped_ea_num =
        shape_text_run("한9", 0, &cs, &ps_auto, &doc_info, None, &font_env, 0, None);
    assert!(
        shaped_ea_num[1].auto_space_before_px > 0.0,
        "auto_space_ea_num must insert micro-gap between '한' and '9'"
    );

    // Condense compression must strictly reduce total advance across a cluster slice.
    let mut cond_clusters = shape_text_run(
        "대한민국 만세 Hello World",
        0,
        &cs,
        &ps_no_auto,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    let natural_sum: f64 = cond_clusters.iter().map(|c| c.total_advance_px()).sum();
    let target_w = natural_sum * 0.96;
    let applied = apply_condense_to_clusters(&mut cond_clusters, target_w, 50);
    let condensed_sum: f64 = cond_clusters.iter().map(|c| c.total_advance_px()).sum();
    assert!(
        applied,
        "condense must engage when target is within condense capacity"
    );
    assert!(
        condensed_sum < natural_sum,
        "condensed width ({condensed_sum}) must be strictly smaller than natural ({natural_sum})"
    );
    assert!(
        !apply_condense_to_clusters(&mut cond_clusters, natural_sum * 0.10, 25),
        "impossible target must report false rather than crushing glyphs below condense limit"
    );
}

#[test]
fn typeset_kinsoku_start_end_prohibition_and_forbidden_char_override() {
    let (doc_info, cs) = build_seven_script_doc_info();
    let font_env = FontEnvironment::default();
    let kinsoku = KinsokuRules::hancom_default();

    // Direct prohibition membership checks for canonical Hancom sets.
    for ch in [
        '.', ',', '!', '?', ')', ']', '}', '。', '、', '」', '』', 'っ',
    ] {
        assert!(
            kinsoku.is_line_start_prohibited(ch),
            "expected '{ch}' to be line-start prohibited"
        );
    }
    for ch in ['(', '[', '{', '₩', '$', '「', '『', '“'] {
        assert!(
            kinsoku.is_line_end_prohibited(ch),
            "expected '{ch}' to be line-end prohibited"
        );
    }

    // Wrap text with multiple start/end-prohibited punctuation marks across tight column widths.
    let ps = ParaShape {
        break_non_latin_word: BreakNonLatinWord::Char,
        ..Default::default()
    };
    let sample = "가나다라마바사。아자차카「타파하」가나다(라마)바사！";
    let clusters = shape_text_run(sample, 0, &cs, &ps, &doc_info, None, &font_env, 0, None);

    for width in [60.0, 75.0, 90.0, 110.0] {
        let lines = break_into_lines(&clusters, width, &ps, &kinsoku);
        assert!(lines.len() >= 2, "width {width} should wrap into >=2 lines");
        for (idx, line) in lines.iter().enumerate() {
            if idx > 0
                && let Some(first) = line.clusters.first().and_then(|c| c.primary_char())
            {
                assert!(
                    !kinsoku.is_line_start_prohibited(first),
                    "width={width} line {idx} illegally starts with prohibited '{first}'"
                );
            }
            if idx + 1 < lines.len()
                && let Some(last) = line
                    .clusters
                    .iter()
                    .rev()
                    .find(|c| !c.is_whitespace())
                    .and_then(|c| c.primary_char())
            {
                assert!(
                    !kinsoku.is_line_end_prohibited(last),
                    "width={width} line {idx} illegally ends with prohibited '{last}'"
                );
            }
        }
    }

    // Custom ForbiddenChar override via DocInfoExt.
    let ext = DocInfoExt {
        forbidden_chars: Some(ForbiddenChar {
            leading_forbidden: "※".to_string(),
            following_forbidden: "§".to_string(),
            raw_data: None,
        }),
        ..Default::default()
    };
    let ctx = TypesetContext::new(&doc_info, &font_env).with_doc_info_ext(&ext);
    assert!(ctx.kinsoku.is_line_start_prohibited('※'));
    assert!(ctx.kinsoku.is_line_end_prohibited('§'));

    let custom_clusters = shape_text_run(
        "가※나§다",
        0,
        &cs,
        &ps,
        &doc_info,
        Some(&ext),
        &font_env,
        0,
        None,
    );
    assert!(
        !can_break_between(&custom_clusters, 1, &ps, &ctx.kinsoku),
        "must not break before custom leading_forbidden '※'"
    );
    assert!(
        !can_break_between(&custom_clusters, 4, &ps, &ctx.kinsoku),
        "must not break after custom following_forbidden '§'"
    );
}

#[test]
fn typeset_alignment_justify_distribute_divide_geometry() {
    let (doc_info, cs) = build_seven_script_doc_info();
    let font_env = FontEnvironment::default();
    let kinsoku = KinsokuRules::hancom_default();

    let text = "Alpha beta gamma delta epsilon zeta eta theta iota";
    let avail_w = 180.0;

    // 1. Justify: soft-wrapped lines expand to fill avail_w; last line does NOT expand.
    let ps_justify = ParaShape {
        alignment: Alignment::Justify,
        break_latin_word: BreakLatinWord::KeepWord,
        ..Default::default()
    };
    let clusters_j = shape_text_run(
        text,
        0,
        &cs,
        &ps_justify,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    let mut lines_j = break_into_lines(&clusters_j, avail_w, &ps_justify, &kinsoku);
    assert!(lines_j.len() >= 2, "must wrap into at least 2 lines");
    assert_eq!(lines_j[0].break_kind, LineBreakKind::SoftWrap);
    assert_eq!(
        lines_j.last().unwrap().break_kind,
        LineBreakKind::EndOfParagraph
    );

    let aligned_first = apply_line_alignment(&mut lines_j[0], &ps_justify);
    assert!(
        aligned_first.expanded_space_count > 0 || aligned_first.expanded_char_gap_count > 0,
        "soft-wrapped Justify line must expand slack"
    );
    assert!(
        (aligned_first.ink_width_px - avail_w).abs() < 1.0,
        "justified line ink_width ({}) must reach available_width ({avail_w})",
        aligned_first.ink_width_px
    );

    let last_idx = lines_j.len() - 1;
    let aligned_last = apply_line_alignment(&mut lines_j[last_idx], &ps_justify);
    assert_eq!(aligned_last.expanded_space_count, 0);
    assert_eq!(aligned_last.expanded_char_gap_count, 0);
    assert!(
        aligned_last.ink_width_px < avail_w,
        "final EndOfParagraph line under Justify must stay ragged-right"
    );

    // Tab alignment lock suppresses Justify even on a soft-wrapped line.
    lines_j[0].has_tab_alignment_lock = true;
    let aligned_locked = apply_line_alignment(&mut lines_j[0], &ps_justify);
    assert_eq!(aligned_locked.expanded_space_count, 0);
    assert_eq!(aligned_locked.expanded_char_gap_count, 0);

    // 2. Distribute (배분 정렬): expands inter-character gaps EVEN on a single final line.
    let ps_dist = ParaShape {
        alignment: Alignment::Distribute,
        ..Default::default()
    };
    let c_dist = shape_text_run(
        "대한민국",
        0,
        &cs,
        &ps_dist,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    let mut l_dist = break_into_lines(&c_dist, 200.0, &ps_dist, &kinsoku);
    assert_eq!(l_dist.len(), 1);
    let m_dist = apply_line_alignment(&mut l_dist[0], &ps_dist);
    assert_eq!(
        m_dist.expanded_char_gap_count, 3,
        "4 chars => 3 inter-char gaps"
    );
    assert!(
        (m_dist.ink_width_px - 200.0).abs() < 1.0,
        "Distribute must span full 200px width, got {}",
        m_dist.ink_width_px
    );
    assert!((m_dist.positions[0].x - 0.0).abs() < 1e-6);
    let last_pos = m_dist.positions.last().unwrap();
    assert!(((last_pos.x + last_pos.glyph_width_px) - 200.0).abs() < 1.0);

    // 3. Divide (DistributeSpace / 나눔 정렬): expands inter-word spaces on final line while
    // keeping characters inside words unexpanded.
    let ps_div = ParaShape {
        alignment: Alignment::DistributeSpace,
        ..Default::default()
    };
    let c_div = shape_text_run(
        "One Two Three",
        0,
        &cs,
        &ps_div,
        &doc_info,
        None,
        &font_env,
        0,
        None,
    );
    let mut l_div = break_into_lines(&c_div, 240.0, &ps_div, &kinsoku);
    assert_eq!(l_div.len(), 1);
    let m_div = apply_line_alignment(&mut l_div[0], &ps_div);
    assert_eq!(
        m_div.expanded_space_count, 2,
        "3 words => 2 inter-word spaces expanded"
    );
    assert_eq!(
        m_div.expanded_char_gap_count, 0,
        "Divide must not split words with inter-char gaps"
    );
    assert!((m_div.ink_width_px - 240.0).abs() < 1.0);

    // 4. Center & Right alignment invariants.
    let ps_center = ParaShape {
        alignment: Alignment::Center,
        ..Default::default()
    };
    let mut l_c = break_into_lines(&c_dist, 200.0, &ps_center, &kinsoku);
    let m_c = apply_line_alignment(&mut l_c[0], &ps_center);
    let expected_cx = (200.0 - m_c.ink_width_px) * 0.5;
    assert!((m_c.content_origin_x - expected_cx).abs() < 1e-4);

    let ps_right = ParaShape {
        alignment: Alignment::Right,
        ..Default::default()
    };
    let mut l_r = break_into_lines(&c_dist, 200.0, &ps_right, &kinsoku);
    let m_r = apply_line_alignment(&mut l_r[0], &ps_right);
    assert!(((m_r.content_origin_x + m_r.ink_width_px) - 200.0).abs() < 1e-4);
}

#[test]
fn typeset_all_18_tab_leader_styles_and_tab_stop_alignments() {
    // Verify all 4 TabAlign geometries: Left, Right, Center, Decimal (with and without '.').
    let stops = RichTabDef {
        id: 1,
        auto_tab_left: true,
        auto_tab_right: false,
        stops: vec![
            RichTabStop {
                position: HwpUnit::from_px(100.0),
                align: TabAlign::Left,
                leader: BorderLineStyle::Dot,
            },
            RichTabStop {
                position: HwpUnit::from_px(200.0),
                align: TabAlign::Center,
                leader: BorderLineStyle::Dash,
            },
            RichTabStop {
                position: HwpUnit::from_px(300.0),
                align: TabAlign::Right,
                leader: BorderLineStyle::Solid,
            },
            RichTabStop {
                position: HwpUnit::from_px(400.0),
                align: TabAlign::Decimal,
                leader: BorderLineStyle::CircleDot,
            },
        ],
        raw_data: None,
    };

    // auto_tab_left hanging indent stop at 40px when cursor is at 10px
    let hanging = solve_tab_stop(
        &stops,
        10.0,
        500.0,
        40.0,
        53.33,
        &TabSegmentInput {
            width_px: 20.0,
            width_before_decimal_px: None,
        },
    );
    assert!((hanging.segment_start_x - 40.0).abs() < 0.1);

    let left = solve_tab_stop(
        &stops,
        50.0,
        500.0,
        0.0,
        53.33,
        &TabSegmentInput {
            width_px: 30.0,
            width_before_decimal_px: None,
        },
    );
    assert!((left.segment_start_x - 100.0).abs() < 0.2);

    let center = solve_tab_stop(
        &stops,
        130.0,
        500.0,
        0.0,
        53.33,
        &TabSegmentInput {
            width_px: 40.0,
            width_before_decimal_px: None,
        },
    );
    assert!(
        (center.segment_start_x - 180.0).abs() < 0.2,
        "Center tab at 200 with 40px text must start at 180"
    );

    let right = solve_tab_stop(
        &stops,
        220.0,
        500.0,
        0.0,
        53.33,
        &TabSegmentInput {
            width_px: 45.0,
            width_before_decimal_px: None,
        },
    );
    assert!(
        (right.segment_start_x - 255.0).abs() < 0.2,
        "Right tab at 300 with 45px text must start at 255"
    );

    let decimal = solve_tab_stop(
        &stops,
        310.0,
        500.0,
        0.0,
        53.33,
        &TabSegmentInput {
            width_px: 50.0,
            width_before_decimal_px: Some(22.0),
        },
    );
    assert!(
        (decimal.segment_start_x - 378.0).abs() < 0.2,
        "Decimal tab at 400 with 22px pre-dot width must start at 378"
    );

    // Exhaustive check across ALL 18 Hancom BorderLineStyle variants (0..=17).
    let color = PaintColor::rgb(30, 41, 59);
    for raw in 0u8..=17u8 {
        let style = BorderLineStyle::from_hwp5(raw);
        let paint_style = model_to_paint_border_style(style);
        let cmd = emit_tab_leader_command(40.0, 260.0, 100.0, style, color, 14.0);
        let prims = expand_tab_leader_to_primitives(40.0, 260.0, 100.0, style, color, 14.0);

        if raw == 0 {
            assert_eq!(style, BorderLineStyle::None);
            assert_eq!(paint_style, PaintBorderStyle::None);
            assert!(cmd.is_none());
            assert!(prims.is_empty());
        } else {
            let Some(PaintCommand::TabLeader {
                x1,
                x2,
                style: emitted_style,
                ..
            }) = cmd
            else {
                panic!("style {style:?} (raw={raw}) must emit PaintCommand::TabLeader");
            };
            assert!((x1 - 40.0).abs() < 1e-6 && (x2 - 260.0).abs() < 1e-6);
            assert_eq!(emitted_style, paint_style);
            assert!(
                !prims.is_empty(),
                "style {style:?} (raw={raw}) must expand to non-empty PaintCommand primitives"
            );
            assert_commands_finite_and_balanced(&prims, &format!("tab_leader_{style:?}"));
            if matches!(style, BorderLineStyle::Dot | BorderLineStyle::CircleDot) {
                assert!(
                    prims
                        .iter()
                        .any(|c| matches!(c, PaintCommand::DrawEllipse { .. })),
                    "{style:?} leader should emit grid-aligned DrawEllipse dots"
                );
            }
        }
    }
}

#[test]
fn typeset_vertical_tategaki_punctuation_and_tate_chu_yoko() {
    // Punctuation substitution table checks.
    assert_eq!(vertical_punctuation_substitute('「'), ('﹁', false));
    assert_eq!(vertical_punctuation_substitute('」'), ('﹂', false));
    assert_eq!(vertical_punctuation_substitute('('), ('︵', false));
    assert_eq!(vertical_punctuation_substitute(')'), ('︶', false));
    assert_eq!(vertical_punctuation_substitute('—'), ('︱', false));
    assert_eq!(vertical_punctuation_substitute('…'), ('︙', false));
    assert_eq!(vertical_punctuation_substitute('ー'), ('ー', true));

    let cfg = VerticalLayoutConfig {
        mode: VerticalTextMode::VerticalRotateLatin,
        box_right_x: 300.0,
        box_top_y: 20.0,
        column_height_px: 120.0,
        column_pitch_px: 26.0,
        font_size_px: 16.0,
        auto_tate_chu_yoko_digits: true,
    };

    let segments = [
        VerticalSegment::Text("「한글」25년 ABC "),
        VerticalSegment::TateChuYoko("12"),
        VerticalSegment::Text("월—세로쓰기테스트"),
    ];
    let cols = layout_vertical_segments(&segments, &cfg, FontCategory::CjkSerif, false);
    assert!(
        cols.len() >= 2,
        "content must wrap into >=2 vertical columns"
    );

    // Columns advance strictly right-to-left by column_pitch_px.
    for pair in cols.windows(2) {
        assert!(
            pair[1].center_x < pair[0].center_x,
            "columns must advance right-to-left: col {} ({}) vs col {} ({})",
            pair[0].col_index,
            pair[0].center_x,
            pair[1].col_index,
            pair[1].center_x
        );
        assert!(((pair[0].center_x - pair[1].center_x) - cfg.column_pitch_px).abs() < 1e-4);
    }

    // Within each column, items progress top-to-bottom.
    let mut saw_upright = false;
    let mut saw_rotated_latin = false;
    let mut saw_tcy_auto = false;
    let mut saw_tcy_explicit = false;
    let mut saw_vert_bracket = false;

    for col in &cols {
        for pair in col.items.windows(2) {
            assert!(
                pair[1].y > pair[0].y,
                "items in vertical col {} must progress top-to-bottom",
                col.col_index
            );
        }
        for item in &col.items {
            assert!(
                item.right_flank_x > col.center_x,
                "right flank anchor must lie to the right of column center"
            );
            if item.text == "﹁" {
                saw_vert_bracket = true;
            }
            match item.orientation {
                VerticalGlyphOrientation::Upright => {
                    assert_eq!(item.angle_deg, 0.0);
                    saw_upright = true;
                }
                VerticalGlyphOrientation::Rotated90Cw => {
                    assert!((item.angle_deg - 90.0).abs() < 1e-6);
                    if item.original_text.contains("ABC") {
                        saw_rotated_latin = true;
                    }
                }
                VerticalGlyphOrientation::TateChuYoko => {
                    assert_eq!(item.angle_deg, 0.0);
                    if item.text == "25" {
                        saw_tcy_auto = true;
                    }
                    if item.text == "12" {
                        saw_tcy_explicit = true;
                    }
                }
            }
        }
    }

    assert!(saw_upright, "must emit upright CJK/Hangul items");
    assert!(saw_vert_bracket, "must substitute '「' -> '﹁'");
    assert!(
        saw_rotated_latin,
        "multi-char Latin 'ABC' must rotate 90° CW"
    );
    assert!(saw_tcy_auto, "2-digit '25' must auto-form tate-chu-yoko");
    assert!(
        saw_tcy_explicit,
        "explicit TateChuYoko('12') must preserve orientation"
    );

    let cmds = emit_vertical_paint_commands(
        &cols,
        "'Noto Serif KR', serif",
        cfg.font_size_px,
        false,
        false,
        PaintColor::BLACK,
    );
    assert!(!cmds.is_empty());
    assert!(
        cmds.iter().any(|c| matches!(
            c,
            PaintCommand::DrawText { decorations, .. } if decorations.rotated.is_some()
        )),
        "rotated Latin run must emit DrawText with decorations.rotated"
    );
    assert_commands_finite_and_balanced(&cmds, "vertical_tategaki");
}

#[test]
fn typeset_ruby_dutmal_positions_and_alignments() {
    let positions = [
        RubyPosition::Top,
        RubyPosition::Bottom,
        RubyPosition::Center,
    ];
    let aligns = [
        RubyAlign::Left,
        RubyAlign::Center,
        RubyAlign::Right,
        RubyAlign::Justify,
        RubyAlign::Distribute,
        RubyAlign::Divide,
    ];

    for pos in positions {
        for align in aligns {
            // Case A: ruby wider than main base text -> box expands to ruby width and aligns main.
            let wide_ruby = RubyText {
                main_text: "韓".to_string(),
                ruby_text: "대한민국덧말".to_string(),
                pos_type: pos,
                align,
                sz_ratio: 50,
                ..Default::default()
            };
            let layout = solve_ruby_layout(&wide_ruby, 16.0, FontCategory::CjkSerif, false);
            assert!(
                (layout.box_width_px
                    - layout
                        .main_natural_width_px
                        .max(layout.ruby_natural_width_px))
                .abs()
                    < 1e-6
            );
            assert!(layout.ruby_natural_width_px > layout.main_natural_width_px);
            assert!((layout.ruby_font_size_px - 8.0).abs() < 1e-6);

            match pos {
                RubyPosition::Top => {
                    assert!(layout.ruby_baseline_offset_y < 0.0);
                    assert!(layout.visual_ascent_px > 16.0 * 0.88);
                }
                RubyPosition::Bottom => {
                    assert!(layout.ruby_baseline_offset_y > 0.0);
                    assert!(layout.visual_descent_px > 16.0 * 0.16);
                }
                RubyPosition::Center => {
                    assert!(layout.ruby_baseline_offset_y.abs() < 16.0);
                }
            }

            if align == RubyAlign::Center {
                let expected_main_x = (layout.box_width_px - layout.main_natural_width_px) * 0.5;
                assert!((layout.main_offset_x - expected_main_x).abs() < 1e-4);
            } else if align == RubyAlign::Right {
                let expected_main_x = layout.box_width_px - layout.main_natural_width_px;
                assert!((layout.main_offset_x - expected_main_x).abs() < 1e-4);
            }

            let cmds = layout.emit_paint_commands(
                50.0,
                100.0,
                "'Noto Serif KR', serif",
                PaintColor::BLACK,
                false,
                false,
            );
            assert!(cmds.len() >= 2);
            assert_commands_finite_and_balanced(&cmds, &format!("ruby_{pos:?}_{align:?}"));
        }
    }

    // Case B: main wider than ruby with Distribute -> ruby fragments spread across main width.
    let wide_main = RubyText {
        main_text: "대한민국헌법".to_string(),
        ruby_text: "법전".to_string(),
        pos_type: RubyPosition::Top,
        align: RubyAlign::Distribute,
        sz_ratio: 50,
        ..Default::default()
    };
    let layout_b = solve_ruby_layout(&wide_main, 16.0, FontCategory::CjkSerif, false);
    assert!(layout_b.main_natural_width_px > layout_b.ruby_natural_width_px);
    assert_eq!(layout_b.ruby_fragments.len(), 2);
    assert!(
        layout_b.ruby_fragments[1].rel_x
            > layout_b.ruby_fragments[0].rel_x + layout_b.ruby_fragments[0].width_px,
        "Distribute must spread ruby characters apart when main is wider"
    );
}

#[test]
fn typeset_bidi_uax9_reordering_and_bracket_mirroring() {
    // 1. Pure LTR fast path
    let pure_ltr = resolve_bidi_runs("Hello 한글 2026", None);
    assert_eq!(pure_ltr.base_direction, BidiDirection::Ltr);
    assert_eq!(pure_ltr.visual_runs.len(), 1);
    assert!(!pure_ltr.visual_runs[0].is_rtl);
    assert_eq!(pure_ltr.visual_runs[0].visual_text, "Hello 한글 2026");

    // 2. Mixed LTR base with Hebrew RTL + digits + parentheses
    let mixed = "Hello שלום (123) World";
    let res = resolve_bidi_runs(mixed, None);
    assert_eq!(res.base_direction, BidiDirection::Ltr);
    assert!(
        res.visual_runs.iter().any(|r| r.is_rtl),
        "must detect RTL run for Hebrew"
    );

    // Every logical character index must be covered exactly once across visual runs.
    let char_count = mixed.chars().count();
    let mut covered = vec![false; char_count];
    for run in &res.visual_runs {
        for idx in run.logical_range.clone() {
            assert!(
                !covered[idx],
                "duplicate logical index {idx} in visual_runs"
            );
            covered[idx] = true;
        }
    }
    assert!(covered.into_iter().all(|c| c), "all chars must be covered");

    // Digits '123' must stay in LTR reading order ("123"), never reversed to "321".
    let full_visual: String = res
        .visual_runs
        .iter()
        .map(|r| r.visual_text.as_str())
        .collect();
    assert!(
        full_visual.contains("123"),
        "European numbers must remain LTR in visual output: {full_visual:?}"
    );
    // Hebrew "שלום" (logical: ש-ל-ו-ם) must visually reverse to "םולש".
    assert!(
        full_visual.contains("םולש"),
        "RTL Hebrew run must visually reverse: {full_visual:?}"
    );

    // 3. RTL base paragraph with Arabic + mirrored paired brackets
    let rtl_bracket = "مرحبا (عربي)";
    let res_rtl = resolve_bidi_runs(rtl_bracket, None);
    assert_eq!(res_rtl.base_direction, BidiDirection::Rtl);
    assert!(res_rtl.levels.iter().all(|&lvl| lvl % 2 == 1));
    let rtl_visual: String = res_rtl
        .visual_runs
        .iter()
        .map(|r| r.visual_text.as_str())
        .collect();
    assert!(
        rtl_visual.contains('(') && rtl_visual.contains(')'),
        "paired brackets must mirror properly in RTL run: {rtl_visual:?}"
    );
    let open_pos = rtl_visual.find('(').unwrap();
    let close_pos = rtl_visual.find(')').unwrap();
    assert!(
        open_pos < close_pos,
        "after RTL reversal + bracket mirroring, '(' must precede ')' visually: {rtl_visual:?}"
    );
}

#[test]
fn typeset_symmark_character_decorations_and_char_overlap() {
    let anchors = [
        (10.0, 86.0, true),
        (26.0, 86.0, true),
        (36.0, 86.0, false), // whitespace skipped
        (46.0, 86.0, true),
    ];
    let geom = DecoratedRunGeometry {
        text: "한글 A",
        x: 2.0,
        line_baseline_y: 100.0,
        glyph_baseline_y: 96.0,
        ink_width_px: 52.0,
        font_size_px: 16.0,
        ascent_px: 14.0,
        descent_px: 3.0,
        bold: false,
        ratio_percent: 100,
        spacing_percent: 0,
        cluster_anchors: &anchors,
        vertical_mode: false,
    };

    // 1. All active SymMark variants emit marks ONLY for visible clusters (3 visible, 1 space skipped).
    let sym_marks = [
        SymMark::DotAbove,
        SymMark::RingAbove,
        SymMark::Caron,
        SymMark::Tilde,
        SymMark::Colon,
        SymMark::DotMiddle,
        SymMark::Comma,
        SymMark::SesameFilled,
        SymMark::SesameOpen,
    ];
    for mark in sym_marks {
        let cs = CharShape {
            sym_mark: mark,
            ..Default::default()
        };
        let cmds = emit_decoration_commands(&cs, &geom);
        assert!(
            cmds.len() >= 3,
            "SymMark::{mark:?} must emit at least 1 command per visible cluster (3), got {}",
            cmds.len()
        );
        assert_commands_finite_and_balanced(&cmds, &format!("symmark_{mark:?}"));
    }

    // 2. All 6 OutlineType styles with HANCOM_PRINT_QUANTUM_PX and round joins.
    let outlines = [
        OutlineType::Solid,
        OutlineType::Dot,
        OutlineType::Thick,
        OutlineType::Dash,
        OutlineType::DashDot,
        OutlineType::DashDotDot,
    ];
    for ot in outlines {
        let cs = CharShape {
            outline: true,
            outline_type: ot,
            ..Default::default()
        };
        let dec = build_text_decorations(&cs, &geom);
        assert_ne!(dec.outline, crate::paint::TextOutlineStyle::None);
        let stroke = build_outline_stroke_style(dec.outline, 16.0);
        assert!(stroke.width >= HANCOM_PRINT_QUANTUM_PX);
        let cmds = emit_decoration_commands(&cs, &geom);
        assert_commands_finite_and_balanced(&cmds, &format!("outline_{ot:?}"));
    }

    // 3. Shadows (Discontinuous drop vs Continuous extruded), Emboss, Engrave, Underline, Strikeout, ShadeColor.
    let cs_drop = CharShape {
        shadow: true,
        shadow_type: ShadowType::Discontinuous,
        shadow_offset_x: 15,
        shadow_offset_y: 15,
        shadow_color: ColorRef::rgb(120, 120, 120),
        underline: UnderlineKind::Bottom,
        underline_shape: BorderLineStyle::Wave,
        underline_color: ColorRef::rgb(200, 0, 0),
        strikeout: true,
        strikeout_shape: BorderLineStyle::DoubleSlim,
        shade_color: Some(ColorRef::rgb(255, 250, 205)),
        ..Default::default()
    };
    let dec_drop = build_text_decorations(&cs_drop, &geom);
    assert_eq!(
        dec_drop.shadow.as_ref().map(|s| s.kind),
        Some(TextShadowKind::Drop)
    );
    assert_eq!(
        dec_drop.underline.as_ref().map(|u| u.position),
        Some(UnderlinePosition::Bottom)
    );
    assert!(dec_drop.strikeout.is_some());
    assert!(dec_drop.shade_color.is_some());
    let cmds_drop = emit_decoration_commands(&cs_drop, &geom);
    assert!(
        cmds_drop
            .iter()
            .any(|c| matches!(c, PaintCommand::FillRect { .. })),
        "shade_color must emit backdrop FillRect"
    );
    assert_commands_finite_and_balanced(&cmds_drop, "drop_shadow_underline_strikeout");

    let cs_cont = CharShape {
        shadow: true,
        shadow_type: ShadowType::Continuous,
        shadow_offset_x: 20,
        shadow_offset_y: 20,
        ..Default::default()
    };
    let dec_cont = build_text_decorations(&cs_cont, &geom);
    assert_eq!(
        dec_cont.shadow.as_ref().map(|s| s.kind),
        Some(TextShadowKind::Continuous)
    );

    let cs_emboss = CharShape {
        emboss: true,
        ..Default::default()
    };
    assert_eq!(
        build_text_decorations(&cs_emboss, &geom).emboss,
        EmbossMode::Emboss
    );
    let cs_engrave = CharShape {
        engrave: true,
        ..Default::default()
    };
    assert_eq!(
        build_text_decorations(&cs_engrave, &geom).emboss,
        EmbossMode::Engrave
    );

    // 4. CharOverlap (글자 겹침) across all 8 CharOverlapBorder shapes.
    let borders = [
        CharOverlapBorder::None,
        CharOverlapBorder::Circle,
        CharOverlapBorder::Square,
        CharOverlapBorder::Triangle,
        CharOverlapBorder::Diamond,
        CharOverlapBorder::InverseTriangle,
        CharOverlapBorder::Pentagon,
        CharOverlapBorder::Hexagon,
    ];
    for border in borders {
        let ov = CharOverlap {
            chars: "가나".to_string(),
            border_type: border,
            inner_char_size: 70,
            expansion: 10,
            char_shape_ids: Vec::new(),
        };
        let layout = solve_char_overlap(&ov, 20.0, 100.0, 16.0, FontCategory::CjkSerif, false);
        assert_eq!(layout.glyphs.len(), 2);
        let c0 = layout.glyphs[0].1 + layout.glyphs[0].3 * 0.5;
        let c1 = layout.glyphs[1].1 + layout.glyphs[1].3 * 0.5;
        assert!(
            (c0 - c1).abs() < 1e-6,
            "CharOverlap glyphs must share horizontal center"
        );

        let cmds = emit_char_overlap_commands(
            &layout,
            20.0,
            100.0,
            16.0,
            "'Noto Serif KR', serif",
            false,
            false,
            PaintColor::BLACK,
        );
        if border == CharOverlapBorder::None {
            assert_eq!(
                cmds.len(),
                2,
                "None border emits only the 2 glyph DrawTexts"
            );
        } else {
            assert!(
                cmds.len() >= 3,
                "{border:?} must emit enclosing shape + 2 glyph DrawTexts"
            );
        }
        assert_commands_finite_and_balanced(&cmds, &format!("char_overlap_{border:?}"));
    }
}

// ============================================================================
// 2. DEEP 2D FLOAT PLACEMENT & TABLE LAYOUT
// ============================================================================

#[test]
fn float_all_6_wrap_modes_and_text_flow_sides() {
    let band_l = 0.0;
    let band_r = 400.0;

    // 1. Square + all 4 TextFlowSide policies
    let base_rect = RectPx {
        x: 100.0,
        y: 50.0,
        width: 120.0, // right = 220 (left lane = 100, right lane = 180)
        height: 80.0,
    };
    for (side, expected) in [
        (TextFlowSide::BothSides, vec![(0.0, 100.0), (220.0, 400.0)]),
        (TextFlowSide::LeftOnly, vec![(0.0, 100.0)]),
        (TextFlowSide::RightOnly, vec![(220.0, 400.0)]),
        (TextFlowSide::LargestOnly, vec![(220.0, 400.0)]),
    ] {
        let mut fb = FloatBox::new(1, base_rect, FloatWrapMode::Square);
        fb.text_flow = side;
        let field = FloatExclusionField::from_floats(vec![fb]);
        let segs = field.available_segments(70.0, 16.0, band_l, band_r);
        assert_eq!(segs.len(), expected.len(), "Square+{side:?} segment count");
        for (a, b) in segs.iter().zip(&expected) {
            assert!((a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4);
        }
    }

    // 2. Tight with diamond ContourPolygon: scanline near apex excludes less than scanline at equator.
    let diamond_rect = RectPx {
        x: 100.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let mut tight = FloatBox::new(2, diamond_rect, FloatWrapMode::Tight);
    tight.contour = Some(ContourPolygon::diamond(diamond_rect));
    let tight_field = FloatExclusionField::from_floats(vec![tight]);
    let apex_segs = tight_field.available_segments(4.0, 2.0, 0.0, 300.0);
    let mid_segs = tight_field.available_segments(49.0, 2.0, 0.0, 300.0);
    let apex_avail: f64 = apex_segs.iter().map(|(l, r)| r - l).sum();
    let mid_avail: f64 = mid_segs.iter().map(|(l, r)| r - l).sum();
    assert!(
        apex_avail > mid_avail + 40.0,
        "Tight diamond near apex must leave much wider text lanes ({apex_avail}) than equator ({mid_avail})"
    );

    // 3. Through with concave hole contour: text flows THROUGH the interior hole!
    let outer = vec![(80.0, 0.0), (240.0, 0.0), (240.0, 100.0), (80.0, 100.0)];
    let hole = vec![(120.0, 20.0), (200.0, 20.0), (200.0, 80.0), (120.0, 80.0)];
    let mut through = FloatBox::new(
        3,
        RectPx {
            x: 80.0,
            y: 0.0,
            width: 160.0,
            height: 100.0,
        },
        FloatWrapMode::Through,
    );
    through.contour = Some(ContourPolygon::with_holes(outer, vec![hole]));
    let through_field = FloatExclusionField::from_floats(vec![through]);
    let thru_segs = through_field.available_segments(45.0, 10.0, 0.0, 320.0);
    assert_eq!(
        thru_segs.len(),
        3,
        "Through contour with hole must leave 3 lanes (left, interior hole, right): {thru_segs:?}"
    );
    assert!(
        thru_segs[1].0 >= 119.0 && thru_segs[1].1 <= 201.0,
        "middle lane must pass through the hole: {:?}",
        thru_segs[1]
    );

    // 4. TopAndBottom: completely blocks any overlapping vertical band, clear below.
    let tb = FloatBox::new(4, base_rect, FloatWrapMode::TopAndBottom);
    let tb_field = FloatExclusionField::from_floats(vec![tb]);
    assert!(
        tb_field
            .available_segments(70.0, 16.0, band_l, band_r)
            .is_empty()
    );
    assert_eq!(
        tb_field.available_segments(140.0, 16.0, band_l, band_r),
        vec![(0.0, 400.0)]
    );

    // 5 & 6. BehindText & InFrontOfText: zero exclusion + distinct paint/replay planes.
    let behind = FloatBox::new(5, base_rect, FloatWrapMode::BehindText);
    let front = FloatBox::new(6, base_rect, FloatWrapMode::InFrontOfText);
    assert_eq!(behind.paint_plane(), PaintPlane::MasterBackground);
    assert_eq!(behind.replay_plane(), ReplayPlane::BehindText);
    assert_eq!(front.paint_plane(), PaintPlane::FloatOverlay);
    assert_eq!(front.replay_plane(), ReplayPlane::InFrontOfText);
    let non_excl = FloatExclusionField::from_floats(vec![behind, front]);
    assert_eq!(
        non_excl.available_segments(70.0, 16.0, band_l, band_r),
        vec![(0.0, 400.0)]
    );
}

#[test]
fn float_even_odd_page_inside_outside_mirroring_and_multi_float_subtraction() {
    assert_eq!(
        resolve_horz_align(HorzObjAlign::Inside, false),
        HorzObjAlign::Left
    );
    assert_eq!(
        resolve_horz_align(HorzObjAlign::Outside, false),
        HorzObjAlign::Right
    );
    assert_eq!(
        resolve_horz_align(HorzObjAlign::Inside, true),
        HorzObjAlign::Right
    );
    assert_eq!(
        resolve_horz_align(HorzObjAlign::Outside, true),
        HorzObjAlign::Left
    );

    let odd_ctx = AnchorContext::single_column(600.0, 800.0, 50.0, 100.0, 100.0, 50.0, false);
    let even_ctx = AnchorContext::single_column(600.0, 800.0, 50.0, 100.0, 100.0, 50.0, true);

    let inside_req = FloatPlacementRequest {
        id: 10,
        width: 100.0,
        height: 60.0,
        horz_rel_to: HorzRelTo::Page,
        horz_align: HorzObjAlign::Inside,
        vert_rel_to: VertRelTo::Page,
        vert_align: VertObjAlign::Top,
        wrap_mode: FloatWrapMode::Square,
        ..Default::default()
    };
    let outside_req = FloatPlacementRequest {
        horz_align: HorzObjAlign::Outside,
        ..inside_req.clone()
    };

    let odd_in = resolve_float_rect(&inside_req, &odd_ctx, &[])
        .float_box
        .rect;
    let even_in = resolve_float_rect(&inside_req, &even_ctx, &[])
        .float_box
        .rect;
    let odd_out = resolve_float_rect(&outside_req, &odd_ctx, &[])
        .float_box
        .rect;
    let even_out = resolve_float_rect(&outside_req, &even_ctx, &[])
        .float_box
        .rect;

    // Page content box is [50, 550]. Odd Inside -> x=50; Even Inside -> x=450.
    assert!((odd_in.x - 50.0).abs() < 1e-4);
    assert!((even_in.x - 450.0).abs() < 1e-4);
    assert!((odd_out.x - 450.0).abs() < 1e-4);
    assert!((even_out.x - 50.0).abs() < 1e-4);

    // Multi-float horizontal interval subtraction across a [0, 600] band:
    // Float A: [50, 150], Float B: [130, 220] (overlaps A!), Float C: [350, 450] + 10px margin -> [340, 460].
    let f_a = FloatBox::new(
        1,
        RectPx {
            x: 50.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
        },
        FloatWrapMode::Square,
    );
    let f_b = FloatBox::new(
        2,
        RectPx {
            x: 130.0,
            y: 20.0,
            width: 90.0,
            height: 80.0,
        },
        FloatWrapMode::Square,
    );
    let mut f_c = FloatBox::new(
        3,
        RectPx {
            x: 350.0,
            y: 20.0,
            width: 100.0,
            height: 80.0,
        },
        FloatWrapMode::Square,
    );
    f_c.outer_margin = FloatMargins::new(10.0, 10.0, 0.0, 0.0);

    let field = FloatExclusionField::from_floats(vec![f_a, f_b, f_c]);
    let segs = field.available_segments(40.0, 16.0, 0.0, 600.0);
    assert_eq!(segs, vec![(0.0, 50.0), (220.0, 340.0), (460.0, 600.0)]);
    let surviving_w: f64 = segs.iter().map(|(l, r)| r - l).sum();
    assert!((surviving_w - 310.0).abs() < 1e-6);
}

#[test]
fn float_allow_overlap_collision_stacking_and_atomic_captions() {
    let ctx = AnchorContext::single_column(500.0, 400.0, 40.0, 60.0, 60.0, 40.0, false);

    // 1. allow_overlap == false pushes second colliding float strictly below the first.
    let mut engine = FloatPlacementEngine::new();
    let req1 = FloatPlacementRequest {
        id: 1,
        width: 120.0,
        height: 80.0,
        out_margin: FloatMargins::new(4.0, 4.0, 4.0, 6.0),
        wrap_mode: FloatWrapMode::Square,
        allow_overlap: false,
        caption: Some(CaptionSpec {
            side: CaptionSide::Bottom,
            full_size: false,
            width: 0.0,
            gap: 6.0,
            content_height: 18.0,
        }),
        ..Default::default()
    };
    let r1 = engine.place_float(req1.clone(), &ctx, true);
    let r2 = engine.place_float(
        FloatPlacementRequest {
            id: 2,
            ..req1.clone()
        },
        &ctx,
        true,
    );
    assert!(!r1.overflows_page);
    assert!(
        r2.pushed_down_by > 0.0,
        "allow_overlap=false must push colliding float down"
    );
    assert!(
        !rects_overlap(r1.float_box.exclusion_rect(), r2.float_box.exclusion_rect()),
        "exclusion rects must not overlap after collision push-down"
    );

    // Atomic caption invariant: after push-down, host + caption gap is preserved identically!
    let cap1 = r1.float_box.caption.expect("caption 1");
    let cap2 = r2.float_box.caption.expect("caption 2");
    let gap1 = cap1.caption_rect.y - (cap1.host_rect.y + cap1.host_rect.height);
    let gap2 = cap2.caption_rect.y - (cap2.host_rect.y + cap2.host_rect.height);
    assert!((gap1 - 6.0).abs() < 1e-4 && (gap2 - 6.0).abs() < 1e-4);
    assert_eq!(
        cap2.combined_rect,
        union_rects(cap2.host_rect, cap2.caption_rect)
    );

    // Third identical float overflows 320px content box -> deferred!
    let r3 = engine.place_float(
        FloatPlacementRequest {
            id: 3,
            ..req1.clone()
        },
        &ctx,
        true,
    );
    assert!(
        r3.overflows_page,
        "3rd stacked float should overflow short page"
    );
    assert_eq!(engine.deferred().len(), 1);

    // 2. allow_overlap == true keeps second float at identical coordinates (no push-down).
    let mut overlap_engine = FloatPlacementEngine::new();
    let allow_req = FloatPlacementRequest {
        id: 10,
        allow_overlap: true,
        caption: None,
        ..req1
    };
    let o1 = overlap_engine.place_float(allow_req.clone(), &ctx, false);
    let o2 = overlap_engine.place_float(
        FloatPlacementRequest {
            id: 11,
            ..allow_req
        },
        &ctx,
        false,
    );
    assert_eq!(o2.pushed_down_by, 0.0);
    assert!(rects_overlap(o1.float_box.rect, o2.float_box.rect));

    // 3. Atomic CaptionLayout across all 4 CaptionSides + full_size.
    let host = RectPx {
        x: 100.0,
        y: 100.0,
        width: 160.0,
        height: 90.0,
    };
    let margin = FloatMargins::new(10.0, 12.0, 5.0, 5.0);
    for side in [
        CaptionSide::Top,
        CaptionSide::Bottom,
        CaptionSide::Left,
        CaptionSide::Right,
    ] {
        let mut layout = compute_caption_layout(
            host,
            margin,
            &CaptionSpec {
                side,
                full_size: true,
                width: 60.0,
                gap: 8.0,
                content_height: 20.0,
            },
        );
        assert_eq!(
            layout.combined_rect,
            union_rects(layout.host_rect, layout.caption_rect)
        );
        match side {
            CaptionSide::Top => {
                assert!(
                    (layout.caption_rect.y + layout.caption_rect.height + 8.0 - host.y).abs()
                        < 1e-4
                );
                assert!((layout.caption_rect.width - (160.0 + 22.0)).abs() < 1e-4);
            }
            CaptionSide::Bottom => {
                assert!((layout.caption_rect.y - (host.y + host.height + 8.0)).abs() < 1e-4);
            }
            CaptionSide::Left => {
                assert!(
                    (layout.caption_rect.x + layout.caption_rect.width + 8.0 - host.x).abs() < 1e-4
                );
            }
            CaptionSide::Right => {
                assert!((layout.caption_rect.x - (host.x + host.width + 8.0)).abs() < 1e-4);
            }
        }
        let dy = layout.move_composite_top_to(250.0);
        assert!((layout.combined_rect.y - 250.0).abs() < 1e-4);
        assert!((layout.host_rect.y - (host.y + dy)).abs() < 1e-4);
    }
}

#[test]
fn table_irregular_merged_grids_and_nested_depth_limit() {
    // Irregular per-row cell widths:
    // Row 0: [120, 180]  -> boundaries at 0, 120, 300
    // Row 1: [60, 120, 120] -> boundaries at 0, 60, 180, 300
    // Unified sub-columns: [60, 60, 60, 120] (4 sub-columns!)
    let rows = vec![
        vec![
            IrregularCellInput::new(120.0, 24.0),
            IrregularCellInput::new(180.0, 24.0),
        ],
        vec![
            IrregularCellInput::new(60.0, 24.0),
            IrregularCellInput::new(120.0, 24.0),
            IrregularCellInput::new(120.0, 24.0),
        ],
    ];
    let grid = TableGrid::from_irregular_rows(&rows, 0).expect("valid irregular grid");
    assert!(grid.had_irregular_splits);
    assert_eq!(grid.row_count, 2);
    assert_eq!(grid.col_count, 4);
    assert_eq!(grid.unified_col_widths.len(), 4);
    assert_eq!(grid.cell_at(0, 0).unwrap().col_span, 2);
    assert_eq!(grid.cell_at(0, 2).unwrap().col_span, 2);
    assert_eq!(grid.cell_at(1, 0).unwrap().col_span, 1);
    assert_eq!(grid.cell_at(1, 1).unwrap().col_span, 2);
    assert_eq!(grid.cell_at(1, 3).unwrap().col_span, 1);

    for r in 0..grid.row_count {
        for c in 0..grid.col_count {
            assert!(
                grid.slot_at(r, c).is_some(),
                "slot ({r},{c}) must be populated"
            );
        }
    }

    // Malformed overlapping spans must be safely resolved without panicking.
    let mut bad_tbl = make_table(
        2,
        2,
        false,
        vec![
            TableRow {
                cells: vec![
                    TableCell {
                        col: 0,
                        row: 0,
                        col_span: 2,
                        row_span: 2,
                        width: HwpUnit::from_px(100.0),
                        height: HwpUnit::from_px(24.0),
                        ..TableCell::simple(0, 0, HwpUnit::from_px(100.0), "A")
                    },
                    TableCell::simple(1, 0, HwpUnit::from_px(100.0), "OverlapB"),
                ],
            },
            TableRow {
                cells: vec![TableCell::simple(0, 1, HwpUnit::from_px(100.0), "OverlapC")],
            },
        ],
    );
    let safe_grid = TableGrid::from_table(&bad_tbl, 0).expect("overlap resolution must not error");
    assert!(
        safe_grid.overlap_conflicts_resolved >= 1,
        "overlapping cells must be detected and safely clamped/relocated"
    );

    // Nested table depth tracking: depth 0..=8 allowed, depth 9 rejected with TableDepthError.
    bad_tbl.rows = vec![TableRow {
        cells: vec![TableCell::simple(0, 0, HwpUnit::from_px(200.0), "Outer")],
    }];
    bad_tbl.row_count = 1;
    bad_tbl.col_count = 1;

    let max_ok = TableGrid::from_table(&bad_tbl, MAX_NESTED_TABLE_DEPTH);
    assert!(max_ok.is_ok());
    assert!(!max_ok.as_ref().unwrap().can_nest_deeper());
    assert_eq!(
        max_ok.as_ref().unwrap().next_depth(),
        Err(TableDepthError {
            requested_depth: MAX_NESTED_TABLE_DEPTH + 1,
            max_depth: MAX_NESTED_TABLE_DEPTH,
        })
    );
    let too_deep = layout_table(
        &bad_tbl,
        MAX_NESTED_TABLE_DEPTH + 1,
        &[],
        &[],
        400.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );
    assert!(too_deep.is_err());

    // Verify nested container rect fits strictly inside outer cell bounds.
    let outer_pos = layout_table(
        &bad_tbl,
        0,
        &[],
        &[CellContentMetrics {
            content_height: 80.0,
        }],
        300.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .expect("outer layout");
    let nested_rect = outer_pos
        .nested_container_rect(0)
        .expect("nested container rect");
    assert!(nested_rect.width > 0.0 && nested_rect.height > 0.0);
    assert!(nested_rect.width <= outer_pos.cell_rects[0].width + 1e-6);
}

#[test]
fn table_multipage_splitting_row_break_cell_break_and_50pct_header_guard() {
    // Build a 6-row × 2-col table: row 0 is header (30px), rows 1..6 are body (40px each).
    let mut rows = Vec::new();
    for r in 0..6u16 {
        let mut c0 = TableCell::simple(0, r, HwpUnit::from_px(120.0), format!("R{r}C0"));
        let mut c1 = TableCell::simple(1, r, HwpUnit::from_px(120.0), format!("R{r}C1"));
        c0.height = HwpUnit::from_px(if r == 0 { 30.0 } else { 40.0 });
        c1.height = c0.height;
        c0.is_header = r == 0;
        c1.is_header = r == 0;
        rows.push(TableRow {
            cells: vec![c0, c1],
        });
    }
    let tbl = make_table(6, 2, true, rows);
    let pos = layout_table(
        &tbl,
        0,
        &[],
        &[],
        240.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .expect("layout table");

    // 1. CellBreakMode::None keeps table intact and pushes to next page when first page too short.
    let res_none = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::None,
            repeat_header: true,
            first_page_available_height: 100.0,
            continuation_page_height: 300.0,
            ..Default::default()
        },
    );
    assert_eq!(res_none.slices.len(), 1);
    assert!(res_none.slices[0].pushed_to_next_page);
    assert_eq!(res_none.slices[0].row_range, 0..6);

    // 2. RowBreak with repeat_header (header 30px < 50% of 130px -> repeats on continuation pages!).
    let res_row = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: true,
            first_page_available_height: 120.0,
            continuation_page_height: 130.0,
            ..Default::default()
        },
    );
    assert!(res_row.slices.len() >= 2, "must split into >=2 pages");
    assert!(!res_row.header_repeat_suppressed);
    assert_eq!(res_row.header_row_count, 1);
    for slice in &res_row.slices[1..] {
        assert_eq!(
            slice.repeated_header_rows, 1,
            "continuation slice {} must repeat header row",
            slice.slice_index
        );
        assert!(slice.cells.iter().any(|c| c.is_repeated_header));
    }

    // 3. 50% overflow guard: header is 30px and continuation_page_height is 55px (30 >= 0.5 * 55 = 27.5).
    let res_guard = split_table_across_pages(
        &pos,
        &[],
        &SplitConfig {
            break_mode: CellBreakMode::RowBreak,
            repeat_header: true,
            first_page_available_height: 55.0,
            continuation_page_height: 55.0,
            max_header_page_ratio: 0.5,
            ..Default::default()
        },
    );
    assert!(
        res_guard.header_repeat_suppressed,
        "header >= 50% of continuation page height must suppress repeat_header"
    );
    for slice in &res_guard.slices[1..] {
        assert_eq!(slice.repeated_header_rows, 0);
    }

    // 4. CellBreak splits a tall 10-line cell across pages cleanly between lines with zero line loss!
    let tall_tbl = make_table(
        1,
        1,
        false,
        vec![TableRow {
            cells: vec![TableCell {
                height: HwpUnit::from_px(200.0),
                ..TableCell::simple(0, 0, HwpUnit::from_px(200.0), "TallCell")
            }],
        }],
    );
    let tall_pos = layout_table(
        &tall_tbl,
        0,
        &[],
        &[CellContentMetrics {
            content_height: 200.0,
        }],
        200.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    )
    .expect("tall layout");
    let cell_lines = vec![CellLineSlice::new(vec![20.0; 10])]; // 10 lines × 20px = 200px
    let res_cell = split_table_across_pages(
        &tall_pos,
        &cell_lines,
        &SplitConfig {
            break_mode: CellBreakMode::CellBreak,
            repeat_header: false,
            first_page_available_height: 90.0,
            continuation_page_height: 90.0,
            close_split_borders: false,
            ..Default::default()
        },
    );
    assert!(
        res_cell.slices.len() >= 3,
        "200px cell in 90px pages must split into >=3 slices"
    );
    let mut covered_lines = Vec::new();
    for (si, slice) in res_cell.slices.iter().enumerate() {
        assert_eq!(slice.cells.len(), 1);
        let frag = &slice.cells[0];
        if si == 0 {
            assert!(frag.is_continuation_head);
            assert!(!frag.is_continuation_tail);
            assert!(
                !frag.border_flags.bottom,
                "open bottom cut when close_split_borders=false"
            );
        } else if si + 1 == res_cell.slices.len() {
            assert!(!frag.is_continuation_head);
            assert!(frag.is_continuation_tail);
            assert!(
                !frag.border_flags.top,
                "open top cut when close_split_borders=false"
            );
        }
        covered_lines.extend(frag.line_range.clone());
    }
    assert_eq!(
        covered_lines,
        (0..10).collect::<Vec<_>>(),
        "CellBreak must partition lines 0..10 contiguously with zero drops or duplicates"
    );
}

#[test]
fn table_all_18_border_styles_shared_edge_precedence_and_diagonals() {
    // 1. All 18 BorderLineStyle variants (0..=17) emit valid Paint IR v2 commands.
    for raw in 0u8..=17u8 {
        let style = BorderLineStyle::from_hwp5(raw);
        let edge = RichBorderEdge {
            style,
            width: HwpUnit::from_px(2.0),
            color: ColorRef::rgb(20, 30, 40),
        };
        let mut cmds = Vec::new();
        emit_border_edge_commands(10.0, 20.0, 210.0, 20.0, edge, false, 0.0, &mut cmds);
        if raw == 0 {
            assert!(cmds.is_empty());
        } else {
            assert!(
                !cmds.is_empty(),
                "border style {style:?} (raw={raw}) must emit stroke commands"
            );
            assert_commands_finite_and_balanced(&cmds, &format!("border_style_{style:?}"));
        }
    }

    // 2. Shared-edge conflict resolution precedence invariants:
    // active > None, higher style priority > lower, wider > thinner, darker > lighter.
    let none_edge = RichBorderEdge::default();
    let thin_dash = RichBorderEdge {
        style: BorderLineStyle::Dash,
        width: HwpUnit::from_px(1.0),
        color: ColorRef::BLACK,
    };
    let thin_solid = RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::rgb(180, 180, 180));
    let thick_solid = RichBorderEdge::solid(HwpUnit::from_px(2.5), ColorRef::rgb(180, 180, 180));
    let dark_thick = RichBorderEdge::solid(HwpUnit::from_px(2.5), ColorRef::rgb(10, 10, 10));
    let double_thin = RichBorderEdge {
        style: BorderLineStyle::DoubleSlim,
        width: HwpUnit::from_px(1.5),
        color: ColorRef::rgb(50, 50, 50),
    };
    let double_thick = RichBorderEdge {
        style: BorderLineStyle::DoubleSlim,
        width: HwpUnit::from_px(2.5),
        color: ColorRef::rgb(50, 50, 50),
    };

    assert_eq!(resolve_shared_edge(none_edge, thin_dash), thin_dash);
    assert_eq!(resolve_shared_edge(thin_dash, none_edge), thin_dash);
    assert!(
        border_style_priority(BorderLineStyle::DoubleSlim)
            > border_style_priority(BorderLineStyle::Solid)
    );
    assert!(
        border_style_priority(BorderLineStyle::Solid)
            > border_style_priority(BorderLineStyle::Dash)
    );
    // Equal width: higher style priority wins (`Solid > Dash`, `DoubleSlim > Solid`).
    assert_eq!(resolve_shared_edge(thin_dash, thin_solid), thin_solid);
    assert_eq!(resolve_shared_edge(dark_thick, double_thick), double_thick);
    assert_eq!(resolve_shared_edge(double_thick, dark_thick), double_thick);
    // Unequal width: thicker stroke strictly wins even against higher-priority thinner style.
    assert_eq!(resolve_shared_edge(thin_solid, thick_solid), thick_solid);
    assert_eq!(resolve_shared_edge(dark_thick, double_thin), dark_thick);
    // Equal width + equal style: darker luminance wins.
    assert_eq!(resolve_shared_edge(thick_solid, dark_thick), dark_thick);

    // 3. Cell diagonals + anti-diagonals + center lines.
    let rect = RectPx {
        x: 40.0,
        y: 60.0,
        width: 120.0,
        height: 80.0,
    };
    let slash = DiagonalSpec {
        shape: DiagonalShape::LeftTopToBothEdges,
        crooked: false,
        is_counter: false,
    };
    let backslash = DiagonalSpec {
        shape: DiagonalShape::Slash,
        crooked: false,
        is_counter: false,
    };
    let diag_edge = RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK);
    let mut diag_cmds = Vec::new();
    emit_cell_diagonals(
        rect,
        slash,
        backslash,
        CenterLineKind::Cross,
        diag_edge,
        &mut diag_cmds,
    );
    assert!(
        diag_cmds.len() >= 6,
        "fan slash + backslash + cross center line should emit >=6 strokes, got {}",
        diag_cmds.len()
    );
    assert_commands_finite_and_balanced(&diag_cmds, "cell_diagonals");
}

#[test]
fn table_cell_text_rotation_90_270_and_all_fill_kinds() {
    // 1. 90° and 270° cell text-box axis transposition + affine corner containment invariant.
    let cell_rect = RectPx {
        x: 50.0,
        y: 100.0,
        width: 200.0,
        height: 60.0,
    };
    let pad = CellPadding::new(10.0, 10.0, 5.0, 5.0); // inner: 180 × 50

    let tb0 = compute_cell_text_box(cell_rect, pad, CellRotation::Deg0);
    assert!((tb0.measure_width - 180.0).abs() < 1e-6);
    assert!((tb0.measure_height - 50.0).abs() < 1e-6);

    for rot in [CellRotation::Deg90, CellRotation::Deg270] {
        let tb = compute_cell_text_box(cell_rect, pad, rot);
        assert!(
            (tb.measure_width - 50.0).abs() < 1e-6 && (tb.measure_height - 180.0).abs() < 1e-6,
            "{rot:?} must transpose wrapping/stacking axes"
        );
        let cr = tb.content_rect;
        for (lx, ly) in [
            (0.0, 0.0),
            (tb.measure_width, 0.0),
            (tb.measure_width, tb.measure_height),
            (0.0, tb.measure_height),
        ] {
            let (px, py) = tb.rotation_transform.transform_point(lx, ly);
            assert!(
                px >= cr.x - 1e-4
                    && px <= cr.x + cr.width + 1e-4
                    && py >= cr.y - 1e-4
                    && py <= cr.y + cr.height + 1e-4,
                "{rot:?} transformed corner ({px},{py}) escaped content_rect {cr:?}"
            );
        }
    }

    // 2. All 4 cell fill kinds: Solid+alpha, Gradients (all 4 kinds), Hatch (all 6 styles), Image (modes + watermark).
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 120.0,
        height: 80.0,
    };

    // Solid + HWP5 alpha byte
    let alpha_color = apply_hwp5_alpha(PaintColor::rgb(255, 0, 0), 128);
    assert_eq!(alpha_color.a, 128);
    let mut solid_cmds = Vec::new();
    emit_fill_brush(
        rect,
        &FillBrush::Solid(SolidFill {
            background_color: Some(ColorRef::rgb(255, 240, 220)),
            pattern_color: None,
            hatch_style: None,
            alpha: 200,
        }),
        &|_| None,
        &mut solid_cmds,
    );
    assert_eq!(solid_cmds.len(), 1);

    // All 4 GradientKinds
    for kind in [
        GradientKind::Linear,
        GradientKind::Radial,
        GradientKind::Conical,
        GradientKind::Square,
    ] {
        let g = GradientFill {
            kind,
            angle_deg: 35,
            colors: vec![
                ColorRef::rgb(255, 0, 0),
                ColorRef::rgb(0, 255, 0),
                ColorRef::rgb(0, 0, 255),
            ],
            positions: vec![0, 50, 100],
            ..Default::default()
        };
        let brush = build_gradient_brush(rect, &g).expect("gradient brush");
        match (kind, brush) {
            (GradientKind::Linear, PaintBrush::LinearGradient { stops, .. })
            | (GradientKind::Radial, PaintBrush::RadialGradient { stops, .. })
            | (GradientKind::Conical, PaintBrush::ConicalGradient { stops, .. })
            | (GradientKind::Square, PaintBrush::SquareGradient { stops, .. }) => {
                assert_eq!(stops.len(), 3);
            }
            other => panic!("unexpected gradient brush mapping: {other:?}"),
        }
    }

    // All 6 HatchStyles
    for hs in [
        ModelHatchStyle::Horizontal,
        ModelHatchStyle::Vertical,
        ModelHatchStyle::BackSlash,
        ModelHatchStyle::Slash,
        ModelHatchStyle::Cross,
        ModelHatchStyle::CrossDiagonal,
    ] {
        let mut hcmds = Vec::new();
        emit_fill_brush(
            rect,
            &FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::WHITE),
                pattern_color: Some(ColorRef::rgb(30, 64, 175)),
                hatch_style: Some(hs),
                alpha: 0,
            }),
            &|_| None,
            &mut hcmds,
        );
        assert!(
            hcmds.iter().any(|c| matches!(
                c,
                PaintCommand::FillRect {
                    brush: PaintBrush::HatchPattern { .. },
                    ..
                }
            )),
            "hatch {hs:?} must emit PaintBrush::HatchPattern"
        );
    }

    // ImageFill modes + watermark preset detection via emit_table_fills
    let mut arena = ResourceArena::new();
    let img_id = arena.insert_image(
        "image/png",
        make_solid_png(8, 8, [0, 128, 255, 255]),
        Some(8),
        Some(8),
    );
    let asset = ResolvedImageFillAsset {
        resource_id: img_id,
        natural_size: Some((8.0, 8.0)),
    };

    let wm_fill = ImageFill::watermark(1, ImageFillMode::Center);
    assert!(wm_fill.is_watermark_preset());

    let mut c0 = TableCell::simple(0, 0, HwpUnit::from_px(100.0), "ImgTile");
    c0.border_fill_id = 10;
    c0.height = HwpUnit::from_px(60.0);
    let mut c1 = TableCell::simple(1, 0, HwpUnit::from_px(100.0), "ImgWM");
    c1.border_fill_id = 11;
    c1.height = HwpUnit::from_px(60.0);
    let tbl = make_table(
        1,
        2,
        false,
        vec![TableRow {
            cells: vec![c0, c1],
        }],
    );
    let positioned = position_table(
        TableGrid::from_table(&tbl, 0).unwrap(),
        &[],
        &[],
        200.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );
    let bf10 = RichBorderFill {
        id: 10,
        fill: FillBrush::Image(ImageFill {
            mode: ImageFillMode::TileAll,
            bin_data_id: 1,
            effect: ImageEffect::RealPic,
            ..Default::default()
        }),
        ..Default::default()
    };
    let bf11 = RichBorderFill {
        id: 11,
        fill: FillBrush::Image(wm_fill),
        ..Default::default()
    };
    let fill_cmds = emit_table_fills(
        &positioned,
        0.0,
        0.0,
        |id| if id == 10 { bf10.clone() } else { bf11.clone() },
        None,
        |_| Some(asset),
    );
    assert!(
        fill_cmds.iter().any(|c| matches!(
            c,
            PaintCommand::DrawImage { .. }
                | PaintCommand::FillRect {
                    brush: PaintBrush::ImagePattern { .. },
                    ..
                }
        )),
        "table image fills must emit DrawImage or ImagePattern brush FillRect"
    );
    assert_commands_finite_and_balanced(&fill_cmds, "table_image_fills");
}

// ============================================================================
// 3. EQUATION SCRIPT v6.0 & DRAWING SHAPES
// ============================================================================

#[test]
fn equation_v6_advanced_constructs_and_layout_geometry() {
    let black = ColorRef::BLACK;
    let fs = 16.0;

    // 1. BENZENE: both AlternatingBonds and aromatic Circle with vertex substituents.
    let benz_alt = parse_equation("BENZENE { 1=OH & 4=CH_3 }");
    assert!(matches!(
        benz_alt,
        crate::renderer::equation::EqNode::Benzene {
            style: BenzeneStyle::AlternatingBonds,
            ..
        }
    ));
    let benz_circ = parse_equation("BENZENE { CIRCLE & 1=NO_2 & 3=Cl }");
    assert!(matches!(
        benz_circ,
        crate::renderer::equation::EqNode::Benzene {
            style: BenzeneStyle::Circle,
            ..
        }
    ));
    let b_box = layout_equation("BENZENE { CIRCLE & 1=NO_2 & 3=Cl }", fs, black);
    assert!(b_box.width > fs && b_box.height > fs);
    assert!(
        b_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::DrawEllipse { .. })),
        "BENZENE CIRCLE must emit aromatic interior DrawEllipse"
    );

    // 2. LADDER & SLADDER (synthetic division)
    let lad = parse_equation("LADDER { 2 & 12 # & 6 }");
    assert!(matches!(
        lad,
        crate::renderer::equation::EqNode::Ladder {
            synthetic: false,
            ..
        }
    ));
    let slad = parse_equation("SLADDER { 1 & 2 & 3 # & 1 & 3 }");
    assert!(matches!(
        slad,
        crate::renderer::equation::EqNode::Ladder {
            synthetic: true,
            ..
        }
    ));
    let lad_box = layout_equation("LADDER { 2 & 12 # & 6 }", fs, black);
    assert!(lad_box.width > 0.0 && lad_box.height > 0.0);
    assert!(
        lad_box
            .ops
            .iter()
            .any(|op| matches!(op, PaintOp::StrokeLine { .. } | PaintOp::StrokePath { .. }))
    );

    // 3. EQALIGN & CASES
    let eqa = parse_equation("EQALIGN { x + y &= 1 # 2x - y &= 3 }");
    assert!(matches!(
        eqa,
        crate::renderer::equation::EqNode::Matrix {
            kind: MatrixKind::EqAlign,
            ..
        }
    ));
    let cases = parse_equation("CASES { x & \"if \" x >= 0 # -x & \"if \" x < 0 }");
    assert!(matches!(
        cases,
        crate::renderer::equation::EqNode::Matrix {
            kind: MatrixKind::Cases,
            ..
        }
    ));
    let cases_box = layout_equation("CASES { x & x >= 0 # -x & x < 0 }", fs, black);
    assert!(cases_box.height > fs * 1.8 && cases_box.width > fs * 2.0);

    // 4. CHOOSE (binomial coefficient)
    let binom = parse_equation("{ n CHOOSE k }");
    assert!(matches!(
        binom,
        crate::renderer::equation::EqNode::Binom(_, _)
    ));
    let binom_box = layout_equation("{ n CHOOSE k }", fs, black);
    let plain_n = layout_equation("n", fs, black);
    assert!(binom_box.height > plain_n.height * 1.4);

    // 5. LSUB / LSUP (isotope pre-scripts: postfix and prefix forms + left-of-base geometry)
    let iso = parse_equation("C LSUB {6} LSUP {12}");
    match &iso {
        crate::renderer::equation::EqNode::PreScript {
            base,
            lsub: Some(sub_node),
            lsup: Some(sup_node),
        } => {
            assert_eq!(
                base.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("C".to_string())
            );
            assert_eq!(
                sub_node.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("6".to_string())
            );
            assert_eq!(
                sup_node.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("12".to_string())
            );
        }
        other => panic!("expected PreScript with both lsub and lsup, got {other:?}"),
    }
    let iso_prefix = parse_equation("LSUB {6} LSUP {12} C");
    match &iso_prefix {
        crate::renderer::equation::EqNode::PreScript {
            base,
            lsub: Some(sub_node),
            lsup: Some(sup_node),
        } => {
            assert_eq!(
                base.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("C".to_string())
            );
            assert_eq!(
                sub_node.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("6".to_string())
            );
            assert_eq!(
                sup_node.as_ref(),
                &crate::renderer::equation::EqNode::Symbol("12".to_string())
            );
        }
        other => panic!("expected prefix PreScript with both lsub and lsup, got {other:?}"),
    }
    let iso_lsup = parse_equation("C LSUP {12}");
    assert!(matches!(
        iso_lsup,
        crate::renderer::equation::EqNode::PreScript { lsup: Some(_), .. }
    ));
    let iso_box = layout_equation("C LSUB {6} LSUP {12}", fs, black);
    let plain_c = layout_equation("C", fs, black);
    assert!(iso_box.width > plain_c.width);
    let mut x_6 = None;
    let mut x_12 = None;
    let mut x_c = None;
    for op in &iso_box.ops {
        if let PaintOp::TextRun { x, text, .. } = op {
            match text.as_str() {
                "6" => x_6 = Some(*x),
                "12" => x_12 = Some(*x),
                "C" => x_c = Some(*x),
                _ => {}
            }
        }
    }
    assert!(
        x_6.unwrap() < x_c.unwrap() && x_12.unwrap() < x_c.unwrap(),
        "both LSUB ('6') and LSUP ('12') must render strictly left of base 'C'"
    );

    // 6. REL & BUILDREL
    let rel = parse_equation("REL { -> } { f } { g }");
    assert!(matches!(
        rel,
        crate::renderer::equation::EqNode::Rel {
            over: Some(_),
            under: Some(_),
            ..
        }
    ));
    let buildrel = parse_equation("BUILDREL { = } { def }");
    assert!(matches!(
        buildrel,
        crate::renderer::equation::EqNode::Rel {
            over: Some(_),
            under: None,
            ..
        }
    ));
    let rel_box = layout_equation("REL { -> } { f } { g }", fs, black);
    assert!(rel_box.height > fs * 1.2 && !rel_box.ops.is_empty());

    // 7. COLOR (named, 6-digit hex, and RGB triple; `#` is Hancom row-separator in lexer)
    let col_box = layout_equation(
        "COLOR { RED } { x } + COLOR { 0088FF } { y } + COLOR { 10, 200, 30 } { z }",
        fs,
        black,
    );
    let text_colors: Vec<ColorRef> = col_box
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { color, .. } => Some(*color),
            _ => None,
        })
        .collect();
    assert!(
        text_colors
            .iter()
            .any(|c| c.r > 180 && c.g < 60 && c.b < 60)
    );
    assert!(text_colors.contains(&ColorRef::rgb(0, 0x88, 0xFF)));
    assert!(text_colors.contains(&ColorRef::rgb(10, 200, 30)));

    // 8. PHANTOM / HPHANTOM / VPHANTOM invisibility & axis-preservation invariants
    let vis = layout_equation("x + y", fs, black);
    let ph = layout_equation("PHANTOM { x + y }", fs, black);
    let hph = layout_equation("HPHANTOM { x + y }", fs, black);
    let vph = layout_equation("VPHANTOM { x + y }", fs, black);
    assert!(matches!(
        parse_equation("PHANTOM { x }"),
        crate::renderer::equation::EqNode::Phantom {
            kind: PhantomKind::Full,
            ..
        }
    ));
    assert!(ph.ops.is_empty() && hph.ops.is_empty() && vph.ops.is_empty());
    assert!((ph.width - vis.width).abs() < 1e-4 && (ph.height - vis.height).abs() < 1e-4);
    assert!((hph.width - vis.width).abs() < 1e-4 && hph.height.abs() < 1e-4);
    assert!(vph.width.abs() < 1e-4 && (vph.height - vis.height).abs() < 1e-4);

    // Paint IR v2 layer & command emission check
    let cmds = layout_equation_to_commands("BENZENE { CIRCLE & 1=NO_2 }", fs, black);
    assert!(!cmds.is_empty());
    assert_commands_finite_and_balanced(&cmds, "equation_v2_benzene");
    let (_bx, layer) =
        layout_equation_to_layer("BENZENE { CIRCLE & 1=NO_2 }", 10.0, 20.0, fs, black);
    assert!(matches!(layer, LayerNode::Group { .. }));
    assert!(assert_layer_node_valid(&layer, "equation_v2_layer") > 0);
}

#[test]
fn equation_v6_all_decorations_font_styles_delimiters_and_dos_resilience() {
    let black = ColorRef::BLACK;
    let fs = 16.0;

    // 1. All 16+ EqDecoration keywords
    let decorations = [
        ("HAT", EqDecoration::Hat),
        ("BAR", EqDecoration::Bar),
        ("VEC", EqDecoration::Vec),
        ("TILDE", EqDecoration::Tilde),
        ("DOT", EqDecoration::Dot),
        ("DDOT", EqDecoration::Ddot),
        ("UNDER", EqDecoration::Under),
        ("UNDERLINE", EqDecoration::Underline),
        ("OVERLINE", EqDecoration::Overline),
        ("BOX", EqDecoration::Box),
        ("CHECK", EqDecoration::Check),
        ("ACUTE", EqDecoration::Acute),
        ("GRAVE", EqDecoration::Grave),
        ("BREVE", EqDecoration::Breve),
        ("ARCH", EqDecoration::Arch),
        ("DYAD", EqDecoration::Dyad),
        ("CANCEL", EqDecoration::Cancel),
        ("PRIME", EqDecoration::Prime),
        ("DPRIME", EqDecoration::Dprime),
        ("TPRIME", EqDecoration::Tprime),
    ];
    for (kw, expected) in decorations {
        let script = format!("{kw} {{ x }}");
        let ast = parse_equation(&script);
        assert!(
            matches!(ast, crate::renderer::equation::EqNode::Decorated { kind, .. } if kind == expected),
            "keyword {kw} must parse to EqDecoration::{expected:?}, got {ast:?}"
        );
        let b = layout_equation(&script, fs, black);
        assert!(
            b.width > 0.0 && b.height > 0.0 && !b.ops.is_empty(),
            "{kw} must produce non-empty finite layout"
        );
    }

    // 2. All 8 EqFontStyle modifiers
    let styles = [
        ("BOLD", EqFontStyle::Bold),
        ("RM", EqFontStyle::Roman),
        ("IT", EqFontStyle::Italic),
        ("SF", EqFontStyle::SansSerif),
        ("TT", EqFontStyle::Monospace),
        ("SCR", EqFontStyle::Calligraphic),
        ("FRAK", EqFontStyle::Fraktur),
        ("BB", EqFontStyle::Blackboard),
    ];
    for (kw, expected) in styles {
        let script = format!("{kw} {{ R }}");
        let ast = parse_equation(&script);
        assert!(
            matches!(ast, crate::renderer::equation::EqNode::Styled { style, .. } if style == expected),
            "font keyword {kw} must parse to EqFontStyle::{expected:?}"
        );
        let b = layout_equation(&script, fs, black);
        assert!(b.width > 0.0 && b.height > 0.0 && !b.ops.is_empty());
    }
    let bb_box = layout_equation("BB { R Z N Q C }", fs, black);
    let bb_text: String = bb_box
        .ops
        .iter()
        .filter_map(|op| match op {
            PaintOp::TextRun { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    for ch in ['ℝ', 'ℤ', 'ℕ', 'ℚ', 'ℂ'] {
        assert!(
            bb_text.contains(ch),
            "BB math alphabet must emit '{ch}' in {bb_text:?}"
        );
    }

    // 3. Extensible delimiters scale vertically with tall nested fractions.
    let short = layout_equation("LEFT ( x RIGHT )", fs, black);
    let tall = layout_equation(
        "LEFT ( { { 1 OVER x } OVER { 1 + { 1 OVER y } } } RIGHT )",
        fs,
        black,
    );
    assert!(
        tall.height > short.height * 2.0,
        "extensible delimiter around nested fraction ({}) must grow >2x short ({})",
        tall.height,
        short.height
    );
    for (l, r) in [
        ("[", "]"),
        ("{", "}"),
        ("|", "|"),
        ("lfloor", "rfloor"),
        ("lceil", "rceil"),
        ("langle", "rangle"),
    ] {
        let b = layout_equation(&format!("LEFT {l} {{ a OVER b }} RIGHT {r}"), fs, black);
        assert!(b.width > 0.0 && b.height > fs * 1.4 && !b.ops.is_empty());
    }

    // 4. Malformed & deep-nesting DoS resilience (depth >= MAX_PARSE_DEPTH = 64).
    let deep_braces = format!("{}x{}", "{".repeat(120), "}".repeat(120));
    let deep_delims = format!("{}x{}", "LEFT ( ".repeat(80), " RIGHT )".repeat(80));
    let nested_sqrt = format!("{}1{}", "SQRT { ".repeat(200), " }".repeat(200));
    for hostile in [
        "",
        "   ",
        "{{{{ a OVER",
        "}}}} RIGHT )",
        "FRAC SQRT OVER COLOR { } BENZENE { }",
        deep_braces.as_str(),
        deep_delims.as_str(),
        nested_sqrt.as_str(),
    ] {
        let b = layout_equation(hostile, fs, black);
        assert!(
            b.width.is_finite() && b.height.is_finite() && b.baseline.is_finite(),
            "hostile script must yield finite layout without panic"
        );
    }
}

#[test]
fn shapes_all_10x9_arrowheads_bezier_curves_and_recursive_containers() {
    // 1. Exhaustive 10 ArrowStyle × 9 ArrowSize matrix (90 combinations).
    assert_eq!(ArrowStyle::ALL.len(), 10);
    assert_eq!(ArrowSize::ALL.len(), 9);
    let stroke_w = 2.0;
    let color = PaintColor::rgb(15, 23, 42);

    // Monotonicity across SmallSmall < MediumMedium < LargeLarge
    let d_ss = arrow_dimensions(ArrowSize::SmallSmall, stroke_w);
    let d_mm = arrow_dimensions(ArrowSize::MediumMedium, stroke_w);
    let d_ll = arrow_dimensions(ArrowSize::LargeLarge, stroke_w);
    assert!(d_ss.half_width < d_mm.half_width && d_mm.half_width < d_ll.half_width);
    assert!(d_ss.length < d_mm.length && d_mm.length < d_ll.length);

    for style in ArrowStyle::ALL {
        for size in ArrowSize::ALL {
            let spec = ArrowSpec {
                style,
                size,
                filled: true,
            };
            let trim = compute_arrow_trim_px(spec, stroke_w);
            let cmds = build_arrow_commands((100.0, 50.0), (1.0, 0.0), spec, stroke_w, color);
            if style == ArrowStyle::Normal {
                assert_eq!(trim, 0.0);
                assert!(cmds.is_empty());
            } else {
                assert!(trim > 0.0, "{style:?}×{size:?} must have positive trim");
                assert!(
                    !cmds.is_empty(),
                    "{style:?}×{size:?} must emit marker PaintCommands"
                );
                assert_commands_finite_and_balanced(&cmds, &format!("arrow_{style:?}_{size:?}"));
            }
        }
    }

    // Very short line segment must never invert when trimmed.
    let (a, b) = trim_line_segment((0.0, 0.0), (4.0, 0.0), 10.0, 10.0);
    assert!(a.0 < b.0, "short segment trim must preserve direction");

    // 2. Cubic Bezier CurveShape with head/tail arrowheads.
    let curve_shape = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(200.0),
            height: HwpUnit::from_px(100.0),
            ..Default::default()
        },
        component: ShapeComponentAttr {
            border_line: ShapeBorderLine {
                width: HwpUnit::from_px(2.0),
                head_arrow: ArrowSpec {
                    style: ArrowStyle::FilledCircle,
                    size: ArrowSize::MediumMedium,
                    filled: true,
                },
                tail_arrow: ArrowSpec {
                    style: ArrowStyle::Arrow,
                    size: ArrowSize::LargeLarge,
                    filled: true,
                },
                ..Default::default()
            },
            ..Default::default()
        },
        geometry: DrawingGeometry::Curve(CurveShape {
            points: vec![(0, 7500), (5000, 0), (10000, 7500), (15000, 0)],
            segment_types: vec![CurveSegmentType::Curve; 3],
            closed: false,
        }),
    };
    let curve_cmds = render_shape_to_commands(&curve_shape, 20.0, 30.0);
    assert_commands_finite_and_balanced(&curve_cmds, "cubic_bezier_curve");
    let has_cubic = curve_cmds.iter().any(|c| match c {
        PaintCommand::StrokePath { path, .. } => path
            .verbs
            .iter()
            .any(|v| matches!(v, PathVerb::CubicTo { .. })),
        _ => false,
    });
    assert!(
        has_cubic,
        "CurveShape with Curve segments must emit CubicTo verbs"
    );
    assert!(
        curve_cmds.len() >= 3,
        "open curve with head+tail arrowheads must emit stroke + both arrow markers"
    );

    // 3. Recursive Container / Group transforms (nested rotations + flips) + depth guard.
    let child_rect = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(80.0),
            height: HwpUnit::from_px(40.0),
            ..Default::default()
        },
        component: ShapeComponentAttr {
            fill: FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::rgb(59, 130, 246)),
                ..Default::default()
            }),
            ..Default::default()
        },
        geometry: DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: 20,
            corners: [(0, 0), (6000, 0), (6000, 3000), (0, 3000)],
        }),
    };
    let child_poly = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(60.0),
            height: HwpUnit::from_px(60.0),
            ..Default::default()
        },
        component: ShapeComponentAttr {
            offset_x: HwpUnit::from_px(40.0),
            offset_y: HwpUnit::from_px(10.0),
            ..Default::default()
        },
        geometry: DrawingGeometry::Polygon(PolygonShape {
            points: vec![(0, 4500), (2250, 0), (4500, 4500)],
        }),
    };
    let inner_group = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(120.0),
            height: HwpUnit::from_px(80.0),
            rotation_deg: 30.0,
            ..Default::default()
        },
        component: ShapeComponentAttr {
            rotation_angle: 30,
            ..Default::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![child_rect, child_poly],
        }),
    };
    let outer_group = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(200.0),
            height: HwpUnit::from_px(140.0),
            flip_h: true,
            ..Default::default()
        },
        component: ShapeComponentAttr {
            horz_flip: true,
            ..Default::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![inner_group],
        }),
    };

    let mut ctx = ShapeRenderContext::new();
    let out = render_shape(&outer_group, 10.0, 10.0, &mut ctx);
    assert_commands_finite_and_balanced(&out.commands, "nested_container");
    let concat_count = out
        .commands
        .iter()
        .filter(|c| matches!(c, PaintCommand::ConcatTransform(_)))
        .count();
    assert!(
        concat_count >= 2,
        "nested flipped + rotated container must emit >=2 ConcatTransform ops, got {concat_count}"
    );

    // Deeply nested container (> MAX_CONTAINER_DEPTH = 32) must terminate cleanly without stack overflow.
    let mut deep = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(50.0),
            height: HwpUnit::from_px(50.0),
            ..Default::default()
        },
        component: ShapeComponentAttr::default(),
        geometry: DrawingGeometry::Rect(RectShape::default()),
    };
    for _ in 0..45 {
        deep = RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_px(50.0),
                height: HwpUnit::from_px(50.0),
                ..Default::default()
            },
            component: ShapeComponentAttr::default(),
            geometry: DrawingGeometry::Container(ContainerShape {
                children: vec![deep],
            }),
        };
    }
    let deep_out = render_shape(&deep, 0.0, 0.0, &mut ctx);
    assert_commands_finite_and_balanced(&deep_out.commands, "deep_container_guard");
}

#[test]
fn shapes_textart_envelopes_and_all_7_form_controls() {
    // 1. TextArt across curved & linear warps.
    let bounds = RectPx {
        x: 20.0,
        y: 30.0,
        width: 240.0,
        height: 80.0,
    };
    let (_, arch_left_y) = warp_point(TextArtWarp::ArchUp, 0.0, 0.5, bounds);
    let (_, arch_mid_y) = warp_point(TextArtWarp::ArchUp, 0.5, 0.5, bounds);
    assert!(
        arch_mid_y < arch_left_y,
        "ArchUp must lift midpoint above endpoints: mid={arch_mid_y}, left={arch_left_y}"
    );

    for warp in [
        TextArtShapeType::ArchUp,
        TextArtShapeType::ArchDown,
        TextArtShapeType::Wave1,
        TextArtShapeType::Circle,
        TextArtShapeType::Parallelogram,
        TextArtShapeType::TopTrapezoid,
        TextArtShapeType::Custom(1), // Inflate
        TextArtShapeType::Custom(2), // Deflate
    ] {
        let ta_shape = RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_px(240.0),
                height: HwpUnit::from_px(80.0),
                ..Default::default()
            },
            component: ShapeComponentAttr {
                fill: FillBrush::Solid(SolidFill {
                    background_color: Some(ColorRef::rgb(37, 99, 235)),
                    ..Default::default()
                }),
                shadow: ShapeShadow {
                    shadow_type: ShapeShadowType::RightBottom,
                    color: ColorRef::rgb(148, 163, 184),
                    offset_x: 150,
                    offset_y: 150,
                    alpha: 128,
                },
                ..Default::default()
            },
            geometry: DrawingGeometry::TextArt(TextArtShape {
                text: "HANCOM".to_string(),
                font_name: "Noto Sans KR".to_string(),
                shape_type: warp,
                align: TextArtAlign::Center,
                ..Default::default()
            }),
        };
        let cmds = render_shape_to_commands(&ta_shape, 20.0, 30.0);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PaintCommand::FillPath { .. })),
            "TextArt {warp:?} must emit filled vector glyph paths"
        );
        assert_commands_finite_and_balanced(&cmds, &format!("textart_{warp:?}"));
    }

    // 2. All 7 classic FormObject controls.
    assert_eq!(FormControlKind::ALL.len(), 7);
    let typo = FormTypography::default();
    let form_rect = RectPx {
        x: 10.0,
        y: 10.0,
        width: 160.0,
        height: 48.0,
    };

    for kind in FormControlKind::ALL {
        let mut form = FormObject {
            kind,
            name: format!("ctrl_{kind:?}"),
            caption: format!("{kind:?} Label"),
            text: "Editable Text".to_string(),
            value: "42".to_string(),
            check_state: CheckState::Checked,
            enabled: true,
            items: vec!["Alpha".into(), "Beta".into(), "Gamma".into()],
            selected_indices: vec![1],
            multiline: kind == FormControlKind::Edit,
            scroll_orientation: ScrollBarOrientation::Horizontal,
            ..Default::default()
        };
        let (node, cmds) = render_form_object(&form, form_rect, &typo);
        assert!(
            matches!(
                node,
                LayerNode::Group {
                    metadata: Some(ref m),
                    ..
                } if m.role == Some(SemanticRole::FormControl)
            ),
            "{kind:?} must wrap in SemanticRole::FormControl"
        );
        assert!(
            !cmds.is_empty(),
            "FormControlKind::{kind:?} must emit non-empty chrome/text commands"
        );
        assert_commands_finite_and_balanced(&cmds, &format!("form_{kind:?}"));

        // Verify state-dependent visual distinction for CheckBox & RadioButton.
        if matches!(
            kind,
            FormControlKind::CheckBox | FormControlKind::RadioButton
        ) {
            form.check_state = CheckState::Unchecked;
            let (_, unchecked_cmds) = render_form_object(&form, form_rect, &typo);
            assert_ne!(
                cmds.len(),
                unchecked_cmds.len(),
                "{kind:?} checked vs unchecked must produce distinct mark commands"
            );
            if kind == FormControlKind::CheckBox {
                form.check_state = CheckState::Indeterminate;
                let (_, indet_cmds) = render_form_object(&form, form_rect, &typo);
                assert!(!indet_cmds.is_empty());
                assert_commands_finite_and_balanced(&indet_cmds, "checkbox_indeterminate");
            }
        }
        if kind == FormControlKind::ScrollBar {
            form.scroll_orientation = ScrollBarOrientation::Vertical;
            let (_, vert_cmds) = render_form_object(
                &form,
                RectPx {
                    x: 10.0,
                    y: 10.0,
                    width: 20.0,
                    height: 120.0,
                },
                &typo,
            );
            assert!(!vert_cmds.is_empty());
            assert_commands_finite_and_balanced(&vert_cmds, "scrollbar_vertical");
        }
    }
}

// ============================================================================
// 4. DEEP PAGINATION & PAINT IR v2 BACKENDS
// ============================================================================

#[test]
fn pagination_columns_balanced_parallel_and_unequal_widths() {
    // 1. Unequal widths via HWP 5.0 32768 proportional weights + Mirror direction on odd vs even pages.
    let prop_col = ColDef {
        column_type: ColumnType::Newspaper,
        count: 3,
        direction: ColumnDirection::Mirror,
        same_width: false,
        proportional_weights: Some(vec![(12_000, 1_384), (10_000, 1_384), (8_000, 0)]),
        separator_line: RichBorderEdge {
            style: BorderLineStyle::DashDot,
            width: HwpUnit::from_px(1.0),
            color: ColorRef::rgb(100, 116, 139),
        },
        ..Default::default()
    };
    let geom_odd = ColumnGeometry::from_col_def(&prop_col, 40.0, 500.0, 0);
    let geom_even = ColumnGeometry::from_col_def(&prop_col, 40.0, 500.0, 1);
    assert_eq!(geom_odd.count(), 3);
    assert_eq!(geom_odd.separator_xs.len(), 2);
    assert!(
        geom_odd.col(0).x_px < geom_odd.col(1).x_px && geom_odd.col(1).x_px < geom_odd.col(2).x_px
    );
    assert!(
        geom_even.col(0).x_px > geom_even.col(1).x_px
            && geom_even.col(1).x_px > geom_even.col(2).x_px
    );
    assert!(geom_odd.col(0).width_px > geom_odd.col(2).width_px);

    let sep_cmds = emit_column_separators(&geom_odd, &prop_col.separator_line, 50.0, 700.0);
    assert!(!sep_cmds.is_empty());
    assert_commands_finite_and_balanced(&sep_cmds, "column_separators");

    // 2. BalancedNewspaper vs Newspaper: 6 items × 20px in 3 equal columns (page budget = 400px).
    let equal_3 = ColDef {
        column_type: ColumnType::BalancedNewspaper,
        count: 3,
        same_width: true,
        gap: HwpUnit::from_px(16.0),
        ..Default::default()
    };
    let g3 = ColumnGeometry::from_col_def(&equal_3, 40.0, 482.0, 0);
    let items: Vec<ColumnBandItem> = (0..6).map(|i| ColumnBandItem::new(i, 20.0)).collect();

    let seq = layout_newspaper_columns(&g3, &items, 100.0, 500.0);
    assert!(
        seq.placements.iter().all(|p| p.col_index == 0),
        "regular Newspaper puts all 120px of items into column 0 when budget is 400px"
    );

    let bal = layout_balanced_newspaper_columns(&g3, &items, 100.0, 500.0);
    assert_eq!(bal.overflow_start_index, None);
    assert_eq!(bal.placements.len(), 6);
    assert!(
        (bal.column_bottoms[0] - 140.0).abs() < 1e-4
            && (bal.column_bottoms[1] - 140.0).abs() < 1e-4
            && (bal.column_bottoms[2] - 140.0).abs() < 1e-4,
        "BalancedNewspaper must distribute 6 equal items evenly (2 per col -> bottom 140): {:?}",
        bal.column_bottoms
    );
    assert!((bal.band_height() - 40.0).abs() < 1e-4);

    // 3. Parallel columns: sibling items synchronize into horizontal row bands!
    let par_def = ColDef {
        column_type: ColumnType::Parallel,
        count: 2,
        same_width: true,
        gap: HwpUnit::from_px(20.0),
        ..Default::default()
    };
    let g2 = ColumnGeometry::from_col_def(&par_def, 40.0, 420.0, 0);
    let par_items = vec![
        ColumnBandItem::new(0, 30.0).with_parallel_col(0),
        ColumnBandItem::new(1, 50.0).with_parallel_col(1),
        ColumnBandItem::new(2, 20.0).with_parallel_col(0),
        ColumnBandItem::new(3, 20.0).with_parallel_col(1),
    ];
    let par = layout_parallel_columns(&g2, &par_items, 100.0, 500.0);
    assert_eq!(par.placements.len(), 4);
    assert!((par.placements[0].y_px - 100.0).abs() < 1e-4);
    assert!((par.placements[1].y_px - 100.0).abs() < 1e-4);
    assert!(
        (par.placements[2].y_px - par.placements[3].y_px).abs() < 1e-4
            && par.placements[2].y_px >= 150.0 - 1e-4,
        "second parallel band must start synchronized below taller row-0 column: {:?}",
        par.placements
    );
}

#[test]
fn pagination_footnote_convergence_and_continuation_across_pages() {
    let shape = FootnoteShape::default();

    let make_note = |num: u32, line_count: usize, is_endnote: bool| MeasuredNote {
        number: num,
        marker: format!("{num})"),
        is_endnote,
        source_col: 0,
        lines: (0..line_count)
            .map(|li| {
                MeasuredNoteLine::simple_text(
                    format!("Note {num} line {li}"),
                    "'Noto Serif KR', serif",
                    10.0,
                    PaintColor::BLACK,
                    320.0,
                    16.0,
                )
            })
            .collect(),
    };

    // 1. Coupled body+footnote budget convergence:
    // Page height = 160px. Line 0 (40px, note 1 = 2 lines) fits; Line 1 (40px, note 2 = 4 lines -> 64px)
    // would push total over 160px, so Line 1 AND its footnote are pushed together to page 2!
    let body = vec![
        BodyLineNoteRef {
            line_index: 0,
            height_px: 40.0,
            footnotes: vec![make_note(1, 2, false)],
        },
        BodyLineNoteRef {
            line_index: 1,
            height_px: 40.0,
            footnotes: vec![make_note(2, 4, false)],
        },
    ];
    let conv1 = converge_page_footnotes(&body, 160.0, &shape, None);
    assert_eq!(
        conv1.admitted_body_lines, 1,
        "line 1 + its footnote must move to page 2"
    );
    assert_eq!(conv1.placed_notes.len(), 1);
    assert_eq!(conv1.placed_notes[0].number, 1);
    assert!(conv1.carryover_to_next_page.is_none());
    assert!(conv1.body_used_height_px + conv1.footnote_area_height_px <= 160.0 + 1e-4);

    // 2. Anti-oscillation long-footnote split + continuation on next page.
    let huge_body = vec![BodyLineNoteRef {
        line_index: 0,
        height_px: 24.0,
        footnotes: vec![make_note(1, 10, false)], // 160px of footnote lines in a 130px page!
    }];
    let page1 = converge_page_footnotes(&huge_body, 130.0, &shape, None);
    assert_eq!(
        page1.admitted_body_lines, 1,
        "anti-oscillation rule keeps line 0 on empty page"
    );
    assert!(!page1.starts_with_continuation);
    let head_lines = page1.placed_notes[0].lines.len();
    let carry = page1
        .carryover_to_next_page
        .clone()
        .expect("oversized footnote must produce carryover to page 2");
    assert!(head_lines > 0 && !carry.remaining_lines.is_empty());
    assert_eq!(
        head_lines + carry.remaining_lines.len(),
        10,
        "split must preserve all 10 lines with zero loss"
    );

    let page2 = converge_page_footnotes(&[], 130.0, &shape, Some(carry));
    assert!(page2.starts_with_continuation);
    let p2_lines = page2.placed_notes[0].lines.len();
    let p2_rem = page2
        .carryover_to_next_page
        .as_ref()
        .map_or(0, |c| c.remaining_lines.len());
    assert_eq!(head_lines + p2_lines + p2_rem, 10);

    // Emit Paint IR v2 footnote LayerNodes on page 1 and page 2 (continuation rule).
    let g1 = ColumnGeometry::from_col_def(&ColDef::default(), 50.0, 400.0, 0);
    let fn_nodes_1 = emit_page_footnotes(&page1.placed_notes, &shape, &g1, 700.0, false);
    let fn_nodes_2 = emit_page_footnotes(&page2.placed_notes, &shape, &g1, 700.0, true);
    assert!(!fn_nodes_1.is_empty() && !fn_nodes_2.is_empty());
    for node in &fn_nodes_1 {
        assert!(assert_layer_node_valid(node, "page1_footnotes") > 0);
    }
    for node in &fn_nodes_2 {
        assert!(assert_layer_node_valid(node, "page2_continuation_footnotes") > 0);
    }

    // 3. Endnotes & NoteCounterState restart rules.
    let mut counter = NoteCounterState::new(1, 1);
    assert_eq!(counter.next_footnote(&shape).0, 1);
    assert_eq!(counter.next_footnote(&shape).0, 2);
    let restart_page_shape = FootnoteShape {
        numbering: NoteNumberingRule::RestartPage,
        start_number: 1,
        ..Default::default()
    };
    counter.on_new_page(&restart_page_shape);
    assert_eq!(counter.next_footnote(&restart_page_shape).0, 1);

    let mut endnotes = EndnoteCollector::new();
    endnotes.push(make_note(1, 3, true));
    endnotes.push(make_note(2, 3, true));
    let drained = endnotes.drain_all();
    let en_shape = EndnoteShape::default();
    let en_blocks = emit_endnotes_paginated(&drained, &en_shape, 50.0, 400.0, 600.0, 60.0, 680.0);
    assert!(!en_blocks.is_empty());
    for blk in &en_blocks {
        assert!(assert_layer_node_valid(&blk.node, "endnote_block") > 0);
    }
}

#[test]
fn pagination_furniture_headers_footers_hiding_masters_borders_watermarks_linenums() {
    let pd = PageDef::default();

    // 1. Even / Odd / Both header & footer resolution + PageHiding on page 0.
    let headers = vec![
        RichHeaderFooter {
            is_footer: false,
            apply_to: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text("BOTH-HDR")],
            ..Default::default()
        },
        RichHeaderFooter {
            is_footer: false,
            apply_to: ApplyPageTarget::Even,
            paragraphs: vec![Paragraph::from_text("EVEN-HDR")],
            ..Default::default()
        },
        RichHeaderFooter {
            is_footer: false,
            apply_to: ApplyPageTarget::Odd,
            paragraphs: vec![Paragraph::from_text("ODD-HDR")],
            ..Default::default()
        },
    ];
    let footers = vec![
        RichHeaderFooter {
            is_footer: true,
            apply_to: ApplyPageTarget::Both,
            paragraphs: vec![Paragraph::from_text("BOTH-FTR")],
            ..Default::default()
        },
        RichHeaderFooter {
            is_footer: true,
            apply_to: ApplyPageTarget::Even,
            paragraphs: vec![Paragraph::from_text("EVEN-FTR")],
            ..Default::default()
        },
    ];

    let mut sec_def = SectionDef::default();
    sec_def.flags |= SectionDef::FLAG_HIDE_HEADER | SectionDef::FLAG_HIDE_BORDER;
    let hide_p0 = effective_page_hiding(&sec_def, 0, None);
    let hide_p1 = effective_page_hiding(&sec_def, 1, None);
    assert!(hide_p0.hide_header && hide_p0.hide_border);
    assert!(!hide_p1.hide_header && !hide_p1.hide_border);

    assert!(select_header_for_page(&headers, 0, hide_p0).is_none());
    assert_eq!(
        select_footer_for_page(&footers, 0, hide_p0)
            .unwrap()
            .paragraphs[0]
            .plain_text(),
        "BOTH-FTR"
    );
    assert_eq!(
        select_header_for_page(&headers, 1, hide_p1)
            .unwrap()
            .paragraphs[0]
            .plain_text(),
        "EVEN-HDR"
    );
    assert_eq!(
        select_footer_for_page(&footers, 1, hide_p1)
            .unwrap()
            .paragraphs[0]
            .plain_text(),
        "EVEN-FTR"
    );
    assert_eq!(
        select_header_for_page(&headers, 2, PageHidingFlags::default())
            .unwrap()
            .paragraphs[0]
            .plain_text(),
        "ODD-HDR"
    );

    // 2. Master pages: targets, overlap/replace_base, hide_master_page, and z-plane routing.
    let mp_base = RichMasterPage {
        apply_to: MasterPageTarget::Both,
        overlap: true,
        master_front: false,
        paragraphs: vec![Paragraph::from_text("BASE-BG")],
        ..Default::default()
    };
    let mp_front_last = RichMasterPage {
        apply_to: MasterPageTarget::LastPage,
        overlap: true,
        master_front: true,
        paragraphs: vec![Paragraph::from_text("LAST-FG")],
        ..Default::default()
    };
    let mp_opt2 = RichMasterPage {
        apply_to: MasterPageTarget::OptionalPage(2),
        overlap: false,
        replace_base: true,
        master_front: false,
        paragraphs: vec![Paragraph::from_text("PAGE2-REPLACE")],
        ..Default::default()
    };
    assert_eq!(
        master_page_paint_plane(&mp_base),
        PaintPlane::MasterBackground
    );
    assert_eq!(
        master_page_paint_plane(&mp_front_last),
        PaintPlane::PageForeground
    );

    let masters = [mp_base, mp_opt2, mp_front_last];
    let m_p0 = select_master_pages_for_page(&masters, 0, 3, PageHidingFlags::default());
    assert_eq!(m_p0.len(), 1);
    let m_p1 = select_master_pages_for_page(&masters, 1, 3, PageHidingFlags::default());
    assert_eq!(
        m_p1.len(),
        1,
        "replace_base on page 2 must replace base master"
    );
    assert_eq!(m_p1[0].paragraphs[0].plain_text(), "PAGE2-REPLACE");
    let m_p2 = select_master_pages_for_page(&masters, 2, 3, PageHidingFlags::default());
    assert_eq!(
        m_p2.len(),
        2,
        "last page overlaps base + LastPage foreground"
    );
    assert!(
        select_master_pages_for_page(
            &masters,
            2,
            3,
            PageHidingFlags {
                hide_master_page: true,
                ..Default::default()
            }
        )
        .is_empty()
    );

    // 3. Page borders (`PaperBased` vs `BodyBased`, `PageFillArea`, `hide_border`).
    let pbf_paper = PageBorderFill {
        apply_to: ApplyPageTarget::Both,
        basis: PageBorderBasis::PaperBased,
        fill_area: PageFillArea::Paper,
        border_fill_id: 5,
        offsets: Margins {
            left: HwpUnit::from_mm(10.0),
            right: HwpUnit::from_mm(10.0),
            top: HwpUnit::from_mm(10.0),
            bottom: HwpUnit::from_mm(10.0),
        },
        ..Default::default()
    };
    let pbf_body = PageBorderFill {
        basis: PageBorderBasis::BodyBased,
        fill_area: PageFillArea::Content,
        header_inside: true,
        footer_inside: true,
        ..pbf_paper
    };
    let (paper_br, paper_fr) = compute_page_border_and_fill_rects(&pbf_paper, &pd);
    let (body_br, body_fr) = compute_page_border_and_fill_rects(&pbf_body, &pd);
    assert!(paper_br.width > body_br.width && paper_fr.width > body_fr.width);

    let mut doc_info = DocInfo::default();
    let mut ext = DocInfoExt::default();
    ext.rich_border_fills.push(RichBorderFill {
        id: 5,
        left: RichBorderEdge::solid(HwpUnit::from_px(1.5), ColorRef::BLACK),
        right: RichBorderEdge::solid(HwpUnit::from_px(1.5), ColorRef::BLACK),
        top: RichBorderEdge::solid(HwpUnit::from_px(1.5), ColorRef::BLACK),
        bottom: RichBorderEdge::solid(HwpUnit::from_px(1.5), ColorRef::BLACK),
        fill: FillBrush::Solid(SolidFill {
            background_color: Some(ColorRef::rgb(250, 250, 245)),
            ..Default::default()
        }),
        ..Default::default()
    });
    let mut border_sec = SectionDef::default();
    border_sec.page_border_fills[0] = pbf_paper;
    let mut arena = ResourceArena::new();
    let border_node = emit_page_border_fill(
        &border_sec,
        0,
        PageHidingFlags::default(),
        &doc_info,
        Some(&ext),
        &mut arena,
    )
    .expect("visible page border/fill must emit LayerNode");
    assert!(
        assert_layer_node_valid(&border_node, "page_border_fill") >= 5,
        "fill + 4 borders must emit >=5 commands"
    );

    let hidden_border_node = emit_page_border_fill(
        &border_sec,
        0,
        PageHidingFlags {
            hide_border: true,
            hide_fill: true,
            ..Default::default()
        },
        &doc_info,
        Some(&ext),
        &mut arena,
    );
    assert!(hidden_border_node.is_none());

    // 4. Watermarks: both Text (behind vs front) and Image (embedded PNG -> ResourceArena).
    let (wm_plane, wm_node) = emit_watermark(
        &WatermarkSpec::Text {
            text: "CONFIDENTIAL".to_string(),
            font_name: "Noto Sans KR".to_string(),
            font_size: HwpUnit::from_pt(48.0),
            color: ColorRef::rgb(200, 30, 30),
            alpha: 64,
            rotation_deg: -45.0,
            behind_text: true,
        },
        &pd,
        &doc_info,
        &mut arena,
    )
    .expect("text watermark");
    assert_eq!(wm_plane, PaintPlane::MasterBackground);
    assert!(matches!(
        wm_node,
        LayerNode::Group {
            transform: Some(_),
            opacity,
            metadata: Some(ref m),
            ..
        } if opacity < 0.5 && m.role == Some(SemanticRole::Watermark)
    ));

    doc_info.bin_data.push(BinDataItem {
        id: 7,
        name: "wm.png".to_string(),
        ext: "png".to_string(),
        data: make_solid_png(16, 16, [220, 220, 240, 255]),
    });
    let (wm_img_plane, _wm_img_node) = emit_watermark(
        &WatermarkSpec::Image {
            bin_data_id: 7,
            mode: ImageFillMode::Center,
            brightness: 70,
            contrast: -50,
            alpha: 90,
            behind_text: false,
        },
        &pd,
        &doc_info,
        &mut arena,
    )
    .expect("image watermark");
    assert_eq!(wm_img_plane, PaintPlane::PageForeground);
    assert_eq!(arena.stats().image_count, 1);

    // 5. Line numbers: RestartPage + count_by=5 + margin X placement.
    let ln_shape = LineNumberShape {
        restart_type: LineNumberRestart::RestartPage,
        count_by: 5,
        distance: HwpUnit::from_mm(6.0),
        start_number: 1,
    };
    let mut ln_state = LineNumberState::new();
    ln_state.on_new_section(Some(ln_shape));
    let emitted_p1: Vec<u32> = (0..10)
        .filter_map(|_| ln_state.next_line(Some(ln_shape)))
        .collect();
    assert_eq!(emitted_p1, vec![5, 10]);
    ln_state.on_new_page(Some(ln_shape));
    let emitted_p2: Vec<u32> = (0..5)
        .filter_map(|_| ln_state.next_line(Some(ln_shape)))
        .collect();
    assert_eq!(
        emitted_p2,
        vec![5],
        "RestartPage must reset numbering on page 2"
    );

    let ln_cmd = emit_line_number_command(5, 80.0, 120.0, ln_shape);
    if let PaintCommand::DrawText { x, text, .. } = ln_cmd {
        assert_eq!(text, "5");
        assert!(
            x < 80.0,
            "line number must sit strictly in left margin of column"
        );
    } else {
        panic!("expected DrawText for line number");
    }
}

#[test]
fn pagination_track_changes_view_modes_memos_and_print_suppression() {
    let text = "Hello inserted deleted world";
    // "inserted " = 6..15, "deleted " = 15..23
    let markers = vec![
        TrackChangeMarker {
            pos: 6,
            tc_id: 1,
            kind: TrackChangeMarkerKind::InsertBegin,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 15,
            tc_id: 1,
            kind: TrackChangeMarkerKind::InsertEnd,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 15,
            tc_id: 2,
            kind: TrackChangeMarkerKind::DeleteBegin,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 23,
            tc_id: 2,
            kind: TrackChangeMarkerKind::DeleteEnd,
            para_end: false,
        },
    ];
    let changes = vec![
        TrackChange {
            id: 1,
            kind: TrackChangeKind::Insert,
            author_id: 10,
            ..Default::default()
        },
        TrackChange {
            id: 2,
            kind: TrackChangeKind::Delete,
            author_id: 20,
            ..Default::default()
        },
    ];
    let authors = vec![
        TrackChangeAuthor {
            id: 10,
            name: "Alice".to_string(),
            color: Some(ColorRef::rgb(0, 100, 220)),
            ..Default::default()
        },
        TrackChangeAuthor {
            id: 20,
            name: "Bob".to_string(),
            color: Some(ColorRef::rgb(220, 30, 40)),
            ..Default::default()
        },
    ];

    // 1. Final view: keeps insertion, drops deletion.
    let (final_segs, _, _) = resolve_track_change_segments(
        text,
        &markers,
        &changes,
        &authors,
        TrackChangeViewMode::Final,
    );
    let final_str: String = final_segs.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(final_str, "Hello inserted world");
    assert!(
        final_segs
            .iter()
            .all(|s| s.kind == TrackedSegmentKind::Normal)
    );

    // 2. Original view: drops insertion, keeps deletion.
    let (orig_segs, _, _) = resolve_track_change_segments(
        text,
        &markers,
        &changes,
        &authors,
        TrackChangeViewMode::Original,
    );
    let orig_str: String = orig_segs.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(orig_str, "Hello deleted world");

    // 3. Markup (AllMarkup): keeps both with distinct author colors + change bar color.
    let (mk_segs, has_tc, bar_color) =
        resolve_track_change_segments(text, &markers, &changes, &authors, TRACK_CHANGE_ALL_MARKUP);
    assert!(has_tc);
    let bar_col = bar_color.expect("Markup view must produce margin change bar color");
    assert!(mk_segs.iter().any(|s| matches!(
        s.kind,
        TrackedSegmentKind::Inserted { color, .. } if color == PaintColor::rgb(0, 100, 220)
    )));
    assert!(mk_segs.iter().any(|s| matches!(
        s.kind,
        TrackedSegmentKind::Deleted { color, .. } if color == PaintColor::rgb(220, 30, 40)
    )));

    let line_cmds = emit_tracked_line_commands(
        &mk_segs,
        50.0,
        120.0,
        "'Noto Sans KR', sans-serif",
        14.0,
        PaintColor::BLACK,
        |s| (s.chars().count() as f64) * 7.5,
    );
    assert!(line_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. } if decorations.underline.is_some()
    )));
    assert!(line_cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. } if decorations.strikeout.is_some()
    )));
    let bar_node = emit_margin_change_bar(50.0, 106.0, 124.0, bar_col);
    assert!(assert_layer_node_valid(&bar_node, "margin_change_bar") >= 1);

    // 4. Margin memo balloons stack without vertical collision in Screen, suppressed in Print.
    let memo1 = MemoEntry {
        number: 1,
        author: "Alice".to_string(),
        timestamp: "2026-12-21".to_string(),
        memo_shape_id: 0,
        paragraphs: vec![Paragraph::from_text("First review comment")],
        raw_data: None,
    };
    let memo2 = MemoEntry {
        number: 2,
        author: "Bob".to_string(),
        timestamp: "2026-12-21".to_string(),
        memo_shape_id: 0,
        paragraphs: vec![Paragraph::from_text("Second colliding comment")],
        raw_data: None,
    };
    let inputs = [
        MemoCalloutInput {
            memo: &memo1,
            anchor_rect: RectPx {
                x: 340.0,
                y: 120.0,
                width: 40.0,
                height: 16.0,
            },
        },
        MemoCalloutInput {
            memo: &memo2,
            anchor_rect: RectPx {
                x: 340.0,
                y: 124.0, // collides vertically with memo1!
                width: 40.0,
                height: 16.0,
            },
        },
    ];
    let (cards_screen, node_screen) = layout_and_emit_memo_balloons(
        &inputs,
        700.0,
        500.0,
        40.0,
        None,
        RenderProfile::Screen,
        false,
    );
    assert_eq!(cards_screen.len(), 2);
    assert!(
        cards_screen[1].card_rect.y
            >= cards_screen[0].card_rect.y + cards_screen[0].card_rect.height - 1e-4,
        "colliding margin memo balloons must stack without overlapping"
    );
    let screen_layer = node_screen.expect("Screen mode must emit memo balloon LayerNode");
    assert!(assert_layer_node_valid(&screen_layer, "memo_balloons") > 0);

    let (cards_print, node_print) = layout_and_emit_memo_balloons(
        &inputs,
        700.0,
        500.0,
        40.0,
        None,
        RenderProfile::Print,
        false,
    );
    assert!(
        cards_print.is_empty() && node_print.is_none(),
        "memos suppressed in Print when print_markup=false"
    );

    // 5. ClickHere & HiddenComment Screen-vs-Print suppression.
    let clickhere = FieldControl {
        kind: FieldKind::ClickHere,
        name: "placeholder".to_string(),
        command: String::new(),
        instruction: "여기를 클릭하여 입력".to_string(),
        text: "여기를 클릭하여 입력".to_string(),
    };
    assert!(!should_suppress_clickhere_field(
        &clickhere,
        RenderProfile::Screen
    ));
    assert!(should_suppress_clickhere_field(
        &clickhere,
        RenderProfile::Print
    ));

    let hc = HiddenComment {
        paragraphs: vec![Paragraph::from_text("Secret editor note")],
        raw_data: None,
    };
    assert!(emit_hidden_comment_indicator(&hc, 60.0, 120.0, RenderProfile::Screen).is_some());
    assert!(emit_hidden_comment_indicator(&hc, 60.0, 120.0, RenderProfile::Print).is_none());
}

#[test]
fn paint_ir_v2_e2e_validator_svg_png_deterministic_pdf_and_html5() {
    // Construct a comprehensive 2-page DocumentLossless exercising:
    // - Outline headings (PDF /Outlines + HTML TOC)
    // - Bookmark + internal GoTo & external URI links (PDF /Annots + SVG <a>)
    // - RichTable with GradientFill (/Shading) + HatchStyle pattern (/Pattern) + borders
    // - Embedded real PNG image, Equation, FormObject, Dutmal/Ruby, Footnote
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    let png_bytes = make_solid_png(16, 16, [37, 99, 235, 255]);
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "badge.png".to_string(),
        ext: "png".to_string(),
        data: png_bytes,
    });

    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..Default::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        ..Default::default()
    });

    // Para 0: Top-level heading
    doc.sections[0].paragraphs.push(Paragraph::styled_text(
        h1_ps,
        0,
        "1. Paint IR v2 Verification",
    ));

    // Para 1: Child heading + bookmark target
    doc.sections[0].paragraphs.push(Paragraph::styled_text(
        h2_ps,
        0,
        "1.1 Vector, Shading & Pattern Pipeline",
    ));

    // Para 2: Body text + Picture + Equation + Footnote
    let mut body_p = Paragraph::from_text("Full end-to-end rendering verification paragraph.");
    body_p.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_px(48.0),
            height: HwpUnit::from_px(48.0),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "Blue Badge".to_string(),
        }),
    ));
    body_p.runs.push(Run::control(
        0,
        InlineControl::Equation(EquationObject::new("{ a OVER b } + SQRT { c^2 + d^2 }")),
    ));
    body_p.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text(
                "Footnote verifying end-to-end note output.",
            )],
        })),
    ));
    doc.sections[0].paragraphs.push(body_p);

    // Para 3 (page 2 via explicit page_break)
    let mut p2 = Paragraph::styled_text(h1_ps, 0, "2. Second Page Summary");
    p2.page_break = true;
    doc.sections[0].paragraphs.push(p2);

    let mut lossless = DocumentLossless::from_document(doc);

    // Register GradientFill (id 30 -> PDF /Shading) and HatchStyle Pattern (id 31 -> PDF /Pattern).
    lossless
        .doc_info_ext
        .rich_border_fills
        .push(RichBorderFill {
            id: 30,
            left: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            right: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            top: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            bottom: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            fill: FillBrush::Gradient(GradientFill {
                kind: GradientKind::Linear,
                angle_deg: 45,
                colors: vec![ColorRef::rgb(219, 234, 254), ColorRef::rgb(59, 130, 246)],
                ..Default::default()
            }),
            ..Default::default()
        });
    lossless
        .doc_info_ext
        .rich_border_fills
        .push(RichBorderFill {
            id: 31,
            left: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            right: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            top: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            bottom: RichBorderEdge::solid(HwpUnit::from_px(1.0), ColorRef::BLACK),
            fill: FillBrush::Solid(SolidFill {
                background_color: Some(ColorRef::rgb(254, 249, 195)),
                pattern_color: Some(ColorRef::rgb(180, 83, 9)),
                hatch_style: Some(ModelHatchStyle::CrossDiagonal),
                alpha: 0,
            }),
            ..Default::default()
        });

    let mut cell_grad = RichTableCell::from(TableCell::simple(
        0,
        0,
        HwpUnit::from_px(180.0),
        "Gradient Cell",
    ));
    cell_grad.cell.border_fill_id = 30;
    cell_grad.cell.height = HwpUnit::from_px(50.0);

    let mut cell_hatch = RichTableCell::from(TableCell::simple(
        1,
        0,
        HwpUnit::from_px(180.0),
        "Hatch Pattern Cell",
    ));
    cell_hatch.cell.border_fill_id = 31;
    cell_hatch.cell.height = HwpUnit::from_px(50.0);

    let rich_table = RichTable {
        id: 500,
        common: CommonObjAttr::default(),
        row_count: 1,
        col_count: 2,
        cell_spacing: HwpUnit::ZERO,
        inner_margin: Margins::default(),
        outer_margin: Margins::default(),
        row_sizes: vec![2],
        border_fill_id: 30,
        break_mode: CellBreakMode::CellBreak,
        repeat_header: false,
        zones: Vec::new(),
        caption: None,
        rows: vec![vec![cell_grad, cell_hatch]],
        raw_table_attr: 0,
        raw_table_extra: Vec::new(),
    };

    let form_btn = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_px(110.0),
            height: HwpUnit::from_px(28.0),
            text_wrap: TextWrapMode::InFrontOfText,
            treat_as_char: false,
            ..Default::default()
        },
        component: ShapeComponentAttr::default(),
        geometry: DrawingGeometry::Form(FormObject {
            kind: FormControlKind::Button,
            name: "ConfirmBtn".to_string(),
            caption: "Confirm".to_string(),
            ..Default::default()
        }),
    };

    lossless.paragraph_exts.insert(
        (0, 1),
        ParagraphExt {
            rich_controls: vec![
                RichInlineControl::Bookmark(BookmarkControl {
                    name: "target_sec".to_string(),
                }),
                RichInlineControl::Ruby(RubyText {
                    main_text: "韓國".to_string(),
                    ruby_text: "한국".to_string(),
                    pos_type: RubyPosition::Top,
                    align: RubyAlign::Center,
                    sz_ratio: 50,
                    ..Default::default()
                }),
            ],
            ..Default::default()
        },
    );
    lossless.paragraph_exts.insert(
        (0, 2),
        ParagraphExt {
            rich_controls: vec![
                RichInlineControl::Hyperlink(HyperlinkControl {
                    url: "#target_sec".to_string(),
                    target_type: "BOOKMARK".to_string(),
                    text: "Internal Target".to_string(),
                }),
                RichInlineControl::Hyperlink(HyperlinkControl {
                    url: "https://example.org/hwp2x".to_string(),
                    target_type: "URL".to_string(),
                    text: "External Spec".to_string(),
                }),
                RichInlineControl::Table(Box::new(rich_table)),
                RichInlineControl::Shape(Box::new(form_btn)),
            ],
            ..Default::default()
        },
    );

    // 1. PaintDocument generation + PaintValidator (0 errors).
    let pdoc = layout_lossless_to_paint_document(&lossless, RenderProfile::Screen);
    assert!(pdoc.page_count() >= 2, "must paginate into >=2 pages");
    let val_report = PaintValidator::new().validate_document(&pdoc);
    assert!(
        val_report.is_valid(),
        "PaintValidator must report 0 errors: {:?}",
        val_report.issues
    );
    assert!(
        pdoc.pages[0]
            .links
            .iter()
            .any(|l| matches!(l.target, LinkTarget::InternalDest { .. }))
    );
    assert!(
        pdoc.pages[0]
            .links
            .iter()
            .any(|l| matches!(&l.target, LinkTarget::Uri(u) if u == "https://example.org/hwp2x"))
    );

    // 2. SVG backend output
    let svgs = render_paint_document_to_svg(&pdoc);
    assert_eq!(svgs.len(), pdoc.page_count());
    assert!(svgs[0].contains("<svg") && svgs[0].contains("</svg>"));
    assert!(
        svgs[0].contains("<linearGradient"),
        "SVG page 1 must emit <linearGradient> for GradientFill"
    );
    assert!(
        svgs[0].contains("<pattern"),
        "SVG page 1 must emit <pattern> for HatchStyle"
    );
    assert!(
        svgs[0].contains("https://example.org/hwp2x"),
        "SVG page 1 must emit external link anchor"
    );

    // 3. tiny-skia PNG backend output (decodable + non-blank rendered pixels on every page).
    let pngs = render_paint_document_to_pngs(&pdoc, 72.0).expect("PNG rasterization");
    assert_eq!(pngs.len(), pdoc.page_count());
    for (idx, png_data) in pngs.iter().enumerate() {
        let (w, h, non_white) = decode_png_non_white_pixels(png_data);
        assert!(
            w > 100 && h > 100,
            "PNG page {idx} has unexpected size {w}x{h}"
        );
        assert!(
            non_white > 100,
            "PNG page {idx} must contain visible non-blank rendered ink/fills (got {non_white} non-white px)"
        );
    }

    // 4. Deterministic PDF 1.7 output: byte-identical across repeated runs + /Outlines, /Annots, /Shading, /Pattern.
    let pdf_opts = PdfRenderOptions {
        compress_streams: false,
        title: Some("Paint IR v2 E2E".to_string()),
        ..Default::default()
    };
    let pdf_run1 = render_paint_document_to_pdf(&pdoc, &pdf_opts).expect("PDF run 1");
    let pdf_run2 = render_paint_document_to_pdf(&pdoc, &pdf_opts).expect("PDF run 2");
    assert_eq!(
        pdf_run1, pdf_run2,
        "PDF 1.7 output must be byte-for-byte deterministic across repeated runs"
    );
    let pdf_text = String::from_utf8_lossy(&pdf_run1);
    assert!(pdf_text.starts_with("%PDF-1.7"));
    assert!(pdf_text.trim_end().ends_with("%%EOF"));
    for required_obj in ["/Outlines", "/Annots", "/Shading", "/Pattern"] {
        assert!(
            pdf_text.contains(required_obj),
            "PDF 1.7 output must contain {required_obj} dictionary/resource"
        );
    }

    // 5. Fixed-layout & Semantic HTML5 export.
    let fixed_html = render_paint_document_to_fixed_html(
        &pdoc,
        &FixedHtmlOptions {
            title: Some("Fixed E2E".to_string()),
            include_toc_sidebar: true,
            include_text_overlay: true,
            ..Default::default()
        },
    );
    assert!(fixed_html.contains("<!DOCTYPE html>"));
    assert!(fixed_html.contains("@page"));
    assert!(fixed_html.contains("<svg"));
    assert!(fixed_html.contains("1. Paint IR v2 Verification"));

    let sem_html = render_document_lossless_to_semantic_html(
        &lossless,
        &SemanticHtmlOptions {
            include_toc: true,
            render_equations_svg: true,
            ..Default::default()
        },
    )
    .expect("semantic HTML5 export");
    assert!(sem_html.contains("<!DOCTYPE html>"));
    assert!(sem_html.contains("<article"));
    assert!(sem_html.contains("<h1"));
    assert!(sem_html.contains("<ruby>") && sem_html.contains("<rt>한국</rt>"));
    assert!(sem_html.contains("doc-footnote"));

    // 6. Also verify convenience `layout_document_to_paint_document` on `Document::sample_demo()`.
    let demo = Document::sample_demo();
    let demo_pdoc = layout_document_to_paint_document(&demo, RenderProfile::Print);
    let demo_val = PaintValidator::new().validate_document(&demo_pdoc);
    assert!(
        demo_val.is_valid(),
        "sample_demo PaintDocument must pass PaintValidator with 0 errors: {:?}",
        demo_val.issues
    );
    let demo_pdf_a =
        render_paint_document_to_pdf(&demo_pdoc, &PdfRenderOptions::default()).unwrap();
    let demo_pdf_b =
        render_paint_document_to_pdf(&demo_pdoc, &PdfRenderOptions::default()).unwrap();
    assert_eq!(demo_pdf_a, demo_pdf_b);
    let demo_pngs = render_paint_document_to_pngs(&demo_pdoc, 72.0).unwrap();
    let (_, _, demo_ink) = decode_png_non_white_pixels(&demo_pngs[0]);
    assert!(
        demo_ink > 100,
        "sample_demo PNG page 0 must have non-blank pixels"
    );
    let demo_sem =
        render_document_to_semantic_html(&demo, &SemanticHtmlOptions::default()).unwrap();
    assert!(demo_sem.contains("<!DOCTYPE html>"));
}

#[test]
fn e2e_blackbox_corpus_layout_validate_and_render_smoke() {
    let Some(sample_dir) = std::env::var_os("HWP2X_SAMPLES_DIR")
        .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
        .map(PathBuf::from)
        .filter(|p| p.exists())
    else {
        return;
    };

    let targets = [
        "atop-equation-01.hwp",
        "draw-group.hwp",
        "footnote-01.hwp",
        "form-01.hwp",
        "header-footer-paper-frame.hwpx",
        "inner-table-01.hwp",
        "issue5590_per_row_column_widths.hwpx",
    ];

    let mut tested = 0usize;
    for name in targets {
        let path = sample_dir.join(name);
        if !path.exists() {
            continue;
        }
        let bytes = std::fs::read(&path)
            .unwrap_or_else(|e| panic!("failed to read black-box sample {name}: {e}"));
        let lossless = if name.ends_with(".hwpx") {
            parser::hwpx::parse_hwpx_lossless(&bytes, None)
                .unwrap_or_else(|e| panic!("failed to parse HWPX lossless {name}: {e}"))
        } else {
            parser::hwp5::parse_hwp5_lossless(&bytes)
                .unwrap_or_else(|e| panic!("failed to parse HWP5 lossless {name}: {e}"))
        };
        let pdoc = layout_lossless_to_paint_document(&lossless, RenderProfile::Screen);
        assert!(pdoc.page_count() >= 1, "{name}: must produce >=1 page");

        let report = PaintValidator::new().validate_document(&pdoc);
        assert!(
            report.is_valid(),
            "{name}: PaintValidator errors: {:?}",
            report.issues
        );

        let svgs = render_paint_document_to_svg(&pdoc);
        assert_eq!(svgs.len(), pdoc.page_count());
        assert!(svgs[0].contains("<svg"));

        let pngs = render_paint_document_to_pngs(&pdoc, 72.0)
            .unwrap_or_else(|e| panic!("{name}: PNG render failed: {e}"));
        let (w, h, non_white) = decode_png_non_white_pixels(&pngs[0]);
        assert!(w > 50 && h > 50, "{name}: invalid PNG dimensions {w}x{h}");
        assert!(non_white > 10, "{name}: page 0 PNG rendered blank");

        let pdf1 = render_paint_document_to_pdf(&pdoc, &PdfRenderOptions::default())
            .unwrap_or_else(|e| panic!("{name}: PDF render failed: {e}"));
        let pdf2 = render_paint_document_to_pdf(&pdoc, &PdfRenderOptions::default()).unwrap();
        assert_eq!(pdf1, pdf2, "{name}: PDF output must be byte-deterministic");
        assert!(pdf1.starts_with(b"%PDF-1.7"));

        let fixed = render_paint_document_to_fixed_html(&pdoc, &FixedHtmlOptions::default());
        assert!(fixed.contains("<!DOCTYPE html>"));
        let sem =
            render_document_lossless_to_semantic_html(&lossless, &SemanticHtmlOptions::default())
                .unwrap();
        assert!(sem.contains("<!DOCTYPE html>"));

        tested += 1;
    }
    assert!(tested >= 1, "expected at least 1 black-box sample to run");
}

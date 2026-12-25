//! Comprehensive unit tests for Unified Incremental Fixed-Point `LayoutEngineV2` (Wave 12).

use super::*;
use crate::model::{
    ApplyPageTarget, ColDef, ColumnType, CompatibleDocument, CompatibleTargetProgram, Document,
    DocumentLossless, FieldControl, FieldKind, FootnoteObject, FootnotePlacement, HeadingKind,
    InlineControl, LayoutCompatibility, LineNumberRestart, LineNumberShape, LineSpacingKind,
    ParaShape, Paragraph, ParagraphExt, RichFieldControl, RichFieldKind, RichInlineControl, Run,
    TrackChange, TrackChangeAuthor, TrackChangeKind, TrackChangeMarker, TrackChangeMarkerKind,
    TrackChangeViewMode, VerticalTextMode,
};
use crate::paint::{LayerNode, PaintCommand, PaintPlane, PaintValidator};
use crate::units::{ColorRef, HwpUnit};

/// Helper: recursively collect all `DrawText` strings inside a `LayerNode`.
fn collect_node_texts(node: &LayerNode, out: &mut Vec<String>) {
    match node {
        LayerNode::Leaf { commands } => {
            for cmd in commands {
                if let PaintCommand::DrawText { text, .. } = cmd {
                    out.push(text.clone());
                }
            }
        }
        LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
            for c in children {
                collect_node_texts(c, out);
            }
        }
        LayerNode::Clip { child, .. }
        | LayerNode::Transform { child, .. }
        | LayerNode::Opacity { child, .. } => collect_node_texts(child, out),
    }
}

/// Helper: collect all text strings emitted across a single `PaintPage`.
fn collect_page_texts(page: &crate::paint::PaintPage) -> Vec<String> {
    let mut out = Vec::new();
    for plane in &page.tree.planes {
        for node in &plane.nodes {
            collect_node_texts(node, &mut out);
        }
    }
    out
}

/// Helper: recursively inspect all `PaintCommand`s on a `PaintPage`.
fn visit_page_commands(
    page: &crate::paint::PaintPage,
    f: &mut impl FnMut(PaintPlane, &PaintCommand),
) {
    fn walk(plane: PaintPlane, node: &LayerNode, f: &mut impl FnMut(PaintPlane, &PaintCommand)) {
        match node {
            LayerNode::Leaf { commands } => {
                for cmd in commands {
                    f(plane, cmd);
                }
            }
            LayerNode::Group { children, .. } | LayerNode::IsolationGroup { children, .. } => {
                for c in children {
                    walk(plane, c, f);
                }
            }
            LayerNode::Clip { child, .. }
            | LayerNode::Transform { child, .. }
            | LayerNode::Opacity { child, .. } => walk(plane, child, f),
        }
    }
    for plane in &page.tree.planes {
        for node in &plane.nodes {
            walk(plane.plane, node, f);
        }
    }
}

#[test]
fn compat_flags_20_byte_decoding_presets_and_size() {
    assert_eq!(std::mem::size_of::<CompatFlags>(), 20);

    let flags = CompatFlags {
        char_flags: CompatFlags::CHAR_EXTEND_LINEHEIGHT_TO_OFFSET
            | CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT
            | CompatFlags::CHAR_CONDENSED_SPACING_LEGACY,
        para_flags: CompatFlags::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE
            | CompatFlags::PARA_DO_NOT_APPLY_GRID_IN_TABLE,
        object_flags: CompatFlags::OBJ_ADJUST_BASELINE_TO_BOTTOM
            | CompatFlags::OBJ_OVERLAP_BOTH_ALLOW_OVERLAP,
        table_flags: CompatFlags::TABLE_DO_NOT_BREAK_NESTED_TABLE
            | CompatFlags::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT,
        footnote_flags: CompatFlags::FOOTNOTE_DO_NOT_SPLIT
            | CompatFlags::FOOTNOTE_PLACE_AT_BOTTOM_OF_COLUMN,
    };

    let raw = flags.to_bytes();
    assert_eq!(raw.len(), 20);
    let decoded = CompatFlags::from_bytes(&raw).expect("valid 20 bytes");
    assert_eq!(decoded, flags);
    assert!(CompatFlags::from_bytes(&raw[..19]).is_none());

    assert!(decoded.extend_lineheight_to_offset());
    assert!(decoded.adjust_lineheight_to_font());
    assert!(decoded.condensed_spacing_legacy());
    assert!(decoded.adjust_para_spacing_at_top_of_page());
    assert!(decoded.do_not_apply_grid_in(GridContainerScope::TableCell));
    assert!(!decoded.do_not_apply_grid_in(GridContainerScope::Body));
    assert!(decoded.adjust_baseline_of_object_to_bottom());
    assert!(decoded.overlap_both_allow_overlap());
    assert!(decoded.do_not_break_nested_table());
    assert!(decoded.clamp_cell_margin_to_row_height());
    assert!(decoded.do_not_split_footnote());
    assert!(decoded.place_footnote_at_bottom_of_column());

    // Target program presets + overlay resolution
    let ms_word = CompatFlags::for_target_program(CompatibleTargetProgram::MsWord);
    assert!(ms_word.do_not_adjust_word_in_justify());
    assert!(ms_word.adjust_header_footer_overlap());

    let hwp2007 = CompatFlags::for_target_program(CompatibleTargetProgram::Hwp2007);
    assert!(hwp2007.do_not_apply_strikeout_with_underline());
    assert!(hwp2007.do_not_split_footnote());

    let resolved = CompatFlags::resolve(
        Some(&CompatibleDocument {
            target_program: CompatibleTargetProgram::HwpCurrent,
            layout_compatibility: Some(LayoutCompatibility {
                char_flags: CompatFlags::CHAR_EXTEND_LINEHEIGHT_TO_OFFSET,
                para_flags: 0,
                object_flags: 0,
                table_flags: CompatFlags::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT,
                footnote_flags: 0,
            }),
            raw_data: None,
        }),
        None,
    );
    assert!(resolved.extend_lineheight_to_offset());
    assert!(resolved.clamp_cell_margin_to_row_height());
    assert!(resolved.adjust_para_spacing_at_top_of_page());
}

#[test]
fn compat_four_mode_line_height_baseline_and_line_grid_snapping() {
    let compat_default = CompatFlags::for_target_program(CompatibleTargetProgram::HwpCurrent);
    let fs = 15.0; // 15 px nominal

    // 1. Percent (160%)
    let pct_in = LineMetricsInput::from_font_size(fs, LineSpacingKind::Percent, 160);
    let pct_box = compute_line_metrics(&pct_in, compat_default);
    assert!((pct_box.ink_height_px - 15.0).abs() < 1e-6);
    assert!((pct_box.line_height_px - 24.0).abs() < 1e-6);
    assert!(!pct_box.snapped_to_grid);

    // 2. Fixed (12pt = 16px, vs tight 8pt = 10.67px < ink height 15px)
    let fixed_tight_in = LineMetricsInput::from_font_size(
        fs,
        LineSpacingKind::Fixed,
        HwpUnit::from_pt(7.5).0, // 10.0 px < 15 px ink
    );
    let fixed_clamped = compute_line_metrics(&fixed_tight_in, compat_default);
    assert!((fixed_clamped.line_height_px - 10.0).abs() < 0.05);

    let compat_prop_baseline = CompatFlags {
        char_flags: compat_default.char_flags
            | CompatFlags::CHAR_ADJUST_BASELINE_IN_FIXED_LINESPACING,
        ..compat_default
    };
    let fixed_prop = compute_line_metrics(&fixed_tight_in, compat_prop_baseline);
    assert!((fixed_prop.baseline_offset_px - (10.0 * 0.85)).abs() < 0.05);

    // 3. BetweenLines (+6pt = +8px gap)
    let between_in = LineMetricsInput::from_font_size(
        fs,
        LineSpacingKind::BetweenLines,
        HwpUnit::from_pt(6.0).0,
    );
    let between_box = compute_line_metrics(&between_in, compat_default);
    assert!((between_box.line_height_px - 23.0).abs() < 0.05);

    // 4. AtLeast (24pt = 32px > 15px ink)
    let atleast_in =
        LineMetricsInput::from_font_size(fs, LineSpacingKind::AtLeast, HwpUnit::from_pt(24.0).0);
    let atleast_box = compute_line_metrics(&atleast_in, compat_default);
    assert!((atleast_box.line_height_px - 32.0).abs() < 0.05);

    // 5. `line_grid` quantization (pitch = 20px, unsnapped = 24px -> 2 slots = 40px!)
    let mut grid_in = pct_in;
    grid_in.snap_to_grid = true;
    grid_in.line_grid_pitch_px = 20.0;
    grid_in.container_scope = GridContainerScope::Body;
    let snapped = compute_line_metrics(&grid_in, compat_default);
    assert!(snapped.snapped_to_grid);
    assert_eq!(snapped.grid_slots_used, 2);
    assert!((snapped.line_height_px - 40.0).abs() < 1e-6);
    // Baseline re-centered by +(40 - 24)/2 = +8px
    assert!((snapped.baseline_offset_px - (pct_box.baseline_offset_px + 8.0)).abs() < 1e-6);

    // 6. TableCell exemption (`do_not_apply_grid_in_table`)
    grid_in.container_scope = GridContainerScope::TableCell;
    let table_exempt = compute_line_metrics(&grid_in, compat_default);
    assert!(!table_exempt.snapped_to_grid);
    assert!((table_exempt.line_height_px - 24.0).abs() < 1e-6);

    // 7. `extend_lineheight_to_offset` and `exclude_overhang_from_lineheight`
    let mut off_in = pct_in;
    off_in.char_offset_px = 5.0;
    off_in.overhang_above_px = 4.0;
    let with_offset = compute_line_metrics(
        &off_in,
        CompatFlags {
            char_flags: CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT
                | CompatFlags::CHAR_EXTEND_LINEHEIGHT_TO_OFFSET,
            ..CompatFlags::default()
        },
    );
    // ink = 15 + 5 + 4 = 24; 160% -> 38.4 px
    assert!((with_offset.ink_height_px - 24.0).abs() < 1e-6);
    assert!((with_offset.line_height_px - 38.4).abs() < 1e-6);

    let excl_overhang = compute_line_metrics(
        &off_in,
        CompatFlags {
            char_flags: CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT
                | CompatFlags::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT,
            ..CompatFlags::default()
        },
    );
    assert!((excl_overhang.ink_height_px - 15.0).abs() < 1e-6);

    // 8. Top-of-page `space_before` collapse & table cell margin clamping
    assert_eq!(
        effective_space_before_px(12.0, true, false, compat_default),
        0.0
    );
    assert_eq!(
        effective_space_before_px(12.0, true, true, compat_default),
        12.0
    );
    let clamp_compat = CompatFlags {
        table_flags: CompatFlags::TABLE_CLAMP_CELL_MARGIN_TO_ROW_HEIGHT,
        ..CompatFlags::default()
    };
    let (mt, mb) = clamp_table_cell_margins(15.0, 15.0, 20.0, clamp_compat);
    assert!(mt + mb <= 20.0 * 0.45 + 1e-6);
}

#[test]
fn page_checkpoint_early_termination_on_20_page_document() {
    // Build a deterministic 22-page document (each page has 4 explicit paragraphs separated by page breaks
    // on every 4th paragraph so page count is >= 22 and clean page boundaries are exercised).
    let mut doc = Document::new_blank();
    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();

    let total_pages_target = 22usize;
    let paras_per_page = 4usize;
    for page_i in 0..total_pages_target {
        for sub_i in 0..paras_per_page {
            let mut p = Paragraph::from_text(format!(
                "페이지 {} 문단 {}: 증분 레이아웃 체크포인트 조기 종료 검증용 본문 텍스트입니다.",
                page_i + 1,
                sub_i + 1
            ));
            if page_i > 0 && sub_i == 0 {
                p.page_break = true;
            }
            sec.paragraphs.push(p);
        }
    }

    let mut lossless = DocumentLossless::from_document(doc);
    let mut engine = LayoutEngineV2::new();
    let opts = LayoutV2Options::default();

    let initial = engine.layout_lossless(&lossless, &opts);
    assert_eq!(initial.paint_document.pages.len(), total_pages_target);
    assert_eq!(initial.checkpoints.len(), total_pages_target);

    // Validate full 22-page Paint IR v2 document -> 0 errors!
    let report0 = PaintValidator::new().validate_document(&initial.paint_document);
    assert!(
        report0.is_valid(),
        "Initial 22-page PaintDocument validation errors: {:?}",
        report0.issues
    );

    // Edit ONE single paragraph on page 11 (index 10 -> para 41) keeping line count unchanged!
    let dirty_para = 10 * paras_per_page + 1;
    lossless.document.sections[0].paragraphs[dirty_para] = Paragraph::from_text(
        "페이지 11 문단 2: [수정됨] 증분 레이아웃 체크포인트 조기 종료 검증용 본문 텍스트입니다.",
    );

    let inc = engine.relayout_incremental(&lossless, 0, dirty_para);
    let stats = inc
        .incremental_stats
        .expect("incremental stats must be populated");

    assert_eq!(inc.paint_document.pages.len(), total_pages_target);
    assert!(
        stats.early_terminated,
        "Expected early termination on 22-page doc: {stats:?}"
    );
    assert!(
        stats.pages_relayout <= 2,
        "Expected O(1) (1..=2) pages re-laid-out, got {}: {stats:?}",
        stats.pages_relayout
    );
    assert!(
        stats.pages_reused_prefix >= 9,
        "Expected prefix reuse >= 9, got {}: {stats:?}",
        stats.pages_reused_prefix
    );
    assert!(
        stats.pages_reused_suffix >= 10,
        "Expected suffix reuse >= 10, got {}: {stats:?}",
        stats.pages_reused_suffix
    );
    assert_eq!(
        stats.pages_reused_prefix + stats.pages_relayout + stats.pages_reused_suffix,
        total_pages_target
    );

    // Verify the edited text actually appears on page 10 (0-based)!
    let p10_text = collect_page_texts(&inc.paint_document.pages[10]).join("");
    assert!(p10_text.contains("[수정됨]"));

    // Validate incremental Paint IR v2 document -> 0 errors!
    let report1 = PaintValidator::new().validate_document(&inc.paint_document);
    assert!(
        report1.is_valid(),
        "Incremental 22-page PaintDocument validation errors: {:?}",
        report1.issues
    );
}

#[test]
fn lookahead_widow_orphan_keep_lines_and_keep_with_next_chains() {
    // 1. Orphan guard: 3 lines of 20px, only 25px available -> 1 line fits -> must BreakBefore!
    let d_orphan = solve_paragraph_split(
        &[20.0, 20.0, 20.0],
        0.0,
        0.0,
        25.0,
        200.0,
        false,
        true,
        false,
    );
    assert_eq!(
        d_orphan,
        SplitDecision::BreakBefore {
            reason: BreakReason::WidowOrphanGuard,
            force_page_break: false,
        }
    );

    // 2. Widow guard (L = 4): 65px available -> 3 lines fit leaving 1 widow -> pull back to 2!
    let d_widow4 = solve_paragraph_split(
        &[20.0, 20.0, 20.0, 20.0],
        0.0,
        0.0,
        65.0,
        200.0,
        false,
        true,
        false,
    );
    assert_eq!(d_widow4, SplitDecision::SplitAfterLines(2));

    // 3. Widow guard (L = 3): 45px available -> 2 lines fit leaving 1 widow -> cannot split (2,2), atomic move!
    let d_widow3 = solve_paragraph_split(
        &[20.0, 20.0, 20.0],
        0.0,
        0.0,
        45.0,
        200.0,
        false,
        true,
        false,
    );
    assert_eq!(
        d_widow3,
        SplitDecision::BreakBefore {
            reason: BreakReason::WidowOrphanGuard,
            force_page_break: false,
        }
    );

    // 4. `keep_lines_together`: moves atomically when not at column top, relaxes at top if > full column!
    let d_klt = solve_paragraph_split(
        &[20.0, 20.0, 20.0],
        0.0,
        0.0,
        45.0,
        200.0,
        false,
        false,
        true,
    );
    assert_eq!(
        d_klt,
        SplitDecision::BreakBefore {
            reason: BreakReason::KeepLinesTogether,
            force_page_break: false,
        }
    );
    let d_klt_oversized = solve_paragraph_split(
        &[50.0, 50.0, 50.0],
        0.0,
        0.0,
        120.0,
        120.0,
        true,
        false,
        true,
    );
    assert_eq!(d_klt_oversized, SplitDecision::SplitAfterLines(2));

    // 5. `keep_with_next` chain: heading (30px) + body (2x20px, widow_orphan=true -> min 40px) = 70px.
    // With 50px remaining on page (full page 300px), heading MUST break before so it stays with body!
    let cands = vec![
        LookaheadCandidate {
            para_idx: 0,
            kind: LookaheadBlockKind::Paragraph {
                line_heights: vec![30.0],
                space_before_px: 0.0,
                space_after_px: 0.0,
            },
            widow_orphan: true,
            keep_lines_together: true,
            keep_with_next: true,
            page_break_before: false,
            column_break_before: false,
        },
        LookaheadCandidate {
            para_idx: 1,
            kind: LookaheadBlockKind::Paragraph {
                line_heights: vec![20.0, 20.0, 20.0],
                space_before_px: 0.0,
                space_after_px: 0.0,
            },
            widow_orphan: true,
            keep_lines_together: false,
            keep_with_next: false,
            page_break_before: false,
            column_break_before: false,
        },
    ];
    let (dec_chain, _) = decide_block_placement(&cands, 0, 50.0, 300.0, false, true);
    assert!(matches!(
        dec_chain,
        SplitDecision::BreakBefore {
            reason: BreakReason::KeepWithNextChain { chain_len: 2, .. },
            ..
        }
    ));

    // 6. Oversized `keep_with_next` chain (20 headings > full page) NEVER loops infinitely!
    let mut doc = Document::new_blank();
    let keep_ps = doc.doc_info.push_para_shape(ParaShape {
        keep_with_next: true,
        keep_lines_together: true,
        space_after: HwpUnit::from_pt(30.0),
        ..ParaShape::default()
    });
    doc.sections[0].paragraphs.clear();
    for i in 0..25 {
        doc.sections[0].paragraphs.push(Paragraph::styled_text(
            keep_ps,
            0,
            format!(
                "연속 유지 제목 #{i}: 페이지 높이를 초과하는 keep_with_next 체인 안정성 테스트"
            ),
        ));
    }
    let out = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
    assert!(out.paint_document.pages.len() >= 2);
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == LayoutDiagnosticCode::KeepChainRelaxed),
        "Expected KeepChainRelaxed diagnostic for oversized keep_with_next chain"
    );
    let vr = PaintValidator::new().validate_document(&out.paint_document);
    assert!(vr.is_valid(), "Validation errors: {:?}", vr.issues);
}

#[test]
fn three_pass_convergence_total_page_cross_ref_and_live_toc() {
    let mut doc = Document::new_blank();
    let h1_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        space_after: HwpUnit::from_pt(8.0),
        ..ParaShape::default()
    });
    let h2_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 1,
        space_after: HwpUnit::from_pt(6.0),
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();

    // Page 1 (index 0): Summary paragraph referencing TotalPage, Bookmark CrossRef ("chapter_two"), and TOC!
    let mut p0 = Paragraph::default();
    p0.runs.push(Run::text(0, "전체 쪽수: "));
    p0.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::PageNum,
            name: "TotalPage".to_string(),
            command: "TOTALPAGE".to_string(),
            instruction: String::new(),
            text: "1".to_string(),
        }),
    ));
    p0.runs.push(Run::text(0, " / 본론 참조쪽: "));
    p0.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Unknown("CROSSREF".to_string()),
            name: "chapter_two".to_string(),
            command: "crossref:chapter_two".to_string(),
            instruction: String::new(),
            text: "?".to_string(),
        }),
    ));
    sec.paragraphs.push(p0);

    // Page 1: Live TOC paragraph
    let mut toc_p = Paragraph::default();
    toc_p.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Unknown("TOC".to_string()),
            name: "TOC".to_string(),
            command: "TOC".to_string(),
            instruction: String::new(),
            text: String::new(),
        }),
    ));
    sec.paragraphs.push(toc_p);

    // Page 2 (index 1): Heading 1 "1. 서론"
    let mut p_intro = Paragraph::styled_text(h1_ps, 0, "1. 서론");
    p_intro.page_break = true;
    sec.paragraphs.push(p_intro);

    // Page 3 (index 2): Heading 1 "2. 본론" + Bookmark "chapter_two"
    let mut p_ch2 = Paragraph::styled_text(h1_ps, 0, "2. 본론");
    p_ch2.page_break = true;
    p_ch2.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Bookmark,
            name: "chapter_two".to_string(),
            command: String::new(),
            instruction: String::new(),
            text: String::new(),
        }),
    ));
    sec.paragraphs.push(p_ch2);

    // Page 4 (index 3): Heading 2 "2.1 부록" + RichField CrossRef check
    let mut p_app = Paragraph::styled_text(h2_ps, 0, "2.1 부록");
    p_app.page_break = true;
    sec.paragraphs.push(p_app);

    let mut lossless = DocumentLossless::from_document(doc);
    // Also test RichFieldKind::CrossRef via ParagraphExt on paragraph 0!
    let mut ext0 = ParagraphExt::default();
    ext0.rich_controls
        .push(RichInlineControl::Field(Box::new(RichFieldControl {
            kind: RichFieldKind::CrossRef,
            name: "chapter_two".to_string(),
            command: "crossref:chapter_two".to_string(),
            text: "?".to_string(),
            ..RichFieldControl::default()
        })));
    lossless.paragraph_exts.insert((0, 0), ext0);

    let mut engine = LayoutEngineV2::new();
    let out = engine.layout_lossless(&lossless, &LayoutV2Options::default());

    assert_eq!(out.paint_document.pages.len(), 4);
    assert!(out.convergence.converged);
    assert!(
        (2..=3).contains(&out.convergence.passes_executed),
        "Expected 2..=3 convergence passes, got {:?}",
        out.convergence
    );
    assert_eq!(out.cross_refs.total_pages, 4);
    assert_eq!(out.cross_refs.resolve_bookmark_page("chapter_two"), Some(3));

    assert_eq!(out.toc_entries.len(), 3);
    assert_eq!(out.toc_entries[0].title, "1. 서론");
    assert_eq!(out.toc_entries[0].page_number, 2);
    assert_eq!(out.toc_entries[1].title, "2. 본론");
    assert_eq!(out.toc_entries[1].page_number, 3);
    assert_eq!(out.toc_entries[2].title, "2.1 부록");
    assert_eq!(out.toc_entries[2].page_number, 4);

    // Verify page 1 painted commands carry resolved TotalPage "4", CrossRef "3", and live TOC entries!
    let page0_text = collect_page_texts(&out.paint_document.pages[0]).join("");
    assert!(
        page0_text.contains('4'),
        "Page 0 missing resolved TotalPage '4': {page0_text}"
    );
    assert!(
        page0_text.contains('3'),
        "Page 0 missing resolved CrossRef '3': {page0_text}"
    );
    assert!(
        page0_text.contains("2. 본론") && page0_text.contains("2.1 부록"),
        "Page 0 missing live TOC headings: {page0_text}"
    );

    // Hierarchical bookmark outline validated with 0 errors!
    assert_eq!(out.paint_document.bookmarks.len(), 2);
    assert_eq!(out.paint_document.bookmarks[1].children.len(), 1);
    let vr = PaintValidator::new().validate_document(&out.paint_document);
    assert!(vr.is_valid(), "Validation errors: {:?}", vr.issues);
}

#[test]
fn tategaki_vertical_section_rtl_columns_tate_chu_yoko_and_footnotes() {
    let mut doc = Document::new_blank();
    let sec = &mut doc.sections[0];
    sec.vertical_mode = VerticalTextMode::VerticalRotateLatin;
    sec.paragraphs.clear();

    let mut p1 = Paragraph::from_text(
        "대한민국 헌법 제25조: 모든 국민은 HWP2026 세로쓰기 문서에서 12월 25일 우측에서 좌측으로 진행하는 열을 정확히 조판한다.",
    );
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("세로쓰기 각주 본문입니다.")],
        })),
    ));
    sec.paragraphs.push(p1);
    sec.paragraphs.push(Paragraph::from_text(
        "두 번째 세로 문단은 첫 번째 문단보다 왼쪽 열에 배치되어야 한다.",
    ));

    let mut lossless = DocumentLossless::from_document(doc);
    if let Some(sdef) = lossless.section_defs.get_mut(&0) {
        sdef.text_direction = VerticalTextMode::VerticalRotateLatin;
        sdef.line_number_shape = Some(LineNumberShape {
            restart_type: LineNumberRestart::RestartPage,
            count_by: 1,
            distance: HwpUnit::from_mm(4.0),
            start_number: 1,
        });
    }

    let mut engine = LayoutEngineV2::new();
    let out = engine.layout_lossless(&lossless, &LayoutV2Options::default());

    assert!(!out.paint_document.pages.is_empty());
    assert!(out.page_geometries[0].is_vertical);
    assert!(
        out.page_geometries[0].footnote_area_height_px > 0.0,
        "Expected vertical footnote reservation at column bottom"
    );

    let mut has_rotated_latin = false;
    let mut has_tate_chu_yoko = false;
    let mut body_xs: Vec<f64> = Vec::new();
    visit_page_commands(&out.paint_document.pages[0], &mut |plane, cmd| {
        if plane == PaintPlane::FlowContent
            && let PaintCommand::DrawText {
                text,
                x,
                decorations,
                ..
            } = cmd
        {
            if let Some(ref rot) = decorations.rotated
                && (text.contains("HWP") || (rot.angle_deg - 90.0).abs() < 1e-3)
            {
                has_rotated_latin = true;
            }
            if text == "25" || text == "12" {
                has_tate_chu_yoko = true;
            }
            body_xs.push(*x);
        }
    });

    assert!(
        has_rotated_latin,
        "Expected 90° CW rotated Latin run in VerticalRotateLatin"
    );
    assert!(
        has_tate_chu_yoko,
        "Expected upright tate-chu-yoko 2-digit cluster"
    );
    // Verify RTL column progression: initial X > later X!
    let first_x = body_xs.first().copied().unwrap_or(0.0);
    let min_x = body_xs.iter().copied().fold(f64::INFINITY, f64::min);
    assert!(
        first_x > min_x + 5.0,
        "Expected right-to-left column progression (first_x={first_x}, min_x={min_x})"
    );

    let vr = PaintValidator::new().validate_document(&out.paint_document);
    assert!(
        vr.is_valid(),
        "Vertical PaintDocument validation errors: {:?}",
        vr.issues
    );
}

#[test]
fn track_change_view_mode_pre_shaping_filtering_and_markup() {
    let mut doc = Document::new_blank();
    let base_prefix = "기본 본문 ";
    let deleted_segment = "삭제된 아주 긴 문장입니다 삭제된 아주 긴 문장입니다 삭제된 아주 긴 문장입니다 삭제된 아주 긴 문장입니다 삭제된 아주 긴 문장입니다 ";
    let inserted_segment = "삽입된 신규 내용";
    let full_text = format!("{base_prefix}{deleted_segment}{inserted_segment}");

    let p0_len = base_prefix.chars().count() as u32;
    let del_end = p0_len + deleted_segment.chars().count() as u32;
    let ins_end = del_end + inserted_segment.chars().count() as u32;

    doc.sections[0].paragraphs = vec![Paragraph::from_text(full_text)];

    let mut lossless = DocumentLossless::from_document(doc);
    lossless
        .doc_info_ext
        .track_change_authors
        .push(TrackChangeAuthor {
            id: 1,
            name: "홍길동".to_string(),
            mark: true,
            color: Some(ColorRef::rgb(200, 30, 50)),
            raw_data: None,
        });
    lossless.doc_info_ext.track_changes.push(TrackChange {
        id: 10,
        kind: TrackChangeKind::Delete,
        author_id: 1,
        ..TrackChange::default()
    });
    lossless.doc_info_ext.track_changes.push(TrackChange {
        id: 11,
        kind: TrackChangeKind::Insert,
        author_id: 1,
        ..TrackChange::default()
    });
    lossless.paragraph_exts.insert(
        (0, 0),
        ParagraphExt {
            track_change_markers: vec![
                TrackChangeMarker {
                    pos: p0_len,
                    tc_id: 10,
                    kind: TrackChangeMarkerKind::DeleteBegin,
                    para_end: false,
                },
                TrackChangeMarker {
                    pos: del_end,
                    tc_id: 10,
                    kind: TrackChangeMarkerKind::DeleteEnd,
                    para_end: false,
                },
                TrackChangeMarker {
                    pos: del_end,
                    tc_id: 11,
                    kind: TrackChangeMarkerKind::InsertBegin,
                    para_end: false,
                },
                TrackChangeMarker {
                    pos: ins_end,
                    tc_id: 11,
                    kind: TrackChangeMarkerKind::InsertEnd,
                    para_end: false,
                },
            ],
            ..ParagraphExt::default()
        },
    );

    let mut engine = LayoutEngineV2::new();

    // 1. Final mode: strips deleted runs BEFORE line breaking -> shorter height & no deleted text!
    let out_final = engine.layout_lossless(
        &lossless,
        &LayoutV2Options {
            track_change_view: Some(TrackChangeViewMode::Final),
            ..LayoutV2Options::default()
        },
    );
    let text_final = collect_page_texts(&out_final.paint_document.pages[0]).join("");
    assert!(text_final.contains("삽입된 신규 내용"));
    assert!(!text_final.contains("삭제된 아주 긴"));

    // 2. Original mode: strips inserted runs BEFORE line breaking -> contains deleted text, no inserted!
    let out_orig = engine.layout_lossless(
        &lossless,
        &LayoutV2Options {
            track_change_view: Some(TrackChangeViewMode::Original),
            ..LayoutV2Options::default()
        },
    );
    let text_orig = collect_page_texts(&out_orig.paint_document.pages[0]).join("");
    assert!(text_orig.contains("삭제된 아주 긴"));
    assert!(!text_orig.contains("삽입된 신규 내용"));

    // 3. Markup mode: retains both AND height strictly exceeds Final (proving pre-shaping line width change!)
    let out_markup = engine.layout_lossless(
        &lossless,
        &LayoutV2Options {
            track_change_view: Some(TrackChangeViewMode::Markup),
            ..LayoutV2Options::default()
        },
    );
    let text_markup = collect_page_texts(&out_markup.paint_document.pages[0]).join("");
    assert!(text_markup.contains("삭제된 아주 긴"));
    assert!(text_markup.contains("삽입된 신규 내용"));
    assert!(
        out_markup.page_geometries[0].used_height_px > out_final.page_geometries[0].used_height_px,
        "Markup height ({}) must exceed Final height ({}) because Final strips deleted runs pre-shaping",
        out_markup.page_geometries[0].used_height_px,
        out_final.page_geometries[0].used_height_px
    );

    // Check revision bar emitted in `PageForeground` under Markup!
    let mut has_change_bar = false;
    visit_page_commands(&out_markup.paint_document.pages[0], &mut |plane, cmd| {
        if plane == PaintPlane::PageForeground
            && matches!(
                cmd,
                PaintCommand::FillRect { .. } | PaintCommand::StrokeLine { .. }
            )
        {
            has_change_bar = true;
        }
    });
    assert!(
        has_change_bar,
        "Expected 2px margin revision bar in Markup mode"
    );

    for (label, out) in [
        ("Final", &out_final),
        ("Original", &out_orig),
        ("Markup", &out_markup),
    ] {
        let vr = PaintValidator::new().validate_document(&out.paint_document);
        assert!(vr.is_valid(), "{label} validation errors: {:?}", vr.issues);
    }
}

#[test]
fn multi_column_merged_footnote_rollback_and_sample_demo_validation() {
    // 1. Multi-column `MergedColumn` footnote rollback test
    let mut doc = Document::new_blank();
    let fixed_ps = ParaShape {
        line_spacing_kind: LineSpacingKind::Fixed,
        line_spacing_value: HwpUnit::from_pt(30.0).0, // 40px per line -> ~22 lines fill col 0
        ..ParaShape::default()
    };
    let fixed_ps_id = doc.doc_info.push_para_shape(fixed_ps);

    let sec = &mut doc.sections[0];
    sec.paragraphs.clear();
    // Column 0 fits ~22 single-line 40px paragraphs (0..22); paragraph 25 lands cleanly in column 1!
    for i in 0..32 {
        let mut p = Paragraph::styled_text(fixed_ps_id, 0, format!("단 #{i}"));
        if i == 25 {
            p.runs.push(Run::control(
                0,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number: 1,
                    is_endnote: false,
                    paragraphs: vec![
                        Paragraph::from_text("병합 각주 첫째 줄: 2단 하단에 걸쳐 배치됩니다."),
                        Paragraph::from_text(
                            "병합 각주 둘째 줄: 앞선 단과 겹치지 않도록 롤백 수렴합니다.",
                        ),
                        Paragraph::from_text("병합 각주 셋째 줄: 여유 공간을 확보합니다."),
                        Paragraph::from_text(
                            "병합 각주 넷째 줄: 충분한 높이를 확보해 롤백을 검증합니다.",
                        ),
                    ],
                })),
            ));
        }
        sec.paragraphs.push(p);
    }

    let mut lossless = DocumentLossless::from_document(doc);
    if let Some(sdef) = lossless.section_defs.get_mut(&0) {
        sdef.col_def = ColDef {
            count: 2,
            column_type: ColumnType::Newspaper,
            ..ColDef::default()
        };
        sdef.footnote_shape.placement = FootnotePlacement::MergedColumn;
    }

    let mut engine = LayoutEngineV2::new();
    let out = engine.layout_lossless(&lossless, &LayoutV2Options::default());
    assert!(!out.paint_document.pages.is_empty());
    assert_eq!(out.page_geometries[0].column_count, 2);
    assert!(
        out.diagnostics
            .iter()
            .any(|d| d.code == LayoutDiagnosticCode::MergedColumnRollback),
        "Expected MergedColumnRollback when column 1 introduces a shared footnote encroaching on column 0"
    );
    let vr_mc = PaintValidator::new().validate_document(&out.paint_document);
    assert!(
        vr_mc.is_valid(),
        "MergedColumn validation errors: {:?}",
        vr_mc.issues
    );

    // 1b. BalancedNewspaper 2-column section validation
    let mut bal_lossless = lossless.clone();
    if let Some(sdef) = bal_lossless.section_defs.get_mut(&0) {
        sdef.col_def.column_type = ColumnType::BalancedNewspaper;
    }
    let bal_out = engine.layout_lossless(&bal_lossless, &LayoutV2Options::default());
    assert!(!bal_out.paint_document.pages.is_empty());
    assert_eq!(bal_out.page_geometries[0].column_count, 2);
    let vr_bal = PaintValidator::new().validate_document(&bal_out.paint_document);
    assert!(
        vr_bal.is_valid(),
        "BalancedNewspaper validation errors: {:?}",
        vr_bal.issues
    );

    // 2. Full `Document::sample_demo()` (headers, footers, fields, table, equation) -> 0 PaintValidator errors!
    let demo = Document::sample_demo();
    let demo_out = LayoutEngineV2::layout_document(&demo, &LayoutV2Options::default());
    assert!(!demo_out.paint_document.pages.is_empty());
    let vr_demo = PaintValidator::new().validate_document(&demo_out.paint_document);
    assert!(
        vr_demo.is_valid(),
        "sample_demo PaintValidator errors: {:?}",
        vr_demo.issues
    );

    // 3. Even/Odd master page & header/footer coverage
    let mut multi_sec = Document::sample_demo();
    multi_sec.sections[0]
        .headers
        .push(crate::model::HeaderFooter {
            is_footer: false,
            target: ApplyPageTarget::Odd,
            paragraphs: vec![Paragraph::from_text("홀수쪽 머리말")],
        });
    let ms_out = LayoutEngineV2::layout_document(&multi_sec, &LayoutV2Options::default());
    let vr_ms = PaintValidator::new().validate_document(&ms_out.paint_document);
    assert!(
        vr_ms.is_valid(),
        "Header/footer validation errors: {:?}",
        vr_ms.issues
    );
}

use super::*;
use crate::model::{
    ApplyPageTarget, AutoNum, AutoNumKind, BinDataItem, BorderFill, BorderLineStyle, ColDef,
    ColumnDef, ColumnDirection, ColumnType, Document, DocumentLossless, EndnotePlacement,
    EndnoteShape, FieldControl, FieldKind, FillBrush, FootnoteObject, FootnoteShape, GradientFill,
    GradientKind, HiddenComment, InlineControl, LineNumberRestart, LineNumberShape, LineSeg,
    MasterPageTarget, MemoEntry, MemoShape, NewNum, NoteNumberingRule, NumberFormat,
    PageBorderBasis, PageBorderFill, PageDef, PageFillArea, PageHidingFlags, PageNumPos,
    PageNumPosition, Paragraph, ParagraphExt, RichBorderEdge, RichBorderFill, RichHeaderFooter,
    RichInlineControl, RichMasterPage, Run, SectionDef, SeparatorLength, ShapeKind, ShapeObject,
    Table, TableCell, TablePageBreak, TableRow, TextWrapMode, TrackChange, TrackChangeAuthor,
    TrackChangeConfig, TrackChangeKind, TrackChangeMarker, TrackChangeMarkerKind,
    TrackChangeViewMode, WatermarkSpec,
};
use crate::paint::{PaintCommand, PaintOp, PaintPlane, PaintValidator};
use crate::renderer::layout::RenderProfile;
use crate::units::{ColorRef, HwpUnit, Margins, RectPx};

// ── Preserved Legacy Parity Tests ────────────────────────────────────────────

#[test]
fn shape_reserved_top_and_bottom_and_square_avoidance_in_pagination() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    // Paragraph 0: floating Square shape occupying left 120px x 60px
    let shape_para = Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Shape(Box::new(ShapeObject {
                kind: ShapeKind::Rectangle,
                width: HwpUnit::from_px(120.0),
                height: HwpUnit::from_px(60.0),
                x_offset: HwpUnit::ZERO,
                y_offset: HwpUnit::ZERO,
                fill_color: Some(ColorRef::rgb(230, 240, 250)),
                stroke_color: ColorRef::BLACK,
                stroke_width: HwpUnit::from_px(1.0),
                wrap_mode: TextWrapMode::Square,
                treat_as_char: false,
                points: Vec::new(),
                paragraphs: Vec::new(),
            })),
        )],
        ..Paragraph::default()
    };
    doc.sections[0].paragraphs.push(shape_para);
    doc.sections[0].paragraphs.push(Paragraph::from_text(
        "Text flowing beside floating square shape.",
    ));

    let pages = paginate_document(&doc);
    assert_eq!(pages.len(), 1);
    let content_x0 = doc.sections[0].page_def.margins.left.to_px();
    let text_x = pages[0]
        .paint_ops
        .iter()
        .find_map(|(_, op)| match op {
            PaintOp::TextRun { x, text, .. } if text.contains("Text") => Some(*x),
            _ => None,
        })
        .expect("body text run");
    assert!(
        text_x >= content_x0 + 120.0,
        "Text beside Square shape must start after shape width ({}), got {text_x}",
        content_x0 + 120.0
    );
}

#[test]
fn body_wide_top_and_bottom_reserves_across_multi_column_page() {
    let mut doc = Document::new_blank();
    doc.sections[0].column_def = ColumnDef {
        count: 2,
        ..ColumnDef::default()
    };
    doc.sections[0].paragraphs.clear();

    let content_w = doc.sections[0].page_def.content_width().to_px();
    doc.sections[0].paragraphs.push(Paragraph {
        runs: vec![Run::control(
            0,
            InlineControl::Shape(Box::new(ShapeObject {
                kind: ShapeKind::Rectangle,
                width: HwpUnit::from_px(content_w - 4.0),
                height: HwpUnit::from_px(80.0),
                x_offset: HwpUnit::ZERO,
                y_offset: HwpUnit::ZERO,
                fill_color: Some(ColorRef::rgb(245, 245, 245)),
                stroke_color: ColorRef::BLACK,
                stroke_width: HwpUnit::from_px(1.0),
                wrap_mode: TextWrapMode::TopAndBottom,
                treat_as_char: false,
                points: Vec::new(),
                paragraphs: Vec::new(),
            })),
        )],
        ..Paragraph::default()
    });
    let mut col2_para = Paragraph::from_text("COL2-TEXT");
    col2_para.column_break = true;
    doc.sections[0].paragraphs.push(col2_para);

    let pages = paginate_document(&doc);
    let content_y0 = doc.sections[0].page_def.content_top().to_px();
    let col2_y = pages[0]
        .paint_ops
        .iter()
        .find_map(|(_, op)| match op {
            PaintOp::TextRun { y, text, .. } if text.contains("COL2-TEXT") => Some(*y),
            _ => None,
        })
        .expect("COL2-TEXT");
    assert!(
        col2_y >= content_y0 + 80.0,
        "Column 2 text must start below body-wide TopAndBottom zone ({}), got {col2_y}",
        content_y0 + 80.0
    );
}

#[test]
fn line_seg_vpos_reset_triggers_page_break() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    let mut p0 = Paragraph::from_text("First page via LINE_SEG");
    p0.line_segs.push(LineSeg {
        vpos: HwpUnit::from_px(200.0),
        line_height: HwpUnit::from_px(18.0),
        ..LineSeg::default()
    });
    let mut p1 = Paragraph::from_text("Second page via vpos reset");
    p1.line_segs.push(LineSeg {
        vpos: HwpUnit::from_px(0.0),
        line_height: HwpUnit::from_px(18.0),
        ..LineSeg::default()
    });
    doc.sections[0].paragraphs.push(p0);
    doc.sections[0].paragraphs.push(p1);

    let pages = paginate_document(&doc);
    assert_eq!(pages.len(), 2, "LINE_SEG vpos reset must start a new page");
}

#[test]
fn row_span_straddle_and_row_break_paginate_across_pages() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();
    let merge_color = ColorRef::rgb(225, 242, 255);
    doc.doc_info
        .border_fills
        .push(BorderFill::solid_box(12, Some(merge_color)));

    let w = doc.sections[0].page_def.content_width();
    let mut tbl = Table::new_grid(7, 0, 2, w);
    tbl.row_count = 10;
    tbl.repeat_header = false;
    tbl.page_break = TablePageBreak::Cell;
    for r in 0..10u16 {
        let mut c0 = TableCell::simple(0, r, HwpUnit::new(w.raw() / 2), format!("R{r}C0"));
        let mut c1 = TableCell::simple(1, r, HwpUnit::new(w.raw() / 2), format!("R{r}C1"));
        c0.height = HwpUnit::from_px(140.0);
        c1.height = HwpUnit::from_px(140.0);
        c0.is_header = false;
        c1.is_header = false;
        if r == 2 {
            c0.row_span = 6;
            c0.border_fill_id = 12;
        }
        tbl.rows.push(TableRow {
            cells: vec![c0, c1],
        });
    }
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    let pages = paginate_document(&doc);
    assert!(
        pages.len() >= 2,
        "10 x 140px table must paginate across >= 2 pages"
    );
    let has_p2_continuation_fill = pages[1]
        .paint_ops
        .iter()
        .any(|(_, op)| matches!(op, PaintOp::FillRect { color, .. } if *color == merge_color));
    assert!(
        has_p2_continuation_fill,
        "Page 2 must draw the straddling row_span continuation cell background"
    );
}

// ── Wave 7B Multi-Column Tests (`columns.rs`) ────────────────────────────────

#[test]
fn balanced_newspaper_binary_search_evens_out_columns_and_bounds_separators() {
    let col_def = ColDef {
        column_type: ColumnType::BalancedNewspaper,
        count: 3,
        same_width: true,
        gap: HwpUnit::from_px(20.0),
        separator_line: RichBorderEdge {
            style: BorderLineStyle::DoubleSlim,
            width: HwpUnit::from_px(1.5),
            color: ColorRef::rgb(80, 90, 110),
        },
        ..ColDef::default()
    };
    let geom = ColumnGeometry::from_col_def(&col_def, 50.0, 640.0, 0);
    assert_eq!(geom.count(), 3);
    assert_eq!(geom.separator_xs.len(), 2);

    // 9 uniform 20px items -> total 180px -> balanced across 3 cols must be exactly 60px each!
    let items: Vec<ColumnBandItem> = (0..9).map(|i| ColumnBandItem::new(i, 20.0)).collect();
    let res = layout_balanced_newspaper_columns(&geom, &items, 100.0, 800.0);
    assert!(res.overflow_start_index.is_none());
    assert_eq!(res.placements.len(), 9);
    for col in 0..3 {
        let col_count = res.placements.iter().filter(|p| p.col_index == col).count();
        assert_eq!(col_count, 3, "Each balanced column should hold 3 items");
        assert!((res.column_bottoms[col] - 160.0).abs() < 0.5);
    }
    assert!((res.band_bottom_y - 160.0).abs() < 0.5);

    // Styled separator rules span ONLY `[100.0, 160.0]` (band height, not full 800.0 page height!)
    // and DoubleSlim emits 2 parallel strokes per inter-column gap (4 strokes total).
    let sep_cmds = emit_column_separators(
        &geom,
        &col_def.separator_line,
        res.band_top_y,
        res.band_bottom_y,
    );
    assert_eq!(sep_cmds.len(), 4);
    for cmd in &sep_cmds {
        if let PaintCommand::StrokeLine { y1, y2, .. } = cmd {
            assert!((*y1 - 100.0).abs() < 1e-3);
            assert!((*y2 - 160.0).abs() < 1e-3);
        } else {
            panic!("Expected StrokeLine for DoubleSlim separator");
        }
    }
}

#[test]
fn parallel_columns_synchronize_row_bands_and_unequal_32768_weights_work() {
    // 2 columns using HWP 5.0 32768 proportional weights: ~2/3 left, gap, ~1/3 right
    let col_def = ColDef {
        column_type: ColumnType::Parallel,
        count: 2,
        direction: ColumnDirection::Mirror,
        same_width: false,
        proportional_weights: Some(vec![(20_000, 2_768), (10_000, 0)]),
        ..ColDef::default()
    };
    // Odd page (idx 0 = page 1): LTR -> col 0 is wider left column
    let geom_odd = ColumnGeometry::from_col_def(&col_def, 0.0, 600.0, 0);
    assert!(geom_odd.col(0).width_px > geom_odd.col(1).width_px * 1.8);
    assert!(geom_odd.col(0).x_px < geom_odd.col(1).x_px);

    // Even page (idx 1 = page 2): Mirror -> RTL -> col 0 is rightmost column!
    let geom_even = ColumnGeometry::from_col_def(&col_def, 0.0, 600.0, 1);
    assert!(geom_even.col(0).x_px > geom_even.col(1).x_px);

    // Row 0: col 0 has 60px item, col 1 has 30px item -> Row 1 starts synchronized at y = 100 + 60 = 160!
    let items = vec![
        ColumnBandItem::new(0, 60.0),
        ColumnBandItem::new(1, 30.0).with_column_break(true),
        ColumnBandItem::new(2, 25.0).with_column_break(true),
        ColumnBandItem::new(3, 40.0).with_column_break(true),
    ];
    let res = layout_parallel_columns(&geom_odd, &items, 100.0, 600.0);
    assert_eq!(res.placements.len(), 4);
    assert_eq!(res.placements[0].col_index, 0);
    assert!((res.placements[0].y_px - 100.0).abs() < 1e-3);
    assert_eq!(res.placements[1].col_index, 1);
    assert!((res.placements[1].y_px - 100.0).abs() < 1e-3);
    // Second parallel row starts at max(100+60, 100+30) = 160 for both col 0 and col 1!
    assert_eq!(res.placements[2].col_index, 0);
    assert!((res.placements[2].y_px - 160.0).abs() < 1e-3);
    assert_eq!(res.placements[3].col_index, 1);
    assert!((res.placements[3].y_px - 160.0).abs() < 1e-3);
    assert!((res.band_bottom_y - 200.0).abs() < 1e-3);
}

// ── Wave 7B Footnotes & Endnotes Tests (`notes.rs`) ──────────────────────────

#[test]
fn footnote_budget_convergence_pushes_referencing_line_and_splits_long_footnote() {
    let shape = FootnoteShape {
        number_format: NumberFormat::CircledDigit,
        prefix_char: '\0',
        suffix_char: '\0',
        separator_length: SeparatorLength::OneThirdColumn,
        separator_margin_top: HwpUnit::from_px(6.0),
        separator_margin_bottom: HwpUnit::from_px(4.0),
        note_spacing: HwpUnit::from_px(4.0),
        ..FootnoteShape::default()
    };

    let make_note = |num: u32, line_count: usize| MeasuredNote {
        number: num,
        marker: shape.format_marker(num),
        is_endnote: false,
        source_col: 0,
        lines: (0..line_count)
            .map(|li| {
                MeasuredNoteLine::simple_text(
                    format!("Footnote {num} line {li}"),
                    "serif",
                    10.0,
                    crate::paint::PaintColor::BLACK,
                    200.0,
                    20.0,
                )
            })
            .collect(),
    };

    // Case 1: Page height = 120px.
    // Line 0 (40px, no note), Line 1 (40px, no note), Line 2 (30px, references a 40px footnote!).
    // Total body = 110px fits alone, but adding Line 2's footnote (~51px) pushes Line 2 past budget!
    // Convergence MUST push Line 2 AND its footnote together onto the next page (admitting only 2 lines).
    let body = vec![
        BodyLineNoteRef {
            line_index: 0,
            height_px: 40.0,
            footnotes: vec![],
        },
        BodyLineNoteRef {
            line_index: 1,
            height_px: 40.0,
            footnotes: vec![],
        },
        BodyLineNoteRef {
            line_index: 2,
            height_px: 30.0,
            footnotes: vec![make_note(1, 2)],
        },
    ];
    let conv = converge_page_footnotes(&body, 120.0, &shape, None);
    assert_eq!(conv.admitted_body_lines, 2);
    assert!(conv.placed_notes.is_empty());
    assert!(conv.carryover_to_next_page.is_none());
    assert!(conv.iterations >= 2);

    // Case 2: Long footnote continuation split on an empty page (anti-oscillation!):
    // Line 0 (25px) references a 10-line (200px) footnote on a 120px page!
    // Line 0 stays on Page 1, head lines fit on Page 1, tail lines carry over to Page 2 with continuation flag!
    let long_body = vec![BodyLineNoteRef {
        line_index: 0,
        height_px: 25.0,
        footnotes: vec![make_note(1, 10)],
    }];
    let conv1 = converge_page_footnotes(&long_body, 120.0, &shape, None);
    assert_eq!(conv1.admitted_body_lines, 1);
    assert_eq!(conv1.placed_notes.len(), 1);
    let head_count = conv1.placed_notes[0].lines.len();
    assert!((1..10).contains(&head_count));
    let co = conv1
        .carryover_to_next_page
        .expect("long footnote must produce continuation carryover");
    assert_eq!(head_count + co.remaining_lines.len(), 10);

    // Page 2 drains carryover and flags `starts_with_continuation = true`!
    let conv2 = converge_page_footnotes(&[], 200.0, &shape, Some(co));
    assert!(conv2.starts_with_continuation);
    assert_eq!(conv2.placed_notes.len(), 1);
    assert!(conv2.carryover_to_next_page.is_none());
}

#[test]
fn note_counter_restart_rules_and_endnote_collector_work() {
    let mut counters = NoteCounterState::new(1, 1);
    let mut fn_shape = FootnoteShape {
        number_format: NumberFormat::CircledDigit,
        prefix_char: '\0',
        suffix_char: '\0',
        numbering: NoteNumberingRule::RestartPage,
        ..FootnoteShape::default()
    };
    let en_shape = EndnoteShape {
        number_format: NumberFormat::LowerRoman,
        prefix_char: '[',
        suffix_char: ']',
        numbering: NoteNumberingRule::RestartSection,
        placement: EndnotePlacement::EndOfSection,
        ..EndnoteShape::default()
    };

    counters.on_new_section(&fn_shape, &en_shape);
    assert_eq!(counters.next_footnote(&fn_shape), (1, "①".to_string()));
    assert_eq!(counters.next_footnote(&fn_shape), (2, "②".to_string()));
    counters.on_new_page(&fn_shape);
    assert_eq!(counters.next_footnote(&fn_shape), (1, "①".to_string()));

    fn_shape.numbering = NoteNumberingRule::Continue;
    counters.on_new_page(&fn_shape);
    assert_eq!(counters.next_footnote(&fn_shape), (2, "②".to_string()));

    assert_eq!(counters.next_endnote(&en_shape), (1, "[i]".to_string()));
    assert_eq!(counters.next_endnote(&en_shape), (2, "[ii]".to_string()));
    counters.on_new_section(&fn_shape, &en_shape);
    assert_eq!(counters.next_endnote(&en_shape), (1, "[i]".to_string()));

    // Endnote collector + pagination
    let mut collector = EndnoteCollector::new();
    collector.push(MeasuredNote {
        number: 1,
        marker: "[i]".to_string(),
        is_endnote: true,
        source_col: 0,
        lines: vec![MeasuredNoteLine::simple_text(
            "[i] Endnote body",
            "serif",
            10.0,
            crate::paint::PaintColor::BLACK,
            300.0,
            16.0,
        )],
    });
    assert!(collector.should_flush_at_section_end(&en_shape));
    let drained = collector.drain_all();
    let blocks = emit_endnotes_paginated(&drained, &en_shape, 40.0, 400.0, 100.0, 60.0, 700.0);
    assert_eq!(blocks.len(), 1);
}

// ── Wave 7B Page Furniture Tests (`furniture.rs`) ────────────────────────────

#[test]
fn even_odd_headers_page_hiding_and_master_page_layering() {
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

    let no_hide = PageHidingFlags::default();
    // Page 0 (page 1 = Odd) -> ODD-HDR overrides BOTH-HDR
    let h0 = select_header_for_page(&headers, 0, no_hide).unwrap();
    assert_eq!(h0.paragraphs[0].plain_text(), "ODD-HDR");
    // Page 1 (page 2 = Even) -> EVEN-HDR overrides BOTH-HDR
    let h1 = select_header_for_page(&headers, 1, no_hide).unwrap();
    assert_eq!(h1.paragraphs[0].plain_text(), "EVEN-HDR");
    // Page hiding suppresses header completely
    let hide_hdr = PageHidingFlags {
        hide_header: true,
        ..Default::default()
    };
    assert!(select_header_for_page(&headers, 0, hide_hdr).is_none());

    // Master pages: BehindText -> MasterBackground, master_front -> PageForeground
    let mp_bg = RichMasterPage {
        apply_to: MasterPageTarget::Both,
        master_front: false,
        overlap: true,
        paragraphs: vec![Paragraph::from_text("BG-MASTER")],
        ..Default::default()
    };
    let mp_fg = RichMasterPage {
        apply_to: MasterPageTarget::LastPage,
        master_front: true,
        overlap: true,
        paragraphs: vec![Paragraph::from_text("FRONT-MASTER")],
        ..Default::default()
    };
    assert_eq!(
        master_page_paint_plane(&mp_bg),
        PaintPlane::MasterBackground
    );
    assert_eq!(master_page_paint_plane(&mp_fg), PaintPlane::PageForeground);

    let masters = vec![mp_bg, mp_fg];
    assert_eq!(
        select_master_pages_for_page(&masters, 0, 2, no_hide).len(),
        1
    );
    assert_eq!(
        select_master_pages_for_page(&masters, 1, 2, no_hide).len(),
        2
    );
    assert!(
        select_master_pages_for_page(
            &masters,
            1,
            2,
            PageHidingFlags {
                hide_master_page: true,
                ..Default::default()
            }
        )
        .is_empty()
    );
}

#[test]
fn page_border_fill_watermark_line_numbers_and_page_num_pos() {
    let mut doc = Document::new_blank();
    let mut lossless = DocumentLossless::from_document(doc.clone());

    // Add a rich border fill with gradient + DoubleSlim borders
    let rbf = RichBorderFill {
        id: 5,
        left: RichBorderEdge {
            style: BorderLineStyle::DoubleSlim,
            width: HwpUnit::from_px(2.0),
            color: ColorRef::rgb(30, 64, 175),
        },
        right: RichBorderEdge {
            style: BorderLineStyle::DoubleSlim,
            width: HwpUnit::from_px(2.0),
            color: ColorRef::rgb(30, 64, 175),
        },
        top: RichBorderEdge {
            style: BorderLineStyle::Wave,
            width: HwpUnit::from_px(1.5),
            color: ColorRef::rgb(30, 64, 175),
        },
        bottom: RichBorderEdge {
            style: BorderLineStyle::Wave,
            width: HwpUnit::from_px(1.5),
            color: ColorRef::rgb(30, 64, 175),
        },
        fill: FillBrush::Gradient(GradientFill {
            kind: GradientKind::Linear,
            angle_deg: 90,
            colors: vec![ColorRef::rgb(250, 252, 255), ColorRef::rgb(230, 240, 255)],
            ..GradientFill::default()
        }),
        ..RichBorderFill::default()
    };
    lossless.doc_info_ext.rich_border_fills.push(rbf);

    let mut sec_def = SectionDef::default();
    sec_def.page_border_fills[0] = PageBorderFill {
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

    let mut arena = crate::paint::ResourceArena::new();
    let pbf_node = emit_page_border_fill(
        &sec_def,
        0,
        PageHidingFlags::default(),
        &doc.doc_info,
        Some(&lossless.doc_info_ext),
        &mut arena,
    )
    .expect("PageBorderFill must emit LayerNode");
    assert!(
        arena.stats().gradient_count >= 1,
        "Gradient must register in ResourceArena"
    );

    // Suppressing border and fill yields None
    assert!(
        emit_page_border_fill(
            &sec_def,
            0,
            PageHidingFlags {
                hide_border: true,
                hide_fill: true,
                ..Default::default()
            },
            &doc.doc_info,
            Some(&lossless.doc_info_ext),
            &mut arena,
        )
        .is_none()
    );
    let _ = pbf_node;

    // Text watermark (behind text) + Image watermark (foreground)
    let text_wm = WatermarkSpec::Text {
        text: "CONFIDENTIAL".to_string(),
        font_name: "Noto Sans KR".to_string(),
        font_size: HwpUnit::from_pt(48.0),
        color: ColorRef::rgb(180, 30, 30),
        alpha: 64,
        rotation_deg: -45.0,
        behind_text: true,
    };
    let (wm_plane, wm_node) =
        emit_watermark(&text_wm, &PageDef::default(), &doc.doc_info, &mut arena)
            .expect("text watermark");
    assert_eq!(wm_plane, PaintPlane::MasterBackground);
    match wm_node {
        crate::paint::LayerNode::Group {
            transform, opacity, ..
        } => {
            assert!(transform.is_some());
            assert!(opacity < 0.5);
        }
        _ => panic!("watermark must be wrapped in Group with rotation & opacity"),
    }

    // Image watermark registers in ResourceArena
    doc.doc_info.bin_data.push(BinDataItem {
        id: 7,
        name: "wm.png".to_string(),
        ext: "png".to_string(),
        data: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0],
    });
    let img_wm = WatermarkSpec::Image {
        bin_data_id: 7,
        mode: crate::model::ImageFillMode::Zoom,
        brightness: 70,
        contrast: -50,
        alpha: 80,
        behind_text: false,
    };
    let (img_plane, _) = emit_watermark(&img_wm, &PageDef::default(), &doc.doc_info, &mut arena)
        .expect("image watermark");
    assert_eq!(img_plane, PaintPlane::PageForeground);
    assert_eq!(arena.stats().image_count, 1);

    // Line numbering with count_by = 2 & RestartPage
    let mut ln_state = LineNumberState::new();
    let ln_shape = Some(LineNumberShape {
        restart_type: LineNumberRestart::RestartPage,
        count_by: 2,
        distance: HwpUnit::from_mm(5.0),
        start_number: 1,
    });
    ln_state.on_new_section(ln_shape);
    assert_eq!(ln_state.next_line(ln_shape), None); // 1
    assert_eq!(ln_state.next_line(ln_shape), Some(2)); // 2
    assert_eq!(ln_state.next_line(ln_shape), None); // 3
    assert_eq!(ln_state.next_line(ln_shape), Some(4)); // 4
    ln_state.on_new_page(ln_shape);
    assert_eq!(ln_state.next_line(ln_shape), None); // restarts at 1
    assert_eq!(ln_state.next_line(ln_shape), Some(2)); // 2

    // AutoNum / NewNum / PageNumPos facing-page OutsideBottom mirror
    let mut counters = AutoNumCounters::default();
    counters.apply_new_num(&NewNum {
        kind: AutoNumKind::Page,
        number: 5,
    });
    let an = AutoNum {
        kind: AutoNumKind::Page,
        format: NumberFormat::UpperRoman,
        prefix: "p.".to_string(),
        ..Default::default()
    };
    assert_eq!(counters.format_current(&an), "p.V");

    let pnp = PageNumPos {
        format: NumberFormat::Digit,
        position: PageNumPosition::OutsideBottom,
        dash: true,
        ..Default::default()
    };
    let odd_cmd = emit_page_num_pos(&pnp, 1, 0, &PageDef::default(), PageHidingFlags::default())
        .expect("odd page num");
    let even_cmd = emit_page_num_pos(&pnp, 2, 1, &PageDef::default(), PageHidingFlags::default())
        .expect("even page num");
    match (odd_cmd, even_cmd) {
        (
            PaintCommand::DrawText {
                x: ox, text: ot, ..
            },
            PaintCommand::DrawText {
                x: ex, text: et, ..
            },
        ) => {
            assert_eq!(ot, "- 1 -");
            assert_eq!(et, "- 2 -");
            assert!(
                ox > ex,
                "OutsideBottom must mirror right on odd page, left on even page"
            );
        }
        _ => panic!("expected DrawText for PageNumPos"),
    }
    assert!(
        emit_page_num_pos(
            &pnp,
            1,
            0,
            &PageDef::default(),
            PageHidingFlags {
                hide_page_num: true,
                ..Default::default()
            }
        )
        .is_none()
    );
}

// ── Wave 7B Track Changes, Memos & Comments Tests (`track_changes.rs`) ───────

#[test]
fn track_change_view_modes_memos_and_print_suppression() {
    let text = "Hello old new world";
    // "old " = 6..10 deleted (tc_id 1), "new " = 10..14 inserted (tc_id 2)
    let markers = vec![
        TrackChangeMarker {
            pos: 6,
            tc_id: 1,
            kind: TrackChangeMarkerKind::DeleteBegin,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 10,
            tc_id: 1,
            kind: TrackChangeMarkerKind::DeleteEnd,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 10,
            tc_id: 2,
            kind: TrackChangeMarkerKind::InsertBegin,
            para_end: false,
        },
        TrackChangeMarker {
            pos: 14,
            tc_id: 2,
            kind: TrackChangeMarkerKind::InsertEnd,
            para_end: false,
        },
    ];
    let tcs = vec![
        TrackChange {
            id: 1,
            kind: TrackChangeKind::Delete,
            author_id: 10,
            ..Default::default()
        },
        TrackChange {
            id: 2,
            kind: TrackChangeKind::Insert,
            author_id: 20,
            ..Default::default()
        },
    ];
    let authors = vec![
        TrackChangeAuthor {
            id: 10,
            name: "Alice".to_string(),
            color: Some(ColorRef::rgb(220, 20, 40)),
            ..Default::default()
        },
        TrackChangeAuthor {
            id: 20,
            name: "Bob".to_string(),
            color: Some(ColorRef::rgb(20, 80, 210)),
            ..Default::default()
        },
    ];

    // Final mode: keeps inserted ("new "), suppresses deleted ("old ")
    let (final_segs, _, _) =
        resolve_track_change_segments(text, &markers, &tcs, &authors, TrackChangeViewMode::Final);
    let final_str: String = final_segs.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(final_str, "Hello new world");

    // Original mode: keeps deleted ("old "), suppresses inserted ("new ")
    let (orig_segs, _, _) = resolve_track_change_segments(
        text,
        &markers,
        &tcs,
        &authors,
        TrackChangeViewMode::Original,
    );
    let orig_str: String = orig_segs.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(orig_str, "Hello old world");

    // Markup (AllMarkup) mode: keeps both with distinct author colors + underline / strikethrough!
    let (markup_segs, has_chg, bar_col) =
        resolve_track_change_segments(text, &markers, &tcs, &authors, TRACK_CHANGE_ALL_MARKUP);
    assert!(has_chg);
    assert!(bar_col.is_some());
    assert!(markup_segs.iter().any(|s| matches!(
        s.kind,
        TrackedSegmentKind::Deleted { color, .. } if color == crate::paint::PaintColor::rgb(220, 20, 40)
    )));
    assert!(markup_segs.iter().any(|s| matches!(
        s.kind,
        TrackedSegmentKind::Inserted { color, .. } if color == crate::paint::PaintColor::rgb(20, 80, 210)
    )));
    let cmds = emit_tracked_line_commands(
        &markup_segs,
        40.0,
        100.0,
        "serif",
        12.0,
        crate::paint::PaintColor::BLACK,
        |s| s.len() as f64 * 7.0,
    );
    // Must emit underline + strikethrough StrokeLines + DrawText runs
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. } if decorations.underline.is_some()
    )));
    assert!(cmds.iter().any(|c| matches!(
        c,
        PaintCommand::DrawText { decorations, .. } if decorations.strikeout.is_some()
    )));

    // Margin memo balloons: stacked without overlap in Screen mode, suppressed in Print mode!
    let m1 = MemoEntry {
        number: 1,
        author: "Reviewer".to_string(),
        timestamp: "2026-12-21".to_string(),
        paragraphs: vec![Paragraph::from_text("First comment")],
        ..Default::default()
    };
    let m2 = MemoEntry {
        number: 2,
        author: "Reviewer".to_string(),
        paragraphs: vec![Paragraph::from_text("Second comment")],
        ..Default::default()
    };
    let inputs = vec![
        MemoCalloutInput {
            memo: &m1,
            anchor_rect: RectPx {
                x: 100.0,
                y: 120.0,
                width: 60.0,
                height: 16.0,
            },
        },
        MemoCalloutInput {
            memo: &m2,
            anchor_rect: RectPx {
                x: 100.0,
                y: 125.0,
                width: 60.0,
                height: 16.0,
            },
        },
    ];
    let (cards_screen, node_screen) = layout_and_emit_memo_balloons(
        &inputs,
        794.0,
        620.0,
        80.0,
        None,
        RenderProfile::Screen,
        false,
    );
    assert_eq!(cards_screen.len(), 2);
    assert!(node_screen.is_some());
    assert!(
        cards_screen[1].card_rect.y
            >= cards_screen[0].card_rect.y + cards_screen[0].card_rect.height + 5.0,
        "Overlapping memo cards must stack vertically without colliding"
    );
    let (cards_print, node_print) = layout_and_emit_memo_balloons(
        &inputs,
        794.0,
        620.0,
        80.0,
        None,
        RenderProfile::Print,
        false,
    );
    assert!(cards_print.is_empty());
    assert!(node_print.is_none());

    // Hidden comments & ClickHere suppression in Print vs Screen
    let hc = HiddenComment {
        paragraphs: vec![Paragraph::from_text("secret editor note")],
        raw_data: None,
    };
    assert!(emit_hidden_comment_indicator(&hc, 40.0, 80.0, RenderProfile::Screen).is_some());
    assert!(emit_hidden_comment_indicator(&hc, 40.0, 80.0, RenderProfile::Print).is_none());

    let guide = FieldControl {
        kind: FieldKind::ClickHere,
        name: "title".to_string(),
        command: "Enter title;".to_string(),
        instruction: "Enter title".to_string(),
        text: "Enter title".to_string(),
    };
    assert!(!should_suppress_clickhere_field(
        &guide,
        RenderProfile::Screen
    ));
    assert!(should_suppress_clickhere_field(
        &guide,
        RenderProfile::Print
    ));
}

#[test]
fn lossless_end_to_end_pagination_validates_all_four_planes_and_metadata() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    // Heading 0 -> BookmarkNode
    let h1_ps = doc.doc_info.push_para_shape(crate::model::ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        ..Default::default()
    });
    doc.sections[0]
        .paragraphs
        .push(Paragraph::styled_text(h1_ps, 0, "Chapter 1: Overview"));

    // Body paragraph with footnote, hyperlink, and memo
    let mut p1 = Paragraph::from_text("See section reference ");
    p1.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("Footnote explanation text")],
        })),
    ));
    p1.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: String::new(),
            command: "https://example.org/docs".to_string(),
            instruction: String::new(),
            text: "Example Docs".to_string(),
        }),
    ));
    doc.sections[0].paragraphs.push(p1);

    let mut lossless = DocumentLossless::from_document(doc);
    lossless.doc_info_ext.memo_shapes.push(MemoShape::default());
    lossless.doc_info_ext.track_change_config = Some(TrackChangeConfig {
        view_mode: TrackChangeViewMode::Markup,
        ..Default::default()
    });
    let sec_def = lossless.section_defs.get_mut(&0).unwrap();
    sec_def.watermark = Some(WatermarkSpec::Text {
        text: "DRAFT".to_string(),
        font_name: "Noto Sans KR".to_string(),
        font_size: HwpUnit::from_pt(40.0),
        color: ColorRef::rgb(200, 200, 200),
        alpha: 70,
        rotation_deg: -45.0,
        behind_text: true,
    });
    sec_def.master_pages.push(RichMasterPage {
        apply_to: MasterPageTarget::Both,
        master_front: true,
        paragraphs: vec![Paragraph::from_text("STAMP-FRONT")],
        ..Default::default()
    });
    sec_def.line_number_shape = Some(LineNumberShape {
        restart_type: LineNumberRestart::Continuous,
        count_by: 1,
        distance: HwpUnit::from_mm(4.0),
        start_number: 1,
    });
    lossless.paragraph_exts.insert(
        (0, 1),
        ParagraphExt {
            rich_controls: vec![
                RichInlineControl::Memo(Box::new(MemoEntry {
                    number: 1,
                    author: "QA".to_string(),
                    paragraphs: vec![Paragraph::from_text("Check citation")],
                    ..Default::default()
                })),
                RichInlineControl::HiddenComment(Box::new(HiddenComment {
                    paragraphs: vec![Paragraph::from_text("Internal note")],
                    raw_data: None,
                })),
            ],
            ..Default::default()
        },
    );

    let pdoc = paginate_lossless_to_paint_document(&lossless, RenderProfile::Screen);
    let report = PaintValidator::new().validate_document(&pdoc);
    assert!(
        report.is_valid(),
        "PaintDocument must pass PaintValidator with 0 errors: {:?}",
        report.issues
    );
    assert_eq!(pdoc.pages.len(), 1);
    assert!(
        !pdoc.bookmarks.is_empty(),
        "Outline heading must populate bookmarks"
    );
    assert_eq!(pdoc.bookmarks[0].title, "Chapter 1: Overview");
    assert!(
        !pdoc.text_sources.is_empty(),
        "TextSourceTable must be populated"
    );
    assert_eq!(
        pdoc.pages[0].links.len(),
        1,
        "Hyperlink must emit LinkAnnotation"
    );
    assert!(
        !pdoc.pages[0]
            .tree
            .plane(PaintPlane::MasterBackground)
            .unwrap()
            .nodes
            .is_empty()
    );
    assert!(
        !pdoc.pages[0]
            .tree
            .plane(PaintPlane::FlowContent)
            .unwrap()
            .nodes
            .is_empty()
    );
    assert!(
        !pdoc.pages[0]
            .tree
            .plane(PaintPlane::PageForeground)
            .unwrap()
            .nodes
            .is_empty()
    );
}

#[test]
fn overflow_break_absorbs_catchup_vpos_reset_without_double_page_break() {
    let mut doc = Document::new_blank();
    doc.sections[0].paragraphs.clear();

    // Fill page 1 with enough paragraphs that the last paragraph before the original
    // page boundary overflows onto page 2 (mimicking slight font/line-height growth).
    let content_h = doc.sections[0].page_def.content_height().to_px();
    let per_para = 24.0;
    let count_to_overflow = (content_h / per_para).ceil() as usize + 1;

    for i in 0..count_to_overflow {
        let mut p = Paragraph::from_text(format!("Original page 1 paragraph {i}"));
        p.line_segs.push(LineSeg {
            vpos: HwpUnit::from_px((i as f64) * 18.0),
            line_height: HwpUnit::from_px(18.0),
            line_spacing: HwpUnit::from_px(6.0),
            ..LineSeg::default()
        });
        doc.sections[0].paragraphs.push(p);
    }

    // Next paragraph starts original page 2 with vpos=0. Because the previous paragraph
    // ALREADY overflowed onto page 2, this catch-up vpos reset must NOT create page 3!
    let mut p_next = Paragraph::from_text("Original page 2 first paragraph");
    p_next.line_segs.push(LineSeg {
        vpos: HwpUnit::from_px(0.0),
        line_height: HwpUnit::from_px(18.0),
        line_spacing: HwpUnit::from_px(6.0),
        ..LineSeg::default()
    });
    doc.sections[0].paragraphs.push(p_next);

    let pages = paginate_document(&doc);
    assert_eq!(
        pages.len(),
        2,
        "catch-up LINE_SEG vpos reset right after an overflow break must not create a 3rd spillover page"
    );

    // Explicit manual page_break must still always break even on an overflow-started page.
    let mut p_manual = Paragraph::from_text("Explicit manual break");
    p_manual.page_break = true;
    doc.sections[0].paragraphs.push(p_manual);
    let pages_manual = paginate_document(&doc);
    assert_eq!(
        pages_manual.len(),
        3,
        "explicit para.page_break must still create a new page"
    );
}

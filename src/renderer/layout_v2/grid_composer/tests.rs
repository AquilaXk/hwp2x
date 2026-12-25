//! Comprehensive unit test suite for `renderer::layout_v2::grid_composer` (Wave 17).

use super::*;
use crate::model::{PageBinding, PageDef, PageHidingFlags};
use crate::paint::{
    LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane, RenderProfile, TextDecorations,
};
use crate::units::{HwpUnit, Margins, RectPx};

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn fill_cmd(x: f64, y: f64, w: f64, h: f64, color: PaintColor) -> PaintCommand {
    PaintCommand::FillRect {
        rect: RectPx {
            x,
            y,
            width: w,
            height: h,
        },
        brush: PaintBrush::Solid(color),
    }
}

fn text_cmd(x: f64, y: f64, text: &str) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.to_string(),
        font_family: "sans-serif".to_string(),
        font_resource_id: None,
        font_size_px: 12.0,
        bold: false,
        italic: false,
        color: PaintColor::BLACK,
        width_px: 100.0,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

// ============================================================================
// 1. Linked Text Frame Threading Tests (`frames.rs`)
// ============================================================================

#[test]
fn frames_overflow_chain_abc_across_arbitrary_pages_with_insets() {
    // Frame A (page 0) -> Frame B (page 3) -> Frame C (page 1): non-sequential magazine jump!
    let frame_a = LinkedFrameSpec::new(
        FrameId::new(10),
        0,
        RectPx {
            x: 20.0,
            y: 30.0,
            width: 220.0,
            height: 120.0,
        },
    )
    .with_insets(FrameInsets::uniform(10.0)) // usable height = 100.0, width = 200.0
    .linked_to(FrameId::new(20));

    let frame_b = LinkedFrameSpec::new(
        FrameId::new(20),
        3,
        RectPx {
            x: 50.0,
            y: 60.0,
            width: 240.0,
            height: 90.0,
        },
    )
    .with_insets(FrameInsets::new(15.0, 15.0, 5.0, 5.0)) // usable height = 80.0
    .linked_to(FrameId::new(30));

    let frame_c = LinkedFrameSpec::new(
        FrameId::new(30),
        1,
        RectPx {
            x: 100.0,
            y: 40.0,
            width: 200.0,
            height: 120.0,
        },
    )
    .with_insets(FrameInsets::uniform(10.0)); // usable height = 100.0

    // 13 lines x 20px = 260px total; capacity = 100 + 80 + 100 = 280px (fits cleanly across A->B->C).
    let blocks = vec![
        ThreadedBlock::from_line_heights(1, &[20.0; 5]), // 100px -> fills Frame A
        ThreadedBlock::from_line_heights(2, &[20.0; 4]), // 80px -> fills Frame B
        ThreadedBlock::from_line_heights(3, &[20.0; 4]), // 80px -> lands in Frame C
    ];

    let result = compose_thread(&[frame_c, frame_a, frame_b], FrameId::new(10), &blocks);
    assert!(!result.cycle_detected);
    assert!(!result.has_overflow());
    assert_eq!(
        result.thread_order,
        vec![FrameId::new(10), FrameId::new(20), FrameId::new(30)]
    );
    assert_eq!(result.frames.len(), 3);
    assert_eq!(result.total_lines_placed, 13);
    assert_eq!(result.total_lines_overset, 0);

    // Verify arbitrary page indices and inset-shifted coordinates.
    assert_eq!(result.frames[0].page_index, 0);
    assert!(approx_eq(result.frames[0].blocks[0].rect.x, 30.0, 1e-6));
    assert!(approx_eq(result.frames[0].blocks[0].rect.y, 40.0, 1e-6));
    assert!(approx_eq(
        result.frames[0].blocks[0].rect.width,
        200.0,
        1e-6
    ));

    assert_eq!(result.frames[1].page_index, 3);
    assert_eq!(result.frames[1].blocks[0].block_id, 2);
    assert!(approx_eq(result.frames[1].blocks[0].rect.x, 65.0, 1e-6));
    assert!(approx_eq(result.frames[1].blocks[0].rect.y, 65.0, 1e-6));

    assert_eq!(result.frames[2].page_index, 1);
    assert_eq!(result.frames[2].blocks[0].block_id, 3);
    assert!(approx_eq(result.frames[2].used_height_px, 80.0, 1e-6));
    assert!(approx_eq(result.frames[2].remaining_height_px, 20.0, 1e-6));
}

#[test]
fn frames_mid_paragraph_split_with_orphan_widow_constraints() {
    // Frame A has 65px usable height; a 5-line paragraph (20px/line = 100px) with min_orphan=2, min_widow=2
    // fits 3 lines (60px) in Frame A and 2 lines (40px) in Frame B!
    let fa = LinkedFrameSpec::new(
        FrameId::new(1),
        0,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 150.0,
            height: 65.0,
        },
    )
    .linked_to(FrameId::new(2));
    let fb = LinkedFrameSpec::new(
        FrameId::new(2),
        0,
        RectPx {
            x: 170.0,
            y: 0.0,
            width: 150.0,
            height: 100.0,
        },
    );

    let mut para = ThreadedBlock::from_line_heights(42, &[20.0; 5]);
    para.min_orphan_lines = 2;
    para.min_widow_lines = 2;

    let res = compose_thread(&[fa, fb], FrameId::new(1), &[para]);
    assert!(!res.has_overflow());
    assert_eq!(res.frames[0].blocks.len(), 1);
    assert_eq!(res.frames[0].blocks[0].line_range, (0, 3));
    assert!(!res.frames[0].blocks[0].is_continuation);
    assert!(res.frames[0].blocks[0].continues_to_next);

    assert_eq!(res.frames[1].blocks.len(), 1);
    assert_eq!(res.frames[1].blocks[0].line_range, (3, 5));
    assert!(res.frames[1].blocks[0].is_continuation);
    assert!(!res.frames[1].blocks[0].continues_to_next);
}

#[test]
fn frames_vertical_alignment_top_middle_bottom_justified() {
    let bounds = RectPx {
        x: 10.0,
        y: 20.0,
        width: 200.0,
        height: 100.0,
    };
    let blocks = vec![
        ThreadedBlock::solid(1, 20.0),
        ThreadedBlock::solid(2, 20.0),
        ThreadedBlock::solid(3, 20.0),
    ]; // 60px used, 40px slack.

    let top = compose_sequential_frames(
        &[LinkedFrameSpec::new(FrameId::new(1), 0, bounds)
            .with_vertical_align(FrameVerticalAlign::Top)],
        &blocks,
    );
    assert!(approx_eq(top.frames[0].blocks[0].rect.y, 20.0, 1e-6));
    assert!(approx_eq(top.frames[0].blocks[2].rect.y, 60.0, 1e-6));

    let middle = compose_sequential_frames(
        &[LinkedFrameSpec::new(FrameId::new(2), 0, bounds)
            .with_vertical_align(FrameVerticalAlign::Middle)],
        &blocks,
    );
    assert!(approx_eq(middle.frames[0].blocks[0].rect.y, 40.0, 1e-6));
    assert!(approx_eq(middle.frames[0].blocks[2].rect.y, 80.0, 1e-6));

    let bottom = compose_sequential_frames(
        &[LinkedFrameSpec::new(FrameId::new(3), 0, bounds)
            .with_vertical_align(FrameVerticalAlign::Bottom)],
        &blocks,
    );
    assert!(approx_eq(bottom.frames[0].blocks[0].rect.y, 60.0, 1e-6));
    assert!(approx_eq(bottom.frames[0].blocks[2].rect.y, 100.0, 1e-6));

    let justified = compose_sequential_frames(
        &[LinkedFrameSpec::new(FrameId::new(4), 0, bounds)
            .with_vertical_align(FrameVerticalAlign::Justified)],
        &blocks,
    );
    // Block 0 pinned at top (20.0), block 1 centered (60.0), block 2 flush at bottom (100.0 -> bottom 120.0).
    assert!(approx_eq(justified.frames[0].blocks[0].rect.y, 20.0, 1e-6));
    assert!(approx_eq(justified.frames[0].blocks[1].rect.y, 60.0, 1e-6));
    assert!(approx_eq(justified.frames[0].blocks[2].rect.y, 100.0, 1e-6));
}

#[test]
fn frames_overset_warning_marker_and_editor_only_overlay_nodes() {
    let fa = LinkedFrameSpec::new(
        FrameId::new(1),
        0,
        RectPx {
            x: 10.0,
            y: 10.0,
            width: 120.0,
            height: 40.0,
        },
    )
    .linked_to(FrameId::new(2));
    let fb = LinkedFrameSpec::new(
        FrameId::new(2),
        0,
        RectPx {
            x: 150.0,
            y: 10.0,
            width: 120.0,
            height: 40.0,
        },
    );

    // 6 lines x 20px = 120px, but total thread capacity is only 80px -> 2 lines overset!
    let blocks = vec![ThreadedBlock::from_line_heights(99, &[20.0; 6])];
    let res = compose_thread(&[fa, fb], FrameId::new(1), &blocks);

    assert!(res.has_overflow());
    assert_eq!(res.total_lines_placed, 4);
    assert_eq!(res.total_lines_overset, 2);
    assert!(res.frames[1].is_overset);
    assert_eq!(res.overflow_warnings.len(), 1);
    assert_eq!(
        res.overflow_warnings[0].kind,
        OverflowMarkerKind::OversetText
    );
    assert_eq!(res.overflow_warnings[0].hidden_line_count, 2);
    assert_eq!(res.overflow_warnings[0].hidden_block_count, 1);

    // Verify thread port markers exist on A (out-port) and B (in-port + overset).
    assert!(
        res.frames[0]
            .markers
            .iter()
            .any(|m| m.kind == OverflowMarkerKind::ThreadOutPort)
    );
    assert!(
        res.frames[1]
            .markers
            .iter()
            .any(|m| m.kind == OverflowMarkerKind::ThreadInPort)
    );

    // Overlay nodes must be marked editor_only so Print profile strips them completely.
    let overlay_nodes = res.emit_overlay_nodes(0);
    assert_eq!(overlay_nodes.len(), 2);
    assert!(overlay_nodes.iter().all(LayerNode::is_editor_only));

    let mut print_cmds = Vec::new();
    for node in &overlay_nodes {
        node.flatten_into(RenderProfile::Print, &mut print_cmds);
    }
    assert!(print_cmds.is_empty());

    let mut screen_cmds = Vec::new();
    for node in &overlay_nodes {
        node.flatten_into(RenderProfile::Screen, &mut screen_cmds);
    }
    assert!(!screen_cmds.is_empty());
}

#[test]
fn frames_cycle_detection_and_keep_together_force_break() {
    // Cyclic links A -> B -> A must terminate cleanly without infinite loop.
    let fa = LinkedFrameSpec::new(
        FrameId::new(1),
        0,
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 60.0,
        },
    )
    .linked_to(FrameId::new(2));
    let fb = LinkedFrameSpec::new(
        FrameId::new(2),
        0,
        RectPx {
            x: 120.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        },
    )
    .linked_to(FrameId::new(1));

    let mut b1 = ThreadedBlock::solid(1, 20.0);
    b1.space_after_px = 5.0;
    let mut b2 = ThreadedBlock::from_line_heights(2, &[20.0, 20.0, 20.0]); // 60px, keep_together
    b2.keep_together = true;
    let mut b3 = ThreadedBlock::solid(3, 15.0);
    b3.force_frame_break_before = true;

    let res = compose_thread(&[fa, fb], FrameId::new(1), &[b1, b2, b3]);
    assert!(res.cycle_detected);
    assert_eq!(res.thread_order, vec![FrameId::new(1), FrameId::new(2)]);
    // Block 1 in Frame A; Block 2 (60px keep_together) jumped intact to Frame B; Block 3 forced break -> overset.
    assert_eq!(res.frames[0].blocks.len(), 1);
    assert_eq!(res.frames[0].blocks[0].block_id, 1);
    assert_eq!(res.frames[1].blocks.len(), 1);
    assert_eq!(res.frames[1].blocks[0].block_id, 2);
    assert_eq!(res.frames[1].blocks[0].line_range, (0, 3));
    assert_eq!(res.overset_blocks.len(), 1);
    assert_eq!(res.overset_blocks[0].block_id, 3);
}

// ============================================================================
// 2. Advanced Newspaper Columns & Dual-Rail Margin Notes (`columns_adv.rs`)
// ============================================================================

#[test]
fn columns_spanning_all_headline_slices_three_column_balanced_sub_bands() {
    let config = NewspaperGridConfig {
        area: RectPx {
            x: 30.0,
            y: 40.0,
            width: 632.0, // 3 cols * 200px + 2 gaps * 16px = 632px
            height: 800.0,
        },
        column_count: 3,
        column_gap_px: 16.0,
        balance_sub_bands: true,
        sub_band_gap_px: 10.0,
        separator_rule: true,
        ..NewspaperGridConfig::default()
    };

    // Upper 3-col story (6 equal 40px items -> 2 per column = 80px each),
    // then full-width headline (50px),
    // then lower 3-col story (9 equal 30px items -> 3 per column = 90px each).
    let mut items = Vec::new();
    for i in 0..6 {
        items.push(ColumnFlowItem::body(100 + i, 40.0));
    }
    items.push(ColumnFlowItem::spanning_headline(
        500,
        50.0,
        ColumnSpan::All,
    ));
    for i in 0..9 {
        items.push(ColumnFlowItem::body(200 + i, 30.0));
    }

    let page = compose_newspaper_columns(&items, &config);
    assert!(page.overflow_item_indices.is_empty());
    assert_eq!(page.bands.len(), 3);

    // Band 0: balanced upper 3-column sub-band (80px per column, 0 imbalance).
    let upper = &page.bands[0];
    assert!(matches!(
        upper.kind,
        ColumnBandKind::MultiColumn {
            column_count: 3,
            balanced: true,
            ..
        }
    ));
    assert_eq!(upper.column_heights_px, vec![80.0, 80.0, 80.0]);
    assert_eq!(upper.separator_rules.len(), 2);
    assert!(approx_eq(upper.separator_rules[0].y1, 40.0, 1e-6));
    assert!(approx_eq(upper.separator_rules[0].y2, 120.0, 1e-6));

    // Band 1: full-width spanning headline across all 3 columns (width == 632px), no vertical rules!
    let headline = &page.bands[1];
    assert_eq!(
        headline.kind,
        ColumnBandKind::Spanning {
            span_count: 3,
            start_column: 0,
        }
    );
    assert!(headline.separator_rules.is_empty());
    assert!(approx_eq(headline.items[0].rect.x, 30.0, 1e-6));
    assert!(approx_eq(headline.items[0].rect.width, 632.0, 1e-6));
    assert!(approx_eq(headline.items[0].rect.y, 130.0, 1e-6)); // 40 + 80 + 10 gap

    // Band 2: balanced lower 3-column sub-band (90px per column) starting below headline!
    let lower = &page.bands[2];
    assert_eq!(lower.column_heights_px, vec![90.0, 90.0, 90.0]);
    assert!(approx_eq(lower.bounds.y, 190.0, 1e-6)); // 130 + 50 + 10 gap
    assert_eq!(lower.separator_rules.len(), 2);
    assert!(approx_eq(lower.separator_rules[0].y1, 190.0, 1e-6));
    assert!(approx_eq(lower.separator_rules[0].y2, 280.0, 1e-6));
}

#[test]
fn columns_partial_span_count_two_in_four_column_slice_and_companion_modes() {
    let base_cfg = NewspaperGridConfig {
        area: RectPx {
            x: 0.0,
            y: 0.0,
            width: 430.0, // 4 cols * 100px + 3 gaps * 10px = 430px
            height: 600.0,
        },
        column_count: 4,
        column_gap_px: 10.0,
        sub_band_gap_px: 10.0,
        balance_sub_bands: true,
        partial_span_mode: PartialSpanMode::SliceBand,
        ..NewspaperGridConfig::default()
    };

    let items = vec![
        ColumnFlowItem::spanning_headline_at(1, 40.0, ColumnSpan::Count(2), 1),
        ColumnFlowItem::body(2, 50.0),
        ColumnFlowItem::body(3, 50.0),
        ColumnFlowItem::body(4, 50.0),
        ColumnFlowItem::body(5, 50.0),
    ];

    // SliceBand mode: headline spans columns 1..=2 (x = 110, w = 210), all 4 body columns start at y = 50.
    let sliced = compose_newspaper_columns(&items, &base_cfg);
    assert_eq!(sliced.bands.len(), 2);
    assert_eq!(sliced.bands[0].items[0].span_count, 2);
    assert!(approx_eq(sliced.bands[0].items[0].rect.x, 110.0, 1e-6));
    assert!(approx_eq(sliced.bands[0].items[0].rect.width, 210.0, 1e-6));
    for placed in &sliced.bands[1].items {
        assert!(approx_eq(placed.rect.y, 50.0, 1e-6));
    }

    // CompanionFlow mode: columns 0 and 3 start alongside headline top (y = 0),
    // while spanned columns 1 and 2 start below headline (y = 50)!
    let companion_cfg = NewspaperGridConfig {
        partial_span_mode: PartialSpanMode::CompanionFlow,
        ..base_cfg
    };
    let companion = compose_newspaper_columns(&items, &companion_cfg);
    let col0_y = companion.bands[1]
        .items
        .iter()
        .find(|p| p.column_index == 0)
        .expect("col 0 item")
        .rect
        .y;
    let col1_y = companion.bands[1]
        .items
        .iter()
        .find(|p| p.column_index == 1)
        .expect("col 1 item")
        .rect
        .y;
    let col3_y = companion.bands[1]
        .items
        .iter()
        .find(|p| p.column_index == 3)
        .expect("col 3 item")
        .rect
        .y;
    assert!(approx_eq(col0_y, 0.0, 1e-6));
    assert!(approx_eq(col1_y, 50.0, 1e-6));
    assert!(approx_eq(col3_y, 0.0, 1e-6));
}

#[test]
fn columns_split_column_callout_balanced_and_pinned_sides() {
    let config = NewspaperGridConfig {
        area: RectPx {
            x: 20.0,
            y: 20.0,
            width: 416.0, // 2 cols * 200px + 16px gap
            height: 500.0,
        },
        column_count: 2,
        column_gap_px: 16.0,
        ..NewspaperGridConfig::default()
    };

    let spec_bal = SplitColumnSpec {
        sub_columns: 2,
        sub_gap_px: 10.0,
        inset_px: 5.0,
        side: SplitCalloutSide::Balanced,
    };
    let sub_items = vec![
        SplitSubItem::new(1, 30.0),
        SplitSubItem::new(2, 30.0),
        SplitSubItem::new(3, 30.0),
        SplitSubItem::new(4, 30.0),
    ];

    let callout = ColumnFlowItem::split_callout(77, spec_bal, sub_items);
    // Balanced 4x30px across 2 sub-columns => 60px + 2*5px inset = 70px!
    assert!(approx_eq(callout.effective_height_px(), 70.0, 1e-6));

    let page = compose_newspaper_columns(&[callout, ColumnFlowItem::body(78, 70.0)], &config);
    let placed_callout = page.bands[0]
        .items
        .iter()
        .find(|it| it.item_id == 77)
        .expect("callout placed");
    assert_eq!(placed_callout.split_placements.len(), 4);

    // Sub-column 0 and 1 each receive 2 items inside parent column width 200px (inner 190px -> 90px each).
    let sub0: Vec<_> = placed_callout
        .split_placements
        .iter()
        .filter(|s| s.sub_column_index == 0)
        .collect();
    let sub1: Vec<_> = placed_callout
        .split_placements
        .iter()
        .filter(|s| s.sub_column_index == 1)
        .collect();
    assert_eq!(sub0.len(), 2);
    assert_eq!(sub1.len(), 2);
    assert!(approx_eq(sub0[0].rect.width, 90.0, 1e-6));
    assert!(approx_eq(sub1[0].rect.x - sub0[0].rect.x, 100.0, 1e-6)); // 90w + 10gap
}

#[test]
fn columns_dual_rail_margin_notes_duplex_outer_inner_and_auto_dual() {
    let base_cfg = DualRailConfig {
        left_rail: RectPx {
            x: 10.0,
            y: 50.0,
            width: 80.0,
            height: 500.0,
        },
        right_rail: RectPx {
            x: 510.0,
            y: 50.0,
            width: 80.0,
            height: 500.0,
        },
        min_vertical_gap_px: 8.0,
        is_verso_page: false, // Recto: Outer = Right, Inner = Left
        allow_upward_nudge: true,
    };

    let notes = vec![
        MarginNoteInput {
            id: 1,
            anchor_y_px: 100.0,
            height_px: 40.0,
            preferred_side: MarginRailSide::Outer,
            priority: 0,
        },
        MarginNoteInput {
            id: 2,
            anchor_y_px: 105.0,
            height_px: 40.0,
            preferred_side: MarginRailSide::AutoDual, // Right rail occupied at 100..148 -> chooses Left with 0 displacement!
            priority: 0,
        },
        MarginNoteInput {
            id: 3,
            anchor_y_px: 200.0,
            height_px: 30.0,
            preferred_side: MarginRailSide::Inner,
            priority: 0,
        },
    ];

    let recto_res = place_dual_rail_margin_notes(&notes, &base_cfg);
    assert!(recto_res.overflow_note_ids.is_empty());
    assert_eq!(recto_res.right_notes.len(), 1);
    assert_eq!(recto_res.right_notes[0].id, 1);
    assert_eq!(recto_res.left_notes.len(), 2);
    assert_eq!(recto_res.left_notes[0].id, 2);
    assert!(approx_eq(
        recto_res.left_notes[0].displacement_px,
        0.0,
        1e-6
    ));
    assert_eq!(recto_res.left_notes[1].id, 3);

    // Flip to Verso page: Outer -> Left, Inner -> Right!
    let verso_cfg = DualRailConfig {
        is_verso_page: true,
        ..base_cfg
    };
    let verso_res = place_dual_rail_margin_notes(&notes, &verso_cfg);
    assert!(verso_res.left_notes.iter().any(|n| n.id == 1));
    assert!(verso_res.right_notes.iter().any(|n| n.id == 3));
}

#[test]
fn columns_dual_rail_upward_spring_compaction_prevents_overlap() {
    let cfg = DualRailConfig {
        left_rail: RectPx {
            x: 0.0,
            y: 100.0,
            width: 70.0,
            height: 200.0, // y in [100..300]
        },
        right_rail: RectPx {
            x: 400.0,
            y: 100.0,
            width: 70.0,
            height: 200.0,
        },
        min_vertical_gap_px: 10.0,
        is_verso_page: false,
        allow_upward_nudge: true,
    };

    // Three 50px notes anchored near the bottom (240, 250, 260): total needed = 150 + 20 = 170 <= 200.
    // Upward compaction must push them into [130..300] with zero overflow and zero overlap!
    let notes = vec![
        MarginNoteInput {
            id: 1,
            anchor_y_px: 240.0,
            height_px: 50.0,
            preferred_side: MarginRailSide::Right,
            priority: 0,
        },
        MarginNoteInput {
            id: 2,
            anchor_y_px: 250.0,
            height_px: 50.0,
            preferred_side: MarginRailSide::Right,
            priority: 0,
        },
        MarginNoteInput {
            id: 3,
            anchor_y_px: 260.0,
            height_px: 50.0,
            preferred_side: MarginRailSide::Right,
            priority: 0,
        },
    ];

    let res = place_dual_rail_margin_notes(&notes, &cfg);
    assert!(res.overflow_note_ids.is_empty());
    assert_eq!(res.right_notes.len(), 3);
    assert!(approx_eq(res.right_notes[0].rect.y, 130.0, 1e-6));
    assert!(approx_eq(res.right_notes[1].rect.y, 190.0, 1e-6));
    assert!(approx_eq(res.right_notes[2].rect.y, 250.0, 1e-6));
    assert!(res.right_notes[2].rect.y + res.right_notes[2].rect.height <= 300.0 + 1e-6);
}

// ============================================================================
// 3. Multi-Master Inheritance & 4-Plane Paint IR v2 (`master_composer.rs`)
// ============================================================================

#[test]
fn master_three_level_inheritance_override_suppression_and_locked_guard() {
    let mut reg = MasterRegistry::new();

    // Base Master: page background, running header, watermark (locked!), and footer rule.
    let base = MasterDefinition::new("base", "Base Master")
        .with_element(MasterElement::new(
            "page-bg",
            MasterElementRole::BackgroundFill,
            vec![fill_cmd(0.0, 0.0, 595.0, 842.0, PaintColor::WHITE)],
        ))
        .with_element(MasterElement::new(
            "running-header",
            MasterElementRole::Header,
            vec![text_cmd(40.0, 24.0, "Book Title")],
        ))
        .with_element(
            MasterElement::new(
                "confidential-wm",
                MasterElementRole::Watermark,
                vec![text_cmd(150.0, 400.0, "CONFIDENTIAL")],
            )
            .with_opacity(0.25)
            .locked(),
        )
        .with_element(MasterElement::new(
            "footer-rule",
            MasterElementRole::Footer,
            vec![fill_cmd(40.0, 810.0, 515.0, 1.0, PaintColor::BLACK)],
        ));

    // Chapter Master inherits Base: overrides `running-header`, suppresses `footer-rule`,
    // and tries (unsuccessfully) to suppress locked `confidential-wm`.
    let chapter = MasterDefinition::new("chapter-1", "Chapter 1 Master")
        .extending("base")
        .with_element(MasterElement::new(
            "running-header",
            MasterElementRole::Header,
            vec![text_cmd(40.0, 24.0, "Chapter 1: Architecture")],
        ))
        .suppressing("footer-rule")
        .suppressing("confidential-wm");

    reg.register(base);
    reg.register(chapter);

    // Page Override assigns `chapter-1`, appends a page-local badge, and leaves locked guard active.
    let page_ov = PageMasterOverride::new("chapter-1").with_override_element(MasterElement::new(
        "page-badge",
        MasterElementRole::OverlayChrome,
        vec![text_cmd(500.0, 24.0, "DRAFT")],
    ));

    let ctx = MasterPageContext::for_document_page(2, 10, 595.0, 842.0);
    let resolved = reg.resolve_page_elements(&ctx, &page_ov);

    assert!(!resolved.cycle_detected);
    assert_eq!(
        resolved.inheritance_chain,
        vec![MasterId::new("base"), MasterId::new("chapter-1")]
    );
    assert!(
        resolved
            .locked_rejections
            .contains(&"confidential-wm".to_string())
    );
    assert!(
        resolved
            .suppressed_keys
            .contains(&"footer-rule".to_string())
    );

    // Keys present: page-bg (from base), running-header (overridden by chapter-1),
    // confidential-wm (retained because locked), page-badge (from page override).
    let keys: Vec<&str> = resolved
        .elements
        .iter()
        .map(|e| e.element.key.as_str())
        .collect();
    assert_eq!(
        keys,
        vec!["page-bg", "running-header", "confidential-wm", "page-badge"]
    );

    let header = resolved
        .elements
        .iter()
        .find(|e| e.element.key == "running-header")
        .expect("header present");
    assert_eq!(header.source_master, Some(MasterId::new("chapter-1")));
    assert_eq!(header.overridden_from, Some(MasterId::new("base")));

    // Force-override allows page to suppress the locked watermark.
    let force_ov = PageMasterOverride::new("chapter-1")
        .suppressing("confidential-wm")
        .force_override_locked(true);
    let forced = reg.resolve_page_elements(&ctx, &force_ov);
    assert!(
        !forced
            .elements
            .iter()
            .any(|e| e.element.key == "confidential-wm")
    );
}

#[test]
fn master_duplex_odd_even_first_last_specific_page_slots() {
    let mut reg = MasterRegistry::new();
    let duplex = MasterDefinition::new("duplex", "Duplex Master")
        .with_element(
            MasterElement::new(
                "odd-hdr",
                MasterElementRole::Header,
                vec![text_cmd(450.0, 20.0, "Recto")],
            )
            .with_slot(MasterPageSlot::Odd),
        )
        .with_element(
            MasterElement::new(
                "even-hdr",
                MasterElementRole::Header,
                vec![text_cmd(40.0, 20.0, "Verso")],
            )
            .with_slot(MasterPageSlot::Even),
        )
        .with_element(
            MasterElement::new(
                "first-banner",
                MasterElementRole::OverlayChrome,
                vec![text_cmd(100.0, 60.0, "Chapter Opener")],
            )
            .with_slot(MasterPageSlot::First),
        )
        .with_element(
            MasterElement::new(
                "colophon",
                MasterElementRole::Footer,
                vec![text_cmd(200.0, 800.0, "End of Chapter")],
            )
            .with_slot(MasterPageSlot::Last),
        )
        .with_element(
            MasterElement::new(
                "special-p3",
                MasterElementRole::OverlayChrome,
                vec![text_cmd(100.0, 100.0, "Page 3 Insert")],
            )
            .with_slot(MasterPageSlot::SpecificPage(3)),
        );
    reg.register(duplex);
    let ov = PageMasterOverride::new("duplex");

    let keys_for = |page_idx: usize| -> Vec<String> {
        let ctx = MasterPageContext::for_document_page(page_idx, 4, 595.0, 842.0);
        reg.resolve_page_elements(&ctx, &ov)
            .elements
            .into_iter()
            .map(|e| e.element.key)
            .collect()
    };

    // Page 1 (idx 0): Odd + First
    assert_eq!(keys_for(0), vec!["odd-hdr", "first-banner"]);
    // Page 2 (idx 1): Even
    assert_eq!(keys_for(1), vec!["even-hdr"]);
    // Page 3 (idx 2): Odd + SpecificPage(3)
    assert_eq!(keys_for(2), vec!["odd-hdr", "special-p3"]);
    // Page 4 (idx 3): Even + Last
    assert_eq!(keys_for(3), vec!["even-hdr", "colophon"]);
}

#[test]
fn master_page_hiding_flags_suppress_inherited_roles() {
    let mut reg = MasterRegistry::new();
    let m = MasterDefinition::new("std", "Standard")
        .with_element(MasterElement::new(
            "bg",
            MasterElementRole::BackgroundFill,
            vec![fill_cmd(0.0, 0.0, 500.0, 700.0, PaintColor::WHITE)],
        ))
        .with_element(MasterElement::new(
            "hdr",
            MasterElementRole::Header,
            vec![text_cmd(20.0, 20.0, "Header")],
        ))
        .with_element(MasterElement::new(
            "ftr",
            MasterElementRole::Footer,
            vec![text_cmd(20.0, 680.0, "Footer")],
        ))
        .with_element(MasterElement::new(
            "pnum",
            MasterElementRole::PageNumber,
            vec![text_cmd(250.0, 680.0, "1")],
        ));
    reg.register(m);

    let ctx = MasterPageContext::for_document_page(0, 5, 500.0, 700.0);
    let hiding = PageHidingFlags {
        hide_header: true,
        hide_page_num: true,
        ..PageHidingFlags::default()
    };
    let res = reg.resolve_page_elements(&ctx, &PageMasterOverride::new("std").with_hiding(hiding));
    let keys: Vec<&str> = res
        .elements
        .iter()
        .map(|e| e.element.key.as_str())
        .collect();
    assert_eq!(keys, vec!["bg", "ftr"]);

    // Global `hide_master_page` removes all inherited master elements.
    let all_hidden = PageHidingFlags {
        hide_master_page: true,
        ..PageHidingFlags::default()
    };
    let res2 = reg.resolve_page_elements(
        &ctx,
        &PageMasterOverride::new("std").with_hiding(all_hidden),
    );
    assert!(res2.elements.is_empty());
}

#[test]
fn master_four_plane_paint_ir_v2_scene_emission_and_master_front() {
    let mut reg = MasterRegistry::new();
    let base = MasterDefinition::new("base", "Base")
        .with_element(MasterElement::new(
            "paper-bg",
            MasterElementRole::BackgroundFill,
            vec![fill_cmd(0.0, 0.0, 600.0, 800.0, PaintColor::WHITE)],
        ))
        .with_element(
            MasterElement::new(
                "stamp-front",
                MasterElementRole::Watermark,
                vec![text_cmd(200.0, 300.0, "APPROVED")],
            )
            .in_front(), // Routed to PaintPlane::FloatOverlay!
        )
        .with_element(MasterElement::new(
            "header-fg",
            MasterElementRole::Header,
            vec![text_cmd(40.0, 24.0, "Running Header")],
        ));
    reg.register(base);

    let ctx = MasterPageContext {
        revision: 7,
        ..MasterPageContext::for_document_page(0, 2, 600.0, 800.0)
    };
    let body_nodes = vec![LayerNode::leaf(vec![text_cmd(40.0, 120.0, "Body Text")])];
    let float_nodes = vec![LayerNode::leaf(vec![fill_cmd(
        100.0,
        150.0,
        80.0,
        60.0,
        PaintColor::rgb(200, 220, 255),
    )])];
    let fg_nodes = vec![LayerNode::leaf(vec![text_cmd(520.0, 780.0, "Page 1")])];

    let scene = reg.compose_scene_tree(
        &ctx,
        &PageMasterOverride::new("base"),
        body_nodes,
        float_nodes,
        fg_nodes,
    );

    assert_eq!(scene.tree.revision, 7);
    // Plane 0 (MasterBackground): paper-bg (1)
    // Plane 1 (FlowContent): body_nodes (1)
    // Plane 2 (FloatOverlay): stamp-front + float_nodes (2)
    // Plane 3 (PageForeground): header-fg + fg_nodes (2)
    assert_eq!(scene.plane_node_counts, [1, 1, 2, 2]);
    assert_eq!(
        scene
            .tree
            .plane(PaintPlane::MasterBackground)
            .map(|p| p.nodes.len()),
        Some(1)
    );
    assert_eq!(
        scene
            .tree
            .plane(PaintPlane::FlowContent)
            .map(|p| p.nodes.len()),
        Some(1)
    );
    assert_eq!(
        scene
            .tree
            .plane(PaintPlane::FloatOverlay)
            .map(|p| p.nodes.len()),
        Some(2)
    );
    assert_eq!(
        scene
            .tree
            .plane(PaintPlane::PageForeground)
            .map(|p| p.nodes.len()),
        Some(2)
    );

    // Verify strict 4-plane z-ordering when flattened to flat commands.
    let flat = scene.tree.flatten_to_commands();
    let idx_bg = flat
        .iter()
        .position(|c| matches!(c, PaintCommand::FillRect { rect, .. } if approx_eq(rect.width, 600.0, 1e-6)))
        .expect("bg rect");
    let idx_body = flat
        .iter()
        .position(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "Body Text"))
        .expect("body text");
    let idx_stamp = flat
        .iter()
        .position(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "APPROVED"))
        .expect("front stamp");
    let idx_hdr = flat
        .iter()
        .position(|c| matches!(c, PaintCommand::DrawText { text, .. } if text == "Running Header"))
        .expect("header fg");

    assert!(idx_bg < idx_body);
    assert!(idx_body < idx_stamp);
    assert!(idx_stamp < idx_hdr);
}

#[test]
fn master_inheritance_cycle_detection_terminates_safely() {
    let mut reg = MasterRegistry::new();
    reg.register(MasterDefinition::new("m-a", "Master A").extending("m-b"));
    reg.register(MasterDefinition::new("m-b", "Master B").extending("m-a"));

    let chain = reg.resolve_inheritance_chain(&MasterId::new("m-a"));
    assert!(chain.cycle_detected);
    assert_eq!(
        chain.ancestors_base_to_leaf,
        vec![MasterId::new("m-b"), MasterId::new("m-a")]
    );
}

// ============================================================================
// 4. Duplex Facing-Page Spread, Gutter, Creep & Bleed (`booklet_spread.rs`)
// ============================================================================

#[test]
fn booklet_duplex_mirror_margins_and_binding_gutter_verso_vs_recto() {
    let page_def = PageDef {
        width: HwpUnit::from_px(500.0),
        height: HwpUnit::from_px(700.0),
        landscape: false,
        margins: Margins {
            left: HwpUnit::from_px(40.0),  // inside margin
            right: HwpUnit::from_px(60.0), // outside margin
            top: HwpUnit::from_px(50.0),
            bottom: HwpUnit::from_px(50.0),
        },
        header_margin: HwpUnit::from_px(10.0),
        footer_margin: HwpUnit::from_px(10.0),
        gutter: HwpUnit::from_px(20.0),
    };

    let cfg = BookletSpreadConfig::from_page_def(&page_def, PageBinding::DuplexSided, 4);
    let spreads = build_facing_spreads(&cfg);
    // 4 pages with cover_starts_on_recto: Spread 0 = [p1], Spread 1 = [p2, p3], Spread 2 = [p4].
    assert_eq!(spreads.len(), 3);
    assert!(spreads[0].left_page.is_none());
    assert!(spreads[0].right_page.is_some());
    assert_eq!(spreads[1].spine_x_px, Some(500.0));

    let verso_p2 = spreads[1].left_page.expect("verso page 2");
    let recto_p3 = spreads[1].right_page.expect("recto page 3");
    assert_eq!(verso_p2.side, PageSide::Verso);
    assert_eq!(recto_p3.side, PageSide::Recto);

    // Verso (left page): outside margin (60) on left, inside + gutter (40 + 20 = 60) on right spine edge!
    assert!(approx_eq(verso_p2.effective_left_margin_px, 60.0, 0.2));
    assert!(approx_eq(verso_p2.effective_right_margin_px, 60.0, 0.2));
    assert!(approx_eq(verso_p2.safe_content_box.x, 60.0, 0.2));
    assert!(approx_eq(verso_p2.safe_content_box.width, 380.0, 0.2));

    // Recto (right page, origin_x = 500): inside + gutter (60) on left spine edge, outside (60) on right!
    assert!(approx_eq(recto_p3.effective_left_margin_px, 60.0, 0.2));
    assert!(approx_eq(recto_p3.effective_right_margin_px, 60.0, 0.2));
    assert!(approx_eq(recto_p3.safe_content_box.x, 560.0, 0.2));
    assert!(approx_eq(recto_p3.safe_content_box.width, 380.0, 0.2));

    // Verify asymmetric inside (30) vs outside (70) + gutter (20) visibly mirror!
    let mut asym = cfg.clone();
    asym.inside_margin_px = 30.0;
    asym.outside_margin_px = 70.0;
    asym.binding_gutter_px = 20.0;
    let asym_spreads = build_facing_spreads(&asym);
    let v = asym_spreads[1].left_page.expect("v");
    let r = asym_spreads[1].right_page.expect("r");
    // Verso: left = outside (70), right = inside+gutter (50)
    assert!(approx_eq(v.effective_left_margin_px, 70.0, 1e-6));
    assert!(approx_eq(v.effective_right_margin_px, 50.0, 1e-6));
    // Recto: left = inside+gutter (50), right = outside (70)
    assert!(approx_eq(r.effective_left_margin_px, 50.0, 1e-6));
    assert!(approx_eq(r.effective_right_margin_px, 70.0, 1e-6));
}

#[test]
fn booklet_saddle_stitch_creep_compensation_sixteen_page_booklet() {
    // 16-page booklet = 4 folded sheets (sheet 0 = cover, sheet 3 = centerfold pages 7-10).
    // Paper thickness = 0.25 mm -> 3 steps * 0.25 mm = 0.75 mm max creep at centerfold!
    let cfg = BookletSpreadConfig {
        page_width_px: 500.0,
        page_height_px: 700.0,
        top_margin_px: 40.0,
        bottom_margin_px: 40.0,
        inside_margin_px: 40.0,
        outside_margin_px: 50.0,
        header_margin_px: 0.0,
        footer_margin_px: 0.0,
        binding_gutter_px: 15.0,
        binding: PageBinding::DuplexSided,
        binding_direction: BindingDirection::LeftToRight,
        total_pages: 16,
        paper_thickness_mm: 0.25,
        creep_mode: CreepMode::InwardTowardSpine,
        max_creep_override_px: None,
        bleed: BleedBoxSpec::ZERO,
        cover_starts_on_recto: true,
    };

    assert_eq!(cfg.saddle_stitch_sheet_count(), 4);
    assert_eq!(saddle_stitch_sheet_index(0, 16), (0, 4)); // Page 1 -> outermost sheet 0
    assert_eq!(saddle_stitch_sheet_index(15, 16), (0, 4)); // Page 16 -> outermost sheet 0
    assert_eq!(saddle_stitch_sheet_index(7, 16), (3, 4)); // Page 8 -> centerfold sheet 3
    assert_eq!(saddle_stitch_sheet_index(8, 16), (3, 4)); // Page 9 -> centerfold sheet 3

    let spreads = build_facing_spreads(&cfg);
    // Cover page 1 (sheet 0): 0 creep!
    let p1 = spreads[0].right_page.expect("cover p1");
    assert!(approx_eq(p1.creep_magnitude_px, 0.0, 1e-6));
    assert!(approx_eq(p1.creep_shift_x_px, 0.0, 1e-6));

    // Centerfold spread (pages 8 & 9, 0-based indices 7 & 8 -> spread index 4).
    let center_spread = &spreads[4];
    let p8_verso = center_spread.left_page.expect("p8 verso");
    let p9_recto = center_spread.right_page.expect("p9 recto");
    assert_eq!(p8_verso.page_number, 8);
    assert_eq!(p9_recto.page_number, 9);

    let expected_max_creep = mm_to_px(0.75);
    assert!(approx_eq(
        p8_verso.creep_magnitude_px,
        expected_max_creep,
        1e-6
    ));
    assert!(approx_eq(
        p9_recto.creep_magnitude_px,
        expected_max_creep,
        1e-6
    ));

    // Verso shifts RIGHT (+x) toward spine; Recto shifts LEFT (-x) toward spine!
    assert!(approx_eq(
        p8_verso.creep_shift_x_px,
        expected_max_creep,
        1e-6
    ));
    assert!(approx_eq(
        p9_recto.creep_shift_x_px,
        -expected_max_creep,
        1e-6
    ));

    // Consequently, outer margins widen by `creep` before guillotine trim and inner spine margins narrow by `creep`.
    assert!(approx_eq(
        p8_verso.effective_left_margin_px,
        50.0 + expected_max_creep,
        1e-6
    ));
    assert!(approx_eq(
        p9_recto.effective_right_margin_px,
        50.0 + expected_max_creep,
        1e-6
    ));
}

#[test]
fn booklet_trim_bleed_media_bounds_imposition_and_crop_marks() {
    let bleed = BleedBoxSpec::standard_3mm().with_slug_mm(5.0);
    let b3 = mm_to_px(3.0);
    let s5 = mm_to_px(5.0);

    let cfg = BookletSpreadConfig {
        page_width_px: 400.0,
        page_height_px: 600.0,
        top_margin_px: 30.0,
        bottom_margin_px: 30.0,
        inside_margin_px: 30.0,
        outside_margin_px: 30.0,
        header_margin_px: 0.0,
        footer_margin_px: 0.0,
        binding_gutter_px: 10.0,
        binding: PageBinding::DuplexSided,
        binding_direction: BindingDirection::LeftToRight,
        total_pages: 8,
        paper_thickness_mm: 0.12,
        creep_mode: CreepMode::InwardTowardSpine,
        max_creep_override_px: None,
        bleed,
        cover_starts_on_recto: true,
    };

    let spreads = build_facing_spreads(&cfg);
    // Spread 1 is a 2-up facing spread (pages 2-3): trim is 800x600, bleed adds 3mm on top/bottom/outer only!
    let facing = &spreads[1];
    assert!(approx_eq(facing.spread_trim_box.width, 800.0, 1e-6));
    assert!(approx_eq(facing.spread_trim_box.height, 600.0, 1e-6));
    assert!(approx_eq(facing.spread_bleed_box.x, -b3, 1e-6));
    assert!(approx_eq(facing.spread_bleed_box.y, -b3, 1e-6));
    assert!(approx_eq(
        facing.spread_bleed_box.width,
        800.0 + 2.0 * b3,
        1e-6
    ));
    assert!(approx_eq(
        facing.spread_bleed_box.height,
        600.0 + 2.0 * b3,
        1e-6
    ));
    assert!(approx_eq(
        facing.spread_media_box.width,
        800.0 + 2.0 * (b3 + s5),
        1e-6
    ));

    // Verify 8-page saddle-stitch 4-up imposition order:
    // Sheet 0 (outermost): Front (7=p8, 0=p1), Back (1=p2, 6=p7)
    // Sheet 1 (centerfold): Front (5=p6, 2=p3), Back (3=p4, 4=p5)
    let sheets = build_saddle_stitch_imposition(&cfg);
    assert_eq!(sheets.len(), 2);
    assert_eq!(sheets[0].front_left_page, Some(7));
    assert_eq!(sheets[0].front_right_page, Some(0));
    assert_eq!(sheets[0].back_left_page, Some(1));
    assert_eq!(sheets[0].back_right_page, Some(6));
    assert_eq!(sheets[1].front_left_page, Some(5));
    assert_eq!(sheets[1].front_right_page, Some(2));
    assert_eq!(sheets[1].back_left_page, Some(3));
    assert_eq!(sheets[1].back_right_page, Some(4));
    assert!(sheets[1].creep_magnitude_px > sheets[0].creep_magnitude_px);

    // Crop marks on a facing spread emit 8 corner marks + 2 spine fold marks = 10 StrokeLine commands.
    let marks = generate_crop_mark_commands(facing, 12.0, 4.0);
    assert_eq!(marks.len(), 10);
    assert!(
        marks
            .iter()
            .all(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
}

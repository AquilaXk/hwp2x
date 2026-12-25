//! Comprehensive unit test suite for `renderer::layout_v2::print_engine`.
//!
//! Covers:
//! - Hancom/Office page-range lexer/parser edge cases (open ends, stepped, descending,
//!   section-qualified `s1p2-s2p4`, odd/even, reverse, exclusions, Korean keywords, syntax errors)
//! - Blank-sheet recto insertion & deterministic face-up / face-down / manual-duplex tray stacks
//! - PaperStock catalog (ISO A0-A6, B4/B5, JIS B4/B5, Korean 국배판/신국판/46배판, US, custom)
//! - N-Up 2/4/6/9/16-up & arbitrary 5×3 grids, all 4 reading orders, gutters/borders/footers,
//!   duplex column mirroring, Cut-and-Stack verification, hit-testing, handouts & serial stamps
//! - Saddle-Stitch & Perfect-Bind 8/12/16/32-page signatures + French-Fold, LTR & RTL,
//!   paper-thickness creep math, duplex 180° flips, fold/trim/collation marks, cover dielines
//! - Poster tiling (150%–1000%, NxM target grids), overlap, cut lines, alignment crosshairs,
//!   tile labels, mini assembly maps, seam avoidance, roll-plotter nesting
//! - End-to-end `PrintEnginePro`, collation, printer tray selection, spool queue, `validate_scene_tree`.

use super::nup_imposition::{
    ContactSheetConfig, CutAndStackNUpPlanner, HandoutNotesPosition, NUpSerialStampConfig,
    NUpSheetHitTester, SlideHandoutNotesConfig, apply_serial_stamps_to_nup_sheets,
    compose_contact_sheets, compose_slide_handout_notes_sheets, generate_guillotine_cut_program,
    preview_nup_slot_matrix, recommend_optimal_nup_preset,
};
use super::poster_tiling::{
    PosterCoordinateMapper, ProtectedRegionPx, RollPlotterSpec, analyze_seam_avoidance,
    build_panoramic_banner_config, estimate_poster_materials, plan_roll_plotter_layout,
    verify_poster_tile_coverage,
};
use super::signature_booklet::{
    CaseBoundBookSpec, PressPrintingMethod, analyze_press_plate_efficiency,
    analyze_saddle_stitch_spreads, compute_book_cover_spread, compute_saddle_stitch_pairings,
    format_signature_imposition_diagram, plan_case_bound_book, plan_optimal_signature_split,
    recommend_booklet_binding, recommend_press_printing_method, render_cover_spread_dieline_scene,
    solve_signature_imposition_table, verify_signature_imposition_table,
};
use super::*;
use crate::paint::{
    PaintBrush, PaintColor, PaintCommand, PaintPlane, SceneLayerTree, StrokeStyle,
    validate_scene_tree,
};

/// Build a synthetic laid-out A4 (or custom-sized) logical page with rich Paint IR v2 content.
fn make_sample_page(
    global_page: usize,
    section_index: usize,
    section_page: usize,
    width_px: f64,
    height_px: f64,
) -> LogicalPageInput {
    let mut scene = SceneLayerTree::new(global_page.saturating_sub(1), width_px, height_px);
    scene.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: make_rect(0.0, 0.0, width_px, height_px),
            brush: PaintBrush::solid(PaintColor::WHITE),
        },
    );
    // Decorative header bar + body text + frame border.
    scene.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: make_rect(24.0, 24.0, (width_px - 48.0).max(10.0), 32.0),
            brush: PaintBrush::solid(PaintColor::rgb(35, 95, 175)),
        },
    );
    scene.push_command(
        PaintPlane::FlowContent,
        make_label_command(
            36.0,
            46.0,
            format!(
                "Section {section_index} — Page {global_page} (s{section_index}p{section_page})"
            ),
            14.0,
            PaintColor::WHITE,
            true,
        ),
    );
    scene.push_command(
        PaintPlane::FlowContent,
        PaintCommand::StrokeRect {
            rect: make_rect(
                24.0,
                72.0,
                (width_px - 48.0).max(10.0),
                (height_px - 108.0).max(10.0),
            ),
            stroke: StrokeStyle::solid(1.0),
            color: PaintColor::rgb(90, 90, 90),
        },
    );
    LogicalPageInput {
        global_page,
        section_index,
        section_page,
        width_px,
        height_px,
        starts_chapter: section_page == 1 && section_index > 1,
        is_blank: false,
        label: Some(format!("{section_index}-{section_page}")),
        scene,
    }
}

fn make_a4_pages(count: usize) -> Vec<LogicalPageInput> {
    let (w, h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    (1..=count)
        .map(|p| make_sample_page(p, 1, p, w, h))
        .collect()
}

fn make_multi_section_a4_pages(section_counts: &[usize]) -> Vec<LogicalPageInput> {
    let (w, h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let mut out = Vec::new();
    let mut global = 1usize;
    for (s_idx, &cnt) in section_counts.iter().enumerate() {
        for sp in 1..=cnt {
            out.push(make_sample_page(global, s_idx + 1, sp, w, h));
            global += 1;
        }
    }
    out
}

#[test]
fn test_page_range_parser_basic_open_stepped_and_descending() {
    let doc = DocumentPageMap::single_section(12);
    let policy = SelectionPolicy::default();

    // Open start (-4), single (6), open end (10-)
    let sel = select_pages("-4, 6, 10-", &doc, &policy).expect("valid expression");
    assert_eq!(sel.logical_global_pages(), vec![1, 2, 3, 4, 6, 10, 11, 12]);

    // Stepped range 1-10:2 and 2-12/3
    let stepped = select_pages("1-10:2", &doc, &policy).expect("stepped range");
    assert_eq!(stepped.logical_global_pages(), vec![1, 3, 5, 7, 9]);

    let slash_step = select_pages("2-12/3", &doc, &policy).expect("slash step");
    assert_eq!(slash_step.logical_global_pages(), vec![2, 5, 8, 11]);

    // Descending range preserves order when preserve_descending_ranges = true
    let desc = select_pages("7-4", &doc, &policy).expect("descending range");
    assert_eq!(desc.logical_global_pages(), vec![7, 6, 5, 4]);

    // Relative endpoint `last-2-last`
    let rel = select_pages("last-2-last", &doc, &policy).expect("relative range");
    assert_eq!(rel.logical_global_pages(), vec![10, 11, 12]);

    // Current page keyword
    let doc_cur = doc.clone().with_current_page(5);
    let cur_sel = select_pages("current", &doc_cur, &policy).expect("current page");
    assert_eq!(cur_sel.logical_global_pages(), vec![5]);
}

#[test]
fn test_page_range_parser_section_qualified_and_custom_restarts() {
    // 3 sections: s1 = 4 pages (1..4), s2 = 5 pages (5..9), s3 = 3 pages (10..12)
    let doc = DocumentPageMap::from_section_counts(&[4, 5, 3]);
    let policy = SelectionPolicy::default();

    // Cross-section s1p2-s2p4 => global 2..=8
    let sel = select_pages("s1p2-s2p4", &doc, &policy).expect("cross section range");
    assert_eq!(sel.logical_global_pages(), vec![2, 3, 4, 5, 6, 7, 8]);

    // Whole section `s2` => global 5..=9
    let s2 = select_pages("s2", &doc, &policy).expect("whole section");
    assert_eq!(s2.logical_global_pages(), vec![5, 6, 7, 8, 9]);

    // Word-style alternate `p3s2` => global 7
    let word_style = select_pages("p3s2, s3p1-s3p2", &doc, &policy).expect("word style");
    assert_eq!(word_style.logical_global_pages(), vec![7, 10, 11]);

    // Section range `s1-s2`
    let sec_range = select_pages("s1-s2", &doc, &policy).expect("section range");
    assert_eq!(
        sec_range.logical_global_pages(),
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9]
    );

    // Custom section restart numbering (Section 2 restarts at displayed page 10!)
    let custom_doc = DocumentPageMap::from_sections(vec![
        SectionDescriptor {
            section_index: 1,
            first_global_page: 1,
            page_count: 3,
            starting_page_number: 1,
            number_style: SectionPageNumberStyle::LowerRoman,
            title: Some("Front Matter".to_string()),
            starts_chapter_recto: false,
        },
        SectionDescriptor {
            section_index: 2,
            first_global_page: 4,
            page_count: 4,
            starting_page_number: 10,
            number_style: SectionPageNumberStyle::KoreanGanada,
            title: Some("Body".to_string()),
            starts_chapter_recto: true,
        },
    ]);
    let restart_sel = select_pages("s2p10-s2p12", &custom_doc, &policy).expect("restarted s2");
    assert_eq!(restart_sel.logical_global_pages(), vec![4, 5, 6]);
    assert_eq!(
        format_page_number_styled(4, SectionPageNumberStyle::LowerRoman),
        "iv"
    );
    assert_eq!(
        format_page_number_styled(1, SectionPageNumberStyle::KoreanGanada),
        "가"
    );
    assert_eq!(
        format_page_number_styled(3, SectionPageNumberStyle::CircledArabic),
        "③"
    );
}

#[test]
fn test_page_range_parser_parity_reverse_exclusions_and_korean_keywords() {
    let doc = DocumentPageMap::single_section(10);
    let policy = SelectionPolicy::default();

    // Global odd + reverse
    let odd_rev = select_pages("1-8, odd, reverse", &doc, &policy).expect("odd reverse");
    assert_eq!(odd_rev.logical_global_pages(), vec![7, 5, 3, 1]);
    assert!(odd_rev.effective_reverse);

    // Local parity without conflicting global parity: `"1-6 odd, 7-10 even"`
    let mixed = select_pages("1-6 odd, 7-10 even", &doc, &policy).expect("mixed local parity");
    assert_eq!(mixed.logical_global_pages(), vec![1, 3, 5, 8, 10]);

    // Exclusions: `"all, !3, !6-8"`
    let excl = select_pages("all, !3, !6-8", &doc, &policy).expect("exclusions");
    assert_eq!(excl.logical_global_pages(), vec![1, 2, 4, 5, 9, 10]);
    assert_eq!(excl.excluded_count, 4);

    // Korean Hancom keywords: `"전체, 짝수, 역순"`
    let ko = select_pages("전체, 짝수, 역순", &doc, &policy).expect("korean keywords");
    assert_eq!(ko.logical_global_pages(), vec![10, 8, 6, 4, 2]);

    // Parenthesized group with exclusion
    let grp = select_pages("1-10, !(2-4, 9)", &doc, &policy).expect("paren exclusion");
    assert_eq!(grp.logical_global_pages(), vec![1, 5, 6, 7, 8, 10]);
}

#[test]
fn test_page_range_parser_invalid_syntax_errors_and_bounds() {
    let doc = DocumentPageMap::single_section(10);
    let strict = SelectionPolicy::default();

    // Empty expression
    let e_empty = parse_page_range_expr("   ").unwrap_err();
    assert_eq!(e_empty.kind, PageRangeErrorKind::EmptyExpression);

    // Zero page
    let e_zero = parse_page_range_expr("0-5").unwrap_err();
    assert_eq!(e_zero.kind, PageRangeErrorKind::ZeroPageNumber);

    // Invalid step zero
    let e_step = parse_page_range_expr("1-10:0").unwrap_err();
    assert_eq!(e_step.kind, PageRangeErrorKind::InvalidStepValue);

    // Malformed section ref
    let e_sec = parse_page_range_expr("s1x2").unwrap_err();
    assert_eq!(e_sec.kind, PageRangeErrorKind::MalformedSectionPageRef);

    // Conflicting global parity
    let e_par = parse_page_range_expr("1-10, even, odd").unwrap_err();
    assert_eq!(e_par.kind, PageRangeErrorKind::ConflictingParityModifiers);

    // Unclosed parenthesis
    let e_paren = parse_page_range_expr("(1-4, 6").unwrap_err();
    assert_eq!(e_paren.kind, PageRangeErrorKind::UnmatchedParenthesis);

    // Out-of-bounds strict error vs clamp policy
    let e_oob = select_pages("1-25", &doc, &strict).unwrap_err();
    assert_eq!(e_oob.kind, PageRangeErrorKind::PageOutOfBounds);

    let clamp = SelectionPolicy {
        out_of_bounds_policy: OutOfBoundsPolicy::ClampToDocument,
        ..SelectionPolicy::default()
    };
    let clamped = select_pages("8-25", &doc, &clamp).expect("clamped");
    assert_eq!(clamped.logical_global_pages(), vec![8, 9, 10]);
}

#[test]
fn test_page_range_duplicate_normalization_and_canonical_roundtrip() {
    let doc = DocumentPageMap::single_section(12);

    // DeduplicateKeepFirst
    let sel_keep = select_pages(
        "5, 1-3, 2-4, 5, 9",
        &doc,
        &SelectionPolicy {
            duplicate_policy: DuplicatePolicy::DeduplicateKeepFirst,
            ..SelectionPolicy::default()
        },
    )
    .expect("dedup keep first");
    assert_eq!(sel_keep.logical_global_pages(), vec![5, 1, 2, 3, 4, 9]);
    assert_eq!(sel_keep.deduplicated_count, 3);

    // SortAscendingUnique
    let sel_sorted = select_pages(
        "5, 1-3, 2-4, 9",
        &doc,
        &SelectionPolicy {
            duplicate_policy: DuplicatePolicy::SortAscendingUnique,
            ..SelectionPolicy::default()
        },
    )
    .expect("sort ascending");
    assert_eq!(sel_sorted.logical_global_pages(), vec![1, 2, 3, 4, 5, 9]);
    assert_eq!(sel_sorted.canonical_summary, "1-5, 9");

    // Round-trip canonical formatter equivalence
    let canonical = format_canonical_page_range(&[1, 2, 3, 5, 8, 9, 10, 11]);
    assert_eq!(canonical, "1-3, 5, 8-11");
    assert!(
        ranges_equivalent(
            "1, 2, 3, 5, 8-11",
            &canonical,
            &doc,
            &SelectionPolicy::default()
        )
        .unwrap()
    );
}

#[test]
fn test_page_range_chapter_recto_blank_insertion_and_signature_padding() {
    // Section 1 has 3 pages (ends on page 3, odd/recto); Section 2 starts chapter at global page 4!
    // Without blank insertion, Section 2 would start on slot 4 (verso/even).
    // With `StartChapterOnRecto`, a blank verso is inserted at slot 4 so Section 2 starts on slot 5 (recto)!
    let doc = DocumentPageMap::from_section_counts(&[3, 2]);
    let policy = SelectionPolicy {
        recto_policy: RectoChapterPolicy::StartChapterOnRectoAndPadMultiple(4),
        ..SelectionPolicy::default()
    };
    let sel = select_pages("all", &doc, &policy).expect("recto selection");

    // Expected slot layout:
    // [1(p1), 2(p2), 3(p3), 4(BLANK chapter recto), 5(p4/s2p1), 6(p5/s2p2), 7(BLANK sig pad), 8(BLANK sig pad)]
    assert_eq!(sel.total_slots(), 8);
    assert_eq!(sel.logical_page_count(), 5);
    assert_eq!(sel.inserted_blank_count(), 3);
    assert!(sel.slots[3].is_blank());
    assert_eq!(sel.slots[4].global_page(), Some(4));
    assert!(sel.slots[6].is_blank());
    assert!(sel.slots[7].is_blank());
    assert_eq!(
        sel.inserted_blanks[0].reason,
        BlankInsertReason::ChapterRectoAlignment
    );
    assert_eq!(
        sel.inserted_blanks[1].reason,
        BlankInsertReason::SignatureMultiplePadding
    );
}

#[test]
fn test_tray_order_permutation_and_physical_stack_verification() {
    let specs: Vec<PhysicalSheetSpec> = (0..5)
        .map(|i| PhysicalSheetSpec {
            sheet_index: i,
            copy_index: 0,
            front_pages: vec![Some(i * 2 + 1)],
            back_pages: vec![Some(i * 2 + 2)],
            is_separator: false,
        })
        .collect();

    // Face-down standard: feeds 0, 1, 2, 3, 4 -> stack reads 0, 1, 2, 3, 4
    let fd_plan =
        TrayOrderPlanner::plan_single_pass(&specs, TrayOutputOrder::FaceDownStandard, false);
    assert_eq!(fd_plan.feed_order, vec![0, 1, 2, 3, 4]);
    let fd_ver = verify_tray_stack_reading_order(&fd_plan);
    assert!(fd_ver.matches_reading_order);
    assert!(fd_ver.duplex_alignment_ok);

    // Face-up reverse: feeds 4, 3, 2, 1, 0 -> stack top-to-bottom reads 0, 1, 2, 3, 4!
    let fu_plan = TrayOrderPlanner::plan_single_pass(&specs, TrayOutputOrder::FaceUpReverse, false);
    assert_eq!(fu_plan.feed_order, vec![4, 3, 2, 1, 0]);
    let fu_ver = verify_tray_stack_reading_order(&fu_plan);
    assert!(fu_ver.matches_reading_order);
    assert!(fu_ver.duplex_alignment_ok);

    // Manual duplex two-pass verification on both FaceDownStandard and FaceUpReverse
    let md_fd =
        TrayOrderPlanner::plan_manual_duplex(&specs, TrayOutputOrder::FaceDownStandard, false);
    assert!(md_fd.is_manual_duplex);
    assert_eq!(md_fd.pass1_steps.len(), 5);
    assert_eq!(md_fd.pass2_steps.len(), 5);
    let md_fd_ver = verify_tray_stack_reading_order(&md_fd);
    assert!(md_fd_ver.matches_reading_order);
    assert!(md_fd_ver.duplex_alignment_ok);

    let md_fu = TrayOrderPlanner::plan_manual_duplex(&specs, TrayOutputOrder::FaceUpReverse, true);
    let md_fu_ver = verify_tray_stack_reading_order(&md_fu);
    assert!(md_fu_ver.matches_reading_order);
    assert!(md_fu_ver.duplex_alignment_ok);
    assert!(md_fu.pass2_steps.iter().all(|s| s.rotate_back_180));
}

#[test]
fn test_paper_stock_catalog_korean_iso_jis_us_and_custom_units() {
    // ISO A4 & A3
    let a4 = PaperStock::IsoA4.dimensions_mm();
    assert!((a4.width_mm - 210.0).abs() < 0.01 && (a4.height_mm - 297.0).abs() < 0.01);
    assert_eq!(PaperStock::IsoA4.doubled_sheet_stock(), PaperStock::IsoA3);

    // JIS B5 vs ISO B5 distinction
    let jis_b5 = PaperStock::JisB5.dimensions_mm();
    let iso_b5 = PaperStock::IsoB5.dimensions_mm();
    assert!((jis_b5.width_mm - 182.0).abs() < 0.01);
    assert!((iso_b5.width_mm - 176.0).abs() < 0.01);

    // Korean publishing stocks: 국배판, 신국판, 46배판
    let singuk = PaperStock::KoreanSingukPan.dimensions_mm();
    assert!((singuk.width_mm - 152.0).abs() < 0.01 && (singuk.height_mm - 225.0).abs() < 0.01);
    let k46b = PaperStock::Korean46BaePan.dimensions_mm();
    assert!((k46b.width_mm - 188.0).abs() < 0.01 && (k46b.height_mm - 257.0).abs() < 0.01);

    // US Letter / Legal / Tabloid
    let letter = PaperStock::UsLetter.dimensions_mm();
    assert!((letter.width_mm - 215.9).abs() < 0.01 && (letter.height_mm - 279.4).abs() < 0.01);
    assert_eq!(
        PaperStock::UsLetter.doubled_sheet_stock(),
        PaperStock::UsTabloid
    );

    // Custom HwpUnit matches exact A4 constant
    let custom_hwp = PaperStock::CustomHwpUnit {
        width: HwpUnit::A4_WIDTH,
        height: HwpUnit::A4_HEIGHT,
    };
    let d_hwp = custom_hwp.dimensions_mm();
    assert!((d_hwp.width_mm - 210.0).abs() < 0.05 && (d_hwp.height_mm - 297.0).abs() < 0.05);

    // Reverse stock matcher
    let matched = PaperStock::match_from_mm(225.0, 152.0, 1.0);
    assert_eq!(
        matched,
        Some((PaperStock::KoreanSingukPan, PaperOrientation::Landscape))
    );

    // Paper weight & stack height
    let thick = PaperThicknessSpec::from_substrate(PaperSubstrate::OfficeBond80);
    let a4_weight = thick.sheet_weight_grams(PaperStock::IsoA4);
    assert!((a4_weight - 4.9896).abs() < 0.05);
    assert!((thick.stack_height_mm(500) - 52.0).abs() < 0.1);
}

#[test]
fn test_nup_two_up_auto_landscape_and_exact_affine_transform() {
    let pages = make_a4_pages(4);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();

    let cfg = NUpConfig {
        preset: NUpLayoutPreset::TwoUp,
        orientation_policy: NUpOrientationPolicy::AutoOptimizeArea,
        border_style: NUpBorderStyle::Hairline,
        footer_mode: NUpFooterMode::PageNumberOnly,
        ..NUpConfig::default()
    };

    let out = NUpImpositionEngine::new()
        .impose(&cfg, a4_w, a4_h, &margins, DuplexMode::Simplex, &refs)
        .expect("2-up imposition");

    // 2-up of portrait A4 pages MUST auto-rotate sheet to Landscape for ~0.65x scale (vs ~0.46x portrait).
    assert_eq!(out.effective_orientation, PaperOrientation::Landscape);
    assert!(out.area_report.auto_rotated_sheet);
    assert_eq!(out.sheets.len(), 2);
    assert!(out.area_report.average_scale_factor > 0.60);

    // Check Sheet 0 has page 1 on col 0 and page 2 on col 1, and both scenes validate cleanly.
    let s0 = &out.sheets[0];
    assert_eq!(s0.front.placements.len(), 2);
    assert_eq!(s0.front.placements[0].logical_page, Some(1));
    assert_eq!(s0.front.placements[0].grid_col, 0);
    assert_eq!(s0.front.placements[1].logical_page, Some(2));
    assert_eq!(s0.front.placements[1].grid_col, 1);
    assert!(s0.front.placements[0].dest_rect_px.x < s0.front.placements[1].dest_rect_px.x);

    // Verify affine transform maps source origin (0,0) inside dest_rect_px
    let p0 = &s0.front.placements[0];
    let (tx, ty) = p0.transform.transform_point(0.0, 0.0);
    assert!((tx - p0.dest_rect_px.x).abs() < 0.01);
    assert!((ty - p0.dest_rect_px.y).abs() < 0.01);

    for sh in &out.sheets {
        assert!(validate_scene_tree(&sh.front.scene, None).is_valid());
    }
}

#[test]
fn test_nup_four_up_all_four_reading_orders_and_inverses() {
    let pages = make_a4_pages(4);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::uniform_mm(5.0);

    let expected_matrices: [(NUpReadingOrder, [[usize; 2]; 2]); 4] = [
        (NUpReadingOrder::LeftToRightTopToBottom, [[1, 2], [3, 4]]),
        (NUpReadingOrder::RightToLeftTopToBottom, [[2, 1], [4, 3]]),
        (NUpReadingOrder::TopToBottomLeftToRight, [[1, 3], [2, 4]]),
        (NUpReadingOrder::TopToBottomRightToLeft, [[3, 1], [4, 2]]),
    ];

    for (order, expected) in expected_matrices {
        let preview = preview_nup_slot_matrix(NUpLayoutPreset::FourUp, order);
        assert_eq!(preview, vec![expected[0].to_vec(), expected[1].to_vec()]);

        // Verify bijection slot_to_grid <-> grid_to_slot
        for slot in 0..4 {
            let (c, r) = order.slot_to_grid(slot, 2, 2);
            assert_eq!(order.grid_to_slot(c, r, 2, 2), slot);
        }

        let cfg = NUpConfig {
            preset: NUpLayoutPreset::FourUp,
            reading_order: order,
            orientation_policy: NUpOrientationPolicy::KeepConfigured,
            draw_reading_order_guides: true,
            ..NUpConfig::default()
        };
        let out = NUpImpositionEngine::new()
            .impose(&cfg, a4_w, a4_h, &margins, DuplexMode::Simplex, &refs)
            .expect("4-up imposition");
        assert_eq!(out.sheets.len(), 1);
        for p in &out.sheets[0].front.placements {
            let expected_page = expected[p.grid_row][p.grid_col];
            assert_eq!(p.logical_page, Some(expected_page));
        }
        assert!(validate_scene_tree(&out.sheets[0].front.scene, None).is_valid());
    }
}

#[test]
fn test_nup_six_up_and_nine_up_with_gutters_borders_and_footers() {
    let pages = make_a4_pages(11);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();

    // 6-Up (3×2) -> 2 sheets (6 + 5 with 1 trailing empty placeholder)
    let cfg6 = NUpConfig {
        preset: NUpLayoutPreset::SixUp,
        border_style: NUpBorderStyle::Rounded { radius_px: 5.0 },
        footer_mode: NUpFooterMode::CustomTemplate {
            template: "Sheet {sheet} · Slot {slot} · p.{page}".to_string(),
        },
        sheet_header_template: Some("6-Up Handout — {sheet}/{total_sheets} ({grid})".to_string()),
        show_empty_cell_placeholders: true,
        ..NUpConfig::default()
    };
    let out6 = NUpImpositionEngine::new()
        .impose(&cfg6, a4_w, a4_h, &margins, DuplexMode::Simplex, &refs)
        .expect("6-up");
    assert_eq!(out6.sheets.len(), 2);
    assert_eq!(out6.area_report.placed_logical_pages, 11);
    assert_eq!(out6.area_report.unused_trailing_slots, 1);
    assert_eq!(out6.area_report.vertical_cut_xs_px.len(), 2);
    assert_eq!(out6.area_report.horizontal_cut_ys_px.len(), 1);
    for sh in &out6.sheets {
        assert!(sh.front.marks_emitted > 0);
        assert!(validate_scene_tree(&sh.front.scene, None).is_valid());
    }

    // 9-Up (3×3) -> 2 sheets (9 + 2 with 7 unused trailing slots)
    let cfg9 = NUpConfig {
        preset: NUpLayoutPreset::NineUp,
        border_style: NUpBorderStyle::CutMarksBetweenCells,
        footer_mode: NUpFooterMode::SectionAndPage,
        ..NUpConfig::default()
    };
    let out9 = NUpImpositionEngine::new()
        .impose(&cfg9, a4_w, a4_h, &margins, DuplexMode::Simplex, &refs)
        .expect("9-up");
    assert_eq!(out9.sheets.len(), 2);
    assert_eq!(out9.area_report.unused_trailing_slots, 7);
    assert!(out9.sheets.iter().all(PhysicalSheet::validate_scenes));
}

#[test]
fn test_nup_sixteen_up_and_arbitrary_5x3_grid_fill_vs_fit() {
    let pages = make_a4_pages(18);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::uniform_mm(4.0);

    // 16-Up (4×4) on A3 -> 2 sheets
    let cfg16 = NUpConfig {
        preset: NUpLayoutPreset::SixteenUp,
        fit_mode: NUpFitMode::FitContain,
        border_style: NUpBorderStyle::Dashed,
        ..NUpConfig::default()
    };
    let out16 = NUpImpositionEngine::new()
        .impose(&cfg16, a3_w, a3_h, &margins, DuplexMode::Simplex, &refs)
        .expect("16-up");
    assert_eq!(out16.sheets.len(), 2);
    assert_eq!(out16.area_report.pages_per_side, 16);
    assert!(out16.sheets.iter().all(PhysicalSheet::validate_scenes));

    // Arbitrary 5×3 custom grid with FillCover scaling
    let cfg_custom = NUpConfig {
        preset: NUpLayoutPreset::Custom { cols: 5, rows: 3 },
        fit_mode: NUpFitMode::FillCover,
        alignment: CellAlignment::TopLeft,
        ..NUpConfig::default()
    };
    let out_custom = NUpImpositionEngine::new()
        .impose(
            &cfg_custom,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::Simplex,
            &refs,
        )
        .expect("5x3 custom");
    assert_eq!(out_custom.area_report.cols, 5);
    assert_eq!(out_custom.area_report.rows, 3);
    assert_eq!(out_custom.sheets.len(), 2);
    assert!(out_custom.sheets.iter().all(PhysicalSheet::validate_scenes));

    // Invalid 0×3 grid must error cleanly
    let bad = NUpConfig::custom(0, 3);
    assert!(matches!(
        NUpImpositionEngine::validate_config(&bad),
        Err(PrintEngineError::InvalidGridDimensions { cols: 0, rows: 3 })
    ));
}

#[test]
fn test_nup_duplex_column_mirroring_and_hit_testing_unmapping() {
    let pages = make_a4_pages(8);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::uniform_mm(5.0);

    let cfg = NUpConfig {
        preset: NUpLayoutPreset::FourUp,
        reading_order: NUpReadingOrder::LeftToRightTopToBottom,
        mirror_duplex_back_columns: true,
        orientation_policy: NUpOrientationPolicy::KeepConfigured,
        ..NUpConfig::default()
    };
    let out = NUpImpositionEngine::new()
        .impose(
            &cfg,
            a4_w,
            a4_h,
            &margins,
            DuplexMode::DuplexLongEdge,
            &refs,
        )
        .expect("duplex 4-up");
    assert_eq!(out.sheets.len(), 1);
    let sheet = &out.sheets[0];
    let back = sheet.back.as_ref().expect("duplex back side");

    // Front slot 0 (p1) is at (col 0, row 0). With column mirroring on Back, Back slot 0 (p5)
    // is mirrored to (col 1, row 0) so p5 sits directly behind p1!
    assert_eq!(sheet.front.placements[0].grid_col, 0);
    assert_eq!(back.placements[0].logical_page, Some(5));
    assert_eq!(back.placements[0].grid_col, 1);

    // Hit-test exact center of Front slot 0 and verify analytical inverse recovers source center!
    let p0 = &sheet.front.placements[0];
    let click_x = p0.dest_rect_px.x + p0.dest_rect_px.width * 0.5;
    let click_y = p0.dest_rect_px.y + p0.dest_rect_px.height * 0.5;
    let hit = NUpSheetHitTester::hit_test(0, &sheet.front, click_x, click_y).expect("hit");
    assert_eq!(hit.logical_page, Some(1));
    assert!((hit.source_x_px - pages[0].width_px * 0.5).abs() < 0.5);
    assert!((hit.source_y_px - pages[0].height_px * 0.5).abs() < 0.5);
}

#[test]
fn test_nup_cut_and_stack_simplex_duplex_and_guillotine_program() {
    // 10 items in 2×2 simplex cut-and-stack -> 3 sheets per stack
    let plan_s = CutAndStackNUpPlanner::plan_slots(10, 2, 2, false).expect("simplex c&s");
    assert_eq!(plan_s.sheets_per_stack, 3);
    let ver_s = CutAndStackNUpPlanner::verify_cut_and_stack(&plan_s, 10);
    assert!(ver_s.matches_exact_order);
    assert_eq!(ver_s.blank_pad_slots, 2);

    // 15 items in 2×2 duplex cut-and-stack -> 8 leaves -> 2 sheets
    let plan_d = CutAndStackNUpPlanner::plan_slots(15, 2, 2, true).expect("duplex c&s");
    assert_eq!(plan_d.sheets_per_stack, 2);
    let ver_d = CutAndStackNUpPlanner::verify_cut_and_stack(&plan_d, 15);
    assert!(ver_d.matches_exact_order);

    // Full imposed Cut-and-Stack scenes + guillotine program + preset recommender
    let pages = make_a4_pages(12);
    let refs: Vec<Option<&LogicalPageInput>> = pages.iter().map(Some).collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();
    let cfg = NUpConfig::preset_handout(
        NUpLayoutPreset::FourUp,
        NUpReadingOrder::LeftToRightTopToBottom,
    );
    let out = CutAndStackNUpPlanner::impose_cut_and_stack(
        &cfg,
        a4_w,
        a4_h,
        &margins,
        DuplexMode::DuplexLongEdge,
        &refs,
    )
    .expect("impose cut & stack");
    assert!(out.sheets.iter().all(PhysicalSheet::validate_scenes));

    let layout = NUpImpositionEngine::compute_grid_layout(
        &cfg,
        2,
        2,
        a4_w,
        a4_h,
        &margins,
        SheetSide::Front,
        false,
    );
    let cut_prog = generate_guillotine_cut_program(&layout);
    assert!(cut_prog.total_cuts >= 4);
    assert!(cut_prog.finished_cell_width_mm > 50.0);

    let rec = recommend_optimal_nup_preset(
        24,
        a4_w,
        a4_h,
        a4_w,
        a4_h,
        &margins,
        DuplexMode::DuplexLongEdge,
        0.45,
    );
    assert!(rec.projected_scale_factor >= 0.45);
    assert!(rec.paper_savings_percent > 0.0);
}

#[test]
fn test_nup_slide_handout_notes_serial_stamps_and_contact_sheets() {
    let pages = make_multi_section_a4_pages(&[3, 4]);
    let refs: Vec<&LogicalPageInput> = pages.iter().collect();
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();

    // 3-Up presentation handout with ruled lines
    let handout_cfg = SlideHandoutNotesConfig {
        slides_per_sheet: 3,
        notes_position: HandoutNotesPosition::RightOfSlide,
        ruled_lines_per_slide: 6,
        handout_title: Some("Q4 Review Deck".to_string()),
        ..SlideHandoutNotesConfig::default()
    };
    let mut handouts =
        compose_slide_handout_notes_sheets(&handout_cfg, a4_w, a4_h, &margins, &refs)
            .expect("handouts");
    assert_eq!(handouts.len(), 3); // ceil(7 / 3) = 3

    // Stamp serial numbers across all handout slides
    let stamped = apply_serial_stamps_to_nup_sheets(
        &mut handouts,
        &NUpSerialStampConfig {
            prefix: "SLIDE-".to_string(),
            start_number: 101,
            ..NUpSerialStampConfig::default()
        },
    );
    assert_eq!(stamped, 7);
    assert!(handouts.iter().all(PhysicalSheet::validate_scenes));

    // Document Contact Sheet (3×3) with section color bars & dimension captions
    let cs_out = compose_contact_sheets(
        &ContactSheetConfig {
            cols: 3,
            rows: 3,
            ..ContactSheetConfig::default()
        },
        a4_w,
        a4_h,
        &margins,
        &refs,
    )
    .expect("contact sheets");
    assert_eq!(cs_out.sheets.len(), 1);
    assert!(cs_out.sheets[0].validate_scenes());
}

#[test]
fn test_booklet_saddle_stitch_8pp_and_16pp_pairing_and_blank_padding() {
    // Exact 8-page Saddle-Stitch pairing:
    // Sheet 0 (outer, depth 0): Front [8, 1], Back [2, 7]
    // Sheet 1 (inner, depth 1): Front [6, 3], Back [4, 5]
    let p8 = compute_saddle_stitch_pairings(8, BookletReadingDirection::LeftToRight);
    assert_eq!(p8.len(), 2);
    assert_eq!((p8[0].front_left_1based, p8[0].front_right_1based), (8, 1));
    assert_eq!((p8[0].back_left_1based, p8[0].back_right_1based), (2, 7));
    assert_eq!((p8[1].front_left_1based, p8[1].front_right_1based), (6, 3));
    assert_eq!((p8[1].back_left_1based, p8[1].back_right_1based), (4, 5));

    // Exact 16-page Saddle-Stitch pairing (every pair sums to 17)
    let p16 = compute_saddle_stitch_pairings(16, BookletReadingDirection::LeftToRight);
    assert_eq!(p16.len(), 4);
    for (idx, sheet) in p16.iter().enumerate() {
        assert_eq!(sheet.nested_depth, idx);
        assert_eq!(sheet.front_left_1based + sheet.front_right_1based, 17);
        assert_eq!(sheet.back_left_1based + sheet.back_right_1based, 17);
    }
    let spread_analysis = analyze_saddle_stitch_spreads(16);
    assert!(spread_analysis.all_pages_covered);
    assert_eq!(spread_analysis.center_spread_pages, (8, 9));
    assert_eq!(spread_analysis.center_spread_sheet_index, 3);

    // 5-page document automatically padded with 3 trailing blanks to 8 pages (2 sheets)
    let pages5 = make_a4_pages(5);
    let refs5: Vec<Option<&LogicalPageInput>> = pages5.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();
    let cfg = BookletConfig::saddle_stitch(100.0);

    let out = SignatureBookletEngine::new()
        .impose(
            &cfg,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::DuplexShortEdge,
            &refs5,
        )
        .expect("5pp saddle stitch");
    assert_eq!(out.padded_blank_count, 3);
    assert_eq!(out.spine_report.padded_total_pages, 8);
    assert_eq!(out.sheets.len(), 2);
    // Sheet 0 front left is slot 8 (blank filler), front right is page 1
    assert!(out.sheets[0].front.placements[0].is_blank_filler);
    assert_eq!(out.sheets[0].front.placements[1].logical_page, Some(1));
    assert!(out.sheets.iter().all(PhysicalSheet::validate_scenes));
}

#[test]
fn test_booklet_inside_back_cover_padding_and_rtl_binding() {
    // 6 pages padded to 8 with `InsideBackCover`: page 6 MUST land on slot 8 (outer back cover)!
    let pages6 = make_a4_pages(6);
    let refs6: Vec<Option<&LogicalPageInput>> = pages6.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Landscape);
    let margins = HardwareMargins::standard_laser();

    let cfg_ibc = BookletConfig {
        binding_style: BookletBindingStyle::SaddleStitch,
        blank_pad_location: BlankPadLocation::InsideBackCover,
        reading_direction: BookletReadingDirection::LeftToRight,
        ..BookletConfig::default()
    };
    let out_ibc = SignatureBookletEngine::new()
        .impose(
            &cfg_ibc,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::DuplexShortEdge,
            &refs6,
        )
        .expect("inside back cover");
    assert_eq!(out_ibc.padded_blank_count, 2);
    // Slot 8 (Sheet 0 Front Left) is the actual back cover (page 6), NOT a blank!
    assert_eq!(out_ibc.sheets[0].front.placements[0].logical_page, Some(6));
    assert_eq!(out_ibc.sheets[0].front.placements[1].logical_page, Some(1));

    // Right-to-Left (vertical Korean / manga) binding mirrors front/back pairs cleanly:
    // Sheet 0 Front = [1, 8], Back = [7, 2]
    let rtl_8 = compute_saddle_stitch_pairings(8, BookletReadingDirection::RightToLeft);
    assert_eq!(
        (rtl_8[0].front_left_1based, rtl_8[0].front_right_1based),
        (1, 8)
    );
    assert_eq!(
        (rtl_8[0].back_left_1based, rtl_8[0].back_right_1based),
        (7, 2)
    );
}

#[test]
fn test_booklet_perfect_bind_quarto_8_octavo_16_and_32mo_fold_verification() {
    // Mathematically verify ALL commercial fold tables (Folio4, Quarto8, Octavo16, ThirtyTwoMo32)
    // in BOTH LeftToRight and RightToLeft binding directions!
    for scheme in [
        SignatureFoldScheme::Folio4,
        SignatureFoldScheme::Quarto8,
        SignatureFoldScheme::Octavo16,
        SignatureFoldScheme::ThirtyTwoMo32,
    ] {
        for dir in [
            BookletReadingDirection::LeftToRight,
            BookletReadingDirection::RightToLeft,
        ] {
            let table = solve_signature_imposition_table(scheme, dir);
            let ver = verify_signature_imposition_table(scheme, &table);
            assert!(
                ver.all_pages_present_once,
                "scheme {:?} ({:?}) missing/duplicate pages",
                scheme, dir
            );
            assert!(
                ver.leafmate_pairing_valid,
                "scheme {:?} ({:?}) invalid leafmate pairs: {:?}",
                scheme, dir, ver.mismatched_pairs
            );
            assert!(
                ver.rotation_parity_valid,
                "scheme {:?} ({:?}) front/back rotation mismatch",
                scheme, dir
            );
        }
    }

    // Spot-check exact Quarto 8pp LTR head-to-head 180° top row `[5↓, 4↓]`, bottom `[8↑, 1↑]`
    let q8 = solve_signature_imposition_table(
        SignatureFoldScheme::Quarto8,
        BookletReadingDirection::LeftToRight,
    );
    let q8_front: Vec<(usize, usize, usize, u16)> = q8
        .iter()
        .filter(|s| s.side == SheetSide::Front)
        .map(|s| (s.row, s.col, s.sig_page_1based, s.rotation_deg))
        .collect();
    assert_eq!(
        q8_front,
        vec![(0, 0, 5, 180), (0, 1, 4, 180), (1, 0, 8, 0), (1, 1, 1, 0)]
    );

    // Spot-check exact Octavo 16pp LTR Front: row 0 = `[5↓, 12↓, 9↓, 8↓]`, row 1 = `[4↑, 13↑, 16↑, 1↑]`
    let o16 = solve_signature_imposition_table(
        SignatureFoldScheme::Octavo16,
        BookletReadingDirection::LeftToRight,
    );
    let o16_front_pages: Vec<(usize, u16)> = o16
        .iter()
        .filter(|s| s.side == SheetSide::Front)
        .map(|s| (s.sig_page_1based, s.rotation_deg))
        .collect();
    assert_eq!(
        o16_front_pages,
        vec![
            (5, 180),
            (12, 180),
            (9, 180),
            (8, 180),
            (4, 0),
            (13, 0),
            (16, 0),
            (1, 0)
        ]
    );

    // End-to-end Perfect-Bind 32-page signature run (2 signatures = 64pp -> 2 press sheets!)
    let pages36 = make_a4_pages(36);
    let refs36: Vec<Option<&LogicalPageInput>> = pages36.iter().map(Some).collect();
    let (a1_w, a1_h) = PaperStock::IsoA1.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::borderless();
    let cfg32 = BookletConfig::perfect_bind(SignatureFoldScheme::ThirtyTwoMo32, 90.0);
    let out32 = SignatureBookletEngine::new()
        .impose(
            &cfg32,
            a1_w,
            a1_h,
            &margins,
            DuplexMode::DuplexLongEdge,
            &refs36,
        )
        .expect("32pp perfect bind");
    assert_eq!(out32.signatures.len(), 2);
    assert_eq!(out32.sheets.len(), 2);
    assert_eq!(out32.spine_report.padded_total_pages, 64);
    assert_eq!(out32.padded_blank_count, 28);
    assert!(out32.sheets.iter().all(PhysicalSheet::validate_scenes));

    let diag = format_signature_imposition_diagram(
        SignatureFoldScheme::Octavo16,
        BookletReadingDirection::LeftToRight,
    );
    assert!(diag.contains("16pp Octavo"));
}

#[test]
fn test_booklet_duodecimo_12_and_french_fold_single_side() {
    let d12 = solve_signature_imposition_table(
        SignatureFoldScheme::Duodecimo12,
        BookletReadingDirection::LeftToRight,
    );
    let d12_ver = verify_signature_imposition_table(SignatureFoldScheme::Duodecimo12, &d12);
    assert!(d12_ver.all_pages_present_once);
    assert!(d12_ver.leafmate_pairing_valid);
    assert!(d12_ver.rotation_parity_valid);

    // French-Fold single-sided 4pp: prints all 4 pages on FRONT ONLY (back is None!), top row 180°
    let pages4 = make_a4_pages(4);
    let refs4: Vec<Option<&LogicalPageInput>> = pages4.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Portrait);
    let margins = HardwareMargins::standard_laser();
    let ff_cfg = BookletConfig::french_fold();
    let out_ff = SignatureBookletEngine::new()
        .impose(&ff_cfg, a3_w, a3_h, &margins, DuplexMode::Simplex, &refs4)
        .expect("french fold");
    assert_eq!(out_ff.sheets.len(), 1);
    assert!(out_ff.sheets[0].back.is_none());
    assert_eq!(out_ff.sheets[0].front.placements.len(), 4);
    // Verify top row has 180° rotation and bottom row has 0°
    let top_rots: Vec<f64> = out_ff.sheets[0]
        .front
        .placements
        .iter()
        .filter(|p| p.grid_row == 0)
        .map(|p| p.rotation_deg)
        .collect();
    assert_eq!(top_rots, vec![180.0, 180.0]);
    assert!(out_ff.sheets[0].validate_scenes());
}

#[test]
fn test_booklet_exact_creep_compensation_math_and_spine_report() {
    // 20-page Saddle-Stitch = 5 nested sheets (depths 0, 1, 2, 3, 4) on 120 µm stock!
    let pages20 = make_a4_pages(20);
    let refs20: Vec<Option<&LogicalPageInput>> = pages20.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Landscape);
    let margins = HardwareMargins::standard_laser();

    let cfg = BookletConfig {
        binding_style: BookletBindingStyle::SaddleStitch,
        creep: CreepConfig {
            paper_thickness_um: 120.0,
            cover_thickness_um: 250.0,
            creep_multiplier: 1.0,
            method: CreepCompensationMethod::InwardShift,
            model: CreepModel::LinearDepth,
            max_creep_mm: 6.0,
            saddle_stitch_max_spine_mm: 4.5,
        },
        ..BookletConfig::default()
    };

    let out = SignatureBookletEngine::new()
        .impose(
            &cfg,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::DuplexShortEdge,
            &refs20,
        )
        .expect("20pp creep booklet");

    assert_eq!(out.spine_report.per_sheet_creep.len(), 5);
    // Exact linear creep: depth * 120 µm => 0, 120, 240, 360, 480 µm!
    for (depth, metrics) in out.spine_report.per_sheet_creep.iter().enumerate() {
        let expected_um = (depth as f64) * 120.0;
        assert!((metrics.creep_um - expected_um).abs() < 1e-6);
        assert!((metrics.creep_mm - expected_um * 0.001).abs() < 1e-9);
    }

    // Verify inward shift polarity on innermost sheet (depth 4, creep_px > 0):
    // Left-of-spine verso shifts +creep_px (inward right), Right-of-spine recto shifts -creep_px (inward left)!
    let inner_front = &out.sheets[4].front.placements;
    assert!(inner_front[0].creep_shift_px > 0.0);
    assert!(inner_front[1].creep_shift_px < 0.0);
    assert!((inner_front[0].creep_shift_px + inner_front[1].creep_shift_px).abs() < 1e-6);

    // CenteredSplit distributes creep symmetrically around depth 2: [-240, -120, 0, +120, +240] µm
    let split_cfg = CreepConfig {
        paper_thickness_um: 120.0,
        method: CreepCompensationMethod::CenteredSplit,
        ..CreepConfig::default()
    };
    assert!((split_cfg.compute_sheet_creep_um(0, 4) + 240.0).abs() < 1e-6);
    assert!((split_cfg.compute_sheet_creep_um(2, 4)).abs() < 1e-6);
    assert!((split_cfg.compute_sheet_creep_um(4, 4) - 240.0).abs() < 1e-6);

    // Thick 96-page saddle-stitch triggers SaddleStitchThicknessWarning
    let (rec_style, _, _) = recommend_booklet_binding(96, 120.0);
    assert_eq!(rec_style, BookletBindingStyle::PerfectBind);
}

#[test]
fn test_booklet_duplex_short_vs_long_edge_flip_marks_and_scene_validation() {
    let pages8 = make_a4_pages(8);
    let refs8: Vec<Option<&LogicalPageInput>> = pages8.iter().map(Some).collect();
    let (a3_w, a3_h) = PaperStock::IsoA3.dimensions_px(PaperOrientation::Landscape);
    let margins = HardwareMargins::standard_laser();
    let cfg = BookletConfig::saddle_stitch(104.0);

    // Landscape press sheet + DuplexLongEdge => back side requires 180° tumble flip!
    let out_long = SignatureBookletEngine::new()
        .impose(
            &cfg,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::DuplexLongEdge,
            &refs8,
        )
        .expect("duplex long edge");
    assert!(out_long.sheets[0].back.as_ref().unwrap().duplex_180_flipped);
    assert!(out_long.sheets[0].front.marks_emitted > 0);
    assert!(out_long.sheets.iter().all(PhysicalSheet::validate_scenes));

    // Landscape press sheet + DuplexShortEdge => back side stays upright (book folds along short edge)!
    let out_short = SignatureBookletEngine::new()
        .impose(
            &cfg,
            a3_w,
            a3_h,
            &margins,
            DuplexMode::DuplexShortEdge,
            &refs8,
        )
        .expect("duplex short edge");
    assert!(
        !out_short.sheets[0]
            .back
            .as_ref()
            .unwrap()
            .duplex_180_flipped
    );
    assert!(out_short.sheets.iter().all(PhysicalSheet::validate_scenes));
}

#[test]
fn test_booklet_cover_spread_dieline_mixed_signature_dp_and_hardcover_plan() {
    // Mixed-signature DP split: 76 pages -> 4×16pp + 1×8pp + 1×4pp = 76pp (0 wasted blanks!)
    // And the smallest thin 4pp insert MUST be placed in penultimate position (index 4 of 6)!
    let mixed = plan_optimal_signature_split(
        76,
        &[
            SignatureFoldScheme::Octavo16,
            SignatureFoldScheme::Quarto8,
            SignatureFoldScheme::Folio4,
        ],
    );
    assert_eq!(mixed.padded_pages, 76);
    assert_eq!(mixed.wasted_blanks, 0);
    assert_eq!(mixed.total_press_sheets, 6);
    assert!(mixed.signatures.iter().any(|s| s.is_penultimate_insert));

    // Wrap-around cover spread & validated die-line SceneLayerTree
    let spine_report = SpineThicknessReport {
        binding_style: BookletBindingStyle::PerfectBind,
        fold_scheme: SignatureFoldScheme::Octavo16,
        total_logical_pages: 160,
        padded_total_pages: 160,
        padded_blank_pages: 0,
        signature_count: 10,
        total_press_sheets: 10,
        total_leaves: 80,
        text_block_thickness_mm: 8.64,
        total_spine_thickness_mm: 9.74,
        max_applied_creep_mm: 0.216,
        exceeds_saddle_stitch_limit: false,
        per_sheet_creep: Vec::new(),
    };
    let cover = compute_book_cover_spread(
        152.0,
        225.0,
        &spine_report,
        90.0,
        3.0,
        BookletReadingDirection::LeftToRight,
    );
    assert!((cover.total_flat_width_mm - (90.0 * 2.0 + 152.0 * 2.0 + 9.74)).abs() < 0.05);
    assert!(cover.back_flap_rect_mm.is_some());
    assert!(cover.front_flap_rect_mm.is_some());
    let dieline_scene = render_cover_spread_dieline_scene(&cover, "Clean-Room HWP Guide");
    assert!(validate_scene_tree(&dieline_scene, None).is_valid());

    // Hardcover case-bound blueprint & press plate efficiency optimizer
    let hc = plan_case_bound_book(&CaseBoundBookSpec::default());
    assert!(hc.spine_board_width_mm > hc.text_block_thickness_mm);
    assert!(hc.case_wrap_flat_width_mm > 320.0);

    let eff_short = recommend_press_printing_method(4, 250, 4);
    assert_eq!(eff_short.method, PressPrintingMethod::WorkAndTurn);
    let eff_perf = analyze_press_plate_efficiency(PressPrintingMethod::PerfectingPress, 8, 5000, 4);
    assert_eq!(eff_perf.press_passes_per_signature, 1);
}

#[test]
fn test_poster_tiling_percent_scaling_overlap_and_coverage_continuity() {
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let source = make_sample_page(1, 1, 1, a4_w, a4_h);
    let margins = HardwareMargins::standard_laser();

    // Scale 250% with 10mm glue overlap -> multi-sheet mosaic
    let cfg = PosterTileConfig::by_percent(250.0, 10.0);
    let out = PosterTilingEngine::new()
        .tile_page(&cfg, a4_w, a4_h, &margins, &source, 0)
        .expect("250% poster tiling");

    assert!(out.assembly_plan.cols >= 3);
    assert!(out.assembly_plan.rows >= 3);
    assert!((out.assembly_plan.overlap_x_mm - 10.0).abs() < 0.05);
    assert!((out.assembly_plan.scale_x - 2.5).abs() < 1e-6);
    assert!(out.assembly_sheet.is_some());

    // Mathematical coverage continuity + seam crosshair alignment + SceneLayerTree validation!
    let ver = verify_poster_tile_coverage(&out, source.width_px, source.height_px);
    assert!(ver.covers_full_source_width);
    assert!(ver.covers_full_source_height);
    assert!(ver.all_horizontal_seams_aligned);
    assert!(ver.all_vertical_seams_aligned);
    assert!(ver.max_seam_crosshair_error_mm < 0.01);
    assert!(ver.all_tile_scenes_valid);
    assert!(ver.verified_horizontal_seams > 0);
    assert!(ver.verified_vertical_seams > 0);
}

#[test]
fn test_poster_tiling_target_grid_3x2_and_4x3_centering_and_crosshairs() {
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Landscape);
    let source = make_sample_page(1, 1, 1, a4_w, a4_h);
    let margins = HardwareMargins::uniform_mm(5.0);

    // Exact 3×2 mosaic with BalancedSplit overlap & RowColCoordinates labels
    let cfg32 = PosterTileConfig {
        scale_mode: PosterScaleMode::TargetGrid {
            cols: 3,
            rows: 2,
            preserve_aspect: true,
        },
        overlap_x_mm: 12.0,
        overlap_y_mm: 12.0,
        overlap_style: OverlapStyle::BalancedSplit,
        centering: TileCenteringMode::CenterOnGrid,
        label_style: TileLabelStyle::RowColCoordinates,
        ..PosterTileConfig::default()
    };
    let out32 = PosterTilingEngine::new()
        .tile_page(&cfg32, a4_w, a4_h, &margins, &source, 0)
        .expect("3x2 poster");
    assert_eq!(out32.assembly_plan.cols, 3);
    assert_eq!(out32.assembly_plan.rows, 2);
    assert_eq!(out32.sheets.len(), 6);
    assert_eq!(out32.tile_specs[0].label, "(Row 1, Col 1)");
    assert_eq!(out32.tile_specs[5].label, "(Row 2, Col 3)");
    // Center tile (Row 1, Col 2) must have crosshairs and both left & right neighbors!
    assert_eq!(out32.tile_specs[1].neighbors.left.as_deref(), Some("R1C1"));
    assert_eq!(out32.tile_specs[1].neighbors.right.as_deref(), Some("R1C3"));
    assert!(!out32.tile_specs[1].crosshairs.is_empty());

    let ver32 = verify_poster_tile_coverage(&out32, source.width_px, source.height_px);
    assert!(ver32.all_horizontal_seams_aligned);
    assert!(ver32.all_vertical_seams_aligned);
    assert!(ver32.all_tile_scenes_valid);

    // Panoramic 4×1 horizontal banner helper
    let banner_cfg = build_panoramic_banner_config(4, 10.0);
    let out_banner = PosterTilingEngine::new()
        .tile_page(&banner_cfg, a4_w, a4_h, &margins, &source, 0)
        .expect("4x1 banner");
    assert_eq!(out_banner.assembly_plan.cols, 4);
    assert_eq!(out_banner.assembly_plan.rows, 1);
    assert!(out_banner.sheets.iter().all(PhysicalSheet::validate_scenes));
}

#[test]
fn test_poster_tiling_minimize_sheet_count_empty_skip_and_cover_map_validation() {
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    // Wide panoramic org chart (600 × 150 mm)
    let chart = make_sample_page(1, 1, 1, mm_to_px(600.0), mm_to_px(150.0));
    let margins = HardwareMargins::uniform_mm(5.0);

    let cfg_min = PosterTileConfig {
        scale_mode: PosterScaleMode::ScalePercent { percent: 100.0 },
        overlap_x_mm: 10.0,
        overlap_y_mm: 10.0,
        centering: TileCenteringMode::MinimizeSheetCount,
        empty_tile_policy: EmptyTilePolicy::SkipCompletelyBlankTiles,
        emit_cover_assembly_map_sheet: true,
        emit_corner_mini_map: true,
        ..PosterTileConfig::default()
    };
    let out = PosterTilingEngine::new()
        .tile_page(&cfg_min, a4_w, a4_h, &margins, &chart, 0)
        .expect("minimized poster");
    // Landscape A4 tiles span 600mm width in 3 sheets instead of 4 portrait sheets!
    assert_eq!(
        out.assembly_plan.tile_orientation,
        PaperOrientation::Landscape
    );
    assert_eq!(out.assembly_plan.rows, 1);
    assert!(out.assembly_plan.printed_tiles <= 3);

    let cover = out
        .assembly_sheet
        .as_ref()
        .expect("cover assembly key sheet");
    assert!(validate_scene_tree(&cover.front.scene, None).is_valid());

    let mat = estimate_poster_materials(&out.assembly_plan, true);
    assert_eq!(
        mat.total_sheets_including_map,
        out.assembly_plan.printed_tiles + 1
    );
    assert!(mat.total_tape_length_meters > 0.0);
}

#[test]
fn test_poster_coordinate_mapper_seam_avoidance_and_roll_plotter_nesting() {
    let (a4_w, a4_h) = PaperStock::IsoA4.dimensions_px(PaperOrientation::Portrait);
    let source = make_sample_page(1, 1, 1, a4_w, a4_h);
    let margins = HardwareMargins::standard_laser();

    let cfg = PosterTileConfig::by_percent(200.0, 10.0);
    let out = PosterTilingEngine::new()
        .tile_page(&cfg, a4_w, a4_h, &margins, &source, 0)
        .expect("200% poster");

    // Map center of source artwork into tiles, then invert back and verify round-trip precision!
    let hits = PosterCoordinateMapper::source_to_tiles(
        &out.tile_specs,
        source.width_px * 0.5,
        source.height_px * 0.5,
    );
    assert!(!hits.is_empty());
    let first_hit = &hits[0];
    let spec = &out.tile_specs[first_hit.tile_index];
    let (inv_x, inv_y) =
        PosterCoordinateMapper::tile_to_source(spec, first_hit.sheet_x_px, first_hit.sheet_y_px)
            .expect("invertible tile transform");
    assert!((inv_x - source.width_px * 0.5).abs() < 0.05);
    assert!((inv_y - source.height_px * 0.5).abs() < 0.05);

    // Seam avoidance analyzer protecting a centered logo/QR code
    let protected = vec![ProtectedRegionPx {
        label: "Executive QR Code".to_string(),
        rect_px: make_rect(source.width_px * 0.45, source.height_px * 0.45, 45.0, 45.0),
        importance_weight: 5.0,
    }];
    let seam_report = analyze_seam_avoidance(&out.assembly_plan, &protected, 16);
    assert!(seam_report.optimized_penalty <= seam_report.baseline_penalty + 1e-6);

    // Wide-format 36-inch roll plotter nesting (841×1189mm ISO A0 fits in 1 strip with zero tiling!)
    let roll_plan = plan_roll_plotter_layout(841.0, 1189.0, RollPlotterSpec::roll_36_inch());
    assert_eq!(roll_plan.strip_count, 1);
    assert!(!roll_plan.requires_tiling);
    assert!(roll_plan.media_utilization_percent > 80.0);
}

#[test]
fn test_print_engine_pro_standard_1up_marks_watermark_color_mode_and_collation() {
    let pages = make_a4_pages(3);
    let engine = PrintEnginePro::new();

    // Collated 2 copies with commercial press marks, watermark, grayscale, and face-up reverse tray!
    let cfg = PrintJobConfig {
        job_name: "Annual Board Report".to_string(),
        paper_stock: PaperStock::IsoA4,
        orientation: PaperOrientation::Portrait,
        duplex: DuplexMode::DuplexLongEdge,
        collation: CollationMode::SetSeparator,
        copies: 2,
        tray_order: TrayOutputOrder::FaceUpReverse,
        page_range: "all".to_string(),
        imposition: ImpositionMode::Standard1Up,
        color_mode: ColorManagementMode::GrayscaleLuminance,
        print_marks: PrintMarksConfig::commercial_press(),
        watermark: Some(WatermarkStampConfig::confidential("CONFIDENTIAL / 대외비")),
        ..PrintJobConfig::default()
    };

    let plan = engine.plan_and_compose(&cfg, &pages).expect("print plan");
    // 3 pages duplex = 2 sheets per copy * 2 copies + 1 separator sheet = 5 physical sheets!
    assert_eq!(plan.summary.unique_sheets_per_copy, 2);
    assert_eq!(plan.summary.total_physical_sheets, 5);
    assert!(plan.sheets[2].is_separator_sheet);
    assert!(plan.stack_verification.matches_reading_order);
    assert!(plan.preflight.passed);
    assert!(plan.all_scenes_valid());
    assert!(plan.cost_estimate.total_cost > 0.0);

    // Verify Uncollated collation interleaves copies per sheet: (s0 c0, s0 c1, s1 c0, s1 c1)
    let mut cfg_un = cfg;
    cfg_un.collation = CollationMode::Uncollated;
    let plan_un = engine
        .plan_and_compose(&cfg_un, &pages)
        .expect("uncollated");
    assert_eq!(plan_un.sheets.len(), 4);
    assert_eq!(plan_un.sheets[0].copy_index, 0);
    assert_eq!(plan_un.sheets[1].copy_index, 1);
    assert_eq!(plan_un.sheets[2].copy_index, 0);
    assert_eq!(plan_un.sheets[3].copy_index, 1);
    assert!(plan_un.all_scenes_valid());
}

#[test]
fn test_print_engine_pro_step_repeat_printer_trays_spool_queue_and_serde_roundtrip() {
    // Business card (90×50 mm) Step-and-Repeat auto-packed onto A4 sheet!
    let card_w = mm_to_px(90.0);
    let card_h = mm_to_px(50.0);
    let card_page = make_sample_page(1, 1, 1, card_w, card_h);
    let engine = PrintEnginePro::new();

    let cfg_sr = PrintJobConfig::default()
        .with_media(PaperStock::IsoA4, PaperOrientation::Portrait)
        .with_imposition(ImpositionMode::StepAndRepeat(StepRepeatConfig::default()));
    let plan_sr = engine
        .plan_and_compose(&cfg_sr, std::slice::from_ref(&card_page))
        .expect("step and repeat");
    assert_eq!(plan_sr.sheets.len(), 1);
    // 90×50mm cards auto-pack at least 10 cards on an A4 sheet (2×5)!
    assert!(plan_sr.sheets[0].front.placements.len() >= 10);
    assert!(plan_sr.all_scenes_valid());

    // PrinterProfile enterprise MFP media-tray auto-selection
    let mfp = PrinterProfile::enterprise_office_mfp("Hancom Office MFP-9000");
    let tray_a4 = mfp
        .select_best_tray(&cfg_sr, 10)
        .expect("should match A4 cassette");
    assert_eq!(tray_a4.tray_id, "tray-1");
    assert!(tray_a4.exact_stock_match);
    assert!(tray_a4.has_sufficient_paper);

    let cfg_singuk = PrintJobConfig::default()
        .with_media(PaperStock::KoreanSingukPan, PaperOrientation::Portrait);
    let tray_sg = mfp
        .select_best_tray(&cfg_singuk, 5)
        .expect("should match bypass tray");
    assert_eq!(tray_sg.tray_id, "bypass");

    // Multi-job PrintSpoolQueue priority scheduling & stock batching
    let cfg_a3 = PrintJobConfig::default()
        .with_media(PaperStock::IsoA3, PaperOrientation::Landscape)
        .with_imposition(ImpositionMode::Booklet(BookletConfig::saddle_stitch(100.0)));
    let a4_pages = make_a4_pages(8);
    let plan_a3 = engine
        .plan_and_compose(&cfg_a3, &a4_pages)
        .expect("a3 booklet");

    let mut queue = PrintSpoolQueue::new();
    let j1 = queue.enqueue(SpoolJobPriority::Normal, &plan_sr);
    let j2 = queue.enqueue(SpoolJobPriority::Urgent, &plan_a3);
    let sched = queue.prioritized_schedule();
    assert_eq!(sched[0].job_id, j2);
    assert_eq!(sched[1].job_id, j1);
    let groups = queue.group_by_paper_stock();
    assert_eq!(groups.len(), 2);
    assert_eq!(
        queue.total_queued_sheets(),
        plan_sr.summary.total_physical_sheets + plan_a3.summary.total_physical_sheets
    );

    // Deterministic serde JSON round-trip of PrintJobConfig & PrintSheetPlan
    let cfg_json = serde_json::to_string(&cfg_a3).expect("serialize config");
    let cfg_back: PrintJobConfig = serde_json::from_str(&cfg_json).expect("deserialize config");
    assert_eq!(cfg_back.paper_stock, cfg_a3.paper_stock);

    let plan_json = serde_json::to_string(&plan_a3).expect("serialize plan");
    let plan_back: PrintSheetPlan = serde_json::from_str(&plan_json).expect("deserialize plan");
    assert_eq!(plan_back.summary, plan_a3.summary);
    assert!(plan_back.all_scenes_valid());
}

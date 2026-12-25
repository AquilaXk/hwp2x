//! Comprehensive unit test suite for `renderer::hancom_rules::compat_matrix`.
//!
//! Covers all 11 `HancomEngineVersion` bitflag presets, automatic document version detection,
//! `LayoutCompatibility` bridging, deterministic `i32` HWPUNIT rounding & half-leading,
//! 4-mode line spacing across HWP 2007 / 2014 / 2024, Hangul/Latin baseline mixing,
//! `snap_to_grid` + superscript interaction, empty-paragraph height rules, `LineSeg` parity,
//! `AutoTabLeft`/`AutoTabRight`/custom tab alignment, phase-quantized tab leaders, hanging
//! indent & list offsets, HWP5 vs HWPX 2× margin normalization, table border collapse
//! precedence, double/triple-line seam offsets, diagonal clearance & nested-table clamping,
//! `treat_as_char` baseline shifts, footnote separators, header/footer overlap, legacy Hancom
//! font metric matrix, synthetic bold/oblique factors, and cross-version `CompatReport` diffing.

use super::*;
use crate::model::{
    BorderEdge, BorderFill, BorderLineKind, BorderLineStyle, CharShape, CompatibleDocument,
    CompatibleTargetProgram, DiagonalShape, DiagonalSpec, Document, DocumentFormat,
    DocumentLossless, DocumentVersion, FontFace, FontType, FootnoteObject, FootnoteShape,
    HeadingKind, HwpUnitCharProvenance, InlineControl, LayoutCompatibility, LineSeg,
    LineSpacingKind, NumberFormat, NumberingLevel, PageDef, ParaShape, Paragraph, RichBorderEdge,
    Run, ScriptGroup, SeparatorLength, TabAlign, TabDef, TabStop, Table, TextOffsetType,
};
use crate::renderer::layout_v2::compat::CompatFlags;
use crate::units::{ColorRef, HwpUnit, Margins};

#[test]
fn test_quirk_flags_presets_and_bit_operations() {
    for &ver in &HancomEngineVersion::ALL {
        let flags = ver.default_quirks();
        assert!(
            !flags.is_empty(),
            "Engine version {ver} must have non-empty quirk preset"
        );
        assert_eq!(
            flags.flag_names().len() as u32,
            flags.count(),
            "flag_names length must equal popcount for {ver}"
        );
        assert!(!ver.display_name().is_empty());
    }

    let q_2007 = HancomEngineVersion::Hwp2007.default_quirks();
    assert!(q_2007.contains(QuirkFlags::LEGACY_1EM_LINE_HEIGHT));
    assert!(q_2007.contains(QuirkFlags::SEPARATE_CJK_LATIN_BASELINE));
    assert!(q_2007.contains(QuirkFlags::LEGACY_HALF_LEADING_FLOOR));
    assert!(q_2007.contains(QuirkFlags::LEGACY_TABLE_BORDER_PRECEDENCE));
    assert!(q_2007.contains(QuirkFlags::HEADER_FOOTER_OVERLAPS_BODY));
    assert!(q_2007.contains(QuirkFlags::SYNTHETIC_OBLIQUE_SHEAR_LEGACY));
    assert!(!q_2007.contains(QuirkFlags::FONT_METRIC_LINE_HEIGHT));
    assert!(!q_2007.contains(QuirkFlags::HEADER_FOOTER_PUSHES_BODY));
    assert!(!q_2007.contains(QuirkFlags::HAMCHOROM_METRIC_PROFILE));

    let q_2014 = HancomEngineVersion::Hwp2014.default_quirks();
    let q_2024 = HancomEngineVersion::Hwp2024.default_quirks();
    assert!(q_2014.contains(QuirkFlags::FONT_METRIC_LINE_HEIGHT));
    assert!(q_2014.contains(QuirkFlags::SNAP_TO_GRID_IGNORES_SUPERSCRIPT));
    assert!(q_2014.contains(QuirkFlags::TABLE_OUTER_BORDER_WINS_PERIMETER));
    assert!(q_2014.contains(QuirkFlags::HEADER_FOOTER_PUSHES_BODY));
    assert!(q_2014.contains(QuirkFlags::HAMCHOROM_METRIC_PROFILE));
    assert!(!q_2014.contains(QuirkFlags::LEGACY_1EM_LINE_HEIGHT));
    assert!(q_2024.contains(QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS));
    assert!(q_2024.contains(QuirkFlags::USE_FONT_SPACE_BY_DEFAULT));

    let q_ks = HancomEngineVersion::HwpxKsX6101.default_quirks();
    assert!(q_ks.contains(QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS));
    assert!(q_ks.contains(QuirkFlags::USE_FONT_SPACE_BY_DEFAULT));

    // Bitwise algebra invariants
    let union = q_2007 | q_2024;
    let inter = q_2007 & q_2024;
    let sym = q_2007 ^ q_2024;
    assert_eq!(union, inter | sym);
    assert_eq!(sym, q_2007.difference(q_2024) | q_2024.difference(q_2007));
    assert_eq!(q_2007.symmetric_difference(q_2024), sym);
}

#[test]
fn test_detect_version_profile_across_formats_and_fonts() {
    // 1. HWP 3.x -> Hwp97
    let mut doc_hwp3 = Document::new_blank();
    doc_hwp3.format = DocumentFormat::Hwp3;
    doc_hwp3.version = DocumentVersion {
        major: 3,
        minor: 0,
        build: 0,
        revision: 0,
    };
    let p_97 = detect_version_profile(&doc_hwp3);
    assert_eq!(p_97.engine_version, HancomEngineVersion::Hwp97);
    assert!(p_97.has_quirk(QuirkFlags::HFT_BITMAP_METRIC_ROUNDING));

    // 2. HWP 5.0.2.5 + 바탕 -> Hwp2007
    let mut doc_2007 = Document::new_blank();
    doc_2007.format = DocumentFormat::Hwp5;
    doc_2007.version = DocumentVersion {
        major: 5,
        minor: 0,
        build: 2,
        revision: 5,
    };
    doc_2007.doc_info.fonts = vec![FontFace::new(0, "바탕"), FontFace::new(1, "신명조")];
    let p_2007 = detect_version_profile(&doc_2007);
    assert_eq!(p_2007.engine_version, HancomEngineVersion::Hwp2007);
    assert!(p_2007.has_quirk(QuirkFlags::LEGACY_1EM_LINE_HEIGHT));
    assert_eq!(p_2007.default_body_font, "바탕");

    // 3. HWP 5.0.5.0 + 함초롬바탕 -> Hwp2014
    let mut doc_2014 = Document::new_blank();
    doc_2014.format = DocumentFormat::Hwp5;
    doc_2014.version = DocumentVersion {
        major: 5,
        minor: 0,
        build: 5,
        revision: 0,
    };
    doc_2014.doc_info.fonts = vec![FontFace::new(0, "함초롬바탕")];
    let p_2014 = detect_version_profile(&doc_2014);
    assert_eq!(p_2014.engine_version, HancomEngineVersion::Hwp2014);
    assert!(p_2014.has_quirk(QuirkFlags::FONT_METRIC_LINE_HEIGHT));

    // 4. HWPX 1.2 -> HwpxKsX6101
    let mut doc_hwpx = Document::new_blank();
    doc_hwpx.format = DocumentFormat::Hwpx;
    doc_hwpx.version = DocumentVersion {
        major: 1,
        minor: 2,
        build: 0,
        revision: 0,
    };
    let p_hwpx = detect_version_profile(&doc_hwpx);
    assert_eq!(p_hwpx.engine_version, HancomEngineVersion::HwpxKsX6101);
    assert!(p_hwpx.has_quirk(QuirkFlags::HWPX_DOUBLE_MARGIN_UNITS));

    // 5. HFT font emits diagnostic & enables bitmap metric rounding
    let mut hft_face = FontFace::new(0, "신명조");
    hft_face.font_type = FontType::Hft;
    doc_2014.doc_info.fonts.push(hft_face);
    let p_hft = detect_version_profile(&doc_2014);
    assert!(p_hft.has_quirk(QuirkFlags::HFT_BITMAP_METRIC_ROUNDING));
    assert!(
        p_hft
            .diagnostics
            .iter()
            .any(|d| d.code == "COMPAT_HFT_FONT")
    );

    // 6. DocumentLossless with explicit HWPTAG_COMPATIBLE_DOCUMENT target overrides version
    let mut lossless = DocumentLossless::from_document(doc_2014);
    lossless.doc_info_ext.compatible_document = Some(CompatibleDocument {
        target_program: CompatibleTargetProgram::Hwp2007,
        layout_compatibility: None,
        raw_data: None,
    });
    let p_override = CompatProfile::from_lossless(&lossless);
    assert_eq!(p_override.engine_version, HancomEngineVersion::Hwp2007);
    assert_eq!(p_override.confidence_percent, 98);
}

#[test]
fn test_layout_compatibility_bridge_roundtrip() {
    let cf_2024 = HancomEngineVersion::Hwp2024.default_compat_flags();
    assert_ne!(
        cf_2024.char_flags & CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT,
        0
    );
    assert_ne!(
        cf_2024.para_flags & CompatFlags::PARA_ADJUST_HEADER_FOOTER_OVERLAP,
        0
    );

    let lc = LayoutCompatibility {
        char_flags: CompatFlags::CHAR_ADJUST_LINEHEIGHT_TO_FONT
            | CompatFlags::CHAR_EXCLUDE_OVERHANG_FROM_LINEHEIGHT,
        para_flags: CompatFlags::PARA_ADJUST_SPACING_AT_TOP_OF_PAGE,
        object_flags: CompatFlags::OBJ_ADJUST_BASELINE_TO_BOTTOM,
        table_flags: CompatFlags::TABLE_LEGACY_BORDER_PRIORITY,
        footnote_flags: CompatFlags::FOOTNOTE_DO_NOT_SPLIT,
    };

    let overlaid = QuirkFlags::from_layout_compatibility(lc, HancomEngineVersion::Hwp2007);
    assert!(overlaid.contains(QuirkFlags::FONT_METRIC_LINE_HEIGHT));
    assert!(!overlaid.contains(QuirkFlags::LEGACY_1EM_LINE_HEIGHT));
    assert!(overlaid.contains(QuirkFlags::SNAP_TO_GRID_IGNORES_SUPERSCRIPT));
    assert!(overlaid.contains(QuirkFlags::TOP_OF_PAGE_COLLAPSES_SPACE_BEFORE));
    assert!(overlaid.contains(QuirkFlags::LEGACY_TABLE_BORDER_PRECEDENCE));
    assert!(overlaid.contains(QuirkFlags::FOOTNOTE_ATOMIC_NO_SPLIT));

    let back_cf = overlaid.to_compat_flags();
    assert_ne!(
        back_cf.table_flags & CompatFlags::TABLE_LEGACY_BORDER_PRIORITY,
        0
    );
    assert_ne!(
        back_cf.footnote_flags & CompatFlags::FOOTNOTE_DO_NOT_SPLIT,
        0
    );
}

#[test]
fn test_deterministic_hwpunit_rounding_and_half_leading() {
    // Round half away from zero
    assert_eq!(round_div_i64(5, 2), 3);
    assert_eq!(round_div_i64(-5, 2), -3);
    assert_eq!(round_div_i64(4, 2), 2);
    assert_eq!(round_div_i64(7, -2), -4);
    assert_eq!(round_div_i64(123, 0), 0);

    assert_eq!(scale_permille(1000, 880), 880);
    assert_eq!(scale_permille(1001, 500), 501);

    let q_2007 = HancomEngineVersion::Hwp2007.default_quirks();
    let q_2024 = HancomEngineVersion::Hwp2024.default_quirks();

    // Positive odd leading (+5 HWPUNIT): HWP 2007 floors top (2/3), HWP 2024 biases top (3/2)
    let split_07 = distribute_half_leading(5, q_2007);
    let split_24 = distribute_half_leading(5, q_2024);
    assert_eq!(split_07.top_leading, HwpUnit::new(2));
    assert_eq!(split_07.bottom_leading, HwpUnit::new(3));
    assert_eq!(
        split_07.top_leading + split_07.bottom_leading,
        split_07.total_leading
    );
    assert_eq!(split_24.top_leading, HwpUnit::new(3));
    assert_eq!(split_24.bottom_leading, HwpUnit::new(2));
    assert_eq!(
        split_24.top_leading + split_24.bottom_leading,
        split_24.total_leading
    );

    // Even leading (+600): identical 300/300
    assert_eq!(distribute_half_leading(600, q_2007).top_leading.raw(), 300);
    assert_eq!(distribute_half_leading(600, q_2024).top_leading.raw(), 300);

    // Negative odd leading (-5): invariant top + bottom == total holds strictly
    let neg_07 = distribute_half_leading(-5, q_2007);
    let neg_24 = distribute_half_leading(-5, q_2024);
    assert_eq!(neg_07.top_leading.raw() + neg_07.bottom_leading.raw(), -5);
    assert_eq!(neg_24.top_leading.raw() + neg_24.bottom_leading.raw(), -5);
    assert_eq!(neg_07.top_leading.raw(), -3);
    assert_eq!(neg_24.top_leading.raw(), -2);
}

#[test]
fn test_line_height_modes_hwp2007_vs_hwp2014_vs_hwp2024() {
    let p_2007 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_2014 = CompatProfile::for_version(HancomEngineVersion::Hwp2014);
    let p_2024 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    // 1. Percent 160% on 10pt Hangul
    let req_pct = LineMetricRequest {
        runs: vec![InlineRunMetricInput::text(
            HwpUnit::new(1000),
            ScriptGroup::Hangul,
        )],
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value: 160,
        ..LineMetricRequest::default()
    };
    let sol_07 = solve_line_metrics(&req_pct, &p_2007);
    let sol_14 = solve_line_metrics(&req_pct, &p_2014);
    let sol_24 = solve_line_metrics(&req_pct, &p_2024);

    // HWP 2007: 1000 * 160% = 1600 HWPUNIT (16.0pt)
    assert_eq!(sol_07.line_height, HwpUnit::new(1600));
    assert_eq!(sol_07.max_ascent, HwpUnit::new(850));
    assert_eq!(sol_07.max_descent, HwpUnit::new(150));

    // HWP 2014 / 2024: 함초롬바탕 (880 + 120 + 150 = 1150) * 160% = 1840 HWPUNIT (18.4pt)
    assert_eq!(sol_14.line_height, HwpUnit::new(1840));
    assert_eq!(sol_24.line_height, HwpUnit::new(1840));
    assert_eq!(sol_14.max_ascent, HwpUnit::new(880));
    assert_eq!(sol_14.max_descent, HwpUnit::new(120));

    // 2. Tight Fixed 8pt (800 HWPUNIT) on 10pt text
    let req_fixed = LineMetricRequest {
        runs: vec![InlineRunMetricInput::text(
            HwpUnit::new(1000),
            ScriptGroup::Hangul,
        )],
        line_spacing_kind: LineSpacingKind::Fixed,
        line_spacing_value: 800,
        ..LineMetricRequest::default()
    };
    let fx_07 = solve_line_metrics(&req_fixed, &p_2007);
    let fx_24 = solve_line_metrics(&req_fixed, &p_2024);
    assert_eq!(fx_07.line_height, HwpUnit::new(800));
    assert_eq!(fx_24.line_height, HwpUnit::new(800));
    // HWP 2024 clamps baseline proportionally: round(880 * 800 / 1000) = 704
    assert_eq!(fx_24.baseline_distance, HwpUnit::new(704));
    // HWP 2007 uses raw half-leading: -100 + 850 = 750
    assert_eq!(fx_07.baseline_distance, HwpUnit::new(750));

    // 3. BetweenLines 400 HWPUNIT (4pt)
    let req_between = LineMetricRequest {
        runs: vec![InlineRunMetricInput::text(
            HwpUnit::new(1000),
            ScriptGroup::Hangul,
        )],
        line_spacing_kind: LineSpacingKind::BetweenLines,
        line_spacing_value: 400,
        ..LineMetricRequest::default()
    };
    assert_eq!(
        solve_line_metrics(&req_between, &p_2024).line_height,
        HwpUnit::new(1400)
    );

    // 4. AtLeast 1100 HWPUNIT: HWP 2007 yields 1100 (no lineGap), HWP 2014+ yields 1150 (with lineGap)
    let req_at_least = LineMetricRequest {
        runs: vec![InlineRunMetricInput::text(
            HwpUnit::new(1000),
            ScriptGroup::Hangul,
        )],
        line_spacing_kind: LineSpacingKind::AtLeast,
        line_spacing_value: 1100,
        ..LineMetricRequest::default()
    };
    assert_eq!(
        solve_line_metrics(&req_at_least, &p_2007).line_height,
        HwpUnit::new(1100)
    );
    assert_eq!(
        solve_line_metrics(&req_at_least, &p_2014).line_height,
        HwpUnit::new(1150)
    );
}

#[test]
fn test_hangul_latin_ascent_descent_mixing() {
    let q_07 = HancomEngineVersion::Hwp2007.default_quirks();
    let q_14 = HancomEngineVersion::Hwp2014.default_quirks();

    // Direct blend test: Latin descent 250 > CJK descent 150
    let (asc_07, desc_07) = blend_hangul_latin_metrics(850, 150, 800, 250, q_07);
    let (asc_14, desc_14) = blend_hangul_latin_metrics(850, 150, 800, 250, q_14);
    assert_eq!(asc_07, 850);
    assert_eq!(desc_07, 230); // 150 + 80% of 100 excess = 230
    assert_eq!(asc_14, 850);
    assert_eq!(desc_14, 250); // full envelope

    // Mixed run line solve
    let req = LineMetricRequest {
        runs: vec![
            InlineRunMetricInput::text(HwpUnit::new(1000), ScriptGroup::Hangul),
            InlineRunMetricInput::text(HwpUnit::new(1000), ScriptGroup::Latin),
        ],
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value: 160,
        ..LineMetricRequest::default()
    };
    let sol_07 = solve_line_metrics(
        &req,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2007),
    );
    let sol_14 = solve_line_metrics(
        &req,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2014),
    );
    assert_eq!(sol_07.dominant_script, ScriptLineRole::Mixed);
    assert_eq!(sol_14.dominant_script, ScriptLineRole::Mixed);
    assert_eq!(sol_07.run_placements.len(), 2);
    // In HWP 2007: CJK descent 150 vs Latin descent 200 -> damped to 150 + 40 = 190
    assert_eq!(sol_07.max_descent, HwpUnit::new(190));
}

#[test]
fn test_snap_to_grid_superscript_interaction() {
    let mut sup_run = InlineRunMetricInput::text(HwpUnit::new(1000), ScriptGroup::Hangul);
    sup_run.superscript = true;

    let req_07 = LineMetricRequest {
        runs: vec![
            InlineRunMetricInput::text(HwpUnit::new(1000), ScriptGroup::Hangul),
            sup_run,
        ],
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value: 160,
        snap_to_grid: true,
        line_grid_pitch: HwpUnit::new(1600),
        ..LineMetricRequest::default()
    };

    // HWP 2007: superscript expands text_height to 1010 -> line_height 1616 > 1600 -> jumps to 2 grid rows (3200)!
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let sol_07 = solve_line_metrics(&req_07, &p_07);
    assert!(sol_07.snapped_to_grid);
    assert_eq!(sol_07.grid_lines_consumed, 2);
    assert_eq!(sol_07.line_height, HwpUnit::new(3200));

    // With SNAP_TO_GRID_IGNORES_SUPERSCRIPT enabled, probe stays at unsuperscripted 1600 -> 1 grid row!
    let p_07_clamped = p_07.with_quirk(QuirkFlags::SNAP_TO_GRID_IGNORES_SUPERSCRIPT);
    let sol_07_clamped = solve_line_metrics(&req_07, &p_07_clamped);
    assert_eq!(sol_07_clamped.grid_lines_consumed, 1);
    assert_eq!(sol_07_clamped.line_height, HwpUnit::new(1600));

    // HWP 2024 with 18.5pt grid stays on 1 grid row despite superscript
    let mut req_24 = req_07.clone();
    req_24.line_grid_pitch = HwpUnit::new(1850);
    let sol_24 = solve_line_metrics(
        &req_24,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2024),
    );
    assert_eq!(sol_24.grid_lines_consumed, 1);
    assert_eq!(sol_24.line_height, HwpUnit::new(1850));

    // Table cells are exempted from document line_grid snapping
    req_24.in_table_cell = true;
    let sol_cell = solve_line_metrics(
        &req_24,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2024),
    );
    assert!(!sol_cell.snapped_to_grid);
    assert_eq!(sol_cell.grid_lines_consumed, 0);
}

#[test]
fn test_empty_paragraph_height_and_top_of_page_spacing() {
    let p_97 = CompatProfile::for_version(HancomEngineVersion::Hwp97);
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    // Table cell empty paragraph collapses percent > 100% in HWP 97
    let emp_97 = solve_empty_paragraph_height(
        HwpUnit::new(1000),
        LineSpacingKind::Percent,
        160,
        true,
        None,
        &p_97,
    );
    let emp_07 = solve_empty_paragraph_height(
        HwpUnit::new(1000),
        LineSpacingKind::Percent,
        160,
        true,
        None,
        &p_07,
    );
    let emp_24 = solve_empty_paragraph_height(
        HwpUnit::new(1000),
        LineSpacingKind::Percent,
        160,
        true,
        None,
        &p_24,
    );

    assert!(emp_97.was_empty_paragraph);
    assert_eq!(emp_97.line_height, HwpUnit::new(1000));
    assert_eq!(emp_07.line_height, HwpUnit::new(1600));
    assert_eq!(emp_24.line_height, HwpUnit::new(1840));

    // Top-of-page space_before collapse
    let req_top = LineMetricRequest {
        is_empty_paragraph: true,
        empty_para_base_size: HwpUnit::new(1000),
        at_page_or_column_top: true,
        space_before: HwpUnit::new(600),
        ..LineMetricRequest::default()
    };
    assert_eq!(
        solve_line_metrics(&req_top, &p_07).effective_space_before,
        HwpUnit::new(600)
    );
    assert_eq!(
        solve_line_metrics(&req_top, &p_24).effective_space_before,
        HwpUnit::ZERO
    );
}

#[test]
fn test_lineseg_delta_reconciliation() {
    let req = LineMetricRequest {
        runs: vec![InlineRunMetricInput::text(
            HwpUnit::new(1000),
            ScriptGroup::Hangul,
        )],
        line_spacing_kind: LineSpacingKind::Percent,
        line_spacing_value: 160,
        ..LineMetricRequest::default()
    };
    let sol_07 = solve_line_metrics(
        &req,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2007),
    );
    let sol_24 = solve_line_metrics(
        &req,
        &CompatProfile::for_version(HancomEngineVersion::Hwp2024),
    );

    let seg_07 = LineSeg {
        text_start_pos: 0,
        vpos: HwpUnit::ZERO,
        line_height: HwpUnit::new(1600),
        text_height: HwpUnit::new(1000),
        baseline_distance: HwpUnit::new(1150),
        line_spacing: HwpUnit::new(600),
        column_start_x: HwpUnit::ZERO,
        segment_width: HwpUnit::new(42_520),
        flags: LineSeg::FLAG_FIRST_LINE_OF_PARA | LineSeg::FLAG_LAST_LINE_OF_PARA,
    };

    let cmp_07 = compare_with_lineseg(&sol_07, &seg_07);
    assert!(cmp_07.exact_match);
    assert!(cmp_07.within_one_pt_tolerance);
    assert_eq!(cmp_07.line_height_delta, 0);

    let cmp_24 = compare_with_lineseg(&sol_24, &seg_07);
    assert!(!cmp_24.exact_match);
    assert!(!cmp_24.within_one_pt_tolerance);
    assert_eq!(cmp_24.line_height_delta, 240);
}

#[test]
fn test_tab_stops_auto_left_auto_right_and_default_grid() {
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    let ps = ParaShape {
        margin_left: HwpUnit::new(2000),
        indent: HwpUnit::new(-1000),
        ..ParaShape::default()
    };
    let content_w = HwpUnit::new(42_520);
    let hang = resolve_hanging_indent(&ps, content_w, None, HwpUnit::new(1000), &p_24);
    assert_eq!(hang.first_line_x, HwpUnit::new(1000));
    assert_eq!(hang.continuation_line_x, HwpUnit::new(2000));

    let tab_def = TabDef {
        id: 1,
        auto_tab_left: true,
        auto_tab_right: true,
        stops: vec![TabStop {
            position: HwpUnit::new(12_000),
            align: TabAlign::Center,
            leader: BorderLineKind::Dot,
        }],
    };

    // 1. AutoTabLeft at hanging indent (2000)
    let t1 = resolve_next_tab_stop(
        HwpUnit::new(1200),
        &tab_def,
        &hang,
        HwpUnit::new(4000),
        &p_24,
    );
    assert_eq!(t1.source, TabSourceKind::AutoTabLeft);
    assert_eq!(t1.target_x, HwpUnit::new(2000));

    // 2. Explicit stop at 12000
    let t2 = resolve_next_tab_stop(
        HwpUnit::new(2500),
        &tab_def,
        &hang,
        HwpUnit::new(4000),
        &p_24,
    );
    assert_eq!(t2.source, TabSourceKind::ExplicitStop);
    assert_eq!(t2.target_x, HwpUnit::new(12_000));
    assert_eq!(t2.align, TabAlign::Center);
    assert_eq!(t2.leader, BorderLineStyle::Dot);

    // 3. AutoTabRight at right margin edge (42520)
    let t3 = resolve_next_tab_stop(
        HwpUnit::new(15_000),
        &tab_def,
        &hang,
        HwpUnit::new(4000),
        &p_24,
    );
    assert_eq!(t3.source, TabSourceKind::AutoTabRight);
    assert_eq!(t3.target_x, content_w);
    assert_eq!(t3.align, TabAlign::Right);

    // 4. Default 40pt (4000) grid fallback when auto_tab_right is off
    let mut no_auto_right = tab_def.clone();
    no_auto_right.auto_tab_right = false;
    let t4 = resolve_next_tab_stop(
        HwpUnit::new(15_000),
        &no_auto_right,
        &hang,
        HwpUnit::new(4000),
        &p_24,
    );
    assert_eq!(t4.source, TabSourceKind::DefaultGrid);
    assert_eq!(t4.target_x, HwpUnit::new(16_000));

    // 5. Overflow past right margin: HWP 2007 clamps, HWP 2024 wraps to continuation_line_x
    let ov_07 = resolve_next_tab_stop(
        HwpUnit::new(41_000),
        &no_auto_right,
        &hang,
        HwpUnit::new(4000),
        &p_07,
    );
    let ov_24 = resolve_next_tab_stop(
        HwpUnit::new(41_000),
        &no_auto_right,
        &hang,
        HwpUnit::new(4000),
        &p_24,
    );
    assert!(!ov_07.wrapped_to_next_line);
    assert_eq!(ov_07.target_x, content_w);
    assert!(ov_24.wrapped_to_next_line);
    assert_eq!(ov_24.target_x, hang.continuation_line_x);
}

#[test]
fn test_tab_segment_alignment_left_right_center_decimal() {
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);
    let right_edge = HwpUnit::new(42_520);

    let mk_target = |start: i32, target: i32, align: TabAlign| ResolvedTabTarget {
        start_x: HwpUnit::new(start),
        target_x: HwpUnit::new(target),
        advance: HwpUnit::new(target - start),
        align,
        leader: BorderLineStyle::None,
        source: TabSourceKind::ExplicitStop,
        wrapped_to_next_line: false,
    };

    let left = align_tab_segment(
        &mk_target(2000, 10_000, TabAlign::Left),
        HwpUnit::new(3000),
        None,
        right_edge,
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(left.text_draw_x, HwpUnit::new(10_000));

    let right = align_tab_segment(
        &mk_target(2000, 20_000, TabAlign::Right),
        HwpUnit::new(3500),
        None,
        right_edge,
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(right.text_draw_x, HwpUnit::new(16_500));

    let center = align_tab_segment(
        &mk_target(2000, 20_000, TabAlign::Center),
        HwpUnit::new(3000),
        None,
        right_edge,
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(center.text_draw_x, HwpUnit::new(18_500));

    let decimal = align_tab_segment(
        &mk_target(2000, 25_000, TabAlign::Decimal),
        HwpUnit::new(4000),
        Some(HwpUnit::new(2200)),
        right_edge,
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(decimal.text_draw_x, HwpUnit::new(22_800));
    assert_eq!(decimal.decimal_anchor_offset, Some(HwpUnit::new(2200)));

    // Backward collision clamping against start_x
    let clamped = align_tab_segment(
        &mk_target(19_000, 20_000, TabAlign::Right),
        HwpUnit::new(5000),
        None,
        right_edge,
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(clamped.text_draw_x, HwpUnit::new(19_000));

    // Decimal separator detection across versions
    assert_eq!(find_decimal_split_index("12,345.67", p_24.quirks), Some(6));
    assert_eq!(find_decimal_split_index("123,45", p_24.quirks), Some(3));
    assert_eq!(find_decimal_split_index("123,45", p_07.quirks), None);
    assert_eq!(find_decimal_split_index("1,000", p_24.quirks), None);
}

#[test]
fn test_tab_leader_geometry_and_phase_quantization() {
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    // Two TOC lines ending at different X offsets should produce vertically aligned dot columns in HWP 2024
    let l1_24 = compute_leader_placement(
        HwpUnit::new(4100),
        HwpUnit::new(20_000),
        BorderLineStyle::Dot,
        HwpUnit::new(1000),
        &p_24,
    )
    .expect("Dot leader must be placed");
    let l2_24 = compute_leader_placement(
        HwpUnit::new(4350),
        HwpUnit::new(20_000),
        BorderLineStyle::Dot,
        HwpUnit::new(1000),
        &p_24,
    )
    .expect("Dot leader must be placed");

    assert!(l1_24.phase_quantized);
    assert!(l2_24.phase_quantized);
    assert_eq!(l1_24.pattern.glyph, '.');
    let pitch = l1_24.pattern.pitch_hwp.raw();
    assert!(pitch > 0);
    for pos in &l1_24.glyph_positions_x {
        assert_eq!(pos.raw().rem_euclid(pitch), 0);
    }
    // Every dot on line 2 must align with an identical X coordinate on line 1
    for pos in &l2_24.glyph_positions_x {
        assert!(
            l1_24.glyph_positions_x.contains(pos),
            "Quantized dot {} on line 2 must align with line 1",
            pos.raw()
        );
    }

    // HWP 2007 places dots relative to each run's end (not phase quantized)
    let l1_07 = compute_leader_placement(
        HwpUnit::new(4100),
        HwpUnit::new(20_000),
        BorderLineStyle::Dot,
        HwpUnit::new(1000),
        &p_07,
    )
    .expect("Dot leader must be placed");
    let l2_07 = compute_leader_placement(
        HwpUnit::new(4350),
        HwpUnit::new(20_000),
        BorderLineStyle::Dot,
        HwpUnit::new(1000),
        &p_07,
    )
    .expect("Dot leader must be placed");
    assert!(!l1_07.phase_quantized);
    assert_ne!(l1_07.glyph_positions_x[0], l2_07.glyph_positions_x[0]);
    assert!(
        !l1_07
            .glyph_positions_x
            .contains(&l2_07.glyph_positions_x[0])
    );

    // Solid underscore leader is a continuous vector rule with 2 endpoints
    let solid = compute_leader_placement(
        HwpUnit::new(4000),
        HwpUnit::new(18_000),
        BorderLineStyle::Solid,
        HwpUnit::new(1000),
        &p_24,
    )
    .expect("Solid leader must be placed");
    assert!(solid.pattern.is_continuous_rule);
    assert_eq!(solid.glyph_positions_x.len(), 2);

    // None style produces no leader
    assert!(
        compute_leader_placement(
            HwpUnit::new(4000),
            HwpUnit::new(18_000),
            BorderLineStyle::None,
            HwpUnit::new(1000),
            &p_24,
        )
        .is_none()
    );
}

#[test]
fn test_hanging_indent_list_interaction_and_hwp97_clamping() {
    let p_97 = CompatProfile::for_version(HancomEngineVersion::Hwp97);
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_14 = CompatProfile::for_version(HancomEngineVersion::Hwp2014);
    let cw = HwpUnit::new(42_520);

    // Negative outdent past x=0: clamped in HWP 97, preserved in HWP 2014
    let ps_outdent = ParaShape {
        margin_left: HwpUnit::new(500),
        indent: HwpUnit::new(-1200),
        ..ParaShape::default()
    };
    let h_97 = resolve_hanging_indent(&ps_outdent, cw, None, HwpUnit::new(1000), &p_97);
    let h_14 = resolve_hanging_indent(&ps_outdent, cw, None, HwpUnit::new(1000), &p_14);
    assert!(h_97.clamped_outdent);
    assert_eq!(h_97.first_line_x, HwpUnit::ZERO);
    assert!(!h_14.clamped_outdent);
    assert_eq!(h_14.first_line_x, HwpUnit::new(-700));

    // Numbered list with auto_indent=true + non-zero ParaShape.indent
    let ps_list = ParaShape {
        margin_left: HwpUnit::new(1000),
        indent: HwpUnit::new(400),
        heading_kind: HeadingKind::Number,
        ..ParaShape::default()
    };
    let lvl = NumberingLevel {
        auto_indent: true,
        text_offset_type: TextOffsetType::Percent,
        text_distance: HwpUnit::new(50),
        ..NumberingLevel::for_level(1, "^1.", NumberFormat::Digit)
    };
    let list_07 = resolve_hanging_indent(&ps_list, cw, Some(&lvl), HwpUnit::new(1000), &p_07);
    let list_14 = resolve_hanging_indent(&ps_list, cw, Some(&lvl), HwpUnit::new(1000), &p_14);

    // HWP 2014 overrides ParaShape.indent; HWP 2007 adds it to margin_left
    assert_eq!(list_14.list_marker_x, Some(HwpUnit::new(1000)));
    assert_eq!(list_07.list_marker_x, Some(HwpUnit::new(1400)));
    assert!(list_14.list_text_start_x.unwrap().raw() > list_14.list_marker_x.unwrap().raw());
}

#[test]
fn test_hwpx_double_margin_normalization_verifier() {
    let p_hwp5 = CompatProfile::for_version(HancomEngineVersion::Hwp2014);
    let p_hwpx = CompatProfile::for_version(HancomEngineVersion::HwpxKsX6101);
    let cw = HwpUnit::new(42_520);

    // Canonical HWP5 margins stay 1x
    let ps_normal = ParaShape {
        id: 1,
        margin_left: HwpUnit::new(2000),
        margin_right: HwpUnit::new(2000),
        indent: HwpUnit::new(-1000),
        ..ParaShape::default()
    };
    let check_hwp5 =
        verify_hwp5_hwpx_margin_normalization(&ps_normal, cw, DocumentFormat::Hwp5, &p_hwp5);
    assert!(!check_hwp5.suspected_double_scale);
    assert_eq!(check_hwp5.scale_ratio_detected, 1);
    assert_eq!(check_hwp5.normalized_margin_left, HwpUnit::new(2000));

    // Unnormalized HWPX 2x margins exceeding 85% of content width
    let ps_doubled = ParaShape {
        id: 2,
        margin_left: HwpUnit::new(20_000),
        margin_right: HwpUnit::new(20_000),
        indent: HwpUnit::new(-2000),
        ..ParaShape::default()
    };
    let check_doubled =
        verify_hwp5_hwpx_margin_normalization(&ps_doubled, cw, DocumentFormat::Hwpx, &p_hwpx);
    assert!(check_doubled.suspected_double_scale);
    assert_eq!(check_doubled.scale_ratio_detected, 2);
    assert_eq!(check_doubled.normalized_margin_left, HwpUnit::new(10_000));
    assert_eq!(check_doubled.normalized_indent, HwpUnit::new(-1000));

    // HWPX CHAR provenance with even >= 2000 indent
    let ps_char = ParaShape {
        id: 3,
        indent: HwpUnit::new(4000),
        unit_provenance: Some(HwpUnitCharProvenance {
            indent_is_char: true,
            ..HwpUnitCharProvenance::default()
        }),
        ..ParaShape::default()
    };
    let check_char =
        verify_hwp5_hwpx_margin_normalization(&ps_char, cw, DocumentFormat::Hwpx, &p_hwpx);
    assert!(check_char.suspected_double_scale);
    assert_eq!(check_char.normalized_indent, HwpUnit::new(2000));

    // Document-wide audit
    let mut doc = Document::new_blank();
    doc.format = DocumentFormat::Hwpx;
    doc.doc_info.para_shapes = vec![ps_normal, ps_doubled, ps_char];
    let audit = audit_document_margin_scaling(&doc, &p_hwpx);
    assert_eq!(audit.len(), 3);
    assert!(!audit[0].suspected_double_scale);
    assert!(audit[1].suspected_double_scale);
    assert!(audit[2].suspected_double_scale);
}

#[test]
fn test_table_border_collapse_precedence_and_double_line_seams() {
    let p_97 = CompatProfile::for_version(HancomEngineVersion::Hwp97);
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    // 1. Interior seam tie-break: CellA light gray vs CellB solid black (same width/style)
    let edge_gray = RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::rgb(180, 180, 180));
    let edge_black = RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::BLACK);
    let interior = BorderResolveInput::interior_seam(BorderEdgeSide::Right, edge_gray, edge_black);

    let res_07 = resolve_shared_cell_border(&interior, &p_07);
    let res_24 = resolve_shared_cell_border(&interior, &p_24);
    assert_eq!(res_07.winner, BorderSource::CellA);
    assert_eq!(res_24.winner, BorderSource::CellB);

    // 2. Perimeter seam: CellA vs TablePerimeter (equal width)
    let perimeter = BorderResolveInput::perimeter_seam(BorderEdgeSide::Top, edge_black, edge_black);
    assert_eq!(
        resolve_shared_cell_border(&perimeter, &p_07).winner,
        BorderSource::CellA
    );
    assert_eq!(
        resolve_shared_cell_border(&perimeter, &p_24).winner,
        BorderSource::TablePerimeter
    );

    // 3. DoubleSlim & SlimThickSlim multi-stroke geometry and seam offsets
    let dbl = compute_double_line_geometry(BorderLineStyle::DoubleSlim, HwpUnit::new(40), &p_24);
    assert_eq!(dbl.stroke_count, 2);
    assert!(dbl.inter_stroke_gap.raw() > 0);
    assert_eq!(
        dbl.seam_offset_a.raw() + dbl.seam_offset_b.raw(),
        dbl.total_paint_width.raw()
    );
    assert!(dbl.seam_offset_b.raw() > 0);

    let triple =
        compute_double_line_geometry(BorderLineStyle::SlimThickSlim, HwpUnit::new(60), &p_24);
    assert_eq!(triple.stroke_count, 3);
    assert!(triple.stroke_widths[1].raw() > triple.stroke_widths[0].raw());
    assert_eq!(triple.stroke_widths[0], triple.stroke_widths[2]);

    // 4. HWP 97 pushes double border fully inward (seam_offset_b == 0) and hides zero-width edges
    let dbl_97 = compute_double_line_geometry(BorderLineStyle::DoubleSlim, HwpUnit::new(40), &p_97);
    assert_eq!(dbl_97.seam_offset_b, HwpUnit::ZERO);
    assert_eq!(dbl_97.seam_offset_a, dbl_97.total_paint_width);

    let zero_edge = RichBorderEdge::solid(HwpUnit::ZERO, ColorRef::BLACK);
    let zero_input = BorderResolveInput::interior_seam(BorderEdgeSide::Top, zero_edge, zero_edge);
    assert_eq!(
        resolve_shared_cell_border(&zero_input, &p_97).winner,
        BorderSource::DefaultNone
    );
    assert_eq!(
        resolve_shared_cell_border(&zero_input, &p_24).effective_paint_width,
        HwpUnit::new(28)
    );
}

#[test]
fn test_diagonal_cell_clearance_and_nested_table_clamping() {
    let p_97 = CompatProfile::for_version(HancomEngineVersion::Hwp97);
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    let base_margin = Margins::uniform(HwpUnit::new(300));
    let slash = DiagonalSpec {
        shape: DiagonalShape::Slash,
        crooked: false,
        is_counter: false,
    };
    let none_diag = DiagonalSpec::default();

    let diag_24 = compute_diagonal_cell_clearance(
        HwpUnit::new(6000),
        HwpUnit::new(3000),
        base_margin,
        slash,
        none_diag,
        &p_24,
    );
    let diag_97 = compute_diagonal_cell_clearance(
        HwpUnit::new(6000),
        HwpUnit::new(3000),
        base_margin,
        slash,
        none_diag,
        &p_97,
    );
    assert!(diag_24.has_slash);
    assert!(diag_24.extra_padding.left.raw() > 0);
    assert!(diag_24.upper_triangle_bounds.0.raw() < 3500);
    assert_eq!(diag_97.extra_padding, Margins::default());

    // Nested table wider than parent cell usable box
    let mut nested = Table::new_grid(99, 2, 2, HwpUnit::new(9000));
    nested.outer_margin = Margins::uniform(HwpUnit::new(800));
    let parent_w = HwpUnit::new(8000);
    let parent_margin = Margins::uniform(HwpUnit::new(500)); // usable_w = 7000

    let clamp_07 = clamp_nested_table_margins(parent_w, parent_margin, &nested, &p_07);
    let clamp_24 = clamp_nested_table_margins(parent_w, parent_margin, &nested, &p_24);

    assert_eq!(clamp_07.effective_inner_width, HwpUnit::new(9000));
    assert!(clamp_07.overflow_delta.raw() > 0);
    assert!(!clamp_07.clamped_left);

    assert_eq!(clamp_24.effective_inner_width, HwpUnit::new(7000));
    assert!(clamp_24.clamped_left);
    assert!(clamp_24.clamped_right);
    assert!(clamp_24.clamped_top);
    assert_eq!(clamp_24.effective_outer_margin.left, HwpUnit::ZERO);

    // Cell vertical margin clamping under HWP 2007
    let tight_row = clamp_cell_vertical_margins(
        HwpUnit::new(1400),
        Margins {
            left: HwpUnit::new(300),
            right: HwpUnit::new(300),
            top: HwpUnit::new(600),
            bottom: HwpUnit::new(600),
        },
        HwpUnit::new(1000),
        &p_07,
    );
    assert_eq!(tight_row.top.raw() + tight_row.bottom.raw(), 400);
}

#[test]
fn test_treat_as_char_footnote_separator_and_header_footer_overlap() {
    let p_97 = CompatProfile::for_version(HancomEngineVersion::Hwp97);
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);

    // 1. treat_as_char Picture baseline shift
    let pic_07 = solve_treat_as_char_baseline(
        InlineObjectKind::Picture,
        HwpUnit::new(2000),
        HwpUnit::new(850),
        HwpUnit::new(150),
        HwpUnit::new(1000),
        &p_07,
    );
    let pic_24 = solve_treat_as_char_baseline(
        InlineObjectKind::Picture,
        HwpUnit::new(2000),
        HwpUnit::new(880),
        HwpUnit::new(120),
        HwpUnit::new(1000),
        &p_24,
    );
    assert_eq!(pic_07.descent_contribution, HwpUnit::new(150));
    assert_eq!(pic_07.ascent_contribution, HwpUnit::new(1850));
    assert!(pic_07.expands_percent_leading);

    assert_eq!(pic_24.descent_contribution, HwpUnit::ZERO);
    assert_eq!(pic_24.ascent_contribution, HwpUnit::new(2000));
    assert!(!pic_24.expands_percent_leading);

    // 2. treat_as_char Equation math-axis drop (deeper in pre-2010)
    let eq_07 = solve_treat_as_char_baseline(
        InlineObjectKind::Equation,
        HwpUnit::new(2200),
        HwpUnit::new(850),
        HwpUnit::new(150),
        HwpUnit::new(1000),
        &p_07,
    );
    let eq_24 = solve_treat_as_char_baseline(
        InlineObjectKind::Equation,
        HwpUnit::new(2200),
        HwpUnit::new(880),
        HwpUnit::new(120),
        HwpUnit::new(1000),
        &p_24,
    );
    assert!(eq_07.descent_contribution.raw() > eq_24.descent_contribution.raw());
    assert!(eq_24.descent_contribution.raw() > 0);

    // 3. Footnote separator width fallback & top-margin inclusion
    let fn_shape = FootnoteShape {
        separator_length: SeparatorLength::Custom(HwpUnit::ZERO),
        separator_margin_top: HwpUnit::new(1000),
        separator_margin_bottom: HwpUnit::new(500),
        separator_line: RichBorderEdge::solid(HwpUnit::new(100), ColorRef::BLACK),
        ..FootnoteShape::default()
    };
    let col_w = HwpUnit::new(30_000);
    let fn_97 = solve_footnote_separator(&fn_shape, col_w, &p_97);
    let fn_07 = solve_footnote_separator(&fn_shape, col_w, &p_07);
    let fn_24 = solve_footnote_separator(&fn_shape, col_w, &p_24);

    assert_eq!(fn_07.separator_width, HwpUnit::from_mm(50.0));
    assert_eq!(fn_24.separator_width, HwpUnit::new(10_000)); // 1/3 of 30000
    assert_eq!(fn_97.total_clearance_height, HwpUnit::new(1500)); // thickness included in top margin
    assert_eq!(fn_24.total_clearance_height, HwpUnit::new(1600)); // additive
    assert!(!fn_97.can_split_across_pages);
    assert!(fn_24.can_split_across_pages);

    // 4. Header/footer overlap vs body push-down
    let page = PageDef::default(); // header_margin = 15mm = 4252 HWPUNIT
    let hf_07 = solve_header_footer_overlap(&page, HwpUnit::new(6000), HwpUnit::new(2000), &p_07);
    let hf_24 = solve_header_footer_overlap(&page, HwpUnit::new(6000), HwpUnit::new(2000), &p_24);
    assert!(hf_07.header_overlaps_body);
    assert_eq!(hf_07.body_pushed_down_by, HwpUnit::ZERO);
    assert_eq!(hf_07.effective_body_top, page.content_top());

    assert!(!hf_24.header_overlaps_body);
    assert_eq!(
        hf_24.body_pushed_down_by,
        HwpUnit::new(6000 - page.header_margin.raw())
    );
    assert_eq!(
        hf_24.effective_body_top,
        page.content_top() + hf_24.body_pushed_down_by
    );
}

#[test]
fn test_font_compat_matrix_synthetic_styles_and_compat_report_diff() {
    // 1. Matrix lookup coverage for canonical Hancom fonts and aliases
    let expected_fonts = [
        "바탕",
        "함초롬바탕",
        "HCR Batang",
        "맑은 고딕",
        "Malgun Gothic",
        "굴림",
        "돋움",
        "궁서",
        "휴먼명조",
        "신명조",
        "HY견고딕",
        "한컴바탕",
    ];
    for name in expected_fonts {
        assert!(
            lookup_hancom_font_metrics(name).is_some(),
            "Expected font '{name}' in HANCOM_FONT_MATRIX"
        );
    }

    let hcr = lookup_hancom_font_metrics("함초롬바탕").unwrap();
    let malgun = lookup_hancom_font_metrics("맑은 고딕").unwrap();
    let sin = lookup_hancom_font_metrics("신명조").unwrap();
    assert_eq!(hcr.ascent_permille, 880);
    assert_eq!(hcr.line_gap_permille, 150);
    assert_eq!(malgun.ascent_permille, 895);
    assert_eq!(malgun.descent_permille, 195);
    assert_eq!(sin.ascent_permille, 850);
    assert_eq!(sin.descent_permille, 150);

    // 2. Synthetic bold widening & oblique shear factors across versions
    let p_07 = CompatProfile::for_version(HancomEngineVersion::Hwp2007);
    let p_14 = CompatProfile::for_version(HancomEngineVersion::Hwp2014);
    let p_24 = CompatProfile::for_version(HancomEngineVersion::Hwp2024);
    let p_ks = CompatProfile::for_version(HancomEngineVersion::HwpxKsX6101);

    let syn_07 = synthetic_style_factors(p_07.engine_version, p_07.quirks, true, true);
    let syn_14 = synthetic_style_factors(p_14.engine_version, p_14.quirks, true, true);
    let syn_ks = synthetic_style_factors(p_ks.engine_version, p_ks.quirks, true, true);

    assert_eq!(syn_07.bold_advance_widening_permille, 60);
    assert_eq!(syn_14.bold_advance_widening_permille, 35);
    assert_eq!(syn_07.oblique_shear_mdeg, 16_000);
    assert_eq!(syn_14.oblique_shear_mdeg, 12_000);
    assert_eq!(syn_ks.oblique_shear_mdeg, 11_310);

    // 3. Run width estimation reflects bold widening and CJK punctuation compression
    let bold_cs = CharShape {
        base_size: HwpUnit::new(1000),
        bold: true,
        ..CharShape::default()
    };
    let w_07 = estimate_run_width_hwp("「한글문서」", &bold_cs, "함초롬바탕", &p_07);
    let w_24 = estimate_run_width_hwp("「한글문서」", &bold_cs, "함초롬바탕", &p_24);
    assert!(
        w_07.raw() > w_24.raw(),
        "HWP 2007 (+6% bold, no CJK punct compression) must measure wider than HWP 2024"
    );

    // 4. Full Document CompatReport diffing HWP 2007 vs HWP 2024
    let mut doc = Document::sample_demo();
    doc.doc_info.border_fills.push(BorderFill {
        id: 3,
        left: BorderEdge {
            kind: BorderLineKind::DoubleSlim,
            width: HwpUnit::from_mm(0.5),
            color: ColorRef::BLACK,
        },
        right: BorderEdge::default(),
        top: BorderEdge {
            kind: BorderLineKind::Solid,
            width: HwpUnit::from_mm(0.12),
            color: ColorRef::BLACK,
        },
        bottom: BorderEdge::default(),
        background_color: None,
    });
    // Add a footnote and a tab-bearing paragraph so all report categories exercise
    let mut tab_para = Paragraph {
        para_shape_id: 0,
        ..Paragraph::default()
    };
    tab_para.runs.push(Run::text(0, "목차 항목"));
    tab_para.runs.push(Run::control(0, InlineControl::Tab));
    tab_para.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 본문")],
        })),
    ));
    doc.sections[0].paragraphs.push(tab_para);

    let report = diff_document_versions(
        &doc,
        HancomEngineVersion::Hwp2007,
        HancomEngineVersion::Hwp2024,
    );
    assert!(report.total_paragraphs_audited >= 5);
    assert!(report.total_tables_audited >= 1);
    assert!(report.total_fonts_audited >= 2);
    assert!(report.estimated_vertical_drift_hwp > 0);
    assert!(!report.quirks_only_in_a.is_empty());
    assert!(!report.quirks_only_in_b.is_empty());
    assert!(report.has_breaking_diffs());
    assert!(report.count_by_category(CompatCategory::LineMetrics) >= 1);
    assert!(report.count_by_category(CompatCategory::TableBorder) >= 1);
    assert!(report.count_by_category(CompatCategory::FloatAndFurniture) >= 1);

    let summary = report.format_summary();
    assert!(summary.contains("HWP 2007"));
    assert!(summary.contains("HWP 2024"));
}

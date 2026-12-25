use super::fast_grid::*;
use super::split_header::*;
use super::styles::*;
use super::vertical_cells::*;
use super::zones::*;
use crate::model::fills::{
    BorderLineStyle, DiagonalShape, DiagonalSpec, FillBrush, RichBorderEdge, RichBorderFill,
    SolidFill,
};
use crate::model::section::VerticalTextMode;
use crate::model::table::{CellRotation, Table, TableZone, TextWrapMode, VerticalAlign};
use crate::paint::commands::{PaintColor, PaintCommand};
use crate::paint::tree::ClipShape;
use crate::renderer::table_layout::grid::{CellPadding, TableGrid};
use crate::renderer::table_layout::sizing::{
    ColumnSizingMode, RowHeightDistribution, position_table,
};
use crate::units::{ColorRef, HwpUnit, RectPx};
use std::mem::align_of;

fn make_solid_bf(
    id: u16,
    bg: ColorRef,
    edge_style: BorderLineStyle,
    mm: f64,
    col: ColorRef,
) -> RichBorderFill {
    let e = RichBorderEdge {
        style: edge_style,
        width: HwpUnit::from_mm(mm),
        color: col,
    };
    RichBorderFill {
        id,
        left: e,
        right: e,
        top: e,
        bottom: e,
        fill: FillBrush::Solid(SolidFill {
            background_color: Some(bg),
            pattern_color: None,
            hatch_style: None,
            alpha: 0,
        }),
        ..RichBorderFill::default()
    }
}

// =========================================================================
// 1. Table Style & Conditional Banding Cascade + 10 Institutional Presets
// =========================================================================

#[test]
fn test_style_cascade_priority_order_all_layers() {
    let c_whole = ColorRef::rgb(255, 255, 255);
    let c_odd_col = ColorRef::rgb(240, 240, 255);
    let c_odd_row = ColorRef::rgb(240, 255, 240);
    let c_first_col = ColorRef::rgb(255, 240, 200);
    let c_last_col = ColorRef::rgb(255, 220, 200);
    let c_first_row = ColorRef::rgb(30, 60, 120);
    let c_last_row = ColorRef::rgb(80, 80, 80);
    let c_nw = ColorRef::rgb(10, 20, 30);
    let c_ne = ColorRef::rgb(20, 30, 40);
    let c_sw = ColorRef::rgb(30, 40, 50);
    let c_se = ColorRef::rgb(40, 50, 60);
    let c_direct = ColorRef::rgb(255, 0, 128);

    let style = TableStyle::new("cascade-test", "Cascade Test")
        .with_region(
            TableStyleRegion::WholeTable,
            TableStylePatch::default().with_solid_bg(c_whole),
        )
        .with_region(
            TableStyleRegion::OddColBanding,
            TableStylePatch::default().with_solid_bg(c_odd_col),
        )
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(c_odd_row),
        )
        .with_region(
            TableStyleRegion::FirstCol,
            TableStylePatch::default().with_solid_bg(c_first_col),
        )
        .with_region(
            TableStyleRegion::LastCol,
            TableStylePatch::default().with_solid_bg(c_last_col),
        )
        .with_region(
            TableStyleRegion::FirstRow,
            TableStylePatch::default().with_solid_bg(c_first_row),
        )
        .with_region(
            TableStyleRegion::LastRow,
            TableStylePatch::default().with_solid_bg(c_last_row),
        )
        .with_region(
            TableStyleRegion::TopLeftCorner,
            TableStylePatch::default().with_solid_bg(c_nw),
        )
        .with_region(
            TableStyleRegion::TopRightCorner,
            TableStylePatch::default().with_solid_bg(c_ne),
        )
        .with_region(
            TableStyleRegion::BottomLeftCorner,
            TableStylePatch::default().with_solid_bg(c_sw),
        )
        .with_region(
            TableStyleRegion::BottomRightCorner,
            TableStylePatch::default().with_solid_bg(c_se),
        );

    let look = TableStyleLook {
        first_row: true,
        last_row: true,
        first_col: true,
        last_col: true,
        row_banding: true,
        col_banding: true,
        row_band_size: 1,
        col_band_size: 1,
    };

    // 4 Corner cells beat FirstRow/LastRow/FirstCol/LastCol
    assert_eq!(
        resolve_cell_style(&style, &look, 0, 0, 1, 1, 5, 5, None)
            .border_fill
            .fill
            .primary_background_color(),
        Some(c_nw)
    );
    assert_eq!(
        resolve_cell_style(&style, &look, 0, 4, 1, 1, 5, 5, None)
            .border_fill
            .fill
            .primary_background_color(),
        Some(c_ne)
    );
    assert_eq!(
        resolve_cell_style(&style, &look, 4, 0, 1, 1, 5, 5, None)
            .border_fill
            .fill
            .primary_background_color(),
        Some(c_sw)
    );
    assert_eq!(
        resolve_cell_style(&style, &look, 4, 4, 1, 1, 5, 5, None)
            .border_fill
            .fill
            .primary_background_color(),
        Some(c_se)
    );

    // Row banding beats Col banding at body cell (row=1, col=1) -> OddRow & OddCol both match, OddRow wins!
    let r1c1 = resolve_cell_style(&style, &look, 1, 1, 1, 1, 5, 5, None);
    assert_eq!(
        r1c1.border_fill.fill.primary_background_color(),
        Some(c_odd_row)
    );
    assert!(
        r1c1.active_regions
            .contains(&TableStyleRegion::OddColBanding)
    );
    assert!(
        r1c1.active_regions
            .contains(&TableStyleRegion::OddRowBanding)
    );

    // Even row (row=2) has no EvenRowBanding patch, so OddColBanding at col=1 shines through!
    let r2c1 = resolve_cell_style(&style, &look, 2, 1, 1, 1, 5, 5, None);
    assert_eq!(
        r2c1.border_fill.fill.primary_background_color(),
        Some(c_odd_col)
    );

    // Even row (row=2), even col (col=2) falls back to WholeTable.
    let r2c2 = resolve_cell_style(&style, &look, 2, 2, 1, 1, 5, 5, None);
    assert_eq!(
        r2c2.border_fill.fill.primary_background_color(),
        Some(c_whole)
    );

    // Direct cell override beats even TopLeftCorner!
    let direct = DirectCellOverride {
        fill: Some(FillBrush::Solid(SolidFill {
            background_color: Some(c_direct),
            pattern_color: None,
            hatch_style: None,
            alpha: 0,
        })),
        ..DirectCellOverride::default()
    };
    let r0c0_ov = resolve_cell_style(&style, &look, 0, 0, 1, 1, 5, 5, Some(&direct));
    assert_eq!(
        r0c0_ov.border_fill.fill.primary_background_color(),
        Some(c_direct)
    );
}

#[test]
fn test_style_band_sizes_multi_row_and_col() {
    let odd_c = ColorRef::rgb(230, 240, 250);
    let even_c = ColorRef::rgb(250, 245, 230);
    let style = TableStyle::new("band-n", "Band Size 2 & 3")
        .with_region(
            TableStyleRegion::OddRowBanding,
            TableStylePatch::default().with_solid_bg(odd_c),
        )
        .with_region(
            TableStyleRegion::EvenRowBanding,
            TableStylePatch::default().with_solid_bg(even_c),
        );

    let look = TableStyleLook {
        first_row: true,
        last_row: false,
        first_col: false,
        last_col: false,
        row_banding: true,
        col_banding: false,
        row_band_size: 2,
        col_band_size: 3,
    };

    // Row 0 is FirstRow (excluded from row banding).
    assert!(!cell_matches_region(
        0,
        0,
        1,
        1,
        8,
        4,
        &look,
        TableStyleRegion::OddRowBanding
    ));
    // Rows 1,2 -> body rows 0,1 -> band 0 (OddRowBanding).
    // Rows 3,4 -> body rows 2,3 -> band 1 (EvenRowBanding).
    // Rows 5,6 -> body rows 4,5 -> band 2 (OddRowBanding).
    for (r, expected) in [
        (1, odd_c),
        (2, odd_c),
        (3, even_c),
        (4, even_c),
        (5, odd_c),
        (6, odd_c),
    ] {
        let res = resolve_cell_style(&style, &look, r, 0, 1, 1, 8, 4, None);
        assert_eq!(
            res.border_fill.fill.primary_background_color(),
            Some(expected),
            "row {r} band color mismatch"
        );
    }
}

#[test]
fn test_all_10_institutional_presets_valid_and_distinct() {
    let presets = TableStyle::all_presets();
    assert_eq!(presets.len(), 10);

    let mut ids = std::collections::HashSet::new();
    let table = Table::new_grid(1, 5, 4, HwpUnit::from_mm(140.0));
    let grid = TableGrid::from_table(&table, 0).expect("grid");

    for style in &presets {
        assert!(!style.id.is_empty());
        assert!(!style.name.is_empty());
        assert!(
            ids.insert(style.id.clone()),
            "duplicate preset id {}",
            style.id
        );

        let resolved = resolve_grid_styles(&grid, style, None, None);
        assert_eq!(resolved.len(), grid.cells.len());
        // Header row in every preset should be bold.
        assert!(
            resolved[0].text_style.bold,
            "preset {} should bold header row",
            style.id
        );
    }

    // Verify AcademicPaperThreeLine has no vertical rules and thick top/bottom rules.
    let academic = TableStyle::preset(InstitutionalTablePreset::AcademicPaperThreeLine);
    let top_cell = resolve_cell_style(&academic, &academic.default_look, 0, 1, 1, 1, 4, 3, None);
    let mid_cell = resolve_cell_style(&academic, &academic.default_look, 1, 1, 1, 1, 4, 3, None);
    let bot_cell = resolve_cell_style(&academic, &academic.default_look, 3, 1, 1, 1, 4, 3, None);
    assert_eq!(top_cell.border_fill.top.style, BorderLineStyle::Solid);
    assert_eq!(top_cell.border_fill.bottom.style, BorderLineStyle::Solid);
    assert_eq!(top_cell.border_fill.left.style, BorderLineStyle::None);
    assert_eq!(mid_cell.border_fill.left.style, BorderLineStyle::None);
    assert_eq!(mid_cell.border_fill.top.style, BorderLineStyle::None);
    assert_eq!(bot_cell.border_fill.bottom.style, BorderLineStyle::Solid);
}

// =========================================================================
// 2. HWP CELLZONELIST Overlay Resolver
// =========================================================================

#[test]
fn test_cellzonelist_outer_only_and_inner_only_edge_application() {
    let table = Table::new_grid(2, 4, 4, HwpUnit::from_mm(120.0));
    let grid = TableGrid::from_table(&table, 0).expect("grid");

    let base_bf = make_solid_bf(
        1,
        ColorRef::WHITE,
        BorderLineStyle::Solid,
        0.12,
        ColorRef::BLACK,
    );
    let outer_red = make_solid_bf(
        10,
        ColorRef::rgb(255, 245, 245),
        BorderLineStyle::DoubleSlim,
        0.5,
        ColorRef::rgb(200, 0, 0),
    );
    let inner_blue = RichBorderEdge::solid(HwpUnit::from_mm(0.25), ColorRef::rgb(0, 80, 200));

    // Zone covers 2×2 interior block: rows 1..=2, cols 1..=2 with OuterOnly.
    let zone_outer = CellZoneOverlay::new(1, 1, 2, 2, 10)
        .with_scope(ZoneBorderScope::OuterOnly)
        .with_priority(1);

    let resolved = resolve_table_zones(&grid, &[zone_outer], |id| match id {
        10 => outer_red.clone(),
        _ => base_bf.clone(),
    });

    let at = |r: usize, c: usize| -> &ResolvedZoneCell {
        let slot = grid.slot_at(r, c).expect("slot");
        &resolved[slot.cell_index]
    };

    // Outside zone (0, 0) untouched.
    assert!(at(0, 0).applied_zone_indices.is_empty());
    assert_eq!(at(0, 0).border_fill.top.style, BorderLineStyle::Solid);

    // Top-left of zone (1, 1): top & left are outer perimeter -> DoubleSlim red;
    // bottom & right are INTERIOR of the zone -> stay base 0.12mm Solid black!
    let c11 = at(1, 1);
    assert_eq!(c11.border_fill.top.style, BorderLineStyle::DoubleSlim);
    assert_eq!(c11.border_fill.left.style, BorderLineStyle::DoubleSlim);
    assert_eq!(c11.border_fill.bottom.style, BorderLineStyle::Solid);
    assert_eq!(c11.border_fill.right.style, BorderLineStyle::Solid);
    assert_eq!(
        c11.border_fill.fill.primary_background_color(),
        Some(ColorRef::rgb(255, 245, 245))
    );

    // Bottom-right of zone (2, 2): bottom & right are DoubleSlim red; top & left stay base.
    let c22 = at(2, 2);
    assert_eq!(c22.border_fill.bottom.style, BorderLineStyle::DoubleSlim);
    assert_eq!(c22.border_fill.right.style, BorderLineStyle::DoubleSlim);
    assert_eq!(c22.border_fill.top.style, BorderLineStyle::Solid);
    assert_eq!(c22.border_fill.left.style, BorderLineStyle::Solid);

    // Now test InnerOnly with dedicated inner horizontal/vertical borders.
    let zone_inner = CellZoneOverlay::new(1, 1, 2, 2, 10)
        .with_scope(ZoneBorderScope::InnerOnly)
        .with_inner_borders(Some(inner_blue), Some(inner_blue));
    let resolved_in = resolve_table_zones(&grid, &[zone_inner], |id| match id {
        10 => outer_red.clone(),
        _ => base_bf.clone(),
    });
    let c11_in = &resolved_in[grid.slot_at(1, 1).unwrap().cell_index];
    // Outer sides (top, left) untouched (black); interior sides (bottom, right) become blue!
    assert_eq!(c11_in.border_fill.top.color, ColorRef::BLACK);
    assert_eq!(c11_in.border_fill.left.color, ColorRef::BLACK);
    assert_eq!(c11_in.border_fill.bottom.color, ColorRef::rgb(0, 80, 200));
    assert_eq!(c11_in.border_fill.right.color, ColorRef::rgb(0, 80, 200));
}

#[test]
fn test_cellzonelist_z_priority_and_paint_emission() {
    let table = Table::new_grid(3, 3, 3, HwpUnit::from_mm(90.0));
    let grid = TableGrid::from_table(&table, 0).expect("grid");

    let base_bf = make_solid_bf(
        1,
        ColorRef::WHITE,
        BorderLineStyle::Solid,
        0.12,
        ColorRef::BLACK,
    );
    let high_bg = ColorRef::rgb(200, 230, 255);
    let low_bg = ColorRef::rgb(255, 230, 200);

    // High-priority zone declared FIRST, low-priority zone declared SECOND:
    // z_priority = 10 must still win over z_priority = 1 in overlapping cell (1, 1)!
    let z_high = CellZoneOverlay::from_table_zone(
        TableZone {
            start_col: 0,
            start_row: 0,
            end_col: 1,
            end_row: 1,
            border_fill_id: 2,
        },
        10,
        ZoneBorderScope::OuterAndInner,
    );
    let z_low = CellZoneOverlay::from_table_zone(
        TableZone {
            // Intentionally reversed bounds (2..1) to verify normalization!
            start_col: 2,
            start_row: 2,
            end_col: 1,
            end_row: 1,
            border_fill_id: 3,
        },
        1,
        ZoneBorderScope::OuterAndInner,
    );

    let lookup = |id: u16| match id {
        2 => make_solid_bf(
            2,
            high_bg,
            BorderLineStyle::Solid,
            0.3,
            ColorRef::rgb(0, 60, 140),
        ),
        3 => make_solid_bf(
            3,
            low_bg,
            BorderLineStyle::Dash,
            0.2,
            ColorRef::rgb(140, 60, 0),
        ),
        _ => base_bf.clone(),
    };

    let resolved = resolve_table_zones(&grid, &[z_high.clone(), z_low.clone()], lookup);
    let c11 = &resolved[grid.slot_at(1, 1).unwrap().cell_index];
    assert_eq!(
        c11.border_fill.fill.primary_background_color(),
        Some(high_bg)
    );
    // Applied in ascending priority order: z_low (idx 1) first, then z_high (idx 0).
    assert_eq!(c11.applied_zone_indices, vec![1, 0]);

    // End-to-end Paint IR v2 emission with zone overlays.
    let positioned = position_table(
        grid,
        &[],
        &[],
        340.0,
        0.0,
        ColumnSizingMode::Fixed,
        RowHeightDistribution::Proportional,
    );
    let cmds = emit_zone_overlaid_table_paint(
        &positioned,
        10.0,
        20.0,
        &[z_high, z_low],
        lookup,
        None,
        |_| None,
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::FillRect { .. }))
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, PaintCommand::StrokeLine { .. }))
    );
}

// =========================================================================
// 3. Korean Diagonal Split-Header Cell Renderer (2-part & 3-part)
// =========================================================================

#[test]
fn test_split_header_two_part_backslash_centroids_and_clip_commands() {
    let rect = RectPx {
        x: 100.0,
        y: 50.0,
        width: 120.0,
        height: 60.0,
    };
    let divider = RichBorderEdge::solid(HwpUnit::from_mm(0.2), ColorRef::BLACK);
    let spec = SplitHeaderSpec::two_part_backslash("항목", "연도", 11.0, divider);

    let mut cmds = Vec::new();
    let solved = emit_split_header_commands(rect, &spec, &mut cmds);

    assert_eq!(solved.dividers.len(), 1);
    assert_eq!(solved.regions.len(), 2);

    // Exact area conservation: sum of two triangles == rect area (7200).
    let total_area: f64 = solved.regions.iter().map(|r| r.area).sum();
    assert!((total_area - 7200.0).abs() < 1e-6);

    // Exact triangle centroids:
    // Lower-left [(100,50), (220,110), (100,110)] -> (140, 90)
    // Upper-right [(100,50), (220,50), (220,110)] -> (180, 70)
    assert!((solved.regions[0].centroid.0 - 140.0).abs() < 1e-6);
    assert!((solved.regions[0].centroid.1 - 90.0).abs() < 1e-6);
    assert!((solved.regions[1].centroid.0 - 180.0).abs() < 1e-6);
    assert!((solved.regions[1].centroid.1 - 70.0).abs() < 1e-6);

    // Mutual exclusivity: each centroid lies inside its own polygon, outside the peer!
    assert!(point_in_polygon(
        &solved.regions[0].vertices,
        solved.regions[0].centroid.0,
        solved.regions[0].centroid.1
    ));
    assert!(!point_in_polygon(
        &solved.regions[1].vertices,
        solved.regions[0].centroid.0,
        solved.regions[0].centroid.1
    ));
    assert!(solved.regions[0].fits_inside_chord);
    assert!(solved.regions[1].fits_inside_chord);

    // Verify Paint IR v2 emitted 1 divider StrokeLine, 2 PushClip(VectorPath), 2 DrawText, 2 PopClip.
    let stroke_count = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::StrokeLine { .. }))
        .count();
    let clip_count = cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                PaintCommand::PushClip {
                    shape: ClipShape::VectorPath { .. }
                }
            )
        })
        .count();
    let pop_count = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::PopClip))
        .count();
    let text_count = cmds
        .iter()
        .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
        .count();
    assert_eq!(stroke_count, 1);
    assert_eq!(clip_count, 2);
    assert_eq!(pop_count, 2);
    assert_eq!(text_count, 2);
}

#[test]
fn test_split_header_three_part_fan_and_narrow_auto_fit() {
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 150.0,
        height: 90.0,
    };
    let divider = RichBorderEdge::solid(HwpUnit::from_mm(0.15), ColorRef::BLACK);

    let (parsed_layout, labels) = parse_split_header_text("구분 \\ 부서 \\ 연도").expect("parse");
    assert_eq!(parsed_layout, SplitHeaderLayout::ThreePartFanSymmetric);
    assert_eq!(labels, vec!["구분", "부서", "연도"]);

    // Verify all 3 three-part fan geometries conserve exact rectangle area and place centroids inside.
    for layout in [
        SplitHeaderLayout::ThreePartFanBottom,
        SplitHeaderLayout::ThreePartFanRight,
        SplitHeaderLayout::ThreePartFanSymmetric,
    ] {
        let spec = SplitHeaderSpec::three_part_fan(layout, "구분", "부서", "연도", 10.0, divider);
        let solved = solve_split_header(rect, &spec);
        assert_eq!(solved.dividers.len(), 2);
        assert_eq!(solved.regions.len(), 3);
        let area_sum: f64 = solved.regions.iter().map(|r| r.area).sum();
        assert!(
            (area_sum - rect.width * rect.height).abs() < 1e-6,
            "layout {:?} area sum {} != {}",
            layout,
            area_sum,
            rect.width * rect.height
        );
        for region in &solved.regions {
            assert!(
                point_in_polygon(&region.vertices, region.centroid.0, region.centroid.1),
                "centroid must lie strictly inside polygon for {:?}",
                layout
            );
        }
    }

    // Verify auto-shrinking font size on a tight cell with long labels.
    let tight = RectPx {
        x: 0.0,
        y: 0.0,
        width: 72.0,
        height: 36.0,
    };
    let long_spec =
        SplitHeaderSpec::two_part_backslash("세부항목명칭", "회계연도별", 14.0, divider);
    let solved_tight = solve_split_header(tight, &long_spec);
    assert!(solved_tight.regions[0].fitted_font_size_px < 14.0);
    assert!(solved_tight.regions[0].fitted_font_size_px >= long_spec.min_font_size_px);

    // Verify DiagonalSpec inference.
    let inferred = SplitHeaderLayout::from_diagonal_specs(
        DiagonalSpec::default(),
        DiagonalSpec {
            shape: DiagonalShape::LeftTopToBottomEdge,
            crooked: false,
            is_counter: false,
        },
    );
    assert_eq!(inferred, Some(SplitHeaderLayout::ThreePartFanBottom));
}

// =========================================================================
// 4. Vertical (`tategaki`), 90°/270° Rotated Cells & Float Row Convergence
// =========================================================================

#[test]
fn test_tategaki_rtl_columns_latin_rotation_and_tate_chu_yoko() {
    let rect = RectPx {
        x: 0.0,
        y: 0.0,
        width: 80.0,
        height: 70.0,
    };
    let pad = CellPadding::new(4.0, 4.0, 4.0, 4.0);
    let orient = CellWritingOrientation::Tategaki {
        mode: VerticalTextMode::VerticalRotateLatin,
        tate_chu_yoko: true,
    };

    // "12월 ABC\n대한민국" -> 2 paragraphs => 2 columns flowing right-to-left!
    let layout = layout_vertical_cell(
        rect,
        pad,
        "12월 ABC\n대한민국",
        orient,
        12.0,
        1.3,
        VerticalAlign::Top,
        &[],
    );

    assert!(layout.columns.len() >= 2);
    // Right-to-left column order: column 0 is strictly to the right of column 1.
    assert!(layout.columns[0].x > layout.columns[1].x);

    // "12" detected as `tate-chu-yoko` upright cluster.
    let tcy = layout
        .glyphs
        .iter()
        .find(|g| g.text == "12")
        .expect("12 tcy");
    assert!(tcy.is_tate_chu_yoko);
    assert!(!tcy.rotated_90_cw);

    // "ABC" rotated 90° CW under VerticalRotateLatin.
    let latin = layout.glyphs.iter().find(|g| g.text == "ABC").expect("ABC");
    assert!(latin.rotated_90_cw);

    // Under VerticalUprightLatin, Latin characters remain upright.
    let upright_layout = layout_vertical_cell(
        rect,
        pad,
        "AB",
        CellWritingOrientation::Tategaki {
            mode: VerticalTextMode::VerticalUprightLatin,
            tate_chu_yoko: false,
        },
        12.0,
        1.3,
        VerticalAlign::Top,
        &[],
    );
    assert!(upright_layout.glyphs.iter().all(|g| !g.rotated_90_cw));

    // Paint IR emission emits RotatedText decoration for rotated Latin runs.
    let mut cmds = Vec::new();
    emit_vertical_cell_commands(&layout, "Batang", false, PaintColor::BLACK, &mut cmds);
    assert!(cmds.iter().any(|c| match c {
        PaintCommand::DrawText { decorations, .. } => decorations.rotated.is_some(),
        _ => false,
    }));
}

#[test]
fn test_rotated_90_270_transposition_and_float_row_height_convergence() {
    let pad = CellPadding::new(4.0, 4.0, 4.0, 4.0);
    let m_horiz = compute_transposed_intrinsic(
        "대한민국공문서표준",
        CellWritingOrientation::Horizontal,
        12.0,
        1.3,
        pad,
        None,
        &[],
    );
    let m_rot90 = compute_transposed_intrinsic(
        "대한민국공문서표준",
        CellWritingOrientation::Rotated90Cw,
        12.0,
        1.3,
        pad,
        None,
        &[],
    );
    // Transposition invariant: horizontal unwrapped width == rotated unwrapped height!
    assert!((m_horiz.max_width_px - m_rot90.max_height_px).abs() < 1e-6);
    assert!((m_horiz.min_height_px - m_rot90.min_width_px).abs() < 1e-6);

    // Build a 3×2 table where:
    // - Cell (0,0) has a 90° rotated label
    // - Cell (0,1) has horizontal text + a `Square` floating image stealing width
    // - Cell (1,1) has a `BehindText` float (must NOT inflate row height)
    // - Cell (2,0) has a `TopAndBottom` float forcing text below it
    let table = Table::new_grid(5, 3, 2, HwpUnit::from_mm(100.0));
    let mut grid = TableGrid::from_table(&table, 0).expect("grid");
    for c in &mut grid.cells {
        c.declared_height = 16.0;
    }
    let col_widths = vec![40.0, 120.0];

    let text_long = "국회 예산결산특별위원회 심의 보고서 및 항목별 집행 실적 요약 내역입니다.";
    let mut inputs = vec![VerticalCellInput::default(); grid.cells.len()];

    let idx = |r: usize, c: usize| grid.slot_at(r, c).unwrap().cell_index;
    inputs[idx(0, 0)] = VerticalCellInput {
        text: "구분항목".to_string(),
        orientation: CellWritingOrientation::Rotated90Cw,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        floats: vec![],
    };
    inputs[idx(0, 1)] = VerticalCellInput {
        text: text_long.to_string(),
        orientation: CellWritingOrientation::Horizontal,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        floats: vec![CellFloatObject::new(
            0.0,
            0.0,
            60.0,
            48.0,
            TextWrapMode::Square,
        )],
    };
    inputs[idx(1, 0)] = VerticalCellInput {
        text: "정상".to_string(),
        orientation: CellWritingOrientation::Horizontal,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        floats: vec![],
    };
    inputs[idx(1, 1)] = VerticalCellInput {
        text: "배경".to_string(),
        orientation: CellWritingOrientation::Horizontal,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        floats: vec![CellFloatObject::new(
            0.0,
            0.0,
            80.0,
            120.0,
            TextWrapMode::BehindText,
        )],
    };
    inputs[idx(2, 1)] = VerticalCellInput {
        text: "하단텍스트".to_string(),
        orientation: CellWritingOrientation::Horizontal,
        font_size_px: 12.0,
        line_height_ratio: 1.3,
        floats: vec![CellFloatObject::new(
            0.0,
            0.0,
            50.0,
            50.0,
            TextWrapMode::TopAndBottom,
        )],
    };

    // Compare row 0 WITH Square float vs WITHOUT Square float.
    let res_with_float = converge_table_row_heights_with_floats(
        &grid,
        &col_widths,
        &inputs,
        0.0,
        RowHeightDistribution::Proportional,
        ConvergenceConfig::default(),
    );
    assert!(res_with_float.converged);
    assert!(res_with_float.max_final_delta <= 0.05);

    let mut inputs_no_sq = inputs.clone();
    inputs_no_sq[idx(0, 1)].floats.clear();
    let res_no_sq = converge_table_row_heights_with_floats(
        &grid,
        &col_widths,
        &inputs_no_sq,
        0.0,
        RowHeightDistribution::Proportional,
        ConvergenceConfig::default(),
    );
    // Square float steals half the width of cell (0,1), forcing more wrapped lines -> strictly taller row 0!
    assert!(
        res_with_float.row_heights[0] > res_no_sq.row_heights[0],
        "expected Square float to increase row 0 height ({} > {})",
        res_with_float.row_heights[0],
        res_no_sq.row_heights[0]
    );

    // Row 1 has BehindText float of height 120px, which must NOT inflate row 1 beyond its single text line.
    assert!(res_with_float.row_heights[1] < 40.0);

    // Row 2 has TopAndBottom 50px float + text line below it -> must exceed 50 + line height.
    assert!(res_with_float.row_heights[2] > 65.0);

    // Verify Paint IR v2 transform wrapper for 270° rotated cell.
    let rot270 = layout_vertical_cell(
        RectPx {
            x: 10.0,
            y: 10.0,
            width: 30.0,
            height: 100.0,
        },
        pad,
        "세로제목",
        CellWritingOrientation::Rotated270Cw,
        11.0,
        1.25,
        VerticalAlign::Center,
        &[],
    );
    let mut cmds = Vec::new();
    emit_vertical_cell_commands(&rot270, "Malgun Gothic", true, PaintColor::BLACK, &mut cmds);
    assert!(matches!(cmds.first(), Some(PaintCommand::Save)));
    assert!(matches!(
        cmds.get(1),
        Some(PaintCommand::ConcatTransform(_))
    ));
    assert!(matches!(cmds.last(), Some(PaintCommand::Restore)));
    let _ = rotated_cell_transform(
        rot270.cell_rect,
        pad,
        CellWritingOrientation::from_rich_cell(VerticalTextMode::Horizontal, CellRotation::Deg270),
    );
}

// =========================================================================
// 5. Cache-Line-Aligned SoA `FastTableGrid` & 1,000+ Row Fenwick Tree
// =========================================================================

#[test]
fn test_fast_grid_cache_line_alignment_and_multiword_occupancy() {
    assert_eq!(align_of::<FastTableGrid>(), 64);
    assert_eq!(align_of::<FenwickRowHeights>(), 64);
    assert_eq!(align_of::<BitPackedOccupancy>(), 64);

    // Test occupancy spanning across 64-bit word boundary (cols 60..70 on 80-col grid).
    let mut occ = BitPackedOccupancy::new(10, 80);
    assert_eq!(occ.words_per_row(), 2);
    assert!(occ.is_rect_free(2, 60, 3, 10));
    occ.mark_rect(2, 60, 3, 10);
    assert_eq!(occ.occupied_slots(), 30);
    assert!(!occ.is_rect_free(2, 58, 1, 5));
    assert!(!occ.is_rect_free(4, 69, 1, 2));
    assert!(occ.is_rect_free(2, 70, 3, 10));
    assert_eq!(occ.next_free_col(2, 60), Some(70));

    // Clamp overlapping span request at (2, 55) requesting col_span=10 -> clamped to 5.
    let (er, ec, clamped) = occ.clamp_span(2, 55, 2, 10);
    assert_eq!((er, ec, clamped), (2, 5, true));
}

#[test]
fn test_fast_grid_1200x60_fenwick_accuracy_and_pagination() {
    const ROWS: usize = 1_200;
    const COLS: usize = 60;

    for &cell_spacing in &[0.0_f64, 2.0_f64] {
        let mut grid = FastTableGrid::new(ROWS, COLS, cell_spacing).with_cell_capacity(ROWS * COLS);
        grid.set_col_widths(&vec![18.0_f64; COLS]);
        grid.set_header_rows(2);

        // Build realistic institutional table:
        // - 2 header rows with merged group spans
        // - 1,198 data rows × 60 columns with periodic category row_spans
        for c in (0..COLS).step_by(4) {
            grid.push_cell(FastCellInput {
                row: 0,
                col: Some(c as u16),
                row_span: 1,
                col_span: 4,
                border_fill_id: 2,
                is_header: true,
                declared_width: 72.0,
                declared_height: 24.0,
            });
        }
        for c in 0..COLS {
            grid.push_cell(FastCellInput {
                row: 1,
                col: Some(c as u16),
                row_span: 1,
                col_span: 1,
                border_fill_id: 2,
                is_header: true,
                declared_width: 18.0,
                declared_height: 20.0,
            });
        }

        for r in 2..ROWS {
            let h = 14.0 + ((r * 7) % 19) as f32;
            // Every 10 rows, col 0 spans 5 rows (sparse category cell).
            if (r - 2) % 10 == 0 && r + 5 <= ROWS {
                grid.push_cell(FastCellInput {
                    row: r as u32,
                    col: Some(0),
                    row_span: 5,
                    col_span: 1,
                    border_fill_id: 3,
                    is_header: false,
                    declared_width: 18.0,
                    declared_height: 85.0,
                });
            }
            // Fill remaining free columns in row `r` via O(words) auto-placement.
            while let Some(c) = grid.occupancy().next_free_col(r, 0) {
                grid.push_cell(FastCellInput {
                    row: r as u32,
                    col: Some(c as u16),
                    row_span: 1,
                    col_span: 1,
                    border_fill_id: 1,
                    is_header: false,
                    declared_width: 18.0,
                    declared_height: h,
                });
            }
        }

        assert_eq!(grid.occupancy().occupied_slots(), ROWS * COLS);
        grid.solve_row_heights_from_declared();

        // Maintain a brute-force reference array alongside 400 incremental Fenwick updates.
        let mut ref_h: Vec<f64> = (0..ROWS).map(|r| grid.row_height(r)).collect();
        for step in 0..400usize {
            let r = (step * 37 + 13) % ROWS;
            if step % 2 == 0 {
                let new_h = 12.0 + ((step * 19) % 45) as f64 + 0.25;
                grid.set_row_height(r, new_h);
                ref_h[r] = new_h;
            } else {
                let delta = 3.5;
                grid.add_row_height(r, delta);
                ref_h[r] += delta;
            }
        }

        // Verify Fenwick `row_y` and `range_height` match brute-force O(R) to < 1e-8.
        let mut acc_y = cell_spacing;
        for (r, &rh) in ref_h.iter().enumerate() {
            let fy = grid.row_y(r);
            assert!(
                (fy - acc_y).abs() < 1e-8,
                "row_y({r}) mismatch: fenwick={fy}, ref={acc_y} (cs={cell_spacing})"
            );
            acc_y += rh + 2.0 * cell_spacing;
        }
        let ref_total = ref_h.iter().sum::<f64>() + 2.0 * cell_spacing * (ROWS as f64);
        assert!((grid.total_height() - ref_total).abs() < 1e-7);

        // Verify O(log R) `find_row_at_y` against brute-force across 50 probe points.
        for probe in 0..50usize {
            let r_target = (probe * 23) % ROWS;
            let mid_y = grid.row_y(r_target) + ref_h[r_target] * 0.5;
            assert_eq!(
                grid.find_row_at_y(mid_y),
                Some(r_target),
                "find_row_at_y failed at row {r_target} (cs={cell_spacing})"
            );
        }

        // Verify O(log R) `find_page_break_row` matches brute-force scan across starts & budgets.
        for &(start, budget) in &[
            (0, 250.0),
            (2, 600.0),
            (175, 420.0),
            (999, 500.0),
            (1190, 10_000.0),
        ] {
            let fast_end = grid.find_page_break_row(start, budget);
            let mut brute_end = start;
            let mut sum = 0.0_f64;
            for (offset, &rh) in ref_h[start..].iter().enumerate() {
                let next_sum = if offset == 0 {
                    rh
                } else {
                    sum + 2.0 * cell_spacing + rh
                };
                if next_sum <= budget + 1e-9 {
                    sum = next_sum;
                    brute_end = start + offset + 1;
                } else {
                    break;
                }
            }
            assert_eq!(
                fast_end, brute_end,
                "page break mismatch at start={start}, budget={budget}, cs={cell_spacing}"
            );
        }

        // Full O(P log R) pagination with repeat_header across all 1,200 rows.
        let pages = grid.paginate_rows(700.0, true);
        assert!(pages.len() > 20);
        assert_eq!(pages.first().unwrap().start_row, 0);
        assert!(!pages.first().unwrap().repeats_header);
        assert!(pages[1].repeats_header);
        assert_eq!(pages.last().unwrap().end_row, ROWS);
        for w in pages.windows(2) {
            assert_eq!(w[0].end_row, w[1].start_row);
            assert!(w[0].slice_height <= 700.0 + 1e-6);
        }

        // Verify cell_rect lookup returns exact coordinates for first & last cells.
        let first_rect = grid.cell_rect(0).expect("first cell rect");
        assert!((first_rect.x - cell_spacing).abs() < 1e-9);
        assert!((first_rect.y - cell_spacing).abs() < 1e-9);
        assert!((first_rect.width - (4.0 * 18.0 + 6.0 * cell_spacing)).abs() < 1e-9);
    }
}

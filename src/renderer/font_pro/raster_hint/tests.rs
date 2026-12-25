//! Unit test suite (18 tests) covering Latin & Hangul/CJK auto-hinting, blue-zone
//! overshoot suppression, IUP interpolation, exact analytical line & quadratic Bezier SDF,
//! MSDF sharp-corner `median(r, g, b)` reconstruction, packed RGBA8 atlas tiling,
//! OpenType `gvar` tuple delta + IUP interpolation, WOFF 2.0 `UIntBase128`/`255UInt16`/Table 6
//! codecs & transformed `glyf`/`loca` reconstruction, and end-to-end determinism.

use std::collections::BTreeMap;

use super::super::woff::sfnt_table_checksum;
use super::*;

// ============================================================================
// Synthetic Fixture Builders
// ============================================================================

/// Build a CCW Latin capital `'H'` outline in 1000 upem (`y in [0, 720]`, stems 95u wide).
fn make_latin_h(stem_w: f64, bar_h: f64) -> GlyphOutline {
    let x0 = 80.0;
    let x1 = x0 + stem_w;
    let x3 = 620.0;
    let x2 = x3 - stem_w;
    let y_bot = 0.0;
    let y_top = 720.0;
    let bar_y0 = 320.0;
    let bar_y1 = bar_y0 + bar_h;

    let contour = OutlineContour::new(vec![
        OutlinePoint::on_curve(x0, y_bot),
        OutlinePoint::on_curve(x1, y_bot),
        OutlinePoint::on_curve(x1, bar_y0),
        OutlinePoint::on_curve(x2, bar_y0),
        OutlinePoint::on_curve(x2, y_bot),
        OutlinePoint::on_curve(x3, y_bot),
        OutlinePoint::on_curve(x3, y_top),
        OutlinePoint::on_curve(x2, y_top),
        OutlinePoint::on_curve(x2, bar_y1),
        OutlinePoint::on_curve(x1, bar_y1),
        OutlinePoint::on_curve(x1, y_top),
        OutlinePoint::on_curve(x0, y_top),
    ]);
    GlyphOutline::new(vec![contour], 1000, 700.0, x0)
}

/// Build a round Latin capital `'O'` outline in 1000 upem with `overshoot` above 720 and below 0.
fn make_latin_o_round(overshoot: f64) -> GlyphOutline {
    let cx = 360.0;
    let cy = 360.0;
    let rx_out = 300.0;
    let ry_out = 360.0 + overshoot;
    let rx_in = 205.0;
    let ry_in = 265.0;

    // 8-point quadratic ellipse (on-curve cardinals + off-curve corners), CCW outer.
    let outer = OutlineContour::new(vec![
        OutlinePoint::on_curve(cx, cy - ry_out),
        OutlinePoint::off_curve(cx + rx_out, cy - ry_out),
        OutlinePoint::on_curve(cx + rx_out, cy),
        OutlinePoint::off_curve(cx + rx_out, cy + ry_out),
        OutlinePoint::on_curve(cx, cy + ry_out),
        OutlinePoint::off_curve(cx - rx_out, cy + ry_out),
        OutlinePoint::on_curve(cx - rx_out, cy),
        OutlinePoint::off_curve(cx - rx_out, cy - ry_out),
    ]);
    // CW inner counter.
    let inner = OutlineContour::new(vec![
        OutlinePoint::on_curve(cx, cy - ry_in),
        OutlinePoint::off_curve(cx - rx_in, cy - ry_in),
        OutlinePoint::on_curve(cx - rx_in, cy),
        OutlinePoint::off_curve(cx - rx_in, cy + ry_in),
        OutlinePoint::on_curve(cx, cy + ry_in),
        OutlinePoint::off_curve(cx + rx_in, cy + ry_in),
        OutlinePoint::on_curve(cx + rx_in, cy),
        OutlinePoint::off_curve(cx + rx_in, cy - ry_in),
    ]);
    GlyphOutline::new(vec![outer, inner], 1000, 720.0, cx - rx_out)
}

/// Build a Hangul-style square-box syllable glyph (`목`/`한`-like) in 1000 upem with
/// 3 stacked horizontal bars + 1 central vertical stem.
fn make_hangul_square_glyph() -> GlyphOutline {
    let top_bar = OutlineContour::rect(110.0, 760.0, 890.0, 840.0, true);
    let mid_bar = OutlineContour::rect(140.0, 410.0, 860.0, 485.0, true);
    let bot_bar = OutlineContour::rect(110.0, 0.0, 890.0, 80.0, true);
    let center_stem = OutlineContour::rect(460.0, 120.0, 540.0, 720.0, true);
    GlyphOutline::new(
        vec![top_bar, mid_bar, bot_bar, center_stem],
        1000,
        1000.0,
        110.0,
    )
}

/// Build a sharp-cornered `'L'` contour in pixel space for MSDF corner verification.
fn make_pixel_l_shape() -> GlyphOutline {
    let c = OutlineContour::new(vec![
        OutlinePoint::on_curve(2.0, 2.0),
        OutlinePoint::on_curve(14.0, 2.0),
        OutlinePoint::on_curve(14.0, 6.0),
        OutlinePoint::on_curve(6.0, 6.0),
        OutlinePoint::on_curve(6.0, 16.0),
        OutlinePoint::on_curve(2.0, 16.0),
    ]);
    GlyphOutline::new(vec![c], 1000, 16.0, 2.0)
}

// ============================================================================
// Test 1: Latin Stem Detection, Grid Snapping & Minimum Contrast
// ============================================================================

#[test]
fn test_latin_stem_detection_and_grid_snapping() {
    let h = make_latin_h(95.0, 85.0);
    let cfg = GlyphRasterConfig::new(12.0, 1000)
        .with_hinting_mode(HintingMode::AutoFull)
        .with_script_hint(ScriptHintProfile::Latin);

    let hinted = hint_glyph_outline(&h, &cfg);
    assert_eq!(hinted.script_profile, ScriptHintProfile::Latin);
    assert!(
        hinted.detected_v_stems.len() >= 2,
        "expected >= 2 vertical stems in 'H', got {}",
        hinted.detected_v_stems.len()
    );
    assert!(
        !hinted.detected_h_stems.is_empty(),
        "expected horizontal crossbar stem in 'H'"
    );

    // Every snapped stem edge must lie on an integer pixel grid line.
    assert!(stem_grid_alignment_error(&hinted, StemOrientation::Horizontal) < 1e-9);
    assert!(stem_grid_alignment_error(&hinted, StemOrientation::Vertical) < 1e-9);

    // Every snapped stem width must satisfy minimum contrast >= 1.0 px.
    let min_v = min_hinted_stem_width(&hinted, StemOrientation::Vertical).unwrap_or(0.0);
    let min_h = min_hinted_stem_width(&hinted, StemOrientation::Horizontal).unwrap_or(0.0);
    assert!(min_v >= 1.0 - 1e-9, "vertical stem width {min_v} < 1.0px");
    assert!(min_h >= 1.0 - 1e-9, "horizontal stem width {min_h} < 1.0px");

    // Ultra-thin hairline glyph (30 design units @ 10 ppem = 0.30 px) must still be boosted >= 1.0 px!
    let hairline_h = make_latin_h(30.0, 28.0);
    let thin_cfg = GlyphRasterConfig::new(10.0, 1000)
        .with_hinting_mode(HintingMode::AutoFull)
        .with_script_hint(ScriptHintProfile::Latin);
    let thin_hinted = hint_glyph_outline(&hairline_h, &thin_cfg);
    let thin_min_v = min_hinted_stem_width(&thin_hinted, StemOrientation::Vertical).unwrap_or(0.0);
    let thin_min_h =
        min_hinted_stem_width(&thin_hinted, StemOrientation::Horizontal).unwrap_or(0.0);
    assert!(
        thin_min_v >= 1.0 - 1e-9,
        "hairline V stem collapsed: {thin_min_v}"
    );
    assert!(
        thin_min_h >= 1.0 - 1e-9,
        "hairline H stem collapsed: {thin_min_h}"
    );
}

// ============================================================================
// Test 2: Latin Blue Zones & Overshoot Suppression
// ============================================================================

#[test]
fn test_latin_blue_zones_and_overshoot_suppression() {
    let flat_h = make_latin_h(95.0, 85.0);
    let round_o = make_latin_o_round(15.0);

    let zones = LatinBlueZoneCalibrator::from_reference_outlines(
        1000,
        Some(&flat_h),
        Some(&round_o),
        None,
        None,
        None,
    );
    let hinter = AutoHinter::with_latin_zones(zones);

    // At 12 ppem: overshoot is 15 * 0.012 = 0.18 px < 0.75 px -> MUST be suppressed!
    let small_cfg = GlyphRasterConfig::new(12.0, 1000)
        .with_hinting_mode(HintingMode::AutoLight)
        .with_script_hint(ScriptHintProfile::Latin);
    let h_small = hinter.hint_outline(&flat_h, &small_cfg);
    let o_small = hinter.hint_outline(&round_o, &small_cfg);

    assert!(
        o_small
            .blue_zones_applied
            .iter()
            .any(|b| b.kind == BlueZoneKind::LatinCapHeight && b.overshoot_suppressed),
        "expected cap-height overshoot suppression on 'O' at 12ppem"
    );
    let h_top_small = h_small.bounds().y_max;
    let o_top_small = o_small.bounds().y_max;
    assert!(
        (h_top_small - o_top_small).abs() < 1e-6,
        "at 12ppem suppressed 'O' top ({o_top_small}) should match 'H' top ({h_top_small})"
    );
    assert!(
        o_small.bounds().y_min.abs() < 1e-6,
        "baseline overshoot on 'O' at 12ppem should snap to 0.0, got {}",
        o_small.bounds().y_min
    );

    // At 64 ppem: overshoot is 15 * 0.064 = 0.96 px >= 0.75 px -> MUST be preserved!
    let large_cfg = GlyphRasterConfig::new(64.0, 1000)
        .with_hinting_mode(HintingMode::AutoLight)
        .with_script_hint(ScriptHintProfile::Latin);
    let h_large = hinter.hint_outline(&flat_h, &large_cfg);
    let o_large = hinter.hint_outline(&round_o, &large_cfg);

    assert!(
        o_large
            .blue_zones_applied
            .iter()
            .any(|b| b.kind == BlueZoneKind::LatinCapHeight && !b.overshoot_suppressed),
        "expected unsuppressed overshoot on 'O' at 64ppem"
    );
    assert!(
        o_large.bounds().y_max > h_large.bounds().y_max + 0.5,
        "at 64ppem round 'O' top ({}) should protrude above flat 'H' top ({})",
        o_large.bounds().y_max,
        h_large.bounds().y_max
    );
}

// ============================================================================
// Test 3: Hangul / CJK Square-Box Alignment & Parallel Stroke Regularization
// ============================================================================

#[test]
fn test_hangul_square_box_alignment_and_center_stem() {
    assert_eq!(classify_char_script_hint('한'), ScriptHintProfile::Hangul);
    assert_eq!(classify_char_script_hint('ㄱ'), ScriptHintProfile::Hangul);
    assert_eq!(
        classify_char_script_hint('漢'),
        ScriptHintProfile::CjkIdeograph
    );
    assert_eq!(classify_char_script_hint('あ'), ScriptHintProfile::CjkKana);
    assert_eq!(classify_char_script_hint('A'), ScriptHintProfile::Latin);

    let hangul = make_hangul_square_glyph();
    assert!(infer_script_from_outline(&hangul).is_cjk_family());

    let cjk_zones = CjkHangulZoneCalibrator::from_reference_outlines(1000, &[&hangul]);
    let hinter = AutoHinter::with_cjk_zones(cjk_zones);

    let cfg = GlyphRasterConfig::new(14.0, 1000)
        .with_hinting_mode(HintingMode::AutoFull)
        .with_script_hint(ScriptHintProfile::Auto);
    let hinted = hinter.hint_outline(&hangul, &cfg);

    assert!(hinted.script_profile.is_cjk_family());
    assert_eq!(hinted.detected_h_stems.len(), 3);
    assert_eq!(hinted.detected_v_stems.len(), 1);
    assert!(
        !hinted.blue_zones_applied.is_empty(),
        "expected CJK/Hangul square-box blue zones to engage"
    );

    // Stacked horizontal strokes must remain strictly separated (no collapsed gaps) and >= 1.0 px thick.
    for s in &hinted.detected_h_stems {
        assert!(s.snapped_width >= 1.0 - 1e-9);
    }
    for pair in hinted.detected_h_stems.windows(2) {
        assert!(
            pair[1].snapped_edge_a >= pair[0].snapped_edge_b + 1.0 - 1e-9,
            "Hangul horizontal strokes collided: prev_top={}, next_bot={}",
            pair[0].snapped_edge_b,
            pair[1].snapped_edge_a
        );
    }
    assert!(hinted.detected_v_stems[0].snapped_width >= 1.0 - 1e-9);
}

// ============================================================================
// Test 4: Hinting Modes (`None`, `Slight`, `AutoLight`, `AutoFull`, `SubpixelLcd`)
// ============================================================================

#[test]
fn test_hinting_modes_light_full_subpixel_lcd() {
    let h = make_latin_h(90.0, 80.0);

    let none_res = hint_glyph_outline(
        &h,
        &GlyphRasterConfig::new(13.0, 1000).with_hinting_mode(HintingMode::None),
    );
    assert_eq!(none_res.stem_count(), 0);
    assert_eq!(none_res.outline, none_res.original_outline);

    let light_res = hint_glyph_outline(
        &h,
        &GlyphRasterConfig::new(13.0, 1000).with_hinting_mode(HintingMode::AutoLight),
    );
    assert!(!light_res.detected_h_stems.is_empty());
    assert!(light_res.detected_v_stems.is_empty());
    assert!(
        (light_res.hinted_advance_width - light_res.original_outline.advance_width).abs() < 1e-9,
        "AutoLight must preserve unhinted fractional advance width"
    );

    let slight_res = hint_glyph_outline(
        &h,
        &GlyphRasterConfig::new(13.0, 1000).with_hinting_mode(HintingMode::Slight),
    );
    assert!(slight_res.detected_v_stems.is_empty());
    assert!(
        (slight_res.hinted_advance_width - slight_res.original_outline.advance_width).abs() < 1e-9
    );

    let full_res = hint_glyph_outline(
        &h,
        &GlyphRasterConfig::new(13.0, 1000).with_hinting_mode(HintingMode::AutoFull),
    );
    assert!(full_res.detected_v_stems.len() >= 2);
    assert!(stem_grid_alignment_error(&full_res, StemOrientation::Vertical) < 1e-9);

    let lcd_res = hint_glyph_outline(
        &h,
        &GlyphRasterConfig::new(13.0, 1000).with_hinting_mode(HintingMode::SubpixelLcd),
    );
    assert!(lcd_res.detected_v_stems.len() >= 2);
    // Horizontal edges snap to 1/3-pixel grid; vertical edges snap to 1-pixel grid.
    assert!(stem_grid_alignment_error(&lcd_res, StemOrientation::Horizontal) < 1e-9);
    assert!(stem_grid_alignment_error(&lcd_res, StemOrientation::Vertical) < 1e-9);

    let (w, ht, lcd_rgb) = lcd_res.rasterize_lcd_rgb(1);
    assert!(w > 0 && ht > 0);
    assert_eq!(lcd_rgb.len(), (w as usize) * (ht as usize) * 3);
    assert!(
        lcd_rgb.iter().any(|&v| v > 128),
        "LCD raster must contain lit subpixels"
    );
}

// ============================================================================
// Test 5: Contour-Local IUP Smooth Interpolation & Overshoot Clamping
// ============================================================================

#[test]
fn test_auto_hinter_iup_smooth_interpolation() {
    // 0 touched -> unchanged.
    let orig0 = [0.0, 5.0, 10.0, 15.0];
    let mut hint0 = orig0;
    interpolate_untouched_points_1d(&orig0, &mut hint0, &[false; 4]);
    assert_eq!(hint0, orig0);

    // 1 touched -> uniform rigid shift.
    let orig1 = [0.0, 5.0, 10.0, 15.0];
    let mut hint1 = [0.0, 7.5, 10.0, 15.0];
    interpolate_untouched_points_1d(&orig1, &mut hint1, &[false, true, false, false]);
    assert_eq!(hint1, [2.5, 7.5, 12.5, 17.5]);

    // 2 touched (idx 0: 0->1 [+1], idx 3: 10->13 [+3]):
    // idx 1 at orig=5 (between 0 and 10) -> linear delta +2.0 -> 7.0
    // idx 2 at orig=-2 (below min=0) -> clamped to delta +1.0 -> -1.0
    // idx 4 at orig=14 (above max=10) -> clamped to delta +3.0 -> 17.0
    let orig2 = [0.0, 5.0, -2.0, 10.0, 14.0];
    let mut hint2 = [1.0, 5.0, -2.0, 13.0, 14.0];
    interpolate_untouched_points_1d(&orig2, &mut hint2, &[true, false, false, true, false]);

    assert!((hint2[0] - 1.0).abs() < 1e-12);
    assert!((hint2[1] - 7.0).abs() < 1e-12);
    assert!((hint2[2] - (-1.0)).abs() < 1e-12);
    assert!((hint2[3] - 13.0).abs() < 1e-12);
    assert!((hint2[4] - 17.0).abs() < 1e-12);
}

// ============================================================================
// Test 6: Exact Analytical Line & Quadratic Bezier SDF Distance Accuracy
// ============================================================================

#[test]
fn test_analytical_line_and_quad_bezier_sdf_accuracy() {
    // 1. Verify Cardano (1 real root) and Vieta (3 real roots) cubic solver directly.
    let (r1, c1) = solve_cubic_real(1.0, -2.0, 1.0, -2.0); // (t - 2)(t^2 + 1) = 0
    assert_eq!(c1, 1);
    assert!((r1[0] - 2.0).abs() < 1e-12);

    let (mut r3, c3) = solve_cubic_real(1.0, -1.5, 0.59, -0.045); // roots 0.1, 0.5, 0.9
    assert_eq!(c3, 3);
    r3[..3].sort_by(f64::total_cmp);
    assert!((r3[0] - 0.1).abs() < 1e-12);
    assert!((r3[1] - 0.5).abs() < 1e-12);
    assert!((r3[2] - 0.9).abs() < 1e-12);

    // 2. Verify line segment exact distance & sign.
    let (lsd_in, _) = signed_distance_line(
        Point2D::new(0.0, 0.0),
        Point2D::new(10.0, 0.0),
        Point2D::new(4.0, 3.0),
    );
    assert!((lsd_in.distance - 3.0).abs() < 1e-12);
    let (lsd_out, _) = signed_distance_line(
        Point2D::new(0.0, 0.0),
        Point2D::new(10.0, 0.0),
        Point2D::new(4.0, -2.5),
    );
    assert!((lsd_out.distance - (-2.5)).abs() < 1e-12);

    // 3. Verify analytical quadratic Bezier distance against dense 10,000-sample oracle.
    let p0 = Point2D::new(0.0, 0.0);
    let p1 = Point2D::new(5.0, 0.0);
    let p2 = Point2D::new(10.0, 10.0);
    let seg = OutlineSegment::Quad { p0, p1, p2 };

    let queries = [
        Point2D::new(5.0, 2.5),   // exactly on curve at t=0.5
        Point2D::new(2.0, 6.0),   // concave side (3-root region!)
        Point2D::new(0.0, 8.0),   // high concave side
        Point2D::new(8.0, 1.0),   // convex exterior side (1-root Cardano region)
        Point2D::new(-2.0, 1.0),  // near start endpoint
        Point2D::new(12.0, 12.0), // near end endpoint
        Point2D::new(4.5, 4.5),   // interior query
        Point2D::new(9.0, 5.0),   // exterior query
    ];

    const SAMPLES: usize = 10_000;
    for q in queries {
        let (analytical, _) = signed_distance_quad_bezier(p0, p1, p2, q);
        let mut brute_min = f64::INFINITY;
        for s in 0..=SAMPLES {
            let t = (s as f64) / (SAMPLES as f64);
            let d = seg.eval(t).dist(q);
            if d < brute_min {
                brute_min = d;
            }
        }
        assert!(
            (analytical.distance.abs() - brute_min).abs() < 1e-5,
            "quad bezier SDF mismatch at ({}, {}): analytical={}, oracle={}",
            q.x,
            q.y,
            analytical.distance.abs(),
            brute_min
        );
    }
}

// ============================================================================
// Test 7: SDF Signed Polarity, Hole Winding & Auto-Winding Normalization
// ============================================================================

#[test]
fn test_sdf_signed_polarity_and_hole_winding() {
    // Ring: outer [0, 16]^2 CCW, inner hole [5, 11]^2 CW.
    let ring_ccw = GlyphOutline::new(
        vec![
            OutlineContour::rect(0.0, 0.0, 16.0, 16.0, true),
            OutlineContour::rect(5.0, 5.0, 11.0, 11.0, false),
        ],
        1000,
        16.0,
        0.0,
    );

    let cfg = MsdfGeneratorConfig {
        mode: SdfMode::Sdf,
        spread_px: 4.0,
        padding_px: 3,
        ..MsdfGeneratorConfig::default()
    };
    let field = generate_glyph_sdf(&ring_ccw, &cfg);
    assert!(field.width >= 22 && field.height >= 22);

    let sample_at_world = |wx: f64, wy: f64| -> f64 {
        let col = (wx - field.origin_x).floor() as u32;
        let row = ((field.origin_y + f64::from(field.height)) - wy).floor() as u32;
        field.raw_distances[(row as usize) * (field.width as usize) + (col as usize)][0]
    };

    // Center of hole (8, 8) -> distance = -3.0 (outside ink)
    let d_hole = sample_at_world(8.5, 8.5);
    assert!(d_hole < -2.0, "hole center must be negative, got {d_hole}");

    // Inside left stroke (2.5, 8.5) -> distance = +2.5 (inside ink)
    let d_ink = sample_at_world(2.5, 8.5);
    assert!(d_ink > 1.5, "ring stroke must be positive, got {d_ink}");

    // Outside glyph (-2.5, 8.5) -> distance = -2.5 (outside ink)
    let d_out = sample_at_world(-2.5, 8.5);
    assert!(d_out < -1.5, "exterior must be negative, got {d_out}");

    // Same ring in TrueType CW-outer / CCW-hole convention must auto-normalize identically!
    let ring_ttf = GlyphOutline::new(
        vec![
            OutlineContour::rect(0.0, 0.0, 16.0, 16.0, false),
            OutlineContour::rect(5.0, 5.0, 11.0, 11.0, true),
        ],
        1000,
        16.0,
        0.0,
    );
    let field_ttf = generate_glyph_sdf(&ring_ttf, &cfg);
    assert_eq!(field.rgba8, field_ttf.rgba8);
}

// ============================================================================
// Test 8: MSDF Corner Edge Coloring & `median(r, g, b)` Sharp-Corner Reconstruction
// ============================================================================

#[test]
fn test_msdf_corner_edge_coloring_and_median_reconstruction() {
    let square = GlyphOutline::new(
        vec![OutlineContour::rect(2.0, 2.0, 14.0, 14.0, true)],
        1000,
        16.0,
        2.0,
    );
    let colored_sq = assign_edge_colors(&square, 0.25, 0);
    assert_eq!(colored_sq.len(), 1);
    assert_eq!(colored_sq[0].corner_indices.len(), 4);
    let segs = &colored_sq[0].segments;
    for i in 0..segs.len() {
        let prev = segs[(i + segs.len() - 1) % segs.len()].color;
        let cur = segs[i].color;
        assert_ne!(
            prev, cur,
            "adjacent square edges at corner {i} must differ in color"
        );
        assert!(
            (prev.0 & cur.0).count_ones() >= 1,
            "adjacent corner edges must share at least 1 MSDF channel"
        );
    }

    let msdf_cfg = MsdfGeneratorConfig {
        mode: SdfMode::Msdf,
        spread_px: 4.0,
        padding_px: 2,
        ..MsdfGeneratorConfig::default()
    };
    let field = generate_glyph_sdf(&square, &msdf_cfg);
    let report = verify_msdf_reconstruction(&square, &field);
    assert!(
        report.sign_agreement_ratio >= 0.99,
        "sign agreement {} < 0.99",
        report.sign_agreement_ratio
    );
    assert!(
        report.max_median_error <= 0.05,
        "8-bit MSDF quantization error {} too large",
        report.max_median_error
    );
    assert_eq!(
        report.sharp_corners_preserved, 4,
        "all 4 sharp corners of square must be preserved"
    );

    // Test L-shape (6 corners including 1 reflex inner corner) + 4x zoomed alpha reconstruction.
    let l_shape = make_pixel_l_shape();
    let l_field = generate_glyph_sdf(&l_shape, &msdf_cfg);
    let l_report = verify_msdf_reconstruction(&l_shape, &l_field);
    assert_eq!(l_field.corner_count, 6);
    assert!(l_report.sign_agreement_ratio >= 0.98);
    assert!(l_report.sharp_corners_preserved >= 5);

    let (zw, zh, alpha) = l_field.reconstruct_alpha_bitmap(4);
    assert_eq!(zw, l_field.width * 4);
    assert_eq!(zh, l_field.height * 4);
    assert!(alpha.contains(&255));
    assert!(alpha.contains(&0));
}

// ============================================================================
// Test 9: MTSDF Generation & Packed RGBA8 Atlas Tile Writer
// ============================================================================

#[test]
fn test_mtsdf_and_packed_rgba8_atlas_tile_writer() {
    let glyphs = [
        GlyphOutline::new(
            vec![OutlineContour::rect(0.0, 0.0, 10.0, 10.0, true)],
            1000,
            12.0,
            0.0,
        ),
        make_pixel_l_shape(),
        GlyphOutline::new(
            vec![
                OutlineContour::rect(0.0, 0.0, 12.0, 12.0, true),
                OutlineContour::rect(3.0, 3.0, 9.0, 9.0, false),
            ],
            1000,
            12.0,
            0.0,
        ),
        GlyphOutline::new(
            vec![OutlineContour::new(vec![
                OutlinePoint::on_curve(0.0, 0.0),
                OutlinePoint::on_curve(12.0, 0.0),
                OutlinePoint::on_curve(6.0, 12.0),
            ])],
            1000,
            12.0,
            0.0,
        ),
    ];

    let cfg = MsdfGeneratorConfig {
        mode: SdfMode::Mtsdf,
        spread_px: 4.0,
        padding_px: 2,
        ..MsdfGeneratorConfig::default()
    };
    let fields: Vec<SdfFieldOutput> = glyphs.iter().map(|g| generate_glyph_sdf(g, &cfg)).collect();

    // MTSDF alpha channel must encode true SDF (values below 128 outside, above 128 inside).
    assert!(
        fields[0]
            .rgba8
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] < 100)
    );
    assert!(
        fields[0]
            .rgba8
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[3] > 180)
    );

    let mut packer = SdfAtlasPacker::new(128, 128, 2);
    for (gid, field) in fields.iter().enumerate() {
        let placed = packer
            .insert(gid as u32, field)
            .expect("tile must fit in 128x128 atlas");
        assert!(placed.u0 >= 0.0 && placed.u1 <= 1.0 && placed.u0 < placed.u1);
        assert!(placed.v0 >= 0.0 && placed.v1 <= 1.0 && placed.v0 < placed.v1);
    }
    let atlas = packer.finish();
    assert_eq!(atlas.placements.len(), 4);
    assert!(!atlas.has_overlaps());
    assert!(atlas.occupancy_ratio() > 0.0);

    // Every packed tile must match its source RGBA8 buffer byte-for-byte.
    for (gid, field) in fields.iter().enumerate() {
        let p = atlas.find_glyph(gid as u32).unwrap();
        assert_eq!(atlas.read_tile_rgba8(p), field.rgba8);
    }

    // Overflow check via FontRasterHintEngine::pack_sdf_atlas.
    let engine = FontRasterHintEngine::default();
    let refs: Vec<(u32, &SdfFieldOutput)> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| (i as u32, f))
        .collect();
    let err = engine.pack_sdf_atlas(&refs, 8, 8, 1);
    assert!(matches!(err, Err(RasterHintError::AtlasOverflow { .. })));
}

// ============================================================================
// Test 10: `gvar` Packed Point Numbers & Packed Delta Runs Codecs
// ============================================================================

#[test]
fn test_gvar_packed_point_numbers_and_delta_runs() {
    let point_cases = [
        PointNumberSet::All,
        PointNumberSet::Indexed(vec![0, 3, 7, 15]),
        PointNumberSet::Indexed(vec![0, 300, 750, 1200, 1201]),
        PointNumberSet::Indexed((0..140u16).map(|i| i * 2).collect()),
    ];
    for case in &point_cases {
        let mut buf = Vec::new();
        encode_packed_point_numbers(case, &mut buf);
        let mut cursor = 0usize;
        let decoded = decode_packed_point_numbers(&buf, &mut cursor).unwrap();
        assert_eq!(&decoded, case);
        assert_eq!(cursor, buf.len());
    }

    let delta_cases = [
        vec![0; 70],
        vec![-128, -50, -1, 1, 42, 127],
        vec![-3000, -500, 300, 12000],
        vec![0, 0, 0, 15, -20, 0, 400, -900, 0, 0, 5, 6, 7],
    ];
    for deltas in &delta_cases {
        let mut buf = Vec::new();
        encode_packed_deltas(deltas, &mut buf);
        let mut cursor = 0usize;
        let decoded = decode_packed_deltas(&buf, &mut cursor, deltas.len()).unwrap();
        assert_eq!(&decoded, deltas);
        assert_eq!(cursor, buf.len());
    }
}

// ============================================================================
// Test 11: `gvar` Axis Scalar Weights & Intermediate Regions
// ============================================================================

#[test]
fn test_gvar_axis_scalar_weights_and_intermediate_regions() {
    let pos_tent = TupleRegion::new(vec![1.0]);
    assert!((compute_tuple_scalar(&pos_tent, &[0.0]) - 0.0).abs() < 1e-12);
    assert!((compute_tuple_scalar(&pos_tent, &[0.25]) - 0.25).abs() < 1e-12);
    assert!((compute_tuple_scalar(&pos_tent, &[1.0]) - 1.0).abs() < 1e-12);
    assert!((compute_tuple_scalar(&pos_tent, &[-0.5]) - 0.0).abs() < 1e-12);

    let neg_tent = TupleRegion::new(vec![-1.0]);
    assert!((compute_tuple_scalar(&neg_tent, &[-0.5]) - 0.5).abs() < 1e-12);
    assert!((compute_tuple_scalar(&neg_tent, &[-1.0]) - 1.0).abs() < 1e-12);
    assert!((compute_tuple_scalar(&neg_tent, &[0.5]) - 0.0).abs() < 1e-12);

    let two_axis = TupleRegion::new(vec![1.0, 1.0]);
    assert!((compute_tuple_scalar(&two_axis, &[0.5, 0.8]) - 0.4).abs() < 1e-6);

    let unconstrained_second = TupleRegion::new(vec![1.0, 0.0]);
    assert!((compute_tuple_scalar(&unconstrained_second, &[0.5, -0.9]) - 0.5).abs() < 1e-6);

    let inter = TupleRegion::with_intermediate(vec![0.6], vec![0.2], vec![1.0]);
    assert!((compute_tuple_scalar(&inter, &[0.1]) - 0.0).abs() < 1e-12);
    assert!((compute_tuple_scalar(&inter, &[0.2]) - 0.0).abs() < 1e-12);
    assert!((compute_tuple_scalar(&inter, &[0.4]) - 0.5).abs() < 1e-6);
    assert!((compute_tuple_scalar(&inter, &[0.6]) - 1.0).abs() < 1e-6);
    assert!((compute_tuple_scalar(&inter, &[0.8]) - 0.5).abs() < 1e-6);
    assert!((compute_tuple_scalar(&inter, &[1.0]) - 0.0).abs() < 1e-12);
}

// ============================================================================
// Test 12: Synthetic `gvar` Tuple Delta + IUP & Phantom Point Interpolation
// ============================================================================

#[test]
fn test_gvar_synthetic_tuple_delta_and_iup_interpolation() {
    // 6-point rectangle with midpoints at idx 1 and idx 4 left untouched for IUP!
    let base = GlyphOutline::new(
        vec![OutlineContour::new(vec![
            OutlinePoint::on_curve(100.0, 0.0),   // 0 (touched)
            OutlinePoint::on_curve(200.0, 0.0),   // 1 (UNTOUCHED midpoint)
            OutlinePoint::on_curve(300.0, 0.0),   // 2 (touched)
            OutlinePoint::on_curve(300.0, 700.0), // 3 (touched)
            OutlinePoint::on_curve(200.0, 700.0), // 4 (UNTOUCHED midpoint)
            OutlinePoint::on_curve(100.0, 700.0), // 5 (touched)
        ])],
        1000,
        400.0,
        100.0,
    );
    let phantom = PhantomPoints::from_outline(&base);

    let mut builder = GvarBuilder::new(1, false);
    let shared_bold = builder.add_shared_tuple(vec![1.0]);
    let gid = builder.push_glyph(GvarGlyphSpec {
        shared_points: None,
        tuples: vec![GvarTupleSpec {
            peak: vec![1.0],
            shared_tuple_index: Some(shared_bold),
            intermediate: None,
            // Touch corners (0, 2, 3, 5) + right phantom point (6 + 1 = 7).
            private_points: Some(PointNumberSet::Indexed(vec![0, 2, 3, 5, 7])),
            deltas_x: vec![-20, 40, 40, -20, 60],
            deltas_y: vec![0, 0, 20, 20, 0],
        }],
    });
    let gvar_bytes = builder.build();
    let gvar = GvarTable::parse(&gvar_bytes).unwrap();

    // At wght = 0.0: identity.
    let res0 = gvar
        .interpolate_outline(gid, &base, phantom, &[0.0])
        .unwrap();
    assert_eq!(res0.applied_tuple_count, 0);
    assert!((res0.outline.advance_width - 400.0).abs() < 1e-6);

    // At wght = 1.0: left x=80, right x=340, IUP midpoints x = 200 + 0.5*(-20 + 40) = 210!
    // Top y=720, advance = 460!
    let res1 = gvar
        .interpolate_outline(gid, &base, phantom, &[1.0])
        .unwrap();
    assert_eq!(res1.applied_tuple_count, 1);
    let pts1 = &res1.outline.contours[0].points;
    assert!((pts1[0].x - 80.0).abs() < 1e-6);
    assert!(
        (pts1[1].x - 210.0).abs() < 1e-6,
        "IUP midpoint 1 got {}",
        pts1[1].x
    );
    assert!((pts1[2].x - 340.0).abs() < 1e-6);
    assert!(
        (pts1[4].x - 210.0).abs() < 1e-6,
        "IUP midpoint 4 got {}",
        pts1[4].x
    );
    assert!(
        (pts1[4].y - 720.0).abs() < 1e-6,
        "IUP top Y got {}",
        pts1[4].y
    );
    assert!((res1.outline.advance_width - 460.0).abs() < 1e-6);

    // At wght = 0.5: exact half-way linear interpolation.
    let res_half = gvar
        .interpolate_outline(gid, &base, phantom, &[0.5])
        .unwrap();
    let pts_h = &res_half.outline.contours[0].points;
    assert!((pts_h[0].x - 90.0).abs() < 1e-6);
    assert!((pts_h[1].x - 205.0).abs() < 1e-6);
    assert!((pts_h[2].x - 320.0).abs() < 1e-6);
    assert!((res_half.outline.advance_width - 430.0).abs() < 1e-6);
}

// ============================================================================
// Test 13: `gvar` 32-Bit Offsets, Intermediate Region & Empty Glyph Handling
// ============================================================================

#[test]
fn test_gvar_32bit_offsets_and_empty_glyph_handling() {
    let base = GlyphOutline::new(
        vec![OutlineContour::rect(0.0, 0.0, 100.0, 100.0, true)],
        1000,
        200.0,
        0.0,
    );
    let phantom = PhantomPoints::from_outline(&base);

    let mut builder = GvarBuilder::new(2, true);
    let gid0 = builder.push_empty_glyph();
    let gid1 = builder.push_glyph(GvarGlyphSpec {
        shared_points: Some(PointNumberSet::All),
        tuples: vec![GvarTupleSpec {
            peak: vec![0.5, 0.0],
            shared_tuple_index: None, // Embedded peak
            intermediate: Some((vec![0.0, 0.0], vec![1.0, 0.0])),
            private_points: None,
            // 4 outline points + 4 phantom points = 8 deltas.
            deltas_x: vec![0, 50, 50, 0, 0, 50, 0, 0],
            deltas_y: vec![0, 0, 40, 40, 0, 0, 0, 0],
        }],
    });
    let gid2 = builder.push_empty_glyph();

    let bytes = builder.build();
    let gvar = GvarTable::parse(&bytes).unwrap();
    assert!(gvar.header().uses_32bit_offsets());
    assert_eq!(gvar.header().glyph_count, 3);
    assert!(gvar.glyph_variation_set(gid0, 8).unwrap().is_none());
    assert!(gvar.glyph_variation_set(gid2, 8).unwrap().is_none());

    // Peak at (0.5, 0.0) gives full delta (+50, +40); at (1.0, 0.0) intermediate tent returns 0.
    let at_peak = gvar
        .interpolate_outline(gid1, &base, phantom, &[0.5, 0.0])
        .unwrap();
    assert!((at_peak.outline.contours[0].points[2].x - 150.0).abs() < 1e-4);
    assert!((at_peak.outline.contours[0].points[2].y - 140.0).abs() < 1e-4);

    let at_end = gvar
        .interpolate_outline(gid1, &base, phantom, &[1.0, 0.0])
        .unwrap();
    assert_eq!(at_end.applied_tuple_count, 0);
    assert!((at_end.outline.contours[0].points[2].x - 100.0).abs() < 1e-6);

    // Truncated input error safety.
    assert!(matches!(
        GvarTable::parse(&bytes[..10]),
        Err(GvarError::Truncated(_))
    ));
}

// ============================================================================
// Test 14: WOFF 2.0 `UIntBase128` & `255UInt16` Codecs
// ============================================================================

#[test]
fn test_woff2_uintbase128_and_255uint16_codecs() {
    let base128_vals = [
        0u32,
        1,
        127,
        128,
        255,
        16_383,
        16_384,
        2_097_151,
        268_435_455,
        u32::MAX,
    ];
    for &val in &base128_vals {
        let mut buf = Vec::new();
        write_uint_base128(val, &mut buf);
        let mut cursor = 0;
        let decoded = read_uint_base128(&buf, &mut cursor).unwrap();
        assert_eq!(decoded, val);
        assert_eq!(cursor, buf.len());
    }

    // Strict WOFF2 rejections: leading 0x80 and 32-bit overflow.
    let mut c = 0;
    assert_eq!(
        read_uint_base128(&[0x80, 0x01], &mut c),
        Err(Woff2Error::InvalidBase128LeadingZero(0))
    );
    c = 0;
    assert_eq!(
        read_uint_base128(&[0xFF, 0xFF, 0xFF, 0xFF, 0x7F], &mut c),
        Err(Woff2Error::Base128Overflow(0))
    );

    let u16_vals = [
        0u16, 1, 252, 253, 505, 506, 508, 758, 759, 761, 762, 1000, 65_535,
    ];
    for &val in &u16_vals {
        let mut buf = Vec::new();
        write_255_uint16(val, &mut buf);
        if val < 253 {
            assert_eq!(buf.len(), 1);
        } else if val < 253 * 2 + 256 {
            assert_eq!(buf.len(), 2);
        } else {
            assert_eq!(buf.len(), 3);
        }
        let mut cursor = 0;
        let decoded = read_255_uint16(&buf, &mut cursor).unwrap();
        assert_eq!(decoded, val);
        assert_eq!(cursor, buf.len());
    }
}

// ============================================================================
// Test 15: WOFF 2.0 Header & 64-Known-Tag Directory Parser
// ============================================================================

#[test]
fn test_woff2_header_and_64_known_tag_directory_parser() {
    let entries = vec![
        Woff2TableEntry {
            tag: *b"cmap",
            flags: 0,
            known_tag_index: 0,
            transform_version: 0,
            is_transformed: false,
            orig_length: 512,
            transform_length: None,
        },
        Woff2TableEntry {
            tag: *b"glyf",
            flags: 10,
            known_tag_index: 10,
            transform_version: 0,
            is_transformed: true,
            orig_length: 4096,
            transform_length: Some(1800),
        },
        Woff2TableEntry {
            tag: *b"loca",
            flags: 11,
            known_tag_index: 11,
            transform_version: 0,
            is_transformed: true,
            orig_length: 256,
            transform_length: Some(0),
        },
        Woff2TableEntry {
            tag: *b"gvar",
            flags: 48,
            known_tag_index: 48,
            transform_version: 0,
            is_transformed: false,
            orig_length: 1024,
            transform_length: None,
        },
        Woff2TableEntry {
            tag: *b"Sill",
            flags: 62,
            known_tag_index: 62,
            transform_version: 0,
            is_transformed: false,
            orig_length: 64,
            transform_length: None,
        },
        Woff2TableEntry {
            tag: *b"CUST",
            flags: 63,
            known_tag_index: 63,
            transform_version: 0,
            is_transformed: false,
            orig_length: 128,
            transform_length: None,
        },
    ];

    let payload = [0xAAu8; 32];
    let woff2 = encode_woff2_header_and_directory(0x0001_0000, 6200, &entries, &payload);
    let dir = parse_woff2_directory(&woff2).unwrap();

    assert_eq!(dir.header.signature, WOFF2_SIGNATURE);
    assert_eq!(dir.header.num_tables, 6);
    assert_eq!(dir.tables.len(), 6);
    assert!(dir.find_table(b"glyf").unwrap().is_transformed);
    assert_eq!(
        dir.find_table(b"glyf").unwrap().transform_length,
        Some(1800)
    );
    assert_eq!(dir.find_table(b"loca").unwrap().transform_length, Some(0));
    assert_eq!(dir.find_table(b"CUST").unwrap().known_tag_index, 63);
    assert_eq!(
        dir.expected_uncompressed_stream_size(),
        (512 + 1800) + 1024 + 64 + 128
    );
    assert_eq!(dir.compressed_data_offset + payload.len(), woff2.len());

    // Malformed signature & non-zero reserved rejections.
    let mut bad_sig = woff2.clone();
    bad_sig[0] = b'X';
    assert!(matches!(
        parse_woff2_header(&bad_sig),
        Err(Woff2Error::InvalidSignature(_))
    ));
    let mut bad_res = woff2.clone();
    bad_res[15] = 1;
    assert_eq!(
        parse_woff2_header(&bad_res),
        Err(Woff2Error::NonZeroReserved(1))
    );
}

// ============================================================================
// Test 16: WOFF 2.0 Table 6 Triplet Coordinate Codec (All 6 Flag Ranges)
// ============================================================================

#[test]
fn test_woff2_triplet_codec_all_128_ranges() {
    let samples: [(i16, i16, bool); 22] = [
        // 0..10: dx == 0
        (0, 0, true),
        (0, 1, true),
        (0, -1, false),
        (0, 512, true),
        (0, -1279, false),
        // 10..20: dy == 0
        (1, 0, true),
        (-1, 0, false),
        (700, 0, true),
        (-1279, 0, false),
        // 20..84: 4-bit packed |dx|,|dy| in 1..=64
        (1, 1, true),
        (-16, 17, false),
        (33, -48, true),
        (-64, -64, false),
        // 84..120: 8-bit paired |dx|,|dy| in 1..=768
        (65, 65, true),
        (-257, 513, false),
        (768, -768, true),
        // 120..124: 12-bit paired |dx|,|dy| < 4096
        (1000, 2000, true),
        (-4095, 3000, false),
        (0, 2500, true),
        // 124..128: 16-bit paired
        (5000, -6000, true),
        (-12000, 15000, false),
        (20000, 0, true),
    ];

    let mut flags = Vec::new();
    let mut glyph_stream = Vec::new();
    for &(dx, dy, on_curve) in &samples {
        encode_triplet(dx, dy, on_curve, &mut flags, &mut glyph_stream);
    }

    let mut cursor = 0usize;
    for (idx, &(exp_dx, exp_dy, exp_on)) in samples.iter().enumerate() {
        let (dx, dy, on_curve) = decode_triplet(flags[idx], &glyph_stream, &mut cursor).unwrap();
        assert_eq!(
            (dx, dy, on_curve),
            (exp_dx, exp_dy, exp_on),
            "triplet mismatch at sample {idx}"
        );
    }
    assert_eq!(cursor, glyph_stream.len());
}

// ============================================================================
// Test 17: WOFF 2.0 Transformed `glyf`/`loca` Reconstruction (Simple + Composite)
// ============================================================================

#[test]
fn test_woff2_transformed_glyf_loca_reconstruction_simple_and_composite() {
    let simple_contours = vec![
        vec![
            (100, 0, true),
            (600, 0, true),
            (600, 700, true),
            (100, 700, true),
        ],
        vec![(220, 150, true), (350, 500, false), (480, 150, true)],
    ];
    let simple_instr = vec![0xB0, 0x01, 0x2B];

    let comp_components = vec![
        CompositeComponent {
            flags: 0x0001 | 0x0002, // ARG_1_AND_2_ARE_WORDS | ARGS_ARE_XY_VALUES
            glyph_index: 1,
            arg1: 120,
            arg2: 40,
            transform_len: 0,
            transform_raw: [0; 4],
        },
        CompositeComponent {
            flags: 0x0001 | 0x0002 | 0x0008, // + WE_HAVE_A_SCALE
            glyph_index: 1,
            arg1: 300,
            arg2: 0,
            transform_len: 1,
            transform_raw: [0x2000, 0, 0, 0], // 0.5 in F2DOT14
        },
    ];

    let inputs = vec![
        GlyphTransformInput::Empty,
        GlyphTransformInput::Simple(SimpleGlyphInput {
            contours: simple_contours.clone(),
            instructions: simple_instr,
            explicit_bbox: None,
            overlap_simple: true,
        }),
        GlyphTransformInput::Composite(CompositeGlyphInput {
            bbox: [100, 0, 900, 740],
            components: comp_components,
            instructions: vec![0x00, 0x01],
        }),
    ];

    for index_format in [0u16, 1u16] {
        let transformed = encode_transformed_glyf(&inputs, index_format);
        let reconstructed = reconstruct_woff2_glyf_loca(&transformed).unwrap();

        assert_eq!(reconstructed.num_glyphs, 3);
        assert_eq!(reconstructed.empty_glyph_count, 1);
        assert_eq!(reconstructed.simple_glyph_count, 1);
        assert_eq!(reconstructed.composite_glyph_count, 1);

        // Glyph 0: empty.
        assert!(reconstructed.glyph_slice(0).unwrap().is_empty());

        // Glyph 1: re-parse reconstructed SFNT simple glyph and check EVERY point identically!
        let g1_slice = reconstructed.glyph_slice(1).unwrap();
        let parsed = GlyphOutline::from_raw_glyf_simple(g1_slice, 1000, 700.0, 100.0).unwrap();
        assert_eq!(parsed.contours.len(), 2);
        for (ci, exp_contour) in simple_contours.iter().enumerate() {
            assert_eq!(parsed.contours[ci].points.len(), exp_contour.len());
            for (pi, &(ex, ey, eon)) in exp_contour.iter().enumerate() {
                let pt = parsed.contours[ci].points[pi];
                assert_eq!(pt.x as i16, ex);
                assert_eq!(pt.y as i16, ey);
                assert_eq!(pt.on_curve, eon);
            }
        }
        assert_eq!(reconstructed.glyphs[1].bbox, [100, 0, 600, 700]);

        // Glyph 2: composite header (`numberOfContours == -1`) and exact explicit bbox.
        let g2_slice = reconstructed.glyph_slice(2).unwrap();
        assert_eq!(i16::from_be_bytes([g2_slice[0], g2_slice[1]]), -1);
        assert_eq!(reconstructed.glyphs[2].bbox, [100, 0, 900, 740]);

        // Verify SFNT container assembly produces exact `0xB1B0AFBA` whole-font checksum!
        let mut tables = BTreeMap::new();
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[50..52].copy_from_slice(&index_format.to_be_bytes());
        tables.insert(*b"head", head);
        tables.insert(*b"glyf", reconstructed.glyf.clone());
        tables.insert(*b"loca", reconstructed.loca.clone());

        let sfnt = assemble_sfnt_from_tables(0x0001_0000, &tables);
        assert_eq!(sfnt_table_checksum(&sfnt, false), 0xB1B0_AFBA);
    }
}

// ============================================================================
// Test 18: Unified `FontRasterHintEngine` End-to-End Pipeline & Determinism
// ============================================================================

#[test]
fn test_font_raster_hint_engine_end_to_end_and_determinism() {
    let hangul = make_hangul_square_glyph();
    let total_pts = hangul.total_point_count();

    // Build a 1-axis weight variation `gvar` widening all horizontal strokes slightly.
    let mut builder = GvarBuilder::new(1, false);
    let bold_idx = builder.add_shared_tuple(vec![1.0]);
    let mut dx = vec![0i32; total_pts + 4];
    let mut dy = vec![0i32; total_pts + 4];
    // Expand right side of each bar by +20 and top of top_bar by +20.
    dx[1] = 20;
    dx[2] = 20;
    dy[2] = 20;
    dy[3] = 20;
    dx[total_pts + 1] = 20; // right phantom point -> advance width +20
    let gid = builder.push_glyph(GvarGlyphSpec {
        shared_points: Some(PointNumberSet::All),
        tuples: vec![GvarTupleSpec {
            peak: vec![1.0],
            shared_tuple_index: Some(bold_idx),
            intermediate: None,
            private_points: None,
            deltas_x: dx,
            deltas_y: dy,
        }],
    });
    let gvar_bytes = builder.build();
    let gvar = GvarTable::parse(&gvar_bytes).unwrap();

    let cfg = GlyphRasterConfig::new(16.0, 1000)
        .with_hinting_mode(HintingMode::AutoFull)
        .with_script_hint(ScriptHintProfile::Hangul)
        .with_sdf(SdfMode::Msdf, 4.0, 2)
        .with_variation_coords(vec![0.5]);

    let mut engine = FontRasterHintEngine::new(cfg);
    engine.calibrate_cjk_metrics(1000, 880.0, -120.0);
    engine.calibrate_latin_metrics(1000, 800.0, -200.0, 720.0, 520.0);

    let run1 = engine
        .process_glyph(gid, &hangul, Some(&gvar), None)
        .unwrap();
    let run2 = engine
        .process_glyph(gid, &hangul, Some(&gvar), None)
        .unwrap();

    assert_eq!(run1.pipeline_hash, run2.pipeline_hash);
    assert_eq!(run1.hinted, run2.hinted);
    assert_eq!(run1.sdf.rgba8, run2.sdf.rgba8);
    assert_eq!(run1.sdf.deterministic_hash(), run2.sdf.deterministic_hash());
    assert_eq!(
        run1.variable_outline.as_ref().unwrap().applied_tuple_count,
        1
    );

    // Changing variation coordinate must deterministically alter the pipeline output hash.
    engine.config.variation_coords = vec![1.0];
    let run_bold = engine
        .process_glyph(gid, &hangul, Some(&gvar), None)
        .unwrap();
    assert_ne!(run1.pipeline_hash, run_bold.pipeline_hash);
}

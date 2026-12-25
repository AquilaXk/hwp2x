//! Comprehensive verification tests for the pure-Rust 2D analytical software rasterizer,
//! shaders, Porter-Duff / W3C blend modes, and clip containment.

use super::*;
use crate::paint::{
    BlendMode, BorderLineStyle, ClipShape, FillRule, GradientStop, HatchStyle, LayerNode, LineCap,
    LineJoin, PaintBrush, PaintColor, PaintCommand, PaintPlane, SceneLayerTree, SpreadMode,
    StrokeStyle, Transform2D, VectorPath,
};
use crate::units::RectPx;
use std::f64::consts::{PI, TAU};

fn rect_px(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn polygon_area(pts: &[(f64, f64)]) -> f64 {
    let n = pts.len();
    let mut sum = 0.0;
    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    0.5 * sum.abs()
}

fn make_star_polygon(
    cx: f64,
    cy: f64,
    r_outer: f64,
    r_inner: f64,
    points: usize,
) -> Vec<(f64, f64)> {
    let mut verts = Vec::with_capacity(points * 2);
    for i in 0..(points * 2) {
        let angle = -PI * 0.5 + (i as f64) * PI / (points as f64);
        let r = if i % 2 == 0 { r_outer } else { r_inner };
        verts.push((cx + r * angle.cos(), cy + r * angle.sin()));
    }
    verts
}

fn make_pentagram_path(cx: f64, cy: f64, r: f64) -> VectorPath {
    let mut pts = Vec::with_capacity(5);
    for i in 0..5 {
        let angle = -PI * 0.5 + (i as f64) * (2.0 * TAU / 5.0);
        pts.push((cx + r * angle.cos(), cy + r * angle.sin()));
    }
    VectorPath::from_polygon(&pts, true)
}

#[test]
fn analytical_coverage_rect_exact_fractional_area_and_rle_compression() {
    let mut rast = EdgeRasterizer::new();

    // Subpixel fractional rectangle: exact area = 33.4 * 21.6 = 721.44 px^2.
    let w = 33.4;
    let h = 21.6;
    let rect = VectorPath::from_rect(10.35, 7.25, w, h);
    let spans = rast.rasterize_path(&rect, 64, 48, FillRule::NonZero, None, None);

    let exact_area = w * h;
    let raster_area = spans.total_coverage_area();
    let rel_err = (raster_area - exact_area).abs() / exact_area;
    assert!(
        rel_err < 0.005,
        "fractional rect area mismatch: raster={raster_area:.4}, exact={exact_area:.4}, rel_err={rel_err:.5}"
    );

    // Interior scanline y = 15 should compress into exactly 3 RLE spans:
    // left AA pixel (x=10), solid interior run (x=11..43, len=32, cov=255), right AA pixel (x=43).
    let row = spans.row_spans(15);
    assert_eq!(
        row.len(),
        3,
        "expected 3 RLE spans on interior row, got {row:?}"
    );
    assert_eq!(row[0].x, 10);
    assert_eq!(row[0].len, 1);
    assert!(row[0].coverage > 150 && row[0].coverage < 180); // ~0.65 * 255 = 166
    assert_eq!(row[1], CoverageSpan::new(11, 32, 255));
    assert_eq!(row[2].x, 43);
    assert_eq!(row[2].len, 1);
    assert!(row[2].coverage > 180 && row[2].coverage < 205); // ~0.75 * 255 = 191
}

#[test]
fn analytical_coverage_circle_and_ellipse_match_geometric_area_within_one_percent() {
    let mut rast = EdgeRasterizer::new();

    let r = 30.0;
    let circle = VectorPath::from_ellipse(50.0, 50.0, r, r);
    let spans = rast.rasterize_path(&circle, 100, 100, FillRule::NonZero, None, None);
    let exact_circle_area = PI * r * r;
    let raster_circle_area = spans.total_coverage_area();
    let circle_err = (raster_circle_area - exact_circle_area).abs() / exact_circle_area;
    assert!(
        circle_err < 0.01,
        "circle area error {circle_err:.5} >= 1% (raster={raster_circle_area:.2}, exact={exact_circle_area:.2})"
    );

    let rx = 36.5;
    let ry = 19.25;
    let ellipse = VectorPath::from_ellipse(60.0, 40.0, rx, ry);
    let espans = rast.rasterize_path(&ellipse, 120, 80, FillRule::NonZero, None, None);
    let exact_ellipse_area = PI * rx * ry;
    let raster_ellipse_area = espans.total_coverage_area();
    let ellipse_err = (raster_ellipse_area - exact_ellipse_area).abs() / exact_ellipse_area;
    assert!(
        ellipse_err < 0.01,
        "ellipse area error {ellipse_err:.5} >= 1% (raster={raster_ellipse_area:.2}, exact={exact_ellipse_area:.2})"
    );
}

#[test]
fn analytical_coverage_star_polygon_and_pentagram_fill_rules() {
    let mut rast = EdgeRasterizer::new();

    // 5-pointed simple star polygon.
    let verts = make_star_polygon(60.0, 60.0, 42.0, 17.0, 5);
    let exact_area = polygon_area(&verts);
    let star_path = VectorPath::from_polygon(&verts, true);
    let spans = rast.rasterize_path(&star_path, 120, 120, FillRule::NonZero, None, None);
    let raster_area = spans.total_coverage_area();
    let rel_err = (raster_area - exact_area).abs() / exact_area;
    assert!(
        rel_err < 0.01,
        "star polygon area error {rel_err:.5} >= 1% (raster={raster_area:.2}, exact={exact_area:.2})"
    );

    // Self-intersecting pentagram: center has winding 2 -> filled in NonZero, hollow in EvenOdd.
    let pentagram = make_pentagram_path(60.0, 60.0, 40.0);
    let nz = rast.rasterize_path(&pentagram, 120, 120, FillRule::NonZero, None, None);
    let eo = rast.rasterize_path(&pentagram, 120, 120, FillRule::EvenOdd, None, None);
    assert_eq!(
        nz.coverage_at(60, 60),
        255,
        "pentagram center must be filled in NonZero"
    );
    assert_eq!(
        eo.coverage_at(60, 60),
        0,
        "pentagram center must be hollow in EvenOdd"
    );
    assert!(nz.total_coverage_area() > eo.total_coverage_area() + 100.0);
}

#[test]
fn quadratic_bezier_parabolic_arch_area_accuracy() {
    let mut rast = EdgeRasterizer::new();
    // Quadratic Bezier from (10, 70) through control (60, 10) to (110, 70).
    // Base = 100, peak height at t=0.5 is 30 -> exact parabolic arch area = (2/3) * 100 * 30 = 2000.
    let mut arch = VectorPath::new();
    arch.move_to(10.0, 70.0)
        .quad_to(60.0, 10.0, 110.0, 70.0)
        .close();
    let spans = rast.rasterize_path(&arch, 120, 80, FillRule::NonZero, None, None);
    let exact = (2.0 / 3.0) * 100.0 * 30.0;
    let actual = spans.total_coverage_area();
    let rel_err = (actual - exact).abs() / exact;
    assert!(
        rel_err < 0.01,
        "quadratic arch area error {rel_err:.5} >= 1% (actual={actual:.2}, exact={exact:.2})"
    );
}

#[test]
fn concentric_rings_nonzero_vs_evenodd_same_and_opposite_winding() {
    let mut rast = EdgeRasterizer::new();
    let r_out = 40.0;
    let r_in = 20.0;

    // Same winding (both clockwise from VectorPath::from_ellipse).
    let mut same_winding = VectorPath::from_ellipse(50.0, 50.0, r_out, r_out);
    same_winding
        .verbs
        .extend(VectorPath::from_ellipse(50.0, 50.0, r_in, r_in).verbs);

    let nz_same = rast.rasterize_path(&same_winding, 100, 100, FillRule::NonZero, None, None);
    let eo_same = rast.rasterize_path(&same_winding, 100, 100, FillRule::EvenOdd, None, None);

    assert_eq!(
        nz_same.coverage_at(50, 50),
        255,
        "same-winding NonZero fills inner hole"
    );
    assert_eq!(
        eo_same.coverage_at(50, 50),
        0,
        "same-winding EvenOdd punches inner hole"
    );
    assert_eq!(
        eo_same.coverage_at(80, 50),
        255,
        "ring band must be filled in EvenOdd"
    );

    let exact_outer = PI * r_out * r_out;
    let exact_ring = PI * (r_out * r_out - r_in * r_in);
    assert!((nz_same.total_coverage_area() - exact_outer).abs() / exact_outer < 0.01);
    assert!((eo_same.total_coverage_area() - exact_ring).abs() / exact_ring < 0.01);

    // Opposite winding (outer CW, inner CCW polygon).
    let n = 96;
    let outer_pts: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let a = (i as f64) * TAU / (n as f64);
            (50.0 + r_out * a.cos(), 50.0 + r_out * a.sin())
        })
        .collect();
    let inner_pts_ccw: Vec<(f64, f64)> = (0..n)
        .rev()
        .map(|i| {
            let a = (i as f64) * TAU / (n as f64);
            (50.0 + r_in * a.cos(), 50.0 + r_in * a.sin())
        })
        .collect();

    let mut opp_winding = VectorPath::from_polygon(&outer_pts, true);
    opp_winding
        .verbs
        .extend(VectorPath::from_polygon(&inner_pts_ccw, true).verbs);

    let nz_opp = rast.rasterize_path(&opp_winding, 100, 100, FillRule::NonZero, None, None);
    let eo_opp = rast.rasterize_path(&opp_winding, 100, 100, FillRule::EvenOdd, None, None);
    assert_eq!(nz_opp.coverage_at(50, 50), 0);
    assert_eq!(eo_opp.coverage_at(50, 50), 0);
    assert!((nz_opp.total_coverage_area() - exact_ring).abs() / exact_ring < 0.01);
    assert!((eo_opp.total_coverage_area() - exact_ring).abs() / exact_ring < 0.01);
}

#[test]
fn linear_gradient_shader_all_spread_modes() {
    let stops = [
        GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
        GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
    ];

    // Gradient defined on x in [20, 40] (span = 20px), sampled over x in [0, 80).
    let pad = LinearGradientShader::new(20.0, 0.0, 40.0, 0.0, &stops, SpreadMode::Pad);
    let reflect = LinearGradientShader::new(20.0, 0.0, 40.0, 0.0, &stops, SpreadMode::Reflect);
    let repeat = LinearGradientShader::new(20.0, 0.0, 40.0, 0.0, &stops, SpreadMode::Repeat);

    let mut row_pad = vec![0u32; 80];
    let mut row_ref = vec![0u32; 80];
    let mut row_rep = vec![0u32; 80];
    pad.shade_span(0, 0, &mut row_pad);
    reflect.shade_span(0, 0, &mut row_ref);
    repeat.shade_span(0, 0, &mut row_rep);

    // At x = 5 (px = 5.5, t = -0.725):
    // Pad -> t = 0.0 (pure red)
    // Reflect -> |-0.725| = 0.725 (mostly blue)
    // Repeat -> 0.275 (mostly red with some blue)
    let c_pad_neg = unpremultiply_to_rgba(row_pad[5]);
    let c_ref_neg = unpremultiply_to_rgba(row_ref[5]);
    let c_rep_neg = unpremultiply_to_rgba(row_rep[5]);
    assert_eq!(c_pad_neg, [255, 0, 0, 255]);
    assert!(
        c_ref_neg[2] > c_ref_neg[0],
        "reflect at t=-0.725 should be bluish: {c_ref_neg:?}"
    );
    assert!(
        c_rep_neg[0] > c_rep_neg[2],
        "repeat at t=-0.725 (0.275) should be reddish: {c_rep_neg:?}"
    );

    // At x = 45 (px = 45.5, t = 1.275):
    // Pad -> 1.0 (pure blue)
    // Reflect -> 2.0 - 1.275 = 0.725 (mostly blue: b ~ 185)
    // Repeat -> 0.275 (mostly red: r ~ 185)
    let c_pad_pos = unpremultiply_to_rgba(row_pad[45]);
    let c_ref_pos = unpremultiply_to_rgba(row_ref[45]);
    let c_rep_pos = unpremultiply_to_rgba(row_rep[45]);
    assert_eq!(c_pad_pos, [0, 0, 255, 255]);
    assert!(
        (i16::from(c_ref_pos[2]) - 185).abs() <= 2,
        "reflect at t=1.275: {c_ref_pos:?}"
    );
    assert!(
        (i16::from(c_rep_pos[0]) - 185).abs() <= 2,
        "repeat at t=1.275: {c_rep_pos:?}"
    );

    // At x = 59 (px = 59.5, t = 1.975):
    // Reflect -> 0.025 (almost pure red!)
    // Repeat -> 0.975 (almost pure blue!)
    let c_ref_far = unpremultiply_to_rgba(row_ref[59]);
    let c_rep_far = unpremultiply_to_rgba(row_rep[59]);
    assert!(
        c_ref_far[0] > 240 && c_ref_far[2] < 15,
        "reflect near t=2: {c_ref_far:?}"
    );
    assert!(
        c_rep_far[2] > 240 && c_rep_far[0] < 15,
        "repeat near t=2: {c_rep_far:?}"
    );
}

#[test]
fn radial_two_point_conical_gradient_and_spread_modes() {
    let stops = [
        GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
        GradientStop::new(1.0, PaintColor::rgb(0, 255, 0)),
    ];

    // Concentric radial gradient with Pad / Reflect / Repeat.
    let pad =
        RadialGradientShader::from_focal(50.0, 50.0, 20.0, 50.0, 50.0, &stops, SpreadMode::Pad);
    let reflect =
        RadialGradientShader::from_focal(50.0, 50.0, 20.0, 50.0, 50.0, &stops, SpreadMode::Reflect);
    let repeat =
        RadialGradientShader::from_focal(50.0, 50.0, 20.0, 50.0, 50.0, &stops, SpreadMode::Repeat);

    let mut p_row = vec![0u32; 100];
    let mut rf_row = vec![0u32; 100];
    let mut rp_row = vec![0u32; 100];
    pad.shade_span(0, 50, &mut p_row);
    reflect.shade_span(0, 50, &mut rf_row);
    repeat.shade_span(0, 50, &mut rp_row);

    // Center (x=50, dist ~ 0.7px -> almost pure red).
    assert!(unpremultiply_to_rgba(p_row[50])[0] > 240);
    // At x = 85 (px = 85.5, dist ~ 35.5, t = 1.775):
    // Pad -> 1.0 (pure green)
    // Reflect -> 2.0 - 1.775 = 0.225 (mostly red)
    // Repeat -> 0.775 (mostly green)
    let c_p = unpremultiply_to_rgba(p_row[85]);
    let c_rf = unpremultiply_to_rgba(rf_row[85]);
    let c_rp = unpremultiply_to_rgba(rp_row[85]);
    assert_eq!(c_p, [0, 255, 0, 255]);
    assert!(
        c_rf[0] > 180 && c_rf[1] < 80,
        "radial reflect at t=1.775: {c_rf:?}"
    );
    assert!(
        c_rp[1] > 180 && c_rp[0] < 80,
        "radial repeat at t=1.775: {c_rp:?}"
    );

    // Genuine two-point conical gradient where start circle (20, 50, r=5) is outside end circle (70, 50, r=15).
    // Cone narrows to apex at t = -0.5 -> x = -5, so points at x = 0, y = 90 are strictly outside the cone.
    let conical = RadialGradientShader::new_two_point(
        20.0,
        50.0,
        5.0,
        70.0,
        50.0,
        15.0,
        &stops,
        SpreadMode::Pad,
    );
    assert!(
        conical.eval_t(0.5, 90.5).is_none(),
        "point outside 2-point cone must yield None"
    );
    let t_start = conical.eval_t(20.0, 55.0).expect("point on start circle");
    assert!(
        (0.0..0.2).contains(&t_start),
        "start circle rim t={t_start}"
    );
    let t_mid = conical
        .eval_t(45.0, 50.0)
        .expect("midpoint along cone axis");
    assert!(t_mid > 0.3 && t_mid < 0.9, "axis midpoint t={t_mid}");
}

#[test]
fn sweep_conical_and_square_gradients_all_spread_modes() {
    let stops = [
        GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
        GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
    ];

    // 180-degree (PI) sweep conical starting at 0 rad (+X axis), testing Pad / Reflect / Repeat on upper half (y < 50).
    let sw_pad = SweepConicalShader::new_with_sweep(50.0, 50.0, 0.0, PI, &stops, SpreadMode::Pad);
    let sw_ref =
        SweepConicalShader::new_with_sweep(50.0, 50.0, 0.0, PI, &stops, SpreadMode::Reflect);
    let sw_rep =
        SweepConicalShader::new_with_sweep(50.0, 50.0, 0.0, PI, &stops, SpreadMode::Repeat);

    // Angle = 270 deg (3*PI/2 -> directly above center at x=50, y=20): t = 1.5!
    // Pad -> 1.0 (blue), Reflect -> 0.5 (purple 128,0,128), Repeat -> 0.5 (purple 128,0,128).
    // Angle = 315 deg (7*PI/4 -> x=70, y=30): t = 1.75!
    // Pad -> 1.0 (blue), Reflect -> 0.25 (mostly red), Repeat -> 0.75 (mostly blue).
    let mut px_pad = [0u32; 1];
    let mut px_ref = [0u32; 1];
    let mut px_rep = [0u32; 1];
    sw_pad.shade_span(70, 30, &mut px_pad);
    sw_ref.shade_span(70, 30, &mut px_ref);
    sw_rep.shade_span(70, 30, &mut px_rep);
    assert_eq!(unpremultiply_to_rgba(px_pad[0]), [0, 0, 255, 255]);
    assert!(
        unpremultiply_to_rgba(px_ref[0])[0] > 170,
        "sweep reflect at t=1.75"
    );
    assert!(
        unpremultiply_to_rgba(px_rep[0])[2] > 170,
        "sweep repeat at t=1.75"
    );

    // Square gradient centered in [20, 60] x [20, 60] (center=(40,40), half=20).
    let sq_rect = rect_px(20.0, 20.0, 40.0, 40.0);
    let sq_pad = SquareGradientShader::new(sq_rect, &stops, SpreadMode::Pad);
    let sq_ref = SquareGradientShader::new(sq_rect, &stops, SpreadMode::Reflect);
    let sq_rep = SquareGradientShader::new(sq_rect, &stops, SpreadMode::Repeat);

    // Center (40, 40): t ~ 0.025 (red).
    let mut center = [0u32; 1];
    sq_pad.shade_span(40, 40, &mut center);
    assert!(unpremultiply_to_rgba(center[0])[0] > 240);

    // Outside rect at (75, 40): dx = |75.5 - 40| / 20 = 1.775, dy ~ 0 -> t = 1.775.
    let mut o_pad = [0u32; 1];
    let mut o_ref = [0u32; 1];
    let mut o_rep = [0u32; 1];
    sq_pad.shade_span(75, 40, &mut o_pad);
    sq_ref.shade_span(75, 40, &mut o_ref);
    sq_rep.shade_span(75, 40, &mut o_rep);
    assert_eq!(unpremultiply_to_rgba(o_pad[0]), [0, 0, 255, 255]);
    assert!(
        unpremultiply_to_rgba(o_ref[0])[0] > 180,
        "square reflect at t=1.775"
    );
    assert!(
        unpremultiply_to_rgba(o_rep[0])[2] > 180,
        "square repeat at t=1.775"
    );

    // Chebyshev symmetry: (55, 45) has max(15.5, 5.5)/20 == (45, 55) max(5.5, 15.5)/20.
    let mut s1 = [0u32; 1];
    let mut s2 = [0u32; 1];
    sq_pad.shade_span(55, 45, &mut s1);
    sq_pad.shade_span(45, 55, &mut s2);
    assert_eq!(s1[0], s2[0], "square gradient must be Chebyshev-symmetric");
}

#[test]
fn hatch_shader_all_six_antialiased_patterns() {
    let fg = PaintColor::rgb(0, 0, 0);
    let bg = Some(PaintColor::WHITE);
    let styles = [
        HatchStyle::Horizontal,
        HatchStyle::Vertical,
        HatchStyle::BackSlash,
        HatchStyle::Slash,
        HatchStyle::Cross,
        HatchStyle::CrossDiagonal,
    ];

    for style in styles {
        let shader = HatchShader::new_px(style, fg, bg, 6.0, 1.2);
        let mut dark = 0usize;
        let mut bright = 0usize;
        let mut aa_mid = 0usize;
        let mut row = vec![0u32; 32];
        for y in 0..32 {
            shader.shade_span(0, y, &mut row);
            for &p in &row {
                let rgba = unpremultiply_to_rgba(p);
                assert_eq!(rgba[3], 255);
                if rgba[0] < 60 {
                    dark += 1;
                } else if rgba[0] >= 250 {
                    bright += 1;
                } else {
                    aa_mid += 1;
                }
            }
        }
        assert!(dark > 0, "{style:?} must produce foreground hatch lines");
        assert!(bright > 0, "{style:?} must produce background gaps");
        assert!(
            aa_mid > 0,
            "{style:?} must produce anti-aliased edge pixels"
        );
    }

    // Horizontal must be invariant along X; Vertical must be invariant along Y.
    let horiz = HatchShader::new_px(HatchStyle::Horizontal, fg, bg, 6.0, 1.0);
    let mut hrow = vec![0u32; 24];
    horiz.shade_span(0, 3, &mut hrow);
    assert!(hrow.iter().all(|&p| p == hrow[0]));

    let vert = HatchShader::new_px(HatchStyle::Vertical, fg, bg, 6.0, 1.0);
    let mut vrow0 = vec![0u32; 24];
    let mut vrow1 = vec![0u32; 24];
    vert.shade_span(0, 0, &mut vrow0);
    vert.shade_span(0, 17, &mut vrow1);
    assert_eq!(vrow0, vrow1);
}

#[test]
fn image_pattern_shader_nearest_bilinear_and_affine_transform() {
    // 2x2 RGBA checkerboard: (0,0)=Red, (1,0)=Green, (0,1)=Blue, (1,1)=White.
    let tex: [u8; 16] = [
        255, 0, 0, 255, // (0,0) Red
        0, 255, 0, 255, // (1,0) Green
        0, 0, 255, 255, // (0,1) Blue
        255, 255, 255, 255, // (1,1) White
    ];

    // 4x upscale (forward = scale(4, 4) -> inverse = scale(0.25, 0.25)).
    let fwd_scale = Transform2D::scale(4.0, 4.0);
    let nearest = ImagePatternShader::from_rgba8(
        2,
        2,
        &tex,
        ImageFilterMode::Nearest,
        SpreadMode::Repeat,
        SpreadMode::Repeat,
        Transform2D::identity(),
    )
    .with_forward_transform(&fwd_scale)
    .expect("invertible scale");

    let bilinear = ImagePatternShader::from_rgba8(
        2,
        2,
        &tex,
        ImageFilterMode::Bilinear,
        SpreadMode::Repeat,
        SpreadMode::Repeat,
        Transform2D::identity(),
    )
    .with_forward_transform(&fwd_scale)
    .expect("invertible scale");

    let mut n_row = vec![0u32; 8];
    let mut b_row = vec![0u32; 8];
    nearest.shade_span(0, 1, &mut n_row);
    bilinear.shade_span(0, 1, &mut b_row);

    // Nearest gives pure Red on x=0..4 and pure Green on x=4..8.
    assert_eq!(unpremultiply_to_rgba(n_row[0]), [255, 0, 0, 255]);
    assert_eq!(unpremultiply_to_rgba(n_row[3]), [255, 0, 0, 255]);
    assert_eq!(unpremultiply_to_rgba(n_row[4]), [0, 255, 0, 255]);

    // Bilinear blends smoothly between Red and Green across x=3..4.
    let b3 = unpremultiply_to_rgba(b_row[3]);
    assert!(
        b3[0] > 80 && b3[1] > 40,
        "bilinear transition expected at x=3: {b3:?}"
    );

    // 90-degree rotation around origin + translation: (u,v) -> (-v + 2, u) maps:
    // (u=0.5, v=0.5) Red -> (1.5, 0.5) => canvas pixel (1, 0) must sample Red!
    // (u=1.5, v=0.5) Green -> (1.5, 1.5) => canvas pixel (1, 1) must sample Green!
    let fwd_rot = Transform2D::translate(2.0, 0.0).compose(&Transform2D::rotate_deg(90.0));
    let rotated = ImagePatternShader::from_rgba8(
        2,
        2,
        &tex,
        ImageFilterMode::Nearest,
        SpreadMode::Pad,
        SpreadMode::Pad,
        Transform2D::identity(),
    )
    .with_forward_transform(&fwd_rot)
    .expect("invertible rotation");

    let mut r0 = [0u32; 2];
    let mut r1 = [0u32; 2];
    rotated.shade_span(0, 0, &mut r0);
    rotated.shade_span(0, 1, &mut r1);
    assert_eq!(
        unpremultiply_to_rgba(r0[1]),
        [255, 0, 0, 255],
        "rotated (1,0) == Red"
    );
    assert_eq!(
        unpremultiply_to_rgba(r1[1]),
        [0, 255, 0, 255],
        "rotated (1,1) == Green"
    );
    assert_eq!(
        unpremultiply_to_rgba(r0[0]),
        [0, 0, 255, 255],
        "rotated (0,0) == Blue"
    );
    assert_eq!(
        unpremultiply_to_rgba(r1[0]),
        [255, 255, 255, 255],
        "rotated (0,1) == White"
    );
}

#[test]
fn porter_duff_all_operators_and_partial_coverage() {
    let src = premultiply_rgba(200, 100, 40, 180);
    let dst = premultiply_rgba(50, 160, 220, 200);

    // Clear -> 0
    assert_eq!(apply_porter_duff(src, dst, PorterDuffOp::Clear), 0);
    // Src / Dst
    assert_eq!(apply_porter_duff(src, dst, PorterDuffOp::Src), src);
    assert_eq!(apply_porter_duff(src, dst, PorterDuffOp::Dst), dst);

    // Verify all 13 Porter-Duff operators against floating-point reference equations.
    let (sr, sg, sb, sa) = unpack_premul(src);
    let (dr, dg, db, da) = unpack_premul(dst);
    let s = [
        sr as f64 / 255.0,
        sg as f64 / 255.0,
        sb as f64 / 255.0,
        sa as f64 / 255.0,
    ];
    let d = [
        dr as f64 / 255.0,
        dg as f64 / 255.0,
        db as f64 / 255.0,
        da as f64 / 255.0,
    ];

    for op in PorterDuffOp::ALL {
        let got = unpack_premul(apply_porter_duff(src, dst, op));
        let got_arr = [got.0, got.1, got.2, got.3];
        let (fs, fd) = match op {
            PorterDuffOp::Clear => (0.0, 0.0),
            PorterDuffOp::Src => (1.0, 0.0),
            PorterDuffOp::Dst => (0.0, 1.0),
            PorterDuffOp::SrcOver => (1.0, 1.0 - s[3]),
            PorterDuffOp::DstOver => (1.0 - d[3], 1.0),
            PorterDuffOp::SrcIn => (d[3], 0.0),
            PorterDuffOp::DstIn => (0.0, s[3]),
            PorterDuffOp::SrcOut => (1.0 - d[3], 0.0),
            PorterDuffOp::DstOut => (0.0, 1.0 - s[3]),
            PorterDuffOp::SrcAtop => (d[3], 1.0 - s[3]),
            PorterDuffOp::DstAtop => (1.0 - d[3], s[3]),
            PorterDuffOp::Xor => (1.0 - d[3], 1.0 - s[3]),
            PorterDuffOp::Plus => (1.0, 1.0),
        };
        for ch in 0..4 {
            let expected = ((s[ch] * fs + d[ch] * fd).min(1.0) * 255.0).round() as i16;
            assert!(
                (i16::from(got_arr[ch]) - expected).abs() <= 1,
                "PorterDuff::{op:?} ch={ch}: got={}, expected={expected}",
                got_arr[ch]
            );
        }
    }

    // Partial coverage on Clear must attenuate dst proportionally rather than zeroing it.
    let half_cleared = composite_pixel(
        src,
        dst,
        128,
        CompositeMode::PorterDuff(PorterDuffOp::Clear),
    );
    let (_, _, _, a_half) = unpack_premul(half_cleared);
    assert!(
        (i16::from(a_half) - 100).abs() <= 2,
        "half-covered Clear alpha={a_half}"
    );
}

#[test]
fn w3c_all_twelve_blend_modes_verified_against_exact_spec() {
    // Test multiple (cb, cs) pairs covering both <= 0.5 and > 0.5 regimes + semi-transparency.
    let test_cases: [([u8; 4], [u8; 4]); 3] = [
        // Opaque mid-dark over mid-bright
        ([180, 60, 210, 255], [70, 200, 90, 255]),
        // Opaque edge cases (0, 255, low cb <= 0.25 for SoftLight)
        ([255, 0, 140, 255], [40, 255, 30, 255]),
        // Semi-transparent over semi-transparent
        ([220, 80, 150, 180], [60, 190, 230, 200]),
    ];

    let ref_blend = |cb: f64, cs: f64, mode: BlendMode| -> f64 {
        match mode {
            BlendMode::Normal => cs,
            BlendMode::Multiply => cb * cs,
            BlendMode::Screen => cb + cs - cb * cs,
            BlendMode::Overlay => {
                if cb <= 0.5 {
                    2.0 * cb * cs
                } else {
                    1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
                }
            }
            BlendMode::Darken => cb.min(cs),
            BlendMode::Lighten => cb.max(cs),
            BlendMode::ColorDodge => {
                if cb <= 0.0 {
                    0.0
                } else if cs >= 1.0 {
                    1.0
                } else {
                    (cb / (1.0 - cs)).min(1.0)
                }
            }
            BlendMode::ColorBurn => {
                if cb >= 1.0 {
                    1.0
                } else if cs <= 0.0 {
                    0.0
                } else {
                    1.0 - ((1.0 - cb) / cs).min(1.0)
                }
            }
            BlendMode::HardLight => {
                if cs <= 0.5 {
                    2.0 * cb * cs
                } else {
                    1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
                }
            }
            BlendMode::SoftLight => {
                if cs <= 0.5 {
                    cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb)
                } else {
                    let d = if cb <= 0.25 {
                        ((16.0 * cb - 12.0) * cb + 4.0) * cb
                    } else {
                        cb.sqrt()
                    };
                    cb + (2.0 * cs - 1.0) * (d - cb)
                }
            }
            BlendMode::Difference => (cb - cs).abs(),
            BlendMode::Exclusion => cb + cs - 2.0 * cb * cs,
        }
    };

    for (src_rgba, dst_rgba) in test_cases {
        let src_p = premultiply_rgba(src_rgba[0], src_rgba[1], src_rgba[2], src_rgba[3]);
        let dst_p = premultiply_rgba(dst_rgba[0], dst_rgba[1], dst_rgba[2], dst_rgba[3]);

        // Reference computed from actual quantized premultiplied inputs.
        let (sr8, sg8, sb8, sa8) = unpack_premul(src_p);
        let (dr8, dg8, db8, da8) = unpack_premul(dst_p);
        let sa = f64::from(sa8) / 255.0;
        let da = f64::from(da8) / 255.0;
        let s_pre = [
            f64::from(sr8) / 255.0,
            f64::from(sg8) / 255.0,
            f64::from(sb8) / 255.0,
        ];
        let d_pre = [
            f64::from(dr8) / 255.0,
            f64::from(dg8) / 255.0,
            f64::from(db8) / 255.0,
        ];

        for mode in BlendMode::ALL {
            let got = unpack_premul(apply_blend_mode(src_p, dst_p, mode));
            let got_arr = [got.0, got.1, got.2, got.3];
            let exp_a = ((sa + da - sa * da) * 255.0).round() as i16;
            assert!(
                (i16::from(got_arr[3]) - exp_a).abs() <= 1,
                "{mode:?} alpha mismatch: got={}, exp={exp_a}",
                got_arr[3]
            );
            for ch in 0..3 {
                let cs = (s_pre[ch] / sa).clamp(0.0, 1.0);
                let cb = (d_pre[ch] / da).clamp(0.0, 1.0);
                let b = ref_blend(cb, cs, mode);
                let co = (1.0 - da) * s_pre[ch] + (1.0 - sa) * d_pre[ch] + sa * da * b;
                let exp_c = (co.clamp(0.0, 1.0) * 255.0).round() as i16;
                assert!(
                    (i16::from(got_arr[ch]) - exp_c).abs() <= 1,
                    "{mode:?} ch={ch} mismatch: got={}, exp={exp_c}",
                    got_arr[ch]
                );
            }
        }
    }
}

#[test]
fn scissor_rect_and_alpha_mask_clip_containment() {
    // 1. Scissor rect strict containment.
    let mut r = SoftwareRasterizer::new(80, 60);
    r.push_clip(&ClipShape::Rect(rect_px(15.0, 10.0, 30.0, 25.0)));
    assert!(
        r.current_mask().is_none(),
        "integer axis-aligned rect clip uses fast scissor path"
    );
    r.fill_rect(
        rect_px(0.0, 0.0, 80.0, 60.0),
        &PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
    );

    for y in 0..60 {
        for x in 0..80 {
            let inside = (15..45).contains(&x) && (10..35).contains(&y);
            let px = r.pixel_rgba(x, y);
            if inside {
                assert_eq!(px, [255, 0, 0, 255], "inside scissor at ({x},{y})");
            } else {
                assert_eq!(
                    px,
                    [0, 0, 0, 0],
                    "leaked outside scissor at ({x},{y}): {px:?}"
                );
            }
        }
    }

    // 2. Circular vector path alpha-mask clip containment + nested clip intersection.
    let mut r2 = SoftwareRasterizer::new(100, 100);
    let circle_clip = ClipShape::VectorPath {
        path: VectorPath::from_ellipse(50.0, 50.0, 25.0, 25.0),
        fill_rule: FillRule::NonZero,
    };
    r2.push_clip(&circle_clip);
    assert!(
        r2.current_mask().is_some(),
        "vector clip must build anti-aliased alpha mask"
    );

    // Nested inner clip: right half of canvas (x >= 50).
    r2.push_clip(&ClipShape::Rect(rect_px(50.0, 0.0, 50.0, 100.0)));
    r2.fill_rect(
        rect_px(0.0, 0.0, 100.0, 100.0),
        &PaintBrush::Solid(PaintColor::rgb(0, 128, 255)),
    );

    let mut aa_boundary_count = 0usize;
    for y in 0..100 {
        for x in 0..100 {
            let px = r2.pixel_rgba(x, y);
            let dist = (f64::from(x) + 0.5 - 50.0).hypot(f64::from(y) + 0.5 - 50.0);
            if x < 50 || dist > 26.5 {
                assert_eq!(
                    px[3], 0,
                    "pixel leaked outside intersected circle+halfplane clip at ({x},{y}): {px:?}"
                );
            } else if x >= 52 && dist < 23.5 {
                assert_eq!(px, [0, 128, 255, 255], "deep interior pixel at ({x},{y})");
            } else if px[3] > 0 && px[3] < 255 {
                aa_boundary_count += 1;
            }
        }
    }
    assert!(
        aa_boundary_count > 20,
        "circular alpha mask must produce AA edge pixels"
    );

    // Popping inner rect clip restores circular clip (left half now drawable inside circle).
    r2.pop_clip();
    r2.fill_rect(
        rect_px(0.0, 0.0, 50.0, 100.0),
        &PaintBrush::Solid(PaintColor::rgb(255, 200, 0)),
    );
    assert_eq!(r2.pixel_rgba(35, 50), [255, 200, 0, 255]);
    assert_eq!(r2.pixel_rgba(10, 50), [0, 0, 0, 0]);
}

#[test]
fn stroke_expansion_caps_joins_and_dashes() {
    let mut seg = VectorPath::new();
    seg.move_to(20.0, 20.0).line_to(60.0, 20.0);

    // Butt vs Square cap extension by half-width (5 px).
    let mut r_butt = SoftwareRasterizer::new(80, 40);
    r_butt.stroke_path(
        &seg,
        &StrokeStyle {
            width: 10.0,
            cap: LineCap::Butt,
            ..StrokeStyle::solid(10.0)
        },
        PaintColor::BLACK,
    );
    assert_eq!(
        r_butt.pixel_rgba(17, 20)[3],
        0,
        "Butt cap must not extend past x=20"
    );
    assert_eq!(r_butt.pixel_rgba(25, 20)[3], 255);

    let mut r_sq = SoftwareRasterizer::new(80, 40);
    r_sq.stroke_path(
        &seg,
        &StrokeStyle {
            width: 10.0,
            cap: LineCap::Square,
            ..StrokeStyle::solid(10.0)
        },
        PaintColor::BLACK,
    );
    assert_eq!(
        r_sq.pixel_rgba(17, 20)[3],
        255,
        "Square cap must extend 5px past x=20"
    );
    assert_eq!(
        r_sq.pixel_rgba(62, 20)[3],
        255,
        "Square cap must extend 5px past x=60"
    );

    // Round cap area should exceed Butt by ~PI * r^2 (two semicircles of radius 5 => ~78.5 px^2).
    let mut r_round = SoftwareRasterizer::new(80, 40);
    r_round.stroke_path(
        &seg,
        &StrokeStyle {
            width: 10.0,
            cap: LineCap::Round,
            ..StrokeStyle::solid(10.0)
        },
        PaintColor::BLACK,
    );
    let area_butt: f64 = r_butt
        .pixels_premul()
        .iter()
        .map(|&p| f64::from(p >> 24) / 255.0)
        .sum();
    let area_round: f64 = r_round
        .pixels_premul()
        .iter()
        .map(|&p| f64::from(p >> 24) / 255.0)
        .sum();
    let cap_delta = area_round - area_butt;
    let expected_cap = PI * 25.0;
    assert!(
        (cap_delta - expected_cap).abs() / expected_cap < 0.05,
        "round cap added area {cap_delta:.2} vs expected {expected_cap:.2}"
    );

    // Dashed stroke: dash 10px, gap 10px starting at x=20 -> x=25 painted, x=35 empty, x=45 painted.
    let mut r_dash = SoftwareRasterizer::new(80, 40);
    r_dash.stroke_path(
        &seg,
        &StrokeStyle::dashed(4.0, vec![10.0, 10.0]),
        PaintColor::BLACK,
    );
    assert_eq!(r_dash.pixel_rgba(25, 20)[3], 255);
    assert_eq!(r_dash.pixel_rgba(35, 20)[3], 0);
    assert_eq!(r_dash.pixel_rgba(45, 20)[3], 255);

    // LineJoin comparison on a 90-degree corner: Miter > Round > Bevel area.
    let mut corner = VectorPath::new();
    corner
        .move_to(20.0, 20.0)
        .line_to(50.0, 20.0)
        .line_to(50.0, 50.0);
    let area_for_join = |join: LineJoin| -> f64 {
        let mut r = SoftwareRasterizer::new(80, 80);
        r.stroke_path(
            &corner,
            &StrokeStyle {
                width: 12.0,
                join,
                ..StrokeStyle::solid(12.0)
            },
            PaintColor::BLACK,
        );
        r.pixels_premul()
            .iter()
            .map(|&p| f64::from(p >> 24) / 255.0)
            .sum()
    };
    let a_bevel = area_for_join(LineJoin::Bevel);
    let a_round = area_for_join(LineJoin::Round);
    let a_miter = area_for_join(LineJoin::Miter);
    assert!(
        a_miter > a_round && a_round > a_bevel,
        "expected miter ({a_miter:.1}) > round ({a_round:.1}) > bevel ({a_bevel:.1})"
    );
}

#[test]
fn scene_layer_tree_end_to_end_rasterization() {
    let mut tree = SceneLayerTree::new(0, 120.0, 100.0);

    // Plane 0: Background white fill + subtle linear gradient banner.
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 120.0, 100.0),
            brush: PaintBrush::Solid(PaintColor::WHITE),
        },
    );

    // Plane 1: Flow content with isolated Multiply blend group over red base.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 60.0, 60.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 128, 0)),
        },
    );
    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::isolation_group(
            1.0,
            BlendMode::Multiply,
            vec![LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: rect_px(30.0, 20.0, 60.0, 50.0),
                brush: PaintBrush::Solid(PaintColor::rgb(0, 255, 255)),
            }])],
        ),
    );

    // Plane 2: Float overlay with clipped rounded rect and DoubleSlim border line.
    tree.push_node(
        PaintPlane::FloatOverlay,
        LayerNode::Clip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(75.0, 65.0, 35.0, 25.0),
                rx: 6.0,
                ry: 6.0,
            },
            child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: rect_px(70.0, 60.0, 45.0, 35.0),
                brush: PaintBrush::Solid(PaintColor::rgb(40, 40, 200)),
            }])),
        },
    );
    tree.push_command(
        PaintPlane::FloatOverlay,
        PaintCommand::StrokeLine {
            x1: 10.0,
            y1: 90.5,
            x2: 110.0,
            y2: 90.5,
            stroke: StrokeStyle::solid(3.0),
            color: PaintColor::BLACK,
            border_style: BorderLineStyle::DoubleSlim,
        },
    );

    let (w, h, rgba) = SoftwareRasterizer::rasterize_scene_to_rgba8(&tree, None);
    assert_eq!((w, h), (120, 100));
    assert_eq!(rgba.len(), 120 * 100 * 4);

    let at = |x: u32, y: u32| -> [u8; 4] {
        let i = (y as usize * w as usize + x as usize) * 4;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    // Uncovered corner is white background.
    assert_eq!(at(2, 2), [255, 255, 255, 255]);
    // Pure orange region (outside multiply overlap).
    assert_eq!(at(15, 15), [255, 128, 0, 255]);
    // Multiply overlap of orange (255, 128, 0) * cyan (0, 255, 255) = green (0, 128, 0)!
    let mul_px = at(45, 45);
    assert!(
        mul_px[0] <= 1
            && (i16::from(mul_px[1]) - 128).abs() <= 1
            && mul_px[2] <= 1
            && mul_px[3] == 255,
        "Multiply overlap expected ~(0,128,0,255), got {mul_px:?}"
    );
    // Clipped rounded rect interior is blue; clipped top-left corner (75,65) reveals cyan rect
    // [30..90, 20..70] underneath, while clipped top-right corner (109,65) reveals white background.
    assert_eq!(at(92, 77), [40, 40, 200, 255]);
    assert_eq!(at(75, 65), [0, 255, 255, 255]);
    assert_eq!(at(109, 65), [255, 255, 255, 255]);
    // DoubleSlim border draws dark strokes near y=89 and y=91 while leaving y=90 lighter.
    assert!(at(50, 89)[0] < 120 || at(50, 91)[0] < 120);
}

//! Unit tests for `renderer::visual_diff_pro` (20 tests covering perceptual & structural parity).

use super::*;
use crate::paint::{
    PaintBrush, PaintColor, PaintCommand, PaintPlane, SceneLayerTree, TextDecorations,
};
use crate::renderer::png_pro::{PngEncodeOptions, RasterSurface, decode_png_pro};
use crate::units::RectPx;

/// Helper creating a solid RGBA8 canvas of size `w × h`.
fn make_solid_rgba(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    let n = w as usize * h as usize;
    let mut out = Vec::with_capacity(n * 4);
    for _ in 0..n {
        out.extend_from_slice(&color);
    }
    out
}

/// Helper creating a rich deterministic sinusoidal + checkerboard textured RGBA8 canvas.
fn make_textured_rgba(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let fx = f64::from(x);
            let fy = f64::from(y);
            let wave_r = ((fx * 0.23).sin() * 0.5 + 0.5) * 180.0 + 35.0;
            let wave_g = ((fy * 0.19).cos() * 0.5 + 0.5) * 170.0 + 40.0;
            let checker = if ((x / 8) + (y / 8)).is_multiple_of(2) {
                200.0
            } else {
                60.0
            };
            let wave_b = 0.5 * checker + 0.5 * (((fx + fy) * 0.15).sin() * 0.5 + 0.5) * 200.0;
            out.push(wave_r.round().clamp(0.0, 255.0) as u8);
            out.push(wave_g.round().clamp(0.0, 255.0) as u8);
            out.push(wave_b.round().clamp(0.0, 255.0) as u8);
            out.push(255);
        }
    }
    out
}

/// Helper painting a filled rectangle onto a straight RGBA8 buffer.
fn fill_rgba_rect(buf: &mut [u8], w: u32, h: u32, rect: [u32; 4], color: [u8; 4]) {
    let [rx, ry, rw, rh] = rect;
    let x1 = rx.saturating_add(rw).min(w);
    let y1 = ry.saturating_add(rh).min(h);
    for y in ry..y1 {
        for x in rx..x1 {
            let off = (y as usize * w as usize + x as usize) * 4;
            buf[off..off + 4].copy_from_slice(&color);
        }
    }
}

/// Simple deterministic separable box blur of radius `r` on an opaque RGBA8 buffer.
fn box_blur_rgba(src: &[u8], w: u32, h: u32, radius: i32) -> Vec<u8> {
    let mut dst = vec![255u8; src.len()];
    let wi = w as i32;
    let hi = h as i32;
    for y in 0..hi {
        for x in 0..wi {
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut cnt = 0u32;
            for dy in -radius..=radius {
                let sy = (y + dy).clamp(0, hi - 1) as usize;
                for dx in -radius..=radius {
                    let sx = (x + dx).clamp(0, wi - 1) as usize;
                    let off = (sy * w as usize + sx) * 4;
                    sr += u32::from(src[off]);
                    sg += u32::from(src[off + 1]);
                    sb += u32::from(src[off + 2]);
                    cnt += 1;
                }
            }
            let out_off = (y as usize * w as usize + x as usize) * 4;
            dst[out_off] = (sr / cnt) as u8;
            dst[out_off + 1] = (sg / cnt) as u8;
            dst[out_off + 2] = (sb / cnt) as u8;
            dst[out_off + 3] = 255;
        }
    }
    dst
}

fn make_text_run(
    id: &str,
    text: &str,
    geom: [f64; 3],
    font_family: &str,
    font_size_px: f64,
    color: PaintColor,
    para_idx: Option<usize>,
) -> LayoutTextRunBox {
    let [x, baseline_y, width] = geom;
    LayoutTextRunBox {
        id: id.to_string(),
        text: text.to_string(),
        x,
        y: baseline_y - font_size_px * 0.8,
        baseline_y,
        width,
        height: font_size_px * 1.2,
        font_family: font_family.to_string(),
        font_size_px,
        bold: false,
        italic: false,
        color,
        paragraph_index: para_idx,
        line_index: None,
        glyph_boxes: Vec::new(),
    }
}

#[test]
fn test_01_identical_images_perfect_parity() {
    let w = 64;
    let h = 64;
    let img = make_textured_rgba(w, h);
    let r = DiffImageRef::new(w, h, &img).expect("valid reference image");
    let c = DiffImageRef::new(w, h, &img).expect("valid candidate image");

    let engine = VisualDiffProEngine::new(VisualDiffConfig::strict());
    let report = engine.compare_rgba(r, c).expect("compare identical");

    assert_eq!(report.ssim, 1.0);
    assert_eq!(report.ssim_luminance, 1.0);
    assert_eq!(report.ssim_contrast, 1.0);
    assert_eq!(report.ssim_structure, 1.0);
    assert_eq!(report.ms_ssim, 1.0);
    assert_eq!(report.mean_delta_e, 0.0);
    assert_eq!(report.p95_delta_e, 0.0);
    assert_eq!(report.max_delta_e, 0.0);
    assert_eq!(report.mse, 0.0);
    assert_eq!(report.mae, 0.0);
    assert!(report.psnr_db.is_infinite());
    assert_eq!(report.raw_diff_pixels, 0);
    assert_eq!(report.aa_filtered_diff_pixels, 0);
    assert_eq!(report.raw_diff_percent, 0.0);
    assert_eq!(report.aa_filtered_diff_percent, 0.0);
    assert_eq!(report.gmsd, 0.0);
    assert!(report.regions.is_empty());
    assert_eq!(report.verdict, DiffVerdict::Pass);
    assert_eq!(report.reference_hash, report.candidate_hash);
}

#[test]
fn test_02_sharma_wu_dalal_ciede2000_reference_pairs() {
    // Published ground-truth Table 1 pairs from Sharma, Wu & Dalal (2005),
    // "The CIEDE2000 Color-Difference Formula: Implementation Notes, Supplementary Test Data,
    // and Mathematical Observations", Color Research & Application 30(1):21-30.
    // Includes blue-region RT rotation, achromatic zero-chroma, and 0°/360° hue wrap discontinuities.
    type LabRefPair = ((f64, f64, f64), (f64, f64, f64), f64);
    let pairs: &[LabRefPair] = &[
        (
            (50.0000, 2.6772, -79.7751),
            (50.0000, 0.0000, -82.7485),
            2.0425,
        ),
        (
            (50.0000, 3.1571, -77.2803),
            (50.0000, 0.0000, -82.7485),
            2.8615,
        ),
        (
            (50.0000, 2.8361, -74.0200),
            (50.0000, 0.0000, -82.7485),
            3.4412,
        ),
        (
            (50.0000, -1.3802, -84.2814),
            (50.0000, 0.0000, -82.7485),
            1.0000,
        ),
        (
            (50.0000, -1.1848, -84.8006),
            (50.0000, 0.0000, -82.7485),
            1.0000,
        ),
        (
            (50.0000, -0.9009, -85.5211),
            (50.0000, 0.0000, -82.7485),
            1.0000,
        ),
        (
            (50.0000, 0.0000, 0.0000),
            (50.0000, -1.0000, 2.0000),
            2.3669,
        ),
        (
            (50.0000, -1.0000, 2.0000),
            (50.0000, 0.0000, 0.0000),
            2.3669,
        ),
        (
            (50.0000, 2.4900, -0.0010),
            (50.0000, -2.4900, 0.0009),
            7.1792,
        ),
        (
            (50.0000, 2.4900, -0.0010),
            (50.0000, -2.4900, 0.0010),
            7.1792,
        ),
        (
            (50.0000, 2.4900, -0.0010),
            (50.0000, -2.4900, 0.0011),
            7.2195,
        ),
        (
            (50.0000, 2.4900, -0.0010),
            (50.0000, -2.4900, 0.0012),
            7.2195,
        ),
        (
            (50.0000, -0.0010, 2.4900),
            (50.0000, 0.0009, -2.4900),
            4.8045,
        ),
        (
            (50.0000, -0.0010, 2.4900),
            (50.0000, 0.0011, -2.4900),
            4.7461,
        ),
        (
            (50.0000, 2.5000, 0.0000),
            (50.0000, 0.0000, -2.5000),
            4.3065,
        ),
        (
            (50.0000, 2.5000, 0.0000),
            (73.0000, 25.0000, -18.0000),
            27.1492,
        ),
        (
            (50.0000, 2.5000, 0.0000),
            (61.0000, -5.0000, 29.0000),
            22.8977,
        ),
        (
            (50.0000, 2.5000, 0.0000),
            (56.0000, -27.0000, -3.0000),
            31.9030,
        ),
        (
            (50.0000, 2.5000, 0.0000),
            (58.0000, 24.0000, 15.0000),
            19.4535,
        ),
        (
            (60.2574, -34.0099, 36.2677),
            (60.4626, -34.1751, 39.4387),
            1.2644,
        ),
        (
            (63.0109, -31.0961, -5.8663),
            (62.8187, -29.7946, -4.0864),
            1.2630,
        ),
        (
            (61.2901, 3.7196, -5.3901),
            (61.4292, 2.2480, -4.9620),
            1.8731,
        ),
        (
            (35.0831, -44.1164, 3.7933),
            (35.0232, -40.0716, 1.5901),
            1.8645,
        ),
        (
            (22.7233, 20.0904, -46.6940),
            (23.0331, 14.9730, -42.5619),
            2.0373,
        ),
        (
            (36.4612, 47.8580, 18.3852),
            (36.2715, 50.5065, 21.2231),
            1.4146,
        ),
        (
            (90.8027, -2.0831, 1.4410),
            (91.1528, -1.6435, 0.0447),
            1.4441,
        ),
        (
            (90.9257, -0.5406, -0.9208),
            (88.6381, -0.8985, -0.7239),
            1.5381,
        ),
        (
            (6.7747, -0.2908, -2.4247),
            (5.8714, -0.0985, -2.2286),
            0.6377,
        ),
        (
            (2.0776, 0.0795, -1.1350),
            (0.9033, -0.0636, -0.5514),
            0.9082,
        ),
    ];

    for (idx, &((l1, a1, b1), (l2, a2, b2), expected)) in pairs.iter().enumerate() {
        let got = ciede2000_lab(CieLab::new(l1, a1, b1), CieLab::new(l2, a2, b2));
        let err = (got - expected).abs();
        assert!(
            err < 1e-4,
            "Sharma-Wu-Dalal pair #{}: expected {:.4}, got {:.6} (err {:.6})",
            idx + 1,
            expected,
            got,
            err
        );
    }

    // Verify blue-region rotation term RT is strongly negative near h' ~ 275°
    let blue_comp = ciede2000_lab_components(
        CieLab::new(50.0, 2.6772, -79.7751),
        CieLab::new(50.0, 0.0, -82.7485),
        Ciede2000Weights::STANDARD,
    );
    assert!(
        blue_comp.rt < -1.5,
        "expected strong negative RT in blue region, got {}",
        blue_comp.rt
    );
    assert!(blue_comp.sc > 4.0);
}

#[test]
fn test_03_ciede2000_symmetry_identity_and_color_space_roundtrip() {
    let swatches: &[[u8; 3]] = &[
        [0, 0, 0],
        [255, 255, 255],
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [128, 128, 128],
        [240, 185, 62],
        [34, 98, 178],
        [176, 48, 130],
    ];

    for &rgb in swatches {
        assert_eq!(ciede2000_srgb8(rgb, rgb), 0.0);
        let lab = srgb8_to_lab(rgb);
        let roundtrip = lab_to_srgb8(lab);
        for ch in 0..3 {
            assert!(
                rgb[ch].abs_diff(roundtrip[ch]) <= 1,
                "sRGB -> Lab -> sRGB drift for {:?}: got {:?}",
                rgb,
                roundtrip
            );
        }
    }

    for &a in swatches {
        for &b in swatches {
            let dab = ciede2000_srgb8(a, b);
            let dba = ciede2000_srgb8(b, a);
            assert!(dab >= 0.0);
            assert!((dab - dba).abs() < 1e-12, "asymmetric ΔE00: {dab} vs {dba}");
        }
    }

    // Black vs white perceptual ΔE00 should equal 100.0
    let bw = ciede2000_srgb8([0, 0, 0], [255, 255, 255]);
    assert!(
        (bw - 100.0).abs() < 1e-3,
        "expected black-white ΔE00 ~ 100.0, got {bw}"
    );
}

#[test]
fn test_04_yiq_antialiased_edge_detection() {
    let w = 32u32;
    let h = 32u32;
    let mut img_a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut img_b = make_solid_rgba(w, h, [255, 255, 255, 255]);

    // Build a smooth 1px anti-aliased diagonal edge separating dark ink (20) from white (255).
    // Candidate shifts only the 1px diagonal AA coverage (140 -> 70), mimicking subpixel AA variation.
    for y in 0..h {
        for x in 0..w {
            let off = (y as usize * w as usize + x as usize) * 4;
            if x < y {
                img_a[off..off + 4].copy_from_slice(&[20, 20, 20, 255]);
                img_b[off..off + 4].copy_from_slice(&[20, 20, 20, 255]);
            } else if x == y {
                img_a[off..off + 4].copy_from_slice(&[140, 140, 140, 255]);
                img_b[off..off + 4].copy_from_slice(&[70, 70, 70, 255]);
            }
        }
    }

    let cfg = YiqPixelmatchConfig {
        threshold: 0.05,
        include_aa: false,
        ..YiqPixelmatchConfig::default()
    };
    let res = compute_yiq_pixelmatch(&img_a, &img_b, w, h, &cfg, None);

    assert_eq!(res.raw_diff_pixels, 32);
    assert_eq!(
        res.aa_pixels, 32,
        "all 32 diagonal 1px AA slope pixels should be detected"
    );
    assert_eq!(res.aa_filtered_diff_pixels, 0);
    assert!(res.aa_filtered_diff_percent < res.raw_diff_percent);
}

#[test]
fn test_05_yiq_solid_block_regression_not_filtered_as_aa() {
    let w = 48u32;
    let h = 48u32;
    let img_a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut img_b = img_a.clone();
    fill_rgba_rect(&mut img_b, w, h, [16, 16, 12, 12], [220, 30, 30, 255]);

    let cfg = YiqPixelmatchConfig::default();
    let res = compute_yiq_pixelmatch(&img_a, &img_b, w, h, &cfg, None);

    assert_eq!(res.raw_diff_pixels, 144);
    assert_eq!(
        res.aa_pixels, 0,
        "solid block regression must NOT be misclassified as AA"
    );
    assert_eq!(res.aa_filtered_diff_pixels, 144);
    // Verify center pixel classification
    let center_idx = 22 * w as usize + 22;
    assert_eq!(
        res.classification_map[center_idx],
        PixelDiffClass::PerceptualDiff
    );
}

#[test]
fn test_06_ssim_luminance_contrast_structure_decomposition() {
    let w = 64u32;
    let h = 64u32;
    let base = make_textured_rgba(w, h);
    let cfg = SsimConfig::default();

    // 1. Uniform brightness shift (+35) degrades luminance while keeping contrast & structure near 1.0
    let mut brighter = base.clone();
    for px in brighter.as_chunks_mut::<4>().0 {
        px[0] = px[0].saturating_add(35);
        px[1] = px[1].saturating_add(35);
        px[2] = px[2].saturating_add(35);
    }
    let res_bright = compute_ssim_rgba8(&base, &brighter, w, h, &cfg);
    assert!(res_bright.components.luminance < 0.99);
    assert!(
        res_bright.components.structure > 0.99,
        "pure brightness offset should preserve structure"
    );

    // 2. Contrast attenuation toward mid-gray (128) degrades contrast while keeping structure ~ 1.0
    let mut low_contrast = base.clone();
    for px in low_contrast.as_chunks_mut::<4>().0 {
        for ch in &mut px[..3] {
            *ch = (128.0 + (f64::from(*ch) - 128.0) * 0.35).round() as u8;
        }
    }
    let res_contrast = compute_ssim_rgba8(&base, &low_contrast, w, h, &cfg);
    assert!(res_contrast.components.contrast < 0.85);
    assert!(
        res_contrast.components.structure > 0.99,
        "linear contrast scaling should preserve structure"
    );

    // 3. Polarity inversion (255 - px) destroys structural correlation (s < 0)
    let mut inverted = base.clone();
    for px in inverted.as_chunks_mut::<4>().0 {
        px[0] = 255 - px[0];
        px[1] = 255 - px[1];
        px[2] = 255 - px[2];
    }
    let res_inv = compute_ssim_rgba8(&base, &inverted, w, h, &cfg);
    assert!(
        res_inv.components.structure < 0.0,
        "inverted image should have negative structure correlation"
    );
    assert!(res_inv.components.ssim < 0.2);
}

#[test]
fn test_07_five_scale_ms_ssim_pyramid_and_monotonicity() {
    let w = 128u32;
    let h = 128u32;
    let base = make_textured_rgba(w, h);
    let mild = box_blur_rgba(&base, w, h, 1);
    let strong = box_blur_rgba(&base, w, h, 4);
    let cfg = SsimConfig::default();

    let res_same = compute_ms_ssim_rgba8(&base, &base, w, h, &cfg);
    assert_eq!(res_same.scales_evaluated, 5);
    assert_eq!(res_same.ms_ssim, 1.0);
    for (idx, scale) in res_same.scales.iter().enumerate() {
        assert!((scale.weight - MS_SSIM_CANONICAL_WEIGHTS[idx]).abs() < 1e-12);
        assert_eq!(scale.width, w >> idx);
        assert_eq!(scale.height, h >> idx);
    }

    let res_mild = compute_ms_ssim_rgba8(&base, &mild, w, h, &cfg);
    let res_strong = compute_ms_ssim_rgba8(&base, &strong, w, h, &cfg);
    assert_eq!(res_mild.scales_evaluated, 5);
    assert_eq!(res_strong.scales_evaluated, 5);
    assert!(res_mild.ms_ssim < 1.0 && res_mild.ms_ssim > 0.7);
    assert!(
        res_mild.ms_ssim > res_strong.ms_ssim,
        "stronger blur must yield lower MS-SSIM: mild={} vs strong={}",
        res_mild.ms_ssim,
        res_strong.ms_ssim
    );
}

#[test]
fn test_08_ms_ssim_small_image_graceful_scale_fallback() {
    let w = 10u32;
    let h = 10u32;
    let a = make_textured_rgba(w, h);
    let mut b = a.clone();
    fill_rgba_rect(&mut b, w, h, [2, 2, 4, 4], [250, 10, 10, 255]);

    let cfg = SsimConfig::default();
    let res_same = compute_ms_ssim_rgba8(&a, &a, w, h, &cfg);
    assert_eq!(res_same.ms_ssim, 1.0);
    assert!(res_same.scales_evaluated < 5 && res_same.scales_evaluated >= 2);
    let w_sum: f64 = res_same.scales.iter().map(|s| s.weight).sum();
    assert!(
        (w_sum - 1.0).abs() < 1e-9,
        "renormalized weights must sum to 1.0"
    );

    let res_diff = compute_ms_ssim_rgba8(&a, &b, w, h, &cfg);
    assert!(res_diff.ms_ssim.is_finite());
    assert!(res_diff.ms_ssim >= 0.0 && res_diff.ms_ssim < 0.99);
}

#[test]
fn test_09_ssim_per_pixel_error_map_localization() {
    let w = 64u32;
    let h = 64u32;
    let a = make_solid_rgba(w, h, [240, 240, 240, 255]);
    let mut b = a.clone();
    fill_rgba_rect(&mut b, w, h, [44, 44, 12, 12], [20, 20, 20, 255]);

    let res = compute_ssim_rgba8(&a, &b, w, h, &SsimConfig::default());
    assert_eq!(res.ssim_map.len(), (w * h) as usize);
    assert_eq!(res.error_map.len(), (w * h) as usize);

    // Untouched top-left corner must have zero error
    let clean_err = res.error_map[4 * w as usize + 4];
    assert!(
        clean_err < 1e-5,
        "untouched region error should be ~0, got {clean_err}"
    );

    // Defective bottom-right center must show large localized SSIM error
    let defect_err = res.error_map[50 * w as usize + 50];
    assert!(
        defect_err > 0.25,
        "defective center should show high SSIM error, got {defect_err}"
    );

    let (wx, wy) = res.worst_location.expect("worst_location present");
    assert!(
        wx >= 38 && wy >= 38,
        "worst SSIM location should fall near defect quadrant, got ({wx},{wy})"
    );
}

#[test]
fn test_10_union_find_8_connected_region_clustering() {
    let w = 64u32;
    let h = 64u32;
    let a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut b = a.clone();

    // Island 1: two 4×4 blocks touching diagonally at (9,9)-(10,10) -> 8-connected single cluster!
    fill_rgba_rect(&mut b, w, h, [6, 6, 4, 4], [200, 20, 20, 255]);
    fill_rgba_rect(&mut b, w, h, [10, 10, 4, 4], [200, 20, 20, 255]);

    // Island 2: well-separated 6×5 blue block at (42, 38)
    fill_rgba_rect(&mut b, w, h, [42, 38, 6, 5], [20, 40, 220, 255]);

    let yiq = compute_yiq_pixelmatch(&a, &b, w, h, &YiqPixelmatchConfig::default(), None);
    let de = compute_ciede2000_map(
        &a,
        &b,
        w,
        h,
        [255, 255, 255],
        Ciede2000Weights::STANDARD,
        None,
    );

    let cfg = RegionClusterConfig {
        dilation_radius: 0,
        ..RegionClusterConfig::default()
    };
    let regions = cluster_diff_regions(
        &ClusterDiffInput {
            width: w,
            height: h,
            classification_map: Some(&yiq.classification_map),
            delta_e_map: &de.delta_e_map,
            ssim_map: None,
        },
        &cfg,
    );

    assert_eq!(regions.len(), 2, "expected 2 connected diff islands");
    let island1 = regions
        .iter()
        .find(|r| r.x == 6 && r.y == 6)
        .expect("island 1");
    assert_eq!(island1.width, 8);
    assert_eq!(island1.height, 8);
    assert_eq!(island1.diff_pixel_count, 32);

    let island2 = regions
        .iter()
        .find(|r| r.x == 42 && r.y == 38)
        .expect("island 2");
    assert_eq!(island2.width, 6);
    assert_eq!(island2.height, 5);
    assert_eq!(island2.diff_pixel_count, 30);
}

#[test]
fn test_11_dilation_radius_box_merging() {
    let w = 64u32;
    let h = 64u32;
    let a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut b = a.clone();

    // Two 6×6 blocks separated by a 2px horizontal gap: [10..16) and [18..24)
    fill_rgba_rect(&mut b, w, h, [10, 20, 6, 6], [220, 30, 30, 255]);
    fill_rgba_rect(&mut b, w, h, [18, 20, 6, 6], [220, 30, 30, 255]);

    let yiq = compute_yiq_pixelmatch(&a, &b, w, h, &YiqPixelmatchConfig::default(), None);
    let de = compute_ciede2000_map(
        &a,
        &b,
        w,
        h,
        [255, 255, 255],
        Ciede2000Weights::STANDARD,
        None,
    );
    let input = ClusterDiffInput {
        width: w,
        height: h,
        classification_map: Some(&yiq.classification_map),
        delta_e_map: &de.delta_e_map,
        ssim_map: None,
    };

    let unmerged = cluster_diff_regions(
        &input,
        &RegionClusterConfig {
            dilation_radius: 0,
            ..RegionClusterConfig::default()
        },
    );
    assert_eq!(unmerged.len(), 2);

    let merged = cluster_diff_regions(
        &input,
        &RegionClusterConfig {
            dilation_radius: 3,
            ..RegionClusterConfig::default()
        },
    );
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].x, 10);
    assert_eq!(merged[0].y, 20);
    assert_eq!(merged[0].width, 14);
    assert_eq!(merged[0].height, 6);
    assert_eq!(merged[0].diff_pixel_count, 72);
}

#[test]
fn test_12_top_k_region_severity_ranking() {
    let w = 64u32;
    let h = 64u32;
    let a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut b = a.clone();

    // Small subtle gray defect at top-left
    fill_rgba_rect(&mut b, w, h, [4, 4, 3, 3], [210, 210, 210, 255]);
    // Large vivid red defect at bottom-right
    fill_rgba_rect(&mut b, w, h, [40, 40, 16, 16], [220, 15, 15, 255]);

    let mut cfg = VisualDiffConfig::default();
    cfg.yiq.threshold = 0.02;
    cfg.region_cluster.dilation_radius = 0;

    let engine = VisualDiffProEngine::new(cfg.clone());
    let rep = engine
        .compare_rgba(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();

    assert_eq!(rep.regions.len(), 2);
    assert_eq!(rep.regions[0].id, 1);
    assert_eq!(rep.regions[0].x, 40);
    assert!(rep.regions[0].max_delta_e > 40.0);
    assert!(rep.regions[0].severity_score > rep.regions[1].severity_score);
    assert_eq!(rep.regions[1].id, 2);
    assert_eq!(rep.regions[1].x, 4);

    // Top-1 truncation
    cfg.region_cluster.max_regions = 1;
    let rep_top1 = VisualDiffProEngine::new(cfg)
        .compare_rgba(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();
    assert_eq!(rep_top1.regions.len(), 1);
    assert_eq!(rep_top1.regions[0].x, 40);
}

#[test]
fn test_13_turbo_colormap_and_heatmap_overlay() {
    let c0 = turbo_colormap_rgb(0.0);
    let c5 = turbo_colormap_rgb(0.5);
    let c1 = turbo_colormap_rgb(1.0);

    // Turbo(0.0) is deep blue/indigo, Turbo(0.5) is green-dominant, Turbo(1.0) is red-dominant
    assert!(
        c0[2] > c0[0] && c0[2] > c0[1],
        "t=0 should be blue-ish: {c0:?}"
    );
    assert!(
        c5[1] > c5[0] && c5[1] > c5[2],
        "t=0.5 should be green-ish: {c5:?}"
    );
    assert!(
        c1[0] > c1[1] && c1[0] > c1[2],
        "t=1.0 should be red-ish: {c1:?}"
    );

    let w = 48u32;
    let h = 48u32;
    let a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut b = a.clone();
    fill_rgba_rect(&mut b, w, h, [16, 16, 12, 12], [20, 20, 220, 255]);

    let engine = VisualDiffProEngine::with_default_config();
    let bundle = engine
        .compare_with_diagnostics(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();

    let heat = bundle
        .diagnostic(DiagnosticImageKind::HeatmapOverlay)
        .expect("HeatmapOverlay generated");
    assert_eq!(heat.width, w);
    assert_eq!(heat.height, h);
    assert_eq!(heat.rgba.len(), (w * h * 4) as usize);

    // Unchanged pixel (2, 2) must be desaturated neutral gray (R == G == B)
    let clean_off = (2 * w as usize + 2) * 4;
    assert_eq!(heat.rgba[clean_off], heat.rgba[clean_off + 1]);
    assert_eq!(heat.rgba[clean_off + 1], heat.rgba[clean_off + 2]);

    // Defective pixel (22, 22) must be colorized by Turbo colormap (non-gray)
    let hot_off = (22 * w as usize + 22) * 4;
    let is_colored = heat.rgba[hot_off] != heat.rgba[hot_off + 1]
        || heat.rgba[hot_off + 1] != heat.rgba[hot_off + 2];
    assert!(is_colored, "hot pixel on Turbo heatmap should be chromatic");
}

#[test]
fn test_14_all_four_diagnostic_outputs_and_png_roundtrip() {
    let w = 48u32;
    let h = 40u32;
    let a = make_textured_rgba(w, h);
    let mut b = a.clone();
    fill_rgba_rect(&mut b, w, h, [10, 10, 12, 10], [240, 25, 25, 255]);

    let engine = VisualDiffProEngine::with_default_config();
    let bundle = engine
        .compare_with_diagnostics(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();

    assert_eq!(bundle.diagnostics.len(), 4);
    for kind in DiagnosticImageKind::ALL {
        let img = bundle
            .diagnostic(kind)
            .expect("all 4 diagnostic images present");
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);

        // Encode via png_pro and decode back losslessly
        let (png_bytes, _rep) = img
            .encode_png(&PngEncodeOptions::default())
            .expect("png_pro encode diagnostic");
        let decoded = decode_png_pro(&png_bytes).expect("png_pro decode diagnostic");
        assert_eq!(decoded.width, img.width);
        assert_eq!(decoded.height, img.height);
        assert_eq!(decoded.rgba8, img.rgba);
    }

    // SideBySide with 3 panels (Ref | Cand | Heatmap) + gutters + legend must exceed 3 * w
    let sbs = bundle.diagnostic(DiagnosticImageKind::SideBySide).unwrap();
    assert!(sbs.width > w * 3);
    assert!(sbs.height > h);
}

#[test]
fn test_15_layout_struct_diff_baseline_shift_and_font_metric_drift() {
    let mut ref_page = LayoutPageSnapshot::new(0, 595.0, 842.0);
    ref_page.text_runs.push(make_text_run(
        "title",
        "대한민국 문서 테스트",
        [72.0, 100.0, 180.0],
        "Batang",
        16.0,
        PaintColor::BLACK,
        Some(0),
    ));

    let mut cand_page = LayoutPageSnapshot::new(0, 595.0, 842.0);
    cand_page.text_runs.push(make_text_run(
        "title",
        "대한민국 문서 테스트",
        [72.0, 103.5, 192.0], // +3.5px baseline shift, +12px advance width drift
        "Malgun Gothic",
        16.0,
        PaintColor::BLACK,
        Some(0),
    ));

    let report = diff_layout_pages(&ref_page, &cand_page, &LayoutStructDiffConfig::default());
    assert!(report.has_diffs());
    assert_eq!(
        report.count_category(LayoutDriftCategory::BaselineShiftPx),
        1
    );
    assert_eq!(
        report.count_category(LayoutDriftCategory::FontMetricDrift),
        1
    );

    let bi = report.format_bilingual_summary();
    assert!(bi.contains("Baseline shifted"));
    assert!(bi.contains("기준선"));
    assert!(bi.contains("Font metric drift"));
    assert!(bi.contains("글꼴 메트릭"));
}

#[test]
fn test_16_layout_struct_diff_line_wrap_and_missing_glyph() {
    let mut ref_page = LayoutPageSnapshot::new(0, 595.0, 842.0);
    ref_page.text_runs.push(make_text_run(
        "p1-l1",
        "가나다라마바사 아자차카",
        [72.0, 100.0, 220.0],
        "Noto Sans KR",
        12.0,
        PaintColor::BLACK,
        Some(1),
    ));
    ref_page.text_runs.push(make_text_run(
        "p1-l2",
        "타파하 한글문서테스트",
        [72.0, 118.0, 190.0],
        "Noto Sans KR",
        12.0,
        PaintColor::BLACK,
        Some(1),
    ));

    // Candidate wraps the same paragraph onto 3 lines AND drops "테스트" glyphs
    let mut cand_page = LayoutPageSnapshot::new(0, 595.0, 842.0);
    cand_page.text_runs.push(make_text_run(
        "p1-l1",
        "가나다라마바사",
        [72.0, 100.0, 140.0],
        "Noto Sans KR",
        12.0,
        PaintColor::BLACK,
        Some(1),
    ));
    cand_page.text_runs.push(make_text_run(
        "p1-l2",
        "아자차카 타파하",
        [72.0, 118.0, 140.0],
        "Noto Sans KR",
        12.0,
        PaintColor::BLACK,
        Some(1),
    ));
    cand_page.text_runs.push(make_text_run(
        "p1-l3",
        "한글문서",
        [72.0, 136.0, 90.0],
        "Noto Sans KR",
        12.0,
        PaintColor::BLACK,
        Some(1),
    ));

    let report = diff_layout_pages(&ref_page, &cand_page, &LayoutStructDiffConfig::default());
    assert!(report.count_category(LayoutDriftCategory::LineWrapChanged) >= 1);
    assert!(report.count_category(LayoutDriftCategory::MissingGlyph) >= 1);
    assert!(report.format_ko().contains("줄바꿈"));
}

#[test]
fn test_17_layout_struct_diff_table_width_color_image_and_page_count() {
    let mut ref_p0 = LayoutPageSnapshot::new(0, 595.0, 842.0);
    ref_p0.table_cells.push(LayoutTableCellBox {
        table_id: "tbl-1".to_string(),
        row: 0,
        col: 1,
        row_span: 1,
        col_span: 1,
        rect: RectPx {
            x: 100.0,
            y: 200.0,
            width: 120.0,
            height: 28.0,
        },
        fill_color: Some(PaintColor::rgb(230, 240, 255)),
        border_color: Some(PaintColor::BLACK),
        text_preview: "합계".to_string(),
    });
    ref_p0.images.push(LayoutImageBox {
        id: "logo-1".to_string(),
        rect: RectPx {
            x: 40.0,
            y: 40.0,
            width: 80.0,
            height: 40.0,
        },
        mime: "image/png".to_string(),
        content_hash: 0x1111_2222,
        opacity: 1.0,
    });

    let mut cand_p0 = LayoutPageSnapshot::new(0, 595.0, 842.0);
    cand_p0.table_cells.push(LayoutTableCellBox {
        table_id: "tbl-1".to_string(),
        row: 0,
        col: 1,
        row_span: 1,
        col_span: 1,
        rect: RectPx {
            x: 100.0,
            y: 200.0,
            width: 136.0, // +16px TableWidthDrift
            height: 28.0,
        },
        fill_color: Some(PaintColor::rgb(255, 220, 210)), // ColorMismatch
        border_color: Some(PaintColor::BLACK),
        text_preview: "합계".to_string(),
    });
    cand_p0.images.push(LayoutImageBox {
        id: "logo-1".to_string(),
        rect: RectPx {
            x: 45.0, // shifted
            y: 40.0,
            width: 80.0,
            height: 40.0,
        },
        mime: "image/png".to_string(),
        content_hash: 0x9999_AAAA, // asset hash changed
        opacity: 1.0,
    });

    let ref_doc = LayoutDocumentSnapshot {
        pages: vec![ref_p0, LayoutPageSnapshot::new(1, 595.0, 842.0)],
    };
    let cand_doc = LayoutDocumentSnapshot {
        pages: vec![
            cand_p0,
            LayoutPageSnapshot::new(1, 595.0, 842.0),
            LayoutPageSnapshot::new(2, 595.0, 842.0),
        ],
    };

    let rep = diff_layout_documents(&ref_doc, &cand_doc, &LayoutStructDiffConfig::default());
    assert_eq!(rep.count_category(LayoutDriftCategory::PageCountDelta), 1);
    assert_eq!(rep.count_category(LayoutDriftCategory::TableWidthDrift), 1);
    assert_eq!(rep.count_category(LayoutDriftCategory::ColorMismatch), 1);
    assert_eq!(
        rep.count_category(LayoutDriftCategory::ImageGeometryDrift),
        1
    );
}

#[test]
fn test_18_scene_layer_tree_extraction_and_region_correlation() {
    let mut ref_tree = SceneLayerTree::new(0, 64.0, 64.0);
    ref_tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: RectPx {
                x: 12.0,
                y: 12.0,
                width: 20.0,
                height: 20.0,
            },
            brush: PaintBrush::Solid(PaintColor::rgb(30, 80, 200)),
        },
    );
    ref_tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::DrawText {
            x: 10.0,
            y: 48.0,
            text: "Hello".to_string(),
            font_family: "Noto Sans".to_string(),
            font_resource_id: None,
            font_size_px: 12.0,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            width_px: 32.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        },
    );

    let mut cand_tree = SceneLayerTree::new(0, 64.0, 64.0);
    cand_tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: RectPx {
                x: 12.0,
                y: 12.0,
                width: 20.0,
                height: 20.0,
            },
            brush: PaintBrush::Solid(PaintColor::rgb(220, 40, 40)), // color changed!
        },
    );
    cand_tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::DrawText {
            x: 10.0,
            y: 48.0,
            text: "Hello".to_string(),
            font_family: "Noto Sans".to_string(),
            font_resource_id: None,
            font_size_px: 12.0,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            width_px: 32.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        },
    );

    let ref_snap = LayoutPageSnapshot::from_scene_layer_tree(&ref_tree);
    let cand_snap = LayoutPageSnapshot::from_scene_layer_tree(&cand_tree);
    assert_eq!(ref_snap.shapes.len(), 1);
    assert_eq!(ref_snap.text_runs.len(), 1);

    let mut ref_rgba = make_solid_rgba(64, 64, [255, 255, 255, 255]);
    let mut cand_rgba = make_solid_rgba(64, 64, [255, 255, 255, 255]);
    fill_rgba_rect(&mut ref_rgba, 64, 64, [12, 12, 20, 20], [30, 80, 200, 255]);
    fill_rgba_rect(&mut cand_rgba, 64, 64, [12, 12, 20, 20], [220, 40, 40, 255]);

    let engine = VisualDiffProEngine::with_default_config();
    let bundle = engine
        .compare_with_layout(
            DiffImageRef::new(64, 64, &ref_rgba).unwrap(),
            DiffImageRef::new(64, 64, &cand_rgba).unwrap(),
            &ref_snap,
            &cand_snap,
        )
        .unwrap();

    assert_eq!(bundle.report.regions.len(), 1);
    assert_eq!(bundle.report.region_correlations.len(), 1);
    let corr = &bundle.report.region_correlations[0];
    assert!(
        corr.categories
            .contains(&LayoutDriftCategory::ColorMismatch)
    );
    assert!(corr.explanation_en.contains("fill color mismatch"));
    assert!(corr.explanation_ko.contains("채우기 색상"));
}

#[test]
fn test_19_engine_gate_verdicts_ignore_rects_and_dimension_policies() {
    let w = 48u32;
    let h = 48u32;
    let a = make_solid_rgba(w, h, [255, 255, 255, 255]);
    let mut b = a.clone();
    fill_rgba_rect(&mut b, w, h, [32, 4, 12, 8], [220, 20, 20, 255]);

    // Strict gate fails on unmasked defect
    let strict_engine = VisualDiffProEngine::new(VisualDiffConfig::strict());
    let fail_rep = strict_engine
        .compare_rgba(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();
    assert!(fail_rep.verdict.is_fail());

    // Masking out [32, 4, 12, 8] turns strict verdict into PASS
    let masked_engine = VisualDiffProEngine::new(
        VisualDiffConfig::strict().with_ignore_rect(PixelRect::new(32, 4, 12, 8)),
    );
    let pass_rep = masked_engine
        .compare_rgba(
            DiffImageRef::new(w, h, &a).unwrap(),
            DiffImageRef::new(w, h, &b).unwrap(),
        )
        .unwrap();
    assert_eq!(pass_rep.masked_pixels, 96);
    assert_eq!(pass_rep.verdict, DiffVerdict::Pass);
    assert_eq!(pass_rep.ssim, 1.0);
    assert_eq!(pass_rep.max_delta_e, 0.0);

    // Dimension mismatch policies: Error vs PadToUnion vs CropToIntersection
    let small = make_solid_rgba(32, 32, [255, 255, 255, 255]);
    let ref_big = DiffImageRef::new(w, h, &a).unwrap();
    let cand_small = DiffImageRef::new(32, 32, &small).unwrap();

    assert!(matches!(
        VisualDiffProEngine::with_default_config().compare_rgba(ref_big, cand_small),
        Err(VisualDiffError::DimensionMismatch { .. })
    ));

    let padded_rep = VisualDiffProEngine::new(VisualDiffConfig::default().with_dimension_policy(
        DimensionMismatchPolicy::PadToUnion {
            fill: [255, 255, 255, 255],
        },
    ))
    .compare_rgba(ref_big, cand_small)
    .unwrap();
    assert!(padded_rep.dimensions_adapted);
    assert_eq!(padded_rep.width, 48);
    assert_eq!(padded_rep.height, 48);
    assert_eq!(padded_rep.ssim, 1.0);

    let cropped_rep = VisualDiffProEngine::new(
        VisualDiffConfig::default()
            .with_dimension_policy(DimensionMismatchPolicy::CropToIntersection),
    )
    .compare_rgba(ref_big, cand_small)
    .unwrap();
    assert!(cropped_rep.dimensions_adapted);
    assert_eq!(cropped_rep.width, 32);
    assert_eq!(cropped_rep.height, 32);
    assert_eq!(cropped_rep.ssim, 1.0);
}

#[test]
fn test_20_raster_surface_multipage_and_report_formatting() {
    let w = 48u32;
    let h = 48u32;
    let p1_rgba = make_textured_rgba(w, h);
    let mut p2_bad_rgba = p1_rgba.clone();
    fill_rgba_rect(&mut p2_bad_rgba, w, h, [8, 8, 24, 24], [240, 20, 20, 255]);

    // Verify direct RasterSurface integration
    let surf_a = RasterSurface::from_rgba8(w, h, 96.0, &p1_rgba).unwrap();
    let surf_b = RasterSurface::from_rgba8(w, h, 96.0, &p1_rgba).unwrap();
    let engine = VisualDiffProEngine::with_default_config();
    let surf_rep = engine.compare_surfaces(&surf_a, &surf_b).unwrap();
    assert_eq!(surf_rep.verdict, DiffVerdict::Pass);
    assert!(surf_rep.psnr_db.is_infinite());

    // JSON round-trip including f64::INFINITY PSNR
    let json = surf_rep.to_json_pretty().expect("serialize report");
    let parsed: PerceptualDiffReport = serde_json::from_str(&json).expect("deserialize report");
    assert!(parsed.psnr_db.is_infinite());
    assert_eq!(parsed.ssim, 1.0);

    // Multi-page comparison: page 0 identical, page 1 regresses -> worst_page_index == Some(1)
    let r0 = DiffImageRef::new(w, h, &p1_rgba).unwrap();
    let r1 = DiffImageRef::new(w, h, &p1_rgba).unwrap();
    let c0 = DiffImageRef::new(w, h, &p1_rgba).unwrap();
    let c1 = DiffImageRef::new(w, h, &p2_bad_rgba).unwrap();

    let multi = engine
        .compare_document_pages(&[r0, r1], &[c0, c1], None, None)
        .unwrap();
    assert_eq!(multi.pages_compared, 2);
    assert_eq!(multi.page_count_delta, 0);
    assert_eq!(multi.worst_page_index, Some(1));
    assert!(multi.overall_verdict.is_fail());
    assert!(multi.total_regions >= 1);

    let en = multi.summary_en();
    let ko = multi.summary_ko();
    assert!(en.contains("FAIL") && ko.contains("실패"));

    let md = multi.pages[1].to_markdown_table();
    assert!(md.contains("5-Scale MS-SSIM") && md.contains("CIEDE2000"));
}

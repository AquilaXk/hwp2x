//! Comprehensive unit & integration tests for ICC parsing, 3D LUT interpolation,
//! halftoning energy conservation, and CMYK prepress analysis.

use super::*;
use crate::model::color::{Cmyk, Color32, Xyz};
use crate::paint::{PaintBrush, PaintColor};
use crate::renderer::raster_2d::SoftwareRasterizer;
use crate::units::RectPx;

fn mean_u8(buf: &[u8]) -> f64 {
    if buf.is_empty() {
        return 0.0;
    }
    buf.iter().map(|&v| f64::from(v)).sum::<f64>() / buf.len() as f64
}

#[test]
fn icc_builtin_profiles_binary_roundtrip_and_validation() {
    let profiles = [
        (
            IccProfile::srgb(),
            IccColorSpace::Rgb,
            IccProfileClass::Display,
        ),
        (
            IccProfile::adobe_rgb_1998(),
            IccColorSpace::Rgb,
            IccProfileClass::Display,
        ),
        (
            IccProfile::display_p3(),
            IccColorSpace::Rgb,
            IccProfileClass::Display,
        ),
        (
            IccProfile::fogra39_cmyk(),
            IccColorSpace::Cmyk,
            IccProfileClass::Output,
        ),
    ];

    for (orig, expected_cs, expected_class) in profiles {
        let bytes = orig.to_bytes();
        assert!(bytes.len() >= 132);
        assert_eq!(&bytes[36..40], b"acsp");

        let parsed = IccProfile::parse(&bytes).expect("built-in profile must parse cleanly");
        assert_eq!(parsed.header.data_color_space, expected_cs);
        assert_eq!(parsed.header.profile_class, expected_class);
        assert_eq!(parsed.header.pcs, IccColorSpace::Xyz);
        assert_eq!(parsed.description, orig.description);
        assert_eq!(parsed.header.rendering_intent, orig.header.rendering_intent);

        if let (Some(w1), Some(w2)) = (orig.media_white_point, parsed.media_white_point) {
            assert!((w1.x - w2.x).abs() < 2e-5);
            assert!((w1.y - w2.y).abs() < 2e-5);
            assert!((w1.z - w2.z).abs() < 2e-5);
        }
        if let (Some(r1), Some(r2)) = (orig.red_colorant, parsed.red_colorant) {
            assert!((r1.x - r2.x).abs() < 2e-5);
            assert!((r1.y - r2.y).abs() < 2e-5);
            assert!((r1.z - r2.z).abs() < 2e-5);
        }
    }

    // Error handling: truncated input & corrupted 'acsp' signature.
    assert!(matches!(
        IccProfile::parse(&[0u8; 64]),
        Err(IccError::Truncated { .. })
    ));
    let mut bad_sig = IccProfile::srgb().to_bytes();
    bad_sig[36..40].copy_from_slice(b"NOPE");
    assert_eq!(IccProfile::parse(&bad_sig), Err(IccError::InvalidSignature));
}

#[test]
fn icc_trc_curv_and_parametric_types_0_to_4_roundtrip() {
    let curves = [
        ToneCurve::Identity,
        ToneCurve::Gamma(2.2),
        ToneCurve::Sampled((0..=32).map(|i| (i as f64 / 32.0).powf(1.8)).collect()),
        ToneCurve::Parametric {
            func_type: 0,
            params: [2.2, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        },
        ToneCurve::Parametric {
            func_type: 1,
            params: [2.2, 0.95, 0.05, 0.0, 0.0, 0.0, 0.0],
        },
        ToneCurve::Parametric {
            func_type: 2,
            params: [2.0, 0.9, 0.1, 0.02, 0.0, 0.0, 0.0],
        },
        ToneCurve::srgb_parametric(), // Type 3
        ToneCurve::Parametric {
            func_type: 4,
            params: [
                2.4,
                1.0 / 1.055,
                0.055 / 1.055,
                1.0 / 12.92,
                0.04045,
                0.005,
                0.005,
            ],
        },
    ];

    for (idx, curve) in curves.iter().enumerate() {
        // Embed inside an ICC profile to test binary encode + parse roundtrip.
        let mut prof = IccProfile::srgb();
        prof.red_trc = Some(curve.clone());
        let reparsed = IccProfile::parse(&prof.to_bytes()).expect("profile with TRC must parse");
        let parsed_curve = reparsed.red_trc.expect("rTRC must survive roundtrip");

        for step in 1..10 {
            let x = step as f64 / 10.0;
            let y_orig = curve.evaluate(x);
            let y_parsed = parsed_curve.evaluate(x);
            assert!(
                (y_orig - y_parsed).abs() < 5e-3,
                "curve #{idx} at x={x}: orig={y_orig}, parsed={y_parsed}"
            );
            let x_back = parsed_curve.evaluate_inverse(y_parsed);
            assert!(
                (x_back - x).abs() < 5e-3,
                "curve #{idx} inverse at x={x}: y={y_parsed}, x_back={x_back}"
            );
        }
    }
}

#[test]
fn icc_mft1_and_mft2_lut_binary_roundtrip_and_evaluation() {
    let build_lut = |is_16bit: bool| -> IccLut {
        let g = 3usize;
        let mut clut = Vec::with_capacity(g * g * g * 3);
        for r in 0..g {
            for gr in 0..g {
                for b in 0..g {
                    // Swap R and B channels with slight scale to verify non-trivial CLUT mapping.
                    clut.push(b as f64 / (g - 1) as f64);
                    clut.push(gr as f64 / (g - 1) as f64);
                    clut.push(r as f64 / (g - 1) as f64);
                }
            }
        }
        let n_tbl = if is_16bit { 16 } else { 256 };
        let ramp: Vec<f64> = (0..n_tbl).map(|i| i as f64 / (n_tbl - 1) as f64).collect();
        IccLut {
            is_16bit,
            in_channels: 3,
            out_channels: 3,
            grid_points: g as u8,
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            input_tables: vec![ramp.clone(); 3],
            clut,
            output_tables: vec![ramp; 3],
        }
    };

    for is_16bit in [false, true] {
        let mut prof = IccProfile::srgb();
        prof.a2b0 = Some(build_lut(is_16bit));
        let parsed = IccProfile::parse(&prof.to_bytes()).expect("mft1/mft2 profile must parse");
        let lut = parsed.a2b0.expect("A2B0 LUT must survive roundtrip");
        assert_eq!(lut.is_16bit, is_16bit);

        let out = lut.evaluate(&[0.25, 0.50, 0.75]);
        let tol = if is_16bit { 1e-3 } else { 1e-2 };
        assert!((out[0] - 0.75).abs() < tol, "got {:?}", out);
        assert!((out[1] - 0.50).abs() < tol, "got {:?}", out);
        assert!((out[2] - 0.25).abs() < tol, "got {:?}", out);
    }
}

#[test]
fn icc_srgb_adobe_rgb_display_p3_color_accuracy() {
    let srgb = IccProfile::srgb();
    let adobe = IccProfile::adobe_rgb_1998();
    let p3 = IccProfile::display_p3();

    // 1. White & Black invariance across all RGB spaces.
    for (src, dst) in [(&srgb, &adobe), (&srgb, &p3), (&adobe, &p3)] {
        let w = IccProfile::convert_rgb(src, dst, [1.0, 1.0, 1.0], RenderingIntent::Perceptual)
            .expect("white conversion");
        assert!(
            (w[0] - 1.0).abs() < 1e-4 && (w[1] - 1.0).abs() < 1e-4 && (w[2] - 1.0).abs() < 1e-4
        );

        let k = IccProfile::convert_rgb(src, dst, [0.0, 0.0, 0.0], RenderingIntent::Perceptual)
            .expect("black conversion");
        assert!(k[0].abs() < 1e-6 && k[1].abs() < 1e-6 && k[2].abs() < 1e-6);
    }

    // 2. Wide-gamut primary physics checks:
    // sRGB pure green lies well inside Adobe RGB's wider green primary -> positive R/B coordinates in Adobe RGB.
    let srgb_green_in_adobe = IccProfile::convert_rgb(
        &srgb,
        &adobe,
        [0.0, 1.0, 0.0],
        RenderingIntent::RelativeColorimetric,
    )
    .expect("sRGB green -> AdobeRGB");
    assert!(srgb_green_in_adobe[0] > 0.45 && srgb_green_in_adobe[0] < 0.65);
    assert!(srgb_green_in_adobe[1] > 0.90 && srgb_green_in_adobe[1] <= 1.0);
    assert!(srgb_green_in_adobe[2] > 0.15 && srgb_green_in_adobe[2] < 0.35);

    // sRGB pure red lies inside Display P3's wider red primary -> R < 0.95, G > 0.15 in Display P3.
    let srgb_red_in_p3 = IccProfile::convert_rgb(
        &srgb,
        &p3,
        [1.0, 0.0, 0.0],
        RenderingIntent::RelativeColorimetric,
    )
    .expect("sRGB red -> DisplayP3");
    assert!(srgb_red_in_p3[0] > 0.85 && srgb_red_in_p3[0] < 0.96);
    assert!(srgb_red_in_p3[1] > 0.15 && srgb_red_in_p3[1] < 0.28);

    // 3. Round-trip sRGB -> AdobeRGB -> sRGB and sRGB -> DisplayP3 -> sRGB accuracy.
    let samples = [
        [0.5, 0.5, 0.5],
        [0.25, 0.55, 0.80],
        [0.85, 0.35, 0.20],
        [0.10, 0.70, 0.30],
    ];
    for rgb in samples {
        let via_adobe = IccProfile::convert_rgb(
            &adobe,
            &srgb,
            IccProfile::convert_rgb(&srgb, &adobe, rgb, RenderingIntent::RelativeColorimetric)
                .unwrap(),
            RenderingIntent::RelativeColorimetric,
        )
        .unwrap();
        let via_p3 = IccProfile::convert_rgb(
            &p3,
            &srgb,
            IccProfile::convert_rgb(&srgb, &p3, rgb, RenderingIntent::RelativeColorimetric)
                .unwrap(),
            RenderingIntent::RelativeColorimetric,
        )
        .unwrap();
        for ch in 0..3 {
            assert!((via_adobe[ch] - rgb[ch]).abs() < 1e-3);
            assert!((via_p3[ch] - rgb[ch]).abs() < 1e-3);
        }
    }

    // 4. Bradford D65 <-> D50 adaptation round-trip.
    let d65 = Xyz::D65_WHITE;
    let d50 = IccXyz::from_d65_xyz(d65);
    assert!((d50.x - ICC_D50_WHITE.x).abs() < 1e-4);
    assert!((d50.y - ICC_D50_WHITE.y).abs() < 1e-4);
    assert!((d50.z - ICC_D50_WHITE.z).abs() < 1e-4);
    let back_d65 = d50.to_d65_xyz();
    assert!((back_d65.x - d65.x).abs() < 1e-4);
    assert!((back_d65.y - d65.y).abs() < 1e-4);
    assert!((back_d65.z - d65.z).abs() < 1e-4);
}

#[test]
fn icc_fogra39_cmyk_separation_and_roundtrip() {
    let srgb = IccProfile::srgb();
    let fogra = IccProfile::parse(&IccProfile::fogra39_cmyk().to_bytes())
        .expect("FOGRA39 CMYK must roundtrip through binary");

    let white_cmyk = IccProfile::convert_rgb_to_cmyk(&srgb, &fogra, [1.0, 1.0, 1.0]).unwrap();
    assert!(
        tac_percent(white_cmyk) < 20.0,
        "white TAC too high: {:?}",
        white_cmyk
    );

    let black_cmyk = IccProfile::convert_rgb_to_cmyk(&srgb, &fogra, [0.0, 0.0, 0.0]).unwrap();
    assert!(
        black_cmyk.k > 0.75,
        "black should have strong K: {:?}",
        black_cmyk
    );
    assert!(
        tac_percent(black_cmyk) <= 305.0,
        "FOGRA39 black TAC should be near/below 300%: {}",
        tac_percent(black_cmyk)
    );

    let red_cmyk = IccProfile::convert_rgb_to_cmyk(&srgb, &fogra, [1.0, 0.0, 0.0]).unwrap();
    assert!(
        red_cmyk.m > 0.65 && red_cmyk.y > 0.65 && red_cmyk.c < 0.35,
        "red should separate primarily to M+Y: {:?}",
        red_cmyk
    );

    let back_red = IccProfile::convert_cmyk_to_rgb(&fogra, &srgb, red_cmyk).unwrap();
    assert!(
        back_red[0] > back_red[1] + 0.35 && back_red[0] > back_red[2] + 0.35,
        "red proof should remain distinctly red: {:?}",
        back_red
    );
}

#[test]
fn lut3d_tetrahedral_preserves_exact_neutral_axis_unlike_trilinear() {
    // Construct an asymmetric gamut-warping LUT whose neutral lattice points (r == g == b)
    // are strictly gray [t, t, t], while off-diagonal vertices carry strong chromatic shifts.
    let lut = Lut3D::from_fn(9, |[r, g, b]| {
        if (r - g).abs() < 1e-6 && (g - b).abs() < 1e-6 {
            [r, r, r]
        } else {
            [
                (r * 0.75 + 0.25).clamp(0.0, 1.0),
                (g * 0.40).clamp(0.0, 1.0),
                (b * 0.55 + 0.35).clamp(0.0, 1.0),
            ]
        }
    });

    // Evaluate mid-cell neutral gray inputs (strictly between lattice points).
    for &t in &[0.0625_f32, 0.3125, 0.5625, 0.8125] {
        let tet = lut.eval_tetrahedral([t, t, t]);
        let tri = lut.eval_trilinear([t, t, t]);

        // Sakamoto Tetrahedral MUST preserve exact neutral gray (zero chroma error).
        let tet_chroma = tet[0].max(tet[1]).max(tet[2]) - tet[0].min(tet[1]).min(tet[2]);
        assert!(
            tet_chroma < 1e-6,
            "tetrahedral leaked chroma {tet_chroma} at t={t}: {tet:?}"
        );
        assert!((tet[0] - t).abs() < 1e-5);

        // Trilinear averages all 8 cube corners, leaking chroma from the 6 off-diagonal vertices.
        let tri_chroma = tri[0].max(tri[1]).max(tri[2]) - tri[0].min(tri[1]).min(tri[2]);
        assert!(
            tri_chroma > 0.02,
            "expected trilinear chroma leak on asymmetric LUT at t={t}, got {tri_chroma}"
        );
    }

    // Verify zero chroma leak across ALL 256 gray levels in the fast Q16 fixed-point integer path!
    for v in 0..=255u8 {
        let [r, g, b] = lut.eval_u8_fixed(v, v, v, LutInterpolation::Tetrahedral);
        assert_eq!(r, g, "fixed-point tetrahedral neutral drift at v={v}");
        assert_eq!(g, b, "fixed-point tetrahedral neutral drift at v={v}");
        assert!(r.abs_diff(v) <= 1);
    }
}

#[test]
fn lut3d_icc_batch_rgba8_and_premul_transforms_match_reference() {
    let srgb = IccProfile::srgb();
    let p3 = IccProfile::display_p3();
    let lut = Lut3D::from_icc_profiles(&srgb, &p3, RenderingIntent::RelativeColorimetric, 17)
        .expect("build sRGB->DisplayP3 3D LUT");

    let input_rgba: Vec<u8> = vec![
        255, 0, 0, 255, // opaque red
        0, 255, 0, 128, // semi-transparent green
        40, 120, 210, 200, // mid blue
        180, 180, 180, 255, // neutral gray
        10, 20, 30, 0, // fully transparent
    ];

    let out_rgba = lut.transform_rgba8(&input_rgba, LutInterpolation::Tetrahedral);
    assert_eq!(out_rgba.len(), input_rgba.len());

    // Compare each pixel against direct floating-point ICC conversion and check alpha preservation.
    for (src_px, dst_px) in input_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out_rgba.as_chunks::<4>().0.iter())
    {
        assert_eq!(dst_px[3], src_px[3], "alpha must be preserved exactly");
        let ref_rgb = IccProfile::convert_rgb(
            &srgb,
            &p3,
            [
                f64::from(src_px[0]) / 255.0,
                f64::from(src_px[1]) / 255.0,
                f64::from(src_px[2]) / 255.0,
            ],
            RenderingIntent::RelativeColorimetric,
        )
        .unwrap();
        for ch in 0..3 {
            let ref_u8 = (ref_rgb[ch] * 255.0).round() as u8;
            assert!(
                dst_px[ch].abs_diff(ref_u8) <= 3,
                "channel {ch} mismatch: lut={}, ref={ref_u8}",
                dst_px[ch]
            );
        }
    }

    // Premultiplied buffer transform matches SoftwareRasterizer pixel format.
    let mut raster = SoftwareRasterizer::new_with_color(8, 8, PaintColor::rgba(255, 0, 0, 255));
    lut.transform_premul_u32_in_place(raster.pixels_premul_mut(), LutInterpolation::Tetrahedral);
    let px = raster.pixel_rgba(4, 4);
    assert_eq!(px[3], 255);
    assert!(
        px[0] < 245 && px[1] > 35,
        "sRGB red -> DisplayP3 expected shifted RGB: {px:?}"
    );
}

#[test]
fn halftone_bayer_2x2_4x4_8x8_conserves_mean_luminance() {
    let w = 64usize;
    let h = 64usize;
    for order in [
        BayerOrder::Order2x2,
        BayerOrder::Order4x4,
        BayerOrder::Order8x8,
    ] {
        // Verify rank matrix is a valid permutation of 0..N^2.
        let side = order.side();
        let mut sorted = order.rank_table().to_vec();
        sorted.sort_unstable();
        let expected: Vec<u8> = (0..(side * side) as u8).collect();
        assert_eq!(sorted, expected);

        for &level in &[0u8, 64, 128, 192, 255] {
            let img = vec![level; w * h];
            let ht = halftone_bayer(&img, w, h, order);
            assert!(ht.iter().all(|&p| p == 0 || p == 255));
            let m = mean_u8(&ht);
            assert!(
                (m - f64::from(level)).abs() <= 4.0,
                "Bayer {order:?} level={level}: mean={m}"
            );
        }
    }
}

#[test]
fn halftone_clustered_dot_cmyk_angles_and_luminance_conservation() {
    let w = 96usize;
    let h = 96usize;
    let angles = CmykScreenAngles::classic();
    assert_eq!(angles.cyan_deg, 15.0);
    assert_eq!(angles.magenta_deg, 75.0);
    assert_eq!(angles.yellow_deg, 0.0);
    assert_eq!(angles.black_deg, 45.0);

    for spot_fn in [
        SpotFunction::Euclidean,
        SpotFunction::Round,
        SpotFunction::Line,
    ] {
        for &level in &[0u8, 64, 128, 192, 255] {
            let img = vec![level; w * h];
            let cfg = ClusteredDotConfig {
                frequency_lpi: 30.0,
                dpi: 300.0,
                angle_deg: CMYK_ANGLE_BLACK_DEG,
                spot_fn,
            };
            let ht = halftone_clustered_dot(&img, w, h, cfg);
            assert!(ht.iter().all(|&p| p == 0 || p == 255));
            let m = mean_u8(&ht);
            assert!(
                (m - f64::from(level)).abs() <= 8.0,
                "ClusteredDot {spot_fn:?} level={level}: mean={m}"
            );
        }
    }

    // 4-plate CMYK screening at 15/75/0/45 produces distinct non-identical dot masks for equal ink levels.
    let uniform_cmyk = vec![Cmyk::new(0.45, 0.45, 0.45, 0.45); w * h];
    let plates = halftone_cmyk_clustered_dot(
        &uniform_cmyk,
        w,
        h,
        30.0,
        300.0,
        angles,
        SpotFunction::Euclidean,
    );
    assert_ne!(plates.cyan, plates.magenta);
    assert_ne!(plates.cyan, plates.yellow);
    assert_ne!(plates.cyan, plates.black);
    assert_ne!(plates.magenta, plates.black);
    for (name, plate) in [
        ("C", &plates.cyan),
        ("M", &plates.magenta),
        ("Y", &plates.yellow),
        ("K", &plates.black),
    ] {
        let coverage = mean_u8(plate) / 255.0;
        assert!(
            (coverage - 0.45).abs() < 0.04,
            "plate {name} ink coverage drifted: {coverage}"
        );
    }
}

#[test]
fn halftone_error_diffusion_all_5_kernels_energy_conservation() {
    let w = 64usize;
    let h = 64usize;
    let full_kernels = [
        ErrorDiffusionKernel::FloydSteinberg,
        ErrorDiffusionKernel::JarvisJudiceNinke,
        ErrorDiffusionKernel::Stucki,
        ErrorDiffusionKernel::SierraLite,
    ];

    for kernel in full_kernels {
        for &level in &[0u8, 64, 128, 192, 255] {
            let img = vec![level; w * h];
            let ht = halftone_error_diffusion(&img, w, h, kernel, true);
            assert!(ht.iter().all(|&p| p == 0 || p == 255));
            let m = mean_u8(&ht);
            assert!(
                (m - f64::from(level)).abs() <= 4.0,
                "ErrorDiffusion {kernel:?} level={level}: mean={m}"
            );
        }
    }

    // Atkinson (6/8 error diffusion) preserves exact extremes, symmetric 50% midgray, and strict monotonicity.
    let atk_0 = mean_u8(&halftone_error_diffusion(
        &vec![0u8; w * h],
        w,
        h,
        ErrorDiffusionKernel::Atkinson,
        true,
    ));
    let atk_64 = mean_u8(&halftone_error_diffusion(
        &vec![64u8; w * h],
        w,
        h,
        ErrorDiffusionKernel::Atkinson,
        true,
    ));
    let atk_128 = mean_u8(&halftone_error_diffusion(
        &vec![128u8; w * h],
        w,
        h,
        ErrorDiffusionKernel::Atkinson,
        true,
    ));
    let atk_192 = mean_u8(&halftone_error_diffusion(
        &vec![192u8; w * h],
        w,
        h,
        ErrorDiffusionKernel::Atkinson,
        true,
    ));
    let atk_255 = mean_u8(&halftone_error_diffusion(
        &vec![255u8; w * h],
        w,
        h,
        ErrorDiffusionKernel::Atkinson,
        true,
    ));
    assert_eq!(atk_0, 0.0);
    assert_eq!(atk_255, 255.0);
    assert!((atk_128 - 128.0).abs() <= 5.0);
    assert!(atk_0 < atk_64 && atk_64 < atk_128 && atk_128 < atk_192 && atk_192 < atk_255);
}

#[test]
fn halftone_blue_noise_void_and_cluster_bijection_uniformity_and_spacing() {
    let size = 16usize;
    let mask = BlueNoiseMask::generate(size, 0xCAFE_BABE_1234_5678);
    assert_eq!(mask.size(), size);
    assert_eq!(mask.ranks().len(), size * size);

    // 1. Every rank 0..(size*size) must appear exactly once (strict bijection).
    let mut sorted = mask.ranks().to_vec();
    sorted.sort_unstable();
    let expected: Vec<u16> = (0..(size * size) as u16).collect();
    assert_eq!(sorted, expected);

    // 2. Mean luminance conservation across full gray ramp when tiled.
    let w = 64usize;
    let h = 64usize;
    for &level in &[0u8, 64, 128, 192, 255] {
        let img = vec![level; w * h];
        let ht = mask.halftone(&img, w, h);
        let m = mean_u8(&ht);
        assert!(
            (m - f64::from(level)).abs() <= 2.5,
            "BlueNoise level={level}: mean={m}"
        );
    }

    // 3. Blue-noise spatial dispersion: lowest 16 ranks (~6.25% dots) must not clump together.
    let sparse_pts: Vec<(usize, usize)> = mask
        .ranks()
        .iter()
        .enumerate()
        .filter(|&(_, &r)| r < 16)
        .map(|(i, _)| (i % size, i / size))
        .collect();
    assert_eq!(sparse_pts.len(), 16);

    let mut min_dist = f64::INFINITY;
    let mut sum_nn = 0.0f64;
    for (i, &(x1, y1)) in sparse_pts.iter().enumerate() {
        let mut best = f64::INFINITY;
        for (j, &(x2, y2)) in sparse_pts.iter().enumerate() {
            if i == j {
                continue;
            }
            let dx = x1.abs_diff(x2).min(size - x1.abs_diff(x2)) as f64;
            let dy = y1.abs_diff(y2).min(size - y1.abs_diff(y2)) as f64;
            let d = dx.hypot(dy);
            if d < best {
                best = d;
            }
        }
        min_dist = min_dist.min(best);
        sum_nn += best;
    }
    let avg_nn = sum_nn / sparse_pts.len() as f64;
    assert!(
        min_dist >= 2.0 && avg_nn >= 3.0,
        "expected blue-noise well-spaced dots (min_dist={min_dist:.2}, avg_nn={avg_nn:.2})"
    );
}

#[test]
fn prepress_tac_analysis_heatmap_and_300_280_clamping() {
    let mut pixels = vec![
        Cmyk::new(0.0, 0.0, 0.0, 0.0),     // 0% safe
        Cmyk::new(0.5, 0.4, 0.3, 0.2),     // 140% safe
        Cmyk::new(0.8, 0.7, 0.6, 0.6),     // 270% warning under 300%, safe under 280%
        Cmyk::new(0.95, 0.90, 0.90, 0.60), // 335% exceeding both
        Cmyk::new(1.0, 1.0, 1.0, 1.0),     // 400% registration black exceeding both
    ];

    let report_300 = analyze_tac(&pixels, 5, 1, TAC_LIMIT_COATED_SHEETFED);
    assert!(!report_300.is_compliant());
    assert_eq!(report_300.exceeding_pixel_count, 2);
    assert!((report_300.peak_tac - 400.0).abs() < 1e-6);
    assert!((report_300.max_excess_tac - 100.0).abs() < 1e-6);

    // Heatmap flags safe pixels in grayscale (R==G==B) and exceeding pixels with R=255, G=0.
    let heatmap = render_tac_heatmap_rgba8(&pixels, 5, 1, TAC_LIMIT_COATED_SHEETFED);
    assert_eq!(heatmap.len(), 20);
    assert_eq!(heatmap[0], heatmap[1]);
    assert_eq!(heatmap[1], heatmap[2]); // safe pixel 0 is grayscale
    assert_eq!(heatmap[16], 255); // exceeding pixel 4 has R=255
    assert_eq!(heatmap[17], 0); // exceeding pixel 4 has G=0

    // Clamp to 300% (FOGRA39 coated sheetfed).
    let mut clamped_300 = pixels.clone();
    let count_300 = clamp_tac_buffer(&mut clamped_300, TAC_LIMIT_COATED_SHEETFED);
    assert_eq!(count_300, 2);
    assert!(analyze_tac(&clamped_300, 5, 1, TAC_LIMIT_COATED_SHEETFED).is_compliant());
    // Pixel 3 (0.95, 0.90, 0.90, 0.60) should have used GCR to increase K while keeping hue exact!
    assert!(clamped_300[3].k > 0.60);
    assert!((clamped_300[3].c - clamped_300[3].m - 0.05).abs() < 1e-6);

    // Clamp to 280% (uncoated web offset).
    let count_280 = clamp_tac_buffer(&mut pixels, TAC_LIMIT_UNCOATED_WEB);
    assert_eq!(count_280, 2);
    let post_280 = analyze_tac(&pixels, 5, 1, TAC_LIMIT_UNCOATED_WEB);
    assert!(post_280.is_compliant());
    assert!(post_280.peak_tac <= TAC_LIMIT_UNCOATED_WEB + 1e-6);
}

#[test]
fn prepress_rich_black_vs_pure_k_korean_text_enforcement() {
    let cfg = PureKTextConfig::default();

    // Classify standard print blacks.
    let pure_k = build_rich_black(BlackPolicy::PureK);
    let rich_std = build_rich_black(BlackPolicy::RichBlackStandard);
    let four_color = Cmyk::new(0.85, 0.80, 0.80, 0.90);
    let accent_red = Cmyk::new(0.05, 0.95, 0.90, 0.05);

    assert_eq!(classify_black(pure_k), BlackClassification::PureK);
    assert_eq!(classify_black(rich_std), BlackClassification::RichBlack);
    assert_eq!(
        classify_black(four_color),
        BlackClassification::FourColorBlack
    );
    assert_eq!(classify_black(accent_red), BlackClassification::NonBlack);

    // ICC-converted dark neutral black snaps to crisp K=100% (C=0, M=0, Y=0, K=1.0).
    let enforced_text = enforce_pure_k_text(four_color, &cfg);
    assert_eq!(enforced_text, Cmyk::new(0.0, 0.0, 0.0, 1.0));

    // Chromatic heading text (red) must remain untouched.
    assert_eq!(enforce_pure_k_text(accent_red, &cfg), accent_red);

    // RGB-aware enforcement forces pure K=100% on #050505 Korean body text even if ICC output had tint.
    let from_rgb = enforce_pure_k_text_from_rgb(
        Color32::from_rgb(5, 5, 5),
        Cmyk::new(0.75, 0.60, 0.55, 0.92),
        &cfg,
    );
    assert_eq!(from_rgb, Cmyk::new(0.0, 0.0, 0.0, 1.0));

    // Selective masked buffer enforcement: text pixels become pure-K while graphic rich black stays rich black.
    let mut buf = vec![rich_std, four_color, rich_std, accent_red];
    let text_mask = vec![0u8, 255, 255, 255];
    let converted = enforce_pure_k_text_buffer(&mut buf, &text_mask, &cfg);
    assert_eq!(converted, 2);
    assert_eq!(buf[0], rich_std); // non-text graphic keeps rich black
    assert_eq!(buf[1], Cmyk::new(0.0, 0.0, 0.0, 1.0)); // text pixel 1 -> pure K
    assert_eq!(buf[2], Cmyk::new(0.0, 0.0, 0.0, 1.0)); // text pixel 2 -> pure K
    assert_eq!(buf[3], accent_red); // chromatic text untouched
}

#[test]
fn prepress_overprint_and_knockout_simulation() {
    let cyan_bg = Cmyk::new(1.0, 0.0, 0.0, 0.0);
    let pure_k_text = Cmyk::new(0.0, 0.0, 0.0, 1.0);
    let yellow_fg = Cmyk::new(0.0, 0.0, 1.0, 0.0);

    // Knockout removes cyan underneath pure K text.
    let ko = simulate_overprint(cyan_bg, pure_k_text, OverprintMode::Knockout, 1.0);
    assert_eq!(ko, Cmyk::new(0.0, 0.0, 0.0, 1.0));

    // PDF Non-Zero Overprint (OPM=1) preserves cyan underneath K=100% text (no white misregistration halo).
    let op_nz = simulate_overprint(cyan_bg, pure_k_text, OverprintMode::OverprintNonZero, 1.0);
    assert_eq!(op_nz, Cmyk::new(1.0, 0.0, 0.0, 1.0));

    // Subtractive physical overprint: Yellow over Cyan yields 100% Cyan + 100% Yellow (press green).
    let op_sub = simulate_overprint(cyan_bg, yellow_fg, OverprintMode::OverprintSubtractive, 1.0);
    assert_eq!(op_sub, Cmyk::new(1.0, 0.0, 1.0, 0.0));

    // Buffer overprint helper respects per-pixel alpha.
    let out = simulate_overprint_buffer(
        &[cyan_bg, cyan_bg],
        &[pure_k_text, pure_k_text],
        &[0, 255],
        OverprintMode::OverprintNonZero,
    );
    assert_eq!(out[0], cyan_bg);
    assert_eq!(out[1], Cmyk::new(1.0, 0.0, 0.0, 1.0));
}

#[test]
fn prepress_cmyk_4_plate_separation_preview_buffers() {
    let buf = vec![
        Cmyk::new(1.0, 0.0, 0.0, 0.0), // pure Cyan
        Cmyk::new(0.0, 1.0, 0.0, 0.0), // pure Magenta
        Cmyk::new(0.0, 0.0, 1.0, 0.0), // pure Yellow
        Cmyk::new(0.0, 0.0, 0.0, 1.0), // pure Black
    ];

    let tinted = generate_cmyk_separations(&buf, 2, 2, SeparationPreviewStyle::TintedInk);
    assert_eq!(tinted.cyan.len(), 16);
    assert_eq!(tinted.magenta.len(), 16);
    assert_eq!(tinted.yellow.len(), 16);
    assert_eq!(tinted.black.len(), 16);
    assert_eq!(tinted.composite_proof.len(), 16);

    // Each plate covers exactly 1 of 4 pixels = 25.0%.
    for &cov in &tinted.plate_coverage_percent {
        assert!((cov - 25.0).abs() < 1e-6);
    }

    // Tinted ink checks: pixel 0 on Cyan plate is pure cyan [0, 255, 255, 255], pixel 1 is white [255, 255, 255, 255].
    assert_eq!(&tinted.cyan[0..4], &[0, 255, 255, 255]);
    assert_eq!(&tinted.cyan[4..8], &[255, 255, 255, 255]);
    assert_eq!(&tinted.magenta[4..8], &[255, 0, 255, 255]);
    assert_eq!(&tinted.yellow[8..12], &[255, 255, 0, 255]);
    assert_eq!(&tinted.black[12..16], &[0, 0, 0, 255]);

    // Monochrome positive film: 100% ink renders black [0, 0, 0, 255], 0% ink renders white [255, 255, 255, 255].
    let mono = generate_cmyk_separations(&buf, 2, 2, SeparationPreviewStyle::MonochromeFilm);
    assert_eq!(&mono.cyan[0..4], &[0, 0, 0, 255]);
    assert_eq!(&mono.cyan[4..8], &[255, 255, 255, 255]);
}

#[test]
fn end_to_end_rasterizer_to_icc_lut_prepress_and_cmyk_halftone_pipeline() {
    let w = 16u32;
    let h = 16u32;
    let mut raster = SoftwareRasterizer::new_with_color(w, h, PaintColor::rgba(255, 255, 255, 255));
    // Paint a dark black text box on the left and a saturated blue banner on the right.
    raster.fill_rect(
        RectPx {
            x: 0.0,
            y: 0.0,
            width: 8.0,
            height: 16.0,
        },
        &PaintBrush::Solid(PaintColor::rgba(0, 0, 0, 255)),
    );
    raster.fill_rect(
        RectPx {
            x: 8.0,
            y: 0.0,
            width: 8.0,
            height: 16.0,
        },
        &PaintBrush::Solid(PaintColor::rgba(30, 90, 210, 255)),
    );

    // 1. Apply sRGB -> Display P3 tetrahedral 3D LUT in-place on premultiplied canvas.
    let srgb = IccProfile::srgb();
    let p3 = IccProfile::display_p3();
    let fogra = IccProfile::fogra39_cmyk();
    let lut = Lut3D::from_icc_profiles(&srgb, &p3, RenderingIntent::Perceptual, 17).unwrap();
    lut.transform_premul_u32_in_place(raster.pixels_premul_mut(), LutInterpolation::Tetrahedral);

    // 2. Separate straight RGBA8 to FOGRA39 CMYK.
    let rgba = raster.to_rgba8();
    let mut cmyk_buf: Vec<Cmyk> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| {
            IccProfile::convert_rgb_to_cmyk(
                &p3,
                &fogra,
                [
                    f64::from(px[0]) / 255.0,
                    f64::from(px[1]) / 255.0,
                    f64::from(px[2]) / 255.0,
                ],
            )
            .unwrap()
        })
        .collect();

    // 3. Enforce pure-K text on left half & clamp TAC to 280%.
    let mut text_mask = vec![0u8; (w * h) as usize];
    for y in 0..h as usize {
        for x in 0..8usize {
            text_mask[y * w as usize + x] = 255;
        }
    }
    enforce_pure_k_text_buffer(&mut cmyk_buf, &text_mask, &PureKTextConfig::default());
    clamp_tac_buffer(&mut cmyk_buf, TAC_LIMIT_UNCOATED_WEB);

    assert!(analyze_tac(&cmyk_buf, w as usize, h as usize, TAC_LIMIT_UNCOATED_WEB).is_compliant());
    // Text region pixel (2, 2) must now be pure K=100%.
    assert_eq!(cmyk_buf[2 * w as usize + 2], Cmyk::new(0.0, 0.0, 0.0, 1.0));

    // 4. Screen into classic 15/75/0/45 CMYK halftone plates & verify grayscale luma helper.
    let plates = halftone_cmyk_clustered_dot(
        &cmyk_buf,
        w as usize,
        h as usize,
        30.0,
        300.0,
        CmykScreenAngles::classic(),
        SpotFunction::Euclidean,
    );
    assert_eq!(plates.cyan.len(), (w * h) as usize);
    assert_eq!(plates.black[2 * w as usize + 2], 255); // K=100% text prints solid on K plate
    assert_eq!(plates.cyan[2 * w as usize + 2], 0); // zero C ink on K=100% text

    let luma = rgba8_to_luma(&rgba);
    let dithered = halftone_grayscale(
        &luma,
        w as usize,
        h as usize,
        &HalftoneMethod::ErrorDiffusion {
            kernel: ErrorDiffusionKernel::FloydSteinberg,
            serpentine: true,
        },
    );
    assert_eq!(dithered.len(), (w * h) as usize);
}

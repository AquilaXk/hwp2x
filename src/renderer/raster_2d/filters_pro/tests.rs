//! Comprehensive unit tests for `renderer::raster_2d::filters_pro`.

use super::*;
use crate::paint::raster_pro::RgbaImage;
use crate::renderer::raster_2d::compositor::premultiply_rgba;

/// Build a deterministic pseudo-random RGBA test image (straight alpha) with no external RNG.
fn make_pattern_image(width: u32, height: u32, seed: u64) -> RgbaImageBuf {
    let mut state = seed.wrapping_add(0x1234_5678_9ABC_DEF0);
    let mut next_u8 = || -> u8 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as u8
    };
    let mut buf = RgbaImageBuf::new(width, height).expect("valid dimensions");
    for y in 0..height {
        for x in 0..width {
            let r = next_u8();
            let g = next_u8();
            let b = next_u8();
            let a = next_u8().max(64);
            buf.set_pixel(x, y, [r, g, b, a]);
        }
    }
    buf
}

/// Build an image with a bright centered disk on a transparent black background.
fn make_centered_disk(width: u32, height: u32, radius: f32, rgba: [u8; 4]) -> RgbaImageBuf {
    let mut buf = RgbaImageBuf::new(width, height).expect("valid dimensions");
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let r2 = radius * radius;
    for y in 0..height {
        for x in 0..width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            if dx * dx + dy * dy <= r2 {
                buf.set_pixel(x, y, rgba);
            }
        }
    }
    buf
}

/// Build a smooth dome alpha height-field for lighting tests (`alpha = 255 * sqrt(1 - (r/R)^2)`).
fn make_hemisphere_alpha(width: u32, height: u32, radius: f32) -> RgbaImageBuf {
    let mut buf = RgbaImageBuf::new(width, height).expect("valid dimensions");
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    for y in 0..height {
        for x in 0..width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let r2 = (dx * dx + dy * dy) / (radius * radius);
            if r2 < 1.0 {
                let h = (1.0 - r2).sqrt();
                let a = clamp_u8_unit(h);
                buf.set_pixel(x, y, [200, 180, 160, a]);
            }
        }
    }
    buf
}

#[test]
fn test_01_rgba_buf_premul_straight_roundtrip_and_interop() {
    let mut buf = RgbaImageBuf::new(4, 2).expect("alloc");
    buf.set_pixel(0, 0, [255, 128, 64, 255]);
    buf.set_pixel(1, 0, [200, 100, 50, 128]);
    buf.set_pixel(2, 0, [180, 90, 45, 0]);
    buf.set_pixel(3, 0, [255, 255, 255, 200]);

    let pm = buf.to_premultiplied();
    assert_eq!(pm.alpha_mode, AlphaMode::Premultiplied);
    assert_eq!(pm.pixel(0, 0), Some([255, 128, 64, 255]));
    assert_eq!(pm.pixel(2, 0), Some([0, 0, 0, 0]));
    let p1 = pm.pixel(1, 0).expect("pixel 1,0");
    assert!(p1[0] <= p1[3] && p1[1] <= p1[3] && p1[2] <= p1[3]);

    let back = pm.to_straight();
    assert_eq!(back.alpha_mode, AlphaMode::Straight);
    assert_eq!(back.pixel(0, 0), Some([255, 128, 64, 255]));
    let b1 = back.pixel(1, 0).expect("back 1,0");
    assert!(b1[0].abs_diff(200) <= 2);
    assert!(b1[1].abs_diff(100) <= 2);
    assert!(b1[2].abs_diff(50) <= 2);
    assert_eq!(b1[3], 128);

    // Interop with `paint::raster_pro::RgbaImage`.
    let raster_img: RgbaImage = back.to_rgba_image();
    let from_img = RgbaImageBuf::from_rgba_image(&raster_img).expect("from RgbaImage");
    assert_eq!(from_img, back);

    // Interop with `SoftwareRasterizer` packed premultiplied u32 buffer.
    let packed = buf.to_packed_premul();
    assert_eq!(packed[0], premultiply_rgba(255, 128, 64, 255));
    let from_packed = RgbaImageBuf::from_packed_premul(4, 2, &packed).expect("from packed");
    assert_eq!(from_packed, pm);

    // SourceAlpha extraction preserves only alpha with zeroed RGB.
    let alpha_only = buf.extract_alpha_buf();
    assert_eq!(alpha_only.pixel(0, 0), Some([0, 0, 0, 255]));
    assert_eq!(alpha_only.pixel(1, 0), Some([0, 0, 0, 128]));
    assert_eq!(alpha_only.pixel(2, 0), Some([0, 0, 0, 0]));
}

#[test]
fn test_02_gaussian_exact_vs_three_pass_box_energy_conservation() {
    // Centered opaque white disk well inside 64x64 canvas so boundary truncation is zero.
    let src = make_centered_disk(64, 64, 8.0, [240, 160, 80, 255]).into_premultiplied();
    let src_energy = src.channel_sums();

    let exact = gaussian_blur_exact(&src, 6.0, 6.0, EdgeMode::None);
    let box3 = gaussian_blur_box_3pass(&src, 6.0, 6.0, EdgeMode::None);

    let exact_energy = exact.channel_sums();
    let box3_energy = box3.channel_sums();

    // Both exact Gaussian and 3-pass O(1) sliding-sum box blur must conserve total energy
    // within 2% (small quantization rounding over 4096 pixels).
    for c in 0..4 {
        let rel_exact = (exact_energy[c] - src_energy[c]).abs() / src_energy[c];
        let rel_box3 = (box3_energy[c] - src_energy[c]).abs() / src_energy[c];
        assert!(
            rel_exact < 0.02,
            "exact Gaussian channel {c} energy drift {rel_exact:.4}"
        );
        assert!(
            rel_box3 < 0.02,
            "3-pass box blur channel {c} energy drift {rel_box3:.4}"
        );
    }

    // Furthermore, 3-pass box blur must closely approximate the exact Gaussian profile.
    let rms = exact.rms_diff(&box3).expect("same size");
    assert!(
        rms < 3.5,
        "exact Gaussian vs 3-pass box RMS difference too large: {rms:.2}"
    );
}

#[test]
fn test_03_gaussian_auto_dispatch_and_anisotropic_blur() {
    let mut impulse = RgbaImageBuf::new(31, 31).expect("alloc");
    impulse.set_pixel(15, 15, [255, 255, 255, 255]);

    // Pure horizontal blur (`sigma_x = 3.0`, `sigma_y = 0.0`) must spread ONLY along row y=15.
    let horiz = gaussian_blur(&impulse, &GaussianBlurParams::new(3.0, 0.0));
    assert!(horiz.pixel(18, 15).unwrap()[3] > 10);
    assert_eq!(horiz.pixel(15, 14).unwrap()[3], 0);
    assert_eq!(horiz.pixel(15, 16).unwrap()[3], 0);

    // Auto dispatch at sigma > 4 uses 3-pass box blur; verify equality with explicit ThreePassBox.
    let auto_large = gaussian_blur(&impulse, &GaussianBlurParams::uniform(5.5));
    let explicit_box = gaussian_blur(
        &impulse,
        &GaussianBlurParams::uniform(5.5).with_method(GaussianBlurMethod::ThreePassBox),
    );
    assert_eq!(auto_large, explicit_box);

    // Verify 1D Gaussian kernel normalization and symmetry.
    let k = build_gaussian_kernel_1d(2.5);
    let sum: f32 = k.iter().copied().sum();
    assert!((sum - 1.0).abs() < 1e-5);
    assert!((k[0] - k[k.len() - 1]).abs() < 1e-6);

    // Verify SVG box width formula and Kovesi 3-pass box widths.
    assert!(svg_box_width_for_sigma(6.0) >= 10);
    let boxes = boxes_for_gauss(6.0, 3);
    assert_eq!(boxes.len(), 3);
    assert!(boxes.iter().all(|&b| !b.is_multiple_of(2)));
}

#[test]
fn test_04_dual_kawase_pyramid_blur_energy_and_smoothness() {
    // Constant field must remain invariant under Dual-Kawase downsample + upsample.
    let solid = RgbaImageBuf::from_solid(32, 32, [120, 180, 210, 200]).expect("solid");
    let blurred_solid = dual_kawase_blur(&solid, &DualKawaseParams::new(3, 1.0));
    assert!(blurred_solid.max_channel_diff(&solid).expect("diff") <= 2);

    // High-frequency checkerboard must be smoothed (variance reduced significantly).
    let mut checker = RgbaImageBuf::new(32, 32).expect("alloc");
    for y in 0u32..32 {
        for x in 0u32..32 {
            let v = if (x + y).is_multiple_of(2) { 240 } else { 20 };
            checker.set_pixel(x, y, [v, v, v, 255]);
        }
    }
    let smooth = dual_kawase_blur(&checker, &DualKawaseParams::new(2, 1.0));
    let center = smooth.pixel(16, 16).unwrap()[0];
    assert!(
        (90..=170).contains(&center),
        "expected smoothed mid-gray around 130, got {center}"
    );
}

#[test]
fn test_05_convolve_sobel_edge_response_and_edge_modes() {
    // Vertical step edge at x = 8: left half 0, right half 200.
    let mut step = RgbaImageBuf::new(16, 16).expect("alloc");
    for y in 0..16 {
        for x in 0..16 {
            let v = if x >= 8 { 200 } else { 0 };
            step.set_pixel(x, y, [v, v, v, 255]);
        }
    }

    let gx = convolve_matrix(&step, &ConvolveMatrixParams::sobel_x()).expect("sobel_x");
    let gy = convolve_matrix(&step, &ConvolveMatrixParams::sobel_y()).expect("sobel_y");

    // On the vertical edge (x=7, y=8), Sobel X must saturate strongly while interior flat regions
    // (x=2, y=8 and x=13, y=8) have zero response, and Sobel Y is zero everywhere.
    assert!(gx.pixel(7, 8).unwrap()[0] >= 200);
    assert_eq!(gx.pixel(2, 8).unwrap()[0], 0);
    assert_eq!(gx.pixel(13, 8).unwrap()[0], 0);
    assert_eq!(gy.pixel(7, 8).unwrap()[0], 0);

    // Combined gradient magnitude must peak at the step boundary and vanish in uniform interiors.
    let mag = sobel_gradient_magnitude(&step, EdgeMode::Duplicate);
    assert!(mag.pixel(7, 8).unwrap()[0] >= 180);
    assert_eq!(mag.pixel(2, 8).unwrap()[0], 0);
    assert_eq!(mag.pixel(13, 8).unwrap()[0], 0);

    // Verify Wrap vs Duplicate vs None edge modes produce distinct border behavior on a shifted tap.
    let shift_right = ConvolveMatrixParams::new(3, 1, vec![1.0, 0.0, 0.0]).with_divisor(1.0);
    let dup = convolve_matrix(
        &step,
        &shift_right.clone().with_edge_mode(EdgeMode::Duplicate),
    )
    .expect("dup");
    let wrap =
        convolve_matrix(&step, &shift_right.clone().with_edge_mode(EdgeMode::Wrap)).expect("wrap");
    let none = convolve_matrix(&step, &shift_right.with_edge_mode(EdgeMode::None)).expect("none");

    assert_eq!(dup.pixel(0, 8).unwrap(), [0, 0, 0, 255]);
    assert_eq!(wrap.pixel(0, 8).unwrap(), [200, 200, 200, 255]);
    assert_eq!(none.pixel(0, 8).unwrap(), [0, 0, 0, 0]);
}

#[test]
fn test_06_convolve_laplacian_emboss_and_unsharp_mask() {
    let mut img = RgbaImageBuf::from_solid(16, 16, [100, 100, 100, 255]).expect("solid");
    for y in 6..10 {
        for x in 6..10 {
            img.set_pixel(x, y, [180, 180, 180, 255]);
        }
    }

    // Laplacian sharpen must boost bright edge pixels above 180 while keeping uniform interior flat.
    let sharp =
        convolve_matrix(&img, &ConvolveMatrixParams::laplacian_sharpen(0.5)).expect("sharp");
    assert_eq!(sharp.pixel(1, 1).unwrap()[0], 100);
    assert!(sharp.pixel(6, 6).unwrap()[0] > 180);

    // Emboss with preserve_alpha must keep alpha untouched.
    let embossed = convolve_matrix(&img, &ConvolveMatrixParams::emboss(45.0, 1.0)).expect("emboss");
    assert_eq!(embossed.pixel(6, 6).unwrap()[3], 255);

    // Unsharp mask must increase contrast on the square boundary when threshold is 0, and leave
    // small ripples untouched when threshold is large.
    let usm = unsharp_mask(
        &img,
        &UnsharpMaskParams {
            sigma: 1.0,
            amount: 1.5,
            threshold: 0,
        },
    );
    assert!(usm.pixel(6, 6).unwrap()[0] > 180);

    let usm_gated = unsharp_mask(
        &img,
        &UnsharpMaskParams {
            sigma: 1.0,
            amount: 1.5,
            threshold: 250,
        },
    );
    assert_eq!(usm_gated, img);
}

#[test]
fn test_07_offset_drop_shadow_inner_shadow_and_glow() {
    let disk = make_centered_disk(32, 32, 6.0, [220, 40, 40, 255]);

    // feOffset shifts content cleanly.
    let shifted = fe_offset(&disk, 4, 3, EdgeMode::None);
    assert_eq!(shifted.pixel(20, 19).unwrap()[0], 220);
    assert_eq!(shifted.pixel(10, 10).unwrap()[3], 0);

    // feDropShadow produces a translucent shadow offset to (+4, +4) while keeping the red disk on top.
    let shadowed = fe_drop_shadow(
        &disk,
        &DropShadowParams {
            dx: 4.0,
            dy: 4.0,
            std_deviation_x: 2.0,
            std_deviation_y: 2.0,
            flood_color: [0, 0, 0, 255],
            flood_opacity: 0.8,
            shadow_only: false,
        },
    );
    // Center still shows original opaque red disk.
    assert_eq!(shadowed.pixel(16, 16).unwrap(), [220, 40, 40, 255]);
    // Offset shadow region outside disk has non-zero dark alpha.
    let sp = shadowed.pixel(22, 22).unwrap();
    assert!(sp[3] > 20 && sp[0] < 30);

    // Inner shadow darkens inside the disk near top-left edge without leaking outside alpha=0.
    let inner = apply_inner_shadow(
        &disk,
        &InnerShadowParams {
            dx: 3.0,
            dy: 3.0,
            blur_sigma: 1.5,
            color: [0, 0, 0, 255],
            opacity: 0.75,
        },
    );
    assert_eq!(inner.pixel(1, 1).unwrap()[3], 0);
    assert!(inner.pixel(11, 16).unwrap()[0] < 220);

    // Outer glow adds bright halo outside the disk while keeping disk center intact.
    let glowed = apply_outer_glow(
        &disk,
        &GlowParams {
            radius: 6.0,
            color: [255, 240, 80, 255],
            opacity: 0.9,
            intensity: 1.8,
        },
    );
    let gp = glowed.pixel(24, 16).unwrap();
    assert!(gp[3] > 10 && gp[0] > 200);
}

#[test]
fn test_08_color_matrix_identity_and_hue_rotate_360_invariance() {
    let img = make_pattern_image(16, 16, 777);

    // Identity matrix must leave image bit-for-bit identical.
    let id_out = apply_color_matrix(&img, &ColorMatrix5x4::identity(), ColorInterpolation::SRgb);
    assert_eq!(id_out, img);

    // HueRotate(0°), HueRotate(360°), and HueRotate(-360°) must all be exact identity.
    assert!(ColorMatrix5x4::hue_rotate(0.0).is_identity(1e-6));
    assert!(ColorMatrix5x4::hue_rotate(360.0).is_identity(1e-6));
    assert!(ColorMatrix5x4::hue_rotate(-360.0).is_identity(1e-6));
    let rot360 = apply_color_matrix(
        &img,
        &ColorMatrix5x4::hue_rotate(360.0),
        ColorInterpolation::SRgb,
    );
    assert_eq!(rot360, img);

    // Composing HueRotate(120°) * HueRotate(240°) must equal identity within float precision!
    let composed = ColorMatrix5x4::hue_rotate(240.0).multiply(&ColorMatrix5x4::hue_rotate(120.0));
    assert!(
        composed.is_identity(1e-4),
        "HueRotate(120)+HueRotate(240) should be identity, got {:?}",
        composed.m
    );
}

#[test]
fn test_09_color_matrix_svg_presets_and_duotone() {
    let img = RgbaImageBuf::from_solid(4, 4, [200, 100, 50, 220]).expect("solid");

    // Saturate(0.0) must match Grayscale(1.0) and produce R == G == B.
    let sat0 = apply_color_matrix(
        &img,
        &ColorMatrix5x4::saturate(0.0),
        ColorInterpolation::SRgb,
    );
    let gray = apply_color_matrix(
        &img,
        &ColorMatrix5x4::grayscale(1.0),
        ColorInterpolation::SRgb,
    );
    assert_eq!(sat0, gray);
    let gp = gray.pixel(0, 0).unwrap();
    assert_eq!(gp[0], gp[1]);
    assert_eq!(gp[1], gp[2]);
    assert_eq!(gp[3], 220);

    // LuminanceToAlpha: RGB = 0, A = round(0.2126*200 + 0.7152*100 + 0.0722*50) = 118.
    let l2a = apply_color_matrix(
        &img,
        &ColorMatrix5x4::luminance_to_alpha(),
        ColorInterpolation::SRgb,
    );
    let lp = l2a.pixel(0, 0).unwrap();
    assert_eq!([lp[0], lp[1], lp[2]], [0, 0, 0]);
    assert!(lp[3].abs_diff(118) <= 1);

    // Invert(1.0) twice returns the original color.
    let inv1 = apply_color_matrix(&img, &ColorMatrix5x4::invert(1.0), ColorInterpolation::SRgb);
    assert_eq!(inv1.pixel(0, 0).unwrap(), [55, 155, 205, 220]);
    let inv2 = apply_color_matrix(
        &inv1,
        &ColorMatrix5x4::invert(1.0),
        ColorInterpolation::SRgb,
    );
    assert_eq!(inv2, img);

    // Duotone maps black -> shadow and white -> highlight.
    let mut bw = RgbaImageBuf::new(2, 1).expect("alloc");
    bw.set_pixel(0, 0, [0, 0, 0, 255]);
    bw.set_pixel(1, 0, [255, 255, 255, 255]);
    let duo = apply_color_matrix(
        &bw,
        &ColorMatrix5x4::duotone([10, 20, 80], [250, 210, 120]),
        ColorInterpolation::SRgb,
    );
    assert_eq!(duo.pixel(0, 0).unwrap(), [10, 20, 80, 255]);
    assert_eq!(duo.pixel(1, 0).unwrap(), [250, 210, 120, 255]);

    // Sepia warms gray/colors and TemperatureTint shifts R vs B.
    let warm = apply_color_matrix(
        &RgbaImageBuf::from_solid(2, 2, [150, 150, 150, 255]).unwrap(),
        &ColorMatrix5x4::temperature_tint(0.6, 0.0),
        ColorInterpolation::SRgb,
    );
    let wp = warm.pixel(0, 0).unwrap();
    assert!(
        wp[0] > wp[2],
        "warm temperature must increase R over B: {wp:?}"
    );
}

#[test]
fn test_10_component_transfer_256_lut_all_modes() {
    // 256-pixel ramp covering every single byte value 0..=255.
    let mut ramp = RgbaImageBuf::new(256, 1).expect("alloc");
    for x in 0..256u32 {
        let v = x as u8;
        ramp.set_pixel(x, 0, [v, v, v, 255]);
    }

    let params = ComponentTransferParams {
        r: TransferFunction::Linear {
            slope: 0.5,
            intercept: 0.25,
        },
        g: TransferFunction::Gamma {
            amplitude: 1.0,
            exponent: 2.0,
            offset: 0.0,
        },
        b: TransferFunction::Table(vec![0.0, 0.8, 1.0]),
        a: TransferFunction::Discrete(vec![0.25, 0.75]),
    };

    let luts = params.compile_luts();
    assert_eq!(luts[0].table.len(), 256);

    let out = apply_component_transfer(&ramp, &params);
    for x in 0..256u32 {
        let c = x as f32 / 255.0;
        let px = out.pixel(x, 0).unwrap();
        let exp_r = clamp_u8_unit((0.5 * c + 0.25).clamp(0.0, 1.0));
        let exp_g = clamp_u8_unit((c * c).clamp(0.0, 1.0));
        let exp_b = clamp_u8_unit(params.b.eval(c));
        // Input alpha is 255 -> c=1.0 -> Discrete last entry 0.75.
        let exp_a = clamp_u8_unit(0.75);
        assert_eq!(px[0], exp_r, "linear R mismatch at x={x}");
        assert_eq!(px[1], exp_g, "gamma G mismatch at x={x}");
        assert_eq!(px[2], exp_b, "table B mismatch at x={x}");
        assert_eq!(px[3], exp_a, "discrete A mismatch at x={x}");
    }

    // Verify Identity transfer produces bit-exact output and LUT composition matches sequential.
    let id_out = apply_component_transfer(&ramp, &ComponentTransferParams::default());
    assert_eq!(id_out, ramp);

    let lut_inv = ChannelLut::invert();
    let double_inv = lut_inv.compose(&lut_inv);
    assert!(double_inv.is_identity());
}

#[test]
fn test_11_morphology_van_herk_dilate_erode_matches_brute_force() {
    let img = make_pattern_image(29, 23, 987_654_321).into_premultiplied();

    let radii = [
        (1, 1),
        (2, 2),
        (3, 1),
        (1, 4),
        (5, 3),
        (7, 5),
        (0, 3),
        (4, 0),
    ];
    for (rx, ry) in radii {
        for op in [MorphologyOperator::Dilate, MorphologyOperator::Erode] {
            let params = MorphologyParams::new(op, rx, ry);
            let fast = fe_morphology(&img, &params);
            let reference = morphology_brute_force(&img, &params);
            assert_eq!(
                fast, reference,
                "Van Herk {op:?} mismatch vs brute-force at rx={rx}, ry={ry}"
            );
        }
    }
}

#[test]
fn test_12_morphology_compound_open_close_gradient() {
    let mut img = RgbaImageBuf::from_solid(15, 15, [0, 0, 0, 255]).expect("solid");
    // Draw a 5x5 solid white block at [5..10, 5..10] plus an isolated 1px speckle at (1, 1).
    for y in 5..10 {
        for x in 5..10 {
            img.set_pixel(x, y, [255, 255, 255, 255]);
        }
    }
    img.set_pixel(1, 1, [255, 255, 255, 255]);

    // Opening with radius 1 eliminates the 1px bright speckle while preserving the 5x5 block!
    let opened = morphological_open(&img, 1, 1);
    assert_eq!(opened.pixel(1, 1).unwrap()[0], 0);
    assert_eq!(opened.pixel(7, 7).unwrap()[0], 255);

    // Punch a 1px dark hole inside the 5x5 block; closing with radius 1 must fill it!
    img.set_pixel(7, 7, [0, 0, 0, 255]);
    let closed = morphological_close(&img, 1, 1);
    assert_eq!(closed.pixel(7, 7).unwrap()[0], 255);

    // Morphological gradient must highlight the block boundary and stay dark in the interior.
    let grad = morphological_gradient(&opened, 1, 1);
    assert_eq!(grad.pixel(7, 7).unwrap()[0], 0);
    assert_eq!(grad.pixel(5, 5).unwrap()[0], 255);
}

#[test]
fn test_13_lighting_diffuse_and_specular_bump_map_highlight() {
    let dome = make_hemisphere_alpha(48, 48, 18.0);

    // Distant light from upper-left (azimuth=225°, elevation=45° -> L = (-0.5, -0.5, 0.707)).
    let diff = fe_diffuse_lighting(
        &dome,
        &DiffuseLightingParams {
            surface_scale: 12.0,
            diffuse_constant: 1.0,
            light_color: [255, 255, 255],
            light: LightSource::DistantLight {
                azimuth_deg: 225.0,
                elevation_deg: 45.0,
            },
            kernel_unit_length: None,
        },
    );
    // Side of dome facing upper-left light (16, 16) must be significantly brighter than opposite
    // shaded side (32, 32), and diffuse output alpha must be opaque 255.
    assert_eq!(diff.pixel(16, 16).unwrap()[3], 255);
    assert!(diff.pixel(16, 16).unwrap()[0] > diff.pixel(32, 32).unwrap()[0] + 60);

    // Specular highlight with overhead point light at (24, 24, 80) must peak at the dome apex (24, 24)
    // and fall off steeply on the flanks due to shininess exponent 32.
    let spec = fe_specular_lighting(
        &dome,
        &SpecularLightingParams {
            surface_scale: 12.0,
            specular_constant: 1.0,
            specular_exponent: 32.0,
            light_color: [255, 255, 255],
            light: LightSource::PointLight {
                x: 24.0,
                y: 24.0,
                z: 80.0,
            },
            kernel_unit_length: None,
        },
    );
    let apex = spec.pixel(24, 24).unwrap();
    let flank = spec.pixel(12, 24).unwrap();
    assert!(
        apex[0] >= 220 && apex[3] >= 220,
        "expected bright apex highlight: {apex:?}"
    );
    assert!(
        flank[0] < 40,
        "expected dark flank outside specular lobe: {flank:?}"
    );

    // SpotLight with tight 15° limiting cone aimed at center must illuminate center and cut off corners.
    let spot = fe_diffuse_lighting(
        &dome,
        &DiffuseLightingParams {
            surface_scale: 4.0,
            diffuse_constant: 1.0,
            light_color: [255, 255, 255],
            light: LightSource::SpotLight {
                x: 24.0,
                y: 24.0,
                z: 40.0,
                points_at_x: 24.0,
                points_at_y: 24.0,
                points_at_z: 0.0,
                specular_exponent: 2.0,
                limiting_cone_angle_deg: Some(15.0),
            },
            kernel_unit_length: None,
        },
    );
    assert!(spot.pixel(24, 24).unwrap()[0] > 180);
    assert_eq!(spot.pixel(0, 0).unwrap()[0], 0);
}

#[test]
fn test_14_fe_blend_separable_and_hsl_modes() {
    let a = RgbaImageBuf::from_solid(4, 4, [200, 100, 50, 255]).expect("a");
    let b = RgbaImageBuf::from_solid(4, 4, [128, 200, 100, 255]).expect("b");

    // Multiply: (200/255 * 128/255)*255 ≈ 100.
    let mult = fe_blend(&a, &b, FeBlendMode::Multiply).expect("mult");
    assert!(mult.pixel(0, 0).unwrap()[0].abs_diff(100) <= 2);

    // Difference with self must be black [0, 0, 0, 255].
    let diff = fe_blend(&a, &a, FeBlendMode::Difference).expect("diff");
    assert_eq!(diff.pixel(0, 0).unwrap(), [0, 0, 0, 255]);

    // Darken vs Lighten per channel.
    let dark = fe_blend(&a, &b, FeBlendMode::Darken).expect("darken");
    let light = fe_blend(&a, &b, FeBlendMode::Lighten).expect("lighten");
    assert_eq!(dark.pixel(0, 0).unwrap(), [128, 100, 50, 255]);
    assert_eq!(light.pixel(0, 0).unwrap(), [200, 200, 100, 255]);

    // Non-separable Luminosity preserves backdrop chroma while adopting source luminance, and
    // Color adopts source chroma while keeping backdrop luminance.
    let gray_src = RgbaImageBuf::from_solid(4, 4, [60, 60, 60, 255]).expect("gray");
    let lum_blend = fe_blend(&gray_src, &a, FeBlendMode::Luminosity).expect("luminosity");
    let col_blend = fe_blend(&gray_src, &a, FeBlendMode::Color).expect("color");
    let cp = col_blend.pixel(0, 0).unwrap();
    // Gray source has zero saturation, so Color mode must desaturate `a` to grayscale!
    assert!(cp[0].abs_diff(cp[1]) <= 1 && cp[1].abs_diff(cp[2]) <= 1);
    let lp = lum_blend.pixel(0, 0).unwrap();
    // Luminosity mode adopts lower luma (~60) while keeping R > G > B hue order.
    assert!(lp[0] > lp[1] && lp[1] > lp[2]);
}

#[test]
fn test_15_fe_composite_porter_duff_and_arithmetic() {
    let mut left = RgbaImageBuf::new(4, 4).expect("left");
    let mut right = RgbaImageBuf::new(4, 4).expect("right");
    for y in 0..4 {
        for x in 0..3 {
            left.set_pixel(x, y, [255, 0, 0, 255]);
        }
        for x in 1..4 {
            right.set_pixel(x, y, [0, 0, 255, 255]);
        }
    }

    // In: keeps only overlap x in 1..3 with `left` color.
    let comp_in = fe_composite(&left, &right, FeCompositeOp::In).expect("in");
    assert_eq!(comp_in.pixel(0, 0).unwrap(), [0, 0, 0, 0]);
    assert_eq!(comp_in.pixel(1, 0).unwrap(), [255, 0, 0, 255]);
    assert_eq!(comp_in.pixel(3, 0).unwrap(), [0, 0, 0, 0]);

    // Out: keeps only `left` outside `right` (x == 0).
    let comp_out = fe_composite(&left, &right, FeCompositeOp::Out).expect("out");
    assert_eq!(comp_out.pixel(0, 0).unwrap(), [255, 0, 0, 255]);
    assert_eq!(comp_out.pixel(1, 0).unwrap(), [0, 0, 0, 0]);

    // Xor: keeps x == 0 (red) and x == 3 (blue), clears overlap x in 1..3.
    let comp_xor = fe_composite(&left, &right, FeCompositeOp::Xor).expect("xor");
    assert_eq!(comp_xor.pixel(0, 0).unwrap(), [255, 0, 0, 255]);
    assert_eq!(comp_xor.pixel(1, 0).unwrap(), [0, 0, 0, 0]);
    assert_eq!(comp_xor.pixel(3, 0).unwrap(), [0, 0, 255, 255]);

    // Arithmetic: 0.5*in1 + 0.5*in2 on opaque overlap produces purple [128, 0, 128, 255].
    let arith = fe_composite(
        &left,
        &right,
        FeCompositeOp::Arithmetic {
            k1: 0.0,
            k2: 0.5,
            k3: 0.5,
            k4: 0.0,
        },
    )
    .expect("arithmetic");
    let ap = arith.pixel(1, 0).unwrap();
    assert!(ap[0].abs_diff(128) <= 1 && ap[1] == 0 && ap[2].abs_diff(128) <= 1 && ap[3] == 255);
}

#[test]
fn test_16_turbulence_determinism_and_seamless_tile_stitching() {
    let params = TurbulenceParams {
        base_frequency_x: 0.08,
        base_frequency_y: 0.08,
        num_octaves: 3,
        seed: 1337,
        stitch_tiles: StitchTiles::Stitch,
        kind: TurbulenceType::FractalNoise,
        tile_width: Some(32),
        tile_height: Some(32),
    };

    // Determinism: identical parameters produce bit-for-bit identical output.
    let t1 = fe_turbulence(32, 32, &params).expect("t1");
    let t2 = fe_turbulence(32, 32, &params).expect("t2");
    assert_eq!(t1, t2);

    // Different seed produces distinct noise.
    let mut params_diff = params;
    params_diff.seed = 42;
    let t_diff = fe_turbulence(32, 32, &params_diff).expect("t_diff");
    assert_ne!(t1, t_diff);

    // Seamless periodic tile stitching: evaluating a 64x64 grid with `tile_width = Some(32),
    // tile_height = Some(32)` MUST repeat the 32x32 tile with exact periodicity across seams!
    let t64 = fe_turbulence(64, 64, &params).expect("t64");
    for y in 0..32u32 {
        for x in 0..32u32 {
            let p00 = t64.pixel(x, y).unwrap();
            let p10 = t64.pixel(x + 32, y).unwrap();
            let p01 = t64.pixel(x, y + 32).unwrap();
            let p11 = t64.pixel(x + 32, y + 32).unwrap();
            for c in 0..4 {
                assert!(
                    p00[c].abs_diff(p10[c]) <= 1,
                    "horizontal stitch seam mismatch at ({x},{y}) ch {c}: {p00:?} vs {p10:?}"
                );
                assert!(
                    p00[c].abs_diff(p01[c]) <= 1,
                    "vertical stitch seam mismatch at ({x},{y}) ch {c}: {p00:?} vs {p01:?}"
                );
                assert!(
                    p00[c].abs_diff(p11[c]) <= 1,
                    "diagonal stitch seam mismatch at ({x},{y}) ch {c}: {p00:?} vs {p11:?}"
                );
            }
        }
    }

    // Turbulence mode must also produce non-constant deterministic output.
    let turb = fe_turbulence(
        16,
        16,
        &TurbulenceParams::turbulence(0.1, 4, 7).with_stitch(StitchTiles::NoStitch),
    )
    .expect("turb");
    assert_ne!(turb.pixel(0, 0), turb.pixel(7, 9));
}

#[test]
fn test_17_opensimplex_grain_textures_and_presets() {
    let gen_a = OpenSimplex2D::new(2026);
    let gen_b = OpenSimplex2D::new(2026);
    for i in 0..50 {
        let x = i as f64 * 0.37;
        let y = i as f64 * 0.53;
        let v1 = gen_a.noise_2d(x, y);
        let v2 = gen_b.noise_2d(x, y);
        assert!((v1 - v2).abs() < 1e-12);
        assert!((-1.0..=1.0).contains(&v1));
        let val = gen_a.value_noise_2d(x, y);
        assert!((0.0..=1.0).contains(&val));
    }

    for preset in [
        GrainPreset::FinePaper,
        GrainPreset::LaidPaper,
        GrainPreset::Parchment,
        GrainPreset::WatermarkGrain,
        GrainPreset::CanvasWeave,
        GrainPreset::BrushedMetal,
    ] {
        let tex = generate_grain_texture(24, 24, &GrainNoiseParams::from_preset(preset, 99))
            .expect("grain");
        assert_eq!(tex.width, 24);
        assert_eq!(tex.height, 24);
        // Texture should not be completely flat.
        let first = tex.pixel(0, 0).unwrap();
        let any_diff = (0..24)
            .flat_map(|y| (0..24).map(move |x| (x, y)))
            .any(|(x, y)| tex.pixel(x, y).unwrap() != first);
        assert!(any_diff, "grain preset {preset:?} produced flat texture");
    }

    let paper = RgbaImageBuf::from_solid(16, 16, [255, 255, 255, 255]).expect("white");
    let overlaid = apply_paper_grain_overlay(
        &paper,
        &GrainNoiseParams::from_preset(GrainPreset::Parchment, 5),
        0.7,
    )
    .expect("overlay");
    assert_eq!(overlaid.pixel(0, 0).unwrap()[3], 255);
}

#[test]
fn test_18_displacement_map_and_fe_tile() {
    // Source with a single white pixel at (10, 10) on black opaque background.
    let mut src = RgbaImageBuf::from_solid(20, 20, [0, 0, 0, 255]).expect("src");
    src.set_pixel(10, 10, [255, 255, 255, 255]);

    // Constant map with R = 255 (1.0 -> +0.5*scale = +4px) and G = 128 (~0.5 -> ~0px).
    // Pixel (6, 10) samples (6 + 4, 10) = (10, 10) -> white!
    let map = RgbaImageBuf::from_solid(20, 20, [255, 128, 128, 255]).expect("map");
    let disp = fe_displacement_map(
        &src,
        &map,
        &DisplacementMapParams {
            scale: 8.0,
            x_channel: ChannelSelector::R,
            y_channel: ChannelSelector::G,
            edge_mode: EdgeMode::Duplicate,
            interpolate_bilinear: true,
        },
    )
    .expect("disp");
    assert!(
        disp.pixel(6, 10).unwrap()[0] >= 245,
        "expected displaced bright pixel at (6, 10), got {:?}",
        disp.pixel(6, 10)
    );
    assert_eq!(disp.pixel(10, 10).unwrap()[0], 0);

    // feTile repeats a 4x4 sub-tile into a 12x8 canvas cleanly.
    let mut tile_src = RgbaImageBuf::new(4, 4).expect("tile src");
    tile_src.set_pixel(1, 2, [42, 84, 168, 255]);
    let tiled = fe_tile(&tile_src, 12, 8, &TileParams::full(4, 4)).expect("tiled");
    assert_eq!(tiled.pixel(1, 2), Some([42, 84, 168, 255]));
    assert_eq!(tiled.pixel(5, 2), Some([42, 84, 168, 255]));
    assert_eq!(tiled.pixel(9, 6), Some([42, 84, 168, 255]));

    // MirrorXY flips odd tile indices.
    let mirrored = fe_tile(
        &tile_src,
        8,
        8,
        &TileParams::full(4, 4).with_mode(TileMode::MirrorXY),
    )
    .expect("mirrored");
    assert_eq!(mirrored.pixel(1, 2), Some([42, 84, 168, 255]));
    assert_eq!(mirrored.pixel(4 + (3 - 1), 2), Some([42, 84, 168, 255]));
    assert_eq!(mirrored.pixel(1, 4 + (3 - 2)), Some([42, 84, 168, 255]));
}

#[test]
fn test_19_filter_graph_dag_topological_eval_and_buffer_pooling() {
    let disk = make_centered_disk(32, 32, 8.0, [40, 140, 220, 255]);

    // Multi-stage SVG DAG:
    //   n0 (blur):   GaussianBlur(SourceAlpha, sigma=2)
    //   n1 (offset): Offset(n0, dx=3, dy=3)
    //   n2 (spec):   SpecularLighting(n0)
    //   n3 (masked): Composite(n2, SourceAlpha, In)
    //   n4 (lit):    Composite(SourceGraphic, n3, Arithmetic(0, 1, 1, 0))
    //   n5 (merged): Merge([n1, n4])
    //   n6 (final):  ColorMatrix(n5, Saturate(1.2))
    let mut graph = FilterGraph::new();
    let n0 = graph.add_named_node(
        "blur",
        FilterPrimitive::GaussianBlur {
            input: FilterInput::SourceAlpha,
            params: GaussianBlurParams::uniform(2.0),
        },
    );
    let n1 = graph.add_named_node(
        "shadow",
        FilterPrimitive::Offset {
            input: FilterInput::from_id(n0),
            dx: 3,
            dy: 3,
            edge_mode: EdgeMode::None,
        },
    );
    let n2 = graph.add_named_node(
        "spec",
        FilterPrimitive::SpecularLighting {
            input: FilterInput::from_id(n0),
            params: Box::new(SpecularLightingParams {
                surface_scale: 6.0,
                specular_constant: 0.8,
                specular_exponent: 20.0,
                light_color: [255, 255, 255],
                light: LightSource::DistantLight {
                    azimuth_deg: 225.0,
                    elevation_deg: 45.0,
                },
                kernel_unit_length: None,
            }),
        },
    );
    let n3 = graph.add_named_node(
        "specMasked",
        FilterPrimitive::Composite {
            input: FilterInput::from_id(n2),
            input2: FilterInput::SourceAlpha,
            op: FeCompositeOp::In,
        },
    );
    let n4 = graph.add_named_node(
        "lit",
        FilterPrimitive::Composite {
            input: FilterInput::SourceGraphic,
            input2: FilterInput::from_id(n3),
            op: FeCompositeOp::Arithmetic {
                k1: 0.0,
                k2: 1.0,
                k3: 1.0,
                k4: 0.0,
            },
        },
    );
    let n5 = graph.add_named_node(
        "merged",
        FilterPrimitive::Merge {
            inputs: vec![FilterInput::from_id(n1), FilterInput::from_id(n4)],
        },
    );
    let n6 = graph.add_named_node(
        "final",
        FilterPrimitive::ColorMatrix {
            input: FilterInput::from_id(n5),
            matrix: ColorMatrix5x4::saturate(1.2),
        },
    );

    assert_eq!(graph.resolve_name("final"), Some(n6));

    let mut executor = FilterGraphExecutor::new();
    let (out, report) = executor
        .execute_with_context(&graph, &FilterContext::new(disk.clone()))
        .expect("dag execute");

    assert_eq!(report.execution_order.len(), 7);
    assert_eq!(report.output_node, n6.0);
    // Buffer pool must have recycled released upstream intermediate buffers during the 7-stage DAG!
    assert!(
        report.pool_stats.reuses > 0,
        "expected intermediate buffer pool reuse in 7-node DAG, got {:?}",
        report.pool_stats
    );
    assert_eq!(out.width, 32);
    assert_eq!(out.height, 32);
    // Center disk pixel must remain opaque and colored; offset shadow pixel must have alpha > 0.
    assert_eq!(out.pixel(16, 16).unwrap()[3], 255);
    assert!(out.pixel(25, 25).unwrap()[3] > 0);

    // Cycle detection test: create a 2-node cycle and verify `CycleDetected`.
    let mut cyclic = FilterGraph::new();
    let a = cyclic.add_node(FilterPrimitive::Offset {
        input: FilterInput::Node(1),
        dx: 1,
        dy: 0,
        edge_mode: EdgeMode::None,
    });
    let _b = cyclic.add_node(FilterPrimitive::Offset {
        input: FilterInput::from_id(a),
        dx: 0,
        dy: 1,
        edge_mode: EdgeMode::None,
    });
    assert!(matches!(
        cyclic.topological_order(),
        Err(FilterError::CycleDetected(_))
    ));
}

#[test]
fn test_20_filter_graph_presets_subregion_and_histogram_auto_levels() {
    let disk = make_centered_disk(32, 32, 8.0, [110, 130, 150, 255]);
    let mut exec = FilterGraphExecutor::new();

    // Built-in preset graphs must execute cleanly.
    let bevel = exec
        .execute(&FilterGraph::bevel_emboss(2.0, 5.0, 20.0), &disk)
        .expect("bevel");
    assert_eq!(bevel.pixel(16, 16).unwrap()[3], 255);

    let frost = exec
        .execute(&FilterGraph::frosted_glass(7, 0.08, 4.0, 1.0), &disk)
        .expect("frost");
    assert_eq!(frost.width, 32);

    let paper = exec
        .execute(
            &FilterGraph::paper_watermark_texture(GrainPreset::FinePaper, 12, 0.3),
            &disk,
        )
        .expect("paper");
    assert_eq!(paper.height, 32);

    // Subregion clipping must zero all pixels outside the specified FilterRegion.
    let mut clipped_graph = FilterGraph::new();
    let n = clipped_graph.add_node_full(
        Some("clipped".to_string()),
        FilterPrimitive::Flood {
            color: [255, 128, 64, 255],
            opacity: 1.0,
        },
        Some(FilterRegion::new(4, 4, 8, 8)),
        ColorInterpolation::SRgb,
    );
    assert_eq!(n, FilterNodeId(0));
    let clipped = exec.execute(&clipped_graph, &disk).expect("clipped");
    assert_eq!(clipped.pixel(6, 6), Some([255, 128, 64, 255]));
    assert_eq!(clipped.pixel(0, 0), Some([0, 0, 0, 0]));
    assert_eq!(clipped.pixel(12, 12), Some([0, 0, 0, 0]));

    // Histogram + auto-levels must expand a narrow [100..150] range to full [0..255].
    let mut low_contrast = RgbaImageBuf::new(16, 1).expect("alloc");
    for x in 0..16u32 {
        let v = (100 + x * 3) as u8;
        low_contrast.set_pixel(x, 0, [v, v, v, 255]);
    }
    let hist = compute_histogram(&low_contrast);
    assert_eq!(hist.pixel_count, 16);
    let auto_params = auto_levels_transfer(&hist, 0.0);
    let stretched = apply_component_transfer(&low_contrast, &auto_params);
    assert!(stretched.pixel(0, 0).unwrap()[0] <= 5);
    assert!(stretched.pixel(15, 0).unwrap()[0] >= 250);
}

//! Comprehensive verification suite (20 tests) for `renderer::raster_2d::compositor_pro`.
//!
//! Covers Linear16 banding reduction, sRGB ↔ Linear16 LUT bijections, Q16 integer fixed-point
//! arithmetic, all 13 Porter-Duff operators, all 16 W3C blend modes (12 separable + 4 HSL),
//! `MaskMode::Alpha` / `Luminance` soft masks, TPDF & 64×64 Blue-Noise zero-mean dithering,
//! serpentine Floyd-Steinberg / Atkinson / Stucki / JJN error diffusion, Wu & Median-Cut
//! perceptual CIE Lab 256-color quantization, Homography3x3 + exact Jacobian + EWA perspective
//! anti-aliasing, tight-bounds isolated/knockout/backdrop-filter layers, and end-to-end interop.

use super::*;
use crate::paint::{PaintBrush, PaintColor};
use crate::renderer::raster_2d::SoftwareRasterizer;
use crate::renderer::raster_2d::filters_pro::AlphaMode;
use crate::renderer::raster_2d::spans::ScissorRect;
use crate::units::RectPx;

/// Exact floating-point W3C separable blend channel reference (`cb, cs in [0.0, 1.0]`).
fn ref_w3c_separable(cb: f64, cs: f64, mode: BlendMode16) -> f64 {
    match mode {
        BlendMode16::Normal => cs,
        BlendMode16::Multiply => cb * cs,
        BlendMode16::Screen => cb + cs - cb * cs,
        BlendMode16::Overlay => {
            if cb <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode16::Darken => cb.min(cs),
        BlendMode16::Lighten => cb.max(cs),
        BlendMode16::ColorDodge => {
            if cb <= 0.0 {
                0.0
            } else if cs >= 1.0 {
                1.0
            } else {
                (cb / (1.0 - cs)).min(1.0)
            }
        }
        BlendMode16::ColorBurn => {
            if cb >= 1.0 {
                1.0
            } else if cs <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - cb) / cs).min(1.0)
            }
        }
        BlendMode16::HardLight => {
            if cs <= 0.5 {
                2.0 * cb * cs
            } else {
                1.0 - 2.0 * (1.0 - cb) * (1.0 - cs)
            }
        }
        BlendMode16::SoftLight => {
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
        BlendMode16::Difference => (cb - cs).abs(),
        BlendMode16::Exclusion => cb + cs - 2.0 * cb * cs,
        _ => cs,
    }
}

fn ref_lum(c: [f64; 3]) -> f64 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn ref_sat(c: [f64; 3]) -> f64 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn ref_clip_color(mut c: [f64; 3]) -> [f64; 3] {
    let l = ref_lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    if n < 0.0 {
        for ch in &mut c {
            *ch = l + ((*ch - l) * l) / (l - n);
        }
    }
    if x > 1.0 {
        for ch in &mut c {
            *ch = l + ((*ch - l) * (1.0 - l)) / (x - l);
        }
    }
    c
}

fn ref_set_lum(c: [f64; 3], l: f64) -> [f64; 3] {
    let d = l - ref_lum(c);
    ref_clip_color([c[0] + d, c[1] + d, c[2] + d])
}

fn ref_set_sat(c: [f64; 3], s: f64) -> [f64; 3] {
    let mut idx = [0usize, 1, 2];
    idx.sort_by(|&a, &b| c[a].total_cmp(&c[b]));
    let mut out = [0.0_f64; 3];
    if c[idx[2]] > c[idx[0]] {
        out[idx[1]] = ((c[idx[1]] - c[idx[0]]) * s) / (c[idx[2]] - c[idx[0]]);
        out[idx[2]] = s;
    }
    out
}

#[test]
fn test_01_linear16_vs_8bit_gradient_banding_reduction() {
    let mut surf = LinearSurface16::new(256, 16).expect("valid surface");
    // Dark subtle gradient: linear 0.002 -> 0.04 (~sRGB 7..57, only ~51 8-bit levels).
    let start = Rgba16Premul::opaque(131, 131, 131);
    let end = Rgba16Premul::opaque(2_621, 2_621, 2_621);
    surf.fill_linear_gradient(
        surf.full_bounds(),
        0.0,
        0.0,
        256.0,
        0.0,
        start,
        end,
        CompositeMode16::default(),
    );

    let stats = surf.compute_stats();
    assert!(
        stats.unique_luma_levels >= 200,
        "Linear16 should preserve >= 200 distinct levels on dark gradient, got {}",
        stats.unique_luma_levels
    );

    // Compare un-dithered sRGB8 distinct levels vs Linear16.
    let undithered = surf.to_srgb_straight_u8();
    let mut seen_8 = [false; 256];
    for px in undithered.as_chunks::<4>().0 {
        seen_8[usize::from(px[0])] = true;
    }
    let unique_8 = seen_8.iter().filter(|&&b| b).count();
    assert!(
        unique_8 <= 60,
        "8-bit un-dithered dark gradient is heavily banded ({unique_8} levels)"
    );
    assert!(stats.unique_luma_levels > unique_8 * 3);

    // Verify Blue-Noise dithering preserves exact global mean while smoothing step transitions.
    let bn_dithered = dither_surface_to_rgba8_straight(&surf, &DitherConfig::blue_noise());
    let mean_undith: f64 = undithered
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| f64::from(p[0]))
        .sum::<f64>()
        / (256.0 * 16.0);
    let mean_bn: f64 = bn_dithered
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| f64::from(p[0]))
        .sum::<f64>()
        / (256.0 * 16.0);
    assert!(
        (mean_bn - mean_undith).abs() < 0.5,
        "Blue-noise dither mean drift too large: bn={mean_bn:.3}, undith={mean_undith:.3}"
    );
}

#[test]
fn test_02_srgb_linear16_lut_roundtrip_and_precision() {
    // Every 8-bit sRGB code must round-trip cleanly through Linear16 and stay strictly monotonic.
    let mut prev = 0u16;
    for s in 0..=255u8 {
        let lin = srgb_u8_to_linear16(s);
        let back = linear16_to_srgb_u8(lin);
        assert_eq!(back, s, "roundtrip failed for sRGB={s} (lin={lin})");
        if s > 0 {
            assert!(
                lin > prev,
                "sRGB->Linear16 must be strictly increasing at s={s}: {lin} <= {prev}"
            );
        }
        prev = lin;
    }
    assert_eq!(srgb_u8_to_linear16(0), 0);
    assert_eq!(srgb_u8_to_linear16(255), u16::MAX);
    assert_eq!(linear16_to_srgb16_fast(0), 0);
    assert_eq!(linear16_to_srgb16_fast(u16::MAX), u16::MAX);

    // Verify 4096-entry interpolated LUT matches exact IEC 61966-2-1 within 2/65535.
    for v in (0..=u16::MAX).step_by(257) {
        let approx = linear16_to_srgb16_fast(v);
        let x = f64::from(v) / 65_535.0;
        let exact_s = if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        let exact_u16 = (exact_s * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
        assert!(
            approx.abs_diff(exact_u16) <= 2,
            "4096-LUT error > 2 at v={v}: approx={approx}, exact={exact_u16}"
        );
    }
}

#[test]
fn test_03_q16_div65535_exactness_and_premul_invariants() {
    let samples = [
        0u16, 1, 2, 127, 128, 255, 256, 1_024, 16_383, 16_384, 32_767, 32_768, 49_151, 65_280,
        65_534, 65_535,
    ];
    for &a in &samples {
        for &b in &samples {
            let prod = u32::from(a) * u32::from(b);
            let expected = ((u64::from(prod) + 32_767) / 65_535) as u16;
            assert_eq!(div65535(prod), expected, "div65535 mismatch for {a} * {b}");
        }
    }

    // Verify exact integer Q16 square root.
    for v in (0..=u16::MAX).step_by(513) {
        let got = isqrt_q16(v);
        let exact = (f64::from(v) * 65_535.0).sqrt().round() as u16;
        assert!(
            got.abs_diff(exact) <= 1,
            "isqrt_q16 mismatch at {v}: got={got}, exact={exact}"
        );
    }

    // Verify premultiply -> unpremultiply invariant.
    let straight = Rgba16Straight::new(40_000, 20_000, 60_000, 32_768);
    let premul = premultiply_u16(straight);
    assert!(premul.is_valid_premul());
    let back = unpremultiply_u16(premul);
    assert!(back.r.abs_diff(straight.r) <= 2);
    assert!(back.g.abs_diff(straight.g) <= 2);
    assert!(back.b.abs_diff(straight.b) <= 2);
    assert_eq!(back.a, straight.a);
}

#[test]
fn test_04_all_13_porter_duff_16bit_identities() {
    let src = premultiply_u16(Rgba16Straight::new(50_000, 10_000, 20_000, 39_321)); // ~60% alpha
    let dst = premultiply_u16(Rgba16Straight::new(10_000, 45_000, 55_000, 26_214)); // ~40% alpha

    assert_eq!(PorterDuffOp16::ALL.len(), 13);
    for op in PorterDuffOp16::ALL {
        let out = apply_porter_duff_16(src, dst, op);
        assert!(
            out.is_valid_premul(),
            "Porter-Duff {op:?} violated premul invariant: {out:?}"
        );
    }

    assert_eq!(
        apply_porter_duff_16(src, dst, PorterDuffOp16::Clear),
        Rgba16Premul::TRANSPARENT
    );
    assert_eq!(apply_porter_duff_16(src, dst, PorterDuffOp16::Src), src);
    assert_eq!(apply_porter_duff_16(src, dst, PorterDuffOp16::Dst), dst);

    let src_over = apply_porter_duff_16(src, dst, PorterDuffOp16::SrcOver);
    let dst_over = apply_porter_duff_16(src, dst, PorterDuffOp16::DstOver);
    assert_eq!(
        dst_over,
        apply_porter_duff_16(dst, src, PorterDuffOp16::SrcOver)
    );
    let expected_over_a = src.a + mul_norm_u16(dst.a, inv_u16(src.a));
    assert_eq!(src_over.a, expected_over_a);
    assert_eq!(dst_over.a, expected_over_a);

    let src_in = apply_porter_duff_16(src, dst, PorterDuffOp16::SrcIn);
    let dst_in = apply_porter_duff_16(src, dst, PorterDuffOp16::DstIn);
    assert_eq!(src_in.a, mul_norm_u16(src.a, dst.a));
    assert_eq!(dst_in.a, mul_norm_u16(src.a, dst.a));

    let src_out = apply_porter_duff_16(src, dst, PorterDuffOp16::SrcOut);
    let dst_out = apply_porter_duff_16(src, dst, PorterDuffOp16::DstOut);
    assert_eq!(src_out.a, mul_norm_u16(src.a, inv_u16(dst.a)));
    assert_eq!(dst_out.a, mul_norm_u16(dst.a, inv_u16(src.a)));

    let src_atop = apply_porter_duff_16(src, dst, PorterDuffOp16::SrcAtop);
    let dst_atop = apply_porter_duff_16(src, dst, PorterDuffOp16::DstAtop);
    assert!(src_atop.a.abs_diff(dst.a) <= 1);
    assert!(dst_atop.a.abs_diff(src.a) <= 1);

    let xor_sd = apply_porter_duff_16(src, dst, PorterDuffOp16::Xor);
    let xor_ds = apply_porter_duff_16(dst, src, PorterDuffOp16::Xor);
    assert_eq!(xor_sd, xor_ds);

    let plus_sd = apply_porter_duff_16(src, dst, PorterDuffOp16::Plus);
    let plus_ds = apply_porter_duff_16(dst, src, PorterDuffOp16::Plus);
    assert_eq!(plus_sd, plus_ds);
    assert_eq!(plus_sd.a, src.a.saturating_add(dst.a));
}

#[test]
fn test_05_all_12_separable_w3c_blend_modes_16bit() {
    assert_eq!(BlendMode16::SEPARABLE.len(), 12);
    let vals = [0u16, 8_192, 16_384, 32_768, 49_152, 65_535];

    for mode in BlendMode16::SEPARABLE {
        for &cb in &vals {
            for &cs in &vals {
                let got = blend_channel_separable_q16(cb, cs, mode);
                let ref_f =
                    ref_w3c_separable(f64::from(cb) / 65_535.0, f64::from(cs) / 65_535.0, mode);
                let expected = (ref_f * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
                assert!(
                    got.abs_diff(expected) <= 3,
                    "Separable {mode:?} mismatch for cb={cb}, cs={cs}: got={got}, expected={expected}"
                );
            }
        }
    }

    // Verify algebraic identities on translucent pixels.
    let s = premultiply_u16(Rgba16Straight::new(45_000, 18_000, 52_000, 42_000));
    let d = premultiply_u16(Rgba16Straight::new(22_000, 50_000, 14_000, 35_000));
    for mode in BlendMode16::SEPARABLE {
        let out = apply_blend_mode_16(s, d, mode);
        assert!(out.is_valid_premul());
    }
    assert_eq!(
        blend_channel_separable_q16(20_000, 45_000, BlendMode16::Overlay),
        blend_channel_separable_q16(45_000, 20_000, BlendMode16::HardLight)
    );
    assert_eq!(
        blend_channel_separable_q16(33_333, 33_333, BlendMode16::Difference),
        0
    );
}

#[test]
fn test_06_all_4_nonseparable_hsl_blend_modes_16bit() {
    assert_eq!(BlendMode16::NON_SEPARABLE.len(), 4);
    assert_eq!(BlendMode16::ALL.len(), 16);

    let cb = [15_000u16, 42_000, 28_000];
    let cs = [54_000u16, 18_000, 36_000];
    let cb_f = [
        f64::from(cb[0]) / 65_535.0,
        f64::from(cb[1]) / 65_535.0,
        f64::from(cb[2]) / 65_535.0,
    ];
    let cs_f = [
        f64::from(cs[0]) / 65_535.0,
        f64::from(cs[1]) / 65_535.0,
        f64::from(cs[2]) / 65_535.0,
    ];

    for mode in BlendMode16::NON_SEPARABLE {
        let got = blend_nonseparable_q16(cb, cs, mode);
        let expected_f = match mode {
            BlendMode16::Hue => ref_set_lum(ref_set_sat(cs_f, ref_sat(cb_f)), ref_lum(cb_f)),
            BlendMode16::Saturation => ref_set_lum(ref_set_sat(cb_f, ref_sat(cs_f)), ref_lum(cb_f)),
            BlendMode16::Color => ref_set_lum(cs_f, ref_lum(cb_f)),
            BlendMode16::Luminosity => ref_set_lum(cb_f, ref_lum(cs_f)),
            _ => unreachable!(),
        };
        for c in 0..3 {
            let exp = (expected_f[c] * 65_535.0 + 0.5).clamp(0.0, 65_535.0) as u16;
            assert!(
                got[c].abs_diff(exp) <= 4,
                "HSL {mode:?} ch {c} mismatch: got={}, expected={exp}",
                got[c]
            );
        }
    }

    // Luminosity(D, S) preserves Lum(S); Color(D, S) preserves Lum(D).
    let lum_blend = blend_nonseparable_q16(cb, cs, BlendMode16::Luminosity);
    let col_blend = blend_nonseparable_q16(cb, cs, BlendMode16::Color);
    let lum_of = |rgb: [u16; 3]| -> f64 {
        ref_lum([
            f64::from(rgb[0]) / 65_535.0,
            f64::from(rgb[1]) / 65_535.0,
            f64::from(rgb[2]) / 65_535.0,
        ])
    };
    assert!((lum_of(lum_blend) - lum_of(cs)).abs() < 1e-3);
    assert!((lum_of(col_blend) - lum_of(cb)).abs() < 1e-3);
}

#[test]
fn test_07_soft_mask_alpha_and_luminance_modes() {
    let mut mask_surf = LinearSurface16::new(4, 1).expect("valid");
    mask_surf.set_pixel(0, 0, Rgba16Premul::opaque(0, u16::MAX, 0)); // pure green
    mask_surf.set_pixel(1, 0, Rgba16Premul::opaque(u16::MAX, 0, 0)); // pure red
    mask_surf.set_pixel(2, 0, Rgba16Premul::opaque(0, 0, u16::MAX)); // pure blue
    mask_surf.set_pixel(3, 0, Rgba16Premul::new(32_768, 32_768, 32_768, 32_768)); // 50% white

    let alpha_mask = SoftMask16::from_surface(&mask_surf, MaskMode::Alpha);
    assert_eq!(alpha_mask.sample(0, 0), u16::MAX);
    assert_eq!(alpha_mask.sample(1, 0), u16::MAX);
    assert_eq!(alpha_mask.sample(2, 0), u16::MAX);
    assert_eq!(alpha_mask.sample(3, 0), 32_768);

    let luma_mask = SoftMask16::from_surface(&mask_surf, MaskMode::Luminance);
    // Rec. 709: G ≈ 0.7152 (46871), R ≈ 0.2126 (13933), B ≈ 0.0722 (4732), 50% white ≈ 32768.
    assert!(luma_mask.sample(0, 0).abs_diff(46_871) <= 2);
    assert!(luma_mask.sample(1, 0).abs_diff(13_933) <= 2);
    assert!(luma_mask.sample(2, 0).abs_diff(4_732) <= 2);
    assert!(luma_mask.sample(3, 0).abs_diff(32_768) <= 2);

    let mut target = LinearSurface16::from_solid(4, 1, Rgba16Premul::WHITE).expect("valid");
    apply_soft_mask_in_place(&mut target, &luma_mask, 0, 0);
    assert!(target.pixel(0, 0).unwrap().a > target.pixel(1, 0).unwrap().a);
    assert!(target.pixel(1, 0).unwrap().a > target.pixel(2, 0).unwrap().a);
}

#[test]
fn test_08_tpdf_dither_zero_mean_energy_preservation() {
    // Construct a 128×128 uniform surface at continuous sRGB ~ 100.35.
    let target_srgb = 100.35_f32;
    let lin = srgb_f32_to_linear16(target_srgb / 255.0);
    let exact_cont = f32::from(linear16_to_srgb16_fast(lin)) * (255.0 / 65_535.0);
    let surf =
        LinearSurface16::from_solid(128, 128, Rgba16Premul::opaque(lin, lin, lin)).expect("valid");

    let undith = surf.to_srgb_straight_u8();
    assert!(undith.as_chunks::<4>().0.iter().all(|p| p[0] == 100));

    let tpdf = dither_surface_to_rgba8_straight(&surf, &DitherConfig::tpdf(0x1234_5678));
    let mean: f64 = tpdf
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| f64::from(p[0]))
        .sum::<f64>()
        / 16_384.0;
    assert!(
        (mean - f64::from(exact_cont)).abs() < 0.05,
        "TPDF dither failed zero-mean preservation: mean={mean:.4}, target={exact_cont:.4}"
    );

    // Pure black & white must remain 100% speck-free under TPDF dithering.
    let black = LinearSurface16::from_solid(16, 16, Rgba16Premul::BLACK).expect("valid");
    let white = LinearSurface16::from_solid(16, 16, Rgba16Premul::WHITE).expect("valid");
    assert!(
        dither_surface_to_rgba8_straight(&black, &DitherConfig::tpdf(7))
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&p| p == [0, 0, 0, 255])
    );
    assert!(
        dither_surface_to_rgba8_straight(&white, &DitherConfig::tpdf(7))
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&p| p == [255, 255, 255, 255])
    );
}

#[test]
fn test_09_blue_noise_64x64_bijection_and_zero_mean() {
    let bn = global_blue_noise_64();
    assert!(
        bn.is_valid_permutation(),
        "64x64 blue-noise mask must be an exact permutation of 0..4096"
    );
    assert!(
        (bn.mean() - 0.5).abs() < 1e-9,
        "Blue-noise mean must be exactly 0.5, got {}",
        bn.mean()
    );
    let lp_var = bn.low_pass_variance();
    assert!(
        lp_var < 0.0015,
        "Blue-noise 4x4 low-pass variance ({lp_var:.6}) should be far below white noise (~0.0052)"
    );

    // Dithering a 128×128 uniform fractional field must preserve energy almost exactly.
    let lin = srgb_f32_to_linear16(100.35 / 255.0);
    let exact_cont = f32::from(linear16_to_srgb16_fast(lin)) * (255.0 / 65_535.0);
    let surf =
        LinearSurface16::from_solid(128, 128, Rgba16Premul::opaque(lin, lin, lin)).expect("valid");
    let out = dither_surface_to_rgba8_straight(&surf, &DitherConfig::blue_noise());
    let mean: f64 = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| f64::from(p[0]))
        .sum::<f64>()
        / 16_384.0;
    assert!(
        (mean - f64::from(exact_cont)).abs() < 0.02,
        "Blue-noise dither mean drift: got={mean:.4}, expected={exact_cont:.4}"
    );
}

#[test]
fn test_10_error_diffusion_floyd_steinberg_atkinson_stucki() {
    let lin = srgb_f32_to_linear16(127.4 / 255.0);
    let exact_cont = f32::from(linear16_to_srgb16_fast(lin)) * (255.0 / 65_535.0);
    let surf =
        LinearSurface16::from_solid(64, 64, Rgba16Premul::opaque(lin, lin, lin)).expect("valid");

    for (method, tol) in [
        (DitherMethod::FloydSteinberg, 0.08),
        (DitherMethod::Stucki, 0.08),
        (DitherMethod::JarvisJudiceNinke, 0.08),
        (DitherMethod::Atkinson, 0.45),
    ] {
        let cfg = DitherConfig {
            method,
            serpentine: true,
            ..DitherConfig::default()
        };
        let a = dither_surface_to_rgba8_straight(&surf, &cfg);
        let b = dither_surface_to_rgba8_straight(&surf, &cfg);
        assert_eq!(a, b, "Error diffusion {method:?} must be deterministic");

        let mean: f64 = a
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| f64::from(p[0]))
            .sum::<f64>()
            / 4_096.0;
        assert!(
            (mean - f64::from(exact_cont)).abs() < tol,
            "{method:?} energy drift: mean={mean:.4}, target={exact_cont:.4}"
        );
    }
}

#[test]
fn test_11_wu_and_median_cut_256_color_quantization_perceptual_lab() {
    // Verify Lab roundtrip and CIEDE2000 symmetry/identity.
    let c1 = srgb_u8_to_lab([220, 40, 60]);
    let c2 = srgb_u8_to_lab([40, 180, 210]);
    assert!(delta_e2000(c1, c1) < 1e-5);
    assert!((delta_e2000(c1, c2) - delta_e2000(c2, c1)).abs() < 1e-5);
    assert!(delta_e2000(c1, c2) > 20.0);
    let back = lab_to_srgb_u8(c1);
    assert!(back[0].abs_diff(220) <= 1 && back[1].abs_diff(40) <= 1 && back[2].abs_diff(60) <= 1);

    // Build a multi-hue 64×64 test image with a transparent corner.
    let mut surf = LinearSurface16::new(64, 64).expect("valid");
    for y in 0..64u32 {
        for x in 0..64u32 {
            if x < 8 && y < 8 {
                surf.set_pixel(x, y, Rgba16Premul::TRANSPARENT);
            } else {
                let r = (x * 4).min(255) as u8;
                let g = (y * 4).min(255) as u8;
                let b = ((x + y) * 2).min(255) as u8;
                surf.set_pixel(x, y, Rgba16Premul::from_srgb_straight_u8([r, g, b, 255]));
            }
        }
    }

    for method in [QuantizeMethod::Wu, QuantizeMethod::MedianCut] {
        let cfg = QuantizationConfig {
            max_colors: 256,
            method,
            dither: DitherConfig::none(),
            preserve_transparency: true,
            alpha_threshold: 128,
        };
        let (indexed, report) = quantize_surface_to_indexed(&surf, &cfg).expect("quantize");
        assert!(report.palette_size <= 256);
        assert!(indexed.palette.transparent_index.is_some());
        assert_eq!(
            indexed.indices[0],
            indexed.palette.transparent_index.unwrap(),
            "Transparent corner must map to transparent palette entry"
        );
        assert!(
            report.mean_delta_e76 < 4.5,
            "{method:?} 256-color mean ΔE76 too high: {:.2}",
            report.mean_delta_e76
        );
        assert!(
            report.psnr_db > 32.0,
            "{method:?} 256-color PSNR too low: {:.2} dB",
            report.psnr_db
        );
    }
}

#[test]
fn test_12_homography_quad_solve_and_exact_jacobian() {
    let dst_quad = [(12.0, 8.0), (118.0, 18.0), (140.0, 92.0), (4.0, 84.0)];
    let h = Homography3x3::from_rect_to_quad(100.0, 80.0, dst_quad).expect("valid quad");
    let src_corners = [(0.0, 0.0), (100.0, 0.0), (100.0, 80.0), (0.0, 80.0)];

    for (src_pt, exp_pt) in src_corners.iter().zip(dst_quad.iter()) {
        let (px, py) = h.project_point(src_pt.0, src_pt.1).expect("finite");
        assert!((px - exp_pt.0).abs() < 1e-9);
        assert!((py - exp_pt.1).abs() < 1e-9);
    }

    // Verify matrix inverse accuracy.
    let inv = h.invert().expect("invertible");
    let prod = h.mul(&inv);
    for (r, row) in prod.m.iter().enumerate() {
        for (c, &val) in row.iter().enumerate() {
            let exp = if r == c { 1.0 } else { 0.0 };
            assert!((val - exp).abs() < 1e-9);
        }
    }

    // Verify analytical Jacobian matches central finite differences.
    let eps = 1e-6;
    for &(x, y) in &[(30.5, 40.5), (75.25, 22.75), (90.0, 70.0)] {
        let s = inv.project_point_with_jacobian(x, y).expect("valid");
        let (up_x, vp_x) = inv.project_point(x + eps, y).unwrap();
        let (um_x, vm_x) = inv.project_point(x - eps, y).unwrap();
        let (up_y, vp_y) = inv.project_point(x, y + eps).unwrap();
        let (um_y, vm_y) = inv.project_point(x, y - eps).unwrap();

        assert!((s.du_dx - (up_x - um_x) / (2.0 * eps)).abs() < 1e-6);
        assert!((s.dv_dx - (vp_x - vm_x) / (2.0 * eps)).abs() < 1e-6);
        assert!((s.du_dy - (up_y - um_y) / (2.0 * eps)).abs() < 1e-6);
        assert!((s.dv_dy - (vp_y - vm_y) / (2.0 * eps)).abs() < 1e-6);
    }
}

#[test]
fn test_13_ewa_ellipse_footprint_and_jinc_kernel_normalization() {
    assert_eq!(bessel_j1(0.0), 0.0);
    assert!(bessel_j1(3.831_705_970_207_512_5).abs() < 1e-9);
    assert!(bessel_j1(10.173_468_135_062_722).abs() < 1e-9);
    assert!((bessel_j1(-2.5) + bessel_j1(2.5)).abs() < 1e-12);
    assert!((jinc(0.0) - 1.0).abs() < 1e-12);
    assert!((sinc(0.0) - 1.0).abs() < 1e-12);

    // Magnification clamps singular values to >= 1.0.
    let mag_sample = ProjectiveSample {
        u: 10.0,
        v: 10.0,
        w: 1.0,
        du_dx: 0.25,
        du_dy: 0.0,
        dv_dx: 0.0,
        dv_dy: 0.25,
    };
    let mag_ell = EwaEllipse::from_jacobian(&mag_sample, 2.0, 16.0);
    assert!((mag_ell.major_sigma - 1.0).abs() < 1e-9);
    assert!((mag_ell.minor_sigma - 1.0).abs() < 1e-9);

    // Anisotropic 8x horizontal minification.
    let aniso_sample = ProjectiveSample {
        u: 10.0,
        v: 10.0,
        w: 1.0,
        du_dx: 8.0,
        du_dy: 0.0,
        dv_dx: 0.0,
        dv_dy: 1.0,
    };
    let aniso_ell = EwaEllipse::from_jacobian(&aniso_sample, 2.0, 16.0);
    assert!((aniso_ell.major_sigma - 8.0).abs() < 1e-9);
    assert!((aniso_ell.minor_sigma - 1.0).abs() < 1e-9);
    assert!((aniso_ell.anisotropy - 8.0).abs() < 1e-9);

    // Extreme 100x minification respects max_anisotropy ceiling.
    let extreme = ProjectiveSample {
        u: 10.0,
        v: 10.0,
        w: 1.0,
        du_dx: 100.0,
        du_dy: 0.0,
        dv_dx: 0.0,
        dv_dy: 1.0,
    };
    let clamped = EwaEllipse::from_jacobian(&extreme, 2.0, 8.0);
    assert!(clamped.anisotropy <= 8.0 + 1e-9);

    // Verify LUT accuracy for all 6 EWA kernels.
    for kernel in EwaKernel::ALL {
        let lut = kernel.lut();
        assert!((f64::from(lut.lookup_r2(0.0)) - kernel.eval(0.0)).abs() < 1e-4);
        assert_eq!(lut.lookup_r2(lut.radius_sq + 0.01), 0.0);
        let mid_r = 0.5 * kernel.radius();
        let err = (f64::from(lut.lookup_r2(mid_r * mid_r)) - kernel.eval(mid_r)).abs();
        assert!(err < 2e-3, "LUT error for {kernel:?}: {err}");
    }
}

#[test]
fn test_14_ewa_homography_rotation_and_perspective_antialiasing() {
    // High-frequency 2×2 pixel checkerboard (linear average = 0.5).
    let mut checker = LinearSurface16::new(128, 128).expect("valid");
    for y in 0..128u32 {
        for x in 0..128u32 {
            let white = (((x >> 1) ^ (y >> 1)) & 1) == 0;
            checker.set_pixel(
                x,
                y,
                if white {
                    Rgba16Premul::WHITE
                } else {
                    Rgba16Premul::BLACK
                },
            );
        }
    }

    // Steep perspective keystone + slight rotation (strongly minified at top edge).
    let dst_quad = [(26.0, 8.0), (54.0, 12.0), (76.0, 74.0), (4.0, 70.0)];

    let mut dst_nearest = LinearSurface16::new(80, 80).expect("valid");
    let mut dst_ewa_jinc = LinearSurface16::new(80, 80).expect("valid");
    let mut dst_ewa_robi = LinearSurface16::new(80, 80).expect("valid");

    let base_cfg = WarpConfig {
        edge_mode: EdgeAddressMode::TransparentBlack,
        anti_ringing: false,
        ..WarpConfig::default()
    };
    warp_surface_quad(
        &checker,
        &mut dst_nearest,
        dst_quad,
        &WarpConfig {
            filter: WarpFilterMode::Nearest,
            ..base_cfg
        },
    )
    .expect("nearest warp");
    warp_surface_quad(
        &checker,
        &mut dst_ewa_jinc,
        dst_quad,
        &WarpConfig {
            filter: WarpFilterMode::Ewa(EwaKernel::JincLanczos3),
            ..base_cfg
        },
    )
    .expect("ewa jinc warp");
    warp_surface_quad(
        &checker,
        &mut dst_ewa_robi,
        dst_quad,
        &WarpConfig {
            filter: WarpFilterMode::Ewa(EwaKernel::RobidouxSharp),
            ..base_cfg
        },
    )
    .expect("ewa robidoux warp");

    // Measure luminance variance inside the strongly minified upper-center region (x in 30..50, y in 16..28).
    let region_stats = |surf: &LinearSurface16| -> (f64, f64) {
        let mut vals = Vec::new();
        for y in 16..28u32 {
            for x in 30..50u32 {
                let p = surf.pixel(x, y).unwrap();
                if p.a == u16::MAX {
                    vals.push(f64::from(p.r) / 65_535.0);
                }
            }
        }
        let n = vals.len().max(1) as f64;
        let mean = vals.iter().sum::<f64>() / n;
        let var = vals.iter().map(|&v| (v - mean) * (v - mean)).sum::<f64>() / n;
        (mean, var)
    };

    let (_, var_nearest) = region_stats(&dst_nearest);
    let (mean_jinc, var_jinc) = region_stats(&dst_ewa_jinc);
    let (mean_robi, var_robi) = region_stats(&dst_ewa_robi);

    assert!(
        var_nearest > 0.15,
        "Nearest should exhibit severe binary moiré aliasing (var={var_nearest:.4})"
    );
    assert!(
        var_jinc < var_nearest * 0.15,
        "EWA JincLanczos3 should dramatically suppress moiré (jinc={var_jinc:.4} vs nearest={var_nearest:.4})"
    );
    assert!(
        var_robi < var_nearest * 0.15,
        "EWA RobidouxSharp should dramatically suppress moiré (robi={var_robi:.4} vs nearest={var_nearest:.4})"
    );
    assert!(
        (mean_jinc - 0.5).abs() < 0.08 && (mean_robi - 0.5).abs() < 0.08,
        "EWA minified checkerboard should converge to linear 0.5 average (jinc={mean_jinc:.3}, robi={mean_robi:.3})"
    );
}

#[test]
fn test_15_separable_bicubic_and_bilinear_warp_fidelity() {
    let solid = LinearSurface16::from_solid(32, 32, Rgba16Premul::opaque(12_345, 34_567, 54_321))
        .expect("valid");
    let id = Homography3x3::identity();

    for filter in [
        WarpFilterMode::Nearest,
        WarpFilterMode::Bilinear,
        WarpFilterMode::SeparableBicubic,
        WarpFilterMode::Ewa(EwaKernel::RobidouxSharp),
    ] {
        let mut dst = LinearSurface16::new(32, 32).expect("valid");
        let cfg = WarpConfig {
            filter,
            edge_mode: EdgeAddressMode::Clamp,
            ..WarpConfig::default()
        };
        warp_surface_homography(&solid, &mut dst, &id, &cfg).expect("warp");
        let mid = dst.pixel(16, 16).unwrap();
        assert!(mid.r.abs_diff(12_345) <= 1, "{filter:?} r drift");
        assert!(mid.g.abs_diff(34_567) <= 1, "{filter:?} g drift");
        assert!(mid.b.abs_diff(54_321) <= 1, "{filter:?} b drift");
    }

    // Resize down & up via separable bicubic and EWA preserving mean luminance.
    let mut grad = LinearSurface16::new(64, 64).expect("valid");
    grad.fill_linear_gradient(
        grad.full_bounds(),
        0.0,
        0.0,
        64.0,
        64.0,
        Rgba16Premul::opaque(5_000, 10_000, 20_000),
        Rgba16Premul::opaque(55_000, 45_000, 35_000),
        CompositeMode16::default(),
    );
    let orig_mean = grad.compute_stats().mean_linear_rgba[0];
    let down_bic = resize_surface_separable_bicubic(&grad, 24, 24).expect("bicubic resize");
    let down_ewa = resize_surface_ewa(&grad, 24, 24, EwaKernel::Lanczos3).expect("ewa resize");
    assert!((down_bic.compute_stats().mean_linear_rgba[0] - orig_mean).abs() < 0.02);
    assert!((down_ewa.compute_stats().mean_linear_rgba[0] - orig_mean).abs() < 0.02);
}

#[test]
fn test_16_tight_bounds_isolated_layer_allocation_savings() {
    let root = LinearSurface16::from_solid(400, 300, Rgba16Premul::WHITE).expect("valid");
    let mut stack = BackdropLayerStack::new(root);

    let tight_rect = ScissorRect::new(100, 80, 40, 30);
    let mut desc = LayerDescriptor::new(tight_rect);
    desc.opacity = 0.5;
    let allocated = stack.push_layer(desc).expect("push tight layer");
    assert_eq!(allocated, tight_rect);

    // Draw opaque red filling the entire tight layer.
    stack.fill_rect_canvas(
        tight_rect,
        Rgba16Premul::opaque(u16::MAX, 0, 0),
        CompositeMode16::default(),
    );
    stack.pop_layer().expect("pop tight layer");

    // Push an out-of-bounds layer -> must allocate 0 extra bytes.
    let oob_rect = ScissorRect::new(500, 500, 40, 30);
    let before_bytes = stack.stats().tight_bytes_allocated;
    let oob_alloc = stack
        .push_layer(LayerDescriptor::new(oob_rect))
        .expect("push oob");
    assert!(oob_alloc.is_empty());
    stack.pop_layer().expect("pop oob");
    assert_eq!(stack.stats().tight_bytes_allocated, before_bytes);

    let stats = stack.stats();
    assert!(
        stats.memory_savings_ratio() > 0.98,
        "Tight bounds should save > 98% memory vs full-page temp buffers, got {:.2}%",
        stats.memory_savings_ratio() * 100.0
    );

    let final_surf = stack.into_root_surface().expect("root");
    // Inside tight rect: 50% red over white => r = 65535, g ≈ 32768, b ≈ 32768.
    let inside = final_surf.pixel(120, 95).unwrap();
    assert_eq!(inside.r, u16::MAX);
    assert!(inside.g.abs_diff(32_768) <= 2);
    assert!(inside.b.abs_diff(32_768) <= 2);

    // Pixels directly adjacent outside tight rect must remain pure white.
    assert_eq!(final_surf.pixel(99, 80).unwrap(), Rgba16Premul::WHITE);
    assert_eq!(final_surf.pixel(140, 80).unwrap(), Rgba16Premul::WHITE);
    assert_eq!(final_surf.pixel(100, 79).unwrap(), Rgba16Premul::WHITE);
    assert_eq!(final_surf.pixel(100, 110).unwrap(), Rgba16Premul::WHITE);
}

#[test]
fn test_17_backdrop_filter_frosted_glass_blur_and_saturate() {
    // High-contrast vertical stripes (4px red, 4px cyan).
    let mut root = LinearSurface16::new(120, 80).expect("valid");
    let red = Rgba16Premul::opaque(u16::MAX, 0, 0);
    let cyan = Rgba16Premul::opaque(0, u16::MAX, u16::MAX);
    for y in 0..80u32 {
        for x in 0..120u32 {
            let is_red = ((x / 4) & 1) == 0;
            root.set_pixel(x, y, if is_red { red } else { cyan });
        }
    }

    let mut stack = BackdropLayerStack::new(root);
    let card_bounds = ScissorRect::new(30, 20, 60, 40);
    let mut desc = LayerDescriptor::new(card_bounds);
    desc.backdrop_filter = Some(BackdropFilterChain::frosted_glass(
        3.5,
        1.2,
        Rgba16Premul::WHITE,
        0.2,
    ));
    stack.push_layer(desc).expect("push frosted glass card");
    stack.pop_layer().expect("pop frosted glass card");

    let out = stack.into_root_surface().expect("root");

    // Outside card: stripe contrast remains 100% razor-sharp.
    assert_eq!(out.pixel(0, 10).unwrap(), red);
    assert_eq!(out.pixel(4, 10).unwrap(), cyan);
    assert_eq!(out.pixel(100, 40).unwrap(), cyan);

    // Inside card interior (x in 40..80, y = 40): blur flattens red/cyan alternation and 20% white tint lifts floor.
    let mut min_r = u16::MAX;
    let mut max_r = 0u16;
    for x in 40..80u32 {
        let r = out.pixel(x, 40).unwrap().r;
        min_r = min_r.min(r);
        max_r = max_r.max(r);
    }
    let interior_swing = max_r - min_r;
    assert!(
        interior_swing < 12_000,
        "Frosted-glass blur should dramatically reduce stripe contrast inside card (swing={interior_swing})"
    );
    assert!(
        min_r > 20_000,
        "Frosted-glass white tint + blur should lift minimum red channel above 20000 (got {min_r})"
    );
}

#[test]
fn test_18_knockout_group_semantics() {
    let rect_a = ScissorRect::new(10, 10, 40, 40);
    let rect_b = ScissorRect::new(20, 20, 35, 35);
    let red_50 = premultiply_u16(Rgba16Straight::new(u16::MAX, 0, 0, 32_768));
    let blue_50 = premultiply_u16(Rgba16Straight::new(0, 0, u16::MAX, 32_768));

    let run_mode = |isolation: IsolationMode| -> LinearSurface16 {
        let root = LinearSurface16::from_solid(64, 64, Rgba16Premul::WHITE).expect("valid");
        let mut stack = BackdropLayerStack::new(root);
        let mut desc = LayerDescriptor::new(ScissorRect::new(5, 5, 55, 55));
        desc.isolation = isolation;
        stack.push_layer(desc).expect("push");
        stack.fill_rect_canvas(rect_a, red_50, CompositeMode16::default());
        stack.fill_rect_canvas(rect_b, blue_50, CompositeMode16::default());
        stack.pop_layer().expect("pop");
        stack.into_root_surface().expect("root")
    };

    let isolated = run_mode(IsolationMode::Isolated);
    let knockout = run_mode(IsolationMode::Knockout);

    // Non-overlapping region (15, 15): identical translucent red over white.
    assert_eq!(
        isolated.pixel(15, 15).unwrap(),
        knockout.pixel(15, 15).unwrap()
    );

    // Overlapping region (30, 30):
    // - Knockout: blue@50% completely knocks out red@50% -> over white gives R ≈ 32768, G ≈ 32768, B = 65535.
    // - Isolated: blue@50% over red@50% gives group (R=0.25, G=0, B=0.5, A=0.75) -> over white gives
    //   R ≈ 32768, G ≈ 16384, B ≈ 49152 (green is half as bright because opacity stacked to 75%!).
    let iso_ov = isolated.pixel(30, 30).unwrap();
    let ko_ov = knockout.pixel(30, 30).unwrap();

    assert!(ko_ov.r.abs_diff(32_768) <= 3);
    assert!(ko_ov.g.abs_diff(32_768) <= 3);
    assert!(ko_ov.b.abs_diff(65_535) <= 3);

    assert!(iso_ov.g.abs_diff(16_384) <= 3);
    assert!(
        ko_ov.g > iso_ov.g + 12_000,
        "Knockout overlap must not stack sibling alpha (ko.g={}, iso.g={})",
        ko_ov.g,
        iso_ov.g
    );
}

#[test]
fn test_19_nested_backdrop_layers_with_soft_mask_and_pool_reuse() {
    let root = LinearSurface16::from_solid(100, 100, Rgba16Premul::WHITE).expect("valid");
    let mut stack = BackdropLayerStack::new(root);

    // Create a horizontal luminance-ramp soft mask covering (20..60, 20..60).
    let mut mask_src = LinearSurface16::new(40, 40).expect("valid");
    mask_src.fill_linear_gradient(
        mask_src.full_bounds(),
        0.0,
        0.0,
        40.0,
        0.0,
        Rgba16Premul::BLACK,
        Rgba16Premul::WHITE,
        CompositeMode16::default(),
    );
    let soft_mask = SoftMaskAttachment::from_surface(&mask_src, MaskMode::Luminance, 20, 20);

    // Wave 1: 3 nested layers.
    stack
        .push_layer(LayerDescriptor::new(ScissorRect::new(10, 10, 80, 80)))
        .expect("L1");
    let mut l2 = LayerDescriptor::new(ScissorRect::new(20, 20, 40, 40));
    l2.soft_mask = Some(soft_mask);
    l2.composite_mode = CompositeMode16::Blend(BlendMode16::Multiply);
    stack.push_layer(l2).expect("L2");
    stack
        .push_layer(LayerDescriptor::new(ScissorRect::new(25, 25, 30, 30)))
        .expect("L3");

    stack.fill_rect_canvas(
        ScissorRect::new(25, 25, 30, 30),
        Rgba16Premul::opaque(u16::MAX, 0, 0),
        CompositeMode16::default(),
    );
    stack.pop_all().expect("pop wave 1");

    // Wave 2: reuse same-sized layers to verify SurfacePool16 hits.
    for _ in 0..3 {
        stack
            .push_layer(LayerDescriptor::new(ScissorRect::new(25, 25, 30, 30)))
            .expect("reuse push");
        stack.pop_layer().expect("reuse pop");
    }

    let stats = stack.stats();
    assert_eq!(stats.peak_depth, 3);
    assert!(
        stats.pool_hits >= 2,
        "SurfacePool16 should recycle tight buffers (hits={})",
        stats.pool_hits
    );

    let out = stack.into_root_surface().expect("root");
    // Left side of L3 (near x=26) has low luminance mask -> closer to white than right side (x=53).
    let left_g = out.pixel(26, 40).unwrap().g;
    let right_g = out.pixel(53, 40).unwrap().g;
    assert!(
        left_g > right_g + 10_000,
        "Luminance soft mask should modulate multiply strength left-to-right (left_g={left_g}, right_g={right_g})"
    );
}

#[test]
fn test_20_compositor_pro_engine_end_to_end_interop() {
    // Seed from existing 8-bit SoftwareRasterizer canvas.
    let mut raster = SoftwareRasterizer::new_with_color(80, 64, PaintColor::rgb(240, 244, 248));
    raster.fill_rect(
        RectPx {
            x: 4.0,
            y: 4.0,
            width: 72.0,
            height: 56.0,
        },
        &PaintBrush::Solid(PaintColor::rgb(30, 90, 180)),
    );

    let config = CompositorProConfig::from_preset(QualityPreset::PrintQuality);
    let mut engine = CompositorProEngine::from_software_rasterizer(&raster, config)
        .expect("import from SoftwareRasterizer");

    // 1. Render a smooth linear gradient header.
    engine.fill_linear_gradient(
        ScissorRect::new(4, 4, 72, 16),
        4.0,
        4.0,
        76.0,
        4.0,
        Rgba16Premul::from_paint_color(PaintColor::rgb(20, 60, 140)),
        Rgba16Premul::from_paint_color(PaintColor::rgb(180, 80, 220)),
        CompositeMode16::default(),
    );

    // 2. Warp a small synthetic image onto a tilted perspective quad via EWA.
    let mut tile = LinearSurface16::new(16, 16).expect("tile");
    for y in 0..16u32 {
        for x in 0..16u32 {
            let bright = ((x / 4 + y / 4) & 1) == 0;
            tile.set_pixel(
                x,
                y,
                if bright {
                    Rgba16Premul::from_paint_color(PaintColor::rgb(250, 210, 60))
                } else {
                    Rgba16Premul::from_paint_color(PaintColor::rgb(40, 120, 80))
                },
            );
        }
    }
    engine
        .draw_image_quad(
            &tile,
            [(12.0, 24.0), (42.0, 22.0), (48.0, 54.0), (8.0, 56.0)],
            None,
        )
        .expect("EWA quad warp");

    // 3. Push a tight frosted-glass card layer over the right half.
    let card = CompositorLayer::new(ScissorRect::new(36, 18, 36, 36))
        .with_name("frosted_card")
        .with_backdrop_filter(BackdropFilterChain::frosted_glass(
            2.5,
            1.25,
            Rgba16Premul::WHITE,
            0.25,
        ));
    engine.push_layer(&card).expect("push card");
    engine.fill_rect_srgb(
        ScissorRect::new(40, 22, 28, 8),
        PaintColor::rgba(255, 255, 255, 160),
        CompositeMode16::default(),
    );
    engine.pop_layer().expect("pop card");

    // 4. Verify metrics and all 4 export formats.
    let metrics = engine.metrics();
    assert_eq!(metrics.gradient_calls, 1);
    assert_eq!(metrics.warp_calls, 1);
    assert_eq!(metrics.layer_stats.layers_pushed, 1);
    assert!(metrics.layer_stats.memory_savings_ratio() > 0.7);

    let rgba_img = engine.finalize_rgba_image().expect("rgba image");
    assert_eq!(rgba_img.width, 80);
    assert_eq!(rgba_img.height, 64);
    assert_eq!(rgba_img.data.len(), 80 * 64 * 4);

    let img_buf = engine
        .finalize_rgba_image_buf(AlphaMode::Premultiplied)
        .expect("rgba image buf");
    assert_eq!(img_buf.alpha_mode, AlphaMode::Premultiplied);
    assert_eq!(img_buf.data.len(), 80 * 64 * 4);

    let packed = engine.finalize_packed_premul().expect("packed premul");
    assert_eq!(packed.len(), 80 * 64);

    let (indexed, report) = engine
        .finalize_indexed_palette(&QuantizationConfig {
            max_colors: 64,
            method: QuantizeMethod::Wu,
            dither: DitherConfig::floyd_steinberg(),
            preserve_transparency: false,
            alpha_threshold: 128,
        })
        .expect("indexed palette");
    assert!(report.palette_size <= 64);
    assert_eq!(indexed.indices.len(), 80 * 64);
    assert!(report.psnr_db > 25.0, "PSNR too low: {:.2}", report.psnr_db);
}

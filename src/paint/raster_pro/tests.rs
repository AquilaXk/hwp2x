use super::RasterError;
use super::canvas_stream::*;
use super::decoders::*;
use super::filters::*;
use super::resample::*;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, OverlineSpec, PaintBrush,
    PaintColor, PaintCommand, RotatedText, RubyAlign, RubyPosition, RubyRun, SpreadMode,
    StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations,
    TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition, UnderlineSpec, UnderlineStyle,
    VectorPath,
};
use crate::paint::glyph_atlas::{GlyphAtlas, GlyphAtlasKey};
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::text_source::TextSourceId;
use crate::paint::tiles::{TileGrid, diff_grids};
use crate::paint::tree::{
    BlendMode, ClipShape, LayerNode, PaintPlane, SceneLayerTree, Transform2D,
};
use crate::paint::{HatchStyle, rect_px};
use base64::Engine as _;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

// ============================================================================
// 1. Resampling Tests (Uniform Invariance, Premul Alpha Halo Prevention, Guards)
// ============================================================================

#[test]
fn resample_uniform_color_invariance_all_filters() {
    let color = [173, 92, 41, 200];
    let src = RgbaImage::from_solid(17, 13, color).unwrap();
    let filters = [
        ResampleFilter::Nearest,
        ResampleFilter::Bilinear,
        ResampleFilter::BoxMipmap,
        ResampleFilter::CatmullRom,
        ResampleFilter::MitchellNetravali,
        ResampleFilter::Lanczos3,
    ];

    for filter in filters {
        for &(dw, dh) in &[(32, 24), (7, 5), (17, 13), (4, 3)] {
            let out = resample_image(&src, dw, dh, filter).unwrap();
            assert_eq!(out.width, dw);
            assert_eq!(out.height, dh);
            for y in 0..dh {
                for x in 0..dw {
                    let px = out.pixel(x, y).unwrap();
                    for c in 0..4 {
                        let diff = (i16::from(px[c]) - i16::from(color[c])).abs();
                        assert!(
                            diff <= 1,
                            "filter {filter:?} ({dw}x{dh}) drifted at ({x},{y}) ch {c}: got {px:?}, expected {color:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn resample_premultiplied_alpha_prevents_dark_halos() {
    // Left half: transparent black [0, 0, 0, 0]
    // Right half: opaque pure red [255, 0, 0, 255]
    // Naive straight-alpha resampling produces dark maroon [128, 0, 0, 128].
    // Premultiplied resampling MUST keep RGB at pure red [255, 0, 0, a] on all semi-transparent edges!
    let mut src = RgbaImage::new(16, 16).unwrap();
    for y in 0..16 {
        for x in 8..16 {
            src.set_pixel(x, y, [255, 0, 0, 255]);
        }
    }

    for filter in [
        ResampleFilter::Bilinear,
        ResampleFilter::BoxMipmap,
        ResampleFilter::MitchellNetravali,
        ResampleFilter::CatmullRom,
        ResampleFilter::Lanczos3,
    ] {
        // Test both upscaling and downscaling across the transparent boundary.
        for &(dw, dh) in &[(25, 16), (7, 8)] {
            let out = resample_image(&src, dw, dh, filter).unwrap();
            let mut saw_semitransparent = false;
            for y in 0..dh {
                for x in 0..dw {
                    let [r, g, b, a] = out.pixel(x, y).unwrap();
                    if a > 5 && a < 250 {
                        saw_semitransparent = true;
                        assert!(
                            r >= 250 && g == 0 && b == 0,
                            "dark halo detected for {filter:?} ({dw}x{dh}) at ({x},{y}): rgba=[{r},{g},{b},{a}]"
                        );
                    }
                }
            }
            assert!(
                saw_semitransparent,
                "expected semi-transparent edge pixels for {filter:?} ({dw}x{dh})"
            );
        }
    }
}

#[test]
fn resample_box_mipmap_steep_downscale_averages_checkerboard() {
    // 64x64 black/white checkerboard -> 8x8 via BoxMipmap must average cleanly to mid-gray (~128).
    let mut src = RgbaImage::new(64, 64).unwrap();
    for y in 0..64 {
        for x in 0..64 {
            let v = if ((x + y) & 1) == 0 { 255 } else { 0 };
            src.set_pixel(x, y, [v, v, v, 255]);
        }
    }
    let out = resample_image(&src, 8, 8, ResampleFilter::BoxMipmap).unwrap();
    for y in 0..8 {
        for x in 0..8 {
            let [r, g, b, a] = out.pixel(x, y).unwrap();
            assert!((126..=129).contains(&r), "expected ~128, got {r}");
            assert_eq!(r, g);
            assert_eq!(g, b);
            assert_eq!(a, 255);
        }
    }

    // Odd-dimension mipmap chain (33x27 -> 5x5) must also preserve average luminance cleanly.
    let mut odd = RgbaImage::new(33, 27).unwrap();
    for y in 0..27 {
        for x in 0..33 {
            odd.set_pixel(x, y, [100, 150, 200, 255]);
        }
    }
    let odd_out = resample_image(&odd, 5, 5, ResampleFilter::BoxMipmap).unwrap();
    assert_eq!(odd_out.pixel(2, 2), Some([100, 150, 200, 255]));
}

#[test]
fn resample_dimension_guards_reject_zero_and_oversized() {
    assert!(matches!(
        RgbaImage::new(0, 10),
        Err(RasterError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        validate_image_dimensions(10_000, 10_000), // 100M > 64M
        Err(RasterError::InvalidDimensions { .. })
    ));
    let tiny = RgbaImage::from_solid(4, 4, [255, 255, 255, 255]).unwrap();
    assert!(matches!(
        resample_image(&tiny, 10_000, 10_000, ResampleFilter::Lanczos3),
        Err(RasterError::InvalidDimensions { .. })
    ));
}

// ============================================================================
// 2. Filter & Compositing Tests
// ============================================================================

#[test]
fn gaussian_blur_symmetry_and_no_dark_halo() {
    // 1) Uniform image stays uniform.
    let uniform = RgbaImage::from_solid(15, 15, [60, 120, 180, 255]).unwrap();
    let blurred_u = gaussian_blur(&uniform, 2.0);
    assert_eq!(blurred_u.pixel(7, 7), Some([60, 120, 180, 255]));

    // 2) Impulse in center blurs symmetrically and decreases peak.
    let mut impulse = RgbaImage::from_solid(15, 15, [0, 0, 0, 255]).unwrap();
    impulse.set_pixel(7, 7, [255, 255, 255, 255]);
    let b = gaussian_blur(&impulse, 1.5);
    let center = b.pixel(7, 7).unwrap()[0];
    let left = b.pixel(6, 7).unwrap()[0];
    let right = b.pixel(8, 7).unwrap()[0];
    let up = b.pixel(7, 6).unwrap()[0];
    let down = b.pixel(7, 8).unwrap()[0];
    assert!(center < 255 && center > left);
    assert_eq!(left, right);
    assert_eq!(up, down);
    assert_eq!(left, up);

    // 3) Premultiplied blur across transparent edge has zero dark halo.
    let mut edge = RgbaImage::new(16, 16).unwrap();
    for y in 0..16 {
        for x in 8..16 {
            edge.set_pixel(x, y, [0, 255, 0, 255]);
        }
    }
    let be = gaussian_blur(&edge, 2.0);
    let edge_px = be.pixel(7, 8).unwrap();
    assert!(edge_px[3] > 0 && edge_px[3] < 255);
    assert!(edge_px[1] >= 253 && edge_px[0] == 0 && edge_px[2] == 0);
}

#[test]
fn unsharp_mask_enhances_edge_contrast() {
    let mut step = RgbaImage::new(16, 8).unwrap();
    for y in 0..8 {
        for x in 0..16 {
            let v = if x < 8 { 80 } else { 180 };
            step.set_pixel(x, y, [v, v, v, 255]);
        }
    }
    let sharp = unsharp_mask(&step, 1.2, 1.5, 2);
    // Dark side of edge should get darker, bright side should get brighter, far pixels unchanged.
    assert!(sharp.pixel(7, 4).unwrap()[0] < 80);
    assert!(sharp.pixel(8, 4).unwrap()[0] > 180);
    assert_eq!(sharp.pixel(0, 4).unwrap()[0], 80);
    assert_eq!(sharp.pixel(15, 4).unwrap()[0], 180);
}

#[test]
fn watermark_washout_and_color_filters() {
    let mut strip = RgbaImage::new(3, 1).unwrap();
    strip.set_pixel(0, 0, [0, 0, 0, 255]);
    strip.set_pixel(1, 0, [128, 128, 128, 255]);
    strip.set_pixel(2, 0, [255, 255, 255, 255]);

    // Hancom watermark washout: brightness +0.35, contrast -0.55
    let wm = watermark_washout(&strip);
    let blk = wm.pixel(0, 0).unwrap()[0];
    let mid = wm.pixel(1, 0).unwrap()[0];
    let wht = wm.pixel(2, 0).unwrap()[0];
    assert!(
        (158..=161).contains(&blk),
        "black washout expected ~159, got {blk}"
    );
    assert!(
        (216..=218).contains(&mid),
        "midgray washout expected ~217, got {mid}"
    );
    assert_eq!(wht, 255, "pure white must remain 255");

    // BT.709 perceptual grayscale
    let red = RgbaImage::from_solid(2, 2, [255, 0, 0, 200]).unwrap();
    let gray_r = grayscale_bt709(&red);
    assert_eq!(gray_r.pixel(0, 0), Some([54, 54, 54, 200])); // 0.2126 * 255 ≈ 54

    // Sepia intensity=0 is identity; intensity=1 warms RGB
    assert_eq!(sepia(&red, 0.0), red);
    let sep = sepia(&red, 1.0);
    let [sr, sg, sb, sa] = sep.pixel(0, 0).unwrap();
    assert!(sr > sg && sg > sb && sa == 200);

    // HSL hue rotation +120° turns pure red into pure green
    let hsl_g = adjust_hsl(&red, 120.0, 0.0, 0.0);
    let [gr, gg, gb, ga] = hsl_g.pixel(0, 0).unwrap();
    assert!(gr <= 1 && gg >= 254 && gb <= 1 && ga == 200);

    // Brightness, contrast, gamma, exposure, duotone, and 4x5 color matrix
    assert_eq!(adjust_brightness(&strip, 0.0), strip);
    assert_eq!(adjust_contrast(&strip, 0.0), strip);
    assert_eq!(adjust_gamma(&strip, 1.0), strip);
    assert_eq!(adjust_exposure(&strip, 0.0), strip);
    assert!(adjust_gamma(&strip, 2.2).pixel(1, 0).unwrap()[0] > 128);
    assert_eq!(adjust_exposure(&strip, 1.0).pixel(1, 0).unwrap()[0], 255);

    let duo = duotone(&strip, [10, 20, 30], [200, 210, 220]);
    assert_eq!(duo.pixel(0, 0), Some([10, 20, 30, 255]));
    assert_eq!(duo.pixel(2, 0), Some([200, 210, 220, 255]));

    let inv = apply_color_matrix(&strip, &ColorMatrix::invert_rgb());
    assert_eq!(inv.pixel(0, 0), Some([255, 255, 255, 255]));
    assert_eq!(inv.pixel(2, 0), Some([0, 0, 0, 255]));

    // Double invert matrix composes back to identity
    let id = ColorMatrix::invert_rgb().concat(&ColorMatrix::invert_rgb());
    assert_eq!(apply_color_matrix(&strip, &id), strip);

    // ImageEffectSpec integration
    let spec = ImageEffectSpec {
        kind: ImageEffectKind::GrayScale,
        brightness: 0,
        contrast: 0,
        alpha: 128,
        watermark: true,
    };
    let eff = apply_image_effect_spec(&red, &spec);
    assert_eq!(eff.pixel(0, 0).unwrap()[3], 100); // 200 * 128/255 ≈ 100
}

#[test]
fn floyd_steinberg_dither_preserves_midgray_density() {
    let mid = RgbaImage::from_solid(32, 32, [128, 128, 128, 255]).unwrap();
    let dithered = floyd_steinberg_dither(&mid, 128);

    let mut white_count = 0usize;
    for px in dithered.data.as_chunks::<4>().0 {
        assert!(px[0] == 0 || px[0] == 255, "dither output must be binary");
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
        assert_eq!(px[3], 255);
        if px[0] == 255 {
            white_count += 1;
        }
    }
    let ratio = white_count as f64 / (32.0 * 32.0);
    assert!(
        (0.45..=0.55).contains(&ratio),
        "mid-gray Floyd-Steinberg white density expected ~0.50, got {ratio:.3}"
    );

    // Hard threshold splits cleanly at 128
    let bw = threshold_bw(&mid, 128);
    assert_eq!(bw.pixel(0, 0), Some([255, 255, 255, 255]));
    let bw_hi = threshold_bw(&mid, 129);
    assert_eq!(bw_hi.pixel(0, 0), Some([0, 0, 0, 255]));
}

#[test]
fn blend_modes_and_porter_duff_all_12_operators() {
    // 1) All 12 CSS/PDF blend modes
    let src = RgbaImage::from_solid(2, 2, [200, 100, 50, 255]).unwrap();
    let base = RgbaImage::from_solid(2, 2, [100, 150, 200, 255]).unwrap();

    let mut mul = base.clone();
    composite_rgba(&mut mul, &src, 0, 0, 1.0, BlendMode::Multiply);
    // R = 200*100/255 ≈ 78
    assert!((77..=79).contains(&mul.pixel(0, 0).unwrap()[0]));

    let mut diff = base.clone();
    composite_rgba(&mut diff, &src, 0, 0, 1.0, BlendMode::Difference);
    assert_eq!(diff.pixel(0, 0), Some([100, 50, 150, 255]));

    for mode in BlendMode::ALL {
        let mut dst = base.clone();
        composite_rgba(&mut dst, &src, 0, 0, 0.75, mode);
        assert_eq!(dst.pixel(0, 0).unwrap()[3], 255);
    }

    // 2) All 12 Porter-Duff alpha compositing operators
    let semi_src = RgbaImage::from_solid(2, 2, [255, 0, 0, 255]).unwrap();
    let semi_dst = RgbaImage::from_solid(2, 2, [0, 0, 255, 255]).unwrap();

    let mut clear_d = semi_dst.clone();
    composite_porter_duff(&mut clear_d, &semi_src, 0, 0, 1.0, PorterDuffOp::Clear);
    assert_eq!(clear_d.pixel(0, 0), Some([0, 0, 0, 0]));

    let mut xor_d = semi_dst.clone();
    composite_porter_duff(&mut xor_d, &semi_src, 0, 0, 1.0, PorterDuffOp::Xor);
    assert_eq!(xor_d.pixel(0, 0), Some([0, 0, 0, 0]));

    let mut dst_over = semi_dst.clone();
    composite_porter_duff(&mut dst_over, &semi_src, 0, 0, 1.0, PorterDuffOp::DstOver);
    assert_eq!(dst_over.pixel(0, 0), Some([0, 0, 255, 255]));

    for op in PorterDuffOp::ALL {
        let mut dst = RgbaImage::from_solid(2, 2, [40, 80, 120, 128]).unwrap();
        composite_porter_duff(&mut dst, &semi_src, 0, 0, 0.5, op);
        assert!(dst.pixel(0, 0).is_some());
    }
}

// ============================================================================
// 3. Supplementary Format Decoder Tests (BMP, GIF LZW, TIFF, ICO, PNG, JPEG)
// ============================================================================

fn build_bmp_header(
    width: i32,
    height: i32,
    bpp: u16,
    compression: u32,
    palette: &[[u8; 4]],
    extra_masks: &[u32],
    pixels: &[u8],
) -> Vec<u8> {
    let header_size = 40u32;
    let pixel_offset = 14 + header_size as usize + extra_masks.len() * 4 + palette.len() * 4;
    let file_size = pixel_offset + pixels.len();
    let mut b = Vec::with_capacity(file_size);
    b.extend_from_slice(b"BM");
    b.extend_from_slice(&(file_size as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    b.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    // BITMAPINFOHEADER
    b.extend_from_slice(&header_size.to_le_bytes());
    b.extend_from_slice(&width.to_le_bytes());
    b.extend_from_slice(&height.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // planes
    b.extend_from_slice(&bpp.to_le_bytes());
    b.extend_from_slice(&compression.to_le_bytes());
    b.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    b.extend_from_slice(&2835i32.to_le_bytes());
    b.extend_from_slice(&2835i32.to_le_bytes());
    b.extend_from_slice(&(palette.len() as u32).to_le_bytes());
    b.extend_from_slice(&0u32.to_le_bytes());
    for &m in extra_masks {
        b.extend_from_slice(&m.to_le_bytes());
    }
    for &[r, g, bl, _] in palette {
        b.extend_from_slice(&[bl, g, r, 0]);
    }
    b.extend_from_slice(pixels);
    b
}

#[test]
fn decode_bmp_all_depths_rle_bitfields_and_top_down() {
    // 1) 24-bpp bottom-up 2x2 BMP
    // Bottom row (y=1): [Blue, Green], Top row (y=0): [Red, White], each row padded to 8 bytes
    let px24 = [
        255, 0, 0, 0, 255, 0, 0,
        0, // row 0 in file = y=1: BGR(255,0,0)=Blue, BGR(0,255,0)=Green
        0, 0, 255, 255, 255, 255, 0, 0, // row 1 in file = y=0: Red, White
    ];
    let bmp24 = build_bmp_header(2, 2, 24, 0, &[], &[], &px24);
    assert_eq!(sniff_image_format(&bmp24), Some(ImageFormat::Bmp));
    let img24 = decode_image_rgba(&bmp24).unwrap();
    assert_eq!(img24.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(img24.pixel(1, 0), Some([255, 255, 255, 255]));
    assert_eq!(img24.pixel(0, 1), Some([0, 0, 255, 255]));
    assert_eq!(img24.pixel(1, 1), Some([0, 255, 0, 255]));

    // 2) 32-bpp top-down (negative height) with real alpha
    let px32 = [
        10, 20, 30, 128, 40, 50, 60, 255, // y=0 (BGRA)
    ];
    let bmp32 = build_bmp_header(2, -1, 32, 0, &[], &[], &px32);
    let img32 = decode_bmp(&bmp32).unwrap();
    assert_eq!(img32.pixel(0, 0), Some([30, 20, 10, 128]));
    assert_eq!(img32.pixel(1, 0), Some([60, 50, 40, 255]));

    // 3) 16-bpp BI_BITFIELDS RGB565
    let red_565 = 0xF800u16.to_le_bytes();
    let green_565 = 0x07E0u16.to_le_bytes();
    let px16 = [red_565[0], red_565[1], green_565[0], green_565[1]];
    let bmp16 = build_bmp_header(2, -1, 16, 3, &[], &[0xF800, 0x07E0, 0x001F], &px16);
    let img16 = decode_bmp(&bmp16).unwrap();
    assert_eq!(img16.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(img16.pixel(1, 0), Some([0, 255, 0, 255]));

    // 4) 1-bpp indexed BMP
    let pal1 = [[0, 0, 0, 255], [255, 255, 0, 255]];
    let px1 = [0b1000_0000, 0, 0, 0]; // pixel 0 = idx 1 (yellow), pixel 1 = idx 0 (black)
    let bmp1 = build_bmp_header(2, -1, 1, 0, &pal1, &[], &px1);
    let img1 = decode_bmp(&bmp1).unwrap();
    assert_eq!(img1.pixel(0, 0), Some([255, 255, 0, 255]));
    assert_eq!(img1.pixel(1, 0), Some([0, 0, 0, 255]));

    // 5) 8-bpp BI_RLE8 BMP (4x2 bottom-up)
    let pal8 = [[10, 20, 30, 255], [200, 100, 50, 255]];
    let rle8 = [
        4, 0, // row 0 (y=1): 4x index 0
        0, 0, // EOL
        2, 1, 2, 0, // row 1 (y=0): 2x index 1, 2x index 0
        0, 1, // EOB
    ];
    let bmp_rle8 = build_bmp_header(4, 2, 8, 1, &pal8, &[], &rle8);
    let img_rle8 = decode_bmp(&bmp_rle8).unwrap();
    assert_eq!(img_rle8.pixel(0, 0), Some([200, 100, 50, 255]));
    assert_eq!(img_rle8.pixel(2, 0), Some([10, 20, 30, 255]));
    assert_eq!(img_rle8.pixel(0, 1), Some([10, 20, 30, 255]));

    // 6) 4-bpp BI_RLE4 BMP (4x1 top-down)
    let rle4 = [
        4, 0x10, // 4 pixels alternating hi=1, lo=0 -> [1, 0, 1, 0]
        0, 1, // EOB
    ];
    let bmp_rle4 = build_bmp_header(4, -1, 4, 2, &pal8, &[], &rle4);
    let img_rle4 = decode_bmp(&bmp_rle4).unwrap();
    assert_eq!(img_rle4.pixel(0, 0), Some([200, 100, 50, 255]));
    assert_eq!(img_rle4.pixel(1, 0), Some([10, 20, 30, 255]));
    assert_eq!(img_rle4.pixel(2, 0), Some([200, 100, 50, 255]));

    // 7) 8-bpp uncompressed indexed BMP (3x1 top-down, row padded to 4 bytes)
    let px8 = [0u8, 1, 99, 0]; // index 99 falls back to opaque black
    let bmp8 = build_bmp_header(3, -1, 8, 0, &pal8, &[], &px8);
    let img8 = decode_bmp(&bmp8).unwrap();
    assert_eq!(img8.pixel(0, 0), Some([10, 20, 30, 255]));
    assert_eq!(img8.pixel(1, 0), Some([200, 100, 50, 255]));
    assert_eq!(img8.pixel(2, 0), Some([0, 0, 0, 255]));
}

/// Minimal GIF LZW encoder for test fixture generation.
fn encode_gif_lzw_test(indices: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = u32::from(min_code_size) + 1;
    let mut next_code = eoi + 1;
    let mut dict: std::collections::HashMap<(u16, u8), u16> = std::collections::HashMap::new();

    let mut out = Vec::new();
    let mut bit_buf = 0u32;
    let mut bit_count = 0u32;
    let mut emit = |code: u16, bits: u32| {
        bit_buf |= u32::from(code) << bit_count;
        bit_count += bits;
        while bit_count >= 8 {
            out.push((bit_buf & 0xFF) as u8);
            bit_buf >>= 8;
            bit_count -= 8;
        }
    };

    emit(clear, code_size);
    if !indices.is_empty() {
        let mut prefix = u16::from(indices[0]);
        for &k in &indices[1..] {
            if let Some(&existing) = dict.get(&(prefix, k)) {
                prefix = existing;
            } else {
                emit(prefix, code_size);
                if next_code < 4096 {
                    dict.insert((prefix, k), next_code);
                    next_code += 1;
                    if (next_code as u32) > (1u32 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                }
                prefix = u16::from(k);
            }
        }
        emit(prefix, code_size);
    }
    emit(eoi, code_size);
    if bit_count > 0 {
        out.push((bit_buf & 0xFF) as u8);
    }
    out
}

#[test]
fn decode_gif89a_lzw_transparency_and_interlace() {
    // Construct a 4x5 interlaced GIF89a with transparency index = 0.
    // Interlace order for height=5: pass0=[0], pass1=[4], pass2=[2], pass3=[1, 3].
    let logical_rows: [[u8; 4]; 5] = [
        [1, 1, 1, 1], // row 0: red
        [2, 2, 2, 2], // row 1: green
        [3, 3, 3, 3], // row 2: blue
        [0, 1, 2, 3], // row 3: transparent, red, green, blue
        [2, 0, 2, 0], // row 4: green, transparent, green, transparent
    ];
    let mut interlaced_indices = Vec::new();
    for &r in &[0usize, 4, 2, 1, 3] {
        interlaced_indices.extend_from_slice(&logical_rows[r]);
    }
    let lzw = encode_gif_lzw_test(&interlaced_indices, 2);

    let mut gif = Vec::new();
    gif.extend_from_slice(b"GIF89a");
    gif.extend_from_slice(&4u16.to_le_bytes()); // w
    gif.extend_from_slice(&5u16.to_le_bytes()); // h
    gif.push(0x80 | 0x01); // GCT flag, 4 colors (2^(1+1))
    gif.push(0); // bg
    gif.push(0); // aspect
    // GCT: 0=black(transparent), 1=red, 2=green, 3=blue
    gif.extend_from_slice(&[0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255]);
    // GCE with transparent index = 0
    gif.extend_from_slice(&[0x21, 0xF9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00]);
    // Image descriptor (interlaced = 0x40)
    gif.push(0x2C);
    gif.extend_from_slice(&0u16.to_le_bytes());
    gif.extend_from_slice(&0u16.to_le_bytes());
    gif.extend_from_slice(&4u16.to_le_bytes());
    gif.extend_from_slice(&5u16.to_le_bytes());
    gif.push(0x40); // interlaced, use GCT
    gif.push(2); // min_code_size
    gif.push(lzw.len() as u8);
    gif.extend_from_slice(&lzw);
    gif.push(0x00); // end sub-blocks
    gif.push(0x3B); // trailer

    assert_eq!(sniff_image_format(&gif), Some(ImageFormat::Gif));
    let img = decode_image_rgba(&gif).unwrap();
    assert_eq!(img.width, 4);
    assert_eq!(img.height, 5);
    assert_eq!(img.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(img.pixel(0, 1), Some([0, 255, 0, 255]));
    assert_eq!(img.pixel(0, 2), Some([0, 0, 255, 255]));
    assert_eq!(img.pixel(0, 3), Some([0, 0, 0, 0])); // transparent
    assert_eq!(img.pixel(3, 3), Some([0, 0, 255, 255]));
    assert_eq!(img.pixel(0, 4), Some([0, 255, 0, 255]));
    assert_eq!(img.pixel(1, 4), Some([0, 0, 0, 0])); // transparent
}

/// Helper to construct a valid baseline TIFF (little-endian `II` or big-endian `MM`).
#[allow(clippy::too_many_arguments)]
fn build_tiff_fixture(
    big_endian: bool,
    width: u32,
    height: u32,
    bps: u16,
    compression: u16,
    photometric: u16,
    spp: u16,
    predictor: u16,
    strip_data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let put_u16 = |buf: &mut Vec<u8>, v: u16| {
        if big_endian {
            buf.extend_from_slice(&v.to_be_bytes());
        } else {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    };
    let put_u32 = |buf: &mut Vec<u8>, v: u32| {
        if big_endian {
            buf.extend_from_slice(&v.to_be_bytes());
        } else {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    };

    out.extend_from_slice(if big_endian { b"MM" } else { b"II" });
    put_u16(&mut out, 42);
    put_u32(&mut out, 8); // IFD at offset 8

    let entry_count = 10u16;
    let strip_offset = 8 + 2 + u32::from(entry_count) * 12 + 4;
    put_u16(&mut out, entry_count);

    let write_short = |buf: &mut Vec<u8>, tag: u16, val: u16| {
        put_u16(buf, tag);
        put_u16(buf, 3); // SHORT
        put_u32(buf, 1);
        put_u16(buf, val);
        put_u16(buf, 0);
    };
    let write_long = |buf: &mut Vec<u8>, tag: u16, val: u32| {
        put_u16(buf, tag);
        put_u16(buf, 4); // LONG
        put_u32(buf, 1);
        put_u32(buf, val);
    };

    write_long(&mut out, 256, width);
    write_long(&mut out, 257, height);
    write_short(&mut out, 258, bps);
    write_short(&mut out, 259, compression);
    write_short(&mut out, 262, photometric);
    write_long(&mut out, 273, strip_offset);
    write_short(&mut out, 277, spp);
    write_long(&mut out, 278, height);
    write_long(&mut out, 279, strip_data.len() as u32);
    write_short(&mut out, 317, predictor);
    put_u32(&mut out, 0); // next IFD = 0
    out.extend_from_slice(strip_data);
    out
}

#[test]
fn decode_tiff_endianness_compressions_and_colorspaces() {
    // 1) Little-endian uncompressed RGB
    let rgb_strip = [255, 0, 0, 0, 255, 0, 0, 0, 255, 10, 20, 30];
    let tiff_le = build_tiff_fixture(false, 2, 2, 8, 1, 2, 3, 1, &rgb_strip);
    assert_eq!(sniff_image_format(&tiff_le), Some(ImageFormat::Tiff));
    let img_le = decode_image_rgba(&tiff_le).unwrap();
    assert_eq!(img_le.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(img_le.pixel(1, 1), Some([10, 20, 30, 255]));

    // 2) Big-endian PackBits Grayscale (BlackIsZero): 4 pixels of 200 encoded as repeat (-3 = 0xFD, 200)
    let packbits = [0xFDu8, 200u8];
    let tiff_be = build_tiff_fixture(true, 2, 2, 8, 32773, 1, 1, 1, &packbits);
    let img_be = decode_tiff(&tiff_be).unwrap();
    assert_eq!(img_be.pixel(1, 1), Some([200, 200, 200, 255]));

    // 3) Deflate (8) + Horizontal Differencing Predictor (2) RGBA
    // Row: [10, 20, 30, 255], [25, 40, 50, 255] -> differenced: [10, 20, 30, 255, 15, 20, 20, 0]
    let diff_row = [10u8, 20, 30, 255, 15, 20, 20, 0];
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&diff_row).unwrap();
    let deflated = enc.finish().unwrap();
    let tiff_deflate = build_tiff_fixture(false, 2, 1, 8, 8, 2, 4, 2, &deflated);
    let img_def = decode_tiff(&tiff_deflate).unwrap();
    assert_eq!(img_def.pixel(0, 0), Some([10, 20, 30, 255]));
    assert_eq!(img_def.pixel(1, 0), Some([25, 40, 50, 255]));

    // 4) CMYK (pure Cyan=[255,0,0,0] -> RGB=[0,255,255], pure Black=[0,0,0,255] -> RGB=[0,0,0])
    let cmyk = [255u8, 0, 0, 0, 0, 0, 0, 255];
    let tiff_cmyk = build_tiff_fixture(false, 2, 1, 8, 1, 5, 4, 1, &cmyk);
    let img_cmyk = decode_tiff(&tiff_cmyk).unwrap();
    assert_eq!(img_cmyk.pixel(0, 0), Some([0, 255, 255, 255]));
    assert_eq!(img_cmyk.pixel(1, 0), Some([0, 0, 0, 255]));
}

fn encode_test_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().unwrap();
        writer.write_image_data(rgba).unwrap();
    }
    out
}

#[test]
fn decode_ico_picks_highest_res_png_and_handles_dib_and_mask() {
    // 1) Multi-entry ICO: 2x2 DIB + 4x4 embedded PNG -> must pick 4x4 PNG!
    let png4 = encode_test_png(4, 4, &[12, 34, 56, 255].repeat(16));
    let mut ico = Vec::new();
    ico.extend_from_slice(&[0, 0, 1, 0, 2, 0]); // reserved=0, type=1 (ICO), count=2
    let off1 = 6 + 32;
    let dummy_dib = vec![0u8; 40];
    let off2 = off1 + dummy_dib.len();
    // Entry 0: 2x2
    ico.extend_from_slice(&[2, 2, 0, 0, 1, 0, 24, 0]);
    ico.extend_from_slice(&(dummy_dib.len() as u32).to_le_bytes());
    ico.extend_from_slice(&(off1 as u32).to_le_bytes());
    // Entry 1: 4x4 PNG
    ico.extend_from_slice(&[4, 4, 0, 0, 1, 0, 32, 0]);
    ico.extend_from_slice(&(png4.len() as u32).to_le_bytes());
    ico.extend_from_slice(&(off2 as u32).to_le_bytes());
    ico.extend_from_slice(&dummy_dib);
    ico.extend_from_slice(&png4);

    assert_eq!(sniff_image_format(&ico), Some(ImageFormat::Ico));
    let decoded = decode_image_rgba(&ico).unwrap();
    assert_eq!(decoded.width, 4);
    assert_eq!(decoded.height, 4);
    assert_eq!(decoded.pixel(2, 2), Some([12, 34, 56, 255]));

    // 2) Single-entry ICO with embedded 2x1 24-bpp DIB + 1-bpp AND mask making pixel (1,0) transparent
    let mut dib = Vec::new();
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&2i32.to_le_bytes());
    dib.extend_from_slice(&2i32.to_le_bytes()); // ICO DIB height = 2 * actual height (1)
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&24u16.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    // XOR row (2 pixels * 3B = 6B, padded to 8B): Red, Blue
    dib.extend_from_slice(&[0, 0, 255, 255, 0, 0, 0, 0]);
    // AND mask row (padded to 4B): bit 7 = 0 (opaque), bit 6 = 1 (transparent)
    dib.extend_from_slice(&[0b0100_0000, 0, 0, 0]);

    let mut ico_dib = Vec::new();
    ico_dib.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    ico_dib.extend_from_slice(&[2, 1, 0, 0, 1, 0, 24, 0]);
    ico_dib.extend_from_slice(&(dib.len() as u32).to_le_bytes());
    ico_dib.extend_from_slice(&(22u32).to_le_bytes());
    ico_dib.extend_from_slice(&dib);

    let img_dib = decode_ico(&ico_dib).unwrap();
    assert_eq!(img_dib.width, 2);
    assert_eq!(img_dib.height, 1);
    assert_eq!(img_dib.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(img_dib.pixel(1, 0), Some([0, 0, 255, 0])); // masked transparent!
}

#[test]
fn decode_baseline_jpeg_and_png_via_unified_sniffer() {
    // 1) PNG via decode_image_rgba
    let png = encode_test_png(2, 1, &[255, 10, 20, 255, 30, 40, 255, 128]);
    let img_png = decode_image_rgba(&png).unwrap();
    assert_eq!(img_png.pixel(0, 0), Some([255, 10, 20, 255]));
    assert_eq!(img_png.pixel(1, 0), Some([30, 40, 255, 128]));

    // 2) Constructed valid minimal 8x8 grayscale baseline SOF0 JPEG (all pixels ~128 -> DC=0, AC=EOB)
    let mut jpg = Vec::new();
    jpg.extend_from_slice(&[0xFF, 0xD8]); // SOI
    // DQT: id=0, all 1s
    jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    jpg.extend_from_slice(&[1u8; 64]);
    // SOF0: 8x8, 1 component (grayscale)
    jpg.extend_from_slice(&[
        0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 0x01, 0x11, 0x00,
    ]);
    // DHT DC table 0: 1-bit code `0` -> symbol 0 (DC diff = 0)
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00]);
    jpg.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // DHT AC table 0: 1-bit code `0` -> symbol 0x00 (EOB)
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10]);
    jpg.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // SOS: 1 component, DC=0, AC=0
    jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
    // Entropy bits: `0` (DC=0) + `0` (AC=EOB) -> 0x00
    jpg.push(0x00);
    jpg.extend_from_slice(&[0xFF, 0xD9]); // EOI

    assert_eq!(sniff_image_format(&jpg), Some(ImageFormat::Jpeg));
    let img_jpg = decode_image_rgba(&jpg).unwrap();
    assert_eq!(img_jpg.width, 8);
    assert_eq!(img_jpg.height, 8);
    assert_eq!(img_jpg.pixel(4, 4), Some([128, 128, 128, 255]));
}

#[test]
fn decoders_reject_dos_bombs_and_malformed_inputs() {
    // 1) BMP 100,000 x 100,000 pixel bomb (10B pixels >> 64M)
    let bmp_bomb = build_bmp_header(100_000, 100_000, 24, 0, &[], &[], &[0; 16]);
    assert!(matches!(
        decode_image_rgba(&bmp_bomb),
        Err(RasterError::InvalidDimensions { .. })
    ));

    // 2) TIFF 30,000 x 30,000 pixel bomb (900M pixels >> 64M)
    let tiff_bomb = build_tiff_fixture(false, 30_000, 30_000, 8, 1, 2, 3, 1, &[0; 16]);
    assert!(matches!(
        decode_image_rgba(&tiff_bomb),
        Err(RasterError::InvalidDimensions { .. })
    ));

    // 3) GIF with invalid min_code_size (99) & truncated streams
    let mut bad_gif = b"GIF89a".to_vec();
    bad_gif.extend_from_slice(&[2, 0, 2, 0, 0x80, 0, 0]); // 2x2, 2-color GCT
    bad_gif.extend_from_slice(&[0, 0, 0, 255, 255, 255]);
    bad_gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0, 99, 0, 0x3B]);
    assert!(decode_gif(&bad_gif).is_err());

    // 4) Unrecognized magic & truncated files
    assert!(decode_image_rgba(b"NOT_AN_IMAGE").is_err());
    assert!(decode_bmp(b"BM123").is_err());
    assert!(decode_ico(&[0, 0, 1, 0, 255, 255]).is_err());
    assert!(decode_tiff(b"II\x2A\x00\xFF\xFF\xFF\xFF").is_err());
}

// ============================================================================
// 4. Ultra-Compact Binary Canvas2D Command Stream (H2C1) Tests
// ============================================================================

#[test]
fn canvas_stream_full_command_lossless_round_trip() {
    let mut tree = SceneLayerTree::new(2, 793.5, 1122.5);
    tree.revision = 42;

    let mut path = VectorPath::new();
    path.move_to(10.0, 20.0)
        .line_to(100.0, 20.0)
        .quad_to(110.0, 40.0, 100.0, 60.0)
        .cubic_to(80.0, 80.0, 40.0, 80.0, 10.0, 60.0)
        .close();

    let raw_png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nFAKE");

    let rich_decor = TextDecorations {
        underline: Some(UnderlineSpec {
            style: UnderlineStyle::Wave,
            color: Some(PaintColor::rgb(200, 0, 0)),
            position: UnderlinePosition::Bottom,
        }),
        strikeout: Some(StrikeoutSpec {
            style: StrikeoutStyle::Double,
            color: Some(PaintColor::rgb(50, 50, 50)),
        }),
        overline: Some(OverlineSpec {
            style: UnderlineStyle::Single,
            color: None,
        }),
        sym_marks: vec![SymMarkPosition {
            x: 12.0,
            y: 34.0,
            kind: SymMarkKind::DotAbove,
            size_px: 4.0,
            color: Some(PaintColor::BLACK),
        }],
        outline: TextOutlineStyle::Solid,
        outline_color: Some(PaintColor::WHITE),
        shadow: Some(TextShadow {
            kind: TextShadowKind::Drop,
            offset_x_px: 2.0,
            offset_y_px: 2.0,
            color: PaintColor::rgba(0, 0, 0, 128),
        }),
        emboss: EmbossMode::Emboss,
        rotated: Some(RotatedText {
            angle_deg: 15.0,
            pivot_x: 10.0,
            pivot_y: 20.0,
        }),
        ruby: Some(RubyRun {
            main_text: "漢字".to_string(),
            sub_text: "한자".to_string(),
            position: RubyPosition::Top,
            align: RubyAlign::Center,
            sub_font_size_px: 8.0,
            sub_x: 10.0,
            sub_y: 12.0,
            sub_width_px: 24.0,
        }),
        shade_color: Some(PaintColor::rgba(255, 255, 0, 128)),
    };

    let cmds = vec![
        PaintCommand::Save,
        PaintCommand::ConcatTransform(Transform2D::translate(12.0, 24.0)),
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect {
                rect: rect_px(0.0, 0.0, 200.0, 100.0),
                rx: 8.0,
                ry: 8.0,
            },
        },
        PaintCommand::PushOpacity {
            opacity: 0.75,
            blend_mode: BlendMode::Multiply,
            isolated: true,
        },
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 100.0, 50.0),
            brush: PaintBrush::LinearGradient {
                x0: 0.0,
                y0: 0.0,
                x1: 100.0,
                y1: 50.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                    GradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                ],
                spread: SpreadMode::Reflect,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 20.0, 20.0),
            brush: PaintBrush::HatchPattern {
                kind: HatchStyle::CrossDiagonal,
                fg: PaintColor::BLACK,
                bg: Some(PaintColor::WHITE),
                spacing_pt: 4.0,
                line_width_pt: 1.0,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 40.0, 40.0),
            brush: PaintBrush::RadialGradient {
                cx: 20.0,
                cy: 20.0,
                r: 20.0,
                fx: 15.0,
                fy: 15.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::WHITE),
                    GradientStop::new(1.0, PaintColor::BLACK),
                ],
                spread: SpreadMode::Repeat,
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 40.0, 40.0),
            brush: PaintBrush::ConicalGradient {
                cx: 20.0,
                cy: 20.0,
                start_angle: 0.5,
                stops: vec![GradientStop::new(0.0, PaintColor::BLACK)],
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 40.0, 40.0),
            brush: PaintBrush::SquareGradient {
                rect: rect_px(0.0, 0.0, 40.0, 40.0),
                stops: vec![GradientStop::new(0.5, PaintColor::rgb(100, 150, 200))],
            },
        },
        PaintCommand::FillRect {
            rect: rect_px(0.0, 0.0, 40.0, 40.0),
            brush: PaintBrush::ImagePattern {
                resource_id: ImageResourceId(9),
                mode: ImageFillMode::TileAll,
                opacity: 0.75,
                transform: Transform2D::scale(2.0, 2.0),
            },
        },
        PaintCommand::PushClip {
            shape: ClipShape::Rect(rect_px(1.0, 2.0, 30.0, 40.0)),
        },
        PaintCommand::PopClip,
        PaintCommand::PushClip {
            shape: ClipShape::VectorPath {
                path: path.clone(),
                fill_rule: FillRule::EvenOdd,
            },
        },
        PaintCommand::PopClip,
        PaintCommand::StrokeRect {
            rect: rect_px(5.0, 5.0, 90.0, 40.0),
            stroke: StrokeStyle {
                width: 2.0,
                dash_array: vec![4.0, 2.0],
                dash_offset: 1.0,
                cap: LineCap::Round,
                join: LineJoin::Bevel,
                miter_limit: 8.0,
            },
            color: PaintColor::BLACK,
        },
        PaintCommand::StrokeLine {
            x1: 0.0,
            y1: 0.0,
            x2: 100.0,
            y2: 0.0,
            stroke: StrokeStyle::solid(1.5),
            color: PaintColor::rgb(40, 40, 40),
            border_style: BorderLineStyle::DoubleWave,
        },
        PaintCommand::DrawEllipse {
            cx: 50.0,
            cy: 50.0,
            rx: 25.0,
            ry: 15.0,
            fill: Some(PaintBrush::Solid(PaintColor::rgba(0, 128, 255, 200))),
            stroke: Some((StrokeStyle::solid(1.0), PaintColor::BLACK)),
        },
        PaintCommand::FillPath {
            path: path.clone(),
            fill_rule: FillRule::EvenOdd,
            brush: PaintBrush::Solid(PaintColor::rgb(10, 200, 30)),
        },
        PaintCommand::StrokePath {
            path: path.clone(),
            stroke: StrokeStyle::solid(1.0),
            color: PaintColor::BLACK,
        },
        PaintCommand::DrawImage {
            rect: rect_px(20.0, 30.0, 64.0, 64.0),
            resource_id: ImageResourceId(7),
            source_crop: Some(rect_px(0.0, 0.0, 32.0, 32.0)),
            opacity: 0.5,
            effect: ImageEffectSpec {
                kind: ImageEffectKind::GrayScale,
                brightness: 15,
                contrast: -20,
                alpha: 240,
                watermark: true,
            },
        },
        PaintCommand::DrawInlineImage {
            rect: rect_px(100.0, 30.0, 32.0, 32.0),
            mime: "image/png".to_string(),
            data_base64: raw_png_b64.clone(),
            opacity: 1.0,
        },
        PaintCommand::DrawInlineImage {
            rect: rect_px(140.0, 30.0, 32.0, 32.0),
            mime: "image/png".to_string(),
            data_base64: raw_png_b64,
            opacity: 0.5,
        },
        PaintCommand::DrawText {
            x: 10.0,
            y: 40.0,
            text: "안녕하세요 HWP2X".to_string(),
            font_family: "Malgun Gothic".to_string(),
            font_resource_id: Some(FontResourceId(3)),
            font_size_px: 14.0,
            bold: true,
            italic: true,
            color: PaintColor::BLACK,
            width_px: 120.0,
            ratio_percent: 100,
            spacing_percent: -5,
            decorations: Box::new(rich_decor),
            source_id: Some(TextSourceId(99)),
            editor_only: false,
        },
        PaintCommand::DrawGlyphOutline {
            x: 5.0,
            y: 10.0,
            path,
            fill: Some(PaintColor::BLACK),
            stroke: None,
        },
        PaintCommand::TabLeader {
            x1: 20.0,
            x2: 180.0,
            baseline_y: 40.0,
            style: BorderLineStyle::Dot,
            color: PaintColor::BLACK,
            font_size_px: 12.0,
        },
        PaintCommand::TextControlMark {
            rect: rect_px(180.0, 30.0, 8.0, 12.0),
            kind: ControlMarkKind::ParaEnd,
            color: PaintColor::rgb(0, 100, 200),
        },
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect_px(10.0, 30.0, 100.0, 16.0),
            "https://example.com",
        )),
        PaintCommand::Annotation(LinkAnnotation::internal(
            rect_px(10.0, 50.0, 100.0, 16.0),
            4,
            0.0,
            120.0,
        )),
        PaintCommand::DebugBox {
            rect: rect_px(0.0, 0.0, 50.0, 20.0),
            label: "table#1".to_string(),
            is_table: true,
        },
        PaintCommand::PopOpacity,
        PaintCommand::PopClip,
        PaintCommand::Restore,
    ];

    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds.clone()));
    let encoded = encode_scene_to_binary_stream(&tree);

    assert_eq!(&encoded.bytes[..4], &CANVAS_STREAM_MAGIC);
    assert_eq!(encoded.stats.command_count, cmds.len());
    // Duplicate inline image was deduplicated to 1 entry in the image table!
    assert_eq!(encoded.stats.interned_images, 1);

    let decoded = decode_binary_stream(&encoded.bytes).unwrap();
    assert_eq!(decoded.version, CANVAS_STREAM_VERSION);
    assert!(!decoded.is_partial_frame);
    assert_eq!(decoded.page_index, 2);
    assert_eq!(decoded.revision, 42);
    assert_eq!(decoded.width_px, 793.5);
    assert_eq!(decoded.height_px, 1122.5);
    assert_eq!(decoded.commands, cmds);
}

#[test]
fn canvas_stream_compactness_beats_json_significantly() {
    let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
    let mut cmds = Vec::new();
    for i in 0..120 {
        let y = 40.0 + (i as f64) * 8.0;
        cmds.push(PaintCommand::FillRect {
            rect: rect_px(36.0, y, 720.0, 7.0),
            brush: PaintBrush::Solid(PaintColor::rgb(245, 245, 245)),
        });
        cmds.push(PaintCommand::DrawText {
            x: 40.0,
            y: y + 6.0,
            text: format!("문단 줄 번호 {i}"),
            font_family: "Malgun Gothic".to_string(),
            font_resource_id: None,
            font_size_px: 10.0,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            width_px: 160.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::default(),
            source_id: None,
            editor_only: false,
        });
    }
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

    let encoded = encode_scene_to_binary_stream(&tree);
    assert_eq!(encoded.stats.command_count, 240);
    // "Malgun Gothic" interned once + 120 unique line strings = 121 interned strings
    assert_eq!(encoded.stats.interned_strings, 121);
    assert!(
        encoded.stats.compression_ratio >= 3.0,
        "expected >= 3.0x compactness vs JSON, got {:.2}x (bin={}B, json={}B)",
        encoded.stats.compression_ratio,
        encoded.stats.binary_bytes,
        encoded.stats.json_bytes
    );

    let decoded = decode_binary_stream(&encoded.bytes).unwrap();
    assert_eq!(decoded.commands.len(), 240);
}

#[test]
fn canvas_stream_dirty_tiles_and_glyph_atlas_deltas_round_trip() {
    // Frame 1: two rects in separate 256x256 tiles (tile (0,0) and tile (2,2))
    let mut tree_v1 = SceneLayerTree::new(0, 768.0, 768.0);
    tree_v1.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 40.0, 40.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        },
    );
    tree_v1.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(600.0, 600.0, 50.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
        },
    );

    // Frame 2: only bottom-right rect changes color -> only tile (2,2) dirty!
    let mut tree_v2 = SceneLayerTree::new(0, 768.0, 768.0);
    tree_v2.revision = 2;
    tree_v2.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(10.0, 10.0, 40.0, 40.0),
            brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
        },
    );
    tree_v2.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect_px(600.0, 600.0, 50.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0, 200, 0)),
        },
    );

    let grid_v1 = TileGrid::from_scene_tree(&tree_v1, 96.0);
    let grid_v2 = TileGrid::from_scene_tree(&tree_v2, 96.0);
    let dirty = diff_grids(&grid_v1, &grid_v2);
    assert_eq!(dirty.tile_coords, vec![(2, 2)]);

    // Populate source GlyphAtlas and extract deltas
    let mut src_atlas = GlyphAtlas::new(128, 128);
    let k1 = GlyphAtlasKey::new(1, 42, 48, 0, 0, 0);
    let bitmap = vec![255u8, 128, 64, 32, 16, 200];
    src_atlas.insert(k1, 3, 2, -1, 10, &bitmap).unwrap();
    let deltas = extract_glyph_atlas_deltas(&src_atlas, &[k1]);
    assert_eq!(deltas.len(), 1);

    let encoded = encode_dirty_tiles_to_binary_stream(&tree_v2, &dirty, 96.0, &deltas);
    assert_eq!(encoded.stats.command_count, 1); // Only the 1 dirty command replayed!
    assert_eq!(encoded.stats.dirty_tile_count, 1);
    assert_eq!(encoded.stats.glyph_delta_count, 1);

    let decoded = decode_binary_stream(&encoded.bytes).unwrap();
    assert!(decoded.is_partial_frame);
    assert_eq!(decoded.dirty_tile_coords, vec![(2, 2)]);
    assert_eq!(decoded.commands.len(), 1);
    assert_eq!(decoded.glyph_deltas, deltas);

    // Apply decoded glyph deltas to a fresh client-side GlyphAtlas and verify exact pixels
    let mut dst_atlas = GlyphAtlas::new(128, 128);
    let applied = apply_glyph_atlas_deltas(&mut dst_atlas, &decoded.glyph_deltas);
    assert_eq!(applied, 1);
    let entry = dst_atlas.peek(k1).unwrap();
    assert_eq!(entry.w, 3);
    assert_eq!(entry.h, 2);
    assert_eq!(dst_atlas.glyph_alpha(&entry, 0, 0), 255);
    assert_eq!(dst_atlas.glyph_alpha(&entry, 2, 1), 200);
}

#[test]
fn canvas_stream_rejects_corrupted_and_truncated_streams() {
    assert!(decode_binary_stream(b"BAD!").is_err());
    let tree = SceneLayerTree::new(0, 100.0, 100.0);
    let mut bytes = encode_scene_to_binary_stream(&tree).bytes;
    // Corrupt version
    bytes[4] = 99;
    assert!(decode_binary_stream(&bytes).is_err());
    // Truncated stream
    let valid = encode_scene_to_binary_stream(&tree).bytes;
    assert!(decode_binary_stream(&valid[..valid.len() - 1]).is_err());
}

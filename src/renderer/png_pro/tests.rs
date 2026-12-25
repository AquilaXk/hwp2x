//! Unit test suite for `renderer::png_pro` (18 tests).
//!
//! Covers:
//! 1. Tile-binning pixel-exact equivalence vs full-frame `SoftwareRasterizer` across tiles, clips,
//!    opacity layers, transforms, gradients, and strokes.
//! 2. Non-multiple tile dimensions (`17×19`, `300×275`, `513×513`).
//! 3. Incremental dirty-tile updates reusing clean tiles and invalidating on geometry changes.
//! 4. IEC 61966-2-1 256/4096 sRGB ↔ linear LUT monotonicity & round-trip.
//! 5. 5-tap LCD FIR color-fringe filter (`[0x10, 0x40, 0x60, 0x40, 0x10] / 256`) impulse/DC properties.
//! 6. Horizontal RGB vs BGR and vertical V-RGB LCD subpixel glyph rasterization & linear blending.
//! 7. 2×/4× Box and Mitchell-Netravali supersample downsampling in linear light.
//! 8. All 5 RFC 2083 PNG scanline filters (`None`, `Sub`, `Up`, `Average`, `Paeth`) + Adaptive min-SAD
//!    cross-verified against both `decode_png_pro` and `crate::paint::raster_pro::decode_png`.
//! 9. Adam7 7-pass progressive interlacing across edge-case dimensions (`1×1`..`64×48`).
//! 10. `pHYs` DPI chunk math (96/150/300/600 DPI), `sRGB`, `gAMA`, `tEXt`, and UTF-8 `iTXt` metadata.
//! 11. Auto-PLTE indexed quantization (`<= 256` colors, opaque & `tRNS`) + forced median-cut quantization.
//! 12. WebP Lossless (`VP8L`) lossless round-trip (solid, gradients, alpha, noise, 1×1, odd RIFF padding,
//!     SubtractGreen, 14-mode Predictor, Color Cache, LZ77).
//! 13. PNM (`P5`/`P6`/`P7`/`P3`) fast debug export & parse.
//! 14. End-to-end `render_scene_to_png_pro` and `PngProSession` incremental pipeline.

use super::*;
use crate::paint::raster_pro::decode_png;
use crate::paint::{
    BlendMode, ClipShape, FillRule, GradientStop, LayerNode, PaintBrush, PaintColor, PaintCommand,
    PaintPlane, SceneLayerTree, SpreadMode, StrokeStyle, Transform2D, VectorPath,
};
use crate::renderer::raster_2d::{SoftwareRasterizer, premultiply_rgba, unpack_premul};
use crate::units::RectPx;

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn build_rich_multi_tile_scene(width: f64, height: f64) -> SceneLayerTree {
    let mut tree = SceneLayerTree::new(0, width, height);

    // Background gradient spanning across multiple 256×256 tile boundaries.
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: rect(12.0, 14.0, width - 24.0, height - 28.0),
            brush: PaintBrush::LinearGradient {
                x0: 0.0,
                y0: 0.0,
                x1: width,
                y1: height,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb(245, 248, 255)),
                    GradientStop::new(0.5, PaintColor::rgb(210, 230, 248)),
                    GradientStop::new(1.0, PaintColor::rgb(252, 236, 224)),
                ],
                spread: SpreadMode::Pad,
            },
        },
    );

    // Rotated semi-transparent group crossing x=256 and y=256 tile edges.
    let mut star = VectorPath::new();
    star.move_to(256.0, 180.0)
        .line_to(295.0, 290.0)
        .line_to(200.0, 225.0)
        .line_to(312.0, 225.0)
        .line_to(217.0, 290.0)
        .close();

    tree.push_node(
        PaintPlane::FlowContent,
        LayerNode::Group {
            transform: Some(Transform2D::rotate_around(0.22, 256.0, 256.0)),
            clip: Some(ClipShape::RoundedRect {
                rect: rect(160.0, 160.0, 200.0, 200.0),
                rx: 18.0,
                ry: 18.0,
            }),
            opacity: 0.72,
            blend_mode: BlendMode::Multiply,
            isolation: true,
            metadata: None,
            children: vec![LayerNode::leaf(vec![
                PaintCommand::FillPath {
                    path: star,
                    fill_rule: FillRule::EvenOdd,
                    brush: PaintBrush::Solid(PaintColor::rgba(220, 48, 84, 230)),
                },
                PaintCommand::DrawEllipse {
                    cx: 260.0,
                    cy: 252.0,
                    rx: 64.0,
                    ry: 38.0,
                    fill: Some(PaintBrush::Solid(PaintColor::rgba(32, 110, 210, 170))),
                    stroke: Some((StrokeStyle::solid(3.5), PaintColor::rgb(16, 40, 96))),
                },
            ])],
        },
    );

    // Crisp stroked border spanning all quadrants.
    tree.push_command(
        PaintPlane::FloatOverlay,
        PaintCommand::StrokeRect {
            rect: rect(24.0, 24.0, width - 48.0, height - 48.0),
            stroke: StrokeStyle::solid(2.5),
            color: PaintColor::rgb(40, 60, 80),
        },
    );

    tree
}

fn reference_full_frame_pixels(
    tree: &SceneLayerTree,
    width: u32,
    height: u32,
    scale: f64,
    bg: PaintColor,
) -> Vec<u32> {
    let mut full = SoftwareRasterizer::new_with_color(width, height, bg);
    full.set_transform(Transform2D::scale(scale, scale));
    full.render_scene_tree(tree);
    full.pixels_premul().to_vec()
}

/// Test 1: Tile-binning parallel rasterization matches full-frame SoftwareRasterizer pixel-for-pixel.
#[test]
fn test_tile_binning_equivalence_vs_full_frame() {
    let tree = build_rich_multi_tile_scene(600.0, 560.0);
    let bg = PaintColor::WHITE;
    let scale = 1.0;

    let mut cfg = TileRasterConfig::for_scene(&tree, scale, bg);
    cfg.enable_parallel = true;
    cfg.max_threads = Some(4);

    let (tiled_px, sched_stats, binned) = rasterize_scene_tiled(&tree, None, &cfg);
    let ref_px = reference_full_frame_pixels(&tree, cfg.width, cfg.height, scale, bg);

    assert_eq!(binned.cols, 3);
    assert_eq!(binned.rows, 3);
    assert_eq!(tiled_px.len(), ref_px.len());
    assert!(sched_stats.tiles_executed >= 4);

    let s_tiled = RasterSurface::from_premul(cfg.width, cfg.height, 96.0, tiled_px).unwrap();
    let s_ref = RasterSurface::from_premul(cfg.width, cfg.height, 96.0, ref_px).unwrap();
    assert_eq!(
        s_tiled.max_channel_diff(&s_ref),
        Some(0),
        "tile-binned rasterization must match full-frame SoftwareRasterizer identically"
    );
}

/// Test 2: Non-multiple tile dimensions (`17×19`, `300×275`, `513×513`) match full-frame exactly.
#[test]
fn test_tile_binning_non_multiple_dimensions() {
    for &(w, h) in &[(17.0, 19.0), (300.0, 275.0), (513.0, 513.0)] {
        let mut tree = SceneLayerTree::new(0, w, h);
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: rect(3.25, 4.5, (w - 6.5).max(1.0), (h - 9.0).max(1.0)),
                brush: PaintBrush::Solid(PaintColor::rgba(45, 130, 200, 210)),
            },
        );
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawEllipse {
                cx: w * 0.5,
                cy: h * 0.5,
                rx: (w * 0.35).max(2.0),
                ry: (h * 0.35).max(2.0),
                fill: Some(PaintBrush::Solid(PaintColor::rgba(235, 90, 40, 180))),
                stroke: Some((StrokeStyle::solid(1.75), PaintColor::BLACK)),
            },
        );

        let cfg = TileRasterConfig::for_scene(&tree, 1.0, PaintColor::WHITE);
        let (tiled_px, _, _) = rasterize_scene_tiled(&tree, None, &cfg);
        let ref_px =
            reference_full_frame_pixels(&tree, cfg.width, cfg.height, 1.0, PaintColor::WHITE);
        assert_eq!(tiled_px, ref_px, "exact pixel parity failed for {w}x{h}");
    }
}

/// Test 3: Incremental dirty-tile cache only re-renders mutated tiles and preserves clean tiles.
#[test]
fn test_incremental_dirty_tile_update_reuses_clean_tiles() {
    let mut tree = SceneLayerTree::new(0, 600.0, 600.0);
    // Static shape in tile (0, 0).
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(20.0, 20.0, 80.0, 80.0),
            brush: PaintBrush::Solid(PaintColor::rgb(20, 80, 160)),
        },
    );
    // Shape in tile (2, 2) (pixels 512..600 × 512..600).
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(530.0, 530.0, 50.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(200, 40, 40)),
        },
    );

    let cfg = TileRasterConfig::for_scene(&tree, 1.0, PaintColor::WHITE);
    let mut cache = IncrementalTileCache::new();

    let rep1 = cache.update(&tree, None, &cfg);
    assert!(rep1.full_invalidation);
    assert_eq!(rep1.total_tiles, 9);
    assert_eq!(rep1.dirty_tiles, 9);
    assert_eq!(rep1.reused_tiles, 0);

    // Mutate only the shape inside tile (2, 2).
    let mut tree2 = SceneLayerTree::new(0, 600.0, 600.0);
    tree2.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(20.0, 20.0, 80.0, 80.0),
            brush: PaintBrush::Solid(PaintColor::rgb(20, 80, 160)),
        },
    );
    tree2.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(530.0, 530.0, 50.0, 50.0),
            brush: PaintBrush::Solid(PaintColor::rgb(30, 180, 70)),
        },
    );

    let rep2 = cache.update(&tree2, None, &cfg);
    assert!(!rep2.full_invalidation);
    assert_eq!(rep2.dirty_tiles, 1, "only tile (2,2) should be dirty");
    assert_eq!(rep2.reused_tiles, 8, "all 8 unchanged tiles must be reused");
    assert!(rep2.dirty_mask.is_dirty(2, 2));
    assert!(!rep2.dirty_mask.is_dirty(0, 0));

    let inc_frame = cache.compose_full_frame();
    let ref_frame = reference_full_frame_pixels(&tree2, 600, 600, 1.0, PaintColor::WHITE);
    assert_eq!(inc_frame, ref_frame);
}

/// Test 4: Geometry or background change triggers clean full invalidation in IncrementalTileCache.
#[test]
fn test_incremental_geometry_change_triggers_full_invalidation() {
    let mut tree = SceneLayerTree::new(0, 300.0, 300.0);
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(10.0, 10.0, 60.0, 60.0),
            brush: PaintBrush::Solid(PaintColor::rgb(120, 30, 200)),
        },
    );
    let mut cache = IncrementalTileCache::new();
    let cfg1 = TileRasterConfig::for_scene(&tree, 1.0, PaintColor::WHITE);
    let r1 = cache.update(&tree, None, &cfg1);
    assert_eq!(r1.total_tiles, 4);

    // Same tree, no changes -> 0 dirty tiles.
    let r_same = cache.update(&tree, None, &cfg1);
    assert!(!r_same.full_invalidation);
    assert_eq!(r_same.dirty_tiles, 0);
    assert_eq!(r_same.reused_tiles, 4);

    // Change scale (2×) -> full invalidation and larger grid.
    let cfg2 = TileRasterConfig::for_scene(&tree, 2.0, PaintColor::WHITE);
    let r2 = cache.update(&tree, None, &cfg2);
    assert!(r2.full_invalidation);
    assert_eq!(r2.total_tiles, 9);
    assert_eq!(cache.width(), 600);
    assert_eq!(cache.height(), 600);
}

/// Test 5: 256-entry sRGB -> 12-bit linear and 4096-entry linear -> sRGB LUTs are monotonic & exact.
#[test]
fn test_srgb_linear_lut_roundtrip_and_monotonicity() {
    let luts = srgb_linear_luts();
    assert_eq!(luts.srgb_to_lin(0), 0);
    assert_eq!(luts.srgb_to_lin(255), LINEAR_LUT_MAX);
    assert_eq!(luts.lin_to_srgb(0), 0);
    assert_eq!(luts.lin_to_srgb(LINEAR_LUT_MAX), 255);

    // Monotonicity checks.
    for v in 1..=255u8 {
        assert!(luts.srgb_to_lin(v) >= luts.srgb_to_lin(v - 1));
    }
    for v in 1..LINEAR_LUT_LEN {
        assert!(luts.linear_to_srgb_4096[v] >= luts.linear_to_srgb_4096[v - 1]);
    }

    // Round-trip every 8-bit sRGB value through 12-bit linear and back (max error <= 1 LSB).
    for v in 0..=255u8 {
        let lin = luts.srgb_to_lin(v);
        let back = luts.lin_to_srgb(lin);
        assert!(
            v.abs_diff(back) <= 1,
            "sRGB roundtrip error too large at {v}: lin={lin}, back={back}"
        );
    }

    // Mid-gray sRGB 186 (~0.73) is ~0.5 linear light (gamma ~2.2).
    let mid_lin = luts.srgb_to_lin(186);
    assert!(
        (1950..=2150).contains(&mid_lin),
        "sRGB 186 should map near 0.5 linear (~2048), got {mid_lin}"
    );
}

/// Test 6: 5-tap LCD FIR filter `[0x10, 0x40, 0x60, 0x40, 0x10] / 256` preserves DC & symmetry.
#[test]
fn test_lcd_five_tap_fir_filter_energy_conservation() {
    let kernel = LcdFilterKernel::default_balanced();
    assert_eq!(kernel.weights, [0x10, 0x40, 0x60, 0x40, 0x10]);
    assert_eq!(kernel.denom, 256);

    // Impulse response on a single 255 subpixel at center (x = 4 in width 9).
    let mut impulse = vec![0u8; 9];
    impulse[4] = 255;
    let out = apply_fir5_horizontal(&impulse, 9, 1, kernel);
    assert_eq!(out[2], 16); // 255 * 16 / 256 rounded = 16
    assert_eq!(out[3], 64); // 255 * 64 / 256 rounded = 64
    assert_eq!(out[4], 96); // 255 * 96 / 256 rounded = 96
    assert_eq!(out[5], 64);
    assert_eq!(out[6], 16);
    // Exact symmetry around center tap.
    assert_eq!(out[2], out[6]);
    assert_eq!(out[3], out[5]);

    // Constant interior field (DC conservation): interior samples remain exactly 200.
    let constant = vec![200u8; 15];
    let dc_out = apply_fir5_horizontal(&constant, 15, 1, kernel);
    for &sample in &dc_out[2..13] {
        assert_eq!(sample, 200);
    }

    // Vertical FIR symmetry on a 1×9 column.
    let v_out = apply_fir5_vertical(&impulse, 1, 9, kernel);
    assert_eq!(v_out, out);
}

/// Test 7: Horizontal RGB vs BGR and vertical V-RGB subpixel glyph rasterization & linear compositing.
#[test]
fn test_subpixel_rgb_vs_bgr_and_vertical_lcd_blending() {
    // Thin vertical glyph stem positioned at fractional x = 5.33 (covers 1.33 px wide).
    let stem = VectorPath::from_rect(5.33, 2.0, 1.33, 12.0);
    let xform = Transform2D::identity();

    let mut rast_rgb =
        SubpixelGlyphRasterizer::new(SubpixelLayout::RgbHorizontal, LcdFilterKernel::default());
    let mut rast_bgr =
        SubpixelGlyphRasterizer::new(SubpixelLayout::BgrHorizontal, LcdFilterKernel::default());
    let mut rast_vrgb =
        SubpixelGlyphRasterizer::new(SubpixelLayout::RgbVertical, LcdFilterKernel::default());

    let bmp_rgb = rast_rgb.rasterize_glyph(&stem, FillRule::NonZero, &xform, None);
    let bmp_bgr = rast_bgr.rasterize_glyph(&stem, FillRule::NonZero, &xform, None);
    let bmp_vrgb = rast_vrgb.rasterize_glyph(&stem, FillRule::NonZero, &xform, None);

    assert!(!bmp_rgb.is_empty());
    assert_eq!(bmp_rgb.width, bmp_bgr.width);
    assert_eq!(bmp_rgb.height, bmp_bgr.height);
    assert!(!bmp_vrgb.is_empty());

    // RGB vs BGR must have mirrored R and B subpixel coverages while G stays identical.
    let mut found_asymmetry = false;
    for (c_rgb, c_bgr) in bmp_rgb.rgb_coverage.iter().zip(bmp_bgr.rgb_coverage.iter()) {
        assert_eq!(c_rgb[0], c_bgr[2], "RGB.r must equal BGR.b");
        assert_eq!(c_rgb[1], c_bgr[1], "RGB.g must equal BGR.g");
        assert_eq!(c_rgb[2], c_bgr[0], "RGB.b must equal BGR.r");
        if c_rgb[0] != c_rgb[2] {
            found_asymmetry = true;
        }
    }
    assert!(
        found_asymmetry,
        "fractional stem edge must exhibit distinct R vs B subpixel coverage"
    );

    // Composite black glyph onto opaque white AND onto translucent background, verifying premul invariants.
    let mut opaque_buf = vec![premultiply_rgba(255, 255, 255, 255); 24 * 24];
    let touched = composite_subpixel_glyph_linear(
        &mut opaque_buf,
        24,
        24,
        &bmp_rgb,
        PaintColor::BLACK,
        crate::renderer::raster_2d::ScissorRect::full(24, 24),
        None,
        srgb_linear_luts(),
    );
    assert!(touched > 0);

    let mut trans_buf = vec![premultiply_rgba(100, 150, 200, 128); 24 * 24];
    composite_subpixel_glyph_linear(
        &mut trans_buf,
        24,
        24,
        &bmp_rgb,
        PaintColor::rgba(10, 20, 30, 220),
        crate::renderer::raster_2d::ScissorRect::full(24, 24),
        None,
        srgb_linear_luts(),
    );
    for &p in &trans_buf {
        let (r, g, b, a) = unpack_premul(p);
        assert!(
            r <= a && g <= a && b <= a,
            "premultiplied invariant violated"
        );
    }
}

/// Test 8: 2× and 4× supersample downsampling with Box and Mitchell-Netravali in linear light.
#[test]
fn test_supersample_2x_and_4x_box_and_mitchell_downsampling() {
    // Solid color field must remain invariant under both Box and Mitchell (2× and 4×).
    let solid_px = premultiply_rgba(120, 180, 60, 255);
    let buf_4x = vec![solid_px; 32 * 32];
    for &factor in &[SupersampleFactor::X2, SupersampleFactor::X4] {
        for &filter in &[DownsampleFilter::Box, DownsampleFilter::Mitchell] {
            let (dw, dh, out) = downsample_premul_buffer(&buf_4x, 32, 32, factor, filter, true);
            assert_eq!(dw, 32 / factor.factor());
            assert_eq!(dh, 32 / factor.factor());
            for &p in &out {
                let (r, g, b, a) = unpack_premul(p);
                assert!(r.abs_diff(120) <= 1);
                assert!(g.abs_diff(180) <= 1);
                assert!(b.abs_diff(60) <= 1);
                assert_eq!(a, 255);
            }
        }
    }

    // Half-black / half-white 2×2 checkerboard in linear light should average to ~186 sRGB (not 128!).
    let mut checker = vec![0u32; 8 * 8];
    let black = premultiply_rgba(0, 0, 0, 255);
    let white = premultiply_rgba(255, 255, 255, 255);
    for y in 0..8 {
        for x in 0..8 {
            checker[y * 8 + x] = if (x + y).is_multiple_of(2) {
                white
            } else {
                black
            };
        }
    }
    let (dw, dh, lin_box) = downsample_premul_buffer(
        &checker,
        8,
        8,
        SupersampleFactor::X2,
        DownsampleFilter::Box,
        true,
    );
    assert_eq!((dw, dh), (4, 4));
    let (r_lin, _, _, a_lin) = unpack_premul(lin_box[0]);
    assert_eq!(a_lin, 255);
    assert!(
        (184..=190).contains(&r_lin),
        "linear-light 50% mix of black & white should be ~187 sRGB, got {r_lin}"
    );
}

/// Test 9: All 5 RFC 2083 PNG scanline filters + Adaptive round-trip identically through both decoders.
#[test]
fn test_png_all_five_scanline_filters_roundtrip() {
    let w = 47u32;
    let h = 39u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 5 + y * 3) & 0xFF) as u8;
            let g = ((x * 2 + y * 7) & 0xFF) as u8;
            let b = ((x ^ (y * 11)) & 0xFF) as u8;
            let a = if (x + y).is_multiple_of(5) { 180 } else { 255 };
            rgba.extend_from_slice(&[r, g, b, a]);
        }
    }

    let strategies = [
        PngFilterStrategy::Fixed(PngFilterType::None),
        PngFilterStrategy::Fixed(PngFilterType::Sub),
        PngFilterStrategy::Fixed(PngFilterType::Up),
        PngFilterStrategy::Fixed(PngFilterType::Average),
        PngFilterStrategy::Fixed(PngFilterType::Paeth),
        PngFilterStrategy::Adaptive,
    ];

    for strategy in strategies {
        let opts = PngEncodeOptions {
            color_mode: PngColorMode::ForceRgba,
            filter_strategy: strategy,
            ..PngEncodeOptions::default()
        };
        let (png_bytes, report) = encode_png_pro(&rgba, w, h, &opts).unwrap();
        assert_eq!(report.color_type, PngColorType::Rgba);

        if let PngFilterStrategy::Fixed(ft) = strategy {
            assert_eq!(report.filter_counts[ft.index()], h as usize);
        }

        // Cross-verify with our pure-Rust RFC 2083 decoder AND the `png` crate decoder.
        let decoded_ours = decode_png_pro(&png_bytes).unwrap();
        assert_eq!(decoded_ours.width, w);
        assert_eq!(decoded_ours.height, h);
        assert_eq!(
            decoded_ours.rgba8, rgba,
            "decode_png_pro mismatch for {strategy:?}"
        );

        let decoded_ref = decode_png(&png_bytes).unwrap();
        assert_eq!(decoded_ref.width, w);
        assert_eq!(decoded_ref.height, h);
        assert_eq!(
            decoded_ref.data, rgba,
            "reference png crate mismatch for {strategy:?}"
        );
    }
}

/// Test 10: Adaptive min-SAD filter heuristic outperforms Filter::None on smooth 2D gradients.
#[test]
fn test_png_adaptive_filter_beats_none_on_smooth_gradient() {
    let w = 128u32;
    let h = 128u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = (x * 2).min(255) as u8;
            let g = (y * 2).min(255) as u8;
            let b = ((x + y) & 0xFF) as u8;
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }

    let opts_none = PngEncodeOptions {
        color_mode: PngColorMode::ForceRgb,
        filter_strategy: PngFilterStrategy::Fixed(PngFilterType::None),
        ..PngEncodeOptions::default()
    };
    let opts_adaptive = PngEncodeOptions {
        color_mode: PngColorMode::ForceRgb,
        filter_strategy: PngFilterStrategy::Adaptive,
        ..PngEncodeOptions::default()
    };

    let (bytes_none, _) = encode_png_pro(&rgba, w, h, &opts_none).unwrap();
    let (bytes_adaptive, rep_adapt) = encode_png_pro(&rgba, w, h, &opts_adaptive).unwrap();

    assert!(
        bytes_adaptive.len() < bytes_none.len(),
        "adaptive filter ({}) should compress better than None ({}) on smooth gradient",
        bytes_adaptive.len(),
        bytes_none.len()
    );
    // Adaptive heuristic should choose predictive filters (Sub/Up/Average/Paeth) over None.
    let predictive_rows = rep_adapt.filter_counts[1]
        + rep_adapt.filter_counts[2]
        + rep_adapt.filter_counts[3]
        + rep_adapt.filter_counts[4];
    assert!(predictive_rows > 100);
}

/// Test 11: Adam7 7-pass progressive interlacing across small, odd, and full-block dimensions.
#[test]
fn test_png_adam7_interlacing_various_dimensions() {
    let dims = [(1u32, 1u32), (3, 5), (7, 7), (8, 8), (13, 19), (64, 48)];
    for &(w, h) in &dims {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    ((x * 37 + y * 13) & 0xFF) as u8,
                    ((x * 11 + y * 29) & 0xFF) as u8,
                    (((x * 53) ^ (y * 17)) & 0xFF) as u8,
                    255,
                ]);
            }
        }
        let opts = PngEncodeOptions {
            color_mode: PngColorMode::Auto,
            filter_strategy: PngFilterStrategy::Adaptive,
            interlace_adam7: true,
            ..PngEncodeOptions::default()
        };
        let (png_bytes, report) = encode_png_pro(&rgba, w, h, &opts).unwrap();
        assert!(report.adam7_interlaced);

        let dec_ours = decode_png_pro(&png_bytes).unwrap();
        assert!(dec_ours.interlaced_adam7);
        assert_eq!(
            dec_ours.rgba8, rgba,
            "Adam7 decode_png_pro mismatch at {w}x{h}"
        );

        let dec_ref = decode_png(&png_bytes).unwrap();
        assert_eq!(
            dec_ref.data, rgba,
            "Adam7 reference png crate mismatch at {w}x{h}"
        );
    }
}

/// Test 12: Exact `pHYs` DPI math (96/150/300/600), `sRGB`, `gAMA`, `tEXt`, `iTXt`, and CRC32 check.
#[test]
fn test_png_phys_dpi_srgb_gama_and_text_metadata_chunks() {
    // IEEE 802.3 CRC32 standard test vector.
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

    // Exact DPI -> pixels-per-meter conversion.
    assert_eq!(dpi_to_pixels_per_meter(96.0), 3780);
    assert_eq!(dpi_to_pixels_per_meter(150.0), 5906);
    assert_eq!(dpi_to_pixels_per_meter(300.0), 11811);
    assert_eq!(dpi_to_pixels_per_meter(600.0), 23622);
    assert!((pixels_per_meter_to_dpi(11811) - 300.0).abs() < 0.05);

    let rgba = vec![
        255, 0, 128, 255, 0, 255, 64, 255, 32, 64, 255, 255, 0, 0, 0, 255,
    ];
    let opts = PngEncodeOptions {
        dpi_x: Some(300.0),
        dpi_y: Some(300.0),
        emit_srgb: true,
        srgb_intent: SrgbIntent::RelativeColorimetric,
        emit_gamma: true,
        gamma_x100000: PNG_SRGB_GAMMA_X100000,
        text_chunks: vec![
            PngTextChunk::text("Software", "hwp2x png_pro"),
            PngTextChunk::utf8_localized("Title", "ko", "제목", "한글 문서 렌더링 테스트"),
        ],
        ..PngEncodeOptions::default()
    };

    let (png_bytes, report) = encode_png_pro(&rgba, 2, 2, &opts).unwrap();
    assert_eq!(report.phys_ppu_x, Some(11811));
    assert_eq!(report.phys_ppu_y, Some(11811));

    let dec = decode_png_pro(&png_bytes).unwrap();
    assert_eq!(dec.srgb_intent, Some(SrgbIntent::RelativeColorimetric));
    assert_eq!(dec.gamma_x100000, Some(45455));
    assert_eq!(dec.phys_ppu_x, Some(11811));
    assert_eq!(dec.phys_ppu_y, Some(11811));
    assert_eq!(dec.phys_unit, Some(1));
    assert_eq!(dec.text_chunks.len(), 2);
    assert_eq!(
        dec.text_chunks[0],
        PngTextChunk::text("Software", "hwp2x png_pro")
    );
    assert_eq!(
        dec.text_chunks[1],
        PngTextChunk::utf8_localized("Title", "ko", "제목", "한글 문서 렌더링 테스트")
    );
    assert_eq!(dec.chunk_types.first(), Some(b"IHDR"));
    assert_eq!(dec.chunk_types.last(), Some(b"IEND"));
}

/// Test 13: Auto-PLTE indexed quantization (`<= 256` colors, opaque & `tRNS`) + forced median-cut.
#[test]
fn test_png_auto_plte_indexed_quantization_and_trns() {
    // 16 distinct semi-transparent + opaque palette colors.
    let mut palette_img = Vec::with_capacity(16 * 16 * 4);
    for y in 0..16u8 {
        for x in 0..16u8 {
            let idx = (x + y) % 16;
            let a = if idx < 4 { 80 + idx * 40 } else { 255 };
            palette_img.extend_from_slice(&[idx * 16, 255 - idx * 15, idx.wrapping_mul(37), a]);
        }
    }
    let opts = PngEncodeOptions::default();
    let (png_bytes, report) = encode_png_pro(&palette_img, 16, 16, &opts).unwrap();
    assert_eq!(report.color_type, PngColorType::Indexed);
    assert_eq!(report.palette_entries, 16);
    assert!(report.has_trns);

    let dec_ours = decode_png_pro(&png_bytes).unwrap();
    assert_eq!(dec_ours.rgba8, palette_img);
    let dec_ref = decode_png(&png_bytes).unwrap();
    assert_eq!(dec_ref.data, palette_img);

    // >256 unique colors with ForceIndexed triggers median-cut down to <= 256 palette entries.
    let mut rich = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32u32 {
        for x in 0..32u32 {
            rich.extend_from_slice(&[(x * 8) as u8, (y * 8) as u8, ((x + y) * 4) as u8, 255]);
        }
    }
    let quant_opts = PngEncodeOptions {
        color_mode: PngColorMode::ForceIndexed,
        ..PngEncodeOptions::default()
    };
    let (q_bytes, q_rep) = encode_png_pro(&rich, 32, 32, &quant_opts).unwrap();
    assert_eq!(q_rep.color_type, PngColorType::Indexed);
    assert!(q_rep.palette_entries <= 256 && q_rep.palette_entries >= 64);
    let q_dec = decode_png(&q_bytes).unwrap();
    assert_eq!(q_dec.data.len(), rich.len());
}

/// Test 14: WebP Lossless (`VP8L`) round-trip on solid colors, gradients, and alpha gradients.
#[test]
fn test_webp_vp8l_lossless_roundtrip_solid_and_gradient() {
    let w = 48u32;
    let h = 36u32;
    let mut grad = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            grad.extend_from_slice(&[
                (x * 5) as u8,
                (y * 7) as u8,
                ((x * 3 + y * 4) & 0xFF) as u8,
                (128 + ((x + y) % 128)) as u8,
            ]);
        }
    }

    let cfg = WebpLosslessConfig::default();
    let (webp_bytes, rep) = encode_webp_lossless(&grad, w, h, &cfg).unwrap();
    assert_eq!(&webp_bytes[0..4], b"RIFF");
    assert_eq!(&webp_bytes[8..12], b"WEBP");
    assert_eq!(&webp_bytes[12..16], b"VP8L");
    assert!(rep.alpha_used);
    assert!(rep.subtract_green);
    assert!(rep.predictor_used);

    let decoded = decode_webp_lossless(&webp_bytes).unwrap();
    assert_eq!(decoded.width, w);
    assert_eq!(decoded.height, h);
    assert!(decoded.alpha_used);
    assert_eq!(
        decoded.rgba8, grad,
        "VP8L gradient round-trip must be bit-exact"
    );
}

/// Test 15: WebP Lossless (`VP8L`) edge cases: 1×1, odd dimensions, checkerboard, high-entropy noise.
#[test]
fn test_webp_vp8l_lossless_roundtrip_complex_and_edge_cases() {
    // 1×1 single translucent pixel.
    let single = vec![42u8, 128, 250, 199];
    let (b1, _) = encode_webp_lossless(&single, 1, 1, &WebpLosslessConfig::default()).unwrap();
    assert!(
        b1.len().is_multiple_of(2),
        "RIFF container must be even-byte padded"
    );
    let d1 = decode_webp_lossless(&b1).unwrap();
    assert_eq!(d1.rgba8, single);

    // 17×13 deterministic pseudo-random high-entropy RGBA texture (exercises full normal Huffman trees).
    let w = 17u32;
    let h = 13u32;
    let mut noise = Vec::with_capacity((w * h * 4) as usize);
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    for _ in 0..(w * h) {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        noise.push(((state >> 56) & 0xFF) as u8);
        noise.push(((state >> 48) & 0xFF) as u8);
        noise.push(((state >> 40) & 0xFF) as u8);
        noise.push(((state >> 32) & 0xFF) as u8);
    }

    // Verify with both Predictor+SubtractGreen enabled AND raw literal mode.
    for &(sg, pred, cache_bits) in &[(true, true, 6u8), (false, false, 0u8), (true, false, 4u8)] {
        let cfg = WebpLosslessConfig {
            subtract_green: sg,
            use_predictor: pred,
            predictor_size_bits: 2,
            color_cache_bits: cache_bits,
            enable_lz77: true,
        };
        let (encoded, _) = encode_webp_lossless(&noise, w, h, &cfg).unwrap();
        let decoded = decode_webp_lossless(&encoded).unwrap();
        assert_eq!(
            decoded.rgba8, noise,
            "VP8L noise round-trip mismatch for sg={sg}, pred={pred}, cache={cache_bits}"
        );
    }
}

/// Test 16: WebP Lossless LZ77 backward-reference & color-cache achieve strong lossless compression.
#[test]
fn test_webp_vp8l_lz77_and_color_cache_compression() {
    let w = 96u32;
    let h = 64u32;
    // Repeating 8-pixel horizontal pattern over 96×64 (ideal for LZ77 + Color Cache).
    let palette: [[u8; 4]; 4] = [
        [255, 255, 255, 255],
        [30, 60, 120, 255],
        [220, 80, 40, 255],
        [40, 170, 90, 255],
    ];
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let c = if (y / 8).is_multiple_of(2) {
                palette[((x / 8) % 4) as usize]
            } else {
                palette[0]
            };
            rgba.extend_from_slice(&c);
        }
    }

    let cfg = WebpLosslessConfig {
        subtract_green: true,
        use_predictor: false,
        predictor_size_bits: 3,
        color_cache_bits: 5,
        enable_lz77: true,
    };
    let (webp, rep) = encode_webp_lossless(&rgba, w, h, &cfg).unwrap();
    assert!(
        rep.lz77_matches > 0,
        "expected LZ77 matches on repeating bands"
    );
    assert!(
        rep.compression_ratio < 0.08,
        "expected >12x compression on flat bands, got ratio {:.4}",
        rep.compression_ratio
    );
    let dec = decode_webp_lossless(&webp).unwrap();
    assert_eq!(dec.rgba8, rgba);
}

/// Test 17: Fast PNM/PPM/PGM/PAM debug exporter and parser round-trip.
#[test]
fn test_pnm_ppm_pgm_pam_debug_export_and_parse() {
    let w = 4u32;
    let h = 3u32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.extend_from_slice(&[
                (x * 70) as u8,
                (y * 90) as u8,
                ((x + y) * 40) as u8,
                if x == 0 { 128 } else { 255 },
            ]);
        }
    }

    // P7 PAM preserves full RGBA losslessly.
    let pam = encode_pnm(&rgba, w, h, PnmFormat::PamRgba).unwrap();
    let dec_pam = decode_pnm(&pam).unwrap();
    assert_eq!(dec_pam.format, PnmFormat::PamRgba);
    assert_eq!(dec_pam.rgba8, rgba);

    // P6 Binary PPM and P3 ASCII PPM preserve RGB losslessly (alpha becomes 255).
    let expected_opaque: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|c| [c[0], c[1], c[2], 255])
        .collect();
    let ppm_bin = encode_pnm(&rgba, w, h, PnmFormat::PpmBinary).unwrap();
    assert_eq!(decode_pnm(&ppm_bin).unwrap().rgba8, expected_opaque);

    let ppm_ascii = encode_pnm(&rgba, w, h, PnmFormat::PpmAscii).unwrap();
    assert_eq!(decode_pnm(&ppm_ascii).unwrap().rgba8, expected_opaque);

    // P5 PGM parses cleanly to grayscale RGBA.
    let pgm = encode_pnm(&rgba, w, h, PnmFormat::PgmBinary).unwrap();
    let dec_pgm = decode_pnm(&pgm).unwrap();
    assert_eq!(dec_pgm.format, PnmFormat::PgmBinary);
    assert_eq!(dec_pgm.rgba8.len(), rgba.len());
    for px in dec_pgm.rgba8.as_chunks::<4>().0 {
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
        assert_eq!(px[3], 255);
    }
}

/// Test 18: End-to-end `render_scene_to_png_pro` (HiDPI + 2× SS + LCD text + Adam7) & `PngProSession`.
#[test]
fn test_end_to_end_render_scene_to_png_pro_and_session() {
    let mut tree = build_rich_multi_tile_scene(280.0, 200.0);

    // Add a glyph outline path to exercise LCD subpixel rasterization in the tile pipeline.
    let mut glyph_h = VectorPath::new();
    glyph_h
        .move_to(0.0, 0.0)
        .line_to(2.2, 0.0)
        .line_to(2.2, 14.0)
        .line_to(0.0, 14.0)
        .close()
        .move_to(6.0, 0.0)
        .line_to(8.2, 0.0)
        .line_to(8.2, 14.0)
        .line_to(6.0, 14.0)
        .close()
        .move_to(2.2, 6.0)
        .line_to(6.0, 6.0)
        .line_to(6.0, 8.0)
        .line_to(2.2, 8.0)
        .close();
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::DrawGlyphOutline {
            x: 40.3,
            y: 60.0,
            path: glyph_h,
            fill: Some(PaintColor::BLACK),
            stroke: None,
        },
    );

    let config = PngProConfig::hidpi_192()
        .with_subpixel_layout(SubpixelLayout::RgbHorizontal)
        .with_adam7(true)
        .with_text_metadata(PngTextChunk::text("Producer", "hwp2x-png-pro"));

    let output = render_scene_to_png_pro(&tree, None, &config).unwrap();
    assert_eq!(output.surface.width, 560);
    assert_eq!(output.surface.height, 400);
    assert_eq!(output.stats.raster_width_px, 1120);
    assert_eq!(output.stats.raster_height_px, 800);
    assert_eq!(output.stats.supersample_factor, 2);
    assert!(output.stats.adam7_interlaced);
    assert!(output.stats.glyphs_subpixel_rasterized >= 1);
    assert_eq!(
        output.stats.phys_ppu_x,
        Some(dpi_to_pixels_per_meter(192.0))
    );

    // Verify produced PNG decodes identically in both our decoder and the `png` crate.
    let dec = decode_png_pro(&output.png_bytes).unwrap();
    assert_eq!(dec.width, 560);
    assert_eq!(dec.height, 400);
    assert!(dec.interlaced_adam7);
    assert_eq!(dec.rgba8, output.surface.to_rgba8());

    let dec_ref = decode_png(&output.png_bytes).unwrap();
    assert_eq!(dec_ref.data, output.surface.to_rgba8());

    // Verify PngProSession incremental frame reuse.
    let session_cfg = PngProConfig::default()
        .with_dpi(96.0)
        .with_supersample(SupersampleFactor::X1);
    let mut session = PngProSession::new(session_cfg);
    let frame1 = session.render_frame(&tree, None).unwrap();
    assert_eq!(frame1.stats.tiles_reused, 0);

    let frame2 = session.render_frame(&tree, None).unwrap();
    assert_eq!(frame2.stats.tiles_rendered, 0);
    assert_eq!(frame2.stats.tiles_reused, frame2.stats.total_tiles);
    assert_eq!(frame1.surface.fnv1a_hash(), frame2.surface.fnv1a_hash());
}

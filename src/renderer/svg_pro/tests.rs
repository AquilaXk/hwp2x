//! Comprehensive unit test suite (18 tests) for `renderer::svg_pro`.

use super::*;
use crate::paint::{
    BlendMode, BorderLineStyle, ClipShape, ControlMarkKind, EmbossMode, FillRule, GradientStop,
    GroupMetadata, HatchStyle, ImageEffectKind, ImageEffectSpec, LayerNode, LineCap, LineJoin,
    LinkAnnotation, OverlineSpec, PageLayerTree, PaintBrush, PaintColor, PaintCommand,
    PaintDocument, PaintLayer, PaintOp, PaintPage, PaintPlane, RenderProfile, ReplayPlane,
    ResourceArena, RotatedText, RubyAlign, RubyPosition, RubyRun, SceneLayerTree, SemanticRole,
    SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition,
    TextDecorations, TextOutlineStyle, TextShadow, TextShadowKind, TextSourceId, Transform2D,
    UnderlinePosition, UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::units::{ColorRef, RectPx};
use quick_xml::Reader;
use quick_xml::events::Event;

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectPx {
    RectPx {
        x,
        y,
        width,
        height,
    }
}

/// Strictly parse `xml` with `quick_xml::Reader`, verifying balanced open/close tags and
/// well-formed attributes throughout the document.
fn assert_well_formed_svg(xml: &str, label: &str) {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut saw_svg_root = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if stack.is_empty() && name == "svg" {
                    saw_svg_root = true;
                }
                for attr in e.attributes() {
                    let _ = attr.unwrap_or_else(|err| {
                        panic!("Invalid XML attribute on <{name}> in {label}: {err}")
                    });
                }
                stack.push(name);
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if stack.is_empty() && name == "svg" {
                    saw_svg_root = true;
                }
                for attr in e.attributes() {
                    let _ = attr.unwrap_or_else(|err| {
                        panic!("Invalid XML attribute on <{name}/> in {label}: {err}")
                    });
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let popped = stack.pop();
                assert_eq!(
                    popped.as_deref(),
                    Some(name.as_str()),
                    "Mismatched closing tag </{name}> in {label}"
                );
            }
            Ok(Event::Eof) => break,
            Err(err) => panic!("Malformed XML in {label}: {err}\n--- SVG ---\n{xml}"),
            _ => {}
        }
        buf.clear();
    }

    assert!(saw_svg_root, "Expected <svg> root element in {label}");
    assert!(
        stack.is_empty(),
        "Unclosed XML tags remaining in {label}: {stack:?}"
    );
}

/// Build a realistic multi-curve glyph outline (stylized letter/Hangul contour with 12 cubic/quad
/// segments) for repeatable symbol-cache compression tests.
fn make_complex_glyph_path(seed: u32) -> VectorPath {
    let s = f64::from(seed % 7) * 0.6;
    let mut p = VectorPath::new();
    p.move_to(1.2 + s, 0.4)
        .cubic_to(3.8 + s, 0.2, 7.6 + s, 1.1, 8.9 + s, 4.2)
        .cubic_to(10.2 + s, 7.3, 9.1 + s, 11.4, 6.4 + s, 13.8)
        .quad_to(4.2 + s, 15.6, 1.5 + s, 14.9)
        .cubic_to(0.1 + s, 12.2, 0.4 + s, 8.5, 2.3 + s, 6.1)
        .cubic_to(4.2 + s, 3.7, 6.8 + s, 4.4, 7.1 + s, 7.5)
        .quad_to(7.4 + s, 10.6, 4.9 + s, 11.8)
        .line_to(2.8 + s, 11.8)
        .line_to(2.8 + s, 3.2)
        .close();
    // Inner counter contour.
    p.move_to(3.6 + s, 5.4)
        .cubic_to(5.1 + s, 5.4, 5.9 + s, 6.8, 5.8 + s, 8.5)
        .cubic_to(5.7 + s, 10.2, 4.4 + s, 10.7, 3.4 + s, 9.6)
        .close();
    p
}

#[test]
fn test_01_defs_linear_and_radial_gradient_deduplication() {
    let mut dedup = DefsDeduplicator::new(2, false);
    let stops_a = vec![
        GradientStop::new(0.0, PaintColor::rgb(0x1E, 0x3A, 0x8A)),
        GradientStop::new(1.0, PaintColor::rgb(0x60, 0xA5, 0xFA)),
    ];
    let lg1 = LinearGradientDef {
        x0: -0.0,
        y0: 0.0,
        x1: 100.0,
        y1: 50.0,
        user_space: true,
        stops: stops_a.clone(),
        spread: SpreadMode::Pad,
        transform: None,
    };
    let lg2 = LinearGradientDef {
        x0: 0.0001, // Rounds identically to 0.00 at precision 2
        y0: -0.0002,
        x1: 100.0,
        y1: 50.0,
        user_space: true,
        stops: stops_a.clone(),
        spread: SpreadMode::Pad,
        transform: Some(Transform2D::identity()),
    };
    let lg3 = LinearGradientDef {
        spread: SpreadMode::Reflect,
        ..lg1.clone()
    };

    let r1 = dedup.intern_linear_gradient(&lg1);
    let r2 = dedup.intern_linear_gradient(&lg2);
    let r3 = dedup.intern_linear_gradient(&lg3);

    assert_eq!(r1.id, "lg0");
    assert!(!r1.was_dedup_hit);
    assert_eq!(r2.id, "lg0");
    assert!(r2.was_dedup_hit);
    assert_eq!(r1.content_hash, r2.content_hash);
    assert_eq!(r3.id, "lg1");
    assert!(!r3.was_dedup_hit);

    let rg1 = RadialGradientDef {
        cx: 50.0,
        cy: 50.0,
        r: 40.0,
        fx: 45.0,
        fy: 45.0,
        user_space: true,
        stops: stops_a,
        spread: SpreadMode::Repeat,
        transform: None,
    };
    let rr1 = dedup.intern_radial_gradient(&rg1);
    let rr2 = dedup.intern_radial_gradient(&rg1);
    assert_eq!(rr1.id, "rg0");
    assert_eq!(rr2.id, "rg0");
    assert!(rr2.was_dedup_hit);

    let stats = dedup.stats();
    assert_eq!(stats.linear_gradients, 2);
    assert_eq!(stats.radial_gradients, 1);
    assert_eq!(stats.dedup_hits, 2);
    assert!(stats.bytes_saved() > 0);
}

#[test]
fn test_02_defs_pattern_clip_mask_filter_deduplication() {
    let mut dedup = DefsDeduplicator::new(2, false);

    // 1. Pattern deduplication
    let hatch = PatternDef::Hatch {
        style: HatchStyle::CrossDiagonal,
        fg: PaintColor::rgb(0x33, 0x41, 0x55),
        bg: Some(PaintColor::WHITE),
        spacing_pt: 6.0,
        line_width_pt: 0.8,
    };
    let p1 = dedup.intern_pattern(&hatch);
    let p2 = dedup.intern_pattern(&hatch);
    assert_eq!(p1.id, p2.id);
    assert!(p2.was_dedup_hit);

    // 2. ClipPath deduplication (Rect, RoundedRect, VectorPath)
    let c_rect = ClipShape::Rect(rect(10.0, 20.0, 200.0, 100.0));
    let c1 = dedup.intern_clip_path(&c_rect);
    let c2 = dedup.intern_clip_path(&c_rect);
    assert_eq!(c1.id, c2.id);
    assert!(c2.was_dedup_hit);

    let c_rr = ClipShape::RoundedRect {
        rect: rect(0.0, 0.0, 80.0, 40.0),
        rx: 6.0,
        ry: 6.0,
    };
    let c3 = dedup.intern_clip_path(&c_rr);
    assert_ne!(c3.id, c1.id);

    // 3. Mask deduplication
    let mask = MaskDef {
        bounds: Some(rect(0.0, 0.0, 120.0, 80.0)),
        mask_units: MaskUnits::UserSpaceOnUse,
        content_units: MaskUnits::UserSpaceOnUse,
        mask_type: MaskType::Alpha,
        primitives: vec![MaskPrimitive::Rect {
            rect: rect(0.0, 0.0, 120.0, 80.0),
            fill: PaintColor::rgba(255, 255, 255, 200),
        }],
    };
    let m1 = dedup.intern_mask(&mask);
    let m2 = dedup.intern_mask(&mask);
    assert_eq!(m1.id, m2.id);
    assert!(m2.was_dedup_hit);

    // 4. Filter deduplication (DropShadow, GaussianBlur, ColorMatrix, ImageEffect)
    let ds = FilterDef::DropShadow {
        dx: 2.0,
        dy: 3.0,
        std_dev: 1.5,
        color: PaintColor::rgba(0, 0, 0, 128),
    };
    let f1 = dedup.intern_filter(&ds);
    let f2 = dedup.intern_filter(&ds);
    assert_eq!(f1.id, f2.id);
    assert!(f2.was_dedup_hit);

    let blur = FilterDef::GaussianBlur {
        std_dev_x: 2.5,
        std_dev_y: 2.5,
    };
    let f3 = dedup.intern_filter(&blur);
    assert_ne!(f3.id, f1.id);

    let cm = FilterDef::ColorMatrix {
        values: [
            0.33, 0.33, 0.33, 0.0, 0.0, 0.33, 0.33, 0.33, 0.0, 0.0, 0.33, 0.33, 0.33, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0, 0.0,
        ],
    };
    let f4 = dedup.intern_filter(&cm);
    let f5 = dedup.intern_filter(&cm);
    assert_eq!(f4.id, f5.id);
    assert!(f5.was_dedup_hit);

    // Neutral ImageEffect returns None; GrayScale returns Some
    assert!(
        dedup
            .intern_image_effect_filter(&ImageEffectSpec::default())
            .is_none()
    );
    let eff = ImageEffectSpec {
        kind: ImageEffectKind::GrayScale,
        brightness: 10,
        contrast: 5,
        alpha: 200,
        watermark: true,
    };
    let f6 = dedup
        .intern_image_effect_filter(&eff)
        .expect("non-trivial effect");
    let f7 = dedup
        .intern_image_effect_filter(&eff)
        .expect("deduped effect");
    assert_eq!(f6.id, f7.id);
    assert!(f7.was_dedup_hit);

    let mut defs_xml = String::new();
    dedup.emit_inner_defs(&mut defs_xml, 2);
    let wrapped =
        format!("<svg xmlns=\"http://www.w3.org/2000/svg\"><defs>{defs_xml}</defs></svg>");
    assert_well_formed_svg(&wrapped, "defs_all_families");
}

#[test]
fn test_03_defs_base64_image_deduplication_across_pages() {
    let payload_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=".repeat(4);
    let mut doc = PaintDocument::new(1, RenderProfile::Screen);
    for page_idx in 0..4 {
        let mut page = PaintPage::new(page_idx, 595.0, 842.0);
        page.tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::DrawInlineImage {
                rect: rect(24.0, 24.0, 96.0, 48.0),
                mime: "image/png".to_string(),
                data_base64: payload_b64.clone(),
                opacity: 1.0,
            },
        );
        doc.add_page(page);
    }

    let out = render_document_to_svg_pro(&doc, &SvgProOptions::default());
    assert_well_formed_svg(&out.svg, "multipage_base64_image_dedup");

    // The base64 payload must appear EXACTLY ONCE in `<defs>`, not 4 times!
    assert_eq!(out.svg.matches(&payload_b64).count(), 1);
    assert_eq!(out.svg.matches("href=\"#im0\"").count(), 4);
    assert_eq!(out.stats.defs_count, 1);
    assert_eq!(out.stats.defs_dedup_hits, 3);
    assert!(out.stats.bytes_saved() >= payload_b64.len() * 3);
}

#[test]
fn test_04_defs_hash_collision_safety_and_determinism() {
    let run_once = || {
        let mut dedup = DefsDeduplicator::new(2, false);
        for i in 0..10 {
            let _ = dedup.intern_clip_path(&ClipShape::Rect(rect(
                f64::from(i) * 10.0,
                0.0,
                50.0,
                30.0,
            )));
            let _ = dedup.intern_linear_gradient(&LinearGradientDef {
                x0: 0.0,
                y0: 0.0,
                x1: f64::from(i + 1) * 20.0,
                y1: 0.0,
                user_space: true,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::rgb((i * 20) as u8, 0, 255)),
                    GradientStop::new(1.0, PaintColor::WHITE),
                ],
                spread: SpreadMode::Pad,
                transform: None,
            });
        }
        let mut xml = String::new();
        dedup.emit_inner_defs(&mut xml, 2);
        (
            xml,
            dedup.stats(),
            dedup.use_count("cp0"),
            dedup.content_hash("lg0"),
        )
    };

    let (xml1, stats1, uses1, hash1) = run_once();
    let (xml2, stats2, uses2, hash2) = run_once();
    assert_eq!(
        xml1, xml2,
        "Defs emission must be byte-for-byte deterministic"
    );
    assert_eq!(stats1, stats2);
    assert_eq!(uses1, 1);
    assert_eq!(uses1, uses2);
    assert!(hash1.is_some());
    assert_eq!(hash1, hash2);
    assert_eq!(stats1.clip_paths, 10);
    assert_eq!(stats1.linear_gradients, 10);
}

#[test]
fn test_05_glyph_symbol_cache_compression_ratio() {
    let mut cache = GlyphSymbolCache::new(GlyphCacheOptions {
        precision: 2,
        minify: true,
        dedup_identical_geometry: true,
        include_overflow_visible: true,
        emit_symbol_viewbox: false,
    });

    let font_id = GlyphKey::font_id_for_family("NanumGothic", false, false);
    let alphabet: Vec<VectorPath> = (0..6).map(make_complex_glyph_path).collect();

    let mut uses_markup = String::new();
    for i in 0..120u32 {
        let glyph_id = i % 6;
        let handle = cache
            .intern_glyph(font_id, glyph_id, &alphabet[glyph_id as usize], 1000.0)
            .expect("non-empty glyph outline");
        let placement = GlyphUsePlacement::at(
            handle.symbol_id,
            f64::from(i % 20) * 14.5,
            f64::from(i / 20) * 22.0,
        );
        cache.write_use_element(&placement, &mut uses_markup);
    }

    let stats = cache.stats();
    assert_eq!(stats.unique_symbols, 6);
    assert_eq!(stats.total_uses, 120);
    assert_eq!(stats.cache_hits, 114);
    assert!(
        stats.compression_ratio() >= 3.5,
        "Expected >= 3.5x compression ratio on repeated glyph outlines, got {:.2}x (raw={}, emitted={})",
        stats.compression_ratio(),
        stats.raw_inline_bytes,
        stats.total_emitted_bytes()
    );

    let mut symbols_xml = String::new();
    cache.emit_symbols(&mut symbols_xml, 0);
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\"><defs>{symbols_xml}</defs><g>{uses_markup}</g></svg>"
    );
    assert_well_formed_svg(&svg, "glyph_symbol_cache_compression");
}

#[test]
fn test_06_glyph_symbol_cache_normalized_positioning_and_transforms() {
    let mut cache = GlyphSymbolCache::default();
    let base = make_complex_glyph_path(2);
    let shifted_a = path_encoder::translate_path(&base, 120.5, 240.25);
    let shifted_b = path_encoder::translate_path(&base, 385.0, 512.75);

    let (h1, ox1, oy1) = cache
        .intern_positioned_outline(42, &shifted_a)
        .expect("outline A");
    let (h2, ox2, oy2) = cache
        .intern_positioned_outline(42, &shifted_b)
        .expect("outline B");

    assert_eq!(h1.symbol_id, "g0");
    assert_eq!(h2.symbol_id, "g0");
    assert!(!h1.was_cache_hit);
    assert!(h2.was_cache_hit);
    assert!(((ox2 - ox1) - (385.0 - 120.5)).abs() < 1e-6);
    assert!(((oy2 - oy1) - (512.75 - 240.25)).abs() < 1e-6);

    // Check compact `<use>` formatting: zero x/y omitted, scaled uses `transform`
    let mut u_zero = String::new();
    cache.write_use_element(&GlyphUsePlacement::at("g0", 0.0, 0.0), &mut u_zero);
    assert_eq!(u_zero, "<use href=\"#g0\"/>");

    let mut u_scaled = String::new();
    cache.write_use_element(
        &GlyphUsePlacement::scaled("g0", 10.0, 20.0, 0.5, 0.5),
        &mut u_scaled,
    );
    assert!(u_scaled.contains("transform=\"matrix("));
}

#[test]
fn test_07_path_encoder_horizontal_vertical_shorthands() {
    let enc = CompactPathEncoder::new(PathEncoderOptions::with_precision(2));
    let mut p = VectorPath::new();
    p.move_to(10.0, 20.0)
        .line_to(110.0, 20.0) // Horizontal -> H/h
        .line_to(110.0, 20.0) // Zero-length -> collapsed!
        .line_to(110.0, 95.0) // Vertical -> V/v
        .line_to(10.0, 95.0) // Horizontal -> H/h
        .close();

    let mut d = String::new();
    let metrics = enc.encode_vector_path_into(&p, &mut d);
    assert_eq!(metrics.h_count, 2);
    assert_eq!(metrics.v_count, 1);
    assert_eq!(metrics.collapsed_segments, 1);
    assert!(d.contains('H') || d.contains('h'));
    assert!(d.contains('V') || d.contains('v'));
    assert!(d.ends_with('z'));
    assert!(metrics.compact_bytes < metrics.verbose_bytes);
}

#[test]
fn test_08_path_encoder_smooth_cubic_and_quadratic_detection() {
    let enc = CompactPathEncoder::new(PathEncoderOptions::with_precision(2));

    // Smooth cubic chain: P0=(0,0), C(10,0, 20,10, 30,10), reflected cp1=(40,10) -> S/s!
    let mut cubic_p = VectorPath::new();
    cubic_p
        .move_to(0.0, 0.0)
        .cubic_to(10.0, 0.0, 20.0, 10.0, 30.0, 10.0)
        .cubic_to(40.0, 10.0, 50.0, 20.0, 60.0, 20.0);
    let mut cd = String::new();
    let cm = enc.encode_vector_path_into(&cubic_p, &mut cd);
    assert_eq!(cm.s_count, 1, "Expected reflected cubic to emit S/s: {cd}");
    assert!(cd.contains('S') || cd.contains('s'));

    // Smooth quadratic chain: P0=(0,0), Q(10,20, 20,20), reflected cp1=(30,20) -> T/t!
    let mut quad_p = VectorPath::new();
    quad_p
        .move_to(0.0, 0.0)
        .quad_to(10.0, 20.0, 20.0, 20.0)
        .quad_to(30.0, 20.0, 40.0, 0.0);
    let mut qd = String::new();
    let qm = enc.encode_vector_path_into(&quad_p, &mut qd);
    assert_eq!(qm.t_count, 1, "Expected reflected quad to emit T/t: {qd}");
    assert!(qd.contains('T') || qd.contains('t'));
}

#[test]
fn test_09_path_encoder_relative_vs_absolute_shortest_byte_choice() {
    let enc = CompactPathEncoder::new(PathEncoderOptions::with_precision(1));

    // Small deltas far from origin should pick relative `l`, while a jump back to `(0, 0)` picks absolute `L0 0`.
    let mut p = VectorPath::new();
    p.move_to(1234.5, 6789.5)
        .line_to(1236.5, 6791.5) // delta (2, 2) -> `l2 2` (4 bytes) vs `L1236.5 6791.5` (14 bytes)
        .line_to(1238.5, 6793.5) // implicit relative ` 2 2` (4 bytes)
        .line_to(0.0, 0.0); // abs `L0 0` (4 bytes) vs rel ` -1238.5-6793.5` (15 bytes)

    let mut d = String::new();
    let m = enc.encode_vector_path_into(&p, &mut d);
    assert!(
        m.relative_count >= 2,
        "Expected relative commands for small deltas: {d}"
    );
    assert!(
        m.absolute_count >= 2,
        "Expected absolute M and absolute L0 0 jump: {d}"
    );
    assert!(d.contains("L0 0"), "Expected shortest absolute L0 0 in {d}");
}

#[test]
fn test_10_path_encoder_negative_zero_and_trailing_zero_canonicalization() {
    assert_eq!(format_compact_number(-0.0, 2), "0");
    assert_eq!(format_compact_number(-0.004, 2), "0");
    assert_eq!(format_compact_number(0.004, 2), "0");
    assert_eq!(format_compact_number(f64::NAN, 2), "0");
    assert_eq!(format_compact_number(f64::INFINITY, 3), "0");
    assert_eq!(format_compact_number(f64::NEG_INFINITY, 3), "0");
    assert_eq!(format_compact_number(12.50, 2), "12.5");
    assert_eq!(format_compact_number(12.00, 2), "12");
    assert_eq!(format_compact_number(-42.300, 3), "-42.3");
    assert_eq!(format_compact_number(0.125, 3), "0.125");
    assert_eq!(format_compact_number(99.9999, 2), "100");
    assert_eq!(format_compact_number(7.6, 0), "8");

    let enc = CompactPathEncoder::new(PathEncoderOptions::with_precision(2));
    let mut p = VectorPath::new();
    p.move_to(-0.0, -0.001).line_to(12.50, -0.002);
    let d = enc.encode_vector_path(&p);
    assert!(!d.contains("-0"), "Negative zero leaked into path: {d}");
    assert!(d.contains("12.5"), "Trailing zero not trimmed: {d}");
    assert!(!d.contains("12.50"), "Trailing zero remained: {d}");
}

#[test]
fn test_11_xml_escaping_and_well_formedness() {
    let raw_text = "A & B <tag> \"quoted\" 'apos'\x00\x07\x0B\t\n한글";
    let esc_text = escape_xml_text(raw_text);
    assert!(esc_text.contains("&amp;"));
    assert!(esc_text.contains("&lt;tag&gt;"));
    assert!(!esc_text.contains('\x00'));
    assert!(!esc_text.contains('\x07'));
    assert!(!esc_text.contains('\x0B'));
    assert!(esc_text.contains('\t'));
    assert!(esc_text.contains("한글"));

    let esc_attr = escape_xml_attr(raw_text);
    assert!(esc_attr.contains("&quot;"));
    assert!(esc_attr.contains("&#39;"));
    assert!(esc_attr.contains("&#9;"));
    assert!(esc_attr.contains("&#10;"));

    let mut tree = SceneLayerTree::new(0, 400.0, 200.0);
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::DrawText {
            x: 10.0,
            y: 40.0,
            text: raw_text.to_string(),
            font_family: "Noto Sans <KR> & \"Test\"".to_string(),
            font_resource_id: None,
            font_size_px: 14.0,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            width_px: 180.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        },
    );
    let opts = SvgProOptions::default()
        .with_title("Report <Q4> & \"Summary\"")
        .with_description("Desc with <script> & 'quotes'\x00");
    let out = render_scene_to_svg_pro(&tree, &ResourceArena::new(), &opts);
    assert_well_formed_svg(&out.svg, "xml_escaping_special_chars");
}

#[test]
fn test_12_streaming_chunk_writer_equivalence() {
    let mut tree = SceneLayerTree::new(0, 595.0, 842.0);
    for i in 0..30 {
        let y = 20.0 + f64::from(i) * 24.0;
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawText {
                x: 32.0,
                y,
                text: format!("스트리밍 SVG 청크 테스트 줄 #{i} — Korean UTF-8 multi-byte"),
                font_family: "Malgun Gothic".to_string(),
                font_size_px: 12.0,
                font_resource_id: None,
                bold: false,
                italic: false,
                color: PaintColor::rgb(0x11, 0x18, 0x27),
                width_px: 420.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: Some(TextSourceId(i as u32)),
                editor_only: false,
            },
        );
    }

    let arena = ResourceArena::new();
    let opts = SvgProOptions {
        stream_chunk_bytes: 320,
        emit_interactive_attrs: true,
        ..SvgProOptions::default()
    };

    let buffered = render_scene_to_svg_pro(&tree, &arena, &opts);

    let mut vec_sink = VecChunkSink::new();
    let stream_stats =
        render_scene_to_svg_pro_stream(&tree, &arena, &[], &opts, &mut vec_sink).expect("stream");
    assert!(
        vec_sink.chunk_count() > 5,
        "Expected multiple streamed chunks, got {}",
        vec_sink.chunk_count()
    );
    assert_eq!(vec_sink.flush_count(), 1);
    assert_eq!(vec_sink.concat(), buffered.svg);
    assert_eq!(stream_stats, buffered.stats);

    let mut io_sink = IoWriteChunkSink::new(Vec::<u8>::new());
    let io_stats =
        render_scene_to_svg_pro_stream(&tree, &arena, &[], &opts, &mut io_sink).expect("io stream");
    assert_eq!(io_stats, buffered.stats);
    assert_eq!(
        String::from_utf8(io_sink.into_inner()).expect("valid utf8"),
        buffered.svg
    );
    assert_well_formed_svg(&buffered.svg, "streaming_equivalence");
}

#[test]
fn test_13_css_class_extraction_and_minification() {
    let mut tree = SceneLayerTree::new(0, 400.0, 300.0);
    // Repeat exact same fill, stroke, and text style 5 times -> promoted to `.f0`, `.s0`, `.t0`.
    for i in 0..5 {
        let y = 20.0 + f64::from(i) * 40.0;
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: rect(10.0, y, 100.0, 20.0),
                brush: PaintBrush::Solid(PaintColor::WHITE),
            },
        );
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokeRect {
                rect: rect(10.0, y, 100.0, 20.0),
                stroke: StrokeStyle::solid(1.0),
                color: PaintColor::rgb(0x33, 0x66, 0x99),
            },
        );
        tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawText {
                x: 16.0,
                y: y + 14.0,
                text: format!("Row {i}"),
                font_family: "Inter".to_string(),
                font_resource_id: None,
                font_size_px: 11.0,
                bold: true,
                italic: false,
                color: PaintColor::BLACK,
                width_px: 80.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            },
        );
    }
    // Single one-off fill color (below `css_class_min_uses = 2`) should remain inline.
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(200.0, 10.0, 30.0, 30.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0x12, 0x34, 0x56)),
        },
    );

    let out = render_scene_to_svg_pro(&tree, &ResourceArena::new(), &SvgProOptions::minified());
    assert_well_formed_svg(&out.svg, "css_class_extraction_minified");
    assert_eq!(out.stats.css_class_count, 3);
    assert!(out.svg.contains(".f0{fill:#FFF}"));
    assert!(
        out.svg
            .contains(".s0{fill:none;stroke:#369;stroke-width:1}")
    );
    assert!(
        out.svg
            .contains(".t0{font-family:Inter;font-size:11px;font-weight:700;fill:#000}")
    );
    assert!(out.svg.contains("fill=\"#123456\""));
    assert!(
        !out.svg.contains('\n'),
        "Minified SVG should not contain newlines"
    );
}

#[test]
fn test_14_print_css_and_dark_mode_css_vars() {
    let mut tree = SceneLayerTree::new(0, 595.28, 841.89);
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: rect(0.0, 0.0, 595.28, 841.89),
            brush: PaintBrush::Solid(PaintColor::WHITE),
        },
    );

    let mut opts = SvgProOptions::print_ready().with_dark_mode(true);
    opts.print_css.page_width_mm = Some(210.0);
    opts.print_css.page_height_mm = Some(297.0);
    opts.print_css.margin_mm = 10.0;

    let out = render_scene_to_svg_pro(&tree, &ResourceArena::new(), &opts);
    assert_well_formed_svg(&out.svg, "print_and_dark_mode_css");
    assert!(out.svg.contains("@page{size:210mm 297mm;margin:10mm}"));
    assert!(out.svg.contains("@media print{"));
    assert!(out.svg.contains("print-color-adjust:exact"));
    assert!(out.svg.contains(":root{--svg-bg:"));
    assert!(
        out.svg
            .contains("@media (prefers-color-scheme:dark){:root{--svg-bg:")
    );
}

#[test]
fn test_15_aria_landmarks_semantic_roles_and_interactive_attrs() {
    let mut tree = SceneLayerTree::new(0, 500.0, 400.0);
    let para_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Paragraph),
            id: Some("para-42".to_string()),
            label: Some("Introduction".to_string()),
            z_order: 0,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(vec![PaintCommand::DrawText {
            x: 20.0,
            y: 40.0,
            text: "Hello ARIA".to_string(),
            font_family: "sans-serif".to_string(),
            font_resource_id: None,
            font_size_px: 12.0,
            bold: false,
            italic: false,
            color: PaintColor::BLACK,
            width_px: 60.0,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: Some(TextSourceId(7)),
            editor_only: false,
        }])],
    };
    let cell_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::Cell),
            id: Some("r1c2".to_string()),
            label: None,
            z_order: 1,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(vec![PaintCommand::FillRect {
            rect: rect(20.0, 60.0, 80.0, 30.0),
            brush: PaintBrush::Solid(PaintColor::rgb(240, 240, 240)),
        }])],
    };
    let editor_node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata::with_role(SemanticRole::TrackChange).editor_only()),
        children: vec![LayerNode::leaf(vec![PaintCommand::TextControlMark {
            rect: rect(80.0, 28.0, 8.0, 12.0),
            kind: ControlMarkKind::ParaEnd,
            color: PaintColor::rgb(0, 128, 255),
        }])],
    };

    tree.push_node(PaintPlane::FlowContent, para_node);
    tree.push_node(PaintPlane::FlowContent, cell_node);
    tree.push_node(PaintPlane::PageForeground, editor_node);

    let mut opts = SvgProOptions::default()
        .with_aria_landmarks(true)
        .with_interactive_attrs(true)
        .with_title("Accessible Doc")
        .with_description("Screen reader summary");
    opts.lang = Some("ko".to_string());

    let screen_out = render_scene_to_svg_pro(&tree, &ResourceArena::new(), &opts);
    assert_well_formed_svg(&screen_out.svg, "aria_screen");
    assert!(screen_out.svg.contains("role=\"document\""));
    assert!(screen_out.svg.contains("aria-labelledby=\"svg-title\""));
    assert!(screen_out.svg.contains("aria-describedby=\"svg-desc\""));
    assert!(screen_out.svg.contains("lang=\"ko\""));
    assert!(screen_out.svg.contains("role=\"main\""));
    assert!(screen_out.svg.contains("data-para-id=\"para-42\""));
    assert!(screen_out.svg.contains("data-table-cell=\"r1c2\""));
    assert!(screen_out.svg.contains("data-source-id=\"7\""));
    assert!(screen_out.svg.contains("data-editor-only=\"true\""));

    // Print profile suppresses editor_only nodes and TextControlMark automatically.
    tree.profile = RenderProfile::Print;
    let print_out = render_scene_to_svg_pro(&tree, &ResourceArena::new(), &opts);
    assert_well_formed_svg(&print_out.svg, "aria_print");
    assert!(!print_out.svg.contains("data-editor-only=\"true\""));
    assert!(!print_out.svg.contains("↵"));
}

#[test]
fn test_16_responsive_viewbox_and_pretty_vs_minify() {
    let mut tree = SceneLayerTree::new(0, 793.70, 1122.52);
    tree.push_command(
        PaintPlane::FlowContent,
        PaintCommand::FillRect {
            rect: rect(10.0, 10.0, 200.0, 100.0),
            brush: PaintBrush::Solid(PaintColor::rgb(0x25, 0x63, 0xEB)),
        },
    );

    let responsive = render_scene_to_svg_pro(
        &tree,
        &ResourceArena::new(),
        &SvgProOptions::pretty().with_responsive_viewbox(true),
    );
    assert_well_formed_svg(&responsive.svg, "responsive_viewbox");
    assert!(responsive.svg.contains("width=\"100%\""));
    assert!(
        responsive
            .svg
            .contains("preserveAspectRatio=\"xMidYMid meet\"")
    );
    assert!(responsive.svg.contains("viewBox=\"0 0 793.7 1122.52\""));
    assert!(!responsive.svg.contains("height=\"1122.52\""));

    let fixed_pretty =
        render_scene_to_svg_pro(&tree, &ResourceArena::new(), &SvgProOptions::pretty());
    let fixed_min =
        render_scene_to_svg_pro(&tree, &ResourceArena::new(), &SvgProOptions::minified());
    assert_well_formed_svg(&fixed_pretty.svg, "fixed_pretty");
    assert_well_formed_svg(&fixed_min.svg, "fixed_minified");
    assert!(
        fixed_pretty
            .svg
            .contains("width=\"793.7\" height=\"1122.52\"")
    );
    assert!(fixed_min.svg.len() < fixed_pretty.svg.len());
}

#[test]
fn test_17_full_scene_all_paint_commands_well_formed() {
    let mut arena = ResourceArena::new();
    let img_id = arena.insert_image(
        "image/png",
        vec![137, 80, 78, 71, 13, 10, 26, 10],
        Some(64),
        Some(64),
    );

    let mut tree = SceneLayerTree::new(0, 600.0, 800.0);
    tree.push_command(
        PaintPlane::MasterBackground,
        PaintCommand::FillRect {
            rect: rect(0.0, 0.0, 600.0, 800.0),
            brush: PaintBrush::LinearGradient {
                x0: 0.0,
                y0: 0.0,
                x1: 600.0,
                y1: 800.0,
                stops: vec![
                    GradientStop::new(0.0, PaintColor::WHITE),
                    GradientStop::new(1.0, PaintColor::rgb(241, 245, 249)),
                ],
                spread: SpreadMode::Pad,
            },
        },
    );

    let rich_cmds = vec![
        PaintCommand::Save,
        PaintCommand::ConcatTransform(Transform2D::translate(12.0, 8.0)),
        PaintCommand::PushClip {
            shape: ClipShape::RoundedRect {
                rect: rect(0.0, 0.0, 560.0, 760.0),
                rx: 8.0,
                ry: 8.0,
            },
        },
        PaintCommand::PushOpacity {
            opacity: 0.92,
            blend_mode: BlendMode::Multiply,
            isolated: true,
        },
        PaintCommand::FillRect {
            rect: rect(10.0, 10.0, 120.0, 40.0),
            brush: PaintBrush::HatchPattern {
                kind: HatchStyle::Slash,
                fg: PaintColor::rgb(30, 64, 175),
                bg: Some(PaintColor::rgba(219, 234, 254, 180)),
                spacing_pt: 6.0,
                line_width_pt: 0.8,
            },
        },
        PaintCommand::StrokeRect {
            rect: rect(10.0, 10.0, 120.0, 40.0),
            stroke: StrokeStyle {
                width: 1.5,
                dash_array: vec![4.0, 2.0],
                dash_offset: 1.0,
                cap: LineCap::Round,
                join: LineJoin::Bevel,
                miter_limit: 4.0,
            },
            color: PaintColor::rgb(15, 23, 42),
        },
        PaintCommand::StrokeLine {
            x1: 10.0,
            y1: 70.0,
            x2: 260.0,
            y2: 70.0,
            stroke: StrokeStyle::solid(2.0),
            color: PaintColor::rgb(180, 83, 9),
            border_style: BorderLineStyle::DoubleWave,
        },
        PaintCommand::StrokeLine {
            x1: 10.0,
            y1: 90.0,
            x2: 260.0,
            y2: 90.0,
            stroke: StrokeStyle::solid(3.0),
            color: PaintColor::rgb(100, 116, 139),
            border_style: BorderLineStyle::Thick3D,
        },
        PaintCommand::DrawEllipse {
            cx: 200.0,
            cy: 150.0,
            rx: 45.0,
            ry: 25.0,
            fill: Some(PaintBrush::Solid(PaintColor::rgba(16, 185, 129, 200))),
            stroke: Some((StrokeStyle::solid(1.2), PaintColor::rgb(6, 95, 70))),
        },
        PaintCommand::FillPath {
            path: VectorPath::from_rounded_rect(280.0, 120.0, 90.0, 50.0, 10.0, 10.0),
            fill_rule: FillRule::EvenOdd,
            brush: PaintBrush::Solid(PaintColor::rgb(139, 92, 246)),
        },
        PaintCommand::StrokePath {
            path: VectorPath::from_polygon(&[(20.0, 200.0), (80.0, 230.0), (140.0, 200.0)], false),
            stroke: StrokeStyle::solid(1.5),
            color: PaintColor::BLACK,
        },
        PaintCommand::DrawImage {
            rect: rect(390.0, 20.0, 96.0, 96.0),
            resource_id: img_id,
            source_crop: Some(rect(8.0, 8.0, 48.0, 48.0)),
            opacity: 0.85,
            effect: ImageEffectSpec {
                kind: ImageEffectKind::GrayScale,
                brightness: 5,
                contrast: 10,
                alpha: 255,
                watermark: false,
            },
        },
        PaintCommand::DrawText {
            x: 20.0,
            y: 300.0,
            text: "Decorated 한글 Text".to_string(),
            font_family: "Noto Serif KR".to_string(),
            font_resource_id: None,
            font_size_px: 16.0,
            bold: true,
            italic: true,
            color: PaintColor::rgb(30, 41, 59),
            width_px: 160.0,
            ratio_percent: 110,
            spacing_percent: 5,
            decorations: Box::new(TextDecorations {
                underline: Some(UnderlineSpec {
                    style: UnderlineStyle::Wave,
                    color: Some(PaintColor::rgb(220, 38, 38)),
                    position: UnderlinePosition::Bottom,
                }),
                strikeout: Some(StrikeoutSpec {
                    style: StrikeoutStyle::Double,
                    color: None,
                }),
                overline: Some(OverlineSpec {
                    style: UnderlineStyle::Single,
                    color: None,
                }),
                sym_marks: vec![SymMarkPosition {
                    x: 42.0,
                    y: 282.0,
                    kind: SymMarkKind::RingAbove,
                    size_px: 6.0,
                    color: None,
                }],
                outline: TextOutlineStyle::Solid,
                outline_color: Some(PaintColor::WHITE),
                shadow: Some(TextShadow {
                    kind: TextShadowKind::Drop,
                    offset_x_px: 1.5,
                    offset_y_px: 1.5,
                    color: PaintColor::rgba(0, 0, 0, 90),
                }),
                emboss: EmbossMode::Emboss,
                rotated: Some(RotatedText {
                    angle_deg: 2.5,
                    pivot_x: 20.0,
                    pivot_y: 300.0,
                }),
                ruby: Some(RubyRun {
                    main_text: "한글".to_string(),
                    sub_text: "Hangul".to_string(),
                    position: RubyPosition::Top,
                    align: RubyAlign::Center,
                    sub_font_size_px: 7.5,
                    sub_x: 84.0,
                    sub_y: 284.0,
                    sub_width_px: 30.0,
                }),
                shade_color: Some(PaintColor::rgba(254, 240, 138, 180)),
            }),
            source_id: Some(TextSourceId(99)),
            editor_only: false,
        },
        PaintCommand::DrawGlyphOutline {
            x: 20.0,
            y: 360.0,
            path: make_complex_glyph_path(0),
            fill: Some(PaintColor::BLACK),
            stroke: None,
        },
        PaintCommand::DrawGlyphOutline {
            x: 40.0,
            y: 360.0,
            path: make_complex_glyph_path(0),
            fill: Some(PaintColor::BLACK),
            stroke: None,
        },
        PaintCommand::TabLeader {
            x1: 20.0,
            x2: 240.0,
            baseline_y: 410.0,
            style: BorderLineStyle::Dot,
            color: PaintColor::rgb(100, 116, 139),
            font_size_px: 12.0,
        },
        PaintCommand::TextControlMark {
            rect: rect(245.0, 398.0, 8.0, 12.0),
            kind: ControlMarkKind::Tab,
            color: PaintColor::rgb(59, 130, 246),
        },
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect(20.0, 285.0, 160.0, 20.0),
            "https://example.org/docs?a=1&b=2",
        )),
        PaintCommand::Annotation(LinkAnnotation::uri(
            rect(20.0, 315.0, 80.0, 20.0),
            "javascript:alert(1)",
        )),
        PaintCommand::DebugBox {
            rect: rect(10.0, 10.0, 540.0, 420.0),
            label: "flow_frame".to_string(),
            is_table: true,
        },
        PaintCommand::PopOpacity,
        PaintCommand::PopClip,
        PaintCommand::Restore,
    ];
    tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(rich_cmds));

    let mut opts = SvgProOptions::default().with_interactive_attrs(true);
    opts.include_debug = true;
    let out = render_scene_to_svg_pro(&tree, &arena, &opts);

    assert_well_formed_svg(&out.svg, "full_scene_all_commands");
    assert!(out.svg.contains("https://example.org/docs?a=1&amp;b=2"));
    assert!(
        !out.svg.contains("javascript:alert"),
        "Unsafe javascript: link must be stripped"
    );
    assert_eq!(out.stats.symbol_count, 1);
    assert_eq!(out.stats.symbol_use_count, 2);
    assert!(out.stats.element_count >= 15);
}

#[test]
fn test_18_multipage_document_shared_defs_and_v1_interop() {
    let mut doc = PaintDocument::new(5, RenderProfile::Screen);
    let shared_grad = PaintBrush::LinearGradient {
        x0: 0.0,
        y0: 0.0,
        x1: 595.0,
        y1: 0.0,
        stops: vec![
            GradientStop::new(0.0, PaintColor::rgb(37, 99, 235)),
            GradientStop::new(1.0, PaintColor::rgb(99, 102, 241)),
        ],
        spread: SpreadMode::Pad,
    };
    let glyph = make_complex_glyph_path(3);

    for p_idx in 0..3 {
        let mut page = PaintPage::new(p_idx, 595.0, 842.0);
        page.tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::FillRect {
                rect: rect(0.0, 0.0, 595.0, 48.0),
                brush: shared_grad.clone(),
            },
        );
        for g in 0..8 {
            page.tree.push_command(
                PaintPlane::FlowContent,
                PaintCommand::DrawGlyphOutline {
                    x: 40.0 + f64::from(g) * 18.0,
                    y: 120.0,
                    path: glyph.clone(),
                    fill: Some(PaintColor::BLACK),
                    stroke: None,
                },
            );
        }
        doc.add_page(page);
    }

    let combined = render_document_to_svg_pro(&doc, &SvgProOptions::default());
    assert_well_formed_svg(&combined.svg, "multipage_shared_defs");
    assert_eq!(combined.stats.page_count, 3);
    assert_eq!(combined.stats.symbol_count, 1);
    assert_eq!(combined.stats.symbol_use_count, 24);
    assert_eq!(combined.stats.defs_count, 1);
    assert_eq!(combined.stats.defs_dedup_hits, 2);
    assert!(combined.svg.contains("id=\"page-1\""));
    assert!(combined.svg.contains("id=\"page-2\""));
    assert!(combined.svg.contains("id=\"page-3\""));
    assert!(combined.stats.raw_bytes > combined.stats.deduped_bytes);
    assert!(combined.stats.savings_percent() > 20.0);

    let per_page = render_document_pages_to_svg_pro(&doc, &SvgProOptions::minified());
    assert_eq!(per_page.len(), 3);
    for (idx, p_out) in per_page.iter().enumerate() {
        assert_well_formed_svg(&p_out.svg, &format!("per_page_{idx}"));
    }

    // Legacy Paint IR v1 PageLayerTree interop check.
    let v1 = PageLayerTree {
        schema_version: 1,
        revision: 1,
        page_index: 0,
        width_px: 300.0,
        height_px: 200.0,
        layers: vec![PaintLayer {
            plane: ReplayPlane::Body,
            ops: vec![PaintOp::FillRect {
                x: 10.0,
                y: 10.0,
                width: 100.0,
                height: 50.0,
                color: ColorRef::rgb(0x10, 0xB9, 0x81),
            }],
        }],
        debug_ops: Vec::new(),
        text_ir_v2: Vec::new(),
    };
    let v1_out = render_v1_page_to_svg_pro(&v1, &SvgProOptions::default());
    assert_well_formed_svg(&v1_out.svg, "v1_page_interop");
    assert!(v1_out.svg.contains("#10B981"));
}

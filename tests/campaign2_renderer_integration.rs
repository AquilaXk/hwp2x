//! Campaign 2 Renderer & Paint Integration + Property Test Suite
//! (`tests/campaign2_renderer_integration.rs`).
//!
//! Exercises cross-module pipelines end-to-end across all Wave 12–20 renderer & paint engines:
//! 1. OpenType Shaping (`shaping`, `shaping::adv`, `shaping::complex_pro`) + TrueType/CFF
//!    Subsetting (`font_subset`, `pdf_pro::engine::cff_subset`) + Auto-Hinter/SDF-MSDF/`gvar`/WOFF2
//!    (`font_pro::raster_hint`)
//! 2. LayoutV2 + Knuth-Plass + GridComposer + 12-Plane PageCompositor + Continuous Flow / DP
//!    Pagination / DropCap / Incremental Relayout + BookComposer (TOC/Korean Index/StyleRef/Fixed-Point)
//! 3. Table Layout Matrix + Nested/Split Adv + VisualFx (Data Bars/Icon Sets/Sparklines/Diagonal
//!    Headers) + Active-Set QP GridSolver / BorderConflict / RotatedCells / ARIA
//! 4. Float Placement Pro + STR R-Tree + Minkowski Contour Offset + Magnetic Snap + Cross-Page
//!    Anchor Migration
//! 5. Typeset UAX #14/#29 + Optical Protrusion/Hz/Ruby + Vertical Tategaki/UAX #50/TCY/Old Hangul
//!    + Full UAX #9 BiDi + Micro-Typography (`aki`/`yakumono`/rivers/fallback)
//! 6. Vector Engine + Sweepline Polygon Boolean (Union/Intersection/Diff/Xor area conservation)
//!    + Tiller-Hanson Cubic Offset + Calligraphic Brush + Arc-Length Dashing
//! 7. Raster2D + ICC/3D LUT/Halftone/Prepress + SVG Filter DAG + 16-bit HDR Linear Compositor /
//!    Dithering / EWA Homography
//! 8. Shapes Presets + 3D/WordArt-24/Themes + SmartArt/A* Connectors + Sugiyama DAG / Mindmap /
//!    Fishbone / BPMN Diagrams
//! 9. Equation Bridge (LaTeX/MathML/OMML) + VisualPro TeX Boxes/Korean Speech + EnginePro
//!    (Aligned/Partitioned Matrix/Commutative/Bra-Ket/Tensors) + OpenType MATH/Typst/AsciiMath/SymPy
//! 10. Backends: Streaming SVG 2.0 Dedup (`svg_pro`), Tile-Parallel PNG/WebP-VP8L (`png_pro`),
//!     PDF Pro + StreamOpt/XObjectDedup + Interactive Outlines/OCG/PageLabels + PDF/X-4/Spot/
//!     PDF-UA-1/Linearize, EPUB 3.3 + MathML (`epub_pro`), `H2GPU1` GPU Bridge (`canvas_bridge`),
//!     Retained Merkle Scene / SAH BVH / `H2PS` (`paint::scene_pro`), and VisualDiffPro
//!     (SSIM/MS-SSIM/CIEDE2000/YIQ)
//! 11. End-to-end real HWPX/HWP5 sample rendering checks (gracefully skipped if absent in CI).

use hwp2x::model::{
    Alignment, CharShape, Document, HeadingKind, InlineControl, PageDef, ParaShape, Paragraph, Run,
    Section, Table,
};
use hwp2x::paint::{
    BlendMode, FillRule, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand,
    PaintDocument, PaintPage, PaintPlane, RenderProfile, SemanticRole, StrokeStyle,
    TextDecorations, VectorPath,
};
use hwp2x::units::{ColorRef, HwpUnit, Margins, RectPx};
use std::path::{Path, PathBuf};

/// Locate an existing system TrueType font for real-font shaping & subsetting checks.
fn find_system_ttf() -> Option<Vec<u8>> {
    let candidates = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    ];
    for path in candidates {
        if Path::new(path).exists()
            && let Ok(bytes) = std::fs::read(path)
        {
            return Some(bytes);
        }
    }
    None
}

/// Build a rich multi-paragraph Korean + English [`Document`] with headings, table, and styling.
fn build_rich_sample_document() -> Document {
    let mut doc = Document::default();
    doc.doc_info.char_shapes.push(CharShape {
        id: 0,
        base_size: HwpUnit::from_pt(11.0),
        text_color: ColorRef::rgb(20, 24, 31),
        ..CharShape::default()
    });
    doc.doc_info.char_shapes.push(CharShape {
        id: 1,
        base_size: HwpUnit::from_pt(16.0),
        bold: true,
        text_color: ColorRef::rgb(15, 52, 96),
        ..CharShape::default()
    });
    doc.doc_info.para_shapes.push(ParaShape {
        id: 0,
        alignment: Alignment::Justify,
        line_spacing_value: 160,
        ..ParaShape::default()
    });
    doc.doc_info.para_shapes.push(ParaShape {
        id: 1,
        alignment: Alignment::Left,
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        line_spacing_value: 140,
        ..ParaShape::default()
    });

    let mut section = Section::new(0);
    section.page_def = PageDef {
        width: HwpUnit::from_mm(210.0),
        height: HwpUnit::from_mm(297.0),
        margins: Margins::uniform(HwpUnit::from_mm(20.0)),
        header_margin: HwpUnit::from_mm(10.0),
        footer_margin: HwpUnit::from_mm(10.0),
        ..PageDef::default()
    };

    section
        .paragraphs
        .push(Paragraph::styled_text(1, 1, "제1장 통합 렌더링 엔진 검증"));

    section.paragraphs.push(Paragraph::styled_text(
        0,
        0,
        "한글과 English 텍스트가 함께 배치될 때 OpenType 셰이핑, 줄바꿈, 광학 자간, 그리고 Paint IR v2 파이프라인이 일관되게 동작해야 합니다.",
    ));

    let mut tbl = Table::new_grid(1, 3, 3, HwpUnit::from_mm(150.0));
    for (r, row) in tbl.rows.iter_mut().enumerate() {
        for (c, cell) in row.cells.iter_mut().enumerate() {
            cell.is_header = r == 0;
            let label = if r == 0 {
                format!("항목 {}", c + 1)
            } else {
                format!("{:.2}", ((r * 3 + c + 1) as f64) * 12.5)
            };
            cell.paragraphs = vec![Paragraph::styled_text(0, 0, label)];
        }
    }
    section.paragraphs.push(Paragraph {
        para_shape_id: 0,
        runs: vec![Run::control(0, InlineControl::Table(Box::new(tbl)))],
        ..Paragraph::default()
    });

    doc.sections.push(section);
    doc
}

/// Construct a standard `PaintCommand::DrawText` with clean default typography flags.
fn make_draw_text(
    x: f64,
    y: f64,
    text: impl Into<String>,
    font_size_px: f64,
    bold: bool,
    color: PaintColor,
    width_px: f64,
) -> PaintCommand {
    PaintCommand::DrawText {
        x,
        y,
        text: text.into(),
        font_family: "Noto Sans KR".to_string(),
        font_resource_id: None,
        font_size_px,
        bold,
        italic: false,
        color,
        width_px,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::new(TextDecorations::default()),
        source_id: None,
        editor_only: false,
    }
}

/// Build a multi-plane Paint IR v2 [`PaintDocument`] exercising fills, paths, text,
/// repeated groups (for deduplication), and transparency.
fn build_demo_paint_document(page_count: usize) -> PaintDocument {
    let mut doc = PaintDocument::new(1, RenderProfile::Print);
    for page_idx in 0..page_count {
        let mut page = PaintPage::new(page_idx, 595.0, 842.0);
        page.tree.push_command(
            PaintPlane::MasterBackground,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: 595.0,
                    height: 842.0,
                },
                brush: PaintBrush::Solid(PaintColor::WHITE),
            },
        );
        // Repeated header badge group across every page (candidate for XObject/defs dedup)
        let header_group = LayerNode::Group {
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Header),
                id: Some("hdr-badge".to_string()),
                label: Some("page-header-badge".to_string()),
                z_order: 10,
                editor_only: false,
            }),
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            children: vec![LayerNode::Leaf {
                commands: vec![
                    PaintCommand::FillRect {
                        rect: RectPx {
                            x: 40.0,
                            y: 24.0,
                            width: 515.0,
                            height: 28.0,
                        },
                        brush: PaintBrush::Solid(PaintColor::rgb(28, 63, 122)),
                    },
                    make_draw_text(
                        52.0,
                        43.0,
                        "HWP2X CAMPAIGN 2 HEADER",
                        12.0,
                        true,
                        PaintColor::WHITE,
                        200.0,
                    ),
                ],
            }],
        };
        page.tree
            .push_node(PaintPlane::PageForeground, header_group);

        // Unique per-page body content: vector polygon + text + translucent overlay
        let mut tri = VectorPath::new();
        let base_y = 120.0 + (page_idx as f64) * 15.0;
        tri.move_to(60.0, base_y);
        tri.line_to(180.0, base_y);
        tri.line_to(120.0, base_y + 90.0);
        tri.close();
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillPath {
                path: tri.clone(),
                brush: PaintBrush::Solid(PaintColor::rgba(37, 99, 235, 220)),
                fill_rule: FillRule::NonZero,
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokePath {
                path: tri,
                stroke: StrokeStyle {
                    width: 2.0,
                    ..StrokeStyle::default()
                },
                color: PaintColor::rgb(15, 23, 42),
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            make_draw_text(
                60.0,
                260.0,
                format!("Page {} 본문 테스트 ABC 123", page_idx + 1),
                14.0,
                false,
                PaintColor::rgb(17, 24, 39),
                260.0,
            ),
        );
        doc.add_page(page);
    }
    doc
}

/// Resolve a sample file inside `HWP2X_SAMPLES_DIR` (or `HWP2X_CORPUS_DIR`), returning `None`
/// if unavailable in clean CI environments.
fn find_ref_sample(name: &str) -> Option<PathBuf> {
    let root =
        std::env::var_os("HWP2X_SAMPLES_DIR").or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))?;
    let p = PathBuf::from(root).join(name);
    if p.is_file() { Some(p) } else { None }
}

// ============================================================================
// SECTION 1: OpenType Shaping, TrueType/CFF Subsetting & Raster/Hint/gvar/WOFF2
// ============================================================================

mod section_01_shaping_fonts {
    use super::find_system_ttf;
    use hwp2x::renderer::font_pro::raster_hint::{
        CompositeComponent, CompositeGlyphInput, FontRasterHintEngine, GlyphOutline,
        GlyphRasterConfig, GlyphTransformInput, GvarBuilder, GvarGlyphSpec, GvarTable,
        GvarTupleSpec, HintingMode, OutlineContour, OutlinePoint, PhantomPoints, PointNumberSet,
        ScriptHintProfile, SdfMode, SimpleGlyphInput, StemOrientation, WOFF2_SIGNATURE,
        Woff2TableEntry, assemble_sfnt_from_tables, encode_transformed_glyf,
        encode_woff2_header_and_directory, hint_glyph_outline, min_hinted_stem_width,
        parse_woff2_directory, reconstruct_woff2_glyf_loca, stem_grid_alignment_error,
        verify_msdf_reconstruction,
    };
    use hwp2x::renderer::font_pro::woff::sfnt_table_checksum;
    use hwp2x::renderer::font_subset::sfnt::{SFNT_CHECKSUM_MAGIC, compute_sfnt_checksum};
    use hwp2x::renderer::font_subset::{SubsetOptions, subset_ttf, subset_ttf_by_gids};
    use hwp2x::renderer::pdf_pro::PdfObjectWriter;
    use hwp2x::renderer::pdf_pro::engine::cff_subset::{
        CffSubsetOptions, SyntheticCffFontSpec, SyntheticCffGlyph, build_synthetic_otf_cff,
        emit_cff_font_objects, subset_otf_cff,
    };
    use hwp2x::renderer::shaping::adv::{
        AXIS_WDTH, AXIS_WGHT, AvarTable, EmojiPresentation, FvarTable, UScript, itemize_script_runs,
    };
    use hwp2x::renderer::shaping::complex_pro::{
        ComplexGlyphItem, ComplexScriptEngine, ComplexScriptRouter, FEAT_FINA, FEAT_INIT,
        FEAT_ISOL, FEAT_LJMO, FEAT_MEDI, FEAT_TJMO, FEAT_VJMO, IndicScript,
        assign_arabic_cursive_masks, shape_hangul_jamo_sequence, shape_indic_sequence,
        shape_use_sequence,
    };
    use hwp2x::renderer::shaping::{
        Direction, GLYPH_FLAG_RTL, ShaperFace, ShapingOptions, shape_run,
    };
    use std::collections::BTreeMap;

    fn push_u16_be(buf: &mut Vec<u8>, v: u16) {
        buf.extend_from_slice(&v.to_be_bytes());
    }

    fn push_fixed_be(buf: &mut Vec<u8>, v: f64) {
        let raw = (v * 65536.0).round() as i32;
        buf.extend_from_slice(&raw.to_be_bytes());
    }

    fn push_f2dot14_be(buf: &mut Vec<u8>, v: f32) {
        let raw = (v * 16384.0).round() as i16;
        buf.extend_from_slice(&raw.to_be_bytes());
    }

    fn build_demo_fvar_avar() -> (Vec<u8>, Vec<u8>) {
        let mut fvar = Vec::new();
        push_u16_be(&mut fvar, 1);
        push_u16_be(&mut fvar, 0);
        push_u16_be(&mut fvar, 16);
        push_u16_be(&mut fvar, 2);
        push_u16_be(&mut fvar, 2);
        push_u16_be(&mut fvar, 20);
        push_u16_be(&mut fvar, 1);
        push_u16_be(&mut fvar, 14);
        fvar.extend_from_slice(&AXIS_WGHT);
        push_fixed_be(&mut fvar, 100.0);
        push_fixed_be(&mut fvar, 400.0);
        push_fixed_be(&mut fvar, 900.0);
        push_u16_be(&mut fvar, 0);
        push_u16_be(&mut fvar, 256);
        fvar.extend_from_slice(&AXIS_WDTH);
        push_fixed_be(&mut fvar, 75.0);
        push_fixed_be(&mut fvar, 100.0);
        push_fixed_be(&mut fvar, 125.0);
        push_u16_be(&mut fvar, 0);
        push_u16_be(&mut fvar, 257);
        // Instance 0: Bold Condensed (700, 80)
        push_u16_be(&mut fvar, 258);
        push_u16_be(&mut fvar, 0);
        push_fixed_be(&mut fvar, 700.0);
        push_fixed_be(&mut fvar, 80.0);
        push_u16_be(&mut fvar, 259);

        let mut avar = Vec::new();
        push_u16_be(&mut avar, 1);
        push_u16_be(&mut avar, 0);
        push_u16_be(&mut avar, 0);
        push_u16_be(&mut avar, 2);
        push_u16_be(&mut avar, 4);
        for (from, to) in [(-1.0, -1.0), (0.0, 0.0), (0.5, 0.75), (1.0, 1.0)] {
            push_f2dot14_be(&mut avar, from);
            push_f2dot14_be(&mut avar, to);
        }
        push_u16_be(&mut avar, 0);
        (fvar, avar)
    }

    fn build_latin_h_outline(stem_w: f64) -> GlyphOutline {
        let x0 = 80.0;
        let x1 = x0 + stem_w;
        let x3 = 620.0;
        let x2 = x3 - stem_w;
        let contour = OutlineContour::new(vec![
            OutlinePoint::on_curve(x0, 0.0),
            OutlinePoint::on_curve(x1, 0.0),
            OutlinePoint::on_curve(x1, 320.0),
            OutlinePoint::on_curve(x2, 320.0),
            OutlinePoint::on_curve(x2, 0.0),
            OutlinePoint::on_curve(x3, 0.0),
            OutlinePoint::on_curve(x3, 720.0),
            OutlinePoint::on_curve(x2, 720.0),
            OutlinePoint::on_curve(x2, 405.0),
            OutlinePoint::on_curve(x1, 405.0),
            OutlinePoint::on_curve(x1, 720.0),
            OutlinePoint::on_curve(x0, 720.0),
        ]);
        GlyphOutline::new(vec![contour], 1000, 700.0, x0)
    }

    #[test]
    fn test_s01_01_script_itemizer_and_var_font_fvar_avar_pipeline() {
        let mixed = "한글(Test) 2026 — مرحبا 😀\u{FE0F} αβγ";
        let runs = itemize_script_runs(mixed);
        assert!(
            runs.len() >= 4,
            "expected multiple script runs, got {}",
            runs.len()
        );
        // Verify contiguous full coverage without byte gaps or overlaps
        let mut cursor = 0usize;
        for run in &runs {
            assert_eq!(run.byte_start, cursor);
            assert!(run.byte_end > run.byte_start);
            assert!(!run.as_str(mixed).is_empty());
            cursor = run.byte_end;
        }
        assert_eq!(cursor, mixed.len());

        assert!(runs.iter().any(|r| r.script == UScript::Hangul));
        assert!(runs.iter().any(|r| r.script == UScript::Latin));
        assert!(runs.iter().any(|r| r.script == UScript::Arabic));
        assert!(runs.iter().any(|r| r.script == UScript::Greek));
        assert!(
            runs.iter()
                .any(|r| r.presentation == EmojiPresentation::Emoji)
        );

        // Variable font fvar + avar non-linear axis mapping
        let (fvar_bytes, avar_bytes) = build_demo_fvar_avar();
        let fvar = FvarTable::parse(&fvar_bytes).expect("parse fvar");
        let avar = AvarTable::parse(&avar_bytes).expect("parse avar");
        assert_eq!(fvar.axes.len(), 2);
        let mut coords = fvar.normalize_settings(&[(AXIS_WGHT, 650.0), (AXIS_WDTH, 100.0)]);
        assert!((coords[0] - 0.5).abs() < 1e-4);
        assert!(coords[1].abs() < 1e-4);
        avar.apply(&mut coords);
        // avar remaps 0.5 -> 0.75 on axis 0 while keeping axis 1 at 0.0
        assert!((coords[0] - 0.75).abs() < 1e-3);
        assert!(coords[1].abs() < 1e-4);

        let inst_coords = fvar.normalize_instance(0).expect("instance 0");
        assert_eq!(inst_coords.len(), 2);
        assert!(inst_coords[0] > 0.5 && inst_coords[1] < 0.0);
    }

    #[test]
    fn test_s01_02_complex_pro_indic_use_hangul_jamo_and_arabic_routing() {
        let engine = ComplexScriptEngine::new();
        let opts = ShapingOptions::default();

        // 1. Devanagari Indic routing & pre-base matra reordering (कि = KA + I-matra)
        let (tag_deva, router_deva) = ComplexScriptEngine::detect_script_router("कि");
        assert_eq!(
            router_deva,
            ComplexScriptRouter::Indic(IndicScript::Devanagari)
        );
        assert_eq!(&tag_deva, b"dev2");
        let res_deva = engine.shape_complex("कि", &opts, None, None, None);
        assert_eq!(res_deva.syllable_count, 1);
        assert_eq!(res_deva.glyphs.len(), 2);
        // Pre-base vowel sign U+093F must be reordered before consonant KA (U+0915)
        assert_eq!(res_deva.glyphs[0].codepoint, '\u{093F}');
        assert_eq!(res_deva.glyphs[1].codepoint, '\u{0915}');

        // Direct Indic dotted-circle recovery on orphaned vowel sign
        let mut orphan_indic = vec![ComplexGlyphItem::new('\u{093F}', 10, 0, 0)];
        let indic_rep = shape_indic_sequence(&mut orphan_indic, IndicScript::Devanagari, true, 99);
        assert_eq!(indic_rep.dotted_circles_inserted, 1);
        assert!(orphan_indic.iter().any(|g| g.is_dotted_circle));

        // 2. USE engine (Tibetan script)
        let (_, router_tibt) = ComplexScriptEngine::detect_script_router("\u{0F40}\u{0F72}");
        assert_eq!(router_tibt, ComplexScriptRouter::Use);
        let mut use_items = vec![
            ComplexGlyphItem::new('\u{0F40}', 1, 0, 0),
            ComplexGlyphItem::new('\u{0F72}', 2, 3, 1),
        ];
        let use_rep = shape_use_sequence(&mut use_items, true, 99);
        assert_eq!(use_rep.syllables.len(), 1);
        assert_eq!(use_rep.dotted_circles_inserted, 0);

        // 3. Old Hangul Conjoining Jamo (L + Araea V + archaic T)
        let old_hangul = "\u{1100}\u{119E}\u{11EB}";
        let (_, router_jamo) = ComplexScriptEngine::detect_script_router(old_hangul);
        assert_eq!(router_jamo, ComplexScriptRouter::HangulJamo);
        let mut jamo_items: Vec<ComplexGlyphItem> = old_hangul
            .char_indices()
            .enumerate()
            .map(|(i, (b, ch))| ComplexGlyphItem::new(ch, (i + 1) as u16, b as u32, i as u32))
            .collect();
        let jamo_rep = shape_hangul_jamo_sequence(&mut jamo_items, false);
        assert_eq!(jamo_rep.syllable_count, 1);
        assert!(jamo_items[0].has_feature(FEAT_LJMO));
        assert!(jamo_items[1].has_feature(FEAT_VJMO));
        assert!(jamo_items[2].has_feature(FEAT_TJMO));

        // 4. Arabic cursive joining rules + RTL buffer reversal
        let arabic = "\u{0628}\u{064A}\u{062A}"; // beh + yeh + teh (dual-dual-dual -> init, medi, fina)
        let mut arab_items: Vec<ComplexGlyphItem> = arabic
            .char_indices()
            .enumerate()
            .map(|(i, (b, ch))| ComplexGlyphItem::new(ch, (i + 1) as u16, b as u32, i as u32))
            .collect();
        assign_arabic_cursive_masks(&mut arab_items);
        assert!(arab_items[0].has_feature(FEAT_INIT));
        assert!(arab_items[1].has_feature(FEAT_MEDI));
        assert!(arab_items[2].has_feature(FEAT_FINA));

        let mut isolated = vec![ComplexGlyphItem::new('\u{0627}', 5, 0, 0)];
        assign_arabic_cursive_masks(&mut isolated);
        assert!(isolated[0].has_feature(FEAT_ISOL));

        let res_arab = engine.shape_complex(arabic, &opts, None, None, None);
        assert_eq!(res_arab.direction, Direction::Rtl);
        assert_eq!(res_arab.buffer.len(), 3);
        assert_ne!(res_arab.buffer.flags[0] & GLYPH_FLAG_RTL, 0);
    }

    #[test]
    fn test_s01_03_shaping_to_truetype_subset_roundtrip_and_checksum_parity() {
        let Some(font_bytes) = find_system_ttf() else {
            return;
        };
        let face = ShaperFace::parse(&font_bytes, 0).expect("parse system TTF");
        let sample = "Hello, Café! 0123456789 (Testing OpenType -> Subset)";
        let opts = ShapingOptions {
            use_kerning: true,
            enable_ligatures: true,
            ..ShapingOptions::default()
        };
        let shaped = face.shape_run(sample, &opts);
        assert!(!shaped.is_empty());

        // Collect shaped GIDs and Unicode->old_gid map, then subset by GIDs & by chars
        let mut unicode_to_old_gid = BTreeMap::new();
        if let Some(cmap) = face.cmap {
            for ch in sample.chars() {
                let gid = cmap.lookup(ch);
                if gid != 0 {
                    unicode_to_old_gid.insert(ch as u32, gid);
                }
            }
        }
        let subset_by_gid = subset_ttf_by_gids(
            &font_bytes,
            0,
            &shaped.gids,
            &unicode_to_old_gid,
            &SubsetOptions::default(),
        )
        .expect("subset_ttf_by_gids");
        assert_eq!(
            compute_sfnt_checksum(&subset_by_gid.ttf_bytes),
            SFNT_CHECKSUM_MAGIC
        );
        assert_eq!(subset_by_gid.gid_map.get(&0), Some(&0));
        assert!(subset_by_gid.ttf_bytes.len() < font_bytes.len());

        // Re-shape the exact same text using the subsetted font and verify advance-width parity!
        let chars: Vec<char> = sample.chars().collect();
        let subset_by_chars = subset_ttf(&font_bytes, 0, &chars).expect("subset_ttf");
        let orig_buf = shape_run(&font_bytes, 0, "Hello Café 123", &ShapingOptions::default());
        let sub_buf = shape_run(
            &subset_by_chars.ttf_bytes,
            0,
            "Hello Café 123",
            &ShapingOptions::default(),
        );
        assert_eq!(orig_buf.len(), sub_buf.len());
        let orig_total_adv: i32 = orig_buf.x_advances.iter().sum();
        let sub_total_adv: i32 = sub_buf.x_advances.iter().sum();
        assert_eq!(orig_total_adv, sub_total_adv);
    }

    #[test]
    fn test_s01_04_synthetic_otf_cff_subset_fd_pruning_and_pdf_emission() {
        // Minimal Type2 endchar charstring (`14`)
        let endchar = vec![14u8];
        let spec = SyntheticCffFontSpec {
            font_name: "CleanRoomSansKR".to_string(),
            units_per_em: 1000,
            ascender: 880,
            descender: -120,
            cid_keyed: true,
            num_fds: 3,
            global_subrs: Vec::new(),
            local_subrs_per_fd: vec![Vec::new(), Vec::new(), Vec::new()],
            glyphs: vec![
                SyntheticCffGlyph {
                    unicode: None,
                    advance_width: 500,
                    charstring: endchar.clone(),
                    fd_index: 0,
                },
                SyntheticCffGlyph {
                    unicode: Some('A'),
                    advance_width: 650,
                    charstring: endchar.clone(),
                    fd_index: 0,
                },
                SyntheticCffGlyph {
                    unicode: Some('B'),
                    advance_width: 650,
                    charstring: endchar.clone(),
                    fd_index: 1,
                },
                SyntheticCffGlyph {
                    unicode: Some('한'),
                    advance_width: 1000,
                    charstring: endchar.clone(),
                    fd_index: 2,
                },
                SyntheticCffGlyph {
                    unicode: Some('글'),
                    advance_width: 1000,
                    charstring: endchar,
                    fd_index: 2,
                },
            ],
        };

        let otf_bytes = build_synthetic_otf_cff(&spec).expect("build synthetic OTTO CFF");
        assert_eq!(&otf_bytes[0..4], b"OTTO");

        // Subset only 'A' (FD 0) and '한' (FD 2) -> unused FD 1 must be pruned!
        let subset = subset_otf_cff(&otf_bytes, &['A', '한'], &CffSubsetOptions::default())
            .expect("subset OTF CFF");
        assert_eq!(subset.glyph_count, 3); // .notdef + A + 한
        assert_eq!(subset.source_glyph_count, 5);
        assert_eq!(subset.retained_fd_count, 2);
        assert_eq!(subset.gid_map.get(&0), Some(&0));
        assert!(subset.unicode_to_cid.contains_key(&('A' as u32)));
        assert!(subset.unicode_to_cid.contains_key(&('한' as u32)));
        assert!(!subset.unicode_to_cid.contains_key(&('B' as u32)));

        let cmap_str = String::from_utf8_lossy(&subset.to_unicode_cmap);
        assert!(cmap_str.contains("begincmap"));
        assert!(cmap_str.contains("endcmap"));
        assert!(cmap_str.contains("D55C")); // U+D55C = '한'

        // Emit into PDF object writer and confirm Type0 + CIDFontType0C objects exist
        let mut writer = PdfObjectWriter::with_capacity(4096);
        let refs = emit_cff_font_objects(&mut writer, &subset, true);
        assert!(refs.type0_font_id > 0);
        assert!(refs.cid_font_id > 0);
        assert!(refs.font_file3_id > 0);
        assert!(refs.to_unicode_id > 0);
    }

    #[test]
    fn test_s01_05_raster_hint_gvar_msdf_atlas_and_woff2_full_pipeline() {
        // 1. WOFF2 transformed glyf/loca roundtrip -> parse back into GlyphOutline
        let h_pts: Vec<(i16, i16, bool)> = vec![
            (80, 0, true),
            (175, 0, true),
            (175, 320, true),
            (525, 320, true),
            (525, 0, true),
            (620, 0, true),
            (620, 720, true),
            (525, 720, true),
            (525, 405, true),
            (175, 405, true),
            (175, 720, true),
            (80, 720, true),
        ];
        let inputs = vec![
            GlyphTransformInput::Empty,
            GlyphTransformInput::Simple(SimpleGlyphInput {
                contours: vec![h_pts.clone()],
                instructions: Vec::new(),
                explicit_bbox: None,
                overlap_simple: false,
            }),
            GlyphTransformInput::Composite(CompositeGlyphInput {
                bbox: [80, 0, 720, 720],
                components: vec![CompositeComponent {
                    flags: 0x0001 | 0x0002,
                    glyph_index: 1,
                    arg1: 100,
                    arg2: 0,
                    transform_len: 0,
                    transform_raw: [0; 4],
                }],
                instructions: Vec::new(),
            }),
        ];
        let transformed = encode_transformed_glyf(&inputs, 0);
        let reconstructed = reconstruct_woff2_glyf_loca(&transformed).expect("reconstruct glyf");
        assert_eq!(reconstructed.num_glyphs, 3);
        let g1_outline = GlyphOutline::from_raw_glyf_simple(
            reconstructed.glyph_slice(1).expect("glyph 1"),
            1000,
            700.0,
            80.0,
        )
        .expect("parse reconstructed simple glyph");
        assert_eq!(g1_outline.contours[0].points.len(), h_pts.len());

        // Verify WOFF2 directory roundtrip + SFNT checksum invariant
        let woff2_entries = vec![
            Woff2TableEntry {
                tag: *b"glyf",
                flags: 10,
                known_tag_index: 10,
                transform_version: 0,
                is_transformed: true,
                orig_length: reconstructed.glyf.len() as u32,
                transform_length: Some(transformed.len() as u32),
            },
            Woff2TableEntry {
                tag: *b"loca",
                flags: 11,
                known_tag_index: 11,
                transform_version: 0,
                is_transformed: true,
                orig_length: reconstructed.loca.len() as u32,
                transform_length: Some(0),
            },
        ];
        let woff2_bin =
            encode_woff2_header_and_directory(0x0001_0000, 4096, &woff2_entries, &transformed);
        let dir = parse_woff2_directory(&woff2_bin).expect("parse woff2 dir");
        assert_eq!(dir.header.signature, WOFF2_SIGNATURE);
        assert_eq!(dir.tables.len(), 2);

        let mut sfnt_tables = BTreeMap::new();
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        sfnt_tables.insert(*b"head", head);
        sfnt_tables.insert(*b"glyf", reconstructed.glyf.clone());
        sfnt_tables.insert(*b"loca", reconstructed.loca.clone());
        let assembled_sfnt = assemble_sfnt_from_tables(0x0001_0000, &sfnt_tables);
        assert_eq!(sfnt_table_checksum(&assembled_sfnt, false), 0xB1B0_AFBA);

        // 2. gvar variation -> Auto-Hinting -> MSDF + Reconstruction Verification -> Atlas Pack
        let base_h = build_latin_h_outline(95.0);
        let n_pts = base_h.total_point_count();
        let mut gvar_builder = GvarBuilder::new(1, false);
        let bold_tuple = gvar_builder.add_shared_tuple(vec![1.0]);
        let mut dx = vec![0i32; n_pts + 4];
        let dy = vec![0i32; n_pts + 4];
        // Widen vertical stems and right advance by +24 units at wght=1.0
        dx[1] = 24;
        dx[2] = 24;
        dx[9] = 24;
        dx[10] = 24;
        dx[n_pts + 1] = 24;
        let gid = gvar_builder.push_glyph(GvarGlyphSpec {
            shared_points: Some(PointNumberSet::All),
            tuples: vec![GvarTupleSpec {
                peak: vec![1.0],
                shared_tuple_index: Some(bold_tuple),
                intermediate: None,
                private_points: None,
                deltas_x: dx,
                deltas_y: dy,
            }],
        });
        let gvar_bytes = gvar_builder.build();
        let gvar = GvarTable::parse(&gvar_bytes).expect("parse gvar");

        let cfg = GlyphRasterConfig::new(16.0, 1000)
            .with_hinting_mode(HintingMode::AutoFull)
            .with_script_hint(ScriptHintProfile::Latin)
            .with_sdf(SdfMode::Msdf, 4.0, 2)
            .with_variation_coords(vec![0.75]);
        let mut engine = FontRasterHintEngine::new(cfg.clone());
        engine.calibrate_latin_metrics(1000, 800.0, -200.0, 720.0, 520.0);

        let out = engine
            .process_glyph(
                gid,
                &base_h,
                Some(&gvar),
                Some(PhantomPoints::from_outline(&base_h)),
            )
            .expect("process_glyph");
        assert_eq!(
            out.variable_outline.as_ref().unwrap().applied_tuple_count,
            1
        );
        assert!(stem_grid_alignment_error(&out.hinted, StemOrientation::Vertical) < 1e-9);
        assert!(
            min_hinted_stem_width(&out.hinted, StemOrientation::Vertical).unwrap_or(0.0) >= 1.0
        );

        let msdf_report = verify_msdf_reconstruction(&out.hinted.outline, &out.sdf);
        assert!(msdf_report.checked_pixels > 0);
        assert!(
            msdf_report.sign_agreement_ratio >= 0.90,
            "MSDF sign agreement ratio too low: {}",
            msdf_report.sign_agreement_ratio
        );

        let hinted_plain = hint_glyph_outline(&base_h, &cfg);
        let sdf_plain = engine
            .generate_sdf(&hinted_plain.outline)
            .expect("sdf plain");
        let atlas = engine
            .pack_sdf_atlas(&[(1, &out.sdf), (2, &sdf_plain)], 256, 256, 2)
            .expect("pack atlas");
        assert_eq!(atlas.placements.len(), 2);
        assert_eq!(
            atlas.rgba8.len(),
            (atlas.width as usize) * (atlas.height as usize) * 4
        );
    }
}

// ============================================================================
// SECTION 2: LayoutV2, Knuth-Plass, GridComposer, 12-Plane Compositor, FlowPro & BookPro
// ============================================================================

mod section_02_layout_v2 {
    use super::build_rich_sample_document;
    use hwp2x::model::{Document, PageBinding};
    use hwp2x::paint::{PaintBrush, PaintColor, PaintCommand, validate_paint_document};
    use hwp2x::renderer::layout_v2::book_pro::{
        BackIndexConfig, BookBlock, BookChapter, BookComposerPro, BookFieldKind, BookProject,
        CaptionKind, ChapterRole, ChapterStartPolicy, DuplexPageSide, IndexPageEmphasis,
        LeaderStyle, TocListConfig, TocListGenerator, collapse_page_locators,
        korean_14_chosung_bucket,
    };
    use hwp2x::renderer::layout_v2::compositor::{
        CompositionPlane, PageCompositionSpec, PageCompositor, PlaneCommandBatch,
        PlaneVisibilityMask,
    };
    use hwp2x::renderer::layout_v2::flow_pro::{
        ColumnZoneSpec, DocumentEditOp, DropCapLineSpan, DropCapSpec, FlowBlock, FlowProConfig,
        FlowProEngine, FootnoteRefSpec, IncrementalBlockInput, IncrementalRelayoutConfig,
        IncrementalRelayoutEngine, SectionBreakKind, blocks_from_model_document,
    };
    use hwp2x::renderer::layout_v2::grid_composer::{
        BindingDirection, BleedBoxSpec, BookletSpreadConfig, CreepMode, FrameId, FrameInsets,
        LinkedFrameSpec, ThreadedBlock, build_facing_spreads, build_saddle_stitch_imposition,
        compose_thread, generate_crop_mark_commands, mm_to_px,
    };
    use hwp2x::renderer::layout_v2::solver::{
        FitnessClass, KnuthPlassConfig, LineWidthProfile, break_lines_greedy,
        items_from_hyphenated_words, items_from_word_widths, solve_knuth_plass,
    };
    use hwp2x::renderer::layout_v2::{CompatFlags, LayoutEngineV2, LayoutV2Options};
    use hwp2x::units::RectPx;

    #[test]
    fn test_s02_01_layout_v2_engine_compat_flags_and_knuth_plass_optimality() {
        let doc = build_rich_sample_document();
        let out = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
        assert!(out.paint_document.page_count() >= 1);
        assert_eq!(out.checkpoints.len(), out.paint_document.page_count());
        assert_eq!(std::mem::size_of::<CompatFlags>(), 20);
        let report = validate_paint_document(&out.paint_document);
        assert!(
            report.is_valid(),
            "LayoutV2 PaintDocument invalid: {:?}",
            report.issues
        );

        // Knuth-Plass total-fit optimality property: strictly beats greedy total demerits
        let words = [30.0, 28.0, 32.0, 24.0, 24.0, 48.0, 42.0];
        let items = items_from_word_widths(&words, 6.0, 3.0, 2.0);
        let widths = LineWidthProfile::Uniform(100.0);
        let kp_cfg = KnuthPlassConfig {
            pretolerance: 0.0,
            tolerance: 5.0,
            ..KnuthPlassConfig::default()
        };
        let kp_sol = solve_knuth_plass(&items, &widths, &kp_cfg);
        let greedy_sol = break_lines_greedy(&items, &widths, &kp_cfg);
        assert!(!kp_sol.lines.is_empty());
        assert!(kp_sol.total_demerits < greedy_sol.total_demerits);
        assert!(kp_sol.lines.iter().all(|l| !l.is_overfull));

        // Consecutive flagged hyphen demerit avoidance
        let hyph_words: [&[f64]; 5] = [&[38.0], &[32.0, 32.0], &[30.0], &[32.0, 32.0], &[40.0]];
        let hyph_items = items_from_hyphenated_words(&hyph_words, 6.0, 8.0, 2.0, 4.0, 50.0);
        let hyph_cfg = KnuthPlassConfig {
            pretolerance: 0.0,
            tolerance: 5.0,
            double_hyphen_demerits: 25_000.0,
            ..KnuthPlassConfig::default()
        };
        let hyph_sol = solve_knuth_plass(&hyph_items, &LineWidthProfile::Uniform(90.0), &hyph_cfg);
        assert!(
            !hyph_sol
                .lines
                .windows(2)
                .any(|w| w[0].flagged && w[1].flagged)
        );
        assert_eq!(FitnessClass::Tight.delta(FitnessClass::VeryLoose), 3);
    }

    #[test]
    fn test_s02_02_grid_composer_linked_frame_threading_and_booklet_spreads() {
        // Non-sequential magazine threading: Frame A (p0) -> Frame B (p3) -> Frame C (p1)
        let fa = LinkedFrameSpec::new(
            FrameId::new(1),
            0,
            RectPx {
                x: 20.0,
                y: 30.0,
                width: 220.0,
                height: 120.0,
            },
        )
        .with_insets(FrameInsets::uniform(10.0))
        .linked_to(FrameId::new(2));

        let fb = LinkedFrameSpec::new(
            FrameId::new(2),
            3,
            RectPx {
                x: 40.0,
                y: 50.0,
                width: 240.0,
                height: 100.0,
            },
        )
        .with_insets(FrameInsets::new(10.0, 10.0, 10.0, 10.0))
        .linked_to(FrameId::new(3));

        let fc = LinkedFrameSpec::new(
            FrameId::new(3),
            1,
            RectPx {
                x: 60.0,
                y: 40.0,
                width: 200.0,
                height: 120.0,
            },
        )
        .with_insets(FrameInsets::uniform(10.0));

        let blocks = vec![
            ThreadedBlock::from_line_heights(10, &[20.0; 5]),
            ThreadedBlock::from_line_heights(11, &[20.0; 4]),
            ThreadedBlock::from_line_heights(12, &[20.0; 4]),
        ];
        let thread_res = compose_thread(&[fc, fa, fb], FrameId::new(1), &blocks);
        assert!(!thread_res.cycle_detected);
        assert!(!thread_res.has_overflow());
        assert_eq!(thread_res.total_lines_placed, 13);
        assert_eq!(thread_res.frames.len(), 3);
        assert_eq!(thread_res.frames[1].page_index, 3);
        assert_eq!(thread_res.frames[2].page_index, 1);

        // 16-page saddle-stitch booklet with 3mm bleed + creep compensation + crop marks
        let booklet_cfg = BookletSpreadConfig {
            page_width_px: 450.0,
            page_height_px: 640.0,
            top_margin_px: 36.0,
            bottom_margin_px: 36.0,
            inside_margin_px: 32.0,
            outside_margin_px: 48.0,
            header_margin_px: 0.0,
            footer_margin_px: 0.0,
            binding_gutter_px: 14.0,
            binding: PageBinding::DuplexSided,
            binding_direction: BindingDirection::LeftToRight,
            total_pages: 16,
            paper_thickness_mm: 0.20,
            creep_mode: CreepMode::InwardTowardSpine,
            max_creep_override_px: None,
            bleed: BleedBoxSpec::standard_3mm().with_slug_mm(4.0),
            cover_starts_on_recto: true,
        };
        let spreads = build_facing_spreads(&booklet_cfg);
        assert_eq!(spreads.len(), 9);
        let center_spread = &spreads[4];
        let verso = center_spread.left_page.expect("center verso");
        let recto = center_spread.right_page.expect("center recto");
        let expected_creep = mm_to_px(0.60); // 3 inner steps * 0.20mm
        assert!((verso.creep_shift_x_px - expected_creep).abs() < 1e-5);
        assert!((recto.creep_shift_x_px + expected_creep).abs() < 1e-5);

        let sheets = build_saddle_stitch_imposition(&booklet_cfg);
        assert_eq!(sheets.len(), 4);
        assert_eq!(sheets[0].front_left_page, Some(15));
        assert_eq!(sheets[0].front_right_page, Some(0));
        assert!(sheets[3].creep_magnitude_px > sheets[0].creep_magnitude_px);

        let marks = generate_crop_mark_commands(center_spread, 12.0, 4.0);
        assert_eq!(marks.len(), 10);
    }

    #[test]
    fn test_s02_03_twelve_plane_page_compositor_z_order_and_visibility_mask() {
        let mut spec = PageCompositionSpec::a4(0);
        spec.paper_color = PaintColor::TRANSPARENT;

        // Submit all 12 planes in reversed order with plane index encoded in red channel
        for &plane in CompositionPlane::ALL.iter().rev() {
            let color = PaintColor::rgb(plane.index() as u8, 120, 210);
            spec.add_plane_batch(PlaneCommandBatch::new(
                format!("batch-{}", plane.label()),
                plane,
                vec![PaintCommand::FillRect {
                    rect: RectPx {
                        x: 80.0,
                        y: 80.0,
                        width: 50.0,
                        height: 50.0,
                    },
                    brush: PaintBrush::Solid(color),
                }],
            ));
        }

        let composed_all = PageCompositor::new().compose(&spec);
        assert_eq!(composed_all.stats.total_planes_evaluated, 12);
        assert_eq!(composed_all.stats.visible_planes, 12);
        assert!(composed_all.validate(None).is_valid());

        let emitted_all: Vec<usize> = composed_all
            .scene
            .flatten_to_commands()
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::FillRect {
                    brush: PaintBrush::Solid(c),
                    ..
                } if c.g == 120 && c.b == 210 => Some(usize::from(c.r)),
                _ => None,
            })
            .collect();
        assert_eq!(emitted_all, (0..12).collect::<Vec<_>>());

        // Mask out WatermarkBehind (3), MarginAnnotations (9), and CropBleedMarks (11)
        spec.visibility_mask = PlaneVisibilityMask::all()
            .without(CompositionPlane::WatermarkBehind)
            .without(CompositionPlane::MarginAnnotations)
            .without(CompositionPlane::CropBleedMarks);
        let composed_masked = PageCompositor::new().compose(&spec);
        assert_eq!(composed_masked.stats.visible_planes, 9);
        assert_eq!(composed_masked.stats.hidden_planes, 3);
        let emitted_masked: Vec<usize> = composed_masked
            .scene
            .flatten_to_commands()
            .iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::FillRect {
                    brush: PaintBrush::Solid(c),
                    ..
                } if c.g == 120 && c.b == 210 => Some(usize::from(c.r)),
                _ => None,
            })
            .collect();
        assert_eq!(emitted_masked, vec![0, 1, 2, 4, 5, 6, 7, 8, 10]);
        assert!(composed_masked.validate(None).is_valid());
    }

    #[test]
    fn test_s02_04_flow_pro_continuous_dropcap_dp_and_o1_incremental_relayout() {
        // 1. Model Document -> FlowPro bridge
        let demo = Document::sample_demo();
        let model_cfg = FlowProConfig::from_page_def(&demo.sections[0].page_def);
        let bridged_blocks = blocks_from_model_document(&demo, &model_cfg);
        assert!(!bridged_blocks.is_empty());

        // 2. Continuous 1-col -> 3-col balanced (with silhouette dropcap + footnote) -> 2-col asymmetric
        let cont_cfg = FlowProConfig::a4_default()
            .with_page_and_margins(700.0, 1000.0, 50.0, 50.0, 50.0, 50.0);
        let mut engine = FlowProEngine::new(cont_cfg);

        let mut hdr = FlowBlock::heading(1, 0, 1, vec![24.0; 2])
            .with_section_zone(ColumnZoneSpec::single_column(
                0,
                SectionBreakKind::Continuous,
                600.0,
            ))
            .with_text("Editorial Headline");
        hdr.space_before_px = 0.0;
        hdr.space_after_px = 10.0;

        let mut z3 = ColumnZoneSpec::equal_columns(1, SectionBreakKind::Continuous, 3, 600.0, 15.0);
        z3.bottom_spacing_px = 10.0;
        let b3 = FlowBlock::paragraph(2, 1, vec![20.0; 9])
            .with_section_zone(z3)
            .with_drop_cap(DropCapSpec::silhouette(
                "A",
                DropCapLineSpan::Lines3,
                6.0,
                0.0,
            ))
            .with_footnote(FootnoteRefSpec::new(1, 2, 30.0))
            .with_text("Three-column balanced editorial flow with drop-cap wrap");

        let z2 = ColumnZoneSpec::asymmetric_columns(
            2,
            SectionBreakKind::Continuous,
            vec![200.0, 380.0],
            vec![20.0],
        );
        let b2 = FlowBlock::paragraph(3, 2, vec![20.0; 6])
            .with_section_zone(z2)
            .with_text("Asymmetric closing sidebar");

        let cont_res = engine.layout_document(&[hdr, b3, b2]);
        assert_eq!(cont_res.pages.len(), 1);
        assert_eq!(cont_res.pages[0].distinct_zone_count(), 3);
        assert_eq!(cont_res.telemetry.same_page_section_transitions, 2);
        assert_eq!(cont_res.telemetry.dropcaps_resolved, 1);
        assert_eq!(cont_res.telemetry.stepped_dropcaps, 1);
        assert!(cont_res.telemetry.co_located_footnotes >= 1);

        // 3. 100-page O(1)-page incremental relayout early convergence
        let mut inc_engine = IncrementalRelayoutEngine::new(IncrementalRelayoutConfig {
            page_height_px: 320.0,
            content_width_px: 540.0,
            lookback_pages_for_keep: 1,
            enable_shift_detection: true,
            ..IncrementalRelayoutConfig::default()
        });
        let mut blocks: Vec<IncrementalBlockInput> = (0..400u64)
            .map(|i| {
                IncrementalBlockInput::paragraph(i + 1, 0, vec![20.0; 4], 0.0, 0.0, i * 37 + 1)
            })
            .collect();
        let full = inc_engine.layout_full(&blocks);
        assert_eq!(full.total_pages_after, 100);

        blocks[41].recompute_hash(777_777);
        let diff = inc_engine
            .relayout_after_edits(&blocks, &[DocumentEditOp::ModifyBlock { block_idx: 41 }]);
        assert!(diff.converged_early);
        assert_eq!(diff.repainted_pages, vec![10]);
        assert_eq!(diff.unchanged_pages.len(), 99);
        assert!(diff.early_stop_savings_ratio() >= 0.98);
    }

    #[test]
    fn test_s02_05_book_composer_pro_toc_korean_index_styleref_and_fixed_point() {
        let mut project = BookProject::new("한글 조판 엔진 백서");
        project.include_title_page = true;
        project.include_toc = true;
        project.include_lof = true;
        project.include_lot = true;
        project.include_back_index = true;

        let mut ch1 = BookChapter::new("ch-1", "1", "서론과 아키텍처");
        ch1.start_policy = Some(ChapterStartPolicy::StartOnRecto);
        ch1.restart_page_number = Some(1);
        ch1.push_block(BookBlock::Heading {
            level: 1,
            title: "고정점 조판 개요".to_string(),
            anchor_id: Some("h-intro".to_string()),
            number_text: Some("1.1".to_string()),
            style_name: Some("Heading 1".to_string()),
            suppress_from_toc: false,
        });
        ch1.push_block(BookBlock::DynamicField {
            field_id: "ref-fig2".to_string(),
            kind: BookFieldKind::PageRef {
                target_id: "fig-arch".to_string(),
                format_override: None,
            },
        });
        ch1.push_block(BookBlock::IndexMark {
            spec: "조판:고정점".to_string(),
            emphasis: IndexPageEmphasis::Bold,
            sort_key_override: None,
            cross_ref: None,
        });
        ch1.push_block(BookBlock::IndexMark {
            spec: "가나다 정렬".to_string(),
            emphasis: IndexPageEmphasis::Normal,
            sort_key_override: None,
            cross_ref: None,
        });

        let mut ch2 = BookChapter::new("ch-2", "2", "다중 장 상호참조");
        ch2.push_block(BookBlock::Heading {
            level: 1,
            title: "그림 및 표 목록".to_string(),
            anchor_id: Some("h-lists".to_string()),
            number_text: Some("2.1".to_string()),
            style_name: Some("Heading 1".to_string()),
            suppress_from_toc: false,
        });
        ch2.push_block(BookBlock::Caption {
            kind: CaptionKind::Figure,
            title: "전체 렌더링 아키텍처".to_string(),
            anchor_id: Some("fig-arch".to_string()),
            label_override: None,
            sequence_override: None,
            object_height_px: 160.0,
        });
        ch2.push_block(BookBlock::Caption {
            kind: CaptionKind::Table,
            title: "모듈별 벤치마크".to_string(),
            anchor_id: Some("tbl-bench".to_string()),
            label_override: None,
            sequence_override: None,
            object_height_px: 120.0,
        });

        let mut app = BookChapter::new("app-a", "A", "유니코드 초성 부록");
        app.role = ChapterRole::Appendix;
        app.push_block(BookBlock::Heading {
            level: 1,
            title: "14개 초성 매핑".to_string(),
            anchor_id: Some("h-app".to_string()),
            number_text: Some("A.1".to_string()),
            style_name: Some("Heading 1".to_string()),
            suppress_from_toc: false,
        });

        project.add_chapter(ch1);
        project.add_chapter(ch2);
        project.add_chapter(app);

        let mut composer = BookComposerPro::default();
        let result = composer.compose(&project);
        assert!(result.summary.convergence_status.is_converged());
        assert_eq!(result.summary.unresolved_ref_count, 0);
        assert_eq!(result.pages[0].display_page, "i");
        assert_eq!(result.summary.toc_entry_count, 3);
        assert_eq!(result.summary.lof_entry_count, 1);
        assert_eq!(result.summary.lot_entry_count, 1);
        assert!(result.summary.index_primary_entries >= 2);

        // Ch1 starts on Recto at display page "1" and forward PAGEREF resolves cleanly
        let ch1_range = result
            .summary
            .chapter_ranges
            .iter()
            .find(|r| r.chapter_id == "ch-1")
            .expect("ch-1 range");
        assert_eq!(ch1_range.start_display_page, "1");
        assert_eq!(
            result.pages[ch1_range.start_global_page_index]
                .running_chrome
                .side,
            DuplexPageSide::Recto
        );
        let fig_page = result
            .fixed_point
            .anchor_table
            .get("fig-arch")
            .expect("fig-arch")
            .display_page_text
            .clone();
        assert_eq!(
            result.fixed_point.resolved_fields.get("ref-fig2"),
            Some(&fig_page)
        );

        // Verify Korean 14-chosung bucketing & page range collapsing + TOC dot leaders
        assert_eq!(korean_14_chosung_bucket('가'), Some('ㄱ'));
        assert_eq!(korean_14_chosung_bucket('하'), Some('ㅎ'));
        let collapsed = collapse_page_locators(
            &[
                (None, 12, None, IndexPageEmphasis::Normal),
                (None, 13, None, IndexPageEmphasis::Normal),
                (None, 14, None, IndexPageEmphasis::Normal),
                (None, 22, None, IndexPageEmphasis::Bold),
            ],
            &BackIndexConfig::default(),
        );
        assert_eq!(collapsed.len(), 2);
        assert_eq!(collapsed[0].start_page, 12);
        assert_eq!(collapsed[0].end_page, 14);
        assert_eq!(collapsed[1].start_page, 22);

        // Bridge from canonical Document::sample_demo()
        let demo = Document::sample_demo();
        let demo_book = composer.compose_from_document(&demo);
        assert!(demo_book.summary.convergence_status.is_converged());
        let toc_cfg = TocListConfig::default_toc().with_leader_style(LeaderStyle::Dot);
        let toc_doc = TocListGenerator::new(toc_cfg).generate_toc_from_document(&demo, None);
        assert!(!toc_doc.title.is_empty());
    }
}

// ============================================================================
// SECTION 3: Table Layout Matrix, Nested/Split Adv, VisualFx & GridSolver Pro
// ============================================================================

mod section_03_table_layout {
    use hwp2x::model::fills::{CenterLineKind, DiagonalShape, DiagonalSpec, RichBorderEdge};
    use hwp2x::model::table::{Table, TableCell, TableRow, VerticalAlign};
    use hwp2x::paint::{PaintBrush, PaintColor, PaintCommand};
    use hwp2x::renderer::table_layout::adv::{
        MAX_ADV_NESTED_DEPTH, NestedCellSpec, NestedConstraintCache, NestedTableNode,
        NestedTableSolver, PageBreakMode, PageSplitConfig, RegionSequenceSpec, SplitCellContent,
        SplitRowSpec, SplitTableInput, TableNodeId, split_table_advanced,
    };
    use hwp2x::renderer::table_layout::grid::{CellPadding, TableGrid};
    use hwp2x::renderer::table_layout::grid_solver::{
        CellWritingMode, ColTrackSpec, CollapseBorderStyle, ColumnIntrinsicBounds,
        ColumnSolveInput, ConstrainedColConfig, CsvSpanMode, DiagonalClipSpec, FourSideBorderSpec,
        HeaderScope as GridHeaderScope, PdfUaTagKind, SlackDistributionPolicy, SpanWidthConstraint,
        TableCellConstraint, TableConstraintSpec, TableGridSolverPro, solve_constrained_columns,
    };
    use hwp2x::renderer::table_layout::matrix::{
        DecimalAlignConfig, DecimalColumnCellInput, HeaderHierarchy, HeaderScope,
        solve_decimal_column_default,
    };
    use hwp2x::renderer::table_layout::sizing::{
        ColumnSizingMode, RowHeightDistribution, position_table,
    };
    use hwp2x::renderer::table_layout::visual_fx::{
        BandedTableStyle, DataBarSpec, DiagonalHeaderSpec, DiagonalSplitMode, EmptyCellPolicy,
        IconSetFamily, IconSetSpec, SparklineGroup, SparklineGroupAxisMode, SparklineGroupMember,
        SparklineSeries, SparklineStyle, TableBandOptions, TableBandZone, emit_data_bar_commands,
        emit_diagonal_header_commands, emit_resolved_icon_cell, emit_sparkline_commands,
        evaluate_data_bar_range, evaluate_icon_set_range, layout_sparkline_group,
        rect_intersection_area, resolve_banded_cell_style, solve_diagonal_header,
        solve_sparkline_group_bounds,
    };
    use hwp2x::units::{ColorRef, HwpUnit, Margins, RectPx};

    fn make_tbl_cell(
        col: u16,
        row: u16,
        col_span: u16,
        row_span: u16,
        w: f64,
        h: f64,
        is_header: bool,
    ) -> TableCell {
        TableCell {
            col,
            row,
            col_span,
            row_span,
            width: HwpUnit::from_px(w),
            height: HwpUnit::from_px(h),
            border_fill_id: 1,
            margin: Margins::uniform(HwpUnit::ZERO),
            vertical_align: VerticalAlign::Center,
            is_header,
            formula: None,
            paragraphs: Vec::new(),
        }
    }

    fn build_chain_nested(depth_levels: usize, seed: u64) -> NestedTableNode {
        fn rec(cur: usize, max_d: usize, seed: u64) -> NestedTableNode {
            let mut node = NestedTableNode::new(TableNodeId::new(seed + cur as u64), 2, 2);
            node.header_row_count = 1;
            node.cells.push(NestedCellSpec::simple_text(
                0,
                0,
                0,
                &format!("H{cur}-A"),
                12.0,
            ));
            node.cells.push(NestedCellSpec::simple_text(
                1,
                0,
                1,
                &format!("H{cur}-B"),
                12.0,
            ));
            node.cells.push(NestedCellSpec::simple_text(
                2,
                1,
                0,
                &format!("L{cur}"),
                12.0,
            ));
            if cur < max_d {
                let child = rec(cur + 1, max_d, seed);
                node.cells
                    .push(NestedCellSpec::with_nested_table(3, 1, 1, child));
            } else {
                node.cells
                    .push(NestedCellSpec::simple_text(3, 1, 1, "Leaf", 12.0));
            }
            node
        }
        rec(0, depth_levels, seed)
    }

    #[test]
    fn test_s03_01_matrix_nested_header_hierarchy_and_decimal_column_alignment() {
        let rows = vec![
            TableRow {
                cells: vec![
                    make_tbl_cell(0, 0, 1, 2, 100.0, 40.0, true),
                    make_tbl_cell(1, 0, 2, 1, 200.0, 20.0, true),
                ],
            },
            TableRow {
                cells: vec![
                    make_tbl_cell(1, 1, 1, 1, 100.0, 20.0, true),
                    make_tbl_cell(2, 1, 1, 1, 100.0, 20.0, true),
                ],
            },
            TableRow {
                cells: vec![
                    make_tbl_cell(0, 2, 1, 1, 100.0, 24.0, true),
                    make_tbl_cell(1, 2, 1, 1, 100.0, 24.0, false),
                    make_tbl_cell(2, 2, 1, 1, 100.0, 24.0, false),
                ],
            },
        ];
        let labels = vec![
            "항목".to_string(),
            "2026년".to_string(),
            "상반기".to_string(),
            "하반기".to_string(),
            "매출액".to_string(),
            "1,234.50".to_string(),
            "98.5".to_string(),
        ];
        let mut table = Table::new_grid(1, 3, 3, HwpUnit::from_px(300.0));
        table.rows = rows;
        table.cell_spacing = HwpUnit::ZERO;

        let grid = TableGrid::from_table(&table, 0).expect("valid grid");
        let pos = position_table(
            grid,
            &[],
            &[],
            300.0,
            0.0,
            ColumnSizingMode::Fixed,
            RowHeightDistribution::Proportional,
        );
        let hier = HeaderHierarchy::resolve_with_options(&pos.grid, &labels, "fin", true);
        assert_eq!(hier.header_row_count, 2);
        assert_eq!(
            hier.column_path(1).unwrap().joined_path(" > "),
            "2026년 > 상반기"
        );
        assert_eq!(hier.node_for_cell(1).unwrap().scope, HeaderScope::ColGroup);
        let binding = hier.data_binding_for_cell(5).expect("cell 5 binding");
        assert!(binding.html_headers_attr().contains("fin-r0-c1"));

        // Decimal alignment property: all numeric rows share an identical decimal axis X!
        let dec_inputs = vec![
            DecimalColumnCellInput {
                row: 0,
                cell_index: 5,
                text: "1,234.50".to_string(),
                font_size_px: 12.0,
            },
            DecimalColumnCellInput {
                row: 1,
                cell_index: 6,
                text: "98.5".to_string(),
                font_size_px: 12.0,
            },
            DecimalColumnCellInput {
                row: 2,
                cell_index: 7,
                text: "(42.125)".to_string(),
                font_size_px: 12.0,
            },
        ];
        let dec_sol =
            solve_decimal_column_default(&dec_inputs, 100.0, &DecimalAlignConfig::default());
        assert_eq!(dec_sol.placements.len(), 3);
        let axis_x = dec_sol.placements[0].decimal_x_px.expect("axis");
        for p in &dec_sol.placements {
            assert!(p.is_numeric);
            assert!((p.decimal_x_px.unwrap() - axis_x).abs() < 1e-6);
        }
    }

    #[test]
    fn test_s03_02_adv_recursive_nested_table_solver_and_orphan_header_splitter() {
        // 4-level recursive nesting with bottom-up height propagation + depth-8 limit
        let root4 = build_chain_nested(3, 100);
        let solver = NestedTableSolver::default();
        let mut cache = NestedConstraintCache::new();
        let solved = solver
            .solve(&root4, 520.0, &mut cache)
            .expect("4-level solve");
        assert_eq!(solved.max_depth_reached, 3);
        assert_eq!(solved.total_nested_table_count(), 3);
        assert!(solved.total_width <= 520.0 + 1e-3);

        let root9 = build_chain_nested(MAX_ADV_NESTED_DEPTH + 1, 300);
        let solved9 = solver
            .solve(&root9, 640.0, &mut cache)
            .expect("depth-9 truncated");
        assert_eq!(solved9.max_depth_reached, MAX_ADV_NESTED_DEPTH);
        assert_eq!(solved9.truncated_children.len(), 1);

        // Orphan-header prevention when page 0 only fits header row without first body row
        let mut rows = vec![SplitRowSpec {
            row_index: 0,
            height: 30.0,
            is_header: true,
            cant_split: true,
            keep_with_next: false,
            numeric_values: Vec::new(),
        }];
        let mut cells = vec![SplitCellContent {
            cell_index: 0,
            origin_row: 0,
            origin_col: 0,
            row_span: 1,
            col_span: 1,
            x: 0.0,
            width: 300.0,
            padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
            is_header: true,
            cant_split: true,
            line_heights: vec![18.0],
            total_content_height: 18.0,
        }];
        for r in 1..5 {
            rows.push(SplitRowSpec {
                row_index: r,
                height: 40.0,
                is_header: false,
                cant_split: true,
                keep_with_next: false,
                numeric_values: Vec::new(),
            });
            cells.push(SplitCellContent {
                cell_index: r,
                origin_row: r,
                origin_col: 0,
                row_span: 1,
                col_span: 1,
                x: 0.0,
                width: 300.0,
                padding: CellPadding::new(4.0, 4.0, 4.0, 4.0),
                is_header: false,
                cant_split: true,
                line_heights: vec![20.0],
                total_content_height: 20.0,
            });
        }
        let split_in = SplitTableInput {
            row_count: 5,
            col_count: 1,
            total_width: 300.0,
            cell_spacing: 0.0,
            header_row_count: 1,
            rows,
            cells,
        };
        let regions = RegionSequenceSpec::single_column(50.0, 300.0, 300.0);
        let split_cfg = PageSplitConfig {
            break_mode: PageBreakMode::Table,
            repeat_header: true,
            orphan_header_guard: true,
            ..PageSplitConfig::default()
        };
        let split_out = split_table_advanced(&split_in, &regions, &split_cfg);
        assert!(split_out.orphan_header_prevented);
        assert_eq!(split_out.slices.len(), 1);
        assert_eq!(split_out.slices[0].page_index, 1);
    }

    #[test]
    fn test_s03_03_visual_fx_data_bars_icon_sets_and_shared_sparklines() {
        let cell = RectPx {
            x: 10.0,
            y: 10.0,
            width: 104.0,
            height: 22.0,
        };
        // 1. Mixed positive/negative Data Bar axis split
        let mut bar_spec = DataBarSpec::blue_gradient();
        bar_spec.inset_x_px = 2.0;
        let bar_cells = [(0, 0, cell, -40.0), (1, 0, cell, 0.0), (2, 0, cell, 60.0)];
        let bar_res = evaluate_data_bar_range(&bar_spec, &bar_cells, PaintColor::BLACK);
        assert_eq!(bar_res.len(), 3);
        assert!(bar_res[0].geometry.axis.visible);
        assert!(bar_res[0].geometry.negative);
        assert!(!bar_res[2].geometry.negative);
        assert!((bar_res[0].geometry.axis.normalized_position - 0.4).abs() < 1e-6);
        let bar_cmds = emit_data_bar_commands(&bar_res[2].geometry, &bar_spec);
        assert!(bar_cmds.iter().any(|c| matches!(
            c,
            PaintCommand::FillPath {
                brush: PaintBrush::LinearGradient { .. },
                ..
            } | PaintCommand::FillRect {
                brush: PaintBrush::LinearGradient { .. },
                ..
            }
        )));

        // 2. Vector Conditional Formatting Icon Sets (5-tier Arrows5)
        let icon_spec = IconSetSpec::new(IconSetFamily::Arrows5);
        let icon_cells = [
            (0, 1, cell, 10.0),
            (1, 1, cell, 35.0),
            (2, 1, cell, 55.0),
            (3, 1, cell, 78.0),
            (4, 1, cell, 96.0),
        ];
        let icons = evaluate_icon_set_range(&icon_spec, &icon_cells);
        assert_eq!(icons.len(), 5);
        assert!(icons[4].tier > icons[0].tier);
        let icon_cmds =
            emit_resolved_icon_cell(&icons[4], &icon_spec.palette, icon_spec.stroke_width_px);
        assert!(!icon_cmds.is_empty());

        // 3. Shared-axis Sparkline group (Gap vs Connect empty policies)
        let gap_style = SparklineStyle {
            empty_policy: EmptyCellPolicy::Gap,
            ..SparklineStyle::default()
        };
        let conn_style = SparklineStyle {
            empty_policy: EmptyCellPolicy::Connect,
            ..SparklineStyle::default()
        };
        let group = SparklineGroup {
            group_id: "kpi-row".to_string(),
            axis_mode: SparklineGroupAxisMode::SharedGroup,
            members: vec![
                SparklineGroupMember {
                    row: 0,
                    col: 2,
                    cell_rect: cell,
                    series: SparklineSeries::from_options(
                        vec![Some(10.0), None, Some(25.0), Some(18.0)],
                        gap_style,
                    ),
                },
                SparklineGroupMember {
                    row: 1,
                    col: 2,
                    cell_rect: cell,
                    series: SparklineSeries::from_options(
                        vec![Some(50.0), None, Some(100.0), Some(80.0)],
                        conn_style,
                    ),
                },
            ],
        };
        let (shared_min, shared_max) = solve_sparkline_group_bounds(&group).expect("shared bounds");
        assert!((shared_min - 10.0).abs() < 1e-6);
        assert!((shared_max - 100.0).abs() < 1e-6);
        let layouts = layout_sparkline_group(&group);
        assert_eq!(layouts[0].line_segments.len(), 2);
        assert_eq!(layouts[1].line_segments.len(), 1);
        let spark_cmds = emit_sparkline_commands(&layouts[1], &group.members[1].series.style);
        assert!(!spark_cmds.is_empty());
    }

    #[test]
    fn test_s03_04_visual_fx_diagonal_headers_and_12_zone_banded_priority() {
        let cell = RectPx {
            x: 40.0,
            y: 30.0,
            width: 160.0,
            height: 80.0,
        };
        // 4-label CrossX diagonal split must conserve cell area and produce disjoint safe boxes
        let cross_spec = DiagonalHeaderSpec::four_label_cross("상단", "우측", "하단", "좌측");
        let solved = solve_diagonal_header(cell, &cross_spec);
        assert_eq!(solved.regions.len(), 4);
        let total_area: f64 = solved.regions.iter().map(|r| r.area_px2).sum();
        assert!((total_area - cell.width * cell.height).abs() < 1e-3);
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert!(
                    rect_intersection_area(solved.regions[i].safe_box, solved.regions[j].safe_box)
                        <= 1e-9
                );
            }
        }
        let diag_cmds = emit_diagonal_header_commands(&solved, &cross_spec);
        assert_eq!(
            diag_cmds
                .iter()
                .filter(|c| matches!(c, PaintCommand::DrawText { .. }))
                .count(),
            4
        );

        // 3-label corner fan check
        let fan_spec = DiagonalHeaderSpec::three_label_fan(
            DiagonalSplitMode::CornerFanTopLeft,
            "분기",
            "지역",
            "지표",
        );
        let fan = solve_diagonal_header(cell, &fan_spec);
        assert_eq!(fan.regions.len(), 3);

        // 12-zone banded table priority cascade: TopLeftCorner > HeaderRow > FirstCol > OddRowBand > OddColBand
        let mut style = BandedTableStyle::office_blue_medium();
        style.options = TableBandOptions {
            header_row: true,
            total_row: true,
            first_col: true,
            last_col: true,
            row_stripes: true,
            col_stripes: true,
            header_row_count: 1,
            total_row_count: 1,
            row_band_size: 1,
            col_band_size: 1,
        };
        assert_eq!(
            resolve_banded_cell_style(0, 0, 1, 1, 5, 5, &style, None).winning_zone,
            TableBandZone::TopLeftCorner
        );
        assert_eq!(
            resolve_banded_cell_style(4, 4, 1, 1, 5, 5, &style, None).winning_zone,
            TableBandZone::BottomRightCorner
        );
        assert_eq!(
            resolve_banded_cell_style(1, 0, 1, 1, 5, 5, &style, None).winning_zone,
            TableBandZone::FirstCol
        );
        assert_eq!(
            resolve_banded_cell_style(1, 1, 1, 1, 5, 5, &style, None).winning_zone,
            TableBandZone::OddRowBand
        );
    }

    #[test]
    fn test_s03_05_grid_solver_active_set_qp_border_conflict_rotated_cells_and_aria() {
        // 1. Overlapping multi-span Active-Set QP column optimizer
        let qp_in = ColumnSolveInput {
            tracks: vec![ColTrackSpec::Auto; 4],
            intrinsics: vec![ColumnIntrinsicBounds::new(40.0, 90.0); 4],
            spans: vec![
                SpanWidthConstraint::new(1, 0, 2, 220.0, 230.0),
                SpanWidthConstraint::new(2, 1, 2, 210.0, 220.0),
                SpanWidthConstraint::new(3, 0, 3, 310.0, 320.0),
            ],
            config: ConstrainedColConfig {
                container_width_px: 400.0,
                slack_policy: SlackDistributionPolicy::HybridCssHancom,
                fit_exact_container: true,
                ..ConstrainedColConfig::default()
            },
        };
        let qp = solve_constrained_columns(&qp_in);
        assert!((qp.total_width_px - 400.0).abs() < 1e-3);
        assert!(qp.col_widths_px[0] + qp.col_widths_px[1] >= 220.0 - 1e-3);
        assert!(qp.col_widths_px[1] + qp.col_widths_px[2] >= 210.0 - 1e-3);
        assert!(qp.kkt.primal_feasibility_err < 1e-3);
        assert!(qp.hwp_widths.exact_sum_preserved);

        // 2. Full TableGridSolverPro: Fixed+Fr tracks, 90°-rotated headers, collapsed borders,
        // diagonal clip, Korean ARIA announcements, PDF/UA tree, CSV & Markdown
        let mut spec = TableConstraintSpec::new("c2_grid", 4, 3, 450.0);
        spec.caption = Some("2026년 부서별 실적 <요약>".to_string());
        spec.declared_header_rows = 2;
        spec.declared_header_cols = 1;
        spec.col_tracks = vec![
            ColTrackSpec::Fixed(90.0),
            ColTrackSpec::Fr(1.0),
            ColTrackSpec::Fr(1.0),
        ];
        let dbl = FourSideBorderSpec::uniform(
            CollapseBorderStyle::Double,
            HwpUnit::from_pt(1.5),
            ColorRef::rgb(20, 40, 120),
        );
        let thin = FourSideBorderSpec::uniform(
            CollapseBorderStyle::Solid,
            HwpUnit::from_pt(0.5),
            ColorRef::BLACK,
        );
        let mut c0 = TableCellConstraint::header(0, 0, 0, 2, 1, "구분", None).with_borders(dbl);
        c0.diagonal = Some(DiagonalClipSpec {
            cell_index: 0,
            slash: DiagonalSpec {
                shape: DiagonalShape::Slash,
                crooked: false,
                is_counter: false,
            },
            backslash: DiagonalSpec::default(),
            center_line: CenterLineKind::None,
            edge: RichBorderEdge::solid(HwpUnit::from_pt(0.5), ColorRef::rgb(120, 120, 120)),
            extra_inset_px: 0.0,
            emit_clip_commands: true,
        });
        let c1 =
            TableCellConstraint::header(1, 0, 1, 1, 2, "2026년", Some(GridHeaderScope::ColGroup))
                .with_width_bounds(Some(220.0), Some(260.0), None)
                .with_borders(dbl);
        let c2 = TableCellConstraint::header(2, 1, 1, 1, 1, "1분기", Some(GridHeaderScope::Col))
            .with_writing_mode(CellWritingMode::Rotate90Cw)
            .with_borders(thin);
        let c3 = TableCellConstraint::header(3, 1, 2, 1, 1, "2분기", Some(GridHeaderScope::Col))
            .with_writing_mode(CellWritingMode::Rotate90Cw)
            .with_borders(thin);
        let c4 = TableCellConstraint::header(4, 2, 0, 1, 1, "매출액", Some(GridHeaderScope::Row))
            .with_borders(thin);
        let c5 = TableCellConstraint::simple(5, 2, 1, "1,250억원").with_borders(thin);
        let c6 = TableCellConstraint::simple(6, 2, 2, "1,410억원").with_borders(thin);
        let mut c7 = TableCellConstraint::simple(7, 3, 0, "합계").with_borders(thin);
        c7.is_footer_summary = true;
        let mut c8 = TableCellConstraint::simple(8, 3, 1, "1,250억원").with_borders(thin);
        c8.is_footer_summary = true;
        let mut c9 = TableCellConstraint::simple(9, 3, 2, "1,410억원").with_borders(thin);
        c9.is_footer_summary = true;
        spec.cells = vec![c0, c1, c2, c3, c4, c5, c6, c7, c8, c9];

        let solved = TableGridSolverPro::default()
            .solve(&spec)
            .expect("grid solve");
        assert!(solved.stats.exact_hwp_width_preserved);
        assert_eq!(solved.stats.rotated_cell_count, 2);
        assert_eq!(solved.a11y.pdf_ua_tree.kind, PdfUaTagKind::Table);
        let cmds = solved.emit_paint_commands(15.0, 20.0);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, PaintCommand::ConcatTransform(_)))
        );

        let html = solved.export_html_aria();
        assert!(html.contains("role=\"table\""));
        assert!(html.contains("&lt;요약&gt;"));
        assert!(html.contains("scope=\"colgroup\""));
        let csv = solved.export_csv(CsvSpanMode::RepeatValue);
        assert!(csv.contains("\"1,250억원\""));
        let md = solved.export_markdown();
        assert!(md.contains("2026년 / 1분기"));
    }
}

// ============================================================================
// SECTION 4: Float Placement Pro, STR R-Tree, Minkowski Offset, Magnetic Snap & Anchor Migration
// ============================================================================

mod section_04_float_placement {
    use hwp2x::model::shapes::{HorzObjAlign, HorzRelTo, TextFlowSide, VertObjAlign, VertRelTo};
    use hwp2x::renderer::float_placement::anchor::{
        ContourPolygon, FloatMargins, FloatPlacementRequest, FloatWrapMode,
    };
    use hwp2x::renderer::float_placement::pro::{
        ColumnFloatRequest, ColumnSpanPolicy, MultiColumnFloatSolver, MultiColumnPageSpec,
    };
    use hwp2x::renderer::float_placement::solver_pro::{
        Aabb2D, AlignMode, AlignTarget, AnchorMigrationConfig, AnchorMigrationSolver,
        AutoPackConfig, ContourOffsetConfig, DistributeMode, FloatItemId, FloatItemSpec,
        MagneticSnapConfig, PackAlgorithm, PackSortHeuristic, PageLayoutFrame,
        ParagraphAnchorState, RTreeConfig, RTreeIndex, ResizeHandleKind, ResizeSnapRequest,
        SnapEnvironment, WrapBandQuery, align_items, auto_pack_floats, distribute_items,
        offset_contour_polygon, slice_contour_wrap_lanes, snap_drag_rect, snap_resize_rect,
    };
    use hwp2x::units::RectPx;
    use std::collections::BTreeSet;

    struct LcgRng(u64);
    impl LcgRng {
        fn new(seed: u64) -> Self {
            Self(seed)
        }
        fn next_f64(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        }
        fn range(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.next_f64()
        }
    }

    #[test]
    fn test_s04_01_float_pro_multi_column_spanning_and_exclusion_lanes() {
        let paper = RectPx {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 1000.0,
        };
        let page = RectPx {
            x: 50.0,
            y: 50.0,
            width: 700.0,
            height: 900.0,
        };
        let page_spec = MultiColumnPageSpec::equal_columns(0, paper, page, 3, 20.0, false);
        assert_eq!(page_spec.columns.len(), 3);
        let mut solver = MultiColumnFloatSolver::new(page_spec);

        let req = FloatPlacementRequest {
            id: 10,
            width: 460.0,
            height: 120.0,
            horz_rel_to: HorzRelTo::Column,
            horz_align: HorzObjAlign::Left,
            horz_offset: 0.0,
            vert_rel_to: VertRelTo::Para,
            vert_align: VertObjAlign::Top,
            vert_offset: 0.0,
            out_margin: FloatMargins::ZERO,
            wrap_mode: FloatWrapMode::Square,
            text_flow: TextFlowSide::BothSides,
            z_order: 0,
            allow_overlap: false,
            flow_with_text: true,
            clamp_to_bounds: true,
            local_contour: None,
            caption: None,
        };
        let col_req = ColumnFloatRequest::new(req.clone(), 0, 100.0, 1).with_span(
            ColumnSpanPolicy::SpanRange {
                start_col: 0,
                count: 2,
            },
        );
        let placed_res = solver.place_float(col_req);
        let placed = placed_res.as_placed().expect("spanning float must place");
        assert_eq!(placed.spanned_columns, vec![0, 1]);
        assert!(
            solver
                .available_segments_in_column(0, 110.0, 16.0)
                .is_empty()
        );
        assert!(
            solver
                .available_segments_in_column(1, 110.0, 16.0)
                .is_empty()
        );
        let col2_lanes = solver.available_segments_in_column(2, 110.0, 16.0);
        assert_eq!(col2_lanes.len(), 1);
        assert!((col2_lanes[0].0 - 530.0).abs() < 1e-5);

        // Next float in column 1 must push down below spanning float (y >= 220)
        let mut req2 = req;
        req2.id = 11;
        req2.width = 100.0;
        req2.height = 60.0;
        let placed2_res = solver.place_float(ColumnFloatRequest::new(req2, 1, 110.0, 2));
        let placed2 = placed2_res.as_placed().expect("col1 float pushes down");
        assert!(placed2.float_box.rect.y >= 220.0 - 1e-6);
    }

    #[test]
    fn test_s04_02_str_rtree_bulk_load_and_dynamic_insert_delete_oracle_parity() {
        let mut rng = LcgRng::new(0xC2_0402);
        let mut boxes = Vec::with_capacity(300);
        for id in 0..300u32 {
            boxes.push((
                Aabb2D::from_xywh(
                    rng.range(0.0, 800.0),
                    rng.range(0.0, 1200.0),
                    rng.range(10.0, 80.0),
                    rng.range(10.0, 80.0),
                ),
                id,
            ));
        }

        let str_tree = RTreeIndex::bulk_load_str(boxes.clone(), RTreeConfig::new(10, 4));
        assert_eq!(str_tree.len(), 300);
        str_tree
            .validate_invariants()
            .expect("STR R-Tree invariants must hold");

        for _ in 0..30 {
            let q = Aabb2D::from_xywh(
                rng.range(-20.0, 820.0),
                rng.range(-20.0, 1220.0),
                rng.range(20.0, 240.0),
                rng.range(20.0, 240.0),
            );
            let got: BTreeSet<u32> = str_tree
                .query_rect(q)
                .into_iter()
                .map(|e| e.value)
                .collect();
            let expected: BTreeSet<u32> = boxes
                .iter()
                .filter(|(b, _)| b.intersects(q))
                .map(|(_, id)| *id)
                .collect();
            assert_eq!(got, expected);
        }

        // Dynamic insert + delete with quadratic split & condense_tree
        let mut dyn_tree: RTreeIndex<u32> = RTreeIndex::with_config(RTreeConfig::new(6, 2));
        for &(b, id) in boxes.iter().take(100) {
            dyn_tree.insert(b, id);
        }
        assert_eq!(dyn_tree.len(), 100);
        let mut kept = Vec::new();
        for &(b, id) in boxes.iter().take(100) {
            if id % 2 == 1 {
                assert!(dyn_tree.remove(b, &id).is_some());
            } else {
                kept.push((b, id));
            }
        }
        assert_eq!(dyn_tree.len(), 50);
        dyn_tree.refresh_packed_bounds();
        dyn_tree
            .validate_invariants()
            .expect("dynamic R-Tree invariants after deletions");
        let q = Aabb2D::from_xywh(100.0, 100.0, 400.0, 400.0);
        let dyn_ids: BTreeSet<u32> = dyn_tree
            .query_rect(q)
            .into_iter()
            .map(|e| e.value)
            .collect();
        let kept_ids: BTreeSet<u32> = kept
            .iter()
            .filter(|(b, _)| b.intersects(q))
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(dyn_ids, kept_ids);
    }

    #[test]
    fn test_s04_03_minkowski_contour_offset_through_hole_collapse_and_wrap_lanes() {
        // Outer square [100..200]^2 with interior hole [130..170]^2 (40px wide)
        let frame = ContourPolygon::with_holes(
            vec![
                (100.0, 100.0),
                (200.0, 100.0),
                (200.0, 200.0),
                (100.0, 200.0),
            ],
            vec![vec![
                (130.0, 130.0),
                (170.0, 130.0),
                (170.0, 170.0),
                (130.0, 170.0),
            ]],
        );

        // Small 5px margin preserves interior hole -> 3 Through wrap lanes (left, inside hole, right)!
        let small_off = offset_contour_polygon(
            &frame,
            FloatMargins::uniform(5.0),
            ContourOffsetConfig::default(),
        );
        assert_eq!(small_off.outer_rings.len(), 1);
        assert_eq!(small_off.hole_rings.len(), 1);
        assert_eq!(small_off.collapsed_holes, 0);
        let through_slice = slice_contour_wrap_lanes(
            &small_off,
            FloatWrapMode::Through,
            TextFlowSide::BothSides,
            WrapBandQuery::new(145.0, 155.0, 0.0, 400.0, 8.0),
        );
        assert_eq!(through_slice.lanes.len(), 3);
        assert!(through_slice.lanes.iter().any(|l| l.inside_hole));

        // Large 25px margin (> half hole width 20px) collapses hole cleanly without inverted phantom!
        let large_off = offset_contour_polygon(
            &frame,
            FloatMargins::uniform(25.0),
            ContourOffsetConfig::default(),
        );
        assert_eq!(large_off.outer_rings.len(), 1);
        assert!(large_off.hole_rings.is_empty());
        assert_eq!(large_off.collapsed_holes, 1);
        let collapsed_slice = slice_contour_wrap_lanes(
            &large_off,
            FloatWrapMode::Through,
            TextFlowSide::BothSides,
            WrapBandQuery::new(145.0, 155.0, 0.0, 400.0, 8.0),
        );
        assert_eq!(collapsed_slice.lanes.len(), 2);
        assert!(collapsed_slice.lanes.iter().all(|l| !l.inside_hole));
    }

    #[test]
    fn test_s04_04_magnetic_snap_skyline_pack_and_cross_page_anchor_migration() {
        let paper = RectPx {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 800.0,
        };
        let page = RectPx {
            x: 40.0,
            y: 40.0,
            width: 520.0,
            height: 720.0,
        };
        let neighbors = vec![
            (
                FloatItemId(1),
                RectPx {
                    x: 60.0,
                    y: 120.0,
                    width: 60.0,
                    height: 60.0,
                },
            ),
            (
                FloatItemId(2),
                RectPx {
                    x: 160.0,
                    y: 120.0,
                    width: 60.0,
                    height: 60.0,
                },
            ),
        ];
        // Align & distribute invariance
        let aligned = align_items(&neighbors, AlignMode::Top, AlignTarget::SelectionBounds);
        assert_eq!(aligned.len(), 2);
        let dist = distribute_items(
            &[
                neighbors[0],
                neighbors[1],
                (
                    FloatItemId(3),
                    RectPx {
                        x: 300.0,
                        y: 120.0,
                        width: 60.0,
                        height: 60.0,
                    },
                ),
            ],
            DistributeMode::HorizontalGaps,
        );
        let g0 = dist[1].updated.x - (dist[0].updated.x + dist[0].updated.width);
        let g1 = dist[2].updated.x - (dist[1].updated.x + dist[1].updated.width);
        assert!((g0 - g1).abs() < 1e-6);

        // Magnetic drag equal-spacing snap + aspect-locked East resize snap
        let env = SnapEnvironment::new(paper, page, vec![page], neighbors);
        let snap_cfg = MagneticSnapConfig {
            snap_horz_grid: false,
            snap_baseline_grid: false,
            ..MagneticSnapConfig::default()
        };
        let drag = snap_drag_rect(
            &env,
            snap_cfg,
            FloatItemId(3),
            RectPx {
                x: 262.0,
                y: 121.0,
                width: 60.0,
                height: 60.0,
            },
        );
        assert!(drag.snapped_x);
        assert!((drag.snapped.x - 260.0).abs() < 1e-6);
        assert_eq!(drag.gap_brackets.len(), 1);

        let resize = snap_resize_rect(
            &env,
            snap_cfg,
            ResizeSnapRequest {
                id: FloatItemId(9),
                original: RectPx {
                    x: 360.0,
                    y: 300.0,
                    width: 160.0,
                    height: 80.0,
                },
                proposed: RectPx {
                    x: 360.0,
                    y: 300.0,
                    width: 197.0,
                    height: 80.0,
                },
                handle: ResizeHandleKind::East,
                lock_aspect_ratio: true,
                min_width: 20.0,
                min_height: 20.0,
            },
        );
        assert!(resize.snapped_x);
        assert!((resize.snapped.width - 200.0).abs() < 1e-6);
        assert!((resize.snapped.height - 100.0).abs() < 1e-6);

        // Skyline auto-packing guarantees zero pairwise overlaps
        let piled: Vec<(FloatItemId, RectPx)> = (0..18u32)
            .map(|id| {
                (
                    FloatItemId(id),
                    RectPx {
                        x: 50.0,
                        y: 50.0,
                        width: 70.0 + f64::from((id % 4) * 15),
                        height: 40.0 + f64::from((id % 3) * 12),
                    },
                )
            })
            .collect();
        let packed = auto_pack_floats(
            page,
            &piled,
            AutoPackConfig {
                algorithm: PackAlgorithm::SkylineTopLeft,
                sort: PackSortHeuristic::HeightDesc,
                gap_x: 6.0,
                gap_y: 6.0,
            },
        );
        assert_eq!(packed.placements.len(), 18);
        for i in 0..packed.placements.len() {
            let a = Aabb2D::from_rect_px(packed.placements[i].packed);
            for b in packed.placements.iter().skip(i + 1) {
                assert!(!a.overlaps_strict(Aabb2D::from_rect_px(b.packed), 1e-4));
            }
        }

        // Cross-page anchor migration + allow_overlap=false zero-overlap convergence
        let p0 = PageLayoutFrame::single_column(0, 600.0, 760.0, 50.0);
        let p1 = PageLayoutFrame::single_column(1, 600.0, 760.0, 50.0);
        let mut specs: Vec<FloatItemSpec> = (0..16u32)
            .map(|id| {
                let mut s = FloatItemSpec::new(
                    FloatItemId(id),
                    RectPx {
                        x: 100.0,
                        y: 100.0,
                        width: 120.0,
                        height: 60.0,
                    },
                );
                s.allow_overlap = false;
                s.wrap_margins = FloatMargins::uniform(4.0);
                s
            })
            .collect();
        specs.push(
            FloatItemSpec::new(
                FloatItemId(100),
                RectPx {
                    x: 80.0,
                    y: 620.0,
                    width: 100.0,
                    height: 80.0,
                },
            )
            .with_page(0, 0)
            .with_anchor(10, 600.0, false),
        );
        let anchors = vec![ParagraphAnchorState {
            para_id: 10,
            page_index: 1,
            column_index: 0,
            para_rect: RectPx {
                x: 50.0,
                y: 80.0,
                width: 500.0,
                height: 40.0,
            },
            line_rect: RectPx {
                x: 50.0,
                y: 80.0,
                width: 500.0,
                height: 20.0,
            },
            cell_bounds: None,
            cell_id: None,
        }];
        let mig = AnchorMigrationSolver::new(AnchorMigrationConfig::default()).solve(
            &[p0, p1],
            &specs,
            &anchors,
        );
        assert!(mig.convergence.converged_zero_overlap);
        let migrated_f = mig
            .placements
            .iter()
            .find(|p| p.id == FloatItemId(100))
            .expect("anchored float");
        assert_eq!(migrated_f.page_index, 1);
    }
}

// ============================================================================
// SECTION 5: Typeset UAX #14/#29, Optical, Vertical Tategaki/Old Hangul, UAX #9 BiDi & MicroPro
// ============================================================================

mod section_05_typeset {
    use hwp2x::model::{CharShape, DocInfo, FontFace, ScriptGroup};
    use hwp2x::renderer::font_env::FontCategory;
    use hwp2x::renderer::typeset::bidi_pro::{
        BaseDirection, BidiClass, BidiLevel, BidiParagraph, Direction, LogicalCaret, VisualRun,
        bidi_class, brackets_match, lookup_bidi_mirror, mirror_str,
    };
    use hwp2x::renderer::typeset::intl::{
        compose_old_hangul_text, default_english_hyphenator, shape_arabic_to_string,
    };
    use hwp2x::renderer::typeset::line_break::LineBreakKind;
    use hwp2x::renderer::typeset::micro_pro::{
        AkiYakumonoConfig, FontFallbackConfig, FontFallbackResolver, FontRef, HancomJustifyConfig,
        HancomJustifySolver, JustifyGlyphInput, JustifyLineContext, LineFitnessClass,
        MetricMatchMode, MicroAdjustmentReason, MicroQualityOptimizer, QualityLineSnapshot,
        RiverLadderConfig, TierCascadeStatus, UnicodeScriptBlock, WordSpaceGap,
        classify_unicode_script_block, classify_yakumono_char, detect_fitness_jumps,
        is_implicit_cjk_latin_boundary, solve_aki_yakumono_glyphs, text_to_aki_inputs,
    };
    use hwp2x::renderer::typeset::optical::{
        AdvancedRubyConfig, BaselineKind, BaselineScript, HzConfig, HzGlyphInput, OverhangContext,
        ProtrusionConfig, RubyMode, RubyNeighbor, RubyPairInput, dominant_baseline_for_script,
        lookup_optical_kerning_milli_em, snap_to_baseline_grid, solve_advanced_ruby,
        solve_hz_expansion, solve_line_protrusion,
    };
    use hwp2x::renderer::typeset::uax::{
        CjkPunctClass, LineBreakClass, PairBreakAction, Uax14Config, cjk_punct_class, count_words,
        line_break_class, line_break_opportunities_with_config, pair_break_action,
        segment_korean_eojeol, segment_sentences, segment_words,
    };
    use hwp2x::renderer::typeset::vert_pro::{
        BoutenConfig, BoutenGlyphCell, BoutenStyle, TCY_MIN_SCALE_X, TcyComposeConfig,
        TcyDetectionPolicy, TcyKind, TextOrientationPolicy, VertFontSupport, VerticalOrientation,
        VerticalWarichuConfig, compute_bouten_placements, detect_and_compose_tcy,
        layout_vertical_warichu, resolve_vertical_glyph, vertical_orientation,
    };

    #[test]
    fn test_s05_01_uax14_line_break_uax29_word_sentence_and_korean_eojeol() {
        assert_eq!(line_break_class('가'), LineBreakClass::H2);
        assert_eq!(line_break_class('각'), LineBreakClass::H3);
        assert_eq!(line_break_class('「'), LineBreakClass::OP);
        assert_eq!(cjk_punct_class('。'), CjkPunctClass::FullStop);
        assert_eq!(
            pair_break_action(LineBreakClass::OP, LineBreakClass::AL),
            PairBreakAction::Prohibited
        );
        assert_eq!(
            pair_break_action(LineBreakClass::BK, LineBreakClass::AL),
            PairBreakAction::Mandatory
        );

        let text = "한글 문서에서 「인용문」을 줄바꿈합니다. Dr. Kim visited Seoul in 2026!";
        let breaks = line_break_opportunities_with_config(text, &Uax14Config::default());
        assert!(!breaks.is_empty());
        // Must never break immediately after opening corner bracket 「
        let open_byte = text.find('「').expect("open bracket");
        let after_open = open_byte + '「'.len_utf8();
        assert!(
            !breaks.iter().any(|b| b.byte_offset == after_open),
            "UAX #14 must prohibit break immediately after 「"
        );

        let words = segment_words(text);
        assert!(count_words(text) >= 8);
        assert!(!words.is_empty());
        let sentences = segment_sentences(text);
        assert!(sentences.len() >= 2);

        let split = segment_korean_eojeol("문서에서는");
        assert!(!split.stem.is_empty());
    }

    #[test]
    fn test_s05_02_optical_protrusion_hz_expansion_kerning_and_advanced_ruby() {
        // 1. Margin protrusion for CJK opening bracket & full stop
        let prot_cfg = ProtrusionConfig::standard();
        let prot = solve_line_protrusion(
            Some(('「', 16.0)),
            Some(('。', 16.0)),
            40.0,
            400.0,
            &prot_cfg,
        );
        assert!((prot.left_hang_px - 8.0).abs() < 1e-6);
        assert!((prot.right_hang_px - 9.6).abs() < 1e-6);
        assert!((prot.effective_origin_x - 32.0).abs() < 1e-6);
        assert!((prot.effective_target_width_px - 417.6).abs() < 1e-6);

        // 2. Hz micro-expansion within ±2% discrete steps
        let hz_inputs: Vec<HzGlyphInput> = "Typography quality"
            .chars()
            .map(|c| HzGlyphInput::new(c, if c == ' ' { 4.0 } else { 8.0 }))
            .collect();
        let natural_w: f64 = hz_inputs.iter().map(|g| g.advance_px).sum();
        let hz = solve_hz_expansion(&hz_inputs, natural_w + 2.5, &HzConfig::standard());
        assert!(hz.width_delta_px > 0.0);
        assert!(hz.residual_slack_px.abs() < 2.5);

        // 3. Built-in optical kerning pair ('A','V') should kern negatively
        let av_kern = lookup_optical_kerning_milli_em('A', 'V');
        assert!(av_kern < 0, "expected negative AV kerning, got {av_kern}");

        // 4. Baseline alignment & grid snapping
        assert_eq!(
            dominant_baseline_for_script(BaselineScript::Devanagari),
            BaselineKind::Hanging
        );
        assert!((snap_to_baseline_grid(18.0, 0.0, 16.0) - 32.0).abs() < 1e-9);

        // 5. Mono vs Jukugo Ruby overhang over Hiragana/Hangul vs blocked over Kanji
        let mono_pairs = [RubyPairInput::new("漢", "かんじ")];
        let soft_ctx = OverhangContext {
            left: Some(RubyNeighbor::new('の', 16.0)),
            right: Some(RubyNeighbor::new('가', 16.0)),
            at_line_start: false,
            at_line_end: false,
        };
        let mono = solve_advanced_ruby(
            &mono_pairs,
            16.0,
            FontCategory::CjkSerif,
            false,
            &AdvancedRubyConfig::jlreq_klreq(RubyMode::Mono),
            &soft_ctx,
        );
        assert!(mono.base_expansion_px < 1e-6);
        assert!(mono.left_overhang_px > 0.0 && mono.right_overhang_px > 0.0);

        let jukugo_pairs = [
            RubyPairInput::new("日", "に"),
            RubyPairInput::new("本", "っぽん"),
        ];
        let kanji_ctx = OverhangContext {
            left: Some(RubyNeighbor::new('大', 16.0)),
            right: Some(RubyNeighbor::new('語', 16.0)),
            at_line_start: false,
            at_line_end: false,
        };
        let jukugo = solve_advanced_ruby(
            &jukugo_pairs,
            16.0,
            FontCategory::CjkSerif,
            false,
            &AdvancedRubyConfig::jlreq_klreq(RubyMode::Jukugo),
            &kanji_ctx,
        );
        let mono_compound = solve_advanced_ruby(
            &jukugo_pairs,
            16.0,
            FontCategory::CjkSerif,
            false,
            &AdvancedRubyConfig::jlreq_klreq(RubyMode::Mono),
            &kanji_ctx,
        );
        assert!(jukugo.effective_box_width_px <= mono_compound.effective_box_width_px + 1e-6);
    }

    #[test]
    fn test_s05_03_vertical_tategaki_uax50_tcy_warichu_bouten_and_old_hangul() {
        // 1. UAX #50 orientation table across U, R, Tu, Tr
        assert_eq!(vertical_orientation('한'), VerticalOrientation::U);
        assert_eq!(vertical_orientation('A'), VerticalOrientation::R);
        assert_eq!(vertical_orientation('。'), VerticalOrientation::Tu);
        assert_eq!(vertical_orientation('「'), VerticalOrientation::Tr);

        let vert_open = resolve_vertical_glyph(
            '「',
            TextOrientationPolicy::Mixed,
            VertFontSupport::VertFormsAvailable,
        );
        assert_eq!(vert_open.display_char, '\u{FE41}');
        assert!(vert_open.rotation_deg.abs() < 1e-9);

        // 2. 4-digit Tate-Chu-Yoko horizontal compression & boundaries
        let tcy_cfg = TcyComposeConfig::standard(16.0, FontCategory::CjkSans, false);
        let tcy = detect_and_compose_tcy(
            "2026년 AM 5% !?",
            TcyDetectionPolicy::digits_up_to_4_and_short_latin(),
            &tcy_cfg,
        );
        assert_eq!(tcy.len(), 4);
        assert_eq!(tcy[0].kind, TcyKind::Digits);
        assert!(tcy[0].scale_x >= TCY_MIN_SCALE_X - 1e-9 && tcy[0].scale_x < 0.85);

        // 3. Vertical Warichu two-column balance (RL-TB puts first column right of second)
        let warichu = layout_vertical_warichu(
            "조선시대훈민정음",
            &VerticalWarichuConfig::standard_rl_tb(20.0),
        );
        assert!(warichu.first_column.rel_center_x > warichu.second_column.rel_center_x);
        assert_eq!(warichu.first_column.text, "조선시대");
        assert_eq!(warichu.second_column.text, "훈민정음");

        // 4. Vertical Bouten right-rail placement skipping whitespace and punctuation
        let cells = vec![
            BoutenGlyphCell {
                char_index: 0,
                ch: '한',
                cell_center_x: 100.0,
                cell_center_y: 30.0,
                cell_width_px: 20.0,
                cell_height_px: 20.0,
            },
            BoutenGlyphCell {
                char_index: 1,
                ch: ' ',
                cell_center_x: 100.0,
                cell_center_y: 45.0,
                cell_width_px: 20.0,
                cell_height_px: 10.0,
            },
            BoutenGlyphCell {
                char_index: 2,
                ch: '글',
                cell_center_x: 100.0,
                cell_center_y: 60.0,
                cell_width_px: 20.0,
                cell_height_px: 20.0,
            },
        ];
        let marks = compute_bouten_placements(
            &cells,
            20.0,
            &BoutenConfig::vertical_right(BoutenStyle::FilledSesame),
        );
        assert_eq!(marks.len(), 2);
        assert!(marks[0].x > 110.0);

        // 5. Old Hangul geometric composition + English Liang hyphenator + Arabic shaping
        let old_text = "\u{1100}\u{119E}\u{11EB}\u{302E}한";
        let old_layouts = compose_old_hangul_text(old_text);
        assert_eq!(old_layouts.len(), 2);
        assert!(old_layouts[0].bangjeom_box.is_some());

        let hyph = default_english_hyphenator();
        let breaks = hyph.hyphenate_positions("internationalization");
        assert!(breaks.len() >= 3);
        let shaped_arab = shape_arabic_to_string("سلام");
        assert!(!shaped_arab.is_empty());
    }

    #[test]
    fn test_s05_04_full_uax9_bidi_bpa_mirroring_dual_caret_and_disjoint_selection() {
        assert_eq!(bidi_class('한'), BidiClass::L);
        assert_eq!(bidi_class('א'), BidiClass::R);
        assert_eq!(bidi_class('ع'), BidiClass::AL);
        assert!(brackets_match('\u{2329}', '\u{3009}'));
        assert_eq!(lookup_bidi_mirror('≤'), Some('≥'));
        assert_eq!(mirror_str("(a ≤ b)"), ")a ≥ b(");

        // L2 reversal + L4 mirroring under RTL base
        let rtl_expr = BidiParagraph::new("א (ב ≤ ג)", BaseDirection::Rtl);
        let rtl_line = rtl_expr.visual_line();
        assert_eq!(rtl_line.visual_text, "(ג ≥ ב) א");
        assert_eq!(rtl_line.visual_runs[0].mirrored_char_count, 3);

        // Mixed Hangul + Arabic + Numbers under AutoLtr
        let mixed = "한글 العربية 123 테스트";
        let para = BidiParagraph::new(mixed, BaseDirection::AutoLtr);
        assert_eq!(para.base_level, BidiLevel::LTR);
        assert!(para.has_rtl);
        let vis = para.visual_line();
        let total_bytes: usize = vis.visual_runs.iter().map(VisualRun::byte_len).sum();
        assert_eq!(total_bytes, mixed.len());

        // Disjoint visual selection rects + dual-caret directional boundary + monotonic arrow nav
        let text = "한A אב";
        let p2 = BidiParagraph::new(text, BaseDirection::Ltr);
        let mapper = p2.build_uniform_line_mapper(0..p2.char_len(), 10.0, 20.0);
        let sel = mapper.visual_selection_rects(3, 7);
        assert_eq!(sel.len(), 2);
        assert_eq!(sel[0].direction, Direction::Ltr);
        assert_eq!(sel[1].direction, Direction::Rtl);
        assert!(sel[1].x > sel[0].right_x() + 5.0);

        let dual = mapper.caret_placement(LogicalCaret::trailing(5));
        assert!(dual.is_directional_boundary);
        assert!(dual.secondary_x.is_some());

        let mut caret = mapper.move_caret_visual_home();
        let mut prev_x = mapper.caret_placement(caret).primary_x;
        for _ in 0..mapper.clusters().len() {
            caret = mapper.move_caret_visual_right(caret);
            let next_x = mapper.caret_placement(caret).primary_x;
            assert!(next_x > prev_x + 5.0);
            prev_x = next_x;
        }
    }

    #[test]
    fn test_s05_05_micro_pro_aki_yakumono_hancom_justify_rivers_and_font_fallback() {
        // 1. 18-class CJK-Latin aki + consecutive yakumono compression FSM
        let aki_in = text_to_aki_inputs("「한글」과English「테스트」。", 16.0);
        let aki_rep = solve_aki_yakumono_glyphs(&aki_in, &AkiYakumonoConfig::default());
        assert!(aki_rep.total_aki_added_px > 0.0);
        assert!(aki_rep.total_yakumono_collapsed_px > 0.0 || aki_rep.total_edge_trimmed_px > 0.0);

        // 2. Hancom 4-tier optical justification cascade
        let chars: Vec<char> = "한글 문장 정렬".chars().collect();
        let j_inputs: Vec<JustifyGlyphInput> = chars
            .iter()
            .enumerate()
            .map(|(i, &ch)| {
                let is_ws = ch == ' ';
                let adv = if is_ws {
                    4.0
                } else if classify_yakumono_char(ch).is_cjk_body() {
                    12.0
                } else {
                    6.0
                };
                let aki = if i > 0 && is_implicit_cjk_latin_boundary(chars[i - 1], ch) {
                    3.0
                } else {
                    0.0
                };
                JustifyGlyphInput {
                    ch,
                    script: if is_ws {
                        ScriptGroup::Hangul
                    } else {
                        classify_unicode_script_block(ch).to_hancom_script_group()
                    },
                    em_size_px: 12.0,
                    glyph_advance_px: adv,
                    aki_before_px: aki,
                    aki_stretch_cap_px: if aki > 0.0 { 1.5 } else { 0.0 },
                    aki_shrink_cap_px: if aki > 0.0 { 1.5 } else { 0.0 },
                    fixed_delta_px: 0.0,
                    is_whitespace: is_ws,
                    is_trailing_invisible: false,
                    hz_scalable: !is_ws,
                }
            })
            .collect();
        let j_solver = HancomJustifySolver::new(HancomJustifyConfig::hancom_publication());
        let j_res = j_solver.solve_line(&j_inputs, JustifyLineContext::soft_wrapped(0.0, 84.0));
        assert!(j_res.was_justified);
        assert_eq!(
            j_res.breakdown.status,
            TierCascadeStatus::SatisfiedAtTier1Space
        );
        assert!((j_res.final_width_px - 84.0).abs() < 1e-5);

        // 3. Fitness-contrast jump detection & deterministic quality optimizer
        let mk_line = |idx: usize, ratio: f64, gap_w: f64, bk: LineBreakKind| QualityLineSnapshot {
            line_index: idx,
            slot_x: 0.0,
            available_width_px: 300.0,
            final_width_px: 300.0,
            em_size_px: 14.0,
            line_height_px: 20.0,
            visible_char_count: 32,
            word_count: 3,
            last_word_width_px: 42.0,
            first_word_width_px: 38.0,
            break_kind: bk,
            ends_with_hyphen: false,
            leading_token: format!("l{idx}"),
            trailing_token: format!("t{idx}"),
            optical_adjustment_ratio: ratio,
            word_gaps: vec![
                WordSpaceGap::new(idx, 0, 5, 80.0, gap_w),
                WordSpaceGap::new(idx, 1, 12, 180.0, gap_w),
            ],
        };
        let q_lines = vec![
            mk_line(0, -0.80, 3.5, LineBreakKind::SoftWrap),
            mk_line(1, 1.35, 7.5, LineBreakKind::SoftWrap),
            mk_line(2, -0.75, 3.5, LineBreakKind::EndOfParagraph),
        ];
        let q_opt = MicroQualityOptimizer::new(RiverLadderConfig::publication_standard());
        let jumps = detect_fitness_jumps(&q_lines, q_opt.config());
        assert_eq!(jumps.len(), 2);
        assert_eq!(jumps[0].upper_fitness, LineFitnessClass::Tight);
        assert_eq!(jumps[0].lower_fitness, LineFitnessClass::VeryLoose);
        let q_rep = q_opt.analyze_and_optimize(&q_lines);
        assert!(q_rep.after.total_demerits < q_rep.before.total_demerits);
        assert!(
            q_rep.adjustments[1]
                .reasons
                .contains(&MicroAdjustmentReason::SmoothFitnessContrast)
        );

        // 4. Multi-script 7-language Hancom FontRef + metric-matched size-adjust
        let doc_info = DocInfo {
            fonts: vec![
                FontFace::new(0, "함초롬바탕").with_script(ScriptGroup::Hangul),
                FontFace::new(1, "Georgia").with_script(ScriptGroup::Latin),
                FontFace::new(2, "Noto Serif CJK KR").with_script(ScriptGroup::Hanja),
                FontFace::new(3, "Yu Mincho").with_script(ScriptGroup::Japanese),
                FontFace::new(4, "Noto Serif").with_script(ScriptGroup::Other),
                FontFace::new(5, "STIX Two Math").with_script(ScriptGroup::Symbol),
                FontFace::new(6, "DejaVu Sans Mono").with_script(ScriptGroup::User),
            ],
            ..DocInfo::default()
        };
        let cs = CharShape {
            font_ids: [0, 1, 2, 3, 4, 5, 6],
            ..CharShape::default()
        };
        let font_ref = FontRef::from_char_shape(&cs, Some(&doc_info));
        let resolver = FontFallbackResolver::new(FontFallbackConfig::publication_default());
        let (runs, summary) = resolver.resolve_runs("한글English漢字かなΩعאअ∑🚀", &font_ref, 16.0);
        assert!(runs.len() >= 8);
        assert!(summary.distinct_script_blocks >= 8);

        let math_ch = resolver.resolve_char(
            '∑',
            &FontRef::hancom_batang_serif(),
            16.0,
            Some(UnicodeScriptBlock::Hangul),
        );
        assert_eq!(
            math_ch.metric_adjustment.mode_used,
            MetricMatchMode::MathAxisCenter
        );
    }
}

// ============================================================================
// SECTION 6: Vector Engine, Sweepline Boolean, Cubic Offset, Calligraphic Brush & Arc Dashing
// ============================================================================

mod section_06_vector_engine {
    use hwp2x::paint::{
        FillRule, GradientStop, LineCap, LineJoin, PaintColor, PathVerb, StrokeStyle, VectorPath,
    };
    use hwp2x::renderer::vector_engine::boolean_pro::{
        BooleanEnginePro, CubicCurve, HobbyOptions, JoinStyle, MultiPolygon2D, Poly2D, Winding,
        fit_hobby_curve, intersect_cubic_cubic, offset_polygon,
    };
    use hwp2x::renderer::vector_engine::curves::{CubicBezier, KAPPA_90, Point2};
    use hwp2x::renderer::vector_engine::stroke_pro::{
        ArcDashConfig, BuiltInPattern, CalligraphicBrushConfig, CalligraphicNib, CubicOffsetConfig,
        PatternAlongPathConfig, TaperCapStyle, WidthProfile, analyze_cubic_curvature,
        convert_evenodd_to_nonzero, count_path_self_intersections, dash_path_pro, extract_subpaths,
        generate_pattern_along_path, measure_cubic_offset_hausdorff, offset_cubic_pro,
        stroke_calligraphic_path, stroke_calligraphic_with_pressure_path,
    };
    use hwp2x::renderer::vector_engine::{
        CoonsPatch, RgbaBuffer, rasterize_conical_gradient, stroke_to_fill_path, tessellate_path,
    };
    use hwp2x::units::RectPx;
    use std::f64::consts::{FRAC_PI_4, PI, TAU};

    #[test]
    fn test_s06_01_vector_engine_stroker_tessellator_and_gradient_mesh() {
        let mut rect = VectorPath::new();
        rect.move_to(10.0, 10.0)
            .line_to(110.0, 10.0)
            .line_to(110.0, 60.0)
            .line_to(10.0, 60.0)
            .close();
        let mesh = tessellate_path(&rect, FillRule::NonZero, 0.25);
        assert!(mesh.triangle_count() >= 2);
        let mesh_area = mesh.total_area();
        assert!(
            (mesh_area - 5000.0).abs() < 1.0,
            "expected area 5000, got {mesh_area}"
        );

        let style = StrokeStyle {
            width: 6.0,
            cap: LineCap::Round,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash_array: Vec::new(),
            dash_offset: 0.0,
        };
        let outline = stroke_to_fill_path(&rect, &style);
        assert!(!outline.is_empty());
        let stroke_mesh = tessellate_path(&outline, FillRule::NonZero, 0.25);
        assert!(stroke_mesh.triangle_count() >= 4);

        // Coons patch evaluation & conical gradient rasterization
        let patch = CoonsPatch {
            top: CubicBezier::new(
                Point2::new(0.0, 0.0),
                Point2::new(30.0, 0.0),
                Point2::new(70.0, 0.0),
                Point2::new(100.0, 0.0),
            ),
            right: CubicBezier::new(
                Point2::new(100.0, 0.0),
                Point2::new(100.0, 30.0),
                Point2::new(100.0, 70.0),
                Point2::new(100.0, 100.0),
            ),
            bottom: CubicBezier::new(
                Point2::new(100.0, 100.0),
                Point2::new(70.0, 100.0),
                Point2::new(30.0, 100.0),
                Point2::new(0.0, 100.0),
            ),
            left: CubicBezier::new(
                Point2::new(0.0, 100.0),
                Point2::new(0.0, 70.0),
                Point2::new(0.0, 30.0),
                Point2::new(0.0, 0.0),
            ),
            colors: [
                PaintColor::rgb(255, 0, 0),
                PaintColor::rgb(0, 255, 0),
                PaintColor::rgb(0, 0, 255),
                PaintColor::rgb(255, 255, 0),
            ],
        };
        let center = patch.eval_point(0.5, 0.5);
        assert!((center.x - 50.0).abs() < 1e-4 && (center.y - 50.0).abs() < 1e-4);

        let mut conical = RgbaBuffer::new(16, 16);
        rasterize_conical_gradient(
            &mut conical,
            RectPx {
                x: 0.0,
                y: 0.0,
                width: 16.0,
                height: 16.0,
            },
            8.0,
            8.0,
            0.0,
            &[
                GradientStop {
                    offset: 0.0,
                    color: PaintColor::rgb(255, 0, 0),
                },
                GradientStop {
                    offset: 1.0,
                    color: PaintColor::rgb(0, 0, 255),
                },
            ],
        );
        assert_eq!(conical.data.len(), 16 * 16 * 4);
    }

    #[test]
    fn test_s06_02_sweepline_boolean_area_conservation_xor_involution_and_poly_offset() {
        let engine = BooleanEnginePro::new();
        let a = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 10.0, 10.0));
        let b = MultiPolygon2D::from_poly(Poly2D::from_rect(4.0, 3.0, 10.0, 10.0));

        let u = engine.union(&a, &b);
        let inter = engine.intersection(&a, &b);
        let diff_ab = engine.difference(&a, &b);
        let xor_ab = engine.xor(&a, &b);
        let xor_ba = engine.xor(&b, &a);

        // Fundamental set-algebra area conservation properties
        assert!((inter.area() - 42.0).abs() < 1e-6);
        assert!((u.area() - 158.0).abs() < 1e-6);
        assert!((u.area() + inter.area() - (a.area() + b.area())).abs() < 1e-6);
        assert!((diff_ab.area() + inter.area() - a.area()).abs() < 1e-6);
        assert!((xor_ab.area() - xor_ba.area()).abs() < 1e-6);
        assert!((xor_ab.area() - (u.area() - inter.area())).abs() < 1e-6);
        assert!(engine.xor(&a, &a).is_empty());

        // Involution property: (A XOR B) XOR B == A
        let recovered = engine.xor(&xor_ab, &b);
        assert!((recovered.area() - a.area()).abs() < 1e-6);
        assert!(engine.symmetric_difference_area(&recovered, &a) < 1e-6);

        // Hole subtraction winding invariant (outer CCW, hole CW)
        let outer = MultiPolygon2D::from_poly(Poly2D::from_rect(0.0, 0.0, 20.0, 20.0));
        let cutout = MultiPolygon2D::from_poly(Poly2D::from_rect(5.0, 5.0, 10.0, 10.0));
        let frame = engine.difference(&outer, &cutout);
        assert_eq!(frame.polygons.len(), 1);
        assert_eq!(frame.polygons[0].holes.len(), 1);
        assert_eq!(frame.polygons[0].outer.winding(), Winding::Ccw);
        assert_eq!(frame.polygons[0].holes[0].winding(), Winding::Cw);
        assert!((frame.area() - 300.0).abs() < 1e-6);

        // Polygon offset (Miter outward +2 on 10x10 -> 14x14 = 196) + Bezier intersection + Hobby spline
        let inflated = offset_polygon(
            &Poly2D::from_rect(0.0, 0.0, 10.0, 10.0),
            2.0,
            JoinStyle::Miter { miter_limit: 4.0 },
        );
        assert!((inflated.area() - 196.0).abs() < 1e-4);

        let c1 = CubicCurve::new(
            Point2::new(0.0, 0.0),
            Point2::new(30.0, 100.0),
            Point2::new(70.0, 100.0),
            Point2::new(100.0, 0.0),
        );
        let c2 = CubicCurve::new(
            Point2::new(0.0, 80.0),
            Point2::new(30.0, -20.0),
            Point2::new(70.0, -20.0),
            Point2::new(100.0, 80.0),
        );
        let hits = intersect_cubic_cubic(&c1, &c2, 1e-5);
        assert_eq!(hits.len(), 2);

        let hobby = fit_hobby_curve(
            &[
                Point2::new(0.0, 0.0),
                Point2::new(40.0, 30.0),
                Point2::new(80.0, 0.0),
                Point2::new(120.0, 30.0),
            ],
            HobbyOptions::default(),
        );
        assert_eq!(hobby.len(), 3);
    }

    #[test]
    fn test_s06_03_tiller_hanson_cubic_offset_hausdorff_and_s_curve_inflection() {
        let r = 100.0;
        let k = r * KAPPA_90;
        let quarter = CubicBezier::new(
            Point2::new(r, 0.0),
            Point2::new(r, k),
            Point2::new(k, r),
            Point2::new(0.0, r),
        );
        let cfg = CubicOffsetConfig::with_tolerance(0.05);

        let out_res = offset_cubic_pro(&quarter, -15.0, &cfg);
        let h_out = measure_cubic_offset_hausdorff(&quarter, &out_res.cubics, -15.0, 16);
        assert!(
            h_out <= 0.1,
            "outward quarter-circle Hausdorff {h_out} > 0.1"
        );

        let in_res = offset_cubic_pro(&quarter, 15.0, &cfg);
        let h_in = measure_cubic_offset_hausdorff(&quarter, &in_res.cubics, 15.0, 16);
        assert!(h_in <= 0.1, "inward quarter-circle Hausdorff {h_in} > 0.1");

        // Symmetric S-curve with exact inflection at t=0.5 must split cleanly
        let s_curve = CubicBezier::new(
            Point2::new(0.0, 0.0),
            Point2::new(40.0, 80.0),
            Point2::new(60.0, -80.0),
            Point2::new(100.0, 0.0),
        );
        let analysis = analyze_cubic_curvature(&s_curve, 6.0);
        assert!(analysis.inflections.iter().any(|&t| (t - 0.5).abs() < 1e-4));

        for dist in [6.0, -6.0] {
            let s_off = offset_cubic_pro(&s_curve, dist, &cfg);
            assert!(s_off.cubics.len() >= 2);
            let h_err = measure_cubic_offset_hausdorff(&s_curve, &s_off.cubics, dist, 12);
            assert!(
                h_err <= 0.1,
                "S-curve offset ({dist}) Hausdorff {h_err} > 0.1"
            );
        }
    }

    #[test]
    fn test_s06_04_calligraphic_brush_arc_length_dashing_and_pentagram_untangling() {
        // 1. 45° Chisel nib 10:1 thick/thin contrast + stylus pressure curve
        let nib = CalligraphicNib::chisel(20.0, 0.1, 45.0);
        let t_par = Point2::new(FRAC_PI_4.cos(), FRAC_PI_4.sin());
        let t_perp = Point2::new(-FRAC_PI_4.cos(), FRAC_PI_4.sin());
        let mut p_thin = VectorPath::new();
        p_thin
            .move_to(0.0, 0.0)
            .line_to(100.0 * t_par.x, 100.0 * t_par.y);
        let mut p_thick = VectorPath::new();
        p_thick
            .move_to(0.0, 0.0)
            .line_to(100.0 * t_perp.x, 100.0 * t_perp.y);

        let flat_cfg = CalligraphicBrushConfig {
            start_cap: TaperCapStyle::Flat,
            end_cap: TaperCapStyle::Flat,
            fit_beziers: false,
            ..CalligraphicBrushConfig::calligraphic(0.08)
        };
        let r_thin = stroke_calligraphic_path(&p_thin, &nib, &flat_cfg);
        let r_thick = stroke_calligraphic_path(&p_thick, &nib, &flat_cfg);
        let contrast = r_thick.contours.area() / r_thin.contours.area().max(1e-9);
        assert!((contrast - 10.0).abs() <= 0.35);

        let mut wave = VectorPath::new();
        wave.move_to(0.0, 0.0)
            .cubic_to(50.0, 40.0, 100.0, -40.0, 150.0, 0.0);
        let full_p = WidthProfile::from_pressures(18.0, &[(0.0, 1.0), (1.0, 1.0)]);
        let light_p = WidthProfile::from_pressures(18.0, &[(0.0, 0.2), (0.5, 0.5), (1.0, 0.2)]);
        let ellip = CalligraphicNib::elliptical(18.0, 0.3, 45.0);
        let res_full = stroke_calligraphic_with_pressure_path(
            &wave,
            &ellip,
            &full_p,
            &CalligraphicBrushConfig::calligraphic(0.1),
        );
        let res_light = stroke_calligraphic_with_pressure_path(
            &wave,
            &ellip,
            &light_p,
            &CalligraphicBrushConfig::calligraphic(0.1),
        );
        assert!(res_full.contours.area() > res_light.contours.area() * 2.0);

        // 2. Exact 16-pt Gauss-Legendre arc-length dashing preserving CubicTo curves
        let r = 100.0;
        let k = r * KAPPA_90;
        let mut qcircle = VectorPath::new();
        qcircle.move_to(r, 0.0).cubic_to(r, k, k, r, 0.0, r);
        let dashed = dash_path_pro(&qcircle, &ArcDashConfig::standard(vec![10.0, 5.0], 3.0));
        assert!((dashed.total_arc_length - PI * 50.0).abs() <= 0.05);
        let subs = extract_subpaths(&dashed.path);
        assert!(subs.len() >= 10);
        let first_len: f64 = subs[0].segments.iter().map(|s| s.arc_length()).sum();
        assert!((first_len - 7.0).abs() <= 0.03);
        assert!(
            dashed
                .path
                .verbs
                .iter()
                .any(|v| matches!(v, PathVerb::CubicTo { .. }))
        );

        // Pattern-along-path border (Wave)
        let pat = generate_pattern_along_path(
            &qcircle,
            &PatternAlongPathConfig::new(BuiltInPattern::Wave {
                amplitude: 4.0,
                wavelength: 16.0,
            }),
        );
        assert!(!pat.path.is_empty());

        // 3. Pentagram EvenOdd -> NonZero self-intersection untangling
        let mut verts = [Point2::ZERO; 5];
        for (idx, v) in verts.iter_mut().enumerate() {
            let ang = PI * 0.5 + (idx as f64) * (TAU / 5.0);
            let (s, c) = ang.sin_cos();
            *v = Point2::new(60.0 * c, 60.0 * s);
        }
        let mut star = VectorPath::new();
        star.move_to(verts[0].x, verts[0].y);
        for &idx in &[2usize, 4, 1, 3] {
            star.line_to(verts[idx].x, verts[idx].y);
        }
        star.close();
        assert!(count_path_self_intersections(&star, 0.1) >= 5);
        let untangled = convert_evenodd_to_nonzero(&star, 0.1);
        assert_eq!(count_path_self_intersections(&untangled.path, 0.1), 0);
    }
}

// ============================================================================
// SECTION 7: Raster2D, ICC/3D LUT/Halftone/Prepress, SVG Filter DAG & 16-bit HDR Compositor
// ============================================================================

mod section_07_raster_2d {
    use hwp2x::model::color::Cmyk;
    use hwp2x::paint::{BlendMode, FillRule, PaintBrush, PaintColor, VectorPath};
    use hwp2x::renderer::raster_2d::SoftwareRasterizer;
    use hwp2x::renderer::raster_2d::color_mgmt::{
        BayerOrder, BlackPolicy, BlueNoiseMask, CmykScreenAngles, ErrorDiffusionKernel,
        IccColorSpace, IccProfile, Lut3D, LutInterpolation, PureKTextConfig, RenderingIntent,
        SpotFunction, TAC_LIMIT_COATED_SHEETFED, build_rich_black, clamp_tac, enforce_pure_k_text,
        halftone_bayer, halftone_cmyk_clustered_dot, halftone_error_diffusion, tac_percent,
    };
    use hwp2x::renderer::raster_2d::compositor_pro::{
        BackdropLayerStack, CompositeMode16, DitherConfig, DitherMethod, EdgeAddressMode,
        EwaKernel, Homography3x3, LayerDescriptor, LinearSurface16, Rgba16Premul, WarpConfig,
        WarpFilterMode, dither_surface_to_rgba8_straight, quantize_wu, resize_surface_ewa,
        warp_surface_homography, warp_surface_quad,
    };
    use hwp2x::renderer::raster_2d::filters_pro::{
        ChannelSelector, ColorMatrix5x4, DisplacementMapParams, EdgeMode, FeCompositeOp,
        FilterContext, FilterGraph, FilterGraphExecutor, FilterInput, FilterPrimitive,
        GaussianBlurParams, LightSource, RgbaImageBuf, SpecularLightingParams, TileMode,
        TileParams, fe_displacement_map, fe_tile, gaussian_blur_box_3pass, gaussian_blur_exact,
    };
    use hwp2x::renderer::raster_2d::spans::ScissorRect;
    use hwp2x::units::RectPx;

    fn mean_u8(buf: &[u8]) -> f64 {
        buf.iter().map(|&v| f64::from(v)).sum::<f64>() / (buf.len().max(1) as f64)
    }

    #[test]
    fn test_s07_01_software_rasterizer_paths_layers_and_filters_interop() {
        let mut rast = SoftwareRasterizer::new_with_color(64, 64, PaintColor::WHITE);
        let mut diamond = VectorPath::new();
        diamond
            .move_to(32.0, 8.0)
            .line_to(56.0, 32.0)
            .line_to(32.0, 56.0)
            .line_to(8.0, 32.0)
            .close();
        rast.fill_path(
            &diamond,
            FillRule::NonZero,
            &PaintBrush::Solid(PaintColor::rgb(30, 90, 210)),
        );
        rast.push_layer(0.5, BlendMode::Multiply);
        rast.fill_rect(
            RectPx {
                x: 16.0,
                y: 16.0,
                width: 32.0,
                height: 32.0,
            },
            &PaintBrush::Solid(PaintColor::rgb(220, 40, 40)),
        );
        rast.pop_layer();

        let center = rast.pixel_rgba(32, 32);
        let corner = rast.pixel_rgba(2, 2);
        assert_eq!(corner, [255, 255, 255, 255]);
        assert_ne!(center, [255, 255, 255, 255]);

        // Round-trip SoftwareRasterizer packed premultiplied buffer through filters_pro::RgbaImageBuf
        let img_buf =
            RgbaImageBuf::from_packed_premul(64, 64, rast.pixels_premul()).expect("from_packed");
        let straight = img_buf.to_straight();
        assert_eq!(straight.pixel(2, 2), Some([255, 255, 255, 255]));
    }

    #[test]
    fn test_s07_02_icc_profiles_tetrahedral_lut3d_halftone_and_cmyk_prepress() {
        // 1. ICC binary roundtrip + sRGB -> Display P3 tetrahedral 3D LUT preserving neutral gray axis!
        let srgb = IccProfile::srgb();
        let p3 = IccProfile::display_p3();
        let fogra = IccProfile::fogra39_cmyk();
        assert_eq!(
            IccProfile::parse(&fogra.to_bytes())
                .expect("parse fogra")
                .header
                .data_color_space,
            IccColorSpace::Cmyk
        );

        let lut = Lut3D::from_icc_profiles(&srgb, &p3, RenderingIntent::Perceptual, 17)
            .expect("build 17^3 LUT");
        let neutral = lut.eval([0.5, 0.5, 0.5], LutInterpolation::Tetrahedral);
        assert!((neutral[0] - neutral[1]).abs() < 1e-2);
        assert!((neutral[1] - neutral[2]).abs() < 1e-2);

        // 2. Bayer, Floyd-Steinberg, Blue-Noise & 4-plate CMYK clustered-dot halftoning energy conservation
        let gray128 = vec![128u8; 64 * 64];
        let bayer = halftone_bayer(&gray128, 64, 64, BayerOrder::Order8x8);
        assert!(bayer.iter().all(|&v| v == 0 || v == 255));
        assert!((mean_u8(&bayer) - 128.0).abs() <= 4.0);

        let fs =
            halftone_error_diffusion(&gray128, 64, 64, ErrorDiffusionKernel::FloydSteinberg, true);
        assert!((mean_u8(&fs) - 128.0).abs() <= 4.0);

        let bn_mask = BlueNoiseMask::generate(16, 0xCAFE_2026);
        let bn_out = bn_mask.halftone(&gray128, 64, 64);
        assert!((mean_u8(&bn_out) - 128.0).abs() <= 3.0);

        let cmyk_field = vec![Cmyk::new(0.45, 0.45, 0.45, 0.45); 64 * 64];
        let plates = halftone_cmyk_clustered_dot(
            &cmyk_field,
            64,
            64,
            30.0,
            300.0,
            CmykScreenAngles::classic(),
            SpotFunction::Euclidean,
        );
        assert_ne!(plates.cyan, plates.magenta);
        assert_ne!(plates.cyan, plates.black);

        // 3. Prepress TAC clamping (<= 300%) + Pure-K text enforcement
        let heavy = Cmyk::new(0.95, 0.90, 0.90, 0.95);
        assert!(tac_percent(heavy) > 360.0);
        let clamped = clamp_tac(heavy, TAC_LIMIT_COATED_SHEETFED);
        assert!(tac_percent(clamped) <= TAC_LIMIT_COATED_SHEETFED + 0.5);

        let rich = build_rich_black(BlackPolicy::RichBlackStandard);
        let pure_k = enforce_pure_k_text(rich, &PureKTextConfig::default());
        assert_eq!(pure_k.c, 0.0);
        assert_eq!(pure_k.m, 0.0);
        assert_eq!(pure_k.y, 0.0);
        assert!(pure_k.k > 0.9);
    }

    #[test]
    fn test_s07_03_svg_filter_dag_gaussian_energy_displacement_and_tile() {
        // Centered disk in 48x48 buffer
        let mut disk = RgbaImageBuf::new(48, 48).expect("alloc disk");
        for y in 0..48u32 {
            for x in 0..48u32 {
                let dx = x as f32 + 0.5 - 24.0;
                let dy = y as f32 + 0.5 - 24.0;
                if dx * dx + dy * dy <= 64.0 {
                    disk.set_pixel(x, y, [40, 140, 220, 255]);
                }
            }
        }
        let pm = disk.clone().into_premultiplied();
        let exact = gaussian_blur_exact(&pm, 5.0, 5.0, EdgeMode::None);
        let box3 = gaussian_blur_box_3pass(&pm, 5.0, 5.0, EdgeMode::None);
        assert!(exact.rms_diff(&box3).expect("rms") < 4.0);

        // 7-node SVG Filter DAG verifying topological execution + buffer pool recycling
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
                    surface_scale: 5.0,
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
            "masked",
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
        let mut exec = FilterGraphExecutor::new();
        let (out, rep) = exec
            .execute_with_context(&graph, &FilterContext::new(disk))
            .expect("execute DAG");
        assert_eq!(rep.execution_order.len(), 7);
        assert_eq!(rep.output_node, n6.0);
        assert!(rep.pool_stats.reuses > 0);
        assert_eq!((out.width, out.height), (48, 48));

        // Displacement map + mirrored feTile
        let mut dot = RgbaImageBuf::from_solid(16, 16, [0, 0, 0, 255]).expect("solid");
        dot.set_pixel(10, 8, [255, 255, 255, 255]);
        let map = RgbaImageBuf::from_solid(16, 16, [255, 128, 128, 255]).expect("map");
        let disp = fe_displacement_map(
            &dot,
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
        assert!(disp.pixel(6, 8).unwrap()[0] >= 245);

        let mut tile_src = RgbaImageBuf::new(4, 4).expect("tile");
        tile_src.set_pixel(1, 2, [42, 84, 168, 255]);
        let tiled = fe_tile(
            &tile_src,
            8,
            8,
            &TileParams::full(4, 4).with_mode(TileMode::MirrorXY),
        )
        .expect("tile");
        assert_eq!(tiled.pixel(6, 2), Some([42, 84, 168, 255]));
    }

    #[test]
    fn test_s07_04_hdr_linear16_banding_reduction_blue_noise_dither_and_wu_quantize() {
        let mut surf = LinearSurface16::new(256, 16).expect("surf");
        surf.fill_linear_gradient(
            surf.full_bounds(),
            0.0,
            0.0,
            256.0,
            0.0,
            Rgba16Premul::opaque(131, 131, 131),
            Rgba16Premul::opaque(2_621, 2_621, 2_621),
            CompositeMode16::default(),
        );
        let stats = surf.compute_stats();
        assert!(stats.unique_luma_levels >= 200);

        let dithered = dither_surface_to_rgba8_straight(
            &surf,
            &DitherConfig {
                method: DitherMethod::BlueNoise64,
                strength: 1.0,
                seed: 42,
                ..DitherConfig::default()
            },
        );
        assert_eq!(dithered.len(), 256 * 16 * 4);

        // Xiaolin Wu perceptual palette quantization <= 64 colors
        let mut colorful = LinearSurface16::new(32, 32).expect("colorful");
        colorful.fill_linear_gradient(
            colorful.full_bounds(),
            0.0,
            0.0,
            32.0,
            32.0,
            Rgba16Premul::opaque(60_000, 10_000, 5_000),
            Rgba16Premul::opaque(5_000, 20_000, 62_000),
            CompositeMode16::default(),
        );
        let pal = quantize_wu(&colorful, 64, false).expect("wu quantize");
        assert!(!pal.entries.is_empty() && pal.entries.len() <= 64);
    }

    #[test]
    fn test_s07_05_ewa_homography_antialiasing_and_tight_bounds_backdrop_layers() {
        // High-frequency 2x2 checkerboard warped under strong perspective keystone
        let mut checker = LinearSurface16::new(128, 128).expect("checker");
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
        let quad = [(26.0, 8.0), (54.0, 12.0), (76.0, 74.0), (4.0, 70.0)];
        let mut dst_near = LinearSurface16::new(80, 80).expect("near");
        let mut dst_ewa = LinearSurface16::new(80, 80).expect("ewa");
        let base_cfg = WarpConfig {
            edge_mode: EdgeAddressMode::TransparentBlack,
            anti_ringing: false,
            ..WarpConfig::default()
        };
        warp_surface_quad(
            &checker,
            &mut dst_near,
            quad,
            &WarpConfig {
                filter: WarpFilterMode::Nearest,
                ..base_cfg
            },
        )
        .expect("nearest");
        warp_surface_quad(
            &checker,
            &mut dst_ewa,
            quad,
            &WarpConfig {
                filter: WarpFilterMode::Ewa(EwaKernel::JincLanczos3),
                ..base_cfg
            },
        )
        .expect("ewa");

        let var_in_region = |s: &LinearSurface16| -> f64 {
            let mut vals = Vec::new();
            for y in 16..28u32 {
                for x in 30..50u32 {
                    let p = s.pixel(x, y).unwrap();
                    if p.a == u16::MAX {
                        vals.push(f64::from(p.r) / 65_535.0);
                    }
                }
            }
            let n = vals.len().max(1) as f64;
            let m = vals.iter().sum::<f64>() / n;
            vals.iter().map(|&v| (v - m) * (v - m)).sum::<f64>() / n
        };
        let v_near = var_in_region(&dst_near);
        let v_ewa = var_in_region(&dst_ewa);
        assert!(
            v_ewa < v_near * 0.2,
            "EWA must suppress perspective moiré ({v_ewa} vs {v_near})"
        );

        // Identity homography + EWA resize preserve mean luminance
        let mut dst_id = LinearSurface16::new(128, 128).expect("id");
        warp_surface_homography(&checker, &mut dst_id, &Homography3x3::identity(), &base_cfg)
            .expect("id warp");
        let down = resize_surface_ewa(&checker, 32, 32, EwaKernel::Lanczos3).expect("resize");
        assert_eq!((down.width(), down.height()), (32, 32));

        // Tight-bounds isolated BackdropLayerStack allocates only tight rect, 0 for OOB
        let root = LinearSurface16::from_solid(400, 300, Rgba16Premul::WHITE).expect("root");
        let mut stack = BackdropLayerStack::new(root);
        let tight = ScissorRect::new(100, 80, 40, 30);
        let mut desc = LayerDescriptor::new(tight);
        desc.opacity = 0.5;
        assert_eq!(stack.push_layer(desc).expect("push"), tight);
        stack.fill_rect_canvas(
            tight,
            Rgba16Premul::opaque(u16::MAX, 0, 0),
            CompositeMode16::default(),
        );
        stack.pop_layer().expect("pop");
        let bytes_before = stack.stats().tight_bytes_allocated;
        assert!(
            stack
                .push_layer(LayerDescriptor::new(ScissorRect::new(500, 500, 40, 30)))
                .is_ok()
        );
        stack.pop_layer().expect("pop oob");
        assert_eq!(stack.stats().tight_bytes_allocated, bytes_before);
    }
}

// ============================================================================
// SECTION 8: Shapes Presets, 3D/WordArt-24/Themes, SmartArt/A* & Technical Diagrams
// ============================================================================

mod section_08_shapes_diagrams {
    use hwp2x::paint::{
        GradientStop, PaintBrush, PaintColor, PaintPlane, SceneLayerTree, StrokeStyle, VectorPath,
        validate_scene_tree,
    };
    use hwp2x::renderer::shapes::diagram_pro::{
        DiagramEdge, DiagramGraph, DiagramKind, DiagramNode, DiagramProConfig, DiagramTheme,
        FishboneConfig, LaneOrientation, LayoutDirection, MindmapConfig, NodeShapeKind,
        SugiyamaConfig, SwimlaneBpmnConfig, SwimlaneSpec, layout_fishbone, layout_mindmap,
        layout_sugiyama, layout_swimlane_bpmn, render_diagram_to_scene,
    };
    use hwp2x::renderer::shapes::presets::{
        AdjustmentValues, PresetShapeKind, build_preset_geometry, render_preset_shape,
    };
    use hwp2x::renderer::shapes::render_pro::{
        CompoundLineKind, HatchPatternKind, HatchPatternSpec, LineEndMarkerKind, LineEndMarkerSpec,
        PerspectiveShadowProSpec, ProFillSpec, ProGradientSpec, ProStrokeSpec, ShapeEffectPipeline,
        ShapeRenderStyle, StrokeDashPreset, StyledShapeGeometry, ThemePalette, ThemePalettePreset,
        WarpPathOptions, WordArtSpec, WordArtWarpKind, render_styled_shape_to_scene,
        sample_warp_grid, warp_vector_path,
    };
    use hwp2x::renderer::shapes::smartart::{
        CycleConfig, CycleNode, MatrixCell, MatrixConfig, OrgChartConfig, OrgNode, PortSpec,
        ProcessConfig, ProcessStep, PyramidBand, PyramidConfig, RouterConfig, SmartArtDiagram,
        SmartArtTheme, VennConfig, VennRegionLabel, VennSet, polyline_intersects_any_obstacle,
        render_org_chart_to_scene, render_smartart, render_venn_to_scene, route_orthogonal_astar,
        venn_membership_mask,
    };
    use hwp2x::units::RectPx;

    #[test]
    fn test_s08_01_all_115_preset_shapes_geometry_ooxml_roundtrip_and_paint_emission() {
        let all = PresetShapeKind::all();
        assert!(all.len() >= 115);
        let bounds = RectPx {
            x: 20.0,
            y: 30.0,
            width: 160.0,
            height: 100.0,
        };
        let adj = AdjustmentValues::new();
        for &kind in all {
            let geom = build_preset_geometry(kind, bounds, &adj);
            assert!(!geom.path.is_empty() && geom.path.is_finite());
            assert!(geom.text_rect.width > 0.0 && geom.text_rect.height > 0.0);
            assert!(!geom.connection_sites.is_empty());
            assert_eq!(
                PresetShapeKind::from_ooxml_name(kind.ooxml_name()),
                Some(kind)
            );
            let (_, cmds) = render_preset_shape(
                kind,
                bounds,
                &adj,
                Some(PaintBrush::Solid(PaintColor::rgb(64, 128, 220))),
                Some((StrokeStyle::solid(1.5), PaintColor::BLACK)),
            );
            assert!(!cmds.is_empty());
        }
    }

    #[test]
    fn test_s08_02_render_pro_all_24_wordart_warps_hatch_themes_and_scene_validation() {
        assert_eq!(WordArtWarpKind::ALL.len(), 24);
        let bounds = RectPx {
            x: 40.0,
            y: 60.0,
            width: 240.0,
            height: 120.0,
        };
        for kind in WordArtWarpKind::ALL {
            let grid = sample_warp_grid(kind, bounds, kind.default_adjustments(), 8, 4);
            assert_eq!(grid.len(), 5);
            for row in &grid {
                for &(x, y) in row {
                    assert!(x.is_finite() && y.is_finite());
                }
            }
        }

        let rounded = VectorPath::from_rounded_rect(0.0, 0.0, 200.0, 80.0, 14.0, 14.0);
        let warped = warp_vector_path(
            &rounded,
            RectPx {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 80.0,
            },
            bounds,
            WordArtWarpKind::ArchUp,
            WordArtWarpKind::ArchUp.default_adjustments(),
            WarpPathOptions::default(),
        );
        assert!(warped.len() > rounded.len() && warped.is_finite());

        // Compose WordArt + Hatch Card + Compound Arrow into a validated SceneLayerTree
        let mut tree = SceneLayerTree::new(0, 794.0, 1123.0);
        let palette = ThemePalette::from_preset(ThemePalettePreset::WarmEditorial);
        let wa_geom =
            StyledShapeGeometry::WordArt(WordArtSpec::new("HWPX Studio", WordArtWarpKind::ArchUp));
        let wa_style = ShapeRenderStyle::new()
            .with_fill(ProFillSpec::Gradient(ProGradientSpec::linear(
                90.0,
                vec![
                    GradientStop::new(0.0, palette.accent1),
                    GradientStop::new(1.0, palette.accent2),
                ],
            )))
            .with_stroke(ProStrokeSpec::solid(palette.dk1, 1.25))
            .with_effects(
                ShapeEffectPipeline::new()
                    .with_perspective_shadow(PerspectiveShadowProSpec::default()),
            );
        render_styled_shape_to_scene(
            &mut tree,
            PaintPlane::FloatOverlay,
            &wa_geom,
            bounds,
            &wa_style,
            &palette,
        );

        let card_style = ShapeRenderStyle::new()
            .with_fill(ProFillSpec::Hatch(HatchPatternSpec::new(
                HatchPatternKind::Weave,
                palette.accent3,
                Some(palette.lt2),
            )))
            .with_stroke(
                ProStrokeSpec::solid(palette.dk2, 3.0)
                    .with_compound(CompoundLineKind::Triple)
                    .with_dash(StrokeDashPreset::DashDot)
                    .with_markers(
                        LineEndMarkerSpec::new(LineEndMarkerKind::OpenDiamond),
                        LineEndMarkerSpec::new(LineEndMarkerKind::Stealth),
                    ),
            );
        render_styled_shape_to_scene(
            &mut tree,
            PaintPlane::FlowContent,
            &StyledShapeGeometry::RoundedRect { rx: 12.0, ry: 12.0 },
            RectPx {
                x: 80.0,
                y: 220.0,
                width: 240.0,
                height: 120.0,
            },
            &card_style,
            &palette,
        );
        let rep = validate_scene_tree(&tree, None);
        assert!(rep.is_valid(), "render_pro scene invalid: {:?}", rep.issues);
        assert!(!tree.flatten_to_commands().is_empty());
    }

    #[test]
    fn test_s08_03_smartart_org_chart_venn_dispatcher_and_astar_obstacle_router() {
        let theme = SmartArtTheme::default();
        let bounds = RectPx {
            x: 0.0,
            y: 0.0,
            width: 520.0,
            height: 360.0,
        };

        // 1. Reingold-Tilford OrgChart with assistant + zero pairwise overlap
        let org = OrgNode::new("ceo", "CEO")
            .add_child(OrgNode::assistant("asst", "Chief of Staff"))
            .add_child(
                OrgNode::new("vp1", "VP Eng")
                    .add_child(OrgNode::new("m1", "Core"))
                    .add_child(OrgNode::new("m2", "Render")),
            )
            .add_child(OrgNode::new("vp2", "VP Product").add_child(OrgNode::new("pm1", "Docs")));
        let (org_layout, org_scene) =
            render_org_chart_to_scene(&org, &OrgChartConfig::default(), &theme);
        assert_eq!(org_layout.nodes.len(), 7);
        assert_eq!(org_layout.connectors.len(), 6);
        assert!(validate_scene_tree(&org_scene, None).is_valid());

        // 2. 3-set Venn membership masks
        let sets3 = vec![VennSet::new("A"), VennSet::new("B"), VennSet::new("C")];
        let labels3 = vec![VennRegionLabel::new(0b111, "Core")];
        let (v3, s3) =
            render_venn_to_scene(&sets3, &labels3, bounds, &VennConfig::default(), &theme);
        assert_eq!(v3.circles.len(), 3);
        assert_eq!(
            venn_membership_mask(v3.intersection_labels[0].center, &v3.circles),
            0b111
        );
        assert!(validate_scene_tree(&s3, None).is_valid());

        // 3. Unified dispatcher across Process/Cycle/Matrix/Pyramid
        let diagrams = [
            SmartArtDiagram::ChevronFlow {
                steps: vec![ProcessStep::new("Plan"), ProcessStep::new("Ship")],
                config: ProcessConfig::default(),
            },
            SmartArtDiagram::CircularCycle {
                nodes: vec![
                    CycleNode::new("1"),
                    CycleNode::new("2"),
                    CycleNode::new("3"),
                ],
                config: CycleConfig::default(),
            },
            SmartArtDiagram::Matrix {
                cells: vec![
                    MatrixCell::new("Q1"),
                    MatrixCell::new("Q2"),
                    MatrixCell::new("Q3"),
                    MatrixCell::new("Q4"),
                ],
                config: MatrixConfig::default(),
            },
            SmartArtDiagram::Pyramid {
                bands: vec![PyramidBand::new("Vision"), PyramidBand::new("Execution")],
                config: PyramidConfig::default(),
            },
        ];
        for d in &diagrams {
            let sc = render_smartart(d, bounds, &theme);
            assert!(validate_scene_tree(&sc, None).is_valid());
        }

        // 4. A* Obstacle-Avoiding Orthogonal Connector Router
        let obstacles = vec![RectPx {
            x: 120.0,
            y: 60.0,
            width: 80.0,
            height: 120.0,
        }];
        let routed = route_orthogonal_astar(
            PortSpec::free((40.0, 120.0)),
            PortSpec::free((280.0, 120.0)),
            &obstacles,
            &[],
            &RouterConfig::default(),
        );
        assert!(routed.points.len() >= 4);
        assert!(!polyline_intersects_any_obstacle(
            &routed.points,
            &obstacles
        ));
        for seg in routed.points.windows(2) {
            let dx = (seg[1].0 - seg[0].0).abs();
            let dy = (seg[1].1 - seg[0].1).abs();
            assert!(dx <= 1e-5 || dy <= 1e-5, "A* segment not orthogonal");
        }
    }

    #[test]
    fn test_s08_04_sugiyama_cyclic_flowchart_dag_and_scene_emission() {
        let mut g = DiagramGraph::new(DiagramKind::Flowchart)
            .with_title("CI/CD Feedback Loop")
            .with_direction(LayoutDirection::TopToBottom);
        g.add_node(DiagramNode::new("start", "Trigger").with_shape(NodeShapeKind::Stadium))
            .add_node(DiagramNode::new("build", "Build"))
            .add_node(DiagramNode::new("test", "Test").with_shape(NodeShapeKind::Diamond))
            .add_node(DiagramNode::new("fix", "Retry"))
            .add_node(DiagramNode::new("prod", "Deploy").with_shape(NodeShapeKind::Stadium));
        g.add_edge(DiagramEdge::new("start", "build").with_label("commit"))
            .add_edge(DiagramEdge::new("build", "test"))
            .add_edge(DiagramEdge::new("test", "fix").with_label("fail"))
            .add_edge(DiagramEdge::new("fix", "build").with_label("retry")) // back-edge cycle
            .add_edge(DiagramEdge::new("test", "prod").with_label("pass"));

        let res = layout_sugiyama(&g, &SugiyamaConfig::default(), &DiagramTheme::default());
        assert_eq!(res.diagram.nodes.len(), 5);
        assert!(!res.reversed_edges.is_empty());
        assert!(res.diagram.pairwise_node_overlaps(1e-3).is_empty());

        let scene = render_diagram_to_scene(&res.diagram, &DiagramProConfig::default());
        assert!(validate_scene_tree(&scene, None).is_valid());
        assert!(!scene.flatten_to_commands().is_empty());
    }

    #[test]
    fn test_s08_05_mindmap_ishikawa_fishbone_and_three_swimlane_bpmn() {
        let theme = DiagramTheme::default();
        let cfg = DiagramProConfig::default();

        // 1. Mindmap layout
        let mut mm = DiagramGraph::new(DiagramKind::Mindmap).with_root("root");
        mm.add_node(DiagramNode::new("root", "HWP2X").with_shape(NodeShapeKind::MindmapRoot))
            .add_node(DiagramNode::new("b1", "Parser").with_shape(NodeShapeKind::MindmapBranch))
            .add_node(DiagramNode::new("b2", "Layout").with_shape(NodeShapeKind::MindmapBranch))
            .add_node(DiagramNode::new("b3", "Paint").with_shape(NodeShapeKind::MindmapBranch))
            .add_node(DiagramNode::new("b4", "Backends").with_shape(NodeShapeKind::MindmapBranch));
        mm.add_edge(DiagramEdge::new("root", "b1"))
            .add_edge(DiagramEdge::new("root", "b2"))
            .add_edge(DiagramEdge::new("root", "b3"))
            .add_edge(DiagramEdge::new("root", "b4"));
        let mm_res = layout_mindmap(&mm, &MindmapConfig::default(), &theme);
        assert_eq!(mm_res.diagram.nodes.len(), 5);
        assert!(mm_res.diagram.pairwise_node_overlaps(1e-3).is_empty());
        assert!(
            validate_scene_tree(&render_diagram_to_scene(&mm_res.diagram, &cfg), None).is_valid()
        );

        // 2. 60° Ishikawa Fishbone cause-and-effect
        let mut fb = DiagramGraph::new(DiagramKind::Fishbone).with_root("head");
        fb.add_node(DiagramNode::new("head", "Latency").with_shape(NodeShapeKind::FishboneHead))
            .add_node(DiagramNode::new("c1", "Fonts").with_shape(NodeShapeKind::FishboneCategory))
            .add_node(DiagramNode::new("c2", "Layout").with_shape(NodeShapeKind::FishboneCategory))
            .add_node(DiagramNode::new("c3", "Raster").with_shape(NodeShapeKind::FishboneCategory))
            .add_node(DiagramNode::new("c4", "IO").with_shape(NodeShapeKind::FishboneCategory))
            .add_node(DiagramNode::new("t1", "Unindexed cmap"))
            .add_node(DiagramNode::new("t2", "Full repaint"));
        fb.add_edge(DiagramEdge::new("c1", "head"))
            .add_edge(DiagramEdge::new("c2", "head"))
            .add_edge(DiagramEdge::new("c3", "head"))
            .add_edge(DiagramEdge::new("c4", "head"))
            .add_edge(DiagramEdge::new("t1", "c1"))
            .add_edge(DiagramEdge::new("t2", "c2"));
        let fb_res = layout_fishbone(
            &fb,
            &FishboneConfig {
                rib_angle_deg: 60.0,
                ..FishboneConfig::default()
            },
            &theme,
        );
        assert_eq!(fb_res.ribs.len(), 4);
        assert!(fb_res.spine_start.0 < fb_res.spine_end.0);
        assert!(fb_res.diagram.pairwise_node_overlaps(1e-3).is_empty());

        // 3. 3-Swimlane BPMN auto-sizing + cross-lane message flow
        let mut bpmn = DiagramGraph::new(DiagramKind::BpmnSwimlane)
            .with_direction(LayoutDirection::LeftToRight);
        bpmn.add_lane(SwimlaneSpec::new("cust", "Customer"))
            .add_lane(SwimlaneSpec::new("ops", "Operations"))
            .add_lane(SwimlaneSpec::new("ship", "Logistics"));
        bpmn.add_node(
            DiagramNode::new("n1", "Order")
                .with_shape(NodeShapeKind::BpmnEventStart)
                .with_lane("cust"),
        )
        .add_node(
            DiagramNode::new("n2", "Verify")
                .with_shape(NodeShapeKind::BpmnTask)
                .with_lane("ops"),
        )
        .add_node(
            DiagramNode::new("n3", "Price")
                .with_shape(NodeShapeKind::BpmnTask)
                .with_lane("ops"),
        )
        .add_node(
            DiagramNode::new("n4", "Tax")
                .with_shape(NodeShapeKind::BpmnTask)
                .with_lane("ops"),
        )
        .add_node(
            DiagramNode::new("n5", "Ship")
                .with_shape(NodeShapeKind::BpmnTask)
                .with_lane("ship"),
        )
        .add_node(
            DiagramNode::new("n6", "Done")
                .with_shape(NodeShapeKind::BpmnEventEnd)
                .with_lane("cust"),
        );
        bpmn.add_edge(DiagramEdge::new("n1", "n2"))
            .add_edge(DiagramEdge::new("n1", "n3"))
            .add_edge(DiagramEdge::new("n1", "n4"))
            .add_edge(DiagramEdge::new("n2", "n5"))
            .add_edge(DiagramEdge::new("n3", "n5"))
            .add_edge(DiagramEdge::new("n4", "n5"))
            .add_edge(DiagramEdge::new("n5", "n6").as_message_flow());
        let bpmn_res = layout_swimlane_bpmn(
            &bpmn,
            &SwimlaneBpmnConfig {
                orientation: LaneOrientation::Horizontal,
                ..SwimlaneBpmnConfig::default()
            },
            &theme,
        );
        assert_eq!(bpmn_res.lane_count, 3);
        assert_eq!(bpmn_res.message_flow_count, 1);
        assert!(bpmn_res.lane_breadths["ops"] > bpmn_res.lane_breadths["cust"]);
        assert!(bpmn_res.diagram.pairwise_node_overlaps(1e-3).is_empty());
        assert!(
            validate_scene_tree(&render_diagram_to_scene(&bpmn_res.diagram, &cfg), None).is_valid()
        );
    }
}

// ============================================================================
// SECTION 9: Equation Bridge, VisualPro, EnginePro & OpenType MATH / Multi-Syntax RenderPro2
// ============================================================================

mod section_09_equations {
    use hwp2x::paint::validate_scene_tree;
    use hwp2x::renderer::equation::MatrixColAlign;
    use hwp2x::renderer::equation::bridge::{
        eqedit_to_latex, eqedit_to_mathml, latex_to_ast, latex_to_eqedit, mathml_to_eqedit,
        omml_to_eqedit,
    };
    use hwp2x::renderer::equation::engine_pro::{
        AlignedEnvKind, AlignedRow, AlignedSystemSpec, AlignedTagNumbering, ArrowLabelSide,
        CommutativeDiagramSpec, DiagramArrow, DiagramNode, DiracKind, EqTagSpec, EquationEnginePro,
        TensorIndex, TensorSpec, TensorStaggerMode, layout_dirac, layout_tensor,
        parse_latex_matrix_env, solve_aligned_system, solve_commutative_diagram,
        solve_partitioned_matrix,
    };
    use hwp2x::renderer::equation::render_pro2::{
        EqRenderPro2Engine, MathConstantId, MathDeviceTable, MathSyntaxFormat, MathTableBuilder,
        MathValueRecord, OpenTypeMathTable, SymPyConfig, convert_math_syntax, emit_sympy_script,
        hancom_to_asciimath, hancom_to_sympy, parse_math_syntax,
    };
    use hwp2x::renderer::equation::visual_pro::{
        MathAtomClass, MathStyle, Muskip, SpeechLocale, atom_spacing, equation_accessibility_attrs,
        equation_to_speech,
    };

    #[test]
    fn test_s09_01_equation_bridge_latex_mathml_and_omml_roundtrips() {
        let eq = "x = {-b +- SQRT {b^2 - 4ac}} OVER {2a}";
        let latex = eqedit_to_latex(eq);
        assert!(latex.contains("\\frac") && latex.contains("\\pm") && latex.contains("\\sqrt"));
        let back = latex_to_eqedit(&latex);
        assert!(back.contains("OVER") && back.contains("SQRT"));

        // Presentation MathML 3.0 roundtrip
        let mml = eqedit_to_mathml("SUM FROM {i=1} TO n {1} OVER {i^2}");
        assert!(mml.contains("<math") && mml.contains("<mfrac") && mml.contains("<munderover"));
        let from_mml = mathml_to_eqedit(&mml).expect("mathml_to_eqedit");
        assert!(from_mml.contains("OVER"));

        // OOXML OMML fraction + superscript -> Hancom EqEdit
        let omml = r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
            <m:f>
                <m:num><m:r><m:t>a+b</m:t></m:r></m:num>
                <m:den><m:sSup><m:e><m:r><m:t>c</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:den>
            </m:f>
        </m:oMath>"#;
        let from_omml = omml_to_eqedit(omml).expect("omml_to_eqedit");
        assert!(from_omml.contains("OVER") && from_omml.contains('^'));
    }

    #[test]
    fn test_s09_02_visual_pro_tex_appendix_g_styles_spacing_and_korean_speech() {
        assert_eq!(MathStyle::ALL.len(), 8);
        assert_eq!(MathStyle::Display.numerator_style(), MathStyle::Text);
        assert_eq!(
            MathStyle::Display.denominator_style(),
            MathStyle::TextCramped
        );
        assert_eq!(
            MathStyle::Display.subscript_style(),
            MathStyle::ScriptCramped
        );
        assert!((MathStyle::Script.font_size_px(16.0) - 11.2).abs() < 1e-6);

        assert_eq!(
            atom_spacing(MathAtomClass::Ord, MathAtomClass::Bin),
            Muskip::MedNonScript
        );
        assert!(
            (atom_spacing(MathAtomClass::Ord, MathAtomClass::Bin).resolve_mu(MathStyle::Script))
                .abs()
                < 1e-6
        );
        assert_eq!(
            atom_spacing(MathAtomClass::Op, MathAtomClass::Ord),
            Muskip::Thin
        );

        // Bilingual Korean & English math-to-speech accessibility narrator
        let int_ko = equation_to_speech("INT FROM 0 TO inf e^{-x^2} dx", SpeechLocale::Ko);
        let int_en = equation_to_speech("INT FROM 0 TO inf e^{-x^2} dx", SpeechLocale::En);
        assert!(int_ko.contains("적분 영 부터 무한대 까지"));
        assert!(int_en.contains("integral from 0 to infinity"));

        let greek_ko = equation_to_speech("alpha + beta = gamma", SpeechLocale::Ko);
        assert_eq!(greek_ko, "알파 더하기 베타는 감마");

        let attrs = equation_accessibility_attrs("sin theta = y over r", SpeechLocale::Ko);
        assert_eq!(attrs.pdf_ua_alt, attrs.aria_label);
        assert!(attrs.pdf_ua_alt.contains("사인 세타는"));
    }

    #[test]
    fn test_s09_03_engine_pro_aligned_systems_partitioned_matrix_and_commutative_diagram() {
        let engine = EquationEnginePro::with_font_size(16.0);

        // 1. Multi-column R-L aligned system with sectioned numbering + sub-equation tag
        let align_spec = AlignedSystemSpec::new(
            AlignedEnvKind::Align,
            vec![
                AlignedRow::from_scripts(&["E", "= m c^2"]),
                AlignedRow::from_scripts(&["p", "= m v"]).nonumber(),
                AlignedRow::from_scripts(&["F", "= m a"]).with_tag(EqTagSpec::SubEquation {
                    base: "1.1".to_string(),
                    sub_index: 0,
                }),
            ],
        )
        .with_numbering(AlignedTagNumbering::Sectioned {
            section: 1,
            start: 1,
        })
        .with_display_width(420.0);
        let align_layout = solve_aligned_system(&align_spec, &engine.ctx);
        assert_eq!(align_layout.columns[0].align, MatrixColAlign::Right);
        assert_eq!(align_layout.columns[1].align, MatrixColAlign::Left);
        assert_eq!(align_layout.rows[0].resolved_tag.as_deref(), Some("(1.1)"));
        assert_eq!(align_layout.rows[1].resolved_tag, None);
        assert_eq!(align_layout.rows[2].resolved_tag.as_deref(), Some("(1.1a)"));
        let align_scene = engine.render_aligned_system(&align_spec);
        assert!(validate_scene_tree(&align_scene.tree, None).is_valid());

        // 2. Partitioned augmented matrix `[A | b]`
        let mat_spec = parse_latex_matrix_env(
            r"\begin{array}{cc|c} 1 & 2 & 5 \\ \hline 3 & 4 & 11 \end{array}",
        )
        .expect("parse augmented matrix");
        let mat_layout = solve_partitioned_matrix(&mat_spec, &engine.ctx);
        assert!(!mat_layout.vertical_rules.is_empty());
        assert!(!mat_layout.horizontal_rules.is_empty());
        let mat_scene = engine.render_partitioned_matrix(&mat_spec);
        assert!(validate_scene_tree(&mat_scene.tree, None).is_valid());

        // 3. Commutative diagram with diagonal crossing whiteout mask
        let diag_spec = CommutativeDiagramSpec::new()
            .add_node(DiagramNode::from_script(0, 0, "A"))
            .add_node(DiagramNode::from_script(0, 1, "B"))
            .add_node(DiagramNode::from_script(1, 0, "C"))
            .add_node(DiagramNode::from_script(1, 1, "D"))
            .add_arrow(
                DiagramArrow::hook((0, 0), (0, 1)).with_label_script("i", ArrowLabelSide::Above),
            )
            .add_arrow(DiagramArrow::new((0, 0), (1, 1)).with_z_priority(0))
            .add_arrow(DiagramArrow::new((1, 0), (0, 1)).with_crossing_over(true));
        let diag_layout = solve_commutative_diagram(&diag_spec, &engine.ctx);
        assert_eq!(diag_layout.crossings.len(), 1);
        let diag_scene = engine.render_commutative_diagram(&diag_spec);
        assert!(validate_scene_tree(&diag_scene.tree, None).is_valid());
    }

    #[test]
    fn test_s09_04_engine_pro_dirac_braket_mel_and_staggered_tensors() {
        let engine = EquationEnginePro::with_font_size(16.0);

        let small_ket = layout_dirac(&DiracKind::Ket(latex_to_ast("\\psi")), &engine.ctx);
        let tall_ket = layout_dirac(
            &DiracKind::Ket(latex_to_ast("\\frac{\\partial \\psi}{\\partial t}")),
            &engine.ctx,
        );
        assert!(tall_ket.bar_height_px > small_ket.bar_height_px * 1.3);

        let mel_scene = engine.render_latex(r"\mel{a}{\frac{H}{2}}{b}");
        assert!(validate_scene_tree(&mel_scene.tree, None).is_valid());

        let tensor_spec = TensorSpec::from_script(
            "T",
            vec![
                TensorIndex::upper_script("\\mu"),
                TensorIndex::upper_script("\\nu"),
                TensorIndex::phantom_lower(latex_to_ast("\\mu")),
                TensorIndex::lower_script("\\rho"),
                TensorIndex::lower_script("\\sigma"),
            ],
        )
        .with_mode(TensorStaggerMode::ExplicitSlots);
        let t_layout = layout_tensor(&tensor_spec, &engine.ctx);
        assert_eq!(t_layout.placements.len(), 5);
        assert!(t_layout.placements[2].is_phantom);
        assert!(t_layout.placements[3].rect.x > t_layout.placements[2].rect.x + 2.0);
    }

    #[test]
    fn test_s09_05_render_pro2_opentype_math_table_vector_constructs_and_multi_syntax() {
        // 1. OpenType MATH v1.0 56-constant + DeviceTable binary roundtrip
        assert_eq!(MathConstantId::ALL.len(), 56);
        let table = MathTableBuilder::hancom()
            .edit_constants(|c| {
                c.fraction_rule_thickness = MathValueRecord::with_device(
                    40,
                    MathDeviceTable::Device {
                        start_size: 12,
                        end_size: 15,
                        delta_format: 2,
                        deltas: vec![-6, -2, 3, 7],
                    },
                );
            })
            .add_italic_correction(42, 120)
            .build();
        let raw = table.to_bytes().expect("serialize MATH");
        let parsed = OpenTypeMathTable::parse_raw(&raw, 1000).expect("parse MATH");
        assert_eq!(parsed.glyph_info.italic_correction_funits(42), 120);
        assert!((parsed.constants.fraction_rule_thickness.to_px(14.0, 1000) - 3.56).abs() < 1e-6);

        // 2. Full EqRenderPro2Engine from minimal SFNT with vector constructs + multi-syntax emission
        let sfnt = table.to_minimal_sfnt().expect("minimal SFNT");
        let engine = EqRenderPro2Engine::from_math_table_bytes(&sfnt, 18.0).expect("init engine");
        let out = engine
            .render_hancom("INT FROM 0 TO inf {sqrt{x^2 + 1}} OVER {hat{x} + 1}")
            .expect("render pro2");
        assert!(
            out.is_valid(),
            "pro2 validation: {:?}",
            out.validation.issues
        );
        assert!(out.vector_construct_count >= 3);
        assert!(
            out.typst
                .as_deref()
                .is_some_and(|s| s.contains("integral_0^infinity"))
        );
        assert!(
            out.asciimath
                .as_deref()
                .is_some_and(|s| s.contains("int_0^oo"))
        );
        assert!(
            out.sympy
                .as_deref()
                .is_some_and(|s| s.contains("sp.Integral"))
        );

        // 3. Cross-format Typst / AsciiMath / SymPy conversions + executable Python script
        assert_eq!(hancom_to_asciimath("sqrt{x + 1}"), "sqrt(x + 1)");
        assert_eq!(hancom_to_sympy("{a + b} over {c}"), "(a + b)/c");
        assert_eq!(
            convert_math_syntax(
                "int_0^oo alpha/beta",
                MathSyntaxFormat::AsciiMath,
                MathSyntaxFormat::Typst
            )
            .expect("ascii->typst"),
            "integral_0^infinity alpha/beta"
        );
        let ast = parse_math_syntax("{a + b} over {c} + sqrt{x}", MathSyntaxFormat::HancomEqEdit)
            .expect("parse hancom");
        let py = emit_sympy_script(&ast, &SymPyConfig::default());
        assert!(py.contains("import sympy as sp") && py.contains("sp.sqrt(x)"));
    }
}

// ============================================================================
// SECTION 10: Backends (SVG 2.0, PNG/WebP, PDF Pro/Interactive/PrintPro, EPUB 3.3,
//             H2GPU1 GPU Bridge, Retained Scene/BVH/H2PS & VisualDiffPro)
// ============================================================================

mod section_10_backends {
    use super::{build_demo_paint_document, build_rich_sample_document};
    use hwp2x::model::Document;
    use hwp2x::paint::scene_pro::{
        BvhBuildConfig, H2psFrameKind, HitTestOptions, ProfilerConfig, RetainedSceneSession,
        SceneMutation, SceneProError, SnapshotTraceRecorder, SnapshotTraceReplayer, SpatialBvh,
        decode_h2ps_tree, encode_h2ps_tree,
    };
    use hwp2x::paint::{
        LayerNode, PaintBrush, PaintColor, PaintCommand, PaintPlane, SceneLayerTree,
    };
    use hwp2x::pdf_import::PdfResourceProfile;
    use hwp2x::pdf_import::parser::PdfDocument;
    use hwp2x::renderer::canvas_bridge::{
        GpuBridgeConfig, GpuFrameCompiler, GpuPipelineKind, H2GPU1_MAGIC, decode_frame,
        encode_frame,
    };
    use hwp2x::renderer::html_export::epub_pro::{
        CssCompiler, WebPublishConfig, WebPublishMode, WebPublisherPro, verify_epub3_ocf,
    };
    use hwp2x::renderer::pdf_pro::engine::{PdfEngineConfig, PdfEnginePro};
    use hwp2x::renderer::pdf_pro::interactive::{
        OutlineNode, OutlineTree, PageLabelRange, PageLabelStyle, PageLabelTree, PdfDestination,
        PdfInteractiveBuilder, PdfRgbColor, StandardLayerKind, parse_oc_properties_from_pdf,
        parse_outlines_from_pdf, parse_page_labels_from_pdf,
    };
    use hwp2x::renderer::pdf_pro::print_pro::{
        DEFAULT_BLEED_PT, DeviceNSpec, PdfPrintProEngine, PdfPrintStandard, PrintPageInput,
        PrintProductionConfig, PrinterMarksConfig, SpotColorSpec, UaNodeAttributes, UaStructRole,
        UaStructTreeBuilder,
    };
    use hwp2x::renderer::png_pro::{
        PngProConfig, WebpLosslessConfig, decode_png_pro, decode_webp_lossless,
        render_scene_to_png_pro, render_scene_to_webp_lossless,
    };
    use hwp2x::renderer::svg_pro::{
        StringChunkSink, SvgProOptions, render_document_to_svg_pro,
        render_document_to_svg_pro_stream,
    };
    use hwp2x::renderer::visual_diff_pro::{
        CieLab, DiffImageRef, DiffVerdict, VisualDiffConfig, VisualDiffProEngine, ciede2000_lab,
    };
    use hwp2x::units::RectPx;

    #[test]
    fn test_s10_01_svg_pro_streaming_and_defs_css_deduplication() {
        let doc = build_demo_paint_document(3);
        let opts = SvgProOptions {
            include_print_css: true,
            dark_mode_css_vars: true,
            emit_aria_landmarks: true,
            extract_css_classes: true,
            ..SvgProOptions::default()
        };
        let out = render_document_to_svg_pro(&doc, &opts);
        assert!(out.svg.contains("<svg"));
        assert!(out.svg.contains("</svg>"));
        assert!(out.svg.contains("@media print"));
        assert!(out.svg.contains("prefers-color-scheme:dark"));
        assert!(out.svg.contains("role="));

        // Streaming emitter must produce identical bytes to buffered output
        let mut sink = StringChunkSink::with_capacity(4096);
        let stream_stats =
            render_document_to_svg_pro_stream(&doc, &opts, &mut sink).expect("svg stream");
        let streamed = sink.into_string();
        assert_eq!(streamed, out.svg);
        assert!(stream_stats.deduped_bytes > 0);
    }

    #[test]
    fn test_s10_02_png_pro_tiled_raster_rfc2083_png_and_webp_vp8l_roundtrip() {
        let doc = build_demo_paint_document(1);
        let tree = &doc.pages[0].tree;
        let cfg = PngProConfig {
            dpi: 72.0,
            interlace_adam7: true,
            ..PngProConfig::default()
        };
        let png_out = render_scene_to_png_pro(tree, Some(&doc.resources), &cfg).expect("png_pro");
        assert!(
            png_out
                .png_bytes
                .starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        );
        let decoded_png = decode_png_pro(&png_out.png_bytes).expect("decode adam7 png");
        assert_eq!(decoded_png.width, png_out.surface.width);
        assert_eq!(decoded_png.height, png_out.surface.height);

        // Lossless WebP (VP8L) pixel-exact roundtrip
        let (webp_bytes, webp_surface, _rep) = render_scene_to_webp_lossless(
            tree,
            Some(&doc.resources),
            &cfg,
            &WebpLosslessConfig::default(),
        )
        .expect("webp lossless");
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");
        let decoded_webp = decode_webp_lossless(&webp_bytes).expect("decode vp8l");
        assert_eq!(decoded_webp.width, webp_surface.width);
        assert_eq!(decoded_webp.height, webp_surface.height);
        assert_eq!(decoded_webp.rgba8, webp_surface.to_rgba8());
    }

    #[test]
    fn test_s10_03_pdf_pro_engine_stream_optimization_and_xobject_deduplication() {
        let doc = build_demo_paint_document(3);
        let engine = PdfEnginePro::new(PdfEngineConfig::default());
        let built = engine
            .build_from_paint_document(&doc)
            .expect("build_from_paint_document");
        assert!(built.pdf_bytes.starts_with(b"%PDF-"));
        assert_eq!(built.page_object_ids.len(), 3);

        // Verify generated PDF parses cleanly with our clean-room PDF parser
        let parsed = PdfDocument::parse(&built.pdf_bytes, &PdfResourceProfile::standard())
            .expect("parse PdfEnginePro output");
        assert_eq!(parsed.total_page_count(), 3);

        // Stream optimizer must collapse redundant graphics state switches
        let raw_stream = b"q\nQ\n1 0 0 rg\n1 0 0 rg\n0 0 100 50 re f\n";
        let opt = engine.optimize_stream(raw_stream);
        assert!(opt.bytes.len() <= raw_stream.len());
    }

    #[test]
    fn test_s10_04_pdf_interactive_korean_outlines_ocg_layers_and_page_labels() {
        let doc = build_demo_paint_document(4);
        let base_pdf = PdfEnginePro::new(PdfEngineConfig::default())
            .build_from_paint_document(&doc)
            .expect("base pdf")
            .pdf_bytes;

        let mut outlines = OutlineTree::new();
        outlines.push_root(
            OutlineNode::new("제1장 서론", PdfDestination::fit_h(0, Some(800.0)))
                .with_color(PdfRgbColor::NAVY)
                .with_bold(true)
                .expanded()
                .add_child(OutlineNode::new("1.1 배경", PdfDestination::fit(1))),
        );
        outlines.push_root(
            OutlineNode::new("제2장 결론", PdfDestination::fit(2)).with_color(PdfRgbColor::CRIMSON),
        );

        let mut labels = PageLabelTree::new();
        labels.add_range(PageLabelRange::new(0, PageLabelStyle::LowerRoman));
        labels.add_range(PageLabelRange::new(2, PageLabelStyle::Decimal));

        let interactive_pdf = PdfInteractiveBuilder::new()
            .with_outlines(outlines)
            .with_page_labels(labels)
            .add_standard_layer(StandardLayerKind::Watermark)
            .add_standard_layer(StandardLayerKind::PrintOnly)
            .apply_to_pdf_bytes(&base_pdf)
            .expect("apply interactive features");

        let parsed = PdfDocument::parse(&interactive_pdf, &PdfResourceProfile::standard())
            .expect("parse interactive pdf");
        let parsed_outlines = parse_outlines_from_pdf(&parsed)
            .expect("outlines parse")
            .expect("outlines present");
        assert!(parsed_outlines.link_invariants_valid);
        assert!(parsed_outlines.count_math_valid);
        assert_eq!(parsed_outlines.roots[0].title, "제1장 서론");

        let parsed_ocg = parse_oc_properties_from_pdf(&parsed).expect("OCProperties present");
        assert!(parsed_ocg.layers.len() >= 2);

        let parsed_labels = parse_page_labels_from_pdf(&parsed).expect("PageLabels present");
        assert_eq!(parsed_labels.len(), 2);
    }

    #[test]
    fn test_s10_05_pdf_print_pro_pdfx4_spot_devicen_pdfua1_and_linearization() {
        // 1. Commercial Print PDF/X-4 with Pantone Spot + DeviceN Gold + Marks + Linearization
        let mut x4_cfg = PrintProductionConfig::pdfx4_default();
        x4_cfg.title = "Campaign 2 Commercial Print".to_string();
        x4_cfg.spot_colors.push(SpotColorSpec::pantone_485_c());
        x4_cfg.devicen_spaces.push(DeviceNSpec::cmyk_plus_spot(
            "CS_DN_Gold",
            SpotColorSpec::metallic_gold_871_c(),
        ));
        x4_cfg.linearize = true;

        let x4_pages = vec![
            PrintPageInput::from_trim(
                595.28,
                841.89,
                DEFAULT_BLEED_PT,
                32.0,
                b"q /CS_Spot_0 cs 1 scn 80 600 200 120 re f Q\n".to_vec(),
            ),
            PrintPageInput::from_trim(
                595.28,
                841.89,
                DEFAULT_BLEED_PT,
                32.0,
                b"q 0 0 0 1 k BT /F1 14 Tf 80 700 Td (Page 2 Press Copy) Tj ET Q\n".to_vec(),
            ),
        ];
        let x4_engine = PdfPrintProEngine::new(x4_cfg);
        let (x4_pdf, x4_rep) = x4_engine.build_pdf(&x4_pages, None).expect("build PDF/X-4");
        assert!(x4_rep.is_compliant(), "PDF/X-4 issues: {:?}", x4_rep.issues);
        assert_eq!(x4_rep.standard, PdfPrintStandard::PdfX4);
        assert!(
            x4_rep
                .linearization_report
                .as_ref()
                .is_some_and(|l| l.valid)
        );
        assert!(
            x4_engine
                .preflight_pdf(&x4_pdf)
                .expect("preflight x4")
                .is_compliant()
        );

        // 2. Dual PDF/A-2b + PDF/UA-1 tagged & linearized preflight
        let mut ua_cfg = PrintProductionConfig::pdfa2b_pdfua1_default();
        ua_cfg.title = "Accessible Korean Report".to_string();
        ua_cfg.language = "ko-KR".to_string();
        ua_cfg.printer_marks = Some(PrinterMarksConfig {
            wrap_as_pdfua_artifact: true,
            ..Default::default()
        });
        let mut ua_tree = UaStructTreeBuilder::new();
        let root = ua_tree.root();
        let h1 = ua_tree.add_elem(
            root,
            UaStructRole::H1,
            UaNodeAttributes {
                title: Some("Summary".to_string()),
                ..Default::default()
            },
        );
        let m0 = ua_tree.alloc_mcid(h1, 0);
        let p = ua_tree.add_elem(root, UaStructRole::P, UaNodeAttributes::default());
        let m1 = ua_tree.alloc_mcid(p, 0);
        let stream = format!(
            "/H1 << /MCID {m0} >> BDC BT /F1 18 Tf 72 740 Td (Summary) Tj ET EMC\n\
             /P << /MCID {m1} >> BDC BT /F1 11 Tf 72 710 Td (Tagged body) Tj ET EMC\n"
        );
        let ua_pages = vec![PrintPageInput::from_trim(
            595.28,
            841.89,
            DEFAULT_BLEED_PT,
            32.0,
            stream.into_bytes(),
        )];
        let ua_engine = PdfPrintProEngine::new(ua_cfg);
        let (ua_pdf, ua_rep) = ua_engine
            .build_pdf(&ua_pages, Some(&ua_tree))
            .expect("build PDF/A-2b + PDF/UA-1");
        assert!(
            ua_rep.is_compliant(),
            "PDF/UA-1 issues: {:?}",
            ua_rep.issues
        );
        assert!(ua_rep.pdfua_report.as_ref().is_some_and(|r| r.compliant));
        assert!(
            ua_engine
                .preflight_pdf(&ua_pdf)
                .expect("preflight ua")
                .is_compliant()
        );
    }

    #[test]
    fn test_s10_06_epub3_pro_ocf_verification_css_paged_media_and_single_file_shell() {
        let doc = Document::sample_demo();
        let compiled_css = CssCompiler::with_defaults().compile(&doc, &[]);
        assert!(compiled_css.paged_media_css.contains("@page {"));
        assert!(compiled_css.paged_media_css.contains("counter(page)"));

        // Reflowable EPUB 3.3 OCF package + verifier
        let epub_cfg = WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable)
            .with_title("캠페인 2 표준 EPUB 3.3")
            .with_author("hwp2x")
            .with_lang("ko");
        let epub = WebPublisherPro::new(epub_cfg)
            .publish_epub(&doc)
            .expect("publish_epub");
        let ocf = verify_epub3_ocf(&epub).expect("verify OCF");
        assert!(ocf.is_valid, "OCF errors: {:?}", ocf.errors);
        assert!(ocf.has_toc && ocf.has_page_list && ocf.has_landmarks && ocf.has_a11y_metadata);

        // Single-file zero-CDN interactive reader archive on our custom rich Korean doc
        let rich = build_rich_sample_document();
        let archive_html = WebPublisherPro::new(WebPublishConfig::for_mode(
            WebPublishMode::SingleFileArchive,
        ))
        .publish_single_file_archive(&rich)
        .expect("single file archive");
        assert!(archive_html.contains("<!DOCTYPE html>"));
        assert!(archive_html.contains("제1장 통합 렌더링 엔진 검증"));
    }

    #[test]
    fn test_s10_07_canvas_bridge_gpu_batch_coalescing_and_h2gpu1_wire_roundtrip() {
        let mut tree = SceneLayerTree::new(0, 800.0, 600.0);
        let mut cmds = Vec::with_capacity(64);
        for i in 0..64 {
            cmds.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: f64::from(i % 8) * 90.0 + 10.0,
                    y: f64::from(i / 8) * 65.0 + 10.0,
                    width: 75.0,
                    height: 50.0,
                },
                brush: PaintBrush::Solid(PaintColor::rgb(
                    ((i * 19) & 0xFF) as u8,
                    ((i * 37) & 0xFF) as u8,
                    180,
                )),
            });
        }
        tree.push_node(PaintPlane::FlowContent, LayerNode::leaf(cmds));

        let compiler = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(800.0, 600.0));
        let frame = compiler.compile_scene_tree(&tree);
        assert_eq!(frame.batches.len(), 1);
        assert_eq!(frame.batches[0].pipeline, GpuPipelineKind::SolidTriangles);
        assert_eq!(frame.batches[0].primitive_count, 64);
        assert!(frame.validate_integrity().is_ok());

        // Bit-exact H2GPU1 binary wire encode -> decode roundtrip
        let wire = encode_frame(&frame);
        assert_eq!(&wire[0..6], &H2GPU1_MAGIC);
        let decoded = decode_frame(&wire).expect("decode H2GPU1");
        assert_eq!(decoded.batches.len(), frame.batches.len());
        assert_eq!(
            decoded
                .vertices
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>(),
            frame
                .vertices
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        );
        assert_eq!(decoded.indices, frame.indices);
    }

    #[test]
    fn test_s10_08_retained_scene_pro_bvh_h2ps_and_visual_diff_pro_ssim_ciede2000() {
        // 1. Retained Scene Graph -> SAH BVH hit-test parity -> H2PS trace replay & CRC tamper check
        let doc = build_demo_paint_document(1);
        let tree = &doc.pages[0].tree;
        let mut session = RetainedSceneSession::from_scene_tree(tree);
        let bvh = SpatialBvh::build_from_graph(session.graph(), BvhBuildConfig::default());
        let opts = HitTestOptions::default();
        for &(px, py) in &[(100.0, 36.0), (120.0, 150.0), (500.0, 700.0)] {
            let fast = bvh.hit_test_point(px, py, &opts);
            let brute = bvh.hit_test_brute_force(px, py, &opts);
            assert_eq!(fast.hits.len(), brute.hits.len());
        }

        let h2ps = encode_h2ps_tree(tree);
        assert!(decode_h2ps_tree(&h2ps).is_ok());
        let mut tampered = h2ps.clone();
        tampered[h2ps.len() / 2] ^= 0x01;
        assert!(matches!(
            decode_h2ps_tree(&tampered),
            Err(SceneProError::CrcMismatch { .. })
        ));

        let mut recorder = SnapshotTraceRecorder::new(2, Some(ProfilerConfig::default()));
        recorder.record_graph(session.graph(), Some("f0".to_string()));
        let target_key = session
            .graph()
            .get(session.graph().plane_root(PaintPlane::FlowContent))
            .expect("flow plane")
            .children[0];
        session
            .mutate(SceneMutation::UpdateLeafCommands {
                key: target_key,
                commands: vec![PaintCommand::FillRect {
                    rect: RectPx {
                        x: 90.0,
                        y: 160.0,
                        width: 120.0,
                        height: 80.0,
                    },
                    brush: PaintBrush::Solid(PaintColor::rgb(220, 60, 40)),
                }],
            })
            .expect("mutate");
        recorder.record_graph(session.graph(), Some("f1".to_string()));
        assert_eq!(recorder.frames()[0].kind, H2psFrameKind::Keyframe);
        assert_eq!(recorder.frames()[1].kind, H2psFrameKind::Delta);
        let mut replayer =
            SnapshotTraceReplayer::decode_trace(&recorder.encode_trace()).expect("decode trace");
        assert_eq!(replayer.frame_count(), 2);
        let f1 = replayer.step_forward().expect("step").expect("frame 1");
        assert_eq!(f1.root_hash, session.graph().root_hash);

        // 2. VisualDiffPro: identical rendered PNG parity (SSIM = 1.0, ΔE00 = 0.0) vs modified region
        let png_cfg = PngProConfig {
            dpi: 48.0,
            ..PngProConfig::default()
        };
        let r1 = render_scene_to_png_pro(tree, Some(&doc.resources), &png_cfg).expect("render 1");
        let rgba1 = r1.surface.to_rgba8();
        let ref_img = DiffImageRef::new(r1.surface.width, r1.surface.height, &rgba1).expect("ref");
        let diff_engine = VisualDiffProEngine::new(VisualDiffConfig::strict());
        let same_rep = diff_engine
            .compare_rgba(ref_img, ref_img)
            .expect("compare identical");
        assert_eq!(same_rep.ssim, 1.0);
        assert_eq!(same_rep.ms_ssim, 1.0);
        assert_eq!(same_rep.mean_delta_e, 0.0);
        assert_eq!(same_rep.verdict, DiffVerdict::Pass);

        // Perturb a visible block and confirm SSIM < 1.0, ΔE00 > 0, and diff region detected
        let mut rgba2 = rgba1.clone();
        let w = r1.surface.width as usize;
        for y in 40..90usize.min(r1.surface.height as usize) {
            for x in 40..120usize.min(w) {
                let off = (y * w + x) * 4;
                rgba2[off] = 255;
                rgba2[off + 1] = 20;
                rgba2[off + 2] = 20;
                rgba2[off + 3] = 255;
            }
        }
        let cand_img =
            DiffImageRef::new(r1.surface.width, r1.surface.height, &rgba2).expect("cand");
        let diff_rep = diff_engine
            .compare_rgba(ref_img, cand_img)
            .expect("compare perturbed");
        assert!(diff_rep.ssim < 1.0);
        assert!(diff_rep.max_delta_e > 10.0);
        assert!(!diff_rep.regions.is_empty());

        // Sharma-Wu-Dalal (2005) Table 1 Pair 1 reference check (exact ΔE00 = 2.0425)
        let de = ciede2000_lab(
            CieLab::new(50.0000, 2.6772, -79.7751),
            CieLab::new(50.0000, 0.0000, -82.7485),
        );
        assert!(
            (de - 2.0425).abs() < 1e-3,
            "CIEDE2000 pair 1 mismatch: {de}"
        );
    }
}

// ============================================================================
// SECTION 11: End-to-End Real HWPX & HWP5 Sample Multi-Backend Rendering Checks
// ============================================================================

mod section_11_real_samples {
    use super::find_ref_sample;
    use hwp2x::paint::validate_paint_document;
    use hwp2x::parse_file;
    use hwp2x::pdf_import::PdfResourceProfile;
    use hwp2x::pdf_import::parser::PdfDocument;
    use hwp2x::renderer::canvas_bridge::{GpuBridgeConfig, GpuFrameCompiler, encode_frame};
    use hwp2x::renderer::html_export::epub_pro::{
        WebPublishConfig, WebPublishMode, WebPublisherPro, verify_epub3_ocf,
    };
    use hwp2x::renderer::layout_v2::{LayoutEngineV2, LayoutV2Options};
    use hwp2x::renderer::pdf_pro::engine::{PdfEngineConfig, PdfEnginePro};
    use hwp2x::renderer::png_pro::{PngProConfig, decode_png_pro, render_scene_to_png_pro};
    use hwp2x::renderer::svg_pro::{SvgProOptions, render_document_to_svg_pro};
    use hwp2x::renderer::visual_diff_pro::{
        DiffImageRef, DiffVerdict, VisualDiffConfig, VisualDiffProEngine,
    };

    #[test]
    fn test_s11_01_real_hwpx_sample_full_layout_to_svg_png_pdf_epub_and_gpu() {
        let Some(path) = find_ref_sample("header-footer-paper-frame.hwpx") else {
            return;
        };
        let doc = parse_file(&path).expect("parse real HWPX sample");
        let layout = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
        assert!(layout.paint_document.page_count() >= 1);
        let val = validate_paint_document(&layout.paint_document);
        assert!(
            val.is_valid(),
            "real HWPX PaintDocument invalid: {:?}",
            val.issues
        );

        // 1. Streaming SVG 2.0 Pro
        let svg_out = render_document_to_svg_pro(&layout.paint_document, &SvgProOptions::default());
        assert!(svg_out.svg.contains("<svg") && svg_out.svg.contains("</svg>"));

        // 2. Tile-Parallel PNG Pro on page 0 + RFC 2083 decode roundtrip
        let p0 = &layout.paint_document.pages[0].tree;
        let png_cfg = PngProConfig {
            dpi: 72.0,
            ..PngProConfig::default()
        };
        let png_out = render_scene_to_png_pro(p0, Some(&layout.paint_document.resources), &png_cfg)
            .expect("png render HWPX page 0");
        let decoded = decode_png_pro(&png_out.png_bytes).expect("decode HWPX png");
        assert_eq!(
            (decoded.width, decoded.height),
            (png_out.surface.width, png_out.surface.height)
        );

        // 3. PDF Pro engine + clean-room parser check
        let pdf_out = PdfEnginePro::new(PdfEngineConfig::default())
            .build_from_paint_document(&layout.paint_document)
            .expect("pdf render HWPX");
        let parsed_pdf = PdfDocument::parse(&pdf_out.pdf_bytes, &PdfResourceProfile::standard())
            .expect("parse rendered HWPX PDF");
        assert_eq!(
            parsed_pdf.total_page_count(),
            layout.paint_document.page_count()
        );

        // 4. EPUB 3.3 OCF package + verifier
        let epub =
            WebPublisherPro::new(WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable))
                .publish_epub(&doc)
                .expect("publish HWPX to EPUB 3.3");
        let ocf = verify_epub3_ocf(&epub).expect("verify HWPX EPUB OCF");
        assert!(ocf.is_valid, "HWPX EPUB OCF errors: {:?}", ocf.errors);

        // 5. GPU Frame Bridge H2GPU1 binary serialization
        let gpu_frame = GpuFrameCompiler::new(GpuBridgeConfig::webgpu(
            p0.width_px as f32,
            p0.height_px as f32,
        ))
        .compile_scene_tree(p0);
        assert!(gpu_frame.validate_integrity().is_ok());
        assert!(!encode_frame(&gpu_frame).is_empty());
    }

    #[test]
    fn test_s11_02_real_hwp5_samples_rendering_and_deterministic_pixel_parity() {
        let sample_names = [
            "biz_plan.hwp",
            "eq-01.hwp",
            "footnote-01.hwp",
            "draw-group.hwp",
        ];
        let mut tested_any = false;
        let png_cfg = PngProConfig {
            dpi: 48.0,
            ..PngProConfig::default()
        };
        let diff_engine = VisualDiffProEngine::new(VisualDiffConfig::strict());

        for name in sample_names {
            let Some(path) = find_ref_sample(name) else {
                continue;
            };
            tested_any = true;
            let doc = parse_file(&path)
                .unwrap_or_else(|e| panic!("failed to parse real HWP5 sample {name}: {e}"));

            // Render twice independently and verify strict byte-for-byte & SSIM=1.0 determinism!
            let l1 = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
            let l2 = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
            assert_eq!(
                l1.paint_document.page_count(),
                l2.paint_document.page_count()
            );
            assert!(l1.paint_document.page_count() >= 1);
            assert!(validate_paint_document(&l1.paint_document).is_valid());

            let png1 = render_scene_to_png_pro(
                &l1.paint_document.pages[0].tree,
                Some(&l1.paint_document.resources),
                &png_cfg,
            )
            .expect("render run 1");
            let png2 = render_scene_to_png_pro(
                &l2.paint_document.pages[0].tree,
                Some(&l2.paint_document.resources),
                &png_cfg,
            )
            .expect("render run 2");

            let rgba1 = png1.surface.to_rgba8();
            let rgba2 = png2.surface.to_rgba8();
            let r1 =
                DiffImageRef::new(png1.surface.width, png1.surface.height, &rgba1).expect("r1");
            let r2 =
                DiffImageRef::new(png2.surface.width, png2.surface.height, &rgba2).expect("r2");
            let rep = diff_engine
                .compare_rgba(r1, r2)
                .expect("diff identical runs");
            assert_eq!(rep.ssim, 1.0, "non-deterministic render on {name}");
            assert_eq!(rep.verdict, DiffVerdict::Pass);
        }

        // If samples exist on disk we verified them; if running in a sample-free CI container, pass cleanly.
        let _ = tested_any;
    }

    #[test]
    fn test_s11_03_synthetic_document_all_backends_determinism_without_external_files() {
        // Always runs even in sample-free CI environments: verifies complete synthetic Document
        // determinism across LayoutV2 -> SVG Pro, PNG Pro, PDF Pro, and EPUB 3.3.
        let doc = hwp2x::model::Document::sample_demo();
        let l1 = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
        let l2 = LayoutEngineV2::layout_document(&doc, &LayoutV2Options::default());
        assert!(validate_paint_document(&l1.paint_document).is_valid());

        let svg1 = render_document_to_svg_pro(&l1.paint_document, &SvgProOptions::default());
        let svg2 = render_document_to_svg_pro(&l2.paint_document, &SvgProOptions::default());
        assert_eq!(svg1.svg, svg2.svg);

        let pdf_engine = PdfEnginePro::new(PdfEngineConfig::default());
        let pdf1 = pdf_engine
            .build_from_paint_document(&l1.paint_document)
            .expect("pdf1");
        let pdf2 = pdf_engine
            .build_from_paint_document(&l2.paint_document)
            .expect("pdf2");
        assert_eq!(pdf1.pdf_bytes, pdf2.pdf_bytes);

        let epub_pub =
            WebPublisherPro::new(WebPublishConfig::for_mode(WebPublishMode::Epub3Reflowable));
        let epub1 = epub_pub.publish_epub(&doc).expect("epub1");
        let epub2 = epub_pub.publish_epub(&doc).expect("epub2");
        assert_eq!(epub1, epub2);
        assert!(verify_epub3_ocf(&epub1).expect("ocf").is_valid);
    }
}

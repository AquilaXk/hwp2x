//! Comprehensive unit tests for the Document IR (`src/model/**`).

use super::*;
use crate::units::{ColorRef, HwpUnit, Margins};

#[test]
fn border_line_style_all_18_roundtrip_and_whitelists() {
    for raw in 0u8..=17 {
        let style = BorderLineStyle::from_hwp5(raw);
        assert_eq!(style.to_hwp5(), raw, "HWP5 roundtrip failed for {raw}");
        let hwpx = style.to_hwpx_str();
        assert_eq!(
            BorderLineStyle::from_hwpx_str(hwpx),
            style,
            "HWPX roundtrip failed for {hwpx}"
        );
    }
    // Hancom OWPML aliases
    assert_eq!(
        BorderLineStyle::from_hwpx_str("THIN_THICK"),
        BorderLineStyle::SlimThick
    );
    assert_eq!(
        BorderLineStyle::from_hwpx_str("DOUBLEWAVE"),
        BorderLineStyle::DoubleWave
    );
    // Out-of-range fails closed to None
    assert_eq!(BorderLineStyle::from_hwp5(255), BorderLineStyle::None);

    // Strikeout & center underline whitelists (<= 12, non-zero)
    assert!(!BorderLineStyle::None.is_valid_strikeout());
    assert!(BorderLineStyle::Solid.is_valid_strikeout());
    assert!(BorderLineStyle::Wave.is_valid_strikeout());
    assert!(!BorderLineStyle::DoubleWave.is_valid_strikeout());
    assert!(!BorderLineStyle::Thick3D.is_valid_strikeout());
    assert!(!BorderLineStyle::Slim3DReverse.is_valid_strikeout());

    // Width preset round-trip
    for idx in 0u8..16 {
        let unit = BorderLineStyle::width_from_hwp5_index(idx);
        assert_eq!(BorderLineStyle::width_to_hwp5_index(unit), idx);
    }
}

#[test]
fn rich_border_fill_attr_bitpacking_and_fills() {
    let mut bf = RichBorderFill {
        id: 7,
        three_d: true,
        shadow: true,
        slash_diagonal: DiagonalSpec {
            shape: DiagonalShape::LeftTopToBothEdges,
            crooked: true,
            is_counter: true,
        },
        backslash_diagonal: DiagonalSpec {
            shape: DiagonalShape::LeftTopToBottomEdge,
            crooked: false,
            is_counter: true,
        },
        center_line: CenterLineKind::Cross,
        break_cell_separate_line: true,
        left: RichBorderEdge::solid(HwpUnit::from_mm(0.4), ColorRef::rgb(10, 20, 30)),
        diagonal_edge: RichBorderEdge {
            style: BorderLineStyle::DoubleWave,
            width: HwpUnit::from_mm(0.25),
            color: ColorRef::rgb(200, 0, 0),
        },
        fill: FillBrush::Composite {
            solid: Some(SolidFill {
                background_color: Some(ColorRef::rgb(240, 248, 255)),
                pattern_color: Some(ColorRef::rgb(100, 120, 140)),
                hatch_style: Some(HatchStyle::CrossDiagonal),
                alpha: 128,
            }),
            gradient: Some(GradientFill {
                kind: GradientKind::Conical,
                angle_deg: 90,
                center_x: 50,
                center_y: 50,
                step: 64,
                blur: 10,
                step_center: 50,
                colors: vec![ColorRef::WHITE, ColorRef::rgb(0, 128, 255)],
                positions: vec![0, 100],
                alpha: 200,
            }),
            image: Some(ImageFill::watermark(3, ImageFillMode::Zoom)),
        },
        ..RichBorderFill::default()
    };

    let packed = bf.encode_hwp5_attr();
    assert_ne!(packed & RichBorderFill::ATTR_BREAK_CELL_SEPARATE_LINE, 0);
    let mut decoded = RichBorderFill::default();
    decoded.apply_hwp5_attr(packed);
    assert!(decoded.three_d);
    assert!(decoded.shadow);
    assert_eq!(decoded.slash_diagonal, bf.slash_diagonal);
    assert_eq!(decoded.backslash_diagonal, bf.backslash_diagonal);
    assert!(decoded.break_cell_separate_line);
    assert_eq!(decoded.center_line, CenterLineKind::Cross);

    assert_eq!(bf.fill.hwp5_type_mask(), 0x07);
    assert_eq!(bf.fill.enabled_fill_count(), 3);
    assert_eq!(
        bf.fill.primary_background_color(),
        Some(ColorRef::rgb(240, 248, 255))
    );
    assert!((FillBrush::alpha_byte_to_opacity(0) - 1.0).abs() < 1e-6);
    assert!((FillBrush::alpha_byte_to_opacity(128) - (128.0 / 255.0)).abs() < 1e-5);

    // HatchStyle 0-indexed & -1 sentinel
    assert_eq!(HatchStyle::from_hwp5_i32(-1), None);
    assert_eq!(HatchStyle::to_hwp5_i32(None), -1);
    for raw in 0..=5 {
        let h = HatchStyle::from_hwp5_i32(raw).expect("valid hatch");
        assert_eq!(HatchStyle::to_hwp5_i32(Some(h)), raw);
        assert_eq!(HatchStyle::from_hwpx_str(h.to_hwpx_str()), Some(h));
    }

    // Watermark preset detection & all 15+ image fill modes
    let wm = ImageFill::watermark(1, ImageFillMode::Center);
    assert!(wm.is_watermark_preset());
    for raw in 0u8..=17 {
        let mode = ImageFillMode::from_hwp5(raw);
        assert_eq!(mode.to_hwp5(), raw);
        assert_eq!(ImageFillMode::from_hwpx_str(mode.to_hwpx_str()), mode);
    }

    // Serde round-trip
    bf.attr = packed;
    let json = serde_json::to_string(&bf).expect("serialize RichBorderFill");
    let roundtrip: RichBorderFill = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(roundtrip, bf);
}

#[test]
fn seven_script_facename_panose_and_char_classification() {
    let panose = PanoseInfo::from_bytes([2, 3, 6, 0, 0, 1, 1, 1, 1, 1]);
    assert_eq!(panose.to_bytes(), [2, 3, 6, 0, 0, 1, 1, 1, 1, 1]);

    let face = FaceName::new(0, "함초롬바탕")
        .with_script(ScriptGroup::Hangul)
        .with_panose(panose)
        .with_subst_font(SubstFont {
            face: "Noto Serif KR".to_string(),
            font_type: FontType::TrueType,
            is_embedded: false,
            bin_item_id_ref: None,
        });
    assert_eq!(face.script, ScriptGroup::Hangul);
    assert_eq!(face.alternate.as_deref(), Some("Noto Serif KR"));
    assert_eq!(face.panose, Some(panose));

    let mut table = ScriptFontTable::default();
    let id = table.push(ScriptGroup::Hangul, face.clone());
    assert_eq!(id, 0);
    assert_eq!(
        table.get(ScriptGroup::Hangul, 0).unwrap().name,
        "함초롬바탕"
    );

    assert_eq!(ScriptGroup::classify_char('한'), ScriptGroup::Hangul);
    assert_eq!(ScriptGroup::classify_char('A'), ScriptGroup::Latin);
    assert_eq!(ScriptGroup::classify_char('漢'), ScriptGroup::Hanja);
    assert_eq!(ScriptGroup::classify_char('あ'), ScriptGroup::Japanese);
    assert_eq!(ScriptGroup::classify_char('→'), ScriptGroup::Symbol);
    assert_eq!(ScriptGroup::classify_char('Ω'), ScriptGroup::Other);
    for (idx, group) in ScriptGroup::ALL.iter().enumerate() {
        assert_eq!(ScriptGroup::from_index(idx), Some(*group));
        assert_eq!(
            ScriptGroup::from_hwpx_lang(group.to_hwpx_lang()),
            Some(*group)
        );
    }
}

#[test]
fn char_shape_hwp5_attr_errata_and_roundtrip() {
    let cs = CharShape {
        bold: true,
        italic: true,
        underline: UnderlineKind::Bottom,
        underline_shape: BorderLineStyle::Wave,
        outline: true,
        outline_type: OutlineType::DashDot,
        shadow: true,
        shadow_type: ShadowType::Continuous,
        emboss: true,
        engrave: false,
        superscript: true,
        strikeout: true,
        strikeout_shape: BorderLineStyle::DoubleSlim,
        sym_mark: SymMark::DotAbove,
        use_font_space: true,
        use_kerning: true,
        ratios: [100, 95, 100, 100, 100, 100, 100],
        spacings: [-5, 0, 2, 0, 0, 0, 0],
        rel_sizes: [100, 90, 100, 100, 100, 100, 100],
        char_offsets: [0, 5, 0, 0, 0, 0, 0],
        ..CharShape::default()
    };

    let attr = cs.encode_hwp5_attr();
    let mut decoded = CharShape::default();
    decoded.apply_hwp5_attr(attr);
    assert!(decoded.bold);
    assert!(decoded.italic);
    assert_eq!(decoded.underline, UnderlineKind::Bottom);
    assert_eq!(decoded.underline_shape, BorderLineStyle::Wave);
    assert_eq!(decoded.outline_type, OutlineType::DashDot);
    assert_eq!(decoded.shadow_type, ShadowType::Continuous);
    assert!(decoded.emboss);
    assert!(decoded.superscript);
    assert!(decoded.strikeout);
    assert_eq!(decoded.strikeout_shape, BorderLineStyle::DoubleSlim);
    assert_eq!(decoded.sym_mark, SymMark::DotAbove);
    assert!(decoded.use_font_space);
    assert!(decoded.use_kerning);

    // Critical Hancom errata: strikeout shape > 12 (e.g. 14 = Thick3D) MUST be rejected as inactive!
    let corrupt_strike = (1u32 << 18) | (14u32 << 26);
    let mut errata_cs = CharShape::default();
    errata_cs.apply_hwp5_attr(corrupt_strike);
    assert!(!errata_cs.strikeout);
    assert_eq!(errata_cs.strikeout_shape, BorderLineStyle::None);

    // Center underline with shape > 12 MUST also fail closed to None!
    let corrupt_center_ul = (2u32 << 2) | (14u32 << 4);
    errata_cs.apply_hwp5_attr(corrupt_center_ul);
    assert_eq!(errata_cs.underline, UnderlineKind::None);

    assert_eq!(cs.ratio_for_script(ScriptGroup::Latin), 95);
    assert_eq!(cs.spacing_for_script(ScriptGroup::Hangul), -5);
    assert_eq!(cs.rel_size_for_script(ScriptGroup::Latin), 90);
    assert_eq!(cs.offset_for_script(ScriptGroup::Latin), 5);
}

#[test]
fn para_shape_hwp5_attrs_and_inverted_hwpx_break_non_latin() {
    // Verify HWPX OWPML inverted breakNonLatinWord quirk
    assert_eq!(
        BreakNonLatinWord::from_hwpx_str("KEEP_WORD"),
        BreakNonLatinWord::Char
    );
    assert_eq!(
        BreakNonLatinWord::from_hwpx_str("BREAK_WORD"),
        BreakNonLatinWord::Word
    );
    assert_eq!(BreakNonLatinWord::Char.to_hwpx_str(), "KEEP_WORD");
    assert_eq!(BreakNonLatinWord::Word.to_hwpx_str(), "BREAK_WORD");

    let ps = ParaShape {
        alignment: Alignment::DistributeSpace,
        line_spacing_kind: LineSpacingKind::AtLeast,
        break_latin_word: BreakLatinWord::Hyphenation,
        break_non_latin_word: BreakNonLatinWord::Char,
        snap_to_grid: true,
        condense: 20,
        widow_orphan: true,
        keep_with_next: true,
        keep_lines_together: true,
        page_break_before: true,
        vertical_align: ParaVerticalAlign::Center,
        font_line_height: true,
        heading_kind: HeadingKind::Outline,
        heading_level: 3,
        border_connect: true,
        border_ignore_margin: true,
        single_line: true,
        auto_space_ea_en: true,
        auto_space_ea_num: true,
        ..ParaShape::default()
    };

    let (a1, a2, a3) = ps.encode_hwp5_attrs();
    assert_ne!(a1 & (1 << 7), 0); // Char break
    assert_ne!(a1 & (1 << 28), 0); // border_connect
    assert_ne!(a1 & (1 << 29), 0); // border_ignore_margin

    let mut decoded = ParaShape::default();
    decoded.apply_hwp5_attrs(a1, a2, a3);
    assert_eq!(decoded.alignment, Alignment::DistributeSpace);
    assert_eq!(decoded.line_spacing_kind, LineSpacingKind::AtLeast);
    assert_eq!(decoded.break_latin_word, BreakLatinWord::Hyphenation);
    assert_eq!(decoded.break_non_latin_word, BreakNonLatinWord::Char);
    assert_eq!(decoded.condense, 20);
    assert!(decoded.widow_orphan);
    assert!(decoded.keep_with_next);
    assert!(decoded.keep_lines_together);
    assert!(decoded.page_break_before);
    assert_eq!(decoded.vertical_align, ParaVerticalAlign::Center);
    assert!(decoded.font_line_height);
    assert_eq!(decoded.heading_kind, HeadingKind::Outline);
    assert_eq!(decoded.heading_level, 3);
    assert!(decoded.border_connect);
    assert!(decoded.border_ignore_margin);
    assert!(decoded.single_line);
    assert!(decoded.auto_space_ea_en);
    assert!(decoded.auto_space_ea_num);
}

#[test]
fn number_format_all_19_variants_and_10_level_numbering() {
    assert_eq!(NumberFormat::Digit.format_number(42, None), "42");
    assert_eq!(NumberFormat::CircledDigit.format_number(1, None), "①");
    assert_eq!(NumberFormat::CircledDigit.format_number(20, None), "⑳");
    assert_eq!(NumberFormat::UpperRoman.format_number(14, None), "XIV");
    assert_eq!(NumberFormat::LowerRoman.format_number(9, None), "ix");
    assert_eq!(NumberFormat::UpperAlpha.format_number(3, None), "C");
    assert_eq!(NumberFormat::LowerAlpha.format_number(2, None), "b");
    assert_eq!(NumberFormat::CircledUpperAlpha.format_number(1, None), "Ⓐ");
    assert_eq!(NumberFormat::CircledLowerAlpha.format_number(1, None), "ⓐ");
    assert_eq!(NumberFormat::HangulSyllable.format_number(1, None), "가");
    assert_eq!(NumberFormat::HangulSyllable.format_number(3, None), "다");
    assert_eq!(
        NumberFormat::CircledHangulSyllable.format_number(1, None),
        "㉮"
    );
    assert_eq!(NumberFormat::HangulJamo.format_number(2, None), "ㄴ");
    assert_eq!(NumberFormat::CircledHangulJamo.format_number(1, None), "㉠");
    assert_eq!(NumberFormat::HangulDigit.format_number(5, None), "오");
    assert_eq!(NumberFormat::HanjaDigit.format_number(4, None), "四");
    assert_eq!(NumberFormat::CircledHanjaDigit.format_number(1, None), "㊀");
    assert_eq!(NumberFormat::HanjaGapEul.format_number(1, None), "갑");
    assert_eq!(NumberFormat::HanjaGapEulHanja.format_number(2, None), "乙");
    assert_eq!(NumberFormat::FourSymbol.format_number(1, None), "※");
    assert_eq!(NumberFormat::UserChar.format_number(3, Some('†')), "†††");

    // HWPX alias parsing
    assert_eq!(
        NumberFormat::from_hwpx_str("CIRCLE_DIGIT"),
        NumberFormat::CircledDigit
    );
    for raw in 0u8..=18 {
        let nf = NumberFormat::from_hwp5(raw);
        assert_eq!(nf.to_hwp5(), raw);
        assert_eq!(NumberFormat::from_hwpx_str(nf.to_hwpx_str()), nf);
    }

    // 10-level numbering template rendering including ^10
    let mut num = RichNumberingDef::default();
    num.levels[1].format_string = "^1.^2.".to_string();
    num.levels[9].format_string = "[^1-^10]".to_string();
    let counters = [2, 3, 1, 1, 1, 1, 1, 1, 1, 4];
    assert_eq!(num.format_level(0, &counters), "2.");
    assert_eq!(num.format_level(1, &counters), "2.다.");
    assert_eq!(num.format_level(9, &counters), "[2-iv]");
}

#[test]
fn section_furniture_binary_roundtrips_and_columns() {
    // Inverted HWPX landscape convention
    assert!(!PageDef::landscape_from_hwpx_str("WIDELY"));
    assert!(PageDef::landscape_from_hwpx_str("NARROWLY"));
    assert_eq!(PageDef::landscape_to_hwpx_str(false), "WIDELY");
    assert_eq!(PageDef::landscape_to_hwpx_str(true), "NARROWLY");

    // 40-byte PAGE_DEF round-trip
    let rpd = RichPageDef {
        page: PageDef {
            landscape: true,
            gutter: HwpUnit::from_mm(10.0),
            ..PageDef::default()
        },
        binding: PageBinding::DuplexSided,
        raw_attr: 0,
    };
    let bytes = rpd.to_hwp5_bytes();
    let decoded = RichPageDef::from_hwp5_bytes(&bytes).expect("decode PAGE_DEF");
    assert_eq!(decoded.page, rpd.page);
    assert_eq!(decoded.binding, PageBinding::DuplexSided);

    // 30-byte & 28-byte FOOTNOTE_SHAPE round-trips
    let fns = FootnoteShape {
        number_format: NumberFormat::CircledDigit,
        prefix_char: '(',
        suffix_char: ')',
        start_number: 3,
        separator_length: SeparatorLength::FullColumn,
        numbering: NoteNumberingRule::RestartPage,
        placement: FootnotePlacement::MergedColumn,
        superscript: true,
        beneath_text: true,
        raw_unknown: Some(0x1234),
        ..FootnoteShape::default()
    };
    let fbytes = fns.to_hwp5_bytes();
    assert_eq!(fbytes.len(), 30);
    let fdec = FootnoteShape::from_hwp5_bytes(&fbytes).expect("decode 30B FOOTNOTE_SHAPE");
    assert_eq!(fdec.number_format, NumberFormat::CircledDigit);
    assert_eq!(fdec.separator_length, SeparatorLength::FullColumn);
    assert_eq!(fdec.numbering, NoteNumberingRule::RestartPage);
    assert_eq!(fdec.placement, FootnotePlacement::MergedColumn);
    assert_eq!(fdec.raw_unknown, Some(0x1234));

    let fns28 = FootnoteShape {
        raw_unknown: None,
        ..fns
    };
    let fbytes28 = fns28.to_hwp5_bytes();
    assert_eq!(fbytes28.len(), 28);
    let fdec28 = FootnoteShape::from_hwp5_bytes(&fbytes28).expect("decode 28B FOOTNOTE_SHAPE");
    assert_eq!(fdec28.start_number, 3);
    assert_eq!(fdec28.raw_unknown, None);

    // 14-byte PAGE_BORDER_FILL round-trip
    let pbf = PageBorderFill {
        apply_to: ApplyPageTarget::Odd,
        basis: PageBorderBasis::PaperBased,
        fill_area: PageFillArea::Page,
        border_fill_id: 4,
        offsets: Margins::uniform(HwpUnit::from_mm(5.0)),
        header_inside: true,
        footer_inside: false,
        text_border: false,
        raw_attr: 0,
    };
    let pbf_bytes = pbf.to_hwp5_bytes();
    let pbf_dec =
        PageBorderFill::from_hwp5_bytes(ApplyPageTarget::Odd, &pbf_bytes).expect("decode PBF");
    assert_eq!(pbf_dec.basis, PageBorderBasis::PaperBased);
    assert_eq!(pbf_dec.fill_area, PageFillArea::Page);
    assert_eq!(pbf_dec.border_fill_id, 4);
    assert!(pbf_dec.header_inside);

    // Unequal proportional ColDef (32768 scale)
    let col = ColDef {
        column_type: ColumnType::BalancedNewspaper,
        count: 2,
        same_width: false,
        proportional_weights: Some(vec![(10_240, 2_048), (20_480, 0)]),
        ..ColDef::default()
    };
    let spans = col.resolve_column_spans(HwpUnit::new(32_768));
    assert_eq!(
        spans,
        vec![
            (HwpUnit::new(0), HwpUnit::new(10_240)),
            (HwpUnit::new(12_288), HwpUnit::new(20_480))
        ]
    );

    // PageHidingFlags round-trip
    let ph = PageHidingFlags {
        hide_header: true,
        hide_footer: false,
        hide_master_page: true,
        hide_border: true,
        hide_fill: false,
        hide_page_num: true,
    };
    assert_eq!(PageHidingFlags::from_hwp5_bits(ph.to_hwp5_bits()), ph);
}

#[test]
fn shapes_common_obj_attr_nested_container_and_all_7_forms() {
    let mut common = CommonObjAttr {
        treat_as_char: false,
        affect_line_spacing: true,
        horz_rel_to: HorzRelTo::Page,
        vert_rel_to: VertRelTo::Para,
        horz_align: HorzObjAlign::Inside,
        vert_align: VertObjAlign::Center,
        width_rel_to: SizeRelTo::Absolute,
        height_rel_to: SizeRelTo::Absolute,
        text_wrap: TextWrapMode::BehindText,
        text_flow: TextFlowSide::LargestOnly,
        numbering_type: ObjNumberingType::Picture,
        allow_overlap: true,
        flow_with_text: true,
        prevent_page_break: 1,
        ..CommonObjAttr::default()
    };
    let attr = common.encode_hwp5_attr();
    // Verify absolute size basis bits `(4 << 15) | (2 << 18)` and flow_with_text bit 13
    assert_eq!(
        attr & ((0x07 << 15) | (0x03 << 18)),
        CommonObjAttr::HWP5_ABS_SIZE_BASIS_BITS
    );
    assert_ne!(attr & (1 << 13), 0);

    let mut decoded = CommonObjAttr::default();
    decoded.apply_hwp5_attr(attr);
    assert_eq!(decoded.horz_rel_to, HorzRelTo::Page);
    assert_eq!(decoded.horz_align, HorzObjAlign::Inside);
    assert_eq!(decoded.vert_align, VertObjAlign::Center);
    assert_eq!(decoded.text_wrap, TextWrapMode::BehindText);
    assert_eq!(decoded.text_flow, TextFlowSide::LargestOnly);
    assert_eq!(decoded.numbering_type, ObjNumberingType::Picture);
    assert!(decoded.allow_overlap);
    assert!(decoded.flow_with_text);

    // Negative current_height flip semantics
    let comp = ShapeComponentAttr {
        current_width: 4000,
        current_height: -2500,
        ..ShapeComponentAttr::default()
    };
    assert_eq!(
        comp.effective_size(),
        (HwpUnit::new(4000), HwpUnit::new(2500))
    );
    assert!(comp.is_effectively_flipped_v());
    assert!(!comp.is_effectively_flipped_h());

    // ArrowStyle (10) × ArrowSize (9)
    assert_eq!(ArrowStyle::ALL.len(), 10);
    assert_eq!(ArrowSize::ALL.len(), 9);
    for s in ArrowStyle::ALL {
        assert_eq!(ArrowStyle::from_hwp5(s.to_hwp5()), s);
    }
    for sz in ArrowSize::ALL {
        assert_eq!(ArrowSize::from_hwp5(sz.to_hwp5()), sz);
        let (ws, ls) = sz.scale_factors();
        assert!(ws > 0.0 && ls > 0.0);
    }

    // RectShape corner radius calculation
    let rect = RectShape {
        corner_radius_ratio: 50,
        corners: [(0, 0), (1000, 0), (1000, 400), (0, 400)],
    };
    assert_eq!(
        rect.corner_radius_for_size(HwpUnit::new(1000), HwpUnit::new(400)),
        HwpUnit::new(200)
    );

    // Recursive ContainerShape holding Line + Curve + all 7 FormObject controls
    let mut children = vec![
        RichShapeObject {
            geometry: DrawingGeometry::Line(LineShape {
                start: (0, 0),
                end: (2000, 1000),
                started_right_or_bottom: false,
                start_arrow: ArrowSpec {
                    style: ArrowStyle::FilledCircle,
                    size: ArrowSize::SmallSmall,
                    filled: true,
                },
                end_arrow: ArrowSpec {
                    style: ArrowStyle::Arrow,
                    size: ArrowSize::LargeLarge,
                    filled: true,
                },
            }),
            ..RichShapeObject::default()
        },
        RichShapeObject {
            geometry: DrawingGeometry::Curve(CurveShape {
                points: vec![(0, 0), (100, 200), (300, 200), (400, 0)],
                segment_types: vec![CurveSegmentType::Curve],
                closed: false,
            }),
            ..RichShapeObject::default()
        },
    ];
    for kind in FormControlKind::ALL {
        children.push(RichShapeObject {
            geometry: DrawingGeometry::Form(FormObject {
                kind,
                name: format!("{kind:?}"),
                ..FormObject::default()
            }),
            ..RichShapeObject::default()
        });
    }
    let group = RichShapeObject {
        common: common.clone(),
        component: comp,
        geometry: DrawingGeometry::Container(ContainerShape { children }),
    };
    let json = serde_json::to_string(&group).expect("serialize ContainerShape");
    let rt: RichShapeObject = serde_json::from_str(&json).expect("deserialize ContainerShape");
    if let DrawingGeometry::Container(c) = rt.geometry {
        assert_eq!(c.children.len(), 9);
    } else {
        panic!("expected Container geometry");
    }
    common.raw_attr = attr;
    assert_eq!(common.clone().raw_attr, attr);
}

#[test]
fn controls_hwp5_masks_ctrl_ids_rangetags_and_autonum() {
    // Control mask calculation (bits 4, 9, 10, 11, 17)
    let mask = compute_control_mask([
        CTRL_CHAR_FIELD_END,
        CTRL_CHAR_TAB,
        CTRL_CHAR_LINE_BREAK,
        CTRL_CHAR_DRAWING_TABLE,
        CTRL_CHAR_FOOTNOTE_ENDNOTE,
    ]);
    assert_ne!(mask & (1 << 4), 0);
    assert_ne!(mask & (1 << 9), 0);
    assert_ne!(mask & (1 << 10), 0);
    assert_ne!(mask & (1 << 11), 0);
    assert_ne!(mask & (1 << 17), 0);
    assert_eq!(ctrl_char_wire_units(CTRL_CHAR_TAB), 8);
    assert_eq!(ctrl_char_wire_units(CTRL_CHAR_LINE_BREAK), 1);

    // CtrlID wire LE reversal
    assert_eq!(ctrl_id_to_wire(CTRL_ID_TBL), *b" lbt");
    assert_eq!(ctrl_id_from_wire(*b" lbt"), CTRL_ID_TBL);
    assert_eq!(
        RichFieldKind::from_ctrl_id(CTRL_ID_FLD_MEMO),
        RichFieldKind::Memo
    );
    assert_eq!(RichFieldKind::ClickHere.to_ctrl_id(), CTRL_ID_FLD_CLK);

    // RangeTag 12-byte binary round-trip
    let tag = RangeTag {
        start: 5,
        end: 25,
        tag_type: RangeTagKind::Markpen.to_u8(),
        data: [0x11, 0x22, 0x33],
    };
    assert_eq!(tag.kind(), RangeTagKind::Markpen);
    let rt = RangeTag::from_hwp5_bytes(&tag.to_hwp5_bytes()).expect("decode RangeTag");
    assert_eq!(rt, tag);

    // AutoNum & PageNumPos formatting
    let an = AutoNum {
        kind: AutoNumKind::Table,
        format: NumberFormat::UpperRoman,
        prefix: "표 ".to_string(),
        suffix: ".".to_string(),
        ..AutoNum::default()
    };
    assert_eq!(an.format_value(4), "표 IV.");

    let pnp = PageNumPos {
        format: NumberFormat::Digit,
        position: PageNumPosition::BottomCenter,
        dash: true,
        ..PageNumPos::default()
    };
    assert_eq!(pnp.format_page(7), "- 7 -");
}

#[test]
fn table_extensions_and_preservation_roundtrip() {
    // CellBreakMode HWP 5.0 2-bit mapping (0=None, 1=CellBreak, 2=RowBreak)
    assert_eq!(CellBreakMode::from_hwp5(0), CellBreakMode::None);
    assert_eq!(CellBreakMode::from_hwp5(1), CellBreakMode::CellBreak);
    assert_eq!(CellBreakMode::from_hwp5(2), CellBreakMode::RowBreak);

    let tbl = Table::new_grid(42, 2, 2, HwpUnit::from_mm(120.0));
    let mut rich = RichTable::from(&tbl);
    rich.break_mode = CellBreakMode::RowBreak;
    rich.repeat_header = true;
    let attr = rich.encode_hwp5_table_attr();
    let mut dec = RichTable::default();
    dec.apply_hwp5_table_attr(attr);
    assert_eq!(dec.break_mode, CellBreakMode::RowBreak);
    assert!(dec.repeat_header);

    // RichTableCell LIST_HEADER attr round-trip & rotation
    let mut rcell = RichTableCell::from(TableCell::simple(0, 0, HwpUnit::from_mm(40.0), "A"));
    rcell.rotation_deg = 90;
    rcell.text_direction = VerticalTextMode::VerticalRotateLatin;
    rcell.line_wrap = CellLineWrap::Squeeze;
    rcell.cell.vertical_align = VerticalAlign::Bottom;
    let lattr = rcell.encode_hwp5_list_attr();
    let mut rcell2 = RichTableCell::from(TableCell::simple(0, 0, HwpUnit::from_mm(40.0), "A"));
    rcell2.apply_hwp5_list_attr(lattr);
    assert_eq!(rcell2.text_direction, VerticalTextMode::VerticalRotateLatin);
    assert_eq!(rcell2.line_wrap, CellLineWrap::Squeeze);
    assert_eq!(rcell2.cell.vertical_align, VerticalAlign::Bottom);
    assert_eq!(rcell.rotation(), CellRotation::Deg90);

    // RawRecord framing (short + extended >= 0xFFF)
    let short = RawRecord::new(0x5E, 1, vec![1, 2, 3, 4]);
    let mut buf = Vec::new();
    short.encode_to(&mut buf);
    assert_eq!(buf.len(), 8);
    let (dec_short, consumed) = RawRecord::decode_from(&buf).expect("decode short record");
    assert_eq!(consumed, 8);
    assert_eq!(dec_short, short);

    let big = RawRecord::new(0x63, 2, vec![0xAB; 5000]);
    let mut big_buf = Vec::new();
    big.encode_to(&mut big_buf);
    assert_eq!(big_buf.len(), 8 + 5000);
    let (dec_big, big_consumed) = RawRecord::decode_from(&big_buf).expect("decode big record");
    assert_eq!(big_consumed, 8 + 5000);
    assert_eq!(dec_big, big);

    // SHA-256 test vector ("abc") & RecordSeal
    let abc_hash = sha256_digest(b"abc");
    assert_eq!(
        abc_hash,
        [
            0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
            0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
            0xf2, 0x00, 0x15, 0xad
        ]
    );
    let seal = RecordSeal::create(b"model-v1", b"raw-bytes");
    assert!(seal.matches_model(b"model-v1"));
    assert!(!seal.matches_model(b"model-v2"));

    // DocumentLossless full envelope JSON round-trip
    let mut env = DocumentLossless::from_document(Document::sample_demo());
    env.preservation
        .extra_streams
        .insert("DocOptions/_LinkDoc".to_string(), vec![0, 1, 2]);
    let env_json = serde_json::to_string(&env).expect("serialize DocumentLossless");
    let env_rt: DocumentLossless =
        serde_json::from_str(&env_json).expect("deserialize DocumentLossless");
    assert_eq!(
        env_rt.preservation.extra_streams.get("DocOptions/_LinkDoc"),
        Some(&vec![0, 1, 2])
    );
    assert_eq!(env_rt.document.sections.len(), 1);
}

#[test]
fn doc_properties_file_header_preview_and_paragraph_ext() {
    let mut fh = FileHeader::default();
    fh.set_flag(FileHeader::FLAG_COMPRESSED, true);
    fh.set_flag(FileHeader::FLAG_TRACK_CHANGES, true);
    assert!(fh.is_compressed());
    assert!(fh.has_track_changes());
    assert!(!fh.is_encrypted());

    let props = DocProperties {
        section_count: 2,
        page_start_num: 5,
        footnote_start_num: 2,
        caret_para_id: 99,
        ..DocProperties::default()
    };
    let pbytes = props.to_hwp5_bytes();
    let pdec = DocProperties::from_hwp5_bytes(&pbytes).expect("decode DocProperties");
    assert_eq!(pdec.section_count, 2);
    assert_eq!(pdec.page_start_num, 5);
    assert_eq!(pdec.caret_para_id, 99);

    let png_sig = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00];
    assert_eq!(
        PreviewImage::from_bytes(png_sig).format,
        PreviewImageFormat::Png
    );
    assert_eq!(
        PreviewImage::from_bytes(b"BM\x00\x00".to_vec()).format,
        PreviewImageFormat::Bmp
    );
    assert_eq!(
        PreviewImage::from_bytes(b"GIF89a".to_vec()).format,
        PreviewImageFormat::Gif
    );

    // PARA_HEADER char_count MSB encode/decode
    let wire = ParagraphExt::encode_char_count(42, true);
    assert_eq!(ParagraphExt::decode_char_count(wire), (42, true));
    let wire2 = ParagraphExt::encode_char_count(42, false);
    assert_eq!(ParagraphExt::decode_char_count(wire2), (42, false));

    let empty = Paragraph::default();
    assert!(empty.should_omit_hwp5_para_text());
    let non_empty = Paragraph::from_text("hello");
    assert!(!non_empty.should_omit_hwp5_para_text());

    // LayoutCompatibility 20-byte round-trip
    let lc = LayoutCompatibility {
        char_flags: 1,
        para_flags: 2,
        object_flags: 3,
        table_flags: 4,
        footnote_flags: 5,
    };
    assert_eq!(LayoutCompatibility::from_bytes(&lc.to_bytes()), Some(lc));
}

#[test]
fn extra_helpers_effective_size_tabs_endnote_arrows_and_form_tags() {
    let cs = CharShape {
        base_size: HwpUnit::from_pt(10.0),
        superscript: true,
        rel_sizes: [100, 110, 100, 100, 100, 100, 100],
        ..CharShape::default()
    };
    assert_eq!(
        cs.effective_size_for_script(ScriptGroup::Hangul),
        HwpUnit::new(580)
    );
    assert_eq!(
        cs.effective_size_for_script(ScriptGroup::Latin),
        HwpUnit::new(638)
    );

    assert_eq!(Alignment::from_hwpx_str("DIVIDE"), Alignment::DIVIDE);
    assert_eq!(Alignment::DIVIDE.to_hwpx_str(), "DISTRIBUTE_SPACE");

    let tab = RichTabDef {
        id: 1,
        auto_tab_left: false,
        auto_tab_right: false,
        stops: vec![
            RichTabStop {
                position: HwpUnit::from_pt(80.0),
                align: TabAlign::Right,
                leader: BorderLineStyle::CircleDot,
            },
            RichTabStop {
                position: HwpUnit::from_pt(30.0),
                align: TabAlign::Decimal,
                leader: BorderLineStyle::Dot,
            },
        ],
        raw_data: None,
    };
    let s1 = tab.next_stop(HwpUnit::from_pt(10.0), HwpUnit::from_pt(40.0));
    assert_eq!(s1.position, HwpUnit::from_pt(30.0));
    assert_eq!(s1.align, TabAlign::Decimal);
    let s2 = tab.next_stop(HwpUnit::from_pt(30.0), HwpUnit::from_pt(40.0));
    assert_eq!(s2.position, HwpUnit::from_pt(80.0));
    assert_eq!(s2.leader, BorderLineStyle::CircleDot);
    let s3 = tab.next_stop(HwpUnit::from_pt(90.0), HwpUnit::from_pt(40.0));
    assert_eq!(s3.position, HwpUnit::from_pt(120.0));

    let en = EndnoteShape {
        number_format: NumberFormat::LowerRoman,
        prefix_char: '[',
        suffix_char: ']',
        placement: EndnotePlacement::EndOfSection,
        ..EndnoteShape::default()
    };
    assert_eq!(en.format_marker(4), "[iv]");
    let en_rt = EndnoteShape::from_hwp5_bytes(&en.to_hwp5_bytes()).expect("decode EndnoteShape");
    assert_eq!(en_rt.placement, EndnotePlacement::EndOfSection);
    assert_eq!(en_rt.format_marker(4), "[iv]");

    for s in ArrowStyle::ALL {
        assert_eq!(ArrowStyle::from_hwpx_str(s.to_hwpx_str()), s);
    }
    for sz in ArrowSize::ALL {
        assert_eq!(ArrowSize::from_hwpx_str(sz.to_hwpx_str()), sz);
    }
    for fk in FormControlKind::ALL {
        assert_eq!(FormControlKind::from_hwpx_tag(fk.to_hwpx_tag()), Some(fk));
    }
}

#[test]
fn document_lossless_facade_accessors_and_ruby_annotation() {
    let mut lossless = DocumentLossless::from_document(Document::new_blank());
    assert_eq!(lossless.document().sections.len(), 1);
    lossless.document_mut().summary.title = "Ruby Test".to_string();
    assert_eq!(lossless.document().summary.title, "Ruby Test");

    lossless.attach_ruby_annotation(0, 0, "大韓民國", "대한민국");
    let ext = lossless
        .paragraph_exts
        .get(&(0, 0))
        .expect("ruby paragraph ext");
    assert_eq!(ext.rich_controls.len(), 1);
    match &ext.rich_controls[0] {
        RichInlineControl::Ruby(ruby) => {
            assert_eq!(ruby.main_text, "大韓民國");
            assert_eq!(ruby.ruby_text, "대한민국");
            assert_eq!(ruby.pos_type, RubyPosition::Top);
            assert_eq!(ruby.align, RubyAlign::Center);
            assert_eq!(ruby.sz_ratio, 50);
        }
        other => panic!("expected Ruby control, got {other:?}"),
    }
}

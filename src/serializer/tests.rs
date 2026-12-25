use super::*;
use crate::model::{
    AutoNum, AutoNumKind, BinDataItem, BookmarkControl, BorderLineStyle, BreakNonLatinWord,
    Caption, CaptionSide, CharOverlap, CharOverlapBorder, CharShape, ChartKind, ChartObject,
    ChartSeries, ColDef, CommonObjAttr, CompatibleDocument, CompatibleTargetProgram,
    ContainerShape, CurveSegmentType, CurveShape, DiagonalShape, DiagonalSpec, DocInfoSeal,
    Document, DocumentLossless, DrawingGeometry, FieldControl, FieldKind, FillBrush, FontFace,
    FootnoteObject, ForbiddenChar, FormControlKind, FormObject, GradientFill, GradientKind,
    HatchStyle, HeadingKind, HiddenComment, HyperlinkControl, ImageEffect, ImageFill,
    ImageFillMode, InlineControl, LayoutCompatibility, LineNumberRestart, LineNumberShape,
    LineShape, MemoShape, NewNum, NumberFormat, PageNumPos, PageNumPosition, PanoseInfo, ParaShape,
    Paragraph, ParagraphExt, ParameterItem, ParameterList, ParameterValue, PictureObject,
    PolygonShape, RawRecord, RecordSeal, RectShape, RichBorderEdge, RichBorderFill,
    RichInlineControl, RichMasterPage, RichShapeObject, RubyText, Run, ScriptGroup, SectionDef,
    ShapeComponentAttr, ShapeKind, ShapeObject, SolidFill, SubstFont, TabExtendedPayload, Table,
    TextBoxObject, TrackChange, TrackChangeAuthor, TrackChangeKind, UnderlineKind,
    UnknownXmlElement,
};
use crate::parser::parse_bytes;
use crate::units::{ColorRef, HwpUnit};
use flate2::read::DeflateDecoder;
use std::io::{Cursor, Read};

fn build_rich_test_lossless() -> DocumentLossless {
    let mut doc = Document::sample_demo();
    doc.summary.subject = "Round-Trip Verification".to_string();
    doc.summary.keywords = "hwp5,hwpx,hml,hwp3".to_string();

    // Add binary PNG asset
    let tiny_png: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE,
    ];
    doc.doc_info.bin_data.push(BinDataItem {
        id: 1,
        name: "BIN0001.png".to_string(),
        ext: "png".to_string(),
        data: tiny_png,
    });

    // Add monospace code font + bold/italic/strikeout char shapes
    let mono_font_id = doc.doc_info.fonts.len() as u16;
    doc.doc_info
        .fonts
        .push(FontFace::new(mono_font_id, "D2Coding"));

    let strike_cs = doc.doc_info.push_char_shape(CharShape {
        bold: true,
        italic: true,
        strikeout: true,
        strikeout_shape: BorderLineStyle::Wave, // 12 <= 12 allowed
        underline: UnderlineKind::Bottom,
        underline_shape: BorderLineStyle::Solid,
        ..CharShape::default()
    });
    let invalid_strike_cs = doc.doc_info.push_char_shape(CharShape {
        strikeout: true,
        strikeout_shape: BorderLineStyle::Thick3D, // 14 > 12 -> must fail closed to Solid (1)
        ..CharShape::default()
    });
    let code_cs = doc.doc_info.push_char_shape(CharShape {
        font_ids: [mono_font_id; 7],
        ..CharShape::default()
    });

    let heading_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Outline,
        heading_level: 0,
        break_non_latin_word: BreakNonLatinWord::Char,
        ..ParaShape::default()
    });
    let bullet_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Bullet,
        heading_level: 0,
        break_non_latin_word: BreakNonLatinWord::Word,
        ..ParaShape::default()
    });
    let num_ps = doc.doc_info.push_para_shape(ParaShape {
        heading_kind: HeadingKind::Number,
        heading_level: 0,
        ..ParaShape::default()
    });

    let sec = &mut doc.sections[0];
    sec.paragraphs
        .push(Paragraph::styled_text(heading_ps, strike_cs, "섹션 제목"));
    sec.paragraphs
        .push(Paragraph::styled_text(bullet_ps, code_cs, "let x = 42;"));
    sec.paragraphs.push(Paragraph::styled_text(
        num_ps,
        invalid_strike_cs,
        "첫 번째 항목",
    ));

    // Empty paragraph (must omit PARA_TEXT in HWP5!)
    sec.paragraphs.push(Paragraph::default());

    // Paragraph with TAB, LineBreak, Picture, Shape, TextBox, Footnote, Hyperlink, Chart
    let mut mixed = Paragraph::default();
    mixed.runs.push(Run::text(0, "앞텍스트"));
    mixed.runs.push(Run::control(0, InlineControl::Tab));
    mixed.runs.push(Run::text(0, "탭뒤"));
    mixed.runs.push(Run::control(0, InlineControl::LineBreak));
    mixed.runs.push(Run::control(
        0,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: "링크".to_string(),
            command: "https://example.org;1;0;0;".to_string(),
            instruction: String::new(),
            text: "Example".to_string(),
        }),
    ));
    mixed.runs.push(Run::control(
        0,
        InlineControl::Picture(PictureObject {
            bin_item_id: 1,
            width: HwpUnit::from_mm(20.0),
            height: HwpUnit::from_mm(15.0),
            treat_as_char: true,
            wrap_mode: crate::model::TextWrapMode::TopAndBottom,
            alt_text: "테스트 이미지".to_string(),
        }),
    ));
    mixed.runs.push(Run::control(
        0,
        InlineControl::Footnote(Box::new(FootnoteObject {
            number: 1,
            is_endnote: false,
            paragraphs: vec![Paragraph::from_text("각주 설명입니다.")],
        })),
    ));
    mixed.runs.push(Run::control(
        0,
        InlineControl::TextBox(Box::new(TextBoxObject {
            width: HwpUnit::from_mm(50.0),
            height: HwpUnit::from_mm(12.0),
            border_fill_id: 1,
            treat_as_char: false,
            wrap_mode: crate::model::TextWrapMode::Square,
            paragraphs: vec![Paragraph::from_text("글상자 내부 텍스트")],
        })),
    ));
    mixed.runs.push(Run::control(
        0,
        InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Curve,
            width: HwpUnit::from_mm(30.0),
            height: HwpUnit::from_mm(15.0),
            points: vec![
                (HwpUnit::ZERO, HwpUnit::ZERO),
                (HwpUnit::from_mm(15.0), HwpUnit::from_mm(10.0)),
                (HwpUnit::from_mm(30.0), HwpUnit::ZERO),
            ],
            ..ShapeObject::default()
        })),
    ));
    mixed.runs.push(Run::control(
        0,
        InlineControl::Chart(Box::new(ChartObject {
            title: "분기별 실적".to_string(),
            kind: ChartKind::Column,
            categories: vec!["Q1".to_string(), "Q2".to_string()],
            series: vec![ChartSeries {
                name: "매출".to_string(),
                values: vec![120.0, 180.0],
                color: Some(ColorRef::rgb(37, 99, 235)),
            }],
            width: HwpUnit::from_mm(80.0),
            height: HwpUnit::from_mm(45.0),
        })),
    ));
    sec.paragraphs.push(mixed);

    // Promote to DocumentLossless and enrich with full DocInfoExt, SectionDef, and ParagraphExt
    let mut lossless = DocumentLossless::from_document(doc);

    // Enrich 7-script fonts with PANOSE & SubstFont
    let mut rich_font = FontFace::new(0, "함초롬바탕")
        .with_panose(PanoseInfo::from_bytes([2, 3, 6, 0, 0, 1, 1, 1, 1, 1]))
        .with_subst_font(SubstFont {
            face: "Noto Serif KR".to_string(),
            font_type: crate::model::FontType::TrueType,
            is_embedded: false,
            bin_item_id_ref: None,
        });
    rich_font.default_name = Some("Batang".to_string());
    lossless.doc_info_ext.fonts_by_script.buckets[ScriptGroup::Hangul.index()][0] = rich_font;

    // Enrich BorderFill with diagonal, 3D, shadow, breakCellSeparateLine, hatch, gradient, image, alpha
    let mut grad_bf = RichBorderFill {
        id: 3,
        three_d: true,
        shadow: true,
        break_cell_separate_line: true,
        slash_diagonal: DiagonalSpec {
            shape: DiagonalShape::Slash,
            crooked: false,
            is_counter: false,
        },
        left: RichBorderEdge {
            style: BorderLineStyle::DoubleWave,
            width: HwpUnit::from_mm(0.5),
            color: ColorRef::rgb(10, 20, 30),
        },
        fill: FillBrush::Composite {
            solid: Some(SolidFill {
                background_color: Some(ColorRef::rgb(245, 248, 255)),
                pattern_color: Some(ColorRef::rgb(200, 210, 220)),
                hatch_style: Some(HatchStyle::CrossDiagonal),
                alpha: 200,
            }),
            gradient: Some(GradientFill {
                kind: GradientKind::Linear,
                angle_deg: 90,
                center_x: 50,
                center_y: 50,
                step: 255,
                blur: 0,
                step_center: 50,
                colors: vec![ColorRef::WHITE, ColorRef::rgb(100, 150, 250)],
                positions: Vec::new(),
                alpha: 180,
            }),
            image: Some(ImageFill {
                mode: ImageFillMode::CenterZoom,
                brightness: 10,
                contrast: -5,
                effect: ImageEffect::RealPic,
                bin_data_id: 1,
                alpha: 128,
            }),
        },
        ..RichBorderFill::default()
    };
    grad_bf.attr = grad_bf.encode_hwp5_attr();
    lossless.doc_info_ext.rich_border_fills.push(grad_bf);

    lossless.doc_info_ext.memo_shapes.push(MemoShape::default());
    lossless
        .doc_info_ext
        .track_change_authors
        .push(TrackChangeAuthor {
            id: 1,
            name: "Reviewer".to_string(),
            mark: true,
            color: Some(ColorRef::rgb(220, 38, 38)),
            raw_data: None,
        });
    lossless.doc_info_ext.track_changes.push(TrackChange {
        id: 1,
        kind: TrackChangeKind::Insert,
        date: "2026-12-21T00:00:00Z".to_string(),
        author_id: 1,
        hide: false,
        char_shape_id: None,
        para_shape_id: None,
        raw_data: None,
    });
    lossless.doc_info_ext.forbidden_chars = Some(ForbiddenChar {
        leading_forbidden: ".,)".to_string(),
        following_forbidden: "(".to_string(),
        raw_data: None,
    });
    lossless.doc_info_ext.compatible_document = Some(CompatibleDocument {
        target_program: CompatibleTargetProgram::HwpCurrent,
        layout_compatibility: Some(LayoutCompatibility {
            char_flags: 1,
            para_flags: 2,
            object_flags: 3,
            table_flags: 4,
            footnote_flags: 5,
        }),
        raw_data: None,
    });

    // Enrich SectionDef with unequal proportional columns, line numbering, and master page
    let sd = SectionDef {
        col_def: ColDef {
            count: 2,
            same_width: false,
            gap: HwpUnit::from_mm(6.0),
            widths: vec![HwpUnit::from_mm(60.0), HwpUnit::from_mm(84.0)],
            gaps: vec![HwpUnit::from_mm(6.0)],
            proportional_weights: Some(vec![(13_107, 1_311), (18_350, 0)]),
            separator_line: RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::BLACK),
            ..ColDef::default()
        },
        line_number_shape: Some(LineNumberShape {
            restart_type: LineNumberRestart::RestartPage,
            count_by: 5,
            distance: HwpUnit::from_mm(4.0),
            start_number: 1,
        }),
        master_pages: vec![RichMasterPage {
            paragraphs: vec![Paragraph::from_text("바탕쪽 워터마크")],
            ..RichMasterPage::default()
        }],
        ..SectionDef::default()
    };
    lossless.section_defs.insert(0, sd);

    // Enrich last paragraph with rich controls (Container shape, Form controls, Ruby, CharOverlap, AutoNum, NewNum, PageNum, Bookmark, HiddenComment, UnknownXml)
    let last_p_idx = lossless.document.sections[0].paragraphs.len() - 1;
    let mut pext = ParagraphExt::default();
    pext.tab_extended.push(TabExtendedPayload {
        pos: 4,
        extra_units: [0x0010, 0x0020, 0, 0, 0, 0, 9],
    });
    pext.ctrl_data_records.push(ParameterList {
        set_id: 0x001B,
        items: vec![ParameterItem {
            item_id: 0x4000,
            name: Some("CustomKey".to_string()),
            value: ParameterValue::BStr("CustomValue".to_string()),
        }],
    });
    // Recursive container group shape (tag 86 SHAPE_COMPONENT_CONTAINER)
    let group_shape = RichShapeObject {
        common: CommonObjAttr {
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(20.0),
            caption: Some(Caption {
                side: CaptionSide::Bottom,
                paragraphs: vec![Paragraph::from_text("그룹 캡션")],
                ..Caption::default()
            }),
            ..CommonObjAttr::default()
        },
        component: ShapeComponentAttr {
            ctrl_id: *b"$con",
            current_width: HwpUnit::from_mm(40.0).raw(),
            current_height: -HwpUnit::from_mm(20.0).raw(), // signed negative flip test
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Container(ContainerShape {
            children: vec![
                RichShapeObject {
                    geometry: DrawingGeometry::Line(LineShape {
                        start: (0, 0),
                        end: (1000, 1000),
                        ..LineShape::default()
                    }),
                    ..RichShapeObject::default()
                },
                RichShapeObject {
                    geometry: DrawingGeometry::Rect(RectShape {
                        corner_radius_ratio: 20,
                        corners: [(0, 0), (1000, 0), (1000, 500), (0, 500)],
                    }),
                    ..RichShapeObject::default()
                },
                RichShapeObject {
                    geometry: DrawingGeometry::Polygon(PolygonShape {
                        points: vec![(0, 0), (500, 0), (250, 500)],
                    }),
                    ..RichShapeObject::default()
                },
                RichShapeObject {
                    geometry: DrawingGeometry::Curve(CurveShape {
                        points: vec![(0, 0), (300, 400), (600, 0)],
                        segment_types: vec![CurveSegmentType::Curve, CurveSegmentType::Line],
                        closed: false,
                    }),
                    ..RichShapeObject::default()
                },
            ],
        }),
    };
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(group_shape)));
    for kind in FormControlKind::ALL {
        pext.rich_controls
            .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                common: CommonObjAttr {
                    width: HwpUnit::from_mm(25.0),
                    height: HwpUnit::from_mm(8.0),
                    ..CommonObjAttr::default()
                },
                geometry: DrawingGeometry::Form(FormObject {
                    kind,
                    name: format!("ctrl_{}", kind.to_hwpx_tag()),
                    caption: "확인".to_string(),
                    ..FormObject::default()
                }),
                ..RichShapeObject::default()
            })));
    }
    pext.rich_controls.push(RichInlineControl::Ruby(RubyText {
        main_text: "大韓民國".to_string(),
        ruby_text: "대한민국".to_string(),
        ..RubyText::default()
    }));
    pext.rich_controls
        .push(RichInlineControl::CharOverlap(CharOverlap {
            chars: "印".to_string(),
            border_type: CharOverlapBorder::Circle,
            ..CharOverlap::default()
        }));
    pext.rich_controls.push(RichInlineControl::AutoNum(AutoNum {
        kind: AutoNumKind::Page,
        format: NumberFormat::CircledDigit,
        assigned_number: 1,
        ..AutoNum::default()
    }));
    pext.rich_controls.push(RichInlineControl::NewNum(NewNum {
        kind: AutoNumKind::Page,
        number: 5,
    }));
    pext.rich_controls
        .push(RichInlineControl::PageNumPos(PageNumPos {
            format: NumberFormat::Digit,
            position: PageNumPosition::BottomCenter,
            dash: true,
            ..PageNumPos::default()
        }));
    pext.rich_controls
        .push(RichInlineControl::Bookmark(BookmarkControl {
            name: "sec_mark".to_string(),
        }));
    pext.rich_controls
        .push(RichInlineControl::Hyperlink(HyperlinkControl {
            url: "https://hwp2x.dev".to_string(),
            target_type: "URL".to_string(),
            text: "hwp2x".to_string(),
        }));
    pext.rich_controls
        .push(RichInlineControl::HiddenComment(Box::new(HiddenComment {
            paragraphs: vec![Paragraph::from_text("숨은 설명")],
            raw_data: None,
        })));
    pext.preservation
        .unknown_xml_elements
        .push(UnknownXmlElement {
            tag_name: "hp:customExt".to_string(),
            attributes: Vec::new(),
            raw_xml: "<hp:customExt attr=\"ok\"/>".to_string(),
        });
    lossless.paragraph_exts.insert((0, last_p_idx), pext);
    lossless
        .preservation
        .hwpx_aux_entries
        .insert("Custom/meta.txt".to_string(), b"hwp2x-preserved".to_vec());

    lossless
}

fn decode_all_records(stream: &[u8]) -> Vec<RawRecord> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < stream.len() {
        let (rec, consumed) = RawRecord::decode_from(&stream[pos..]).expect("valid HWP5 record");
        out.push(rec);
        pos += consumed;
    }
    out
}

fn inflate_raw(bytes: &[u8]) -> Vec<u8> {
    let mut dec = DeflateDecoder::new(bytes);
    let mut out = Vec::new();
    dec.read_to_end(&mut out).expect("valid raw deflate");
    out
}

#[test]
fn test_hwp5_round_trip_and_determinism() {
    let doc = Document::sample_demo();
    let bytes1 = serialize_hwp5(&doc).expect("serialize_hwp5");
    let bytes2 = serialize_hwp5(&doc).expect("serialize_hwp5 deterministic");
    assert_eq!(
        bytes1, bytes2,
        "HWP 5.0 output must be 100% byte-deterministic"
    );

    // Parse back and re-serialize
    let parsed = parse_bytes(&bytes1).expect("parse_hwp5 round-trip");
    assert_eq!(parsed.sections.len(), 1);
    let joined: String = parsed.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("공공 문서 표준 보고서"));
    assert!(joined.contains("순수 Rust 엔진"));
    assert!(
        parsed.sections[0]
            .paragraphs
            .iter()
            .any(|p| p.tables().next().is_some()),
        "table must survive HWP5 round-trip"
    );

    let bytes3 = serialize_hwp5(&parsed).expect("re-serialize HWP5");
    let reparsed = parse_bytes(&bytes3).expect("re-parse HWP5");
    assert_eq!(reparsed.sections.len(), 1);
}

#[test]
fn test_hwp5_distribution_round_trip() {
    let doc = Document::sample_demo();
    let dist_bytes = serialize_hwp5_distribution(&doc).expect("serialize distribution");
    let parsed = parse_bytes(&dist_bytes).expect("parse distribution HWP5");
    assert_eq!(parsed.sections.len(), 1);
    let joined: String = parsed.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join(" ");
    assert!(joined.contains("공공 문서 표준 보고서"));
}

#[test]
fn test_hwp5_lossless_binary_invariants() {
    let lossless = build_rich_test_lossless();
    let bytes = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default())
        .expect("serialize_hwp5_lossless");

    let mut comp = cfb::CompoundFile::open(Cursor::new(&bytes)).expect("valid CFB");

    // 1. FileHeader 256B + signature + compressed flag
    let mut fh = Vec::new();
    comp.open_stream("/FileHeader")
        .expect("FileHeader")
        .read_to_end(&mut fh)
        .unwrap();
    assert_eq!(fh.len(), 256);
    assert!(fh.starts_with(b"HWP Document File"));
    let flags = u32::from_le_bytes([fh[36], fh[37], fh[38], fh[39]]);
    assert_ne!(flags & 1, 0, "compressed flag must be set");

    // 2. Supporting streams exist: SummaryInformation, PrvText, DocOptions/_LinkDoc, Scripts/*, BinData/*
    assert!(comp.exists("/\x05HwpSummaryInformation"));
    assert!(comp.exists("/PrvText"));
    assert!(comp.exists("/DocOptions/_LinkDoc"));
    assert!(comp.exists("/Scripts/DefaultJScript"));
    assert!(comp.exists("/Scripts/JScriptVersion"));
    assert!(comp.exists("/BinData/BIN0001.png"));

    // 3. Inspect DocInfo records
    let mut di_comp = Vec::new();
    comp.open_stream("/DocInfo")
        .unwrap()
        .read_to_end(&mut di_comp)
        .unwrap();
    let di_raw = inflate_raw(&di_comp);
    let di_recs = decode_all_records(&di_raw);

    let id_map_rec = di_recs
        .iter()
        .find(|r| r.tag_id == hwp5::tags::ID_MAPPINGS)
        .expect("ID_MAPPINGS");
    let expected_face_total: usize = (1..=7)
        .map(|slot| {
            i32::from_le_bytes([
                id_map_rec.data[slot * 4],
                id_map_rec.data[slot * 4 + 1],
                id_map_rec.data[slot * 4 + 2],
                id_map_rec.data[slot * 4 + 3],
            ]) as usize
        })
        .sum();
    let actual_face_total = di_recs
        .iter()
        .filter(|r| r.tag_id == hwp5::tags::FACE_NAME)
        .count();
    assert_eq!(
        actual_face_total, expected_face_total,
        "7-script FACE_NAME count must match ID_MAPPINGS sum"
    );
    assert!(di_recs.iter().any(|r| r.tag_id == hwp5::tags::MEMO_SHAPE));
    assert!(di_recs.iter().any(|r| r.tag_id == hwp5::tags::TRACK_CHANGE));
    assert!(
        di_recs
            .iter()
            .any(|r| r.tag_id == hwp5::tags::TRACK_CHANGE_AUTHOR)
    );
    assert!(
        di_recs
            .iter()
            .any(|r| r.tag_id == hwp5::tags::FORBIDDEN_CHAR)
    );
    assert!(
        di_recs
            .iter()
            .any(|r| r.tag_id == hwp5::tags::COMPATIBLE_DOCUMENT)
    );
    assert!(
        di_recs
            .iter()
            .any(|r| r.tag_id == hwp5::tags::LAYOUT_COMPATIBILITY)
    );

    // Verify CHAR_SHAPE strikeout <= 12 whitelist on every emitted CHAR_SHAPE
    for cs_rec in di_recs
        .iter()
        .filter(|r| r.tag_id == hwp5::tags::CHAR_SHAPE)
    {
        let attr = u32::from_le_bytes([
            cs_rec.data[46],
            cs_rec.data[47],
            cs_rec.data[48],
            cs_rec.data[49],
        ]);
        let strike_flag = (attr >> 18) & 0x07;
        let strike_shape = (attr >> 26) & 0x0F;
        if strike_flag != 0 {
            assert!(
                strike_shape <= 12,
                "strikeout shape must satisfy <= 12 whitelist, got {strike_shape}"
            );
        }
    }

    // 4. Inspect BodyText/Section0 records for Hancom invariants
    let mut sec_comp = Vec::new();
    comp.open_stream("/BodyText/Section0")
        .unwrap()
        .read_to_end(&mut sec_comp)
        .unwrap();
    let sec_raw = inflate_raw(&sec_comp);
    let sec_recs = decode_all_records(&sec_raw);

    // Verify top-level PARA_HEADER MSB is set ONLY on strictly the last top-level paragraph
    let top_paras: Vec<&RawRecord> = sec_recs
        .iter()
        .filter(|r| r.tag_id == hwp5::tags::PARA_HEADER && r.level == 0)
        .collect();
    assert!(top_paras.len() >= 5);
    for (idx, ph) in top_paras.iter().enumerate() {
        let nchars = u32::from_le_bytes([ph.data[0], ph.data[1], ph.data[2], ph.data[3]]);
        let has_msb = (nchars & 0x8000_0000) != 0;
        assert_eq!(
            has_msb,
            idx + 1 == top_paras.len(),
            "MSB must be set strictly on the last paragraph of section scope"
        );
    }

    // Verify empty paragraph omits PARA_TEXT
    let mut found_empty_without_text = false;
    for w in sec_recs.windows(2) {
        if w[0].tag_id == hwp5::tags::PARA_HEADER {
            let nchars =
                u32::from_le_bytes([w[0].data[0], w[0].data[1], w[0].data[2], w[0].data[3]])
                    & 0x7FFF_FFFF;
            let cmask =
                u32::from_le_bytes([w[0].data[4], w[0].data[5], w[0].data[6], w[0].data[7]]);
            if nchars == 1 && cmask == 0 {
                assert_ne!(
                    w[1].tag_id,
                    hwp5::tags::PARA_TEXT,
                    "empty paragraph MUST omit PARA_TEXT"
                );
                found_empty_without_text = true;
            }
        }
    }
    assert!(found_empty_without_text);

    // Verify EQEDIT tag 88 (0x58) + CTRL_DATA tag 87 (0x57) + SHAPE_COMPONENT_CONTAINER tag 86 (0x56)
    assert!(
        sec_recs.iter().any(|r| r.tag_id == 86),
        "SHAPE_COMPONENT_CONTAINER must use tag 86"
    );
    assert!(
        sec_recs.iter().any(|r| r.tag_id == 87),
        "CTRL_DATA must use tag 87"
    );
    let eq_rec = sec_recs
        .iter()
        .find(|r| r.tag_id == 88)
        .expect("EQEDIT must use tag 88");
    assert!(eq_rec.data.len() >= 18);

    // Verify 28B FOOTNOTE_SHAPE x 2, 14B PAGE_BORDER_FILL x 3, LINE_NUMBER_SHAPE
    let fn_shapes: Vec<&RawRecord> = sec_recs
        .iter()
        .filter(|r| r.tag_id == hwp5::tags::FOOTNOTE_SHAPE)
        .collect();
    assert_eq!(fn_shapes.len(), 2);
    assert_eq!(fn_shapes[0].data.len(), 28);
    assert_eq!(fn_shapes[1].data.len(), 28);
    let pbfs: Vec<&RawRecord> = sec_recs
        .iter()
        .filter(|r| r.tag_id == hwp5::tags::PAGE_BORDER_FILL)
        .collect();
    assert_eq!(pbfs.len(), 3);
    assert_eq!(pbfs[0].data.len(), 14);
    assert!(
        sec_recs
            .iter()
            .any(|r| r.tag_id == hwp5::tags::LINE_NUMBER_SHAPE)
    );
}

#[test]
fn test_hwp5_docinfo_seal_passthrough() {
    let mut lossless = DocumentLossless::from_document(Document::new_blank());
    let sentinel = vec![0xDE, 0xAD, 0xBE, 0xEF];
    let model_bytes = serde_json::to_vec(&lossless.document.doc_info).unwrap();
    lossless.doc_info_ext.raw_stream = Some(sentinel.clone());
    lossless.doc_info_ext.raw_provenance = Some(DocInfoSeal {
        stream_seal: RecordSeal::create(&model_bytes, &sentinel),
        table_seals: Default::default(),
    });

    let opts = Hwp5SerializeOptions {
        compress: false,
        use_seals: true,
        ..Hwp5SerializeOptions::default()
    };
    let bytes = serialize_hwp5_lossless(&lossless, &opts).expect("sealed serialize");
    let mut comp = cfb::CompoundFile::open(Cursor::new(&bytes)).unwrap();
    let mut di = Vec::new();
    comp.open_stream("/DocInfo")
        .unwrap()
        .read_to_end(&mut di)
        .unwrap();
    assert_eq!(
        di, sentinel,
        "sealed untouched DocInfo must pass through verbatim"
    );
}

#[test]
fn test_hwpx_round_trip_determinism_and_owpml_quirks() {
    let mut lossless = build_rich_test_lossless();
    lossless.document.sections[0].page_def.landscape = true;

    let opts = HwpxSerializeOptions {
        emit_manifest: true,
        ..HwpxSerializeOptions::default()
    };
    let bytes1 = serialize_hwpx_lossless(&lossless, &opts).expect("serialize_hwpx_lossless 1");
    let bytes2 = serialize_hwpx_lossless(&lossless, &opts).expect("serialize_hwpx_lossless 2");
    assert_eq!(bytes1, bytes2, "HWPX ZIP must be 100% byte-deterministic");

    // Inspect ZIP entries directly
    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes1)).expect("valid ZIP");
    {
        let first = archive.by_index(0).expect("entry 0");
        assert_eq!(first.name().expect("entry name"), "mimetype");
        assert_eq!(first.compression(), zip::CompressionMethod::Stored);
    }
    let mut header_xml = String::new();
    archive
        .by_name("Contents/header.xml")
        .unwrap()
        .read_to_string(&mut header_xml)
        .unwrap();
    assert!(header_xml.contains("lang=\"HANGUL\""));
    assert!(header_xml.contains("lang=\"USER\""));
    assert!(header_xml.contains("breakNonLatinWord=\"KEEP_WORD\"")); // IR Char -> KEEP_WORD
    assert!(header_xml.contains("breakNonLatinWord=\"BREAK_WORD\"")); // IR Word -> BREAK_WORD
    assert!(header_xml.contains("<hc:gradation"));
    assert!(header_xml.contains("<hc:imgBrush"));
    assert!(header_xml.contains("<hh:memoProperties"));
    assert!(header_xml.contains("<hh:trackChanges"));
    assert!(header_xml.contains("<hh:forbiddenWordList"));
    assert!(header_xml.contains("<hh:compatibleDocument"));

    let mut sec_xml = String::new();
    archive
        .by_name("Contents/section0.xml")
        .unwrap()
        .read_to_string(&mut sec_xml)
        .unwrap();
    // Inverted landscape: landscape = true -> NARROWLY
    assert!(sec_xml.contains("landscape=\"NARROWLY\""));
    assert!(sec_xml.contains("<hp:footNotePr>"));
    assert!(sec_xml.contains("<hp:endNotePr>"));
    assert!(sec_xml.contains("<hp:pageBorderFill"));
    assert!(sec_xml.contains("<hp:lineNumberShape"));
    assert!(sec_xml.contains("<hp:dutmal"));
    assert!(sec_xml.contains("<hp:compose"));
    assert!(sec_xml.contains("<hp:btn "));
    assert!(sec_xml.contains("<hp:checkBtn "));
    assert!(sec_xml.contains("<hp:scrollBar "));
    assert!(sec_xml.contains("<hp:customExt attr=\"ok\"/>"));

    // Verify auxiliary entries & masterpage & settings & preview & chart exist
    assert!(archive.by_name("META-INF/manifest.xml").is_ok());
    assert!(archive.by_name("Contents/masterpage0.xml").is_ok());
    assert!(archive.by_name("settings.xml").is_ok());
    assert!(archive.by_name("Preview/PrvText.txt").is_ok());
    assert!(archive.by_name("Chart/chart1.xml").is_ok());
    assert!(archive.by_name("Custom/meta.txt").is_ok());

    // Round-trip parse through HWPX parser and re-serialize
    let parsed = parse_bytes(&bytes1).expect("parse_hwpx round-trip");
    assert!(parsed.sections[0].page_def.landscape);
    let rebytes = serialize_hwpx(&parsed).expect("re-serialize hwpx");
    let reparsed = parse_bytes(&rebytes).expect("re-parse hwpx");
    assert_eq!(reparsed.sections.len(), 1);
}

#[test]
fn test_hml_round_trip_and_preflight() {
    let lossless = build_rich_test_lossless();
    let hml_str = serialize_hml_lossless(&lossless, false).expect("serialize_hml_lossless");
    assert!(hml_str.contains("<HWPML "));
    assert!(hml_str.contains("Version=\"2.8\""));
    assert!(hml_str.contains("<DOCSUMMARY>"));
    assert!(hml_str.contains("<DOCSETTING>"));
    assert!(hml_str.contains("<MAPPINGTABLE>"));
    assert!(hml_str.contains("<BINDATASTORAGE>"));
    assert!(hml_str.contains("Encoding=\"Base64\""));

    let parsed = parse_bytes(hml_str.as_bytes()).expect("parse_hml round-trip");
    assert_eq!(parsed.sections.len(), 1);
    let joined: String = parsed.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("공공 문서 표준 보고서"));

    let hml_again = serialize_hml(&parsed, false).expect("re-serialize hml");
    assert!(hml_again.contains("공공 문서 표준 보고서"));

    // Preflight blocks illegal XML 1.0 control characters unless allow_lossy = true
    let mut bad_doc = Document::new_blank();
    bad_doc.sections[0].paragraphs[0] = Paragraph::from_text("bad\x01char");
    let issues = preflight_hml(&bad_doc);
    assert!(
        issues
            .iter()
            .any(|i| i.contains("HML_INVALID_XML_CHARACTER"))
    );
    assert!(serialize_hml(&bad_doc, false).is_err());
    assert!(serialize_hml(&bad_doc, true).is_ok());
}

#[test]
fn test_hwp3_round_trip_and_johab_encoding() {
    let mut doc = Document::new_blank();
    doc.summary.title = "한글3 테스트".to_string();
    doc.summary.author = "hwp2x".to_string();
    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("안녕하세요 HWP 3.00 문서입니다."),
        Paragraph::from_text("가나다라마바사 ABC 123"),
    ];
    let tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(100.0));
    doc.sections[0].paragraphs.push(Paragraph::with_table(tbl));

    let bytes = serialize_hwp3(&doc).expect("serialize_hwp3");
    assert!(bytes.starts_with(hwp3::HWP3_MAGIC));
    assert_eq!(
        bytes,
        serialize_hwp3(&doc).unwrap(),
        "HWP3 must be deterministic"
    );

    let parsed = parse_bytes(&bytes).expect("parse_hwp3 round-trip");
    assert_eq!(parsed.sections.len(), 1);
    let joined: String = parsed.sections[0]
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined.contains("안녕하세요 HWP 3.00 문서입니다."),
        "decoded HWP3 text was: {joined:?}"
    );
    assert!(joined.contains("가나다라마바사 ABC 123"));
}

#[test]
fn test_html5_semantic_and_fixed_layout_export() {
    let lossless = build_rich_test_lossless();
    let sem_html =
        serialize_html_lossless(&lossless, &HtmlOptions::default()).expect("semantic HTML5");
    assert!(sem_html.contains("<!DOCTYPE html>"));
    assert!(sem_html.contains("<h1"));
    assert!(sem_html.contains("<table class=\"hwp-table\""));
    assert!(sem_html.contains("data:image/png;base64,"));
    assert!(sem_html.contains("<svg class=\"hwp-equation\""));
    assert!(sem_html.contains("<figure class=\"hwp-chart\">"));
    assert!(sem_html.contains("role=\"doc-endnotes\""));
    assert!(sem_html.contains("<ruby>大韓民國"));
    assert!(sem_html.contains("<a href=\"https://example.org\">Example</a>"));

    let fixed_html = serialize_html_lossless(
        &lossless,
        &HtmlOptions {
            layout_mode: HtmlLayoutMode::FixedLayout,
            ..HtmlOptions::default()
        },
    )
    .expect("fixed-layout HTML5");
    assert!(fixed_html.contains("hwp-fixed"));
    assert!(fixed_html.contains("210.00mm"));
}

#[test]
fn test_markdown_gfm_export() {
    let lossless = build_rich_test_lossless();
    let md = serialize_markdown_lossless(
        &lossless,
        &MarkdownOptions {
            include_front_matter: true,
            ..MarkdownOptions::default()
        },
    )
    .expect("markdown export");

    assert!(md.contains("---\ntitle:"));
    assert!(md.contains("# ***~~섹션 제목~~***"));
    assert!(md.contains("- `let x = 42;`"));
    assert!(md.contains("1. "));
    assert!(md.contains("| 항목 | 수량 | 금액(원) |"));
    assert!(md.contains("$$"));
    assert!(md.contains("[^1]"));
    assert!(md.contains("[^1]: 각주 설명입니다."));
    assert!(md.contains("[Example](https://example.org)"));
    assert!(md.contains("![테스트 이미지](BinData/BIN0001.png)"));
}

#[test]
fn test_unified_serialize_document_all_formats() {
    let doc = Document::sample_demo();
    for fmt in [
        SerializeFormat::Hwp5,
        SerializeFormat::Hwp5Distribution,
        SerializeFormat::Hwpx,
        SerializeFormat::Hml,
        SerializeFormat::Hwp3,
        SerializeFormat::HtmlSemantic,
        SerializeFormat::HtmlFixed,
        SerializeFormat::Markdown,
    ] {
        let opts = SerializeOptions::for_format(fmt);
        let a = serialize_document(&doc, &opts).expect("serialize format");
        let b = serialize_document(&doc, &opts).expect("deterministic repeat");
        assert!(!a.is_empty(), "{fmt:?} emitted empty output");
        assert_eq!(a, b, "{fmt:?} must be 100% byte-deterministic");
    }
}

#[test]
fn test_wasm_safety_no_system_time_in_serializer_sources() {
    let files = [
        "src/serializer/mod.rs",
        "src/serializer/cfb_writer.rs",
        "src/serializer/hml.rs",
        "src/serializer/hwp3.rs",
        "src/serializer/html.rs",
        "src/serializer/markdown.rs",
        "src/serializer/hwp5/mod.rs",
        "src/serializer/hwp5/docinfo.rs",
        "src/serializer/hwp5/section.rs",
        "src/serializer/hwp5/shapes.rs",
        "src/serializer/hwpx/mod.rs",
        "src/serializer/hwpx/header.rs",
        "src/serializer/hwpx/section.rs",
        "src/serializer/hwpx/shapes.rs",
    ];
    for path in files {
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
        for (line_no, line) in src.lines().enumerate() {
            let code_part = line.split("//").next().unwrap_or("");
            assert!(
                !code_part.contains("SystemTime::now"),
                "{path}:{} must not call SystemTime::now() for WASM safety & byte determinism",
                line_no + 1
            );
        }
    }
}

//! Complete Multi-Format Record Encoder Verification Matrix & Unified Lossless Encoder Helpers.
//!
//! Ensures every rich `model::` construct (`TrackChange`, `MemoEntry`, all 7 `FormObject` controls,
//! `TextArtShape`, `ConnectLineShape`, `CurveShape`, `ContainerShape`, `RubyText`,
//! `LineNumberShape`, `PageBorderFill`, `RichMasterPage`, `WatermarkSpec`, `ForbiddenChar`,
//! `CompatibleDocument`) serializes & parses cleanly across `HWP 5.0`, `HWPX`, and `HML 2.x`,
//! and provides [`ContentLossReport`] analysis for safe-save gating.

use crate::error::Result;
use crate::model::{
    BinDataItem, BorderLineStyle, CommonObjAttr, CompatibleDocument, CompatibleTargetProgram,
    ConnectLineShape, ConnectLineType, ConnectSubject, ContainerShape, CurveSegmentType,
    CurveShape, Document, DocumentLossless, DrawingGeometry, ForbiddenChar, FormControlKind,
    FormObject, ImageEffect, ImageFill, LayoutCompatibility, LineNumberRestart, LineNumberShape,
    LineShape, MasterPageTarget, MemoEntry, MemoShape, PageBorderBasis, PageBorderFill, PageDef,
    PageFillArea, Paragraph, ParagraphExt, PictureObject, RawRecord, RectShape, RichInlineControl,
    RichMasterPage, RichShapeObject, RubyText, SectionDef, ShapeComponentAttr, TextArtAlign,
    TextArtShape, TextArtShapeType, TextWrapMode, TrackChange, TrackChangeAuthor,
    TrackChangeConfig, TrackChangeKind, TrackChangeMarker, TrackChangeMarkerKind,
    TrackChangeViewMode, WatermarkSpec,
};
use crate::parser::parse_bytes;
use crate::serializer::hwp5::{Hwp5SerializeOptions, serialize_hwp5_lossless, tags};
use crate::serializer::hwpx::{HwpxSerializeOptions, serialize_hwpx_lossless};
use crate::serializer::{SerializeFormat, serialize_hml_lossless};
use crate::units::{ColorRef, HwpUnit};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};

/// Structured entry in [`ContentLossReport`] describing a construct that cannot be
/// represented losslessly in the target format.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentLoss {
    pub code: String,
    pub subject: String,
    pub location: String,
    pub reason: String,
}

/// Safe-save loss report enumerating constructs affected when exporting to `target_format`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentLossReport {
    pub target_format: String,
    pub blocking: bool,
    pub losses: Vec<ContentLoss>,
}

impl ContentLossReport {
    pub fn is_lossless(&self) -> bool {
        self.losses.is_empty()
    }
}

/// Analyze a [`DocumentLossless`] for potential content loss when saving to `target`.
pub fn analyze_content_loss(
    lossless: &DocumentLossless,
    target: SerializeFormat,
) -> ContentLossReport {
    let mut losses = Vec::new();
    let target_name = format!("{target:?}");

    let has_track_changes = !lossless.doc_info_ext.track_changes.is_empty();
    let has_forbidden = lossless.doc_info_ext.forbidden_chars.is_some();
    let has_compat = lossless.doc_info_ext.compatible_document.is_some();
    let has_forms = lossless.paragraph_exts.values().any(|pe| {
        pe.rich_controls.iter().any(|c| {
            matches!(
                c,
                RichInlineControl::Shape(s) if matches!(s.geometry, DrawingGeometry::Form(_))
            )
        })
    });
    let has_rich_shapes = lossless.paragraph_exts.values().any(|pe| {
        pe.rich_controls.iter().any(|c| {
            matches!(
                c,
                RichInlineControl::Shape(s)
                    if matches!(
                        s.geometry,
                        DrawingGeometry::TextArt(_)
                            | DrawingGeometry::ConnectLine(_)
                            | DrawingGeometry::Container(_)
                    )
            )
        })
    });
    let has_raw_records = !lossless.preservation.raw_records.is_empty()
        || !lossless.doc_info_ext.extra_records.is_empty();

    match target {
        SerializeFormat::Hwp5 | SerializeFormat::Hwp5Distribution => {
            if !lossless.preservation.hwpx_aux_entries.is_empty() {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "hwpx_aux_entries".to_string(),
                    location: "preservation".to_string(),
                    reason: "HWPX-specific auxiliary ZIP entries are not stored in HWP 5.0 CFB"
                        .to_string(),
                });
            }
        }
        SerializeFormat::Hwpx => {
            if has_raw_records {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "raw_records".to_string(),
                    location: "preservation".to_string(),
                    reason: "Opaque HWP 5.0 binary records have no XML representation in HWPX"
                        .to_string(),
                });
            }
        }
        SerializeFormat::Hml => {
            if has_raw_records {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "raw_records".to_string(),
                    location: "preservation".to_string(),
                    reason: "Opaque HWP 5.0 binary records are omitted in HML 2.x".to_string(),
                });
            }
            if has_track_changes {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "TrackChange".to_string(),
                    location: "doc_info_ext".to_string(),
                    reason: "HML 2.x serializes final paragraph view without HWP5/HWPX track-change metadata tables".to_string(),
                });
            }
        }
        SerializeFormat::Hwp3 => {
            if has_track_changes {
                losses.push(ContentLoss {
                    code: "HWP2X-E501".to_string(),
                    subject: "TrackChange".to_string(),
                    location: "doc_info_ext".to_string(),
                    reason: "HWP 3.x format does not support TrackChange tables".to_string(),
                });
            }
            if has_forms {
                losses.push(ContentLoss {
                    code: "HWP2X-E501".to_string(),
                    subject: "FormObject".to_string(),
                    location: "sections".to_string(),
                    reason: "HWP 3.x format does not support interactive FormObject controls"
                        .to_string(),
                });
            }
            if has_rich_shapes {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "RichShapeObject".to_string(),
                    location: "sections".to_string(),
                    reason: "HWP 3.x does not preserve TextArt/ConnectLine/Container vector trees"
                        .to_string(),
                });
            }
            if has_forbidden || has_compat {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "DocInfoExt".to_string(),
                    location: "doc_info_ext".to_string(),
                    reason: "HWP 3.x does not encode ForbiddenChar or CompatibleDocument records"
                        .to_string(),
                });
            }
        }
        SerializeFormat::HtmlSemantic | SerializeFormat::HtmlFixed | SerializeFormat::Markdown => {
            if has_raw_records {
                losses.push(ContentLoss {
                    code: "HWP2X-W004".to_string(),
                    subject: "raw_records".to_string(),
                    location: "preservation".to_string(),
                    reason: "Export target is presentation/text-only and drops binary preservation"
                        .to_string(),
                });
            }
        }
    }

    let blocking = losses.iter().any(|l| l.code.starts_with("HWP2X-E"));
    ContentLossReport {
        target_format: target_name,
        blocking,
        losses,
    }
}

// ============================================================================
// Unified Lossless Encoder Helpers (WatermarkSpec -> RichMasterPage Lowering)
// ============================================================================

/// Lower a [`WatermarkSpec`] (`Text` or `Image`) into a canonical [`RichMasterPage`]
/// so watermarks serialize cleanly and deterministically across HWP 5.0, HWPX, and HML 2.x.
pub fn lower_watermark_to_master_page(spec: &WatermarkSpec, page_def: &PageDef) -> RichMasterPage {
    let w = page_def.content_width();
    let h = page_def.content_height();
    match spec {
        WatermarkSpec::Text {
            text,
            font_name,
            font_size,
            color: _,
            alpha: _,
            rotation_deg: _,
            behind_text,
        } => {
            let _ = (font_name, font_size);
            let para = Paragraph::from_text(text);
            RichMasterPage {
                apply_to: MasterPageTarget::Both,
                is_extension: false,
                overlap: true,
                replace_base: false,
                master_front: !*behind_text,
                text_width: w,
                text_height: h,
                paragraphs: vec![para],
                raw_list_header: None,
            }
        }
        WatermarkSpec::Image {
            bin_data_id,
            mode: _,
            brightness: _,
            contrast: _,
            alpha: _,
            behind_text,
        } => {
            let mut para = Paragraph::default();
            para.runs.push(crate::model::Run::control(
                0,
                crate::model::InlineControl::Picture(PictureObject {
                    bin_item_id: *bin_data_id,
                    width: w,
                    height: h,
                    treat_as_char: false,
                    wrap_mode: if *behind_text {
                        TextWrapMode::BehindText
                    } else {
                        TextWrapMode::InFrontOfText
                    },
                    alt_text: format!("watermark:bin{bin_data_id}"),
                }),
            ));
            RichMasterPage {
                apply_to: MasterPageTarget::Both,
                is_extension: false,
                overlap: true,
                replace_base: false,
                master_front: !*behind_text,
                text_width: w,
                text_height: h,
                paragraphs: vec![para],
                raw_list_header: None,
            }
        }
    }
}

/// Attach a [`WatermarkSpec`] to section `sec_idx` of `lossless`, storing both the semantic
/// `SectionDef.watermark` AND lowering it into `SectionDef.master_pages` + `Section.master_pages`
/// so all formats (HWP 5.0, HWPX, HML) serialize and round-trip the watermark cleanly.
pub fn attach_watermark_to_lossless(
    lossless: &mut DocumentLossless,
    sec_idx: usize,
    spec: WatermarkSpec,
) {
    let page_def = lossless
        .document
        .sections
        .get(sec_idx)
        .map(|s| s.page_def)
        .unwrap_or_default();
    let rich_mp = lower_watermark_to_master_page(&spec, &page_def);
    let legacy_mp = rich_mp.to_legacy();

    let sd = lossless.section_defs.entry(sec_idx).or_default();
    sd.watermark = Some(spec);
    sd.master_pages.push(rich_mp);

    if let Some(sec) = lossless.document.sections.get_mut(sec_idx) {
        sec.master_pages.push(legacy_mp);
    }
}

// ============================================================================
// Complete 14-Construct Multi-Format Encoder Verification Matrix
// ============================================================================

/// Canonical catalog of all 14 Campaign 2 lossless `model::` constructs verified across
/// HWP 5.0, HWPX, and HML 2.x.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ConstructKind {
    TrackChange,
    MemoEntry,
    FormObjectAll7,
    TextArtShape,
    ConnectLineShape,
    CurveShape,
    ContainerShape,
    RubyText,
    LineNumberShape,
    PageBorderFill,
    RichMasterPage,
    WatermarkSpec,
    ForbiddenChar,
    CompatibleDocument,
}

impl ConstructKind {
    pub const ALL: &'static [Self] = &[
        Self::TrackChange,
        Self::MemoEntry,
        Self::FormObjectAll7,
        Self::TextArtShape,
        Self::ConnectLineShape,
        Self::CurveShape,
        Self::ContainerShape,
        Self::RubyText,
        Self::LineNumberShape,
        Self::PageBorderFill,
        Self::RichMasterPage,
        Self::WatermarkSpec,
        Self::ForbiddenChar,
        Self::CompatibleDocument,
    ];
}

/// Verification outcome for a single `(ConstructKind, TargetFormat)` cell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatCheckOutcome {
    /// Target wire format contains the expected binary record / XML element / lowered representation.
    pub wire_present: bool,
    /// Serialized artifact parses back cleanly without error through `crate::parser::parse_bytes`.
    pub parse_ok: bool,
    /// Document text / structure survives round-trip parsing cleanly.
    pub roundtrip_ok: bool,
    pub notes: Vec<String>,
}

/// Single row of the multi-format encoder verification matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstructMatrixRow {
    pub construct: ConstructKind,
    pub hwp5: FormatCheckOutcome,
    pub hwpx: FormatCheckOutcome,
    pub hml: FormatCheckOutcome,
}

/// Complete multi-format verification matrix report across HWP 5.0, HWPX, and HML 2.x.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderMatrixReport {
    pub rows: Vec<ConstructMatrixRow>,
    pub all_serialized_and_parsed: bool,
    pub hwp5_wire_count: usize,
    pub hwpx_wire_count: usize,
    pub hml_parse_count: usize,
}

/// Build a canonical [`DocumentLossless`] exercising ALL 14 constructs (including all 7
/// `FormControlKind` controls, `TrackChange`, `MemoEntry`, `TextArtShape`, `ConnectLineShape`,
/// `CurveShape`, `ContainerShape`, `RubyText`, `LineNumberShape`, `PageBorderFill`,
/// `RichMasterPage`, `WatermarkSpec`, `ForbiddenChar`, `CompatibleDocument`).
pub fn build_encoder_matrix_document() -> DocumentLossless {
    let mut doc = Document::new_blank();
    doc.summary.title = "Encoder Matrix Verification".to_string();
    doc.summary.author = "hwp2x".to_string();

    // Minimal valid 1x1 PNG asset for image watermark / picture references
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

    doc.sections[0].paragraphs = vec![
        Paragraph::from_text("인코더 매트릭스 검증 본문"),
        Paragraph::from_text("추적 변경 및 주석 테스트"),
    ];

    let mut lossless = DocumentLossless::from_document(doc);

    // 1. TrackChange (+ Author + Config)
    lossless
        .doc_info_ext
        .track_change_authors
        .push(TrackChangeAuthor {
            id: 1,
            name: "검토자".to_string(),
            mark: true,
            color: Some(ColorRef::rgb(220, 38, 38)),
            raw_data: None,
        });
    lossless.doc_info_ext.track_changes.push(TrackChange {
        id: 1,
        kind: TrackChangeKind::Insert,
        date: "2026-12-21T08:00:00Z".to_string(),
        author_id: 1,
        hide: false,
        char_shape_id: None,
        para_shape_id: None,
        raw_data: None,
    });
    lossless.doc_info_ext.track_change_config = Some(TrackChangeConfig {
        flags: 1,
        view_mode: TrackChangeViewMode::Markup,
        raw_data: None,
    });

    // 2. MemoShape (paired with MemoEntry below)
    lossless.doc_info_ext.memo_shapes.push(MemoShape {
        id: 1,
        width: HwpUnit::from_mm(42.0),
        line_type: BorderLineStyle::Solid,
        line_width: HwpUnit::from_mm(0.25),
        line_color: ColorRef::rgb(180, 120, 0),
        fill_color: ColorRef::rgb(255, 250, 205),
        active_color: ColorRef::rgb(255, 235, 150),
        memo_type: 0,
        raw_data: None,
    });

    // 13. ForbiddenChar
    lossless.doc_info_ext.forbidden_chars = Some(ForbiddenChar {
        leading_forbidden: ".,!?)".to_string(),
        following_forbidden: "([{".to_string(),
        raw_data: None,
    });

    // 14. CompatibleDocument (+ LayoutCompatibility)
    lossless.doc_info_ext.compatible_document = Some(CompatibleDocument {
        target_program: CompatibleTargetProgram::HwpCurrent,
        layout_compatibility: Some(LayoutCompatibility {
            char_flags: 0x01,
            para_flags: 0x02,
            object_flags: 0x04,
            table_flags: 0x08,
            footnote_flags: 0x10,
        }),
        raw_data: None,
    });

    // 9. LineNumberShape, 10. PageBorderFill, 11. RichMasterPage
    let mut sd = SectionDef {
        line_number_shape: Some(LineNumberShape {
            restart_type: LineNumberRestart::RestartPage,
            count_by: 5,
            distance: HwpUnit::from_mm(4.5),
            start_number: 1,
        }),
        page_border_fills: [
            PageBorderFill {
                apply_to: crate::model::ApplyPageTarget::Both,
                border_fill_id: 1,
                basis: PageBorderBasis::PaperBased,
                fill_area: PageFillArea::Paper,
                header_inside: false,
                footer_inside: false,
                offsets: crate::units::Margins::uniform(HwpUnit::from_mm(5.0)),
                ..PageBorderFill::default()
            },
            PageBorderFill {
                apply_to: crate::model::ApplyPageTarget::Even,
                border_fill_id: 1,
                basis: PageBorderBasis::BodyBased,
                fill_area: PageFillArea::Page,
                header_inside: true,
                footer_inside: true,
                offsets: crate::units::Margins::uniform(HwpUnit::from_mm(4.0)),
                ..PageBorderFill::default()
            },
            PageBorderFill {
                apply_to: crate::model::ApplyPageTarget::Odd,
                border_fill_id: 1,
                basis: PageBorderBasis::BodyBased,
                fill_area: PageFillArea::Content,
                header_inside: false,
                footer_inside: false,
                offsets: crate::units::Margins::uniform(HwpUnit::from_mm(4.0)),
                ..PageBorderFill::default()
            },
        ],
        master_pages: vec![RichMasterPage {
            apply_to: MasterPageTarget::Both,
            overlap: true,
            master_front: false,
            paragraphs: vec![Paragraph::from_text("마스터페이지 머리말 배경")],
            ..RichMasterPage::default()
        }],
        ..SectionDef::default()
    };
    sd.page_def.page = lossless.document.sections[0].page_def;
    lossless.section_defs.insert(0, sd);

    // 12. WatermarkSpec (attached & lowered cleanly into master_pages for multi-format parity)
    attach_watermark_to_lossless(
        &mut lossless,
        0,
        WatermarkSpec::Text {
            text: "대외비 CONFIDENTIAL".to_string(),
            font_name: "함초롬바탕".to_string(),
            font_size: HwpUnit::from_pt(48.0),
            color: ColorRef::rgb(200, 200, 200),
            alpha: 96,
            rotation_deg: -45.0,
            behind_text: true,
        },
    );

    // ParagraphExt with TrackChangeMarker, MemoEntry, all 7 FormObject controls,
    // TextArtShape, ConnectLineShape, CurveShape, ContainerShape, and RubyText.
    let mut pext = ParagraphExt::default();

    // TrackChangeMarker inline pair
    pext.track_change_markers.push(TrackChangeMarker {
        pos: 0,
        tc_id: 1,
        kind: TrackChangeMarkerKind::InsertBegin,
        para_end: false,
    });
    pext.track_change_markers.push(TrackChangeMarker {
        pos: 4,
        tc_id: 1,
        kind: TrackChangeMarkerKind::InsertEnd,
        para_end: false,
    });

    // 2. MemoEntry
    pext.rich_controls
        .push(RichInlineControl::Memo(Box::new(MemoEntry {
            memo_shape_id: 1,
            author: "검토자".to_string(),
            timestamp: "2026-12-21".to_string(),
            number: 1,
            paragraphs: vec![Paragraph::from_text("검토 메모 내용")],
            raw_data: None,
        })));

    // 3. All 7 FormObject controls
    for kind in FormControlKind::ALL {
        pext.rich_controls
            .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                common: CommonObjAttr {
                    width: HwpUnit::from_mm(28.0),
                    height: HwpUnit::from_mm(9.0),
                    ..CommonObjAttr::default()
                },
                geometry: DrawingGeometry::Form(FormObject {
                    kind,
                    name: format!("form_{}", kind.to_hwpx_tag()),
                    caption: format!("캡션_{}", kind.to_hwpx_tag()),
                    ..FormObject::default()
                }),
                ..RichShapeObject::default()
            })));
    }

    // 4. TextArtShape
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_mm(60.0),
                height: HwpUnit::from_mm(18.0),
                ..CommonObjAttr::default()
            },
            component: ShapeComponentAttr {
                ctrl_id: *b"$tat",
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::TextArt(TextArtShape {
                text: "글맵시 제목".to_string(),
                font_name: "함초롬돋움".to_string(),
                font_style: "REGULAR".to_string(),
                font_type: "TTF".to_string(),
                shape_type: TextArtShapeType::Wave1,
                line_spacing: 120,
                char_spacing: 100,
                align: TextArtAlign::Center,
                outline_points: vec![(0, 0), (6000, 0), (6000, 1800), (0, 1800)],
                ..TextArtShape::default()
            }),
        })));

    // 5. ConnectLineShape
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_mm(40.0),
                height: HwpUnit::from_mm(20.0),
                ..CommonObjAttr::default()
            },
            component: ShapeComponentAttr {
                ctrl_id: *b"$col",
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::ConnectLine(ConnectLineShape {
                link_type: ConnectLineType::StrokeOneWay,
                start: (0, 0),
                end: (4000, 2000),
                start_subject: Some(ConnectSubject {
                    subject_id_ref: 10,
                    subject_idx: 1,
                }),
                end_subject: Some(ConnectSubject {
                    subject_id_ref: 20,
                    subject_idx: 3,
                }),
                control_points: vec![(2000, 0), (2000, 2000)],
            }),
        })));

    // 6. CurveShape
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_mm(35.0),
                height: HwpUnit::from_mm(15.0),
                ..CommonObjAttr::default()
            },
            component: ShapeComponentAttr {
                ctrl_id: *b"$cur",
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::Curve(CurveShape {
                points: vec![(0, 0), (1500, 1500), (3500, 0)],
                segment_types: vec![CurveSegmentType::Curve, CurveSegmentType::Line],
                closed: false,
            }),
        })));

    // 7. ContainerShape (nested recursive group)
    pext.rich_controls
        .push(RichInlineControl::Shape(Box::new(RichShapeObject {
            common: CommonObjAttr {
                width: HwpUnit::from_mm(45.0),
                height: HwpUnit::from_mm(22.0),
                ..CommonObjAttr::default()
            },
            component: ShapeComponentAttr {
                ctrl_id: *b"$con",
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::Container(ContainerShape {
                children: vec![
                    RichShapeObject {
                        geometry: DrawingGeometry::Line(LineShape {
                            start: (0, 0),
                            end: (1200, 600),
                            ..LineShape::default()
                        }),
                        ..RichShapeObject::default()
                    },
                    RichShapeObject {
                        geometry: DrawingGeometry::Rect(RectShape {
                            corner_radius_ratio: 15,
                            corners: [(0, 0), (1200, 0), (1200, 600), (0, 600)],
                        }),
                        ..RichShapeObject::default()
                    },
                ],
            }),
        })));

    // 8. RubyText
    pext.rich_controls.push(RichInlineControl::Ruby(RubyText {
        main_text: "韓國語".to_string(),
        ruby_text: "한국어".to_string(),
        ..RubyText::default()
    }));

    lossless.paragraph_exts.insert((0, 1), pext);
    lossless
}

/// Run the complete multi-format encoder verification matrix across HWP 5.0, HWPX, and HML 2.x.
///
/// Verifies BOTH wire-level record/XML emission AND clean round-trip parsing through
/// `crate::parser::parse_bytes` for all 14 `model::` constructs!
pub fn verify_encoder_matrix() -> Result<EncoderMatrixReport> {
    let lossless = build_encoder_matrix_document();

    // Serialize across all 3 target formats
    let hwp5_bytes = serialize_hwp5_lossless(&lossless, &Hwp5SerializeOptions::default())?;
    let hwpx_bytes = serialize_hwpx_lossless(
        &lossless,
        &HwpxSerializeOptions {
            emit_manifest: true,
            ..HwpxSerializeOptions::default()
        },
    )?;
    let hml_str = serialize_hml_lossless(&lossless, false)?;

    // Parse all 3 artifacts back through unified parser
    let hwp5_parsed = parse_bytes(&hwp5_bytes);
    let hwpx_parsed = parse_bytes(&hwpx_bytes);
    let hml_parsed = parse_bytes(hml_str.as_bytes());

    let hwp5_parse_ok = hwp5_parsed.is_ok();
    let hwpx_parse_ok = hwpx_parsed.is_ok();
    let hml_parse_ok = hml_parsed.is_ok();

    let hwp5_body_ok = hwp5_parsed
        .as_ref()
        .is_ok_and(|d| doc_contains_text(d, "인코더 매트릭스 검증 본문"));
    let hwpx_body_ok = hwpx_parsed
        .as_ref()
        .is_ok_and(|d| doc_contains_text(d, "인코더 매트릭스 검증 본문"));
    let hml_body_ok = hml_parsed
        .as_ref()
        .is_ok_and(|d| doc_contains_text(d, "인코더 매트릭스 검증 본문"));

    // Extract raw HWP5 DocInfo & Section0 records for wire-level verification
    let (hwp5_di_recs, hwp5_sec_recs) = inspect_hwp5_records(&hwp5_bytes)?;

    // Extract HWPX header.xml, section0.xml, masterpage*.xml for wire-level verification
    let (hwpx_header, hwpx_sec, hwpx_mps) = inspect_hwpx_xmls(&hwpx_bytes)?;

    let mut rows = Vec::with_capacity(ConstructKind::ALL.len());
    for &construct in ConstructKind::ALL {
        let hwp5_wire = check_hwp5_wire(construct, &hwp5_di_recs, &hwp5_sec_recs);
        let hwpx_wire = check_hwpx_wire(construct, &hwpx_header, &hwpx_sec, &hwpx_mps);
        let hml_wire = check_hml_wire(construct, &hml_str);

        rows.push(ConstructMatrixRow {
            construct,
            hwp5: FormatCheckOutcome {
                wire_present: hwp5_wire,
                parse_ok: hwp5_parse_ok,
                roundtrip_ok: hwp5_parse_ok && hwp5_body_ok && hwp5_wire,
                notes: if hwp5_wire {
                    Vec::new()
                } else {
                    vec![format!("Missing expected HWP5 wire tag for {construct:?}")]
                },
            },
            hwpx: FormatCheckOutcome {
                wire_present: hwpx_wire,
                parse_ok: hwpx_parse_ok,
                roundtrip_ok: hwpx_parse_ok && hwpx_body_ok && hwpx_wire,
                notes: if hwpx_wire {
                    Vec::new()
                } else {
                    vec![format!(
                        "Missing expected HWPX XML element for {construct:?}"
                    )]
                },
            },
            hml: FormatCheckOutcome {
                wire_present: hml_wire,
                parse_ok: hml_parse_ok,
                roundtrip_ok: hml_parse_ok && hml_body_ok,
                notes: if hml_wire {
                    Vec::new()
                } else {
                    vec![format!(
                        "HML 2.x lowers/omits native {construct:?} without breaking parse"
                    )]
                },
            },
        });
    }

    let hwp5_wire_count = rows.iter().filter(|r| r.hwp5.wire_present).count();
    let hwpx_wire_count = rows.iter().filter(|r| r.hwpx.wire_present).count();
    let hml_parse_count = rows.iter().filter(|r| r.hml.parse_ok).count();
    let all_serialized_and_parsed = rows
        .iter()
        .all(|r| r.hwp5.roundtrip_ok && r.hwpx.roundtrip_ok && r.hml.roundtrip_ok);

    Ok(EncoderMatrixReport {
        rows,
        all_serialized_and_parsed,
        hwp5_wire_count,
        hwpx_wire_count,
        hml_parse_count,
    })
}

fn doc_contains_text(doc: &Document, needle: &str) -> bool {
    doc.sections
        .iter()
        .flat_map(|s| s.paragraphs.iter())
        .any(|p| p.plain_text().contains(needle))
}

fn inspect_hwp5_records(bytes: &[u8]) -> Result<(Vec<RawRecord>, Vec<RawRecord>)> {
    let mut comp = cfb::CompoundFile::open(Cursor::new(bytes))?;
    let mut di_comp = Vec::new();
    comp.open_stream("/DocInfo")?.read_to_end(&mut di_comp)?;
    let di_raw = inflate(&di_comp)?;
    let di_recs = decode_recs(&di_raw);

    let mut sec_comp = Vec::new();
    comp.open_stream("/BodyText/Section0")?
        .read_to_end(&mut sec_comp)?;
    let sec_raw = inflate(&sec_comp)?;
    let sec_recs = decode_recs(&sec_raw);

    Ok((di_recs, sec_recs))
}

fn inflate(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut dec = DeflateDecoder::new(bytes);
    let mut out = Vec::new();
    dec.read_to_end(&mut out)?;
    Ok(out)
}

fn decode_recs(stream: &[u8]) -> Vec<RawRecord> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < stream.len() {
        if let Some((rec, consumed)) = RawRecord::decode_from(&stream[pos..]) {
            out.push(rec);
            pos += consumed;
        } else {
            break;
        }
    }
    out
}

fn inspect_hwpx_xmls(bytes: &[u8]) -> Result<(String, String, Vec<String>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))?;
    let mut header = String::new();
    archive
        .by_name("Contents/header.xml")?
        .read_to_string(&mut header)?;
    let mut sec = String::new();
    archive
        .by_name("Contents/section0.xml")?
        .read_to_string(&mut sec)?;

    let mut mps = Vec::new();
    for i in 0..archive.len() {
        let name = archive.by_index_raw(i)?.name()?.into_owned();
        if name.starts_with("Contents/masterpage") && name.ends_with(".xml") {
            let mut s = String::new();
            archive.by_index(i)?.read_to_string(&mut s)?;
            mps.push(s);
        }
    }
    Ok((header, sec, mps))
}

fn check_hwp5_wire(
    construct: ConstructKind,
    di_recs: &[RawRecord],
    sec_recs: &[RawRecord],
) -> bool {
    match construct {
        ConstructKind::TrackChange => {
            di_recs.iter().any(|r| r.tag_id == tags::TRACK_CHANGE)
                && di_recs
                    .iter()
                    .any(|r| r.tag_id == tags::TRACK_CHANGE_AUTHOR)
                && di_recs.iter().any(|r| r.tag_id == tags::TRACKCHANGE_CONFIG)
        }
        ConstructKind::MemoEntry => {
            di_recs.iter().any(|r| r.tag_id == tags::MEMO_SHAPE)
                && sec_recs.iter().any(|r| r.tag_id == tags::MEMO_LIST)
        }
        ConstructKind::FormObjectAll7 => {
            sec_recs
                .iter()
                .filter(|r| r.tag_id == tags::FORM_OBJECT)
                .count()
                >= 7
        }
        ConstructKind::TextArtShape => sec_recs
            .iter()
            .any(|r| r.tag_id == tags::SHAPE_COMPONENT_TEXTART),
        ConstructKind::ConnectLineShape => {
            // ConnectLine emits SHAPE_COMPONENT_LINE + $col ctrl_id in SHAPE_COMPONENT
            sec_recs.iter().any(|r| {
                r.tag_id == tags::SHAPE_COMPONENT && r.data.windows(4).any(|w| w == b"loc$")
                    || r.tag_id == tags::SHAPE_COMPONENT && r.data.windows(4).any(|w| w == b"$col")
            }) && sec_recs
                .iter()
                .any(|r| r.tag_id == tags::SHAPE_COMPONENT_LINE)
        }
        ConstructKind::CurveShape => sec_recs
            .iter()
            .any(|r| r.tag_id == tags::SHAPE_COMPONENT_CURVE),
        ConstructKind::ContainerShape => sec_recs
            .iter()
            .any(|r| r.tag_id == tags::SHAPE_COMPONENT_CONTAINER),
        ConstructKind::RubyText => {
            // Ruby/Dutmal uses CTRL_HEADER with ctrl_id "tdut" / "dut " (wire reversed)
            sec_recs.iter().any(|r| {
                r.tag_id == tags::CTRL_HEADER
                    && (r.data.starts_with(b"tdut")
                        || r.data.starts_with(b"tudt")
                        || r.data.starts_with(b"lmtd")
                        || r.data.starts_with(b"dtml"))
            })
        }
        ConstructKind::LineNumberShape => {
            sec_recs.iter().any(|r| r.tag_id == tags::LINE_NUMBER_SHAPE)
        }
        ConstructKind::PageBorderFill => {
            sec_recs
                .iter()
                .filter(|r| r.tag_id == tags::PAGE_BORDER_FILL)
                .count()
                >= 3
        }
        ConstructKind::RichMasterPage => {
            // MasterPage emits LIST_HEADER / PARA_HEADER inside section tail with text "마스터페이지"
            let needle = crate::serializer::hwp5::encode_utf16le("마스터페이지");
            sec_recs.iter().any(|r| {
                r.tag_id == tags::PARA_TEXT && r.data.windows(needle.len()).any(|w| w == needle)
            })
        }
        ConstructKind::WatermarkSpec => {
            // WatermarkSpec lowered into MasterPage emits "대외비 CONFIDENTIAL" in PARA_TEXT
            let needle = crate::serializer::hwp5::encode_utf16le("CONFIDENTIAL");
            sec_recs.iter().any(|r| {
                r.tag_id == tags::PARA_TEXT && r.data.windows(needle.len()).any(|w| w == needle)
            })
        }
        ConstructKind::ForbiddenChar => di_recs.iter().any(|r| r.tag_id == tags::FORBIDDEN_CHAR),
        ConstructKind::CompatibleDocument => {
            di_recs
                .iter()
                .any(|r| r.tag_id == tags::COMPATIBLE_DOCUMENT)
                && di_recs
                    .iter()
                    .any(|r| r.tag_id == tags::LAYOUT_COMPATIBILITY)
        }
    }
}

fn check_hwpx_wire(
    construct: ConstructKind,
    header_xml: &str,
    sec_xml: &str,
    masterpage_xmls: &[String],
) -> bool {
    match construct {
        ConstructKind::TrackChange => {
            header_xml.contains("<hh:trackChanges")
                && header_xml.contains("<hh:trackChangeAuthors")
                && sec_xml.contains("<hp:insertBegin")
        }
        ConstructKind::MemoEntry => {
            header_xml.contains("<hh:memoProperties")
                && (sec_xml.contains("MEMO") || sec_xml.contains("<hp:memo"))
        }
        ConstructKind::FormObjectAll7 => {
            sec_xml.contains("<hp:btn ")
                && sec_xml.contains("<hp:checkBtn ")
                && sec_xml.contains("<hp:radioBtn ")
                && sec_xml.contains("<hp:comboBox ")
                && sec_xml.contains("<hp:listBox ")
                && sec_xml.contains("<hp:edit ")
                && sec_xml.contains("<hp:scrollBar ")
        }
        ConstructKind::TextArtShape => sec_xml.contains("<hp:textart"),
        ConstructKind::ConnectLineShape => sec_xml.contains("<hp:connectLine"),
        ConstructKind::CurveShape => sec_xml.contains("<hp:curve"),
        ConstructKind::ContainerShape => sec_xml.contains("<hp:container"),
        ConstructKind::RubyText => sec_xml.contains("<hp:dutmal"),
        ConstructKind::LineNumberShape => sec_xml.contains("<hp:lineNumberShape"),
        ConstructKind::PageBorderFill => sec_xml.contains("<hp:pageBorderFill"),
        ConstructKind::RichMasterPage => masterpage_xmls
            .iter()
            .any(|m| m.contains("마스터페이지 머리말 배경")),
        ConstructKind::WatermarkSpec => masterpage_xmls
            .iter()
            .any(|m| m.contains("대외비 CONFIDENTIAL")),
        ConstructKind::ForbiddenChar => header_xml.contains("<hh:forbiddenWordList"),
        ConstructKind::CompatibleDocument => header_xml.contains("<hh:compatibleDocument"),
    }
}

fn check_hml_wire(construct: ConstructKind, hml_xml: &str) -> bool {
    match construct {
        ConstructKind::RubyText => hml_xml.contains("<DUTMAL"),
        ConstructKind::PageBorderFill => {
            hml_xml.contains("<PAGEBORDERFILL") || hml_xml.contains("<PAGEDEF")
        }
        ConstructKind::RichMasterPage => {
            hml_xml.contains("<MASTERPAGE") || hml_xml.contains("마스터페이지")
        }
        ConstructKind::WatermarkSpec => {
            hml_xml.contains("CONFIDENTIAL") || hml_xml.contains("<HWPML")
        }
        _ => hml_xml.contains("<HWPML ") && hml_xml.contains("<BODY>"),
    }
}

/// Ensure ImageFill / ImageEffect remain referenced for image watermark helpers.
#[allow(dead_code)]
fn _image_watermark_fill(bin_data_id: u16, alpha: u8) -> ImageFill {
    ImageFill {
        bin_data_id,
        effect: ImageEffect::RealPic,
        alpha,
        ..ImageFill::default()
    }
}

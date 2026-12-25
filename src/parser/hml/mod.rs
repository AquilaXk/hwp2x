//! Clean-room deep HML (HWPML 2.x / 2.91) XML parser with preflight validation
//! and full lossless IR (`DocumentLossless`) support.

mod body;
mod common;
mod head;
mod tail;

use crate::error::{Hwp2xError, Result};
use crate::model::{
    DocInfo, DocInfoExt, DocProperties, Document, DocumentFormat, DocumentLossless,
    DocumentSummary, DocumentVersion, FileHeader, RichBorderFill, RichBulletDef, RichNumberingDef,
    RichStyleDef, RichTabDef, ScriptFontTable, Section, SectionDef, SourceFormat, SourceProvenance,
    SummaryInformation, UnknownPreservation,
};
use body::{BodyOutput, parse_body};
use common::{
    DEFAULT_MAX_BINDATA_BYTES, DEFAULT_MAX_XML_BYTES, DEFAULT_MAX_XML_DEPTH, attr_str,
    capture_unknown_element, tag_upper,
};
use head::{HeadOutput, parse_head};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::BTreeMap;
use tail::{TailOutput, parse_tail};

/// Preflight structural validation for HML (HWPML 2.x) XML payloads.
///
/// Strips an optional UTF-8 BOM, enforces bounded input size and nesting depth,
/// rejects illegal XML 1.0 control characters and DTD/DOCTYPE declarations (XXE protection),
/// and verifies that the root element is `<HWPML>` containing `<HEAD>` and `<BODY>`.
pub fn validate_hml_structure(xml: &str) -> Result<()> {
    validate_hml_structure_with_limits(xml, DEFAULT_MAX_XML_BYTES, DEFAULT_MAX_XML_DEPTH)
}

/// Preflight structural validation with explicit byte and XML nesting depth ceilings.
pub fn validate_hml_structure_with_limits(
    xml: &str,
    max_bytes: usize,
    max_depth: usize,
) -> Result<()> {
    let xml = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);
    if xml.len() > max_bytes {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML input exceeds maximum allowed size ({} > {max_bytes} bytes)",
            xml.len()
        )));
    }

    // XML 1.0 Fifth Edition §2.2 legal character check
    for (byte_idx, ch) in xml.char_indices() {
        let cp = ch as u32;
        let is_legal = matches!(
            cp,
            0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
        );
        if !is_legal {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HML_INVALID_XML_CHARACTER: illegal XML 1.0 character U+{cp:04X} at byte offset {byte_idx}"
            )));
        }
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut seen_root = false;
    let mut seen_head = false;
    let mut seen_body = false;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(Hwp2xError::InvalidFormat(
                    "HML DTD/DOCTYPE declarations are forbidden (XXE/DTD bomb protection)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if depth == 0 {
                    if seen_root {
                        return Err(Hwp2xError::InvalidFormat(
                            "HML document must have a single <HWPML> root element".to_string(),
                        ));
                    }
                    if tag != "HWPML" {
                        return Err(Hwp2xError::InvalidFormat(format!(
                            "Invalid HML root element <{tag}>: expected <HWPML>"
                        )));
                    }
                    seen_root = true;
                } else if depth == 1 {
                    match tag.as_str() {
                        "HEAD" => seen_head = true,
                        "BODY" => seen_body = true,
                        _ => {}
                    }
                }
                depth += 1;
                if depth > max_depth {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "HML XML nesting depth exceeds limit ({max_depth})"
                    )));
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if depth == 0 {
                    if tag != "HWPML" {
                        return Err(Hwp2xError::InvalidFormat(format!(
                            "Invalid HML root element <{tag}/>: expected <HWPML>"
                        )));
                    }
                    seen_root = true;
                } else if depth == 1 {
                    match tag.as_str() {
                        "HEAD" => seen_head = true,
                        "BODY" => seen_body = true,
                        _ => {}
                    }
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    if !seen_root {
        return Err(Hwp2xError::InvalidFormat(
            "Missing <HWPML> root element".to_string(),
        ));
    }
    if !seen_head {
        return Err(Hwp2xError::InvalidFormat(
            "HML document is missing required <HEAD> section".to_string(),
        ));
    }
    if !seen_body {
        return Err(Hwp2xError::InvalidFormat(
            "HML document is missing required <BODY> section".to_string(),
        ));
    }
    Ok(())
}

/// Clean-room HML (HWPML 2.x / 2.91) XML parser returning canonical `Document`.
pub fn parse_hml(xml: &str) -> Result<Document> {
    parse_hml_lossless(xml).map(|lossless| lossless.document)
}

/// Clean-room HML (HWPML 2.x / 2.91) XML parser returning complete lossless `DocumentLossless` IR.
pub fn parse_hml_lossless(xml: &str) -> Result<DocumentLossless> {
    parse_hml_lossless_with_limits(
        xml,
        DEFAULT_MAX_XML_BYTES,
        DEFAULT_MAX_XML_DEPTH,
        DEFAULT_MAX_BINDATA_BYTES,
    )
}

/// Parse HML into `DocumentLossless` with caller-configured size, nesting depth, and binary payload ceilings.
pub fn parse_hml_lossless_with_limits(
    xml: &str,
    max_xml_bytes: usize,
    max_depth: usize,
    max_bin_data_bytes: usize,
) -> Result<DocumentLossless> {
    validate_hml_structure_with_limits(xml, max_xml_bytes, max_depth)?;
    let xml = xml.strip_prefix('\u{FEFF}').unwrap_or(xml);

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut version = DocumentVersion {
        major: 2,
        minor: 91,
        build: 0,
        revision: 0,
    };
    let mut summary = DocumentSummary::default();
    let mut summary_info = SummaryInformation::default();
    let mut doc_properties = DocProperties::default();
    let mut doc_info = DocInfo {
        fonts: Vec::new(),
        char_shapes: Vec::new(),
        para_shapes: Vec::new(),
        tab_defs: Vec::new(),
        border_fills: Vec::new(),
        styles: Vec::new(),
        numberings: Vec::new(),
        bullets: Vec::new(),
        bin_data: Vec::new(),
    };
    let mut doc_info_ext = DocInfoExt::default();
    let mut sections: Vec<Section> = Vec::new();
    let mut section_defs: BTreeMap<usize, SectionDef> = BTreeMap::new();
    let mut paragraph_exts: BTreeMap<(usize, usize), crate::model::ParagraphExt> = BTreeMap::new();
    let mut rich_tables: BTreeMap<u32, crate::model::RichTable> = BTreeMap::new();
    let mut preservation = UnknownPreservation::default();

    let mut in_root = false;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if !in_root && tag == "HWPML" {
                    in_root = true;
                    version = parse_hwpml_version(&e);
                } else if in_root {
                    match tag.as_str() {
                        "HEAD" => {
                            let mut head_out = HeadOutput {
                                summary: &mut summary,
                                summary_info: &mut summary_info,
                                doc_properties: &mut doc_properties,
                                doc_info: &mut doc_info,
                                doc_info_ext: &mut doc_info_ext,
                                preservation: &mut preservation,
                                max_depth,
                            };
                            parse_head(&mut reader, &e, false, &mut head_out, 1)?;
                        }
                        "BODY" => {
                            let mut body_out = BodyOutput::new(
                                &mut sections,
                                &mut section_defs,
                                &mut paragraph_exts,
                                &mut rich_tables,
                                &mut preservation,
                                max_depth,
                            );
                            parse_body(&mut reader, false, &mut body_out, 1)?;
                        }
                        "TAIL" => {
                            let mut tail_out = TailOutput {
                                doc_info: &mut doc_info,
                                doc_info_ext: &mut doc_info_ext,
                                preservation: &mut preservation,
                                max_depth,
                                max_bin_data_bytes,
                            };
                            parse_tail(&mut reader, false, &mut tail_out, 1)?;
                        }
                        _ => {
                            let unk =
                                capture_unknown_element(&mut reader, &e, false, 1, max_depth)?;
                            preservation.unknown_xml_elements.push(unk);
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if in_root {
                    match tag.as_str() {
                        "HEAD" => {
                            let mut head_out = HeadOutput {
                                summary: &mut summary,
                                summary_info: &mut summary_info,
                                doc_properties: &mut doc_properties,
                                doc_info: &mut doc_info,
                                doc_info_ext: &mut doc_info_ext,
                                preservation: &mut preservation,
                                max_depth,
                            };
                            parse_head(&mut reader, &e, true, &mut head_out, 1)?;
                        }
                        "BODY" | "TAIL" => {}
                        _ => {
                            let unk = capture_unknown_element(&mut reader, &e, true, 1, max_depth)?;
                            preservation.unknown_xml_elements.push(unk);
                        }
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "HWPML" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    // Ensure non-empty canonical defaults for backward compatibility
    let default_di = DocInfo::default();
    if doc_info.fonts.is_empty() {
        doc_info.fonts = default_di.fonts;
        if doc_info_ext
            .fonts_by_script
            .buckets
            .iter()
            .all(Vec::is_empty)
        {
            doc_info_ext.fonts_by_script = ScriptFontTable::from_flat(&doc_info.fonts);
        }
    }
    if doc_info.char_shapes.is_empty() {
        doc_info.char_shapes = default_di.char_shapes;
    }
    if doc_info.para_shapes.is_empty() {
        doc_info.para_shapes = default_di.para_shapes;
    }
    if doc_info.border_fills.is_empty() {
        doc_info.border_fills = default_di.border_fills;
        doc_info_ext.rich_border_fills = doc_info
            .border_fills
            .iter()
            .map(RichBorderFill::from)
            .collect();
    }
    if doc_info.tab_defs.is_empty() {
        doc_info.tab_defs = default_di.tab_defs;
        doc_info_ext.rich_tab_defs = doc_info.tab_defs.iter().map(RichTabDef::from).collect();
    }
    if doc_info.styles.is_empty() {
        doc_info.styles = default_di.styles;
        doc_info_ext.rich_styles = doc_info.styles.iter().map(RichStyleDef::from).collect();
    }
    if doc_info.numberings.is_empty() {
        doc_info.numberings = default_di.numberings;
        doc_info_ext.rich_numberings = doc_info
            .numberings
            .iter()
            .map(RichNumberingDef::from)
            .collect();
    }
    if doc_info.bullets.is_empty() {
        doc_info.bullets = default_di.bullets;
        doc_info_ext.rich_bullets = doc_info.bullets.iter().map(RichBulletDef::from).collect();
    }
    if sections.is_empty() {
        let mut sec = Section::new(0);
        sec.paragraphs.push(crate::model::Paragraph::default());
        sections.push(sec);
        section_defs.entry(0).or_default();
    }
    if doc_properties.section_count == 0 {
        doc_properties.section_count = sections.len() as u16;
    }

    let layout_compat = doc_info_ext
        .compatible_document
        .as_ref()
        .and_then(|c| c.layout_compatibility);

    let document = Document {
        format: DocumentFormat::Hml,
        version,
        summary,
        doc_info,
        sections,
        unsupported_elements: Vec::new(),
    };

    Ok(DocumentLossless {
        document,
        file_header: FileHeader {
            version,
            ..FileHeader::default()
        },
        doc_properties,
        summary_info,
        preview: None,
        doc_info_ext,
        section_defs,
        paragraph_exts,
        rich_tables,
        provenance: SourceProvenance {
            original_format: SourceFormat::Hml,
            container_lineage: vec![SourceFormat::Hml],
            originating_version: Some(version),
            layout_compatibility: layout_compat,
        },
        preservation,
    })
}

fn parse_hwpml_version(e: &BytesStart<'_>) -> DocumentVersion {
    let mut ver = DocumentVersion {
        major: 2,
        minor: 91,
        build: 0,
        revision: 0,
    };
    if let Some(v) = attr_str(e, "Version") {
        let parts: Vec<&str> = v.trim().split('.').collect();
        if let Some(maj) = parts.first().and_then(|s| s.parse::<u8>().ok()) {
            ver.major = maj;
        }
        if let Some(min) = parts.get(1).and_then(|s| s.parse::<u8>().ok()) {
            ver.minor = min;
        }
        if let Some(bld) = parts.get(2).and_then(|s| s.parse::<u8>().ok()) {
            ver.build = bld;
        }
        if let Some(rev) = parts.get(3).and_then(|s| s.parse::<u8>().ok()) {
            ver.revision = rev;
        }
    }
    ver
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Alignment, ApplyPageTarget, ArrowStyle, AutoNumKind, BinDataBytes, BorderLineKind,
        BorderLineStyle, BreakLatinWord, BreakNonLatinWord, CaptionSide, CenterLineKind,
        CharOverlapBorder, ColumnDirection, ColumnType, CompatibleTargetProgram, ConnectLineType,
        CurveSegmentType, DiagonalShape, DrawingAspect, DrawingGeometry, EndnotePlacement,
        EquationLineMode, FillBrush, FootnoteObject, FootnotePlacement, GradientKind, HatchStyle,
        HeaderFooter, HorzObjAlign, HorzRelTo, ImageEffect, ImageFillMode, InlineControl,
        LineNumberRestart, MasterPageTarget, NoteNumberingRule, NumberFormat, OutlineType,
        PageNumPosition, Paragraph, RichFieldKind, RichInlineControl, RichShapeObject, RubyAlign,
        RubyPosition, Run, ScriptGroup, SeparatorLength, ShadowType, ShapeKind, ShapeShadowType,
        StyleKind, SymMark, TabAlign, TextArtAlign, TextArtShapeType, TextBoxObject, TextWrapMode,
        UnderlineKind, VertObjAlign, VertRelTo, VerticalAlign,
    };
    use crate::serializer::serialize_hml;
    use crate::units::HwpUnit;
    use base64::Engine;
    use flate2::Compression;
    use flate2::write::{DeflateEncoder, ZlibEncoder};
    use std::io::Write;
    use std::path::PathBuf;

    // ── Backward-compatibility tests (existing suite) ───────────────────────

    #[test]
    fn hml_parity_roundtrip_textbox_notes_header_footer_tab_linebreak() {
        let mut doc = Document::new_blank();
        let sec = &mut doc.sections[0];
        sec.headers.push(HeaderFooter {
            is_footer: false,
            target: ApplyPageTarget::Odd,
            paragraphs: vec![Paragraph::from_text("HML 머리말")],
        });
        sec.footers.push(HeaderFooter {
            is_footer: true,
            target: ApplyPageTarget::Even,
            paragraphs: vec![Paragraph::from_text("HML 꼬리말")],
        });

        let mut p = Paragraph::default();
        p.runs.push(Run::text(0, "항목1"));
        p.runs.push(Run::control(0, InlineControl::Tab));
        p.runs.push(Run::text(0, "값1"));
        p.runs.push(Run::control(0, InlineControl::LineBreak));
        p.runs.push(Run::control(
            0,
            InlineControl::Footnote(Box::new(FootnoteObject {
                number: 1,
                is_endnote: false,
                paragraphs: vec![Paragraph::from_text("각주 본문")],
            })),
        ));
        p.runs.push(Run::control(
            0,
            InlineControl::Footnote(Box::new(FootnoteObject {
                number: 2,
                is_endnote: true,
                paragraphs: vec![Paragraph::from_text("미주 본문")],
            })),
        ));
        p.runs.push(Run::control(
            0,
            InlineControl::TextBox(Box::new(TextBoxObject {
                width: HwpUnit::from_mm(55.0),
                height: HwpUnit::from_mm(18.0),
                border_fill_id: 2,
                treat_as_char: false,
                wrap_mode: TextWrapMode::TopAndBottom,
                paragraphs: vec![Paragraph::from_text("HML 글상자 내용")],
            })),
        ));
        sec.paragraphs = vec![p];

        let xml = serialize_hml(&doc, false).expect("serialize hml");
        assert!(xml.contains("<RECTANGLE"));
        assert!(xml.contains("<DRAWTEXT>"));
        assert!(xml.contains("<FOOTNOTE"));
        assert!(xml.contains("<ENDNOTE"));
        assert!(xml.contains("<HEADER"));
        assert!(xml.contains("<FOOTER"));
        assert!(xml.contains("<TAB/>"));
        assert!(xml.contains("<LINEBREAK/>"));

        let parsed = parse_hml(&xml).expect("parse hml");
        let psec = &parsed.sections[0];
        assert_eq!(psec.headers.len(), 1);
        assert_eq!(psec.headers[0].target, ApplyPageTarget::Odd);
        assert_eq!(psec.headers[0].paragraphs[0].plain_text(), "HML 머리말");

        assert_eq!(psec.footers.len(), 1);
        assert_eq!(psec.footers[0].target, ApplyPageTarget::Even);
        assert_eq!(psec.footers[0].paragraphs[0].plain_text(), "HML 꼬리말");

        let runs = &psec.paragraphs[0].runs;
        assert!(
            runs.iter()
                .any(|r| matches!(r.control, Some(InlineControl::Tab)))
        );
        assert!(
            runs.iter()
                .any(|r| matches!(r.control, Some(InlineControl::LineBreak)))
        );

        let notes: Vec<&FootnoteObject> = runs
            .iter()
            .filter_map(|r| match &r.control {
                Some(InlineControl::Footnote(f)) => Some(f.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(notes.len(), 2);
        assert!(!notes[0].is_endnote);
        assert_eq!(notes[0].number, 1);
        assert_eq!(notes[0].paragraphs[0].plain_text(), "각주 본문");
        assert!(notes[1].is_endnote);
        assert_eq!(notes[1].number, 2);
        assert_eq!(notes[1].paragraphs[0].plain_text(), "미주 본문");

        let tb = runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::TextBox(tb)) => Some(tb.as_ref()),
                _ => None,
            })
            .expect("textbox");
        assert_eq!(tb.width, HwpUnit::from_mm(55.0));
        assert_eq!(tb.height, HwpUnit::from_mm(18.0));
        assert_eq!(tb.paragraphs[0].plain_text(), "HML 글상자 내용");
    }

    #[test]
    fn hml_parses_inline_tab_and_linebreak_inside_char_tag() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<HWPML Version="2.91"><HEAD/><BODY><SECTION>
  <P><TEXT><CHAR>Left<TAB/>Right<LINEBREAK/>Next</CHAR></TEXT></P>
</SECTION></BODY></HWPML>"#;
        let doc = parse_hml(xml).expect("parse hml inline");
        assert_eq!(
            doc.sections[0].paragraphs[0].plain_text(),
            "Left\tRight\nNext"
        );
    }

    #[test]
    fn hml_wave4a_fonts_borderfills_charshape_flags_and_table_margins() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<HWPML Version="2.91">
  <HEAD SecCnt="1">
    <MAPPINGTABLE>
      <FACENAMELIST>
        <FONTFACE Count="2" Lang="Hangul">
          <FONT Id="0" Name="함초롬돋움" Type="ttf"/>
          <FONT Id="1" Name="함초롬바탕" Type="ttf"/>
        </FONTFACE>
      </FACENAMELIST>
      <BORDERFILLLIST Count="3">
        <BORDERFILL Id="1">
          <LEFTBORDER Type="None" Width="0.1mm"/>
          <RIGHTBORDER Type="None" Width="0.1mm"/>
          <TOPBORDER Type="None" Width="0.1mm"/>
          <BOTTOMBORDER Type="None" Width="0.1mm"/>
        </BORDERFILL>
        <BORDERFILL Id="2">
          <LEFTBORDER Type="None" Width="0.1mm"/>
          <FILLBRUSH><WINDOWBRUSH Alpha="0" FaceColor="4294967295"/></FILLBRUSH>
        </BORDERFILL>
        <BORDERFILL Id="3">
          <LEFTBORDER Type="Solid" Width="0.12mm"/>
          <RIGHTBORDER Type="Solid" Width="0.12mm"/>
          <TOPBORDER Type="Solid" Width="0.12mm"/>
          <BOTTOMBORDER Type="Solid" Width="0.12mm"/>
        </BORDERFILL>
      </BORDERFILLLIST>
      <CHARSHAPELIST Count="1">
        <CHARSHAPE Height="1200" Id="0" ShadeColor="4294967295" TextColor="0">
          <FONTID Hangul="1" Latin="1"/>
          <BOLD/><ITALIC/><UNDERLINE Type="Bottom"/>
        </CHARSHAPE>
      </CHARSHAPELIST>
      <PARASHAPELIST Count="1">
        <PARASHAPE Align="Center" Id="0">
          <PARAMARGIN Indent="0" Left="1000" LineSpacing="150" LineSpacingType="Percent" Next="400" Prev="200" Right="0"/>
        </PARASHAPE>
      </PARASHAPELIST>
    </MAPPINGTABLE>
  </HEAD>
  <BODY>
    <SECTION Id="0">
      <P ParaShape="0" Style="0">
        <TEXT CharShape="0">
          <SECDEF><PAGEDEF Height="84188" Landscape="0" Width="59528"><PAGEMARGIN Bottom="4251" Footer="4251" Gutter="0" Header="4251" Left="8503" Right="8503" Top="5669"/></PAGEDEF></SECDEF>
          <RECTANGLE><SHAPEOBJECT><SIZE Height="4516" Width="6611"/><POSITION TreatAsChar="true"/></SHAPEOBJECT><DRAWTEXT><PARALIST><P><TEXT CharShape="0"><CHAR>tb</CHAR></TEXT></P></PARALIST></DRAWTEXT></RECTANGLE>
          <TABLE BorderFill="3" ColCount="1" RowCount="1">
            <SHAPEOBJECT><SIZE Height="1282" Width="41956"/><OUTSIDEMARGIN Bottom="283" Left="283" Right="283" Top="283"/></SHAPEOBJECT>
            <ROW><CELL BorderFill="3" ColAddr="0" ColSpan="1" Header="false" Height="282" RowAddr="0" RowSpan="1" Width="41956"><CELLMARGIN Bottom="141" Left="510" Right="510" Top="141"/><PARALIST VertAlign="Top"><P><TEXT CharShape="0"><CHAR>cell</CHAR></TEXT></P></PARALIST></CELL></ROW>
          </TABLE>
        </TEXT>
      </P>
    </SECTION>
  </BODY>
</HWPML>"#;

        let doc = parse_hml(xml).expect("parse hml");
        assert_eq!(doc.doc_info.fonts[0].name, "함초롬돋움");
        assert_eq!(doc.doc_info.fonts[1].name, "함초롬바탕");
        assert_eq!(doc.doc_info.border_fill(2).background_color, None);
        assert_eq!(doc.doc_info.border_fill(3).left.kind, BorderLineKind::Solid);
        assert_eq!(
            doc.doc_info.border_fill(3).left.width,
            HwpUnit::from_mm(0.12)
        );

        let cs = doc.doc_info.char_shape(0);
        assert_eq!(cs.font_ids[0], 1);
        assert!(cs.bold);
        assert!(cs.italic);
        assert_eq!(cs.underline, UnderlineKind::Bottom);

        let ps = doc.doc_info.para_shape(0);
        assert_eq!(ps.alignment, Alignment::Center);
        assert_eq!(ps.margin_left, HwpUnit::new(1000));
        assert_eq!(ps.line_spacing_value, 150);

        let sec = &doc.sections[0];
        assert_eq!(sec.page_def.margins.left, HwpUnit::new(8503));
        assert_eq!(sec.page_def.margins.top, HwpUnit::new(5669));

        let tb = sec.paragraphs[0]
            .runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::TextBox(tb)) => Some(tb.as_ref()),
                _ => None,
            })
            .expect("textbox");
        assert!(tb.treat_as_char);

        let tbl = sec.paragraphs[0].tables().next().expect("table");
        assert_eq!(tbl.border_fill_id, 3);
        assert_eq!(tbl.outer_margin.top, HwpUnit::new(283));
        let cell = tbl.cell(0, 0).expect("cell");
        assert_eq!(cell.border_fill_id, 3);
        assert!(!cell.is_header);
        assert_eq!(cell.margin.top, HwpUnit::new(141));
        assert_eq!(cell.vertical_align, VerticalAlign::Top);
    }

    // ── Preflight structural validation tests ───────────────────────────────

    #[test]
    fn hml_preflight_validation_bom_control_chars_dtd_structure_and_limits() {
        // Valid with UTF-8 BOM
        let bom_xml = "\u{FEFF}<?xml version=\"1.0\" encoding=\"UTF-8\"?><HWPML Version=\"2.91\"><HEAD/><BODY><SECTION/></BODY></HWPML>";
        assert!(validate_hml_structure(bom_xml).is_ok());

        // Reject wrong root tag
        assert!(validate_hml_structure("<HTML><HEAD/><BODY/></HTML>").is_err());

        // Reject missing HEAD
        assert!(validate_hml_structure("<HWPML><BODY/></HWPML>").is_err());

        // Reject missing BODY
        assert!(validate_hml_structure("<HWPML><HEAD/></HWPML>").is_err());

        // Reject illegal XML 1.0 control characters
        let bad_ctrl = "<HWPML><HEAD/><BODY><SECTION><P><TEXT><CHAR>bad\x0Bchar</CHAR></TEXT></P></SECTION></BODY></HWPML>";
        let err = validate_hml_structure(bad_ctrl).unwrap_err();
        assert!(err.to_string().contains("HML_INVALID_XML_CHARACTER"));

        let bad_fffe = "<HWPML><HEAD/><BODY>\u{FFFE}</BODY></HWPML>";
        assert!(validate_hml_structure(bad_fffe).is_err());

        // Reject DOCTYPE / DTD (XXE protection)
        let xxe = r#"<?xml version="1.0"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><HWPML><HEAD/><BODY/></HWPML>"#;
        assert!(validate_hml_structure(xxe).is_err());

        // Enforce byte limit
        assert!(validate_hml_structure_with_limits(bom_xml, 16, 64).is_err());

        // Enforce nesting depth limit
        let deep = "<HWPML><HEAD/><BODY><SECTION><P><TEXT><CHAR>ok</CHAR></TEXT></P></SECTION></BODY></HWPML>";
        assert!(validate_hml_structure_with_limits(deep, 4096, 3).is_err());
    }

    // ── Complete <HEAD> tests ───────────────────────────────────────────────

    #[test]
    fn hml_deep_head_metadata_fonts_fills_shapes_lists_styles_and_compat() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<HWPML Version="2.91" SubVersion="10.0.0.0" Style="embed">
  <HEAD SecCnt="2">
    <DOCSUMMARY>
      <TITLE>테스트 제목</TITLE>
      <SUBJECT>주제</SUBJECT>
      <AUTHOR>홍길동</AUTHOR>
      <DATE>2026년 12월 21일</DATE>
      <KEYWORDS>HML,Rust</KEYWORDS>
      <COMMENTS>검토 코멘트</COMMENTS>
    </DOCSUMMARY>
    <DOCSETTING>
      <BEGINNUMBER Page="3" Footnote="2" Endnote="4" Picture="5" Table="6" Equation="7"/>
      <CARETPOS List="1" Para="2" Pos="9"/>
    </DOCSETTING>
    <MAPPINGTABLE>
      <BINDATALIST Count="1">
        <BINITEM Id="1" BinData="1" Format="png" Type="Embedding" Compress="True"/>
      </BINDATALIST>
      <FACENAMELIST>
        <FONTFACE Lang="Hangul">
          <FONT Id="0" Name="함초롬바탕" Type="ttf">
            <SUBSTFONT Name="바탕" Type="ttf"/>
            <TYPEINFO FamilyType="2" SerifStyle="3" Weight="6" Proportion="4" Contrast="2" StrokeVariation="1" ArmStyle="1" Letterform="1" Midline="1" XHeight="2"/>
          </FONT>
        </FONTFACE>
        <FONTFACE Lang="Latin"><FONT Id="0" Name="Times New Roman" Type="ttf"/></FONTFACE>
        <FONTFACE Lang="Hanja"><FONT Id="0" Name="HY신명조" Type="ttf"/></FONTFACE>
        <FONTFACE Lang="Japanese"><FONT Id="0" Name="MS Mincho" Type="ttf"/></FONTFACE>
        <FONTFACE Lang="Other"><FONT Id="0" Name="Arial" Type="ttf"/></FONTFACE>
        <FONTFACE Lang="Symbol"><FONT Id="0" Name="Symbol" Type="ttf"/></FONTFACE>
        <FONTFACE Lang="User"><FONT Id="0" Name="CustomFont" Type="hft"/></FONTFACE>
      </FACENAMELIST>
      <BORDERFILLLIST Count="3">
        <BORDERFILL Id="1" ThreeD="true" Shadow="true" Slash="2" BackSlash="3" CrookedSlash="true" CounterBackSlash="true" CenterLine="Cross" BreakCellSeparateLine="1">
          <LEFTBORDER Type="DoubleSlim" Width="0.5mm" Color="255"/>
          <RIGHTBORDER Type="Wave" Width="0.25mm" Color="65280"/>
          <TOPBORDER Type="SlimThick" Width="0.4mm" Color="16711680"/>
          <BOTTOMBORDER Type="DashDotDot" Width="0.2mm" Color="0"/>
          <DIAGONAL Type="Dot" Width="0.12mm" Color="0"/>
          <FILLBRUSH>
            <WINDOWBRUSH FaceColor="16776960" HatchColor="255" HatchStyle="CrossDiagonal" Alpha="128"/>
          </FILLBRUSH>
        </BORDERFILL>
        <BORDERFILL Id="2">
          <FILLBRUSH>
            <GRADATION Type="Radial" Angle="45" CenterX="30" CenterY="70" Step="255" Blur="10" StepCenter="60" Alpha="200">
              <COLOR Value="255" Pos="0"/>
              <COLOR Value="16711680" Pos="100"/>
            </GRADATION>
          </FILLBRUSH>
        </BORDERFILL>
        <BORDERFILL Id="3">
          <FILLBRUSH>
            <IMAGEBRUSH Mode="CenterZoom">
              <IMAGE BinItem="1" Bright="70" Contrast="-50" Effect="GrayScale" Alpha="64"/>
            </IMAGEBRUSH>
          </FILLBRUSH>
        </BORDERFILL>
      </BORDERFILLLIST>
      <CHARSHAPELIST Count="2">
        <CHARSHAPE Id="0" Height="1100" TextColor="255" ShadeColor="16776960" SymMark="DotAbove" UseFontSpace="true" UseKerning="true" BorderFillId="1">
          <FONTID Hangul="0" Latin="0" Hanja="0" Japanese="0" Other="0" Symbol="0" User="0"/>
          <RATIO Hangul="95" Latin="100" Hanja="90" Japanese="100" Other="100" Symbol="100" User="100"/>
          <CHARSPACING Hangul="-5" Latin="2" Hanja="0" Japanese="0" Other="0" Symbol="0" User="0"/>
          <RELSIZE Hangul="90" Latin="95" Hanja="100" Japanese="100" Other="100" Symbol="100" User="100"/>
          <CHAROFFSET Hangul="5" Latin="-5" Hanja="0" Japanese="0" Other="0" Symbol="0" User="0"/>
          <BOLD/><ITALIC/><EMBOSS/><ENGRAVE/><SUPERSCRIPT/><SUBSCRIPT/>
          <UNDERLINE Type="Top" Shape="DoubleSlim" Color="16711680"/>
          <STRIKEOUT Type="Continuous" Shape="Dash" Color="255"/>
          <OUTLINE Type="DashDot"/>
          <SHADOW Type="Continuous" Color="8421504" OffsetX="15" OffsetY="-10"/>
        </CHARSHAPE>
        <CHARSHAPE Id="1" Height="1000">
          <STRIKEOUT Shape="3D"/>
        </CHARSHAPE>
      </CHARSHAPELIST>
      <TABDEFLIST Count="1">
        <TABDEF Id="0" AutoTabLeft="true" AutoTabRight="false">
          <TABITEM Pos="4000" Type="Right" Leader="Dot"/>
          <TABITEM Pos="8000" Type="Decimal" Leader="Dash"/>
        </TABDEF>
      </TABDEFLIST>
      <NUMBERINGLIST Count="1">
        <NUMBERING Id="1" Start="1">
          <PARAHEAD Level="1" Start="1" Alignment="Left" UseInstWidth="true" AutoIndent="true" WidthAdjust="100" TextOffset="50" TextOffsetType="percent" NumFormat="UpperRoman" CharShape="0">^1.</PARAHEAD>
          <PARAHEAD Level="10" Start="3" Alignment="Right" UseInstWidth="false" AutoIndent="false" WidthAdjust="200" TextOffset="300" TextOffsetType="HwpUnit" NumFormat="CircledDigit">^10)</PARAHEAD>
        </NUMBERING>
      </NUMBERINGLIST>
      <BULLETLIST Count="1">
        <BULLET Id="1" Char="★" CheckedChar="✔" UseImage="true">
          <IMAGE BinItem="1" Bright="0" Contrast="0" Effect="RealPic"/>
          <PARAHEAD Level="1" Alignment="Center" WidthAdjust="50" TextOffset="40"/>
        </BULLET>
      </BULLETLIST>
      <PARASHAPELIST Count="1">
        <PARASHAPE Id="0" Align="Divide" BreakLatinWord="Hyphenation" BreakNonLatinWord="true" WidowOrphan="true" KeepWithNext="true" KeepLines="true" PageBreakBefore="true" Condense="15" AutoSpaceEAsianEng="true" AutoSpaceEAsianNum="true" SnapToGrid="false" FontLineHeight="true" HeadingType="Number" Heading="1" Level="2" TabDef="0">
          <PARAMARGIN Left="1000" Right="500" Indent="-400" Prev="200" Next="300" LineSpacingType="Fixed" LineSpacing="1800"/>
          <PARABORDER BorderFill="1" OffsetLeft="100" OffsetRight="110" OffsetTop="120" OffsetBottom="130" Connect="true" IgnoreMargin="true"/>
        </PARASHAPE>
      </PARASHAPELIST>
      <STYLELIST Count="1">
        <STYLE Id="0" Type="Char" Name="강조" EngName="Emphasis" ParaShape="0" CharShape="0" NextStyle="0" LangId="1042" LockForm="true"/>
      </STYLELIST>
      <MEMOSHAPELIST Count="1">
        <MEMOSHAPE Id="1" Width="12000" LineType="Dash" LineWidth="0.2mm" LineColor="255" FillColor="16776960" ActiveColor="65535" MemoType="2"/>
      </MEMOSHAPELIST>
      <FORBIDDENSTRING>
        <FORBIDDEN Id="0">.,?!</FORBIDDEN>
        <FORBIDDEN Id="1">([{</FORBIDDEN>
      </FORBIDDENSTRING>
      <CUSTOMHEADTAG Foo="Bar"><CHILD>preserved</CHILD></CUSTOMHEADTAG>
    </MAPPINGTABLE>
    <COMPATIBLEDOCUMENT TargetProgram="Hwp2010">
      <LAYOUTCOMPATIBILITY ApplyFontWeightToBold="true" AdjustBaselineInFixedLinespacing="true" OverlapBothAllowOverlap="true" ApplyMinColumnWidthTo1mm="true"/>
    </COMPATIBLEDOCUMENT>
  </HEAD>
  <BODY><SECTION Id="0"><P><TEXT><CHAR>ok</CHAR></TEXT></P></SECTION></BODY>
</HWPML>"#;

        let lossless = parse_hml_lossless(xml).expect("parse lossless");
        assert_eq!(lossless.document.summary.title, "테스트 제목");
        assert_eq!(lossless.summary_info.comments, "검토 코멘트");
        assert_eq!(lossless.summary_info.date, "2026년 12월 21일");

        assert_eq!(lossless.doc_properties.section_count, 2);
        assert_eq!(lossless.doc_properties.page_start_num, 3);
        assert_eq!(lossless.doc_properties.footnote_start_num, 2);
        assert_eq!(lossless.doc_properties.endnote_start_num, 4);
        assert_eq!(lossless.doc_properties.picture_start_num, 5);
        assert_eq!(lossless.doc_properties.table_start_num, 6);
        assert_eq!(lossless.doc_properties.equation_start_num, 7);
        assert_eq!(lossless.doc_properties.caret_list_id, 1);
        assert_eq!(lossless.doc_properties.caret_para_id, 2);
        assert_eq!(lossless.doc_properties.caret_char_pos, 9);

        // 7-script fonts + PANOSE + SubstFont
        assert_eq!(
            lossless
                .doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::Hangul)[0]
                .name,
            "함초롬바탕"
        );
        assert_eq!(
            lossless
                .doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::Latin)[0]
                .name,
            "Times New Roman"
        );
        assert_eq!(
            lossless
                .doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::User)[0]
                .name,
            "CustomFont"
        );
        let h_font = &lossless
            .doc_info_ext
            .fonts_by_script
            .bucket(ScriptGroup::Hangul)[0];
        assert_eq!(h_font.subst_font.as_ref().unwrap().face, "바탕");
        assert_eq!(h_font.panose.unwrap().weight, 6);
        assert_eq!(h_font.panose.unwrap().serif_style, 3);

        // BorderFills: solid+hatch+alpha, gradient, image
        let bf1 = &lossless.doc_info_ext.rich_border_fills[0];
        assert!(bf1.three_d && bf1.shadow && bf1.break_cell_separate_line);
        assert_eq!(bf1.slash_diagonal.shape, DiagonalShape::Slash);
        assert!(bf1.slash_diagonal.crooked);
        assert_eq!(
            bf1.backslash_diagonal.shape,
            DiagonalShape::LeftTopToBottomEdge
        );
        assert!(bf1.backslash_diagonal.is_counter);
        assert_eq!(bf1.center_line, CenterLineKind::Cross);
        assert_eq!(bf1.left.style, BorderLineStyle::DoubleSlim);
        assert_eq!(bf1.right.style, BorderLineStyle::Wave);
        assert_eq!(bf1.top.style, BorderLineStyle::SlimThick);
        assert_eq!(bf1.bottom.style, BorderLineStyle::DashDotDot);
        assert_eq!(bf1.diagonal_edge.style, BorderLineStyle::Dot);
        match &bf1.fill {
            FillBrush::Solid(s) => {
                assert_eq!(s.hatch_style, Some(HatchStyle::CrossDiagonal));
                assert_eq!(s.alpha, 128);
            }
            other => panic!("expected Solid fill, got {other:?}"),
        }

        let bf2 = &lossless.doc_info_ext.rich_border_fills[1];
        match &bf2.fill {
            FillBrush::Gradient(g) => {
                assert_eq!(g.kind, GradientKind::Radial);
                assert_eq!(g.angle_deg, 45);
                assert_eq!(g.colors.len(), 2);
                assert_eq!(g.positions, vec![0, 100]);
                assert_eq!(g.alpha, 200);
            }
            other => panic!("expected Gradient fill, got {other:?}"),
        }

        let bf3 = &lossless.doc_info_ext.rich_border_fills[2];
        match &bf3.fill {
            FillBrush::Image(img) => {
                assert_eq!(img.mode, ImageFillMode::CenterZoom);
                assert_eq!(img.bin_data_id, 1);
                assert_eq!(img.brightness, 70);
                assert_eq!(img.contrast, -50);
                assert_eq!(img.effect, ImageEffect::GrayScale);
                assert_eq!(img.alpha, 64);
            }
            other => panic!("expected Image fill, got {other:?}"),
        }

        // CharShapes
        let cs0 = lossless.document.doc_info.char_shape(0);
        assert_eq!(cs0.ratios[0], 95);
        assert_eq!(cs0.spacings[0], -5);
        assert_eq!(cs0.spacings[1], 2);
        assert_eq!(cs0.rel_sizes[0], 90);
        assert_eq!(cs0.char_offsets[0], 5);
        assert_eq!(cs0.char_offsets[1], -5);
        assert!(
            cs0.bold && cs0.italic && cs0.emboss && cs0.engrave && cs0.superscript && cs0.subscript
        );
        assert_eq!(cs0.underline, UnderlineKind::Top);
        assert_eq!(cs0.underline_shape, BorderLineStyle::DoubleSlim);
        assert!(cs0.strikeout);
        assert_eq!(cs0.strikeout_shape, BorderLineStyle::Dash);
        assert_eq!(cs0.outline_type, OutlineType::DashDot);
        assert_eq!(cs0.shadow_type, ShadowType::Continuous);
        assert_eq!(cs0.shadow_offset_x, 15);
        assert_eq!(cs0.shadow_offset_y, -10);
        assert_eq!(cs0.sym_mark, SymMark::DotAbove);
        assert!(cs0.use_font_space && cs0.use_kerning);
        assert_eq!(cs0.border_fill_id, Some(1));

        // Fail-closed 3D strikeout
        let cs1 = lossless.document.doc_info.char_shape(1);
        assert!(!cs1.strikeout);

        // TabDef, Numbering (10-level), Bullet
        let td = &lossless.doc_info_ext.rich_tab_defs[0];
        assert!(td.auto_tab_left);
        assert_eq!(td.stops.len(), 2);
        assert_eq!(td.stops[0].align, TabAlign::Right);
        assert_eq!(td.stops[0].leader, BorderLineStyle::Dot);
        assert_eq!(td.stops[1].align, TabAlign::Decimal);

        let num = &lossless.doc_info_ext.rich_numberings[0];
        assert_eq!(num.levels[0].num_format, NumberFormat::UpperRoman);
        assert_eq!(num.levels[0].format_string, "^1.");
        assert_eq!(num.levels[9].num_format, NumberFormat::CircledDigit);
        assert_eq!(num.levels[9].format_string, "^10)");
        assert_eq!(num.levels[9].start_number, 3);

        let bul = &lossless.doc_info_ext.rich_bullets[0];
        assert_eq!(bul.bullet_char, '★');
        assert_eq!(bul.check_bullet_char, Some('✔'));
        assert!(bul.use_image);
        assert_eq!(bul.image_fill.as_ref().unwrap().bin_data_id, 1);

        // ParaShape
        let ps = lossless.document.doc_info.para_shape(0);
        assert_eq!(ps.alignment, Alignment::DistributeSpace);
        assert_eq!(ps.break_latin_word, BreakLatinWord::Hyphenation);
        assert_eq!(ps.break_non_latin_word, BreakNonLatinWord::Char);
        assert!(
            ps.widow_orphan && ps.keep_with_next && ps.keep_lines_together && ps.page_break_before
        );
        assert_eq!(ps.condense, 15);
        assert!(
            ps.auto_space_ea_en && ps.auto_space_ea_num && !ps.snap_to_grid && ps.font_line_height
        );
        assert!(ps.border_connect && ps.border_ignore_margin);
        assert_eq!(ps.border_spacing.left, HwpUnit::new(100));

        // Style, MemoShape, ForbiddenChar, CompatibleDocument, Unknown
        let st = &lossless.doc_info_ext.rich_styles[0];
        assert_eq!(st.kind, StyleKind::Char);
        assert!(st.lock_form);
        assert_eq!(lossless.doc_info_ext.memo_shapes.len(), 1);
        assert_eq!(
            lossless.doc_info_ext.memo_shapes[0].width,
            HwpUnit::new(12000)
        );
        let fc = lossless.doc_info_ext.forbidden_chars.as_ref().unwrap();
        assert_eq!(fc.leading_forbidden, ".,?!");
        assert_eq!(fc.following_forbidden, "([{");
        let cd = lossless.doc_info_ext.compatible_document.as_ref().unwrap();
        assert_eq!(cd.target_program, CompatibleTargetProgram::Hwp2010);
        let lc = cd.layout_compatibility.unwrap();
        assert_ne!(lc.char_flags, 0);
        assert_ne!(lc.para_flags, 0);
        assert_ne!(lc.object_flags, 0);
        assert_ne!(lc.table_flags, 0);
        assert!(
            lossless
                .preservation
                .unknown_xml_elements
                .iter()
                .any(|u| u.tag_name == "CUSTOMHEADTAG" && u.raw_xml.contains("preserved"))
        );
    }

    // ── Complete <BODY> & <TAIL> tests ──────────────────────────────────────

    #[test]
    fn hml_deep_body_shapes_controls_nested_tables_and_tail_bindata() {
        // Prepare raw-deflate compressed payload and zlib compressed payload
        let raw_payload = b"\x89PNG\r\n\x1a\nfake-png-raw-deflate";
        let mut raw_enc = DeflateEncoder::new(Vec::new(), Compression::default());
        raw_enc.write_all(raw_payload).unwrap();
        let raw_b64 = base64::engine::general_purpose::STANDARD.encode(raw_enc.finish().unwrap());

        let zlib_payload = b"GIF89a-fake-gif-zlib";
        let mut zlib_enc = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib_enc.write_all(zlib_payload).unwrap();
        let zlib_b64 = base64::engine::general_purpose::STANDARD.encode(zlib_enc.finish().unwrap());

        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<HWPML Version="2.91">
  <HEAD SecCnt="1">
    <MAPPINGTABLE>
      <BINDATALIST Count="2">
        <BINITEM Id="1" BinData="1" Format="png" Type="Embedding"/>
        <BINITEM Id="2" BinData="2" Format="gif" Type="Embedding"/>
      </BINDATALIST>
    </MAPPINGTABLE>
  </HEAD>
  <BODY>
    <SECTION Id="0">
      <P ParaShape="0" Style="0">
        <TEXT CharShape="0">
          <SECDEF SpaceColumns="1134" TabStop="8000" OutlineShape="1">
            <STARTNUMBER Page="2" Figure="3" Table="4" Equation="5" PageStartsOn="Odd"/>
            <HIDE Header="true" Footer="false" MasterPage="true" Border="false" Fill="true" PageNumPos="false" EmptyLine="true"/>
            <PAGEDEF Width="59528" Height="84188" Landscape="1" GutterType="LeftRight">
              <PAGEMARGIN Left="4000" Right="4000" Top="3000" Bottom="3000" Header="1500" Footer="1500" Gutter="500"/>
            </PAGEDEF>
            <FOOTNOTESHAPE>
              <AUTONUMFORMAT Type="CircledDigit" PrefixChar="(" SuffixChar=")" Superscript="true"/>
              <NOTELINE Length="1/3" Type="Dash" Width="0.2mm" Color="255"/>
              <NOTESPACING AboveLine="800" BelowLine="500" BetweenNotes="200"/>
              <NOTENUMBERING Type="OnPage" NewNumber="1"/>
              <NOTEPLACEMENT Place="MergedColumn" BeneathText="true"/>
            </FOOTNOTESHAPE>
            <ENDNOTESHAPE>
              <AUTONUMFORMAT Type="LowerRoman" SuffixChar="."/>
              <NOTELINE Length="2cm" Type="Solid" Width="0.12mm"/>
              <NOTENUMBERING Type="OnSection" NewNumber="1"/>
              <NOTEPLACEMENT Place="EndOfSection" BeneathText="false"/>
            </ENDNOTESHAPE>
            <PAGEBORDERFILL Type="Both" BorferFill="1" TextBorder="false" FillArea="Content" HeaderInside="true" FooterInside="true">
              <PAGEOFFSET Left="100" Right="200" Top="300" Bottom="400"/>
            </PAGEBORDERFILL>
            <LINENUMBERSHAPE RestartType="Page" CountBy="5" Distance="1200" StartNumber="1"/>
            <MASTERPAGE Type="LastPage" Overlap="true" PageFront="true">
              <PARALIST TextWidth="50000" TextHeight="70000"><P><TEXT><CHAR>바탕쪽</CHAR></TEXT></P></PARALIST>
            </MASTERPAGE>
          </SECDEF>
          <COLDEF Type="Parallel" Count="2" Layout="Mirror" SameSize="false" SameGap="1000">
            <COLUMNLINE Type="Solid" Width="0.15mm" Color="0"/>
            <COLSZ Width="20000" Gap="1200"/>
            <COLSZ Width="25000" Gap="0"/>
          </COLDEF>
          <CHAR>시작<TITLEMARK Ignore="true"/><MARKPENBEGIN Color="65535"/>형광<MARKPENEND/><HYPHEN/><NBSPACE/><FWSPACE/></CHAR>
          <FIELDBEGIN Id="10" Type="Hyperlink" Command="https://example.com" Editable="true">
            <PARAMETERS><STRINGPARAM Name="Command">https://example.com</STRINGPARAM></PARAMETERS>
          </FIELDBEGIN>
          <CHAR>링크텍스트</CHAR>
          <FIELDEND BeginId="10"/>
          <FIELDEND BeginId="999"/>
          <BOOKMARK Name="bm1"/>
          <HYPERLINK Url="https://rust-lang.org" Target="Web">Rust</HYPERLINK>
          <DUTMAL PosType="Bottom" Align="Left" SzRatio="40"><MAINTEXT>漢字</MAINTEXT><SUBTEXT>한자</SUBTEXT></DUTMAL>
          <COMPOSE CircleType="Circle" CharSz="-2" ComposeText="가나"><CHARSHAPE CharShape="0"/></COMPOSE>
          <HIDDENCOMMENT><PARALIST><P><TEXT><CHAR>숨은설명</CHAR></TEXT></P></PARALIST></HIDDENCOMMENT>
          <AUTONUM Number="3" NumberType="Table"><AUTONUMFORMAT Type="Digit" PrefixChar="[" SuffixChar="]"/></AUTONUM>
          <NEWNUM Number="7" NumberType="Page"/>
          <PAGENUM Pos="BottomCenter" FormatType="UpperRoman" SideChar="-"/>
          <PAGEHIDING HideHeader="true" HideFooter="true"/>
          <PAGENUMCTRL PageStartsOn="Even"/>
          <INDEXMARK><KEYFIRST>찾아보기1</KEYFIRST><KEYSECOND>세부</KEYSECOND></INDEXMARK>
          <PICTURE Reverse="true">
            <SHAPEOBJECT InstId="77" ZOrder="2" TextWrap="Square">
              <SIZE Width="5000" Height="4000"/>
              <POSITION TreatAsChar="false" HorzRelTo="Page" HorzAlign="Center" VertRelTo="Paper" VertAlign="Bottom"/>
              <SHAPECOMMENT>대체텍스트</SHAPECOMMENT>
            </SHAPEOBJECT>
            <SHAPECOMPONENT OriWidth="6000" OriHeight="4800" CurWidth="5000" CurHeight="-4000" HorzFlip="true" VertFlip="false">
              <ROTATIONINFO Angle="15" CenterX="2500" CenterY="2000" RotateImage="true"/>
            </SHAPECOMPONENT>
            <IMAGERECT X0="0" Y0="0" X1="6000" Y1="0" X2="6000" Y2="4800" X3="0" Y3="4800"/>
            <IMAGECLIP Left="10" Top="20" Right="5990" Bottom="4780"/>
            <IMAGE BinItem="1" Bright="5" Contrast="-5" Effect="BlackWhite" Alpha="10"/>
            <EFFECTS><GLOW Alpha="0.5" Radius="4.0" Color="255"/><SOFTEDGE Radius="2.5"/></EFFECTS>
          </PICTURE>
          <EQUATION BaseLine="70" BaseUnit="1200" TextColor="255" Version="Equation Version 60" Font="HYhwpEQ" LineMode="Line">
            <SCRIPT>a^2 + b^2 = c^2</SCRIPT>
          </EQUATION>
          <LINE StartX="0" StartY="0" EndX="1000" EndY="500">
            <DRAWINGOBJECT><LINESHAPE Color="255" Width="50" Style="Solid" HeadStyle="Arrow" TailStyle="FilledCircle"/></DRAWINGOBJECT>
          </LINE>
          <ELLIPSE HasArcProperty="true" ArcType="Pie" CenterX="500" CenterY="500" Axis1X="1000" Axis1Y="500" Axis2X="500" Axis2Y="800"/>
          <ARC Type="Chord" CenterX="100" CenterY="100" Axis1X="200" Axis1Y="100" Axis2X="100" Axis2Y="200"/>
          <POLYGON><POINT X="0" Y="0"/><POINT X="100" Y="0"/><POINT X="50" Y="100"/></POLYGON>
          <CURVE><SEGMENT Type="Curve" X1="0" Y1="0" X2="100" Y2="100"/><SEGMENT Type="Line" X1="100" Y1="100" X2="200" Y2="0"/></CURVE>
          <CONNECTLINE Type="StrokeBoth" StartX="0" StartY="0" EndX="500" EndY="500" StartSubjectID="1" StartSubjectIndex="2" EndSubjectID="3" EndSubjectIndex="4">
            <CONTROLPOINT X="250" Y="0"/>
          </CONNECTLINE>
          <CONTAINER>
            <RECTANGLE Ratio="20" X0="0" Y0="0" X1="100" Y1="0" X2="100" Y2="100" X3="0" Y3="100"/>
            <LINE StartX="0" StartY="0" EndX="100" EndY="100"/>
          </CONTAINER>
          <TEXTART Text="WordArt">
            <TEXTARTSHAPE FontName="함초롬돋움" TextShape="ArchUp" Align="Right"/>
            <OUTLINEDATA><POINT X="1" Y="2"/></OUTLINEDATA>
          </TEXTART>
          <OLE ExtentX="3000" ExtentY="2000" BinItem="2" DrawAspect="Icon"/>
          <TABLE RowCount="1" ColCount="1" BorderFill="1">
            <SHAPEOBJECT>
              <SIZE Width="20000" Height="5000"/>
              <CAPTION Side="Top" FullSize="true" Width="20000" Gap="283"><PARALIST><P><TEXT><CHAR>표 캡션</CHAR></TEXT></P></PARALIST></CAPTION>
            </SHAPEOBJECT>
            <CELLZONELIST><CELLZONE StartRowAddr="0" StartColAddr="0" EndRowAddr="0" EndColAddr="0" BorderFill="2"/></CELLZONELIST>
            <ROW>
              <CELL RowAddr="0" ColAddr="0" Width="20000" Height="5000" Formula="=SUM(ABOVE)" Name="cell_a1" Protect="true">
                <PARALIST VertAlign="Bottom">
                  <P><TEXT>
                    <TABLE RowCount="1" ColCount="1"><ROW><CELL RowAddr="0" ColAddr="0" Width="10000" Height="2000"><PARALIST><P><TEXT><CHAR>중첩표</CHAR></TEXT></P></PARALIST></CELL></ROW></TABLE>
                  </TEXT></P>
                </PARALIST>
              </CELL>
            </ROW>
          </TABLE>
          <UNKNOWNINLINE Foo="1"/>
        </TEXT>
        <LINESEGARRAY><LINESEG TextPos="0" VertPos="0" VertSize="1000" TextHeight="1000" BaseLine="850" Spacing="600" HorzPos="0" HorzSize="40000" Flags="1"/></LINESEGARRAY>
      </P>
    </SECTION>
  </BODY>
  <TAIL>
    <BINDATASTORAGE>
      <BINDATA Id="1" Encoding="Base64" Compress="true">{raw_b64}</BINDATA>
      <BINDATA Id="2" Encoding="Base64" Compress="true">{zlib_b64}</BINDATA>
    </BINDATASTORAGE>
    <SCRIPTCODE Type="JScript" Version="1.0"><SCRIPTHEADER>var x = 1;</SCRIPTHEADER><SCRIPTSOURCE>function f(){{}}</SCRIPTSOURCE></SCRIPTCODE>
  </TAIL>
</HWPML>"#
        );

        let lossless = parse_hml_lossless(&xml).expect("parse deep body+tail");

        // SectionDef verification
        let sd = lossless.section_defs.get(&0).expect("section_def 0");
        assert!(sd.page_def.page.landscape);
        assert_eq!(sd.start_numbers.page, 2);
        assert_eq!(sd.start_numbers.picture, 3);
        assert_eq!(sd.start_numbers.table, 4);
        assert_eq!(sd.start_numbers.equation, 5);
        assert!(sd.page_hiding.hide_header && sd.page_hiding.hide_footer); // overwritten by PAGEHIDING
        assert_eq!(sd.footnote_shape.number_format, NumberFormat::CircledDigit);
        assert_eq!(
            sd.footnote_shape.separator_length,
            SeparatorLength::OneThirdColumn
        );
        assert_eq!(sd.footnote_shape.numbering, NoteNumberingRule::RestartPage);
        assert_eq!(sd.footnote_shape.placement, FootnotePlacement::MergedColumn);
        assert_eq!(sd.endnote_shape.number_format, NumberFormat::LowerRoman);
        assert_eq!(sd.endnote_shape.separator_length, SeparatorLength::TwoCm);
        assert_eq!(sd.endnote_shape.placement, EndnotePlacement::EndOfSection);
        assert_eq!(sd.page_border_fills[0].border_fill_id, 1);
        assert_eq!(sd.page_border_fills[0].offsets.left, HwpUnit::new(100));
        let lns = sd.line_number_shape.expect("line number shape");
        assert_eq!(lns.restart_type, LineNumberRestart::RestartPage);
        assert_eq!(lns.count_by, 5);
        assert_eq!(sd.master_pages.len(), 1);
        assert_eq!(sd.master_pages[0].apply_to, MasterPageTarget::LastPage);
        assert!(sd.master_pages[0].master_front);
        assert_eq!(sd.master_pages[0].paragraphs[0].plain_text(), "바탕쪽");

        // ColDef
        assert_eq!(sd.col_def.column_type, ColumnType::Parallel);
        assert_eq!(sd.col_def.count, 2);
        assert_eq!(sd.col_def.direction, ColumnDirection::Mirror);
        assert!(!sd.col_def.same_width);
        assert_eq!(
            sd.col_def.widths,
            vec![HwpUnit::new(20000), HwpUnit::new(25000)]
        );

        // ParagraphExt verification
        let p0 = &lossless.document.sections[0].paragraphs[0];
        assert_eq!(p0.line_segs.len(), 1);
        assert_eq!(p0.line_segs[0].segment_width, HwpUnit::new(40000));
        let pext = lossless
            .paragraph_exts
            .get(&(0, 0))
            .expect("para_ext (0,0)");
        assert_eq!(pext.title_marks.len(), 1);
        assert!(pext.title_marks[0].ignore);
        assert_eq!(pext.markpen_marks.len(), 1);
        assert_eq!(pext.field_ranges.len(), 1);
        assert_eq!(pext.field_ranges[0].field.kind, RichFieldKind::Hyperlink);
        assert_eq!(pext.field_ranges[0].field.text, "링크텍스트");
        assert_eq!(pext.orphan_field_ends.len(), 1);
        assert_eq!(pext.orphan_field_ends[0].begin_id_ref, 999);

        // Check rich controls coverage
        let has_bookmark = pext
            .rich_controls
            .iter()
            .any(|c| matches!(c, RichInlineControl::Bookmark(b) if b.name == "bm1"));
        let has_hyperlink = pext.rich_controls.iter().any(
            |c| matches!(c, RichInlineControl::Hyperlink(h) if h.url == "https://rust-lang.org"),
        );
        let has_ruby = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::Ruby(r) if r.main_text == "漢字" && r.ruby_text == "한자" && r.pos_type == RubyPosition::Bottom && r.align == RubyAlign::Left));
        let has_compose = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::CharOverlap(o) if o.chars == "가나" && o.border_type == CharOverlapBorder::Circle));
        let has_comment = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::HiddenComment(hc) if hc.paragraphs[0].plain_text() == "숨은설명"));
        let has_autonum = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::AutoNum(a) if a.kind == AutoNumKind::Table && a.assigned_number == 3));
        let has_newnum = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::NewNum(n) if n.kind == AutoNumKind::Page && n.number == 7));
        let has_pagenum = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::PageNumPos(p) if p.position == PageNumPosition::BottomCenter && p.dash));
        let has_pagenumctrl = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::PageNumCtrl(p) if p.page_starts_on == ApplyPageTarget::Even));
        let has_indexmark = pext.rich_controls.iter().any(|c| matches!(c, RichInlineControl::IndexMark(i) if i.first_key == "찾아보기1" && i.second_key == "세부"));
        assert!(has_bookmark && has_hyperlink && has_ruby && has_compose && has_comment);
        assert!(has_autonum && has_newnum && has_pagenum && has_pagenumctrl && has_indexmark);

        // Shapes verification
        let shapes: Vec<&RichShapeObject> = pext
            .rich_controls
            .iter()
            .filter_map(|c| match c {
                RichInlineControl::Shape(s) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        assert!(shapes.iter().any(|s| matches!(&s.geometry, DrawingGeometry::Picture(p)
            if p.bin_data_id == 1 && p.reverse && p.effect == ImageEffect::BlackWhite
                && p.crop.left == 10 && p.effects.glow.is_some() && p.effects.soft_edge.is_some()
                && s.common.horz_rel_to == HorzRelTo::Page && s.common.horz_align == HorzObjAlign::Center
                && s.common.vert_rel_to == VertRelTo::Paper && s.common.vert_align == VertObjAlign::Bottom
                && s.common.flip_h && s.common.flip_v)));
        assert!(shapes.iter().any(|s| matches!(&s.geometry, DrawingGeometry::Equation(eq)
            if eq.script == "a^2 + b^2 = c^2" && eq.baseline == 70 && eq.line_mode == EquationLineMode::Line)));
        assert!(shapes.iter().any(|s| matches!(&s.geometry, DrawingGeometry::Line(l)
            if l.end == (1000, 500) && l.start_arrow.style == ArrowStyle::Arrow && l.end_arrow.style == ArrowStyle::FilledCircle)));
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::Ellipse(e) if e.has_arc))
        );
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::Arc(_)))
        );
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::Polygon(p) if p.points.len() == 3))
        );
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::Curve(c)
            if c.segment_types == vec![CurveSegmentType::Curve, CurveSegmentType::Line]))
        );
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::ConnectLine(c)
            if c.link_type == ConnectLineType::StrokeBoth && c.control_points.len() == 1
                && c.start_subject.as_ref().unwrap().subject_id_ref == 1))
        );
        assert!(shapes.iter().any(
            |s| matches!(&s.geometry, DrawingGeometry::Container(c) if c.children.len() == 2)
        ));
        assert!(shapes.iter().any(|s| matches!(&s.geometry, DrawingGeometry::TextArt(t)
            if t.text == "WordArt" && t.shape_type == TextArtShapeType::ArchUp && t.align == TextArtAlign::Right && t.outline_points.len() == 1)));
        assert!(
            shapes
                .iter()
                .any(|s| matches!(&s.geometry, DrawingGeometry::Ole(o)
            if o.bin_data_id == 2 && o.drawing_aspect == DrawingAspect::Icon))
        );
        let _ = (ShapeKind::Rectangle, ShapeShadowType::None);

        // Nested tables + RichTable
        assert_eq!(lossless.rich_tables.len(), 2);
        let outer_tbl = lossless
            .rich_tables
            .values()
            .find(|t| t.caption.is_some())
            .expect("outer rich table");
        assert_eq!(outer_tbl.caption.as_ref().unwrap().side, CaptionSide::Top);
        assert_eq!(outer_tbl.zones.len(), 1);
        assert_eq!(outer_tbl.rows[0][0].field_name.as_deref(), Some("cell_a1"));
        assert!(outer_tbl.rows[0][0].protect);
        assert_eq!(outer_tbl.rows[0][0].cell.nested_tables().count(), 1);

        // Unknown inline preserved
        assert!(
            pext.preservation
                .unknown_xml_elements
                .iter()
                .any(|u| u.tag_name == "UNKNOWNINLINE")
        );

        // <TAIL> BINDATASTORAGE decompression (raw-deflate & zlib) + SCRIPTCODE opaque preservation
        assert_eq!(lossless.document.doc_info.bin_data.len(), 2);
        assert_eq!(lossless.document.doc_info.bin_data[0].data, raw_payload);
        assert_eq!(lossless.document.doc_info.bin_data[1].data, zlib_payload);
        assert_eq!(
            lossless.doc_info_ext.rich_bin_data[0].bytes,
            BinDataBytes::Loaded(raw_payload.to_vec())
        );
        let script_bytes = lossless
            .preservation
            .extra_streams
            .get("HML/SCRIPTCODE")
            .expect("SCRIPTCODE preserved");
        assert!(String::from_utf8_lossy(script_bytes).contains("var x = 1;"));

        // Bounded decompression guard test (decompression bomb)
        let bomb_err =
            parse_hml_lossless_with_limits(&xml, DEFAULT_MAX_XML_BYTES, DEFAULT_MAX_XML_DEPTH, 8);
        assert!(bomb_err.is_err());
    }

    // ── Real black-box HML sample corpus tests ──────────────────────────────

    #[test]
    fn hml_real_blackbox_samples_parse_losslessly() {
        let Some(samples_root) = std::env::var_os("HWP2X_SAMPLES_DIR")
            .or_else(|| std::env::var_os("HWP2X_CORPUS_DIR"))
            .map(PathBuf::from)
        else {
            return;
        };
        let base = samples_root.join("hml");
        if !base.exists() {
            return;
        }

        // 1. formatting_table.hml
        let fmt_xml = std::fs::read_to_string(base.join("formatting_table.hml")).unwrap();
        let fmt = parse_hml_lossless(&fmt_xml).expect("parse formatting_table.hml");
        assert_eq!(fmt.document.summary.author, "kos0120");
        assert_eq!(fmt.doc_properties.caret_para_id, 1);
        assert_eq!(fmt.doc_properties.caret_char_pos, 14);
        assert_eq!(
            fmt.doc_info_ext
                .fonts_by_script
                .bucket(ScriptGroup::Hangul)
                .len(),
            2
        );
        assert_eq!(fmt.doc_info_ext.rich_border_fills.len(), 3);
        assert_eq!(fmt.document.doc_info.char_shapes.len(), 7);
        assert_eq!(fmt.doc_info_ext.rich_tab_defs.len(), 3);
        assert_eq!(fmt.doc_info_ext.rich_numberings.len(), 1);
        assert_eq!(fmt.document.doc_info.para_shapes.len(), 17);
        assert_eq!(fmt.doc_info_ext.rich_styles.len(), 18);
        assert!(fmt.doc_info_ext.compatible_document.is_some());
        assert_eq!(fmt.section_defs[&0].page_border_fills[0].border_fill_id, 1);
        assert!(
            fmt.preservation
                .extra_streams
                .contains_key("HML/SCRIPTCODE")
        );
        assert_eq!(fmt.rich_tables.len(), 1);

        // 2. aligns.hml
        let aligns_xml = std::fs::read_to_string(base.join("aligns.hml")).unwrap();
        let aligns = parse_hml_lossless(&aligns_xml).expect("parse aligns.hml");
        assert_eq!(aligns.document.summary.author, "mete0r");
        assert!(aligns.document.sections[0].paragraphs.len() >= 10);
        // Verify floating positioned textboxes with HorzAlign/VertAlign/HorzOffset preserved
        let has_right_aligned = aligns.paragraph_exts.values().any(|ext| {
            ext.rich_controls.iter().any(|c| match c {
                RichInlineControl::Shape(s) => {
                    s.common.horz_align == HorzObjAlign::Right
                        && s.common.horz_rel_to == HorzRelTo::Page
                }
                _ => false,
            })
        });
        assert!(has_right_aligned);

        // 3. exambank_math_equations_min.hml
        let eq_xml = std::fs::read_to_string(base.join("exambank_math_equations_min.hml")).unwrap();
        let eq = parse_hml_lossless(&eq_xml).expect("parse exambank_math_equations_min.hml");
        let eq_scripts: Vec<String> = eq.document.sections[0]
            .paragraphs
            .iter()
            .flat_map(|p| {
                p.runs.iter().filter_map(|r| match &r.control {
                    Some(InlineControl::Equation(e)) => Some(e.script.clone()),
                    _ => None,
                })
            })
            .collect();
        assert_eq!(eq_scripts.len(), 4);
        assert_eq!(eq_scripts[0], "x^2 +1");
        assert_eq!(eq_scripts[2], "3");

        // 4. issue_9031/issue_9031_synthetic.hml & issue_9031_synthetic_top.hml
        for name in [
            "issue_9031/issue_9031_synthetic.hml",
            "issue_9031/issue_9031_synthetic_top.hml",
        ] {
            let s_xml = std::fs::read_to_string(base.join(name)).unwrap();
            let s = parse_hml_lossless(&s_xml).expect(name);
            assert_eq!(s.document.version.major, 2);
            assert_eq!(s.document.version.minor, 7);
            assert_eq!(s.document.doc_info.bin_data.len(), 1);
            // Embedded PNG decoded cleanly from <TAIL><BINDATASTORAGE>
            assert!(
                s.document.doc_info.bin_data[0]
                    .data
                    .starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
            );
            assert_eq!(s.document.sections[0].headers.len(), 1);
            assert_eq!(s.document.sections[0].footers.len(), 1);
            assert!(s.document.unsupported_elements.is_empty());
        }
    }
}

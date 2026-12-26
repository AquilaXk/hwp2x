//! Complete HML `<HEAD>` parser (`DOCSUMMARY`, `DOCSETTING`, `MAPPINGTABLE`, `COMPATIBLEDOCUMENT`, etc.).

use crate::error::{Hwp2xError, Result};
use crate::model::{
    Alignment, BinDataBytes, BinDataCompression, BinDataItem, BinDataStatus, BinDataType,
    BorderFill, BorderLineStyle, BreakLatinWord, BreakNonLatinWord, BulletDef, CharShape,
    CompatibleDocument, DiagonalSpec, DocInfo, DocInfoExt, DocProperties, DocumentSummary,
    FontFace, FontType, HeadingKind, ImageFillMode, LayoutCompatibility, LineSpacingKind,
    MemoShape, NumberFormat, NumberingDef, NumberingLevel, OutlineType, PanoseInfo, ParaShape,
    RichBinDataItem, RichBorderFill, RichBulletDef, RichNumberingDef, RichStyleDef, RichTabDef,
    RichTabStop, ScriptGroup, ShadowType, StyleDef, SubstFont, SummaryInformation, TabDef,
    UnderlineKind, UnknownPreservation,
};
use crate::parser::hml::common::{
    attr_bool, attr_i8, attr_i16, attr_i32, attr_str, attr_str_any, attr_u8, attr_u16,
    attr_u16_any, attr_u32, capture_unknown_element, parse_fill_brush, parse_hml_bool,
    parse_hml_border_style, parse_hml_border_width, parse_hml_center_line, parse_hml_color,
    parse_hml_compat_target, parse_hml_diagonal_shape, parse_hml_num_format,
    parse_hml_numbering_align, parse_hml_outline_type, parse_hml_para_vert_align,
    parse_hml_rich_border_edge, parse_hml_shadow_type, parse_hml_style_kind, parse_hml_sym_mark,
    parse_hml_tab_align, parse_hml_text_offset_type, parse_hml_underline_kind,
    parse_image_fill_attrs, read_element_text, tag_upper,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

/// Mutable target context populated by `<HEAD>`.
pub struct HeadOutput<'a> {
    pub summary: &'a mut DocumentSummary,
    pub summary_info: &'a mut SummaryInformation,
    pub doc_properties: &'a mut DocProperties,
    pub doc_info: &'a mut DocInfo,
    pub doc_info_ext: &'a mut DocInfoExt,
    pub preservation: &'a mut UnknownPreservation,
    pub max_depth: usize,
}

/// Parse `<HEAD ...>...</HEAD>` (or empty `<HEAD/>`).
pub fn parse_head(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    if let Some(sec_cnt) = attr_u16(start_e, "SecCnt")
        && sec_cnt > 0
    {
        out.doc_properties.section_count = sec_cnt;
    }
    if is_empty {
        return Ok(());
    }
    if depth > out.max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({})",
            out.max_depth
        )));
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "DOCSUMMARY" => parse_doc_summary(reader, out, depth + 1)?,
                    "DOCSETTING" => parse_doc_setting(reader, out, depth + 1)?,
                    "MAPPINGTABLE" => parse_mapping_table(reader, out, depth + 1)?,
                    "COMPATIBLEDOCUMENT" => {
                        parse_compatible_document(reader, &e, false, out, depth + 1)?;
                    }
                    "FORBIDDENSTRING" => {
                        parse_forbidden_string(reader, &e, false, out, depth + 1)?;
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "DOCSUMMARY" | "DOCSETTING" | "MAPPINGTABLE" => {}
                    "COMPATIBLEDOCUMENT" => {
                        parse_compatible_document(reader, &e, true, out, depth + 1)?;
                    }
                    "FORBIDDENSTRING" => {
                        parse_forbidden_string(reader, &e, true, out, depth + 1)?;
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "HEAD" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    // Sync DocInfo.fonts from Hangul bucket (or first non-empty bucket for backward compatibility)
    if out.doc_info.fonts.is_empty() {
        if !out.doc_info_ext.fonts_by_script.buckets[ScriptGroup::Hangul.index()].is_empty() {
            out.doc_info.fonts =
                out.doc_info_ext.fonts_by_script.buckets[ScriptGroup::Hangul.index()].clone();
        } else {
            for bucket in &out.doc_info_ext.fonts_by_script.buckets {
                if !bucket.is_empty() {
                    out.doc_info.fonts = bucket.clone();
                    break;
                }
            }
        }
    }

    Ok(())
}

fn parse_doc_summary(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "TITLE" => {
                        let text = read_element_text(reader, "TITLE", depth + 1, out.max_depth)?;
                        out.summary.title = text.clone();
                        out.summary_info.title = text;
                    }
                    "SUBJECT" => {
                        let text = read_element_text(reader, "SUBJECT", depth + 1, out.max_depth)?;
                        out.summary.subject = text.clone();
                        out.summary_info.subject = text;
                    }
                    "AUTHOR" => {
                        let text = read_element_text(reader, "AUTHOR", depth + 1, out.max_depth)?;
                        out.summary.author = text.clone();
                        out.summary_info.author = text;
                    }
                    "DATE" => {
                        let text = read_element_text(reader, "DATE", depth + 1, out.max_depth)?;
                        if out.summary.created.is_empty() {
                            out.summary.created = text.clone();
                        }
                        out.summary_info.date = text;
                    }
                    "KEYWORDS" => {
                        let text = read_element_text(reader, "KEYWORDS", depth + 1, out.max_depth)?;
                        out.summary.keywords = text.clone();
                        out.summary_info.keywords = text;
                    }
                    "COMMENTS" => {
                        let text = read_element_text(reader, "COMMENTS", depth + 1, out.max_depth)?;
                        out.summary_info.comments = text;
                    }
                    "LASTSAVEDBY" => {
                        let text =
                            read_element_text(reader, "LASTSAVEDBY", depth + 1, out.max_depth)?;
                        out.summary_info.last_saved_by = text;
                    }
                    "CREATED" => {
                        let text = read_element_text(reader, "CREATED", depth + 1, out.max_depth)?;
                        out.summary.created = text.clone();
                        out.summary_info.created = text;
                    }
                    "MODIFIED" => {
                        let text = read_element_text(reader, "MODIFIED", depth + 1, out.max_depth)?;
                        out.summary.modified = text.clone();
                        out.summary_info.modified = text;
                    }
                    "REVISION" => {
                        let text = read_element_text(reader, "REVISION", depth + 1, out.max_depth)?;
                        out.summary_info.revision = text;
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if !matches!(
                    tag.as_str(),
                    "TITLE"
                        | "SUBJECT"
                        | "AUTHOR"
                        | "DATE"
                        | "KEYWORDS"
                        | "COMMENTS"
                        | "LASTSAVEDBY"
                        | "CREATED"
                        | "MODIFIED"
                        | "REVISION"
                ) {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "DOCSUMMARY" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_doc_setting(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BEGINNUMBER" => apply_begin_number(&e, out.doc_properties),
                    "CARETPOS" => apply_caret_pos(&e, out.doc_properties),
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BEGINNUMBER" => apply_begin_number(&e, out.doc_properties),
                    "CARETPOS" => apply_caret_pos(&e, out.doc_properties),
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "DOCSETTING" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn apply_begin_number(e: &BytesStart<'_>, props: &mut DocProperties) {
    if let Some(v) = attr_u16(e, "Page") {
        props.page_start_num = v;
    }
    if let Some(v) = attr_u16(e, "Footnote") {
        props.footnote_start_num = v;
    }
    if let Some(v) = attr_u16(e, "Endnote") {
        props.endnote_start_num = v;
    }
    if let Some(v) = attr_u16_any(e, &["Picture", "Figure"]) {
        props.picture_start_num = v;
    }
    if let Some(v) = attr_u16(e, "Table") {
        props.table_start_num = v;
    }
    if let Some(v) = attr_u16(e, "Equation") {
        props.equation_start_num = v;
    }
}

fn apply_caret_pos(e: &BytesStart<'_>, props: &mut DocProperties) {
    if let Some(v) = attr_u32(e, "List") {
        props.caret_list_id = v;
    }
    if let Some(v) = attr_u32(e, "Para") {
        props.caret_para_id = v;
    }
    if let Some(v) = attr_u32(e, "Pos") {
        props.caret_char_pos = v;
    }
}

fn parse_mapping_table(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BINDATALIST" => parse_bin_data_list(reader, out, depth + 1)?,
                    "FACENAMELIST" => parse_facename_list(reader, out, depth + 1)?,
                    "BORDERFILLLIST" => parse_border_fill_list(reader, out, depth + 1)?,
                    "CHARSHAPELIST" => parse_char_shape_list(reader, out, depth + 1)?,
                    "TABDEFLIST" => parse_tab_def_list(reader, out, depth + 1)?,
                    "NUMBERINGLIST" => parse_numbering_list(reader, out, depth + 1)?,
                    "BULLETLIST" => parse_bullet_list(reader, out, depth + 1)?,
                    "PARASHAPELIST" => parse_para_shape_list(reader, out, depth + 1)?,
                    "STYLELIST" => parse_style_list(reader, out, depth + 1)?,
                    "MEMOSHAPELIST" => parse_memo_shape_list(reader, out, depth + 1)?,
                    "FORBIDDENSTRING" => {
                        parse_forbidden_string(reader, &e, false, out, depth + 1)?;
                    }
                    "COMPATIBLEDOCUMENT" => {
                        parse_compatible_document(reader, &e, false, out, depth + 1)?;
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "BINDATALIST" | "FACENAMELIST" | "BORDERFILLLIST" | "CHARSHAPELIST"
                    | "TABDEFLIST" | "NUMBERINGLIST" | "BULLETLIST" | "PARASHAPELIST"
                    | "STYLELIST" | "MEMOSHAPELIST" => {}
                    "FORBIDDENSTRING" => {
                        parse_forbidden_string(reader, &e, true, out, depth + 1)?;
                    }
                    "COMPATIBLEDOCUMENT" => {
                        parse_compatible_document(reader, &e, true, out, depth + 1)?;
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "MAPPINGTABLE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

// ── BINDATALIST ─────────────────────────────────────────────────────────────

fn parse_bin_data_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BINITEM" {
                    push_bin_item(&e, out);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BINITEM" {
                    push_bin_item(&e, out);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BINDATALIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn push_bin_item(e: &BytesStart<'_>, out: &mut HeadOutput<'_>) {
    let next_id = (out.doc_info_ext.rich_bin_data.len() + 1) as u16;
    let storage_id = attr_u16_any(e, &["BinData", "Id"]).unwrap_or(next_id);
    let id = attr_u16(e, "Id").unwrap_or(storage_id.max(1));
    let ext = attr_str(e, "Format").unwrap_or_default();
    let data_type = match attr_str(e, "Type")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "LINK" => BinDataType::Link,
        "STORAGE" => BinDataType::Storage,
        _ => BinDataType::Embedding,
    };
    let compression = match attr_str(e, "Compress")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "TRUE" | "1" | "COMPRESS" => BinDataCompression::Compress,
        "FALSE" | "0" | "NOCOMPRESS" | "NO_COMPRESS" => BinDataCompression::NoCompress,
        _ => BinDataCompression::Default,
    };
    let status = match attr_str(e, "Status")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "SUCCESS" => BinDataStatus::Success,
        "ERROR" => BinDataStatus::Error,
        "IGNORED" => BinDataStatus::Ignored,
        _ => BinDataStatus::NotAccessed,
    };
    let abs_path = attr_str_any(e, &["APath", "Path"]);
    let rel_path = attr_str(e, "RPath");

    let rich = RichBinDataItem {
        id,
        data_type,
        compression,
        status,
        abs_path,
        rel_path,
        storage_id,
        extension: ext.clone(),
        bytes: BinDataBytes::Loaded(Vec::new()),
        raw_data: None,
    };
    out.doc_info_ext.rich_bin_data.push(rich);

    let name = if ext.is_empty() {
        format!("BIN{storage_id:04X}")
    } else {
        format!("BIN{storage_id:04X}.{ext}")
    };
    out.doc_info.bin_data.push(BinDataItem {
        id,
        name,
        ext,
        data: Vec::new(),
    });
}

// ── FACENAMELIST ────────────────────────────────────────────────────────────

fn parse_facename_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "FONTFACE" {
                    let lang = attr_str(&e, "Lang").unwrap_or_default();
                    let script = ScriptGroup::from_hwpx_lang(&lang).unwrap_or(ScriptGroup::Hangul);
                    parse_fontface_bucket(reader, script, out, depth + 1)?;
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag != "FONTFACE" {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FACENAMELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_fontface_bucket(
    reader: &mut Reader<&[u8]>,
    script: ScriptGroup,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "FONT" {
                    let face = parse_font_element(reader, &e, false, script, out, depth + 1)?;
                    out.doc_info_ext.fonts_by_script.buckets[script.index()].push(face);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "FONT" {
                    let face = parse_font_element(reader, &e, true, script, out, depth + 1)?;
                    out.doc_info_ext.fonts_by_script.buckets[script.index()].push(face);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FONTFACE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_font_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    script: ScriptGroup,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<FontFace> {
    let next_id = out.doc_info_ext.fonts_by_script.buckets[script.index()].len() as u16;
    let id = attr_u16(start_e, "Id").unwrap_or(next_id);
    let name = attr_str(start_e, "Name").unwrap_or_else(|| "함초롬바탕".to_string());
    let mut face = FontFace::new(id, name).with_script(script);
    if let Some(t) = attr_str(start_e, "Type") {
        face.font_type = FontType::from_hwpx_str(&t);
    }
    if let Some(emb) = attr_bool(start_e, "IsEmbedded") {
        face.is_embedded = emb;
    }
    face.bin_item_id_ref = attr_str_any(start_e, &["BinaryItemIDRef", "BinItemIDRef", "BinItem"]);

    if is_empty {
        return Ok(face);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "SUBSTFONT" => apply_subst_font(&e, &mut face),
                    "TYPEINFO" => face.panose = Some(parse_panose(&e)),
                    "DEFAULTFONT" => {
                        if let Some(n) = attr_str_any(&e, &["Name", "Face"]) {
                            face.default_name = Some(n);
                        }
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "SUBSTFONT" => apply_subst_font(&e, &mut face),
                    "TYPEINFO" => face.panose = Some(parse_panose(&e)),
                    "DEFAULTFONT" => {
                        if let Some(n) = attr_str_any(&e, &["Name", "Face"]) {
                            face.default_name = Some(n);
                        }
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FONT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(face)
}

fn apply_subst_font(e: &BytesStart<'_>, face: &mut FontFace) {
    let subst_name = attr_str_any(e, &["Name", "Face"]).unwrap_or_default();
    let subst_type = attr_str(e, "Type")
        .map(|s| FontType::from_hwpx_str(&s))
        .unwrap_or(FontType::Unknown);
    let is_embedded = attr_bool(e, "IsEmbedded").unwrap_or(false);
    let bin_item_id_ref = attr_str_any(e, &["BinaryItemIDRef", "BinItemIDRef", "BinItem"]);
    face.alternate = Some(subst_name.clone());
    face.alt_font_type = Some(subst_type);
    face.subst_font = Some(SubstFont {
        face: subst_name,
        font_type: subst_type,
        is_embedded,
        bin_item_id_ref,
    });
}

fn parse_panose(e: &BytesStart<'_>) -> PanoseInfo {
    PanoseInfo {
        family_type: attr_u8(e, "FamilyType").unwrap_or(0),
        serif_style: attr_u8(e, "SerifStyle").unwrap_or(0),
        weight: attr_u8(e, "Weight").unwrap_or(0),
        proportion: attr_u8(e, "Proportion").unwrap_or(0),
        contrast: attr_u8(e, "Contrast").unwrap_or(0),
        stroke_variation: attr_u8(e, "StrokeVariation").unwrap_or(0),
        arm_style: attr_u8(e, "ArmStyle").unwrap_or(0),
        letterform: attr_u8(e, "Letterform").unwrap_or(0),
        midline: attr_u8(e, "Midline").unwrap_or(0),
        x_height: attr_u8(e, "XHeight").unwrap_or(0),
    }
}

// ── BORDERFILLLIST ──────────────────────────────────────────────────────────

fn parse_border_fill_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BORDERFILL" {
                    let rbf = parse_border_fill_element(reader, &e, false, out, depth + 1)?;
                    insert_border_fill(rbf, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BORDERFILL" {
                    let rbf = parse_border_fill_element(reader, &e, true, out, depth + 1)?;
                    insert_border_fill(rbf, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BORDERFILLLIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_border_fill_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<RichBorderFill> {
    let default_id = (out.doc_info_ext.rich_border_fills.len() + 1) as u16;
    let id = attr_u16(start_e, "Id").unwrap_or(default_id);
    let mut bf = RichBorderFill {
        id,
        three_d: parse_hml_bool(attr_str(start_e, "ThreeD").as_deref()),
        shadow: parse_hml_bool(attr_str(start_e, "Shadow").as_deref()),
        slash_diagonal: DiagonalSpec {
            shape: parse_hml_diagonal_shape(attr_str(start_e, "Slash").as_deref()),
            crooked: parse_hml_bool(attr_str(start_e, "CrookedSlash").as_deref()),
            is_counter: parse_hml_bool(attr_str(start_e, "CounterSlash").as_deref()),
        },
        backslash_diagonal: DiagonalSpec {
            shape: parse_hml_diagonal_shape(attr_str(start_e, "BackSlash").as_deref()),
            crooked: parse_hml_bool(attr_str(start_e, "CrookedBackSlash").as_deref()),
            is_counter: parse_hml_bool(attr_str(start_e, "CounterBackSlash").as_deref()),
        },
        center_line: parse_hml_center_line(attr_str(start_e, "CenterLine").as_deref()),
        break_cell_separate_line: parse_hml_bool(
            attr_str(start_e, "BreakCellSeparateLine").as_deref(),
        ),
        ..RichBorderFill::default()
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "LEFTBORDER" => bf.left = parse_hml_rich_border_edge(&e),
                        "RIGHTBORDER" => bf.right = parse_hml_rich_border_edge(&e),
                        "TOPBORDER" => bf.top = parse_hml_rich_border_edge(&e),
                        "BOTTOMBORDER" => bf.bottom = parse_hml_rich_border_edge(&e),
                        "DIAGONAL" => bf.diagonal_edge = parse_hml_rich_border_edge(&e),
                        "FILLBRUSH" => {
                            bf.fill = parse_fill_brush(reader, false, depth + 1, out.max_depth)?;
                        }
                        _ => {
                            let unk = capture_unknown_element(
                                reader,
                                &e,
                                false,
                                depth + 1,
                                out.max_depth,
                            )?;
                            out.preservation.unknown_xml_elements.push(unk);
                        }
                    }
                }
                Ok(Event::Empty(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "LEFTBORDER" => bf.left = parse_hml_rich_border_edge(&e),
                        "RIGHTBORDER" => bf.right = parse_hml_rich_border_edge(&e),
                        "TOPBORDER" => bf.top = parse_hml_rich_border_edge(&e),
                        "BOTTOMBORDER" => bf.bottom = parse_hml_rich_border_edge(&e),
                        "DIAGONAL" => bf.diagonal_edge = parse_hml_rich_border_edge(&e),
                        "FILLBRUSH" => {}
                        _ => {
                            let unk = capture_unknown_element(
                                reader,
                                &e,
                                true,
                                depth + 1,
                                out.max_depth,
                            )?;
                            out.preservation.unknown_xml_elements.push(unk);
                        }
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BORDERFILL" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    bf.attr = bf.encode_hwp5_attr();
    Ok(bf)
}

fn insert_border_fill(rbf: RichBorderFill, doc_info: &mut DocInfo, ext: &mut DocInfoExt) {
    let legacy: BorderFill = rbf.to_legacy();
    if let Some(slot) = doc_info.border_fills.iter_mut().find(|b| b.id == legacy.id) {
        *slot = legacy;
    } else {
        doc_info.border_fills.push(legacy);
    }
    if let Some(slot) = ext.rich_border_fills.iter_mut().find(|b| b.id == rbf.id) {
        *slot = rbf;
    } else {
        ext.rich_border_fills.push(rbf);
    }
}

// ── CHARSHAPELIST ───────────────────────────────────────────────────────────

fn parse_char_shape_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "CHARSHAPE" {
                    let cs = parse_char_shape_element(reader, &e, false, out, depth + 1)?;
                    insert_char_shape(cs, out.doc_info);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "CHARSHAPE" {
                    let cs = parse_char_shape_element(reader, &e, true, out, depth + 1)?;
                    insert_char_shape(cs, out.doc_info);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CHARSHAPELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

const SCRIPT_KEYS: [&str; 7] = [
    "Hangul", "Latin", "Hanja", "Japanese", "Other", "Symbol", "User",
];

fn parse_char_shape_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<CharShape> {
    let default_id = out.doc_info.char_shapes.len() as u16;
    let id = attr_u16(start_e, "Id").unwrap_or(default_id);
    let height = attr_i32(start_e, "Height").unwrap_or(1000);
    let text_color =
        parse_hml_color(attr_str(start_e, "TextColor").as_deref()).unwrap_or(ColorRef::BLACK);
    let shade_color = parse_hml_color(attr_str(start_e, "ShadeColor").as_deref());
    let sym_mark = parse_hml_sym_mark(attr_str(start_e, "SymMark").as_deref());
    let use_font_space = parse_hml_bool(attr_str(start_e, "UseFontSpace").as_deref());
    let use_kerning = parse_hml_bool(attr_str(start_e, "UseKerning").as_deref());
    let border_fill_id = attr_u16_any(start_e, &["BorderFillId", "BorderFillIDRef"]);

    let mut cs = CharShape {
        id,
        base_size: HwpUnit::new(height),
        text_color,
        shade_color,
        sym_mark,
        use_font_space,
        use_kerning,
        border_fill_id,
        ..CharShape::default()
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if !apply_char_shape_child(&tag, &e, &mut cs) {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::Empty(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if !apply_char_shape_child(&tag, &e, &mut cs) {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CHARSHAPE" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    cs.raw_attr = cs.encode_hwp5_attr();
    Ok(cs)
}

fn apply_char_shape_child(tag: &str, e: &BytesStart<'_>, cs: &mut CharShape) -> bool {
    match tag {
        "FONTID" => {
            for (idx, key) in SCRIPT_KEYS.iter().enumerate() {
                if let Some(fid) = attr_u16(e, key) {
                    cs.font_ids[idx] = fid;
                }
            }
            true
        }
        "RATIO" => {
            for (idx, key) in SCRIPT_KEYS.iter().enumerate() {
                if let Some(r) = attr_u16(e, key) {
                    let clamped = if r == 0 { 100 } else { r.min(255) as u8 };
                    cs.ratios[idx] = clamped;
                }
            }
            cs.ratio_percent = u16::from(cs.ratios[0]);
            true
        }
        "CHARSPACING" => {
            for (idx, key) in SCRIPT_KEYS.iter().enumerate() {
                if let Some(s) = attr_i32(e, key) {
                    cs.spacings[idx] = s.clamp(-128, 127) as i8;
                }
            }
            cs.spacing_percent = i16::from(cs.spacings[0]);
            true
        }
        "RELSIZE" => {
            for (idx, key) in SCRIPT_KEYS.iter().enumerate() {
                if let Some(rel) = attr_u16(e, key) {
                    let clamped = if rel == 0 { 100 } else { rel.min(255) as u8 };
                    cs.rel_sizes[idx] = clamped;
                }
            }
            true
        }
        "CHAROFFSET" => {
            for (idx, key) in SCRIPT_KEYS.iter().enumerate() {
                if let Some(off) = attr_i32(e, key) {
                    cs.char_offsets[idx] = off.clamp(-128, 127) as i8;
                }
            }
            true
        }
        "BOLD" => {
            cs.bold = true;
            true
        }
        "ITALIC" => {
            cs.italic = true;
            true
        }
        "EMBOSS" => {
            cs.emboss = true;
            true
        }
        "ENGRAVE" => {
            cs.engrave = true;
            true
        }
        "SUPERSCRIPT" => {
            cs.superscript = true;
            true
        }
        "SUBSCRIPT" => {
            cs.subscript = true;
            true
        }
        "UNDERLINE" => {
            let kind = parse_hml_underline_kind(attr_str(e, "Type").as_deref());
            let shape_opt = attr_str(e, "Shape");
            let shape = match shape_opt.as_deref() {
                Some(s) if !s.trim().is_empty() => parse_hml_border_style(Some(s)),
                _ => BorderLineStyle::Solid,
            };
            let color = parse_hml_color(attr_str(e, "Color").as_deref()).unwrap_or(cs.text_color);
            if matches!(kind, UnderlineKind::None)
                || (matches!(kind, UnderlineKind::Center) && !shape.is_valid_center_underline())
            {
                cs.underline = UnderlineKind::None;
                cs.underline_shape = BorderLineStyle::None;
            } else {
                cs.underline = kind;
                cs.underline_shape = shape;
                cs.underline_color = color;
                if matches!(kind, UnderlineKind::Top) {
                    cs.overline_shape = shape;
                    cs.overline_color = color;
                }
            }
            true
        }
        "STRIKEOUT" => {
            let ty = attr_str(e, "Type").unwrap_or_default();
            let shape_str = attr_str(e, "Shape");
            let color = parse_hml_color(attr_str(e, "Color").as_deref()).unwrap_or(cs.text_color);

            let explicit_inactive = ty.eq_ignore_ascii_case("NONE")
                || shape_str.as_deref().is_some_and(|s| {
                    s.eq_ignore_ascii_case("NONE") || s.eq_ignore_ascii_case("3D")
                });

            if explicit_inactive {
                cs.strikeout = false;
                cs.strikeout_shape = BorderLineStyle::None;
            } else {
                let style = match shape_str.as_deref() {
                    Some(s) if !s.trim().is_empty() => parse_hml_border_style(Some(s)),
                    _ if !ty.trim().is_empty()
                        && !ty.eq_ignore_ascii_case("CONTINUOUS")
                        && !ty.eq_ignore_ascii_case("1") =>
                    {
                        parse_hml_border_style(Some(&ty))
                    }
                    _ => BorderLineStyle::Solid,
                };
                if style.is_valid_strikeout() {
                    cs.strikeout = true;
                    cs.strikeout_shape = style;
                    cs.strikeout_color = color;
                } else {
                    cs.strikeout = false;
                    cs.strikeout_shape = BorderLineStyle::None;
                }
            }
            true
        }
        "OUTLINE" => {
            let ot = parse_hml_outline_type(attr_str(e, "Type").as_deref());
            cs.outline_type = ot;
            cs.outline = !matches!(ot, OutlineType::None);
            true
        }
        "SHADOW" => {
            let st = parse_hml_shadow_type(attr_str(e, "Type").as_deref());
            cs.shadow_type = st;
            cs.shadow = !matches!(st, ShadowType::None);
            if let Some(c) = parse_hml_color(attr_str(e, "Color").as_deref()) {
                cs.shadow_color = c;
            }
            if let Some(ox) = attr_i8(e, "OffsetX") {
                cs.shadow_offset_x = ox;
            }
            if let Some(oy) = attr_i8(e, "OffsetY") {
                cs.shadow_offset_y = oy;
            }
            true
        }
        _ => false,
    }
}

fn insert_char_shape(cs: CharShape, doc_info: &mut DocInfo) {
    if let Some(slot) = doc_info.char_shapes.iter_mut().find(|c| c.id == cs.id) {
        *slot = cs;
    } else {
        doc_info.char_shapes.push(cs);
    }
}

// ── TABDEFLIST ──────────────────────────────────────────────────────────────

fn parse_tab_def_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "TABDEF" {
                    let td = parse_tab_def_element(reader, &e, false, out, depth + 1)?;
                    insert_tab_def(td, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "TABDEF" {
                    let td = parse_tab_def_element(reader, &e, true, out, depth + 1)?;
                    insert_tab_def(td, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "TABDEFLIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_tab_def_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<RichTabDef> {
    let default_id = out.doc_info_ext.rich_tab_defs.len() as u16;
    let mut td = RichTabDef {
        id: attr_u16(start_e, "Id").unwrap_or(default_id),
        auto_tab_left: parse_hml_bool(attr_str(start_e, "AutoTabLeft").as_deref()),
        auto_tab_right: parse_hml_bool(attr_str(start_e, "AutoTabRight").as_deref()),
        stops: Vec::new(),
        raw_data: None,
    };
    if is_empty {
        return Ok(td);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "TABITEM" {
                    td.stops.push(parse_tab_item(&e));
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "TABITEM" {
                    td.stops.push(parse_tab_item(&e));
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "TABDEF" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(td)
}

fn parse_tab_item(e: &BytesStart<'_>) -> RichTabStop {
    let position = HwpUnit::new(attr_i32(e, "Pos").unwrap_or(0));
    let align = parse_hml_tab_align(attr_str(e, "Type").as_deref());
    let leader = attr_str(e, "Leader")
        .map(|s| parse_hml_border_style(Some(&s)))
        .unwrap_or(BorderLineStyle::None);
    RichTabStop {
        position,
        align,
        leader,
    }
}

fn insert_tab_def(rtd: RichTabDef, doc_info: &mut DocInfo, ext: &mut DocInfoExt) {
    let legacy: TabDef = rtd.to_legacy();
    if let Some(slot) = doc_info.tab_defs.iter_mut().find(|t| t.id == legacy.id) {
        *slot = legacy;
    } else {
        doc_info.tab_defs.push(legacy);
    }
    if let Some(slot) = ext.rich_tab_defs.iter_mut().find(|t| t.id == rtd.id) {
        *slot = rtd;
    } else {
        ext.rich_tab_defs.push(rtd);
    }
}

// ── NUMBERINGLIST ───────────────────────────────────────────────────────────

fn parse_numbering_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "NUMBERING" {
                    let num = parse_numbering_element(reader, &e, false, out, depth + 1)?;
                    insert_numbering(num, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "NUMBERING" {
                    let num = parse_numbering_element(reader, &e, true, out, depth + 1)?;
                    insert_numbering(num, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "NUMBERINGLIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_numbering_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<RichNumberingDef> {
    let default_id = (out.doc_info_ext.rich_numberings.len() + 1) as u16;
    let mut num = RichNumberingDef {
        id: attr_u16(start_e, "Id").unwrap_or(default_id),
        start: attr_u16(start_e, "Start").unwrap_or(1),
        ..RichNumberingDef::default()
    };
    if is_empty {
        return Ok(num);
    }

    let mut next_lvl_idx = 0usize;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "PARAHEAD" {
                    let mut lvl = parse_para_head_attrs(&e, (next_lvl_idx + 1) as u8);
                    lvl.format_string =
                        read_element_text(reader, "PARAHEAD", depth + 1, out.max_depth)?;
                    let slot = usize::from(lvl.level.saturating_sub(1)).min(9);
                    num.levels[slot] = lvl;
                    next_lvl_idx = (slot + 1).min(9);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "PARAHEAD" {
                    let lvl = parse_para_head_attrs(&e, (next_lvl_idx + 1) as u8);
                    let slot = usize::from(lvl.level.saturating_sub(1)).min(9);
                    num.levels[slot] = lvl;
                    next_lvl_idx = (slot + 1).min(9);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "NUMBERING" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(num)
}

fn parse_para_head_attrs(e: &BytesStart<'_>, default_level: u8) -> NumberingLevel {
    let level = attr_u8(e, "Level").unwrap_or(default_level).clamp(1, 10);
    let align = parse_hml_numbering_align(attr_str_any(e, &["Alignment", "Align"]).as_deref());
    let use_inst_width = attr_bool(e, "UseInstWidth").unwrap_or(true);
    let auto_indent = attr_bool(e, "AutoIndent").unwrap_or(true);
    let text_offset_type = parse_hml_text_offset_type(attr_str(e, "TextOffsetType").as_deref());
    let width_adjust = HwpUnit::new(attr_i32(e, "WidthAdjust").unwrap_or(0));
    let text_distance = HwpUnit::new(attr_i32(e, "TextOffset").unwrap_or(50));
    let char_shape_id = attr_str_any(e, &["CharShape", "CharPrIDRef"])
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(NumberingLevel::INHERIT_CHAR_SHAPE);
    let num_format = parse_hml_num_format(attr_str(e, "NumFormat").as_deref());
    let start_number = attr_u32(e, "Start").unwrap_or(1);
    NumberingLevel {
        level,
        align,
        use_inst_width,
        auto_indent,
        text_offset_type,
        width_adjust,
        text_distance,
        char_shape_id,
        num_format,
        format_string: String::new(),
        start_number,
    }
}

fn insert_numbering(rnum: RichNumberingDef, doc_info: &mut DocInfo, ext: &mut DocInfoExt) {
    let legacy: NumberingDef = rnum.to_legacy();
    if let Some(slot) = doc_info.numberings.iter_mut().find(|n| n.id == legacy.id) {
        *slot = legacy;
    } else {
        doc_info.numberings.push(legacy);
    }
    if let Some(slot) = ext.rich_numberings.iter_mut().find(|n| n.id == rnum.id) {
        *slot = rnum;
    } else {
        ext.rich_numberings.push(rnum);
    }
}

// ── BULLETLIST ──────────────────────────────────────────────────────────────

fn parse_bullet_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BULLET" {
                    let b = parse_bullet_element(reader, &e, false, out, depth + 1)?;
                    insert_bullet(b, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "BULLET" {
                    let b = parse_bullet_element(reader, &e, true, out, depth + 1)?;
                    insert_bullet(b, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BULLETLIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_bullet_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<RichBulletDef> {
    let default_id = (out.doc_info_ext.rich_bullets.len() + 1) as u16;
    let bullet_char = attr_str(start_e, "Char")
        .and_then(|s| s.chars().next())
        .unwrap_or('•');
    let check_bullet_char = attr_str(start_e, "CheckedChar").and_then(|s| s.chars().next());
    let use_image = parse_hml_bool(attr_str(start_e, "UseImage").as_deref());

    let mut b = RichBulletDef {
        id: attr_u16(start_e, "Id").unwrap_or(default_id),
        head: NumberingLevel::for_level(1, "", NumberFormat::Digit),
        bullet_char,
        check_bullet_char,
        use_image,
        image_fill: None,
        raw_data: None,
    };

    if is_empty {
        return Ok(b);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARAHEAD" => {
                        let mut head = parse_para_head_attrs(&e, 1);
                        head.format_string =
                            read_element_text(reader, "PARAHEAD", depth + 1, out.max_depth)?;
                        b.head = head;
                    }
                    "IMAGE" => {
                        b.image_fill = Some(parse_image_fill_attrs(&e, ImageFillMode::Total));
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARAHEAD" => {
                        b.head = parse_para_head_attrs(&e, 1);
                    }
                    "IMAGE" => {
                        b.image_fill = Some(parse_image_fill_attrs(&e, ImageFillMode::Total));
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BULLET" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(b)
}

fn insert_bullet(rb: RichBulletDef, doc_info: &mut DocInfo, ext: &mut DocInfoExt) {
    let legacy: BulletDef = rb.to_legacy();
    if let Some(slot) = doc_info.bullets.iter_mut().find(|b| b.id == legacy.id) {
        *slot = legacy;
    } else {
        doc_info.bullets.push(legacy);
    }
    if let Some(slot) = ext.rich_bullets.iter_mut().find(|b| b.id == rb.id) {
        *slot = rb;
    } else {
        ext.rich_bullets.push(rb);
    }
}

// ── PARASHAPELIST ───────────────────────────────────────────────────────────

fn parse_para_shape_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "PARASHAPE" {
                    let ps = parse_para_shape_element(reader, &e, false, out, depth + 1)?;
                    insert_para_shape(ps, out.doc_info);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "PARASHAPE" {
                    let ps = parse_para_shape_element(reader, &e, true, out, depth + 1)?;
                    insert_para_shape(ps, out.doc_info);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PARASHAPELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_para_shape_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<ParaShape> {
    let default_id = out.doc_info.para_shapes.len() as u16;
    let id = attr_u16(start_e, "Id").unwrap_or(default_id);
    let alignment = match attr_str(start_e, "Align")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "LEFT" => Alignment::Left,
        "RIGHT" => Alignment::Right,
        "CENTER" => Alignment::Center,
        "DISTRIBUTE" => Alignment::Distribute,
        "DISTRIBUTE_SPACE" | "DISTRIBUTESPACE" | "DIVIDE" => Alignment::DistributeSpace,
        _ => Alignment::Justify,
    };
    let heading_kind = match attr_str(start_e, "HeadingType")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "OUTLINE" => HeadingKind::Outline,
        "NUMBER" => HeadingKind::Number,
        "BULLET" => HeadingKind::Bullet,
        _ => HeadingKind::None,
    };
    let break_latin_word = match attr_str(start_e, "BreakLatinWord")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "HYPHENATION" => BreakLatinWord::Hyphenation,
        "BREAKWORD" | "BREAK_WORD" => BreakLatinWord::BreakWord,
        _ => BreakLatinWord::KeepWord,
    };
    // HML `BreakNonLatinWord` is boolean ("true" = break word -> Char, "false" = keep word -> Word)
    // or string ("Char"/"KeepWord" -> Char, "Word"/"BreakWord" -> Word).
    let break_non_latin_word = match attr_str(start_e, "BreakNonLatinWord")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "TRUE" | "1" | "CHAR" | "KEEP_WORD" => BreakNonLatinWord::Char,
        "FALSE" | "0" | "WORD" | "BREAK_WORD" => BreakNonLatinWord::Word,
        _ => BreakNonLatinWord::Word,
    };
    let single_line = attr_str(start_e, "LineWrap")
        .is_some_and(|v| v.eq_ignore_ascii_case("Squeeze") || v.eq_ignore_ascii_case("SingleLine"));

    let mut ps = ParaShape {
        id,
        alignment,
        tab_def_id: attr_u16(start_e, "TabDef").unwrap_or(0),
        heading_kind,
        heading_id: attr_u16(start_e, "Heading").unwrap_or(0),
        heading_level: attr_u16(start_e, "Level").unwrap_or(0) as u8,
        widow_orphan: parse_hml_bool(attr_str(start_e, "WidowOrphan").as_deref()),
        keep_with_next: parse_hml_bool(attr_str(start_e, "KeepWithNext").as_deref()),
        keep_lines_together: parse_hml_bool(attr_str(start_e, "KeepLines").as_deref()),
        page_break_before: parse_hml_bool(attr_str(start_e, "PageBreakBefore").as_deref()),
        break_latin_word,
        break_non_latin_word,
        condense: attr_u8(start_e, "Condense").unwrap_or(0).min(75),
        auto_space_ea_en: parse_hml_bool(attr_str(start_e, "AutoSpaceEAsianEng").as_deref()),
        auto_space_ea_num: parse_hml_bool(attr_str(start_e, "AutoSpaceEAsianNum").as_deref()),
        snap_to_grid: attr_bool(start_e, "SnapToGrid").unwrap_or(true),
        font_line_height: parse_hml_bool(attr_str(start_e, "FontLineHeight").as_deref()),
        single_line,
        suppress_line_numbers: parse_hml_bool(attr_str(start_e, "SuppressLineNumbers").as_deref()),
        vertical_align: parse_hml_para_vert_align(attr_str(start_e, "VerAlign").as_deref()),
        ..ParaShape::default()
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if !apply_para_shape_child(&tag, &e, &mut ps) {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::Empty(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if !apply_para_shape_child(&tag, &e, &mut ps) {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PARASHAPE" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    ps.raw_attrs = ps.encode_hwp5_attrs();
    Ok(ps)
}

fn apply_para_shape_child(tag: &str, e: &BytesStart<'_>, ps: &mut ParaShape) -> bool {
    match tag {
        "PARAMARGIN" => {
            if let Some(v) = attr_i32(e, "Left") {
                ps.margin_left = HwpUnit::new(v);
            }
            if let Some(v) = attr_i32(e, "Right") {
                ps.margin_right = HwpUnit::new(v);
            }
            if let Some(v) = attr_i32(e, "Indent") {
                ps.indent = HwpUnit::new(v);
            }
            if let Some(v) = attr_i32(e, "Prev") {
                ps.space_before = HwpUnit::new(v);
            }
            if let Some(v) = attr_i32(e, "Next") {
                ps.space_after = HwpUnit::new(v);
            }
            if let Some(t) = attr_str(e, "LineSpacingType") {
                ps.line_spacing_kind = match t.trim().to_ascii_uppercase().as_str() {
                    "FIXED" => LineSpacingKind::Fixed,
                    "BETWEENLINES" | "BETWEEN_LINES" => LineSpacingKind::BetweenLines,
                    "ATLEAST" | "AT_LEAST" => LineSpacingKind::AtLeast,
                    _ => LineSpacingKind::Percent,
                };
            }
            if let Some(v) = attr_i32(e, "LineSpacing") {
                ps.line_spacing_value = v;
            }
            true
        }
        "PARABORDER" => {
            if let Some(id) = attr_u16(e, "BorderFill") {
                ps.border_fill_id = id;
            }
            ps.border_spacing = Margins {
                left: HwpUnit::new(
                    attr_i32(e, "OffsetLeft").unwrap_or(ps.border_spacing.left.raw()),
                ),
                right: HwpUnit::new(
                    attr_i32(e, "OffsetRight").unwrap_or(ps.border_spacing.right.raw()),
                ),
                top: HwpUnit::new(attr_i32(e, "OffsetTop").unwrap_or(ps.border_spacing.top.raw())),
                bottom: HwpUnit::new(
                    attr_i32(e, "OffsetBottom").unwrap_or(ps.border_spacing.bottom.raw()),
                ),
            };
            if let Some(c) = attr_bool(e, "Connect") {
                ps.border_connect = c;
            }
            if let Some(im) = attr_bool(e, "IgnoreMargin") {
                ps.border_ignore_margin = im;
            }
            true
        }
        _ => false,
    }
}

fn insert_para_shape(ps: ParaShape, doc_info: &mut DocInfo) {
    if let Some(slot) = doc_info.para_shapes.iter_mut().find(|p| p.id == ps.id) {
        *slot = ps;
    } else {
        doc_info.para_shapes.push(ps);
    }
}

// ── STYLELIST ───────────────────────────────────────────────────────────────

fn parse_style_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "STYLE" {
                    push_style(&e, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "STYLE" {
                    push_style(&e, out.doc_info, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "STYLELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn push_style(e: &BytesStart<'_>, doc_info: &mut DocInfo, ext: &mut DocInfoExt) {
    let id = attr_u16(e, "Id").unwrap_or(ext.rich_styles.len() as u16);
    let local_name = attr_str(e, "Name").unwrap_or_default();
    let english_name = attr_str(e, "EngName").unwrap_or_default();
    let kind = parse_hml_style_kind(attr_str(e, "Type").as_deref());
    let next_style_id = attr_u8(e, "NextStyle").unwrap_or(id as u8);
    let lang_id = attr_i16(e, "LangId").unwrap_or(1042);
    let para_shape_id = attr_u16(e, "ParaShape").unwrap_or(0);
    let char_shape_id = attr_u16(e, "CharShape").unwrap_or(0);
    let lock_form = parse_hml_bool(attr_str(e, "LockForm").as_deref());

    let rich = RichStyleDef {
        id,
        local_name,
        english_name,
        kind,
        next_style_id,
        lang_id,
        para_shape_id,
        char_shape_id,
        lock_form,
        raw_data: None,
    };
    let legacy: StyleDef = rich.to_legacy();
    doc_info.styles.push(legacy);
    ext.rich_styles.push(rich);
}

// ── MEMOSHAPELIST ───────────────────────────────────────────────────────────

fn parse_memo_shape_list(
    reader: &mut Reader<&[u8]>,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "MEMOSHAPE" {
                    push_memo_shape(&e, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "MEMOSHAPE" {
                    push_memo_shape(&e, out.doc_info_ext);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "MEMOSHAPELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn push_memo_shape(e: &BytesStart<'_>, ext: &mut DocInfoExt) {
    let default_id = ext.memo_shapes.len() as u16;
    let defaults = MemoShape::default();
    let ms = MemoShape {
        id: attr_u16(e, "Id").unwrap_or(default_id),
        width: attr_i32(e, "Width")
            .map(HwpUnit::new)
            .unwrap_or(defaults.width),
        line_type: attr_str(e, "LineType")
            .map(|s| parse_hml_border_style(Some(&s)))
            .unwrap_or(defaults.line_type),
        line_width: attr_str(e, "LineWidth")
            .map(|s| parse_hml_border_width(Some(&s)))
            .unwrap_or(defaults.line_width),
        line_color: parse_hml_color(attr_str(e, "LineColor").as_deref())
            .unwrap_or(defaults.line_color),
        fill_color: parse_hml_color(attr_str(e, "FillColor").as_deref())
            .unwrap_or(defaults.fill_color),
        active_color: parse_hml_color(attr_str(e, "ActiveColor").as_deref())
            .unwrap_or(defaults.active_color),
        memo_type: attr_u32(e, "MemoType").unwrap_or(0),
        raw_data: None,
    };
    ext.memo_shapes.push(ms);
}

// ── FORBIDDENSTRING ─────────────────────────────────────────────────────────

fn parse_forbidden_string(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let mut fc = out.doc_info_ext.forbidden_chars.take().unwrap_or_default();
    if let Some(lead) = attr_str(start_e, "Leading") {
        fc.leading_forbidden.push_str(&lead);
    }
    if let Some(follow) = attr_str(start_e, "Following") {
        fc.following_forbidden.push_str(&follow);
    }

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if tag == "FORBIDDEN" {
                        let id = attr_u16(&e, "Id").unwrap_or(0);
                        let text =
                            read_element_text(reader, "FORBIDDEN", depth + 1, out.max_depth)?;
                        // Convention: Id 0/2 = leading (line-start forbidden), Id 1/3 = following (line-end forbidden)
                        if id.is_multiple_of(2) {
                            fc.leading_forbidden.push_str(&text);
                        } else {
                            fc.following_forbidden.push_str(&text);
                        }
                    } else {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::Text(e)) => {
                    let t: &str = e.as_ref();
                    if !t.trim().is_empty() {
                        fc.leading_forbidden.push_str(t.trim());
                    }
                }
                Ok(Event::GeneralRef(e)) => {
                    if let Some(t) = crate::zip_util::resolve_xml_general_ref(&e)
                        && !t.trim().is_empty()
                    {
                        fc.leading_forbidden.push_str(t.trim());
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FORBIDDENSTRING" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    out.doc_info_ext.forbidden_chars = Some(fc);
    Ok(())
}

// ── COMPATIBLEDOCUMENT / LAYOUTCOMPATIBILITY ────────────────────────────────

fn parse_compatible_document(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut HeadOutput<'_>,
    depth: usize,
) -> Result<()> {
    let target_program = parse_hml_compat_target(attr_str(start_e, "TargetProgram").as_deref());
    let mut compat = CompatibleDocument {
        target_program,
        layout_compatibility: None,
        raw_data: None,
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if tag == "LAYOUTCOMPATIBILITY" {
                        let (lc, raw) = parse_layout_compatibility_attrs(&e);
                        compat.layout_compatibility = Some(lc);
                        compat.raw_data = Some(raw);
                    } else {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::Empty(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if tag == "LAYOUTCOMPATIBILITY" {
                        let (lc, raw) = parse_layout_compatibility_attrs(&e);
                        compat.layout_compatibility = Some(lc);
                        compat.raw_data = Some(raw);
                    } else {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "COMPATIBLEDOCUMENT" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    out.doc_info_ext.compatible_document = Some(compat);
    Ok(())
}

fn parse_layout_compatibility_attrs(e: &BytesStart<'_>) -> (LayoutCompatibility, Vec<u8>) {
    let mut lc = LayoutCompatibility::default();
    let flag = |name: &str| parse_hml_bool(attr_str(e, name).as_deref());

    // Character compatibility flags
    const CHAR_FLAGS: [&str; 12] = [
        "ApplyFontWeightToBold",
        "UseInnerUnderline",
        "FixedUnderlineWidth",
        "DoNotApplyStrikeoutWithUnderline",
        "UseLowercaseStrikeout",
        "ExtendLineheightToOffset",
        "TreatQuotationAsLatin",
        "DoNotAlignWhitespaceOnRight",
        "DoNotAdjustWordInJustify",
        "BaseCharUnitOnEAsian",
        "BaseCharUnitOfIndentOnFirstChar",
        "AdjustLineheightToFont",
    ];
    for (i, &name) in CHAR_FLAGS.iter().enumerate() {
        if flag(name) {
            lc.char_flags |= 1u32 << i;
        }
    }
    if flag("ApplyFontspaceToLatin") {
        lc.char_flags |= 1u32 << 12;
    }
    if flag("ApplyCharSpacingToCharGrid") {
        lc.char_flags |= 1u32 << 13;
    }
    if flag("DoNotApplyExtensionCharCompose") {
        lc.char_flags |= 1u32 << 14;
    }
    if flag("DoNotApplyAutoSpaceEAsianEng") {
        lc.char_flags |= 1u32 << 15;
    }
    if flag("DoNotApplyAutoSpaceEAsianNum") {
        lc.char_flags |= 1u32 << 16;
    }

    // Paragraph compatibility flags
    const PARA_FLAGS: [&str; 16] = [
        "AdjustBaselineInFixedLinespacing",
        "ApplyPrevspacingBeneathObject",
        "ApplyNextspacingOfLastPara",
        "ApplyAtLeastToPercent100Pct",
        "DoNotApplyAutoSpaceEAsianEng",
        "DoNotApplyAutoSpaceEAsianNum",
        "AdjustParaBorderfillToSpacing",
        "ConnectParaBorderfillOfEqualBorder",
        "AdjustParaBorderOffsetWithBorder",
        "ExtendLineheightToParaBorderOffset",
        "ApplyParaBorderToOutside",
        "BaseLinespacingOnLinegrid",
        "ApplyTabPosBasedOnSegment",
        "BreakTabOverLine",
        "DoNotApplyLinegridAtNoLinespacing",
        "DoNotAlignLastForbidden",
    ];
    for (i, &name) in PARA_FLAGS.iter().enumerate() {
        if flag(name) {
            lc.para_flags |= 1u32 << i;
        }
    }
    if flag("DoNotAlignLastPeriod") {
        lc.para_flags |= 1u32 << 16;
    }
    if flag("AdjustVertPosOfLine") {
        lc.para_flags |= 1u32 << 17;
    }
    if flag("AdjustMarginFromAdjustLineheight") {
        lc.para_flags |= 1u32 << 18;
    }
    if flag("DoNotApplyWhiteSpaceHeight") {
        lc.para_flags |= 1u32 << 19;
    }

    // Object compatibility flags
    const OBJ_FLAGS: [&str; 9] = [
        "AdjustBaselineOfObjectToBottom",
        "DoNotApplyVertOffsetOfForward",
        "ExtendVertLimitToPageMargins",
        "DoNotHoldAnchorOfTable",
        "DoNotFormattingAtBeneathAnchor",
        "DoNotAdjustEmptyAnchorLine",
        "OverlapBothAllowOverlap",
        "DoNotApplyShapeComment",
        "DoNotApplyImageEffect",
    ];
    for (i, &name) in OBJ_FLAGS.iter().enumerate() {
        if flag(name) {
            lc.object_flags |= 1u32 << i;
        }
    }

    // Table / column / header-footer compatibility flags
    const TBL_FLAGS: [&str; 5] = [
        "ApplyMinColumnWidthTo1mm",
        "DoNotApplyColSeparatorAtNoGap",
        "ApplyExtendHeaderFooterEachSection",
        "DoNotApplyGridInHeaderFooter",
        "DoNotApplyHeaderFooterAtNoSpace",
    ];
    for (i, &name) in TBL_FLAGS.iter().enumerate() {
        if flag(name) {
            lc.table_flags |= 1u32 << i;
        }
    }

    let raw = format!("<{}/>", e.as_ref()).into_bytes();
    (lc, raw)
}

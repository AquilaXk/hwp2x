//! Complete HWP 5.0 `DocInfo` stream parser populating both legacy [`DocInfo`]
//! (preserving 100% existing visual parity) and lossless [`DocInfoExt`] + [`DocProperties`]
//! + SHA-256 [`DocInfoSeal`].

use crate::error::Result;
use crate::model::{
    BinDataBytes, BinDataItem, BinDataType, BorderLineStyle, CharShape, CompatibleDocument,
    CompatibleTargetProgram, DocInfo, DocInfoExt, DocInfoSeal, DocProperties, FillBrush, FontFace,
    FontType, ForbiddenChar, GradientFill, GradientKind, HatchStyle, ImageEffect, ImageFill,
    ImageFillMode, LayoutCompatibility, MemoShape, NumberFormat, NumberingAlign, NumberingLevel,
    PanoseInfo, ParaShape, RawRecord, RecordSeal, RichBinDataItem, RichBorderEdge, RichBorderFill,
    RichBulletDef, RichNumberingDef, RichStyleDef, RichTabDef, RichTabStop, ScriptGroup, SolidFill,
    StyleKind, SubstFont, TabAlign, TextOffsetType, TrackChange, TrackChangeAuthor,
    TrackChangeConfig, TrackChangeKind, TrackChangeViewMode,
};
use crate::parser::hwp5::record::{
    RecordCursor, decode_utf16le, read_i16_le, read_i32_le, read_u16_le, read_u32_le,
    read_utf16le_str, tags,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;

/// Combined legacy + lossless output from parsing an HWP 5.0 `DocInfo` stream.
#[derive(Debug, Clone)]
pub struct ParsedDocInfo {
    pub doc_info: DocInfo,
    pub doc_info_ext: DocInfoExt,
    pub doc_properties: DocProperties,
    pub section_count: u16,
}

/// Backward-compatible legacy entry point returning `(DocInfo, section_count)`.
pub fn parse_doc_info(stream: &[u8]) -> Result<(DocInfo, u16)> {
    let parsed = parse_doc_info_lossless(stream)?;
    Ok((parsed.doc_info, parsed.section_count))
}

/// Parse EVERY `DocInfo` record into both legacy [`DocInfo`] and lossless [`DocInfoExt`] + [`DocProperties`].
pub fn parse_doc_info_lossless(stream: &[u8]) -> Result<ParsedDocInfo> {
    let mut info = DocInfo {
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
    let mut ext = DocInfoExt::default();
    let mut doc_properties = DocProperties::default();
    let mut section_count = 1u16;

    // 7-script font bucket counts from ID_MAPPINGS (Hangul, Latin, Hanja, Japanese, Other, Symbol, User).
    let mut font_bucket_counts: Option<[usize; 7]> = None;
    let mut face_seen_total: usize = 0;

    // Track per-tag raw payloads for per-table SHA-256 seals.
    let mut tag_raw_accum: BTreeMap<u16, Vec<u8>> = BTreeMap::new();

    for rec in RecordCursor::new(stream) {
        tag_raw_accum
            .entry(rec.tag_id)
            .or_default()
            .extend_from_slice(rec.data);

        match rec.tag_id {
            tags::DOCUMENT_PROPERTIES => {
                if let Some(props) = DocProperties::from_hwp5_bytes(rec.data) {
                    section_count = props.section_count.max(1);
                    doc_properties = props;
                } else if let Some(sc) = read_u16_le(rec.data, 0) {
                    section_count = sc.max(1);
                    doc_properties.section_count = section_count;
                    doc_properties.raw_data = Some(rec.data.to_vec());
                }
            }
            tags::ID_MAPPINGS => {
                // 15..=18 i32 counts: [0]=bin_data, [1..=7]=7 script font counts,
                // [8]=border_fill, [9]=char_shape, [10]=tab_def, [11]=numbering,
                // [12]=bullet, [13]=para_shape, [14]=style, [15]=memo_shape,
                // [16]=track_change_author, [17]=track_change.
                if rec.data.len() >= 32 {
                    let mut counts = [0usize; 7];
                    for (i, slot) in counts.iter_mut().enumerate() {
                        let raw = read_i32_le(rec.data, (1 + i) * 4).unwrap_or(0);
                        *slot = raw.max(0) as usize;
                    }
                    font_bucket_counts = Some(counts);
                }
            }
            tags::BIN_DATA => {
                // Spec Table 17: props(2B).
                // Strict 1-based DocInfo array index is the authoritative bin_data_id.
                if let Some(props) = read_u16_le(rec.data, 0) {
                    let id = (info.bin_data.len() + 1) as u16;
                    let mut rich = RichBinDataItem {
                        id,
                        storage_id: id,
                        bytes: BinDataBytes::Loaded(Vec::new()),
                        raw_data: Some(rec.data.to_vec()),
                        ..RichBinDataItem::default()
                    };
                    rich.apply_hwp5_attr(props);

                    match rich.data_type {
                        BinDataType::Link => {
                            let mut off = 2usize;
                            if let Some((abs, next)) = read_utf16le_str(rec.data, off) {
                                rich.abs_path = Some(abs);
                                off = next;
                            }
                            if let Some((rel, _)) = read_utf16le_str(rec.data, off) {
                                rich.rel_path = Some(rel);
                            }
                            info.bin_data.push(BinDataItem {
                                id,
                                name: format!("LINK{id:04X}"),
                                ext: String::new(),
                                data: Vec::new(),
                            });
                        }
                        BinDataType::Embedding | BinDataType::Storage => {
                            let storage_id = read_u16_le(rec.data, 2).unwrap_or(id);
                            let ext_str = read_utf16le_str(rec.data, 4)
                                .map(|(s, _)| s)
                                .unwrap_or_else(|| "bin".to_string());
                            let name = if ext_str.is_empty() {
                                format!("BIN{storage_id:04X}")
                            } else {
                                format!("BIN{storage_id:04X}.{ext_str}")
                            };
                            rich.storage_id = storage_id;
                            rich.extension = ext_str.clone();
                            info.bin_data.push(BinDataItem {
                                id,
                                name,
                                ext: ext_str,
                                data: Vec::new(),
                            });
                        }
                    }
                    ext.rich_bin_data.push(rich);
                }
            }
            tags::FACE_NAME => {
                if let Some(mut face) = parse_face_name_record(rec.data) {
                    let script = resolve_face_script(face_seen_total, font_bucket_counts);
                    face_seen_total += 1;

                    // Populate 7-script bucketed table with bucket-local 0-based ID.
                    let mut bucket_face = face.clone();
                    bucket_face.script = script;
                    ext.fonts_by_script.push(script, bucket_face);

                    // Populate legacy flat font list sequentially (Hangul is bucket 0, matching cs.font_ids[0]).
                    let flat_id = info.fonts.len() as u16;
                    face.id = flat_id;
                    face.script = script;
                    info.fonts.push(face);
                }
            }
            tags::BORDER_FILL => {
                let id = (info.border_fills.len() + 1) as u16;
                let rich = parse_border_fill_record(id, rec.data);
                info.border_fills.push(rich.to_legacy());
                ext.rich_border_fills.push(rich);
            }
            tags::CHAR_SHAPE => {
                let id = info.char_shapes.len() as u16;
                let cs = parse_char_shape_record(id, rec.data);
                info.char_shapes.push(cs);
            }
            tags::TAB_DEF => {
                let id = info.tab_defs.len() as u16;
                let rich = parse_tab_def_record(id, rec.data);
                info.tab_defs.push(rich.to_legacy());
                ext.rich_tab_defs.push(rich);
            }
            tags::NUMBERING => {
                let id = info.numberings.len() as u16;
                let rich = parse_numbering_record(id, rec.data);
                info.numberings.push(rich.to_legacy());
                ext.rich_numberings.push(rich);
            }
            tags::BULLET => {
                let id = info.bullets.len() as u16;
                let rich = parse_bullet_record(id, rec.data);
                info.bullets.push(rich.to_legacy());
                ext.rich_bullets.push(rich);
            }
            tags::PARA_SHAPE => {
                let id = info.para_shapes.len() as u16;
                let ps = parse_para_shape_record(id, rec.data);
                info.para_shapes.push(ps);
            }
            tags::STYLE => {
                if let Some(rich) = parse_style_record(info.styles.len() as u16, rec.data) {
                    info.styles.push(rich.to_legacy());
                    ext.rich_styles.push(rich);
                }
            }
            tags::MEMO_SHAPE => {
                let id = ext.memo_shapes.len() as u16;
                ext.memo_shapes.push(parse_memo_shape_record(id, rec.data));
            }
            tags::FORBIDDEN_CHAR => {
                ext.forbidden_chars = Some(parse_forbidden_char_record(rec.data));
            }
            tags::COMPATIBLE_DOCUMENT => {
                let target_raw = read_u32_le(rec.data, 0).unwrap_or(0);
                let compat = ext
                    .compatible_document
                    .get_or_insert_with(CompatibleDocument::default);
                compat.target_program = CompatibleTargetProgram::from_hwp5(target_raw);
                compat.raw_data = Some(rec.data.to_vec());
            }
            tags::LAYOUT_COMPATIBILITY => {
                let compat = ext
                    .compatible_document
                    .get_or_insert_with(CompatibleDocument::default);
                compat.layout_compatibility = LayoutCompatibility::from_bytes(rec.data);
            }
            tags::TRACKCHANGE => {
                let flags = read_u32_le(rec.data, 0).unwrap_or(0);
                let view_mode = match (flags >> 1) & 0x03 {
                    1 => TrackChangeViewMode::Original,
                    2 => TrackChangeViewMode::Markup,
                    _ => TrackChangeViewMode::Final,
                };
                ext.track_change_config = Some(TrackChangeConfig {
                    flags,
                    view_mode,
                    raw_data: Some(rec.data.to_vec()),
                });
            }
            tags::TRACK_CHANGE => {
                let id = ext.track_changes.len() as u32;
                ext.track_changes
                    .push(parse_track_change_record(id, rec.data));
            }
            tags::TRACK_CHANGE_AUTHOR => {
                let id = ext.track_change_authors.len() as u32;
                ext.track_change_authors
                    .push(parse_track_change_author_record(id, rec.data));
            }
            _ => {
                // Retain DOC_DATA (0x1B), reserved 0x21..=0x29, and any unknown tags verbatim.
                ext.extra_records
                    .push(RawRecord::new(rec.tag_id, rec.level, rec.data.to_vec()));
            }
        }
    }

    if info.fonts.is_empty() {
        info.fonts = DocInfo::default().fonts;
    }
    if info.char_shapes.is_empty() {
        info.char_shapes = DocInfo::default().char_shapes;
    }
    if info.para_shapes.is_empty() {
        info.para_shapes = DocInfo::default().para_shapes;
    }
    if info.border_fills.is_empty() {
        info.border_fills = DocInfo::default().border_fills;
    }

    // Seal untouched DocInfo raw stream + per-tag tables with SHA-256 digests.
    let model_bytes = serde_json::to_vec(&info).unwrap_or_default();
    let mut table_seals = BTreeMap::new();
    for (tag_id, raw_concat) in tag_raw_accum {
        table_seals.insert(tag_id, RecordSeal::create(&raw_concat, &raw_concat));
    }
    ext.raw_stream = Some(stream.to_vec());
    ext.raw_provenance = Some(DocInfoSeal {
        stream_seal: RecordSeal::create(&model_bytes, stream),
        table_seals,
    });

    Ok(ParsedDocInfo {
        doc_info: info,
        doc_info_ext: ext,
        doc_properties,
        section_count,
    })
}

/// Map sequential `FACE_NAME` index to its `ScriptGroup` bucket using `ID_MAPPINGS` counts.
fn resolve_face_script(index: usize, counts: Option<[usize; 7]>) -> ScriptGroup {
    let Some(c) = counts else {
        return ScriptGroup::Hangul;
    };
    let mut acc = 0usize;
    for (bucket_idx, &cnt) in c.iter().enumerate() {
        acc = acc.saturating_add(cnt);
        if index < acc {
            return ScriptGroup::from_index(bucket_idx).unwrap_or(ScriptGroup::User);
        }
    }
    ScriptGroup::User
}

/// Parse `FACE_NAME` (`0x13`) including alternate/subst font, 10-byte PANOSE, and default font name.
fn parse_face_name_record(data: &[u8]) -> Option<FontFace> {
    if data.len() < 3 {
        return None;
    }
    let flags = data[0];
    let (name, mut off) = read_utf16le_str(data, 1)?;
    let mut face = FontFace::new(0, name);
    face.raw_data = Some(data.to_vec());

    // Bit 7 (0x80): has alternate/substitute font (1B type + len-prefixed UTF-16LE name)
    if (flags & 0x80) != 0 && off < data.len() {
        let alt_type = FontType::from_hwp5(data[off]);
        off += 1;
        if let Some((alt_name, next)) = read_utf16le_str(data, off) {
            off = next;
            face.alt_font_type = Some(alt_type);
            face.alternate = Some(alt_name.clone());
            face.subst_font = Some(SubstFont {
                face: alt_name,
                font_type: alt_type,
                is_embedded: false,
                bin_item_id_ref: None,
            });
        }
    }

    // Bit 6 (0x40): has 10-byte PANOSE font classification
    if (flags & 0x40) != 0 && off + 10 <= data.len() {
        let mut p = [0u8; 10];
        p.copy_from_slice(&data[off..off + 10]);
        face.panose = Some(PanoseInfo::from_bytes(p));
        off += 10;
    }

    // Bit 5 (0x20): has default font name (len-prefixed UTF-16LE)
    if (flags & 0x20) != 0
        && let Some((def_name, _)) = read_utf16le_str(data, off)
    {
        face.default_name = Some(def_name);
    }

    // Bit 4..0 font type hints (0 = Unknown/Rep, 1 = TTF, 2 = HFT) if explicitly encoded
    if (flags & 0x03) != 0 {
        face.font_type = FontType::from_hwp5(flags & 0x03);
    }

    Some(face)
}

/// Decode a 6-byte interleaved HWP 5.0 border edge `(style: u8, width_idx: u8, color: u32 BGR)`.
pub(crate) fn parse_rich_border_edge(slice: &[u8]) -> RichBorderEdge {
    if slice.len() < 6 {
        return RichBorderEdge::default();
    }
    let style = BorderLineStyle::from_hwp5(slice[0]);
    let width = BorderLineStyle::width_from_hwp5_index(slice[1]);
    let color =
        ColorRef::from_hwp_bgr(u32::from_le_bytes([slice[2], slice[3], slice[4], slice[5]]));
    RichBorderEdge {
        style,
        width,
        color,
    }
}

/// Parse a complete HWP 5.0 `BORDER_FILL` (`0x14`) record.
fn parse_border_fill_record(id: u16, data: &[u8]) -> RichBorderFill {
    let mut bf = RichBorderFill {
        id,
        raw_data: Some(data.to_vec()),
        ..RichBorderFill::default()
    };
    if let Some(attr) = read_u16_le(data, 0) {
        bf.apply_hwp5_attr(attr);
    }
    if data.len() >= 26 {
        bf.left = parse_rich_border_edge(&data[2..8]);
        bf.right = parse_rich_border_edge(&data[8..14]);
        bf.top = parse_rich_border_edge(&data[14..20]);
        bf.bottom = parse_rich_border_edge(&data[20..26]);
    }
    if data.len() >= 32 {
        bf.diagonal_edge = parse_rich_border_edge(&data[26..32]);
    }
    if data.len() >= 36 {
        let (fill, _) = parse_fill_brush(data, 32);
        bf.fill = fill;
    }
    bf
}

/// Parse an HWP 5.0 `FillInfo` block starting at `off`, returning `(FillBrush, next_offset)`.
///
/// Handles Solid (0-indexed `HatchStyle` `-1`=None, `0..=5`), Gradient (`Linear|Radial|Conical|Square`
/// with multi-stop positions & `step_center`), Image (all 18 `ImageFillMode`s), composite multi-bit
/// fills, `extra_fill_attr`, and trailing undocumented per-fill `alpha: u8` bytes.
pub(crate) fn parse_fill_brush(data: &[u8], start: usize) -> (FillBrush, usize) {
    let Some(fill_type) = read_u32_le(data, start) else {
        return (FillBrush::None, start);
    };
    let mut off = start + 4;
    if fill_type == 0 {
        return (FillBrush::None, off);
    }

    let has_solid = (fill_type & FillBrush::FLAG_SOLID) != 0;
    let has_image = (fill_type & FillBrush::FLAG_IMAGE) != 0;
    let has_gradient = (fill_type & FillBrush::FLAG_GRADIENT) != 0;

    let mut solid: Option<SolidFill> = None;
    let mut gradient: Option<GradientFill> = None;
    let mut image: Option<ImageFill> = None;

    // 1. Solid Fill (12 bytes): bg_color(4) + pattern_color(4) + hatch_style(i32)
    if has_solid {
        if off + 8 <= data.len() {
            let bg_raw = read_u32_le(data, off).unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
            let pat_raw = read_u32_le(data, off + 4).unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
            let hatch_raw = if off + 12 <= data.len() {
                let h = read_i32_le(data, off + 8).unwrap_or(-1);
                off += 12;
                h
            } else {
                off += 8;
                -1
            };
            solid = Some(SolidFill {
                background_color: (bg_raw != ColorRef::TRANSPARENT_SENTINEL)
                    .then(|| ColorRef::from_hwp_bgr(bg_raw)),
                pattern_color: (pat_raw != ColorRef::TRANSPARENT_SENTINEL)
                    .then(|| ColorRef::from_hwp_bgr(pat_raw)),
                hatch_style: HatchStyle::from_hwp5_i32(hatch_raw),
                alpha: 0,
            });
        } else {
            return (FillBrush::None, data.len());
        }
    }

    // 2. Gradient Fill (Spec Table 27):
    // kind(u8) + angle(i16) + cx(i16) + cy(i16) + blur(i16) + color_count(u16)
    // + [positions: i32 * color_count if color_count > 2] + colors: u32 * color_count
    if has_gradient && off + 11 <= data.len() {
        let kind = GradientKind::from_hwp5(data[off]);
        let angle_deg = read_i16_le(data, off + 1).unwrap_or(0);
        let center_x = read_i16_le(data, off + 3).unwrap_or(50);
        let center_y = read_i16_le(data, off + 5).unwrap_or(50);
        let blur = read_u16_le(data, off + 7).unwrap_or(0);
        let color_count = usize::from(read_u16_le(data, off + 9).unwrap_or(0)).min(256);
        off += 11;

        let mut positions = Vec::new();
        if color_count > 2 {
            for _ in 0..color_count {
                if let Some(p) = read_i32_le(data, off) {
                    positions.push(p);
                    off += 4;
                } else {
                    break;
                }
            }
        }
        let mut colors = Vec::with_capacity(color_count);
        for _ in 0..color_count {
            if let Some(c) = read_u32_le(data, off) {
                colors.push(ColorRef::from_hwp_bgr(c));
                off += 4;
            } else {
                break;
            }
        }
        gradient = Some(GradientFill {
            kind,
            angle_deg,
            center_x,
            center_y,
            step: 255,
            blur,
            step_center: 50,
            colors,
            positions,
            alpha: 0,
        });
    }

    // 3. Image Fill (6 bytes): mode(u8) + brightness(i8) + contrast(i8) + effect(u8) + bin_data_id(u16)
    if has_image && off + 6 <= data.len() {
        let mode = ImageFillMode::from_hwp5(data[off]);
        let brightness = data[off + 1] as i8;
        let contrast = data[off + 2] as i8;
        let effect = ImageEffect::from_hwp5(data[off + 3]);
        let bin_data_id = read_u16_le(data, off + 4).unwrap_or(0);
        off += 6;
        image = Some(ImageFill {
            mode,
            brightness,
            contrast,
            effect,
            bin_data_id,
            alpha: 0,
        });
    }

    // 4. Extra fill attribute block (`extra_size: u32` + `extra_size` bytes).
    if let Some(extra_size) = read_u32_le(data, off) {
        off += 4;
        let esz = (extra_size as usize).min(data.len().saturating_sub(off));
        if esz >= 1
            && let Some(grad) = gradient.as_mut()
        {
            grad.step_center = data[off];
        }
        off += esz;
    }

    // 5. Undocumented trailing per-fill alpha bytes (1 byte per enabled fill bit).
    if let Some(s) = solid.as_mut()
        && off < data.len()
    {
        s.alpha = data[off];
        off += 1;
    }
    if let Some(g) = gradient.as_mut()
        && off < data.len()
    {
        g.alpha = data[off];
        off += 1;
    }
    if let Some(img) = image.as_mut()
        && off < data.len()
    {
        img.alpha = data[off];
        off += 1;
    }

    let brush = match (solid, gradient, image) {
        (Some(s), None, None) => FillBrush::Solid(s),
        (None, Some(g), None) => FillBrush::Gradient(g),
        (None, None, Some(img)) => FillBrush::Image(img),
        (None, None, None) => FillBrush::None,
        (solid, gradient, image) => FillBrush::Composite {
            solid,
            gradient,
            image,
        },
    };
    (brush, off)
}

/// Parse a complete HWP 5.0 `CHAR_SHAPE` (`0x15`) record into [`CharShape`].
fn parse_char_shape_record(id: u16, data: &[u8]) -> CharShape {
    let mut cs = CharShape {
        id,
        raw_data: Some(data.to_vec()),
        ..CharShape::default()
    };
    if data.len() >= 56 {
        for (i, slot) in cs.font_ids.iter_mut().enumerate() {
            *slot = read_u16_le(data, i * 2).unwrap_or(0);
        }
        for i in 0..7 {
            cs.ratios[i] = data[14 + i];
            cs.spacings[i] = data[21 + i] as i8;
            cs.rel_sizes[i] = data[28 + i];
            cs.char_offsets[i] = data[35 + i] as i8;
        }
        cs.ratio_percent = u16::from(cs.ratios[0]).max(10);
        cs.spacing_percent = i16::from(cs.spacings[0]);
        cs.base_size = HwpUnit::new(read_i32_le(data, 42).unwrap_or(1000));

        let attr = read_u32_le(data, 46).unwrap_or(0);
        cs.apply_hwp5_attr(attr);

        cs.shadow_offset_x = data[50] as i8;
        cs.shadow_offset_y = data[51] as i8;

        if let Some(color_raw) = read_u32_le(data, 52) {
            cs.text_color = ColorRef::from_hwp_bgr(color_raw);
        }
        if let Some(ul_raw) = read_u32_le(data, 56) {
            cs.underline_color = ColorRef::from_hwp_bgr(ul_raw);
            if matches!(cs.underline, crate::model::UnderlineKind::Top) {
                cs.overline_color = cs.underline_color;
            }
        }
        if let Some(shade_raw) = read_u32_le(data, 60)
            && shade_raw != ColorRef::TRANSPARENT_SENTINEL
        {
            cs.shade_color = Some(ColorRef::from_hwp_bgr(shade_raw));
        }
        if let Some(shadow_raw) = read_u32_le(data, 64) {
            cs.shadow_color = ColorRef::from_hwp_bgr(shadow_raw);
        }
        if let Some(bf_id) = read_u16_le(data, 68)
            && bf_id != 0
        {
            cs.border_fill_id = Some(bf_id);
        }
        if let Some(strike_raw) = read_u32_le(data, 70) {
            cs.strikeout_color = ColorRef::from_hwp_bgr(strike_raw);
        }
    }
    cs
}

/// Parse a complete HWP 5.0 `TAB_DEF` (`0x16`) record into [`RichTabDef`].
fn parse_tab_def_record(id: u16, data: &[u8]) -> RichTabDef {
    let props = read_u32_le(data, 0).unwrap_or(0);
    let count = (read_u32_le(data, 4).unwrap_or(0) as usize).min(256);
    let mut stops = Vec::with_capacity(count);
    for s_idx in 0..count {
        let off = 8 + s_idx * 8;
        if off + 8 > data.len() {
            break;
        }
        let position = HwpUnit::new(read_u32_le(data, off).unwrap_or(0) as i32);
        let align = match data[off + 4] {
            1 => TabAlign::Right,
            2 => TabAlign::Center,
            3 => TabAlign::Decimal,
            _ => TabAlign::Left,
        };
        let leader = BorderLineStyle::from_hwp5(data[off + 5]);
        stops.push(RichTabStop {
            position,
            align,
            leader,
        });
    }
    RichTabDef {
        id,
        auto_tab_left: (props & 0x01) != 0,
        auto_tab_right: (props & 0x02) != 0,
        stops,
        raw_data: Some(data.to_vec()),
    }
}

/// Parse a 12-byte HWP 5.0 `ParagraphHeadInfo` shared by `NUMBERING` and `BULLET`.
fn parse_numbering_level_head(
    level_1_based: u8,
    data: &[u8],
    off: usize,
) -> Option<NumberingLevel> {
    if off + 12 > data.len() {
        return None;
    }
    let attr = read_u32_le(data, off)?;
    let width_adjust = HwpUnit::new(i32::from(read_i16_le(data, off + 4)?));
    let text_distance = HwpUnit::new(i32::from(read_i16_le(data, off + 6)?));
    let char_shape_id = read_u32_le(data, off + 8)?;

    let align = match attr & 0x03 {
        1 => NumberingAlign::Center,
        2 => NumberingAlign::Right,
        _ => NumberingAlign::Left,
    };
    let use_inst_width = (attr & (1 << 2)) != 0;
    let auto_indent = (attr & (1 << 3)) != 0;
    let text_offset_type = if (attr & (1 << 4)) != 0 {
        TextOffsetType::HwpUnit
    } else {
        TextOffsetType::Percent
    };
    let num_format = NumberFormat::from_hwp5(((attr >> 5) & 0x1F) as u8);

    Some(NumberingLevel {
        level: level_1_based,
        align,
        use_inst_width,
        auto_indent,
        text_offset_type,
        width_adjust,
        text_distance,
        char_shape_id,
        num_format,
        format_string: String::new(),
        start_number: 1,
    })
}

/// Parse a complete 10-level HWP 5.0 `NUMBERING` (`0x17`) record.
fn parse_numbering_record(id: u16, data: &[u8]) -> RichNumberingDef {
    let mut rich = RichNumberingDef {
        id,
        raw_data: Some(data.to_vec()),
        ..RichNumberingDef::default()
    };

    let mut off = 0usize;
    let mut parsed_any = false;
    // 7 core levels
    for (lvl_idx, slot) in rich.levels.iter_mut().enumerate().take(7) {
        let Some(mut lvl) = parse_numbering_level_head((lvl_idx + 1) as u8, data, off) else {
            break;
        };
        off += 12;
        if let Some((fmt, next)) = read_utf16le_str(data, off) {
            lvl.format_string = fmt;
            off = next;
            *slot = lvl;
            parsed_any = true;
        } else {
            break;
        }
    }

    if let Some(start) = read_u16_le(data, off) {
        rich.start = start;
        off += 2;
    }

    // Optional 7 x u32 per-level start numbers (v5.0.2.5+)
    if off + 28 <= data.len() {
        for slot in rich.levels.iter_mut().take(7) {
            if let Some(s) = read_u32_le(data, off) {
                slot.start_number = s;
                off += 4;
            }
        }
    }

    // Optional 3 extended levels (levels 8..=10, v5.1+)
    let mut ext_parsed = 0usize;
    for (lvl_idx, slot) in rich.levels.iter_mut().enumerate().skip(7) {
        let Some(mut lvl) = parse_numbering_level_head((lvl_idx + 1) as u8, data, off) else {
            break;
        };
        off += 12;
        if let Some((fmt, next)) = read_utf16le_str(data, off) {
            lvl.format_string = fmt;
            off = next;
            *slot = lvl;
            ext_parsed += 1;
        } else {
            break;
        }
    }

    // Optional 3 x u32 extended level start numbers
    if ext_parsed > 0 && off + 12 <= data.len() {
        for slot in rich.levels.iter_mut().skip(7) {
            if let Some(s) = read_u32_le(data, off) {
                slot.start_number = s;
                off += 4;
            }
        }
    }

    if !parsed_any {
        // Retain defaults already populated by RichNumberingDef::default()
        rich.id = id;
    }
    rich
}

/// Parse a complete HWP 5.0 `BULLET` (`0x18`) record.
fn parse_bullet_record(id: u16, data: &[u8]) -> RichBulletDef {
    let head = parse_numbering_level_head(1, data, 0)
        .unwrap_or_else(|| NumberingLevel::for_level(1, "", NumberFormat::Digit));
    let glyph_code = read_u16_le(data, 12).unwrap_or('•' as u16);
    let bullet_char = char::from_u32(u32::from(glyph_code)).unwrap_or('•');

    let mut use_image = false;
    let mut image_fill = None;
    let mut check_bullet_char = None;

    if data.len() >= 18 {
        let img_flag = read_i32_le(data, 14).unwrap_or(0);
        use_image = img_flag != 0;
        if data.len() >= 23 && use_image {
            let brightness = data[18] as i8;
            let contrast = data[19] as i8;
            let effect = ImageEffect::from_hwp5(data[20]);
            let bin_data_id = read_u16_le(data, 21).unwrap_or(0);
            image_fill = Some(ImageFill {
                mode: ImageFillMode::Total,
                brightness,
                contrast,
                effect,
                bin_data_id,
                alpha: 0,
            });
        }
        if let Some(chk) = read_u16_le(data, 23)
            && chk != 0
        {
            check_bullet_char = char::from_u32(u32::from(chk));
        }
    }

    RichBulletDef {
        id,
        head,
        bullet_char,
        check_bullet_char,
        use_image,
        image_fill,
        raw_data: Some(data.to_vec()),
    }
}

/// Parse a complete HWP 5.0 `PARA_SHAPE` (`0x19`) record into [`ParaShape`].
fn parse_para_shape_record(id: u16, data: &[u8]) -> ParaShape {
    let mut ps = ParaShape {
        id,
        raw_data: Some(data.to_vec()),
        ..ParaShape::default()
    };
    if data.len() >= 34 {
        let attr1 = read_u32_le(data, 0).unwrap_or(0);
        // HWP 5.0 PARA_SHAPE stores margin/indent/spacing in 2x legacy units (1/14400 in),
        // matching HWPX <hp:default>; normalize to true 1x HwpUnit (1/7200 in) matching HWPX HwpUnitChar.
        ps.margin_left = HwpUnit::new(read_i32_le(data, 4).unwrap_or(0) / 2);
        ps.margin_right = HwpUnit::new(read_i32_le(data, 8).unwrap_or(0) / 2);
        ps.indent = HwpUnit::new(read_i32_le(data, 12).unwrap_or(0) / 2);
        ps.space_before = HwpUnit::new(read_i32_le(data, 16).unwrap_or(0) / 2);
        ps.space_after = HwpUnit::new(read_i32_le(data, 20).unwrap_or(0) / 2);
        let legacy_ls = read_i32_le(data, 24).unwrap_or(160);
        ps.tab_def_id = read_u16_le(data, 28).unwrap_or(0);
        ps.heading_id = read_u16_le(data, 30).unwrap_or(0);
        ps.border_fill_id = read_u16_le(data, 32).unwrap_or(0);

        if data.len() >= 42 {
            ps.border_spacing = Margins {
                left: HwpUnit::new(i32::from(read_i16_le(data, 34).unwrap_or(0))),
                right: HwpUnit::new(i32::from(read_i16_le(data, 36).unwrap_or(0))),
                top: HwpUnit::new(i32::from(read_i16_le(data, 38).unwrap_or(0))),
                bottom: HwpUnit::new(i32::from(read_i16_le(data, 40).unwrap_or(0))),
            };
        }

        let attr2 = if data.len() >= 46 {
            read_u32_le(data, 42).unwrap_or(0)
        } else {
            0
        };
        let attr3 = if data.len() >= 50 {
            read_u32_le(data, 46).unwrap_or(0)
        } else {
            0
        };
        ps.apply_hwp5_attrs(attr1, attr2, attr3);

        if data.len() >= 54 {
            ps.line_spacing_value = read_i32_le(data, 50).unwrap_or(legacy_ls);
        } else {
            ps.line_spacing_value = legacy_ls;
        }
    }
    ps
}

/// Parse a complete HWP 5.0 `STYLE` (`0x1A`) record into [`RichStyleDef`].
fn parse_style_record(id: u16, data: &[u8]) -> Option<RichStyleDef> {
    let (local_name, off) = read_utf16le_str(data, 0)?;
    let (english_name, tail) = read_utf16le_str(data, off).unwrap_or((String::new(), off));
    let kind = if data.get(tail).copied().unwrap_or(0) == 1 {
        StyleKind::Char
    } else {
        StyleKind::Para
    };
    let next_style_id = data.get(tail + 1).copied().unwrap_or(id as u8);
    let lang_id = read_i16_le(data, tail + 2).unwrap_or(1042);
    let para_shape_id = read_u16_le(data, tail + 4).unwrap_or(0);
    let char_shape_id = read_u16_le(data, tail + 6).unwrap_or(0);
    let lock_form = read_u16_le(data, tail + 8).unwrap_or(0) != 0;

    Some(RichStyleDef {
        id,
        local_name,
        english_name,
        kind,
        next_style_id,
        lang_id,
        para_shape_id,
        char_shape_id,
        lock_form,
        raw_data: Some(data.to_vec()),
    })
}

/// Parse `MEMO_SHAPE` (`0x5C` = 92) record.
fn parse_memo_shape_record(id: u16, data: &[u8]) -> MemoShape {
    let mut ms = MemoShape {
        id,
        raw_data: Some(data.to_vec()),
        ..MemoShape::default()
    };
    if data.len() >= 22 {
        ms.width = HwpUnit::new(read_u32_le(data, 0).unwrap_or(11906) as i32);
        ms.line_type = BorderLineStyle::from_hwp5(data[4]);
        ms.line_width = BorderLineStyle::width_from_hwp5_index(data[5]);
        ms.line_color = ColorRef::from_hwp_bgr(read_u32_le(data, 6).unwrap_or(0));
        ms.fill_color = ColorRef::from_hwp_bgr(read_u32_le(data, 10).unwrap_or(0x00D2_FAFF));
        ms.active_color = ColorRef::from_hwp_bgr(read_u32_le(data, 14).unwrap_or(0x008C_EBFF));
        ms.memo_type = read_u32_le(data, 18).unwrap_or(0);
    }
    ms
}

/// Parse `FORBIDDEN_CHAR` (`0x5E` = 94) record.
fn parse_forbidden_char_record(data: &[u8]) -> ForbiddenChar {
    let mut fc = ForbiddenChar {
        raw_data: Some(data.to_vec()),
        ..ForbiddenChar::default()
    };
    if let Some((lead, next)) = read_utf16le_str(data, 0) {
        fc.leading_forbidden = lead;
        if let Some((follow, _)) = read_utf16le_str(data, next) {
            fc.following_forbidden = follow;
        }
    } else if !data.is_empty() {
        // Fallback: raw UTF-16LE buffer split by NUL
        let text = decode_utf16le(data);
        let mut parts = text.split('\0');
        fc.leading_forbidden = parts.next().unwrap_or_default().to_string();
        fc.following_forbidden = parts.next().unwrap_or_default().to_string();
    }
    fc
}

/// Parse `TRACK_CHANGE` (`0x60` = 96) entry in `DocInfo`.
fn parse_track_change_record(default_id: u32, data: &[u8]) -> TrackChange {
    let mut tc = TrackChange {
        id: default_id,
        raw_data: Some(data.to_vec()),
        ..TrackChange::default()
    };
    if data.len() >= 12 {
        let kind_raw = read_u32_le(data, 0).unwrap_or(0);
        tc.kind = match kind_raw {
            1 => TrackChangeKind::Delete,
            2 | 3 => TrackChangeKind::Format,
            _ => TrackChangeKind::Insert,
        };
        tc.author_id = read_u32_le(data, 4).unwrap_or(0);
        let flags = read_u32_le(data, 8).unwrap_or(0);
        tc.hide = (flags & 0x01) != 0;
        if let Some((date_str, next)) = read_utf16le_str(data, 12) {
            tc.date = date_str;
            if let Some(cs_id) = read_u16_le(data, next)
                && cs_id != 0xFFFF
            {
                tc.char_shape_id = Some(cs_id);
            }
            if let Some(ps_id) = read_u16_le(data, next + 2)
                && ps_id != 0xFFFF
            {
                tc.para_shape_id = Some(ps_id);
            }
        }
    }
    tc
}

/// Parse `TRACK_CHANGE_AUTHOR` (`0x61` = 97) entry in `DocInfo`.
fn parse_track_change_author_record(default_id: u32, data: &[u8]) -> TrackChangeAuthor {
    let mut author = TrackChangeAuthor {
        id: default_id,
        raw_data: Some(data.to_vec()),
        ..TrackChangeAuthor::default()
    };
    if let Some((name, next)) = read_utf16le_str(data, 0) {
        author.name = name;
        if let Some(mark_flag) = read_u32_le(data, next) {
            author.mark = (mark_flag & 0x01) != 0;
        }
        if let Some(col_raw) = read_u32_le(data, next + 4)
            && col_raw != ColorRef::TRANSPARENT_SENTINEL
        {
            author.color = Some(ColorRef::from_hwp_bgr(col_raw));
        }
    }
    author
}

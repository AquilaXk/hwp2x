//! Full Lossless HWP 5.0 `DocInfo` Stream Serializer (`0x10..=0x61`).

use crate::model::{
    BinDataItem, BinDataType, BorderLineStyle, CharShape, CompatibleDocument, DocInfoExt, Document,
    DocumentLossless, FontFace, ForbiddenChar, MemoShape, NumberingLevel, ParaShape,
    RichBinDataItem, RichBorderEdge, RichBorderFill, RichBulletDef, RichNumberingDef, RichStyleDef,
    RichTabDef, ScriptGroup, TabAlign, TextOffsetType, TrackChange, TrackChangeAuthor,
    TrackChangeConfig, TrackChangeKind,
};
use crate::serializer::hwp5::shapes::encode_fill_brush;
use crate::serializer::hwp5::{tags, write_record, write_wstring};
use crate::units::ColorRef;

/// Encode the complete `DocInfo` binary stream with optional `DocInfoSeal` untouched passthrough.
pub(crate) fn encode_doc_info(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    use_seals: bool,
) -> Vec<u8> {
    // Untouched-stream sealing: emit sealed raw_stream verbatim if canonical model digest matches.
    if use_seals
        && let Some(ext) = lossless.map(|l| &l.doc_info_ext)
        && let (Some(raw_stream), Some(seal)) = (&ext.raw_stream, &ext.raw_provenance)
        && seal.stream_seal.sealed
        && let Ok(model_bytes) = serde_json::to_vec(&doc.doc_info)
        && seal.stream_seal.matches_model(&model_bytes)
    {
        return raw_stream.clone();
    }

    let mut out = Vec::new();
    let info = &doc.doc_info;
    let ext = lossless.map(|l| &l.doc_info_ext);

    // 1. DOCUMENT_PROPERTIES (0x10, 26 bytes)
    let mut doc_props = lossless
        .map(|l| l.doc_properties.clone())
        .unwrap_or_default();
    doc_props.section_count = doc.sections.len().max(1) as u16;
    write_record(
        &mut out,
        tags::DOCUMENT_PROPERTIES,
        0,
        &doc_props.to_hwp5_bytes(),
    );

    // Prepare 7-script font buckets
    let font_buckets: [Vec<FontFace>; 7] = resolve_font_buckets(info, ext);

    // Prepare rich tables (preferring DocInfoExt when populated)
    let rich_bins: Vec<RichBinDataItem> = resolve_bin_data(info, ext);
    let rich_borders: Vec<RichBorderFill> = resolve_border_fills(info, ext);
    let rich_tabs: Vec<RichTabDef> = resolve_tab_defs(info, ext);
    let rich_nums: Vec<RichNumberingDef> = resolve_numberings(info, ext);
    let rich_bullets: Vec<RichBulletDef> = resolve_bullets(info, ext);
    let rich_styles: Vec<RichStyleDef> = resolve_styles(info, ext);
    let memo_shapes: &[MemoShape] = ext.map(|e| e.memo_shapes.as_slice()).unwrap_or(&[]);
    let tc_authors: &[TrackChangeAuthor] = ext
        .map(|e| e.track_change_authors.as_slice())
        .unwrap_or(&[]);
    let track_changes: &[TrackChange] = ext.map(|e| e.track_changes.as_slice()).unwrap_or(&[]);

    // 2. ID_MAPPINGS (0x11, 72 bytes = 18 * u32)
    let mut id_map = [0u8; 72];
    let mut wr_i32 = |slot: usize, val: usize| {
        id_map[slot * 4..slot * 4 + 4].copy_from_slice(&(val as i32).to_le_bytes());
    };
    wr_i32(0, rich_bins.len());
    for (i, bucket) in font_buckets.iter().enumerate() {
        wr_i32(1 + i, bucket.len());
    }
    wr_i32(8, rich_borders.len());
    wr_i32(9, info.char_shapes.len());
    wr_i32(10, rich_tabs.len());
    wr_i32(11, rich_nums.len());
    wr_i32(12, rich_bullets.len());
    wr_i32(13, info.para_shapes.len());
    wr_i32(14, rich_styles.len());
    wr_i32(15, memo_shapes.len());
    wr_i32(16, tc_authors.len());
    wr_i32(17, track_changes.len());
    write_record(&mut out, tags::ID_MAPPINGS, 0, &id_map);

    // 3. BIN_DATA (0x12, 1-based DocInfo array indexing)
    for item in &rich_bins {
        let payload = encode_bin_data_item(item);
        write_record(&mut out, tags::BIN_DATA, 1, &payload);
    }

    // 4. FACE_NAME (0x13) across all 7 script buckets matching ID_MAPPINGS counts
    for bucket in &font_buckets {
        for face in bucket {
            let payload = encode_face_name(face);
            write_record(&mut out, tags::FACE_NAME, 1, &payload);
        }
    }

    // 5. BORDER_FILL (0x14)
    for bf in &rich_borders {
        let payload = encode_border_fill(bf);
        write_record(&mut out, tags::BORDER_FILL, 1, &payload);
    }

    // 6. CHAR_SHAPE (0x15)
    for cs in &info.char_shapes {
        let payload = encode_char_shape(cs);
        write_record(&mut out, tags::CHAR_SHAPE, 1, &payload);
    }

    // 7. TAB_DEF (0x16)
    for td in &rich_tabs {
        let payload = encode_tab_def(td);
        write_record(&mut out, tags::TAB_DEF, 1, &payload);
    }

    // 8. NUMBERING (0x17)
    for num in &rich_nums {
        let payload = encode_numbering(num);
        write_record(&mut out, tags::NUMBERING, 1, &payload);
    }

    // 9. BULLET (0x18)
    for bul in &rich_bullets {
        let payload = encode_bullet(bul);
        write_record(&mut out, tags::BULLET, 1, &payload);
    }

    // 10. PARA_SHAPE (0x19)
    for ps in &info.para_shapes {
        let payload = encode_para_shape(ps);
        write_record(&mut out, tags::PARA_SHAPE, 1, &payload);
    }

    // 11. STYLE (0x1A)
    for st in &rich_styles {
        let payload = encode_style(st);
        write_record(&mut out, tags::STYLE, 1, &payload);
    }

    // 12. MEMO_SHAPE (0x5C)
    for ms in memo_shapes {
        let payload = encode_memo_shape(ms);
        write_record(&mut out, tags::MEMO_SHAPE, 1, &payload);
    }

    // 13. TRACK_CHANGE_AUTHOR (0x61) & TRACK_CHANGE (0x60) & TRACKCHANGE_CONFIG (0x20)
    for author in tc_authors {
        let payload = encode_track_change_author(author);
        write_record(&mut out, tags::TRACK_CHANGE_AUTHOR, 1, &payload);
    }
    for tc in track_changes {
        let payload = encode_track_change(tc);
        write_record(&mut out, tags::TRACK_CHANGE, 1, &payload);
    }
    if let Some(cfg) = ext.and_then(|e| e.track_change_config.as_ref()) {
        let payload = encode_track_change_config(cfg);
        write_record(&mut out, tags::TRACKCHANGE_CONFIG, 0, &payload);
    }

    // 14. FORBIDDEN_CHAR (0x5E)
    if let Some(fc) = ext.and_then(|e| e.forbidden_chars.as_ref()) {
        let payload = encode_forbidden_char(fc);
        write_record(&mut out, tags::FORBIDDEN_CHAR, 0, &payload);
    }

    // 15. COMPATIBLE_DOCUMENT (0x1E) + LAYOUT_COMPATIBILITY (0x1F)
    if let Some(compat) = ext.and_then(|e| e.compatible_document.as_ref()) {
        encode_compatible_document(&mut out, compat);
    }

    // 16. Extra / UnknownPreservation raw records passthrough
    if let Some(e) = ext {
        for raw in &e.extra_records {
            raw.encode_to(&mut out);
        }
    }
    if let Some(l) = lossless {
        for raw in &l.preservation.raw_records {
            if raw.tag_id <= 0x29 || matches!(raw.tag_id, 0x5C | 0x5E | 0x60 | 0x61) {
                raw.encode_to(&mut out);
            }
        }
    }

    out
}

fn resolve_font_buckets(
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) -> [Vec<FontFace>; 7] {
    if let Some(e) = ext
        && e.fonts_by_script.buckets.iter().any(|b| !b.is_empty())
    {
        let mut buckets = e.fonts_by_script.buckets.clone();
        // Ensure every script bucket has at least one font if Hangul bucket is non-empty
        let fallback = if !buckets[0].is_empty() {
            buckets[0].clone()
        } else {
            info.fonts.clone()
        };
        for (idx, b) in buckets.iter_mut().enumerate() {
            if b.is_empty() && !fallback.is_empty() {
                let script = ScriptGroup::from_index(idx).unwrap_or(ScriptGroup::Hangul);
                *b = fallback
                    .iter()
                    .map(|f| {
                        let mut c = f.clone();
                        c.script = script;
                        c
                    })
                    .collect();
            }
        }
        return buckets;
    }
    let mut buckets: [Vec<FontFace>; 7] = Default::default();
    for script in ScriptGroup::ALL {
        buckets[script.index()] = info
            .fonts
            .iter()
            .map(|f| {
                let mut c = f.clone();
                c.script = script;
                c
            })
            .collect();
    }
    buckets
}

fn resolve_bin_data(
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) -> Vec<RichBinDataItem> {
    if let Some(e) = ext
        && !e.rich_bin_data.is_empty()
    {
        return e.rich_bin_data.clone();
    }
    info.bin_data
        .iter()
        .enumerate()
        .map(|(idx, item)| legacy_to_rich_bin_data(idx, item))
        .collect()
}

fn legacy_to_rich_bin_data(idx: usize, item: &BinDataItem) -> RichBinDataItem {
    let storage_id = parse_bin_storage_id(&item.name).unwrap_or_else(|| {
        if item.id > 0 {
            item.id
        } else {
            (idx + 1) as u16
        }
    });
    RichBinDataItem {
        id: if item.id > 0 {
            item.id
        } else {
            (idx + 1) as u16
        },
        data_type: BinDataType::Embedding,
        storage_id,
        extension: item.ext.clone(),
        ..RichBinDataItem::default()
    }
}

fn parse_bin_storage_id(name: &str) -> Option<u16> {
    let stem = name.split('.').next()?;
    let hex = stem
        .strip_prefix("BIN")
        .or_else(|| stem.strip_prefix("bin"))?;
    u16::from_str_radix(hex, 16).ok().filter(|&id| id > 0)
}

fn resolve_border_fills(
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) -> Vec<RichBorderFill> {
    if let Some(e) = ext
        && !e.rich_border_fills.is_empty()
    {
        return e.rich_border_fills.clone();
    }
    info.border_fills.iter().map(RichBorderFill::from).collect()
}

fn resolve_tab_defs(info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) -> Vec<RichTabDef> {
    if let Some(e) = ext
        && !e.rich_tab_defs.is_empty()
    {
        return e.rich_tab_defs.clone();
    }
    info.tab_defs.iter().map(RichTabDef::from).collect()
}

fn resolve_numberings(
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) -> Vec<RichNumberingDef> {
    if let Some(e) = ext
        && !e.rich_numberings.is_empty()
    {
        return e.rich_numberings.clone();
    }
    info.numberings.iter().map(RichNumberingDef::from).collect()
}

fn resolve_bullets(info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) -> Vec<RichBulletDef> {
    if let Some(e) = ext
        && !e.rich_bullets.is_empty()
    {
        return e.rich_bullets.clone();
    }
    info.bullets.iter().map(RichBulletDef::from).collect()
}

fn resolve_styles(info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) -> Vec<RichStyleDef> {
    if let Some(e) = ext
        && !e.rich_styles.is_empty()
    {
        return e.rich_styles.clone();
    }
    info.styles.iter().map(RichStyleDef::from).collect()
}

fn encode_bin_data_item(item: &RichBinDataItem) -> Vec<u8> {
    if let Some(raw) = &item.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&item.encode_hwp5_attr().to_le_bytes());
    match item.data_type {
        BinDataType::Link => {
            write_wstring(&mut payload, item.abs_path.as_deref().unwrap_or(""));
            write_wstring(&mut payload, item.rel_path.as_deref().unwrap_or(""));
        }
        BinDataType::Embedding | BinDataType::Storage => {
            let sid = if item.storage_id > 0 {
                item.storage_id
            } else {
                item.id.max(1)
            };
            payload.extend_from_slice(&sid.to_le_bytes());
            if matches!(item.data_type, BinDataType::Embedding) {
                write_wstring(&mut payload, &item.extension);
            }
        }
    }
    payload
}

fn encode_face_name(face: &FontFace) -> Vec<u8> {
    if let Some(raw) = &face.raw_data {
        return raw.clone();
    }
    let alt_name = face
        .subst_font
        .as_ref()
        .map(|s| s.face.as_str())
        .or(face.alternate.as_deref());
    let has_alt = alt_name.is_some_and(|s| !s.is_empty());
    let has_panose = face.panose.is_some();
    let has_default = face.default_name.as_deref().is_some_and(|s| !s.is_empty());

    let mut flags = 0u8;
    if has_alt {
        flags |= 0x80;
    }
    if has_panose {
        flags |= 0x40;
    }
    if has_default {
        flags |= 0x20;
    }

    let mut payload = Vec::with_capacity(64);
    payload.push(flags);
    write_wstring(&mut payload, &face.name);
    if has_alt {
        let alt_type = face
            .subst_font
            .as_ref()
            .map(|s| s.font_type)
            .or(face.alt_font_type)
            .unwrap_or(face.font_type);
        payload.push(alt_type.to_hwp5());
        write_wstring(&mut payload, alt_name.unwrap_or(""));
    }
    if let Some(panose) = face.panose {
        payload.extend_from_slice(&panose.to_bytes());
    }
    if has_default {
        write_wstring(&mut payload, face.default_name.as_deref().unwrap_or(""));
    }
    payload
}

fn encode_rich_border_edge(edge: &RichBorderEdge) -> [u8; 6] {
    let mut b = [0u8; 6];
    b[0] = edge.style.to_hwp5();
    b[1] = BorderLineStyle::width_to_hwp5_index(edge.width);
    b[2..6].copy_from_slice(&edge.color.to_hwp_bgr().to_le_bytes());
    b
}

pub(crate) fn encode_border_fill(bf: &RichBorderFill) -> Vec<u8> {
    if let Some(raw) = &bf.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(64);
    let attr = bf.encode_hwp5_attr();
    payload.extend_from_slice(&attr.to_le_bytes());
    // Interleaved 4 edges: (type: u8, width: u8, color: u32) x 4 in order Left, Right, Top, Bottom
    payload.extend_from_slice(&encode_rich_border_edge(&bf.left));
    payload.extend_from_slice(&encode_rich_border_edge(&bf.right));
    payload.extend_from_slice(&encode_rich_border_edge(&bf.top));
    payload.extend_from_slice(&encode_rich_border_edge(&bf.bottom));
    // Diagonal edge (6 bytes: type: u8, width: u8, color: u32)
    payload.extend_from_slice(&encode_rich_border_edge(&bf.diagonal_edge));
    // Fill info (including extra_fill_attr_size + per-fill undocumented alpha bytes)
    encode_fill_brush(&mut payload, &bf.fill);
    payload
}

pub(crate) fn encode_char_shape(cs: &CharShape) -> Vec<u8> {
    if let Some(raw) = &cs.raw_data {
        return raw.clone();
    }
    let mut b = vec![0u8; 74];
    for i in 0..7 {
        b[i * 2..i * 2 + 2].copy_from_slice(&cs.font_ids[i].to_le_bytes());
        let ratio = if cs.ratios[i] != 100 || cs.ratio_percent == 100 {
            cs.ratios[i]
        } else {
            cs.ratio_percent.min(250) as u8
        };
        let spacing = if cs.spacings[i] != 0 || cs.spacing_percent == 0 {
            cs.spacings[i]
        } else {
            cs.spacing_percent.clamp(-50, 50) as i8
        };
        b[14 + i] = ratio;
        b[21 + i] = spacing as u8;
        b[28 + i] = cs.rel_sizes[i];
        b[35 + i] = cs.char_offsets[i] as u8;
    }
    b[42..46].copy_from_slice(&cs.base_size.raw().to_le_bytes());
    // Enforces Hancom strikeout <= 12 whitelist and center-underline whitelist
    let attr = cs.encode_hwp5_attr();
    b[46..50].copy_from_slice(&attr.to_le_bytes());
    b[50] = cs.shadow_offset_x as u8;
    b[51] = cs.shadow_offset_y as u8;
    b[52..56].copy_from_slice(&cs.text_color.to_hwp_bgr().to_le_bytes());
    b[56..60].copy_from_slice(&cs.underline_color.to_hwp_bgr().to_le_bytes());
    let shade = cs
        .shade_color
        .map(ColorRef::to_hwp_bgr)
        .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
    b[60..64].copy_from_slice(&shade.to_le_bytes());
    b[64..68].copy_from_slice(&cs.shadow_color.to_hwp_bgr().to_le_bytes());
    // v5.0.2.1+ border_fill_id (2 bytes)
    b[68..70].copy_from_slice(&cs.border_fill_id.unwrap_or(0).to_le_bytes());
    // v5.0.3.0+ strikeout_color (4 bytes)
    b[70..74].copy_from_slice(&cs.strikeout_color.to_hwp_bgr().to_le_bytes());
    b
}

fn encode_tab_def(td: &RichTabDef) -> Vec<u8> {
    if let Some(raw) = &td.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(8 + td.stops.len() * 8);
    let mut props = 0u32;
    if td.auto_tab_left {
        props |= 1 << 0;
    }
    if td.auto_tab_right {
        props |= 1 << 1;
    }
    payload.extend_from_slice(&props.to_le_bytes());
    payload.extend_from_slice(&(td.stops.len() as u32).to_le_bytes());
    for s in &td.stops {
        payload.extend_from_slice(&(s.position.raw().max(0) as u32).to_le_bytes());
        let align_b: u8 = match s.align {
            TabAlign::Left => 0,
            TabAlign::Right => 1,
            TabAlign::Center => 2,
            TabAlign::Decimal => 3,
        };
        payload.push(align_b);
        payload.push(s.leader.to_hwp5());
        payload.extend_from_slice(&[0u8; 2]);
    }
    payload
}

fn encode_numbering_level_header(lvl: &NumberingLevel) -> [u8; 12] {
    let mut b = [0u8; 12];
    let mut attr = u32::from(lvl.align as u8 & 0x03);
    if lvl.use_inst_width {
        attr |= 1 << 2;
    }
    if lvl.auto_indent {
        attr |= 1 << 3;
    }
    if matches!(lvl.text_offset_type, TextOffsetType::HwpUnit) {
        attr |= 1 << 4;
    }
    attr |= u32::from(lvl.num_format.to_hwp5() & 0x0F) << 5;
    b[0..4].copy_from_slice(&attr.to_le_bytes());
    b[4..6].copy_from_slice(
        &(lvl
            .width_adjust
            .raw()
            .clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .to_le_bytes(),
    );
    b[6..8].copy_from_slice(
        &(lvl
            .text_distance
            .raw()
            .clamp(i16::MIN as i32, i16::MAX as i32) as i16)
            .to_le_bytes(),
    );
    b[8..12].copy_from_slice(&lvl.char_shape_id.to_le_bytes());
    b
}

fn encode_numbering(num: &RichNumberingDef) -> Vec<u8> {
    if let Some(raw) = &num.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(256);
    // 7 core levels
    for lvl in &num.levels[0..7] {
        payload.extend_from_slice(&encode_numbering_level_header(lvl));
        write_wstring(&mut payload, &lvl.format_string);
    }
    // Start number (u16)
    payload.extend_from_slice(&num.start.to_le_bytes());
    // 7 core start numbers (v5.0.2.5+)
    for lvl in &num.levels[0..7] {
        payload.extend_from_slice(&lvl.start_number.to_le_bytes());
    }
    // 3 extended levels (8..=10, v5.1+)
    for lvl in &num.levels[7..10] {
        payload.extend_from_slice(&encode_numbering_level_header(lvl));
        write_wstring(&mut payload, &lvl.format_string);
    }
    // 3 extended start numbers
    for lvl in &num.levels[7..10] {
        payload.extend_from_slice(&lvl.start_number.to_le_bytes());
    }
    payload
}

fn encode_bullet(bul: &RichBulletDef) -> Vec<u8> {
    if let Some(raw) = &bul.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(28);
    payload.extend_from_slice(&encode_numbering_level_header(&bul.head));
    payload.extend_from_slice(&(bul.bullet_char as u16).to_le_bytes());
    let use_img: i32 = if bul.use_image { 1 } else { 0 };
    payload.extend_from_slice(&use_img.to_le_bytes());
    if let Some(img) = &bul.image_fill {
        payload.push(img.brightness as u8);
        payload.push(img.contrast as u8);
        payload.push(img.effect.to_hwp5());
        payload.extend_from_slice(&img.bin_data_id.to_le_bytes());
    } else {
        payload.extend_from_slice(&[0u8; 5]);
    }
    let check_ch = bul.check_bullet_char.map(|c| c as u16).unwrap_or(0);
    payload.extend_from_slice(&check_ch.to_le_bytes());
    payload
}

pub(crate) fn encode_para_shape(ps: &ParaShape) -> Vec<u8> {
    if let Some(raw) = &ps.raw_data {
        return raw.clone();
    }
    let mut b = vec![0u8; 54];
    let (attr1, attr2, attr3) = ps.encode_hwp5_attrs();
    b[0..4].copy_from_slice(&attr1.to_le_bytes());
    // HWP 5.0 PARA_SHAPE stores margin/indent/spacing in 2x legacy units (1/14400 in).
    b[4..8].copy_from_slice(&ps.margin_left.raw().saturating_mul(2).to_le_bytes());
    b[8..12].copy_from_slice(&ps.margin_right.raw().saturating_mul(2).to_le_bytes());
    b[12..16].copy_from_slice(&ps.indent.raw().saturating_mul(2).to_le_bytes());
    b[16..20].copy_from_slice(&ps.space_before.raw().saturating_mul(2).to_le_bytes());
    b[20..24].copy_from_slice(&ps.space_after.raw().saturating_mul(2).to_le_bytes());
    b[24..28].copy_from_slice(&ps.line_spacing_value.to_le_bytes());
    b[28..30].copy_from_slice(&ps.tab_def_id.to_le_bytes());
    b[30..32].copy_from_slice(&ps.heading_id.to_le_bytes());
    b[32..34].copy_from_slice(&ps.border_fill_id.to_le_bytes());
    b[34..36].copy_from_slice(&(ps.border_spacing.left.raw() as i16).to_le_bytes());
    b[36..38].copy_from_slice(&(ps.border_spacing.right.raw() as i16).to_le_bytes());
    b[38..40].copy_from_slice(&(ps.border_spacing.top.raw() as i16).to_le_bytes());
    b[40..42].copy_from_slice(&(ps.border_spacing.bottom.raw() as i16).to_le_bytes());
    b[42..46].copy_from_slice(&attr2.to_le_bytes());
    b[46..50].copy_from_slice(&attr3.to_le_bytes());
    b[50..54].copy_from_slice(&ps.line_spacing_value.to_le_bytes());
    b
}

fn encode_style(st: &RichStyleDef) -> Vec<u8> {
    if let Some(raw) = &st.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(64);
    write_wstring(&mut payload, &st.local_name);
    write_wstring(&mut payload, &st.english_name);
    payload.push(st.kind as u8);
    payload.push(st.next_style_id);
    payload.extend_from_slice(&st.lang_id.to_le_bytes());
    payload.extend_from_slice(&st.para_shape_id.to_le_bytes());
    payload.extend_from_slice(&st.char_shape_id.to_le_bytes());
    payload.extend_from_slice(&u16::from(st.lock_form).to_le_bytes());
    payload
}

fn encode_memo_shape(ms: &MemoShape) -> Vec<u8> {
    if let Some(raw) = &ms.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(22);
    payload.extend_from_slice(&(ms.width.raw().max(0) as u32).to_le_bytes());
    payload.push(ms.line_type.to_hwp5());
    payload.push(BorderLineStyle::width_to_hwp5_index(ms.line_width));
    payload.extend_from_slice(&ms.line_color.to_hwp_bgr().to_le_bytes());
    payload.extend_from_slice(&ms.fill_color.to_hwp_bgr().to_le_bytes());
    payload.extend_from_slice(&ms.active_color.to_hwp_bgr().to_le_bytes());
    payload.extend_from_slice(&ms.memo_type.to_le_bytes());
    payload
}

fn encode_track_change_author(author: &TrackChangeAuthor) -> Vec<u8> {
    if let Some(raw) = &author.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&author.id.to_le_bytes());
    write_wstring(&mut payload, &author.name);
    payload.extend_from_slice(&u32::from(author.mark).to_le_bytes());
    let color = author
        .color
        .map(ColorRef::to_hwp_bgr)
        .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
    payload.extend_from_slice(&color.to_le_bytes());
    payload
}

fn encode_track_change(tc: &TrackChange) -> Vec<u8> {
    if let Some(raw) = &tc.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::new();
    payload.extend_from_slice(&tc.id.to_le_bytes());
    let kind_val: u32 = match tc.kind {
        TrackChangeKind::Insert => 0,
        TrackChangeKind::Delete => 1,
        TrackChangeKind::Format => 2,
    };
    payload.extend_from_slice(&kind_val.to_le_bytes());
    write_wstring(&mut payload, &tc.date);
    payload.extend_from_slice(&tc.author_id.to_le_bytes());
    payload.extend_from_slice(&u32::from(tc.hide).to_le_bytes());
    payload.extend_from_slice(&tc.char_shape_id.unwrap_or(0xFFFF).to_le_bytes());
    payload.extend_from_slice(&tc.para_shape_id.unwrap_or(0xFFFF).to_le_bytes());
    payload
}

fn encode_track_change_config(cfg: &TrackChangeConfig) -> Vec<u8> {
    if let Some(raw) = &cfg.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&cfg.flags.to_le_bytes());
    payload.extend_from_slice(&(cfg.view_mode as u32).to_le_bytes());
    payload
}

fn encode_forbidden_char(fc: &ForbiddenChar) -> Vec<u8> {
    if let Some(raw) = &fc.raw_data {
        return raw.clone();
    }
    let mut payload = Vec::new();
    write_wstring(&mut payload, &fc.leading_forbidden);
    write_wstring(&mut payload, &fc.following_forbidden);
    payload
}

fn encode_compatible_document(out: &mut Vec<u8>, compat: &CompatibleDocument) {
    if let Some(raw) = &compat.raw_data {
        write_record(out, tags::COMPATIBLE_DOCUMENT, 0, raw);
    } else {
        let target = compat.target_program.to_hwp5();
        write_record(out, tags::COMPATIBLE_DOCUMENT, 0, &target.to_le_bytes());
    }
    if let Some(lc) = compat.layout_compatibility {
        write_record(out, tags::LAYOUT_COMPATIBILITY, 1, &lc.to_bytes());
    }
}

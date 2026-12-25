//! HWP 5.0 Control (`CTRL_HEADER` `0x47`), `CTRL_DATA` (`0x57` `ParameterList`),
//! `MEMO_LIST` (`0x5D`), and all 30+ `CtrlID` parsers.

use crate::model::{
    ApplyPageTarget, AutoNum, AutoNumKind, BinDataItem, BookmarkControl, BorderLineStyle,
    CharOverlap, CharOverlapBorder, ColDef, ColumnDirection, ColumnType, EndnoteShape,
    FieldControl, FootnoteObject, FootnoteShape, HiddenComment, IndexMarkControl,
    LineNumberRestart, LineNumberShape, MasterPage, MasterPageTarget, MemoEntry, NewNum,
    NumberFormat, PageBorderFill, PageHidingFlags, PageNumCtrl, PageNumPos, PageNumPosition,
    Paragraph, ParameterItem, ParameterList, ParameterValue, RawRecord, RichBorderEdge,
    RichBorderFill, RichFieldControl, RichFieldKind, RichHeaderFooter, RichMasterPage, RichPageDef,
    RubyAlign, RubyPosition, RubyText, Section, SectionDef, SectionStartNumbers, TrackChangeMarker,
    TrackChangeMarkerKind, VerticalTextMode,
};
use crate::parser::hwp5::record::{
    RecordRef, decode_utf16le, read_i16_le, read_i32_le, read_u16_le, read_u32_le,
    read_utf16le_str, tags,
};
use crate::parser::hwp5::section::{consume_list_paragraphs, parse_paragraph_in_list};
use crate::units::{ColorRef, HwpUnit};

/// Maximum recursion depth for nested `ParameterList` (`PIT_SET` / `PIT_ARRAY`) parsing.
const MAX_PARAM_DEPTH: usize = 16;

/// Decode a 4-byte HWP 5.0 wire `CtrlID` (stored in little-endian `u32` order) into logical ASCII.
#[inline(always)]
pub fn decode_ctrl_id(data: &[u8]) -> [u8; 4] {
    if data.len() < 4 {
        return *b"????";
    }
    [data[3], data[2], data[1], data[0]]
}

/// Parse an HWP 5.0 `CTRL_DATA` (`0x57` = tag 87) binary `ParameterSet` into [`ParameterList`].
pub fn parse_ctrl_data(data: &[u8]) -> Option<ParameterList> {
    parse_parameter_set(data, 0, 0).map(|(list, _)| list)
}

fn parse_parameter_set(data: &[u8], start: usize, depth: usize) -> Option<(ParameterList, usize)> {
    if depth >= MAX_PARAM_DEPTH || start + 4 > data.len() {
        return None;
    }
    let set_id = read_u16_le(data, start)?;
    let raw_count = read_i16_le(data, start + 2)?;
    let count = raw_count.clamp(0, 1024) as usize;
    let mut off = start + 4;
    let mut items = Vec::with_capacity(count.min(64));

    for _ in 0..count {
        if off + 4 > data.len() {
            break;
        }
        let item_id = read_u16_le(data, off)?;
        let item_type = read_u16_le(data, off + 2)?;
        off += 4;

        let Some((value, next_off)) = parse_parameter_value(data, off, item_type, depth) else {
            break;
        };
        off = next_off;

        let name = infer_well_known_param_name(set_id, item_id);
        items.push(ParameterItem {
            item_id,
            name,
            value,
        });
    }

    Some((ParameterList { set_id, items }, off))
}

fn parse_parameter_value(
    data: &[u8],
    off: usize,
    item_type: u16,
    depth: usize,
) -> Option<(ParameterValue, usize)> {
    match item_type {
        // PIT_NULL
        0x0000 => Some((ParameterValue::Null, off)),
        // PIT_BSTR (u16 char count + UTF-16LE)
        0x0001 => {
            let (s, next) = read_utf16le_str(data, off)?;
            Some((ParameterValue::BStr(s), next))
        }
        // PIT_I1 (4-byte padded signed 8-bit)
        0x0002 => {
            let v = read_i32_le(data, off)?;
            Some((ParameterValue::Int8(v as i8), off + 4))
        }
        // PIT_I2 (4-byte padded signed 16-bit)
        0x0003 => {
            let v = read_i32_le(data, off)?;
            Some((ParameterValue::Int16(v as i16), off + 4))
        }
        // PIT_I4 / PIT_I
        0x0004 | 0x0005 => {
            let v = read_i32_le(data, off)?;
            Some((ParameterValue::Int32(v), off + 4))
        }
        // PIT_UI1
        0x0006 => {
            let v = read_u32_le(data, off)?;
            Some((ParameterValue::UInt8(v as u8), off + 4))
        }
        // PIT_UI2
        0x0007 => {
            let v = read_u32_le(data, off)?;
            Some((ParameterValue::UInt16(v as u16), off + 4))
        }
        // PIT_UI4 / PIT_UI
        0x0008 | 0x0009 => {
            let v = read_u32_le(data, off)?;
            Some((ParameterValue::UInt32(v), off + 4))
        }
        // PIT_SET (nested ParameterSet)
        0x8000 => {
            let (nested, next) = parse_parameter_set(data, off, depth + 1)?;
            Some((ParameterValue::Set(nested), next))
        }
        // PIT_ARRAY: count(i16) + item_id(u16) + count * (item_type: u16 + value) or embedded sets
        0x8001 => {
            if depth >= MAX_PARAM_DEPTH || off + 2 > data.len() {
                return None;
            }
            let cnt = read_i16_le(data, off)?.clamp(0, 256) as usize;
            let mut cur = off + 2;
            let mut elems = Vec::with_capacity(cnt);
            // Array entries carry an item_id(2B) + item_type(2B) + value.
            for _ in 0..cnt {
                if cur + 4 > data.len() {
                    break;
                }
                let _elem_id = read_u16_le(data, cur)?;
                let elem_type = read_u16_le(data, cur + 2)?;
                cur += 4;
                if let Some((v, next)) = parse_parameter_value(data, cur, elem_type, depth + 1) {
                    elems.push(v);
                    cur = next;
                } else {
                    break;
                }
            }
            Some((ParameterValue::Array(elems), cur))
        }
        // PIT_BINDATA (u16 bin_data_id)
        0x8002 => {
            let id = read_u16_le(data, off)?;
            Some((ParameterValue::UInt16(id), off + 2))
        }
        // Unknown / binary fallback: read 4-byte length if possible or bail cleanly
        _ => None,
    }
}

fn infer_well_known_param_name(set_id: u16, item_id: u16) -> Option<String> {
    match (set_id, item_id) {
        (_, 0x4000) => Some("name".to_string()),
        (_, 0x4001) => Some("command".to_string()),
        (_, 0x4002) => Some("path".to_string()),
        (_, 0x4003) => Some("category".to_string()),
        _ => None,
    }
}

/// Parse a `secd` (`SectionDef`) control subtree into both legacy [`Section`] fields and lossless [`SectionDef`].
pub fn parse_secd_subtree(
    subtree: &[RecordRef<'_>],
    section: &mut Section,
    section_def: &mut SectionDef,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) {
    let ch = subtree[0].data;
    // HWP 5.0 SectionDef CTRL_HEADER payload (Spec Table 129):
    // [0..4]: ctrl_id ("secd")
    // [4..8]: flags (u32)
    // [8..10]: column_spacing (u16)
    // [10..12]: line_grid (u16)
    // [12..14]: char_grid (u16)
    // [14..18]: default_tab_spacing (u32)
    // [18..20]: outline_numbering_id (u16)
    // [20..22]: page_start_num (u16)
    // [22..24]: picture_start_num (u16)
    // [24..26]: table_start_num (u16)
    // [26..28]: equation_start_num (u16)
    // [28..30]: optional lang_id / memo_shape_id
    if ch.len() >= 8 {
        let flags = read_u32_le(ch, 4).unwrap_or(0);
        section_def.flags = flags;
        section_def.page_hiding = PageHidingFlags::from_hwp5_bits(flags);
        if (flags & SectionDef::FLAG_TEXT_DIRECTION_VERTICAL) != 0 {
            let vmode = VerticalTextMode::VerticalRotateLatin;
            section.vertical_mode = vmode;
            section_def.text_direction = vmode;
        }
    }
    if ch.len() >= 14 {
        section_def.column_spacing = HwpUnit::new(i32::from(read_u16_le(ch, 8).unwrap_or(2268)));
        section_def.line_grid = HwpUnit::new(i32::from(read_u16_le(ch, 10).unwrap_or(0)));
        section_def.char_grid = HwpUnit::new(i32::from(read_u16_le(ch, 12).unwrap_or(0)));
    }
    if ch.len() >= 18 {
        section_def.default_tab_spacing = HwpUnit::new(read_u32_le(ch, 14).unwrap_or(8000) as i32);
    }
    if ch.len() >= 20 {
        section_def.outline_numbering_id = read_u16_le(ch, 18).unwrap_or(0);
    }
    if ch.len() >= 28 {
        section_def.start_numbers = SectionStartNumbers {
            page: read_u16_le(ch, 20).unwrap_or(0),
            picture: read_u16_le(ch, 22).unwrap_or(0),
            table: read_u16_le(ch, 24).unwrap_or(0),
            equation: read_u16_le(ch, 26).unwrap_or(0),
        };
    }
    if ch.len() >= 30 {
        section_def.memo_shape_id = read_u16_le(ch, 28).unwrap_or(0);
    }

    let mut note_shape_idx = 0usize;
    let mut page_bf_idx = 0usize;
    let mut k = 1usize;

    while k < subtree.len() {
        let rec = subtree[k];
        match rec.tag_id {
            tags::PAGE_DEF => {
                if let Some(rich_pd) = RichPageDef::from_hwp5_bytes(rec.data) {
                    section.page_def = rich_pd.page;
                    section_def.page_def = rich_pd;
                }
                k += 1;
            }
            tags::FOOTNOTE_SHAPE => {
                // First FOOTNOTE_SHAPE under secd = FootnoteShape; second = EndnoteShape.
                if note_shape_idx == 0 {
                    if let Some(fs) = FootnoteShape::from_hwp5_bytes(rec.data) {
                        section_def.footnote_shape = fs;
                    }
                } else if note_shape_idx == 1
                    && let Some(es) = EndnoteShape::from_hwp5_bytes(rec.data)
                {
                    section_def.endnote_shape = es;
                }
                note_shape_idx += 1;
                k += 1;
            }
            tags::PAGE_BORDER_FILL => {
                let target = match page_bf_idx {
                    1 => ApplyPageTarget::Even,
                    2 => ApplyPageTarget::Odd,
                    _ => ApplyPageTarget::Both,
                };
                if page_bf_idx < 3
                    && let Some(pbf) = PageBorderFill::from_hwp5_bytes(target, rec.data)
                {
                    section_def.page_border_fills[page_bf_idx] = pbf;
                }
                page_bf_idx += 1;
                k += 1;
            }
            tags::LINE_NUMBER_SHAPE => {
                if rec.data.len() >= 16 {
                    let restart_type = match read_u32_le(rec.data, 0).unwrap_or(0) {
                        1 => LineNumberRestart::RestartPage,
                        2 => LineNumberRestart::RestartSection,
                        3 => LineNumberRestart::Continuous,
                        _ => LineNumberRestart::None,
                    };
                    let count_by = read_u32_le(rec.data, 4).unwrap_or(1).max(1);
                    let distance = HwpUnit::new(read_i32_le(rec.data, 8).unwrap_or(1417));
                    let start_number = read_u32_le(rec.data, 12).unwrap_or(1);
                    section_def.line_number_shape = Some(LineNumberShape {
                        restart_type,
                        count_by,
                        distance,
                        start_number,
                    });
                }
                k += 1;
            }
            tags::LIST_HEADER => {
                // MasterPage (`바탕쪽`) list header under `secd`!
                let list_level = rec.level;
                let (paras, nk) = consume_list_paragraphs(
                    subtree,
                    k + 1,
                    list_level,
                    section.index,
                    bin_data,
                    rich_border_fills,
                );
                let mp_flags = read_u32_le(rec.data, 6).unwrap_or(0);
                let apply_to = match mp_flags & 0x03 {
                    1 => MasterPageTarget::Even,
                    2 => MasterPageTarget::Odd,
                    _ => MasterPageTarget::Both,
                };
                let overlap = (mp_flags & (1 << 2)) != 0;
                let master_front = (mp_flags & (1 << 3)) != 0;
                let text_width = HwpUnit::new(read_i32_le(rec.data, 10).unwrap_or(0));
                let text_height = HwpUnit::new(read_i32_le(rec.data, 14).unwrap_or(0));
                let rich_mp = RichMasterPage {
                    apply_to,
                    is_extension: false,
                    overlap,
                    replace_base: false,
                    master_front,
                    text_width,
                    text_height,
                    paragraphs: paras.clone(),
                    raw_list_header: Some(rec.data.to_vec()),
                };
                section.master_pages.push(MasterPage {
                    target: apply_to.to_legacy(),
                    overlap,
                    is_extension: false,
                    paragraphs: paras,
                });
                section_def.master_pages.push(rich_mp);
                k = nk;
            }
            _ => {
                section_def.extra_child_records.push(RawRecord::new(
                    rec.tag_id,
                    rec.level,
                    rec.data.to_vec(),
                ));
                k += 1;
            }
        }
    }
}

/// Parse a `cold` (`ColumnDef`) control payload into lossless [`ColDef`], including
/// unequal widths/gaps, 32768 proportional column weights, and styled separator line.
pub fn parse_cold_ctrl(data: &[u8]) -> ColDef {
    let mut col = ColDef::default();
    if data.len() < 8 {
        return col;
    }
    let props = read_u16_le(data, 4).unwrap_or(0);
    col.raw_attr = props;
    col.column_type = ColumnType::from_hwp5((props & 0x03) as u8);
    let count = ((props >> 2) & 0xFF).max(1);
    col.count = count;
    col.direction = match (props >> 10) & 0x03 {
        1 => ColumnDirection::RightToLeft,
        2 => ColumnDirection::Mirror,
        _ => ColumnDirection::LeftToRight,
    };
    let same_width = (props & (1 << 12)) != 0;
    col.same_width = same_width;
    col.gap = HwpUnit::new(i32::from(read_u16_le(data, 6).unwrap_or(2268)));

    let mut off = 8usize;
    if !same_width && count > 1 {
        // Two HWP 5.0 wire formats exist for unequal columns:
        // (a) `count` x u16 widths (old/clean-room compact)
        // (b) `count` x (width_weight: u16, gap_weight: u16) summing to 32768 (proportional pairs)
        let pair_bytes = usize::from(count) * 4;
        let single_bytes = usize::from(count) * 2;
        if off + pair_bytes + 8 <= data.len() {
            // Check whether pairs sum close to 32768 (proportional weight convention).
            let mut sum = 0u32;
            let mut weights = Vec::with_capacity(usize::from(count));
            for i in 0..usize::from(count) {
                let w = read_u16_le(data, off + i * 4).unwrap_or(0);
                let g = read_u16_le(data, off + i * 4 + 2).unwrap_or(0);
                sum = sum
                    .saturating_add(u32::from(w))
                    .saturating_add(u32::from(g));
                weights.push((w, g));
            }
            if (32_000..=33_500).contains(&sum) {
                col.proportional_weights = Some(weights);
                off += pair_bytes;
            } else {
                for i in 0..usize::from(count) {
                    let w = i32::from(read_u16_le(data, off + i * 2).unwrap_or(0));
                    col.widths.push(HwpUnit::new(w));
                    col.gaps.push(col.gap);
                }
                off += single_bytes;
            }
        } else if off + single_bytes <= data.len() {
            for i in 0..usize::from(count) {
                let w = i32::from(read_u16_le(data, off + i * 2).unwrap_or(0));
                col.widths.push(HwpUnit::new(w));
                col.gaps.push(col.gap);
            }
            off += single_bytes;
        }
    }

    // Skip 2-byte attr2 (`props2`) before separator line specification
    off = off.saturating_add(2);
    if off < data.len() {
        let style = BorderLineStyle::from_hwp5(data[off]);
        let width = data
            .get(off + 1)
            .map(|&idx| BorderLineStyle::width_from_hwp5_index(idx))
            .unwrap_or_else(|| HwpUnit::from_mm(0.12));
        let color = read_u32_le(data, off + 2)
            .map(ColorRef::from_hwp_bgr)
            .unwrap_or(ColorRef::BLACK);
        col.separator_line = RichBorderEdge {
            style,
            width,
            color,
        };
    }

    col
}

/// Parse `head` / `foot` control subtree into [`RichHeaderFooter`].
pub fn parse_header_footer_subtree(
    subtree: &[RecordRef<'_>],
    is_footer: bool,
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> RichHeaderFooter {
    let ch = subtree[0].data;
    let apply_to = match read_u32_le(ch, 4).unwrap_or(0) {
        1 => ApplyPageTarget::Even,
        2 => ApplyPageTarget::Odd,
        _ => ApplyPageTarget::Both,
    };
    let raw_ctrl_extra = (ch.len() > 8).then(|| ch[8..].to_vec());

    let mut text_width = HwpUnit::ZERO;
    let mut text_height = HwpUnit::ZERO;
    let mut list_attr = 0u32;
    let mut paragraphs = Vec::new();

    let mut k = 1usize;
    while k < subtree.len() {
        let rec = subtree[k];
        if rec.tag_id == tags::LIST_HEADER {
            list_attr = read_u32_le(rec.data, 2).unwrap_or(0);
            if rec.data.len() >= 14 {
                text_width = HwpUnit::new(read_i32_le(rec.data, 6).unwrap_or(0));
                text_height = HwpUnit::new(read_i32_le(rec.data, 10).unwrap_or(0));
            }
            let (mut ps, nk) = consume_list_paragraphs(
                subtree,
                k + 1,
                rec.level,
                section_idx,
                bin_data,
                rich_border_fills,
            );
            paragraphs.append(&mut ps);
            k = nk;
        } else if rec.tag_id == tags::PARA_HEADER {
            let (p, nk) =
                parse_paragraph_in_list(subtree, k, section_idx, bin_data, rich_border_fills);
            paragraphs.push(p);
            k = nk;
        } else {
            k += 1;
        }
    }

    RichHeaderFooter {
        is_footer,
        apply_to,
        text_width,
        text_height,
        list_attr,
        paragraphs,
        raw_ctrl_extra,
    }
}

/// Parse `fn  ` / `en  ` control subtree into [`FootnoteObject`].
pub fn parse_footnote_subtree(
    subtree: &[RecordRef<'_>],
    is_endnote: bool,
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> FootnoteObject {
    let number = read_u16_le(subtree[0].data, 4).unwrap_or(1).max(1);
    let mut paragraphs = Vec::new();
    let mut k = 1usize;
    while k < subtree.len() {
        let rec = subtree[k];
        if rec.tag_id == tags::LIST_HEADER {
            let (mut ps, nk) = consume_list_paragraphs(
                subtree,
                k + 1,
                rec.level,
                section_idx,
                bin_data,
                rich_border_fills,
            );
            paragraphs.append(&mut ps);
            k = nk;
        } else if rec.tag_id == tags::PARA_HEADER {
            let (p, nk) =
                parse_paragraph_in_list(subtree, k, section_idx, bin_data, rich_border_fills);
            paragraphs.push(p);
            k = nk;
        } else {
            k += 1;
        }
    }
    FootnoteObject {
        number,
        is_endnote,
        paragraphs,
    }
}

/// Parse `atno` (`AutoNum`) control header payload.
pub fn parse_autonum_ctrl(data: &[u8]) -> AutoNum {
    let mut an = AutoNum::default();
    if data.len() >= 10 {
        let attr = read_u32_le(data, 4).unwrap_or(0);
        an.kind = AutoNumKind::from_hwp5((attr & 0x0F) as u8);
        an.format = NumberFormat::from_hwp5(((attr >> 4) & 0xFF) as u8);
        an.superscript = (attr & (1 << 12)) != 0;
        an.assigned_number = read_u16_le(data, 8).unwrap_or(1);
        if let Some(u) = read_u16_le(data, 10)
            && u != 0
        {
            an.user_symbol = char::from_u32(u32::from(u));
        }
        if let Some(p) = read_u16_le(data, 12)
            && p != 0
            && let Some(c) = char::from_u32(u32::from(p))
        {
            an.prefix.push(c);
        }
        if let Some(s) = read_u16_le(data, 14)
            && s != 0
            && let Some(c) = char::from_u32(u32::from(s))
        {
            an.suffix.push(c);
        }
    }
    an
}

/// Parse `nwno` (`NewNum`) control header payload.
pub fn parse_newnum_ctrl(data: &[u8]) -> NewNum {
    let mut nn = NewNum::default();
    if data.len() >= 10 {
        let attr = read_u32_le(data, 4).unwrap_or(0);
        nn.kind = AutoNumKind::from_hwp5((attr & 0x0F) as u8);
        nn.number = read_u16_le(data, 8).unwrap_or(1);
    }
    nn
}

/// Parse `pgnp` (`PageNumPos`) control header payload.
pub fn parse_pagenum_pos_ctrl(data: &[u8]) -> PageNumPos {
    let mut pos = PageNumPos::default();
    if data.len() >= 8 {
        let attr = read_u32_le(data, 4).unwrap_or(0);
        pos.format = NumberFormat::from_hwp5((attr & 0xFF) as u8);
        pos.position = PageNumPosition::from_hwp5(((attr >> 8) & 0x0F) as u8);
        if let Some(sc) = read_u16_le(data, 8)
            && sc != 0
            && let Some(ch) = char::from_u32(u32::from(sc))
        {
            pos.side_char = Some(ch);
            pos.dash = ch == '-';
        }
        if let Some(u) = read_u16_le(data, 10)
            && u != 0
        {
            pos.user_symbol = char::from_u32(u32::from(u));
        }
    }
    pos
}

/// Parse `pgct` (`PageNumCtrl`) control header payload.
pub fn parse_pagenum_ctrl(data: &[u8]) -> PageNumCtrl {
    let raw = read_u32_le(data, 4).unwrap_or(0);
    let page_starts_on = match raw & 0x03 {
        1 => ApplyPageTarget::Even,
        2 => ApplyPageTarget::Odd,
        _ => ApplyPageTarget::Both,
    };
    PageNumCtrl { page_starts_on }
}

/// Parse `pghd` (`PageHiding`) control header payload.
pub fn parse_page_hiding_ctrl(data: &[u8]) -> PageHidingFlags {
    let bits = read_u32_le(data, 4).unwrap_or(0);
    PageHidingFlags::from_hwp5_bits(bits)
}

/// Parse `tcmt` (`HiddenComment`) control subtree.
pub fn parse_hidden_comment_subtree(
    subtree: &[RecordRef<'_>],
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> HiddenComment {
    let mut paragraphs = Vec::new();
    let mut k = 1usize;
    while k < subtree.len() {
        let rec = subtree[k];
        if rec.tag_id == tags::LIST_HEADER {
            let (mut ps, nk) = consume_list_paragraphs(
                subtree,
                k + 1,
                rec.level,
                section_idx,
                bin_data,
                rich_border_fills,
            );
            paragraphs.append(&mut ps);
            k = nk;
        } else if rec.tag_id == tags::PARA_HEADER {
            let (p, nk) =
                parse_paragraph_in_list(subtree, k, section_idx, bin_data, rich_border_fills);
            paragraphs.push(p);
            k = nk;
        } else {
            k += 1;
        }
    }
    HiddenComment {
        paragraphs,
        raw_data: Some(subtree[0].data.to_vec()),
    }
}

/// Parse `bokm` (`Bookmark`) control subtree (extracting name from `CTRL_DATA` `0x57` or header payload).
pub fn parse_bookmark_subtree(subtree: &[RecordRef<'_>]) -> BookmarkControl {
    for rec in &subtree[1..] {
        if rec.tag_id == tags::CTRL_DATA
            && let Some(params) = parse_ctrl_data(rec.data)
            && let Some(s) = first_bstr(&params)
        {
            return BookmarkControl { name: s };
        }
    }
    let name = read_utf16le_str(subtree[0].data, 4)
        .map(|(s, _)| s)
        .unwrap_or_default();
    BookmarkControl { name }
}

/// Parse `idxm` (`IndexMark`) control header payload.
pub fn parse_index_mark_ctrl(data: &[u8]) -> IndexMarkControl {
    let mut idx = IndexMarkControl::default();
    if let Some((first, next)) = read_utf16le_str(data, 4) {
        idx.first_key = first;
        if let Some((second, _)) = read_utf16le_str(data, next) {
            idx.second_key = second;
        }
    }
    idx
}

/// Parse `tdut` / `dut ` (`RubyText` / `Dutmal`) control header payload.
pub fn parse_ruby_dutmal_ctrl(data: &[u8]) -> RubyText {
    let mut ruby = RubyText::default();
    // [0..4]: ctrl_id, [4..8]: pos_type (u32), [8..12]: align (u32),
    // [12..]: main_text (len-prefixed UTF-16LE), ruby_text (len-prefixed UTF-16LE),
    // optional sz_ratio(u32), option(u32), style_id(u32).
    if data.len() >= 12 {
        ruby.pos_type = match read_u32_le(data, 4).unwrap_or(0) {
            1 => RubyPosition::Bottom,
            2 => RubyPosition::Center,
            _ => RubyPosition::Top,
        };
        ruby.align = match read_u32_le(data, 8).unwrap_or(3) {
            0 => RubyAlign::Justify,
            1 => RubyAlign::Left,
            2 => RubyAlign::Right,
            3 => RubyAlign::Center,
            4 => RubyAlign::Distribute,
            5 => RubyAlign::Divide,
            _ => RubyAlign::Center,
        };
        if let Some((main, next)) = read_utf16le_str(data, 12) {
            ruby.main_text = main;
            if let Some((sub, after)) = read_utf16le_str(data, next) {
                ruby.ruby_text = sub;
                if let Some(ratio) = read_u32_le(data, after)
                    && ratio > 0
                {
                    ruby.sz_ratio = ratio.min(200) as u8;
                }
                if let Some(opt) = read_u32_le(data, after + 4) {
                    ruby.option = opt;
                }
                if let Some(style) = read_u32_le(data, after + 8)
                    && style != 0xFFFF_FFFF
                {
                    ruby.style_id_ref = Some(style as u16);
                }
            }
        }
    }
    ruby
}

/// Parse `tcps` / `tcov` (`CharOverlap` / Text Compose) control header payload.
pub fn parse_char_overlap_ctrl(data: &[u8]) -> CharOverlap {
    let mut ov = CharOverlap::default();
    // [0..4]: ctrl_id, [4..6]: char_count, [6..]: UTF-16LE chars,
    // border_type(u32), inner_char_size(i32), expansion(i32), char_shape_count(u8), u32[] char_shape_ids
    if let Some((chars, mut off)) = read_utf16le_str(data, 4) {
        ov.chars = chars;
        if let Some(bt) = read_u32_le(data, off) {
            ov.border_type = match bt {
                1 => CharOverlapBorder::Circle,
                2 => CharOverlapBorder::Square,
                3 => CharOverlapBorder::Triangle,
                4 => CharOverlapBorder::Diamond,
                5 => CharOverlapBorder::InverseTriangle,
                6 => CharOverlapBorder::Pentagon,
                7 => CharOverlapBorder::Hexagon,
                _ => CharOverlapBorder::None,
            };
            off += 4;
        }
        if let Some(sz) = read_i32_le(data, off) {
            ov.inner_char_size = sz as i16;
            off += 4;
        }
        if let Some(exp) = read_i32_le(data, off) {
            ov.expansion = exp as i16;
            off += 4;
        }
        if let Some(&cnt) = data.get(off) {
            off += 1;
            for _ in 0..usize::from(cnt).min(16) {
                if let Some(cs) = read_u32_le(data, off) {
                    ov.char_shape_ids.push(cs as u16);
                    off += 4;
                } else {
                    break;
                }
            }
        }
    }
    ov
}

/// Parse inline track-change control (`tcins` / `tcdel` / `tcin` / `tcdl`).
pub fn parse_track_change_ctrl(ctrl_id: &[u8; 4], data: &[u8], pos: u32) -> TrackChangeMarker {
    let tc_id = read_u32_le(data, 4).unwrap_or(0);
    let flags = read_u32_le(data, 8).unwrap_or(0);
    let is_end = (flags & 0x01) != 0;
    let para_end = (flags & 0x02) != 0;
    let kind = match (ctrl_id, is_end) {
        (b"tcdl" | b"tcd " | b"%%*d", false) => TrackChangeMarkerKind::DeleteBegin,
        (b"tcdl" | b"tcd " | b"%%*d", true) => TrackChangeMarkerKind::DeleteEnd,
        (_, false) => TrackChangeMarkerKind::InsertBegin,
        (_, true) => TrackChangeMarkerKind::InsertEnd,
    };
    TrackChangeMarker {
        pos,
        tc_id,
        kind,
        para_end,
    }
}

/// Returns `true` if `ctrl_id` denotes any HWP 5.0 field control (starting with `%` or legacy `memo`).
pub fn is_field_ctrl_id(ctrl_id: &[u8; 4]) -> bool {
    ctrl_id[0] == b'%' || ctrl_id == b"memo"
}

/// Map all HWP 5.0 field `CtrlID`s (including aliases `%frm`, `%sum`, `%bib`, `%idx`, `memo`) to [`RichFieldKind`].
pub fn field_kind_from_ctrl_id(ctrl_id: [u8; 4]) -> RichFieldKind {
    match &ctrl_id {
        b"%frm" => RichFieldKind::Formula,
        b"%sum" => RichFieldKind::Summary,
        b"%bib" => RichFieldKind::Bibliography,
        b"%idx" => RichFieldKind::Index,
        b"memo" => RichFieldKind::Memo,
        _ => RichFieldKind::from_ctrl_id(ctrl_id),
    }
}

/// Parse a field `CTRL_HEADER` subtree (`%clk`, `%hlk`, `%dte`, `%frm`, `%%me`, etc.),
/// including attached `CTRL_DATA` (`0x57` `ParameterList`) and `MEMO_LIST` (`0x5D`) paragraphs.
pub fn parse_field_subtree(
    subtree: &[RecordRef<'_>],
    ctrl_id: [u8; 4],
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> (FieldControl, RichFieldControl, Option<MemoEntry>) {
    let data = subtree[0].data;
    let kind = field_kind_from_ctrl_id(ctrl_id);

    // HWP 5.0 Field CTRL_HEADER layout:
    // [0..4]: ctrl_id
    // [4..8]: properties (u32)
    // [8]: extra_prop (u8)
    // [9..11]: command char length (u16), followed by UTF-16LE command string
    // [after cmd]: field_id(u32), instance_id(u32), trailing 4B memo_index(u32)
    let properties = read_u32_le(data, 4).unwrap_or(0);
    let extra_properties = u32::from(data.get(8).copied().unwrap_or(0));
    let mut command = String::new();
    let mut name = String::new();
    let mut tail_off = 9usize;

    if let Some((cmd, next)) = read_utf16le_str(data, 9) {
        command = cmd;
        name = command.clone();
        tail_off = next;
    }

    let field_id = read_u32_le(data, tail_off).unwrap_or(0);
    let instance_id = read_u32_le(data, tail_off + 4).unwrap_or(0);
    let memo_index = read_u32_le(data, tail_off + 8).unwrap_or(0);

    let editable = (properties & 0x01) == 0;
    let dirty = (properties & (1 << 15)) != 0;

    let mut parameters = ParameterList::default();
    let mut memo_paragraphs: Vec<Paragraph> = Vec::new();
    let mut memo_entry: Option<MemoEntry> = None;

    let mut k = 1usize;
    while k < subtree.len() {
        let rec = subtree[k];
        match rec.tag_id {
            tags::CTRL_DATA => {
                if let Some(params) = parse_ctrl_data(rec.data) {
                    if let Some(n) = params.get_str("name").or_else(|| {
                        if let Some(ParameterValue::BStr(s)) = params.get_by_id(0x4000) {
                            Some(s.as_str())
                        } else {
                            None
                        }
                    }) && !n.is_empty()
                    {
                        name = n.trim_end().to_string();
                    }
                    parameters = params;
                }
                k += 1;
            }
            tags::MEMO_LIST => {
                // MEMO_LIST (`0x5D` = tag 93): memo_index(u32) followed by LIST_HEADER + paragraphs
                let m_num = read_u32_le(rec.data, 0).unwrap_or(memo_index);
                let memo_level = rec.level;
                let (mut ps, nk) = consume_list_paragraphs(
                    subtree,
                    k + 1,
                    memo_level,
                    section_idx,
                    bin_data,
                    rich_border_fills,
                );
                if ps.is_empty()
                    && k + 1 < subtree.len()
                    && subtree[k + 1].tag_id == tags::LIST_HEADER
                {
                    let lh_level = subtree[k + 1].level;
                    let (mut lps, nk2) = consume_list_paragraphs(
                        subtree,
                        k + 2,
                        lh_level,
                        section_idx,
                        bin_data,
                        rich_border_fills,
                    );
                    ps.append(&mut lps);
                    k = nk2;
                } else {
                    k = nk;
                }
                memo_paragraphs.extend(ps.clone());
                memo_entry = Some(MemoEntry {
                    memo_shape_id: 0,
                    author: parameters.get_str("author").unwrap_or_default().to_string(),
                    timestamp: parameters.get_str("date").unwrap_or_default().to_string(),
                    number: m_num,
                    paragraphs: ps,
                    raw_data: Some(rec.data.to_vec()),
                });
            }
            tags::LIST_HEADER if matches!(kind, RichFieldKind::Memo) => {
                let (mut ps, nk) = consume_list_paragraphs(
                    subtree,
                    k + 1,
                    rec.level,
                    section_idx,
                    bin_data,
                    rich_border_fills,
                );
                memo_paragraphs.append(&mut ps);
                k = nk;
            }
            _ => {
                k += 1;
            }
        }
    }

    let mut instruction = String::new();
    if matches!(kind, RichFieldKind::ClickHere) && !command.is_empty() {
        instruction = command.trim().to_string();
    }

    // If memo field had paragraphs via LIST_HEADER directly, build MemoEntry too.
    if memo_entry.is_none() && matches!(kind, RichFieldKind::Memo) && !memo_paragraphs.is_empty() {
        memo_entry = Some(MemoEntry {
            memo_shape_id: 0,
            author: String::new(),
            timestamp: String::new(),
            number: memo_index,
            paragraphs: memo_paragraphs.clone(),
            raw_data: None,
        });
    }

    let rich = RichFieldControl {
        kind,
        name: name.clone(),
        command: command.clone(),
        instruction: instruction.clone(),
        text: String::new(),
        properties,
        extra_properties,
        field_id,
        ctrl_id,
        instance_id,
        memo_index,
        editable,
        dirty,
        guide_residue: false,
        parameters,
        memo_paragraphs,
        raw_parameters_xml: None,
    };

    let legacy = FieldControl {
        kind: rich.kind.to_legacy_kind(),
        name,
        command,
        instruction,
        text: String::new(),
    };

    (legacy, rich, memo_entry)
}

fn first_bstr(params: &ParameterList) -> Option<String> {
    for item in &params.items {
        if let ParameterValue::BStr(s) = &item.value
            && !s.is_empty()
        {
            return Some(s.clone());
        }
    }
    None
}

/// Extract UTF-16LE string from raw bytes stopping at first NUL, useful for control tail fields.
#[allow(dead_code)]
pub(crate) fn decode_utf16le_nul(bytes: &[u8]) -> String {
    decode_utf16le(bytes).trim_end_matches('\0').to_string()
}

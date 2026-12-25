//! HWP 5.0 BodyText / Section stream parser producing both legacy [`Section`]
//! (100% backward compatible) and lossless [`SectionDef`] + per-paragraph [`ParagraphExt`]
//! + [`RichTable`] map + SHA-256 [`SectionSeal`].

use crate::error::Result;
use crate::model::{
    BinDataItem, FieldControl, FieldRange, InlineControl, LineSeg, OrphanFieldEnd, Paragraph,
    ParagraphExt, RangeTag, RawRecord, RecordSeal, RichBorderFill, RichFieldControl,
    RichInlineControl, RichTable, Run, Section, SectionDef, SectionSeal, TabExtendedPayload,
    TextWrapMode, TitleMark, UnknownControl,
};
use crate::parser::hwp5::controls::{
    self, decode_ctrl_id, is_field_ctrl_id, parse_autonum_ctrl, parse_bookmark_subtree,
    parse_char_overlap_ctrl, parse_cold_ctrl, parse_ctrl_data, parse_field_subtree,
    parse_footnote_subtree, parse_header_footer_subtree, parse_hidden_comment_subtree,
    parse_index_mark_ctrl, parse_newnum_ctrl, parse_page_hiding_ctrl, parse_pagenum_ctrl,
    parse_pagenum_pos_ctrl, parse_ruby_dutmal_ctrl, parse_secd_subtree, parse_track_change_ctrl,
};
use crate::parser::hwp5::record::{
    RecordCursor, RecordRef, decode_utf16le_into, find_next_ctrl_utf16le_bytes, read_i32_le,
    read_u16_le, read_u32_le, tags,
};
use crate::parser::hwp5::shapes::{
    parse_equation_subtree, parse_form_subtree, parse_gso_subtree, parse_video_subtree,
};
use crate::parser::hwp5::table::parse_table_subtree_lossless;
use crate::units::HwpUnit;
use std::collections::BTreeMap;

/// HWP 5.0 `SectionDef` flags bit 2 (`0x0004`): hide master page on first page.
pub const SECTION_FLAG_HIDE_MASTER_PAGE: u32 = 1 << 2;

/// Returns whether a `SectionDef` flags word hides master pages on the first page (bit 2, NOT bit 10).
#[inline(always)]
pub const fn section_def_hides_master_page(flags: u32) -> bool {
    (flags & SECTION_FLAG_HIDE_MASTER_PAGE) != 0
}

/// Decode HWP 5.0 `CommonObjAttr` text-wrap bits (`bits 21..=23`) per empirical Hancom erratum:
/// `0 = Square`, `1 = TopAndBottom`, `2 = BehindText`, `3 = InFrontOfText`.
#[inline(always)]
pub const fn decode_common_obj_wrap(obj_props: u32) -> TextWrapMode {
    match (obj_props >> 21) & 0x07 {
        0 => TextWrapMode::Square,
        1 => TextWrapMode::TopAndBottom,
        2 => TextWrapMode::BehindText,
        3 => TextWrapMode::InFrontOfText,
        4 => TextWrapMode::Tight,
        5 => TextWrapMode::Through,
        _ => TextWrapMode::TopAndBottom,
    }
}

/// Encode `TextWrapMode` into HWP 5.0 `CommonObjAttr` bits `21..=23`.
#[inline(always)]
pub const fn encode_common_obj_wrap(wrap: TextWrapMode) -> u32 {
    match wrap {
        TextWrapMode::Square | TextWrapMode::Tight | TextWrapMode::Through => 0,
        TextWrapMode::TopAndBottom => 1,
        TextWrapMode::BehindText => 2,
        TextWrapMode::InFrontOfText => 3,
    }
}

/// Complete legacy + lossless output from parsing one HWP 5.0 section stream.
#[derive(Debug, Clone)]
pub struct ParsedSection {
    pub section: Section,
    pub section_def: SectionDef,
    pub paragraph_exts: BTreeMap<usize, ParagraphExt>,
    pub rich_tables: BTreeMap<u32, RichTable>,
}

/// Backward-compatible legacy section parser (no BinData attached).
pub fn parse_section(index: usize, stream: &[u8]) -> Result<Section> {
    parse_section_with_bin_data(index, stream, &[])
}

/// Backward-compatible legacy section parser with BinData table.
pub fn parse_section_with_bin_data(
    index: usize,
    stream: &[u8],
    bin_data: &[BinDataItem],
) -> Result<Section> {
    let mut next_table_id = 0u32;
    let parsed = parse_section_lossless(index, stream, bin_data, &[], &mut next_table_id)?;
    Ok(parsed.section)
}

/// Full lossless section parser producing legacy [`Section`], rich [`SectionDef`],
/// per-paragraph [`ParagraphExt`], [`RichTable`] registry, and SHA-256 [`SectionSeal`].
pub fn parse_section_lossless(
    index: usize,
    stream: &[u8],
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
    next_table_id: &mut u32,
) -> Result<ParsedSection> {
    let records: Vec<RecordRef<'_>> = RecordCursor::new(stream).collect();
    let mut section = Section::new(index);
    let mut section_def = SectionDef::default();
    let mut paragraph_exts: BTreeMap<usize, ParagraphExt> = BTreeMap::new();
    let mut rich_tables: BTreeMap<u32, RichTable> = BTreeMap::new();
    let mut paragraph_seals: BTreeMap<usize, RecordSeal> = BTreeMap::new();

    let mut cursor = 0usize;
    while cursor < records.len() {
        let rec = records[cursor];
        if rec.tag_id == tags::PARA_HEADER && rec.level == 0 {
            let p_idx = section.paragraphs.len();
            let (para, p_ext, next_cursor) = parse_paragraph_lossless(
                &records,
                cursor,
                &mut section,
                &mut section_def,
                bin_data,
                rich_border_fills,
                &mut rich_tables,
                next_table_id,
            );
            // Seal per-paragraph model bytes vs raw record payloads.
            let mut raw_para_bytes = Vec::new();
            for r in &records[cursor..next_cursor] {
                raw_para_bytes.extend_from_slice(r.data);
            }
            let model_para_bytes = serde_json::to_vec(&para).unwrap_or_default();
            paragraph_seals.insert(
                p_idx,
                RecordSeal::create(&model_para_bytes, &raw_para_bytes),
            );

            section.paragraphs.push(para);
            paragraph_exts.insert(p_idx, p_ext);
            cursor = next_cursor;
        } else {
            section_def.extra_child_records.push(RawRecord::new(
                rec.tag_id,
                rec.level,
                rec.data.to_vec(),
            ));
            cursor += 1;
        }
    }

    // Lenient recovery: if a truncated/quirky stream had no level-0 PARA_HEADER,
    // recover any orphan PARA_TEXT records rather than returning an empty section.
    if section.paragraphs.is_empty() {
        for rec in &records {
            if rec.tag_id == tags::PARA_TEXT && !rec.data.is_empty() {
                let mut ext = ParagraphExt::default();
                let runs = build_runs(rec.data, &[], Vec::new(), Vec::new(), &mut ext);
                if !runs.is_empty() {
                    let p_idx = section.paragraphs.len();
                    section.paragraphs.push(Paragraph {
                        runs,
                        ..Paragraph::default()
                    });
                    paragraph_exts.insert(p_idx, ext);
                }
            }
        }
    }

    if section.paragraphs.is_empty() {
        section.paragraphs.push(Paragraph::default());
    }

    let model_sec_bytes = serde_json::to_vec(&section).unwrap_or_default();
    section_def.raw_stream = Some(stream.to_vec());
    section_def.raw_provenance = Some(SectionSeal {
        stream_seal: RecordSeal::create(&model_sec_bytes, stream),
        paragraph_seals,
    });

    Ok(ParsedSection {
        section,
        section_def,
        paragraph_exts,
        rich_tables,
    })
}

/// Helper used by `controls.rs`, `shapes.rs`, and `table.rs` to parse a single paragraph inside a nested list.
pub(crate) fn parse_paragraph_in_list(
    records: &[RecordRef<'_>],
    start: usize,
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> (Paragraph, usize) {
    let mut dummy_sec = Section::new(section_idx);
    let mut dummy_def = SectionDef::default();
    let mut dummy_tables = BTreeMap::new();
    let mut dummy_id = 0u32;
    let (p, _, next_k) = parse_paragraph_lossless(
        records,
        start,
        &mut dummy_sec,
        &mut dummy_def,
        bin_data,
        rich_border_fills,
        &mut dummy_tables,
        &mut dummy_id,
    );
    (p, next_k)
}

/// Consume all paragraphs owned by a `LIST_HEADER` at `list_level`.
///
/// Real Hancom HWP 5.0 writers emit `PARA_HEADER` at `level == list_level` (sibling to
/// `LIST_HEADER`), whereas some clean-room writers emit `PARA_HEADER` at `list_level + 1`.
/// Supporting both ensures nested tables, pictures, fields, and textbox contents are
/// preserved identically across real Hancom files and clean-room round-trips.
pub(crate) fn consume_list_paragraphs(
    subtree: &[RecordRef<'_>],
    start: usize,
    list_level: u16,
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> (Vec<Paragraph>, usize) {
    let mut paras = Vec::new();
    let mut k = start;
    while k < subtree.len() {
        let rec = subtree[k];
        if rec.level < list_level {
            break;
        }
        if rec.level == list_level && rec.tag_id != tags::PARA_HEADER {
            break;
        }
        if rec.tag_id == tags::PARA_HEADER
            && (rec.level == list_level || rec.level == list_level + 1)
        {
            let (p, nk) =
                parse_paragraph_in_list(subtree, k, section_idx, bin_data, rich_border_fills);
            paras.push(p);
            k = nk;
        } else {
            k += 1;
        }
    }
    (paras, k)
}

#[allow(clippy::too_many_arguments)]
fn parse_paragraph_lossless(
    records: &[RecordRef<'_>],
    start: usize,
    section: &mut Section,
    section_def: &mut SectionDef,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
    rich_tables: &mut BTreeMap<u32, RichTable>,
    next_table_id: &mut u32,
) -> (Paragraph, ParagraphExt, usize) {
    let header_rec = records[start];
    let base_level = header_rec.level;
    let mut para = Paragraph::default();
    let mut ext = ParagraphExt::default();

    if header_rec.data.len() >= 4 {
        let wire_count = read_u32_le(header_rec.data, 0).unwrap_or(0);
        let (_, is_last) = ParagraphExt::decode_char_count(wire_count);
        ext.char_count_msb = is_last;
    }
    if header_rec.data.len() >= 12 {
        para.para_shape_id = read_u16_le(header_rec.data, 8).unwrap_or(0);
        para.style_id = u16::from(header_rec.data[10]);
        let break_flags = header_rec.data[11];
        ext.column_break_mask = break_flags;
        para.page_break = (break_flags & ParagraphExt::BREAK_PAGE) != 0;
        para.column_break = (break_flags & ParagraphExt::BREAK_COLUMN) != 0;
        if let Some(inst) = read_u32_le(header_rec.data, 18) {
            para.id = inst;
        }
    }
    if header_rec.data.len() >= 24 {
        ext.is_merged_by_track = read_u16_le(header_rec.data, 22).unwrap_or(0);
    }
    if header_rec.data.len() > 24 {
        ext.raw_header_extra = Some(header_rec.data[24..].to_vec());
    }

    let mut raw_text_bytes: &[u8] = &[];
    let mut char_shape_runs: Vec<(usize, u16)> = Vec::new();
    let mut inline_controls: Vec<InlineControl> = Vec::new();
    let mut pending_rich_fields: Vec<RichFieldControl> = Vec::new();

    let mut i = start + 1;
    while i < records.len() {
        let rec = records[i];
        if rec.level <= base_level {
            break;
        }
        if rec.level == base_level + 1 {
            match rec.tag_id {
                tags::PARA_TEXT => {
                    raw_text_bytes = rec.data;
                    i += 1;
                    continue;
                }
                tags::PARA_CHAR_SHAPE => {
                    let mut off = 0;
                    while off + 8 <= rec.data.len() {
                        let pos = read_u32_le(rec.data, off).unwrap_or(0) as usize;
                        let csid = read_u32_le(rec.data, off + 4).unwrap_or(0) as u16;
                        char_shape_runs.push((pos, csid));
                        off += 8;
                    }
                    i += 1;
                    continue;
                }
                tags::PARA_LINE_SEG => {
                    let mut off = 0;
                    while off + 36 <= rec.data.len() {
                        para.line_segs.push(LineSeg {
                            text_start_pos: read_u32_le(rec.data, off).unwrap_or(0),
                            vpos: HwpUnit::new(read_i32_le(rec.data, off + 4).unwrap_or(0)),
                            line_height: HwpUnit::new(read_i32_le(rec.data, off + 8).unwrap_or(0)),
                            text_height: HwpUnit::new(read_i32_le(rec.data, off + 12).unwrap_or(0)),
                            baseline_distance: HwpUnit::new(
                                read_i32_le(rec.data, off + 16).unwrap_or(0),
                            ),
                            line_spacing: HwpUnit::new(
                                read_i32_le(rec.data, off + 20).unwrap_or(0),
                            ),
                            column_start_x: HwpUnit::new(
                                read_i32_le(rec.data, off + 24).unwrap_or(0),
                            ),
                            segment_width: HwpUnit::new(
                                read_i32_le(rec.data, off + 28).unwrap_or(0),
                            ),
                            flags: read_u32_le(rec.data, off + 32).unwrap_or(0),
                        });
                        off += 36;
                    }
                    i += 1;
                    continue;
                }
                tags::PARA_RANGE_TAG => {
                    let mut off = 0;
                    while off + 12 <= rec.data.len() {
                        if let Some(rt) = RangeTag::from_hwp5_bytes(&rec.data[off..off + 12]) {
                            ext.range_tags.push(rt);
                        }
                        off += 12;
                    }
                    i += 1;
                    continue;
                }
                tags::CTRL_DATA => {
                    if let Some(params) = parse_ctrl_data(rec.data) {
                        ext.ctrl_data_records.push(params);
                    }
                    i += 1;
                    continue;
                }
                tags::CTRL_HEADER => {
                    let ctrl_id = decode_ctrl_id(rec.data);
                    let ctrl_level = rec.level;
                    let (maybe_ctrl, next_i) = parse_ctrl_subtree(
                        records,
                        i,
                        ctrl_level,
                        &ctrl_id,
                        section,
                        section_def,
                        &mut ext,
                        &mut pending_rich_fields,
                        bin_data,
                        rich_border_fills,
                        rich_tables,
                        next_table_id,
                    );
                    if let Some(c) = maybe_ctrl {
                        inline_controls.push(c);
                    }
                    i = next_i;
                    continue;
                }
                _ => {
                    ext.preservation.raw_records.push(RawRecord::new(
                        rec.tag_id,
                        rec.level,
                        rec.data.to_vec(),
                    ));
                }
            }
        }
        i += 1;
    }

    // Reconstruct runs from PARA_TEXT + PARA_CHAR_SHAPE + extracted inline controls using SWAR scanning.
    para.runs = build_runs(
        raw_text_bytes,
        &char_shape_runs,
        inline_controls,
        pending_rich_fields,
        &mut ext,
    );
    (para, ext, i)
}

#[allow(clippy::too_many_arguments)]
fn parse_ctrl_subtree(
    records: &[RecordRef<'_>],
    start: usize,
    ctrl_level: u16,
    ctrl_id: &[u8; 4],
    section: &mut Section,
    section_def: &mut SectionDef,
    para_ext: &mut ParagraphExt,
    pending_rich_fields: &mut Vec<RichFieldControl>,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
    rich_tables: &mut BTreeMap<u32, RichTable>,
    next_table_id: &mut u32,
) -> (Option<InlineControl>, usize) {
    let mut end = start + 1;
    while end < records.len() && records[end].level > ctrl_level {
        end += 1;
    }
    let subtree = &records[start..end];

    match ctrl_id {
        b"secd" => {
            parse_secd_subtree(subtree, section, section_def, bin_data, rich_border_fills);
            (None, end)
        }
        b"cold" => {
            let rich_col = parse_cold_ctrl(subtree[0].data);
            section.column_def = rich_col.to_legacy();
            section_def.col_def = rich_col.clone();
            para_ext
                .rich_controls
                .push(RichInlineControl::ColumnDef(Box::new(rich_col)));
            (None, end)
        }
        b"head" | b"foot" => {
            let is_footer = ctrl_id == b"foot";
            let rich_hf = parse_header_footer_subtree(
                subtree,
                is_footer,
                section.index,
                bin_data,
                rich_border_fills,
            );
            let legacy_hf = rich_hf.to_legacy();
            if is_footer {
                section.footers.push(legacy_hf);
                section_def.footers.push(rich_hf.clone());
            } else {
                section.headers.push(legacy_hf);
                section_def.headers.push(rich_hf.clone());
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::HeaderFooter(Box::new(rich_hf)));
            (None, end)
        }
        b"tbl " => {
            let tid = *next_table_id;
            *next_table_id = next_table_id.wrapping_add(1);
            let (legacy_tbl, rich_tbl) = parse_table_subtree_lossless(
                subtree,
                section.index,
                bin_data,
                rich_border_fills,
                tid,
            );
            rich_tables.insert(tid, rich_tbl.clone());
            para_ext
                .rich_controls
                .push(RichInlineControl::Table(Box::new(rich_tbl)));
            (Some(InlineControl::Table(Box::new(legacy_tbl))), end)
        }
        b"eqed" => {
            let (eq, rich_shape) = parse_equation_subtree(subtree);
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich_shape)));
            (Some(InlineControl::Equation(eq)), end)
        }
        b"gso " => {
            let (legacy_ctrl, rich_shape) =
                parse_gso_subtree(subtree, section.index, bin_data, rich_border_fills);
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich_shape)));
            (Some(legacy_ctrl), end)
        }
        b"fn  " | b"en  " => {
            let is_endnote = ctrl_id == b"en  ";
            let fn_obj = parse_footnote_subtree(
                subtree,
                is_endnote,
                section.index,
                bin_data,
                rich_border_fills,
            );
            (Some(InlineControl::Footnote(Box::new(fn_obj))), end)
        }
        b"atno" => {
            let an = parse_autonum_ctrl(subtree[0].data);
            para_ext.rich_controls.push(RichInlineControl::AutoNum(an));
            (None, end)
        }
        b"nwno" => {
            let nn = parse_newnum_ctrl(subtree[0].data);
            para_ext.rich_controls.push(RichInlineControl::NewNum(nn));
            (None, end)
        }
        b"pgnp" => {
            let pgnp = parse_pagenum_pos_ctrl(subtree[0].data);
            para_ext
                .rich_controls
                .push(RichInlineControl::PageNumPos(pgnp));
            (None, end)
        }
        b"pgct" => {
            let pgct = parse_pagenum_ctrl(subtree[0].data);
            para_ext
                .rich_controls
                .push(RichInlineControl::PageNumCtrl(pgct));
            (None, end)
        }
        b"pghd" => {
            let hiding = parse_page_hiding_ctrl(subtree[0].data);
            section_def.page_hiding = hiding;
            para_ext
                .rich_controls
                .push(RichInlineControl::PageHiding(hiding));
            (None, end)
        }
        b"tcmt" => {
            let comment =
                parse_hidden_comment_subtree(subtree, section.index, bin_data, rich_border_fills);
            para_ext
                .rich_controls
                .push(RichInlineControl::HiddenComment(Box::new(comment)));
            (None, end)
        }
        b"bokm" => {
            let bm = parse_bookmark_subtree(subtree);
            para_ext.rich_controls.push(RichInlineControl::Bookmark(bm));
            (None, end)
        }
        b"idxm" => {
            let im = parse_index_mark_ctrl(subtree[0].data);
            para_ext
                .rich_controls
                .push(RichInlineControl::IndexMark(im));
            (None, end)
        }
        b"tdut" | b"dut " => {
            let ruby = parse_ruby_dutmal_ctrl(subtree[0].data);
            para_ext.rich_controls.push(RichInlineControl::Ruby(ruby));
            (None, end)
        }
        b"tcps" | b"tcov" => {
            let ov = parse_char_overlap_ctrl(subtree[0].data);
            para_ext
                .rich_controls
                .push(RichInlineControl::CharOverlap(ov));
            (None, end)
        }
        b"tcin" | b"tcdl" | b"tci " | b"tcd " => {
            let marker = parse_track_change_ctrl(ctrl_id, subtree[0].data, 0);
            para_ext.track_change_markers.push(marker);
            (None, end)
        }
        b"form" => {
            let rich_form = parse_form_subtree(subtree);
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich_form)));
            (None, end)
        }
        b"vid " => {
            let rich_vid = parse_video_subtree(subtree);
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich_vid)));
            (None, end)
        }
        other if is_field_ctrl_id(other) => {
            let (legacy_field, rich_field, maybe_memo) =
                parse_field_subtree(subtree, *other, section.index, bin_data, rich_border_fills);
            if let Some(memo) = maybe_memo {
                para_ext
                    .rich_controls
                    .push(RichInlineControl::Memo(Box::new(memo)));
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::Field(Box::new(rich_field.clone())));
            pending_rich_fields.push(rich_field);
            (Some(InlineControl::Field(legacy_field)), end)
        }
        other => {
            let raw_records = subtree
                .iter()
                .map(|r| RawRecord::new(r.tag_id, r.level, r.data.to_vec()))
                .collect();
            para_ext
                .rich_controls
                .push(RichInlineControl::Unknown(UnknownControl {
                    ctrl_id: *other,
                    raw_records,
                    raw_xml: None,
                }));
            (None, end)
        }
    }
}

/// Reconstruct [`Run`]s from `PARA_TEXT` + `PARA_CHAR_SHAPE` + parsed controls while capturing
/// all 32 HWP 5.0 inline control codes (including 7-unit `TAB` payloads, `TITLE_MARK`, `FIELD_BEGIN`/
/// `FIELD_END` ranges, `HYPHEN`, `NBSPACE`, `FWSPACE`, `LINE_BREAK`, and `PARA_BREAK`).
fn build_runs(
    raw_text_bytes: &[u8],
    char_shape_runs: &[(usize, u16)],
    inline_controls: Vec<InlineControl>,
    pending_rich_fields: Vec<RichFieldControl>,
    para_ext: &mut ParagraphExt,
) -> Vec<Run> {
    let total_units = raw_text_bytes.len() / 2;
    let mut runs = Vec::new();
    let mut ctrl_iter = inline_controls.into_iter();
    let mut rich_field_iter = pending_rich_fields.into_iter();
    let mut idx = 0usize;
    let mut cur_buf = String::new();
    let mut cur_cs = char_shape_span(char_shape_runs, 0, total_units).0;

    let flush_text = |buf: &mut String, cs: u16, out: &mut Vec<Run>| {
        if !buf.is_empty() {
            out.push(Run::text(cs, std::mem::take(buf)));
        }
    };

    // Track active field capture when encountering HWP field start (0x0003) .. field end (0x0004).
    let mut active_field: Option<FieldControl> = None;
    let mut active_rich_field: Option<(u32, RichFieldControl)> = None;
    let mut field_buf = String::new();

    while idx < total_units {
        let (cs, next_cs_change) = char_shape_span(char_shape_runs, idx, total_units);
        if cs != cur_cs && active_field.is_none() {
            flush_text(&mut cur_buf, cur_cs, &mut runs);
            cur_cs = cs;
        }
        let ch = read_u16_le(raw_text_bytes, idx * 2).unwrap_or(0);
        if ch >= 32 {
            // Bulk SWAR fast path: scan ahead for the next control unit (< 32) in 4-unit chunks
            // and decode the entire pure text span in one shot without per-unit branching.
            let next_ctrl = find_next_ctrl_utf16le_bytes(raw_text_bytes, idx);
            let span_end = if active_field.is_some() {
                next_ctrl
            } else {
                next_ctrl.min(next_cs_change)
            };
            let slice = &raw_text_bytes[idx * 2..span_end * 2];
            if active_field.is_some() {
                decode_utf16le_into(slice, &mut field_buf);
            } else {
                decode_utf16le_into(slice, &mut cur_buf);
            }
            idx = span_end;
            continue;
        }

        match ch {
            // Extended control characters occupy 8 u16s (16 bytes).
            // Codes: 1, 2(secd/cold), 11(tbl/gso/eqed/form/vid), 12, 14, 15(tcmt), 16(head/foot),
            // 17(fn/en), 18(atno), 21(nwno/pghd/pgct/pgnp), 22(bokm/idxm), 23(tdut/tcps).
            1 | 2 | 11 | 12 | 14 | 15 | 16 | 17 | 18 | 21 | 22 | 23 => {
                flush_text(&mut cur_buf, cur_cs, &mut runs);
                if (ch == 11 || ch == 17)
                    && let Some(ctrl) = ctrl_iter.next()
                {
                    runs.push(Run::control(cur_cs, ctrl));
                }
                idx = (idx + 8).min(total_units);
            }
            // Field start (3) occupies 8 u16s.
            3 => {
                flush_text(&mut cur_buf, cur_cs, &mut runs);
                let start_pos = idx as u32;
                if let Some(InlineControl::Field(f)) = ctrl_iter.next() {
                    active_field = Some(f);
                    field_buf.clear();
                }
                if let Some(rf) = rich_field_iter.next() {
                    active_rich_field = Some((start_pos, rf));
                }
                idx = (idx + 8).min(total_units);
            }
            // Field end (4) occupies 8 u16s.
            4 => {
                let end_pos = idx as u32;
                let captured = std::mem::take(&mut field_buf);
                if let Some(mut f) = active_field.take() {
                    f.text = captured.clone();
                    runs.push(Run::control(cur_cs, InlineControl::Field(f)));
                }
                if let Some((start_pos, mut rf)) = active_rich_field.take() {
                    rf.text = captured;
                    para_ext.field_ranges.push(FieldRange {
                        begin_id: rf.field_id,
                        start_pos,
                        end_pos,
                        field: rf,
                    });
                } else {
                    // Unmatched FIELD_END retained for lossless round-trip.
                    let ref_id = read_u32_le(raw_text_bytes, idx * 2 + 2).unwrap_or(0);
                    para_ext.orphan_field_ends.push(OrphanFieldEnd {
                        pos: end_pos,
                        begin_id_ref: ref_id,
                    });
                }
                idx = (idx + 8).min(total_units);
            }
            // Title mark (8) occupies 8 u16s (`Mtit` / `Mign`).
            8 => {
                let mut ignore = false;
                if idx + 3 <= total_units {
                    let b0 = raw_text_bytes.get(idx * 2 + 2..idx * 2 + 6);
                    if let Some(slice) = b0 {
                        let cid = controls::decode_ctrl_id(slice);
                        ignore = cid == *b"Mign";
                    }
                }
                para_ext.title_marks.push(TitleMark {
                    pos: idx as u32,
                    ignore,
                });
                idx = (idx + 8).min(total_units);
            }
            // Reserved inline controls (5, 6, 7, 19, 20) occupy 8 u16s.
            5 | 6 | 7 | 19 | 20 => {
                idx = (idx + 8).min(total_units);
            }
            // Tab control (9) occupies 8 u16s: code 9 + 7-unit extended payload!
            9 => {
                flush_text(&mut cur_buf, cur_cs, &mut runs);
                let mut extra_units = [0u16; 7];
                for (u_idx, slot) in extra_units.iter_mut().enumerate() {
                    *slot = read_u16_le(raw_text_bytes, (idx + 1 + u_idx) * 2).unwrap_or(0);
                }
                para_ext.tab_extended.push(TabExtendedPayload {
                    pos: idx as u32,
                    extra_units,
                });
                runs.push(Run::control(cur_cs, InlineControl::Tab));
                idx = (idx + 8).min(total_units);
            }
            // Soft line break (10)
            10 => {
                flush_text(&mut cur_buf, cur_cs, &mut runs);
                runs.push(Run::control(cur_cs, InlineControl::LineBreak));
                idx += 1;
            }
            // Paragraph end (13) or unusable (0)
            0 | 13 => {
                idx += 1;
            }
            // Hyphen (24)
            24 => {
                if active_field.is_some() {
                    field_buf.push('-');
                } else {
                    cur_buf.push('-');
                }
                idx += 1;
            }
            // Reserved / figure space (25..=29)
            25..=29 => {
                if ch == 25 {
                    if active_field.is_some() {
                        field_buf.push(' ');
                    } else {
                        cur_buf.push(' ');
                    }
                }
                idx += 1;
            }
            // Non-breaking space (30 = 0x1E -> U+00A0)
            30 => {
                if active_field.is_some() {
                    field_buf.push('\u{00A0}');
                } else {
                    cur_buf.push('\u{00A0}');
                }
                idx += 1;
            }
            // Fixed-width space (31 = 0x1F)
            31 => {
                if active_field.is_some() {
                    field_buf.push(' ');
                } else {
                    cur_buf.push(' ');
                }
                idx += 1;
            }
            _ => {
                idx += 1;
            }
        }
    }

    if let Some(mut f) = active_field.take() {
        let captured = std::mem::take(&mut field_buf);
        f.text = captured.clone();
        runs.push(Run::control(cur_cs, InlineControl::Field(f)));
        if let Some((start_pos, mut rf)) = active_rich_field.take() {
            rf.text = captured;
            para_ext.field_ranges.push(FieldRange {
                begin_id: rf.field_id,
                start_pos,
                end_pos: total_units as u32,
                field: rf,
            });
        }
    }
    flush_text(&mut cur_buf, cur_cs, &mut runs);

    // Attach any remaining parsed controls (e.g. from simplified producers).
    for ctrl in ctrl_iter {
        runs.push(Run::control(cur_cs, ctrl));
    }
    runs
}

#[inline]
fn char_shape_span(runs: &[(usize, u16)], pos: usize, total_units: usize) -> (u16, usize) {
    let mut cs = 0u16;
    let mut next_change = total_units;
    for &(start, id) in runs {
        if start <= pos {
            cs = id;
        } else {
            next_change = start.min(total_units);
            break;
        }
    }
    (cs, next_change)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ColumnDef, Document, EquationObject, ShapeKind, ShapeObject, Table, TablePageBreak,
        VerticalAlign,
    };
    use crate::parser::hwp5::parse_hwp5;
    use crate::parser::hwp5::record::{encode_utf16le, write_record};
    use crate::serializer::serialize_hwp5;

    #[test]
    fn hwp5_parity_roundtrip_lineseg_table_column_and_shapes() {
        use crate::units::ColorRef;

        let mut doc = Document::new_blank();
        doc.sections[0].column_def = ColumnDef {
            count: 2,
            gap: HwpUnit::from_mm(10.0),
            same_width: true,
            separator_line: true,
        };

        let mut p0 = Paragraph::from_text("라인세그먼트 테스트 문단");
        p0.line_segs.push(LineSeg {
            text_start_pos: 0,
            vpos: HwpUnit::new(0),
            line_height: HwpUnit::new(1600),
            text_height: HwpUnit::new(1000),
            baseline_distance: HwpUnit::new(850),
            line_spacing: HwpUnit::new(600),
            column_start_x: HwpUnit::new(0),
            segment_width: HwpUnit::new(42520),
            flags: 0x0006_0001,
        });

        let mut tbl = Table::new_grid(1, 2, 2, HwpUnit::from_mm(120.0));
        tbl.page_break = TablePageBreak::Table;
        tbl.repeat_header = false;
        if let Some(c00) = tbl.cell_mut(0, 0) {
            c00.vertical_align = VerticalAlign::Top;
            c00.is_header = false;
            c00.paragraphs = vec![Paragraph::from_text("TopCell")];
        }
        if let Some(c10) = tbl.cell_mut(1, 0) {
            c10.vertical_align = VerticalAlign::Bottom;
            c10.is_header = true;
            c10.paragraphs = vec![Paragraph::from_text("BottomHeader")];
        }

        let line_shape = ShapeObject {
            kind: ShapeKind::Line,
            width: HwpUnit::from_mm(50.0),
            height: HwpUnit::from_mm(10.0),
            x_offset: HwpUnit::from_mm(5.0),
            y_offset: HwpUnit::from_mm(3.0),
            stroke_color: ColorRef::rgb(200, 30, 40),
            stroke_width: HwpUnit::from_mm(0.75),
            fill_color: None,
            points: vec![
                (HwpUnit::new(0), HwpUnit::new(0)),
                (HwpUnit::new(14173), HwpUnit::new(2835)),
            ],
            treat_as_char: false,
            wrap_mode: TextWrapMode::InFrontOfText,
            paragraphs: Vec::new(),
        };

        let poly_shape = ShapeObject {
            kind: ShapeKind::Polygon,
            width: HwpUnit::from_mm(30.0),
            height: HwpUnit::from_mm(30.0),
            x_offset: HwpUnit::new(1200),
            y_offset: HwpUnit::new(-400),
            stroke_color: ColorRef::rgb(10, 20, 30),
            stroke_width: HwpUnit::new(180),
            fill_color: Some(ColorRef::rgb(255, 220, 120)),
            points: vec![
                (HwpUnit::new(0), HwpUnit::new(0)),
                (HwpUnit::new(5000), HwpUnit::new(0)),
                (HwpUnit::new(2500), HwpUnit::new(4000)),
            ],
            treat_as_char: true,
            wrap_mode: TextWrapMode::Square,
            paragraphs: Vec::new(),
        };

        let mut p1 = Paragraph::default();
        p1.runs
            .push(Run::control(0, InlineControl::Table(Box::new(tbl))));
        p1.runs
            .push(Run::control(0, InlineControl::Shape(Box::new(line_shape))));
        p1.runs
            .push(Run::control(0, InlineControl::Shape(Box::new(poly_shape))));

        doc.sections[0].paragraphs = vec![p0, p1];

        let bytes = serialize_hwp5(&doc).expect("serialize hwp5");
        let parsed = parse_hwp5(&bytes).expect("parse hwp5");
        let sec = &parsed.sections[0];

        assert_eq!(sec.column_def.count, 2);
        assert!(sec.column_def.separator_line);

        assert_eq!(sec.paragraphs[0].line_segs.len(), 1);
        assert_eq!(
            sec.paragraphs[0].line_segs[0].line_height,
            HwpUnit::new(1600)
        );
        assert_eq!(sec.paragraphs[0].line_segs[0].flags, 0x0006_0001);

        let rt_tbl = sec.paragraphs[1].tables().next().expect("table");
        assert_eq!(rt_tbl.page_break, TablePageBreak::Table);
        assert!(!rt_tbl.repeat_header);
        assert_eq!(
            rt_tbl.cell(0, 0).unwrap().vertical_align,
            VerticalAlign::Top
        );
        assert!(!rt_tbl.cell(0, 0).unwrap().is_header);
        assert_eq!(
            rt_tbl.cell(1, 0).unwrap().vertical_align,
            VerticalAlign::Bottom
        );
        assert!(rt_tbl.cell(1, 0).unwrap().is_header);

        let shapes: Vec<&ShapeObject> = sec.paragraphs[1]
            .runs
            .iter()
            .filter_map(|r| match &r.control {
                Some(InlineControl::Shape(s)) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(shapes.len(), 2);
        assert_eq!(shapes[0].kind, ShapeKind::Line);
        assert_eq!(shapes[0].x_offset, HwpUnit::from_mm(5.0));
        assert_eq!(shapes[0].y_offset, HwpUnit::from_mm(3.0));
        assert_eq!(shapes[0].stroke_width, HwpUnit::from_mm(0.75));
        assert_eq!(
            shapes[0].points,
            vec![
                (HwpUnit::new(0), HwpUnit::new(0)),
                (HwpUnit::new(14173), HwpUnit::new(2835)),
            ]
        );
        assert_eq!(shapes[1].kind, ShapeKind::Polygon);
        assert_eq!(shapes[1].x_offset, HwpUnit::new(1200));
        assert_eq!(shapes[1].y_offset, HwpUnit::new(-400));
        assert_eq!(shapes[1].stroke_width, HwpUnit::new(180));
        assert_eq!(shapes[1].points.len(), 3);
        assert_eq!(shapes[1].fill_color, Some(ColorRef::rgb(255, 220, 120)));
    }

    #[test]
    fn section_lenient_recovery_on_orphan_and_truncated_records() {
        let mut raw = Vec::new();
        let mut text = encode_utf16le("복구된 본문");
        text.extend_from_slice(&13u16.to_le_bytes());
        write_record(&mut raw, tags::PARA_TEXT, 1, &text);
        // Append trailing garbage header with huge length
        raw.extend_from_slice(&[0x42, 0x00, 0xFF, 0xFF]);

        let sec = parse_section(0, &raw).expect("lenient parse");
        assert_eq!(sec.paragraphs[0].plain_text(), "복구된 본문");
    }

    #[test]
    fn hwp5_p0_errata_wrap_bits_list_header_eqedit_control_mask_and_empty_para() {
        use crate::model::BinDataItem;
        use crate::parser::hwp5::lenient_cfb::LenientCfb;
        use crate::parser::hwp5::record::decompress_stream;

        // 1. SectionDef bit 2 hide_master_page (NOT bit 10)
        assert!(section_def_hides_master_page(1 << 2));
        assert!(!section_def_hides_master_page(1 << 10));

        // 2. CommonObjAttr empirical wrap bits: 0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText
        assert_eq!(decode_common_obj_wrap(0 << 21), TextWrapMode::Square);
        assert_eq!(decode_common_obj_wrap(1 << 21), TextWrapMode::TopAndBottom);
        assert_eq!(decode_common_obj_wrap(2 << 21), TextWrapMode::BehindText);
        assert_eq!(decode_common_obj_wrap(3 << 21), TextWrapMode::InFrontOfText);

        // 3. Serialize doc with empty paragraph, TAB + LINE_BREAK, Equation, BehindText shape, and non-sequential BinData
        let mut doc = Document::new_blank();
        doc.doc_info.bin_data.push(BinDataItem {
            id: 1,
            name: "BIN0005.png".to_string(),
            ext: "png".to_string(),
            data: b"\x89PNG\r\n\x1a\nfake".to_vec(),
        });

        let mut p_ctrl = Paragraph::default();
        p_ctrl.runs.push(Run::text(0, "A"));
        p_ctrl.runs.push(Run::control(0, InlineControl::Tab));
        p_ctrl.runs.push(Run::control(0, InlineControl::LineBreak));
        p_ctrl.runs.push(Run::control(
            0,
            InlineControl::Equation(EquationObject::new("x+1")),
        ));
        p_ctrl.runs.push(Run::control(
            0,
            InlineControl::Shape(Box::new(ShapeObject {
                kind: ShapeKind::Ellipse,
                wrap_mode: TextWrapMode::BehindText,
                ..ShapeObject::default()
            })),
        ));

        // Empty paragraph (no text, no controls) must omit PARA_TEXT in serialized stream
        let p_empty = Paragraph::default();
        doc.sections[0].paragraphs = vec![p_ctrl, p_empty];

        let hwp_bytes = serialize_hwp5(&doc).expect("serialize hwp5");
        let cfb = LenientCfb::parse(&hwp_bytes).expect("open lenient cfb");
        let sec_raw = decompress_stream(&cfb.read_stream("/BodyText/Section0").unwrap()).unwrap();
        let recs: Vec<RecordRef<'_>> = RecordCursor::new(&sec_raw).collect();

        // Check first paragraph control_mask has bits 2(secd/cold), 9(TAB), 10(LINE_BREAK), 11(eqed/gso)
        let ph0 = recs
            .iter()
            .find(|r| r.tag_id == tags::PARA_HEADER && r.level == 0)
            .expect("ph0");
        let ctrl_mask0 = read_u32_le(ph0.data, 4).unwrap();
        assert_ne!(ctrl_mask0 & (1 << 2), 0);
        assert_ne!(ctrl_mask0 & (1 << 9), 0);
        assert_ne!(ctrl_mask0 & (1 << 10), 0);
        assert_ne!(ctrl_mask0 & (1 << 11), 0);

        // Check second (empty) paragraph omits PARA_TEXT immediately after PARA_HEADER
        let ph1_idx = recs
            .iter()
            .rposition(|r| r.tag_id == tags::PARA_HEADER && r.level == 0)
            .expect("ph1");
        assert_eq!(recs[ph1_idx + 1].tag_id, tags::PARA_CHAR_SHAPE);

        // Check EQEDIT uses fixed tag ID 88 (0x58) and includes undocumented 2-byte zero after baseline
        let eq_rec = recs
            .iter()
            .find(|r| r.tag_id == tags::EQEDIT)
            .expect("eqedit");
        assert_eq!(eq_rec.tag_id, 88);
        let script_len = usize::from(read_u16_le(eq_rec.data, 4).unwrap());
        let tail = 6 + script_len * 2;
        assert!(eq_rec.data.len() >= tail + 12);
        assert_eq!(read_u16_le(eq_rec.data, tail + 10), Some(0));

        // Check CommonObjAttr is 40 bytes (+4 ctrl_id = 44) with size basis (4<<15)|(2<<18) and wrap=2 (BehindText)
        let gso_rec = recs
            .iter()
            .find(|r| r.tag_id == tags::CTRL_HEADER && decode_ctrl_id(r.data) == *b"gso ")
            .expect("gso");
        assert_eq!(gso_rec.data.len(), 44);
        let props = read_u32_le(gso_rec.data, 4).unwrap();
        assert_eq!(props & ((4 << 15) | (2 << 18)), (4 << 15) | (2 << 18));
        assert_eq!((props >> 21) & 0x07, 2);

        // Round-trip verifies BehindText wrap, empty paragraph, and 1-based BinData id
        let parsed = parse_hwp5(&hwp_bytes).expect("parse hwp5");
        assert_eq!(parsed.sections[0].paragraphs.len(), 2);
        assert_eq!(parsed.doc_info.bin_data.len(), 1);
        assert_eq!(parsed.doc_info.bin_data[0].id, 1);
        assert_eq!(parsed.doc_info.bin_data[0].name, "BIN0005.png");
        let rt_shape = parsed.sections[0].paragraphs[0]
            .runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::Shape(s)) => Some(s.as_ref()),
                _ => None,
            })
            .expect("shape");
        assert_eq!(rt_shape.wrap_mode, TextWrapMode::BehindText);
    }

    #[test]
    fn hwp5_wave4a_sibling_list_header_nested_table_textbox_outer_margin_and_ole_chart() {
        use crate::model::{BinDataItem, ChartKind};

        // 1. Build real-Hancom-style section stream where cell PARA_HEADER is at SAME level as LIST_HEADER
        //    and contains a nested table at level+1!
        let mut raw = Vec::new();
        let mut ph0 = vec![0u8; 22];
        ph0[0..4].copy_from_slice(&9u32.to_le_bytes());
        write_record(&mut raw, tags::PARA_HEADER, 0, &ph0);
        let mut pt0: Vec<u16> = vec![
            11,
            u16::from_le_bytes(*b" l"),
            u16::from_le_bytes(*b"bt"),
            0,
            0,
            0,
            0,
            11,
            13,
        ];
        let pt0_bytes: Vec<u8> = pt0.iter().flat_map(|u| u.to_le_bytes()).collect();
        write_record(&mut raw, tags::PARA_TEXT, 1, &pt0_bytes);
        write_record(&mut raw, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);

        let mut ch = vec![0u8; 44];
        ch[0..4].copy_from_slice(b" lbt");
        ch[16..20].copy_from_slice(&30000u32.to_le_bytes());
        ch[20..24].copy_from_slice(&10000u32.to_le_bytes());
        ch[28..30].copy_from_slice(&141i16.to_le_bytes());
        ch[30..32].copy_from_slice(&141i16.to_le_bytes());
        ch[32..34].copy_from_slice(&425i16.to_le_bytes());
        ch[34..36].copy_from_slice(&425i16.to_le_bytes());
        write_record(&mut raw, tags::CTRL_HEADER, 1, &ch);

        let mut tdata = vec![0u8; 22];
        tdata[4..6].copy_from_slice(&1u16.to_le_bytes());
        tdata[6..8].copy_from_slice(&1u16.to_le_bytes());
        tdata[18..20].copy_from_slice(&1u16.to_le_bytes());
        tdata[20..22].copy_from_slice(&1u16.to_le_bytes());
        write_record(&mut raw, tags::TABLE, 2, &tdata);

        let mut lh = vec![0u8; 34];
        lh[0..2].copy_from_slice(&1u16.to_le_bytes());
        lh[12..14].copy_from_slice(&1u16.to_le_bytes());
        lh[14..16].copy_from_slice(&1u16.to_le_bytes());
        lh[16..20].copy_from_slice(&30000u32.to_le_bytes());
        lh[20..24].copy_from_slice(&10000u32.to_le_bytes());
        lh[32..34].copy_from_slice(&1u16.to_le_bytes());
        write_record(&mut raw, tags::LIST_HEADER, 2, &lh);

        // Cell PARA_HEADER at SAME level 2 (real Hancom layout!), containing text + nested tbl!
        write_record(&mut raw, tags::PARA_HEADER, 2, &ph0);
        pt0.clear();
        pt0.extend("외부".encode_utf16());
        pt0.extend_from_slice(&[
            11,
            u16::from_le_bytes(*b" l"),
            u16::from_le_bytes(*b"bt"),
            0,
            0,
            0,
            0,
            11,
            13,
        ]);
        let cell_pt: Vec<u8> = pt0.iter().flat_map(|u| u.to_le_bytes()).collect();
        write_record(&mut raw, tags::PARA_TEXT, 3, &cell_pt);
        write_record(&mut raw, tags::PARA_CHAR_SHAPE, 3, &[0u8; 8]);

        write_record(&mut raw, tags::CTRL_HEADER, 3, &ch);
        write_record(&mut raw, tags::TABLE, 4, &tdata);
        write_record(&mut raw, tags::LIST_HEADER, 4, &lh);
        write_record(&mut raw, tags::PARA_HEADER, 4, &ph0);
        let mut inner_pt = encode_utf16le("중첩셀");
        inner_pt.extend_from_slice(&13u16.to_le_bytes());
        write_record(&mut raw, tags::PARA_TEXT, 5, &inner_pt);
        write_record(&mut raw, tags::PARA_CHAR_SHAPE, 5, &[0u8; 8]);

        let sec = parse_section(0, &raw).expect("parse nested table section");
        let outer = sec.paragraphs[0].tables().next().expect("outer table");
        assert_eq!(outer.outer_margin.top, HwpUnit::new(425));
        assert_eq!(outer.outer_margin.left, HwpUnit::new(141));
        let outer_cell = outer.cell(0, 0).expect("outer cell");
        assert_eq!(outer_cell.paragraphs[0].plain_text(), "외부");
        let inner = outer_cell.paragraphs[0]
            .tables()
            .next()
            .expect("nested table inside sibling-level LIST_HEADER");
        assert_eq!(inner.cell(0, 0).unwrap().plain_text(), "중첩셀");

        // 2. Verify SHAPE_COMPONENT_OLE (tag 84) decodes embedded OOXML chart XML via ooxml_chart::extract_chart_from_ole
        let chart_xml = br#"<?xml version="1.0" encoding="UTF-8"?><c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart><c:plotArea><c:barChart><c:barDir val="bar"/><c:ser><c:tx><c:v>S1</c:v></c:tx><c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>42</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser></c:barChart></c:plotArea></c:chart></c:chartSpace>"#;
        let mut ole_raw = Vec::new();
        ole_raw.extend_from_slice(&[0u8; 16]);
        ole_raw.extend_from_slice(chart_xml);
        let bin_data = vec![BinDataItem {
            id: 1,
            name: "BIN0001.OLE".to_string(),
            ext: "OLE".to_string(),
            data: ole_raw,
        }];

        let mut raw_chart = Vec::new();
        write_record(&mut raw_chart, tags::PARA_HEADER, 0, &ph0);
        let pt_gso: Vec<u16> = vec![
            11,
            u16::from_le_bytes(*b" o"),
            u16::from_le_bytes(*b"sg"),
            0,
            0,
            0,
            0,
            11,
            13,
        ];
        let pt_gso_bytes: Vec<u8> = pt_gso.iter().flat_map(|u| u.to_le_bytes()).collect();
        write_record(&mut raw_chart, tags::PARA_TEXT, 1, &pt_gso_bytes);
        write_record(&mut raw_chart, tags::PARA_CHAR_SHAPE, 1, &[0u8; 8]);
        let mut gso_ch = vec![0u8; 44];
        gso_ch[0..4].copy_from_slice(b" osg");
        gso_ch[16..20].copy_from_slice(&32250u32.to_le_bytes());
        gso_ch[20..24].copy_from_slice(&18750u32.to_le_bytes());
        write_record(&mut raw_chart, tags::CTRL_HEADER, 1, &gso_ch);
        let mut ole_rec = vec![0u8; 30];
        ole_rec[12..14].copy_from_slice(&1u16.to_le_bytes());
        write_record(&mut raw_chart, tags::SHAPE_COMPONENT_OLE, 3, &ole_rec);

        let sec_chart =
            parse_section_with_bin_data(0, &raw_chart, &bin_data).expect("parse ole chart");
        let parsed_chart = sec_chart.paragraphs[0]
            .runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::Chart(c)) => Some(c.as_ref()),
                _ => None,
            })
            .expect("decoded OLE chart");
        assert_eq!(parsed_chart.kind, ChartKind::Bar);
        assert_eq!(parsed_chart.width, HwpUnit::new(32250));
        assert_eq!(parsed_chart.height, HwpUnit::new(18750));
        assert_eq!(parsed_chart.series[0].values, vec![42.0]);
    }
}

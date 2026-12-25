//! Full Lossless HWP 5.0 `BodyText/Section*` Serializer.
//!
//! Enforces every Hancom HWP 5.0 binary invariant:
//! - `PARA_HEADER` MSB (`0x8000_0000`) strictly on the last paragraph of every list scope
//! - exact `control_mask` across all 32 control codes (incl. `FIELD_END` bit 4, `TAB` bit 9, `LINE_BREAK` bit 10)
//! - empty paragraph `PARA_TEXT` omission (`char_count == 1 && control_mask == 0`)
//! - 7-unit `TAB` payload preservation
//! - 28-byte `FOOTNOTE_SHAPE` (Footnote + Endnote), 14-byte `PAGE_BORDER_FILL` (Both/Even/Odd), `LINE_NUMBER_SHAPE`
//! - `COL_DEF` with 32768 proportional weights & styled separator line
//! - `LIST_HEADER` upper-16-bit alignment & `is_header` flag
//! - nested tables, captions, headers/footers, footnotes/endnotes, fields/hyperlinks/bookmarks,
//!   ruby/dutmal, char overlap, memos, hidden comments, auto/new/page numbers, and `SectionSeal` passthrough.

use crate::model::{
    ApplyPageTarget, AutoNum, BookmarkControl, BorderLineStyle, CTRL_CHAR_AUTO_NUMBER,
    CTRL_CHAR_BOOKMARK_INDEX, CTRL_CHAR_DRAWING_TABLE, CTRL_CHAR_DUTMAL_OVERLAP,
    CTRL_CHAR_FIELD_BEGIN, CTRL_CHAR_FIELD_END, CTRL_CHAR_FOOTNOTE_ENDNOTE,
    CTRL_CHAR_HEADER_FOOTER, CTRL_CHAR_HIDDEN_COMMENT, CTRL_CHAR_LINE_BREAK, CTRL_CHAR_PAGE_CTRL,
    CTRL_CHAR_PARA_BREAK, CTRL_CHAR_SEC_COL_DEF, CTRL_CHAR_TAB, CTRL_CHAR_TITLE_MARK, CharOverlap,
    ColDef, DocumentLossless, EndnoteShape, FieldControl, FieldKind, FootnoteObject, FootnoteShape,
    HeaderFooter, HiddenComment, HyperlinkControl, IndexMarkControl, InlineControl,
    LineNumberShape, MasterPage, MasterPageTarget, MemoEntry, NewNum, PageNumCtrl, PageNumPos,
    Paragraph, ParagraphExt, ParameterItem, ParameterList, ParameterValue, RichFieldControl,
    RichHeaderFooter, RichInlineControl, RichMasterPage, RichPageDef, RichTable, RubyText, Section,
    SectionDef, Table, VerticalTextMode, ctrl_id_to_wire,
};
use crate::serializer::hwp5::shapes::{
    encode_caption, encode_common_obj_attr, encode_legacy_chart, encode_legacy_emf,
    encode_legacy_equation, encode_legacy_picture, encode_legacy_shape, encode_legacy_textbox,
    encode_parameter_list_record, encode_rich_shape,
};
use crate::serializer::hwp5::{tags, write_record, write_wstring};

/// Encode a complete `Section` into an HWP 5.0 `BodyText/Section*` record stream.
pub(crate) fn encode_section(
    sec: &Section,
    sec_idx: usize,
    sec_def: Option<&SectionDef>,
    lossless: Option<&DocumentLossless>,
    use_seals: bool,
) -> Vec<u8> {
    // Untouched-section sealing passthrough
    if use_seals
        && let Some(sd) = sec_def
        && let (Some(raw_stream), Some(seal)) = (&sd.raw_stream, &sd.raw_provenance)
        && seal.stream_seal.sealed
        && let Ok(model_bytes) = serde_json::to_vec(sec)
        && seal.stream_seal.matches_model(&model_bytes)
    {
        return raw_stream.clone();
    }

    let mut out = Vec::new();
    let paras = if sec.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        sec.paragraphs.clone()
    };

    for (idx, para) in paras.iter().enumerate() {
        let is_first = idx == 0;
        let is_last = idx + 1 == paras.len();
        let para_ext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, idx)));
        let sec_ctx = is_first.then_some(SectionPrefixCtx { sec, sec_def });
        encode_paragraph(&mut out, para, 0, is_last, sec_ctx, para_ext);
    }
    out
}

pub(crate) struct SectionPrefixCtx<'a> {
    pub sec: &'a Section,
    pub sec_def: Option<&'a SectionDef>,
}

/// Encode a single paragraph and all its child records at `level`.
pub(crate) fn encode_paragraph(
    out: &mut Vec<u8>,
    para: &Paragraph,
    level: u16,
    is_last: bool,
    section_prefix: Option<SectionPrefixCtx<'_>>,
    para_ext: Option<&ParagraphExt>,
) {
    let mut text_u16: Vec<u16> = Vec::new();
    let mut char_runs: Vec<(u32, u32)> = Vec::new();
    let mut ctrl_records: Vec<Vec<u8>> = Vec::new();

    // 1. Section prefix controls on first paragraph of section (`secd`, `cold`, `head`/`foot`)
    if let Some(ctx) = section_prefix {
        // secd
        push_extended_token(&mut text_u16, CTRL_CHAR_SEC_COL_DEF, b"secd");
        let mut sec_buf = Vec::new();
        encode_secd(&mut sec_buf, ctx.sec, ctx.sec_def, level + 1);
        ctrl_records.push(sec_buf);

        // cold
        let col_def = ctx
            .sec_def
            .map(|sd| sd.col_def.clone())
            .unwrap_or_else(|| ColDef::from(ctx.sec.column_def));
        push_extended_token(&mut text_u16, CTRL_CHAR_SEC_COL_DEF, b"cold");
        let mut col_buf = Vec::new();
        encode_col_def(&mut col_buf, &col_def, level + 1);
        ctrl_records.push(col_buf);

        // Headers & Footers
        if let Some(sd) = ctx.sec_def
            && (!sd.headers.is_empty() || !sd.footers.is_empty())
        {
            for hf in sd.headers.iter().chain(sd.footers.iter()) {
                let cid = if hf.is_footer { b"foot" } else { b"head" };
                push_extended_token(&mut text_u16, CTRL_CHAR_HEADER_FOOTER, cid);
                let mut hf_buf = Vec::new();
                encode_rich_header_footer(&mut hf_buf, hf, level + 1);
                ctrl_records.push(hf_buf);
            }
        } else {
            for hf in ctx.sec.headers.iter().chain(ctx.sec.footers.iter()) {
                let cid = if hf.is_footer { b"foot" } else { b"head" };
                push_extended_token(&mut text_u16, CTRL_CHAR_HEADER_FOOTER, cid);
                let mut hf_buf = Vec::new();
                encode_header_footer(&mut hf_buf, hf, level + 1);
                ctrl_records.push(hf_buf);
            }
        }
    }

    // Track tab index for preserved 7-unit TabExtendedPayload
    let mut tab_idx = 0usize;

    // 2. Runs and legacy InlineControls
    for run in &para.runs {
        let pos = text_u16.len() as u32;
        if char_runs
            .last()
            .map(|&(_, cs)| cs != u32::from(run.char_shape_id))
            .unwrap_or(true)
        {
            char_runs.push((pos, u32::from(run.char_shape_id)));
        }
        if !run.text.is_empty() {
            text_u16.extend(run.text.encode_utf16());
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"tbl ");
                    let mut buf = Vec::new();
                    encode_table(&mut buf, tbl, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Equation(eq) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"eqed");
                    let mut buf = Vec::new();
                    encode_legacy_equation(&mut buf, eq, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Picture(pic) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"gso ");
                    let mut buf = Vec::new();
                    encode_legacy_picture(&mut buf, pic, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Emf(emf) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"gso ");
                    let mut buf = Vec::new();
                    encode_legacy_emf(&mut buf, emf, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::TextBox(tb) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"gso ");
                    let mut buf = Vec::new();
                    encode_legacy_textbox(&mut buf, tb, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Shape(sh) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"gso ");
                    let mut buf = Vec::new();
                    encode_legacy_shape(&mut buf, sh, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Chart(ch) => {
                    push_extended_token(&mut text_u16, CTRL_CHAR_DRAWING_TABLE, b"gso ");
                    let mut buf = Vec::new();
                    encode_legacy_chart(&mut buf, ch, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Footnote(fn_obj) => {
                    let cid = if fn_obj.is_endnote { b"en  " } else { b"fn  " };
                    push_extended_token(&mut text_u16, CTRL_CHAR_FOOTNOTE_ENDNOTE, cid);
                    let mut buf = Vec::new();
                    encode_footnote(&mut buf, fn_obj, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Field(f) => {
                    let cid = match f.kind {
                        FieldKind::ClickHere => b"%clk",
                        FieldKind::Hyperlink => b"%hlk",
                        FieldKind::Bookmark => b"%bmk",
                        FieldKind::Formula => b"%fmu",
                        FieldKind::Date => b"%dte",
                        FieldKind::PageNum => b"%clk",
                        FieldKind::Unknown(_) => b"%clk",
                    };
                    push_extended_token(&mut text_u16, CTRL_CHAR_FIELD_BEGIN, cid);
                    text_u16.extend(f.text.encode_utf16());
                    push_extended_token(&mut text_u16, CTRL_CHAR_FIELD_END, cid);
                    let mut buf = Vec::new();
                    encode_legacy_field(&mut buf, f, cid, level + 1);
                    ctrl_records.push(buf);
                }
                InlineControl::Tab => {
                    if let Some(tab_ext) = para_ext.and_then(|e| e.tab_extended.get(tab_idx)) {
                        text_u16.push(CTRL_CHAR_TAB);
                        text_u16.extend_from_slice(&tab_ext.extra_units);
                    } else {
                        push_tab_token(&mut text_u16);
                    }
                    tab_idx += 1;
                }
                InlineControl::LineBreak => {
                    text_u16.push(CTRL_CHAR_LINE_BREAK);
                }
                InlineControl::PageBreak | InlineControl::ColumnBreak => {}
            }
        }
    }

    // 3. Lossless ParagraphExt rich controls & title marks
    if let Some(ext) = para_ext {
        for tm in &ext.title_marks {
            let cid = if tm.ignore { b"Mign" } else { b"Mtit" };
            push_extended_token(&mut text_u16, CTRL_CHAR_TITLE_MARK, cid);
        }
        for rc in &ext.rich_controls {
            encode_rich_inline_control(&mut text_u16, &mut ctrl_records, rc, level + 1);
        }
    }

    // Paragraph break terminator (0x000D)
    text_u16.push(CTRL_CHAR_PARA_BREAK);

    if char_runs.is_empty() {
        char_runs.push((0, 0));
    }

    // Recompute exact control_mask (bits 0..31 excluding 13)
    let control_mask = compute_para_control_mask(&text_u16);

    let range_tags = para_ext.map(|e| e.range_tags.as_slice()).unwrap_or(&[]);

    // PARA_HEADER (0x42): 22 bytes (or 24 bytes if track-change merge field non-zero)
    let is_merged = para_ext.map(|e| e.is_merged_by_track).unwrap_or(0);
    let mut ph = Vec::with_capacity(24);
    let nchars = ParagraphExt::encode_char_count(text_u16.len() as u32, is_last);
    ph.extend_from_slice(&nchars.to_le_bytes());
    ph.extend_from_slice(&control_mask.to_le_bytes());
    ph.extend_from_slice(&para.para_shape_id.to_le_bytes());
    ph.push(para.style_id as u8);
    let mut bflags = para.column_break_mask();
    if let Some(ext) = para_ext {
        bflags |= ext.column_break_mask;
    }
    ph.push(bflags);
    ph.extend_from_slice(&(char_runs.len() as u16).to_le_bytes());
    ph.extend_from_slice(&(range_tags.len() as u16).to_le_bytes());
    ph.extend_from_slice(&(para.line_segs.len() as u16).to_le_bytes());
    ph.extend_from_slice(&para.id.to_le_bytes());
    if is_merged != 0 {
        ph.extend_from_slice(&is_merged.to_le_bytes());
    }
    write_record(out, tags::PARA_HEADER, level, &ph);

    // Per Hancom HWP 5.0 invariant: empty paragraph (char_count == 1 && control_mask == 0)
    // MUST omit PARA_TEXT completely!
    let is_empty_para =
        text_u16.len() == 1 && text_u16[0] == CTRL_CHAR_PARA_BREAK && control_mask == 0;
    if !is_empty_para {
        let mut pt = Vec::with_capacity(text_u16.len() * 2);
        for u in &text_u16 {
            pt.extend_from_slice(&u.to_le_bytes());
        }
        write_record(out, tags::PARA_TEXT, level + 1, &pt);
    }

    // PARA_CHAR_SHAPE (0x44)
    let mut pcs = Vec::with_capacity(char_runs.len() * 8);
    for (pos, cs) in char_runs {
        pcs.extend_from_slice(&pos.to_le_bytes());
        pcs.extend_from_slice(&cs.to_le_bytes());
    }
    write_record(out, tags::PARA_CHAR_SHAPE, level + 1, &pcs);

    // PARA_LINE_SEG (0x45)
    if !para.line_segs.is_empty() {
        let mut pls = Vec::with_capacity(para.line_segs.len() * 36);
        for seg in &para.line_segs {
            pls.extend_from_slice(&seg.text_start_pos.to_le_bytes());
            pls.extend_from_slice(&seg.vpos.raw().to_le_bytes());
            pls.extend_from_slice(&seg.line_height.raw().to_le_bytes());
            pls.extend_from_slice(&seg.text_height.raw().to_le_bytes());
            pls.extend_from_slice(&seg.baseline_distance.raw().to_le_bytes());
            pls.extend_from_slice(&seg.line_spacing.raw().to_le_bytes());
            pls.extend_from_slice(&seg.column_start_x.raw().to_le_bytes());
            pls.extend_from_slice(&seg.segment_width.raw().to_le_bytes());
            pls.extend_from_slice(&seg.flags.to_le_bytes());
        }
        write_record(out, tags::PARA_LINE_SEG, level + 1, &pls);
    }

    // PARA_RANGE_TAG (0x46)
    if !range_tags.is_empty() {
        let mut prt = Vec::with_capacity(range_tags.len() * 12);
        for rt in range_tags {
            prt.extend_from_slice(&rt.to_hwp5_bytes());
        }
        write_record(out, tags::PARA_RANGE_TAG, level + 1, &prt);
    }

    // Child control records
    for rec_bytes in ctrl_records {
        out.extend_from_slice(&rec_bytes);
    }

    // Extra paragraph CTRL_DATA & UnknownPreservation raw records
    if let Some(ext) = para_ext {
        for cd in &ext.ctrl_data_records {
            encode_parameter_list_record(out, cd, level + 1);
        }
        for raw in &ext.preservation.raw_records {
            raw.encode_to(out);
        }
    }
}

fn encode_secd(out: &mut Vec<u8>, sec: &Section, sec_def: Option<&SectionDef>, level: u16) {
    let default_sd;
    let sd = match sec_def {
        Some(s) => s,
        None => {
            default_sd = SectionDef {
                page_def: RichPageDef {
                    page: sec.page_def,
                    ..RichPageDef::default()
                },
                text_direction: sec.vertical_mode,
                ..SectionDef::default()
            };
            &default_sd
        }
    };

    // secd CTRL_HEADER payload (38 bytes standard)
    let mut flags = sd.flags | sd.page_hiding.to_hwp5_bits();
    if !matches!(sd.text_direction, VerticalTextMode::Horizontal) {
        flags |= SectionDef::FLAG_TEXT_DIRECTION_VERTICAL;
    }
    let mut extra = Vec::with_capacity(38);
    extra.extend_from_slice(&flags.to_le_bytes());
    extra.extend_from_slice(
        &(sd.column_spacing.raw().clamp(0, u16::MAX as i32) as u16).to_le_bytes(),
    );
    extra.extend_from_slice(&(sd.line_grid.raw().clamp(0, u16::MAX as i32) as u16).to_le_bytes());
    extra.extend_from_slice(&(sd.char_grid.raw().clamp(0, u16::MAX as i32) as u16).to_le_bytes());
    extra.extend_from_slice(&(sd.default_tab_spacing.raw().max(0) as u32).to_le_bytes());
    extra.extend_from_slice(&sd.outline_numbering_id.to_le_bytes());
    extra.extend_from_slice(&sd.start_numbers.page.to_le_bytes());
    extra.extend_from_slice(&sd.start_numbers.picture.to_le_bytes());
    extra.extend_from_slice(&sd.start_numbers.table.to_le_bytes());
    extra.extend_from_slice(&sd.start_numbers.equation.to_le_bytes());
    extra.extend_from_slice(&0u16.to_le_bytes()); // language
    write_ctrl_id(out, b"secd", level, &extra);

    // 1. PAGE_DEF (0x49, 40 bytes)
    let rpd = RichPageDef {
        page: sec.page_def,
        binding: sd.page_def.binding,
        raw_attr: sd.page_def.raw_attr,
    };
    write_record(out, tags::PAGE_DEF, level + 1, &rpd.to_hwp5_bytes());

    // 2. FOOTNOTE_SHAPE (0x4A, 28 bytes) x 2: first = Footnote, second = Endnote
    let fn_bytes = encode_footnote_shape_28(&sd.footnote_shape);
    write_record(out, tags::FOOTNOTE_SHAPE, level + 1, &fn_bytes);
    let en_bytes = encode_endnote_shape_28(&sd.endnote_shape);
    write_record(out, tags::FOOTNOTE_SHAPE, level + 1, &en_bytes);

    // 3. PAGE_BORDER_FILL (0x4B, 14 bytes) x 3: Both, Even, Odd
    for pbf in &sd.page_border_fills {
        write_record(out, tags::PAGE_BORDER_FILL, level + 1, &pbf.to_hwp5_bytes());
    }

    // 4. LINE_NUMBER_SHAPE (optional, 16 bytes)
    if let Some(lns) = &sd.line_number_shape {
        encode_line_number_shape(out, lns, level + 1);
    }

    // 5. MasterPages
    if !sd.master_pages.is_empty() {
        for mp in &sd.master_pages {
            encode_rich_master_page(out, mp, level + 1);
        }
    } else {
        for mp in &sec.master_pages {
            encode_legacy_master_page(out, mp, level + 1);
        }
    }

    // 6. Extra child records
    for raw in &sd.extra_child_records {
        raw.encode_to(out);
    }
}

/// Emit canonical 28-byte HWP 5.0 `FOOTNOTE_SHAPE` (or 30 bytes if non-zero `raw_unknown` preserved).
fn encode_footnote_shape_28(fs: &FootnoteShape) -> Vec<u8> {
    let mut normalized = fs.clone();
    if normalized.raw_unknown == Some(0) {
        normalized.raw_unknown = None;
    }
    normalized.to_hwp5_bytes()
}

fn encode_endnote_shape_28(es: &EndnoteShape) -> Vec<u8> {
    let mut normalized = es.clone();
    if normalized.raw_unknown == Some(0) {
        normalized.raw_unknown = None;
    }
    normalized.to_hwp5_bytes()
}

fn encode_line_number_shape(out: &mut Vec<u8>, lns: &LineNumberShape, level: u16) {
    let mut b = [0u8; 16];
    b[0..4].copy_from_slice(&u32::from(lns.restart_type as u8).to_le_bytes());
    b[4..8].copy_from_slice(&lns.count_by.to_le_bytes());
    b[8..12].copy_from_slice(&(lns.distance.raw().max(0) as u32).to_le_bytes());
    b[12..16].copy_from_slice(&lns.start_number.to_le_bytes());
    write_record(out, tags::LINE_NUMBER_SHAPE, level, &b);
}

fn encode_col_def(out: &mut Vec<u8>, col: &ColDef, level: u16) {
    let count = col.count.max(1);
    let mut attr1: u16 = u16::from(col.column_type.to_hwp5() & 0x03)
        | ((count & 0xFF) << 2)
        | (u16::from(col.direction as u8 & 0x03) << 10);
    if col.same_width {
        attr1 |= 1 << 12;
    }
    let mut payload = Vec::with_capacity(24);
    payload.extend_from_slice(&attr1.to_le_bytes());
    payload.extend_from_slice(&(col.gap.raw().clamp(0, u16::MAX as i32) as u16).to_le_bytes());

    if !col.same_width && count > 1 {
        if let Some(weights) = &col.proportional_weights
            && weights.len() == usize::from(count)
        {
            for &(ww, gw) in weights {
                payload.extend_from_slice(&ww.to_le_bytes());
                payload.extend_from_slice(&gw.to_le_bytes());
            }
        } else if col.widths.len() == usize::from(count) {
            // Compute HWP 5.0 32768-scaled proportional weights
            let total_w: i64 = col.widths.iter().map(|w| i64::from(w.raw().max(1))).sum();
            let total_g: i64 = (0..usize::from(count.saturating_sub(1)))
                .map(|i| i64::from(col.gaps.get(i).copied().unwrap_or(col.gap).raw().max(0)))
                .sum();
            let total = (total_w + total_g).max(1);
            let mut used = 0i64;
            for i in 0..usize::from(count) {
                let gw = if i + 1 < usize::from(count) {
                    let g = i64::from(col.gaps.get(i).copied().unwrap_or(col.gap).raw().max(0));
                    ((g * ColDef::HWP5_PROPORTIONAL_SCALE) / total).clamp(0, 32768)
                } else {
                    0
                };
                let ww = if i + 1 == usize::from(count) {
                    (ColDef::HWP5_PROPORTIONAL_SCALE - used - gw).max(1)
                } else {
                    let w = i64::from(col.widths[i].raw().max(1));
                    ((w * ColDef::HWP5_PROPORTIONAL_SCALE) / total).clamp(1, 32768)
                };
                used += ww + gw;
                payload.extend_from_slice(&(ww as u16).to_le_bytes());
                payload.extend_from_slice(&(gw as u16).to_le_bytes());
            }
        }
    }

    // attr2 (2B) + separator line (type: u8, width_idx: u8, color: u32)
    payload.extend_from_slice(&0u16.to_le_bytes());
    payload.push(col.separator_line.style.to_hwp5());
    payload.push(BorderLineStyle::width_to_hwp5_index(
        col.separator_line.width,
    ));
    payload.extend_from_slice(&col.separator_line.color.to_hwp_bgr().to_le_bytes());
    // Ensure at least 16 bytes for backward-compatible minimum cold payload
    if payload.len() < 16 {
        payload.resize(16, 0);
    }
    write_ctrl_id(out, b"cold", level, &payload);
}

fn encode_rich_header_footer(out: &mut Vec<u8>, hf: &RichHeaderFooter, level: u16) {
    let cid = if hf.is_footer { b"foot" } else { b"head" };
    let target_val: u32 = match hf.apply_to {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    };
    let mut extra = target_val.to_le_bytes().to_vec();
    if let Some(raw) = &hf.raw_ctrl_extra {
        extra.extend_from_slice(raw);
    }
    write_ctrl_id(out, cid, level, &extra);

    let paras = if hf.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        hf.paragraphs.clone()
    };
    let mut lh = Vec::with_capacity(14);
    lh.extend_from_slice(&(paras.len() as u16).to_le_bytes());
    lh.extend_from_slice(&hf.list_attr.to_le_bytes());
    lh.extend_from_slice(&(hf.text_width.raw().max(0) as u32).to_le_bytes());
    lh.extend_from_slice(&(hf.text_height.raw().max(0) as u32).to_le_bytes());
    write_record(out, tags::LIST_HEADER, level + 1, &lh);
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 2, i + 1 == paras.len(), None, None);
    }
}

fn encode_header_footer(out: &mut Vec<u8>, hf: &HeaderFooter, level: u16) {
    let cid = if hf.is_footer { b"foot" } else { b"head" };
    let target_val: u32 = match hf.target {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    };
    write_ctrl_id(out, cid, level, &target_val.to_le_bytes());
    let paras = if hf.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        hf.paragraphs.clone()
    };
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 1, i + 1 == paras.len(), None, None);
    }
}

fn encode_rich_master_page(out: &mut Vec<u8>, mp: &RichMasterPage, level: u16) {
    let paras = if mp.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        mp.paragraphs.clone()
    };
    let mut lh = if let Some(raw) = &mp.raw_list_header {
        raw.clone()
    } else {
        let mut b = Vec::with_capacity(18);
        let target: u8 = match mp.apply_to {
            MasterPageTarget::Both => 0,
            MasterPageTarget::Even => 1,
            MasterPageTarget::Odd => 2,
            MasterPageTarget::LastPage => 3,
            MasterPageTarget::OptionalPage(_) => 4,
        };
        b.push(target);
        let mut flags = 0u8;
        if mp.overlap {
            flags |= 1 << 0;
        }
        if mp.replace_base {
            flags |= 1 << 1;
        }
        if mp.master_front {
            flags |= 1 << 2;
        }
        if mp.is_extension {
            flags |= 1 << 3;
        }
        b.push(flags);
        b.extend_from_slice(&(paras.len() as u16).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(mp.text_width.raw().max(0) as u32).to_le_bytes());
        b.extend_from_slice(&(mp.text_height.raw().max(0) as u32).to_le_bytes());
        b
    };
    if lh.len() < 8 {
        lh.resize(8, 0);
    }
    write_record(out, tags::LIST_HEADER, level, &lh);
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 1, i + 1 == paras.len(), None, None);
    }
}

fn encode_legacy_master_page(out: &mut Vec<u8>, mp: &MasterPage, level: u16) {
    let rich = RichMasterPage {
        apply_to: match mp.target {
            ApplyPageTarget::Both => MasterPageTarget::Both,
            ApplyPageTarget::Even => MasterPageTarget::Even,
            ApplyPageTarget::Odd => MasterPageTarget::Odd,
        },
        is_extension: mp.is_extension,
        overlap: mp.overlap,
        paragraphs: mp.paragraphs.clone(),
        ..RichMasterPage::default()
    };
    encode_rich_master_page(out, &rich, level);
}

fn encode_footnote(out: &mut Vec<u8>, fn_obj: &FootnoteObject, level: u16) {
    let cid = if fn_obj.is_endnote { b"en  " } else { b"fn  " };
    let mut extra = vec![0u8; 8];
    extra[0..2].copy_from_slice(&fn_obj.number.to_le_bytes());
    write_ctrl_id(out, cid, level, &extra);
    let paras = if fn_obj.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        fn_obj.paragraphs.clone()
    };
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 1, i + 1 == paras.len(), None, None);
    }
}

fn encode_legacy_field(out: &mut Vec<u8>, field: &FieldControl, cid: &[u8; 4], level: u16) {
    let cmd_src = if !field.name.is_empty() {
        field.name.as_str()
    } else {
        field.command.as_str()
    };
    let mut extra = vec![0u8; 5]; // props(4) + other_attr(1)
    write_wstring(&mut extra, cmd_src);
    // Undocumented 4-byte memo_index (i32 = 0) after field payload per Hancom spec erratum
    extra.extend_from_slice(&0i32.to_le_bytes());
    write_ctrl_id(out, cid, level, &extra);

    if !field.instruction.is_empty() || !field.command.is_empty() {
        let mut params = ParameterList {
            set_id: 0x001B,
            items: Vec::new(),
        };
        if !field.name.is_empty() {
            params.items.push(ParameterItem {
                item_id: 0x4000,
                name: Some("Name".to_string()),
                value: ParameterValue::BStr(field.name.clone()),
            });
        }
        if !field.instruction.is_empty() {
            params.items.push(ParameterItem {
                item_id: 0x4001,
                name: Some("Direction".to_string()),
                value: ParameterValue::BStr(field.instruction.clone()),
            });
        }
        if !field.command.is_empty() {
            params.items.push(ParameterItem {
                item_id: 0x4002,
                name: Some("Command".to_string()),
                value: ParameterValue::BStr(field.command.clone()),
            });
        }
        encode_parameter_list_record(out, &params, level + 1);
    }
}

fn encode_rich_field(
    text_u16: &mut Vec<u16>,
    ctrl_records: &mut Vec<Vec<u8>>,
    field: &RichFieldControl,
    level: u16,
) {
    let cid = if field.ctrl_id != [0; 4] {
        field.ctrl_id
    } else {
        field.kind.to_ctrl_id()
    };
    push_extended_token(text_u16, CTRL_CHAR_FIELD_BEGIN, &cid);
    text_u16.extend(field.text.encode_utf16());
    push_extended_token(text_u16, CTRL_CHAR_FIELD_END, &cid);

    let mut buf = Vec::new();
    let mut extra = Vec::new();
    extra.extend_from_slice(&field.properties.to_le_bytes());
    extra.push((field.extra_properties & 0xFF) as u8);
    let cmd_str = if !field.command.is_empty() {
        // ClickHere wstring token rule: trailing space on ClickHere command when needed
        if matches!(field.kind, crate::model::RichFieldKind::ClickHere)
            && !field.command.ends_with(' ')
        {
            format!("{} ", field.command)
        } else {
            field.command.clone()
        }
    } else {
        field.name.clone()
    };
    write_wstring(&mut extra, &cmd_str);
    extra.extend_from_slice(&field.instance_id.to_le_bytes());
    // Trailing 4-byte memo_index
    extra.extend_from_slice(&field.memo_index.to_le_bytes());
    write_ctrl_id(&mut buf, &cid, level, &extra);

    if !field.parameters.items.is_empty() {
        encode_parameter_list_record(&mut buf, &field.parameters, level + 1);
    }
    if !field.memo_paragraphs.is_empty() {
        let mut ml = Vec::with_capacity(8);
        ml.extend_from_slice(&field.memo_index.to_le_bytes());
        write_record(&mut buf, tags::MEMO_LIST, level + 1, &ml);
        for (i, p) in field.memo_paragraphs.iter().enumerate() {
            encode_paragraph(
                &mut buf,
                p,
                level + 2,
                i + 1 == field.memo_paragraphs.len(),
                None,
                None,
            );
        }
    }
    ctrl_records.push(buf);
}

fn encode_rich_inline_control(
    text_u16: &mut Vec<u16>,
    ctrl_records: &mut Vec<Vec<u8>>,
    rc: &RichInlineControl,
    level: u16,
) {
    match rc {
        RichInlineControl::Table(rt) => {
            push_extended_token(text_u16, CTRL_CHAR_DRAWING_TABLE, b"tbl ");
            let mut buf = Vec::new();
            encode_rich_table(&mut buf, rt, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::Shape(sh) => {
            let cid = match &sh.geometry {
                crate::model::DrawingGeometry::Equation(_) => b"eqed",
                crate::model::DrawingGeometry::Form(_) => b"form",
                crate::model::DrawingGeometry::Video(_) => b"vid ",
                _ => b"gso ",
            };
            push_extended_token(text_u16, CTRL_CHAR_DRAWING_TABLE, cid);
            let mut buf = Vec::new();
            encode_rich_shape(&mut buf, sh, level, true);
            ctrl_records.push(buf);
        }
        RichInlineControl::Field(f) => {
            encode_rich_field(text_u16, ctrl_records, f, level);
        }
        RichInlineControl::Ruby(ruby) => {
            push_extended_token(text_u16, CTRL_CHAR_DUTMAL_OVERLAP, b"tdut");
            let mut buf = Vec::new();
            encode_ruby(&mut buf, ruby, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::CharOverlap(co) => {
            push_extended_token(text_u16, CTRL_CHAR_DUTMAL_OVERLAP, b"tcps");
            let mut buf = Vec::new();
            encode_char_overlap(&mut buf, co, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::AutoNum(an) => {
            push_extended_token(text_u16, CTRL_CHAR_AUTO_NUMBER, b"atno");
            let mut buf = Vec::new();
            encode_auto_num(&mut buf, an, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::NewNum(nn) => {
            push_extended_token(text_u16, CTRL_CHAR_PAGE_CTRL, b"nwno");
            let mut buf = Vec::new();
            encode_new_num(&mut buf, nn, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::PageNumPos(pnp) => {
            push_extended_token(text_u16, CTRL_CHAR_PAGE_CTRL, b"pgnp");
            let mut buf = Vec::new();
            encode_page_num_pos(&mut buf, pnp, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::PageNumCtrl(pnc) => {
            push_extended_token(text_u16, CTRL_CHAR_PAGE_CTRL, b"pgct");
            let mut buf = Vec::new();
            encode_page_num_ctrl(&mut buf, pnc, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::PageHiding(ph) => {
            push_extended_token(text_u16, CTRL_CHAR_PAGE_CTRL, b"pghd");
            let mut buf = Vec::new();
            let bits = ph.to_hwp5_bits();
            write_ctrl_id(&mut buf, b"pghd", level, &bits.to_le_bytes());
            ctrl_records.push(buf);
        }
        RichInlineControl::ColumnDef(cd) => {
            push_extended_token(text_u16, CTRL_CHAR_SEC_COL_DEF, b"cold");
            let mut buf = Vec::new();
            encode_col_def(&mut buf, cd, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::HeaderFooter(hf) => {
            let cid = if hf.is_footer { b"foot" } else { b"head" };
            push_extended_token(text_u16, CTRL_CHAR_HEADER_FOOTER, cid);
            let mut buf = Vec::new();
            encode_rich_header_footer(&mut buf, hf, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::HiddenComment(hc) => {
            push_extended_token(text_u16, CTRL_CHAR_HIDDEN_COMMENT, b"tcmt");
            let mut buf = Vec::new();
            encode_hidden_comment(&mut buf, hc, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::Memo(memo) => {
            push_extended_token(text_u16, CTRL_CHAR_FIELD_BEGIN, b"%%me");
            push_extended_token(text_u16, CTRL_CHAR_FIELD_END, b"%%me");
            let mut buf = Vec::new();
            encode_memo(&mut buf, memo, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::Bookmark(bm) => {
            push_extended_token(text_u16, CTRL_CHAR_BOOKMARK_INDEX, b"bokm");
            let mut buf = Vec::new();
            encode_bookmark(&mut buf, bm, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::Hyperlink(hl) => {
            push_extended_token(text_u16, CTRL_CHAR_FIELD_BEGIN, b"%hlk");
            text_u16.extend(hl.text.encode_utf16());
            push_extended_token(text_u16, CTRL_CHAR_FIELD_END, b"%hlk");
            let mut buf = Vec::new();
            encode_hyperlink(&mut buf, hl, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::IndexMark(im) => {
            push_extended_token(text_u16, CTRL_CHAR_BOOKMARK_INDEX, b"idxm");
            let mut buf = Vec::new();
            encode_index_mark(&mut buf, im, level);
            ctrl_records.push(buf);
        }
        RichInlineControl::Unknown(unk) => {
            push_extended_token(text_u16, CTRL_CHAR_DRAWING_TABLE, &unk.ctrl_id);
            let mut buf = Vec::new();
            for raw in &unk.raw_records {
                raw.encode_to(&mut buf);
            }
            ctrl_records.push(buf);
        }
    }
}

fn encode_ruby(out: &mut Vec<u8>, ruby: &RubyText, level: u16) {
    let mut extra = Vec::new();
    write_wstring(&mut extra, &ruby.main_text);
    write_wstring(&mut extra, &ruby.ruby_text);
    extra.extend_from_slice(&u32::from(ruby.pos_type as u8).to_le_bytes());
    extra.extend_from_slice(&u32::from(ruby.sz_ratio).to_le_bytes());
    extra.extend_from_slice(&ruby.option.to_le_bytes());
    extra.extend_from_slice(&u32::from(ruby.align as u8).to_le_bytes());
    write_ctrl_id(out, b"tdut", level, &extra);
}

fn encode_char_overlap(out: &mut Vec<u8>, co: &CharOverlap, level: u16) {
    let mut extra = Vec::new();
    write_wstring(&mut extra, &co.chars);
    extra.push(co.border_type as u8);
    extra.push(co.inner_char_size.clamp(-128, 127) as i8 as u8);
    extra.push(co.expansion.clamp(-128, 127) as i8 as u8);
    extra.push(co.char_shape_ids.len().min(255) as u8);
    for &id in &co.char_shape_ids {
        extra.extend_from_slice(&u32::from(id).to_le_bytes());
    }
    write_ctrl_id(out, b"tcps", level, &extra);
}

fn encode_auto_num(out: &mut Vec<u8>, an: &AutoNum, level: u16) {
    let mut props: u16 =
        u16::from(an.kind.to_hwp5() & 0x0F) | (u16::from(an.format.to_hwp5()) << 4);
    if an.superscript {
        props |= 1 << 12;
    }
    let mut extra = Vec::with_capacity(12);
    extra.extend_from_slice(&props.to_le_bytes());
    extra.extend_from_slice(&an.assigned_number.to_le_bytes());
    extra.extend_from_slice(&(an.user_symbol.unwrap_or('\0') as u16).to_le_bytes());
    let pref = an.prefix.chars().next().unwrap_or('\0') as u16;
    let suff = an.suffix.chars().next().unwrap_or('\0') as u16;
    extra.extend_from_slice(&pref.to_le_bytes());
    extra.extend_from_slice(&suff.to_le_bytes());
    write_ctrl_id(out, b"atno", level, &extra);
}

fn encode_new_num(out: &mut Vec<u8>, nn: &NewNum, level: u16) {
    let mut extra = Vec::with_capacity(4);
    extra.extend_from_slice(&u16::from(nn.kind.to_hwp5()).to_le_bytes());
    extra.extend_from_slice(&nn.number.to_le_bytes());
    write_ctrl_id(out, b"nwno", level, &extra);
}

fn encode_page_num_pos(out: &mut Vec<u8>, pnp: &PageNumPos, level: u16) {
    let mut flags: u32 =
        u32::from(pnp.format.to_hwp5()) | (u32::from(pnp.position.to_hwp5() & 0x0F) << 8);
    if pnp.dash {
        flags |= 1 << 12;
    }
    let mut extra = Vec::with_capacity(12);
    extra.extend_from_slice(&flags.to_le_bytes());
    extra.extend_from_slice(&(pnp.user_symbol.unwrap_or('\0') as u16).to_le_bytes());
    let pref = pnp.prefix.chars().next().unwrap_or('\0') as u16;
    let suff = pnp.suffix.chars().next().unwrap_or('\0') as u16;
    let side = pnp.side_char.unwrap_or('\0') as u16;
    extra.extend_from_slice(&pref.to_le_bytes());
    extra.extend_from_slice(&suff.to_le_bytes());
    extra.extend_from_slice(&side.to_le_bytes());
    write_ctrl_id(out, b"pgnp", level, &extra);
}

fn encode_page_num_ctrl(out: &mut Vec<u8>, pnc: &PageNumCtrl, level: u16) {
    let val: u32 = match pnc.page_starts_on {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    };
    write_ctrl_id(out, b"pgct", level, &val.to_le_bytes());
}

fn encode_hidden_comment(out: &mut Vec<u8>, hc: &HiddenComment, level: u16) {
    write_ctrl_id(out, b"tcmt", level, &[]);
    let paras = if hc.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        hc.paragraphs.clone()
    };
    let mut lh = vec![0u8; 6];
    lh[0..2].copy_from_slice(&(paras.len() as u16).to_le_bytes());
    write_record(out, tags::LIST_HEADER, level + 1, &lh);
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 2, i + 1 == paras.len(), None, None);
    }
}

fn encode_memo(out: &mut Vec<u8>, memo: &MemoEntry, level: u16) {
    let mut extra = Vec::new();
    extra.extend_from_slice(&0u32.to_le_bytes());
    extra.push(0);
    write_wstring(&mut extra, &memo.author);
    extra.extend_from_slice(&memo.number.to_le_bytes());
    extra.extend_from_slice(&memo.number.to_le_bytes()); // memo_index
    write_ctrl_id(out, b"%%me", level, &extra);

    let mut ml = Vec::with_capacity(8);
    ml.extend_from_slice(&memo.number.to_le_bytes());
    write_record(out, tags::MEMO_LIST, level + 1, &ml);
    let paras = if memo.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        memo.paragraphs.clone()
    };
    let mut lh = vec![0u8; 6];
    lh[0..2].copy_from_slice(&(paras.len() as u16).to_le_bytes());
    write_record(out, tags::LIST_HEADER, level + 1, &lh);
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 2, i + 1 == paras.len(), None, None);
    }
}

fn encode_bookmark(out: &mut Vec<u8>, bm: &BookmarkControl, level: u16) {
    write_ctrl_id(out, b"bokm", level, &[]);
    let params = ParameterList {
        set_id: 0x001B,
        items: vec![ParameterItem {
            item_id: 0x4000,
            name: Some("BookmarkName".to_string()),
            value: ParameterValue::BStr(bm.name.clone()),
        }],
    };
    encode_parameter_list_record(out, &params, level + 1);
}

fn encode_hyperlink(out: &mut Vec<u8>, hl: &HyperlinkControl, level: u16) {
    let mut extra = vec![0u8; 5];
    let cmd = format!("{};1;0;0;", hl.url);
    write_wstring(&mut extra, &cmd);
    extra.extend_from_slice(&0i32.to_le_bytes()); // memo_index
    write_ctrl_id(out, b"%hlk", level, &extra);
}

fn encode_index_mark(out: &mut Vec<u8>, im: &IndexMarkControl, level: u16) {
    let mut extra = Vec::new();
    write_wstring(&mut extra, &im.first_key);
    write_wstring(&mut extra, &im.second_key);
    write_ctrl_id(out, b"idxm", level, &extra);
}

fn encode_table(out: &mut Vec<u8>, tbl: &Table, level: u16) {
    let rich = RichTable::from(tbl);
    encode_rich_table(out, &rich, level);
}

fn encode_rich_table(out: &mut Vec<u8>, tbl: &RichTable, level: u16) {
    let mut common = tbl.common.clone();
    common.out_margin = tbl.outer_margin;
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"tbl ", level, &extra);

    if let Some(cap) = tbl.caption.as_ref().or(tbl.common.caption.as_ref()) {
        encode_caption(out, cap, level + 1);
    }

    // TABLE (0x4D)
    let mut tdata = Vec::new();
    let tbl_flags = tbl.encode_hwp5_table_attr();
    tdata.extend_from_slice(&tbl_flags.to_le_bytes());
    tdata.extend_from_slice(&tbl.row_count.to_le_bytes());
    tdata.extend_from_slice(&tbl.col_count.to_le_bytes());
    tdata.extend_from_slice(&(tbl.cell_spacing.raw() as i16).to_le_bytes());
    // 4 x i16 inner_margin (L, R, T, B)
    tdata.extend_from_slice(&(tbl.inner_margin.left.raw() as i16).to_le_bytes());
    tdata.extend_from_slice(&(tbl.inner_margin.right.raw() as i16).to_le_bytes());
    tdata.extend_from_slice(&(tbl.inner_margin.top.raw() as i16).to_le_bytes());
    tdata.extend_from_slice(&(tbl.inner_margin.bottom.raw() as i16).to_le_bytes());
    for row in &tbl.rows {
        tdata.extend_from_slice(&(row.len() as u16).to_le_bytes());
    }
    tdata.extend_from_slice(&tbl.border_fill_id.to_le_bytes());
    if !tbl.zones.is_empty() {
        tdata.extend_from_slice(&(tbl.zones.len() as u16).to_le_bytes());
        for z in &tbl.zones {
            tdata.extend_from_slice(&z.start_col.to_le_bytes());
            tdata.extend_from_slice(&z.start_row.to_le_bytes());
            tdata.extend_from_slice(&z.end_col.to_le_bytes());
            tdata.extend_from_slice(&z.end_row.to_le_bytes());
            tdata.extend_from_slice(&z.border_fill_id.to_le_bytes());
        }
    }
    if !tbl.raw_table_extra.is_empty() {
        tdata.extend_from_slice(&tbl.raw_table_extra);
    }
    write_record(out, tags::TABLE, level + 1, &tdata);

    // Cell LIST_HEADER (0x48) + nested paragraphs (including nested tables!)
    for row in &tbl.rows {
        for rcell in row {
            let cell = &rcell.cell;
            let cparas = if cell.paragraphs.is_empty() {
                vec![Paragraph::default()]
            } else {
                cell.paragraphs.clone()
            };
            let mut lh = vec![0u8; 34];
            lh[0..2].copy_from_slice(&(cparas.len() as u16).to_le_bytes());
            // Upper-16-bit list_props: text_direction (16..18), line_wrap (19..20), vert_align (21..22)
            let list_props = rcell.encode_hwp5_list_attr();
            lh[2..6].copy_from_slice(&list_props.to_le_bytes());
            // Extended flags: bit 2 (0x04) = is_header, bit 1 (0x02) = protect
            if cell.is_header {
                lh[6] |= 0x04;
            }
            if rcell.protect {
                lh[6] |= 0x02;
            }
            lh[8..10].copy_from_slice(&cell.col.to_le_bytes());
            lh[10..12].copy_from_slice(&cell.row.to_le_bytes());
            lh[12..14].copy_from_slice(&cell.col_span.to_le_bytes());
            lh[14..16].copy_from_slice(&cell.row_span.to_le_bytes());
            lh[16..20].copy_from_slice(&(cell.width.raw().max(0) as u32).to_le_bytes());
            lh[20..24].copy_from_slice(&(cell.height.raw().max(0) as u32).to_le_bytes());
            lh[24..26].copy_from_slice(&(cell.margin.left.raw() as i16).to_le_bytes());
            lh[26..28].copy_from_slice(&(cell.margin.right.raw() as i16).to_le_bytes());
            lh[28..30].copy_from_slice(&(cell.margin.top.raw() as i16).to_le_bytes());
            lh[30..32].copy_from_slice(&(cell.margin.bottom.raw() as i16).to_le_bytes());
            lh[32..34].copy_from_slice(&cell.border_fill_id.to_le_bytes());
            if let Some(extra) = &rcell.raw_list_extra {
                lh.extend_from_slice(extra);
            }
            write_record(out, tags::LIST_HEADER, level + 1, &lh);

            for (pi, cp) in cparas.iter().enumerate() {
                encode_paragraph(out, cp, level + 2, pi + 1 == cparas.len(), None, None);
            }

            if cell.formula.is_some() || rcell.field_name.is_some() {
                let mut params = ParameterList {
                    set_id: 0x001B,
                    items: Vec::new(),
                };
                if let Some(f) = &cell.formula {
                    params.items.push(ParameterItem {
                        item_id: 0x4000,
                        name: Some("Formula".to_string()),
                        value: ParameterValue::BStr(f.clone()),
                    });
                }
                if let Some(name) = &rcell.field_name {
                    params.items.push(ParameterItem {
                        item_id: 0x4001,
                        name: Some("FieldName".to_string()),
                        value: ParameterValue::BStr(name.clone()),
                    });
                }
                encode_parameter_list_record(out, &params, level + 2);
            }
        }
    }
}

pub(crate) fn write_ctrl_id(out: &mut Vec<u8>, ctrl_id: &[u8; 4], level: u16, extra: &[u8]) {
    let mut payload = Vec::with_capacity(4 + extra.len());
    payload.extend_from_slice(&ctrl_id_to_wire(*ctrl_id));
    payload.extend_from_slice(extra);
    write_record(out, tags::CTRL_HEADER, level, &payload);
}

fn push_extended_token(buf: &mut Vec<u16>, ch: u16, ctrl_id: &[u8; 4]) {
    buf.push(ch);
    buf.push(u16::from_le_bytes([ctrl_id[3], ctrl_id[2]]));
    buf.push(u16::from_le_bytes([ctrl_id[1], ctrl_id[0]]));
    buf.extend_from_slice(&[0, 0, 0, 0]);
    buf.push(ch);
}

fn push_tab_token(buf: &mut Vec<u16>) {
    // 8 UTF-16LE units: 0x0009 + 6 payload units + closing 0x0009
    buf.push(CTRL_CHAR_TAB);
    buf.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    buf.push(CTRL_CHAR_TAB);
}

fn compute_para_control_mask(units: &[u16]) -> u32 {
    let mut mask = 0u32;
    let mut i = 0usize;
    while i < units.len() {
        let ch = units[i];
        match ch {
            // 8-unit extended & inline controls
            1..=9 | 11 | 12 | 14..=23 => {
                mask |= 1u32 << ch;
                i = (i + 8).min(units.len());
            }
            // 1-unit controls (line break, hyphen, fixed/non-breaking space) — exclude para-end 13
            10 | 24..=31 => {
                mask |= 1u32 << ch;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    mask
}

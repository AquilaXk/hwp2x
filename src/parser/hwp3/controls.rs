//! HWP 3.x paragraph stream parser and complete special control code (`0..=31`) decoder.
//!
//! Covers all HWP 3.x inline/extended controls:
//! - `5` Field codes (Date, Formula, ClickHere, MailMerge, Summary, Hyperlink, CrossRef, UserInfo)
//! - `6` Bookmark
//! - `7`/`8` Date format / Date string
//! - `9` Tab (4 `hnchar` slots + `TabExtendedPayload`)
//! - `10` Table (merged cells `col_span`/`row_span`, borders/shading, caption -> `Table` + `RichTable`),
//!   TextBox (`TextBoxObject`), Equation (`EquationObject` + `RichEquationObject`), Button (`FormObject`)
//! - `11` Picture (348B header + crop/scale/border/caption -> `PictureObject` + `RichPictureObject`),
//!   Embedded Drawing Object tree (Line, Rect, Ellipse, Arc, Polygon, Curve, Group, TextBox -> `ShapeObject` + `RichShapeObject`),
//!   OLE (`OleObject`)
//! - `14` Horizontal rule / Line
//! - `15` Hidden comment (`HiddenComment`)
//! - `16` Header / Footer (`HeaderFooter` + `RichHeaderFooter`)
//! - `17` Footnote / Endnote (`FootnoteObject`)
//! - `18`/`19` Auto-numbering (`AutoNum`) / New numbering (`NewNum`)
//! - `20`/`21` Page Number Position (`PageNumPos`) / Page Hide (`PageHidingFlags`) & Odd/Even (`PageNumCtrl`)
//! - `22` MailMerge, `23`/`26` CharOverlap / IndexMark, `24`/`25` CharOverlap / Hyphen / TitleMark,
//!   `28` Outline Numbering, `29` Dutmal/Ruby, `30` Hyphen/NBSP, `31` NBSP/FWSP.

use crate::model::{
    ApplyPageTarget, ArcShape, ArcType, AutoNum, AutoNumKind, BookmarkControl, Caption,
    CaptionSide, CharOverlap, CharOverlapBorder, CommonObjAttr, ContainerShape, CropInfo,
    CurveSegmentType, CurveShape, DocInfo, DocInfoExt, DrawingAspect, DrawingGeometry,
    EllipseShape, EquationLineMode, EquationObject, FillBrush, FootnoteObject, FormControlKind,
    FormObject, HeaderFooter, HiddenComment, IndexMarkControl, InlineControl, LineShape, NewNum,
    NumberFormat, OleObject, PageHidingFlags, PageNumCtrl, PageNumPos, PageNumPosition, Paragraph,
    ParagraphExt, PictureObject, PolygonShape, RectShape, RichBorderEdge, RichEquationObject,
    RichFieldControl, RichFieldKind, RichHeaderFooter, RichInlineControl, RichPictureObject,
    RichShapeObject, RichTable, RichTableCell, RubyAlign, RubyPosition, RubyText, Run, Section,
    SectionDef, ShapeBorderLine, ShapeComponentAttr, ShapeKind, ShapeObject, ShapeTextBox,
    SolidFill, TabExtendedPayload, TableCell, TextBoxObject, TextWrapMode, TitleMark,
    VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;

use super::johab::{decode_hnchar_field, decode_hnchar_u16s, decode_kssm_str, push_hnchar};
use super::records::{
    CHAR_SHAPE_LEN, HWP3_UNIT_TO_HWPUNIT, Hwp3CharShapeRaw, Hwp3ParaHeader, LINE_SEG_LEN,
    PARA_HEADER_LEN, PARA_SHAPE_LEN, ParsedTrailingInfoBlocks, hwp3_palette_color,
    intern_border_fill, intern_char_shape, intern_para_shape, map_hwp3_border_line,
    parse_hwp3_line_segs, parse_hwp3_para_shape, read_i16_le, read_u16_le, read_u32_le,
};

const MAX_PARAS_PER_LIST: usize = 50_000;
const MAX_RECURSION_DEPTH: usize = 8;

/// Mutable parse state threaded across the structured HWP 3.x paragraph & control tree.
pub struct Hwp3BodyContext<'a> {
    pub doc_info: &'a mut DocInfo,
    pub doc_info_ext: &'a mut DocInfoExt,
    pub sec: &'a mut Section,
    pub sec_def: &'a mut SectionDef,
    pub paragraph_exts: &'a mut BTreeMap<(usize, usize), ParagraphExt>,
    pub rich_tables: &'a mut BTreeMap<u32, RichTable>,
    pub cur_ps_id: u16,
    pub next_table_id: u32,
}

impl<'a> Hwp3BodyContext<'a> {
    pub fn alloc_table_id(&mut self) -> u32 {
        let id = self.next_table_id;
        self.next_table_id = self.next_table_id.saturating_add(1);
        id
    }
}

/// Parse a structured HWP 3.x paragraph list terminated by a 43-byte `n_chars == 0` sentinel.
pub fn parse_hwp3_para_list(
    body: &[u8],
    pos: &mut usize,
    ctx: &mut Hwp3BodyContext<'_>,
    depth: usize,
) -> Vec<Paragraph> {
    if depth > MAX_RECURSION_DEPTH {
        return Vec::new();
    }
    let mut paras = Vec::new();

    while *pos + PARA_HEADER_LEN <= body.len() && paras.len() < MAX_PARAS_PER_LIST {
        let Some(hdr) = Hwp3ParaHeader::parse(&body[*pos..*pos + PARA_HEADER_LEN]) else {
            break;
        };
        *pos += PARA_HEADER_LEN;

        // End-of-paragraph-list sentinel
        if hdr.n_chars == 0 {
            break;
        }

        // Optional inline 187-byte ParaShape when prev_para_shape == 0
        if hdr.prev_para_shape == 0 {
            if *pos + PARA_SHAPE_LEN > body.len() {
                break;
            }
            let ps = parse_hwp3_para_shape(
                &body[*pos..*pos + PARA_SHAPE_LEN],
                ctx.doc_info,
                ctx.doc_info_ext,
            );
            ctx.cur_ps_id = intern_para_shape(ctx.doc_info, ps);
            *pos += PARA_SHAPE_LEN;
        }

        // Precomputed LineSeg array (14 bytes per line)
        let Some(line_bytes) = hdr.n_lines.checked_mul(LINE_SEG_LEN) else {
            break;
        };
        if *pos + line_bytes > body.len() {
            break;
        }
        let line_segs = parse_hwp3_line_segs(&body[*pos..*pos + line_bytes], hdr.n_lines);
        *pos += line_bytes;

        // Per-character CharShape table if char_shape_included
        let mut char_shapes: Vec<Hwp3CharShapeRaw> = Vec::new();
        if hdr.char_shape_included {
            char_shapes.reserve(hdr.n_chars.min(4096));
            let mut active = hdr.default_char_shape.clone();
            let mut ok = true;
            for _ in 0..hdr.n_chars {
                if *pos >= body.len() {
                    ok = false;
                    break;
                }
                let flag = body[*pos];
                *pos += 1;
                if flag == 0 {
                    if *pos + CHAR_SHAPE_LEN > body.len() {
                        ok = false;
                        break;
                    }
                    active = Hwp3CharShapeRaw::parse(&body[*pos..*pos + CHAR_SHAPE_LEN]);
                    *pos += CHAR_SHAPE_LEN;
                }
                char_shapes.push(active.clone());
            }
            if !ok {
                break;
            }
        }

        let para_idx = paras.len();
        let mut para = Paragraph {
            id: para_idx as u32,
            para_shape_id: ctx.cur_ps_id,
            style_id: hdr.style_id,
            page_break: hdr.page_break(),
            column_break: hdr.column_break(),
            runs: Vec::new(),
            line_segs,
        };
        let mut para_ext = ParagraphExt {
            column_break_mask: para.column_break_mask(),
            raw_header_extra: Some(hdr.raw_bytes.to_vec()),
            ..ParagraphExt::default()
        };

        let mut text_buf = String::new();
        let default_cs_id = intern_char_shape(ctx.doc_info, hdr.default_char_shape.clone());
        let mut cur_run_cs = default_cs_id;
        let mut consumed = 0usize;

        while consumed < hdr.n_chars && *pos + 2 <= body.len() {
            let cs_id = if let Some(cs_raw) = char_shapes.get(consumed) {
                intern_char_shape(ctx.doc_info, cs_raw.clone())
            } else {
                default_cs_id
            };
            let code = read_u16_le(body, *pos);
            *pos += 2;
            consumed += 1;

            if code == 0x000D {
                break;
            }

            if code < 0x0020 {
                handle_special_control(
                    code,
                    body,
                    pos,
                    &mut consumed,
                    hdr.n_chars,
                    cs_id,
                    &mut para,
                    &mut para_ext,
                    &mut text_buf,
                    &mut cur_run_cs,
                    ctx,
                    depth,
                );
                continue;
            }

            // Regular hnchar (ASCII, Johab Hangul, Old Hangul Jamo sequence, symbols, Hanja)
            if cs_id != cur_run_cs && !text_buf.is_empty() {
                para.runs
                    .push(Run::text(cur_run_cs, std::mem::take(&mut text_buf)));
            }
            cur_run_cs = cs_id;
            push_hnchar(&mut text_buf, code);
        }

        flush_text_run(&mut para, &mut text_buf, cur_run_cs);
        if depth == 0
            && (!para_ext.rich_controls.is_empty()
                || !para_ext.tab_extended.is_empty()
                || !para_ext.title_marks.is_empty()
                || para_ext.column_break_mask != 0
                || para_ext.raw_header_extra.is_some())
        {
            ctx.paragraph_exts.insert((0, para_idx), para_ext);
        }
        paras.push(para);
    }

    paras
}

#[allow(clippy::too_many_arguments)]
fn handle_special_control(
    code: u16,
    body: &[u8],
    pos: &mut usize,
    consumed: &mut usize,
    n_chars: usize,
    cs_id: u16,
    para: &mut Paragraph,
    para_ext: &mut ParagraphExt,
    text_buf: &mut String,
    cur_run_cs: &mut u16,
    ctx: &mut Hwp3BodyContext<'_>,
    depth: usize,
) {
    match code {
        0x0005 => {
            // Field code: 4 slots + u32 length + payload
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            if *pos + 4 <= body.len() {
                let flen = read_u32_le(body, *pos) as usize;
                *pos += 4;
                let end = pos.saturating_add(flen).min(body.len());
                let payload = &body[*pos..end];
                *pos = end;
                let rich_field = parse_hwp3_field_payload(payload);
                let legacy = rich_field.to_legacy();
                para.runs
                    .push(Run::control(cs_id, InlineControl::Field(legacy)));
                para_ext
                    .rich_controls
                    .push(RichInlineControl::Field(Box::new(rich_field)));
            }
        }
        0x0006 => {
            // Bookmark: 3 slots + 34B (16 hnchars name + 2B type)
            let _slots = read_control_slots(body, pos, consumed, n_chars, 2);
            if *pos + 34 <= body.len() {
                let name = decode_hnchar_field(&body[*pos..*pos + 32]);
                *pos += 34;
                if !name.is_empty() {
                    para_ext
                        .rich_controls
                        .push(RichInlineControl::Bookmark(BookmarkControl { name }));
                }
            } else {
                *pos = (*pos + 34).min(body.len());
            }
        }
        0x0007 => {
            // Date format: 3 slots + 40B (20 hnchars format string)
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 2);
            if *pos + 40 <= body.len() {
                let fmt = decode_hnchar_field(&body[*pos..*pos + 40]);
                *pos += 40;
                let rf = RichFieldControl {
                    kind: RichFieldKind::Date,
                    name: "date_format".to_string(),
                    command: fmt.clone(),
                    text: fmt,
                    dirty: true,
                    ..RichFieldControl::default()
                };
                para.runs
                    .push(Run::control(cs_id, InlineControl::Field(rf.to_legacy())));
                para_ext
                    .rich_controls
                    .push(RichInlineControl::Field(Box::new(rf)));
            } else {
                *pos = (*pos + 40).min(body.len());
            }
        }
        0x0008 => {
            // Date string: 3 slots + 46B (40B format + 6B timestamp)
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 2);
            if *pos + 46 <= body.len() {
                let fmt = decode_hnchar_field(&body[*pos..*pos + 40]);
                let year = read_u16_le(body, *pos + 40);
                let month = body[*pos + 42];
                let day = body[*pos + 43];
                *pos += 46;
                let text = if year > 0 && (1..=12).contains(&month) && (1..=31).contains(&day) {
                    format!("{year:04}-{month:02}-{day:02}")
                } else {
                    fmt.clone()
                };
                let rf = RichFieldControl {
                    kind: RichFieldKind::DocDate,
                    name: "date_string".to_string(),
                    command: fmt,
                    text,
                    dirty: true,
                    ..RichFieldControl::default()
                };
                para.runs
                    .push(Run::control(cs_id, InlineControl::Field(rf.to_legacy())));
                para_ext
                    .rich_controls
                    .push(RichInlineControl::Field(Box::new(rf)));
            } else {
                *pos = (*pos + 46).min(body.len());
            }
        }
        0x0009 => {
            // Tab: 4 hnchar slots ([0x0009, width, kind_leader, 0x0009])
            let tab_pos = consumed.saturating_sub(1) as u32;
            flush_text_run(para, text_buf, *cur_run_cs);
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            para.runs.push(Run::control(cs_id, InlineControl::Tab));
            let mut extra_units = [0u16; 7];
            extra_units[0] = slots[0];
            extra_units[1] = slots[1];
            extra_units[6] = 0x0009;
            para_ext.tab_extended.push(TabExtendedPayload {
                pos: tab_pos,
                extra_units,
            });
        }
        0x000A => {
            // Box: Table (0) / TextBox (1) / Equation (2) / Button (3)
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            parse_hwp3_box_control(body, pos, cs_id, para, para_ext, ctx, depth + 1);
        }
        0x000B => {
            // Picture / Embedded Drawing / OLE: 4 slots + 348B header + extra_len + caption para list
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            parse_hwp3_picture_control(body, pos, cs_id, para, para_ext, ctx, depth + 1);
        }
        0x000E => {
            // Horizontal rule / Line: 4 slots + 84B
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            if *pos + 84 <= body.len() {
                let hdr = &body[*pos..*pos + 84];
                *pos += 84;
                let w = HwpUnit::new(i32::from(read_u16_le(hdr, 42).max(1)) * HWP3_UNIT_TO_HWPUNIT);
                let h = HwpUnit::new(i32::from(read_u16_le(hdr, 44).max(1)) * HWP3_UNIT_TO_HWPUNIT);
                let line_style = map_hwp3_border_line(hdr[80]);
                let color = hwp3_palette_color(hdr[82]);
                let shape = ShapeObject {
                    kind: ShapeKind::Line,
                    width: w,
                    height: h,
                    stroke_color: color,
                    stroke_width: HwpUnit::from_mm(0.25),
                    points: vec![(HwpUnit::ZERO, HwpUnit::ZERO), (w, HwpUnit::ZERO)],
                    treat_as_char: true,
                    wrap_mode: TextWrapMode::TopAndBottom,
                    ..ShapeObject::default()
                };
                para.runs
                    .push(Run::control(cs_id, InlineControl::Shape(Box::new(shape))));
                let rich_shape = RichShapeObject {
                    common: CommonObjAttr {
                        treat_as_char: true,
                        width: w,
                        height: h,
                        ..CommonObjAttr::default()
                    },
                    component: ShapeComponentAttr {
                        ctrl_id: *b"$lin",
                        original_width: w,
                        original_height: h,
                        current_width: w.raw(),
                        current_height: h.raw(),
                        border_line: ShapeBorderLine {
                            color,
                            style: line_style,
                            ..ShapeBorderLine::default()
                        },
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Line(LineShape {
                        start: (0, 0),
                        end: (w.raw(), 0),
                        ..LineShape::default()
                    }),
                };
                para_ext
                    .rich_controls
                    .push(RichInlineControl::Shape(Box::new(rich_shape)));
            } else {
                *pos = (*pos + 84).min(body.len());
            }
        }
        0x000F => {
            // Hidden comment: 4 slots + 8B + nested paragraph list
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let raw = if *pos + 8 <= body.len() {
                let r = body[*pos..*pos + 8].to_vec();
                *pos += 8;
                Some(r)
            } else {
                *pos = (*pos + 8).min(body.len());
                None
            };
            let nested = parse_hwp3_para_list(body, pos, ctx, depth + 1);
            para_ext
                .rich_controls
                .push(RichInlineControl::HiddenComment(Box::new(HiddenComment {
                    paragraphs: nested,
                    raw_data: raw,
                })));
        }
        0x0010 => {
            // Header / Footer: 4 slots + 10B + nested paragraph list
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            if *pos + 10 <= body.len() {
                let raw_ctrl = body[*pos..*pos + 10].to_vec();
                let hf_type = body[*pos + 8];
                let hf_target = body[*pos + 9];
                *pos += 10;
                let nested = parse_hwp3_para_list(body, pos, ctx, depth + 1);
                if !nested.is_empty() {
                    let target = match hf_target {
                        1 => ApplyPageTarget::Even,
                        2 => ApplyPageTarget::Odd,
                        _ => ApplyPageTarget::Both,
                    };
                    let is_footer = hf_type == 1;
                    let legacy_hf = HeaderFooter {
                        is_footer,
                        target,
                        paragraphs: nested.clone(),
                    };
                    let rich_hf = RichHeaderFooter {
                        is_footer,
                        apply_to: target,
                        paragraphs: nested,
                        raw_ctrl_extra: Some(raw_ctrl),
                        ..RichHeaderFooter::default()
                    };
                    if is_footer {
                        ctx.sec.footers.push(legacy_hf);
                        ctx.sec_def.footers.push(rich_hf.clone());
                    } else {
                        ctx.sec.headers.push(legacy_hf);
                        ctx.sec_def.headers.push(rich_hf.clone());
                    }
                    para_ext
                        .rich_controls
                        .push(RichInlineControl::HeaderFooter(Box::new(rich_hf)));
                }
            }
        }
        0x0011 => {
            // Footnote / Endnote: 4 slots + 14B + nested paragraph list
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let (number, is_endnote) = if *pos + 14 <= body.len() {
                let num = read_u16_le(body, *pos + 8).max(1);
                let kind = read_u16_le(body, *pos + 10);
                *pos += 14;
                (num, kind != 0)
            } else {
                *pos = (*pos + 14).min(body.len());
                (1, false)
            };
            let nested = parse_hwp3_para_list(body, pos, ctx, depth + 1);
            para.runs.push(Run::control(
                cs_id,
                InlineControl::Footnote(Box::new(FootnoteObject {
                    number,
                    is_endnote,
                    paragraphs: nested,
                })),
            ));
        }
        0x0012 => {
            // Auto-numbering: 4 slots ([18, kind_and_fmt, assigned_num, 18])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let kind = AutoNumKind::from_hwp5((slots[0] & 0x0F) as u8);
            let format = map_hwp3_num_format(((slots[0] >> 4) & 0x1F) as u8);
            para_ext
                .rich_controls
                .push(RichInlineControl::AutoNum(AutoNum {
                    kind,
                    format,
                    assigned_number: slots[1],
                    ..AutoNum::default()
                }));
        }
        0x0013 => {
            // New numbering: 4 slots ([19, kind, new_number, 19])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let kind = AutoNumKind::from_hwp5((slots[0] & 0x0F) as u8);
            para_ext
                .rich_controls
                .push(RichInlineControl::NewNum(NewNum {
                    kind,
                    number: slots[1],
                }));
        }
        0x0014 => {
            // Page number position: 4 slots ([20, pos_and_fmt, side_char, 20])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let pos_code = (slots[0] & 0x0F) as u8;
            let fmt_code = ((slots[0] >> 4) & 0x1F) as u8;
            let position = PageNumPosition::from_hwp5(pos_code);
            let format = map_hwp3_num_format(fmt_code);
            let side_char = if slots[1] >= 0x20 {
                char::from_u32(u32::from(slots[1]))
            } else {
                None
            };
            let dash = side_char == Some('-');
            para_ext
                .rich_controls
                .push(RichInlineControl::PageNumPos(PageNumPos {
                    format,
                    position,
                    side_char,
                    dash,
                    ..PageNumPos::default()
                }));
        }
        0x0015 => {
            // Page Hide / Odd-Even control: 4 slots ([21, flags, target, 21])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let raw_flags = slots[0];
            let hiding = PageHidingFlags {
                hide_header: (raw_flags & 0x01) != 0,
                hide_footer: (raw_flags & 0x02) != 0,
                hide_page_num: (raw_flags & 0x04) != 0,
                hide_border: (raw_flags & 0x08) != 0,
                hide_fill: (raw_flags & 0x10) != 0,
                hide_master_page: (raw_flags & 0x20) != 0,
            };
            ctx.sec_def.page_hiding = hiding;
            para_ext
                .rich_controls
                .push(RichInlineControl::PageHiding(hiding));
            if slots[1] != 0 {
                let starts_on = match slots[1] {
                    1 => ApplyPageTarget::Odd,
                    2 => ApplyPageTarget::Even,
                    _ => ApplyPageTarget::Both,
                };
                para_ext
                    .rich_controls
                    .push(RichInlineControl::PageNumCtrl(PageNumCtrl {
                        page_starts_on: starts_on,
                    }));
            }
        }
        0x0016 => {
            // Mail Merge: 4 slots + 20B field name
            flush_text_run(para, text_buf, *cur_run_cs);
            let _slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let field_name = if *pos + 20 <= body.len() {
                let s = decode_kssm_str(&body[*pos..*pos + 20]);
                *pos += 20;
                s
            } else {
                *pos = (*pos + 20).min(body.len());
                String::new()
            };
            let rf = RichFieldControl {
                kind: RichFieldKind::MailMerge,
                name: field_name.clone(),
                command: field_name.clone(),
                text: field_name,
                dirty: true,
                ..RichFieldControl::default()
            };
            para.runs
                .push(Run::control(cs_id, InlineControl::Field(rf.to_legacy())));
            para_ext
                .rich_controls
                .push(RichInlineControl::Field(Box::new(rf)));
        }
        0x0017 => {
            // Index Mark / Char Overlap (5 slots: [23, s1, s2, s3, 23])
            let slots = read_control_slots(body, pos, consumed, n_chars, 4);
            let mut chars = String::new();
            for &s in &slots[..3] {
                if s >= 0x0020 {
                    push_hnchar(&mut chars, s);
                }
            }
            if !chars.is_empty() {
                para_ext
                    .rich_controls
                    .push(RichInlineControl::CharOverlap(CharOverlap {
                        chars,
                        border_type: CharOverlapBorder::None,
                        inner_char_size: 100,
                        expansion: 100,
                        char_shape_ids: vec![cs_id],
                    }));
            } else {
                para_ext
                    .rich_controls
                    .push(RichInlineControl::IndexMark(IndexMarkControl::default()));
            }
        }
        0x0018 => {
            // Char Overlap / Hyphen (4 slots: [24, s1, s2, 24])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            if slots[0] >= 0x0020 && slots[1] >= 0x0020 {
                let mut chars = String::new();
                push_hnchar(&mut chars, slots[0]);
                push_hnchar(&mut chars, slots[1]);
                para_ext
                    .rich_controls
                    .push(RichInlineControl::CharOverlap(CharOverlap {
                        chars,
                        border_type: CharOverlapBorder::None,
                        inner_char_size: 100,
                        expansion: 100,
                        char_shape_ids: vec![cs_id],
                    }));
            } else {
                push_styled_char(para, text_buf, cur_run_cs, cs_id, '-');
            }
        }
        0x0019 => {
            // Hyphen / TitleMark (4 slots: [25, s1, s2, 25])
            let mark_pos = consumed.saturating_sub(1) as u32;
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            if slots[0] == 0 && slots[1] == 0 {
                para_ext.title_marks.push(TitleMark {
                    pos: mark_pos,
                    ignore: false,
                });
            } else {
                push_styled_char(para, text_buf, cur_run_cs, cs_id, '-');
            }
        }
        0x001A => {
            // Index Mark (4 slots: [26, key1_len_or_0, key2_len_or_0, 26])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let mut first_key = String::new();
            let mut second_key = String::new();
            let k1_bytes = usize::from(slots[0]).saturating_mul(2);
            let k2_bytes = usize::from(slots[1]).saturating_mul(2);
            if k1_bytes > 0 && k1_bytes <= 256 && *pos + k1_bytes + k2_bytes <= body.len() {
                first_key = decode_hnchar_field(&body[*pos..*pos + k1_bytes]);
                *pos += k1_bytes;
                if k2_bytes > 0 {
                    second_key = decode_hnchar_field(&body[*pos..*pos + k2_bytes]);
                    *pos += k2_bytes;
                }
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::IndexMark(IndexMarkControl {
                    first_key,
                    second_key,
                }));
        }
        0x001C => {
            // Outline Numbering (4 slots: [28, level_and_fmt, num, 28])
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let format = map_hwp3_num_format(((slots[0] >> 4) & 0x1F) as u8);
            para_ext
                .rich_controls
                .push(RichInlineControl::AutoNum(AutoNum {
                    kind: AutoNumKind::Page,
                    format,
                    assigned_number: slots[1],
                    prefix: format!("L{}", (slots[0] & 0x0F) + 1),
                    ..AutoNum::default()
                }));
        }
        0x001D => {
            // Dutmal / Ruby (4 slots: [29, main_len, ruby_len, 29] + optional hnchar payloads)
            let slots = read_control_slots(body, pos, consumed, n_chars, 3);
            let main_len = usize::from(slots[0]);
            let ruby_len = usize::from(slots[1]);
            let total_bytes = (main_len.saturating_add(ruby_len)).saturating_mul(2);
            let (main_text, ruby_text) =
                if total_bytes > 0 && total_bytes <= 512 && *pos + total_bytes <= body.len() {
                    let m = decode_hnchar_field(&body[*pos..*pos + main_len * 2]);
                    *pos += main_len * 2;
                    let r = decode_hnchar_field(&body[*pos..*pos + ruby_len * 2]);
                    *pos += ruby_len * 2;
                    (m, r)
                } else {
                    (String::new(), String::new())
                };
            if !main_text.is_empty() {
                for ch in main_text.chars() {
                    push_styled_char(para, text_buf, cur_run_cs, cs_id, ch);
                }
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::Ruby(RubyText {
                    main_text,
                    ruby_text,
                    pos_type: RubyPosition::Top,
                    align: RubyAlign::Center,
                    sz_ratio: 50,
                    option: 0,
                    style_id_ref: None,
                }));
        }
        0x001E => {
            // Bundle hyphen (kept compatible with existing HWP3 tests & minimal encoder)
            push_styled_char(para, text_buf, cur_run_cs, cs_id, '-');
        }
        0x001F => {
            // Non-breaking / fixed-width space
            push_styled_char(para, text_buf, cur_run_cs, cs_id, '\u{00A0}');
        }
        _ => {}
    }
}

fn read_control_slots(
    body: &[u8],
    pos: &mut usize,
    consumed: &mut usize,
    n_chars: usize,
    count: usize,
) -> [u16; 4] {
    let mut out = [0u16; 4];
    let take = count.min(4).min(n_chars.saturating_sub(*consumed));
    for slot in out.iter_mut().take(take) {
        if *pos + 2 > body.len() {
            break;
        }
        *slot = read_u16_le(body, *pos);
        *pos += 2;
        *consumed += 1;
    }
    out
}

fn parse_hwp3_field_payload(payload: &[u8]) -> RichFieldControl {
    if payload.len() < 2 {
        return RichFieldControl {
            kind: RichFieldKind::Unknown("HWP3_FIELD".to_string()),
            ..RichFieldControl::default()
        };
    }
    let field_type = read_u16_le(payload, 0);
    let kind = match field_type {
        1 => RichFieldKind::ClickHere,
        2 => RichFieldKind::Formula,
        3 => RichFieldKind::Hyperlink,
        4 => RichFieldKind::Summary,
        5 => RichFieldKind::Date,
        6 => RichFieldKind::MailMerge,
        7 => RichFieldKind::Bookmark,
        8 => RichFieldKind::CrossRef,
        9 => RichFieldKind::UserInfo,
        other => RichFieldKind::Unknown(format!("HWP3_FIELD_{other}")),
    };

    // Remaining payload typically stores NUL-separated hnchar strings: [command/name, instruction, display_text]
    let mut parts = Vec::new();
    let mut cur = Vec::new();
    for chunk in payload[2..].as_chunks::<2>().0 {
        let u = u16::from_le_bytes([chunk[0], chunk[1]]);
        if u == 0 {
            if !cur.is_empty() {
                parts.push(decode_hnchar_u16s(&cur));
                cur.clear();
            }
        } else {
            cur.push(u);
        }
    }
    if !cur.is_empty() {
        parts.push(decode_hnchar_u16s(&cur));
    }

    let name = parts.first().cloned().unwrap_or_default();
    let instruction = parts.get(1).cloned().unwrap_or_default();
    let text = parts
        .get(2)
        .cloned()
        .or_else(|| parts.first().cloned())
        .unwrap_or_default();

    RichFieldControl {
        kind: kind.clone(),
        name: name.clone(),
        command: name,
        instruction,
        text: text.clone(),
        ctrl_id: kind.to_ctrl_id(),
        dirty: !text.is_empty(),
        ..RichFieldControl::default()
    }
}

/// Parse HWP 3.x Box Control (`0x000A`): Table (`box_type=0`), TextBox (`1`), Equation (`2`), Button (`3`).
fn parse_hwp3_box_control(
    body: &[u8],
    pos: &mut usize,
    cs_id: u16,
    para: &mut Paragraph,
    para_ext: &mut ParagraphExt,
    ctx: &mut Hwp3BodyContext<'_>,
    depth: usize,
) {
    // 84-byte box header
    if *pos + 84 > body.len() {
        return;
    }
    let hdr = &body[*pos..*pos + 84];
    let wrap_raw = hdr[8];
    let out_margin = Margins {
        left: HwpUnit::new(i32::from(read_u16_le(hdr, 18)) * HWP3_UNIT_TO_HWPUNIT),
        right: HwpUnit::new(i32::from(read_u16_le(hdr, 20)) * HWP3_UNIT_TO_HWPUNIT),
        top: HwpUnit::new(i32::from(read_u16_le(hdr, 22)) * HWP3_UNIT_TO_HWPUNIT),
        bottom: HwpUnit::new(i32::from(read_u16_le(hdr, 24)) * HWP3_UNIT_TO_HWPUNIT),
    };
    let in_margin = Margins {
        left: HwpUnit::new(i32::from(read_u16_le(hdr, 34)) * HWP3_UNIT_TO_HWPUNIT),
        right: HwpUnit::new(i32::from(read_u16_le(hdr, 36)) * HWP3_UNIT_TO_HWPUNIT),
        top: HwpUnit::new(i32::from(read_u16_le(hdr, 38)) * HWP3_UNIT_TO_HWPUNIT),
        bottom: HwpUnit::new(i32::from(read_u16_le(hdr, 40)) * HWP3_UNIT_TO_HWPUNIT),
    };
    let box_width = HwpUnit::new(i32::from(read_u16_le(hdr, 42)) * HWP3_UNIT_TO_HWPUNIT);
    let box_height = HwpUnit::new(i32::from(read_u16_le(hdr, 44)) * HWP3_UNIT_TO_HWPUNIT);
    let caption_pos = read_u16_le(hdr, 74);
    let n_cells = usize::from(read_u16_le(hdr, 80)).min(4096);
    let box_type = read_u16_le(hdr, 82);
    *pos += 84;

    // 27-byte cell descriptors (`n_cells` entries)
    let Some(cell_hdr_bytes) = n_cells.checked_mul(27) else {
        return;
    };
    if *pos + cell_hdr_bytes > body.len() {
        return;
    }

    #[derive(Debug, Clone, Copy)]
    struct RawCellDesc {
        col_raw: u8,
        row_raw: u8,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        borders: [u8; 4],
        shade_pct: u8,
    }

    let mut raw_cells = Vec::with_capacity(n_cells);
    for i in 0..n_cells {
        let c = &body[*pos + i * 27..*pos + (i + 1) * 27];
        raw_cells.push(RawCellDesc {
            col_raw: c[0],
            row_raw: c[1],
            x: read_u16_le(c, 4),
            y: read_u16_le(c, 6),
            w: read_u16_le(c, 8),
            h: read_u16_le(c, 10),
            borders: [c[19], c[20], c[21], c[22]],
            shade_pct: c[24],
        });
    }
    *pos += cell_hdr_bytes;

    // Per-cell paragraph lists
    let mut cell_paras: Vec<Vec<Paragraph>> = Vec::with_capacity(n_cells);
    for _ in 0..n_cells {
        let p = parse_hwp3_para_list(body, pos, ctx, depth + 1);
        cell_paras.push(p);
    }

    // HWP 3.00 boxes ALWAYS include a trailing caption paragraph list terminated by a 43B sentinel
    let caption_paras = parse_hwp3_para_list(body, pos, ctx, depth + 1);
    let caption_opt = build_caption(caption_pos, caption_paras, box_width);

    let treat_as_char = wrap_raw == 0;
    let wrap_mode = map_hwp3_wrap_mode(wrap_raw);
    let common = CommonObjAttr {
        treat_as_char,
        width: box_width,
        height: box_height,
        text_wrap: wrap_mode,
        out_margin,
        caption: caption_opt.clone(),
        ..CommonObjAttr::default()
    };

    match box_type {
        2 => {
            // Equation box
            let script = cell_paras
                .into_iter()
                .flatten()
                .map(|p| p.plain_text())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let eq = EquationObject {
                script: script.clone(),
                base_size: HwpUnit::from_pt(11.0),
                color: ColorRef::BLACK,
                width: box_width,
                height: box_height,
                treat_as_char,
            };
            para.runs
                .push(Run::control(cs_id, InlineControl::Equation(eq)));
            let rich_eq = RichEquationObject {
                script,
                base_size: HwpUnit::from_pt(11.0),
                color: ColorRef::BLACK,
                line_mode: if treat_as_char {
                    EquationLineMode::Char
                } else {
                    EquationLineMode::Line
                },
                ..RichEquationObject::default()
            };
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                    common,
                    component: ShapeComponentAttr {
                        ctrl_id: *b"eqed",
                        original_width: box_width,
                        original_height: box_height,
                        current_width: box_width.raw(),
                        current_height: box_height.raw(),
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Equation(rich_eq),
                })));
        }
        1 => {
            // TextBox
            let paras_flat: Vec<Paragraph> = cell_paras.into_iter().flatten().collect();
            let bf_id = raw_cells
                .first()
                .map(|rc| {
                    let styles = rc.borders.map(map_hwp3_border_line);
                    let bg = (rc.shade_pct > 0).then(|| {
                        let v = (255u16.saturating_sub(u16::from(rc.shade_pct) * 2)) as u8;
                        ColorRef::rgb(v, v, v)
                    });
                    intern_border_fill(ctx.doc_info, ctx.doc_info_ext, styles, bg)
                })
                .unwrap_or(1);
            let tb = TextBoxObject {
                width: box_width,
                height: box_height,
                border_fill_id: bf_id,
                treat_as_char,
                wrap_mode,
                paragraphs: paras_flat.clone(),
            };
            para.runs
                .push(Run::control(cs_id, InlineControl::TextBox(Box::new(tb))));
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                    common,
                    component: ShapeComponentAttr {
                        ctrl_id: *b"$rec",
                        original_width: box_width,
                        original_height: box_height,
                        current_width: box_width.raw(),
                        current_height: box_height.raw(),
                        text_box: Some(ShapeTextBox {
                            margins: in_margin,
                            paragraphs: paras_flat,
                            ..ShapeTextBox::default()
                        }),
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Rect(RectShape::default()),
                })));
        }
        3 => {
            // Button form box
            let paras_flat: Vec<Paragraph> = cell_paras.into_iter().flatten().collect();
            let caption_txt = paras_flat
                .iter()
                .map(Paragraph::plain_text)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let form = FormObject {
                kind: FormControlKind::Button,
                caption: caption_txt.clone(),
                text: caption_txt,
                ..FormObject::default()
            };
            if !paras_flat.is_empty() {
                para.runs.push(Run::control(
                    cs_id,
                    InlineControl::TextBox(Box::new(TextBoxObject {
                        width: box_width,
                        height: box_height,
                        border_fill_id: 1,
                        treat_as_char,
                        wrap_mode,
                        paragraphs: paras_flat,
                    })),
                ));
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                    common,
                    component: ShapeComponentAttr {
                        ctrl_id: *b"form",
                        original_width: box_width,
                        original_height: box_height,
                        current_width: box_width.raw(),
                        current_height: box_height.raw(),
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Form(form),
                })));
        }
        _ => {
            // Table (box_type == 0 or general multi-cell grid)
            if n_cells == 0 {
                return;
            }
            let table_id = ctx.alloc_table_id();

            // Reconstruct exact (col, row, col_span, row_span) from cell geometry (x, y, w, h)
            let mut xs: Vec<u16> = Vec::new();
            let mut ys: Vec<u16> = Vec::new();
            for rc in &raw_cells {
                if rc.w > 0 {
                    xs.push(rc.x);
                    xs.push(rc.x.saturating_add(rc.w));
                }
                if rc.h > 0 {
                    ys.push(rc.y);
                    ys.push(rc.y.saturating_add(rc.h));
                }
            }
            xs.sort_unstable();
            xs.dedup();
            ys.sort_unstable();
            ys.dedup();

            let use_geom = xs.len() >= 2 && ys.len() >= 2;
            let (row_count, col_count) = if use_geom {
                ((ys.len() - 1) as u16, (xs.len() - 1) as u16)
            } else {
                let max_r = raw_cells
                    .iter()
                    .map(|c| usize::from(c.row_raw))
                    .max()
                    .unwrap_or(0)
                    + 1;
                let max_c = raw_cells
                    .iter()
                    .map(|c| usize::from(c.col_raw))
                    .max()
                    .unwrap_or(0)
                    + 1;
                if max_r * max_c >= n_cells && (max_r > 1 || max_c > 1) {
                    (max_r as u16, max_c as u16)
                } else {
                    let cols = n_cells.clamp(1, 4);
                    let rows = n_cells.div_ceil(cols);
                    (rows as u16, cols as u16)
                }
            };

            let mut rows_map: BTreeMap<u16, Vec<RichTableCell>> = BTreeMap::new();
            for (idx, (rc, paras)) in raw_cells.iter().zip(cell_paras).enumerate() {
                let (col, row, col_span, row_span) = if use_geom {
                    let c0 = xs.iter().position(|&v| v == rc.x).unwrap_or(0);
                    let c1 = xs
                        .iter()
                        .position(|&v| v == rc.x.saturating_add(rc.w))
                        .unwrap_or(c0 + 1);
                    let r0 = ys.iter().position(|&v| v == rc.y).unwrap_or(0);
                    let r1 = ys
                        .iter()
                        .position(|&v| v == rc.y.saturating_add(rc.h))
                        .unwrap_or(r0 + 1);
                    (
                        c0 as u16,
                        r0 as u16,
                        c1.saturating_sub(c0).max(1) as u16,
                        r1.saturating_sub(r0).max(1) as u16,
                    )
                } else if raw_cells.iter().any(|c| c.col_raw != 0 || c.row_raw != 0) {
                    (u16::from(rc.col_raw), u16::from(rc.row_raw), 1, 1)
                } else {
                    let c = (idx % usize::from(col_count.max(1))) as u16;
                    let r = (idx / usize::from(col_count.max(1))) as u16;
                    (c, r, 1, 1)
                };

                let edge_styles = rc.borders.map(map_hwp3_border_line);
                let bg = (rc.shade_pct > 0).then(|| {
                    let pct = rc.shade_pct.min(100);
                    let v = ((100 - u16::from(pct)) * 255 / 100) as u8;
                    ColorRef::rgb(v, v, v)
                });
                let bf_id = intern_border_fill(ctx.doc_info, ctx.doc_info_ext, edge_styles, bg);

                let cw = if rc.w > 0 {
                    HwpUnit::new(i32::from(rc.w) * HWP3_UNIT_TO_HWPUNIT)
                } else {
                    HwpUnit::new(
                        ctx.sec.page_def.content_width().raw() / i32::from(col_count.max(1)),
                    )
                };
                let ch = if rc.h > 0 {
                    HwpUnit::new(i32::from(rc.h) * HWP3_UNIT_TO_HWPUNIT)
                } else {
                    HwpUnit::from_mm(8.0)
                };

                let cell = TableCell {
                    col,
                    row,
                    col_span,
                    row_span,
                    width: cw,
                    height: ch,
                    border_fill_id: bf_id,
                    margin: in_margin,
                    vertical_align: VerticalAlign::Center,
                    is_header: row == 0,
                    formula: None,
                    paragraphs: if paras.is_empty() {
                        vec![Paragraph::default()]
                    } else {
                        paras
                    },
                };
                rows_map
                    .entry(row)
                    .or_default()
                    .push(RichTableCell::from(cell));
            }

            let mut rich_rows: Vec<Vec<RichTableCell>> = Vec::with_capacity(usize::from(row_count));
            for r in 0..row_count {
                let mut row_cells = rows_map.remove(&r).unwrap_or_default();
                row_cells.sort_by_key(|c| c.cell.col);
                rich_rows.push(row_cells);
            }
            let row_sizes = rich_rows.iter().map(|r| r.len() as u16).collect();
            let total_w = if box_width.raw() > 0 {
                box_width
            } else {
                ctx.sec.page_def.content_width()
            };

            let rich_table = RichTable {
                id: table_id,
                common: CommonObjAttr {
                    width: total_w,
                    height: box_height,
                    ..common
                },
                row_count,
                col_count,
                cell_spacing: HwpUnit::ZERO,
                inner_margin: in_margin,
                outer_margin: out_margin,
                row_sizes,
                border_fill_id: 1,
                caption: caption_opt,
                rows: rich_rows,
                ..RichTable::default()
            };
            let legacy_table = rich_table.to_legacy();
            ctx.rich_tables.insert(table_id, rich_table.clone());
            para.runs.push(Run::control(
                cs_id,
                InlineControl::Table(Box::new(legacy_table)),
            ));
            para_ext
                .rich_controls
                .push(RichInlineControl::Table(Box::new(rich_table)));
        }
    }
}

/// Parse HWP 3.x Picture / Embedded Drawing / OLE Control (`0x000B`).
fn parse_hwp3_picture_control(
    body: &[u8],
    pos: &mut usize,
    cs_id: u16,
    para: &mut Paragraph,
    para_ext: &mut ParagraphExt,
    ctx: &mut Hwp3BodyContext<'_>,
    depth: usize,
) {
    // 348-byte picture header = 4B extra_len + 344B fixed picture header
    if *pos + 348 > body.len() {
        return;
    }
    let hdr = &body[*pos..*pos + 348];
    let extra_len = read_u32_le(hdr, 0) as usize;
    let wrap_raw = hdr[8];
    let out_margin = Margins {
        left: HwpUnit::new(i32::from(read_u16_le(hdr, 18)) * HWP3_UNIT_TO_HWPUNIT),
        right: HwpUnit::new(i32::from(read_u16_le(hdr, 20)) * HWP3_UNIT_TO_HWPUNIT),
        top: HwpUnit::new(i32::from(read_u16_le(hdr, 22)) * HWP3_UNIT_TO_HWPUNIT),
        bottom: HwpUnit::new(i32::from(read_u16_le(hdr, 24)) * HWP3_UNIT_TO_HWPUNIT),
    };
    let crop = CropInfo {
        left: i32::from(read_u16_le(hdr, 26)) * HWP3_UNIT_TO_HWPUNIT,
        right: i32::from(read_u16_le(hdr, 28)) * HWP3_UNIT_TO_HWPUNIT,
        top: i32::from(read_u16_le(hdr, 30)) * HWP3_UNIT_TO_HWPUNIT,
        bottom: i32::from(read_u16_le(hdr, 32)) * HWP3_UNIT_TO_HWPUNIT,
    };
    let width = HwpUnit::new(i32::from(read_u16_le(hdr, 42)) * HWP3_UNIT_TO_HWPUNIT);
    let height = HwpUnit::new(i32::from(read_u16_le(hdr, 44)) * HWP3_UNIT_TO_HWPUNIT);
    let border_style = map_hwp3_border_line(hdr[56]);
    let caption_pos = read_u16_le(hdr, 74);
    let pic_type = hdr[82];
    let filename = decode_kssm_str(&hdr[83..343]);
    *pos += 348;

    let extra_end = pos.saturating_add(extra_len).min(body.len());
    let extra_payload = &body[*pos..extra_end];
    *pos = extra_end;

    // HWP 3.00 pictures always include a caption paragraph list terminated by a 43B sentinel
    let caption_paras = parse_hwp3_para_list(body, pos, ctx, depth + 1);
    let caption_opt = build_caption(caption_pos, caption_paras, width);

    let treat_as_char = wrap_raw == 0;
    let wrap_mode = map_hwp3_wrap_mode(wrap_raw);
    let common = CommonObjAttr {
        treat_as_char,
        width,
        height,
        text_wrap: wrap_mode,
        out_margin,
        caption: caption_opt,
        ..CommonObjAttr::default()
    };

    match pic_type {
        3 => {
            // Embedded Drawing Object tree
            let mut dpos = 0usize;
            let (legacy_opt, rich_shape) = parse_hwp3_drawing_tree(
                extra_payload,
                &mut dpos,
                common,
                width,
                height,
                ctx,
                depth + 1,
            );
            if let Some(legacy_shape) = legacy_opt {
                para.runs.push(Run::control(
                    cs_id,
                    InlineControl::Shape(Box::new(legacy_shape)),
                ));
            }
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich_shape)));
        }
        2 => {
            // Embedded OLE object
            let ole = OleObject {
                extent_x: width.raw(),
                extent_y: height.raw(),
                drawing_aspect: DrawingAspect::Content,
                raw_tag_data: if extra_payload.is_empty() {
                    None
                } else {
                    Some(extra_payload.to_vec())
                },
                ..OleObject::default()
            };
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                    common,
                    component: ShapeComponentAttr {
                        ctrl_id: *b"$ole",
                        original_width: width,
                        original_height: height,
                        current_width: width.raw(),
                        current_height: height.raw(),
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Ole(ole),
                })));
        }
        _ => {
            // Embedded or external raster/vector picture (e.g., E$$00000.JPG)
            let pic_obj = PictureObject {
                bin_item_id: 0, // Linked to trailing Additional Info Block id=1 post-parse
                width,
                height,
                treat_as_char,
                wrap_mode,
                alt_text: filename.clone(),
            };
            para.runs
                .push(Run::control(cs_id, InlineControl::Picture(pic_obj)));

            let rich_pic = RichPictureObject {
                border_edge: RichBorderEdge {
                    style: border_style,
                    width: HwpUnit::from_mm(0.12),
                    color: ColorRef::BLACK,
                },
                corners: [
                    (0, 0),
                    (width.raw(), 0),
                    (width.raw(), height.raw()),
                    (0, height.raw()),
                ],
                crop,
                bin_data_id: 0,
                external_path: (!filename.is_empty()).then_some(filename.clone()),
                alt_text: filename,
                raw_extra: extra_payload.to_vec(),
                ..RichPictureObject::default()
            };
            para_ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(RichShapeObject {
                    common,
                    component: ShapeComponentAttr {
                        ctrl_id: *b"$pic",
                        original_width: width,
                        original_height: height,
                        current_width: width.raw(),
                        current_height: height.raw(),
                        ..ShapeComponentAttr::default()
                    },
                    geometry: DrawingGeometry::Picture(rich_pic),
                })));
        }
    }
}

/// Parse an HWP 3.x embedded Drawing Object stream (`pic_type == 3`).
///
/// Format of each drawing node:
/// - `kind: u16` (`1=Line, 2=Rect, 3=Ellipse, 4=Arc, 5=Polygon, 6=Curve, 7=Group, 8=TextBox`)
/// - `x: i16, y: i16, w: u16, h: u16` (in HWP3 units -> `* 4` HWPUNIT)
/// - `stroke_color: u8, fill_color: u8, fill_enabled: u8, line_style: u8`
/// - `payload_len: u16` followed by kind-specific payload:
///   - `Polygon`/`Curve`: `count: u16` + `count × (x: i16, y: i16)` (+ `seg_types` for Curve)
///   - `Group`: `child_count: u16` + recursive child nodes
///   - `TextBox`: embedded HWP 3.x paragraph list (`parse_hwp3_para_list`)
fn parse_hwp3_drawing_tree(
    data: &[u8],
    pos: &mut usize,
    common: CommonObjAttr,
    fallback_w: HwpUnit,
    fallback_h: HwpUnit,
    ctx: &mut Hwp3BodyContext<'_>,
    depth: usize,
) -> (Option<ShapeObject>, RichShapeObject) {
    if depth > MAX_RECURSION_DEPTH || *pos + 16 > data.len() {
        let fallback = RichShapeObject {
            common,
            component: ShapeComponentAttr {
                ctrl_id: *b"$rec",
                original_width: fallback_w,
                original_height: fallback_h,
                current_width: fallback_w.raw(),
                current_height: fallback_h.raw(),
                ..ShapeComponentAttr::default()
            },
            geometry: DrawingGeometry::Unknown(data.get(*pos..).unwrap_or_default().to_vec()),
        };
        return (None, fallback);
    }

    let kind = read_u16_le(data, *pos);
    let x = i32::from(read_i16_le(data, *pos + 2)) * HWP3_UNIT_TO_HWPUNIT;
    let y = i32::from(read_i16_le(data, *pos + 4)) * HWP3_UNIT_TO_HWPUNIT;
    let w = i32::from(read_u16_le(data, *pos + 6)) * HWP3_UNIT_TO_HWPUNIT;
    let h = i32::from(read_u16_le(data, *pos + 8)) * HWP3_UNIT_TO_HWPUNIT;
    let stroke_color = hwp3_palette_color(data[*pos + 10]);
    let fill_color_raw = hwp3_palette_color(data[*pos + 11]);
    let has_fill = data[*pos + 12] != 0;
    let line_style = map_hwp3_border_line(data[*pos + 13]);
    let payload_len = usize::from(read_u16_le(data, *pos + 14));
    *pos += 16;

    let payload_end = pos.saturating_add(payload_len).min(data.len());
    let payload = &data[*pos..payload_end];
    *pos = payload_end;

    let eff_w = if w > 0 { HwpUnit::new(w) } else { fallback_w };
    let eff_h = if h > 0 { HwpUnit::new(h) } else { fallback_h };

    let fill = if has_fill {
        FillBrush::Solid(SolidFill {
            background_color: Some(fill_color_raw),
            pattern_color: Some(ColorRef::BLACK),
            hatch_style: None,
            alpha: 0,
        })
    } else {
        FillBrush::None
    };

    let mut comp = ShapeComponentAttr {
        offset_x: HwpUnit::new(x),
        offset_y: HwpUnit::new(y),
        original_width: eff_w,
        original_height: eff_h,
        current_width: eff_w.raw(),
        current_height: eff_h.raw(),
        border_line: ShapeBorderLine {
            color: stroke_color,
            style: line_style,
            ..ShapeBorderLine::default()
        },
        fill,
        ..ShapeComponentAttr::default()
    };

    let mut legacy = ShapeObject {
        width: eff_w,
        height: eff_h,
        x_offset: HwpUnit::new(x),
        y_offset: HwpUnit::new(y),
        stroke_color,
        fill_color: has_fill.then_some(fill_color_raw),
        treat_as_char: common.treat_as_char,
        wrap_mode: common.text_wrap,
        ..ShapeObject::default()
    };

    let geometry = match kind {
        1 => {
            comp.ctrl_id = *b"$lin";
            legacy.kind = ShapeKind::Line;
            legacy.points = vec![(HwpUnit::ZERO, HwpUnit::ZERO), (eff_w, eff_h)];
            DrawingGeometry::Line(LineShape {
                start: (0, 0),
                end: (eff_w.raw(), eff_h.raw()),
                ..LineShape::default()
            })
        }
        2 => {
            comp.ctrl_id = *b"$rec";
            legacy.kind = ShapeKind::Rectangle;
            let round_rate = payload.first().copied().unwrap_or(0).min(50);
            DrawingGeometry::Rect(RectShape {
                corner_radius_ratio: round_rate,
                corners: [
                    (0, 0),
                    (eff_w.raw(), 0),
                    (eff_w.raw(), eff_h.raw()),
                    (0, eff_h.raw()),
                ],
            })
        }
        3 => {
            comp.ctrl_id = *b"$ell";
            legacy.kind = ShapeKind::Ellipse;
            DrawingGeometry::Ellipse(EllipseShape {
                center: (eff_w.raw() / 2, eff_h.raw() / 2),
                axis1: (eff_w.raw(), eff_h.raw() / 2),
                axis2: (eff_w.raw() / 2, eff_h.raw()),
                ..EllipseShape::default()
            })
        }
        4 => {
            comp.ctrl_id = *b"$arc";
            legacy.kind = ShapeKind::Arc;
            let arc_type = ArcType::from_hwp5(payload.first().copied().unwrap_or(0));
            DrawingGeometry::Arc(ArcShape {
                arc_type,
                center: (eff_w.raw() / 2, eff_h.raw() / 2),
                axis1: (eff_w.raw(), eff_h.raw() / 2),
                axis2: (eff_w.raw() / 2, eff_h.raw()),
                start: (eff_w.raw(), eff_h.raw() / 2),
                end: (eff_w.raw() / 2, 0),
            })
        }
        5 => {
            comp.ctrl_id = *b"$pol";
            legacy.kind = ShapeKind::Polygon;
            let pts = parse_hwp3_points(payload);
            legacy.points = pts
                .iter()
                .map(|&(px, py)| (HwpUnit::new(px), HwpUnit::new(py)))
                .collect();
            DrawingGeometry::Polygon(PolygonShape { points: pts })
        }
        6 => {
            comp.ctrl_id = *b"$cur";
            legacy.kind = ShapeKind::Curve;
            let pts = parse_hwp3_points(payload);
            legacy.points = pts
                .iter()
                .map(|&(px, py)| (HwpUnit::new(px), HwpUnit::new(py)))
                .collect();
            let seg_types = if pts.len() > 1 {
                vec![CurveSegmentType::Curve; pts.len() - 1]
            } else {
                Vec::new()
            };
            DrawingGeometry::Curve(CurveShape {
                points: pts,
                segment_types: seg_types,
                closed: false,
            })
        }
        7 => {
            comp.ctrl_id = *b"$con";
            legacy.kind = ShapeKind::Rectangle;
            let mut children = Vec::new();
            if payload.len() >= 2 {
                let child_count = usize::from(read_u16_le(payload, 0)).min(256);
                let mut cpos = 2usize;
                for _ in 0..child_count {
                    if cpos + 16 > payload.len() {
                        break;
                    }
                    let (child_leg, child_rich) = parse_hwp3_drawing_tree(
                        payload,
                        &mut cpos,
                        CommonObjAttr::default(),
                        eff_w,
                        eff_h,
                        ctx,
                        depth + 1,
                    );
                    if let Some(cl) = child_leg {
                        legacy.paragraphs.extend(cl.paragraphs);
                    }
                    children.push(child_rich);
                }
            }
            DrawingGeometry::Container(ContainerShape { children })
        }
        8 => {
            comp.ctrl_id = *b"$rec";
            legacy.kind = ShapeKind::Rectangle;
            let mut tb_pos = 0usize;
            let paras = parse_hwp3_para_list(payload, &mut tb_pos, ctx, depth + 1);
            legacy.paragraphs = paras.clone();
            comp.text_box = Some(ShapeTextBox {
                paragraphs: paras,
                ..ShapeTextBox::default()
            });
            DrawingGeometry::Rect(RectShape {
                corners: [
                    (0, 0),
                    (eff_w.raw(), 0),
                    (eff_w.raw(), eff_h.raw()),
                    (0, eff_h.raw()),
                ],
                ..RectShape::default()
            })
        }
        _ => DrawingGeometry::Unknown(payload.to_vec()),
    };

    (
        Some(legacy),
        RichShapeObject {
            common,
            component: comp,
            geometry,
        },
    )
}

fn parse_hwp3_points(payload: &[u8]) -> Vec<(i32, i32)> {
    if payload.len() < 2 {
        return Vec::new();
    }
    let count = usize::from(read_u16_le(payload, 0)).min(1024);
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let off = 2 + i * 4;
        if off + 4 > payload.len() {
            break;
        }
        let px = i32::from(read_i16_le(payload, off)) * HWP3_UNIT_TO_HWPUNIT;
        let py = i32::from(read_i16_le(payload, off + 2)) * HWP3_UNIT_TO_HWPUNIT;
        pts.push((px, py));
    }
    pts
}

fn build_caption(caption_pos: u16, paragraphs: Vec<Paragraph>, width: HwpUnit) -> Option<Caption> {
    let has_content = paragraphs
        .iter()
        .any(|p| !p.plain_text().trim().is_empty() || p.runs.iter().any(|r| r.control.is_some()));
    if !has_content {
        return None;
    }
    let side = match caption_pos {
        1 => CaptionSide::Top,
        3 => CaptionSide::Left,
        4 => CaptionSide::Right,
        _ => CaptionSide::Bottom,
    };
    Some(Caption {
        side,
        full_size: false,
        width,
        gap: HwpUnit::from_mm(3.0),
        last_width: width,
        paragraphs,
    })
}

fn map_hwp3_wrap_mode(raw: u8) -> TextWrapMode {
    match raw {
        1 => TextWrapMode::Square,
        2 => TextWrapMode::TopAndBottom,
        3 => TextWrapMode::BehindText,
        4 => TextWrapMode::InFrontOfText,
        _ => TextWrapMode::TopAndBottom,
    }
}

fn map_hwp3_num_format(raw: u8) -> NumberFormat {
    NumberFormat::from_hwp5(raw)
}

pub fn push_styled_char(
    para: &mut Paragraph,
    buf: &mut String,
    cur_cs: &mut u16,
    next_cs: u16,
    ch: char,
) {
    if next_cs != *cur_cs && !buf.is_empty() {
        para.runs.push(Run::text(*cur_cs, std::mem::take(buf)));
    }
    *cur_cs = next_cs;
    buf.push(ch);
}

pub fn flush_text_run(para: &mut Paragraph, buf: &mut String, cs_id: u16) {
    if !buf.is_empty() {
        para.runs.push(Run::text(cs_id, std::mem::take(buf)));
    }
}

/// Post-link embedded picture & OLE references against trailing Additional Info Blocks (`id == 1` / `id == 2`).
pub fn link_trailing_binaries(
    sec: &mut Section,
    sec_def: &mut SectionDef,
    para_exts: &mut BTreeMap<(usize, usize), ParagraphExt>,
    trailing: &ParsedTrailingInfoBlocks,
) {
    if trailing.picture_ids_by_name.is_empty() && trailing.ole_storages.is_empty() {
        return;
    }
    for p in &mut sec.paragraphs {
        link_para_pictures(p, trailing);
    }
    for hf in &mut sec.headers {
        for p in &mut hf.paragraphs {
            link_para_pictures(p, trailing);
        }
    }
    for hf in &mut sec.footers {
        for p in &mut hf.paragraphs {
            link_para_pictures(p, trailing);
        }
    }
    for hf in &mut sec_def.headers {
        for p in &mut hf.paragraphs {
            link_para_pictures(p, trailing);
        }
    }
    for hf in &mut sec_def.footers {
        for p in &mut hf.paragraphs {
            link_para_pictures(p, trailing);
        }
    }
    let mut ole_cursor = 0usize;
    for ext in para_exts.values_mut() {
        for ctrl in &mut ext.rich_controls {
            link_rich_control(ctrl, trailing, &mut ole_cursor);
        }
    }
}

fn link_para_pictures(para: &mut Paragraph, trailing: &ParsedTrailingInfoBlocks) {
    for run in &mut para.runs {
        if let Some(ctrl) = &mut run.control {
            match ctrl {
                InlineControl::Picture(pic) => {
                    if pic.bin_item_id == 0
                        && let Some(&id) = trailing
                            .picture_ids_by_name
                            .get(&pic.alt_text.to_ascii_uppercase())
                    {
                        pic.bin_item_id = id;
                    }
                }
                InlineControl::Table(tbl) => {
                    for row in &mut tbl.rows {
                        for cell in &mut row.cells {
                            for p in &mut cell.paragraphs {
                                link_para_pictures(p, trailing);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for p in &mut tb.paragraphs {
                        link_para_pictures(p, trailing);
                    }
                }
                InlineControl::Shape(sh) => {
                    for p in &mut sh.paragraphs {
                        link_para_pictures(p, trailing);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    for p in &mut fn_obj.paragraphs {
                        link_para_pictures(p, trailing);
                    }
                }
                _ => {}
            }
        }
    }
}

fn link_rich_control(
    ctrl: &mut RichInlineControl,
    trailing: &ParsedTrailingInfoBlocks,
    ole_cursor: &mut usize,
) {
    match ctrl {
        RichInlineControl::Shape(sh) => match &mut sh.geometry {
            DrawingGeometry::Picture(pic) => {
                if pic.bin_data_id == 0
                    && let Some(&id) = trailing
                        .picture_ids_by_name
                        .get(&pic.alt_text.to_ascii_uppercase())
                {
                    pic.bin_data_id = id;
                }
            }
            DrawingGeometry::Ole(ole) => {
                if ole.bin_data_id == 0
                    && let Some(&(id, clsid)) = trailing.ole_storages.get(*ole_cursor)
                {
                    ole.bin_data_id = id;
                    ole.root_clsid = clsid;
                    *ole_cursor += 1;
                }
            }
            DrawingGeometry::Container(cont) => {
                for child in &mut cont.children {
                    if let DrawingGeometry::Picture(pic) = &mut child.geometry
                        && pic.bin_data_id == 0
                        && let Some(&id) = trailing
                            .picture_ids_by_name
                            .get(&pic.alt_text.to_ascii_uppercase())
                    {
                        pic.bin_data_id = id;
                    }
                }
            }
            _ => {}
        },
        RichInlineControl::HeaderFooter(hf) => {
            for p in &mut hf.paragraphs {
                link_para_pictures(p, trailing);
            }
        }
        RichInlineControl::Table(tbl) => {
            for row in &mut tbl.rows {
                for cell in row {
                    for p in &mut cell.cell.paragraphs {
                        link_para_pictures(p, trailing);
                    }
                }
            }
        }
        _ => {}
    }
}

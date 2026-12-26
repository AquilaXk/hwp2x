//! Complete HML `<BODY>` parser (`SECTION`, `SECDEF`, `COLDEF`, `P`, `TEXT`, `TABLE`, `PICTURE`, `EQUATION`,
//! all drawing shapes, `CONTAINER`, `TEXTART`, `OLE`, headers/footers, notes, fields, ruby/dutmal, compose, page controls).

use crate::error::{Hwp2xError, Result};
use crate::model::{
    ApplyPageTarget, ArcShape, ArrowSpec, AutoNum, BookmarkControl, Caption, CellBreakMode,
    CellLineWrap, CharOverlap, ColDef, CommonObjAttr, ConnectLineShape, ConnectSubject,
    ContainerShape, CropInfo, CurveShape, DrawingGeometry, EllipseShape, EndnoteShape,
    EquationObject, FieldControl, FieldKind, FieldRange, FootnoteObject, FootnoteShape,
    HiddenComment, HyperlinkControl, IndexMarkControl, InlineControl, LineNumberShape, LineSeg,
    LineShape, MarkpenMark, NewNum, OleObject, OrphanFieldEnd, PageBorderFill, PageDef,
    PageHidingFlags, PageNumCtrl, PageNumPos, Paragraph, ParagraphExt, ParameterItem,
    ParameterList, ParameterValue, PictureEffectGlow, PictureEffectReflection, PictureEffectShadow,
    PictureEffectSoftEdge, PictureEffects, PictureObject, PolygonShape, RectShape,
    RichEquationObject, RichFieldControl, RichHeaderFooter, RichInlineControl, RichMasterPage,
    RichPictureObject, RichShapeObject, RichTable, RichTableCell, RubyText, Run, Section,
    SectionDef, ShapeBorderLine, ShapeComponentAttr, ShapeKind, ShapeObject, ShapeShadow,
    ShapeTextBox, Table, TableCell, TablePageBreak, TableRow, TableZone, TextArtShape,
    TextBoxObject, TextWrapMode, TitleMark, UnknownControl, UnknownPreservation, VerticalAlign,
    VerticalTextMode,
};
use crate::parser::hml::common::{
    attr_bool, attr_f32, attr_f64, attr_i8, attr_i16, attr_i32, attr_i32_any, attr_str,
    attr_str_any, attr_u8, attr_u16, attr_u16_any, attr_u32, attr_u32_any, capture_unknown_element,
    parse_fill_brush, parse_hml_apply_target, parse_hml_arc_type, parse_hml_arrow_size,
    parse_hml_arrow_style, parse_hml_auto_num_kind, parse_hml_bool, parse_hml_border_style,
    parse_hml_border_width, parse_hml_caption_side, parse_hml_color, parse_hml_column_direction,
    parse_hml_column_type, parse_hml_connect_line_type, parse_hml_curve_seg_type,
    parse_hml_drawing_aspect, parse_hml_dropcap_style, parse_hml_endnote_placement,
    parse_hml_eq_line_mode, parse_hml_field_kind, parse_hml_footnote_placement,
    parse_hml_horz_align, parse_hml_horz_rel_to, parse_hml_image_effect, parse_hml_line_cap,
    parse_hml_line_number_restart, parse_hml_master_page_target, parse_hml_note_numbering,
    parse_hml_num_format, parse_hml_obj_numbering_type, parse_hml_outline_align,
    parse_hml_overlap_border, parse_hml_page_binding, parse_hml_page_border_basis,
    parse_hml_page_fill_area, parse_hml_page_num_pos, parse_hml_rich_border_edge,
    parse_hml_ruby_align, parse_hml_ruby_pos, parse_hml_separator_length,
    parse_hml_shape_shadow_type, parse_hml_size_rel_to, parse_hml_text_flow, parse_hml_text_wrap,
    parse_hml_textart_align, parse_hml_textart_shape_type, parse_hml_vert_align,
    parse_hml_vert_align_obj, parse_hml_vert_rel_to, parse_hml_vertical_text_mode,
    read_element_text, tag_upper,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::BTreeMap;

/// Mutable target context populated by `<BODY>`.
pub struct BodyOutput<'a> {
    pub sections: &'a mut Vec<Section>,
    pub section_defs: &'a mut BTreeMap<usize, SectionDef>,
    pub paragraph_exts: &'a mut BTreeMap<(usize, usize), ParagraphExt>,
    pub rich_tables: &'a mut BTreeMap<u32, RichTable>,
    pub preservation: &'a mut UnknownPreservation,
    pub max_depth: usize,
    next_table_id: u32,
}

impl<'a> BodyOutput<'a> {
    pub fn new(
        sections: &'a mut Vec<Section>,
        section_defs: &'a mut BTreeMap<usize, SectionDef>,
        paragraph_exts: &'a mut BTreeMap<(usize, usize), ParagraphExt>,
        rich_tables: &'a mut BTreeMap<u32, RichTable>,
        preservation: &'a mut UnknownPreservation,
        max_depth: usize,
    ) -> Self {
        Self {
            sections,
            section_defs,
            paragraph_exts,
            rich_tables,
            preservation,
            max_depth,
            next_table_id: 1,
        }
    }

    fn alloc_table_id(&mut self) -> u32 {
        let id = self.next_table_id;
        self.next_table_id = self.next_table_id.saturating_add(1);
        id
    }
}

fn check_depth(depth: usize, max_depth: usize) -> Result<()> {
    if depth > max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({max_depth})"
        )));
    }
    Ok(())
}

/// Parse `<BODY>...</BODY>` (or empty `<BODY/>`).
pub fn parse_body(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    if is_empty {
        return Ok(());
    }
    check_depth(depth, out.max_depth)?;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "SECTION" {
                    let sec_idx = out.sections.len();
                    let (sec, sec_def) = parse_section(reader, sec_idx, false, out, depth + 1)?;
                    out.sections.push(sec);
                    out.section_defs.insert(sec_idx, sec_def);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "SECTION" {
                    let sec_idx = out.sections.len();
                    let (sec, sec_def) = parse_section(reader, sec_idx, true, out, depth + 1)?;
                    out.sections.push(sec);
                    out.section_defs.insert(sec_idx, sec_def);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "BODY" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_section(
    reader: &mut Reader<&[u8]>,
    sec_idx: usize,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(Section, SectionDef)> {
    check_depth(depth, out.max_depth)?;
    let mut sec = Section::new(sec_idx);
    let mut sec_def = SectionDef::default();

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "P" => {
                            let para_idx = sec.paragraphs.len();
                            let (para, ext) = parse_paragraph(
                                reader,
                                &e,
                                false,
                                Some((&mut sec, &mut sec_def)),
                                out,
                                depth + 1,
                            )?;
                            sec.paragraphs.push(para);
                            if para_ext_has_data(&ext) {
                                out.paragraph_exts.insert((sec_idx, para_idx), ext);
                            }
                        }
                        "TABLE" => {
                            let default_w = sec.page_def.content_width();
                            let (tbl, rich_tbl) =
                                parse_table(reader, &e, false, default_w, out, depth + 1)?;
                            out.rich_tables.insert(rich_tbl.id, rich_tbl);
                            sec.paragraphs.push(Paragraph::with_table(tbl));
                        }
                        "SECDEF" => {
                            parse_secdef(
                                reader,
                                &e,
                                false,
                                &mut sec,
                                &mut sec_def,
                                out,
                                depth + 1,
                            )?;
                        }
                        "PAGEDEF" => {
                            parse_pagedef(
                                reader,
                                &e,
                                false,
                                &mut sec,
                                &mut sec_def,
                                out,
                                depth + 1,
                            )?;
                        }
                        "PAGEMARGIN" => {
                            apply_page_margin(&e, &mut sec.page_def);
                            sec_def.page_def.page = sec.page_def;
                        }
                        "COLDEF" => {
                            let cd = parse_coldef(reader, &e, false, out, depth + 1)?;
                            sec.column_def = cd.to_legacy();
                            sec_def.col_def = cd;
                        }
                        "HEADER" | "FOOTER" => {
                            let is_footer = tag == "FOOTER";
                            let rhf =
                                parse_header_footer(reader, &e, false, is_footer, out, depth + 1)?;
                            let legacy = rhf.to_legacy();
                            if is_footer {
                                sec.footers.push(legacy);
                                sec_def.footers.push(rhf);
                            } else {
                                sec.headers.push(legacy);
                                sec_def.headers.push(rhf);
                            }
                        }
                        "MASTERPAGE" => {
                            let rmp = parse_master_page(reader, &e, false, out, depth + 1)?;
                            sec.master_pages.push(rmp.to_legacy());
                            sec_def.master_pages.push(rmp);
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
                        "P" => {
                            let para_idx = sec.paragraphs.len();
                            let (para, ext) = parse_paragraph(
                                reader,
                                &e,
                                true,
                                Some((&mut sec, &mut sec_def)),
                                out,
                                depth + 1,
                            )?;
                            sec.paragraphs.push(para);
                            if para_ext_has_data(&ext) {
                                out.paragraph_exts.insert((sec_idx, para_idx), ext);
                            }
                        }
                        "SECDEF" => {
                            parse_secdef(reader, &e, true, &mut sec, &mut sec_def, out, depth + 1)?;
                        }
                        "PAGEDEF" => {
                            parse_pagedef(
                                reader,
                                &e,
                                true,
                                &mut sec,
                                &mut sec_def,
                                out,
                                depth + 1,
                            )?;
                        }
                        "PAGEMARGIN" => {
                            apply_page_margin(&e, &mut sec.page_def);
                            sec_def.page_def.page = sec.page_def;
                        }
                        "COLDEF" => {
                            let cd = parse_coldef(reader, &e, true, out, depth + 1)?;
                            sec.column_def = cd.to_legacy();
                            sec_def.col_def = cd;
                        }
                        "HEADER" | "FOOTER" => {
                            let is_footer = tag == "FOOTER";
                            let rhf =
                                parse_header_footer(reader, &e, true, is_footer, out, depth + 1)?;
                            let legacy = rhf.to_legacy();
                            if is_footer {
                                sec.footers.push(legacy);
                                sec_def.footers.push(rhf);
                            } else {
                                sec.headers.push(legacy);
                                sec_def.headers.push(rhf);
                            }
                        }
                        "MASTERPAGE" => {
                            let rmp = parse_master_page(reader, &e, true, out, depth + 1)?;
                            sec.master_pages.push(rmp.to_legacy());
                            sec_def.master_pages.push(rmp);
                        }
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
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "SECTION" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    if sec.paragraphs.is_empty() {
        sec.paragraphs.push(Paragraph::default());
    }
    Ok((sec, sec_def))
}

fn para_ext_has_data(ext: &ParagraphExt) -> bool {
    ext.column_break_mask != 0
        || ext.char_count_msb
        || ext.is_merged_by_track != 0
        || !ext.range_tags.is_empty()
        || !ext.field_ranges.is_empty()
        || !ext.orphan_field_ends.is_empty()
        || !ext.tab_extended.is_empty()
        || !ext.title_marks.is_empty()
        || !ext.markpen_marks.is_empty()
        || !ext.track_change_markers.is_empty()
        || !ext.ctrl_data_records.is_empty()
        || !ext.rich_controls.is_empty()
        || !ext.preservation.is_empty()
}

// ── PARALIST ────────────────────────────────────────────────────────────────

struct ParaListMeta {
    vertical_align: VerticalAlign,
    line_wrap: CellLineWrap,
    text_direction: VerticalTextMode,
    text_width: HwpUnit,
    text_height: HwpUnit,
}

fn parse_paralist(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(Vec<Paragraph>, ParaListMeta)> {
    check_depth(depth, out.max_depth)?;
    let meta = ParaListMeta {
        vertical_align: parse_hml_vert_align(attr_str(start_e, "VertAlign").as_deref()),
        line_wrap: match attr_str(start_e, "LineWrap")
            .unwrap_or_default()
            .trim()
            .to_ascii_uppercase()
            .as_str()
        {
            "NOBREAK" | "NO_BREAK" => CellLineWrap::NoBreak,
            "SQUEEZE" => CellLineWrap::Squeeze,
            _ => CellLineWrap::Break,
        },
        text_direction: parse_hml_vertical_text_mode(attr_str(start_e, "TextDirection").as_deref()),
        text_width: HwpUnit::new(attr_i32(start_e, "TextWidth").unwrap_or(0)),
        text_height: HwpUnit::new(attr_i32(start_e, "TextHeight").unwrap_or(0)),
    };

    let mut paragraphs = Vec::new();
    if is_empty {
        return Ok((paragraphs, meta));
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                    paragraphs.push(p);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    paragraphs.push(p);
                } else {
                    let unk = capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PARALIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok((paragraphs, meta))
}

// ── PARAGRAPH & TEXT ────────────────────────────────────────────────────────

struct OpenField {
    begin_id: u32,
    start_pos: u32,
    run_start_idx: usize,
    char_shape_id: u16,
    field: RichFieldControl,
}

struct ParaState {
    para: Paragraph,
    ext: ParagraphExt,
    char_pos: u32,
    markpen_stack: Vec<(u32, ColorRef)>,
    open_fields: Vec<OpenField>,
}

impl ParaState {
    fn push_text(&mut self, char_shape_id: u16, txt: &str) {
        if txt.is_empty() {
            return;
        }
        self.char_pos = self.char_pos.saturating_add(txt.chars().count() as u32);
        if let Some(open) = self.open_fields.last_mut() {
            open.field.text.push_str(txt);
        }
        self.para.runs.push(Run::text(char_shape_id, txt));
    }

    fn push_control(&mut self, char_shape_id: u16, ctrl: InlineControl) {
        self.char_pos = self.char_pos.saturating_add(1);
        self.para.runs.push(Run::control(char_shape_id, ctrl));
    }

    fn close_field(&mut self, begin_id_ref: Option<u32>) {
        let match_idx = if let Some(bid) = begin_id_ref {
            self.open_fields
                .iter()
                .rposition(|f| f.begin_id == bid)
                .or_else(|| {
                    if self.open_fields.is_empty() {
                        None
                    } else {
                        Some(self.open_fields.len() - 1)
                    }
                })
        } else if !self.open_fields.is_empty() {
            Some(self.open_fields.len() - 1)
        } else {
            None
        };

        let Some(idx) = match_idx else {
            self.ext.orphan_field_ends.push(OrphanFieldEnd {
                pos: self.char_pos,
                begin_id_ref: begin_id_ref.unwrap_or(0),
            });
            return;
        };

        let mut open = self.open_fields.remove(idx);
        if !open.field.text.is_empty() {
            open.field.dirty = true;
        }

        // Replace plain-text-only runs accumulated inside the field with the single InlineControl::Field
        // so `plain_text()` does not duplicate text.
        let only_plain_text = open.run_start_idx <= self.para.runs.len()
            && self.para.runs[open.run_start_idx..]
                .iter()
                .all(|r| r.control.is_none());
        if only_plain_text {
            self.para.runs.truncate(open.run_start_idx);
        }
        self.para.runs.push(Run::control(
            open.char_shape_id,
            InlineControl::Field(open.field.to_legacy()),
        ));

        self.ext
            .rich_controls
            .push(RichInlineControl::Field(Box::new(open.field.clone())));
        self.ext.field_ranges.push(FieldRange {
            begin_id: open.begin_id,
            start_pos: open.start_pos,
            end_pos: self.char_pos,
            field: open.field,
        });
    }
}

fn parse_paragraph(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    mut sec_ctx: Option<(&mut Section, &mut SectionDef)>,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(Paragraph, ParagraphExt)> {
    check_depth(depth, out.max_depth)?;
    let id = attr_u32_any(start_e, &["InstId", "Id"]).unwrap_or(0);
    let para_shape_id = attr_u16(start_e, "ParaShape").unwrap_or(0);
    let style_id = attr_u16(start_e, "Style").unwrap_or(0);
    let page_break = parse_hml_bool(attr_str(start_e, "PageBreak").as_deref());
    let column_break = parse_hml_bool(attr_str(start_e, "ColumnBreak").as_deref());

    let para = Paragraph {
        id,
        para_shape_id,
        style_id,
        page_break,
        column_break,
        runs: Vec::new(),
        line_segs: Vec::new(),
    };
    let mut ext = ParagraphExt {
        column_break_mask: para.column_break_mask(),
        ..ParagraphExt::default()
    };

    if is_empty {
        return Ok((para, ext));
    }

    let mut state = ParaState {
        para,
        ext: std::mem::take(&mut ext),
        char_pos: 0,
        markpen_stack: Vec::new(),
        open_fields: Vec::new(),
    };

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "TEXT" => {
                        let cs_id = attr_u16(&e, "CharShape").unwrap_or(0);
                        parse_text_run(
                            reader,
                            cs_id,
                            &mut state,
                            sec_ctx.as_mut().map(|(s, d)| (&mut **s, &mut **d)),
                            out,
                            depth + 1,
                        )?;
                    }
                    "LINESEGARRAY" => {
                        parse_lineseg_array(
                            reader,
                            &mut state.para.line_segs,
                            depth + 1,
                            out.max_depth,
                        )?;
                    }
                    _ => {
                        handle_inline_element(
                            reader,
                            &tag,
                            &e,
                            false,
                            0,
                            &mut state,
                            sec_ctx.as_mut().map(|(s, d)| (&mut **s, &mut **d)),
                            out,
                            depth + 1,
                        )?;
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "TEXT" | "LINESEGARRAY" => {}
                    _ => {
                        handle_inline_element(
                            reader,
                            &tag,
                            &e,
                            true,
                            0,
                            &mut state,
                            sec_ctx.as_mut().map(|(s, d)| (&mut **s, &mut **d)),
                            out,
                            depth + 1,
                        )?;
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "P" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    // Flush any unclosed open fields cleanly into FieldRange without losing text
    while let Some(open) = state.open_fields.pop() {
        state
            .ext
            .rich_controls
            .push(RichInlineControl::Field(Box::new(open.field.clone())));
        state.ext.field_ranges.push(FieldRange {
            begin_id: open.begin_id,
            start_pos: open.start_pos,
            end_pos: state.char_pos,
            field: open.field,
        });
    }

    Ok((state.para, state.ext))
}

fn parse_text_run(
    reader: &mut Reader<&[u8]>,
    char_shape_id: u16,
    state: &mut ParaState,
    mut sec_ctx: Option<(&mut Section, &mut SectionDef)>,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    check_depth(depth, out.max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "CHAR" {
                    parse_char_element(reader, char_shape_id, state, out, depth + 1)?;
                } else {
                    handle_inline_element(
                        reader,
                        &tag,
                        &e,
                        false,
                        char_shape_id,
                        state,
                        sec_ctx.as_mut().map(|(s, d)| (&mut **s, &mut **d)),
                        out,
                        depth + 1,
                    )?;
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag != "CHAR" {
                    handle_inline_element(
                        reader,
                        &tag,
                        &e,
                        true,
                        char_shape_id,
                        state,
                        sec_ctx.as_mut().map(|(s, d)| (&mut **s, &mut **d)),
                        out,
                        depth + 1,
                    )?;
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "TEXT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_char_element(
    reader: &mut Reader<&[u8]>,
    char_shape_id: u16,
    state: &mut ParaState,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    check_depth(depth, out.max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(e)) => {
                let txt: &str = e.as_ref();
                if !txt.is_empty() {
                    state.push_text(char_shape_id, txt);
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(txt) = crate::zip_util::resolve_xml_general_ref(&e) {
                    state.push_text(char_shape_id, &txt);
                }
            }
            Ok(Event::CData(e)) => {
                let txt: &str = e.as_ref();
                if !txt.is_empty() {
                    state.push_text(char_shape_id, txt);
                }
            }
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                handle_char_inline_tag(
                    reader,
                    &tag,
                    &e,
                    false,
                    char_shape_id,
                    state,
                    out,
                    depth + 1,
                )?;
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                handle_char_inline_tag(
                    reader,
                    &tag,
                    &e,
                    true,
                    char_shape_id,
                    state,
                    out,
                    depth + 1,
                )?;
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CHAR" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_char_inline_tag(
    reader: &mut Reader<&[u8]>,
    tag: &str,
    e: &BytesStart<'_>,
    is_empty: bool,
    char_shape_id: u16,
    state: &mut ParaState,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    match tag {
        "TAB" => {
            state.push_control(char_shape_id, InlineControl::Tab);
            if !is_empty {
                let _ = read_element_text(reader, "TAB", depth, out.max_depth)?;
            }
        }
        "LINEBREAK" => {
            state.push_control(char_shape_id, InlineControl::LineBreak);
            if !is_empty {
                let _ = read_element_text(reader, "LINEBREAK", depth, out.max_depth)?;
            }
        }
        "HYPHEN" => {
            state.push_text(char_shape_id, "-");
            if !is_empty {
                let _ = read_element_text(reader, "HYPHEN", depth, out.max_depth)?;
            }
        }
        "NBSPACE" | "FWSPACE" => {
            state.push_text(char_shape_id, " ");
            if !is_empty {
                let _ = read_element_text(reader, tag, depth, out.max_depth)?;
            }
        }
        "TITLEMARK" => {
            let ignore = attr_bool(e, "Ignore").unwrap_or(false);
            state.ext.title_marks.push(TitleMark {
                pos: state.char_pos,
                ignore,
            });
            if !is_empty {
                let _ = read_element_text(reader, "TITLEMARK", depth, out.max_depth)?;
            }
        }
        "MARKPENBEGIN" => {
            let color = parse_hml_color(attr_str(e, "Color").as_deref())
                .unwrap_or(ColorRef::rgb(255, 255, 0));
            state.markpen_stack.push((state.char_pos, color));
            if !is_empty {
                let _ = read_element_text(reader, "MARKPENBEGIN", depth, out.max_depth)?;
            }
        }
        "MARKPENEND" => {
            if let Some((start, color)) = state.markpen_stack.pop() {
                state.ext.markpen_marks.push(MarkpenMark {
                    start,
                    end: state.char_pos,
                    color,
                });
            }
            if !is_empty {
                let _ = read_element_text(reader, "MARKPENEND", depth, out.max_depth)?;
            }
        }
        _ => {
            let unk = capture_unknown_element(reader, e, is_empty, depth, out.max_depth)?;
            state.ext.preservation.unknown_xml_elements.push(unk);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_inline_element(
    reader: &mut Reader<&[u8]>,
    tag: &str,
    e: &BytesStart<'_>,
    is_empty: bool,
    char_shape_id: u16,
    state: &mut ParaState,
    mut sec_ctx: Option<(&mut Section, &mut SectionDef)>,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    match tag {
        "TAB" | "LINEBREAK" | "HYPHEN" | "NBSPACE" | "FWSPACE" | "TITLEMARK" | "MARKPENBEGIN"
        | "MARKPENEND" => {
            handle_char_inline_tag(reader, tag, e, is_empty, char_shape_id, state, out, depth)?;
        }
        "SECDEF" => {
            if let Some((sec, sec_def)) = sec_ctx.as_mut() {
                parse_secdef(reader, e, is_empty, sec, sec_def, out, depth)?;
            } else {
                let mut dummy_sec = Section::new(0);
                let mut dummy_def = SectionDef::default();
                parse_secdef(
                    reader,
                    e,
                    is_empty,
                    &mut dummy_sec,
                    &mut dummy_def,
                    out,
                    depth,
                )?;
            }
        }
        "COLDEF" => {
            let cd = parse_coldef(reader, e, is_empty, out, depth)?;
            if let Some((sec, sec_def)) = sec_ctx.as_mut() {
                sec.column_def = cd.to_legacy();
                sec_def.col_def = cd.clone();
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::ColumnDef(Box::new(cd)));
        }
        "HEADER" | "FOOTER" => {
            let is_footer = tag == "FOOTER";
            let rhf = parse_header_footer(reader, e, is_empty, is_footer, out, depth)?;
            let legacy = rhf.to_legacy();
            if let Some((sec, sec_def)) = sec_ctx.as_mut() {
                if is_footer {
                    sec.footers.push(legacy);
                    sec_def.footers.push(rhf.clone());
                } else {
                    sec.headers.push(legacy);
                    sec_def.headers.push(rhf.clone());
                }
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::HeaderFooter(Box::new(rhf)));
        }
        "TABLE" => {
            let default_w = sec_ctx
                .as_ref()
                .map(|(s, _)| s.page_def.content_width())
                .unwrap_or_else(|| HwpUnit::from_mm(150.0));
            let (tbl, rich_tbl) = parse_table(reader, e, is_empty, default_w, out, depth)?;
            out.rich_tables.insert(rich_tbl.id, rich_tbl.clone());
            state.push_control(char_shape_id, InlineControl::Table(Box::new(tbl)));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Table(Box::new(rich_tbl)));
        }
        "PICTURE" => {
            let (pic, rich) = parse_picture(reader, e, is_empty, out, depth)?;
            state.push_control(char_shape_id, InlineControl::Picture(pic));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich)));
        }
        "EQUATION" => {
            let (eq, rich) = parse_equation(reader, e, is_empty, out, depth)?;
            state.push_control(char_shape_id, InlineControl::Equation(eq));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(rich)));
        }
        "RECTANGLE" | "LINE" | "ELLIPSE" | "ARC" | "POLYGON" | "CURVE" | "CONNECTLINE"
        | "CONTAINER" | "TEXTART" | "OLE" => {
            let parsed = parse_shape_element(reader, tag, e, is_empty, out, depth)?;
            if let Some(legacy_ctrl) = parsed.legacy_control {
                state.push_control(char_shape_id, legacy_ctrl);
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Shape(Box::new(parsed.rich)));
        }
        "FOOTNOTE" | "ENDNOTE" => {
            let is_endnote = tag == "ENDNOTE";
            let fn_obj = parse_footnote(reader, e, is_empty, is_endnote, out, depth)?;
            state.push_control(char_shape_id, InlineControl::Footnote(Box::new(fn_obj)));
        }
        "FIELDBEGIN" => {
            let (begin_id, field) = parse_field_begin(reader, e, is_empty, out, depth)?;
            state.open_fields.push(OpenField {
                begin_id,
                start_pos: state.char_pos,
                run_start_idx: state.para.runs.len(),
                char_shape_id,
                field,
            });
        }
        "FIELDEND" => {
            let begin_id_ref = attr_u32_any(e, &["BeginId", "BeginIDRef", "Id"]);
            if !is_empty {
                let _ = read_element_text(reader, "FIELDEND", depth, out.max_depth)?;
            }
            state.close_field(begin_id_ref);
        }
        "FIELD" => {
            let field = parse_shorthand_field(reader, e, is_empty, out, depth)?;
            let start = state.char_pos;
            state.push_control(char_shape_id, InlineControl::Field(field.to_legacy()));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Field(Box::new(field.clone())));
            state.ext.field_ranges.push(FieldRange {
                begin_id: field.field_id,
                start_pos: start,
                end_pos: state.char_pos,
                field,
            });
        }
        "BOOKMARK" => {
            let name = attr_str(e, "Name").unwrap_or_default();
            if !is_empty {
                let _ = read_element_text(reader, "BOOKMARK", depth, out.max_depth)?;
            }
            let legacy = FieldControl {
                kind: FieldKind::Bookmark,
                name: name.clone(),
                command: String::new(),
                instruction: String::new(),
                text: String::new(),
            };
            state.push_control(char_shape_id, InlineControl::Field(legacy));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Bookmark(BookmarkControl { name }));
        }
        "HYPERLINK" => {
            let url = attr_str_any(e, &["Url", "Command", "Href"]).unwrap_or_default();
            let target_type = attr_str_any(e, &["Target", "Type"]).unwrap_or_default();
            let attr_text = attr_str(e, "Text").unwrap_or_default();
            let inner_text = if is_empty {
                String::new()
            } else {
                read_element_text(reader, "HYPERLINK", depth, out.max_depth)?
            };
            let text = if !inner_text.is_empty() {
                inner_text
            } else {
                attr_text
            };
            let legacy = FieldControl {
                kind: FieldKind::Hyperlink,
                name: String::new(),
                command: url.clone(),
                instruction: String::new(),
                text: text.clone(),
            };
            state.push_control(char_shape_id, InlineControl::Field(legacy));
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Hyperlink(HyperlinkControl {
                    url,
                    target_type,
                    text,
                }));
        }
        "DUTMAL" => {
            let ruby = parse_dutmal(reader, e, is_empty, out, depth)?;
            if !ruby.main_text.is_empty() {
                state.push_text(char_shape_id, &ruby.main_text);
            }
            state.ext.rich_controls.push(RichInlineControl::Ruby(ruby));
        }
        "COMPOSE" => {
            let overlap = parse_compose(reader, e, is_empty, out, depth)?;
            if !overlap.chars.is_empty() {
                state.push_text(char_shape_id, &overlap.chars);
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::CharOverlap(overlap));
        }
        "HIDDENCOMMENT" => {
            let hc = parse_hidden_comment(reader, is_empty, out, depth)?;
            state
                .ext
                .rich_controls
                .push(RichInlineControl::HiddenComment(Box::new(hc)));
        }
        "AUTONUM" => {
            let an = parse_auto_num(reader, e, is_empty, out, depth)?;
            state.ext.rich_controls.push(RichInlineControl::AutoNum(an));
        }
        "NEWNUM" => {
            let nn = NewNum {
                kind: parse_hml_auto_num_kind(attr_str_any(e, &["NumberType", "Type"]).as_deref()),
                number: attr_u16(e, "Number").unwrap_or(1),
            };
            if !is_empty {
                let _ = read_element_text(reader, "NEWNUM", depth, out.max_depth)?;
            }
            state.ext.rich_controls.push(RichInlineControl::NewNum(nn));
        }
        "PAGENUM" => {
            let pnp = parse_page_num_pos(e);
            if !is_empty {
                let _ = read_element_text(reader, "PAGENUM", depth, out.max_depth)?;
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::PageNumPos(pnp));
        }
        "PAGEHIDING" => {
            let flags = parse_page_hiding_attrs(e);
            if !is_empty {
                let _ = read_element_text(reader, "PAGEHIDING", depth, out.max_depth)?;
            }
            if let Some((_, sec_def)) = sec_ctx.as_mut() {
                sec_def.page_hiding = flags;
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::PageHiding(flags));
        }
        "PAGENUMCTRL" => {
            let ctrl = PageNumCtrl {
                page_starts_on: parse_hml_apply_target(
                    attr_str_any(e, &["PageStartsOn", "Type"]).as_deref(),
                ),
            };
            if !is_empty {
                let _ = read_element_text(reader, "PAGENUMCTRL", depth, out.max_depth)?;
            }
            state
                .ext
                .rich_controls
                .push(RichInlineControl::PageNumCtrl(ctrl));
        }
        "INDEXMARK" => {
            let im = parse_index_mark(reader, e, is_empty, out, depth)?;
            state
                .ext
                .rich_controls
                .push(RichInlineControl::IndexMark(im));
        }
        _ => {
            let unk = capture_unknown_element(reader, e, is_empty, depth, out.max_depth)?;
            state
                .ext
                .rich_controls
                .push(RichInlineControl::Unknown(UnknownControl {
                    ctrl_id: *b"unk ",
                    raw_records: Vec::new(),
                    raw_xml: Some(unk.raw_xml.clone()),
                }));
            state.ext.preservation.unknown_xml_elements.push(unk);
        }
    }
    Ok(())
}

// ── SECDEF ──────────────────────────────────────────────────────────────────

fn parse_secdef(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    sec: &mut Section,
    sec_def: &mut SectionDef,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    check_depth(depth, out.max_depth)?;

    if let Some(td) = attr_str(start_e, "TextDirection") {
        let mode = parse_hml_vertical_text_mode(Some(&td));
        sec.vertical_mode = mode;
        sec_def.text_direction = mode;
        sec_def.set_flag(
            SectionDef::FLAG_TEXT_DIRECTION_VERTICAL,
            !matches!(mode, VerticalTextMode::Horizontal),
        );
    }
    if let Some(sc) = attr_i32(start_e, "SpaceColumns") {
        sec_def.column_spacing = HwpUnit::new(sc);
    }
    if let Some(lg) = attr_i32(start_e, "LineGrid") {
        sec_def.line_grid = HwpUnit::new(lg);
    }
    if let Some(cg) = attr_i32(start_e, "CharGrid") {
        sec_def.char_grid = HwpUnit::new(cg);
    }
    if let Some(ts) = attr_i32(start_e, "TabStop") {
        sec_def.default_tab_spacing = HwpUnit::new(ts);
    }
    if let Some(os) = attr_u16(start_e, "OutlineShape") {
        sec_def.outline_numbering_id = os;
    }
    if let Some(ms) = attr_u16_any(start_e, &["MemoShapeId", "MemoShape"]) {
        sec_def.memo_shape_id = ms;
    }
    if let Some(fb) = attr_bool(start_e, "FirstBorder") {
        sec_def.set_flag(SectionDef::FLAG_FIRST_PAGE_BORDER, fb);
    }
    if let Some(ff) = attr_bool(start_e, "FirstFill") {
        sec_def.set_flag(SectionDef::FLAG_FIRST_PAGE_FILL, ff);
    }

    if is_empty {
        return Ok(());
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PAGEDEF" => {
                        parse_pagedef(reader, &e, false, sec, sec_def, out, depth + 1)?;
                    }
                    "PAGEMARGIN" => {
                        apply_page_margin(&e, &mut sec.page_def);
                        sec_def.page_def.page = sec.page_def;
                    }
                    "STARTNUMBER" => apply_start_number(&e, sec_def),
                    "HIDE" => apply_secdef_hide(&e, sec_def),
                    "FOOTNOTESHAPE" => {
                        sec_def.footnote_shape =
                            parse_footnote_shape(reader, false, out, depth + 1)?;
                    }
                    "ENDNOTESHAPE" => {
                        sec_def.endnote_shape = parse_endnote_shape(reader, false, out, depth + 1)?;
                    }
                    "PAGEBORDERFILL" => {
                        let pbf = parse_page_border_fill(reader, &e, false, out, depth + 1)?;
                        store_page_border_fill(pbf, sec_def);
                    }
                    "LINENUMBERSHAPE" => {
                        sec_def.line_number_shape = Some(parse_line_number_shape(&e));
                    }
                    "MASTERPAGE" => {
                        let rmp = parse_master_page(reader, &e, false, out, depth + 1)?;
                        sec.master_pages.push(rmp.to_legacy());
                        sec_def.master_pages.push(rmp);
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
                    "PAGEDEF" => {
                        parse_pagedef(reader, &e, true, sec, sec_def, out, depth + 1)?;
                    }
                    "PAGEMARGIN" => {
                        apply_page_margin(&e, &mut sec.page_def);
                        sec_def.page_def.page = sec.page_def;
                    }
                    "STARTNUMBER" => apply_start_number(&e, sec_def),
                    "HIDE" => apply_secdef_hide(&e, sec_def),
                    "FOOTNOTESHAPE" => {}
                    "ENDNOTESHAPE" => {}
                    "PAGEBORDERFILL" => {
                        let pbf = parse_page_border_fill(reader, &e, true, out, depth + 1)?;
                        store_page_border_fill(pbf, sec_def);
                    }
                    "LINENUMBERSHAPE" => {
                        sec_def.line_number_shape = Some(parse_line_number_shape(&e));
                    }
                    "MASTERPAGE" => {
                        let rmp = parse_master_page(reader, &e, true, out, depth + 1)?;
                        sec.master_pages.push(rmp.to_legacy());
                        sec_def.master_pages.push(rmp);
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "SECDEF" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_pagedef(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    sec: &mut Section,
    sec_def: &mut SectionDef,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    if let Some(w) = attr_i32(start_e, "Width")
        && w > 0
    {
        sec.page_def.width = HwpUnit::new(w);
    }
    if let Some(h) = attr_i32(start_e, "Height")
        && h > 0
    {
        sec.page_def.height = HwpUnit::new(h);
    }
    if let Some(l) = attr_str(start_e, "Landscape") {
        sec.page_def.landscape = l == "1"
            || l.eq_ignore_ascii_case("true")
            || l.eq_ignore_ascii_case("landscape")
            || l.eq_ignore_ascii_case("narrowly");
    }
    sec_def.page_def.binding = parse_hml_page_binding(attr_str(start_e, "GutterType").as_deref());

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if tag == "PAGEMARGIN" {
                        apply_page_margin(&e, &mut sec.page_def);
                    } else {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::Empty(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    if tag == "PAGEMARGIN" {
                        apply_page_margin(&e, &mut sec.page_def);
                    } else {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PAGEDEF" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    sec_def.page_def.page = sec.page_def;
    sec_def.page_def.raw_attr =
        u32::from(sec.page_def.landscape) | (u32::from(sec_def.page_def.binding.to_hwp5()) << 1);
    Ok(())
}

fn apply_page_margin(e: &BytesStart<'_>, pd: &mut PageDef) {
    pd.margins = Margins {
        left: HwpUnit::new(attr_i32(e, "Left").unwrap_or(pd.margins.left.raw())),
        right: HwpUnit::new(attr_i32(e, "Right").unwrap_or(pd.margins.right.raw())),
        top: HwpUnit::new(attr_i32(e, "Top").unwrap_or(pd.margins.top.raw())),
        bottom: HwpUnit::new(attr_i32(e, "Bottom").unwrap_or(pd.margins.bottom.raw())),
    };
    if let Some(h) = attr_i32(e, "Header") {
        pd.header_margin = HwpUnit::new(h);
    }
    if let Some(f) = attr_i32(e, "Footer") {
        pd.footer_margin = HwpUnit::new(f);
    }
    if let Some(g) = attr_i32(e, "Gutter") {
        pd.gutter = HwpUnit::new(g);
    }
}

fn apply_start_number(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    if let Some(v) = attr_u16(e, "Page") {
        sec_def.start_numbers.page = v;
    }
    if let Some(v) = attr_u16_any(e, &["Picture", "Figure"]) {
        sec_def.start_numbers.picture = v;
    }
    if let Some(v) = attr_u16(e, "Table") {
        sec_def.start_numbers.table = v;
    }
    if let Some(v) = attr_u16(e, "Equation") {
        sec_def.start_numbers.equation = v;
    }
    if let Some(pso) = attr_str(e, "PageStartsOn") {
        let non_both = !pso.eq_ignore_ascii_case("Both") && !pso.is_empty();
        sec_def.set_flag(SectionDef::FLAG_PAGE_STARTS_ON, non_both);
    }
}

fn apply_secdef_hide(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    let flags = PageHidingFlags {
        hide_header: parse_hml_bool(attr_str(e, "Header").as_deref()),
        hide_footer: parse_hml_bool(attr_str(e, "Footer").as_deref()),
        hide_master_page: parse_hml_bool(attr_str(e, "MasterPage").as_deref()),
        hide_border: parse_hml_bool(attr_str(e, "Border").as_deref()),
        hide_fill: parse_hml_bool(attr_str(e, "Fill").as_deref()),
        hide_page_num: parse_hml_bool(attr_str(e, "PageNumPos").as_deref()),
    };
    sec_def.page_hiding = flags;
    sec_def.set_flag(SectionDef::FLAG_HIDE_HEADER, flags.hide_header);
    sec_def.set_flag(SectionDef::FLAG_HIDE_FOOTER, flags.hide_footer);
    sec_def.set_flag(SectionDef::FLAG_HIDE_MASTER_PAGE, flags.hide_master_page);
    sec_def.set_flag(SectionDef::FLAG_HIDE_BORDER, flags.hide_border);
    sec_def.set_flag(SectionDef::FLAG_HIDE_FILL, flags.hide_fill);
    sec_def.set_flag(SectionDef::FLAG_HIDE_PAGE_NUM, flags.hide_page_num);
    if let Some(empty_line) = attr_bool(e, "EmptyLine") {
        sec_def.set_flag(SectionDef::FLAG_HIDE_EMPTY_LINE, empty_line);
    }
}

fn parse_footnote_shape(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<FootnoteShape> {
    let mut fs = FootnoteShape::default();
    if is_empty {
        return Ok(fs);
    }
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "AUTONUMFORMAT" => {
                        fs.number_format = parse_hml_num_format(attr_str(&e, "Type").as_deref());
                        if let Some(ch) = attr_str(&e, "UserChar").and_then(|s| s.chars().next()) {
                            fs.user_char = ch;
                        }
                        if let Some(ch) = attr_str(&e, "PrefixChar").and_then(|s| s.chars().next())
                        {
                            fs.prefix_char = ch;
                        }
                        if let Some(ch) = attr_str(&e, "SuffixChar").and_then(|s| s.chars().next())
                        {
                            fs.suffix_char = ch;
                        }
                        if let Some(sup) = attr_bool(&e, "Superscript") {
                            fs.superscript = sup;
                        }
                    }
                    "NOTELINE" => {
                        fs.separator_length =
                            parse_hml_separator_length(attr_str(&e, "Length").as_deref());
                        fs.separator_line = parse_hml_rich_border_edge(&e);
                    }
                    "NOTESPACING" => {
                        if let Some(v) = attr_i32(&e, "AboveLine") {
                            fs.separator_margin_top = HwpUnit::new(v);
                        }
                        if let Some(v) = attr_i32(&e, "BelowLine") {
                            fs.separator_margin_bottom = HwpUnit::new(v);
                        }
                        if let Some(v) = attr_i32(&e, "BetweenNotes") {
                            fs.note_spacing = HwpUnit::new(v);
                        }
                    }
                    "NOTENUMBERING" => {
                        fs.numbering = parse_hml_note_numbering(attr_str(&e, "Type").as_deref());
                        if let Some(n) = attr_u16(&e, "NewNumber") {
                            fs.start_number = n;
                        }
                    }
                    "NOTEPLACEMENT" => {
                        fs.placement =
                            parse_hml_footnote_placement(attr_str(&e, "Place").as_deref());
                        if let Some(b) = attr_bool(&e, "BeneathText") {
                            fs.beneath_text = b;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FOOTNOTESHAPE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    let _ = (out, depth);
    Ok(fs)
}

fn parse_endnote_shape(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<EndnoteShape> {
    let mut es = EndnoteShape::default();
    if is_empty {
        return Ok(es);
    }
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "AUTONUMFORMAT" => {
                        es.number_format = parse_hml_num_format(attr_str(&e, "Type").as_deref());
                        if let Some(ch) = attr_str(&e, "UserChar").and_then(|s| s.chars().next()) {
                            es.user_char = ch;
                        }
                        if let Some(ch) = attr_str(&e, "PrefixChar").and_then(|s| s.chars().next())
                        {
                            es.prefix_char = ch;
                        }
                        if let Some(ch) = attr_str(&e, "SuffixChar").and_then(|s| s.chars().next())
                        {
                            es.suffix_char = ch;
                        }
                        if let Some(sup) = attr_bool(&e, "Superscript") {
                            es.superscript = sup;
                        }
                    }
                    "NOTELINE" => {
                        es.separator_length =
                            parse_hml_separator_length(attr_str(&e, "Length").as_deref());
                        es.separator_line = parse_hml_rich_border_edge(&e);
                    }
                    "NOTESPACING" => {
                        if let Some(v) = attr_i32(&e, "AboveLine") {
                            es.separator_margin_top = HwpUnit::new(v);
                        }
                        if let Some(v) = attr_i32(&e, "BelowLine") {
                            es.separator_margin_bottom = HwpUnit::new(v);
                        }
                        if let Some(v) = attr_i32(&e, "BetweenNotes") {
                            es.note_spacing = HwpUnit::new(v);
                        }
                    }
                    "NOTENUMBERING" => {
                        es.numbering = parse_hml_note_numbering(attr_str(&e, "Type").as_deref());
                        if let Some(n) = attr_u16(&e, "NewNumber") {
                            es.start_number = n;
                        }
                    }
                    "NOTEPLACEMENT" => {
                        es.placement =
                            parse_hml_endnote_placement(attr_str(&e, "Place").as_deref());
                        if let Some(b) = attr_bool(&e, "BeneathText") {
                            es.beneath_text = b;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "ENDNOTESHAPE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    let _ = (out, depth);
    Ok(es)
}

fn parse_page_border_fill(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<PageBorderFill> {
    let apply_to = parse_hml_apply_target(attr_str(start_e, "Type").as_deref());
    // Note: Hancom HML has a well-known typo `BorferFill` in real files; accept both!
    let border_fill_id = attr_u16_any(start_e, &["BorderFill", "BorferFill"]).unwrap_or(0);
    let text_border = attr_bool(start_e, "TextBorder").unwrap_or(true);
    let fill_area = parse_hml_page_fill_area(attr_str(start_e, "FillArea").as_deref());
    let header_inside = parse_hml_bool(attr_str(start_e, "HeaderInside").as_deref());
    let footer_inside = parse_hml_bool(attr_str(start_e, "FooterInside").as_deref());

    let mut pbf = PageBorderFill {
        apply_to,
        basis: parse_hml_page_border_basis(text_border),
        fill_area,
        border_fill_id,
        offsets: Margins::default(),
        header_inside,
        footer_inside,
        text_border,
        raw_attr: 0,
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                    if tag_upper(e.name().as_ref()) == "PAGEOFFSET" {
                        pbf.offsets = Margins {
                            left: HwpUnit::new(attr_i32(&e, "Left").unwrap_or(0)),
                            right: HwpUnit::new(attr_i32(&e, "Right").unwrap_or(0)),
                            top: HwpUnit::new(attr_i32(&e, "Top").unwrap_or(0)),
                            bottom: HwpUnit::new(attr_i32(&e, "Bottom").unwrap_or(0)),
                        };
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PAGEBORDERFILL" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }
    let _ = (out, depth);
    Ok(pbf)
}

fn store_page_border_fill(pbf: PageBorderFill, sec_def: &mut SectionDef) {
    let idx = match pbf.apply_to {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    };
    sec_def.page_border_fills[idx] = pbf;
}

fn parse_line_number_shape(e: &BytesStart<'_>) -> LineNumberShape {
    LineNumberShape {
        restart_type: parse_hml_line_number_restart(attr_str(e, "RestartType").as_deref()),
        count_by: attr_u32(e, "CountBy").unwrap_or(1),
        distance: HwpUnit::new(attr_i32(e, "Distance").unwrap_or(1417)),
        start_number: attr_u32(e, "StartNumber").unwrap_or(1),
    }
}

fn parse_master_page(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<RichMasterPage> {
    check_depth(depth, out.max_depth)?;
    let page_num = attr_u32_any(start_e, &["PageNumber", "Page"]);
    let apply_to = parse_hml_master_page_target(
        attr_str_any(start_e, &["Type", "ApplyPageType"]).as_deref(),
        page_num,
    );
    let mut mp = RichMasterPage {
        apply_to,
        is_extension: parse_hml_bool(attr_str(start_e, "IsExtension").as_deref()),
        overlap: parse_hml_bool(attr_str_any(start_e, &["Overlap", "PageDuplicate"]).as_deref()),
        replace_base: parse_hml_bool(attr_str(start_e, "ReplaceBase").as_deref()),
        master_front: parse_hml_bool(attr_str(start_e, "PageFront").as_deref()),
        text_width: HwpUnit::new(attr_i32(start_e, "TextWidth").unwrap_or(0)),
        text_height: HwpUnit::new(attr_i32(start_e, "TextHeight").unwrap_or(0)),
        paragraphs: Vec::new(),
        raw_list_header: None,
    };
    if is_empty {
        return Ok(mp);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARALIST" => {
                        let (paras, meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        mp.paragraphs.extend(paras);
                        if meta.text_width.raw() > 0 {
                            mp.text_width = meta.text_width;
                        }
                        if meta.text_height.raw() > 0 {
                            mp.text_height = meta.text_height;
                        }
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        mp.paragraphs.push(p);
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
                if tag == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    mp.paragraphs.push(p);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "MASTERPAGE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(mp)
}

// ── COLDEF ──────────────────────────────────────────────────────────────────

fn parse_coldef(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<ColDef> {
    check_depth(depth, out.max_depth)?;
    let mut cd = ColDef {
        column_type: parse_hml_column_type(attr_str(start_e, "Type").as_deref()),
        count: attr_u16(start_e, "Count").unwrap_or(1).max(1),
        direction: parse_hml_column_direction(attr_str(start_e, "Layout").as_deref()),
        same_width: attr_bool(start_e, "SameSize").unwrap_or(true),
        gap: HwpUnit::new(attr_i32(start_e, "SameGap").unwrap_or(2268)),
        ..ColDef::default()
    };

    if is_empty {
        return Ok(cd);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "COLUMNLINE" => {
                        cd.separator_line = parse_hml_rich_border_edge(&e);
                    }
                    "COLUMNTAB" | "COLSZ" | "COLUMN" => {
                        if let Some(w) = attr_i32(&e, "Width") {
                            cd.widths.push(HwpUnit::new(w));
                        }
                        if let Some(g) = attr_i32(&e, "Gap") {
                            cd.gaps.push(HwpUnit::new(g));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "COLDEF" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    let _ = out;
    Ok(cd)
}

// ── HEADER / FOOTER / FOOTNOTE / ENDNOTE ────────────────────────────────────

fn parse_header_footer(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    is_footer: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<RichHeaderFooter> {
    check_depth(depth, out.max_depth)?;
    let apply_to =
        parse_hml_apply_target(attr_str_any(start_e, &["ApplyPageType", "Type"]).as_deref());
    let mut hf = RichHeaderFooter {
        is_footer,
        apply_to,
        ..RichHeaderFooter::default()
    };
    let end_tag = if is_footer { "FOOTER" } else { "HEADER" };
    if is_empty {
        return Ok(hf);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARALIST" => {
                        let (paras, meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        hf.paragraphs.extend(paras);
                        if meta.text_width.raw() > 0 {
                            hf.text_width = meta.text_width;
                        }
                        if meta.text_height.raw() > 0 {
                            hf.text_height = meta.text_height;
                        }
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        hf.paragraphs.push(p);
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    hf.paragraphs.push(p);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == end_tag => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(hf)
}

fn parse_footnote(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    is_endnote: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<FootnoteObject> {
    check_depth(depth, out.max_depth)?;
    let number = attr_u16(start_e, "Number").unwrap_or(1).max(1);
    let mut fn_obj = FootnoteObject {
        number,
        is_endnote,
        paragraphs: Vec::new(),
    };
    let end_tag = if is_endnote { "ENDNOTE" } else { "FOOTNOTE" };
    if is_empty {
        return Ok(fn_obj);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARALIST" => {
                        let (paras, _meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        fn_obj.paragraphs.extend(paras);
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        fn_obj.paragraphs.push(p);
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    fn_obj.paragraphs.push(p);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == end_tag => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(fn_obj)
}

// ── SHAPEOBJECT & SHAPECOMPONENT & DRAWINGOBJECT ────────────────────────────

fn parse_shape_object(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<CommonObjAttr> {
    check_depth(depth, out.max_depth)?;
    let mut common = CommonObjAttr {
        instance_id: attr_u32_any(start_e, &["InstId", "InstID"]).unwrap_or(0),
        z_order: attr_i32(start_e, "ZOrder").unwrap_or(0),
        numbering_type: parse_hml_obj_numbering_type(attr_str(start_e, "NumberingType").as_deref()),
        text_wrap: parse_hml_text_wrap(attr_str(start_e, "TextWrap").as_deref()),
        text_flow: parse_hml_text_flow(attr_str(start_e, "TextFlow").as_deref()),
        dropcap_style: parse_hml_dropcap_style(attr_str(start_e, "DropCapStyle").as_deref()),
        ..CommonObjAttr::default()
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "SHAPECOMMENT" => {
                            let desc = read_element_text(
                                reader,
                                "SHAPECOMMENT",
                                depth + 1,
                                out.max_depth,
                            )?;
                            if !desc.is_empty() {
                                common.description = Some(desc);
                            }
                        }
                        "CAPTION" => {
                            common.caption =
                                Some(parse_caption(reader, &e, false, out, depth + 1)?);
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
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "SHAPECOMMENT" => {}
                        "CAPTION" => {
                            common.caption = Some(parse_caption(reader, &e, true, out, depth + 1)?);
                        }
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
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "SHAPEOBJECT" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    common.raw_attr = common.encode_hwp5_attr();
    Ok(common)
}

fn apply_size_attrs(e: &BytesStart<'_>, common: &mut CommonObjAttr) {
    if let Some(w) = attr_i32(e, "Width") {
        common.width = HwpUnit::new(w);
    }
    if let Some(h) = attr_i32(e, "Height") {
        common.height = HwpUnit::new(h);
    }
    if let Some(wr) = attr_str(e, "WidthRelTo") {
        common.width_rel_to = parse_hml_size_rel_to(Some(&wr));
    }
    if let Some(hr) = attr_str(e, "HeightRelTo") {
        common.height_rel_to = parse_hml_size_rel_to(Some(&hr));
    }
}

fn apply_position_attrs(e: &BytesStart<'_>, common: &mut CommonObjAttr) {
    if let Some(tac) = attr_bool(e, "TreatAsChar") {
        common.treat_as_char = tac;
    }
    if let Some(als) = attr_bool(e, "AffectLSpacing") {
        common.affect_line_spacing = als;
    }
    if let Some(v) = attr_str(e, "VertRelTo") {
        common.vert_rel_to = parse_hml_vert_rel_to(Some(&v));
    }
    if let Some(v) = attr_str(e, "VertAlign") {
        common.vert_align = parse_hml_vert_align_obj(Some(&v));
    }
    if let Some(v) = attr_i32(e, "VertOffset") {
        common.vert_offset = HwpUnit::new(v);
    }
    if let Some(v) = attr_str(e, "HorzRelTo") {
        common.horz_rel_to = parse_hml_horz_rel_to(Some(&v));
    }
    if let Some(v) = attr_str(e, "HorzAlign") {
        common.horz_align = parse_hml_horz_align(Some(&v));
    }
    if let Some(v) = attr_i32(e, "HorzOffset") {
        common.horz_offset = HwpUnit::new(v);
    }
    if let Some(fwt) = attr_bool(e, "FlowWithText") {
        common.flow_with_text = fwt;
    }
    if let Some(ao) = attr_bool(e, "AllowOverlap") {
        common.allow_overlap = ao;
    }
}

fn apply_outside_margin(e: &BytesStart<'_>, common: &mut CommonObjAttr) {
    common.out_margin = Margins {
        left: HwpUnit::new(attr_i32(e, "Left").unwrap_or(0)),
        right: HwpUnit::new(attr_i32(e, "Right").unwrap_or(0)),
        top: HwpUnit::new(attr_i32(e, "Top").unwrap_or(0)),
        bottom: HwpUnit::new(attr_i32(e, "Bottom").unwrap_or(0)),
    };
}

fn parse_caption(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<Caption> {
    check_depth(depth, out.max_depth)?;
    let mut cap = Caption {
        side: parse_hml_caption_side(attr_str(start_e, "Side").as_deref()),
        full_size: parse_hml_bool(attr_str(start_e, "FullSize").as_deref()),
        width: HwpUnit::new(attr_i32(start_e, "Width").unwrap_or(0)),
        gap: HwpUnit::new(attr_i32(start_e, "Gap").unwrap_or(0)),
        last_width: HwpUnit::new(attr_i32(start_e, "LastWidth").unwrap_or(0)),
        paragraphs: Vec::new(),
    };
    if is_empty {
        return Ok(cap);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARALIST" => {
                        let (paras, _meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        cap.paragraphs.extend(paras);
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        cap.paragraphs.push(p);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    cap.paragraphs.push(p);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CAPTION" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(cap)
}

fn parse_shape_component(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    comp: &mut ShapeComponentAttr,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    check_depth(depth, out.max_depth)?;
    if let Some(x) = attr_i32(start_e, "XPos") {
        comp.offset_x = HwpUnit::new(x);
    }
    if let Some(y) = attr_i32(start_e, "YPos") {
        comp.offset_y = HwpUnit::new(y);
    }
    if let Some(gl) = attr_u16(start_e, "GroupLevel") {
        comp.group_level = gl;
    }
    if let Some(ow) = attr_i32(start_e, "OriWidth") {
        comp.original_width = HwpUnit::new(ow);
    }
    if let Some(oh) = attr_i32(start_e, "OriHeight") {
        comp.original_height = HwpUnit::new(oh);
    }
    if let Some(cw) = attr_i32(start_e, "CurWidth") {
        comp.current_width = cw;
    }
    if let Some(ch) = attr_i32(start_e, "CurHeight") {
        comp.current_height = ch;
    }
    if let Some(hf) = attr_bool(start_e, "HorzFlip") {
        comp.horz_flip = hf;
    }
    if let Some(vf) = attr_bool(start_e, "VertFlip") {
        comp.vert_flip = vf;
    }

    if is_empty {
        return Ok(());
    }

    let mut trans = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut sca = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut rot = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let mut has_matrix = false;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "ROTATIONINFO" => {
                        if let Some(a) = attr_i16(&e, "Angle") {
                            comp.rotation_angle = a;
                        }
                        let cx = attr_i32(&e, "CenterX").unwrap_or(0);
                        let cy = attr_i32(&e, "CenterY").unwrap_or(0);
                        comp.rotation_center = (cx, cy);
                        if let Some(ri) = attr_bool(&e, "RotateImage") {
                            comp.rotate_image = ri;
                        }
                    }
                    "TRANSMATRIX" => {
                        trans = parse_matrix_attrs(&e);
                        has_matrix = true;
                    }
                    "SCAMATRIX" => {
                        sca = parse_matrix_attrs(&e);
                        has_matrix = true;
                    }
                    "ROTMATRIX" => {
                        rot = parse_matrix_attrs(&e);
                        has_matrix = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "SHAPECOMPONENT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    if has_matrix {
        let m = mul_affine_2x3(mul_affine_2x3(trans, sca), rot);
        // Store as [a, b, c, d, tx, ty] = [m00, m10, m01, m11, m02, m12]
        comp.render_matrix = [m[0], m[3], m[1], m[4], m[2], m[5]];
    }
    let _ = out;
    Ok(())
}

fn parse_matrix_attrs(e: &BytesStart<'_>) -> [f64; 6] {
    [
        attr_f64(e, "E1").unwrap_or(1.0),
        attr_f64(e, "E2").unwrap_or(0.0),
        attr_f64(e, "E3").unwrap_or(0.0),
        attr_f64(e, "E4").unwrap_or(0.0),
        attr_f64(e, "E5").unwrap_or(1.0),
        attr_f64(e, "E6").unwrap_or(0.0),
    ]
}

fn mul_affine_2x3(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[3],
        a[0] * b[1] + a[1] * b[4],
        a[0] * b[2] + a[1] * b[5] + a[2],
        a[3] * b[0] + a[4] * b[3],
        a[3] * b[1] + a[4] * b[4],
        a[3] * b[2] + a[4] * b[5] + a[5],
    ]
}

fn parse_line_shape_attrs(e: &BytesStart<'_>) -> ShapeBorderLine {
    let color = parse_hml_color(attr_str(e, "Color").as_deref()).unwrap_or(ColorRef::BLACK);
    let width = parse_hml_border_width(attr_str(e, "Width").as_deref());
    let style = parse_hml_border_style(attr_str_any(e, &["Style", "Type"]).as_deref());
    let cap = parse_hml_line_cap(attr_str(e, "EndCap").as_deref());
    let outline_align = parse_hml_outline_align(attr_str(e, "OutlineStyle").as_deref());
    let head_arrow = ArrowSpec {
        style: parse_hml_arrow_style(attr_str(e, "HeadStyle").as_deref()),
        size: parse_hml_arrow_size(attr_str(e, "HeadSz").as_deref()),
        filled: attr_bool(e, "HeadFill").unwrap_or(false),
    };
    let tail_arrow = ArrowSpec {
        style: parse_hml_arrow_style(attr_str(e, "TailStyle").as_deref()),
        size: parse_hml_arrow_size(attr_str(e, "TailSz").as_deref()),
        filled: attr_bool(e, "TailFill").unwrap_or(false),
    };
    let alpha = attr_u8(e, "Alpha").unwrap_or(0);
    ShapeBorderLine {
        color,
        width,
        style,
        cap,
        outline_align,
        head_arrow,
        tail_arrow,
        alpha,
    }
}

fn parse_shape_shadow_attrs(e: &BytesStart<'_>) -> ShapeShadow {
    ShapeShadow {
        shadow_type: parse_hml_shape_shadow_type(attr_str(e, "Type").as_deref()),
        color: parse_hml_color(attr_str(e, "Color").as_deref()).unwrap_or(ColorRef::BLACK),
        offset_x: attr_i32(e, "OffsetX").unwrap_or(0),
        offset_y: attr_i32(e, "OffsetY").unwrap_or(0),
        alpha: attr_u8(e, "Alpha").unwrap_or(0),
    }
}

fn parse_draw_text(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<ShapeTextBox> {
    check_depth(depth, out.max_depth)?;
    let mut tb = ShapeTextBox {
        editable: parse_hml_bool(attr_str(start_e, "Editable").as_deref()),
        last_width: HwpUnit::new(attr_i32(start_e, "LastWidth").unwrap_or(0)),
        ..ShapeTextBox::default()
    };
    if is_empty {
        return Ok(tb);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "TEXTMARGIN" => {
                        tb.margins = Margins {
                            left: HwpUnit::new(attr_i32(&e, "Left").unwrap_or(0)),
                            right: HwpUnit::new(attr_i32(&e, "Right").unwrap_or(0)),
                            top: HwpUnit::new(attr_i32(&e, "Top").unwrap_or(0)),
                            bottom: HwpUnit::new(attr_i32(&e, "Bottom").unwrap_or(0)),
                        };
                    }
                    "PARALIST" => {
                        let (paras, meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        tb.vertical_align = meta.vertical_align;
                        tb.paragraphs.extend(paras);
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        tb.paragraphs.push(p);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "TEXTMARGIN" => {
                        tb.margins = Margins {
                            left: HwpUnit::new(attr_i32(&e, "Left").unwrap_or(0)),
                            right: HwpUnit::new(attr_i32(&e, "Right").unwrap_or(0)),
                            top: HwpUnit::new(attr_i32(&e, "Top").unwrap_or(0)),
                            bottom: HwpUnit::new(attr_i32(&e, "Bottom").unwrap_or(0)),
                        };
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                        tb.paragraphs.push(p);
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "DRAWTEXT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(tb)
}

fn parse_drawing_object(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    comp: &mut ShapeComponentAttr,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<()> {
    if is_empty {
        return Ok(());
    }
    check_depth(depth, out.max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "SHAPECOMPONENT" => {
                        parse_shape_component(reader, &e, false, comp, out, depth + 1)?;
                    }
                    "LINESHAPE" => comp.border_line = parse_line_shape_attrs(&e),
                    "FILLBRUSH" => {
                        comp.fill = parse_fill_brush(reader, false, depth + 1, out.max_depth)?;
                    }
                    "SHADOW" => comp.shadow = parse_shape_shadow_attrs(&e),
                    "DRAWTEXT" => {
                        comp.text_box = Some(parse_draw_text(reader, &e, false, out, depth + 1)?);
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
                    "SHAPECOMPONENT" => {
                        parse_shape_component(reader, &e, true, comp, out, depth + 1)?;
                    }
                    "LINESHAPE" => comp.border_line = parse_line_shape_attrs(&e),
                    "FILLBRUSH" => {}
                    "SHADOW" => comp.shadow = parse_shape_shadow_attrs(&e),
                    "DRAWTEXT" => {
                        comp.text_box = Some(parse_draw_text(reader, &e, true, out, depth + 1)?);
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "DRAWINGOBJECT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

// ── TABLE ───────────────────────────────────────────────────────────────────

fn parse_table(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    default_width: HwpUnit,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(Table, RichTable)> {
    check_depth(depth, out.max_depth)?;
    let table_id = out.alloc_table_id();
    let row_count = attr_u16(start_e, "RowCount").unwrap_or(1).max(1);
    let col_count = attr_u16(start_e, "ColCount").unwrap_or(1).max(1);
    let border_fill_id = attr_u16(start_e, "BorderFill").unwrap_or(1);
    let cell_spacing = HwpUnit::new(attr_i32(start_e, "CellSpacing").unwrap_or(0));
    let repeat_header = attr_bool(start_e, "RepeatHeader").unwrap_or(true);
    let page_break = match attr_str(start_e, "PageBreak")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "NONE" => TablePageBreak::None,
        "TABLE" => TablePageBreak::Table,
        _ => TablePageBreak::Cell,
    };

    let mut common = CommonObjAttr {
        treat_as_char: true,
        width: default_width,
        height: HwpUnit::from_mm(20.0),
        text_wrap: TextWrapMode::TopAndBottom,
        ..CommonObjAttr::default()
    };
    let mut inner_margin: Option<Margins> = None;
    let mut zones: Vec<TableZone> = Vec::new();
    let mut rich_rows: Vec<Vec<RichTableCell>> = Vec::new();

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "SHAPEOBJECT" => {
                            let parsed = parse_shape_object(reader, &e, false, out, depth + 1)?;
                            common = parsed;
                            if common.width.raw() == 0 {
                                common.width = default_width;
                            }
                        }
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "INSIDEMARGIN" => {
                            inner_margin = Some(Margins {
                                left: HwpUnit::new(attr_i32(&e, "Left").unwrap_or(510)),
                                right: HwpUnit::new(attr_i32(&e, "Right").unwrap_or(510)),
                                top: HwpUnit::new(attr_i32(&e, "Top").unwrap_or(283)),
                                bottom: HwpUnit::new(attr_i32(&e, "Bottom").unwrap_or(283)),
                            });
                        }
                        "CELLZONELIST" => {
                            parse_cell_zone_list(reader, &mut zones, depth + 1, out.max_depth)?;
                        }
                        "ROW" => {
                            let row_cells = parse_table_row(
                                reader,
                                false,
                                border_fill_id,
                                inner_margin,
                                out,
                                depth + 1,
                            )?;
                            rich_rows.push(row_cells);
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
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, true, out, depth + 1)?;
                        }
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "INSIDEMARGIN" => {
                            inner_margin = Some(Margins {
                                left: HwpUnit::new(attr_i32(&e, "Left").unwrap_or(510)),
                                right: HwpUnit::new(attr_i32(&e, "Right").unwrap_or(510)),
                                top: HwpUnit::new(attr_i32(&e, "Top").unwrap_or(283)),
                                bottom: HwpUnit::new(attr_i32(&e, "Bottom").unwrap_or(283)),
                            });
                        }
                        "CELLZONELIST" => {}
                        "ROW" => rich_rows.push(Vec::new()),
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
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "TABLE" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    let row_sizes: Vec<u16> = rich_rows.iter().map(|r| r.len() as u16).collect();
    let break_mode = CellBreakMode::from_legacy(page_break);
    let mut rich_tbl = RichTable {
        id: table_id,
        common: common.clone(),
        row_count,
        col_count,
        cell_spacing,
        inner_margin: inner_margin.unwrap_or_default(),
        outer_margin: common.out_margin,
        row_sizes,
        border_fill_id,
        zones,
        break_mode,
        repeat_header,
        caption: common.caption.clone(),
        rows: rich_rows,
        raw_table_attr: 0,
        raw_table_extra: Vec::new(),
    };
    rich_tbl.raw_table_attr = rich_tbl.encode_hwp5_table_attr();

    let legacy_tbl = Table {
        id: table_id,
        row_count,
        col_count,
        width: common.width,
        height: common.height,
        cell_spacing,
        page_break,
        repeat_header,
        treat_as_char: common.treat_as_char,
        wrap_mode: common.text_wrap,
        outer_margin: common.out_margin,
        border_fill_id,
        rows: rich_tbl
            .rows
            .iter()
            .map(|r| TableRow {
                cells: r.iter().map(|c| c.cell.clone()).collect(),
            })
            .collect(),
    };

    Ok((legacy_tbl, rich_tbl))
}

fn parse_cell_zone_list(
    reader: &mut Reader<&[u8]>,
    zones: &mut Vec<TableZone>,
    depth: usize,
    max_depth: usize,
) -> Result<()> {
    check_depth(depth, max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "CELLZONE" {
                    zones.push(TableZone {
                        start_col: attr_u16(&e, "StartColAddr").unwrap_or(0),
                        start_row: attr_u16(&e, "StartRowAddr").unwrap_or(0),
                        end_col: attr_u16(&e, "EndColAddr").unwrap_or(0),
                        end_row: attr_u16(&e, "EndRowAddr").unwrap_or(0),
                        border_fill_id: attr_u16(&e, "BorderFill").unwrap_or(1),
                    });
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CELLZONELIST" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

fn parse_table_row(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    inherited_bf: u16,
    inherited_margin: Option<Margins>,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<Vec<RichTableCell>> {
    let mut cells = Vec::new();
    if is_empty {
        return Ok(cells);
    }
    check_depth(depth, out.max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "CELL" {
                    cells.push(parse_table_cell(
                        reader,
                        &e,
                        false,
                        inherited_bf,
                        inherited_margin,
                        out,
                        depth + 1,
                    )?);
                } else {
                    let unk = capture_unknown_element(reader, &e, false, depth + 1, out.max_depth)?;
                    out.preservation.unknown_xml_elements.push(unk);
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                if tag == "CELL" {
                    cells.push(parse_table_cell(
                        reader,
                        &e,
                        true,
                        inherited_bf,
                        inherited_margin,
                        out,
                        depth + 1,
                    )?);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "ROW" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(cells)
}

fn parse_table_cell(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    inherited_bf: u16,
    inherited_margin: Option<Margins>,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<RichTableCell> {
    check_depth(depth, out.max_depth)?;
    let col = attr_u16(start_e, "ColAddr").unwrap_or(0);
    let row = attr_u16(start_e, "RowAddr").unwrap_or(0);
    let col_span = attr_u16(start_e, "ColSpan").unwrap_or(1).max(1);
    let row_span = attr_u16(start_e, "RowSpan").unwrap_or(1).max(1);
    let width = HwpUnit::new(attr_i32(start_e, "Width").unwrap_or(10000));
    let height = HwpUnit::new(attr_i32(start_e, "Height").unwrap_or(2268));
    let border_fill_id = attr_u16(start_e, "BorderFill").unwrap_or(inherited_bf);
    let is_header = attr_bool(start_e, "Header").unwrap_or(row == 0);
    let margin = inherited_margin.unwrap_or(Margins {
        left: HwpUnit::from_mm(1.8),
        right: HwpUnit::from_mm(1.8),
        top: HwpUnit::from_mm(1.0),
        bottom: HwpUnit::from_mm(1.0),
    });

    let cell = TableCell {
        col,
        row,
        col_span,
        row_span,
        width,
        height,
        border_fill_id,
        margin,
        vertical_align: VerticalAlign::Center,
        is_header,
        formula: attr_str(start_e, "Formula"),
        paragraphs: Vec::new(),
    };
    let mut rich = RichTableCell::from(cell);
    rich.rotation_deg = attr_i16(start_e, "Rotation")
        .or_else(|| attr_i16(start_e, "Rotate"))
        .unwrap_or(0);
    rich.apply_inner_margin = attr_bool(start_e, "HasMargin").unwrap_or(true);
    rich.protect = parse_hml_bool(attr_str(start_e, "Protect").as_deref());
    rich.editable = attr_bool(start_e, "Editable").unwrap_or(true);
    rich.dirty = parse_hml_bool(attr_str(start_e, "Dirty").as_deref());
    rich.field_name = attr_str(start_e, "Name").filter(|s| !s.is_empty());

    if is_empty {
        return Ok(rich);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "CELLMARGIN" => {
                        rich.cell.margin = Margins {
                            left: HwpUnit::new(
                                attr_i32(&e, "Left").unwrap_or(rich.cell.margin.left.raw()),
                            ),
                            right: HwpUnit::new(
                                attr_i32(&e, "Right").unwrap_or(rich.cell.margin.right.raw()),
                            ),
                            top: HwpUnit::new(
                                attr_i32(&e, "Top").unwrap_or(rich.cell.margin.top.raw()),
                            ),
                            bottom: HwpUnit::new(
                                attr_i32(&e, "Bottom").unwrap_or(rich.cell.margin.bottom.raw()),
                            ),
                        };
                    }
                    "PARALIST" => {
                        let (paras, meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        rich.cell.vertical_align = meta.vertical_align;
                        rich.line_wrap = meta.line_wrap;
                        rich.text_direction = meta.text_direction;
                        rich.cell.paragraphs.extend(paras);
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        rich.cell.paragraphs.push(p);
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
                    "CELLMARGIN" => {
                        rich.cell.margin = Margins {
                            left: HwpUnit::new(
                                attr_i32(&e, "Left").unwrap_or(rich.cell.margin.left.raw()),
                            ),
                            right: HwpUnit::new(
                                attr_i32(&e, "Right").unwrap_or(rich.cell.margin.right.raw()),
                            ),
                            top: HwpUnit::new(
                                attr_i32(&e, "Top").unwrap_or(rich.cell.margin.top.raw()),
                            ),
                            bottom: HwpUnit::new(
                                attr_i32(&e, "Bottom").unwrap_or(rich.cell.margin.bottom.raw()),
                            ),
                        };
                    }
                    "PARALIST" => {
                        let (_paras, meta) = parse_paralist(reader, &e, true, out, depth + 1)?;
                        rich.cell.vertical_align = meta.vertical_align;
                        rich.line_wrap = meta.line_wrap;
                        rich.text_direction = meta.text_direction;
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                        rich.cell.paragraphs.push(p);
                    }
                    _ => {
                        let unk =
                            capture_unknown_element(reader, &e, true, depth + 1, out.max_depth)?;
                        out.preservation.unknown_xml_elements.push(unk);
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "CELL" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(rich)
}

// ── PICTURE ─────────────────────────────────────────────────────────────────

fn parse_picture(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(PictureObject, RichShapeObject)> {
    check_depth(depth, out.max_depth)?;
    let mut common = CommonObjAttr::default();
    let mut component = ShapeComponentAttr {
        ctrl_id: *b"$pic",
        ..ShapeComponentAttr::default()
    };
    let mut rpic = RichPictureObject {
        reverse: parse_hml_bool(attr_str(start_e, "Reverse").as_deref()),
        ..RichPictureObject::default()
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, false, out, depth + 1)?;
                        }
                        "SHAPECOMPONENT" => {
                            parse_shape_component(
                                reader,
                                &e,
                                false,
                                &mut component,
                                out,
                                depth + 1,
                            )?;
                        }
                        "LINESHAPE" => {
                            let bl = parse_line_shape_attrs(&e);
                            rpic.border_edge.style = bl.style;
                            rpic.border_edge.width = bl.width;
                            rpic.border_edge.color = bl.color;
                            rpic.border_opacity = bl.alpha;
                            component.border_line = bl;
                        }
                        "IMAGERECT" => apply_image_rect(&e, &mut rpic),
                        "IMAGECLIP" => apply_image_clip(&e, &mut rpic),
                        "INSIDEMARGIN" => apply_pic_inner_margin(&e, &mut rpic),
                        "IMAGEDIM" => {
                            rpic.img_dim = (
                                attr_u32_any(&e, &["DimWidth", "Width"]).unwrap_or(0),
                                attr_u32_any(&e, &["DimHeight", "Height"]).unwrap_or(0),
                            );
                        }
                        "IMAGE" => apply_picture_image_attrs(&e, &mut rpic),
                        "EFFECTS" => {
                            rpic.effects =
                                parse_picture_effects(reader, false, depth + 1, out.max_depth)?;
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
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, true, out, depth + 1)?;
                        }
                        "SHAPECOMPONENT" => {
                            parse_shape_component(
                                reader,
                                &e,
                                true,
                                &mut component,
                                out,
                                depth + 1,
                            )?;
                        }
                        "LINESHAPE" => {
                            let bl = parse_line_shape_attrs(&e);
                            rpic.border_edge.style = bl.style;
                            rpic.border_edge.width = bl.width;
                            rpic.border_edge.color = bl.color;
                            rpic.border_opacity = bl.alpha;
                            component.border_line = bl;
                        }
                        "IMAGERECT" => apply_image_rect(&e, &mut rpic),
                        "IMAGECLIP" => apply_image_clip(&e, &mut rpic),
                        "INSIDEMARGIN" => apply_pic_inner_margin(&e, &mut rpic),
                        "IMAGEDIM" => {
                            rpic.img_dim = (
                                attr_u32_any(&e, &["DimWidth", "Width"]).unwrap_or(0),
                                attr_u32_any(&e, &["DimHeight", "Height"]).unwrap_or(0),
                            );
                        }
                        "IMAGE" => apply_picture_image_attrs(&e, &mut rpic),
                        "EFFECTS" => {}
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
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "PICTURE" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    common.flip_h = component.is_effectively_flipped_h();
    common.flip_v = component.is_effectively_flipped_v();
    common.rotation_deg = f64::from(component.rotation_angle);
    if let Some(desc) = &common.description {
        rpic.alt_text = desc.clone();
    }

    let (eff_w, eff_h) = component.effective_size();
    let width = if common.width.raw() > 0 {
        common.width
    } else {
        eff_w
    };
    let height = if common.height.raw() > 0 {
        common.height
    } else {
        eff_h
    };
    let legacy = PictureObject {
        bin_item_id: rpic.bin_data_id,
        width,
        height,
        treat_as_char: common.treat_as_char,
        wrap_mode: common.text_wrap,
        alt_text: rpic.alt_text.clone(),
    };
    let rich = RichShapeObject {
        common,
        component,
        geometry: DrawingGeometry::Picture(rpic),
    };
    Ok((legacy, rich))
}

fn apply_image_rect(e: &BytesStart<'_>, rpic: &mut RichPictureObject) {
    rpic.corners = [
        (
            attr_i32(e, "X0").unwrap_or(0),
            attr_i32(e, "Y0").unwrap_or(0),
        ),
        (
            attr_i32(e, "X1").unwrap_or(0),
            attr_i32(e, "Y1").unwrap_or(0),
        ),
        (
            attr_i32(e, "X2").unwrap_or(0),
            attr_i32(e, "Y2").unwrap_or(0),
        ),
        (
            attr_i32(e, "X3").unwrap_or(0),
            attr_i32(e, "Y3").unwrap_or(0),
        ),
    ];
}

fn apply_image_clip(e: &BytesStart<'_>, rpic: &mut RichPictureObject) {
    rpic.crop = CropInfo {
        left: attr_i32(e, "Left").unwrap_or(0),
        top: attr_i32(e, "Top").unwrap_or(0),
        right: attr_i32(e, "Right").unwrap_or(0),
        bottom: attr_i32(e, "Bottom").unwrap_or(0),
    };
}

fn apply_pic_inner_margin(e: &BytesStart<'_>, rpic: &mut RichPictureObject) {
    rpic.inner_margin = Margins {
        left: HwpUnit::new(attr_i32(e, "Left").unwrap_or(0)),
        right: HwpUnit::new(attr_i32(e, "Right").unwrap_or(0)),
        top: HwpUnit::new(attr_i32(e, "Top").unwrap_or(0)),
        bottom: HwpUnit::new(attr_i32(e, "Bottom").unwrap_or(0)),
    };
}

fn apply_picture_image_attrs(e: &BytesStart<'_>, rpic: &mut RichPictureObject) {
    rpic.bin_data_id = attr_u16_any(e, &["BinItem", "BinaryItemIDRef", "BinData"]).unwrap_or(0);
    rpic.brightness = attr_i8(e, "Bright").unwrap_or(0);
    rpic.contrast = attr_i8(e, "Contrast").unwrap_or(0);
    rpic.effect = parse_hml_image_effect(attr_str(e, "Effect").as_deref());
    rpic.transparency = attr_u8(e, "Alpha").unwrap_or(0);
    if let Some(p) = attr_str(e, "Path") {
        rpic.external_path = Some(p);
    }
}

fn parse_picture_effects(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    depth: usize,
    max_depth: usize,
) -> Result<PictureEffects> {
    let mut effects = PictureEffects::default();
    if is_empty {
        return Ok(effects);
    }
    check_depth(depth, max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "SHADOW" => {
                        effects.shadow = Some(PictureEffectShadow {
                            style: attr_u32(&e, "Style").unwrap_or(0),
                            alpha: attr_f32(&e, "Alpha").unwrap_or(0.0),
                            radius: attr_f32(&e, "Radius").unwrap_or(0.0),
                            direction: attr_f32(&e, "Direction").unwrap_or(0.0),
                            distance: attr_f32(&e, "Distance").unwrap_or(0.0),
                            color: parse_hml_color(attr_str(&e, "Color").as_deref())
                                .unwrap_or(ColorRef::BLACK),
                        });
                    }
                    "GLOW" => {
                        effects.glow = Some(PictureEffectGlow {
                            alpha: attr_f32(&e, "Alpha").unwrap_or(0.0),
                            radius: attr_f32(&e, "Radius").unwrap_or(0.0),
                            color: parse_hml_color(attr_str(&e, "Color").as_deref())
                                .unwrap_or(ColorRef::BLACK),
                        });
                    }
                    "SOFTEDGE" => {
                        effects.soft_edge = Some(PictureEffectSoftEdge {
                            radius: attr_f32(&e, "Radius").unwrap_or(0.0),
                        });
                    }
                    "REFLECTION" => {
                        effects.reflection = Some(PictureEffectReflection {
                            radius: attr_f32(&e, "Radius").unwrap_or(0.0),
                            direction: attr_f32(&e, "Direction").unwrap_or(0.0),
                            distance: attr_f32(&e, "Distance").unwrap_or(0.0),
                            start_alpha: attr_f32(&e, "StartAlpha").unwrap_or(0.0),
                            end_alpha: attr_f32(&e, "EndAlpha").unwrap_or(0.0),
                        });
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "EFFECTS" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(effects)
}

// ── EQUATION ────────────────────────────────────────────────────────────────

fn parse_equation(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(EquationObject, RichShapeObject)> {
    check_depth(depth, out.max_depth)?;
    let mut common = CommonObjAttr {
        treat_as_char: true,
        ..CommonObjAttr::default()
    };
    let mut req = RichEquationObject {
        base_size: attr_i32(start_e, "BaseUnit")
            .map(HwpUnit::new)
            .unwrap_or_else(|| HwpUnit::from_pt(11.0)),
        color: parse_hml_color(attr_str(start_e, "TextColor").as_deref())
            .unwrap_or(ColorRef::BLACK),
        baseline: attr_i16(start_e, "BaseLine").unwrap_or(85),
        version: attr_str(start_e, "Version").unwrap_or_else(|| "Equation Version 60".to_string()),
        font_name: attr_str(start_e, "Font").unwrap_or_else(|| "HYhwpEQ".to_string()),
        line_mode: parse_hml_eq_line_mode(attr_str(start_e, "LineMode").as_deref()),
        properties: attr_u32(start_e, "Property").unwrap_or(0),
        script: String::new(),
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, false, out, depth + 1)?;
                        }
                        "SCRIPT" => {
                            req.script =
                                read_element_text(reader, "SCRIPT", depth + 1, out.max_depth)?;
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
                    if tag == "SHAPEOBJECT" {
                        common = parse_shape_object(reader, &e, true, out, depth + 1)?;
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "EQUATION" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    let legacy = EquationObject {
        script: req.script.clone(),
        base_size: req.base_size,
        color: req.color,
        width: common.width,
        height: common.height,
        treat_as_char: common.treat_as_char,
    };
    let rich = RichShapeObject {
        common,
        component: ShapeComponentAttr {
            ctrl_id: *b"eqed",
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Equation(req),
    };
    Ok((legacy, rich))
}

// ── ALL DRAWING SHAPES (LINE, RECTANGLE, ELLIPSE, ARC, POLYGON, CURVE, CONNECTLINE, CONTAINER, TEXTART, OLE) ──

struct ParsedShape {
    rich: RichShapeObject,
    legacy_control: Option<InlineControl>,
}

fn parse_shape_element(
    reader: &mut Reader<&[u8]>,
    tag: &str,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<ParsedShape> {
    check_depth(depth, out.max_depth)?;

    let ctrl_id: [u8; 4] = match tag {
        "LINE" => *b"$lin",
        "RECTANGLE" => *b"$rec",
        "ELLIPSE" => *b"$ell",
        "ARC" => *b"$arc",
        "POLYGON" => *b"$pol",
        "CURVE" => *b"$cur",
        "CONNECTLINE" => *b"$col",
        "CONTAINER" => *b"$con",
        "TEXTART" => *b"$tat",
        "OLE" => *b"$ole",
        _ => *b"$unk",
    };

    let mut common = CommonObjAttr {
        width: HwpUnit::new(attr_i32(start_e, "Width").unwrap_or(11338)),
        height: HwpUnit::new(attr_i32(start_e, "Height").unwrap_or(5668)),
        ..CommonObjAttr::default()
    };
    let border_fill_id_attr = attr_u16(start_e, "BorderFill").unwrap_or(1);
    let mut component = ShapeComponentAttr {
        ctrl_id,
        ..ShapeComponentAttr::default()
    };

    let mut geometry = match tag {
        "LINE" => DrawingGeometry::Line(LineShape {
            start: (
                attr_i32(start_e, "StartX").unwrap_or(0),
                attr_i32(start_e, "StartY").unwrap_or(0),
            ),
            end: (
                attr_i32(start_e, "EndX").unwrap_or(0),
                attr_i32(start_e, "EndY").unwrap_or(0),
            ),
            started_right_or_bottom: parse_hml_bool(attr_str(start_e, "IsReverseHS").as_deref()),
            ..LineShape::default()
        }),
        "RECTANGLE" => DrawingGeometry::Rect(RectShape {
            corner_radius_ratio: attr_u8(start_e, "Ratio").unwrap_or(0),
            corners: [
                (
                    attr_i32(start_e, "X0").unwrap_or(0),
                    attr_i32(start_e, "Y0").unwrap_or(0),
                ),
                (
                    attr_i32(start_e, "X1").unwrap_or(0),
                    attr_i32(start_e, "Y1").unwrap_or(0),
                ),
                (
                    attr_i32(start_e, "X2").unwrap_or(0),
                    attr_i32(start_e, "Y2").unwrap_or(0),
                ),
                (
                    attr_i32(start_e, "X3").unwrap_or(0),
                    attr_i32(start_e, "Y3").unwrap_or(0),
                ),
            ],
        }),
        "ELLIPSE" => DrawingGeometry::Ellipse(EllipseShape {
            interval_dirty: parse_hml_bool(attr_str(start_e, "IntervalDirty").as_deref()),
            has_arc: parse_hml_bool(attr_str(start_e, "HasArcProperty").as_deref()),
            arc_type: parse_hml_arc_type(attr_str(start_e, "ArcType").as_deref()),
            center: (
                attr_i32(start_e, "CenterX").unwrap_or(0),
                attr_i32(start_e, "CenterY").unwrap_or(0),
            ),
            axis1: (
                attr_i32(start_e, "Axis1X").unwrap_or(0),
                attr_i32(start_e, "Axis1Y").unwrap_or(0),
            ),
            axis2: (
                attr_i32(start_e, "Axis2X").unwrap_or(0),
                attr_i32(start_e, "Axis2Y").unwrap_or(0),
            ),
            start1: (
                attr_i32(start_e, "Start1X").unwrap_or(0),
                attr_i32(start_e, "Start1Y").unwrap_or(0),
            ),
            end1: (
                attr_i32(start_e, "End1X").unwrap_or(0),
                attr_i32(start_e, "End1Y").unwrap_or(0),
            ),
            start2: (
                attr_i32(start_e, "Start2X").unwrap_or(0),
                attr_i32(start_e, "Start2Y").unwrap_or(0),
            ),
            end2: (
                attr_i32(start_e, "End2X").unwrap_or(0),
                attr_i32(start_e, "End2Y").unwrap_or(0),
            ),
        }),
        "ARC" => DrawingGeometry::Arc(ArcShape {
            arc_type: parse_hml_arc_type(attr_str(start_e, "Type").as_deref()),
            center: (
                attr_i32(start_e, "CenterX").unwrap_or(0),
                attr_i32(start_e, "CenterY").unwrap_or(0),
            ),
            axis1: (
                attr_i32(start_e, "Axis1X").unwrap_or(0),
                attr_i32(start_e, "Axis1Y").unwrap_or(0),
            ),
            axis2: (
                attr_i32(start_e, "Axis2X").unwrap_or(0),
                attr_i32(start_e, "Axis2Y").unwrap_or(0),
            ),
            start: (
                attr_i32_any(start_e, &["StartX", "Start1X"]).unwrap_or(0),
                attr_i32_any(start_e, &["StartY", "Start1Y"]).unwrap_or(0),
            ),
            end: (
                attr_i32_any(start_e, &["EndX", "End1X"]).unwrap_or(0),
                attr_i32_any(start_e, &["EndY", "End1Y"]).unwrap_or(0),
            ),
        }),
        "POLYGON" => DrawingGeometry::Polygon(PolygonShape::default()),
        "CURVE" => DrawingGeometry::Curve(CurveShape::default()),
        "CONNECTLINE" => {
            let start_subject = attr_u32(start_e, "StartSubjectID").map(|id| ConnectSubject {
                subject_id_ref: id,
                subject_idx: attr_u16(start_e, "StartSubjectIndex").unwrap_or(0),
            });
            let end_subject = attr_u32(start_e, "EndSubjectID").map(|id| ConnectSubject {
                subject_id_ref: id,
                subject_idx: attr_u16(start_e, "EndSubjectIndex").unwrap_or(0),
            });
            DrawingGeometry::ConnectLine(ConnectLineShape {
                link_type: parse_hml_connect_line_type(attr_str(start_e, "Type").as_deref()),
                start: (
                    attr_i32(start_e, "StartX").unwrap_or(0),
                    attr_i32(start_e, "StartY").unwrap_or(0),
                ),
                end: (
                    attr_i32(start_e, "EndX").unwrap_or(0),
                    attr_i32(start_e, "EndY").unwrap_or(0),
                ),
                start_subject,
                end_subject,
                control_points: Vec::new(),
            })
        }
        "CONTAINER" => DrawingGeometry::Container(ContainerShape::default()),
        "TEXTART" => DrawingGeometry::TextArt(TextArtShape {
            text: attr_str(start_e, "Text").unwrap_or_default(),
            ..TextArtShape::default()
        }),
        "OLE" => DrawingGeometry::Ole(OleObject {
            extent_x: attr_i32(start_e, "ExtentX").unwrap_or(0),
            extent_y: attr_i32(start_e, "ExtentY").unwrap_or(0),
            flags: attr_u16(start_e, "Flags").unwrap_or(0),
            drawing_aspect: parse_hml_drawing_aspect(
                attr_str_any(start_e, &["DrawAspect", "Aspect"]).as_deref(),
            ),
            bin_data_id: attr_u16_any(start_e, &["BinItem", "BinData", "BinaryItemIDRef"])
                .unwrap_or(0),
            border_line: crate::model::RichBorderEdge {
                style: parse_hml_border_style(attr_str(start_e, "BorderStyle").as_deref()),
                width: parse_hml_border_width(attr_str(start_e, "BorderWidth").as_deref()),
                color: parse_hml_color(attr_str(start_e, "BorderColor").as_deref())
                    .unwrap_or(ColorRef::BLACK),
            },
            preview: None,
            root_clsid: None,
            raw_tag_data: None,
        }),
        _ => DrawingGeometry::Unknown(Vec::new()),
    };

    let mut has_draw_text = false;
    let mut in_outline_data = false;

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let child = tag_upper(e.name().as_ref());
                    match child.as_str() {
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, false, out, depth + 1)?;
                        }
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "SHAPECOMPONENT" => {
                            parse_shape_component(
                                reader,
                                &e,
                                false,
                                &mut component,
                                out,
                                depth + 1,
                            )?;
                        }
                        "DRAWINGOBJECT" => {
                            parse_drawing_object(reader, false, &mut component, out, depth + 1)?;
                            if component.text_box.is_some() {
                                has_draw_text = true;
                            }
                        }
                        "LINESHAPE" => component.border_line = parse_line_shape_attrs(&e),
                        "FILLBRUSH" => {
                            component.fill =
                                parse_fill_brush(reader, false, depth + 1, out.max_depth)?;
                        }
                        "SHADOW" => component.shadow = parse_shape_shadow_attrs(&e),
                        "DRAWTEXT" => {
                            has_draw_text = true;
                            component.text_box =
                                Some(parse_draw_text(reader, &e, false, out, depth + 1)?);
                        }
                        "POINT" => apply_shape_point(&e, &mut geometry, in_outline_data),
                        "SEGMENT" => apply_curve_segment(&e, &mut geometry),
                        "CONTROLPOINT" => apply_connect_control_point(&e, &mut geometry),
                        "TEXTARTSHAPE" => apply_textart_shape_attrs(&e, &mut geometry),
                        "OUTLINEDATA" => in_outline_data = true,
                        // Recursive children inside CONTAINER
                        "LINE" | "RECTANGLE" | "ELLIPSE" | "ARC" | "POLYGON" | "CURVE"
                        | "CONNECTLINE" | "CONTAINER" | "TEXTART" | "OLE"
                            if matches!(geometry, DrawingGeometry::Container(_)) =>
                        {
                            let sub =
                                parse_shape_element(reader, &child, &e, false, out, depth + 1)?;
                            if let DrawingGeometry::Container(ref mut c) = geometry {
                                c.children.push(sub.rich);
                            }
                        }
                        "PICTURE" if matches!(geometry, DrawingGeometry::Container(_)) => {
                            let (_pic, sub_rich) =
                                parse_picture(reader, &e, false, out, depth + 1)?;
                            if let DrawingGeometry::Container(ref mut c) = geometry {
                                c.children.push(sub_rich);
                            }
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
                    let child = tag_upper(e.name().as_ref());
                    match child.as_str() {
                        "SHAPEOBJECT" => {
                            common = parse_shape_object(reader, &e, true, out, depth + 1)?;
                        }
                        "SIZE" => apply_size_attrs(&e, &mut common),
                        "POSITION" => apply_position_attrs(&e, &mut common),
                        "OUTSIDEMARGIN" => apply_outside_margin(&e, &mut common),
                        "SHAPECOMPONENT" => {
                            parse_shape_component(
                                reader,
                                &e,
                                true,
                                &mut component,
                                out,
                                depth + 1,
                            )?;
                        }
                        "DRAWINGOBJECT" => {}
                        "LINESHAPE" => component.border_line = parse_line_shape_attrs(&e),
                        "FILLBRUSH" => {}
                        "SHADOW" => component.shadow = parse_shape_shadow_attrs(&e),
                        "DRAWTEXT" => {
                            has_draw_text = true;
                            component.text_box =
                                Some(parse_draw_text(reader, &e, true, out, depth + 1)?);
                        }
                        "POINT" => apply_shape_point(&e, &mut geometry, in_outline_data),
                        "SEGMENT" => apply_curve_segment(&e, &mut geometry),
                        "CONTROLPOINT" => apply_connect_control_point(&e, &mut geometry),
                        "TEXTARTSHAPE" => apply_textart_shape_attrs(&e, &mut geometry),
                        "LINE" | "RECTANGLE" | "ELLIPSE" | "ARC" | "POLYGON" | "CURVE"
                        | "CONNECTLINE" | "CONTAINER" | "TEXTART" | "OLE"
                            if matches!(geometry, DrawingGeometry::Container(_)) =>
                        {
                            let sub =
                                parse_shape_element(reader, &child, &e, true, out, depth + 1)?;
                            if let DrawingGeometry::Container(ref mut c) = geometry {
                                c.children.push(sub.rich);
                            }
                        }
                        "PICTURE" if matches!(geometry, DrawingGeometry::Container(_)) => {
                            let (_pic, sub_rich) = parse_picture(reader, &e, true, out, depth + 1)?;
                            if let DrawingGeometry::Container(ref mut c) = geometry {
                                c.children.push(sub_rich);
                            }
                        }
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
                Ok(Event::End(e)) => {
                    let end_name = tag_upper(e.name().as_ref());
                    if end_name == "OUTLINEDATA" {
                        in_outline_data = false;
                    } else if end_name == tag {
                        break;
                    }
                }
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    // Wire arrowheads onto LineShape if present
    if let DrawingGeometry::Line(ref mut line) = geometry {
        line.start_arrow = component.border_line.head_arrow;
        line.end_arrow = component.border_line.tail_arrow;
    }

    common.flip_h = component.is_effectively_flipped_h();
    common.flip_v = component.is_effectively_flipped_v();
    common.rotation_deg = f64::from(component.rotation_angle);

    let tb_paragraphs = component
        .text_box
        .as_ref()
        .map(|tb| tb.paragraphs.clone())
        .unwrap_or_default();

    let legacy_control = match tag {
        "RECTANGLE" => {
            if has_draw_text || !tb_paragraphs.is_empty() {
                Some(InlineControl::TextBox(Box::new(TextBoxObject {
                    width: common.width,
                    height: common.height,
                    border_fill_id: border_fill_id_attr,
                    treat_as_char: common.treat_as_char,
                    wrap_mode: common.text_wrap,
                    paragraphs: tb_paragraphs,
                })))
            } else {
                Some(InlineControl::Shape(Box::new(build_legacy_shape(
                    ShapeKind::Rectangle,
                    &common,
                    &component,
                    Vec::new(),
                    tb_paragraphs,
                ))))
            }
        }
        "LINE" => {
            let pts = match &geometry {
                DrawingGeometry::Line(l) => vec![
                    (HwpUnit::new(l.start.0), HwpUnit::new(l.start.1)),
                    (HwpUnit::new(l.end.0), HwpUnit::new(l.end.1)),
                ],
                _ => Vec::new(),
            };
            Some(InlineControl::Shape(Box::new(build_legacy_shape(
                ShapeKind::Line,
                &common,
                &component,
                pts,
                tb_paragraphs,
            ))))
        }
        "ELLIPSE" => Some(InlineControl::Shape(Box::new(build_legacy_shape(
            ShapeKind::Ellipse,
            &common,
            &component,
            Vec::new(),
            tb_paragraphs,
        )))),
        "ARC" => Some(InlineControl::Shape(Box::new(build_legacy_shape(
            ShapeKind::Arc,
            &common,
            &component,
            Vec::new(),
            tb_paragraphs,
        )))),
        "POLYGON" => {
            let pts = match &geometry {
                DrawingGeometry::Polygon(p) => p
                    .points
                    .iter()
                    .map(|&(x, y)| (HwpUnit::new(x), HwpUnit::new(y)))
                    .collect(),
                _ => Vec::new(),
            };
            Some(InlineControl::Shape(Box::new(build_legacy_shape(
                ShapeKind::Polygon,
                &common,
                &component,
                pts,
                tb_paragraphs,
            ))))
        }
        "CURVE" => {
            let pts = match &geometry {
                DrawingGeometry::Curve(c) => c
                    .points
                    .iter()
                    .map(|&(x, y)| (HwpUnit::new(x), HwpUnit::new(y)))
                    .collect(),
                _ => Vec::new(),
            };
            Some(InlineControl::Shape(Box::new(build_legacy_shape(
                ShapeKind::Curve,
                &common,
                &component,
                pts,
                tb_paragraphs,
            ))))
        }
        "CONNECTLINE" => {
            let pts = match &geometry {
                DrawingGeometry::ConnectLine(c) => vec![
                    (HwpUnit::new(c.start.0), HwpUnit::new(c.start.1)),
                    (HwpUnit::new(c.end.0), HwpUnit::new(c.end.1)),
                ],
                _ => Vec::new(),
            };
            Some(InlineControl::Shape(Box::new(build_legacy_shape(
                ShapeKind::Line,
                &common,
                &component,
                pts,
                tb_paragraphs,
            ))))
        }
        "CONTAINER" => Some(InlineControl::Shape(Box::new(build_legacy_shape(
            ShapeKind::Rectangle,
            &common,
            &component,
            Vec::new(),
            tb_paragraphs,
        )))),
        "TEXTART" => {
            let mut paras = tb_paragraphs;
            if paras.is_empty()
                && let DrawingGeometry::TextArt(ta) = &geometry
                && !ta.text.is_empty()
            {
                paras.push(Paragraph::from_text(ta.text.clone()));
            }
            Some(InlineControl::Shape(Box::new(build_legacy_shape(
                ShapeKind::Rectangle,
                &common,
                &component,
                Vec::new(),
                paras,
            ))))
        }
        "OLE" => None,
        _ => None,
    };

    Ok(ParsedShape {
        rich: RichShapeObject {
            common,
            component,
            geometry,
        },
        legacy_control,
    })
}

fn build_legacy_shape(
    kind: ShapeKind,
    common: &CommonObjAttr,
    component: &ShapeComponentAttr,
    points: Vec<(HwpUnit, HwpUnit)>,
    paragraphs: Vec<Paragraph>,
) -> ShapeObject {
    ShapeObject {
        kind,
        width: common.width,
        height: common.height,
        x_offset: common.horz_offset,
        y_offset: common.vert_offset,
        stroke_color: component.border_line.color,
        stroke_width: component.border_line.width,
        fill_color: component.fill.primary_background_color(),
        points,
        treat_as_char: common.treat_as_char,
        wrap_mode: common.text_wrap,
        paragraphs,
    }
}

fn apply_shape_point(e: &BytesStart<'_>, geom: &mut DrawingGeometry, in_outline_data: bool) {
    let pt = (attr_i32(e, "X").unwrap_or(0), attr_i32(e, "Y").unwrap_or(0));
    match geom {
        DrawingGeometry::Polygon(p) => p.points.push(pt),
        DrawingGeometry::Curve(c) => c.points.push(pt),
        DrawingGeometry::TextArt(ta) if in_outline_data => ta.outline_points.push(pt),
        _ => {}
    }
}

fn apply_curve_segment(e: &BytesStart<'_>, geom: &mut DrawingGeometry) {
    if let DrawingGeometry::Curve(c) = geom {
        let seg_type = parse_hml_curve_seg_type(attr_str(e, "Type").as_deref());
        let p1 = (
            attr_i32(e, "X1").unwrap_or(0),
            attr_i32(e, "Y1").unwrap_or(0),
        );
        let p2 = (
            attr_i32(e, "X2").unwrap_or(0),
            attr_i32(e, "Y2").unwrap_or(0),
        );
        if c.points.last().copied() != Some(p1) {
            c.points.push(p1);
        }
        c.points.push(p2);
        c.segment_types.push(seg_type);
    }
}

fn apply_connect_control_point(e: &BytesStart<'_>, geom: &mut DrawingGeometry) {
    if let DrawingGeometry::ConnectLine(c) = geom {
        let pt = (attr_i32(e, "X").unwrap_or(0), attr_i32(e, "Y").unwrap_or(0));
        c.control_points.push(pt);
    }
}

fn apply_textart_shape_attrs(e: &BytesStart<'_>, geom: &mut DrawingGeometry) {
    if let DrawingGeometry::TextArt(ta) = geom {
        if let Some(f) = attr_str(e, "FontName") {
            ta.font_name = f;
        }
        if let Some(s) = attr_str(e, "FontStyle") {
            ta.font_style = s;
        }
        if let Some(t) = attr_str(e, "FontType") {
            ta.font_type = t;
        }
        if let Some(st) = attr_str_any(e, &["TextShape", "ShapeType"]) {
            ta.shape_type = parse_hml_textart_shape_type(Some(&st));
        }
        if let Some(ls) = attr_i32(e, "LineSpacing") {
            ta.line_spacing = ls;
        }
        if let Some(cs) = attr_i32(e, "CharSpacing") {
            ta.char_spacing = cs;
        }
        if let Some(a) = attr_str(e, "Align") {
            ta.align = parse_hml_textart_align(Some(&a));
        }
    }
}

// ── FIELDS & PARAMETERS ─────────────────────────────────────────────────────

fn parse_field_begin(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<(u32, RichFieldControl)> {
    check_depth(depth, out.max_depth)?;
    let kind = parse_hml_field_kind(attr_str(start_e, "Type").as_deref());
    let ctrl_id = kind.to_ctrl_id();
    let begin_id = attr_u32_any(start_e, &["Id", "InstId", "FieldId"]).unwrap_or(0);
    let mut field = RichFieldControl {
        kind,
        name: attr_str(start_e, "Name").unwrap_or_default(),
        command: attr_str(start_e, "Command").unwrap_or_default(),
        instruction: attr_str(start_e, "Instruction").unwrap_or_default(),
        text: String::new(),
        properties: attr_u32(start_e, "Property").unwrap_or(0),
        extra_properties: attr_u32(start_e, "ExtraProperty").unwrap_or(0),
        field_id: attr_u32_any(start_e, &["FieldId", "Id"]).unwrap_or(begin_id),
        ctrl_id,
        instance_id: attr_u32_any(start_e, &["InstId", "InstID"]).unwrap_or(begin_id),
        memo_index: attr_u32(start_e, "MemoIndex").unwrap_or(0),
        editable: attr_bool(start_e, "Editable").unwrap_or(true),
        dirty: parse_hml_bool(attr_str(start_e, "Dirty").as_deref()),
        guide_residue: false,
        parameters: ParameterList::default(),
        memo_paragraphs: Vec::new(),
        raw_parameters_xml: None,
    };

    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => {
                    let tag = tag_upper(e.name().as_ref());
                    match tag.as_str() {
                        "PARAMETERS" => {
                            field.parameters =
                                parse_parameters(reader, &e, false, depth + 1, out.max_depth)?;
                        }
                        "PARALIST" => {
                            let (paras, _meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                            field.memo_paragraphs.extend(paras);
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
                    if tag_upper(e.name().as_ref()) == "PARAMETERS" {
                        field.parameters =
                            parse_parameters(reader, &e, true, depth + 1, out.max_depth)?;
                    }
                }
                Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "FIELDBEGIN" => break,
                Ok(Event::Eof) => break,
                Err(e) => return Err(e.into()),
                _ => {}
            }
            buf.clear();
        }
    }

    // Hydrate command / instruction / name from parsed parameters if absent on attributes
    if field.command.is_empty()
        && let Some(cmd) = field.parameters.get_str("Command")
    {
        field.command = cmd.to_string();
    }
    if field.instruction.is_empty()
        && let Some(inst) = field.parameters.get_str("Instruction")
    {
        field.instruction = inst.to_string();
    }
    if field.name.is_empty()
        && let Some(n) = field.parameters.get_str("Name")
    {
        field.name = n.to_string();
    }

    Ok((begin_id, field))
}

fn parse_shorthand_field(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<RichFieldControl> {
    check_depth(depth, out.max_depth)?;
    let kind = parse_hml_field_kind(attr_str(start_e, "Type").as_deref());
    let ctrl_id = kind.to_ctrl_id();
    let mut field = RichFieldControl {
        kind,
        name: attr_str(start_e, "Name").unwrap_or_default(),
        command: attr_str(start_e, "Command").unwrap_or_default(),
        instruction: attr_str(start_e, "Instruction").unwrap_or_default(),
        text: attr_str(start_e, "Text").unwrap_or_default(),
        ctrl_id,
        ..RichFieldControl::default()
    };
    if !is_empty {
        let inner = read_element_text(reader, "FIELD", depth, out.max_depth)?;
        if !inner.is_empty() {
            field.text = inner;
        }
    }
    if !field.text.is_empty() {
        field.dirty = true;
    }
    Ok(field)
}

fn parse_parameters(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    depth: usize,
    max_depth: usize,
) -> Result<ParameterList> {
    check_depth(depth, max_depth)?;
    let mut list = ParameterList {
        set_id: attr_u16_any(start_e, &["Name", "SetId"]).unwrap_or(0),
        items: Vec::new(),
    };
    if is_empty {
        return Ok(list);
    }

    let mut buf = Vec::new();
    let mut idx = 0u16;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                let name = attr_str(&e, "Name");
                let item_id = attr_u16(&e, "ItemId").unwrap_or(idx);
                idx = idx.saturating_add(1);
                match tag.as_str() {
                    "STRINGPARAM" => {
                        let val = read_element_text(reader, "STRINGPARAM", depth + 1, max_depth)?;
                        list.items.push(ParameterItem {
                            item_id,
                            name,
                            value: ParameterValue::BStr(val),
                        });
                    }
                    "INTEGERPARAM" => {
                        let val = read_element_text(reader, "INTEGERPARAM", depth + 1, max_depth)?;
                        let parsed = val.trim().parse::<i32>().unwrap_or(0);
                        list.items.push(ParameterItem {
                            item_id,
                            name,
                            value: ParameterValue::Int32(parsed),
                        });
                    }
                    "UNSIGNEDINTEGERPARAM" => {
                        let val = read_element_text(
                            reader,
                            "UNSIGNEDINTEGERPARAM",
                            depth + 1,
                            max_depth,
                        )?;
                        let parsed = val.trim().parse::<u32>().unwrap_or(0);
                        list.items.push(ParameterItem {
                            item_id,
                            name,
                            value: ParameterValue::UInt32(parsed),
                        });
                    }
                    "BOOLEANPARAM" => {
                        let val = read_element_text(reader, "BOOLEANPARAM", depth + 1, max_depth)?;
                        list.items.push(ParameterItem {
                            item_id,
                            name,
                            value: ParameterValue::Bool(parse_hml_bool(Some(&val))),
                        });
                    }
                    "PARAMETERSET" | "PARAMETERS" => {
                        let sub = parse_parameters(reader, &e, false, depth + 1, max_depth)?;
                        list.items.push(ParameterItem {
                            item_id,
                            name,
                            value: ParameterValue::Set(sub),
                        });
                    }
                    _ => {
                        let _ = read_element_text(reader, &tag, depth + 1, max_depth)?;
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                let name = attr_str(&e, "Name");
                let item_id = attr_u16(&e, "ItemId").unwrap_or(idx);
                idx = idx.saturating_add(1);
                if let Some(v) = attr_str(&e, "Value") {
                    let value = match tag.as_str() {
                        "INTEGERPARAM" => ParameterValue::Int32(v.trim().parse().unwrap_or(0)),
                        "UNSIGNEDINTEGERPARAM" => {
                            ParameterValue::UInt32(v.trim().parse().unwrap_or(0))
                        }
                        "BOOLEANPARAM" => ParameterValue::Bool(parse_hml_bool(Some(&v))),
                        _ => ParameterValue::BStr(v),
                    };
                    list.items.push(ParameterItem {
                        item_id,
                        name,
                        value,
                    });
                }
            }
            Ok(Event::End(e)) => {
                let end = tag_upper(e.name().as_ref());
                if end == "PARAMETERS" || end == "PARAMETERSET" {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(list)
}

// ── DUTMAL, COMPOSE, HIDDENCOMMENT, AUTONUM, PAGENUM, INDEXMARK, LINESEG ───

fn parse_dutmal(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<RubyText> {
    check_depth(depth, out.max_depth)?;
    let mut ruby = RubyText {
        main_text: attr_str(start_e, "MainText").unwrap_or_default(),
        ruby_text: attr_str_any(start_e, &["SubText", "RubyText"]).unwrap_or_default(),
        pos_type: parse_hml_ruby_pos(attr_str(start_e, "PosType").as_deref()),
        align: parse_hml_ruby_align(attr_str(start_e, "Align").as_deref()),
        sz_ratio: attr_u8(start_e, "SzRatio").unwrap_or(50),
        option: attr_u32(start_e, "Option").unwrap_or(0),
        style_id_ref: attr_u16_any(start_e, &["StyleIdRef", "Style"]),
    };
    if is_empty {
        return Ok(ruby);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "MAINTEXT" => {
                        ruby.main_text =
                            read_element_text(reader, "MAINTEXT", depth + 1, out.max_depth)?;
                    }
                    "SUBTEXT" | "RUBYTEXT" => {
                        ruby.ruby_text = read_element_text(reader, &tag, depth + 1, out.max_depth)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "DUTMAL" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(ruby)
}

fn parse_compose(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<CharOverlap> {
    check_depth(depth, out.max_depth)?;
    let mut overlap = CharOverlap {
        chars: attr_str_any(start_e, &["ComposeText", "Text"]).unwrap_or_default(),
        border_type: parse_hml_overlap_border(attr_str(start_e, "CircleType").as_deref()),
        inner_char_size: attr_i16(start_e, "CharSz").unwrap_or(-3),
        expansion: attr_i16(start_e, "Expansion").unwrap_or(0),
        char_shape_ids: Vec::new(),
    };
    if is_empty {
        return Ok(overlap);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "CHARSHAPE"
                    && let Some(id) = attr_u16_any(&e, &["CharShape", "CharPrIDRef", "Id"])
                {
                    overlap.char_shape_ids.push(id);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "COMPOSE" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    let _ = out;
    Ok(overlap)
}

fn parse_hidden_comment(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<HiddenComment> {
    check_depth(depth, out.max_depth)?;
    let mut hc = HiddenComment::default();
    if is_empty {
        return Ok(hc);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "PARALIST" => {
                        let (paras, _meta) = parse_paralist(reader, &e, false, out, depth + 1)?;
                        hc.paragraphs.extend(paras);
                    }
                    "P" => {
                        let (p, _ext) = parse_paragraph(reader, &e, false, None, out, depth + 1)?;
                        hc.paragraphs.push(p);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "P" {
                    let (p, _ext) = parse_paragraph(reader, &e, true, None, out, depth + 1)?;
                    hc.paragraphs.push(p);
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "HIDDENCOMMENT" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(hc)
}

fn parse_auto_num(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<AutoNum> {
    check_depth(depth, out.max_depth)?;
    let mut an = AutoNum {
        kind: parse_hml_auto_num_kind(attr_str_any(start_e, &["NumberType", "Type"]).as_deref()),
        assigned_number: attr_u16(start_e, "Number").unwrap_or(1),
        ..AutoNum::default()
    };
    if is_empty {
        return Ok(an);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "AUTONUMFORMAT" {
                    an.format = parse_hml_num_format(attr_str(&e, "Type").as_deref());
                    an.superscript = parse_hml_bool(attr_str(&e, "Superscript").as_deref());
                    an.user_symbol = attr_str(&e, "UserChar").and_then(|s| s.chars().next());
                    if let Some(p) = attr_str(&e, "PrefixChar") {
                        an.prefix = p;
                    }
                    if let Some(s) = attr_str(&e, "SuffixChar") {
                        an.suffix = s;
                    }
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "AUTONUM" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    let _ = out;
    Ok(an)
}

fn parse_page_num_pos(e: &BytesStart<'_>) -> PageNumPos {
    let side_char = attr_str(e, "SideChar").and_then(|s| s.chars().next());
    let dash = side_char == Some('-') || parse_hml_bool(attr_str(e, "Dash").as_deref());
    PageNumPos {
        format: parse_hml_num_format(attr_str_any(e, &["FormatType", "Type"]).as_deref()),
        position: parse_hml_page_num_pos(attr_str(e, "Pos").as_deref()),
        user_symbol: attr_str(e, "UserChar").and_then(|s| s.chars().next()),
        prefix: attr_str(e, "PrefixChar").unwrap_or_default(),
        suffix: attr_str(e, "SuffixChar").unwrap_or_default(),
        side_char,
        dash,
    }
}

fn parse_page_hiding_attrs(e: &BytesStart<'_>) -> PageHidingFlags {
    PageHidingFlags {
        hide_header: parse_hml_bool(attr_str_any(e, &["HideHeader", "Header"]).as_deref()),
        hide_footer: parse_hml_bool(attr_str_any(e, &["HideFooter", "Footer"]).as_deref()),
        hide_master_page: parse_hml_bool(
            attr_str_any(e, &["HideMasterPage", "MasterPage"]).as_deref(),
        ),
        hide_border: parse_hml_bool(attr_str_any(e, &["HideBorder", "Border"]).as_deref()),
        hide_fill: parse_hml_bool(attr_str_any(e, &["HideFill", "Fill"]).as_deref()),
        hide_page_num: parse_hml_bool(attr_str_any(e, &["HidePageNum", "PageNumPos"]).as_deref()),
    }
}

fn parse_index_mark(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    out: &mut BodyOutput<'_>,
    depth: usize,
) -> Result<IndexMarkControl> {
    check_depth(depth, out.max_depth)?;
    let mut im = IndexMarkControl {
        first_key: attr_str_any(start_e, &["FirstKey", "KeyFirst"]).unwrap_or_default(),
        second_key: attr_str_any(start_e, &["SecondKey", "KeySecond"]).unwrap_or_default(),
    };
    if is_empty {
        return Ok(im);
    }

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "KEYFIRST" | "FIRSTKEY" => {
                        im.first_key = read_element_text(reader, &tag, depth + 1, out.max_depth)?;
                    }
                    "KEYSECOND" | "SECONDKEY" => {
                        im.second_key = read_element_text(reader, &tag, depth + 1, out.max_depth)?;
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "INDEXMARK" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(im)
}

fn parse_lineseg_array(
    reader: &mut Reader<&[u8]>,
    segs: &mut Vec<LineSeg>,
    depth: usize,
    max_depth: usize,
) -> Result<()> {
    check_depth(depth, max_depth)?;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if tag_upper(e.name().as_ref()) == "LINESEG" {
                    segs.push(LineSeg {
                        text_start_pos: attr_u32(&e, "TextPos").unwrap_or(0),
                        vpos: HwpUnit::new(attr_i32(&e, "VertPos").unwrap_or(0)),
                        line_height: HwpUnit::new(attr_i32(&e, "VertSize").unwrap_or(0)),
                        text_height: HwpUnit::new(attr_i32(&e, "TextHeight").unwrap_or(0)),
                        baseline_distance: HwpUnit::new(attr_i32(&e, "BaseLine").unwrap_or(0)),
                        line_spacing: HwpUnit::new(attr_i32(&e, "Spacing").unwrap_or(0)),
                        column_start_x: HwpUnit::new(attr_i32(&e, "HorzPos").unwrap_or(0)),
                        segment_width: HwpUnit::new(attr_i32(&e, "HorzSize").unwrap_or(0)),
                        flags: attr_u32(&e, "Flags").unwrap_or(0),
                    });
                }
            }
            Ok(Event::End(e)) if tag_upper(e.name().as_ref()) == "LINESEGARRAY" => break,
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

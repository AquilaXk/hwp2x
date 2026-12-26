//! Deep HWPX (KS X 6101 / OWPML) `Contents/section*.xml` & `Contents/masterpage*.xml` parser.
//!
//! Populates BOTH legacy `Section` (100% backward-compatible layout & rendering parity)
//! AND complete lossless `SectionDef`, `ParagraphExt`, `RichTable`, `RichInlineControl`,
//! and `UnknownPreservation` IR.

use crate::error::Result;
use crate::model::{
    ApplyPageTarget, AutoNum, Caption, CellBreakMode, CellLineWrap, CharOverlap, ColDef,
    FieldRange, FootnoteObject, HeaderFooter, HiddenComment, IndexMarkControl, InlineControl,
    LineSeg, MarkpenMark, MasterPage, MasterPageTarget, MemoEntry, OrphanFieldEnd, PageBorderFill,
    Paragraph, ParagraphExt, RichHeaderFooter, RichInlineControl, RichMasterPage, RichTable,
    RichTableCell, RubyText, Run, Section, SectionDef, TabExtendedPayload, Table, TableCell,
    TablePageBreak, TableRow, TableZone, UnknownPreservation, VerticalAlign, VerticalTextMode,
};
use crate::parser::hwpx::controls::{
    ActiveFieldState, NotePrBuilder, apply_auto_num_format, apply_col_pr_child,
    apply_common_obj_child, apply_line_number_shape, apply_page_border_offset, apply_page_margin,
    apply_page_pr, apply_sec_grid, apply_sec_pr_attrs, apply_sec_start_num, apply_sec_visibility,
    col_def_to_legacy, parse_apply_target, parse_auto_num_start, parse_bookmark,
    parse_col_pr_start, parse_common_obj_start, parse_compose_start, parse_dutmal_start,
    parse_indexmark_empty, parse_markpen_color, parse_master_page_target, parse_memo_start,
    parse_new_num, parse_page_border_fill_start, parse_page_hiding, parse_page_num,
    parse_page_num_ctrl, parse_text_wrap, parse_title_mark, parse_track_change_marker,
    parse_vert_align,
};
use crate::parser::hwpx::header::{
    SwitchFrame, UnknownCapture, attr_bool, attr_i32, attr_str, attr_u16, attr_u32,
    handle_switch_end, handle_switch_start, is_switch_skipping, local_name,
};
use crate::parser::hwpx::shapes::{
    ChartBuilder, DrawingShapeBuilder, EquationBuilder, FormBuilder, LegacyShapeOutput, PicBuilder,
    ShapeBuilderKind,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, HashMap};

/// Complete lossless output from parsing a single `Contents/section*.xml`.
#[derive(Debug, Clone)]
pub struct ParsedSection {
    pub section: Section,
    pub section_def: SectionDef,
    pub paragraph_exts: BTreeMap<usize, ParagraphExt>,
    pub rich_tables: BTreeMap<u32, RichTable>,
    /// External `<hp:masterPage idRef="..."/>` references declared inside `<hp:secPr>`.
    pub master_page_refs: Vec<String>,
    pub preservation: UnknownPreservation,
}

enum ContainerCtx {
    Section,
    Header(RichHeaderFooter),
    Footer(RichHeaderFooter),
    MasterPage(RichMasterPage),
    HiddenComment(HiddenComment),
    Memo(MemoEntry),
    FieldMemo,
    Table {
        tbl: Table,
        rich_tbl: RichTable,
        default_cell_margin: Option<Margins>,
    },
    TableRow {
        row: TableRow,
        rich_cells: Vec<RichTableCell>,
    },
    TableCell {
        cell: TableCell,
        rich_cell: RichTableCell,
    },
    Shape(Box<DrawingShapeBuilder>),
    Picture(Box<PicBuilder>),
    Equation(Box<EquationBuilder>),
    Chart(Box<ChartBuilder>),
    Form(Box<FormBuilder>),
    Footnote(FootnoteObject),
    Caption(Caption),
}

struct ParaFrame {
    para: Paragraph,
    ext: ParagraphExt,
    utf16_pos: u32,
    markpen_start: Option<(u32, ColorRef)>,
}

impl ParaFrame {
    fn new(para: Paragraph, is_merged: bool) -> Self {
        let mut ext = ParagraphExt {
            column_break_mask: para.column_break_mask(),
            is_merged_by_track: u16::from(is_merged),
            ..ParagraphExt::default()
        };
        if para.page_break {
            ext.column_break_mask |= ParagraphExt::BREAK_PAGE;
        }
        if para.column_break {
            ext.column_break_mask |= ParagraphExt::BREAK_COLUMN;
        }
        Self {
            para,
            ext,
            utf16_pos: 0,
            markpen_start: None,
        }
    }
}

/// Backward-compatible section parser (without external BinData / Chart lookup tables).
pub fn parse_section_xml(index: usize, xml: &str) -> Result<Section> {
    parse_section_xml_with_assets(index, xml, &HashMap::new(), &HashMap::new())
}

/// Backward-compatible section parser returning legacy `Section`.
pub fn parse_section_xml_with_assets(
    index: usize,
    xml: &str,
    bin_lookup: &HashMap<String, u16>,
    chart_xmls: &HashMap<String, String>,
) -> Result<Section> {
    Ok(parse_section_xml_full(index, xml, bin_lookup, chart_xmls)?.section)
}

/// Parse an external `Contents/masterpage*.xml` file into `(MasterPage, RichMasterPage)`.
pub fn parse_masterpage_xml(
    xml: &str,
    bin_lookup: &HashMap<String, u16>,
    chart_xmls: &HashMap<String, String>,
) -> Result<(MasterPage, RichMasterPage)> {
    let parsed = parse_section_xml_full(0, xml, bin_lookup, chart_xmls)?;
    if let Some(rmp) = parsed.section_def.master_pages.into_iter().next() {
        let legacy = rmp.to_legacy();
        return Ok((legacy, rmp));
    }
    let rmp = RichMasterPage {
        apply_to: MasterPageTarget::Both,
        paragraphs: parsed.section.paragraphs,
        ..RichMasterPage::default()
    };
    let legacy = rmp.to_legacy();
    Ok((legacy, rmp))
}

/// Full lossless section parser populating `Section`, `SectionDef`, `ParagraphExt`, `RichTable`, and `UnknownPreservation`.
pub fn parse_section_xml_full(
    index: usize,
    xml: &str,
    bin_lookup: &HashMap<String, u16>,
    chart_xmls: &HashMap<String, String>,
) -> Result<ParsedSection> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut section = Section::new(index);
    let mut sec_def = SectionDef::default();
    let mut paragraph_exts: BTreeMap<usize, ParagraphExt> = BTreeMap::new();
    let mut rich_tables: BTreeMap<u32, RichTable> = BTreeMap::new();
    let mut master_page_refs: Vec<String> = Vec::new();
    let mut preservation = UnknownPreservation::default();
    let mut next_auto_table_id: u32 = 1;

    let mut stack: Vec<ContainerCtx> = vec![ContainerCtx::Section];
    let mut para_stack: Vec<ParaFrame> = Vec::new();
    let mut char_pr_stack: Vec<u16> = Vec::new();
    let mut switch_stack: Vec<SwitchFrame> = Vec::new();

    let mut in_text = false;
    let mut in_sec_pr = false;
    let mut cur_note_pr: Option<NotePrBuilder> = None;
    let mut cur_page_bf: Option<PageBorderFill> = None;
    let mut cur_col_pr: Option<ColDef> = None;
    let mut cur_auto_num: Option<AutoNum> = None;
    let mut cur_dutmal: Option<(RubyText, DutmalSlot)> = None;
    let mut cur_compose: Option<CharOverlap> = None;
    let mut cur_indexmark: Option<(IndexMarkControl, IndexSlot)> = None;
    let mut active_fields: Vec<ActiveFieldState> = Vec::new();
    let mut unknown_capture: Option<UnknownCapture> = None;

    let mut buf = Vec::new();
    loop {
        let cur_char_pr = char_pr_stack.last().copied().unwrap_or(0);
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX section XML forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
                        .to_string(),
                ));
            }
            Ok(Event::Start(e)) => {
                if let Some(cap) = unknown_capture.as_mut() {
                    cap.push_start(&e);
                    buf.clear();
                    continue;
                }

                let name = local_name(e.name().as_ref());

                if handle_switch_start(&name, &e, &mut switch_stack) {
                    buf.clear();
                    continue;
                }
                if is_switch_skipping(&switch_stack) {
                    if let Some(top) = switch_stack.last_mut() {
                        top.skip_depth += 1;
                    }
                    buf.clear();
                    continue;
                }

                // Sub-builders active inside `<hp:secPr>`, `<hp:colPr>`, `<hp:fieldBegin>`, `<hp:dutmal>`, etc.
                if let Some(note_pr) = cur_note_pr.as_mut() {
                    note_pr.handle_element(&name, &e);
                    buf.clear();
                    continue;
                }
                if let Some(pbf) = cur_page_bf.as_mut() {
                    if name == "offset" {
                        apply_page_border_offset(&e, pbf);
                    }
                    buf.clear();
                    continue;
                }
                if let Some(col) = cur_col_pr.as_mut() {
                    apply_col_pr_child(&name, &e, col);
                    buf.clear();
                    continue;
                }
                if let Some(an) = cur_auto_num.as_mut() {
                    if name == "autoNumFormat" {
                        apply_auto_num_format(&e, an);
                    }
                    buf.clear();
                    continue;
                }
                if let Some((_, ref mut slot)) = cur_dutmal {
                    match name.as_str() {
                        "mainText" => *slot = DutmalSlot::Main,
                        "subText" => *slot = DutmalSlot::Sub,
                        _ => {}
                    }
                    buf.clear();
                    continue;
                }
                if let Some(co) = cur_compose.as_mut() {
                    if name == "charPr"
                        && let Some(id) = attr_u16(&e, "prIDRef")
                    {
                        co.char_shape_ids.push(id);
                    }
                    buf.clear();
                    continue;
                }
                if let Some((_, ref mut slot)) = cur_indexmark {
                    match name.as_str() {
                        "firstKey" => *slot = IndexSlot::First,
                        "secondKey" => *slot = IndexSlot::Second,
                        _ => {}
                    }
                    buf.clear();
                    continue;
                }
                if let Some(field) = active_fields.last_mut()
                    && field.in_begin_element
                {
                    if name == "parameters" || name == "listParam" {
                        buf.clear();
                        continue;
                    }
                    if field.start_param(&name, &e) {
                        buf.clear();
                        continue;
                    }
                    if name == "subList" {
                        stack.push(ContainerCtx::FieldMemo);
                        buf.clear();
                        continue;
                    }
                }

                // Active shape fillBrush child?
                if let Some(ContainerCtx::Shape(sb)) = stack.last_mut()
                    && sb.fill_builder.is_some()
                {
                    sb.handle_child_start(&name, &e, bin_lookup);
                    buf.clear();
                    continue;
                }
                if let Some(ContainerCtx::Picture(pb)) = stack.last_mut()
                    && pb.in_effects
                {
                    pb.handle_child(&name, &e, bin_lookup);
                    buf.clear();
                    continue;
                }

                match name.as_str() {
                    "sec" | "ctrl" | "linesegarray" | "cellzoneList" | "outline" => {}
                    "secPr" => {
                        in_sec_pr = true;
                        apply_sec_pr_attrs(&e, &mut section, &mut sec_def);
                    }
                    "grid" if in_sec_pr => apply_sec_grid(&e, &mut sec_def),
                    "startNum" if in_sec_pr => apply_sec_start_num(&e, &mut sec_def),
                    "visibility" if in_sec_pr => apply_sec_visibility(&e, &mut sec_def),
                    "lineNumberShape" if in_sec_pr => apply_line_number_shape(&e, &mut sec_def),
                    "pagePr" => apply_page_pr(&e, &mut section, &mut sec_def),
                    "margin" => apply_page_margin(&e, &mut section, &mut sec_def),
                    "footNotePr" => cur_note_pr = Some(NotePrBuilder::new(false)),
                    "endNotePr" => cur_note_pr = Some(NotePrBuilder::new(true)),
                    "pageBorderFill" => cur_page_bf = Some(parse_page_border_fill_start(&e)),
                    "colPr" => {
                        cur_col_pr = Some(parse_col_pr_start(&e));
                    }
                    "colLine" => {
                        if let Some(col) = cur_col_pr.as_mut() {
                            apply_col_pr_child(&name, &e, col);
                        } else {
                            let edge = crate::parser::hwpx::header::parse_xml_rich_border(&e);
                            section.column_def.separator_line =
                                !matches!(edge.style, crate::model::BorderLineStyle::None);
                            sec_def.col_def.separator_line = edge;
                        }
                    }
                    "header" => {
                        let target = parse_apply_target(attr_str(&e, "applyPageType").as_deref());
                        stack.push(ContainerCtx::Header(RichHeaderFooter {
                            is_footer: false,
                            apply_to: target,
                            ..RichHeaderFooter::default()
                        }));
                    }
                    "footer" => {
                        let target = parse_apply_target(attr_str(&e, "applyPageType").as_deref());
                        stack.push(ContainerCtx::Footer(RichHeaderFooter {
                            is_footer: true,
                            apply_to: target,
                            ..RichHeaderFooter::default()
                        }));
                    }
                    "masterPage" => {
                        if let Some(id_ref) = attr_str(&e, "idRef").filter(|s| !s.is_empty()) {
                            master_page_refs.push(id_ref);
                        } else {
                            let page_number = attr_u32(&e, "pageNumber").unwrap_or(0);
                            let apply_to = parse_master_page_target(
                                attr_str(&e, "type")
                                    .or_else(|| attr_str(&e, "applyPageType"))
                                    .as_deref(),
                                page_number,
                            );
                            let overlap = attr_bool(&e, "overlap")
                                .or_else(|| attr_bool(&e, "pageDuplicate"))
                                .unwrap_or(false);
                            let master_front = attr_bool(&e, "pageFront").unwrap_or(false);
                            let is_extension = attr_bool(&e, "isExtension").unwrap_or(master_front);
                            stack.push(ContainerCtx::MasterPage(RichMasterPage {
                                apply_to,
                                is_extension,
                                overlap,
                                replace_base: false,
                                master_front,
                                text_width: HwpUnit::ZERO,
                                text_height: HwpUnit::ZERO,
                                paragraphs: Vec::new(),
                                raw_list_header: None,
                            }));
                        }
                    }
                    "hiddenComment" => {
                        stack.push(ContainerCtx::HiddenComment(HiddenComment::default()));
                    }
                    "memo" => {
                        stack.push(ContainerCtx::Memo(parse_memo_start(&e)));
                    }
                    "caption" => {
                        let cap = Caption {
                            side: crate::parser::hwpx::controls::parse_caption_side(
                                attr_str(&e, "side").as_deref(),
                            ),
                            full_size: attr_bool(&e, "fullSz").unwrap_or(false),
                            width: HwpUnit::new(attr_i32(&e, "width").unwrap_or(0)),
                            gap: HwpUnit::new(attr_i32(&e, "gap").unwrap_or(0)),
                            last_width: HwpUnit::new(attr_i32(&e, "lastWidth").unwrap_or(0)),
                            paragraphs: Vec::new(),
                        };
                        stack.push(ContainerCtx::Caption(cap));
                    }
                    "p" => {
                        let is_merged = attr_bool(&e, "merged").unwrap_or(false);
                        let para = Paragraph {
                            id: attr_u32(&e, "id").unwrap_or(0),
                            para_shape_id: attr_u16(&e, "paraPrIDRef").unwrap_or(0),
                            style_id: attr_u16(&e, "styleIDRef").unwrap_or(0),
                            page_break: attr_bool(&e, "pageBreak").unwrap_or(false),
                            column_break: attr_bool(&e, "columnBreak").unwrap_or(false),
                            runs: Vec::new(),
                            line_segs: Vec::new(),
                        };
                        para_stack.push(ParaFrame::new(para, is_merged));
                    }
                    "lineseg" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.para.line_segs.push(parse_line_seg(&e));
                        }
                    }
                    "run" => {
                        char_pr_stack.push(attr_u16(&e, "charPrIDRef").unwrap_or(0));
                    }
                    "t" => {
                        in_text = true;
                    }
                    "fwSpace" | "nbSpace" => {
                        push_inline_text(" ", cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    "hyphen" => {
                        push_inline_text("-", cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    "tab" => {
                        push_tab_control(&e, cur_char_pr, &mut para_stack);
                    }
                    "lineBreak" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.para
                                .runs
                                .push(Run::control(cur_char_pr, InlineControl::LineBreak));
                            pf.utf16_pos += 1;
                        }
                    }
                    "titleMark" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext.title_marks.push(parse_title_mark(&e, pf.utf16_pos));
                        }
                    }
                    "markpenBegin" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.markpen_start = Some((pf.utf16_pos, parse_markpen_color(&e)));
                        }
                    }
                    "markpenEnd" => {
                        if let Some(pf) = para_stack.last_mut()
                            && let Some((start, color)) = pf.markpen_start.take()
                        {
                            pf.ext.markpen_marks.push(MarkpenMark {
                                start,
                                end: pf.utf16_pos,
                                color,
                            });
                        }
                    }
                    "insertBegin" | "insertEnd" | "deleteBegin" | "deleteEnd" => {
                        if let Some(pf) = para_stack.last_mut()
                            && let Some(m) = parse_track_change_marker(&name, &e, pf.utf16_pos)
                        {
                            pf.ext.track_change_markers.push(m);
                        }
                    }
                    "autoNum" => {
                        cur_auto_num = Some(parse_auto_num_start(&e));
                    }
                    "newNum" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::NewNum(parse_new_num(&e)));
                        }
                    }
                    "pageNum" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::PageNumPos(parse_page_num(&e)));
                        }
                    }
                    "pageNumCtrl" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::PageNumCtrl(parse_page_num_ctrl(&e)));
                        }
                    }
                    "pageHiding" => {
                        let ph = parse_page_hiding(&e);
                        sec_def.page_hiding = ph;
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext.rich_controls.push(RichInlineControl::PageHiding(ph));
                        }
                    }
                    "bookmark" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::Bookmark(parse_bookmark(&e)));
                        }
                    }
                    "indexmark" => {
                        cur_indexmark = Some((parse_indexmark_empty(&e), IndexSlot::None));
                    }
                    "dutmal" => {
                        cur_dutmal = Some((parse_dutmal_start(&e), DutmalSlot::None));
                    }
                    "compose" => {
                        cur_compose = Some(parse_compose_start(&e));
                    }
                    "tbl" => {
                        let (tbl, rich_tbl) = parse_table_start(
                            &e,
                            section.page_def.content_width(),
                            &mut next_auto_table_id,
                        );
                        stack.push(ContainerCtx::Table {
                            tbl,
                            rich_tbl,
                            default_cell_margin: None,
                        });
                    }
                    "tr" => {
                        stack.push(ContainerCtx::TableRow {
                            row: TableRow::default(),
                            rich_cells: Vec::new(),
                        });
                    }
                    "tc" => {
                        let inherited_margin = stack
                            .iter()
                            .rev()
                            .find_map(|ctx| match ctx {
                                ContainerCtx::Table {
                                    default_cell_margin,
                                    ..
                                } => *default_cell_margin,
                                _ => None,
                            })
                            .unwrap_or(Margins {
                                left: HwpUnit::from_mm(1.8),
                                right: HwpUnit::from_mm(1.8),
                                top: HwpUnit::from_mm(1.0),
                                bottom: HwpUnit::from_mm(1.0),
                            });
                        let (cell, rich_cell) = parse_table_cell_start(&e, inherited_margin);
                        stack.push(ContainerCtx::TableCell { cell, rich_cell });
                    }
                    "pic" => {
                        stack.push(ContainerCtx::Picture(Box::new(PicBuilder::from_start(
                            &e, bin_lookup,
                        ))));
                    }
                    "equation" => {
                        stack.push(ContainerCtx::Equation(Box::new(
                            EquationBuilder::from_start(&e),
                        )));
                    }
                    "script" => {
                        if let Some(ContainerCtx::Equation(eq)) = stack.last_mut() {
                            eq.in_script = true;
                        }
                    }
                    "chart" => {
                        stack.push(ContainerCtx::Chart(Box::new(ChartBuilder::from_start(
                            &e, chart_xmls,
                        ))));
                    }
                    "rect" | "line" | "ellipse" | "polygon" | "arc" | "curve" | "connectLine"
                    | "container" | "textart" | "ole" | "video" => {
                        stack.push(ContainerCtx::Shape(Box::new(
                            DrawingShapeBuilder::from_start(&name, &e, bin_lookup),
                        )));
                    }
                    "btn" | "checkBtn" | "radioBtn" | "comboBox" | "listBox" | "edit"
                    | "scrollBar" => {
                        if let Some(kind) = crate::model::FormControlKind::from_hwpx_tag(&name) {
                            stack.push(ContainerCtx::Form(Box::new(FormBuilder::from_start(
                                kind, &e,
                            ))));
                        }
                    }
                    "footNote" | "endNote" => {
                        let is_endnote = name == "endNote";
                        let number = attr_u16(&e, "number").unwrap_or(1).max(1);
                        stack.push(ContainerCtx::Footnote(FootnoteObject {
                            number,
                            is_endnote,
                            paragraphs: Vec::new(),
                        }));
                    }
                    "fieldBegin" => {
                        let pos = para_stack.last().map(|pf| pf.utf16_pos).unwrap_or(0);
                        active_fields.push(ActiveFieldState::from_start(&e, pos));
                    }
                    "fieldEnd" => {
                        finish_field_end(&e, cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    _ => {
                        if !handle_container_child_start(&name, &e, &mut stack, bin_lookup)
                            && matches!(stack.last(), Some(ContainerCtx::Section))
                            && !in_sec_pr
                        {
                            unknown_capture = Some(UnknownCapture::new(&e));
                        }
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                if let Some(cap) = unknown_capture.as_mut() {
                    cap.push_empty(&e);
                    buf.clear();
                    continue;
                }
                if is_switch_skipping(&switch_stack) {
                    buf.clear();
                    continue;
                }

                let name = local_name(e.name().as_ref());

                if let Some(note_pr) = cur_note_pr.as_mut() {
                    note_pr.handle_element(&name, &e);
                    buf.clear();
                    continue;
                }
                if let Some(pbf) = cur_page_bf.as_mut() {
                    if name == "offset" {
                        apply_page_border_offset(&e, pbf);
                    }
                    buf.clear();
                    continue;
                }
                if let Some(col) = cur_col_pr.as_mut() {
                    apply_col_pr_child(&name, &e, col);
                    buf.clear();
                    continue;
                }
                if let Some(an) = cur_auto_num.as_mut() {
                    if name == "autoNumFormat" {
                        apply_auto_num_format(&e, an);
                    }
                    buf.clear();
                    continue;
                }
                if let Some(co) = cur_compose.as_mut() {
                    if name == "charPr"
                        && let Some(id) = attr_u16(&e, "prIDRef")
                    {
                        co.char_shape_ids.push(id);
                    }
                    buf.clear();
                    continue;
                }
                if let Some(field) = active_fields.last_mut()
                    && field.in_begin_element
                    && field.start_param(&name, &e)
                {
                    field.finish_param();
                    buf.clear();
                    continue;
                }
                if let Some(ContainerCtx::Shape(sb)) = stack.last_mut()
                    && sb.fill_builder.is_some()
                {
                    sb.handle_child_empty(&name, &e, bin_lookup);
                    buf.clear();
                    continue;
                }
                if let Some(ContainerCtx::Picture(pb)) = stack.last_mut()
                    && pb.in_effects
                {
                    pb.handle_child(&name, &e, bin_lookup);
                    buf.clear();
                    continue;
                }

                match name.as_str() {
                    "sec" | "ctrl" | "linesegarray" | "cellzoneList" | "t" | "parameters"
                    | "effects" | "renderingInfo" | "outline" => {}
                    "secPr" => apply_sec_pr_attrs(&e, &mut section, &mut sec_def),
                    "grid" if in_sec_pr => apply_sec_grid(&e, &mut sec_def),
                    "startNum" if in_sec_pr => apply_sec_start_num(&e, &mut sec_def),
                    "visibility" if in_sec_pr => apply_sec_visibility(&e, &mut sec_def),
                    "lineNumberShape" if in_sec_pr => apply_line_number_shape(&e, &mut sec_def),
                    "pagePr" => apply_page_pr(&e, &mut section, &mut sec_def),
                    "margin" => apply_page_margin(&e, &mut section, &mut sec_def),
                    "pageBorderFill" => {
                        let pbf = parse_page_border_fill_start(&e);
                        store_page_border_fill(pbf, &mut sec_def);
                    }
                    "masterPage" => {
                        if let Some(id_ref) = attr_str(&e, "idRef").filter(|s| !s.is_empty()) {
                            master_page_refs.push(id_ref);
                        }
                    }
                    "colPr" => {
                        let col = parse_col_pr_start(&e);
                        section.column_def = col_def_to_legacy(&col);
                        sec_def.col_def = col.clone();
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::ColumnDef(Box::new(col)));
                        }
                    }
                    "colLine" => {
                        let edge = crate::parser::hwpx::header::parse_xml_rich_border(&e);
                        section.column_def.separator_line =
                            !matches!(edge.style, crate::model::BorderLineStyle::None);
                        sec_def.col_def.separator_line = edge;
                    }
                    "lineseg" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.para.line_segs.push(parse_line_seg(&e));
                        }
                    }
                    "tab" => push_tab_control(&e, cur_char_pr, &mut para_stack),
                    "lineBreak" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.para
                                .runs
                                .push(Run::control(cur_char_pr, InlineControl::LineBreak));
                            pf.utf16_pos += 1;
                        }
                    }
                    "fwSpace" | "nbSpace" => {
                        push_inline_text(" ", cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    "hyphen" => {
                        push_inline_text("-", cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    "titleMark" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext.title_marks.push(parse_title_mark(&e, pf.utf16_pos));
                        }
                    }
                    "markpenBegin" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.markpen_start = Some((pf.utf16_pos, parse_markpen_color(&e)));
                        }
                    }
                    "markpenEnd" => {
                        if let Some(pf) = para_stack.last_mut()
                            && let Some((start, color)) = pf.markpen_start.take()
                        {
                            pf.ext.markpen_marks.push(MarkpenMark {
                                start,
                                end: pf.utf16_pos,
                                color,
                            });
                        }
                    }
                    "insertBegin" | "insertEnd" | "deleteBegin" | "deleteEnd" => {
                        if let Some(pf) = para_stack.last_mut()
                            && let Some(m) = parse_track_change_marker(&name, &e, pf.utf16_pos)
                        {
                            pf.ext.track_change_markers.push(m);
                        }
                    }
                    "autoNum" => {
                        let an = parse_auto_num_start(&e);
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext.rich_controls.push(RichInlineControl::AutoNum(an));
                        }
                    }
                    "newNum" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::NewNum(parse_new_num(&e)));
                        }
                    }
                    "pageNum" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::PageNumPos(parse_page_num(&e)));
                        }
                    }
                    "pageNumCtrl" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::PageNumCtrl(parse_page_num_ctrl(&e)));
                        }
                    }
                    "pageHiding" => {
                        let ph = parse_page_hiding(&e);
                        sec_def.page_hiding = ph;
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext.rich_controls.push(RichInlineControl::PageHiding(ph));
                        }
                    }
                    "bookmark" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::Bookmark(parse_bookmark(&e)));
                        }
                    }
                    "indexmark" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::IndexMark(parse_indexmark_empty(&e)));
                        }
                    }
                    "compose" => {
                        if let Some(pf) = para_stack.last_mut() {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::CharOverlap(parse_compose_start(&e)));
                        }
                    }
                    "fieldBegin" => {
                        let pos = para_stack.last().map(|pf| pf.utf16_pos).unwrap_or(0);
                        let mut st = ActiveFieldState::from_start(&e, pos);
                        st.in_begin_element = false;
                        active_fields.push(st);
                    }
                    "fieldEnd" => {
                        finish_field_end(&e, cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                    "pic" => {
                        let pb = PicBuilder::from_start(&e, bin_lookup);
                        let (legacy, rich) = pb.finish();
                        emit_picture(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                    }
                    "chart" => {
                        let cb = ChartBuilder::from_start(&e, chart_xmls);
                        let (legacy, rich) = cb.finish();
                        emit_chart(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                    }
                    "rect" | "line" | "ellipse" | "polygon" | "arc" | "curve" | "connectLine"
                    | "container" | "textart" | "ole" | "video" => {
                        let sb = DrawingShapeBuilder::from_start(&name, &e, bin_lookup);
                        let (legacy, rich) = sb.finish();
                        emit_shape(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                    }
                    "btn" | "checkBtn" | "radioBtn" | "comboBox" | "listBox" | "edit"
                    | "scrollBar" => {
                        if let Some(kind) = crate::model::FormControlKind::from_hwpx_tag(&name) {
                            let fb = FormBuilder::from_start(kind, &e);
                            let rich = fb.finish();
                            emit_shape(None, rich, cur_char_pr, &mut stack, &mut para_stack);
                        }
                    }
                    _ => {
                        if !handle_container_child_empty(&name, &e, &mut stack, bin_lookup)
                            && matches!(stack.last(), Some(ContainerCtx::Section))
                            && !in_sec_pr
                        {
                            preservation
                                .unknown_xml_elements
                                .push(UnknownCapture::from_empty(&e));
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                let txt: &str = e.as_ref();
                if let Some(cap) = unknown_capture.as_mut() {
                    cap.push_text(txt);
                    buf.clear();
                    continue;
                }
                if is_switch_skipping(&switch_stack) {
                    buf.clear();
                    continue;
                }
                if let Some((ref mut ruby, slot)) = cur_dutmal {
                    match slot {
                        DutmalSlot::Main => ruby.main_text.push_str(txt),
                        DutmalSlot::Sub => ruby.ruby_text.push_str(txt),
                        DutmalSlot::None => {}
                    }
                } else if let Some((ref mut idx, slot)) = cur_indexmark {
                    match slot {
                        IndexSlot::First => idx.first_key.push_str(txt),
                        IndexSlot::Second => idx.second_key.push_str(txt),
                        IndexSlot::None => {}
                    }
                } else if let Some(field) = active_fields.last_mut()
                    && field.in_begin_element
                    && field.cur_param_kind.is_some()
                {
                    field.push_param_text(txt);
                } else if let Some(ContainerCtx::Equation(eq)) = stack.last_mut()
                    && eq.in_script
                {
                    eq.push_script(txt);
                } else if let Some(ContainerCtx::Form(fb)) = stack.last_mut()
                    && fb.in_text
                {
                    fb.push_text(txt);
                } else if in_text && !txt.is_empty() {
                    push_inline_text(txt, cur_char_pr, &mut active_fields, &mut para_stack);
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(txt) = crate::zip_util::resolve_xml_general_ref(&e) {
                    if let Some(cap) = unknown_capture.as_mut() {
                        cap.push_text(&txt);
                        buf.clear();
                        continue;
                    }
                    if is_switch_skipping(&switch_stack) {
                        buf.clear();
                        continue;
                    }
                    if let Some((ref mut ruby, slot)) = cur_dutmal {
                        match slot {
                            DutmalSlot::Main => ruby.main_text.push_str(&txt),
                            DutmalSlot::Sub => ruby.ruby_text.push_str(&txt),
                            DutmalSlot::None => {}
                        }
                    } else if let Some((ref mut idx, slot)) = cur_indexmark {
                        match slot {
                            IndexSlot::First => idx.first_key.push_str(&txt),
                            IndexSlot::Second => idx.second_key.push_str(&txt),
                            IndexSlot::None => {}
                        }
                    } else if let Some(field) = active_fields.last_mut()
                        && field.in_begin_element
                        && field.cur_param_kind.is_some()
                    {
                        field.push_param_text(&txt);
                    } else if let Some(ContainerCtx::Equation(eq)) = stack.last_mut()
                        && eq.in_script
                    {
                        eq.push_script(&txt);
                    } else if let Some(ContainerCtx::Form(fb)) = stack.last_mut()
                        && fb.in_text
                    {
                        fb.push_text(&txt);
                    } else if in_text && !txt.is_empty() {
                        push_inline_text(&txt, cur_char_pr, &mut active_fields, &mut para_stack);
                    }
                }
            }
            Ok(Event::End(e)) => {
                if let Some(cap) = unknown_capture.as_mut() {
                    if cap.push_end(&e)
                        && let Some(finished_cap) = unknown_capture.take()
                    {
                        preservation
                            .unknown_xml_elements
                            .push(finished_cap.finish());
                    }
                    buf.clear();
                    continue;
                }

                let name = local_name(e.name().as_ref());
                if handle_switch_end(&name, &mut switch_stack) {
                    buf.clear();
                    continue;
                }
                if is_switch_skipping(&switch_stack) {
                    buf.clear();
                    continue;
                }

                if let Some(field) = active_fields.last_mut()
                    && field.in_begin_element
                {
                    if matches!(
                        name.as_str(),
                        "stringParam" | "integerParam" | "unsignedIntParam" | "booleanParam"
                    ) {
                        field.finish_param();
                        buf.clear();
                        continue;
                    }
                    if name == "subList" && matches!(stack.last(), Some(ContainerCtx::FieldMemo)) {
                        stack.pop();
                        buf.clear();
                        continue;
                    }
                    if name == "fieldBegin" {
                        field.in_begin_element = false;
                        buf.clear();
                        continue;
                    }
                }

                if let Some(ContainerCtx::Shape(sb)) = stack.last_mut()
                    && (name == "fillBrush" || name == "controlPoints")
                {
                    sb.handle_child_end(&name);
                    buf.clear();
                    continue;
                }
                if let Some(ContainerCtx::Picture(pb)) = stack.last_mut()
                    && name == "effects"
                {
                    pb.in_effects = false;
                    buf.clear();
                    continue;
                }

                match name.as_str() {
                    "secPr" => in_sec_pr = false,
                    "footNotePr" | "endNotePr" => {
                        if let Some(np) = cur_note_pr.take() {
                            if np.is_endnote {
                                sec_def.endnote_shape = np.endnote;
                            } else {
                                sec_def.footnote_shape = np.footnote;
                            }
                        }
                    }
                    "pageBorderFill" => {
                        if let Some(pbf) = cur_page_bf.take() {
                            store_page_border_fill(pbf, &mut sec_def);
                        }
                    }
                    "colPr" => {
                        if let Some(col) = cur_col_pr.take() {
                            section.column_def = col_def_to_legacy(&col);
                            sec_def.col_def = col.clone();
                            if let Some(pf) = para_stack.last_mut() {
                                pf.ext
                                    .rich_controls
                                    .push(RichInlineControl::ColumnDef(Box::new(col)));
                            }
                        }
                    }
                    "autoNum" => {
                        if let Some(an) = cur_auto_num.take()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.ext.rich_controls.push(RichInlineControl::AutoNum(an));
                        }
                    }
                    "mainText" | "subText" => {
                        if let Some((_, ref mut slot)) = cur_dutmal {
                            *slot = DutmalSlot::None;
                        }
                    }
                    "dutmal" => {
                        if let Some((ruby, _)) = cur_dutmal.take() {
                            if !ruby.main_text.is_empty() {
                                push_inline_text(
                                    &ruby.main_text,
                                    cur_char_pr,
                                    &mut active_fields,
                                    &mut para_stack,
                                );
                            }
                            if let Some(pf) = para_stack.last_mut() {
                                pf.ext.rich_controls.push(RichInlineControl::Ruby(ruby));
                            }
                        }
                    }
                    "compose" => {
                        if let Some(co) = cur_compose.take()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::CharOverlap(co));
                        }
                    }
                    "firstKey" | "secondKey" => {
                        if let Some((_, ref mut slot)) = cur_indexmark {
                            *slot = IndexSlot::None;
                        }
                    }
                    "indexmark" => {
                        if let Some((idx, _)) = cur_indexmark.take()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.ext.rich_controls.push(RichInlineControl::IndexMark(idx));
                        }
                    }
                    "run" => {
                        char_pr_stack.pop();
                    }
                    "t" => in_text = false,
                    "script" => {
                        if let Some(ContainerCtx::Equation(eq)) = stack.last_mut() {
                            eq.in_script = false;
                        }
                    }
                    "text" => {
                        if let Some(ContainerCtx::Form(fb)) = stack.last_mut() {
                            fb.in_text = false;
                        }
                    }
                    "caption" => {
                        if let Some(ContainerCtx::Caption(cap)) = stack.pop() {
                            match stack.last_mut() {
                                Some(ContainerCtx::Table { rich_tbl, .. }) => {
                                    rich_tbl.common.caption = Some(cap.clone());
                                    rich_tbl.caption = Some(cap);
                                }
                                Some(ContainerCtx::Picture(pb)) => pb.set_caption(cap),
                                Some(ContainerCtx::Equation(eq)) => eq.set_caption(cap),
                                Some(ContainerCtx::Chart(cb)) => cb.set_caption(cap),
                                Some(ContainerCtx::Shape(sb)) => sb.set_caption(cap),
                                Some(ContainerCtx::Form(fb)) => fb.set_caption(cap),
                                _ => {}
                            }
                        }
                    }
                    "pic" => {
                        if let Some(ContainerCtx::Picture(pb)) = stack.pop() {
                            let (legacy, rich) = pb.finish();
                            emit_picture(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                        }
                    }
                    "chart" => {
                        if let Some(ContainerCtx::Chart(cb)) = stack.pop() {
                            let (legacy, rich) = cb.finish();
                            emit_chart(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                        }
                    }
                    "equation" => {
                        if let Some(ContainerCtx::Equation(eq)) = stack.pop() {
                            let (legacy, rich) = eq.finish();
                            if let Some(pf) = para_stack.last_mut() {
                                pf.para.runs.push(Run::control(
                                    cur_char_pr,
                                    InlineControl::Equation(legacy),
                                ));
                                pf.ext
                                    .rich_controls
                                    .push(RichInlineControl::Shape(Box::new(rich)));
                            }
                        }
                    }
                    "rect" | "line" | "ellipse" | "polygon" | "arc" | "curve" | "connectLine"
                    | "container" | "textart" | "ole" | "video" => {
                        if matches!(stack.last(), Some(ContainerCtx::Shape(sb)) if sb.tag == name)
                            && let Some(ContainerCtx::Shape(sb)) = stack.pop()
                        {
                            let (legacy, rich) = sb.finish();
                            emit_shape(legacy, rich, cur_char_pr, &mut stack, &mut para_stack);
                        }
                    }
                    "btn" | "checkBtn" | "radioBtn" | "comboBox" | "listBox" | "edit"
                    | "scrollBar" => {
                        if let Some(ContainerCtx::Form(fb)) = stack.pop() {
                            let rich = fb.finish();
                            emit_shape(None, rich, cur_char_pr, &mut stack, &mut para_stack);
                        }
                    }
                    "footNote" | "endNote" => {
                        if let Some(ContainerCtx::Footnote(fn_obj)) = stack.pop()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.para.runs.push(Run::control(
                                cur_char_pr,
                                InlineControl::Footnote(Box::new(fn_obj)),
                            ));
                        }
                    }
                    "hiddenComment" => {
                        if let Some(ContainerCtx::HiddenComment(hc)) = stack.pop()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::HiddenComment(Box::new(hc)));
                        }
                    }
                    "memo" => {
                        if let Some(ContainerCtx::Memo(memo)) = stack.pop()
                            && let Some(pf) = para_stack.last_mut()
                        {
                            pf.ext
                                .rich_controls
                                .push(RichInlineControl::Memo(Box::new(memo)));
                        }
                    }
                    "tc" => {
                        if let Some(ContainerCtx::TableCell {
                            cell,
                            mut rich_cell,
                        }) = stack.pop()
                            && let Some(ContainerCtx::TableRow { row, rich_cells }) =
                                stack.last_mut()
                        {
                            rich_cell.cell = cell.clone();
                            row.cells.push(cell);
                            rich_cells.push(rich_cell);
                        }
                    }
                    "tr" => {
                        if let Some(ContainerCtx::TableRow { row, rich_cells }) = stack.pop()
                            && let Some(ContainerCtx::Table { tbl, rich_tbl, .. }) =
                                stack.last_mut()
                        {
                            rich_tbl.row_sizes.push(row.cells.len() as u16);
                            tbl.rows.push(row);
                            rich_tbl.rows.push(rich_cells);
                        }
                    }
                    "tbl" => {
                        if let Some(ContainerCtx::Table { tbl, rich_tbl, .. }) = stack.pop() {
                            rich_tables.insert(tbl.id, rich_tbl.clone());
                            if let Some(pf) = para_stack.last_mut() {
                                pf.para.runs.push(Run::control(
                                    cur_char_pr,
                                    InlineControl::Table(Box::new(tbl)),
                                ));
                                pf.ext
                                    .rich_controls
                                    .push(RichInlineControl::Table(Box::new(rich_tbl)));
                            } else {
                                section.paragraphs.push(Paragraph::with_table(tbl));
                            }
                        }
                    }
                    "header" => {
                        if let Some(ContainerCtx::Header(rhf)) = stack.pop() {
                            section.headers.push(HeaderFooter {
                                is_footer: false,
                                target: rhf.apply_to,
                                paragraphs: rhf.paragraphs.clone(),
                            });
                            sec_def.headers.push(rhf.clone());
                            if let Some(pf) = para_stack.last_mut() {
                                pf.ext
                                    .rich_controls
                                    .push(RichInlineControl::HeaderFooter(Box::new(rhf)));
                            }
                        }
                    }
                    "footer" => {
                        if let Some(ContainerCtx::Footer(rhf)) = stack.pop() {
                            section.footers.push(HeaderFooter {
                                is_footer: true,
                                target: rhf.apply_to,
                                paragraphs: rhf.paragraphs.clone(),
                            });
                            sec_def.footers.push(rhf.clone());
                            if let Some(pf) = para_stack.last_mut() {
                                pf.ext
                                    .rich_controls
                                    .push(RichInlineControl::HeaderFooter(Box::new(rhf)));
                            }
                        }
                    }
                    "masterPage" => {
                        if matches!(stack.last(), Some(ContainerCtx::MasterPage(_)))
                            && let Some(ContainerCtx::MasterPage(rmp)) = stack.pop()
                        {
                            section.master_pages.push(rmp.to_legacy());
                            sec_def.master_pages.push(rmp);
                        }
                    }
                    "p" => {
                        if let Some(pf) = para_stack.pop() {
                            let ParaFrame { para, ext, .. } = pf;
                            match stack.last_mut() {
                                Some(ContainerCtx::TableCell { cell, .. }) => {
                                    cell.paragraphs.push(para);
                                }
                                Some(ContainerCtx::Shape(sb)) => sb.push_paragraph(para),
                                Some(ContainerCtx::Footnote(fn_obj)) => {
                                    fn_obj.paragraphs.push(para);
                                }
                                Some(ContainerCtx::Header(rhf))
                                | Some(ContainerCtx::Footer(rhf)) => {
                                    rhf.paragraphs.push(para);
                                }
                                Some(ContainerCtx::MasterPage(rmp)) => {
                                    rmp.paragraphs.push(para);
                                }
                                Some(ContainerCtx::HiddenComment(hc)) => {
                                    hc.paragraphs.push(para);
                                }
                                Some(ContainerCtx::Memo(m)) => {
                                    m.paragraphs.push(para);
                                }
                                Some(ContainerCtx::FieldMemo) => {
                                    if let Some(f) = active_fields.last_mut() {
                                        f.rich.memo_paragraphs.push(para);
                                    }
                                }
                                Some(ContainerCtx::Caption(cap)) => {
                                    cap.paragraphs.push(para);
                                }
                                _ => {
                                    let p_idx = section.paragraphs.len();
                                    section.paragraphs.push(para);
                                    if !is_para_ext_empty(&ext) {
                                        paragraph_exts.insert(p_idx, ext);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    if section.paragraphs.is_empty() {
        section.paragraphs.push(Paragraph::default());
    }

    Ok(ParsedSection {
        section,
        section_def: sec_def,
        paragraph_exts,
        rich_tables,
        master_page_refs,
        preservation,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DutmalSlot {
    None,
    Main,
    Sub,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexSlot {
    None,
    First,
    Second,
}

fn is_para_ext_empty(ext: &ParagraphExt) -> bool {
    ext.column_break_mask == 0
        && !ext.char_count_msb
        && ext.is_merged_by_track == 0
        && ext.range_tags.is_empty()
        && ext.field_ranges.is_empty()
        && ext.orphan_field_ends.is_empty()
        && ext.tab_extended.is_empty()
        && ext.title_marks.is_empty()
        && ext.markpen_marks.is_empty()
        && ext.track_change_markers.is_empty()
        && ext.ctrl_data_records.is_empty()
        && ext.rich_controls.is_empty()
        && ext.raw_header_extra.is_none()
        && ext.preservation.is_empty()
}

fn store_page_border_fill(pbf: PageBorderFill, sec_def: &mut SectionDef) {
    let idx = match pbf.apply_to {
        ApplyPageTarget::Both => 0,
        ApplyPageTarget::Even => 1,
        ApplyPageTarget::Odd => 2,
    };
    sec_def.page_border_fills[idx] = pbf;
}

fn push_inline_text(
    txt: &str,
    cur_char_pr: u16,
    active_fields: &mut [ActiveFieldState],
    para_stack: &mut [ParaFrame],
) {
    let utf16_len = txt.encode_utf16().count() as u32;
    if let Some(pf) = para_stack.last_mut() {
        pf.utf16_pos = pf.utf16_pos.saturating_add(utf16_len);
    }
    if let Some(f) = active_fields.last_mut()
        && !f.in_begin_element
    {
        f.rich.text.push_str(txt);
    } else if let Some(pf) = para_stack.last_mut() {
        if let Some(last) = pf.para.runs.last_mut()
            && last.control.is_none()
            && last.char_shape_id == cur_char_pr
        {
            last.text.push_str(txt);
        } else {
            pf.para.runs.push(Run::text(cur_char_pr, txt));
        }
    }
}

fn push_tab_control(e: &BytesStart<'_>, cur_char_pr: u16, para_stack: &mut [ParaFrame]) {
    if let Some(pf) = para_stack.last_mut() {
        let width_raw = attr_i32(e, "width").unwrap_or(0) as u32;
        let leader = attr_str(e, "leader")
            .map(|s| crate::model::BorderLineStyle::from_hwpx_str(&s).to_hwp5())
            .unwrap_or(0);
        let tab_type = match attr_str(e, "type")
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "RIGHT" => 1u16,
            "CENTER" => 2u16,
            "DECIMAL" => 3u16,
            _ => 0u16,
        };
        pf.ext.tab_extended.push(TabExtendedPayload {
            pos: pf.utf16_pos,
            extra_units: [
                (width_raw & 0xFFFF) as u16,
                ((width_raw >> 16) & 0xFFFF) as u16,
                u16::from(leader),
                tab_type,
                0,
                0,
                9,
            ],
        });
        pf.para
            .runs
            .push(Run::control(cur_char_pr, InlineControl::Tab));
        pf.utf16_pos += 8;
    }
}

fn finish_field_end(
    e: &BytesStart<'_>,
    cur_char_pr: u16,
    active_fields: &mut Vec<ActiveFieldState>,
    para_stack: &mut [ParaFrame],
) {
    let begin_id_ref = attr_u32(e, "beginIDRef");
    let matched_idx = if let Some(ref_id) = begin_id_ref {
        // Spec §4.4: Correlate `<hp:fieldBegin id>` with `<hp:fieldEnd beginIDRef>` (never `fieldid`).
        active_fields.iter().rposition(|f| f.begin_id == ref_id)
    } else {
        active_fields.len().checked_sub(1)
    };

    if let Some(idx) = matched_idx {
        let state = active_fields.remove(idx);
        let legacy = state.to_legacy();
        let memo_opt = state.to_memo_entry();
        if let Some(pf) = para_stack.last_mut() {
            let end_pos = pf.utf16_pos;
            pf.para
                .runs
                .push(Run::control(cur_char_pr, InlineControl::Field(legacy)));
            pf.ext.field_ranges.push(FieldRange {
                begin_id: state.begin_id,
                start_pos: state.start_pos,
                end_pos,
                field: state.rich.clone(),
            });
            pf.ext
                .rich_controls
                .push(RichInlineControl::Field(Box::new(state.rich)));
            if let Some(memo) = memo_opt {
                pf.ext
                    .rich_controls
                    .push(RichInlineControl::Memo(Box::new(memo)));
            }
        }
    } else if let Some(ref_id) = begin_id_ref
        && let Some(pf) = para_stack.last_mut()
    {
        pf.ext.orphan_field_ends.push(OrphanFieldEnd {
            pos: pf.utf16_pos,
            begin_id_ref: ref_id,
        });
    }
}

fn emit_picture(
    legacy: crate::model::PictureObject,
    rich: crate::model::RichShapeObject,
    cur_char_pr: u16,
    stack: &mut [ContainerCtx],
    para_stack: &mut [ParaFrame],
) {
    if let Some(ContainerCtx::Shape(parent)) = stack.last_mut()
        && matches!(parent.kind, ShapeBuilderKind::Container(_))
    {
        parent.push_container_child(rich);
        return;
    }
    if let Some(pf) = para_stack.last_mut() {
        pf.para
            .runs
            .push(Run::control(cur_char_pr, InlineControl::Picture(legacy)));
        pf.ext
            .rich_controls
            .push(RichInlineControl::Shape(Box::new(rich)));
    }
}

fn emit_chart(
    legacy: Option<crate::model::ChartObject>,
    rich: crate::model::RichShapeObject,
    cur_char_pr: u16,
    stack: &mut [ContainerCtx],
    para_stack: &mut [ParaFrame],
) {
    if let Some(ContainerCtx::Shape(parent)) = stack.last_mut()
        && matches!(parent.kind, ShapeBuilderKind::Container(_))
    {
        parent.push_container_child(rich);
        return;
    }
    if let Some(pf) = para_stack.last_mut() {
        if let Some(chart) = legacy {
            pf.para.runs.push(Run::control(
                cur_char_pr,
                InlineControl::Chart(Box::new(chart)),
            ));
        }
        pf.ext
            .rich_controls
            .push(RichInlineControl::Shape(Box::new(rich)));
    }
}

fn emit_shape(
    legacy: Option<LegacyShapeOutput>,
    rich: crate::model::RichShapeObject,
    cur_char_pr: u16,
    stack: &mut [ContainerCtx],
    para_stack: &mut [ParaFrame],
) {
    if let Some(ContainerCtx::Shape(parent)) = stack.last_mut()
        && matches!(parent.kind, ShapeBuilderKind::Container(_))
    {
        parent.push_container_child(rich);
        return;
    }
    if let Some(pf) = para_stack.last_mut() {
        match legacy {
            Some(LegacyShapeOutput::TextBox(tb)) => {
                pf.para.runs.push(Run::control(
                    cur_char_pr,
                    InlineControl::TextBox(Box::new(tb)),
                ));
            }
            Some(LegacyShapeOutput::Shape(sh)) => {
                pf.para.runs.push(Run::control(
                    cur_char_pr,
                    InlineControl::Shape(Box::new(sh)),
                ));
            }
            None => {}
        }
        pf.ext
            .rich_controls
            .push(RichInlineControl::Shape(Box::new(rich)));
    }
}

fn parse_table_start(
    e: &BytesStart<'_>,
    default_width: HwpUnit,
    next_id: &mut u32,
) -> (Table, RichTable) {
    let raw_id = attr_u32(e, "id").unwrap_or(0);
    let id = if raw_id != 0 {
        raw_id
    } else {
        let assigned = *next_id;
        *next_id = next_id.wrapping_add(1);
        assigned
    };
    let row_count = attr_u16(e, "rowCnt").unwrap_or(1).max(1);
    let col_count = attr_u16(e, "colCnt").unwrap_or(1).max(1);
    let cell_spacing = HwpUnit::new(attr_i32(e, "cellSpacing").unwrap_or(0));
    let border_fill_id = attr_u16(e, "borderFillIDRef").unwrap_or(1);
    let repeat_header = attr_bool(e, "repeatHeader").unwrap_or(true);
    let wrap_mode = parse_text_wrap(attr_str(e, "textWrap").as_deref());
    let (page_break, break_mode) = match attr_str(e, "pageBreak")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "NONE" => (TablePageBreak::None, CellBreakMode::None),
        "TABLE" => (TablePageBreak::Table, CellBreakMode::RowBreak),
        _ => (TablePageBreak::Cell, CellBreakMode::CellBreak),
    };
    let mut common = parse_common_obj_start(e);
    common.width = default_width;
    common.height = HwpUnit::from_mm(16.0);
    common.treat_as_char = true;

    let tbl = Table {
        id,
        row_count,
        col_count,
        width: default_width,
        height: HwpUnit::from_mm(16.0),
        cell_spacing,
        page_break,
        repeat_header,
        treat_as_char: true,
        wrap_mode,
        outer_margin: Margins::default(),
        border_fill_id,
        rows: Vec::new(),
    };
    let mut rich_tbl = RichTable {
        id,
        common,
        row_count,
        col_count,
        cell_spacing,
        inner_margin: Margins::default(),
        outer_margin: Margins::default(),
        row_sizes: Vec::new(),
        border_fill_id,
        zones: Vec::new(),
        break_mode,
        repeat_header,
        caption: None,
        rows: Vec::new(),
        raw_table_attr: 0,
        raw_table_extra: Vec::new(),
    };
    rich_tbl.raw_table_attr = rich_tbl.encode_hwp5_table_attr();
    (tbl, rich_tbl)
}

fn parse_table_cell_start(
    e: &BytesStart<'_>,
    inherited_margin: Margins,
) -> (TableCell, RichTableCell) {
    let bf = attr_u16(e, "borderFillIDRef").unwrap_or(1);
    let is_header = attr_bool(e, "header").unwrap_or(false);
    let formula = attr_str(e, "formula").filter(|s| !s.is_empty());
    let field_name = attr_str(e, "name").filter(|s| !s.is_empty());
    let apply_inner_margin = attr_bool(e, "hasMargin").unwrap_or(true);
    let protect = attr_bool(e, "protect").unwrap_or(false);
    let editable = attr_bool(e, "editable").unwrap_or(true);
    let dirty = attr_bool(e, "dirty").unwrap_or(false);
    let rotation_deg = attr_i32(e, "rotation").unwrap_or(0) as i16;

    let cell = TableCell {
        col: 0,
        row: 0,
        col_span: 1,
        row_span: 1,
        width: HwpUnit::from_mm(40.0),
        height: HwpUnit::from_mm(8.0),
        border_fill_id: bf,
        margin: inherited_margin,
        vertical_align: VerticalAlign::Center,
        is_header,
        formula,
        paragraphs: Vec::new(),
    };
    let mut rich_cell = RichTableCell::from(cell.clone());
    rich_cell.rotation_deg = rotation_deg;
    rich_cell.apply_inner_margin = apply_inner_margin;
    rich_cell.protect = protect;
    rich_cell.editable = editable;
    rich_cell.dirty = dirty;
    rich_cell.field_name = field_name;
    (cell, rich_cell)
}

fn handle_container_child_start(
    name: &str,
    e: &BytesStart<'_>,
    stack: &mut [ContainerCtx],
    bin_lookup: &HashMap<String, u16>,
) -> bool {
    match stack.last_mut() {
        Some(ContainerCtx::Shape(sb)) => {
            sb.handle_child_start(name, e, bin_lookup);
            true
        }
        Some(ContainerCtx::Picture(pb)) => {
            pb.handle_child(name, e, bin_lookup);
            true
        }
        Some(ContainerCtx::Equation(eq)) => {
            eq.handle_child(name, e);
            true
        }
        Some(ContainerCtx::Chart(cb)) => {
            cb.handle_child(name, e);
            true
        }
        Some(ContainerCtx::Form(fb)) => {
            fb.handle_child(name, e);
            true
        }
        _ => handle_table_or_list_child(name, e, stack),
    }
}

fn handle_container_child_empty(
    name: &str,
    e: &BytesStart<'_>,
    stack: &mut [ContainerCtx],
    bin_lookup: &HashMap<String, u16>,
) -> bool {
    match stack.last_mut() {
        Some(ContainerCtx::Shape(sb)) => {
            sb.handle_child_empty(name, e, bin_lookup);
            true
        }
        Some(ContainerCtx::Picture(pb)) => {
            pb.handle_child(name, e, bin_lookup);
            true
        }
        Some(ContainerCtx::Equation(eq)) => {
            eq.handle_child(name, e);
            true
        }
        Some(ContainerCtx::Chart(cb)) => {
            cb.handle_child(name, e);
            true
        }
        Some(ContainerCtx::Form(fb)) => {
            fb.handle_child(name, e);
            true
        }
        _ => handle_table_or_list_child(name, e, stack),
    }
}

fn handle_table_or_list_child(name: &str, e: &BytesStart<'_>, stack: &mut [ContainerCtx]) -> bool {
    match stack.last_mut() {
        Some(ContainerCtx::TableCell { cell, rich_cell }) => match name {
            "cellAddr" => {
                cell.col = attr_u16(e, "colAddr").unwrap_or(0);
                cell.row = attr_u16(e, "rowAddr").unwrap_or(0);
                true
            }
            "cellSpan" => {
                cell.col_span = attr_u16(e, "colSpan").unwrap_or(1).max(1);
                cell.row_span = attr_u16(e, "rowSpan").unwrap_or(1).max(1);
                true
            }
            "cellSz" => {
                if let Some(w) = attr_i32(e, "width") {
                    cell.width = HwpUnit::new(w);
                }
                if let Some(h) = attr_i32(e, "height") {
                    cell.height = HwpUnit::new(h);
                }
                true
            }
            "cellMargin" => {
                cell.margin = Margins {
                    left: HwpUnit::new(attr_i32(e, "left").unwrap_or(510)),
                    right: HwpUnit::new(attr_i32(e, "right").unwrap_or(510)),
                    top: HwpUnit::new(attr_i32(e, "top").unwrap_or(283)),
                    bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(283)),
                };
                true
            }
            "subList" => {
                if let Some(va) = attr_str(e, "vertAlign") {
                    cell.vertical_align = parse_vert_align(Some(&va));
                }
                if let Some(td) = attr_str(e, "textDirection") {
                    rich_cell.text_direction = match td.to_ascii_uppercase().as_str() {
                        "VERTICAL" | "VERTICAL_ROTATE" => VerticalTextMode::VerticalRotateLatin,
                        "VERTICAL_UPRIGHT" => VerticalTextMode::VerticalUprightLatin,
                        _ => VerticalTextMode::Horizontal,
                    };
                }
                if let Some(lw) = attr_str(e, "lineWrap") {
                    rich_cell.line_wrap = match lw.to_ascii_uppercase().as_str() {
                        "NOBREAK" => CellLineWrap::NoBreak,
                        "SQUEEZE" => CellLineWrap::Squeeze,
                        _ => CellLineWrap::Break,
                    };
                }
                true
            }
            _ => false,
        },
        Some(ContainerCtx::Table {
            tbl,
            rich_tbl,
            default_cell_margin,
        }) => match name {
            "sz" => {
                apply_common_obj_child(name, e, &mut rich_tbl.common);
                if let Some(w) = attr_i32(e, "width") {
                    tbl.width = HwpUnit::new(w);
                }
                if let Some(h) = attr_i32(e, "height") {
                    tbl.height = HwpUnit::new(h);
                }
                true
            }
            "pos" => {
                apply_common_obj_child(name, e, &mut rich_tbl.common);
                if let Some(tac) = attr_bool(e, "treatAsChar") {
                    tbl.treat_as_char = tac;
                }
                true
            }
            "outMargin" => {
                apply_common_obj_child(name, e, &mut rich_tbl.common);
                tbl.outer_margin = rich_tbl.common.out_margin;
                rich_tbl.outer_margin = rich_tbl.common.out_margin;
                true
            }
            "inMargin" => {
                let m = Margins {
                    left: HwpUnit::new(attr_i32(e, "left").unwrap_or(510)),
                    right: HwpUnit::new(attr_i32(e, "right").unwrap_or(510)),
                    top: HwpUnit::new(attr_i32(e, "top").unwrap_or(283)),
                    bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(283)),
                };
                *default_cell_margin = Some(m);
                rich_tbl.inner_margin = m;
                true
            }
            "cellzone" => {
                rich_tbl.zones.push(TableZone {
                    start_col: attr_u16(e, "startColAddr").unwrap_or(0),
                    start_row: attr_u16(e, "startRowAddr").unwrap_or(0),
                    end_col: attr_u16(e, "endColAddr").unwrap_or(0),
                    end_row: attr_u16(e, "endRowAddr").unwrap_or(0),
                    border_fill_id: attr_u16(e, "borderFillIDRef").unwrap_or(1),
                });
                true
            }
            "shapeComment" => true,
            _ => false,
        },
        Some(ContainerCtx::Header(rhf)) | Some(ContainerCtx::Footer(rhf)) => {
            if name == "subList" {
                rhf.text_width = HwpUnit::new(attr_i32(e, "textWidth").unwrap_or(0));
                rhf.text_height = HwpUnit::new(attr_i32(e, "textHeight").unwrap_or(0));
                return true;
            }
            false
        }
        Some(ContainerCtx::MasterPage(rmp)) => {
            if name == "subList" {
                rmp.text_width = HwpUnit::new(attr_i32(e, "textWidth").unwrap_or(0));
                rmp.text_height = HwpUnit::new(attr_i32(e, "textHeight").unwrap_or(0));
                return true;
            }
            false
        }
        Some(ContainerCtx::Footnote(_))
        | Some(ContainerCtx::HiddenComment(_))
        | Some(ContainerCtx::Memo(_))
        | Some(ContainerCtx::Caption(_)) => name == "subList",
        _ => false,
    }
}

fn parse_line_seg(e: &BytesStart<'_>) -> LineSeg {
    LineSeg {
        text_start_pos: attr_u32(e, "textpos").unwrap_or(0),
        vpos: HwpUnit::new(attr_i32(e, "vertpos").unwrap_or(0)),
        line_height: HwpUnit::new(attr_i32(e, "vertsize").unwrap_or(0)),
        text_height: HwpUnit::new(attr_i32(e, "textheight").unwrap_or(0)),
        baseline_distance: HwpUnit::new(attr_i32(e, "baseline").unwrap_or(0)),
        line_spacing: HwpUnit::new(attr_i32(e, "spacing").unwrap_or(0)),
        column_start_x: HwpUnit::new(attr_i32(e, "horzpos").unwrap_or(0)),
        segment_width: HwpUnit::new(attr_i32(e, "horzsize").unwrap_or(0)),
        flags: attr_u32(e, "flags").unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ColumnDef, Document, ShapeKind, ShapeObject, TextWrapMode};
    use crate::parser::hwpx::parse_hwpx;
    use crate::serializer::serialize_hwpx;

    #[test]
    fn hwpx_parity_roundtrip_lineseg_vertalign_colline_textdir_shapes_masterpage() {
        let mut doc = Document::new_blank();
        let sec = &mut doc.sections[0];
        sec.vertical_mode = VerticalTextMode::VerticalUprightLatin;
        sec.column_def = ColumnDef {
            count: 2,
            gap: HwpUnit::from_mm(9.0),
            same_width: true,
            separator_line: true,
        };
        sec.master_pages.push(MasterPage {
            target: ApplyPageTarget::Odd,
            overlap: true,
            is_extension: false,
            paragraphs: vec![Paragraph::from_text("바탕쪽 홀수 페이지 워터마크")],
        });

        let mut p0 = Paragraph::from_text("HWPX 라인세그 테스트");
        p0.line_segs.push(LineSeg {
            text_start_pos: 0,
            vpos: HwpUnit::new(100),
            line_height: HwpUnit::new(1800),
            text_height: HwpUnit::new(1200),
            baseline_distance: HwpUnit::new(960),
            line_spacing: HwpUnit::new(600),
            column_start_x: HwpUnit::new(50),
            segment_width: HwpUnit::new(40000),
            flags: 0x20001,
        });

        let mut tbl = Table::new_grid(2, 2, 2, HwpUnit::from_mm(100.0));
        tbl.page_break = TablePageBreak::None;
        tbl.cell_mut(0, 0).unwrap().vertical_align = VerticalAlign::Top;
        tbl.cell_mut(1, 0).unwrap().vertical_align = VerticalAlign::Bottom;

        let line = ShapeObject {
            kind: ShapeKind::Line,
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(8.0),
            x_offset: HwpUnit::new(300),
            y_offset: HwpUnit::new(400),
            stroke_color: ColorRef::rgb(220, 40, 50),
            stroke_width: HwpUnit::new(150),
            fill_color: None,
            points: vec![
                (HwpUnit::new(10), HwpUnit::new(20)),
                (HwpUnit::new(8000), HwpUnit::new(1500)),
            ],
            treat_as_char: false,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: Vec::new(),
        };

        let ellipse = ShapeObject {
            kind: ShapeKind::Ellipse,
            width: HwpUnit::from_mm(25.0),
            height: HwpUnit::from_mm(15.0),
            x_offset: HwpUnit::new(500),
            y_offset: HwpUnit::new(600),
            stroke_color: ColorRef::rgb(10, 80, 160),
            stroke_width: HwpUnit::new(120),
            fill_color: Some(ColorRef::rgb(254, 240, 138)),
            points: Vec::new(),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: Vec::new(),
        };

        let mut p1 = Paragraph::default();
        p1.runs
            .push(Run::control(0, InlineControl::Table(Box::new(tbl))));
        p1.runs
            .push(Run::control(0, InlineControl::Shape(Box::new(line))));
        p1.runs
            .push(Run::control(0, InlineControl::Shape(Box::new(ellipse))));

        sec.paragraphs = vec![p0, p1];

        let bytes = serialize_hwpx(&doc).expect("serialize hwpx");
        let parsed = parse_hwpx(&bytes).expect("parse hwpx");
        let psec = &parsed.sections[0];

        assert_eq!(psec.vertical_mode, VerticalTextMode::VerticalUprightLatin);
        assert_eq!(psec.column_def.count, 2);
        assert!(psec.column_def.separator_line);

        assert_eq!(psec.master_pages.len(), 1);
        assert_eq!(psec.master_pages[0].target, ApplyPageTarget::Odd);
        assert!(psec.master_pages[0].overlap);
        assert!(!psec.master_pages[0].is_extension);
        assert_eq!(
            psec.master_pages[0].paragraphs[0].plain_text(),
            "바탕쪽 홀수 페이지 워터마크"
        );

        let ls_para = psec
            .paragraphs
            .iter()
            .find(|p| !p.line_segs.is_empty())
            .expect("lineseg paragraph");
        assert_eq!(ls_para.line_segs[0].vpos, HwpUnit::new(100));
        assert_eq!(ls_para.line_segs[0].line_height, HwpUnit::new(1800));
        assert_eq!(ls_para.line_segs[0].flags, 0x20001);

        let rt_tbl = psec
            .paragraphs
            .iter()
            .flat_map(|p| p.tables())
            .next()
            .expect("table");
        assert_eq!(rt_tbl.page_break, TablePageBreak::None);
        assert_eq!(
            rt_tbl.cell(0, 0).unwrap().vertical_align,
            VerticalAlign::Top
        );
        assert_eq!(
            rt_tbl.cell(1, 0).unwrap().vertical_align,
            VerticalAlign::Bottom
        );

        let shapes: Vec<&ShapeObject> = psec
            .paragraphs
            .iter()
            .flat_map(|p| p.runs.iter())
            .filter_map(|r| match &r.control {
                Some(InlineControl::Shape(s)) => Some(s.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(shapes.len(), 2);
        assert_eq!(shapes[0].kind, ShapeKind::Line);
        assert_eq!(shapes[0].x_offset, HwpUnit::new(300));
        assert_eq!(shapes[0].y_offset, HwpUnit::new(400));
        assert_eq!(shapes[0].stroke_color, ColorRef::rgb(220, 40, 50));
        assert_eq!(shapes[0].stroke_width, HwpUnit::new(150));
        assert_eq!(
            shapes[0].points,
            vec![
                (HwpUnit::new(10), HwpUnit::new(20)),
                (HwpUnit::new(8000), HwpUnit::new(1500)),
            ]
        );
        assert_eq!(shapes[1].kind, ShapeKind::Ellipse);
        assert_eq!(shapes[1].fill_color, Some(ColorRef::rgb(254, 240, 138)));
        assert_eq!(shapes[1].stroke_color, ColorRef::rgb(10, 80, 160));
        assert!(shapes[1].treat_as_char);
    }

    #[test]
    fn hwpx_p0_errata_inverted_landscape_first_para_index_and_ratio_defaults() {
        use crate::parser::hwpx::header::parse_header_xml;
        use std::io::Read;

        for &is_landscape in &[false, true] {
            let mut doc = Document::new_blank();
            doc.sections[0].page_def.landscape = is_landscape;
            doc.sections[0].paragraphs = vec![
                Paragraph::from_text("첫 번째 문단"),
                Paragraph::from_text("두 번째 문단"),
            ];
            let hwpx_bytes = serialize_hwpx(&doc).expect("serialize hwpx");
            let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&hwpx_bytes)).unwrap();
            let sec_xml =
                crate::zip_util::read_zip_name_string(&mut archive, "Contents/section0.xml")
                    .unwrap();
            let expected_attr = if is_landscape {
                "landscape=\"NARROWLY\""
            } else {
                "landscape=\"WIDELY\""
            };
            assert!(
                sec_xml.contains(expected_attr),
                "xml missing {expected_attr}"
            );

            let parsed = parse_hwpx(&hwpx_bytes).expect("parse hwpx");
            assert_eq!(parsed.sections[0].page_def.landscape, is_landscape);
            assert_eq!(parsed.sections[0].paragraphs.len(), 2);
            assert_eq!(
                parsed.sections[0].paragraphs[0].plain_text(),
                "첫 번째 문단"
            );
            assert_eq!(
                parsed.sections[0].paragraphs[1].plain_text(),
                "두 번째 문단"
            );
        }

        let hdr_xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<hh:head xmlns:hh="http://www.hancom.co.kr/hwpml/2011/head">
  <hh:refList>
    <hh:charProperties itemCnt="2">
      <hh:charPr id="0" height="1000" textColor="#000000">
        <hh:ratio hangul="0"/>
        <hh:relSz hangul="0"/>
        <hh:strikeout shape="3D"/>
      </hh:charPr>
      <hh:charPr id="1" height="1000" textColor="#000000">
        <hh:strikeout shape="CONTINUOUS"/>
      </hh:charPr>
    </hh:charProperties>
  </hh:refList>
</hh:head>"##;
        let info = parse_header_xml(hdr_xml).expect("parse header");
        assert_eq!(info.char_shapes[0].ratio_percent, 100);
        assert_eq!(info.char_shapes[0].base_size, HwpUnit::new(1000));
        assert!(!info.char_shapes[0].strikeout);
        assert_eq!(info.char_shapes[1].ratio_percent, 100);
        assert!(info.char_shapes[1].strikeout);
    }

    #[test]
    fn hwpx_wave4a_pic_stem_sz_wrap_nested_table_outmargin_chart_and_run_stack() {
        use crate::model::{BulletDef, ChartKind, NumberingDef, TabAlign, TabDef, TabStop};
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let mut doc = Document::new_blank();
        doc.doc_info.tab_defs = vec![TabDef {
            id: 0,
            auto_tab_left: true,
            auto_tab_right: false,
            stops: vec![TabStop {
                position: HwpUnit::new(7200),
                align: TabAlign::Right,
                leader: crate::model::BorderLineKind::Dot,
            }],
        }];
        doc.doc_info.numberings = vec![NumberingDef {
            id: 1,
            start: 2,
            formats: vec!["^1.".to_string(), "(^2)".to_string()],
        }];
        doc.doc_info.bullets = vec![BulletDef {
            id: 1, glyph: '▪'
        }];

        let mut outer_tbl = Table::new_grid(10, 1, 1, HwpUnit::from_mm(120.0));
        outer_tbl.outer_margin = Margins {
            left: HwpUnit::new(141),
            right: HwpUnit::new(141),
            top: HwpUnit::new(425),
            bottom: HwpUnit::new(425),
        };
        outer_tbl.wrap_mode = TextWrapMode::Square;
        let inner_tbl = Table::new_grid(11, 1, 2, HwpUnit::from_mm(80.0));
        outer_tbl.cell_mut(0, 0).unwrap().paragraphs = vec![Paragraph::with_table(inner_tbl)];

        doc.sections[0].paragraphs = vec![Paragraph::with_table(outer_tbl)];
        let bytes = serialize_hwpx(&doc).expect("serialize hwpx");
        let rt = parse_hwpx(&bytes).expect("parse hwpx");

        assert!(rt.doc_info.tab_defs[0].auto_tab_left);
        assert_eq!(
            rt.doc_info.tab_defs[0].stops[0].position,
            HwpUnit::new(7200)
        );
        assert_eq!(rt.doc_info.tab_defs[0].stops[0].align, TabAlign::Right);
        assert_eq!(rt.doc_info.numberings[0].start, 2);
        assert_eq!(rt.doc_info.numberings[0].formats[1], "(^2)");
        assert_eq!(rt.doc_info.bullets[0].glyph, '▪');

        let rt_tbl = rt.sections[0].paragraphs[0]
            .tables()
            .next()
            .expect("outer table");
        assert_eq!(rt_tbl.outer_margin.top, HwpUnit::new(425));
        assert_eq!(rt_tbl.outer_margin.left, HwpUnit::new(141));
        assert_eq!(rt_tbl.wrap_mode, TextWrapMode::Square);
        let nested = rt_tbl.cell(0, 0).unwrap().paragraphs[0]
            .tables()
            .next()
            .expect("nested table");
        assert_eq!(nested.col_count, 2);

        let mut zip = crate::zip_util::DeterministicZipWriter::new();

        let header_xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<hh:head xmlns:hh="http://www.hancom.co.kr/hwpml/2011/head">
  <hh:refList>
    <hh:charProperties itemCnt="2">
      <hh:charPr id="0" height="1000" textColor="#000000"/>
      <hh:charPr id="1" height="3000" textColor="#000000"/>
    </hh:charProperties>
  </hh:refList>
</hh:head>"##;
        let chart_xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>매출 추이</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:ser>
          <c:tx><c:v>2026</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>Q1</c:v></c:pt><c:pt idx="1"><c:v>Q2</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"##;
        let section_xml = r##"<?xml version="1.0" encoding="UTF-8"?>
<hs:sec xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section" xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph" xmlns:hc="http://www.hancom.co.kr/hwpml/2011/core">
  <hp:p id="1" paraPrIDRef="0" styleIDRef="0">
    <hp:run charPrIDRef="1">
      <hp:ctrl>
        <hp:header applyPageType="BOTH"><hp:subList>
          <hp:p id="2"><hp:run charPrIDRef="0"><hp:t>머리말</hp:t></hp:run></hp:p>
        </hp:subList></hp:header>
      </hp:ctrl>
      <hp:t>한글<hp:fwSpace/>97<hp:hyphen/>안내</hp:t>
    </hp:run>
    <hp:run charPrIDRef="0">
      <hp:pic textWrap="SQUARE">
        <hp:orgSz width="23400" height="29588"/>
        <hp:curSz width="0" height="0"/>
        <hc:img binaryItemIDRef="hero_banner"/>
        <hp:sz width="12000" height="15000"/>
        <hp:pos treatAsChar="0"/>
        <hp:caption><hp:subList><hp:p id="99"><hp:run charPrIDRef="0"><hp:t>캡션</hp:t></hp:run></hp:p></hp:subList></hp:caption>
      </hp:pic>
      <hp:chart chartIDRef="Chart/chart1.xml">
        <hp:sz width="32250" height="18750"/>
      </hp:chart>
    </hp:run>
  </hp:p>
</hs:sec>"##;

        zip.write_deflated("Contents/header.xml", header_xml.as_bytes())
            .unwrap();
        zip.write_deflated("BinData/alpha.png", b"\x89PNG\r\n\x1a\na")
            .unwrap();
        zip.write_deflated("BinData/hero_banner.png", b"\x89PNG\r\n\x1a\nb")
            .unwrap();
        zip.write_deflated("Chart/chart1.xml", chart_xml.as_bytes())
            .unwrap();
        zip.write_deflated("Contents/section0.xml", section_xml.as_bytes())
            .unwrap();
        let zip_bytes = zip.finish().unwrap();

        let parsed = parse_hwpx(&zip_bytes).expect("parse custom hwpx");
        assert_eq!(parsed.sections[0].paragraphs.len(), 1);
        let p0 = &parsed.sections[0].paragraphs[0];
        assert_eq!(p0.runs[0].char_shape_id, 1);
        assert_eq!(p0.runs[0].text, "한글 97-안내");

        let pic = p0
            .runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::Picture(p)) => Some(p),
                _ => None,
            })
            .expect("picture");
        assert_eq!(pic.bin_item_id, 2);
        assert_eq!(pic.width, HwpUnit::new(12000));
        assert_eq!(pic.height, HwpUnit::new(15000));
        assert_eq!(pic.wrap_mode, TextWrapMode::Square);
        assert!(!pic.treat_as_char);

        let chart = p0
            .runs
            .iter()
            .find_map(|r| match &r.control {
                Some(InlineControl::Chart(c)) => Some(c.as_ref()),
                _ => None,
            })
            .expect("chart");
        assert_eq!(chart.title, "매출 추이");
        assert_eq!(chart.kind, ChartKind::Column);
        assert_eq!(chart.width, HwpUnit::new(32250));
        assert_eq!(chart.height, HwpUnit::new(18750));
        assert_eq!(chart.series.len(), 1);
        assert_eq!(chart.series[0].values, vec![10.0, 25.0]);
    }
}

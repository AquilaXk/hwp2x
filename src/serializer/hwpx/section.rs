//! Full Lossless HWPX `Contents/section*.xml` & `Contents/masterpage*.xml` Serializer.
//!
//! Enforces KS X 6101 / OWPML conformance rules:
//! - `<hp:secPr>` inside the first real `<hp:p>`'s first `<hp:run>`
//! - Inverted `landscape` (`WIDELY` = Portrait, `NARROWLY` = Landscape)
//! - `<hp:footNotePr>`, `<hp:endNotePr>`, `<hp:pageBorderFill>` (Both/Even/Odd), `<hp:lineNumberShape>`
//! - `<hp:colPr>` with unequal widths and `<hp:colLine>`
//! - `<hp:tbl>` with `<hp:outMargin>`, `<hp:inMargin>`, `repeatHeader`, `<hp:cellzoneList>`, captions, nested tables
//! - `<hp:dutmal>`, `<hp:compose>`, `<hp:fieldBegin id>`/`<hp:fieldEnd beginIDRef>`, `<hp:bookmark>`,
//!   `<hp:hiddenComment>`, `<hp:autoNum>`, `<hp:newNum>`, `<hp:pageNum>`, `<hp:pageHiding>`, `<hp:pageNumCtrl>`,
//!   track-change markers (`insertBegin`/`deleteBegin`), `markpenBegin`/`End`, and `UnknownPreservation` XML passthrough!

use crate::model::{
    ApplyPageTarget, AutoNum, AutoNumKind, BinDataItem, BorderLineStyle, CellBreakMode,
    CharOverlap, CharOverlapBorder, ColDef, ColumnDirection, DocumentLossless, EndnotePlacement,
    EndnoteShape, FieldKind, FootnotePlacement, FootnoteShape, InlineControl, LineNumberRestart,
    LineNumberShape, MasterPageTarget, NewNum, PageBinding, PageBorderBasis, PageBorderFill,
    PageDef, PageFillArea, PageHidingFlags, PageNumPos, PageNumPosition, Paragraph, ParagraphExt,
    ParameterList, ParameterValue, RichFieldControl, RichFieldKind, RichInlineControl,
    RichMasterPage, RichTable, RubyAlign, RubyPosition, RubyText, Section, SectionDef,
    TrackChangeMarkerKind, VerticalAlign, VerticalTextMode,
};
use crate::serializer::hwpx::shapes::{
    render_caption_xml, render_common_obj_children, render_legacy_chart_xml, render_legacy_emf_xml,
    render_legacy_equation_xml, render_legacy_picture_xml, render_legacy_shape_xml,
    render_legacy_textbox_xml, render_rich_shape_xml, text_wrap_xml,
};
use crate::serializer::hwpx::xml_esc;

pub(crate) struct HwpxSectionPrefix<'a> {
    pub sec: &'a Section,
    pub sec_def: Option<&'a SectionDef>,
    pub masterpage_ids: &'a [String],
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_section_xml(
    sec: &Section,
    sec_idx: usize,
    sec_def: Option<&SectionDef>,
    lossless: Option<&DocumentLossless>,
    bin_data: &[BinDataItem],
    masterpage_ids: &[String],
    charts: &mut Vec<(String, Vec<u8>)>,
    preserve_unknown: bool,
) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <hs:sec xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" \
         xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" \
         xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\">\n",
    );
    let prefix = HwpxSectionPrefix {
        sec,
        sec_def,
        masterpage_ids,
    };
    if sec.paragraphs.is_empty() {
        let empty = Paragraph::default();
        let pext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, 0)));
        render_para_xml(
            &mut x,
            &empty,
            Some(&prefix),
            pext,
            bin_data,
            charts,
            preserve_unknown,
        );
        x.push('\n');
    } else {
        for (idx, p) in sec.paragraphs.iter().enumerate() {
            let pext = lossless.and_then(|l| l.paragraph_exts.get(&(sec_idx, idx)));
            render_para_xml(
                &mut x,
                p,
                (idx == 0).then_some(&prefix),
                pext,
                bin_data,
                charts,
                preserve_unknown,
            );
            x.push('\n');
        }
    }
    if preserve_unknown && let Some(l) = lossless {
        for elem in &l.preservation.unknown_xml_elements {
            x.push_str(&elem.raw_xml);
            x.push('\n');
        }
    }
    x.push_str("</hs:sec>\n");
    x
}

pub(crate) fn render_masterpage_xml(
    mp_id: &str,
    mp: &RichMasterPage,
    bin_data: &[BinDataItem],
) -> String {
    let target = match mp.apply_to {
        MasterPageTarget::Both => "BOTH",
        MasterPageTarget::Even => "EVEN",
        MasterPageTarget::Odd => "ODD",
        MasterPageTarget::LastPage => "LAST_PAGE",
        MasterPageTarget::OptionalPage(_) => "OPTIONAL_PAGE",
    };
    let mut dummy_charts = Vec::new();
    let mut x = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <masterPage xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" \
         xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" \
         id=\"{}\" type=\"{target}\" overlap=\"{}\" pageDuplicate=\"{}\" pageFront=\"{}\">\n  <hp:subList>\n",
        xml_esc(mp_id),
        if mp.overlap { "1" } else { "0" },
        if mp.is_extension { "1" } else { "0" },
        if mp.master_front { "1" } else { "0" },
    );
    for p in &mp.paragraphs {
        render_para_xml(&mut x, p, None, None, bin_data, &mut dummy_charts, false);
        x.push('\n');
    }
    x.push_str("  </hp:subList>\n</masterPage>\n");
    x
}

fn render_section_prefix_run(
    out: &mut String,
    prefix: &HwpxSectionPrefix<'_>,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let sec = prefix.sec;
    let sd_opt = prefix.sec_def;
    let pd = &sec.page_def;
    // OWPML / KS X 6101 inverted landscape naming: WIDELY = Portrait, NARROWLY = Landscape.
    let land = PageDef::landscape_to_hwpx_str(pd.landscape);
    let gutter_type = match sd_opt.map(|s| s.page_def.binding).unwrap_or_default() {
        PageBinding::SingleSided => "LEFT_ONLY",
        PageBinding::DuplexSided => "LEFT_RIGHT",
        PageBinding::TopFlip => "TOP_BOTTOM",
    };
    let text_dir = match sec.vertical_mode {
        VerticalTextMode::Horizontal => "HORIZONTAL",
        VerticalTextMode::VerticalRotateLatin => "VERTICAL",
        VerticalTextMode::VerticalUprightLatin => "VERTICAL_UPRIGHT",
    };
    let tab_stop = sd_opt.map(|s| s.default_tab_spacing.raw()).unwrap_or(8000);
    let outline_id = sd_opt.map(|s| s.outline_numbering_id).unwrap_or(0);
    let memo_id = sd_opt.map(|s| s.memo_shape_id).unwrap_or(0);

    out.push_str(&format!(
        "<hp:run charPrIDRef=\"0\"><hp:secPr textDirection=\"{text_dir}\" spaceColumns=\"{}\" tabStop=\"{tab_stop}\" outlineShapeIDRef=\"{outline_id}\" memoShapeIDRef=\"{memo_id}\">",
        sd_opt.map(|s| s.column_spacing.raw()).unwrap_or(sec.column_def.gap.raw()),
    ));
    out.push_str(&format!(
        "<hp:pagePr landscape=\"{land}\" width=\"{}\" height=\"{}\" gutterType=\"{gutter_type}\">\
         <hp:margin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\" header=\"{}\" footer=\"{}\" gutter=\"{}\"/>\
         </hp:pagePr>",
        pd.width.raw(),
        pd.height.raw(),
        pd.margins.left.raw(),
        pd.margins.right.raw(),
        pd.margins.top.raw(),
        pd.margins.bottom.raw(),
        pd.header_margin.raw(),
        pd.footer_margin.raw(),
        pd.gutter.raw(),
    ));

    if let Some(sd) = sd_opt {
        out.push_str(&format!(
            "<hp:startNum page=\"{}\" pic=\"{}\" tbl=\"{}\" equation=\"{}\"/>",
            sd.start_numbers.page,
            sd.start_numbers.picture,
            sd.start_numbers.table,
            sd.start_numbers.equation
        ));
        let ph = &sd.page_hiding;
        out.push_str(&format!(
            "<hp:visibility hideFirstHeader=\"{}\" hideFirstFooter=\"{}\" hideFirstMasterPage=\"{}\" hideFirstPageNum=\"{}\" hideFirstEmptyLine=\"{}\" border=\"{}\" fill=\"{}\"/>",
            if ph.hide_header { "1" } else { "0" },
            if ph.hide_footer { "1" } else { "0" },
            if ph.hide_master_page { "1" } else { "0" },
            if ph.hide_page_num { "1" } else { "0" },
            if sd.has_flag(SectionDef::FLAG_HIDE_EMPTY_LINE) { "1" } else { "0" },
            if ph.hide_border { "HIDE_FIRST" } else { "SHOW_ALL" },
            if ph.hide_fill { "HIDE_FIRST" } else { "SHOW_ALL" },
        ));
        render_footnote_pr_xml(out, &sd.footnote_shape);
        render_endnote_pr_xml(out, &sd.endnote_shape);
        for pbf in &sd.page_border_fills {
            render_page_border_fill_xml(out, pbf);
        }
        if let Some(lns) = &sd.line_number_shape {
            render_line_number_shape_xml(out, lns);
        }
    }
    for mp_id in prefix.masterpage_ids {
        out.push_str(&format!("<hp:masterPage idRef=\"{}\"/>", xml_esc(mp_id)));
    }
    out.push_str("</hp:secPr>");

    // <hp:ctrl> for colPr, headers, footers
    let col = sd_opt
        .map(|s| s.col_def.clone())
        .unwrap_or_else(|| ColDef::from(sec.column_def));
    out.push_str("<hp:ctrl>");
    render_col_pr_xml(out, &col);
    out.push_str("</hp:ctrl>");

    for h in &sec.headers {
        out.push_str(&format!(
            "<hp:ctrl><hp:header applyPageType=\"{}\"><hp:subList>",
            apply_target_xml(h.target)
        ));
        for p in &h.paragraphs {
            render_para_xml(out, p, None, None, bin_data, charts, false);
        }
        out.push_str("</hp:subList></hp:header></hp:ctrl>");
    }
    for f in &sec.footers {
        out.push_str(&format!(
            "<hp:ctrl><hp:footer applyPageType=\"{}\"><hp:subList>",
            apply_target_xml(f.target)
        ));
        for p in &f.paragraphs {
            render_para_xml(out, p, None, None, bin_data, charts, false);
        }
        out.push_str("</hp:subList></hp:footer></hp:ctrl>");
    }

    out.push_str("</hp:run>");
}

fn render_footnote_pr_xml(out: &mut String, fs: &FootnoteShape) {
    let place = match fs.placement {
        FootnotePlacement::EachColumn => "EACH_COLUMN",
        FootnotePlacement::MergedColumn => "MERGED_COLUMN",
        FootnotePlacement::RightMostColumn => "RIGHT_MOST_COLUMN",
    };
    let num_rule = match fs.numbering {
        crate::model::NoteNumberingRule::Continue => "CONTINUOUS",
        crate::model::NoteNumberingRule::RestartSection => "ON_SECTION",
        crate::model::NoteNumberingRule::RestartPage => "ON_PAGE",
    };
    out.push_str(&format!(
        "<hp:footNotePr>\
         <hp:autoNumFormat type=\"{}\" userChar=\"{}\" prefixChar=\"{}\" suffixChar=\"{}\" supscript=\"{}\"/>\
         <hp:noteLine length=\"{}\" type=\"{}\" width=\"{:.2} mm\" color=\"{}\"/>\
         <hp:noteSpacing betweenNotes=\"{}\" belowLine=\"{}\" aboveLine=\"{}\"/>\
         <hp:numbering type=\"{num_rule}\" newNum=\"{}\"/>\
         <hp:placement place=\"{place}\" beneathText=\"{}\"/>\
         </hp:footNotePr>",
        fs.number_format.to_hwpx_str(),
        char_or_empty(fs.user_char),
        char_or_empty(fs.prefix_char),
        char_or_empty(fs.suffix_char),
        if fs.superscript { "1" } else { "0" },
        fs.separator_length.to_hwp5_i32(),
        fs.separator_line.style.to_hwpx_str(),
        fs.separator_line.width.to_mm(),
        fs.separator_line.color.to_css_hex(),
        fs.note_spacing.raw(),
        fs.separator_margin_bottom.raw(),
        fs.separator_margin_top.raw(),
        fs.start_number,
        if fs.beneath_text { "1" } else { "0" },
    ));
}

fn render_endnote_pr_xml(out: &mut String, es: &EndnoteShape) {
    let place = match es.placement {
        EndnotePlacement::EndOfDocument => "END_OF_DOCUMENT",
        EndnotePlacement::EndOfSection => "END_OF_SECTION",
    };
    let num_rule = match es.numbering {
        crate::model::NoteNumberingRule::Continue => "CONTINUOUS",
        crate::model::NoteNumberingRule::RestartSection => "ON_SECTION",
        crate::model::NoteNumberingRule::RestartPage => "ON_PAGE",
    };
    out.push_str(&format!(
        "<hp:endNotePr>\
         <hp:autoNumFormat type=\"{}\" userChar=\"{}\" prefixChar=\"{}\" suffixChar=\"{}\" supscript=\"{}\"/>\
         <hp:noteLine length=\"{}\" type=\"{}\" width=\"{:.2} mm\" color=\"{}\"/>\
         <hp:noteSpacing betweenNotes=\"{}\" belowLine=\"{}\" aboveLine=\"{}\"/>\
         <hp:numbering type=\"{num_rule}\" newNum=\"{}\"/>\
         <hp:placement place=\"{place}\" beneathText=\"{}\"/>\
         </hp:endNotePr>",
        es.number_format.to_hwpx_str(),
        char_or_empty(es.user_char),
        char_or_empty(es.prefix_char),
        char_or_empty(es.suffix_char),
        if es.superscript { "1" } else { "0" },
        es.separator_length.to_hwp5_i32(),
        es.separator_line.style.to_hwpx_str(),
        es.separator_line.width.to_mm(),
        es.separator_line.color.to_css_hex(),
        es.note_spacing.raw(),
        es.separator_margin_bottom.raw(),
        es.separator_margin_top.raw(),
        es.start_number,
        if es.beneath_text { "1" } else { "0" },
    ));
}

fn render_page_border_fill_xml(out: &mut String, pbf: &PageBorderFill) {
    let basis = match pbf.basis {
        PageBorderBasis::BodyBased => "CONTENT",
        PageBorderBasis::PaperBased => "PAPER",
    };
    let fill_area = match pbf.fill_area {
        PageFillArea::Paper => "PAPER",
        PageFillArea::Page => "PAGE",
        PageFillArea::Content => "CONTENT",
    };
    out.push_str(&format!(
        "<hp:pageBorderFill type=\"{}\" borderFillIDRef=\"{}\" textBorder=\"{basis}\" headerInside=\"{}\" footerInside=\"{}\" fillArea=\"{fill_area}\">\
         <hp:offset left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>\
         </hp:pageBorderFill>",
        apply_target_xml(pbf.apply_to),
        pbf.border_fill_id,
        if pbf.header_inside { "1" } else { "0" },
        if pbf.footer_inside { "1" } else { "0" },
        pbf.offsets.left.raw(),
        pbf.offsets.right.raw(),
        pbf.offsets.top.raw(),
        pbf.offsets.bottom.raw(),
    ));
}

fn render_line_number_shape_xml(out: &mut String, lns: &LineNumberShape) {
    let restart = match lns.restart_type {
        LineNumberRestart::None => "0",
        LineNumberRestart::RestartPage => "1",
        LineNumberRestart::RestartSection => "2",
        LineNumberRestart::Continuous => "3",
    };
    out.push_str(&format!(
        "<hp:lineNumberShape restartType=\"{restart}\" countBy=\"{}\" distance=\"{}\" startNumber=\"{}\"/>",
        lns.count_by,
        lns.distance.raw(),
        lns.start_number
    ));
}

fn render_col_pr_xml(out: &mut String, col: &ColDef) {
    let layout = match col.direction {
        ColumnDirection::LeftToRight => "LEFT",
        ColumnDirection::RightToLeft => "RIGHT",
        ColumnDirection::Mirror => "MIRROR",
    };
    let has_line = !matches!(col.separator_line.style, BorderLineStyle::None);
    let has_unequal = !col.same_width && !col.widths.is_empty();
    if !has_line && !has_unequal {
        out.push_str(&format!(
            "<hp:colPr id=\"\" type=\"{}\" layout=\"{layout}\" colCount=\"{}\" sameSz=\"{}\" sameGap=\"{}\"/>",
            col.column_type.to_hwpx_str(),
            col.count.max(1),
            if col.same_width { "1" } else { "0" },
            col.gap.raw(),
        ));
    } else {
        out.push_str(&format!(
            "<hp:colPr id=\"\" type=\"{}\" layout=\"{layout}\" colCount=\"{}\" sameSz=\"{}\" sameGap=\"{}\">",
            col.column_type.to_hwpx_str(),
            col.count.max(1),
            if col.same_width { "1" } else { "0" },
            col.gap.raw(),
        ));
        if has_unequal {
            for (i, w) in col.widths.iter().enumerate() {
                let g = col.gaps.get(i).copied().unwrap_or(col.gap);
                out.push_str(&format!(
                    "<hp:colSz width=\"{}\" gap=\"{}\"/>",
                    w.raw(),
                    g.raw()
                ));
            }
        }
        if has_line {
            out.push_str(&format!(
                "<hp:colLine type=\"{}\" width=\"{:.2} mm\" color=\"{}\"/>",
                col.separator_line.style.to_hwpx_str(),
                col.separator_line.width.to_mm(),
                col.separator_line.color.to_css_hex()
            ));
        }
        out.push_str("</hp:colPr>");
    }
}

pub(crate) fn render_para_xml(
    out: &mut String,
    p: &Paragraph,
    section_prefix: Option<&HwpxSectionPrefix<'_>>,
    para_ext: Option<&ParagraphExt>,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
    preserve_unknown: bool,
) {
    let mut extra_attrs = String::new();
    if preserve_unknown && let Some(ext) = para_ext {
        for (k, v) in &ext.preservation.unknown_xml_attrs {
            extra_attrs.push_str(&format!(" {}=\"{}\"", xml_esc(k), xml_esc(v)));
        }
    }
    let merged = para_ext.map(|e| e.is_merged_by_track).unwrap_or(0);
    out.push_str(&format!(
        "  <hp:p id=\"{}\" paraPrIDRef=\"{}\" styleIDRef=\"{}\" pageBreak=\"{}\" columnBreak=\"{}\" merged=\"{merged}\"{extra_attrs}>",
        p.id,
        p.para_shape_id,
        p.style_id,
        if p.page_break { "1" } else { "0" },
        if p.column_break { "1" } else { "0" }
    ));

    if let Some(prefix) = section_prefix {
        render_section_prefix_run(out, prefix, bin_data, charts);
    }

    let mut next_field_id = 1u32;
    let rich_controls_slice: &[RichInlineControl] = para_ext
        .map(|ext| ext.rich_controls.as_slice())
        .unwrap_or(&[]);
    let mut consumed_rich = vec![false; rich_controls_slice.len()];

    let consume_rich =
        |consumed: &mut [bool], pred: &dyn Fn(&RichInlineControl) -> bool| -> Option<usize> {
            for (idx, rc) in rich_controls_slice.iter().enumerate() {
                if !consumed[idx] && pred(rc) {
                    consumed[idx] = true;
                    return Some(idx);
                }
            }
            None
        };

    for run in &p.runs {
        out.push_str(&format!("<hp:run charPrIDRef=\"{}\">", run.char_shape_id));
        if !run.text.is_empty() {
            out.push_str("<hp:t>");
            out.push_str(&xml_esc(&run.text));
            out.push_str("</hp:t>");
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    if let Some(idx) = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(rc, RichInlineControl::Table(_))
                    }) && let RichInlineControl::Table(rt) = &rich_controls_slice[idx]
                    {
                        render_rich_table_xml(out, rt, bin_data, charts);
                    } else {
                        let rich = RichTable::from(tbl.as_ref());
                        render_rich_table_xml(out, &rich, bin_data, charts);
                    }
                }
                InlineControl::Equation(eq) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(sh)
                                if matches!(sh.geometry, crate::model::DrawingGeometry::Equation(_))
                        )
                    });
                    render_legacy_equation_xml(out, eq);
                }
                InlineControl::Field(f) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Field(_)
                                | RichInlineControl::Hyperlink(_)
                                | RichInlineControl::Bookmark(_)
                        )
                    });
                    let fid = next_field_id;
                    next_field_id += 1;
                    let ftype = match &f.kind {
                        FieldKind::ClickHere => "CLICK_HERE",
                        FieldKind::Hyperlink => "HYPERLINK",
                        FieldKind::Bookmark => "BOOKMARK",
                        FieldKind::Formula => "FORMULA",
                        FieldKind::Date => "DATE",
                        FieldKind::PageNum => "PAGE_NUM",
                        FieldKind::Unknown(s) => s.as_str(),
                    };
                    out.push_str(&format!(
                        "<hp:ctrl><hp:fieldBegin id=\"{fid}\" type=\"{}\" name=\"{}\" editable=\"1\" dirty=\"{}\" fieldid=\"{fid}\">",
                        xml_esc(ftype),
                        xml_esc(&f.name),
                        if f.text.is_empty() { "0" } else { "1" }
                    ));
                    if !f.command.is_empty() || !f.instruction.is_empty() {
                        out.push_str("<hp:parameters cnt=\"2\" name=\"\">");
                        if !f.command.is_empty() {
                            out.push_str(&format!(
                                "<hp:stringParam name=\"Command\">{}</hp:stringParam>",
                                xml_esc(&f.command)
                            ));
                        }
                        if !f.instruction.is_empty() {
                            out.push_str(&format!(
                                "<hp:stringParam name=\"Direction\">{}</hp:stringParam>",
                                xml_esc(&f.instruction)
                            ));
                        }
                        out.push_str("</hp:parameters>");
                    }
                    out.push_str(&format!(
                        "</hp:fieldBegin></hp:ctrl><hp:t>{}</hp:t><hp:ctrl><hp:fieldEnd beginIDRef=\"{fid}\" fieldid=\"{fid}\"/></hp:ctrl>",
                        xml_esc(&f.text)
                    ));
                }
                InlineControl::Picture(pic) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(sh)
                                if matches!(sh.geometry, crate::model::DrawingGeometry::Picture(_))
                        )
                    });
                    render_legacy_picture_xml(out, pic, bin_data);
                }
                InlineControl::Emf(emf) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(sh)
                                if matches!(
                                    sh.geometry,
                                    crate::model::DrawingGeometry::Picture(_)
                                        | crate::model::DrawingGeometry::Ole(_)
                                )
                        )
                    });
                    render_legacy_emf_xml(out, emf, bin_data);
                }
                InlineControl::TextBox(tb) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(sh)
                                if matches!(sh.geometry, crate::model::DrawingGeometry::Rect(_))
                        )
                    });
                    render_legacy_textbox_xml(out, tb, bin_data, charts);
                }
                InlineControl::Shape(sh) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(rsh)
                                if matches!(
                                    rsh.geometry,
                                    crate::model::DrawingGeometry::Line(_)
                                        | crate::model::DrawingGeometry::Rect(_)
                                        | crate::model::DrawingGeometry::Ellipse(_)
                                        | crate::model::DrawingGeometry::Arc(_)
                                        | crate::model::DrawingGeometry::Polygon(_)
                                        | crate::model::DrawingGeometry::Curve(_)
                                        | crate::model::DrawingGeometry::ConnectLine(_)
                                        | crate::model::DrawingGeometry::Container(_)
                                        | crate::model::DrawingGeometry::TextArt(_)
                                )
                        )
                    });
                    render_legacy_shape_xml(out, sh, bin_data, charts);
                }
                InlineControl::Chart(ch) => {
                    let _ = consume_rich(&mut consumed_rich, &|rc| {
                        matches!(
                            rc,
                            RichInlineControl::Shape(sh)
                                if matches!(sh.geometry, crate::model::DrawingGeometry::Chart(_))
                        )
                    });
                    render_legacy_chart_xml(out, ch, bin_data, charts);
                }
                InlineControl::Footnote(fn_obj) => {
                    let tag = if fn_obj.is_endnote {
                        "endNote"
                    } else {
                        "footNote"
                    };
                    out.push_str(&format!(
                        "<hp:ctrl><hp:{tag} number=\"{}\"><hp:subList>",
                        fn_obj.number
                    ));
                    for cp in &fn_obj.paragraphs {
                        render_para_xml(out, cp, None, None, bin_data, charts, false);
                    }
                    out.push_str(&format!("</hp:subList></hp:{tag}></hp:ctrl>"));
                }
                InlineControl::Tab => out.push_str("<hp:t><hp:tab/></hp:t>"),
                InlineControl::LineBreak => out.push_str("<hp:t><hp:lineBreak/></hp:t>"),
                InlineControl::PageBreak | InlineControl::ColumnBreak => {}
            }
        }
        out.push_str("</hp:run>");
    }

    // Lossless ParagraphExt rich controls (unconsumed only), track-change markers, markpen, title marks, unknown XML
    if let Some(ext) = para_ext {
        let has_unconsumed_rich = consumed_rich.iter().any(|&used| !used);
        if has_unconsumed_rich
            || !ext.track_change_markers.is_empty()
            || !ext.markpen_marks.is_empty()
            || !ext.title_marks.is_empty()
        {
            out.push_str("<hp:run charPrIDRef=\"0\">");
            for tm in &ext.title_marks {
                out.push_str(&format!(
                    "<hp:t><hp:titleMark ignore=\"{}\"/></hp:t>",
                    if tm.ignore { "1" } else { "0" }
                ));
            }
            for mp in &ext.markpen_marks {
                out.push_str(&format!(
                    "<hp:t><hp:markpenBegin color=\"{}\"/><hp:markpenEnd/></hp:t>",
                    mp.color.to_css_hex()
                ));
            }
            for tcm in &ext.track_change_markers {
                let tag = match tcm.kind {
                    TrackChangeMarkerKind::InsertBegin => "insertBegin",
                    TrackChangeMarkerKind::InsertEnd => "insertEnd",
                    TrackChangeMarkerKind::DeleteBegin => "deleteBegin",
                    TrackChangeMarkerKind::DeleteEnd => "deleteEnd",
                };
                out.push_str(&format!(
                    "<hp:t><hp:{tag} TcId=\"{}\" paraend=\"{}\"/></hp:t>",
                    tcm.tc_id,
                    if tcm.para_end { "1" } else { "0" }
                ));
            }
            for (idx, rc) in ext.rich_controls.iter().enumerate() {
                if !consumed_rich[idx] {
                    render_rich_inline_control_xml(out, rc, bin_data, charts, &mut next_field_id);
                }
            }
            out.push_str("</hp:run>");
        }
        if preserve_unknown {
            for elem in &ext.preservation.unknown_xml_elements {
                out.push_str(&elem.raw_xml);
            }
        }
    }

    if !p.line_segs.is_empty() {
        out.push_str("<hp:linesegarray>");
        for seg in &p.line_segs {
            out.push_str(&format!(
                "<hp:lineseg textpos=\"{}\" vertpos=\"{}\" vertsize=\"{}\" textheight=\"{}\" baseline=\"{}\" spacing=\"{}\" horzpos=\"{}\" horzsize=\"{}\" flags=\"{}\"/>",
                seg.text_start_pos,
                seg.vpos.raw(),
                seg.line_height.raw(),
                seg.text_height.raw(),
                seg.baseline_distance.raw(),
                seg.line_spacing.raw(),
                seg.column_start_x.raw(),
                seg.segment_width.raw(),
                seg.flags
            ));
        }
        out.push_str("</hp:linesegarray>");
    }
    out.push_str("</hp:p>");
}

fn render_rich_table_xml(
    out: &mut String,
    tbl: &RichTable,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let pb = match tbl.break_mode {
        CellBreakMode::None => "NONE",
        CellBreakMode::CellBreak => "CELL",
        CellBreakMode::RowBreak => "TABLE",
    };
    out.push_str(&format!(
        "<hp:tbl id=\"{}\" zOrder=\"{}\" rowCnt=\"{}\" colCnt=\"{}\" cellSpacing=\"{}\" borderFillIDRef=\"{}\" pageBreak=\"{pb}\" repeatHeader=\"{}\" textWrap=\"{}\">",
        tbl.id,
        tbl.common.z_order,
        tbl.row_count,
        tbl.col_count,
        tbl.cell_spacing.raw(),
        tbl.border_fill_id,
        if tbl.repeat_header { "1" } else { "0" },
        text_wrap_xml(tbl.common.text_wrap),
    ));
    let mut common = tbl.common.clone();
    common.out_margin = tbl.outer_margin;
    render_common_obj_children(out, &common, bin_data, charts);
    out.push_str(&format!(
        "<hp:inMargin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>",
        tbl.inner_margin.left.raw(),
        tbl.inner_margin.right.raw(),
        tbl.inner_margin.top.raw(),
        tbl.inner_margin.bottom.raw(),
    ));
    if let Some(cap) = &tbl.caption
        && tbl.common.caption.is_none()
    {
        render_caption_xml(out, cap, bin_data, charts);
    }
    if !tbl.zones.is_empty() {
        out.push_str("<hp:cellzoneList>");
        for z in &tbl.zones {
            out.push_str(&format!(
                "<hp:cellzone startRowAddr=\"{}\" startColAddr=\"{}\" endRowAddr=\"{}\" endColAddr=\"{}\" borderFillIDRef=\"{}\"/>",
                z.start_row, z.start_col, z.end_row, z.end_col, z.border_fill_id
            ));
        }
        out.push_str("</hp:cellzoneList>");
    }
    for row in &tbl.rows {
        out.push_str("<hp:tr>");
        for rcell in row {
            let cell = &rcell.cell;
            let formula_attr = cell
                .formula
                .as_deref()
                .map(|f| format!(" formula=\"{}\"", xml_esc(f)))
                .unwrap_or_default();
            let name_attr = rcell
                .field_name
                .as_deref()
                .map(|n| format!(" name=\"{}\"", xml_esc(n)))
                .unwrap_or_default();
            let va = match cell.vertical_align {
                VerticalAlign::Top => "TOP",
                VerticalAlign::Center => "CENTER",
                VerticalAlign::Bottom => "BOTTOM",
            };
            out.push_str(&format!(
                "<hp:tc{name_attr} header=\"{}\" hasMargin=\"{}\" protect=\"{}\" editable=\"{}\" dirty=\"{}\" borderFillIDRef=\"{}\"{formula_attr}>\
                 <hp:cellAddr colAddr=\"{}\" rowAddr=\"{}\"/>\
                 <hp:cellSpan colSpan=\"{}\" rowSpan=\"{}\"/>\
                 <hp:cellSz width=\"{}\" height=\"{}\"/>\
                 <hp:cellMargin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>\
                 <hp:subList vertAlign=\"{va}\">",
                if cell.is_header { "1" } else { "0" },
                if rcell.apply_inner_margin { "1" } else { "0" },
                if rcell.protect { "1" } else { "0" },
                if rcell.editable { "1" } else { "0" },
                if rcell.dirty { "1" } else { "0" },
                cell.border_fill_id,
                cell.col,
                cell.row,
                cell.col_span,
                cell.row_span,
                cell.width.raw(),
                cell.height.raw(),
                cell.margin.left.raw(),
                cell.margin.right.raw(),
                cell.margin.top.raw(),
                cell.margin.bottom.raw(),
            ));
            for cp in &cell.paragraphs {
                render_para_xml(out, cp, None, None, bin_data, charts, false);
            }
            out.push_str("</hp:subList></hp:tc>");
        }
        out.push_str("</hp:tr>");
    }
    out.push_str("</hp:tbl>");
}

fn render_rich_inline_control_xml(
    out: &mut String,
    rc: &RichInlineControl,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
    next_field_id: &mut u32,
) {
    match rc {
        RichInlineControl::Table(rt) => render_rich_table_xml(out, rt, bin_data, charts),
        RichInlineControl::Shape(sh) => render_rich_shape_xml(out, sh, bin_data, charts),
        RichInlineControl::Field(f) => {
            render_rich_field_xml(out, f, bin_data, charts, next_field_id);
        }
        RichInlineControl::Ruby(ruby) => render_dutmal_xml(out, ruby),
        RichInlineControl::CharOverlap(co) => render_compose_xml(out, co),
        RichInlineControl::AutoNum(an) => render_auto_num_xml(out, an),
        RichInlineControl::NewNum(nn) => render_new_num_xml(out, nn),
        RichInlineControl::PageNumPos(pnp) => render_page_num_xml(out, pnp),
        RichInlineControl::PageNumCtrl(pnc) => {
            out.push_str(&format!(
                "<hp:ctrl><hp:pageNumCtrl pageStartsOn=\"{}\"/></hp:ctrl>",
                apply_target_xml(pnc.page_starts_on)
            ));
        }
        RichInlineControl::PageHiding(ph) => render_page_hiding_xml(out, ph),
        RichInlineControl::ColumnDef(cd) => {
            out.push_str("<hp:ctrl>");
            render_col_pr_xml(out, cd);
            out.push_str("</hp:ctrl>");
        }
        RichInlineControl::HeaderFooter(hf) => {
            let tag = if hf.is_footer { "footer" } else { "header" };
            out.push_str(&format!(
                "<hp:ctrl><hp:{tag} applyPageType=\"{}\"><hp:subList>",
                apply_target_xml(hf.apply_to)
            ));
            for p in &hf.paragraphs {
                render_para_xml(out, p, None, None, bin_data, charts, false);
            }
            out.push_str(&format!("</hp:subList></hp:{tag}></hp:ctrl>"));
        }
        RichInlineControl::HiddenComment(hc) => {
            out.push_str("<hp:ctrl><hp:hiddenComment><hp:subList>");
            for p in &hc.paragraphs {
                render_para_xml(out, p, None, None, bin_data, charts, false);
            }
            out.push_str("</hp:subList></hp:hiddenComment></hp:ctrl>");
        }
        RichInlineControl::Memo(memo) => {
            let fid = *next_field_id;
            *next_field_id += 1;
            out.push_str(&format!(
                "<hp:ctrl><hp:fieldBegin id=\"{fid}\" type=\"MEMO\" name=\"{}\" editable=\"1\" dirty=\"1\" fieldid=\"{fid}\"><hp:subList>",
                xml_esc(&memo.author)
            ));
            for p in &memo.paragraphs {
                render_para_xml(out, p, None, None, bin_data, charts, false);
            }
            out.push_str(&format!(
                "</hp:subList></hp:fieldBegin></hp:ctrl><hp:ctrl><hp:fieldEnd beginIDRef=\"{fid}\" fieldid=\"{fid}\"/></hp:ctrl>"
            ));
        }
        RichInlineControl::Bookmark(bm) => {
            out.push_str(&format!(
                "<hp:ctrl><hp:bookmark name=\"{}\"/></hp:ctrl>",
                xml_esc(&bm.name)
            ));
        }
        RichInlineControl::Hyperlink(hl) => {
            let fid = *next_field_id;
            *next_field_id += 1;
            out.push_str(&format!(
                "<hp:ctrl><hp:fieldBegin id=\"{fid}\" type=\"HYPERLINK\" name=\"\" editable=\"0\" dirty=\"1\" fieldid=\"{fid}\">\
                 <hp:parameters cnt=\"1\" name=\"\"><hp:stringParam name=\"Command\">{};1;0;0;</hp:stringParam></hp:parameters>\
                 </hp:fieldBegin></hp:ctrl><hp:t>{}</hp:t><hp:ctrl><hp:fieldEnd beginIDRef=\"{fid}\" fieldid=\"{fid}\"/></hp:ctrl>",
                xml_esc(&hl.url),
                xml_esc(&hl.text)
            ));
        }
        RichInlineControl::IndexMark(im) => {
            out.push_str(&format!(
                "<hp:ctrl><hp:indexmark><hp:firstKey>{}</hp:firstKey><hp:secondKey>{}</hp:secondKey></hp:indexmark></hp:ctrl>",
                xml_esc(&im.first_key),
                xml_esc(&im.second_key)
            ));
        }
        RichInlineControl::Unknown(unk) => {
            if let Some(raw) = &unk.raw_xml {
                out.push_str(raw);
            }
        }
    }
}

fn render_rich_field_xml(
    out: &mut String,
    f: &RichFieldControl,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
    next_field_id: &mut u32,
) {
    let fid = if f.field_id > 0 {
        f.field_id
    } else {
        let id = *next_field_id;
        *next_field_id += 1;
        id
    };
    let ftype = match &f.kind {
        RichFieldKind::ClickHere => "CLICK_HERE",
        RichFieldKind::Hyperlink => "HYPERLINK",
        RichFieldKind::Bookmark => "BOOKMARK",
        RichFieldKind::Date => "DATE",
        RichFieldKind::DocDate => "DOC_DATE",
        RichFieldKind::Path => "PATH",
        RichFieldKind::MailMerge => "MAILMERGE",
        RichFieldKind::CrossRef => "CROSSREF",
        RichFieldKind::Formula => "FORMULA",
        RichFieldKind::Summary => "SUMMARY",
        RichFieldKind::UserInfo => "USER_INFO",
        RichFieldKind::Memo => "MEMO",
        RichFieldKind::PrivateInfoSecurity => "PRIVATE_INFO_SECURITY",
        RichFieldKind::TableOfContents => "TABLE_OF_CONTENTS",
        RichFieldKind::Bibliography => "BIBLIOGRAPHY",
        RichFieldKind::Index => "INDEX",
        RichFieldKind::PageNum => "PAGE_NUM",
        RichFieldKind::ProofreadDelete => "PROOFREAD_DELETE",
        RichFieldKind::ProofreadSimpleChange => "PROOFREAD_CHANGE",
        RichFieldKind::Unknown(s) => s.as_str(),
    };
    out.push_str(&format!(
        "<hp:ctrl><hp:fieldBegin id=\"{fid}\" type=\"{}\" name=\"{}\" editable=\"{}\" dirty=\"{}\" fieldid=\"{fid}\">",
        xml_esc(ftype),
        xml_esc(&f.name),
        if f.editable { "1" } else { "0" },
        if f.dirty { "1" } else { "0" },
    ));
    if let Some(raw_params) = &f.raw_parameters_xml {
        out.push_str(raw_params);
    } else if !f.parameters.items.is_empty() {
        render_parameters_xml(out, &f.parameters);
    }
    if !f.memo_paragraphs.is_empty() {
        out.push_str("<hp:subList>");
        for p in &f.memo_paragraphs {
            render_para_xml(out, p, None, None, bin_data, charts, false);
        }
        out.push_str("</hp:subList>");
    }
    out.push_str(&format!(
        "</hp:fieldBegin></hp:ctrl><hp:t>{}</hp:t><hp:ctrl><hp:fieldEnd beginIDRef=\"{fid}\" fieldid=\"{fid}\"/></hp:ctrl>",
        xml_esc(&f.text)
    ));
}

fn render_parameters_xml(out: &mut String, params: &ParameterList) {
    out.push_str(&format!(
        "<hp:parameters cnt=\"{}\" name=\"\">",
        params.items.len()
    ));
    for item in &params.items {
        let name = item.name.as_deref().unwrap_or("");
        match &item.value {
            ParameterValue::BStr(s) => out.push_str(&format!(
                "<hp:stringParam name=\"{}\">{}</hp:stringParam>",
                xml_esc(name),
                xml_esc(s)
            )),
            ParameterValue::Int8(v) => out.push_str(&format!(
                "<hp:integerParam name=\"{}\">{v}</hp:integerParam>",
                xml_esc(name)
            )),
            ParameterValue::Int16(v) => out.push_str(&format!(
                "<hp:integerParam name=\"{}\">{v}</hp:integerParam>",
                xml_esc(name)
            )),
            ParameterValue::Int32(v) => out.push_str(&format!(
                "<hp:integerParam name=\"{}\">{v}</hp:integerParam>",
                xml_esc(name)
            )),
            ParameterValue::UInt8(v) => out.push_str(&format!(
                "<hp:unsignedIntegerParam name=\"{}\">{v}</hp:unsignedIntegerParam>",
                xml_esc(name)
            )),
            ParameterValue::UInt16(v) => out.push_str(&format!(
                "<hp:unsignedIntegerParam name=\"{}\">{v}</hp:unsignedIntegerParam>",
                xml_esc(name)
            )),
            ParameterValue::UInt32(v) => out.push_str(&format!(
                "<hp:unsignedIntegerParam name=\"{}\">{v}</hp:unsignedIntegerParam>",
                xml_esc(name)
            )),
            ParameterValue::Bool(b) => out.push_str(&format!(
                "<hp:booleanParam name=\"{}\">{}</hp:booleanParam>",
                xml_esc(name),
                if *b { "1" } else { "0" }
            )),
            _ => {}
        }
    }
    out.push_str("</hp:parameters>");
}

fn render_dutmal_xml(out: &mut String, ruby: &RubyText) {
    let pos = match ruby.pos_type {
        RubyPosition::Top => "TOP",
        RubyPosition::Bottom => "BOTTOM",
        RubyPosition::Center => "CENTER",
    };
    let align = match ruby.align {
        RubyAlign::Justify => "JUSTIFY",
        RubyAlign::Left => "LEFT",
        RubyAlign::Right => "RIGHT",
        RubyAlign::Center => "CENTER",
        RubyAlign::Distribute => "DISTRIBUTE",
        RubyAlign::Divide => "DISTRIBUTE_SPACE",
    };
    let style_attr = ruby
        .style_id_ref
        .map(|id| format!(" styleIDRef=\"{id}\""))
        .unwrap_or_default();
    out.push_str(&format!(
        "<hp:dutmal posType=\"{pos}\" szRatio=\"{}\" option=\"{}\" align=\"{align}\"{style_attr}>\
         <hp:mainText>{}</hp:mainText><hp:subText>{}</hp:subText></hp:dutmal>",
        ruby.sz_ratio,
        ruby.option,
        xml_esc(&ruby.main_text),
        xml_esc(&ruby.ruby_text)
    ));
}

fn render_compose_xml(out: &mut String, co: &CharOverlap) {
    let bt = match co.border_type {
        CharOverlapBorder::None => "NONE",
        CharOverlapBorder::Circle => "CIRCLE",
        CharOverlapBorder::Square => "SQUARE",
        CharOverlapBorder::Triangle => "TRIANGLE",
        CharOverlapBorder::Diamond => "DIAMOND",
        CharOverlapBorder::InverseTriangle => "INVERSE_TRIANGLE",
        CharOverlapBorder::Pentagon => "PENTAGON",
        CharOverlapBorder::Hexagon => "HEXAGON",
    };
    out.push_str(&format!(
        "<hp:compose circleType=\"{bt}\" charSz=\"{}\" composeText=\"{}\"/>",
        co.inner_char_size,
        xml_esc(&co.chars)
    ));
}

fn auto_num_kind_xml(k: AutoNumKind) -> &'static str {
    match k {
        AutoNumKind::Page => "PAGE",
        AutoNumKind::Footnote => "FOOTNOTE",
        AutoNumKind::Endnote => "ENDNOTE",
        AutoNumKind::Picture => "PICTURE",
        AutoNumKind::Table => "TABLE",
        AutoNumKind::Equation => "EQUATION",
        AutoNumKind::TotalPage => "TOTAL_PAGE",
    }
}

fn render_auto_num_xml(out: &mut String, an: &AutoNum) {
    out.push_str(&format!(
        "<hp:ctrl><hp:autoNum num=\"{}\" numType=\"{}\">\
         <hp:autoNumFormat type=\"{}\" userChar=\"{}\" prefixChar=\"{}\" suffixChar=\"{}\" supscript=\"{}\"/>\
         </hp:autoNum></hp:ctrl>",
        an.assigned_number,
        auto_num_kind_xml(an.kind),
        an.format.to_hwpx_str(),
        an.user_symbol.map(char_or_empty).unwrap_or_default(),
        xml_esc(&an.prefix),
        xml_esc(&an.suffix),
        if an.superscript { "1" } else { "0" }
    ));
}

fn render_new_num_xml(out: &mut String, nn: &NewNum) {
    out.push_str(&format!(
        "<hp:ctrl><hp:newNum num=\"{}\" numType=\"{}\"/></hp:ctrl>",
        nn.number,
        auto_num_kind_xml(nn.kind)
    ));
}

fn render_page_num_xml(out: &mut String, pnp: &PageNumPos) {
    let pos = match pnp.position {
        PageNumPosition::None => "NONE",
        PageNumPosition::TopLeft => "TOP_LEFT",
        PageNumPosition::TopCenter => "TOP_CENTER",
        PageNumPosition::TopRight => "TOP_RIGHT",
        PageNumPosition::BottomLeft => "BOTTOM_LEFT",
        PageNumPosition::BottomCenter => "BOTTOM_CENTER",
        PageNumPosition::BottomRight => "BOTTOM_RIGHT",
        PageNumPosition::OutsideTop => "OUTSIDE_TOP",
        PageNumPosition::OutsideBottom => "OUTSIDE_BOTTOM",
        PageNumPosition::InsideTop => "INSIDE_TOP",
        PageNumPosition::InsideBottom => "INSIDE_BOTTOM",
    };
    let side = pnp.side_char.map(char_or_empty).unwrap_or_else(|| {
        if pnp.dash {
            "-".to_string()
        } else {
            String::new()
        }
    });
    out.push_str(&format!(
        "<hp:ctrl><hp:pageNum pos=\"{pos}\" formatType=\"{}\" sideChar=\"{}\"/></hp:ctrl>",
        pnp.format.to_hwpx_str(),
        xml_esc(&side)
    ));
}

fn render_page_hiding_xml(out: &mut String, ph: &PageHidingFlags) {
    out.push_str(&format!(
        "<hp:ctrl><hp:pageHiding hideHeader=\"{}\" hideFooter=\"{}\" hideMasterPage=\"{}\" hideBorder=\"{}\" hideFill=\"{}\" hidePageNum=\"{}\"/></hp:ctrl>",
        if ph.hide_header { "1" } else { "0" },
        if ph.hide_footer { "1" } else { "0" },
        if ph.hide_master_page { "1" } else { "0" },
        if ph.hide_border { "1" } else { "0" },
        if ph.hide_fill { "1" } else { "0" },
        if ph.hide_page_num { "1" } else { "0" },
    ));
}

fn apply_target_xml(t: ApplyPageTarget) -> &'static str {
    match t {
        ApplyPageTarget::Both => "BOTH",
        ApplyPageTarget::Even => "EVEN",
        ApplyPageTarget::Odd => "ODD",
    }
}

fn char_or_empty(c: char) -> String {
    if c == '\0' {
        String::new()
    } else {
        xml_esc(&c.to_string())
    }
}

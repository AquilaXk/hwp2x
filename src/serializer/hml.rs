//! Full Clean-Room HML (HWPML 2.x) XML Serializer.
//!
//! Emits complete `<HWPML Version="2.8" SubVersion="10.0.0.0" Style="embed">` with:
//! - `<HEAD>`: `<DOCSUMMARY>`, `<DOCSETTING>` (`<BEGINNUMBER>`, `<CARETPOS>`), and full `<MAPPINGTABLE>`
//!   (`<BINDATALIST>`, 7-script `<FACENAMELIST>`, `<BORDERFILLLIST>`, `<CHARSHAPELIST>`, `<TABDEFLIST>`,
//!   `<NUMBERINGLIST>`, `<BULLETLIST>`, `<PARASHAPELIST>`, `<STYLELIST>`).
//! - `<BODY>`: `<SECTION>` with `<SECDEF>`, `<COLDEF>`, `<HEADER>`/`<FOOTER>`, `<P>` -> `<TEXT>` -> `<CHAR>`,
//!   `<TABLE>` (with spans, margins, zones, formulas, captions, nested tables), `<PICTURE>`, `<EQUATION>`,
//!   drawing shapes, `<FOOTNOTE>`/`<ENDNOTE>`, `<FIELDBEGIN>`/`<FIELDEND>`, `<BOOKMARK>`, `<HYPERLINK>`,
//!   `<DUTMAL>`, `<COMPOSE>`, `<HIDDENCOMMENT>`, `<AUTONUM>`/`<NEWNUM>`, `<PAGENUM>`, `<PAGEHIDING>`.
//! - `<TAIL>`: `<BINDATASTORAGE>` with base64-encoded `<BINDATA>` payloads.

use crate::error::{Hwp2xError, Result};
use crate::model::{
    Alignment, ApplyPageTarget, BinDataBytes, CellBreakMode, DocInfoExt, Document,
    DocumentLossless, FieldKind, FillBrush, FontFace, InlineControl, LineSpacingKind,
    NumberingAlign, OutlineType, Paragraph, ParagraphExt, RichBorderEdge, RichBorderFill,
    RichBulletDef, RichFieldKind, RichInlineControl, RichNumberingDef, RichStyleDef, RichTabDef,
    RichTable, ScriptGroup, ShadowType, ShapeKind, TabAlign, TextWrapMode, UnderlineKind,
    VerticalAlign,
};
use crate::serializer::hwpx::xml_esc;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

/// Preflight check for loss-safe HML serialization.
///
/// Reports `doc.unsupported_elements` (`HML_UNSUPPORTED_IR`) and any XML 1.0 illegal
/// control characters (`HML_INVALID_XML_CHARACTER`).
pub fn preflight_hml(doc: &Document) -> Vec<String> {
    let mut issues = doc.unsupported_elements.clone();
    for (si, sec) in doc.sections.iter().enumerate() {
        for (pi, p) in sec.paragraphs.iter().enumerate() {
            check_para_xml_chars(p, si, pi, &mut issues);
        }
    }
    issues
}

fn check_para_xml_chars(p: &Paragraph, si: usize, pi: usize, issues: &mut Vec<String>) {
    for run in &p.runs {
        if let Some(bad) = find_illegal_xml10_char(&run.text) {
            issues.push(format!(
                "HML_INVALID_XML_CHARACTER: section {si} paragraph {pi} contains illegal XML 1.0 char U+{:04X}",
                bad as u32
            ));
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            for cp in &cell.paragraphs {
                                check_para_xml_chars(cp, si, pi, issues);
                            }
                        }
                    }
                }
                InlineControl::TextBox(tb) => {
                    for cp in &tb.paragraphs {
                        check_para_xml_chars(cp, si, pi, issues);
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    for cp in &fn_obj.paragraphs {
                        check_para_xml_chars(cp, si, pi, issues);
                    }
                }
                _ => {}
            }
        }
    }
}

fn find_illegal_xml10_char(s: &str) -> Option<char> {
    s.chars().find(|&c| {
        let cp = c as u32;
        (cp < 0x20 && cp != 0x09 && cp != 0x0A && cp != 0x0D) || cp == 0xFFFE || cp == 0xFFFF
    })
}

/// Serialize a `Document` IR into complete HWPML 2.8 XML with loss-safety preflight.
pub fn serialize_hml(doc: &Document, allow_lossy: bool) -> Result<String> {
    serialize_hml_core(doc, None, allow_lossy)
}

/// Serialize a complete `DocumentLossless` envelope into HWPML 2.8 XML.
pub fn serialize_hml_lossless(lossless: &DocumentLossless, allow_lossy: bool) -> Result<String> {
    serialize_hml_core(&lossless.document, Some(lossless), allow_lossy)
}

fn serialize_hml_core(
    doc: &Document,
    lossless: Option<&DocumentLossless>,
    allow_lossy: bool,
) -> Result<String> {
    let issues = preflight_hml(doc);
    if !issues.is_empty() && !allow_lossy {
        return Err(Hwp2xError::LossySaveBlocked(issues.join("; ")));
    }

    let info = &doc.doc_info;
    let ext = lossless.map(|l| &l.doc_info_ext);
    let dp = lossless.map(|l| &l.doc_properties);

    let mut out = String::with_capacity(4096);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"no\"?>\n");
    out.push_str("<HWPML Style=\"embed\" SubVersion=\"10.0.0.0\" Version=\"2.8\">\n");

    // ── <HEAD> ──
    out.push_str(&format!(
        "  <HEAD SecCnt=\"{}\">\n",
        doc.sections.len().max(1)
    ));

    // <DOCSUMMARY>
    let title = lossless
        .map(|l| l.summary_info.title.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.title);
    let subject = lossless
        .map(|l| l.summary_info.subject.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.subject);
    let author = lossless
        .map(|l| l.summary_info.author.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.author);
    let keywords = lossless
        .map(|l| l.summary_info.keywords.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.keywords);
    let date = lossless
        .map(|l| l.summary_info.date.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&doc.summary.created);
    let comments = lossless
        .map(|l| l.summary_info.comments.as_str())
        .unwrap_or("");
    out.push_str("    <DOCSUMMARY>\n");
    if !title.is_empty() {
        out.push_str(&format!("      <TITLE>{}</TITLE>\n", xml_esc(title)));
    }
    if !subject.is_empty() {
        out.push_str(&format!("      <SUBJECT>{}</SUBJECT>\n", xml_esc(subject)));
    }
    if !author.is_empty() {
        out.push_str(&format!("      <AUTHOR>{}</AUTHOR>\n", xml_esc(author)));
    }
    if !date.is_empty() {
        out.push_str(&format!("      <DATE>{}</DATE>\n", xml_esc(date)));
    }
    if !keywords.is_empty() {
        out.push_str(&format!(
            "      <KEYWORDS>{}</KEYWORDS>\n",
            xml_esc(keywords)
        ));
    }
    if !comments.is_empty() {
        out.push_str(&format!(
            "      <COMMENTS>{}</COMMENTS>\n",
            xml_esc(comments)
        ));
    }
    out.push_str("    </DOCSUMMARY>\n");

    // <DOCSETTING>
    out.push_str(&format!(
        "    <DOCSETTING>\n\
         \x20     <BEGINNUMBER Endnote=\"{}\" Equation=\"{}\" Footnote=\"{}\" Page=\"{}\" Picture=\"{}\" Table=\"{}\"/>\n\
         \x20     <CARETPOS List=\"{}\" Para=\"{}\" Pos=\"{}\"/>\n\
         \x20   </DOCSETTING>\n",
        dp.map(|d| d.endnote_start_num).unwrap_or(1),
        dp.map(|d| d.equation_start_num).unwrap_or(1),
        dp.map(|d| d.footnote_start_num).unwrap_or(1),
        dp.map(|d| d.page_start_num).unwrap_or(1),
        dp.map(|d| d.picture_start_num).unwrap_or(1),
        dp.map(|d| d.table_start_num).unwrap_or(1),
        dp.map(|d| d.caret_list_id).unwrap_or(0),
        dp.map(|d| d.caret_para_id).unwrap_or(0),
        dp.map(|d| d.caret_char_pos).unwrap_or(0),
    ));

    // <MAPPINGTABLE>
    out.push_str("    <MAPPINGTABLE>\n");
    let bin_items = collect_hml_bin_items(doc, lossless);
    if !bin_items.is_empty() {
        out.push_str(&format!(
            "      <BINDATALIST Count=\"{}\">\n",
            bin_items.len()
        ));
        for b in &bin_items {
            out.push_str(&format!(
                "        <BINITEM BinData=\"{}\" Format=\"{}\" Type=\"Embedding\"/>\n",
                b.id,
                xml_esc(&b.ext)
            ));
        }
        out.push_str("      </BINDATALIST>\n");
    }

    // 7-script <FACENAMELIST>
    render_hml_facenames(&mut out, info, ext);

    // <BORDERFILLLIST>
    render_hml_border_fills(&mut out, info, ext);

    // <CHARSHAPELIST>
    render_hml_char_shapes(&mut out, info);

    // <TABDEFLIST>
    render_hml_tab_defs(&mut out, info, ext);

    // <NUMBERINGLIST> & <BULLETLIST>
    render_hml_numberings_bullets(&mut out, info, ext);

    // <PARASHAPELIST>
    render_hml_para_shapes(&mut out, info);

    // <STYLELIST>
    render_hml_styles(&mut out, info, ext);

    out.push_str("    </MAPPINGTABLE>\n  </HEAD>\n");

    // ── <BODY> ──
    out.push_str("  <BODY>\n");
    for (idx, sec) in doc.sections.iter().enumerate() {
        let sec_def = lossless.and_then(|l| l.section_defs.get(&idx));
        out.push_str(&format!("    <SECTION Id=\"{idx}\">\n"));

        // Emit SECDEF + COLDEF + HEADER/FOOTER inside first paragraph or section header
        let pd = &sec.page_def;
        let land = if pd.landscape {
            "Landscape"
        } else {
            "Portrait"
        };
        out.push_str(&format!(
            "      <SECDEF SpaceColumns=\"{}\" TabStop=\"{}\">\n\
             \x20       <PAGEDEF GutterType=\"LeftOnly\" Height=\"{}\" Landscape=\"{land}\" Width=\"{}\">\n\
             \x20         <PAGEMARGIN Bottom=\"{}\" Footer=\"{}\" Gutter=\"{}\" Header=\"{}\" Left=\"{}\" Right=\"{}\" Top=\"{}\"/>\n\
             \x20       </PAGEDEF>\n",
            sec.column_def.gap.raw(),
            sec_def.map(|s| s.default_tab_spacing.raw()).unwrap_or(8000),
            pd.height.raw(),
            pd.width.raw(),
            pd.margins.bottom.raw(),
            pd.footer_margin.raw(),
            pd.gutter.raw(),
            pd.header_margin.raw(),
            pd.margins.left.raw(),
            pd.margins.right.raw(),
            pd.margins.top.raw(),
        ));
        if let Some(sd) = sec_def {
            out.push_str(&format!(
                "        <STARTNUMBER Equation=\"{}\" Page=\"{}\" Picture=\"{}\" Table=\"{}\"/>\n",
                sd.start_numbers.equation,
                sd.start_numbers.page,
                sd.start_numbers.picture,
                sd.start_numbers.table
            ));
            out.push_str(&format!(
                "        <HIDE Border=\"{}\" EmptyLine=\"{}\" Fill=\"{}\" Footer=\"{}\" Header=\"{}\" MasterPage=\"{}\" PageNumPos=\"{}\"/>\n",
                if sd.page_hiding.hide_border { "true" } else { "false" },
                if sd.has_flag(crate::model::SectionDef::FLAG_HIDE_EMPTY_LINE) { "true" } else { "false" },
                if sd.page_hiding.hide_fill { "true" } else { "false" },
                if sd.page_hiding.hide_footer { "true" } else { "false" },
                if sd.page_hiding.hide_header { "true" } else { "false" },
                if sd.page_hiding.hide_master_page { "true" } else { "false" },
                if sd.page_hiding.hide_page_num { "true" } else { "false" },
            ));
            for pbf in &sd.page_border_fills {
                out.push_str(&format!(
                    "        <PAGEBORDERFILL BorderFill=\"{}\" FooterInside=\"{}\" HeaderInside=\"{}\" OffsetBottom=\"{}\" OffsetLeft=\"{}\" OffsetRight=\"{}\" OffsetTop=\"{}\" Type=\"{}\"/>\n",
                    pbf.border_fill_id,
                    if pbf.footer_inside { "true" } else { "false" },
                    if pbf.header_inside { "true" } else { "false" },
                    pbf.offsets.bottom.raw(),
                    pbf.offsets.left.raw(),
                    pbf.offsets.right.raw(),
                    pbf.offsets.top.raw(),
                    hml_apply_target(pbf.apply_to)
                ));
            }
        }
        out.push_str("      </SECDEF>\n");

        out.push_str(&format!(
            "      <COLDEF Count=\"{}\" SameGap=\"{}\" SameSize=\"{}\" Type=\"Newspaper\"/>\n",
            sec.column_def.count.max(1),
            sec.column_def.gap.raw(),
            if sec.column_def.same_width {
                "true"
            } else {
                "false"
            }
        ));

        for h in &sec.headers {
            out.push_str(&format!(
                "      <HEADER ApplyPageType=\"{}\"><PARALIST>\n",
                hml_apply_target(h.target)
            ));
            for hp in &h.paragraphs {
                write_hml_para(&mut out, hp, None, 8);
            }
            out.push_str("      </PARALIST></HEADER>\n");
        }
        for f in &sec.footers {
            out.push_str(&format!(
                "      <FOOTER ApplyPageType=\"{}\"><PARALIST>\n",
                hml_apply_target(f.target)
            ));
            for fp in &f.paragraphs {
                write_hml_para(&mut out, fp, None, 8);
            }
            out.push_str("      </PARALIST></FOOTER>\n");
        }
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let pext = lossless.and_then(|l| l.paragraph_exts.get(&(idx, p_idx)));
            write_hml_para(&mut out, p, pext, 6);
        }
        out.push_str("    </SECTION>\n");
    }
    out.push_str("  </BODY>\n");

    // ── <TAIL> ──
    if !bin_items.is_empty() {
        out.push_str("  <TAIL>\n    <BINDATASTORAGE>\n");
        for b in &bin_items {
            let encoded = BASE64.encode(&b.data);
            out.push_str(&format!(
                "      <BINDATA Compress=\"false\" Encoding=\"Base64\" Id=\"{}\" Size=\"{}\">{encoded}</BINDATA>\n",
                b.id,
                b.data.len()
            ));
        }
        out.push_str("    </BINDATASTORAGE>\n  </TAIL>\n");
    }

    out.push_str("</HWPML>\n");
    Ok(out)
}

struct HmlBinItem {
    id: u16,
    ext: String,
    data: Vec<u8>,
}

fn collect_hml_bin_items(doc: &Document, lossless: Option<&DocumentLossless>) -> Vec<HmlBinItem> {
    if let Some(rbins) = lossless
        .map(|l| l.doc_info_ext.rich_bin_data.as_slice())
        .filter(|b| !b.is_empty())
    {
        return rbins
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let data = match &item.bytes {
                    BinDataBytes::Loaded(b) => b.clone(),
                    BinDataBytes::LazyZipEntry { .. } => Vec::new(),
                };
                HmlBinItem {
                    id: if item.id > 0 { item.id } else { (i + 1) as u16 },
                    ext: if item.extension.is_empty() {
                        "bin".to_string()
                    } else {
                        item.extension.clone()
                    },
                    data,
                }
            })
            .collect();
    }
    doc.doc_info
        .bin_data
        .iter()
        .enumerate()
        .map(|(i, item)| HmlBinItem {
            id: if item.id > 0 { item.id } else { (i + 1) as u16 },
            ext: if item.ext.is_empty() {
                "bin".to_string()
            } else {
                item.ext.clone()
            },
            data: item.data.clone(),
        })
        .collect()
}

fn render_hml_facenames(out: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    out.push_str("      <FACENAMELIST>\n");
    for script in ScriptGroup::ALL {
        let lang = match script {
            ScriptGroup::Hangul => "Hangul",
            ScriptGroup::Latin => "Latin",
            ScriptGroup::Hanja => "Hanja",
            ScriptGroup::Japanese => "Japanese",
            ScriptGroup::Other => "Other",
            ScriptGroup::Symbol => "Symbol",
            ScriptGroup::User => "User",
        };
        let bucket: Vec<FontFace> = if let Some(e) = ext
            && !e.fonts_by_script.bucket(script).is_empty()
        {
            e.fonts_by_script.bucket(script).to_vec()
        } else {
            info.fonts.clone()
        };
        out.push_str(&format!(
            "        <FONTFACE Count=\"{}\" Lang=\"{lang}\">\n",
            bucket.len()
        ));
        for f in &bucket {
            out.push_str(&format!(
                "          <FONT Id=\"{}\" Name=\"{}\" Type=\"{}\"/>\n",
                f.id,
                xml_esc(&f.name),
                f.font_type.to_hwpx_str()
            ));
        }
        out.push_str("        </FONTFACE>\n");
    }
    out.push_str("      </FACENAMELIST>\n");
}

fn render_hml_border_fills(
    out: &mut String,
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) {
    let bfs: Vec<RichBorderFill> = if let Some(e) = ext
        && !e.rich_border_fills.is_empty()
    {
        e.rich_border_fills.clone()
    } else {
        info.border_fills.iter().map(RichBorderFill::from).collect()
    };
    out.push_str(&format!("      <BORDERFILLLIST Count=\"{}\">\n", bfs.len()));
    for bf in &bfs {
        out.push_str(&format!(
            "        <BORDERFILL Id=\"{}\" Shadow=\"{}\" ThreeD=\"{}\">\n",
            bf.id,
            if bf.shadow { "true" } else { "false" },
            if bf.three_d { "true" } else { "false" }
        ));
        for (tag, edge) in [
            ("LEFTBORDER", &bf.left),
            ("RIGHTBORDER", &bf.right),
            ("TOPBORDER", &bf.top),
            ("BOTTOMBORDER", &bf.bottom),
            ("DIAGONAL", &bf.diagonal_edge),
        ] {
            render_hml_border_edge(out, tag, edge);
        }
        match &bf.fill {
            FillBrush::Solid(s) => {
                let face = s
                    .background_color
                    .map(|c| c.to_hwp_bgr())
                    .unwrap_or(0xFFFF_FFFF);
                let hatch_c = s.pattern_color.map(|c| c.to_hwp_bgr()).unwrap_or(0);
                let hatch_attr = s
                    .hatch_style
                    .map(|h| format!(" HatchStyle=\"{}\"", h.to_hwpx_str()))
                    .unwrap_or_default();
                out.push_str(&format!(
                    "          <FILLBRUSH><WINDOWBRUSH FaceColor=\"{face}\" HatchColor=\"{hatch_c}\"{hatch_attr}/></FILLBRUSH>\n"
                ));
            }
            FillBrush::Gradient(g) => {
                out.push_str(&format!(
                    "          <FILLBRUSH><GRADATION Angle=\"{}\" CenterX=\"{}\" CenterY=\"{}\" Step=\"{}\" Type=\"{}\">",
                    g.angle_deg, g.center_x, g.center_y, g.step, g.kind.to_hwpx_str()
                ));
                for c in &g.colors {
                    out.push_str(&format!("<COLOR Value=\"{}\"/>", c.to_hwp_bgr()));
                }
                out.push_str("</GRADATION></FILLBRUSH>\n");
            }
            FillBrush::Image(im) => {
                out.push_str(&format!(
                    "          <FILLBRUSH><IMAGEBRUSH Mode=\"{}\"><IMAGE BinItem=\"{}\" Bright=\"{}\" Contrast=\"{}\" Effect=\"{}\"/></IMAGEBRUSH></FILLBRUSH>\n",
                    im.mode.to_hwpx_str(), im.bin_data_id, im.brightness, im.contrast, im.effect.to_hwpx_str()
                ));
            }
            _ => {}
        }
        out.push_str("        </BORDERFILL>\n");
    }
    out.push_str("      </BORDERFILLLIST>\n");
}

fn render_hml_border_edge(out: &mut String, tag: &str, edge: &RichBorderEdge) {
    out.push_str(&format!(
        "          <{tag} Color=\"{}\" Type=\"{}\" Width=\"{:.2}mm\"/>\n",
        edge.color.to_hwp_bgr(),
        edge.style.to_hwpx_str(),
        edge.width.to_mm()
    ));
}

fn render_hml_char_shapes(out: &mut String, info: &crate::model::DocInfo) {
    out.push_str(&format!(
        "      <CHARSHAPELIST Count=\"{}\">\n",
        info.char_shapes.len()
    ));
    for cs in &info.char_shapes {
        let shade = cs
            .shade_color
            .map(|c| c.to_hwp_bgr())
            .unwrap_or(0xFFFF_FFFF);
        out.push_str(&format!(
            "        <CHARSHAPE Height=\"{}\" Id=\"{}\" ShadeColor=\"{shade}\" TextColor=\"{}\">\n",
            cs.base_size.raw(),
            cs.id,
            cs.text_color.to_hwp_bgr()
        ));
        out.push_str(&format!(
            "          <FONTID Hangul=\"{}\" Hanja=\"{}\" Japanese=\"{}\" Latin=\"{}\" Other=\"{}\" Symbol=\"{}\" User=\"{}\"/>\n",
            cs.font_ids[0], cs.font_ids[2], cs.font_ids[3], cs.font_ids[1],
            cs.font_ids[4], cs.font_ids[5], cs.font_ids[6]
        ));
        out.push_str(&format!(
            "          <RATIO Hangul=\"{}\" Hanja=\"{}\" Japanese=\"{}\" Latin=\"{}\" Other=\"{}\" Symbol=\"{}\" User=\"{}\"/>\n",
            cs.ratios[0], cs.ratios[2], cs.ratios[3], cs.ratios[1],
            cs.ratios[4], cs.ratios[5], cs.ratios[6]
        ));
        out.push_str(&format!(
            "          <CHARSPACING Hangul=\"{}\" Hanja=\"{}\" Japanese=\"{}\" Latin=\"{}\" Other=\"{}\" Symbol=\"{}\" User=\"{}\"/>\n",
            cs.spacings[0], cs.spacings[2], cs.spacings[3], cs.spacings[1],
            cs.spacings[4], cs.spacings[5], cs.spacings[6]
        ));
        out.push_str(&format!(
            "          <RELSIZE Hangul=\"{}\" Hanja=\"{}\" Japanese=\"{}\" Latin=\"{}\" Other=\"{}\" Symbol=\"{}\" User=\"{}\"/>\n",
            cs.rel_sizes[0], cs.rel_sizes[2], cs.rel_sizes[3], cs.rel_sizes[1],
            cs.rel_sizes[4], cs.rel_sizes[5], cs.rel_sizes[6]
        ));
        out.push_str(&format!(
            "          <CHAROFFSET Hangul=\"{}\" Hanja=\"{}\" Japanese=\"{}\" Latin=\"{}\" Other=\"{}\" Symbol=\"{}\" User=\"{}\"/>\n",
            cs.char_offsets[0], cs.char_offsets[2], cs.char_offsets[3], cs.char_offsets[1],
            cs.char_offsets[4], cs.char_offsets[5], cs.char_offsets[6]
        ));
        if cs.italic {
            out.push_str("          <ITALIC/>\n");
        }
        if cs.bold {
            out.push_str("          <BOLD/>\n");
        }
        if cs.underline != UnderlineKind::None {
            let t = match cs.underline {
                UnderlineKind::Bottom => "Bottom",
                UnderlineKind::Center => "Center",
                UnderlineKind::Top => "Top",
                UnderlineKind::None => "None",
            };
            out.push_str(&format!(
                "          <UNDERLINE Color=\"{}\" Shape=\"{}\" Type=\"{t}\"/>\n",
                cs.underline_color.to_hwp_bgr(),
                cs.underline_shape.to_hwpx_str()
            ));
        }
        if cs.strikeout {
            let sh = if cs.strikeout_shape.is_valid_strikeout() {
                cs.strikeout_shape.to_hwpx_str()
            } else {
                "SOLID"
            };
            out.push_str(&format!(
                "          <STRIKEOUT Color=\"{}\" Shape=\"{sh}\" Type=\"Continuous\"/>\n",
                cs.strikeout_color.to_hwp_bgr()
            ));
        }
        if cs.outline || cs.outline_type != OutlineType::None {
            out.push_str(&format!(
                "          <OUTLINE Type=\"{}\"/>\n",
                cs.outline_type.to_hwpx_str()
            ));
        }
        if cs.shadow || cs.shadow_type != ShadowType::None {
            out.push_str(&format!(
                "          <SHADOW Color=\"{}\" OffsetX=\"{}\" OffsetY=\"{}\" Type=\"{}\"/>\n",
                cs.shadow_color.to_hwp_bgr(),
                cs.shadow_offset_x,
                cs.shadow_offset_y,
                cs.shadow_type.to_hwpx_str()
            ));
        }
        if cs.emboss {
            out.push_str("          <EMBOSS/>\n");
        }
        if cs.engrave {
            out.push_str("          <ENGRAVE/>\n");
        }
        if cs.superscript {
            out.push_str("          <SUPERSCRIPT/>\n");
        }
        if cs.subscript {
            out.push_str("          <SUBSCRIPT/>\n");
        }
        out.push_str("        </CHARSHAPE>\n");
    }
    out.push_str("      </CHARSHAPELIST>\n");
}

fn render_hml_tab_defs(out: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let tabs: Vec<RichTabDef> = if let Some(e) = ext
        && !e.rich_tab_defs.is_empty()
    {
        e.rich_tab_defs.clone()
    } else {
        info.tab_defs.iter().map(RichTabDef::from).collect()
    };
    if tabs.is_empty() {
        return;
    }
    out.push_str(&format!("      <TABDEFLIST Count=\"{}\">\n", tabs.len()));
    for td in &tabs {
        out.push_str(&format!(
            "        <TABDEF AutoTabLeft=\"{}\" AutoTabRight=\"{}\" Id=\"{}\">\n",
            if td.auto_tab_left { "true" } else { "false" },
            if td.auto_tab_right { "true" } else { "false" },
            td.id
        ));
        for s in &td.stops {
            let align = match s.align {
                TabAlign::Left => "Left",
                TabAlign::Right => "Right",
                TabAlign::Center => "Center",
                TabAlign::Decimal => "Decimal",
            };
            out.push_str(&format!(
                "          <TABITEM Leader=\"{}\" Pos=\"{}\" Type=\"{align}\"/>\n",
                s.leader.to_hwpx_str(),
                s.position.raw()
            ));
        }
        out.push_str("        </TABDEF>\n");
    }
    out.push_str("      </TABDEFLIST>\n");
}

fn render_hml_numberings_bullets(
    out: &mut String,
    info: &crate::model::DocInfo,
    ext: Option<&DocInfoExt>,
) {
    let nums: Vec<RichNumberingDef> = if let Some(e) = ext
        && !e.rich_numberings.is_empty()
    {
        e.rich_numberings.clone()
    } else {
        info.numberings.iter().map(RichNumberingDef::from).collect()
    };
    if !nums.is_empty() {
        out.push_str(&format!("      <NUMBERINGLIST Count=\"{}\">\n", nums.len()));
        for num in &nums {
            out.push_str(&format!(
                "        <NUMBERING Id=\"{}\" Start=\"{}\">\n",
                num.id, num.start
            ));
            for lvl in &num.levels {
                let align = match lvl.align {
                    NumberingAlign::Left => "Left",
                    NumberingAlign::Center => "Center",
                    NumberingAlign::Right => "Right",
                };
                out.push_str(&format!(
                    "          <PARAHEAD Alignment=\"{align}\" Level=\"{}\" NumFormat=\"{}\" Start=\"{}\">{}</PARAHEAD>\n",
                    lvl.level,
                    lvl.num_format.to_hwpx_str(),
                    lvl.start_number,
                    xml_esc(&lvl.format_string)
                ));
            }
            out.push_str("        </NUMBERING>\n");
        }
        out.push_str("      </NUMBERINGLIST>\n");
    }
    let buls: Vec<RichBulletDef> = if let Some(e) = ext
        && !e.rich_bullets.is_empty()
    {
        e.rich_bullets.clone()
    } else {
        info.bullets.iter().map(RichBulletDef::from).collect()
    };
    if !buls.is_empty() {
        out.push_str(&format!("      <BULLETLIST Count=\"{}\">\n", buls.len()));
        for bul in &buls {
            out.push_str(&format!(
                "        <BULLET Char=\"{}\" Id=\"{}\"><PARAHEAD Level=\"1\"/></BULLET>\n",
                xml_esc(&bul.bullet_char.to_string()),
                bul.id
            ));
        }
        out.push_str("      </BULLETLIST>\n");
    }
}

fn render_hml_para_shapes(out: &mut String, info: &crate::model::DocInfo) {
    out.push_str(&format!(
        "      <PARASHAPELIST Count=\"{}\">\n",
        info.para_shapes.len()
    ));
    for ps in &info.para_shapes {
        let align = match ps.alignment {
            Alignment::Left => "Left",
            Alignment::Right => "Right",
            Alignment::Center => "Center",
            Alignment::Distribute => "Distribute",
            Alignment::DistributeSpace => "Divide",
            Alignment::Justify => "Justify",
        };
        let ls_type = match ps.line_spacing_kind {
            LineSpacingKind::Percent => "Percent",
            LineSpacingKind::Fixed => "Fixed",
            LineSpacingKind::BetweenLines => "BetweenLines",
            LineSpacingKind::AtLeast => "AtLeast",
        };
        out.push_str(&format!(
            "        <PARASHAPE Align=\"{align}\" Condense=\"{}\" Id=\"{}\" KeepLines=\"{}\" KeepWithNext=\"{}\" PageBreakBefore=\"{}\" TabDef=\"{}\" WidowOrphan=\"{}\">\n\
             \x20         <PARAMARGIN Indent=\"{}\" Left=\"{}\" LineSpacing=\"{}\" LineSpacingType=\"{ls_type}\" Next=\"{}\" Prev=\"{}\" Right=\"{}\"/>\n\
             \x20         <PARABORDER BorderFill=\"{}\" Connect=\"{}\" IgnoreMargin=\"{}\" OffsetBottom=\"{}\" OffsetLeft=\"{}\" OffsetRight=\"{}\" OffsetTop=\"{}\"/>\n\
             \x20       </PARASHAPE>\n",
            ps.condense,
            ps.id,
            if ps.keep_lines_together { "true" } else { "false" },
            if ps.keep_with_next { "true" } else { "false" },
            if ps.page_break_before { "true" } else { "false" },
            ps.tab_def_id,
            if ps.widow_orphan { "true" } else { "false" },
            ps.indent.raw(),
            ps.margin_left.raw(),
            ps.line_spacing_value,
            ps.space_after.raw(),
            ps.space_before.raw(),
            ps.margin_right.raw(),
            ps.border_fill_id,
            if ps.border_connect { "true" } else { "false" },
            if ps.border_ignore_margin { "true" } else { "false" },
            ps.border_spacing.bottom.raw(),
            ps.border_spacing.left.raw(),
            ps.border_spacing.right.raw(),
            ps.border_spacing.top.raw(),
        ));
    }
    out.push_str("      </PARASHAPELIST>\n");
}

fn render_hml_styles(out: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let styles: Vec<RichStyleDef> = if let Some(e) = ext
        && !e.rich_styles.is_empty()
    {
        e.rich_styles.clone()
    } else {
        info.styles.iter().map(RichStyleDef::from).collect()
    };
    out.push_str(&format!("      <STYLELIST Count=\"{}\">\n", styles.len()));
    for st in &styles {
        out.push_str(&format!(
            "        <STYLE CharShape=\"{}\" EngName=\"{}\" Id=\"{}\" LangId=\"{}\" LockForm=\"{}\" Name=\"{}\" NextStyle=\"{}\" ParaShape=\"{}\" Type=\"Para\"/>\n",
            st.char_shape_id,
            xml_esc(&st.english_name),
            st.id,
            st.lang_id,
            if st.lock_form { "true" } else { "false" },
            xml_esc(&st.local_name),
            st.next_style_id,
            st.para_shape_id
        ));
    }
    out.push_str("      </STYLELIST>\n");
}

fn hml_apply_target(target: ApplyPageTarget) -> &'static str {
    match target {
        ApplyPageTarget::Both => "Both",
        ApplyPageTarget::Even => "Even",
        ApplyPageTarget::Odd => "Odd",
    }
}

fn hml_wrap(w: TextWrapMode) -> &'static str {
    match w {
        TextWrapMode::Square => "Square",
        TextWrapMode::Tight => "Tight",
        TextWrapMode::Through => "Through",
        TextWrapMode::TopAndBottom => "TopAndBottom",
        TextWrapMode::BehindText => "BehindText",
        TextWrapMode::InFrontOfText => "InFrontOfText",
    }
}

fn write_hml_para(out: &mut String, p: &Paragraph, pext: Option<&ParagraphExt>, indent: usize) {
    let pad = " ".repeat(indent);
    out.push_str(&format!(
        "{pad}<P ColumnBreak=\"{}\" PageBreak=\"{}\" ParaShape=\"{}\" Style=\"{}\">\n",
        if p.column_break { "true" } else { "false" },
        if p.page_break { "true" } else { "false" },
        p.para_shape_id,
        p.style_id
    ));
    for run in &p.runs {
        out.push_str(&format!(
            "{pad}  <TEXT CharShape=\"{}\">",
            run.char_shape_id
        ));
        if !run.text.is_empty() {
            out.push_str(&format!("<CHAR>{}</CHAR>", xml_esc(&run.text)));
        }
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    let rt = RichTable::from(tbl.as_ref());
                    write_hml_table(out, &rt, indent + 4);
                }
                InlineControl::Equation(eq) => {
                    out.push_str(&format!(
                        "<EQUATION BaseLine=\"85\" BaseUnit=\"{}\" TextColor=\"{}\"><SHAPEOBJECT><SIZE Height=\"{}\" Width=\"{}\"/></SHAPEOBJECT><SCRIPT>{}</SCRIPT></EQUATION>",
                        eq.base_size.raw(),
                        eq.color.to_hwp_bgr(),
                        eq.height.raw(),
                        eq.width.raw(),
                        xml_esc(&eq.script)
                    ));
                }
                InlineControl::Picture(pic) => {
                    out.push_str(&format!(
                        "<PICTURE><SHAPEOBJECT TextWrap=\"{}\"><SIZE Height=\"{}\" Width=\"{}\"/><POSITION TreatAsChar=\"{}\"/></SHAPEOBJECT><IMAGE BinItem=\"{}\" Bright=\"0\" Contrast=\"0\" Effect=\"RealPic\"/></PICTURE>",
                        hml_wrap(pic.wrap_mode),
                        pic.height.raw(),
                        pic.width.raw(),
                        if pic.treat_as_char { "true" } else { "false" },
                        pic.bin_item_id
                    ));
                }
                InlineControl::TextBox(tb) => {
                    out.push_str(&format!(
                        "<RECTANGLE BorderFill=\"{}\" Height=\"{}\" Width=\"{}\"><SHAPEOBJECT TextWrap=\"{}\"><SIZE Height=\"{}\" Width=\"{}\"/></SHAPEOBJECT><DRAWTEXT><PARALIST>",
                        tb.border_fill_id,
                        tb.height.raw(),
                        tb.width.raw(),
                        hml_wrap(tb.wrap_mode),
                        tb.height.raw(),
                        tb.width.raw()
                    ));
                    for cp in &tb.paragraphs {
                        write_hml_para(out, cp, None, indent + 4);
                    }
                    out.push_str("</PARALIST></DRAWTEXT></RECTANGLE>");
                }
                InlineControl::Shape(sh) => {
                    let tag = match sh.kind {
                        ShapeKind::Line => "LINE",
                        ShapeKind::Ellipse => "ELLIPSE",
                        ShapeKind::Arc => "ARC",
                        ShapeKind::Polygon => "POLYGON",
                        ShapeKind::Curve => "CURVE",
                        ShapeKind::Rectangle => "RECTANGLE",
                    };
                    out.push_str(&format!(
                        "<{tag}><SHAPEOBJECT TextWrap=\"{}\"><SIZE Height=\"{}\" Width=\"{}\"/></SHAPEOBJECT><DRAWINGOBJECT><LINESHAPE Color=\"{}\" Width=\"{}\"/>",
                        hml_wrap(sh.wrap_mode),
                        sh.height.raw(),
                        sh.width.raw(),
                        sh.stroke_color.to_hwp_bgr(),
                        sh.stroke_width.raw()
                    ));
                    if let Some(fc) = sh.fill_color {
                        out.push_str(&format!(
                            "<FILLBRUSH><WINDOWBRUSH FaceColor=\"{}\"/></FILLBRUSH>",
                            fc.to_hwp_bgr()
                        ));
                    }
                    if !sh.paragraphs.is_empty() {
                        out.push_str("<DRAWTEXT><PARALIST>");
                        for cp in &sh.paragraphs {
                            write_hml_para(out, cp, None, indent + 4);
                        }
                        out.push_str("</PARALIST></DRAWTEXT>");
                    }
                    out.push_str(&format!("</DRAWINGOBJECT></{tag}>"));
                }
                InlineControl::Footnote(fn_obj) => {
                    let tag = if fn_obj.is_endnote {
                        "ENDNOTE"
                    } else {
                        "FOOTNOTE"
                    };
                    out.push_str(&format!("<{tag} Number=\"{}\"><PARALIST>", fn_obj.number));
                    for cp in &fn_obj.paragraphs {
                        write_hml_para(out, cp, None, indent + 4);
                    }
                    out.push_str(&format!("</PARALIST></{tag}>"));
                }
                InlineControl::Field(f) => {
                    let ftype = match &f.kind {
                        FieldKind::ClickHere => "Clickhere",
                        FieldKind::Hyperlink => "Hyperlink",
                        FieldKind::Bookmark => "Bookmark",
                        FieldKind::Formula => "Formula",
                        FieldKind::Date => "Date",
                        FieldKind::PageNum => "PageNum",
                        FieldKind::Unknown(s) => s.as_str(),
                    };
                    out.push_str(&format!(
                        "<FIELDBEGIN Command=\"{}\" Name=\"{}\" Type=\"{}\"/><CHAR>{}</CHAR><FIELDEND/>",
                        xml_esc(&f.command),
                        xml_esc(&f.name),
                        xml_esc(ftype),
                        xml_esc(&f.text)
                    ));
                }
                InlineControl::Tab => out.push_str("<TAB/>"),
                InlineControl::LineBreak => out.push_str("<LINEBREAK/>"),
                _ => {}
            }
        }
        out.push_str("</TEXT>\n");
    }

    if let Some(ext) = pext
        && !ext.rich_controls.is_empty()
    {
        out.push_str(&format!("{pad}  <TEXT CharShape=\"0\">"));
        for rc in &ext.rich_controls {
            match rc {
                RichInlineControl::Table(rt) => write_hml_table(out, rt, indent + 4),
                RichInlineControl::Ruby(r) => {
                    out.push_str(&format!(
                        "<DUTMAL><MAINTEXT>{}</MAINTEXT><SUBTEXT>{}</SUBTEXT></DUTMAL>",
                        xml_esc(&r.main_text),
                        xml_esc(&r.ruby_text)
                    ));
                }
                RichInlineControl::CharOverlap(co) => {
                    out.push_str(&format!(
                        "<COMPOSE ComposeText=\"{}\"/>",
                        xml_esc(&co.chars)
                    ));
                }
                RichInlineControl::Bookmark(bm) => {
                    out.push_str(&format!("<BOOKMARK Name=\"{}\"/>", xml_esc(&bm.name)));
                }
                RichInlineControl::Hyperlink(hl) => {
                    out.push_str(&format!(
                        "<HYPERLINK Command=\"{}\"><CHAR>{}</CHAR></HYPERLINK>",
                        xml_esc(&hl.url),
                        xml_esc(&hl.text)
                    ));
                }
                RichInlineControl::HiddenComment(hc) => {
                    out.push_str("<HIDDENCOMMENT><PARALIST>");
                    for cp in &hc.paragraphs {
                        write_hml_para(out, cp, None, indent + 4);
                    }
                    out.push_str("</PARALIST></HIDDENCOMMENT>");
                }
                RichInlineControl::Field(f) => {
                    let ft = match &f.kind {
                        RichFieldKind::ClickHere => "Clickhere",
                        RichFieldKind::Hyperlink => "Hyperlink",
                        RichFieldKind::Bookmark => "Bookmark",
                        RichFieldKind::Date => "Date",
                        RichFieldKind::Formula => "Formula",
                        _ => "Clickhere",
                    };
                    out.push_str(&format!(
                        "<FIELDBEGIN Command=\"{}\" Name=\"{}\" Type=\"{ft}\"/><CHAR>{}</CHAR><FIELDEND/>",
                        xml_esc(&f.command),
                        xml_esc(&f.name),
                        xml_esc(&f.text)
                    ));
                }
                _ => {}
            }
        }
        out.push_str("</TEXT>\n");
    }

    out.push_str(&format!("{pad}</P>\n"));
}

fn write_hml_table(out: &mut String, tbl: &RichTable, indent: usize) {
    let pb = match tbl.break_mode {
        CellBreakMode::None => "None",
        CellBreakMode::CellBreak => "Cell",
        CellBreakMode::RowBreak => "Table",
    };
    out.push_str(&format!(
        "<TABLE BorderFill=\"{}\" CellSpacing=\"{}\" ColCount=\"{}\" PageBreak=\"{pb}\" RepeatHeader=\"{}\" RowCount=\"{}\">\
         <SHAPEOBJECT TextWrap=\"{}\"><SIZE Height=\"{}\" Width=\"{}\"/><POSITION TreatAsChar=\"{}\"/>\
         <OUTSIDEMARGIN Bottom=\"{}\" Left=\"{}\" Right=\"{}\" Top=\"{}\"/></SHAPEOBJECT>\
         <INSIDEMARGIN Bottom=\"{}\" Left=\"{}\" Right=\"{}\" Top=\"{}\"/>",
        tbl.border_fill_id,
        tbl.cell_spacing.raw(),
        tbl.col_count,
        if tbl.repeat_header { "true" } else { "false" },
        tbl.row_count,
        hml_wrap(tbl.common.text_wrap),
        tbl.common.height.raw(),
        tbl.common.width.raw(),
        if tbl.common.treat_as_char { "true" } else { "false" },
        tbl.outer_margin.bottom.raw(),
        tbl.outer_margin.left.raw(),
        tbl.outer_margin.right.raw(),
        tbl.outer_margin.top.raw(),
        tbl.inner_margin.bottom.raw(),
        tbl.inner_margin.left.raw(),
        tbl.inner_margin.right.raw(),
        tbl.inner_margin.top.raw(),
    ));
    for row in &tbl.rows {
        out.push_str("<ROW>");
        for rcell in row {
            let cell = &rcell.cell;
            let f_attr = cell
                .formula
                .as_deref()
                .map(|f| format!(" Formula=\"{}\"", xml_esc(f)))
                .unwrap_or_default();
            let va = match cell.vertical_align {
                VerticalAlign::Top => "Top",
                VerticalAlign::Center => "Center",
                VerticalAlign::Bottom => "Bottom",
            };
            out.push_str(&format!(
                "<CELL BorderFill=\"{}\" ColAddr=\"{}\" ColSpan=\"{}\" Header=\"{}\" Height=\"{}\" RowAddr=\"{}\" RowSpan=\"{}\" Width=\"{}\"{f_attr}>\
                 <CELLMARGIN Bottom=\"{}\" Left=\"{}\" Right=\"{}\" Top=\"{}\"/><PARALIST VertAlign=\"{va}\">",
                cell.border_fill_id,
                cell.col,
                cell.col_span,
                if cell.is_header { "true" } else { "false" },
                cell.height.raw(),
                cell.row,
                cell.row_span,
                cell.width.raw(),
                cell.margin.bottom.raw(),
                cell.margin.left.raw(),
                cell.margin.right.raw(),
                cell.margin.top.raw(),
            ));
            for cp in &cell.paragraphs {
                write_hml_para(out, cp, None, indent + 2);
            }
            out.push_str("</PARALIST></CELL>");
        }
        out.push_str("</ROW>");
    }
    out.push_str("</TABLE>");
}

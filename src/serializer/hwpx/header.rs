//! Full Lossless HWPX `Contents/header.xml` Serializer (`hh:*` / `hc:*`).
//!
//! Emits 7-script `fontfaces`, full `borderFills` (gradient/hatch/imgBrush/diagonal/3D/shadow),
//! full `charProperties` (7-script ratios/spacings/relSz/offsets, strikeout <=12 whitelist),
//! `tabProperties`, 10-level `numberings`, `bullets`, full `paraProperties` (with inverted
//! `breakNonLatinWord`: `Char -> KEEP_WORD`, `Word -> BREAK_WORD`), `styles`, `memoProperties`,
//! `trackChanges`, `trackChangeAuthors`, `forbiddenWordList`, and `compatibleDocument`.

use crate::model::{
    BorderLineStyle, DocInfoExt, Document, DocumentLossless, FillBrush, FontFace, HeadingKind,
    LineSpacingKind, NumberingAlign, OutlineType, RichBorderEdge, RichBorderFill, RichBulletDef,
    RichNumberingDef, RichStyleDef, RichTabDef, ScriptGroup, ShadowType, StyleKind, TabAlign,
    TextOffsetType, UnderlineKind,
};
use crate::serializer::hwpx::xml_esc;

pub(crate) fn render_header_xml(doc: &Document, lossless: Option<&DocumentLossless>) -> String {
    let info = &doc.doc_info;
    let ext = lossless.map(|l| &l.doc_info_ext);
    let dp = lossless.map(|l| &l.doc_properties);

    let mut x = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <hh:head xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\" \
         xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" \
         xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" \
         version=\"1.4\" secCnt=\"{}\">\n",
        doc.sections.len().max(1)
    );

    // <hh:beginNum>
    x.push_str(&format!(
        "  <hh:beginNum page=\"{}\" footnote=\"{}\" endnote=\"{}\" pic=\"{}\" tbl=\"{}\" equation=\"{}\"/>\n",
        dp.map(|d| d.page_start_num).unwrap_or(1),
        dp.map(|d| d.footnote_start_num).unwrap_or(1),
        dp.map(|d| d.endnote_start_num).unwrap_or(1),
        dp.map(|d| d.picture_start_num).unwrap_or(1),
        dp.map(|d| d.table_start_num).unwrap_or(1),
        dp.map(|d| d.equation_start_num).unwrap_or(1),
    ));

    x.push_str("  <hh:refList>\n");

    // 1. 7-script <hh:fontfaces>
    render_fontfaces(&mut x, info, ext);

    // 2. <hh:borderFills>
    render_border_fills(&mut x, info, ext);

    // 3. <hh:charProperties>
    render_char_properties(&mut x, info);

    // 4. <hh:tabProperties>
    render_tab_properties(&mut x, info, ext);

    // 5. <hh:numberings>
    render_numberings(&mut x, info, ext);

    // 6. <hh:bullets>
    render_bullets(&mut x, info, ext);

    // 7. <hh:paraProperties>
    render_para_properties(&mut x, info);

    // 8. <hh:styles>
    render_styles(&mut x, info, ext);

    // 9. <hh:memoProperties>
    if let Some(memos) = ext
        .map(|e| e.memo_shapes.as_slice())
        .filter(|m| !m.is_empty())
    {
        x.push_str(&format!(
            "    <hh:memoProperties itemCnt=\"{}\">\n",
            memos.len()
        ));
        for ms in memos {
            x.push_str(&format!(
                "      <hh:memoPr id=\"{}\" width=\"{}\" lineType=\"{}\" lineWidth=\"{:.2} mm\" lineColor=\"{}\" fillColor=\"{}\" activeColor=\"{}\" memoType=\"{}\"/>\n",
                ms.id,
                ms.width.raw(),
                ms.line_type.to_hwpx_str(),
                ms.line_width.to_mm(),
                ms.line_color.to_css_hex(),
                ms.fill_color.to_css_hex(),
                ms.active_color.to_css_hex(),
                ms.memo_type
            ));
        }
        x.push_str("    </hh:memoProperties>\n");
    }

    // 10. <hh:trackChanges> & <hh:trackChangeAuthors>
    if let Some(tcs) = ext
        .map(|e| e.track_changes.as_slice())
        .filter(|v| !v.is_empty())
    {
        x.push_str(&format!(
            "    <hh:trackChanges itemCnt=\"{}\">\n",
            tcs.len()
        ));
        for tc in tcs {
            let cs_attr = tc
                .char_shape_id
                .map(|id| format!(" charshapeID=\"{id}\""))
                .unwrap_or_default();
            let ps_attr = tc
                .para_shape_id
                .map(|id| format!(" parashapeID=\"{id}\""))
                .unwrap_or_default();
            x.push_str(&format!(
                "      <hh:trackChange id=\"{}\" type=\"{}\" date=\"{}\" authorID=\"{}\" hide=\"{}\"{cs_attr}{ps_attr}/>\n",
                tc.id,
                tc.kind.to_hwpx_str(),
                xml_esc(&tc.date),
                tc.author_id,
                if tc.hide { "1" } else { "0" },
            ));
        }
        x.push_str("    </hh:trackChanges>\n");
    }
    if let Some(authors) = ext
        .map(|e| e.track_change_authors.as_slice())
        .filter(|v| !v.is_empty())
    {
        x.push_str(&format!(
            "    <hh:trackChangeAuthors itemCnt=\"{}\">\n",
            authors.len()
        ));
        for a in authors {
            let color_attr = a
                .color
                .map(|c| format!(" color=\"{}\"", c.to_css_hex()))
                .unwrap_or_default();
            x.push_str(&format!(
                "      <hh:trackChangeAuthor id=\"{}\" name=\"{}\" mark=\"{}\"{color_attr}/>\n",
                a.id,
                xml_esc(&a.name),
                if a.mark { "1" } else { "0" },
            ));
        }
        x.push_str("    </hh:trackChangeAuthors>\n");
    }

    x.push_str("  </hh:refList>\n");

    // 11. <hh:forbiddenWordList>
    if let Some(fc) = ext.and_then(|e| e.forbidden_chars.as_ref()) {
        x.push_str("  <hh:forbiddenWordList itemCnt=\"2\">\n");
        x.push_str(&format!(
            "    <hh:forbiddenWord>{}</hh:forbiddenWord>\n",
            xml_esc(&fc.leading_forbidden)
        ));
        x.push_str(&format!(
            "    <hh:forbiddenWord>{}</hh:forbiddenWord>\n",
            xml_esc(&fc.following_forbidden)
        ));
        x.push_str("  </hh:forbiddenWordList>\n");
    }

    // 12. <hh:compatibleDocument>
    if let Some(compat) = ext.and_then(|e| e.compatible_document.as_ref()) {
        x.push_str(&format!(
            "  <hh:compatibleDocument targetProgram=\"{}\">\n",
            compat.target_program.to_hwpx_str()
        ));
        if let Some(lc) = compat.layout_compatibility {
            x.push_str(&format!(
                "    <hh:layoutCompatibility charFlags=\"{}\" paraFlags=\"{}\" objectFlags=\"{}\" tableFlags=\"{}\" footnoteFlags=\"{}\"/>\n",
                lc.char_flags, lc.para_flags, lc.object_flags, lc.table_flags, lc.footnote_flags
            ));
        } else {
            x.push_str("    <hh:layoutCompatibility/>\n");
        }
        x.push_str("  </hh:compatibleDocument>\n");
    }

    x.push_str("</hh:head>\n");
    x
}

fn render_fontfaces(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    x.push_str("    <hh:fontfaces itemCnt=\"7\">\n");
    for script in ScriptGroup::ALL {
        let bucket: Vec<FontFace> = if let Some(e) = ext
            && !e.fonts_by_script.bucket(script).is_empty()
        {
            e.fonts_by_script.bucket(script).to_vec()
        } else {
            info.fonts.clone()
        };
        x.push_str(&format!(
            "      <hh:fontface lang=\"{}\" fontCnt=\"{}\">\n",
            script.to_hwpx_lang(),
            bucket.len()
        ));
        for f in &bucket {
            let bin_attr = f
                .bin_item_id_ref
                .as_deref()
                .map(|r| format!(" binaryItemIDRef=\"{}\"", xml_esc(r)))
                .unwrap_or_default();
            let has_children = f.subst_font.is_some() || f.panose.is_some();
            if !has_children {
                x.push_str(&format!(
                    "        <hh:font id=\"{}\" face=\"{}\" type=\"{}\" isEmbedded=\"{}\"{bin_attr}/>\n",
                    f.id,
                    xml_esc(&f.name),
                    f.font_type.to_hwpx_str(),
                    if f.is_embedded { "1" } else { "0" },
                ));
            } else {
                x.push_str(&format!(
                    "        <hh:font id=\"{}\" face=\"{}\" type=\"{}\" isEmbedded=\"{}\"{bin_attr}>\n",
                    f.id,
                    xml_esc(&f.name),
                    f.font_type.to_hwpx_str(),
                    if f.is_embedded { "1" } else { "0" },
                ));
                if let Some(sf) = &f.subst_font {
                    let sbin = sf
                        .bin_item_id_ref
                        .as_deref()
                        .map(|r| format!(" binaryItemIDRef=\"{}\"", xml_esc(r)))
                        .unwrap_or_default();
                    x.push_str(&format!(
                        "          <hh:substFont face=\"{}\" type=\"{}\" isEmbedded=\"{}\"{sbin}/>\n",
                        xml_esc(&sf.face),
                        sf.font_type.to_hwpx_str(),
                        if sf.is_embedded { "1" } else { "0" },
                    ));
                }
                if let Some(p) = f.panose {
                    x.push_str(&format!(
                        "          <hh:typeInfo familyType=\"{}\" serifStyle=\"{}\" weight=\"{}\" proportion=\"{}\" contrast=\"{}\" strokeVariation=\"{}\" armStyle=\"{}\" letterform=\"{}\" midline=\"{}\" xHeight=\"{}\"/>\n",
                        p.family_type, p.serif_style, p.weight, p.proportion, p.contrast,
                        p.stroke_variation, p.arm_style, p.letterform, p.midline, p.x_height
                    ));
                }
                x.push_str("        </hh:font>\n");
            }
        }
        x.push_str("      </hh:fontface>\n");
    }
    x.push_str("    </hh:fontfaces>\n");
}

fn render_border_fills(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let bfs: Vec<RichBorderFill> = if let Some(e) = ext
        && !e.rich_border_fills.is_empty()
    {
        e.rich_border_fills.clone()
    } else {
        info.border_fills.iter().map(RichBorderFill::from).collect()
    };

    x.push_str(&format!("    <hh:borderFills itemCnt=\"{}\">\n", bfs.len()));
    for bf in &bfs {
        x.push_str(&format!(
            "      <hh:borderFill id=\"{}\" threeD=\"{}\" shadow=\"{}\" centerLine=\"{}\" breakCellSeparateLine=\"{}\">\n",
            bf.id,
            if bf.three_d { "1" } else { "0" },
            if bf.shadow { "1" } else { "0" },
            bf.center_line.to_hwpx_str(),
            if bf.break_cell_separate_line { "1" } else { "0" },
        ));
        x.push_str(&format!(
            "        <hh:slash type=\"{}\" Crooked=\"{}\" isCounter=\"{}\"/>\n",
            bf.slash_diagonal.shape.to_hwpx_str(),
            if bf.slash_diagonal.crooked { "1" } else { "0" },
            if bf.slash_diagonal.is_counter {
                "1"
            } else {
                "0"
            },
        ));
        x.push_str(&format!(
            "        <hh:backSlash type=\"{}\" Crooked=\"{}\" isCounter=\"{}\"/>\n",
            bf.backslash_diagonal.shape.to_hwpx_str(),
            if bf.backslash_diagonal.crooked {
                "1"
            } else {
                "0"
            },
            if bf.backslash_diagonal.is_counter {
                "1"
            } else {
                "0"
            },
        ));
        for (tag, edge) in [
            ("leftBorder", &bf.left),
            ("rightBorder", &bf.right),
            ("topBorder", &bf.top),
            ("bottomBorder", &bf.bottom),
            ("diagonal", &bf.diagonal_edge),
        ] {
            render_border_edge_xml(x, tag, edge);
        }
        render_fill_brush_xml(x, &bf.fill, "        ");
        x.push_str("      </hh:borderFill>\n");
    }
    x.push_str("    </hh:borderFills>\n");
}

fn render_border_edge_xml(x: &mut String, tag: &str, edge: &RichBorderEdge) {
    x.push_str(&format!(
        "        <hh:{tag} type=\"{}\" width=\"{:.2} mm\" color=\"{}\"/>\n",
        edge.style.to_hwpx_str(),
        edge.width.to_mm(),
        edge.color.to_css_hex()
    ));
}

pub(crate) fn render_fill_brush_xml(x: &mut String, fill: &FillBrush, indent: &str) {
    if matches!(fill, FillBrush::None) {
        return;
    }
    x.push_str(&format!("{indent}<hc:fillBrush>\n"));
    match fill {
        FillBrush::None => {}
        FillBrush::Solid(s) => render_win_brush(x, s, indent),
        FillBrush::Gradient(g) => render_gradation(x, g, indent),
        FillBrush::Image(im) => render_img_brush(x, im, indent),
        FillBrush::Composite {
            solid,
            gradient,
            image,
        } => {
            if let Some(s) = solid {
                render_win_brush(x, s, indent);
            }
            if let Some(g) = gradient {
                render_gradation(x, g, indent);
            }
            if let Some(im) = image {
                render_img_brush(x, im, indent);
            }
        }
    }
    x.push_str(&format!("{indent}</hc:fillBrush>\n"));
}

fn render_win_brush(x: &mut String, s: &crate::model::SolidFill, indent: &str) {
    let face = s
        .background_color
        .map(|c| c.to_css_hex())
        .unwrap_or_else(|| "none".to_string());
    let hatch_col = s
        .pattern_color
        .map(|c| c.to_css_hex())
        .unwrap_or_else(|| "#000000".to_string());
    let hatch_attr = s
        .hatch_style
        .map(|h| format!(" hatchStyle=\"{}\"", h.to_hwpx_str()))
        .unwrap_or_default();
    x.push_str(&format!(
        "{indent}  <hc:winBrush faceColor=\"{face}\" hatchColor=\"{hatch_col}\"{hatch_attr} alpha=\"{}\"/>\n",
        s.alpha
    ));
}

fn render_gradation(x: &mut String, g: &crate::model::GradientFill, indent: &str) {
    x.push_str(&format!(
        "{indent}  <hc:gradation type=\"{}\" angle=\"{}\" centerX=\"{}\" centerY=\"{}\" step=\"{}\" colorNum=\"{}\" stepCenter=\"{}\" alpha=\"{}\">\n",
        g.kind.to_hwpx_str(),
        g.angle_deg,
        g.center_x,
        g.center_y,
        g.step,
        g.colors.len(),
        g.step_center,
        g.alpha
    ));
    for c in &g.colors {
        x.push_str(&format!(
            "{indent}    <hc:color value=\"{}\"/>\n",
            c.to_css_hex()
        ));
    }
    x.push_str(&format!("{indent}  </hc:gradation>\n"));
}

fn render_img_brush(x: &mut String, im: &crate::model::ImageFill, indent: &str) {
    x.push_str(&format!(
        "{indent}  <hc:imgBrush mode=\"{}\"><hc:img binaryItemIDRef=\"BIN{:04X}\" bright=\"{}\" contrast=\"{}\" effect=\"{}\" alpha=\"{}\"/></hc:imgBrush>\n",
        im.mode.to_hwpx_str(),
        im.bin_data_id,
        im.brightness,
        im.contrast,
        im.effect.to_hwpx_str(),
        im.alpha
    ));
}

fn render_char_properties(x: &mut String, info: &crate::model::DocInfo) {
    x.push_str(&format!(
        "    <hh:charProperties itemCnt=\"{}\">\n",
        info.char_shapes.len()
    ));
    for cs in &info.char_shapes {
        let shade = cs
            .shade_color
            .map(|c| c.to_css_hex())
            .unwrap_or_else(|| "none".to_string());
        let bf_attr = cs
            .border_fill_id
            .map(|id| format!(" borderFillIDRef=\"{id}\""))
            .unwrap_or_default();
        x.push_str(&format!(
            "      <hh:charPr id=\"{}\" height=\"{}\" textColor=\"{}\" shadeColor=\"{shade}\" useFontSpace=\"{}\" useKerning=\"{}\" symMark=\"{}\"{bf_attr}>\n",
            cs.id,
            cs.base_size.raw(),
            cs.text_color.to_css_hex(),
            if cs.use_font_space { "1" } else { "0" },
            if cs.use_kerning { "1" } else { "0" },
            cs.sym_mark.to_hwpx_str(),
        ));
        x.push_str(&format!(
            "        <hh:fontRef hangul=\"{}\" latin=\"{}\" hanja=\"{}\" japanese=\"{}\" other=\"{}\" symbol=\"{}\" user=\"{}\"/>\n",
            cs.font_ids[0], cs.font_ids[1], cs.font_ids[2], cs.font_ids[3],
            cs.font_ids[4], cs.font_ids[5], cs.font_ids[6]
        ));
        let ratios: [u8; 7] = std::array::from_fn(|i| {
            if cs.ratios[i] != 100 || cs.ratio_percent == 100 {
                cs.ratios[i]
            } else {
                cs.ratio_percent.min(250) as u8
            }
        });
        let spacings: [i8; 7] = std::array::from_fn(|i| {
            if cs.spacings[i] != 0 || cs.spacing_percent == 0 {
                cs.spacings[i]
            } else {
                cs.spacing_percent.clamp(-50, 50) as i8
            }
        });
        x.push_str(&format!(
            "        <hh:ratio hangul=\"{}\" latin=\"{}\" hanja=\"{}\" japanese=\"{}\" other=\"{}\" symbol=\"{}\" user=\"{}\"/>\n",
            ratios[0], ratios[1], ratios[2], ratios[3], ratios[4], ratios[5], ratios[6]
        ));
        x.push_str(&format!(
            "        <hh:spacing hangul=\"{}\" latin=\"{}\" hanja=\"{}\" japanese=\"{}\" other=\"{}\" symbol=\"{}\" user=\"{}\"/>\n",
            spacings[0], spacings[1], spacings[2], spacings[3], spacings[4], spacings[5], spacings[6]
        ));
        x.push_str(&format!(
            "        <hh:relSz hangul=\"{}\" latin=\"{}\" hanja=\"{}\" japanese=\"{}\" other=\"{}\" symbol=\"{}\" user=\"{}\"/>\n",
            cs.rel_sizes[0], cs.rel_sizes[1], cs.rel_sizes[2], cs.rel_sizes[3],
            cs.rel_sizes[4], cs.rel_sizes[5], cs.rel_sizes[6]
        ));
        x.push_str(&format!(
            "        <hh:offset hangul=\"{}\" latin=\"{}\" hanja=\"{}\" japanese=\"{}\" other=\"{}\" symbol=\"{}\" user=\"{}\"/>\n",
            cs.char_offsets[0], cs.char_offsets[1], cs.char_offsets[2], cs.char_offsets[3],
            cs.char_offsets[4], cs.char_offsets[5], cs.char_offsets[6]
        ));
        if cs.bold {
            x.push_str("        <hh:bold/>\n");
        }
        if cs.italic {
            x.push_str("        <hh:italic/>\n");
        }
        let ul_type = match cs.underline {
            UnderlineKind::None => "NONE",
            UnderlineKind::Bottom => "BOTTOM",
            UnderlineKind::Center => "CENTER",
            UnderlineKind::Top => "TOP",
        };
        let ul_shape = if cs.underline == UnderlineKind::None {
            BorderLineStyle::None
        } else if cs.underline_shape == BorderLineStyle::None {
            BorderLineStyle::Solid
        } else {
            cs.underline_shape
        };
        x.push_str(&format!(
            "        <hh:underline type=\"{ul_type}\" shape=\"{}\" color=\"{}\"/>\n",
            ul_shape.to_hwpx_str(),
            cs.underline_color.to_css_hex()
        ));
        // Enforce Hancom fail-closed strikeout whitelist <= 12
        let strike_shape = if cs.strikeout {
            if cs.strikeout_shape.is_valid_strikeout() {
                cs.strikeout_shape.to_hwpx_str()
            } else {
                "SOLID"
            }
        } else {
            "NONE"
        };
        x.push_str(&format!(
            "        <hh:strikeout shape=\"{strike_shape}\" color=\"{}\"/>\n",
            cs.strikeout_color.to_css_hex()
        ));
        let outline_t = if cs.outline_type != OutlineType::None {
            cs.outline_type
        } else if cs.outline {
            OutlineType::Solid
        } else {
            OutlineType::None
        };
        x.push_str(&format!(
            "        <hh:outline type=\"{}\"/>\n",
            outline_t.to_hwpx_str()
        ));
        let shadow_t = if cs.shadow_type != ShadowType::None {
            cs.shadow_type
        } else if cs.shadow {
            ShadowType::Discontinuous
        } else {
            ShadowType::None
        };
        x.push_str(&format!(
            "        <hh:shadow type=\"{}\" color=\"{}\" offsetX=\"{}\" offsetY=\"{}\"/>\n",
            shadow_t.to_hwpx_str(),
            cs.shadow_color.to_css_hex(),
            cs.shadow_offset_x,
            cs.shadow_offset_y
        ));
        if cs.emboss {
            x.push_str("        <hh:emboss/>\n");
        }
        if cs.engrave {
            x.push_str("        <hh:engrave/>\n");
        }
        if cs.superscript {
            x.push_str("        <hh:supscript/>\n");
        }
        if cs.subscript {
            x.push_str("        <hh:subscript/>\n");
        }
        x.push_str("      </hh:charPr>\n");
    }
    x.push_str("    </hh:charProperties>\n");
}

fn render_tab_properties(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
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
    x.push_str(&format!(
        "    <hh:tabProperties itemCnt=\"{}\">\n",
        tabs.len()
    ));
    for td in &tabs {
        x.push_str(&format!(
            "      <hh:tabPr id=\"{}\" autoTabLeft=\"{}\" autoTabRight=\"{}\">\n",
            td.id,
            if td.auto_tab_left { "1" } else { "0" },
            if td.auto_tab_right { "1" } else { "0" }
        ));
        for s in &td.stops {
            let t = match s.align {
                TabAlign::Left => "LEFT",
                TabAlign::Right => "RIGHT",
                TabAlign::Center => "CENTER",
                TabAlign::Decimal => "DECIMAL",
            };
            x.push_str(&format!(
                "        <hh:tabItem pos=\"{}\" type=\"{t}\" leader=\"{}\"/>\n",
                s.position.raw(),
                s.leader.to_hwpx_str()
            ));
        }
        x.push_str("      </hh:tabPr>\n");
    }
    x.push_str("    </hh:tabProperties>\n");
}

fn render_numberings(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let nums: Vec<RichNumberingDef> = if let Some(e) = ext
        && !e.rich_numberings.is_empty()
    {
        e.rich_numberings.clone()
    } else {
        info.numberings.iter().map(RichNumberingDef::from).collect()
    };
    if nums.is_empty() {
        return;
    }
    x.push_str(&format!("    <hh:numberings itemCnt=\"{}\">\n", nums.len()));
    for num in &nums {
        x.push_str(&format!(
            "      <hh:numbering id=\"{}\" start=\"{}\">\n",
            num.id, num.start
        ));
        for lvl in &num.levels {
            let align = match lvl.align {
                NumberingAlign::Left => "LEFT",
                NumberingAlign::Center => "CENTER",
                NumberingAlign::Right => "RIGHT",
            };
            let off_type = match lvl.text_offset_type {
                TextOffsetType::Percent => "PERCENT",
                TextOffsetType::HwpUnit => "HWPUNIT",
            };
            x.push_str(&format!(
                "        <hh:paraHead level=\"{}\" start=\"{}\" align=\"{align}\" useInstWidth=\"{}\" autoIndent=\"{}\" widthAdjust=\"{}\" textOffsetType=\"{off_type}\" textOffset=\"{}\" numFormat=\"{}\" charPrIDRef=\"{}\">{}</hh:paraHead>\n",
                lvl.level,
                lvl.start_number,
                if lvl.use_inst_width { "1" } else { "0" },
                if lvl.auto_indent { "1" } else { "0" },
                lvl.width_adjust.raw(),
                lvl.text_distance.raw(),
                lvl.num_format.to_hwpx_str(),
                lvl.char_shape_id,
                xml_esc(&lvl.format_string)
            ));
        }
        x.push_str("      </hh:numbering>\n");
    }
    x.push_str("    </hh:numberings>\n");
}

fn render_bullets(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let buls: Vec<RichBulletDef> = if let Some(e) = ext
        && !e.rich_bullets.is_empty()
    {
        e.rich_bullets.clone()
    } else {
        info.bullets.iter().map(RichBulletDef::from).collect()
    };
    if buls.is_empty() {
        return;
    }
    x.push_str(&format!("    <hh:bullets itemCnt=\"{}\">\n", buls.len()));
    for bul in &buls {
        let chk = bul
            .check_bullet_char
            .map(|c| format!(" checkedChar=\"{}\"", xml_esc(&c.to_string())))
            .unwrap_or_default();
        x.push_str(&format!(
            "      <hh:bullet id=\"{}\" char=\"{}\"{chk} useImage=\"{}\">\n",
            bul.id,
            xml_esc(&bul.bullet_char.to_string()),
            if bul.use_image { "1" } else { "0" }
        ));
        if let Some(im) = &bul.image_fill {
            x.push_str(&format!(
                "        <hc:img binaryItemIDRef=\"BIN{:04X}\" bright=\"{}\" contrast=\"{}\" effect=\"{}\" alpha=\"{}\"/>\n",
                im.bin_data_id, im.brightness, im.contrast, im.effect.to_hwpx_str(), im.alpha
            ));
        }
        let h = &bul.head;
        let align = match h.align {
            NumberingAlign::Left => "LEFT",
            NumberingAlign::Center => "CENTER",
            NumberingAlign::Right => "RIGHT",
        };
        let off_type = match h.text_offset_type {
            TextOffsetType::Percent => "PERCENT",
            TextOffsetType::HwpUnit => "HWPUNIT",
        };
        x.push_str(&format!(
            "        <hh:paraHead level=\"0\" align=\"{align}\" useInstWidth=\"{}\" autoIndent=\"{}\" widthAdjust=\"{}\" textOffsetType=\"{off_type}\" textOffset=\"{}\" charPrIDRef=\"{}\"/>\n",
            if h.use_inst_width { "1" } else { "0" },
            if h.auto_indent { "1" } else { "0" },
            h.width_adjust.raw(),
            h.text_distance.raw(),
            h.char_shape_id
        ));
        x.push_str("      </hh:bullet>\n");
    }
    x.push_str("    </hh:bullets>\n");
}

fn render_para_properties(x: &mut String, info: &crate::model::DocInfo) {
    x.push_str(&format!(
        "    <hh:paraProperties itemCnt=\"{}\">\n",
        info.para_shapes.len()
    ));
    for ps in &info.para_shapes {
        let ls_type = match ps.line_spacing_kind {
            LineSpacingKind::Percent => "PERCENT",
            LineSpacingKind::Fixed => "FIXED",
            LineSpacingKind::BetweenLines => "BETWEEN_LINES",
            LineSpacingKind::AtLeast => "AT_LEAST",
        };
        let heading_type = match ps.heading_kind {
            HeadingKind::None => "NONE",
            HeadingKind::Outline => "OUTLINE",
            HeadingKind::Number => "NUMBER",
            HeadingKind::Bullet => "BULLET",
        };
        x.push_str(&format!(
            "      <hh:paraPr id=\"{}\" tabPrIDRef=\"{}\" condense=\"{}\" fontLineHeight=\"{}\" snapToGrid=\"{}\" suppressLineNumbers=\"{}\">\n",
            ps.id,
            ps.tab_def_id,
            ps.condense,
            if ps.font_line_height { "1" } else { "0" },
            if ps.snap_to_grid { "1" } else { "0" },
            if ps.suppress_line_numbers { "1" } else { "0" },
        ));
        x.push_str(&format!(
            "        <hh:align horizontal=\"{}\" vertical=\"{}\"/>\n",
            ps.alignment.to_hwpx_str(),
            ps.vertical_align.to_hwpx_str()
        ));
        x.push_str(&format!(
            "        <hh:heading type=\"{heading_type}\" idRef=\"{}\" level=\"{}\"/>\n",
            ps.heading_id, ps.heading_level
        ));
        // Critical OWPML quirk: BreakNonLatinWord::to_hwpx_str() emits inverted KEEP_WORD / BREAK_WORD!
        x.push_str(&format!(
            "        <hh:breakSetting breakLatinWord=\"{}\" breakNonLatinWord=\"{}\" widowOrphan=\"{}\" keepWithNext=\"{}\" keepLines=\"{}\" pageBreakBefore=\"{}\" lineWrap=\"{}\"/>\n",
            ps.break_latin_word.to_hwpx_str(),
            ps.break_non_latin_word.to_hwpx_str(),
            if ps.widow_orphan { "1" } else { "0" },
            if ps.keep_with_next { "1" } else { "0" },
            if ps.keep_lines_together { "1" } else { "0" },
            if ps.page_break_before { "1" } else { "0" },
            if ps.single_line { "SQUEEZE" } else { "BREAK" },
        ));
        x.push_str(&format!(
            "        <hh:autoSpacing eAsianEng=\"{}\" eAsianNum=\"{}\"/>\n",
            if ps.auto_space_ea_en { "1" } else { "0" },
            if ps.auto_space_ea_num { "1" } else { "0" },
        ));
        let prov = ps.unit_provenance.unwrap_or_default();
        let unit = |is_char: bool| if is_char { "CHAR" } else { "HWPUNIT" };
        x.push_str(&format!(
            "        <hh:margin><hc:intent value=\"{}\" unit=\"{}\"/><hc:left value=\"{}\" unit=\"{}\"/><hc:right value=\"{}\" unit=\"{}\"/><hc:prev value=\"{}\" unit=\"{}\"/><hc:next value=\"{}\" unit=\"{}\"/></hh:margin>\n",
            ps.indent.raw(),
            unit(prov.indent_is_char),
            ps.margin_left.raw(),
            unit(prov.left_is_char),
            ps.margin_right.raw(),
            unit(prov.right_is_char),
            ps.space_before.raw(),
            unit(prov.prev_is_char),
            ps.space_after.raw(),
            unit(prov.next_is_char),
        ));
        x.push_str(&format!(
            "        <hh:lineSpacing type=\"{ls_type}\" value=\"{}\" unit=\"HWPUNIT\"/>\n",
            ps.line_spacing_value
        ));
        x.push_str(&format!(
            "        <hh:border borderFillIDRef=\"{}\" offsetLeft=\"{}\" offsetRight=\"{}\" offsetTop=\"{}\" offsetBottom=\"{}\" connect=\"{}\" ignoreMargin=\"{}\"/>\n",
            ps.border_fill_id,
            ps.border_spacing.left.raw(),
            ps.border_spacing.right.raw(),
            ps.border_spacing.top.raw(),
            ps.border_spacing.bottom.raw(),
            if ps.border_connect { "1" } else { "0" },
            if ps.border_ignore_margin { "1" } else { "0" },
        ));
        x.push_str("      </hh:paraPr>\n");
    }
    x.push_str("    </hh:paraProperties>\n");
}

fn render_styles(x: &mut String, info: &crate::model::DocInfo, ext: Option<&DocInfoExt>) {
    let styles: Vec<RichStyleDef> = if let Some(e) = ext
        && !e.rich_styles.is_empty()
    {
        e.rich_styles.clone()
    } else {
        info.styles.iter().map(RichStyleDef::from).collect()
    };
    x.push_str(&format!("    <hh:styles itemCnt=\"{}\">\n", styles.len()));
    for st in &styles {
        let kind_s = match st.kind {
            StyleKind::Para => "PARA",
            StyleKind::Char => "CHAR",
        };
        x.push_str(&format!(
            "      <hh:style id=\"{}\" type=\"{kind_s}\" name=\"{}\" engName=\"{}\" paraPrIDRef=\"{}\" charPrIDRef=\"{}\" nextStyleIDRef=\"{}\" langID=\"{}\" lockForm=\"{}\"/>\n",
            st.id,
            xml_esc(&st.local_name),
            xml_esc(&st.english_name),
            st.para_shape_id,
            st.char_shape_id,
            st.next_style_id,
            st.lang_id,
            if st.lock_form { "1" } else { "0" }
        ));
    }
    x.push_str("    </hh:styles>\n");
}

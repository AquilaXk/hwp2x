//! Deep HWPX (KS X 6101 / OWPML) `Contents/header.xml` (`<hh:head>`) parser.
//!
//! Populates BOTH legacy `DocInfo` fields (preserving 100% existing layout/render parity)
//! AND complete lossless `DocInfoExt` + `DocProperties` + `UnknownPreservation` IR.

use crate::error::Result;
use crate::model::{
    Alignment, BorderEdge, BorderLineStyle, BreakLatinWord, BreakNonLatinWord, CenterLineKind,
    CharShape, CompatibleDocument, CompatibleTargetProgram, DiagonalShape, DiagonalSpec, DocInfo,
    DocInfoExt, DocProperties, FillBrush, FontFace, FontType, ForbiddenChar, GradientFill,
    GradientKind, HatchStyle, HeadingKind, HwpUnitCharProvenance, ImageEffect, ImageFill,
    ImageFillMode, LayoutCompatibility, LineSpacingKind, MemoShape, NumberFormat, NumberingAlign,
    NumberingDef, NumberingLevel, OutlineType, PanoseInfo, ParaShape, ParaVerticalAlign,
    RichBorderEdge, RichBorderFill, RichBulletDef, RichNumberingDef, RichStyleDef, RichTabDef,
    RichTabStop, ScriptGroup, ShadowType, SolidFill, StyleDef, StyleKind, SubstFont, SymMark,
    TabAlign, TextOffsetType, TrackChange, TrackChangeAuthor, TrackChangeConfig, TrackChangeKind,
    UnderlineKind, UnknownPreservation, UnknownXmlElement,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::HashMap;

/// Full lossless result from parsing `Contents/header.xml`.
#[derive(Debug, Clone)]
pub struct ParsedHeader {
    pub doc_info: DocInfo,
    pub doc_info_ext: DocInfoExt,
    pub doc_properties: DocProperties,
    pub preservation: UnknownPreservation,
}

/// Backward-compatible entry point returning canonical `DocInfo`.
pub fn parse_header_xml(xml: &str) -> Result<DocInfo> {
    Ok(parse_header_xml_full(xml)?.doc_info)
}

/// Parse `Contents/header.xml` into both legacy `DocInfo` and full lossless `DocInfoExt`.
pub fn parse_header_xml_full(xml: &str) -> Result<ParsedHeader> {
    parse_header_xml_full_with_bins(xml, &HashMap::new())
}

/// Parse `Contents/header.xml` with an optional `BinData` lookup table for resolving `<hc:img binaryItemIDRef>`.
pub fn parse_header_xml_full_with_bins(
    xml: &str,
    bin_lookup: &HashMap<String, u16>,
) -> Result<ParsedHeader> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut info = DocInfo {
        fonts: Vec::new(),
        char_shapes: Vec::new(),
        para_shapes: Vec::new(),
        tab_defs: Vec::new(),
        border_fills: Vec::new(),
        styles: Vec::new(),
        numberings: Vec::new(),
        bullets: Vec::new(),
        bin_data: Vec::new(),
    };
    let mut ext = DocInfoExt::default();
    let mut doc_props = DocProperties::default();
    let mut preservation = UnknownPreservation::default();

    let mut cur_script: Option<ScriptGroup> = None;
    let mut cur_font: Option<FontFace> = None;
    let mut cur_char: Option<CharShape> = None;
    let mut cur_para: Option<ParaShape> = None;
    let mut cur_bf: Option<RichBorderFill> = None;
    let mut fill_builder: Option<FillBrushBuilder> = None;
    let mut cur_tab: Option<RichTabDef> = None;
    let mut cur_num: Option<RichNumberingDef> = None;
    let mut cur_para_head: Option<(NumberingLevel, usize, bool)> = None; // (level_struct, 0-based idx, is_bullet)
    let mut para_head_buf = String::new();
    let mut cur_bullet: Option<RichBulletDef> = None;
    let mut cur_compat: Option<CompatibleDocument> = None;
    let mut in_layout_compat = false;
    let mut layout_compat = LayoutCompatibility::default();
    let mut in_forbidden_list = false;
    let mut cur_forbidden_word_buf = String::new();
    let mut in_forbidden_word = false;
    let mut forbidden_words: Vec<String> = Vec::new();

    // `<hp:switch>` handling stack: prefer `<hp:case>` over `<hp:default>`.
    let mut switch_stack: Vec<SwitchFrame> = Vec::new();
    // Raw XML capture for unrecognized elements at `<hh:head>` / `<hh:refList>` level.
    let mut unknown_capture: Option<UnknownCapture> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::DocType(_)) => {
                return Err(crate::error::Hwp2xError::InvalidFormat(
                    "HWPX header.xml forbids XML DOCTYPE/DTD declarations (fail-closed XXE guard)"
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

                match name.as_str() {
                    "head" => {
                        if let Some(sc) = attr_u16(&e, "secCnt") {
                            doc_props.section_count = sc.max(1);
                        }
                    }
                    "beginNum" => {
                        apply_begin_num(&e, &mut doc_props);
                    }
                    "refList" | "fontfaces" | "borderFills" | "charProperties"
                    | "tabProperties" | "numberings" | "bullets" | "paraProperties" | "styles"
                    | "memoProperties" | "trackChanges" | "trackChangeAuthors" | "margin"
                    | "docOption" | "linkinfo" => {}
                    "fontface" => {
                        let lang = attr_str(&e, "lang").unwrap_or_default();
                        cur_script =
                            ScriptGroup::from_hwpx_lang(&lang).or(Some(ScriptGroup::Hangul));
                    }
                    "font" => {
                        let script = cur_script.unwrap_or(ScriptGroup::Hangul);
                        let next_id = ext.fonts_by_script.bucket(script).len() as u16;
                        cur_font = Some(parse_font_start(&e, script, next_id));
                    }
                    "substFont" => {
                        if let Some(f) = cur_font.as_mut() {
                            apply_subst_font(&e, f);
                        }
                    }
                    "typeInfo" => {
                        if let Some(f) = cur_font.as_mut() {
                            f.panose = Some(parse_panose_attrs(&e));
                        }
                    }
                    "charPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(info.char_shapes.len() as u16);
                        cur_char = Some(parse_char_pr_start(&e, id));
                    }
                    "paraPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(info.para_shapes.len() as u16);
                        cur_para = Some(parse_para_pr_start(&e, id));
                    }
                    "borderFill" => {
                        let id =
                            attr_u16(&e, "id").unwrap_or((ext.rich_border_fills.len() + 1) as u16);
                        cur_bf = Some(parse_border_fill_start(&e, id));
                    }
                    "fillBrush" => {
                        if cur_bf.is_some() {
                            fill_builder = Some(FillBrushBuilder::default());
                        }
                    }
                    "tabPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(ext.rich_tab_defs.len() as u16);
                        cur_tab = Some(parse_tab_pr_start(&e, id));
                    }
                    "tabItem" => {
                        if let Some(td) = cur_tab.as_mut() {
                            td.stops.push(parse_xml_tab_stop(&e));
                        }
                    }
                    "numbering" => {
                        let id = attr_u16(&e, "id").unwrap_or(ext.rich_numberings.len() as u16);
                        let start = attr_u16(&e, "start").unwrap_or(1);
                        let mut num = RichNumberingDef {
                            id,
                            start,
                            ..RichNumberingDef::default()
                        };
                        for lvl in &mut num.levels {
                            lvl.format_string.clear();
                        }
                        cur_num = Some(num);
                    }
                    "bullet" => {
                        let id = attr_u16(&e, "id").unwrap_or(ext.rich_bullets.len() as u16);
                        cur_bullet = Some(parse_bullet_start(&e, id));
                    }
                    "paraHead" => {
                        if cur_num.is_some() {
                            let lvl_num = attr_u16(&e, "level").unwrap_or(1).clamp(1, 10) as u8;
                            let head = parse_para_head_attrs(&e, lvl_num);
                            cur_para_head = Some((head, (lvl_num - 1) as usize, false));
                            para_head_buf.clear();
                        } else if cur_bullet.is_some() {
                            let head = parse_para_head_attrs(&e, 1);
                            cur_para_head = Some((head, 0, true));
                            para_head_buf.clear();
                        }
                    }
                    "memoPr" => {
                        ext.memo_shapes
                            .push(parse_memo_pr(&e, ext.memo_shapes.len() as u16));
                    }
                    "trackChange" => {
                        ext.track_changes
                            .push(parse_track_change(&e, ext.track_changes.len() as u32));
                    }
                    "trackChangeAuthor" => {
                        ext.track_change_authors.push(parse_track_change_author(
                            &e,
                            ext.track_change_authors.len() as u32,
                        ));
                    }
                    "trackChangeConfig" | "trackchageConfig" => {
                        ext.track_change_config = Some(parse_track_change_config(&e));
                    }
                    "forbiddenWordList" => {
                        in_forbidden_list = true;
                        forbidden_words.clear();
                    }
                    "forbiddenWord" if in_forbidden_list => {
                        in_forbidden_word = true;
                        cur_forbidden_word_buf.clear();
                    }
                    "compatibleDocument" => {
                        let target = attr_str(&e, "targetProgram")
                            .map(|s| CompatibleTargetProgram::from_hwpx_str(&s))
                            .unwrap_or_default();
                        cur_compat = Some(CompatibleDocument {
                            target_program: target,
                            layout_compatibility: None,
                            raw_data: None,
                        });
                    }
                    "layoutCompatibility" => {
                        in_layout_compat = true;
                        layout_compat = LayoutCompatibility::default();
                    }
                    _ => {
                        if in_layout_compat {
                            apply_layout_compat_flag(&name, &mut layout_compat);
                        } else if let Some(fb) = fill_builder.as_mut() {
                            fb.handle_element(&name, &e, bin_lookup);
                        } else if cur_bullet.is_some() && name == "img" {
                            if let Some(b) = cur_bullet.as_mut() {
                                b.image_fill =
                                    Some(parse_img_element(&e, ImageFillMode::Total, bin_lookup));
                            }
                        } else if !handle_inner_element(
                            &name,
                            &e,
                            &mut cur_char,
                            &mut cur_para,
                            &mut cur_bf,
                            &mut info,
                            &mut ext,
                        ) && cur_char.is_none()
                            && cur_para.is_none()
                            && cur_bf.is_none()
                            && cur_font.is_none()
                            && cur_tab.is_none()
                            && cur_num.is_none()
                            && cur_bullet.is_none()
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
                match name.as_str() {
                    "beginNum" => apply_begin_num(&e, &mut doc_props),
                    "font" => {
                        let script = cur_script.unwrap_or(ScriptGroup::Hangul);
                        let next_id = ext.fonts_by_script.bucket(script).len() as u16;
                        let face = parse_font_start(&e, script, next_id);
                        push_font(face, script, &mut info, &mut ext);
                    }
                    "substFont" => {
                        if let Some(f) = cur_font.as_mut() {
                            apply_subst_font(&e, f);
                        }
                    }
                    "typeInfo" => {
                        if let Some(f) = cur_font.as_mut() {
                            f.panose = Some(parse_panose_attrs(&e));
                        }
                    }
                    "charPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(info.char_shapes.len() as u16);
                        info.char_shapes.push(parse_char_pr_start(&e, id));
                    }
                    "paraPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(info.para_shapes.len() as u16);
                        info.para_shapes.push(parse_para_pr_start(&e, id));
                    }
                    "borderFill" => {
                        let id =
                            attr_u16(&e, "id").unwrap_or((ext.rich_border_fills.len() + 1) as u16);
                        let rbf = parse_border_fill_start(&e, id);
                        info.border_fills.push(rbf.to_legacy());
                        ext.rich_border_fills.push(rbf);
                    }
                    "tabPr" => {
                        let id = attr_u16(&e, "id").unwrap_or(ext.rich_tab_defs.len() as u16);
                        let td = parse_tab_pr_start(&e, id);
                        info.tab_defs.push(td.to_legacy());
                        ext.rich_tab_defs.push(td);
                    }
                    "tabItem" => {
                        if let Some(td) = cur_tab.as_mut() {
                            td.stops.push(parse_xml_tab_stop(&e));
                        }
                    }
                    "paraHead" => {
                        if let Some(num) = cur_num.as_mut() {
                            let lvl_num = attr_u16(&e, "level").unwrap_or(1).clamp(1, 10) as u8;
                            num.levels[(lvl_num - 1) as usize] = parse_para_head_attrs(&e, lvl_num);
                        } else if let Some(b) = cur_bullet.as_mut() {
                            b.head = parse_para_head_attrs(&e, 1);
                        }
                    }
                    "bullet" => {
                        let id = attr_u16(&e, "id").unwrap_or(ext.rich_bullets.len() as u16);
                        let rb = parse_bullet_start(&e, id);
                        info.bullets.push(rb.to_legacy());
                        ext.rich_bullets.push(rb);
                    }
                    "memoPr" => {
                        ext.memo_shapes
                            .push(parse_memo_pr(&e, ext.memo_shapes.len() as u16));
                    }
                    "trackChange" => {
                        ext.track_changes
                            .push(parse_track_change(&e, ext.track_changes.len() as u32));
                    }
                    "trackChangeAuthor" => {
                        ext.track_change_authors.push(parse_track_change_author(
                            &e,
                            ext.track_change_authors.len() as u32,
                        ));
                    }
                    "trackChangeConfig" | "trackchageConfig" => {
                        ext.track_change_config = Some(parse_track_change_config(&e));
                    }
                    "compatibleDocument" => {
                        let target = attr_str(&e, "targetProgram")
                            .map(|s| CompatibleTargetProgram::from_hwpx_str(&s))
                            .unwrap_or_default();
                        ext.compatible_document = Some(CompatibleDocument {
                            target_program: target,
                            layout_compatibility: None,
                            raw_data: None,
                        });
                    }
                    "layoutCompatibility" => {
                        if let Some(c) = cur_compat.as_mut() {
                            c.layout_compatibility = Some(LayoutCompatibility::default());
                        }
                    }
                    "refList" | "fontfaces" | "borderFills" | "charProperties"
                    | "tabProperties" | "numberings" | "bullets" | "paraProperties" | "styles"
                    | "memoProperties" | "trackChanges" | "trackChangeAuthors"
                    | "forbiddenWordList" | "docOption" | "linkinfo" | "fillBrush" => {}
                    _ => {
                        if in_layout_compat {
                            apply_layout_compat_flag(&name, &mut layout_compat);
                        } else if let Some(fb) = fill_builder.as_mut() {
                            fb.handle_element(&name, &e, bin_lookup);
                        } else if cur_bullet.is_some() && name == "img" {
                            if let Some(b) = cur_bullet.as_mut() {
                                b.image_fill =
                                    Some(parse_img_element(&e, ImageFillMode::Total, bin_lookup));
                            }
                        } else if !handle_inner_element(
                            &name,
                            &e,
                            &mut cur_char,
                            &mut cur_para,
                            &mut cur_bf,
                            &mut info,
                            &mut ext,
                        ) && cur_char.is_none()
                            && cur_para.is_none()
                            && cur_bf.is_none()
                            && cur_font.is_none()
                            && cur_tab.is_none()
                            && cur_num.is_none()
                            && cur_bullet.is_none()
                        {
                            preservation
                                .unknown_xml_elements
                                .push(UnknownCapture::from_empty(&e));
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                let t: &str = e.as_ref();
                if let Some(cap) = unknown_capture.as_mut() {
                    cap.push_text(t);
                    buf.clear();
                    continue;
                }
                if is_switch_skipping(&switch_stack) {
                    buf.clear();
                    continue;
                }
                if cur_para_head.is_some() {
                    para_head_buf.push_str(t);
                } else if in_forbidden_word {
                    cur_forbidden_word_buf.push_str(t);
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if let Some(t) = crate::zip_util::resolve_xml_general_ref(&e) {
                    if let Some(cap) = unknown_capture.as_mut() {
                        cap.push_text(&t);
                        buf.clear();
                        continue;
                    }
                    if is_switch_skipping(&switch_stack) {
                        buf.clear();
                        continue;
                    }
                    if cur_para_head.is_some() {
                        para_head_buf.push_str(&t);
                    } else if in_forbidden_word {
                        cur_forbidden_word_buf.push_str(&t);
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

                match name.as_str() {
                    "fontface" => cur_script = None,
                    "font" => {
                        if let Some(face) = cur_font.take() {
                            let script = face.script;
                            push_font(face, script, &mut info, &mut ext);
                        }
                    }
                    "charPr" => {
                        if let Some(cs) = cur_char.take() {
                            info.char_shapes.push(cs);
                        }
                    }
                    "paraPr" => {
                        if let Some(ps) = cur_para.take() {
                            info.para_shapes.push(ps);
                        }
                    }
                    "fillBrush" => {
                        if let (Some(bf), Some(fb)) = (cur_bf.as_mut(), fill_builder.take()) {
                            bf.fill = fb.build();
                        }
                    }
                    "borderFill" => {
                        if let Some(rbf) = cur_bf.take() {
                            info.border_fills.push(rbf.to_legacy());
                            ext.rich_border_fills.push(rbf);
                        }
                    }
                    "tabPr" => {
                        if let Some(td) = cur_tab.take() {
                            info.tab_defs.push(td.to_legacy());
                            ext.rich_tab_defs.push(td);
                        }
                    }
                    "paraHead" => {
                        if let Some((mut head, idx, is_bullet)) = cur_para_head.take() {
                            head.format_string = std::mem::take(&mut para_head_buf);
                            if is_bullet {
                                if let Some(b) = cur_bullet.as_mut() {
                                    b.head = head;
                                }
                            } else if let Some(num) = cur_num.as_mut()
                                && idx < 10
                            {
                                num.levels[idx] = head;
                            }
                        }
                    }
                    "numbering" => {
                        if let Some(mut num) = cur_num.take() {
                            let all_empty = num.levels.iter().all(|l| l.format_string.is_empty());
                            if all_empty {
                                num.levels[0].format_string = "^1.".to_string();
                                num.levels[1].format_string = "^2)".to_string();
                                num.levels[2].format_string = "(^3)".to_string();
                            }
                            let formats: Vec<String> = num
                                .levels
                                .iter()
                                .take(7)
                                .map(|l| l.format_string.clone())
                                .collect();
                            let legacy = NumberingDef {
                                id: num.id,
                                start: num.start,
                                formats,
                            };
                            info.numberings.push(legacy);
                            ext.rich_numberings.push(num);
                        }
                    }
                    "bullet" => {
                        if let Some(rb) = cur_bullet.take() {
                            info.bullets.push(rb.to_legacy());
                            ext.rich_bullets.push(rb);
                        }
                    }
                    "forbiddenWord" => {
                        in_forbidden_word = false;
                        let w = std::mem::take(&mut cur_forbidden_word_buf);
                        if !w.is_empty() {
                            forbidden_words.push(w);
                        }
                    }
                    "forbiddenWordList" => {
                        in_forbidden_list = false;
                        if !forbidden_words.is_empty() {
                            let leading = forbidden_words.first().cloned().unwrap_or_default();
                            let following = forbidden_words.get(1).cloned().unwrap_or_default();
                            ext.forbidden_chars = Some(ForbiddenChar {
                                leading_forbidden: leading,
                                following_forbidden: following,
                                raw_data: None,
                            });
                        }
                    }
                    "layoutCompatibility" => {
                        in_layout_compat = false;
                        if let Some(c) = cur_compat.as_mut() {
                            c.layout_compatibility = Some(layout_compat);
                        }
                    }
                    "compatibleDocument" => {
                        if let Some(c) = cur_compat.take() {
                            ext.compatible_document = Some(c);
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

    // Fallback to first non-empty script bucket if Hangul fontface was absent.
    if info.fonts.is_empty() {
        for script in ScriptGroup::ALL {
            let bucket = ext.fonts_by_script.bucket(script);
            if !bucket.is_empty() {
                info.fonts = bucket.to_vec();
                break;
            }
        }
    }
    if info.fonts.is_empty() {
        info.fonts = DocInfo::default().fonts;
    }
    if info.char_shapes.is_empty() {
        info.char_shapes = DocInfo::default().char_shapes;
    }
    if info.para_shapes.is_empty() {
        info.para_shapes = DocInfo::default().para_shapes;
    }
    if info.border_fills.is_empty() {
        info.border_fills = DocInfo::default().border_fills;
        ext.rich_border_fills = info.border_fills.iter().map(RichBorderFill::from).collect();
    }
    if info.tab_defs.is_empty() {
        info.tab_defs = DocInfo::default().tab_defs;
        ext.rich_tab_defs = info.tab_defs.iter().map(RichTabDef::from).collect();
    }
    if info.numberings.is_empty() {
        info.numberings = DocInfo::default().numberings;
        ext.rich_numberings = info.numberings.iter().map(RichNumberingDef::from).collect();
    }
    if info.bullets.is_empty() {
        info.bullets = DocInfo::default().bullets;
        ext.rich_bullets = info.bullets.iter().map(RichBulletDef::from).collect();
    }

    Ok(ParsedHeader {
        doc_info: info,
        doc_info_ext: ext,
        doc_properties: doc_props,
        preservation,
    })
}

fn push_font(face: FontFace, script: ScriptGroup, info: &mut DocInfo, ext: &mut DocInfoExt) {
    if matches!(script, ScriptGroup::Hangul) {
        info.fonts.push(face.clone());
    }
    ext.fonts_by_script.bucket_mut(script).push(face);
}

fn apply_begin_num(e: &BytesStart<'_>, props: &mut DocProperties) {
    if let Some(v) = attr_u16(e, "page") {
        props.page_start_num = v;
    }
    if let Some(v) = attr_u16(e, "footnote") {
        props.footnote_start_num = v;
    }
    if let Some(v) = attr_u16(e, "endnote") {
        props.endnote_start_num = v;
    }
    if let Some(v) = attr_u16(e, "pic") {
        props.picture_start_num = v;
    }
    if let Some(v) = attr_u16(e, "tbl") {
        props.table_start_num = v;
    }
    if let Some(v) = attr_u16(e, "equation") {
        props.equation_start_num = v;
    }
}

fn parse_font_start(e: &BytesStart<'_>, script: ScriptGroup, fallback_id: u16) -> FontFace {
    let id = attr_u16(e, "id").unwrap_or(fallback_id);
    let face_name = attr_str(e, "face").unwrap_or_else(|| "함초롬바탕".to_string());
    let mut face = FontFace::new(id, face_name).with_script(script);
    if let Some(t) = attr_str(e, "type") {
        face.font_type = FontType::from_hwpx_str(&t);
    }
    face.is_embedded = attr_bool(e, "isEmbedded").unwrap_or(false);
    face.bin_item_id_ref = attr_str(e, "binaryItemIDRef").filter(|s| !s.is_empty());
    face
}

fn apply_subst_font(e: &BytesStart<'_>, face: &mut FontFace) {
    let subst_name = attr_str(e, "face").unwrap_or_default();
    let subst_type = attr_str(e, "type")
        .map(|t| FontType::from_hwpx_str(&t))
        .unwrap_or_default();
    let is_embedded = attr_bool(e, "isEmbedded").unwrap_or(false);
    let bin_item_id_ref = attr_str(e, "binaryItemIDRef").filter(|s| !s.is_empty());
    face.alternate = if subst_name.is_empty() {
        None
    } else {
        Some(subst_name.clone())
    };
    face.alt_font_type = Some(subst_type);
    face.subst_font = Some(SubstFont {
        face: subst_name,
        font_type: subst_type,
        is_embedded,
        bin_item_id_ref,
    });
}

fn parse_panose_attrs(e: &BytesStart<'_>) -> PanoseInfo {
    let family_type = attr_str(e, "familyType")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "FCAT_UNKNOWN" => 0,
            "FCAT_MYUNGJO" => 1,
            "FCAT_GOTHIC" => 2,
            "FCAT_SSERIF" => 3,
            "FCAT_BRUSHSCRIPT" => 4,
            "FCAT_DECORATIVE" => 5,
            "FCAT_NONRECTMJ" => 6,
            "FCAT_NONRECTGT" => 7,
            other => other.parse::<u8>().unwrap_or(0),
        })
        .unwrap_or(0);
    PanoseInfo {
        family_type,
        serif_style: attr_u16(e, "serifStyle").unwrap_or(0).min(255) as u8,
        weight: attr_u16(e, "weight").unwrap_or(0).min(255) as u8,
        proportion: attr_u16(e, "proportion").unwrap_or(0).min(255) as u8,
        contrast: attr_u16(e, "contrast").unwrap_or(0).min(255) as u8,
        stroke_variation: attr_u16(e, "strokeVariation").unwrap_or(0).min(255) as u8,
        arm_style: attr_u16(e, "armStyle").unwrap_or(0).min(255) as u8,
        letterform: attr_u16(e, "letterform").unwrap_or(0).min(255) as u8,
        midline: attr_u16(e, "midline").unwrap_or(0).min(255) as u8,
        x_height: attr_u16(e, "xHeight").unwrap_or(0).min(255) as u8,
    }
}

fn parse_char_pr_start(e: &BytesStart<'_>, id: u16) -> CharShape {
    let height = attr_i32(e, "height").unwrap_or(1000);
    let text_color =
        parse_color_opt(attr_str(e, "textColor").as_deref()).unwrap_or(ColorRef::BLACK);
    let shade_color = parse_color_opt(attr_str(e, "shadeColor").as_deref());
    let use_font_space = attr_bool(e, "useFontSpace").unwrap_or(false);
    let use_kerning = attr_bool(e, "useKerning").unwrap_or(false);
    let sym_mark = attr_str(e, "symMark")
        .map(|s| SymMark::from_hwpx_str(&s))
        .unwrap_or_default();
    let border_fill_id = attr_u16(e, "borderFillIDRef");
    CharShape {
        id,
        base_size: HwpUnit::new(height),
        text_color,
        shade_color,
        use_font_space,
        use_kerning,
        sym_mark,
        border_fill_id,
        ..CharShape::default()
    }
}

fn parse_para_pr_start(e: &BytesStart<'_>, id: u16) -> ParaShape {
    let tab_def_id = attr_u16(e, "tabPrIDRef").unwrap_or(0);
    let condense = attr_u16(e, "condense").unwrap_or(0).min(75) as u8;
    let font_line_height = attr_bool(e, "fontLineHeight").unwrap_or(false);
    let snap_to_grid = attr_bool(e, "snapToGrid").unwrap_or(true);
    let suppress_line_numbers = attr_bool(e, "suppressLineNumbers").unwrap_or(false);
    ParaShape {
        id,
        tab_def_id,
        condense,
        font_line_height,
        snap_to_grid,
        suppress_line_numbers,
        ..ParaShape::default()
    }
}

fn parse_border_fill_start(e: &BytesStart<'_>, id: u16) -> RichBorderFill {
    let three_d = attr_bool(e, "threeD").unwrap_or(false);
    let shadow = attr_bool(e, "shadow").unwrap_or(false);
    let center_line = attr_str(e, "centerLine")
        .map(|s| CenterLineKind::from_hwpx_str(&s))
        .unwrap_or_default();
    let break_cell_separate_line = attr_bool(e, "breakCellSeparateLine").unwrap_or(false);
    RichBorderFill {
        id,
        three_d,
        shadow,
        center_line,
        break_cell_separate_line,
        ..RichBorderFill::default()
    }
}

fn parse_tab_pr_start(e: &BytesStart<'_>, id: u16) -> RichTabDef {
    RichTabDef {
        id,
        auto_tab_left: attr_bool(e, "autoTabLeft").unwrap_or(false),
        auto_tab_right: attr_bool(e, "autoTabRight").unwrap_or(false),
        stops: Vec::new(),
        raw_data: None,
    }
}

fn parse_xml_tab_stop(e: &BytesStart<'_>) -> RichTabStop {
    let position = HwpUnit::new(attr_i32(e, "pos").unwrap_or(0));
    let align = match attr_str(e, "type")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "RIGHT" => TabAlign::Right,
        "CENTER" => TabAlign::Center,
        "DECIMAL" => TabAlign::Decimal,
        _ => TabAlign::Left,
    };
    let leader = attr_str(e, "leader")
        .map(|s| BorderLineStyle::from_hwpx_str(&s))
        .unwrap_or(BorderLineStyle::None);
    RichTabStop {
        position,
        align,
        leader,
    }
}

fn parse_para_head_attrs(e: &BytesStart<'_>, level: u8) -> NumberingLevel {
    let align = match attr_str(e, "align")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "CENTER" => NumberingAlign::Center,
        "RIGHT" => NumberingAlign::Right,
        _ => NumberingAlign::Left,
    };
    let use_inst_width = attr_bool(e, "useInstWidth").unwrap_or(true);
    let auto_indent = attr_bool(e, "autoIndent").unwrap_or(true);
    let text_offset_type = match attr_str(e, "textOffsetType")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "HWPUNIT" => TextOffsetType::HwpUnit,
        _ => TextOffsetType::Percent,
    };
    let width_adjust = HwpUnit::new(attr_i32(e, "widthAdjust").unwrap_or(0));
    let text_distance = HwpUnit::new(attr_i32(e, "textOffset").unwrap_or(50));
    let char_shape_id = attr_u32(e, "charPrIDRef").unwrap_or(NumberingLevel::INHERIT_CHAR_SHAPE);
    let num_format = attr_str(e, "numFormat")
        .map(|s| NumberFormat::from_hwpx_str(&s))
        .unwrap_or(NumberFormat::Digit);
    let start_number = attr_u32(e, "start").unwrap_or(1);
    NumberingLevel {
        level,
        align,
        use_inst_width,
        auto_indent,
        text_offset_type,
        width_adjust,
        text_distance,
        char_shape_id,
        num_format,
        format_string: String::new(),
        start_number,
    }
}

fn parse_bullet_start(e: &BytesStart<'_>, id: u16) -> RichBulletDef {
    let bullet_char = attr_str(e, "char")
        .and_then(|s| s.chars().next())
        .unwrap_or('•');
    let check_bullet_char = attr_str(e, "checkedChar").and_then(|s| s.chars().next());
    let use_image = attr_bool(e, "useImage").unwrap_or(false);
    RichBulletDef {
        id,
        head: NumberingLevel::for_level(1, "", NumberFormat::Digit),
        bullet_char,
        check_bullet_char,
        use_image,
        image_fill: None,
        raw_data: None,
    }
}

fn parse_memo_pr(e: &BytesStart<'_>, fallback_id: u16) -> MemoShape {
    let id = attr_u16(e, "id").unwrap_or(fallback_id);
    let width = HwpUnit::new(attr_i32(e, "width").unwrap_or(11906));
    let line_type = attr_str(e, "lineType")
        .map(|s| BorderLineStyle::from_hwpx_str(&s))
        .unwrap_or(BorderLineStyle::Solid);
    let line_width = attr_str(e, "lineWidth")
        .map(|s| parse_line_width_attr(&s))
        .unwrap_or_else(|| HwpUnit::from_mm(0.12));
    let line_color =
        parse_color_opt(attr_str(e, "lineColor").as_deref()).unwrap_or(ColorRef::rgb(200, 180, 90));
    let fill_color = parse_color_opt(attr_str(e, "fillColor").as_deref())
        .unwrap_or(ColorRef::rgb(255, 250, 210));
    let active_color = parse_color_opt(attr_str(e, "activeColor").as_deref())
        .unwrap_or(ColorRef::rgb(255, 235, 140));
    let memo_type = attr_str(e, "memoType")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "NORMAL" | "NOMAL" => 0,
            other => other.parse::<u32>().unwrap_or(0),
        })
        .unwrap_or(0);
    MemoShape {
        id,
        width,
        line_type,
        line_width,
        line_color,
        fill_color,
        active_color,
        memo_type,
        raw_data: None,
    }
}

fn parse_track_change(e: &BytesStart<'_>, fallback_id: u32) -> TrackChange {
    TrackChange {
        id: attr_u32(e, "id").unwrap_or(fallback_id),
        kind: attr_str(e, "type")
            .map(|s| TrackChangeKind::from_hwpx_str(&s))
            .unwrap_or(TrackChangeKind::Insert),
        date: attr_str(e, "date").unwrap_or_default(),
        author_id: attr_u32(e, "authorID").unwrap_or(0),
        hide: attr_bool(e, "hide").unwrap_or(false),
        char_shape_id: attr_u16(e, "charshapeID").or_else(|| attr_u16(e, "charShapeID")),
        para_shape_id: attr_u16(e, "parashapeID").or_else(|| attr_u16(e, "paraShapeID")),
        raw_data: None,
    }
}

fn parse_track_change_author(e: &BytesStart<'_>, fallback_id: u32) -> TrackChangeAuthor {
    TrackChangeAuthor {
        id: attr_u32(e, "id").unwrap_or(fallback_id),
        name: attr_str(e, "name").unwrap_or_default(),
        mark: attr_bool(e, "mark").unwrap_or(true),
        color: parse_color_opt(attr_str(e, "color").as_deref()),
        raw_data: None,
    }
}

fn parse_track_change_config(e: &BytesStart<'_>) -> TrackChangeConfig {
    TrackChangeConfig {
        flags: attr_u32(e, "flags").unwrap_or(0),
        ..TrackChangeConfig::default()
    }
}

fn apply_layout_compat_flag(name: &str, lc: &mut LayoutCompatibility) {
    // Map named OWPML `<hh:layoutCompatibility>` child flags deterministically onto the 5 u32 flag groups.
    let lower = name.to_ascii_lowercase();
    if lower.contains("char") || lower.contains("font") || lower.contains("space") {
        lc.char_flags |= 1 << (stable_flag_bit(&lower) % 32);
    } else if lower.contains("para") || lower.contains("line") || lower.contains("indent") {
        lc.para_flags |= 1 << (stable_flag_bit(&lower) % 32);
    } else if lower.contains("table") || lower.contains("cell") {
        lc.table_flags |= 1 << (stable_flag_bit(&lower) % 32);
    } else if lower.contains("note") {
        lc.footnote_flags |= 1 << (stable_flag_bit(&lower) % 32);
    } else {
        lc.object_flags |= 1 << (stable_flag_bit(&lower) % 32);
    }
}

fn stable_flag_bit(s: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in s.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    h
}

/// Returns `true` if the element was recognized and handled.
fn handle_inner_element(
    name: &str,
    e: &BytesStart<'_>,
    cur_char: &mut Option<CharShape>,
    cur_para: &mut Option<ParaShape>,
    cur_bf: &mut Option<RichBorderFill>,
    info: &mut DocInfo,
    ext: &mut DocInfoExt,
) -> bool {
    if let Some(cs) = cur_char.as_mut() {
        match name {
            "bold" => {
                cs.bold = true;
                return true;
            }
            "italic" => {
                cs.italic = true;
                return true;
            }
            "underline" => {
                let t = attr_str(e, "type").unwrap_or_default();
                let shape = attr_str(e, "shape")
                    .map(|s| BorderLineStyle::from_hwpx_str(&s))
                    .unwrap_or(BorderLineStyle::Solid);
                let color =
                    parse_color_opt(attr_str(e, "color").as_deref()).unwrap_or(cs.text_color);
                cs.underline = match t.to_ascii_uppercase().as_str() {
                    "BOTTOM" => UnderlineKind::Bottom,
                    "CENTER" if shape.is_valid_center_underline() => UnderlineKind::Center,
                    "TOP" => UnderlineKind::Top,
                    _ => UnderlineKind::None,
                };
                cs.underline_shape = if matches!(cs.underline, UnderlineKind::None) {
                    BorderLineStyle::None
                } else {
                    shape
                };
                cs.underline_color = color;
                if matches!(cs.underline, UnderlineKind::Top) {
                    cs.overline_shape = cs.underline_shape;
                    cs.overline_color = color;
                }
                return true;
            }
            "overline" => {
                let shape = attr_str(e, "shape")
                    .or_else(|| attr_str(e, "type"))
                    .map(|s| BorderLineStyle::from_hwpx_str(&s))
                    .unwrap_or(BorderLineStyle::Solid);
                cs.overline_shape = shape;
                if let Some(c) = parse_color_opt(attr_str(e, "color").as_deref()) {
                    cs.overline_color = c;
                }
                return true;
            }
            "strikeout" => {
                let shape_str = attr_str(e, "shape").unwrap_or_default();
                let upper = shape_str.trim().to_ascii_uppercase();
                // Spec §4.4: treat `shape="NONE"` or `shape="3D"` as inactive;
                // accept `CONTINUOUS` as `Solid` (Hancom OWPML strikeout literal).
                if upper.is_empty() || upper == "NONE" || upper == "3D" {
                    cs.strikeout = false;
                    cs.strikeout_shape = BorderLineStyle::None;
                } else {
                    let style = if upper == "CONTINUOUS" {
                        BorderLineStyle::Solid
                    } else {
                        BorderLineStyle::from_hwpx_str(&upper)
                    };
                    if style.is_valid_strikeout() {
                        cs.strikeout = true;
                        cs.strikeout_shape = style;
                    } else {
                        cs.strikeout = false;
                        cs.strikeout_shape = BorderLineStyle::None;
                    }
                }
                if let Some(c) = parse_color_opt(attr_str(e, "color").as_deref()) {
                    cs.strikeout_color = c;
                }
                return true;
            }
            "outline" => {
                let ot = attr_str(e, "type")
                    .map(|s| OutlineType::from_hwpx_str(&s))
                    .unwrap_or(OutlineType::None);
                cs.outline_type = ot;
                cs.outline = !matches!(ot, OutlineType::None);
                return true;
            }
            "shadow" => {
                let st = attr_str(e, "type")
                    .map(|s| ShadowType::from_hwpx_str(&s))
                    .unwrap_or(ShadowType::None);
                cs.shadow_type = st;
                cs.shadow = !matches!(st, ShadowType::None);
                if let Some(ox) = attr_i32(e, "offsetX") {
                    cs.shadow_offset_x = ox.clamp(-100, 100) as i8;
                }
                if let Some(oy) = attr_i32(e, "offsetY") {
                    cs.shadow_offset_y = oy.clamp(-100, 100) as i8;
                }
                if let Some(c) = parse_color_opt(attr_str(e, "color").as_deref()) {
                    cs.shadow_color = c;
                }
                return true;
            }
            "emboss" => {
                cs.emboss = true;
                return true;
            }
            "engrave" => {
                cs.engrave = true;
                return true;
            }
            "supscript" | "superscript" => {
                cs.superscript = true;
                return true;
            }
            "subscript" => {
                cs.subscript = true;
                return true;
            }
            "fontRef" => {
                for (idx, attr_name) in SCRIPT_ATTRS.iter().enumerate() {
                    if let Some(v) = attr_u16(e, attr_name) {
                        cs.font_ids[idx] = v;
                    }
                }
                return true;
            }
            "ratio" => {
                // Omitted or zero <hh:ratio> defaults to 100 per OWPML erratum (never 0).
                for (idx, attr_name) in SCRIPT_ATTRS.iter().enumerate() {
                    let r = attr_u16(e, attr_name).unwrap_or(100);
                    let clamped = if r == 0 { 100 } else { r.min(255) as u8 };
                    cs.ratios[idx] = clamped;
                }
                cs.ratio_percent = u16::from(cs.ratios[0]);
                return true;
            }
            "relSz" => {
                // Omitted or zero <hh:relSz> defaults to 100 per OWPML erratum.
                for (idx, attr_name) in SCRIPT_ATTRS.iter().enumerate() {
                    let r = attr_u16(e, attr_name).unwrap_or(100);
                    cs.rel_sizes[idx] = if r == 0 { 100 } else { r.min(255) as u8 };
                }
                return true;
            }
            "spacing" => {
                for (idx, attr_name) in SCRIPT_ATTRS.iter().enumerate() {
                    if let Some(s) = attr_i32(e, attr_name) {
                        cs.spacings[idx] = s.clamp(-128, 127) as i8;
                    }
                }
                cs.spacing_percent = i16::from(cs.spacings[0]);
                return true;
            }
            "offset" => {
                for (idx, attr_name) in SCRIPT_ATTRS.iter().enumerate() {
                    if let Some(o) = attr_i32(e, attr_name) {
                        cs.char_offsets[idx] = o.clamp(-100, 100) as i8;
                    }
                }
                return true;
            }
            _ => {}
        }
    }

    if let Some(ps) = cur_para.as_mut() {
        match name {
            "align" => {
                if let Some(h) = attr_str(e, "horizontal") {
                    ps.alignment = Alignment::from_hwpx_str(&h);
                }
                if let Some(v) = attr_str(e, "vertical") {
                    ps.vertical_align = ParaVerticalAlign::from_hwpx_str(&v);
                }
                return true;
            }
            "breakSetting" => {
                if let Some(bl) = attr_str(e, "breakLatinWord") {
                    ps.break_latin_word = BreakLatinWord::from_hwpx_str(&bl);
                }
                if let Some(bnl) = attr_str(e, "breakNonLatinWord") {
                    // Critical OWPML inversion: KEEP_WORD -> Char, BREAK_WORD -> Word!
                    ps.break_non_latin_word = BreakNonLatinWord::from_hwpx_str(&bnl);
                }
                if let Some(v) = attr_bool(e, "widowOrphan") {
                    ps.widow_orphan = v;
                }
                if let Some(v) = attr_bool(e, "keepWithNext") {
                    ps.keep_with_next = v;
                }
                if let Some(v) = attr_bool(e, "keepLines") {
                    ps.keep_lines_together = v;
                }
                if let Some(v) = attr_bool(e, "pageBreakBefore") {
                    ps.page_break_before = v;
                }
                if let Some(lw) = attr_str(e, "lineWrap") {
                    ps.single_line =
                        lw.eq_ignore_ascii_case("SQUEEZE") || lw.eq_ignore_ascii_case("NOBREAK");
                }
                return true;
            }
            "autoSpacing" => {
                if let Some(v) = attr_bool(e, "eAsianEng") {
                    ps.auto_space_ea_en = v;
                }
                if let Some(v) = attr_bool(e, "eAsianNum") {
                    ps.auto_space_ea_num = v;
                }
                return true;
            }
            "left" => {
                if let Some(v) = attr_i32(e, "value") {
                    ps.margin_left = HwpUnit::new(v);
                }
                if is_char_unit(e) {
                    ps.unit_provenance
                        .get_or_insert_with(HwpUnitCharProvenance::default)
                        .left_is_char = true;
                }
                return true;
            }
            "right" => {
                if let Some(v) = attr_i32(e, "value") {
                    ps.margin_right = HwpUnit::new(v);
                }
                if is_char_unit(e) {
                    ps.unit_provenance
                        .get_or_insert_with(HwpUnitCharProvenance::default)
                        .right_is_char = true;
                }
                return true;
            }
            "intent" | "indent" => {
                if let Some(v) = attr_i32(e, "value") {
                    ps.indent = HwpUnit::new(v);
                }
                if is_char_unit(e) {
                    ps.unit_provenance
                        .get_or_insert_with(HwpUnitCharProvenance::default)
                        .indent_is_char = true;
                }
                return true;
            }
            "prev" => {
                if let Some(v) = attr_i32(e, "value") {
                    ps.space_before = HwpUnit::new(v);
                }
                if is_char_unit(e) {
                    ps.unit_provenance
                        .get_or_insert_with(HwpUnitCharProvenance::default)
                        .prev_is_char = true;
                }
                return true;
            }
            "next" => {
                if let Some(v) = attr_i32(e, "value") {
                    ps.space_after = HwpUnit::new(v);
                }
                if is_char_unit(e) {
                    ps.unit_provenance
                        .get_or_insert_with(HwpUnitCharProvenance::default)
                        .next_is_char = true;
                }
                return true;
            }
            "lineSpacing" => {
                if let Some(t) = attr_str(e, "type") {
                    ps.line_spacing_kind = match t.to_ascii_uppercase().as_str() {
                        "FIXED" => LineSpacingKind::Fixed,
                        "BETWEEN_LINES" => LineSpacingKind::BetweenLines,
                        "AT_LEAST" => LineSpacingKind::AtLeast,
                        _ => LineSpacingKind::Percent,
                    };
                }
                if let Some(v) = attr_i32(e, "value") {
                    ps.line_spacing_value = v;
                }
                return true;
            }
            "border" => {
                if let Some(id) = attr_u16(e, "borderFillIDRef") {
                    ps.border_fill_id = id;
                }
                ps.border_spacing = Margins {
                    left: HwpUnit::new(attr_i32(e, "offsetLeft").unwrap_or(0)),
                    right: HwpUnit::new(attr_i32(e, "offsetRight").unwrap_or(0)),
                    top: HwpUnit::new(attr_i32(e, "offsetTop").unwrap_or(0)),
                    bottom: HwpUnit::new(attr_i32(e, "offsetBottom").unwrap_or(0)),
                };
                if let Some(c) = attr_bool(e, "connect") {
                    ps.border_connect = c;
                }
                if let Some(im) = attr_bool(e, "ignoreMargin") {
                    ps.border_ignore_margin = im;
                }
                return true;
            }
            "heading" => {
                if let Some(t) = attr_str(e, "type") {
                    ps.heading_kind = match t.to_ascii_uppercase().as_str() {
                        "OUTLINE" => HeadingKind::Outline,
                        "NUMBER" => HeadingKind::Number,
                        "BULLET" => HeadingKind::Bullet,
                        _ => HeadingKind::None,
                    };
                }
                if let Some(id) = attr_u16(e, "idRef") {
                    ps.heading_id = id;
                }
                if let Some(lvl) = attr_u16(e, "level") {
                    ps.heading_level = lvl as u8;
                }
                return true;
            }
            _ => {}
        }
    }

    if let Some(bf) = cur_bf.as_mut() {
        match name {
            "leftBorder" => {
                bf.left = parse_xml_rich_border(e);
                return true;
            }
            "rightBorder" => {
                bf.right = parse_xml_rich_border(e);
                return true;
            }
            "topBorder" => {
                bf.top = parse_xml_rich_border(e);
                return true;
            }
            "bottomBorder" => {
                bf.bottom = parse_xml_rich_border(e);
                return true;
            }
            "diagonal" => {
                bf.diagonal_edge = parse_xml_rich_border(e);
                return true;
            }
            "slash" => {
                bf.slash_diagonal = parse_diagonal_spec(e);
                return true;
            }
            "backSlash" => {
                bf.backslash_diagonal = parse_diagonal_spec(e);
                return true;
            }
            _ => {}
        }
    }

    if name == "style" {
        let id = attr_u16(e, "id").unwrap_or(info.styles.len() as u16);
        let local_name = attr_str(e, "name").unwrap_or_default();
        let english_name = attr_str(e, "engName").unwrap_or_default();
        let para_shape_id = attr_u16(e, "paraPrIDRef").unwrap_or(0);
        let char_shape_id = attr_u16(e, "charPrIDRef").unwrap_or(0);
        let kind = match attr_str(e, "type")
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "CHAR" => StyleKind::Char,
            _ => StyleKind::Para,
        };
        let next_style_id = attr_u16(e, "nextStyleIDRef").unwrap_or(id).min(255) as u8;
        let lang_id = attr_i32(e, "langID").unwrap_or(1042) as i16;
        let lock_form = attr_bool(e, "lockForm").unwrap_or(false);

        info.styles.push(StyleDef {
            id,
            name: local_name.clone(),
            english_name: english_name.clone(),
            para_shape_id,
            char_shape_id,
        });
        ext.rich_styles.push(RichStyleDef {
            id,
            local_name,
            english_name,
            kind,
            next_style_id,
            lang_id,
            para_shape_id,
            char_shape_id,
            lock_form,
            raw_data: None,
        });
        return true;
    }

    false
}

const SCRIPT_ATTRS: [&str; 7] = [
    "hangul", "latin", "hanja", "japanese", "other", "symbol", "user",
];

fn is_char_unit(e: &BytesStart<'_>) -> bool {
    attr_str(e, "unit")
        .map(|u| u.eq_ignore_ascii_case("CHAR"))
        .unwrap_or(false)
}

fn parse_diagonal_spec(e: &BytesStart<'_>) -> DiagonalSpec {
    DiagonalSpec {
        shape: attr_str(e, "type")
            .map(|s| DiagonalShape::from_hwpx_str(&s))
            .unwrap_or_default(),
        crooked: attr_bool(e, "Crooked")
            .or_else(|| attr_bool(e, "crooked"))
            .unwrap_or(false),
        is_counter: attr_bool(e, "isCounter").unwrap_or(false),
    }
}

/// Parse an XML border edge into full 18-variant `RichBorderEdge`.
pub(crate) fn parse_xml_rich_border(e: &BytesStart<'_>) -> RichBorderEdge {
    let style = attr_str(e, "type")
        .map(|s| BorderLineStyle::from_hwpx_str(&s))
        .unwrap_or(BorderLineStyle::Solid);
    let width = attr_str(e, "width")
        .map(|w| parse_line_width_attr(&w))
        .unwrap_or_else(|| HwpUnit::from_mm(0.12));
    let color = parse_color_opt(attr_str(e, "color").as_deref()).unwrap_or(ColorRef::BLACK);
    RichBorderEdge {
        style,
        width,
        color,
    }
}

/// Backward-compatible border edge parser.
#[allow(dead_code)]
pub(crate) fn parse_xml_border(e: &BytesStart<'_>) -> BorderEdge {
    parse_xml_rich_border(e).to_legacy_edge()
}

/// Parse border width written as `"0.12 mm"`, `"0.4mm"`, or HWP5 width index / HWPUNIT integer.
pub(crate) fn parse_line_width_attr(raw: &str) -> HwpUnit {
    let trimmed = raw.trim();
    if let Some(mm_str) = trimmed
        .strip_suffix("mm")
        .or_else(|| trimmed.strip_suffix("MM"))
        && let Ok(mm) = mm_str.trim().parse::<f64>()
    {
        return HwpUnit::from_mm(mm);
    }
    if let Ok(idx) = trimmed.parse::<u8>()
        && idx <= 15
    {
        return BorderLineStyle::width_from_hwp5_index(idx);
    }
    if let Ok(raw_u) = trimmed.parse::<i32>() {
        return HwpUnit::new(raw_u);
    }
    HwpUnit::from_mm(0.12)
}

/// Incremental builder for `<hc:fillBrush>` supporting solid/hatch, gradient, image, and composite fills.
#[derive(Debug, Default)]
pub(crate) struct FillBrushBuilder {
    solid: Option<SolidFill>,
    gradient: Option<GradientFill>,
    image: Option<ImageFill>,
    pending_img_mode: Option<ImageFillMode>,
}

impl FillBrushBuilder {
    pub(crate) fn handle_element(
        &mut self,
        name: &str,
        e: &BytesStart<'_>,
        bin_lookup: &HashMap<String, u16>,
    ) -> bool {
        match name {
            "winBrush" => {
                let background_color = parse_color_opt(attr_str(e, "faceColor").as_deref());
                let pattern_color = parse_color_opt(attr_str(e, "hatchColor").as_deref());
                // Spec §4.4: omitted `<hh:hatchStyle>` -> None (`-1`).
                let hatch_style =
                    attr_str(e, "hatchStyle").and_then(|s| HatchStyle::from_hwpx_str(&s));
                let alpha = parse_alpha_attr(e);
                self.solid = Some(SolidFill {
                    background_color,
                    pattern_color,
                    hatch_style,
                    alpha,
                });
                true
            }
            "gradation" => {
                let kind = attr_str(e, "type")
                    .map(|s| GradientKind::from_hwpx_str(&s))
                    .unwrap_or_default();
                let angle_deg = attr_i32(e, "angle").unwrap_or(0) as i16;
                let center_x = attr_i32(e, "centerX").unwrap_or(50) as i16;
                let center_y = attr_i32(e, "centerY").unwrap_or(50) as i16;
                let step = attr_u16(e, "step").unwrap_or(255);
                let blur = attr_u16(e, "blur").unwrap_or(0);
                let step_center = attr_u16(e, "stepCenter").unwrap_or(50).min(100) as u8;
                let alpha = parse_alpha_attr(e);
                self.gradient = Some(GradientFill {
                    kind,
                    angle_deg,
                    center_x,
                    center_y,
                    step,
                    blur,
                    step_center,
                    colors: Vec::new(),
                    positions: Vec::new(),
                    alpha,
                });
                true
            }
            "color" => {
                if let Some(grad) = self.gradient.as_mut() {
                    if let Some(c) = parse_color_opt(attr_str(e, "value").as_deref()) {
                        grad.colors.push(c);
                    }
                    if let Some(pos) = attr_i32(e, "pos") {
                        grad.positions.push(pos);
                    }
                    return true;
                }
                false
            }
            "imgBrush" => {
                let mode = attr_str(e, "mode")
                    .map(|s| ImageFillMode::from_hwpx_str(&s))
                    .unwrap_or(ImageFillMode::Total);
                self.pending_img_mode = Some(mode);
                true
            }
            "img" => {
                let mode = self.pending_img_mode.unwrap_or(ImageFillMode::Total);
                self.image = Some(parse_img_element(e, mode, bin_lookup));
                true
            }
            _ => false,
        }
    }

    pub(crate) fn build(self) -> FillBrush {
        match (self.solid, self.gradient, self.image) {
            (None, None, None) => FillBrush::None,
            (Some(s), None, None) => FillBrush::Solid(s),
            (None, Some(g), None) => FillBrush::Gradient(g),
            (None, None, Some(i)) => FillBrush::Image(i),
            (solid, gradient, image) => FillBrush::Composite {
                solid,
                gradient,
                image,
            },
        }
    }
}

pub(crate) fn parse_img_element(
    e: &BytesStart<'_>,
    mode: ImageFillMode,
    bin_lookup: &HashMap<String, u16>,
) -> ImageFill {
    let bin_data_id =
        resolve_bin_ref(attr_str(e, "binaryItemIDRef").as_deref(), bin_lookup).unwrap_or(0);
    let brightness = attr_i32(e, "bright").unwrap_or(0).clamp(-100, 100) as i8;
    let contrast = attr_i32(e, "contrast").unwrap_or(0).clamp(-100, 100) as i8;
    let effect = attr_str(e, "effect")
        .map(|s| ImageEffect::from_hwpx_str(&s))
        .unwrap_or_default();
    let alpha = parse_alpha_attr(e);
    ImageFill {
        mode,
        brightness,
        contrast,
        effect,
        bin_data_id,
        alpha,
    }
}

pub(crate) fn parse_alpha_attr(e: &BytesStart<'_>) -> u8 {
    if let Some(s) = attr_str(e, "alpha") {
        let trimmed = s.trim();
        if let Ok(v) = trimmed.parse::<u16>() {
            return v.min(255) as u8;
        }
        if let Ok(f) = trimmed.parse::<f32>() {
            if f <= 0.0 {
                return 0;
            }
            if f <= 1.0 {
                return (f * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            return f.round().clamp(0.0, 255.0) as u8;
        }
    }
    0
}

pub(crate) fn resolve_bin_ref(raw: Option<&str>, bin_lookup: &HashMap<String, u16>) -> Option<u16> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.trim_start_matches('/').to_ascii_lowercase();
    if let Some(&id) = bin_lookup.get(&lower) {
        return Some(id);
    }
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    if let Some(&id) = bin_lookup.get(short) {
        return Some(id);
    }
    let stem = short.rsplit_once('.').map(|(st, _)| st).unwrap_or(short);
    if let Some(&id) = bin_lookup.get(stem) {
        return Some(id);
    }
    if let Ok(n) = s.parse::<u16>() {
        return Some(n.max(1));
    }
    let digits: String = s.chars().skip_while(|c| !c.is_ascii_digit()).collect();
    digits.parse::<u16>().ok().map(|n| n.max(1))
}

// ── `<hp:switch>` Branch Selection ──────────────────────────────────────────

#[derive(Debug, Default)]
pub(crate) struct SwitchFrame {
    pub(crate) case_matched: bool,
    pub(crate) skipping: bool,
    pub(crate) skip_depth: usize,
}

pub(crate) fn handle_switch_start(
    name: &str,
    e: &BytesStart<'_>,
    stack: &mut Vec<SwitchFrame>,
) -> bool {
    if is_switch_skipping(stack) {
        return false;
    }
    match name {
        "switch" => {
            stack.push(SwitchFrame::default());
            true
        }
        "case" => {
            if let Some(frame) = stack.last_mut() {
                let req = attr_str(e, "required-namespace").unwrap_or_default();
                let supported = req.is_empty()
                    || req.contains("HwpUnitChar")
                    || req.contains("ooxmlchart")
                    || req.contains("hancom.co.kr");
                if !frame.case_matched && supported {
                    frame.case_matched = true;
                    frame.skipping = false;
                } else {
                    frame.skipping = true;
                    frame.skip_depth = 1;
                }
                return true;
            }
            false
        }
        "default" => {
            if let Some(frame) = stack.last_mut() {
                if frame.case_matched {
                    frame.skipping = true;
                    frame.skip_depth = 1;
                } else {
                    frame.skipping = false;
                }
                return true;
            }
            false
        }
        _ => false,
    }
}

pub(crate) fn handle_switch_end(name: &str, stack: &mut Vec<SwitchFrame>) -> bool {
    if let Some(frame) = stack.last_mut() {
        if frame.skipping {
            if frame.skip_depth > 1 {
                frame.skip_depth -= 1;
                return true;
            }
            frame.skipping = false;
            frame.skip_depth = 0;
            return true;
        }
        match name {
            "case" | "default" => return true,
            "switch" => {
                stack.pop();
                return true;
            }
            _ => {}
        }
    }
    false
}

pub(crate) fn is_switch_skipping(stack: &[SwitchFrame]) -> bool {
    stack.iter().any(|f| f.skipping)
}

// ── Raw Unknown XML Fragment Capture ────────────────────────────────────────

#[derive(Debug)]
pub(crate) struct UnknownCapture {
    tag_name: String,
    attributes: Vec<(String, String)>,
    raw_xml: String,
    depth: usize,
}

impl UnknownCapture {
    pub(crate) fn new(e: &BytesStart<'_>) -> Self {
        let tag_name = e.name().as_ref().to_string();
        let attributes = collect_attrs(e);
        let mut raw_xml = String::new();
        format_start_tag(&mut raw_xml, e, false);
        Self {
            tag_name,
            attributes,
            raw_xml,
            depth: 1,
        }
    }

    pub(crate) fn from_empty(e: &BytesStart<'_>) -> UnknownXmlElement {
        let tag_name = e.name().as_ref().to_string();
        let attributes = collect_attrs(e);
        let mut raw_xml = String::new();
        format_start_tag(&mut raw_xml, e, true);
        UnknownXmlElement {
            tag_name,
            attributes,
            raw_xml,
        }
    }

    pub(crate) fn push_start(&mut self, e: &BytesStart<'_>) {
        self.depth += 1;
        format_start_tag(&mut self.raw_xml, e, false);
    }

    pub(crate) fn push_empty(&mut self, e: &BytesStart<'_>) {
        format_start_tag(&mut self.raw_xml, e, true);
    }

    pub(crate) fn push_text(&mut self, text: &str) {
        for ch in text.chars() {
            match ch {
                '&' => self.raw_xml.push_str("&amp;"),
                '<' => self.raw_xml.push_str("&lt;"),
                '>' => self.raw_xml.push_str("&gt;"),
                other => self.raw_xml.push(other),
            }
        }
    }

    /// Returns `true` when the root unknown element closes.
    pub(crate) fn push_end(&mut self, e: &quick_xml::events::BytesEnd<'_>) -> bool {
        let name_binding = e.name();
        let qname = name_binding.as_ref();
        self.raw_xml.push_str("</");
        self.raw_xml.push_str(qname);
        self.raw_xml.push('>');
        self.depth = self.depth.saturating_sub(1);
        self.depth == 0
    }

    pub(crate) fn finish(self) -> UnknownXmlElement {
        UnknownXmlElement {
            tag_name: self.tag_name,
            attributes: self.attributes,
            raw_xml: self.raw_xml,
        }
    }
}

fn collect_attrs(e: &BytesStart<'_>) -> Vec<(String, String)> {
    let mut attrs = Vec::new();
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref().to_string();
        if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            attrs.push((k, v.into_owned()));
        }
    }
    attrs
}

fn format_start_tag(out: &mut String, e: &BytesStart<'_>, empty: bool) {
    out.push('<');
    out.push_str(e.name().as_ref());
    for attr in e.attributes().flatten() {
        let k = attr.key.as_ref();
        if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
            out.push(' ');
            out.push_str(k);
            out.push_str("=\"");
            for ch in v.chars() {
                match ch {
                    '&' => out.push_str("&amp;"),
                    '<' => out.push_str("&lt;"),
                    '>' => out.push_str("&gt;"),
                    '"' => out.push_str("&quot;"),
                    other => out.push(other),
                }
            }
            out.push('"');
        }
    }
    if empty {
        out.push_str("/>");
    } else {
        out.push('>');
    }
}

// ── Shared XML Attribute Helpers (preserved pub(crate) API!) ────────────────

pub(crate) fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_string()
}

pub(crate) fn attr_str(e: &BytesStart<'_>, key: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        let k = local_name(attr.key.as_ref());
        if k == key
            && let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        {
            return Some(v.into_owned());
        }
    }
    None
}

pub(crate) fn attr_u16(e: &BytesStart<'_>, key: &str) -> Option<u16> {
    attr_str(e, key)?.trim().parse().ok()
}

pub(crate) fn attr_u32(e: &BytesStart<'_>, key: &str) -> Option<u32> {
    attr_str(e, key)?.trim().parse().ok()
}

pub(crate) fn attr_i32(e: &BytesStart<'_>, key: &str) -> Option<i32> {
    attr_str(e, key)?.trim().parse().ok()
}

pub(crate) fn attr_f32(e: &BytesStart<'_>, key: &str) -> Option<f32> {
    attr_str(e, key)?.trim().parse().ok()
}

pub(crate) fn attr_f64(e: &BytesStart<'_>, key: &str) -> Option<f64> {
    attr_str(e, key)?.trim().parse().ok()
}

pub(crate) fn attr_bool(e: &BytesStart<'_>, key: &str) -> Option<bool> {
    let v = attr_str(e, key)?;
    let trimmed = v.trim();
    if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
        Some(true)
    } else if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn parse_color_opt(raw: Option<&str>) -> Option<ColorRef> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    ColorRef::from_hex(s)
}

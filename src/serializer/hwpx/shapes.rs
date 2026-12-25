//! HWPX Drawing Shapes, Pictures, Equations, Charts, OLE, Video, and 7 Classic Form Controls Serializer.

use crate::model::{
    ArcType, BinDataItem, Caption, CaptionSide, ChartObject, CheckState, CommonObjAttr,
    DrawingGeometry, EmfObject, EquationLineMode, EquationObject, FormBackStyle, FormBorderType,
    FormObject, HorzObjAlign, HorzRelTo, LineCapStyle, OutlineAlign, PictureObject,
    RichChartObject, RichEquationObject, RichPictureObject, RichShapeObject, ScrollBarOrientation,
    ShapeBorderLine, ShapeComponentAttr, ShapeKind, ShapeObject, TextArtAlign, TextBoxObject,
    TextFlowSide, TextWrapMode, VertObjAlign, VertRelTo, VerticalAlign, VideoType,
};
use crate::serializer::hwpx::header::render_fill_brush_xml;
use crate::serializer::hwpx::section::render_para_xml;
use crate::serializer::hwpx::xml_esc;

pub(crate) fn text_wrap_xml(wrap: TextWrapMode) -> &'static str {
    match wrap {
        TextWrapMode::Square => "SQUARE",
        TextWrapMode::Tight => "TIGHT",
        TextWrapMode::Through => "THROUGH",
        TextWrapMode::TopAndBottom => "TOP_AND_BOTTOM",
        TextWrapMode::BehindText => "BEHIND_TEXT",
        TextWrapMode::InFrontOfText => "IN_FRONT_OF_TEXT",
    }
}

pub(crate) fn text_flow_xml(flow: TextFlowSide) -> &'static str {
    match flow {
        TextFlowSide::BothSides => "BOTH_SIDES",
        TextFlowSide::LeftOnly => "LEFT_ONLY",
        TextFlowSide::RightOnly => "RIGHT_ONLY",
        TextFlowSide::LargestOnly => "LARGEST_ONLY",
    }
}

fn horz_rel_xml(r: HorzRelTo) -> &'static str {
    match r {
        HorzRelTo::Paper => "PAPER",
        HorzRelTo::Page => "PAGE",
        HorzRelTo::Column => "COLUMN",
        HorzRelTo::Para => "PARA",
        HorzRelTo::Char => "CHAR",
    }
}

fn vert_rel_xml(r: VertRelTo) -> &'static str {
    match r {
        VertRelTo::Paper => "PAPER",
        VertRelTo::Page => "PAGE",
        VertRelTo::Para => "PARA",
        VertRelTo::Line => "LINE",
    }
}

fn horz_align_xml(a: HorzObjAlign) -> &'static str {
    match a {
        HorzObjAlign::Left => "LEFT",
        HorzObjAlign::Center => "CENTER",
        HorzObjAlign::Right => "RIGHT",
        HorzObjAlign::Inside => "INSIDE",
        HorzObjAlign::Outside => "OUTSIDE",
    }
}

fn vert_align_xml(a: VertObjAlign) -> &'static str {
    match a {
        VertObjAlign::Top => "TOP",
        VertObjAlign::Center => "CENTER",
        VertObjAlign::Bottom => "BOTTOM",
        VertObjAlign::Inside => "INSIDE",
        VertObjAlign::Outside => "OUTSIDE",
    }
}

pub(crate) fn render_common_obj_children(
    out: &mut String,
    common: &CommonObjAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    out.push_str(&format!(
        "<hp:sz width=\"{}\" widthRelTo=\"ABSOLUTE\" height=\"{}\" heightRelTo=\"ABSOLUTE\" protect=\"0\"/>",
        common.width.raw(),
        common.height.raw()
    ));
    out.push_str(&format!(
        "<hp:pos treatAsChar=\"{}\" affectLSpacing=\"{}\" flowWithText=\"{}\" allowOverlap=\"{}\" holdAnchorAndSO=\"0\" vertRelTo=\"{}\" horzRelTo=\"{}\" vertAlign=\"{}\" horzAlign=\"{}\" vertOffset=\"{}\" horzOffset=\"{}\"/>",
        if common.treat_as_char { "1" } else { "0" },
        if common.affect_line_spacing { "1" } else { "0" },
        if common.flow_with_text { "1" } else { "0" },
        if common.allow_overlap { "1" } else { "0" },
        vert_rel_xml(common.vert_rel_to),
        horz_rel_xml(common.horz_rel_to),
        vert_align_xml(common.vert_align),
        horz_align_xml(common.horz_align),
        common.vert_offset.raw(),
        common.horz_offset.raw(),
    ));
    out.push_str(&format!(
        "<hp:outMargin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>",
        common.out_margin.left.raw(),
        common.out_margin.right.raw(),
        common.out_margin.top.raw(),
        common.out_margin.bottom.raw(),
    ));
    if let Some(cap) = &common.caption {
        render_caption_xml(out, cap, bin_data, charts);
    }
}

pub(crate) fn render_caption_xml(
    out: &mut String,
    cap: &Caption,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let side = match cap.side {
        CaptionSide::Left => "LEFT",
        CaptionSide::Right => "RIGHT",
        CaptionSide::Top => "TOP",
        CaptionSide::Bottom => "BOTTOM",
    };
    out.push_str(&format!(
        "<hp:caption side=\"{side}\" fullSz=\"{}\" width=\"{}\" gap=\"{}\" lastWidth=\"{}\"><hp:subList>",
        if cap.full_size { "1" } else { "0" },
        cap.width.raw(),
        cap.gap.raw(),
        cap.last_width.raw()
    ));
    for p in &cap.paragraphs {
        render_para_xml(out, p, None, None, bin_data, charts, false);
    }
    out.push_str("</hp:subList></hp:caption>");
}

fn render_shape_component_prefix(out: &mut String, sc: &ShapeComponentAttr) {
    let (w, h) = sc.effective_size();
    let org_w = if sc.original_width.raw() > 0 {
        sc.original_width.raw()
    } else {
        w.raw()
    };
    let org_h = if sc.original_height.raw() > 0 {
        sc.original_height.raw()
    } else {
        h.raw()
    };
    out.push_str(&format!(
        "<hp:offset x=\"{}\" y=\"{}\"/><hp:orgSz width=\"{org_w}\" height=\"{org_h}\"/><hp:curSz width=\"{}\" height=\"{}\"/><hp:flip horizontal=\"{}\" vertical=\"{}\"/><hp:rotationInfo angle=\"{}\" centerX=\"{}\" centerY=\"{}\" rotateimage=\"{}\"/>",
        sc.offset_x.raw(),
        sc.offset_y.raw(),
        sc.current_width,
        sc.current_height,
        if sc.horz_flip { "1" } else { "0" },
        if sc.vert_flip { "1" } else { "0" },
        sc.rotation_angle,
        sc.rotation_center.0,
        sc.rotation_center.1,
        if sc.rotate_image { "1" } else { "0" },
    ));
    let m = sc.render_matrix;
    out.push_str(&format!(
        "<hp:renderingInfo><hc:transMatrix e1=\"{}\" e2=\"{}\" e3=\"{}\" e4=\"{}\" e5=\"{}\" e6=\"{}\"/></hp:renderingInfo>",
        m[0], m[1], m[4], m[2], m[3], m[5]
    ));
}

fn render_line_shape_xml(out: &mut String, line: &ShapeBorderLine) {
    let cap = match line.cap {
        LineCapStyle::Flat => "FLAT",
        LineCapStyle::Round => "ROUND",
    };
    let align = match line.outline_align {
        OutlineAlign::Center => "CENTER",
        OutlineAlign::Inside => "INSIDE",
        OutlineAlign::Outside => "OUTSIDE",
    };
    out.push_str(&format!(
        "<hp:lineShape color=\"{}\" width=\"{}\" style=\"{}\" endCap=\"{cap}\" headStyle=\"{}\" tailStyle=\"{}\" headfill=\"{}\" tailfill=\"{}\" headSz=\"{}\" tailSz=\"{}\" outlineStyle=\"{align}\" alpha=\"{}\"/>",
        line.color.to_css_hex(),
        line.width.raw(),
        line.style.to_hwpx_str(),
        line.head_arrow.style.to_hwpx_str(),
        line.tail_arrow.style.to_hwpx_str(),
        if line.head_arrow.filled { "1" } else { "0" },
        if line.tail_arrow.filled { "1" } else { "0" },
        line.head_arrow.size.to_hwpx_str(),
        line.tail_arrow.size.to_hwpx_str(),
        line.alpha,
    ));
}

fn render_shape_textbox_xml(
    out: &mut String,
    sc: &ShapeComponentAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    if let Some(tb) = &sc.text_box {
        let va = match tb.vertical_align {
            VerticalAlign::Top => "TOP",
            VerticalAlign::Center => "CENTER",
            VerticalAlign::Bottom => "BOTTOM",
        };
        out.push_str(&format!(
            "<hp:drawText lastWidth=\"{}\" editable=\"{}\"><hp:textMargin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/><hp:subList vertAlign=\"{va}\">",
            tb.last_width.raw(),
            if tb.editable { "1" } else { "0" },
            tb.margins.left.raw(),
            tb.margins.right.raw(),
            tb.margins.top.raw(),
            tb.margins.bottom.raw(),
        ));
        for p in &tb.paragraphs {
            render_para_xml(out, p, None, None, bin_data, charts, false);
        }
        out.push_str("</hp:subList></hp:drawText>");
    }
}

pub(crate) fn render_rich_shape_xml(
    out: &mut String,
    shape: &RichShapeObject,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let common = &shape.common;
    let sc = &shape.component;
    let wrap = text_wrap_xml(common.text_wrap);
    let flow = text_flow_xml(common.text_flow);

    match &shape.geometry {
        DrawingGeometry::Equation(eq) => {
            render_rich_equation_xml(out, eq, common, bin_data, charts);
        }
        DrawingGeometry::Picture(pic) => {
            render_rich_picture_xml(out, pic, common, sc, bin_data, charts);
        }
        DrawingGeometry::Chart(ch) => {
            render_rich_chart_xml(out, ch, common, bin_data, charts);
        }
        DrawingGeometry::Form(form) => {
            render_form_xml(out, form, common, bin_data, charts);
        }
        DrawingGeometry::Video(vid) => {
            let vtype = match vid.video_type {
                VideoType::Local => "LOCAL",
                VideoType::Web => "WEB",
            };
            let url_attr = vid
                .web_url
                .as_deref()
                .map(|u| format!(" webTag=\"{}\"", xml_esc(u)))
                .unwrap_or_default();
            out.push_str(&format!(
                "<hp:video id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" videotype=\"{vtype}\" fileIDRef=\"BIN{:04X}\"{url_attr}>",
                common.instance_id, common.z_order, vid.bin_data_id
            ));
            render_common_obj_children(out, common, bin_data, charts);
            out.push_str("</hp:video>");
        }
        DrawingGeometry::Line(line) => {
            out.push_str(&format!(
                "<hp:line id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" isReverseHV=\"{}\">",
                common.instance_id,
                common.z_order,
                if line.started_right_or_bottom { "1" } else { "0" }
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            out.push_str(&format!(
                "<hc:startPt x=\"{}\" y=\"{}\"/><hc:endPt x=\"{}\" y=\"{}\"/>",
                line.start.0, line.start.1, line.end.0, line.end.1
            ));
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:line>");
        }
        DrawingGeometry::Rect(rect) => {
            out.push_str(&format!(
                "<hp:rect id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" ratio=\"{}\">",
                common.instance_id, common.z_order, rect.corner_radius_ratio
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            for (i, &(x, y)) in rect.corners.iter().enumerate() {
                out.push_str(&format!("<hc:pt{i} x=\"{x}\" y=\"{y}\"/>"));
            }
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:rect>");
        }
        DrawingGeometry::Ellipse(ell) => {
            let at = arc_type_xml(ell.arc_type);
            out.push_str(&format!(
                "<hp:ellipse id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" intervalDirty=\"{}\" hasArcPr=\"{}\" arcType=\"{at}\">",
                common.instance_id,
                common.z_order,
                if ell.interval_dirty { "1" } else { "0" },
                if ell.has_arc { "1" } else { "0" }
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            out.push_str(&format!(
                "<hc:center x=\"{}\" y=\"{}\"/><hc:ax1 x=\"{}\" y=\"{}\"/><hc:ax2 x=\"{}\" y=\"{}\"/><hc:start1 x=\"{}\" y=\"{}\"/><hc:end1 x=\"{}\" y=\"{}\"/><hc:start2 x=\"{}\" y=\"{}\"/><hc:end2 x=\"{}\" y=\"{}\"/>",
                ell.center.0, ell.center.1, ell.axis1.0, ell.axis1.1, ell.axis2.0, ell.axis2.1,
                ell.start1.0, ell.start1.1, ell.end1.0, ell.end1.1, ell.start2.0, ell.start2.1,
                ell.end2.0, ell.end2.1
            ));
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:ellipse>");
        }
        DrawingGeometry::Arc(arc) => {
            out.push_str(&format!(
                "<hp:arc id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" type=\"{}\">",
                common.instance_id,
                common.z_order,
                arc_type_xml(arc.arc_type)
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            out.push_str(&format!(
                "<hc:center x=\"{}\" y=\"{}\"/><hc:ax1 x=\"{}\" y=\"{}\"/><hc:ax2 x=\"{}\" y=\"{}\"/>",
                arc.center.0, arc.center.1, arc.axis1.0, arc.axis1.1, arc.axis2.0, arc.axis2.1
            ));
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:arc>");
        }
        DrawingGeometry::Polygon(poly) => {
            out.push_str(&format!(
                "<hp:polygon id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\">",
                common.instance_id, common.z_order
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            for &(x, y) in &poly.points {
                out.push_str(&format!("<hc:pt x=\"{x}\" y=\"{y}\"/>"));
            }
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:polygon>");
        }
        DrawingGeometry::Curve(curve) => {
            out.push_str(&format!(
                "<hp:curve id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\">",
                common.instance_id, common.z_order
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            for w in curve.points.windows(2).enumerate() {
                let (idx, pair) = w;
                let stype = match curve.segment_types.get(idx) {
                    Some(crate::model::CurveSegmentType::Line) => "LINE",
                    _ => "CURVE",
                };
                out.push_str(&format!(
                    "<hp:seg type=\"{stype}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"/>",
                    pair[0].0, pair[0].1, pair[1].0, pair[1].1
                ));
            }
            render_common_obj_children(out, common, bin_data, charts);
            render_shape_textbox_xml(out, sc, bin_data, charts);
            out.push_str("</hp:curve>");
        }
        DrawingGeometry::ConnectLine(conn) => {
            out.push_str(&format!(
                "<hp:connectLine id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" type=\"{:?}\">",
                common.instance_id, common.z_order, conn.link_type
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            let s_sub = conn
                .start_subject
                .as_ref()
                .map(|s| {
                    format!(
                        " subjectIDRef=\"{}\" subjectIdx=\"{}\"",
                        s.subject_id_ref, s.subject_idx
                    )
                })
                .unwrap_or_default();
            let e_sub = conn
                .end_subject
                .as_ref()
                .map(|s| {
                    format!(
                        " subjectIDRef=\"{}\" subjectIdx=\"{}\"",
                        s.subject_id_ref, s.subject_idx
                    )
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "<hp:startPt x=\"{}\" y=\"{}\"{s_sub}/><hp:endPt x=\"{}\" y=\"{}\"{e_sub}/>",
                conn.start.0, conn.start.1, conn.end.0, conn.end.1
            ));
            if !conn.control_points.is_empty() {
                out.push_str("<hp:controlPoints>");
                for &(x, y) in &conn.control_points {
                    out.push_str(&format!("<hp:point x=\"{x}\" y=\"{y}\" type=\"3\"/>"));
                }
                out.push_str("</hp:controlPoints>");
            }
            render_common_obj_children(out, common, bin_data, charts);
            out.push_str("</hp:connectLine>");
        }
        DrawingGeometry::Container(cont) => {
            out.push_str(&format!(
                "<hp:container id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\">",
                common.instance_id, common.z_order
            ));
            render_shape_component_prefix(out, sc);
            for child in &cont.children {
                render_rich_shape_xml(out, child, bin_data, charts);
            }
            render_common_obj_children(out, common, bin_data, charts);
            out.push_str("</hp:container>");
        }
        DrawingGeometry::TextArt(ta) => {
            if let Some(raw) = &ta.raw_xml {
                out.push_str(raw);
                return;
            }
            let align = match ta.align {
                TextArtAlign::Left => "LEFT",
                TextArtAlign::Center => "CENTER",
                TextArtAlign::Right => "RIGHT",
                TextArtAlign::Full => "FULL",
                TextArtAlign::Table => "TABLE",
            };
            out.push_str(&format!(
                "<hp:textart id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" text=\"{}\">",
                common.instance_id, common.z_order, xml_esc(&ta.text)
            ));
            render_shape_component_prefix(out, sc);
            render_line_shape_xml(out, &sc.border_line);
            render_fill_brush_xml(out, &sc.fill, "");
            out.push_str(&format!(
                "<hp:textartPr fontName=\"{}\" fontStyle=\"{}\" fontType=\"{}\" textShape=\"{:?}\" lineSpacing=\"{}\" charSpacing=\"{}\" align=\"{align}\"/>",
                xml_esc(&ta.font_name),
                xml_esc(&ta.font_style),
                xml_esc(&ta.font_type),
                ta.shape_type,
                ta.line_spacing,
                ta.char_spacing
            ));
            render_common_obj_children(out, common, bin_data, charts);
            out.push_str("</hp:textart>");
        }
        DrawingGeometry::Ole(ole) => {
            out.push_str(&format!(
                "<hp:ole id=\"{}\" zOrder=\"{}\" textWrap=\"{wrap}\" textFlow=\"{flow}\" binaryItemIDRef=\"BIN{:04X}\" drawAspect=\"{:?}\"><hp:extent x=\"{}\" y=\"{}\"/>",
                common.instance_id, common.z_order, ole.bin_data_id, ole.drawing_aspect, ole.extent_x, ole.extent_y
            ));
            render_common_obj_children(out, common, bin_data, charts);
            out.push_str("</hp:ole>");
        }
        DrawingGeometry::Unknown(_) => {}
    }
}

fn render_rich_picture_xml(
    out: &mut String,
    pic: &RichPictureObject,
    common: &CommonObjAttr,
    sc: &ShapeComponentAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let bin_ref = resolve_bin_ref(pic.bin_data_id, bin_data);
    out.push_str(&format!(
        "<hp:pic id=\"{}\" zOrder=\"{}\" textWrap=\"{}\" textFlow=\"{}\" reverse=\"{}\" alt=\"{}\">",
        common.instance_id,
        common.z_order,
        text_wrap_xml(common.text_wrap),
        text_flow_xml(common.text_flow),
        if pic.reverse { "1" } else { "0" },
        xml_esc(&pic.alt_text),
    ));
    render_shape_component_prefix(out, sc);
    out.push_str(&format!(
        "<hp:lineShape color=\"{}\" width=\"{}\" style=\"{}\" alpha=\"{}\"/>",
        pic.border_edge.color.to_css_hex(),
        pic.border_edge.width.raw(),
        pic.border_edge.style.to_hwpx_str(),
        pic.border_opacity
    ));
    out.push_str(&format!(
        "<hp:imgRect><hc:pt0 x=\"{}\" y=\"{}\"/><hc:pt1 x=\"{}\" y=\"{}\"/><hc:pt2 x=\"{}\" y=\"{}\"/><hc:pt3 x=\"{}\" y=\"{}\"/></hp:imgRect>",
        pic.corners[0].0, pic.corners[0].1,
        pic.corners[1].0, pic.corners[1].1,
        pic.corners[2].0, pic.corners[2].1,
        pic.corners[3].0, pic.corners[3].1,
    ));
    out.push_str(&format!(
        "<hp:imgClip left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>",
        pic.crop.left, pic.crop.right, pic.crop.top, pic.crop.bottom
    ));
    out.push_str(&format!(
        "<hp:inMargin left=\"{}\" right=\"{}\" top=\"{}\" bottom=\"{}\"/>",
        pic.inner_margin.left.raw(),
        pic.inner_margin.right.raw(),
        pic.inner_margin.top.raw(),
        pic.inner_margin.bottom.raw(),
    ));
    out.push_str(&format!(
        "<hp:imgDim dimwidth=\"{}\" dimheight=\"{}\"/>",
        pic.img_dim.0, pic.img_dim.1
    ));
    out.push_str(&format!(
        "<hc:img binaryItemIDRef=\"{}\" bright=\"{}\" contrast=\"{}\" effect=\"{}\" alpha=\"{}\"/>",
        xml_esc(&bin_ref),
        pic.brightness,
        pic.contrast,
        pic.effect.to_hwpx_str(),
        pic.transparency
    ));
    if pic.effects.shadow.is_some()
        || pic.effects.glow.is_some()
        || pic.effects.soft_edge.is_some()
        || pic.effects.reflection.is_some()
    {
        out.push_str("<hp:effects>");
        if let Some(sh) = &pic.effects.shadow {
            out.push_str(&format!(
                "<hp:shadow style=\"{}\" alpha=\"{}\" radius=\"{}\" direction=\"{}\" distance=\"{}\"><hp:effectsColor><hp:rgb r=\"{}\" g=\"{}\" b=\"{}\"/></hp:effectsColor></hp:shadow>",
                sh.style, sh.alpha, sh.radius, sh.direction, sh.distance, sh.color.r, sh.color.g, sh.color.b
            ));
        }
        if let Some(gl) = &pic.effects.glow {
            out.push_str(&format!(
                "<hp:glow alpha=\"{}\" radius=\"{}\"><hp:effectsColor><hp:rgb r=\"{}\" g=\"{}\" b=\"{}\"/></hp:effectsColor></hp:glow>",
                gl.alpha, gl.radius, gl.color.r, gl.color.g, gl.color.b
            ));
        }
        if let Some(se) = &pic.effects.soft_edge {
            out.push_str(&format!("<hp:softEdge radius=\"{}\"/>", se.radius));
        }
        if let Some(rf) = &pic.effects.reflection {
            out.push_str(&format!(
                "<hp:reflection radius=\"{}\" direction=\"{}\" distance=\"{}\" startAlpha=\"{}\" endAlpha=\"{}\"/>",
                rf.radius, rf.direction, rf.distance, rf.start_alpha, rf.end_alpha
            ));
        }
        out.push_str("</hp:effects>");
    }
    render_common_obj_children(out, common, bin_data, charts);
    out.push_str("</hp:pic>");
}

fn render_rich_equation_xml(
    out: &mut String,
    eq: &RichEquationObject,
    common: &CommonObjAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let lmode = match eq.line_mode {
        EquationLineMode::Char => "CHAR",
        EquationLineMode::Line => "LINE",
    };
    let ver = if eq.version.is_empty() {
        "Equation Version 60"
    } else {
        eq.version.as_str()
    };
    let font = if eq.font_name.is_empty() {
        "HYhwpEQ"
    } else {
        eq.font_name.as_str()
    };
    out.push_str(&format!(
        "<hp:equation id=\"{}\" zOrder=\"{}\" textWrap=\"{}\" lineMode=\"{lmode}\" baseUnit=\"{}\" textColor=\"{}\" baseLine=\"{}\" version=\"{}\" font=\"{}\">",
        common.instance_id,
        common.z_order,
        text_wrap_xml(common.text_wrap),
        eq.base_size.raw(),
        eq.color.to_css_hex(),
        eq.baseline,
        xml_esc(ver),
        xml_esc(font)
    ));
    render_common_obj_children(out, common, bin_data, charts);
    out.push_str(&format!(
        "<hp:script>{}</hp:script></hp:equation>",
        xml_esc(&eq.script)
    ));
}

fn render_rich_chart_xml(
    out: &mut String,
    ch: &RichChartObject,
    common: &CommonObjAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let chart_id = ch
        .chart_id_ref
        .clone()
        .unwrap_or_else(|| format!("chart{}", charts.len() + 1));
    let xml_bytes = ch
        .raw_chart_xml_or_bin
        .clone()
        .unwrap_or_else(|| synthesize_ooxml_chart(ch).into_bytes());
    charts.push((chart_id.clone(), xml_bytes));
    out.push_str(&format!(
        "<hp:chart id=\"{}\" zOrder=\"{}\" textWrap=\"{}\" chartIDRef=\"Chart/{}.xml\">",
        common.instance_id,
        common.z_order,
        text_wrap_xml(common.text_wrap),
        xml_esc(&chart_id)
    ));
    render_common_obj_children(out, common, bin_data, charts);
    out.push_str("</hp:chart>");
}

fn synthesize_ooxml_chart(ch: &RichChartObject) -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <c:chartSpace xmlns:c=\"http://schemas.openxmlformats.org/drawingml/2006/chart\" \
         xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\n  <c:chart>\n",
    );
    if !ch.title.is_empty() {
        x.push_str(&format!(
            "    <c:title><c:tx><c:rich><a:p><a:r><a:t>{}</a:t></a:r></a:p></c:rich></c:tx></c:title>\n",
            xml_esc(&ch.title)
        ));
    }
    x.push_str("    <c:plotArea><c:barChart><c:barDir val=\"col\"/>\n");
    for (si, ser) in ch.series.iter().enumerate() {
        x.push_str(&format!(
            "      <c:ser><c:idx val=\"{si}\"/><c:order val=\"{si}\"/><c:tx><c:v>{}</c:v></c:tx><c:val><c:numLit>",
            xml_esc(&ser.name)
        ));
        for (vi, v) in ser.values.iter().enumerate() {
            x.push_str(&format!("<c:pt idx=\"{vi}\"><c:v>{v}</c:v></c:pt>"));
        }
        x.push_str("</c:numLit></c:val></c:ser>\n");
    }
    x.push_str("    </c:barChart></c:plotArea>\n  </c:chart>\n</c:chartSpace>\n");
    x
}

fn render_form_xml(
    out: &mut String,
    form: &FormObject,
    common: &CommonObjAttr,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let tag = form.kind.to_hwpx_tag();
    let check_val = match form.check_state {
        CheckState::Unchecked => "UNCHECKED",
        CheckState::Checked => "CHECKED",
        CheckState::Indeterminate => "INDETERMINATE",
    };
    let back_style = match form.back_style {
        FormBackStyle::Transparent => "TRANSPARENT",
        FormBackStyle::Opaque => "OPAQUE",
    };
    let border_t = match form.border_type {
        FormBorderType::None => "NONE",
        FormBorderType::Single => "SINGLE",
        FormBorderType::Sunken => "SUNKEN",
        FormBorderType::Raised => "RAISED",
    };
    let orient = match form.scroll_orientation {
        ScrollBarOrientation::Vertical => "VERTICAL",
        ScrollBarOrientation::Horizontal => "HORIZONTAL",
    };
    out.push_str(&format!(
        "<hp:{tag} name=\"{}\" captionText=\"{}\" value=\"{}\" text=\"{}\" checked=\"{check_val}\" enabled=\"{}\" drawFrame=\"{}\" backStyle=\"{back_style}\" borderType=\"{border_t}\" foreColor=\"{}\" backColor=\"{}\" multiline=\"{}\" password=\"{}\" readOnly=\"{}\" type=\"{orient}\" min=\"{}\" max=\"{}\" page=\"{}\">",
        xml_esc(&form.name),
        xml_esc(&form.caption),
        xml_esc(&form.value),
        xml_esc(&form.text),
        if form.enabled { "1" } else { "0" },
        if form.draw_frame { "1" } else { "0" },
        form.fore_color.to_css_hex(),
        form.back_color.to_css_hex(),
        if form.multiline { "1" } else { "0" },
        if form.password { "1" } else { "0" },
        if form.read_only { "1" } else { "0" },
        form.scroll_min,
        form.scroll_max,
        form.scroll_page_step,
    ));
    for (idx, item) in form.items.iter().enumerate() {
        let sel = if form.selected_indices.contains(&idx) {
            "1"
        } else {
            "0"
        };
        out.push_str(&format!(
            "<hp:listItem displayText=\"{}\" value=\"{}\" selected=\"{sel}\"/>",
            xml_esc(item),
            xml_esc(item)
        ));
    }
    render_common_obj_children(out, common, bin_data, charts);
    out.push_str(&format!("</hp:{tag}>"));
}

fn arc_type_xml(t: ArcType) -> &'static str {
    match t {
        ArcType::Normal => "NORMAL",
        ArcType::Pie => "PIE",
        ArcType::Chord => "CHORD",
    }
}

pub(crate) fn resolve_bin_ref(bin_item_id: u16, bin_data: &[BinDataItem]) -> String {
    bin_data
        .iter()
        .find(|b| b.id == bin_item_id)
        .map(|b| {
            b.name
                .rsplit_once('.')
                .map(|(stem, _)| stem.to_string())
                .unwrap_or_else(|| b.name.clone())
        })
        .unwrap_or_else(|| format!("BIN{bin_item_id:04X}"))
}

// ── Legacy IR Adapters ──

pub(crate) fn render_legacy_equation_xml(out: &mut String, eq: &EquationObject) {
    out.push_str(&format!(
        "<hp:equation baseUnit=\"{}\" textColor=\"{}\" baseLine=\"85\" version=\"Equation Version 60\" font=\"HYhwpEQ\"><hp:script>{}</hp:script></hp:equation>",
        eq.base_size.raw(),
        eq.color.to_css_hex(),
        xml_esc(&eq.script)
    ));
}

pub(crate) fn render_legacy_picture_xml(
    out: &mut String,
    pic: &PictureObject,
    bin_data: &[BinDataItem],
) {
    let bin_ref = resolve_bin_ref(pic.bin_item_id, bin_data);
    out.push_str(&format!(
        "<hp:pic textWrap=\"{}\" alt=\"{}\"><hp:curSz width=\"{}\" height=\"{}\"/><hc:img binaryItemIDRef=\"{}\"/><hp:sz width=\"{}\" height=\"{}\"/><hp:pos treatAsChar=\"{}\"/></hp:pic>",
        text_wrap_xml(pic.wrap_mode),
        xml_esc(&pic.alt_text),
        pic.width.raw(),
        pic.height.raw(),
        xml_esc(&bin_ref),
        pic.width.raw(),
        pic.height.raw(),
        if pic.treat_as_char { "1" } else { "0" }
    ));
}

pub(crate) fn render_legacy_emf_xml(out: &mut String, emf: &EmfObject, bin_data: &[BinDataItem]) {
    let pic = PictureObject {
        bin_item_id: emf.bin_item_id,
        width: emf.width,
        height: emf.height,
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        alt_text: String::new(),
    };
    render_legacy_picture_xml(out, &pic, bin_data);
}

pub(crate) fn render_legacy_textbox_xml(
    out: &mut String,
    tb: &TextBoxObject,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    out.push_str(&format!(
        "<hp:rect width=\"{}\" height=\"{}\" borderFillIDRef=\"{}\" textWrap=\"{}\"><hp:pos treatAsChar=\"{}\"/><hp:drawText><hp:subList>",
        tb.width.raw(),
        tb.height.raw(),
        tb.border_fill_id,
        text_wrap_xml(tb.wrap_mode),
        if tb.treat_as_char { "1" } else { "0" }
    ));
    for cp in &tb.paragraphs {
        render_para_xml(out, cp, None, None, bin_data, charts, false);
    }
    out.push_str("</hp:subList></hp:drawText></hp:rect>");
}

pub(crate) fn render_legacy_shape_xml(
    out: &mut String,
    sh: &ShapeObject,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let tag = match sh.kind {
        ShapeKind::Line => "line",
        ShapeKind::Ellipse => "ellipse",
        ShapeKind::Polygon => "polygon",
        ShapeKind::Arc => "arc",
        ShapeKind::Curve => "curve",
        ShapeKind::Rectangle => "rect",
    };
    out.push_str(&format!(
        "<hp:{tag} width=\"{}\" height=\"{}\"><hp:sz width=\"{}\" height=\"{}\"/><hp:pos treatAsChar=\"{}\" horzOffset=\"{}\" vertOffset=\"{}\"/><hp:lineShape color=\"{}\" width=\"{}\"/>",
        sh.width.raw(),
        sh.height.raw(),
        sh.width.raw(),
        sh.height.raw(),
        if sh.treat_as_char { "1" } else { "0" },
        sh.x_offset.raw(),
        sh.y_offset.raw(),
        sh.stroke_color.to_css_hex(),
        sh.stroke_width.raw()
    ));
    if let Some(fc) = sh.fill_color {
        out.push_str(&format!(
            "<hc:fillBrush><hc:winBrush faceColor=\"{}\"/></hc:fillBrush>",
            fc.to_css_hex()
        ));
    }
    if sh.kind == ShapeKind::Line && sh.points.len() >= 2 {
        out.push_str(&format!(
            "<hp:startPt x=\"{}\" y=\"{}\"/><hp:endPt x=\"{}\" y=\"{}\"/>",
            sh.points[0].0.raw(),
            sh.points[0].1.raw(),
            sh.points[1].0.raw(),
            sh.points[1].1.raw()
        ));
    } else if !sh.points.is_empty() {
        for &(px, py) in &sh.points {
            out.push_str(&format!("<hc:pt x=\"{}\" y=\"{}\"/>", px.raw(), py.raw()));
        }
    }
    if !sh.paragraphs.is_empty() {
        out.push_str("<hp:drawText><hp:subList>");
        for cp in &sh.paragraphs {
            render_para_xml(out, cp, None, None, bin_data, charts, false);
        }
        out.push_str("</hp:subList></hp:drawText>");
    }
    out.push_str(&format!("</hp:{tag}>"));
}

pub(crate) fn render_legacy_chart_xml(
    out: &mut String,
    ch: &ChartObject,
    bin_data: &[BinDataItem],
    charts: &mut Vec<(String, Vec<u8>)>,
) {
    let rich = RichChartObject {
        title: ch.title.clone(),
        categories: ch.categories.clone(),
        series: ch.series.clone(),
        ..RichChartObject::default()
    };
    let common = CommonObjAttr {
        treat_as_char: true,
        width: ch.width,
        height: ch.height,
        ..CommonObjAttr::default()
    };
    render_rich_chart_xml(out, &rich, &common, bin_data, charts);
}

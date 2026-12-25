//! HWP 5.0 Shape, Drawing Object, Picture, Equation, Chart, OLE, Form, Video,
//! FillBrush, CommonObjAttr, and `CTRL_DATA` ParameterList Serializers.

use crate::model::{
    Caption, ChartObject, CommonObjAttr, CurveShape, DrawingGeometry, EmfObject, EquationObject,
    FillBrush, FormObject, GradientFill, HatchStyle, ImageFill, LineShape, OleObject, Paragraph,
    ParameterList, ParameterValue, PictureObject, PolygonShape, RectShape, RichEquationObject,
    RichPictureObject, RichShapeObject, ShapeBorderLine, ShapeComponentAttr, ShapeKind,
    ShapeObject, SolidFill, TextArtShape, TextBoxObject, VerticalAlign, VideoObject, VideoType,
    ctrl_id_to_wire,
};
use crate::serializer::hwp5::section::{encode_paragraph, write_ctrl_id};
use crate::serializer::hwp5::{tags, write_record, write_wstring};
use crate::units::{ColorRef, HwpUnit, Margins};

/// Encode a `FillBrush` (Solid/Hatch, Gradient, Image, or Composite) into HWP 5.0 wire bytes,
/// including `extra_fill_attr_size`, `step_center`, and **1 undocumented `alpha: u8` per enabled fill bit**.
pub(crate) fn encode_fill_brush(out: &mut Vec<u8>, fill: &FillBrush) {
    let type_mask = fill.hwp5_type_mask();
    out.extend_from_slice(&type_mask.to_le_bytes());
    if type_mask == 0 {
        // extra_fill_attr_size = 0
        out.extend_from_slice(&0u32.to_le_bytes());
        return;
    }

    let (solid_opt, grad_opt, img_opt): (
        Option<&SolidFill>,
        Option<&GradientFill>,
        Option<&ImageFill>,
    ) = match fill {
        FillBrush::None => (None, None, None),
        FillBrush::Solid(s) => (Some(s), None, None),
        FillBrush::Gradient(g) => (None, Some(g), None),
        FillBrush::Image(im) => (None, None, Some(im)),
        FillBrush::Composite {
            solid,
            gradient,
            image,
        } => (solid.as_ref(), gradient.as_ref(), image.as_ref()),
    };

    // 1. Solid / Hatch fill (bit 0 = 0x01)
    if let Some(s) = solid_opt {
        let bg = s
            .background_color
            .map(ColorRef::to_hwp_bgr)
            .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
        let pat = s.pattern_color.map(ColorRef::to_hwp_bgr).unwrap_or(0);
        let hatch = HatchStyle::to_hwp5_i32(s.hatch_style);
        out.extend_from_slice(&bg.to_le_bytes());
        out.extend_from_slice(&pat.to_le_bytes());
        out.extend_from_slice(&hatch.to_le_bytes());
    }

    // 2. Gradient fill (bit 2 = 0x04)
    if let Some(g) = grad_opt {
        out.push(g.kind.to_hwp5());
        out.extend_from_slice(&g.angle_deg.to_le_bytes());
        out.extend_from_slice(&g.center_x.to_le_bytes());
        out.extend_from_slice(&g.center_y.to_le_bytes());
        out.extend_from_slice(&(g.blur as i16).to_le_bytes());
        let colors = if g.colors.len() >= 2 {
            g.colors.as_slice()
        } else {
            &[ColorRef::WHITE, ColorRef::BLACK]
        };
        let count = colors.len() as i16;
        out.extend_from_slice(&count.to_le_bytes());
        if colors.len() > 2 {
            for idx in 0..colors.len() {
                let pos = g
                    .positions
                    .get(idx)
                    .copied()
                    .unwrap_or(((idx * 100) / (colors.len() - 1).max(1)) as i32);
                out.extend_from_slice(&pos.to_le_bytes());
            }
        }
        for c in colors {
            out.extend_from_slice(&c.to_hwp_bgr().to_le_bytes());
        }
    }

    // 3. Image fill (bit 1 = 0x02)
    if let Some(im) = img_opt {
        out.push(im.mode.to_hwp5());
        out.push(im.brightness as u8);
        out.push(im.contrast as u8);
        out.push(im.effect.to_hwp5());
        out.extend_from_slice(&im.bin_data_id.to_le_bytes());
    }

    // 4. Extra fill attribute (1 byte step_center for Gradient, else 0)
    if let Some(g) = grad_opt {
        out.extend_from_slice(&1u32.to_le_bytes());
        out.push(g.step_center);
    } else {
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    // 5. Undocumented 1-byte alpha per enabled fill bit
    if let Some(s) = solid_opt {
        out.push(s.alpha);
    }
    if let Some(im) = img_opt {
        out.push(im.alpha);
    }
    if let Some(g) = grad_opt {
        out.push(g.alpha);
    }
}

/// Encode full 40-byte `CommonObjAttr` payload per Hancom HWP 5.0 errata:
/// - size basis `(4 << 15) | (2 << 18)` for absolute dimensions
/// - real wrap bits `0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText, 4=Tight, 5=Through`
/// - `flow_with_text` bit 13
/// - 4-byte undocumented `prevent_page_break` immediately after `instance_id`.
pub(crate) fn encode_common_obj_attr(common: &CommonObjAttr) -> Vec<u8> {
    let mut extra = vec![0u8; 40];
    let attr = common.encode_hwp5_attr();
    extra[0..4].copy_from_slice(&attr.to_le_bytes());
    // Common object header: vert_offset (y) at +4..+8, horz_offset (x) at +8..+12
    extra[4..8].copy_from_slice(&common.vert_offset.raw().to_le_bytes());
    extra[8..12].copy_from_slice(&common.horz_offset.raw().to_le_bytes());
    extra[12..16].copy_from_slice(&(common.width.raw().max(0) as u32).to_le_bytes());
    extra[16..20].copy_from_slice(&(common.height.raw().max(0) as u32).to_le_bytes());
    extra[20..24].copy_from_slice(&common.z_order.to_le_bytes());
    extra[24..26].copy_from_slice(&(common.out_margin.left.raw() as i16).to_le_bytes());
    extra[26..28].copy_from_slice(&(common.out_margin.right.raw() as i16).to_le_bytes());
    extra[28..30].copy_from_slice(&(common.out_margin.top.raw() as i16).to_le_bytes());
    extra[30..32].copy_from_slice(&(common.out_margin.bottom.raw() as i16).to_le_bytes());
    extra[32..36].copy_from_slice(&common.instance_id.to_le_bytes());
    extra[36..40].copy_from_slice(&common.prevent_page_break.to_le_bytes());
    if let Some(desc) = &common.description
        && !desc.is_empty()
    {
        write_wstring(&mut extra, desc);
    }
    extra
}

/// Emit an object caption (`LIST_HEADER` + caption paragraphs).
pub(crate) fn encode_caption(out: &mut Vec<u8>, cap: &Caption, level: u16) {
    let paras = if cap.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        cap.paragraphs.clone()
    };
    let mut lh = Vec::with_capacity(22);
    lh.extend_from_slice(&(paras.len() as u16).to_le_bytes());
    lh.extend_from_slice(&0u32.to_le_bytes()); // list attr
    let mut cap_attr = u32::from(cap.side as u8 & 0x03);
    if cap.full_size {
        cap_attr |= 1 << 2;
    }
    lh.extend_from_slice(&cap_attr.to_le_bytes());
    lh.extend_from_slice(&(cap.width.raw().max(0) as u32).to_le_bytes());
    lh.extend_from_slice(&(cap.gap.raw().clamp(0, i16::MAX as i32) as u16).to_le_bytes());
    lh.extend_from_slice(&(cap.last_width.raw().max(0) as u32).to_le_bytes());
    write_record(out, tags::LIST_HEADER, level, &lh);

    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 1, i + 1 == paras.len(), None, None);
    }
}

/// Encode a Hancom `ParameterList` into `HWPTAG_CTRL_DATA` (tag `87` = `0x57`).
pub(crate) fn encode_parameter_list_record(out: &mut Vec<u8>, params: &ParameterList, level: u16) {
    if params.items.is_empty() && params.set_id == 0 {
        return;
    }
    let mut buf = Vec::new();
    encode_parameter_list_body(&mut buf, params);
    write_record(out, tags::CTRL_DATA, level, &buf);
}

fn encode_parameter_list_body(out: &mut Vec<u8>, params: &ParameterList) {
    out.extend_from_slice(&params.set_id.to_le_bytes());
    out.extend_from_slice(&(params.items.len() as u16).to_le_bytes());
    for item in &params.items {
        out.extend_from_slice(&item.item_id.to_le_bytes());
        encode_parameter_value(out, &item.value);
    }
}

fn encode_parameter_value(out: &mut Vec<u8>, val: &ParameterValue) {
    match val {
        ParameterValue::Null => {
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        ParameterValue::BStr(s) => {
            out.extend_from_slice(&1u16.to_le_bytes());
            write_wstring(out, s);
        }
        ParameterValue::Int8(v) => {
            out.extend_from_slice(&2u16.to_le_bytes());
            out.extend_from_slice(&i32::from(*v).to_le_bytes());
        }
        ParameterValue::Int16(v) => {
            out.extend_from_slice(&3u16.to_le_bytes());
            out.extend_from_slice(&i32::from(*v).to_le_bytes());
        }
        ParameterValue::Int32(v) => {
            out.extend_from_slice(&4u16.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        ParameterValue::UInt8(v) => {
            out.extend_from_slice(&5u16.to_le_bytes());
            out.extend_from_slice(&u32::from(*v).to_le_bytes());
        }
        ParameterValue::UInt16(v) => {
            out.extend_from_slice(&6u16.to_le_bytes());
            out.extend_from_slice(&u32::from(*v).to_le_bytes());
        }
        ParameterValue::UInt32(v) => {
            out.extend_from_slice(&7u16.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        ParameterValue::Bool(b) => {
            out.extend_from_slice(&8u16.to_le_bytes());
            out.extend_from_slice(&u32::from(*b).to_le_bytes());
        }
        ParameterValue::Set(sub) => {
            out.extend_from_slice(&0x8000u16.to_le_bytes());
            encode_parameter_list_body(out, sub);
        }
        ParameterValue::Array(items) => {
            out.extend_from_slice(&0x8001u16.to_le_bytes());
            out.extend_from_slice(&(items.len() as u16).to_le_bytes());
            for (idx, v) in items.iter().enumerate() {
                out.extend_from_slice(&(idx as u16).to_le_bytes());
                encode_parameter_value(out, v);
            }
        }
        ParameterValue::Binary(bytes) => {
            out.extend_from_slice(&0x8002u16.to_le_bytes());
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
        }
    }
}

/// Encode a complete `RichShapeObject` (`gso `, `eqed`, `form`, or `vid `).
pub(crate) fn encode_rich_shape(
    out: &mut Vec<u8>,
    shape: &RichShapeObject,
    level: u16,
    is_top_level: bool,
) {
    match &shape.geometry {
        DrawingGeometry::Equation(eq) => {
            let extra = encode_common_obj_attr(&shape.common);
            write_ctrl_id(out, b"eqed", level, &extra);
            if let Some(cap) = &shape.common.caption {
                encode_caption(out, cap, level + 1);
            }
            encode_eqedit_record(out, eq, level + 1);
            return;
        }
        DrawingGeometry::Form(form) => {
            let extra = encode_common_obj_attr(&shape.common);
            write_ctrl_id(out, b"form", level, &extra);
            if let Some(cap) = &shape.common.caption {
                encode_caption(out, cap, level + 1);
            }
            encode_form_object_record(out, form, level + 1);
            return;
        }
        DrawingGeometry::Video(vid) => {
            let extra = encode_common_obj_attr(&shape.common);
            write_ctrl_id(out, b"vid ", level, &extra);
            if let Some(cap) = &shape.common.caption {
                encode_caption(out, cap, level + 1);
            }
            encode_video_record(out, vid, level + 1);
            return;
        }
        _ => {}
    }

    if is_top_level {
        let extra = encode_common_obj_attr(&shape.common);
        write_ctrl_id(out, b"gso ", level, &extra);
        if let Some(cap) = &shape.common.caption {
            encode_caption(out, cap, level + 1);
        }
    }

    let comp_level = if is_top_level { level + 1 } else { level };
    let mut comp = shape.component.clone();
    comp.ctrl_id = geometry_ctrl_id(&shape.geometry);
    if comp.current_width == 0 && shape.common.width.raw() != 0 {
        comp.current_width = shape.common.width.raw();
    }
    if comp.current_height == 0 && shape.common.height.raw() != 0 {
        comp.current_height = shape.common.height.raw();
    }
    if comp.original_width.raw() == 0 {
        comp.original_width = HwpUnit::new(comp.current_width.unsigned_abs() as i32);
    }
    if comp.original_height.raw() == 0 {
        comp.original_height = HwpUnit::new(comp.current_height.unsigned_abs() as i32);
    }
    let sc_payload = encode_shape_component_payload(&comp, is_top_level);
    write_record(out, tags::SHAPE_COMPONENT, comp_level, &sc_payload);

    let geom_level = comp_level + 1;
    match &shape.geometry {
        DrawingGeometry::Line(line) => {
            encode_line_record(out, line, geom_level);
        }
        DrawingGeometry::Rect(rect) => {
            encode_rect_record(out, rect, comp.effective_size(), geom_level);
        }
        DrawingGeometry::Ellipse(ell) => {
            let mut b = Vec::with_capacity(60);
            let mut attr = 0u32;
            if ell.interval_dirty {
                attr |= 1 << 0;
            }
            if ell.has_arc {
                attr |= 1 << 1;
            }
            attr |= u32::from(ell.arc_type.to_hwp5()) << 2;
            b.extend_from_slice(&attr.to_le_bytes());
            for &(x, y) in &[
                ell.center, ell.axis1, ell.axis2, ell.start1, ell.end1, ell.start2, ell.end2,
            ] {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
            }
            write_record(out, tags::SHAPE_COMPONENT_ELLIPSE, geom_level, &b);
        }
        DrawingGeometry::Arc(arc) => {
            let mut b = Vec::with_capacity(25);
            b.push(arc.arc_type.to_hwp5());
            for &(x, y) in &[arc.center, arc.axis1, arc.axis2] {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
            }
            write_record(out, tags::SHAPE_COMPONENT_ARC, geom_level, &b);
        }
        DrawingGeometry::Polygon(poly) => {
            encode_polygon_record(out, poly, geom_level);
        }
        DrawingGeometry::Curve(curve) => {
            encode_curve_record(out, curve, geom_level);
        }
        DrawingGeometry::ConnectLine(conn) => {
            let line = LineShape {
                start: conn.start,
                end: conn.end,
                ..LineShape::default()
            };
            encode_line_record(out, &line, geom_level);
        }
        DrawingGeometry::Container(cont) => {
            // SHAPE_COMPONENT_CONTAINER (tag 86 = 0x56)
            let mut b = Vec::with_capacity(2 + cont.children.len() * 4);
            b.extend_from_slice(&(cont.children.len() as u16).to_le_bytes());
            for child in &cont.children {
                let cid = geometry_ctrl_id(&child.geometry);
                b.extend_from_slice(&ctrl_id_to_wire(cid));
            }
            write_record(out, tags::SHAPE_COMPONENT_CONTAINER, geom_level, &b);
            for child in &cont.children {
                encode_rich_shape(out, child, geom_level, false);
            }
        }
        DrawingGeometry::TextArt(ta) => {
            encode_textart_record(out, ta, geom_level);
        }
        DrawingGeometry::Ole(ole) => {
            encode_ole_record(out, ole, geom_level);
        }
        DrawingGeometry::Picture(pic) => {
            encode_picture_record(out, pic, comp.effective_size(), geom_level);
        }
        DrawingGeometry::Chart(ch) => {
            let payload = ch
                .raw_chart_xml_or_bin
                .clone()
                .unwrap_or_else(|| serde_json::to_vec(ch).unwrap_or_default());
            write_record(out, tags::CHART_DATA, geom_level, &payload);
        }
        DrawingGeometry::Unknown(raw) => {
            write_record(out, tags::SHAPE_COMPONENT_UNKNOWN, geom_level, raw);
        }
        DrawingGeometry::Equation(_) | DrawingGeometry::Form(_) | DrawingGeometry::Video(_) => {}
    }

    // Internal drawText textbox if present
    if let Some(tb) = &shape.component.text_box {
        let paras = if tb.paragraphs.is_empty() {
            vec![Paragraph::default()]
        } else {
            tb.paragraphs.clone()
        };
        let mut lh = Vec::with_capacity(22);
        lh.extend_from_slice(&(paras.len() as u16).to_le_bytes());
        let va_bits: u32 = match tb.vertical_align {
            VerticalAlign::Top => 0,
            VerticalAlign::Center => 1,
            VerticalAlign::Bottom => 2,
        };
        let list_attr = if tb.list_attr != 0 {
            tb.list_attr
        } else {
            va_bits << 21
        };
        lh.extend_from_slice(&list_attr.to_le_bytes());
        lh.extend_from_slice(&(tb.margins.left.raw() as i16).to_le_bytes());
        lh.extend_from_slice(&(tb.margins.right.raw() as i16).to_le_bytes());
        lh.extend_from_slice(&(tb.margins.top.raw() as i16).to_le_bytes());
        lh.extend_from_slice(&(tb.margins.bottom.raw() as i16).to_le_bytes());
        lh.extend_from_slice(&(tb.last_width.raw().max(0) as u32).to_le_bytes());
        lh.extend_from_slice(&[0u8; 4]);
        write_record(out, tags::LIST_HEADER, comp_level, &lh);
        for (i, p) in paras.iter().enumerate() {
            encode_paragraph(out, p, comp_level + 1, i + 1 == paras.len(), None, None);
        }
    }

    if let Some(ctrl_data) = &shape.component.ctrl_data {
        encode_parameter_list_record(out, ctrl_data, comp_level);
    }
}

fn geometry_ctrl_id(geom: &DrawingGeometry) -> [u8; 4] {
    match geom {
        DrawingGeometry::Line(_) => *b"$lin",
        DrawingGeometry::Rect(_) => *b"$rec",
        DrawingGeometry::Ellipse(_) => *b"$ell",
        DrawingGeometry::Arc(_) => *b"$arc",
        DrawingGeometry::Polygon(_) => *b"$pol",
        DrawingGeometry::Curve(_) => *b"$cur",
        DrawingGeometry::ConnectLine(_) => *b"$col",
        DrawingGeometry::Container(_) => *b"$con",
        DrawingGeometry::TextArt(_) => *b"$tat",
        DrawingGeometry::Ole(_) => *b"$ole",
        DrawingGeometry::Picture(_) => *b"$pic",
        DrawingGeometry::Chart(_) => *b"$ole",
        DrawingGeometry::Equation(_) => *b"eqed",
        DrawingGeometry::Form(_) => *b"form",
        DrawingGeometry::Video(_) => *b"vid ",
        DrawingGeometry::Unknown(_) => *b"$unk",
    }
}

fn encode_shape_component_payload(sc: &ShapeComponentAttr, is_top_level: bool) -> Vec<u8> {
    let mut b = Vec::with_capacity(140);
    let wire_id = ctrl_id_to_wire(sc.ctrl_id);
    b.extend_from_slice(&wire_id);
    if is_top_level {
        // Per HWP 5.0 spec: top-level SHAPE_COMPONENT duplicates the 4-byte ctrl_id.
        b.extend_from_slice(&wire_id);
    }
    b.extend_from_slice(&sc.offset_x.raw().to_le_bytes());
    b.extend_from_slice(&sc.offset_y.raw().to_le_bytes());
    b.extend_from_slice(&sc.group_level.to_le_bytes());
    b.extend_from_slice(&sc.local_file_version.to_le_bytes());
    b.extend_from_slice(&(sc.original_width.raw().max(0) as u32).to_le_bytes());
    b.extend_from_slice(&(sc.original_height.raw().max(0) as u32).to_le_bytes());
    // Signed current_width / current_height (negative denotes flip)
    b.extend_from_slice(&sc.current_width.to_le_bytes());
    b.extend_from_slice(&sc.current_height.to_le_bytes());
    let mut flip_flags = 0u32;
    if sc.horz_flip {
        flip_flags |= 1 << 0;
    }
    if sc.vert_flip {
        flip_flags |= 1 << 1;
    }
    b.extend_from_slice(&flip_flags.to_le_bytes());
    b.extend_from_slice(&sc.rotation_angle.to_le_bytes());
    b.extend_from_slice(&sc.rotation_center.0.to_le_bytes());
    b.extend_from_slice(&sc.rotation_center.1.to_le_bytes());
    // Rendering info: count = 0 pairs (identity) + 6 f64 translation matrix
    b.extend_from_slice(&0u16.to_le_bytes());
    for v in sc.render_matrix {
        b.extend_from_slice(&v.to_le_bytes());
    }

    // Border line (color, width, attr, outline_style)
    encode_shape_border_line(&mut b, &sc.border_line);

    // Fill brush (+ per-fill alpha bytes)
    encode_fill_brush(&mut b, &sc.fill);

    // 16-byte shadow_info (shadow_type: u32, color: u32, offset_x: i32, offset_y: i32)
    b.extend_from_slice(&(sc.shadow.shadow_type as u32).to_le_bytes());
    b.extend_from_slice(&sc.shadow.color.to_hwp_bgr().to_le_bytes());
    b.extend_from_slice(&sc.shadow.offset_x.to_le_bytes());
    b.extend_from_slice(&sc.shadow.offset_y.to_le_bytes());
    // Shadow alpha + shape instid
    b.push(sc.shadow.alpha);
    b.extend_from_slice(&0u32.to_le_bytes());
    b
}

fn encode_shape_border_line(out: &mut Vec<u8>, line: &ShapeBorderLine) {
    out.extend_from_slice(&line.color.to_hwp_bgr().to_le_bytes());
    out.extend_from_slice(&line.width.raw().to_le_bytes());
    let mut attr: u32 = u32::from(line.style.to_hwp5() & 0x3F);
    attr |= u32::from(line.head_arrow.style.to_hwp5() & 0x3F) << 10;
    attr |= u32::from(line.tail_arrow.style.to_hwp5() & 0x3F) << 16;
    attr |= u32::from(line.head_arrow.size.to_hwp5() & 0x0F) << 22;
    attr |= u32::from(line.tail_arrow.size.to_hwp5() & 0x0F) << 26;
    if line.head_arrow.filled {
        attr |= 1 << 30;
    }
    if line.tail_arrow.filled {
        attr |= 1 << 31;
    }
    out.extend_from_slice(&attr.to_le_bytes());
    out.push(line.outline_align as u8);
}

fn encode_line_record(out: &mut Vec<u8>, line: &LineShape, level: u16) {
    let mut b = Vec::with_capacity(18);
    b.extend_from_slice(&line.start.0.to_le_bytes());
    b.extend_from_slice(&line.start.1.to_le_bytes());
    b.extend_from_slice(&line.end.0.to_le_bytes());
    b.extend_from_slice(&line.end.1.to_le_bytes());
    b.extend_from_slice(&u16::from(line.started_right_or_bottom).to_le_bytes());
    write_record(out, tags::SHAPE_COMPONENT_LINE, level, &b);
}

fn encode_rect_record(out: &mut Vec<u8>, rect: &RectShape, size: (HwpUnit, HwpUnit), level: u16) {
    let mut b = Vec::with_capacity(33);
    b.push(rect.corner_radius_ratio.min(50));
    let corners = if rect.corners.iter().all(|&(x, y)| x == 0 && y == 0) {
        let (w, h) = (size.0.raw(), size.1.raw());
        [(0, 0), (w, 0), (w, h), (0, h)]
    } else {
        rect.corners
    };
    for &(x, _) in &corners {
        b.extend_from_slice(&x.to_le_bytes());
    }
    for &(_, y) in &corners {
        b.extend_from_slice(&y.to_le_bytes());
    }
    write_record(out, tags::SHAPE_COMPONENT_RECTANGLE, level, &b);
}

fn encode_polygon_record(out: &mut Vec<u8>, poly: &PolygonShape, level: u16) {
    let mut b = Vec::with_capacity(8 + poly.points.len() * 8);
    b.extend_from_slice(&(poly.points.len() as i32).to_le_bytes());
    for &(x, y) in &poly.points {
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    b.extend_from_slice(&0u32.to_le_bytes());
    write_record(out, tags::SHAPE_COMPONENT_POLYGON, level, &b);
}

fn encode_curve_record(out: &mut Vec<u8>, curve: &CurveShape, level: u16) {
    // Spec errata: count: i32 -> interleaved (x, y) x count -> seg_types: u8[count-1] -> 4B trailing
    let n = curve.points.len();
    let seg_count = n.saturating_sub(1);
    let mut b = Vec::with_capacity(8 + n * 8 + seg_count);
    b.extend_from_slice(&(n as i32).to_le_bytes());
    for &(x, y) in &curve.points {
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    for i in 0..seg_count {
        let seg = curve.segment_types.get(i).map(|s| s.to_hwp5()).unwrap_or(1);
        b.push(seg);
    }
    b.extend_from_slice(&0u32.to_le_bytes());
    write_record(out, tags::SHAPE_COMPONENT_CURVE, level, &b);
}

fn encode_picture_record(
    out: &mut Vec<u8>,
    pic: &RichPictureObject,
    size: (HwpUnit, HwpUnit),
    level: u16,
) {
    let mut b = Vec::with_capacity(80);
    // Border color(4) + width(4) + attr(4) = 12 bytes
    b.extend_from_slice(&pic.border_edge.color.to_hwp_bgr().to_le_bytes());
    b.extend_from_slice(&pic.border_edge.width.raw().to_le_bytes());
    b.extend_from_slice(&u32::from(pic.border_edge.style.to_hwp5()).to_le_bytes());
    // Interleaved corners (x: i32, y: i32) x 4 (TL, TR, BR, BL) = 32 bytes
    let corners = if pic.corners.iter().all(|&(x, y)| x == 0 && y == 0) {
        let (w, h) = (size.0.raw(), size.1.raw());
        [(0, 0), (w, 0), (w, h), (0, h)]
    } else {
        pic.corners
    };
    for &(x, y) in &corners {
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    // Crop left/top/right/bottom = 16 bytes
    b.extend_from_slice(&pic.crop.left.to_le_bytes());
    b.extend_from_slice(&pic.crop.top.to_le_bytes());
    b.extend_from_slice(&pic.crop.right.to_le_bytes());
    b.extend_from_slice(&pic.crop.bottom.to_le_bytes());
    // Inner margins (L/R/T/B as i16) = 8 bytes
    b.extend_from_slice(&(pic.inner_margin.left.raw() as i16).to_le_bytes());
    b.extend_from_slice(&(pic.inner_margin.right.raw() as i16).to_le_bytes());
    b.extend_from_slice(&(pic.inner_margin.top.raw() as i16).to_le_bytes());
    b.extend_from_slice(&(pic.inner_margin.bottom.raw() as i16).to_le_bytes());
    // ImageAttr (5 bytes): brightness(i8), contrast(i8), effect(u8), bin_data_id(u16)
    // Note: offset is 12 + 32 + 16 + 8 = 68; bin_data_id is at bytes 71..73!
    b.push(pic.brightness as u8);
    b.push(pic.contrast as u8);
    b.push(pic.effect.to_hwp5());
    b.extend_from_slice(&pic.bin_data_id.to_le_bytes());
    // Border opacity (1B) + instance_id (4B)
    b.push(pic.border_opacity);
    b.extend_from_slice(&0u32.to_le_bytes());
    if !pic.raw_extra.is_empty() {
        b.extend_from_slice(&pic.raw_extra);
    }
    write_record(out, tags::SHAPE_COMPONENT_PICTURE, level, &b);
}

fn encode_ole_record(out: &mut Vec<u8>, ole: &OleObject, level: u16) {
    if let Some(raw) = &ole.raw_tag_data {
        write_record(out, tags::SHAPE_COMPONENT_OLE, level, raw);
        return;
    }
    let mut b = Vec::with_capacity(24);
    b.extend_from_slice(&ole.flags.to_le_bytes());
    b.extend_from_slice(&ole.extent_x.to_le_bytes());
    b.extend_from_slice(&ole.extent_y.to_le_bytes());
    b.extend_from_slice(&ole.bin_data_id.to_le_bytes());
    b.extend_from_slice(&ole.border_line.color.to_hwp_bgr().to_le_bytes());
    b.extend_from_slice(&ole.border_line.width.raw().to_le_bytes());
    b.extend_from_slice(&u32::from(ole.border_line.style.to_hwp5()).to_le_bytes());
    write_record(out, tags::SHAPE_COMPONENT_OLE, level, &b);
}

fn encode_textart_record(out: &mut Vec<u8>, ta: &TextArtShape, level: u16) {
    let mut b = Vec::new();
    write_wstring(&mut b, &ta.text);
    write_wstring(&mut b, &ta.font_name);
    write_wstring(&mut b, &ta.font_style);
    write_wstring(&mut b, &ta.font_type);
    b.extend_from_slice(&ta.line_spacing.to_le_bytes());
    b.extend_from_slice(&ta.char_spacing.to_le_bytes());
    b.extend_from_slice(&(ta.align as u32).to_le_bytes());
    b.extend_from_slice(&(ta.outline_points.len() as u32).to_le_bytes());
    for &(x, y) in &ta.outline_points {
        b.extend_from_slice(&x.to_le_bytes());
        b.extend_from_slice(&y.to_le_bytes());
    }
    write_record(out, tags::SHAPE_COMPONENT_TEXTART, level, &b);
}

fn encode_form_object_record(out: &mut Vec<u8>, form: &FormObject, level: u16) {
    if let Some(raw) = &form.raw_data {
        write_record(out, tags::FORM_OBJECT, level, raw);
        return;
    }
    // Emit clean UTF-16LE key-value parameter blob compatible with Hancom FORM_OBJECT
    let mut kv = format!(
        "Type={};Name={};Caption={};Text={};Value={};Enabled={};CheckState={:?}",
        form.kind.to_hwpx_tag(),
        form.name,
        form.caption,
        form.text,
        form.value,
        if form.enabled { 1 } else { 0 },
        form.check_state,
    );
    for (k, v) in &form.properties {
        kv.push(';');
        kv.push_str(k);
        kv.push('=');
        kv.push_str(v);
    }
    let mut b = Vec::new();
    b.extend_from_slice(&0u32.to_le_bytes()); // form_id
    b.extend_from_slice(&0u32.to_le_bytes()); // form_props
    write_wstring(&mut b, &kv);
    write_record(out, tags::FORM_OBJECT, level, &b);
}

fn encode_video_record(out: &mut Vec<u8>, vid: &VideoObject, level: u16) {
    let mut b = Vec::new();
    let vtype: i32 = match vid.video_type {
        VideoType::Local => 0,
        VideoType::Web => 1,
    };
    b.extend_from_slice(&vtype.to_le_bytes());
    match vid.video_type {
        VideoType::Local => {
            b.extend_from_slice(&vid.bin_data_id.to_le_bytes());
            b.extend_from_slice(&vid.poster_bin_data_id.unwrap_or(0).to_le_bytes());
        }
        VideoType::Web => {
            write_wstring(&mut b, vid.web_url.as_deref().unwrap_or(""));
            b.extend_from_slice(&vid.poster_bin_data_id.unwrap_or(0).to_le_bytes());
        }
    }
    write_record(out, tags::VIDEO_DATA, level, &b);
}

/// Emit `HWPTAG_EQEDIT` (tag `88` = `0x58`!) with the undocumented 2-byte zero prefix after `baseline`.
pub(crate) fn encode_eqedit_record(out: &mut Vec<u8>, eq: &RichEquationObject, level: u16) {
    let mut payload = Vec::new();
    payload.extend_from_slice(&eq.properties.to_le_bytes());
    write_wstring(&mut payload, &eq.script);
    payload.extend_from_slice(&(eq.base_size.raw().max(100) as u32).to_le_bytes());
    payload.extend_from_slice(&eq.color.to_hwp_bgr().to_le_bytes());
    payload.extend_from_slice(&eq.baseline.to_le_bytes());
    // Undocumented 2-byte zero field after baseline (Spec Table 105 erratum)
    payload.extend_from_slice(&0u16.to_le_bytes());
    if !eq.version.is_empty() {
        write_wstring(&mut payload, &eq.version);
        if !eq.font_name.is_empty() {
            write_wstring(&mut payload, &eq.font_name);
        }
    }
    write_record(out, tags::EQEDIT, level, &payload);
}

// ── Legacy IR Adapters (zero regressions for existing `InlineControl` callers) ──

pub(crate) fn encode_legacy_equation(out: &mut Vec<u8>, eq: &EquationObject, level: u16) {
    let common = CommonObjAttr {
        treat_as_char: eq.treat_as_char,
        width: eq.width,
        height: eq.height,
        ..CommonObjAttr::default()
    };
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"eqed", level, &extra);
    let rich = RichEquationObject {
        script: eq.script.clone(),
        base_size: eq.base_size,
        color: eq.color,
        version: String::new(),
        font_name: String::new(),
        ..RichEquationObject::default()
    };
    encode_eqedit_record(out, &rich, level + 1);
}

pub(crate) fn encode_legacy_picture(out: &mut Vec<u8>, pic: &PictureObject, level: u16) {
    let common = CommonObjAttr {
        treat_as_char: pic.treat_as_char,
        width: pic.width,
        height: pic.height,
        text_wrap: pic.wrap_mode,
        description: (!pic.alt_text.is_empty()).then(|| pic.alt_text.clone()),
        ..CommonObjAttr::default()
    };
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"gso ", level, &extra);
    let rich_pic = RichPictureObject {
        bin_data_id: pic.bin_item_id,
        alt_text: pic.alt_text.clone(),
        ..RichPictureObject::default()
    };
    encode_picture_record(out, &rich_pic, (pic.width, pic.height), level + 1);
}

pub(crate) fn encode_legacy_emf(out: &mut Vec<u8>, emf: &EmfObject, level: u16) {
    let pic = PictureObject {
        bin_item_id: emf.bin_item_id,
        width: emf.width,
        height: emf.height,
        treat_as_char: true,
        wrap_mode: crate::model::TextWrapMode::TopAndBottom,
        alt_text: String::new(),
    };
    encode_legacy_picture(out, &pic, level);
}

pub(crate) fn encode_legacy_textbox(out: &mut Vec<u8>, tb: &TextBoxObject, level: u16) {
    let common = CommonObjAttr {
        treat_as_char: tb.treat_as_char,
        width: tb.width,
        height: tb.height,
        text_wrap: tb.wrap_mode,
        ..CommonObjAttr::default()
    };
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"gso ", level, &extra);
    encode_rect_record(out, &RectShape::default(), (tb.width, tb.height), level + 1);
    let paras = if tb.paragraphs.is_empty() {
        vec![Paragraph::default()]
    } else {
        tb.paragraphs.clone()
    };
    let mut lh = vec![0u8; 8];
    lh[0..2].copy_from_slice(&(paras.len() as u16).to_le_bytes());
    write_record(out, tags::LIST_HEADER, level + 1, &lh);
    for (i, p) in paras.iter().enumerate() {
        encode_paragraph(out, p, level + 2, i + 1 == paras.len(), None, None);
    }
}

pub(crate) fn encode_legacy_shape(out: &mut Vec<u8>, sh: &ShapeObject, level: u16) {
    let common = CommonObjAttr {
        treat_as_char: sh.treat_as_char,
        horz_offset: sh.x_offset,
        vert_offset: sh.y_offset,
        width: sh.width,
        height: sh.height,
        text_wrap: sh.wrap_mode,
        ..CommonObjAttr::default()
    };
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"gso ", level, &extra);

    // Preserve parser-compatible 20-byte SHAPE_COMPONENT prefix for legacy shapes
    let mut sc_data = vec![0u8; 20];
    sc_data[8..12].copy_from_slice(&sh.stroke_color.to_hwp_bgr().to_le_bytes());
    let fc = sh
        .fill_color
        .map(ColorRef::to_hwp_bgr)
        .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
    sc_data[12..16].copy_from_slice(&fc.to_le_bytes());
    sc_data[16..20].copy_from_slice(&sh.stroke_width.raw().to_le_bytes());
    write_record(out, tags::SHAPE_COMPONENT, level + 1, &sc_data);

    let pts: Vec<(i32, i32)> = sh.points.iter().map(|(x, y)| (x.raw(), y.raw())).collect();
    match sh.kind {
        ShapeKind::Line => {
            let line = LineShape {
                start: pts.first().copied().unwrap_or((0, 0)),
                end: pts
                    .get(1)
                    .copied()
                    .unwrap_or((sh.width.raw(), sh.height.raw())),
                ..LineShape::default()
            };
            encode_line_record(out, &line, level + 1);
        }
        ShapeKind::Rectangle => {
            encode_rect_record(out, &RectShape::default(), (sh.width, sh.height), level + 1);
        }
        ShapeKind::Ellipse => {
            let cx = sh.width.raw() / 2;
            let cy = sh.height.raw() / 2;
            let mut b = Vec::with_capacity(60);
            b.extend_from_slice(&0u32.to_le_bytes());
            for &(x, y) in &[
                (cx, cy),
                (sh.width.raw(), cy),
                (cx, sh.height.raw()),
                (0, 0),
                (0, 0),
                (0, 0),
                (0, 0),
            ] {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
            }
            write_record(out, tags::SHAPE_COMPONENT_ELLIPSE, level + 1, &b);
        }
        ShapeKind::Arc => {
            let cx = sh.width.raw() / 2;
            let cy = sh.height.raw() / 2;
            let mut b = Vec::with_capacity(25);
            b.push(0);
            for &(x, y) in &[(cx, cy), (sh.width.raw(), cy), (cx, sh.height.raw())] {
                b.extend_from_slice(&x.to_le_bytes());
                b.extend_from_slice(&y.to_le_bytes());
            }
            write_record(out, tags::SHAPE_COMPONENT_ARC, level + 1, &b);
        }
        ShapeKind::Polygon => {
            encode_polygon_record(out, &PolygonShape { points: pts }, level + 1);
        }
        ShapeKind::Curve => {
            let segs = vec![crate::model::CurveSegmentType::Curve; pts.len().saturating_sub(1)];
            encode_curve_record(
                out,
                &CurveShape {
                    points: pts,
                    segment_types: segs,
                    closed: false,
                },
                level + 1,
            );
        }
    }

    if !sh.paragraphs.is_empty() {
        let mut lh = vec![0u8; 8];
        lh[0..2].copy_from_slice(&(sh.paragraphs.len() as u16).to_le_bytes());
        write_record(out, tags::LIST_HEADER, level + 1, &lh);
        for (i, p) in sh.paragraphs.iter().enumerate() {
            encode_paragraph(out, p, level + 2, i + 1 == sh.paragraphs.len(), None, None);
        }
    }
}

pub(crate) fn encode_legacy_chart(out: &mut Vec<u8>, ch: &ChartObject, level: u16) {
    let common = CommonObjAttr {
        treat_as_char: true,
        width: ch.width,
        height: ch.height,
        out_margin: Margins::default(),
        ..CommonObjAttr::default()
    };
    let extra = encode_common_obj_attr(&common);
    write_ctrl_id(out, b"gso ", level, &extra);
    let payload = serde_json::to_vec(ch).unwrap_or_default();
    write_record(out, tags::CHART_DATA, level + 1, &payload);
}

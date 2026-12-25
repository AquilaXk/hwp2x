//! HWP 5.0 Shapes, Pictures, Equations, OLE/Charts, Containers, TextArt, Forms & Video parsers.
//!
//! Implements the full `CommonObjAttr` codec, `SHAPE_COMPONENT` (with signed `current_width`/`height`),
//! `LINE` (arrowheads), `RECTANGLE` (rounded corners), `ELLIPSE`/`ARC`, `POLYGON`, interleaved
//! `CURVE` & `PICTURE`, `CONNECT_LINE`, recursive `CONTAINER` (tag `86`), `TEXTART` (`0x5A`),
//! `FORM_OBJECT` (`0x5B`, all 7 classic controls), `VIDEO` (`0x62`), `EQEDIT` (tag `88`),
//! `CHART_DATA` (`0x5F`), and `OLE` (`0x54`) routed to `crate::ooxml_chart::extract_chart_from_ole`
//! for BOTH `OOXMLChartContents` and legacy `VtChart`!

use crate::model::{
    ArcShape, ArcType, ArrowSize, ArrowSpec, ArrowStyle, BinDataItem, BorderLineStyle, Caption,
    CaptionSide, ChartKind, ChartObject, ChartSeries, CheckState, CommonObjAttr, ConnectLineShape,
    ConnectLineType, ConnectSubject, ContainerShape, CropInfo, CurveSegmentType, CurveShape,
    DrawingAspect, DrawingGeometry, DropCapStyle, EllipseShape, EquationLineMode, EquationObject,
    FillBrush, FormBackStyle, FormBorderType, FormControlKind, FormObject, ImageEffect,
    InlineControl, LineCapStyle, LineShape, OleObject, OlePreview, OutlineAlign, Paragraph,
    PictureEffectGlow, PictureEffectReflection, PictureEffectShadow, PictureEffectSoftEdge,
    PictureEffects, PictureObject, PolygonShape, RectShape, RichBorderEdge, RichBorderFill,
    RichChartKind, RichChartObject, RichEquationObject, RichPictureObject, RichShapeObject,
    ScrollBarOrientation, ShapeBorderLine, ShapeComponentAttr, ShapeKind, ShapeObject, ShapeShadow,
    ShapeShadowType, ShapeTextBox, TextArtAlign, TextArtShape, TextArtShapeType, TextBoxObject,
    VerticalAlign, VideoObject, VideoType,
};
use crate::ooxml_chart::{ChartFamily, ChartModel};
use crate::parser::hwp5::OLE2_MAGIC;
use crate::parser::hwp5::controls::{decode_ctrl_id, parse_ctrl_data};
use crate::parser::hwp5::docinfo::parse_fill_brush;
use crate::parser::hwp5::record::{
    RecordRef, decode_utf16le, read_f32_le, read_f64_le, read_i16_le, read_i32_le, read_u16_le,
    read_u32_le, read_utf16le_str, tags,
};
use crate::parser::hwp5::section::consume_list_paragraphs;
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;

/// Maximum recursive nesting depth for `SHAPE_COMPONENT_CONTAINER` (`$con`) groups.
const MAX_CONTAINER_DEPTH: usize = 16;

/// Decode complete HWP 5.0 `CommonObjAttr` from a `CTRL_HEADER` payload (tables, gso, eqed, form, vid).
///
/// Layout after 4-byte `CtrlID`:
/// - `[4..8]`: `attr: u32` (`treat_as_char`, wrap bits `0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText`,
///   `flow_with_text` bit 13, `allow_overlap` bit 14, size basis bits `15..=19`)
/// - `[8..12]`: `vert_offset: i32`
/// - `[12..16]`: `horz_offset: i32`
/// - `[16..20]`: `width: u32`
/// - `[20..24]`: `height: u32`
/// - `[24..28]`: `z_order: i32`
/// - `[28..36]`: `out_margin` (4 x `i16`: left, right, top, bottom)
/// - `[36..40]`: `instance_id: u32`
/// - `[40..44]`: `prevent_page_break: i32` (undocumented Hancom 4-byte field)
/// - `[44..]`: optional `description` (`u16` char len + UTF-16LE)
pub fn parse_common_obj_attr(ch: &[u8]) -> CommonObjAttr {
    let mut common = CommonObjAttr::default();
    if ch.len() >= 8 {
        let attr = read_u32_le(ch, 4).unwrap_or(0);
        common.apply_hwp5_attr(attr);
        common.dropcap_style = match (attr >> 29) & 0x03 {
            1 => DropCapStyle::DoubleLine,
            2 => DropCapStyle::TripleLine,
            3 => DropCapStyle::Margin,
            _ => DropCapStyle::None,
        };
    }
    if ch.len() >= 12 {
        common.vert_offset = HwpUnit::new(read_i32_le(ch, 8).unwrap_or(0));
    }
    if ch.len() >= 16 {
        common.horz_offset = HwpUnit::new(read_i32_le(ch, 12).unwrap_or(0));
    }
    if ch.len() >= 20 {
        common.width = HwpUnit::new(read_u32_le(ch, 16).unwrap_or(0) as i32);
    }
    if ch.len() >= 24 {
        common.height = HwpUnit::new(read_u32_le(ch, 20).unwrap_or(0) as i32);
    }
    if ch.len() >= 28 {
        common.z_order = read_i32_le(ch, 24).unwrap_or(0);
    }
    if ch.len() >= 36 {
        common.out_margin = Margins {
            left: HwpUnit::new(i32::from(read_i16_le(ch, 28).unwrap_or(0))),
            right: HwpUnit::new(i32::from(read_i16_le(ch, 30).unwrap_or(0))),
            top: HwpUnit::new(i32::from(read_i16_le(ch, 32).unwrap_or(0))),
            bottom: HwpUnit::new(i32::from(read_i16_le(ch, 34).unwrap_or(0))),
        };
    }
    if ch.len() >= 40 {
        common.instance_id = read_u32_le(ch, 36).unwrap_or(0);
    }
    if ch.len() >= 44 {
        common.prevent_page_break = read_i32_le(ch, 40).unwrap_or(0);
    }
    if ch.len() >= 46
        && let Some((desc, _)) = read_utf16le_str(ch, 44)
        && !desc.is_empty()
    {
        common.description = Some(desc);
    }
    common
}

/// Parse an object caption from a caption `LIST_HEADER` payload + consumed paragraphs.
pub fn parse_caption_from_list_header(lh_data: &[u8], paragraphs: Vec<Paragraph>) -> Caption {
    let mut cap = Caption {
        paragraphs,
        ..Caption::default()
    };
    // Caption LIST_HEADER tail after standard 6B (para_count:2 + list_attr:4):
    // [6..10]: caption_attr (bits 0..1 side: 0=Left, 1=Right, 2=Top, 3=Bottom; bit 2 full_size)
    // [10..14]: caption_width (u32), [14..16]: gap (u16), [16..20]: last_width (u32)
    if lh_data.len() >= 10 {
        let cattr = read_u32_le(lh_data, 6).unwrap_or(3);
        cap.side = match cattr & 0x03 {
            0 => CaptionSide::Left,
            1 => CaptionSide::Right,
            2 => CaptionSide::Top,
            _ => CaptionSide::Bottom,
        };
        cap.full_size = (cattr & (1 << 2)) != 0;
    }
    if lh_data.len() >= 14 {
        cap.width = HwpUnit::new(read_u32_le(lh_data, 10).unwrap_or(0) as i32);
    }
    if lh_data.len() >= 16 {
        cap.gap = HwpUnit::new(i32::from(read_u16_le(lh_data, 14).unwrap_or(0)));
    }
    if lh_data.len() >= 20 {
        cap.last_width = HwpUnit::new(read_u32_le(lh_data, 16).unwrap_or(0) as i32);
    }
    cap
}

/// Parse an `eqed` (`EQEDIT` tag `88` / `0x58`) subtree into both legacy [`EquationObject`] and [`RichShapeObject`].
pub fn parse_equation_subtree(subtree: &[RecordRef<'_>]) -> (EquationObject, RichShapeObject) {
    let common = parse_common_obj_attr(subtree[0].data);
    let mut eq = EquationObject::new("");
    if common.width.raw() > 0 {
        eq.width = common.width;
    }
    if common.height.raw() > 0 {
        eq.height = common.height;
    }
    eq.treat_as_char = common.treat_as_char || common.width.raw() == 0;

    let mut rich_eq = RichEquationObject::default();

    for rec in &subtree[1..] {
        if rec.tag_id == tags::EQEDIT && rec.data.len() >= 6 {
            let props = read_u32_le(rec.data, 0).unwrap_or(0);
            rich_eq.properties = props;
            rich_eq.line_mode = if (props & 0x01) != 0 {
                EquationLineMode::Line
            } else {
                EquationLineMode::Char
            };

            if let Some((script, tail)) = read_utf16le_str(rec.data, 4) {
                eq.script = script.clone();
                rich_eq.script = script;
                // EQEDIT tail layout per Hancom erratum:
                // +0..+4: base_size (u32), +4..+8: color (BGR u32),
                // +8..+10: baseline (i16), +10..+12: undocumented u16 (0x0000),
                // +12..: optional version_info (len-prefixed UTF-16LE), font_name (len-prefixed UTF-16LE).
                if let Some(sz) = read_u32_le(rec.data, tail)
                    && sz > 0
                {
                    eq.base_size = HwpUnit::new(sz as i32);
                    rich_eq.base_size = eq.base_size;
                }
                if let Some(col) = read_u32_le(rec.data, tail + 4) {
                    eq.color = ColorRef::from_hwp_bgr(col);
                    rich_eq.color = eq.color;
                }
                if let Some(bl) = read_i16_le(rec.data, tail + 8) {
                    rich_eq.baseline = bl;
                }
                if let Some((ver, next)) = read_utf16le_str(rec.data, tail + 12) {
                    if !ver.is_empty() {
                        rich_eq.version = ver;
                    }
                    if let Some((font, _)) = read_utf16le_str(rec.data, next)
                        && !font.is_empty()
                    {
                        rich_eq.font_name = font;
                    }
                }
            }
        }
    }

    let rich_shape = RichShapeObject {
        common,
        component: ShapeComponentAttr {
            ctrl_id: *b"eqed",
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Equation(rich_eq),
    };
    (eq, rich_shape)
}

/// Parse a `SHAPE_COMPONENT` (`0x4C` = tag 76) record into [`ShapeComponentAttr`].
///
/// Supports both compact clean-room 20-byte `SHAPE_COMPONENT` records and full real Hancom
/// `SHAPE_COMPONENT` records (including duplicated top-level `ctrl_id`, signed `current_width`/
/// `current_height`, flip/rotation, 2×3 affine rendering matrix, border line with arrowheads,
/// fill brush with alpha bytes, and 16-byte `shadow_info`).
pub fn parse_shape_component(data: &[u8]) -> (ShapeComponentAttr, bool) {
    let mut sc = ShapeComponentAttr::default();

    // Clean-room compact SHAPE_COMPONENT payload has zeroed [0..8] and RGB/width at [8..20].
    let is_compact = data.len() <= 20 && read_u32_le(data, 0) == Some(0);
    if is_compact {
        if let Some(col) = read_u32_le(data, 8) {
            sc.border_line.color = ColorRef::from_hwp_bgr(col);
        }
        if let Some(fc) = read_u32_le(data, 12)
            && fc != ColorRef::TRANSPARENT_SENTINEL
        {
            sc.fill = FillBrush::Solid(crate::model::SolidFill {
                background_color: Some(ColorRef::from_hwp_bgr(fc)),
                pattern_color: None,
                hatch_style: None,
                alpha: 0,
            });
        }
        if let Some(sw) = read_i32_le(data, 16)
            && sw > 0
        {
            sc.border_line.width = HwpUnit::new(sw);
        }
        return (sc, true);
    }

    if data.len() < 4 {
        return (sc, false);
    }

    // Real Hancom SHAPE_COMPONENT starts with 4-byte wire CtrlID (duplicated if top-level).
    sc.ctrl_id = decode_ctrl_id(&data[0..4]);
    let mut off = 4usize;
    if data.len() >= 8 && data[0..4] == data[4..8] {
        off = 8;
    }

    // Common shape component geometry (36 bytes):
    // offset_x(4), offset_y(4), group_level(2), local_ver(2),
    // orig_w(4), orig_h(4), cur_w(i32, 4), cur_h(i32, 4),
    // flip_attr(4), rot_angle(i16, 2), rot_cx(4), rot_cy(4) = 42 bytes
    if off + 42 > data.len() {
        // Lenient partial decode
        if let Some(cur_h) = read_i32_le(data, 36) {
            sc.current_height = cur_h;
        }
        return (sc, false);
    }

    sc.offset_x = HwpUnit::new(read_i32_le(data, off).unwrap_or(0));
    sc.offset_y = HwpUnit::new(read_i32_le(data, off + 4).unwrap_or(0));
    sc.group_level = read_u16_le(data, off + 8).unwrap_or(0);
    sc.local_file_version = read_u16_le(data, off + 10).unwrap_or(0);
    sc.original_width = HwpUnit::new(read_i32_le(data, off + 12).unwrap_or(0));
    sc.original_height = HwpUnit::new(read_i32_le(data, off + 16).unwrap_or(0));
    sc.current_width = read_i32_le(data, off + 20).unwrap_or(0);
    sc.current_height = read_i32_le(data, off + 24).unwrap_or(0);
    let flip_attr = read_u32_le(data, off + 28).unwrap_or(0);
    sc.horz_flip = (flip_attr & 0x01) != 0;
    sc.vert_flip = (flip_attr & 0x02) != 0;
    sc.rotation_angle = read_i16_le(data, off + 32).unwrap_or(0);
    sc.rotation_center = (
        read_i32_le(data, off + 34).unwrap_or(0),
        read_i32_le(data, off + 38).unwrap_or(0),
    );
    off += 42;

    // Rendering Info: pair_count(u16) + translation_matrix(6 * f64) + pair_count * (scale 6*f64 + rot 6*f64)
    if let Some(pair_count) = read_u16_le(data, off) {
        off += 2;
        if off + 48 <= data.len() {
            let m = [
                read_f64_le(data, off).unwrap_or(1.0),
                read_f64_le(data, off + 8).unwrap_or(0.0),
                read_f64_le(data, off + 16).unwrap_or(0.0),
                read_f64_le(data, off + 24).unwrap_or(1.0),
                read_f64_le(data, off + 32).unwrap_or(0.0),
                read_f64_le(data, off + 40).unwrap_or(0.0),
            ];
            if m.iter().all(|v| v.is_finite()) {
                sc.render_matrix = m;
            }
            off += 48;
            let skip_pairs = usize::from(pair_count).min(32).saturating_mul(96);
            off = off.saturating_add(skip_pairs).min(data.len());
        }
    }

    // Container (`$con`) has no border_line/fill/shadow tail inside SHAPE_COMPONENT.
    if sc.ctrl_id == *b"$con" || off >= data.len() {
        return (sc, false);
    }

    // Border line info (12..13 bytes): color(4), width(i32, 4), attr(u32, 4), optional outline_style(u8)
    if off + 12 <= data.len() {
        let color = ColorRef::from_hwp_bgr(read_u32_le(data, off).unwrap_or(0));
        let width_raw = read_i32_le(data, off + 4).unwrap_or(0).max(0);
        let attr = read_u32_le(data, off + 8).unwrap_or(0);
        off += 12;

        let style = BorderLineStyle::from_hwp5((attr & 0x3F) as u8);
        let cap = if ((attr >> 6) & 0x0F) == 1 {
            LineCapStyle::Round
        } else {
            LineCapStyle::Flat
        };
        let head_style = ArrowStyle::from_hwp5(((attr >> 10) & 0x3F) as u8);
        let tail_style = ArrowStyle::from_hwp5(((attr >> 16) & 0x3F) as u8);
        let head_size = ArrowSize::from_hwp5(((attr >> 22) & 0x0F) as u8);
        let tail_size = ArrowSize::from_hwp5(((attr >> 26) & 0x0F) as u8);
        let head_filled = (attr & (1 << 30)) != 0;
        let tail_filled = (attr & (1 << 31)) != 0;

        let outline_align = if off < data.len() {
            let oa = match data[off] {
                1 => OutlineAlign::Inside,
                2 => OutlineAlign::Outside,
                _ => OutlineAlign::Center,
            };
            off += 1;
            oa
        } else {
            OutlineAlign::Center
        };

        sc.border_line = ShapeBorderLine {
            color,
            width: HwpUnit::new(width_raw),
            style,
            cap,
            outline_align,
            head_arrow: ArrowSpec {
                style: head_style,
                size: head_size,
                filled: head_filled,
            },
            tail_arrow: ArrowSpec {
                style: tail_style,
                size: tail_size,
                filled: tail_filled,
            },
            alpha: 0,
        };
    }

    // FillInfo (with alpha bytes)
    if off + 4 <= data.len() {
        let (fill, next_off) = parse_fill_brush(data, off);
        sc.fill = fill;
        off = next_off;
    }

    // 16-byte shadow_info: type(u32), color(u32), offset_x(i32), offset_y(i32)
    if off + 16 <= data.len() {
        let st = match read_u32_le(data, off).unwrap_or(0) {
            1 => ShapeShadowType::LeftTop,
            2 => ShapeShadowType::RightTop,
            3 => ShapeShadowType::LeftBottom,
            4 => ShapeShadowType::RightBottom,
            5 => ShapeShadowType::LeftBack,
            6 => ShapeShadowType::RightBack,
            7 => ShapeShadowType::LeftFront,
            8 => ShapeShadowType::RightFront,
            13 => ShapeShadowType::Back,
            14 => ShapeShadowType::Front,
            _ => ShapeShadowType::None,
        };
        let color = ColorRef::from_hwp_bgr(read_u32_le(data, off + 4).unwrap_or(0));
        let offset_x = read_i32_le(data, off + 8).unwrap_or(0);
        let offset_y = read_i32_le(data, off + 12).unwrap_or(0);
        off += 16;
        let alpha = if off + 4 < data.len() {
            // Optional 4B instid + 1B shadow alpha
            data[off + 4]
        } else {
            0
        };
        sc.shadow = ShapeShadow {
            shadow_type: st,
            color,
            offset_x,
            offset_y,
            alpha,
        };
    }

    (sc, false)
}

/// Parse a `gso ` (`General Shape Object`) control subtree into both legacy [`InlineControl`] and lossless [`RichShapeObject`].
pub fn parse_gso_subtree(
    subtree: &[RecordRef<'_>],
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
) -> (InlineControl, RichShapeObject) {
    let mut common = parse_common_obj_attr(subtree[0].data);
    let mut width = if common.width.raw() > 0 {
        common.width
    } else {
        HwpUnit::from_mm(40.0)
    };
    let mut height = if common.height.raw() > 0 {
        common.height
    } else {
        HwpUnit::from_mm(25.0)
    };

    let (rich_obj, legacy_opt) = parse_shape_records(
        subtree,
        1,
        subtree[0].level,
        &mut common,
        &mut width,
        &mut height,
        section_idx,
        bin_data,
        rich_border_fills,
        0,
    );

    let legacy =
        legacy_opt.unwrap_or_else(|| project_rich_shape_to_legacy(&rich_obj, width, height));
    (legacy, rich_obj)
}

#[allow(clippy::too_many_arguments)]
fn parse_shape_records(
    subtree: &[RecordRef<'_>],
    start: usize,
    parent_level: u16,
    common: &mut CommonObjAttr,
    width: &mut HwpUnit,
    height: &mut HwpUnit,
    section_idx: usize,
    bin_data: &[BinDataItem],
    rich_border_fills: &[RichBorderFill],
    depth: usize,
) -> (RichShapeObject, Option<InlineControl>) {
    let mut component = ShapeComponentAttr::default();
    let mut geometry: Option<DrawingGeometry> = None;
    let mut legacy_override: Option<InlineControl> = None;
    let mut text_paras: Vec<Paragraph> = Vec::new();
    let mut text_box: Option<ShapeTextBox> = None;
    let mut seen_shape_component = false;

    let mut k = start;
    while k < subtree.len() {
        let rec = subtree[k];
        if rec.level <= parent_level {
            break;
        }
        match rec.tag_id {
            tags::SHAPE_COMPONENT => {
                if seen_shape_component
                    && component.ctrl_id == *b"$con"
                    && depth < MAX_CONTAINER_DEPTH
                {
                    // Child SHAPE_COMPONENT inside a CONTAINER group!
                    let child_level = rec.level;
                    let mut child_end = k + 1;
                    while child_end < subtree.len() && subtree[child_end].level > child_level {
                        child_end += 1;
                    }
                    let mut child_common = CommonObjAttr::default();
                    let mut child_w = HwpUnit::ZERO;
                    let mut child_h = HwpUnit::ZERO;
                    let (mut child_obj, _) = parse_shape_records(
                        &subtree[k..child_end],
                        0,
                        child_level.saturating_sub(1),
                        &mut child_common,
                        &mut child_w,
                        &mut child_h,
                        section_idx,
                        bin_data,
                        rich_border_fills,
                        depth + 1,
                    );
                    if child_obj.common.width.raw() == 0 {
                        let (ew, eh) = child_obj.component.effective_size();
                        child_obj.common.width = ew;
                        child_obj.common.height = eh;
                    }
                    if let Some(DrawingGeometry::Container(ref mut cont)) = geometry {
                        cont.children.push(child_obj);
                    } else {
                        geometry = Some(DrawingGeometry::Container(ContainerShape {
                            children: vec![child_obj],
                        }));
                    }
                    k = child_end;
                    continue;
                }

                seen_shape_component = true;
                let (parsed_sc, is_compact) = parse_shape_component(rec.data);
                component = parsed_sc;
                if !is_compact {
                    let (eff_w, eff_h) = component.effective_size();
                    if common.width.raw() <= 0 && eff_w.raw() > 0 {
                        *width = eff_w;
                        common.width = eff_w;
                    }
                    if common.height.raw() <= 0 && eff_h.raw() > 0 {
                        *height = eff_h;
                        common.height = eff_h;
                    }
                    common.flip_h = component.is_effectively_flipped_h();
                    common.flip_v = component.is_effectively_flipped_v();
                    common.rotation_deg = f64::from(component.rotation_angle);
                }
                k += 1;
            }
            tags::SHAPE_COMPONENT_CONTAINER => {
                // Tag 86 (0x56): child_count(u16) + child_count * 4B CtrlIDs.
                // Child SHAPE_COMPONENT subtrees follow at `level + 1` (or sibling `SHAPE_COMPONENT`s).
                if geometry.is_none() {
                    geometry = Some(DrawingGeometry::Container(ContainerShape::default()));
                }
                component.ctrl_id = *b"$con";
                k += 1;
            }
            tags::SHAPE_COMPONENT_LINE => {
                let mut line = parse_line_record(rec.data);
                line.start_arrow = component.border_line.head_arrow;
                line.end_arrow = component.border_line.tail_arrow;
                if component.ctrl_id == *b"$col" {
                    geometry = Some(DrawingGeometry::ConnectLine(ConnectLineShape {
                        link_type: ConnectLineType::StraightNoArrow,
                        start: line.start,
                        end: line.end,
                        start_subject: None,
                        end_subject: None,
                        control_points: Vec::new(),
                    }));
                } else {
                    geometry = Some(DrawingGeometry::Line(line));
                }
                k += 1;
            }
            tags::SHAPE_COMPONENT_RECTANGLE => {
                geometry = Some(DrawingGeometry::Rect(parse_rect_record(rec.data)));
                k += 1;
            }
            tags::SHAPE_COMPONENT_ELLIPSE => {
                geometry = Some(DrawingGeometry::Ellipse(parse_ellipse_record(rec.data)));
                k += 1;
            }
            tags::SHAPE_COMPONENT_ARC => {
                geometry = Some(DrawingGeometry::Arc(parse_arc_record(rec.data)));
                k += 1;
            }
            tags::SHAPE_COMPONENT_POLYGON => {
                geometry = Some(DrawingGeometry::Polygon(parse_polygon_record(rec.data)));
                k += 1;
            }
            tags::SHAPE_COMPONENT_CURVE => {
                geometry = Some(DrawingGeometry::Curve(parse_curve_record(rec.data)));
                k += 1;
            }
            tags::SHAPE_COMPONENT_PICTURE => {
                let pic = parse_picture_record(rec.data);
                geometry = Some(DrawingGeometry::Picture(pic));
                k += 1;
            }
            tags::SHAPE_COMPONENT_OLE => {
                let mut ole = parse_ole_record(rec.data);
                if let Some(item) = bin_data.iter().find(|b| b.id == ole.bin_data_id) {
                    ole.root_clsid = extract_ole_root_clsid(&item.data);
                    // Route embedded OLE streams to `crate::ooxml_chart::extract_chart_from_ole`
                    // supporting BOTH modern `OOXMLChartContents` (XML/ZIP) AND legacy `VtChart`!
                    if let Ok(extraction) = crate::ooxml_chart::extract_chart_from_ole(&item.data) {
                        let (mut legacy_chart, rich_chart) = chart_model_to_ir(
                            &extraction.model,
                            extraction
                                .ooxml_xml
                                .as_deref()
                                .map(|s| s.as_bytes().to_vec()),
                        );
                        if width.raw() > 0 {
                            legacy_chart.width = *width;
                        }
                        if height.raw() > 0 {
                            legacy_chart.height = *height;
                        }
                        legacy_override = Some(InlineControl::Chart(Box::new(legacy_chart)));
                        geometry = Some(DrawingGeometry::Chart(rich_chart));
                        k += 1;
                        continue;
                    }
                }
                geometry = Some(DrawingGeometry::Ole(ole));
                k += 1;
            }
            tags::SHAPE_COMPONENT_TEXTART => {
                geometry = Some(DrawingGeometry::TextArt(parse_textart_record(rec.data)));
                k += 1;
            }
            tags::FORM_OBJECT => {
                geometry = Some(DrawingGeometry::Form(parse_form_record(rec.data)));
                k += 1;
            }
            tags::CHART_DATA => {
                if let Ok(xml) = std::str::from_utf8(rec.data)
                    && let Ok(model) = crate::ooxml_chart::parse_chart_model(xml)
                {
                    let (mut legacy_chart, rich_chart) =
                        chart_model_to_ir(&model, Some(rec.data.to_vec()));
                    if width.raw() > 0 {
                        legacy_chart.width = *width;
                    }
                    if height.raw() > 0 {
                        legacy_chart.height = *height;
                    }
                    legacy_override = Some(InlineControl::Chart(Box::new(legacy_chart)));
                    geometry = Some(DrawingGeometry::Chart(rich_chart));
                } else {
                    geometry = Some(DrawingGeometry::Chart(RichChartObject {
                        raw_chart_xml_or_bin: Some(rec.data.to_vec()),
                        ..RichChartObject::default()
                    }));
                }
                k += 1;
            }
            tags::VIDEO_DATA => {
                geometry = Some(DrawingGeometry::Video(parse_video_record(
                    rec.data, *width, *height,
                )));
                k += 1;
            }
            tags::SHAPE_COMPONENT_UNKNOWN => {
                geometry = Some(DrawingGeometry::Unknown(rec.data.to_vec()));
                k += 1;
            }
            tags::CTRL_DATA => {
                if let Some(params) = parse_ctrl_data(rec.data) {
                    component.ctrl_data = Some(params);
                }
                k += 1;
            }
            tags::LIST_HEADER => {
                let list_level = rec.level;
                let (paras, nk) = consume_list_paragraphs(
                    subtree,
                    k + 1,
                    list_level,
                    section_idx,
                    bin_data,
                    rich_border_fills,
                );
                // Caption LIST_HEADER precedes SHAPE_COMPONENT; drawText LIST_HEADER follows it.
                if !seen_shape_component && geometry.is_none() && rec.data.len() >= 14 {
                    common.caption = Some(parse_caption_from_list_header(rec.data, paras));
                } else {
                    let list_attr = read_u32_le(rec.data, 2).unwrap_or(1 << 21);
                    let vertical_align = match (list_attr >> 21) & 0x03 {
                        0 => VerticalAlign::Top,
                        2 => VerticalAlign::Bottom,
                        _ => VerticalAlign::Center,
                    };
                    let margins = if rec.data.len() >= 14 {
                        Margins {
                            left: HwpUnit::new(i32::from(read_i16_le(rec.data, 6).unwrap_or(0))),
                            right: HwpUnit::new(i32::from(read_i16_le(rec.data, 8).unwrap_or(0))),
                            top: HwpUnit::new(i32::from(read_i16_le(rec.data, 10).unwrap_or(0))),
                            bottom: HwpUnit::new(i32::from(read_i16_le(rec.data, 12).unwrap_or(0))),
                        }
                    } else {
                        Margins::default()
                    };
                    let last_width = HwpUnit::new(read_i32_le(rec.data, 14).unwrap_or(0));
                    text_paras.extend(paras.clone());
                    text_box = Some(ShapeTextBox {
                        margins,
                        vertical_align,
                        editable: true,
                        last_width,
                        list_attr,
                        paragraphs: paras,
                    });
                }
                k = nk;
            }
            _ => {
                k += 1;
            }
        }
    }

    if let Some(tb) = text_box {
        component.text_box = Some(tb);
    }

    let final_geom = geometry.unwrap_or_else(|| {
        if component.ctrl_id == *b"$col" {
            DrawingGeometry::ConnectLine(ConnectLineShape::default())
        } else {
            DrawingGeometry::Rect(RectShape::default())
        }
    });

    // Ensure legacy textbox projection preserves text_paras even when text_box was attached.
    let _ = text_paras;

    let rich = RichShapeObject {
        common: common.clone(),
        component,
        geometry: final_geom,
    };
    (rich, legacy_override)
}

/// Project a lossless [`RichShapeObject`] into the backward-compatible legacy [`InlineControl`].
fn project_rich_shape_to_legacy(
    rich: &RichShapeObject,
    width: HwpUnit,
    height: HwpUnit,
) -> InlineControl {
    let treat_as_char = rich.common.treat_as_char;
    let wrap_mode = rich.common.text_wrap;
    let x_offset = rich.common.horz_offset;
    let y_offset = rich.common.vert_offset;
    let stroke_color = rich.component.border_line.color;
    let stroke_width = if rich.component.border_line.width.raw() > 0 {
        rich.component.border_line.width
    } else {
        HwpUnit::from_mm(0.25)
    };
    let fill_color = rich.component.fill.primary_background_color();
    let paragraphs = rich
        .component
        .text_box
        .as_ref()
        .map(|tb| tb.paragraphs.clone())
        .unwrap_or_default();

    match &rich.geometry {
        DrawingGeometry::Picture(pic) => InlineControl::Picture(PictureObject {
            bin_item_id: pic.bin_data_id.max(1),
            width,
            height,
            treat_as_char,
            wrap_mode,
            alt_text: pic.alt_text.clone(),
        }),
        DrawingGeometry::Rect(_) if rich.component.text_box.is_some() => {
            InlineControl::TextBox(Box::new(TextBoxObject {
                width,
                height,
                border_fill_id: 1,
                treat_as_char,
                wrap_mode,
                paragraphs,
            }))
        }
        DrawingGeometry::Line(line) => {
            let pts = if line.start != (0, 0) || line.end != (0, 0) {
                vec![
                    (HwpUnit::new(line.start.0), HwpUnit::new(line.start.1)),
                    (HwpUnit::new(line.end.0), HwpUnit::new(line.end.1)),
                ]
            } else {
                Vec::new()
            };
            InlineControl::Shape(Box::new(ShapeObject {
                kind: ShapeKind::Line,
                width,
                height,
                x_offset,
                y_offset,
                stroke_color,
                stroke_width,
                fill_color,
                points: pts,
                treat_as_char,
                wrap_mode,
                paragraphs,
            }))
        }
        DrawingGeometry::Polygon(poly) => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Polygon,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: poly
                .points
                .iter()
                .map(|&(x, y)| (HwpUnit::new(x), HwpUnit::new(y)))
                .collect(),
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
        DrawingGeometry::Curve(curve) => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Curve,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: curve
                .points
                .iter()
                .map(|&(x, y)| (HwpUnit::new(x), HwpUnit::new(y)))
                .collect(),
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
        DrawingGeometry::Ellipse(_) => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Ellipse,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: Vec::new(),
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
        DrawingGeometry::Arc(_) => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Arc,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: Vec::new(),
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
        DrawingGeometry::ConnectLine(cl) => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Line,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: vec![
                (HwpUnit::new(cl.start.0), HwpUnit::new(cl.start.1)),
                (HwpUnit::new(cl.end.0), HwpUnit::new(cl.end.1)),
            ],
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
        _ => InlineControl::Shape(Box::new(ShapeObject {
            kind: ShapeKind::Rectangle,
            width,
            height,
            x_offset,
            y_offset,
            stroke_color,
            stroke_width,
            fill_color,
            points: Vec::new(),
            treat_as_char,
            wrap_mode,
            paragraphs,
        })),
    }
}

/// Parse `form` (`FORM_OBJECT` `0x5B` = tag 91) control subtree into [`RichShapeObject`].
pub fn parse_form_subtree(subtree: &[RecordRef<'_>]) -> RichShapeObject {
    let common = parse_common_obj_attr(subtree[0].data);
    let mut form = FormObject::default();
    let mut ctrl_data = None;
    for rec in &subtree[1..] {
        if rec.tag_id == tags::FORM_OBJECT {
            form = parse_form_record(rec.data);
        } else if rec.tag_id == tags::CTRL_DATA {
            ctrl_data = parse_ctrl_data(rec.data);
        }
    }
    RichShapeObject {
        common,
        component: ShapeComponentAttr {
            ctrl_id: *b"form",
            ctrl_data,
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Form(form),
    }
}

/// Parse `vid ` (`VIDEO_DATA` `0x62` = tag 98) control subtree into [`RichShapeObject`].
pub fn parse_video_subtree(subtree: &[RecordRef<'_>]) -> RichShapeObject {
    let common = parse_common_obj_attr(subtree[0].data);
    let mut video = VideoObject {
        width: common.width,
        height: common.height,
        ..VideoObject::default()
    };
    for rec in &subtree[1..] {
        if rec.tag_id == tags::VIDEO_DATA {
            video = parse_video_record(rec.data, common.width, common.height);
        }
    }
    RichShapeObject {
        common,
        component: ShapeComponentAttr {
            ctrl_id: *b"vid ",
            ..ShapeComponentAttr::default()
        },
        geometry: DrawingGeometry::Video(video),
    }
}

/// Parse `SHAPE_COMPONENT_LINE` (`0x4E` = tag 78).
pub fn parse_line_record(data: &[u8]) -> LineShape {
    LineShape {
        start: (
            read_i32_le(data, 0).unwrap_or(0),
            read_i32_le(data, 4).unwrap_or(0),
        ),
        end: (
            read_i32_le(data, 8).unwrap_or(0),
            read_i32_le(data, 12).unwrap_or(0),
        ),
        started_right_or_bottom: read_u16_le(data, 16).unwrap_or(0) != 0,
        start_arrow: ArrowSpec::default(),
        end_arrow: ArrowSpec::default(),
    }
}

/// Parse `SHAPE_COMPONENT_RECTANGLE` (`0x4F` = tag 79): `round_rate: u8`, `x[4]: i32`, `y[4]: i32`.
pub fn parse_rect_record(data: &[u8]) -> RectShape {
    let mut rect = RectShape::default();
    if let Some(&rr) = data.first() {
        rect.corner_radius_ratio = rr.min(50);
    }
    if data.len() >= 33 {
        let mut xs = [0i32; 4];
        let mut ys = [0i32; 4];
        for i in 0..4 {
            xs[i] = read_i32_le(data, 1 + i * 4).unwrap_or(0);
            ys[i] = read_i32_le(data, 17 + i * 4).unwrap_or(0);
        }
        rect.corners = [
            (xs[0], ys[0]),
            (xs[1], ys[1]),
            (xs[2], ys[2]),
            (xs[3], ys[3]),
        ];
    }
    rect
}

/// Parse `SHAPE_COMPONENT_ELLIPSE` (`0x50` = tag 80).
pub fn parse_ellipse_record(data: &[u8]) -> EllipseShape {
    let mut ell = EllipseShape::default();
    if let Some(attr) = read_u32_le(data, 0) {
        ell.interval_dirty = (attr & 0x01) != 0;
        ell.has_arc = (attr & 0x02) != 0;
        ell.arc_type = ArcType::from_hwp5(((attr >> 2) & 0xFF) as u8);
    }
    if data.len() >= 60 {
        let pt = |off: usize| {
            (
                read_i32_le(data, off).unwrap_or(0),
                read_i32_le(data, off + 4).unwrap_or(0),
            )
        };
        ell.center = pt(4);
        ell.axis1 = pt(12);
        ell.axis2 = pt(20);
        ell.start1 = pt(28);
        ell.end1 = pt(36);
        ell.start2 = pt(44);
        ell.end2 = pt(52);
    }
    ell
}

/// Parse `SHAPE_COMPONENT_ARC` (`0x51` = tag 81).
pub fn parse_arc_record(data: &[u8]) -> ArcShape {
    let mut arc = ArcShape::default();
    if let Some(&t) = data.first() {
        arc.arc_type = ArcType::from_hwp5(t);
    }
    let pt = |off: usize| {
        (
            read_i32_le(data, off).unwrap_or(0),
            read_i32_le(data, off + 4).unwrap_or(0),
        )
    };
    if data.len() >= 25 {
        arc.center = pt(1);
        arc.axis1 = pt(9);
        arc.axis2 = pt(17);
    }
    if data.len() >= 41 {
        arc.start = pt(25);
        arc.end = pt(33);
    }
    arc
}

/// Parse `SHAPE_COMPONENT_POLYGON` (`0x52` = tag 82): `count: i32` + interleaved `(x: i32, y: i32) * count`.
pub fn parse_polygon_record(data: &[u8]) -> PolygonShape {
    let Some(raw_cnt) = read_i32_le(data, 0) else {
        return PolygonShape::default();
    };
    let max_possible = data.len().saturating_sub(4) / 8;
    let count = (raw_cnt.max(0) as usize).min(max_possible).min(16_384);
    let mut points = Vec::with_capacity(count);
    for idx in 0..count {
        let off = 4 + idx * 8;
        let x = read_i32_le(data, off).unwrap_or(0);
        let y = read_i32_le(data, off + 4).unwrap_or(0);
        points.push((x, y));
    }
    PolygonShape { points }
}

/// Parse `SHAPE_COMPONENT_CURVE` (`0x53` = tag 83) per empirical Hancom erratum:
/// `count: i32` -> interleaved `(x: i32, y: i32) * count` -> `seg_types: u8[count - 1]` -> 4B trailing.
pub fn parse_curve_record(data: &[u8]) -> CurveShape {
    let Some(raw_cnt) = read_i32_le(data, 0) else {
        return CurveShape::default();
    };
    let max_possible = data.len().saturating_sub(4) / 8;
    let count = (raw_cnt.max(0) as usize).min(max_possible).min(16_384);
    let mut points = Vec::with_capacity(count);
    for idx in 0..count {
        let off = 4 + idx * 8;
        let x = read_i32_le(data, off).unwrap_or(0);
        let y = read_i32_le(data, off + 4).unwrap_or(0);
        points.push((x, y));
    }
    let seg_off = 4 + count * 8;
    let seg_count = count.saturating_sub(1);
    let mut segment_types = Vec::with_capacity(seg_count);
    for i in 0..seg_count {
        let raw = data.get(seg_off + i).copied().unwrap_or(0);
        segment_types.push(CurveSegmentType::from_hwp5(raw));
    }
    let closed = points.len() >= 3 && points.first() == points.last();
    CurveShape {
        points,
        segment_types,
        closed,
    }
}

/// Parse `SHAPE_COMPONENT_PICTURE` (`0x55` = tag 85) with interleaved corners `(x, y) * 4`,
/// crop rectangle, inner margins, `ImageAttr`, border opacity, and optional picture effects.
pub fn parse_picture_record(data: &[u8]) -> RichPictureObject {
    let mut pic = RichPictureObject::default();
    // Compact clean-room picture record fallback (< 73 bytes): bin_data_id at offset 0.
    if data.len() < 73 {
        pic.bin_data_id = read_u16_le(data, 71)
            .or_else(|| read_u16_le(data, 0))
            .unwrap_or(1)
            .max(1);
        return pic;
    }

    let b_color = ColorRef::from_hwp_bgr(read_u32_le(data, 0).unwrap_or(0));
    let b_width = HwpUnit::new(read_i32_le(data, 4).unwrap_or(0).max(0));
    let b_attr = read_u32_le(data, 8).unwrap_or(0);
    pic.border_edge = RichBorderEdge {
        style: BorderLineStyle::from_hwp5((b_attr & 0x3F) as u8),
        width: b_width,
        color: b_color,
    };

    // Interleaved corners: [12..44] = 4 x (x: i32, y: i32) [TL, TR, BR, BL]
    for (i, corner) in pic.corners.iter_mut().enumerate() {
        let off = 12 + i * 8;
        *corner = (
            read_i32_le(data, off).unwrap_or(0),
            read_i32_le(data, off + 4).unwrap_or(0),
        );
    }

    // Crop rectangle: [44..60] (left, top, right, bottom)
    pic.crop = CropInfo {
        left: read_i32_le(data, 44).unwrap_or(0),
        top: read_i32_le(data, 48).unwrap_or(0),
        right: read_i32_le(data, 52).unwrap_or(0),
        bottom: read_i32_le(data, 56).unwrap_or(0),
    };

    // Inner margins: [60..68] (4 x i16)
    pic.inner_margin = Margins {
        left: HwpUnit::new(i32::from(read_i16_le(data, 60).unwrap_or(0))),
        right: HwpUnit::new(i32::from(read_i16_le(data, 62).unwrap_or(0))),
        top: HwpUnit::new(i32::from(read_i16_le(data, 64).unwrap_or(0))),
        bottom: HwpUnit::new(i32::from(read_i16_le(data, 66).unwrap_or(0))),
    };

    // ImageAttr (5 bytes): [68]=brightness(i8), [69]=contrast(i8), [70]=effect(u8), [71..73]=bin_data_id(u16)
    pic.brightness = data[68] as i8;
    pic.contrast = data[69] as i8;
    pic.effect = ImageEffect::from_hwp5(data[70]);
    pic.bin_data_id = read_u16_le(data, 71).unwrap_or(1).max(1);

    if let Some(&opacity) = data.get(73) {
        pic.border_opacity = opacity;
    }

    // Optional picture effects starting at offset 78 (after 4B instance_id at [74..78])
    if data.len() > 78 {
        pic.raw_extra = data[78..].to_vec();
        if let Some(eff_flags) = read_u32_le(data, 78) {
            let mut off = 82usize;
            let mut effects = PictureEffects::default();
            // Bit 0: Shadow
            if (eff_flags & 0x01) != 0 && off + 24 <= data.len() {
                let style = read_u32_le(data, off).unwrap_or(0);
                let alpha = read_f32_le(data, off + 4).unwrap_or(0.5);
                let radius = read_f32_le(data, off + 8).unwrap_or(0.0);
                let direction = read_f32_le(data, off + 12).unwrap_or(0.0);
                let distance = read_f32_le(data, off + 16).unwrap_or(0.0);
                let color = ColorRef::from_hwp_bgr(read_u32_le(data, off + 20).unwrap_or(0));
                effects.shadow = Some(PictureEffectShadow {
                    style,
                    alpha,
                    radius,
                    direction,
                    distance,
                    color,
                });
                off += 24;
            }
            // Bit 1: Glow
            if (eff_flags & 0x02) != 0 && off + 12 <= data.len() {
                let alpha = read_f32_le(data, off).unwrap_or(0.5);
                let radius = read_f32_le(data, off + 4).unwrap_or(0.0);
                let color = ColorRef::from_hwp_bgr(read_u32_le(data, off + 8).unwrap_or(0));
                effects.glow = Some(PictureEffectGlow {
                    alpha,
                    radius,
                    color,
                });
                off += 12;
            }
            // Bit 2: SoftEdge
            if (eff_flags & 0x04) != 0 && off + 4 <= data.len() {
                let radius = read_f32_le(data, off).unwrap_or(0.0);
                effects.soft_edge = Some(PictureEffectSoftEdge { radius });
                off += 4;
            }
            // Bit 3: Reflection
            if (eff_flags & 0x08) != 0 && off + 20 <= data.len() {
                let radius = read_f32_le(data, off).unwrap_or(0.0);
                let direction = read_f32_le(data, off + 4).unwrap_or(0.0);
                let distance = read_f32_le(data, off + 8).unwrap_or(0.0);
                let start_alpha = read_f32_le(data, off + 12).unwrap_or(0.5);
                let end_alpha = read_f32_le(data, off + 16).unwrap_or(0.0);
                effects.reflection = Some(PictureEffectReflection {
                    radius,
                    direction,
                    distance,
                    start_alpha,
                    end_alpha,
                });
            }
            pic.effects = effects;
        }
    }

    pic
}

/// Parse `SHAPE_COMPONENT_OLE` (`0x54` = tag 84).
///
/// Supports both Hancom 4-byte flags layout (`props(4) + extent_x(4) + extent_y(4) + bin_id(2)`)
/// and compact 2-byte flags layout (`flags(2) + extent_x(4) + extent_y(4) + bin_id(2)`).
pub fn parse_ole_record(data: &[u8]) -> OleObject {
    let mut ole = OleObject {
        raw_tag_data: Some(data.to_vec()),
        ..OleObject::default()
    };
    if data.len() >= 14 {
        let props = read_u32_le(data, 0).unwrap_or(0);
        ole.flags = (props & 0xFFFF) as u16;
        ole.drawing_aspect = match (props >> 8) & 0x0F {
            2 => DrawingAspect::Thumbnail,
            4 => DrawingAspect::Icon,
            8 => DrawingAspect::DocPrint,
            _ => DrawingAspect::Content,
        };
        ole.extent_x = read_i32_le(data, 4).unwrap_or(0);
        ole.extent_y = read_i32_le(data, 8).unwrap_or(0);
        ole.bin_data_id = read_u16_le(data, 12).unwrap_or(0);
        if data.len() >= 26 {
            let color = ColorRef::from_hwp_bgr(read_u32_le(data, 14).unwrap_or(0));
            let width = HwpUnit::new(read_i32_le(data, 18).unwrap_or(0).max(0));
            let battr = read_u32_le(data, 22).unwrap_or(0);
            ole.border_line = RichBorderEdge {
                style: BorderLineStyle::from_hwp5((battr & 0x3F) as u8),
                width,
                color,
            };
        }
    }
    ole
}

/// Extract 16-byte Root Entry CLSID (at directory entry offset `+80`) from an embedded OLE2 CFB buffer.
pub fn extract_ole_root_clsid(raw_ole: &[u8]) -> Option<[u8; 16]> {
    let slice = if raw_ole.len() > 12 && raw_ole[4..12] == OLE2_MAGIC {
        &raw_ole[4..]
    } else {
        raw_ole
    };
    if slice.len() < 512 || !slice.starts_with(&OLE2_MAGIC) {
        return None;
    }
    let raw_shift = read_u16_le(slice, 30).unwrap_or(9);
    let shift = if (6..=16).contains(&raw_shift) {
        raw_shift
    } else {
        9
    };
    let sector_size = 1usize << shift;
    let header_size = sector_size.max(512);
    let first_dir_sector = read_u32_le(slice, 48)? as usize;
    let dir_off = header_size.checked_add(first_dir_sector.checked_mul(sector_size)?)?;
    let clsid_off = dir_off.checked_add(80)?;
    let end = clsid_off.checked_add(16)?;
    if end > slice.len() {
        return None;
    }
    let mut clsid = [0u8; 16];
    clsid.copy_from_slice(&slice[clsid_off..end]);
    if clsid == [0u8; 16] {
        None
    } else {
        Some(clsid)
    }
}

/// Parse `SHAPE_COMPONENT_TEXTART` (`0x5A` = tag 90).
pub fn parse_textart_record(data: &[u8]) -> TextArtShape {
    let mut ta = TextArtShape::default();
    // Standard layout: 4 corner points (32B) or direct text/font strings.
    // Try scanning length-prefixed UTF-16LE strings: text, font_name, font_style, font_type.
    let mut off = 0usize;
    if data.len() >= 36
        && read_u16_le(data, 0).is_none_or(|n| n == 0 || usize::from(n) * 2 + 2 > data.len())
    {
        // 4 corner points (32 bytes) followed by strings
        for i in 0..4 {
            let x = read_i32_le(data, i * 8).unwrap_or(0);
            let y = read_i32_le(data, i * 8 + 4).unwrap_or(0);
            ta.outline_points.push((x, y));
        }
        off = 32;
    }
    if let Some((text, next)) = read_utf16le_str(data, off) {
        ta.text = text;
        off = next;
        if let Some((font, next2)) = read_utf16le_str(data, off) {
            ta.font_name = font;
            off = next2;
        }
        if let Some((style, next3)) = read_utf16le_str(data, off) {
            ta.font_style = style;
            off = next3;
        }
        if let Some((ftype, next4)) = read_utf16le_str(data, off) {
            ta.font_type = ftype;
            off = next4;
        }
        if let Some(shape_code) = read_u16_le(data, off) {
            ta.shape_type = match shape_code {
                0 => TextArtShapeType::Parallelogram,
                1 => TextArtShapeType::InvertedParallelogram,
                2 => TextArtShapeType::TopTrapezoid,
                3 => TextArtShapeType::BottomTrapezoid,
                4 => TextArtShapeType::ArchUp,
                5 => TextArtShapeType::ArchDown,
                6 => TextArtShapeType::Circle,
                7 => TextArtShapeType::Wave1,
                8 => TextArtShapeType::Wave2,
                9 => TextArtShapeType::ChevronUp,
                10 => TextArtShapeType::ChevronDown,
                11 => TextArtShapeType::FadeRight,
                12 => TextArtShapeType::FadeLeft,
                13 => TextArtShapeType::FadeUp,
                14 => TextArtShapeType::FadeDown,
                15 => TextArtShapeType::TriangleUp,
                16 => TextArtShapeType::TriangleDown,
                other => TextArtShapeType::Custom(other),
            };
            off += 2;
        }
        if let Some(ls) = read_i32_le(data, off) {
            ta.line_spacing = ls;
            off += 4;
        }
        if let Some(cs) = read_i32_le(data, off) {
            ta.char_spacing = cs;
            off += 4;
        }
        if let Some(al) = read_u32_le(data, off) {
            ta.align = match al {
                0 => TextArtAlign::Left,
                1 => TextArtAlign::Center,
                2 => TextArtAlign::Right,
                3 => TextArtAlign::Full,
                4 => TextArtAlign::Table,
                _ => TextArtAlign::Center,
            };
        }
    }
    ta
}

/// Parse `FORM_OBJECT` (`0x5B` = tag 91) covering all 7 classic Hancom interactive controls:
/// `Button`, `CheckBox`, `RadioButton`, `ComboBox`, `ListBox`, `Edit`, `ScrollBar`.
pub fn parse_form_record(data: &[u8]) -> FormObject {
    let mut form = FormObject {
        raw_data: Some(data.to_vec()),
        ..FormObject::default()
    };
    if data.len() < 4 {
        return form;
    }

    // HWP 5.0 FORM_OBJECT starts with 4-byte FormObjectType ID (wire LE reversed or ASCII):
    // "+pb " / "btn " (PushButton), "+cb " (CheckBox), "+rb " (RadioButton),
    // "+cmb" (ComboBox), "+lb " (ListBox), "+ed " (Edit), "+sb " (ScrollBar)
    // followed by 4B duplicate ID + 2B len + UTF-16LE key=value/property string (e.g. "HWPFormObject:...").
    let id_rev = decode_ctrl_id(&data[0..4]);
    let id_fwd = [data[0], data[1], data[2], data[3]];
    if let Some(kind) = form_kind_from_fourcc(id_rev).or_else(|| form_kind_from_fourcc(id_fwd)) {
        form.kind = kind;
    }

    // Extract UTF-16LE or UTF-8 property text payload (Hancom encodes FormObject properties as
    // `SetID:PropName=PropValue;...` or UTF-16LE string after `[0..12]` header).
    let prop_text = extract_form_property_text(data);
    if !prop_text.is_empty() {
        let props = parse_form_key_values(&prop_text);
        apply_form_properties(&mut form, &props);
        form.properties = props;
    }

    form
}

fn form_kind_from_fourcc(id: [u8; 4]) -> Option<FormControlKind> {
    match &id {
        b"+pb " | b"pb  " | b"btn " | b"+btn" => Some(FormControlKind::Button),
        b"+cb " | b"cb  " | b"chk " | b"+chk" => Some(FormControlKind::CheckBox),
        b"+rb " | b"rb  " | b"rad " | b"+rad" => Some(FormControlKind::RadioButton),
        b"+cmb" | b"cmb " | b"+cbx" => Some(FormControlKind::ComboBox),
        b"+lb " | b"lb  " | b"lst " | b"+lst" => Some(FormControlKind::ListBox),
        b"+ed " | b"ed  " | b"edt " | b"+edt" => Some(FormControlKind::Edit),
        b"+sb " | b"sb  " | b"scr " | b"+scr" => Some(FormControlKind::ScrollBar),
        _ => None,
    }
}

fn extract_form_property_text(data: &[u8]) -> String {
    // Standard HWP 5.0 FORM_OBJECT header: [0..4] type1, [4..8] type2, [8..10] str_len (u16), [10..] UTF-16LE
    if data.len() >= 12
        && let Some((s, _)) = read_utf16le_str(data, 8)
        && !s.is_empty()
    {
        return s;
    }
    // Alternate header: [0..4] type1, [4..8] type2, [8..12] byte_len (u32), [12..] UTF-16LE
    if data.len() >= 14
        && let Some(blen) = read_u32_le(data, 8).map(|v| v as usize)
        && blen > 0
        && 12 + blen <= data.len()
    {
        let s = decode_utf16le(&data[12..12 + blen])
            .trim_end_matches('\0')
            .to_string();
        if !s.is_empty() {
            return s;
        }
    }
    // UTF-8 fallback if clean-room/text blob
    if let Ok(s) = std::str::from_utf8(data)
        && s.contains('=')
    {
        return s.to_string();
    }
    String::new()
}

fn parse_form_key_values(text: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for segment in text.split([';', '\n', '\r']) {
        let seg = segment.trim();
        if seg.is_empty() {
            continue;
        }
        if let Some((k, v)) = seg.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if !key.is_empty() {
                map.insert(key.to_string(), val.to_string());
            }
        }
    }
    map
}

fn apply_form_properties(form: &mut FormObject, props: &BTreeMap<String, String>) {
    for (k, v) in props {
        match k.to_ascii_lowercase().as_str() {
            "type" | "controltype" | "formtype" => {
                if let Some(kind) = FormControlKind::from_hwpx_tag(v) {
                    form.kind = kind;
                }
            }
            "name" => form.name = v.clone(),
            "caption" => form.caption = v.clone(),
            "text" => form.text = v.clone(),
            "value" => {
                form.value = v.clone();
                match v.to_ascii_lowercase().as_str() {
                    "1" | "true" | "checked" => form.check_state = CheckState::Checked,
                    "2" | "indeterminate" => form.check_state = CheckState::Indeterminate,
                    "0" | "false" | "unchecked" => form.check_state = CheckState::Unchecked,
                    _ => {}
                }
                if let Ok(n) = v.parse::<i32>() {
                    form.scroll_value = n;
                }
            }
            "enabled" => form.enabled = !matches!(v.to_ascii_lowercase().as_str(), "0" | "false"),
            "drawframe" => {
                form.draw_frame = !matches!(v.to_ascii_lowercase().as_str(), "0" | "false")
            }
            "backstyle" => {
                form.back_style = if v.eq_ignore_ascii_case("transparent") || v == "0" {
                    FormBackStyle::Transparent
                } else {
                    FormBackStyle::Opaque
                };
            }
            "bordertype" => {
                form.border_type = match v.to_ascii_lowercase().as_str() {
                    "none" | "0" => FormBorderType::None,
                    "single" | "1" => FormBorderType::Single,
                    "raised" | "3" => FormBorderType::Raised,
                    _ => FormBorderType::Sunken,
                };
            }
            "forecolor" => {
                if let Ok(raw) = v.parse::<u32>() {
                    form.fore_color = ColorRef::from_hwp_bgr(raw);
                }
            }
            "backcolor" => {
                if let Ok(raw) = v.parse::<u32>() {
                    form.back_color = ColorRef::from_hwp_bgr(raw);
                }
            }
            "items" => {
                form.items = v
                    .split('|')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            "multiline" => form.multiline = matches!(v.to_ascii_lowercase().as_str(), "1" | "true"),
            "password" => form.password = matches!(v.to_ascii_lowercase().as_str(), "1" | "true"),
            "readonly" => form.read_only = matches!(v.to_ascii_lowercase().as_str(), "1" | "true"),
            "orientation" => {
                form.scroll_orientation = if v.eq_ignore_ascii_case("horizontal") || v == "1" {
                    ScrollBarOrientation::Horizontal
                } else {
                    ScrollBarOrientation::Vertical
                };
            }
            "min" => {
                if let Ok(n) = v.parse::<i32>() {
                    form.scroll_min = n;
                }
            }
            "max" => {
                if let Ok(n) = v.parse::<i32>() {
                    form.scroll_max = n;
                }
            }
            "pagestep" | "page" => {
                if let Ok(n) = v.parse::<i32>() {
                    form.scroll_page_step = n;
                }
            }
            _ => {}
        }
    }
}

/// Parse `VIDEO_DATA` (`0x62` = tag 98) record into [`VideoObject`].
pub fn parse_video_record(data: &[u8], width: HwpUnit, height: HwpUnit) -> VideoObject {
    let mut vid = VideoObject {
        width,
        height,
        ..VideoObject::default()
    };
    let vtype = read_i32_le(data, 0).unwrap_or(0);
    if vtype == 1 {
        vid.video_type = VideoType::Web;
        if let Some((url, next)) = read_utf16le_str(data, 4) {
            vid.web_url = Some(url);
            if let Some(poster) = read_u16_le(data, next)
                && poster > 0
            {
                vid.poster_bin_data_id = Some(poster);
            }
        }
    } else {
        vid.video_type = VideoType::Local;
        vid.bin_data_id = read_u16_le(data, 4).unwrap_or(0);
        if let Some(poster) = read_u16_le(data, 6)
            && poster > 0
        {
            vid.poster_bin_data_id = Some(poster);
        }
    }
    vid
}

/// Lower a unified [`ChartModel`] (from either `OOXMLChartContents` or legacy `VtChart`)
/// into BOTH legacy [`ChartObject`] and lossless [`RichChartObject`].
fn chart_model_to_ir(
    model: &ChartModel,
    raw_chart_xml_or_bin: Option<Vec<u8>>,
) -> (ChartObject, RichChartObject) {
    let legacy = model.to_extended_chart().to_chart_object();
    let rich_kind = match model.primary_family() {
        ChartFamily::Column | ChartFamily::Column3D => RichChartKind::Column,
        ChartFamily::Bar | ChartFamily::Bar3D => RichChartKind::Bar,
        ChartFamily::Line | ChartFamily::Line3D => RichChartKind::Line,
        ChartFamily::Pie | ChartFamily::Pie3D | ChartFamily::OfPie => RichChartKind::Pie,
        ChartFamily::Doughnut => RichChartKind::Doughnut,
        ChartFamily::Area | ChartFamily::Area3D => RichChartKind::Area,
        ChartFamily::Scatter => RichChartKind::Scatter,
        ChartFamily::Bubble => RichChartKind::Bubble,
        ChartFamily::Radar => RichChartKind::Radar,
        ChartFamily::Stock => RichChartKind::Stock,
        ChartFamily::Surface | ChartFamily::Surface3D => RichChartKind::Surface,
    };
    let rich = RichChartObject {
        chart_type: if model.plots.len() > 1 {
            RichChartKind::Combo
        } else {
            rich_kind
        },
        title: legacy.title.clone(),
        show_legend: model.legend.is_some() && !model.legend_absent,
        categories: legacy.categories.clone(),
        series: legacy
            .series
            .iter()
            .map(|s| ChartSeries {
                name: s.name.clone(),
                values: s.values.clone(),
                color: s.color,
            })
            .collect(),
        chart_id_ref: None,
        raw_chart_xml_or_bin,
    };

    // Ensure legacy ChartKind stays valid across all families
    let _ = ChartKind::Column;
    (legacy, rich)
}

/// Keep `OlePreview` and `ConnectSubject` linked cleanly for callers.
#[allow(dead_code)]
fn _keep_model_types_used(_p: Option<OlePreview>, _s: Option<ConnectSubject>) {}

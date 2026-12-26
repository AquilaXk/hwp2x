//! HWPX (KS X 6101 / OWPML) drawing shapes, pictures, equations, charts, OLE, video,
//! recursive containers, and all 7 classic interactive form controls parser.

use crate::model::{
    ArcShape, ArcType, ArrowSize, ArrowSpec, ArrowStyle, BorderLineStyle, Caption, ChartObject,
    ChartSeries, CommonObjAttr, ConnectLineShape, ConnectLineType, ConnectSubject, ContainerShape,
    CropInfo, CurveSegmentType, CurveShape, DrawingAspect, DrawingGeometry, EllipseShape,
    EquationLineMode, EquationObject, FillBrush, FormBackStyle, FormBorderType, FormControlKind,
    FormObject, ImageEffect, LineCapStyle, LineShape, OleObject, OutlineAlign, Paragraph,
    PictureEffectGlow, PictureEffectReflection, PictureEffectShadow, PictureEffectSoftEdge,
    PictureObject, PolygonShape, RectShape, RichBorderEdge, RichChartKind, RichChartObject,
    RichEquationObject, RichPictureObject, RichShapeObject, ScrollBarOrientation, ShapeBorderLine,
    ShapeComponentAttr, ShapeKind, ShapeObject, ShapeShadow, ShapeShadowType, ShapeTextBox,
    TextArtAlign, TextArtShape, TextArtShapeType, TextBoxObject, VideoObject, VideoType,
};
use crate::ooxml_chart::ExtendedChartKind;
use crate::parser::hwpx::controls::{
    apply_common_obj_child, parse_common_obj_start, parse_vert_align,
};
use crate::parser::hwpx::header::{
    FillBrushBuilder, attr_bool, attr_f32, attr_f64, attr_i32, attr_str, attr_u16, attr_u32,
    parse_alpha_attr, parse_color_opt, parse_line_width_attr, resolve_bin_ref,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::events::BytesStart;
use std::collections::HashMap;

// ── Shared `ShapeComponentAttr` Helpers ─────────────────────────────────────

pub(crate) fn apply_shape_component_child(
    name: &str,
    e: &BytesStart<'_>,
    comp: &mut ShapeComponentAttr,
    common: &mut CommonObjAttr,
) -> bool {
    if apply_common_obj_child(name, e, common) {
        return true;
    }
    match name {
        "offset" => {
            comp.offset_x = HwpUnit::new(attr_i32(e, "x").unwrap_or(0));
            comp.offset_y = HwpUnit::new(attr_i32(e, "y").unwrap_or(0));
            true
        }
        "orgSz" => {
            if let Some(w) = attr_i32(e, "width") {
                comp.original_width = HwpUnit::new(w);
            }
            if let Some(h) = attr_i32(e, "height") {
                comp.original_height = HwpUnit::new(h);
            }
            true
        }
        "curSz" => {
            if let Some(w) = attr_i32(e, "width") {
                comp.current_width = w;
            }
            if let Some(h) = attr_i32(e, "height") {
                comp.current_height = h;
            }
            true
        }
        "flip" => {
            comp.horz_flip = attr_bool(e, "horizontal").unwrap_or(false);
            comp.vert_flip = attr_bool(e, "vertical").unwrap_or(false);
            common.flip_h = comp.horz_flip;
            common.flip_v = comp.vert_flip;
            true
        }
        "rotationInfo" => {
            let angle = attr_i32(e, "angle").unwrap_or(0) as i16;
            comp.rotation_angle = angle;
            common.rotation_deg = f64::from(angle);
            comp.rotation_center = (
                attr_i32(e, "centerX").unwrap_or(0),
                attr_i32(e, "centerY").unwrap_or(0),
            );
            comp.rotate_image = attr_bool(e, "rotateimage")
                .or_else(|| attr_bool(e, "rotateImage"))
                .unwrap_or(false);
            true
        }
        "transMatrix" => {
            comp.render_matrix = parse_matrix_2x3(e);
            true
        }
        "scaMatrix" | "rotMatrix" => {
            let m = parse_matrix_2x3(e);
            comp.render_matrix = mul_matrix_2x3(comp.render_matrix, m);
            true
        }
        "lineShape" => {
            comp.border_line = parse_line_shape(e);
            true
        }
        "shadow" => {
            comp.shadow = parse_shape_shadow(e);
            true
        }
        "drawText" => {
            let tb = comp.text_box.get_or_insert_with(ShapeTextBox::default);
            if let Some(lw) = attr_i32(e, "lastWidth") {
                tb.last_width = HwpUnit::new(lw);
            }
            if let Some(ed) = attr_bool(e, "editable") {
                tb.editable = ed;
            }
            true
        }
        "textMargin" => {
            let tb = comp.text_box.get_or_insert_with(ShapeTextBox::default);
            tb.margins = Margins {
                left: HwpUnit::new(attr_i32(e, "left").unwrap_or(0)),
                right: HwpUnit::new(attr_i32(e, "right").unwrap_or(0)),
                top: HwpUnit::new(attr_i32(e, "top").unwrap_or(0)),
                bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(0)),
            };
            true
        }
        "renderingInfo" => true,
        _ => false,
    }
}

fn parse_matrix_2x3(e: &BytesStart<'_>) -> [f64; 6] {
    [
        attr_f64(e, "e1").unwrap_or(1.0),
        attr_f64(e, "e2").unwrap_or(0.0),
        attr_f64(e, "e4").unwrap_or(0.0),
        attr_f64(e, "e5").unwrap_or(1.0),
        attr_f64(e, "e3").unwrap_or(0.0),
        attr_f64(e, "e6").unwrap_or(0.0),
    ]
}

fn mul_matrix_2x3(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    let [a1, b1, c1, d1, tx1, ty1] = m1;
    let [a2, b2, c2, d2, tx2, ty2] = m2;
    [
        a1 * a2 + b1 * c2,
        a1 * b2 + b1 * d2,
        c1 * a2 + d1 * c2,
        c1 * b2 + d1 * d2,
        a1 * tx2 + b1 * ty2 + tx1,
        c1 * tx2 + d1 * ty2 + ty1,
    ]
}

pub(crate) fn parse_line_shape(e: &BytesStart<'_>) -> ShapeBorderLine {
    let color = parse_color_opt(attr_str(e, "color").as_deref()).unwrap_or(ColorRef::BLACK);
    let width = attr_str(e, "width")
        .map(|s| parse_line_width_attr(&s))
        .unwrap_or_else(|| HwpUnit::from_mm(0.12));
    let style = attr_str(e, "style")
        .map(|s| BorderLineStyle::from_hwpx_str(&s))
        .unwrap_or(BorderLineStyle::Solid);
    let cap = match attr_str(e, "endCap")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "ROUND" => LineCapStyle::Round,
        _ => LineCapStyle::Flat,
    };
    let outline_align = match attr_str(e, "outlineStyle")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "INNER" | "INSIDE" => OutlineAlign::Inside,
        "OUTER" | "OUTSIDE" => OutlineAlign::Outside,
        _ => OutlineAlign::Center,
    };
    let head_arrow = ArrowSpec {
        style: attr_str(e, "headStyle")
            .map(|s| ArrowStyle::from_hwpx_str(&s))
            .unwrap_or_default(),
        size: attr_str(e, "headSz")
            .map(|s| ArrowSize::from_hwpx_str(&s))
            .unwrap_or_default(),
        filled: attr_bool(e, "headFill").unwrap_or(true),
    };
    let tail_arrow = ArrowSpec {
        style: attr_str(e, "tailStyle")
            .map(|s| ArrowStyle::from_hwpx_str(&s))
            .unwrap_or_default(),
        size: attr_str(e, "tailSz")
            .map(|s| ArrowSize::from_hwpx_str(&s))
            .unwrap_or_default(),
        filled: attr_bool(e, "tailFill").unwrap_or(true),
    };
    let alpha = parse_alpha_attr(e);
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

pub(crate) fn parse_shape_shadow(e: &BytesStart<'_>) -> ShapeShadow {
    let shadow_type = match attr_str(e, "type")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "PARSED_LEFT_TOP" | "LEFT_TOP" => ShapeShadowType::LeftTop,
        "RIGHT_TOP" => ShapeShadowType::RightTop,
        "LEFT_BOTTOM" => ShapeShadowType::LeftBottom,
        "RIGHT_BOTTOM" => ShapeShadowType::RightBottom,
        "LEFT_BACK" => ShapeShadowType::LeftBack,
        "RIGHT_BACK" => ShapeShadowType::RightBack,
        "LEFT_FRONT" => ShapeShadowType::LeftFront,
        "RIGHT_FRONT" => ShapeShadowType::RightFront,
        "BACK" => ShapeShadowType::Back,
        "FRONT" => ShapeShadowType::Front,
        _ => ShapeShadowType::None,
    };
    ShapeShadow {
        shadow_type,
        color: parse_color_opt(attr_str(e, "color").as_deref())
            .unwrap_or(ColorRef::rgb(178, 178, 178)),
        offset_x: attr_i32(e, "offsetX").unwrap_or(0),
        offset_y: attr_i32(e, "offsetY").unwrap_or(0),
        alpha: parse_alpha_attr(e),
    }
}

// ── Picture Builder (`hp:pic`) ──────────────────────────────────────────────

#[derive(Debug)]
pub(crate) struct PicBuilder {
    pub(crate) legacy: PictureObject,
    pub(crate) common: CommonObjAttr,
    pub(crate) comp: ShapeComponentAttr,
    pub(crate) rich: RichPictureObject,
    pub(crate) in_effects: bool,
}

impl PicBuilder {
    pub(crate) fn from_start(e: &BytesStart<'_>, bin_lookup: &HashMap<String, u16>) -> Self {
        let bin_item_id =
            resolve_bin_ref(attr_str(e, "binaryItemIDRef").as_deref(), bin_lookup).unwrap_or(1);
        let width = HwpUnit::new(attr_i32(e, "width").unwrap_or(11338));
        let height = HwpUnit::new(attr_i32(e, "height").unwrap_or(8504));
        let alt_text = attr_str(e, "alt").unwrap_or_default();
        let mut common = parse_common_obj_start(e);
        common.treat_as_char = true;
        let wrap_mode = common.text_wrap;
        let mut comp = ShapeComponentAttr {
            ctrl_id: *b"$pic",
            group_level: attr_u16(e, "groupLevel").unwrap_or(0),
            ..ShapeComponentAttr::default()
        };
        comp.original_width = width;
        comp.original_height = height;
        let rich = RichPictureObject {
            bin_data_id: bin_item_id,
            reverse: attr_bool(e, "reverse").unwrap_or(false),
            alt_text: alt_text.clone(),
            ..RichPictureObject::default()
        };
        Self {
            legacy: PictureObject {
                bin_item_id,
                width,
                height,
                treat_as_char: true,
                wrap_mode,
                alt_text,
            },
            common,
            comp,
            rich,
            in_effects: false,
        }
    }

    pub(crate) fn handle_child(
        &mut self,
        name: &str,
        e: &BytesStart<'_>,
        bin_lookup: &HashMap<String, u16>,
    ) {
        if self.in_effects {
            match name {
                "shadow" => {
                    self.rich.effects.shadow = Some(PictureEffectShadow {
                        style: attr_u32(e, "style").unwrap_or(0),
                        alpha: attr_f32(e, "alpha").unwrap_or(0.0),
                        radius: attr_f32(e, "radius").unwrap_or(0.0),
                        direction: attr_f32(e, "direction").unwrap_or(0.0),
                        distance: attr_f32(e, "distance").unwrap_or(0.0),
                        color: parse_color_opt(attr_str(e, "color").as_deref())
                            .unwrap_or(ColorRef::BLACK),
                    });
                }
                "glow" => {
                    self.rich.effects.glow = Some(PictureEffectGlow {
                        alpha: attr_f32(e, "alpha").unwrap_or(0.0),
                        radius: attr_f32(e, "radius").unwrap_or(0.0),
                        color: parse_color_opt(attr_str(e, "color").as_deref())
                            .unwrap_or(ColorRef::BLACK),
                    });
                }
                "softEdge" => {
                    self.rich.effects.soft_edge = Some(PictureEffectSoftEdge {
                        radius: attr_f32(e, "radius").unwrap_or(0.0),
                    });
                }
                "reflection" => {
                    self.rich.effects.reflection = Some(PictureEffectReflection {
                        radius: attr_f32(e, "radius").unwrap_or(0.0),
                        direction: attr_f32(e, "direction").unwrap_or(0.0),
                        distance: attr_f32(e, "distance").unwrap_or(0.0),
                        start_alpha: attr_f32(e, "startAlpha").unwrap_or(0.0),
                        end_alpha: attr_f32(e, "endAlpha").unwrap_or(0.0),
                    });
                }
                "effectsColor" => {
                    if let Some(c) = parse_color_opt(attr_str(e, "rgb").as_deref()) {
                        if let Some(sh) = self.rich.effects.shadow.as_mut() {
                            sh.color = c;
                        } else if let Some(gl) = self.rich.effects.glow.as_mut() {
                            gl.color = c;
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        match name {
            "effects" => {
                self.in_effects = true;
            }
            "img" => {
                if let Some(id) =
                    resolve_bin_ref(attr_str(e, "binaryItemIDRef").as_deref(), bin_lookup)
                {
                    self.legacy.bin_item_id = id;
                    self.rich.bin_data_id = id;
                }
                self.rich.brightness = attr_i32(e, "bright").unwrap_or(0).clamp(-100, 100) as i8;
                self.rich.contrast = attr_i32(e, "contrast").unwrap_or(0).clamp(-100, 100) as i8;
                if let Some(ef) = attr_str(e, "effect") {
                    self.rich.effect = ImageEffect::from_hwpx_str(&ef);
                }
                self.rich.transparency = parse_alpha_attr(e);
            }
            "pt0" => {
                self.rich.corners[0] =
                    (attr_i32(e, "x").unwrap_or(0), attr_i32(e, "y").unwrap_or(0));
            }
            "pt1" => {
                self.rich.corners[1] =
                    (attr_i32(e, "x").unwrap_or(0), attr_i32(e, "y").unwrap_or(0));
            }
            "pt2" => {
                self.rich.corners[2] =
                    (attr_i32(e, "x").unwrap_or(0), attr_i32(e, "y").unwrap_or(0));
            }
            "pt3" => {
                self.rich.corners[3] =
                    (attr_i32(e, "x").unwrap_or(0), attr_i32(e, "y").unwrap_or(0));
            }
            "imgClip" => {
                self.rich.crop = CropInfo {
                    left: attr_i32(e, "left").unwrap_or(0),
                    top: attr_i32(e, "top").unwrap_or(0),
                    right: attr_i32(e, "right").unwrap_or(0),
                    bottom: attr_i32(e, "bottom").unwrap_or(0),
                };
            }
            "inMargin" => {
                self.rich.inner_margin = Margins {
                    left: HwpUnit::new(attr_i32(e, "left").unwrap_or(0)),
                    right: HwpUnit::new(attr_i32(e, "right").unwrap_or(0)),
                    top: HwpUnit::new(attr_i32(e, "top").unwrap_or(0)),
                    bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(0)),
                };
            }
            "imgDim" => {
                self.rich.img_dim = (
                    attr_u32(e, "dimwidth").unwrap_or(0),
                    attr_u32(e, "dimheight").unwrap_or(0),
                );
            }
            _ => {
                apply_shape_component_child(name, e, &mut self.comp, &mut self.common);
                if matches!(name, "orgSz" | "curSz" | "sz") {
                    if let Some(w) = attr_i32(e, "width")
                        && w > 0
                    {
                        self.legacy.width = HwpUnit::new(w);
                    }
                    if let Some(h) = attr_i32(e, "height")
                        && h > 0
                    {
                        self.legacy.height = HwpUnit::new(h);
                    }
                } else if name == "pos"
                    && let Some(tac) = attr_bool(e, "treatAsChar")
                {
                    self.legacy.treat_as_char = tac;
                } else if name == "lineShape" {
                    self.rich.border_edge = RichBorderEdge {
                        style: self.comp.border_line.style,
                        width: self.comp.border_line.width,
                        color: self.comp.border_line.color,
                    };
                    self.rich.border_opacity = self.comp.border_line.alpha;
                }
            }
        }
    }

    pub(crate) fn set_caption(&mut self, caption: Caption) {
        self.common.caption = Some(caption);
    }

    pub(crate) fn finish(self) -> (PictureObject, RichShapeObject) {
        let rich_obj = RichShapeObject {
            common: self.common,
            component: self.comp,
            geometry: DrawingGeometry::Picture(self.rich),
        };
        (self.legacy, rich_obj)
    }
}

// ── Equation Builder (`hp:equation`) ────────────────────────────────────────

#[derive(Debug)]
pub(crate) struct EquationBuilder {
    pub(crate) legacy: EquationObject,
    pub(crate) common: CommonObjAttr,
    pub(crate) rich: RichEquationObject,
    pub(crate) in_script: bool,
}

impl EquationBuilder {
    pub(crate) fn from_start(e: &BytesStart<'_>) -> Self {
        let base_size = HwpUnit::new(attr_i32(e, "baseUnit").unwrap_or(1100));
        let color = parse_color_opt(attr_str(e, "textColor").as_deref()).unwrap_or(ColorRef::BLACK);
        // Spec §4.4 defaults: version="Equation Version 60", baseLine="85", font="HYhwpEQ".
        let baseline = attr_i32(e, "baseLine").unwrap_or(85) as i16;
        let version = attr_str(e, "version")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Equation Version 60".to_string());
        let font_name = attr_str(e, "font")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "HYhwpEQ".to_string());
        let line_mode = match attr_str(e, "lineMode")
            .unwrap_or_default()
            .to_ascii_uppercase()
            .as_str()
        {
            "LINE" => EquationLineMode::Line,
            _ => EquationLineMode::Char,
        };
        let mut common = parse_common_obj_start(e);
        common.treat_as_char = true;
        let legacy = EquationObject {
            script: String::new(),
            base_size,
            color,
            width: HwpUnit::ZERO,
            height: HwpUnit::ZERO,
            treat_as_char: true,
        };
        let rich = RichEquationObject {
            script: String::new(),
            base_size,
            color,
            baseline,
            version,
            font_name,
            line_mode,
            properties: 0,
        };
        Self {
            legacy,
            common,
            rich,
            in_script: false,
        }
    }

    pub(crate) fn handle_child(&mut self, name: &str, e: &BytesStart<'_>) {
        if apply_common_obj_child(name, e, &mut self.common) {
            if name == "sz" {
                self.legacy.width = self.common.width;
                self.legacy.height = self.common.height;
            } else if name == "pos" {
                self.legacy.treat_as_char = self.common.treat_as_char;
            }
        }
    }

    pub(crate) fn push_script(&mut self, txt: &str) {
        self.legacy.script.push_str(txt);
        self.rich.script.push_str(txt);
    }

    pub(crate) fn set_caption(&mut self, caption: Caption) {
        self.common.caption = Some(caption);
    }

    pub(crate) fn finish(self) -> (EquationObject, RichShapeObject) {
        let comp = ShapeComponentAttr {
            ctrl_id: *b"eqed",
            ..ShapeComponentAttr::default()
        };
        let rich_obj = RichShapeObject {
            common: self.common,
            component: comp,
            geometry: DrawingGeometry::Equation(self.rich),
        };
        (self.legacy, rich_obj)
    }
}

// ── Chart Builder (`hp:chart`) ──────────────────────────────────────────────

#[derive(Debug)]
pub(crate) struct ChartBuilder {
    pub(crate) legacy: Option<ChartObject>,
    pub(crate) common: CommonObjAttr,
    pub(crate) rich: RichChartObject,
}

impl ChartBuilder {
    pub(crate) fn from_start(e: &BytesStart<'_>, chart_xmls: &HashMap<String, String>) -> Self {
        let common = parse_common_obj_start(e);
        let raw_ref = attr_str(e, "chartIDRef");
        let mut rich = RichChartObject {
            chart_id_ref: raw_ref.clone(),
            ..RichChartObject::default()
        };
        let mut legacy = None;

        if let Some(ref r) = raw_ref {
            let norm = r
                .trim()
                .trim_start_matches("./")
                .trim_start_matches('/')
                .to_ascii_lowercase();
            let base = norm.rsplit('/').next().unwrap_or(&norm);
            if let Some(xml) = chart_xmls.get(&norm).or_else(|| chart_xmls.get(base)) {
                rich.raw_chart_xml_or_bin = Some(xml.as_bytes().to_vec());
                if let Ok(ext) = crate::ooxml_chart::parse_ooxml_chart_extended(xml) {
                    rich.chart_type = map_extended_chart_kind(&ext);
                    rich.title = ext.title.clone();
                    rich.show_legend = ext.show_legend;
                    rich.categories = ext.categories.clone();
                    rich.series = ext
                        .series
                        .iter()
                        .map(|s| ChartSeries {
                            name: s.name.clone(),
                            values: s.values.clone(),
                            color: s.color,
                        })
                        .collect();
                    let mut co = ext.to_chart_object();
                    if common.width.raw() > 0 {
                        co.width = common.width;
                    }
                    if common.height.raw() > 0 {
                        co.height = common.height;
                    }
                    legacy = Some(co);
                } else if let Ok(mut co) = crate::ooxml_chart::parse_ooxml_chart(xml) {
                    if common.width.raw() > 0 {
                        co.width = common.width;
                    }
                    if common.height.raw() > 0 {
                        co.height = common.height;
                    }
                    legacy = Some(co);
                }
            }
        }

        Self {
            legacy,
            common,
            rich,
        }
    }

    pub(crate) fn handle_child(&mut self, name: &str, e: &BytesStart<'_>) {
        if apply_common_obj_child(name, e, &mut self.common)
            && name == "sz"
            && let Some(c) = self.legacy.as_mut()
        {
            if self.common.width.raw() > 0 {
                c.width = self.common.width;
            }
            if self.common.height.raw() > 0 {
                c.height = self.common.height;
            }
        }
    }

    pub(crate) fn set_caption(&mut self, caption: Caption) {
        self.common.caption = Some(caption);
    }

    pub(crate) fn finish(self) -> (Option<ChartObject>, RichShapeObject) {
        let comp = ShapeComponentAttr {
            ctrl_id: *b"$unk",
            ..ShapeComponentAttr::default()
        };
        let rich_obj = RichShapeObject {
            common: self.common,
            component: comp,
            geometry: DrawingGeometry::Chart(self.rich),
        };
        (self.legacy, rich_obj)
    }
}

fn map_extended_chart_kind(ext: &crate::ooxml_chart::ExtendedChart) -> RichChartKind {
    if let Some(model) = ext.model.as_deref() {
        if model.plots.len() > 1 {
            return RichChartKind::Combo;
        }
        if let Some(plot) = model.plots.first() {
            return match plot.family {
                crate::ooxml_chart::ChartFamily::Column
                | crate::ooxml_chart::ChartFamily::Column3D => RichChartKind::Column,
                crate::ooxml_chart::ChartFamily::Bar | crate::ooxml_chart::ChartFamily::Bar3D => {
                    RichChartKind::Bar
                }
                crate::ooxml_chart::ChartFamily::Line | crate::ooxml_chart::ChartFamily::Line3D => {
                    RichChartKind::Line
                }
                crate::ooxml_chart::ChartFamily::Area | crate::ooxml_chart::ChartFamily::Area3D => {
                    RichChartKind::Area
                }
                crate::ooxml_chart::ChartFamily::Pie
                | crate::ooxml_chart::ChartFamily::Pie3D
                | crate::ooxml_chart::ChartFamily::OfPie => RichChartKind::Pie,
                crate::ooxml_chart::ChartFamily::Doughnut => RichChartKind::Doughnut,
                crate::ooxml_chart::ChartFamily::Scatter => RichChartKind::Scatter,
                crate::ooxml_chart::ChartFamily::Bubble => RichChartKind::Bubble,
                crate::ooxml_chart::ChartFamily::Radar => RichChartKind::Radar,
                crate::ooxml_chart::ChartFamily::Stock => RichChartKind::Stock,
                crate::ooxml_chart::ChartFamily::Surface
                | crate::ooxml_chart::ChartFamily::Surface3D => RichChartKind::Surface,
            };
        }
    }
    match ext.kind {
        ExtendedChartKind::Column => RichChartKind::Column,
        ExtendedChartKind::Bar => RichChartKind::Bar,
        ExtendedChartKind::Line => RichChartKind::Line,
        ExtendedChartKind::Pie => RichChartKind::Pie,
        ExtendedChartKind::Doughnut => RichChartKind::Doughnut,
        ExtendedChartKind::Area => RichChartKind::Area,
        ExtendedChartKind::Scatter => RichChartKind::Scatter,
    }
}

// ── General Drawing Shape Builder (Line, Rect, Ellipse, Arc, Polygon, Curve, ConnectLine, Container, TextArt, OLE, Video) ─

#[derive(Debug)]
pub(crate) enum ShapeBuilderKind {
    Line(LineShape),
    Rect {
        rect: RectShape,
        tb: TextBoxObject,
        has_draw_text: bool,
    },
    Ellipse(EllipseShape),
    Arc(ArcShape),
    Polygon(PolygonShape),
    Curve(CurveShape),
    ConnectLine(ConnectLineShape),
    Container(ContainerShape),
    TextArt(TextArtShape),
    Ole(OleObject),
    Video(VideoObject),
}

#[derive(Debug)]
pub(crate) struct DrawingShapeBuilder {
    pub(crate) tag: String,
    pub(crate) legacy: Option<ShapeObject>,
    pub(crate) common: CommonObjAttr,
    pub(crate) comp: ShapeComponentAttr,
    pub(crate) kind: ShapeBuilderKind,
    pub(crate) fill_builder: Option<FillBrushBuilder>,
    pub(crate) in_control_points: bool,
}

impl DrawingShapeBuilder {
    pub(crate) fn from_start(
        tag: &str,
        e: &BytesStart<'_>,
        bin_lookup: &HashMap<String, u16>,
    ) -> Self {
        let common = parse_common_obj_start(e);
        let group_level = attr_u16(e, "groupLevel").unwrap_or(0);
        let (ctrl_id, kind, legacy_kind) = match tag {
            "line" => {
                let ls = LineShape {
                    started_right_or_bottom: attr_bool(e, "isReverseHV").unwrap_or(false),
                    ..LineShape::default()
                };
                (*b"$lin", ShapeBuilderKind::Line(ls), Some(ShapeKind::Line))
            }
            "rect" => {
                let ratio = attr_u16(e, "ratio").unwrap_or(0).min(50) as u8;
                let rect = RectShape {
                    corner_radius_ratio: ratio,
                    corners: [(0, 0); 4],
                };
                let tb = TextBoxObject {
                    width: HwpUnit::new(attr_i32(e, "width").unwrap_or(11338)),
                    height: HwpUnit::new(attr_i32(e, "height").unwrap_or(5668)),
                    border_fill_id: attr_u16(e, "borderFillIDRef").unwrap_or(1),
                    treat_as_char: false,
                    wrap_mode: common.text_wrap,
                    paragraphs: Vec::new(),
                };
                (
                    *b"$rec",
                    ShapeBuilderKind::Rect {
                        rect,
                        tb,
                        has_draw_text: false,
                    },
                    Some(ShapeKind::Rectangle),
                )
            }
            "ellipse" => {
                let ell = EllipseShape {
                    interval_dirty: attr_bool(e, "intervalDirty").unwrap_or(false),
                    has_arc: attr_bool(e, "hasArcPr").unwrap_or(false),
                    arc_type: parse_arc_type(attr_str(e, "arcType").as_deref()),
                    ..EllipseShape::default()
                };
                (
                    *b"$ell",
                    ShapeBuilderKind::Ellipse(ell),
                    Some(ShapeKind::Ellipse),
                )
            }
            "arc" => {
                let arc = ArcShape {
                    arc_type: parse_arc_type(attr_str(e, "type").as_deref()),
                    ..ArcShape::default()
                };
                (*b"$arc", ShapeBuilderKind::Arc(arc), Some(ShapeKind::Arc))
            }
            "polygon" => (
                *b"$pol",
                ShapeBuilderKind::Polygon(PolygonShape::default()),
                Some(ShapeKind::Polygon),
            ),
            "curve" => (
                *b"$cur",
                ShapeBuilderKind::Curve(CurveShape::default()),
                Some(ShapeKind::Curve),
            ),
            "connectLine" => {
                let cl = ConnectLineShape {
                    link_type: parse_connect_line_type(attr_str(e, "type").as_deref()),
                    ..ConnectLineShape::default()
                };
                (
                    *b"$col",
                    ShapeBuilderKind::ConnectLine(cl),
                    Some(ShapeKind::Line),
                )
            }
            "container" => (
                *b"$con",
                ShapeBuilderKind::Container(ContainerShape::default()),
                None,
            ),
            "textart" => {
                let ta = TextArtShape {
                    text: attr_str(e, "text").unwrap_or_default(),
                    ..TextArtShape::default()
                };
                (
                    *b"$tat",
                    ShapeBuilderKind::TextArt(ta),
                    Some(ShapeKind::Rectangle),
                )
            }
            "ole" => {
                let ole = OleObject {
                    bin_data_id: resolve_bin_ref(
                        attr_str(e, "binaryItemIDRef").as_deref(),
                        bin_lookup,
                    )
                    .unwrap_or(0),
                    drawing_aspect: parse_drawing_aspect(attr_str(e, "drawAspect").as_deref()),
                    ..OleObject::default()
                };
                (*b"$ole", ShapeBuilderKind::Ole(ole), None)
            }
            "video" => {
                let vtype = match attr_str(e, "videotype")
                    .or_else(|| attr_str(e, "videoType"))
                    .unwrap_or_default()
                    .to_ascii_uppercase()
                    .as_str()
                {
                    "WEB" => VideoType::Web,
                    _ => VideoType::Local,
                };
                let vid = VideoObject {
                    video_type: vtype,
                    bin_data_id: resolve_bin_ref(attr_str(e, "fileIDRef").as_deref(), bin_lookup)
                        .unwrap_or(0),
                    web_url: attr_str(e, "webTag").filter(|s| !s.is_empty()),
                    poster_bin_data_id: resolve_bin_ref(
                        attr_str(e, "previewImageIDRef").as_deref(),
                        bin_lookup,
                    ),
                    width: common.width,
                    height: common.height,
                };
                (*b"vid ", ShapeBuilderKind::Video(vid), None)
            }
            _ => (
                *b"$rec",
                ShapeBuilderKind::Rect {
                    rect: RectShape::default(),
                    tb: TextBoxObject {
                        width: HwpUnit::from_mm(40.0),
                        height: HwpUnit::from_mm(20.0),
                        border_fill_id: 1,
                        treat_as_char: false,
                        wrap_mode: common.text_wrap,
                        paragraphs: Vec::new(),
                    },
                    has_draw_text: false,
                },
                Some(ShapeKind::Rectangle),
            ),
        };

        let legacy = legacy_kind.map(|lk| {
            let mut sh = ShapeObject {
                kind: lk,
                wrap_mode: common.text_wrap,
                ..ShapeObject::default()
            };
            if let Some(w) = attr_i32(e, "width") {
                sh.width = HwpUnit::new(w);
            }
            if let Some(h) = attr_i32(e, "height") {
                sh.height = HwpUnit::new(h);
            }
            if let Some(sc) = parse_color_opt(attr_str(e, "strokeColor").as_deref()) {
                sh.stroke_color = sc;
            }
            if let Some(sw) = attr_i32(e, "strokeWidth")
                && sw > 0
            {
                sh.stroke_width = HwpUnit::new(sw);
            }
            if let Some(fc) = parse_color_opt(attr_str(e, "fillColor").as_deref()) {
                sh.fill_color = Some(fc);
            }
            sh
        });

        let comp = ShapeComponentAttr {
            ctrl_id,
            group_level,
            ..ShapeComponentAttr::default()
        };

        Self {
            tag: tag.to_string(),
            legacy,
            common,
            comp,
            kind,
            fill_builder: None,
            in_control_points: false,
        }
    }

    pub(crate) fn handle_child_start(
        &mut self,
        name: &str,
        e: &BytesStart<'_>,
        bin_lookup: &HashMap<String, u16>,
    ) {
        if name == "fillBrush" {
            self.fill_builder = Some(FillBrushBuilder::default());
            return;
        }
        if let Some(fb) = self.fill_builder.as_mut() {
            fb.handle_element(name, e, bin_lookup);
            if name == "winBrush"
                && let Some(fc) = parse_color_opt(attr_str(e, "faceColor").as_deref())
                && let Some(sh) = self.legacy.as_mut()
            {
                sh.fill_color = Some(fc);
            }
            return;
        }
        self.handle_child_inner(name, e, bin_lookup);
    }

    pub(crate) fn handle_child_empty(
        &mut self,
        name: &str,
        e: &BytesStart<'_>,
        bin_lookup: &HashMap<String, u16>,
    ) {
        if let Some(fb) = self.fill_builder.as_mut() {
            fb.handle_element(name, e, bin_lookup);
            if name == "winBrush"
                && let Some(fc) = parse_color_opt(attr_str(e, "faceColor").as_deref())
                && let Some(sh) = self.legacy.as_mut()
            {
                sh.fill_color = Some(fc);
            }
            return;
        }
        self.handle_child_inner(name, e, bin_lookup);
    }

    pub(crate) fn handle_child_end(&mut self, name: &str) {
        if name == "fillBrush"
            && let Some(fb) = self.fill_builder.take()
        {
            self.comp.fill = fb.build();
            if let Some(fc) = self.comp.fill.primary_background_color()
                && let Some(sh) = self.legacy.as_mut()
            {
                sh.fill_color = Some(fc);
            }
        } else if name == "controlPoints" {
            self.in_control_points = false;
        }
    }

    fn handle_child_inner(
        &mut self,
        name: &str,
        e: &BytesStart<'_>,
        _bin_lookup: &HashMap<String, u16>,
    ) {
        if name == "drawText" {
            if let ShapeBuilderKind::Rect { has_draw_text, .. } = &mut self.kind {
                *has_draw_text = true;
            }
        } else if name == "subList" {
            if let Some(tb) = self.comp.text_box.as_mut() {
                tb.vertical_align = parse_vert_align(attr_str(e, "vertAlign").as_deref());
            }
            return;
        } else if name == "controlPoints" {
            self.in_control_points = true;
            return;
        }

        // Handle component & common attrs
        let matched_comp = apply_shape_component_child(name, e, &mut self.comp, &mut self.common);

        // Mirror key attributes onto legacy ShapeObject / TextBoxObject
        if let Some(sh) = self.legacy.as_mut() {
            match name {
                "sz" => {
                    if let Some(w) = attr_i32(e, "width") {
                        sh.width = HwpUnit::new(w);
                    }
                    if let Some(h) = attr_i32(e, "height") {
                        sh.height = HwpUnit::new(h);
                    }
                }
                "pos" => {
                    if let Some(tac) = attr_bool(e, "treatAsChar") {
                        sh.treat_as_char = tac;
                    }
                    if let Some(xo) = attr_i32(e, "horzOffset") {
                        sh.x_offset = HwpUnit::new(xo);
                    }
                    if let Some(yo) = attr_i32(e, "vertOffset") {
                        sh.y_offset = HwpUnit::new(yo);
                    }
                }
                "lineShape" => {
                    sh.stroke_color = self.comp.border_line.color;
                    if self.comp.border_line.width.raw() > 0 {
                        sh.stroke_width = self.comp.border_line.width;
                    }
                }
                "winBrush" => {
                    if let Some(fc) = parse_color_opt(attr_str(e, "faceColor").as_deref()) {
                        sh.fill_color = Some(fc);
                    }
                }
                _ => {}
            }
        }

        // Sync arrowheads from lineShape onto LineShape
        if name == "lineShape"
            && let ShapeBuilderKind::Line(ref mut ls) = self.kind
        {
            ls.start_arrow = self.comp.border_line.head_arrow;
            ls.end_arrow = self.comp.border_line.tail_arrow;
        }

        if let ShapeBuilderKind::Rect { ref mut tb, .. } = self.kind {
            if name == "sz" {
                if let Some(w) = attr_i32(e, "width") {
                    tb.width = HwpUnit::new(w);
                }
                if let Some(h) = attr_i32(e, "height") {
                    tb.height = HwpUnit::new(h);
                }
            } else if name == "pos"
                && let Some(tac) = attr_bool(e, "treatAsChar")
            {
                tb.treat_as_char = tac;
            }
        }

        if let ShapeBuilderKind::Video(ref mut vid) = self.kind
            && name == "sz"
        {
            vid.width = self.common.width;
            vid.height = self.common.height;
        }

        if matched_comp {
            return;
        }

        // Geometry-specific child elements
        match &mut self.kind {
            ShapeBuilderKind::Line(ls) => match name {
                "startPt" => {
                    let pt = parse_pt_i32(e);
                    ls.start = pt;
                    if let Some(sh) = self.legacy.as_mut() {
                        let up = (HwpUnit::new(pt.0), HwpUnit::new(pt.1));
                        if sh.points.is_empty() {
                            sh.points.push(up);
                        } else {
                            sh.points[0] = up;
                        }
                    }
                }
                "endPt" => {
                    let pt = parse_pt_i32(e);
                    ls.end = pt;
                    if let Some(sh) = self.legacy.as_mut() {
                        let up = (HwpUnit::new(pt.0), HwpUnit::new(pt.1));
                        if sh.points.is_empty() {
                            sh.points.push((HwpUnit::ZERO, HwpUnit::ZERO));
                        }
                        if sh.points.len() == 1 {
                            sh.points.push(up);
                        } else {
                            sh.points[1] = up;
                        }
                    }
                }
                _ => {}
            },
            ShapeBuilderKind::Rect { rect, .. } => match name {
                "pt0" => rect.corners[0] = parse_pt_i32(e),
                "pt1" => rect.corners[1] = parse_pt_i32(e),
                "pt2" => rect.corners[2] = parse_pt_i32(e),
                "pt3" => rect.corners[3] = parse_pt_i32(e),
                _ => {}
            },
            ShapeBuilderKind::Ellipse(ell) => match name {
                "center" => ell.center = parse_pt_i32(e),
                "ax1" => ell.axis1 = parse_pt_i32(e),
                "ax2" => ell.axis2 = parse_pt_i32(e),
                "start1" => ell.start1 = parse_pt_i32(e),
                "end1" => ell.end1 = parse_pt_i32(e),
                "start2" => ell.start2 = parse_pt_i32(e),
                "end2" => ell.end2 = parse_pt_i32(e),
                _ => {}
            },
            ShapeBuilderKind::Arc(arc) => match name {
                "center" => arc.center = parse_pt_i32(e),
                "ax1" => arc.axis1 = parse_pt_i32(e),
                "ax2" => arc.axis2 = parse_pt_i32(e),
                "start1" | "start" => arc.start = parse_pt_i32(e),
                "end1" | "end" => arc.end = parse_pt_i32(e),
                _ => {}
            },
            ShapeBuilderKind::Polygon(pol) => {
                if name == "pt" {
                    let pt = parse_pt_i32(e);
                    pol.points.push(pt);
                    if let Some(sh) = self.legacy.as_mut() {
                        sh.points.push((HwpUnit::new(pt.0), HwpUnit::new(pt.1)));
                    }
                }
            }
            ShapeBuilderKind::Curve(cur) => match name {
                "seg" => {
                    let seg_type = match attr_str(e, "type")
                        .unwrap_or_default()
                        .to_ascii_uppercase()
                        .as_str()
                    {
                        "CURVE" => CurveSegmentType::Curve,
                        _ => CurveSegmentType::Line,
                    };
                    let p1 = (
                        attr_i32(e, "x1").unwrap_or(0),
                        attr_i32(e, "y1").unwrap_or(0),
                    );
                    let p2 = (
                        attr_i32(e, "x2").unwrap_or(0),
                        attr_i32(e, "y2").unwrap_or(0),
                    );
                    if cur.points.is_empty() {
                        cur.points.push(p1);
                        if let Some(sh) = self.legacy.as_mut() {
                            sh.points.push((HwpUnit::new(p1.0), HwpUnit::new(p1.1)));
                        }
                    }
                    cur.points.push(p2);
                    cur.segment_types.push(seg_type);
                    if let Some(sh) = self.legacy.as_mut() {
                        sh.points.push((HwpUnit::new(p2.0), HwpUnit::new(p2.1)));
                    }
                }
                "pt" => {
                    let pt = parse_pt_i32(e);
                    cur.points.push(pt);
                    if cur.points.len() > 1 {
                        cur.segment_types.push(CurveSegmentType::Curve);
                    }
                    if let Some(sh) = self.legacy.as_mut() {
                        sh.points.push((HwpUnit::new(pt.0), HwpUnit::new(pt.1)));
                    }
                }
                _ => {}
            },
            ShapeBuilderKind::ConnectLine(cl) => match name {
                "startPt" => {
                    let pt = parse_pt_i32(e);
                    cl.start = pt;
                    if let Some(sid) = attr_u32(e, "subjectIDRef") {
                        cl.start_subject = Some(ConnectSubject {
                            subject_id_ref: sid,
                            subject_idx: attr_u16(e, "subjectIdx").unwrap_or(0),
                        });
                    }
                    if let Some(sh) = self.legacy.as_mut() {
                        let up = (HwpUnit::new(pt.0), HwpUnit::new(pt.1));
                        if sh.points.is_empty() {
                            sh.points.push(up);
                        } else {
                            sh.points[0] = up;
                        }
                    }
                }
                "endPt" => {
                    let pt = parse_pt_i32(e);
                    cl.end = pt;
                    if let Some(sid) = attr_u32(e, "subjectIDRef") {
                        cl.end_subject = Some(ConnectSubject {
                            subject_id_ref: sid,
                            subject_idx: attr_u16(e, "subjectIdx").unwrap_or(0),
                        });
                    }
                    if let Some(sh) = self.legacy.as_mut() {
                        let up = (HwpUnit::new(pt.0), HwpUnit::new(pt.1));
                        if sh.points.is_empty() {
                            sh.points.push((HwpUnit::ZERO, HwpUnit::ZERO));
                        }
                        if sh.points.len() == 1 {
                            sh.points.push(up);
                        } else {
                            sh.points[1] = up;
                        }
                    }
                }
                "point" | "pt" if self.in_control_points => {
                    cl.control_points.push(parse_pt_i32(e));
                }
                _ => {}
            },
            ShapeBuilderKind::TextArt(ta) => match name {
                "textartPr" => {
                    if let Some(f) = attr_str(e, "fontName") {
                        ta.font_name = f;
                    }
                    if let Some(fs) = attr_str(e, "fontStyle") {
                        ta.font_style = fs;
                    }
                    if let Some(ft) = attr_str(e, "fontType") {
                        ta.font_type = ft;
                    }
                    if let Some(ts) = attr_str(e, "textShape") {
                        ta.shape_type = parse_textart_shape(&ts);
                    }
                    if let Some(ls) = attr_i32(e, "lineSpacing") {
                        ta.line_spacing = ls;
                    }
                    if let Some(cs) = attr_i32(e, "charSpacing") {
                        ta.char_spacing = cs;
                    }
                    if let Some(al) = attr_str(e, "align") {
                        ta.align = match al.to_ascii_uppercase().as_str() {
                            "LEFT" => TextArtAlign::Left,
                            "RIGHT" => TextArtAlign::Right,
                            "FULL" => TextArtAlign::Full,
                            "TABLE" => TextArtAlign::Table,
                            _ => TextArtAlign::Center,
                        };
                    }
                }
                "pt" => {
                    ta.outline_points.push(parse_pt_i32(e));
                }
                _ => {}
            },
            ShapeBuilderKind::Ole(ole) => match name {
                "extent" => {
                    ole.extent_x = attr_i32(e, "x").unwrap_or(0);
                    ole.extent_y = attr_i32(e, "y").unwrap_or(0);
                }
                "lineShape" => {
                    ole.border_line = RichBorderEdge {
                        style: self.comp.border_line.style,
                        width: self.comp.border_line.width,
                        color: self.comp.border_line.color,
                    };
                }
                _ => {}
            },
            ShapeBuilderKind::Container(_) | ShapeBuilderKind::Video(_) => {}
        }
    }

    pub(crate) fn push_paragraph(&mut self, p: Paragraph) {
        if let Some(tb) = self.comp.text_box.as_mut() {
            tb.paragraphs.push(p.clone());
        }
        match &mut self.kind {
            ShapeBuilderKind::Rect {
                tb, has_draw_text, ..
            } => {
                if *has_draw_text {
                    tb.paragraphs.push(p);
                } else if let Some(sh) = self.legacy.as_mut() {
                    sh.paragraphs.push(p);
                }
            }
            _ => {
                if let Some(sh) = self.legacy.as_mut() {
                    sh.paragraphs.push(p);
                }
            }
        }
    }

    pub(crate) fn push_container_child(&mut self, child: RichShapeObject) {
        if let ShapeBuilderKind::Container(c) = &mut self.kind {
            c.children.push(child);
        }
    }

    pub(crate) fn set_caption(&mut self, caption: Caption) {
        self.common.caption = Some(caption);
    }

    pub(crate) fn finish(self) -> (Option<LegacyShapeOutput>, RichShapeObject) {
        let (legacy_out, geometry) = match self.kind {
            ShapeBuilderKind::Line(ls) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::Line(ls),
            ),
            ShapeBuilderKind::Rect {
                rect,
                tb,
                has_draw_text,
            } => {
                let leg = if has_draw_text || !tb.paragraphs.is_empty() {
                    Some(LegacyShapeOutput::TextBox(tb))
                } else {
                    self.legacy.map(LegacyShapeOutput::Shape)
                };
                (leg, DrawingGeometry::Rect(rect))
            }
            ShapeBuilderKind::Ellipse(ell) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::Ellipse(ell),
            ),
            ShapeBuilderKind::Arc(arc) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::Arc(arc),
            ),
            ShapeBuilderKind::Polygon(pol) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::Polygon(pol),
            ),
            ShapeBuilderKind::Curve(cur) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::Curve(cur),
            ),
            ShapeBuilderKind::ConnectLine(cl) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::ConnectLine(cl),
            ),
            ShapeBuilderKind::Container(c) => (None, DrawingGeometry::Container(c)),
            ShapeBuilderKind::TextArt(ta) => (
                self.legacy.map(LegacyShapeOutput::Shape),
                DrawingGeometry::TextArt(ta),
            ),
            ShapeBuilderKind::Ole(ole) => (None, DrawingGeometry::Ole(ole)),
            ShapeBuilderKind::Video(vid) => (None, DrawingGeometry::Video(vid)),
        };

        let rich = RichShapeObject {
            common: self.common,
            component: self.comp,
            geometry,
        };
        (legacy_out, rich)
    }
}

#[derive(Debug)]
pub(crate) enum LegacyShapeOutput {
    Shape(ShapeObject),
    TextBox(TextBoxObject),
}

// ── All 7 Classic Form Controls Builder (`btn`, `checkBtn`, `radioBtn`, `comboBox`, `listBox`, `edit`, `scrollBar`) ─

#[derive(Debug)]
pub(crate) struct FormBuilder {
    pub(crate) common: CommonObjAttr,
    pub(crate) form: FormObject,
    pub(crate) in_text: bool,
}

impl FormBuilder {
    pub(crate) fn from_start(kind: FormControlKind, e: &BytesStart<'_>) -> Self {
        let common = parse_common_obj_start(e);
        let mut form = FormObject {
            kind,
            name: attr_str(e, "name").unwrap_or_default(),
            caption: attr_str(e, "caption").unwrap_or_default(),
            value: attr_str(e, "value").unwrap_or_default(),
            enabled: attr_bool(e, "enabled").unwrap_or(true),
            draw_frame: attr_bool(e, "drawFrame").unwrap_or(true),
            follow_context: attr_bool(e, "followContext").unwrap_or(true),
            multiline: attr_bool(e, "multiLine")
                .or_else(|| attr_bool(e, "multiline"))
                .unwrap_or(false),
            password: attr_bool(e, "passwordChar")
                .or_else(|| attr_bool(e, "password"))
                .unwrap_or(false),
            read_only: attr_bool(e, "readOnly").unwrap_or(false),
            ..FormObject::default()
        };

        if let Some(fc) = parse_color_opt(attr_str(e, "foreColor").as_deref()) {
            form.fore_color = fc;
        }
        if let Some(bc) = parse_color_opt(attr_str(e, "backColor").as_deref()) {
            form.back_color = bc;
        }
        if let Some(bs) = attr_str(e, "backStyle") {
            form.back_style = if bs.eq_ignore_ascii_case("TRANSPARENT") {
                FormBackStyle::Transparent
            } else {
                FormBackStyle::Opaque
            };
        }
        if let Some(bt) = attr_str(e, "borderType") {
            form.border_type = match bt.to_ascii_uppercase().as_str() {
                "NONE" => FormBorderType::None,
                "SINGLE" => FormBorderType::Single,
                "RAISED" => FormBorderType::Raised,
                _ => FormBorderType::Sunken,
            };
        }
        if let Some(st) = attr_str(e, "checked").or_else(|| attr_str(e, "value")) {
            let up = st.trim().to_ascii_uppercase();
            form.check_state = match up.as_str() {
                "CHECKED" | "TRUE" | "1" => crate::model::CheckState::Checked,
                "INDETERMINATE" | "2" => crate::model::CheckState::Indeterminate,
                _ => crate::model::CheckState::Unchecked,
            };
        }
        if matches!(kind, FormControlKind::ScrollBar) {
            if let Some(t) = attr_str(e, "type") {
                form.scroll_orientation = if t.eq_ignore_ascii_case("HORIZONTAL") {
                    ScrollBarOrientation::Horizontal
                } else {
                    ScrollBarOrientation::Vertical
                };
            }
            if let Some(min) = attr_i32(e, "min") {
                form.scroll_min = min;
            }
            if let Some(max) = attr_i32(e, "max") {
                form.scroll_max = max;
            }
            if let Some(val) = attr_i32(e, "value") {
                form.scroll_value = val;
            }
            if let Some(ps) = attr_i32(e, "page") {
                form.scroll_page_step = ps;
            }
        }

        // Preserve any extra form attributes
        for attr in e.attributes().flatten() {
            let k = crate::parser::hwpx::header::local_name(attr.key.as_ref());
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                form.properties.insert(k, v.into_owned());
            }
        }

        Self {
            common,
            form,
            in_text: false,
        }
    }

    pub(crate) fn handle_child(&mut self, name: &str, e: &BytesStart<'_>) {
        if apply_common_obj_child(name, e, &mut self.common) {
            return;
        }
        match name {
            "formCharPr" => {
                if let Some(c) = parse_color_opt(attr_str(e, "charColor").as_deref()) {
                    self.form.fore_color = c;
                }
                if let Some(id) = attr_u16(e, "charPrIDRef") {
                    self.form.char_shape_id = Some(id);
                }
            }
            "listItem" => {
                let item = attr_str(e, "displayText")
                    .or_else(|| attr_str(e, "value"))
                    .unwrap_or_default();
                let idx = self.form.items.len();
                self.form.items.push(item);
                if attr_bool(e, "selected").unwrap_or(false) {
                    self.form.selected_indices.push(idx);
                }
            }
            "text" => {
                self.in_text = true;
            }
            _ => {}
        }
    }

    pub(crate) fn push_text(&mut self, txt: &str) {
        if self.in_text {
            self.form.text.push_str(txt);
        }
    }

    pub(crate) fn set_caption(&mut self, caption: Caption) {
        self.common.caption = Some(caption);
    }

    pub(crate) fn finish(self) -> RichShapeObject {
        let comp = ShapeComponentAttr {
            ctrl_id: *b"form",
            fill: FillBrush::None,
            ..ShapeComponentAttr::default()
        };
        RichShapeObject {
            common: self.common,
            component: comp,
            geometry: DrawingGeometry::Form(self.form),
        }
    }
}

// ── Small Parsers ───────────────────────────────────────────────────────────

fn parse_pt_i32(e: &BytesStart<'_>) -> (i32, i32) {
    (attr_i32(e, "x").unwrap_or(0), attr_i32(e, "y").unwrap_or(0))
}

fn parse_arc_type(raw: Option<&str>) -> ArcType {
    match raw.unwrap_or("NORMAL").to_ascii_uppercase().as_str() {
        "PIE" => ArcType::Pie,
        "CHORD" => ArcType::Chord,
        _ => ArcType::Normal,
    }
}

fn parse_connect_line_type(raw: Option<&str>) -> ConnectLineType {
    match raw
        .unwrap_or("STRAIGHT_NOARROW")
        .to_ascii_uppercase()
        .as_str()
    {
        "STRAIGHT_ONEWAY" => ConnectLineType::StraightOneWay,
        "STRAIGHT_BOTH" => ConnectLineType::StraightBoth,
        "STROKE_NOARROW" => ConnectLineType::StrokeNoArrow,
        "STROKE_ONEWAY" => ConnectLineType::StrokeOneWay,
        "STROKE_BOTH" => ConnectLineType::StrokeBoth,
        "ARC_NOARROW" => ConnectLineType::ArcNoArrow,
        "ARC_ONEWAY" => ConnectLineType::ArcOneWay,
        "ARC_BOTH" => ConnectLineType::ArcBoth,
        _ => ConnectLineType::StraightNoArrow,
    }
}

fn parse_textart_shape(s: &str) -> TextArtShapeType {
    match s.trim().to_ascii_uppercase().as_str() {
        "PARALLELOGRAM" => TextArtShapeType::Parallelogram,
        "INVERTED_PARALLELOGRAM" => TextArtShapeType::InvertedParallelogram,
        "TOP_TRAPEZOID" => TextArtShapeType::TopTrapezoid,
        "BOTTOM_TRAPEZOID" => TextArtShapeType::BottomTrapezoid,
        "ARCH_UP" => TextArtShapeType::ArchUp,
        "ARCH_DOWN" => TextArtShapeType::ArchDown,
        "CIRCLE" => TextArtShapeType::Circle,
        "WAVE1" => TextArtShapeType::Wave1,
        "WAVE2" => TextArtShapeType::Wave2,
        "CHEVRON_UP" => TextArtShapeType::ChevronUp,
        "CHEVRON_DOWN" => TextArtShapeType::ChevronDown,
        "FADE_RIGHT" => TextArtShapeType::FadeRight,
        "FADE_LEFT" => TextArtShapeType::FadeLeft,
        "FADE_UP" => TextArtShapeType::FadeUp,
        "FADE_DOWN" => TextArtShapeType::FadeDown,
        "TRIANGLE_UP" => TextArtShapeType::TriangleUp,
        "TRIANGLE_DOWN" => TextArtShapeType::TriangleDown,
        _ => TextArtShapeType::Parallelogram,
    }
}

fn parse_drawing_aspect(raw: Option<&str>) -> DrawingAspect {
    match raw.unwrap_or("CONTENT").to_ascii_uppercase().as_str() {
        "THUMBNAIL" => DrawingAspect::Thumbnail,
        "ICON" => DrawingAspect::Icon,
        "DOC_PRINT" => DrawingAspect::DocPrint,
        _ => DrawingAspect::Content,
    }
}

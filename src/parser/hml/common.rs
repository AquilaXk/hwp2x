//! Shared XML attribute parsing, enum mapping, bounded limits, and unknown-element capture for HML 2.x.

use crate::error::{Hwp2xError, Result};
use crate::model::{
    ApplyPageTarget, ArcType, ArrowSize, ArrowStyle, AutoNumKind, BorderLineStyle, CaptionSide,
    CenterLineKind, CharOverlapBorder, ColumnDirection, ColumnType, CompatibleTargetProgram,
    ConnectLineType, CurveSegmentType, DiagonalShape, DrawingAspect, DropCapStyle,
    EndnotePlacement, EquationLineMode, FillBrush, FootnotePlacement, GradientFill, GradientKind,
    HatchStyle, HorzObjAlign, HorzRelTo, ImageEffect, ImageFill, ImageFillMode, LineCapStyle,
    LineNumberRestart, MasterPageTarget, NoteNumberingRule, NumberFormat, NumberingAlign,
    ObjNumberingType, OutlineAlign, OutlineType, PageBinding, PageBorderBasis, PageFillArea,
    PageNumPosition, ParaVerticalAlign, RichBorderEdge, RichFieldKind, RubyAlign, RubyPosition,
    SeparatorLength, ShadowType, ShapeShadowType, SizeRelTo, SolidFill, StyleKind, SymMark,
    TabAlign, TextArtAlign, TextArtShapeType, TextFlowSide, TextOffsetType, TextWrapMode,
    UnderlineKind, UnknownXmlElement, VertObjAlign, VertRelTo, VerticalAlign, VerticalTextMode,
};
use crate::units::{ColorRef, HwpUnit};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

/// Default maximum input XML size (128 MiB).
pub const DEFAULT_MAX_XML_BYTES: usize = 128 * 1024 * 1024;
/// Default maximum XML element nesting depth.
pub const DEFAULT_MAX_XML_DEPTH: usize = 256;
/// Default maximum decoded/decompressed `BINDATA` payload size (64 MiB).
pub const DEFAULT_MAX_BINDATA_BYTES: usize = 64 * 1024 * 1024;

/// Extract local name (without any namespace prefix) as an uppercase `String`.
pub fn tag_upper(raw: &[u8]) -> String {
    let s = std::str::from_utf8(raw).unwrap_or("");
    let local = s.rsplit(':').next().unwrap_or(s);
    local.to_ascii_uppercase()
}

/// Extract local name preserving original casing.
pub fn tag_local(raw: &[u8]) -> String {
    let s = std::str::from_utf8(raw).unwrap_or("");
    s.rsplit(':').next().unwrap_or(s).to_string()
}

/// Case-insensitive attribute lookup on a `quick_xml` start/empty tag.
pub fn attr_str(e: &BytesStart<'_>, target: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key_bytes = attr.key.as_ref();
        let key_str = std::str::from_utf8(key_bytes).unwrap_or("");
        let local = key_str.rsplit(':').next().unwrap_or(key_str);
        if local.eq_ignore_ascii_case(target) {
            return attr
                .unescape_value()
                .ok()
                .map(|c| c.into_owned())
                .or_else(|| String::from_utf8(attr.value.into_owned()).ok());
        }
    }
    None
}

/// Try multiple candidate attribute names in order.
pub fn attr_str_any(e: &BytesStart<'_>, targets: &[&str]) -> Option<String> {
    for &t in targets {
        if let Some(v) = attr_str(e, t) {
            return Some(v);
        }
    }
    None
}

pub fn attr_i32(e: &BytesStart<'_>, target: &str) -> Option<i32> {
    attr_str(e, target)?.trim().parse::<i32>().ok()
}

pub fn attr_i32_any(e: &BytesStart<'_>, targets: &[&str]) -> Option<i32> {
    attr_str_any(e, targets)?.trim().parse::<i32>().ok()
}

pub fn attr_u32(e: &BytesStart<'_>, target: &str) -> Option<u32> {
    attr_str(e, target)?.trim().parse::<u32>().ok()
}

pub fn attr_u32_any(e: &BytesStart<'_>, targets: &[&str]) -> Option<u32> {
    attr_str_any(e, targets)?.trim().parse::<u32>().ok()
}

pub fn attr_u16(e: &BytesStart<'_>, target: &str) -> Option<u16> {
    attr_str(e, target)?.trim().parse::<u16>().ok()
}

pub fn attr_u16_any(e: &BytesStart<'_>, targets: &[&str]) -> Option<u16> {
    attr_str_any(e, targets)?.trim().parse::<u16>().ok()
}

pub fn attr_u8(e: &BytesStart<'_>, target: &str) -> Option<u8> {
    attr_str(e, target)?.trim().parse::<u8>().ok()
}

pub fn attr_i8(e: &BytesStart<'_>, target: &str) -> Option<i8> {
    attr_str(e, target)?.trim().parse::<i8>().ok()
}

pub fn attr_i16(e: &BytesStart<'_>, target: &str) -> Option<i16> {
    attr_str(e, target)?.trim().parse::<i16>().ok()
}

pub fn attr_f32(e: &BytesStart<'_>, target: &str) -> Option<f32> {
    attr_str(e, target)?.trim().parse::<f32>().ok()
}

pub fn attr_f64(e: &BytesStart<'_>, target: &str) -> Option<f64> {
    attr_str(e, target)?.trim().parse::<f64>().ok()
}

pub fn attr_bool(e: &BytesStart<'_>, target: &str) -> Option<bool> {
    attr_str(e, target).map(|v| parse_hml_bool(Some(&v)))
}

pub fn parse_hml_bool(raw: Option<&str>) -> bool {
    raw.map(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true")
    })
    .unwrap_or(false)
}

/// Parse an HML color string (`#RRGGBB`, decimal `0x00BBGGRR`, or `4294967295` / `none` -> `None`).
pub fn parse_hml_color(raw: Option<&str>) -> Option<ColorRef> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return None;
    }
    if s.starts_with('#') {
        return ColorRef::from_hex(s);
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let val = u32::from_str_radix(hex, 16).ok()?;
        return if val == ColorRef::TRANSPARENT_SENTINEL {
            None
        } else {
            Some(ColorRef::from_hwp_bgr(val))
        };
    }
    let val = s.parse::<u32>().ok()?;
    if val == ColorRef::TRANSPARENT_SENTINEL {
        None
    } else {
        Some(ColorRef::from_hwp_bgr(val))
    }
}

/// Parse an HML width/length value (`"0.12mm"`, `"5cm"`, `"10pt"`, or raw HWPUNIT integer).
pub fn parse_hml_width(raw: &str) -> Option<HwpUnit> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if let Some(mm) = lower.strip_suffix("mm") {
        return mm.trim().parse::<f64>().ok().map(HwpUnit::from_mm);
    }
    if let Some(cm) = lower.strip_suffix("cm") {
        return cm
            .trim()
            .parse::<f64>()
            .ok()
            .map(|v| HwpUnit::from_mm(v * 10.0));
    }
    if let Some(pt) = lower.strip_suffix("pt") {
        return pt.trim().parse::<f64>().ok().map(HwpUnit::from_pt);
    }
    if let Some(inch) = lower.strip_suffix("in") {
        return inch.trim().parse::<f64>().ok().map(HwpUnit::from_inches);
    }
    if let Ok(raw_int) = s.parse::<i32>() {
        return Some(HwpUnit::new(raw_int));
    }
    s.parse::<f64>().ok().map(HwpUnit::from_mm)
}

/// Parse an HML border line width (defaults to mm if decimal without unit, or HWPUNIT if large int).
pub fn parse_hml_border_width(raw: Option<&str>) -> HwpUnit {
    let Some(s) = raw else {
        return HwpUnit::from_mm(0.12);
    };
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return HwpUnit::from_mm(0.12);
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(mm) = lower.strip_suffix("mm")
        && let Ok(v) = mm.trim().parse::<f64>()
    {
        return HwpUnit::from_mm(v);
    }
    if let Some(cm) = lower.strip_suffix("cm")
        && let Ok(v) = cm.trim().parse::<f64>()
    {
        return HwpUnit::from_mm(v * 10.0);
    }
    if let Some(pt) = lower.strip_suffix("pt")
        && let Ok(v) = pt.trim().parse::<f64>()
    {
        return HwpUnit::from_pt(v);
    }
    // Check if it's an integer HWPUNIT (e.g. LINESHAPE Width="33") vs fractional mm ("0.12")
    if !trimmed.contains('.')
        && let Ok(v) = trimmed.parse::<i32>()
    {
        return HwpUnit::new(v);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .map(HwpUnit::from_mm)
        .unwrap_or_else(|| HwpUnit::from_mm(0.12))
}

/// Parse all 18 `BorderLineStyle` variants from HML string or numeric code.
pub fn parse_hml_border_style(raw: Option<&str>) -> BorderLineStyle {
    let Some(s) = raw else {
        return BorderLineStyle::Solid;
    };
    let t = s.trim();
    if t.is_empty() {
        return BorderLineStyle::Solid;
    }
    if let Ok(n) = t.parse::<u8>() {
        return BorderLineStyle::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "NONE" | "NO_LINE" | "NOLINE" => BorderLineStyle::None,
        "SOLID" => BorderLineStyle::Solid,
        "DASH" => BorderLineStyle::Dash,
        "DOT" => BorderLineStyle::Dot,
        "DASH_DOT" | "DASHDOT" => BorderLineStyle::DashDot,
        "DASH_DOT_DOT" | "DASHDOTDOT" => BorderLineStyle::DashDotDot,
        "LONG_DASH" | "LONGDASH" => BorderLineStyle::LongDash,
        "CIRCLE" | "CIRCLE_DOT" | "CIRCLEDOT" => BorderLineStyle::CircleDot,
        "DOUBLE_SLIM" | "DOUBLESLIM" => BorderLineStyle::DoubleSlim,
        "SLIM_THICK" | "SLIMTHICK" | "THIN_THICK" | "THINTHICK" => BorderLineStyle::SlimThick,
        "THICK_SLIM" | "THICKSLIM" | "THICK_THIN" | "THICKTHIN" => BorderLineStyle::ThickSlim,
        "SLIM_THICK_SLIM" | "SLIMTHICKSLIM" | "THIN_THICK_THIN" | "THINTHICKTHIN" => {
            BorderLineStyle::SlimThickSlim
        }
        "WAVE" => BorderLineStyle::Wave,
        "DOUBLE_WAVE" | "DOUBLEWAVE" => BorderLineStyle::DoubleWave,
        "THICK_3D" | "THICK3D" => BorderLineStyle::Thick3D,
        "THICK_3D_REVERSE_LIGHTING"
        | "THICK_3D_REVERSE"
        | "THICK3DREVERSE"
        | "THICK3DREVERSELIGHTING" => BorderLineStyle::Thick3DReverse,
        "SLIM_3D" | "SLIM3D" => BorderLineStyle::Slim3D,
        "SLIM_3D_REVERSE_LIGHTING"
        | "SLIM_3D_REVERSE"
        | "SLIM3DREVERSE"
        | "SLIM3DREVERSELIGHTING" => BorderLineStyle::Slim3DReverse,
        _ => BorderLineStyle::Solid,
    }
}

pub fn parse_hml_rich_border_edge(e: &BytesStart<'_>) -> RichBorderEdge {
    let style = parse_hml_border_style(attr_str_any(e, &["Type", "Style"]).as_deref());
    let width = parse_hml_border_width(attr_str(e, "Width").as_deref());
    let color = parse_hml_color(attr_str(e, "Color").as_deref()).unwrap_or(ColorRef::BLACK);
    RichBorderEdge {
        style,
        width,
        color,
    }
}

pub fn parse_hml_diagonal_shape(raw: Option<&str>) -> DiagonalShape {
    let Some(s) = raw else {
        return DiagonalShape::None;
    };
    let t = s.trim();
    if let Ok(bits) = t.parse::<u8>() {
        return DiagonalShape::from_hwp5_bits(bits);
    }
    DiagonalShape::from_hwpx_str(t)
}

pub fn parse_hml_center_line(raw: Option<&str>) -> CenterLineKind {
    let Some(s) = raw else {
        return CenterLineKind::None;
    };
    let t = s.trim();
    if let Ok(bits) = t.parse::<u8>() {
        return match bits {
            1 => CenterLineKind::Vertical,
            2 => CenterLineKind::Horizontal,
            3 => CenterLineKind::Cross,
            _ => CenterLineKind::None,
        };
    }
    CenterLineKind::from_hwpx_str(t)
}

pub fn parse_hml_hatch_style(raw: Option<&str>) -> Option<HatchStyle> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("none") {
        return None;
    }
    if let Ok(n) = s.parse::<i32>() {
        return HatchStyle::from_hwp5_i32(n);
    }
    HatchStyle::from_hwpx_str(s)
}

pub fn parse_hml_gradient_kind(raw: Option<&str>) -> GradientKind {
    let Some(s) = raw else {
        return GradientKind::Linear;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return GradientKind::from_hwp5(n);
    }
    GradientKind::from_hwpx_str(t)
}

pub fn parse_hml_image_fill_mode(raw: Option<&str>) -> ImageFillMode {
    let Some(s) = raw else {
        return ImageFillMode::Total;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ImageFillMode::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "TILE" | "TILEALL" | "TILE_ALL" => ImageFillMode::TileAll,
        "TILEHORZTOP" | "TILE_HORZ_TOP" => ImageFillMode::TileHorzTop,
        "TILEHORZBOTTOM" | "TILE_HORZ_BOTTOM" => ImageFillMode::TileHorzBottom,
        "TILEVERTLEFT" | "TILE_VERT_LEFT" => ImageFillMode::TileVertLeft,
        "TILEVERTRIGHT" | "TILE_VERT_RIGHT" => ImageFillMode::TileVertRight,
        "TOTAL" => ImageFillMode::Total,
        "CENTER" => ImageFillMode::Center,
        "CENTERTOP" | "CENTER_TOP" => ImageFillMode::CenterTop,
        "CENTERBOTTOM" | "CENTER_BOTTOM" => ImageFillMode::CenterBottom,
        "LEFTCENTER" | "LEFT_CENTER" => ImageFillMode::LeftCenter,
        "LEFTTOP" | "LEFT_TOP" => ImageFillMode::LeftTop,
        "LEFTBOTTOM" | "LEFT_BOTTOM" => ImageFillMode::LeftBottom,
        "RIGHTCENTER" | "RIGHT_CENTER" => ImageFillMode::RightCenter,
        "RIGHTTOP" | "RIGHT_TOP" => ImageFillMode::RightTop,
        "RIGHTBOTTOM" | "RIGHT_BOTTOM" => ImageFillMode::RightBottom,
        "ZOOM" => ImageFillMode::Zoom,
        "NONE" => ImageFillMode::None,
        "CENTERZOOM" | "CENTER_ZOOM" => ImageFillMode::CenterZoom,
        _ => ImageFillMode::Total,
    }
}

pub fn parse_hml_image_effect(raw: Option<&str>) -> ImageEffect {
    let Some(s) = raw else {
        return ImageEffect::RealPic;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ImageEffect::from_hwp5(n);
    }
    ImageEffect::from_hwpx_str(t)
}

pub fn parse_hml_sym_mark(raw: Option<&str>) -> SymMark {
    let Some(s) = raw else {
        return SymMark::None;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return SymMark::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "DOTABOVE" | "DOT_ABOVE" => SymMark::DotAbove,
        "RINGABOVE" | "RING_ABOVE" => SymMark::RingAbove,
        "CARON" => SymMark::Caron,
        "TILDE" => SymMark::Tilde,
        "DOTABOVE2" | "DOT_ABOVE_2" | "TWODOTS" | "TWO_DOTS" => SymMark::DotAbove2,
        "COLON" => SymMark::Colon,
        "DOTMIDDLE" | "DOT_MIDDLE" => SymMark::DotMiddle,
        "COMMA" => SymMark::Comma,
        "SESAME" | "SESAMEFILLED" | "SESAME_FILLED" => SymMark::SesameFilled,
        "SESAMEOPEN" | "SESAME_OPEN" => SymMark::SesameOpen,
        _ => SymMark::from_hwpx_str(t),
    }
}

pub fn parse_hml_outline_type(raw: Option<&str>) -> OutlineType {
    let Some(s) = raw else {
        return OutlineType::Solid;
    };
    let t = s.trim();
    if t.is_empty() {
        return OutlineType::Solid;
    }
    if let Ok(n) = t.parse::<u8>() {
        return OutlineType::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "NONE" => OutlineType::None,
        "SOLID" => OutlineType::Solid,
        "DOT" => OutlineType::Dot,
        "THICK" => OutlineType::Thick,
        "DASH" => OutlineType::Dash,
        "DASH_DOT" | "DASHDOT" => OutlineType::DashDot,
        "DASH_DOT_DOT" | "DASHDOTDOT" => OutlineType::DashDotDot,
        _ => OutlineType::Solid,
    }
}

pub fn parse_hml_shadow_type(raw: Option<&str>) -> ShadowType {
    let Some(s) = raw else {
        return ShadowType::Discontinuous;
    };
    let t = s.trim();
    if t.is_empty() {
        return ShadowType::Discontinuous;
    }
    if let Ok(n) = t.parse::<u8>() {
        return ShadowType::from_hwp5(n);
    }
    ShadowType::from_hwpx_str(t)
}

pub fn parse_hml_underline_kind(raw: Option<&str>) -> UnderlineKind {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "BOTTOM" | "1" => UnderlineKind::Bottom,
        "CENTER" | "2" => UnderlineKind::Center,
        "TOP" | "3" => UnderlineKind::Top,
        _ => UnderlineKind::None,
    }
}

pub fn parse_hml_tab_align(raw: Option<&str>) -> TabAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "RIGHT" | "1" => TabAlign::Right,
        "CENTER" | "2" => TabAlign::Center,
        "DECIMAL" | "3" => TabAlign::Decimal,
        _ => TabAlign::Left,
    }
}

pub fn parse_hml_num_format(raw: Option<&str>) -> NumberFormat {
    let Some(s) = raw else {
        return NumberFormat::Digit;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return NumberFormat::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "DIGIT" => NumberFormat::Digit,
        "CIRCLED_DIGIT" | "CIRCLEDDIGIT" | "CIRCLE_DIGIT" | "CIRCLEDIGIT" => {
            NumberFormat::CircledDigit
        }
        "ROMAN_CAPITAL" | "ROMANCAPITAL" | "UPPER_ROMAN" | "UPPERROMAN" => NumberFormat::UpperRoman,
        "ROMAN_SMALL" | "ROMANSMALL" | "LOWER_ROMAN" | "LOWERROMAN" => NumberFormat::LowerRoman,
        "LATIN_CAPITAL" | "LATINCAPITAL" | "UPPER_ALPHA" | "UPPERALPHA" => NumberFormat::UpperAlpha,
        "LATIN_SMALL" | "LATINSMALL" | "LOWER_ALPHA" | "LOWERALPHA" => NumberFormat::LowerAlpha,
        "CIRCLED_LATIN_CAPITAL" | "CIRCLEDLATINCAPITAL" | "CIRCLE_LATIN_CAPITAL" => {
            NumberFormat::CircledUpperAlpha
        }
        "CIRCLED_LATIN_SMALL" | "CIRCLEDLATINSMALL" | "CIRCLE_LATIN_SMALL" => {
            NumberFormat::CircledLowerAlpha
        }
        "HANGUL_SYLLABLE" | "HANGULSYLLABLE" => NumberFormat::HangulSyllable,
        "CIRCLED_HANGUL_SYLLABLE" | "CIRCLEDHANGULSYLLABLE" | "CIRCLE_HANGUL_SYLLABLE" => {
            NumberFormat::CircledHangulSyllable
        }
        "HANGUL_JAMO" | "HANGULJAMO" => NumberFormat::HangulJamo,
        "CIRCLED_HANGUL_JAMO" | "CIRCLEDHANGULJAMO" | "CIRCLE_HANGUL_JAMO" => {
            NumberFormat::CircledHangulJamo
        }
        "HANGUL_PHONETIC" | "HANGULPHONETIC" | "HANGUL_DIGIT" | "HANGULDIGIT" => {
            NumberFormat::HangulDigit
        }
        "IDEOGRAPH" | "HANJA_DIGIT" | "HANJADIGIT" => NumberFormat::HanjaDigit,
        "CIRCLED_IDEOGRAPH" | "CIRCLEDIDEOGRAPH" | "CIRCLED_HANJA_DIGIT" => {
            NumberFormat::CircledHanjaDigit
        }
        "DECAGON_CIRCLE" | "DECAGONCIRCLE" | "HANJA_GAP_EUL" => NumberFormat::HanjaGapEul,
        "DECAGON_CIRCLE_HANJA" | "DECAGONCIRCLEHANJA" | "HANJA_GAP_EUL_HANJA" => {
            NumberFormat::HanjaGapEulHanja
        }
        "SYMBOL" | "FOUR_SYMBOL" | "FOURSYMBOL" => NumberFormat::FourSymbol,
        "USER_CHAR" | "USERCHAR" => NumberFormat::UserChar,
        _ => NumberFormat::from_hwpx_str(t),
    }
}

pub fn parse_hml_numbering_align(raw: Option<&str>) -> NumberingAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CENTER" | "1" => NumberingAlign::Center,
        "RIGHT" | "2" => NumberingAlign::Right,
        _ => NumberingAlign::Left,
    }
}

pub fn parse_hml_text_offset_type(raw: Option<&str>) -> TextOffsetType {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "HWPUNIT" | "1" => TextOffsetType::HwpUnit,
        _ => TextOffsetType::Percent,
    }
}

pub fn parse_hml_style_kind(raw: Option<&str>) -> StyleKind {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CHAR" | "1" => StyleKind::Char,
        _ => StyleKind::Para,
    }
}

pub fn parse_hml_para_vert_align(raw: Option<&str>) -> ParaVerticalAlign {
    let Some(s) = raw else {
        return ParaVerticalAlign::Baseline;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ParaVerticalAlign::from_hwp5(n);
    }
    ParaVerticalAlign::from_hwpx_str(t)
}

pub fn parse_hml_compat_target(raw: Option<&str>) -> CompatibleTargetProgram {
    let Some(s) = raw else {
        return CompatibleTargetProgram::HwpCurrent;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u32>() {
        return CompatibleTargetProgram::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "NONE" | "HWP" | "HWP201X" | "HWP_CURRENT" => CompatibleTargetProgram::HwpCurrent,
        "HWP2010" | "HWP2010_COMPATIBLE" => CompatibleTargetProgram::Hwp2010,
        "MSWORD" | "MS_WORD" => CompatibleTargetProgram::MsWord,
        "HWP2007" => CompatibleTargetProgram::Hwp2007,
        _ => CompatibleTargetProgram::from_hwpx_str(t),
    }
}

pub fn parse_hml_apply_target(raw: Option<&str>) -> ApplyPageTarget {
    match raw.unwrap_or("BOTH").trim().to_ascii_uppercase().as_str() {
        "EVEN" | "1" => ApplyPageTarget::Even,
        "ODD" | "2" => ApplyPageTarget::Odd,
        _ => ApplyPageTarget::Both,
    }
}

pub fn parse_hml_master_page_target(raw: Option<&str>, page_num: Option<u32>) -> MasterPageTarget {
    match raw.unwrap_or("BOTH").trim().to_ascii_uppercase().as_str() {
        "EVEN" | "1" => MasterPageTarget::Even,
        "ODD" | "2" => MasterPageTarget::Odd,
        "LAST_PAGE" | "LASTPAGE" | "3" => MasterPageTarget::LastPage,
        "OPTIONAL_PAGE" | "OPTIONALPAGE" | "4" => {
            MasterPageTarget::OptionalPage(page_num.unwrap_or(1))
        }
        _ => MasterPageTarget::Both,
    }
}

pub fn parse_hml_page_binding(raw: Option<&str>) -> PageBinding {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "LEFTRIGHT" | "LEFT_RIGHT" | "DUPLEX" | "DUPLEX_SIDED" | "1" => PageBinding::DuplexSided,
        "TOPBOTTOM" | "TOP_BOTTOM" | "TOP_FLIP" | "TOPFLIP" | "2" => PageBinding::TopFlip,
        _ => PageBinding::SingleSided,
    }
}

pub fn parse_hml_column_type(raw: Option<&str>) -> ColumnType {
    let Some(s) = raw else {
        return ColumnType::Newspaper;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ColumnType::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "BALANCEDNEWSPAPER" | "BALANCED_NEWSPAPER" | "DISTRIBUTE" => ColumnType::BalancedNewspaper,
        "PARALLEL" => ColumnType::Parallel,
        _ => ColumnType::Newspaper,
    }
}

pub fn parse_hml_column_direction(raw: Option<&str>) -> ColumnDirection {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "RIGHT" | "RIGHT_TO_LEFT" | "1" => ColumnDirection::RightToLeft,
        "MIRROR" | "2" => ColumnDirection::Mirror,
        _ => ColumnDirection::LeftToRight,
    }
}

pub fn parse_hml_note_numbering(raw: Option<&str>) -> NoteNumberingRule {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "ONSECTION" | "ON_SECTION" | "RESTART_SECTION" | "1" => NoteNumberingRule::RestartSection,
        "ONPAGE" | "ON_PAGE" | "RESTART_PAGE" | "2" => NoteNumberingRule::RestartPage,
        _ => NoteNumberingRule::Continue,
    }
}

pub fn parse_hml_footnote_placement(raw: Option<&str>) -> FootnotePlacement {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "MERGEDCOLUMN" | "MERGED_COLUMN" | "1" => FootnotePlacement::MergedColumn,
        "RIGHTMOSTCOLUMN" | "RIGHT_MOST_COLUMN" | "2" => FootnotePlacement::RightMostColumn,
        _ => FootnotePlacement::EachColumn,
    }
}

pub fn parse_hml_endnote_placement(raw: Option<&str>) -> EndnotePlacement {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "ENDOFSECTION" | "END_OF_SECTION" | "1" => EndnotePlacement::EndOfSection,
        _ => EndnotePlacement::EndOfDocument,
    }
}

pub fn parse_hml_separator_length(raw: Option<&str>) -> SeparatorLength {
    let Some(s) = raw else {
        return SeparatorLength::FiveCm;
    };
    let t = s.trim();
    if t.is_empty() {
        return SeparatorLength::FiveCm;
    }
    match t.to_ascii_lowercase().as_str() {
        "-1" | "1/3" | "column1/3" | "onethird" => SeparatorLength::OneThirdColumn,
        "-2" | "5cm" => SeparatorLength::FiveCm,
        "-3" | "100%" | "full" | "fullcolumn" | "column" => SeparatorLength::FullColumn,
        "-4" | "2cm" => SeparatorLength::TwoCm,
        other => {
            if let Ok(n) = other.parse::<i32>() {
                SeparatorLength::from_hwp5_i32(n)
            } else if let Some(u) = parse_hml_width(other) {
                SeparatorLength::Custom(u)
            } else {
                SeparatorLength::FiveCm
            }
        }
    }
}

pub fn parse_hml_page_fill_area(raw: Option<&str>) -> PageFillArea {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PAGE" | "1" => PageFillArea::Page,
        "BORDER" | "CONTENT" | "2" => PageFillArea::Content,
        _ => PageFillArea::Paper,
    }
}

pub fn parse_hml_page_border_basis(text_border: bool) -> PageBorderBasis {
    if text_border {
        PageBorderBasis::BodyBased
    } else {
        PageBorderBasis::PaperBased
    }
}

pub fn parse_hml_line_number_restart(raw: Option<&str>) -> LineNumberRestart {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PAGE" | "RESTART_PAGE" | "1" => LineNumberRestart::RestartPage,
        "SECTION" | "RESTART_SECTION" | "2" => LineNumberRestart::RestartSection,
        "CONTINUOUS" | "3" => LineNumberRestart::Continuous,
        _ => LineNumberRestart::None,
    }
}

pub fn parse_hml_vertical_text_mode(raw: Option<&str>) -> VerticalTextMode {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "1" | "VERTICAL" | "VERTICAL_ROTATE_LATIN" => VerticalTextMode::VerticalRotateLatin,
        "2" | "VERTICAL_UPRIGHT_LATIN" | "VERTICALALL" => VerticalTextMode::VerticalUprightLatin,
        _ => VerticalTextMode::Horizontal,
    }
}

pub fn parse_hml_vert_align(raw: Option<&str>) -> VerticalAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "TOP" | "0" => VerticalAlign::Top,
        "BOTTOM" | "2" => VerticalAlign::Bottom,
        _ => VerticalAlign::Center,
    }
}

pub fn parse_hml_text_wrap(raw: Option<&str>) -> TextWrapMode {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "SQUARE" => TextWrapMode::Square,
        "TIGHT" => TextWrapMode::Tight,
        "THROUGH" => TextWrapMode::Through,
        "BEHINDTEXT" | "BEHIND_TEXT" => TextWrapMode::BehindText,
        "INFRONTOFTEXT" | "IN_FRONT_OF_TEXT" => TextWrapMode::InFrontOfText,
        _ => TextWrapMode::TopAndBottom,
    }
}

pub fn parse_hml_text_flow(raw: Option<&str>) -> TextFlowSide {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "LEFTONLY" | "LEFT_ONLY" => TextFlowSide::LeftOnly,
        "RIGHTONLY" | "RIGHT_ONLY" => TextFlowSide::RightOnly,
        "LARGESTONLY" | "LARGEST_ONLY" => TextFlowSide::LargestOnly,
        _ => TextFlowSide::BothSides,
    }
}

pub fn parse_hml_horz_rel_to(raw: Option<&str>) -> HorzRelTo {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PAPER" => HorzRelTo::Paper,
        "PAGE" => HorzRelTo::Page,
        "PARA" => HorzRelTo::Para,
        "CHAR" => HorzRelTo::Char,
        _ => HorzRelTo::Column,
    }
}

pub fn parse_hml_vert_rel_to(raw: Option<&str>) -> VertRelTo {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PAPER" => VertRelTo::Paper,
        "PAGE" => VertRelTo::Page,
        "LINE" => VertRelTo::Line,
        _ => VertRelTo::Para,
    }
}

pub fn parse_hml_horz_align(raw: Option<&str>) -> HorzObjAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CENTER" => HorzObjAlign::Center,
        "RIGHT" => HorzObjAlign::Right,
        "INSIDE" => HorzObjAlign::Inside,
        "OUTSIDE" => HorzObjAlign::Outside,
        _ => HorzObjAlign::Left,
    }
}

pub fn parse_hml_vert_align_obj(raw: Option<&str>) -> VertObjAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CENTER" | "MIDDLE" => VertObjAlign::Center,
        "BOTTOM" => VertObjAlign::Bottom,
        "INSIDE" => VertObjAlign::Inside,
        "OUTSIDE" => VertObjAlign::Outside,
        _ => VertObjAlign::Top,
    }
}

pub fn parse_hml_size_rel_to(raw: Option<&str>) -> SizeRelTo {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PAPER" => SizeRelTo::Paper,
        "PAGE" => SizeRelTo::Page,
        "COLUMN" => SizeRelTo::Column,
        "PARA" => SizeRelTo::Para,
        _ => SizeRelTo::Absolute,
    }
}

pub fn parse_hml_obj_numbering_type(raw: Option<&str>) -> ObjNumberingType {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "PICTURE" | "FIGURE" => ObjNumberingType::Picture,
        "TABLE" => ObjNumberingType::Table,
        "EQUATION" => ObjNumberingType::Equation,
        _ => ObjNumberingType::None,
    }
}

pub fn parse_hml_dropcap_style(raw: Option<&str>) -> DropCapStyle {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "DOUBLELINE" | "DOUBLE_LINE" => DropCapStyle::DoubleLine,
        "TRIPLELINE" | "TRIPLE_LINE" => DropCapStyle::TripleLine,
        "MARGIN" => DropCapStyle::Margin,
        _ => DropCapStyle::None,
    }
}

pub fn parse_hml_caption_side(raw: Option<&str>) -> CaptionSide {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "LEFT" => CaptionSide::Left,
        "RIGHT" => CaptionSide::Right,
        "TOP" => CaptionSide::Top,
        _ => CaptionSide::Bottom,
    }
}

pub fn parse_hml_line_cap(raw: Option<&str>) -> LineCapStyle {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "ROUND" => LineCapStyle::Round,
        _ => LineCapStyle::Flat,
    }
}

pub fn parse_hml_outline_align(raw: Option<&str>) -> OutlineAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "INNER" | "INSIDE" => OutlineAlign::Inside,
        "OUTER" | "OUTSIDE" => OutlineAlign::Outside,
        _ => OutlineAlign::Center,
    }
}

pub fn parse_hml_arrow_style(raw: Option<&str>) -> ArrowStyle {
    let Some(s) = raw else {
        return ArrowStyle::Normal;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ArrowStyle::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "ARROW" => ArrowStyle::Arrow,
        "ARROWL" | "ARROW_L" | "SPEAR" => ArrowStyle::Spear,
        "ARROWCONCAVE" | "ARROW_CONCAVE" | "CONCAVEARROW" | "CONCAVE_ARROW" => {
            ArrowStyle::ConcaveArrow
        }
        "EMPTYDIAMOND" | "EMPTY_DIAMOND" => ArrowStyle::EmptyDiamond,
        "EMPTYCIRCLE" | "EMPTY_CIRCLE" => ArrowStyle::EmptyCircle,
        "EMPTYBOX" | "EMPTY_BOX" => ArrowStyle::EmptyBox,
        "FILLEDDIAMOND" | "FILLED_DIAMOND" => ArrowStyle::FilledDiamond,
        "FILLEDCIRCLE" | "FILLED_CIRCLE" => ArrowStyle::FilledCircle,
        "FILLEDBOX" | "FILLED_BOX" => ArrowStyle::FilledBox,
        _ => ArrowStyle::Normal,
    }
}

pub fn parse_hml_arrow_size(raw: Option<&str>) -> ArrowSize {
    let Some(s) = raw else {
        return ArrowSize::MediumMedium;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ArrowSize::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "SMALLSMALL" | "SMALL_SMALL" => ArrowSize::SmallSmall,
        "SMALLMEDIUM" | "SMALL_MEDIUM" => ArrowSize::SmallMedium,
        "SMALLLARGE" | "SMALL_LARGE" => ArrowSize::SmallLarge,
        "MEDIUMSMALL" | "MEDIUM_SMALL" => ArrowSize::MediumSmall,
        "MEDIUMMEDIUM" | "MEDIUM_MEDIUM" => ArrowSize::MediumMedium,
        "MEDIUMLARGE" | "MEDIUM_LARGE" => ArrowSize::MediumLarge,
        "LARGESMALL" | "LARGE_SMALL" => ArrowSize::LargeSmall,
        "LARGEMEDIUM" | "LARGE_MEDIUM" => ArrowSize::LargeMedium,
        "LARGELARGE" | "LARGE_LARGE" => ArrowSize::LargeLarge,
        _ => ArrowSize::MediumMedium,
    }
}

pub fn parse_hml_shape_shadow_type(raw: Option<&str>) -> ShapeShadowType {
    let Some(s) = raw else {
        return ShapeShadowType::None;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u32>() {
        return match n {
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
    }
    match t.to_ascii_uppercase().as_str() {
        "LEFTTOP" | "LEFT_TOP" => ShapeShadowType::LeftTop,
        "RIGHTTOP" | "RIGHT_TOP" => ShapeShadowType::RightTop,
        "LEFTBOTTOM" | "LEFT_BOTTOM" => ShapeShadowType::LeftBottom,
        "RIGHTBOTTOM" | "RIGHT_BOTTOM" => ShapeShadowType::RightBottom,
        "LEFTBACK" | "LEFT_BACK" => ShapeShadowType::LeftBack,
        "RIGHTBACK" | "RIGHT_BACK" => ShapeShadowType::RightBack,
        "LEFTFRONT" | "LEFT_FRONT" => ShapeShadowType::LeftFront,
        "RIGHTFRONT" | "RIGHT_FRONT" => ShapeShadowType::RightFront,
        "BACK" => ShapeShadowType::Back,
        "FRONT" => ShapeShadowType::Front,
        _ => ShapeShadowType::None,
    }
}

pub fn parse_hml_arc_type(raw: Option<&str>) -> ArcType {
    let Some(s) = raw else {
        return ArcType::Normal;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return ArcType::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "PIE" => ArcType::Pie,
        "CHORD" => ArcType::Chord,
        _ => ArcType::Normal,
    }
}

pub fn parse_hml_curve_seg_type(raw: Option<&str>) -> CurveSegmentType {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CURVE" | "1" => CurveSegmentType::Curve,
        _ => CurveSegmentType::Line,
    }
}

pub fn parse_hml_connect_line_type(raw: Option<&str>) -> ConnectLineType {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "STRAIGHT_NOARROW" | "STRAIGHTNOARROW" => ConnectLineType::StraightNoArrow,
        "STRAIGHT_ONEWAY" | "STRAIGHTONEWAY" => ConnectLineType::StraightOneWay,
        "STRAIGHT_BOTH" | "STRAIGHTBOTH" => ConnectLineType::StraightBoth,
        "STROKE_NOARROW" | "STROKENOARROW" => ConnectLineType::StrokeNoArrow,
        "STROKE_ONEWAY" | "STROKEONEWAY" => ConnectLineType::StrokeOneWay,
        "STROKE_BOTH" | "STROKEBOTH" => ConnectLineType::StrokeBoth,
        "ARC_NOARROW" | "ARCNOARROW" => ConnectLineType::ArcNoArrow,
        "ARC_ONEWAY" | "ARCONEWAY" => ConnectLineType::ArcOneWay,
        "ARC_BOTH" | "ARCBOTH" => ConnectLineType::ArcBoth,
        _ => ConnectLineType::StraightNoArrow,
    }
}

pub fn parse_hml_textart_shape_type(raw: Option<&str>) -> TextArtShapeType {
    let Some(s) = raw else {
        return TextArtShapeType::Parallelogram;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u16>() {
        return TextArtShapeType::Custom(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "PARALLELOGRAM" => TextArtShapeType::Parallelogram,
        "INVERTED_PARALLELOGRAM" | "INVERTEDPARALLELOGRAM" => {
            TextArtShapeType::InvertedParallelogram
        }
        "TOP_TRAPEZOID" | "TOPTRAPEZOID" => TextArtShapeType::TopTrapezoid,
        "BOTTOM_TRAPEZOID" | "BOTTOMTRAPEZOID" => TextArtShapeType::BottomTrapezoid,
        "ARCH_UP" | "ARCHUP" => TextArtShapeType::ArchUp,
        "ARCH_DOWN" | "ARCHDOWN" => TextArtShapeType::ArchDown,
        "CIRCLE" => TextArtShapeType::Circle,
        "WAVE1" => TextArtShapeType::Wave1,
        "WAVE2" => TextArtShapeType::Wave2,
        "CHEVRON_UP" | "CHEVRONUP" => TextArtShapeType::ChevronUp,
        "CHEVRON_DOWN" | "CHEVRONDOWN" => TextArtShapeType::ChevronDown,
        "FADE_RIGHT" | "FADERIGHT" => TextArtShapeType::FadeRight,
        "FADE_LEFT" | "FADELEFT" => TextArtShapeType::FadeLeft,
        "FADE_UP" | "FADEUP" => TextArtShapeType::FadeUp,
        "FADE_DOWN" | "FADEDOWN" => TextArtShapeType::FadeDown,
        "TRIANGLE_UP" | "TRIANGLEUP" => TextArtShapeType::TriangleUp,
        "TRIANGLE_DOWN" | "TRIANGLEDOWN" => TextArtShapeType::TriangleDown,
        _ => TextArtShapeType::Parallelogram,
    }
}

pub fn parse_hml_textart_align(raw: Option<&str>) -> TextArtAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "LEFT" => TextArtAlign::Left,
        "RIGHT" => TextArtAlign::Right,
        "FULL" => TextArtAlign::Full,
        "TABLE" => TextArtAlign::Table,
        _ => TextArtAlign::Center,
    }
}

pub fn parse_hml_drawing_aspect(raw: Option<&str>) -> DrawingAspect {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "THUMBNAIL" | "2" => DrawingAspect::Thumbnail,
        "ICON" | "4" => DrawingAspect::Icon,
        "DOCPRINT" | "DOC_PRINT" | "8" => DrawingAspect::DocPrint,
        _ => DrawingAspect::Content,
    }
}

pub fn parse_hml_eq_line_mode(raw: Option<&str>) -> EquationLineMode {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "LINE" | "1" => EquationLineMode::Line,
        _ => EquationLineMode::Char,
    }
}

pub fn parse_hml_auto_num_kind(raw: Option<&str>) -> AutoNumKind {
    let Some(s) = raw else {
        return AutoNumKind::Page;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return AutoNumKind::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "PAGE" => AutoNumKind::Page,
        "FOOTNOTE" => AutoNumKind::Footnote,
        "ENDNOTE" => AutoNumKind::Endnote,
        "PICTURE" | "FIGURE" => AutoNumKind::Picture,
        "TABLE" => AutoNumKind::Table,
        "EQUATION" => AutoNumKind::Equation,
        "TOTALPAGE" | "TOTAL_PAGE" => AutoNumKind::TotalPage,
        _ => AutoNumKind::Page,
    }
}

pub fn parse_hml_page_num_pos(raw: Option<&str>) -> PageNumPosition {
    let Some(s) = raw else {
        return PageNumPosition::None;
    };
    let t = s.trim();
    if let Ok(n) = t.parse::<u8>() {
        return PageNumPosition::from_hwp5(n);
    }
    match t.to_ascii_uppercase().as_str() {
        "TOPLEFT" | "TOP_LEFT" => PageNumPosition::TopLeft,
        "TOPCENTER" | "TOP_CENTER" => PageNumPosition::TopCenter,
        "TOPRIGHT" | "TOP_RIGHT" => PageNumPosition::TopRight,
        "BOTTOMLEFT" | "BOTTOM_LEFT" => PageNumPosition::BottomLeft,
        "BOTTOMCENTER" | "BOTTOM_CENTER" => PageNumPosition::BottomCenter,
        "BOTTOMRIGHT" | "BOTTOM_RIGHT" => PageNumPosition::BottomRight,
        "OUTSIDETOP" | "OUTSIDE_TOP" => PageNumPosition::OutsideTop,
        "OUTSIDEBOTTOM" | "OUTSIDE_BOTTOM" => PageNumPosition::OutsideBottom,
        "INSIDETOP" | "INSIDE_TOP" => PageNumPosition::InsideTop,
        "INSIDEBOTTOM" | "INSIDE_BOTTOM" => PageNumPosition::InsideBottom,
        _ => PageNumPosition::None,
    }
}

pub fn parse_hml_ruby_pos(raw: Option<&str>) -> RubyPosition {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "BOTTOM" | "1" => RubyPosition::Bottom,
        "CENTER" | "2" => RubyPosition::Center,
        _ => RubyPosition::Top,
    }
}

pub fn parse_hml_ruby_align(raw: Option<&str>) -> RubyAlign {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "JUSTIFY" | "0" => RubyAlign::Justify,
        "LEFT" | "1" => RubyAlign::Left,
        "RIGHT" | "2" => RubyAlign::Right,
        "DISTRIBUTE" | "4" => RubyAlign::Distribute,
        "DIVIDE" | "5" => RubyAlign::Divide,
        _ => RubyAlign::Center,
    }
}

pub fn parse_hml_overlap_border(raw: Option<&str>) -> CharOverlapBorder {
    match raw.unwrap_or_default().trim().to_ascii_uppercase().as_str() {
        "CIRCLE" | "CHAR" | "1" => CharOverlapBorder::Circle,
        "SQUARE" | "RECT" | "2" => CharOverlapBorder::Square,
        "TRIANGLE" | "3" => CharOverlapBorder::Triangle,
        "DIAMOND" | "4" => CharOverlapBorder::Diamond,
        "INVERSE_TRIANGLE" | "INVERSETRIANGLE" | "5" => CharOverlapBorder::InverseTriangle,
        "PENTAGON" | "6" => CharOverlapBorder::Pentagon,
        "HEXAGON" | "7" => CharOverlapBorder::Hexagon,
        _ => CharOverlapBorder::None,
    }
}

pub fn parse_hml_field_kind(raw: Option<&str>) -> RichFieldKind {
    let Some(s) = raw else {
        return RichFieldKind::Unknown(String::new());
    };
    let t = s.trim();
    match t.to_ascii_uppercase().as_str() {
        "CLICKHERE" | "CLICK_HERE" => RichFieldKind::ClickHere,
        "HYPERLINK" => RichFieldKind::Hyperlink,
        "BOOKMARK" => RichFieldKind::Bookmark,
        "DATE" => RichFieldKind::Date,
        "DOCDATE" | "DOC_DATE" => RichFieldKind::DocDate,
        "PATH" => RichFieldKind::Path,
        "MAILMERGE" | "MAIL_MERGE" => RichFieldKind::MailMerge,
        "CROSSREF" | "CROSS_REF" => RichFieldKind::CrossRef,
        "FORMULA" => RichFieldKind::Formula,
        "SUMMARY" => RichFieldKind::Summary,
        "USERINFO" | "USER_INFO" => RichFieldKind::UserInfo,
        "MEMO" => RichFieldKind::Memo,
        "PRIVATEINFOSECURITY" | "PRIVATE_INFO_SECURITY" => RichFieldKind::PrivateInfoSecurity,
        "TABLEOFCONTENTS" | "TABLE_OF_CONTENTS" | "TOC" => RichFieldKind::TableOfContents,
        "BIBLIOGRAPHY" => RichFieldKind::Bibliography,
        "INDEX" => RichFieldKind::Index,
        "PAGENUM" | "PAGE_NUM" => RichFieldKind::PageNum,
        _ => RichFieldKind::from_hwpx_type(t),
    }
}

/// Parse a `<FILLBRUSH>` element subtree into a canonical `FillBrush` (supporting solid, gradient, image, and composite fills).
pub fn parse_fill_brush(
    reader: &mut Reader<&[u8]>,
    is_empty: bool,
    depth: usize,
    max_depth: usize,
) -> Result<FillBrush> {
    if is_empty {
        return Ok(FillBrush::None);
    }
    if depth > max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({max_depth})"
        )));
    }

    let mut solid: Option<SolidFill> = None;
    let mut gradient: Option<GradientFill> = None;
    let mut image: Option<ImageFill> = None;
    let mut in_gradation = false;
    let mut cur_img_mode: Option<ImageFillMode> = None;

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "WINDOWBRUSH" => {
                        solid = Some(parse_window_brush_attrs(&e));
                    }
                    "GRADATION" => {
                        gradient = Some(parse_gradation_attrs(&e));
                        in_gradation = true;
                    }
                    "COLOR" if in_gradation => {
                        if let Some(grad) = gradient.as_mut() {
                            apply_gradation_color(&e, grad);
                        }
                    }
                    "IMAGEBRUSH" => {
                        cur_img_mode =
                            Some(parse_hml_image_fill_mode(attr_str(&e, "Mode").as_deref()));
                    }
                    "IMAGE" => {
                        let mode = cur_img_mode.unwrap_or(ImageFillMode::Total);
                        image = Some(parse_image_fill_attrs(&e, mode));
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "WINDOWBRUSH" => {
                        solid = Some(parse_window_brush_attrs(&e));
                    }
                    "GRADATION" => {
                        gradient = Some(parse_gradation_attrs(&e));
                    }
                    "COLOR" if in_gradation => {
                        if let Some(grad) = gradient.as_mut() {
                            apply_gradation_color(&e, grad);
                        }
                    }
                    "IMAGEBRUSH" => {
                        let mode = parse_hml_image_fill_mode(attr_str(&e, "Mode").as_deref());
                        image = Some(ImageFill {
                            mode,
                            ..ImageFill::default()
                        });
                    }
                    "IMAGE" => {
                        let mode = cur_img_mode.unwrap_or(ImageFillMode::Total);
                        image = Some(parse_image_fill_attrs(&e, mode));
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let tag = tag_upper(e.name().as_ref());
                match tag.as_str() {
                    "GRADATION" => in_gradation = false,
                    "IMAGEBRUSH" => cur_img_mode = None,
                    "FILLBRUSH" => break,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    let count = usize::from(solid.is_some())
        + usize::from(gradient.is_some())
        + usize::from(image.is_some());
    Ok(match count {
        0 => FillBrush::None,
        1 => {
            if let Some(s) = solid {
                FillBrush::Solid(s)
            } else if let Some(g) = gradient {
                FillBrush::Gradient(g)
            } else if let Some(i) = image {
                FillBrush::Image(i)
            } else {
                FillBrush::None
            }
        }
        _ => FillBrush::Composite {
            solid,
            gradient,
            image,
        },
    })
}

pub fn parse_window_brush_attrs(e: &BytesStart<'_>) -> SolidFill {
    let background_color = parse_hml_color(attr_str(e, "FaceColor").as_deref());
    let pattern_color = parse_hml_color(attr_str(e, "HatchColor").as_deref());
    let hatch_style = parse_hml_hatch_style(attr_str(e, "HatchStyle").as_deref());
    let alpha = attr_u8(e, "Alpha").unwrap_or(0);
    SolidFill {
        background_color,
        pattern_color,
        hatch_style,
        alpha,
    }
}

fn parse_gradation_attrs(e: &BytesStart<'_>) -> GradientFill {
    GradientFill {
        kind: parse_hml_gradient_kind(attr_str(e, "Type").as_deref()),
        angle_deg: attr_i16(e, "Angle").unwrap_or(0),
        center_x: attr_i16(e, "CenterX").unwrap_or(50),
        center_y: attr_i16(e, "CenterY").unwrap_or(50),
        step: attr_u16(e, "Step").unwrap_or(255),
        blur: attr_u16(e, "Blur").unwrap_or(0),
        step_center: attr_u8(e, "StepCenter").unwrap_or(50),
        colors: Vec::new(),
        positions: Vec::new(),
        alpha: attr_u8(e, "Alpha").unwrap_or(0),
    }
}

fn apply_gradation_color(e: &BytesStart<'_>, grad: &mut GradientFill) {
    if let Some(c) = parse_hml_color(attr_str_any(e, &["Value", "Color"]).as_deref()) {
        grad.colors.push(c);
    }
    if let Some(pos) = attr_i32_any(e, &["Pos", "Position"]) {
        grad.positions.push(pos);
    }
}

pub fn parse_image_fill_attrs(e: &BytesStart<'_>, mode: ImageFillMode) -> ImageFill {
    ImageFill {
        mode,
        brightness: attr_i8(e, "Bright").unwrap_or(0),
        contrast: attr_i8(e, "Contrast").unwrap_or(0),
        effect: parse_hml_image_effect(attr_str(e, "Effect").as_deref()),
        bin_data_id: attr_u16_any(e, &["BinItem", "BinaryItemIDRef", "BinData"]).unwrap_or(0),
        alpha: attr_u8(e, "Alpha").unwrap_or(0),
    }
}

/// Extract attributes of a `BytesStart` as `(name, value)` pairs.
pub fn collect_attrs(e: &BytesStart<'_>) -> Vec<(String, String)> {
    e.attributes()
        .flatten()
        .map(|attr| {
            let k = String::from_utf8_lossy(attr.key.as_ref()).into_owned();
            let v = attr
                .unescape_value()
                .ok()
                .map(|c| c.into_owned())
                .unwrap_or_else(|| String::from_utf8_lossy(attr.value.as_ref()).into_owned());
            (k, v)
        })
        .collect()
}

/// Capture an unknown or opaque XML element (either empty or with nested children) verbatim into `UnknownXmlElement`.
pub fn capture_unknown_element(
    reader: &mut Reader<&[u8]>,
    start_e: &BytesStart<'_>,
    is_empty: bool,
    depth: usize,
    max_depth: usize,
) -> Result<UnknownXmlElement> {
    let tag_name = tag_local(start_e.name().as_ref());
    let attributes = collect_attrs(start_e);
    let inner = String::from_utf8_lossy(start_e.as_ref());
    if is_empty {
        return Ok(UnknownXmlElement {
            tag_name,
            attributes,
            raw_xml: format!("<{inner}/>"),
        });
    }
    if depth > max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({max_depth})"
        )));
    }

    let mut raw_xml = format!("<{inner}>");
    let mut nested = 1usize;
    let mut buf = Vec::new();
    while nested > 0 {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                nested += 1;
                if depth + nested > max_depth {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "HML XML nesting depth exceeds limit ({max_depth})"
                    )));
                }
                raw_xml.push('<');
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push('>');
            }
            Ok(Event::Empty(e)) => {
                raw_xml.push('<');
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push_str("/>");
            }
            Ok(Event::End(e)) => {
                raw_xml.push_str("</");
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push('>');
                nested = nested.saturating_sub(1);
            }
            Ok(Event::Text(e)) => {
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::CData(e)) => {
                raw_xml.push_str("<![CDATA[");
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push_str("]]>");
            }
            Ok(Event::Comment(e)) => {
                raw_xml.push_str("<!--");
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push_str("-->");
            }
            Ok(Event::PI(e)) => {
                raw_xml.push_str("<?");
                raw_xml.push_str(&String::from_utf8_lossy(e.as_ref()));
                raw_xml.push_str("?>");
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(UnknownXmlElement {
        tag_name,
        attributes,
        raw_xml,
    })
}

/// Read all text content inside an element until its matching `</TAG>` (skipping nested tags cleanly).
pub fn read_element_text(
    reader: &mut Reader<&[u8]>,
    end_tag_upper: &str,
    depth: usize,
    max_depth: usize,
) -> Result<String> {
    if depth > max_depth {
        return Err(Hwp2xError::InvalidFormat(format!(
            "HML XML nesting depth exceeds limit ({max_depth})"
        )));
    }
    let mut out = String::new();
    let mut nested = 0usize;
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(_)) => {
                nested += 1;
                if depth + nested > max_depth {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "HML XML nesting depth exceeds limit ({max_depth})"
                    )));
                }
            }
            Ok(Event::Text(e)) => {
                if let Ok(t) = e.unescape() {
                    out.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                out.push_str(&String::from_utf8_lossy(e.as_ref()));
            }
            Ok(Event::End(e)) => {
                if nested == 0 && tag_upper(e.name().as_ref()) == end_tag_upper {
                    break;
                }
                nested = nested.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

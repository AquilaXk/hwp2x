//! Complete Shapes, Drawing Objects, Pictures, Equations, Charts, OLE, Video & Form Controls IR.

use crate::model::controls::ParameterList;
use crate::model::fills::{BorderLineStyle, FillBrush, ImageEffect, RichBorderEdge};
use crate::model::paragraph::{ChartSeries, Paragraph};
use crate::model::table::{TextWrapMode, VerticalAlign};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Horizontal anchor reference box for floating objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum HorzRelTo {
    Paper = 0,
    Page = 1,
    #[default]
    Column = 2,
    Para = 3,
    Char = 4,
}

impl HorzRelTo {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::Paper,
            1 => Self::Page,
            2 => Self::Column,
            _ => Self::Para,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        match self {
            Self::Paper => 0,
            Self::Page => 1,
            Self::Column => 2,
            Self::Para | Self::Char => 3,
        }
    }
}

/// Vertical anchor reference box for floating objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum VertRelTo {
    Paper = 0,
    Page = 1,
    #[default]
    Para = 2,
    Line = 3,
}

impl VertRelTo {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::Paper,
            1 => Self::Page,
            2 => Self::Para,
            _ => Self::Line,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Horizontal alignment relative to `HorzRelTo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum HorzObjAlign {
    #[default]
    Left = 0,
    Center = 1,
    Right = 2,
    Inside = 3,
    Outside = 4,
}

impl HorzObjAlign {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x07 {
            1 => Self::Center,
            2 => Self::Right,
            3 => Self::Inside,
            4 => Self::Outside,
            _ => Self::Left,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Vertical alignment relative to `VertRelTo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum VertObjAlign {
    #[default]
    Top = 0,
    Center = 1,
    Bottom = 2,
    Inside = 3,
    Outside = 4,
}

impl VertObjAlign {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x07 {
            1 => Self::Center,
            2 => Self::Bottom,
            3 => Self::Inside,
            4 => Self::Outside,
            _ => Self::Top,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Size reference basis for width and height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum SizeRelTo {
    Paper = 0,
    Page = 1,
    Column = 2,
    Para = 3,
    #[default]
    Absolute = 4,
}

/// Text-flow side policy around `Square`/`Tight`/`Through` floats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum TextFlowSide {
    #[default]
    BothSides = 0,
    LeftOnly = 1,
    RightOnly = 2,
    LargestOnly = 3,
}

impl TextFlowSide {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::LeftOnly,
            2 => Self::RightOnly,
            3 => Self::LargestOnly,
            _ => Self::BothSides,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Auto-numbering category for objects (`None`, `Picture`, `Table`, `Equation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ObjNumberingType {
    #[default]
    None = 0,
    Picture = 1,
    Table = 2,
    Equation = 3,
}

impl ObjNumberingType {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x07 {
            1 => Self::Picture,
            2 => Self::Table,
            3 => Self::Equation,
            _ => Self::None,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Drop-cap object mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum DropCapStyle {
    #[default]
    None = 0,
    DoubleLine = 1,
    TripleLine = 2,
    Margin = 3,
}

/// Side of host object where a caption is attached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum CaptionSide {
    Left = 0,
    Right = 1,
    Top = 2,
    #[default]
    Bottom = 3,
}

/// Rich caption attached to any `Table`, `Picture`, `Shape`, `Equation`, or `Chart`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Caption {
    pub side: CaptionSide,
    pub full_size: bool,
    pub width: HwpUnit,
    pub gap: HwpUnit,
    pub last_width: HwpUnit,
    pub paragraphs: Vec<Paragraph>,
}

/// Complete `CommonObjAttr` shared by `Table`, `Picture`, `Equation`, `Shape`, `OLE`, `Chart`, `FormObject`, and `Video`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommonObjAttr {
    pub treat_as_char: bool,
    pub affect_line_spacing: bool,
    pub horz_rel_to: HorzRelTo,
    pub vert_rel_to: VertRelTo,
    pub horz_align: HorzObjAlign,
    pub vert_align: VertObjAlign,
    pub horz_offset: HwpUnit,
    pub vert_offset: HwpUnit,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub width_rel_to: SizeRelTo,
    pub height_rel_to: SizeRelTo,
    pub text_wrap: TextWrapMode,
    pub text_flow: TextFlowSide,
    pub numbering_type: ObjNumberingType,
    pub dropcap_style: DropCapStyle,
    pub z_order: i32,
    pub out_margin: Margins,
    pub allow_overlap: bool,
    /// `restrictInPage` / `flowWithText` (HWP 5.0 bit 13).
    pub flow_with_text: bool,
    /// Undocumented HWP 5.0 4-byte field immediately following `instance_id`.
    pub prevent_page_break: i32,
    pub instance_id: u32,
    pub rotation_deg: f64,
    pub flip_h: bool,
    pub flip_v: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<Caption>,
    pub raw_attr: u32,
}

impl Default for CommonObjAttr {
    fn default() -> Self {
        Self {
            treat_as_char: false,
            affect_line_spacing: false,
            horz_rel_to: HorzRelTo::Column,
            vert_rel_to: VertRelTo::Para,
            horz_align: HorzObjAlign::Left,
            vert_align: VertObjAlign::Top,
            horz_offset: HwpUnit::ZERO,
            vert_offset: HwpUnit::ZERO,
            width: HwpUnit::ZERO,
            height: HwpUnit::ZERO,
            width_rel_to: SizeRelTo::Absolute,
            height_rel_to: SizeRelTo::Absolute,
            text_wrap: TextWrapMode::TopAndBottom,
            text_flow: TextFlowSide::BothSides,
            numbering_type: ObjNumberingType::None,
            dropcap_style: DropCapStyle::None,
            z_order: 0,
            out_margin: Margins::default(),
            allow_overlap: false,
            flow_with_text: true,
            prevent_page_break: 0,
            instance_id: 0,
            rotation_deg: 0.0,
            flip_h: false,
            flip_v: false,
            description: None,
            caption: None,
            raw_attr: 0,
        }
    }
}

impl CommonObjAttr {
    /// Canonical HWP 5.0 absolute-size basis bits `(4 << 15) | (2 << 18)`.
    pub const HWP5_ABS_SIZE_BASIS_BITS: u32 = (4 << 15) | (2 << 18);

    /// Decode HWP 5.0 `CommonObjAttr` 32-bit `attr` bitfield enforcing Hancom's wrap-mode
    /// mapping (`0=Square, 1=TopAndBottom, 2=BehindText, 3=InFrontOfText`) and `flow_with_text` (bit 13).
    pub fn apply_hwp5_attr(&mut self, attr: u32) {
        self.raw_attr = attr;
        self.treat_as_char = (attr & (1 << 0)) != 0;
        self.affect_line_spacing = (attr & (1 << 2)) != 0;
        self.vert_rel_to = VertRelTo::from_hwp5(((attr >> 3) & 0x03) as u8);
        self.vert_align = VertObjAlign::from_hwp5(((attr >> 5) & 0x07) as u8);
        self.horz_rel_to = HorzRelTo::from_hwp5(((attr >> 8) & 0x03) as u8);
        self.horz_align = HorzObjAlign::from_hwp5(((attr >> 10) & 0x07) as u8);
        self.flow_with_text = (attr & (1 << 13)) != 0;
        self.allow_overlap = (attr & (1 << 14)) != 0;

        self.width_rel_to = match (attr >> 15) & 0x07 {
            0 => SizeRelTo::Paper,
            1 => SizeRelTo::Page,
            2 => SizeRelTo::Column,
            3 => SizeRelTo::Para,
            _ => SizeRelTo::Absolute,
        };
        self.height_rel_to = match (attr >> 18) & 0x03 {
            0 => SizeRelTo::Paper,
            1 => SizeRelTo::Page,
            _ => SizeRelTo::Absolute,
        };
        self.text_wrap = match (attr >> 21) & 0x07 {
            0 => TextWrapMode::Square,
            1 => TextWrapMode::TopAndBottom,
            2 => TextWrapMode::BehindText,
            3 => TextWrapMode::InFrontOfText,
            4 => TextWrapMode::Tight,
            5 => TextWrapMode::Through,
            _ => TextWrapMode::TopAndBottom,
        };
        self.text_flow = TextFlowSide::from_hwp5(((attr >> 24) & 0x03) as u8);
        self.numbering_type = ObjNumberingType::from_hwp5(((attr >> 26) & 0x07) as u8);
    }

    /// Encode structured `CommonObjAttr` fields back into the HWP 5.0 32-bit `attr` bitfield.
    pub fn encode_hwp5_attr(&self) -> u32 {
        let mut attr = 0u32;
        if self.treat_as_char {
            attr |= 1 << 0;
        }
        if self.affect_line_spacing {
            attr |= 1 << 2;
        }
        attr |= u32::from(self.vert_rel_to.to_hwp5() & 0x03) << 3;
        attr |= u32::from(self.vert_align.to_hwp5() & 0x07) << 5;
        attr |= u32::from(self.horz_rel_to.to_hwp5() & 0x03) << 8;
        attr |= u32::from(self.horz_align.to_hwp5() & 0x07) << 10;
        if self.flow_with_text {
            attr |= 1 << 13;
        }
        if self.allow_overlap {
            attr |= 1 << 14;
        }
        let w_rel: u32 = match self.width_rel_to {
            SizeRelTo::Paper => 0,
            SizeRelTo::Page => 1,
            SizeRelTo::Column => 2,
            SizeRelTo::Para => 3,
            SizeRelTo::Absolute => 4,
        };
        let h_rel: u32 = match self.height_rel_to {
            SizeRelTo::Paper => 0,
            SizeRelTo::Page => 1,
            SizeRelTo::Column | SizeRelTo::Para | SizeRelTo::Absolute => 2,
        };
        attr |= (w_rel & 0x07) << 15;
        attr |= (h_rel & 0x03) << 18;

        let wrap_bits: u32 = match self.text_wrap {
            TextWrapMode::Square => 0,
            TextWrapMode::TopAndBottom => 1,
            TextWrapMode::BehindText => 2,
            TextWrapMode::InFrontOfText => 3,
            TextWrapMode::Tight => 4,
            TextWrapMode::Through => 5,
        };
        attr |= (wrap_bits & 0x07) << 21;
        attr |= u32::from(self.text_flow.to_hwp5() & 0x03) << 24;
        attr |= u32::from(self.numbering_type.to_hwp5() & 0x07) << 26;
        attr
    }
}

/// Ten canonical Hancom arrowhead / tail-cap marker shapes (`0..=9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ArrowStyle {
    #[default]
    Normal = 0,
    Arrow = 1,
    Spear = 2,
    ConcaveArrow = 3,
    EmptyDiamond = 4,
    EmptyCircle = 5,
    EmptyBox = 6,
    FilledDiamond = 7,
    FilledCircle = 8,
    FilledBox = 9,
}

impl ArrowStyle {
    pub const ALL: [Self; 10] = [
        Self::Normal,
        Self::Arrow,
        Self::Spear,
        Self::ConcaveArrow,
        Self::EmptyDiamond,
        Self::EmptyCircle,
        Self::EmptyBox,
        Self::FilledDiamond,
        Self::FilledCircle,
        Self::FilledBox,
    ];

    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            1 => Self::Arrow,
            2 => Self::Spear,
            3 => Self::ConcaveArrow,
            4 => Self::EmptyDiamond,
            5 => Self::EmptyCircle,
            6 => Self::EmptyBox,
            7 => Self::FilledDiamond,
            8 => Self::FilledCircle,
            9 => Self::FilledBox,
            _ => Self::Normal,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub const fn requires_line_trim(self) -> bool {
        matches!(self, Self::Arrow | Self::ConcaveArrow)
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "ARROW" => Self::Arrow,
            "ARROW_L" | "SPEAR" => Self::Spear,
            "ARROW_CONCAVE" | "CONCAVE_ARROW" => Self::ConcaveArrow,
            "EMPTY_DIAMOND" => Self::EmptyDiamond,
            "EMPTY_CIRCLE" => Self::EmptyCircle,
            "EMPTY_BOX" => Self::EmptyBox,
            "FILLED_DIAMOND" => Self::FilledDiamond,
            "FILLED_CIRCLE" => Self::FilledCircle,
            "FILLED_BOX" => Self::FilledBox,
            _ => Self::Normal,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Normal => "NORMAL",
            Self::Arrow => "ARROW",
            Self::Spear => "SPEAR",
            Self::ConcaveArrow => "CONCAVE_ARROW",
            Self::EmptyDiamond => "EMPTY_DIAMOND",
            Self::EmptyCircle => "EMPTY_CIRCLE",
            Self::EmptyBox => "EMPTY_BOX",
            Self::FilledDiamond => "FILLED_DIAMOND",
            Self::FilledCircle => "FILLED_CIRCLE",
            Self::FilledBox => "FILLED_BOX",
        }
    }
}

/// Nine Hancom arrowhead size presets combining width (`Small`/`Medium`/`Large`) × length (`Small`/`Medium`/`Large`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ArrowSize {
    SmallSmall = 0,
    SmallMedium = 1,
    SmallLarge = 2,
    MediumSmall = 3,
    #[default]
    MediumMedium = 4,
    MediumLarge = 5,
    LargeSmall = 6,
    LargeMedium = 7,
    LargeLarge = 8,
}

impl ArrowSize {
    pub const ALL: [Self; 9] = [
        Self::SmallSmall,
        Self::SmallMedium,
        Self::SmallLarge,
        Self::MediumSmall,
        Self::MediumMedium,
        Self::MediumLarge,
        Self::LargeSmall,
        Self::LargeMedium,
        Self::LargeLarge,
    ];

    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            0 => Self::SmallSmall,
            1 => Self::SmallMedium,
            2 => Self::SmallLarge,
            3 => Self::MediumSmall,
            4 => Self::MediumMedium,
            5 => Self::MediumLarge,
            6 => Self::LargeSmall,
            7 => Self::LargeMedium,
            8 => Self::LargeLarge,
            _ => Self::MediumMedium,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "SMALL_SMALL" => Self::SmallSmall,
            "SMALL_MEDIUM" => Self::SmallMedium,
            "SMALL_LARGE" => Self::SmallLarge,
            "MEDIUM_SMALL" => Self::MediumSmall,
            "MEDIUM_MEDIUM" => Self::MediumMedium,
            "MEDIUM_LARGE" => Self::MediumLarge,
            "LARGE_SMALL" => Self::LargeSmall,
            "LARGE_MEDIUM" => Self::LargeMedium,
            "LARGE_LARGE" => Self::LargeLarge,
            _ => Self::MediumMedium,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::SmallSmall => "SMALL_SMALL",
            Self::SmallMedium => "SMALL_MEDIUM",
            Self::SmallLarge => "SMALL_LARGE",
            Self::MediumSmall => "MEDIUM_SMALL",
            Self::MediumMedium => "MEDIUM_MEDIUM",
            Self::MediumLarge => "MEDIUM_LARGE",
            Self::LargeSmall => "LARGE_SMALL",
            Self::LargeMedium => "LARGE_MEDIUM",
            Self::LargeLarge => "LARGE_LARGE",
        }
    }

    /// Relative `(width_scale, length_scale)` multipliers relative to `MediumMedium = (1.0, 1.0)`.
    pub const fn scale_factors(self) -> (f64, f64) {
        let w = match (self as u8) / 3 {
            0 => 0.7,
            1 => 1.0,
            _ => 1.4,
        };
        let l = match (self as u8) % 3 {
            0 => 0.7,
            1 => 1.0,
            _ => 1.4,
        };
        (w, l)
    }
}

/// Arrowhead / tail-cap marker specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArrowSpec {
    pub style: ArrowStyle,
    pub size: ArrowSize,
    pub filled: bool,
}

/// Stroke line endcap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum LineCapStyle {
    #[default]
    Flat,
    Round,
}

/// Stroke outline alignment relative to path geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OutlineAlign {
    #[default]
    Center,
    Inside,
    Outside,
}

/// Shape border/stroke properties including arrowheads, endcap, outline align, and alpha.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShapeBorderLine {
    pub color: ColorRef,
    pub width: HwpUnit,
    pub style: BorderLineStyle,
    pub cap: LineCapStyle,
    pub outline_align: OutlineAlign,
    pub head_arrow: ArrowSpec,
    pub tail_arrow: ArrowSpec,
    pub alpha: u8,
}

impl Default for ShapeBorderLine {
    fn default() -> Self {
        Self {
            color: ColorRef::BLACK,
            width: HwpUnit::from_mm(0.12),
            style: BorderLineStyle::Solid,
            cap: LineCapStyle::Flat,
            outline_align: OutlineAlign::Center,
            head_arrow: ArrowSpec::default(),
            tail_arrow: ArrowSpec::default(),
            alpha: 0,
        }
    }
}

/// Drawing shape shadow mode (`16-byte shadow_info` in `SHAPE_COMPONENT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u32)]
pub enum ShapeShadowType {
    #[default]
    None = 0,
    LeftTop = 1,
    RightTop = 2,
    LeftBottom = 3,
    RightBottom = 4,
    LeftBack = 5,
    RightBack = 6,
    LeftFront = 7,
    RightFront = 8,
    Back = 13,
    Front = 14,
}

/// 16-byte drawing shape shadow specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ShapeShadow {
    pub shadow_type: ShapeShadowType,
    pub color: ColorRef,
    pub offset_x: i32,
    pub offset_y: i32,
    pub alpha: u8,
}

/// Internal `drawText` text box attached to any drawing shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShapeTextBox {
    pub margins: Margins,
    pub vertical_align: VerticalAlign,
    pub editable: bool,
    pub last_width: HwpUnit,
    pub list_attr: u32,
    pub paragraphs: Vec<Paragraph>,
}

/// Shared HWP 5.0 `SHAPE_COMPONENT` (`0x4C`) geometry, transform, stroke, fill, shadow, and text-box attributes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShapeComponentAttr {
    pub ctrl_id: [u8; 4],
    pub offset_x: HwpUnit,
    pub offset_y: HwpUnit,
    pub group_level: u16,
    pub local_file_version: u16,
    pub original_width: HwpUnit,
    pub original_height: HwpUnit,
    /// Signed! Negative width denotes horizontal flip; layout uses `unsigned_abs()`.
    pub current_width: i32,
    /// Signed! Negative height denotes vertical flip; layout uses `unsigned_abs()`.
    pub current_height: i32,
    pub horz_flip: bool,
    pub vert_flip: bool,
    pub rotation_angle: i16,
    pub rotation_center: (i32, i32),
    pub rotate_image: bool,
    /// 2×3 affine rendering matrix `[a, b, c, d, tx, ty]`.
    pub render_matrix: [f64; 6],
    pub border_line: ShapeBorderLine,
    pub fill: FillBrush,
    pub shadow: ShapeShadow,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_box: Option<ShapeTextBox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctrl_data: Option<ParameterList>,
}

impl Default for ShapeComponentAttr {
    fn default() -> Self {
        Self {
            ctrl_id: *b"$rec",
            offset_x: HwpUnit::ZERO,
            offset_y: HwpUnit::ZERO,
            group_level: 0,
            local_file_version: 0,
            original_width: HwpUnit::ZERO,
            original_height: HwpUnit::ZERO,
            current_width: 0,
            current_height: 0,
            horz_flip: false,
            vert_flip: false,
            rotation_angle: 0,
            rotation_center: (0, 0),
            rotate_image: false,
            render_matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            border_line: ShapeBorderLine::default(),
            fill: FillBrush::None,
            shadow: ShapeShadow::default(),
            text_box: None,
            ctrl_data: None,
        }
    }
}

impl ShapeComponentAttr {
    /// Positive layout dimensions computed via `unsigned_abs()` (handling negative flipped heights safely).
    pub fn effective_size(&self) -> (HwpUnit, HwpUnit) {
        let w = (self.current_width.unsigned_abs().min(i32::MAX as u32)) as i32;
        let h = (self.current_height.unsigned_abs().min(i32::MAX as u32)) as i32;
        (HwpUnit::new(w), HwpUnit::new(h))
    }

    pub const fn is_effectively_flipped_v(&self) -> bool {
        self.vert_flip ^ (self.current_height < 0)
    }

    pub const fn is_effectively_flipped_h(&self) -> bool {
        self.horz_flip ^ (self.current_width < 0)
    }
}

/// Line drawing shape (`$lin` / `SHAPE_COMPONENT_LINE` `0x4E`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LineShape {
    pub start: (i32, i32),
    pub end: (i32, i32),
    pub started_right_or_bottom: bool,
    pub start_arrow: ArrowSpec,
    pub end_arrow: ArrowSpec,
}

/// Rectangle drawing shape (`$rec` / `SHAPE_COMPONENT_RECTANGLE` `0x4F`) with corner radius ratio (`0..=50`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RectShape {
    /// Corner rounding percentage (`0..=50`; `50` produces pill/capsule ends).
    pub corner_radius_ratio: u8,
    /// Four corner vertices `[TL, TR, BR, BL]` preserving rotated/sheared quads.
    pub corners: [(i32, i32); 4],
}

impl RectShape {
    /// Compute corner arc radius for box `(width, height)`: `min(w, h) * min(ratio, 50) / 100`.
    pub fn corner_radius_for_size(&self, width: HwpUnit, height: HwpUnit) -> HwpUnit {
        let ratio = i64::from(self.corner_radius_ratio.min(50));
        let min_dim = i64::from(width.raw().min(height.raw()).max(0));
        HwpUnit::new(((min_dim * ratio) / 100) as i32)
    }
}

/// Arc wedge closure mode (`Normal`, `Pie`, `Chord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ArcType {
    #[default]
    Normal = 0,
    Pie = 1,
    Chord = 2,
}

impl ArcType {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            1 => Self::Pie,
            2 => Self::Chord,
            _ => Self::Normal,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Ellipse drawing shape (`$ell` / `SHAPE_COMPONENT_ELLIPSE` `0x50`) with optional arc/pie/chord interval.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EllipseShape {
    pub interval_dirty: bool,
    pub has_arc: bool,
    pub arc_type: ArcType,
    pub center: (i32, i32),
    pub axis1: (i32, i32),
    pub axis2: (i32, i32),
    pub start1: (i32, i32),
    pub end1: (i32, i32),
    pub start2: (i32, i32),
    pub end2: (i32, i32),
}

/// Dedicated Arc drawing shape (`$arc` / `SHAPE_COMPONENT_ARC` `0x51`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ArcShape {
    pub arc_type: ArcType,
    pub center: (i32, i32),
    pub axis1: (i32, i32),
    pub axis2: (i32, i32),
    pub start: (i32, i32),
    pub end: (i32, i32),
}

/// Closed polygon drawing shape (`$pol` / `SHAPE_COMPONENT_POLYGON` `0x52`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PolygonShape {
    pub points: Vec<(i32, i32)>,
}

/// Segment kind inside `CurveShape` (`0 = Line`, `1 = Cubic Bezier Curve`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum CurveSegmentType {
    #[default]
    Line = 0,
    Curve = 1,
}

impl CurveSegmentType {
    pub const fn from_hwp5(raw: u8) -> Self {
        if raw == 1 { Self::Curve } else { Self::Line }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Piecewise linear + cubic Bezier curve shape (`$cur` / `SHAPE_COMPONENT_CURVE` `0x53`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CurveShape {
    pub points: Vec<(i32, i32)>,
    pub segment_types: Vec<CurveSegmentType>,
    pub closed: bool,
}

/// Connector routing topology (`Straight`, `Bent`/`Stroke`, `Arc`/`Curved`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ConnectLineType {
    #[default]
    StraightNoArrow,
    StraightOneWay,
    StraightBoth,
    StrokeNoArrow,
    StrokeOneWay,
    StrokeBoth,
    ArcNoArrow,
    ArcOneWay,
    ArcBoth,
}

/// Connector endpoint binding to another shape's subject ID & anchor index.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConnectSubject {
    pub subject_id_ref: u32,
    pub subject_idx: u16,
}

/// Connector line shape (`$col` / `<hp:connectLine>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConnectLineShape {
    pub link_type: ConnectLineType,
    pub start: (i32, i32),
    pub end: (i32, i32),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_subject: Option<ConnectSubject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_subject: Option<ConnectSubject>,
    pub control_points: Vec<(i32, i32)>,
}

/// Nested recursive container / group shape (`$con` / `SHAPE_COMPONENT_CONTAINER` `0x56`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ContainerShape {
    pub children: Vec<RichShapeObject>,
}

/// TextArt / WordArt envelope warp preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextArtShapeType {
    #[default]
    Parallelogram,
    InvertedParallelogram,
    TopTrapezoid,
    BottomTrapezoid,
    ArchUp,
    ArchDown,
    Circle,
    Wave1,
    Wave2,
    ChevronUp,
    ChevronDown,
    FadeRight,
    FadeLeft,
    FadeUp,
    FadeDown,
    TriangleUp,
    TriangleDown,
    Custom(u16),
}

/// TextArt horizontal alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TextArtAlign {
    Left,
    #[default]
    Center,
    Right,
    Full,
    Table,
}

/// TextArt / WordArt shape (`$tat` / `SHAPE_COMPONENT_TEXTART` `0x5A` / `<hp:textart>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TextArtShape {
    pub text: String,
    pub font_name: String,
    pub font_style: String,
    pub font_type: String,
    pub shape_type: TextArtShapeType,
    pub line_spacing: i32,
    pub char_spacing: i32,
    pub align: TextArtAlign,
    pub shadow: ShapeShadow,
    pub outline_points: Vec<(i32, i32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_xml: Option<String>,
}

/// OLE drawing aspect (`Content`, `Icon`, `Thumbnail`, `DocPrint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum DrawingAspect {
    #[default]
    Content = 1,
    Thumbnail = 2,
    Icon = 4,
    DocPrint = 8,
}

/// Extracted preview image for an embedded OLE object.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OlePreview {
    pub format: String,
    pub data: Vec<u8>,
}

/// Embedded OLE object (`$ole` / `SHAPE_COMPONENT_OLE` `0x54` / `<hp:ole>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OleObject {
    pub extent_x: i32,
    pub extent_y: i32,
    pub flags: u16,
    pub drawing_aspect: DrawingAspect,
    pub bin_data_id: u16,
    pub border_line: RichBorderEdge,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<OlePreview>,
    /// 16-byte OLE CFB Root Entry CLSID preserved for round-trip fidelity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_clsid: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_tag_data: Option<Vec<u8>>,
}

/// All 7 classic Hancom interactive form control kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormControlKind {
    #[default]
    Button,
    CheckBox,
    RadioButton,
    ComboBox,
    ListBox,
    Edit,
    ScrollBar,
}

impl FormControlKind {
    pub const ALL: [Self; 7] = [
        Self::Button,
        Self::CheckBox,
        Self::RadioButton,
        Self::ComboBox,
        Self::ListBox,
        Self::Edit,
        Self::ScrollBar,
    ];

    pub fn from_hwpx_tag(tag: &str) -> Option<Self> {
        match tag.trim().to_ascii_lowercase().as_str() {
            "btn" | "button" | "pushbutton" => Some(Self::Button),
            "checkbtn" | "checkbox" => Some(Self::CheckBox),
            "radiobtn" | "radiobutton" => Some(Self::RadioButton),
            "combobox" => Some(Self::ComboBox),
            "listbox" => Some(Self::ListBox),
            "edit" | "editbox" => Some(Self::Edit),
            "scrollbar" => Some(Self::ScrollBar),
            _ => None,
        }
    }

    pub const fn to_hwpx_tag(self) -> &'static str {
        match self {
            Self::Button => "btn",
            Self::CheckBox => "checkBtn",
            Self::RadioButton => "radioBtn",
            Self::ComboBox => "comboBox",
            Self::ListBox => "listBox",
            Self::Edit => "edit",
            Self::ScrollBar => "scrollBar",
        }
    }
}

/// Tri-state checkbox/radio selection state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CheckState {
    #[default]
    Unchecked,
    Checked,
    Indeterminate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormBackStyle {
    Transparent,
    #[default]
    Opaque,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FormBorderType {
    None,
    Single,
    #[default]
    Sunken,
    Raised,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ScrollBarOrientation {
    #[default]
    Vertical,
    Horizontal,
}

/// Classic Hancom form control (`form` / `FORM_OBJECT` `0x5B` / `<hp:btn|checkBtn|radioBtn|comboBox|listBox|edit|scrollBar>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormObject {
    pub kind: FormControlKind,
    pub name: String,
    pub caption: String,
    pub text: String,
    pub value: String,
    pub check_state: CheckState,
    pub enabled: bool,
    pub draw_frame: bool,
    pub back_style: FormBackStyle,
    pub border_type: FormBorderType,
    pub fore_color: ColorRef,
    pub back_color: ColorRef,
    pub follow_context: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_shape_id: Option<u16>,
    /// Options list for `ComboBox` and `ListBox`.
    #[serde(default)]
    pub items: Vec<String>,
    /// Selected indices for `ComboBox` / `ListBox`.
    #[serde(default)]
    pub selected_indices: Vec<usize>,
    /// `Edit` control options.
    pub multiline: bool,
    pub password: bool,
    pub read_only: bool,
    /// `ScrollBar` properties.
    pub scroll_orientation: ScrollBarOrientation,
    pub scroll_min: i32,
    pub scroll_max: i32,
    pub scroll_value: i32,
    pub scroll_page_step: i32,
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for FormObject {
    fn default() -> Self {
        Self {
            kind: FormControlKind::Button,
            name: String::new(),
            caption: String::new(),
            text: String::new(),
            value: String::new(),
            check_state: CheckState::Unchecked,
            enabled: true,
            draw_frame: true,
            back_style: FormBackStyle::Opaque,
            border_type: FormBorderType::Sunken,
            fore_color: ColorRef::BLACK,
            back_color: ColorRef::WHITE,
            follow_context: true,
            char_shape_id: None,
            items: Vec::new(),
            selected_indices: Vec::new(),
            multiline: false,
            password: false,
            read_only: false,
            scroll_orientation: ScrollBarOrientation::Vertical,
            scroll_min: 0,
            scroll_max: 100,
            scroll_value: 0,
            scroll_page_step: 10,
            properties: BTreeMap::new(),
            raw_data: None,
        }
    }
}

/// Video control source type (`Local` embedded binary vs `Web` URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum VideoType {
    #[default]
    Local,
    Web,
}

/// Embedded or web video control (`vid ` / `VIDEO_DATA` `0x62` / `<hp:video>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct VideoObject {
    pub video_type: VideoType,
    pub bin_data_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poster_bin_data_id: Option<u16>,
    pub width: HwpUnit,
    pub height: HwpUnit,
}

/// Picture crop rectangle in original image units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CropInfo {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureEffectShadow {
    pub style: u32,
    pub alpha: f32,
    pub radius: f32,
    pub direction: f32,
    pub distance: f32,
    pub color: ColorRef,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureEffectGlow {
    pub alpha: f32,
    pub radius: f32,
    pub color: ColorRef,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureEffectSoftEdge {
    pub radius: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureEffectReflection {
    pub radius: f32,
    pub direction: f32,
    pub distance: f32,
    pub start_alpha: f32,
    pub end_alpha: f32,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PictureEffects {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<PictureEffectShadow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glow: Option<PictureEffectGlow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_edge: Option<PictureEffectSoftEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflection: Option<PictureEffectReflection>,
}

/// Complete lossless `Picture` (`$pic` / `SHAPE_COMPONENT_PICTURE` `0x55` / `<hp:pic>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RichPictureObject {
    pub border_edge: RichBorderEdge,
    pub border_opacity: u8,
    /// Interleaved corner coordinates `[TL, TR, BR, BL]`.
    pub corners: [(i32, i32); 4],
    pub crop: CropInfo,
    pub inner_margin: Margins,
    pub bin_data_id: u16,
    pub brightness: i8,
    pub contrast: i8,
    pub effect: ImageEffect,
    pub transparency: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_path: Option<String>,
    pub effects: PictureEffects,
    pub img_dim: (u32, u32),
    pub reverse: bool,
    pub alt_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_extra: Vec<u8>,
}

/// Equation inline presentation mode (`Line` vs `Char`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum EquationLineMode {
    #[default]
    Char,
    Line,
}

/// Complete lossless `Equation` (`eqed` / `EQEDIT` `0x58` / `<hp:equation>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichEquationObject {
    pub script: String,
    pub base_size: HwpUnit,
    pub color: ColorRef,
    /// Baseline percentage (Hancom default `85`).
    pub baseline: i16,
    /// Equation version string (Hancom default `"Equation Version 60"`).
    pub version: String,
    /// Equation font name (Hancom default `"HYhwpEQ"`).
    pub font_name: String,
    pub line_mode: EquationLineMode,
    pub properties: u32,
}

impl Default for RichEquationObject {
    fn default() -> Self {
        Self {
            script: String::new(),
            base_size: HwpUnit::from_pt(11.0),
            color: ColorRef::BLACK,
            baseline: 85,
            version: "Equation Version 60".to_string(),
            font_name: "HYhwpEQ".to_string(),
            line_mode: EquationLineMode::Char,
            properties: 0,
        }
    }
}

/// Full 13-variant chart taxonomy (superset of legacy `ChartKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RichChartKind {
    #[default]
    Column,
    Bar,
    Line,
    Pie,
    Doughnut,
    Area,
    Scatter,
    Bubble,
    Radar,
    Stock,
    Surface,
    Combo,
    Unknown,
}

/// Complete lossless `Chart` (`CHART_DATA` `0x5F` / `<hp:chart chartIDRef>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RichChartObject {
    pub chart_type: RichChartKind,
    pub title: String,
    pub show_legend: bool,
    pub categories: Vec<String>,
    pub series: Vec<ChartSeries>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart_id_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_chart_xml_or_bin: Option<Vec<u8>>,
}

/// Complete geometry payload union for all drawing objects, media, and interactive controls.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DrawingGeometry {
    Line(LineShape),
    Rect(RectShape),
    Ellipse(EllipseShape),
    Arc(ArcShape),
    Polygon(PolygonShape),
    Curve(CurveShape),
    ConnectLine(ConnectLineShape),
    Container(ContainerShape),
    TextArt(TextArtShape),
    Ole(OleObject),
    Form(FormObject),
    Video(VideoObject),
    Picture(RichPictureObject),
    Equation(RichEquationObject),
    Chart(RichChartObject),
    Unknown(Vec<u8>),
}

impl Default for DrawingGeometry {
    fn default() -> Self {
        Self::Rect(RectShape::default())
    }
}

/// Complete lossless drawing/object node pairing `CommonObjAttr`, `ShapeComponentAttr`, and `DrawingGeometry`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RichShapeObject {
    pub common: CommonObjAttr,
    pub component: ShapeComponentAttr,
    pub geometry: DrawingGeometry,
}

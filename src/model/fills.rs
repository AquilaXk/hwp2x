//! Complete Border, Diagonal, and Fill Brush Intermediate Representation.
//!
//! Covers all 18 Hancom border line styles, diagonal/anti-diagonal cell lines,
//! 3D/shadow flags, solid/hatch/gradient/image fills (including all 15+ image fill
//! modes, watermark presets, and per-fill alpha bytes).

use crate::model::docinfo::{BorderEdge, BorderFill, BorderLineKind};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

/// Complete 18-variant Hancom border/stroke line style catalog (`0..=17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BorderLineStyle {
    #[default]
    None = 0,
    Solid = 1,
    Dash = 2,
    Dot = 3,
    DashDot = 4,
    DashDotDot = 5,
    LongDash = 6,
    CircleDot = 7,
    DoubleSlim = 8,
    SlimThick = 9,
    ThickSlim = 10,
    SlimThickSlim = 11,
    Wave = 12,
    DoubleWave = 13,
    Thick3D = 14,
    Thick3DReverse = 15,
    Slim3D = 16,
    Slim3DReverse = 17,
}

impl BorderLineStyle {
    /// Decode HWP 5.0 wire byte (`0..=17`). Unknown values fail closed to `None`.
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            0 => Self::None,
            1 => Self::Solid,
            2 => Self::Dash,
            3 => Self::Dot,
            4 => Self::DashDot,
            5 => Self::DashDotDot,
            6 => Self::LongDash,
            7 => Self::CircleDot,
            8 => Self::DoubleSlim,
            9 => Self::SlimThick,
            10 => Self::ThickSlim,
            11 => Self::SlimThickSlim,
            12 => Self::Wave,
            13 => Self::DoubleWave,
            14 => Self::Thick3D,
            15 => Self::Thick3DReverse,
            16 => Self::Slim3D,
            17 => Self::Slim3DReverse,
            _ => Self::None,
        }
    }

    /// Encode to HWP 5.0 wire byte (`0..=17`).
    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    /// Parse HWPX / HML border line type literal, accepting Hancom aliases
    /// (`SLIM_THICK` / `THIN_THICK`, `DOUBLEWAVE` / `DOUBLE_WAVE`, etc.).
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "NONE" | "NO_LINE" => Self::None,
            "SOLID" => Self::Solid,
            "DASH" => Self::Dash,
            "DOT" => Self::Dot,
            "DASH_DOT" => Self::DashDot,
            "DASH_DOT_DOT" => Self::DashDotDot,
            "LONG_DASH" => Self::LongDash,
            "CIRCLE" | "CIRCLE_DOT" => Self::CircleDot,
            "DOUBLE_SLIM" => Self::DoubleSlim,
            "SLIM_THICK" | "THIN_THICK" => Self::SlimThick,
            "THICK_SLIM" | "THICK_THIN" => Self::ThickSlim,
            "SLIM_THICK_SLIM" | "THIN_THICK_THIN" => Self::SlimThickSlim,
            "WAVE" => Self::Wave,
            "DOUBLE_WAVE" | "DOUBLEWAVE" => Self::DoubleWave,
            "THICK_3D" | "THICK3D" => Self::Thick3D,
            "THICK_3D_REVERSE_LIGHTING" | "THICK_3D_REVERSE" => Self::Thick3DReverse,
            "SLIM_3D" | "SLIM3D" => Self::Slim3D,
            "SLIM_3D_REVERSE_LIGHTING" | "SLIM_3D_REVERSE" => Self::Slim3DReverse,
            _ => Self::None,
        }
    }

    /// Canonical HWPX `type` attribute name.
    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Solid => "SOLID",
            Self::Dash => "DASH",
            Self::Dot => "DOT",
            Self::DashDot => "DASH_DOT",
            Self::DashDotDot => "DASH_DOT_DOT",
            Self::LongDash => "LONG_DASH",
            Self::CircleDot => "CIRCLE",
            Self::DoubleSlim => "DOUBLE_SLIM",
            Self::SlimThick => "SLIM_THICK",
            Self::ThickSlim => "THICK_SLIM",
            Self::SlimThickSlim => "SLIM_THICK_SLIM",
            Self::Wave => "WAVE",
            Self::DoubleWave => "DOUBLE_WAVE",
            Self::Thick3D => "THICK_3D",
            Self::Thick3DReverse => "THICK_3D_REVERSE_LIGHTING",
            Self::Slim3D => "SLIM_3D",
            Self::Slim3DReverse => "SLIM_3D_REVERSE_LIGHTING",
        }
    }

    /// Fail-closed Hancom whitelist for active strikeout line shapes (`1..=12`, excludes `None` and `3D`).
    pub const fn is_valid_strikeout(self) -> bool {
        let raw = self.to_hwp5();
        raw >= 1 && raw <= 12
    }

    /// Fail-closed Hancom whitelist for center underline shapes (`1..=12`).
    pub const fn is_valid_center_underline(self) -> bool {
        let raw = self.to_hwp5();
        raw >= 1 && raw <= 12
    }

    /// Downcast to the 12-variant legacy `BorderLineKind` for existing renderer/serializer callers.
    pub const fn to_legacy_kind(self) -> BorderLineKind {
        match self {
            Self::None => BorderLineKind::None,
            Self::Solid
            | Self::Wave
            | Self::Thick3D
            | Self::Thick3DReverse
            | Self::Slim3D
            | Self::Slim3DReverse => BorderLineKind::Solid,
            Self::Dash => BorderLineKind::Dash,
            Self::Dot => BorderLineKind::Dot,
            Self::DashDot => BorderLineKind::DashDot,
            Self::DashDotDot => BorderLineKind::DashDotDot,
            Self::LongDash => BorderLineKind::LongDash,
            Self::CircleDot => BorderLineKind::CircleDot,
            Self::DoubleSlim | Self::DoubleWave => BorderLineKind::DoubleSlim,
            Self::SlimThick => BorderLineKind::SlimThick,
            Self::ThickSlim => BorderLineKind::ThickSlim,
            Self::SlimThickSlim => BorderLineKind::SlimThickSlim,
        }
    }

    /// Promote from legacy `BorderLineKind`.
    pub const fn from_legacy_kind(kind: BorderLineKind) -> Self {
        match kind {
            BorderLineKind::None => Self::None,
            BorderLineKind::Solid => Self::Solid,
            BorderLineKind::Dash => Self::Dash,
            BorderLineKind::Dot => Self::Dot,
            BorderLineKind::DashDot => Self::DashDot,
            BorderLineKind::DashDotDot => Self::DashDotDot,
            BorderLineKind::LongDash => Self::LongDash,
            BorderLineKind::CircleDot => Self::CircleDot,
            BorderLineKind::DoubleSlim => Self::DoubleSlim,
            BorderLineKind::SlimThick => Self::SlimThick,
            BorderLineKind::ThickSlim => Self::ThickSlim,
            BorderLineKind::SlimThickSlim => Self::SlimThickSlim,
        }
    }

    /// Convert HWP 5.0 1-byte standard border width index (`0..=15`) to `HwpUnit`.
    pub fn width_from_hwp5_index(index: u8) -> HwpUnit {
        const MM_PRESETS: [f64; 16] = [
            0.1, 0.12, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6, 0.7, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0,
        ];
        let mm = MM_PRESETS.get(index as usize).copied().unwrap_or(0.12);
        HwpUnit::from_mm(mm)
    }

    /// Map a border thickness in `HwpUnit` to the nearest HWP 5.0 width index (`0..=15`).
    pub fn width_to_hwp5_index(width: HwpUnit) -> u8 {
        const MM_PRESETS: [f64; 16] = [
            0.1, 0.12, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6, 0.7, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0,
        ];
        let target_mm = width.to_mm().max(0.0);
        let mut best_idx = 1u8;
        let mut best_diff = f64::MAX;
        for (i, &preset) in MM_PRESETS.iter().enumerate() {
            let diff = (preset - target_mm).abs();
            if diff < best_diff {
                best_diff = diff;
                best_idx = i as u8;
            }
        }
        best_idx
    }
}

impl From<BorderLineKind> for BorderLineStyle {
    fn from(kind: BorderLineKind) -> Self {
        Self::from_legacy_kind(kind)
    }
}

/// Rich border edge supporting all 18 `BorderLineStyle` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichBorderEdge {
    pub style: BorderLineStyle,
    pub width: HwpUnit,
    pub color: ColorRef,
}

impl Default for RichBorderEdge {
    fn default() -> Self {
        Self {
            style: BorderLineStyle::None,
            width: HwpUnit::from_mm(0.12),
            color: ColorRef::BLACK,
        }
    }
}

impl RichBorderEdge {
    pub fn solid(width: HwpUnit, color: ColorRef) -> Self {
        Self {
            style: BorderLineStyle::Solid,
            width,
            color,
        }
    }

    pub const fn to_legacy_edge(self) -> BorderEdge {
        BorderEdge {
            kind: self.style.to_legacy_kind(),
            width: self.width,
            color: self.color,
        }
    }
}

impl From<BorderEdge> for RichBorderEdge {
    fn from(edge: BorderEdge) -> Self {
        Self {
            style: BorderLineStyle::from_legacy_kind(edge.kind),
            width: edge.width,
            color: edge.color,
        }
    }
}

/// Diagonal cell line shape kind (for `slash` and `backslash` attributes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum DiagonalShape {
    #[default]
    None = 0,
    /// Single diagonal corner-to-corner (or center-line when `CenterLine` is set).
    Slash = 2,
    /// Diagonal + line to bottom edge (`LeftTopToBottomEdge`).
    LeftTopToBottomEdge = 3,
    /// Diagonal + line to right edge (`LeftTopToRightEdge`).
    LeftTopToRightEdge = 6,
    /// Fan diagonal to both right and bottom edges (`LeftTopToBothEdges`).
    LeftTopToBothEdges = 7,
    /// Center-only line (horizontal or vertical cross-through).
    CenterLine = 1,
}

impl DiagonalShape {
    /// Decode 3-bit HWP5 slash/backslash field (`0..=7`).
    pub const fn from_hwp5_bits(bits: u8) -> Self {
        match bits & 0x07 {
            0 => Self::None,
            1 => Self::CenterLine,
            2 => Self::Slash,
            3 => Self::LeftTopToBottomEdge,
            6 => Self::LeftTopToRightEdge,
            7 => Self::LeftTopToBothEdges,
            _ => Self::Slash,
        }
    }

    /// Encode to 3-bit HWP5 slash/backslash field (`0..=7`).
    pub const fn to_hwp5_bits(self) -> u8 {
        self as u8
    }

    /// Parse HWPX `<hh:slash type="...">` / `<hh:backSlash type="...">` value.
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "NONE" => Self::None,
            "CENTER" => Self::Slash,
            "CENTER_BELOW" => Self::LeftTopToBottomEdge,
            "CENTER_ABOVE" => Self::LeftTopToRightEdge,
            "ALL" => Self::LeftTopToBothEdges,
            "CENTER_LINE" => Self::CenterLine,
            _ => Self::None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Slash => "CENTER",
            Self::LeftTopToBottomEdge => "CENTER_BELOW",
            Self::LeftTopToRightEdge => "CENTER_ABOVE",
            Self::LeftTopToBothEdges => "ALL",
            Self::CenterLine => "CENTER_LINE",
        }
    }
}

/// Specification for one diagonal axis (`slash` or `backslash`) on a `BorderFill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DiagonalSpec {
    pub shape: DiagonalShape,
    /// Whether the diagonal line bends/crooks (`Crooked` flag).
    pub crooked: bool,
    /// Whether the diagonal is inverted/counter-oriented (`isCounter` flag).
    pub is_counter: bool,
}

impl DiagonalSpec {
    pub const fn is_active(&self) -> bool {
        !matches!(self.shape, DiagonalShape::None)
    }
}

/// Center-line crossing mode for a `BorderFill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CenterLineKind {
    #[default]
    None,
    Vertical,
    Horizontal,
    Cross,
}

impl CenterLineKind {
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "VERTICAL" => Self::Vertical,
            "HORIZONTAL" => Self::Horizontal,
            "CROSS" => Self::Cross,
            _ => Self::None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Vertical => "VERTICAL",
            Self::Horizontal => "HORIZONTAL",
            Self::Cross => "CROSS",
        }
    }
}

/// Six Hancom vector hatch pattern styles (0-indexed `0..=5`; `-1` on HWP5 wire means `None`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum HatchStyle {
    Horizontal = 0,
    Vertical = 1,
    BackSlash = 2,
    Slash = 3,
    Cross = 4,
    CrossDiagonal = 5,
}

impl HatchStyle {
    /// Decode HWP 5.0 signed `i32` hatch pattern (`-1` = `None`, `0..=5` = valid hatch).
    pub const fn from_hwp5_i32(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Horizontal),
            1 => Some(Self::Vertical),
            2 => Some(Self::BackSlash),
            3 => Some(Self::Slash),
            4 => Some(Self::Cross),
            5 => Some(Self::CrossDiagonal),
            _ => None,
        }
    }

    /// Encode optional hatch style to HWP 5.0 signed `i32` (`None` -> `-1`).
    pub const fn to_hwp5_i32(style: Option<Self>) -> i32 {
        match style {
            None => -1,
            Some(s) => s as i32,
        }
    }

    /// Parse HWPX/HML `hatchStyle` attribute string.
    pub fn from_hwpx_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_uppercase().as_str() {
            "HORIZONTAL" => Some(Self::Horizontal),
            "VERTICAL" => Some(Self::Vertical),
            "BACK_SLASH" | "BACKSLASH" => Some(Self::BackSlash),
            "SLASH" => Some(Self::Slash),
            "CROSS" => Some(Self::Cross),
            "CROSS_DIAGONAL" | "CROSSDIAGONAL" => Some(Self::CrossDiagonal),
            _ => None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Horizontal => "HORIZONTAL",
            Self::Vertical => "VERTICAL",
            Self::BackSlash => "BACK_SLASH",
            Self::Slash => "SLASH",
            Self::Cross => "CROSS",
            Self::CrossDiagonal => "CROSS_DIAGONAL",
        }
    }
}

/// Four Hancom gradient fill geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum GradientKind {
    #[default]
    Linear = 1,
    Radial = 2,
    Conical = 3,
    Square = 4,
}

impl GradientKind {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            1 => Self::Linear,
            2 => Self::Radial,
            3 => Self::Conical,
            4 => Self::Square,
            _ => Self::Linear,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "LINEAR" | "STRIPE" => Self::Linear,
            "RADIAL" | "CIRCLE" => Self::Radial,
            "CONICAL" | "CONE" => Self::Conical,
            "SQUARE" | "RECTANGLE" => Self::Square,
            _ => Self::Linear,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Linear => "LINEAR",
            Self::Radial => "RADIAL",
            Self::Conical => "CONICAL",
            Self::Square => "SQUARE",
        }
    }
}

/// Multi-stop gradient fill specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GradientFill {
    pub kind: GradientKind,
    /// Angle in degrees (`0..=360`).
    pub angle_deg: i16,
    /// Horizontal center percentage (`0..=100`).
    pub center_x: i16,
    /// Vertical center percentage (`0..=100`).
    pub center_y: i16,
    /// Discrete quantization step count (`255` = smooth).
    pub step: u16,
    /// Blur / smear intensity (`0..=100`).
    pub blur: u16,
    /// Midpoint bias percentage (`0..=100`, default `50`).
    pub step_center: u8,
    /// Gradient stop colors.
    pub colors: Vec<ColorRef>,
    /// Stop positions (`0..=100` for intermediate stops; empty for uniform 2-stop).
    pub positions: Vec<i32>,
    /// HWP5 per-fill alpha byte (`0` = unset/opaque, `1..=254` = `alpha/255.0`).
    pub alpha: u8,
}

impl Default for GradientFill {
    fn default() -> Self {
        Self {
            kind: GradientKind::Linear,
            angle_deg: 0,
            center_x: 50,
            center_y: 50,
            step: 255,
            blur: 0,
            step_center: 50,
            colors: vec![ColorRef::WHITE, ColorRef::BLACK],
            positions: Vec::new(),
            alpha: 0,
        }
    }
}

/// Complete Hancom image fill tiling, scaling, and 9-point anchor modes (all 15+ modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ImageFillMode {
    #[default]
    TileAll = 0,
    TileHorzTop = 1,
    TileHorzBottom = 2,
    TileVertLeft = 3,
    TileVertRight = 4,
    Total = 5,
    Center = 6,
    CenterTop = 7,
    CenterBottom = 8,
    LeftCenter = 9,
    LeftTop = 10,
    LeftBottom = 11,
    RightCenter = 12,
    RightTop = 13,
    RightBottom = 14,
    Zoom = 15,
    None = 16,
    CenterZoom = 17,
}

impl ImageFillMode {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            0 => Self::TileAll,
            1 => Self::TileHorzTop,
            2 => Self::TileHorzBottom,
            3 => Self::TileVertLeft,
            4 => Self::TileVertRight,
            5 => Self::Total,
            6 => Self::Center,
            7 => Self::CenterTop,
            8 => Self::CenterBottom,
            9 => Self::LeftCenter,
            10 => Self::LeftTop,
            11 => Self::LeftBottom,
            12 => Self::RightCenter,
            13 => Self::RightTop,
            14 => Self::RightBottom,
            15 => Self::Zoom,
            16 => Self::None,
            17 => Self::CenterZoom,
            _ => Self::Total,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "TILE" | "TILE_ALL" => Self::TileAll,
            "TILE_HORZ_TOP" => Self::TileHorzTop,
            "TILE_HORZ_BOTTOM" => Self::TileHorzBottom,
            "TILE_VERT_LEFT" => Self::TileVertLeft,
            "TILE_VERT_RIGHT" => Self::TileVertRight,
            "TOTAL" => Self::Total,
            "CENTER" => Self::Center,
            "CENTER_TOP" => Self::CenterTop,
            "CENTER_BOTTOM" => Self::CenterBottom,
            "LEFT_CENTER" => Self::LeftCenter,
            "LEFT_TOP" => Self::LeftTop,
            "LEFT_BOTTOM" => Self::LeftBottom,
            "RIGHT_CENTER" => Self::RightCenter,
            "RIGHT_TOP" => Self::RightTop,
            "RIGHT_BOTTOM" => Self::RightBottom,
            "ZOOM" => Self::Zoom,
            "NONE" => Self::None,
            "CENTER_ZOOM" => Self::CenterZoom,
            _ => Self::Total,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::TileAll => "TILE",
            Self::TileHorzTop => "TILE_HORZ_TOP",
            Self::TileHorzBottom => "TILE_HORZ_BOTTOM",
            Self::TileVertLeft => "TILE_VERT_LEFT",
            Self::TileVertRight => "TILE_VERT_RIGHT",
            Self::Total => "TOTAL",
            Self::Center => "CENTER",
            Self::CenterTop => "CENTER_TOP",
            Self::CenterBottom => "CENTER_BOTTOM",
            Self::LeftCenter => "LEFT_CENTER",
            Self::LeftTop => "LEFT_TOP",
            Self::LeftBottom => "LEFT_BOTTOM",
            Self::RightCenter => "RIGHT_CENTER",
            Self::RightTop => "RIGHT_TOP",
            Self::RightBottom => "RIGHT_BOTTOM",
            Self::Zoom => "ZOOM",
            Self::None => "NONE",
            Self::CenterZoom => "CENTER_ZOOM",
        }
    }
}

/// Image color/tone filter effect on pictures and image fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ImageEffect {
    #[default]
    RealPic = 0,
    GrayScale = 1,
    BlackWhite = 2,
    Pattern8x8 = 3,
}

impl ImageEffect {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            0 => Self::RealPic,
            1 => Self::GrayScale,
            2 => Self::BlackWhite,
            3 => Self::Pattern8x8,
            _ => Self::RealPic,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "GRAY_SCALE" | "GRAYSCALE" => Self::GrayScale,
            "BLACK_WHITE" | "BLACKWHITE" => Self::BlackWhite,
            "PATTERN8X8" => Self::Pattern8x8,
            _ => Self::RealPic,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::RealPic => "REAL_PIC",
            Self::GrayScale => "GRAY_SCALE",
            Self::BlackWhite => "BLACK_WHITE",
            Self::Pattern8x8 => "PATTERN8X8",
        }
    }
}

/// Image fill brush with tiling/anchor mode, brightness/contrast, effect, and alpha.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ImageFill {
    pub mode: ImageFillMode,
    /// Brightness adjustment (`-100..=100`).
    pub brightness: i8,
    /// Contrast adjustment (`-100..=100`).
    pub contrast: i8,
    pub effect: ImageEffect,
    /// 1-based index into `DocInfo.bin_data`.
    pub bin_data_id: u16,
    /// Per-fill alpha byte (`0` = unset/opaque, `1..=254` = `alpha/255.0`).
    pub alpha: u8,
}

impl ImageFill {
    /// Construct a standard Hancom watermark preset (`RealPic`, brightness +70, contrast -50).
    pub fn watermark(bin_data_id: u16, mode: ImageFillMode) -> Self {
        Self {
            mode,
            brightness: 70,
            contrast: -50,
            effect: ImageEffect::RealPic,
            bin_data_id,
            alpha: 0,
        }
    }

    /// Detect Hancom's canonical watermark tone curve (`RealPic`, brightness ~+70, contrast ~-50).
    pub const fn is_watermark_preset(&self) -> bool {
        matches!(self.effect, ImageEffect::RealPic) && self.brightness >= 60 && self.contrast <= -40
    }
}

/// Solid color fill with optional vector hatch overlay.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SolidFill {
    pub background_color: Option<ColorRef>,
    pub pattern_color: Option<ColorRef>,
    pub hatch_style: Option<HatchStyle>,
    /// Per-fill alpha byte (`0` = unset/opaque, `1..=254` = `alpha/255.0`).
    pub alpha: u8,
}

/// Unified fill brush supporting solid/hatch, gradient, image, or HWP5 composite multi-bit fills.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum FillBrush {
    #[default]
    None,
    Solid(SolidFill),
    Gradient(GradientFill),
    Image(ImageFill),
    /// Preserves HWP 5.0 records where multiple fill type bits (`Solid | Image | Gradient`) are active simultaneously.
    Composite {
        solid: Option<SolidFill>,
        gradient: Option<GradientFill>,
        image: Option<ImageFill>,
    },
}

/// Spec alias for `FillBrush`.
pub type FillSpec = FillBrush;

impl FillBrush {
    pub const FLAG_SOLID: u32 = 0x01;
    pub const FLAG_IMAGE: u32 = 0x02;
    pub const FLAG_GRADIENT: u32 = 0x04;

    /// Convert HWP5 per-fill alpha byte (`0` = unset/opaque, `1..=254` = `alpha/255.0`, `255` = opaque).
    pub fn alpha_byte_to_opacity(alpha: u8) -> f32 {
        if alpha == 0 || alpha == 255 {
            1.0
        } else {
            f32::from(alpha) / 255.0
        }
    }

    /// HWP 5.0 32-bit fill type bitmask (`bit 0 = Solid`, `bit 1 = Image`, `bit 2 = Gradient`).
    pub fn hwp5_type_mask(&self) -> u32 {
        match self {
            Self::None => 0,
            Self::Solid(_) => Self::FLAG_SOLID,
            Self::Image(_) => Self::FLAG_IMAGE,
            Self::Gradient(_) => Self::FLAG_GRADIENT,
            Self::Composite {
                solid,
                gradient,
                image,
            } => {
                let mut mask = 0u32;
                if solid.is_some() {
                    mask |= Self::FLAG_SOLID;
                }
                if image.is_some() {
                    mask |= Self::FLAG_IMAGE;
                }
                if gradient.is_some() {
                    mask |= Self::FLAG_GRADIENT;
                }
                mask
            }
        }
    }

    /// Number of enabled fill bits (determines how many trailing undocumented alpha bytes exist in HWP 5.0).
    pub fn enabled_fill_count(&self) -> usize {
        self.hwp5_type_mask().count_ones() as usize
    }

    /// Extract solid background color if present.
    pub fn primary_background_color(&self) -> Option<ColorRef> {
        match self {
            Self::Solid(s) => s.background_color,
            Self::Composite { solid: Some(s), .. } => s.background_color,
            _ => None,
        }
    }
}

/// Complete lossless Hancom `BorderFill` record (`0x14` / `<hh:borderFill>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RichBorderFill {
    pub id: u16,
    /// Raw HWP 5.0 16-bit attribute word preserved for lossless round-trip.
    pub attr: u16,
    pub three_d: bool,
    pub shadow: bool,
    pub slash_diagonal: DiagonalSpec,
    pub backslash_diagonal: DiagonalSpec,
    pub center_line: CenterLineKind,
    /// HWP 5.0 `attr` bit 10 (`breakCellSeparateLine`): reuse `diagonal_edge` as internal split-border line.
    pub break_cell_separate_line: bool,
    pub left: RichBorderEdge,
    pub right: RichBorderEdge,
    pub top: RichBorderEdge,
    pub bottom: RichBorderEdge,
    /// Diagonal stroke (or internal split-border stroke when `break_cell_separate_line` is set).
    pub diagonal_edge: RichBorderEdge,
    pub fill: FillBrush,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl RichBorderFill {
    pub const ATTR_THREE_D: u16 = 1 << 0;
    pub const ATTR_SHADOW: u16 = 1 << 1;
    pub const ATTR_SLASH_SHIFT: u16 = 2;
    pub const ATTR_BACKSLASH_SHIFT: u16 = 5;
    pub const ATTR_SLASH_CROOKED: u16 = 1 << 8;
    pub const ATTR_BACKSLASH_CROOKED: u16 = 1 << 9;
    pub const ATTR_BREAK_CELL_SEPARATE_LINE: u16 = 1 << 10;
    pub const ATTR_SLASH_IS_COUNTER: u16 = 1 << 11;
    pub const ATTR_BACKSLASH_IS_COUNTER: u16 = 1 << 12;
    pub const ATTR_CENTER_LINE: u16 = 1 << 13;

    /// Decode HWP 5.0 `BORDER_FILL` 16-bit attribute bitfield into structured fields.
    pub fn apply_hwp5_attr(&mut self, attr: u16) {
        self.attr = attr;
        self.three_d = (attr & Self::ATTR_THREE_D) != 0;
        self.shadow = (attr & Self::ATTR_SHADOW) != 0;
        let slash_bits = ((attr >> Self::ATTR_SLASH_SHIFT) & 0x07) as u8;
        let backslash_bits = ((attr >> Self::ATTR_BACKSLASH_SHIFT) & 0x07) as u8;
        self.slash_diagonal = DiagonalSpec {
            shape: DiagonalShape::from_hwp5_bits(slash_bits),
            crooked: (attr & Self::ATTR_SLASH_CROOKED) != 0,
            is_counter: (attr & Self::ATTR_SLASH_IS_COUNTER) != 0,
        };
        self.backslash_diagonal = DiagonalSpec {
            shape: DiagonalShape::from_hwp5_bits(backslash_bits),
            crooked: (attr & Self::ATTR_BACKSLASH_CROOKED) != 0,
            is_counter: (attr & Self::ATTR_BACKSLASH_IS_COUNTER) != 0,
        };
        self.break_cell_separate_line = (attr & Self::ATTR_BREAK_CELL_SEPARATE_LINE) != 0;
        if (attr & Self::ATTR_CENTER_LINE) != 0 {
            self.center_line = CenterLineKind::Cross;
        }
    }

    /// Encode structured fields back into the HWP 5.0 `BORDER_FILL` 16-bit attribute bitfield.
    pub fn encode_hwp5_attr(&self) -> u16 {
        let mut attr = 0u16;
        if self.three_d {
            attr |= Self::ATTR_THREE_D;
        }
        if self.shadow {
            attr |= Self::ATTR_SHADOW;
        }
        attr |=
            u16::from(self.slash_diagonal.shape.to_hwp5_bits() & 0x07) << Self::ATTR_SLASH_SHIFT;
        attr |= u16::from(self.backslash_diagonal.shape.to_hwp5_bits() & 0x07)
            << Self::ATTR_BACKSLASH_SHIFT;
        if self.slash_diagonal.crooked {
            attr |= Self::ATTR_SLASH_CROOKED;
        }
        if self.backslash_diagonal.crooked {
            attr |= Self::ATTR_BACKSLASH_CROOKED;
        }
        if self.break_cell_separate_line {
            attr |= Self::ATTR_BREAK_CELL_SEPARATE_LINE;
        }
        if self.slash_diagonal.is_counter {
            attr |= Self::ATTR_SLASH_IS_COUNTER;
        }
        if self.backslash_diagonal.is_counter {
            attr |= Self::ATTR_BACKSLASH_IS_COUNTER;
        }
        if !matches!(self.center_line, CenterLineKind::None) {
            attr |= Self::ATTR_CENTER_LINE;
        }
        attr
    }

    /// Downcast to legacy `BorderFill`.
    pub fn to_legacy(&self) -> BorderFill {
        BorderFill {
            id: self.id,
            left: self.left.to_legacy_edge(),
            right: self.right.to_legacy_edge(),
            top: self.top.to_legacy_edge(),
            bottom: self.bottom.to_legacy_edge(),
            background_color: self.fill.primary_background_color(),
        }
    }
}

impl From<&BorderFill> for RichBorderFill {
    fn from(bf: &BorderFill) -> Self {
        let fill = match bf.background_color {
            Some(bg) => FillBrush::Solid(SolidFill {
                background_color: Some(bg),
                pattern_color: None,
                hatch_style: None,
                alpha: 0,
            }),
            None => FillBrush::None,
        };
        Self {
            id: bf.id,
            left: RichBorderEdge::from(bf.left),
            right: RichBorderEdge::from(bf.right),
            top: RichBorderEdge::from(bf.top),
            bottom: RichBorderEdge::from(bf.bottom),
            fill,
            ..Self::default()
        }
    }
}

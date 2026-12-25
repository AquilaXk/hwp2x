//! Shared Windows GDI graphics state, 2D affine transforms, mapping modes,
//! clipping, object definitions, stock objects, and GDI charset text decoding.
//!
//! Clean-room implementation based on public `[MS-WMF]` and `[MS-EMF]` specifications.

use crate::model::BorderLineKind;
use crate::paint::{HatchStyle, PathCmd};
use crate::units::ColorRef;

/// Maximum depth for the GDI `SaveDC`/`RestoreDC` stack.
pub const MAX_DC_STACK_DEPTH: usize = 256;

/// 2D affine transformation matrix following Windows GDI `XFORM` row-vector conventions:
/// `x' = x * m11 + y * m21 + dx`
/// `y' = x * m12 + y * m22 + dy`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix2D {
    pub m11: f64,
    pub m12: f64,
    pub m21: f64,
    pub m22: f64,
    pub dx: f64,
    pub dy: f64,
}

impl Default for Matrix2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Matrix2D {
    pub const IDENTITY: Self = Self {
        m11: 1.0,
        m12: 0.0,
        m21: 0.0,
        m22: 1.0,
        dx: 0.0,
        dy: 0.0,
    };

    #[inline]
    pub const fn new(m11: f64, m12: f64, m21: f64, m22: f64, dx: f64, dy: f64) -> Self {
        Self {
            m11,
            m12,
            m21,
            m22,
            dx,
            dy,
        }
    }

    #[inline]
    pub fn from_xform(m11: f32, m12: f32, m21: f32, m22: f32, dx: f32, dy: f32) -> Option<Self> {
        let m = Self::new(
            f64::from(m11),
            f64::from(m12),
            f64::from(m21),
            f64::from(m22),
            f64::from(dx),
            f64::from(dy),
        );
        m.is_finite().then_some(m)
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.m11.is_finite()
            && self.m12.is_finite()
            && self.m21.is_finite()
            && self.m22.is_finite()
            && self.dx.is_finite()
            && self.dy.is_finite()
    }

    #[inline]
    pub fn is_identity(self) -> bool {
        (self.m11 - 1.0).abs() < 1e-9
            && self.m12.abs() < 1e-9
            && self.m21.abs() < 1e-9
            && (self.m22 - 1.0).abs() < 1e-9
            && self.dx.abs() < 1e-9
            && self.dy.abs() < 1e-9
    }

    #[inline]
    pub const fn translate(dx: f64, dy: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, dx, dy)
    }

    #[inline]
    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self::new(sx, 0.0, 0.0, sy, 0.0, 0.0)
    }

    #[inline]
    pub fn rotate_deg(angle_deg: f64) -> Self {
        let rad = angle_deg.to_radians();
        let (s, c) = rad.sin_cos();
        Self::new(c, s, -s, c, 0.0, 0.0)
    }

    /// Matrix multiplication `self * rhs` (apply `self` first, then `rhs`, in row-vector convention).
    /// Matches GDI `MWT_RIGHTMULTIPLY` when `self` is the existing world transform and `rhs` is the new transform.
    #[inline]
    pub fn multiply(self, rhs: Self) -> Self {
        Self {
            m11: self.m11 * rhs.m11 + self.m12 * rhs.m21,
            m12: self.m11 * rhs.m12 + self.m12 * rhs.m22,
            m21: self.m21 * rhs.m11 + self.m22 * rhs.m21,
            m22: self.m21 * rhs.m12 + self.m22 * rhs.m22,
            dx: self.dx * rhs.m11 + self.dy * rhs.m21 + rhs.dx,
            dy: self.dx * rhs.m12 + self.dy * rhs.m22 + rhs.dy,
        }
    }

    /// GDI `MWT_LEFTMULTIPLY`: `lhs * self` (new transform applied before existing world transform).
    #[inline]
    pub fn left_multiply(self, lhs: Self) -> Self {
        lhs.multiply(self)
    }

    /// GDI `MWT_RIGHTMULTIPLY`: `self * rhs` (new transform applied after existing world transform).
    #[inline]
    pub fn right_multiply(self, rhs: Self) -> Self {
        self.multiply(rhs)
    }

    #[inline]
    pub fn determinant(self) -> f64 {
        self.m11 * self.m22 - self.m12 * self.m21
    }

    pub fn invert(self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let m11 = self.m22 * inv;
        let m12 = -self.m12 * inv;
        let m21 = -self.m21 * inv;
        let m22 = self.m11 * inv;
        let dx = -(self.dx * m11 + self.dy * m21);
        let dy = -(self.dx * m12 + self.dy * m22);
        let out = Self::new(m11, m12, m21, m22, dx, dy);
        out.is_finite().then_some(out)
    }

    #[inline]
    pub fn transform_point(self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.m11 + y * self.m21 + self.dx,
            x * self.m12 + y * self.m22 + self.dy,
        )
    }

    #[inline]
    pub fn transform_vec(self, x: f64, y: f64) -> (f64, f64) {
        (x * self.m11 + y * self.m21, x * self.m12 + y * self.m22)
    }

    /// Compute the axis-aligned bounding box of a transformed rectangle `(x0, y0, x1, y1)`.
    pub fn transform_rect_bounds(self, x0: f64, y0: f64, x1: f64, y1: f64) -> (f64, f64, f64, f64) {
        let corners = [
            self.transform_point(x0, y0),
            self.transform_point(x1, y0),
            self.transform_point(x1, y1),
            self.transform_point(x0, y1),
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (px, py) in corners {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
        (min_x, min_y, max_x, max_y)
    }

    /// Approximate isotropic scale factor (geometric mean of column vector lengths).
    #[inline]
    pub fn scale_factor(self) -> f64 {
        let sx = (self.m11 * self.m11 + self.m12 * self.m12).sqrt();
        let sy = (self.m21 * self.m21 + self.m22 * self.m22).sqrt();
        (sx * sy).sqrt()
    }

    /// Rotation angle in degrees of the transformed +X axis.
    #[inline]
    pub fn rotation_deg(self) -> f64 {
        self.m12.atan2(self.m11).to_degrees()
    }

    /// Solve the 2D affine matrix mapping source rect `(sx, sy, sw, sh)` to a destination
    /// parallelogram defined by three points: `[top_left, top_right, bottom_left]`.
    pub fn solve_parallelogram(
        sx: f64,
        sy: f64,
        sw: f64,
        sh: f64,
        p0: (f64, f64),
        p1: (f64, f64),
        p2: (f64, f64),
    ) -> Option<Self> {
        if sw.abs() < 1e-9 || sh.abs() < 1e-9 {
            return None;
        }
        let m11 = (p1.0 - p0.0) / sw;
        let m12 = (p1.1 - p0.1) / sw;
        let m21 = (p2.0 - p0.0) / sh;
        let m22 = (p2.1 - p0.1) / sh;
        let dx = p0.0 - sx * m11 - sy * m21;
        let dy = p0.1 - sx * m12 - sy * m22;
        let m = Self::new(m11, m12, m21, m22, dx, dy);
        m.is_finite().then_some(m)
    }
}

/// All 8 Windows GDI mapping modes (`[MS-WMF]` 2.1.1.16 / `[MS-EMF]` 2.1.21).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MapMode {
    #[default]
    Text = 1,
    LoMetric = 2,
    HiMetric = 3,
    LoEnglish = 4,
    HiEnglish = 5,
    Twips = 6,
    Isotropic = 7,
    Anisotropic = 8,
}

impl MapMode {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Text),
            2 => Some(Self::LoMetric),
            3 => Some(Self::HiMetric),
            4 => Some(Self::LoEnglish),
            5 => Some(Self::HiEnglish),
            6 => Some(Self::Twips),
            7 => Some(Self::Isotropic),
            8 => Some(Self::Anisotropic),
            _ => None,
        }
    }

    /// Returns true if the mapping mode has fixed Y-up mathematical orientation.
    pub const fn is_y_up(self) -> bool {
        matches!(
            self,
            Self::LoMetric | Self::HiMetric | Self::LoEnglish | Self::HiEnglish | Self::Twips
        )
    }

    /// Logical units per inch for fixed physical mapping modes.
    pub fn fixed_scale_to_px(self, dpi: f64) -> Option<(f64, f64)> {
        match self {
            Self::Text => Some((1.0, 1.0)),
            // 0.1 mm per unit, +Y up
            Self::LoMetric => Some((dpi / 254.0, -dpi / 254.0)),
            // 0.01 mm per unit, +Y up
            Self::HiMetric => Some((dpi / 2540.0, -dpi / 2540.0)),
            // 0.01 in per unit, +Y up
            Self::LoEnglish => Some((dpi / 100.0, -dpi / 100.0)),
            // 0.001 in per unit, +Y up
            Self::HiEnglish => Some((dpi / 1000.0, -dpi / 1000.0)),
            // 1/1440 in per unit, +Y up
            Self::Twips => Some((dpi / 1440.0, -dpi / 1440.0)),
            Self::Isotropic | Self::Anisotropic => None,
        }
    }
}

/// Polygon fill rule (`ALTERNATE` = EvenOdd, `WINDING` = NonZero).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PolyFillMode {
    #[default]
    Alternate = 1,
    Winding = 2,
}

impl PolyFillMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            2 => Self::Winding,
            _ => Self::Alternate,
        }
    }
}

/// Background fill mode (`TRANSPARENT` = 1, `OPAQUE` = 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BkMode {
    #[default]
    Transparent = 1,
    Opaque = 2,
}

impl BkMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            2 => Self::Opaque,
            _ => Self::Transparent,
        }
    }
}

/// Arc drawing sweep direction (`AD_COUNTERCLOCKWISE` = 1, `AD_CLOCKWISE` = 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArcDirection {
    #[default]
    CounterClockwise = 1,
    Clockwise = 2,
}

impl ArcDirection {
    pub fn from_u32(v: u32) -> Self {
        match v {
            2 => Self::Clockwise,
            _ => Self::CounterClockwise,
        }
    }
}

/// Binary Raster Operation (`ROP2`, 1..=16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rop2(pub u16);

impl Default for Rop2 {
    fn default() -> Self {
        Self::COPYPEN
    }
}

impl Rop2 {
    pub const BLACK: Self = Self(1);
    pub const NOTMERGEPEN: Self = Self(2);
    pub const MASKNOTPEN: Self = Self(3);
    pub const NOTCOPYPEN: Self = Self(4);
    pub const MASKPENNOT: Self = Self(5);
    pub const NOT: Self = Self(6);
    pub const XORPEN: Self = Self(7);
    pub const NOTMASKPEN: Self = Self(8);
    pub const MASKPEN: Self = Self(9);
    pub const NOTXORPEN: Self = Self(10);
    pub const NOP: Self = Self(11);
    pub const MERGENOTPEN: Self = Self(12);
    pub const COPYPEN: Self = Self(13);
    pub const MERGEPENNOT: Self = Self(14);
    pub const MERGEPEN: Self = Self(15);
    pub const WHITE: Self = Self(16);

    /// Resolve effective pen color for simple vector ROP2 modes. Returns `None` for `R2_NOP`.
    pub fn resolve_color(self, pen: ColorRef) -> Option<ColorRef> {
        match self.0 {
            1 => Some(ColorRef::BLACK),
            4 => Some(ColorRef::rgb(255 - pen.r, 255 - pen.g, 255 - pen.b)),
            11 => None, // R2_NOP
            16 => Some(ColorRef::WHITE),
            _ => Some(pen),
        }
    }
}

/// Text alignment flags (`TA_*`). Default is strictly `0x0000` (`TA_LEFT | TA_TOP | TA_NOUPDATECP`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextAlign(pub u32);

impl TextAlign {
    pub const NOUPDATECP: u32 = 0x0000;
    pub const UPDATECP: u32 = 0x0001;
    pub const LEFT: u32 = 0x0000;
    pub const RIGHT: u32 = 0x0002;
    pub const CENTER: u32 = 0x0006;
    pub const TOP: u32 = 0x0000;
    pub const BOTTOM: u32 = 0x0008;
    pub const BASELINE: u32 = 0x0018;
    pub const RTLREADING: u32 = 0x0100;

    #[inline]
    pub const fn update_cp(self) -> bool {
        (self.0 & Self::UPDATECP) != 0
    }

    #[inline]
    pub const fn horiz_mode(self) -> u32 {
        self.0 & 0x0006
    }

    #[inline]
    pub const fn vert_mode(self) -> u32 {
        self.0 & 0x0018
    }

    #[inline]
    pub const fn is_center(self) -> bool {
        self.horiz_mode() == Self::CENTER
    }

    #[inline]
    pub const fn is_right(self) -> bool {
        self.horiz_mode() == Self::RIGHT
    }

    #[inline]
    pub const fn is_baseline(self) -> bool {
        self.vert_mode() == Self::BASELINE
    }

    #[inline]
    pub const fn is_bottom(self) -> bool {
        self.vert_mode() == Self::BOTTOM
    }
}

/// Pen stroke end-cap style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Round,
    Square,
    Flat,
}

/// Pen stroke corner join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Round,
    Bevel,
    Miter,
}

/// Resolved GDI Pen object.
#[derive(Debug, Clone, PartialEq)]
pub struct GdiPen {
    pub style: BorderLineKind,
    pub is_geometric: bool,
    pub is_null: bool,
    pub width: f64,
    pub color: ColorRef,
    pub dash_array: Vec<f64>,
    pub end_cap: LineCap,
    pub line_join: LineJoin,
    pub use_dc_color: bool,
}

impl Default for GdiPen {
    fn default() -> Self {
        Self::black_solid()
    }
}

impl GdiPen {
    pub fn black_solid() -> Self {
        Self {
            style: BorderLineKind::Solid,
            is_geometric: false,
            is_null: false,
            width: 1.0,
            color: ColorRef::BLACK,
            dash_array: Vec::new(),
            end_cap: LineCap::Round,
            line_join: LineJoin::Round,
            use_dc_color: false,
        }
    }

    pub fn white_solid() -> Self {
        Self {
            color: ColorRef::WHITE,
            ..Self::black_solid()
        }
    }

    pub fn null() -> Self {
        Self {
            style: BorderLineKind::None,
            is_null: true,
            width: 0.0,
            ..Self::black_solid()
        }
    }

    pub fn dc_pen() -> Self {
        Self {
            use_dc_color: true,
            ..Self::black_solid()
        }
    }

    /// Construct a pen from GDI `PenStyle` flags (shared by WMF `CreatePenIndirect`,
    /// EMF `CreatePen`, and EMF `ExtCreatePen`).
    pub fn from_gdi_style(
        style_raw: u32,
        width: f64,
        color: ColorRef,
        custom_dashes: Vec<f64>,
    ) -> Self {
        let line_style = style_raw & 0x0000_000F;
        let endcap_bits = style_raw & 0x0000_0F00;
        let join_bits = style_raw & 0x0000_F000;
        let type_bits = style_raw & 0x000F_0000;

        let is_geometric = type_bits == 0x0001_0000;
        let is_null = line_style == 5;

        let style = match line_style {
            1 => BorderLineKind::Dash,
            2 => BorderLineKind::Dot,
            3 => BorderLineKind::DashDot,
            4 => BorderLineKind::DashDotDot,
            5 => BorderLineKind::None,
            7 => BorderLineKind::Dash, // PS_USERSTYLE
            8 => BorderLineKind::Dot,  // PS_ALTERNATE
            _ => BorderLineKind::Solid,
        };

        let end_cap = match endcap_bits {
            0x0000_0100 => LineCap::Square,
            0x0000_0200 => LineCap::Flat,
            _ => LineCap::Round,
        };

        let line_join = match join_bits {
            0x0000_1000 => LineJoin::Bevel,
            0x0000_2000 => LineJoin::Miter,
            _ => LineJoin::Round,
        };

        let dash_array = if !custom_dashes.is_empty() {
            custom_dashes
        } else {
            match line_style {
                1 => vec![6.0, 3.0],
                2 => vec![2.0, 2.0],
                3 => vec![6.0, 2.0, 2.0, 2.0],
                4 => vec![6.0, 2.0, 2.0, 2.0, 2.0, 2.0],
                8 => vec![1.0, 1.0],
                _ => Vec::new(),
            }
        };

        Self {
            style,
            is_geometric,
            is_null,
            width: width.max(0.0),
            color,
            dash_array,
            end_cap,
            line_join,
            use_dc_color: false,
        }
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        !self.is_null && self.style != BorderLineKind::None
    }
}

/// Decoded RGBA bitmap tile for pattern brushes and DIB raster blits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Resolved GDI Brush object.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum GdiBrush {
    Solid(ColorRef),
    #[default]
    Null,
    Hatched {
        style: HatchStyle,
        color: ColorRef,
    },
    Pattern {
        bitmap: RgbaBitmap,
    },
    DcColor,
}

impl GdiBrush {
    pub fn hatch_from_u32(v: u32) -> HatchStyle {
        match v {
            0 => HatchStyle::Horizontal,    // HS_HORIZONTAL
            1 => HatchStyle::Vertical,      // HS_VERTICAL
            2 => HatchStyle::BackSlash,     // HS_FDIAGONAL (\)
            3 => HatchStyle::Slash,         // HS_BDIAGONAL (/)
            4 => HatchStyle::Cross,         // HS_CROSS
            5 => HatchStyle::CrossDiagonal, // HS_DIAGCROSS
            _ => HatchStyle::Horizontal,
        }
    }

    pub fn from_log_brush(style: u32, color: ColorRef, hatch: u32) -> Self {
        match style {
            0 => Self::Solid(color), // BS_SOLID
            1 => Self::Null,         // BS_NULL / BS_HOLLOW
            2 => Self::Hatched {
                style: Self::hatch_from_u32(hatch),
                color,
            }, // BS_HATCHED
            _ => Self::Solid(color),
        }
    }
}

/// Windows GDI Font Character Set (`lfCharSet`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GdiCharset {
    #[default]
    Ansi,
    Default,
    Symbol,
    ShiftJis,
    Hangul,
    Johab,
    Gb2312,
    Big5,
    Greek,
    Turkish,
    Hebrew,
    Arabic,
    Baltic,
    Cyrillic,
    Thai,
    EastEurope,
    Oem,
}

impl GdiCharset {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Ansi,
            1 => Self::Default,
            2 => Self::Symbol,
            128 => Self::ShiftJis,
            129 => Self::Hangul,
            130 => Self::Johab,
            134 => Self::Gb2312,
            136 => Self::Big5,
            161 => Self::Greek,
            162 => Self::Turkish,
            177 => Self::Hebrew,
            178 => Self::Arabic,
            186 => Self::Baltic,
            204 => Self::Cyrillic,
            222 => Self::Thai,
            238 => Self::EastEurope,
            255 => Self::Oem,
            _ => Self::Default,
        }
    }
}

/// Resolved GDI Font object (`LogFontA` / `LogFontW`).
#[derive(Debug, Clone, PartialEq)]
pub struct GdiFont {
    pub height: i32,
    pub width: i32,
    pub escapement_tenths: i32,
    pub orientation_tenths: i32,
    pub weight: i32,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub charset: GdiCharset,
    pub face_name: String,
}

impl Default for GdiFont {
    fn default() -> Self {
        Self {
            height: -12,
            width: 0,
            escapement_tenths: 0,
            orientation_tenths: 0,
            weight: 400,
            italic: false,
            underline: false,
            strikeout: false,
            charset: GdiCharset::Default,
            face_name: "sans-serif".to_string(),
        }
    }
}

impl GdiFont {
    #[inline]
    pub fn is_bold(&self) -> bool {
        self.weight >= 700
    }

    /// Approximate character cell height in logical units.
    #[inline]
    pub fn logical_size(&self) -> f64 {
        let h = self.height.unsigned_abs() as f64;
        if h < 1.0 { 12.0 } else { h }
    }

    /// Rotation angle in degrees (GDI escapement is CCW in tenths of a degree; screen CSS/SVG CW is negated).
    #[inline]
    pub fn rotation_cw_deg(&self) -> f64 {
        -(f64::from(self.escapement_tenths) / 10.0)
    }
}

/// GDI Region represented by its bounding box and scanline rectangles.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GdiRegion {
    pub bounds: (f64, f64, f64, f64),
    pub rects: Vec<(f64, f64, f64, f64)>,
}

impl GdiRegion {
    pub fn from_rect(l: f64, t: f64, r: f64, b: f64) -> Self {
        let (x0, x1) = if l <= r { (l, r) } else { (r, l) };
        let (y0, y1) = if t <= b { (t, b) } else { (b, t) };
        Self {
            bounds: (x0, y0, x1, y1),
            rects: vec![(x0, y0, x1, y1)],
        }
    }

    pub fn from_rects(rects: Vec<(f64, f64, f64, f64)>) -> Self {
        if rects.is_empty() {
            return Self::default();
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &(l, t, r, b) in &rects {
            min_x = min_x.min(l.min(r));
            min_y = min_y.min(t.min(b));
            max_x = max_x.max(l.max(r));
            max_y = max_y.max(t.max(b));
        }
        Self {
            bounds: (min_x, min_y, max_x, max_y),
            rects,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
            || (self.bounds.2 - self.bounds.0).abs() < 1e-9
            || (self.bounds.3 - self.bounds.1).abs() < 1e-9
    }

    pub fn offset(&mut self, dx: f64, dy: f64) {
        self.bounds = (
            self.bounds.0 + dx,
            self.bounds.1 + dy,
            self.bounds.2 + dx,
            self.bounds.3 + dy,
        );
        for r in &mut self.rects {
            r.0 += dx;
            r.1 += dy;
            r.2 += dx;
            r.3 += dy;
        }
    }
}

/// GDI Logical Palette.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GdiPalette {
    pub entries: Vec<ColorRef>,
}

/// GDI Region combine modes (`RGN_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionCombineMode {
    And = 1,
    Or = 2,
    Xor = 3,
    Diff = 4,
    Copy = 5,
}

impl RegionCombineMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::And,
            2 => Self::Or,
            3 => Self::Xor,
            4 => Self::Diff,
            _ => Self::Copy,
        }
    }
}

/// Active clipping state stored in device/output coordinates.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GdiClipState {
    /// Active axis-aligned clip rectangle `(x, y, width, height)` in output coordinates.
    pub rect: Option<(f64, f64, f64, f64)>,
    /// Excluded rectangles subtracted from the clip region (`ExcludeClipRect`).
    pub excluded_rects: Vec<(f64, f64, f64, f64)>,
    /// Optional non-rectangular clip path in output coordinates.
    pub clip_path: Option<(Vec<PathCmd>, PolyFillMode)>,
}

impl GdiClipState {
    pub fn reset(&mut self) {
        self.rect = None;
        self.excluded_rects.clear();
        self.clip_path = None;
    }

    pub fn is_active(&self) -> bool {
        self.rect.is_some() || self.clip_path.is_some() || !self.excluded_rects.is_empty()
    }

    pub fn intersect_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let x0 = x.min(x + w);
        let y0 = y.min(y + h);
        let x1 = x.max(x + w);
        let y1 = y.max(y + h);
        self.rect = match self.rect {
            Some((cx, cy, cw, ch)) => {
                let nx0 = cx.max(x0);
                let ny0 = cy.max(y0);
                let nx1 = (cx + cw).min(x1);
                let ny1 = (cy + ch).min(y1);
                Some((nx0, ny0, (nx1 - nx0).max(0.0), (ny1 - ny0).max(0.0)))
            }
            None => Some((x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))),
        };
    }

    pub fn set_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let x0 = x.min(x + w);
        let y0 = y.min(y + h);
        let x1 = x.max(x + w);
        let y1 = y.max(y + h);
        self.rect = Some((x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)));
        self.excluded_rects.clear();
        self.clip_path = None;
    }

    pub fn exclude_rect(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let x0 = x.min(x + w);
        let y0 = y.min(y + h);
        let x1 = x.max(x + w);
        let y1 = y.max(y + h);
        if (x1 - x0) > 1e-6 && (y1 - y0) > 1e-6 {
            self.excluded_rects.push((x0, y0, x1 - x0, y1 - y0));
        }
    }

    pub fn offset(&mut self, dx: f64, dy: f64) {
        if let Some((x, y, _, _)) = &mut self.rect {
            *x += dx;
            *y += dy;
        }
        for (x, y, _, _) in &mut self.excluded_rects {
            *x += dx;
            *y += dy;
        }
        if let Some((cmds, _)) = &mut self.clip_path {
            for cmd in cmds {
                match cmd {
                    PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => {
                        *x += dx;
                        *y += dy;
                    }
                    PathCmd::QuadTo { x1, y1, x, y } => {
                        *x1 += dx;
                        *y1 += dy;
                        *x += dx;
                        *y += dy;
                    }
                    PathCmd::CurveTo {
                        x1,
                        y1,
                        x2,
                        y2,
                        x,
                        y,
                    } => {
                        *x1 += dx;
                        *y1 += dy;
                        *x2 += dx;
                        *y2 += dy;
                        *x += dx;
                        *y += dy;
                    }
                    PathCmd::Close => {}
                }
            }
        }
    }

    pub fn combine_path(
        &mut self,
        cmds: Vec<PathCmd>,
        fill_mode: PolyFillMode,
        mode: RegionCombineMode,
    ) {
        match mode {
            RegionCombineMode::Copy => {
                self.rect = path_bounding_box(&cmds);
                self.excluded_rects.clear();
                self.clip_path = Some((cmds, fill_mode));
            }
            RegionCombineMode::And => {
                if let Some((x, y, w, h)) = path_bounding_box(&cmds) {
                    self.intersect_rect(x, y, w, h);
                }
                self.clip_path = Some((cmds, fill_mode));
            }
            RegionCombineMode::Or => {
                if let Some((x, y, w, h)) = path_bounding_box(&cmds) {
                    self.rect = match self.rect {
                        Some((cx, cy, cw, ch)) => {
                            let x0 = cx.min(x);
                            let y0 = cy.min(y);
                            let x1 = (cx + cw).max(x + w);
                            let y1 = (cy + ch).max(y + h);
                            Some((x0, y0, x1 - x0, y1 - y0))
                        }
                        None => Some((x, y, w, h)),
                    };
                }
                if let Some((existing, _)) = &mut self.clip_path {
                    existing.extend(cmds);
                } else {
                    self.clip_path = Some((cmds, fill_mode));
                }
            }
            RegionCombineMode::Diff | RegionCombineMode::Xor => {
                if let Some((x, y, w, h)) = path_bounding_box(&cmds) {
                    self.exclude_rect(x, y, w, h);
                }
            }
        }
    }
}

/// Compute the axis-aligned bounding box `(x, y, width, height)` of a list of `PathCmd`s.
pub fn path_bounding_box(cmds: &[PathCmd]) -> Option<(f64, f64, f64, f64)> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    let mut acc = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    };
    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => acc(x, y),
            PathCmd::QuadTo { x1, y1, x, y } => {
                acc(x1, y1);
                acc(x, y);
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                acc(x1, y1);
                acc(x2, y2);
                acc(x, y);
            }
            PathCmd::Close => {}
        }
    }
    any.then_some((
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    ))
}

/// Full GDI Device Context state shared by WMF and EMF playback engines.
#[derive(Debug, Clone)]
pub struct GdiDcState {
    pub map_mode: MapMode,
    pub window_org: (f64, f64),
    pub window_ext: (f64, f64),
    pub viewport_org: (f64, f64),
    pub viewport_ext: (f64, f64),
    pub has_window_ext: bool,
    pub has_viewport_ext: bool,
    pub world_xform: Matrix2D,

    pub pen: GdiPen,
    pub brush: GdiBrush,
    pub font: GdiFont,
    pub palette: GdiPalette,
    pub clip: GdiClipState,

    pub bk_mode: BkMode,
    pub bk_color: ColorRef,
    pub text_color: ColorRef,
    pub dc_brush_color: ColorRef,
    pub dc_pen_color: ColorRef,

    pub text_align: TextAlign,
    pub text_char_extra: f64,
    pub text_break_extra: f64,
    pub text_break_count: i32,

    pub poly_fill_mode: PolyFillMode,
    pub rop2: Rop2,
    pub stretch_blt_mode: u32,
    pub rel_abs_mode: u32,
    pub layout_rtl: bool,
    pub miter_limit: f64,
    pub arc_direction: ArcDirection,
    pub brush_origin: (f64, f64),

    pub current_pos: (f64, f64),
}

impl Default for GdiDcState {
    fn default() -> Self {
        Self {
            map_mode: MapMode::Text,
            window_org: (0.0, 0.0),
            window_ext: (1.0, 1.0),
            viewport_org: (0.0, 0.0),
            viewport_ext: (1.0, 1.0),
            has_window_ext: false,
            has_viewport_ext: false,
            world_xform: Matrix2D::IDENTITY,
            pen: GdiPen::black_solid(),
            brush: GdiBrush::Null,
            font: GdiFont::default(),
            palette: GdiPalette::default(),
            clip: GdiClipState::default(),
            bk_mode: BkMode::Transparent,
            bk_color: ColorRef::WHITE,
            text_color: ColorRef::BLACK,
            dc_brush_color: ColorRef::WHITE,
            dc_pen_color: ColorRef::BLACK,
            // Strictly TA_LEFT | TA_TOP | TA_NOUPDATECP (0x0000) per GDI contract!
            text_align: TextAlign::default(),
            text_char_extra: 0.0,
            text_break_extra: 0.0,
            text_break_count: 0,
            poly_fill_mode: PolyFillMode::Alternate,
            rop2: Rop2::COPYPEN,
            stretch_blt_mode: 1,
            rel_abs_mode: 1,
            layout_rtl: false,
            miter_limit: 10.0,
            arc_direction: ArcDirection::CounterClockwise,
            brush_origin: (0.0, 0.0),
            current_pos: (0.0, 0.0),
        }
    }
}

impl GdiDcState {
    /// Update mapping mode (`SetMapMode`). For fixed physical modes, resets logical-to-device
    /// ratios unless overridden in `MM_ISOTROPIC` / `MM_ANISOTROPIC`.
    pub fn set_map_mode(&mut self, mode: MapMode) {
        self.map_mode = mode;
        match mode {
            MapMode::Text => {
                if !self.has_window_ext {
                    self.window_ext = (1.0, 1.0);
                }
                if !self.has_viewport_ext {
                    self.viewport_ext = (1.0, 1.0);
                }
            }
            MapMode::LoMetric => {
                self.window_ext = (254.0, 254.0);
                self.viewport_ext = (96.0, -96.0);
            }
            MapMode::HiMetric => {
                self.window_ext = (2540.0, 2540.0);
                self.viewport_ext = (96.0, -96.0);
            }
            MapMode::LoEnglish => {
                self.window_ext = (100.0, 100.0);
                self.viewport_ext = (96.0, -96.0);
            }
            MapMode::HiEnglish => {
                self.window_ext = (1000.0, 1000.0);
                self.viewport_ext = (96.0, -96.0);
            }
            MapMode::Twips => {
                self.window_ext = (1440.0, 1440.0);
                self.viewport_ext = (96.0, -96.0);
            }
            MapMode::Isotropic | MapMode::Anisotropic => {}
        }
    }

    pub fn scale_window_ext(&mut self, x_num: f64, x_denom: f64, y_num: f64, y_denom: f64) {
        if x_denom.abs() > 1e-9 && x_num.abs() > 1e-9 {
            self.window_ext.0 = self.window_ext.0 * x_num / x_denom;
            self.has_window_ext = true;
        }
        if y_denom.abs() > 1e-9 && y_num.abs() > 1e-9 {
            self.window_ext.1 = self.window_ext.1 * y_num / y_denom;
            self.has_window_ext = true;
        }
    }

    pub fn scale_viewport_ext(&mut self, x_num: f64, x_denom: f64, y_num: f64, y_denom: f64) {
        if x_denom.abs() > 1e-9 && x_num.abs() > 1e-9 {
            self.viewport_ext.0 = self.viewport_ext.0 * x_num / x_denom;
            self.has_viewport_ext = true;
        }
        if y_denom.abs() > 1e-9 && y_num.abs() > 1e-9 {
            self.viewport_ext.1 = self.viewport_ext.1 * y_num / y_denom;
            self.has_viewport_ext = true;
        }
    }

    /// Compute the effective `(vp_ext_x / win_ext_x, vp_ext_y / win_ext_y)` respecting `MM_ISOTROPIC`.
    pub fn page_scale(&self) -> (f64, f64) {
        let wx = if self.window_ext.0.abs() > 1e-9 {
            self.window_ext.0
        } else {
            1.0
        };
        let wy = if self.window_ext.1.abs() > 1e-9 {
            self.window_ext.1
        } else {
            1.0
        };
        let mut sx = self.viewport_ext.0 / wx;
        let mut sy = self.viewport_ext.1 / wy;
        if self.map_mode == MapMode::Isotropic {
            let m = sx.abs().min(sy.abs());
            sx = m.copysign(sx);
            sy = m.copysign(sy);
        }
        (sx, sy)
    }

    /// Combined Page-to-Device matrix (World -> Window/Viewport -> Device).
    pub fn logical_to_device_matrix(&self) -> Matrix2D {
        let (sx, sy) = self.page_scale();
        let page = Matrix2D::new(
            sx,
            0.0,
            0.0,
            sy,
            self.viewport_org.0 - self.window_org.0 * sx,
            self.viewport_org.1 - self.window_org.1 * sy,
        );
        self.world_xform.multiply(page)
    }

    /// Resolve active pen color (accounting for `DC_PEN` and `ROP2`).
    pub fn resolved_pen_color(&self) -> Option<ColorRef> {
        if !self.pen.is_visible() {
            return None;
        }
        let base = if self.pen.use_dc_color {
            self.dc_pen_color
        } else {
            self.pen.color
        };
        self.rop2.resolve_color(base)
    }

    /// Resolve active brush (expanding `DcColor` to `Solid(dc_brush_color)`).
    pub fn resolved_brush(&self) -> GdiBrush {
        match &self.brush {
            GdiBrush::DcColor => GdiBrush::Solid(self.dc_brush_color),
            other => other.clone(),
        }
    }
}

/// Save/Restore DC stack supporting both negative relative and positive 1-based absolute levels.
#[derive(Debug, Clone, Default)]
pub struct GdiDcStack {
    stack: Vec<GdiDcState>,
}

impl GdiDcStack {
    pub fn new() -> Self {
        Self { stack: Vec::new() }
    }

    pub fn save(&mut self, dc: &GdiDcState) {
        if self.stack.len() < MAX_DC_STACK_DEPTH {
            self.stack.push(dc.clone());
        }
    }

    pub fn restore(&mut self, n_saved: i32, dc: &mut GdiDcState) -> bool {
        if self.stack.is_empty() || n_saved == 0 {
            return false;
        }
        if n_saved < 0 {
            let steps = n_saved.unsigned_abs() as usize;
            if steps > self.stack.len() {
                return false;
            }
            let target_idx = self.stack.len() - steps;
            let restored = self.stack[target_idx].clone();
            self.stack.truncate(target_idx);
            *dc = restored;
            true
        } else {
            let level = n_saved as usize;
            if level > self.stack.len() {
                return false;
            }
            let target_idx = level - 1;
            let restored = self.stack[target_idx].clone();
            self.stack.truncate(target_idx);
            *dc = restored;
            true
        }
    }

    #[inline]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }
}

/// Stock GDI object handles (`handle & 0x8000_0000 != 0`).
#[derive(Debug, Clone)]
pub enum StockObject {
    Brush(GdiBrush),
    Pen(GdiPen),
    Font(GdiFont),
    Palette(GdiPalette),
}

pub const STOCK_OBJECT_MASK: u32 = 0x8000_0000;

/// Resolve Windows GDI stock object handles `0x8000_0000..=0x8000_0013`.
pub fn resolve_stock_object(handle: u32) -> Option<StockObject> {
    if (handle & STOCK_OBJECT_MASK) == 0 {
        return None;
    }
    match handle & 0x7FFF_FFFF {
        0 => Some(StockObject::Brush(GdiBrush::Solid(ColorRef::WHITE))), // WHITE_BRUSH
        1 => Some(StockObject::Brush(GdiBrush::Solid(ColorRef::rgb(
            192, 192, 192,
        )))), // LTGRAY_BRUSH
        2 => Some(StockObject::Brush(GdiBrush::Solid(ColorRef::rgb(
            128, 128, 128,
        )))), // GRAY_BRUSH
        3 => Some(StockObject::Brush(GdiBrush::Solid(ColorRef::rgb(
            64, 64, 64,
        )))), // DKGRAY_BRUSH
        4 => Some(StockObject::Brush(GdiBrush::Solid(ColorRef::BLACK))), // BLACK_BRUSH
        5 => Some(StockObject::Brush(GdiBrush::Null)), // NULL_BRUSH / HOLLOW_BRUSH
        6 => Some(StockObject::Pen(GdiPen::white_solid())), // WHITE_PEN
        7 => Some(StockObject::Pen(GdiPen::black_solid())), // BLACK_PEN
        8 => Some(StockObject::Pen(GdiPen::null())),   // NULL_PEN
        10 => Some(StockObject::Font(GdiFont {
            face_name: "monospace".to_string(),
            charset: GdiCharset::Oem,
            ..GdiFont::default()
        })), // OEM_FIXED_FONT
        11 => Some(StockObject::Font(GdiFont {
            face_name: "monospace".to_string(),
            charset: GdiCharset::Ansi,
            ..GdiFont::default()
        })), // ANSI_FIXED_FONT
        12 | 13 | 14 | 17 => Some(StockObject::Font(GdiFont {
            face_name: "sans-serif".to_string(),
            charset: GdiCharset::Ansi,
            ..GdiFont::default()
        })), // ANSI_VAR / SYSTEM / DEVICE_DEFAULT / DEFAULT_GUI_FONT
        15 => Some(StockObject::Palette(GdiPalette::default())), // DEFAULT_PALETTE
        16 => Some(StockObject::Font(GdiFont {
            face_name: "monospace".to_string(),
            charset: GdiCharset::Ansi,
            ..GdiFont::default()
        })), // SYSTEM_FIXED_FONT
        18 => Some(StockObject::Brush(GdiBrush::DcColor)), // DC_BRUSH
        19 => Some(StockObject::Pen(GdiPen::dc_pen())), // DC_PEN
        _ => None,
    }
}

/// Decode a UTF-16LE byte slice into a Rust `String`, trimming trailing NUL terminators if `trim_nul`.
pub fn decode_utf16le(bytes: &[u8], trim_nul: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for chunk in bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*chunk);
        if trim_nul && u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

/// Decode GDI single/multi-byte text using the selected font's `GdiCharset`.
pub fn decode_gdi_bytes(bytes: &[u8], charset: GdiCharset) -> String {
    // Strip trailing NULs
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let slice = &bytes[..end];
    if slice.is_empty() {
        return String::new();
    }

    match charset {
        GdiCharset::Ansi | GdiCharset::EastEurope | GdiCharset::Turkish | GdiCharset::Baltic => {
            decode_cp1252(slice)
        }
        GdiCharset::Symbol => decode_symbol(slice),
        GdiCharset::Greek => decode_cp1253_greek(slice),
        GdiCharset::Cyrillic => decode_cp1251_cyrillic(slice),
        GdiCharset::Oem => decode_cp437_oem(slice),
        GdiCharset::Johab => decode_johab(slice),
        GdiCharset::Hangul => decode_cp949_euckr(slice),
        GdiCharset::ShiftJis => decode_shift_jis(slice),
        GdiCharset::Gb2312 | GdiCharset::Big5 => decode_gbk_fallback(slice),
        GdiCharset::Default | GdiCharset::Hebrew | GdiCharset::Arabic | GdiCharset::Thai => {
            if let Ok(s) = std::str::from_utf8(slice) {
                s.to_string()
            } else if looks_like_euckr(slice) {
                decode_cp949_euckr(slice)
            } else {
                decode_cp1252(slice)
            }
        }
    }
}

fn decode_cp1252(bytes: &[u8]) -> String {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{FFFD}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{FFFD}',
        '\u{017D}', '\u{FFFD}', '\u{FFFD}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{FFFD}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if (0x80..=0x9F).contains(&b) {
            out.push(HIGH[(b - 0x80) as usize]);
        } else {
            out.push(char::from(b));
        }
    }
    out
}

fn decode_symbol(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0x22 => '\u{2200}', // ∀
            0x24 => '\u{2203}', // ∃
            0x27 => '\u{220B}', // ∋
            0x2A => '\u{2217}', // ∗
            0x2D => '\u{2212}', // −
            0x40 => '\u{2245}', // ≅
            0x41 => '\u{0391}', // Α
            0x42 => '\u{0392}', // Β
            0x43 => '\u{03A7}', // Χ
            0x44 => '\u{0394}', // Δ
            0x45 => '\u{0395}', // Ε
            0x46 => '\u{03A6}', // Φ
            0x47 => '\u{0393}', // Γ
            0x48 => '\u{0397}', // Η
            0x49 => '\u{0399}', // Ι
            0x4A => '\u{03D1}', // ϑ
            0x4B => '\u{039A}', // Κ
            0x4C => '\u{039B}', // Λ
            0x4D => '\u{039C}', // Μ
            0x4E => '\u{039D}', // Ν
            0x4F => '\u{039F}', // Ο
            0x50 => '\u{03A0}', // Π
            0x51 => '\u{0398}', // Θ
            0x52 => '\u{03A1}', // Ρ
            0x53 => '\u{03A3}', // Σ
            0x54 => '\u{03A4}', // Τ
            0x55 => '\u{03A5}', // Υ
            0x56 => '\u{03C2}', // ς
            0x57 => '\u{03A9}', // Ω
            0x58 => '\u{039E}', // Ξ
            0x59 => '\u{03A8}', // Ψ
            0x5A => '\u{0396}', // Ζ
            0x5C => '\u{2234}', // ∴
            0x5E => '\u{22A5}', // ⊥
            0x61 => '\u{03B1}', // α
            0x62 => '\u{03B2}', // β
            0x63 => '\u{03C7}', // χ
            0x64 => '\u{03B4}', // δ
            0x65 => '\u{03B5}', // ε
            0x66 => '\u{03C6}', // φ
            0x67 => '\u{03B3}', // γ
            0x68 => '\u{03B7}', // η
            0x69 => '\u{03B9}', // ι
            0x6A => '\u{03D5}', // ϕ
            0x6B => '\u{03BA}', // κ
            0x6C => '\u{03BB}', // λ
            0x6D => '\u{03BC}', // μ
            0x6E => '\u{03BD}', // ν
            0x6F => '\u{03BF}', // ο
            0x70 => '\u{03C0}', // π
            0x71 => '\u{03B8}', // θ
            0x72 => '\u{03C1}', // ρ
            0x73 => '\u{03C3}', // σ
            0x74 => '\u{03C4}', // τ
            0x75 => '\u{03C5}', // υ
            0x76 => '\u{03D6}', // ϖ
            0x77 => '\u{03C9}', // ω
            0x78 => '\u{03BE}', // ξ
            0x79 => '\u{03C8}', // ψ
            0x7A => '\u{03B6}', // ζ
            0x7E => '\u{223C}', // ∼
            0xA3 => '\u{2264}', // ≤
            0xA5 => '\u{221E}', // ∞
            0xAB => '\u{2194}', // ↔
            0xAC => '\u{2190}', // ←
            0xAD => '\u{2191}', // ↑
            0xAE => '\u{2192}', // →
            0xAF => '\u{2193}', // ↓
            0xB0 => '\u{00B0}', // °
            0xB1 => '\u{00B1}', // ±
            0xB3 => '\u{2265}', // ≥
            0xB4 => '\u{00D7}', // ×
            0xB5 => '\u{221D}', // ∝
            0xB6 => '\u{2202}', // ∂
            0xB7 => '\u{2022}', // •
            0xB8 => '\u{00F7}', // ÷
            0xB9 => '\u{2260}', // ≠
            0xBA => '\u{2261}', // ≡
            0xBB => '\u{2248}', // ≈
            0xBC => '\u{2026}', // …
            0xC4 => '\u{2297}', // ⊗
            0xC5 => '\u{2295}', // ⊕
            0xC6 => '\u{2205}', // ∅
            0xC7 => '\u{2229}', // ∩
            0xC8 => '\u{222A}', // ∪
            0xCE => '\u{2208}', // ∈
            0xCF => '\u{2209}', // ∉
            0xD0 => '\u{2220}', // ∠
            0xD1 => '\u{2207}', // ∇
            0xD5 => '\u{220F}', // ∏
            0xD6 => '\u{221A}', // √
            0xD7 => '\u{22C5}', // ⋅
            0xD8 => '\u{00AC}', // ¬
            0xD9 => '\u{2227}', // ∧
            0xDA => '\u{2228}', // ∨
            0xDB => '\u{21D4}', // ⇔
            0xDC => '\u{21D0}', // ⇐
            0xDE => '\u{21D2}', // ⇒
            0xE5 => '\u{2211}', // ∑
            0xF2 => '\u{222B}', // ∫
            _ => char::from(b),
        };
        out.push(ch);
    }
    out
}

fn decode_cp1253_greek(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0x00..=0x7F => char::from(b),
            0x80 => '\u{20AC}',
            0xA2 => '\u{0386}',
            0xB8 => '\u{0388}',
            0xB9 => '\u{0389}',
            0xBA => '\u{038A}',
            0xBC => '\u{038C}',
            0xBE => '\u{038E}',
            0xBF => '\u{038F}',
            0xC0 => '\u{0390}',
            0xC1..=0xD1 => char::from_u32(0x0391 + u32::from(b - 0xC1)).unwrap_or('\u{FFFD}'),
            0xD3..=0xD9 => char::from_u32(0x03A3 + u32::from(b - 0xD3)).unwrap_or('\u{FFFD}'),
            0xDA => '\u{03AA}',
            0xDB => '\u{03AB}',
            0xDC => '\u{03AC}',
            0xDD => '\u{03AD}',
            0xDE => '\u{03AE}',
            0xDF => '\u{03AF}',
            0xE0 => '\u{03B0}',
            0xE1..=0xF9 => char::from_u32(0x03B1 + u32::from(b - 0xE1)).unwrap_or('\u{FFFD}'),
            0xFA => '\u{03CA}',
            0xFB => '\u{03CB}',
            0xFC => '\u{03CC}',
            0xFD => '\u{03CD}',
            0xFE => '\u{03CE}',
            _ => char::from(b),
        };
        out.push(ch);
    }
    out
}

fn decode_cp1251_cyrillic(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0x00..=0x7F => char::from(b),
            0x80 => '\u{0402}',
            0x81 => '\u{0403}',
            0x88 => '\u{20AC}',
            0xA8 => '\u{0401}', // Ё
            0xB8 => '\u{0451}', // ё
            0xC0..=0xFF => char::from_u32(0x0410 + u32::from(b - 0xC0)).unwrap_or('\u{FFFD}'),
            _ => char::from(b),
        };
        out.push(ch);
    }
    out
}

fn decode_cp437_oem(bytes: &[u8]) -> String {
    const CP437_HIGH: [char; 128] = [
        '\u{00C7}', '\u{00FC}', '\u{00E9}', '\u{00E2}', '\u{00E4}', '\u{00E0}', '\u{00E5}',
        '\u{00E7}', '\u{00EA}', '\u{00EB}', '\u{00E8}', '\u{00EF}', '\u{00EE}', '\u{00EC}',
        '\u{00C4}', '\u{00C5}', '\u{00C9}', '\u{00E6}', '\u{00C6}', '\u{00F4}', '\u{00F6}',
        '\u{00F2}', '\u{00FB}', '\u{00F9}', '\u{00FF}', '\u{00D6}', '\u{00DC}', '\u{00A2}',
        '\u{00A3}', '\u{00A5}', '\u{20A7}', '\u{0192}', '\u{00E1}', '\u{00ED}', '\u{00F3}',
        '\u{00FA}', '\u{00F1}', '\u{00D1}', '\u{00AA}', '\u{00BA}', '\u{00BF}', '\u{2310}',
        '\u{00AC}', '\u{00BD}', '\u{00BC}', '\u{00A1}', '\u{00AB}', '\u{00BB}', '\u{2591}',
        '\u{2592}', '\u{2593}', '\u{2502}', '\u{2524}', '\u{2561}', '\u{2562}', '\u{2556}',
        '\u{2555}', '\u{2563}', '\u{2551}', '\u{2557}', '\u{255D}', '\u{255C}', '\u{255B}',
        '\u{2510}', '\u{2514}', '\u{2534}', '\u{252C}', '\u{251C}', '\u{2500}', '\u{253C}',
        '\u{255E}', '\u{255F}', '\u{255A}', '\u{2554}', '\u{2569}', '\u{2566}', '\u{2560}',
        '\u{2550}', '\u{256C}', '\u{2567}', '\u{2568}', '\u{2564}', '\u{2565}', '\u{2559}',
        '\u{2558}', '\u{2552}', '\u{2553}', '\u{256B}', '\u{256A}', '\u{2518}', '\u{250C}',
        '\u{2588}', '\u{2584}', '\u{258C}', '\u{2590}', '\u{2580}', '\u{03B1}', '\u{00DF}',
        '\u{0393}', '\u{03C0}', '\u{03A3}', '\u{03C3}', '\u{00B5}', '\u{03C4}', '\u{03A6}',
        '\u{0398}', '\u{03A9}', '\u{03B4}', '\u{221E}', '\u{03C6}', '\u{03B5}', '\u{2229}',
        '\u{2261}', '\u{00B1}', '\u{2265}', '\u{2264}', '\u{2320}', '\u{2321}', '\u{00F7}',
        '\u{2248}', '\u{00B0}', '\u{2219}', '\u{00B7}', '\u{221A}', '\u{207F}', '\u{00B2}',
        '\u{25A0}', '\u{00A0}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(char::from(b));
        } else {
            out.push(CP437_HIGH[(b - 0x80) as usize]);
        }
    }
    out
}

/// Algorithmic Johab (KS C 5601-1992 Annex 3, charset 130) Hangul decoder.
fn decode_johab(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b1 = bytes[i];
        if b1 < 0x80 {
            out.push(char::from(b1));
            i += 1;
        } else if i + 1 < bytes.len() && (0x84..=0xD3).contains(&b1) {
            let w = ((b1 as u16) << 8) | (bytes[i + 1] as u16);
            let l_raw = (w >> 10) & 0x1F;
            let v_raw = (w >> 5) & 0x1F;
            let t_raw = w & 0x1F;
            let l = l_raw.checked_sub(2);
            let v = match v_raw {
                3..=7 => Some(v_raw - 3),
                10..=15 => Some(v_raw - 5),
                18..=23 => Some(v_raw - 7),
                26..=29 => Some(v_raw - 9),
                _ => None,
            };
            let t = match t_raw {
                1 => Some(0),
                2..=17 => Some(t_raw - 1),
                19..=29 => Some(t_raw - 2),
                _ => None,
            };
            if let (Some(li), Some(vi), Some(ti)) = (l, v, t)
                && li < 19
                && vi < 21
                && ti < 28
            {
                let cp = 0xAC00 + (u32::from(li) * 21 + u32::from(vi)) * 28 + u32::from(ti);
                if let Some(ch) = char::from_u32(cp) {
                    out.push(ch);
                    i += 2;
                    continue;
                }
            }
            out.push('\u{FFFD}');
            i += 2;
        } else {
            out.push('\u{FFFD}');
            i += 1;
        }
    }
    out
}

fn looks_like_euckr(bytes: &[u8]) -> bool {
    let mut i = 0;
    let mut pairs = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            i += 1;
        } else if i + 1 < bytes.len()
            && (0xA1..=0xFE).contains(&b)
            && (0xA1..=0xFE).contains(&bytes[i + 1])
        {
            pairs += 1;
            i += 2;
        } else {
            return false;
        }
    }
    pairs > 0
}

/// Clean-room EUC-KR / CP949 (Hangul charset 129) decoder supporting ASCII, KS X 1001
/// fullwidth punctuation/symbols/Hangul Jamo, and common Hangul syllables.
fn decode_cp949_euckr(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b1 = bytes[i];
        if b1 < 0x80 {
            out.push(char::from(b1));
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() {
            let b2 = bytes[i + 1];
            if let Some(ch) = lookup_euckr_pair(b1, b2) {
                out.push(ch);
                i += 2;
                continue;
            }
            // Valid 2-byte CP949 range: consume both bytes so streams don't desync
            if (0x81..=0xFE).contains(&b1)
                && ((0x41..=0x5A).contains(&b2)
                    || (0x61..=0x7A).contains(&b2)
                    || (0x81..=0xFE).contains(&b2))
            {
                out.push('\u{FFFD}');
                i += 2;
                continue;
            }
        }
        out.push('\u{FFFD}');
        i += 1;
    }
    out
}

fn lookup_euckr_pair(b1: u8, b2: u8) -> Option<char> {
    match (b1, b2) {
        // KS X 1001 Row 1: basic punctuation & symbols
        (0xA1, 0xA1) => Some('\u{3000}'),
        (0xA1, 0xA2) => Some('\u{3001}'),
        (0xA1, 0xA3) => Some('\u{3002}'),
        (0xA1, 0xA4) => Some('\u{00B7}'),
        (0xA1, 0xA6) => Some('\u{2026}'),
        (0xA1, 0xAD) => Some('\u{007E}'),
        (0xA1, 0xAE) => Some('\u{2018}'),
        (0xA1, 0xAF) => Some('\u{2019}'),
        (0xA1, 0xB0) => Some('\u{201C}'),
        (0xA1, 0xB1) => Some('\u{201D}'),
        (0xA1, 0xBE) => Some('\u{00B1}'),
        (0xA1, 0xBF) => Some('\u{00D7}'),
        (0xA1, 0xC0) => Some('\u{00F7}'),
        (0xA1, 0xC1) => Some('\u{2260}'),
        (0xA1, 0xC2) => Some('\u{2264}'),
        (0xA1, 0xC3) => Some('\u{2265}'),
        (0xA1, 0xC4) => Some('\u{221E}'),
        (0xA1, 0xC6) => Some('\u{00B0}'),
        (0xA1, 0xD9) => Some('\u{2606}'),
        (0xA1, 0xDA) => Some('\u{2605}'),
        (0xA1, 0xDB) => Some('\u{25CB}'),
        (0xA1, 0xDC) => Some('\u{25CF}'),
        (0xA1, 0xE0) => Some('\u{25A1}'),
        (0xA1, 0xE1) => Some('\u{25A0}'),
        (0xA1, 0xE2) => Some('\u{25B3}'),
        (0xA1, 0xE3) => Some('\u{25B2}'),
        (0xA1, 0xE6) => Some('\u{2192}'),
        (0xA1, 0xE7) => Some('\u{2190}'),
        (0xA1, 0xE8) => Some('\u{2191}'),
        (0xA1, 0xE9) => Some('\u{2193}'),
        // Row 3: Fullwidth ASCII (0xA3A1..0xA3FE -> U+FF01..U+FF5E)
        (0xA3, 0xA1..=0xFE) => char::from_u32(0xFF01 + u32::from(b2 - 0xA1)),
        // Row 4: Compatibility Hangul Jamo (0xA4A1..0xA4D3 -> U+3131..U+3163)
        (0xA4, 0xA1..=0xD3) => char::from_u32(0x3131 + u32::from(b2 - 0xA1)),
        // Row 10: Hiragana (0xAAA1..0xAAF3 -> U+3041..U+3093)
        (0xAA, 0xA1..=0xF3) => char::from_u32(0x3041 + u32::from(b2 - 0xA1)),
        // Row 11: Katakana (0xABA1..0xABF6 -> U+30A1..U+30F6)
        (0xAB, 0xA1..=0xF6) => char::from_u32(0x30A1 + u32::from(b2 - 0xA1)),
        // High-frequency KS X 1001 Hangul syllables (for clean-room verification & Hancom labels)
        (0xB0, 0xA1) => Some('가'),
        (0xB0, 0xA2) => Some('각'),
        (0xB0, 0xA3) => Some('간'),
        (0xB0, 0xA5) => Some('갈'),
        (0xB0, 0xA8) => Some('감'),
        (0xB0, 0xA9) => Some('갑'),
        (0xB0, 0xAA) => Some('값'),
        (0xB0, 0xAD) => Some('강'),
        (0xB0, 0xAE) => Some('갖'),
        (0xB0, 0xB0) => Some('개'),
        (0xB0, 0xC5) => Some('거'),
        (0xB0, 0xC7) => Some('건'),
        (0xB0, 0xCB) => Some('검'),
        (0xB0, 0xD4) => Some('게'),
        (0xB0, 0xE1) => Some('결'),
        (0xB0, 0xE6) => Some('경'),
        (0xB0, 0xE8) => Some('계'),
        (0xB0, 0xED) => Some('고'),
        (0xB0, 0xF8) => Some('공'),
        (0xB0, 0xFA) => Some('과'),
        (0xB0, 0xFC) => Some('관'),
        (0xB1, 0xB8) => Some('구'),
        (0xB1, 0xB9) => Some('국'),
        (0xB1, 0xD7) => Some('그'),
        (0xB1, 0xDB) => Some('글'),
        (0xB1, 0xDD) => Some('금'),
        (0xB1, 0xE2) => Some('기'),
        (0xB1, 0xE8) => Some('김'),
        (0xB3, 0xAA) => Some('나'),
        (0xB3, 0xAF) => Some('날'),
        (0xB3, 0xB2) => Some('남'),
        (0xB3, 0xBB) => Some('내'),
        (0xB3, 0xE2) => Some('년'),
        (0xB4, 0xD9) => Some('다'),
        (0xB4, 0xDC) => Some('단'),
        (0xB4, 0xEB) => Some('대'),
        (0xB5, 0xB5) => Some('도'),
        (0xB5, 0xBF) => Some('동'),
        (0xB5, 0xE9) => Some('들'),
        (0xB5, 0xEE) => Some('등'),
        (0xB6, 0xF3) => Some('라'),
        (0xB7, 0xCE) => Some('로'),
        (0xB8, 0xAE) => Some('리'),
        (0xB8, 0xB6) => Some('마'),
        (0xB8, 0xB8) => Some('만'),
        (0xB8, 0xB9) => Some('말'),
        (0xB8, 0xED) => Some('명'),
        (0xB8, 0xF0) => Some('모'),
        (0xB9, 0xAE) => Some('문'),
        (0xB9, 0xB0) => Some('물'),
        (0xB9, 0xCC) => Some('미'),
        (0xB9, 0xCE) => Some('민'),
        (0xB9, 0xD9) => Some('바'),
        (0xB9, 0xE6) => Some('방'),
        (0xB9, 0xF8) => Some('번'),
        (0xBA, 0xB8) => Some('보'),
        (0xBA, 0xBB) => Some('본'),
        (0xBA, 0xCE) => Some('부'),
        (0xBA, 0xD0) => Some('분'),
        (0xBA, 0xF1) => Some('비'),
        (0xBB, 0xE7) => Some('사'),
        (0xBB, 0xEA) => Some('산'),
        (0xBB, 0xF3) => Some('상'),
        (0xBC, 0xAD) => Some('서'),
        (0xBC, 0xB1) => Some('선'),
        (0xBC, 0xB3) => Some('설'),
        (0xBC, 0xBA) => Some('성'),
        (0xBC, 0xBC) => Some('세'),
        (0xBC, 0xD2) => Some('소'),
        (0xBC, 0xF6) => Some('수'),
        (0xBD, 0xC3) => Some('시'),
        (0xBD, 0xC4) => Some('식'),
        (0xBD, 0xC5) => Some('신'),
        (0xBD, 0xC7) => Some('실'),
        (0xBE, 0xC6) => Some('아'),
        (0xBE, 0xC8) => Some('안'),
        (0xBE, 0xEE) => Some('어'),
        (0xBE, 0xF0) => Some('언'),
        (0xBF, 0xA1) => Some('에'),
        (0xBF, 0xA9) => Some('여'),
        (0xBF, 0xAC) => Some('연'),
        (0xBF, 0xB5) => Some('영'),
        (0xBF, 0xC0) => Some('오'),
        (0xBF, 0xC2) => Some('온'),
        (0xBF, 0xCD) => Some('와'),
        (0xBF, 0xE4) => Some('요'),
        (0xBF, 0xEB) => Some('용'),
        (0xBF, 0xEC) => Some('우'),
        (0xBF, 0xF8) => Some('원'),
        (0xBF, 0xF9) => Some('월'),
        (0xC0, 0xA7) => Some('위'),
        (0xC0, 0xAF) => Some('유'),
        (0xC0, 0xB8) => Some('으'),
        (0xC0, 0xBA) => Some('은'),
        (0xC0, 0xBB) => Some('을'),
        (0xC0, 0xC0) => Some('의'),
        (0xC0, 0xCC) => Some('이'),
        (0xC0, 0xCE) => Some('인'),
        (0xC0, 0xCF) => Some('일'),
        (0xC0, 0xD4) => Some('입'),
        (0xC0, 0xDA) => Some('자'),
        (0xC0, 0xDB) => Some('작'),
        (0xC0, 0xE5) => Some('장'),
        (0xC0, 0xE7) => Some('재'),
        (0xC0, 0xFA) => Some('저'),
        (0xC0, 0xFC) => Some('전'),
        (0xC1, 0xA1) => Some('점'),
        (0xC1, 0xA4) => Some('정'),
        (0xC1, 0xA6) => Some('제'),
        (0xC1, 0xB6) => Some('조'),
        (0xC1, 0xBE) => Some('종'),
        (0xC1, 0xD6) => Some('주'),
        (0xC1, 0xDF) => Some('중'),
        (0xC1, 0xF6) => Some('지'),
        (0xC1, 0xF8) => Some('진'),
        (0xC2, 0xF7) => Some('차'),
        (0xC3, 0xB3) => Some('처'),
        (0xC3, 0xB5) => Some('천'),
        (0xC3, 0xBC) => Some('체'),
        (0xC3, 0xD6) => Some('최'),
        (0xC3, 0xDF) => Some('추'),
        (0xC3, 0xE2) => Some('출'),
        (0xC4, 0xA1) => Some('치'),
        (0xC5, 0xB8) => Some('타'),
        (0xC5, 0xD7) => Some('테'),
        (0xC5, 0xE4) => Some('토'),
        (0xC5, 0xEB) => Some('통'),
        (0xC6, 0xC4) => Some('파'),
        (0xC6, 0xC7) => Some('판'),
        (0xC6, 0xED) => Some('편'),
        (0xC6, 0xF2) => Some('평'),
        (0xC6, 0xF7) => Some('포'),
        (0xC7, 0xA5) => Some('표'),
        (0xC7, 0xCF) => Some('하'),
        (0xC7, 0xD0) => Some('학'),
        (0xC7, 0xD1) => Some('한'),
        (0xC7, 0xD2) => Some('할'),
        (0xC7, 0xD4) => Some('함'),
        (0xC7, 0xD5) => Some('합'),
        (0xC7, 0xD7) => Some('항'),
        (0xC7, 0xD8) => Some('해'),
        (0xC7, 0xE0) => Some('행'),
        (0xC7, 0xE2) => Some('향'),
        (0xC7, 0xF6) => Some('현'),
        (0xC7, 0xFC) => Some('형'),
        (0xC8, 0xA3) => Some('호'),
        (0xC8, 0xAD) => Some('화'),
        (0xC8, 0xAE) => Some('확'),
        (0xC8, 0xAF) => Some('환'),
        (0xC8, 0xB0) => Some('활'),
        (0xC8, 0xB8) => Some('회'),
        (0xC8, 0xBF) => Some('효'),
        (0xC8, 0xC4) => Some('후'),
        _ => None,
    }
}

/// Clean-room Shift-JIS (charset 128) decoder supporting ASCII, half-width Katakana,
/// Hiragana, full-width Katakana, and basic punctuation.
fn decode_shift_jis(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b1 = bytes[i];
        match b1 {
            0x00..=0x7F => {
                out.push(if b1 == 0x5C {
                    '\u{00A5}'
                } else {
                    char::from(b1)
                });
                i += 1;
            }
            0xA1..=0xDF => {
                // Half-width Katakana (U+FF61..U+FF9F)
                out.push(char::from_u32(0xFF61 + u32::from(b1 - 0xA1)).unwrap_or('\u{FFFD}'));
                i += 1;
            }
            0x81..=0x9F | 0xE0..=0xFC if i + 1 < bytes.len() => {
                let b2 = bytes[i + 1];
                let ch = match (b1, b2) {
                    (0x81, 0x40) => Some('\u{3000}'),
                    (0x81, 0x41) => Some('\u{3001}'),
                    (0x81, 0x42) => Some('\u{3002}'),
                    (0x82, 0x4F..=0x58) => char::from_u32(0xFF10 + u32::from(b2 - 0x4F)),
                    (0x82, 0x60..=0x79) => char::from_u32(0xFF21 + u32::from(b2 - 0x60)),
                    (0x82, 0x81..=0x9A) => char::from_u32(0xFF41 + u32::from(b2 - 0x81)),
                    // Hiragana 0x829F..0x82F1 -> U+3041..U+3093
                    (0x82, 0x9F..=0xF1) => char::from_u32(0x3041 + u32::from(b2 - 0x9F)),
                    // Katakana 0x8340..0x8396 (skipping 0x7F) -> U+30A1..U+30F6
                    (0x83, 0x40..=0x7E) => char::from_u32(0x30A1 + u32::from(b2 - 0x40)),
                    (0x83, 0x80..=0x96) => char::from_u32(0x30A1 + u32::from(b2 - 0x41)),
                    _ => None,
                };
                out.push(ch.unwrap_or('\u{FFFD}'));
                i += 2;
            }
            _ => {
                out.push('\u{FFFD}');
                i += 1;
            }
        }
    }
    out
}

/// Clean-room GB2312/GBK (charset 134) decoder for ASCII, fullwidth ASCII, and punctuation.
fn decode_gbk_fallback(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b1 = bytes[i];
        if b1 < 0x80 {
            out.push(char::from(b1));
            i += 1;
        } else if i + 1 < bytes.len() && (0x81..=0xFE).contains(&b1) {
            let b2 = bytes[i + 1];
            let ch = match (b1, b2) {
                (0xA1, 0xA1) => Some('\u{3000}'),
                (0xA1, 0xA2) => Some('\u{3001}'),
                (0xA1, 0xA3) => Some('\u{3002}'),
                (0xA3, 0xA1..=0xFE) => char::from_u32(0xFF01 + u32::from(b2 - 0xA1)),
                (0xA4, 0xA1..=0xF3) => char::from_u32(0x3041 + u32::from(b2 - 0xA1)),
                (0xA5, 0xA1..=0xF6) => char::from_u32(0x30A1 + u32::from(b2 - 0xA1)),
                _ => None,
            };
            out.push(ch.unwrap_or('\u{FFFD}'));
            i += 2;
        } else {
            out.push('\u{FFFD}');
            i += 1;
        }
    }
    out
}

// ============================================================================
// Checked Little-Endian Binary Readers
// ============================================================================

#[inline]
pub fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
pub fn read_i16_le(b: &[u8], off: usize) -> Option<i16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(i16::from_le_bytes([s[0], s[1]]))
}

#[inline]
pub fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub fn read_i32_le(b: &[u8], off: usize) -> Option<i32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
pub fn read_f32_le(b: &[u8], off: usize) -> Option<f32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

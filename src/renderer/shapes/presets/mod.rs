//! 115 ECMA-376 DrawingML Parametric Preset Shapes, 2D/3D Visual Effects Engine,
//! and 2D Computational Geometry / Boolean Path Operations (Wave 14).
//!
//! Modular architecture:
//! - [`catalog`]: 47 basic shapes, corner variants, polygons, arcs, frames, symbols & brackets.
//! - [`arrows_stars`]: 27 block arrows, curved/bent arrows, 4–32 point stars & ribbons.
//! - [`flowchart`]: 28 ISO / ECMA-376 flowchart shapes with interior detail lines.
//! - [`callouts`]: 13 callout bubbles, accent callouts & mathematical operator shapes.
//! - [`effects_3d`]: Separable Gaussian/box blur RGBA engine, outer/inner/perspective shadows,
//!   soft edges, outer glow, mirror reflection, 3D bevel/extrusion geometry & Phong lighting.
//! - [`boolean_ops`]: Winding normalization, EvenOdd/NonZero point-in-path, Sutherland-Hodgman &
//!   Weiler-Atherton boolean clipping (`Union`/`Intersection`/`Difference`/`Xor`), cubic Bézier
//!   arc-length parameterization, dashed-stroke expansion & stroke/polygon offsetting.

pub mod arrows_stars;
pub mod boolean_ops;
pub mod callouts;
pub mod catalog;
pub mod effects_3d;
pub mod flowchart;

#[cfg(test)]
mod tests;

use crate::paint::{FillRule, PaintBrush, PaintColor, PaintCommand, StrokeStyle, VectorPath};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, TAU};

pub use boolean_ops::{
    BooleanOp, CubicBezier, WindingOrder, boolean_op_paths, boolean_op_polygons,
    clip_polygon_sutherland_hodgman, clip_polygon_weiler_atherton, expand_dashed_path,
    expand_stroke_to_path, is_convex_polygon, normalize_winding, offset_polygon, path_arc_length,
    point_in_path, point_in_polygon_even_odd, point_in_polygon_non_zero, polygon_area,
    polygon_centroid, polygon_signed_area, polygon_winding, sample_path_at_distance,
};
pub use effects_3d::{
    BevelProfile, DirectionalLight, ExtrudedMesh3D, Extrusion3DSpec, Facet3D, InnerShadowSpec,
    LightRig, Material3D, OuterGlowSpec, OuterShadowSpec, PerspectiveShadowSpec, ReflectionSpec,
    RgbaSurface, ShapeEffectStack, SoftEdgeSpec, apply_shape_effects_rgba, apply_soft_edges,
    box_blur_rgba, build_3d_extruded_facets, gaussian_blur_rgba, gaussian_kernel_1d,
    phong_shade_color, rasterize_path_alpha, rasterize_path_rgba, render_bevel_3d_rgba,
    render_inner_shadow, render_outer_glow, render_outer_shadow, render_perspective_shadow,
    render_reflection,
};

/// DrawingML `avLst` normalized unit scale (`100_000` = 1.0 of reference dimension).
pub const OOXML_ADJ_SCALE: f64 = 100_000.0;

/// DrawingML angle unit scale (`60_000` = 1 degree).
pub const OOXML_ANGLE_SCALE: f64 = 60_000.0;

/// Complete catalog of 115 ECMA-376 DrawingML preset shape geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PresetShapeKind {
    // ── Basic & Corner Variants (47) ─────────────────────────────────────────
    Rect,
    RoundRect,
    Snip1Rect,
    Snip2SameRect,
    Snip2DiagRect,
    SnipRoundRect,
    Round1Rect,
    Round2SameRect,
    Round2DiagRect,
    Ellipse,
    Triangle,
    RtTriangle,
    Parallelogram,
    Trapezoid,
    Diamond,
    Pentagon,
    Hexagon,
    Heptagon,
    Octagon,
    Decagon,
    Dodecagon,
    Pie,
    Chord,
    Arc,
    BlockArc,
    Donut,
    Frame,
    HalfFrame,
    Corner,
    DiagStripe,
    Can,
    Cube,
    Bevel,
    FoldedCorner,
    SmileyFace,
    Heart,
    LightningBolt,
    Sun,
    Moon,
    Cloud,
    Plaque,
    BracketPair,
    BracePair,
    LeftBrace,
    RightBrace,
    LeftBracket,
    RightBracket,

    // ── Arrows & Stars (27) ──────────────────────────────────────────────────
    RightArrow,
    LeftArrow,
    UpArrow,
    DownArrow,
    LeftRightArrow,
    UpDownArrow,
    QuadArrow,
    BentArrow,
    UTurnArrow,
    CurvedRightArrow,
    StripedRightArrow,
    NotchedRightArrow,
    Chevron,
    HomePlate,
    Star4,
    Star5,
    Star6,
    Star7,
    Star8,
    Star10,
    Star12,
    Star16,
    Star24,
    Star32,
    Ribbon,
    Ribbon2,
    EllipseRibbon,

    // ── Flowchart (28) ───────────────────────────────────────────────────────
    Process,
    AlternateProcess,
    Decision,
    InputOutput,
    PredefinedProcess,
    InternalStorage,
    Document,
    Multidocument,
    Terminator,
    Preparation,
    ManualInput,
    ManualOperation,
    Connector,
    OffpageConnector,
    PunchedCard,
    PunchedTape,
    SummingJunction,
    Or,
    Collate,
    Sort,
    Extract,
    Merge,
    StoredData,
    Delay,
    MagneticTape,
    MagneticDisk,
    MagneticDrum,
    Display,

    // ── Callouts & Math (13) ─────────────────────────────────────────────────
    WedgeRectCallout,
    WedgeRoundRectCallout,
    WedgeEllipseCallout,
    CloudCallout,
    AccentCallout1,
    AccentCallout2,
    AccentCallout3,
    MathPlus,
    MathMinus,
    MathMultiply,
    MathDivide,
    MathEqual,
    MathNotEqual,
}

impl PresetShapeKind {
    /// Complete slice of all 115 supported preset shapes.
    pub const ALL: &'static [Self] = &[
        // Basic & Corner Variants (47)
        Self::Rect,
        Self::RoundRect,
        Self::Snip1Rect,
        Self::Snip2SameRect,
        Self::Snip2DiagRect,
        Self::SnipRoundRect,
        Self::Round1Rect,
        Self::Round2SameRect,
        Self::Round2DiagRect,
        Self::Ellipse,
        Self::Triangle,
        Self::RtTriangle,
        Self::Parallelogram,
        Self::Trapezoid,
        Self::Diamond,
        Self::Pentagon,
        Self::Hexagon,
        Self::Heptagon,
        Self::Octagon,
        Self::Decagon,
        Self::Dodecagon,
        Self::Pie,
        Self::Chord,
        Self::Arc,
        Self::BlockArc,
        Self::Donut,
        Self::Frame,
        Self::HalfFrame,
        Self::Corner,
        Self::DiagStripe,
        Self::Can,
        Self::Cube,
        Self::Bevel,
        Self::FoldedCorner,
        Self::SmileyFace,
        Self::Heart,
        Self::LightningBolt,
        Self::Sun,
        Self::Moon,
        Self::Cloud,
        Self::Plaque,
        Self::BracketPair,
        Self::BracePair,
        Self::LeftBrace,
        Self::RightBrace,
        Self::LeftBracket,
        Self::RightBracket,
        // Arrows & Stars (27)
        Self::RightArrow,
        Self::LeftArrow,
        Self::UpArrow,
        Self::DownArrow,
        Self::LeftRightArrow,
        Self::UpDownArrow,
        Self::QuadArrow,
        Self::BentArrow,
        Self::UTurnArrow,
        Self::CurvedRightArrow,
        Self::StripedRightArrow,
        Self::NotchedRightArrow,
        Self::Chevron,
        Self::HomePlate,
        Self::Star4,
        Self::Star5,
        Self::Star6,
        Self::Star7,
        Self::Star8,
        Self::Star10,
        Self::Star12,
        Self::Star16,
        Self::Star24,
        Self::Star32,
        Self::Ribbon,
        Self::Ribbon2,
        Self::EllipseRibbon,
        // Flowchart (28)
        Self::Process,
        Self::AlternateProcess,
        Self::Decision,
        Self::InputOutput,
        Self::PredefinedProcess,
        Self::InternalStorage,
        Self::Document,
        Self::Multidocument,
        Self::Terminator,
        Self::Preparation,
        Self::ManualInput,
        Self::ManualOperation,
        Self::Connector,
        Self::OffpageConnector,
        Self::PunchedCard,
        Self::PunchedTape,
        Self::SummingJunction,
        Self::Or,
        Self::Collate,
        Self::Sort,
        Self::Extract,
        Self::Merge,
        Self::StoredData,
        Self::Delay,
        Self::MagneticTape,
        Self::MagneticDisk,
        Self::MagneticDrum,
        Self::Display,
        // Callouts & Math (13)
        Self::WedgeRectCallout,
        Self::WedgeRoundRectCallout,
        Self::WedgeEllipseCallout,
        Self::CloudCallout,
        Self::AccentCallout1,
        Self::AccentCallout2,
        Self::AccentCallout3,
        Self::MathPlus,
        Self::MathMinus,
        Self::MathMultiply,
        Self::MathDivide,
        Self::MathEqual,
        Self::MathNotEqual,
    ];

    /// Return all supported preset shape kinds.
    pub const fn all() -> &'static [Self] {
        Self::ALL
    }

    /// Return the canonical ECMA-376 DrawingML `ST_ShapeType` (`prst`) identifier.
    pub const fn ooxml_name(self) -> &'static str {
        match self {
            Self::Rect => "rect",
            Self::RoundRect => "roundRect",
            Self::Snip1Rect => "snip1Rect",
            Self::Snip2SameRect => "snip2SameRect",
            Self::Snip2DiagRect => "snip2DiagRect",
            Self::SnipRoundRect => "snipRoundRect",
            Self::Round1Rect => "round1Rect",
            Self::Round2SameRect => "round2SameRect",
            Self::Round2DiagRect => "round2DiagRect",
            Self::Ellipse => "ellipse",
            Self::Triangle => "triangle",
            Self::RtTriangle => "rtTriangle",
            Self::Parallelogram => "parallelogram",
            Self::Trapezoid => "trapezoid",
            Self::Diamond => "diamond",
            Self::Pentagon => "pentagon",
            Self::Hexagon => "hexagon",
            Self::Heptagon => "heptagon",
            Self::Octagon => "octagon",
            Self::Decagon => "decagon",
            Self::Dodecagon => "dodecagon",
            Self::Pie => "pie",
            Self::Chord => "chord",
            Self::Arc => "arc",
            Self::BlockArc => "blockArc",
            Self::Donut => "donut",
            Self::Frame => "frame",
            Self::HalfFrame => "halfFrame",
            Self::Corner => "corner",
            Self::DiagStripe => "diagStripe",
            Self::Can => "can",
            Self::Cube => "cube",
            Self::Bevel => "bevel",
            Self::FoldedCorner => "foldedCorner",
            Self::SmileyFace => "smileyFace",
            Self::Heart => "heart",
            Self::LightningBolt => "lightningBolt",
            Self::Sun => "sun",
            Self::Moon => "moon",
            Self::Cloud => "cloud",
            Self::Plaque => "plaque",
            Self::BracketPair => "bracketPair",
            Self::BracePair => "bracePair",
            Self::LeftBrace => "leftBrace",
            Self::RightBrace => "rightBrace",
            Self::LeftBracket => "leftBracket",
            Self::RightBracket => "rightBracket",
            Self::RightArrow => "rightArrow",
            Self::LeftArrow => "leftArrow",
            Self::UpArrow => "upArrow",
            Self::DownArrow => "downArrow",
            Self::LeftRightArrow => "leftRightArrow",
            Self::UpDownArrow => "upDownArrow",
            Self::QuadArrow => "quadArrow",
            Self::BentArrow => "bentArrow",
            Self::UTurnArrow => "uturnArrow",
            Self::CurvedRightArrow => "curvedRightArrow",
            Self::StripedRightArrow => "stripedRightArrow",
            Self::NotchedRightArrow => "notchedRightArrow",
            Self::Chevron => "chevron",
            Self::HomePlate => "homePlate",
            Self::Star4 => "star4",
            Self::Star5 => "star5",
            Self::Star6 => "star6",
            Self::Star7 => "star7",
            Self::Star8 => "star8",
            Self::Star10 => "star10",
            Self::Star12 => "star12",
            Self::Star16 => "star16",
            Self::Star24 => "star24",
            Self::Star32 => "star32",
            Self::Ribbon => "ribbon",
            Self::Ribbon2 => "ribbon2",
            Self::EllipseRibbon => "ellipseRibbon",
            Self::Process => "flowChartProcess",
            Self::AlternateProcess => "flowChartAlternateProcess",
            Self::Decision => "flowChartDecision",
            Self::InputOutput => "flowChartInputOutput",
            Self::PredefinedProcess => "flowChartPredefinedProcess",
            Self::InternalStorage => "flowChartInternalStorage",
            Self::Document => "flowChartDocument",
            Self::Multidocument => "flowChartMultidocument",
            Self::Terminator => "flowChartTerminator",
            Self::Preparation => "flowChartPreparation",
            Self::ManualInput => "flowChartManualInput",
            Self::ManualOperation => "flowChartManualOperation",
            Self::Connector => "flowChartConnector",
            Self::OffpageConnector => "flowChartOffpageConnector",
            Self::PunchedCard => "flowChartPunchedCard",
            Self::PunchedTape => "flowChartPunchedTape",
            Self::SummingJunction => "flowChartSummingJunction",
            Self::Or => "flowChartOr",
            Self::Collate => "flowChartCollate",
            Self::Sort => "flowChartSort",
            Self::Extract => "flowChartExtract",
            Self::Merge => "flowChartMerge",
            Self::StoredData => "flowChartOnlineStorage",
            Self::Delay => "flowChartDelay",
            Self::MagneticTape => "flowChartMagneticTape",
            Self::MagneticDisk => "flowChartMagneticDisk",
            Self::MagneticDrum => "flowChartMagneticDrum",
            Self::Display => "flowChartDisplay",
            Self::WedgeRectCallout => "wedgeRectCallout",
            Self::WedgeRoundRectCallout => "wedgeRoundRectCallout",
            Self::WedgeEllipseCallout => "wedgeEllipseCallout",
            Self::CloudCallout => "cloudCallout",
            Self::AccentCallout1 => "accentCallout1",
            Self::AccentCallout2 => "accentCallout2",
            Self::AccentCallout3 => "accentCallout3",
            Self::MathPlus => "mathPlus",
            Self::MathMinus => "mathMinus",
            Self::MathMultiply => "mathMultiply",
            Self::MathDivide => "mathDivide",
            Self::MathEqual => "mathEqual",
            Self::MathNotEqual => "mathNotEqual",
        }
    }

    /// Parse an ECMA-376 DrawingML `ST_ShapeType` (`prst`) identifier (case-insensitive).
    pub fn from_ooxml_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        for &kind in Self::ALL {
            if kind.ooxml_name().eq_ignore_ascii_case(&lower) {
                return Some(kind);
            }
        }
        // Accept common aliases
        match lower.as_str() {
            "flowchartstoreddata" | "storeddata" => Some(Self::StoredData),
            "uturnarrow" | "u_turn_arrow" => Some(Self::UTurnArrow),
            "cylinder" => Some(Self::Can),
            _ => None,
        }
    }
}

/// Parametric handle overrides corresponding to DrawingML `<a:avLst>` adjustment guides.
///
/// Values are stored in normalized units (typically `[0.0, 1.0]` for ratios relative to width,
/// height, or `min(width, height)`, or degrees for angular guides such as `Pie`/`Arc`/`BlockArc`).
/// Use [`AdjustmentValues::with_ooxml_ratio`] and [`AdjustmentValues::with_ooxml_angle`] when
/// loading raw integer values from OOXML `<a:gd name="adj1" fmla="val 25000"/>`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdjustmentValues {
    values: BTreeMap<String, f64>,
}

impl AdjustmentValues {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a normalized adjustment guide (e.g. `"adj"`, `"adj1"`, `"adj2"`).
    pub fn set(&mut self, name: impl Into<String>, value: f64) -> &mut Self {
        if value.is_finite() {
            self.values.insert(name.into(), value);
        }
        self
    }

    /// Builder-style helper to set a normalized adjustment value.
    pub fn with(mut self, name: impl Into<String>, value: f64) -> Self {
        self.set(name, value);
        self
    }

    /// Builder-style helper converting an OOXML 1/100,000th ratio integer into a normalized float.
    pub fn with_ooxml_ratio(self, name: impl Into<String>, val_100k: i64) -> Self {
        self.with(name, (val_100k as f64) / OOXML_ADJ_SCALE)
    }

    /// Builder-style helper converting an OOXML 1/60,000th degree angle integer into degrees.
    pub fn with_ooxml_angle(self, name: impl Into<String>, val_60k_deg: i64) -> Self {
        self.with(name, (val_60k_deg as f64) / OOXML_ANGLE_SCALE)
    }

    /// Look up a named guide, returning `None` if absent or non-finite.
    pub fn get_raw(&self, name: &str) -> Option<f64> {
        self.values.get(name).copied().filter(|v| v.is_finite())
    }

    /// Look up a named guide with fallback alias (`"adj"` <-> `"adj1"`), clamped to `[min, max]`.
    pub fn get_clamped(&self, name: &str, default: f64, min: f64, max: f64) -> f64 {
        let v = self
            .get_raw(name)
            .or_else(|| match name {
                "adj" => self.get_raw("adj1"),
                "adj1" => self.get_raw("adj"),
                _ => None,
            })
            .unwrap_or(default);
        v.clamp(min, max)
    }

    /// Convenience accessor for primary adjustment (`adj` / `adj1`).
    pub fn adj(&self, default: f64, min: f64, max: f64) -> f64 {
        self.get_clamped("adj", default, min, max)
    }

    /// Convenience accessor for `adj1` (falls back to `adj`).
    pub fn adj1(&self, default: f64, min: f64, max: f64) -> f64 {
        self.get_clamped("adj1", default, min, max)
    }

    /// Convenience accessor for `adj2`.
    pub fn adj2(&self, default: f64, min: f64, max: f64) -> f64 {
        self.get_clamped("adj2", default, min, max)
    }

    /// Convenience accessor for `adj3`.
    pub fn adj3(&self, default: f64, min: f64, max: f64) -> f64 {
        self.get_clamped("adj3", default, min, max)
    }

    /// Convenience accessor for `adj4`.
    pub fn adj4(&self, default: f64, min: f64, max: f64) -> f64 {
        self.get_clamped("adj4", default, min, max)
    }

    /// Inspect the raw adjustment map.
    pub fn entries(&self) -> &BTreeMap<String, f64> {
        &self.values
    }
}

/// Connector attachment anchor on a preset shape perimeter (DrawingML `<a:cxn>`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ConnectionSite {
    pub x: f64,
    pub y: f64,
    /// Outward connection direction in degrees (`0` = +X right, `90` = +Y down, `180` = -X, `270` = -Y).
    pub angle_deg: f64,
}

impl ConnectionSite {
    pub const fn new(x: f64, y: f64, angle_deg: f64) -> Self {
        Self { x, y, angle_deg }
    }
}

/// Complete parametric geometry output for a preset shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresetGeometryResult {
    /// Primary shape silhouette path (closed for filled shapes, open for `Arc`/brackets/braces).
    pub path: VectorPath,
    /// Optional auxiliary interior crease / divider / accent stroke paths (e.g. `Cube` edges,
    /// `Can` top ellipse, `FoldedCorner` flap, `SmileyFace` eyes/mouth, `PredefinedProcess` bars).
    pub detail_paths: Vec<VectorPath>,
    /// Whether the primary `path` should be filled (`false` for stroke-only presets like `Arc` or brackets).
    pub fillable: bool,
    /// Fill winding rule (`EvenOdd` for shapes with holes like `Donut`/`Frame`, `NonZero` otherwise).
    pub fill_rule: FillRule,
    /// Inscribed text-box rectangle (`<a:rect>` in DrawingML) guaranteed to lie within bounds with positive area.
    pub text_rect: RectPx,
    /// Perimeter connector attachment anchor points (`<a:cxnLst>`).
    pub connection_sites: Vec<ConnectionSite>,
}

/// Build the complete parametric [`PresetGeometryResult`] for any [`PresetShapeKind`],
/// target bounding rectangle, and [`AdjustmentValues`].
pub fn build_preset_geometry(
    kind: PresetShapeKind,
    bounds: RectPx,
    adjustments: &AdjustmentValues,
) -> PresetGeometryResult {
    let safe_bounds = sanitize_bounds(bounds);
    match kind {
        // Basic & Corner Variants
        PresetShapeKind::Rect
        | PresetShapeKind::RoundRect
        | PresetShapeKind::Snip1Rect
        | PresetShapeKind::Snip2SameRect
        | PresetShapeKind::Snip2DiagRect
        | PresetShapeKind::SnipRoundRect
        | PresetShapeKind::Round1Rect
        | PresetShapeKind::Round2SameRect
        | PresetShapeKind::Round2DiagRect
        | PresetShapeKind::Ellipse
        | PresetShapeKind::Triangle
        | PresetShapeKind::RtTriangle
        | PresetShapeKind::Parallelogram
        | PresetShapeKind::Trapezoid
        | PresetShapeKind::Diamond
        | PresetShapeKind::Pentagon
        | PresetShapeKind::Hexagon
        | PresetShapeKind::Heptagon
        | PresetShapeKind::Octagon
        | PresetShapeKind::Decagon
        | PresetShapeKind::Dodecagon
        | PresetShapeKind::Pie
        | PresetShapeKind::Chord
        | PresetShapeKind::Arc
        | PresetShapeKind::BlockArc
        | PresetShapeKind::Donut
        | PresetShapeKind::Frame
        | PresetShapeKind::HalfFrame
        | PresetShapeKind::Corner
        | PresetShapeKind::DiagStripe
        | PresetShapeKind::Can
        | PresetShapeKind::Cube
        | PresetShapeKind::Bevel
        | PresetShapeKind::FoldedCorner
        | PresetShapeKind::SmileyFace
        | PresetShapeKind::Heart
        | PresetShapeKind::LightningBolt
        | PresetShapeKind::Sun
        | PresetShapeKind::Moon
        | PresetShapeKind::Cloud
        | PresetShapeKind::Plaque
        | PresetShapeKind::BracketPair
        | PresetShapeKind::BracePair
        | PresetShapeKind::LeftBrace
        | PresetShapeKind::RightBrace
        | PresetShapeKind::LeftBracket
        | PresetShapeKind::RightBracket => {
            catalog::build_basic_preset(kind, safe_bounds, adjustments)
        }

        // Arrows & Stars
        PresetShapeKind::RightArrow
        | PresetShapeKind::LeftArrow
        | PresetShapeKind::UpArrow
        | PresetShapeKind::DownArrow
        | PresetShapeKind::LeftRightArrow
        | PresetShapeKind::UpDownArrow
        | PresetShapeKind::QuadArrow
        | PresetShapeKind::BentArrow
        | PresetShapeKind::UTurnArrow
        | PresetShapeKind::CurvedRightArrow
        | PresetShapeKind::StripedRightArrow
        | PresetShapeKind::NotchedRightArrow
        | PresetShapeKind::Chevron
        | PresetShapeKind::HomePlate
        | PresetShapeKind::Star4
        | PresetShapeKind::Star5
        | PresetShapeKind::Star6
        | PresetShapeKind::Star7
        | PresetShapeKind::Star8
        | PresetShapeKind::Star10
        | PresetShapeKind::Star12
        | PresetShapeKind::Star16
        | PresetShapeKind::Star24
        | PresetShapeKind::Star32
        | PresetShapeKind::Ribbon
        | PresetShapeKind::Ribbon2
        | PresetShapeKind::EllipseRibbon => {
            arrows_stars::build_arrow_or_star_preset(kind, safe_bounds, adjustments)
        }

        // Flowchart
        PresetShapeKind::Process
        | PresetShapeKind::AlternateProcess
        | PresetShapeKind::Decision
        | PresetShapeKind::InputOutput
        | PresetShapeKind::PredefinedProcess
        | PresetShapeKind::InternalStorage
        | PresetShapeKind::Document
        | PresetShapeKind::Multidocument
        | PresetShapeKind::Terminator
        | PresetShapeKind::Preparation
        | PresetShapeKind::ManualInput
        | PresetShapeKind::ManualOperation
        | PresetShapeKind::Connector
        | PresetShapeKind::OffpageConnector
        | PresetShapeKind::PunchedCard
        | PresetShapeKind::PunchedTape
        | PresetShapeKind::SummingJunction
        | PresetShapeKind::Or
        | PresetShapeKind::Collate
        | PresetShapeKind::Sort
        | PresetShapeKind::Extract
        | PresetShapeKind::Merge
        | PresetShapeKind::StoredData
        | PresetShapeKind::Delay
        | PresetShapeKind::MagneticTape
        | PresetShapeKind::MagneticDisk
        | PresetShapeKind::MagneticDrum
        | PresetShapeKind::Display => {
            flowchart::build_flowchart_preset(kind, safe_bounds, adjustments)
        }

        // Callouts & Math
        PresetShapeKind::WedgeRectCallout
        | PresetShapeKind::WedgeRoundRectCallout
        | PresetShapeKind::WedgeEllipseCallout
        | PresetShapeKind::CloudCallout
        | PresetShapeKind::AccentCallout1
        | PresetShapeKind::AccentCallout2
        | PresetShapeKind::AccentCallout3
        | PresetShapeKind::MathPlus
        | PresetShapeKind::MathMinus
        | PresetShapeKind::MathMultiply
        | PresetShapeKind::MathDivide
        | PresetShapeKind::MathEqual
        | PresetShapeKind::MathNotEqual => {
            callouts::build_callout_or_math_preset(kind, safe_bounds, adjustments)
        }
    }
}

/// Emit Paint IR v2 commands (`FillPath` + `StrokePath` + detail strokes) for a preset shape.
pub fn render_preset_shape(
    kind: PresetShapeKind,
    bounds: RectPx,
    adjustments: &AdjustmentValues,
    fill: Option<PaintBrush>,
    stroke: Option<(StrokeStyle, PaintColor)>,
) -> (PresetGeometryResult, Vec<PaintCommand>) {
    let geom = build_preset_geometry(kind, bounds, adjustments);
    let mut cmds = Vec::with_capacity(2 + geom.detail_paths.len());
    if geom.fillable
        && let Some(brush) = fill
    {
        cmds.push(PaintCommand::FillPath {
            path: geom.path.clone(),
            fill_rule: geom.fill_rule,
            brush,
        });
    }
    if let Some((style, color)) = stroke {
        cmds.push(PaintCommand::StrokePath {
            path: geom.path.clone(),
            stroke: style.clone(),
            color,
        });
        for detail in &geom.detail_paths {
            if !detail.is_empty() {
                cmds.push(PaintCommand::StrokePath {
                    path: detail.clone(),
                    stroke: style.clone(),
                    color,
                });
            }
        }
    }
    (geom, cmds)
}

// ── Shared Internal Geometry Helpers ─────────────────────────────────────────

pub(crate) fn sanitize_bounds(b: RectPx) -> RectPx {
    let x = if b.x.is_finite() { b.x } else { 0.0 };
    let y = if b.y.is_finite() { b.y } else { 0.0 };
    let width = if b.width.is_finite() && b.width > 1e-6 {
        b.width
    } else {
        1.0
    };
    let height = if b.height.is_finite() && b.height > 1e-6 {
        b.height
    } else {
        1.0
    };
    RectPx {
        x,
        y,
        width,
        height,
    }
}

/// Construct an inscribed text rectangle using fractional insets `[0, 1)` from each edge,
/// guaranteeing strictly positive width and height.
pub(crate) fn inset_rect_frac(b: RectPx, left: f64, top: f64, right: f64, bottom: f64) -> RectPx {
    let l = left.clamp(0.0, 0.48);
    let r = right.clamp(0.0, 0.48);
    let t = top.clamp(0.0, 0.48);
    let bt = bottom.clamp(0.0, 0.48);
    let x = b.x + b.width * l;
    let y = b.y + b.height * t;
    let width = (b.width * (1.0 - l - r)).max(b.width * 0.04).max(1e-3);
    let height = (b.height * (1.0 - t - bt)).max(b.height * 0.04).max(1e-3);
    RectPx {
        x,
        y,
        width,
        height,
    }
}

/// Construct a text rectangle from explicit coordinates clamped inside `b` with guaranteed positive area.
pub(crate) fn clamp_text_rect(b: RectPx, x0: f64, y0: f64, x1: f64, y1: f64) -> RectPx {
    let min_x = x0.min(x1).clamp(b.x, b.x + b.width);
    let max_x = x0.max(x1).clamp(b.x, b.x + b.width);
    let min_y = y0.min(y1).clamp(b.y, b.y + b.height);
    let max_y = y0.max(y1).clamp(b.y, b.y + b.height);
    let w = max_x - min_x;
    let h = max_y - min_y;
    if w > 1e-3 && h > 1e-3 {
        RectPx {
            x: min_x,
            y: min_y,
            width: w,
            height: h,
        }
    } else {
        inset_rect_frac(b, 0.2, 0.2, 0.2, 0.2)
    }
}

/// Default 4 cardinal connection sites (top, right, bottom, left midpoints).
pub(crate) fn cardinal_sites(b: RectPx) -> Vec<ConnectionSite> {
    let cx = b.x + b.width * 0.5;
    let cy = b.y + b.height * 0.5;
    vec![
        ConnectionSite::new(cx, b.y, 270.0),
        ConnectionSite::new(b.x + b.width, cy, 0.0),
        ConnectionSite::new(cx, b.y + b.height, 90.0),
        ConnectionSite::new(b.x, cy, 180.0),
    ]
}

/// 8 connection sites (4 cardinal + 4 corners).
pub(crate) fn eight_sites(b: RectPx) -> Vec<ConnectionSite> {
    let cx = b.x + b.width * 0.5;
    let cy = b.y + b.height * 0.5;
    let r = b.x + b.width;
    let bt = b.y + b.height;
    vec![
        ConnectionSite::new(cx, b.y, 270.0),
        ConnectionSite::new(r, b.y, 315.0),
        ConnectionSite::new(r, cy, 0.0),
        ConnectionSite::new(r, bt, 45.0),
        ConnectionSite::new(cx, bt, 90.0),
        ConnectionSite::new(b.x, bt, 135.0),
        ConnectionSite::new(b.x, cy, 180.0),
        ConnectionSite::new(b.x, b.y, 225.0),
    ]
}

/// Append an elliptical arc approximated by `<= 90°` cubic Bézier segments onto `path`.
///
/// Angles are in radians (`0` = +X right, increasing clockwise in Y-down screen coordinates).
/// If `move_to_start` is true, starts with `MoveTo`; otherwise emits `LineTo` to the start
/// point (unless `connect_directly` is false and the caller is already positioned there).
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_arc_cubic(
    path: &mut VectorPath,
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_rad: f64,
    sweep_rad: f64,
    move_to_start: bool,
    line_to_start: bool,
) {
    if rx <= 1e-9 || ry <= 1e-9 || sweep_rad.abs() <= 1e-12 {
        return;
    }
    let sweep = sweep_rad.clamp(-TAU, TAU);
    let segments = ((sweep.abs() / FRAC_PI_2).ceil() as usize).clamp(1, 8);
    let delta = sweep / (segments as f64);
    let alpha = (4.0 / 3.0) * (delta * 0.25).tan();

    let sx = cx + rx * start_rad.cos();
    let sy = cy + ry * start_rad.sin();
    if move_to_start {
        path.move_to(sx, sy);
    } else if line_to_start {
        path.line_to(sx, sy);
    }

    for i in 0..segments {
        let a0 = start_rad + delta * (i as f64);
        let a1 = a0 + delta;
        let (s0, c0) = a0.sin_cos();
        let (s1, c1) = a1.sin_cos();

        let p0x = cx + rx * c0;
        let p0y = cy + ry * s0;
        let p3x = cx + rx * c1;
        let p3y = cy + ry * s1;

        let c1x = p0x - alpha * rx * s0;
        let c1y = p0y + alpha * ry * c0;
        let c2x = p3x + alpha * rx * s1;
        let c2y = p3y - alpha * ry * c1;

        path.cubic_to(c1x, c1y, c2x, c2y, p3x, p3y);
    }
}

/// Append a closed polygon subpath onto `path`.
pub(crate) fn append_polygon(path: &mut VectorPath, pts: &[(f64, f64)], closed: bool) {
    if let Some(&(x0, y0)) = pts.first() {
        path.move_to(x0, y0);
        for &(x, y) in &pts[1..] {
            path.line_to(x, y);
        }
        if closed {
            path.close();
        }
    }
}

/// Build vertices of a regular n-gon inscribed in `bounds` starting at `start_angle_rad`.
pub(crate) fn regular_polygon_vertices(
    b: RectPx,
    sides: usize,
    start_angle_rad: f64,
) -> Vec<(f64, f64)> {
    let n = sides.max(3);
    let cx = b.x + b.width * 0.5;
    let cy = b.y + b.height * 0.5;
    let rx = b.width * 0.5;
    let ry = b.height * 0.5;
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let angle = start_angle_rad + TAU * (i as f64) / (n as f64);
        pts.push((cx + rx * angle.cos(), cy + ry * angle.sin()));
    }
    pts
}

/// Helper mapping normalized `[0, 1] x [0, 1]` coordinates into `bounds`.
#[inline]
pub(crate) fn pt_norm(b: RectPx, u: f64, v: f64) -> (f64, f64) {
    (b.x + b.width * u, b.y + b.height * v)
}

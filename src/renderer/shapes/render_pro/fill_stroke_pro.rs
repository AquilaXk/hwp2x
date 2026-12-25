//! Complete HWP / DrawingML Fill & Stroke Engine.
//!
//! Provides production-grade vector emission into Paint IR v2 for:
//! - All **48 built-in hatch & pattern fills** (`Percent5`..`Percent90`, linear/diagonal
//!   hatches, grids, checkers, brick, weave, plaid, shingle, trellis, zigzag, wave, polka dot,
//!   sphere) with both clipped procedural vector emission and deterministic 8×8 tile bitmaps
//! - **Multi-stop gradients**: `Linear`, `Radial` (with focus point `(fx, fy)`), `Path`
//!   (shape-following concentric rings), `Rectangular` (focus-aware rectangular shells), and
//!   `Conical`
//! - **Image fills** with `srcRect` source cropping, `fillRect` destination insets, `Stretch`,
//!   `Tile` (offset + horizontal/vertical mirroring), `Contain`, and `Cover`
//! - **Compound lines** (`Single`, `Double`, `ThickThin`, `ThinThick`, `Triple`) with true
//!   parallel path offsetting along open or closed `VectorPath` contours
//! - **12 custom line-end markers** (`None`, `Triangle`, `Stealth`, `OpenArrow`, `Diamond`,
//!   `OpenDiamond`, `Oval`, `OpenOval`, `Square`, `OpenSquare`, `CrowFoot`, `BarTee`) with
//!   3×3 width/length sizing and tangent endpoint trimming.

use crate::paint::{
    BorderLineStyle, ClipShape, FillRule, GradientStop, HatchStyle, ImageEffectSpec,
    ImageResourceId, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand, PathVerb, SpreadMode,
    StrokeStyle, Transform2D, VectorPath, sample_gradient_stops,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

// ── 48 Built-in Hatch / Pattern Fills ────────────────────────────────────────

/// Complete catalog of 48 DrawingML (`<a:pattFill>`) / Hancom hatch & pattern fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HatchPatternKind {
    // Density percentages (12)
    Percent5,
    Percent10,
    Percent20,
    Percent25,
    Percent30,
    Percent40,
    Percent50,
    Percent60,
    Percent70,
    Percent75,
    Percent80,
    Percent90,
    // Linear & diagonal stripes (14)
    Horizontal,
    Vertical,
    LightHorizontal,
    LightVertical,
    DarkHorizontal,
    DarkVertical,
    NarrowHorizontal,
    NarrowVertical,
    Diagonal45,
    Diagonal135,
    WideDiagonal45,
    WideDiagonal135,
    LightDiagonal45,
    LightDiagonal135,
    // Dashed stripes (4)
    DashedHorizontal,
    DashedVertical,
    DashedDiagonal45,
    DashedDiagonal135,
    // Grids & diamonds (6)
    Cross,
    DiagonalCross,
    SmallGrid,
    LargeGrid,
    DottedGrid,
    DottedDiamond,
    // Checkers (2)
    Checker,
    SmallChecker,
    // Architectural & decorative (10)
    Brick,
    DiagonalBrick,
    Weave,
    Plaid,
    Shingle,
    Trellis,
    ZigZag,
    WavePattern,
    PolkaDot,
    Sphere,
}

impl HatchPatternKind {
    /// Complete ordered array of all 48 built-in hatch/pattern fills.
    pub const ALL: [Self; 48] = [
        Self::Percent5,
        Self::Percent10,
        Self::Percent20,
        Self::Percent25,
        Self::Percent30,
        Self::Percent40,
        Self::Percent50,
        Self::Percent60,
        Self::Percent70,
        Self::Percent75,
        Self::Percent80,
        Self::Percent90,
        Self::Horizontal,
        Self::Vertical,
        Self::LightHorizontal,
        Self::LightVertical,
        Self::DarkHorizontal,
        Self::DarkVertical,
        Self::NarrowHorizontal,
        Self::NarrowVertical,
        Self::Diagonal45,
        Self::Diagonal135,
        Self::WideDiagonal45,
        Self::WideDiagonal135,
        Self::LightDiagonal45,
        Self::LightDiagonal135,
        Self::DashedHorizontal,
        Self::DashedVertical,
        Self::DashedDiagonal45,
        Self::DashedDiagonal135,
        Self::Cross,
        Self::DiagonalCross,
        Self::SmallGrid,
        Self::LargeGrid,
        Self::DottedGrid,
        Self::DottedDiamond,
        Self::Checker,
        Self::SmallChecker,
        Self::Brick,
        Self::DiagonalBrick,
        Self::Weave,
        Self::Plaid,
        Self::Shingle,
        Self::Trellis,
        Self::ZigZag,
        Self::WavePattern,
        Self::PolkaDot,
        Self::Sphere,
    ];

    /// Canonical ECMA-376 DrawingML `ST_PresetPatternVal` name.
    pub const fn ooxml_name(self) -> &'static str {
        match self {
            Self::Percent5 => "pct5",
            Self::Percent10 => "pct10",
            Self::Percent20 => "pct20",
            Self::Percent25 => "pct25",
            Self::Percent30 => "pct30",
            Self::Percent40 => "pct40",
            Self::Percent50 => "pct50",
            Self::Percent60 => "pct60",
            Self::Percent70 => "pct70",
            Self::Percent75 => "pct75",
            Self::Percent80 => "pct80",
            Self::Percent90 => "pct90",
            Self::Horizontal => "horz",
            Self::Vertical => "vert",
            Self::LightHorizontal => "ltHorz",
            Self::LightVertical => "ltVert",
            Self::DarkHorizontal => "dkHorz",
            Self::DarkVertical => "dkVert",
            Self::NarrowHorizontal => "narHorz",
            Self::NarrowVertical => "narVert",
            Self::Diagonal45 => "upDiag",
            Self::Diagonal135 => "dnDiag",
            Self::WideDiagonal45 => "wdUpDiag",
            Self::WideDiagonal135 => "wdDnDiag",
            Self::LightDiagonal45 => "ltUpDiag",
            Self::LightDiagonal135 => "ltDnDiag",
            Self::DashedHorizontal => "dashHorz",
            Self::DashedVertical => "dashVert",
            Self::DashedDiagonal45 => "dashUpDiag",
            Self::DashedDiagonal135 => "dashDnDiag",
            Self::Cross => "cross",
            Self::DiagonalCross => "diagCross",
            Self::SmallGrid => "smGrid",
            Self::LargeGrid => "lgGrid",
            Self::DottedGrid => "dotGrid",
            Self::DottedDiamond => "dotDmnd",
            Self::Checker => "lgCheck",
            Self::SmallChecker => "smCheck",
            Self::Brick => "horzBrick",
            Self::DiagonalBrick => "diagBrick",
            Self::Weave => "weave",
            Self::Plaid => "plaid",
            Self::Shingle => "shingle",
            Self::Trellis => "trellis",
            Self::ZigZag => "zigZag",
            Self::WavePattern => "wave",
            Self::PolkaDot => "lgConfetti",
            Self::Sphere => "sphere",
        }
    }

    /// Parse a DrawingML `ST_PresetPatternVal` or descriptive name into [`HatchPatternKind`].
    pub fn from_ooxml_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        for kind in Self::ALL {
            if kind.ooxml_name().eq_ignore_ascii_case(&lower) {
                return Some(kind);
            }
        }
        match lower.as_str() {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            "diagonal45" | "slash" => Some(Self::Diagonal45),
            "diagonal135" | "backslash" => Some(Self::Diagonal135),
            "brick" => Some(Self::Brick),
            "polkadot" | "polka_dot" => Some(Self::PolkaDot),
            "checker" | "checkerboard" => Some(Self::Checker),
            _ => None,
        }
    }

    /// Default tile pitch in CSS px for crisp vector hatching.
    pub const fn default_tile_px(self) -> f64 {
        match self {
            Self::NarrowHorizontal
            | Self::NarrowVertical
            | Self::SmallGrid
            | Self::SmallChecker => 6.0,
            Self::Percent5
            | Self::Percent10
            | Self::Percent20
            | Self::Percent25
            | Self::Percent30
            | Self::Percent40
            | Self::Percent50
            | Self::Percent60
            | Self::Percent70
            | Self::Percent75
            | Self::Percent80
            | Self::Percent90 => 8.0,
            Self::LargeGrid | Self::Checker | Self::Brick | Self::Plaid | Self::Sphere => 14.0,
            _ => 10.0,
        }
    }

    /// Nominal foreground coverage ratio in `(0.0, 1.0)` for density verification.
    pub const fn nominal_density(self) -> f64 {
        match self {
            Self::Percent5 => 0.05,
            Self::Percent10 => 0.10,
            Self::Percent20 => 0.20,
            Self::Percent25 => 0.25,
            Self::Percent30 => 0.30,
            Self::Percent40 => 0.40,
            Self::Percent50 => 0.50,
            Self::Percent60 => 0.60,
            Self::Percent70 => 0.70,
            Self::Percent75 => 0.75,
            Self::Percent80 => 0.80,
            Self::Percent90 => 0.90,
            Self::LightHorizontal
            | Self::LightVertical
            | Self::LightDiagonal45
            | Self::LightDiagonal135 => 0.16,
            Self::DarkHorizontal
            | Self::DarkVertical
            | Self::WideDiagonal45
            | Self::WideDiagonal135 => 0.46,
            Self::Plaid | Self::Trellis | Self::Sphere => 0.52,
            Self::Checker | Self::SmallChecker => 0.50,
            _ => 0.28,
        }
    }

    /// Map to the closest legacy 6-style [`HatchStyle`] fallback for simple backends.
    pub const fn to_legacy_hatch_style(self) -> HatchStyle {
        match self {
            Self::Horizontal
            | Self::LightHorizontal
            | Self::DarkHorizontal
            | Self::NarrowHorizontal
            | Self::DashedHorizontal
            | Self::Brick
            | Self::ZigZag
            | Self::WavePattern => HatchStyle::Horizontal,
            Self::Vertical
            | Self::LightVertical
            | Self::DarkVertical
            | Self::NarrowVertical
            | Self::DashedVertical => HatchStyle::Vertical,
            Self::Diagonal45
            | Self::WideDiagonal45
            | Self::LightDiagonal45
            | Self::DashedDiagonal45
            | Self::DiagonalBrick => HatchStyle::Slash,
            Self::Diagonal135
            | Self::WideDiagonal135
            | Self::LightDiagonal135
            | Self::DashedDiagonal135
            | Self::Shingle => HatchStyle::BackSlash,
            Self::DiagonalCross | Self::DottedDiamond | Self::Weave | Self::Trellis => {
                HatchStyle::CrossDiagonal
            }
            _ => HatchStyle::Cross,
        }
    }
}

/// Complete specification for a 48-pattern hatch fill.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HatchPatternSpec {
    pub kind: HatchPatternKind,
    pub foreground: PaintColor,
    pub background: Option<PaintColor>,
    /// Tile pitch in px (`<= 0.0` uses `kind.default_tile_px()`).
    pub tile_size_px: f64,
    /// Stroke width multiplier for line-based hatches (`1.0` default).
    pub stroke_scale: f64,
}

impl HatchPatternSpec {
    pub fn new(
        kind: HatchPatternKind,
        foreground: PaintColor,
        background: Option<PaintColor>,
    ) -> Self {
        Self {
            kind,
            foreground,
            background,
            tile_size_px: kind.default_tile_px(),
            stroke_scale: 1.0,
        }
    }
}

/// Generate vector [`PaintCommand`]s for a single tile cell at `(ox, oy)` of size `s × s`.
pub fn generate_hatch_tile_commands(
    kind: HatchPatternKind,
    ox: f64,
    oy: f64,
    s: f64,
    fg: PaintColor,
    stroke_scale: f64,
    out: &mut Vec<PaintCommand>,
) {
    let scale = if stroke_scale.is_finite() {
        stroke_scale.clamp(0.3, 4.0)
    } else {
        1.0
    };
    let lw_thin = (s * 0.09 * scale).clamp(0.45, 3.0);
    let lw_med = (s * 0.14 * scale).clamp(0.75, 4.5);
    let lw_thick = (s * 0.28 * scale).clamp(1.2, 6.0);

    let line = |x1: f64, y1: f64, x2: f64, y2: f64, w: f64| PaintCommand::StrokeLine {
        x1,
        y1,
        x2,
        y2,
        stroke: StrokeStyle::solid(w),
        color: fg,
        border_style: BorderLineStyle::Solid,
    };
    let rect_fill = |x: f64, y: f64, w: f64, h: f64| PaintCommand::FillRect {
        rect: RectPx {
            x,
            y,
            width: w.max(0.0),
            height: h.max(0.0),
        },
        brush: PaintBrush::Solid(fg),
    };
    let dot = |cx: f64, cy: f64, r: f64| PaintCommand::DrawEllipse {
        cx,
        cy,
        rx: r.max(0.35),
        ry: r.max(0.35),
        fill: Some(PaintBrush::Solid(fg)),
        stroke: None,
    };

    match kind {
        HatchPatternKind::Percent5
        | HatchPatternKind::Percent10
        | HatchPatternKind::Percent20
        | HatchPatternKind::Percent25
        | HatchPatternKind::Percent30
        | HatchPatternKind::Percent40
        | HatchPatternKind::Percent50
        | HatchPatternKind::Percent60
        | HatchPatternKind::Percent70
        | HatchPatternKind::Percent75
        | HatchPatternKind::Percent80
        | HatchPatternKind::Percent90 => {
            // Ordered Bayer-like 4×4 stipple matrix so coverage grows monotonically from 5% to 90%.
            let density = kind.nominal_density();
            let active_cells = ((density * 16.0).round() as usize).clamp(1, 15);
            const BAYER4: [(usize, usize); 16] = [
                (0, 0),
                (2, 2),
                (2, 0),
                (0, 2),
                (1, 1),
                (3, 3),
                (3, 1),
                (1, 3),
                (1, 0),
                (3, 2),
                (3, 0),
                (1, 2),
                (0, 1),
                (2, 3),
                (2, 1),
                (0, 3),
            ];
            let cell = s * 0.25;
            for &(gx, gy) in BAYER4.iter().take(active_cells) {
                out.push(rect_fill(
                    ox + (gx as f64) * cell,
                    oy + (gy as f64) * cell,
                    cell,
                    cell,
                ));
            }
        }
        HatchPatternKind::Horizontal => {
            out.push(line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, lw_med));
        }
        HatchPatternKind::LightHorizontal => {
            out.push(line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, lw_thin));
        }
        HatchPatternKind::DarkHorizontal => {
            out.push(line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, lw_thick));
        }
        HatchPatternKind::NarrowHorizontal => {
            out.push(line(ox, oy + s * 0.25, ox + s, oy + s * 0.25, lw_thin));
            out.push(line(ox, oy + s * 0.75, ox + s, oy + s * 0.75, lw_thin));
        }
        HatchPatternKind::Vertical => {
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s, lw_med));
        }
        HatchPatternKind::LightVertical => {
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s, lw_thin));
        }
        HatchPatternKind::DarkVertical => {
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s, lw_thick));
        }
        HatchPatternKind::NarrowVertical => {
            out.push(line(ox + s * 0.25, oy, ox + s * 0.25, oy + s, lw_thin));
            out.push(line(ox + s * 0.75, oy, ox + s * 0.75, oy + s, lw_thin));
        }
        HatchPatternKind::Diagonal45 => {
            out.push(line(ox, oy + s, ox + s, oy, lw_med));
        }
        HatchPatternKind::LightDiagonal45 => {
            out.push(line(ox, oy + s, ox + s, oy, lw_thin));
        }
        HatchPatternKind::WideDiagonal45 => {
            out.push(line(ox, oy + s, ox + s, oy, lw_thick));
        }
        HatchPatternKind::Diagonal135 => {
            out.push(line(ox, oy, ox + s, oy + s, lw_med));
        }
        HatchPatternKind::LightDiagonal135 => {
            out.push(line(ox, oy, ox + s, oy + s, lw_thin));
        }
        HatchPatternKind::WideDiagonal135 => {
            out.push(line(ox, oy, ox + s, oy + s, lw_thick));
        }
        HatchPatternKind::DashedHorizontal => {
            out.push(line(
                ox + s * 0.1,
                oy + s * 0.25,
                ox + s * 0.6,
                oy + s * 0.25,
                lw_thin,
            ));
            out.push(line(
                ox + s * 0.5,
                oy + s * 0.75,
                ox + s,
                oy + s * 0.75,
                lw_thin,
            ));
        }
        HatchPatternKind::DashedVertical => {
            out.push(line(
                ox + s * 0.25,
                oy + s * 0.1,
                ox + s * 0.25,
                oy + s * 0.6,
                lw_thin,
            ));
            out.push(line(
                ox + s * 0.75,
                oy + s * 0.5,
                ox + s * 0.75,
                oy + s,
                lw_thin,
            ));
        }
        HatchPatternKind::DashedDiagonal45 => {
            out.push(line(
                ox + s * 0.15,
                oy + s * 0.85,
                ox + s * 0.65,
                oy + s * 0.35,
                lw_thin,
            ));
        }
        HatchPatternKind::DashedDiagonal135 => {
            out.push(line(
                ox + s * 0.15,
                oy + s * 0.15,
                ox + s * 0.65,
                oy + s * 0.65,
                lw_thin,
            ));
        }
        HatchPatternKind::Cross | HatchPatternKind::SmallGrid | HatchPatternKind::LargeGrid => {
            let w = if kind == HatchPatternKind::SmallGrid {
                lw_thin
            } else {
                lw_med
            };
            out.push(line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, w));
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s, w));
        }
        HatchPatternKind::DiagonalCross => {
            out.push(line(ox, oy, ox + s, oy + s, lw_med));
            out.push(line(ox, oy + s, ox + s, oy, lw_med));
        }
        HatchPatternKind::DottedGrid => {
            let r = (s * 0.08).clamp(0.4, 1.8);
            for i in 0..4 {
                let d = (i as f64) * s * 0.25 + s * 0.125;
                out.push(dot(ox + d, oy + s * 0.5, r));
                out.push(dot(ox + s * 0.5, oy + d, r));
            }
        }
        HatchPatternKind::DottedDiamond => {
            let r = (s * 0.08).clamp(0.4, 1.8);
            let pts = [
                (0.5, 0.0),
                (0.75, 0.25),
                (1.0, 0.5),
                (0.75, 0.75),
                (0.5, 1.0),
                (0.25, 0.75),
                (0.0, 0.5),
                (0.25, 0.25),
            ];
            for (u, v) in pts {
                out.push(dot(ox + u * s, oy + v * s, r));
            }
        }
        HatchPatternKind::Checker | HatchPatternKind::SmallChecker => {
            let h = s * 0.5;
            out.push(rect_fill(ox, oy, h, h));
            out.push(rect_fill(ox + h, oy + h, h, h));
        }
        HatchPatternKind::Brick => {
            out.push(line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, lw_thin));
            out.push(line(ox, oy + s, ox + s, oy + s, lw_thin));
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s * 0.5, lw_thin));
            out.push(line(ox, oy + s * 0.5, ox, oy + s, lw_thin));
        }
        HatchPatternKind::DiagonalBrick => {
            out.push(line(ox, oy + s, ox + s, oy, lw_thin));
            out.push(line(ox + s * 0.5, oy + s * 0.5, ox + s, oy + s, lw_thin));
        }
        HatchPatternKind::Weave => {
            out.push(line(ox, oy + s * 0.5, ox + s * 0.5, oy, lw_med));
            out.push(line(ox + s * 0.5, oy + s, ox + s, oy + s * 0.5, lw_med));
            out.push(line(
                ox + s * 0.25,
                oy + s * 0.25,
                ox + s * 0.75,
                oy + s * 0.75,
                lw_med,
            ));
        }
        HatchPatternKind::Plaid => {
            let half_alpha = fg.with_alpha(fg.a / 2);
            out.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: ox,
                    y: oy,
                    width: s,
                    height: s * 0.45,
                },
                brush: PaintBrush::Solid(half_alpha),
            });
            out.push(PaintCommand::FillRect {
                rect: RectPx {
                    x: ox,
                    y: oy,
                    width: s * 0.45,
                    height: s,
                },
                brush: PaintBrush::Solid(half_alpha),
            });
            out.push(rect_fill(ox, oy, s * 0.45, s * 0.45));
        }
        HatchPatternKind::Shingle => {
            out.push(line(
                ox,
                oy + s * 0.25,
                ox + s * 0.5,
                oy + s * 0.75,
                lw_thin,
            ));
            out.push(line(
                ox + s * 0.5,
                oy + s * 0.75,
                ox + s,
                oy + s * 0.5,
                lw_thin,
            ));
            out.push(line(ox + s * 0.5, oy, ox + s * 0.5, oy + s * 0.75, lw_thin));
        }
        HatchPatternKind::Trellis => {
            let h = s * 0.5;
            let p = VectorPath::from_polygon(
                &[
                    (ox + h, oy),
                    (ox + s, oy + h),
                    (ox + h, oy + s),
                    (ox, oy + h),
                ],
                true,
            );
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: StrokeStyle::solid(lw_med),
                color: fg,
            });
        }
        HatchPatternKind::ZigZag => {
            let mut p = VectorPath::with_capacity(5);
            p.move_to(ox, oy + s * 0.65)
                .line_to(ox + s * 0.25, oy + s * 0.25)
                .line_to(ox + s * 0.50, oy + s * 0.65)
                .line_to(ox + s * 0.75, oy + s * 0.25)
                .line_to(ox + s, oy + s * 0.65);
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: StrokeStyle::solid(lw_thin),
                color: fg,
            });
        }
        HatchPatternKind::WavePattern => {
            let wave =
                VectorPath::from_wave_line(ox, oy + s * 0.5, ox + s, oy + s * 0.5, s * 0.20, s);
            out.push(PaintCommand::StrokePath {
                path: wave,
                stroke: StrokeStyle::solid(lw_thin),
                color: fg,
            });
        }
        HatchPatternKind::PolkaDot => {
            let r = (s * 0.17).clamp(0.8, 3.5);
            out.push(dot(ox + s * 0.25, oy + s * 0.25, r));
            out.push(dot(ox + s * 0.75, oy + s * 0.75, r));
        }
        HatchPatternKind::Sphere => {
            let r = (s * 0.36).clamp(1.2, 6.0);
            let cx = ox + s * 0.5;
            let cy = oy + s * 0.5;
            out.push(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx: r,
                ry: r,
                fill: Some(PaintBrush::RadialGradient {
                    cx,
                    cy,
                    r,
                    fx: cx - r * 0.35,
                    fy: cy - r * 0.35,
                    stops: vec![
                        GradientStop::new(0.0, fg.lighten(0.65)),
                        GradientStop::new(0.65, fg),
                        GradientStop::new(1.0, fg.darken(0.35)),
                    ],
                    spread: SpreadMode::Pad,
                }),
                stroke: None,
            });
        }
    }
}

/// Emit a complete clipped 48-pattern hatch fill for `path` inside `bounds`.
///
/// Always emits strictly balanced `PushClip` / `PopClip` commands and caps grid density
/// so arbitrarily large shapes stay fast and bounded.
pub fn emit_hatch_pattern_fill(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &HatchPatternSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || !bounds.width.is_finite() || !bounds.height.is_finite() {
        return;
    }
    if bounds.width <= 1e-6 || bounds.height <= 1e-6 {
        return;
    }

    // Background base coat if requested.
    if let Some(bg) = spec.background
        && bg.a > 0
    {
        out.push(PaintCommand::FillPath {
            path: path.clone(),
            fill_rule,
            brush: PaintBrush::Solid(bg),
        });
    }

    let base_tile = if spec.tile_size_px.is_finite() && spec.tile_size_px > 1.0 {
        spec.tile_size_px
    } else {
        spec.kind.default_tile_px()
    };
    // Cap to at most 40x40 tiles so Paint IR command streams stay crisp & compact.
    let tile_px = base_tile
        .max(bounds.width / 40.0)
        .max(bounds.height / 40.0)
        .max(2.0);
    let cols = ((bounds.width / tile_px).ceil() as usize).clamp(1, 40);
    let rows = ((bounds.height / tile_px).ceil() as usize).clamp(1, 40);

    out.push(PaintCommand::PushClip {
        shape: ClipShape::VectorPath {
            path: path.clone(),
            fill_rule,
        },
    });
    for row in 0..rows {
        let oy = bounds.y + (row as f64) * tile_px;
        for col in 0..cols {
            let ox = bounds.x + (col as f64) * tile_px;
            generate_hatch_tile_commands(
                spec.kind,
                ox,
                oy,
                tile_px,
                spec.foreground,
                spec.stroke_scale,
                out,
            );
        }
    }
    out.push(PaintCommand::PopClip);
}

/// Deterministic 8×8 foreground bitmask (`true` = foreground, `false` = background) for any
/// of the 48 [`HatchPatternKind`]s — useful for raster pattern tiling and density verification.
pub fn hatch_pattern_mask_8x8(kind: HatchPatternKind) -> [u8; 8] {
    match kind {
        HatchPatternKind::Percent5 => [0x80, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00],
        HatchPatternKind::Percent10 => [0x80, 0x00, 0x20, 0x00, 0x08, 0x00, 0x02, 0x00],
        HatchPatternKind::Percent20 => [0x88, 0x00, 0x22, 0x00, 0x88, 0x00, 0x22, 0x00],
        HatchPatternKind::Percent25 => [0x88, 0x22, 0x88, 0x22, 0x88, 0x22, 0x88, 0x22],
        HatchPatternKind::Percent30 => [0xAA, 0x00, 0x55, 0x00, 0xAA, 0x22, 0x55, 0x00],
        HatchPatternKind::Percent40 => [0xAA, 0x44, 0xAA, 0x11, 0xAA, 0x44, 0xAA, 0x11],
        HatchPatternKind::Percent50 => [0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55, 0xAA, 0x55],
        HatchPatternKind::Percent60 => [0xAA, 0x77, 0xAA, 0xDD, 0xAA, 0x77, 0xAA, 0xDD],
        HatchPatternKind::Percent70 => [0xEE, 0x55, 0xBB, 0xFF, 0xEE, 0x55, 0xBB, 0x55],
        HatchPatternKind::Percent75 => [0x77, 0xDD, 0x77, 0xDD, 0x77, 0xDD, 0x77, 0xDD],
        HatchPatternKind::Percent80 => [0x77, 0xFF, 0xDD, 0xFF, 0x77, 0xFF, 0xDD, 0xFF],
        HatchPatternKind::Percent90 => [0x7F, 0xFF, 0xDF, 0xFF, 0xF7, 0xFF, 0xFD, 0xFF],
        HatchPatternKind::Horizontal => [0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0xFF],
        HatchPatternKind::LightHorizontal => [0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0x00],
        HatchPatternKind::DarkHorizontal => [0xFF, 0xFF, 0x00, 0x00, 0xFF, 0xFF, 0x00, 0x00],
        HatchPatternKind::NarrowHorizontal => [0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00, 0xFF, 0x00],
        HatchPatternKind::Vertical => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11],
        HatchPatternKind::LightVertical => [0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08, 0x08],
        HatchPatternKind::DarkVertical => [0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC, 0xCC],
        HatchPatternKind::NarrowVertical => [0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA],
        HatchPatternKind::Diagonal45 => [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80],
        HatchPatternKind::Diagonal135 => [0x80, 0x40, 0x20, 0x10, 0x08, 0x04, 0x02, 0x01],
        HatchPatternKind::WideDiagonal45 => [0x03, 0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x81],
        HatchPatternKind::WideDiagonal135 => [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x03, 0x81],
        HatchPatternKind::LightDiagonal45 => [0x11, 0x22, 0x44, 0x88, 0x11, 0x22, 0x44, 0x88],
        HatchPatternKind::LightDiagonal135 => [0x88, 0x44, 0x22, 0x11, 0x88, 0x44, 0x22, 0x11],
        HatchPatternKind::DashedHorizontal => [0xF0, 0x00, 0x00, 0x00, 0x0F, 0x00, 0x00, 0x00],
        HatchPatternKind::DashedVertical => [0x80, 0x80, 0x80, 0x80, 0x08, 0x08, 0x08, 0x08],
        HatchPatternKind::DashedDiagonal45 => [0x00, 0x02, 0x04, 0x08, 0x10, 0x00, 0x00, 0x00],
        HatchPatternKind::DashedDiagonal135 => [0x00, 0x40, 0x20, 0x10, 0x08, 0x00, 0x00, 0x00],
        HatchPatternKind::Cross => [0x08, 0x08, 0x08, 0xFF, 0x08, 0x08, 0x08, 0x08],
        HatchPatternKind::DiagonalCross => [0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81],
        HatchPatternKind::SmallGrid => [0xFF, 0x88, 0x88, 0x88, 0xFF, 0x88, 0x88, 0x88],
        HatchPatternKind::LargeGrid => [0xFF, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80],
        HatchPatternKind::DottedGrid => [0xAA, 0x00, 0x80, 0x00, 0x80, 0x00, 0x80, 0x00],
        HatchPatternKind::DottedDiamond => [0x10, 0x00, 0x44, 0x00, 0x01, 0x00, 0x44, 0x00],
        HatchPatternKind::Checker => [0xF0, 0xF0, 0xF0, 0xF0, 0x0F, 0x0F, 0x0F, 0x0F],
        HatchPatternKind::SmallChecker => [0xCC, 0xCC, 0x33, 0x33, 0xCC, 0xCC, 0x33, 0x33],
        HatchPatternKind::Brick => [0xFF, 0x08, 0x08, 0x08, 0xFF, 0x80, 0x80, 0x80],
        HatchPatternKind::DiagonalBrick => [0x80, 0x40, 0x20, 0x10, 0x18, 0x0C, 0x06, 0x03],
        HatchPatternKind::Weave => [0x88, 0x54, 0x22, 0x45, 0x88, 0x14, 0x22, 0x51],
        HatchPatternKind::Plaid => [0xF0, 0xFA, 0xF0, 0xFA, 0xAA, 0x55, 0xAA, 0x55],
        HatchPatternKind::Shingle => [0x80, 0x40, 0x20, 0x10, 0x0F, 0x10, 0x10, 0x10],
        HatchPatternKind::Trellis => [0x18, 0x24, 0x42, 0x81, 0x81, 0x42, 0x24, 0x18],
        HatchPatternKind::ZigZag => [0x00, 0x18, 0x24, 0x42, 0x81, 0x00, 0x00, 0x00],
        HatchPatternKind::WavePattern => [0x00, 0x38, 0x44, 0x82, 0x01, 0x00, 0x00, 0x00],
        HatchPatternKind::PolkaDot => [0x60, 0x60, 0x00, 0x00, 0x06, 0x06, 0x00, 0x00],
        HatchPatternKind::Sphere => [0x3C, 0x7E, 0x6E, 0x7E, 0x7E, 0x7E, 0x3C, 0x00],
    }
}

// ── Multi-Stop Gradients (Linear / Radial / Path / Rectangular / Conical) ───

/// Rich DrawingML / Hancom gradient geometry kind.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ProGradientKind {
    /// Linear gradient with angle in degrees (`0°` = left-to-right, `90°` = top-to-bottom).
    Linear {
        angle_deg: f64,
        #[serde(default)]
        scaled: bool,
    },
    /// Radial gradient with normalized center `(cx, cy)`, focus point `(fx, fy)`, and radius scale.
    Radial {
        center_x: f64,
        center_y: f64,
        focus_x: f64,
        focus_y: f64,
        radius_scale: f64,
    },
    /// DrawingML shape-following `path="shape"` gradient radiating from normalized focus point.
    Path {
        focus_x: f64,
        focus_y: f64,
        steps: usize,
    },
    /// DrawingML `path="rect"` rectangular gradient radiating from normalized focus point.
    Rectangular {
        focus_x: f64,
        focus_y: f64,
        steps: usize,
    },
    /// Angular / conical sweep gradient around normalized center `(cx, cy)`.
    Conical {
        center_x: f64,
        center_y: f64,
        start_angle_deg: f64,
    },
}

/// Complete multi-stop gradient specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProGradientSpec {
    pub kind: ProGradientKind,
    pub stops: Vec<GradientStop>,
    #[serde(default)]
    pub spread: SpreadMode,
}

impl ProGradientSpec {
    pub fn linear(angle_deg: f64, stops: Vec<GradientStop>) -> Self {
        Self {
            kind: ProGradientKind::Linear {
                angle_deg,
                scaled: true,
            },
            stops,
            spread: SpreadMode::Pad,
        }
    }

    pub fn radial(focus_x: f64, focus_y: f64, stops: Vec<GradientStop>) -> Self {
        Self {
            kind: ProGradientKind::Radial {
                center_x: 0.5,
                center_y: 0.5,
                focus_x,
                focus_y,
                radius_scale: 0.72,
            },
            stops,
            spread: SpreadMode::Pad,
        }
    }

    pub fn path_follow(focus_x: f64, focus_y: f64, stops: Vec<GradientStop>) -> Self {
        Self {
            kind: ProGradientKind::Path {
                focus_x,
                focus_y,
                steps: 14,
            },
            stops,
            spread: SpreadMode::Pad,
        }
    }

    pub fn rectangular(focus_x: f64, focus_y: f64, stops: Vec<GradientStop>) -> Self {
        Self {
            kind: ProGradientKind::Rectangular {
                focus_x,
                focus_y,
                steps: 14,
            },
            stops,
            spread: SpreadMode::Pad,
        }
    }
}

/// Sanitize and sort gradient stops, ensuring non-empty output with offsets in `[0.0, 1.0]`.
pub fn normalize_gradient_stops(stops: &[GradientStop]) -> Vec<GradientStop> {
    let mut out: Vec<GradientStop> = stops
        .iter()
        .map(|s| GradientStop {
            offset: if s.offset.is_finite() {
                s.offset.clamp(0.0, 1.0)
            } else {
                0.0
            },
            color: s.color,
        })
        .collect();
    if out.is_empty() {
        return vec![
            GradientStop::new(0.0, PaintColor::WHITE),
            GradientStop::new(1.0, PaintColor::BLACK),
        ];
    }
    if out.len() == 1 {
        let c = out[0].color;
        return vec![GradientStop::new(0.0, c), GradientStop::new(1.0, c)];
    }
    out.sort_by(|a, b| a.offset.total_cmp(&b.offset));
    out
}

/// Emit a [`ProGradientSpec`] fill onto `path` inside `bounds`.
pub fn emit_pro_gradient_fill(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &ProGradientSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || !bounds.width.is_finite() || !bounds.height.is_finite() {
        return;
    }
    if bounds.width <= 1e-6 || bounds.height <= 1e-6 {
        return;
    }

    let stops = normalize_gradient_stops(&spec.stops);

    match spec.kind {
        ProGradientKind::Linear { angle_deg, .. } => {
            let ang = if angle_deg.is_finite() {
                angle_deg
            } else {
                0.0
            };
            let mut brush = PaintBrush::linear_from_angle(bounds, ang, stops);
            if let PaintBrush::LinearGradient { spread, .. } = &mut brush {
                *spread = spec.spread;
            }
            out.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule,
                brush,
            });
        }
        ProGradientKind::Radial {
            center_x,
            center_y,
            focus_x,
            focus_y,
            radius_scale,
        } => {
            let cx = bounds.x + bounds.width * center_x.clamp(0.0, 1.0);
            let cy = bounds.y + bounds.height * center_y.clamp(0.0, 1.0);
            let r =
                (bounds.width.hypot(bounds.height) * 0.5 * radius_scale.clamp(0.05, 2.0)).max(1.0);
            let raw_fx = bounds.x + bounds.width * focus_x.clamp(0.0, 1.0);
            let raw_fy = bounds.y + bounds.height * focus_y.clamp(0.0, 1.0);
            // Keep focal point strictly inside radius for SVG/PDF radial gradient validity.
            let dfx = raw_fx - cx;
            let dfy = raw_fy - cy;
            let dist = dfx.hypot(dfy);
            let max_f = r * 0.94;
            let (fx, fy) = if dist > max_f && dist > 1e-9 {
                (cx + dfx * (max_f / dist), cy + dfy * (max_f / dist))
            } else {
                (raw_fx, raw_fy)
            };
            out.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule,
                brush: PaintBrush::RadialGradient {
                    cx,
                    cy,
                    r,
                    fx,
                    fy,
                    stops,
                    spread: spec.spread,
                },
            });
        }
        ProGradientKind::Path {
            focus_x,
            focus_y,
            steps,
        } => {
            // Shape-following concentric rings shrinking toward the focus anchor.
            let fx = bounds.x + bounds.width * focus_x.clamp(0.0, 1.0);
            let fy = bounds.y + bounds.height * focus_y.clamp(0.0, 1.0);
            let ring_count = steps.clamp(4, 32);
            out.push(PaintCommand::PushClip {
                shape: ClipShape::VectorPath {
                    path: path.clone(),
                    fill_rule,
                },
            });
            for i in 0..ring_count {
                let t_outer = 1.0 - (i as f64) / (ring_count as f64);
                let scale = t_outer.max(0.02);
                let m = Transform2D::translate(fx, fy)
                    .compose(&Transform2D::scale(scale, scale))
                    .compose(&Transform2D::translate(-fx, -fy));
                let ring_path = path.transform(&m);
                let color = sample_gradient_stops(&stops, t_outer);
                out.push(PaintCommand::FillPath {
                    path: ring_path,
                    fill_rule,
                    brush: PaintBrush::Solid(color),
                });
            }
            out.push(PaintCommand::PopClip);
        }
        ProGradientKind::Rectangular {
            focus_x,
            focus_y,
            steps,
        } => {
            let fx_n = focus_x.clamp(0.0, 1.0);
            let fy_n = focus_y.clamp(0.0, 1.0);
            if (fx_n - 0.5).abs() <= 0.02 && (fy_n - 0.5).abs() <= 0.02 {
                // Centered rectangular gradient uses native SquareGradient brush directly.
                out.push(PaintCommand::FillPath {
                    path: path.clone(),
                    fill_rule,
                    brush: PaintBrush::SquareGradient {
                        rect: bounds,
                        stops,
                    },
                });
            } else {
                // Off-center rectangular focus gradient via clipped concentric boxes.
                let fx = bounds.x + bounds.width * fx_n;
                let fy = bounds.y + bounds.height * fy_n;
                let ring_count = steps.clamp(4, 32);
                out.push(PaintCommand::PushClip {
                    shape: ClipShape::VectorPath {
                        path: path.clone(),
                        fill_rule,
                    },
                });
                for i in 0..ring_count {
                    let t = 1.0 - (i as f64) / (ring_count as f64);
                    let rx = fx + (bounds.x - fx) * t;
                    let ry = fy + (bounds.y - fy) * t;
                    let rx2 = fx + (bounds.x + bounds.width - fx) * t;
                    let ry2 = fy + (bounds.y + bounds.height - fy) * t;
                    let color = sample_gradient_stops(&stops, t);
                    out.push(PaintCommand::FillRect {
                        rect: RectPx {
                            x: rx.min(rx2),
                            y: ry.min(ry2),
                            width: (rx2 - rx).abs(),
                            height: (ry2 - ry).abs(),
                        },
                        brush: PaintBrush::Solid(color),
                    });
                }
                out.push(PaintCommand::PopClip);
            }
        }
        ProGradientKind::Conical {
            center_x,
            center_y,
            start_angle_deg,
        } => {
            let cx = bounds.x + bounds.width * center_x.clamp(0.0, 1.0);
            let cy = bounds.y + bounds.height * center_y.clamp(0.0, 1.0);
            let start_rad = if start_angle_deg.is_finite() {
                start_angle_deg.to_radians()
            } else {
                0.0
            };
            out.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule,
                brush: PaintBrush::ConicalGradient {
                    cx,
                    cy,
                    start_angle: start_rad,
                    stops,
                },
            });
        }
    }
}

// ── Image Fill (Tile / Stretch / Contain / Cover + srcRect / fillRect) ──────

/// Normalized edge inset/crop rectangle (`left`, `top`, `right`, `bottom` fractions in `[0, 0.95]`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedCropRect {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl NormalizedCropRect {
    pub const fn new(left: f64, top: f64, right: f64, bottom: f64) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn is_zero(self) -> bool {
        self.left.abs() <= 1e-6
            && self.top.abs() <= 1e-6
            && self.right.abs() <= 1e-6
            && self.bottom.abs() <= 1e-6
    }

    /// Apply this inset to `rect`, guaranteeing strictly non-negative width & height.
    pub fn inset_rect(self, rect: RectPx) -> RectPx {
        let l = sanitize_unit(self.left).clamp(0.0, 0.92);
        let r = sanitize_unit(self.right).clamp(0.0, 0.92);
        let t = sanitize_unit(self.top).clamp(0.0, 0.92);
        let b = sanitize_unit(self.bottom).clamp(0.0, 0.92);
        let h_rem = (1.0 - l - r).max(0.04);
        let v_rem = (1.0 - t - b).max(0.04);
        RectPx {
            x: rect.x + rect.width * l,
            y: rect.y + rect.height * t,
            width: rect.width * h_rem,
            height: rect.height * v_rem,
        }
    }

    /// Convert to a normalized `[0..1]` source crop rect if non-zero.
    pub fn to_source_crop_rect(self) -> Option<RectPx> {
        if self.is_zero() {
            return None;
        }
        Some(self.inset_rect(RectPx {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }))
    }
}

#[inline]
fn sanitize_unit(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Image fill placement mode matching DrawingML `<a:stretch>` and `<a:tile>`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum ImageFillPlacement {
    Stretch,
    Contain {
        intrinsic_width: f64,
        intrinsic_height: f64,
    },
    Cover {
        intrinsic_width: f64,
        intrinsic_height: f64,
    },
    Tile {
        tile_width_px: f64,
        tile_height_px: f64,
        offset_x_px: f64,
        offset_y_px: f64,
        flip_x: bool,
        flip_y: bool,
    },
}

/// Reference to an image resource for [`ProImageFillSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "camelCase")]
pub enum ProImageSource {
    Resource(ImageResourceId),
    InlineBase64 { mime: String, data_base64: String },
}

/// Complete DrawingML / Hancom image fill with `srcRect`, `fillRect`, tiling, and opacity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProImageFillSpec {
    pub source: ProImageSource,
    #[serde(default)]
    pub src_rect: NormalizedCropRect,
    #[serde(default)]
    pub fill_rect: NormalizedCropRect,
    pub placement: ImageFillPlacement,
    #[serde(default = "default_img_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub effect: ImageEffectSpec,
}

const fn default_img_opacity() -> f32 {
    1.0
}

/// Compute the destination rectangle(s) and optional flip flags for an image fill.
pub fn compute_image_fill_tiles(
    bounds: RectPx,
    spec: &ProImageFillSpec,
) -> Vec<(RectPx, bool, bool)> {
    if !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || bounds.width <= 1e-6
        || bounds.height <= 1e-6
    {
        return Vec::new();
    }
    let dst = spec.fill_rect.inset_rect(bounds);
    match spec.placement {
        ImageFillPlacement::Stretch => vec![(dst, false, false)],
        ImageFillPlacement::Contain {
            intrinsic_width,
            intrinsic_height,
        } => {
            let iw = intrinsic_width.max(1.0);
            let ih = intrinsic_height.max(1.0);
            let scale = (dst.width / iw).min(dst.height / ih);
            let w = iw * scale;
            let h = ih * scale;
            vec![(
                RectPx {
                    x: dst.x + (dst.width - w) * 0.5,
                    y: dst.y + (dst.height - h) * 0.5,
                    width: w,
                    height: h,
                },
                false,
                false,
            )]
        }
        ImageFillPlacement::Cover {
            intrinsic_width,
            intrinsic_height,
        } => {
            let iw = intrinsic_width.max(1.0);
            let ih = intrinsic_height.max(1.0);
            let scale = (dst.width / iw).max(dst.height / ih);
            let w = iw * scale;
            let h = ih * scale;
            vec![(
                RectPx {
                    x: dst.x + (dst.width - w) * 0.5,
                    y: dst.y + (dst.height - h) * 0.5,
                    width: w,
                    height: h,
                },
                false,
                false,
            )]
        }
        ImageFillPlacement::Tile {
            tile_width_px,
            tile_height_px,
            offset_x_px,
            offset_y_px,
            flip_x,
            flip_y,
        } => {
            let tw = if tile_width_px.is_finite() && tile_width_px > 2.0 {
                tile_width_px
            } else {
                dst.width.max(8.0)
            }
            .max(dst.width / 24.0);
            let th = if tile_height_px.is_finite() && tile_height_px > 2.0 {
                tile_height_px
            } else {
                dst.height.max(8.0)
            }
            .max(dst.height / 24.0);
            let ox = if offset_x_px.is_finite() {
                offset_x_px.rem_euclid(tw) - tw
            } else {
                0.0
            };
            let oy = if offset_y_px.is_finite() {
                offset_y_px.rem_euclid(th) - th
            } else {
                0.0
            };
            let cols = (((dst.width - ox) / tw).ceil() as usize).clamp(1, 26);
            let rows = (((dst.height - oy) / th).ceil() as usize).clamp(1, 26);
            let mut tiles = Vec::with_capacity(cols * rows);
            for r in 0..rows {
                for c in 0..cols {
                    let tx = dst.x + ox + (c as f64) * tw;
                    let ty = dst.y + oy + (r as f64) * th;
                    let fx = flip_x && (c % 2 == 1);
                    let fy = flip_y && (r % 2 == 1);
                    tiles.push((
                        RectPx {
                            x: tx,
                            y: ty,
                            width: tw,
                            height: th,
                        },
                        fx,
                        fy,
                    ));
                }
            }
            tiles
        }
    }
}

/// Emit clipped image fill commands for `path` inside `bounds`.
pub fn emit_pro_image_fill(
    path: &VectorPath,
    fill_rule: FillRule,
    bounds: RectPx,
    spec: &ProImageFillSpec,
    out: &mut Vec<PaintCommand>,
) {
    let tiles = compute_image_fill_tiles(bounds, spec);
    if path.is_empty() || tiles.is_empty() {
        return;
    }
    let opacity = if spec.opacity.is_finite() {
        spec.opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let crop = spec.src_rect.to_source_crop_rect();

    out.push(PaintCommand::PushClip {
        shape: ClipShape::VectorPath {
            path: path.clone(),
            fill_rule,
        },
    });
    for (tile_rect, flip_x, flip_y) in tiles {
        let needs_flip = flip_x || flip_y;
        if needs_flip {
            let cx = tile_rect.x + tile_rect.width * 0.5;
            let cy = tile_rect.y + tile_rect.height * 0.5;
            let sx = if flip_x { -1.0 } else { 1.0 };
            let sy = if flip_y { -1.0 } else { 1.0 };
            let m = Transform2D::translate(cx, cy)
                .compose(&Transform2D::scale(sx, sy))
                .compose(&Transform2D::translate(-cx, -cy));
            out.push(PaintCommand::Save);
            out.push(PaintCommand::ConcatTransform(m));
        }
        match &spec.source {
            ProImageSource::Resource(id) => {
                out.push(PaintCommand::DrawImage {
                    rect: tile_rect,
                    resource_id: *id,
                    source_crop: crop,
                    opacity,
                    effect: spec.effect,
                });
            }
            ProImageSource::InlineBase64 { mime, data_base64 } => {
                out.push(PaintCommand::DrawInlineImage {
                    rect: tile_rect,
                    mime: mime.clone(),
                    data_base64: data_base64.clone(),
                    opacity,
                });
            }
        }
        if needs_flip {
            out.push(PaintCommand::Restore);
        }
    }
    out.push(PaintCommand::PopClip);
}

// ── Unified Pro Fill Spec ────────────────────────────────────────────────────

/// Unified DrawingML / Hancom shape fill specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "fillType", rename_all = "camelCase")]
pub enum ProFillSpec {
    None,
    Solid(PaintColor),
    Gradient(ProGradientSpec),
    Hatch(HatchPatternSpec),
    Image(ProImageFillSpec),
}

impl ProFillSpec {
    /// Extract a representative base color for 3D bevel/extrusion shading and reflection fallback.
    pub fn representative_color(&self) -> PaintColor {
        match self {
            Self::None => PaintColor::TRANSPARENT,
            Self::Solid(c) => *c,
            Self::Gradient(g) => g
                .stops
                .get(g.stops.len() / 2)
                .map_or(PaintColor::rgb(68, 114, 196), |s| s.color),
            Self::Hatch(h) => h.background.unwrap_or(h.foreground),
            Self::Image(_) => PaintColor::rgb(180, 190, 205),
        }
    }

    /// Emit this fill specification for `path` inside `bounds`.
    pub fn emit(
        &self,
        path: &VectorPath,
        fill_rule: FillRule,
        bounds: RectPx,
        out: &mut Vec<PaintCommand>,
    ) {
        match self {
            Self::None => {}
            Self::Solid(color) => {
                if color.a > 0 && !path.is_empty() {
                    out.push(PaintCommand::FillPath {
                        path: path.clone(),
                        fill_rule,
                        brush: PaintBrush::Solid(*color),
                    });
                }
            }
            Self::Gradient(g) => emit_pro_gradient_fill(path, fill_rule, bounds, g, out),
            Self::Hatch(h) => emit_hatch_pattern_fill(path, fill_rule, bounds, h, out),
            Self::Image(img) => emit_pro_image_fill(path, fill_rule, bounds, img, out),
        }
    }
}

// ── Compound Lines & Dash Presets ────────────────────────────────────────────

/// All 5 DrawingML / Hancom compound line structures (`ST_CompoundLine`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompoundLineKind {
    #[default]
    Single,
    Double,
    ThickThin,
    ThinThick,
    Triple,
}

impl CompoundLineKind {
    pub const ALL: [Self; 5] = [
        Self::Single,
        Self::Double,
        Self::ThickThin,
        Self::ThinThick,
        Self::Triple,
    ];

    pub const fn ooxml_name(self) -> &'static str {
        match self {
            Self::Single => "sng",
            Self::Double => "dbl",
            Self::ThickThin => "thickThin",
            Self::ThinThick => "thinThick",
            Self::Triple => "tri",
        }
    }
}

/// Single parallel stroke band produced by expanding a [`CompoundLineKind`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompoundStrokeBand {
    /// Signed lateral normal offset from the path centerline in px (`< 0` outer/left, `> 0` inner/right).
    pub offset_px: f64,
    /// Band stroke width in px.
    pub width_px: f64,
}

/// Decompose a [`CompoundLineKind`] of `total_width_px` into parallel [`CompoundStrokeBand`]s.
pub fn compound_line_bands(kind: CompoundLineKind, total_width_px: f64) -> Vec<CompoundStrokeBand> {
    if !total_width_px.is_finite() || total_width_px <= 0.0 {
        return Vec::new();
    }
    let w = total_width_px;
    let half = w * 0.5;
    match kind {
        CompoundLineKind::Single => vec![CompoundStrokeBand {
            offset_px: 0.0,
            width_px: w,
        }],
        CompoundLineKind::Double => {
            // Two equal rails (each 35% of total width) with a 30% clear gap.
            let rail = (w * 0.35).max(0.35);
            let off = half - rail * 0.5;
            vec![
                CompoundStrokeBand {
                    offset_px: -off,
                    width_px: rail,
                },
                CompoundStrokeBand {
                    offset_px: off,
                    width_px: rail,
                },
            ]
        }
        CompoundLineKind::ThickThin => {
            // Outer thick rail (52%) + clear gap (24%) + inner thin rail (24%).
            let thick = (w * 0.52).max(0.6);
            let thin = (w * 0.24).max(0.3);
            vec![
                CompoundStrokeBand {
                    offset_px: -half + thick * 0.5,
                    width_px: thick,
                },
                CompoundStrokeBand {
                    offset_px: half - thin * 0.5,
                    width_px: thin,
                },
            ]
        }
        CompoundLineKind::ThinThick => {
            // Outer thin rail (24%) + clear gap (24%) + inner thick rail (52%).
            let thin = (w * 0.24).max(0.3);
            let thick = (w * 0.52).max(0.6);
            vec![
                CompoundStrokeBand {
                    offset_px: -half + thin * 0.5,
                    width_px: thin,
                },
                CompoundStrokeBand {
                    offset_px: half - thick * 0.5,
                    width_px: thick,
                },
            ]
        }
        CompoundLineKind::Triple => {
            // Outer thin (18%) + center thick (34%) + inner thin (18%) with two 15% gaps.
            let thin = (w * 0.18).max(0.3);
            let center = (w * 0.34).max(0.5);
            let outer_off = half - thin * 0.5;
            vec![
                CompoundStrokeBand {
                    offset_px: -outer_off,
                    width_px: thin,
                },
                CompoundStrokeBand {
                    offset_px: 0.0,
                    width_px: center,
                },
                CompoundStrokeBand {
                    offset_px: outer_off,
                    width_px: thin,
                },
            ]
        }
    }
}

/// DrawingML / Hancom preset dash patterns.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "dash", content = "pattern", rename_all = "camelCase")]
pub enum StrokeDashPreset {
    #[default]
    Solid,
    Dot,
    Dash,
    LongDash,
    DashDot,
    LongDashDot,
    LongDashDotDot,
    SysDot,
    SysDash,
    Custom(Vec<f64>),
}

impl StrokeDashPreset {
    /// Resolve into a scaled SVG/Canvas `dash_array` proportional to `width_px`.
    pub fn to_dash_array(&self, width_px: f64) -> Vec<f64> {
        let u = width_px.max(0.75);
        match self {
            Self::Solid => Vec::new(),
            Self::Dot => vec![u, 1.5 * u],
            Self::SysDot => vec![u, u],
            Self::Dash => vec![4.0 * u, 3.0 * u],
            Self::SysDash => vec![3.0 * u, u],
            Self::LongDash => vec![8.0 * u, 3.0 * u],
            Self::DashDot => vec![4.0 * u, 3.0 * u, u, 3.0 * u],
            Self::LongDashDot => vec![8.0 * u, 3.0 * u, u, 3.0 * u],
            Self::LongDashDotDot => vec![8.0 * u, 3.0 * u, u, 3.0 * u, u, 3.0 * u],
            Self::Custom(v) => v
                .iter()
                .copied()
                .filter(|d| d.is_finite() && *d >= 0.0)
                .collect(),
        }
    }
}

// ── 12 Custom Line-End Markers ───────────────────────────────────────────────

/// Complete catalog of 12 custom line-end markers covering DrawingML + Hancom + ER diagram caps.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum LineEndMarkerKind {
    #[default]
    None,
    Triangle,
    Stealth,
    OpenArrow,
    Diamond,
    OpenDiamond,
    Oval,
    OpenOval,
    Square,
    OpenSquare,
    CrowFoot,
    BarTee,
}

impl LineEndMarkerKind {
    /// All 12 line-end marker kinds.
    pub const ALL: [Self; 12] = [
        Self::None,
        Self::Triangle,
        Self::Stealth,
        Self::OpenArrow,
        Self::Diamond,
        Self::OpenDiamond,
        Self::Oval,
        Self::OpenOval,
        Self::Square,
        Self::OpenSquare,
        Self::CrowFoot,
        Self::BarTee,
    ];
}

/// Independent width/length marker scaling tier (`Small`, `Medium`, `Large`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarkerScaleTier {
    Small,
    #[default]
    Medium,
    Large,
}

impl MarkerScaleTier {
    pub const fn factor(self) -> f64 {
        match self {
            Self::Small => 0.72,
            Self::Medium => 1.00,
            Self::Large => 1.45,
        }
    }
}

/// Line-end marker specification attached to the start (`head`) or end (`tail`) of an open stroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineEndMarkerSpec {
    pub kind: LineEndMarkerKind,
    #[serde(default)]
    pub width_tier: MarkerScaleTier,
    #[serde(default)]
    pub length_tier: MarkerScaleTier,
}

impl LineEndMarkerSpec {
    pub const NONE: Self = Self {
        kind: LineEndMarkerKind::None,
        width_tier: MarkerScaleTier::Medium,
        length_tier: MarkerScaleTier::Medium,
    };

    pub const fn new(kind: LineEndMarkerKind) -> Self {
        Self {
            kind,
            width_tier: MarkerScaleTier::Medium,
            length_tier: MarkerScaleTier::Medium,
        }
    }

    pub const fn with_size(
        kind: LineEndMarkerKind,
        width_tier: MarkerScaleTier,
        length_tier: MarkerScaleTier,
    ) -> Self {
        Self {
            kind,
            width_tier,
            length_tier,
        }
    }

    /// Compute `(half_width_px, length_px)` for this marker scaled to `stroke_width_px`.
    pub fn dimensions(self, stroke_width_px: f64) -> (f64, f64) {
        let sw = stroke_width_px.clamp(0.6, 36.0);
        let base_len = (sw * 4.5).max(7.0);
        let base_hw = (sw * 2.25).max(3.5);
        (
            base_hw * self.width_tier.factor(),
            base_len * self.length_tier.factor(),
        )
    }
}

/// Inward line-end trim distance in px so thick strokes never poke past arrow tips or across hollow caps.
pub fn marker_trim_distance(spec: LineEndMarkerSpec, stroke_width_px: f64) -> f64 {
    if spec.kind == LineEndMarkerKind::None {
        return 0.0;
    }
    let (_, len) = spec.dimensions(stroke_width_px);
    match spec.kind {
        LineEndMarkerKind::None => 0.0,
        LineEndMarkerKind::Triangle => len * 0.78,
        LineEndMarkerKind::Stealth => len * 0.62,
        LineEndMarkerKind::OpenArrow => (stroke_width_px * 0.55).min(len * 0.35),
        LineEndMarkerKind::OpenDiamond
        | LineEndMarkerKind::OpenOval
        | LineEndMarkerKind::OpenSquare => len,
        LineEndMarkerKind::Diamond | LineEndMarkerKind::Oval | LineEndMarkerKind::Square => {
            len * 0.50
        }
        LineEndMarkerKind::CrowFoot => len * 0.85,
        LineEndMarkerKind::BarTee => stroke_width_px * 0.5,
    }
}

/// Emit Paint IR v2 commands for a single [`LineEndMarkerSpec`] at `tip` pointing along
/// outward unit vector `outward_dir`.
pub fn emit_line_end_marker(
    tip: (f64, f64),
    outward_dir: (f64, f64),
    spec: LineEndMarkerSpec,
    stroke_width_px: f64,
    color: PaintColor,
    out: &mut Vec<PaintCommand>,
) {
    if spec.kind == LineEndMarkerKind::None || color.a == 0 {
        return;
    }
    let len_dir = outward_dir.0.hypot(outward_dir.1);
    if !len_dir.is_finite() || len_dir <= 1e-9 || !tip.0.is_finite() || !tip.1.is_finite() {
        return;
    }
    let ux = outward_dir.0 / len_dir;
    let uy = outward_dir.1 / len_dir;
    let nx = -uy;
    let ny = ux;

    let (hw, l) = spec.dimensions(stroke_width_px);
    let marker_sw = stroke_width_px.clamp(0.8, 4.0);
    let stroke_style = StrokeStyle {
        width: marker_sw,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Round,
        join: LineJoin::Miter,
        miter_limit: 4.0,
    };

    let pt = |back: f64, side: f64| -> (f64, f64) {
        (tip.0 - ux * back + nx * side, tip.1 - uy * back + ny * side)
    };

    match spec.kind {
        LineEndMarkerKind::None => {}
        LineEndMarkerKind::Triangle => {
            let p = VectorPath::from_polygon(&[tip, pt(l, -hw), pt(l, hw)], true);
            out.push(PaintCommand::FillPath {
                path: p,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            });
        }
        LineEndMarkerKind::Stealth => {
            let p =
                VectorPath::from_polygon(&[tip, pt(l, -hw), pt(l * 0.66, 0.0), pt(l, hw)], true);
            out.push(PaintCommand::FillPath {
                path: p,
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::Solid(color),
            });
        }
        LineEndMarkerKind::OpenArrow => {
            let mut p = VectorPath::with_capacity(3);
            let left = pt(l, -hw);
            let right = pt(l, hw);
            p.move_to(left.0, left.1)
                .line_to(tip.0, tip.1)
                .line_to(right.0, right.1);
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: stroke_style,
                color,
            });
        }
        LineEndMarkerKind::Diamond | LineEndMarkerKind::OpenDiamond => {
            let p = VectorPath::from_polygon(
                &[pt(0.0, 0.0), pt(l * 0.5, -hw), pt(l, 0.0), pt(l * 0.5, hw)],
                true,
            );
            if spec.kind == LineEndMarkerKind::Diamond {
                out.push(PaintCommand::FillPath {
                    path: p,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: p.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path: p,
                    stroke: stroke_style,
                    color,
                });
            }
        }
        LineEndMarkerKind::Oval | LineEndMarkerKind::OpenOval => {
            let rx = (l * 0.5).max(1.5);
            let ry = hw.max(1.5);
            let (cx, cy) = pt(rx, 0.0);
            let k = 0.552_284_749_830_793_6;
            let e = |a: f64, b: f64| -> (f64, f64) { (cx + ux * a + nx * b, cy + uy * a + ny * b) };
            let p0 = e(rx, 0.0);
            let p1 = e(0.0, ry);
            let p2 = e(-rx, 0.0);
            let p3 = e(0.0, -ry);
            let mut p = VectorPath::with_capacity(6);
            p.move_to(p0.0, p0.1)
                .cubic_to(
                    e(rx, ry * k).0,
                    e(rx, ry * k).1,
                    e(rx * k, ry).0,
                    e(rx * k, ry).1,
                    p1.0,
                    p1.1,
                )
                .cubic_to(
                    e(-rx * k, ry).0,
                    e(-rx * k, ry).1,
                    e(-rx, ry * k).0,
                    e(-rx, ry * k).1,
                    p2.0,
                    p2.1,
                )
                .cubic_to(
                    e(-rx, -ry * k).0,
                    e(-rx, -ry * k).1,
                    e(-rx * k, -ry).0,
                    e(-rx * k, -ry).1,
                    p3.0,
                    p3.1,
                )
                .cubic_to(
                    e(rx * k, -ry).0,
                    e(rx * k, -ry).1,
                    e(rx, -ry * k).0,
                    e(rx, -ry * k).1,
                    p0.0,
                    p0.1,
                )
                .close();
            if spec.kind == LineEndMarkerKind::Oval {
                out.push(PaintCommand::FillPath {
                    path: p,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: p.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path: p,
                    stroke: stroke_style,
                    color,
                });
            }
        }
        LineEndMarkerKind::Square | LineEndMarkerKind::OpenSquare => {
            let p =
                VectorPath::from_polygon(&[pt(0.0, -hw), pt(0.0, hw), pt(l, hw), pt(l, -hw)], true);
            if spec.kind == LineEndMarkerKind::Square {
                out.push(PaintCommand::FillPath {
                    path: p,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(color),
                });
            } else {
                out.push(PaintCommand::FillPath {
                    path: p.clone(),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::WHITE),
                });
                out.push(PaintCommand::StrokePath {
                    path: p,
                    stroke: stroke_style,
                    color,
                });
            }
        }
        LineEndMarkerKind::CrowFoot => {
            // Three-prong ER-diagram one-to-many crow's foot radiating backward from junction.
            let joint = pt(l * 0.90, 0.0);
            let top_tip = pt(0.0, -hw * 1.1);
            let bot_tip = pt(0.0, hw * 1.1);
            let mut p = VectorPath::with_capacity(6);
            p.move_to(joint.0, joint.1)
                .line_to(top_tip.0, top_tip.1)
                .move_to(joint.0, joint.1)
                .line_to(tip.0, tip.1)
                .move_to(joint.0, joint.1)
                .line_to(bot_tip.0, bot_tip.1);
            out.push(PaintCommand::StrokePath {
                path: p,
                stroke: stroke_style,
                color,
            });
        }
        LineEndMarkerKind::BarTee => {
            // Crisp perpendicular dimension stop bar at `tip`.
            let a = pt(0.0, -hw * 1.15);
            let b = pt(0.0, hw * 1.15);
            out.push(PaintCommand::StrokeLine {
                x1: a.0,
                y1: a.1,
                x2: b.0,
                y2: b.1,
                stroke: stroke_style,
                color,
                border_style: BorderLineStyle::Solid,
            });
        }
    }
}

// ── Pro Stroke Spec & Parallel Path Offsetting ───────────────────────────────

/// Complete DrawingML / Hancom stroke specification supporting compound lines, dashes,
/// caps/joins, and 12-kind head/tail line-end markers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProStrokeSpec {
    pub color: PaintColor,
    pub width_px: f64,
    #[serde(default)]
    pub compound: CompoundLineKind,
    #[serde(default)]
    pub dash: StrokeDashPreset,
    #[serde(default)]
    pub cap: LineCap,
    #[serde(default)]
    pub join: LineJoin,
    #[serde(default = "default_miter")]
    pub miter_limit: f64,
    #[serde(default)]
    pub head_marker: LineEndMarkerSpec,
    #[serde(default)]
    pub tail_marker: LineEndMarkerSpec,
}

const fn default_miter() -> f64 {
    4.0
}

impl ProStrokeSpec {
    pub fn solid(color: PaintColor, width_px: f64) -> Self {
        Self {
            color,
            width_px,
            compound: CompoundLineKind::Single,
            dash: StrokeDashPreset::Solid,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            head_marker: LineEndMarkerSpec::NONE,
            tail_marker: LineEndMarkerSpec::NONE,
        }
    }

    pub fn with_compound(mut self, compound: CompoundLineKind) -> Self {
        self.compound = compound;
        self
    }

    pub fn with_dash(mut self, dash: StrokeDashPreset) -> Self {
        self.dash = dash;
        self
    }

    pub fn with_markers(mut self, head: LineEndMarkerSpec, tail: LineEndMarkerSpec) -> Self {
        self.head_marker = head;
        self.tail_marker = tail;
        self
    }
}

/// Offset a polyline by signed lateral distance `offset_px` using miter-clamped corner bisectors.
pub fn offset_polyline_parallel(
    pts: &[(f64, f64)],
    closed: bool,
    offset_px: f64,
    miter_limit: f64,
) -> Vec<(f64, f64)> {
    if pts.len() < 2 || !offset_px.is_finite() || offset_px.abs() <= 1e-9 {
        return pts.to_vec();
    }
    // Strip consecutive duplicate vertices for clean segment normals.
    let mut clean: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_none_or(|&prev| (p.0 - prev.0).hypot(p.1 - prev.1) > 1e-6)
        {
            clean.push(p);
        }
    }
    if closed
        && clean.len() > 2
        && let (Some(&first), Some(&last)) = (clean.first(), clean.last())
        && (first.0 - last.0).hypot(first.1 - last.1) <= 1e-6
    {
        clean.pop();
    }
    let n = clean.len();
    if n < 2 {
        return clean;
    }

    let seg_normal = |a: (f64, f64), b: (f64, f64)| -> (f64, f64) {
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let len = dx.hypot(dy);
        if len > 1e-9 {
            (-dy / len, dx / len)
        } else {
            (0.0, 1.0)
        }
    };

    let limit = miter_limit.clamp(1.0, 6.0);
    let mut out = Vec::with_capacity(n);

    for i in 0..n {
        let p = clean[i];
        if !closed && i == 0 {
            let (nx, ny) = seg_normal(clean[0], clean[1]);
            out.push((p.0 + nx * offset_px, p.1 + ny * offset_px));
        } else if !closed && i + 1 == n {
            let (nx, ny) = seg_normal(clean[n - 2], clean[n - 1]);
            out.push((p.0 + nx * offset_px, p.1 + ny * offset_px));
        } else {
            let prev = clean[(i + n - 1) % n];
            let next = clean[(i + 1) % n];
            let n1 = seg_normal(prev, p);
            let n2 = seg_normal(p, next);
            let bx = n1.0 + n2.0;
            let by = n1.1 + n2.1;
            let blen = bx.hypot(by);
            if blen <= 1e-6 {
                out.push((p.0 + n1.0 * offset_px, p.1 + n1.1 * offset_px));
            } else {
                let ux = bx / blen;
                let uy = by / blen;
                let cos_half = (ux * n1.0 + uy * n1.1).max(1.0 / limit);
                let dist =
                    (offset_px / cos_half).clamp(-offset_px.abs() * limit, offset_px.abs() * limit);
                out.push((p.0 + ux * dist, p.1 + uy * dist));
            }
        }
    }
    out
}

/// Build an offset copy of `path` shifted laterally by `offset_px` along its curve normals.
pub fn offset_vector_path_parallel(
    path: &VectorPath,
    offset_px: f64,
    miter_limit: f64,
) -> VectorPath {
    if path.is_empty() || !offset_px.is_finite() || offset_px.abs() <= 1e-9 {
        return path.clone();
    }
    let has_close = path.verbs.iter().any(|v| matches!(v, PathVerb::Close));
    let contours = path.flatten(0.35);
    let mut result = VectorPath::new();
    for contour in contours {
        if contour.len() < 2 {
            continue;
        }
        let is_closed = has_close
            || (contour.len() > 2
                && (contour[0].0 - contour[contour.len() - 1].0)
                    .hypot(contour[0].1 - contour[contour.len() - 1].1)
                    <= 1e-4);
        let shifted = offset_polyline_parallel(&contour, is_closed, offset_px, miter_limit);
        if let Some(&first) = shifted.first() {
            result.move_to(first.0, first.1);
            for &(x, y) in &shifted[1..] {
                result.line_to(x, y);
            }
            if is_closed {
                result.close();
            }
        }
    }
    result
}

/// Endpoint positions and outward unit tangent directions for an open [`VectorPath`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenPathEndpoints {
    pub head_tip: (f64, f64),
    pub head_dir: (f64, f64),
    pub tail_tip: (f64, f64),
    pub tail_dir: (f64, f64),
}

/// Extract start/end tips and outward unit tangent directions for an open [`VectorPath`].
pub fn extract_open_path_endpoints(path: &VectorPath) -> Option<OpenPathEndpoints> {
    if path.verbs.iter().any(|v| matches!(v, PathVerb::Close)) {
        return None;
    }
    let contours = path.flatten(0.5);
    let pts = contours.first()?;
    if pts.len() < 2 {
        return None;
    }
    let head = pts[0];
    let head_next = pts[1];
    let tail_prev = pts[pts.len() - 2];
    let tail = pts[pts.len() - 1];

    let hdx = head.0 - head_next.0;
    let hdy = head.1 - head_next.1;
    let hlen = hdx.hypot(hdy);
    let tdx = tail.0 - tail_prev.0;
    let tdy = tail.1 - tail_prev.1;
    let tlen = tdx.hypot(tdy);
    if hlen <= 1e-6 || tlen <= 1e-6 {
        return None;
    }
    Some(OpenPathEndpoints {
        head_tip: head,
        head_dir: (hdx / hlen, hdy / hlen),
        tail_tip: tail,
        tail_dir: (tdx / tlen, tdy / tlen),
    })
}

/// Emit a complete [`ProStrokeSpec`] (compound rails, dashes, and head/tail line-end markers).
pub fn emit_pro_stroke(path: &VectorPath, spec: &ProStrokeSpec, out: &mut Vec<PaintCommand>) {
    if path.is_empty() || !spec.width_px.is_finite() || spec.width_px <= 0.0 || spec.color.a == 0 {
        return;
    }
    let miter = if spec.miter_limit.is_finite() {
        spec.miter_limit.max(1.0)
    } else {
        4.0
    };
    let bands = compound_line_bands(spec.compound, spec.width_px);
    if bands.is_empty() {
        return;
    }

    // Determine optional open-path endpoints for markers + inward trimming.
    let endpoints = extract_open_path_endpoints(path);
    let stroke_path = if endpoints.is_some()
        && (spec.head_marker.kind != LineEndMarkerKind::None
            || spec.tail_marker.kind != LineEndMarkerKind::None)
    {
        let h_trim = marker_trim_distance(spec.head_marker, spec.width_px);
        let t_trim = marker_trim_distance(spec.tail_marker, spec.width_px);
        trim_open_vector_path(path, h_trim, t_trim)
    } else {
        path.clone()
    };

    for band in bands {
        let rail_path = if band.offset_px.abs() <= 1e-9 {
            stroke_path.clone()
        } else {
            offset_vector_path_parallel(&stroke_path, band.offset_px, miter)
        };
        let style = StrokeStyle {
            width: band.width_px,
            dash_array: spec.dash.to_dash_array(band.width_px),
            dash_offset: 0.0,
            cap: spec.cap,
            join: spec.join,
            miter_limit: miter,
        };
        out.push(PaintCommand::StrokePath {
            path: rail_path,
            stroke: style,
            color: spec.color,
        });
    }

    if let Some(ep) = endpoints {
        if spec.head_marker.kind != LineEndMarkerKind::None {
            emit_line_end_marker(
                ep.head_tip,
                ep.head_dir,
                spec.head_marker,
                spec.width_px,
                spec.color,
                out,
            );
        }
        if spec.tail_marker.kind != LineEndMarkerKind::None {
            emit_line_end_marker(
                ep.tail_tip,
                ep.tail_dir,
                spec.tail_marker,
                spec.width_px,
                spec.color,
                out,
            );
        }
    }
}

/// Trim the start and end of an open polyline/path inward along its endpoint tangents.
fn trim_open_vector_path(path: &VectorPath, start_trim: f64, end_trim: f64) -> VectorPath {
    let mut contours = path.flatten(0.4);
    let Some(pts) = contours.first_mut() else {
        return path.clone();
    };
    if pts.len() < 2 {
        return path.clone();
    }
    let total_len: f64 = pts
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1))
        .sum();
    if total_len <= 1e-6 {
        return path.clone();
    }
    let s_trim = start_trim.clamp(0.0, total_len * 0.42);
    let e_trim = end_trim.clamp(0.0, total_len * 0.42);
    if s_trim > 1e-6 {
        let dx = pts[1].0 - pts[0].0;
        let dy = pts[1].1 - pts[0].1;
        let seg = dx.hypot(dy);
        if seg > 1e-6 {
            let d = s_trim.min(seg * 0.8);
            pts[0] = (pts[0].0 + dx * (d / seg), pts[0].1 + dy * (d / seg));
        }
    }
    if e_trim > 1e-6 {
        let last = pts.len() - 1;
        let dx = pts[last - 1].0 - pts[last].0;
        let dy = pts[last - 1].1 - pts[last].1;
        let seg = dx.hypot(dy);
        if seg > 1e-6 {
            let d = e_trim.min(seg * 0.8);
            pts[last] = (pts[last].0 + dx * (d / seg), pts[last].1 + dy * (d / seg));
        }
    }
    VectorPath::from_polygon(pts, false)
}

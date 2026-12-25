//! WordArt / Hancom 글맵시 (TextArt) 24-Warp Geometry Engine.
//!
//! Maps glyph outline Bézier control points and line segments through all 24 classic
//! DrawingML / Hancom parametric envelope transforms `(u, v) ∈ [0, 1]² → (x, y)`:
//!
//! 1. `ArchUp`         2. `ArchDown`       3. `Circle`         4. `Pour`
//! 5. `Wave1`          6. `Wave2`          7. `DoubleWave`     8. `Inflate`
//! 9. `Deflate`       10. `FadeRight`     11. `FadeLeft`      12. `FadeUp`
//! 13. `FadeDown`     14. `SlantUp`       15. `SlantDown`     16. `CascadeUp`
//! 17. `CascadeDown`  18. `ChevronUp`     19. `ChevronDown`   20. `TriangleUp`
//! 21. `TriangleDown` 22. `StopSign`      23. `DeflateInflate` 24. `RingInside`
//!
//! Features:
//! - Exact continuous `(u, v) -> (x, y)` mappings with sanitized adjustment handles
//! - Numerical differential Jacobian `(∂P/∂u, ∂P/∂v)` for tangent-faithful cubic Bézier
//!   control-point transport
//! - Adaptive de Casteljau subdivision for curved warps so glyph stems and bowls bend smoothly
//! - Multi-line WordArt layout engine backed by `font_metrics::outline_text_run_styled` with a
//!   deterministic geometric fallback for fontless WASM/CI environments.

use crate::paint::{
    FillRule, LayerNode, PaintBrush, PaintColor, PaintCommand, PathVerb, SemanticRole, StrokeStyle,
    Transform2D, VectorPath,
};
use crate::renderer::font_metrics;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, PI, TAU};

/// All 24 classic WordArt / Hancom 글맵시 (TextArt) parametric warp geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WordArtWarpKind {
    ArchUp,
    ArchDown,
    Circle,
    Pour,
    Wave1,
    Wave2,
    DoubleWave,
    Inflate,
    Deflate,
    FadeRight,
    FadeLeft,
    FadeUp,
    FadeDown,
    SlantUp,
    SlantDown,
    CascadeUp,
    CascadeDown,
    ChevronUp,
    ChevronDown,
    TriangleUp,
    TriangleDown,
    StopSign,
    DeflateInflate,
    RingInside,
}

impl WordArtWarpKind {
    /// Complete ordered catalog of all 24 WordArt warp transforms.
    pub const ALL: [Self; 24] = [
        Self::ArchUp,
        Self::ArchDown,
        Self::Circle,
        Self::Pour,
        Self::Wave1,
        Self::Wave2,
        Self::DoubleWave,
        Self::Inflate,
        Self::Deflate,
        Self::FadeRight,
        Self::FadeLeft,
        Self::FadeUp,
        Self::FadeDown,
        Self::SlantUp,
        Self::SlantDown,
        Self::CascadeUp,
        Self::CascadeDown,
        Self::ChevronUp,
        Self::ChevronDown,
        Self::TriangleUp,
        Self::TriangleDown,
        Self::StopSign,
        Self::DeflateInflate,
        Self::RingInside,
    ];

    /// Canonical ECMA-376 DrawingML `ST_TextShapeType` (`prstTxWarp`) identifier.
    pub const fn ooxml_preset_name(self) -> &'static str {
        match self {
            Self::ArchUp => "textArchUp",
            Self::ArchDown => "textArchDown",
            Self::Circle => "textCircle",
            Self::Pour => "textArchUpPour",
            Self::Wave1 => "textWave1",
            Self::Wave2 => "textWave2",
            Self::DoubleWave => "textDoubleWave1",
            Self::Inflate => "textInflate",
            Self::Deflate => "textDeflate",
            Self::FadeRight => "textFadeRight",
            Self::FadeLeft => "textFadeLeft",
            Self::FadeUp => "textFadeUp",
            Self::FadeDown => "textFadeDown",
            Self::SlantUp => "textSlantUp",
            Self::SlantDown => "textSlantDown",
            Self::CascadeUp => "textCascadeUp",
            Self::CascadeDown => "textCascadeDown",
            Self::ChevronUp => "textChevron",
            Self::ChevronDown => "textChevronInverted",
            Self::TriangleUp => "textTriangle",
            Self::TriangleDown => "textTriangleInverted",
            Self::StopSign => "textStop",
            Self::DeflateInflate => "textDeflateInflate",
            Self::RingInside => "textRingInside",
        }
    }

    /// Parse a DrawingML `prstTxWarp` or short camelCase name into [`WordArtWarpKind`].
    pub fn from_ooxml_preset_name(name: &str) -> Option<Self> {
        let lower = name.trim().to_ascii_lowercase();
        for kind in Self::ALL {
            if kind.ooxml_preset_name().eq_ignore_ascii_case(&lower) {
                return Some(kind);
            }
        }
        match lower.as_str() {
            "archup" | "arch_up" => Some(Self::ArchUp),
            "archdown" | "arch_down" => Some(Self::ArchDown),
            "circle" => Some(Self::Circle),
            "pour" | "textcirclepour" | "textarchdownpour" => Some(Self::Pour),
            "wave1" => Some(Self::Wave1),
            "wave2" => Some(Self::Wave2),
            "doublewave" | "double_wave" | "textdoublewave2" => Some(Self::DoubleWave),
            "inflate" => Some(Self::Inflate),
            "deflate" => Some(Self::Deflate),
            "faderight" | "fade_right" => Some(Self::FadeRight),
            "fadeleft" | "fade_left" => Some(Self::FadeLeft),
            "fadeup" | "fade_up" => Some(Self::FadeUp),
            "fadedown" | "fade_down" => Some(Self::FadeDown),
            "slantup" | "slant_up" => Some(Self::SlantUp),
            "slantdown" | "slant_down" => Some(Self::SlantDown),
            "cascadeup" | "cascade_up" => Some(Self::CascadeUp),
            "cascadedown" | "cascade_down" => Some(Self::CascadeDown),
            "chevronup" | "chevron_up" => Some(Self::ChevronUp),
            "chevrondown" | "chevron_down" => Some(Self::ChevronDown),
            "triangleup" | "triangle_up" => Some(Self::TriangleUp),
            "triangledown" | "triangle_down" => Some(Self::TriangleDown),
            "stopsign" | "stop_sign" => Some(Self::StopSign),
            "deflateinflate" | "deflate_inflate" => Some(Self::DeflateInflate),
            "ringinside" | "ring_inside" => Some(Self::RingInside),
            _ => None,
        }
    }

    /// Classic Hancom 글맵시 (TextArt) Korean display label.
    pub const fn hancom_korean_name(self) -> &'static str {
        match self {
            Self::ArchUp => "위쪽 아치",
            Self::ArchDown => "아래쪽 아치",
            Self::Circle => "원형",
            Self::Pour => "부채꼴 아치",
            Self::Wave1 => "물결 1",
            Self::Wave2 => "물결 2",
            Self::DoubleWave => "이중 물결",
            Self::Inflate => "가운데 볼록",
            Self::Deflate => "가운데 오목",
            Self::FadeRight => "오른쪽 줄어들기",
            Self::FadeLeft => "왼쪽 줄어들기",
            Self::FadeUp => "위쪽 줄어들기",
            Self::FadeDown => "아래쪽 줄어들기",
            Self::SlantUp => "오른쪽 위로 기울기",
            Self::SlantDown => "오른쪽 아래로 기울기",
            Self::CascadeUp => "계단식 올라가기",
            Self::CascadeDown => "계단식 내려가기",
            Self::ChevronUp => "위쪽 갈매기형",
            Self::ChevronDown => "아래쪽 갈매기형",
            Self::TriangleUp => "삼각형",
            Self::TriangleDown => "역삼각형",
            Self::StopSign => "팔각형 정지표지",
            Self::DeflateInflate => "오목-볼록",
            Self::RingInside => "안쪽 고리",
        }
    }

    /// Whether this warp introduces non-linear curvature requiring Bézier/line subdivision.
    pub const fn is_curved(self) -> bool {
        matches!(
            self,
            Self::ArchUp
                | Self::ArchDown
                | Self::Circle
                | Self::Pour
                | Self::Wave1
                | Self::Wave2
                | Self::DoubleWave
                | Self::Inflate
                | Self::Deflate
                | Self::DeflateInflate
                | Self::RingInside
        )
    }

    /// Recommended segment subdivision count per glyph stroke for smooth curve transport.
    pub const fn recommended_subdivisions(self) -> usize {
        match self {
            Self::Circle | Self::Pour | Self::RingInside => 8,
            Self::ArchUp | Self::ArchDown | Self::DoubleWave => 6,
            Self::Wave1 | Self::Wave2 | Self::Inflate | Self::Deflate | Self::DeflateInflate => 5,
            Self::ChevronUp
            | Self::ChevronDown
            | Self::TriangleUp
            | Self::TriangleDown
            | Self::StopSign => 3,
            Self::FadeRight
            | Self::FadeLeft
            | Self::FadeUp
            | Self::FadeDown
            | Self::SlantUp
            | Self::SlantDown
            | Self::CascadeUp
            | Self::CascadeDown => 2,
        }
    }

    /// Default adjustment parameters tailored to this warp geometry.
    pub const fn default_adjustments(self) -> WarpAdjustments {
        match self {
            Self::ArchUp | Self::ArchDown => WarpAdjustments {
                adj1: 0.50, // sweep ratio (0.5 => 180 deg)
                adj2: 0.48, // inner radius ratio
            },
            Self::Circle => WarpAdjustments {
                adj1: 1.00, // full 360 deg ring
                adj2: 0.50, // inner radius ratio
            },
            Self::Pour => WarpAdjustments {
                adj1: 0.62, // broad 220 deg pour sector
                adj2: 0.38, // thick annular band inner ratio
            },
            Self::Wave1 | Self::Wave2 => WarpAdjustments {
                adj1: 0.18, // vertical wave amplitude ratio
                adj2: 0.00, // horizontal shear offset
            },
            Self::DoubleWave => WarpAdjustments {
                adj1: 0.14, // amplitude for 2 full periods
                adj2: 0.00,
            },
            Self::Inflate | Self::Deflate => WarpAdjustments {
                adj1: 0.28, // bulge / pinch depth
                adj2: 0.00,
            },
            Self::FadeRight | Self::FadeLeft | Self::FadeUp | Self::FadeDown => WarpAdjustments {
                adj1: 0.38, // minimum tapered dimension ratio
                adj2: 0.00,
            },
            Self::SlantUp | Self::SlantDown => WarpAdjustments {
                adj1: 0.32, // vertical slant ratio
                adj2: 0.00,
            },
            Self::CascadeUp | Self::CascadeDown => WarpAdjustments {
                adj1: 0.45, // cascade wedge height ratio
                adj2: 0.00,
            },
            Self::ChevronUp | Self::ChevronDown => WarpAdjustments {
                adj1: 0.28, // chevron apex displacement ratio
                adj2: 0.00,
            },
            Self::TriangleUp | Self::TriangleDown => WarpAdjustments {
                adj1: 0.22, // minimum edge thickness ratio at ends
                adj2: 0.00,
            },
            Self::StopSign => WarpAdjustments {
                adj1: 0.24, // corner chamfer horizontal fraction
                adj2: 0.28, // corner chamfer vertical fraction
            },
            Self::DeflateInflate => WarpAdjustments {
                adj1: 0.26, // midline bulge/pinch amplitude
                adj2: 0.50, // split midline position
            },
            Self::RingInside => WarpAdjustments {
                adj1: 0.34, // vertical perspective ellipse depth
                adj2: 0.28, // foreshortening compression ratio
            },
        }
    }
}

/// Parametric handle adjustments `(adj1, adj2)` for a [`WordArtWarpKind`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarpAdjustments {
    pub adj1: f64,
    pub adj2: f64,
}

impl Default for WarpAdjustments {
    fn default() -> Self {
        Self {
            adj1: 0.30,
            adj2: 0.50,
        }
    }
}

impl WarpAdjustments {
    pub const fn new(adj1: f64, adj2: f64) -> Self {
        Self { adj1, adj2 }
    }

    #[inline]
    fn safe_adj1(self, default: f64, min: f64, max: f64) -> f64 {
        if self.adj1.is_finite() {
            self.adj1.clamp(min, max)
        } else {
            default.clamp(min, max)
        }
    }

    #[inline]
    fn safe_adj2(self, default: f64, min: f64, max: f64) -> f64 {
        if self.adj2.is_finite() {
            self.adj2.clamp(min, max)
        } else {
            default.clamp(min, max)
        }
    }
}

/// Sanitize a bounding rectangle into strictly finite, positive dimensions.
#[inline]
fn sanitize_rect(bounds: RectPx) -> RectPx {
    RectPx {
        x: if bounds.x.is_finite() { bounds.x } else { 0.0 },
        y: if bounds.y.is_finite() { bounds.y } else { 0.0 },
        width: if bounds.width.is_finite() && bounds.width > 1e-6 {
            bounds.width
        } else {
            1.0
        },
        height: if bounds.height.is_finite() && bounds.height > 1e-6 {
            bounds.height
        } else {
            1.0
        },
    }
}

/// Evaluate any of the 24 WordArt warp transforms at normalized glyph coordinates
/// `(u, v) ∈ [0, 1] × [0, 1]` inside `bounds`, returning finite destination coordinates `(x, y)`.
pub fn eval_warp_uv(
    kind: WordArtWarpKind,
    u: f64,
    v: f64,
    bounds: RectPx,
    adj: WarpAdjustments,
) -> (f64, f64) {
    let u = if u.is_finite() {
        u.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let b = sanitize_rect(bounds);
    let x0 = b.x;
    let y0 = b.y;
    let w = b.width;
    let h = b.height;

    match kind {
        WordArtWarpKind::ArchUp => {
            // Smooth upper semicircular/elliptical arch centered along the bottom edge.
            let sweep = adj.safe_adj1(0.50, 0.15, 0.95) * TAU;
            let inner_ratio = adj.safe_adj2(0.48, 0.15, 0.85);
            let start = FRAC_PI_2 + sweep * 0.5;
            let theta = start - u * sweep;
            let cx = x0 + w * 0.5;
            let cy = y0 + h;
            let outer_rx = w * 0.5;
            let outer_ry = h;
            let rx = outer_rx * (1.0 - (1.0 - inner_ratio) * v);
            let ry = outer_ry * (1.0 - (1.0 - inner_ratio) * v);
            (cx + rx * theta.cos(), cy - ry * theta.sin())
        }
        WordArtWarpKind::ArchDown => {
            // Smooth lower semicircular/elliptical arch centered along the top edge.
            let sweep = adj.safe_adj1(0.50, 0.15, 0.95) * TAU;
            let inner_ratio = adj.safe_adj2(0.48, 0.15, 0.85);
            let start = FRAC_PI_2 + sweep * 0.5;
            let theta = start - u * sweep;
            let cx = x0 + w * 0.5;
            let cy = y0;
            let outer_rx = w * 0.5;
            let outer_ry = h;
            let rx = outer_rx * (inner_ratio + (1.0 - inner_ratio) * v);
            let ry = outer_ry * (inner_ratio + (1.0 - inner_ratio) * v);
            (cx + rx * theta.cos(), cy + ry * theta.sin())
        }
        WordArtWarpKind::Circle => {
            // Full 360-degree clockwise annular ring starting from top-center (-PI/2).
            let sweep = adj.safe_adj1(1.00, 0.25, 1.00) * TAU;
            let inner_ratio = adj.safe_adj2(0.50, 0.18, 0.85);
            let cx = x0 + w * 0.5;
            let cy = y0 + h * 0.5;
            let outer_rx = w * 0.5;
            let outer_ry = h * 0.5;
            let theta = -FRAC_PI_2 + u * sweep;
            let rx = outer_rx * (1.0 - (1.0 - inner_ratio) * v);
            let ry = outer_ry * (1.0 - (1.0 - inner_ratio) * v);
            (cx + rx * theta.cos(), cy + ry * theta.sin())
        }
        WordArtWarpKind::Pour => {
            // Broad annular pour arch (DrawingML textArchUpPour) sweeping > 180 deg with thick radial band.
            let sweep = adj.safe_adj1(0.62, 0.30, 0.92) * TAU;
            let inner_ratio = adj.safe_adj2(0.38, 0.15, 0.78);
            let cx = x0 + w * 0.5;
            let cy = y0 + h * 0.62;
            let outer_rx = w * 0.5;
            let outer_ry = h * 0.62;
            let start = FRAC_PI_2 + sweep * 0.5;
            let theta = start - u * sweep;
            let rx = outer_rx * (1.0 - (1.0 - inner_ratio) * v);
            let ry = outer_ry * (1.0 - (1.0 - inner_ratio) * v);
            (cx + rx * theta.cos(), cy - ry * theta.sin())
        }
        WordArtWarpKind::Wave1 => {
            // Single full sinusoidal period with optional horizontal shear.
            let amp = adj.safe_adj1(0.18, 0.02, 0.38) * h;
            let shear = adj.safe_adj2(0.00, -0.25, 0.25);
            let dy = (u * TAU).sin() * amp;
            let x_norm = (u + (0.5 - v) * shear).clamp(0.0, 1.0);
            let y = y0 + amp + v * (h - 2.0 * amp) + dy;
            (x0 + x_norm * w, y)
        }
        WordArtWarpKind::Wave2 => {
            // Inverted-phase sinusoidal wave with subtle horizontal sway.
            let amp = adj.safe_adj1(0.18, 0.02, 0.38) * h;
            let shear = adj.safe_adj2(0.00, -0.25, 0.25);
            let dy = -(u * TAU).sin() * amp;
            let x_norm = (u + (v - 0.5) * shear).clamp(0.0, 1.0);
            let y = y0 + amp + v * (h - 2.0 * amp) + dy;
            (x0 + x_norm * w, y)
        }
        WordArtWarpKind::DoubleWave => {
            // Two complete sinusoidal cycles across the horizontal span.
            let amp = adj.safe_adj1(0.14, 0.02, 0.32) * h;
            let shear = adj.safe_adj2(0.00, -0.20, 0.20);
            let dy = (u * 2.0 * TAU).sin() * amp;
            let x_norm = (u + (0.5 - v) * shear).clamp(0.0, 1.0);
            let y = y0 + amp + v * (h - 2.0 * amp) + dy;
            (x0 + x_norm * w, y)
        }
        WordArtWarpKind::Inflate => {
            // Convex vertical bulge peaking smoothly at u = 0.5.
            let bulge = adj.safe_adj1(0.28, 0.02, 0.44);
            let s = (u * PI).sin();
            let top = bulge * (1.0 - s);
            let bot = 1.0 - bulge * (1.0 - s);
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        WordArtWarpKind::Deflate => {
            // Concave hourglass waist pinching smoothly at u = 0.5 while preserving positive waist height.
            let pinch = adj.safe_adj1(0.28, 0.02, 0.42);
            let s = (u * PI).sin();
            let top = pinch * s;
            let bot = 1.0 - pinch * s;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        WordArtWarpKind::FadeRight => {
            // Linear perspective taper narrowing toward the right edge.
            let min_scale = adj.safe_adj1(0.38, 0.10, 0.95);
            let scale = 1.0 - (1.0 - min_scale) * u;
            let top = 0.5 * (1.0 - scale);
            (x0 + u * w, y0 + (top + v * scale) * h)
        }
        WordArtWarpKind::FadeLeft => {
            // Linear perspective taper narrowing toward the left edge.
            let min_scale = adj.safe_adj1(0.38, 0.10, 0.95);
            let scale = min_scale + (1.0 - min_scale) * u;
            let top = 0.5 * (1.0 - scale);
            (x0 + u * w, y0 + (top + v * scale) * h)
        }
        WordArtWarpKind::FadeUp => {
            // Perspective trapezoid narrowing toward the top edge (Star Wars crawl).
            let min_scale = adj.safe_adj1(0.38, 0.10, 0.95);
            let scale = min_scale + (1.0 - min_scale) * v;
            let left = 0.5 * (1.0 - scale);
            (x0 + (left + u * scale) * w, y0 + v * h)
        }
        WordArtWarpKind::FadeDown => {
            // Perspective trapezoid narrowing toward the bottom edge.
            let min_scale = adj.safe_adj1(0.38, 0.10, 0.95);
            let scale = 1.0 - (1.0 - min_scale) * v;
            let left = 0.5 * (1.0 - scale);
            (x0 + (left + u * scale) * w, y0 + v * h)
        }
        WordArtWarpKind::SlantUp => {
            // Uniform upward vertical shear from left to right.
            let slant = adj.safe_adj1(0.32, 0.02, 0.65);
            let top = (1.0 - u) * slant;
            let span = 1.0 - slant;
            (x0 + u * w, y0 + (top + v * span) * h)
        }
        WordArtWarpKind::SlantDown => {
            // Uniform downward vertical shear from left to right.
            let slant = adj.safe_adj1(0.32, 0.02, 0.65);
            let top = u * slant;
            let span = 1.0 - slant;
            (x0 + u * w, y0 + (top + v * span) * h)
        }
        WordArtWarpKind::CascadeUp => {
            // Classic rising cascade: top stays level while bottom climbs from left to right.
            let rise = adj.safe_adj1(0.45, 0.05, 0.78);
            let top = 0.0;
            let bot = 1.0 - rise * u;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        WordArtWarpKind::CascadeDown => {
            // Classic descending cascade: top stays level while bottom drops from left to right.
            let drop = adj.safe_adj1(0.45, 0.05, 0.78);
            let top = 0.0;
            let bot = (1.0 - drop) + drop * u;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        WordArtWarpKind::ChevronUp => {
            // Peaked upward chevron ridge centered at u = 0.5.
            let lift = adj.safe_adj1(0.28, 0.02, 0.55);
            let tent = 1.0 - (2.0 * u - 1.0).abs();
            let top = lift * (1.0 - tent);
            let span = 1.0 - lift;
            (x0 + u * w, y0 + (top + v * span) * h)
        }
        WordArtWarpKind::ChevronDown => {
            // Peaked downward chevron valley centered at u = 0.5.
            let drop = adj.safe_adj1(0.28, 0.02, 0.55);
            let tent = 1.0 - (2.0 * u - 1.0).abs();
            let top = drop * tent;
            let span = 1.0 - drop;
            (x0 + u * w, y0 + (top + v * span) * h)
        }
        WordArtWarpKind::TriangleUp => {
            // Flat base at bottom, triangular gable rising to apex at u = 0.5.
            let min_edge = adj.safe_adj1(0.22, 0.08, 0.85);
            let slope = 1.0 - min_edge;
            let top = (2.0 * u - 1.0).abs() * slope;
            (x0 + u * w, y0 + (top + v * (1.0 - top)) * h)
        }
        WordArtWarpKind::TriangleDown => {
            // Flat roof at top, inverted triangular keel peaking at u = 0.5.
            let min_edge = adj.safe_adj1(0.22, 0.08, 0.85);
            let slope = 1.0 - min_edge;
            let bot = 1.0 - (2.0 * u - 1.0).abs() * slope;
            (x0 + u * w, y0 + (v * bot) * h)
        }
        WordArtWarpKind::StopSign => {
            // Octagonal chamfered stop-sign envelope with flat center plateau.
            let cut_u = adj.safe_adj1(0.24, 0.05, 0.45);
            let cut_v = adj.safe_adj2(0.28, 0.05, 0.42);
            let chamfer = if u < cut_u {
                (cut_u - u) / cut_u
            } else if u > 1.0 - cut_u {
                (u - (1.0 - cut_u)) / cut_u
            } else {
                0.0
            };
            let top = chamfer * cut_v;
            let bot = 1.0 - chamfer * cut_v;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        WordArtWarpKind::DeflateInflate => {
            // Dual-band hourglass-above / bulge-below envelope joined continuously along midline.
            let amp = adj.safe_adj1(0.26, 0.04, 0.38);
            let split = adj.safe_adj2(0.50, 0.25, 0.75);
            let mid_y = (split - amp * (u * PI).sin()).clamp(0.10, 0.90);
            let y_norm = if v <= split {
                (v / split) * mid_y
            } else {
                mid_y + ((v - split) / (1.0 - split)) * (1.0 - mid_y)
            };
            (x0 + u * w, y0 + y_norm * h)
        }
        WordArtWarpKind::RingInside => {
            // Concave interior cylindrical ribbon wrapping around the back half of a tilted 3D ring.
            let depth = adj.safe_adj1(0.34, 0.08, 0.45);
            let foreshorten = adj.safe_adj2(0.28, 0.05, 0.50);
            // theta sweeps from PI (left edge) through PI/2 (back center) to 0 (right edge).
            let theta = PI * (1.0 - u);
            let (sin_t, cos_t) = theta.sin_cos();
            let cx = x0 + w * 0.5;
            let rx = w * 0.5;
            // Inside ring curves smoothly across [-rx, +rx] with cosine spacing for perspective.
            let x = cx + rx * (-cos_t);
            // Vertical center bows downward along the inner bowl and compresses in perspective.
            let band_h = h * (1.0 - depth) * (1.0 - foreshorten * sin_t);
            let center_y = y0 + h * (0.5 - depth * 0.35 + depth * 0.70 * sin_t);
            let y = center_y + (v - 0.5) * band_h;
            (x, y)
        }
    }
}

/// Numerical 2×2 Jacobian `((∂x/∂u, ∂y/∂u), (∂x/∂v, ∂y/∂v))` of [`eval_warp_uv`] at `(u, v)`.
///
/// Uses central differences in the interior and one-sided differences at the domain boundary
/// so tangent transport remains accurate right up to `u ∈ {0, 1}` and `v ∈ {0, 1}`.
pub fn eval_warp_jacobian(
    kind: WordArtWarpKind,
    u: f64,
    v: f64,
    bounds: RectPx,
    adj: WarpAdjustments,
) -> ((f64, f64), (f64, f64)) {
    const EPS: f64 = 1e-4;
    let u_c = u.clamp(0.0, 1.0);
    let v_c = v.clamp(0.0, 1.0);

    let u0 = (u_c - EPS).max(0.0);
    let u1 = (u_c + EPS).min(1.0);
    let du = (u1 - u0).max(1e-9);
    let pu0 = eval_warp_uv(kind, u0, v_c, bounds, adj);
    let pu1 = eval_warp_uv(kind, u1, v_c, bounds, adj);
    let dp_du = ((pu1.0 - pu0.0) / du, (pu1.1 - pu0.1) / du);

    let v0 = (v_c - EPS).max(0.0);
    let v1 = (v_c + EPS).min(1.0);
    let dv = (v1 - v0).max(1e-9);
    let pv0 = eval_warp_uv(kind, u_c, v0, bounds, adj);
    let pv1 = eval_warp_uv(kind, u_c, v1, bounds, adj);
    let dp_dv = ((pv1.0 - pv0.0) / dv, (pv1.1 - pv0.1) / dv);

    (dp_du, dp_dv)
}

/// Options controlling path subdivision and Bézier control-point warping fidelity.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WarpPathOptions {
    /// Maximum normalized segment length before subdividing lines/curves on curved warps.
    pub max_uv_segment: f64,
    /// Hard cap on subdivisions per verb to bound output vertex count deterministically.
    pub max_subdivisions_per_verb: usize,
    /// Blend weight `[0, 1]` between Jacobian tangent transport and direct control-point mapping
    /// for cubic/quadratic Bézier handles (`0.35` gives smooth, cusp-free glyph bowls).
    pub jacobian_blend: f64,
}

impl Default for WarpPathOptions {
    fn default() -> Self {
        Self {
            max_uv_segment: 0.08,
            max_subdivisions_per_verb: 10,
            jacobian_blend: 0.35,
        }
    }
}

/// Warp an arbitrary [`VectorPath`] from `src_bounds` into `dst_bounds` using `kind` and `adj`.
///
/// Straight segments are adaptively subdivided on curved warps, and quadratic/cubic Bézier
/// curves are split via de Casteljau when spanning large normalized distances before mapping
/// both endpoints and tangent handles smoothly through [`eval_warp_uv`] + [`eval_warp_jacobian`].
pub fn warp_vector_path(
    path: &VectorPath,
    src_bounds: RectPx,
    dst_bounds: RectPx,
    kind: WordArtWarpKind,
    adj: WarpAdjustments,
    opts: WarpPathOptions,
) -> VectorPath {
    if path.is_empty() {
        return VectorPath::new();
    }
    let src = sanitize_rect(src_bounds);
    let dst = sanitize_rect(dst_bounds);
    let max_seg = opts.max_uv_segment.clamp(0.02, 0.50);
    let max_sub = opts.max_subdivisions_per_verb.clamp(1, 24);
    let j_blend = if opts.jacobian_blend.is_finite() {
        opts.jacobian_blend.clamp(0.0, 1.0)
    } else {
        0.35
    };
    let curved = kind.is_curved();

    let to_uv = |x: f64, y: f64| -> (f64, f64) {
        (
            ((x - src.x) / src.width).clamp(0.0, 1.0),
            ((y - src.y) / src.height).clamp(0.0, 1.0),
        )
    };
    let map_uv = |uv: (f64, f64)| -> (f64, f64) { eval_warp_uv(kind, uv.0, uv.1, dst, adj) };

    let warp_handle = |anchor_uv: (f64, f64), handle_uv: (f64, f64)| -> (f64, f64) {
        let direct = map_uv(handle_uv);
        if j_blend <= 1e-6 || !curved {
            return direct;
        }
        let anchor_w = map_uv(anchor_uv);
        let (ju, jv) = eval_warp_jacobian(kind, anchor_uv.0, anchor_uv.1, dst, adj);
        let du = handle_uv.0 - anchor_uv.0;
        let dv = handle_uv.1 - anchor_uv.1;
        let transported = (
            anchor_w.0 + ju.0 * du + jv.0 * dv,
            anchor_w.1 + ju.1 * du + jv.1 * dv,
        );
        if !transported.0.is_finite() || !transported.1.is_finite() {
            return direct;
        }
        (
            direct.0 * (1.0 - j_blend) + transported.0 * j_blend,
            direct.1 * (1.0 - j_blend) + transported.1 * j_blend,
        )
    };

    let mut out = VectorPath::with_capacity(path.len() * 2);
    let mut cur_uv = (0.0, 0.0);
    let mut start_uv = (0.0, 0.0);

    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                cur_uv = to_uv(x, y);
                start_uv = cur_uv;
                let (wx, wy) = map_uv(cur_uv);
                out.move_to(wx, wy);
            }
            PathVerb::LineTo { x, y } => {
                let end_uv = to_uv(x, y);
                let dist = (end_uv.0 - cur_uv.0).hypot(end_uv.1 - cur_uv.1);
                let steps = if curved || dist > 0.25 {
                    ((dist / max_seg).ceil() as usize)
                        .max(1)
                        .min(max_sub.max(kind.recommended_subdivisions()))
                } else {
                    1
                };
                for s in 1..=steps {
                    let t = (s as f64) / (steps as f64);
                    let p_uv = (
                        cur_uv.0 + (end_uv.0 - cur_uv.0) * t,
                        cur_uv.1 + (end_uv.1 - cur_uv.1) * t,
                    );
                    let (wx, wy) = map_uv(p_uv);
                    out.line_to(wx, wy);
                }
                cur_uv = end_uv;
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let c_uv = to_uv(x1, y1);
                let end_uv = to_uv(x, y);
                let chord = (end_uv.0 - cur_uv.0).hypot(end_uv.1 - cur_uv.1);
                let pieces = if curved && chord > max_seg {
                    ((chord / max_seg).ceil() as usize).clamp(1, 4)
                } else {
                    1
                };
                let mut sub_quads = Vec::with_capacity(pieces);
                split_quad_uniform(cur_uv, c_uv, end_uv, pieces, &mut sub_quads);
                for (q0, q1, q2) in sub_quads {
                    // Use midpoint-averaged Jacobian handle transport for smooth quadratic curves.
                    let h_start = warp_handle(q0, q1);
                    let h_end = warp_handle(q2, q1);
                    let wc = (0.5 * (h_start.0 + h_end.0), 0.5 * (h_start.1 + h_end.1));
                    let we = map_uv(q2);
                    out.quad_to(wc.0, wc.1, we.0, we.1);
                }
                cur_uv = end_uv;
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let c1_uv = to_uv(x1, y1);
                let c2_uv = to_uv(x2, y2);
                let end_uv = to_uv(x, y);
                let chord = (end_uv.0 - cur_uv.0).hypot(end_uv.1 - cur_uv.1);
                let pieces = if curved && chord > max_seg {
                    ((chord / max_seg).ceil() as usize).clamp(1, 4)
                } else {
                    1
                };
                let mut sub_cubics = Vec::with_capacity(pieces);
                split_cubic_uniform(cur_uv, c1_uv, c2_uv, end_uv, pieces, &mut sub_cubics);
                for (p0, p1, p2, p3) in sub_cubics {
                    let wc1 = warp_handle(p0, p1);
                    let wc2 = warp_handle(p3, p2);
                    let we = map_uv(p3);
                    out.cubic_to(wc1.0, wc1.1, wc2.0, wc2.1, we.0, we.1);
                }
                cur_uv = end_uv;
            }
            PathVerb::Close => {
                // Close with intermediate curved seam if returning across a long edge on curved warps.
                let seam_dist = (start_uv.0 - cur_uv.0).hypot(start_uv.1 - cur_uv.1);
                if curved && seam_dist > max_seg * 1.5 {
                    let steps = ((seam_dist / max_seg).ceil() as usize).clamp(2, 6);
                    for s in 1..steps {
                        let t = (s as f64) / (steps as f64);
                        let p_uv = (
                            cur_uv.0 + (start_uv.0 - cur_uv.0) * t,
                            cur_uv.1 + (start_uv.1 - cur_uv.1) * t,
                        );
                        let (wx, wy) = map_uv(p_uv);
                        out.line_to(wx, wy);
                    }
                }
                out.close();
                cur_uv = start_uv;
            }
        }
    }
    out
}

#[inline]
fn lerp_pt(a: (f64, f64), b: (f64, f64), t: f64) -> (f64, f64) {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
}

type QuadSeg = ((f64, f64), (f64, f64), (f64, f64));
type CubicSeg = ((f64, f64), (f64, f64), (f64, f64), (f64, f64));

/// Split a quadratic Bézier curve `(p0, p1, p2)` into `n` uniform parameter pieces via de Casteljau.
fn split_quad_uniform(
    mut p0: (f64, f64),
    mut p1: (f64, f64),
    p2: (f64, f64),
    n: usize,
    out: &mut Vec<QuadSeg>,
) {
    let pieces = n.max(1);
    for i in 0..pieces {
        let remaining = (pieces - i) as f64;
        if remaining <= 1.0 {
            out.push((p0, p1, p2));
            break;
        }
        let t = 1.0 / remaining;
        let q0 = lerp_pt(p0, p1, t);
        let q1 = lerp_pt(p1, p2, t);
        let r = lerp_pt(q0, q1, t);
        out.push((p0, q0, r));
        p0 = r;
        p1 = q1;
    }
}

/// Split a cubic Bézier curve `(p0, p1, p2, p3)` into `n` uniform parameter pieces via de Casteljau.
fn split_cubic_uniform(
    mut p0: (f64, f64),
    mut p1: (f64, f64),
    mut p2: (f64, f64),
    p3: (f64, f64),
    n: usize,
    out: &mut Vec<CubicSeg>,
) {
    let pieces = n.max(1);
    for i in 0..pieces {
        let remaining = (pieces - i) as f64;
        if remaining <= 1.0 {
            out.push((p0, p1, p2, p3));
            break;
        }
        let t = 1.0 / remaining;
        let a = lerp_pt(p0, p1, t);
        let b = lerp_pt(p1, p2, t);
        let c = lerp_pt(p2, p3, t);
        let d = lerp_pt(a, b, t);
        let e = lerp_pt(b, c, t);
        let f = lerp_pt(d, e, t);
        out.push((p0, a, d, f));
        p0 = f;
        p1 = e;
        p2 = c;
    }
}

/// Horizontal line alignment for multi-line WordArt blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WordArtAlignment {
    Left,
    #[default]
    Center,
    Right,
    Justify,
}

/// Complete declarative WordArt / Hancom 글맵시 specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WordArtSpec {
    pub text: String,
    pub warp: WordArtWarpKind,
    #[serde(default)]
    pub adjustments: Option<WarpAdjustments>,
    #[serde(default = "default_wordart_font")]
    pub font_family: String,
    #[serde(default = "default_bold")]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    #[serde(default)]
    pub alignment: WordArtAlignment,
    /// Additional inter-character tracking in percentage (`0` = normal, `-20..=200`).
    #[serde(default)]
    pub letter_spacing_pct: i16,
    /// Line height ratio for multi-line WordArt (default `1.20`).
    #[serde(default = "default_line_height")]
    pub line_height_ratio: f64,
    /// Optional vertical stacking mode (top-to-bottom glyph placement before warping).
    #[serde(default)]
    pub vertical_text: bool,
    /// Subdivision & Bézier transport options.
    #[serde(default)]
    pub path_options: WarpPathOptions,
}

fn default_wordart_font() -> String {
    "함초롬돋움".to_string()
}

const fn default_bold() -> bool {
    true
}

const fn default_line_height() -> f64 {
    1.2
}

impl WordArtSpec {
    pub fn new(text: impl Into<String>, warp: WordArtWarpKind) -> Self {
        Self {
            text: text.into(),
            warp,
            adjustments: None,
            font_family: default_wordart_font(),
            bold: true,
            italic: false,
            alignment: WordArtAlignment::Center,
            letter_spacing_pct: 0,
            line_height_ratio: 1.2,
            vertical_text: false,
            path_options: WarpPathOptions::default(),
        }
    }

    pub fn with_adjustments(mut self, adj: WarpAdjustments) -> Self {
        self.adjustments = Some(adj);
        self
    }

    pub fn effective_adjustments(&self) -> WarpAdjustments {
        self.adjustments
            .unwrap_or_else(|| self.warp.default_adjustments())
    }
}

/// Build the complete warped [`VectorPath`] for a [`WordArtSpec`] fitted into `bounds`.
pub fn build_wordart_vector_path(spec: &WordArtSpec, bounds: RectPx) -> VectorPath {
    let lines: Vec<&str> = if spec.text.is_empty() {
        Vec::new()
    } else {
        spec.text.lines().collect()
    };
    if lines.is_empty() || !bounds.width.is_finite() || !bounds.height.is_finite() {
        return VectorPath::new();
    }
    if bounds.width <= 1e-6 || bounds.height <= 1e-6 {
        return VectorPath::new();
    }

    let ref_sz = 64.0;
    let line_ratio = if spec.line_height_ratio.is_finite() {
        spec.line_height_ratio.clamp(0.8, 2.5)
    } else {
        1.2
    };
    let line_h = ref_sz * line_ratio;
    let spacing = spec.letter_spacing_pct.clamp(-50, 200);

    let mut raw_combined = VectorPath::new();

    if spec.vertical_text {
        // Stack non-newline characters vertically along a single column.
        let mut cursor_y = ref_sz * 0.85;
        let step_y = ref_sz * (1.0 + f64::from(spacing) / 400.0).clamp(0.7, 2.0);
        for ch in spec.text.chars().filter(|c| *c != '\n' && *c != '\r') {
            let s = ch.to_string();
            let (cmds, _) =
                font_metrics::outline_text_run_styled(&s, 0.0, cursor_y, ref_sz, spec.bold, 100, 0);
            let glyph_path = if !cmds.is_empty() {
                VectorPath::from_path_cmds(&cmds)
            } else {
                build_geometric_fallback_line(&s, cursor_y, ref_sz)
            };
            append_translated_path(&mut raw_combined, &glyph_path, 0.0, 0.0, spec.italic);
            cursor_y += step_y;
        }
    } else {
        let mut line_entries: Vec<(VectorPath, f64)> = Vec::with_capacity(lines.len());
        let mut max_w = 1.0f64;

        for (idx, line) in lines.iter().enumerate() {
            let baseline_y = (idx as f64) * line_h + ref_sz * 0.85;
            let (cmds, adv) = font_metrics::outline_text_run_styled(
                line, 0.0, baseline_y, ref_sz, spec.bold, 100, spacing,
            );
            let (path, width) = if !cmds.is_empty() {
                (VectorPath::from_path_cmds(&cmds), adv.max(1.0))
            } else {
                let fb = build_geometric_fallback_line(line, baseline_y, ref_sz);
                let w = fb
                    .bounding_box()
                    .map_or((line.chars().count().max(1) as f64) * ref_sz * 0.62, |r| {
                        r.width.max(1.0)
                    });
                (fb, w)
            };
            max_w = max_w.max(width);
            line_entries.push((path, width));
        }

        for (path, width) in line_entries {
            let dx = match spec.alignment {
                WordArtAlignment::Left => 0.0,
                WordArtAlignment::Center => (max_w - width) * 0.5,
                WordArtAlignment::Right => max_w - width,
                WordArtAlignment::Justify => 0.0,
            };
            let scale_x = if spec.alignment == WordArtAlignment::Justify && width > 1.0 {
                (max_w / width).clamp(1.0, 2.5)
            } else {
                1.0
            };
            if (scale_x - 1.0).abs() > 1e-4 {
                let scaled = path.transform(&Transform2D::scale(scale_x, 1.0));
                append_translated_path(&mut raw_combined, &scaled, dx, 0.0, spec.italic);
            } else {
                append_translated_path(&mut raw_combined, &path, dx, 0.0, spec.italic);
            }
        }
    }

    let Some(src_bb) = raw_combined.bounding_box() else {
        return VectorPath::new();
    };
    let adj = spec.effective_adjustments();
    warp_vector_path(
        &raw_combined,
        src_bb,
        bounds,
        spec.warp,
        adj,
        spec.path_options,
    )
}

fn append_translated_path(dst: &mut VectorPath, src: &VectorPath, dx: f64, dy: f64, italic: bool) {
    let shear = if italic { -0.18 } else { 0.0 };
    let shift = |x: f64, y: f64| -> (f64, f64) { (x + dx + y * shear, y + dy) };
    for &verb in &src.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                let (nx, ny) = shift(x, y);
                dst.move_to(nx, ny);
            }
            PathVerb::LineTo { x, y } => {
                let (nx, ny) = shift(x, y);
                dst.line_to(nx, ny);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let (nx1, ny1) = shift(x1, y1);
                let (nx, ny) = shift(x, y);
                dst.quad_to(nx1, ny1, nx, ny);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (nx1, ny1) = shift(x1, y1);
                let (nx2, ny2) = shift(x2, y2);
                let (nx, ny) = shift(x, y);
                dst.cubic_to(nx1, ny1, nx2, ny2, nx, ny);
            }
            PathVerb::Close => {
                dst.close();
            }
        }
    }
}

/// Deterministic geometric glyph-block fallback (using rounded Bézier silhouettes so even
/// fontless WASM builds exercise true cubic Bézier warping paths).
fn build_geometric_fallback_line(line: &str, baseline_y: f64, font_size: f64) -> VectorPath {
    let mut path = VectorPath::new();
    let mut x = 0.0;
    let h = font_size * 0.74;
    let y_top = baseline_y - h;
    for ch in line.chars() {
        let is_wide = ch as u32 >= 0x1100;
        let advance = if is_wide {
            font_size * 0.92
        } else {
            font_size * 0.60
        };
        if !ch.is_whitespace() {
            let gw = advance * 0.80;
            let r = (gw.min(h) * 0.16).max(1.0);
            let glyph_rect = VectorPath::from_rounded_rect(x, y_top, gw, h, r, r);
            path.verbs.extend(glyph_rect.verbs);
        }
        x += advance;
    }
    path
}

/// Sample a uniform `(cols + 1) × (rows + 1)` parametric mesh across `[0, 1]²` for any warp.
///
/// Useful for continuity verification, bounding-box inspection, and debug grid overlays.
pub fn sample_warp_grid(
    kind: WordArtWarpKind,
    bounds: RectPx,
    adj: WarpAdjustments,
    cols: usize,
    rows: usize,
) -> Vec<Vec<(f64, f64)>> {
    let c = cols.max(1);
    let r = rows.max(1);
    let mut grid = Vec::with_capacity(r + 1);
    for row in 0..=r {
        let v = (row as f64) / (r as f64);
        let mut line = Vec::with_capacity(c + 1);
        for col in 0..=c {
            let u = (col as f64) / (c as f64);
            line.push(eval_warp_uv(kind, u, v, bounds, adj));
        }
        grid.push(line);
    }
    grid
}

/// Render a [`WordArtSpec`] into Paint IR v2 (`LayerNode` + `Vec<PaintCommand>`) with optional
/// fill brush, outline stroke, and drop shadow.
pub fn render_wordart_to_layer(
    spec: &WordArtSpec,
    bounds: RectPx,
    fill: PaintBrush,
    stroke: Option<(StrokeStyle, PaintColor)>,
    shadow: Option<(f64, f64, PaintColor)>,
) -> (LayerNode, Vec<PaintCommand>) {
    let path = build_wordart_vector_path(spec, bounds);
    let mut cmds = Vec::new();
    if path.is_empty() {
        return (
            LayerNode::semantic_group(SemanticRole::Shape, Vec::new()),
            cmds,
        );
    }

    if let Some((dx, dy, color)) = shadow
        && dx.is_finite()
        && dy.is_finite()
        && color.a > 0
    {
        let shifted = path.transform(&Transform2D::translate(dx, dy));
        cmds.push(PaintCommand::FillPath {
            path: shifted,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(color),
        });
    }

    cmds.push(PaintCommand::FillPath {
        path: path.clone(),
        fill_rule: FillRule::NonZero,
        brush: fill,
    });

    if let Some((style, color)) = stroke
        && style.width > 0.0
        && style.is_finite()
    {
        cmds.push(PaintCommand::StrokePath {
            path,
            stroke: style,
            color,
        });
    }

    let node = LayerNode::semantic_group(SemanticRole::Shape, vec![LayerNode::leaf(cmds.clone())]);
    (node, cmds)
}

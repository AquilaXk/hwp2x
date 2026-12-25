//! Diagonal Split-Cell Multi-Label Geometry, 12-Zone Banded Table Style Resolver,
//! and Cell Overflow Red-Triangle Markers (`visual_fx::diagonal_and_bands`).
//!
//! Covers three high-precision institutional table features:
//! 1. **Diagonal Split-Cell Multi-Label Geometry**:
//!    - 1-diagonal 2-label (`SingleBackslash`, `SingleSlash`)
//!    - 2-diagonal 3-label corner fans (`CornerFanTopLeft`, `CornerFanBottomRight`,
//!      `CornerFanTopRight`, `CornerFanBottomLeft`)
//!    - X-cross 4-label (`CrossX`)
//!    - Exact convex-polygon half-plane insetting & maximum-area inscribed axis-aligned
//!      safe-box calculation guaranteeing strictly non-overlapping label rects inside every
//!      triangular/polygonal partition.
//! 2. **Office / Hancom 12-Zone Banded Table Style Resolver**:
//!    - Deterministic priority cascade across `WholeTable` base + all 12 conditional zones
//!      (`OddColBand`, `EvenColBand`, `OddRowBand`, `EvenRowBand`, `FirstCol`, `LastCol`,
//!      `HeaderRow`, `TotalRow`, `TopLeftCorner`, `TopRightCorner`, `BottomLeftCorner`,
//!      `BottomRightCorner`) + direct cell overrides.
//!    - Multi-row headers/totals, configurable band sizes `1..N`, and 6 institutional presets.
//! 3. **Cell Overflow Red-Triangle Markers**:
//!    - Corner red-triangle truncation/comment markers and Hancom fixed-height overflow `+`
//!      badges cleanly clamped inside cell bounds.

use crate::paint::{
    BorderLineStyle, ClipShape, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeStyle, TextDecorations, VectorPath,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const GEO_EPS: f64 = 1e-7;

// ===========================================================================
// 1. Diagonal Split-Cell Multi-Label Geometry
// ===========================================================================

/// Diagonal cell partitioning topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiagonalSplitMode {
    /// Single top-left to bottom-right diagonal (`\`): 2 triangular regions
    /// `[0: Top-Right, 1: Bottom-Left]`.
    #[default]
    SingleBackslash,
    /// Single bottom-left to top-right diagonal (`/`): 2 triangular regions
    /// `[0: Top-Left, 1: Bottom-Right]`.
    SingleSlash,
    /// Two diagonals fanning out from the Top-Left corner to the Right edge and Bottom edge:
    /// 3 regions `[0: Top-Right, 1: Middle-BottomRight, 2: Bottom-Left]`.
    CornerFanTopLeft,
    /// Two diagonals fanning out from the Bottom-Right corner to the Top edge and Left edge:
    /// 3 regions `[0: Top-Left, 1: Top-Right, 2: Bottom-Left]`.
    CornerFanBottomRight,
    /// Two diagonals fanning out from the Top-Right corner to the Left edge and Bottom edge:
    /// 3 regions `[0: Top-Left, 1: Middle-BottomLeft, 2: Bottom-Right]`.
    CornerFanTopRight,
    /// Two diagonals fanning out from the Bottom-Left corner to the Top edge and Right edge:
    /// 3 regions `[0: Top-Left, 1: Middle-TopRight, 2: Bottom-Right]`.
    CornerFanBottomLeft,
    /// Full X-cross (both `\` and `/` meeting at center): 4 triangular quadrants
    /// `[0: Top, 1: Right, 2: Bottom, 3: Left]`.
    CrossX,
}

impl DiagonalSplitMode {
    /// Expected number of partitioned label regions for this topology.
    pub const fn region_count(self) -> usize {
        match self {
            Self::SingleBackslash | Self::SingleSlash => 2,
            Self::CornerFanTopLeft
            | Self::CornerFanBottomRight
            | Self::CornerFanTopRight
            | Self::CornerFanBottomLeft => 3,
            Self::CrossX => 4,
        }
    }

    /// Number of diagonal divider segments emitted for this topology.
    pub const fn divider_count(self) -> usize {
        match self {
            Self::SingleBackslash | Self::SingleSlash => 1,
            Self::CornerFanTopLeft
            | Self::CornerFanBottomRight
            | Self::CornerFanTopRight
            | Self::CornerFanBottomLeft
            | Self::CrossX => 2,
        }
    }
}

/// Horizontal text alignment preference inside a split-header safe box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitLabelAlign {
    Left,
    #[default]
    Center,
    Right,
}

/// Styled label assigned to one partitioned sub-region of a diagonal split header cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagonalLabelSpec {
    pub text: String,
    pub font_family: String,
    pub font_size_px: f64,
    pub bold: bool,
    pub italic: bool,
    pub color: PaintColor,
    #[serde(default)]
    pub align: SplitLabelAlign,
}

impl DiagonalLabelSpec {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            font_family: "Malgun Gothic".to_string(),
            font_size_px: 10.0,
            bold: true,
            italic: false,
            color: PaintColor::rgb(17, 24, 39),
            align: SplitLabelAlign::Center,
        }
    }

    pub fn with_font_size(mut self, px: f64) -> Self {
        self.font_size_px = px;
        self
    }

    pub fn with_color(mut self, color: PaintColor) -> Self {
        self.color = color;
        self
    }
}

/// Complete specification for a diagonal split-header cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagonalHeaderSpec {
    pub mode: DiagonalSplitMode,
    /// Labels ordered by canonical region index (`0..mode.region_count()`).
    pub labels: Vec<DiagonalLabelSpec>,
    /// Anchor ratio along the horizontal target edge for 2-diagonal corner fans (`0.2..0.8`).
    pub fan_split_x_ratio: f64,
    /// Anchor ratio along the vertical target edge for 2-diagonal corner fans (`0.2..0.8`).
    pub fan_split_y_ratio: f64,
    pub divider_color: PaintColor,
    pub divider_width_px: f64,
    pub divider_style: BorderLineStyle,
    /// Minimum safety margin (px) keeping every label safe-box strictly clear of diagonal lines
    /// and cell borders.
    pub label_margin_px: f64,
    /// Whether to clip each label text run to its exact triangular/convex partition polygon.
    pub clip_labels_to_region: bool,
}

impl Default for DiagonalHeaderSpec {
    fn default() -> Self {
        Self {
            mode: DiagonalSplitMode::SingleBackslash,
            labels: Vec::new(),
            fan_split_x_ratio: 0.5,
            fan_split_y_ratio: 0.5,
            divider_color: PaintColor::rgb(75, 85, 99),
            divider_width_px: 0.9,
            divider_style: BorderLineStyle::Solid,
            label_margin_px: 2.5,
            clip_labels_to_region: true,
        }
    }
}

impl DiagonalHeaderSpec {
    pub fn two_label(
        mode: DiagonalSplitMode,
        first: impl Into<String>,
        second: impl Into<String>,
    ) -> Self {
        Self {
            mode,
            labels: vec![
                DiagonalLabelSpec::new(first),
                DiagonalLabelSpec::new(second),
            ],
            ..Self::default()
        }
    }

    pub fn three_label_fan(
        mode: DiagonalSplitMode,
        first: impl Into<String>,
        second: impl Into<String>,
        third: impl Into<String>,
    ) -> Self {
        Self {
            mode,
            labels: vec![
                DiagonalLabelSpec::new(first),
                DiagonalLabelSpec::new(second),
                DiagonalLabelSpec::new(third),
            ],
            ..Self::default()
        }
    }

    pub fn four_label_cross(
        top: impl Into<String>,
        right: impl Into<String>,
        bottom: impl Into<String>,
        left: impl Into<String>,
    ) -> Self {
        Self {
            mode: DiagonalSplitMode::CrossX,
            labels: vec![
                DiagonalLabelSpec::new(top),
                DiagonalLabelSpec::new(right),
                DiagonalLabelSpec::new(bottom),
                DiagonalLabelSpec::new(left),
            ],
            ..Self::default()
        }
    }
}

/// Line segment divider separating diagonal header regions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagonalDividerLine {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

/// Solved geometry and text placement for one triangular/convex partition of a split header cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagonalLabelRegion {
    pub region_index: usize,
    /// Exact clockwise vertices of this cell partition in screen Y-down coordinates.
    pub polygon: Vec<(f64, f64)>,
    /// Inset convex polygon cleared from cell borders & divider strokes.
    pub inset_polygon: Vec<(f64, f64)>,
    /// Exact area of `polygon` in square pixels.
    pub area_px2: f64,
    /// Centroid `(cx, cy)` of `polygon`.
    pub centroid: (f64, f64),
    /// Maximum-area axis-aligned rectangle guaranteed strictly inside `inset_polygon`
    /// and provably disjoint from every sibling region's `safe_box`.
    pub safe_box: RectPx,
    /// Computed text baseline X/Y and fitted font size for the region's label (if present).
    pub text_x: f64,
    pub text_baseline_y: f64,
    pub fitted_font_size_px: f64,
    pub estimated_text_width_px: f64,
    pub label: Option<DiagonalLabelSpec>,
}

/// Complete solved diagonal split-header layout for a single table cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SolvedDiagonalHeader {
    pub cell_rect: RectPx,
    pub mode: DiagonalSplitMode,
    pub dividers: Vec<DiagonalDividerLine>,
    pub regions: Vec<DiagonalLabelRegion>,
}

/// Signed area of a 2D polygon in screen Y-down coordinates (positive for clockwise winding).
pub fn convex_polygon_signed_area(pts: &[(f64, f64)]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..pts.len() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % pts.len()];
        sum += x0 * y1 - x1 * y0;
    }
    sum * 0.5
}

/// Normalize a convex polygon to strictly clockwise (positive signed area in Y-down screen coords).
fn ensure_cw_winding(mut pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    if convex_polygon_signed_area(&pts) < 0.0 {
        pts.reverse();
    }
    pts
}

/// Exact area-weighted centroid of a simple polygon.
pub fn convex_polygon_centroid(pts: &[(f64, f64)]) -> (f64, f64) {
    if pts.is_empty() {
        return (0.0, 0.0);
    }
    if pts.len() < 3 {
        let n = pts.len() as f64;
        return (
            pts.iter().map(|p| p.0).sum::<f64>() / n,
            pts.iter().map(|p| p.1).sum::<f64>() / n,
        );
    }
    let mut area2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..pts.len() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % pts.len()];
        let cross = x0 * y1 - x1 * y0;
        area2 += cross;
        cx += (x0 + x1) * cross;
        cy += (y0 + y1) * cross;
    }
    if area2.abs() <= GEO_EPS {
        let n = pts.len() as f64;
        return (
            pts.iter().map(|p| p.0).sum::<f64>() / n,
            pts.iter().map(|p| p.1).sum::<f64>() / n,
        );
    }
    (cx / (3.0 * area2), cy / (3.0 * area2))
}

/// Test whether point `(px, py)` lies inside or on the boundary of a CW convex polygon
/// (within tolerance `eps`).
pub fn point_in_cw_convex_polygon(px: f64, py: f64, cw_poly: &[(f64, f64)], eps: f64) -> bool {
    if cw_poly.len() < 3 {
        return false;
    }
    for i in 0..cw_poly.len() {
        let (ax, ay) = cw_poly[i];
        let (bx, by) = cw_poly[(i + 1) % cw_poly.len()];
        let dx = bx - ax;
        let dy = by - ay;
        let len = dx.hypot(dy);
        if len <= GEO_EPS {
            continue;
        }
        // Signed inward perpendicular distance from edge `(a -> b)` in Y-down CW winding.
        let dist = (dx * (py - ay) - dy * (px - ax)) / len;
        if dist < -eps {
            return false;
        }
    }
    true
}

/// Clip a convex polygon against a single half-plane defined by point `(ox, oy)` and unit edge
/// direction `(ux, uy)`, keeping the interior side `ux * (y - oy) - uy * (x - ox) >= 0`.
fn clip_convex_by_half_plane(
    poly: &[(f64, f64)],
    ox: f64,
    oy: f64,
    ux: f64,
    uy: f64,
) -> Vec<(f64, f64)> {
    if poly.is_empty() {
        return Vec::new();
    }
    let eval = |p: (f64, f64)| -> f64 { ux * (p.1 - oy) - uy * (p.0 - ox) };
    let mut out = Vec::with_capacity(poly.len() + 1);
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        let da = eval(a);
        let db = eval(b);
        let a_in = da >= -1e-9;
        let b_in = db >= -1e-9;

        if a_in && b_in {
            out.push(b);
        } else if a_in && !b_in {
            let denom = da - db;
            if denom.abs() > 1e-12 {
                let t = (da / denom).clamp(0.0, 1.0);
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
        } else if !a_in && b_in {
            let denom = da - db;
            if denom.abs() > 1e-12 {
                let t = (da / denom).clamp(0.0, 1.0);
                out.push((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t));
            }
            out.push(b);
        }
    }
    out
}

/// Inset every edge of a CW convex polygon inward by `distance_px` using exact half-plane clipping.
pub fn inset_cw_convex_polygon(cw_poly: &[(f64, f64)], distance_px: f64) -> Vec<(f64, f64)> {
    if cw_poly.len() < 3 || distance_px <= GEO_EPS {
        return cw_poly.to_vec();
    }
    let mut clipped = cw_poly.to_vec();
    for i in 0..cw_poly.len() {
        let (ax, ay) = cw_poly[i];
        let (bx, by) = cw_poly[(i + 1) % cw_poly.len()];
        let dx = bx - ax;
        let dy = by - ay;
        let len = dx.hypot(dy);
        if len <= GEO_EPS {
            continue;
        }
        let ux = dx / len;
        let uy = dy / len;
        // Inward unit normal for CW winding in Y-down coords is `(-uy, ux)`.
        let ox = ax - uy * distance_px;
        let oy = ay + ux * distance_px;
        clipped = clip_convex_by_half_plane(&clipped, ox, oy, ux, uy);
        if clipped.len() < 3 {
            return Vec::new();
        }
    }
    if convex_polygon_signed_area(&clipped) > GEO_EPS {
        clipped
    } else {
        Vec::new()
    }
}

/// Compute the horizontal intersection interval `[x_min, x_max]` of a convex polygon with `Y = y`.
pub fn horizontal_interval_at_y(poly: &[(f64, f64)], y: f64) -> Option<(f64, f64)> {
    if poly.len() < 3 {
        return None;
    }
    let mut x_min = f64::INFINITY;
    let mut x_max = f64::NEG_INFINITY;
    let n = poly.len();
    for i in 0..n {
        let (x0, y0) = poly[i];
        let (x1, y1) = poly[(i + 1) % n];
        if (y0 - y).abs() <= 1e-9 && (y1 - y).abs() <= 1e-9 {
            x_min = x_min.min(x0.min(x1));
            x_max = x_max.max(x0.max(x1));
        } else if (y0 <= y + 1e-9 && y1 >= y - 1e-9) || (y1 <= y + 1e-9 && y0 >= y - 1e-9) {
            let dy = y1 - y0;
            if dy.abs() > 1e-12 {
                let t = ((y - y0) / dy).clamp(0.0, 1.0);
                let x = x0 + (x1 - x0) * t;
                x_min = x_min.min(x);
                x_max = x_max.max(x);
            }
        }
    }
    if x_min.is_finite() && x_max.is_finite() && x_max >= x_min {
        Some((x_min, x_max))
    } else {
        None
    }
}

/// Compute the maximum-area inscribed axis-aligned rectangle strictly inside a convex polygon.
///
/// By convexity of horizontal slices (`x_left(y)` convex, `x_right(y)` concave), for any vertical
/// slab `[y_top, y_bot]`, the widest inscribed rectangle spans
/// `[max(x_left(y_top), x_left(y_bot)), min(x_right(y_top), x_right(y_bot))]`.
pub fn max_inscribed_rect_in_convex_polygon(cw_poly: &[(f64, f64)]) -> RectPx {
    if cw_poly.len() < 3 {
        return RectPx {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
    }

    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(_, y) in cw_poly {
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let span_y = max_y - min_y;
    if !span_y.is_finite() || span_y <= GEO_EPS {
        let (cx, cy) = convex_polygon_centroid(cw_poly);
        return RectPx {
            x: cx,
            y: cy,
            width: 0.0,
            height: 0.0,
        };
    }

    // Collect candidate Y levels: uniform grid + polygon vertex Ys for exact triangle optimum.
    const SAMPLES: usize = 20;
    let mut ys = Vec::with_capacity(SAMPLES + cw_poly.len() + 2);
    for i in 1..SAMPLES {
        let f = (i as f64) / (SAMPLES as f64);
        ys.push(min_y + span_y * f);
    }
    for &(_, vy) in cw_poly {
        let clamped = vy.clamp(min_y + span_y * 1e-4, max_y - span_y * 1e-4);
        ys.push(clamped);
    }
    ys.sort_by(f64::total_cmp);
    ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-5);

    let intervals: Vec<(f64, f64, f64)> = ys
        .into_iter()
        .filter_map(|y| horizontal_interval_at_y(cw_poly, y).map(|(xl, xr)| (y, xl, xr)))
        .collect();

    let mut best_area = -1.0f64;
    let mut best_rect = {
        let (cx, cy) = convex_polygon_centroid(cw_poly);
        RectPx {
            x: cx,
            y: cy,
            width: 0.0,
            height: 0.0,
        }
    };

    for (i, &(y_top, xl_top, xr_top)) in intervals.iter().enumerate() {
        for &(y_bot, xl_bot, xr_bot) in &intervals[(i + 1)..] {
            let h = y_bot - y_top;
            if h <= GEO_EPS {
                continue;
            }
            let x_lo = xl_top.max(xl_bot);
            let x_hi = xr_top.min(xr_bot);
            let w = x_hi - x_lo;
            if w <= GEO_EPS {
                continue;
            }
            let area = w * h;
            if area > best_area {
                best_area = area;
                best_rect = RectPx {
                    x: x_lo,
                    y: y_top,
                    width: w,
                    height: h,
                };
            }
        }
    }

    best_rect
}

/// Partition `cell_rect` into exact diagonal divider lines and CW convex polygons for `mode`.
pub fn partition_diagonal_cell(
    cell_rect: RectPx,
    mode: DiagonalSplitMode,
    fan_split_x_ratio: f64,
    fan_split_y_ratio: f64,
) -> (Vec<DiagonalDividerLine>, Vec<Vec<(f64, f64)>>) {
    let x0 = if cell_rect.x.is_finite() {
        cell_rect.x
    } else {
        0.0
    };
    let y0 = if cell_rect.y.is_finite() {
        cell_rect.y
    } else {
        0.0
    };
    let w = if cell_rect.width.is_finite() {
        cell_rect.width.max(0.0)
    } else {
        0.0
    };
    let h = if cell_rect.height.is_finite() {
        cell_rect.height.max(0.0)
    } else {
        0.0
    };
    let x1 = x0 + w;
    let y1 = y0 + h;
    let tl = (x0, y0);
    let tr = (x1, y0);
    let br = (x1, y1);
    let bl = (x0, y1);

    let rx = if fan_split_x_ratio.is_finite() {
        fan_split_x_ratio.clamp(0.18, 0.82)
    } else {
        0.5
    };
    let ry = if fan_split_y_ratio.is_finite() {
        fan_split_y_ratio.clamp(0.18, 0.82)
    } else {
        0.5
    };
    let mx = x0 + w * rx;
    let my = y0 + h * ry;

    let (dividers, raw_polys) = match mode {
        DiagonalSplitMode::SingleBackslash => (
            vec![DiagonalDividerLine {
                x1: tl.0,
                y1: tl.1,
                x2: br.0,
                y2: br.1,
            }],
            vec![vec![tl, tr, br], vec![tl, br, bl]],
        ),
        DiagonalSplitMode::SingleSlash => (
            vec![DiagonalDividerLine {
                x1: bl.0,
                y1: bl.1,
                x2: tr.0,
                y2: tr.1,
            }],
            vec![vec![tl, tr, bl], vec![tr, br, bl]],
        ),
        DiagonalSplitMode::CornerFanTopLeft => {
            let right_mid = (x1, my);
            let bottom_mid = (mx, y1);
            (
                vec![
                    DiagonalDividerLine {
                        x1: tl.0,
                        y1: tl.1,
                        x2: right_mid.0,
                        y2: right_mid.1,
                    },
                    DiagonalDividerLine {
                        x1: tl.0,
                        y1: tl.1,
                        x2: bottom_mid.0,
                        y2: bottom_mid.1,
                    },
                ],
                vec![
                    vec![tl, tr, right_mid],
                    vec![tl, right_mid, br, bottom_mid],
                    vec![tl, bottom_mid, bl],
                ],
            )
        }
        DiagonalSplitMode::CornerFanBottomRight => {
            let top_mid = (mx, y0);
            let left_mid = (x0, my);
            (
                vec![
                    DiagonalDividerLine {
                        x1: br.0,
                        y1: br.1,
                        x2: top_mid.0,
                        y2: top_mid.1,
                    },
                    DiagonalDividerLine {
                        x1: br.0,
                        y1: br.1,
                        x2: left_mid.0,
                        y2: left_mid.1,
                    },
                ],
                vec![
                    vec![tl, top_mid, br, left_mid],
                    vec![top_mid, tr, br],
                    vec![left_mid, br, bl],
                ],
            )
        }
        DiagonalSplitMode::CornerFanTopRight => {
            let left_mid = (x0, my);
            let bottom_mid = (mx, y1);
            (
                vec![
                    DiagonalDividerLine {
                        x1: tr.0,
                        y1: tr.1,
                        x2: left_mid.0,
                        y2: left_mid.1,
                    },
                    DiagonalDividerLine {
                        x1: tr.0,
                        y1: tr.1,
                        x2: bottom_mid.0,
                        y2: bottom_mid.1,
                    },
                ],
                vec![
                    vec![tl, tr, left_mid],
                    vec![left_mid, tr, bottom_mid, bl],
                    vec![tr, br, bottom_mid],
                ],
            )
        }
        DiagonalSplitMode::CornerFanBottomLeft => {
            let top_mid = (mx, y0);
            let right_mid = (x1, my);
            (
                vec![
                    DiagonalDividerLine {
                        x1: bl.0,
                        y1: bl.1,
                        x2: top_mid.0,
                        y2: top_mid.1,
                    },
                    DiagonalDividerLine {
                        x1: bl.0,
                        y1: bl.1,
                        x2: right_mid.0,
                        y2: right_mid.1,
                    },
                ],
                vec![
                    vec![tl, top_mid, bl],
                    vec![top_mid, tr, right_mid, bl],
                    vec![right_mid, br, bl],
                ],
            )
        }
        DiagonalSplitMode::CrossX => {
            let center = (x0 + w * 0.5, y0 + h * 0.5);
            (
                vec![
                    DiagonalDividerLine {
                        x1: tl.0,
                        y1: tl.1,
                        x2: br.0,
                        y2: br.1,
                    },
                    DiagonalDividerLine {
                        x1: bl.0,
                        y1: bl.1,
                        x2: tr.0,
                        y2: tr.1,
                    },
                ],
                vec![
                    vec![tl, tr, center], // 0: Top
                    vec![tr, br, center], // 1: Right
                    vec![br, bl, center], // 2: Bottom
                    vec![bl, tl, center], // 3: Left
                ],
            )
        }
    };

    let polys = raw_polys.into_iter().map(ensure_cw_winding).collect();
    (dividers, polys)
}

/// Estimate visual horizontal width of `text` at `font_size_px` (CJK full-width aware).
pub fn estimate_split_label_width(text: &str, font_size_px: f64, bold: bool) -> f64 {
    let scale = if bold { 1.06 } else { 1.0 };
    let mut units = 0.0f64;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            units += 0.30;
        } else if ch.is_ascii() {
            units += 0.56;
        } else {
            // Hangul / CJK full-width glyph advance.
            units += 0.98;
        }
    }
    (units * font_size_px.max(0.0) * scale).max(0.0)
}

/// Solve exact diagonal dividers, convex partitions, non-overlapping label safe-boxes,
/// and auto-fitted text positions for a diagonal split header cell.
pub fn solve_diagonal_header(cell_rect: RectPx, spec: &DiagonalHeaderSpec) -> SolvedDiagonalHeader {
    let (dividers, polygons) = partition_diagonal_cell(
        cell_rect,
        spec.mode,
        spec.fan_split_x_ratio,
        spec.fan_split_y_ratio,
    );

    let base_margin = if spec.label_margin_px.is_finite() {
        spec.label_margin_px.max(0.0)
    } else {
        2.0
    };
    let half_stroke = if spec.divider_width_px.is_finite() && spec.divider_width_px > 0.0 {
        spec.divider_width_px * 0.5
    } else {
        0.45
    };
    let desired_inset = (base_margin + half_stroke).max(0.5);

    let mut regions = Vec::with_capacity(polygons.len());
    for (idx, poly) in polygons.into_iter().enumerate() {
        let area_px2 = convex_polygon_signed_area(&poly).max(0.0);
        let centroid = convex_polygon_centroid(&poly);

        // Adaptively step down inset distance if the cell is very small so we never collapse
        // a valid partition into an empty polygon.
        let inset_polygon = [1.0, 0.5, 0.25, 0.1, 0.02]
            .into_iter()
            .find_map(|factor| {
                let candidate = inset_cw_convex_polygon(&poly, desired_inset * factor);
                (!candidate.is_empty()).then_some(candidate)
            })
            .unwrap_or_else(|| poly.clone());

        let safe_box = max_inscribed_rect_in_convex_polygon(&inset_polygon);
        let label_opt = spec.labels.get(idx).cloned();

        let (text_x, text_baseline_y, fitted_font_size_px, estimated_text_width_px) =
            if let Some(ref lbl) = label_opt {
                let base_size = if lbl.font_size_px.is_finite() && lbl.font_size_px > 0.0 {
                    lbl.font_size_px
                } else {
                    10.0
                };
                // Fit font size cleanly inside `safe_box` height and width.
                let max_by_h = (safe_box.height * 0.78).max(4.0);
                let mut font_sz = base_size.min(max_by_h);
                let raw_w = estimate_split_label_width(&lbl.text, font_sz, lbl.bold);
                if raw_w > safe_box.width && safe_box.width > 1.0 && raw_w > GEO_EPS {
                    font_sz = (font_sz * (safe_box.width / raw_w)).max(4.0);
                }
                let final_w = estimate_split_label_width(&lbl.text, font_sz, lbl.bold)
                    .min(safe_box.width.max(0.0));
                let tx = match lbl.align {
                    SplitLabelAlign::Left => safe_box.x,
                    SplitLabelAlign::Center => {
                        safe_box.x + (safe_box.width - final_w).max(0.0) * 0.5
                    }
                    SplitLabelAlign::Right => safe_box.x + (safe_box.width - final_w).max(0.0),
                };
                let baseline_y = safe_box.y + (safe_box.height + font_sz * 0.72) * 0.5;
                (tx, baseline_y, font_sz, final_w)
            } else {
                (
                    safe_box.x + safe_box.width * 0.5,
                    safe_box.y + safe_box.height * 0.5,
                    0.0,
                    0.0,
                )
            };

        regions.push(DiagonalLabelRegion {
            region_index: idx,
            polygon: poly,
            inset_polygon,
            area_px2,
            centroid,
            safe_box,
            text_x,
            text_baseline_y,
            fitted_font_size_px,
            estimated_text_width_px,
            label: label_opt,
        });
    }

    SolvedDiagonalHeader {
        cell_rect,
        mode: spec.mode,
        dividers,
        regions,
    }
}

/// Compute overlap area between two axis-aligned rectangles (0.0 if disjoint or touching only at edge).
pub fn rect_intersection_area(a: RectPx, b: RectPx) -> f64 {
    let ix0 = a.x.max(b.x);
    let iy0 = a.y.max(b.y);
    let ix1 = (a.x + a.width).min(b.x + b.width);
    let iy1 = (a.y + a.height).min(b.y + b.height);
    let w = (ix1 - ix0).max(0.0);
    let h = (iy1 - iy0).max(0.0);
    w * h
}

/// Emit crisp Paint IR v2 commands for a [`SolvedDiagonalHeader`] (divider strokes + clipped labels).
pub fn emit_diagonal_header_commands(
    solved: &SolvedDiagonalHeader,
    spec: &DiagonalHeaderSpec,
) -> Vec<PaintCommand> {
    if !solved.cell_rect.width.is_finite()
        || !solved.cell_rect.height.is_finite()
        || solved.cell_rect.width <= GEO_EPS
        || solved.cell_rect.height <= GEO_EPS
    {
        return Vec::new();
    }

    let mut cmds = Vec::new();
    let sw = if spec.divider_width_px.is_finite() && spec.divider_width_px > 0.0 {
        spec.divider_width_px
    } else {
        0.9
    };
    let stroke = StrokeStyle {
        width: sw,
        dash_array: Vec::new(),
        dash_offset: 0.0,
        cap: LineCap::Butt,
        join: LineJoin::Miter,
        miter_limit: 4.0,
    };

    // 1. Emit diagonal divider strokes.
    for div in &solved.dividers {
        cmds.push(PaintCommand::StrokeLine {
            x1: div.x1,
            y1: div.y1,
            x2: div.x2,
            y2: div.y2,
            stroke: stroke.clone(),
            color: spec.divider_color,
            border_style: spec.divider_style,
        });
    }

    // 2. Emit labels cleanly inside their triangular/convex partitions.
    for reg in &solved.regions {
        let Some(ref lbl) = reg.label else { continue };
        if lbl.text.is_empty() || reg.safe_box.width <= GEO_EPS || reg.safe_box.height <= GEO_EPS {
            continue;
        }
        let clipped = spec.clip_labels_to_region && reg.polygon.len() >= 3;
        if clipped {
            cmds.push(PaintCommand::PushClip {
                shape: ClipShape::VectorPath {
                    path: VectorPath::from_polygon(&reg.polygon, true),
                    fill_rule: FillRule::NonZero,
                },
            });
        }
        cmds.push(PaintCommand::DrawText {
            x: reg.text_x,
            y: reg.text_baseline_y,
            text: lbl.text.clone(),
            font_family: lbl.font_family.clone(),
            font_resource_id: None,
            font_size_px: reg.fitted_font_size_px.max(0.0),
            bold: lbl.bold,
            italic: lbl.italic,
            color: lbl.color,
            width_px: reg.estimated_text_width_px.max(0.0),
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
        if clipped {
            cmds.push(PaintCommand::PopClip);
        }
    }

    cmds
}

// ===========================================================================
// 2. Office / Hancom 12-Zone Banded Table Style Resolver
// ===========================================================================

/// Whole-table base plus the 12 canonical Office/Hancom conditional table style zones
/// ordered strictly from lowest to highest cascade precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TableBandZone {
    /// Base table formatting applied to every cell before conditional zones.
    WholeTable = 0,
    /// Conditional Zone 1: Odd vertical column stripe (`band1Vert`).
    OddColBand = 1,
    /// Conditional Zone 2: Even vertical column stripe (`band2Vert`).
    EvenColBand = 2,
    /// Conditional Zone 3: Odd horizontal row stripe (`band1Horz`).
    OddRowBand = 3,
    /// Conditional Zone 4: Even horizontal row stripe (`band2Horz`).
    EvenRowBand = 4,
    /// Conditional Zone 5: Leading column (`firstCol`).
    FirstCol = 5,
    /// Conditional Zone 6: Trailing column (`lastCol`).
    LastCol = 6,
    /// Conditional Zone 7: Header row(s) (`firstRow`).
    HeaderRow = 7,
    /// Conditional Zone 8: Total / summary row(s) (`lastRow`).
    TotalRow = 8,
    /// Conditional Zone 9: Top-left intersection of HeaderRow & FirstCol (`nwCell`).
    TopLeftCorner = 9,
    /// Conditional Zone 10: Top-right intersection of HeaderRow & LastCol (`neCell`).
    TopRightCorner = 10,
    /// Conditional Zone 11: Bottom-left intersection of TotalRow & FirstCol (`swCell`).
    BottomLeftCorner = 11,
    /// Conditional Zone 12: Bottom-right intersection of TotalRow & LastCol (`seCell`).
    BottomRightCorner = 12,
}

impl TableBandZone {
    /// All 12 conditional zones in canonical ascending priority order.
    pub const CONDITIONAL_TWELVE: [Self; 12] = [
        Self::OddColBand,
        Self::EvenColBand,
        Self::OddRowBand,
        Self::EvenRowBand,
        Self::FirstCol,
        Self::LastCol,
        Self::HeaderRow,
        Self::TotalRow,
        Self::TopLeftCorner,
        Self::TopRightCorner,
        Self::BottomLeftCorner,
        Self::BottomRightCorner,
    ];

    /// Base `WholeTable` followed by all 12 conditional zones in strict cascade order.
    pub const ALL: [Self; 13] = [
        Self::WholeTable,
        Self::OddColBand,
        Self::EvenColBand,
        Self::OddRowBand,
        Self::EvenRowBand,
        Self::FirstCol,
        Self::LastCol,
        Self::HeaderRow,
        Self::TotalRow,
        Self::TopLeftCorner,
        Self::TopRightCorner,
        Self::BottomLeftCorner,
        Self::BottomRightCorner,
    ];

    /// Numeric precedence rank (`0` = lowest, `12` = highest).
    pub const fn priority(self) -> u8 {
        self as u8
    }
}

/// Border stroke specification for one cell edge within a banded zone patch.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneBorderSpec {
    pub width_px: f64,
    pub color: PaintColor,
    #[serde(default)]
    pub style: BorderLineStyle,
}

impl ZoneBorderSpec {
    pub const fn solid(width_px: f64, color: PaintColor) -> Self {
        Self {
            width_px,
            color,
            style: BorderLineStyle::Solid,
        }
    }

    pub const fn double_slim(width_px: f64, color: PaintColor) -> Self {
        Self {
            width_px,
            color,
            style: BorderLineStyle::DoubleSlim,
        }
    }
}

/// Border overrides carried by a [`ZoneStylePatch`].
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneBorderSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top: Option<ZoneBorderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bottom: Option<ZoneBorderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<ZoneBorderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<ZoneBorderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside_h: Option<ZoneBorderSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside_v: Option<ZoneBorderSpec>,
}

/// Style properties contributed by a single zone (or direct cell override) in the cascade.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneStylePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub italic: Option<bool>,
    #[serde(default)]
    pub borders: ZoneBorderSet,
}

impl ZoneStylePatch {
    pub fn with_fill(mut self, color: PaintColor) -> Self {
        self.fill_color = Some(color);
        self
    }

    pub fn with_text(mut self, color: PaintColor, bold: bool) -> Self {
        self.text_color = Some(color);
        self.bold = Some(bold);
        self
    }

    pub fn with_italic(mut self, italic: bool) -> Self {
        self.italic = Some(italic);
        self
    }

    pub fn with_borders(mut self, borders: ZoneBorderSet) -> Self {
        self.borders = borders;
        self
    }
}

/// Feature flags and band sizes activating specific zones of a [`BandedTableStyle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableBandOptions {
    pub header_row: bool,
    pub total_row: bool,
    pub first_col: bool,
    pub last_col: bool,
    pub row_stripes: bool,
    pub col_stripes: bool,
    /// Number of leading rows classified as `HeaderRow` when `header_row == true` (>= 1).
    pub header_row_count: usize,
    /// Number of trailing rows classified as `TotalRow` when `total_row == true` (>= 1).
    pub total_row_count: usize,
    /// Number of consecutive body rows per alternating row band (>= 1).
    pub row_band_size: usize,
    /// Number of consecutive body columns per alternating column band (>= 1).
    pub col_band_size: usize,
}

impl Default for TableBandOptions {
    fn default() -> Self {
        Self {
            header_row: true,
            total_row: false,
            first_col: true,
            last_col: false,
            row_stripes: true,
            col_stripes: false,
            header_row_count: 1,
            total_row_count: 1,
            row_band_size: 1,
            col_band_size: 1,
        }
    }
}

/// Complete 12-zone banded table style definition with institutional presets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BandedTableStyle {
    pub name: String,
    #[serde(default)]
    pub options: TableBandOptions,
    #[serde(default)]
    pub whole_table: ZoneStylePatch,
    #[serde(default)]
    pub conditional_zones: BTreeMap<TableBandZone, ZoneStylePatch>,
}

impl Default for BandedTableStyle {
    fn default() -> Self {
        Self::office_blue_medium()
    }
}

impl BandedTableStyle {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            options: TableBandOptions::default(),
            whole_table: ZoneStylePatch::default(),
            conditional_zones: BTreeMap::new(),
        }
    }

    pub fn with_options(mut self, options: TableBandOptions) -> Self {
        self.options = options;
        self
    }

    pub fn with_whole_table(mut self, patch: ZoneStylePatch) -> Self {
        self.whole_table = patch;
        self
    }

    pub fn with_zone(mut self, zone: TableBandZone, patch: ZoneStylePatch) -> Self {
        if zone == TableBandZone::WholeTable {
            self.whole_table = patch;
        } else {
            self.conditional_zones.insert(zone, patch);
        }
        self
    }

    /// Preset 1: Classic Office Medium Blue banded table with crisp corner highlights.
    pub fn office_blue_medium() -> Self {
        let grid_line = ZoneBorderSpec::solid(0.6, PaintColor::rgb(180, 198, 231));
        let strong_blue = ZoneBorderSpec::solid(1.25, PaintColor::rgb(47, 85, 151));
        let total_top = ZoneBorderSpec::double_slim(1.6, PaintColor::rgb(47, 85, 151));

        Self::new("OfficeBlueMedium")
            .with_whole_table(
                ZoneStylePatch::default()
                    .with_fill(PaintColor::WHITE)
                    .with_text(PaintColor::rgb(31, 41, 55), false)
                    .with_borders(ZoneBorderSet {
                        top: Some(strong_blue),
                        bottom: Some(strong_blue),
                        left: Some(grid_line),
                        right: Some(grid_line),
                        inside_h: Some(grid_line),
                        inside_v: Some(grid_line),
                    }),
            )
            .with_zone(
                TableBandZone::OddRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(237, 243, 252)),
            )
            .with_zone(
                TableBandZone::EvenRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::WHITE),
            )
            .with_zone(
                TableBandZone::OddColBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(242, 246, 253)),
            )
            .with_zone(
                TableBandZone::EvenColBand,
                ZoneStylePatch::default().with_fill(PaintColor::WHITE),
            )
            .with_zone(
                TableBandZone::FirstCol,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(217, 229, 247))
                    .with_text(PaintColor::rgb(30, 58, 138), true),
            )
            .with_zone(
                TableBandZone::LastCol,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(226, 236, 250))
                    .with_text(PaintColor::rgb(30, 58, 138), true),
            )
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(47, 85, 151))
                    .with_text(PaintColor::WHITE, true)
                    .with_borders(ZoneBorderSet {
                        bottom: Some(ZoneBorderSpec::solid(1.5, PaintColor::rgb(31, 56, 100))),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::TotalRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(217, 226, 243))
                    .with_text(PaintColor::rgb(17, 24, 39), true)
                    .with_borders(ZoneBorderSet {
                        top: Some(total_top),
                        bottom: Some(strong_blue),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::TopLeftCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(31, 56, 100))
                    .with_text(PaintColor::WHITE, true),
            )
            .with_zone(
                TableBandZone::TopRightCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(31, 56, 100))
                    .with_text(PaintColor::WHITE, true),
            )
            .with_zone(
                TableBandZone::BottomLeftCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(180, 198, 231))
                    .with_text(PaintColor::rgb(17, 24, 39), true),
            )
            .with_zone(
                TableBandZone::BottomRightCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(180, 198, 231))
                    .with_text(PaintColor::rgb(17, 24, 39), true),
            )
    }

    /// Preset 2: Korean Government / Hancom Official Slate table style.
    pub fn hancom_slate_official() -> Self {
        let hairline = ZoneBorderSpec::solid(0.6, PaintColor::rgb(156, 163, 175));
        let outer = ZoneBorderSpec::solid(1.4, PaintColor::rgb(31, 41, 55));
        Self::new("HancomSlateOfficial")
            .with_whole_table(
                ZoneStylePatch::default()
                    .with_fill(PaintColor::WHITE)
                    .with_text(PaintColor::rgb(17, 24, 39), false)
                    .with_borders(ZoneBorderSet {
                        top: Some(outer),
                        bottom: Some(outer),
                        left: Some(hairline),
                        right: Some(hairline),
                        inside_h: Some(hairline),
                        inside_v: Some(hairline),
                    }),
            )
            .with_zone(
                TableBandZone::OddRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(248, 250, 252)),
            )
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(226, 232, 240))
                    .with_text(PaintColor::rgb(15, 23, 42), true)
                    .with_borders(ZoneBorderSet {
                        bottom: Some(ZoneBorderSpec::double_slim(
                            1.5,
                            PaintColor::rgb(51, 65, 85),
                        )),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::FirstCol,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(241, 245, 249))
                    .with_text(PaintColor::rgb(15, 23, 42), true),
            )
            .with_zone(
                TableBandZone::TotalRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(226, 232, 240))
                    .with_text(PaintColor::rgb(15, 23, 42), true),
            )
            .with_zone(
                TableBandZone::TopLeftCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(203, 213, 225))
                    .with_text(PaintColor::rgb(15, 23, 42), true),
            )
    }

    /// Preset 3: Emerald Financial ledger style.
    pub fn emerald_financial() -> Self {
        let grid = ZoneBorderSpec::solid(0.6, PaintColor::rgb(167, 243, 208));
        let accent = ZoneBorderSpec::solid(1.25, PaintColor::rgb(6, 95, 70));
        Self::new("EmeraldFinancial")
            .with_whole_table(
                ZoneStylePatch::default()
                    .with_fill(PaintColor::WHITE)
                    .with_text(PaintColor::rgb(20, 40, 32), false)
                    .with_borders(ZoneBorderSet {
                        top: Some(accent),
                        bottom: Some(accent),
                        left: Some(grid),
                        right: Some(grid),
                        inside_h: Some(grid),
                        inside_v: Some(grid),
                    }),
            )
            .with_zone(
                TableBandZone::OddRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(236, 253, 245)),
            )
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(6, 95, 70))
                    .with_text(PaintColor::WHITE, true),
            )
            .with_zone(
                TableBandZone::TotalRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(209, 250, 229))
                    .with_text(PaintColor::rgb(6, 78, 59), true)
                    .with_borders(ZoneBorderSet {
                        top: Some(ZoneBorderSpec::double_slim(1.6, PaintColor::rgb(6, 95, 70))),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::BottomRightCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(167, 243, 208))
                    .with_text(PaintColor::rgb(6, 78, 59), true),
            )
    }

    /// Preset 4: Executive Navy high-contrast corporate report style.
    pub fn executive_navy() -> Self {
        Self::office_blue_medium()
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(15, 23, 42))
                    .with_text(PaintColor::WHITE, true),
            )
            .with_zone(
                TableBandZone::TopLeftCorner,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(30, 41, 59))
                    .with_text(PaintColor::WHITE, true),
            )
    }

    /// Preset 5: Warm Amber executive grid style.
    pub fn amber_report() -> Self {
        let grid = ZoneBorderSpec::solid(0.6, PaintColor::rgb(253, 230, 138));
        Self::new("AmberReport")
            .with_whole_table(
                ZoneStylePatch::default()
                    .with_fill(PaintColor::WHITE)
                    .with_text(PaintColor::rgb(69, 26, 3), false)
                    .with_borders(ZoneBorderSet {
                        inside_h: Some(grid),
                        inside_v: Some(grid),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::OddRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(255, 251, 235)),
            )
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(180, 83, 9))
                    .with_text(PaintColor::WHITE, true),
            )
            .with_zone(
                TableBandZone::TotalRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(254, 243, 199))
                    .with_text(PaintColor::rgb(120, 53, 15), true),
            )
    }

    /// Preset 6: Minimal print-ready monochrome banded table.
    pub fn minimal_monochrome() -> Self {
        let rule = ZoneBorderSpec::solid(0.5, PaintColor::rgb(209, 213, 219));
        let thick = ZoneBorderSpec::solid(1.25, PaintColor::rgb(17, 24, 39));
        Self::new("MinimalMonochrome")
            .with_whole_table(
                ZoneStylePatch::default()
                    .with_fill(PaintColor::WHITE)
                    .with_text(PaintColor::rgb(17, 24, 39), false)
                    .with_borders(ZoneBorderSet {
                        top: Some(thick),
                        bottom: Some(thick),
                        inside_h: Some(rule),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::OddRowBand,
                ZoneStylePatch::default().with_fill(PaintColor::rgb(249, 250, 251)),
            )
            .with_zone(
                TableBandZone::HeaderRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(243, 244, 246))
                    .with_text(PaintColor::rgb(17, 24, 39), true)
                    .with_borders(ZoneBorderSet {
                        bottom: Some(thick),
                        ..ZoneBorderSet::default()
                    }),
            )
            .with_zone(
                TableBandZone::TotalRow,
                ZoneStylePatch::default()
                    .with_fill(PaintColor::rgb(243, 244, 246))
                    .with_text(PaintColor::rgb(17, 24, 39), true)
                    .with_borders(ZoneBorderSet {
                        top: Some(thick),
                        ..ZoneBorderSet::default()
                    }),
            )
    }
}

/// Fully cascaded visual style resolved for a single table cell `(row, col)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBandedCellStyle {
    pub row: usize,
    pub col: usize,
    pub row_span: usize,
    pub col_span: usize,
    /// All active zones matched by this cell in strict ascending priority order.
    pub matched_zones: Vec<TableBandZone>,
    /// Highest-priority matched zone (excluding direct cell overrides).
    pub winning_zone: TableBandZone,
    pub fill_color: Option<PaintColor>,
    pub text_color: PaintColor,
    pub bold: bool,
    pub italic: bool,
    pub top_border: Option<ZoneBorderSpec>,
    pub bottom_border: Option<ZoneBorderSpec>,
    pub left_border: Option<ZoneBorderSpec>,
    pub right_border: Option<ZoneBorderSpec>,
}

/// Determine whether a cell at `(row, col)` (spanning `row_span x col_span`) inside a
/// `total_rows x total_cols` table belongs to `zone` under `options`.
#[allow(clippy::too_many_arguments)]
pub fn cell_matches_band_zone(
    zone: TableBandZone,
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
    total_rows: usize,
    total_cols: usize,
    options: TableBandOptions,
) -> bool {
    if total_rows == 0 || total_cols == 0 || row >= total_rows || col >= total_cols {
        return false;
    }
    let r_end = (row + row_span.max(1)).min(total_rows);
    let c_end = (col + col_span.max(1)).min(total_cols);

    let header_n = if options.header_row {
        options.header_row_count.max(1).min(total_rows)
    } else {
        0
    };
    let total_n = if options.total_row && total_rows > header_n {
        options.total_row_count.max(1).min(total_rows - header_n)
    } else {
        0
    };
    let body_row_start = header_n;
    let body_row_end = total_rows.saturating_sub(total_n);

    let is_header = options.header_row && row < header_n;
    let is_total = options.total_row && total_n > 0 && r_end > body_row_end && !is_header;
    let is_first_col = options.first_col && col == 0;
    let is_last_col = options.last_col && c_end == total_cols && !(total_cols == 1 && is_first_col);

    let body_col_start = usize::from(options.first_col);
    let body_col_end = total_cols.saturating_sub(usize::from(options.last_col));

    match zone {
        TableBandZone::WholeTable => true,
        TableBandZone::HeaderRow => is_header,
        TableBandZone::TotalRow => is_total,
        TableBandZone::FirstCol => is_first_col,
        TableBandZone::LastCol => is_last_col,
        TableBandZone::TopLeftCorner => is_header && is_first_col,
        TableBandZone::TopRightCorner => is_header && is_last_col,
        TableBandZone::BottomLeftCorner => is_total && is_first_col,
        TableBandZone::BottomRightCorner => is_total && is_last_col,
        TableBandZone::OddRowBand | TableBandZone::EvenRowBand => {
            if !options.row_stripes || row < body_row_start || row >= body_row_end {
                return false;
            }
            let band_sz = options.row_band_size.max(1);
            let band_idx = (row - body_row_start) / band_sz;
            if zone == TableBandZone::OddRowBand {
                band_idx.is_multiple_of(2)
            } else {
                !band_idx.is_multiple_of(2)
            }
        }
        TableBandZone::OddColBand | TableBandZone::EvenColBand => {
            if !options.col_stripes || col < body_col_start || col >= body_col_end {
                return false;
            }
            let band_sz = options.col_band_size.max(1);
            let band_idx = (col - body_col_start) / band_sz;
            if zone == TableBandZone::OddColBand {
                band_idx.is_multiple_of(2)
            } else {
                !band_idx.is_multiple_of(2)
            }
        }
    }
}

/// Resolve the complete 12-zone style cascade for a single table cell `(row, col)`.
#[allow(clippy::too_many_arguments)]
pub fn resolve_banded_cell_style(
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
    total_rows: usize,
    total_cols: usize,
    style: &BandedTableStyle,
    direct_override: Option<&ZoneStylePatch>,
) -> ResolvedBandedCellStyle {
    let mut matched_zones = Vec::with_capacity(6);
    let mut fill_color: Option<PaintColor> = None;
    let mut text_color = PaintColor::rgb(17, 24, 39);
    let mut bold = false;
    let mut italic = false;
    let mut top_border: Option<ZoneBorderSpec> = None;
    let mut bottom_border: Option<ZoneBorderSpec> = None;
    let mut left_border: Option<ZoneBorderSpec> = None;
    let mut right_border: Option<ZoneBorderSpec> = None;

    let r_end = (row + row_span.max(1)).min(total_rows);
    let c_end = (col + col_span.max(1)).min(total_cols);
    let is_top_edge = row == 0;
    let is_bottom_edge = r_end >= total_rows;
    let is_left_edge = col == 0;
    let is_right_edge = c_end >= total_cols;

    let mut apply_patch = |patch: &ZoneStylePatch, is_whole_table: bool| {
        if let Some(c) = patch.fill_color {
            fill_color = Some(c);
        }
        if let Some(c) = patch.text_color {
            text_color = c;
        }
        if let Some(b) = patch.bold {
            bold = b;
        }
        if let Some(it) = patch.italic {
            italic = it;
        }

        // Edge-aware border resolution: inside_h / inside_v apply to interior borders,
        // while explicit top/bottom/left/right apply to outer table edges (for WholeTable)
        // or directly to the zone cell's boundary edges (for conditional zones & direct overrides).
        if is_whole_table {
            if is_top_edge {
                if let Some(b) = patch.borders.top {
                    top_border = Some(b);
                }
            } else if let Some(b) = patch.borders.inside_h {
                top_border = Some(b);
            }

            if is_bottom_edge {
                if let Some(b) = patch.borders.bottom {
                    bottom_border = Some(b);
                }
            } else if let Some(b) = patch.borders.inside_h {
                bottom_border = Some(b);
            }

            if is_left_edge {
                if let Some(b) = patch.borders.left {
                    left_border = Some(b);
                }
            } else if let Some(b) = patch.borders.inside_v {
                left_border = Some(b);
            }

            if is_right_edge {
                if let Some(b) = patch.borders.right {
                    right_border = Some(b);
                }
            } else if let Some(b) = patch.borders.inside_v {
                right_border = Some(b);
            }
        } else {
            if let Some(b) = patch.borders.top {
                top_border = Some(b);
            }
            if let Some(b) = patch.borders.bottom {
                bottom_border = Some(b);
            }
            if let Some(b) = patch.borders.left {
                left_border = Some(b);
            }
            if let Some(b) = patch.borders.right {
                right_border = Some(b);
            }
            if !is_top_edge && let Some(b) = patch.borders.inside_h {
                top_border = Some(b);
            }
            if !is_left_edge && let Some(b) = patch.borders.inside_v {
                left_border = Some(b);
            }
        }
    };

    for zone in TableBandZone::ALL {
        if cell_matches_band_zone(
            zone,
            row,
            col,
            row_span,
            col_span,
            total_rows,
            total_cols,
            style.options,
        ) {
            matched_zones.push(zone);
            if zone == TableBandZone::WholeTable {
                apply_patch(&style.whole_table, true);
            } else if let Some(patch) = style.conditional_zones.get(&zone) {
                apply_patch(patch, false);
            }
        }
    }

    if let Some(direct) = direct_override {
        apply_patch(direct, false);
    }

    let winning_zone = matched_zones
        .last()
        .copied()
        .unwrap_or(TableBandZone::WholeTable);

    ResolvedBandedCellStyle {
        row,
        col,
        row_span: row_span.max(1),
        col_span: col_span.max(1),
        matched_zones,
        winning_zone,
        fill_color,
        text_color,
        bold,
        italic,
        top_border,
        bottom_border,
        left_border,
        right_border,
    }
}

/// Resolve the full 12-zone style matrix for a regular `total_rows x total_cols` table.
pub fn resolve_banded_table(
    total_rows: usize,
    total_cols: usize,
    style: &BandedTableStyle,
    direct_overrides: &BTreeMap<(usize, usize), ZoneStylePatch>,
) -> Vec<Vec<ResolvedBandedCellStyle>> {
    let mut rows = Vec::with_capacity(total_rows);
    for r in 0..total_rows {
        let mut row_cells = Vec::with_capacity(total_cols);
        for c in 0..total_cols {
            let direct = direct_overrides.get(&(r, c));
            row_cells.push(resolve_banded_cell_style(
                r, c, 1, 1, total_rows, total_cols, style, direct,
            ));
        }
        rows.push(row_cells);
    }
    rows
}

/// Emit background fill and zone border stroke Paint IR v2 commands for a resolved banded cell.
pub fn emit_banded_cell_commands(
    cell_rect: RectPx,
    resolved: &ResolvedBandedCellStyle,
    emit_borders: bool,
) -> Vec<PaintCommand> {
    if !cell_rect.x.is_finite()
        || !cell_rect.y.is_finite()
        || !cell_rect.width.is_finite()
        || !cell_rect.height.is_finite()
        || cell_rect.width <= GEO_EPS
        || cell_rect.height <= GEO_EPS
    {
        return Vec::new();
    }

    let mut cmds = Vec::with_capacity(5);
    if let Some(fill) = resolved.fill_color
        && fill.a > 0
    {
        cmds.push(PaintCommand::FillRect {
            rect: cell_rect,
            brush: PaintBrush::solid(fill),
        });
    }

    if emit_borders {
        let x0 = cell_rect.x;
        let y0 = cell_rect.y;
        let x1 = x0 + cell_rect.width;
        let y1 = y0 + cell_rect.height;

        let mut emit_edge = |edge: Option<ZoneBorderSpec>, ax: f64, ay: f64, bx: f64, by: f64| {
            let Some(spec) = edge else { return };
            if spec.style == BorderLineStyle::None
                || !spec.width_px.is_finite()
                || spec.width_px <= 0.0
            {
                return;
            }
            cmds.push(PaintCommand::StrokeLine {
                x1: ax,
                y1: ay,
                x2: bx,
                y2: by,
                stroke: StrokeStyle::solid(spec.width_px),
                color: spec.color,
                border_style: spec.style,
            });
        };

        emit_edge(resolved.top_border, x0, y0, x1, y0);
        emit_edge(resolved.bottom_border, x0, y1, x1, y1);
        emit_edge(resolved.left_border, x0, y0, x0, y1);
        emit_edge(resolved.right_border, x1, y0, x1, y1);
    }

    cmds
}

// ===========================================================================
// 3. Cell Overflow Red-Triangle Markers
// ===========================================================================

/// Corner or edge anchor for an overflow / truncation / note indicator marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverflowMarkerCorner {
    #[default]
    TopRight,
    BottomRight,
    TopLeft,
    BottomLeft,
    /// Right-edge vertical midpoint chevron/triangle (classic text-clipping indicator).
    RightEdgeCenter,
}

/// Visual rendering style for a cell overflow marker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverflowMarkerStyle {
    /// Crisp filled crimson corner triangle (Excel/Sheets note/overflow marker).
    #[default]
    CornerTriangle,
    /// Hancom Hangul fixed-row-height overflow badge: red square containing a crisp white `+`.
    HancomPlusBadge,
}

/// Specification for rendering a cell overflow red-triangle marker.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverflowMarkerSpec {
    #[serde(default)]
    pub corner: OverflowMarkerCorner,
    #[serde(default)]
    pub style: OverflowMarkerStyle,
    /// Leg length (px) of the triangle or side length of the Hancom `+` badge.
    pub size_px: f64,
    pub fill_color: PaintColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<PaintColor>,
    pub stroke_width_px: f64,
    /// Small inset from outer cell edges so the marker does not collide with thick borders.
    pub inset_px: f64,
    /// Mark emitted layer metadata as editor-only (screen preview) when `true`.
    #[serde(default)]
    pub editor_only: bool,
}

impl Default for OverflowMarkerSpec {
    fn default() -> Self {
        Self::red_triangle(OverflowMarkerCorner::TopRight)
    }
}

impl OverflowMarkerSpec {
    /// Classic crisp red corner triangle indicator.
    pub const fn red_triangle(corner: OverflowMarkerCorner) -> Self {
        Self {
            corner,
            style: OverflowMarkerStyle::CornerTriangle,
            size_px: 6.5,
            fill_color: PaintColor::rgb(220, 38, 38),
            border_color: Some(PaintColor::WHITE),
            stroke_width_px: 0.6,
            inset_px: 0.5,
            editor_only: false,
        }
    }

    /// Hancom Hangul fixed-height overflow indicator badge (crimson box + white `+`).
    pub const fn hancom_overflow_badge() -> Self {
        Self {
            corner: OverflowMarkerCorner::BottomRight,
            style: OverflowMarkerStyle::HancomPlusBadge,
            size_px: 8.0,
            fill_color: PaintColor::rgb(220, 38, 38),
            border_color: Some(PaintColor::WHITE),
            stroke_width_px: 0.9,
            inset_px: 1.0,
            editor_only: false,
        }
    }
}

/// Compute the 3 triangle vertices for [`OverflowMarkerStyle::CornerTriangle`] clamped strictly
/// inside `cell_rect`.
pub fn compute_overflow_triangle_vertices(
    cell_rect: RectPx,
    spec: &OverflowMarkerSpec,
) -> Option<[(f64, f64); 3]> {
    if !cell_rect.x.is_finite()
        || !cell_rect.y.is_finite()
        || !cell_rect.width.is_finite()
        || !cell_rect.height.is_finite()
        || cell_rect.width <= GEO_EPS
        || cell_rect.height <= GEO_EPS
    {
        return None;
    }

    let inset = if spec.inset_px.is_finite() {
        spec.inset_px
            .max(0.0)
            .min(cell_rect.width * 0.25)
            .min(cell_rect.height * 0.25)
    } else {
        0.0
    };
    let avail_w = (cell_rect.width - 2.0 * inset).max(0.0);
    let avail_h = (cell_rect.height - 2.0 * inset).max(0.0);
    let raw_sz = if spec.size_px.is_finite() && spec.size_px > 0.0 {
        spec.size_px
    } else {
        6.0
    };
    let s = raw_sz.min(avail_w * 0.65).min(avail_h * 0.65);
    if s <= 0.4 {
        return None;
    }

    let x0 = cell_rect.x + inset;
    let y0 = cell_rect.y + inset;
    let x1 = cell_rect.x + cell_rect.width - inset;
    let y1 = cell_rect.y + cell_rect.height - inset;

    let verts = match spec.corner {
        OverflowMarkerCorner::TopRight => [(x1 - s, y0), (x1, y0), (x1, y0 + s)],
        OverflowMarkerCorner::BottomRight => [(x1, y1 - s), (x1, y1), (x1 - s, y1)],
        OverflowMarkerCorner::TopLeft => [(x0, y0), (x0 + s, y0), (x0, y0 + s)],
        OverflowMarkerCorner::BottomLeft => [(x0, y1 - s), (x0 + s, y1), (x0, y1)],
        OverflowMarkerCorner::RightEdgeCenter => {
            let cy = (y0 + y1) * 0.5;
            let half = s * 0.5;
            [
                (x1 - s * 0.78, cy - half),
                (x1, cy),
                (x1 - s * 0.78, cy + half),
            ]
        }
    };
    Some(verts)
}

/// Emit crisp Paint IR v2 commands for a cell overflow red-triangle or Hancom `+` marker.
pub fn emit_overflow_marker_commands(
    cell_rect: RectPx,
    spec: &OverflowMarkerSpec,
) -> Vec<PaintCommand> {
    if !cell_rect.x.is_finite()
        || !cell_rect.y.is_finite()
        || !cell_rect.width.is_finite()
        || !cell_rect.height.is_finite()
        || cell_rect.width <= GEO_EPS
        || cell_rect.height <= GEO_EPS
    {
        return Vec::new();
    }

    let sw = if spec.stroke_width_px.is_finite() && spec.stroke_width_px > 0.0 {
        spec.stroke_width_px
    } else {
        0.6
    };

    match spec.style {
        OverflowMarkerStyle::CornerTriangle => {
            let Some(verts) = compute_overflow_triangle_vertices(cell_rect, spec) else {
                return Vec::new();
            };
            let path = VectorPath::from_polygon(&verts, true);
            let mut cmds = Vec::with_capacity(2);
            cmds.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule: FillRule::NonZero,
                brush: PaintBrush::solid(spec.fill_color),
            });
            if let Some(border) = spec.border_color {
                cmds.push(PaintCommand::StrokePath {
                    path,
                    stroke: StrokeStyle {
                        width: sw,
                        dash_array: Vec::new(),
                        dash_offset: 0.0,
                        cap: LineCap::Butt,
                        join: LineJoin::Miter,
                        miter_limit: 4.0,
                    },
                    color: border,
                });
            }
            cmds
        }
        OverflowMarkerStyle::HancomPlusBadge => {
            let inset = if spec.inset_px.is_finite() {
                spec.inset_px
                    .max(0.0)
                    .min(cell_rect.width * 0.25)
                    .min(cell_rect.height * 0.25)
            } else {
                0.5
            };
            let avail_w = (cell_rect.width - 2.0 * inset).max(0.0);
            let avail_h = (cell_rect.height - 2.0 * inset).max(0.0);
            let raw_sz = if spec.size_px.is_finite() && spec.size_px > 0.0 {
                spec.size_px
            } else {
                8.0
            };
            let s = raw_sz.min(avail_w * 0.7).min(avail_h * 0.7);
            if s <= 1.5 {
                return Vec::new();
            }

            let bx = match spec.corner {
                OverflowMarkerCorner::TopLeft | OverflowMarkerCorner::BottomLeft => {
                    cell_rect.x + inset
                }
                OverflowMarkerCorner::TopRight
                | OverflowMarkerCorner::BottomRight
                | OverflowMarkerCorner::RightEdgeCenter => {
                    cell_rect.x + cell_rect.width - inset - s
                }
            };
            let by = match spec.corner {
                OverflowMarkerCorner::TopLeft | OverflowMarkerCorner::TopRight => {
                    cell_rect.y + inset
                }
                OverflowMarkerCorner::BottomLeft | OverflowMarkerCorner::BottomRight => {
                    cell_rect.y + cell_rect.height - inset - s
                }
                OverflowMarkerCorner::RightEdgeCenter => cell_rect.y + (cell_rect.height - s) * 0.5,
            };

            let badge = RectPx {
                x: bx,
                y: by,
                width: s,
                height: s,
            };
            let cx = bx + s * 0.5;
            let cy = by + s * 0.5;
            let arm = s * 0.28;
            let plus_stroke = StrokeStyle {
                width: sw.min(s * 0.25).max(0.5),
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            };
            let plus_color = spec.border_color.unwrap_or(PaintColor::WHITE);

            vec![
                PaintCommand::FillRect {
                    rect: badge,
                    brush: PaintBrush::solid(spec.fill_color),
                },
                PaintCommand::StrokeLine {
                    x1: cx - arm,
                    y1: cy,
                    x2: cx + arm,
                    y2: cy,
                    stroke: plus_stroke.clone(),
                    color: plus_color,
                    border_style: BorderLineStyle::Solid,
                },
                PaintCommand::StrokeLine {
                    x1: cx,
                    y1: cy - arm,
                    x2: cx,
                    y2: cy + arm,
                    stroke: plus_stroke,
                    color: plus_color,
                    border_style: BorderLineStyle::Solid,
                },
            ]
        }
    }
}

//! Korean government & business diagonal split-header cell renderer.
//!
//! Supports:
//! - 2-part backslash (`항목 \ 연도`, top-left -> bottom-right diagonal)
//! - 2-part slash (`항목 / 연도`, bottom-left -> top-right diagonal)
//! - 3-part fan-diagonal layouts (`구분 \ 부서 \ 연도`):
//!   - `ThreePartFanBottom` (`DiagonalShape::LeftTopToBottomEdge` — 3 exact triangles)
//!   - `ThreePartFanRight` (`DiagonalShape::LeftTopToRightEdge` — 3 exact triangles)
//!   - `ThreePartFanSymmetric` (symmetric top-left fan to right-midpoint & bottom-midpoint)
//!
//! Computes exact triangle/polygon centroids, horizontal scanline chord fitting so
//! text stays strictly inside each sub-polygon without crossing diagonal rules,
//! and emits clipped Paint IR v2 (`PushClip` + `DrawText` + `StrokeLine`) commands.

use crate::model::fills::{DiagonalShape, DiagonalSpec, RichBorderEdge};
use crate::paint::commands::{FillRule, PaintColor, PaintCommand, TextDecorations, VectorPath};
use crate::paint::tree::ClipShape;
use crate::renderer::table_layout::borders::emit_border_edge_commands;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const GEOM_EPS: f64 = 1e-9;

/// Supported 2-part and 3-part diagonal split-header geometries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SplitHeaderLayout {
    /// 2-part backslash `\` (`(x0,y0) -> (x1,y1)`): `[LowerLeft, UpperRight]`.
    #[default]
    TwoPartBackslash,
    /// 2-part slash `/` (`(x0,y1) -> (x1,y0)`): `[UpperLeft, LowerRight]`.
    TwoPartSlash,
    /// 3-part fan to bottom midpoint & bottom-right corner (`LeftTopToBottomEdge`):
    /// 3 exact triangles `[LowerLeft, MiddleBottom, UpperRight]`.
    ThreePartFanBottom,
    /// 3-part fan to right midpoint & bottom-right corner (`LeftTopToRightEdge`):
    /// 3 exact triangles `[LowerLeft, MiddleRight, UpperRight]`.
    ThreePartFanRight,
    /// 3-part symmetric fan from top-left to `(x_mid, y1)` and `(x1, y_mid)`:
    /// `[LowerLeftTriangle, CenterFanWedge, UpperRightTriangle]`.
    ThreePartFanSymmetric,
}

impl SplitHeaderLayout {
    /// Number of text regions partitioned by this layout (`2` or `3`).
    pub const fn region_count(self) -> usize {
        match self {
            Self::TwoPartBackslash | Self::TwoPartSlash => 2,
            Self::ThreePartFanBottom | Self::ThreePartFanRight | Self::ThreePartFanSymmetric => 3,
        }
    }

    /// Infer the split-header layout from Hancom cell `slash` and `backslash` [`DiagonalSpec`]s.
    pub fn from_diagonal_specs(slash: DiagonalSpec, backslash: DiagonalSpec) -> Option<Self> {
        if backslash.is_active() {
            return match backslash.shape {
                DiagonalShape::Slash => Some(Self::TwoPartBackslash),
                DiagonalShape::LeftTopToBottomEdge => Some(Self::ThreePartFanBottom),
                DiagonalShape::LeftTopToRightEdge => Some(Self::ThreePartFanRight),
                DiagonalShape::LeftTopToBothEdges => Some(Self::ThreePartFanSymmetric),
                DiagonalShape::None | DiagonalShape::CenterLine => None,
            };
        }
        if slash.is_active() {
            return match slash.shape {
                DiagonalShape::Slash => Some(Self::TwoPartSlash),
                DiagonalShape::LeftTopToBottomEdge => Some(Self::ThreePartFanBottom),
                DiagonalShape::LeftTopToRightEdge => Some(Self::ThreePartFanRight),
                DiagonalShape::LeftTopToBothEdges => Some(Self::ThreePartFanSymmetric),
                DiagonalShape::None | DiagonalShape::CenterLine => None,
            };
        }
        None
    }
}

/// Configuration for rendering a diagonal split-header cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitHeaderSpec {
    pub layout: SplitHeaderLayout,
    /// Labels in canonical region order (2 labels for 2-part, 3 labels for 3-part).
    pub labels: Vec<String>,
    pub font_family: String,
    pub font_size_px: f64,
    pub min_font_size_px: f64,
    pub bold: bool,
    pub text_color: PaintColor,
    pub divider_edge: RichBorderEdge,
    /// Inner safety margin from polygon edges in pixels.
    pub inset_px: f64,
}

impl SplitHeaderSpec {
    /// Construct a 2-part backslash split header (`row_label \ col_label`, e.g. `항목 \ 연도`).
    pub fn two_part_backslash(
        row_label: impl Into<String>,
        col_label: impl Into<String>,
        font_size_px: f64,
        divider_edge: RichBorderEdge,
    ) -> Self {
        Self {
            layout: SplitHeaderLayout::TwoPartBackslash,
            labels: vec![row_label.into(), col_label.into()],
            font_family: "Malgun Gothic".to_string(),
            font_size_px: font_size_px.max(4.0),
            min_font_size_px: 5.0,
            bold: true,
            text_color: PaintColor::BLACK,
            divider_edge,
            inset_px: 2.0,
        }
    }

    /// Construct a 2-part slash split header (`top_left_label / bottom_right_label`).
    pub fn two_part_slash(
        top_left_label: impl Into<String>,
        bottom_right_label: impl Into<String>,
        font_size_px: f64,
        divider_edge: RichBorderEdge,
    ) -> Self {
        Self {
            layout: SplitHeaderLayout::TwoPartSlash,
            labels: vec![top_left_label.into(), bottom_right_label.into()],
            font_family: "Malgun Gothic".to_string(),
            font_size_px: font_size_px.max(4.0),
            min_font_size_px: 5.0,
            bold: true,
            text_color: PaintColor::BLACK,
            divider_edge,
            inset_px: 2.0,
        }
    }

    /// Construct a 3-part fan-diagonal split header (`lower_left \ middle \ upper_right`).
    pub fn three_part_fan(
        layout: SplitHeaderLayout,
        lower_left: impl Into<String>,
        middle: impl Into<String>,
        upper_right: impl Into<String>,
        font_size_px: f64,
        divider_edge: RichBorderEdge,
    ) -> Self {
        let resolved_layout = match layout {
            SplitHeaderLayout::ThreePartFanBottom
            | SplitHeaderLayout::ThreePartFanRight
            | SplitHeaderLayout::ThreePartFanSymmetric => layout,
            _ => SplitHeaderLayout::ThreePartFanSymmetric,
        };
        Self {
            layout: resolved_layout,
            labels: vec![lower_left.into(), middle.into(), upper_right.into()],
            font_family: "Malgun Gothic".to_string(),
            font_size_px: font_size_px.max(4.0),
            min_font_size_px: 5.0,
            bold: true,
            text_color: PaintColor::BLACK,
            divider_edge,
            inset_px: 2.0,
        }
    }
}

/// Parse shorthand Korean split-header text such as `"항목 \\ 연도"`, `"구분 \\ 부서 \\ 연도"`,
/// or `"항목 / 연도"` into `(SplitHeaderLayout, Vec<String>)`.
pub fn parse_split_header_text(raw: &str) -> Option<(SplitHeaderLayout, Vec<String>)> {
    if raw.contains('\\') {
        let parts: Vec<String> = raw
            .split('\\')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        return match parts.len() {
            2 => Some((SplitHeaderLayout::TwoPartBackslash, parts)),
            3 => Some((SplitHeaderLayout::ThreePartFanSymmetric, parts)),
            _ => None,
        };
    }
    if raw.contains('/') {
        let parts: Vec<String> = raw
            .split('/')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        return match parts.len() {
            2 => Some((SplitHeaderLayout::TwoPartSlash, parts)),
            3 => Some((SplitHeaderLayout::ThreePartFanSymmetric, parts)),
            _ => None,
        };
    }
    None
}

/// A single diagonal divider segment `(x1, y1) -> (x2, y2)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DividerSegment {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

/// Solved sub-polygon region with exact centroid, clip path, and fitted text anchor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitHeaderRegionPlacement {
    pub region_index: usize,
    pub vertices: Vec<(f64, f64)>,
    pub area: f64,
    pub centroid: (f64, f64),
    pub clip_path: VectorPath,
    pub label: String,
    pub text_x: f64,
    pub text_baseline_y: f64,
    pub fitted_font_size_px: f64,
    pub measured_text_width_px: f64,
    pub available_chord_width_px: f64,
    /// `true` if the fitted text box center and horizontal extent fit within the region chord.
    pub fits_inside_chord: bool,
}

/// Complete solved geometry for a diagonal split-header cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SolvedSplitHeader {
    pub cell_rect: RectPx,
    pub layout: SplitHeaderLayout,
    pub dividers: Vec<DividerSegment>,
    pub regions: Vec<SplitHeaderRegionPlacement>,
}

/// Compute exact signed area (shoelace formula) of a simple polygon.
/// Returns positive area for clockwise vertices in Y-down screen coordinates.
pub fn polygon_signed_area(verts: &[(f64, f64)]) -> f64 {
    let n = verts.len();
    if n < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for i in 0..n {
        let (x0, y0) = verts[i];
        let (x1, y1) = verts[(i + 1) % n];
        sum += x0 * y1 - x1 * y0;
    }
    0.5 * sum
}

/// Compute exact geometric centroid `(cx, cy)` of a simple polygon (for any triangle, equals
/// `((x0+x1+x2)/3, (y0+y1+y2)/3)`). Falls back to vertex average for degenerate zero-area input.
pub fn polygon_centroid(verts: &[(f64, f64)]) -> (f64, f64) {
    let n = verts.len();
    if n == 0 {
        return (0.0, 0.0);
    }
    if n == 3 {
        return (
            (verts[0].0 + verts[1].0 + verts[2].0) / 3.0,
            (verts[0].1 + verts[1].1 + verts[2].1) / 3.0,
        );
    }
    let area = polygon_signed_area(verts);
    if area.abs() <= GEOM_EPS {
        let (sx, sy) = verts
            .iter()
            .fold((0.0, 0.0), |(ax, ay), &(x, y)| (ax + x, ay + y));
        return (sx / (n as f64), sy / (n as f64));
    }
    let mut cx = 0.0;
    let mut cy = 0.0;
    for i in 0..n {
        let (x0, y0) = verts[i];
        let (x1, y1) = verts[(i + 1) % n];
        let cross = x0 * y1 - x1 * y0;
        cx += (x0 + x1) * cross;
        cy += (y0 + y1) * cross;
    }
    let denom = 6.0 * area;
    (cx / denom, cy / denom)
}

/// Test whether point `(px, py)` lies inside or on the boundary of a polygon (ray-casting + edge check).
pub fn point_in_polygon(verts: &[(f64, f64)], px: f64, py: f64) -> bool {
    let n = verts.len();
    if n < 3 {
        return false;
    }
    // Check boundary proximity first for exact vertex/edge inclusion.
    for i in 0..n {
        let (x0, y0) = verts[i];
        let (x1, y1) = verts[(i + 1) % n];
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;
        if len_sq > GEOM_EPS {
            let t = (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0);
            let proj_x = x0 + t * dx;
            let proj_y = y0 + t * dy;
            if (px - proj_x).hypot(py - proj_y) <= 1e-6 {
                return true;
            }
        }
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let (xi, yi) = verts[i];
        let (xj, yj) = verts[j];
        let intersects = ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
        if intersects {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// Compute the horizontal chord `(min_x, max_x)` of a convex polygon at vertical coordinate `y`.
pub fn horizontal_span_at_y(verts: &[(f64, f64)], y: f64) -> Option<(f64, f64)> {
    let n = verts.len();
    if n < 3 {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut found = false;

    for i in 0..n {
        let (x0, y0) = verts[i];
        let (x1, y1) = verts[(i + 1) % n];
        let y_lo = y0.min(y1);
        let y_hi = y0.max(y1);
        if y < y_lo - 1e-9 || y > y_hi + 1e-9 {
            continue;
        }
        if (y1 - y0).abs() <= GEOM_EPS {
            min_x = min_x.min(x0).min(x1);
            max_x = max_x.max(x0).max(x1);
            found = true;
        } else {
            let t = ((y - y0) / (y1 - y0)).clamp(0.0, 1.0);
            let ix = x0 + t * (x1 - x0);
            min_x = min_x.min(ix);
            max_x = max_x.max(ix);
            found = true;
        }
    }

    if found && max_x >= min_x {
        Some((min_x, max_x))
    } else {
        None
    }
}

/// Deterministic CJK-aware text width estimator in pixels (WASM-safe, font-independent).
pub fn estimate_label_width_px(text: &str, font_size_px: f64, bold: bool) -> f64 {
    let bold_factor = if bold { 1.04 } else { 1.0 };
    let mut units = 0.0;
    for ch in text.chars() {
        units += if ch.is_whitespace() {
            0.30
        } else if is_wide_cjk_char(ch) {
            1.0
        } else {
            0.56
        };
    }
    units * font_size_px * bold_factor
}

fn is_wide_cjk_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x2FFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF60
    )
}

/// Partition `rect` into divider segments and non-overlapping region polygons for `layout`.
pub fn partition_split_header_rect(
    rect: RectPx,
    layout: SplitHeaderLayout,
) -> (Vec<DividerSegment>, Vec<Vec<(f64, f64)>>) {
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.width.max(0.0);
    let y1 = rect.y + rect.height.max(0.0);
    let xm = x0 + rect.width.max(0.0) * 0.5;
    let ym = y0 + rect.height.max(0.0) * 0.5;

    match layout {
        SplitHeaderLayout::TwoPartBackslash => (
            vec![DividerSegment {
                x1: x0,
                y1: y0,
                x2: x1,
                y2: y1,
            }],
            vec![
                // Region 0: Lower-Left triangle (row header, e.g. "항목")
                vec![(x0, y0), (x1, y1), (x0, y1)],
                // Region 1: Upper-Right triangle (col header, e.g. "연도")
                vec![(x0, y0), (x1, y0), (x1, y1)],
            ],
        ),
        SplitHeaderLayout::TwoPartSlash => (
            vec![DividerSegment {
                x1: x0,
                y1,
                x2: x1,
                y2: y0,
            }],
            vec![
                // Region 0: Upper-Left triangle
                vec![(x0, y0), (x1, y0), (x0, y1)],
                // Region 1: Lower-Right triangle
                vec![(x0, y1), (x1, y0), (x1, y1)],
            ],
        ),
        SplitHeaderLayout::ThreePartFanBottom => (
            vec![
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: xm,
                    y2: y1,
                },
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: x1,
                    y2: y1,
                },
            ],
            vec![
                // Region 0: Lower-Left triangle
                vec![(x0, y0), (xm, y1), (x0, y1)],
                // Region 1: Middle-Bottom triangle
                vec![(x0, y0), (x1, y1), (xm, y1)],
                // Region 2: Upper-Right triangle
                vec![(x0, y0), (x1, y0), (x1, y1)],
            ],
        ),
        SplitHeaderLayout::ThreePartFanRight => (
            vec![
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: x1,
                    y2: ym,
                },
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: x1,
                    y2: y1,
                },
            ],
            vec![
                // Region 0: Lower-Left triangle
                vec![(x0, y0), (x1, y1), (x0, y1)],
                // Region 1: Middle-Right triangle
                vec![(x0, y0), (x1, ym), (x1, y1)],
                // Region 2: Upper-Right triangle
                vec![(x0, y0), (x1, y0), (x1, ym)],
            ],
        ),
        SplitHeaderLayout::ThreePartFanSymmetric => (
            vec![
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: xm,
                    y2: y1,
                },
                DividerSegment {
                    x1: x0,
                    y1: y0,
                    x2: x1,
                    y2: ym,
                },
            ],
            vec![
                // Region 0: Lower-Left triangle
                vec![(x0, y0), (xm, y1), (x0, y1)],
                // Region 1: Center-BottomRight fan wedge
                vec![(x0, y0), (x1, ym), (x1, y1), (xm, y1)],
                // Region 2: Upper-Right triangle
                vec![(x0, y0), (x1, y0), (x1, ym)],
            ],
        ),
    }
}

/// Compute the intersection of horizontal chords across a vertical band `[cy - half_h, cy + half_h]`
/// so a horizontal text box centered at `cy` fits strictly inside the polygon.
fn safe_band_chord(verts: &[(f64, f64)], cy: f64, half_h: f64, inset: f64) -> Option<(f64, f64)> {
    let s_mid = horizontal_span_at_y(verts, cy)?;
    let s_top = horizontal_span_at_y(verts, cy - half_h).unwrap_or(s_mid);
    let s_bot = horizontal_span_at_y(verts, cy + half_h).unwrap_or(s_mid);
    let left = s_mid.0.max(s_top.0).max(s_bot.0) + inset;
    let right = s_mid.1.min(s_top.1).min(s_bot.1) - inset;
    if right > left {
        Some((left, right))
    } else {
        // Fallback to center chord alone when the triangle is very thin vertically.
        let l = s_mid.0 + inset;
        let r = s_mid.1 - inset;
        if r > l { Some((l, r)) } else { None }
    }
}

/// Solve exact polygon centroids, clip paths, and fitted text anchors for a split-header cell.
pub fn solve_split_header(cell_rect: RectPx, spec: &SplitHeaderSpec) -> SolvedSplitHeader {
    let (dividers, polygons) = partition_split_header_rect(cell_rect, spec.layout);
    let base_fs = spec.font_size_px.max(1.0);
    let min_fs = spec.min_font_size_px.clamp(1.0, base_fs);
    let inset = spec.inset_px.max(0.0);

    let mut regions = Vec::with_capacity(polygons.len());
    for (idx, verts) in polygons.into_iter().enumerate() {
        let area = polygon_signed_area(&verts).abs();
        let centroid = polygon_centroid(&verts);
        let clip_path = VectorPath::from_polygon(&verts, true);
        let label = spec.labels.get(idx).cloned().unwrap_or_default();

        // Compute fitted font size so the label fits inside the centroid's safe horizontal band.
        let mut fitted_fs = base_fs;
        let mut chord = safe_band_chord(&verts, centroid.1, fitted_fs * 0.45, inset);
        let mut measured_w = estimate_label_width_px(&label, fitted_fs, spec.bold);

        if !label.is_empty() {
            // Up to 4 refinement steps because shrinking font_size reduces half_h,
            // which slightly widens the safe horizontal band inside a triangle!
            for _ in 0..4 {
                chord = safe_band_chord(&verts, centroid.1, fitted_fs * 0.45, inset);
                let avail_w = chord.map_or(0.0, |(l, r)| (r - l).max(0.0));
                measured_w = estimate_label_width_px(&label, fitted_fs, spec.bold);
                if avail_w > GEOM_EPS && measured_w > avail_w {
                    let next_fs = (fitted_fs * (avail_w / measured_w)).clamp(min_fs, base_fs);
                    if (next_fs - fitted_fs).abs() <= 1e-3 {
                        fitted_fs = next_fs;
                        break;
                    }
                    fitted_fs = next_fs;
                } else {
                    break;
                }
            }
            chord = safe_band_chord(&verts, centroid.1, fitted_fs * 0.45, inset);
            measured_w = estimate_label_width_px(&label, fitted_fs, spec.bold);
        }

        let (avail_w, text_x) = match chord {
            Some((l, r)) => {
                let w = (r - l).max(0.0);
                // Center horizontally inside the safe chord, clamped within [l, r - measured_w].
                let center_x = 0.5 * (l + r) - measured_w * 0.5;
                let tx = if measured_w <= w {
                    center_x.clamp(l, r - measured_w)
                } else {
                    l
                };
                (w, tx)
            }
            None => (0.0, centroid.0 - measured_w * 0.5),
        };

        // Baseline placed at centroid.y + 0.35 * fitted_fs for visually centered CJK/Latin glyphs.
        let text_baseline_y = centroid.1 + fitted_fs * 0.35;
        let fits_inside_chord = label.is_empty() || measured_w <= avail_w + 1e-3;

        regions.push(SplitHeaderRegionPlacement {
            region_index: idx,
            vertices: verts,
            area,
            centroid,
            clip_path,
            label,
            text_x,
            text_baseline_y,
            fitted_font_size_px: fitted_fs,
            measured_text_width_px: measured_w,
            available_chord_width_px: avail_w,
            fits_inside_chord,
        });
    }

    SolvedSplitHeader {
        cell_rect,
        layout: spec.layout,
        dividers,
        regions,
    }
}

/// Emit Paint IR v2 commands for a diagonal split-header cell:
/// 1. Diagonal divider stroke lines (`StrokeLine` / `StrokePath`)
/// 2. Per-region polygon-clipped text (`Save` -> `PushClip(VectorPath)` -> `DrawText` -> `PopClip` -> `Restore`)
pub fn emit_split_header_commands(
    cell_rect: RectPx,
    spec: &SplitHeaderSpec,
    out: &mut Vec<PaintCommand>,
) -> SolvedSplitHeader {
    let solved = solve_split_header(cell_rect, spec);
    if cell_rect.width <= GEOM_EPS || cell_rect.height <= GEOM_EPS {
        return solved;
    }

    // 1. Emit diagonal divider lines using the standard 18-style Hancom border engine.
    for seg in &solved.dividers {
        emit_border_edge_commands(
            seg.x1,
            seg.y1,
            seg.x2,
            seg.y2,
            spec.divider_edge,
            false,
            0.0,
            out,
        );
    }

    // 2. Emit each label strictly clipped to its triangle / fan-wedge polygon.
    for region in &solved.regions {
        if region.label.is_empty() {
            continue;
        }
        out.push(PaintCommand::Save);
        out.push(PaintCommand::PushClip {
            shape: ClipShape::VectorPath {
                path: region.clip_path.clone(),
                fill_rule: FillRule::NonZero,
            },
        });
        out.push(PaintCommand::DrawText {
            x: region.text_x,
            y: region.text_baseline_y,
            text: region.label.clone(),
            font_family: spec.font_family.clone(),
            font_resource_id: None,
            font_size_px: region.fitted_font_size_px,
            bold: spec.bold,
            italic: false,
            color: spec.text_color,
            width_px: region.measured_text_width_px,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
        out.push(PaintCommand::PopClip);
        out.push(PaintCommand::Restore);
    }

    solved
}

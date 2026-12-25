//! Shared-edge border conflict resolver, all 18 Hancom border styles emitted as Paint IR v2
//! primitives, corner miter extensions, and cell diagonal / anti-diagonal / center lines.

use crate::model::fills::{
    BorderLineStyle as ModelBorderStyle, CenterLineKind, DiagonalShape, DiagonalSpec,
    RichBorderEdge, RichBorderFill,
};
use crate::paint::commands::{
    BorderLineStyle as PaintBorderStyle, PaintColor, PaintCommand, StrokeGeometry, StrokePlan,
};
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::units::{ColorRef, RectPx};

/// Convert model [`ModelBorderStyle`] (`0..=17`) 1:1 into Paint IR v2 [`PaintBorderStyle`].
pub const fn model_style_to_paint_style(style: ModelBorderStyle) -> PaintBorderStyle {
    match style {
        ModelBorderStyle::None => PaintBorderStyle::None,
        ModelBorderStyle::Solid => PaintBorderStyle::Solid,
        ModelBorderStyle::Dash => PaintBorderStyle::Dash,
        ModelBorderStyle::Dot => PaintBorderStyle::Dot,
        ModelBorderStyle::DashDot => PaintBorderStyle::DashDot,
        ModelBorderStyle::DashDotDot => PaintBorderStyle::DashDotDot,
        ModelBorderStyle::LongDash => PaintBorderStyle::LongDash,
        ModelBorderStyle::CircleDot => PaintBorderStyle::CircleDot,
        ModelBorderStyle::DoubleSlim => PaintBorderStyle::DoubleSlim,
        ModelBorderStyle::SlimThick => PaintBorderStyle::SlimThick,
        ModelBorderStyle::ThickSlim => PaintBorderStyle::ThickSlim,
        ModelBorderStyle::SlimThickSlim => PaintBorderStyle::SlimThickSlim,
        ModelBorderStyle::Wave => PaintBorderStyle::Wave,
        ModelBorderStyle::DoubleWave => PaintBorderStyle::DoubleWave,
        ModelBorderStyle::Thick3D => PaintBorderStyle::Thick3D,
        ModelBorderStyle::Thick3DReverse => PaintBorderStyle::Thick3DReverse,
        ModelBorderStyle::Slim3D => PaintBorderStyle::Slim3D,
        ModelBorderStyle::Slim3DReverse => PaintBorderStyle::Slim3DReverse,
    }
}

/// Flip asymmetric border styles (`SlimThick <-> ThickSlim`, `3D <-> 3DReverse`) for right/bottom edges
/// so outer vs inner line thickness stays mirrored symmetrically around a cell or table frame.
pub const fn flip_asymmetric_style(style: PaintBorderStyle) -> PaintBorderStyle {
    match style {
        PaintBorderStyle::SlimThick => PaintBorderStyle::ThickSlim,
        PaintBorderStyle::ThickSlim => PaintBorderStyle::SlimThick,
        PaintBorderStyle::Thick3D => PaintBorderStyle::Thick3DReverse,
        PaintBorderStyle::Thick3DReverse => PaintBorderStyle::Thick3D,
        PaintBorderStyle::Slim3D => PaintBorderStyle::Slim3DReverse,
        PaintBorderStyle::Slim3DReverse => PaintBorderStyle::Slim3D,
        other => other,
    }
}

/// Hancom border style precedence rank for shared-edge conflict resolution:
/// `Double / Triple / 3D / Wave > Solid > Dash / Dot > None`.
pub const fn border_style_priority(style: ModelBorderStyle) -> u8 {
    match style {
        ModelBorderStyle::None => 0,
        // Dash / Dot tier (10..19)
        ModelBorderStyle::Dot => 10,
        ModelBorderStyle::CircleDot => 11,
        ModelBorderStyle::DashDotDot => 12,
        ModelBorderStyle::DashDot => 13,
        ModelBorderStyle::Dash => 14,
        ModelBorderStyle::LongDash => 15,
        // Solid tier (20)
        ModelBorderStyle::Solid => 20,
        // Wave / Double / Triple / 3D tier (30..39)
        ModelBorderStyle::Wave => 30,
        ModelBorderStyle::DoubleWave => 31,
        ModelBorderStyle::DoubleSlim => 32,
        ModelBorderStyle::SlimThick => 33,
        ModelBorderStyle::ThickSlim => 34,
        ModelBorderStyle::SlimThickSlim => 35,
        ModelBorderStyle::Slim3D => 36,
        ModelBorderStyle::Slim3DReverse => 37,
        ModelBorderStyle::Thick3D => 38,
        ModelBorderStyle::Thick3DReverse => 39,
    }
}

/// Approximate perceived luminance (`0..=255000`, lower = darker).
const fn color_luma_key(c: ColorRef) -> u32 {
    299 * (c.r as u32) + 587 * (c.g as u32) + 114 * (c.b as u32)
}

/// Deterministic Hancom shared-edge border conflict resolver between adjacent cells `a` and `b`:
/// 1. Visible (`style != None` and `width > 0`) strictly beats `None`.
/// 2. Thicker line (`width`) strictly wins.
/// 3. Higher-priority style (`Double/Triple/3D/Wave > Solid > Dash/Dot > None`) wins.
/// 4. Darker color wins ties; exact ties favor `b` (later cell in reading order).
pub fn resolve_shared_edge(a: RichBorderEdge, b: RichBorderEdge) -> RichBorderEdge {
    let a_vis = a.style != ModelBorderStyle::None && a.width.raw() > 0;
    let b_vis = b.style != ModelBorderStyle::None && b.width.raw() > 0;

    match (a_vis, b_vis) {
        (false, false) => return RichBorderEdge::default(),
        (true, false) => return a,
        (false, true) => return b,
        (true, true) => {}
    }

    if a.width.raw() != b.width.raw() {
        return if a.width.raw() > b.width.raw() { a } else { b };
    }

    let pa = border_style_priority(a.style);
    let pb = border_style_priority(b.style);
    if pa != pb {
        return if pa > pb { a } else { b };
    }

    let la = color_luma_key(a.color);
    let lb = color_luma_key(b.color);
    if la != lb {
        return if la < lb { a } else { b };
    }

    b
}

/// Convert a [`StrokePlan`] into Paint IR v2 [`PaintCommand`] primitives.
pub fn stroke_plan_to_commands(plan: &StrokePlan, out: &mut Vec<PaintCommand>) {
    for stroke in &plan.strokes {
        match &stroke.geometry {
            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                out.push(PaintCommand::StrokeLine {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                    stroke: stroke.style.clone(),
                    color: stroke.color,
                    border_style: plan.border_style,
                });
            }
            StrokeGeometry::Path(path) => {
                out.push(PaintCommand::StrokePath {
                    path: path.clone(),
                    stroke: stroke.style.clone(),
                    color: stroke.color,
                });
            }
        }
    }
}

/// Emit Paint IR v2 stroke commands for a single border edge supporting ALL 18 Hancom border styles.
///
/// - `flip_asymmetric`: flips `SlimThick`/`ThickSlim` and 3D lighting for right/bottom edges.
/// - `miter_extend`: extends both endpoints along the segment tangent (typically `stroke_width / 2.0`)
///   so orthogonal grid corners join cleanly without hairline notches.
#[allow(clippy::too_many_arguments)]
pub fn emit_border_edge_commands(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    edge: RichBorderEdge,
    flip_asymmetric: bool,
    miter_extend: f64,
    out: &mut Vec<PaintCommand>,
) {
    if edge.style == ModelBorderStyle::None {
        return;
    }
    let width_px = hwp_unit_to_px(edge.width).max(0.0);
    if width_px <= 1e-6 {
        return;
    }

    let mut style = model_style_to_paint_style(edge.style);
    if flip_asymmetric {
        style = flip_asymmetric_style(style);
    }

    let (ex1, ey1, ex2, ey2) = if miter_extend > 0.0 {
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = dx.hypot(dy);
        if len > 1e-9 {
            let ux = dx / len;
            let uy = dy / len;
            (
                x1 - ux * miter_extend,
                y1 - uy * miter_extend,
                x2 + ux * miter_extend,
                y2 + uy * miter_extend,
            )
        } else {
            (x1, y1, x2, y2)
        }
    } else {
        (x1, y1, x2, y2)
    };

    let color = PaintColor::from(edge.color);
    let plan = style.resolve_stroke_plan(ex1, ey1, ex2, ey2, width_px, color);
    stroke_plan_to_commands(&plan, out);
}

/// Emit Paint IR v2 commands for cell diagonal (`slash`), anti-diagonal (`backslash`),
/// and center lines (`Vertical`, `Horizontal`, `Cross`) inside `rect`.
///
/// Handles all [`DiagonalShape`] variants (`Slash`, `LeftTopToBottomEdge`, `LeftTopToRightEdge`,
/// `LeftTopToBothEdges`, `CenterLine`), `crooked` bent-segment variants, and `is_counter` inversion.
pub fn emit_cell_diagonals(
    rect: RectPx,
    slash: DiagonalSpec,
    backslash: DiagonalSpec,
    center_line: CenterLineKind,
    edge: RichBorderEdge,
    out: &mut Vec<PaintCommand>,
) {
    if edge.style == ModelBorderStyle::None || rect.width <= 1e-6 || rect.height <= 1e-6 {
        return;
    }

    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.x + rect.width;
    let y1 = rect.y + rect.height;
    let xm = x0 + rect.width * 0.5;
    let ym = y0 + rect.height * 0.5;

    let mut emit_seg = |ax: f64, ay: f64, bx: f64, by: f64| {
        emit_border_edge_commands(ax, ay, bx, by, edge, false, 0.0, out);
    };

    // 1. Slash diagonal (`/` = bottom-left <-> top-right; when `is_counter`, origin flips to top-right).
    if slash.is_active() {
        let (ox, oy, opp_x, opp_y, adj_h_x, adj_v_y) = if slash.is_counter {
            (x0, y1, x1, y0, xm, ym)
        } else {
            (x1, y0, x0, y1, xm, ym)
        };
        match slash.shape {
            DiagonalShape::None => {}
            DiagonalShape::CenterLine => {
                emit_seg(x0, ym, x1, ym);
            }
            DiagonalShape::Slash => {
                if slash.crooked {
                    emit_seg(ox, oy, xm, ym);
                    emit_seg(xm, ym, opp_x, opp_y);
                } else {
                    emit_seg(ox, oy, opp_x, opp_y);
                }
            }
            DiagonalShape::LeftTopToBottomEdge => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, adj_h_x, opp_y);
            }
            DiagonalShape::LeftTopToRightEdge => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, opp_x, adj_v_y);
            }
            DiagonalShape::LeftTopToBothEdges => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, adj_h_x, opp_y);
                emit_seg(ox, oy, opp_x, adj_v_y);
            }
        }
    }

    // 2. Backslash diagonal (`\` = top-left <-> bottom-right; when `is_counter`, origin flips to bottom-right).
    if backslash.is_active() {
        let (ox, oy, opp_x, opp_y, adj_h_x, adj_v_y) = if backslash.is_counter {
            (x1, y1, x0, y0, xm, ym)
        } else {
            (x0, y0, x1, y1, xm, ym)
        };
        match backslash.shape {
            DiagonalShape::None => {}
            DiagonalShape::CenterLine => {
                emit_seg(xm, y0, xm, y1);
            }
            DiagonalShape::Slash => {
                if backslash.crooked {
                    emit_seg(ox, oy, xm, ym);
                    emit_seg(xm, ym, opp_x, opp_y);
                } else {
                    emit_seg(ox, oy, opp_x, opp_y);
                }
            }
            DiagonalShape::LeftTopToBottomEdge => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, adj_h_x, opp_y);
            }
            DiagonalShape::LeftTopToRightEdge => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, opp_x, adj_v_y);
            }
            DiagonalShape::LeftTopToBothEdges => {
                emit_seg(ox, oy, opp_x, opp_y);
                emit_seg(ox, oy, adj_h_x, opp_y);
                emit_seg(ox, oy, opp_x, adj_v_y);
            }
        }
    }

    // 3. Explicit center-line cross-throughs.
    match center_line {
        CenterLineKind::None => {}
        CenterLineKind::Vertical => emit_seg(xm, y0, xm, y1),
        CenterLineKind::Horizontal => emit_seg(x0, ym, x1, ym),
        CenterLineKind::Cross => {
            emit_seg(xm, y0, xm, y1);
            emit_seg(x0, ym, x1, ym);
        }
    }
}

/// Emit all resolved shared-edge borders, outer table frame borders, and cell diagonal/center lines
/// for a [`PositionedTable`] as Paint IR v2 [`PaintCommand`]s using topological L/T/Cross-junction
/// border miters.
///
/// - When `table.cell_spacing == 0`, adjacent cells share edges and conflicts are resolved via
///   [`resolve_shared_edge`], skipping interior edges inside merged `col_span`/`row_span` cells
///   and trimming/extending every strand cleanly at L-corners, T-junctions, and 4-way cross-junctions.
/// - When `table.cell_spacing > 0`, each cell draws its own mitered inset 4-edge box plus the
///   outer table border.
pub fn emit_table_borders<F>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    resolve_border_fill: F,
    table_border_fill: Option<&RichBorderFill>,
) -> Vec<PaintCommand>
where
    F: Fn(u16) -> RichBorderFill,
{
    crate::renderer::table_layout::junctions::emit_table_borders_with_junctions(
        table,
        origin_x,
        origin_y,
        resolve_border_fill,
        table_border_fill,
    )
}

//! Complete Paint IR v2 vector geometry, fill, stroke, shadow, connector, and recursive
//! container transform engine for Hancom drawing shapes.
//!
//! Covers: `LineShape`, rounded & rotated-quad `RectShape`, `EllipseShape` (full + Arc/Pie/Chord),
//! `ArcShape`, `PolygonShape`, cubic Bezier `CurveShape`, `ConnectLineShape` (straight, orthogonal
//! elbow, smooth curved), recursive `ContainerShape` (nested affine transforms, rotation, flip H/V,
//! z-ordering), shadow/gradient/hatch/image fills, and embedded `DrawText` box bounds.

use crate::model::fills::{
    BorderLineStyle as ModelBorderLineStyle, FillBrush, GradientFill, GradientKind,
    HatchStyle as ModelHatchStyle, ImageFillMode as ModelImageFillMode,
};
use crate::model::shapes::{
    ArcShape, ArcType, ArrowSpec, ArrowStyle, ConnectLineShape, ConnectLineType, ContainerShape,
    CurveSegmentType, CurveShape, EllipseShape, LineCapStyle, LineShape, PolygonShape, RectShape,
    ShapeBorderLine, ShapeComponentAttr, ShapeShadow, ShapeShadowType, ShapeTextBox,
};
use crate::paint::{
    ArcMode, BlendMode, BorderLineStyle, FillRule, GradientStop, GroupMetadata, HatchStyle,
    ImageFillMode, ImageResourceId, LayerNode, LineCap, LineJoin, PaintBrush, PaintColor,
    PaintCommand, SemanticRole, SpreadMode, StrokeStyle, Transform2D, VectorPath,
};
use crate::renderer::shapes::arrows::{
    build_arrow_commands, compute_arrow_trim_px, outward_unit_dir, trim_line_segment,
    trim_polyline_endpoints,
};
use crate::renderer::shapes::picture::model_border_style_to_paint;
use crate::renderer::shapes::{ShapeRenderContext, render_shape_depth};
use crate::units::{HwpUnit, RectPx};
use std::f64::consts::TAU;

/// Maximum recursive `ContainerShape` nesting depth (DoS / infinite-recursion guard).
pub const MAX_CONTAINER_DEPTH: usize = 32;

/// Convert a model [`ShapeComponentAttr`] bounding box into CSS pixels `(width, height)`.
pub fn effective_shape_size_px(
    comp: &ShapeComponentAttr,
    common_w: HwpUnit,
    common_h: HwpUnit,
) -> (f64, f64) {
    let (cw, ch) = comp.effective_size();
    let w = if cw.raw() > 0 {
        cw.to_px()
    } else if common_w.raw() > 0 {
        common_w.to_px()
    } else {
        comp.original_width.to_px().max(0.0)
    };
    let h = if ch.raw() > 0 {
        ch.to_px()
    } else if common_h.raw() > 0 {
        common_h.to_px()
    } else {
        comp.original_height.to_px().max(0.0)
    };
    (w, h)
}

/// Compute the inner content rectangle for an embedded `ShapeTextBox` (`drawText`).
pub fn compute_draw_text_box_rect(bounds: RectPx, text_box: &ShapeTextBox) -> RectPx {
    let ml = text_box.margins.left.to_px().max(0.0);
    let mr = text_box.margins.right.to_px().max(0.0);
    let mt = text_box.margins.top.to_px().max(0.0);
    let mb = text_box.margins.bottom.to_px().max(0.0);
    RectPx {
        x: bounds.x + ml,
        y: bounds.y + mt,
        width: (bounds.width - ml - mr).max(0.0),
        height: (bounds.height - mt - mb).max(0.0),
    }
}

/// Convert Hancom `ShapeBorderLine` to Paint IR v2 `(StrokeStyle, PaintColor, BorderLineStyle)`.
/// Returns `None` when the border style is `None` or width is non-positive.
pub fn resolve_shape_stroke(
    border: &ShapeBorderLine,
) -> Option<(StrokeStyle, PaintColor, BorderLineStyle)> {
    let paint_style = model_border_style_to_paint(border.style);
    let width = border.width.to_px();
    if paint_style == BorderLineStyle::None || !width.is_finite() || width <= 0.0 {
        return None;
    }
    let alpha = if border.alpha == 0 {
        255
    } else {
        255u8.saturating_sub(border.alpha)
    };
    let color = PaintColor::from(border.color).with_alpha(alpha);
    let unit = width.max(0.75);
    let dash_array = match border.style {
        ModelBorderLineStyle::Dash => vec![3.0 * unit, 2.0 * unit],
        ModelBorderLineStyle::Dot => vec![unit, unit],
        ModelBorderLineStyle::DashDot => vec![4.0 * unit, 2.0 * unit, unit, 2.0 * unit],
        ModelBorderLineStyle::DashDotDot => {
            vec![4.0 * unit, 1.5 * unit, unit, 1.5 * unit, unit, 1.5 * unit]
        }
        ModelBorderLineStyle::LongDash => vec![6.0 * unit, 2.0 * unit],
        ModelBorderLineStyle::CircleDot => vec![0.01, 2.5 * unit],
        _ => Vec::new(),
    };
    let cap = match border.cap {
        LineCapStyle::Round => LineCap::Round,
        LineCapStyle::Flat => {
            if border.style == ModelBorderLineStyle::CircleDot {
                LineCap::Round
            } else {
                LineCap::Butt
            }
        }
    };
    let stroke = StrokeStyle {
        width,
        dash_array,
        dash_offset: 0.0,
        cap,
        join: LineJoin::Miter,
        miter_limit: 4.0,
    };
    Some((stroke, color, paint_style))
}

fn map_hatch_style(h: ModelHatchStyle) -> HatchStyle {
    match h {
        ModelHatchStyle::Horizontal => HatchStyle::Horizontal,
        ModelHatchStyle::Vertical => HatchStyle::Vertical,
        ModelHatchStyle::BackSlash => HatchStyle::BackSlash,
        ModelHatchStyle::Slash => HatchStyle::Slash,
        ModelHatchStyle::Cross => HatchStyle::Cross,
        ModelHatchStyle::CrossDiagonal => HatchStyle::CrossDiagonal,
    }
}

fn map_image_fill_mode(m: ModelImageFillMode) -> ImageFillMode {
    match m {
        ModelImageFillMode::TileAll => ImageFillMode::TileAll,
        ModelImageFillMode::TileHorzTop => ImageFillMode::TileHorzTop,
        ModelImageFillMode::TileHorzBottom => ImageFillMode::TileHorzBottom,
        ModelImageFillMode::TileVertLeft => ImageFillMode::TileVertLeft,
        ModelImageFillMode::TileVertRight => ImageFillMode::TileVertRight,
        ModelImageFillMode::Total | ModelImageFillMode::None => ImageFillMode::Total,
        ModelImageFillMode::Zoom | ModelImageFillMode::CenterZoom => ImageFillMode::Zoom,
        ModelImageFillMode::Center => ImageFillMode::Center,
        ModelImageFillMode::CenterTop => ImageFillMode::CenterTop,
        ModelImageFillMode::CenterBottom => ImageFillMode::CenterBottom,
        ModelImageFillMode::LeftCenter => ImageFillMode::LeftCenter,
        ModelImageFillMode::LeftTop => ImageFillMode::LeftTop,
        ModelImageFillMode::LeftBottom => ImageFillMode::LeftBottom,
        ModelImageFillMode::RightCenter => ImageFillMode::RightCenter,
        ModelImageFillMode::RightTop => ImageFillMode::RightTop,
        ModelImageFillMode::RightBottom => ImageFillMode::RightBottom,
    }
}

fn gradient_to_paint_brush(g: &GradientFill, bounds: RectPx) -> PaintBrush {
    let alpha_f = FillBrush::alpha_byte_to_opacity(g.alpha);
    let alpha_u8 = (alpha_f.clamp(0.0, 1.0) * 255.0).round() as u8;
    let count = g.colors.len();
    let mut stops = Vec::with_capacity(count.max(2));
    if count == 0 {
        stops.push(GradientStop::new(
            0.0,
            PaintColor::WHITE.with_alpha(alpha_u8),
        ));
        stops.push(GradientStop::new(
            1.0,
            PaintColor::BLACK.with_alpha(alpha_u8),
        ));
    } else if count == 1 {
        let c = PaintColor::from(g.colors[0]).with_alpha(alpha_u8);
        stops.push(GradientStop::new(0.0, c));
        stops.push(GradientStop::new(1.0, c));
    } else {
        for (idx, &col) in g.colors.iter().enumerate() {
            let offset = if g.positions.len() == count {
                (f64::from(g.positions[idx]) / 100.0).clamp(0.0, 1.0)
            } else if count == 2 && idx == 0 {
                0.0
            } else if count == 2 && idx == 1 {
                1.0
            } else {
                (idx as f64) / ((count - 1) as f64)
            };
            stops.push(GradientStop::new(
                offset,
                PaintColor::from(col).with_alpha(alpha_u8),
            ));
        }
    }

    let cx = bounds.x + bounds.width * (f64::from(g.center_x.clamp(0, 100)) / 100.0);
    let cy = bounds.y + bounds.height * (f64::from(g.center_y.clamp(0, 100)) / 100.0);

    match g.kind {
        GradientKind::Linear => {
            PaintBrush::linear_from_angle(bounds, f64::from(g.angle_deg), stops)
        }
        GradientKind::Radial => {
            let corners = [
                (bounds.x, bounds.y),
                (bounds.x + bounds.width, bounds.y),
                (bounds.x, bounds.y + bounds.height),
                (bounds.x + bounds.width, bounds.y + bounds.height),
            ];
            let r = corners
                .iter()
                .map(|&(px, py)| (px - cx).hypot(py - cy))
                .fold(1.0f64, f64::max);
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx: cx,
                fy: cy,
                stops,
                spread: SpreadMode::Pad,
            }
        }
        GradientKind::Conical => PaintBrush::ConicalGradient {
            cx,
            cy,
            start_angle: f64::from(g.angle_deg).to_radians(),
            stops,
        },
        GradientKind::Square => PaintBrush::SquareGradient {
            rect: bounds,
            stops,
        },
    }
}

/// Resolve a model [`FillBrush`] into ordered Paint IR v2 [`PaintBrush`] layers
/// (solid, hatch, gradient, image pattern, or composite multi-pass).
pub fn resolve_fill_brushes(
    fill: &FillBrush,
    bounds: RectPx,
    ctx: &mut ShapeRenderContext<'_>,
) -> Vec<PaintBrush> {
    let mut out = Vec::new();
    match fill {
        FillBrush::None => {}
        FillBrush::Solid(s) => {
            let alpha_u8 = (FillBrush::alpha_byte_to_opacity(s.alpha) * 255.0).round() as u8;
            if let Some(hatch) = s.hatch_style {
                let fg = PaintColor::from(s.pattern_color.unwrap_or(crate::units::ColorRef::BLACK))
                    .with_alpha(alpha_u8);
                let bg = s
                    .background_color
                    .map(|c| PaintColor::from(c).with_alpha(alpha_u8));
                out.push(PaintBrush::HatchPattern {
                    kind: map_hatch_style(hatch),
                    fg,
                    bg,
                    spacing_pt: 6.0,
                    line_width_pt: 0.75,
                });
            } else if let Some(bg) = s.background_color {
                out.push(PaintBrush::Solid(PaintColor::from(bg).with_alpha(alpha_u8)));
            }
        }
        FillBrush::Gradient(g) => {
            out.push(gradient_to_paint_brush(g, bounds));
        }
        FillBrush::Image(img) => {
            let opacity = FillBrush::alpha_byte_to_opacity(img.alpha);
            let res_id = ctx
                .register_bin_image(img.bin_data_id)
                .unwrap_or(ImageResourceId(u32::from(img.bin_data_id)));
            out.push(PaintBrush::ImagePattern {
                resource_id: res_id,
                mode: map_image_fill_mode(img.mode),
                opacity,
                transform: Transform2D::identity(),
            });
        }
        FillBrush::Composite {
            solid,
            gradient,
            image,
        } => {
            if let Some(s) = solid {
                out.extend(resolve_fill_brushes(
                    &FillBrush::Solid(s.clone()),
                    bounds,
                    ctx,
                ));
            }
            if let Some(g) = gradient {
                out.push(gradient_to_paint_brush(g, bounds));
            }
            if let Some(img) = image {
                out.extend(resolve_fill_brushes(
                    &FillBrush::Image(img.clone()),
                    bounds,
                    ctx,
                ));
            }
        }
    }
    out
}

/// Emit an optional drop shadow behind `path` when `shadow.shadow_type != None`.
pub fn emit_path_shadow(path: &VectorPath, shadow: &ShapeShadow, out: &mut Vec<PaintCommand>) {
    if shadow.shadow_type == ShapeShadowType::None || path.is_empty() {
        return;
    }
    let (default_dx, default_dy) = match shadow.shadow_type {
        ShapeShadowType::None => (0.0, 0.0),
        ShapeShadowType::LeftTop | ShapeShadowType::LeftBack => (-3.0, -3.0),
        ShapeShadowType::RightTop | ShapeShadowType::RightBack => (3.0, -3.0),
        ShapeShadowType::LeftBottom | ShapeShadowType::LeftFront => (-3.0, 3.0),
        ShapeShadowType::RightBottom | ShapeShadowType::RightFront | ShapeShadowType::Front => {
            (3.0, 3.0)
        }
        ShapeShadowType::Back => (0.0, -3.0),
    };
    let dx = if shadow.offset_x != 0 {
        f64::from(shadow.offset_x) / 75.0
    } else {
        default_dx
    };
    let dy = if shadow.offset_y != 0 {
        f64::from(shadow.offset_y) / 75.0
    } else {
        default_dy
    };
    let alpha = if shadow.alpha == 0 {
        102
    } else {
        255u8.saturating_sub(shadow.alpha)
    };
    let color = PaintColor::from(shadow.color).with_alpha(alpha);
    let shifted = path.transform(&Transform2D::translate(dx, dy));
    out.push(PaintCommand::FillPath {
        path: shifted,
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::Solid(color),
    });
}

/// Compose a shape component's rotation, flip H/V, and optional custom `render_matrix`
/// around `bounds` into a [`Transform2D`].
pub fn build_component_transform(
    comp: &ShapeComponentAttr,
    common_rot_deg: f64,
    common_flip_h: bool,
    common_flip_v: bool,
    bounds: RectPx,
) -> Option<Transform2D> {
    let flip_h = comp.is_effectively_flipped_h() ^ common_flip_h;
    let flip_v = comp.is_effectively_flipped_v() ^ common_flip_v;
    let rot_deg = if comp.rotation_angle != 0 {
        f64::from(comp.rotation_angle)
    } else {
        common_rot_deg
    };

    let custom = Transform2D::from_array(comp.render_matrix);
    let has_custom = custom.is_finite() && !custom.is_identity();

    if !flip_h && !flip_v && rot_deg.abs() <= 1e-6 && !has_custom {
        return None;
    }

    let pivot_x = if comp.rotation_center != (0, 0) {
        bounds.x + HwpUnit::new(comp.rotation_center.0).to_px()
    } else {
        bounds.x + bounds.width * 0.5
    };
    let pivot_y = if comp.rotation_center != (0, 0) {
        bounds.y + HwpUnit::new(comp.rotation_center.1).to_px()
    } else {
        bounds.y + bounds.height * 0.5
    };

    let mut m = Transform2D::identity();
    if rot_deg.is_finite() && rot_deg.abs() > 1e-6 {
        m = m.compose(&Transform2D::rotate_around(
            rot_deg.to_radians(),
            pivot_x,
            pivot_y,
        ));
    }
    if flip_h || flip_v {
        let sx = if flip_h { -1.0 } else { 1.0 };
        let sy = if flip_v { -1.0 } else { 1.0 };
        m = m.compose(
            &Transform2D::translate(pivot_x, pivot_y)
                .compose(&Transform2D::scale(sx, sy))
                .compose(&Transform2D::translate(-pivot_x, -pivot_y)),
        );
    }
    if has_custom {
        m = m.compose(&custom);
    }
    (!m.is_identity()).then_some(m)
}

/// Map local HWPUNIT coordinates `(lx, ly)` inside `[0..orig_w] × [0..orig_h]` into `bounds`.
fn map_local_point(pt: (i32, i32), comp: &ShapeComponentAttr, bounds: RectPx) -> (f64, f64) {
    let orig_w = comp.original_width.to_px();
    let orig_h = comp.original_height.to_px();
    let px = HwpUnit::new(pt.0).to_px();
    let py = HwpUnit::new(pt.1).to_px();
    let sx = if orig_w > 1e-6 {
        bounds.width / orig_w
    } else {
        1.0
    };
    let sy = if orig_h > 1e-6 {
        bounds.height / orig_h
    } else {
        1.0
    };
    (bounds.x + px * sx, bounds.y + py * sy)
}

/// Build Paint IR v2 commands for a [`LineShape`] with exact endpoint trimming and arrowheads.
pub fn render_line_shape(
    line: &LineShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> Vec<PaintCommand> {
    let (mut p0, mut p1) = if line.start != line.end {
        (
            map_local_point(line.start, comp, bounds),
            map_local_point(line.end, comp, bounds),
        )
    } else if line.started_right_or_bottom {
        (
            (bounds.x + bounds.width, bounds.y),
            (bounds.x, bounds.y + bounds.height),
        )
    } else {
        (
            (bounds.x, bounds.y),
            (bounds.x + bounds.width, bounds.y + bounds.height),
        )
    };

    let Some((stroke, color, border_style)) = resolve_shape_stroke(&comp.border_line) else {
        return Vec::new();
    };

    let head_arrow = if line.start_arrow.style != ArrowStyle::Normal {
        line.start_arrow
    } else {
        comp.border_line.head_arrow
    };
    let tail_arrow = if line.end_arrow.style != ArrowStyle::Normal {
        line.end_arrow
    } else {
        comp.border_line.tail_arrow
    };

    let orig_p0 = p0;
    let orig_p1 = p1;
    let start_trim = compute_arrow_trim_px(head_arrow, stroke.width);
    let end_trim = compute_arrow_trim_px(tail_arrow, stroke.width);
    (p0, p1) = trim_line_segment(p0, p1, start_trim, end_trim);

    let mut out = Vec::new();
    if comp.shadow.shadow_type != ShapeShadowType::None {
        let mut sp = VectorPath::with_capacity(2);
        sp.move_to(p0.0, p0.1).line_to(p1.0, p1.1);
        emit_path_shadow(&sp, &comp.shadow, &mut out);
    }

    out.push(PaintCommand::StrokeLine {
        x1: p0.0,
        y1: p0.1,
        x2: p1.0,
        y2: p1.1,
        stroke: stroke.clone(),
        color,
        border_style,
    });

    if head_arrow.style != ArrowStyle::Normal
        && let Some(dir) = outward_unit_dir(orig_p1, orig_p0)
    {
        out.extend(build_arrow_commands(
            orig_p0,
            dir,
            head_arrow,
            stroke.width,
            color,
        ));
    }
    if tail_arrow.style != ArrowStyle::Normal
        && let Some(dir) = outward_unit_dir(orig_p0, orig_p1)
    {
        out.extend(build_arrow_commands(
            orig_p1,
            dir,
            tail_arrow,
            stroke.width,
            color,
        ));
    }
    out
}

/// Build [`VectorPath`] for a [`RectShape`] (rounded corners `0..=50%` or rotated/sheared quad).
pub fn build_rect_path(rect: &RectShape, comp: &ShapeComponentAttr, bounds: RectPx) -> VectorPath {
    // Check if 4 explicit non-degenerate quad corners were serialized (e.g. sheared/rotated quad)
    let has_corners = rect.corners.iter().any(|&(x, y)| x != 0 || y != 0);
    if has_corners && rect.corner_radius_ratio == 0 {
        let pts: Vec<(f64, f64)> = rect
            .corners
            .iter()
            .map(|&pt| map_local_point(pt, comp, bounds))
            .collect();
        let is_axis_aligned = (pts[0].1 - pts[1].1).abs() < 1e-3
            && (pts[2].1 - pts[3].1).abs() < 1e-3
            && (pts[0].0 - pts[3].0).abs() < 1e-3
            && (pts[1].0 - pts[2].0).abs() < 1e-3;
        if !is_axis_aligned {
            return VectorPath::from_polygon(&pts, true);
        }
    }

    if rect.corner_radius_ratio > 0 {
        let r = bounds.width.min(bounds.height).max(0.0)
            * f64::from(rect.corner_radius_ratio.min(50))
            / 100.0;
        VectorPath::from_rounded_rect(bounds.x, bounds.y, bounds.width, bounds.height, r, r)
    } else {
        VectorPath::from_rect(bounds.x, bounds.y, bounds.width, bounds.height)
    }
}

fn arc_type_to_mode(arc_type: ArcType) -> ArcMode {
    match arc_type {
        ArcType::Normal => ArcMode::Open,
        ArcType::Pie => ArcMode::Pie,
        ArcType::Chord => ArcMode::Chord,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_arc_path_from_params(
    arc_type: ArcType,
    center: (i32, i32),
    axis1: (i32, i32),
    axis2: (i32, i32),
    start: (i32, i32),
    end: (i32, i32),
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> VectorPath {
    let (cx, cy, rx, ry) = if center != axis1 && center != axis2 {
        let c = map_local_point(center, comp, bounds);
        let a1 = map_local_point(axis1, comp, bounds);
        let a2 = map_local_point(axis2, comp, bounds);
        let rx = (a1.0 - c.0).hypot(a1.1 - c.1).max(1.0);
        let ry = (a2.0 - c.0).hypot(a2.1 - c.1).max(1.0);
        (c.0, c.1, rx, ry)
    } else {
        (
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
            (bounds.width * 0.5).max(1.0),
            (bounds.height * 0.5).max(1.0),
        )
    };

    let (start_rad, sweep_rad) = if start != end {
        let s = map_local_point(start, comp, bounds);
        let e = map_local_point(end, comp, bounds);
        let a0 = (s.1 - cy).atan2(s.0 - cx);
        let a1 = (e.1 - cy).atan2(e.0 - cx);
        let mut sweep = a1 - a0;
        if sweep <= 0.0 {
            sweep += TAU;
        }
        (a0, sweep)
    } else {
        // Default 90-degree arc when start/end vectors are unspecified
        (0.0, std::f64::consts::FRAC_PI_2)
    };

    VectorPath::from_arc(
        cx,
        cy,
        rx,
        ry,
        start_rad,
        sweep_rad,
        arc_type_to_mode(arc_type),
    )
}

/// Build [`VectorPath`] for an [`EllipseShape`] (full ellipse or arc/pie/chord wedge).
pub fn build_ellipse_path(
    ell: &EllipseShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> VectorPath {
    if ell.has_arc || ell.interval_dirty {
        build_arc_path_from_params(
            ell.arc_type,
            ell.center,
            ell.axis1,
            ell.axis2,
            ell.start1,
            ell.end1,
            comp,
            bounds,
        )
    } else {
        VectorPath::from_ellipse(
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
            (bounds.width * 0.5).max(0.5),
            (bounds.height * 0.5).max(0.5),
        )
    }
}

/// Build [`VectorPath`] for a dedicated [`ArcShape`].
pub fn build_arc_path(arc: &ArcShape, comp: &ShapeComponentAttr, bounds: RectPx) -> VectorPath {
    build_arc_path_from_params(
        arc.arc_type,
        arc.center,
        arc.axis1,
        arc.axis2,
        arc.start,
        arc.end,
        comp,
        bounds,
    )
}

/// Build [`VectorPath`] for a closed [`PolygonShape`].
pub fn build_polygon_path(
    poly: &PolygonShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> VectorPath {
    if poly.points.is_empty() {
        return VectorPath::new();
    }
    let pts: Vec<(f64, f64)> = poly
        .points
        .iter()
        .map(|&p| map_local_point(p, comp, bounds))
        .collect();
    VectorPath::from_polygon(&pts, true)
}

/// Endpoint tangent `(from_point, tip_point)` for curve arrowhead alignment.
pub type CurveEndpointTangent = ((f64, f64), (f64, f64));
/// Output of [`build_curve_path`]: `(path, first_endpoint_tangent, last_endpoint_tangent)`.
pub type CurvePathResult = (
    VectorPath,
    Option<CurveEndpointTangent>,
    Option<CurveEndpointTangent>,
);

/// Build [`VectorPath`] and optional endpoint tangents for a piecewise linear + cubic Bezier [`CurveShape`].
pub fn build_curve_path(
    curve: &CurveShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> CurvePathResult {
    if curve.points.is_empty() {
        return (VectorPath::new(), None, None);
    }
    let pts: Vec<(f64, f64)> = curve
        .points
        .iter()
        .map(|&p| map_local_point(p, comp, bounds))
        .collect();
    let mut path = VectorPath::with_capacity(pts.len() + 1);
    path.move_to(pts[0].0, pts[0].1);

    let mut idx = 1usize;
    let mut seg_idx = 0usize;
    let mut first_tangent: Option<((f64, f64), (f64, f64))> = None;
    let mut last_tangent: Option<((f64, f64), (f64, f64))> = None;

    while idx < pts.len() {
        let seg_kind = curve
            .segment_types
            .get(seg_idx)
            .copied()
            .unwrap_or(CurveSegmentType::Line);
        seg_idx += 1;

        match seg_kind {
            CurveSegmentType::Curve if idx + 2 < pts.len() => {
                let p0 = pts[idx - 1];
                let c1 = pts[idx];
                let c2 = pts[idx + 1];
                let end = pts[idx + 2];
                if first_tangent.is_none() {
                    first_tangent = Some((c1, p0));
                }
                last_tangent = Some((c2, end));
                path.cubic_to(c1.0, c1.1, c2.0, c2.1, end.0, end.1);
                idx += 3;
            }
            _ => {
                let prev = pts[idx - 1];
                let next = pts[idx];
                if first_tangent.is_none() {
                    first_tangent = Some((next, prev));
                }
                last_tangent = Some((prev, next));
                path.line_to(next.0, next.1);
                idx += 1;
            }
        }
    }

    if curve.closed {
        path.close();
    }
    (path, first_tangent, last_tangent)
}

/// Build Paint IR v2 commands for a [`ConnectLineShape`] supporting Straight, Orthogonal Elbow
/// (`Stroke*`), and Smooth Curved (`Arc*`) topologies plus automatic & explicit arrowheads.
pub fn render_connect_line_shape(
    conn: &ConnectLineShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
) -> Vec<PaintCommand> {
    let Some((stroke, color, _border_style)) = resolve_shape_stroke(&comp.border_line) else {
        return Vec::new();
    };

    let start = if conn.start != conn.end {
        map_local_point(conn.start, comp, bounds)
    } else {
        (bounds.x, bounds.y)
    };
    let end = if conn.start != conn.end {
        map_local_point(conn.end, comp, bounds)
    } else {
        (bounds.x + bounds.width, bounds.y + bounds.height)
    };
    let ctrls: Vec<(f64, f64)> = conn
        .control_points
        .iter()
        .map(|&p| map_local_point(p, comp, bounds))
        .collect();

    // Resolve implied arrowheads from `ConnectLineType` unless explicitly overridden on border_line
    let default_arrow = ArrowSpec {
        style: ArrowStyle::Arrow,
        size: crate::model::shapes::ArrowSize::MediumMedium,
        filled: true,
    };
    let implied_head = matches!(
        conn.link_type,
        ConnectLineType::StraightBoth | ConnectLineType::StrokeBoth | ConnectLineType::ArcBoth
    );
    let implied_tail = matches!(
        conn.link_type,
        ConnectLineType::StraightOneWay
            | ConnectLineType::StraightBoth
            | ConnectLineType::StrokeOneWay
            | ConnectLineType::StrokeBoth
            | ConnectLineType::ArcOneWay
            | ConnectLineType::ArcBoth
    );
    let head_arrow = if comp.border_line.head_arrow.style != ArrowStyle::Normal {
        comp.border_line.head_arrow
    } else if implied_head {
        default_arrow
    } else {
        ArrowSpec::default()
    };
    let tail_arrow = if comp.border_line.tail_arrow.style != ArrowStyle::Normal {
        comp.border_line.tail_arrow
    } else if implied_tail {
        default_arrow
    } else {
        ArrowSpec::default()
    };

    let head_trim = compute_arrow_trim_px(head_arrow, stroke.width);
    let tail_trim = compute_arrow_trim_px(tail_arrow, stroke.width);

    let mut out = Vec::new();
    let (path, head_dir, tail_dir) = match conn.link_type {
        ConnectLineType::StraightNoArrow
        | ConnectLineType::StraightOneWay
        | ConnectLineType::StraightBoth => {
            let (ts, te) = trim_line_segment(start, end, head_trim, tail_trim);
            let mut p = VectorPath::with_capacity(2);
            p.move_to(ts.0, ts.1).line_to(te.0, te.1);
            (
                p,
                outward_unit_dir(end, start),
                outward_unit_dir(start, end),
            )
        }
        ConnectLineType::StrokeNoArrow
        | ConnectLineType::StrokeOneWay
        | ConnectLineType::StrokeBoth => {
            // Orthogonal elbow path (2-, 3-, 4-, or 5-segment Manhattan routing)
            let mut pts = Vec::with_capacity(ctrls.len() + 4);
            pts.push(start);
            if ctrls.is_empty() {
                let mid_x = (start.0 + end.0) * 0.5;
                pts.push((mid_x, start.1));
                pts.push((mid_x, end.1));
            } else {
                for &cp in &ctrls {
                    if let Some(&prev) = pts.last()
                        && (cp.0 - prev.0).abs() > 1e-3
                        && (cp.1 - prev.1).abs() > 1e-3
                    {
                        pts.push((cp.0, prev.1));
                    }
                    pts.push(cp);
                }
                if let Some(&prev) = pts.last()
                    && (end.0 - prev.0).abs() > 1e-3
                    && (end.1 - prev.1).abs() > 1e-3
                {
                    pts.push((prev.0, end.1));
                }
            }
            pts.push(end);

            let hd = outward_unit_dir(pts[1], pts[0]);
            let td = outward_unit_dir(pts[pts.len() - 2], pts[pts.len() - 1]);
            trim_polyline_endpoints(&mut pts, head_trim, tail_trim);
            (VectorPath::from_polygon(&pts, false), hd, td)
        }
        ConnectLineType::ArcNoArrow | ConnectLineType::ArcOneWay | ConnectLineType::ArcBoth => {
            // Smooth cubic Bezier spline through start -> control_points -> end
            let mut knots = Vec::with_capacity(ctrls.len() + 2);
            knots.push(start);
            knots.extend_from_slice(&ctrls);
            knots.push(end);

            let mut p = VectorPath::new();
            let (hd, td) = if knots.len() == 2 {
                // Smooth S-curve elbow between start and end
                let mid_x = (start.0 + end.0) * 0.5;
                let c1 = (mid_x, start.1);
                let c2 = (mid_x, end.1);
                let hd = outward_unit_dir(c1, start).or_else(|| outward_unit_dir(end, start));
                let td = outward_unit_dir(c2, end).or_else(|| outward_unit_dir(start, end));
                let ts = if let Some((ux, uy)) = hd {
                    (start.0 - ux * head_trim, start.1 - uy * head_trim)
                } else {
                    start
                };
                let te = if let Some((ux, uy)) = td {
                    (end.0 - ux * tail_trim, end.1 - uy * tail_trim)
                } else {
                    end
                };
                p.move_to(ts.0, ts.1)
                    .cubic_to(c1.0, c1.1, c2.0, c2.1, te.0, te.1);
                (hd, td)
            } else {
                // Centripetal Catmull-Rom spline converted to smooth cubic Bezier segments
                let n = knots.len();
                let hd = outward_unit_dir(knots[1], knots[0]);
                let td = outward_unit_dir(knots[n - 2], knots[n - 1]);
                let mut trimmed = knots.clone();
                trim_polyline_endpoints(&mut trimmed, head_trim, tail_trim);
                p = build_centripetal_catmull_rom_path(&trimmed, false, 0.5);
                (hd, td)
            };
            (p, hd, td)
        }
    };

    if comp.shadow.shadow_type != ShapeShadowType::None {
        emit_path_shadow(&path, &comp.shadow, &mut out);
    }

    out.push(PaintCommand::StrokePath {
        path,
        stroke: stroke.clone(),
        color,
    });

    if head_arrow.style != ArrowStyle::Normal
        && let Some(dir) = head_dir
    {
        out.extend(build_arrow_commands(
            start,
            dir,
            head_arrow,
            stroke.width,
            color,
        ));
    }
    if tail_arrow.style != ArrowStyle::Normal
        && let Some(dir) = tail_dir
    {
        out.extend(build_arrow_commands(
            end,
            dir,
            tail_arrow,
            stroke.width,
            color,
        ));
    }

    out
}

/// Paint a vector path with optional shadow, fill brushes, and stroke.
pub fn paint_vector_shape(
    path: VectorPath,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
    allow_fill: bool,
    ctx: &mut ShapeRenderContext<'_>,
) -> Vec<PaintCommand> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if ctx.shadow_blur_px > 0.0 {
        emit_path_shadow_with_blur(&path, &comp.shadow, ctx.shadow_blur_px, &mut out);
    } else {
        emit_path_shadow(&path, &comp.shadow, &mut out);
    }

    let mut base_color = PaintColor::rgb(180, 195, 215);
    if allow_fill {
        let brushes = resolve_fill_brushes(&comp.fill, bounds, ctx);
        if let Some(first) = brushes.first() {
            base_color = match first {
                PaintBrush::Solid(c) => *c,
                PaintBrush::LinearGradient { stops, .. }
                | PaintBrush::RadialGradient { stops, .. }
                | PaintBrush::ConicalGradient { stops, .. }
                | PaintBrush::SquareGradient { stops, .. } => {
                    stops.first().map(|s| s.color).unwrap_or(base_color)
                }
                PaintBrush::HatchPattern { bg, fg, .. } => bg.unwrap_or(*fg),
                PaintBrush::ImagePattern { .. } => base_color,
            };
        }
        if let Some((style @ Shape3DStyle::Extruded { .. }, bevel_w)) = ctx.default_bevel {
            emit_shape_bevel_3d(&path, bounds, base_color, style, bevel_w, &mut out);
        }
        for brush in brushes {
            out.push(PaintCommand::FillPath {
                path: path.clone(),
                fill_rule: FillRule::NonZero,
                brush,
            });
        }
        if let Some((style, bevel_w)) = ctx.default_bevel
            && !matches!(style, Shape3DStyle::Extruded { .. } | Shape3DStyle::None)
        {
            emit_shape_bevel_3d(&path, bounds, base_color, style, bevel_w, &mut out);
        }
    }

    if let Some((stroke, color, _border_style)) = resolve_shape_stroke(&comp.border_line) {
        out.push(PaintCommand::StrokePath {
            path,
            stroke,
            color,
        });
    }
    out
}

/// 3D bevel and extrusion style for vector shapes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape3DStyle {
    None,
    /// Raised 3D bevel with top-left highlight and bottom-right shade.
    RaisedBevel,
    /// Sunken/embossed bevel with inverted light direction.
    SunkenBevel,
    /// Stepped 3D extrusion along `(dx, dy)` behind the front face plus front bevel highlight.
    Extruded {
        dx: f64,
        dy: f64,
        steps: u8,
    },
}

/// Soft-edge multi-ring Gaussian-weighted drop shadow parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftShadowSpec {
    pub offset_x: f64,
    pub offset_y: f64,
    pub blur_radius_px: f64,
    pub spread_px: f64,
    pub color: PaintColor,
    pub rings: u8,
}

impl Default for SoftShadowSpec {
    fn default() -> Self {
        Self {
            offset_x: 3.0,
            offset_y: 3.0,
            blur_radius_px: 4.0,
            spread_px: 0.0,
            color: PaintColor::rgba(0, 0, 0, 96),
            rings: 5,
        }
    }
}

/// Emit a multi-ring Gaussian-weighted soft-edge drop shadow behind `path`.
pub fn emit_soft_drop_shadow(
    path: &VectorPath,
    spec: &SoftShadowSpec,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || spec.color.a == 0 {
        return;
    }
    let shifted = path.transform(&Transform2D::translate(spec.offset_x, spec.offset_y));
    let blur = spec.blur_radius_px.max(0.0);
    let rings = spec.rings.clamp(1, 12);
    if blur <= 0.1 || rings <= 1 {
        out.push(PaintCommand::FillPath {
            path: shifted,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(spec.color),
        });
        return;
    }

    // Outer soft halo rings drawn back-to-front with Gaussian falloff, followed by core shadow fill.
    let base_alpha = f64::from(spec.color.a) / 255.0;
    let ring_count = usize::from(rings);
    let mut weights = Vec::with_capacity(ring_count);
    let mut w_sum = 0.0f64;
    for i in 0..ring_count {
        let t = (i as f64 + 1.0) / (ring_count as f64);
        let w = (-2.4 * t * t).exp();
        weights.push((t, w));
        w_sum += w;
    }

    for &(t, w) in weights.iter().rev() {
        let stroke_w = (spec.spread_px.max(0.0) + blur * t * 2.0).max(0.5);
        let ring_a =
            ((base_alpha * (w / w_sum.max(1e-6)) * 0.85).clamp(0.01, 0.9) * 255.0).round() as u8;
        if ring_a == 0 {
            continue;
        }
        out.push(PaintCommand::StrokePath {
            path: shifted.clone(),
            stroke: StrokeStyle {
                width: stroke_w,
                dash_array: Vec::new(),
                dash_offset: 0.0,
                cap: LineCap::Round,
                join: LineJoin::Round,
                miter_limit: 4.0,
            },
            color: spec.color.with_alpha(ring_a),
        });
    }

    let core_a = ((base_alpha * 0.72).clamp(0.05, 1.0) * 255.0).round() as u8;
    out.push(PaintCommand::FillPath {
        path: shifted,
        fill_rule: FillRule::NonZero,
        brush: PaintBrush::Solid(spec.color.with_alpha(core_a)),
    });
}

/// Emit a [`ShapeShadow`] using soft-edge Gaussian rings when `blur_radius_px > 0.0`.
pub fn emit_path_shadow_with_blur(
    path: &VectorPath,
    shadow: &ShapeShadow,
    blur_radius_px: f64,
    out: &mut Vec<PaintCommand>,
) {
    if shadow.shadow_type == ShapeShadowType::None || path.is_empty() {
        return;
    }
    if blur_radius_px <= 0.1 {
        emit_path_shadow(path, shadow, out);
        return;
    }
    let (default_dx, default_dy) = match shadow.shadow_type {
        ShapeShadowType::None => (0.0, 0.0),
        ShapeShadowType::LeftTop | ShapeShadowType::LeftBack => (-3.0, -3.0),
        ShapeShadowType::RightTop | ShapeShadowType::RightBack => (3.0, -3.0),
        ShapeShadowType::LeftBottom | ShapeShadowType::LeftFront => (-3.0, 3.0),
        ShapeShadowType::RightBottom | ShapeShadowType::RightFront | ShapeShadowType::Front => {
            (3.0, 3.0)
        }
        ShapeShadowType::Back => (0.0, -3.0),
    };
    let dx = if shadow.offset_x != 0 {
        f64::from(shadow.offset_x) / 75.0
    } else {
        default_dx
    };
    let dy = if shadow.offset_y != 0 {
        f64::from(shadow.offset_y) / 75.0
    } else {
        default_dy
    };
    let alpha = if shadow.alpha == 0 {
        102
    } else {
        255u8.saturating_sub(shadow.alpha)
    };
    let spec = SoftShadowSpec {
        offset_x: dx,
        offset_y: dy,
        blur_radius_px,
        spread_px: 0.0,
        color: PaintColor::from(shadow.color).with_alpha(alpha),
        rings: 5,
    };
    emit_soft_drop_shadow(path, &spec, out);
}

fn shade_color(c: PaintColor, factor: f64) -> PaintColor {
    let f = factor.clamp(0.0, 2.0);
    let r = (f64::from(c.r) * f).clamp(0.0, 255.0).round() as u8;
    let g = (f64::from(c.g) * f).clamp(0.0, 255.0).round() as u8;
    let b = (f64::from(c.b) * f).clamp(0.0, 255.0).round() as u8;
    PaintColor::rgba(r, g, b, c.a)
}

/// Emit 3D bevel highlight/shadow edges or stepped 3D extrusion geometry for a vector shape.
pub fn emit_shape_bevel_3d(
    path: &VectorPath,
    bounds: RectPx,
    base_color: PaintColor,
    style: Shape3DStyle,
    bevel_width_px: f64,
    out: &mut Vec<PaintCommand>,
) {
    if path.is_empty() || matches!(style, Shape3DStyle::None) {
        return;
    }
    let bw = bevel_width_px.clamp(1.0, (bounds.width.min(bounds.height) * 0.25).max(1.0));
    match style {
        Shape3DStyle::None => {}
        Shape3DStyle::Extruded { dx, dy, steps } => {
            let n = steps.clamp(2, 24);
            for i in (1..=n).rev() {
                let t = f64::from(i) / f64::from(n);
                let layer_path = path.transform(&Transform2D::translate(dx * t, dy * t));
                // Deeper back layers are progressively darker to simulate directional 3D extrusion.
                let shade = 0.42 + 0.34 * (1.0 - t);
                out.push(PaintCommand::FillPath {
                    path: layer_path,
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(shade_color(base_color, shade)),
                });
            }
        }
        Shape3DStyle::RaisedBevel | Shape3DStyle::SunkenBevel => {
            let raised = matches!(style, Shape3DStyle::RaisedBevel);
            let hi_col = PaintColor::rgba(255, 255, 255, 130);
            let lo_col = PaintColor::rgba(0, 0, 0, 105);
            let (tl_col, br_col) = if raised {
                (hi_col, lo_col)
            } else {
                (lo_col, hi_col)
            };

            // Clip inside the shape silhouette so bevel bands stay crisply contained inside the edge.
            out.push(PaintCommand::Save);
            out.push(PaintCommand::PushClip {
                shape: crate::paint::ClipShape::VectorPath {
                    path: path.clone(),
                    fill_rule: FillRule::NonZero,
                },
            });
            let shift = bw * 0.55;
            out.push(PaintCommand::StrokePath {
                path: path.transform(&Transform2D::translate(shift, shift)),
                stroke: StrokeStyle {
                    width: bw * 1.4,
                    dash_array: Vec::new(),
                    dash_offset: 0.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                },
                color: tl_col,
            });
            out.push(PaintCommand::StrokePath {
                path: path.transform(&Transform2D::translate(-shift, -shift)),
                stroke: StrokeStyle {
                    width: bw * 1.4,
                    dash_array: Vec::new(),
                    dash_offset: 0.0,
                    cap: LineCap::Round,
                    join: LineJoin::Round,
                    miter_limit: 4.0,
                },
                color: br_col,
            });
            out.push(PaintCommand::Restore);
        }
    }
}

/// Build a smooth **Centripetal Catmull-Rom** (`alpha = 0.5`) cubic Bézier [`VectorPath`]
/// passing cleanly through all `points` without cusps or self-intersection loops.
pub fn build_centripetal_catmull_rom_path(
    points: &[(f64, f64)],
    closed: bool,
    tension: f64,
) -> VectorPath {
    let n = points.len();
    if n == 0 {
        return VectorPath::new();
    }
    if n == 1 {
        let mut p = VectorPath::with_capacity(1);
        p.move_to(points[0].0, points[0].1);
        return p;
    }
    if n == 2 {
        let mut p = VectorPath::with_capacity(2);
        p.move_to(points[0].0, points[0].1)
            .line_to(points[1].0, points[1].1);
        if closed {
            p.close();
        }
        return p;
    }

    let tau = (1.0 - tension.clamp(0.0, 1.0)).max(0.0);
    let seg_count = if closed { n } else { n - 1 };
    let mut path = VectorPath::with_capacity(seg_count + 2);
    path.move_to(points[0].0, points[0].1);

    let dist_alpha = |a: (f64, f64), b: (f64, f64)| -> f64 {
        let d = (b.0 - a.0).hypot(b.1 - a.1);
        // alpha = 0.5 => d^0.5 = sqrt(d)
        d.sqrt().max(1e-4)
    };

    for i in 0..seg_count {
        let p0 = if closed {
            points[(i + n - 1) % n]
        } else if i == 0 {
            // Phantom reflected start point for natural endpoint tangents
            (
                2.0 * points[0].0 - points[1].0,
                2.0 * points[0].1 - points[1].1,
            )
        } else {
            points[i - 1]
        };
        let p1 = points[i];
        let p2 = points[(i + 1) % n];
        let p3 = if closed {
            points[(i + 2) % n]
        } else if i + 2 < n {
            points[i + 2]
        } else {
            (
                2.0 * points[n - 1].0 - points[n - 2].0,
                2.0 * points[n - 1].1 - points[n - 2].1,
            )
        };

        let dt0 = dist_alpha(p0, p1);
        let dt1 = dist_alpha(p1, p2);
        let dt2 = dist_alpha(p2, p3);

        // Centripetal Catmull-Rom tangents at p1 and p2 scaled by `(1 - tension)`.
        let m1x =
            tau * dt1 * ((p1.0 - p0.0) / dt0 - (p2.0 - p0.0) / (dt0 + dt1) + (p2.0 - p1.0) / dt1);
        let m1y =
            tau * dt1 * ((p1.1 - p0.1) / dt0 - (p2.1 - p0.1) / (dt0 + dt1) + (p2.1 - p1.1) / dt1);

        let m2x =
            tau * dt1 * ((p2.0 - p1.0) / dt1 - (p3.0 - p1.0) / (dt1 + dt2) + (p3.0 - p2.0) / dt2);
        let m2y =
            tau * dt1 * ((p2.1 - p1.1) / dt1 - (p3.1 - p1.1) / (dt1 + dt2) + (p3.1 - p2.1) / dt2);

        let c1 = (p1.0 + m1x / 3.0, p1.1 + m1y / 3.0);
        let c2 = (p2.0 - m2x / 3.0, p2.1 - m2y / 3.0);
        path.cubic_to(c1.0, c1.1, c2.0, c2.1, p2.0, p2.1);
    }

    if closed {
        path.close();
    }
    path
}

/// Smooth a [`CurveShape`]'s vertices with Centripetal Catmull-Rom cubic Bezier segments,
/// returning the smoothed [`VectorPath`] and accurate endpoint tangents for arrowheads.
pub fn smooth_curve_shape(
    curve: &CurveShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
    tension: f64,
) -> CurvePathResult {
    if curve.points.is_empty() {
        return (VectorPath::new(), None, None);
    }
    let pts: Vec<(f64, f64)> = curve
        .points
        .iter()
        .map(|&p| map_local_point(p, comp, bounds))
        .collect();
    let path = build_centripetal_catmull_rom_path(&pts, curve.closed, tension);
    let first_tan = if pts.len() >= 2 {
        Some((pts[1], pts[0]))
    } else {
        None
    };
    let last_tan = if pts.len() >= 2 {
        Some((pts[pts.len() - 2], pts[pts.len() - 1]))
    } else {
        None
    };
    (path, first_tan, last_tan)
}

fn rect_contains_pt(r: RectPx, pt: (f64, f64)) -> bool {
    pt.0 > r.x + 1e-4
        && pt.0 < r.x + r.width - 1e-4
        && pt.1 > r.y + 1e-4
        && pt.1 < r.y + r.height - 1e-4
}

fn ortho_segment_hits_rect(a: (f64, f64), b: (f64, f64), r: RectPx) -> bool {
    let eps = 1e-4;
    let rx0 = r.x + eps;
    let ry0 = r.y + eps;
    let rx1 = r.x + r.width - eps;
    let ry1 = r.y + r.height - eps;
    if rx1 <= rx0 || ry1 <= ry0 {
        return false;
    }
    if (a.1 - b.1).abs() <= 1e-4 {
        // Horizontal segment at y = a.1
        let y = a.1;
        if y <= ry0 || y >= ry1 {
            return false;
        }
        let sx0 = a.0.min(b.0);
        let sx1 = a.0.max(b.0);
        sx1 > rx0 && sx0 < rx1
    } else if (a.0 - b.0).abs() <= 1e-4 {
        // Vertical segment at x = a.0
        let x = a.0;
        if x <= rx0 || x >= rx1 {
            return false;
        }
        let sy0 = a.1.min(b.1);
        let sy1 = a.1.max(b.1);
        sy1 > ry0 && sy0 < ry1
    } else {
        // Fallback AABB overlap check
        let sx0 = a.0.min(b.0);
        let sx1 = a.0.max(b.0);
        let sy0 = a.1.min(b.1);
        let sy1 = a.1.max(b.1);
        sx1 > rx0 && sx0 < rx1 && sy1 > ry0 && sy0 < ry1
    }
}

fn polyline_clear_of_obstacles(pts: &[(f64, f64)], obstacles: &[RectPx]) -> bool {
    for win in pts.windows(2) {
        for &obs in obstacles {
            if ortho_segment_hits_rect(win[0], win[1], obs) {
                return false;
            }
        }
    }
    true
}

fn simplify_orthogonal_polyline(pts: Vec<(f64, f64)>) -> Vec<(f64, f64)> {
    let mut out: Vec<(f64, f64)> = Vec::with_capacity(pts.len());
    for pt in pts {
        if let Some(&last) = out.last()
            && (pt.0 - last.0).abs() < 1e-4
            && (pt.1 - last.1).abs() < 1e-4
        {
            continue;
        }
        while out.len() >= 2 {
            let a = out[out.len() - 2];
            let b = out[out.len() - 1];
            let same_x = (a.0 - b.0).abs() < 1e-4 && (b.0 - pt.0).abs() < 1e-4;
            let same_y = (a.1 - b.1).abs() < 1e-4 && (b.1 - pt.1).abs() < 1e-4;
            if same_x || same_y {
                out.pop();
            } else {
                break;
            }
        }
        out.push(pt);
    }
    out
}

/// Route an orthogonal (Manhattan) connector from `start` to `end` avoiding `obstacles`
/// with `clearance_px` padding using a Hanan visibility grid + bend-penalized Dijkstra solver.
pub fn route_orthogonal_connector(
    start: (f64, f64),
    end: (f64, f64),
    obstacles: &[RectPx],
    clearance_px: f64,
) -> Vec<(f64, f64)> {
    let pad = clearance_px.max(2.0);
    let inflated: Vec<RectPx> = obstacles
        .iter()
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .map(|r| RectPx {
            x: r.x - pad,
            y: r.y - pad,
            width: r.width + pad * 2.0,
            height: r.height + pad * 2.0,
        })
        .filter(|r| !rect_contains_pt(*r, start) && !rect_contains_pt(*r, end))
        .collect();

    // Fast path: check direct 1-, 2-, and 3-segment orthogonal candidates first.
    let mid_x = (start.0 + end.0) * 0.5;
    let mid_y = (start.1 + end.1) * 0.5;
    let fast_candidates: [Vec<(f64, f64)>; 4] = [
        vec![start, (mid_x, start.1), (mid_x, end.1), end],
        vec![start, (start.0, mid_y), (end.0, mid_y), end],
        vec![start, (end.0, start.1), end],
        vec![start, (start.0, end.1), end],
    ];
    let mut best_fast: Option<(f64, Vec<(f64, f64)>)> = None;
    for cand in fast_candidates {
        let simp = simplify_orthogonal_polyline(cand);
        if polyline_clear_of_obstacles(&simp, &inflated) {
            let len: f64 = simp
                .windows(2)
                .map(|w| (w[1].0 - w[0].0).abs() + (w[1].1 - w[0].1).abs())
                .sum();
            let bends = simp.len().saturating_sub(2) as f64;
            let score = len + bends * 12.0;
            if best_fast.as_ref().is_none_or(|(s, _)| score < *s) {
                best_fast = Some((score, simp));
            }
        }
    }
    if let Some((_, pts)) = best_fast {
        return pts;
    }

    // Build Hanan visibility grid from start, end, and inflated obstacle boundaries.
    let mut xs = vec![start.0, end.0, mid_x];
    let mut ys = vec![start.1, end.1, mid_y];
    let margin = pad;
    for r in inflated.iter().take(24) {
        xs.push(r.x - margin * 0.25);
        xs.push(r.x + r.width + margin * 0.25);
        ys.push(r.y - margin * 0.25);
        ys.push(r.y + r.height + margin * 0.25);
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    ys.sort_by(|a, b| a.total_cmp(b));
    xs.dedup_by(|a, b| (*a - *b).abs() < 0.25);
    ys.dedup_by(|a, b| (*a - *b).abs() < 0.25);

    let find_idx = |arr: &[f64], v: f64| -> usize {
        arr.iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| ((*a - v).abs()).total_cmp(&((*b - v).abs())))
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
    let sx = find_idx(&xs, start.0);
    let sy = find_idx(&ys, start.1);
    let ex = find_idx(&xs, end.0);
    let ey = find_idx(&ys, end.1);

    let nx = xs.len();
    let ny = ys.len();
    // State = (ix, iy, dir): dir 0 = arrived horizontally, 1 = arrived vertically
    let total_states = nx * ny * 2;
    let state_id = |ix: usize, iy: usize, d: usize| -> usize { (iy * nx + ix) * 2 + d };

    let mut dist = vec![f64::INFINITY; total_states];
    let mut prev: Vec<Option<usize>> = vec![None; total_states];
    let mut visited = vec![false; total_states];

    let s0 = state_id(sx, sy, 0);
    let s1 = state_id(sx, sy, 1);
    dist[s0] = 0.0;
    dist[s1] = 0.0;

    let bend_penalty = 16.0;
    for _ in 0..total_states {
        let mut best_u = None;
        let mut best_d = f64::INFINITY;
        for u in 0..total_states {
            if !visited[u] && dist[u] < best_d {
                best_d = dist[u];
                best_u = Some(u);
            }
        }
        let Some(u) = best_u else {
            break;
        };
        visited[u] = true;
        let d_cur = u % 2;
        let cell = u / 2;
        let ix = cell % nx;
        let iy = cell / nx;
        if ix == ex && iy == ey {
            break;
        }
        let cur_pt = (xs[ix], ys[iy]);

        let neighbors: [(Option<usize>, Option<usize>, usize); 4] = [
            (ix.checked_sub(1), Some(iy), 0),
            ((ix + 1 < nx).then_some(ix + 1), Some(iy), 0),
            (Some(ix), iy.checked_sub(1), 1),
            (Some(ix), (iy + 1 < ny).then_some(iy + 1), 1),
        ];
        for (nix_opt, niy_opt, ndir) in neighbors {
            let (Some(nix), Some(niy)) = (nix_opt, niy_opt) else {
                continue;
            };
            let next_pt = (xs[nix], ys[niy]);
            if inflated
                .iter()
                .any(|r| ortho_segment_hits_rect(cur_pt, next_pt, *r))
            {
                continue;
            }
            let step_len = (next_pt.0 - cur_pt.0).abs() + (next_pt.1 - cur_pt.1).abs();
            let turn = if ndir != d_cur { bend_penalty } else { 0.0 };
            let v = state_id(nix, niy, ndir);
            let cand = best_d + step_len + turn;
            if cand < dist[v] {
                dist[v] = cand;
                prev[v] = Some(u);
            }
        }
    }

    let g0 = state_id(ex, ey, 0);
    let g1 = state_id(ex, ey, 1);
    let goal = if dist[g0] <= dist[g1] { g0 } else { g1 };
    if !dist[goal].is_finite() {
        // Fallback to standard mid-x elbow when completely surrounded
        return simplify_orthogonal_polyline(vec![start, (mid_x, start.1), (mid_x, end.1), end]);
    }

    let mut rev_pts = Vec::new();
    let mut cur = Some(goal);
    while let Some(u) = cur {
        let cell = u / 2;
        let ix = cell % nx;
        let iy = cell / nx;
        rev_pts.push((xs[ix], ys[iy]));
        cur = prev[u];
    }
    rev_pts.reverse();
    if let Some(first) = rev_pts.first_mut() {
        *first = start;
    }
    if let Some(last) = rev_pts.last_mut() {
        *last = end;
    }
    simplify_orthogonal_polyline(rev_pts)
}

/// Render a [`ConnectLineShape`] with obstacle-aware orthogonal routing when `obstacles` is non-empty.
pub fn render_connect_line_shape_with_obstacles(
    conn: &ConnectLineShape,
    comp: &ShapeComponentAttr,
    bounds: RectPx,
    obstacles: &[RectPx],
) -> Vec<PaintCommand> {
    if obstacles.is_empty()
        || !conn.control_points.is_empty()
        || !matches!(
            conn.link_type,
            ConnectLineType::StrokeNoArrow
                | ConnectLineType::StrokeOneWay
                | ConnectLineType::StrokeBoth
        )
    {
        return render_connect_line_shape(conn, comp, bounds);
    }

    let Some((stroke, color, _)) = resolve_shape_stroke(&comp.border_line) else {
        return Vec::new();
    };
    let start = if conn.start != conn.end {
        map_local_point(conn.start, comp, bounds)
    } else {
        (bounds.x, bounds.y)
    };
    let end = if conn.start != conn.end {
        map_local_point(conn.end, comp, bounds)
    } else {
        (bounds.x + bounds.width, bounds.y + bounds.height)
    };

    let default_arrow = ArrowSpec {
        style: ArrowStyle::Arrow,
        size: crate::model::shapes::ArrowSize::MediumMedium,
        filled: true,
    };
    let head_arrow = if comp.border_line.head_arrow.style != ArrowStyle::Normal {
        comp.border_line.head_arrow
    } else if conn.link_type == ConnectLineType::StrokeBoth {
        default_arrow
    } else {
        ArrowSpec::default()
    };
    let tail_arrow = if comp.border_line.tail_arrow.style != ArrowStyle::Normal {
        comp.border_line.tail_arrow
    } else if matches!(
        conn.link_type,
        ConnectLineType::StrokeOneWay | ConnectLineType::StrokeBoth
    ) {
        default_arrow
    } else {
        ArrowSpec::default()
    };

    let head_trim = compute_arrow_trim_px(head_arrow, stroke.width);
    let tail_trim = compute_arrow_trim_px(tail_arrow, stroke.width);
    let mut pts = route_orthogonal_connector(start, end, obstacles, (stroke.width * 3.0).max(6.0));
    if pts.len() < 2 {
        return Vec::new();
    }
    let head_dir = outward_unit_dir(pts[1], pts[0]);
    let tail_dir = outward_unit_dir(pts[pts.len() - 2], pts[pts.len() - 1]);
    trim_polyline_endpoints(&mut pts, head_trim, tail_trim);
    let path = VectorPath::from_polygon(&pts, false);

    let mut out = Vec::new();
    if comp.shadow.shadow_type != ShapeShadowType::None {
        emit_path_shadow(&path, &comp.shadow, &mut out);
    }
    out.push(PaintCommand::StrokePath {
        path,
        stroke: stroke.clone(),
        color,
    });
    if head_arrow.style != ArrowStyle::Normal
        && let Some(dir) = head_dir
    {
        out.extend(build_arrow_commands(
            start,
            dir,
            head_arrow,
            stroke.width,
            color,
        ));
    }
    if tail_arrow.style != ArrowStyle::Normal
        && let Some(dir) = tail_dir
    {
        out.extend(build_arrow_commands(
            end,
            dir,
            tail_arrow,
            stroke.width,
            color,
        ));
    }
    out
}

/// Fill a text-outline (or arbitrary shape-text) clip path with a full gradient, hatch,
/// or image [`PaintBrush`], optionally stroking its outline above the clipped fill.
pub fn render_clipped_text_with_brush(
    text_clip_path: VectorPath,
    fill_brush: PaintBrush,
    outline: Option<(StrokeStyle, PaintColor)>,
) -> Vec<PaintCommand> {
    if text_clip_path.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(5);
    out.push(PaintCommand::Save);
    out.push(PaintCommand::PushClip {
        shape: crate::paint::ClipShape::VectorPath {
            path: text_clip_path.clone(),
            fill_rule: FillRule::NonZero,
        },
    });
    out.push(PaintCommand::FillPath {
        path: text_clip_path.clone(),
        fill_rule: FillRule::NonZero,
        brush: fill_brush,
    });
    out.push(PaintCommand::Restore);
    if let Some((stroke, color)) = outline {
        out.push(PaintCommand::StrokePath {
            path: text_clip_path,
            stroke,
            color,
        });
    }
    out
}

/// Recursively render a [`ContainerShape`] (group), composing container scaling
/// (`cur_size / orig_size`), rotation, flip H/V, and translation, and painting children
/// in deterministic `z_order`.
#[allow(clippy::too_many_arguments)]
pub fn render_container_shape(
    container: &ContainerShape,
    comp: &ShapeComponentAttr,
    common_rot_deg: f64,
    common_flip_h: bool,
    common_flip_v: bool,
    bounds: RectPx,
    depth: usize,
    ctx: &mut ShapeRenderContext<'_>,
) -> (LayerNode, Vec<PaintCommand>) {
    if depth >= MAX_CONTAINER_DEPTH {
        return (
            LayerNode::semantic_group(SemanticRole::Shape, Vec::new()),
            Vec::new(),
        );
    }

    // Stable z-order sort of children
    let mut order: Vec<usize> = (0..container.children.len()).collect();
    order.sort_by_key(|&i| (container.children[i].common.z_order, i));

    let orig_w = comp.original_width.to_px();
    let orig_h = comp.original_height.to_px();
    let sx = if orig_w > 1e-6 && bounds.width > 0.0 {
        bounds.width / orig_w
    } else {
        1.0
    };
    let sy = if orig_h > 1e-6 && bounds.height > 0.0 {
        bounds.height / orig_h
    } else {
        1.0
    };

    // Compose container local-to-parent transform:
    // translate(bounds.x, bounds.y) * scale(sx, sy), preceded by container rotation/flip in parent space.
    let mut group_xform = Transform2D::translate(bounds.x, bounds.y);
    if (sx - 1.0).abs() > 1e-6 || (sy - 1.0).abs() > 1e-6 {
        group_xform = group_xform.compose(&Transform2D::scale(sx, sy));
    }
    if let Some(comp_xform) =
        build_component_transform(comp, common_rot_deg, common_flip_h, common_flip_v, bounds)
    {
        group_xform = comp_xform.compose(&group_xform);
    }

    let mut child_nodes = Vec::with_capacity(order.len());
    let mut child_flat = Vec::new();
    for idx in order {
        let child = &container.children[idx];
        let cx = child.component.offset_x.to_px();
        let cy = child.component.offset_y.to_px();
        let rendered = render_shape_depth(child, cx, cy, depth + 1, ctx);
        child_nodes.push(rendered.node);
        child_flat.extend(rendered.commands);
    }

    let opt_xform = (!group_xform.is_identity()).then_some(group_xform);
    let node = LayerNode::Group {
        transform: opt_xform,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata::with_role(SemanticRole::Shape)),
        children: child_nodes,
    };

    let flat = if let Some(m) = opt_xform {
        let mut wrapped = Vec::with_capacity(child_flat.len() + 3);
        wrapped.push(PaintCommand::Save);
        wrapped.push(PaintCommand::ConcatTransform(m));
        wrapped.extend(child_flat);
        wrapped.push(PaintCommand::Restore);
        wrapped
    } else {
        child_flat
    };

    (node, flat)
}

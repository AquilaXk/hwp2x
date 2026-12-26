use crate::error::{Hwp2xError, Result};
use crate::model::BorderLineKind;
use crate::paint::{HatchStyle, PageLayerTree, PaintOp, PathCmd};
use crate::renderer::font_metrics;
use crate::renderer::layout::RenderProfile;
use crate::units::ColorRef;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Mask, Paint, Path,
    PathBuilder, Pixmap, Point, Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

/// Axis-aligned bounding rectangle in page CSS px used for clip stack intersection and viewport culling.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ViewportRect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl ViewportRect {
    #[inline]
    pub fn from_xywh(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self {
            x0: x,
            y0: y,
            x1: x + w.max(0.0),
            y1: y + h.max(0.0),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    #[inline]
    pub fn intersects(&self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.x0 < other.x1
            && self.x1 > other.x0
            && self.y0 < other.y1
            && self.y1 > other.y0
    }

    #[inline]
    pub fn intersect(&self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }
}

/// Compute a conservative axis-aligned bounding box in CSS px for `op`, or `None` for control ops
/// that must never be culled (`ClipRectPush`, `ClipPop`, `TextStyleHint`, `DebugBox`).
pub(crate) fn op_bounds_px(op: &PaintOp) -> Option<ViewportRect> {
    match op {
        PaintOp::FillRect {
            x,
            y,
            width,
            height,
            ..
        }
        | PaintOp::FillGradient {
            x,
            y,
            width,
            height,
            ..
        }
        | PaintOp::FillHatch {
            x,
            y,
            width,
            height,
            ..
        }
        | PaintOp::DrawImage {
            x,
            y,
            width,
            height,
            ..
        } => Some(ViewportRect::from_xywh(
            *x,
            *y,
            width.max(0.1),
            height.max(0.1),
        )),
        PaintOp::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            width,
            ..
        } => {
            let pad = width.max(1.0);
            Some(ViewportRect {
                x0: x1.min(*x2) - pad,
                y0: y1.min(*y2) - pad,
                x1: x1.max(*x2) + pad,
                y1: y1.max(*y2) + pad,
            })
        }
        PaintOp::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            stroke_width,
            ..
        } => {
            let pad = stroke_width.max(1.0);
            Some(ViewportRect {
                x0: cx - rx - pad,
                y0: cy - ry - pad,
                x1: cx + rx + pad,
                y1: cy + ry + pad,
            })
        }
        PaintOp::FillPath { cmds, .. } => path_cmds_bounds(cmds, 1.0),
        PaintOp::StrokePath { cmds, width, .. } => path_cmds_bounds(cmds, width.max(1.0)),
        PaintOp::TextRun {
            x,
            y,
            font_size_px,
            width_px,
            ..
        } => {
            let fs = font_size_px.max(6.0);
            Some(ViewportRect {
                x0: x - fs * 0.5,
                y0: y - fs * 1.5,
                x1: x + width_px.max(fs) + fs * 0.5,
                y1: y + fs * 0.7,
            })
        }
        PaintOp::RotatedTextRun {
            x,
            y,
            font_size_px,
            width_px,
            ..
        } => {
            // Conservative bounding square around rotation pivot `(x, y)` covering any angle
            let r = width_px.max(font_size_px * 2.0) + font_size_px * 1.5;
            Some(ViewportRect {
                x0: x - r,
                y0: y - r,
                x1: x + r,
                y1: y + r,
            })
        }
        PaintOp::ClipRectPush { .. }
        | PaintOp::ClipPop
        | PaintOp::DebugBox { .. }
        | PaintOp::TextStyleHint { .. } => None,
    }
}

fn path_cmds_bounds(cmds: &[PathCmd], pad: f64) -> Option<ViewportRect> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut push_pt = |px: f64, py: f64| {
        if px < min_x {
            min_x = px;
        }
        if py < min_y {
            min_y = py;
        }
        if px > max_x {
            max_x = px;
        }
        if py > max_y {
            max_y = py;
        }
    };
    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => push_pt(x, y),
            PathCmd::QuadTo { x1, y1, x, y } => {
                push_pt(x1, y1);
                push_pt(x, y);
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                push_pt(x1, y1);
                push_pt(x2, y2);
                push_pt(x, y);
            }
            PathCmd::Close => {}
        }
    }
    if min_x.is_finite() {
        Some(ViewportRect {
            x0: min_x - pad,
            y0: min_y - pad,
            x1: max_x + pad,
            y1: max_y + pad,
        })
    } else {
        Some(ViewportRect {
            x0: 0.0,
            y0: 0.0,
            x1: 0.0,
            y1: 0.0,
        })
    }
}

/// Returns `true` if `op` intersects `viewport` (or is a non-cullable control op).
#[inline]
pub(crate) fn op_intersects_viewport(op: &PaintOp, viewport: ViewportRect) -> bool {
    match op_bounds_px(op) {
        Some(b) => viewport.intersects(b),
        None => true,
    }
}

fn build_rect_mask(
    pixmap_w: u32,
    pixmap_h: u32,
    rect: ViewportRect,
    transform: Transform,
) -> Option<Mask> {
    if rect.is_empty() {
        return Mask::new(pixmap_w, pixmap_h);
    }
    let mut mask = Mask::new(pixmap_w, pixmap_h)?;
    if let Some(sk_rect) = Rect::from_ltrb(
        rect.x0 as f32,
        rect.y0 as f32,
        rect.x1 as f32,
        rect.y1 as f32,
    ) {
        let path = PathBuilder::from_rect(sk_rect);
        mask.fill_path(&path, FillRule::Winding, false, transform);
    }
    Some(mask)
}

/// Render a `PageLayerTree` directly to an anti-aliased RGBA PNG byte vector using pure-Rust `tiny-skia` (`Screen` profile).
pub fn render_page_png(tree: &PageLayerTree, dpi: f32) -> Result<Vec<u8>> {
    render_page_png_with_profile(tree, dpi, RenderProfile::Screen)
}

/// Render a `PageLayerTree` to RGBA PNG under an explicit `RenderProfile` (`Screen` vs `Print`).
pub fn render_page_png_with_profile(
    tree: &PageLayerTree,
    dpi: f32,
    profile: RenderProfile,
) -> Result<Vec<u8>> {
    let scale = (dpi / 96.0).clamp(0.5, 4.0);
    let w = ((tree.width_px as f32) * scale).ceil().max(1.0) as u32;
    let h = ((tree.height_px as f32) * scale).ceil().max(1.0) as u32;

    let mut pixmap = Pixmap::new(w, h)
        .ok_or_else(|| Hwp2xError::Command(format!("Failed to allocate {w}x{h} PNG pixmap")))?;
    pixmap.fill(Color::WHITE);

    let transform = Transform::from_scale(scale, scale);
    let canvas_rect = ViewportRect::from_xywh(0.0, 0.0, tree.width_px, tree.height_px);

    for layer in &tree.layers {
        let mut pending_hint: Option<(u16, i16, bool)> = None;
        let mut clip_stack: Vec<ViewportRect> = Vec::new();
        let mut active_viewport = canvas_rect;
        let mut active_mask: Option<Mask> = None;

        for op in &layer.ops {
            if let PaintOp::TextStyleHint {
                ratio_percent,
                spacing_percent,
                screen_only,
            } = op
            {
                pending_hint = Some((*ratio_percent, *spacing_percent, *screen_only));
                continue;
            }
            let (ratio_pct, spacing_pct, screen_only) =
                pending_hint.take().unwrap_or((100, 0, false));
            if screen_only && profile == RenderProfile::Print {
                continue;
            }

            match op {
                PaintOp::ClipRectPush {
                    x,
                    y,
                    width,
                    height,
                } => {
                    let next =
                        active_viewport.intersect(ViewportRect::from_xywh(*x, *y, *width, *height));
                    clip_stack.push(next);
                    active_viewport = next;
                    active_mask = build_rect_mask(w, h, active_viewport, transform);
                    continue;
                }
                PaintOp::ClipPop => {
                    clip_stack.pop();
                    active_viewport = clip_stack.last().copied().unwrap_or(canvas_rect);
                    active_mask = if clip_stack.is_empty() {
                        None
                    } else {
                        build_rect_mask(w, h, active_viewport, transform)
                    };
                    continue;
                }
                _ => {}
            }

            // Viewport bounds culling: skip off-canvas / off-clip ops before path or glyph allocation!
            if !op_intersects_viewport(op, active_viewport) {
                continue;
            }

            rasterize_op(
                &mut pixmap,
                op,
                transform,
                active_viewport,
                active_mask.as_ref(),
                ratio_pct,
                spacing_pct,
            );
        }
    }

    pixmap
        .encode_png()
        .map_err(|e| Hwp2xError::Command(format!("PNG encoding failed: {e}")))
}

fn to_skia_color(c: ColorRef) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, 255)
}

fn build_skia_path(cmds: &[PathCmd]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } => pb.move_to(x as f32, y as f32),
            PathCmd::LineTo { x, y } => pb.line_to(x as f32, y as f32),
            PathCmd::QuadTo { x1, y1, x, y } => {
                pb.quad_to(x1 as f32, y1 as f32, x as f32, y as f32)
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => pb.cubic_to(
                x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
            ),
            PathCmd::Close => pb.close(),
        }
    }
    pb.finish()
}

#[allow(clippy::too_many_arguments)]
fn rasterize_op(
    pixmap: &mut Pixmap,
    op: &PaintOp,
    transform: Transform,
    active_viewport: ViewportRect,
    clip_mask: Option<&Mask>,
    ratio_pct: u16,
    spacing_pct: i16,
) {
    match op {
        PaintOp::FillRect {
            x,
            y,
            width,
            height,
            color,
        } => {
            if let Some(rect) = Rect::from_xywh(
                *x as f32,
                *y as f32,
                (*width as f32).max(0.1),
                (*height as f32).max(0.1),
            ) {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(*color));
                paint.anti_alias = true;
                pixmap.fill_rect(rect, &paint, transform, clip_mask);
            }
        }
        PaintOp::FillGradient {
            x,
            y,
            width,
            height,
            angle_deg,
            stops,
        } => {
            if stops.is_empty() {
                return;
            }
            let Some(rect) = Rect::from_xywh(
                *x as f32,
                *y as f32,
                (*width as f32).max(0.1),
                (*height as f32).max(0.1),
            ) else {
                return;
            };
            let cx = x + width * 0.5;
            let cy = y + height * 0.5;
            let rad = angle_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            let half_len = (0.5 * (width * cos_a.abs() + height * sin_a.abs())).max(0.5);
            let start = Point::from_xy(
                (cx - cos_a * half_len) as f32,
                (cy - sin_a * half_len) as f32,
            );
            let end = Point::from_xy(
                (cx + cos_a * half_len) as f32,
                (cy + sin_a * half_len) as f32,
            );

            let mut sorted_stops = stops.clone();
            sorted_stops.sort_by(|a, b| a.0.total_cmp(&b.0));
            let skia_stops: Vec<GradientStop> = sorted_stops
                .into_iter()
                .map(|(pos, col)| GradientStop::new(pos.clamp(0.0, 1.0) as f32, to_skia_color(col)))
                .collect();

            if let Some(shader) = LinearGradient::new(
                start,
                end,
                skia_stops,
                SpreadMode::Pad,
                Transform::identity(),
            ) {
                let paint = Paint {
                    shader,
                    anti_alias: true,
                    ..Paint::default()
                };
                pixmap.fill_rect(rect, &paint, transform, clip_mask);
            }
        }
        PaintOp::FillHatch {
            x,
            y,
            width,
            height,
            style,
            fg,
            bg,
        } => {
            let Some(rect) = Rect::from_xywh(
                *x as f32,
                *y as f32,
                (*width as f32).max(0.1),
                (*height as f32).max(0.1),
            ) else {
                return;
            };
            if let Some(bg_col) = bg {
                let mut p = Paint::default();
                p.set_color(to_skia_color(*bg_col));
                p.anti_alias = true;
                pixmap.fill_rect(rect, &p, transform, clip_mask);
            }

            let hatch_clip =
                active_viewport.intersect(ViewportRect::from_xywh(*x, *y, *width, *height));
            let local_mask =
                build_rect_mask(pixmap.width(), pixmap.height(), hatch_clip, transform);
            let step = 6.0f64;
            let mut pb = PathBuilder::new();
            let add_horiz = |pb: &mut PathBuilder| {
                let mut yy = y + step * 0.5;
                while yy < y + height {
                    pb.move_to(*x as f32, yy as f32);
                    pb.line_to((x + width) as f32, yy as f32);
                    yy += step;
                }
            };
            let add_vert = |pb: &mut PathBuilder| {
                let mut xx = x + step * 0.5;
                while xx < x + width {
                    pb.move_to(xx as f32, *y as f32);
                    pb.line_to(xx as f32, (y + height) as f32);
                    xx += step;
                }
            };
            // Hancom convention: Slash = ＼ (slope +1 in Y-down), BackSlash = ／ (slope -1 in Y-down)
            let add_slash = |pb: &mut PathBuilder| {
                let mut d = -height;
                while d < width + height {
                    pb.move_to((x + d) as f32, *y as f32);
                    pb.line_to((x + d + height) as f32, (y + height) as f32);
                    d += step;
                }
            };
            let add_backslash = |pb: &mut PathBuilder| {
                let mut d = 0.0;
                while d < width + height {
                    pb.move_to((x + d) as f32, *y as f32);
                    pb.line_to((x + d - height) as f32, (y + height) as f32);
                    d += step;
                }
            };

            match style {
                HatchStyle::Horizontal => add_horiz(&mut pb),
                HatchStyle::Vertical => add_vert(&mut pb),
                HatchStyle::Slash => add_slash(&mut pb),
                HatchStyle::BackSlash => add_backslash(&mut pb),
                HatchStyle::Cross => {
                    add_horiz(&mut pb);
                    add_vert(&mut pb);
                }
                HatchStyle::CrossDiagonal => {
                    add_slash(&mut pb);
                    add_backslash(&mut pb);
                }
            }

            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(*fg));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: 0.8,
                    ..Stroke::default()
                };
                pixmap.stroke_path(
                    &path,
                    &paint,
                    &stroke,
                    transform,
                    local_mask.as_ref().or(clip_mask),
                );
            }
        }
        PaintOp::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
            style,
        } => {
            // Snap axis-aligned hairlines (<= 1 dev px) onto integer pixel centers at 1.0 dev px
            // width so thin table borders render as crisp 1px lines matching PDF §6.5.2 / Poppler
            // instead of 2-pixel blurred gray anti-aliased bands.
            let scale_x = f64::from(transform.sx).abs().max(1e-6);
            let scale_y = f64::from(transform.sy).abs().max(1e-6);
            let is_axis_aligned_tf = transform.kx.abs() < 1e-6 && transform.ky.abs() < 1e-6;
            let is_horiz = (y1 - y2).abs() < 1e-4;
            let is_vert = (x1 - x2).abs() < 1e-4;
            let (sx1, sy1, sx2, sy2, eff_width) =
                if is_axis_aligned_tf && (is_horiz || is_vert) && *width * scale_x <= 1.0 {
                    if is_horiz {
                        let dev_y = (*y1 * scale_y + 0.2).floor() + 0.5;
                        let snap_y = dev_y / scale_y;
                        (*x1, snap_y, *x2, snap_y, 1.0 / scale_y)
                    } else {
                        let dev_x = (*x1 * scale_x + 0.2).floor() + 0.5;
                        let snap_x = dev_x / scale_x;
                        (snap_x, *y1, snap_x, *y2, 1.0 / scale_x)
                    }
                } else {
                    (*x1, *y1, *x2, *y2, width.max(0.5))
                };

            let mut pb = PathBuilder::new();
            pb.move_to(sx1 as f32, sy1 as f32);
            pb.line_to(sx2 as f32, sy2 as f32);
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(*color));
                paint.anti_alias = true;
                let mut stroke = Stroke {
                    width: eff_width as f32,
                    line_cap: LineCap::Butt,
                    line_join: LineJoin::Miter,
                    ..Stroke::default()
                };
                stroke.dash = match style {
                    BorderLineKind::Dash | BorderLineKind::LongDash => {
                        StrokeDash::new(vec![5.0, 3.0], 0.0)
                    }
                    BorderLineKind::Dot | BorderLineKind::CircleDot => {
                        StrokeDash::new(vec![1.5, 2.5], 0.0)
                    }
                    BorderLineKind::DashDot => StrokeDash::new(vec![6.0, 2.0, 1.5, 2.0], 0.0),
                    BorderLineKind::DashDotDot => {
                        StrokeDash::new(vec![6.0, 2.0, 1.5, 2.0, 1.5, 2.0], 0.0)
                    }
                    _ => None,
                };
                pixmap.stroke_path(&path, &paint, &stroke, transform, clip_mask);
            }
        }
        PaintOp::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
            stroke_width,
        } => {
            if let Some(rect) = Rect::from_xywh(
                (*cx - *rx) as f32,
                (*cy - *ry) as f32,
                (*rx * 2.0) as f32,
                (*ry * 2.0) as f32,
            ) && let Some(path) = PathBuilder::from_oval(rect)
            {
                if let Some(fc) = fill {
                    let mut p = Paint::default();
                    p.set_color(to_skia_color(*fc));
                    p.anti_alias = true;
                    pixmap.fill_path(&path, &p, FillRule::Winding, transform, clip_mask);
                }
                if let Some(sc) = stroke {
                    let mut p = Paint::default();
                    p.set_color(to_skia_color(*sc));
                    p.anti_alias = true;
                    let st = Stroke {
                        width: (*stroke_width as f32).max(0.5),
                        ..Stroke::default()
                    };
                    pixmap.stroke_path(&path, &p, &st, transform, clip_mask);
                }
            }
        }
        PaintOp::FillPath { cmds, color } => {
            if let Some(path) = build_skia_path(cmds) {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(*color));
                paint.anti_alias = true;
                pixmap.fill_path(&path, &paint, FillRule::Winding, transform, clip_mask);
            }
        }
        PaintOp::StrokePath { cmds, width, color } => {
            let scale_x = f64::from(transform.sx).abs().max(1e-6);
            let scale_y = f64::from(transform.sy).abs().max(1e-6);
            let is_axis_aligned_tf = transform.kx.abs() < 1e-6 && transform.ky.abs() < 1e-6;
            let is_rectilinear_hairline = is_axis_aligned_tf
                && *width * scale_x <= 1.0
                && !cmds.is_empty()
                && cmds.iter().all(|c| {
                    matches!(
                        c,
                        PathCmd::MoveTo { .. } | PathCmd::LineTo { .. } | PathCmd::Close
                    )
                });
            let (path_opt, eff_width) = if is_rectilinear_hairline {
                let mut pb = PathBuilder::new();
                for cmd in cmds {
                    match *cmd {
                        PathCmd::MoveTo { x, y } => {
                            let sx = ((x * scale_x + 0.2).floor() + 0.5) / scale_x;
                            let sy = ((y * scale_y + 0.2).floor() + 0.5) / scale_y;
                            pb.move_to(sx as f32, sy as f32);
                        }
                        PathCmd::LineTo { x, y } => {
                            let sx = ((x * scale_x + 0.2).floor() + 0.5) / scale_x;
                            let sy = ((y * scale_y + 0.2).floor() + 0.5) / scale_y;
                            pb.line_to(sx as f32, sy as f32);
                        }
                        PathCmd::Close => pb.close(),
                        _ => {}
                    }
                }
                (pb.finish(), (1.0 / scale_x.min(scale_y)) as f32)
            } else {
                (build_skia_path(cmds), (*width as f32).max(0.5))
            };
            if let Some(path) = path_opt {
                let mut paint = Paint::default();
                paint.set_color(to_skia_color(*color));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: eff_width,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, transform, clip_mask);
            }
        }
        PaintOp::TextRun {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            underline,
            strikeout,
            color,
            width_px,
        } => {
            rasterize_text_run(
                pixmap,
                *x,
                *y,
                text,
                font_family,
                *font_size_px,
                *bold,
                *italic,
                *underline,
                *strikeout,
                *color,
                *width_px,
                transform,
                active_viewport,
                clip_mask,
                ratio_pct,
                spacing_pct,
            );
        }
        PaintOp::RotatedTextRun {
            x,
            y,
            text,
            font_family,
            font_size_px,
            bold,
            italic,
            underline,
            strikeout,
            color,
            width_px,
            angle_deg,
        } => {
            let rot_tf = transform
                .pre_translate(*x as f32, *y as f32)
                .pre_rotate(*angle_deg as f32)
                .pre_translate(-(*x as f32), -(*y as f32));
            rasterize_text_run(
                pixmap,
                *x,
                *y,
                text,
                font_family,
                *font_size_px,
                *bold,
                *italic,
                *underline,
                *strikeout,
                *color,
                *width_px,
                rot_tf,
                active_viewport,
                clip_mask,
                ratio_pct,
                spacing_pct,
            );
        }
        PaintOp::DrawImage {
            x,
            y,
            width,
            height,
            data_base64,
            ..
        } => {
            use base64::Engine;
            if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_base64)
                && let Some(img) = decode_pixmap_any(&raw)
            {
                let sx = (*width as f32) / (img.width().max(1) as f32);
                let sy = (*height as f32) / (img.height().max(1) as f32);
                let img_tf = transform
                    .pre_translate(*x as f32, *y as f32)
                    .pre_scale(sx, sy);
                pixmap.draw_pixmap(
                    0,
                    0,
                    img.as_ref(),
                    &tiny_skia::PixmapPaint::default(),
                    img_tf,
                    clip_mask,
                );
            }
        }
        PaintOp::ClipRectPush { .. }
        | PaintOp::ClipPop
        | PaintOp::DebugBox { .. }
        | PaintOp::TextStyleHint { .. } => {}
    }
}

/// Decode embedded raster bytes (PNG fast-path, plus pure-Rust JPEG/BMP/GIF/TIFF/ICO fallback)
/// into a premultiplied RGBA8 `tiny_skia::Pixmap`.
fn decode_pixmap_any(bytes: &[u8]) -> Option<Pixmap> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        && let Ok(pm) = Pixmap::decode_png(bytes)
    {
        return Some(pm);
    }
    let decoded = crate::paint::raster_pro::decoders::decode_image_rgba(bytes).ok()?;
    let size = tiny_skia::IntSize::from_wh(decoded.width, decoded.height)?;
    let expected_len = (decoded.width as usize)
        .checked_mul(decoded.height as usize)?
        .checked_mul(4)?;
    if decoded.data.len() != expected_len {
        return None;
    }
    let mut premul = decoded.data;
    for px in premul.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let af = u16::from(a);
            px[0] = ((u16::from(px[0]) * af + 127) / 255) as u8;
            px[1] = ((u16::from(px[1]) * af + 127) / 255) as u8;
            px[2] = ((u16::from(px[2]) * af + 127) / 255) as u8;
        }
    }
    Pixmap::from_vec(premul, size)
}

#[allow(clippy::too_many_arguments)]
fn rasterize_text_run(
    pixmap: &mut Pixmap,
    x: f64,
    y: f64,
    text: &str,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    color: ColorRef,
    width_px: f64,
    transform: Transform,
    active_viewport: ViewportRect,
    clip_mask: Option<&Mask>,
    ratio_pct: u16,
    spacing_pct: i16,
) {
    let (cmds, _) = font_metrics::outline_text_run_with_font(
        text,
        x,
        y,
        font_family,
        font_size_px,
        bold,
        italic,
        ratio_pct,
        spacing_pct,
    );
    if let Some(path) = build_skia_path(&cmds) {
        let mut paint = Paint::default();
        paint.set_color(to_skia_color(color));
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, transform, clip_mask);
    }
    if underline {
        rasterize_op(
            pixmap,
            &PaintOp::StrokeLine {
                x1: x,
                y1: y + 2.0,
                x2: x + width_px,
                y2: y + 2.0,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            },
            transform,
            active_viewport,
            clip_mask,
            100,
            0,
        );
    }
    if strikeout {
        rasterize_op(
            pixmap,
            &PaintOp::StrokeLine {
                x1: x,
                y1: y - font_size_px * 0.35,
                x2: x + width_px,
                y2: y - font_size_px * 0.35,
                width: 0.9,
                color,
                style: BorderLineKind::Solid,
            },
            transform,
            active_viewport,
            clip_mask,
            100,
            0,
        );
    }
}

// ============================================================================
// Paint IR v2 Pure-Rust `tiny-skia` PNG Backend
// ============================================================================

use crate::paint::{
    BackendCapabilities, BlendMode as PaintBlendMode, BorderLineStyle, ClipShape, EmbossMode,
    FillRule as PaintFillRule, GradientStop as PaintGradientStop, ImageEffectKind, ImageEffectSpec,
    ImageFillMode, ImageResourceId, LayerNode, LineCap as PaintLineCap, LineJoin as PaintLineJoin,
    PaintBrush, PaintColor, PaintCommand, PaintDocument, PaintPage, PaintPlane, PathVerb,
    RenderProfile as PaintProfile, ResourceArena, SceneLayerTree, SpreadMode as PaintSpreadMode,
    StrikeoutStyle, StrokeGeometry, StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations,
    TextOutlineStyle, TextShadowKind, Transform2D, UnderlinePosition, UnderlineStyle, VectorPath,
    sample_gradient_stops,
};
use crate::units::RectPx;

/// Maximum permitted raster canvas area (64 million pixels) to prevent OOM / decompression bombs.
pub const MAX_PNG_PIXELS: u64 = 64_000_000;

/// Maximum cumulative offscreen/scratch pixmap & mask pixel allocations per page render.
pub const MAX_PNG_SCRATCH_PIXELS: u64 = 128_000_000;

/// Maximum offscreen isolation-group nesting depth to bound memory usage.
const MAX_ISOLATION_DEPTH: usize = 8;

/// Telemetry counters returned by [`render_scene_tree_to_png_with_stats`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PngRenderStats {
    /// Number of axis-aligned `ClipRect` pushes handled by the zero-alloc scissor fast path.
    pub scissor_clips: usize,
    /// Number of full-canvas `tiny_skia::Mask` allocations performed (non-rect/rotated clips only).
    pub mask_allocations: usize,
    /// Number of images downsampled through the 2×2 box/mipmap pyramid before blitting.
    pub mipmap_downsamples: usize,
    /// Number of procedural Conical/Square gradient pixel shaders evaluated.
    pub procedural_gradients: usize,
    /// Number of 2× supersampled anti-aliased hatch tiles generated.
    pub supersampled_hatches: usize,
    /// Cumulative scratch pixels allocated across masks, offscreen layers, gradients, tiles, and mipmaps.
    pub scratch_pixels_allocated: u64,
}

/// Declare the canonical [`BackendCapabilities`] of the pure-Rust `tiny-skia` PNG backend.
pub fn png_capabilities() -> BackendCapabilities {
    BackendCapabilities::png_tiny_skia()
}

/// Render a single Paint IR v2 [`PaintPage`] to an anti-aliased RGBA PNG byte vector at `dpi`.
pub fn render_paint_page_to_png(
    page: &PaintPage,
    arena: &ResourceArena,
    dpi: f32,
) -> Result<Vec<u8>> {
    render_paint_page_to_png_with_options(page, arena, dpi, MAX_PNG_PIXELS)
}

/// Render a single Paint IR v2 [`PaintPage`] to RGBA PNG with an explicit pixel-budget cap.
pub fn render_paint_page_to_png_with_options(
    page: &PaintPage,
    arena: &ResourceArena,
    dpi: f32,
    max_pixels: u64,
) -> Result<Vec<u8>> {
    render_scene_tree_to_png(&page.tree, arena, dpi, max_pixels)
}

/// Render all pages of a [`PaintDocument`] to RGBA PNG byte vectors.
pub fn render_paint_document_to_pngs(doc: &PaintDocument, dpi: f32) -> Result<Vec<Vec<u8>>> {
    doc.pages
        .iter()
        .map(|page| render_paint_page_to_png(page, &doc.resources, dpi))
        .collect()
}

/// Render a Paint IR v2 [`SceneLayerTree`] to RGBA PNG bytes with strict pixel-budget guards.
pub fn render_scene_tree_to_png(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    dpi: f32,
    max_pixels: u64,
) -> Result<Vec<u8>> {
    let (bytes, _stats) = render_scene_tree_to_png_with_stats(tree, arena, dpi, max_pixels)?;
    Ok(bytes)
}

/// Render a Paint IR v2 [`SceneLayerTree`] to RGBA PNG bytes and return rasterization telemetry.
pub fn render_scene_tree_to_png_with_stats(
    tree: &SceneLayerTree,
    arena: &ResourceArena,
    dpi: f32,
    max_pixels: u64,
) -> Result<(Vec<u8>, PngRenderStats)> {
    if !dpi.is_finite() || dpi <= 0.0 {
        return Err(Hwp2xError::Command(format!("Invalid PNG DPI: {dpi}")));
    }
    if !tree.width_px.is_finite()
        || !tree.height_px.is_finite()
        || tree.width_px <= 0.0
        || tree.height_px <= 0.0
    {
        return Err(Hwp2xError::Command(format!(
            "Invalid page dimensions: {}x{}",
            tree.width_px, tree.height_px
        )));
    }
    let clamped_dpi = dpi.clamp(12.0, 1200.0);
    let scale = clamped_dpi / 96.0;
    let w_f = (tree.width_px * f64::from(scale)).ceil().max(1.0);
    let h_f = (tree.height_px * f64::from(scale)).ceil().max(1.0);
    if w_f > (u32::MAX as f64) || h_f > (u32::MAX as f64) {
        return Err(Hwp2xError::Command(
            "PNG pixel dimensions overflow u32".into(),
        ));
    }
    let w = w_f as u32;
    let h = h_f as u32;
    let pixel_count = u64::from(w).saturating_mul(u64::from(h));
    if pixel_count > max_pixels {
        return Err(Hwp2xError::Command(format!(
            "PNG pixel budget exceeded: {w}x{h} ({pixel_count} px) > max {max_pixels} px"
        )));
    }

    let mut pixmap = Pixmap::new(w, h)
        .ok_or_else(|| Hwp2xError::Command(format!("Failed to allocate {w}x{h} PNG pixmap")))?;
    pixmap.fill(Color::WHITE);

    let scratch_budget = MAX_PNG_SCRATCH_PIXELS.min(max_pixels.saturating_mul(4).max(1_048_576));
    let mut ctx = PngV2Context {
        arena,
        profile: tree.profile,
        dpi_scale: f64::from(scale),
        page_w: tree.width_px,
        page_h: tree.height_px,
        pixmap_w: w,
        pixmap_h: h,
        origin_offset_dev: (0, 0),
        ctm: Transform2D::identity(),
        ctm_stack: Vec::new(),
        clip_stack: Vec::new(),
        opacity_stack: Vec::new(),
        active_opacity: 1.0,
        active_blend: tiny_skia::BlendMode::SourceOver,
        isolation_depth: 0,
        scratch_pixel_budget: scratch_budget,
        stats: PngRenderStats::default(),
    };

    for plane in PaintPlane::ALL {
        if let Some(layer) = tree.plane(plane) {
            ctx.render_nodes_sorted(&mut pixmap, &layer.nodes);
        }
    }

    let encoded = pixmap
        .encode_png()
        .map_err(|e| Hwp2xError::Command(format!("PNG encoding failed: {e}")))?;
    Ok((encoded, ctx.stats))
}

/// Integer device-pixel scissor rectangle `[x0..x1) × [y0..y1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScissorRect {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

impl ScissorRect {
    #[inline]
    pub fn full(w: u32, h: u32) -> Self {
        Self {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.x1.saturating_sub(self.x0)
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.y1.saturating_sub(self.y0)
    }

    #[inline]
    pub fn is_full(&self, w: u32, h: u32) -> bool {
        self.x0 == 0 && self.y0 == 0 && self.x1 == w && self.y1 == h
    }

    #[inline]
    pub fn intersect(&self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    #[inline]
    pub fn contains_dev_rect(&self, r: (f64, f64, f64, f64)) -> bool {
        r.0 >= f64::from(self.x0)
            && r.1 >= f64::from(self.y0)
            && r.2 <= f64::from(self.x1)
            && r.3 <= f64::from(self.y1)
    }

    #[inline]
    pub fn intersects_dev_rect(&self, r: (f64, f64, f64, f64)) -> bool {
        !self.is_empty()
            && r.2 > f64::from(self.x0)
            && r.0 < f64::from(self.x1)
            && r.3 > f64::from(self.y0)
            && r.1 < f64::from(self.y1)
    }
}

struct ClipEntry {
    /// Zero-allocation axis-aligned device-pixel scissor intersection.
    scissor: ScissorRect,
    /// Lazily allocated ONLY for non-rectangular, rounded, or rotated clip paths.
    mask: Option<Mask>,
    /// Conservative bounding box in CSS page coordinates for viewport culling.
    bounds_css: ViewportRect,
}

struct PngV2Context<'a> {
    arena: &'a ResourceArena,
    profile: PaintProfile,
    dpi_scale: f64,
    page_w: f64,
    page_h: f64,
    pixmap_w: u32,
    pixmap_h: u32,
    /// Device-pixel origin offset when drawing into a tight sub-pixmap (scissor or isolation layer).
    origin_offset_dev: (i32, i32),
    ctm: Transform2D,
    ctm_stack: Vec<Transform2D>,
    clip_stack: Vec<ClipEntry>,
    opacity_stack: Vec<(f32, tiny_skia::BlendMode)>,
    active_opacity: f32,
    active_blend: tiny_skia::BlendMode,
    isolation_depth: usize,
    scratch_pixel_budget: u64,
    stats: PngRenderStats,
}

impl<'a> PngV2Context<'a> {
    #[inline]
    fn ctm_is_axis_aligned(&self) -> bool {
        self.ctm.b.abs() <= 1e-9 && self.ctm.c.abs() <= 1e-9
    }

    fn skia_transform(&self) -> Transform {
        let s = self.dpi_scale as f32;
        let base = Transform::from_scale(s, s).pre_concat(transform2d_to_skia(&self.ctm));
        if self.origin_offset_dev != (0, 0) {
            base.post_translate(
                -(self.origin_offset_dev.0 as f32),
                -(self.origin_offset_dev.1 as f32),
            )
        } else {
            base
        }
    }

    #[inline]
    fn active_scissor(&self) -> ScissorRect {
        self.clip_stack
            .last()
            .map(|c| c.scissor)
            .unwrap_or_else(|| ScissorRect::full(self.pixmap_w, self.pixmap_h))
    }

    fn active_mask(&self) -> Option<&Mask> {
        if self.origin_offset_dev != (0, 0) {
            return None;
        }
        self.clip_stack.iter().rev().find_map(|c| c.mask.as_ref())
    }

    fn active_viewport_css(&self) -> ViewportRect {
        self.clip_stack
            .last()
            .map(|c| c.bounds_css)
            .unwrap_or_else(|| ViewportRect::from_xywh(0.0, 0.0, self.page_w, self.page_h))
    }

    fn try_alloc_pixmap(&mut self, w: u32, h: u32) -> Option<Pixmap> {
        if w == 0 || h == 0 {
            return None;
        }
        let pixels = u64::from(w).saturating_mul(u64::from(h));
        if self.stats.scratch_pixels_allocated.saturating_add(pixels) > self.scratch_pixel_budget {
            return None;
        }
        let pm = Pixmap::new(w, h)?;
        self.stats.scratch_pixels_allocated =
            self.stats.scratch_pixels_allocated.saturating_add(pixels);
        Some(pm)
    }

    fn try_alloc_mask(&mut self, w: u32, h: u32) -> Option<Mask> {
        if w == 0 || h == 0 {
            return None;
        }
        let pixels = u64::from(w).saturating_mul(u64::from(h));
        if self.stats.scratch_pixels_allocated.saturating_add(pixels) > self.scratch_pixel_budget {
            return None;
        }
        let mask = Mask::new(w, h)?;
        self.stats.mask_allocations += 1;
        self.stats.scratch_pixels_allocated =
            self.stats.scratch_pixels_allocated.saturating_add(pixels);
        Some(mask)
    }

    fn dev_aabb_for_local_rect(&self, local_rect: RectPx, pad_dev: f64) -> (f64, f64, f64, f64) {
        let tr = self.ctm.transform_rect(local_rect);
        let x0 = tr.x * self.dpi_scale - pad_dev;
        let y0 = tr.y * self.dpi_scale - pad_dev;
        let x1 = (tr.x + tr.width) * self.dpi_scale + pad_dev;
        let y1 = (tr.y + tr.height) * self.dpi_scale + pad_dev;
        (x0, y0, x1, y1)
    }

    fn rect_intersects_viewport(&self, local_rect: RectPx) -> bool {
        let scissor = self.active_scissor();
        if scissor.is_empty() {
            return false;
        }
        let transformed = self.ctm.transform_rect(local_rect);
        let vr = ViewportRect::from_xywh(
            transformed.x,
            transformed.y,
            transformed.width.max(0.5),
            transformed.height.max(0.5),
        );
        self.active_viewport_css().intersects(vr)
    }

    fn push_clip(&mut self, shape: &ClipShape) {
        let parent_scissor = self.active_scissor();
        let parent_vp = self.active_viewport_css();

        // Zero-allocation scissor fast path for axis-aligned `ClipShape::Rect`!
        if let ClipShape::Rect(r) = shape
            && self.ctm_is_axis_aligned()
        {
            let tr = self.ctm.transform_rect(*r);
            let x0 = ((tr.x * self.dpi_scale).floor().max(0.0) as u32).min(self.pixmap_w);
            let y0 = ((tr.y * self.dpi_scale).floor().max(0.0) as u32).min(self.pixmap_h);
            let x1 =
                (((tr.x + tr.width) * self.dpi_scale).ceil().max(0.0) as u32).min(self.pixmap_w);
            let y1 =
                (((tr.y + tr.height) * self.dpi_scale).ceil().max(0.0) as u32).min(self.pixmap_h);
            let next_scissor = parent_scissor.intersect(ScissorRect { x0, y0, x1, y1 });
            let next_vp = parent_vp.intersect(ViewportRect::from_xywh(
                tr.x,
                tr.y,
                tr.width.max(0.0),
                tr.height.max(0.0),
            ));
            self.stats.scissor_clips += 1;
            self.clip_stack.push(ClipEntry {
                scissor: next_scissor,
                mask: None,
                bounds_css: next_vp,
            });
            return;
        }

        let Some(mut next_mask) = self.try_alloc_mask(self.pixmap_w, self.pixmap_h) else {
            // Budget exhausted: still narrow scissor to the clip's bounding box safely.
            let local_bb = shape.bounding_box().unwrap_or(RectPx {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            });
            let tr = self.ctm.transform_rect(local_bb);
            let next_vp = parent_vp.intersect(ViewportRect::from_xywh(
                tr.x,
                tr.y,
                tr.width.max(0.0),
                tr.height.max(0.0),
            ));
            self.clip_stack.push(ClipEntry {
                scissor: parent_scissor,
                mask: None,
                bounds_css: next_vp,
            });
            return;
        };

        let s = self.dpi_scale as f32;
        let sk_tf = Transform::from_scale(s, s).pre_concat(transform2d_to_skia(&self.ctm));
        let (fill_rule, maybe_path) = match shape {
            ClipShape::Rect(_) | ClipShape::RoundedRect { .. } => {
                let vp = shape.to_vector_path();
                (FillRule::Winding, build_skia_vector_path(&vp))
            }
            ClipShape::VectorPath { path, fill_rule } => (
                paint_fill_rule_to_skia(*fill_rule),
                build_skia_vector_path(path),
            ),
        };

        if let Some(path) = maybe_path {
            next_mask.fill_path(&path, fill_rule, true, sk_tf);
        }

        // Intersect with any parent clip mask pixel-by-pixel.
        if let Some(parent_mask) = self.clip_stack.iter().rev().find_map(|c| c.mask.as_ref()) {
            for (dst, &src) in next_mask
                .data_mut()
                .iter_mut()
                .zip(parent_mask.data().iter())
            {
                *dst = ((u16::from(*dst) * u16::from(src) + 127) / 255) as u8;
            }
        }

        // Also enforce any active parent scissor rect on the new mask.
        if !parent_scissor.is_full(self.pixmap_w, self.pixmap_h) {
            let pw = self.pixmap_w as usize;
            let data = next_mask.data_mut();
            for y in 0..self.pixmap_h {
                let row_start = (y as usize) * pw;
                if y < parent_scissor.y0 || y >= parent_scissor.y1 {
                    data[row_start..row_start + pw].fill(0);
                } else {
                    data[row_start..row_start + (parent_scissor.x0 as usize)].fill(0);
                    data[row_start + (parent_scissor.x1 as usize)..row_start + pw].fill(0);
                }
            }
        }

        let local_bb = shape.bounding_box().unwrap_or(RectPx {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        });
        let tr = self.ctm.transform_rect(local_bb);
        let x0 = ((tr.x * self.dpi_scale).floor().max(0.0) as u32).min(self.pixmap_w);
        let y0 = ((tr.y * self.dpi_scale).floor().max(0.0) as u32).min(self.pixmap_h);
        let x1 = (((tr.x + tr.width) * self.dpi_scale).ceil().max(0.0) as u32).min(self.pixmap_w);
        let y1 = (((tr.y + tr.height) * self.dpi_scale).ceil().max(0.0) as u32).min(self.pixmap_h);
        let next_scissor = parent_scissor.intersect(ScissorRect { x0, y0, x1, y1 });
        let next_vp = parent_vp.intersect(ViewportRect::from_xywh(
            tr.x,
            tr.y,
            tr.width.max(0.0),
            tr.height.max(0.0),
        ));

        self.clip_stack.push(ClipEntry {
            scissor: next_scissor,
            mask: Some(next_mask),
            bounds_css: next_vp,
        });
    }

    fn pop_clip(&mut self) {
        self.clip_stack.pop();
    }

    /// Execute `draw_fn` respecting the active zero-alloc scissor rect.
    /// - If `dev_aabb` is completely inside the scissor (or scissor covers the full canvas),
    ///   draws directly onto `pixmap` with zero heap allocations!
    /// - Only when `dev_aabb` crosses a tighter scissor boundary does it allocate a minimal
    ///   `scissor_w × scissor_h` temporary buffer and composite it cleanly onto `pixmap`.
    fn with_scissor_clip<F>(
        &mut self,
        pixmap: &mut Pixmap,
        dev_aabb: (f64, f64, f64, f64),
        draw_fn: F,
    ) where
        F: FnOnce(&mut Self, &mut Pixmap, tiny_skia::BlendMode),
    {
        let scissor = self.active_scissor();
        if scissor.is_empty() || !scissor.intersects_dev_rect(dev_aabb) {
            return;
        }
        let needs_scissor_box = self.origin_offset_dev == (0, 0)
            && !scissor.is_full(self.pixmap_w, self.pixmap_h)
            && !scissor.contains_dev_rect(dev_aabb);

        if !needs_scissor_box {
            let bm = self.active_blend;
            draw_fn(self, pixmap, bm);
            return;
        }

        let sw = scissor.width();
        let sh = scissor.height();
        let Some(mut scratch) = self.try_alloc_pixmap(sw, sh) else {
            return;
        };
        let prev_offset = self.origin_offset_dev;
        self.origin_offset_dev = (scissor.x0 as i32, scissor.y0 as i32);
        draw_fn(self, &mut scratch, tiny_skia::BlendMode::SourceOver);
        self.origin_offset_dev = prev_offset;

        let paint = tiny_skia::PixmapPaint {
            opacity: 1.0,
            blend_mode: self.active_blend,
            quality: tiny_skia::FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(
            scissor.x0 as i32,
            scissor.y0 as i32,
            scratch.as_ref(),
            &paint,
            Transform::identity(),
            self.active_mask(),
        );
    }

    fn push_opacity(&mut self, opacity: f32, blend_mode: PaintBlendMode) {
        self.opacity_stack
            .push((self.active_opacity, self.active_blend));
        self.active_opacity = (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
        if blend_mode != PaintBlendMode::Normal {
            self.active_blend = paint_blend_mode_to_skia(blend_mode);
        }
    }

    fn pop_opacity(&mut self) {
        if let Some((op, bm)) = self.opacity_stack.pop() {
            self.active_opacity = op;
            self.active_blend = bm;
        }
    }

    fn effective_color(&self, c: PaintColor) -> Color {
        let a = ((f32::from(c.a) * self.active_opacity).round()).clamp(0.0, 255.0) as u8;
        Color::from_rgba8(c.r, c.g, c.b, a)
    }

    fn render_nodes_sorted(&mut self, pixmap: &mut Pixmap, nodes: &[LayerNode]) {
        let needs_sort = nodes.windows(2).any(|w| w[0].z_order() > w[1].z_order());
        if !needs_sort {
            for node in nodes {
                self.render_layer_node(pixmap, node);
            }
        } else {
            let mut indexed: Vec<(usize, &LayerNode)> = nodes.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, node)| (node.z_order(), *idx));
            for (_, node) in indexed {
                self.render_layer_node(pixmap, node);
            }
        }
    }

    fn render_offscreen_isolation(
        &mut self,
        pixmap: &mut Pixmap,
        children: &[LayerNode],
        opacity: f32,
        blend_mode: tiny_skia::BlendMode,
    ) -> bool {
        let scissor = self.active_scissor();
        if scissor.is_empty() {
            return true;
        }
        let Some(mut layer_pm) = self.try_alloc_pixmap(scissor.width(), scissor.height()) else {
            return false;
        };
        self.isolation_depth += 1;
        let saved_op = self.active_opacity;
        let saved_bm = self.active_blend;
        let saved_off = self.origin_offset_dev;
        self.active_opacity = 1.0;
        self.active_blend = tiny_skia::BlendMode::SourceOver;
        self.origin_offset_dev = (scissor.x0 as i32, scissor.y0 as i32);
        self.render_nodes_sorted(&mut layer_pm, children);
        self.origin_offset_dev = saved_off;
        self.active_opacity = saved_op;
        self.active_blend = saved_bm;
        self.isolation_depth -= 1;

        let paint = tiny_skia::PixmapPaint {
            opacity: (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0),
            blend_mode,
            quality: tiny_skia::FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(
            scissor.x0 as i32 - self.origin_offset_dev.0,
            scissor.y0 as i32 - self.origin_offset_dev.1,
            layer_pm.as_ref(),
            &paint,
            Transform::identity(),
            self.active_mask(),
        );
        true
    }

    fn render_layer_node(&mut self, pixmap: &mut Pixmap, node: &LayerNode) {
        if self.profile == PaintProfile::Print && node.is_editor_only() {
            return;
        }
        match node {
            LayerNode::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                children,
                ..
            } => {
                let has_tf = transform.is_some_and(|m| !m.is_identity() && m.is_finite());
                if has_tf {
                    self.ctm_stack.push(self.ctm);
                    if let Some(m) = transform {
                        self.ctm = self.ctm.compose(m);
                    }
                }
                if let Some(shape) = clip {
                    self.push_clip(shape);
                }

                let needs_offscreen = (*isolation || (*opacity - 1.0).abs() > 1e-4)
                    && children.len() > 1
                    && self.isolation_depth < MAX_ISOLATION_DEPTH;

                let eff_bm = if *blend_mode != PaintBlendMode::Normal {
                    paint_blend_mode_to_skia(*blend_mode)
                } else {
                    self.active_blend
                };
                if !(needs_offscreen
                    && self.render_offscreen_isolation(pixmap, children, *opacity, eff_bm))
                {
                    let has_op =
                        (*opacity - 1.0).abs() > 1e-4 || *blend_mode != PaintBlendMode::Normal;
                    if has_op {
                        self.push_opacity(*opacity, *blend_mode);
                    }
                    self.render_nodes_sorted(pixmap, children);
                    if has_op {
                        self.pop_opacity();
                    }
                }

                if clip.is_some() {
                    self.pop_clip();
                }
                if has_tf && let Some(prev) = self.ctm_stack.pop() {
                    self.ctm = prev;
                }
            }
            LayerNode::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                let bm = paint_blend_mode_to_skia(*blend_mode);
                if !(self.isolation_depth < MAX_ISOLATION_DEPTH
                    && self.render_offscreen_isolation(pixmap, children, *opacity, bm))
                {
                    self.push_opacity(*opacity, *blend_mode);
                    self.render_nodes_sorted(pixmap, children);
                    self.pop_opacity();
                }
            }
            LayerNode::Transform { matrix, child } => {
                if matrix.is_identity() || !matrix.is_finite() {
                    self.render_layer_node(pixmap, child);
                } else {
                    self.ctm_stack.push(self.ctm);
                    self.ctm = self.ctm.compose(matrix);
                    self.render_layer_node(pixmap, child);
                    if let Some(prev) = self.ctm_stack.pop() {
                        self.ctm = prev;
                    }
                }
            }
            LayerNode::Clip { shape, child } => {
                self.push_clip(shape);
                self.render_layer_node(pixmap, child);
                self.pop_clip();
            }
            LayerNode::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                self.push_opacity(*opacity, *blend_mode);
                self.render_layer_node(pixmap, child);
                self.pop_opacity();
            }
            LayerNode::Leaf { commands } => {
                self.render_leaf_commands(pixmap, commands);
            }
        }
    }

    fn render_leaf_commands(&mut self, pixmap: &mut Pixmap, commands: &[PaintCommand]) {
        let base_ctm_len = self.ctm_stack.len();
        let base_clip_len = self.clip_stack.len();
        let base_op_len = self.opacity_stack.len();
        let mut save_depths: Vec<(usize, usize, usize, Transform2D)> = Vec::new();

        for cmd in commands {
            match cmd {
                PaintCommand::Save => {
                    save_depths.push((
                        self.ctm_stack.len(),
                        self.clip_stack.len(),
                        self.opacity_stack.len(),
                        self.ctm,
                    ));
                }
                PaintCommand::Restore => {
                    if let Some((ctm_len, clip_len, op_len, saved_ctm)) = save_depths.pop() {
                        self.ctm_stack.truncate(ctm_len);
                        self.ctm = saved_ctm;
                        self.clip_stack.truncate(clip_len);
                        while self.opacity_stack.len() > op_len {
                            self.pop_opacity();
                        }
                    }
                }
                PaintCommand::ConcatTransform(m) => {
                    if !m.is_identity() && m.is_finite() {
                        self.ctm = self.ctm.compose(m);
                    }
                }
                PaintCommand::PushClip { shape } => {
                    self.push_clip(shape);
                }
                PaintCommand::PopClip => {
                    if self.clip_stack.len() > base_clip_len {
                        self.pop_clip();
                    }
                }
                PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    ..
                } => {
                    self.push_opacity(*opacity, *blend_mode);
                }
                PaintCommand::PopOpacity => {
                    if self.opacity_stack.len() > base_op_len {
                        self.pop_opacity();
                    }
                }
                _ => {
                    self.rasterize_v2_command(pixmap, cmd);
                }
            }
        }

        self.ctm_stack.truncate(base_ctm_len);
        self.clip_stack.truncate(base_clip_len);
        while self.opacity_stack.len() > base_op_len {
            self.pop_opacity();
        }
    }

    fn rasterize_v2_command(&mut self, pixmap: &mut Pixmap, cmd: &PaintCommand) {
        match cmd {
            PaintCommand::FillRect { rect, brush } => {
                if rect.width <= 0.0 || rect.height <= 0.0 || !self.rect_intersects_viewport(*rect)
                {
                    return;
                }
                // Zero-allocation scissor fast path: clamp axis-aligned FillRect directly to active scissor!
                let draw_rect = if self.ctm_is_axis_aligned()
                    && !self.active_scissor().is_full(self.pixmap_w, self.pixmap_h)
                    && let Some(inv) = self.ctm.invert()
                {
                    let sc = self.active_scissor();
                    let inv_s = 1.0 / self.dpi_scale;
                    let (lx0, ly0) =
                        inv.transform_point(f64::from(sc.x0) * inv_s, f64::from(sc.y0) * inv_s);
                    let (lx1, ly1) =
                        inv.transform_point(f64::from(sc.x1) * inv_s, f64::from(sc.y1) * inv_s);
                    let rx0 = rect.x.max(lx0.min(lx1));
                    let ry0 = rect.y.max(ly0.min(ly1));
                    let rx1 = (rect.x + rect.width).min(lx0.max(lx1));
                    let ry1 = (rect.y + rect.height).min(ly0.max(ly1));
                    if rx1 <= rx0 || ry1 <= ry0 {
                        return;
                    }
                    RectPx {
                        x: rx0,
                        y: ry0,
                        width: rx1 - rx0,
                        height: ry1 - ry0,
                    }
                } else {
                    *rect
                };
                let path = VectorPath::from_rect(
                    draw_rect.x,
                    draw_rect.y,
                    draw_rect.width,
                    draw_rect.height,
                );
                self.fill_vector_path_with_brush(
                    pixmap,
                    &path,
                    PaintFillRule::NonZero,
                    brush,
                    draw_rect,
                    self.ctm_is_axis_aligned(),
                );
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                if !self.rect_intersects_viewport(*rect) {
                    return;
                }
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.stroke_vector_path(pixmap, &path, stroke, *color);
            }
            PaintCommand::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
                color,
                border_style,
            } => {
                let pad = stroke.width.max(2.0);
                let bbox = RectPx {
                    x: x1.min(*x2) - pad,
                    y: y1.min(*y2) - pad,
                    width: (x1 - x2).abs() + pad * 2.0,
                    height: (y1 - y2).abs() + pad * 2.0,
                };
                if !self.rect_intersects_viewport(bbox) {
                    return;
                }
                if matches!(border_style, BorderLineStyle::None | BorderLineStyle::Solid) {
                    if *border_style == BorderLineStyle::None && stroke.width <= 0.0 {
                        return;
                    }
                    let is_horiz = (y1 - y2).abs() < 1e-4;
                    let is_vert = (x1 - x2).abs() < 1e-4;
                    let s = self.dpi_scale.max(1e-6);
                    let mut snapped_stroke = stroke.clone();
                    let (sx1, sy1, sx2, sy2) = if self.ctm_is_axis_aligned()
                        && (is_horiz || is_vert)
                        && stroke.width * s <= 1.0
                    {
                        snapped_stroke.width = 1.0 / s;
                        if is_horiz {
                            let snap_y = ((*y1 * s + 0.2).floor() + 0.5) / s;
                            (*x1, snap_y, *x2, snap_y)
                        } else {
                            let snap_x = ((*x1 * s + 0.2).floor() + 0.5) / s;
                            (snap_x, *y1, snap_x, *y2)
                        }
                    } else {
                        (*x1, *y1, *x2, *y2)
                    };
                    let mut vp = VectorPath::with_capacity(2);
                    vp.move_to(sx1, sy1).line_to(sx2, sy2);
                    self.stroke_vector_path(pixmap, &vp, &snapped_stroke, *color);
                } else {
                    let plan =
                        border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                    for pass in &plan.strokes {
                        match &pass.geometry {
                            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                                let mut vp = VectorPath::with_capacity(2);
                                vp.move_to(*x1, *y1).line_to(*x2, *y2);
                                self.stroke_vector_path(pixmap, &vp, &pass.style, pass.color);
                            }
                            StrokeGeometry::Path(p) => {
                                self.stroke_vector_path(pixmap, p, &pass.style, pass.color);
                            }
                        }
                    }
                }
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                let bbox = RectPx {
                    x: cx - rx,
                    y: cy - ry,
                    width: rx * 2.0,
                    height: ry * 2.0,
                };
                if !self.rect_intersects_viewport(bbox) {
                    return;
                }
                let vp = VectorPath::from_ellipse(*cx, *cy, *rx, *ry);
                if let Some(brush) = fill {
                    self.fill_vector_path_with_brush(
                        pixmap,
                        &vp,
                        PaintFillRule::NonZero,
                        brush,
                        bbox,
                        false,
                    );
                }
                if let Some((st, col)) = stroke {
                    self.stroke_vector_path(pixmap, &vp, st, *col);
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                let Some(bbox) = path.bounding_box() else {
                    return;
                };
                if !self.rect_intersects_viewport(bbox) {
                    return;
                }
                self.fill_vector_path_with_brush(pixmap, path, *fill_rule, brush, bbox, false);
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                let Some(mut bbox) = path.bounding_box() else {
                    return;
                };
                let pad = stroke.width.max(1.0);
                bbox.x -= pad;
                bbox.y -= pad;
                bbox.width += pad * 2.0;
                bbox.height += pad * 2.0;
                if !self.rect_intersects_viewport(bbox) {
                    return;
                }
                self.stroke_vector_path(pixmap, path, stroke, *color);
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                if !self.rect_intersects_viewport(*rect) {
                    return;
                }
                let Some(img_res) = self.arena.get_image(*resource_id) else {
                    return;
                };
                let Some(mut img_pm) = decode_pixmap_any(&img_res.data) else {
                    return;
                };
                apply_image_effect_pixmap(&mut img_pm, *effect);
                let combined_op = (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
                self.draw_decoded_image_pixmap(pixmap, &img_pm, *rect, *source_crop, combined_op);
            }
            PaintCommand::DrawInlineImage {
                rect,
                data_base64,
                opacity,
                ..
            } => {
                if !self.rect_intersects_viewport(*rect) {
                    return;
                }
                use base64::Engine as _;
                let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(data_base64.trim())
                else {
                    return;
                };
                let Some(img_pm) = decode_pixmap_any(&raw) else {
                    return;
                };
                let combined_op = (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
                self.draw_decoded_image_pixmap(pixmap, &img_pm, *rect, None, combined_op);
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                ratio_percent,
                spacing_percent,
                decorations,
                editor_only,
                ..
            } => {
                if *editor_only && self.profile == PaintProfile::Print {
                    return;
                }
                self.rasterize_v2_text(
                    pixmap,
                    *x,
                    *y,
                    text,
                    font_family,
                    *font_size_px,
                    *bold,
                    *italic,
                    *color,
                    *width_px,
                    *ratio_percent,
                    *spacing_percent,
                    decorations,
                );
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                let shifted = if x.abs() > 1e-6 || y.abs() > 1e-6 {
                    path.transform(&Transform2D::translate(*x, *y))
                } else {
                    path.clone()
                };
                if let Some(fc) = fill {
                    let bbox = shifted.bounding_box().unwrap_or(RectPx {
                        x: *x,
                        y: *y,
                        width: 1.0,
                        height: 1.0,
                    });
                    self.fill_vector_path_with_brush(
                        pixmap,
                        &shifted,
                        PaintFillRule::NonZero,
                        &PaintBrush::Solid(*fc),
                        bbox,
                        false,
                    );
                }
                if let Some((st, sc)) = stroke {
                    self.stroke_vector_path(pixmap, &shifted, st, *sc);
                }
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                if *style == BorderLineStyle::None || (x2 - x1).abs() <= 0.1 {
                    return;
                }
                let ly = baseline_y - font_size_px * 0.12;
                let lw = (font_size_px * 0.06).clamp(0.5, 1.8);
                self.rasterize_v2_command(
                    pixmap,
                    &PaintCommand::StrokeLine {
                        x1: *x1,
                        y1: ly,
                        x2: *x2,
                        y2: ly,
                        stroke: StrokeStyle::solid(lw),
                        color: *color,
                        border_style: *style,
                    },
                );
            }
            PaintCommand::TextControlMark { rect, color, .. } => {
                if self.profile == PaintProfile::Print {
                    return;
                }
                let r = (rect.height * 0.25).clamp(1.2, 3.0);
                let vp = VectorPath::from_ellipse(
                    rect.x + rect.width * 0.5,
                    rect.y + rect.height * 0.5,
                    r,
                    r,
                );
                self.stroke_vector_path(pixmap, &vp, &StrokeStyle::solid(0.8), *color);
            }
            PaintCommand::DebugBox { rect, is_table, .. } => {
                if self.profile == PaintProfile::Print {
                    return;
                }
                let col = if *is_table {
                    PaintColor::rgb(0xD9, 0x30, 0x25)
                } else {
                    PaintColor::rgb(0x1A, 0x73, 0xE8)
                };
                let vp = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.stroke_vector_path(
                    pixmap,
                    &vp,
                    &StrokeStyle::dashed(0.8, vec![3.0, 2.0]),
                    col,
                );
            }
            PaintCommand::Annotation(_)
            | PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::ConcatTransform(_)
            | PaintCommand::PushClip { .. }
            | PaintCommand::PopClip
            | PaintCommand::PushOpacity { .. }
            | PaintCommand::PopOpacity => {}
        }
    }

    fn fill_vector_path_with_brush(
        &mut self,
        pixmap: &mut Pixmap,
        path: &VectorPath,
        fill_rule: PaintFillRule,
        brush: &PaintBrush,
        bbox: RectPx,
        is_axis_aligned_rect: bool,
    ) {
        let Some(sk_path) = build_skia_vector_path(path) else {
            return;
        };
        let sk_rule = paint_fill_rule_to_skia(fill_rule);
        let dev_aabb = self.dev_aabb_for_local_rect(bbox, 1.0);

        match brush {
            PaintBrush::Solid(c) => {
                let col = self.effective_color(*c);
                self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                    let mut paint = Paint {
                        blend_mode: bm,
                        anti_alias: true,
                        ..Paint::default()
                    };
                    paint.set_color(col);
                    pm.fill_path(
                        &sk_path,
                        &paint,
                        sk_rule,
                        ctx.skia_transform(),
                        ctx.active_mask(),
                    );
                });
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                let sk_stops = self.build_skia_stops(stops);
                if sk_stops.is_empty() {
                    return;
                }
                let start = Point::from_xy(*x0 as f32, *y0 as f32);
                let end = Point::from_xy(*x1 as f32, *y1 as f32);
                let sp = paint_spread_to_skia(*spread);
                self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                    if let Some(shader) =
                        LinearGradient::new(start, end, sk_stops, sp, Transform::identity())
                    {
                        let paint = Paint {
                            shader,
                            blend_mode: bm,
                            anti_alias: true,
                            ..Paint::default()
                        };
                        pm.fill_path(
                            &sk_path,
                            &paint,
                            sk_rule,
                            ctx.skia_transform(),
                            ctx.active_mask(),
                        );
                    }
                });
            }
            PaintBrush::RadialGradient {
                cx,
                cy,
                r,
                fx,
                fy,
                stops,
                spread,
            } => {
                let sk_stops = self.build_skia_stops(stops);
                if sk_stops.is_empty() {
                    return;
                }
                let start = Point::from_xy(*fx as f32, *fy as f32);
                let end = Point::from_xy(*cx as f32, *cy as f32);
                let radius = (*r as f32).max(0.01);
                let sp = paint_spread_to_skia(*spread);
                self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                    if let Some(shader) = tiny_skia::RadialGradient::new(
                        start,
                        end,
                        radius,
                        sk_stops,
                        sp,
                        Transform::identity(),
                    ) {
                        let paint = Paint {
                            shader,
                            blend_mode: bm,
                            anti_alias: true,
                            ..Paint::default()
                        };
                        pm.fill_path(
                            &sk_path,
                            &paint,
                            sk_rule,
                            ctx.skia_transform(),
                            ctx.active_mask(),
                        );
                    }
                });
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                if stops.is_empty() {
                    return;
                }
                self.rasterize_procedural_gradient(
                    pixmap,
                    path,
                    fill_rule,
                    bbox,
                    is_axis_aligned_rect,
                    |lx, ly| sample_conical_gradient_color(lx, ly, *cx, *cy, *start_angle, stops),
                );
            }
            PaintBrush::SquareGradient { rect, stops } => {
                if stops.is_empty() {
                    return;
                }
                self.rasterize_procedural_gradient(
                    pixmap,
                    path,
                    fill_rule,
                    bbox,
                    is_axis_aligned_rect,
                    |lx, ly| sample_square_gradient_color(lx, ly, *rect, stops),
                );
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let pitch_dev = (spacing_pt * (96.0 / 72.0) * self.dpi_scale).clamp(4.0, 128.0);
                let lw_dev =
                    (line_width_pt * (96.0 / 72.0) * self.dpi_scale).clamp(0.5, pitch_dev * 0.45);
                let fg_col = self.effective_color(*fg);
                let bg_col = bg.map(|c| self.effective_color(c));

                if let Some(tile) =
                    generate_supersampled_hatch_tile(*kind, fg_col, bg_col, pitch_dev, lw_dev)
                {
                    let tile_pixels =
                        u64::from(tile.width()).saturating_mul(u64::from(tile.height())) * 5;
                    self.stats.scratch_pixels_allocated = self
                        .stats
                        .scratch_pixels_allocated
                        .saturating_add(tile_pixels);
                    self.stats.supersampled_hatches += 1;

                    let inv_s = (1.0 / self.dpi_scale) as f32;
                    let pat_tf = Transform::from_scale(inv_s, inv_s);
                    self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                        let shader = tiny_skia::Pattern::new(
                            tile.as_ref(),
                            SpreadMode::Repeat,
                            tiny_skia::FilterQuality::Nearest,
                            1.0,
                            pat_tf,
                        );
                        let paint = Paint {
                            shader,
                            blend_mode: bm,
                            anti_alias: true,
                            ..Paint::default()
                        };
                        pm.fill_path(
                            &sk_path,
                            &paint,
                            sk_rule,
                            ctx.skia_transform(),
                            ctx.active_mask(),
                        );
                    });
                }
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            } => {
                self.fill_path_with_image_pattern(
                    pixmap,
                    path,
                    fill_rule,
                    bbox,
                    *resource_id,
                    *mode,
                    *opacity,
                    *transform,
                );
            }
        }
    }

    fn rasterize_procedural_gradient<F>(
        &mut self,
        pixmap: &mut Pixmap,
        path: &VectorPath,
        fill_rule: PaintFillRule,
        bbox: RectPx,
        is_axis_aligned_rect: bool,
        sampler: F,
    ) where
        F: Fn(f64, f64) -> PaintColor,
    {
        let pushed_mask = !is_axis_aligned_rect;
        if pushed_mask {
            self.push_clip(&ClipShape::VectorPath {
                path: path.clone(),
                fill_rule,
            });
        }
        let Some(inv_ctm) = self.ctm.invert() else {
            if pushed_mask {
                self.pop_clip();
            }
            return;
        };
        let sc = self.active_scissor();
        let tr = self.ctm.transform_rect(bbox);
        let x0 = ((tr.x * self.dpi_scale).floor().max(0.0) as u32)
            .max(sc.x0)
            .min(sc.x1);
        let y0 = ((tr.y * self.dpi_scale).floor().max(0.0) as u32)
            .max(sc.y0)
            .min(sc.y1);
        let x1 = (((tr.x + tr.width) * self.dpi_scale).ceil().max(0.0) as u32)
            .max(sc.x0)
            .min(sc.x1);
        let y1 = (((tr.y + tr.height) * self.dpi_scale).ceil().max(0.0) as u32)
            .max(sc.y0)
            .min(sc.y1);
        if x1 <= x0 || y1 <= y0 {
            if pushed_mask {
                self.pop_clip();
            }
            return;
        }
        let sub_w = x1 - x0;
        let sub_h = y1 - y0;
        let Some(mut grad_pm) = self.try_alloc_pixmap(sub_w, sub_h) else {
            if pushed_mask {
                self.pop_clip();
            }
            return;
        };
        self.stats.procedural_gradients += 1;
        let inv_scale = 1.0 / self.dpi_scale;
        let pixels = grad_pm.pixels_mut();
        for py in 0..sub_h {
            let cy_css = (f64::from(y0 + py) + 0.5) * inv_scale;
            let row_off = (py as usize) * (sub_w as usize);
            let by = (y0 + py) & 3;
            for px in 0..sub_w {
                let cx_css = (f64::from(x0 + px) + 0.5) * inv_scale;
                let (lx, ly) = inv_ctm.transform_point(cx_css, cy_css);
                let raw = sampler(lx, ly);
                let col = apply_bayer_dither_4x4(raw, (x0 + px) & 3, by);
                pixels[row_off + (px as usize)] =
                    tiny_skia::ColorU8::from_rgba(col.r, col.g, col.b, col.a).premultiply();
            }
        }
        let paint = tiny_skia::PixmapPaint {
            opacity: self.active_opacity,
            blend_mode: self.active_blend,
            quality: tiny_skia::FilterQuality::Nearest,
        };
        pixmap.draw_pixmap(
            x0 as i32 - self.origin_offset_dev.0,
            y0 as i32 - self.origin_offset_dev.1,
            grad_pm.as_ref(),
            &paint,
            Transform::identity(),
            self.active_mask(),
        );
        if pushed_mask {
            self.pop_clip();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_path_with_image_pattern(
        &mut self,
        pixmap: &mut Pixmap,
        path: &VectorPath,
        fill_rule: PaintFillRule,
        bbox: RectPx,
        resource_id: ImageResourceId,
        mode: ImageFillMode,
        opacity: f32,
        pattern_tf: Transform2D,
    ) {
        let Some(img_res) = self.arena.get_image(resource_id) else {
            return;
        };
        let Some(img_pm) = decode_pixmap_any(&img_res.data) else {
            return;
        };
        let nat_w = f64::from(img_pm.width().max(1));
        let nat_h = f64::from(img_pm.height().max(1));
        let combined_op = (self.active_opacity * opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0);

        self.push_clip(&ClipShape::VectorPath {
            path: path.clone(),
            fill_rule,
        });
        let saved_ctm = self.ctm;
        if !pattern_tf.is_identity() && pattern_tf.is_finite() {
            self.ctm = self.ctm.compose(&pattern_tf);
        }

        let is_tiled = matches!(
            mode,
            ImageFillMode::TileAll
                | ImageFillMode::TileHorzTop
                | ImageFillMode::TileHorzBottom
                | ImageFillMode::TileVertLeft
                | ImageFillMode::TileVertRight
        );
        if is_tiled {
            let mut ty = bbox.y;
            while ty < bbox.y + bbox.height {
                let mut tx = bbox.x;
                while tx < bbox.x + bbox.width {
                    self.draw_decoded_image_pixmap(
                        pixmap,
                        &img_pm,
                        RectPx {
                            x: tx,
                            y: ty,
                            width: nat_w,
                            height: nat_h,
                        },
                        None,
                        combined_op,
                    );
                    tx += nat_w;
                }
                ty += nat_h;
            }
        } else {
            let (dw, dh) = match mode {
                ImageFillMode::Total => (bbox.width, bbox.height),
                ImageFillMode::Zoom => {
                    let s = (bbox.width / nat_w).min(bbox.height / nat_h);
                    (nat_w * s, nat_h * s)
                }
                _ => (nat_w, nat_h),
            };
            let dx = match mode {
                ImageFillMode::LeftTop | ImageFillMode::LeftCenter | ImageFillMode::LeftBottom => {
                    bbox.x
                }
                ImageFillMode::RightTop
                | ImageFillMode::RightCenter
                | ImageFillMode::RightBottom => bbox.x + bbox.width - dw,
                _ => bbox.x + (bbox.width - dw) * 0.5,
            };
            let dy = match mode {
                ImageFillMode::LeftTop | ImageFillMode::CenterTop | ImageFillMode::RightTop => {
                    bbox.y
                }
                ImageFillMode::LeftBottom
                | ImageFillMode::CenterBottom
                | ImageFillMode::RightBottom => bbox.y + bbox.height - dh,
                _ => bbox.y + (bbox.height - dh) * 0.5,
            };
            self.draw_decoded_image_pixmap(
                pixmap,
                &img_pm,
                RectPx {
                    x: dx,
                    y: dy,
                    width: dw,
                    height: dh,
                },
                None,
                combined_op,
            );
        }

        self.ctm = saved_ctm;
        self.pop_clip();
    }

    fn stroke_vector_path(
        &mut self,
        pixmap: &mut Pixmap,
        path: &VectorPath,
        stroke: &StrokeStyle,
        color: PaintColor,
    ) {
        if stroke.width <= 0.0 || !stroke.width.is_finite() {
            return;
        }
        let Some(sk_path) = build_skia_vector_path(path) else {
            return;
        };
        let bbox = path.bounding_box().unwrap_or(RectPx {
            x: 0.0,
            y: 0.0,
            width: self.page_w,
            height: self.page_h,
        });
        let pad = stroke.width * self.dpi_scale * stroke.miter_limit.clamp(1.0, 6.0) + 2.0;
        let dev_aabb = self.dev_aabb_for_local_rect(bbox, pad);
        let col = self.effective_color(color);
        let sk_stroke = stroke_style_to_skia(stroke);

        self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
            let mut paint = Paint {
                blend_mode: bm,
                anti_alias: true,
                ..Paint::default()
            };
            paint.set_color(col);
            pm.stroke_path(
                &sk_path,
                &paint,
                &sk_stroke,
                ctx.skia_transform(),
                ctx.active_mask(),
            );
        });
    }

    fn draw_decoded_image_pixmap(
        &mut self,
        pixmap: &mut Pixmap,
        img_pm: &Pixmap,
        dest: RectPx,
        source_crop: Option<RectPx>,
        opacity: f32,
    ) {
        if dest.width <= 0.0 || dest.height <= 0.0 {
            return;
        }
        let dev_aabb = self.dev_aabb_for_local_rect(dest, 1.0);
        let dst_dev_w = (dev_aabb.2 - dev_aabb.0).max(1.0);
        let dst_dev_h = (dev_aabb.3 - dev_aabb.1).max(1.0);

        if let Some(crop) = source_crop
            && crop.width > 1e-6
            && crop.height > 1e-6
        {
            self.push_clip(&ClipShape::Rect(dest));
            let sx = (dest.width / crop.width) as f32;
            let sy = (dest.height / crop.height) as f32;
            let tx = (dest.x - crop.x * f64::from(sx)) as f32;
            let ty = (dest.y - crop.y * f64::from(sy)) as f32;
            self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                let paint = tiny_skia::PixmapPaint {
                    opacity: opacity.clamp(0.0, 1.0),
                    blend_mode: bm,
                    quality: tiny_skia::FilterQuality::Bilinear,
                };
                let tf = ctx.skia_transform().pre_translate(tx, ty).pre_scale(sx, sy);
                pm.draw_pixmap(0, 0, img_pm.as_ref(), &paint, tf, ctx.active_mask());
            });
            self.pop_clip();
        } else {
            // Box/mipmap high-quality downsampling when source image exceeds 2× target device pixels!
            let mip_owned = if f64::from(img_pm.width()) > dst_dev_w * 2.0
                || f64::from(img_pm.height()) > dst_dev_h * 2.0
            {
                let mip = build_mipmap_for_target(img_pm, dst_dev_w, dst_dev_h);
                if let Some(ref m) = mip {
                    self.stats.mipmap_downsamples += 1;
                    let mip_px = u64::from(m.width()).saturating_mul(u64::from(m.height()));
                    self.stats.scratch_pixels_allocated =
                        self.stats.scratch_pixels_allocated.saturating_add(mip_px);
                }
                mip
            } else {
                None
            };
            let src_pm = mip_owned.as_ref().unwrap_or(img_pm);
            let sx = (dest.width as f32) / (src_pm.width().max(1) as f32);
            let sy = (dest.height as f32) / (src_pm.height().max(1) as f32);
            self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
                let paint = tiny_skia::PixmapPaint {
                    opacity: opacity.clamp(0.0, 1.0),
                    blend_mode: bm,
                    quality: tiny_skia::FilterQuality::Bilinear,
                };
                let tf = ctx
                    .skia_transform()
                    .pre_translate(dest.x as f32, dest.y as f32)
                    .pre_scale(sx, sy);
                pm.draw_pixmap(0, 0, src_pm.as_ref(), &paint, tf, ctx.active_mask());
            });
        }
    }

    fn build_skia_stops(&self, stops: &[PaintGradientStop]) -> Vec<GradientStop> {
        let mut ordered = stops.to_vec();
        ordered.sort_by(|a, b| a.offset.total_cmp(&b.offset));
        ordered
            .into_iter()
            .map(|s| {
                GradientStop::new(
                    s.offset.clamp(0.0, 1.0) as f32,
                    self.effective_color(s.color),
                )
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_v2_text(
        &mut self,
        pixmap: &mut Pixmap,
        x: f64,
        y: f64,
        text: &str,
        font_family: &str,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
        width_px: f64,
        ratio_percent: u16,
        spacing_percent: i16,
        decorations: &TextDecorations,
    ) {
        let saved_ctm = self.ctm;
        if let Some(rot) = decorations.rotated
            && rot.angle_deg.abs() > 1e-6
            && rot.angle_deg.is_finite()
        {
            self.ctm = self.ctm.compose(&Transform2D::rotate_around(
                rot.angle_deg.to_radians(),
                rot.pivot_x,
                rot.pivot_y,
            ));
        }

        // 1. Shade color background rect
        if let Some(shade) = decorations.shade_color {
            let ascent = font_size_px * 0.85;
            let descent = font_size_px * 0.22;
            let rect = RectPx {
                x,
                y: y - ascent,
                width: width_px.max(0.0),
                height: ascent + descent,
            };
            let vp = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
            self.fill_vector_path_with_brush(
                pixmap,
                &vp,
                PaintFillRule::NonZero,
                &PaintBrush::Solid(shade),
                rect,
                self.ctm_is_axis_aligned(),
            );
        }

        // Build glyph outline VectorPath using font-category + italic-aware resolution
        // (native italic face when installed, else deterministic 12° baseline shear).
        let (raw_cmds, _) = font_metrics::outline_text_run_with_font(
            text,
            x,
            y,
            font_family,
            font_size_px,
            bold,
            italic,
            ratio_percent,
            spacing_percent,
        );
        let glyph_path = VectorPath::from_path_cmds(&raw_cmds);

        if !glyph_path.is_empty() {
            // 2. Shadow (`Drop` / `Continuous`)
            if let Some(shadow) = decorations.shadow {
                match shadow.kind {
                    TextShadowKind::None => {}
                    TextShadowKind::Drop => {
                        let sp = glyph_path.transform(&Transform2D::translate(
                            shadow.offset_x_px,
                            shadow.offset_y_px,
                        ));
                        self.fill_solid_path(pixmap, &sp, shadow.color);
                    }
                    TextShadowKind::Continuous => {
                        let steps = ((shadow.offset_x_px.hypot(shadow.offset_y_px)).ceil()
                            as usize)
                            .clamp(2, 8);
                        for s in (1..=steps).rev() {
                            let t = (s as f64) / (steps as f64);
                            let sp = glyph_path.transform(&Transform2D::translate(
                                shadow.offset_x_px * t,
                                shadow.offset_y_px * t,
                            ));
                            self.fill_solid_path(pixmap, &sp, shadow.color);
                        }
                    }
                }
            }

            // 3. Emboss / Engrave
            match decorations.emboss {
                EmbossMode::None => {}
                EmbossMode::Emboss => {
                    let off = (font_size_px * 0.045).clamp(0.4, 1.2);
                    let hi = glyph_path.transform(&Transform2D::translate(-off, -off));
                    let lo = glyph_path.transform(&Transform2D::translate(off, off));
                    self.fill_solid_path(pixmap, &hi, color.lighten(0.75));
                    self.fill_solid_path(pixmap, &lo, color.darken(0.55));
                }
                EmbossMode::Engrave => {
                    let off = (font_size_px * 0.045).clamp(0.4, 1.2);
                    let lo = glyph_path.transform(&Transform2D::translate(-off, -off));
                    let hi = glyph_path.transform(&Transform2D::translate(off, off));
                    self.fill_solid_path(pixmap, &lo, color.darken(0.55));
                    self.fill_solid_path(pixmap, &hi, color.lighten(0.75));
                }
            }

            // 4. Primary fill or outline stroke
            if decorations.outline != TextOutlineStyle::None {
                let q = (font_size_px * 0.045).clamp(0.4, 1.5);
                let st = match decorations.outline {
                    TextOutlineStyle::None => StrokeStyle::solid(q),
                    TextOutlineStyle::Solid => StrokeStyle::solid(q),
                    TextOutlineStyle::ThickSolid => StrokeStyle::solid(q * 1.9),
                    TextOutlineStyle::Dotted => StrokeStyle::dashed(q, vec![q, q * 1.5]),
                    TextOutlineStyle::Dashed => StrokeStyle::dashed(q, vec![q * 3.0, q * 2.0]),
                    TextOutlineStyle::DashDot => {
                        StrokeStyle::dashed(q, vec![q * 3.5, q * 1.5, q, q * 1.5])
                    }
                    TextOutlineStyle::DashDotDot => {
                        StrokeStyle::dashed(q, vec![q * 3.5, q * 1.2, q, q * 1.2, q, q * 1.2])
                    }
                };
                self.stroke_vector_path(
                    pixmap,
                    &glyph_path,
                    &st,
                    decorations.outline_color.unwrap_or(color),
                );
            } else {
                self.fill_solid_path(pixmap, &glyph_path, color);
            }
        }

        // 5. Underline, Overline, Strikeout
        let deco_lw = (font_size_px * 0.065).clamp(0.6, 2.2);
        if let Some(ul) = decorations.underline
            && ul.style != UnderlineStyle::None
        {
            let uy = match ul.position {
                UnderlinePosition::Bottom => y + (font_size_px * 0.14).max(1.8),
                UnderlinePosition::Top => y - font_size_px * 0.88,
                UnderlinePosition::Center => y - font_size_px * 0.34,
            };
            let (bs, mul) = png_underline_style_to_border(ul.style);
            self.rasterize_v2_command(
                pixmap,
                &PaintCommand::StrokeLine {
                    x1: x,
                    y1: uy,
                    x2: x + width_px,
                    y2: uy,
                    stroke: StrokeStyle::solid(deco_lw * mul),
                    color: ul.color.unwrap_or(color),
                    border_style: bs,
                },
            );
        }
        if let Some(ol) = decorations.overline
            && ol.style != UnderlineStyle::None
        {
            let oy = y - font_size_px * 0.90;
            let (bs, mul) = png_underline_style_to_border(ol.style);
            self.rasterize_v2_command(
                pixmap,
                &PaintCommand::StrokeLine {
                    x1: x,
                    y1: oy,
                    x2: x + width_px,
                    y2: oy,
                    stroke: StrokeStyle::solid(deco_lw * mul),
                    color: ol.color.unwrap_or(color),
                    border_style: bs,
                },
            );
        }
        if let Some(st) = decorations.strikeout
            && st.style != StrikeoutStyle::None
        {
            let sy = y - font_size_px * 0.34;
            let bs = match st.style {
                StrikeoutStyle::None => BorderLineStyle::None,
                StrikeoutStyle::Single => BorderLineStyle::Solid,
                StrikeoutStyle::Double => BorderLineStyle::DoubleSlim,
                StrikeoutStyle::Dashed => BorderLineStyle::Dash,
                StrikeoutStyle::Dotted => BorderLineStyle::Dot,
            };
            self.rasterize_v2_command(
                pixmap,
                &PaintCommand::StrokeLine {
                    x1: x,
                    y1: sy,
                    x2: x + width_px,
                    y2: sy,
                    stroke: StrokeStyle::solid(deco_lw),
                    color: st.color.unwrap_or(color),
                    border_style: bs,
                },
            );
        }

        // 6. SymMark emphasis marks
        for mark in &decorations.sym_marks {
            self.rasterize_sym_mark(pixmap, *mark, color);
        }

        // 7. Ruby / Dutmal sub-text
        if let Some(ruby) = &decorations.ruby
            && !ruby.sub_text.is_empty()
        {
            let (rcmds, _) = font_metrics::outline_text_run_with_font(
                &ruby.sub_text,
                ruby.sub_x,
                ruby.sub_y,
                font_family,
                ruby.sub_font_size_px.max(4.0),
                false,
                false,
                100,
                0,
            );
            let rpath = VectorPath::from_path_cmds(&rcmds);
            self.fill_solid_path(pixmap, &rpath, color);
        }

        self.ctm = saved_ctm;
    }

    fn fill_solid_path(&mut self, pixmap: &mut Pixmap, path: &VectorPath, color: PaintColor) {
        let Some(sk_path) = build_skia_vector_path(path) else {
            return;
        };
        let bbox = path.bounding_box().unwrap_or(RectPx {
            x: 0.0,
            y: 0.0,
            width: self.page_w,
            height: self.page_h,
        });
        let dev_aabb = self.dev_aabb_for_local_rect(bbox, 1.5);
        let col = self.effective_color(color);
        self.with_scissor_clip(pixmap, dev_aabb, |ctx, pm, bm| {
            let mut paint = Paint {
                blend_mode: bm,
                anti_alias: true,
                ..Paint::default()
            };
            paint.set_color(col);
            pm.fill_path(
                &sk_path,
                &paint,
                FillRule::Winding,
                ctx.skia_transform(),
                ctx.active_mask(),
            );
        });
    }

    fn rasterize_sym_mark(
        &mut self,
        pixmap: &mut Pixmap,
        mark: SymMarkPosition,
        fallback_color: PaintColor,
    ) {
        if mark.kind == SymMarkKind::None {
            return;
        }
        let col = mark.color.unwrap_or(fallback_color);
        let r = (mark.size_px * 0.45).clamp(0.8, 6.0);
        match mark.kind {
            SymMarkKind::None => {}
            SymMarkKind::DotAbove | SymMarkKind::DotMiddle => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r, r);
                self.fill_solid_path(pixmap, &vp, col);
            }
            SymMarkKind::RingAbove => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r, r);
                self.stroke_vector_path(pixmap, &vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Caron => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x - r * 1.1, mark.y - r * 0.6)
                    .line_to(mark.x, mark.y + r * 0.7)
                    .line_to(mark.x + r * 1.1, mark.y - r * 0.6);
                self.stroke_vector_path(pixmap, &vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Tilde => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x - r * 1.3, mark.y + r * 0.2).cubic_to(
                    mark.x - r * 0.5,
                    mark.y - r * 1.1,
                    mark.x + r * 0.5,
                    mark.y + r * 1.1,
                    mark.x + r * 1.3,
                    mark.y - r * 0.2,
                );
                self.stroke_vector_path(pixmap, &vp, &StrokeStyle::solid((r * 0.45).max(0.5)), col);
            }
            SymMarkKind::Colon => {
                for dy in [-r * 0.85, r * 0.85] {
                    let vp = VectorPath::from_ellipse(mark.x, mark.y + dy, r * 0.65, r * 0.65);
                    self.fill_solid_path(pixmap, &vp, col);
                }
            }
            SymMarkKind::Comma => {
                let mut vp = VectorPath::new();
                vp.move_to(mark.x + r * 0.2, mark.y - r * 0.4).quad_to(
                    mark.x + r * 0.4,
                    mark.y + r * 0.4,
                    mark.x - r * 0.4,
                    mark.y + r * 0.9,
                );
                self.stroke_vector_path(pixmap, &vp, &StrokeStyle::solid((r * 0.55).max(0.6)), col);
            }
            SymMarkKind::SesameFilled | SymMarkKind::SesameOpen => {
                let vp = VectorPath::from_ellipse(mark.x, mark.y, r * 0.55, r * 1.15).transform(
                    &Transform2D::rotate_around(28.0f64.to_radians(), mark.x, mark.y),
                );
                if mark.kind == SymMarkKind::SesameFilled {
                    self.fill_solid_path(pixmap, &vp, col);
                } else {
                    self.stroke_vector_path(
                        pixmap,
                        &vp,
                        &StrokeStyle::solid((r * 0.4).max(0.5)),
                        col,
                    );
                }
            }
        }
    }
}

/// 4×4 Bayer ordered-dither threshold matrix normalized to `[-0.5, +0.5]` LSB for banding suppression.
const BAYER_4X4: [[i16; 4]; 4] = [
    [-7, 1, -5, 3],
    [5, -3, 7, -1],
    [-4, 4, -6, 2],
    [8, 0, 6, -2],
];

#[inline]
fn apply_bayer_dither_4x4(col: PaintColor, x_mod4: u32, y_mod4: u32) -> PaintColor {
    // Deterministic sub-LSB dither (±1 on boundary tones, never altering pure 0 or 255 endpoints).
    let d = BAYER_4X4[(y_mod4 & 3) as usize][(x_mod4 & 3) as usize];
    let shift = if d >= 4 {
        1i16
    } else if d <= -5 {
        -1i16
    } else {
        0i16
    };
    let dither_ch = |v: u8| -> u8 {
        if v == 0 || v == 255 || shift == 0 {
            v
        } else {
            (i16::from(v) + shift).clamp(0, 255) as u8
        }
    };
    PaintColor::rgba(dither_ch(col.r), dither_ch(col.g), dither_ch(col.b), col.a)
}

/// Procedural Conical gradient pixel shader evaluating normalized sweep angle `atan2(dy, dx)`.
pub(crate) fn sample_conical_gradient_color(
    lx: f64,
    ly: f64,
    cx: f64,
    cy: f64,
    start_angle_deg: f64,
    stops: &[PaintGradientStop],
) -> PaintColor {
    let ang = (ly - cy).atan2(lx - cx) - start_angle_deg.to_radians();
    let norm = ang.rem_euclid(std::f64::consts::TAU) / std::f64::consts::TAU;
    sample_gradient_stops(stops, norm)
}

/// Procedural Square gradient pixel shader evaluating Chebyshev distance `max(|dx|/rx, |dy|/ry)`.
pub(crate) fn sample_square_gradient_color(
    lx: f64,
    ly: f64,
    rect: RectPx,
    stops: &[PaintGradientStop],
) -> PaintColor {
    let gcx = rect.x + rect.width * 0.5;
    let gcy = rect.y + rect.height * 0.5;
    let rx = (rect.width * 0.5).max(1e-6);
    let ry = (rect.height * 0.5).max(1e-6);
    let t = ((lx - gcx).abs() / rx).max((ly - gcy).abs() / ry);
    sample_gradient_stops(stops, t)
}

/// Exact premultiplied-RGBA 2×2 box-filter downsample halving `(w, h)` to `(ceil(w/2), ceil(h/2))`.
pub(crate) fn downsample_pixmap_2x(src: &Pixmap) -> Option<Pixmap> {
    let sw = src.width();
    let sh = src.height();
    if sw <= 1 && sh <= 1 {
        return None;
    }
    let dw = (sw / 2).max(1);
    let dh = (sh / 2).max(1);
    let mut dst = Pixmap::new(dw, dh)?;
    let src_px = src.pixels();
    let dst_px = dst.pixels_mut();
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let dw_u = dw as usize;

    for y in 0..(dh as usize) {
        let sy0 = (y * 2).min(sh_u - 1);
        let sy1 = (y * 2 + 1).min(sh_u - 1);
        let row0 = sy0 * sw_u;
        let row1 = sy1 * sw_u;
        let dst_row = y * dw_u;
        for x in 0..dw_u {
            let sx0 = (x * 2).min(sw_u - 1);
            let sx1 = (x * 2 + 1).min(sw_u - 1);
            let p00 = src_px[row0 + sx0];
            let p10 = src_px[row0 + sx1];
            let p01 = src_px[row1 + sx0];
            let p11 = src_px[row1 + sx1];
            let r = ((u16::from(p00.red())
                + u16::from(p10.red())
                + u16::from(p01.red())
                + u16::from(p11.red())
                + 2)
                / 4) as u8;
            let g = ((u16::from(p00.green())
                + u16::from(p10.green())
                + u16::from(p01.green())
                + u16::from(p11.green())
                + 2)
                / 4) as u8;
            let b = ((u16::from(p00.blue())
                + u16::from(p10.blue())
                + u16::from(p01.blue())
                + u16::from(p11.blue())
                + 2)
                / 4) as u8;
            let a = ((u16::from(p00.alpha())
                + u16::from(p10.alpha())
                + u16::from(p01.alpha())
                + u16::from(p11.alpha())
                + 2)
                / 4) as u8;
            // Clamp premultiplied channels so `r, g, b <= a` invariant always holds.
            if let Some(c) =
                tiny_skia::PremultipliedColorU8::from_rgba(r.min(a), g.min(a), b.min(a), a)
            {
                dst_px[dst_row + x] = c;
            }
        }
    }
    Some(dst)
}

/// Build an iteratively box-filtered mipmap level whenever `src` exceeds 2× target device pixels.
pub(crate) fn build_mipmap_for_target(
    src: &Pixmap,
    target_w: f64,
    target_h: f64,
) -> Option<Pixmap> {
    let tw = target_w.max(1.0);
    let th = target_h.max(1.0);
    if f64::from(src.width()) <= tw * 2.0 && f64::from(src.height()) <= th * 2.0 {
        return None;
    }
    let mut cur = downsample_pixmap_2x(src)?;
    let mut levels = 1usize;
    while levels < 8
        && cur.width() > 2
        && cur.height() > 2
        && f64::from(cur.width()) > tw * 2.0
        && f64::from(cur.height()) > th * 2.0
    {
        if let Some(next) = downsample_pixmap_2x(&cur) {
            cur = next;
            levels += 1;
        } else {
            break;
        }
    }
    Some(cur)
}

/// Generate a 2× supersampled anti-aliased seamless hatch pattern tile for any [`HatchStyle`].
pub(crate) fn generate_supersampled_hatch_tile(
    kind: HatchStyle,
    fg: Color,
    bg: Option<Color>,
    pitch_dev_px: f64,
    line_width_dev_px: f64,
) -> Option<Pixmap> {
    let tile_sz = pitch_dev_px.round().clamp(4.0, 128.0) as u32;
    let hi_sz = tile_sz * 2;
    let hi_f = hi_sz as f32;
    let lw_hi = (line_width_dev_px * 2.0).clamp(1.0, (hi_f * 0.45) as f64) as f32;

    let mut hi = Pixmap::new(hi_sz, hi_sz)?;
    if let Some(bg_col) = bg {
        hi.fill(bg_col);
    }

    let mut pb = PathBuilder::new();
    let add_h = |pb: &mut PathBuilder| {
        let cy = hi_f * 0.5;
        pb.move_to(-lw_hi, cy);
        pb.line_to(hi_f + lw_hi, cy);
    };
    let add_v = |pb: &mut PathBuilder| {
        let cx = hi_f * 0.5;
        pb.move_to(cx, -lw_hi);
        pb.line_to(cx, hi_f + lw_hi);
    };
    let add_slash = |pb: &mut PathBuilder| {
        // Periodic wrap across tile corners so tiled seams connect seamlessly!
        for off in [-hi_f, 0.0f32, hi_f] {
            pb.move_to(off - lw_hi, hi_f + lw_hi);
            pb.line_to(off + hi_f + lw_hi, -lw_hi);
        }
    };
    let add_backslash = |pb: &mut PathBuilder| {
        for off in [-hi_f, 0.0f32, hi_f] {
            pb.move_to(off - lw_hi, -lw_hi);
            pb.line_to(off + hi_f + lw_hi, hi_f + lw_hi);
        }
    };

    match kind {
        HatchStyle::Horizontal => add_h(&mut pb),
        HatchStyle::Vertical => add_v(&mut pb),
        HatchStyle::Slash => add_slash(&mut pb),
        HatchStyle::BackSlash => add_backslash(&mut pb),
        HatchStyle::Cross => {
            add_h(&mut pb);
            add_v(&mut pb);
        }
        HatchStyle::CrossDiagonal => {
            add_slash(&mut pb);
            add_backslash(&mut pb);
        }
    }

    if let Some(stroke_path) = pb.finish() {
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(fg);
        let stroke = Stroke {
            width: lw_hi,
            ..Stroke::default()
        };
        hi.stroke_path(&stroke_path, &paint, &stroke, Transform::identity(), None);
    }

    downsample_pixmap_2x(&hi)
}

fn png_underline_style_to_border(style: UnderlineStyle) -> (BorderLineStyle, f64) {
    match style {
        UnderlineStyle::None => (BorderLineStyle::None, 1.0),
        UnderlineStyle::Single => (BorderLineStyle::Solid, 1.0),
        UnderlineStyle::Double => (BorderLineStyle::DoubleSlim, 2.2),
        UnderlineStyle::Dotted => (BorderLineStyle::Dot, 1.0),
        UnderlineStyle::Dashed => (BorderLineStyle::Dash, 1.0),
        UnderlineStyle::DashDot => (BorderLineStyle::DashDot, 1.0),
        UnderlineStyle::DashDotDot => (BorderLineStyle::DashDotDot, 1.0),
        UnderlineStyle::Wave => (BorderLineStyle::Wave, 1.0),
        UnderlineStyle::DoubleWave => (BorderLineStyle::DoubleWave, 1.0),
        UnderlineStyle::Thick => (BorderLineStyle::Solid, 2.0),
    }
}

fn transform2d_to_skia(m: &Transform2D) -> Transform {
    Transform::from_row(
        m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32,
    )
}

fn paint_fill_rule_to_skia(rule: PaintFillRule) -> FillRule {
    match rule {
        PaintFillRule::NonZero => FillRule::Winding,
        PaintFillRule::EvenOdd => FillRule::EvenOdd,
    }
}

fn paint_spread_to_skia(spread: PaintSpreadMode) -> SpreadMode {
    match spread {
        PaintSpreadMode::Pad => SpreadMode::Pad,
        PaintSpreadMode::Reflect => SpreadMode::Reflect,
        PaintSpreadMode::Repeat => SpreadMode::Repeat,
    }
}

fn paint_blend_mode_to_skia(bm: PaintBlendMode) -> tiny_skia::BlendMode {
    match bm {
        PaintBlendMode::Normal => tiny_skia::BlendMode::SourceOver,
        PaintBlendMode::Multiply => tiny_skia::BlendMode::Multiply,
        PaintBlendMode::Screen => tiny_skia::BlendMode::Screen,
        PaintBlendMode::Overlay => tiny_skia::BlendMode::Overlay,
        PaintBlendMode::Darken => tiny_skia::BlendMode::Darken,
        PaintBlendMode::Lighten => tiny_skia::BlendMode::Lighten,
        PaintBlendMode::ColorDodge => tiny_skia::BlendMode::ColorDodge,
        PaintBlendMode::ColorBurn => tiny_skia::BlendMode::ColorBurn,
        PaintBlendMode::HardLight => tiny_skia::BlendMode::HardLight,
        PaintBlendMode::SoftLight => tiny_skia::BlendMode::SoftLight,
        PaintBlendMode::Difference => tiny_skia::BlendMode::Difference,
        PaintBlendMode::Exclusion => tiny_skia::BlendMode::Exclusion,
    }
}

fn build_skia_vector_path(path: &VectorPath) -> Option<Path> {
    let mut pb = PathBuilder::new();
    for &verb in &path.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => pb.move_to(x as f32, y as f32),
            PathVerb::LineTo { x, y } => pb.line_to(x as f32, y as f32),
            PathVerb::QuadTo { x1, y1, x, y } => {
                pb.quad_to(x1 as f32, y1 as f32, x as f32, y as f32)
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => pb.cubic_to(
                x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
            ),
            PathVerb::Close => pb.close(),
        }
    }
    pb.finish()
}

fn stroke_style_to_skia(st: &StrokeStyle) -> Stroke {
    let dash = if !st.dash_array.is_empty() {
        let arr: Vec<f32> = st.dash_array.iter().map(|&d| (d as f32).max(0.0)).collect();
        StrokeDash::new(arr, st.dash_offset as f32)
    } else {
        None
    };
    Stroke {
        width: (st.width as f32).max(0.1),
        miter_limit: (st.miter_limit as f32).max(1.0),
        line_cap: match st.cap {
            PaintLineCap::Butt => LineCap::Butt,
            PaintLineCap::Round => LineCap::Round,
            PaintLineCap::Square => LineCap::Square,
        },
        line_join: match st.join {
            PaintLineJoin::Miter => LineJoin::Miter,
            PaintLineJoin::Round => LineJoin::Round,
            PaintLineJoin::Bevel => LineJoin::Bevel,
        },
        dash,
    }
}

fn apply_image_effect_pixmap(pixmap: &mut Pixmap, effect: ImageEffectSpec) {
    let is_noop = effect.kind == ImageEffectKind::RealPic
        && effect.brightness == 0
        && effect.contrast == 0
        && effect.alpha == 255
        && !effect.watermark;
    if is_noop {
        return;
    }
    let bright = if effect.watermark {
        (f32::from(effect.brightness) + 70.0).clamp(-100.0, 100.0)
    } else {
        f32::from(effect.brightness)
    };
    let contrast = if effect.watermark {
        (f32::from(effect.contrast) - 50.0).clamp(-100.0, 100.0)
    } else {
        f32::from(effect.contrast)
    };
    let slope = ((100.0 + contrast) / 100.0).clamp(0.1, 3.0);
    let offset = 127.5 * (1.0 - slope) + bright * 1.275;
    let alpha_scale = f32::from(effect.alpha) / 255.0;

    for px in pixmap.pixels_mut() {
        let a = px.alpha();
        if a == 0 {
            continue;
        }
        let inv_a = 255.0 / f32::from(a);
        let mut r = (f32::from(px.red()) * inv_a).clamp(0.0, 255.0);
        let mut g = (f32::from(px.green()) * inv_a).clamp(0.0, 255.0);
        let mut b = (f32::from(px.blue()) * inv_a).clamp(0.0, 255.0);

        match effect.kind {
            ImageEffectKind::RealPic => {}
            ImageEffectKind::GrayScale => {
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                r = lum;
                g = lum;
                b = lum;
            }
            ImageEffectKind::BlackWhite | ImageEffectKind::Pattern8x8 => {
                let lum = 0.299 * r + 0.587 * g + 0.114 * b;
                let bw = if lum >= 128.0 { 255.0 } else { 0.0 };
                r = bw;
                g = bw;
                b = bw;
            }
        }

        if bright.abs() > 0.5 || contrast.abs() > 0.5 {
            r = (r * slope + offset).clamp(0.0, 255.0);
            g = (g * slope + offset).clamp(0.0, 255.0);
            b = (b * slope + offset).clamp(0.0, 255.0);
        }

        let na = (f32::from(a) * alpha_scale).round().clamp(0.0, 255.0) as u8;
        *px = tiny_skia::ColorU8::from_rgba(r as u8, g as u8, b as u8, na).premultiply();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::{PAINT_IR_SCHEMA_VERSION, PaintLayer, ReplayPlane};

    #[test]
    fn png_renders_gradient_hatch_rotated_text_clip_and_culls_off_canvas_ops() {
        let view = ViewportRect::from_xywh(0.0, 0.0, 200.0, 150.0);
        let off_canvas = PaintOp::FillRect {
            x: 500.0,
            y: 500.0,
            width: 50.0,
            height: 50.0,
            color: ColorRef::rgb(255, 0, 0),
        };
        let on_canvas = PaintOp::FillRect {
            x: 10.0,
            y: 10.0,
            width: 50.0,
            height: 50.0,
            color: ColorRef::rgb(255, 0, 0),
        };
        assert!(!op_intersects_viewport(&off_canvas, view));
        assert!(op_intersects_viewport(&on_canvas, view));

        let tree = PageLayerTree {
            schema_version: PAINT_IR_SCHEMA_VERSION,
            revision: 1,
            page_index: 0,
            width_px: 200.0,
            height_px: 150.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![
                    PaintOp::FillGradient {
                        x: 10.0,
                        y: 10.0,
                        width: 80.0,
                        height: 40.0,
                        angle_deg: 0.0,
                        stops: vec![
                            (0.0, ColorRef::rgb(255, 0, 0)),
                            (1.0, ColorRef::rgb(0, 0, 255)),
                        ],
                    },
                    PaintOp::FillHatch {
                        x: 100.0,
                        y: 10.0,
                        width: 80.0,
                        height: 40.0,
                        style: HatchStyle::CrossDiagonal,
                        fg: ColorRef::rgb(20, 20, 20),
                        bg: Some(ColorRef::rgb(240, 240, 240)),
                    },
                    PaintOp::ClipRectPush {
                        x: 10.0,
                        y: 60.0,
                        width: 40.0,
                        height: 40.0,
                    },
                    // Intentionally wider than clip rect: pixels right of x=50 must stay white!
                    PaintOp::FillRect {
                        x: 10.0,
                        y: 60.0,
                        width: 120.0,
                        height: 40.0,
                        color: ColorRef::rgb(0, 128, 0),
                    },
                    PaintOp::ClipPop,
                    PaintOp::RotatedTextRun {
                        x: 160.0,
                        y: 80.0,
                        text: "HI".to_string(),
                        font_family: "sans-serif".to_string(),
                        font_size_px: 14.0,
                        bold: true,
                        italic: false,
                        underline: false,
                        strikeout: false,
                        color: ColorRef::BLACK,
                        width_px: 18.0,
                        angle_deg: 90.0,
                    },
                    off_canvas,
                ],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        };

        let png_bytes = render_page_png(&tree, 96.0).expect("render png");
        let decoded = Pixmap::decode_png(&png_bytes).expect("decode rendered png");

        // Gradient left side is reddish, right side is bluish
        let p_left = decoded.pixel(15, 25).unwrap();
        let p_right = decoded.pixel(85, 25).unwrap();
        assert!(
            p_left.red() > p_left.blue(),
            "Left of gradient should be reddish"
        );
        assert!(
            p_right.blue() > p_right.red(),
            "Right of gradient should be bluish"
        );

        // Clip mask keeps green inside x=[10..50) and white outside at x=80, y=80
        let p_in = decoded.pixel(25, 80).unwrap();
        let p_out = decoded.pixel(80, 80).unwrap();
        assert!(
            p_in.green() > 100 && p_in.red() < 20,
            "Inside clip must be green"
        );
        assert_eq!(
            (p_out.red(), p_out.green(), p_out.blue()),
            (255, 255, 255),
            "Outside clip must stay white"
        );
    }

    #[test]
    fn png_v2_rasterizes_curves_vector_clips_gradients_hatches_and_blends() {
        let mut page = PaintPage::new(0, 240.0, 200.0);
        let arena = ResourceArena::new();

        // 1. Linear gradient on top-left
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 10.0,
                    width: 80.0,
                    height: 40.0,
                },
                brush: PaintBrush::LinearGradient {
                    x0: 10.0,
                    y0: 30.0,
                    x1: 90.0,
                    y1: 30.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                    ],
                    spread: PaintSpreadMode::Pad,
                },
            },
        );

        // 2. Radial gradient on top-right
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 110.0,
                    y: 10.0,
                    width: 60.0,
                    height: 60.0,
                },
                brush: PaintBrush::RadialGradient {
                    cx: 140.0,
                    cy: 40.0,
                    r: 30.0,
                    fx: 140.0,
                    fy: 40.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(0, 220, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 220)),
                    ],
                    spread: PaintSpreadMode::Pad,
                },
            },
        );

        // 3. Conical + Square gradients
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 180.0,
                    y: 10.0,
                    width: 40.0,
                    height: 40.0,
                },
                brush: PaintBrush::ConicalGradient {
                    cx: 200.0,
                    cy: 30.0,
                    start_angle: 0.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                        PaintGradientStop::new(0.5, PaintColor::rgb(0, 255, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                    ],
                },
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 180.0,
                    y: 60.0,
                    width: 40.0,
                    height: 40.0,
                },
                brush: PaintBrush::SquareGradient {
                    rect: RectPx {
                        x: 180.0,
                        y: 60.0,
                        width: 40.0,
                        height: 40.0,
                    },
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 255, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(128, 0, 128)),
                    ],
                },
            },
        );

        // 4. Even-odd circular vector clip path (outer circle - inner hole)
        let mut donut_clip = VectorPath::from_ellipse(50.0, 110.0, 35.0, 35.0);
        let hole = VectorPath::from_ellipse(50.0, 110.0, 15.0, 15.0);
        donut_clip.verbs.extend(hole.verbs);
        page.tree.push_node(
            PaintPlane::FlowContent,
            LayerNode::Clip {
                shape: ClipShape::VectorPath {
                    path: donut_clip,
                    fill_rule: PaintFillRule::EvenOdd,
                },
                child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                    rect: RectPx {
                        x: 10.0,
                        y: 70.0,
                        width: 80.0,
                        height: 80.0,
                    },
                    brush: PaintBrush::Solid(PaintColor::rgb(20, 180, 20)),
                }])),
            },
        );

        // 5. Multiply blend mode over red background -> dark overlap
        page.tree.push_node(
            PaintPlane::FloatOverlay,
            LayerNode::leaf(vec![PaintCommand::FillRect {
                rect: RectPx {
                    x: 110.0,
                    y: 90.0,
                    width: 50.0,
                    height: 50.0,
                },
                brush: PaintBrush::Solid(PaintColor::rgb(255, 0, 0)),
            }]),
        );
        page.tree.push_node(
            PaintPlane::FloatOverlay,
            LayerNode::Opacity {
                opacity: 1.0,
                blend_mode: PaintBlendMode::Multiply,
                child: Box::new(LayerNode::leaf(vec![PaintCommand::FillRect {
                    rect: RectPx {
                        x: 120.0,
                        y: 100.0,
                        width: 30.0,
                        height: 30.0,
                    },
                    brush: PaintBrush::Solid(PaintColor::rgb(0, 0, 255)),
                }])),
            },
        );

        // 6. Hatch fill + stroked cubic curve
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 155.0,
                    width: 80.0,
                    height: 35.0,
                },
                brush: PaintBrush::HatchPattern {
                    kind: HatchStyle::CrossDiagonal,
                    fg: PaintColor::rgb(20, 20, 20),
                    bg: Some(PaintColor::rgb(240, 240, 240)),
                    spacing_pt: 5.0,
                    line_width_pt: 0.7,
                },
            },
        );

        let png_a = render_paint_page_to_png(&page, &arena, 96.0).expect("render v2 png");
        let png_b = render_paint_page_to_png(&page, &arena, 96.0).expect("render v2 png 2");
        assert_eq!(
            png_a, png_b,
            "Paint IR v2 PNG output must be byte-deterministic"
        );

        let decoded = Pixmap::decode_png(&png_a).expect("decode png");
        // Linear gradient: left reddish, right bluish
        let p_lin_l = decoded.pixel(15, 30).unwrap();
        let p_lin_r = decoded.pixel(85, 30).unwrap();
        assert!(p_lin_l.red() > p_lin_l.blue());
        assert!(p_lin_r.blue() > p_lin_r.red());

        // Radial gradient: center greenish, outer edge bluish
        let p_rad_c = decoded.pixel(140, 40).unwrap();
        let p_rad_e = decoded.pixel(112, 40).unwrap();
        assert!(p_rad_c.green() > p_rad_c.blue());
        assert!(p_rad_e.blue() > p_rad_e.green());

        // Square gradient: center yellow, edge purple
        let p_sq_c = decoded.pixel(200, 80).unwrap();
        let p_sq_e = decoded.pixel(181, 80).unwrap();
        assert!(p_sq_c.red() > 200 && p_sq_c.green() > 200);
        assert!(p_sq_e.blue() > p_sq_e.green());

        // Even-odd vector clip: ring at (75, 110) is green, center hole at (50, 110) stays white!
        let p_ring = decoded.pixel(75, 110).unwrap();
        let p_hole = decoded.pixel(50, 110).unwrap();
        assert!(p_ring.green() > 140 && p_ring.red() < 50);
        assert_eq!(
            (p_hole.red(), p_hole.green(), p_hole.blue()),
            (255, 255, 255)
        );

        // Multiply red * blue -> black (0, 0, 0)
        let p_mul = decoded.pixel(135, 115).unwrap();
        assert!(p_mul.red() < 15 && p_mul.green() < 15 && p_mul.blue() < 15);
    }

    #[test]
    fn png_v2_enforces_pixel_budget_guard_and_renders_text_decorations() {
        let huge_page = PaintPage::new(0, 10_000.0, 10_000.0);
        let arena = ResourceArena::new();
        let err = render_paint_page_to_png(&huge_page, &arena, 96.0);
        assert!(
            err.is_err(),
            "100M px canvas must be rejected by 64M pixel budget guard"
        );

        let mut page = PaintPage::new(0, 200.0, 100.0);
        let decos = TextDecorations {
            underline: Some(crate::paint::UnderlineSpec {
                style: UnderlineStyle::Wave,
                color: Some(PaintColor::rgb(220, 38, 38)),
                position: UnderlinePosition::Bottom,
            }),
            sym_marks: vec![SymMarkPosition {
                x: 40.0,
                y: 25.0,
                kind: SymMarkKind::DotAbove,
                size_px: 6.0,
                color: Some(PaintColor::rgb(220, 38, 38)),
            }],
            shadow: Some(crate::paint::TextShadow {
                kind: TextShadowKind::Drop,
                offset_x_px: 2.0,
                offset_y_px: 2.0,
                color: PaintColor::rgba(0, 0, 0, 128),
            }),
            rotated: Some(crate::paint::RotatedText {
                angle_deg: 10.0,
                pivot_x: 20.0,
                pivot_y: 50.0,
            }),
            ..TextDecorations::default()
        };
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawText {
                x: 20.0,
                y: 50.0,
                text: "TEST".to_string(),
                font_family: "sans-serif".to_string(),
                font_resource_id: None,
                font_size_px: 18.0,
                bold: true,
                italic: true,
                color: PaintColor::BLACK,
                width_px: 60.0,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(decos),
                source_id: None,
                editor_only: false,
            },
        );
        let png = render_paint_page_to_png(&page, &arena, 96.0).expect("render decorated text");
        let decoded = Pixmap::decode_png(&png).expect("decode png");
        // Verify non-white ink pixels exist from text + SymMark + wave underline
        let non_white = decoded
            .pixels()
            .iter()
            .filter(|p| p.red() < 250 || p.green() < 250 || p.blue() < 250)
            .count();
        assert!(
            non_white > 50,
            "Expected visible ink pixels, found {non_white}"
        );
        assert!(png_capabilities().is_self_consistent());
    }

    #[test]
    fn png_v2_scissor_cliprect_fast_path_allocates_zero_masks() {
        let mut page = PaintPage::new(0, 160.0, 120.0);
        let arena = ResourceArena::new();

        // Nested axis-aligned ClipRects: outer [20..120, 10..100], inner [40..80, 20..70]
        let inner = LayerNode::Clip {
            shape: ClipShape::Rect(RectPx {
                x: 40.0,
                y: 20.0,
                width: 40.0,
                height: 50.0,
            }),
            child: Box::new(LayerNode::leaf(vec![
                PaintCommand::FillRect {
                    rect: RectPx {
                        x: 0.0,
                        y: 0.0,
                        width: 160.0,
                        height: 120.0,
                    },
                    brush: PaintBrush::Solid(PaintColor::rgb(20, 140, 230)),
                },
                // Also test an overflowing diagonal stroke crossing the scissor edge
                PaintCommand::StrokeLine {
                    x1: 10.0,
                    y1: 10.0,
                    x2: 150.0,
                    y2: 110.0,
                    stroke: StrokeStyle::solid(3.0),
                    color: PaintColor::rgb(220, 20, 20),
                    border_style: BorderLineStyle::Solid,
                },
            ])),
        };
        let outer = LayerNode::Clip {
            shape: ClipShape::Rect(RectPx {
                x: 20.0,
                y: 10.0,
                width: 100.0,
                height: 90.0,
            }),
            child: Box::new(inner),
        };
        page.tree.push_node(PaintPlane::FlowContent, outer);

        let (png, stats) =
            render_scene_tree_to_png_with_stats(&page.tree, &arena, 96.0, MAX_PNG_PIXELS)
                .expect("render scissor clip");
        assert_eq!(
            stats.scissor_clips, 2,
            "Both nested ClipRects must hit the zero-alloc scissor fast path"
        );
        assert_eq!(
            stats.mask_allocations, 0,
            "Axis-aligned ClipRects must allocate ZERO full-canvas Masks"
        );

        let decoded = Pixmap::decode_png(&png).expect("decode scissor png");
        // Inside intersection [40..80, 20..70]: blue fill (or red stroke)
        let p_in = decoded.pixel(50, 50).unwrap();
        assert!(p_in.blue() > 180 || p_in.red() > 180);
        // Outside inner clip at (30, 50) and (90, 50): strictly white!
        for (px, py) in [(30, 50), (90, 50), (50, 12), (50, 85)] {
            let p_out = decoded.pixel(px, py).unwrap();
            assert_eq!(
                (p_out.red(), p_out.green(), p_out.blue()),
                (255, 255, 255),
                "Pixel ({px},{py}) outside scissor intersection must stay white"
            );
        }
    }

    #[test]
    fn png_v2_procedural_conical_square_shaders_and_supersampled_hatch() {
        let mut page = PaintPage::new(0, 200.0, 100.0);
        let arena = ResourceArena::new();

        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 10.0,
                    y: 10.0,
                    width: 50.0,
                    height: 50.0,
                },
                brush: PaintBrush::ConicalGradient {
                    cx: 35.0,
                    cy: 35.0,
                    start_angle: 0.0,
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 0, 0)),
                        PaintGradientStop::new(0.5, PaintColor::rgb(0, 255, 0)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 255)),
                    ],
                },
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 70.0,
                    y: 10.0,
                    width: 50.0,
                    height: 50.0,
                },
                brush: PaintBrush::SquareGradient {
                    rect: RectPx {
                        x: 70.0,
                        y: 10.0,
                        width: 50.0,
                        height: 50.0,
                    },
                    stops: vec![
                        PaintGradientStop::new(0.0, PaintColor::rgb(255, 255, 255)),
                        PaintGradientStop::new(1.0, PaintColor::rgb(0, 0, 200)),
                    ],
                },
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::FillRect {
                rect: RectPx {
                    x: 130.0,
                    y: 10.0,
                    width: 60.0,
                    height: 60.0,
                },
                brush: PaintBrush::HatchPattern {
                    kind: HatchStyle::Slash,
                    fg: PaintColor::rgb(0, 0, 0),
                    bg: Some(PaintColor::rgb(255, 255, 255)),
                    spacing_pt: 6.0,
                    line_width_pt: 0.8,
                },
            },
        );

        let (png, stats) =
            render_scene_tree_to_png_with_stats(&page.tree, &arena, 96.0, MAX_PNG_PIXELS)
                .expect("render procedural shaders + hatch");
        assert_eq!(stats.procedural_gradients, 2);
        assert_eq!(stats.supersampled_hatches, 1);
        assert_eq!(
            stats.mask_allocations, 0,
            "Axis-aligned procedural gradients and tiled hatches must not allocate full-canvas Masks"
        );

        let decoded = Pixmap::decode_png(&png).expect("decode shader png");
        // Square gradient center is bright white, outer border is dark blue
        let sq_c = decoded.pixel(95, 35).unwrap();
        let sq_e = decoded.pixel(71, 35).unwrap();
        assert!(sq_c.red() > 240 && sq_c.green() > 240);
        assert!(sq_e.blue() > 160 && sq_e.red() < 40);

        // Supersampled diagonal hatch produces both dark foreground and intermediate AA gray pixels
        let mut has_dark = false;
        let mut has_aa_gray = false;
        for py in 12..68 {
            for px in 132..188 {
                let p = decoded.pixel(px, py).unwrap();
                if p.red() < 80 {
                    has_dark = true;
                } else if p.red() > 80 && p.red() < 245 {
                    has_aa_gray = true;
                }
            }
        }
        assert!(
            has_dark && has_aa_gray,
            "2× supersampled diagonal hatch must have crisp anti-aliased edge coverage"
        );
    }

    #[test]
    fn png_v2_mipmap_box_downsampling_prevents_high_frequency_aliasing() {
        // Build a 128×128 1px black/white checkerboard PNG (worst case for nearest/bilinear aliasing)
        let mut checker = Pixmap::new(128, 128).expect("checker pixmap");
        for y in 0..128u32 {
            for x in 0..128u32 {
                let c = if (x + y) % 2 == 0 { 0u8 } else { 255u8 };
                checker.pixels_mut()[(y * 128 + x) as usize] =
                    tiny_skia::ColorU8::from_rgba(c, c, c, 255).premultiply();
            }
        }
        let checker_png = checker.encode_png().expect("encode checker");

        let mut arena = ResourceArena::new();
        let img_id = arena.insert_image("image/png", checker_png, Some(128), Some(128));
        let mut page = PaintPage::new(0, 64.0, 64.0);
        // Draw 128×128 image at 16×16 target (8× downscale -> triggers mipmap pyramid!)
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::DrawImage {
                rect: RectPx {
                    x: 8.0,
                    y: 8.0,
                    width: 16.0,
                    height: 16.0,
                },
                resource_id: img_id,
                source_crop: None,
                opacity: 1.0,
                effect: ImageEffectSpec::default(),
            },
        );

        let (png, stats) =
            render_scene_tree_to_png_with_stats(&page.tree, &arena, 96.0, MAX_PNG_PIXELS)
                .expect("render mipmap downsampled image");
        assert_eq!(
            stats.mipmap_downsamples, 1,
            "128×128 -> 16×16 image (>2× downscale) must use box/mipmap downsampling"
        );
        let decoded = Pixmap::decode_png(&png).expect("decode mipmap png");
        let center = decoded.pixel(16, 16).unwrap();
        assert!(
            (110..=145).contains(&center.red()),
            "Box-filtered checkerboard must average cleanly to mid-gray (~128), got {}",
            center.red()
        );
    }

    #[test]
    fn png_hairline_axis_aligned_strokes_snap_to_crisp_single_pixel() {
        use crate::paint::{PageLayerTree, PaintLayer, PaintOp, PathCmd, ReplayPlane};

        // 1. V1 PaintOp::StrokeLine & PaintOp::StrokePath axis-aligned hairlines (0.45px)
        let mut tree = PageLayerTree {
            schema_version: 1,
            revision: 1,
            page_index: 0,
            width_px: 64.0,
            height_px: 64.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![
                    PaintOp::StrokeLine {
                        x1: 10.39,
                        y1: 20.04,
                        x2: 50.39,
                        y2: 20.04,
                        width: 0.45,
                        color: ColorRef::BLACK,
                        style: BorderLineKind::Solid,
                    },
                    PaintOp::StrokeLine {
                        x1: 10.39,
                        y1: 20.04,
                        x2: 10.39,
                        y2: 50.04,
                        width: 0.45,
                        color: ColorRef::BLACK,
                        style: BorderLineKind::Solid,
                    },
                    PaintOp::StrokePath {
                        cmds: vec![
                            PathCmd::MoveTo { x: 24.1, y: 30.1 },
                            PathCmd::LineTo { x: 44.1, y: 30.1 },
                            PathCmd::LineTo { x: 44.1, y: 46.1 },
                            PathCmd::LineTo { x: 24.1, y: 46.1 },
                            PathCmd::Close,
                        ],
                        width: 0.5,
                        color: ColorRef::BLACK,
                    },
                ],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        };
        let v1_png = render_page_png(&tree, 96.0).expect("render v1 hairline png");
        let v1_pm = Pixmap::decode_png(&v1_png).expect("decode v1 png");
        // Horizontal line at y=20.04 snaps cleanly onto row 20 only (rows 19 and 21 remain white).
        assert_eq!(v1_pm.pixel(30, 19).unwrap().red(), 255);
        assert_eq!(v1_pm.pixel(30, 20).unwrap().red(), 0);
        assert_eq!(v1_pm.pixel(30, 21).unwrap().red(), 255);
        // Vertical line at x=10.39 snaps cleanly onto col 10 only.
        assert_eq!(v1_pm.pixel(9, 35).unwrap().red(), 255);
        assert_eq!(v1_pm.pixel(10, 35).unwrap().red(), 0);
        assert_eq!(v1_pm.pixel(11, 35).unwrap().red(), 255);
        // Rectilinear StrokePath snaps cleanly onto row 30.
        assert_eq!(v1_pm.pixel(34, 29).unwrap().red(), 255);
        assert_eq!(v1_pm.pixel(34, 30).unwrap().red(), 0);
        assert_eq!(v1_pm.pixel(34, 31).unwrap().red(), 255);
        tree.layers.clear();

        // 2. V2 PaintCommand::StrokeLine axis-aligned hairlines
        let arena = ResourceArena::new();
        let mut page = PaintPage::new(0, 64.0, 64.0);
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokeLine {
                x1: 8.2,
                y1: 16.04,
                x2: 56.2,
                y2: 16.04,
                stroke: StrokeStyle::solid(0.45),
                color: PaintColor::BLACK,
                border_style: BorderLineStyle::Solid,
            },
        );
        page.tree.push_command(
            PaintPlane::FlowContent,
            PaintCommand::StrokeLine {
                x1: 12.39,
                y1: 24.0,
                x2: 12.39,
                y2: 56.0,
                stroke: StrokeStyle::solid(0.45),
                color: PaintColor::BLACK,
                border_style: BorderLineStyle::Solid,
            },
        );
        let (v2_png, _) =
            render_scene_tree_to_png_with_stats(&page.tree, &arena, 96.0, MAX_PNG_PIXELS)
                .expect("render v2 hairline png");
        let v2_pm = Pixmap::decode_png(&v2_png).expect("decode v2 png");
        assert_eq!(v2_pm.pixel(30, 15).unwrap().red(), 255);
        assert_eq!(v2_pm.pixel(30, 16).unwrap().red(), 0);
        assert_eq!(v2_pm.pixel(30, 17).unwrap().red(), 255);
        assert_eq!(v2_pm.pixel(11, 40).unwrap().red(), 255);
        assert_eq!(v2_pm.pixel(12, 40).unwrap().red(), 0);
        assert_eq!(v2_pm.pixel(13, 40).unwrap().red(), 255);
    }

    #[test]
    fn embedded_bmp_and_jpeg_images_render_into_png_and_pdf_and_a4_matches_96dpi() {
        use base64::Engine as _;

        // 1. Minimal valid 2x2 24-bit uncompressed BMP (solid crimson #DC143C)
        let mut bmp: Vec<u8> = Vec::new();
        let file_size: u32 = 14 + 40 + 16; // 2 rows * 8 bytes (6 bytes + 2 pad)
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&file_size.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes());
        bmp.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        bmp.extend_from_slice(&2i32.to_le_bytes()); // width
        bmp.extend_from_slice(&2i32.to_le_bytes()); // height
        bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
        bmp.extend_from_slice(&24u16.to_le_bytes()); // bpp
        bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        bmp.extend_from_slice(&16u32.to_le_bytes()); // image size
        bmp.extend_from_slice(&2835i32.to_le_bytes());
        bmp.extend_from_slice(&2835i32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        for _row in 0..2 {
            // BGR order: B=0x3C, G=0x14, R=0xDC
            bmp.extend_from_slice(&[0x3C, 0x14, 0xDC, 0x3C, 0x14, 0xDC, 0x00, 0x00]);
        }

        let b64 = base64::engine::general_purpose::STANDARD.encode(&bmp);
        let tree = PageLayerTree {
            schema_version: 1,
            revision: 1,
            page_index: 0,
            width_px: 64.0,
            height_px: 64.0,
            layers: vec![PaintLayer {
                plane: ReplayPlane::Body,
                ops: vec![PaintOp::DrawImage {
                    x: 8.0,
                    y: 8.0,
                    width: 32.0,
                    height: 32.0,
                    mime: "image/bmp".to_string(),
                    data_base64: b64,
                }],
            }],
            debug_ops: Vec::new(),
            text_ir_v2: Vec::new(),
        };

        let png_bytes = render_page_png(&tree, 96.0).expect("render BMP DrawImage to PNG");
        let pm = Pixmap::decode_png(&png_bytes).expect("decode rendered PNG");
        let px = pm.pixel(24, 24).expect("center pixel");
        assert_eq!(px.red(), 0xDC);
        assert_eq!(px.green(), 0x14);
        assert_eq!(px.blue(), 0x3C);

        let pdf_bytes = crate::renderer::pdf::render_pdf_bytes_with_options(&[tree], true);
        let pdf_str = String::from_utf8_lossy(&pdf_bytes);
        assert!(
            pdf_str.contains("/Subtype /Image"),
            "BMP DrawImage must emit a PDF Image XObject"
        );

        // 2. Real tracked JPEG fixture (`external/hwpxlib_simple_picture.hwpx`) must paint non-zero ink
        let jpg_fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/samples/external/hwpxlib_simple_picture.hwpx");
        if jpg_fixture.is_file() {
            let doc = crate::parse_file(&jpg_fixture).expect("parse hwpxlib_simple_picture.hwpx");
            let pages = crate::renderer::pagination::paginate_document(&doc);
            assert_eq!(pages.len(), 1);
            let trees: Vec<PageLayerTree> = pages
                .iter()
                .map(|p| crate::paint::build_page_layer_tree(p, 1))
                .collect();
            let png0 = render_page_png(&trees[0], 96.0).expect("render JPEG fixture");
            let pm = Pixmap::decode_png(&png0).expect("decode JPEG fixture PNG");
            // ISO A4 @ 96 DPI ceiling matches Poppler pdftoppm (`794x1123`)
            assert_eq!((pm.width(), pm.height()), (794, 1123));
            let non_white = pm
                .pixels()
                .iter()
                .filter(|p| p.red() < 245 || p.green() < 245 || p.blue() < 245)
                .count();
            assert!(
                non_white > 1000,
                "embedded JPEG fixture must render >1000 visible ink pixels, got {non_white}"
            );
            let pdf = crate::renderer::pdf::render_pdf_bytes_with_options(&trees, true);
            assert!(
                String::from_utf8_lossy(&pdf).contains("/Subtype /Image"),
                "embedded JPEG fixture must emit a PDF Image XObject"
            );
        }
    }
}

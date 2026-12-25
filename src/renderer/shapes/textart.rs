//! `TextArtShape` (WordArt) glyph-along-path & envelope warp renderer.
//!
//! Extracts vector glyph outlines (via `font_metrics::outline_text_run_styled`, with a
//! deterministic geometric fallback so every glyph renders even without system fonts),
//! normalizes all contours to unit parameter space `(u, v) ∈ [0, 1] × [0, 1]`, subdivides
//! long straight edges for smooth curved warps, applies analytical envelope mapping for
//! Straight, ArchUp, ArchDown, Circle, Wave, Slant (Parallelogram), Trapezoid, Chevron,
//! Fade, Triangle, and Inflate/Deflate presets, and emits shadow + fill + outline Paint IR v2.

use crate::model::shapes::{
    ShapeBorderLine, ShapeShadow, ShapeShadowType, TextArtAlign, TextArtShape, TextArtShapeType,
};
use crate::paint::{
    FillRule, LayerNode, PaintBrush, PaintColor, PaintCommand, PathVerb, SemanticRole, StrokeStyle,
    VectorPath,
};
use crate::renderer::font_metrics;
use crate::units::RectPx;
use std::f64::consts::{PI, TAU};

/// Extended warp preset covering all [`TextArtShapeType`] variants plus explicit
/// `Straight`, `Slant`, `Inflate`, and `Deflate` envelopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextArtWarp {
    Straight,
    Parallelogram,
    InvertedParallelogram,
    TopTrapezoid,
    BottomTrapezoid,
    ArchUp,
    ArchDown,
    Circle,
    Wave1,
    Wave2,
    ChevronUp,
    ChevronDown,
    FadeRight,
    FadeLeft,
    FadeUp,
    FadeDown,
    TriangleUp,
    TriangleDown,
    Inflate,
    Deflate,
}

impl TextArtWarp {
    pub const fn from_shape_type(shape_type: TextArtShapeType) -> Self {
        match shape_type {
            TextArtShapeType::Parallelogram => Self::Parallelogram,
            TextArtShapeType::InvertedParallelogram => Self::InvertedParallelogram,
            TextArtShapeType::TopTrapezoid => Self::TopTrapezoid,
            TextArtShapeType::BottomTrapezoid => Self::BottomTrapezoid,
            TextArtShapeType::ArchUp => Self::ArchUp,
            TextArtShapeType::ArchDown => Self::ArchDown,
            TextArtShapeType::Circle => Self::Circle,
            TextArtShapeType::Wave1 => Self::Wave1,
            TextArtShapeType::Wave2 => Self::Wave2,
            TextArtShapeType::ChevronUp => Self::ChevronUp,
            TextArtShapeType::ChevronDown => Self::ChevronDown,
            TextArtShapeType::FadeRight => Self::FadeRight,
            TextArtShapeType::FadeLeft => Self::FadeLeft,
            TextArtShapeType::FadeUp => Self::FadeUp,
            TextArtShapeType::FadeDown => Self::FadeDown,
            TextArtShapeType::TriangleUp => Self::TriangleUp,
            TextArtShapeType::TriangleDown => Self::TriangleDown,
            TextArtShapeType::Custom(0) => Self::Straight,
            TextArtShapeType::Custom(1) => Self::Inflate,
            TextArtShapeType::Custom(2) => Self::Deflate,
            TextArtShapeType::Custom(_) => Self::Straight,
        }
    }

    pub const fn is_curved(self) -> bool {
        matches!(
            self,
            Self::ArchUp
                | Self::ArchDown
                | Self::Circle
                | Self::Wave1
                | Self::Wave2
                | Self::Inflate
                | Self::Deflate
        )
    }
}

/// Map normalized glyph coordinates `(u, v) ∈ [0, 1] × [0, 1]` into destination `bounds`
/// using the selected [`TextArtWarp`] envelope.
pub fn warp_point(warp: TextArtWarp, u: f64, v: f64, bounds: RectPx) -> (f64, f64) {
    let u = u.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let x0 = bounds.x;
    let y0 = bounds.y;
    let w = bounds.width.max(1.0);
    let h = bounds.height.max(1.0);

    match warp {
        TextArtWarp::Straight => (x0 + u * w, y0 + v * h),
        TextArtWarp::Parallelogram => {
            let slant = 0.22;
            let x = x0 + (u * (1.0 - slant) + (1.0 - v) * slant) * w;
            (x, y0 + v * h)
        }
        TextArtWarp::InvertedParallelogram => {
            let slant = 0.22;
            let x = x0 + (u * (1.0 - slant) + v * slant) * w;
            (x, y0 + v * h)
        }
        TextArtWarp::TopTrapezoid => {
            let inset = (1.0 - v) * 0.18;
            let x = x0 + (inset + u * (1.0 - 2.0 * inset)) * w;
            (x, y0 + v * h)
        }
        TextArtWarp::BottomTrapezoid => {
            let inset = v * 0.18;
            let x = x0 + (inset + u * (1.0 - 2.0 * inset)) * w;
            (x, y0 + v * h)
        }
        TextArtWarp::ArchUp => {
            // Upper 180° semicircular arch centered at bottom middle
            let cx = x0 + w * 0.5;
            let cy = y0 + h;
            let outer_rx = w * 0.5;
            let outer_ry = h;
            let inner_rx = w * 0.26;
            let inner_ry = h * 0.52;
            let theta = PI * (1.0 - u); // PI (left) -> 0 (right)
            let rx = outer_rx + (inner_rx - outer_rx) * v;
            let ry = outer_ry + (inner_ry - outer_ry) * v;
            (cx + rx * theta.cos(), cy - ry * theta.sin())
        }
        TextArtWarp::ArchDown => {
            // Lower 180° semicircular arch centered at top middle
            let cx = x0 + w * 0.5;
            let cy = y0;
            let outer_rx = w * 0.5;
            let outer_ry = h;
            let inner_rx = w * 0.26;
            let inner_ry = h * 0.52;
            let theta = PI * (1.0 - u);
            let rx = inner_rx + (outer_rx - inner_rx) * v;
            let ry = inner_ry + (outer_ry - inner_ry) * v;
            (cx + rx * theta.cos(), cy + ry * theta.sin())
        }
        TextArtWarp::Circle => {
            // Full 360° ring clockwise starting from top (-PI/2)
            let cx = x0 + w * 0.5;
            let cy = y0 + h * 0.5;
            let outer_rx = w * 0.5;
            let outer_ry = h * 0.5;
            let inner_rx = w * 0.26;
            let inner_ry = h * 0.26;
            let theta = -std::f64::consts::FRAC_PI_2 + u * TAU;
            let rx = outer_rx + (inner_rx - outer_rx) * v;
            let ry = outer_ry + (inner_ry - outer_ry) * v;
            (cx + rx * theta.cos(), cy + ry * theta.sin())
        }
        TextArtWarp::Wave1 => {
            let amp = h * 0.18;
            let dy = (u * TAU).sin() * amp;
            let y = y0 + amp + v * (h - 2.0 * amp) + dy;
            (x0 + u * w, y)
        }
        TextArtWarp::Wave2 => {
            let amp = h * 0.16;
            let dy = (u * TAU * 2.0).sin() * amp;
            let y = y0 + amp + v * (h - 2.0 * amp) + dy;
            (x0 + u * w, y)
        }
        TextArtWarp::ChevronUp => {
            let lift = (1.0 - (2.0 * u - 1.0).abs()) * h * 0.26;
            let y = y0 + (h * 0.26 - lift) + v * (h * 0.74);
            (x0 + u * w, y)
        }
        TextArtWarp::ChevronDown => {
            let drop = (1.0 - (2.0 * u - 1.0).abs()) * h * 0.26;
            let y = y0 + drop + v * (h * 0.74);
            (x0 + u * w, y)
        }
        TextArtWarp::FadeRight => {
            let scale = 1.0 - 0.55 * u;
            let top = 0.5 * (1.0 - scale);
            (x0 + u * w, y0 + (top + v * scale) * h)
        }
        TextArtWarp::FadeLeft => {
            let scale = 0.45 + 0.55 * u;
            let top = 0.5 * (1.0 - scale);
            (x0 + u * w, y0 + (top + v * scale) * h)
        }
        TextArtWarp::FadeUp => {
            let scale = 0.45 + 0.55 * v;
            let left = 0.5 * (1.0 - scale);
            (x0 + (left + u * scale) * w, y0 + v * h)
        }
        TextArtWarp::FadeDown => {
            let scale = 1.0 - 0.55 * v;
            let left = 0.5 * (1.0 - scale);
            (x0 + (left + u * scale) * w, y0 + v * h)
        }
        TextArtWarp::TriangleUp => {
            let top = (2.0 * u - 1.0).abs() * 0.65;
            (x0 + u * w, y0 + (top + v * (1.0 - top)) * h)
        }
        TextArtWarp::TriangleDown => {
            let bot = 1.0 - (2.0 * u - 1.0).abs() * 0.65;
            (x0 + u * w, y0 + (v * bot) * h)
        }
        TextArtWarp::Inflate => {
            // Bulge outward vertically at center `u = 0.5`
            let bulge = (u * PI).sin() * 0.24;
            let top = 0.24 - bulge;
            let bot = 0.76 + bulge;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
        TextArtWarp::Deflate => {
            // Pinch inward vertically at center `u = 0.5`
            let pinch = (u * PI).sin() * 0.24;
            let top = pinch;
            let bot = 1.0 - pinch;
            (x0 + u * w, y0 + (top + v * (bot - top)) * h)
        }
    }
}

/// Build the warped [`VectorPath`] for a [`TextArtShape`] fitted into `bounds`.
pub fn build_textart_path(textart: &TextArtShape, bounds: RectPx) -> VectorPath {
    build_textart_path_with_warp(
        textart,
        TextArtWarp::from_shape_type(textart.shape_type),
        bounds,
    )
}

/// Build the warped [`VectorPath`] using an explicit [`TextArtWarp`] envelope.
pub fn build_textart_path_with_warp(
    textart: &TextArtShape,
    warp: TextArtWarp,
    bounds: RectPx,
) -> VectorPath {
    let raw_lines: Vec<&str> = if textart.text.is_empty() {
        Vec::new()
    } else {
        textart.text.lines().collect()
    };
    if raw_lines.is_empty() || bounds.width <= 0.0 || bounds.height <= 0.0 {
        return VectorPath::new();
    }

    let bold = textart.font_style.to_ascii_lowercase().contains("bold");
    let ref_font_sz = 64.0;
    let spacing_pct = (textart.char_spacing.clamp(-50, 200)) as i16;
    let line_step_ratio = if textart.line_spacing > 0 {
        (f64::from(textart.line_spacing) / 100.0).clamp(0.8, 2.5)
    } else {
        1.2
    };
    let line_h = ref_font_sz * line_step_ratio;

    // Extract raw outlines per line (with deterministic fallback box/stroke glyphs if font lacks outline).
    let mut line_paths: Vec<(VectorPath, f64)> = Vec::with_capacity(raw_lines.len());
    let mut max_line_w = 1.0f64;

    for (line_idx, line) in raw_lines.iter().enumerate() {
        let baseline_y = (line_idx as f64) * line_h + ref_font_sz * 0.85;
        let (cmds, adv) = font_metrics::outline_text_run_styled(
            line,
            0.0,
            baseline_y,
            ref_font_sz,
            bold,
            100,
            spacing_pct,
        );
        let (path, width) = if !cmds.is_empty() {
            (VectorPath::from_path_cmds(&cmds), adv.max(1.0))
        } else {
            build_fallback_text_path(line, baseline_y, ref_font_sz)
        };
        max_line_w = max_line_w.max(width);
        line_paths.push((path, width));
    }

    // Align lines horizontally and combine into a unified raw path before unit normalization.
    let mut combined = VectorPath::new();
    for (path, width) in line_paths {
        let dx = match textart.align {
            TextArtAlign::Left | TextArtAlign::Full | TextArtAlign::Table => 0.0,
            TextArtAlign::Center => (max_line_w - width) * 0.5,
            TextArtAlign::Right => max_line_w - width,
        };
        for verb in path.verbs {
            match verb {
                PathVerb::MoveTo { x, y } => {
                    combined.move_to(x + dx, y);
                }
                PathVerb::LineTo { x, y } => {
                    combined.line_to(x + dx, y);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    combined.quad_to(x1 + dx, y1, x + dx, y);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    combined.cubic_to(x1 + dx, y1, x2 + dx, y2, x + dx, y);
                }
                PathVerb::Close => {
                    combined.close();
                }
            }
        }
    }

    let Some(raw_bb) = combined.bounding_box() else {
        return VectorPath::new();
    };
    let raw_w = raw_bb.width.max(1.0);
    let raw_h = raw_bb.height.max(1.0);

    let map_xy = |x: f64, y: f64| -> (f64, f64) {
        let u = (x - raw_bb.x) / raw_w;
        let v = (y - raw_bb.y) / raw_h;
        warp_point(warp, u, v, bounds)
    };

    // Subdivide long straight lines on curved warps so glyph stems bend smoothly along arcs/waves.
    let subdivide = warp.is_curved();
    let max_seg = raw_w.min(raw_h) * 0.12;
    let mut warped = VectorPath::with_capacity(combined.len());
    let mut cur = (raw_bb.x, raw_bb.y);
    let mut start = cur;

    for verb in combined.verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                cur = (x, y);
                start = cur;
                let (wx, wy) = map_xy(x, y);
                warped.move_to(wx, wy);
            }
            PathVerb::LineTo { x, y } => {
                if subdivide && max_seg > 1e-3 {
                    let dist = (x - cur.0).hypot(y - cur.1);
                    let steps = ((dist / max_seg).ceil() as usize).clamp(1, 8);
                    for s in 1..=steps {
                        let t = (s as f64) / (steps as f64);
                        let px = cur.0 + (x - cur.0) * t;
                        let py = cur.1 + (y - cur.1) * t;
                        let (wx, wy) = map_xy(px, py);
                        warped.line_to(wx, wy);
                    }
                } else {
                    let (wx, wy) = map_xy(x, y);
                    warped.line_to(wx, wy);
                }
                cur = (x, y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                let (wx1, wy1) = map_xy(x1, y1);
                let (wx, wy) = map_xy(x, y);
                warped.quad_to(wx1, wy1, wx, wy);
                cur = (x, y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (wx1, wy1) = map_xy(x1, y1);
                let (wx2, wy2) = map_xy(x2, y2);
                let (wx, wy) = map_xy(x, y);
                warped.cubic_to(wx1, wy1, wx2, wy2, wx, wy);
                cur = (x, y);
            }
            PathVerb::Close => {
                warped.close();
                cur = start;
            }
        }
    }

    warped
}

fn build_fallback_text_path(line: &str, baseline_y: f64, font_size: f64) -> (VectorPath, f64) {
    let mut path = VectorPath::new();
    let mut x = 0.0;
    let step = font_size * 0.62;
    let h = font_size * 0.72;
    let y_top = baseline_y - h;
    for ch in line.chars() {
        if !ch.is_whitespace() {
            let gw = step * 0.78;
            path.move_to(x, y_top)
                .line_to(x + gw, y_top)
                .line_to(x + gw, baseline_y)
                .line_to(x, baseline_y)
                .close();
        }
        x += step;
    }
    (path, x.max(step))
}

/// Render a [`TextArtShape`] with shadow, fill brush, and outline stroke into Paint IR v2.
pub fn render_textart(
    textart: &TextArtShape,
    bounds: RectPx,
    fill_brush: Option<PaintBrush>,
    border: &ShapeBorderLine,
    shadow: &ShapeShadow,
) -> (LayerNode, Vec<PaintCommand>) {
    let path = build_textart_path(textart, bounds);
    let mut cmds = Vec::new();
    if path.is_empty() {
        let node = LayerNode::semantic_group(SemanticRole::Shape, Vec::new());
        return (node, cmds);
    }

    // Effective shadow (prefer TextArt's own shadow if active, else component shadow)
    let active_shadow = if textart.shadow.shadow_type != ShapeShadowType::None {
        textart.shadow
    } else {
        *shadow
    };
    if active_shadow.shadow_type != ShapeShadowType::None {
        let dx = if active_shadow.offset_x != 0 {
            f64::from(active_shadow.offset_x) / 75.0
        } else {
            3.0
        };
        let dy = if active_shadow.offset_y != 0 {
            f64::from(active_shadow.offset_y) / 75.0
        } else {
            3.0
        };
        let alpha = if active_shadow.alpha == 0 {
            110
        } else {
            255u8.saturating_sub(active_shadow.alpha)
        };
        let shadow_color = PaintColor::from(active_shadow.color).with_alpha(alpha);
        let shifted = path.transform(&crate::paint::Transform2D::translate(dx, dy));
        cmds.push(PaintCommand::FillPath {
            path: shifted,
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(shadow_color),
        });
    }

    // Fill pass (defaults to solid dark fill if no explicit fill brush was provided)
    let brush = fill_brush.unwrap_or_else(|| PaintBrush::Solid(PaintColor::rgb(30, 58, 138)));
    cmds.push(PaintCommand::FillPath {
        path: path.clone(),
        fill_rule: FillRule::NonZero,
        brush,
    });

    // Optional outline stroke pass
    let stroke_w = border.width.to_px();
    if border.style != crate::model::fills::BorderLineStyle::None && stroke_w > 0.0 {
        let alpha = if border.alpha == 0 {
            255
        } else {
            255u8.saturating_sub(border.alpha)
        };
        cmds.push(PaintCommand::StrokePath {
            path,
            stroke: StrokeStyle::solid(stroke_w),
            color: PaintColor::from(border.color).with_alpha(alpha),
        });
    }

    let node = LayerNode::semantic_group(SemanticRole::Shape, vec![LayerNode::leaf(cmds.clone())]);
    (node, cmds)
}

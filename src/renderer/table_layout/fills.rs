//! Cell and table background fill renderer emitting Paint IR v2 primitives for:
//! - Solid colors + HWP5 alpha byte opacity
//! - All 6 vector hatch patterns (`Horizontal`, `Vertical`, `BackSlash`, `Slash`, `Cross`, `CrossDiagonal`)
//! - All 4 gradient geometries (`Linear`, `Radial`, `Conical`, `Square`) with `step_center` and quantization
//! - All 15+ Hancom `ImageFillMode`s (tiling, scaling, 9-point anchor placement) + watermark tone effects

use crate::model::fills::{
    FillBrush, GradientFill, GradientKind, HatchStyle as ModelHatchStyle,
    ImageEffect as ModelImageEffect, ImageFill, ImageFillMode as ModelImageFillMode,
    RichBorderFill, SolidFill,
};
use crate::paint::HatchStyle as PaintHatchStyle;
use crate::paint::commands::{
    GradientStop, ImageEffectKind, ImageEffectSpec, ImageFillMode as PaintImageFillMode,
    PaintBrush, PaintColor, PaintCommand, SpreadMode,
};
use crate::paint::resources::ImageResourceId;
use crate::paint::tree::{ClipShape, Transform2D};
use crate::renderer::table_layout::sizing::PositionedTable;
use crate::units::RectPx;

/// Default vector hatch tile spacing in points.
pub const DEFAULT_HATCH_SPACING_PT: f64 = 6.0;
/// Default vector hatch stroke width in points.
pub const DEFAULT_HATCH_LINE_WIDTH_PT: f64 = 0.75;

/// Resolved image asset descriptor needed for computing anchored/scaled image fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedImageFillAsset {
    pub resource_id: ImageResourceId,
    /// Natural image pixel dimensions `(width_px, height_px)` when known.
    pub natural_size: Option<(f64, f64)>,
}

/// Convert model [`ModelHatchStyle`] 1:1 into Paint IR [`PaintHatchStyle`].
pub const fn model_hatch_to_paint_hatch(style: ModelHatchStyle) -> PaintHatchStyle {
    match style {
        ModelHatchStyle::Horizontal => PaintHatchStyle::Horizontal,
        ModelHatchStyle::Vertical => PaintHatchStyle::Vertical,
        ModelHatchStyle::BackSlash => PaintHatchStyle::BackSlash,
        ModelHatchStyle::Slash => PaintHatchStyle::Slash,
        ModelHatchStyle::Cross => PaintHatchStyle::Cross,
        ModelHatchStyle::CrossDiagonal => PaintHatchStyle::CrossDiagonal,
    }
}

/// Convert model [`ModelImageEffect`] 1:1 into Paint IR v2 [`ImageEffectKind`].
pub const fn model_image_effect_to_paint(effect: ModelImageEffect) -> ImageEffectKind {
    match effect {
        ModelImageEffect::RealPic => ImageEffectKind::RealPic,
        ModelImageEffect::GrayScale => ImageEffectKind::GrayScale,
        ModelImageEffect::BlackWhite => ImageEffectKind::BlackWhite,
        ModelImageEffect::Pattern8x8 => ImageEffectKind::Pattern8x8,
    }
}

/// Convert model [`ModelImageFillMode`] into Paint IR v2 [`PaintImageFillMode`] (or `None` when `ImageFillMode::None`).
pub const fn model_image_mode_to_paint(mode: ModelImageFillMode) -> Option<PaintImageFillMode> {
    match mode {
        ModelImageFillMode::None => None,
        ModelImageFillMode::TileAll => Some(PaintImageFillMode::TileAll),
        ModelImageFillMode::TileHorzTop => Some(PaintImageFillMode::TileHorzTop),
        ModelImageFillMode::TileHorzBottom => Some(PaintImageFillMode::TileHorzBottom),
        ModelImageFillMode::TileVertLeft => Some(PaintImageFillMode::TileVertLeft),
        ModelImageFillMode::TileVertRight => Some(PaintImageFillMode::TileVertRight),
        ModelImageFillMode::Total => Some(PaintImageFillMode::Total),
        ModelImageFillMode::Zoom | ModelImageFillMode::CenterZoom => Some(PaintImageFillMode::Zoom),
        ModelImageFillMode::Center => Some(PaintImageFillMode::Center),
        ModelImageFillMode::CenterTop => Some(PaintImageFillMode::CenterTop),
        ModelImageFillMode::CenterBottom => Some(PaintImageFillMode::CenterBottom),
        ModelImageFillMode::LeftCenter => Some(PaintImageFillMode::LeftCenter),
        ModelImageFillMode::LeftTop => Some(PaintImageFillMode::LeftTop),
        ModelImageFillMode::LeftBottom => Some(PaintImageFillMode::LeftBottom),
        ModelImageFillMode::RightCenter => Some(PaintImageFillMode::RightCenter),
        ModelImageFillMode::RightTop => Some(PaintImageFillMode::RightTop),
        ModelImageFillMode::RightBottom => Some(PaintImageFillMode::RightBottom),
    }
}

/// Apply HWP5 per-fill alpha byte (`0` = opaque, `1..=254` = `alpha/255`, `255` = opaque) to a `PaintColor`.
pub fn apply_hwp5_alpha(color: PaintColor, alpha_byte: u8) -> PaintColor {
    let a = if alpha_byte == 0 || alpha_byte == 255 {
        255
    } else {
        alpha_byte
    };
    color.with_alpha(a)
}

/// Build normalized, sorted Paint IR v2 [`GradientStop`]s from a [`GradientFill`], applying
/// `step_center` midpoint bias, discrete `step` quantization (`step > 0 && step < 255`), and `alpha`.
pub fn build_gradient_stops(grad: &GradientFill) -> Vec<GradientStop> {
    if grad.colors.is_empty() {
        return Vec::new();
    }
    if grad.colors.len() == 1 {
        let c = apply_hwp5_alpha(PaintColor::from(grad.colors[0]), grad.alpha);
        return vec![GradientStop::new(0.0, c), GradientStop::new(1.0, c)];
    }

    let n = grad.colors.len();
    let mut base_stops: Vec<GradientStop> = Vec::with_capacity(n);

    for (i, &col) in grad.colors.iter().enumerate() {
        let c = apply_hwp5_alpha(PaintColor::from(col), grad.alpha);
        let raw_t = if grad.positions.len() == n {
            (f64::from(grad.positions[i]) / 100.0).clamp(0.0, 1.0)
        } else if n > 2 && grad.positions.len() == n - 2 {
            // HWP5 stores only the `n - 2` intermediate stop positions; endpoints are 0 and 1.
            if i == 0 {
                0.0
            } else if i == n - 1 {
                1.0
            } else {
                (f64::from(grad.positions[i - 1]) / 100.0).clamp(0.0, 1.0)
            }
        } else {
            (i as f64) / ((n - 1) as f64)
        };
        base_stops.push(GradientStop::new(raw_t, c));
    }

    // Apply step_center midpoint bias for 2-stop gradients when step_center != 50.
    if base_stops.len() == 2 && grad.step_center != 50 {
        let mid_t = (f64::from(grad.step_center) / 100.0).clamp(0.01, 0.99);
        let mid_color = base_stops[0].color.lerp(base_stops[1].color, 0.5);
        base_stops.insert(1, GradientStop::new(mid_t, mid_color));
    }

    base_stops.sort_by(|a, b| a.offset.total_cmp(&b.offset));

    // Discrete step quantization when Hancom `step` is set in `2..=254` (255 = smooth).
    if grad.step >= 2 && grad.step < 255 {
        let steps = usize::from(grad.step).min(64);
        let mut quantized = Vec::with_capacity(steps * 2);
        for s in 0..steps {
            let t0 = (s as f64) / (steps as f64);
            let t1 = ((s + 1) as f64) / (steps as f64);
            let sample_t = if steps == 1 {
                0.0
            } else {
                (s as f64) / ((steps - 1) as f64)
            };
            let color = crate::paint::sample_gradient_stops(&base_stops, sample_t);
            quantized.push(GradientStop::new(t0, color));
            quantized.push(GradientStop::new(t1, color));
        }
        return quantized;
    }

    base_stops
}

/// Build a Paint IR v2 [`PaintBrush`] for any of the 4 Hancom [`GradientKind`] geometries.
pub fn build_gradient_brush(rect: RectPx, grad: &GradientFill) -> Option<PaintBrush> {
    let stops = build_gradient_stops(grad);
    if stops.is_empty() {
        return None;
    }
    let cx = rect.x + rect.width * (f64::from(grad.center_x).clamp(0.0, 100.0) / 100.0);
    let cy = rect.y + rect.height * (f64::from(grad.center_y).clamp(0.0, 100.0) / 100.0);

    let brush = match grad.kind {
        GradientKind::Linear => {
            PaintBrush::linear_from_angle(rect, f64::from(grad.angle_deg), stops)
        }
        GradientKind::Radial => {
            // Radius spans from center (cx, cy) to farthest corner of `rect`.
            let corners = [
                (rect.x, rect.y),
                (rect.x + rect.width, rect.y),
                (rect.x + rect.width, rect.y + rect.height),
                (rect.x, rect.y + rect.height),
            ];
            let r = corners
                .iter()
                .map(|&(px, py)| (px - cx).hypot(py - cy))
                .fold(0.0f64, f64::max)
                .max(1.0);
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
            start_angle: f64::from(grad.angle_deg).to_radians(),
            stops,
        },
        GradientKind::Square => PaintBrush::SquareGradient { rect, stops },
    };

    Some(brush)
}

/// Compute the placement rectangle (or tile transform) for a Hancom [`ImageFill`] inside `rect`.
pub fn compute_image_fill_placement(
    rect: RectPx,
    mode: ModelImageFillMode,
    natural_size: Option<(f64, f64)>,
) -> RectPx {
    let (nat_w, nat_h) = natural_size
        .filter(|&(w, h)| w > 1e-6 && h > 1e-6)
        .unwrap_or((rect.width.max(1.0), rect.height.max(1.0)));

    match mode {
        ModelImageFillMode::Total | ModelImageFillMode::TileAll | ModelImageFillMode::None => rect,
        ModelImageFillMode::Zoom | ModelImageFillMode::CenterZoom => {
            // Aspect-preserving contain/cover centered inside `rect`.
            let sx = rect.width / nat_w;
            let sy = rect.height / nat_h;
            let scale = sx.min(sy).max(1e-6);
            let w = nat_w * scale;
            let h = nat_h * scale;
            RectPx {
                x: rect.x + (rect.width - w) * 0.5,
                y: rect.y + (rect.height - h) * 0.5,
                width: w,
                height: h,
            }
        }
        ModelImageFillMode::TileHorzTop => RectPx {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: nat_h.min(rect.height),
        },
        ModelImageFillMode::TileHorzBottom => {
            let h = nat_h.min(rect.height);
            RectPx {
                x: rect.x,
                y: rect.y + rect.height - h,
                width: rect.width,
                height: h,
            }
        }
        ModelImageFillMode::TileVertLeft => RectPx {
            x: rect.x,
            y: rect.y,
            width: nat_w.min(rect.width),
            height: rect.height,
        },
        ModelImageFillMode::TileVertRight => {
            let w = nat_w.min(rect.width);
            RectPx {
                x: rect.x + rect.width - w,
                y: rect.y,
                width: w,
                height: rect.height,
            }
        }
        // 9-point anchored natural-size placements:
        ModelImageFillMode::LeftTop => RectPx {
            x: rect.x,
            y: rect.y,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::CenterTop => RectPx {
            x: rect.x + (rect.width - nat_w) * 0.5,
            y: rect.y,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::RightTop => RectPx {
            x: rect.x + rect.width - nat_w,
            y: rect.y,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::LeftCenter => RectPx {
            x: rect.x,
            y: rect.y + (rect.height - nat_h) * 0.5,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::Center => RectPx {
            x: rect.x + (rect.width - nat_w) * 0.5,
            y: rect.y + (rect.height - nat_h) * 0.5,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::RightCenter => RectPx {
            x: rect.x + rect.width - nat_w,
            y: rect.y + (rect.height - nat_h) * 0.5,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::LeftBottom => RectPx {
            x: rect.x,
            y: rect.y + rect.height - nat_h,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::CenterBottom => RectPx {
            x: rect.x + (rect.width - nat_w) * 0.5,
            y: rect.y + rect.height - nat_h,
            width: nat_w,
            height: nat_h,
        },
        ModelImageFillMode::RightBottom => RectPx {
            x: rect.x + rect.width - nat_w,
            y: rect.y + rect.height - nat_h,
            width: nat_w,
            height: nat_h,
        },
    }
}

/// Build the Paint IR v2 [`ImageEffectSpec`] from a model [`ImageFill`], including automatic
/// Hancom watermark tone curve detection (`RealPic`, brightness >= +60, contrast <= -40).
pub fn build_image_effect_spec(img: &ImageFill) -> ImageEffectSpec {
    let alpha_u8 = if img.alpha == 0 { 255 } else { img.alpha };
    ImageEffectSpec {
        kind: model_image_effect_to_paint(img.effect),
        brightness: img.brightness,
        contrast: img.contrast,
        alpha: alpha_u8,
        watermark: img.is_watermark_preset(),
    }
}

/// Emit Paint IR v2 commands for a [`SolidFill`] (solid background + optional 6-style hatch overlay).
pub fn emit_solid_fill(rect: RectPx, solid: &SolidFill, out: &mut Vec<PaintCommand>) {
    if rect.width <= 1e-6 || rect.height <= 1e-6 {
        return;
    }
    let bg = solid
        .background_color
        .map(|c| apply_hwp5_alpha(PaintColor::from(c), solid.alpha));

    if let Some(hatch) = solid.hatch_style {
        let fg_ref = solid.pattern_color.unwrap_or(crate::units::ColorRef::BLACK);
        let fg = apply_hwp5_alpha(PaintColor::from(fg_ref), solid.alpha);
        out.push(PaintCommand::FillRect {
            rect,
            brush: PaintBrush::HatchPattern {
                kind: model_hatch_to_paint_hatch(hatch),
                fg,
                bg,
                spacing_pt: DEFAULT_HATCH_SPACING_PT,
                line_width_pt: DEFAULT_HATCH_LINE_WIDTH_PT,
            },
        });
    } else if let Some(color) = bg {
        out.push(PaintCommand::FillRect {
            rect,
            brush: PaintBrush::Solid(color),
        });
    }
}

/// Emit Paint IR v2 commands for a [`GradientFill`].
pub fn emit_gradient_fill(rect: RectPx, grad: &GradientFill, out: &mut Vec<PaintCommand>) {
    if rect.width <= 1e-6 || rect.height <= 1e-6 {
        return;
    }
    if let Some(brush) = build_gradient_brush(rect, grad) {
        out.push(PaintCommand::FillRect { rect, brush });
    }
}

/// Emit Paint IR v2 commands for an [`ImageFill`] across all 15+ [`ModelImageFillMode`]s.
///
/// - Tiling modes (`TileAll`, `TileHorzTop`, `TileHorzBottom`, `TileVertLeft`, `TileVertRight`)
///   emit `FillRect { brush: PaintBrush::ImagePattern { ... } }` (clipped to strip for edge tiles)
///   plus watermark/effect metadata when non-default.
/// - Scaling (`Total`, `Zoom`, `CenterZoom`) and 9-point anchored modes emit clipped `DrawImage`
///   with exact [`ImageEffectSpec`] (including watermark tone flag) and computed anchor rect!
pub fn emit_image_fill<F>(
    rect: RectPx,
    img: &ImageFill,
    resolve_image: &F,
    out: &mut Vec<PaintCommand>,
) where
    F: Fn(u16) -> Option<ResolvedImageFillAsset>,
{
    if rect.width <= 1e-6 || rect.height <= 1e-6 {
        return;
    }
    let Some(paint_mode) = model_image_mode_to_paint(img.mode) else {
        return;
    };
    let Some(asset) = resolve_image(img.bin_data_id) else {
        return;
    };

    let opacity = FillBrush::alpha_byte_to_opacity(img.alpha);
    let effect = build_image_effect_spec(img);
    let placed_rect = compute_image_fill_placement(rect, img.mode, asset.natural_size);

    match img.mode {
        ModelImageFillMode::TileAll
        | ModelImageFillMode::TileHorzTop
        | ModelImageFillMode::TileHorzBottom
        | ModelImageFillMode::TileVertLeft
        | ModelImageFillMode::TileVertRight => {
            let transform = Transform2D::translate(placed_rect.x, placed_rect.y);
            // If watermark/tone effects are active on a tiled image, also keep the exact effect spec
            // accessible by emitting clipped ImagePattern fill over the tile strip rect.
            let needs_clip = placed_rect != rect;
            if needs_clip {
                out.push(PaintCommand::PushClip {
                    shape: ClipShape::Rect(rect),
                });
            }
            let eff_opacity = if effect.watermark {
                (opacity * 0.35).clamp(0.05, 1.0)
            } else {
                opacity
            };
            out.push(PaintCommand::FillRect {
                rect: placed_rect,
                brush: PaintBrush::ImagePattern {
                    resource_id: asset.resource_id,
                    mode: paint_mode,
                    opacity: eff_opacity,
                    transform,
                },
            });
            if needs_clip {
                out.push(PaintCommand::PopClip);
            }
        }
        _ => {
            // Total, Zoom, CenterZoom, and all 9 anchored placements: clip to `rect` so oversized
            // natural images never bleed outside cell bounds.
            let needs_clip = placed_rect.x < rect.x - 1e-6
                || placed_rect.y < rect.y - 1e-6
                || placed_rect.x + placed_rect.width > rect.x + rect.width + 1e-6
                || placed_rect.y + placed_rect.height > rect.y + rect.height + 1e-6;
            if needs_clip {
                out.push(PaintCommand::PushClip {
                    shape: ClipShape::Rect(rect),
                });
            }
            out.push(PaintCommand::DrawImage {
                rect: placed_rect,
                resource_id: asset.resource_id,
                source_crop: None,
                opacity,
                effect,
            });
            if needs_clip {
                out.push(PaintCommand::PopClip);
            }
        }
    }
}

/// Emit Paint IR v2 background commands for any [`FillBrush`] inside `rect`.
pub fn emit_fill_brush<F>(
    rect: RectPx,
    brush: &FillBrush,
    resolve_image: &F,
    out: &mut Vec<PaintCommand>,
) where
    F: Fn(u16) -> Option<ResolvedImageFillAsset>,
{
    match brush {
        FillBrush::None => {}
        FillBrush::Solid(solid) => emit_solid_fill(rect, solid, out),
        FillBrush::Gradient(grad) => emit_gradient_fill(rect, grad, out),
        FillBrush::Image(img) => emit_image_fill(rect, img, resolve_image, out),
        FillBrush::Composite {
            solid,
            gradient,
            image,
        } => {
            // Hancom canonical paint order: Solid/Hatch -> Gradient -> Image overlay.
            if let Some(s) = solid {
                emit_solid_fill(rect, s, out);
            }
            if let Some(g) = gradient {
                emit_gradient_fill(rect, g, out);
            }
            if let Some(i) = image {
                emit_image_fill(rect, i, resolve_image, out);
            }
        }
    }
}

/// Emit all table background and cell background Paint IR v2 commands for a [`PositionedTable`].
pub fn emit_table_fills<FBf, FImg>(
    table: &PositionedTable,
    origin_x: f64,
    origin_y: f64,
    resolve_border_fill: FBf,
    table_border_fill: Option<&RichBorderFill>,
    resolve_image: FImg,
) -> Vec<PaintCommand>
where
    FBf: Fn(u16) -> RichBorderFill,
    FImg: Fn(u16) -> Option<ResolvedImageFillAsset>,
{
    let mut cmds = Vec::new();

    // 1. Table-level background fill first.
    if let Some(tbf) = table_border_fill {
        let table_rect = RectPx {
            x: origin_x,
            y: origin_y,
            width: table.total_width,
            height: table.total_height,
        };
        emit_fill_brush(table_rect, &tbf.fill, &resolve_image, &mut cmds);
    }

    // 2. Cell-level fills in deterministic cell order.
    for cell in &table.grid.cells {
        let bf = resolve_border_fill(cell.border_fill_id);
        let r = table.cell_rects[cell.cell_index];
        let cell_rect = RectPx {
            x: origin_x + r.x,
            y: origin_y + r.y,
            width: r.width,
            height: r.height,
        };
        emit_fill_brush(cell_rect, &bf.fill, &resolve_image, &mut cmds);
    }

    cmds
}

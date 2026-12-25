//! `RichPictureObject` rendering helper supporting crop rects, aspect preservation,
//! flip H/V, rotation, border/shadow effects, grayscale/black-white/watermark/brightness/contrast
//! tone specs, `ResourceArena` deduplication, and WMF/EMF/EMF+ metafile delegation via
//! `crate::emf::parse_metafile_to_scene`.

use crate::emf;
use crate::model::fills::{BorderLineStyle as ModelBorderLineStyle, ImageEffect};
use crate::model::shapes::RichPictureObject;
use crate::paint::{
    BorderLineStyle, ClipShape, GroupMetadata, ImageEffectKind, ImageEffectSpec, LayerNode,
    PaintBrush, PaintColor, PaintCommand, ResourceArena, SemanticRole, StrokeGeometry, Transform2D,
    paint_ops_to_commands,
};
use crate::units::RectPx;
use base64::Engine as _;

/// Detect canonical MIME type from image magic bytes.
pub fn detect_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"BM") {
        "image/bmp"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        "image/tiff"
    } else if emf::is_emf(bytes) {
        "image/x-emf"
    } else if emf::wmf::is_wmf(bytes) {
        "image/x-wmf"
    } else if bytes
        .iter()
        .take(128)
        .copied()
        .collect::<Vec<_>>()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"<svg"))
    {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    }
}

/// Convert `RichPictureObject` color/tone attributes into a Paint IR v2 [`ImageEffectSpec`].
pub fn picture_effect_spec(pic: &RichPictureObject) -> ImageEffectSpec {
    let kind = match pic.effect {
        ImageEffect::RealPic => ImageEffectKind::RealPic,
        ImageEffect::GrayScale => ImageEffectKind::GrayScale,
        ImageEffect::BlackWhite => ImageEffectKind::BlackWhite,
        ImageEffect::Pattern8x8 => ImageEffectKind::Pattern8x8,
    };
    let watermark =
        matches!(pic.effect, ImageEffect::RealPic) && pic.brightness >= 60 && pic.contrast <= -40;
    let alpha = if pic.transparency == 0 {
        255
    } else {
        255u8.saturating_sub(pic.transparency)
    };
    ImageEffectSpec {
        kind,
        brightness: pic.brightness,
        contrast: pic.contrast,
        alpha,
        watermark,
    }
}

/// Compute normalized source crop rectangle in image pixels when `pic.crop` is non-zero.
pub fn compute_source_crop(pic: &RichPictureObject) -> Option<RectPx> {
    let c = pic.crop;
    if c.left == 0 && c.top == 0 && c.right == 0 && c.bottom == 0 {
        return None;
    }
    let (img_w, img_h) = pic.img_dim;
    let l = f64::from(c.left.max(0));
    let t = f64::from(c.top.max(0));
    let r = if c.right > c.left {
        f64::from(c.right)
    } else if img_w > 0 {
        f64::from(img_w)
    } else {
        l + 1.0
    };
    let b = if c.bottom > c.top {
        f64::from(c.bottom)
    } else if img_h > 0 {
        f64::from(img_h)
    } else {
        t + 1.0
    };
    let max_w = if img_w > 0 { f64::from(img_w) } else { r };
    let max_h = if img_h > 0 { f64::from(img_h) } else { b };
    let x = l.min(max_w);
    let y = t.min(max_h);
    let w = (r.min(max_w) - x).max(1.0);
    let h = (b.min(max_h) - y).max(1.0);
    Some(RectPx {
        x,
        y,
        width: w,
        height: h,
    })
}

/// Fit an image with intrinsic size `(img_w, img_h)` inside `box_rect` preserving aspect ratio.
pub fn fit_aspect_preserving(box_rect: RectPx, img_w: u32, img_h: u32) -> RectPx {
    if img_w == 0 || img_h == 0 || box_rect.width <= 0.0 || box_rect.height <= 0.0 {
        return box_rect;
    }
    let iw = f64::from(img_w);
    let ih = f64::from(img_h);
    let scale = (box_rect.width / iw).min(box_rect.height / ih);
    let w = iw * scale;
    let h = ih * scale;
    RectPx {
        x: box_rect.x + (box_rect.width - w) * 0.5,
        y: box_rect.y + (box_rect.height - h) * 0.5,
        width: w,
        height: h,
    }
}

/// Compose flip H/V and rotation around the center of `rect` into a [`Transform2D`].
pub fn build_picture_transform(
    rect: RectPx,
    flip_h: bool,
    flip_v: bool,
    rotation_deg: f64,
) -> Option<Transform2D> {
    if !flip_h && !flip_v && rotation_deg.abs() <= 1e-6 {
        return None;
    }
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let mut m = Transform2D::translate(cx, cy);
    if rotation_deg.is_finite() && rotation_deg.abs() > 1e-6 {
        m = m.compose(&Transform2D::rotate_deg(rotation_deg));
    }
    if flip_h || flip_v {
        let sx = if flip_h { -1.0 } else { 1.0 };
        let sy = if flip_v { -1.0 } else { 1.0 };
        m = m.compose(&Transform2D::scale(sx, sy));
    }
    m = m.compose(&Transform2D::translate(-cx, -cy));
    (!m.is_identity()).then_some(m)
}

pub(crate) fn model_border_style_to_paint(style: ModelBorderLineStyle) -> BorderLineStyle {
    match style {
        ModelBorderLineStyle::None => BorderLineStyle::None,
        ModelBorderLineStyle::Solid => BorderLineStyle::Solid,
        ModelBorderLineStyle::Dash => BorderLineStyle::Dash,
        ModelBorderLineStyle::Dot => BorderLineStyle::Dot,
        ModelBorderLineStyle::DashDot => BorderLineStyle::DashDot,
        ModelBorderLineStyle::DashDotDot => BorderLineStyle::DashDotDot,
        ModelBorderLineStyle::LongDash => BorderLineStyle::LongDash,
        ModelBorderLineStyle::CircleDot => BorderLineStyle::CircleDot,
        ModelBorderLineStyle::DoubleSlim => BorderLineStyle::DoubleSlim,
        ModelBorderLineStyle::SlimThick => BorderLineStyle::SlimThick,
        ModelBorderLineStyle::ThickSlim => BorderLineStyle::ThickSlim,
        ModelBorderLineStyle::SlimThickSlim => BorderLineStyle::SlimThickSlim,
        ModelBorderLineStyle::Wave => BorderLineStyle::Wave,
        ModelBorderLineStyle::DoubleWave => BorderLineStyle::DoubleWave,
        ModelBorderLineStyle::Thick3D => BorderLineStyle::Thick3D,
        ModelBorderLineStyle::Thick3DReverse => BorderLineStyle::Thick3DReverse,
        ModelBorderLineStyle::Slim3D => BorderLineStyle::Slim3D,
        ModelBorderLineStyle::Slim3DReverse => BorderLineStyle::Slim3DReverse,
    }
}

/// Render a [`RichPictureObject`] into Paint IR v2 [`LayerNode`] and flat [`PaintCommand`]s.
///
/// Automatically delegates WMF, EMF, and EMF+ binary payloads to [`crate::emf::parse_metafile_to_scene`],
/// applies crop rects, inner margins, flip H/V, rotation, image effects/watermark specs, drop
/// shadows, and full 18-style picture borders.
pub fn render_picture(
    pic: &RichPictureObject,
    bounds: RectPx,
    flip_h: bool,
    flip_v: bool,
    rotation_deg: f64,
    payload: Option<&[u8]>,
    arena: Option<&mut ResourceArena>,
) -> (LayerNode, Vec<PaintCommand>) {
    if !bounds.width.is_finite()
        || !bounds.height.is_finite()
        || bounds.width <= 0.0
        || bounds.height <= 0.0
    {
        return (
            LayerNode::semantic_group(SemanticRole::Shape, Vec::new()),
            Vec::new(),
        );
    }

    let ml = pic.inner_margin.left.to_px().max(0.0);
    let mr = pic.inner_margin.right.to_px().max(0.0);
    let mt = pic.inner_margin.top.to_px().max(0.0);
    let mb = pic.inner_margin.bottom.to_px().max(0.0);
    let dest = RectPx {
        x: bounds.x + ml,
        y: bounds.y + mt,
        width: (bounds.width - ml - mr).max(1.0),
        height: (bounds.height - mt - mb).max(1.0),
    };

    let transform = build_picture_transform(dest, flip_h, flip_v, rotation_deg);
    let mut inner_cmds = Vec::new();

    // 1. Optional PictureEffectShadow
    if let Some(sh) = &pic.effects.shadow {
        let dir_rad = f64::from(sh.direction).to_radians();
        let dist = f64::from(sh.distance).max(2.0);
        let dx = dir_rad.cos() * dist;
        let dy = dir_rad.sin() * dist;
        let alpha = (sh.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        let shadow_color =
            PaintColor::from(sh.color).with_alpha(if alpha == 0 { 96 } else { alpha });
        inner_cmds.push(PaintCommand::FillRect {
            rect: RectPx {
                x: dest.x + dx,
                y: dest.y + dy,
                width: dest.width,
                height: dest.height,
            },
            brush: PaintBrush::Solid(shadow_color),
        });
    }

    // 2. Payload rendering: WMF/EMF/EMF+ metafile delegation OR raster image emission
    let effect = picture_effect_spec(pic);
    let opacity = f32::from(effect.alpha) / 255.0;
    let source_crop = compute_source_crop(pic);

    if let Some(bytes) = payload
        && !bytes.is_empty()
    {
        if emf::is_emf(bytes) || emf::wmf::is_wmf(bytes) {
            if let Ok(scene) =
                emf::parse_metafile_to_scene(bytes, dest.x, dest.y, dest.width, dest.height)
            {
                let meta_ops = scene.into_paint_ops();
                inner_cmds.push(PaintCommand::PushClip {
                    shape: ClipShape::Rect(dest),
                });
                inner_cmds.extend(paint_ops_to_commands(&meta_ops));
                inner_cmds.push(PaintCommand::PopClip);
            }
        } else {
            let mime = detect_image_mime(bytes);
            if let Some(res_arena) = arena {
                let w_opt = (pic.img_dim.0 > 0).then_some(pic.img_dim.0);
                let h_opt = (pic.img_dim.1 > 0).then_some(pic.img_dim.1);
                let res_id = res_arena.insert_image(mime, bytes.to_vec(), w_opt, h_opt);
                inner_cmds.push(PaintCommand::DrawImage {
                    rect: dest,
                    resource_id: res_id,
                    source_crop,
                    opacity,
                    effect,
                });
            } else {
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                inner_cmds.push(PaintCommand::DrawInlineImage {
                    rect: dest,
                    mime: mime.to_string(),
                    data_base64: b64,
                    opacity,
                });
            }
        }
    }

    // 3. Picture border (all 18 Hancom BorderLineStyles)
    let border_style = model_border_style_to_paint(pic.border_edge.style);
    let border_w = pic.border_edge.width.to_px();
    if border_style != BorderLineStyle::None && border_w > 0.0 {
        let border_alpha = if pic.border_opacity == 0 {
            255
        } else {
            255u8.saturating_sub(pic.border_opacity)
        };
        let border_color = PaintColor::from(pic.border_edge.color).with_alpha(border_alpha);
        let x0 = dest.x;
        let y0 = dest.y;
        let x1 = dest.x + dest.width;
        let y1 = dest.y + dest.height;
        let edges = [
            (x0, y0, x1, y0),
            (x1, y0, x1, y1),
            (x1, y1, x0, y1),
            (x0, y1, x0, y0),
        ];
        for (ex1, ey1, ex2, ey2) in edges {
            let plan = border_style.resolve_stroke_plan(ex1, ey1, ex2, ey2, border_w, border_color);
            for pass in plan.strokes {
                match pass.geometry {
                    StrokeGeometry::Line { x1, y1, x2, y2 } => {
                        inner_cmds.push(PaintCommand::StrokeLine {
                            x1,
                            y1,
                            x2,
                            y2,
                            stroke: pass.style,
                            color: pass.color,
                            border_style,
                        });
                    }
                    StrokeGeometry::Path(path) => {
                        inner_cmds.push(PaintCommand::StrokePath {
                            path,
                            stroke: pass.style,
                            color: pass.color,
                        });
                    }
                }
            }
        }
    }

    // Wrap transform into both LayerNode and flat command stream
    let node = LayerNode::Group {
        transform,
        clip: None,
        opacity: 1.0,
        blend_mode: crate::paint::BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata::with_role(SemanticRole::Shape)),
        children: vec![LayerNode::leaf(inner_cmds.clone())],
    };

    let flat_cmds = if let Some(m) = transform {
        let mut wrapped = Vec::with_capacity(inner_cmds.len() + 3);
        wrapped.push(PaintCommand::Save);
        wrapped.push(PaintCommand::ConcatTransform(m));
        wrapped.extend(inner_cmds);
        wrapped.push(PaintCommand::Restore);
        wrapped
    } else {
        inner_cmds
    };

    (node, flat_cmds)
}

//! Deep drawing shapes & classic `FormObject` rendering engine (Wave 7A).
//!
//! Modular architecture:
//! - [`arrows`]: All 10 Hancom `ArrowStyle`s × 9 `ArrowSize`s with exact line-end trimming.
//! - [`geometry`]: Paint IR v2 (`VectorPath`, `PaintBrush`, `StrokeStyle`, `Transform2D`)
//!   emission for `Line`, rounded/quad `Rect`, `Ellipse`/`Arc` (`Arc`/`Pie`/`Chord`), `Polygon`,
//!   cubic Bezier `Curve`, `ConnectLine` (straight/elbow/curved), recursive `Container` transforms,
//!   shadow/gradient/hatch/image fills, and embedded `DrawText` box bounds.
//! - [`textart`]: `TextArtShape` (WordArt) glyph-along-path & envelope warp renderer.
//! - [`picture`]: `RichPictureObject` helper (crop, aspect, flip/rotate, border/shadow, effects,
//!   WMF/EMF/EMF+ delegation via `crate::emf::parse_metafile_to_scene`).
//! - [`forms`]: Crisp vector renderer for all 7 classic `FormObject` controls.

pub mod arrows;
pub mod diagram_pro;
pub mod forms;
pub mod geometry;
pub mod picture;
pub mod presets;
pub mod render_pro;
pub mod smartart;
pub mod textart;

#[cfg(test)]
mod tests;

use crate::model::shapes::{ArrowStyle, DrawingGeometry, RichShapeObject};
use crate::paint::{
    BlendMode, ClipShape, FillRule, GroupMetadata, ImageResourceId, LayerNode, PaintColor,
    PaintCommand, ResourceArena, SemanticRole, StrokeStyle, VectorPath,
};
use crate::renderer::equation;
use crate::renderer::shapes::arrows::{build_arrow_commands, outward_unit_dir};
use crate::renderer::shapes::forms::{FormTypography, render_form_object};
use crate::renderer::shapes::geometry::{
    MAX_CONTAINER_DEPTH, build_arc_path, build_component_transform, build_curve_path,
    build_ellipse_path, build_polygon_path, build_rect_path, compute_draw_text_box_rect,
    effective_shape_size_px, emit_path_shadow, paint_vector_shape, render_container_shape,
    render_line_shape, resolve_fill_brushes, resolve_shape_stroke,
};
pub use crate::renderer::shapes::geometry::{
    Shape3DStyle, SoftShadowSpec, build_centripetal_catmull_rom_path, emit_path_shadow_with_blur,
    emit_shape_bevel_3d, emit_soft_drop_shadow, render_clipped_text_with_brush,
    render_connect_line_shape_with_obstacles, route_orthogonal_connector, smooth_curve_shape,
};
use crate::renderer::shapes::picture::{detect_image_mime, render_picture};
use crate::renderer::shapes::textart::render_textart;
use crate::units::RectPx;
use std::collections::BTreeMap;

/// Shared context for rendering [`RichShapeObject`] hierarchies (binary payloads,
/// `ResourceArena` image deduplication, classic form typography, obstacle boxes for
/// orthogonal connector routing, and optional 3D bevel / soft-shadow defaults).
#[derive(Default)]
pub struct ShapeRenderContext<'a> {
    pub bin_data: BTreeMap<u16, Vec<u8>>,
    pub arena: Option<&'a mut ResourceArena>,
    pub form_typography: FormTypography,
    /// Bounding rectangles of sibling shapes used by obstacle-aware orthogonal `ConnectLine` routing.
    pub obstacles: Vec<RectPx>,
    /// Optional 3D bevel/extrusion effect `(style, bevel_width_px)` applied to filled vector shapes.
    pub default_bevel: Option<(Shape3DStyle, f64)>,
    /// Optional soft-edge Gaussian shadow blur radius in px (`0.0` = crisp legacy shadow).
    pub shadow_blur_px: f64,
}

impl<'a> ShapeRenderContext<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_arena(arena: &'a mut ResourceArena) -> Self {
        Self {
            bin_data: BTreeMap::new(),
            arena: Some(arena),
            form_typography: FormTypography::default(),
            obstacles: Vec::new(),
            default_bevel: None,
            shadow_blur_px: 0.0,
        }
    }

    pub fn insert_bin_data(&mut self, id: u16, bytes: Vec<u8>) {
        self.bin_data.insert(id, bytes);
    }

    pub fn get_bin_data(&self, id: u16) -> Option<&[u8]> {
        self.bin_data.get(&id).map(Vec::as_slice)
    }

    /// Insert or deduplicate `bin_data_id` into the active `ResourceArena` if present.
    pub fn register_bin_image(&mut self, bin_data_id: u16) -> Option<ImageResourceId> {
        let bytes = self.bin_data.get(&bin_data_id)?.clone();
        let mime = detect_image_mime(&bytes);
        let arena = self.arena.as_deref_mut()?;
        Some(arena.insert_image(mime, bytes, None, None))
    }
}

/// Rendered output of a single [`RichShapeObject`].
#[derive(Debug, Clone)]
pub struct ShapeRenderOutput {
    pub node: LayerNode,
    pub commands: Vec<PaintCommand>,
    pub bounds: RectPx,
    /// Resolved inner content rect for an attached `ShapeTextBox` (`drawText`), if any.
    pub text_box_rect: Option<RectPx>,
}

/// Render any [`RichShapeObject`] at `(origin_x, origin_y)` into Paint IR v2 (`LayerNode` +
/// flat `Vec<PaintCommand>`) and compute any embedded `drawText` box bounds.
pub fn render_shape(
    shape: &RichShapeObject,
    origin_x: f64,
    origin_y: f64,
    ctx: &mut ShapeRenderContext<'_>,
) -> ShapeRenderOutput {
    render_shape_depth(shape, origin_x, origin_y, 0, ctx)
}

/// Convenience wrapper rendering a [`RichShapeObject`] directly into Paint IR v2 `PaintCommand`s.
pub fn render_shape_to_commands(
    shape: &RichShapeObject,
    origin_x: f64,
    origin_y: f64,
) -> Vec<PaintCommand> {
    let mut ctx = ShapeRenderContext::new();
    render_shape(shape, origin_x, origin_y, &mut ctx).commands
}

/// Convenience wrapper rendering a [`RichShapeObject`] into a hierarchical [`LayerNode`].
pub fn render_shape_to_layer(
    shape: &RichShapeObject,
    origin_x: f64,
    origin_y: f64,
    ctx: &mut ShapeRenderContext<'_>,
) -> LayerNode {
    render_shape(shape, origin_x, origin_y, ctx).node
}

/// Extract the exact closed clipping [`VectorPath`] of a [`RichShapeObject`] at `bounds`
/// for shape-interior text clipping (supporting rects, rounded rects, ellipses, pies/chords,
/// polygons, and closed curves).
pub fn build_shape_clip_path(shape: &RichShapeObject, bounds: RectPx) -> Option<VectorPath> {
    let path = match &shape.geometry {
        DrawingGeometry::Rect(rect) => build_rect_path(rect, &shape.component, bounds),
        DrawingGeometry::Ellipse(ell) => build_ellipse_path(ell, &shape.component, bounds),
        DrawingGeometry::Arc(arc) => build_arc_path(arc, &shape.component, bounds),
        DrawingGeometry::Polygon(poly) => build_polygon_path(poly, &shape.component, bounds),
        DrawingGeometry::Curve(curve) if curve.closed => {
            build_curve_path(curve, &shape.component, bounds).0
        }
        _ => VectorPath::from_rect(bounds.x, bounds.y, bounds.width, bounds.height),
    };
    (!path.is_empty()).then_some(path)
}

/// Render a [`RichShapeObject`] with full gradient/hatch/image background fill,
/// shape-outline + `drawText` clipped interior `text_commands`, and border stroke drawn cleanly above.
pub fn render_shape_with_clipped_text(
    shape: &RichShapeObject,
    origin_x: f64,
    origin_y: f64,
    text_commands: Vec<PaintCommand>,
    ctx: &mut ShapeRenderContext<'_>,
) -> ShapeRenderOutput {
    let (w, h) = effective_shape_size_px(&shape.component, shape.common.width, shape.common.height);
    let bounds = RectPx {
        x: origin_x,
        y: origin_y,
        width: w,
        height: h,
    };
    let text_box_rect = shape
        .component
        .text_box
        .as_ref()
        .map(|tb| compute_draw_text_box_rect(bounds, tb));

    let Some(clip_path) = build_shape_clip_path(shape, bounds) else {
        return render_shape(shape, origin_x, origin_y, ctx);
    };

    let mut fill_cmds = Vec::new();
    if ctx.shadow_blur_px > 0.0 {
        emit_path_shadow_with_blur(
            &clip_path,
            &shape.component.shadow,
            ctx.shadow_blur_px,
            &mut fill_cmds,
        );
    } else {
        emit_path_shadow(&clip_path, &shape.component.shadow, &mut fill_cmds);
    }

    let brushes = resolve_fill_brushes(&shape.component.fill, bounds, ctx);
    let base_color = brushes
        .first()
        .map(|b| match b {
            crate::paint::PaintBrush::Solid(c) => *c,
            crate::paint::PaintBrush::LinearGradient { stops, .. }
            | crate::paint::PaintBrush::RadialGradient { stops, .. }
            | crate::paint::PaintBrush::ConicalGradient { stops, .. }
            | crate::paint::PaintBrush::SquareGradient { stops, .. } => stops
                .first()
                .map(|s| s.color)
                .unwrap_or(PaintColor::rgb(200, 210, 225)),
            crate::paint::PaintBrush::HatchPattern { bg, fg, .. } => bg.unwrap_or(*fg),
            crate::paint::PaintBrush::ImagePattern { .. } => PaintColor::rgb(200, 210, 225),
        })
        .unwrap_or(PaintColor::rgb(200, 210, 225));

    if let Some((style @ Shape3DStyle::Extruded { .. }, bevel_w)) = ctx.default_bevel {
        emit_shape_bevel_3d(
            &clip_path,
            bounds,
            base_color,
            style,
            bevel_w,
            &mut fill_cmds,
        );
    }
    for brush in brushes {
        fill_cmds.push(PaintCommand::FillPath {
            path: clip_path.clone(),
            fill_rule: FillRule::NonZero,
            brush,
        });
    }
    if let Some((style, bevel_w)) = ctx.default_bevel
        && !matches!(style, Shape3DStyle::Extruded { .. } | Shape3DStyle::None)
    {
        emit_shape_bevel_3d(
            &clip_path,
            bounds,
            base_color,
            style,
            bevel_w,
            &mut fill_cmds,
        );
    }

    // Build clipped text layer (clipped to shape path AND optional inner text_box_rect).
    let mut clipped_text_flat = Vec::new();
    let mut clipped_text_nodes = Vec::new();
    if !text_commands.is_empty() {
        clipped_text_flat.push(PaintCommand::Save);
        clipped_text_flat.push(PaintCommand::PushClip {
            shape: ClipShape::VectorPath {
                path: clip_path.clone(),
                fill_rule: FillRule::NonZero,
            },
        });
        if let Some(tb_rect) = text_box_rect
            && tb_rect.width > 0.0
            && tb_rect.height > 0.0
        {
            clipped_text_flat.push(PaintCommand::PushClip {
                shape: ClipShape::Rect(tb_rect),
            });
        }
        clipped_text_flat.extend(text_commands.iter().cloned());
        clipped_text_flat.push(PaintCommand::Restore);

        let mut text_node = LayerNode::leaf(text_commands);
        if let Some(tb_rect) = text_box_rect
            && tb_rect.width > 0.0
            && tb_rect.height > 0.0
        {
            text_node = LayerNode::Clip {
                shape: ClipShape::Rect(tb_rect),
                child: Box::new(text_node),
            };
        }
        clipped_text_nodes.push(LayerNode::Clip {
            shape: ClipShape::VectorPath {
                path: clip_path.clone(),
                fill_rule: FillRule::NonZero,
            },
            child: Box::new(text_node),
        });
    }

    let mut stroke_cmds = Vec::new();
    if let Some((stroke, color, _)) = resolve_shape_stroke(&shape.component.border_line) {
        stroke_cmds.push(PaintCommand::StrokePath {
            path: clip_path,
            stroke,
            color,
        });
    }

    let mut inner_cmds =
        Vec::with_capacity(fill_cmds.len() + clipped_text_flat.len() + stroke_cmds.len());
    inner_cmds.extend(fill_cmds.iter().cloned());
    inner_cmds.extend(clipped_text_flat);
    inner_cmds.extend(stroke_cmds.iter().cloned());

    let mut children = Vec::with_capacity(3);
    if !fill_cmds.is_empty() {
        children.push(LayerNode::leaf(fill_cmds));
    }
    children.extend(clipped_text_nodes);
    if !stroke_cmds.is_empty() {
        children.push(LayerNode::leaf(stroke_cmds));
    }

    let transform = build_component_transform(
        &shape.component,
        shape.common.rotation_deg,
        shape.common.flip_h,
        shape.common.flip_v,
        bounds,
    );
    let node = LayerNode::Group {
        transform,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(
            GroupMetadata::with_role(SemanticRole::Shape).with_z_order(shape.common.z_order),
        ),
        children,
    };
    if let Some(m) = transform {
        let mut wrapped = Vec::with_capacity(inner_cmds.len() + 3);
        wrapped.push(PaintCommand::Save);
        wrapped.push(PaintCommand::ConcatTransform(m));
        wrapped.extend(inner_cmds);
        wrapped.push(PaintCommand::Restore);
        inner_cmds = wrapped;
    }

    ShapeRenderOutput {
        node,
        commands: inner_cmds,
        bounds,
        text_box_rect,
    }
}

pub(crate) fn render_shape_depth(
    shape: &RichShapeObject,
    origin_x: f64,
    origin_y: f64,
    depth: usize,
    ctx: &mut ShapeRenderContext<'_>,
) -> ShapeRenderOutput {
    let (w, h) = effective_shape_size_px(&shape.component, shape.common.width, shape.common.height);
    let bounds = RectPx {
        x: origin_x,
        y: origin_y,
        width: w,
        height: h,
    };
    let text_box_rect = shape
        .component
        .text_box
        .as_ref()
        .map(|tb| compute_draw_text_box_rect(bounds, tb));

    if depth >= MAX_CONTAINER_DEPTH {
        return ShapeRenderOutput {
            node: LayerNode::semantic_group(SemanticRole::Shape, Vec::new()),
            commands: Vec::new(),
            bounds,
            text_box_rect,
        };
    }

    match &shape.geometry {
        DrawingGeometry::Container(container) => {
            let (node, commands) = render_container_shape(
                container,
                &shape.component,
                shape.common.rotation_deg,
                shape.common.flip_h,
                shape.common.flip_v,
                bounds,
                depth,
                ctx,
            );
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        DrawingGeometry::Picture(pic) => {
            let bytes = ctx.get_bin_data(pic.bin_data_id).map(|b| b.to_vec());
            let flip_h = shape.component.is_effectively_flipped_h() ^ shape.common.flip_h;
            let flip_v = shape.component.is_effectively_flipped_v() ^ shape.common.flip_v;
            let rot = if shape.component.rotation_angle != 0 {
                f64::from(shape.component.rotation_angle)
            } else {
                shape.common.rotation_deg
            };
            let (node, commands) = render_picture(
                pic,
                bounds,
                flip_h,
                flip_v,
                rot,
                bytes.as_deref(),
                ctx.arena.as_deref_mut(),
            );
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        DrawingGeometry::Form(form) => {
            let (node, commands) = render_form_object(form, bounds, &ctx.form_typography);
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        DrawingGeometry::TextArt(ta) => {
            let fill = resolve_fill_brushes(&shape.component.fill, bounds, ctx)
                .into_iter()
                .next();
            let (mut node, mut commands) = render_textart(
                ta,
                bounds,
                fill,
                &shape.component.border_line,
                &shape.component.shadow,
            );
            if let Some(m) = build_component_transform(
                &shape.component,
                shape.common.rotation_deg,
                shape.common.flip_h,
                shape.common.flip_v,
                bounds,
            ) {
                node = LayerNode::Transform {
                    matrix: m,
                    child: Box::new(node),
                };
                let mut wrapped = Vec::with_capacity(commands.len() + 3);
                wrapped.push(PaintCommand::Save);
                wrapped.push(PaintCommand::ConcatTransform(m));
                wrapped.extend(commands);
                wrapped.push(PaintCommand::Restore);
                commands = wrapped;
            }
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        DrawingGeometry::Equation(eq) => {
            let font_sz = eq.base_size.to_px().clamp(6.0, 96.0);
            let (_, commands) = equation::render_equation_to_paint(
                &eq.script, origin_x, origin_y, font_sz, eq.color,
            );
            let node = LayerNode::semantic_group(
                SemanticRole::Equation,
                vec![LayerNode::leaf(commands.clone())],
            );
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        DrawingGeometry::Ole(ole) => {
            let payload = ole
                .preview
                .as_ref()
                .map(|p| p.data.as_slice())
                .or_else(|| ctx.get_bin_data(ole.bin_data_id))
                .map(|b| b.to_vec());
            let mut pic = crate::model::shapes::RichPictureObject {
                border_edge: ole.border_line,
                bin_data_id: ole.bin_data_id,
                ..Default::default()
            };
            pic.img_dim = (ole.extent_x.unsigned_abs(), ole.extent_y.unsigned_abs());
            let (node, commands) = render_picture(
                &pic,
                bounds,
                false,
                false,
                0.0,
                payload.as_deref(),
                ctx.arena.as_deref_mut(),
            );
            ShapeRenderOutput {
                node,
                commands,
                bounds,
                text_box_rect,
            }
        }
        _ => {
            let mut inner_cmds = match &shape.geometry {
                DrawingGeometry::Line(line) => render_line_shape(line, &shape.component, bounds),
                DrawingGeometry::Rect(rect) => {
                    let path = build_rect_path(rect, &shape.component, bounds);
                    paint_vector_shape(path, &shape.component, bounds, true, ctx)
                }
                DrawingGeometry::Ellipse(ell) => {
                    let path = build_ellipse_path(ell, &shape.component, bounds);
                    let allow_fill =
                        !ell.has_arc || ell.arc_type != crate::model::shapes::ArcType::Normal;
                    paint_vector_shape(path, &shape.component, bounds, allow_fill, ctx)
                }
                DrawingGeometry::Arc(arc) => {
                    let path = build_arc_path(arc, &shape.component, bounds);
                    let allow_fill = arc.arc_type != crate::model::shapes::ArcType::Normal;
                    paint_vector_shape(path, &shape.component, bounds, allow_fill, ctx)
                }
                DrawingGeometry::Polygon(poly) => {
                    let path = build_polygon_path(poly, &shape.component, bounds);
                    paint_vector_shape(path, &shape.component, bounds, true, ctx)
                }
                DrawingGeometry::Curve(curve) => {
                    let (path, first_tan, last_tan) =
                        build_curve_path(curve, &shape.component, bounds);
                    let mut cmds =
                        paint_vector_shape(path, &shape.component, bounds, curve.closed, ctx);
                    if !curve.closed
                        && let Some((stroke, color, _)) =
                            resolve_shape_stroke(&shape.component.border_line)
                    {
                        if shape.component.border_line.head_arrow.style != ArrowStyle::Normal
                            && let Some((from, tip)) = first_tan
                            && let Some(dir) = outward_unit_dir(from, tip)
                        {
                            cmds.extend(build_arrow_commands(
                                tip,
                                dir,
                                shape.component.border_line.head_arrow,
                                stroke.width,
                                color,
                            ));
                        }
                        if shape.component.border_line.tail_arrow.style != ArrowStyle::Normal
                            && let Some((from, tip)) = last_tan
                            && let Some(dir) = outward_unit_dir(from, tip)
                        {
                            cmds.extend(build_arrow_commands(
                                tip,
                                dir,
                                shape.component.border_line.tail_arrow,
                                stroke.width,
                                color,
                            ));
                        }
                    }
                    cmds
                }
                DrawingGeometry::ConnectLine(conn) => render_connect_line_shape_with_obstacles(
                    conn,
                    &shape.component,
                    bounds,
                    &ctx.obstacles,
                ),
                DrawingGeometry::Video(_)
                | DrawingGeometry::Chart(_)
                | DrawingGeometry::Unknown(_) => {
                    if bounds.width > 0.0 && bounds.height > 0.0 {
                        vec![PaintCommand::StrokeRect {
                            rect: bounds,
                            stroke: StrokeStyle::solid(1.0),
                            color: PaintColor::rgb(160, 160, 160),
                        }]
                    } else {
                        Vec::new()
                    }
                }
                DrawingGeometry::Container(_)
                | DrawingGeometry::Picture(_)
                | DrawingGeometry::Form(_)
                | DrawingGeometry::TextArt(_)
                | DrawingGeometry::Equation(_)
                | DrawingGeometry::Ole(_) => unreachable!(),
            };

            let transform = build_component_transform(
                &shape.component,
                shape.common.rotation_deg,
                shape.common.flip_h,
                shape.common.flip_v,
                bounds,
            );
            let node = LayerNode::Group {
                transform,
                clip: None,
                opacity: 1.0,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(
                    GroupMetadata::with_role(SemanticRole::Shape)
                        .with_z_order(shape.common.z_order),
                ),
                children: vec![LayerNode::leaf(inner_cmds.clone())],
            };
            if let Some(m) = transform {
                let mut wrapped = Vec::with_capacity(inner_cmds.len() + 3);
                wrapped.push(PaintCommand::Save);
                wrapped.push(PaintCommand::ConcatTransform(m));
                wrapped.extend(inner_cmds);
                wrapped.push(PaintCommand::Restore);
                inner_cmds = wrapped;
            }
            ShapeRenderOutput {
                node,
                commands: inner_cmds,
                bounds,
                text_box_rect,
            }
        }
    }
}

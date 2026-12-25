//! Pure-Rust 256-level anti-aliased 2D software vector rasterizer, shaders, and compositor.
//!
//! 100% pure Rust, zero GPU dependencies, zero `unsafe`, and 100% WASM-safe.
//!
//! - [`spans`]: Horizontal RLE [`CoverageSpan`] compression, [`ScissorRect`], [`SpanBuffer`], and [`AlphaMask`].
//! - [`edge_aa`]: Analytical 256-level signed-area fractional coverage Active Edge Table rasterizer,
//!   adaptive quadratic/cubic Bezier flattening, and stroke-to-path expansion.
//! - [`shaders`]: Premultiplied RGBA software fragment shaders (`SolidShader`, `LinearGradientShader`,
//!   two-point conical `RadialGradientShader`, `SweepConicalShader`, `SquareGradientShader`,
//!   6 anti-aliased `HatchShader` patterns, and affine `ImagePatternShader`).
//! - [`compositor`]: Fast bit-packed `u32` premultiplied RGBA scanline compositor with Porter-Duff
//!   operators, all 12 W3C `BlendMode`s, scissor rect, and alpha-mask clipping.

pub mod color_mgmt;
pub mod compositor;
pub mod compositor_pro;
pub mod edge_aa;
pub mod filters_pro;
pub mod shaders;
pub mod spans;

#[cfg(test)]
mod tests;

pub use compositor::{
    CompositeMode, PorterDuffOp, apply_blend_mode, apply_porter_duff, composite_layer,
    composite_pixel, composite_shader_span, composite_solid_span, composite_spans, lerp_premul,
    modulate_premul, pack_premul, premultiply_color, premultiply_rgba, src_over_premul,
    unpack_premul, unpremultiply_to_rgba,
};
pub use edge_aa::{
    DEFAULT_FLATNESS_TOLERANCE, EdgeRasterizer, FlattenedContour, expand_stroke_to_path,
    flatten_vector_path, winding_to_coverage,
};
pub use shaders::{
    FragmentShader, GradientRamp, HatchShader, ImageFilterMode, ImagePatternShader,
    LinearGradientShader, RadialGradientShader, SolidShader, SquareGradientShader,
    SweepConicalShader, apply_spread,
};
pub use spans::{AlphaMask, CoverageSpan, ScissorRect, SpanBuffer, SpanBufferBuilder, div255};

use crate::paint::raster_pro::{RgbaImage, apply_image_effect_spec, decode_image_rgba};
use crate::paint::{
    BlendMode, ClipShape, FillRule, ImageEffectSpec, ImageFillMode, PaintBrush, PaintColor,
    PaintCommand, ResourceArena, SceneLayerTree, SpreadMode, StrokeGeometry, StrokeStyle,
    Transform2D, VectorPath,
};
use crate::units::RectPx;
use base64::Engine as _;

#[derive(Debug, Clone)]
struct ClipState {
    scissor: ScissorRect,
    mask: Option<AlphaMask>,
}

struct LayerState {
    parent_pixels: Vec<u32>,
    opacity: f32,
    blend_mode: BlendMode,
    scissor: ScissorRect,
    mask: Option<AlphaMask>,
}

/// Pure-Rust 256-level analytical software vector rasterizer targeting a premultiplied RGBA buffer.
///
/// Directly renders [`VectorPath`], [`PaintBrush`], [`PaintCommand`] streams, and hierarchical
/// [`SceneLayerTree`] scene graphs with transforms, nested scissor/path clipping, and isolated
/// opacity/blend-mode compositing layers.
pub struct SoftwareRasterizer {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    ctm: Transform2D,
    transform_stack: Vec<Transform2D>,
    clip: ClipState,
    clip_stack: Vec<ClipState>,
    layer_stack: Vec<LayerState>,
    edge_rasterizer: EdgeRasterizer,
    span_scratch: Vec<u32>,
    image_filter: ImageFilterMode,
}

impl SoftwareRasterizer {
    /// Allocate a transparent `(0, 0, 0, 0)` rasterizer canvas of size `width × height`.
    pub fn new(width: u32, height: u32) -> Self {
        let count = width as usize * height as usize;
        Self {
            width,
            height,
            pixels: vec![0; count],
            ctm: Transform2D::identity(),
            transform_stack: Vec::new(),
            clip: ClipState {
                scissor: ScissorRect::full(width, height),
                mask: None,
            },
            clip_stack: Vec::new(),
            layer_stack: Vec::new(),
            edge_rasterizer: EdgeRasterizer::new(),
            span_scratch: Vec::with_capacity(width as usize),
            image_filter: ImageFilterMode::Bilinear,
        }
    }

    /// Allocate a rasterizer canvas cleared to `bg`.
    pub fn new_with_color(width: u32, height: u32, bg: PaintColor) -> Self {
        let mut r = Self::new(width, height);
        r.clear(bg);
        r
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn image_filter(&self) -> ImageFilterMode {
        self.image_filter
    }

    pub fn set_image_filter(&mut self, filter: ImageFilterMode) {
        self.image_filter = filter;
    }

    /// Fill the entire current target buffer with `color` (ignoring clip/transform).
    pub fn clear(&mut self, color: PaintColor) {
        self.pixels.fill(premultiply_color(color));
    }

    /// Access the internal bit-packed premultiplied `u32` pixel buffer (`width * height`).
    #[inline]
    pub fn pixels_premul(&self) -> &[u32] {
        &self.pixels
    }

    /// Mutably access the internal bit-packed premultiplied `u32` pixel buffer.
    #[inline]
    pub fn pixels_premul_mut(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    /// Read a single premultiplied pixel at `(x, y)` (returns `0` if out of bounds).
    #[inline]
    pub fn pixel_premul(&self, x: u32, y: u32) -> u32 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.pixels[y as usize * self.width as usize + x as usize]
    }

    /// Read a single unpremultiplied straight RGBA8 pixel `[r, g, b, a]` at `(x, y)`.
    #[inline]
    pub fn pixel_rgba(&self, x: u32, y: u32) -> [u8; 4] {
        unpremultiply_to_rgba(self.pixel_premul(x, y))
    }

    /// Export the canvas as a straight (unpremultiplied) RGBA8 byte buffer (`width * height * 4`).
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &p in &self.pixels {
            out.extend_from_slice(&unpremultiply_to_rgba(p));
        }
        out
    }

    /// Export the canvas as a premultiplied RGBA8 byte buffer (`width * height * 4`).
    pub fn to_premul_rgba8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &p in &self.pixels {
            let (r, g, b, a) = unpack_premul(p);
            out.extend_from_slice(&[r, g, b, a]);
        }
        out
    }

    #[inline]
    pub fn current_transform(&self) -> Transform2D {
        self.ctm
    }

    pub fn set_transform(&mut self, transform: Transform2D) {
        if transform.is_finite() {
            self.ctm = transform;
        }
    }

    pub fn concat_transform(&mut self, transform: Transform2D) {
        if transform.is_finite() {
            self.ctm = self.ctm.compose(&transform);
        }
    }

    pub fn save(&mut self) {
        self.transform_stack.push(self.ctm);
    }

    pub fn restore(&mut self) {
        if let Some(prev) = self.transform_stack.pop() {
            self.ctm = prev;
        }
    }

    #[inline]
    pub fn current_scissor(&self) -> ScissorRect {
        self.clip.scissor
    }

    #[inline]
    pub fn current_mask(&self) -> Option<&AlphaMask> {
        self.clip.mask.as_ref()
    }

    /// Intersect the active scissor rect directly (without pushing to the clip stack).
    pub fn set_scissor(&mut self, scissor: ScissorRect) {
        self.clip.scissor = self.clip.scissor.intersect(&scissor);
    }

    /// Push a [`ClipShape`] (Rect, RoundedRect, or VectorPath) onto the clip stack,
    /// intersecting it with the current clip region.
    pub fn push_clip(&mut self, shape: &ClipShape) {
        self.clip_stack.push(self.clip.clone());

        let is_axis_aligned_ctm = self.ctm.b.abs() <= 1e-12 && self.ctm.c.abs() <= 1e-12;
        if let ClipShape::Rect(r) = shape
            && is_axis_aligned_ctm
        {
            let tr = self.ctm.transform_rect(*r);
            let x0_int = (tr.x - tr.x.round()).abs() <= 1e-6;
            let y0_int = (tr.y - tr.y.round()).abs() <= 1e-6;
            let x1 = tr.x + tr.width;
            let y1 = tr.y + tr.height;
            let x1_int = (x1 - x1.round()).abs() <= 1e-6;
            let y1_int = (y1 - y1.round()).abs() <= 1e-6;
            if x0_int && y0_int && x1_int && y1_int {
                let rect_scissor = ScissorRect::from_rect_px(tr, self.width, self.height);
                self.clip.scissor = self.clip.scissor.intersect(&rect_scissor);
                return;
            }
        }

        // General anti-aliased path clip (rounded rect, vector path, rotated/fractional rect).
        let (path, fill_rule) = match shape {
            ClipShape::Rect(r) => (
                VectorPath::from_rect(r.x, r.y, r.width, r.height),
                FillRule::NonZero,
            ),
            ClipShape::RoundedRect { rect, rx, ry } => (
                VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, *rx, *ry),
                FillRule::NonZero,
            ),
            ClipShape::VectorPath { path, fill_rule } => (path.clone(), *fill_rule),
        };

        let spans = self.edge_rasterizer.rasterize_path(
            &path,
            self.width,
            self.height,
            fill_rule,
            Some(&self.ctm),
            Some(self.clip.scissor),
        );

        // Tighten scissor to transformed shape bounds when finite.
        if let Some(bbox) = path.bounding_box() {
            let tbox = self.ctm.transform_rect(bbox);
            let tight = ScissorRect::from_rect_px(tbox, self.width, self.height);
            self.clip.scissor = self.clip.scissor.intersect(&tight);
        }

        match &mut self.clip.mask {
            Some(existing) => existing.intersect_spans(&spans),
            None => self.clip.mask = Some(spans.to_alpha_mask()),
        }
    }

    /// Pop the most recently pushed clip region.
    pub fn pop_clip(&mut self) {
        if let Some(prev) = self.clip_stack.pop() {
            self.clip = prev;
        }
    }

    /// Push an isolated offscreen compositing layer that will blend back onto the parent buffer
    /// with `opacity` and `blend_mode` upon [`Self::pop_layer`].
    pub fn push_layer(&mut self, opacity: f32, blend_mode: BlendMode) {
        let len = self.pixels.len();
        let parent_pixels = std::mem::replace(&mut self.pixels, vec![0; len]);
        self.layer_stack.push(LayerState {
            parent_pixels,
            opacity: opacity.clamp(0.0, 1.0),
            blend_mode,
            scissor: self.clip.scissor,
            mask: self.clip.mask.clone(),
        });
    }

    /// Composite the active offscreen layer back onto the parent buffer and restore it.
    pub fn pop_layer(&mut self) {
        if let Some(layer) = self.layer_stack.pop() {
            let child_pixels = std::mem::replace(&mut self.pixels, layer.parent_pixels);
            composite_layer(
                &mut self.pixels,
                &child_pixels,
                self.width,
                self.height,
                layer.opacity,
                CompositeMode::from(layer.blend_mode),
                layer.scissor,
                layer.mask.as_ref(),
            );
        }
    }

    /// Rasterize a [`VectorPath`] using any custom [`FragmentShader`] and [`CompositeMode`].
    pub fn fill_path_with_shader<S: FragmentShader + ?Sized>(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        shader: &S,
        mode: CompositeMode,
    ) {
        if self.clip.scissor.is_empty() || path.is_empty() {
            return;
        }
        let spans = self.edge_rasterizer.rasterize_path(
            path,
            self.width,
            self.height,
            fill_rule,
            Some(&self.ctm),
            Some(self.clip.scissor),
        );
        composite_spans(
            &mut self.pixels,
            self.width,
            self.height,
            &spans,
            shader,
            mode,
            self.clip.scissor,
            self.clip.mask.as_ref(),
            &mut self.span_scratch,
        );
    }

    /// Rasterize a [`VectorPath`] filled with `brush` using `SrcOver`.
    pub fn fill_path(&mut self, path: &VectorPath, fill_rule: FillRule, brush: &PaintBrush) {
        self.fill_path_with_resources(path, fill_rule, brush, None, CompositeMode::default());
    }

    /// Rasterize a [`VectorPath`] filled with `brush` using an explicit [`CompositeMode`].
    pub fn fill_path_with_mode(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        brush: &PaintBrush,
        mode: CompositeMode,
    ) {
        self.fill_path_with_resources(path, fill_rule, brush, None, mode);
    }

    /// Rasterize a [`VectorPath`] filled with `brush`, resolving image patterns from `resources`.
    pub fn fill_path_with_resources(
        &mut self,
        path: &VectorPath,
        fill_rule: FillRule,
        brush: &PaintBrush,
        resources: Option<&ResourceArena>,
        mode: CompositeMode,
    ) {
        if self.clip.scissor.is_empty() || path.is_empty() {
            return;
        }
        let inv_ctm = self.ctm.invert().unwrap_or_else(Transform2D::identity);
        match brush {
            PaintBrush::Solid(color) => {
                let shader = SolidShader::new(*color);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                let shader = LinearGradientShader::new(*x0, *y0, *x1, *y1, stops, *spread)
                    .with_inv_transform(inv_ctm);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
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
                let shader =
                    RadialGradientShader::from_focal(*cx, *cy, *r, *fx, *fy, stops, *spread)
                        .with_inv_transform(inv_ctm);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                let shader = SweepConicalShader::from_degrees(
                    *cx,
                    *cy,
                    *start_angle,
                    stops,
                    SpreadMode::Repeat,
                )
                .with_inv_transform(inv_ctm);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
            }
            PaintBrush::SquareGradient { rect, stops } => {
                let shader = SquareGradientShader::new(*rect, stops, SpreadMode::Pad)
                    .with_inv_transform(inv_ctm);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                let shader = HatchShader::from_pt(*kind, *fg, *bg, *spacing_pt, *line_width_pt)
                    .with_inv_transform(inv_ctm);
                self.fill_path_with_shader(path, fill_rule, &shader, mode);
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode: fill_mode,
                opacity,
                transform,
            } => {
                let Some(res) = resources.and_then(|arena| arena.get_image(*resource_id)) else {
                    return;
                };
                let Ok(img) = decode_image_rgba(&res.data) else {
                    return;
                };
                if img.width == 0 || img.height == 0 {
                    return;
                }
                let bbox = path.bounding_box().unwrap_or(RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: f64::from(img.width),
                    height: f64::from(img.height),
                });
                let shader_opt = build_image_pattern_shader(
                    &img,
                    bbox,
                    *fill_mode,
                    *opacity,
                    transform,
                    &self.ctm,
                    self.image_filter,
                );
                if let Some(shader) = shader_opt {
                    self.fill_path_with_shader(path, fill_rule, &shader, mode);
                }
            }
        }
    }

    /// Stroke a [`VectorPath`] with full analytical anti-aliasing, dashes, caps, and joins.
    pub fn stroke_path(&mut self, path: &VectorPath, stroke: &StrokeStyle, color: PaintColor) {
        self.stroke_path_with_mode(path, stroke, color, CompositeMode::default());
    }

    /// Stroke a [`VectorPath`] using an explicit [`CompositeMode`].
    pub fn stroke_path_with_mode(
        &mut self,
        path: &VectorPath,
        stroke: &StrokeStyle,
        color: PaintColor,
        mode: CompositeMode,
    ) {
        if self.clip.scissor.is_empty()
            || path.is_empty()
            || !stroke.width.is_finite()
            || stroke.width <= 0.0
        {
            return;
        }
        let expanded = expand_stroke_to_path(path, stroke, DEFAULT_FLATNESS_TOLERANCE);
        if expanded.is_empty() {
            return;
        }
        let shader = SolidShader::new(color);
        self.fill_path_with_shader(&expanded, FillRule::NonZero, &shader, mode);
    }

    /// Fill an axis-aligned rectangle in local space with `brush`.
    pub fn fill_rect(&mut self, rect: RectPx, brush: &PaintBrush) {
        let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
        self.fill_path(&path, FillRule::NonZero, brush);
    }

    /// Stroke an axis-aligned rectangle in local space.
    pub fn stroke_rect(&mut self, rect: RectPx, stroke: &StrokeStyle, color: PaintColor) {
        let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
        self.stroke_path(&path, stroke, color);
    }

    /// Draw an ellipse with optional fill brush and/or stroke.
    pub fn draw_ellipse(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        fill: Option<&PaintBrush>,
        stroke: Option<(&StrokeStyle, PaintColor)>,
    ) {
        let path = VectorPath::from_ellipse(cx, cy, rx, ry);
        if let Some(brush) = fill {
            self.fill_path(&path, FillRule::NonZero, brush);
        }
        if let Some((style, color)) = stroke {
            self.stroke_path(&path, style, color);
        }
    }

    /// Replay a flat slice of Paint IR v2 [`PaintCommand`]s onto this canvas.
    pub fn render_commands(
        &mut self,
        commands: &[PaintCommand],
        resources: Option<&ResourceArena>,
    ) {
        for cmd in commands {
            self.execute_command(cmd, resources);
        }
    }

    /// Render a complete hierarchical [`SceneLayerTree`] directly to this canvas.
    pub fn render_scene_tree(&mut self, tree: &SceneLayerTree) {
        self.render_scene_tree_with_resources(tree, None);
    }

    /// Render a complete hierarchical [`SceneLayerTree`] with external [`ResourceArena`] lookup.
    pub fn render_scene_tree_with_resources(
        &mut self,
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
    ) {
        let commands = tree.flatten_to_commands();
        self.render_commands(&commands, resources);
    }

    /// Convenience helper: allocate a rasterizer sized to `tree`, render it, and return `(width, height, rgba8)`.
    pub fn rasterize_scene_to_rgba8(
        tree: &SceneLayerTree,
        resources: Option<&ResourceArena>,
    ) -> (u32, u32, Vec<u8>) {
        let w = tree.width_px.ceil().max(1.0) as u32;
        let h = tree.height_px.ceil().max(1.0) as u32;
        let mut raster = Self::new(w, h);
        raster.render_scene_tree_with_resources(tree, resources);
        (w, h, raster.to_rgba8())
    }

    fn execute_command(&mut self, cmd: &PaintCommand, resources: Option<&ResourceArena>) {
        match cmd {
            PaintCommand::Save => self.save(),
            PaintCommand::Restore => self.restore(),
            PaintCommand::ConcatTransform(m) => self.concat_transform(*m),
            PaintCommand::PushClip { shape } => self.push_clip(shape),
            PaintCommand::PopClip => self.pop_clip(),
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                ..
            } => self.push_layer(*opacity, *blend_mode),
            PaintCommand::PopOpacity => self.pop_layer(),
            PaintCommand::FillRect { rect, brush } => {
                let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
                self.fill_path_with_resources(
                    &path,
                    FillRule::NonZero,
                    brush,
                    resources,
                    CompositeMode::default(),
                );
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                self.stroke_rect(*rect, stroke, *color);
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
                if *border_style != crate::paint::BorderLineStyle::None
                    && *border_style != crate::paint::BorderLineStyle::Solid
                {
                    let plan =
                        border_style.resolve_stroke_plan(*x1, *y1, *x2, *y2, stroke.width, *color);
                    for pass in &plan.strokes {
                        match &pass.geometry {
                            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                                let mut p = VectorPath::with_capacity(2);
                                p.move_to(*x1, *y1).line_to(*x2, *y2);
                                self.stroke_path(&p, &pass.style, pass.color);
                            }
                            StrokeGeometry::Path(p) => {
                                self.stroke_path(p, &pass.style, pass.color);
                            }
                        }
                    }
                } else {
                    let mut p = VectorPath::with_capacity(2);
                    p.move_to(*x1, *y1).line_to(*x2, *y2);
                    self.stroke_path(&p, stroke, *color);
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
                let path = VectorPath::from_ellipse(*cx, *cy, *rx, *ry);
                if let Some(brush) = fill {
                    self.fill_path_with_resources(
                        &path,
                        FillRule::NonZero,
                        brush,
                        resources,
                        CompositeMode::default(),
                    );
                }
                if let Some((style, color)) = stroke {
                    self.stroke_path(&path, style, *color);
                }
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                self.fill_path_with_resources(
                    path,
                    *fill_rule,
                    brush,
                    resources,
                    CompositeMode::default(),
                );
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                self.stroke_path(path, stroke, *color);
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                let Some(res) = resources.and_then(|arena| arena.get_image(*resource_id)) else {
                    return;
                };
                let Ok(decoded) = decode_image_rgba(&res.data) else {
                    return;
                };
                let processed = if *effect != ImageEffectSpec::default() {
                    apply_image_effect_spec(&decoded, effect)
                } else {
                    decoded
                };
                self.draw_rgba_image(&processed, *rect, *source_crop, *opacity);
            }
            PaintCommand::DrawInlineImage {
                rect,
                data_base64,
                opacity,
                ..
            } => {
                let Ok(bytes) =
                    base64::engine::general_purpose::STANDARD.decode(data_base64.trim())
                else {
                    return;
                };
                let Ok(decoded) = decode_image_rgba(&bytes) else {
                    return;
                };
                self.draw_rgba_image(&decoded, *rect, None, *opacity);
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                self.save();
                self.concat_transform(Transform2D::translate(*x, *y));
                if let Some(color) = fill {
                    self.fill_path(path, FillRule::NonZero, &PaintBrush::Solid(*color));
                }
                if let Some((style, color)) = stroke {
                    self.stroke_path(path, style, *color);
                }
                self.restore();
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                let width = (*font_size_px * 0.08).clamp(0.6, 2.5);
                let plan =
                    style.resolve_stroke_plan(*x1, *baseline_y, *x2, *baseline_y, width, *color);
                for pass in &plan.strokes {
                    match &pass.geometry {
                        StrokeGeometry::Line { x1, y1, x2, y2 } => {
                            let mut p = VectorPath::with_capacity(2);
                            p.move_to(*x1, *y1).line_to(*x2, *y2);
                            self.stroke_path(&p, &pass.style, pass.color);
                        }
                        StrokeGeometry::Path(p) => {
                            self.stroke_path(p, &pass.style, pass.color);
                        }
                    }
                }
            }
            PaintCommand::TextControlMark { rect, color, .. } => {
                self.stroke_rect(*rect, &StrokeStyle::solid(0.75), *color);
            }
            PaintCommand::DebugBox { rect, is_table, .. } => {
                let color = if *is_table {
                    PaintColor::rgba(0, 128, 255, 180)
                } else {
                    PaintColor::rgba(255, 64, 64, 180)
                };
                self.stroke_rect(*rect, &StrokeStyle::solid(1.0), color);
            }
            PaintCommand::DrawText { .. } | PaintCommand::Annotation(_) => {
                // Text glyph outlines are rendered via `DrawGlyphOutline`; annotations are metadata.
            }
        }
    }

    fn draw_rgba_image(
        &mut self,
        img: &RgbaImage,
        dst_rect: RectPx,
        source_crop: Option<RectPx>,
        opacity: f32,
    ) {
        if img.width == 0
            || img.height == 0
            || dst_rect.width <= 0.0
            || dst_rect.height <= 0.0
            || opacity <= 0.0
        {
            return;
        }
        let crop = source_crop.unwrap_or(RectPx {
            x: 0.0,
            y: 0.0,
            width: f64::from(img.width),
            height: f64::from(img.height),
        });
        if crop.width <= 0.0 || crop.height <= 0.0 {
            return;
        }

        // Map local dst_rect -> source crop coordinates:
        // u = crop.x + (x - dst_rect.x) * (crop.width / dst_rect.width)
        let sx = crop.width / dst_rect.width;
        let sy = crop.height / dst_rect.height;
        let local_to_src = Transform2D::translate(crop.x, crop.y)
            .compose(&Transform2D::scale(sx, sy))
            .compose(&Transform2D::translate(-dst_rect.x, -dst_rect.y));
        let Some(inv_ctm) = self.ctm.invert() else {
            return;
        };
        let canvas_to_src = local_to_src.compose(&inv_ctm);

        let shader = ImagePatternShader::from_rgba8(
            img.width,
            img.height,
            &img.data,
            self.image_filter,
            SpreadMode::Pad,
            SpreadMode::Pad,
            canvas_to_src,
        )
        .with_opacity(opacity);

        let path = VectorPath::from_rect(dst_rect.x, dst_rect.y, dst_rect.width, dst_rect.height);
        self.fill_path_with_shader(&path, FillRule::NonZero, &shader, CompositeMode::default());
    }
}

fn build_image_pattern_shader(
    img: &RgbaImage,
    bbox: RectPx,
    mode: ImageFillMode,
    opacity: f32,
    brush_transform: &Transform2D,
    ctm: &Transform2D,
    filter: ImageFilterMode,
) -> Option<ImagePatternShader> {
    let iw = f64::from(img.width);
    let ih = f64::from(img.height);
    if iw <= 0.0 || ih <= 0.0 || bbox.width <= 0.0 || bbox.height <= 0.0 {
        return None;
    }

    let (spread_x, spread_y, transparent_outside, placement) = match mode {
        ImageFillMode::TileAll => (
            SpreadMode::Repeat,
            SpreadMode::Repeat,
            false,
            Transform2D::translate(bbox.x, bbox.y),
        ),
        ImageFillMode::TileHorzTop => (
            SpreadMode::Repeat,
            SpreadMode::Pad,
            false,
            Transform2D::translate(bbox.x, bbox.y),
        ),
        ImageFillMode::TileHorzBottom => (
            SpreadMode::Repeat,
            SpreadMode::Pad,
            false,
            Transform2D::translate(bbox.x, bbox.y + bbox.height - ih),
        ),
        ImageFillMode::TileVertLeft => (
            SpreadMode::Pad,
            SpreadMode::Repeat,
            false,
            Transform2D::translate(bbox.x, bbox.y),
        ),
        ImageFillMode::TileVertRight => (
            SpreadMode::Pad,
            SpreadMode::Repeat,
            false,
            Transform2D::translate(bbox.x + bbox.width - iw, bbox.y),
        ),
        ImageFillMode::Total => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            false,
            Transform2D::translate(bbox.x, bbox.y)
                .compose(&Transform2D::scale(bbox.width / iw, bbox.height / ih)),
        ),
        ImageFillMode::Zoom => {
            let s = (bbox.width / iw).min(bbox.height / ih);
            let ox = bbox.x + (bbox.width - iw * s) * 0.5;
            let oy = bbox.y + (bbox.height - ih * s) * 0.5;
            (
                SpreadMode::Pad,
                SpreadMode::Pad,
                true,
                Transform2D::translate(ox, oy).compose(&Transform2D::scale(s, s)),
            )
        }
        ImageFillMode::Center => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(
                bbox.x + (bbox.width - iw) * 0.5,
                bbox.y + (bbox.height - ih) * 0.5,
            ),
        ),
        ImageFillMode::CenterTop => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x + (bbox.width - iw) * 0.5, bbox.y),
        ),
        ImageFillMode::CenterBottom => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x + (bbox.width - iw) * 0.5, bbox.y + bbox.height - ih),
        ),
        ImageFillMode::LeftCenter => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x, bbox.y + (bbox.height - ih) * 0.5),
        ),
        ImageFillMode::LeftTop => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x, bbox.y),
        ),
        ImageFillMode::LeftBottom => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x, bbox.y + bbox.height - ih),
        ),
        ImageFillMode::RightCenter => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x + bbox.width - iw, bbox.y + (bbox.height - ih) * 0.5),
        ),
        ImageFillMode::RightTop => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x + bbox.width - iw, bbox.y),
        ),
        ImageFillMode::RightBottom => (
            SpreadMode::Pad,
            SpreadMode::Pad,
            true,
            Transform2D::translate(bbox.x + bbox.width - iw, bbox.y + bbox.height - ih),
        ),
    };

    let forward = ctm.compose(brush_transform).compose(&placement);
    let inv = forward.invert()?;
    Some(
        ImagePatternShader::from_rgba8(
            img.width, img.height, &img.data, filter, spread_x, spread_y, inv,
        )
        .with_opacity(opacity)
        .with_transparent_outside(transparent_outside),
    )
}

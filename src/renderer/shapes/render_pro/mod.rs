//! Complete DrawingML / Hancom Shape Effects, WordArt/TextArt & Theme Styling Engine.
//!
//! Modular architecture:
//! - [`wordart_warp`]: 24-warp WordArt / Hancom 글맵시 parametric geometry engine with
//!   numerical Jacobian Bézier control-point transport and adaptive subdivision.
//! - [`fill_stroke_pro`]: 48 built-in hatch/pattern fills, multi-stop linear/radial/path/
//!   rectangular/conical gradients with focus point, `srcRect`/`fillRect` cropped & tiled
//!   image fills, 5 compound stroke types, and 12 custom line-end markers.
//! - [`effects_3d_pro`]: Outer/inner/perspective drop shadows, glossy floor reflection,
//!   outer glow, soft-edge alpha feathering, 3D orthographic/perspective camera projection,
//!   12 analytical bevel profiles, and 6 Phong/Blinn-Phong multi-light rigs.
//! - [`theme_engine`]: 12-slot Office/Hancom theme color system, sRGB↔HSL color transform
//!   pipeline, 10 curated built-in palettes, and DrawingML/SmartArt/Chart style matrices.

pub mod effects_3d_pro;
pub mod fill_stroke_pro;
pub mod theme_engine;
pub mod wordart_warp;

#[cfg(test)]
mod tests;

pub use effects_3d_pro::{
    BevelProfileKind, BevelSurfaceSpec, Camera3DSpec, CameraPreset, InnerShadowProSpec, LightRig3D,
    LightRigKind, LightSource3D, Mat4, OuterGlowProSpec, OuterShadowProSpec,
    PerspectiveShadowProSpec, ProjectedPoint, ProjectionMode, ReflectionProSpec, Shape3DProSpec,
    SoftEdgeProSpec, SurfaceMaterial3D, Vec3, build_reflection_layer, compute_bevel_normal,
    emit_3d_extrusion_behind, emit_3d_top_bevel_overlay, emit_inner_shadow_pro,
    emit_outer_glow_pro, emit_outer_shadow_pro, emit_perspective_shadow_pro,
    emit_soft_edge_fill_pro, project_path_3d, project_point_3d, shade_surface_3d,
};
pub use fill_stroke_pro::{
    CompoundLineKind, CompoundStrokeBand, HatchPatternKind, HatchPatternSpec, ImageFillPlacement,
    LineEndMarkerKind, LineEndMarkerSpec, MarkerScaleTier, NormalizedCropRect, OpenPathEndpoints,
    ProFillSpec, ProGradientKind, ProGradientSpec, ProImageFillSpec, ProImageSource, ProStrokeSpec,
    StrokeDashPreset, compound_line_bands, compute_image_fill_tiles, emit_hatch_pattern_fill,
    emit_line_end_marker, emit_pro_gradient_fill, emit_pro_image_fill, emit_pro_stroke,
    extract_open_path_endpoints, generate_hatch_tile_commands, hatch_pattern_mask_8x8,
    marker_trim_distance, normalize_gradient_stops, offset_polyline_parallel,
    offset_vector_path_parallel,
};
pub use theme_engine::{
    ColorTransform, HslColor, MatrixEffectEntry, MatrixFillEntry, MatrixLineEntry,
    ResolvedMatrixStyle, StyleMatrixRef, ThemeColorRef, ThemeColorSlot, ThemeFontScheme,
    ThemePalette, ThemePalettePreset, ThemeStyleMatrix, apply_color_transforms, contrast_ratio,
    hsl_to_rgb, linear_to_srgb, relative_luminance, rgb_to_hsl, srgb_to_linear,
};
pub use wordart_warp::{
    WarpAdjustments, WarpPathOptions, WordArtAlignment, WordArtSpec, WordArtWarpKind,
    build_wordart_vector_path, eval_warp_jacobian, eval_warp_uv, render_wordart_to_layer,
    sample_warp_grid, warp_vector_path,
};

use crate::paint::{
    BlendMode, FillRule, GroupMetadata, LayerNode, LineCap, LineJoin, PaintColor, PaintCommand,
    PaintPlane, RenderProfile, SceneLayerTree, SemanticRole, Transform2D, VectorPath,
};
use crate::renderer::shapes::presets::{AdjustmentValues, PresetShapeKind, build_preset_geometry};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

// ── Composable Shape Effect Pipeline ─────────────────────────────────────────

/// Ordered, composable DrawingML / Hancom shape visual-effects pipeline.
///
/// Effects execute in canonical visual stacking order:
/// 1. Behind-shape pass: perspective shadow → outer shadow → outer glow → 3D extrusion walls →
///    glossy floor reflection.
/// 2. Surface pass: primary fill (or soft-edge feathered fill) → clipped inner shadow → 3D top
///    bevel rim shading.
/// 3. Foreground pass: compound outline stroke, interior preset details, and line-end markers.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeEffectPipeline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_shadow: Option<OuterShadowProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_shadow: Option<InnerShadowProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perspective_shadow: Option<PerspectiveShadowProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflection: Option<ReflectionProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_glow: Option<OuterGlowProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soft_edge: Option<SoftEdgeProSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape_3d: Option<Shape3DProSpec>,
}

impl ShapeEffectPipeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.outer_shadow.is_none()
            && self.inner_shadow.is_none()
            && self.perspective_shadow.is_none()
            && self.reflection.is_none()
            && self.outer_glow.is_none()
            && self.soft_edge.is_none()
            && self.shape_3d.is_none()
    }

    pub fn with_outer_shadow(mut self, spec: OuterShadowProSpec) -> Self {
        self.outer_shadow = Some(spec);
        self
    }

    pub fn with_inner_shadow(mut self, spec: InnerShadowProSpec) -> Self {
        self.inner_shadow = Some(spec);
        self
    }

    pub fn with_perspective_shadow(mut self, spec: PerspectiveShadowProSpec) -> Self {
        self.perspective_shadow = Some(spec);
        self
    }

    pub fn with_reflection(mut self, spec: ReflectionProSpec) -> Self {
        self.reflection = Some(spec);
        self
    }

    pub fn with_outer_glow(mut self, spec: OuterGlowProSpec) -> Self {
        self.outer_glow = Some(spec);
        self
    }

    pub fn with_soft_edge(mut self, spec: SoftEdgeProSpec) -> Self {
        self.soft_edge = Some(spec);
        self
    }

    pub fn with_shape_3d(mut self, spec: Shape3DProSpec) -> Self {
        self.shape_3d = Some(spec);
        self
    }

    /// Construct an effect pipeline from a resolved [`MatrixEffectEntry`].
    pub fn from_matrix_effect(entry: MatrixEffectEntry) -> Self {
        let mut pipe = Self::new();
        if entry.shadow_alpha > 0 {
            pipe.outer_shadow = Some(OuterShadowProSpec {
                offset_x: entry.shadow_offset_px,
                offset_y: entry.shadow_offset_px,
                blur_radius: entry.shadow_blur_px,
                color: PaintColor::rgba(15, 23, 42, entry.shadow_alpha),
                ..OuterShadowProSpec::default()
            });
        }
        if entry.bevel_width_px > 0.25 && entry.bevel_height_px > 0.05 {
            pipe.shape_3d = Some(Shape3DProSpec {
                camera: Camera3DSpec::from_preset(CameraPreset::OrthographicFront),
                light_rig: LightRig3D::from_kind(LightRigKind::ThreePt),
                material: SurfaceMaterial3D::plastic(),
                extrusion_depth_px: 0.0,
                extrusion_color: None,
                top_bevel: Some(BevelSurfaceSpec {
                    profile: BevelProfileKind::Circle,
                    width_px: entry.bevel_width_px,
                    height_px: entry.bevel_height_px,
                }),
                bottom_bevel: None,
                bevel_steps: 4,
            });
        }
        if entry.glossy_reflection {
            pipe.reflection = Some(ReflectionProSpec::default());
        }
        pipe
    }

    /// Estimate the conservative visual bounding rectangle enclosing `bounds` plus all active
    /// shadows, glows, reflections, and 3D extrusions.
    pub fn expanded_effect_bounds(&self, bounds: RectPx) -> RectPx {
        let mut pad_l = 0.0f64;
        let mut pad_r = 0.0f64;
        let mut pad_t = 0.0f64;
        let mut pad_b = 0.0f64;

        if let Some(sh) = self.outer_shadow {
            let blur = sh.blur_radius.max(0.0) + sh.spread_px.max(0.0);
            pad_l = pad_l.max((-sh.offset_x).max(0.0) + blur);
            pad_r = pad_r.max(sh.offset_x.max(0.0) + blur);
            pad_t = pad_t.max((-sh.offset_y).max(0.0) + blur);
            pad_b = pad_b.max(sh.offset_y.max(0.0) + blur);
        }
        if let Some(psh) = self.perspective_shadow {
            let extra =
                psh.blur_radius.max(0.0) + bounds.height * psh.scale_y.abs().clamp(0.1, 1.5);
            pad_l = pad_l.max(extra);
            pad_r = pad_r.max(extra);
            pad_b = pad_b.max(psh.offset_y.max(0.0) + extra);
        }
        if let Some(glow) = self.outer_glow {
            let r = glow.radius_px.max(0.0);
            pad_l = pad_l.max(r);
            pad_r = pad_r.max(r);
            pad_t = pad_t.max(r);
            pad_b = pad_b.max(r);
        }
        if let Some(refl) = self.reflection {
            let h = refl.distance.max(0.0) + bounds.height * refl.size_ratio.clamp(0.0, 1.0);
            pad_b = pad_b.max(h);
        }
        if let Some(s3d) = &self.shape_3d {
            let d = s3d.extrusion_depth_px.max(0.0);
            pad_l = pad_l.max(d);
            pad_r = pad_r.max(d);
            pad_t = pad_t.max(d);
            pad_b = pad_b.max(d);
        }

        RectPx {
            x: bounds.x - pad_l,
            y: bounds.y - pad_t,
            width: (bounds.width + pad_l + pad_r).max(0.0),
            height: (bounds.height + pad_t + pad_b).max(0.0),
        }
    }
}

// ── Theme-Aware Fill & Stroke Sources ────────────────────────────────────────

/// Fill binding for [`ShapeRenderStyle`], supporting direct fills, theme scheme colors, or
/// full DrawingML style-matrix entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "camelCase")]
pub enum ShapeFillSource {
    Direct(ProFillSpec),
    ThemeColor(ThemeColorRef),
    ThemeMatrix(StyleMatrixRef),
}

impl Default for ShapeFillSource {
    fn default() -> Self {
        Self::ThemeColor(ThemeColorRef::scheme(ThemeColorSlot::Accent1))
    }
}

/// Stroke binding for [`ShapeRenderStyle`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "camelCase")]
pub enum ShapeStrokeSource {
    #[default]
    None,
    Direct(ProStrokeSpec),
    ThemeColor {
        color: ThemeColorRef,
        width_px: f64,
        #[serde(default)]
        compound: CompoundLineKind,
        #[serde(default)]
        dash: StrokeDashPreset,
        #[serde(default)]
        head_marker: LineEndMarkerSpec,
        #[serde(default)]
        tail_marker: LineEndMarkerSpec,
    },
    ThemeMatrix(StyleMatrixRef),
}

// ── Unified Shape Render Style ───────────────────────────────────────────────

/// Complete declarative styling descriptor for rendering a vector shape, DrawingML preset,
/// or WordArt element through [`render_styled_shape_to_scene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShapeRenderStyle {
    #[serde(default)]
    pub fill: ShapeFillSource,
    #[serde(default)]
    pub stroke: ShapeStrokeSource,
    #[serde(default)]
    pub effects: ShapeEffectPipeline,
    #[serde(default = "default_shape_opacity")]
    pub opacity: f32,
    #[serde(default)]
    pub blend_mode: BlendMode,
    #[serde(default)]
    pub rotation_deg: f64,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    #[serde(default)]
    pub z_order: i32,
    #[serde(default = "default_role")]
    pub semantic_role: SemanticRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

const fn default_shape_opacity() -> f32 {
    1.0
}

const fn default_role() -> SemanticRole {
    SemanticRole::Shape
}

impl Default for ShapeRenderStyle {
    fn default() -> Self {
        Self {
            fill: ShapeFillSource::default(),
            stroke: ShapeStrokeSource::None,
            effects: ShapeEffectPipeline::default(),
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            rotation_deg: 0.0,
            flip_h: false,
            flip_v: false,
            z_order: 0,
            semantic_role: SemanticRole::Shape,
            label: None,
        }
    }
}

impl ShapeRenderStyle {
    pub fn new() -> Self {
        Self::default()
    }

    /// Build a complete coordinated shape style directly from a DrawingML [`StyleMatrixRef`].
    pub fn from_style_matrix(style_ref: StyleMatrixRef, matrix: &ThemeStyleMatrix) -> Self {
        let effects = matrix
            .resolve_effect(style_ref.effect_idx)
            .map(ShapeEffectPipeline::from_matrix_effect)
            .unwrap_or_default();
        Self {
            fill: ShapeFillSource::ThemeMatrix(style_ref),
            stroke: ShapeStrokeSource::ThemeMatrix(style_ref),
            effects,
            ..Self::default()
        }
    }

    pub fn with_fill(mut self, fill: ProFillSpec) -> Self {
        self.fill = ShapeFillSource::Direct(fill);
        self
    }

    pub fn with_theme_fill(mut self, color_ref: ThemeColorRef) -> Self {
        self.fill = ShapeFillSource::ThemeColor(color_ref);
        self
    }

    pub fn with_stroke(mut self, stroke: ProStrokeSpec) -> Self {
        self.stroke = ShapeStrokeSource::Direct(stroke);
        self
    }

    pub fn with_effects(mut self, effects: ShapeEffectPipeline) -> Self {
        self.effects = effects;
        self
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_blend_mode(mut self, blend_mode: BlendMode) -> Self {
        self.blend_mode = blend_mode;
        self
    }

    pub fn with_rotation_deg(mut self, deg: f64) -> Self {
        self.rotation_deg = deg;
        self
    }

    pub fn with_z_order(mut self, z: i32) -> Self {
        self.z_order = z;
        self
    }

    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Resolve [`ShapeFillSource`] against `palette` and `matrix`.
    pub fn resolve_fill(&self, palette: &ThemePalette, matrix: &ThemeStyleMatrix) -> ProFillSpec {
        match &self.fill {
            ShapeFillSource::Direct(spec) => spec.clone(),
            ShapeFillSource::ThemeColor(color_ref) => {
                ProFillSpec::Solid(color_ref.resolve(palette, None))
            }
            ShapeFillSource::ThemeMatrix(style_ref) => {
                let ph = palette.color(style_ref.accent_slot);
                match matrix.resolve_fill(style_ref.fill_idx, palette, ph) {
                    MatrixFillEntry::None => ProFillSpec::None,
                    MatrixFillEntry::Solid(c) => ProFillSpec::Solid(c),
                    MatrixFillEntry::LinearGradient { angle_deg, stops } => {
                        ProFillSpec::Gradient(ProGradientSpec::linear(angle_deg, stops))
                    }
                    MatrixFillEntry::RadialGradient {
                        focus_x,
                        focus_y,
                        stops,
                    } => ProFillSpec::Gradient(ProGradientSpec::radial(focus_x, focus_y, stops)),
                }
            }
        }
    }

    /// Resolve [`ShapeStrokeSource`] against `palette` and `matrix`.
    pub fn resolve_stroke(
        &self,
        palette: &ThemePalette,
        matrix: &ThemeStyleMatrix,
    ) -> Option<ProStrokeSpec> {
        match &self.stroke {
            ShapeStrokeSource::None => None,
            ShapeStrokeSource::Direct(spec) => Some(spec.clone()),
            ShapeStrokeSource::ThemeColor {
                color,
                width_px,
                compound,
                dash,
                head_marker,
                tail_marker,
            } => Some(ProStrokeSpec {
                color: color.resolve(palette, None),
                width_px: *width_px,
                compound: *compound,
                dash: dash.clone(),
                cap: LineCap::Butt,
                join: LineJoin::Miter,
                miter_limit: 4.0,
                head_marker: *head_marker,
                tail_marker: *tail_marker,
            }),
            ShapeStrokeSource::ThemeMatrix(style_ref) => {
                let ph = palette.color(style_ref.accent_slot);
                matrix
                    .resolve_line(style_ref.line_idx, ph)
                    .map(|entry| ProStrokeSpec {
                        color: entry.color,
                        width_px: entry.width_px,
                        compound: CompoundLineKind::Single,
                        dash: if entry.dashed {
                            StrokeDashPreset::Dash
                        } else {
                            StrokeDashPreset::Solid
                        },
                        cap: LineCap::Butt,
                        join: LineJoin::Miter,
                        miter_limit: 4.0,
                        head_marker: LineEndMarkerSpec::NONE,
                        tail_marker: LineEndMarkerSpec::NONE,
                    })
            }
        }
    }
}

// ── Geometry Input & Render Output ───────────────────────────────────────────

/// Input geometry accepted by [`render_styled_shape_to_scene`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "geom", rename_all = "camelCase")]
pub enum StyledShapeGeometry {
    /// Custom vector path (open or closed) with explicit fill rule & auxiliary details.
    Path {
        path: VectorPath,
        #[serde(default)]
        fill_rule: FillRule,
        #[serde(default = "default_true")]
        fillable: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        detail_paths: Vec<VectorPath>,
    },
    /// Any of the 115 DrawingML parametric preset shapes.
    Preset {
        kind: PresetShapeKind,
        #[serde(default)]
        adjustments: AdjustmentValues,
    },
    /// Any of the 24 WordArt / Hancom 글맵시 parametric warp layouts.
    WordArt(WordArtSpec),
    /// Convenience axis-aligned rectangle or rounded rectangle.
    RoundedRect { rx: f64, ry: f64 },
}

const fn default_true() -> bool {
    true
}

/// Complete output of [`render_styled_shape_to_scene`].
#[derive(Debug, Clone, PartialEq)]
pub struct StyledShapeRenderResult {
    /// Structured hierarchical scene-graph node inserted into the [`SceneLayerTree`].
    pub node: LayerNode,
    /// Deterministic flattened Paint IR v2 commands matching `node`.
    pub commands: Vec<PaintCommand>,
    /// Sanitized shape bounds.
    pub bounds: RectPx,
    /// Conservative bounds expanded to cover active shadows, glow, reflection, and 3D extrusion.
    pub effect_bounds: RectPx,
    /// Inscribed text box rectangle when derived from a preset shape or rounded rect.
    pub text_rect: Option<RectPx>,
}

/// Render any [`StyledShapeGeometry`] with full fills, compound strokes, markers, 3D effects,
/// shadows, reflection, glow, and theme styling directly into `tree` on `plane`.
///
/// Guarantees finite coordinates, non-negative dimensions, valid opacities, valid gradient
/// stops, and strictly balanced clip/transform/opacity stacks so `validate_scene_tree` passes
/// cleanly.
pub fn render_styled_shape_to_scene(
    tree: &mut SceneLayerTree,
    plane: PaintPlane,
    geometry: &StyledShapeGeometry,
    bounds: RectPx,
    style: &ShapeRenderStyle,
    palette: &ThemePalette,
) -> StyledShapeRenderResult {
    let result = render_styled_shape_node(geometry, bounds, style, palette, tree.profile);
    tree.push_node(plane, result.node.clone());
    result
}

/// Render a styled shape into a standalone [`LayerNode`] and flat [`PaintCommand`] vector
/// without mutating a [`SceneLayerTree`].
pub fn render_styled_shape_node(
    geometry: &StyledShapeGeometry,
    bounds: RectPx,
    style: &ShapeRenderStyle,
    palette: &ThemePalette,
    profile: RenderProfile,
) -> StyledShapeRenderResult {
    let safe_bounds = sanitize_shape_bounds(bounds);
    let matrix = ThemeStyleMatrix::default();

    // 1. Resolve geometry into primary silhouette, detail paths, fill rule, and text rect.
    let (raw_path, detail_paths, fill_rule, fillable, text_rect) = match geometry {
        StyledShapeGeometry::Path {
            path,
            fill_rule,
            fillable,
            detail_paths,
        } => (
            path.clone(),
            detail_paths.clone(),
            *fill_rule,
            *fillable,
            Some(safe_bounds),
        ),
        StyledShapeGeometry::Preset { kind, adjustments } => {
            let geom = build_preset_geometry(*kind, safe_bounds, adjustments);
            (
                geom.path,
                geom.detail_paths,
                geom.fill_rule,
                geom.fillable,
                Some(geom.text_rect),
            )
        }
        StyledShapeGeometry::WordArt(spec) => {
            let path = build_wordart_vector_path(spec, safe_bounds);
            (path, Vec::new(), FillRule::NonZero, true, None)
        }
        StyledShapeGeometry::RoundedRect { rx, ry } => {
            let path = VectorPath::from_rounded_rect(
                safe_bounds.x,
                safe_bounds.y,
                safe_bounds.width,
                safe_bounds.height,
                *rx,
                *ry,
            );
            (path, Vec::new(), FillRule::NonZero, true, Some(safe_bounds))
        }
    };

    let resolved_fill = style.resolve_fill(palette, &matrix);
    let resolved_stroke = style.resolve_stroke(palette, &matrix);
    let base_color = if fillable {
        resolved_fill.representative_color()
    } else {
        resolved_stroke
            .as_ref()
            .map_or(palette.accent1, |s| s.color)
    };

    // If a non-flat 3D camera is active, project the front silhouette & detail paths to match
    // extruded 3D side walls seamlessly.
    let pivot_3d = Vec3::new(
        safe_bounds.x + safe_bounds.width * 0.5,
        safe_bounds.y + safe_bounds.height * 0.5,
        0.0,
    );
    let (front_path, front_details) = if let Some(s3d) = &style.effects.shape_3d
        && !s3d.camera.is_flat_front()
    {
        let p = project_path_3d(&raw_path, pivot_3d, 0.0, &s3d.camera);
        let d = detail_paths
            .iter()
            .map(|dp| project_path_3d(dp, pivot_3d, 0.0, &s3d.camera))
            .collect();
        (p, d)
    } else {
        (raw_path.clone(), detail_paths)
    };
    let front_bounds = front_path.bounding_box().unwrap_or(safe_bounds);

    let mut children: Vec<LayerNode> = Vec::with_capacity(5);

    // 2. Behind-shape effects pass (perspective shadow, outer shadow, outer glow, 3D extrusion).
    let mut behind_cmds = Vec::new();
    if let Some(psh) = &style.effects.perspective_shadow {
        emit_perspective_shadow_pro(&front_path, fill_rule, front_bounds, psh, &mut behind_cmds);
    }
    if let Some(osh) = &style.effects.outer_shadow {
        emit_outer_shadow_pro(&front_path, fill_rule, front_bounds, osh, &mut behind_cmds);
    }
    if let Some(glow) = &style.effects.outer_glow {
        emit_outer_glow_pro(&front_path, fill_rule, glow, &mut behind_cmds);
    }
    if let Some(s3d) = &style.effects.shape_3d {
        emit_3d_extrusion_behind(&raw_path, safe_bounds, base_color, s3d, &mut behind_cmds);
    }
    if !behind_cmds.is_empty() {
        children.push(LayerNode::leaf(behind_cmds));
    }

    // Glossy floor reflection layer (emitted behind/below the main face).
    if let Some(refl) = &style.effects.reflection
        && let Some(refl_node) =
            build_reflection_layer(&front_path, fill_rule, front_bounds, base_color, refl)
    {
        children.push(refl_node);
    }

    // 3. Primary surface fill + inner shadow + 3D top bevel shading.
    let mut surface_cmds = Vec::new();
    if fillable {
        if let Some(soft) = &style.effects.soft_edge {
            emit_soft_edge_fill_pro(&front_path, fill_rule, base_color, soft, &mut surface_cmds);
        } else {
            resolved_fill.emit(&front_path, fill_rule, front_bounds, &mut surface_cmds);
        }
        if let Some(ish) = &style.effects.inner_shadow {
            emit_inner_shadow_pro(&front_path, fill_rule, front_bounds, ish, &mut surface_cmds);
        }
        if let Some(s3d) = &style.effects.shape_3d {
            emit_3d_top_bevel_overlay(&raw_path, safe_bounds, base_color, s3d, &mut surface_cmds);
        }
    }
    if !surface_cmds.is_empty() {
        children.push(LayerNode::leaf(surface_cmds));
    }

    // 4. Foreground stroke, compound rails, markers, and interior preset detail lines.
    let mut stroke_cmds = Vec::new();
    if let Some(stroke_spec) = resolved_stroke {
        emit_pro_stroke(&front_path, &stroke_spec, &mut stroke_cmds);
        // Interior detail paths use single-rail stroke without end markers.
        let detail_stroke = ProStrokeSpec {
            compound: CompoundLineKind::Single,
            head_marker: LineEndMarkerSpec::NONE,
            tail_marker: LineEndMarkerSpec::NONE,
            ..stroke_spec
        };
        for detail in &front_details {
            emit_pro_stroke(detail, &detail_stroke, &mut stroke_cmds);
        }
    }
    if !stroke_cmds.is_empty() {
        children.push(LayerNode::leaf(stroke_cmds));
    }

    // 5. Compose transform (flip + rotation around bounds center) and wrap in LayerNode::Group.
    let transform =
        build_shape_transform(safe_bounds, style.rotation_deg, style.flip_h, style.flip_v);
    let opacity = if style.opacity.is_finite() {
        style.opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let metadata = GroupMetadata {
        role: Some(style.semantic_role),
        id: None,
        label: style.label.clone(),
        z_order: style.z_order,
        editor_only: false,
    };

    let node = LayerNode::Group {
        transform,
        clip: None,
        opacity,
        blend_mode: style.blend_mode,
        isolation: style.blend_mode != BlendMode::Normal || opacity < 0.999,
        metadata: Some(metadata),
        children,
    };

    let mut commands = Vec::new();
    node.flatten_into(profile, &mut commands);
    let base_min_x = safe_bounds.x.min(front_bounds.x);
    let base_min_y = safe_bounds.y.min(front_bounds.y);
    let base_max_x = (safe_bounds.x + safe_bounds.width).max(front_bounds.x + front_bounds.width);
    let base_max_y = (safe_bounds.y + safe_bounds.height).max(front_bounds.y + front_bounds.height);
    let effect_base = RectPx {
        x: base_min_x,
        y: base_min_y,
        width: (base_max_x - base_min_x).max(0.0),
        height: (base_max_y - base_min_y).max(0.0),
    };
    let effect_bounds = style.effects.expanded_effect_bounds(effect_base);

    StyledShapeRenderResult {
        node,
        commands,
        bounds: safe_bounds,
        effect_bounds,
        text_rect,
    }
}

fn sanitize_shape_bounds(b: RectPx) -> RectPx {
    RectPx {
        x: if b.x.is_finite() { b.x } else { 0.0 },
        y: if b.y.is_finite() { b.y } else { 0.0 },
        width: if b.width.is_finite() && b.width > 1e-6 {
            b.width
        } else {
            1.0
        },
        height: if b.height.is_finite() && b.height > 1e-6 {
            b.height
        } else {
            1.0
        },
    }
}

fn build_shape_transform(
    bounds: RectPx,
    rotation_deg: f64,
    flip_h: bool,
    flip_v: bool,
) -> Option<Transform2D> {
    let rot = if rotation_deg.is_finite() {
        rotation_deg
    } else {
        0.0
    };
    if rot.abs() <= 1e-6 && !flip_h && !flip_v {
        return None;
    }
    let cx = bounds.x + bounds.width * 0.5;
    let cy = bounds.y + bounds.height * 0.5;
    let sx = if flip_h { -1.0 } else { 1.0 };
    let sy = if flip_v { -1.0 } else { 1.0 };
    let m = Transform2D::translate(cx, cy)
        .compose(&Transform2D::rotate_deg(rot))
        .compose(&Transform2D::scale(sx, sy))
        .compose(&Transform2D::translate(-cx, -cy));
    (m.is_finite() && !m.is_identity()).then_some(m)
}

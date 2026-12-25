//! Hierarchical Paint IR v2 scene graph (`SceneLayerTree`), `LayerNode`, `Transform2D`,
//! `ClipShape`, `BlendMode`, `GroupMetadata`, and lossless flattening/lifting interop with
//! flat `PaintCommand` streams and v1 `PageLayerTree`.

use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, FillRule, GradientStop, LinkAnnotation, PaintBrush, PaintColor, PaintCommand,
    RotatedText, SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeStyle, TextDecorations,
    UnderlinePosition, UnderlineSpec, UnderlineStyle, VectorPath, fmt_svg_num,
};
use crate::paint::{
    PAINT_IR_SCHEMA_VERSION, PAINT_IR_V2_SCHEMA_VERSION, PageLayerTree, PaintLayer, PaintOp,
    ReplayPlane,
};
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Four canonical z-ordered planes for layered scene graph composition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PaintPlane {
    /// Page backgrounds, borders, watermarks, and behind-text master pages.
    MasterBackground = 0,
    /// Primary body text flow, tables, inline pictures, equations, and footnotes.
    FlowContent = 1,
    /// Floating objects and in-front-of-text overlays.
    FloatOverlay = 2,
    /// Foreground page chrome, annotations, track-change bars, and debug overlays.
    PageForeground = 3,
}

impl PaintPlane {
    pub const ALL: [Self; 4] = [
        Self::MasterBackground,
        Self::FlowContent,
        Self::FloatOverlay,
        Self::PageForeground,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn svg_name(self) -> &'static str {
        match self {
            Self::MasterBackground => "master-background",
            Self::FlowContent => "flow-content",
            Self::FloatOverlay => "float-overlay",
            Self::PageForeground => "page-foreground",
        }
    }

    /// Map from legacy v1 `ReplayPlane` into canonical v2 `PaintPlane`.
    pub(crate) const fn from_replay_plane(plane: ReplayPlane) -> Self {
        match plane {
            ReplayPlane::Background | ReplayPlane::BehindText => Self::MasterBackground,
            ReplayPlane::Body => Self::FlowContent,
            ReplayPlane::InFrontOfText => Self::FloatOverlay,
        }
    }

    /// Map back to legacy v1 `ReplayPlane`.
    pub(crate) const fn to_replay_plane(self) -> ReplayPlane {
        match self {
            Self::MasterBackground => ReplayPlane::Background,
            Self::FlowContent => ReplayPlane::Body,
            Self::FloatOverlay | Self::PageForeground => ReplayPlane::InFrontOfText,
        }
    }
}

/// 2D affine transformation matrix `[a, b, c, d, e, f]` matching SVG / PDF / Canvas2D conventions:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transform2D {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::identity()
    }
}

impl Transform2D {
    pub const fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    pub const fn from_array(m: [f64; 6]) -> Self {
        Self {
            a: m[0],
            b: m[1],
            c: m[2],
            d: m[3],
            e: m[4],
            f: m[5],
        }
    }

    pub const fn as_array(&self) -> [f64; 6] {
        [self.a, self.b, self.c, self.d, self.e, self.f]
    }

    pub const fn translate(tx: f64, ty: f64) -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: tx,
            f: ty,
        }
    }

    pub const fn scale(sx: f64, sy: f64) -> Self {
        Self {
            a: sx,
            b: 0.0,
            c: 0.0,
            d: sy,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn rotate(angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        Self {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn rotate_deg(angle_deg: f64) -> Self {
        Self::rotate(angle_deg * (PI / 180.0))
    }

    pub fn rotate_around(angle_rad: f64, cx: f64, cy: f64) -> Self {
        Self::translate(cx, cy)
            .compose(&Self::rotate(angle_rad))
            .compose(&Self::translate(-cx, -cy))
    }

    pub fn skew(ax_rad: f64, ay_rad: f64) -> Self {
        Self {
            a: 1.0,
            b: ay_rad.tan(),
            c: ax_rad.tan(),
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    pub fn is_finite(&self) -> bool {
        self.a.is_finite()
            && self.b.is_finite()
            && self.c.is_finite()
            && self.d.is_finite()
            && self.e.is_finite()
            && self.f.is_finite()
    }

    pub fn is_identity(&self) -> bool {
        const EPS: f64 = 1e-12;
        (self.a - 1.0).abs() <= EPS
            && self.b.abs() <= EPS
            && self.c.abs() <= EPS
            && (self.d - 1.0).abs() <= EPS
            && self.e.abs() <= EPS
            && self.f.abs() <= EPS
    }

    pub fn determinant(&self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    /// Matrix composition `self * other`: applies `other` first, then `self`.
    pub fn compose(&self, other: &Self) -> Self {
        Self {
            a: self.a * other.a + self.c * other.b,
            b: self.b * other.a + self.d * other.b,
            c: self.a * other.c + self.c * other.d,
            d: self.b * other.c + self.d * other.d,
            e: self.a * other.e + self.c * other.f + self.e,
            f: self.b * other.e + self.d * other.f + self.f,
        }
    }

    /// Analytical inverse of the 2x3 affine matrix, or `None` if singular or non-finite.
    pub fn invert(&self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-12 {
            return None;
        }
        let inv_det = 1.0 / det;
        let a = self.d * inv_det;
        let b = -self.b * inv_det;
        let c = -self.c * inv_det;
        let d = self.a * inv_det;
        let e = -(a * self.e + c * self.f);
        let f = -(b * self.e + d * self.f);
        let res = Self { a, b, c, d, e, f };
        res.is_finite().then_some(res)
    }

    pub fn transform_point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// Transform all four corners of `rect` and return the tight axis-aligned bounding box.
    pub fn transform_rect(&self, rect: RectPx) -> RectPx {
        let corners = [
            self.transform_point(rect.x, rect.y),
            self.transform_point(rect.x + rect.width, rect.y),
            self.transform_point(rect.x + rect.width, rect.y + rect.height),
            self.transform_point(rect.x, rect.y + rect.height),
        ];
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (px, py) in corners {
            min_x = min_x.min(px);
            min_y = min_y.min(py);
            max_x = max_x.max(px);
            max_y = max_y.max(py);
        }
        crate::paint::rect_px(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        )
    }

    /// Serialize as deterministic SVG `matrix(a b c d e f)`.
    pub fn to_svg_matrix(&self) -> String {
        format!(
            "matrix({} {} {} {} {} {})",
            fmt_svg_num(self.a),
            fmt_svg_num(self.b),
            fmt_svg_num(self.c),
            fmt_svg_num(self.d),
            fmt_svg_num(self.e),
            fmt_svg_num(self.f)
        )
    }
}

/// Clipping region shape supported on `LayerNode` and `PushClip`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "camelCase")]
pub enum ClipShape {
    Rect(RectPx),
    RoundedRect {
        rect: RectPx,
        rx: f64,
        ry: f64,
    },
    VectorPath {
        path: VectorPath,
        #[serde(default)]
        fill_rule: FillRule,
    },
}

impl ClipShape {
    pub fn is_finite(&self) -> bool {
        match self {
            Self::Rect(r) => {
                r.x.is_finite()
                    && r.y.is_finite()
                    && r.width.is_finite()
                    && r.height.is_finite()
                    && r.width >= 0.0
                    && r.height >= 0.0
            }
            Self::RoundedRect { rect, rx, ry } => {
                rect.x.is_finite()
                    && rect.y.is_finite()
                    && rect.width.is_finite()
                    && rect.height.is_finite()
                    && rect.width >= 0.0
                    && rect.height >= 0.0
                    && rx.is_finite()
                    && *rx >= 0.0
                    && ry.is_finite()
                    && *ry >= 0.0
            }
            Self::VectorPath { path, .. } => path.is_finite(),
        }
    }

    pub fn bounding_box(&self) -> Option<RectPx> {
        match self {
            Self::Rect(r) | Self::RoundedRect { rect: r, .. } => Some(*r),
            Self::VectorPath { path, .. } => path.bounding_box(),
        }
    }

    pub fn to_vector_path(&self) -> VectorPath {
        match self {
            Self::Rect(r) => VectorPath::from_rect(r.x, r.y, r.width, r.height),
            Self::RoundedRect { rect, rx, ry } => {
                VectorPath::from_rounded_rect(rect.x, rect.y, rect.width, rect.height, *rx, *ry)
            }
            Self::VectorPath { path, .. } => path.clone(),
        }
    }
}

/// Porter-Duff / PDF / CSS separable blend modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlendMode {
    #[default]
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
}

impl BlendMode {
    pub const ALL: [Self; 12] = [
        Self::Normal,
        Self::Multiply,
        Self::Screen,
        Self::Overlay,
        Self::Darken,
        Self::Lighten,
        Self::ColorDodge,
        Self::ColorBurn,
        Self::HardLight,
        Self::SoftLight,
        Self::Difference,
        Self::Exclusion,
    ];

    pub const fn css_name(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Multiply => "multiply",
            Self::Screen => "screen",
            Self::Overlay => "overlay",
            Self::Darken => "darken",
            Self::Lighten => "lighten",
            Self::ColorDodge => "color-dodge",
            Self::ColorBurn => "color-burn",
            Self::HardLight => "hard-light",
            Self::SoftLight => "soft-light",
            Self::Difference => "difference",
            Self::Exclusion => "exclusion",
        }
    }

    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Multiply => "Multiply",
            Self::Screen => "Screen",
            Self::Overlay => "Overlay",
            Self::Darken => "Darken",
            Self::Lighten => "Lighten",
            Self::ColorDodge => "ColorDodge",
            Self::ColorBurn => "ColorBurn",
            Self::HardLight => "HardLight",
            Self::SoftLight => "SoftLight",
            Self::Difference => "Difference",
            Self::Exclusion => "Exclusion",
        }
    }
}

/// Semantic document structure role attached to a layer group for accessibility,
/// PDF/UA tagging, SVG `data-role`, and HTML5 export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SemanticRole {
    Table,
    Cell,
    Paragraph,
    Shape,
    Equation,
    Chart,
    Header,
    Footer,
    Footnote,
    Watermark,
    TrackChange,
    FormControl,
}

/// Optional semantic metadata and ordering attributes attached to a group node.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<SemanticRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub z_order: i32,
    #[serde(default)]
    pub editor_only: bool,
}

impl GroupMetadata {
    pub fn with_role(role: SemanticRole) -> Self {
        Self {
            role: Some(role),
            ..Self::default()
        }
    }

    pub fn with_z_order(mut self, z_order: i32) -> Self {
        self.z_order = z_order;
        self
    }

    pub fn editor_only(mut self) -> Self {
        self.editor_only = true;
        self
    }
}

/// Hierarchical scene-graph node supporting affine transforms, clips, opacity/blend isolation,
/// semantic grouping, and leaf paint commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "node", rename_all = "camelCase")]
pub enum LayerNode {
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transform: Option<Transform2D>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clip: Option<ClipShape>,
        #[serde(default = "default_opacity")]
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
        #[serde(default)]
        isolation: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<GroupMetadata>,
        #[serde(default)]
        children: Vec<LayerNode>,
    },
    /// Isolated compositing backdrop (`isolation: isolate` / PDF transparency group `/I true`).
    IsolationGroup {
        #[serde(default = "default_opacity")]
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<GroupMetadata>,
        #[serde(default)]
        children: Vec<LayerNode>,
    },
    Transform {
        matrix: Transform2D,
        child: Box<LayerNode>,
    },
    Clip {
        shape: ClipShape,
        child: Box<LayerNode>,
    },
    Opacity {
        opacity: f32,
        #[serde(default)]
        blend_mode: BlendMode,
        child: Box<LayerNode>,
    },
    Leaf {
        commands: Vec<PaintCommand>,
    },
}

fn default_opacity() -> f32 {
    1.0
}

impl LayerNode {
    pub fn leaf(commands: Vec<PaintCommand>) -> Self {
        Self::Leaf { commands }
    }

    pub fn group(children: Vec<LayerNode>) -> Self {
        Self::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: None,
            children,
        }
    }

    pub fn semantic_group(role: SemanticRole, children: Vec<LayerNode>) -> Self {
        Self::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata::with_role(role)),
            children,
        }
    }

    pub fn isolation_group(opacity: f32, blend_mode: BlendMode, children: Vec<LayerNode>) -> Self {
        Self::IsolationGroup {
            opacity,
            blend_mode,
            metadata: None,
            children,
        }
    }

    pub fn z_order(&self) -> i32 {
        match self {
            Self::Group { metadata, .. } | Self::IsolationGroup { metadata, .. } => {
                metadata.as_ref().map_or(0, |m| m.z_order)
            }
            Self::Transform { .. }
            | Self::Clip { .. }
            | Self::Opacity { .. }
            | Self::Leaf { .. } => 0,
        }
    }

    pub fn is_editor_only(&self) -> bool {
        match self {
            Self::Group { metadata, .. } | Self::IsolationGroup { metadata, .. } => {
                metadata.as_ref().is_some_and(|m| m.editor_only)
            }
            Self::Transform { child, .. }
            | Self::Clip { child, .. }
            | Self::Opacity { child, .. } => child.is_editor_only(),
            Self::Leaf { .. } => false,
        }
    }

    /// Recursively emit deterministic flat `PaintCommand`s honoring `profile` and stable `z_order`.
    pub fn flatten_into(&self, profile: RenderProfile, out: &mut Vec<PaintCommand>) {
        if profile == RenderProfile::Print && self.is_editor_only() {
            return;
        }
        match self {
            Self::Group {
                transform,
                clip,
                opacity,
                blend_mode,
                isolation,
                children,
                ..
            } => {
                let has_transform = transform.is_some_and(|m| !m.is_identity());
                let has_opacity =
                    (*opacity - 1.0).abs() > 1e-6 || *blend_mode != BlendMode::Normal || *isolation;
                let has_clip = clip.is_some();

                if has_transform {
                    out.push(PaintCommand::Save);
                    if let Some(m) = transform {
                        out.push(PaintCommand::ConcatTransform(*m));
                    }
                }
                if let Some(shape) = clip {
                    out.push(PaintCommand::PushClip {
                        shape: shape.clone(),
                    });
                }
                if has_opacity {
                    out.push(PaintCommand::PushOpacity {
                        opacity: *opacity,
                        blend_mode: *blend_mode,
                        isolated: *isolation,
                    });
                }

                flatten_children_sorted(children, profile, out);

                if has_opacity {
                    out.push(PaintCommand::PopOpacity);
                }
                if has_clip {
                    out.push(PaintCommand::PopClip);
                }
                if has_transform {
                    out.push(PaintCommand::Restore);
                }
            }
            Self::IsolationGroup {
                opacity,
                blend_mode,
                children,
                ..
            } => {
                out.push(PaintCommand::PushOpacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    isolated: true,
                });
                flatten_children_sorted(children, profile, out);
                out.push(PaintCommand::PopOpacity);
            }
            Self::Transform { matrix, child } => {
                if matrix.is_identity() {
                    child.flatten_into(profile, out);
                } else {
                    out.push(PaintCommand::Save);
                    out.push(PaintCommand::ConcatTransform(*matrix));
                    child.flatten_into(profile, out);
                    out.push(PaintCommand::Restore);
                }
            }
            Self::Clip { shape, child } => {
                out.push(PaintCommand::PushClip {
                    shape: shape.clone(),
                });
                child.flatten_into(profile, out);
                out.push(PaintCommand::PopClip);
            }
            Self::Opacity {
                opacity,
                blend_mode,
                child,
            } => {
                out.push(PaintCommand::PushOpacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    isolated: false,
                });
                child.flatten_into(profile, out);
                out.push(PaintCommand::PopOpacity);
            }
            Self::Leaf { commands } => {
                for cmd in commands {
                    if profile == RenderProfile::Print && is_command_editor_only(cmd) {
                        continue;
                    }
                    out.push(cmd.clone());
                }
            }
        }
    }
}

fn flatten_children_sorted(
    children: &[LayerNode],
    profile: RenderProfile,
    out: &mut Vec<PaintCommand>,
) {
    // Stable sort by z_order while preserving insertion order for ties.
    let needs_sort = children.windows(2).any(|w| w[0].z_order() > w[1].z_order());
    if !needs_sort {
        for child in children {
            child.flatten_into(profile, out);
        }
    } else {
        let mut indexed: Vec<(usize, &LayerNode)> = children.iter().enumerate().collect();
        indexed.sort_by_key(|(idx, node)| (node.z_order(), *idx));
        for (_, child) in indexed {
            child.flatten_into(profile, out);
        }
    }
}

pub(crate) fn is_command_editor_only(cmd: &PaintCommand) -> bool {
    match cmd {
        PaintCommand::TextControlMark { .. } | PaintCommand::DebugBox { .. } => true,
        PaintCommand::DrawText { editor_only, .. } => *editor_only,
        _ => false,
    }
}

/// Ordered list of scene nodes belonging to one canonical [`PaintPlane`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaneLayer {
    pub plane: PaintPlane,
    pub nodes: Vec<LayerNode>,
}

impl PlaneLayer {
    pub fn new(plane: PaintPlane) -> Self {
        Self {
            plane,
            nodes: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// Hierarchical Paint IR v2 page scene graph organized into the four canonical z-ordered planes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SceneLayerTree {
    pub schema_version: u32,
    pub revision: u64,
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    #[serde(default)]
    pub profile: RenderProfile,
    pub planes: Vec<PlaneLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<LinkAnnotation>,
}

impl SceneLayerTree {
    pub fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            schema_version: PAINT_IR_V2_SCHEMA_VERSION,
            revision: 0,
            page_index,
            width_px,
            height_px,
            profile: RenderProfile::Screen,
            planes: PaintPlane::ALL.into_iter().map(PlaneLayer::new).collect(),
            links: Vec::new(),
        }
    }

    pub fn plane(&self, plane: PaintPlane) -> Option<&PlaneLayer> {
        self.planes.iter().find(|p| p.plane == plane)
    }

    pub fn plane_mut(&mut self, plane: PaintPlane) -> &mut PlaneLayer {
        if let Some(pos) = self.planes.iter().position(|p| p.plane == plane) {
            return &mut self.planes[pos];
        }
        let insert_pos = self
            .planes
            .iter()
            .position(|p| p.plane > plane)
            .unwrap_or(self.planes.len());
        self.planes.insert(insert_pos, PlaneLayer::new(plane));
        &mut self.planes[insert_pos]
    }

    pub fn push_node(&mut self, plane: PaintPlane, node: LayerNode) {
        self.plane_mut(plane).nodes.push(node);
    }

    pub fn push_command(&mut self, plane: PaintPlane, cmd: PaintCommand) {
        self.push_node(plane, LayerNode::leaf(vec![cmd]));
    }

    /// Deterministically compile the entire hierarchical plane tree into a flat command stream
    /// ordered strictly from `MasterBackground` -> `FlowContent` -> `FloatOverlay` -> `PageForeground`.
    pub fn flatten_to_commands(&self) -> Vec<PaintCommand> {
        let mut out = Vec::new();
        for plane in PaintPlane::ALL {
            if let Some(layer) = self.plane(plane) {
                flatten_children_sorted(&layer.nodes, self.profile, &mut out);
            }
        }
        out
    }

    /// Lift a flat `PaintCommand` stream into a structured hierarchical `SceneLayerTree`,
    /// reconstructing nested `Transform`, `Clip`, `Opacity`, and `IsolationGroup` nodes
    /// from balanced `Save`/`Restore`, `ConcatTransform`, `PushClip`/`PopClip`, and
    /// `PushOpacity`/`PopOpacity` brackets.
    pub fn from_flat_commands(width_px: f64, height_px: f64, cmds: &[PaintCommand]) -> Self {
        let mut tree = Self::new(0, width_px, height_px);
        let nodes = lift_commands_to_nodes(cmds);
        let mut body_nodes = Vec::new();
        let mut fg_nodes = Vec::new();
        for node in nodes {
            if node.is_editor_only() {
                fg_nodes.push(node);
            } else {
                body_nodes.push(node);
            }
        }
        if !body_nodes.is_empty() {
            tree.plane_mut(PaintPlane::FlowContent).nodes = body_nodes;
        }
        if !fg_nodes.is_empty() {
            tree.plane_mut(PaintPlane::PageForeground).nodes = fg_nodes;
        }
        tree
    }

    /// Lift a legacy v1 [`PageLayerTree`] into a hierarchical [`SceneLayerTree`].
    #[allow(dead_code)]
    pub(crate) fn from_v1(v1: &PageLayerTree) -> Self {
        let mut scene = Self::new(v1.page_index, v1.width_px, v1.height_px);
        scene.revision = v1.revision;

        for layer in &v1.layers {
            let flat_cmds = paint_ops_to_commands(&layer.ops);
            let lifted = lift_commands_to_nodes(&flat_cmds);
            if lifted.is_empty() {
                continue;
            }
            match layer.plane {
                ReplayPlane::Background => {
                    scene.push_node(
                        PaintPlane::MasterBackground,
                        LayerNode::Group {
                            transform: None,
                            clip: None,
                            opacity: 1.0,
                            blend_mode: BlendMode::Normal,
                            isolation: false,
                            metadata: Some(GroupMetadata {
                                label: Some("background".to_string()),
                                z_order: 0,
                                ..GroupMetadata::default()
                            }),
                            children: lifted,
                        },
                    );
                }
                ReplayPlane::BehindText => {
                    scene.push_node(
                        PaintPlane::MasterBackground,
                        LayerNode::Group {
                            transform: None,
                            clip: None,
                            opacity: 1.0,
                            blend_mode: BlendMode::Normal,
                            isolation: false,
                            metadata: Some(GroupMetadata {
                                label: Some("behind-text".to_string()),
                                z_order: 1,
                                ..GroupMetadata::default()
                            }),
                            children: lifted,
                        },
                    );
                }
                ReplayPlane::Body => {
                    scene
                        .plane_mut(PaintPlane::FlowContent)
                        .nodes
                        .extend(lifted);
                }
                ReplayPlane::InFrontOfText => {
                    scene
                        .plane_mut(PaintPlane::FloatOverlay)
                        .nodes
                        .extend(lifted);
                }
            }
        }

        if !v1.debug_ops.is_empty() {
            let debug_cmds = paint_ops_to_commands(&v1.debug_ops);
            scene.push_node(
                PaintPlane::PageForeground,
                LayerNode::Group {
                    transform: None,
                    clip: None,
                    opacity: 1.0,
                    blend_mode: BlendMode::Normal,
                    isolation: false,
                    metadata: Some(GroupMetadata {
                        label: Some("debug".to_string()),
                        editor_only: true,
                        ..GroupMetadata::default()
                    }),
                    children: vec![LayerNode::leaf(debug_cmds)],
                },
            );
        }

        scene
    }

    /// Compile this hierarchical v2 tree back down into a legacy v1 [`PageLayerTree`] so
    /// existing flat backends (`svg`, `png`, `pdf`) can replay it directly.
    #[allow(dead_code)]
    pub(crate) fn to_v1(&self) -> PageLayerTree {
        let mut bg = Vec::new();
        let mut behind = Vec::new();
        let mut body = Vec::new();
        let mut front = Vec::new();
        let mut debug_ops = Vec::new();

        for plane in PaintPlane::ALL {
            let Some(layer) = self.plane(plane) else {
                continue;
            };
            let mut cmds = Vec::new();
            flatten_children_sorted(&layer.nodes, self.profile, &mut cmds);
            let target = match plane {
                PaintPlane::MasterBackground => &mut bg,
                PaintPlane::FlowContent => &mut body,
                PaintPlane::FloatOverlay | PaintPlane::PageForeground => &mut front,
            };
            for cmd in cmds {
                if let PaintCommand::DebugBox {
                    rect,
                    label,
                    is_table,
                } = cmd
                {
                    debug_ops.push(PaintOp::DebugBox {
                        x: rect.x,
                        y: rect.y,
                        width: rect.width,
                        height: rect.height,
                        label,
                        is_table,
                    });
                } else {
                    append_command_as_v1_ops(&cmd, target);
                }
            }
        }

        // Preserve canonical 4-layer order expected by v1 consumers.
        let _ = &mut behind;
        PageLayerTree {
            schema_version: PAINT_IR_SCHEMA_VERSION,
            revision: self.revision,
            page_index: self.page_index,
            width_px: self.width_px,
            height_px: self.height_px,
            layers: vec![
                PaintLayer {
                    plane: ReplayPlane::Background,
                    ops: bg,
                },
                PaintLayer {
                    plane: ReplayPlane::BehindText,
                    ops: behind,
                },
                PaintLayer {
                    plane: ReplayPlane::Body,
                    ops: body,
                },
                PaintLayer {
                    plane: ReplayPlane::InFrontOfText,
                    ops: front,
                },
            ],
            debug_ops,
            text_ir_v2: Vec::new(),
        }
    }
}

/// Seamless interoperability helpers directly on legacy v1 [`PageLayerTree`].
impl PageLayerTree {
    /// Convert this v1 `PageLayerTree` into the hierarchical v2 [`SceneLayerTree`].
    pub fn to_scene_tree(&self) -> SceneLayerTree {
        SceneLayerTree::from_v1(self)
    }

    /// Compile a hierarchical v2 [`SceneLayerTree`] down into a v1 `PageLayerTree`.
    pub fn from_scene_tree(scene: &SceneLayerTree) -> Self {
        scene.to_v1()
    }

    /// Flatten all planes of this `PageLayerTree` into a deterministic v2 `PaintCommand` stream.
    pub fn flatten_to_commands(&self) -> Vec<PaintCommand> {
        self.to_scene_tree().flatten_to_commands()
    }

    /// Lift a flat `PaintCommand` stream into a v1 `PageLayerTree`.
    pub fn from_flat_commands(width_px: f64, height_px: f64, cmds: &[PaintCommand]) -> Self {
        SceneLayerTree::from_flat_commands(width_px, height_px, cmds).to_v1()
    }
}

#[derive(Debug)]
enum LiftFrame {
    Root(Vec<LayerNode>),
    Save {
        transform: Option<Transform2D>,
        children: Vec<LayerNode>,
    },
    Clip {
        shape: ClipShape,
        children: Vec<LayerNode>,
    },
    Opacity {
        opacity: f32,
        blend_mode: BlendMode,
        isolated: bool,
        children: Vec<LayerNode>,
    },
}

impl LiftFrame {
    fn children_mut(&mut self) -> &mut Vec<LayerNode> {
        match self {
            Self::Root(c)
            | Self::Save { children: c, .. }
            | Self::Clip { children: c, .. }
            | Self::Opacity { children: c, .. } => c,
        }
    }

    fn flush_leaf(&mut self, leaf_buf: &mut Vec<PaintCommand>) {
        if !leaf_buf.is_empty() {
            self.children_mut()
                .push(LayerNode::leaf(std::mem::take(leaf_buf)));
        }
    }
}

fn wrap_children(mut children: Vec<LayerNode>) -> LayerNode {
    if children.len() == 1
        && let Some(only) = children.pop()
    {
        only
    } else {
        LayerNode::group(children)
    }
}

fn close_frame(frame: LiftFrame) -> Option<LayerNode> {
    match frame {
        LiftFrame::Root(_) => None,
        LiftFrame::Save {
            transform,
            children,
        } => {
            if let Some(matrix) = transform {
                Some(LayerNode::Transform {
                    matrix,
                    child: Box::new(wrap_children(children)),
                })
            } else if children.is_empty() {
                None
            } else {
                Some(wrap_children(children))
            }
        }
        LiftFrame::Clip { shape, children } => Some(LayerNode::Clip {
            shape,
            child: Box::new(wrap_children(children)),
        }),
        LiftFrame::Opacity {
            opacity,
            blend_mode,
            isolated,
            children,
        } => {
            if isolated {
                Some(LayerNode::IsolationGroup {
                    opacity,
                    blend_mode,
                    metadata: None,
                    children,
                })
            } else {
                Some(LayerNode::Opacity {
                    opacity,
                    blend_mode,
                    child: Box::new(wrap_children(children)),
                })
            }
        }
    }
}

fn lift_commands_to_nodes(cmds: &[PaintCommand]) -> Vec<LayerNode> {
    let mut root = LiftFrame::Root(Vec::new());
    let mut stack: Vec<LiftFrame> = Vec::new();
    let mut leaf_buf: Vec<PaintCommand> = Vec::new();

    for cmd in cmds {
        match cmd {
            PaintCommand::Save => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                stack.push(LiftFrame::Save {
                    transform: None,
                    children: Vec::new(),
                });
            }
            PaintCommand::ConcatTransform(m) => {
                if let Some(LiftFrame::Save {
                    transform,
                    children,
                }) = stack.last_mut()
                    && children.is_empty()
                    && leaf_buf.is_empty()
                {
                    *transform = Some(match transform {
                        Some(existing) => existing.compose(m),
                        None => *m,
                    });
                    continue;
                }
                // Standalone transform without enclosing Save: preserve inside leaf buffer.
                leaf_buf.push(cmd.clone());
            }
            PaintCommand::Restore => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                if matches!(stack.last(), Some(LiftFrame::Save { .. }))
                    && let Some(frame) = stack.pop()
                    && let Some(node) = close_frame(frame)
                {
                    stack
                        .last_mut()
                        .unwrap_or(&mut root)
                        .children_mut()
                        .push(node);
                }
            }
            PaintCommand::PushClip { shape } => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                stack.push(LiftFrame::Clip {
                    shape: shape.clone(),
                    children: Vec::new(),
                });
            }
            PaintCommand::PopClip => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                if matches!(stack.last(), Some(LiftFrame::Clip { .. }))
                    && let Some(frame) = stack.pop()
                    && let Some(node) = close_frame(frame)
                {
                    stack
                        .last_mut()
                        .unwrap_or(&mut root)
                        .children_mut()
                        .push(node);
                }
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                isolated,
            } => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                stack.push(LiftFrame::Opacity {
                    opacity: *opacity,
                    blend_mode: *blend_mode,
                    isolated: *isolated,
                    children: Vec::new(),
                });
            }
            PaintCommand::PopOpacity => {
                stack
                    .last_mut()
                    .unwrap_or(&mut root)
                    .flush_leaf(&mut leaf_buf);
                if matches!(stack.last(), Some(LiftFrame::Opacity { .. }))
                    && let Some(frame) = stack.pop()
                    && let Some(node) = close_frame(frame)
                {
                    stack
                        .last_mut()
                        .unwrap_or(&mut root)
                        .children_mut()
                        .push(node);
                }
            }
            other => {
                leaf_buf.push(other.clone());
            }
        }
    }

    stack
        .last_mut()
        .unwrap_or(&mut root)
        .flush_leaf(&mut leaf_buf);
    // Gracefully close any unclosed frames without panicking.
    while let Some(frame) = stack.pop() {
        if let Some(node) = close_frame(frame) {
            stack
                .last_mut()
                .unwrap_or(&mut root)
                .children_mut()
                .push(node);
        }
    }

    match root {
        LiftFrame::Root(nodes) => nodes,
        _ => Vec::new(),
    }
}

/// Convert a slice of legacy v1 `PaintOp`s into v2 `PaintCommand`s.
pub(crate) fn paint_ops_to_commands(ops: &[PaintOp]) -> Vec<PaintCommand> {
    let mut out = Vec::with_capacity(ops.len());
    let mut pending_hint: Option<(u16, i16, bool)> = None;

    for op in ops {
        match op {
            PaintOp::TextStyleHint {
                ratio_percent,
                spacing_percent,
                screen_only,
            } => {
                pending_hint = Some((*ratio_percent, *spacing_percent, *screen_only));
            }
            PaintOp::FillRect {
                x,
                y,
                width,
                height,
                color,
            } => {
                pending_hint = None;
                out.push(PaintCommand::FillRect {
                    rect: crate::paint::rect_px(*x, *y, *width, *height),
                    brush: PaintBrush::Solid(PaintColor::from(*color)),
                });
            }
            PaintOp::FillGradient {
                x,
                y,
                width,
                height,
                angle_deg,
                stops,
            } => {
                pending_hint = None;
                let rect = crate::paint::rect_px(*x, *y, *width, *height);
                let gstops: Vec<GradientStop> = stops
                    .iter()
                    .map(|(off, c)| GradientStop::new(*off, PaintColor::from(*c)))
                    .collect();
                out.push(PaintCommand::FillRect {
                    rect,
                    brush: PaintBrush::linear_from_angle(rect, *angle_deg, gstops),
                });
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
                pending_hint = None;
                out.push(PaintCommand::FillRect {
                    rect: crate::paint::rect_px(*x, *y, *width, *height),
                    brush: PaintBrush::HatchPattern {
                        kind: *style,
                        fg: PaintColor::from(*fg),
                        bg: bg.map(PaintColor::from),
                        spacing_pt: 6.0,
                        line_width_pt: 0.75,
                    },
                });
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
                pending_hint = None;
                out.push(PaintCommand::StrokeLine {
                    x1: *x1,
                    y1: *y1,
                    x2: *x2,
                    y2: *y2,
                    stroke: StrokeStyle::solid(*width),
                    color: PaintColor::from(*color),
                    border_style: BorderLineStyle::from(*style),
                });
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
                pending_hint = None;
                out.push(PaintCommand::DrawEllipse {
                    cx: *cx,
                    cy: *cy,
                    rx: *rx,
                    ry: *ry,
                    fill: fill.map(|c| PaintBrush::Solid(PaintColor::from(c))),
                    stroke: stroke
                        .map(|c| (StrokeStyle::solid(*stroke_width), PaintColor::from(c))),
                });
            }
            PaintOp::FillPath { cmds, color } => {
                pending_hint = None;
                out.push(PaintCommand::FillPath {
                    path: VectorPath::from_path_cmds(cmds),
                    fill_rule: FillRule::NonZero,
                    brush: PaintBrush::Solid(PaintColor::from(*color)),
                });
            }
            PaintOp::StrokePath { cmds, width, color } => {
                pending_hint = None;
                out.push(PaintCommand::StrokePath {
                    path: VectorPath::from_path_cmds(cmds),
                    stroke: StrokeStyle::solid(*width),
                    color: PaintColor::from(*color),
                });
            }
            PaintOp::DrawImage {
                x,
                y,
                width,
                height,
                mime,
                data_base64,
            } => {
                pending_hint = None;
                out.push(PaintCommand::DrawInlineImage {
                    rect: crate::paint::rect_px(*x, *y, *width, *height),
                    mime: mime.clone(),
                    data_base64: data_base64.clone(),
                    opacity: 1.0,
                });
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
                let (ratio_percent, spacing_percent, editor_only) =
                    pending_hint.take().unwrap_or((100, 0, false));
                let mut dec = TextDecorations::default();
                if *underline {
                    dec.underline = Some(UnderlineSpec {
                        style: UnderlineStyle::Single,
                        color: None,
                        position: UnderlinePosition::Bottom,
                    });
                }
                if *strikeout {
                    dec.strikeout = Some(StrikeoutSpec {
                        style: StrikeoutStyle::Single,
                        color: None,
                    });
                }
                out.push(PaintCommand::DrawText {
                    x: *x,
                    y: *y,
                    text: text.clone(),
                    font_family: font_family.clone(),
                    font_resource_id: None,
                    font_size_px: *font_size_px,
                    bold: *bold,
                    italic: *italic,
                    color: PaintColor::from(*color),
                    width_px: *width_px,
                    ratio_percent,
                    spacing_percent,
                    decorations: Box::new(dec),
                    source_id: None,
                    editor_only,
                });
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
                let (ratio_percent, spacing_percent, editor_only) =
                    pending_hint.take().unwrap_or((100, 0, false));
                let mut dec = TextDecorations {
                    rotated: Some(RotatedText {
                        angle_deg: *angle_deg,
                        pivot_x: *x,
                        pivot_y: *y,
                    }),
                    ..TextDecorations::default()
                };
                if *underline {
                    dec.underline = Some(UnderlineSpec {
                        style: UnderlineStyle::Single,
                        color: None,
                        position: UnderlinePosition::Bottom,
                    });
                }
                if *strikeout {
                    dec.strikeout = Some(StrikeoutSpec {
                        style: StrikeoutStyle::Single,
                        color: None,
                    });
                }
                out.push(PaintCommand::DrawText {
                    x: *x,
                    y: *y,
                    text: text.clone(),
                    font_family: font_family.clone(),
                    font_resource_id: None,
                    font_size_px: *font_size_px,
                    bold: *bold,
                    italic: *italic,
                    color: PaintColor::from(*color),
                    width_px: *width_px,
                    ratio_percent,
                    spacing_percent,
                    decorations: Box::new(dec),
                    source_id: None,
                    editor_only,
                });
            }
            PaintOp::ClipRectPush {
                x,
                y,
                width,
                height,
            } => {
                pending_hint = None;
                out.push(PaintCommand::PushClip {
                    shape: ClipShape::Rect(crate::paint::rect_px(*x, *y, *width, *height)),
                });
            }
            PaintOp::ClipPop => {
                pending_hint = None;
                out.push(PaintCommand::PopClip);
            }
            PaintOp::DebugBox {
                x,
                y,
                width,
                height,
                label,
                is_table,
            } => {
                pending_hint = None;
                out.push(PaintCommand::DebugBox {
                    rect: crate::paint::rect_px(*x, *y, *width, *height),
                    label: label.clone(),
                    is_table: *is_table,
                });
            }
        }
    }

    out
}

fn append_command_as_v1_ops(cmd: &PaintCommand, out: &mut Vec<PaintOp>) {
    match cmd {
        PaintCommand::PushClip { shape } => {
            if let Some(r) = shape.bounding_box() {
                out.push(PaintOp::ClipRectPush {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                });
            }
        }
        PaintCommand::PopClip => {
            out.push(PaintOp::ClipPop);
        }
        PaintCommand::FillRect { rect, brush } => match brush {
            PaintBrush::Solid(c) => out.push(PaintOp::FillRect {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                color: c.to_color_ref(),
            }),
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                ..
            } => {
                let angle_deg = (y1 - y0).atan2(x1 - x0).to_degrees();
                out.push(PaintOp::FillGradient {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                    angle_deg,
                    stops: stops
                        .iter()
                        .map(|s| (s.offset, s.color.to_color_ref()))
                        .collect(),
                });
            }
            PaintBrush::RadialGradient { stops, .. }
            | PaintBrush::ConicalGradient { stops, .. }
            | PaintBrush::SquareGradient { stops, .. } => {
                let fallback = stops
                    .first()
                    .map_or(ColorRef::WHITE, |s| s.color.to_color_ref());
                out.push(PaintOp::FillRect {
                    x: rect.x,
                    y: rect.y,
                    width: rect.width,
                    height: rect.height,
                    color: fallback,
                });
            }
            PaintBrush::HatchPattern { kind, fg, bg, .. } => out.push(PaintOp::FillHatch {
                x: rect.x,
                y: rect.y,
                width: rect.width,
                height: rect.height,
                style: *kind,
                fg: fg.to_color_ref(),
                bg: bg.map(PaintColor::to_color_ref),
            }),
            PaintBrush::ImagePattern { .. } => {}
        },
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            let path = VectorPath::from_rect(rect.x, rect.y, rect.width, rect.height);
            out.push(PaintOp::StrokePath {
                cmds: path.to_path_cmds(),
                width: stroke.width,
                color: color.to_color_ref(),
            });
        }
        PaintCommand::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
            color,
            border_style,
        } => out.push(PaintOp::StrokeLine {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
            width: stroke.width,
            color: color.to_color_ref(),
            style: border_style.to_border_line_kind(),
        }),
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            let fill_color = fill.as_ref().and_then(|b| match b {
                PaintBrush::Solid(c) => Some(c.to_color_ref()),
                _ => None,
            });
            let (stroke_color, stroke_width) = match stroke {
                Some((st, c)) => (Some(c.to_color_ref()), st.width),
                None => (None, 0.0),
            };
            out.push(PaintOp::DrawEllipse {
                cx: *cx,
                cy: *cy,
                rx: *rx,
                ry: *ry,
                fill: fill_color,
                stroke: stroke_color,
                stroke_width,
            });
        }
        PaintCommand::FillPath { path, brush, .. } => {
            let color = match brush {
                PaintBrush::Solid(c) => c.to_color_ref(),
                PaintBrush::LinearGradient { stops, .. }
                | PaintBrush::RadialGradient { stops, .. }
                | PaintBrush::ConicalGradient { stops, .. }
                | PaintBrush::SquareGradient { stops, .. } => stops
                    .first()
                    .map_or(ColorRef::BLACK, |s| s.color.to_color_ref()),
                PaintBrush::HatchPattern { fg, .. } => fg.to_color_ref(),
                PaintBrush::ImagePattern { .. } => ColorRef::BLACK,
            };
            out.push(PaintOp::FillPath {
                cmds: path.to_path_cmds(),
                color,
            });
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => out.push(PaintOp::StrokePath {
            cmds: path.to_path_cmds(),
            width: stroke.width,
            color: color.to_color_ref(),
        }),
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            ..
        } => out.push(PaintOp::DrawImage {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            mime: mime.clone(),
            data_base64: data_base64.clone(),
        }),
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
            if *ratio_percent != 100 || *spacing_percent != 0 || *editor_only {
                out.push(PaintOp::TextStyleHint {
                    ratio_percent: *ratio_percent,
                    spacing_percent: *spacing_percent,
                    screen_only: *editor_only,
                });
            }
            let underline = decorations
                .underline
                .is_some_and(|u| u.style != UnderlineStyle::None);
            let strikeout = decorations
                .strikeout
                .is_some_and(|s| s.style != StrikeoutStyle::None);
            if let Some(rot) = decorations.rotated {
                out.push(PaintOp::RotatedTextRun {
                    x: *x,
                    y: *y,
                    text: text.clone(),
                    font_family: font_family.clone(),
                    font_size_px: *font_size_px,
                    bold: *bold,
                    italic: *italic,
                    underline,
                    strikeout,
                    color: color.to_color_ref(),
                    width_px: *width_px,
                    angle_deg: rot.angle_deg,
                });
            } else {
                out.push(PaintOp::TextRun {
                    x: *x,
                    y: *y,
                    text: text.clone(),
                    font_family: font_family.clone(),
                    font_size_px: *font_size_px,
                    bold: *bold,
                    italic: *italic,
                    underline,
                    strikeout,
                    color: color.to_color_ref(),
                    width_px: *width_px,
                });
            }
        }
        PaintCommand::DrawGlyphOutline {
            path, fill, stroke, ..
        } => {
            if let Some(c) = fill {
                out.push(PaintOp::FillPath {
                    cmds: path.to_path_cmds(),
                    color: c.to_color_ref(),
                });
            }
            if let Some((st, c)) = stroke {
                out.push(PaintOp::StrokePath {
                    cmds: path.to_path_cmds(),
                    width: st.width,
                    color: c.to_color_ref(),
                });
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            ..
        } => out.push(PaintOp::StrokeLine {
            x1: *x1,
            y1: *baseline_y,
            x2: *x2,
            y2: *baseline_y,
            width: 0.75,
            color: color.to_color_ref(),
            style: style.to_border_line_kind(),
        }),
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => out.push(PaintOp::DebugBox {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            label: label.clone(),
            is_table: *is_table,
        }),
        PaintCommand::Save
        | PaintCommand::Restore
        | PaintCommand::ConcatTransform(_)
        | PaintCommand::PushOpacity { .. }
        | PaintCommand::PopOpacity
        | PaintCommand::DrawImage { .. }
        | PaintCommand::TextControlMark { .. }
        | PaintCommand::Annotation(_) => {}
    }
}

/// Keep `SpreadMode` referenced if needed by callers importing from `tree`.
#[allow(dead_code)]
const _SPREAD_DEFAULT: SpreadMode = SpreadMode::Pad;

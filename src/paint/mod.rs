//! Backend-agnostic Paint IR v2 (`PaintDocument` / `PaintPage`).
//!
//! Exposes the multi-page [`PaintDocument`] scene container, [`BackendCapabilities`]
//! lowering, and structural [`validate_paint_document`] checks.

#[allow(dead_code, unused_imports)]
pub(crate) mod capabilities;
#[allow(dead_code, unused_imports, private_interfaces)]
pub(crate) mod commands;
#[allow(dead_code, unused_imports)]
pub(crate) mod engine;
#[allow(dead_code, unused_imports)]
pub(crate) mod glyph_atlas;
#[allow(dead_code, unused_imports)]
pub(crate) mod optimize;
#[allow(dead_code, unused_imports)]
pub(crate) mod raster_pro;
#[allow(dead_code, unused_imports)]
pub(crate) mod resources;
#[allow(dead_code, unused_imports)]
pub(crate) mod text_source;
#[allow(dead_code, unused_imports)]
pub(crate) mod tiles;
#[allow(dead_code, unused_imports)]
pub(crate) mod tree;
#[allow(dead_code, unused_imports)]
pub(crate) mod validate;
#[allow(dead_code, unused_imports)]
pub(crate) mod z_order;

#[cfg(test)]
mod tests;

use crate::model::BorderLineKind;
use crate::renderer::pagination::LayoutPage;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};

pub use capabilities::{
    BackendCapabilities, BackendKind, LoweringOptions, LoweringReport, RenderProfile,
};
#[allow(unused_imports)]
pub(crate) use capabilities::{lower_commands_for_backend, lower_scene_tree_for_backend};
#[allow(unused_imports)]
pub(crate) use commands::{
    ArcMode, BookmarkNode, BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop,
    ImageEffectKind, ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget,
    OverlineSpec, PaintBrush, PaintColor, PaintCommand, PathVerb, PlannedStroke, RotatedText,
    RubyAlign, RubyPosition, RubyRun, SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeGeometry,
    StrokePlan, StrokeStyle, SymMarkKind, SymMarkPosition, TextDecorations, TextOutlineStyle,
    TextShadow, TextShadowKind, UnderlinePosition, UnderlineSpec, UnderlineStyle, VectorPath,
    is_safe_uri_str, sample_gradient_stops,
};
#[allow(unused_imports)]
pub(crate) use glyph_atlas::{
    AtlasEntry, AtlasGlyphKey, GlyphAtlas, GlyphAtlasKey, GlyphAtlasStats, SkylineNode,
};
#[allow(unused_imports)]
pub(crate) use optimize::{
    OptimizeLevel, OptimizeOptions, OptimizeStats, optimize_scene_tree,
    optimize_scene_tree_with_level,
};
pub use resources::ResourceArena;
#[allow(unused_imports)]
pub(crate) use resources::{
    ClipResource, ClipResourceId, FontResource, FontResourceId, GradientResource,
    GradientResourceId, ImageResource, ImageResourceId, ResourceArenaStats, fnv1a_64, sha256,
    sha256_hex,
};
#[allow(unused_imports)]
pub(crate) use text_source::{
    HitTestResult, LogicalPos, SelectionRect, TextSourceId, TextSourceTable, VisualGlyphBox,
};
#[allow(unused_imports)]
pub(crate) use tiles::{
    DirtyTiles, TILE_SIZE_PX, TileDirtyMask, TileGrid, TileMask, TileMaskIter,
    ViewportTileSchedule, diff_grids, replay_dirty_tiles, replay_dirty_tiles_with_scale,
};
#[allow(unused_imports)]
pub(crate) use tree::{
    BlendMode, ClipShape, GroupMetadata, LayerNode, PaintPlane, PlaneLayer, SceneLayerTree,
    SemanticRole, Transform2D, paint_ops_to_commands,
};
#[allow(unused_imports)]
pub(crate) use validate::{
    MAX_LAYER_NESTING_DEPTH, PaintValidator, validate_capabilities, validate_page_tree,
    validate_scene_tree,
};
pub use validate::{
    PaintValidationIssue, PaintValidationReport, ValidationCode, ValidationSeverity,
    validate_paint_document,
};
#[allow(unused_imports)]
pub(crate) use z_order::{
    ZOrderCompileStats, ZOrderCompiler, ZOrderEntry, ZOrderNodeId, compile_scene_z_order,
    enforce_isolation_groups,
};

#[allow(dead_code)]
pub(crate) const PAINT_IR_SCHEMA_VERSION: u32 = 1;
pub const PAINT_IR_V2_SCHEMA_VERSION: u32 = 2;

pub(crate) const fn rect_px(x: f64, y: f64, width: f64, height: f64) -> crate::units::RectPx {
    crate::units::RectPx {
        x,
        y,
        width,
        height,
    }
}

/// Four canonical replay planes shared across SVG, PDF, PNG, Canvas2D, and CanvasKit backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ReplayPlane {
    Background,
    BehindText,
    Body,
    InFrontOfText,
}

/// Vector path command used by shapes, charts, EMF, and Text IR v2 glyph outlines.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "c", rename_all = "camelCase")]
pub(crate) enum PathCmd {
    MoveTo {
        x: f64,
        y: f64,
    },
    LineTo {
        x: f64,
        y: f64,
    },
    QuadTo {
        x1: f64,
        y1: f64,
        x: f64,
        y: f64,
    },
    CurveTo {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        x: f64,
        y: f64,
    },
    Close,
}

/// Hatch fill pattern styles matching HWP 5.0 / HWPX fill specifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HatchStyle {
    Horizontal,
    Vertical,
    BackSlash,
    Slash,
    Cross,
    CrossDiagonal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum PaintOp {
    FillRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        color: ColorRef,
    },
    FillGradient {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        angle_deg: f64,
        stops: Vec<(f64, ColorRef)>,
    },
    FillHatch {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        style: HatchStyle,
        fg: ColorRef,
        bg: Option<ColorRef>,
    },
    StrokeLine {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        width: f64,
        color: ColorRef,
        style: BorderLineKind,
    },
    DrawEllipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        fill: Option<ColorRef>,
        stroke: Option<ColorRef>,
        stroke_width: f64,
    },
    FillPath {
        cmds: Vec<PathCmd>,
        color: ColorRef,
    },
    StrokePath {
        cmds: Vec<PathCmd>,
        width: f64,
        color: ColorRef,
    },
    DrawImage {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        mime: String,
        data_base64: String,
    },
    TextRun {
        x: f64,
        y: f64,
        text: String,
        font_family: String,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        underline: bool,
        strikeout: bool,
        color: ColorRef,
        width_px: f64,
    },
    RotatedTextRun {
        x: f64,
        y: f64,
        text: String,
        font_family: String,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        underline: bool,
        strikeout: bool,
        color: ColorRef,
        width_px: f64,
        angle_deg: f64,
    },
    ClipRectPush {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    ClipPop,
    DebugBox {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        label: String,
        is_table: bool,
    },
    /// One-shot style/profile hint applying to the immediately following `TextRun` or placeholder op.
    TextStyleHint {
        ratio_percent: u16,
        spacing_percent: i16,
        screen_only: bool,
    },
}

/// Text IR v2 sidecar glyph outline run (additive extension on `PageLayerTree` v1).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GlyphOutlineRun {
    pub x: f64,
    pub y: f64,
    pub color: ColorRef,
    pub cmds: Vec<PathCmd>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PaintLayer {
    pub plane: ReplayPlane,
    pub ops: Vec<PaintOp>,
}

/// Common backend-agnostic Paint IR (`PageLayerTree`, schemaVersion: 1).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PageLayerTree {
    pub schema_version: u32,
    pub revision: u64,
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub layers: Vec<PaintLayer>,
    pub debug_ops: Vec<PaintOp>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_ir_v2: Vec<GlyphOutlineRun>,
}

/// Single page entry within a multi-page [`PaintDocument`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintPage {
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    pub(crate) tree: SceneLayerTree,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) links: Vec<LinkAnnotation>,
}

impl PaintPage {
    pub fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            page_index,
            width_px,
            height_px,
            tree: SceneLayerTree::new(page_index, width_px, height_px),
            links: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn from_v1(v1: &PageLayerTree) -> Self {
        Self {
            page_index: v1.page_index,
            width_px: v1.width_px,
            height_px: v1.height_px,
            tree: SceneLayerTree::from_v1(v1),
            links: Vec::new(),
        }
    }
}

/// Complete multi-page Paint IR v2 document pairing page scenes with shared
/// deduplicated resources, text-source mappings, and bookmark outlines.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintDocument {
    pub schema_version: u32,
    pub revision: u64,
    #[serde(default)]
    pub profile: RenderProfile,
    pub pages: Vec<PaintPage>,
    #[serde(default)]
    pub resources: ResourceArena,
    #[serde(default)]
    pub(crate) text_sources: TextSourceTable,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) bookmarks: Vec<BookmarkNode>,
}

impl PaintDocument {
    pub fn new(revision: u64, profile: RenderProfile) -> Self {
        Self {
            schema_version: PAINT_IR_V2_SCHEMA_VERSION,
            revision,
            profile,
            pages: Vec::new(),
            resources: ResourceArena::new(),
            text_sources: TextSourceTable::new(),
            bookmarks: Vec::new(),
        }
    }

    pub fn add_page(&mut self, mut page: PaintPage) {
        page.tree.profile = self.profile;
        page.tree.revision = self.revision;
        self.pages.push(page);
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn validate(&self) -> PaintValidationReport {
        validate_paint_document(self)
    }

    /// Lower every page in this document for `caps` and aggregate the [`LoweringReport`].
    pub fn lower_for_backend(
        &self,
        caps: &BackendCapabilities,
        opts: &LoweringOptions,
    ) -> (Self, LoweringReport) {
        let mut total = LoweringReport::default();
        let mut lowered_pages = Vec::with_capacity(self.pages.len());

        for page in &self.pages {
            let (tree, rep) = lower_scene_tree_for_backend(&page.tree, caps, opts);
            total.lowered_conical_gradients += rep.lowered_conical_gradients;
            total.lowered_square_gradients += rep.lowered_square_gradients;
            total.lowered_hatches += rep.lowered_hatches;
            total.lowered_blend_modes += rep.lowered_blend_modes;
            total.lowered_clip_paths += rep.lowered_clip_paths;
            total.expanded_borders += rep.expanded_borders;
            total.stripped_editor_only += rep.stripped_editor_only;
            total.stripped_links += rep.stripped_links;

            let links = if caps.hyperlinks {
                page.links
                    .iter()
                    .filter(|l| {
                        let ok = !opts.strip_unsafe_links || l.is_safe_target();
                        if !ok {
                            total.stripped_links += 1;
                        }
                        ok
                    })
                    .cloned()
                    .collect()
            } else {
                total.stripped_links += page.links.len();
                Vec::new()
            };

            lowered_pages.push(PaintPage {
                page_index: page.page_index,
                width_px: page.width_px,
                height_px: page.height_px,
                tree,
                links,
            });
        }

        let bookmarks = if caps.bookmarks {
            self.bookmarks.clone()
        } else {
            Vec::new()
        };

        (
            Self {
                schema_version: self.schema_version,
                revision: self.revision,
                profile: self.profile,
                pages: lowered_pages,
                resources: self.resources.clone(),
                text_sources: self.text_sources.clone(),
                bookmarks,
            },
            total,
        )
    }
}

pub(crate) fn build_page_layer_tree(page: &LayoutPage, revision: u64) -> PageLayerTree {
    let mut bg = Vec::new();
    let mut behind = Vec::new();
    let mut body = Vec::new();
    let mut front = Vec::new();
    let mut debug_ops = Vec::new();

    bg.push(PaintOp::FillRect {
        x: 0.0,
        y: 0.0,
        width: page.width_px,
        height: page.height_px,
        color: ColorRef::WHITE,
    });

    for (plane, op) in &page.paint_ops {
        match plane {
            ReplayPlane::Background => bg.push(op.clone()),
            ReplayPlane::BehindText => behind.push(op.clone()),
            ReplayPlane::Body => body.push(op.clone()),
            ReplayPlane::InFrontOfText => front.push(op.clone()),
        }
    }

    for item in &page.items {
        debug_ops.push(PaintOp::DebugBox {
            x: item.x_px,
            y: item.y_px,
            width: item.width_px,
            height: item.height_px,
            label: item.debug_label(),
            is_table: item.kind == "table" || item.kind == "partial_table",
        });
    }

    PageLayerTree {
        schema_version: PAINT_IR_SCHEMA_VERSION,
        revision,
        page_index: page.page_index,
        width_px: page.width_px,
        height_px: page.height_px,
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

/// Populate Text IR v2 glyph outline sidecar for all `TextRun` ops using `ttf-parser`.
#[allow(dead_code)]
pub(crate) fn populate_text_ir_v2(tree: &mut PageLayerTree) {
    let mut runs = Vec::new();
    for layer in &tree.layers {
        let mut pending_style: Option<(u16, i16)> = None;
        for op in &layer.ops {
            match op {
                PaintOp::TextStyleHint {
                    ratio_percent,
                    spacing_percent,
                    ..
                } => {
                    pending_style = Some((*ratio_percent, *spacing_percent));
                }
                PaintOp::TextRun {
                    x,
                    y,
                    text,
                    font_family,
                    font_size_px,
                    bold,
                    italic,
                    color,
                    ..
                } => {
                    let (ratio_pct, spacing_pct) = pending_style.take().unwrap_or((100, 0));
                    let (cmds, _) = crate::renderer::font_metrics::outline_text_run_with_font(
                        text,
                        *x,
                        *y,
                        font_family,
                        *font_size_px,
                        *bold,
                        *italic,
                        ratio_pct,
                        spacing_pct,
                    );
                    if !cmds.is_empty() {
                        runs.push(GlyphOutlineRun {
                            x: *x,
                            y: *y,
                            color: *color,
                            cmds,
                        });
                    }
                }
                PaintOp::RotatedTextRun {
                    x,
                    y,
                    text,
                    font_family,
                    font_size_px,
                    bold,
                    italic,
                    color,
                    angle_deg,
                    ..
                } => {
                    let (ratio_pct, spacing_pct) = pending_style.take().unwrap_or((100, 0));
                    let (raw_cmds, _) = crate::renderer::font_metrics::outline_text_run_with_font(
                        text,
                        *x,
                        *y,
                        font_family,
                        *font_size_px,
                        *bold,
                        *italic,
                        ratio_pct,
                        spacing_pct,
                    );
                    let cmds = crate::renderer::font_metrics::rotate_path_cmds(
                        &raw_cmds, *x, *y, *angle_deg,
                    );
                    if !cmds.is_empty() {
                        runs.push(GlyphOutlineRun {
                            x: *x,
                            y: *y,
                            color: *color,
                            cmds,
                        });
                    }
                }
                _ => {
                    pending_style = None;
                }
            }
        }
    }
    tree.text_ir_v2 = runs;
}

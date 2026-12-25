//! Structural Layout-Box Diff Engine & Bilingual (EN/KO) Root-Cause Diagnostics.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time`, and 100% `wasm32`-safe.
//!
//! Compares two rendered page/document layout trees — text-run baselines, glyph bounding boxes,
//! table cell rects, image rects, and shape rects — to explain *why* pixels differ:
//! - [`LayoutDriftKind::BaselineShiftPx`]
//! - [`LayoutDriftKind::LineWrapChanged`]
//! - [`LayoutDriftKind::MissingGlyph`] / [`LayoutDriftKind::ExtraGlyph`]
//! - [`LayoutDriftKind::FontMetricDrift`]
//! - [`LayoutDriftKind::TableWidthDrift`] / [`LayoutDriftKind::TableCellMissingOrExtra`]
//! - [`LayoutDriftKind::ImageGeometryDrift`] / [`LayoutDriftKind::ShapeGeometryDrift`]
//! - [`LayoutDriftKind::ColorMismatch`] (quantified via exact CIEDE2000 `ΔE00`)
//! - [`LayoutDriftKind::PageCountDelta`] / [`LayoutDriftKind::PageDimensionDrift`]
//!
//! Supports direct extraction from hwp2x's [`SceneLayerTree`], [`PageLayerTree`], and
//! [`PaintDocument`], plus spatial correlation with pixel [`DiffRegion`] bounding boxes.

use crate::paint::{
    LayerNode, PageLayerTree, PaintBrush, PaintColor, PaintCommand, PaintDocument, PaintOp,
    PathCmd, PathVerb, SceneLayerTree, SemanticRole, Transform2D, VectorPath, fnv1a_64,
};
use crate::renderer::visual_diff_pro::ciede2000_yiq::ciede2000_paint_color;
use crate::renderer::visual_diff_pro::region_cluster::DiffRegion;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

// ============================================================================
// Structural Layout Snapshot Data Model
// ============================================================================

/// Per-glyph bounding box recorded inside a [`LayoutTextRunBox`] for fine-grained missing/shifted
/// glyph diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutGlyphBox {
    /// Character / Unicode scalar (or `'\u{FFFD}'` when extracted from raw outline runs).
    pub ch: char,
    /// Optional font glyph ID (GID) when shaped via `font_pro`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyph_id: Option<u32>,
    /// Visual bounding box in page CSS pixel coordinates.
    pub rect: RectPx,
    /// Horizontal advance width in CSS pixels.
    pub advance_px: f64,
}

/// Positioned text run with baseline, font metrics, color, and optional per-glyph boxes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutTextRunBox {
    /// Optional stable run identifier (e.g. `"p0-r2"`).
    #[serde(default)]
    pub id: String,
    /// Rendered UTF-8 text content of this run.
    pub text: String,
    /// Left origin X in page CSS pixels.
    pub x: f64,
    /// Top bounding Y in page CSS pixels (`baseline_y - ascent`).
    pub y: f64,
    /// Typographic baseline Y in page CSS pixels.
    pub baseline_y: f64,
    /// Measured run advance width in CSS pixels.
    pub width: f64,
    /// Measured run line-box height in CSS pixels.
    pub height: f64,
    pub font_family: String,
    pub font_size_px: f64,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    pub color: PaintColor,
    /// Optional paragraph group index for accurate `LineWrapChanged` diagnosis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_index: Option<usize>,
    /// Optional explicit line index within the paragraph.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_index: Option<usize>,
    /// Optional individual glyph bounding boxes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub glyph_boxes: Vec<LayoutGlyphBox>,
}

impl LayoutTextRunBox {
    /// Axis-aligned bounding rectangle of this text run.
    #[inline]
    pub fn rect(&self) -> RectPx {
        RectPx {
            x: self.x,
            y: self.y,
            width: self.width.max(0.0),
            height: self.height.max(self.font_size_px.max(1.0)),
        }
    }

    /// Center point `(cx, cy)` of this text run.
    #[inline]
    pub fn center(&self) -> (f64, f64) {
        let r = self.rect();
        (r.x + r.width * 0.5, r.y + r.height * 0.5)
    }
}

/// Positioned table cell box for structural table column-width, row-height, and fill diffing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutTableCellBox {
    pub table_id: String,
    pub row: usize,
    pub col: usize,
    #[serde(default = "default_span")]
    pub row_span: usize,
    #[serde(default = "default_span")]
    pub col_span: usize,
    pub rect: RectPx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_color: Option<PaintColor>,
    #[serde(default)]
    pub text_preview: String,
}

const fn default_span() -> usize {
    1
}

/// Positioned image element box with optional content hash for asset-swap detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutImageBox {
    pub id: String,
    pub rect: RectPx,
    #[serde(default)]
    pub mime: String,
    /// FNV-1a 64-bit hash of the encoded image payload (or `0` if unavailable).
    #[serde(default)]
    pub content_hash: u64,
    #[serde(default = "default_opacity_f32")]
    pub opacity: f32,
}

const fn default_opacity_f32() -> f32 {
    1.0
}

/// Positioned vector shape / border / fill rectangle box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutShapeBox {
    pub id: String,
    pub kind: String,
    pub rect: RectPx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill_color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stroke_color: Option<PaintColor>,
    #[serde(default)]
    pub stroke_width: f64,
}

/// Complete structural layout snapshot of a single rendered page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutPageSnapshot {
    pub page_index: usize,
    pub width_px: f64,
    pub height_px: f64,
    #[serde(default)]
    pub text_runs: Vec<LayoutTextRunBox>,
    #[serde(default)]
    pub table_cells: Vec<LayoutTableCellBox>,
    #[serde(default)]
    pub images: Vec<LayoutImageBox>,
    #[serde(default)]
    pub shapes: Vec<LayoutShapeBox>,
}

/// Multi-page structural layout snapshot of an entire rendered document.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutDocumentSnapshot {
    pub pages: Vec<LayoutPageSnapshot>,
}

/// Helper computing the tight AABB of a [`VectorPath`].
fn vector_path_bbox(path: &VectorPath) -> Option<RectPx> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;

    let mut include = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    };

    for verb in &path.verbs {
        match *verb {
            PathVerb::MoveTo { x, y } | PathVerb::LineTo { x, y } => include(x, y),
            PathVerb::QuadTo { x1, y1, x, y } => {
                include(x1, y1);
                include(x, y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                include(x1, y1);
                include(x2, y2);
                include(x, y);
            }
            PathVerb::Close => {}
        }
    }

    any.then_some(RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    })
}

/// Helper computing the tight AABB of v1 [`PathCmd`] slices.
fn path_cmds_bbox(cmds: &[PathCmd]) -> Option<RectPx> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;

    let mut include = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
            any = true;
        }
    };

    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => include(x, y),
            PathCmd::QuadTo { x1, y1, x, y } => {
                include(x1, y1);
                include(x, y);
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                include(x1, y1);
                include(x2, y2);
                include(x, y);
            }
            PathCmd::Close => {}
        }
    }

    any.then_some(RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    })
}

/// Extract solid [`PaintColor`] from a [`PaintBrush`] when available.
fn brush_solid_color(brush: &PaintBrush) -> Option<PaintColor> {
    match brush {
        PaintBrush::Solid(c) => Some(*c),
        PaintBrush::LinearGradient { stops, .. }
        | PaintBrush::RadialGradient { stops, .. }
        | PaintBrush::ConicalGradient { stops, .. }
        | PaintBrush::SquareGradient { stops, .. } => stops.first().map(|s| s.color),
        PaintBrush::HatchPattern { fg, .. } => Some(*fg),
        PaintBrush::ImagePattern { .. } => None,
    }
}

/// Traversal state used while extracting a [`LayoutPageSnapshot`] from a [`SceneLayerTree`].
struct SceneExtractState {
    snapshot: LayoutPageSnapshot,
    next_para_idx: usize,
    current_para_idx: Option<usize>,
    current_table_id: Option<String>,
    table_cell_counters: HashMap<String, usize>,
    next_shape_idx: usize,
    next_image_idx: usize,
    next_run_idx: usize,
}

impl SceneExtractState {
    fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            snapshot: LayoutPageSnapshot {
                page_index,
                width_px,
                height_px,
                text_runs: Vec::new(),
                table_cells: Vec::new(),
                images: Vec::new(),
                shapes: Vec::new(),
            },
            next_para_idx: 0,
            current_para_idx: None,
            current_table_id: None,
            table_cell_counters: HashMap::new(),
            next_shape_idx: 0,
            next_image_idx: 0,
            next_run_idx: 0,
        }
    }

    fn walk_node(&mut self, node: &LayerNode, transform: Transform2D) {
        match node {
            LayerNode::Group {
                transform: local_tf,
                metadata,
                children,
                ..
            } => {
                let next_tf = match local_tf {
                    Some(t) => transform.compose(t),
                    None => transform,
                };
                let prev_para = self.current_para_idx;
                let prev_table = self.current_table_id.clone();

                if let Some(meta) = metadata {
                    match meta.role {
                        Some(SemanticRole::Paragraph) => {
                            self.current_para_idx = Some(self.next_para_idx);
                            self.next_para_idx += 1;
                        }
                        Some(SemanticRole::Table) => {
                            let tid = meta
                                .id
                                .clone()
                                .or_else(|| meta.label.clone())
                                .unwrap_or_else(|| {
                                    format!("table-{}", self.table_cell_counters.len())
                                });
                            self.current_table_id = Some(tid);
                        }
                        _ => {}
                    }
                }

                for child in children {
                    self.walk_node(child, next_tf);
                }

                self.current_para_idx = prev_para;
                self.current_table_id = prev_table;
            }
            LayerNode::IsolationGroup {
                metadata, children, ..
            } => {
                let prev_para = self.current_para_idx;
                if let Some(meta) = metadata
                    && meta.role == Some(SemanticRole::Paragraph)
                {
                    self.current_para_idx = Some(self.next_para_idx);
                    self.next_para_idx += 1;
                }
                for child in children {
                    self.walk_node(child, transform);
                }
                self.current_para_idx = prev_para;
            }
            LayerNode::Transform { matrix, child } => {
                self.walk_node(child, transform.compose(matrix));
            }
            LayerNode::Clip { child, .. } | LayerNode::Opacity { child, .. } => {
                self.walk_node(child, transform);
            }
            LayerNode::Leaf { commands } => {
                self.extract_commands(commands, transform);
            }
        }
    }

    fn extract_commands(&mut self, commands: &[PaintCommand], base_tf: Transform2D) {
        let mut stack: Vec<Transform2D> = Vec::new();
        let mut cur_tf = base_tf;

        for cmd in commands {
            match cmd {
                PaintCommand::Save => stack.push(cur_tf),
                PaintCommand::Restore => {
                    if let Some(prev) = stack.pop() {
                        cur_tf = prev;
                    }
                }
                PaintCommand::ConcatTransform(tf) => {
                    cur_tf = cur_tf.compose(tf);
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
                    ..
                } => {
                    let (tx, ty) = cur_tf.transform_point(*x, *y);
                    let ascent = (*font_size_px * 0.82).max(1.0);
                    let line_h = (*font_size_px * 1.2).max(1.0);
                    let id = format!("run-{}", self.next_run_idx);
                    self.next_run_idx += 1;
                    self.snapshot.text_runs.push(LayoutTextRunBox {
                        id,
                        text: text.clone(),
                        x: tx,
                        y: ty - ascent,
                        baseline_y: ty,
                        width: *width_px,
                        height: line_h,
                        font_family: font_family.clone(),
                        font_size_px: *font_size_px,
                        bold: *bold,
                        italic: *italic,
                        color: *color,
                        paragraph_index: self.current_para_idx,
                        line_index: None,
                        glyph_boxes: Vec::new(),
                    });
                }
                PaintCommand::DrawGlyphOutline {
                    x, y, path, fill, ..
                } => {
                    if let Some(local_box) = vector_path_bbox(path) {
                        let moved = RectPx {
                            x: local_box.x + *x,
                            y: local_box.y + *y,
                            width: local_box.width,
                            height: local_box.height,
                        };
                        let rect = cur_tf.transform_rect(moved);
                        // Attach to most recent text run if overlapping, otherwise record as shape
                        if let Some(last) = self.snapshot.text_runs.last_mut() {
                            last.glyph_boxes.push(LayoutGlyphBox {
                                ch: '\u{FFFD}',
                                glyph_id: None,
                                rect,
                                advance_px: rect.width,
                            });
                        } else {
                            let id = format!("glyph-outline-{}", self.next_shape_idx);
                            self.next_shape_idx += 1;
                            self.snapshot.shapes.push(LayoutShapeBox {
                                id,
                                kind: "glyphOutline".to_string(),
                                rect,
                                fill_color: *fill,
                                stroke_color: None,
                                stroke_width: 0.0,
                            });
                        }
                    }
                }
                PaintCommand::DrawImage {
                    rect,
                    resource_id,
                    opacity,
                    ..
                } => {
                    let t_rect = cur_tf.transform_rect(*rect);
                    self.next_image_idx += 1;
                    self.snapshot.images.push(LayoutImageBox {
                        id: resource_id.svg_id(),
                        rect: t_rect,
                        mime: String::new(),
                        content_hash: u64::from(resource_id.0),
                        opacity: *opacity,
                    });
                }
                PaintCommand::DrawInlineImage {
                    rect,
                    mime,
                    data_base64,
                    opacity,
                } => {
                    let t_rect = cur_tf.transform_rect(*rect);
                    let id = format!("inline-img-{}", self.next_image_idx);
                    self.next_image_idx += 1;
                    self.snapshot.images.push(LayoutImageBox {
                        id,
                        rect: t_rect,
                        mime: mime.clone(),
                        content_hash: fnv1a_64(data_base64.as_bytes()),
                        opacity: *opacity,
                    });
                }
                PaintCommand::FillRect { rect, brush } => {
                    let t_rect = cur_tf.transform_rect(*rect);
                    let fill = brush_solid_color(brush);
                    if let Some(tid) = self.current_table_id.clone() {
                        let entry = self.table_cell_counters.entry(tid.clone()).or_insert(0);
                        let cell_seq = *entry;
                        *entry += 1;
                        self.snapshot.table_cells.push(LayoutTableCellBox {
                            table_id: tid,
                            row: cell_seq,
                            col: 0,
                            row_span: 1,
                            col_span: 1,
                            rect: t_rect,
                            fill_color: fill,
                            border_color: None,
                            text_preview: String::new(),
                        });
                    } else {
                        let id = format!("rect-{}", self.next_shape_idx);
                        self.next_shape_idx += 1;
                        self.snapshot.shapes.push(LayoutShapeBox {
                            id,
                            kind: "fillRect".to_string(),
                            rect: t_rect,
                            fill_color: fill,
                            stroke_color: None,
                            stroke_width: 0.0,
                        });
                    }
                }
                PaintCommand::StrokeRect {
                    rect,
                    stroke,
                    color,
                } => {
                    let t_rect = cur_tf.transform_rect(*rect);
                    let id = format!("stroke-rect-{}", self.next_shape_idx);
                    self.next_shape_idx += 1;
                    self.snapshot.shapes.push(LayoutShapeBox {
                        id,
                        kind: "strokeRect".to_string(),
                        rect: t_rect,
                        fill_color: None,
                        stroke_color: Some(*color),
                        stroke_width: stroke.width,
                    });
                }
                PaintCommand::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                } => {
                    let rect = cur_tf.transform_rect(RectPx {
                        x: *cx - *rx,
                        y: *cy - *ry,
                        width: (*rx * 2.0).max(0.0),
                        height: (*ry * 2.0).max(0.0),
                    });
                    let id = format!("ellipse-{}", self.next_shape_idx);
                    self.next_shape_idx += 1;
                    self.snapshot.shapes.push(LayoutShapeBox {
                        id,
                        kind: "ellipse".to_string(),
                        rect,
                        fill_color: fill.as_ref().and_then(brush_solid_color),
                        stroke_color: stroke.as_ref().map(|(_, c)| *c),
                        stroke_width: stroke.as_ref().map(|(s, _)| s.width).unwrap_or(0.0),
                    });
                }
                PaintCommand::DebugBox {
                    rect,
                    label,
                    is_table,
                } if *is_table => {
                    let t_rect = cur_tf.transform_rect(*rect);
                    let tid = if label.is_empty() {
                        "table-debug".to_string()
                    } else {
                        label.clone()
                    };
                    let entry = self.table_cell_counters.entry(tid.clone()).or_insert(0);
                    let seq = *entry;
                    *entry += 1;
                    self.snapshot.table_cells.push(LayoutTableCellBox {
                        table_id: tid,
                        row: seq,
                        col: 0,
                        row_span: 1,
                        col_span: 1,
                        rect: t_rect,
                        fill_color: None,
                        border_color: None,
                        text_preview: String::new(),
                    });
                }
                _ => {}
            }
        }
    }
}

impl LayoutPageSnapshot {
    /// Create an empty page layout snapshot.
    pub fn new(page_index: usize, width_px: f64, height_px: f64) -> Self {
        Self {
            page_index,
            width_px,
            height_px,
            ..Self::default()
        }
    }

    /// Extract a structured [`LayoutPageSnapshot`] directly from a Paint IR v2 [`SceneLayerTree`].
    pub fn from_scene_layer_tree(tree: &SceneLayerTree) -> Self {
        let mut state = SceneExtractState::new(tree.page_index, tree.width_px, tree.height_px);
        for plane in &tree.planes {
            for node in &plane.nodes {
                state.walk_node(node, Transform2D::identity());
            }
        }
        state.snapshot
    }

    /// Extract a structured [`LayoutPageSnapshot`] directly from a Paint IR v1 [`PageLayerTree`].
    pub fn from_page_layer_tree(tree: &PageLayerTree) -> Self {
        let mut snap = Self::new(tree.page_index, tree.width_px, tree.height_px);
        let mut run_idx = 0usize;
        let mut img_idx = 0usize;
        let mut shape_idx = 0usize;
        let mut table_seq = 0usize;

        for layer in &tree.layers {
            for op in &layer.ops {
                match op {
                    PaintOp::TextRun {
                        x,
                        y,
                        text,
                        font_family,
                        font_size_px,
                        bold,
                        italic,
                        color,
                        width_px,
                        ..
                    }
                    | PaintOp::RotatedTextRun {
                        x,
                        y,
                        text,
                        font_family,
                        font_size_px,
                        bold,
                        italic,
                        color,
                        width_px,
                        ..
                    } => {
                        let ascent = (*font_size_px * 0.82).max(1.0);
                        let line_h = (*font_size_px * 1.2).max(1.0);
                        snap.text_runs.push(LayoutTextRunBox {
                            id: format!("v1-run-{run_idx}"),
                            text: text.clone(),
                            x: *x,
                            y: *y - ascent,
                            baseline_y: *y,
                            width: *width_px,
                            height: line_h,
                            font_family: font_family.clone(),
                            font_size_px: *font_size_px,
                            bold: *bold,
                            italic: *italic,
                            color: PaintColor::from(*color),
                            paragraph_index: None,
                            line_index: None,
                            glyph_boxes: Vec::new(),
                        });
                        run_idx += 1;
                    }
                    PaintOp::DrawImage {
                        x,
                        y,
                        width,
                        height,
                        mime,
                        data_base64,
                    } => {
                        snap.images.push(LayoutImageBox {
                            id: format!("v1-img-{img_idx}"),
                            rect: RectPx {
                                x: *x,
                                y: *y,
                                width: *width,
                                height: *height,
                            },
                            mime: mime.clone(),
                            content_hash: fnv1a_64(data_base64.as_bytes()),
                            opacity: 1.0,
                        });
                        img_idx += 1;
                    }
                    PaintOp::FillRect {
                        x,
                        y,
                        width,
                        height,
                        color,
                    } => {
                        snap.shapes.push(LayoutShapeBox {
                            id: format!("v1-rect-{shape_idx}"),
                            kind: "fillRect".to_string(),
                            rect: RectPx {
                                x: *x,
                                y: *y,
                                width: *width,
                                height: *height,
                            },
                            fill_color: Some(PaintColor::from(*color)),
                            stroke_color: None,
                            stroke_width: 0.0,
                        });
                        shape_idx += 1;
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
                        snap.shapes.push(LayoutShapeBox {
                            id: format!("v1-ellipse-{shape_idx}"),
                            kind: "ellipse".to_string(),
                            rect: RectPx {
                                x: *cx - *rx,
                                y: *cy - *ry,
                                width: (*rx * 2.0).max(0.0),
                                height: (*ry * 2.0).max(0.0),
                            },
                            fill_color: fill.map(PaintColor::from),
                            stroke_color: stroke.map(PaintColor::from),
                            stroke_width: *stroke_width,
                        });
                        shape_idx += 1;
                    }
                    PaintOp::DebugBox {
                        x,
                        y,
                        width,
                        height,
                        label,
                        is_table,
                    } if *is_table => {
                        snap.table_cells.push(LayoutTableCellBox {
                            table_id: if label.is_empty() {
                                "v1-table".to_string()
                            } else {
                                label.clone()
                            },
                            row: table_seq,
                            col: 0,
                            row_span: 1,
                            col_span: 1,
                            rect: RectPx {
                                x: *x,
                                y: *y,
                                width: *width,
                                height: *height,
                            },
                            fill_color: None,
                            border_color: None,
                            text_preview: String::new(),
                        });
                        table_seq += 1;
                    }
                    _ => {}
                }
            }
        }

        for outline in &tree.text_ir_v2 {
            if let Some(bbox) = path_cmds_bbox(&outline.cmds) {
                snap.shapes.push(LayoutShapeBox {
                    id: format!("v1-outline-{shape_idx}"),
                    kind: "glyphOutline".to_string(),
                    rect: RectPx {
                        x: bbox.x + outline.x,
                        y: bbox.y + outline.y,
                        width: bbox.width,
                        height: bbox.height,
                    },
                    fill_color: Some(PaintColor::from(outline.color)),
                    stroke_color: None,
                    stroke_width: 0.0,
                });
                shape_idx += 1;
            }
        }

        snap
    }
}

impl LayoutDocumentSnapshot {
    /// Extract a multi-page [`LayoutDocumentSnapshot`] from a [`PaintDocument`].
    pub fn from_paint_document(doc: &PaintDocument) -> Self {
        Self {
            pages: doc
                .pages
                .iter()
                .map(|p| LayoutPageSnapshot::from_scene_layer_tree(&p.tree))
                .collect(),
        }
    }
}

// ============================================================================
// Structural Layout Diff Configuration & Diagnostic Types
// ============================================================================

/// Tolerance thresholds controlling structural layout-box diff detection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutStructDiffConfig {
    /// Minimum vertical baseline shift (in CSS px) reported as `BaselineShiftPx` (default `0.5`).
    pub baseline_tolerance_px: f64,
    /// Minimum horizontal origin shift (in CSS px) reported on matched text runs (default `0.75`).
    pub horizontal_tolerance_px: f64,
    /// Vertical tolerance (in CSS px) for grouping text runs into the same visual line (default `3.0`).
    pub line_cluster_tolerance_px: f64,
    /// Minimum font-size difference (in px) or run-width drift (in px) reported as `FontMetricDrift`.
    pub font_size_tolerance_px: f64,
    pub run_width_tolerance_px: f64,
    /// Minimum table cell width/height delta (in CSS px) reported as `TableWidthDrift` (default `1.0`).
    pub table_width_tolerance_px: f64,
    /// Minimum image/shape geometry delta (in CSS px) reported as geometry drift (default `1.0`).
    pub geometry_tolerance_px: f64,
    /// Minimum CIEDE2000 `ΔE00` reported as `ColorMismatch` (default `1.5`).
    pub color_delta_e_tolerance: f64,
    /// Minimum page width/height delta (in CSS px) reported as `PageDimensionDrift` (default `0.5`).
    pub page_dimension_tolerance_px: f64,
}

impl Default for LayoutStructDiffConfig {
    fn default() -> Self {
        Self {
            baseline_tolerance_px: 0.5,
            horizontal_tolerance_px: 0.75,
            line_cluster_tolerance_px: 3.0,
            font_size_tolerance_px: 0.25,
            run_width_tolerance_px: 1.5,
            table_width_tolerance_px: 1.0,
            geometry_tolerance_px: 1.0,
            color_delta_e_tolerance: 1.5,
            page_dimension_tolerance_px: 0.5,
        }
    }
}

/// High-level root-cause category tag for grouping and filtering diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayoutDriftCategory {
    PageCountDelta,
    PageDimensionDrift,
    BaselineShiftPx,
    LineWrapChanged,
    MissingGlyph,
    ExtraGlyph,
    FontMetricDrift,
    TableWidthDrift,
    TableCellMissingOrExtra,
    ImageGeometryDrift,
    ShapeGeometryDrift,
    ColorMismatch,
}

impl LayoutDriftCategory {
    pub const fn label_en(self) -> &'static str {
        match self {
            Self::PageCountDelta => "Page Count Delta",
            Self::PageDimensionDrift => "Page Dimension Drift",
            Self::BaselineShiftPx => "Baseline Shift",
            Self::LineWrapChanged => "Line Wrap Changed",
            Self::MissingGlyph => "Missing Glyph",
            Self::ExtraGlyph => "Extra Glyph",
            Self::FontMetricDrift => "Font Metric Drift",
            Self::TableWidthDrift => "Table Width / Cell Size Drift",
            Self::TableCellMissingOrExtra => "Table Cell Count Mismatch",
            Self::ImageGeometryDrift => "Image Geometry / Asset Drift",
            Self::ShapeGeometryDrift => "Shape Geometry Drift",
            Self::ColorMismatch => "Color Mismatch",
        }
    }

    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::PageCountDelta => "페이지 수 불일치",
            Self::PageDimensionDrift => "페이지 크기 편차",
            Self::BaselineShiftPx => "기준선(Baseline) 이동",
            Self::LineWrapChanged => "줄바꿈 변경",
            Self::MissingGlyph => "글리프 누락",
            Self::ExtraGlyph => "추가 글리프 발생",
            Self::FontMetricDrift => "글꼴 메트릭 편차",
            Self::TableWidthDrift => "표 너비/셀 크기 편차",
            Self::TableCellMissingOrExtra => "표 셀 누락/추가",
            Self::ImageGeometryDrift => "이미지 위치/크기 편차",
            Self::ShapeGeometryDrift => "도형 위치/크기 편차",
            Self::ColorMismatch => "색상 불일치",
        }
    }
}

/// Severity level assigned to each structural layout diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayoutDriftSeverity {
    Info,
    Warning,
    Error,
    Critical,
}

/// Detailed payload explaining a structural layout difference between reference and candidate trees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum LayoutDriftKind {
    PageCountDelta {
        expected_pages: usize,
        actual_pages: usize,
    },
    PageDimensionDrift {
        page_index: usize,
        expected_w: f64,
        expected_h: f64,
        actual_w: f64,
        actual_h: f64,
    },
    BaselineShiftPx {
        text: String,
        expected_y: f64,
        actual_y: f64,
        delta_y: f64,
        delta_x: f64,
    },
    LineWrapChanged {
        paragraph_hint: String,
        expected_lines: usize,
        actual_lines: usize,
        first_diverging_text: String,
    },
    MissingGlyph {
        text: String,
        missing_chars: String,
        font_family: String,
        expected_rect: RectPx,
    },
    ExtraGlyph {
        text: String,
        extra_chars: String,
        font_family: String,
        actual_rect: RectPx,
    },
    FontMetricDrift {
        text: String,
        expected_font: String,
        actual_font: String,
        expected_size_px: f64,
        actual_size_px: f64,
        width_delta_px: f64,
    },
    TableWidthDrift {
        table_id: String,
        row: usize,
        col: usize,
        expected_width: f64,
        actual_width: f64,
        delta_width: f64,
        delta_height: f64,
    },
    TableCellMissingOrExtra {
        table_id: String,
        row: usize,
        col: usize,
        is_missing: bool,
    },
    ImageGeometryDrift {
        image_id: String,
        expected_rect: RectPx,
        actual_rect: RectPx,
        content_hash_changed: bool,
    },
    ShapeGeometryDrift {
        shape_id: String,
        expected_rect: RectPx,
        actual_rect: RectPx,
    },
    ColorMismatch {
        element_kind: String,
        label: String,
        expected: PaintColor,
        actual: PaintColor,
        delta_e2000: f64,
    },
}

/// Single bilingual root-cause diagnostic item explaining *why* a visual diff occurred.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutDriftItem {
    pub page_index: usize,
    pub category: LayoutDriftCategory,
    pub severity: LayoutDriftSeverity,
    pub region_px: Option<RectPx>,
    pub kind: LayoutDriftKind,
    /// Human-readable English diagnostic explanation.
    pub summary_en: String,
    /// Human-readable Korean (`한국어`) diagnostic explanation.
    pub summary_ko: String,
}

/// Complete structural diff report comparing two pages or multi-page layout trees.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LayoutStructDiffReport {
    pub reference_page_count: usize,
    pub candidate_page_count: usize,
    pub items: Vec<LayoutDriftItem>,
    pub category_counts: BTreeMap<String, usize>,
}

impl LayoutStructDiffReport {
    /// Returns `true` if any structural layout drift items were detected.
    #[inline]
    pub fn has_diffs(&self) -> bool {
        !self.items.is_empty()
    }

    /// Count diagnostic items matching a specific [`LayoutDriftCategory`].
    pub fn count_category(&self, cat: LayoutDriftCategory) -> usize {
        self.items.iter().filter(|i| i.category == cat).count()
    }

    /// Format all diagnostics in concise English.
    pub fn format_en(&self) -> String {
        if self.items.is_empty() {
            return "No structural layout drift detected.".to_string();
        }
        let mut out = format!(
            "Structural Layout Diff ({} finding(s), pages {} -> {}):\n",
            self.items.len(),
            self.reference_page_count,
            self.candidate_page_count
        );
        for (idx, item) in self.items.iter().enumerate() {
            out.push_str(&format!(
                "  {}. [p{}][{:?}] {}\n",
                idx + 1,
                item.page_index + 1,
                item.severity,
                item.summary_en
            ));
        }
        out
    }

    /// Format all diagnostics in concise Korean (`한국어`).
    pub fn format_ko(&self) -> String {
        if self.items.is_empty() {
            return "구조적 레이아웃 편차가 감지되지 않았습니다.".to_string();
        }
        let mut out = format!(
            "구조적 레이아웃 분석 ({}건 감지, 페이지 {} -> {}):\n",
            self.items.len(),
            self.reference_page_count,
            self.candidate_page_count
        );
        for (idx, item) in self.items.iter().enumerate() {
            out.push_str(&format!(
                "  {}. [{}쪽][{:?}] {}\n",
                idx + 1,
                item.page_index + 1,
                item.severity,
                item.summary_ko
            ));
        }
        out
    }

    /// Format a bilingual EN + KO root-cause summary suitable for CI annotations and PR comments.
    pub fn format_bilingual_summary(&self) -> String {
        if self.items.is_empty() {
            return "No structural layout drift detected. / 구조적 레이아웃 편차가 감지되지 않았습니다."
                .to_string();
        }
        let mut out = format!(
            "=== Structural Layout Root-Cause Report ({} issue(s)) ===\n",
            self.items.len()
        );
        for (idx, item) in self.items.iter().enumerate() {
            out.push_str(&format!(
                "#{:02} [p{}][{}] EN: {}\n             KO: {}\n",
                idx + 1,
                item.page_index + 1,
                item.category.label_en(),
                item.summary_en,
                item.summary_ko
            ));
        }
        out
    }
}

// ============================================================================
// Internal Matching & Diagnostic Helpers
// ============================================================================

/// Truncate text cleanly at UTF-8 char boundary for compact diagnostics.
fn preview_text(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Compute character-multiset Dice similarity in `[0.0, 1.0]` between two text strings.
fn char_dice_similarity(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let a_chars: Vec<char> = a.chars().filter(|c| !c.is_whitespace()).collect();
    let b_chars: Vec<char> = b.chars().filter(|c| !c.is_whitespace()).collect();
    if a_chars.is_empty() && b_chars.is_empty() {
        return 1.0;
    }
    if a_chars.is_empty() || b_chars.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for &c in &a_chars {
        *counts.entry(c).or_insert(0) += 1;
    }
    let mut shared = 0usize;
    for &c in &b_chars {
        if let Some(cnt) = counts.get_mut(&c)
            && *cnt > 0
        {
            *cnt -= 1;
            shared += 1;
        }
    }
    (2.0 * shared as f64) / (a_chars.len() + b_chars.len()) as f64
}

/// Compute characters present in `expected` but missing from `actual` (multiset difference).
fn missing_chars_multiset(expected: &str, actual: &str) -> String {
    let mut actual_counts: HashMap<char, usize> = HashMap::new();
    for ch in actual.chars().filter(|c| !c.is_whitespace()) {
        *actual_counts.entry(ch).or_insert(0) += 1;
    }
    let mut missing = String::new();
    for ch in expected.chars().filter(|c| !c.is_whitespace()) {
        if let Some(cnt) = actual_counts.get_mut(&ch)
            && *cnt > 0
        {
            *cnt -= 1;
            continue;
        }
        missing.push(ch);
    }
    missing
}

/// Cluster text runs into visual lines by baseline Y proximity (`line_tol_px`).
fn cluster_visual_lines(runs: &[&LayoutTextRunBox], line_tol_px: f64) -> Vec<Vec<usize>> {
    if runs.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<usize> = (0..runs.len()).collect();
    order.sort_by(|&a, &b| {
        runs[a]
            .baseline_y
            .total_cmp(&runs[b].baseline_y)
            .then_with(|| runs[a].x.total_cmp(&runs[b].x))
    });

    let mut lines: Vec<(f64, Vec<usize>)> = Vec::new();
    for idx in order {
        let by = runs[idx].baseline_y;
        if let Some((line_y, members)) = lines.last_mut()
            && (by - *line_y).abs() <= line_tol_px
        {
            members.push(idx);
            continue;
        }
        lines.push((by, vec![idx]));
    }
    lines.into_iter().map(|(_, m)| m).collect()
}

/// Compute intersection-over-union (IoU) of two [`RectPx`] rectangles in `[0.0, 1.0]`.
fn rect_iou(a: RectPx, b: RectPx) -> f64 {
    let ax1 = a.x + a.width.max(0.0);
    let ay1 = a.y + a.height.max(0.0);
    let bx1 = b.x + b.width.max(0.0);
    let by1 = b.y + b.height.max(0.0);
    let ix0 = a.x.max(b.x);
    let iy0 = a.y.max(b.y);
    let ix1 = ax1.min(bx1);
    let iy1 = ay1.min(by1);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = a.width.max(0.0) * a.height.max(0.0);
    let area_b = b.width.max(0.0) * b.height.max(0.0);
    let union = area_a + area_b - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

/// Union bounding box of two [`RectPx`] rectangles.
fn rect_union(a: RectPx, b: RectPx) -> RectPx {
    let min_x = a.x.min(b.x);
    let min_y = a.y.min(b.y);
    let max_x = (a.x + a.width.max(0.0)).max(b.x + b.width.max(0.0));
    let max_y = (a.y + a.height.max(0.0)).max(b.y + b.height.max(0.0));
    RectPx {
        x: min_x,
        y: min_y,
        width: (max_x - min_x).max(0.0),
        height: (max_y - min_y).max(0.0),
    }
}

/// Push a [`LayoutDriftItem`] and increment its category counter.
fn push_item(items: &mut Vec<LayoutDriftItem>, item: LayoutDriftItem) {
    items.push(item);
}

// ============================================================================
// Page-Level & Document-Level Structural Diff Engines
// ============================================================================

/// Detect `LineWrapChanged` across paragraph groups (or page-wide text flow when no paragraph indices).
fn detect_line_wrap_changes(
    page_index: usize,
    ref_runs: &[LayoutTextRunBox],
    cand_runs: &[LayoutTextRunBox],
    cfg: &LayoutStructDiffConfig,
    items: &mut Vec<LayoutDriftItem>,
) {
    // Group runs by paragraph_index (using usize::MAX as sentinel when paragraph_index is None).
    let mut ref_groups: BTreeMap<usize, Vec<&LayoutTextRunBox>> = BTreeMap::new();
    let mut cand_groups: BTreeMap<usize, Vec<&LayoutTextRunBox>> = BTreeMap::new();

    for r in ref_runs {
        ref_groups
            .entry(r.paragraph_index.unwrap_or(usize::MAX))
            .or_default()
            .push(r);
    }
    for r in cand_runs {
        cand_groups
            .entry(r.paragraph_index.unwrap_or(usize::MAX))
            .or_default()
            .push(r);
    }

    for (para_key, r_list) in &ref_groups {
        let Some(c_list) = cand_groups.get(para_key) else {
            continue;
        };
        let ref_lines = cluster_visual_lines(r_list, cfg.line_cluster_tolerance_px);
        let cand_lines = cluster_visual_lines(c_list, cfg.line_cluster_tolerance_px);

        let ref_concat: String = r_list
            .iter()
            .map(|r| r.text.trim())
            .collect::<Vec<_>>()
            .join(" ");
        let cand_concat: String = c_list
            .iter()
            .map(|r| r.text.trim())
            .collect::<Vec<_>>()
            .join(" ");

        // Only classify as LineWrapChanged when the textual content is substantially the same
        // (Dice >= 0.75) so deleted paragraphs don't masquerade as line-wrap shifts.
        let sim = char_dice_similarity(&ref_concat, &cand_concat);
        if sim < 0.75 {
            continue;
        }

        let ref_line_texts: Vec<String> = ref_lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|&i| r_list[i].text.as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect();
        let cand_line_texts: Vec<String> = cand_lines
            .iter()
            .map(|line| {
                line.iter()
                    .map(|&i| c_list[i].text.as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect();

        let line_count_changed = ref_lines.len() != cand_lines.len();
        let break_point_changed = ref_line_texts
            .iter()
            .zip(cand_line_texts.iter())
            .any(|(a, b)| a.trim() != b.trim());

        if line_count_changed || (ref_lines.len() > 1 && break_point_changed) {
            let first_div = ref_line_texts
                .iter()
                .zip(cand_line_texts.iter())
                .find(|(a, b)| a.trim() != b.trim())
                .map(|(a, _)| preview_text(a, 32))
                .unwrap_or_else(|| preview_text(&ref_concat, 32));

            let para_hint = if *para_key == usize::MAX {
                "page-flow".to_string()
            } else {
                format!("paragraph-{para_key}")
            };

            let region = r_list
                .iter()
                .map(|r| r.rect())
                .reduce(rect_union)
                .map(|rr| {
                    c_list
                        .iter()
                        .map(|c| c.rect())
                        .reduce(rect_union)
                        .map(|cr| rect_union(rr, cr))
                        .unwrap_or(rr)
                });

            let summary_en = format!(
                "Line wrap changed in {} ({} -> {} line(s)) near \"{}\"",
                para_hint,
                ref_lines.len(),
                cand_lines.len(),
                first_div
            );
            let summary_ko = format!(
                "{}에서 줄바꿈이 변경되었습니다 ({}줄 -> {}줄, 분기 텍스트: \"{}\")",
                para_hint,
                ref_lines.len(),
                cand_lines.len(),
                first_div
            );

            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::LineWrapChanged,
                    severity: LayoutDriftSeverity::Error,
                    region_px: region,
                    kind: LayoutDriftKind::LineWrapChanged {
                        paragraph_hint: para_hint,
                        expected_lines: ref_lines.len(),
                        actual_lines: cand_lines.len(),
                        first_diverging_text: first_div,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }
    }
}

/// Compare two text-run lists for baseline shifts, missing/extra glyphs, font metric drift, and color mismatch.
fn diff_text_runs(
    page_index: usize,
    ref_runs: &[LayoutTextRunBox],
    cand_runs: &[LayoutTextRunBox],
    cfg: &LayoutStructDiffConfig,
    items: &mut Vec<LayoutDriftItem>,
) {
    // Detect paragraph-level line wrap regressions first.
    detect_line_wrap_changes(page_index, ref_runs, cand_runs, cfg, items);

    // Build scored candidate pairs (ref_idx, cand_idx, score) for greedy optimal matching.
    let mut pairs: Vec<(usize, usize, f64)> = Vec::new();
    for (ri, r) in ref_runs.iter().enumerate() {
        let (rx, ry) = r.center();
        for (ci, c) in cand_runs.iter().enumerate() {
            let text_sim = char_dice_similarity(&r.text, &c.text);
            let (cx, cy) = c.center();
            let dist = (rx - cx).hypot(ry - cy);
            let spatial_sim = 1.0 / (1.0 + dist / 40.0);
            let id_bonus = if !r.id.is_empty() && r.id == c.id {
                0.25
            } else {
                0.0
            };
            let score = 0.65 * text_sim + 0.35 * spatial_sim + id_bonus;
            // Require meaningful text overlap OR close spatial coincidence
            if text_sim >= 0.35 || (dist <= 24.0 && text_sim > 0.0) {
                pairs.push((ri, ci, score));
            }
        }
    }
    pairs.sort_by(|a, b| b.2.total_cmp(&a.2));

    let mut matched_ref = vec![false; ref_runs.len()];
    let mut matched_cand = vec![false; cand_runs.len()];
    let mut matched_pairs: Vec<(usize, usize)> = Vec::new();

    for (ri, ci, _score) in pairs {
        if !matched_ref[ri] && !matched_cand[ci] {
            matched_ref[ri] = true;
            matched_cand[ci] = true;
            matched_pairs.push((ri, ci));
        }
    }

    // Inspect each matched pair for missing/extra glyphs, baseline shift, font metric drift, and color mismatch.
    for (ri, ci) in matched_pairs {
        let r = &ref_runs[ri];
        let c = &cand_runs[ci];
        let combined_rect = rect_union(r.rect(), c.rect());
        let label = preview_text(&r.text, 28);

        // 1. Missing or extra characters / glyphs
        let missing = missing_chars_multiset(&r.text, &c.text);
        if !missing.is_empty() {
            let summary_en = format!(
                "Missing glyph(s) \"{}\" in text run \"{}\" (font: {})",
                preview_text(&missing, 16),
                label,
                r.font_family
            );
            let summary_ko = format!(
                "텍스트 런 \"{}\"에서 글리프 \"{}\"이(가) 누락되었습니다 (글꼴: {})",
                label,
                preview_text(&missing, 16),
                r.font_family
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::MissingGlyph,
                    severity: LayoutDriftSeverity::Critical,
                    region_px: Some(r.rect()),
                    kind: LayoutDriftKind::MissingGlyph {
                        text: r.text.clone(),
                        missing_chars: missing,
                        font_family: r.font_family.clone(),
                        expected_rect: r.rect(),
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        let extra = missing_chars_multiset(&c.text, &r.text);
        if !extra.is_empty() {
            let summary_en = format!(
                "Unexpected extra glyph(s) \"{}\" in text run \"{}\" (font: {})",
                preview_text(&extra, 16),
                preview_text(&c.text, 28),
                c.font_family
            );
            let summary_ko = format!(
                "텍스트 런 \"{}\"에 예상치 못한 글리프 \"{}\"이(가) 추가되었습니다 (글꼴: {})",
                preview_text(&c.text, 28),
                preview_text(&extra, 16),
                c.font_family
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::ExtraGlyph,
                    severity: LayoutDriftSeverity::Error,
                    region_px: Some(c.rect()),
                    kind: LayoutDriftKind::ExtraGlyph {
                        text: c.text.clone(),
                        extra_chars: extra,
                        font_family: c.font_family.clone(),
                        actual_rect: c.rect(),
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        // Also check explicit glyph_boxes count drop when text itself matches (e.g., tofu/dropped outline)
        if !r.glyph_boxes.is_empty() && c.glyph_boxes.len() < r.glyph_boxes.len() {
            let missing_glyph_chars: String = r
                .glyph_boxes
                .iter()
                .skip(c.glyph_boxes.len())
                .map(|g| g.ch)
                .collect();
            let summary_en = format!(
                "Glyph outline count dropped ({} -> {}) for run \"{}\" (font: {})",
                r.glyph_boxes.len(),
                c.glyph_boxes.len(),
                label,
                r.font_family
            );
            let summary_ko = format!(
                "텍스트 런 \"{}\"의 글리프 아웃라인 수가 감소했습니다 ({} -> {}, 글꼴: {})",
                label,
                r.glyph_boxes.len(),
                c.glyph_boxes.len(),
                r.font_family
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::MissingGlyph,
                    severity: LayoutDriftSeverity::Critical,
                    region_px: Some(r.rect()),
                    kind: LayoutDriftKind::MissingGlyph {
                        text: r.text.clone(),
                        missing_chars: missing_glyph_chars,
                        font_family: r.font_family.clone(),
                        expected_rect: r.rect(),
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        // 2. Baseline / horizontal coordinate shift
        let dy = c.baseline_y - r.baseline_y;
        let dx = c.x - r.x;
        if dy.abs() > cfg.baseline_tolerance_px || dx.abs() > cfg.horizontal_tolerance_px {
            let sev = if dy.abs() >= 3.0 || dx.abs() >= 6.0 {
                LayoutDriftSeverity::Error
            } else {
                LayoutDriftSeverity::Warning
            };
            let summary_en = format!(
                "Baseline shifted by dy={:+.2}px, dx={:+.2}px on \"{}\" (y: {:.2} -> {:.2})",
                dy, dx, label, r.baseline_y, c.baseline_y
            );
            let summary_ko = format!(
                "텍스트 \"{}\"의 기준선이 dy={:+.2}px, dx={:+.2}px 이동했습니다 (y: {:.2} -> {:.2})",
                label, dy, dx, r.baseline_y, c.baseline_y
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::BaselineShiftPx,
                    severity: sev,
                    region_px: Some(combined_rect),
                    kind: LayoutDriftKind::BaselineShiftPx {
                        text: r.text.clone(),
                        expected_y: r.baseline_y,
                        actual_y: c.baseline_y,
                        delta_y: dy,
                        delta_x: dx,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        // 3. Font metric / advance width drift
        let font_changed = !r.font_family.eq_ignore_ascii_case(&c.font_family);
        let size_delta = (c.font_size_px - r.font_size_px).abs();
        let width_delta = c.width - r.width;
        if font_changed
            || size_delta > cfg.font_size_tolerance_px
            || width_delta.abs() > cfg.run_width_tolerance_px
        {
            let summary_en = format!(
                "Font metric drift on \"{}\": {} {:.1}px -> {} {:.1}px (advance width {:+.2}px)",
                label, r.font_family, r.font_size_px, c.font_family, c.font_size_px, width_delta
            );
            let summary_ko = format!(
                "텍스트 \"{}\"의 글꼴 메트릭 편차: {} {:.1}px -> {} {:.1}px (폭 변화 {:+.2}px)",
                label, r.font_family, r.font_size_px, c.font_family, c.font_size_px, width_delta
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::FontMetricDrift,
                    severity: if font_changed {
                        LayoutDriftSeverity::Error
                    } else {
                        LayoutDriftSeverity::Warning
                    },
                    region_px: Some(combined_rect),
                    kind: LayoutDriftKind::FontMetricDrift {
                        text: r.text.clone(),
                        expected_font: r.font_family.clone(),
                        actual_font: c.font_family.clone(),
                        expected_size_px: r.font_size_px,
                        actual_size_px: c.font_size_px,
                        width_delta_px: width_delta,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        // 4. Text ink color mismatch via exact CIEDE2000
        let de = ciede2000_paint_color(r.color, c.color);
        if de > cfg.color_delta_e_tolerance {
            let summary_en = format!(
                "Text color mismatch on \"{}\": {} -> {} (dE00 = {:.2})",
                label,
                r.color.to_css(),
                c.color.to_css(),
                de
            );
            let summary_ko = format!(
                "텍스트 \"{}\"의 글자 색상이 일치하지 않습니다: {} -> {} (dE00 = {:.2})",
                label,
                r.color.to_css(),
                c.color.to_css(),
                de
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::ColorMismatch,
                    severity: if de >= 5.0 {
                        LayoutDriftSeverity::Error
                    } else {
                        LayoutDriftSeverity::Warning
                    },
                    region_px: Some(combined_rect),
                    kind: LayoutDriftKind::ColorMismatch {
                        element_kind: "textRun".to_string(),
                        label: r.text.clone(),
                        expected: r.color,
                        actual: c.color,
                        delta_e2000: de,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }
    }

    // Unmatched reference runs -> MissingGlyph
    for (ri, r) in ref_runs.iter().enumerate() {
        if matched_ref[ri] || r.text.trim().is_empty() {
            continue;
        }
        let label = preview_text(&r.text, 28);
        let summary_en = format!(
            "Entire text run missing: \"{}\" at ({:.1}, {:.1}) [font: {}]",
            label, r.x, r.baseline_y, r.font_family
        );
        let summary_ko = format!(
            "텍스트 런 전체가 누락되었습니다: \"{}\" 위치 ({:.1}, {:.1}) [글꼴: {}]",
            label, r.x, r.baseline_y, r.font_family
        );
        push_item(
            items,
            LayoutDriftItem {
                page_index,
                category: LayoutDriftCategory::MissingGlyph,
                severity: LayoutDriftSeverity::Critical,
                region_px: Some(r.rect()),
                kind: LayoutDriftKind::MissingGlyph {
                    text: r.text.clone(),
                    missing_chars: r.text.clone(),
                    font_family: r.font_family.clone(),
                    expected_rect: r.rect(),
                },
                summary_en,
                summary_ko,
            },
        );
    }

    // Unmatched candidate runs -> ExtraGlyph
    for (ci, c) in cand_runs.iter().enumerate() {
        if matched_cand[ci] || c.text.trim().is_empty() {
            continue;
        }
        let label = preview_text(&c.text, 28);
        let summary_en = format!(
            "Unexpected extra text run: \"{}\" at ({:.1}, {:.1}) [font: {}]",
            label, c.x, c.baseline_y, c.font_family
        );
        let summary_ko = format!(
            "예상치 못한 텍스트 런이 추가되었습니다: \"{}\" 위치 ({:.1}, {:.1}) [글꼴: {}]",
            label, c.x, c.baseline_y, c.font_family
        );
        push_item(
            items,
            LayoutDriftItem {
                page_index,
                category: LayoutDriftCategory::ExtraGlyph,
                severity: LayoutDriftSeverity::Error,
                region_px: Some(c.rect()),
                kind: LayoutDriftKind::ExtraGlyph {
                    text: c.text.clone(),
                    extra_chars: c.text.clone(),
                    font_family: c.font_family.clone(),
                    actual_rect: c.rect(),
                },
                summary_en,
                summary_ko,
            },
        );
    }
}

/// Compare table cell geometry, cell presence, and cell fill/border colors.
fn diff_table_cells(
    page_index: usize,
    ref_cells: &[LayoutTableCellBox],
    cand_cells: &[LayoutTableCellBox],
    cfg: &LayoutStructDiffConfig,
    items: &mut Vec<LayoutDriftItem>,
) {
    let mut ref_map: BTreeMap<(&str, usize, usize), &LayoutTableCellBox> = BTreeMap::new();
    let mut cand_map: BTreeMap<(&str, usize, usize), &LayoutTableCellBox> = BTreeMap::new();

    for cell in ref_cells {
        ref_map.insert((cell.table_id.as_str(), cell.row, cell.col), cell);
    }
    for cell in cand_cells {
        cand_map.insert((cell.table_id.as_str(), cell.row, cell.col), cell);
    }

    for (&key, r) in &ref_map {
        let Some(c) = cand_map.get(&key) else {
            let summary_en = format!("Table cell missing: {}[r{}, c{}]", r.table_id, r.row, r.col);
            let summary_ko = format!(
                "표 셀이 누락되었습니다: {}[{}행 {}열]",
                r.table_id,
                r.row + 1,
                r.col + 1
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::TableCellMissingOrExtra,
                    severity: LayoutDriftSeverity::Critical,
                    region_px: Some(r.rect),
                    kind: LayoutDriftKind::TableCellMissingOrExtra {
                        table_id: r.table_id.clone(),
                        row: r.row,
                        col: r.col,
                        is_missing: true,
                    },
                    summary_en,
                    summary_ko,
                },
            );
            continue;
        };

        let dw = c.rect.width - r.rect.width;
        let dh = c.rect.height - r.rect.height;
        let dx = c.rect.x - r.rect.x;
        let dy = c.rect.y - r.rect.y;
        let union_r = rect_union(r.rect, c.rect);

        if dw.abs() > cfg.table_width_tolerance_px
            || dh.abs() > cfg.table_width_tolerance_px
            || dx.abs() > cfg.table_width_tolerance_px
            || dy.abs() > cfg.table_width_tolerance_px
        {
            let summary_en = format!(
                "Table {} cell [r{}, c{}] geometry drift: width {:.1} -> {:.1}px ({:+.2}px), height delta {:+.2}px",
                r.table_id, r.row, r.col, r.rect.width, c.rect.width, dw, dh
            );
            let summary_ko = format!(
                "표 {} 셀 [{}행 {}열] 크기 편차: 너비 {:.1} -> {:.1}px ({:+.2}px), 높이 편차 {:+.2}px",
                r.table_id,
                r.row + 1,
                r.col + 1,
                r.rect.width,
                c.rect.width,
                dw,
                dh
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::TableWidthDrift,
                    severity: if dw.abs() >= 4.0 || dh.abs() >= 4.0 {
                        LayoutDriftSeverity::Error
                    } else {
                        LayoutDriftSeverity::Warning
                    },
                    region_px: Some(union_r),
                    kind: LayoutDriftKind::TableWidthDrift {
                        table_id: r.table_id.clone(),
                        row: r.row,
                        col: r.col,
                        expected_width: r.rect.width,
                        actual_width: c.rect.width,
                        delta_width: dw,
                        delta_height: dh,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        if let (Some(rf), Some(cf)) = (r.fill_color, c.fill_color) {
            let de = ciede2000_paint_color(rf, cf);
            if de > cfg.color_delta_e_tolerance {
                let label = format!("{}[r{},c{}]", r.table_id, r.row, r.col);
                let summary_en = format!(
                    "Table cell fill color mismatch at {}: {} -> {} (dE00 = {:.2})",
                    label,
                    rf.to_css(),
                    cf.to_css(),
                    de
                );
                let summary_ko = format!(
                    "표 셀 {}의 배경 색상이 일치하지 않습니다: {} -> {} (dE00 = {:.2})",
                    label,
                    rf.to_css(),
                    cf.to_css(),
                    de
                );
                push_item(
                    items,
                    LayoutDriftItem {
                        page_index,
                        category: LayoutDriftCategory::ColorMismatch,
                        severity: LayoutDriftSeverity::Warning,
                        region_px: Some(union_r),
                        kind: LayoutDriftKind::ColorMismatch {
                            element_kind: "tableCellFill".to_string(),
                            label,
                            expected: rf,
                            actual: cf,
                            delta_e2000: de,
                        },
                        summary_en,
                        summary_ko,
                    },
                );
            }
        }
    }

    for (&key, c) in &cand_map {
        if !ref_map.contains_key(&key) {
            let summary_en = format!(
                "Unexpected extra table cell: {}[r{}, c{}]",
                c.table_id, c.row, c.col
            );
            let summary_ko = format!(
                "예상치 못한 표 셀이 추가되었습니다: {}[{}행 {}열]",
                c.table_id,
                c.row + 1,
                c.col + 1
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::TableCellMissingOrExtra,
                    severity: LayoutDriftSeverity::Error,
                    region_px: Some(c.rect),
                    kind: LayoutDriftKind::TableCellMissingOrExtra {
                        table_id: c.table_id.clone(),
                        row: c.row,
                        col: c.col,
                        is_missing: false,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }
    }
}

/// Compare positioned image boxes by ID / IoU / content hash.
fn diff_images(
    page_index: usize,
    ref_images: &[LayoutImageBox],
    cand_images: &[LayoutImageBox],
    cfg: &LayoutStructDiffConfig,
    items: &mut Vec<LayoutDriftItem>,
) {
    let mut matched_cand = vec![false; cand_images.len()];

    for r in ref_images {
        let best = cand_images
            .iter()
            .enumerate()
            .filter(|(i, _)| !matched_cand[*i])
            .max_by(|(_, a), (_, b)| {
                let score = |c: &LayoutImageBox| -> f64 {
                    let id_s = if !r.id.is_empty() && r.id == c.id {
                        2.0
                    } else {
                        0.0
                    };
                    let hash_s = if r.content_hash != 0 && r.content_hash == c.content_hash {
                        1.0
                    } else {
                        0.0
                    };
                    id_s + hash_s + rect_iou(r.rect, c.rect)
                };
                score(a).total_cmp(&score(b))
            });

        let Some((ci, c)) = best.filter(|(_, c)| {
            (!r.id.is_empty() && r.id == c.id)
                || (r.content_hash != 0 && r.content_hash == c.content_hash)
                || rect_iou(r.rect, c.rect) > 0.1
        }) else {
            let empty_rect = RectPx {
                x: r.rect.x,
                y: r.rect.y,
                width: 0.0,
                height: 0.0,
            };
            let summary_en = format!(
                "Image \"{}\" missing (expected {:.1}x{:.1} at ({:.1}, {:.1}))",
                r.id, r.rect.width, r.rect.height, r.rect.x, r.rect.y
            );
            let summary_ko = format!(
                "이미지 \"{}\"이(가) 누락되었습니다 (예상 크기 {:.1}x{:.1}, 위치 ({:.1}, {:.1}))",
                r.id, r.rect.width, r.rect.height, r.rect.x, r.rect.y
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::ImageGeometryDrift,
                    severity: LayoutDriftSeverity::Critical,
                    region_px: Some(r.rect),
                    kind: LayoutDriftKind::ImageGeometryDrift {
                        image_id: r.id.clone(),
                        expected_rect: r.rect,
                        actual_rect: empty_rect,
                        content_hash_changed: true,
                    },
                    summary_en,
                    summary_ko,
                },
            );
            continue;
        };

        matched_cand[ci] = true;
        let dx = (c.rect.x - r.rect.x).abs();
        let dy = (c.rect.y - r.rect.y).abs();
        let dw = (c.rect.width - r.rect.width).abs();
        let dh = (c.rect.height - r.rect.height).abs();
        let hash_changed =
            r.content_hash != 0 && c.content_hash != 0 && r.content_hash != c.content_hash;

        if dx > cfg.geometry_tolerance_px
            || dy > cfg.geometry_tolerance_px
            || dw > cfg.geometry_tolerance_px
            || dh > cfg.geometry_tolerance_px
            || hash_changed
        {
            let summary_en = format!(
                "Image \"{}\" drifted: rect ({:.1},{:.1},{:.1}x{:.1}) -> ({:.1},{:.1},{:.1}x{:.1}){}",
                r.id,
                r.rect.x,
                r.rect.y,
                r.rect.width,
                r.rect.height,
                c.rect.x,
                c.rect.y,
                c.rect.width,
                c.rect.height,
                if hash_changed {
                    " [content hash changed]"
                } else {
                    ""
                }
            );
            let summary_ko = format!(
                "이미지 \"{}\" 위치/크기 편차: ({:.1},{:.1},{:.1}x{:.1}) -> ({:.1},{:.1},{:.1}x{:.1}){}",
                r.id,
                r.rect.x,
                r.rect.y,
                r.rect.width,
                r.rect.height,
                c.rect.x,
                c.rect.y,
                c.rect.width,
                c.rect.height,
                if hash_changed {
                    " [이미지 데이터 변경]"
                } else {
                    ""
                }
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::ImageGeometryDrift,
                    severity: if hash_changed {
                        LayoutDriftSeverity::Error
                    } else {
                        LayoutDriftSeverity::Warning
                    },
                    region_px: Some(rect_union(r.rect, c.rect)),
                    kind: LayoutDriftKind::ImageGeometryDrift {
                        image_id: r.id.clone(),
                        expected_rect: r.rect,
                        actual_rect: c.rect,
                        content_hash_changed: hash_changed,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }
    }
}

/// Compare vector shape rects and solid fill/stroke colors.
fn diff_shapes(
    page_index: usize,
    ref_shapes: &[LayoutShapeBox],
    cand_shapes: &[LayoutShapeBox],
    cfg: &LayoutStructDiffConfig,
    items: &mut Vec<LayoutDriftItem>,
) {
    let mut matched_cand = vec![false; cand_shapes.len()];
    for r in ref_shapes {
        let best = cand_shapes
            .iter()
            .enumerate()
            .filter(|(i, _)| !matched_cand[*i])
            .max_by(|(_, a), (_, b)| {
                let score = |c: &LayoutShapeBox| -> f64 {
                    let id_s = if !r.id.is_empty() && r.id == c.id {
                        2.0
                    } else {
                        0.0
                    };
                    id_s + rect_iou(r.rect, c.rect)
                };
                score(a).total_cmp(&score(b))
            });

        let Some((ci, c)) = best
            .filter(|(_, c)| (!r.id.is_empty() && r.id == c.id) || rect_iou(r.rect, c.rect) > 0.25)
        else {
            continue;
        };
        matched_cand[ci] = true;

        let union_r = rect_union(r.rect, c.rect);
        let moved = (c.rect.x - r.rect.x).abs() > cfg.geometry_tolerance_px
            || (c.rect.y - r.rect.y).abs() > cfg.geometry_tolerance_px
            || (c.rect.width - r.rect.width).abs() > cfg.geometry_tolerance_px
            || (c.rect.height - r.rect.height).abs() > cfg.geometry_tolerance_px;
        if moved {
            let summary_en = format!(
                "Shape \"{}\" ({}) rect drifted: ({:.1},{:.1},{:.1}x{:.1}) -> ({:.1},{:.1},{:.1}x{:.1})",
                r.id,
                r.kind,
                r.rect.x,
                r.rect.y,
                r.rect.width,
                r.rect.height,
                c.rect.x,
                c.rect.y,
                c.rect.width,
                c.rect.height
            );
            let summary_ko = format!(
                "도형 \"{}\" ({}) 영역 편차: ({:.1},{:.1},{:.1}x{:.1}) -> ({:.1},{:.1},{:.1}x{:.1})",
                r.id,
                r.kind,
                r.rect.x,
                r.rect.y,
                r.rect.width,
                r.rect.height,
                c.rect.x,
                c.rect.y,
                c.rect.width,
                c.rect.height
            );
            push_item(
                items,
                LayoutDriftItem {
                    page_index,
                    category: LayoutDriftCategory::ShapeGeometryDrift,
                    severity: LayoutDriftSeverity::Warning,
                    region_px: Some(union_r),
                    kind: LayoutDriftKind::ShapeGeometryDrift {
                        shape_id: r.id.clone(),
                        expected_rect: r.rect,
                        actual_rect: c.rect,
                    },
                    summary_en,
                    summary_ko,
                },
            );
        }

        if let (Some(rf), Some(cf)) = (r.fill_color, c.fill_color) {
            let de = ciede2000_paint_color(rf, cf);
            if de > cfg.color_delta_e_tolerance {
                let summary_en = format!(
                    "Shape \"{}\" fill color mismatch: {} -> {} (dE00 = {:.2})",
                    r.id,
                    rf.to_css(),
                    cf.to_css(),
                    de
                );
                let summary_ko = format!(
                    "도형 \"{}\"의 채우기 색상이 일치하지 않습니다: {} -> {} (dE00 = {:.2})",
                    r.id,
                    rf.to_css(),
                    cf.to_css(),
                    de
                );
                push_item(
                    items,
                    LayoutDriftItem {
                        page_index,
                        category: LayoutDriftCategory::ColorMismatch,
                        severity: LayoutDriftSeverity::Warning,
                        region_px: Some(union_r),
                        kind: LayoutDriftKind::ColorMismatch {
                            element_kind: "shapeFill".to_string(),
                            label: r.id.clone(),
                            expected: rf,
                            actual: cf,
                            delta_e2000: de,
                        },
                        summary_en,
                        summary_ko,
                    },
                );
            }
        }
    }
}

/// Compare two single-page [`LayoutPageSnapshot`] trees and produce a bilingual root-cause report.
pub fn diff_layout_pages(
    reference: &LayoutPageSnapshot,
    candidate: &LayoutPageSnapshot,
    config: &LayoutStructDiffConfig,
) -> LayoutStructDiffReport {
    let mut items = Vec::new();
    let page_index = reference.page_index;

    if (candidate.width_px - reference.width_px).abs() > config.page_dimension_tolerance_px
        || (candidate.height_px - reference.height_px).abs() > config.page_dimension_tolerance_px
    {
        let summary_en = format!(
            "Page {} dimensions changed: {:.1}x{:.1}px -> {:.1}x{:.1}px",
            page_index + 1,
            reference.width_px,
            reference.height_px,
            candidate.width_px,
            candidate.height_px
        );
        let summary_ko = format!(
            "{}쪽 페이지 크기가 변경되었습니다: {:.1}x{:.1}px -> {:.1}x{:.1}px",
            page_index + 1,
            reference.width_px,
            reference.height_px,
            candidate.width_px,
            candidate.height_px
        );
        push_item(
            &mut items,
            LayoutDriftItem {
                page_index,
                category: LayoutDriftCategory::PageDimensionDrift,
                severity: LayoutDriftSeverity::Error,
                region_px: Some(RectPx {
                    x: 0.0,
                    y: 0.0,
                    width: reference.width_px.max(candidate.width_px),
                    height: reference.height_px.max(candidate.height_px),
                }),
                kind: LayoutDriftKind::PageDimensionDrift {
                    page_index,
                    expected_w: reference.width_px,
                    expected_h: reference.height_px,
                    actual_w: candidate.width_px,
                    actual_h: candidate.height_px,
                },
                summary_en,
                summary_ko,
            },
        );
    }

    diff_text_runs(
        page_index,
        &reference.text_runs,
        &candidate.text_runs,
        config,
        &mut items,
    );
    diff_table_cells(
        page_index,
        &reference.table_cells,
        &candidate.table_cells,
        config,
        &mut items,
    );
    diff_images(
        page_index,
        &reference.images,
        &candidate.images,
        config,
        &mut items,
    );
    diff_shapes(
        page_index,
        &reference.shapes,
        &candidate.shapes,
        config,
        &mut items,
    );

    let mut category_counts = BTreeMap::new();
    for item in &items {
        *category_counts
            .entry(item.category.label_en().to_string())
            .or_insert(0) += 1;
    }

    LayoutStructDiffReport {
        reference_page_count: 1,
        candidate_page_count: 1,
        items,
        category_counts,
    }
}

/// Compare two multi-page [`LayoutDocumentSnapshot`] trees including `PageCountDelta`.
pub fn diff_layout_documents(
    reference: &LayoutDocumentSnapshot,
    candidate: &LayoutDocumentSnapshot,
    config: &LayoutStructDiffConfig,
) -> LayoutStructDiffReport {
    let mut items = Vec::new();
    let ref_n = reference.pages.len();
    let cand_n = candidate.pages.len();

    if ref_n != cand_n {
        let delta = cand_n as isize - ref_n as isize;
        let summary_en = format!(
            "Document page count changed: {} -> {} page(s) ({:+})",
            ref_n, cand_n, delta
        );
        let summary_ko = format!(
            "문서 전체 페이지 수가 변경되었습니다: {}쪽 -> {}쪽 ({:+})",
            ref_n, cand_n, delta
        );
        push_item(
            &mut items,
            LayoutDriftItem {
                page_index: ref_n.min(cand_n),
                category: LayoutDriftCategory::PageCountDelta,
                severity: LayoutDriftSeverity::Critical,
                region_px: None,
                kind: LayoutDriftKind::PageCountDelta {
                    expected_pages: ref_n,
                    actual_pages: cand_n,
                },
                summary_en,
                summary_ko,
            },
        );
    }

    let common = ref_n.min(cand_n);
    for i in 0..common {
        let page_rep = diff_layout_pages(&reference.pages[i], &candidate.pages[i], config);
        items.extend(page_rep.items);
    }

    let mut category_counts = BTreeMap::new();
    for item in &items {
        *category_counts
            .entry(item.category.label_en().to_string())
            .or_insert(0) += 1;
    }

    LayoutStructDiffReport {
        reference_page_count: ref_n,
        candidate_page_count: cand_n,
        items,
        category_counts,
    }
}

// ============================================================================
// Pixel-Region <-> Structural Root-Cause Correlator
// ============================================================================

/// Spatial correlation linking a pixel-diff [`DiffRegion`] to overlapping structural root causes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionRootCauseCorrelation {
    /// 1-based [`DiffRegion::id`] rank.
    pub region_id: usize,
    /// Bounding box of the pixel diff region.
    pub region_rect: RectPx,
    /// Indices into [`LayoutStructDiffReport::items`] intersecting this region.
    pub matched_item_indices: Vec<usize>,
    /// Distinct structural categories overlapping this pixel diff region.
    pub categories: Vec<LayoutDriftCategory>,
    /// Synthesized English root-cause explanation for this visual box.
    pub explanation_en: String,
    /// Synthesized Korean root-cause explanation for this visual box.
    pub explanation_ko: String,
}

/// Correlate clustered pixel [`DiffRegion`]s with structural [`LayoutStructDiffReport`] diagnostics
/// so every red bounding box on the visual report explains *why* those pixels changed.
pub fn correlate_regions_with_layout_diffs(
    regions: &[DiffRegion],
    struct_report: &LayoutStructDiffReport,
    spatial_pad_px: f64,
) -> Vec<RegionRootCauseCorrelation> {
    let pad = if spatial_pad_px.is_finite() && spatial_pad_px >= 0.0 {
        spatial_pad_px
    } else {
        4.0
    };

    regions
        .iter()
        .map(|reg| {
            let mut matched = Vec::new();
            let mut cats = Vec::new();

            for (idx, item) in struct_report.items.iter().enumerate() {
                if let Some(rect) = item.region_px
                    && reg.intersects_rect(rect, pad)
                {
                    matched.push(idx);
                    if !cats.contains(&item.category) {
                        cats.push(item.category);
                    }
                }
            }

            let (explanation_en, explanation_ko) = if matched.is_empty() {
                (
                    format!(
                        "Region #{} ({}x{} at ({},{}), max dE={:.2}): raster-only diff ({}); no matching layout-box shift.",
                        reg.id,
                        reg.width,
                        reg.height,
                        reg.x,
                        reg.y,
                        reg.max_delta_e,
                        reg.region_kind_hint.label_en()
                    ),
                    format!(
                        "영역 #{} ({}x{}, 위치 ({},{}), 최대 dE={:.2}): 래스터 렌더링 전용 차이 ({}); 구조적 박스 이동 없음.",
                        reg.id,
                        reg.width,
                        reg.height,
                        reg.x,
                        reg.y,
                        reg.max_delta_e,
                        reg.region_kind_hint.label_ko()
                    ),
                )
            } else {
                let en_causes: Vec<&str> = matched
                    .iter()
                    .take(3)
                    .map(|&i| struct_report.items[i].summary_en.as_str())
                    .collect();
                let ko_causes: Vec<&str> = matched
                    .iter()
                    .take(3)
                    .map(|&i| struct_report.items[i].summary_ko.as_str())
                    .collect();
                (
                    format!("Region #{}: {}", reg.id, en_causes.join(" | ")),
                    format!("영역 #{}: {}", reg.id, ko_causes.join(" | ")),
                )
            };

            RegionRootCauseCorrelation {
                region_id: reg.id,
                region_rect: reg.to_rect_px(),
                matched_item_indices: matched,
                categories: cats,
                explanation_en,
                explanation_ko,
            }
        })
        .collect()
}

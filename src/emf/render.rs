//! Unified vector/raster output sink (`PaintSink`), structured `MetafileScene` IR,
//! `PaintOp` emission, and clean-room SVG 1.1 exporter for WMF, EMF, and EMF+.

use crate::emf::dib::{DecodedDib, DibPngCache, Rop3MaskPairCompositor};
use crate::emf::gdi::{
    BkMode, GdiBrush, GdiClipState, GdiDcState, GdiPen, LineCap, LineJoin, PolyFillMode,
    path_bounding_box,
};
use crate::emf::path::rect_to_path;
use crate::paint::{HatchStyle, PaintOp, PathCmd};
use crate::units::ColorRef;
use std::fmt::Write as _;

/// Maximum number of emitted paint elements per metafile (DoS guard).
pub const MAX_PAINT_NODES: usize = 65_536;
/// Maximum cumulative encoded image bytes emitted per metafile (16 MiB DoS guard).
pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;

/// Structured fill style for `MetafileScene` SVG/IR export.
#[derive(Debug, Clone, PartialEq)]
pub enum SceneFill {
    Solid {
        color: ColorRef,
        alpha: f64,
    },
    Hatch {
        style: HatchStyle,
        fg: ColorRef,
        bg: Option<ColorRef>,
    },
    LinearGradient {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stops: Vec<(f64, ColorRef, f64)>,
    },
    Pattern {
        mime: String,
        data_base64: String,
        tile_w: f64,
        tile_h: f64,
    },
}

/// Structured stroke style for `MetafileScene` SVG/IR export.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneStroke {
    pub color: ColorRef,
    pub alpha: f64,
    pub width: f64,
    pub dash_array: Vec<f64>,
    pub cap: LineCap,
    pub join: LineJoin,
    pub miter_limit: f64,
}

/// High-fidelity vector/raster primitive recorded in `MetafileScene`.
#[derive(Debug, Clone, PartialEq)]
pub enum MetafileElement {
    Path {
        cmds: Vec<PathCmd>,
        fill: Option<SceneFill>,
        fill_rule: PolyFillMode,
        stroke: Option<SceneStroke>,
        clip: Option<GdiClipState>,
    },
    Ellipse {
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        fill: Option<SceneFill>,
        stroke: Option<SceneStroke>,
        clip: Option<GdiClipState>,
    },
    Image {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        mime: String,
        data_base64: String,
        clip: Option<GdiClipState>,
    },
    Text {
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
        alpha: f64,
        angle_deg: f64,
        clip: Option<GdiClipState>,
    },
}

/// Complete parsed metafile scene ready for Paint IR or SVG rendering.
#[derive(Debug, Clone, Default)]
pub struct MetafileScene {
    pub dest_x: f64,
    pub dest_y: f64,
    pub dest_w: f64,
    pub dest_h: f64,
    pub elements: Vec<MetafileElement>,
    pub paint_ops: Vec<PaintOp>,
}

impl MetafileScene {
    pub fn to_svg(&self) -> String {
        render_scene_to_svg(self)
    }

    pub fn into_paint_ops(self) -> Vec<PaintOp> {
        self.paint_ops
    }
}

/// Shared emission sink translating WMF / EMF / EMF+ primitives into balanced `PaintOp`s
/// and rich `MetafileScene` elements, managing PNG caching and ROP3 mask-pair compositing.
pub struct PaintSink {
    pub dest_x: f64,
    pub dest_y: f64,
    pub dest_w: f64,
    pub dest_h: f64,
    elements: Vec<MetafileElement>,
    ops: Vec<PaintOp>,
    active_clip_pushed: Option<(f64, f64, f64, f64)>,
    png_cache: DibPngCache,
    mask_compositor: Rop3MaskPairCompositor,
    total_image_bytes: usize,
}

impl PaintSink {
    pub fn new(dest_x: f64, dest_y: f64, dest_w: f64, dest_h: f64) -> Self {
        Self {
            dest_x,
            dest_y,
            dest_w,
            dest_h,
            elements: Vec::new(),
            ops: Vec::new(),
            active_clip_pushed: None,
            png_cache: DibPngCache::new(),
            mask_compositor: Rop3MaskPairCompositor::new(),
            total_image_bytes: 0,
        }
    }

    #[inline]
    pub fn budget_exhausted(&self) -> bool {
        self.elements.len() >= MAX_PAINT_NODES || self.ops.len() >= MAX_PAINT_NODES * 2
    }

    /// Synchronize the Paint IR `ClipRectPush`/`ClipPop` stack with the DC's active clip rect.
    pub fn sync_clip(&mut self, clip: &GdiClipState) {
        let desired = clip.rect;
        if self.active_clip_pushed == desired {
            return;
        }
        self.flush_pending_masks(clip);
        if self.active_clip_pushed.is_some() {
            self.ops.push(PaintOp::ClipPop);
            self.active_clip_pushed = None;
        }
        if let Some((x, y, w, h)) = desired {
            self.ops.push(PaintOp::ClipRectPush {
                x,
                y,
                width: w,
                height: h,
            });
            self.active_clip_pushed = Some((x, y, w, h));
        }
    }

    /// Flush any pending `SRCAND` mask blit that was not paired with `SRCPAINT`.
    pub fn flush_pending_masks(&mut self, clip: &GdiClipState) {
        if let Some(pending) = self.mask_compositor.take_pending() {
            self.emit_decoded_dib_direct(
                pending.x,
                pending.y,
                pending.width,
                pending.height,
                &pending.mask,
                clip,
            );
        }
    }

    /// Merge elements and paint ops from a nested metafile scene (e.g., WMF embedded EMF or EMF+ Metafile image).
    pub fn merge_scene(&mut self, scene: MetafileScene) {
        for el in scene.elements {
            if self.elements.len() >= MAX_PAINT_NODES {
                break;
            }
            self.elements.push(el);
        }
        for op in scene.paint_ops {
            if self.ops.len() >= MAX_PAINT_NODES * 2 {
                break;
            }
            self.ops.push(op);
        }
    }

    /// Finalize the sink, flushing pending masks and popping any open clip rect.
    pub fn finish(mut self) -> MetafileScene {
        let empty_clip = GdiClipState::default();
        self.flush_pending_masks(&empty_clip);
        if self.active_clip_pushed.is_some() {
            self.ops.push(PaintOp::ClipPop);
            self.active_clip_pushed = None;
        }
        MetafileScene {
            dest_x: self.dest_x,
            dest_y: self.dest_y,
            dest_w: self.dest_w,
            dest_h: self.dest_h,
            elements: self.elements,
            paint_ops: self.ops,
        }
    }

    /// Resolve a GDI brush into a `SceneFill`.
    fn brush_to_scene_fill(
        &mut self,
        brush: &GdiBrush,
        bk_mode: BkMode,
        bk_color: ColorRef,
    ) -> Option<SceneFill> {
        match brush {
            GdiBrush::Null => None,
            GdiBrush::Solid(c) => Some(SceneFill::Solid {
                color: *c,
                alpha: 1.0,
            }),
            GdiBrush::Hatched { style, color } => Some(SceneFill::Hatch {
                style: *style,
                fg: *color,
                bg: (bk_mode == BkMode::Opaque).then_some(bk_color),
            }),
            GdiBrush::Pattern { bitmap } => {
                let dib = DecodedDib::from_rgba_bitmap(bitmap);
                let b64 = self.png_cache.encode_base64(&dib)?;
                Some(SceneFill::Pattern {
                    mime: "image/png".to_string(),
                    data_base64: b64,
                    tile_w: f64::from(bitmap.width.max(1)),
                    tile_h: f64::from(bitmap.height.max(1)),
                })
            }
            GdiBrush::DcColor => Some(SceneFill::Solid {
                color: ColorRef::WHITE,
                alpha: 1.0,
            }),
        }
    }

    fn pen_to_scene_stroke(
        pen: &GdiPen,
        color: ColorRef,
        stroke_width: f64,
        miter_limit: f64,
    ) -> SceneStroke {
        SceneStroke {
            color,
            alpha: 1.0,
            width: stroke_width,
            dash_array: pen.dash_array.clone(),
            cap: pen.end_cap,
            join: pen.line_join,
            miter_limit,
        }
    }

    /// Compute scaled stroke width in output pixels (0-width cosmetic pens render as hairline).
    pub fn compute_stroke_width(pen: &GdiPen, scale: f64) -> f64 {
        if pen.width <= 0.0 || (!pen.is_geometric && pen.width <= 1.0) {
            (pen.width.max(1.0) * scale).max(0.75)
        } else {
            (pen.width * scale).max(0.75)
        }
    }

    /// Emit a single stroked line segment (`MoveTo`/`LineTo`).
    pub fn emit_line(
        &mut self,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        dc: &GdiDcState,
        stroke_scale: f64,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let Some(color) = dc.resolved_pen_color() else {
            return;
        };
        self.flush_pending_masks(&dc.clip);
        self.sync_clip(&dc.clip);
        let width = Self::compute_stroke_width(&dc.pen, stroke_scale);
        self.ops.push(PaintOp::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            width,
            color,
            style: dc.pen.style,
        });
        let cmds = vec![
            PathCmd::MoveTo { x: x1, y: y1 },
            PathCmd::LineTo { x: x2, y: y2 },
        ];
        self.elements.push(MetafileElement::Path {
            cmds,
            fill: None,
            fill_rule: dc.poly_fill_mode,
            stroke: Some(Self::pen_to_scene_stroke(
                &dc.pen,
                color,
                width,
                dc.miter_limit,
            )),
            clip: dc.clip.is_active().then(|| dc.clip.clone()),
        });
    }

    /// Emit a filled and/or stroked axis-aligned rectangle (`Rectangle`, `PatBlt`, etc.).
    #[allow(clippy::too_many_arguments)]
    pub fn emit_rect(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        dc: &GdiDcState,
        stroke_scale: f64,
        do_fill: bool,
        do_stroke: bool,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let rx = x.min(x + w);
        let ry = y.min(y + h);
        let rw = w.abs();
        let rh = h.abs();
        self.flush_pending_masks(&dc.clip);
        self.sync_clip(&dc.clip);

        let brush = dc.resolved_brush();
        let scene_fill = if do_fill {
            self.brush_to_scene_fill(&brush, dc.bk_mode, dc.bk_color)
        } else {
            None
        };

        if do_fill {
            match &brush {
                GdiBrush::Null => {}
                GdiBrush::Solid(fc) => {
                    self.ops.push(PaintOp::FillRect {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                        color: *fc,
                    });
                }
                GdiBrush::Hatched { style, color } => {
                    self.ops.push(PaintOp::FillHatch {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                        style: *style,
                        fg: *color,
                        bg: (dc.bk_mode == BkMode::Opaque).then_some(dc.bk_color),
                    });
                }
                GdiBrush::Pattern { bitmap } => {
                    let dib = DecodedDib::from_rgba_bitmap(bitmap);
                    self.emit_decoded_dib_direct(rx, ry, rw, rh, &dib, &dc.clip);
                }
                GdiBrush::DcColor => {
                    self.ops.push(PaintOp::FillRect {
                        x: rx,
                        y: ry,
                        width: rw,
                        height: rh,
                        color: dc.dc_brush_color,
                    });
                }
            }
        }

        let scene_stroke = if do_stroke {
            dc.resolved_pen_color().map(|color| {
                let width = Self::compute_stroke_width(&dc.pen, stroke_scale);
                let cmds = rect_to_path(rx, ry, rw, rh);
                self.ops.push(PaintOp::StrokePath { cmds, width, color });
                Self::pen_to_scene_stroke(&dc.pen, color, width, dc.miter_limit)
            })
        } else {
            None
        };

        if scene_fill.is_some() || scene_stroke.is_some() {
            self.elements.push(MetafileElement::Path {
                cmds: rect_to_path(rx, ry, rw, rh),
                fill: scene_fill,
                fill_rule: dc.poly_fill_mode,
                stroke: scene_stroke,
                clip: dc.clip.is_active().then(|| dc.clip.clone()),
            });
        }
    }

    /// Emit a solid-filled rectangle (used for `WHITENESS`/`BLACKNESS`/`SetPixel`/`ETO_OPAQUE`/`Clear`).
    #[allow(clippy::too_many_arguments)]
    pub fn emit_solid_rect(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        color: ColorRef,
        alpha: f64,
        clip: &GdiClipState,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let rx = x.min(x + w);
        let ry = y.min(y + h);
        let rw = w.abs();
        let rh = h.abs();
        self.flush_pending_masks(clip);
        self.sync_clip(clip);
        self.ops.push(PaintOp::FillRect {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            color,
        });
        self.elements.push(MetafileElement::Path {
            cmds: rect_to_path(rx, ry, rw, rh),
            fill: Some(SceneFill::Solid { color, alpha }),
            fill_rule: PolyFillMode::Alternate,
            stroke: None,
            clip: clip.is_active().then(|| clip.clone()),
        });
    }

    /// Emit a filled and/or stroked ellipse (`Ellipse` / EMF+ `FillEllipse`/`DrawEllipse`).
    pub fn emit_ellipse(
        &mut self,
        cx: f64,
        cy: f64,
        rx: f64,
        ry: f64,
        dc: &GdiDcState,
        stroke_scale: f64,
    ) {
        if self.budget_exhausted() {
            return;
        }
        self.flush_pending_masks(&dc.clip);
        self.sync_clip(&dc.clip);
        let brush = dc.resolved_brush();
        let fill_color = match &brush {
            GdiBrush::Solid(c) => Some(*c),
            GdiBrush::Hatched { color, .. } => Some(*color),
            GdiBrush::DcColor => Some(dc.dc_brush_color),
            GdiBrush::Null | GdiBrush::Pattern { .. } => None,
        };
        let stroke_color = dc.resolved_pen_color();
        let stroke_w = Self::compute_stroke_width(&dc.pen, stroke_scale);
        self.ops.push(PaintOp::DrawEllipse {
            cx,
            cy,
            rx: rx.abs(),
            ry: ry.abs(),
            fill: fill_color,
            stroke: stroke_color,
            stroke_width: stroke_w,
        });
        let scene_fill = self.brush_to_scene_fill(&brush, dc.bk_mode, dc.bk_color);
        let scene_stroke =
            stroke_color.map(|c| Self::pen_to_scene_stroke(&dc.pen, c, stroke_w, dc.miter_limit));
        self.elements.push(MetafileElement::Ellipse {
            cx,
            cy,
            rx: rx.abs(),
            ry: ry.abs(),
            fill: scene_fill,
            stroke: scene_stroke,
            clip: dc.clip.is_active().then(|| dc.clip.clone()),
        });
    }

    /// Emit an arbitrary vector path with DC brush fill and/or DC pen stroke.
    pub fn emit_path(
        &mut self,
        cmds: Vec<PathCmd>,
        dc: &GdiDcState,
        stroke_scale: f64,
        do_fill: bool,
        do_stroke: bool,
    ) {
        if cmds.is_empty() || self.budget_exhausted() {
            return;
        }
        self.flush_pending_masks(&dc.clip);
        self.sync_clip(&dc.clip);
        let brush = dc.resolved_brush();
        let scene_fill = if do_fill {
            self.brush_to_scene_fill(&brush, dc.bk_mode, dc.bk_color)
        } else {
            None
        };

        if do_fill {
            match &brush {
                GdiBrush::Null => {}
                GdiBrush::Solid(fc) => {
                    self.ops.push(PaintOp::FillPath {
                        cmds: cmds.clone(),
                        color: *fc,
                    });
                }
                GdiBrush::Hatched { style, color } => {
                    if let Some((bx, by, bw, bh)) = path_bounding_box(&cmds) {
                        self.ops.push(PaintOp::FillHatch {
                            x: bx,
                            y: by,
                            width: bw,
                            height: bh,
                            style: *style,
                            fg: *color,
                            bg: (dc.bk_mode == BkMode::Opaque).then_some(dc.bk_color),
                        });
                    } else {
                        self.ops.push(PaintOp::FillPath {
                            cmds: cmds.clone(),
                            color: *color,
                        });
                    }
                }
                GdiBrush::Pattern { bitmap } => {
                    if let Some((bx, by, bw, bh)) = path_bounding_box(&cmds) {
                        let dib = DecodedDib::from_rgba_bitmap(bitmap);
                        self.emit_decoded_dib_direct(bx, by, bw, bh, &dib, &dc.clip);
                    }
                }
                GdiBrush::DcColor => {
                    self.ops.push(PaintOp::FillPath {
                        cmds: cmds.clone(),
                        color: dc.dc_brush_color,
                    });
                }
            }
        }

        let scene_stroke = if do_stroke {
            dc.resolved_pen_color().map(|color| {
                let width = Self::compute_stroke_width(&dc.pen, stroke_scale);
                self.ops.push(PaintOp::StrokePath {
                    cmds: cmds.clone(),
                    width,
                    color,
                });
                Self::pen_to_scene_stroke(&dc.pen, color, width, dc.miter_limit)
            })
        } else {
            None
        };

        if scene_fill.is_some() || scene_stroke.is_some() {
            self.elements.push(MetafileElement::Path {
                cmds,
                fill: scene_fill,
                fill_rule: dc.poly_fill_mode,
                stroke: scene_stroke,
                clip: dc.clip.is_active().then(|| dc.clip.clone()),
            });
        }
    }

    /// Emit a path with explicit `SceneFill` and/or `SceneStroke` (used by EMF+ & GradientFill).
    pub fn emit_styled_path(
        &mut self,
        cmds: Vec<PathCmd>,
        fill: Option<SceneFill>,
        fill_rule: PolyFillMode,
        stroke: Option<SceneStroke>,
        clip: &GdiClipState,
    ) {
        if cmds.is_empty() || self.budget_exhausted() {
            return;
        }
        self.flush_pending_masks(clip);
        self.sync_clip(clip);

        if let Some(ref f) = fill {
            match f {
                SceneFill::Solid { color, .. } => {
                    self.ops.push(PaintOp::FillPath {
                        cmds: cmds.clone(),
                        color: *color,
                    });
                }
                SceneFill::Hatch { style, fg, bg } => {
                    if let Some((bx, by, bw, bh)) = path_bounding_box(&cmds) {
                        self.ops.push(PaintOp::FillHatch {
                            x: bx,
                            y: by,
                            width: bw,
                            height: bh,
                            style: *style,
                            fg: *fg,
                            bg: *bg,
                        });
                    }
                }
                SceneFill::LinearGradient {
                    x1,
                    y1,
                    x2,
                    y2,
                    stops,
                } => {
                    if let Some((bx, by, bw, bh)) = path_bounding_box(&cmds) {
                        let angle_deg = (y2 - y1).atan2(x2 - x1).to_degrees();
                        let ir_stops: Vec<(f64, ColorRef)> =
                            stops.iter().map(|(o, c, _)| (*o, *c)).collect();
                        self.ops.push(PaintOp::FillGradient {
                            x: bx,
                            y: by,
                            width: bw,
                            height: bh,
                            angle_deg,
                            stops: ir_stops,
                        });
                    }
                }
                SceneFill::Pattern {
                    mime, data_base64, ..
                } => {
                    if let Some((bx, by, bw, bh)) = path_bounding_box(&cmds) {
                        self.ops.push(PaintOp::DrawImage {
                            x: bx,
                            y: by,
                            width: bw,
                            height: bh,
                            mime: mime.clone(),
                            data_base64: data_base64.clone(),
                        });
                    }
                }
            }
        }

        if let Some(ref s) = stroke {
            self.ops.push(PaintOp::StrokePath {
                cmds: cmds.clone(),
                width: s.width.max(0.5),
                color: s.color,
            });
        }

        if fill.is_some() || stroke.is_some() {
            self.elements.push(MetafileElement::Path {
                cmds,
                fill,
                fill_rule,
                stroke,
                clip: clip.is_active().then(|| clip.clone()),
            });
        }
    }

    /// Emit a linear gradient fill over a rectangle (`EMR_GRADIENTFILL` H/V or EMF+ LinearGradient).
    #[allow(clippy::too_many_arguments)]
    pub fn emit_linear_gradient_rect(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stops: Vec<(f64, ColorRef, f64)>,
        clip: &GdiClipState,
    ) {
        if self.budget_exhausted() || stops.is_empty() {
            return;
        }
        let rx = x.min(x + w);
        let ry = y.min(y + h);
        let rw = w.abs();
        let rh = h.abs();
        self.flush_pending_masks(clip);
        self.sync_clip(clip);

        let angle_deg = (y2 - y1).atan2(x2 - x1).to_degrees();
        let ir_stops: Vec<(f64, ColorRef)> = stops.iter().map(|(o, c, _)| (*o, *c)).collect();
        self.ops.push(PaintOp::FillGradient {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            angle_deg,
            stops: ir_stops,
        });
        self.elements.push(MetafileElement::Path {
            cmds: rect_to_path(rx, ry, rw, rh),
            fill: Some(SceneFill::LinearGradient {
                x1,
                y1,
                x2,
                y2,
                stops,
            }),
            fill_rule: PolyFillMode::Alternate,
            stroke: None,
            clip: clip.is_active().then(|| clip.clone()),
        });
    }

    /// Submit a DIB blit with ternary ROP3 (supports `SRCAND` + `SRCPAINT` transparent sprite compositing).
    #[allow(clippy::too_many_arguments)]
    pub fn emit_dib_rop3(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        rop3: u32,
        dib: DecodedDib,
        clip: &GdiClipState,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let rx = x.min(x + w);
        let ry = y.min(y + h);
        let rw = w.abs();
        let rh = h.abs();
        let ready = self.mask_compositor.push_blit(rx, ry, rw, rh, rop3, dib);
        for (ix, iy, iw, ih, img) in ready {
            self.emit_decoded_dib_direct(ix, iy, iw, ih, &img, clip);
        }
    }

    /// Emit a decoded RGBA image directly (bypassing ROP3 mask compositor).
    pub fn emit_decoded_dib_direct(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        dib: &DecodedDib,
        clip: &GdiClipState,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let Some(b64) = self.png_cache.encode_base64(dib) else {
            return;
        };
        if self.total_image_bytes.saturating_add(b64.len()) > MAX_IMAGE_BYTES {
            return;
        }
        self.total_image_bytes += b64.len();
        self.emit_encoded_image(x, y, w, h, "image/png", b64, clip);
    }

    /// Emit an already-encoded image (PNG/JPEG/GIF/etc. from EMF+ `ImageDataTypeBitmap`).
    #[allow(clippy::too_many_arguments)]
    pub fn emit_encoded_image(
        &mut self,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        mime: &str,
        data_base64: String,
        clip: &GdiClipState,
    ) {
        if self.budget_exhausted() {
            return;
        }
        let rx = x.min(x + w);
        let ry = y.min(y + h);
        let rw = w.abs();
        let rh = h.abs();
        self.sync_clip(clip);
        self.ops.push(PaintOp::DrawImage {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            mime: mime.to_string(),
            data_base64: data_base64.clone(),
        });
        self.elements.push(MetafileElement::Image {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            mime: mime.to_string(),
            data_base64,
            clip: clip.is_active().then(|| clip.clone()),
        });
    }

    /// Emit positioned GDI text honoring `text_align` (`TA_TOP` default!), `bk_mode`,
    /// `ETO_OPAQUE`/`ETO_CLIPPED`, optional `Dx` per-glyph advances, and escapement rotation.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_gdi_text(
        &mut self,
        anchor_x: f64,
        anchor_y: f64,
        text: &str,
        dc: &GdiDcState,
        font_size_px: f64,
        extra_angle_deg: f64,
        eto_rect: Option<(f64, f64, f64, f64)>,
        eto_opaque: bool,
        eto_clipped: bool,
        dx_advances_px: Option<&[f64]>,
    ) -> f64 {
        if self.budget_exhausted() {
            return 0.0;
        }
        self.flush_pending_masks(&dc.clip);

        // Apply ETO_OPAQUE background rectangle even if string is empty
        if eto_opaque && let Some((ox, oy, ow, oh)) = eto_rect {
            self.emit_solid_rect(ox, oy, ow, oh, dc.bk_color, 1.0, &dc.clip);
        }

        if text.is_empty() {
            return 0.0;
        }

        let size_px = font_size_px.abs().clamp(4.0, 512.0);
        let ascent = size_px * 0.80;
        let descent = size_px * 0.20;

        // Estimate run width (or sum Dx advances if supplied)
        let total_w = if let Some(dx) = dx_advances_px
            && !dx.is_empty()
        {
            dx.iter().copied().sum::<f64>().abs().max(size_px * 0.5)
        } else {
            estimate_text_width_px(text, size_px)
        };

        // Horizontal alignment
        let x_left = if dc.text_align.is_center() {
            anchor_x - total_w * 0.5
        } else if dc.text_align.is_right() {
            anchor_x - total_w
        } else {
            anchor_x
        };

        // Vertical alignment: TA_TOP is the GDI default (y = top edge -> baseline = y + ascent)
        let baseline_y = if dc.text_align.is_baseline() {
            anchor_y
        } else if dc.text_align.is_bottom() {
            anchor_y - descent
        } else {
            anchor_y + ascent
        };

        let mut effective_clip = dc.clip.clone();
        if eto_clipped && let Some((cx, cy, cw, ch)) = eto_rect {
            effective_clip.intersect_rect(cx, cy, cw, ch);
        }

        if dc.bk_mode == BkMode::Opaque && !eto_opaque {
            self.emit_solid_rect(
                x_left,
                baseline_y - ascent,
                total_w,
                ascent + descent,
                dc.bk_color,
                1.0,
                &effective_clip,
            );
        }

        let angle_deg = dc.font.rotation_cw_deg() + extra_angle_deg;
        let bold = dc.font.is_bold();
        let italic = dc.font.italic;
        let underline = dc.font.underline;
        let strikeout = dc.font.strikeout;
        let family = if dc.font.face_name.is_empty() {
            "sans-serif".to_string()
        } else {
            dc.font.face_name.clone()
        };

        // If Dx advance array is present and has > 1 entries, position each glyph explicitly!
        if let Some(dx) = dx_advances_px
            && dx.len() > 1
        {
            let rad = angle_deg.to_radians();
            let (sin_a, cos_a) = rad.sin_cos();
            let mut offset = 0.0;
            for (idx, ch) in text.chars().enumerate() {
                let adv = dx.get(idx).copied().unwrap_or(size_px * 0.55);
                let gx = x_left + offset * cos_a;
                let gy = baseline_y + offset * sin_a;
                let ch_str = ch.to_string();
                self.emit_text_direct(
                    gx,
                    gy,
                    &ch_str,
                    &family,
                    size_px,
                    bold,
                    italic,
                    underline,
                    strikeout,
                    dc.text_color,
                    1.0,
                    adv.abs().max(size_px * 0.3),
                    angle_deg,
                    &effective_clip,
                );
                offset += adv;
            }
        } else {
            self.emit_text_direct(
                x_left,
                baseline_y,
                text,
                &family,
                size_px,
                bold,
                italic,
                underline,
                strikeout,
                dc.text_color,
                1.0,
                total_w,
                angle_deg,
                &effective_clip,
            );
        }

        // Restore DC clip if ETO_CLIPPED temporarily tightened it
        if eto_clipped {
            self.sync_clip(&dc.clip);
        }

        total_w
    }

    /// Emit a single text run directly to `PaintOp` and `MetafileScene`.
    #[allow(clippy::too_many_arguments)]
    pub fn emit_text_direct(
        &mut self,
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
        alpha: f64,
        width_px: f64,
        angle_deg: f64,
        clip: &GdiClipState,
    ) {
        if text.is_empty() || self.budget_exhausted() {
            return;
        }
        self.flush_pending_masks(clip);
        self.sync_clip(clip);

        if angle_deg.abs() > 0.05 {
            self.ops.push(PaintOp::RotatedTextRun {
                x,
                y,
                text: text.to_string(),
                font_family: font_family.to_string(),
                font_size_px,
                bold,
                italic,
                underline,
                strikeout,
                color,
                width_px,
                angle_deg,
            });
        } else {
            self.ops.push(PaintOp::TextRun {
                x,
                y,
                text: text.to_string(),
                font_family: font_family.to_string(),
                font_size_px,
                bold,
                italic,
                underline,
                strikeout,
                color,
                width_px,
            });
        }

        self.elements.push(MetafileElement::Text {
            x,
            y,
            text: text.to_string(),
            font_family: font_family.to_string(),
            font_size_px,
            bold,
            italic,
            underline,
            strikeout,
            color,
            alpha,
            angle_deg,
            clip: clip.is_active().then(|| clip.clone()),
        });
    }
}

/// Approximate text advance width in pixels for alignment / `TA_UPDATECP`.
pub fn estimate_text_width_px(text: &str, font_size_px: f64) -> f64 {
    let mut width = 0.0;
    for ch in text.chars() {
        let ratio = if ch.is_ascii() {
            match ch {
                ' ' | 'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '|' => 0.32,
                'm' | 'M' | 'w' | 'W' => 0.82,
                _ => 0.56,
            }
        } else {
            // East Asian / fullwidth glyphs
            0.96
        };
        width += font_size_px * ratio;
    }
    width.max(font_size_px * 0.3)
}

// ============================================================================
// Standalone SVG 1.1 Exporter
// ============================================================================

/// Render a `MetafileScene` into a self-contained SVG 1.1 document string.
pub fn render_scene_to_svg(scene: &MetafileScene) -> String {
    let w = scene.dest_w.abs().max(1.0);
    let h = scene.dest_h.abs().max(1.0);
    let mut defs = String::new();
    let mut body = String::new();
    let mut def_id = 0usize;

    let mut next_id = |prefix: &str| {
        def_id += 1;
        format!("{prefix}_{def_id}")
    };

    for el in &scene.elements {
        let clip_attr = match el {
            MetafileElement::Path { clip, .. }
            | MetafileElement::Ellipse { clip, .. }
            | MetafileElement::Image { clip, .. }
            | MetafileElement::Text { clip, .. } => clip.as_ref().and_then(|c| {
                let id = next_id("clip");
                if emit_svg_clip_def(&mut defs, &id, c) {
                    Some(format!(r#" clip-path="url(#{id})""#))
                } else {
                    None
                }
            }),
        }
        .unwrap_or_default();

        match el {
            MetafileElement::Path {
                cmds,
                fill,
                fill_rule,
                stroke,
                ..
            } => {
                let d = path_cmds_to_svg_d(cmds);
                if d.is_empty() {
                    continue;
                }
                let fill_attrs = emit_svg_fill_attrs(&mut defs, &mut next_id, fill.as_ref());
                let rule_attr = match fill_rule {
                    PolyFillMode::Alternate => r#" fill-rule="evenodd""#,
                    PolyFillMode::Winding => r#" fill-rule="nonzero""#,
                };
                let stroke_attrs = emit_svg_stroke_attrs(stroke.as_ref());
                let _ = writeln!(
                    body,
                    r#"  <path d="{d}"{fill_attrs}{rule_attr}{stroke_attrs}{clip_attr}/>"#
                );
            }
            MetafileElement::Ellipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
                ..
            } => {
                let fill_attrs = emit_svg_fill_attrs(&mut defs, &mut next_id, fill.as_ref());
                let stroke_attrs = emit_svg_stroke_attrs(stroke.as_ref());
                let _ = writeln!(
                    body,
                    r#"  <ellipse cx="{cx:.2}" cy="{cy:.2}" rx="{rx:.2}" ry="{ry:.2}"{fill_attrs}{stroke_attrs}{clip_attr}/>"#
                );
            }
            MetafileElement::Image {
                x,
                y,
                width,
                height,
                mime,
                data_base64,
                ..
            } => {
                let _ = writeln!(
                    body,
                    r#"  <image x="{x:.2}" y="{y:.2}" width="{width:.2}" height="{height:.2}" preserveAspectRatio="none" href="data:{mime};base64,{data_base64}"{clip_attr}/>"#
                );
            }
            MetafileElement::Text {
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
                alpha,
                angle_deg,
                ..
            } => {
                let mut attrs = format!(
                    r#" x="{x:.2}" y="{y:.2}" font-family="{}" font-size="{font_size_px:.2}" fill="{}""#,
                    escape_xml(font_family),
                    color.to_css_hex()
                );
                if (*alpha - 1.0).abs() > 1e-3 {
                    let _ = write!(attrs, r#" fill-opacity="{alpha:.3}""#);
                }
                if *bold {
                    attrs.push_str(r#" font-weight="bold""#);
                }
                if *italic {
                    attrs.push_str(r#" font-style="italic""#);
                }
                match (*underline, *strikeout) {
                    (true, true) => attrs.push_str(r#" text-decoration="underline line-through""#),
                    (true, false) => attrs.push_str(r#" text-decoration="underline""#),
                    (false, true) => attrs.push_str(r#" text-decoration="line-through""#),
                    (false, false) => {}
                }
                if angle_deg.abs() > 0.05 {
                    let _ = write!(
                        attrs,
                        r#" transform="rotate({angle_deg:.2} {x:.2} {y:.2})""#
                    );
                }
                let _ = writeln!(
                    body,
                    "  <text{attrs}{clip_attr}>{}</text>",
                    escape_xml(text)
                );
            }
        }
    }

    let mut out = String::with_capacity(defs.len() + body.len() + 256);
    let _ = writeln!(
        out,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{:.2} {:.2} {w:.2} {h:.2}" width="{w:.2}" height="{h:.2}">"#,
        scene.dest_x, scene.dest_y
    );
    if !defs.is_empty() {
        out.push_str("  <defs>\n");
        out.push_str(&defs);
        out.push_str("  </defs>\n");
    }
    out.push_str(&body);
    out.push_str("</svg>\n");
    out
}

fn emit_svg_clip_def(defs: &mut String, id: &str, clip: &GdiClipState) -> bool {
    if let Some((cmds, rule)) = &clip.clip_path {
        let d = path_cmds_to_svg_d(cmds);
        if !d.is_empty() {
            let rule_s = match rule {
                PolyFillMode::Alternate => "evenodd",
                PolyFillMode::Winding => "nonzero",
            };
            let _ = writeln!(
                defs,
                r#"    <clipPath id="{id}"><path d="{d}" clip-rule="{rule_s}"/></clipPath>"#
            );
            return true;
        }
    }
    if let Some((x, y, w, h)) = clip.rect {
        let _ = writeln!(
            defs,
            r#"    <clipPath id="{id}"><rect x="{x:.2}" y="{y:.2}" width="{w:.2}" height="{h:.2}"/></clipPath>"#
        );
        return true;
    }
    false
}

fn emit_svg_fill_attrs<F: FnMut(&str) -> String>(
    defs: &mut String,
    next_id: &mut F,
    fill: Option<&SceneFill>,
) -> String {
    let Some(f) = fill else {
        return r#" fill="none""#.to_string();
    };
    match f {
        SceneFill::Solid { color, alpha } => {
            if (*alpha - 1.0).abs() > 1e-3 {
                format!(
                    r#" fill="{}" fill-opacity="{alpha:.3}""#,
                    color.to_css_hex()
                )
            } else {
                format!(r#" fill="{}""#, color.to_css_hex())
            }
        }
        SceneFill::Hatch { style, fg, bg } => {
            let id = next_id("hatch");
            let fg_hex = fg.to_css_hex();
            let bg_rect = bg
                .map(|b| format!(r#"<rect width="8" height="8" fill="{}"/>"#, b.to_css_hex()))
                .unwrap_or_default();
            let lines = match style {
                HatchStyle::Horizontal => {
                    format!(
                        r#"<line x1="0" y1="4" x2="8" y2="4" stroke="{fg_hex}" stroke-width="1"/>"#
                    )
                }
                HatchStyle::Vertical => {
                    format!(
                        r#"<line x1="4" y1="0" x2="4" y2="8" stroke="{fg_hex}" stroke-width="1"/>"#
                    )
                }
                HatchStyle::BackSlash => {
                    format!(
                        r#"<line x1="0" y1="0" x2="8" y2="8" stroke="{fg_hex}" stroke-width="1"/>"#
                    )
                }
                HatchStyle::Slash => {
                    format!(
                        r#"<line x1="0" y1="8" x2="8" y2="0" stroke="{fg_hex}" stroke-width="1"/>"#
                    )
                }
                HatchStyle::Cross => format!(
                    r#"<line x1="0" y1="4" x2="8" y2="4" stroke="{fg_hex}" stroke-width="1"/><line x1="4" y1="0" x2="4" y2="8" stroke="{fg_hex}" stroke-width="1"/>"#
                ),
                HatchStyle::CrossDiagonal => format!(
                    r#"<line x1="0" y1="0" x2="8" y2="8" stroke="{fg_hex}" stroke-width="1"/><line x1="0" y1="8" x2="8" y2="0" stroke="{fg_hex}" stroke-width="1"/>"#
                ),
            };
            let _ = writeln!(
                defs,
                r#"    <pattern id="{id}" width="8" height="8" patternUnits="userSpaceOnUse">{bg_rect}{lines}</pattern>"#
            );
            format!(r#" fill="url(#{id})""#)
        }
        SceneFill::LinearGradient {
            x1,
            y1,
            x2,
            y2,
            stops,
        } => {
            let id = next_id("grad");
            let _ = write!(
                defs,
                r#"    <linearGradient id="{id}" gradientUnits="userSpaceOnUse" x1="{x1:.2}" y1="{y1:.2}" x2="{x2:.2}" y2="{y2:.2}">"#
            );
            for (off, c, a) in stops {
                let pct = (off.clamp(0.0, 1.0)) * 100.0;
                let _ = write!(
                    defs,
                    r#"<stop offset="{pct:.1}%" stop-color="{}" stop-opacity="{a:.3}"/>"#,
                    c.to_css_hex()
                );
            }
            defs.push_str("</linearGradient>\n");
            format!(r#" fill="url(#{id})""#)
        }
        SceneFill::Pattern {
            mime,
            data_base64,
            tile_w,
            tile_h,
        } => {
            let id = next_id("pat");
            let _ = writeln!(
                defs,
                r#"    <pattern id="{id}" width="{tile_w:.2}" height="{tile_h:.2}" patternUnits="userSpaceOnUse"><image width="{tile_w:.2}" height="{tile_h:.2}" href="data:{mime};base64,{data_base64}"/></pattern>"#
            );
            format!(r#" fill="url(#{id})""#)
        }
    }
}

fn emit_svg_stroke_attrs(stroke: Option<&SceneStroke>) -> String {
    let Some(s) = stroke else {
        return r#" stroke="none""#.to_string();
    };
    let mut out = format!(
        r#" stroke="{}" stroke-width="{:.2}""#,
        s.color.to_css_hex(),
        s.width
    );
    if (s.alpha - 1.0).abs() > 1e-3 {
        let _ = write!(out, r#" stroke-opacity="{:.3}""#, s.alpha);
    }
    if !s.dash_array.is_empty() {
        let dashes: Vec<String> = s.dash_array.iter().map(|d| format!("{d:.2}")).collect();
        let _ = write!(out, r#" stroke-dasharray="{}""#, dashes.join(","));
    }
    let cap = match s.cap {
        LineCap::Round => "round",
        LineCap::Square => "square",
        LineCap::Flat => "butt",
    };
    let join = match s.join {
        LineJoin::Round => "round",
        LineJoin::Bevel => "bevel",
        LineJoin::Miter => "miter",
    };
    let _ = write!(out, r#" stroke-linecap="{cap}" stroke-linejoin="{join}""#);
    if s.join == LineJoin::Miter {
        let _ = write!(out, r#" stroke-miterlimit="{:.2}""#, s.miter_limit.max(1.0));
    }
    out
}

/// Format a `PathCmd` slice into an SVG `d="..."` string.
pub fn path_cmds_to_svg_d(cmds: &[PathCmd]) -> String {
    let mut out = String::new();
    for cmd in cmds {
        if !out.is_empty() {
            out.push(' ');
        }
        match *cmd {
            PathCmd::MoveTo { x, y } => {
                let _ = write!(out, "M{x:.2} {y:.2}");
            }
            PathCmd::LineTo { x, y } => {
                let _ = write!(out, "L{x:.2} {y:.2}");
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                let _ = write!(out, "Q{x1:.2} {y1:.2} {x:.2} {y:.2}");
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let _ = write!(out, "C{x1:.2} {y1:.2} {x2:.2} {y2:.2} {x:.2} {y:.2}");
            }
            PathCmd::Close => out.push('Z'),
        }
    }
    out
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

//! Cache-friendly flat bytecode [`DisplayList`] compiler, frustum-culled viewport replayer,
//! and lossless [`PaintCommand`] decompiler.
//!
//! Compiles a hierarchical [`SceneLayerTree`] into four flat, pointer-free slabs:
//! - `headers: Vec<DlHeader>`: compact 24-byte `#[repr(C)]` command headers carrying opcode,
//!   flags, auxiliary tag, slab offset, and world-space conservative AABB `[min_x, min_y, max_x, max_y]`.
//! - `f32_slab: Vec<f32>`: contiguous GPU/raster-ready `f32` vertex, rect, transform, and stroke floats.
//! - `u32_slab: Vec<u32>`: contiguous packed RGBA colors, enum tags, counts, resource IDs,
//!   slab indices, and exact `f64` bit-pairs for bit-exact lossless decompilation.
//! - `text_slab: Vec<u8>`: contiguous UTF-8 byte slab for all text runs, font names, URIs, and labels.

use crate::paint::HatchStyle;
use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget, OverlineSpec,
    PaintBrush, PaintColor, PaintCommand, PathVerb, RotatedText, RubyAlign, RubyPosition, RubyRun,
    SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition,
    TextDecorations, TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition,
    UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::paint::optimize::{CommandInkBounds, command_proven_ink_aabb, command_tile_bounds};
use crate::paint::rect_px;
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::text_source::TextSourceId;
use crate::paint::tree::{
    BlendMode, ClipShape, SceneLayerTree, Transform2D, is_command_editor_only,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Header flag: `bounds` holds a valid conservative world-space AABB `[min_x, min_y, max_x, max_y]`.
pub const DL_FLAG_HAS_BOUNDS: u8 = 1 << 0;
/// Header flag: command cannot be safely frustum-culled (always replayed when visible).
pub const DL_FLAG_UNBOUNDED: u8 = 1 << 1;
/// Header flag: state-manipulation command (`Save`, `Restore`, `ConcatTransform`, clip/opacity).
pub const DL_FLAG_STATE_OP: u8 = 1 << 2;
/// Header flag: editor-only command (control marks, debug boxes, screen-only text).
pub const DL_FLAG_EDITOR_ONLY: u8 = 1 << 3;
/// Header flag: provably zero-area/degenerate draw command (culled by viewport replay, kept for lossless decompile).
pub const DL_FLAG_DEGENERATE: u8 = 1 << 4;

/// Bytecode opcode stored in [`DlHeader::opcode`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DlOpcode {
    Save = 1,
    Restore = 2,
    ConcatTransform = 3,
    PushClip = 4,
    PopClip = 5,
    PushOpacity = 6,
    PopOpacity = 7,
    FillRect = 8,
    StrokeRect = 9,
    StrokeLine = 10,
    DrawEllipse = 11,
    FillPath = 12,
    StrokePath = 13,
    DrawImage = 14,
    DrawInlineImage = 15,
    DrawText = 16,
    DrawGlyphOutline = 17,
    TabLeader = 18,
    TextControlMark = 19,
    Annotation = 20,
    DebugBox = 21,
}

impl DlOpcode {
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Save),
            2 => Some(Self::Restore),
            3 => Some(Self::ConcatTransform),
            4 => Some(Self::PushClip),
            5 => Some(Self::PopClip),
            6 => Some(Self::PushOpacity),
            7 => Some(Self::PopOpacity),
            8 => Some(Self::FillRect),
            9 => Some(Self::StrokeRect),
            10 => Some(Self::StrokeLine),
            11 => Some(Self::DrawEllipse),
            12 => Some(Self::FillPath),
            13 => Some(Self::StrokePath),
            14 => Some(Self::DrawImage),
            15 => Some(Self::DrawInlineImage),
            16 => Some(Self::DrawText),
            17 => Some(Self::DrawGlyphOutline),
            18 => Some(Self::TabLeader),
            19 => Some(Self::TextControlMark),
            20 => Some(Self::Annotation),
            21 => Some(Self::DebugBox),
            _ => None,
        }
    }

    pub const fn is_state_op(self) -> bool {
        matches!(
            self,
            Self::Save
                | Self::Restore
                | Self::ConcatTransform
                | Self::PushClip
                | Self::PopClip
                | Self::PushOpacity
                | Self::PopOpacity
        )
    }
}

/// Compact 24-byte `#[repr(C)]` flat bytecode command header with zero internal padding.
///
/// Layout:
/// - `opcode`: 1B (`DlOpcode`)
/// - `flags`: 1B (`DL_FLAG_*` bitmask)
/// - `aux`: 2B (sub-tag / inline small metadata)
/// - `param_offset`: 4B (index into `DisplayList::u32_slab`)
/// - `bounds`: 16B (`[min_x, min_y, max_x, max_y]` world-space AABB for zero-chase frustum culling)
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DlHeader {
    pub opcode: u8,
    pub flags: u8,
    pub aux: u16,
    pub param_offset: u32,
    pub bounds: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<DlHeader>() == 24);

impl DlHeader {
    #[inline]
    pub const fn opcode_enum(&self) -> Option<DlOpcode> {
        DlOpcode::from_u8(self.opcode)
    }

    #[inline]
    pub const fn is_state_op(&self) -> bool {
        (self.flags & DL_FLAG_STATE_OP) != 0
    }

    #[inline]
    pub const fn has_bounds(&self) -> bool {
        (self.flags & DL_FLAG_HAS_BOUNDS) != 0
    }

    #[inline]
    pub const fn is_unbounded(&self) -> bool {
        (self.flags & DL_FLAG_UNBOUNDED) != 0
    }

    #[inline]
    pub const fn is_degenerate(&self) -> bool {
        (self.flags & DL_FLAG_DEGENERATE) != 0
    }

    #[inline]
    pub const fn is_editor_only(&self) -> bool {
        (self.flags & DL_FLAG_EDITOR_ONLY) != 0
    }

    /// Fast 4-float AABB overlap test against `[vx0, vy0, vx1, vy1]` without touching any slab.
    #[inline]
    pub fn intersects_aabb(&self, vx0: f32, vy0: f32, vx1: f32, vy1: f32) -> bool {
        if self.is_unbounded() {
            return true;
        }
        if self.is_degenerate() || !self.has_bounds() {
            return false;
        }
        let [min_x, min_y, max_x, max_y] = self.bounds;
        max_x >= vx0 && min_x <= vx1 && max_y >= vy0 && min_y <= vy1
    }
}

/// Memory footprint and composition summary for a compiled [`DisplayList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayListStats {
    pub header_count: usize,
    pub draw_command_count: usize,
    pub state_command_count: usize,
    pub f32_slab_len: usize,
    pub u32_slab_len: usize,
    pub text_slab_bytes: usize,
    pub total_bytes: usize,
}

/// Flat, zero-pointer-chasing bytecode representation of a compiled [`SceneLayerTree`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayList {
    pub page_index: usize,
    pub revision: u64,
    pub width_px: f64,
    pub height_px: f64,
    pub profile: RenderProfile,
    pub headers: Vec<DlHeader>,
    /// Contiguous `f32` vertex, coordinate, transform, and parameter slab for fast raster/GPU upload.
    pub f32_slab: Vec<f32>,
    /// Contiguous `u32` slab holding packed RGBA colors, tags, indices, lengths, and exact `f64` bit-pairs.
    pub u32_slab: Vec<u32>,
    /// Contiguous UTF-8 text and string payload slab.
    pub text_slab: Vec<u8>,
}

impl DisplayList {
    /// Compile a hierarchical [`SceneLayerTree`] into a flat bytecode [`DisplayList`].
    pub fn compile(tree: &SceneLayerTree) -> Self {
        let cmds = tree.flatten_to_commands();
        let mut dl = Self::compile_commands(tree.width_px, tree.height_px, &cmds);
        dl.page_index = tree.page_index;
        dl.revision = tree.revision;
        dl.profile = tree.profile;
        dl
    }

    /// Compile a flat [`PaintCommand`] slice into a [`DisplayList`].
    pub fn compile_commands(width_px: f64, height_px: f64, cmds: &[PaintCommand]) -> Self {
        let mut builder = DisplayListBuilder {
            headers: Vec::with_capacity(cmds.len()),
            f32_slab: Vec::with_capacity(cmds.len() * 4),
            u32_slab: Vec::with_capacity(cmds.len() * 8),
            text_slab: Vec::new(),
            ctm: Transform2D::identity(),
            ctm_stack: Vec::new(),
        };
        for cmd in cmds {
            builder.encode_command(cmd);
        }
        Self {
            page_index: 0,
            revision: 0,
            width_px,
            height_px,
            profile: RenderProfile::Screen,
            headers: builder.headers,
            f32_slab: builder.f32_slab,
            u32_slab: builder.u32_slab,
            text_slab: builder.text_slab,
        }
    }

    /// Number of bytecode instructions in this display list.
    #[inline]
    pub fn len(&self) -> usize {
        self.headers.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }

    /// Compute exact slab sizes and byte footprint.
    pub fn stats(&self) -> DisplayListStats {
        let draw_command_count = self.headers.iter().filter(|h| !h.is_state_op()).count();
        let state_command_count = self.headers.len() - draw_command_count;
        let total_bytes = self.headers.len() * std::mem::size_of::<DlHeader>()
            + self.f32_slab.len() * std::mem::size_of::<f32>()
            + self.u32_slab.len() * std::mem::size_of::<u32>()
            + self.text_slab.len();
        DisplayListStats {
            header_count: self.headers.len(),
            draw_command_count,
            state_command_count,
            f32_slab_len: self.f32_slab.len(),
            u32_slab_len: self.u32_slab.len(),
            text_slab_bytes: self.text_slab.len(),
            total_bytes,
        }
    }

    /// Return the GPU-ready `f32` coordinate slice associated with `header`, if any.
    pub fn header_f32_slice(&self, header: &DlHeader) -> &[f32] {
        let off = header.param_offset as usize;
        if header.opcode_enum().is_none() || off + 2 > self.u32_slab.len() {
            return &[];
        }
        if matches!(
            header.opcode_enum(),
            Some(DlOpcode::Save | DlOpcode::Restore | DlOpcode::PopClip | DlOpcode::PopOpacity)
        ) {
            return &[];
        }
        let f_off = self.u32_slab[off] as usize;
        let f_len = self.u32_slab[off + 1] as usize;
        if f_off
            .checked_add(f_len)
            .is_some_and(|e| e <= self.f32_slab.len())
        {
            &self.f32_slab[f_off..f_off + f_len]
        } else {
            &[]
        }
    }

    /// Return header indices of draw commands intersecting `viewport_rect` using header-only AABB tests.
    pub fn cull_viewport_indices(&self, viewport_rect: RectPx) -> Vec<usize> {
        if !viewport_rect.x.is_finite()
            || !viewport_rect.y.is_finite()
            || !viewport_rect.width.is_finite()
            || !viewport_rect.height.is_finite()
            || viewport_rect.width <= 0.0
            || viewport_rect.height <= 0.0
        {
            return Vec::new();
        }
        let vx0 = f64_to_f32_floor(viewport_rect.x);
        let vy0 = f64_to_f32_floor(viewport_rect.y);
        let vx1 = f64_to_f32_ceil(viewport_rect.x + viewport_rect.width);
        let vy1 = f64_to_f32_ceil(viewport_rect.y + viewport_rect.height);

        let mut out = Vec::new();
        for (idx, h) in self.headers.iter().enumerate() {
            if !h.is_state_op() && h.intersects_aabb(vx0, vy0, vx1, vy1) {
                out.push(idx);
            }
        }
        out
    }

    /// Fast frustum-culled replay emitting ONLY draw commands intersecting `viewport_rect`
    /// along with minimal balanced state wrappers (`Save`/`Restore`, `ConcatTransform`,
    /// `PushClip`/`PopClip`, `PushOpacity`/`PopOpacity`).
    pub fn replay_viewport(&self, viewport_rect: RectPx) -> Vec<PaintCommand> {
        if !viewport_rect.x.is_finite()
            || !viewport_rect.y.is_finite()
            || !viewport_rect.width.is_finite()
            || !viewport_rect.height.is_finite()
            || viewport_rect.width <= 0.0
            || viewport_rect.height <= 0.0
        {
            return Vec::new();
        }
        let vx0 = f64_to_f32_floor(viewport_rect.x);
        let vy0 = f64_to_f32_floor(viewport_rect.y);
        let vx1 = f64_to_f32_ceil(viewport_rect.x + viewport_rect.width);
        let vy1 = f64_to_f32_ceil(viewport_rect.y + viewport_rect.height);

        enum PendingScope {
            Save {
                emitted: bool,
                pending_transforms: Vec<usize>,
            },
            Clip {
                header_idx: usize,
                emitted: bool,
            },
            Opacity {
                header_idx: usize,
                emitted: bool,
            },
        }

        let mut scopes: Vec<PendingScope> = Vec::new();
        let mut out: Vec<PaintCommand> = Vec::new();

        let flush_scopes = |scopes: &mut [PendingScope], out: &mut Vec<PaintCommand>| {
            for scope in scopes.iter_mut() {
                match scope {
                    PendingScope::Save {
                        emitted,
                        pending_transforms,
                    } => {
                        if !*emitted {
                            out.push(PaintCommand::Save);
                            *emitted = true;
                        }
                        for &t_idx in pending_transforms.iter() {
                            if let Some(cmd) = self.decode_at(t_idx) {
                                out.push(cmd);
                            }
                        }
                        pending_transforms.clear();
                    }
                    PendingScope::Clip {
                        header_idx,
                        emitted,
                    }
                    | PendingScope::Opacity {
                        header_idx,
                        emitted,
                    } => {
                        if !*emitted {
                            if let Some(cmd) = self.decode_at(*header_idx) {
                                out.push(cmd);
                            }
                            *emitted = true;
                        }
                    }
                }
            }
        };

        for (idx, h) in self.headers.iter().enumerate() {
            let Some(op) = h.opcode_enum() else {
                continue;
            };
            match op {
                DlOpcode::Save => {
                    scopes.push(PendingScope::Save {
                        emitted: false,
                        pending_transforms: Vec::new(),
                    });
                }
                DlOpcode::ConcatTransform => {
                    // Attach to the innermost Save scope if present so culled subtrees emit nothing.
                    if let Some(PendingScope::Save {
                        emitted,
                        pending_transforms,
                    }) = scopes
                        .iter_mut()
                        .rev()
                        .find(|s| matches!(s, PendingScope::Save { .. }))
                    {
                        if *emitted {
                            if let Some(cmd) = self.decode_at(idx) {
                                out.push(cmd);
                            }
                        } else {
                            pending_transforms.push(idx);
                        }
                    } else if let Some(cmd) = self.decode_at(idx) {
                        out.push(cmd);
                    }
                }
                DlOpcode::Restore => {
                    if let Some(PendingScope::Save { emitted, .. }) = scopes.pop()
                        && emitted
                    {
                        out.push(PaintCommand::Restore);
                    }
                }
                DlOpcode::PushClip => {
                    scopes.push(PendingScope::Clip {
                        header_idx: idx,
                        emitted: false,
                    });
                }
                DlOpcode::PopClip => {
                    if let Some(PendingScope::Clip { emitted, .. }) = scopes.pop()
                        && emitted
                    {
                        out.push(PaintCommand::PopClip);
                    }
                }
                DlOpcode::PushOpacity => {
                    scopes.push(PendingScope::Opacity {
                        header_idx: idx,
                        emitted: false,
                    });
                }
                DlOpcode::PopOpacity => {
                    if let Some(PendingScope::Opacity { emitted, .. }) = scopes.pop()
                        && emitted
                    {
                        out.push(PaintCommand::PopOpacity);
                    }
                }
                _ => {
                    if h.intersects_aabb(vx0, vy0, vx1, vy1) {
                        flush_scopes(&mut scopes, &mut out);
                        if let Some(cmd) = self.decode_at(idx) {
                            out.push(cmd);
                        }
                    }
                }
            }
        }

        out
    }

    /// Losslessly decompile the entire bytecode stream back into an exact `Vec<PaintCommand>`.
    pub fn decompile_to_commands(&self) -> Vec<PaintCommand> {
        let mut out = Vec::with_capacity(self.headers.len());
        for idx in 0..self.headers.len() {
            if let Some(cmd) = self.decode_at(idx) {
                out.push(cmd);
            }
        }
        out
    }

    fn decode_at(&self, header_idx: usize) -> Option<PaintCommand> {
        let h = self.headers.get(header_idx)?;
        let op = h.opcode_enum()?;
        let mut r = SlabReader {
            u32_slab: &self.u32_slab,
            text_slab: &self.text_slab,
            cursor: h.param_offset as usize,
        };

        match op {
            DlOpcode::Save => Some(PaintCommand::Save),
            DlOpcode::Restore => Some(PaintCommand::Restore),
            DlOpcode::PopClip => Some(PaintCommand::PopClip),
            DlOpcode::PopOpacity => Some(PaintCommand::PopOpacity),
            DlOpcode::ConcatTransform => {
                r.skip_f32_span()?;
                Some(PaintCommand::ConcatTransform(r.read_transform()?))
            }
            DlOpcode::PushClip => {
                r.skip_f32_span()?;
                Some(PaintCommand::PushClip {
                    shape: r.read_clip_shape()?,
                })
            }
            DlOpcode::PushOpacity => {
                r.skip_f32_span()?;
                let opacity = r.read_f32()?;
                let blend_mode = decode_blend_mode(r.read_u32()? as u8)?;
                let isolated = r.read_u32()? != 0;
                Some(PaintCommand::PushOpacity {
                    opacity,
                    blend_mode,
                    isolated,
                })
            }
            DlOpcode::FillRect => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let brush = r.read_brush()?;
                Some(PaintCommand::FillRect { rect, brush })
            }
            DlOpcode::StrokeRect => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let stroke = r.read_stroke_style()?;
                let color = r.read_color()?;
                Some(PaintCommand::StrokeRect {
                    rect,
                    stroke,
                    color,
                })
            }
            DlOpcode::StrokeLine => {
                r.skip_f32_span()?;
                let x1 = r.read_f64()?;
                let y1 = r.read_f64()?;
                let x2 = r.read_f64()?;
                let y2 = r.read_f64()?;
                let stroke = r.read_stroke_style()?;
                let color = r.read_color()?;
                let border_style = decode_border_line_style(r.read_u32()? as u8)?;
                Some(PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke,
                    color,
                    border_style,
                })
            }
            DlOpcode::DrawEllipse => {
                r.skip_f32_span()?;
                let cx = r.read_f64()?;
                let cy = r.read_f64()?;
                let rx = r.read_f64()?;
                let ry = r.read_f64()?;
                let fill = if r.read_u32()? != 0 {
                    Some(r.read_brush()?)
                } else {
                    None
                };
                let stroke = if r.read_u32()? != 0 {
                    let s = r.read_stroke_style()?;
                    let c = r.read_color()?;
                    Some((s, c))
                } else {
                    None
                };
                Some(PaintCommand::DrawEllipse {
                    cx,
                    cy,
                    rx,
                    ry,
                    fill,
                    stroke,
                })
            }
            DlOpcode::FillPath => {
                r.skip_f32_span()?;
                let path = r.read_vector_path()?;
                let fill_rule = decode_fill_rule(r.read_u32()? as u8)?;
                let brush = r.read_brush()?;
                Some(PaintCommand::FillPath {
                    path,
                    fill_rule,
                    brush,
                })
            }
            DlOpcode::StrokePath => {
                r.skip_f32_span()?;
                let path = r.read_vector_path()?;
                let stroke = r.read_stroke_style()?;
                let color = r.read_color()?;
                Some(PaintCommand::StrokePath {
                    path,
                    stroke,
                    color,
                })
            }
            DlOpcode::DrawImage => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let resource_id = ImageResourceId(r.read_u32()?);
                let source_crop = if r.read_u32()? != 0 {
                    Some(r.read_rect()?)
                } else {
                    None
                };
                let opacity = r.read_f32()?;
                let effect = r.read_image_effect()?;
                Some(PaintCommand::DrawImage {
                    rect,
                    resource_id,
                    source_crop,
                    opacity,
                    effect,
                })
            }
            DlOpcode::DrawInlineImage => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let mime = r.read_string()?;
                let data_base64 = r.read_string()?;
                let opacity = r.read_f32()?;
                Some(PaintCommand::DrawInlineImage {
                    rect,
                    mime,
                    data_base64,
                    opacity,
                })
            }
            DlOpcode::DrawText => {
                r.skip_f32_span()?;
                let x = r.read_f64()?;
                let y = r.read_f64()?;
                let text = r.read_string()?;
                let font_family = r.read_string()?;
                let font_resource_id = if r.read_u32()? != 0 {
                    Some(FontResourceId(r.read_u32()?))
                } else {
                    None
                };
                let font_size_px = r.read_f64()?;
                let packed_flags = r.read_u32()?;
                let bold = (packed_flags & 1) != 0;
                let italic = (packed_flags & 2) != 0;
                let editor_only = (packed_flags & 4) != 0;
                let color = r.read_color()?;
                let width_px = r.read_f64()?;
                let ratio_percent = r.read_u32()? as u16;
                let spacing_percent = r.read_u32()? as i32 as i16;
                let decorations = Box::new(r.read_text_decorations()?);
                let source_id = if r.read_u32()? != 0 {
                    Some(TextSourceId(r.read_u32()?))
                } else {
                    None
                };
                Some(PaintCommand::DrawText {
                    x,
                    y,
                    text,
                    font_family,
                    font_resource_id,
                    font_size_px,
                    bold,
                    italic,
                    color,
                    width_px,
                    ratio_percent,
                    spacing_percent,
                    decorations,
                    source_id,
                    editor_only,
                })
            }
            DlOpcode::DrawGlyphOutline => {
                r.skip_f32_span()?;
                let x = r.read_f64()?;
                let y = r.read_f64()?;
                let path = r.read_vector_path()?;
                let fill = if r.read_u32()? != 0 {
                    Some(r.read_color()?)
                } else {
                    None
                };
                let stroke = if r.read_u32()? != 0 {
                    let s = r.read_stroke_style()?;
                    let c = r.read_color()?;
                    Some((s, c))
                } else {
                    None
                };
                Some(PaintCommand::DrawGlyphOutline {
                    x,
                    y,
                    path,
                    fill,
                    stroke,
                })
            }
            DlOpcode::TabLeader => {
                r.skip_f32_span()?;
                let x1 = r.read_f64()?;
                let x2 = r.read_f64()?;
                let baseline_y = r.read_f64()?;
                let style = decode_border_line_style(r.read_u32()? as u8)?;
                let color = r.read_color()?;
                let font_size_px = r.read_f64()?;
                Some(PaintCommand::TabLeader {
                    x1,
                    x2,
                    baseline_y,
                    style,
                    color,
                    font_size_px,
                })
            }
            DlOpcode::TextControlMark => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let kind = decode_control_mark(r.read_u32()? as u8)?;
                let color = r.read_color()?;
                Some(PaintCommand::TextControlMark { rect, kind, color })
            }
            DlOpcode::Annotation => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let target = match r.read_u32()? {
                    0 => LinkTarget::Uri(r.read_string()?),
                    1 => {
                        let page = r.read_u64()? as usize;
                        let x = r.read_f64()?;
                        let y = r.read_f64()?;
                        LinkTarget::InternalDest { page, x, y }
                    }
                    _ => return None,
                };
                let title = if r.read_u32()? != 0 {
                    Some(r.read_string()?)
                } else {
                    None
                };
                Some(PaintCommand::Annotation(LinkAnnotation {
                    rect,
                    target,
                    title,
                }))
            }
            DlOpcode::DebugBox => {
                r.skip_f32_span()?;
                let rect = r.read_rect()?;
                let label = r.read_string()?;
                let is_table = r.read_u32()? != 0;
                Some(PaintCommand::DebugBox {
                    rect,
                    label,
                    is_table,
                })
            }
        }
    }
}

struct DisplayListBuilder {
    headers: Vec<DlHeader>,
    f32_slab: Vec<f32>,
    u32_slab: Vec<u32>,
    text_slab: Vec<u8>,
    ctm: Transform2D,
    ctm_stack: Vec<Transform2D>,
}

impl DisplayListBuilder {
    fn encode_command(&mut self, cmd: &PaintCommand) {
        let mut flags = if is_command_editor_only(cmd) {
            DL_FLAG_EDITOR_ONLY
        } else {
            0
        };

        let (bounds_arr, bound_flags) = match cmd {
            PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::ConcatTransform(_)
            | PaintCommand::PushClip { .. }
            | PaintCommand::PopClip
            | PaintCommand::PushOpacity { .. }
            | PaintCommand::PopOpacity => ([0.0f32; 4], DL_FLAG_STATE_OP),
            _ => match command_proven_ink_aabb(cmd, &self.ctm) {
                CommandInkBounds::Degenerate => ([0.0f32; 4], DL_FLAG_DEGENERATE),
                CommandInkBounds::StateOp => ([0.0f32; 4], DL_FLAG_STATE_OP),
                CommandInkBounds::Rect(r) => (rect_to_aabb_f32(r), DL_FLAG_HAS_BOUNDS),
                CommandInkBounds::Unbounded => {
                    if let Some(r) = command_tile_bounds(cmd, &self.ctm) {
                        (rect_to_aabb_f32(r), DL_FLAG_HAS_BOUNDS)
                    } else {
                        ([0.0f32; 4], DL_FLAG_UNBOUNDED)
                    }
                }
            },
        };
        flags |= bound_flags;

        // Track CTM stack while compiling so world-space bounds are exact.
        match cmd {
            PaintCommand::Save => {
                self.ctm_stack.push(self.ctm);
                self.push_header(DlOpcode::Save, flags, 0, 0, bounds_arr);
                return;
            }
            PaintCommand::Restore => {
                if let Some(prev) = self.ctm_stack.pop() {
                    self.ctm = prev;
                }
                self.push_header(DlOpcode::Restore, flags, 0, 0, bounds_arr);
                return;
            }
            PaintCommand::PopClip => {
                self.push_header(DlOpcode::PopClip, flags, 0, 0, bounds_arr);
                return;
            }
            PaintCommand::PopOpacity => {
                self.push_header(DlOpcode::PopOpacity, flags, 0, 0, bounds_arr);
                return;
            }
            PaintCommand::ConcatTransform(m) => {
                self.ctm = self.ctm.compose(m);
            }
            _ => {}
        }

        let param_offset = self.u32_slab.len() as u32;
        let f32_start = self.f32_slab.len() as u32;
        // Reserve two slots in u32_slab for `(f32_start, f32_len)` filled after encoding.
        self.u32_slab.push(f32_start);
        self.u32_slab.push(0);

        let (opcode, aux) = match cmd {
            PaintCommand::ConcatTransform(m) => {
                self.push_f32_transform(m);
                self.write_transform(m);
                (DlOpcode::ConcatTransform, 0)
            }
            PaintCommand::PushClip { shape } => {
                let tag = match shape {
                    ClipShape::Rect(r) => {
                        self.push_f32_rect(*r);
                        0u16
                    }
                    ClipShape::RoundedRect { rect, rx, ry } => {
                        self.push_f32_rect(*rect);
                        self.f32_slab.push(*rx as f32);
                        self.f32_slab.push(*ry as f32);
                        1u16
                    }
                    ClipShape::VectorPath { path, .. } => {
                        self.push_f32_path(path);
                        2u16
                    }
                };
                self.write_clip_shape(shape);
                (DlOpcode::PushClip, tag)
            }
            PaintCommand::PushOpacity {
                opacity,
                blend_mode,
                isolated,
            } => {
                self.f32_slab.push(*opacity);
                self.write_f32(*opacity);
                self.u32_slab
                    .push(u32::from(encode_blend_mode(*blend_mode)));
                self.u32_slab.push(u32::from(*isolated));
                (
                    DlOpcode::PushOpacity,
                    u16::from(encode_blend_mode(*blend_mode)),
                )
            }
            PaintCommand::FillRect { rect, brush } => {
                self.push_f32_rect(*rect);
                self.write_rect(*rect);
                let b_tag = self.write_brush(brush);
                (DlOpcode::FillRect, u16::from(b_tag))
            }
            PaintCommand::StrokeRect {
                rect,
                stroke,
                color,
            } => {
                self.push_f32_rect(*rect);
                self.f32_slab.push(stroke.width as f32);
                self.write_rect(*rect);
                self.write_stroke_style(stroke);
                self.write_color(*color);
                (DlOpcode::StrokeRect, 0)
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
                self.f32_slab.extend_from_slice(&[
                    *x1 as f32,
                    *y1 as f32,
                    *x2 as f32,
                    *y2 as f32,
                    stroke.width as f32,
                ]);
                self.write_f64(*x1);
                self.write_f64(*y1);
                self.write_f64(*x2);
                self.write_f64(*y2);
                self.write_stroke_style(stroke);
                self.write_color(*color);
                let bs = encode_border_line_style(*border_style);
                self.u32_slab.push(u32::from(bs));
                (DlOpcode::StrokeLine, u16::from(bs))
            }
            PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            } => {
                self.f32_slab
                    .extend_from_slice(&[*cx as f32, *cy as f32, *rx as f32, *ry as f32]);
                self.write_f64(*cx);
                self.write_f64(*cy);
                self.write_f64(*rx);
                self.write_f64(*ry);
                if let Some(brush) = fill {
                    self.u32_slab.push(1);
                    self.write_brush(brush);
                } else {
                    self.u32_slab.push(0);
                }
                if let Some((st, col)) = stroke {
                    self.u32_slab.push(1);
                    self.write_stroke_style(st);
                    self.write_color(*col);
                } else {
                    self.u32_slab.push(0);
                }
                let aux = u16::from(fill.is_some()) | (u16::from(stroke.is_some()) << 1);
                (DlOpcode::DrawEllipse, aux)
            }
            PaintCommand::FillPath {
                path,
                fill_rule,
                brush,
            } => {
                self.push_f32_path(path);
                self.write_vector_path(path);
                let fr = encode_fill_rule(*fill_rule);
                self.u32_slab.push(u32::from(fr));
                let b_tag = self.write_brush(brush);
                (DlOpcode::FillPath, u16::from(fr) | (u16::from(b_tag) << 4))
            }
            PaintCommand::StrokePath {
                path,
                stroke,
                color,
            } => {
                self.push_f32_path(path);
                self.f32_slab.push(stroke.width as f32);
                self.write_vector_path(path);
                self.write_stroke_style(stroke);
                self.write_color(*color);
                (DlOpcode::StrokePath, 0)
            }
            PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            } => {
                self.push_f32_rect(*rect);
                self.f32_slab.push(*opacity);
                self.write_rect(*rect);
                self.u32_slab.push(resource_id.0);
                if let Some(crop) = source_crop {
                    self.u32_slab.push(1);
                    self.write_rect(*crop);
                } else {
                    self.u32_slab.push(0);
                }
                self.write_f32(*opacity);
                self.write_image_effect(*effect);
                (DlOpcode::DrawImage, 0)
            }
            PaintCommand::DrawInlineImage {
                rect,
                mime,
                data_base64,
                opacity,
            } => {
                self.push_f32_rect(*rect);
                self.f32_slab.push(*opacity);
                self.write_rect(*rect);
                self.write_string(mime);
                self.write_string(data_base64);
                self.write_f32(*opacity);
                (DlOpcode::DrawInlineImage, 0)
            }
            PaintCommand::DrawText {
                x,
                y,
                text,
                font_family,
                font_resource_id,
                font_size_px,
                bold,
                italic,
                color,
                width_px,
                ratio_percent,
                spacing_percent,
                decorations,
                source_id,
                editor_only,
            } => {
                self.f32_slab.extend_from_slice(&[
                    *x as f32,
                    *y as f32,
                    *font_size_px as f32,
                    *width_px as f32,
                ]);
                self.write_f64(*x);
                self.write_f64(*y);
                self.write_string(text);
                self.write_string(font_family);
                if let Some(fid) = font_resource_id {
                    self.u32_slab.push(1);
                    self.u32_slab.push(fid.0);
                } else {
                    self.u32_slab.push(0);
                }
                self.write_f64(*font_size_px);
                let packed =
                    u32::from(*bold) | (u32::from(*italic) << 1) | (u32::from(*editor_only) << 2);
                self.u32_slab.push(packed);
                self.write_color(*color);
                self.write_f64(*width_px);
                self.u32_slab.push(u32::from(*ratio_percent));
                self.u32_slab.push(i32::from(*spacing_percent) as u32);
                self.write_text_decorations(decorations);
                if let Some(sid) = source_id {
                    self.u32_slab.push(1);
                    self.u32_slab.push(sid.0);
                } else {
                    self.u32_slab.push(0);
                }
                (DlOpcode::DrawText, text.len().min(u16::MAX as usize) as u16)
            }
            PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            } => {
                self.f32_slab.extend_from_slice(&[*x as f32, *y as f32]);
                self.push_f32_path(path);
                self.write_f64(*x);
                self.write_f64(*y);
                self.write_vector_path(path);
                if let Some(col) = fill {
                    self.u32_slab.push(1);
                    self.write_color(*col);
                } else {
                    self.u32_slab.push(0);
                }
                if let Some((st, col)) = stroke {
                    self.u32_slab.push(1);
                    self.write_stroke_style(st);
                    self.write_color(*col);
                } else {
                    self.u32_slab.push(0);
                }
                (DlOpcode::DrawGlyphOutline, 0)
            }
            PaintCommand::TabLeader {
                x1,
                x2,
                baseline_y,
                style,
                color,
                font_size_px,
            } => {
                self.f32_slab.extend_from_slice(&[
                    *x1 as f32,
                    *x2 as f32,
                    *baseline_y as f32,
                    *font_size_px as f32,
                ]);
                self.write_f64(*x1);
                self.write_f64(*x2);
                self.write_f64(*baseline_y);
                let bs = encode_border_line_style(*style);
                self.u32_slab.push(u32::from(bs));
                self.write_color(*color);
                self.write_f64(*font_size_px);
                (DlOpcode::TabLeader, u16::from(bs))
            }
            PaintCommand::TextControlMark { rect, kind, color } => {
                self.push_f32_rect(*rect);
                self.write_rect(*rect);
                let ck = encode_control_mark(*kind);
                self.u32_slab.push(u32::from(ck));
                self.write_color(*color);
                (DlOpcode::TextControlMark, u16::from(ck))
            }
            PaintCommand::Annotation(link) => {
                self.push_f32_rect(link.rect);
                self.write_rect(link.rect);
                match &link.target {
                    LinkTarget::Uri(u) => {
                        self.u32_slab.push(0);
                        self.write_string(u);
                    }
                    LinkTarget::InternalDest { page, x, y } => {
                        self.u32_slab.push(1);
                        self.write_u64(*page as u64);
                        self.write_f64(*x);
                        self.write_f64(*y);
                    }
                }
                if let Some(t) = &link.title {
                    self.u32_slab.push(1);
                    self.write_string(t);
                } else {
                    self.u32_slab.push(0);
                }
                (DlOpcode::Annotation, 0)
            }
            PaintCommand::DebugBox {
                rect,
                label,
                is_table,
            } => {
                self.push_f32_rect(*rect);
                self.write_rect(*rect);
                self.write_string(label);
                self.u32_slab.push(u32::from(*is_table));
                (DlOpcode::DebugBox, u16::from(*is_table))
            }
            PaintCommand::Save
            | PaintCommand::Restore
            | PaintCommand::PopClip
            | PaintCommand::PopOpacity => unreachable!(),
        };

        let f32_len = (self.f32_slab.len() as u32) - f32_start;
        self.u32_slab[param_offset as usize + 1] = f32_len;
        self.push_header(opcode, flags, aux, param_offset, bounds_arr);
    }

    fn push_header(
        &mut self,
        opcode: DlOpcode,
        flags: u8,
        aux: u16,
        param_offset: u32,
        bounds: [f32; 4],
    ) {
        self.headers.push(DlHeader {
            opcode: opcode as u8,
            flags,
            aux,
            param_offset,
            bounds,
        });
    }

    fn push_f32_rect(&mut self, r: RectPx) {
        self.f32_slab
            .extend_from_slice(&[r.x as f32, r.y as f32, r.width as f32, r.height as f32]);
    }

    fn push_f32_transform(&mut self, m: &Transform2D) {
        self.f32_slab.extend_from_slice(&[
            m.a as f32, m.b as f32, m.c as f32, m.d as f32, m.e as f32, m.f as f32,
        ]);
    }

    fn push_f32_path(&mut self, path: &VectorPath) {
        for v in &path.verbs {
            match *v {
                PathVerb::MoveTo { x, y } | PathVerb::LineTo { x, y } => {
                    self.f32_slab.push(x as f32);
                    self.f32_slab.push(y as f32);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    self.f32_slab
                        .extend_from_slice(&[x1 as f32, y1 as f32, x as f32, y as f32]);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    self.f32_slab.extend_from_slice(&[
                        x1 as f32, y1 as f32, x2 as f32, y2 as f32, x as f32, y as f32,
                    ]);
                }
                PathVerb::Close => {}
            }
        }
    }

    fn write_f32(&mut self, v: f32) {
        self.u32_slab.push(v.to_bits());
    }

    fn write_u64(&mut self, v: u64) {
        self.u32_slab.push(v as u32);
        self.u32_slab.push((v >> 32) as u32);
    }

    fn write_f64(&mut self, v: f64) {
        self.write_u64(v.to_bits());
    }

    fn write_color(&mut self, c: PaintColor) {
        self.u32_slab.push(pack_color(c));
    }

    fn write_rect(&mut self, r: RectPx) {
        self.write_f64(r.x);
        self.write_f64(r.y);
        self.write_f64(r.width);
        self.write_f64(r.height);
    }

    fn write_transform(&mut self, m: &Transform2D) {
        self.write_f64(m.a);
        self.write_f64(m.b);
        self.write_f64(m.c);
        self.write_f64(m.d);
        self.write_f64(m.e);
        self.write_f64(m.f);
    }

    fn write_string(&mut self, s: &str) {
        let off = self.text_slab.len() as u32;
        let len = s.len() as u32;
        self.text_slab.extend_from_slice(s.as_bytes());
        self.u32_slab.push(off);
        self.u32_slab.push(len);
    }

    fn write_vector_path(&mut self, path: &VectorPath) {
        self.u32_slab.push(path.verbs.len() as u32);
        for verb in &path.verbs {
            match *verb {
                PathVerb::MoveTo { x, y } => {
                    self.u32_slab.push(0);
                    self.write_f64(x);
                    self.write_f64(y);
                }
                PathVerb::LineTo { x, y } => {
                    self.u32_slab.push(1);
                    self.write_f64(x);
                    self.write_f64(y);
                }
                PathVerb::QuadTo { x1, y1, x, y } => {
                    self.u32_slab.push(2);
                    self.write_f64(x1);
                    self.write_f64(y1);
                    self.write_f64(x);
                    self.write_f64(y);
                }
                PathVerb::CubicTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x,
                    y,
                } => {
                    self.u32_slab.push(3);
                    self.write_f64(x1);
                    self.write_f64(y1);
                    self.write_f64(x2);
                    self.write_f64(y2);
                    self.write_f64(x);
                    self.write_f64(y);
                }
                PathVerb::Close => {
                    self.u32_slab.push(4);
                }
            }
        }
    }

    fn write_clip_shape(&mut self, shape: &ClipShape) {
        match shape {
            ClipShape::Rect(r) => {
                self.u32_slab.push(0);
                self.write_rect(*r);
            }
            ClipShape::RoundedRect { rect, rx, ry } => {
                self.u32_slab.push(1);
                self.write_rect(*rect);
                self.write_f64(*rx);
                self.write_f64(*ry);
            }
            ClipShape::VectorPath { path, fill_rule } => {
                self.u32_slab.push(2);
                self.write_vector_path(path);
                self.u32_slab.push(u32::from(encode_fill_rule(*fill_rule)));
            }
        }
    }

    fn write_stops(&mut self, stops: &[GradientStop]) {
        self.u32_slab.push(stops.len() as u32);
        for s in stops {
            self.write_f64(s.offset);
            self.write_color(s.color);
        }
    }

    fn write_brush(&mut self, brush: &PaintBrush) -> u8 {
        match brush {
            PaintBrush::Solid(c) => {
                self.u32_slab.push(0);
                self.write_color(*c);
                0
            }
            PaintBrush::LinearGradient {
                x0,
                y0,
                x1,
                y1,
                stops,
                spread,
            } => {
                self.u32_slab.push(1);
                self.write_f64(*x0);
                self.write_f64(*y0);
                self.write_f64(*x1);
                self.write_f64(*y1);
                self.write_stops(stops);
                self.u32_slab.push(u32::from(encode_spread(*spread)));
                1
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
                self.u32_slab.push(2);
                self.write_f64(*cx);
                self.write_f64(*cy);
                self.write_f64(*r);
                self.write_f64(*fx);
                self.write_f64(*fy);
                self.write_stops(stops);
                self.u32_slab.push(u32::from(encode_spread(*spread)));
                2
            }
            PaintBrush::ConicalGradient {
                cx,
                cy,
                start_angle,
                stops,
            } => {
                self.u32_slab.push(3);
                self.write_f64(*cx);
                self.write_f64(*cy);
                self.write_f64(*start_angle);
                self.write_stops(stops);
                3
            }
            PaintBrush::SquareGradient { rect, stops } => {
                self.u32_slab.push(4);
                self.write_rect(*rect);
                self.write_stops(stops);
                4
            }
            PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            } => {
                self.u32_slab.push(5);
                self.u32_slab.push(u32::from(encode_hatch(*kind)));
                self.write_color(*fg);
                if let Some(bgc) = bg {
                    self.u32_slab.push(1);
                    self.write_color(*bgc);
                } else {
                    self.u32_slab.push(0);
                }
                self.write_f64(*spacing_pt);
                self.write_f64(*line_width_pt);
                5
            }
            PaintBrush::ImagePattern {
                resource_id,
                mode,
                opacity,
                transform,
            } => {
                self.u32_slab.push(6);
                self.u32_slab.push(resource_id.0);
                self.u32_slab.push(u32::from(encode_image_fill_mode(*mode)));
                self.write_f32(*opacity);
                self.write_transform(transform);
                6
            }
        }
    }

    fn write_stroke_style(&mut self, s: &StrokeStyle) {
        self.write_f64(s.width);
        self.u32_slab.push(s.dash_array.len() as u32);
        for &d in &s.dash_array {
            self.write_f64(d);
        }
        self.write_f64(s.dash_offset);
        self.u32_slab.push(u32::from(encode_line_cap(s.cap)));
        self.u32_slab.push(u32::from(encode_line_join(s.join)));
        self.write_f64(s.miter_limit);
    }

    fn write_image_effect(&mut self, e: ImageEffectSpec) {
        self.u32_slab
            .push(u32::from(encode_image_effect_kind(e.kind)));
        let packed = (e.brightness as u8 as u32)
            | ((e.contrast as u8 as u32) << 8)
            | (u32::from(e.alpha) << 16)
            | (u32::from(e.watermark) << 24);
        self.u32_slab.push(packed);
    }

    fn write_opt_color(&mut self, c: Option<PaintColor>) {
        if let Some(col) = c {
            self.u32_slab.push(1);
            self.write_color(col);
        } else {
            self.u32_slab.push(0);
        }
    }

    fn write_text_decorations(&mut self, dec: &TextDecorations) {
        if dec.is_empty() {
            self.u32_slab.push(0);
            return;
        }
        self.u32_slab.push(1);
        if let Some(u) = dec.underline {
            self.u32_slab.push(1);
            self.u32_slab
                .push(u32::from(encode_underline_style(u.style)));
            self.write_opt_color(u.color);
            self.u32_slab
                .push(u32::from(encode_underline_pos(u.position)));
        } else {
            self.u32_slab.push(0);
        }
        if let Some(s) = dec.strikeout {
            self.u32_slab.push(1);
            self.u32_slab
                .push(u32::from(encode_strikeout_style(s.style)));
            self.write_opt_color(s.color);
        } else {
            self.u32_slab.push(0);
        }
        if let Some(o) = dec.overline {
            self.u32_slab.push(1);
            self.u32_slab
                .push(u32::from(encode_underline_style(o.style)));
            self.write_opt_color(o.color);
        } else {
            self.u32_slab.push(0);
        }
        self.u32_slab.push(dec.sym_marks.len() as u32);
        for m in &dec.sym_marks {
            self.write_f64(m.x);
            self.write_f64(m.y);
            self.u32_slab.push(u32::from(encode_sym_mark(m.kind)));
            self.write_f64(m.size_px);
            self.write_opt_color(m.color);
        }
        self.u32_slab
            .push(u32::from(encode_text_outline(dec.outline)));
        self.write_opt_color(dec.outline_color);
        if let Some(sh) = dec.shadow {
            self.u32_slab.push(1);
            self.u32_slab
                .push(u32::from(encode_text_shadow_kind(sh.kind)));
            self.write_f64(sh.offset_x_px);
            self.write_f64(sh.offset_y_px);
            self.write_color(sh.color);
        } else {
            self.u32_slab.push(0);
        }
        self.u32_slab.push(u32::from(encode_emboss(dec.emboss)));
        if let Some(rot) = dec.rotated {
            self.u32_slab.push(1);
            self.write_f64(rot.angle_deg);
            self.write_f64(rot.pivot_x);
            self.write_f64(rot.pivot_y);
        } else {
            self.u32_slab.push(0);
        }
        if let Some(ruby) = &dec.ruby {
            self.u32_slab.push(1);
            self.write_string(&ruby.main_text);
            self.write_string(&ruby.sub_text);
            self.u32_slab
                .push(u32::from(encode_ruby_pos(ruby.position)));
            self.u32_slab.push(u32::from(encode_ruby_align(ruby.align)));
            self.write_f64(ruby.sub_font_size_px);
            self.write_f64(ruby.sub_x);
            self.write_f64(ruby.sub_y);
            self.write_f64(ruby.sub_width_px);
        } else {
            self.u32_slab.push(0);
        }
        self.write_opt_color(dec.shade_color);
    }
}

struct SlabReader<'a> {
    u32_slab: &'a [u32],
    text_slab: &'a [u8],
    cursor: usize,
}

impl<'a> SlabReader<'a> {
    fn read_u32(&mut self) -> Option<u32> {
        let v = *self.u32_slab.get(self.cursor)?;
        self.cursor += 1;
        Some(v)
    }

    fn skip_f32_span(&mut self) -> Option<(u32, u32)> {
        let off = self.read_u32()?;
        let len = self.read_u32()?;
        Some((off, len))
    }

    fn read_f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.read_u32()?))
    }

    fn read_u64(&mut self) -> Option<u64> {
        let lo = u64::from(self.read_u32()?);
        let hi = u64::from(self.read_u32()?);
        Some(lo | (hi << 32))
    }

    fn read_f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(self.read_u64()?))
    }

    fn read_color(&mut self) -> Option<PaintColor> {
        Some(unpack_color(self.read_u32()?))
    }

    fn read_opt_color(&mut self) -> Option<Option<PaintColor>> {
        if self.read_u32()? != 0 {
            Some(Some(self.read_color()?))
        } else {
            Some(None)
        }
    }

    fn read_rect(&mut self) -> Option<RectPx> {
        let x = self.read_f64()?;
        let y = self.read_f64()?;
        let w = self.read_f64()?;
        let h = self.read_f64()?;
        Some(rect_px(x, y, w, h))
    }

    fn read_transform(&mut self) -> Option<Transform2D> {
        Some(Transform2D {
            a: self.read_f64()?,
            b: self.read_f64()?,
            c: self.read_f64()?,
            d: self.read_f64()?,
            e: self.read_f64()?,
            f: self.read_f64()?,
        })
    }

    fn read_string(&mut self) -> Option<String> {
        let off = self.read_u32()? as usize;
        let len = self.read_u32()? as usize;
        let end = off.checked_add(len)?;
        let bytes = self.text_slab.get(off..end)?;
        std::str::from_utf8(bytes).ok().map(str::to_string)
    }

    fn read_vector_path(&mut self) -> Option<VectorPath> {
        let count = self.read_u32()? as usize;
        let mut verbs = Vec::with_capacity(count);
        for _ in 0..count {
            let tag = self.read_u32()?;
            let v = match tag {
                0 => PathVerb::MoveTo {
                    x: self.read_f64()?,
                    y: self.read_f64()?,
                },
                1 => PathVerb::LineTo {
                    x: self.read_f64()?,
                    y: self.read_f64()?,
                },
                2 => PathVerb::QuadTo {
                    x1: self.read_f64()?,
                    y1: self.read_f64()?,
                    x: self.read_f64()?,
                    y: self.read_f64()?,
                },
                3 => PathVerb::CubicTo {
                    x1: self.read_f64()?,
                    y1: self.read_f64()?,
                    x2: self.read_f64()?,
                    y2: self.read_f64()?,
                    x: self.read_f64()?,
                    y: self.read_f64()?,
                },
                4 => PathVerb::Close,
                _ => return None,
            };
            verbs.push(v);
        }
        Some(VectorPath { verbs })
    }

    fn read_clip_shape(&mut self) -> Option<ClipShape> {
        match self.read_u32()? {
            0 => Some(ClipShape::Rect(self.read_rect()?)),
            1 => Some(ClipShape::RoundedRect {
                rect: self.read_rect()?,
                rx: self.read_f64()?,
                ry: self.read_f64()?,
            }),
            2 => Some(ClipShape::VectorPath {
                path: self.read_vector_path()?,
                fill_rule: decode_fill_rule(self.read_u32()? as u8)?,
            }),
            _ => None,
        }
    }

    fn read_stops(&mut self) -> Option<Vec<GradientStop>> {
        let count = self.read_u32()? as usize;
        let mut stops = Vec::with_capacity(count);
        for _ in 0..count {
            stops.push(GradientStop {
                offset: self.read_f64()?,
                color: self.read_color()?,
            });
        }
        Some(stops)
    }

    fn read_brush(&mut self) -> Option<PaintBrush> {
        match self.read_u32()? {
            0 => Some(PaintBrush::Solid(self.read_color()?)),
            1 => Some(PaintBrush::LinearGradient {
                x0: self.read_f64()?,
                y0: self.read_f64()?,
                x1: self.read_f64()?,
                y1: self.read_f64()?,
                stops: self.read_stops()?,
                spread: decode_spread(self.read_u32()? as u8)?,
            }),
            2 => Some(PaintBrush::RadialGradient {
                cx: self.read_f64()?,
                cy: self.read_f64()?,
                r: self.read_f64()?,
                fx: self.read_f64()?,
                fy: self.read_f64()?,
                stops: self.read_stops()?,
                spread: decode_spread(self.read_u32()? as u8)?,
            }),
            3 => Some(PaintBrush::ConicalGradient {
                cx: self.read_f64()?,
                cy: self.read_f64()?,
                start_angle: self.read_f64()?,
                stops: self.read_stops()?,
            }),
            4 => Some(PaintBrush::SquareGradient {
                rect: self.read_rect()?,
                stops: self.read_stops()?,
            }),
            5 => {
                let kind = decode_hatch(self.read_u32()? as u8)?;
                let fg = self.read_color()?;
                let bg = self.read_opt_color()?;
                let spacing_pt = self.read_f64()?;
                let line_width_pt = self.read_f64()?;
                Some(PaintBrush::HatchPattern {
                    kind,
                    fg,
                    bg,
                    spacing_pt,
                    line_width_pt,
                })
            }
            6 => Some(PaintBrush::ImagePattern {
                resource_id: ImageResourceId(self.read_u32()?),
                mode: decode_image_fill_mode(self.read_u32()? as u8)?,
                opacity: self.read_f32()?,
                transform: self.read_transform()?,
            }),
            _ => None,
        }
    }

    fn read_stroke_style(&mut self) -> Option<StrokeStyle> {
        let width = self.read_f64()?;
        let dash_len = self.read_u32()? as usize;
        let mut dash_array = Vec::with_capacity(dash_len);
        for _ in 0..dash_len {
            dash_array.push(self.read_f64()?);
        }
        let dash_offset = self.read_f64()?;
        let cap = decode_line_cap(self.read_u32()? as u8)?;
        let join = decode_line_join(self.read_u32()? as u8)?;
        let miter_limit = self.read_f64()?;
        Some(StrokeStyle {
            width,
            dash_array,
            dash_offset,
            cap,
            join,
            miter_limit,
        })
    }

    fn read_image_effect(&mut self) -> Option<ImageEffectSpec> {
        let kind = decode_image_effect_kind(self.read_u32()? as u8)?;
        let packed = self.read_u32()?;
        Some(ImageEffectSpec {
            kind,
            brightness: (packed & 0xff) as u8 as i8,
            contrast: ((packed >> 8) & 0xff) as u8 as i8,
            alpha: ((packed >> 16) & 0xff) as u8,
            watermark: ((packed >> 24) & 1) != 0,
        })
    }

    fn read_text_decorations(&mut self) -> Option<TextDecorations> {
        if self.read_u32()? == 0 {
            return Some(TextDecorations::default());
        }
        let underline = if self.read_u32()? != 0 {
            Some(UnderlineSpec {
                style: decode_underline_style(self.read_u32()? as u8)?,
                color: self.read_opt_color()?,
                position: decode_underline_pos(self.read_u32()? as u8)?,
            })
        } else {
            None
        };
        let strikeout = if self.read_u32()? != 0 {
            Some(StrikeoutSpec {
                style: decode_strikeout_style(self.read_u32()? as u8)?,
                color: self.read_opt_color()?,
            })
        } else {
            None
        };
        let overline = if self.read_u32()? != 0 {
            Some(OverlineSpec {
                style: decode_underline_style(self.read_u32()? as u8)?,
                color: self.read_opt_color()?,
            })
        } else {
            None
        };
        let mark_count = self.read_u32()? as usize;
        let mut sym_marks = Vec::with_capacity(mark_count);
        for _ in 0..mark_count {
            sym_marks.push(SymMarkPosition {
                x: self.read_f64()?,
                y: self.read_f64()?,
                kind: decode_sym_mark(self.read_u32()? as u8)?,
                size_px: self.read_f64()?,
                color: self.read_opt_color()?,
            });
        }
        let outline = decode_text_outline(self.read_u32()? as u8)?;
        let outline_color = self.read_opt_color()?;
        let shadow = if self.read_u32()? != 0 {
            Some(TextShadow {
                kind: decode_text_shadow_kind(self.read_u32()? as u8)?,
                offset_x_px: self.read_f64()?,
                offset_y_px: self.read_f64()?,
                color: self.read_color()?,
            })
        } else {
            None
        };
        let emboss = decode_emboss(self.read_u32()? as u8)?;
        let rotated = if self.read_u32()? != 0 {
            Some(RotatedText {
                angle_deg: self.read_f64()?,
                pivot_x: self.read_f64()?,
                pivot_y: self.read_f64()?,
            })
        } else {
            None
        };
        let ruby = if self.read_u32()? != 0 {
            Some(RubyRun {
                main_text: self.read_string()?,
                sub_text: self.read_string()?,
                position: decode_ruby_pos(self.read_u32()? as u8)?,
                align: decode_ruby_align(self.read_u32()? as u8)?,
                sub_font_size_px: self.read_f64()?,
                sub_x: self.read_f64()?,
                sub_y: self.read_f64()?,
                sub_width_px: self.read_f64()?,
            })
        } else {
            None
        };
        let shade_color = self.read_opt_color()?;
        Some(TextDecorations {
            underline,
            strikeout,
            overline,
            sym_marks,
            outline,
            outline_color,
            shadow,
            emboss,
            rotated,
            ruby,
            shade_color,
        })
    }
}

#[inline]
fn pack_color(c: PaintColor) -> u32 {
    u32::from_le_bytes([c.r, c.g, c.b, c.a])
}

#[inline]
fn unpack_color(v: u32) -> PaintColor {
    let [r, g, b, a] = v.to_le_bytes();
    PaintColor::rgba(r, g, b, a)
}

#[inline]
fn f64_to_f32_floor(v: f64) -> f32 {
    let f = v as f32;
    if f.is_finite() && f64::from(f) > v {
        if f > 0.0 {
            f32::from_bits(f.to_bits() - 1)
        } else if f < 0.0 {
            f32::from_bits(f.to_bits() + 1)
        } else {
            f32::from_bits(0x8000_0001)
        }
    } else {
        f
    }
}

#[inline]
fn f64_to_f32_ceil(v: f64) -> f32 {
    let f = v as f32;
    if f.is_finite() && f64::from(f) < v {
        if f > 0.0 {
            f32::from_bits(f.to_bits() + 1)
        } else if f < 0.0 {
            f32::from_bits(f.to_bits() - 1)
        } else {
            f32::from_bits(0x0000_0001)
        }
    } else {
        f
    }
}

#[inline]
fn rect_to_aabb_f32(r: RectPx) -> [f32; 4] {
    [
        f64_to_f32_floor(r.x),
        f64_to_f32_floor(r.y),
        f64_to_f32_ceil(r.x + r.width),
        f64_to_f32_ceil(r.y + r.height),
    ]
}

fn encode_blend_mode(m: BlendMode) -> u8 {
    match m {
        BlendMode::Normal => 0,
        BlendMode::Multiply => 1,
        BlendMode::Screen => 2,
        BlendMode::Overlay => 3,
        BlendMode::Darken => 4,
        BlendMode::Lighten => 5,
        BlendMode::ColorDodge => 6,
        BlendMode::ColorBurn => 7,
        BlendMode::HardLight => 8,
        BlendMode::SoftLight => 9,
        BlendMode::Difference => 10,
        BlendMode::Exclusion => 11,
    }
}

fn decode_blend_mode(v: u8) -> Option<BlendMode> {
    Some(match v {
        0 => BlendMode::Normal,
        1 => BlendMode::Multiply,
        2 => BlendMode::Screen,
        3 => BlendMode::Overlay,
        4 => BlendMode::Darken,
        5 => BlendMode::Lighten,
        6 => BlendMode::ColorDodge,
        7 => BlendMode::ColorBurn,
        8 => BlendMode::HardLight,
        9 => BlendMode::SoftLight,
        10 => BlendMode::Difference,
        11 => BlendMode::Exclusion,
        _ => return None,
    })
}

fn encode_fill_rule(r: FillRule) -> u8 {
    match r {
        FillRule::NonZero => 0,
        FillRule::EvenOdd => 1,
    }
}

fn decode_fill_rule(v: u8) -> Option<FillRule> {
    Some(match v {
        0 => FillRule::NonZero,
        1 => FillRule::EvenOdd,
        _ => return None,
    })
}

fn encode_spread(s: SpreadMode) -> u8 {
    match s {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

fn decode_spread(v: u8) -> Option<SpreadMode> {
    Some(match v {
        0 => SpreadMode::Pad,
        1 => SpreadMode::Reflect,
        2 => SpreadMode::Repeat,
        _ => return None,
    })
}

fn encode_hatch(h: HatchStyle) -> u8 {
    match h {
        HatchStyle::Horizontal => 0,
        HatchStyle::Vertical => 1,
        HatchStyle::BackSlash => 2,
        HatchStyle::Slash => 3,
        HatchStyle::Cross => 4,
        HatchStyle::CrossDiagonal => 5,
    }
}

fn decode_hatch(v: u8) -> Option<HatchStyle> {
    Some(match v {
        0 => HatchStyle::Horizontal,
        1 => HatchStyle::Vertical,
        2 => HatchStyle::BackSlash,
        3 => HatchStyle::Slash,
        4 => HatchStyle::Cross,
        5 => HatchStyle::CrossDiagonal,
        _ => return None,
    })
}

fn encode_image_fill_mode(m: ImageFillMode) -> u8 {
    match m {
        ImageFillMode::TileAll => 0,
        ImageFillMode::TileHorzTop => 1,
        ImageFillMode::TileHorzBottom => 2,
        ImageFillMode::TileVertLeft => 3,
        ImageFillMode::TileVertRight => 4,
        ImageFillMode::Total => 5,
        ImageFillMode::Zoom => 6,
        ImageFillMode::Center => 7,
        ImageFillMode::CenterTop => 8,
        ImageFillMode::CenterBottom => 9,
        ImageFillMode::LeftCenter => 10,
        ImageFillMode::LeftTop => 11,
        ImageFillMode::LeftBottom => 12,
        ImageFillMode::RightCenter => 13,
        ImageFillMode::RightTop => 14,
        ImageFillMode::RightBottom => 15,
    }
}

fn decode_image_fill_mode(v: u8) -> Option<ImageFillMode> {
    Some(match v {
        0 => ImageFillMode::TileAll,
        1 => ImageFillMode::TileHorzTop,
        2 => ImageFillMode::TileHorzBottom,
        3 => ImageFillMode::TileVertLeft,
        4 => ImageFillMode::TileVertRight,
        5 => ImageFillMode::Total,
        6 => ImageFillMode::Zoom,
        7 => ImageFillMode::Center,
        8 => ImageFillMode::CenterTop,
        9 => ImageFillMode::CenterBottom,
        10 => ImageFillMode::LeftCenter,
        11 => ImageFillMode::LeftTop,
        12 => ImageFillMode::LeftBottom,
        13 => ImageFillMode::RightCenter,
        14 => ImageFillMode::RightTop,
        15 => ImageFillMode::RightBottom,
        _ => return None,
    })
}

fn encode_line_cap(c: LineCap) -> u8 {
    match c {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

fn decode_line_cap(v: u8) -> Option<LineCap> {
    Some(match v {
        0 => LineCap::Butt,
        1 => LineCap::Round,
        2 => LineCap::Square,
        _ => return None,
    })
}

fn encode_line_join(j: LineJoin) -> u8 {
    match j {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    }
}

fn decode_line_join(v: u8) -> Option<LineJoin> {
    Some(match v {
        0 => LineJoin::Miter,
        1 => LineJoin::Round,
        2 => LineJoin::Bevel,
        _ => return None,
    })
}

fn encode_border_line_style(s: BorderLineStyle) -> u8 {
    match s {
        BorderLineStyle::None => 0,
        BorderLineStyle::Solid => 1,
        BorderLineStyle::Dash => 2,
        BorderLineStyle::Dot => 3,
        BorderLineStyle::DashDot => 4,
        BorderLineStyle::DashDotDot => 5,
        BorderLineStyle::LongDash => 6,
        BorderLineStyle::CircleDot => 7,
        BorderLineStyle::DoubleSlim => 8,
        BorderLineStyle::SlimThick => 9,
        BorderLineStyle::ThickSlim => 10,
        BorderLineStyle::SlimThickSlim => 11,
        BorderLineStyle::Wave => 12,
        BorderLineStyle::DoubleWave => 13,
        BorderLineStyle::Thick3D => 14,
        BorderLineStyle::Thick3DReverse => 15,
        BorderLineStyle::Slim3D => 16,
        BorderLineStyle::Slim3DReverse => 17,
    }
}

fn decode_border_line_style(v: u8) -> Option<BorderLineStyle> {
    BorderLineStyle::ALL.get(v as usize).copied()
}

fn encode_image_effect_kind(k: ImageEffectKind) -> u8 {
    match k {
        ImageEffectKind::RealPic => 0,
        ImageEffectKind::GrayScale => 1,
        ImageEffectKind::BlackWhite => 2,
        ImageEffectKind::Pattern8x8 => 3,
    }
}

fn decode_image_effect_kind(v: u8) -> Option<ImageEffectKind> {
    Some(match v {
        0 => ImageEffectKind::RealPic,
        1 => ImageEffectKind::GrayScale,
        2 => ImageEffectKind::BlackWhite,
        3 => ImageEffectKind::Pattern8x8,
        _ => return None,
    })
}

fn encode_control_mark(k: ControlMarkKind) -> u8 {
    match k {
        ControlMarkKind::ParaEnd => 0,
        ControlMarkKind::LineBreak => 1,
        ControlMarkKind::Space => 2,
        ControlMarkKind::Tab => 3,
        ControlMarkKind::Field => 4,
    }
}

fn decode_control_mark(v: u8) -> Option<ControlMarkKind> {
    Some(match v {
        0 => ControlMarkKind::ParaEnd,
        1 => ControlMarkKind::LineBreak,
        2 => ControlMarkKind::Space,
        3 => ControlMarkKind::Tab,
        4 => ControlMarkKind::Field,
        _ => return None,
    })
}

fn encode_underline_style(s: UnderlineStyle) -> u8 {
    match s {
        UnderlineStyle::None => 0,
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Dotted => 3,
        UnderlineStyle::Dashed => 4,
        UnderlineStyle::DashDot => 5,
        UnderlineStyle::DashDotDot => 6,
        UnderlineStyle::Wave => 7,
        UnderlineStyle::DoubleWave => 8,
        UnderlineStyle::Thick => 9,
    }
}

fn decode_underline_style(v: u8) -> Option<UnderlineStyle> {
    Some(match v {
        0 => UnderlineStyle::None,
        1 => UnderlineStyle::Single,
        2 => UnderlineStyle::Double,
        3 => UnderlineStyle::Dotted,
        4 => UnderlineStyle::Dashed,
        5 => UnderlineStyle::DashDot,
        6 => UnderlineStyle::DashDotDot,
        7 => UnderlineStyle::Wave,
        8 => UnderlineStyle::DoubleWave,
        9 => UnderlineStyle::Thick,
        _ => return None,
    })
}

fn encode_underline_pos(p: UnderlinePosition) -> u8 {
    match p {
        UnderlinePosition::Bottom => 0,
        UnderlinePosition::Top => 1,
        UnderlinePosition::Center => 2,
    }
}

fn decode_underline_pos(v: u8) -> Option<UnderlinePosition> {
    Some(match v {
        0 => UnderlinePosition::Bottom,
        1 => UnderlinePosition::Top,
        2 => UnderlinePosition::Center,
        _ => return None,
    })
}

fn encode_strikeout_style(s: StrikeoutStyle) -> u8 {
    match s {
        StrikeoutStyle::None => 0,
        StrikeoutStyle::Single => 1,
        StrikeoutStyle::Double => 2,
        StrikeoutStyle::Dashed => 3,
        StrikeoutStyle::Dotted => 4,
    }
}

fn decode_strikeout_style(v: u8) -> Option<StrikeoutStyle> {
    Some(match v {
        0 => StrikeoutStyle::None,
        1 => StrikeoutStyle::Single,
        2 => StrikeoutStyle::Double,
        3 => StrikeoutStyle::Dashed,
        4 => StrikeoutStyle::Dotted,
        _ => return None,
    })
}

fn encode_sym_mark(k: SymMarkKind) -> u8 {
    match k {
        SymMarkKind::None => 0,
        SymMarkKind::DotAbove => 1,
        SymMarkKind::RingAbove => 2,
        SymMarkKind::Caron => 3,
        SymMarkKind::Tilde => 4,
        SymMarkKind::DotMiddle => 5,
        SymMarkKind::Colon => 6,
        SymMarkKind::Comma => 7,
        SymMarkKind::SesameFilled => 8,
        SymMarkKind::SesameOpen => 9,
    }
}

fn decode_sym_mark(v: u8) -> Option<SymMarkKind> {
    Some(match v {
        0 => SymMarkKind::None,
        1 => SymMarkKind::DotAbove,
        2 => SymMarkKind::RingAbove,
        3 => SymMarkKind::Caron,
        4 => SymMarkKind::Tilde,
        5 => SymMarkKind::DotMiddle,
        6 => SymMarkKind::Colon,
        7 => SymMarkKind::Comma,
        8 => SymMarkKind::SesameFilled,
        9 => SymMarkKind::SesameOpen,
        _ => return None,
    })
}

fn encode_text_outline(s: TextOutlineStyle) -> u8 {
    match s {
        TextOutlineStyle::None => 0,
        TextOutlineStyle::Solid => 1,
        TextOutlineStyle::Dotted => 2,
        TextOutlineStyle::ThickSolid => 3,
        TextOutlineStyle::Dashed => 4,
        TextOutlineStyle::DashDot => 5,
        TextOutlineStyle::DashDotDot => 6,
    }
}

fn decode_text_outline(v: u8) -> Option<TextOutlineStyle> {
    Some(match v {
        0 => TextOutlineStyle::None,
        1 => TextOutlineStyle::Solid,
        2 => TextOutlineStyle::Dotted,
        3 => TextOutlineStyle::ThickSolid,
        4 => TextOutlineStyle::Dashed,
        5 => TextOutlineStyle::DashDot,
        6 => TextOutlineStyle::DashDotDot,
        _ => return None,
    })
}

fn encode_text_shadow_kind(k: TextShadowKind) -> u8 {
    match k {
        TextShadowKind::None => 0,
        TextShadowKind::Drop => 1,
        TextShadowKind::Continuous => 2,
    }
}

fn decode_text_shadow_kind(v: u8) -> Option<TextShadowKind> {
    Some(match v {
        0 => TextShadowKind::None,
        1 => TextShadowKind::Drop,
        2 => TextShadowKind::Continuous,
        _ => return None,
    })
}

fn encode_emboss(e: EmbossMode) -> u8 {
    match e {
        EmbossMode::None => 0,
        EmbossMode::Emboss => 1,
        EmbossMode::Engrave => 2,
    }
}

fn decode_emboss(v: u8) -> Option<EmbossMode> {
    Some(match v {
        0 => EmbossMode::None,
        1 => EmbossMode::Emboss,
        2 => EmbossMode::Engrave,
        _ => return None,
    })
}

fn encode_ruby_pos(p: RubyPosition) -> u8 {
    match p {
        RubyPosition::Top => 0,
        RubyPosition::Bottom => 1,
        RubyPosition::Center => 2,
    }
}

fn decode_ruby_pos(v: u8) -> Option<RubyPosition> {
    Some(match v {
        0 => RubyPosition::Top,
        1 => RubyPosition::Bottom,
        2 => RubyPosition::Center,
        _ => return None,
    })
}

fn encode_ruby_align(a: RubyAlign) -> u8 {
    match a {
        RubyAlign::Left => 0,
        RubyAlign::Center => 1,
        RubyAlign::Right => 2,
        RubyAlign::Distribute => 3,
        RubyAlign::Divide => 4,
    }
}

fn decode_ruby_align(v: u8) -> Option<RubyAlign> {
    Some(match v {
        0 => RubyAlign::Left,
        1 => RubyAlign::Center,
        2 => RubyAlign::Right,
        3 => RubyAlign::Distribute,
        4 => RubyAlign::Divide,
        _ => return None,
    })
}

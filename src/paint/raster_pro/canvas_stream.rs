//! Ultra-compact zero-JSON little-endian binary Canvas2D command stream (`H2C1`).
//!
//! Serializes [`SceneLayerTree`] full frames, [`DirtyTiles`] incremental partial frames,
//! and [`GlyphAtlas`] A8 texture upload deltas into a single flat `Vec<u8>` (`Uint8Array`
//! across the WASM boundary) using string & image intern tables, 1-byte opcodes, and
//! packed `f32`/`u32`/`u16`/`u8` payloads — eliminating JSON serialization & GC overhead.

use crate::paint::capabilities::RenderProfile;
use crate::paint::commands::{
    BorderLineStyle, ControlMarkKind, EmbossMode, FillRule, GradientStop, ImageEffectKind,
    ImageEffectSpec, ImageFillMode, LineCap, LineJoin, LinkAnnotation, LinkTarget, OverlineSpec,
    PaintBrush, PaintColor, PaintCommand, PathVerb, RotatedText, RubyAlign, RubyPosition, RubyRun,
    SpreadMode, StrikeoutSpec, StrikeoutStyle, StrokeStyle, SymMarkKind, SymMarkPosition,
    TextDecorations, TextOutlineStyle, TextShadow, TextShadowKind, UnderlinePosition,
    UnderlineSpec, UnderlineStyle, VectorPath,
};
use crate::paint::glyph_atlas::{GlyphAtlas, GlyphAtlasKey};
use crate::paint::raster_pro::{RasterError, RasterResult};
use crate::paint::resources::{FontResourceId, ImageResourceId};
use crate::paint::text_source::TextSourceId;
use crate::paint::tiles::{DirtyTiles, replay_dirty_tiles};
use crate::paint::tree::{BlendMode, ClipShape, SceneLayerTree, Transform2D};
use crate::paint::{HatchStyle, rect_px};
use crate::units::RectPx;
use base64::Engine as _;
use std::collections::HashMap;

/// 4-byte binary wire protocol magic (`H2C1` = hwp2x Canvas2D stream v1).
pub const CANVAS_STREAM_MAGIC: [u8; 4] = *b"H2C1";

/// Current wire protocol format version.
pub const CANVAS_STREAM_VERSION: u16 = 1;

const FLAG_PARTIAL_DIRTY_FRAME: u16 = 1 << 0;
const FLAG_HAS_GLYPH_DELTAS: u16 = 1 << 1;
const FLAG_PRINT_PROFILE: u16 = 1 << 2;

const MAX_TABLE_ENTRIES: usize = 1_000_000;
const MAX_COMMANDS: usize = 5_000_000;
const MAX_GLYPH_DELTAS: usize = 250_000;

/// 1-byte command opcode tags inside the `H2C1` binary stream.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanvasOpcode {
    Save = 0x01,
    Restore = 0x02,
    ConcatTransform = 0x03,
    PushClip = 0x04,
    PopClip = 0x05,
    PushOpacity = 0x06,
    PopOpacity = 0x07,
    FillRect = 0x08,
    StrokeRect = 0x09,
    StrokeLine = 0x0A,
    DrawEllipse = 0x0B,
    FillPath = 0x0C,
    StrokePath = 0x0D,
    DrawImage = 0x0E,
    DrawInlineImage = 0x0F,
    DrawText = 0x10,
    DrawGlyphOutline = 0x11,
    TabLeader = 0x12,
    TextControlMark = 0x13,
    Annotation = 0x14,
    DebugBox = 0x15,
    EndOfStream = 0xFF,
}

impl CanvasOpcode {
    fn from_u8(byte: u8) -> RasterResult<Self> {
        match byte {
            0x01 => Ok(Self::Save),
            0x02 => Ok(Self::Restore),
            0x03 => Ok(Self::ConcatTransform),
            0x04 => Ok(Self::PushClip),
            0x05 => Ok(Self::PopClip),
            0x06 => Ok(Self::PushOpacity),
            0x07 => Ok(Self::PopOpacity),
            0x08 => Ok(Self::FillRect),
            0x09 => Ok(Self::StrokeRect),
            0x0A => Ok(Self::StrokeLine),
            0x0B => Ok(Self::DrawEllipse),
            0x0C => Ok(Self::FillPath),
            0x0D => Ok(Self::StrokePath),
            0x0E => Ok(Self::DrawImage),
            0x0F => Ok(Self::DrawInlineImage),
            0x10 => Ok(Self::DrawText),
            0x11 => Ok(Self::DrawGlyphOutline),
            0x12 => Ok(Self::TabLeader),
            0x13 => Ok(Self::TextControlMark),
            0x14 => Ok(Self::Annotation),
            0x15 => Ok(Self::DebugBox),
            0xFF => Ok(Self::EndOfStream),
            other => Err(RasterError::MalformedStream(format!(
                "unknown H2C1 opcode 0x{other:02X}"
            ))),
        }
    }
}

/// Incremental A8 glyph atlas upload packet carried inside a binary Canvas2D stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphUploadDelta {
    pub key: GlyphAtlasKey,
    pub page_index: u16,
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub bearing_x: i16,
    pub bearing_y: i16,
    pub alpha_pixels: Vec<u8>,
}

/// Extract upload deltas for a batch of newly rasterized keys from a [`GlyphAtlas`].
pub fn extract_glyph_atlas_deltas(
    atlas: &GlyphAtlas,
    keys: &[GlyphAtlasKey],
) -> Vec<GlyphUploadDelta> {
    let mut deltas = Vec::with_capacity(keys.len());
    for &key in keys {
        let Some(entry) = atlas.peek(key) else {
            continue;
        };
        let w = entry.w as usize;
        let h = entry.h as usize;
        let mut alpha_pixels = Vec::with_capacity(w * h);
        for ly in 0..entry.h {
            for lx in 0..entry.w {
                alpha_pixels.push(atlas.glyph_alpha(&entry, lx, ly));
            }
        }
        deltas.push(GlyphUploadDelta {
            key,
            page_index: entry.page_index,
            x: entry.x,
            y: entry.y,
            w: entry.w,
            h: entry.h,
            bearing_x: entry.bearing_x,
            bearing_y: entry.bearing_y,
            alpha_pixels,
        });
    }
    deltas
}

/// Replay decoded [`GlyphUploadDelta`] packets into a receiving [`GlyphAtlas`].
/// Returns the number of glyphs successfully inserted.
pub fn apply_glyph_atlas_deltas(atlas: &mut GlyphAtlas, deltas: &[GlyphUploadDelta]) -> usize {
    let mut inserted = 0usize;
    for d in deltas {
        if atlas
            .insert(d.key, d.w, d.h, d.bearing_x, d.bearing_y, &d.alpha_pixels)
            .is_some()
        {
            inserted += 1;
        }
    }
    inserted
}

/// Interned inline image blob in the `H2C1` binary stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternedImageBlob {
    pub mime: String,
    pub is_raw_decoded_base64: bool,
    pub payload: Vec<u8>,
}

/// Wire compactness and command telemetry returned alongside an encoded `H2C1` stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasStreamStats {
    pub binary_bytes: usize,
    pub json_bytes: usize,
    /// `json_bytes / binary_bytes` (`> 1.0` means binary is smaller than JSON).
    pub compression_ratio: f64,
    pub command_count: usize,
    pub interned_strings: usize,
    pub interned_images: usize,
    pub dirty_tile_count: usize,
    pub glyph_delta_count: usize,
}

/// Encoded `H2C1` flat binary buffer paired with compactness & command count statistics.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodedCanvasStream {
    pub bytes: Vec<u8>,
    pub stats: CanvasStreamStats,
}

/// Full decoded representation of an `H2C1` binary Canvas2D command stream.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedCanvasStream {
    pub version: u16,
    pub is_partial_frame: bool,
    pub profile: RenderProfile,
    pub page_index: usize,
    pub revision: u64,
    pub width_px: f32,
    pub height_px: f32,
    pub scale: f32,
    pub dirty_grid_dims: Option<(u32, u32)>,
    pub dirty_tile_coords: Vec<(u32, u32)>,
    pub dirty_rects_css: Vec<RectPx>,
    pub dirty_rects_device: Vec<RectPx>,
    pub full_invalidation: bool,
    pub glyph_deltas: Vec<GlyphUploadDelta>,
    pub commands: Vec<PaintCommand>,
    pub interned_strings: Vec<String>,
    pub interned_images: Vec<InternedImageBlob>,
}

/// Encode a full [`SceneLayerTree`] into an ultra-compact `H2C1` binary Canvas2D stream.
pub fn encode_scene_to_binary_stream(tree: &SceneLayerTree) -> EncodedCanvasStream {
    encode_scene_with_glyph_deltas(tree, &[])
}

/// Encode a full [`SceneLayerTree`] plus optional [`GlyphAtlas`] upload deltas into `H2C1`.
pub fn encode_scene_with_glyph_deltas(
    tree: &SceneLayerTree,
    glyph_deltas: &[GlyphUploadDelta],
) -> EncodedCanvasStream {
    let commands = tree.flatten_to_commands();
    let json_bytes = serde_json::to_vec(&commands).map_or(0, |v| v.len());
    encode_commands_internal(tree, &commands, None, 1.0, glyph_deltas, json_bytes)
}

/// Encode an incremental [`DirtyTiles`] partial frame + optional [`GlyphAtlas`] upload deltas
/// into a compact `H2C1` binary Canvas2D stream for 60fps WASM interactive redraw.
pub fn encode_dirty_tiles_to_binary_stream(
    tree: &SceneLayerTree,
    dirty: &DirtyTiles,
    dpi: f64,
    glyph_deltas: &[GlyphUploadDelta],
) -> EncodedCanvasStream {
    let effective_dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        96.0
    };
    let scale = (effective_dpi / 96.0).max(1e-3);
    let commands = replay_dirty_tiles(tree, &dirty.mask, effective_dpi);
    let json_bytes = serde_json::to_vec(&(&commands, dirty)).map_or(0, |v| v.len());
    encode_commands_internal(
        tree,
        &commands,
        Some(dirty),
        scale,
        glyph_deltas,
        json_bytes,
    )
}

// ============================================================================
// Binary Encoder Internals
// ============================================================================

struct InternTables {
    strings: Vec<String>,
    string_map: HashMap<String, u32>,
    images: Vec<InternedImageBlob>,
    image_map: HashMap<(String, String), u32>,
}

impl InternTables {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            string_map: HashMap::new(),
            images: Vec::new(),
            image_map: HashMap::new(),
        }
    }

    fn intern_str(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.string_map.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        let owned = s.to_owned();
        self.strings.push(owned.clone());
        self.string_map.insert(owned, id);
        id
    }

    fn intern_inline_image(&mut self, mime: &str, data_base64: &str) -> u32 {
        let key = (mime.to_owned(), data_base64.to_owned());
        if let Some(&id) = self.image_map.get(&key) {
            return id;
        }
        let id = self.images.len() as u32;
        // Decode valid canonical base64 to raw binary bytes (saves ~33% over base64 text)
        // only when re-encoding produces the exact same string (guaranteed 100% lossless).
        let (is_raw, payload) = match base64::engine::general_purpose::STANDARD.decode(data_base64)
        {
            Ok(raw) if base64::engine::general_purpose::STANDARD.encode(&raw) == data_base64 => {
                (true, raw)
            }
            _ => (false, data_base64.as_bytes().to_vec()),
        };
        self.intern_str(mime);
        self.images.push(InternedImageBlob {
            mime: mime.to_owned(),
            is_raw_decoded_base64: is_raw,
            payload,
        });
        self.image_map.insert(key, id);
        id
    }
}

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    #[inline]
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    fn i8(&mut self, v: i8) {
        self.buf.push(v as u8);
    }

    #[inline]
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn f64_as_f32(&mut self, v: f64) {
        self.f32(v as f32);
    }

    #[inline]
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    #[inline]
    fn color(&mut self, c: PaintColor) {
        self.buf.extend_from_slice(&[c.r, c.g, c.b, c.a]);
    }

    #[inline]
    fn rect(&mut self, r: RectPx) {
        self.f64_as_f32(r.x);
        self.f64_as_f32(r.y);
        self.f64_as_f32(r.width);
        self.f64_as_f32(r.height);
    }

    #[inline]
    fn transform(&mut self, t: &Transform2D) {
        self.f64_as_f32(t.a);
        self.f64_as_f32(t.b);
        self.f64_as_f32(t.c);
        self.f64_as_f32(t.d);
        self.f64_as_f32(t.e);
        self.f64_as_f32(t.f);
    }
}

fn encode_commands_internal(
    tree: &SceneLayerTree,
    commands: &[PaintCommand],
    dirty: Option<&DirtyTiles>,
    scale: f64,
    glyph_deltas: &[GlyphUploadDelta],
    json_bytes: usize,
) -> EncodedCanvasStream {
    let mut tables = InternTables::new();
    let mut cmd_writer = BinWriter::with_capacity(commands.len() * 24 + 16);

    for cmd in commands {
        encode_command(&mut cmd_writer, &mut tables, cmd);
    }
    cmd_writer.u8(CanvasOpcode::EndOfStream as u8);

    // Assemble final wire packet: header -> intern tables -> dirty header -> glyph deltas -> commands
    let mut out = BinWriter::with_capacity(cmd_writer.buf.len() + 256);
    out.bytes(&CANVAS_STREAM_MAGIC);
    out.u16(CANVAS_STREAM_VERSION);

    let mut flags = 0u16;
    if dirty.is_some() {
        flags |= FLAG_PARTIAL_DIRTY_FRAME;
    }
    if !glyph_deltas.is_empty() {
        flags |= FLAG_HAS_GLYPH_DELTAS;
    }
    if tree.profile == RenderProfile::Print {
        flags |= FLAG_PRINT_PROFILE;
    }
    out.u16(flags);

    out.u32(tree.page_index as u32);
    out.u64(tree.revision);
    out.f64_as_f32(tree.width_px);
    out.f64_as_f32(tree.height_px);
    out.f64_as_f32(scale);

    // String intern table
    out.u32(tables.strings.len() as u32);
    for s in &tables.strings {
        out.u32(s.len() as u32);
        out.bytes(s.as_bytes());
    }

    // Image blob intern table
    out.u32(tables.images.len() as u32);
    for img in &tables.images {
        let mime_id = tables.string_map[&img.mime];
        out.u32(mime_id);
        out.u8(u8::from(img.is_raw_decoded_base64));
        out.u32(img.payload.len() as u32);
        out.bytes(&img.payload);
    }

    // Optional dirty tile header
    let dirty_tile_count = if let Some(d) = dirty {
        out.u32(d.mask.cols());
        out.u32(d.mask.rows());
        out.u8(u8::from(d.full_invalidation));
        out.u32(d.tile_coords.len() as u32);
        for &(tx, ty) in &d.tile_coords {
            out.u16(tx as u16);
            out.u16(ty as u16);
        }
        out.u32(d.dirty_rects_css.len() as u32);
        for &r in &d.dirty_rects_css {
            out.rect(r);
        }
        out.u32(d.dirty_rects_device.len() as u32);
        for &r in &d.dirty_rects_device {
            out.rect(r);
        }
        d.tile_coords.len()
    } else {
        0
    };

    // Optional GlyphAtlas upload delta section
    if !glyph_deltas.is_empty() {
        out.u32(glyph_deltas.len() as u32);
        for g in glyph_deltas {
            out.u64(g.key.0);
            out.u16(g.page_index);
            out.u16(g.x);
            out.u16(g.y);
            out.u16(g.w);
            out.u16(g.h);
            out.i16(g.bearing_x);
            out.i16(g.bearing_y);
            out.u32(g.alpha_pixels.len() as u32);
            out.bytes(&g.alpha_pixels);
        }
    }

    // Command count + packed opcodes
    out.u32(commands.len() as u32);
    out.bytes(&cmd_writer.buf);

    let binary_bytes = out.buf.len();
    let compression_ratio = if binary_bytes == 0 {
        1.0
    } else {
        json_bytes as f64 / binary_bytes as f64
    };

    EncodedCanvasStream {
        bytes: out.buf,
        stats: CanvasStreamStats {
            binary_bytes,
            json_bytes,
            compression_ratio,
            command_count: commands.len(),
            interned_strings: tables.strings.len(),
            interned_images: tables.images.len(),
            dirty_tile_count,
            glyph_delta_count: glyph_deltas.len(),
        },
    }
}

fn encode_command(w: &mut BinWriter, t: &mut InternTables, cmd: &PaintCommand) {
    match cmd {
        PaintCommand::Save => w.u8(CanvasOpcode::Save as u8),
        PaintCommand::Restore => w.u8(CanvasOpcode::Restore as u8),
        PaintCommand::ConcatTransform(m) => {
            w.u8(CanvasOpcode::ConcatTransform as u8);
            w.transform(m);
        }
        PaintCommand::PushClip { shape } => {
            w.u8(CanvasOpcode::PushClip as u8);
            encode_clip_shape(w, shape);
        }
        PaintCommand::PopClip => w.u8(CanvasOpcode::PopClip as u8),
        PaintCommand::PushOpacity {
            opacity,
            blend_mode,
            isolated,
        } => {
            w.u8(CanvasOpcode::PushOpacity as u8);
            w.f32(*opacity);
            w.u8(blend_mode_to_u8(*blend_mode));
            w.u8(u8::from(*isolated));
        }
        PaintCommand::PopOpacity => w.u8(CanvasOpcode::PopOpacity as u8),
        PaintCommand::FillRect { rect, brush } => {
            w.u8(CanvasOpcode::FillRect as u8);
            w.rect(*rect);
            encode_brush(w, brush);
        }
        PaintCommand::StrokeRect {
            rect,
            stroke,
            color,
        } => {
            w.u8(CanvasOpcode::StrokeRect as u8);
            w.rect(*rect);
            encode_stroke(w, stroke);
            w.color(*color);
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
            w.u8(CanvasOpcode::StrokeLine as u8);
            w.f64_as_f32(*x1);
            w.f64_as_f32(*y1);
            w.f64_as_f32(*x2);
            w.f64_as_f32(*y2);
            encode_stroke(w, stroke);
            w.color(*color);
            w.u8(border_style_to_u8(*border_style));
        }
        PaintCommand::DrawEllipse {
            cx,
            cy,
            rx,
            ry,
            fill,
            stroke,
        } => {
            w.u8(CanvasOpcode::DrawEllipse as u8);
            w.f64_as_f32(*cx);
            w.f64_as_f32(*cy);
            w.f64_as_f32(*rx);
            w.f64_as_f32(*ry);
            let mut flags = 0u8;
            if fill.is_some() {
                flags |= 1;
            }
            if stroke.is_some() {
                flags |= 2;
            }
            w.u8(flags);
            if let Some(b) = fill {
                encode_brush(w, b);
            }
            if let Some((st, col)) = stroke {
                encode_stroke(w, st);
                w.color(*col);
            }
        }
        PaintCommand::FillPath {
            path,
            fill_rule,
            brush,
        } => {
            w.u8(CanvasOpcode::FillPath as u8);
            w.u8(fill_rule_to_u8(*fill_rule));
            encode_path(w, path);
            encode_brush(w, brush);
        }
        PaintCommand::StrokePath {
            path,
            stroke,
            color,
        } => {
            w.u8(CanvasOpcode::StrokePath as u8);
            encode_path(w, path);
            encode_stroke(w, stroke);
            w.color(*color);
        }
        PaintCommand::DrawImage {
            rect,
            resource_id,
            source_crop,
            opacity,
            effect,
        } => {
            w.u8(CanvasOpcode::DrawImage as u8);
            w.rect(*rect);
            w.u32(resource_id.0);
            if let Some(crop) = source_crop {
                w.u8(1);
                w.rect(*crop);
            } else {
                w.u8(0);
            }
            w.f32(*opacity);
            w.u8(image_effect_kind_to_u8(effect.kind));
            w.i8(effect.brightness);
            w.i8(effect.contrast);
            w.u8(effect.alpha);
            w.u8(u8::from(effect.watermark));
        }
        PaintCommand::DrawInlineImage {
            rect,
            mime,
            data_base64,
            opacity,
        } => {
            w.u8(CanvasOpcode::DrawInlineImage as u8);
            w.rect(*rect);
            let img_id = t.intern_inline_image(mime, data_base64);
            w.u32(img_id);
            w.f32(*opacity);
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
            w.u8(CanvasOpcode::DrawText as u8);
            w.f64_as_f32(*x);
            w.f64_as_f32(*y);
            w.f64_as_f32(*font_size_px);
            w.f64_as_f32(*width_px);
            let text_id = t.intern_str(text);
            let font_id = t.intern_str(font_family);
            w.u32(text_id);
            w.u32(font_id);
            w.color(*color);
            w.u16(*ratio_percent);
            w.i16(*spacing_percent);

            let has_decor = !decorations.is_empty();
            let mut flags = 0u8;
            if *bold {
                flags |= 1 << 0;
            }
            if *italic {
                flags |= 1 << 1;
            }
            if *editor_only {
                flags |= 1 << 2;
            }
            if font_resource_id.is_some() {
                flags |= 1 << 3;
            }
            if source_id.is_some() {
                flags |= 1 << 4;
            }
            if has_decor {
                flags |= 1 << 5;
            }
            w.u8(flags);

            if let Some(fid) = font_resource_id {
                w.u32(fid.0);
            }
            if let Some(sid) = source_id {
                w.u32(sid.0);
            }
            if has_decor {
                encode_text_decorations(w, t, decorations);
            }
        }
        PaintCommand::DrawGlyphOutline {
            x,
            y,
            path,
            fill,
            stroke,
        } => {
            w.u8(CanvasOpcode::DrawGlyphOutline as u8);
            w.f64_as_f32(*x);
            w.f64_as_f32(*y);
            encode_path(w, path);
            let mut flags = 0u8;
            if fill.is_some() {
                flags |= 1;
            }
            if stroke.is_some() {
                flags |= 2;
            }
            w.u8(flags);
            if let Some(c) = fill {
                w.color(*c);
            }
            if let Some((st, col)) = stroke {
                encode_stroke(w, st);
                w.color(*col);
            }
        }
        PaintCommand::TabLeader {
            x1,
            x2,
            baseline_y,
            style,
            color,
            font_size_px,
        } => {
            w.u8(CanvasOpcode::TabLeader as u8);
            w.f64_as_f32(*x1);
            w.f64_as_f32(*x2);
            w.f64_as_f32(*baseline_y);
            w.f64_as_f32(*font_size_px);
            w.u8(border_style_to_u8(*style));
            w.color(*color);
        }
        PaintCommand::TextControlMark { rect, kind, color } => {
            w.u8(CanvasOpcode::TextControlMark as u8);
            w.rect(*rect);
            w.u8(control_mark_to_u8(*kind));
            w.color(*color);
        }
        PaintCommand::Annotation(link) => {
            w.u8(CanvasOpcode::Annotation as u8);
            w.rect(link.rect);
            match &link.target {
                LinkTarget::Uri(uri) => {
                    w.u8(0);
                    let id = t.intern_str(uri);
                    w.u32(id);
                }
                LinkTarget::InternalDest { page, x, y } => {
                    w.u8(1);
                    w.u32(*page as u32);
                    w.f64_as_f32(*x);
                    w.f64_as_f32(*y);
                }
            }
            if let Some(title) = &link.title {
                w.u8(1);
                let id = t.intern_str(title);
                w.u32(id);
            } else {
                w.u8(0);
            }
        }
        PaintCommand::DebugBox {
            rect,
            label,
            is_table,
        } => {
            w.u8(CanvasOpcode::DebugBox as u8);
            w.rect(*rect);
            let id = t.intern_str(label);
            w.u32(id);
            w.u8(u8::from(*is_table));
        }
    }
}

fn encode_clip_shape(w: &mut BinWriter, shape: &ClipShape) {
    match shape {
        ClipShape::Rect(r) => {
            w.u8(0);
            w.rect(*r);
        }
        ClipShape::RoundedRect { rect, rx, ry } => {
            w.u8(1);
            w.rect(*rect);
            w.f64_as_f32(*rx);
            w.f64_as_f32(*ry);
        }
        ClipShape::VectorPath { path, fill_rule } => {
            w.u8(2);
            w.u8(fill_rule_to_u8(*fill_rule));
            encode_path(w, path);
        }
    }
}

fn encode_path(w: &mut BinWriter, path: &VectorPath) {
    w.u32(path.verbs.len() as u32);
    for verb in &path.verbs {
        match *verb {
            PathVerb::MoveTo { x, y } => {
                w.u8(0);
                w.f64_as_f32(x);
                w.f64_as_f32(y);
            }
            PathVerb::LineTo { x, y } => {
                w.u8(1);
                w.f64_as_f32(x);
                w.f64_as_f32(y);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                w.u8(2);
                w.f64_as_f32(x1);
                w.f64_as_f32(y1);
                w.f64_as_f32(x);
                w.f64_as_f32(y);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                w.u8(3);
                w.f64_as_f32(x1);
                w.f64_as_f32(y1);
                w.f64_as_f32(x2);
                w.f64_as_f32(y2);
                w.f64_as_f32(x);
                w.f64_as_f32(y);
            }
            PathVerb::Close => {
                w.u8(4);
            }
        }
    }
}

fn encode_stops(w: &mut BinWriter, stops: &[GradientStop]) {
    w.u16(stops.len().min(u16::MAX as usize) as u16);
    for s in stops.iter().take(u16::MAX as usize) {
        w.f64_as_f32(s.offset);
        w.color(s.color);
    }
}

fn encode_brush(w: &mut BinWriter, brush: &PaintBrush) {
    match brush {
        PaintBrush::Solid(c) => {
            w.u8(0);
            w.color(*c);
        }
        PaintBrush::LinearGradient {
            x0,
            y0,
            x1,
            y1,
            stops,
            spread,
        } => {
            w.u8(1);
            w.f64_as_f32(*x0);
            w.f64_as_f32(*y0);
            w.f64_as_f32(*x1);
            w.f64_as_f32(*y1);
            w.u8(spread_to_u8(*spread));
            encode_stops(w, stops);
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
            w.u8(2);
            w.f64_as_f32(*cx);
            w.f64_as_f32(*cy);
            w.f64_as_f32(*r);
            w.f64_as_f32(*fx);
            w.f64_as_f32(*fy);
            w.u8(spread_to_u8(*spread));
            encode_stops(w, stops);
        }
        PaintBrush::ConicalGradient {
            cx,
            cy,
            start_angle,
            stops,
        } => {
            w.u8(3);
            w.f64_as_f32(*cx);
            w.f64_as_f32(*cy);
            w.f64_as_f32(*start_angle);
            encode_stops(w, stops);
        }
        PaintBrush::SquareGradient { rect, stops } => {
            w.u8(4);
            w.rect(*rect);
            encode_stops(w, stops);
        }
        PaintBrush::HatchPattern {
            kind,
            fg,
            bg,
            spacing_pt,
            line_width_pt,
        } => {
            w.u8(5);
            w.u8(hatch_to_u8(*kind));
            w.color(*fg);
            if let Some(c) = bg {
                w.u8(1);
                w.color(*c);
            } else {
                w.u8(0);
            }
            w.f64_as_f32(*spacing_pt);
            w.f64_as_f32(*line_width_pt);
        }
        PaintBrush::ImagePattern {
            resource_id,
            mode,
            opacity,
            transform,
        } => {
            w.u8(6);
            w.u32(resource_id.0);
            w.u8(image_fill_mode_to_u8(*mode));
            w.f32(*opacity);
            w.transform(transform);
        }
    }
}

fn encode_stroke(w: &mut BinWriter, s: &StrokeStyle) {
    w.f64_as_f32(s.width);
    let has_dash = !s.dash_array.is_empty() || s.dash_offset != 0.0;
    let custom_miter = (s.miter_limit - 4.0).abs() > 1e-6;
    let flags = (line_cap_to_u8(s.cap) & 0x03)
        | ((line_join_to_u8(s.join) & 0x03) << 2)
        | (u8::from(has_dash) << 4)
        | (u8::from(custom_miter) << 5);
    w.u8(flags);
    if has_dash {
        w.u16(s.dash_array.len().min(u16::MAX as usize) as u16);
        for &d in s.dash_array.iter().take(u16::MAX as usize) {
            w.f64_as_f32(d);
        }
        w.f64_as_f32(s.dash_offset);
    }
    if custom_miter {
        w.f64_as_f32(s.miter_limit);
    }
}

fn encode_opt_color(w: &mut BinWriter, c: Option<PaintColor>) {
    if let Some(col) = c {
        w.u8(1);
        w.color(col);
    } else {
        w.u8(0);
    }
}

fn encode_text_decorations(w: &mut BinWriter, t: &mut InternTables, d: &TextDecorations) {
    let mut mask = 0u16;
    if d.underline.is_some() {
        mask |= 1 << 0;
    }
    if d.strikeout.is_some() {
        mask |= 1 << 1;
    }
    if d.overline.is_some() {
        mask |= 1 << 2;
    }
    if !d.sym_marks.is_empty() {
        mask |= 1 << 3;
    }
    if d.outline != TextOutlineStyle::None || d.outline_color.is_some() {
        mask |= 1 << 4;
    }
    if d.shadow.is_some() {
        mask |= 1 << 5;
    }
    if d.emboss != EmbossMode::None {
        mask |= 1 << 6;
    }
    if d.rotated.is_some() {
        mask |= 1 << 7;
    }
    if d.ruby.is_some() {
        mask |= 1 << 8;
    }
    if d.shade_color.is_some() {
        mask |= 1 << 9;
    }
    w.u16(mask);

    if let Some(u) = d.underline {
        w.u8(underline_style_to_u8(u.style));
        w.u8(underline_pos_to_u8(u.position));
        encode_opt_color(w, u.color);
    }
    if let Some(s) = d.strikeout {
        w.u8(strikeout_style_to_u8(s.style));
        encode_opt_color(w, s.color);
    }
    if let Some(o) = d.overline {
        w.u8(underline_style_to_u8(o.style));
        encode_opt_color(w, o.color);
    }
    if !d.sym_marks.is_empty() {
        w.u16(d.sym_marks.len().min(u16::MAX as usize) as u16);
        for m in d.sym_marks.iter().take(u16::MAX as usize) {
            w.f64_as_f32(m.x);
            w.f64_as_f32(m.y);
            w.u8(sym_mark_to_u8(m.kind));
            w.f64_as_f32(m.size_px);
            encode_opt_color(w, m.color);
        }
    }
    if (mask & (1 << 4)) != 0 {
        w.u8(text_outline_to_u8(d.outline));
        encode_opt_color(w, d.outline_color);
    }
    if let Some(sh) = d.shadow {
        w.u8(text_shadow_kind_to_u8(sh.kind));
        w.f64_as_f32(sh.offset_x_px);
        w.f64_as_f32(sh.offset_y_px);
        w.color(sh.color);
    }
    if (mask & (1 << 6)) != 0 {
        w.u8(emboss_to_u8(d.emboss));
    }
    if let Some(rot) = d.rotated {
        w.f64_as_f32(rot.angle_deg);
        w.f64_as_f32(rot.pivot_x);
        w.f64_as_f32(rot.pivot_y);
    }
    if let Some(ruby) = &d.ruby {
        let main_id = t.intern_str(&ruby.main_text);
        let sub_id = t.intern_str(&ruby.sub_text);
        w.u32(main_id);
        w.u32(sub_id);
        w.u8(ruby_pos_to_u8(ruby.position));
        w.u8(ruby_align_to_u8(ruby.align));
        w.f64_as_f32(ruby.sub_font_size_px);
        w.f64_as_f32(ruby.sub_x);
        w.f64_as_f32(ruby.sub_y);
        w.f64_as_f32(ruby.sub_width_px);
    }
    if let Some(sc) = d.shade_color {
        w.color(sc);
    }
}

// ============================================================================
// Binary Decoder & Round-Trip Verifier
// ============================================================================

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> RasterResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| RasterError::MalformedStream("stream offset overflow".into()))?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| RasterError::MalformedStream("unexpected EOF in H2C1 stream".into()))?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> RasterResult<u8> {
        Ok(self.take(1)?[0])
    }

    fn i8(&mut self) -> RasterResult<i8> {
        Ok(self.u8()? as i8)
    }

    fn u16(&mut self) -> RasterResult<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> RasterResult<i16> {
        let b = self.take(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> RasterResult<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> RasterResult<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn f32(&mut self) -> RasterResult<f32> {
        let b = self.take(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn f32_as_f64(&mut self) -> RasterResult<f64> {
        Ok(f64::from(self.f32()?))
    }

    fn color(&mut self) -> RasterResult<PaintColor> {
        let b = self.take(4)?;
        Ok(PaintColor::rgba(b[0], b[1], b[2], b[3]))
    }

    fn rect(&mut self) -> RasterResult<RectPx> {
        let x = self.f32_as_f64()?;
        let y = self.f32_as_f64()?;
        let width = self.f32_as_f64()?;
        let height = self.f32_as_f64()?;
        Ok(rect_px(x, y, width, height))
    }

    fn transform(&mut self) -> RasterResult<Transform2D> {
        Ok(Transform2D {
            a: self.f32_as_f64()?,
            b: self.f32_as_f64()?,
            c: self.f32_as_f64()?,
            d: self.f32_as_f64()?,
            e: self.f32_as_f64()?,
            f: self.f32_as_f64()?,
        })
    }
}

fn lookup_str(strings: &[String], id: u32) -> RasterResult<String> {
    strings
        .get(id as usize)
        .cloned()
        .ok_or_else(|| RasterError::MalformedStream(format!("invalid interned string id {id}")))
}

/// Decode an `H2C1` binary Canvas2D command stream back into structured commands,
/// dirty tile metadata, and [`GlyphUploadDelta`] packets.
pub fn decode_binary_stream(bytes: &[u8]) -> RasterResult<DecodedCanvasStream> {
    let mut r = BinReader::new(bytes);

    let magic = r.take(4)?;
    if magic != CANVAS_STREAM_MAGIC {
        return Err(RasterError::MalformedStream(
            "invalid H2C1 magic header".into(),
        ));
    }
    let version = r.u16()?;
    if version != CANVAS_STREAM_VERSION {
        return Err(RasterError::MalformedStream(format!(
            "unsupported H2C1 version {version}"
        )));
    }
    let flags = r.u16()?;
    let is_partial_frame = (flags & FLAG_PARTIAL_DIRTY_FRAME) != 0;
    let has_glyph_deltas = (flags & FLAG_HAS_GLYPH_DELTAS) != 0;
    let profile = if (flags & FLAG_PRINT_PROFILE) != 0 {
        RenderProfile::Print
    } else {
        RenderProfile::Screen
    };

    let page_index = r.u32()? as usize;
    let revision = r.u64()?;
    let width_px = r.f32()?;
    let height_px = r.f32()?;
    let scale = r.f32()?;

    // String intern table
    let str_count = r.u32()? as usize;
    if str_count > MAX_TABLE_ENTRIES {
        return Err(RasterError::MalformedStream(
            "string table too large".into(),
        ));
    }
    let mut strings = Vec::with_capacity(str_count.min(4096));
    for _ in 0..str_count {
        let len = r.u32()? as usize;
        let raw = r.take(len)?;
        let s = std::str::from_utf8(raw)
            .map_err(|e| RasterError::MalformedStream(format!("invalid UTF-8 string: {e}")))?
            .to_owned();
        strings.push(s);
    }

    // Image blob intern table
    let img_count = r.u32()? as usize;
    if img_count > MAX_TABLE_ENTRIES {
        return Err(RasterError::MalformedStream("image table too large".into()));
    }
    let mut images = Vec::with_capacity(img_count.min(256));
    for _ in 0..img_count {
        let mime_id = r.u32()?;
        let mime = lookup_str(&strings, mime_id)?;
        let is_raw = r.u8()? != 0;
        let len = r.u32()? as usize;
        let payload = r.take(len)?.to_vec();
        images.push(InternedImageBlob {
            mime,
            is_raw_decoded_base64: is_raw,
            payload,
        });
    }

    // Optional dirty tile header
    let (
        dirty_grid_dims,
        full_invalidation,
        dirty_tile_coords,
        dirty_rects_css,
        dirty_rects_device,
    ) = if is_partial_frame {
        let cols = r.u32()?;
        let rows = r.u32()?;
        let full_inv = r.u8()? != 0;
        let tc = r.u32()? as usize;
        if tc > MAX_TABLE_ENTRIES {
            return Err(RasterError::MalformedStream(
                "dirty tile count too large".into(),
            ));
        }
        let mut coords = Vec::with_capacity(tc.min(4096));
        for _ in 0..tc {
            let tx = u32::from(r.u16()?);
            let ty = u32::from(r.u16()?);
            coords.push((tx, ty));
        }
        let css_n = r.u32()? as usize;
        if css_n > MAX_TABLE_ENTRIES {
            return Err(RasterError::MalformedStream(
                "dirty CSS rect count too large".into(),
            ));
        }
        let mut css_rects = Vec::with_capacity(css_n.min(1024));
        for _ in 0..css_n {
            css_rects.push(r.rect()?);
        }
        let dev_n = r.u32()? as usize;
        if dev_n > MAX_TABLE_ENTRIES {
            return Err(RasterError::MalformedStream(
                "dirty dev rect count too large".into(),
            ));
        }
        let mut dev_rects = Vec::with_capacity(dev_n.min(1024));
        for _ in 0..dev_n {
            dev_rects.push(r.rect()?);
        }
        (Some((cols, rows)), full_inv, coords, css_rects, dev_rects)
    } else {
        (None, false, Vec::new(), Vec::new(), Vec::new())
    };

    // Optional glyph upload deltas
    let mut glyph_deltas = Vec::new();
    if has_glyph_deltas {
        let g_count = r.u32()? as usize;
        if g_count > MAX_GLYPH_DELTAS {
            return Err(RasterError::MalformedStream(
                "glyph delta count too large".into(),
            ));
        }
        glyph_deltas.reserve(g_count.min(4096));
        for _ in 0..g_count {
            let key = GlyphAtlasKey(r.u64()?);
            let page_index = r.u16()?;
            let x = r.u16()?;
            let y = r.u16()?;
            let w = r.u16()?;
            let h = r.u16()?;
            let bearing_x = r.i16()?;
            let bearing_y = r.i16()?;
            let px_len = r.u32()? as usize;
            let expected = (w as usize).saturating_mul(h as usize);
            if px_len != expected {
                return Err(RasterError::MalformedStream(
                    "glyph delta pixel length mismatch".into(),
                ));
            }
            let alpha_pixels = r.take(px_len)?.to_vec();
            glyph_deltas.push(GlyphUploadDelta {
                key,
                page_index,
                x,
                y,
                w,
                h,
                bearing_x,
                bearing_y,
                alpha_pixels,
            });
        }
    }

    // Commands
    let cmd_count = r.u32()? as usize;
    if cmd_count > MAX_COMMANDS {
        return Err(RasterError::MalformedStream(
            "command count too large".into(),
        ));
    }
    let mut commands = Vec::with_capacity(cmd_count.min(8192));
    for _ in 0..cmd_count {
        commands.push(decode_command(&mut r, &strings, &images)?);
    }

    let sentinel = CanvasOpcode::from_u8(r.u8()?)?;
    if sentinel != CanvasOpcode::EndOfStream {
        return Err(RasterError::MalformedStream(
            "missing H2C1 EndOfStream sentinel".into(),
        ));
    }

    Ok(DecodedCanvasStream {
        version,
        is_partial_frame,
        profile,
        page_index,
        revision,
        width_px,
        height_px,
        scale,
        dirty_grid_dims,
        dirty_tile_coords,
        dirty_rects_css,
        dirty_rects_device,
        full_invalidation,
        glyph_deltas,
        commands,
        interned_strings: strings,
        interned_images: images,
    })
}

fn decode_command(
    r: &mut BinReader<'_>,
    strings: &[String],
    images: &[InternedImageBlob],
) -> RasterResult<PaintCommand> {
    let op = CanvasOpcode::from_u8(r.u8()?)?;
    match op {
        CanvasOpcode::Save => Ok(PaintCommand::Save),
        CanvasOpcode::Restore => Ok(PaintCommand::Restore),
        CanvasOpcode::ConcatTransform => Ok(PaintCommand::ConcatTransform(r.transform()?)),
        CanvasOpcode::PushClip => Ok(PaintCommand::PushClip {
            shape: decode_clip_shape(r)?,
        }),
        CanvasOpcode::PopClip => Ok(PaintCommand::PopClip),
        CanvasOpcode::PushOpacity => Ok(PaintCommand::PushOpacity {
            opacity: r.f32()?,
            blend_mode: blend_mode_from_u8(r.u8()?)?,
            isolated: r.u8()? != 0,
        }),
        CanvasOpcode::PopOpacity => Ok(PaintCommand::PopOpacity),
        CanvasOpcode::FillRect => Ok(PaintCommand::FillRect {
            rect: r.rect()?,
            brush: decode_brush(r)?,
        }),
        CanvasOpcode::StrokeRect => Ok(PaintCommand::StrokeRect {
            rect: r.rect()?,
            stroke: decode_stroke(r)?,
            color: r.color()?,
        }),
        CanvasOpcode::StrokeLine => Ok(PaintCommand::StrokeLine {
            x1: r.f32_as_f64()?,
            y1: r.f32_as_f64()?,
            x2: r.f32_as_f64()?,
            y2: r.f32_as_f64()?,
            stroke: decode_stroke(r)?,
            color: r.color()?,
            border_style: border_style_from_u8(r.u8()?)?,
        }),
        CanvasOpcode::DrawEllipse => {
            let cx = r.f32_as_f64()?;
            let cy = r.f32_as_f64()?;
            let rx = r.f32_as_f64()?;
            let ry = r.f32_as_f64()?;
            let flags = r.u8()?;
            let fill = if (flags & 1) != 0 {
                Some(decode_brush(r)?)
            } else {
                None
            };
            let stroke = if (flags & 2) != 0 {
                Some((decode_stroke(r)?, r.color()?))
            } else {
                None
            };
            Ok(PaintCommand::DrawEllipse {
                cx,
                cy,
                rx,
                ry,
                fill,
                stroke,
            })
        }
        CanvasOpcode::FillPath => Ok(PaintCommand::FillPath {
            fill_rule: fill_rule_from_u8(r.u8()?)?,
            path: decode_path(r)?,
            brush: decode_brush(r)?,
        }),
        CanvasOpcode::StrokePath => Ok(PaintCommand::StrokePath {
            path: decode_path(r)?,
            stroke: decode_stroke(r)?,
            color: r.color()?,
        }),
        CanvasOpcode::DrawImage => {
            let rect = r.rect()?;
            let resource_id = ImageResourceId(r.u32()?);
            let source_crop = if r.u8()? != 0 { Some(r.rect()?) } else { None };
            let opacity = r.f32()?;
            let effect = ImageEffectSpec {
                kind: image_effect_kind_from_u8(r.u8()?)?,
                brightness: r.i8()?,
                contrast: r.i8()?,
                alpha: r.u8()?,
                watermark: r.u8()? != 0,
            };
            Ok(PaintCommand::DrawImage {
                rect,
                resource_id,
                source_crop,
                opacity,
                effect,
            })
        }
        CanvasOpcode::DrawInlineImage => {
            let rect = r.rect()?;
            let img_id = r.u32()? as usize;
            let opacity = r.f32()?;
            let blob = images.get(img_id).ok_or_else(|| {
                RasterError::MalformedStream(format!("invalid interned image id {img_id}"))
            })?;
            let data_base64 = if blob.is_raw_decoded_base64 {
                base64::engine::general_purpose::STANDARD.encode(&blob.payload)
            } else {
                std::str::from_utf8(&blob.payload)
                    .map_err(|e| RasterError::MalformedStream(format!("invalid base64 utf8: {e}")))?
                    .to_owned()
            };
            Ok(PaintCommand::DrawInlineImage {
                rect,
                mime: blob.mime.clone(),
                data_base64,
                opacity,
            })
        }
        CanvasOpcode::DrawText => {
            let x = r.f32_as_f64()?;
            let y = r.f32_as_f64()?;
            let font_size_px = r.f32_as_f64()?;
            let width_px = r.f32_as_f64()?;
            let text = lookup_str(strings, r.u32()?)?;
            let font_family = lookup_str(strings, r.u32()?)?;
            let color = r.color()?;
            let ratio_percent = r.u16()?;
            let spacing_percent = r.i16()?;
            let flags = r.u8()?;

            let bold = (flags & (1 << 0)) != 0;
            let italic = (flags & (1 << 1)) != 0;
            let editor_only = (flags & (1 << 2)) != 0;
            let font_resource_id = if (flags & (1 << 3)) != 0 {
                Some(FontResourceId(r.u32()?))
            } else {
                None
            };
            let source_id = if (flags & (1 << 4)) != 0 {
                Some(TextSourceId(r.u32()?))
            } else {
                None
            };
            let decorations = if (flags & (1 << 5)) != 0 {
                Box::new(decode_text_decorations(r, strings)?)
            } else {
                Box::default()
            };

            Ok(PaintCommand::DrawText {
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
        CanvasOpcode::DrawGlyphOutline => {
            let x = r.f32_as_f64()?;
            let y = r.f32_as_f64()?;
            let path = decode_path(r)?;
            let flags = r.u8()?;
            let fill = if (flags & 1) != 0 {
                Some(r.color()?)
            } else {
                None
            };
            let stroke = if (flags & 2) != 0 {
                Some((decode_stroke(r)?, r.color()?))
            } else {
                None
            };
            Ok(PaintCommand::DrawGlyphOutline {
                x,
                y,
                path,
                fill,
                stroke,
            })
        }
        CanvasOpcode::TabLeader => Ok(PaintCommand::TabLeader {
            x1: r.f32_as_f64()?,
            x2: r.f32_as_f64()?,
            baseline_y: r.f32_as_f64()?,
            font_size_px: r.f32_as_f64()?,
            style: border_style_from_u8(r.u8()?)?,
            color: r.color()?,
        }),
        CanvasOpcode::TextControlMark => Ok(PaintCommand::TextControlMark {
            rect: r.rect()?,
            kind: control_mark_from_u8(r.u8()?)?,
            color: r.color()?,
        }),
        CanvasOpcode::Annotation => {
            let rect = r.rect()?;
            let target = match r.u8()? {
                0 => LinkTarget::Uri(lookup_str(strings, r.u32()?)?),
                1 => LinkTarget::InternalDest {
                    page: r.u32()? as usize,
                    x: r.f32_as_f64()?,
                    y: r.f32_as_f64()?,
                },
                other => {
                    return Err(RasterError::MalformedStream(format!(
                        "invalid LinkTarget kind {other}"
                    )));
                }
            };
            let title = if r.u8()? != 0 {
                Some(lookup_str(strings, r.u32()?)?)
            } else {
                None
            };
            Ok(PaintCommand::Annotation(LinkAnnotation {
                rect,
                target,
                title,
            }))
        }
        CanvasOpcode::DebugBox => Ok(PaintCommand::DebugBox {
            rect: r.rect()?,
            label: lookup_str(strings, r.u32()?)?,
            is_table: r.u8()? != 0,
        }),
        CanvasOpcode::EndOfStream => Err(RasterError::MalformedStream(
            "unexpected premature EndOfStream opcode".into(),
        )),
    }
}

fn decode_clip_shape(r: &mut BinReader<'_>) -> RasterResult<ClipShape> {
    match r.u8()? {
        0 => Ok(ClipShape::Rect(r.rect()?)),
        1 => Ok(ClipShape::RoundedRect {
            rect: r.rect()?,
            rx: r.f32_as_f64()?,
            ry: r.f32_as_f64()?,
        }),
        2 => Ok(ClipShape::VectorPath {
            fill_rule: fill_rule_from_u8(r.u8()?)?,
            path: decode_path(r)?,
        }),
        other => Err(RasterError::MalformedStream(format!(
            "invalid ClipShape tag {other}"
        ))),
    }
}

fn decode_path(r: &mut BinReader<'_>) -> RasterResult<VectorPath> {
    let count = r.u32()? as usize;
    if count > MAX_TABLE_ENTRIES {
        return Err(RasterError::MalformedStream(
            "path verb count too large".into(),
        ));
    }
    let mut verbs = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let verb = match r.u8()? {
            0 => PathVerb::MoveTo {
                x: r.f32_as_f64()?,
                y: r.f32_as_f64()?,
            },
            1 => PathVerb::LineTo {
                x: r.f32_as_f64()?,
                y: r.f32_as_f64()?,
            },
            2 => PathVerb::QuadTo {
                x1: r.f32_as_f64()?,
                y1: r.f32_as_f64()?,
                x: r.f32_as_f64()?,
                y: r.f32_as_f64()?,
            },
            3 => PathVerb::CubicTo {
                x1: r.f32_as_f64()?,
                y1: r.f32_as_f64()?,
                x2: r.f32_as_f64()?,
                y2: r.f32_as_f64()?,
                x: r.f32_as_f64()?,
                y: r.f32_as_f64()?,
            },
            4 => PathVerb::Close,
            other => {
                return Err(RasterError::MalformedStream(format!(
                    "invalid PathVerb tag {other}"
                )));
            }
        };
        verbs.push(verb);
    }
    Ok(VectorPath::from_verbs(verbs))
}

fn decode_stops(r: &mut BinReader<'_>) -> RasterResult<Vec<GradientStop>> {
    let n = r.u16()? as usize;
    let mut stops = Vec::with_capacity(n);
    for _ in 0..n {
        let offset = r.f32_as_f64()?;
        let color = r.color()?;
        stops.push(GradientStop { offset, color });
    }
    Ok(stops)
}

fn decode_brush(r: &mut BinReader<'_>) -> RasterResult<PaintBrush> {
    match r.u8()? {
        0 => Ok(PaintBrush::Solid(r.color()?)),
        1 => Ok(PaintBrush::LinearGradient {
            x0: r.f32_as_f64()?,
            y0: r.f32_as_f64()?,
            x1: r.f32_as_f64()?,
            y1: r.f32_as_f64()?,
            spread: spread_from_u8(r.u8()?)?,
            stops: decode_stops(r)?,
        }),
        2 => Ok(PaintBrush::RadialGradient {
            cx: r.f32_as_f64()?,
            cy: r.f32_as_f64()?,
            r: r.f32_as_f64()?,
            fx: r.f32_as_f64()?,
            fy: r.f32_as_f64()?,
            spread: spread_from_u8(r.u8()?)?,
            stops: decode_stops(r)?,
        }),
        3 => Ok(PaintBrush::ConicalGradient {
            cx: r.f32_as_f64()?,
            cy: r.f32_as_f64()?,
            start_angle: r.f32_as_f64()?,
            stops: decode_stops(r)?,
        }),
        4 => Ok(PaintBrush::SquareGradient {
            rect: r.rect()?,
            stops: decode_stops(r)?,
        }),
        5 => {
            let kind = hatch_from_u8(r.u8()?)?;
            let fg = r.color()?;
            let bg = if r.u8()? != 0 { Some(r.color()?) } else { None };
            let spacing_pt = r.f32_as_f64()?;
            let line_width_pt = r.f32_as_f64()?;
            Ok(PaintBrush::HatchPattern {
                kind,
                fg,
                bg,
                spacing_pt,
                line_width_pt,
            })
        }
        6 => Ok(PaintBrush::ImagePattern {
            resource_id: ImageResourceId(r.u32()?),
            mode: image_fill_mode_from_u8(r.u8()?)?,
            opacity: r.f32()?,
            transform: r.transform()?,
        }),
        other => Err(RasterError::MalformedStream(format!(
            "invalid PaintBrush tag {other}"
        ))),
    }
}

fn decode_stroke(r: &mut BinReader<'_>) -> RasterResult<StrokeStyle> {
    let width = r.f32_as_f64()?;
    let flags = r.u8()?;
    let cap = line_cap_from_u8(flags & 0x03)?;
    let join = line_join_from_u8((flags >> 2) & 0x03)?;
    let has_dash = (flags & (1 << 4)) != 0;
    let custom_miter = (flags & (1 << 5)) != 0;

    let (dash_array, dash_offset) = if has_dash {
        let n = r.u16()? as usize;
        let mut arr = Vec::with_capacity(n);
        for _ in 0..n {
            arr.push(r.f32_as_f64()?);
        }
        (arr, r.f32_as_f64()?)
    } else {
        (Vec::new(), 0.0)
    };
    let miter_limit = if custom_miter { r.f32_as_f64()? } else { 4.0 };

    Ok(StrokeStyle {
        width,
        dash_array,
        dash_offset,
        cap,
        join,
        miter_limit,
    })
}

fn decode_opt_color(r: &mut BinReader<'_>) -> RasterResult<Option<PaintColor>> {
    if r.u8()? != 0 {
        Ok(Some(r.color()?))
    } else {
        Ok(None)
    }
}

fn decode_text_decorations(
    r: &mut BinReader<'_>,
    strings: &[String],
) -> RasterResult<TextDecorations> {
    let mask = r.u16()?;
    let mut d = TextDecorations::default();

    if (mask & (1 << 0)) != 0 {
        d.underline = Some(UnderlineSpec {
            style: underline_style_from_u8(r.u8()?)?,
            position: underline_pos_from_u8(r.u8()?)?,
            color: decode_opt_color(r)?,
        });
    }
    if (mask & (1 << 1)) != 0 {
        d.strikeout = Some(StrikeoutSpec {
            style: strikeout_style_from_u8(r.u8()?)?,
            color: decode_opt_color(r)?,
        });
    }
    if (mask & (1 << 2)) != 0 {
        d.overline = Some(OverlineSpec {
            style: underline_style_from_u8(r.u8()?)?,
            color: decode_opt_color(r)?,
        });
    }
    if (mask & (1 << 3)) != 0 {
        let n = r.u16()? as usize;
        let mut marks = Vec::with_capacity(n);
        for _ in 0..n {
            marks.push(SymMarkPosition {
                x: r.f32_as_f64()?,
                y: r.f32_as_f64()?,
                kind: sym_mark_from_u8(r.u8()?)?,
                size_px: r.f32_as_f64()?,
                color: decode_opt_color(r)?,
            });
        }
        d.sym_marks = marks;
    }
    if (mask & (1 << 4)) != 0 {
        d.outline = text_outline_from_u8(r.u8()?)?;
        d.outline_color = decode_opt_color(r)?;
    }
    if (mask & (1 << 5)) != 0 {
        d.shadow = Some(TextShadow {
            kind: text_shadow_kind_from_u8(r.u8()?)?,
            offset_x_px: r.f32_as_f64()?,
            offset_y_px: r.f32_as_f64()?,
            color: r.color()?,
        });
    }
    if (mask & (1 << 6)) != 0 {
        d.emboss = emboss_from_u8(r.u8()?)?;
    }
    if (mask & (1 << 7)) != 0 {
        d.rotated = Some(RotatedText {
            angle_deg: r.f32_as_f64()?,
            pivot_x: r.f32_as_f64()?,
            pivot_y: r.f32_as_f64()?,
        });
    }
    if (mask & (1 << 8)) != 0 {
        d.ruby = Some(RubyRun {
            main_text: lookup_str(strings, r.u32()?)?,
            sub_text: lookup_str(strings, r.u32()?)?,
            position: ruby_pos_from_u8(r.u8()?)?,
            align: ruby_align_from_u8(r.u8()?)?,
            sub_font_size_px: r.f32_as_f64()?,
            sub_x: r.f32_as_f64()?,
            sub_y: r.f32_as_f64()?,
            sub_width_px: r.f32_as_f64()?,
        });
    }
    if (mask & (1 << 9)) != 0 {
        d.shade_color = Some(r.color()?);
    }

    Ok(d)
}

// ============================================================================
// Enum Discriminant Packing Tables
// ============================================================================

const fn blend_mode_to_u8(m: BlendMode) -> u8 {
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

fn blend_mode_from_u8(v: u8) -> RasterResult<BlendMode> {
    BlendMode::ALL
        .get(v as usize)
        .copied()
        .ok_or_else(|| RasterError::MalformedStream(format!("invalid BlendMode {v}")))
}

const fn fill_rule_to_u8(f: FillRule) -> u8 {
    match f {
        FillRule::NonZero => 0,
        FillRule::EvenOdd => 1,
    }
}

fn fill_rule_from_u8(v: u8) -> RasterResult<FillRule> {
    match v {
        0 => Ok(FillRule::NonZero),
        1 => Ok(FillRule::EvenOdd),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid FillRule {v}"
        ))),
    }
}

const fn spread_to_u8(s: SpreadMode) -> u8 {
    match s {
        SpreadMode::Pad => 0,
        SpreadMode::Reflect => 1,
        SpreadMode::Repeat => 2,
    }
}

fn spread_from_u8(v: u8) -> RasterResult<SpreadMode> {
    match v {
        0 => Ok(SpreadMode::Pad),
        1 => Ok(SpreadMode::Reflect),
        2 => Ok(SpreadMode::Repeat),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid SpreadMode {v}"
        ))),
    }
}

const fn hatch_to_u8(h: HatchStyle) -> u8 {
    match h {
        HatchStyle::Horizontal => 0,
        HatchStyle::Vertical => 1,
        HatchStyle::BackSlash => 2,
        HatchStyle::Slash => 3,
        HatchStyle::Cross => 4,
        HatchStyle::CrossDiagonal => 5,
    }
}

fn hatch_from_u8(v: u8) -> RasterResult<HatchStyle> {
    match v {
        0 => Ok(HatchStyle::Horizontal),
        1 => Ok(HatchStyle::Vertical),
        2 => Ok(HatchStyle::BackSlash),
        3 => Ok(HatchStyle::Slash),
        4 => Ok(HatchStyle::Cross),
        5 => Ok(HatchStyle::CrossDiagonal),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid HatchStyle {v}"
        ))),
    }
}

const fn image_fill_mode_to_u8(m: ImageFillMode) -> u8 {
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

fn image_fill_mode_from_u8(v: u8) -> RasterResult<ImageFillMode> {
    match v {
        0 => Ok(ImageFillMode::TileAll),
        1 => Ok(ImageFillMode::TileHorzTop),
        2 => Ok(ImageFillMode::TileHorzBottom),
        3 => Ok(ImageFillMode::TileVertLeft),
        4 => Ok(ImageFillMode::TileVertRight),
        5 => Ok(ImageFillMode::Total),
        6 => Ok(ImageFillMode::Zoom),
        7 => Ok(ImageFillMode::Center),
        8 => Ok(ImageFillMode::CenterTop),
        9 => Ok(ImageFillMode::CenterBottom),
        10 => Ok(ImageFillMode::LeftCenter),
        11 => Ok(ImageFillMode::LeftTop),
        12 => Ok(ImageFillMode::LeftBottom),
        13 => Ok(ImageFillMode::RightCenter),
        14 => Ok(ImageFillMode::RightTop),
        15 => Ok(ImageFillMode::RightBottom),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid ImageFillMode {v}"
        ))),
    }
}

const fn image_effect_kind_to_u8(k: ImageEffectKind) -> u8 {
    match k {
        ImageEffectKind::RealPic => 0,
        ImageEffectKind::GrayScale => 1,
        ImageEffectKind::BlackWhite => 2,
        ImageEffectKind::Pattern8x8 => 3,
    }
}

fn image_effect_kind_from_u8(v: u8) -> RasterResult<ImageEffectKind> {
    match v {
        0 => Ok(ImageEffectKind::RealPic),
        1 => Ok(ImageEffectKind::GrayScale),
        2 => Ok(ImageEffectKind::BlackWhite),
        3 => Ok(ImageEffectKind::Pattern8x8),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid ImageEffectKind {v}"
        ))),
    }
}

const fn line_cap_to_u8(c: LineCap) -> u8 {
    match c {
        LineCap::Butt => 0,
        LineCap::Round => 1,
        LineCap::Square => 2,
    }
}

fn line_cap_from_u8(v: u8) -> RasterResult<LineCap> {
    match v {
        0 => Ok(LineCap::Butt),
        1 => Ok(LineCap::Round),
        2 => Ok(LineCap::Square),
        _ => Err(RasterError::MalformedStream(format!("invalid LineCap {v}"))),
    }
}

const fn line_join_to_u8(j: LineJoin) -> u8 {
    match j {
        LineJoin::Miter => 0,
        LineJoin::Round => 1,
        LineJoin::Bevel => 2,
    }
}

fn line_join_from_u8(v: u8) -> RasterResult<LineJoin> {
    match v {
        0 => Ok(LineJoin::Miter),
        1 => Ok(LineJoin::Round),
        2 => Ok(LineJoin::Bevel),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid LineJoin {v}"
        ))),
    }
}

const fn border_style_to_u8(b: BorderLineStyle) -> u8 {
    match b {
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

fn border_style_from_u8(v: u8) -> RasterResult<BorderLineStyle> {
    BorderLineStyle::ALL
        .get(v as usize)
        .copied()
        .ok_or_else(|| RasterError::MalformedStream(format!("invalid BorderLineStyle {v}")))
}

const fn control_mark_to_u8(k: ControlMarkKind) -> u8 {
    match k {
        ControlMarkKind::ParaEnd => 0,
        ControlMarkKind::LineBreak => 1,
        ControlMarkKind::Space => 2,
        ControlMarkKind::Tab => 3,
        ControlMarkKind::Field => 4,
    }
}

fn control_mark_from_u8(v: u8) -> RasterResult<ControlMarkKind> {
    match v {
        0 => Ok(ControlMarkKind::ParaEnd),
        1 => Ok(ControlMarkKind::LineBreak),
        2 => Ok(ControlMarkKind::Space),
        3 => Ok(ControlMarkKind::Tab),
        4 => Ok(ControlMarkKind::Field),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid ControlMarkKind {v}"
        ))),
    }
}

const fn underline_style_to_u8(u: UnderlineStyle) -> u8 {
    match u {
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

fn underline_style_from_u8(v: u8) -> RasterResult<UnderlineStyle> {
    match v {
        0 => Ok(UnderlineStyle::None),
        1 => Ok(UnderlineStyle::Single),
        2 => Ok(UnderlineStyle::Double),
        3 => Ok(UnderlineStyle::Dotted),
        4 => Ok(UnderlineStyle::Dashed),
        5 => Ok(UnderlineStyle::DashDot),
        6 => Ok(UnderlineStyle::DashDotDot),
        7 => Ok(UnderlineStyle::Wave),
        8 => Ok(UnderlineStyle::DoubleWave),
        9 => Ok(UnderlineStyle::Thick),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid UnderlineStyle {v}"
        ))),
    }
}

const fn underline_pos_to_u8(p: UnderlinePosition) -> u8 {
    match p {
        UnderlinePosition::Bottom => 0,
        UnderlinePosition::Top => 1,
        UnderlinePosition::Center => 2,
    }
}

fn underline_pos_from_u8(v: u8) -> RasterResult<UnderlinePosition> {
    match v {
        0 => Ok(UnderlinePosition::Bottom),
        1 => Ok(UnderlinePosition::Top),
        2 => Ok(UnderlinePosition::Center),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid UnderlinePosition {v}"
        ))),
    }
}

const fn strikeout_style_to_u8(s: StrikeoutStyle) -> u8 {
    match s {
        StrikeoutStyle::None => 0,
        StrikeoutStyle::Single => 1,
        StrikeoutStyle::Double => 2,
        StrikeoutStyle::Dashed => 3,
        StrikeoutStyle::Dotted => 4,
    }
}

fn strikeout_style_from_u8(v: u8) -> RasterResult<StrikeoutStyle> {
    match v {
        0 => Ok(StrikeoutStyle::None),
        1 => Ok(StrikeoutStyle::Single),
        2 => Ok(StrikeoutStyle::Double),
        3 => Ok(StrikeoutStyle::Dashed),
        4 => Ok(StrikeoutStyle::Dotted),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid StrikeoutStyle {v}"
        ))),
    }
}

const fn sym_mark_to_u8(k: SymMarkKind) -> u8 {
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

fn sym_mark_from_u8(v: u8) -> RasterResult<SymMarkKind> {
    match v {
        0 => Ok(SymMarkKind::None),
        1 => Ok(SymMarkKind::DotAbove),
        2 => Ok(SymMarkKind::RingAbove),
        3 => Ok(SymMarkKind::Caron),
        4 => Ok(SymMarkKind::Tilde),
        5 => Ok(SymMarkKind::DotMiddle),
        6 => Ok(SymMarkKind::Colon),
        7 => Ok(SymMarkKind::Comma),
        8 => Ok(SymMarkKind::SesameFilled),
        9 => Ok(SymMarkKind::SesameOpen),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid SymMarkKind {v}"
        ))),
    }
}

const fn text_outline_to_u8(o: TextOutlineStyle) -> u8 {
    match o {
        TextOutlineStyle::None => 0,
        TextOutlineStyle::Solid => 1,
        TextOutlineStyle::Dotted => 2,
        TextOutlineStyle::ThickSolid => 3,
        TextOutlineStyle::Dashed => 4,
        TextOutlineStyle::DashDot => 5,
        TextOutlineStyle::DashDotDot => 6,
    }
}

fn text_outline_from_u8(v: u8) -> RasterResult<TextOutlineStyle> {
    match v {
        0 => Ok(TextOutlineStyle::None),
        1 => Ok(TextOutlineStyle::Solid),
        2 => Ok(TextOutlineStyle::Dotted),
        3 => Ok(TextOutlineStyle::ThickSolid),
        4 => Ok(TextOutlineStyle::Dashed),
        5 => Ok(TextOutlineStyle::DashDot),
        6 => Ok(TextOutlineStyle::DashDotDot),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid TextOutlineStyle {v}"
        ))),
    }
}

const fn text_shadow_kind_to_u8(k: TextShadowKind) -> u8 {
    match k {
        TextShadowKind::None => 0,
        TextShadowKind::Drop => 1,
        TextShadowKind::Continuous => 2,
    }
}

fn text_shadow_kind_from_u8(v: u8) -> RasterResult<TextShadowKind> {
    match v {
        0 => Ok(TextShadowKind::None),
        1 => Ok(TextShadowKind::Drop),
        2 => Ok(TextShadowKind::Continuous),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid TextShadowKind {v}"
        ))),
    }
}

const fn emboss_to_u8(e: EmbossMode) -> u8 {
    match e {
        EmbossMode::None => 0,
        EmbossMode::Emboss => 1,
        EmbossMode::Engrave => 2,
    }
}

fn emboss_from_u8(v: u8) -> RasterResult<EmbossMode> {
    match v {
        0 => Ok(EmbossMode::None),
        1 => Ok(EmbossMode::Emboss),
        2 => Ok(EmbossMode::Engrave),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid EmbossMode {v}"
        ))),
    }
}

const fn ruby_pos_to_u8(p: RubyPosition) -> u8 {
    match p {
        RubyPosition::Top => 0,
        RubyPosition::Bottom => 1,
        RubyPosition::Center => 2,
    }
}

fn ruby_pos_from_u8(v: u8) -> RasterResult<RubyPosition> {
    match v {
        0 => Ok(RubyPosition::Top),
        1 => Ok(RubyPosition::Bottom),
        2 => Ok(RubyPosition::Center),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid RubyPosition {v}"
        ))),
    }
}

const fn ruby_align_to_u8(a: RubyAlign) -> u8 {
    match a {
        RubyAlign::Left => 0,
        RubyAlign::Center => 1,
        RubyAlign::Right => 2,
        RubyAlign::Distribute => 3,
        RubyAlign::Divide => 4,
    }
}

fn ruby_align_from_u8(v: u8) -> RasterResult<RubyAlign> {
    match v {
        0 => Ok(RubyAlign::Left),
        1 => Ok(RubyAlign::Center),
        2 => Ok(RubyAlign::Right),
        3 => Ok(RubyAlign::Distribute),
        4 => Ok(RubyAlign::Divide),
        _ => Err(RasterError::MalformedStream(format!(
            "invalid RubyAlign {v}"
        ))),
    }
}

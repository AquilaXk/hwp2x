//! Zero-copy WASM / WebGL2 / WebGPU flat vertex, instance, and command buffer compiler
//! (`renderer::canvas_bridge`).
//!
//! Compiles Paint IR v2 [`SceneLayerTree`], flat [`PaintCommand`] streams, and
//! [`DisplayList`] bytecode into tightly packed, 4-byte-aligned GPU buffers ready for
//! zero-copy transfer across the WASM boundary (`Float32Array` / `Uint32Array` / `Uint8Array`):
//!
//! - [`batch_compiler`]: Scene-graph walker, transform/opacity/clip stack, scissor & stencil
//!   clip solver, and adjacent/non-overlapping draw-call batch coalescer.
//! - [`path_tess_gpu`]: Adaptive Wang's-formula Bezier flattener, Y-monotone & ear-clipping
//!   polygon triangulator with hole bridging, miter/bevel/round stroke expander, and 1 px outer
//!   signed-distance AA alpha-fade feather skirt generator (eliminating MSAA requirements).
//! - [`glyph_batcher`]: Instanced glyph quad batcher connecting [`GlyphAtlas`] skyline rects
//!   into compact 10-float GPU instance streams with quarter-pixel snapping and delta atlas
//!   dirty-rect upload tracking.
//! - [`binary_wire`]: Deterministic little-endian `H2GPU1` binary wire format with 32-byte
//!   header, 4-byte-aligned section offset table, ZigZag+LEB128 delta-coded index compression,
//!   and IEEE CRC-32 integrity checksum.

pub mod batch_compiler;
pub mod binary_wire;
pub mod glyph_batcher;
pub mod path_tess_gpu;

#[cfg(test)]
mod tests;

use crate::paint::commands::{PaintColor, PaintCommand, SpreadMode};
use crate::paint::engine::display_list::DisplayList;
use crate::paint::engine::subpixel::SubpixelOrder;
use crate::paint::glyph_atlas::GlyphAtlas;
use crate::paint::tree::{BlendMode, SceneLayerTree};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::fmt;

pub use batch_compiler::{BatchCompileStats, BatchCompiler, ScissorClipStack};
pub use binary_wire::{
    H2GPU1_HEADER_SIZE, H2GPU1_MAGIC, H2GPU1_VERSION, SectionEntry, SectionKind, WireError,
    WireFrameView, crc32_ieee, decode_frame, encode_frame,
};
pub use glyph_batcher::{
    DeltaAtlasTracker, GLYPH_INSTANCE_STRIDE_BYTES, GLYPH_INSTANCE_STRIDE_FLOATS, GlyphBatcher,
    GlyphBatcherStats, GlyphInstance, GlyphSubpixelMode, PlacedGlyphRequest,
    pack_subpixel_mode_word, snap_glyph_position, unpack_subpixel_mode_word,
};
pub use path_tess_gpu::{
    FlattenedSubpath, TessConfig, TessMesh, TessVertex, Vec2, flatten_cubic_wang,
    flatten_quad_wang, flatten_vector_path, tessellate_path_fill, tessellate_path_stroke,
    tessellate_polygon_fill, tessellate_rect_quad, wang_cubic_segments, wang_quad_segments,
};

/// Number of `f32` elements per packed GPU vertex:
/// `[x, y, u, v, packed_rgba_u32_as_f32_bits, flags_u32_as_f32_bits]`.
pub const VERTEX_STRIDE_FLOATS: usize = 6;

/// Byte stride per packed GPU vertex (`6 * 4 = 24` bytes, 4-byte aligned for WebGL2 & WebGPU).
pub const VERTEX_STRIDE_BYTES: usize = VERTEX_STRIDE_FLOATS * 4;

/// Sentinel scissor index indicating no extra scissor restriction beyond the full viewport.
pub const NO_SCISSOR_INDEX: u32 = u32::MAX;

/// Sentinel uniform index indicating a batch has no associated gradient uniform descriptor.
pub const NO_UNIFORM_INDEX: u32 = u32::MAX;

/// Vertex flag: standard opaque/interior geometry.
pub const VFLAG_NONE: u32 = 0;
/// Vertex flag: outer boundary of 1 px AA alpha-fade feather skirt (alpha fades to 0).
pub const VFLAG_AA_OUTER: u32 = 1 << 0;
/// Vertex flag: inner perimeter edge adjacent to an AA feather skirt (full coverage).
pub const VFLAG_AA_INNER: u32 = 1 << 1;
/// Vertex flag: color payload is premultiplied alpha.
pub const VFLAG_PREMULTIPLIED: u32 = 1 << 2;
/// Vertex flag: geometry belongs to a stencil clip mask pass.
pub const VFLAG_STENCIL_MASK: u32 = 1 << 3;
/// Vertex flag: UV channels encode world/gradient coordinates rather than normalized texture UVs.
pub const VFLAG_GRADIENT_COORD: u32 = 1 << 4;
/// Vertex flag: quad uses signed-distance field glyph alpha reconstruction.
pub const VFLAG_SDF_GLYPH: u32 = 1 << 5;
/// Vertex flag: quad uses 3x horizontal LCD subpixel coverage filtering.
pub const VFLAG_SUBPIXEL_LCD: u32 = 1 << 6;

/// Pack 8-bit `(r, g, b, a)` channels into a little-endian `rgba8unorm` `u32`
/// (`r` in LSB `[0..8]`, `a` in MSB `[24..32]`).
#[inline]
pub const fn pack_rgba_u32(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16) | ((a as u32) << 24)
}

/// Unpack a little-endian `rgba8unorm` `u32` back into `[r, g, b, a]`.
#[inline]
pub const fn unpack_rgba_u32(packed: u32) -> [u8; 4] {
    [
        (packed & 0xFF) as u8,
        ((packed >> 8) & 0xFF) as u8,
        ((packed >> 16) & 0xFF) as u8,
        ((packed >> 24) & 0xFF) as u8,
    ]
}

/// Pack a [`PaintColor`] modulated by `opacity` (`[0.0, 1.0]`) into `rgba8unorm` `u32`.
#[inline]
pub fn pack_paint_color(color: PaintColor, opacity: f32) -> u32 {
    let op = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let eff_a = (f32::from(color.a) * op).round().clamp(0.0, 255.0) as u8;
    pack_rgba_u32(color.r, color.g, color.b, eff_a)
}

/// Pack a [`PaintColor`] without opacity scaling.
#[inline]
pub const fn pack_paint_color_exact(color: PaintColor) -> u32 {
    pack_rgba_u32(color.r, color.g, color.b, color.a)
}

/// Scale only the alpha channel of a packed `rgba8unorm` `u32` by `alpha_scale` in `[0.0, 1.0]`.
#[inline]
pub fn scale_packed_rgba_alpha(packed: u32, alpha_scale: f32) -> u32 {
    let [r, g, b, a] = unpack_rgba_u32(packed);
    let s = if alpha_scale.is_finite() {
        alpha_scale.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let new_a = (f32::from(a) * s).round().clamp(0.0, 255.0) as u8;
    pack_rgba_u32(r, g, b, new_a)
}

/// Reinterpret a packed `u32` RGBA value as `f32` bits for flat `Vec<f32>` vertex packing.
///
/// Never perform floating-point arithmetic on the returned `f32`; high alpha values (`a >= 127`)
/// map to NaN bit patterns in IEEE-754 single precision and are preserved strictly via `to_bits`.
#[inline]
pub const fn rgba_u32_to_f32_bits(rgba: u32) -> f32 {
    f32::from_bits(rgba)
}

/// Recover the exact packed `u32` RGBA value from a vertex attribute `f32` slot.
#[inline]
pub const fn f32_bits_to_rgba_u32(bits: f32) -> u32 {
    bits.to_bits()
}

/// Reinterpret a vertex flag bitmask `u32` as `f32` bits for flat `Vec<f32>` vertex packing.
#[inline]
pub const fn pack_vertex_flags(flags: u32) -> f32 {
    f32::from_bits(flags)
}

/// Recover the exact vertex flag bitmask `u32` from a vertex attribute `f32` slot.
#[inline]
pub const fn unpack_vertex_flags(bits: f32) -> u32 {
    bits.to_bits()
}

/// Target GPU or worker backend consuming [`CompiledGpuFrame`] / `H2GPU1` wire payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuBackendTarget {
    #[default]
    WebGpu,
    WebGl2,
    Canvas2DWorker,
}

impl GpuBackendTarget {
    /// Maximum recommended texture dimension for atlas pages on this target.
    #[inline]
    pub const fn max_atlas_dim(self) -> u16 {
        match self {
            Self::WebGpu => 4096,
            Self::WebGl2 => 2048,
            Self::Canvas2DWorker => 2048,
        }
    }

    /// Whether hardware stencil attachment clipping is natively accelerated on this target.
    #[inline]
    pub const fn supports_stencil(self) -> bool {
        match self {
            Self::WebGpu | Self::WebGl2 => true,
            Self::Canvas2DWorker => false,
        }
    }

    /// Whether hardware instanced drawing (`drawIndexedInstanced`) is natively supported.
    #[inline]
    pub const fn supports_instancing(self) -> bool {
        match self {
            Self::WebGpu | Self::WebGl2 => true,
            Self::Canvas2DWorker => false,
        }
    }
}

/// Configuration controlling GPU buffer compilation, tessellation quality, AA feathering,
/// batch merging, and frustum culling.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuBridgeConfig {
    pub backend: GpuBackendTarget,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub device_pixel_ratio: f32,
    /// Adaptive Bezier flattening tolerance in device pixels (default `0.25`).
    pub flatten_tolerance_px: f32,
    /// Width of the outer signed-distance AA alpha-fade feather skirt in device pixels (default `1.0`).
    pub aa_feather_px: f32,
    /// Emit 1 px outer AA alpha-fade feather skirts on tessellated paths/strokes (default `true`).
    pub enable_aa_feather: bool,
    /// Skip AA feather skirt on axis-aligned integer-snapped solid rectangles for 4-vertex fast path.
    pub fast_axis_aligned_rects: bool,
    /// Merge adjacent draw calls sharing identical pipeline/blend/clip/texture/uniform state.
    pub enable_batch_merging: bool,
    /// Reorder adjacent non-overlapping batches within a clip scope to further reduce draw calls.
    pub enable_safe_reordering: bool,
    /// Emit `StencilClipFill` passes for rotated rectangles, rounded rects, and arbitrary vector clips.
    pub enable_stencil_clips: bool,
    /// Cull primitives whose transformed world AABB falls completely outside the active scissor rect.
    pub enable_frustum_culling: bool,
    /// Hard cap on vertices merged into a single [`DrawBatch`] (default `65_536`).
    pub max_vertices_per_batch: u32,
    /// Hard cap on indices merged into a single [`DrawBatch`] (default `196_608`).
    pub max_indices_per_batch: u32,
    /// Maximum Bezier subdivision segments per curve segment under Wang's formula (default `256`).
    pub max_wang_segments: u32,
    /// Subpixel LCD filter stripe order for instanced glyph rendering.
    pub subpixel_order: SubpixelOrder,
    /// Default glyph atlas page width when compiling with an internal ephemeral atlas.
    pub atlas_page_width: u16,
    /// Default glyph atlas page height when compiling with an internal ephemeral atlas.
    pub atlas_page_height: u16,
    /// Maximum wasted-area ratio (percent, `0..=100`) allowed when coalescing atlas dirty rects.
    pub dirty_rect_coalesce_waste_pct: u8,
}

impl Default for GpuBridgeConfig {
    fn default() -> Self {
        Self {
            backend: GpuBackendTarget::WebGpu,
            viewport_width: 794.0,
            viewport_height: 1123.0,
            device_pixel_ratio: 1.0,
            flatten_tolerance_px: 0.25,
            aa_feather_px: 1.0,
            enable_aa_feather: true,
            fast_axis_aligned_rects: true,
            enable_batch_merging: true,
            enable_safe_reordering: true,
            enable_stencil_clips: true,
            enable_frustum_culling: true,
            max_vertices_per_batch: 65_536,
            max_indices_per_batch: 196_608,
            max_wang_segments: 256,
            subpixel_order: SubpixelOrder::Grayscale,
            atlas_page_width: 1024,
            atlas_page_height: 1024,
            dirty_rect_coalesce_waste_pct: 25,
        }
    }
}

impl GpuBridgeConfig {
    /// Create a WebGPU-targeted configuration for a viewport of `(width, height)` CSS pixels.
    pub fn webgpu(width: f32, height: f32) -> Self {
        Self {
            backend: GpuBackendTarget::WebGpu,
            viewport_width: sanitize_positive(width, 794.0),
            viewport_height: sanitize_positive(height, 1123.0),
            ..Self::default()
        }
    }

    /// Create a WebGL2-targeted configuration for a viewport of `(width, height)` CSS pixels.
    pub fn webgl2(width: f32, height: f32) -> Self {
        Self {
            backend: GpuBackendTarget::WebGl2,
            viewport_width: sanitize_positive(width, 794.0),
            viewport_height: sanitize_positive(height, 1123.0),
            max_vertices_per_batch: 65_535,
            ..Self::default()
        }
    }

    /// Create a Canvas2D worker configuration (disables hardware stencil passes by default).
    pub fn canvas2d_worker(width: f32, height: f32) -> Self {
        Self {
            backend: GpuBackendTarget::Canvas2DWorker,
            viewport_width: sanitize_positive(width, 794.0),
            viewport_height: sanitize_positive(height, 1123.0),
            enable_stencil_clips: false,
            ..Self::default()
        }
    }

    pub fn with_dpr(mut self, dpr: f32) -> Self {
        self.device_pixel_ratio = sanitize_positive(dpr, 1.0).clamp(0.25, 8.0);
        self
    }

    pub fn with_aa_feather(mut self, enable: bool, width_px: f32) -> Self {
        self.enable_aa_feather = enable;
        self.aa_feather_px = if width_px.is_finite() && width_px >= 0.0 {
            width_px.min(8.0)
        } else {
            1.0
        };
        self
    }

    pub fn with_flatten_tolerance(mut self, tol_px: f32) -> Self {
        self.flatten_tolerance_px = sanitize_positive(tol_px, 0.25).clamp(0.01, 16.0);
        self
    }

    pub fn with_batch_merging(mut self, enable: bool) -> Self {
        self.enable_batch_merging = enable;
        self
    }

    pub fn with_safe_reordering(mut self, enable: bool) -> Self {
        self.enable_safe_reordering = enable;
        self
    }

    pub fn with_stencil_clips(mut self, enable: bool) -> Self {
        self.enable_stencil_clips = enable;
        self
    }

    pub fn with_frustum_culling(mut self, enable: bool) -> Self {
        self.enable_frustum_culling = enable;
        self
    }

    pub fn with_subpixel_order(mut self, order: SubpixelOrder) -> Self {
        self.subpixel_order = order;
        self
    }

    /// Physical viewport width in device pixels (`ceil(viewport_width * dpr)`).
    #[inline]
    pub fn device_width(&self) -> u32 {
        (self.viewport_width * self.device_pixel_ratio)
            .ceil()
            .clamp(1.0, 32_768.0) as u32
    }

    /// Physical viewport height in device pixels (`ceil(viewport_height * dpr)`).
    #[inline]
    pub fn device_height(&self) -> u32 {
        (self.viewport_height * self.device_pixel_ratio)
            .ceil()
            .clamp(1.0, 32_768.0) as u32
    }

    /// Derive a [`TessConfig`] for the path tessellator from this bridge configuration.
    #[inline]
    pub fn tess_config(&self) -> TessConfig {
        TessConfig {
            tolerance_px: self.flatten_tolerance_px,
            aa_feather_px: self.aa_feather_px,
            enable_aa_feather: self.enable_aa_feather,
            max_wang_segments: self.max_wang_segments.max(4),
            min_segment_len: 1e-4,
            round_join_segments_per_rad: 8.0,
        }
    }
}

#[inline]
fn sanitize_positive(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
}

/// GPU shader pipeline kind bound for a [`DrawBatch`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuPipelineKind {
    SolidTriangles = 0,
    TexturedQuads = 1,
    SdfGlyphQuads = 2,
    LinearGradientQuads = 3,
    RadialGradientQuads = 4,
    StencilClipFill = 5,
}

impl GpuPipelineKind {
    pub const ALL: [Self; 6] = [
        Self::SolidTriangles,
        Self::TexturedQuads,
        Self::SdfGlyphQuads,
        Self::LinearGradientQuads,
        Self::RadialGradientQuads,
        Self::StencilClipFill,
    ];

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::SolidTriangles),
            1 => Some(Self::TexturedQuads),
            2 => Some(Self::SdfGlyphQuads),
            3 => Some(Self::LinearGradientQuads),
            4 => Some(Self::RadialGradientQuads),
            5 => Some(Self::StencilClipFill),
            _ => None,
        }
    }

    #[inline]
    pub const fn uses_instancing(self) -> bool {
        matches!(self, Self::SdfGlyphQuads)
    }

    #[inline]
    pub const fn requires_texture(self) -> bool {
        matches!(self, Self::TexturedQuads | Self::SdfGlyphQuads)
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::SolidTriangles => "solid-triangles",
            Self::TexturedQuads => "textured-quads",
            Self::SdfGlyphQuads => "sdf-glyph-quads",
            Self::LinearGradientQuads => "linear-gradient-quads",
            Self::RadialGradientQuads => "radial-gradient-quads",
            Self::StencilClipFill => "stencil-clip-fill",
        }
    }
}

/// Compact `u8` GPU blend state mapping 1-to-1 with [`BlendMode`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GpuBlendState {
    #[default]
    Normal = 0,
    Multiply = 1,
    Screen = 2,
    Overlay = 3,
    Darken = 4,
    Lighten = 5,
    ColorDodge = 6,
    ColorBurn = 7,
    HardLight = 8,
    SoftLight = 9,
    Difference = 10,
    Exclusion = 11,
}

impl GpuBlendState {
    #[inline]
    pub const fn from_blend_mode(mode: BlendMode) -> Self {
        match mode {
            BlendMode::Normal => Self::Normal,
            BlendMode::Multiply => Self::Multiply,
            BlendMode::Screen => Self::Screen,
            BlendMode::Overlay => Self::Overlay,
            BlendMode::Darken => Self::Darken,
            BlendMode::Lighten => Self::Lighten,
            BlendMode::ColorDodge => Self::ColorDodge,
            BlendMode::ColorBurn => Self::ColorBurn,
            BlendMode::HardLight => Self::HardLight,
            BlendMode::SoftLight => Self::SoftLight,
            BlendMode::Difference => Self::Difference,
            BlendMode::Exclusion => Self::Exclusion,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Normal),
            1 => Some(Self::Multiply),
            2 => Some(Self::Screen),
            3 => Some(Self::Overlay),
            4 => Some(Self::Darken),
            5 => Some(Self::Lighten),
            6 => Some(Self::ColorDodge),
            7 => Some(Self::ColorBurn),
            8 => Some(Self::HardLight),
            9 => Some(Self::SoftLight),
            10 => Some(Self::Difference),
            11 => Some(Self::Exclusion),
            _ => None,
        }
    }
}

/// Hardware stencil buffer operation state bound for a [`DrawBatch`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StencilOpMode {
    /// Stencil test disabled.
    #[default]
    None = 0,
    /// Write clip mask with non-zero winding increment/decrement into stencil buffer (color writes disabled).
    WriteNonZero = 1,
    /// Write clip mask with even-odd bit inversion into stencil buffer (color writes disabled).
    WriteEvenOdd = 2,
    /// Test `stencil == stencil_ref` before shading pixels.
    TestEqual = 3,
    /// Test `stencil != 0` before shading pixels.
    TestNotZero = 4,
    /// Decrement/clear stencil mask upon popping a stencil clip scope.
    ClearStencil = 5,
}

impl StencilOpMode {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::None),
            1 => Some(Self::WriteNonZero),
            2 => Some(Self::WriteEvenOdd),
            3 => Some(Self::TestEqual),
            4 => Some(Self::TestNotZero),
            5 => Some(Self::ClearStencil),
            _ => None,
        }
    }

    #[inline]
    pub const fn is_write_pass(self) -> bool {
        matches!(
            self,
            Self::WriteNonZero | Self::WriteEvenOdd | Self::ClearStencil
        )
    }
}

/// Exact integer device-pixel GPU scissor rectangle (`gl.scissor` / `setScissorRect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipScissor {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ClipScissor {
    #[inline]
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub const fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    #[inline]
    pub const fn empty() -> Self {
        Self {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    #[inline]
    pub const fn right(&self) -> i64 {
        (self.x as i64) + (self.width as i64)
    }

    #[inline]
    pub const fn bottom(&self) -> i64 {
        (self.y as i64) + (self.height as i64)
    }

    #[inline]
    pub const fn area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Exact integer intersection of two GPU scissor rectangles.
    pub fn intersect(&self, other: &Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::empty();
        }
        let x0 = (self.x as i64).max(other.x as i64);
        let y0 = (self.y as i64).max(other.y as i64);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }
        Self {
            x: x0.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: y0.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            width: (x1 - x0).min(i64::from(u32::MAX)) as u32,
            height: (y1 - y0).min(i64::from(u32::MAX)) as u32,
        }
    }

    /// Construct a conservative integer scissor rectangle covering `[min_x, min_y, max_x, max_y]`,
    /// clamped to `[0..vp_w, 0..vp_h]`.
    pub fn from_f32_bounds(
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
        vp_w: u32,
        vp_h: u32,
    ) -> Self {
        if !min_x.is_finite()
            || !min_y.is_finite()
            || !max_x.is_finite()
            || !max_y.is_finite()
            || max_x <= min_x
            || max_y <= min_y
            || vp_w == 0
            || vp_h == 0
        {
            return Self::empty();
        }
        let x0 = (min_x.floor() as i64).clamp(0, i64::from(vp_w));
        let y0 = (min_y.floor() as i64).clamp(0, i64::from(vp_h));
        let x1 = (max_x.ceil() as i64).clamp(0, i64::from(vp_w));
        let y1 = (max_y.ceil() as i64).clamp(0, i64::from(vp_h));
        if x1 <= x0 || y1 <= y0 {
            return Self::empty();
        }
        Self {
            x: x0 as i32,
            y: y0 as i32,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        }
    }

    /// Test whether a floating-point world-space AABB overlaps this scissor rect.
    #[inline]
    pub fn intersects_aabb(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> bool {
        if self.is_empty() {
            return false;
        }
        let sx0 = self.x as f32;
        let sy0 = self.y as f32;
        let sx1 = self.right() as f32;
        let sy1 = self.bottom() as f32;
        max_x >= sx0 && min_x <= sx1 && max_y >= sy0 && min_y <= sy1
    }
}

/// Packed GPU gradient stop stored in [`CompiledGpuFrame::gradient_stops`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuGradientStop {
    pub offset: f32,
    pub rgba: u32,
}

impl GpuGradientStop {
    #[inline]
    pub const fn new(offset: f32, rgba: u32) -> Self {
        Self { offset, rgba }
    }

    #[inline]
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.offset.to_bits() == other.offset.to_bits() && self.rgba == other.rgba
    }
}

/// Compact GPU uniform descriptor referenced by `LinearGradientQuads` / `RadialGradientQuads`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GradientUniformDesc {
    /// `0` = linear gradient (`params = [x0, y0, x1, y1, 0, 0]`),
    /// `1` = radial gradient (`params = [cx, cy, r, fx, fy, 0]`).
    pub kind: u8,
    /// `0` = Pad, `1` = Reflect, `2` = Repeat.
    pub spread: u8,
    pub stop_offset: u32,
    pub stop_count: u16,
    pub params: [f32; 6],
}

impl GradientUniformDesc {
    pub const KIND_LINEAR: u8 = 0;
    pub const KIND_RADIAL: u8 = 1;

    #[inline]
    pub const fn spread_to_u8(spread: SpreadMode) -> u8 {
        match spread {
            SpreadMode::Pad => 0,
            SpreadMode::Reflect => 1,
            SpreadMode::Repeat => 2,
        }
    }

    #[inline]
    pub fn linear(
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        spread: SpreadMode,
        stop_offset: u32,
        stop_count: u16,
    ) -> Self {
        Self {
            kind: Self::KIND_LINEAR,
            spread: Self::spread_to_u8(spread),
            stop_offset,
            stop_count,
            params: [x0, y0, x1, y1, 0.0, 0.0],
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn radial(
        cx: f32,
        cy: f32,
        r: f32,
        fx: f32,
        fy: f32,
        spread: SpreadMode,
        stop_offset: u32,
        stop_count: u16,
    ) -> Self {
        Self {
            kind: Self::KIND_RADIAL,
            spread: Self::spread_to_u8(spread),
            stop_offset,
            stop_count,
            params: [cx, cy, r, fx, fy, 0.0],
        }
    }

    #[inline]
    pub fn bit_eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.spread == other.spread
            && self.stop_offset == other.stop_offset
            && self.stop_count == other.stop_count
            && self
                .params
                .iter()
                .zip(other.params.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits())
    }
}

/// Single GPU draw call batch indexing into the flat buffers of [`CompiledGpuFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrawBatch {
    pub pipeline: GpuPipelineKind,
    pub blend_mode: GpuBlendState,
    pub scissor_index: u32,
    pub stencil_mode: StencilOpMode,
    pub stencil_ref: u8,
    pub texture_id: u32,
    pub uniform_index: u32,
    /// Starting vertex index (in vertices, i.e., `f32_index / VERTEX_STRIDE_FLOATS`).
    pub vertex_offset: u32,
    pub vertex_count: u32,
    /// Starting index position in [`CompiledGpuFrame::indices`].
    pub index_offset: u32,
    pub index_count: u32,
    /// Starting glyph instance index in [`CompiledGpuFrame::glyph_instances`] (in instances).
    pub instance_offset: u32,
    pub instance_count: u32,
    /// Logical scene primitives coalesced into this draw call.
    pub primitive_count: u32,
}

impl DrawBatch {
    /// Returns `true` when `next` shares identical GPU pipeline/state bindings, occupies
    /// contiguous buffer ranges immediately following `self`, and stays within batch caps.
    pub fn can_merge_with(
        &self,
        next: &Self,
        max_vertices_per_batch: u32,
        max_indices_per_batch: u32,
    ) -> bool {
        if self.pipeline != next.pipeline
            || self.blend_mode != next.blend_mode
            || self.scissor_index != next.scissor_index
            || self.stencil_mode != next.stencil_mode
            || self.stencil_ref != next.stencil_ref
            || self.texture_id != next.texture_id
            || self.uniform_index != next.uniform_index
        {
            return false;
        }
        // Stencil write/clear passes must preserve exact per-clip ordering boundaries.
        if self.stencil_mode.is_write_pass() {
            return false;
        }

        if self.pipeline.uses_instancing() {
            let inst_contiguous =
                self.instance_offset.saturating_add(self.instance_count) == next.instance_offset;
            let same_base_quad = self.vertex_offset == next.vertex_offset
                && self.vertex_count == next.vertex_count
                && self.index_offset == next.index_offset
                && self.index_count == next.index_count;
            let within_cap =
                self.instance_count.saturating_add(next.instance_count) <= max_vertices_per_batch;
            inst_contiguous && same_base_quad && within_cap
        } else {
            let vert_contiguous =
                self.vertex_offset.saturating_add(self.vertex_count) == next.vertex_offset;
            let idx_contiguous =
                self.index_offset.saturating_add(self.index_count) == next.index_offset;
            let verts_ok =
                self.vertex_count.saturating_add(next.vertex_count) <= max_vertices_per_batch;
            let idxs_ok =
                self.index_count.saturating_add(next.index_count) <= max_indices_per_batch;
            vert_contiguous && idx_contiguous && verts_ok && idxs_ok
        }
    }

    /// Merge `next` into `self` (caller must verify [`Self::can_merge_with`]).
    #[inline]
    pub fn merge_from(&mut self, next: &Self) {
        if self.pipeline.uses_instancing() {
            self.instance_count = self.instance_count.saturating_add(next.instance_count);
        } else {
            self.vertex_count = self.vertex_count.saturating_add(next.vertex_count);
            self.index_count = self.index_count.saturating_add(next.index_count);
        }
        self.primitive_count = self.primitive_count.saturating_add(next.primitive_count);
    }

    /// Returns `true` if the two batches share identical GPU pipeline and render-state keys.
    #[inline]
    pub fn same_state_key(&self, other: &Self) -> bool {
        self.pipeline == other.pipeline
            && self.blend_mode == other.blend_mode
            && self.scissor_index == other.scissor_index
            && self.stencil_mode == other.stencil_mode
            && self.stencil_ref == other.stencil_ref
            && self.texture_id == other.texture_id
            && self.uniform_index == other.uniform_index
    }
}

/// Delta sub-rectangle of an A8 glyph atlas texture requiring GPU `texSubImage2D` / `writeTexture`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasDirtyRect {
    pub page_index: u16,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    /// Byte offset inside [`AtlasUploadQueue::pixel_data`].
    pub pixel_offset: u32,
    /// Exact byte length (`width * height`) inside [`AtlasUploadQueue::pixel_data`].
    pub pixel_len: u32,
    /// Atlas generation stamp when this dirty rect was recorded.
    pub generation: u64,
}

impl AtlasDirtyRect {
    #[inline]
    pub const fn right(&self) -> u32 {
        (self.x as u32) + (self.width as u32)
    }

    #[inline]
    pub const fn bottom(&self) -> u32 {
        (self.y as u32) + (self.height as u32)
    }

    #[inline]
    pub const fn area(&self) -> u32 {
        (self.width as u32) * (self.height as u32)
    }
}

/// Batched delta texture upload queue for zero-stall WASM→JS glyph atlas synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AtlasUploadQueue {
    pub page_width: u16,
    pub page_height: u16,
    pub atlas_generation: u64,
    pub dirty_rects: Vec<AtlasDirtyRect>,
    /// Tightly packed row-major A8 coverage pixels concatenated in `dirty_rects` order.
    pub pixel_data: Vec<u8>,
}

impl AtlasUploadQueue {
    pub fn new(page_width: u16, page_height: u16, atlas_generation: u64) -> Self {
        Self {
            page_width,
            page_height,
            atlas_generation,
            dirty_rects: Vec::new(),
            pixel_data: Vec::new(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.dirty_rects.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.dirty_rects.len()
    }

    #[inline]
    pub fn total_upload_bytes(&self) -> usize {
        self.pixel_data.len()
    }

    /// Push a tightly packed `width × height` A8 sub-rectangle into the upload queue.
    #[allow(clippy::too_many_arguments)]
    pub fn push_rect(
        &mut self,
        page_index: u16,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        generation: u64,
        pixels: &[u8],
    ) {
        let expected = (width as usize).saturating_mul(height as usize);
        if expected == 0 {
            return;
        }
        let pixel_offset = self.pixel_data.len() as u32;
        if pixels.len() >= expected {
            self.pixel_data.extend_from_slice(&pixels[..expected]);
        } else {
            self.pixel_data.extend_from_slice(pixels);
            self.pixel_data
                .resize((pixel_offset as usize).saturating_add(expected), 0u8);
        }
        self.dirty_rects.push(AtlasDirtyRect {
            page_index,
            x,
            y,
            width,
            height,
            pixel_offset,
            pixel_len: expected as u32,
            generation,
        });
    }

    /// Borrow the A8 pixel slice for `dirty_rects[index]`.
    pub fn rect_pixels(&self, index: usize) -> Option<&[u8]> {
        let r = self.dirty_rects.get(index)?;
        let start = r.pixel_offset as usize;
        let end = start.checked_add(r.pixel_len as usize)?;
        self.pixel_data.get(start..end)
    }

    /// Clear all queued dirty rects and backing pixels while preserving capacity.
    pub fn clear(&mut self) {
        self.dirty_rects.clear();
        self.pixel_data.clear();
    }

    /// Coalesce adjacent or overlapping dirty rectangles on the same atlas page by reading
    /// the unified bounding box directly from `atlas` whenever wasted area is within `max_waste_pct`.
    pub fn coalesce_with_atlas(&mut self, atlas: &GlyphAtlas, max_waste_pct: u8) -> usize {
        if self.dirty_rects.len() <= 1 {
            return 0;
        }
        let waste_limit = u32::from(max_waste_pct.min(100));
        // Group rectangles deterministically by (page_index, y, x).
        let mut rects: Vec<AtlasDirtyRect> = self.dirty_rects.clone();
        rects.sort_by_key(|r| (r.page_index, r.y, r.x));

        let mut merged: Vec<AtlasDirtyRect> = Vec::with_capacity(rects.len());
        let mut merge_count = 0usize;

        for r in rects {
            let mut did_merge = false;
            for existing in merged.iter_mut().rev() {
                if existing.page_index != r.page_index {
                    continue;
                }
                let ux0 = existing.x.min(r.x);
                let uy0 = existing.y.min(r.y);
                let ux1 = existing.right().max(r.right());
                let uy1 = existing.bottom().max(r.bottom());
                let uw = ux1 - u32::from(ux0);
                let uh = uy1 - u32::from(uy0);
                let union_area = uw.saturating_mul(uh);
                let sum_area = existing.area().saturating_add(r.area());
                if union_area == 0 || uw > u32::from(u16::MAX) || uh > u32::from(u16::MAX) {
                    continue;
                }
                // Check whether the boxes touch/overlap or stay within the waste percentage budget.
                let waste = union_area.saturating_sub(sum_area);
                let waste_pct = waste.saturating_mul(100) / union_area;
                let close_enough = existing.right().saturating_add(2) >= u32::from(r.x)
                    && r.right().saturating_add(2) >= u32::from(existing.x)
                    && existing.bottom().saturating_add(2) >= u32::from(r.y)
                    && r.bottom().saturating_add(2) >= u32::from(existing.y);

                if close_enough && waste_pct <= waste_limit {
                    existing.x = ux0;
                    existing.y = uy0;
                    existing.width = uw as u16;
                    existing.height = uh as u16;
                    existing.generation = existing.generation.max(r.generation);
                    merge_count += 1;
                    did_merge = true;
                    break;
                }
            }
            if !did_merge {
                merged.push(r);
            }
        }

        if merge_count == 0 {
            return 0;
        }

        // Rebuild tightly packed pixel payload from the authoritative atlas pages.
        let mut new_pixels = Vec::new();
        let mut finalized = Vec::with_capacity(merged.len());
        let page_stride = usize::from(atlas.page_width());

        for mut rect in merged {
            let Some(page_buf) = atlas.page_pixels(usize::from(rect.page_index)) else {
                continue;
            };
            let w_us = usize::from(rect.width);
            let h_us = usize::from(rect.height);
            let expected = w_us.saturating_mul(h_us);
            if expected == 0 {
                continue;
            }
            rect.pixel_offset = new_pixels.len() as u32;
            rect.pixel_len = expected as u32;
            new_pixels.reserve(expected);
            for row in 0..h_us {
                let src_start = (usize::from(rect.y) + row) * page_stride + usize::from(rect.x);
                let src_end = src_start + w_us;
                if src_end <= page_buf.len() {
                    new_pixels.extend_from_slice(&page_buf[src_start..src_end]);
                } else {
                    new_pixels.resize(new_pixels.len() + w_us, 0u8);
                }
            }
            finalized.push(rect);
        }

        self.dirty_rects = finalized;
        self.pixel_data = new_pixels;
        merge_count
    }
}

/// Memory footprint, batching efficiency, and culling telemetry for a [`CompiledGpuFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameMemoryStats {
    pub vertex_count: u32,
    pub index_count: u32,
    pub batch_count: u32,
    pub merged_primitive_count: u32,
    pub glyph_instance_count: u32,
    pub scissor_count: u32,
    pub stencil_pass_count: u32,
    pub gradient_uniform_count: u32,
    pub atlas_dirty_rect_count: u32,
    pub culled_command_count: u32,
    pub vertex_bytes: usize,
    pub index_bytes: usize,
    pub instance_bytes: usize,
    pub atlas_upload_bytes: usize,
    pub total_gpu_bytes: usize,
    /// `merged_primitive_count * 1000 / batch_count` (e.g., `100_000` = 100.0× batching ratio).
    pub batch_merge_ratio_milli: u32,
}

/// Integrity validation error returned by [`CompiledGpuFrame::validate_integrity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuFrameValidationError {
    MisalignedVertexBuffer(usize),
    MisalignedGlyphInstanceBuffer(usize),
    BatchVertexRangeOutOfBounds {
        batch_index: usize,
        end: u64,
        total_vertices: u64,
    },
    BatchIndexRangeOutOfBounds {
        batch_index: usize,
        end: u64,
        total_indices: u64,
    },
    BatchInstanceRangeOutOfBounds {
        batch_index: usize,
        end: u64,
        total_instances: u64,
    },
    BatchScissorOutOfBounds {
        batch_index: usize,
        scissor_index: u32,
        total_scissors: usize,
    },
    BatchUniformOutOfBounds {
        batch_index: usize,
        uniform_index: u32,
        total_uniforms: usize,
    },
    IndexVertexOutOfBounds {
        index_pos: usize,
        vertex_index: u32,
        total_vertices: u32,
    },
    AtlasRectPixelRangeOutOfBounds {
        rect_index: usize,
        end: usize,
        pixel_data_len: usize,
    },
}

impl fmt::Display for GpuFrameValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MisalignedVertexBuffer(len) => {
                write!(
                    f,
                    "vertex buffer length {len} is not a multiple of {VERTEX_STRIDE_FLOATS}"
                )
            }
            Self::MisalignedGlyphInstanceBuffer(len) => {
                write!(
                    f,
                    "glyph instance buffer length {len} is not a multiple of {GLYPH_INSTANCE_STRIDE_FLOATS}"
                )
            }
            Self::BatchVertexRangeOutOfBounds {
                batch_index,
                end,
                total_vertices,
            } => write!(
                f,
                "batch {batch_index} vertex range end {end} exceeds total vertices {total_vertices}"
            ),
            Self::BatchIndexRangeOutOfBounds {
                batch_index,
                end,
                total_indices,
            } => write!(
                f,
                "batch {batch_index} index range end {end} exceeds total indices {total_indices}"
            ),
            Self::BatchInstanceRangeOutOfBounds {
                batch_index,
                end,
                total_instances,
            } => write!(
                f,
                "batch {batch_index} instance range end {end} exceeds total instances {total_instances}"
            ),
            Self::BatchScissorOutOfBounds {
                batch_index,
                scissor_index,
                total_scissors,
            } => write!(
                f,
                "batch {batch_index} scissor index {scissor_index} exceeds scissor count {total_scissors}"
            ),
            Self::BatchUniformOutOfBounds {
                batch_index,
                uniform_index,
                total_uniforms,
            } => write!(
                f,
                "batch {batch_index} uniform index {uniform_index} exceeds uniform count {total_uniforms}"
            ),
            Self::IndexVertexOutOfBounds {
                index_pos,
                vertex_index,
                total_vertices,
            } => write!(
                f,
                "index[{index_pos}] = {vertex_index} exceeds vertex count {total_vertices}"
            ),
            Self::AtlasRectPixelRangeOutOfBounds {
                rect_index,
                end,
                pixel_data_len,
            } => write!(
                f,
                "atlas dirty rect {rect_index} byte range end {end} exceeds pixel buffer length {pixel_data_len}"
            ),
        }
    }
}

impl std::error::Error for GpuFrameValidationError {}

/// Complete compiled GPU frame containing flat zero-copy vertex, index, and instance buffers,
/// minimal merged draw batches, integer scissor rects, gradient uniform descriptors, and
/// delta glyph atlas uploads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompiledGpuFrame {
    pub page_index: u32,
    pub revision: u64,
    pub viewport_width: f32,
    pub viewport_height: f32,
    pub device_pixel_ratio: f32,
    /// Flat interleaved vertex buffer: `6` floats per vertex
    /// `[x, y, u, v, packed_rgba_u32_as_f32_bits, flags_u32_as_f32_bits]`.
    pub vertices: Vec<f32>,
    /// Flat triangle-list index buffer referencing vertices in `vertices`.
    pub indices: Vec<u32>,
    /// Flat instanced glyph buffer: `10` floats per glyph instance
    /// `[x, y, w, h, u0, v0, u1, v1, rgba_u32_bits, subpixel_mode_bits]`.
    pub glyph_instances: Vec<f32>,
    /// Minimal ordered list of GPU draw calls.
    pub batches: Vec<DrawBatch>,
    /// Deduplicated integer device-pixel scissor rectangles referenced by [`DrawBatch::scissor_index`].
    pub scissors: Vec<ClipScissor>,
    /// Deduplicated linear/radial gradient uniform descriptors.
    pub gradient_uniforms: Vec<GradientUniformDesc>,
    /// Flattened gradient color stops indexed by [`GradientUniformDesc::stop_offset`].
    pub gradient_stops: Vec<GpuGradientStop>,
    /// Delta glyph atlas dirty rectangles and A8 texel payloads to upload before drawing.
    pub atlas_uploads: AtlasUploadQueue,
    /// Precomputed GPU memory and batching statistics.
    pub stats: FrameMemoryStats,
}

impl CompiledGpuFrame {
    pub fn new(
        page_index: u32,
        revision: u64,
        viewport_width: f32,
        viewport_height: f32,
        device_pixel_ratio: f32,
        atlas_page_width: u16,
        atlas_page_height: u16,
    ) -> Self {
        Self {
            page_index,
            revision,
            viewport_width,
            viewport_height,
            device_pixel_ratio,
            vertices: Vec::new(),
            indices: Vec::new(),
            glyph_instances: Vec::new(),
            batches: Vec::new(),
            scissors: Vec::new(),
            gradient_uniforms: Vec::new(),
            gradient_stops: Vec::new(),
            atlas_uploads: AtlasUploadQueue::new(atlas_page_width, atlas_page_height, 0),
            stats: FrameMemoryStats::default(),
        }
    }

    #[inline]
    pub fn vertex_count(&self) -> u32 {
        (self.vertices.len() / VERTEX_STRIDE_FLOATS) as u32
    }

    #[inline]
    pub fn index_count(&self) -> u32 {
        self.indices.len() as u32
    }

    #[inline]
    pub fn glyph_instance_count(&self) -> u32 {
        (self.glyph_instances.len() / GLYPH_INSTANCE_STRIDE_FLOATS) as u32
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Recompute [`Self::stats`] from current buffer and batch contents.
    pub fn recompute_stats(&mut self, culled_command_count: u32) {
        let vertex_count = self.vertex_count();
        let index_count = self.index_count();
        let batch_count = self.batches.len() as u32;
        let merged_primitive_count: u32 = self
            .batches
            .iter()
            .map(|b| b.primitive_count)
            .fold(0u32, u32::saturating_add);
        let stencil_pass_count = self
            .batches
            .iter()
            .filter(|b| b.pipeline == GpuPipelineKind::StencilClipFill)
            .count() as u32;
        let glyph_instance_count = self.glyph_instance_count();
        let vertex_bytes = self.vertices.len() * std::mem::size_of::<f32>();
        let index_bytes = self.indices.len() * std::mem::size_of::<u32>();
        let instance_bytes = self.glyph_instances.len() * std::mem::size_of::<f32>();
        let atlas_upload_bytes = self.atlas_uploads.total_upload_bytes();
        let total_gpu_bytes = vertex_bytes
            .saturating_add(index_bytes)
            .saturating_add(instance_bytes)
            .saturating_add(atlas_upload_bytes);
        let batch_merge_ratio_milli = if batch_count == 0 {
            0
        } else {
            ((u64::from(merged_primitive_count) * 1000) / u64::from(batch_count))
                .min(u64::from(u32::MAX)) as u32
        };

        self.stats = FrameMemoryStats {
            vertex_count,
            index_count,
            batch_count,
            merged_primitive_count,
            glyph_instance_count,
            scissor_count: self.scissors.len() as u32,
            stencil_pass_count,
            gradient_uniform_count: self.gradient_uniforms.len() as u32,
            atlas_dirty_rect_count: self.atlas_uploads.dirty_rects.len() as u32,
            culled_command_count,
            vertex_bytes,
            index_bytes,
            instance_bytes,
            atlas_upload_bytes,
            total_gpu_bytes,
            batch_merge_ratio_milli,
        };
    }

    /// Encode this entire frame into a single 4-byte-aligned `H2GPU1` binary wire buffer.
    pub fn encode_h2gpu1(&self) -> Vec<u8> {
        binary_wire::encode_frame(self)
    }

    /// Decode a `H2GPU1` binary wire buffer back into a [`CompiledGpuFrame`].
    pub fn decode_h2gpu1(bytes: &[u8]) -> Result<Self, WireError> {
        binary_wire::decode_frame(bytes)
    }

    /// Bit-exact equality comparison across all fields including raw IEEE-754 bit patterns
    /// in vertex color/flag slots (handles NaN bit patterns produced by high-alpha `u32` RGBA).
    pub fn bit_exact_eq(&self, other: &Self) -> bool {
        if self.page_index != other.page_index
            || self.revision != other.revision
            || self.viewport_width.to_bits() != other.viewport_width.to_bits()
            || self.viewport_height.to_bits() != other.viewport_height.to_bits()
            || self.device_pixel_ratio.to_bits() != other.device_pixel_ratio.to_bits()
            || self.vertices.len() != other.vertices.len()
            || self.indices != other.indices
            || self.glyph_instances.len() != other.glyph_instances.len()
            || self.batches != other.batches
            || self.scissors != other.scissors
            || self.gradient_uniforms.len() != other.gradient_uniforms.len()
            || self.gradient_stops.len() != other.gradient_stops.len()
            || self.atlas_uploads != other.atlas_uploads
            || self.stats != other.stats
        {
            return false;
        }
        let verts_eq = self
            .vertices
            .iter()
            .zip(other.vertices.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits());
        if !verts_eq {
            return false;
        }
        let inst_eq = self
            .glyph_instances
            .iter()
            .zip(other.glyph_instances.iter())
            .all(|(a, b)| a.to_bits() == b.to_bits());
        if !inst_eq {
            return false;
        }
        let grads_eq = self
            .gradient_uniforms
            .iter()
            .zip(other.gradient_uniforms.iter())
            .all(|(a, b)| a.bit_eq(b));
        if !grads_eq {
            return false;
        }
        self.gradient_stops
            .iter()
            .zip(other.gradient_stops.iter())
            .all(|(a, b)| a.bit_eq(b))
    }

    /// Validate structural buffer alignment and bounds integrity of all batches, indices, and atlas rects.
    pub fn validate_integrity(&self) -> Result<(), GpuFrameValidationError> {
        if !self.vertices.len().is_multiple_of(VERTEX_STRIDE_FLOATS) {
            return Err(GpuFrameValidationError::MisalignedVertexBuffer(
                self.vertices.len(),
            ));
        }
        if !self
            .glyph_instances
            .len()
            .is_multiple_of(GLYPH_INSTANCE_STRIDE_FLOATS)
        {
            return Err(GpuFrameValidationError::MisalignedGlyphInstanceBuffer(
                self.glyph_instances.len(),
            ));
        }

        let total_vertices = u64::from(self.vertex_count());
        let total_indices = self.indices.len() as u64;
        let total_instances = u64::from(self.glyph_instance_count());

        for (batch_index, b) in self.batches.iter().enumerate() {
            let v_end = u64::from(b.vertex_offset) + u64::from(b.vertex_count);
            if v_end > total_vertices {
                return Err(GpuFrameValidationError::BatchVertexRangeOutOfBounds {
                    batch_index,
                    end: v_end,
                    total_vertices,
                });
            }
            let i_end = u64::from(b.index_offset) + u64::from(b.index_count);
            if i_end > total_indices {
                return Err(GpuFrameValidationError::BatchIndexRangeOutOfBounds {
                    batch_index,
                    end: i_end,
                    total_indices,
                });
            }
            let inst_end = u64::from(b.instance_offset) + u64::from(b.instance_count);
            if inst_end > total_instances {
                return Err(GpuFrameValidationError::BatchInstanceRangeOutOfBounds {
                    batch_index,
                    end: inst_end,
                    total_instances,
                });
            }
            if b.scissor_index != NO_SCISSOR_INDEX
                && (b.scissor_index as usize) >= self.scissors.len()
            {
                return Err(GpuFrameValidationError::BatchScissorOutOfBounds {
                    batch_index,
                    scissor_index: b.scissor_index,
                    total_scissors: self.scissors.len(),
                });
            }
            if b.uniform_index != NO_UNIFORM_INDEX
                && (b.uniform_index as usize) >= self.gradient_uniforms.len()
            {
                return Err(GpuFrameValidationError::BatchUniformOutOfBounds {
                    batch_index,
                    uniform_index: b.uniform_index,
                    total_uniforms: self.gradient_uniforms.len(),
                });
            }
        }

        let total_v32 = self.vertex_count();
        for (index_pos, &v_idx) in self.indices.iter().enumerate() {
            if v_idx >= total_v32 {
                return Err(GpuFrameValidationError::IndexVertexOutOfBounds {
                    index_pos,
                    vertex_index: v_idx,
                    total_vertices: total_v32,
                });
            }
        }

        for (rect_index, r) in self.atlas_uploads.dirty_rects.iter().enumerate() {
            let end = (r.pixel_offset as usize).saturating_add(r.pixel_len as usize);
            if end > self.atlas_uploads.pixel_data.len() {
                return Err(GpuFrameValidationError::AtlasRectPixelRangeOutOfBounds {
                    rect_index,
                    end,
                    pixel_data_len: self.atlas_uploads.pixel_data.len(),
                });
            }
        }

        Ok(())
    }
}

/// High-level facade compiling Paint IR v2 scenes and display lists into [`CompiledGpuFrame`]
/// and `H2GPU1` wire payloads.
#[derive(Debug, Clone)]
pub struct GpuFrameCompiler {
    config: GpuBridgeConfig,
    atlas_tracker: DeltaAtlasTracker,
}

impl Default for GpuFrameCompiler {
    fn default() -> Self {
        Self::new(GpuBridgeConfig::default())
    }
}

impl GpuFrameCompiler {
    pub fn new(config: GpuBridgeConfig) -> Self {
        Self {
            config,
            atlas_tracker: DeltaAtlasTracker::new(),
        }
    }

    #[inline]
    pub const fn config(&self) -> &GpuBridgeConfig {
        &self.config
    }

    pub fn set_config(&mut self, config: GpuBridgeConfig) {
        self.config = config;
    }

    /// Reset GPU atlas upload tracking (e.g., after WebGL context loss / WebGPU device recovery).
    pub fn reset_gpu_atlas_state(&mut self) {
        self.atlas_tracker.reset();
    }

    /// Compile a [`SceneLayerTree`] using an ephemeral per-frame [`GlyphAtlas`].
    pub fn compile_scene_tree(&self, tree: &SceneLayerTree) -> CompiledGpuFrame {
        let mut ephemeral_atlas =
            GlyphAtlas::new(self.config.atlas_page_width, self.config.atlas_page_height);
        let mut tracker = DeltaAtlasTracker::new();
        let mut cfg = self.config;
        if tree.width_px.is_finite() && tree.width_px > 0.0 {
            cfg.viewport_width = tree.width_px as f32;
        }
        if tree.height_px.is_finite() && tree.height_px > 0.0 {
            cfg.viewport_height = tree.height_px as f32;
        }
        let mut compiler = BatchCompiler::new(cfg);
        compiler.compile_scene_tree(tree, &mut ephemeral_atlas, &mut tracker)
    }

    /// Compile a [`SceneLayerTree`] against a persistent multi-frame [`GlyphAtlas`],
    /// emitting delta dirty-rect uploads only for glyphs newly added or repacked since the last frame.
    pub fn compile_scene_tree_with_atlas(
        &mut self,
        tree: &SceneLayerTree,
        atlas: &mut GlyphAtlas,
    ) -> CompiledGpuFrame {
        let mut cfg = self.config;
        if tree.width_px.is_finite() && tree.width_px > 0.0 {
            cfg.viewport_width = tree.width_px as f32;
        }
        if tree.height_px.is_finite() && tree.height_px > 0.0 {
            cfg.viewport_height = tree.height_px as f32;
        }
        cfg.atlas_page_width = atlas.page_width();
        cfg.atlas_page_height = atlas.page_height();
        let mut compiler = BatchCompiler::new(cfg);
        compiler.compile_scene_tree(tree, atlas, &mut self.atlas_tracker)
    }

    /// Compile a flat [`PaintCommand`] stream directly into a [`CompiledGpuFrame`].
    pub fn compile_commands(
        &mut self,
        page_index: u32,
        revision: u64,
        width_px: f64,
        height_px: f64,
        commands: &[PaintCommand],
        atlas: &mut GlyphAtlas,
    ) -> CompiledGpuFrame {
        let mut cfg = self.config;
        if width_px.is_finite() && width_px > 0.0 {
            cfg.viewport_width = width_px as f32;
        }
        if height_px.is_finite() && height_px > 0.0 {
            cfg.viewport_height = height_px as f32;
        }
        cfg.atlas_page_width = atlas.page_width();
        cfg.atlas_page_height = atlas.page_height();
        let mut compiler = BatchCompiler::new(cfg);
        compiler.compile_commands(
            page_index,
            revision,
            commands,
            atlas,
            &mut self.atlas_tracker,
        )
    }

    /// Compile a flat bytecode [`DisplayList`] (optionally viewport-culled via `viewport_rect`)
    /// into a [`CompiledGpuFrame`].
    pub fn compile_display_list(
        &mut self,
        dl: &DisplayList,
        viewport_rect: Option<RectPx>,
        atlas: &mut GlyphAtlas,
    ) -> CompiledGpuFrame {
        let cmds = match viewport_rect {
            Some(vp) => dl.replay_viewport(vp),
            None => dl.decompile_to_commands(),
        };
        self.compile_commands(
            dl.page_index as u32,
            dl.revision,
            dl.width_px,
            dl.height_px,
            &cmds,
            atlas,
        )
    }

    /// One-shot compilation from [`SceneLayerTree`] directly into a zero-copy `H2GPU1` byte buffer.
    pub fn compile_scene_to_wire(&self, tree: &SceneLayerTree) -> Vec<u8> {
        self.compile_scene_tree(tree).encode_h2gpu1()
    }

    /// One-shot stateful compilation with a persistent [`GlyphAtlas`] directly into `H2GPU1` bytes.
    pub fn compile_scene_to_wire_with_atlas(
        &mut self,
        tree: &SceneLayerTree,
        atlas: &mut GlyphAtlas,
    ) -> Vec<u8> {
        self.compile_scene_tree_with_atlas(tree, atlas)
            .encode_h2gpu1()
    }
}

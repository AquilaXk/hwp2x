//! Deterministic little-endian **`H2GPU1` Binary Wire Format** encoder, decoder, and
//! zero-copy section inspector.
//!
//! Packs an entire [`CompiledGpuFrame`] into a single 4-byte-aligned `Vec<u8>` so WebAssembly
//! transfers ONE `Uint8Array` view to WebGPU / WebGL2 / Canvas2D workers with zero JSON
//! serialization overhead and direct `new Float32Array(buf, offset, len)` zero-copy slicing:
//!
//! ```text
//! +---------------------------------------------------------------+
//! | 0..32    : 32-byte H2GPU1 Header (magic, ver, flags, page,    |
//! |            revision, section_count, IEEE CRC-32 checksum)     |
//! +---------------------------------------------------------------+
//! | 32..64   : 32-byte Frame Metadata (viewport, dpr, atlas meta) |
//! +---------------------------------------------------------------+
//! | 64..192  : 8 × 16-byte Section Offset Table (all 4B-aligned)  |
//! +---------------------------------------------------------------+
//! | 192..    : Section 1: Vertices (raw LE f32 bits, 4B aligned)  |
//! |            Section 2: Indices (ZigZag + LEB128 delta varint)  |
//! |            Section 3: GlyphInstances (raw LE f32, 4B aligned) |
//! |            Section 4: DrawBatches (44B fixed records)         |
//! |            Section 5: ClipScissors (16B fixed records)        |
//! |            Section 6: GradientUniforms (32B fixed records)    |
//! |            Section 7: GradientStops (8B fixed records)        |
//! |            Section 8: AtlasUploads (rects + raw A8 texels)    |
//! +---------------------------------------------------------------+
//! ```

use crate::renderer::canvas_bridge::{
    AtlasDirtyRect, AtlasUploadQueue, ClipScissor, CompiledGpuFrame, DrawBatch, GpuBlendState,
    GpuGradientStop, GpuPipelineKind, GradientUniformDesc, StencilOpMode,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// 6-byte magic signature identifying the `H2GPU1` binary wire format.
pub const H2GPU1_MAGIC: [u8; 6] = *b"H2GPU1";

/// Current `H2GPU1` wire schema version.
pub const H2GPU1_VERSION: u16 = 1;

/// Fixed 32-byte wire header size in bytes.
pub const H2GPU1_HEADER_SIZE: usize = 32;

/// Fixed 32-byte frame metadata block size immediately following the header.
pub const H2GPU1_META_SIZE: usize = 32;

/// Number of canonical sections in the `H2GPU1` section offset table.
pub const H2GPU1_SECTION_COUNT: usize = 8;

/// Byte size of one [`SectionEntry`] in the section offset table.
pub const SECTION_ENTRY_SIZE: usize = 16;

/// Fixed record size for one encoded [`DrawBatch`].
const DRAW_BATCH_WIRE_SIZE: usize = 44;

/// Fixed record size for one encoded [`ClipScissor`].
const SCISSOR_WIRE_SIZE: usize = 16;

/// Fixed record size for one encoded [`GradientUniformDesc`].
const GRADIENT_UNIFORM_WIRE_SIZE: usize = 32;

/// Fixed record size for one encoded [`GpuGradientStop`].
const GRADIENT_STOP_WIRE_SIZE: usize = 8;

/// Fixed record size for one encoded [`AtlasDirtyRect`].
const ATLAS_RECT_WIRE_SIZE: usize = 28;

/// Header flag: index section uses ZigZag + LEB128 delta varint compression.
pub const WIRE_FLAG_INDEX_VARINT_DELTA: u32 = 1 << 0;
/// Header flag: frame contains instanced glyph quads.
pub const WIRE_FLAG_HAS_GLYPH_INSTANCES: u32 = 1 << 1;
/// Header flag: frame contains delta atlas dirty-rect uploads.
pub const WIRE_FLAG_HAS_ATLAS_UPLOADS: u32 = 1 << 2;
/// Header flag: frame contains linear/radial gradient uniform descriptors.
pub const WIRE_FLAG_HAS_GRADIENTS: u32 = 1 << 3;

/// Compile-time generated IEEE 802.3 CRC-32 lookup table (`0xEDB8_8320`).
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0usize;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Compute the deterministic IEEE 802.3 CRC-32 checksum over `bytes`.
///
/// Standard check value: `crc32_ieee(b"123456789") == 0xCBF4_3926`.
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Canonical section identifiers in the `H2GPU1` section offset table.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SectionKind {
    Vertices = 1,
    IndicesVarintDelta = 2,
    GlyphInstances = 3,
    DrawBatches = 4,
    Scissors = 5,
    GradientUniforms = 6,
    GradientStops = 7,
    AtlasUploads = 8,
}

impl SectionKind {
    pub const ALL: [Self; H2GPU1_SECTION_COUNT] = [
        Self::Vertices,
        Self::IndicesVarintDelta,
        Self::GlyphInstances,
        Self::DrawBatches,
        Self::Scissors,
        Self::GradientUniforms,
        Self::GradientStops,
        Self::AtlasUploads,
    ];

    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    #[inline]
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Vertices),
            2 => Some(Self::IndicesVarintDelta),
            3 => Some(Self::GlyphInstances),
            4 => Some(Self::DrawBatches),
            5 => Some(Self::Scissors),
            6 => Some(Self::GradientUniforms),
            7 => Some(Self::GradientStops),
            8 => Some(Self::AtlasUploads),
            _ => None,
        }
    }
}

/// 16-byte entry in the `H2GPU1` section offset table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionEntry {
    pub kind: SectionKind,
    /// 4-byte-aligned absolute byte offset from the start of the wire buffer.
    pub byte_offset: u32,
    /// Exact payload length in bytes (excluding trailing alignment padding).
    pub byte_len: u32,
    /// Logical element count (`f32` count for float slabs, struct count for typed sections).
    pub element_count: u32,
}

/// Parsed 32-byte `H2GPU1` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WireHeader {
    pub version: u16,
    pub flags: u32,
    pub page_index: u32,
    pub revision: u64,
    pub section_count: u32,
    pub payload_checksum: u32,
}

/// Errors produced when validating or decoding an `H2GPU1` binary wire payload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    Truncated {
        expected: usize,
        actual: usize,
    },
    InvalidMagic([u8; 6]),
    UnsupportedVersion(u16),
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    InvalidSectionCount(u32),
    UnknownSectionId(u32),
    UnalignedSectionOffset {
        section_id: u32,
        byte_offset: u32,
    },
    SectionOutOfBounds {
        section_id: u32,
        end: usize,
        total: usize,
    },
    MissingSection(SectionKind),
    InvalidVarint,
    IndexOutOfRange(i64),
    InvalidEnumTag {
        field: &'static str,
        value: u8,
    },
    MalformedSection(&'static str),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { expected, actual } => {
                write!(
                    f,
                    "H2GPU1 wire buffer truncated: expected at least {expected} bytes, got {actual}"
                )
            }
            Self::InvalidMagic(m) => {
                write!(f, "invalid H2GPU1 magic bytes: {m:02X?}")
            }
            Self::UnsupportedVersion(v) => {
                write!(f, "unsupported H2GPU1 wire version: {v}")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "H2GPU1 CRC-32 checksum mismatch: header=0x{expected:08X}, computed=0x{actual:08X}"
                )
            }
            Self::InvalidSectionCount(n) => {
                write!(f, "invalid H2GPU1 section count: {n}")
            }
            Self::UnknownSectionId(id) => {
                write!(f, "unknown H2GPU1 section id: {id}")
            }
            Self::UnalignedSectionOffset {
                section_id,
                byte_offset,
            } => {
                write!(
                    f,
                    "H2GPU1 section {section_id} offset {byte_offset} is not 4-byte aligned"
                )
            }
            Self::SectionOutOfBounds {
                section_id,
                end,
                total,
            } => {
                write!(
                    f,
                    "H2GPU1 section {section_id} end {end} exceeds buffer length {total}"
                )
            }
            Self::MissingSection(kind) => {
                write!(f, "H2GPU1 missing required section {kind:?}")
            }
            Self::InvalidVarint => write!(f, "invalid LEB128 varint in H2GPU1 index section"),
            Self::IndexOutOfRange(v) => {
                write!(f, "decoded H2GPU1 delta index {v} out of u32 range")
            }
            Self::InvalidEnumTag { field, value } => {
                write!(f, "invalid H2GPU1 enum discriminant for {field}: {value}")
            }
            Self::MalformedSection(msg) => write!(f, "malformed H2GPU1 section: {msg}"),
        }
    }
}

impl std::error::Error for WireError {}

// ============================================================================
// ZigZag + Unsigned LEB128 Delta Coding for Index Buffers
// ============================================================================

#[inline]
const fn zigzag_encode(delta: i64) -> u64 {
    ((delta << 1) ^ (delta >> 63)) as u64
}

#[inline]
const fn zigzag_decode(zz: u64) -> i64 {
    ((zz >> 1) as i64) ^ (-((zz & 1) as i64))
}

#[inline]
fn write_leb128_u64(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
            out.push(byte);
        } else {
            out.push(byte);
            break;
        }
    }
}

#[inline]
fn read_leb128_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, WireError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*cursor).ok_or(WireError::InvalidVarint)?;
        *cursor += 1;
        if shift == 63 && (byte & 0xFE) != 0 {
            return Err(WireError::InvalidVarint);
        }
        result |= u64::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift > 63 {
            return Err(WireError::InvalidVarint);
        }
    }
}

/// Encode a `u32` triangle index slice using ZigZag + LEB128 delta coding.
pub fn encode_indices_varint_delta(indices: &[u32], out: &mut Vec<u8>) {
    out.reserve(indices.len());
    let mut prev = 0i64;
    for &idx in indices {
        let cur = i64::from(idx);
        let delta = cur - prev;
        prev = cur;
        write_leb128_u64(zigzag_encode(delta), out);
    }
}

/// Decode `count` triangle indices from a ZigZag + LEB128 delta-coded byte slice.
pub fn decode_indices_varint_delta(bytes: &[u8], count: usize) -> Result<Vec<u32>, WireError> {
    let mut out = Vec::with_capacity(count);
    let mut cursor = 0usize;
    let mut prev = 0i64;
    for _ in 0..count {
        let zz = read_leb128_u64(bytes, &mut cursor)?;
        let delta = zigzag_decode(zz);
        let cur = prev
            .checked_add(delta)
            .ok_or(WireError::IndexOutOfRange(prev))?;
        let idx = u32::try_from(cur).map_err(|_| WireError::IndexOutOfRange(cur))?;
        out.push(idx);
        prev = cur;
    }
    if cursor != bytes.len() {
        return Err(WireError::MalformedSection(
            "trailing bytes in varint index section",
        ));
    }
    Ok(out)
}

// ============================================================================
// H2GPU1 Encoder
// ============================================================================

#[inline]
fn pad_to_4(buf: &mut Vec<u8>) {
    let rem = buf.len() & 3;
    if rem != 0 {
        let pad = 4 - rem;
        buf.resize(buf.len() + pad, 0u8);
    }
}

/// Encode an entire [`CompiledGpuFrame`] into a deterministic, 4-byte-aligned `H2GPU1`
/// little-endian binary wire buffer with 32-byte header, section offset table, varint-compressed
/// index delta coding, and IEEE CRC-32 checksum.
pub fn encode_frame(frame: &CompiledGpuFrame) -> Vec<u8> {
    let table_offset = H2GPU1_HEADER_SIZE + H2GPU1_META_SIZE;
    let payload_start = table_offset + H2GPU1_SECTION_COUNT * SECTION_ENTRY_SIZE;

    let estimated_bytes = payload_start
        + frame.vertices.len() * 4
        + frame.indices.len() * 2
        + frame.glyph_instances.len() * 4
        + frame.batches.len() * DRAW_BATCH_WIRE_SIZE
        + frame.scissors.len() * SCISSOR_WIRE_SIZE
        + frame.gradient_uniforms.len() * GRADIENT_UNIFORM_WIRE_SIZE
        + frame.gradient_stops.len() * GRADIENT_STOP_WIRE_SIZE
        + frame.atlas_uploads.dirty_rects.len() * ATLAS_RECT_WIRE_SIZE
        + frame.atlas_uploads.pixel_data.len()
        + 64;

    let mut buf = Vec::with_capacity(estimated_bytes);

    let mut flags = WIRE_FLAG_INDEX_VARINT_DELTA;
    if !frame.glyph_instances.is_empty() {
        flags |= WIRE_FLAG_HAS_GLYPH_INSTANCES;
    }
    if !frame.atlas_uploads.is_empty() {
        flags |= WIRE_FLAG_HAS_ATLAS_UPLOADS;
    }
    if !frame.gradient_uniforms.is_empty() {
        flags |= WIRE_FLAG_HAS_GRADIENTS;
    }

    // 1. 32-byte Header (checksum patched after all sections are written).
    buf.extend_from_slice(&H2GPU1_MAGIC);
    buf.extend_from_slice(&H2GPU1_VERSION.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&frame.page_index.to_le_bytes());
    buf.extend_from_slice(&frame.revision.to_le_bytes());
    buf.extend_from_slice(&(H2GPU1_SECTION_COUNT as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // placeholder for CRC-32 checksum at [28..32]
    debug_assert_eq!(buf.len(), H2GPU1_HEADER_SIZE);

    // 2. 32-byte Metadata Block.
    buf.extend_from_slice(&frame.viewport_width.to_bits().to_le_bytes());
    buf.extend_from_slice(&frame.viewport_height.to_bits().to_le_bytes());
    buf.extend_from_slice(&frame.device_pixel_ratio.to_bits().to_le_bytes());
    buf.extend_from_slice(&frame.atlas_uploads.page_width.to_le_bytes());
    buf.extend_from_slice(&frame.atlas_uploads.page_height.to_le_bytes());
    buf.extend_from_slice(&frame.atlas_uploads.atlas_generation.to_le_bytes());
    buf.extend_from_slice(&frame.stats.culled_command_count.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // reserved
    debug_assert_eq!(buf.len(), table_offset);

    // 3. Reserve 128-byte Section Offset Table (8 × 16 bytes).
    buf.resize(payload_start, 0u8);

    let mut entries = [SectionEntry {
        kind: SectionKind::Vertices,
        byte_offset: 0,
        byte_len: 0,
        element_count: 0,
    }; H2GPU1_SECTION_COUNT];

    // Section 1: Vertices (raw little-endian f32 bits, 4-byte aligned).
    pad_to_4(&mut buf);
    let s1_off = buf.len() as u32;
    for &v in &frame.vertices {
        buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    entries[0] = SectionEntry {
        kind: SectionKind::Vertices,
        byte_offset: s1_off,
        byte_len: (buf.len() as u32) - s1_off,
        element_count: frame.vertices.len() as u32,
    };

    // Section 2: Indices (ZigZag + LEB128 varint delta-coded).
    pad_to_4(&mut buf);
    let s2_off = buf.len() as u32;
    encode_indices_varint_delta(&frame.indices, &mut buf);
    entries[1] = SectionEntry {
        kind: SectionKind::IndicesVarintDelta,
        byte_offset: s2_off,
        byte_len: (buf.len() as u32) - s2_off,
        element_count: frame.indices.len() as u32,
    };

    // Section 3: GlyphInstances (raw little-endian f32 bits, 4-byte aligned).
    pad_to_4(&mut buf);
    let s3_off = buf.len() as u32;
    for &v in &frame.glyph_instances {
        buf.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    entries[2] = SectionEntry {
        kind: SectionKind::GlyphInstances,
        byte_offset: s3_off,
        byte_len: (buf.len() as u32) - s3_off,
        element_count: frame.glyph_instances.len() as u32,
    };

    // Section 4: DrawBatches (44 bytes each).
    pad_to_4(&mut buf);
    let s4_off = buf.len() as u32;
    for b in &frame.batches {
        buf.push(b.pipeline.as_u8());
        buf.push(b.blend_mode.as_u8());
        buf.push(b.stencil_mode.as_u8());
        buf.push(b.stencil_ref);
        buf.extend_from_slice(&b.scissor_index.to_le_bytes());
        buf.extend_from_slice(&b.texture_id.to_le_bytes());
        buf.extend_from_slice(&b.uniform_index.to_le_bytes());
        buf.extend_from_slice(&b.vertex_offset.to_le_bytes());
        buf.extend_from_slice(&b.vertex_count.to_le_bytes());
        buf.extend_from_slice(&b.index_offset.to_le_bytes());
        buf.extend_from_slice(&b.index_count.to_le_bytes());
        buf.extend_from_slice(&b.instance_offset.to_le_bytes());
        buf.extend_from_slice(&b.instance_count.to_le_bytes());
        buf.extend_from_slice(&b.primitive_count.to_le_bytes());
    }
    entries[3] = SectionEntry {
        kind: SectionKind::DrawBatches,
        byte_offset: s4_off,
        byte_len: (buf.len() as u32) - s4_off,
        element_count: frame.batches.len() as u32,
    };

    // Section 5: ClipScissors (16 bytes each).
    pad_to_4(&mut buf);
    let s5_off = buf.len() as u32;
    for s in &frame.scissors {
        buf.extend_from_slice(&s.x.to_le_bytes());
        buf.extend_from_slice(&s.y.to_le_bytes());
        buf.extend_from_slice(&s.width.to_le_bytes());
        buf.extend_from_slice(&s.height.to_le_bytes());
    }
    entries[4] = SectionEntry {
        kind: SectionKind::Scissors,
        byte_offset: s5_off,
        byte_len: (buf.len() as u32) - s5_off,
        element_count: frame.scissors.len() as u32,
    };

    // Section 6: GradientUniforms (32 bytes each).
    pad_to_4(&mut buf);
    let s6_off = buf.len() as u32;
    for g in &frame.gradient_uniforms {
        buf.push(g.kind);
        buf.push(g.spread);
        buf.extend_from_slice(&g.stop_count.to_le_bytes());
        buf.extend_from_slice(&g.stop_offset.to_le_bytes());
        for p in g.params {
            buf.extend_from_slice(&p.to_bits().to_le_bytes());
        }
    }
    entries[5] = SectionEntry {
        kind: SectionKind::GradientUniforms,
        byte_offset: s6_off,
        byte_len: (buf.len() as u32) - s6_off,
        element_count: frame.gradient_uniforms.len() as u32,
    };

    // Section 7: GradientStops (8 bytes each).
    pad_to_4(&mut buf);
    let s7_off = buf.len() as u32;
    for st in &frame.gradient_stops {
        buf.extend_from_slice(&st.offset.to_bits().to_le_bytes());
        buf.extend_from_slice(&st.rgba.to_le_bytes());
    }
    entries[6] = SectionEntry {
        kind: SectionKind::GradientStops,
        byte_offset: s7_off,
        byte_len: (buf.len() as u32) - s7_off,
        element_count: frame.gradient_stops.len() as u32,
    };

    // Section 8: AtlasUploads (header + dirty rects + raw A8 texel payload).
    pad_to_4(&mut buf);
    let s8_off = buf.len() as u32;
    buf.extend_from_slice(&(frame.atlas_uploads.dirty_rects.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(frame.atlas_uploads.pixel_data.len() as u32).to_le_bytes());
    for r in &frame.atlas_uploads.dirty_rects {
        buf.extend_from_slice(&r.page_index.to_le_bytes());
        buf.extend_from_slice(&r.x.to_le_bytes());
        buf.extend_from_slice(&r.y.to_le_bytes());
        buf.extend_from_slice(&r.width.to_le_bytes());
        buf.extend_from_slice(&r.height.to_le_bytes());
        buf.extend_from_slice(&0u16.to_le_bytes()); // alignment pad
        buf.extend_from_slice(&r.pixel_offset.to_le_bytes());
        buf.extend_from_slice(&r.pixel_len.to_le_bytes());
        buf.extend_from_slice(&r.generation.to_le_bytes());
    }
    buf.extend_from_slice(&frame.atlas_uploads.pixel_data);
    entries[7] = SectionEntry {
        kind: SectionKind::AtlasUploads,
        byte_offset: s8_off,
        byte_len: (buf.len() as u32) - s8_off,
        element_count: frame.atlas_uploads.dirty_rects.len() as u32,
    };

    // Final trailing 4-byte alignment so total buffer byte length is a clean multiple of 4.
    pad_to_4(&mut buf);

    // Patch Section Offset Table at [64..192].
    for (idx, entry) in entries.iter().enumerate() {
        let base = table_offset + idx * SECTION_ENTRY_SIZE;
        buf[base..base + 4].copy_from_slice(&entry.kind.as_u32().to_le_bytes());
        buf[base + 4..base + 8].copy_from_slice(&entry.byte_offset.to_le_bytes());
        buf[base + 8..base + 12].copy_from_slice(&entry.byte_len.to_le_bytes());
        buf[base + 12..base + 16].copy_from_slice(&entry.element_count.to_le_bytes());
    }

    // Compute IEEE CRC-32 over everything after the 32-byte header and patch [28..32].
    let checksum = crc32_ieee(&buf[H2GPU1_HEADER_SIZE..]);
    buf[28..32].copy_from_slice(&checksum.to_le_bytes());

    buf
}

// ============================================================================
// Zero-Copy Inspector & Full H2GPU1 Decoder
// ============================================================================

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> Result<u16, WireError> {
    let slice = bytes.get(off..off + 2).ok_or(WireError::Truncated {
        expected: off + 2,
        actual: bytes.len(),
    })?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Result<u32, WireError> {
    let slice = bytes.get(off..off + 4).ok_or(WireError::Truncated {
        expected: off + 4,
        actual: bytes.len(),
    })?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_i32_le(bytes: &[u8], off: usize) -> Result<i32, WireError> {
    let slice = bytes.get(off..off + 4).ok_or(WireError::Truncated {
        expected: off + 4,
        actual: bytes.len(),
    })?;
    Ok(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> Result<u64, WireError> {
    let slice = bytes.get(off..off + 8).ok_or(WireError::Truncated {
        expected: off + 8,
        actual: bytes.len(),
    })?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

#[inline]
fn read_f32_bits_le(bytes: &[u8], off: usize) -> Result<f32, WireError> {
    Ok(f32::from_bits(read_u32_le(bytes, off)?))
}

/// Zero-copy validated view over an `H2GPU1` wire buffer.
///
/// Validates magic, version, CRC-32 checksum, and 4-byte section alignment without allocating
/// any vertex, instance, or pixel buffers — ideal for WASM→JS WebGPU/WebGL2 worker handoff.
#[derive(Debug, Clone, Copy)]
pub struct WireFrameView<'a> {
    bytes: &'a [u8],
    header: WireHeader,
    viewport_width: f32,
    viewport_height: f32,
    device_pixel_ratio: f32,
    atlas_page_width: u16,
    atlas_page_height: u16,
    atlas_generation: u64,
    culled_command_count: u32,
    sections: [SectionEntry; H2GPU1_SECTION_COUNT],
}

impl<'a> WireFrameView<'a> {
    /// Parse and cryptographically/CRC-verify an `H2GPU1` buffer in zero-copy fashion.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, WireError> {
        let min_len =
            H2GPU1_HEADER_SIZE + H2GPU1_META_SIZE + H2GPU1_SECTION_COUNT * SECTION_ENTRY_SIZE;
        if bytes.len() < min_len {
            return Err(WireError::Truncated {
                expected: min_len,
                actual: bytes.len(),
            });
        }

        let mut magic = [0u8; 6];
        magic.copy_from_slice(&bytes[0..6]);
        if magic != H2GPU1_MAGIC {
            return Err(WireError::InvalidMagic(magic));
        }

        let version = read_u16_le(bytes, 6)?;
        if version != H2GPU1_VERSION {
            return Err(WireError::UnsupportedVersion(version));
        }

        let flags = read_u32_le(bytes, 8)?;
        let page_index = read_u32_le(bytes, 12)?;
        let revision = read_u64_le(bytes, 16)?;
        let section_count = read_u32_le(bytes, 24)?;
        let expected_checksum = read_u32_le(bytes, 28)?;

        if section_count as usize != H2GPU1_SECTION_COUNT {
            return Err(WireError::InvalidSectionCount(section_count));
        }

        let actual_checksum = crc32_ieee(&bytes[H2GPU1_HEADER_SIZE..]);
        if actual_checksum != expected_checksum {
            return Err(WireError::ChecksumMismatch {
                expected: expected_checksum,
                actual: actual_checksum,
            });
        }

        let viewport_width = read_f32_bits_le(bytes, 32)?;
        let viewport_height = read_f32_bits_le(bytes, 36)?;
        let device_pixel_ratio = read_f32_bits_le(bytes, 40)?;
        let atlas_page_width = read_u16_le(bytes, 44)?;
        let atlas_page_height = read_u16_le(bytes, 46)?;
        let atlas_generation = read_u64_le(bytes, 48)?;
        let culled_command_count = read_u32_le(bytes, 56)?;

        let table_offset = H2GPU1_HEADER_SIZE + H2GPU1_META_SIZE;
        let mut sections = [SectionEntry {
            kind: SectionKind::Vertices,
            byte_offset: 0,
            byte_len: 0,
            element_count: 0,
        }; H2GPU1_SECTION_COUNT];

        for (i, slot) in sections.iter_mut().enumerate() {
            let base = table_offset + i * SECTION_ENTRY_SIZE;
            let raw_id = read_u32_le(bytes, base)?;
            let kind = SectionKind::from_u32(raw_id).ok_or(WireError::UnknownSectionId(raw_id))?;
            let byte_offset = read_u32_le(bytes, base + 4)?;
            let byte_len = read_u32_le(bytes, base + 8)?;
            let element_count = read_u32_le(bytes, base + 12)?;

            if (byte_offset & 3) != 0 {
                return Err(WireError::UnalignedSectionOffset {
                    section_id: raw_id,
                    byte_offset,
                });
            }
            let end = (byte_offset as usize)
                .checked_add(byte_len as usize)
                .ok_or(WireError::SectionOutOfBounds {
                    section_id: raw_id,
                    end: usize::MAX,
                    total: bytes.len(),
                })?;
            if end > bytes.len() {
                return Err(WireError::SectionOutOfBounds {
                    section_id: raw_id,
                    end,
                    total: bytes.len(),
                });
            }
            *slot = SectionEntry {
                kind,
                byte_offset,
                byte_len,
                element_count,
            };
        }

        Ok(Self {
            bytes,
            header: WireHeader {
                version,
                flags,
                page_index,
                revision,
                section_count,
                payload_checksum: expected_checksum,
            },
            viewport_width,
            viewport_height,
            device_pixel_ratio,
            atlas_page_width,
            atlas_page_height,
            atlas_generation,
            culled_command_count,
            sections,
        })
    }

    #[inline]
    pub const fn header(&self) -> WireHeader {
        self.header
    }

    #[inline]
    pub const fn sections(&self) -> &[SectionEntry; H2GPU1_SECTION_COUNT] {
        &self.sections
    }

    pub fn section(&self, kind: SectionKind) -> Option<SectionEntry> {
        self.sections.iter().copied().find(|s| s.kind == kind)
    }

    pub fn section_bytes(&self, kind: SectionKind) -> Option<&'a [u8]> {
        let s = self.section(kind)?;
        let start = s.byte_offset as usize;
        let end = start + (s.byte_len as usize);
        self.bytes.get(start..end)
    }

    /// Borrow the raw 4-byte-aligned little-endian vertex `f32` byte slice directly.
    pub fn vertex_bytes(&self) -> &'a [u8] {
        self.section_bytes(SectionKind::Vertices).unwrap_or(&[])
    }

    /// Borrow the raw 4-byte-aligned little-endian glyph instance `f32` byte slice directly.
    pub fn glyph_instance_bytes(&self) -> &'a [u8] {
        self.section_bytes(SectionKind::GlyphInstances)
            .unwrap_or(&[])
    }

    /// Ratio of uncompressed `u32` index bytes to varint delta-coded bytes (`> 1.0` = savings).
    pub fn index_compression_ratio(&self) -> f64 {
        let Some(s) = self.section(SectionKind::IndicesVarintDelta) else {
            return 1.0;
        };
        if s.byte_len == 0 || s.element_count == 0 {
            return 1.0;
        }
        (f64::from(s.element_count) * 4.0) / f64::from(s.byte_len)
    }

    /// Fully decode this verified wire view into an owned [`CompiledGpuFrame`].
    pub fn decode_frame(&self) -> Result<CompiledGpuFrame, WireError> {
        // 1. Vertices
        let s_verts = self
            .section(SectionKind::Vertices)
            .ok_or(WireError::MissingSection(SectionKind::Vertices))?;
        let v_bytes = self
            .section_bytes(SectionKind::Vertices)
            .ok_or(WireError::MissingSection(SectionKind::Vertices))?;
        let expected_v_bytes = (s_verts.element_count as usize)
            .checked_mul(4)
            .ok_or(WireError::MalformedSection("vertex count overflow"))?;
        if v_bytes.len() != expected_v_bytes {
            return Err(WireError::MalformedSection(
                "vertex section byte length mismatch",
            ));
        }
        let mut vertices = Vec::with_capacity(s_verts.element_count as usize);
        for i in 0..(s_verts.element_count as usize) {
            vertices.push(read_f32_bits_le(v_bytes, i * 4)?);
        }

        // 2. Indices (varint delta)
        let s_idx = self
            .section(SectionKind::IndicesVarintDelta)
            .ok_or(WireError::MissingSection(SectionKind::IndicesVarintDelta))?;
        let i_bytes = self
            .section_bytes(SectionKind::IndicesVarintDelta)
            .ok_or(WireError::MissingSection(SectionKind::IndicesVarintDelta))?;
        let indices = decode_indices_varint_delta(i_bytes, s_idx.element_count as usize)?;

        // 3. Glyph instances
        let s_inst = self
            .section(SectionKind::GlyphInstances)
            .ok_or(WireError::MissingSection(SectionKind::GlyphInstances))?;
        let inst_bytes = self
            .section_bytes(SectionKind::GlyphInstances)
            .ok_or(WireError::MissingSection(SectionKind::GlyphInstances))?;
        let expected_inst_bytes = (s_inst.element_count as usize)
            .checked_mul(4)
            .ok_or(WireError::MalformedSection("glyph instance count overflow"))?;
        if inst_bytes.len() != expected_inst_bytes {
            return Err(WireError::MalformedSection(
                "glyph instance section byte length mismatch",
            ));
        }
        let mut glyph_instances = Vec::with_capacity(s_inst.element_count as usize);
        for i in 0..(s_inst.element_count as usize) {
            glyph_instances.push(read_f32_bits_le(inst_bytes, i * 4)?);
        }

        // 4. DrawBatches
        let s_batches = self
            .section(SectionKind::DrawBatches)
            .ok_or(WireError::MissingSection(SectionKind::DrawBatches))?;
        let b_bytes = self
            .section_bytes(SectionKind::DrawBatches)
            .ok_or(WireError::MissingSection(SectionKind::DrawBatches))?;
        let expected_b_bytes = (s_batches.element_count as usize)
            .checked_mul(DRAW_BATCH_WIRE_SIZE)
            .ok_or(WireError::MalformedSection("batch count overflow"))?;
        if b_bytes.len() != expected_b_bytes {
            return Err(WireError::MalformedSection(
                "draw batch section byte length mismatch",
            ));
        }
        let mut batches = Vec::with_capacity(s_batches.element_count as usize);
        for i in 0..(s_batches.element_count as usize) {
            let off = i * DRAW_BATCH_WIRE_SIZE;
            let raw_pipe = b_bytes[off];
            let raw_blend = b_bytes[off + 1];
            let raw_stencil = b_bytes[off + 2];
            let stencil_ref = b_bytes[off + 3];
            let pipeline = GpuPipelineKind::from_u8(raw_pipe).ok_or(WireError::InvalidEnumTag {
                field: "DrawBatch::pipeline",
                value: raw_pipe,
            })?;
            let blend_mode =
                GpuBlendState::from_u8(raw_blend).ok_or(WireError::InvalidEnumTag {
                    field: "DrawBatch::blend_mode",
                    value: raw_blend,
                })?;
            let stencil_mode =
                StencilOpMode::from_u8(raw_stencil).ok_or(WireError::InvalidEnumTag {
                    field: "DrawBatch::stencil_mode",
                    value: raw_stencil,
                })?;
            batches.push(DrawBatch {
                pipeline,
                blend_mode,
                scissor_index: read_u32_le(b_bytes, off + 4)?,
                stencil_mode,
                stencil_ref,
                texture_id: read_u32_le(b_bytes, off + 8)?,
                uniform_index: read_u32_le(b_bytes, off + 12)?,
                vertex_offset: read_u32_le(b_bytes, off + 16)?,
                vertex_count: read_u32_le(b_bytes, off + 20)?,
                index_offset: read_u32_le(b_bytes, off + 24)?,
                index_count: read_u32_le(b_bytes, off + 28)?,
                instance_offset: read_u32_le(b_bytes, off + 32)?,
                instance_count: read_u32_le(b_bytes, off + 36)?,
                primitive_count: read_u32_le(b_bytes, off + 40)?,
            });
        }

        // 5. Scissors
        let s_scis = self
            .section(SectionKind::Scissors)
            .ok_or(WireError::MissingSection(SectionKind::Scissors))?;
        let sc_bytes = self
            .section_bytes(SectionKind::Scissors)
            .ok_or(WireError::MissingSection(SectionKind::Scissors))?;
        let expected_sc_bytes = (s_scis.element_count as usize)
            .checked_mul(SCISSOR_WIRE_SIZE)
            .ok_or(WireError::MalformedSection("scissor count overflow"))?;
        if sc_bytes.len() != expected_sc_bytes {
            return Err(WireError::MalformedSection(
                "scissor section byte length mismatch",
            ));
        }
        let mut scissors = Vec::with_capacity(s_scis.element_count as usize);
        for i in 0..(s_scis.element_count as usize) {
            let off = i * SCISSOR_WIRE_SIZE;
            scissors.push(ClipScissor {
                x: read_i32_le(sc_bytes, off)?,
                y: read_i32_le(sc_bytes, off + 4)?,
                width: read_u32_le(sc_bytes, off + 8)?,
                height: read_u32_le(sc_bytes, off + 12)?,
            });
        }

        // 6. GradientUniforms
        let s_gu = self
            .section(SectionKind::GradientUniforms)
            .ok_or(WireError::MissingSection(SectionKind::GradientUniforms))?;
        let gu_bytes = self
            .section_bytes(SectionKind::GradientUniforms)
            .ok_or(WireError::MissingSection(SectionKind::GradientUniforms))?;
        let expected_gu_bytes = (s_gu.element_count as usize)
            .checked_mul(GRADIENT_UNIFORM_WIRE_SIZE)
            .ok_or(WireError::MalformedSection(
                "gradient uniform count overflow",
            ))?;
        if gu_bytes.len() != expected_gu_bytes {
            return Err(WireError::MalformedSection(
                "gradient uniform section byte length mismatch",
            ));
        }
        let mut gradient_uniforms = Vec::with_capacity(s_gu.element_count as usize);
        for i in 0..(s_gu.element_count as usize) {
            let off = i * GRADIENT_UNIFORM_WIRE_SIZE;
            let kind = gu_bytes[off];
            let spread = gu_bytes[off + 1];
            let stop_count = read_u16_le(gu_bytes, off + 2)?;
            let stop_offset = read_u32_le(gu_bytes, off + 4)?;
            let params = [
                read_f32_bits_le(gu_bytes, off + 8)?,
                read_f32_bits_le(gu_bytes, off + 12)?,
                read_f32_bits_le(gu_bytes, off + 16)?,
                read_f32_bits_le(gu_bytes, off + 20)?,
                read_f32_bits_le(gu_bytes, off + 24)?,
                read_f32_bits_le(gu_bytes, off + 28)?,
            ];
            gradient_uniforms.push(GradientUniformDesc {
                kind,
                spread,
                stop_offset,
                stop_count,
                params,
            });
        }

        // 7. GradientStops
        let s_gs = self
            .section(SectionKind::GradientStops)
            .ok_or(WireError::MissingSection(SectionKind::GradientStops))?;
        let gs_bytes = self
            .section_bytes(SectionKind::GradientStops)
            .ok_or(WireError::MissingSection(SectionKind::GradientStops))?;
        let expected_gs_bytes = (s_gs.element_count as usize)
            .checked_mul(GRADIENT_STOP_WIRE_SIZE)
            .ok_or(WireError::MalformedSection("gradient stop count overflow"))?;
        if gs_bytes.len() != expected_gs_bytes {
            return Err(WireError::MalformedSection(
                "gradient stop section byte length mismatch",
            ));
        }
        let mut gradient_stops = Vec::with_capacity(s_gs.element_count as usize);
        for i in 0..(s_gs.element_count as usize) {
            let off = i * GRADIENT_STOP_WIRE_SIZE;
            gradient_stops.push(GpuGradientStop {
                offset: read_f32_bits_le(gs_bytes, off)?,
                rgba: read_u32_le(gs_bytes, off + 4)?,
            });
        }

        // 8. AtlasUploads
        let a_bytes = self
            .section_bytes(SectionKind::AtlasUploads)
            .ok_or(WireError::MissingSection(SectionKind::AtlasUploads))?;
        if a_bytes.len() < 8 {
            return Err(WireError::MalformedSection(
                "atlas uploads header truncated",
            ));
        }
        let rect_count = read_u32_le(a_bytes, 0)? as usize;
        let pixel_len = read_u32_le(a_bytes, 4)? as usize;
        let rects_bytes = rect_count
            .checked_mul(ATLAS_RECT_WIRE_SIZE)
            .ok_or(WireError::MalformedSection("atlas rect count overflow"))?;
        let expected_a_bytes = 8usize
            .checked_add(rects_bytes)
            .and_then(|v| v.checked_add(pixel_len))
            .ok_or(WireError::MalformedSection("atlas section size overflow"))?;
        if a_bytes.len() != expected_a_bytes {
            return Err(WireError::MalformedSection(
                "atlas section byte length mismatch",
            ));
        }

        let mut dirty_rects = Vec::with_capacity(rect_count);
        for i in 0..rect_count {
            let off = 8 + i * ATLAS_RECT_WIRE_SIZE;
            dirty_rects.push(AtlasDirtyRect {
                page_index: read_u16_le(a_bytes, off)?,
                x: read_u16_le(a_bytes, off + 2)?,
                y: read_u16_le(a_bytes, off + 4)?,
                width: read_u16_le(a_bytes, off + 6)?,
                height: read_u16_le(a_bytes, off + 8)?,
                pixel_offset: read_u32_le(a_bytes, off + 12)?,
                pixel_len: read_u32_le(a_bytes, off + 16)?,
                generation: read_u64_le(a_bytes, off + 20)?,
            });
        }
        let pixel_start = 8 + rects_bytes;
        let pixel_data = a_bytes[pixel_start..pixel_start + pixel_len].to_vec();

        let mut frame = CompiledGpuFrame {
            page_index: self.header.page_index,
            revision: self.header.revision,
            viewport_width: self.viewport_width,
            viewport_height: self.viewport_height,
            device_pixel_ratio: self.device_pixel_ratio,
            vertices,
            indices,
            glyph_instances,
            batches,
            scissors,
            gradient_uniforms,
            gradient_stops,
            atlas_uploads: AtlasUploadQueue {
                page_width: self.atlas_page_width,
                page_height: self.atlas_page_height,
                atlas_generation: self.atlas_generation,
                dirty_rects,
                pixel_data,
            },
            stats: Default::default(),
        };
        frame.recompute_stats(self.culled_command_count);
        Ok(frame)
    }
}

/// Decode a complete [`CompiledGpuFrame`] from an `H2GPU1` little-endian binary wire buffer.
pub fn decode_frame(bytes: &[u8]) -> Result<CompiledGpuFrame, WireError> {
    let view = WireFrameView::parse(bytes)?;
    view.decode_frame()
}

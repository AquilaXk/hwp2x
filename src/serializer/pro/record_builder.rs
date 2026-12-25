//! Bit-Exact HWP 5.0 Low-Level Record Stream Builder DSL (`Hwp5RecordBuilder`).
//!
//! Features:
//! - **Zero per-record heap allocation**: writes payload bytes directly into a single reusable
//!   output `Vec<u8>` buffer and patches the 4-byte record header in-place, automatically
//!   promoting payloads `>= 0xFFF` (4,095 bytes) to HWP 5.0 extended-length framing.
//! - **Nesting `level` guard** (`Strict`, `DebugOnly`, `Disabled`): catches illegal level jumps
//!   `next_level > prev_level + 1` (and starting a stream at `level > 0`, or tag/level > 1023).
//! - **Deterministic SHA-256 [`RecordSeal`] computation** for untouched-stream / untouched-record
//!   verification and incremental range sealing via checkpoints.
//! - **Fluent builders** for every `DocInfo` (`0x10..=0x61`) and `BodyText` (`0x42..=0x63`) record!

use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataType, BorderFill, BorderLineStyle, BulletDef, CTRL_CHAR_PARA_BREAK, CharShape,
    CompatibleDocument, DocInfo, DocProperties, FontFace, ForbiddenChar, LayoutCompatibility,
    LineSeg, MemoShape, NumberingDef, NumberingLevel, ParaShape, ParagraphExt, RangeTag, RawRecord,
    RecordSeal, RichBinDataItem, RichBorderEdge, RichBorderFill, RichBulletDef, RichNumberingDef,
    RichPageDef, RichStyleDef, RichTabDef, StyleDef, TabAlign, TabDef, TextOffsetType, TrackChange,
    TrackChangeAuthor, TrackChangeConfig, TrackChangeKind, ctrl_id_to_wire, sha256_digest,
};
use crate::parser::hwp5::record::{pack_record_header, unpack_record_header};
use crate::serializer::hwp5::shapes::encode_fill_brush;
use crate::serializer::hwp5::tags;
use crate::units::{ColorRef, HwpUnit};
use std::ops::Range;

/// 12-bit extended-length sentinel in HWP 5.0 record headers (`4095`).
pub const EXTENDED_SIZE_SENTINEL: usize = 0xFFF;

/// Maximum 10-bit HWP 5.0 tag ID (`1023`).
pub const MAX_TAG_ID: u16 = 0x3FF;

/// Maximum 10-bit HWP 5.0 tree nesting level (`1023`).
pub const MAX_LEVEL: u16 = 0x3FF;

/// Nesting validation policy for [`Hwp5RecordBuilder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LevelGuardMode {
    /// Always reject illegal level jumps (`level > prev + 1` or starting at `level > 0`)
    /// and out-of-range 10-bit tags/levels with `Err(Hwp2xError::InvalidFormat)`.
    #[default]
    Strict,
    /// Enforce nesting checks via `debug_assert!` in debug builds only.
    DebugOnly,
    /// Disable nesting checks (still enforces 10-bit tag/level bounds).
    Disabled,
}

/// Verification summary for a parsed/validated HWP 5.0 raw record stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordStreamSummary {
    pub record_count: usize,
    pub total_bytes: usize,
    pub max_level: u16,
    pub extended_length_count: usize,
    pub sha256: [u8; 32],
}

/// 18-slot `HWPTAG_ID_MAPPINGS` (`0x11`, 72 bytes) table counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IdMappingsCounts {
    pub bin_data: u32,
    pub hangul_fonts: u32,
    pub english_fonts: u32,
    pub hanja_fonts: u32,
    pub japanese_fonts: u32,
    pub other_fonts: u32,
    pub symbol_fonts: u32,
    pub user_fonts: u32,
    pub border_fills: u32,
    pub char_shapes: u32,
    pub tab_defs: u32,
    pub numberings: u32,
    pub bullets: u32,
    pub para_shapes: u32,
    pub styles: u32,
    pub memo_shapes: u32,
    pub track_change_authors: u32,
    pub track_changes: u32,
}

impl IdMappingsCounts {
    /// Derive canonical 18-slot counts from a `DocInfo` (replicating fonts across all 7 script buckets).
    pub fn from_doc_info(info: &DocInfo) -> Self {
        let f = info.fonts.len() as u32;
        Self {
            bin_data: info.bin_data.len() as u32,
            hangul_fonts: f,
            english_fonts: f,
            hanja_fonts: f,
            japanese_fonts: f,
            other_fonts: f,
            symbol_fonts: f,
            user_fonts: f,
            border_fills: info.border_fills.len() as u32,
            char_shapes: info.char_shapes.len() as u32,
            tab_defs: info.tab_defs.len() as u32,
            numberings: info.numberings.len() as u32,
            bullets: info.bullets.len() as u32,
            para_shapes: info.para_shapes.len() as u32,
            styles: info.styles.len() as u32,
            memo_shapes: 0,
            track_change_authors: 0,
            track_changes: 0,
        }
    }
}

/// Bit-exact specification for `HWPTAG_PARA_HEADER` (`0x42`, 22 or 24 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParaHeaderSpec {
    pub char_count: u32,
    /// Sets MSB `0x8000_0000` on `char_count` — required on the last paragraph of every list scope.
    pub is_last_in_scope: bool,
    pub control_mask: u32,
    pub para_shape_id: u16,
    pub style_id: u8,
    pub column_break_mask: u8,
    pub char_shape_count: u16,
    pub range_tag_count: u16,
    pub line_align_count: u16,
    pub instance_id: u32,
    pub is_merged_by_track: u16,
}

/// Zero-allocation payload writer borrowing the builder's output buffer directly.
pub struct RecordPayloadWriter<'a> {
    buf: &'a mut Vec<u8>,
}

impl<'a> RecordPayloadWriter<'a> {
    #[inline]
    pub fn write_u8(&mut self, v: u8) -> &mut Self {
        self.buf.push(v);
        self
    }

    #[inline]
    pub fn write_i8(&mut self, v: i8) -> &mut Self {
        self.buf.push(v as u8);
        self
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_i16(&mut self, v: i16) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) -> &mut Self {
        self.buf.extend_from_slice(&v.to_le_bytes());
        self
    }

    #[inline]
    pub fn write_hwp_unit(&mut self, u: HwpUnit) -> &mut Self {
        self.write_i32(u.raw())
    }

    #[inline]
    pub fn write_color_bgr(&mut self, c: ColorRef) -> &mut Self {
        self.write_u32(c.to_hwp_bgr())
    }

    #[inline]
    pub fn write_ctrl_id(&mut self, id: [u8; 4]) -> &mut Self {
        self.buf.extend_from_slice(&ctrl_id_to_wire(id));
        self
    }

    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(bytes);
        self
    }

    #[inline]
    pub fn write_zeros(&mut self, count: usize) -> &mut Self {
        self.buf.resize(self.buf.len() + count, 0);
        self
    }

    /// Write an HWP 5.0 length-prefixed UTF-16LE string (`u16` UTF-16 code unit count + units).
    pub fn write_wstring(&mut self, s: &str) -> &mut Self {
        let char_count = s.encode_utf16().count().min(u16::MAX as usize) as u16;
        self.write_u16(char_count);
        for u in s.encode_utf16().take(usize::from(char_count)) {
            self.buf.extend_from_slice(&u.to_le_bytes());
        }
        self
    }

    /// Write raw UTF-16LE code units without a length prefix.
    pub fn write_utf16_units(&mut self, units: &[u16]) -> &mut Self {
        self.buf.reserve(units.len() * 2);
        for &u in units {
            self.buf.extend_from_slice(&u.to_le_bytes());
        }
        self
    }

    /// Access the underlying buffer directly for advanced zero-alloc encoders.
    #[inline]
    pub fn raw_mut(&mut self) -> &mut Vec<u8> {
        self.buf
    }
}

/// Zero-alloc, bit-exact HWP 5.0 record stream builder with automatic `0xFFF` extended-length
/// framing, strict nesting-level guard, and deterministic SHA-256 [`RecordSeal`] support.
#[derive(Debug, Clone)]
pub struct Hwp5RecordBuilder {
    buf: Vec<u8>,
    guard: LevelGuardMode,
    last_level: Option<u16>,
    record_count: usize,
    extended_length_count: usize,
    max_level: u16,
}

impl Default for Hwp5RecordBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl Hwp5RecordBuilder {
    /// Create a new builder in [`LevelGuardMode::Strict`] mode.
    pub fn new() -> Self {
        Self::with_capacity_and_guard(4096, LevelGuardMode::Strict)
    }

    /// Create a new builder with preallocated buffer capacity and explicit guard policy.
    pub fn with_capacity_and_guard(capacity: usize, guard: LevelGuardMode) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
            guard,
            last_level: None,
            record_count: 0,
            extended_length_count: 0,
            max_level: 0,
        }
    }

    /// Reset the builder while keeping its allocated heap capacity for zero-alloc reuse.
    pub fn clear(&mut self) {
        self.buf.clear();
        self.last_level = None;
        self.record_count = 0;
        self.extended_length_count = 0;
        self.max_level = 0;
    }

    #[inline]
    pub fn guard_mode(&self) -> LevelGuardMode {
        self.guard
    }

    #[inline]
    pub fn set_guard_mode(&mut self, mode: LevelGuardMode) {
        self.guard = mode;
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    #[inline]
    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    #[inline]
    pub const fn record_count(&self) -> usize {
        self.record_count
    }

    #[inline]
    pub const fn extended_length_count(&self) -> usize {
        self.extended_length_count
    }

    #[inline]
    pub const fn last_level(&self) -> Option<u16> {
        self.last_level
    }

    /// Record a byte offset checkpoint for subsequent range sealing.
    #[inline]
    pub fn checkpoint(&self) -> usize {
        self.buf.len()
    }

    /// Compute the deterministic SHA-256 digest of the entire stream built so far.
    pub fn sha256(&self) -> [u8; 32] {
        sha256_digest(&self.buf)
    }

    /// Compute a deterministic SHA-256 [`RecordSeal`] binding `canonical_model_bytes` to the
    /// entire raw wire stream built so far.
    pub fn seal_stream(&self, canonical_model_bytes: &[u8]) -> RecordSeal {
        RecordSeal::create(canonical_model_bytes, &self.buf)
    }

    /// Compute a deterministic SHA-256 [`RecordSeal`] over a specific byte range of the stream.
    pub fn seal_range(
        &self,
        range: Range<usize>,
        canonical_model_bytes: &[u8],
    ) -> Result<RecordSeal> {
        if range.start > range.end || range.end > self.buf.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "RecordSeal range {:?} out of bounds for stream length {}",
                range,
                self.buf.len()
            )));
        }
        Ok(RecordSeal::create(canonical_model_bytes, &self.buf[range]))
    }

    /// Compute a [`RecordSeal`] over all bytes emitted since `checkpoint`.
    pub fn seal_since(
        &self,
        checkpoint: usize,
        canonical_model_bytes: &[u8],
    ) -> Result<RecordSeal> {
        self.seal_range(checkpoint..self.buf.len(), canonical_model_bytes)
    }

    /// Summarize stream metrics and SHA-256 digest.
    pub fn summary(&self) -> RecordStreamSummary {
        RecordStreamSummary {
            record_count: self.record_count,
            total_bytes: self.buf.len(),
            max_level: self.max_level,
            extended_length_count: self.extended_length_count,
            sha256: self.sha256(),
        }
    }

    fn check_tag_and_level(&self, tag_id: u16, level: u16) -> Result<()> {
        if tag_id > MAX_TAG_ID {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWP 5.0 tag_id 0x{tag_id:X} exceeds 10-bit limit (0x{MAX_TAG_ID:X})"
            )));
        }
        if level > MAX_LEVEL {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWP 5.0 record level {level} exceeds 10-bit limit ({MAX_LEVEL})"
            )));
        }

        let illegal_jump = match self.last_level {
            None => level > 0,
            Some(prev) => level > prev.saturating_add(1),
        };

        if illegal_jump {
            match self.guard {
                LevelGuardMode::Strict => {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Illegal HWP 5.0 record level jump: prev={:?} -> next={level} (tag=0x{tag_id:02X}); level may increase by at most +1",
                        self.last_level
                    )));
                }
                LevelGuardMode::DebugOnly => {
                    debug_assert!(
                        false,
                        "Illegal HWP 5.0 record level jump: prev={:?} -> next={level} (tag=0x{tag_id:02X})",
                        self.last_level
                    );
                }
                LevelGuardMode::Disabled => {}
            }
        }
        Ok(())
    }

    #[inline]
    fn commit_record_stats(&mut self, level: u16, payload_len: usize) {
        self.last_level = Some(level);
        self.record_count += 1;
        if level > self.max_level {
            self.max_level = level;
        }
        if payload_len >= EXTENDED_SIZE_SENTINEL {
            self.extended_length_count += 1;
        }
    }

    /// Emit a record directly from a payload byte slice with zero intermediate allocation.
    pub fn raw_record(&mut self, tag_id: u16, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.check_tag_and_level(tag_id, level)?;
        let payload_len = payload.len();
        if payload_len > u32::MAX as usize {
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWP 5.0 record payload length {payload_len} exceeds u32::MAX"
            )));
        }
        let header = pack_record_header(tag_id, level, payload_len);
        self.buf.extend_from_slice(&header.to_le_bytes());
        if payload_len >= EXTENDED_SIZE_SENTINEL {
            self.buf
                .extend_from_slice(&(payload_len as u32).to_le_bytes());
        }
        self.buf.extend_from_slice(payload);
        self.commit_record_stats(level, payload_len);
        Ok(self)
    }

    /// Emit a [`RawRecord`] struct directly into the stream.
    pub fn push_raw_record_struct(&mut self, rec: &RawRecord) -> Result<&mut Self> {
        self.raw_record(rec.tag_id, rec.level, &rec.data)
    }

    /// Build a record payload in-place directly inside the stream buffer with zero extra heap
    /// allocation, automatically backpatching the 4-byte header (and inserting the 4-byte
    /// extended size field if `payload_len >= 0xFFF`).
    pub fn record<F>(&mut self, tag_id: u16, level: u16, build_payload: F) -> Result<&mut Self>
    where
        F: FnOnce(&mut RecordPayloadWriter<'_>),
    {
        self.check_tag_and_level(tag_id, level)?;
        let header_pos = self.buf.len();
        self.buf.extend_from_slice(&[0u8; 4]);
        let payload_start = self.buf.len();

        let mut pw = RecordPayloadWriter { buf: &mut self.buf };
        build_payload(&mut pw);

        let payload_end = self.buf.len();
        let payload_len = payload_end - payload_start;
        if payload_len > u32::MAX as usize {
            self.buf.truncate(header_pos);
            return Err(Hwp2xError::InvalidFormat(format!(
                "HWP 5.0 record payload length {payload_len} exceeds u32::MAX"
            )));
        }

        let header = pack_record_header(tag_id, level, payload_len);
        self.buf[header_pos..header_pos + 4].copy_from_slice(&header.to_le_bytes());

        if payload_len >= EXTENDED_SIZE_SENTINEL {
            // Shift payload right by 4 bytes in-place (zero secondary heap allocation).
            self.buf.resize(payload_end + 4, 0);
            self.buf
                .copy_within(payload_start..payload_end, payload_start + 4);
            self.buf[payload_start..payload_start + 4]
                .copy_from_slice(&(payload_len as u32).to_le_bytes());
        }

        self.commit_record_stats(level, payload_len);
        Ok(self)
    }

    /// Append a pre-framed raw HWP 5.0 record stream, validating framing and level transitions.
    pub fn append_framed_stream(&mut self, stream: &[u8]) -> Result<&mut Self> {
        let mut pos = 0usize;
        while pos < stream.len() {
            if pos + 4 > stream.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated HWP 5.0 record header at byte offset {pos}"
                )));
            }
            let hdr = u32::from_le_bytes([
                stream[pos],
                stream[pos + 1],
                stream[pos + 2],
                stream[pos + 3],
            ]);
            let (tag_id, level, mut size) = unpack_record_header(hdr);
            pos += 4;
            if size == EXTENDED_SIZE_SENTINEL {
                if pos + 4 > stream.len() {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Truncated HWP 5.0 extended length field at byte offset {pos}"
                    )));
                }
                size = u32::from_le_bytes([
                    stream[pos],
                    stream[pos + 1],
                    stream[pos + 2],
                    stream[pos + 3],
                ]) as usize;
                pos += 4;
            }
            let end = pos.checked_add(size).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("HWP 5.0 record length overflow at {pos}"))
            })?;
            if end > stream.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated HWP 5.0 record payload: need {size} bytes at {pos}, len {}",
                    stream.len()
                )));
            }
            self.raw_record(tag_id, level, &stream[pos..end])?;
            pos = end;
        }
        Ok(self)
    }

    // ── Fluent DocInfo Record Builders (0x10..=0x61) ─────────────────────────

    /// `HWPTAG_DOCUMENT_PROPERTIES` (`0x10`, level 0, 26 bytes).
    pub fn document_properties(&mut self, props: &DocProperties) -> Result<&mut Self> {
        self.raw_record(tags::DOCUMENT_PROPERTIES, 0, &props.to_hwp5_bytes())
    }

    /// `HWPTAG_ID_MAPPINGS` (`0x11`, level 0, 72 bytes = 18 × i32).
    pub fn id_mappings(&mut self, c: &IdMappingsCounts) -> Result<&mut Self> {
        self.record(tags::ID_MAPPINGS, 0, |w| {
            w.write_i32(c.bin_data as i32)
                .write_i32(c.hangul_fonts as i32)
                .write_i32(c.english_fonts as i32)
                .write_i32(c.hanja_fonts as i32)
                .write_i32(c.japanese_fonts as i32)
                .write_i32(c.other_fonts as i32)
                .write_i32(c.symbol_fonts as i32)
                .write_i32(c.user_fonts as i32)
                .write_i32(c.border_fills as i32)
                .write_i32(c.char_shapes as i32)
                .write_i32(c.tab_defs as i32)
                .write_i32(c.numberings as i32)
                .write_i32(c.bullets as i32)
                .write_i32(c.para_shapes as i32)
                .write_i32(c.styles as i32)
                .write_i32(c.memo_shapes as i32)
                .write_i32(c.track_change_authors as i32)
                .write_i32(c.track_changes as i32);
        })
    }

    /// `HWPTAG_BIN_DATA` (`0x12`, typically level 1).
    pub fn bin_data(&mut self, level: u16, item: &RichBinDataItem) -> Result<&mut Self> {
        if let Some(raw) = &item.raw_data {
            return self.raw_record(tags::BIN_DATA, level, raw);
        }
        self.record(tags::BIN_DATA, level, |w| {
            w.write_u16(item.encode_hwp5_attr());
            match item.data_type {
                BinDataType::Link => {
                    w.write_wstring(item.abs_path.as_deref().unwrap_or(""));
                    w.write_wstring(item.rel_path.as_deref().unwrap_or(""));
                }
                BinDataType::Embedding | BinDataType::Storage => {
                    let sid = if item.storage_id > 0 {
                        item.storage_id
                    } else {
                        item.id.max(1)
                    };
                    w.write_u16(sid);
                    if matches!(item.data_type, BinDataType::Embedding) {
                        w.write_wstring(&item.extension);
                    }
                }
            }
        })
    }

    /// `HWPTAG_FACE_NAME` (`0x13`, typically level 1).
    pub fn face_name(&mut self, level: u16, face: &FontFace) -> Result<&mut Self> {
        if let Some(raw) = &face.raw_data {
            return self.raw_record(tags::FACE_NAME, level, raw);
        }
        self.record(tags::FACE_NAME, level, |w| {
            let alt_name = face
                .subst_font
                .as_ref()
                .map(|s| s.face.as_str())
                .or(face.alternate.as_deref());
            let has_alt = alt_name.is_some_and(|s| !s.is_empty());
            let has_panose = face.panose.is_some();
            let has_default = face.default_name.as_deref().is_some_and(|s| !s.is_empty());

            let mut flags = 0u8;
            if has_alt {
                flags |= 0x80;
            }
            if has_panose {
                flags |= 0x40;
            }
            if has_default {
                flags |= 0x20;
            }
            w.write_u8(flags).write_wstring(&face.name);
            if has_alt {
                let alt_type = face
                    .subst_font
                    .as_ref()
                    .map(|s| s.font_type)
                    .or(face.alt_font_type)
                    .unwrap_or(face.font_type);
                w.write_u8(alt_type.to_hwp5())
                    .write_wstring(alt_name.unwrap_or(""));
            }
            if let Some(panose) = face.panose {
                w.write_bytes(&panose.to_bytes());
            }
            if has_default {
                w.write_wstring(face.default_name.as_deref().unwrap_or(""));
            }
        })
    }

    /// `HWPTAG_BORDER_FILL` (`0x14`, typically level 1) from [`RichBorderFill`].
    pub fn rich_border_fill(&mut self, level: u16, bf: &RichBorderFill) -> Result<&mut Self> {
        if let Some(raw) = &bf.raw_data {
            return self.raw_record(tags::BORDER_FILL, level, raw);
        }
        self.record(tags::BORDER_FILL, level, |w| {
            w.write_u16(bf.encode_hwp5_attr());
            write_rich_border_edge(w, &bf.left);
            write_rich_border_edge(w, &bf.right);
            write_rich_border_edge(w, &bf.top);
            write_rich_border_edge(w, &bf.bottom);
            write_rich_border_edge(w, &bf.diagonal_edge);
            encode_fill_brush(w.raw_mut(), &bf.fill);
        })
    }

    /// `HWPTAG_BORDER_FILL` (`0x14`, typically level 1) from canonical [`BorderFill`].
    pub fn border_fill(&mut self, level: u16, bf: &BorderFill) -> Result<&mut Self> {
        let rich = RichBorderFill::from(bf);
        self.rich_border_fill(level, &rich)
    }

    /// `HWPTAG_CHAR_SHAPE` (`0x15`, typically level 1, 74 bytes).
    pub fn char_shape(&mut self, level: u16, cs: &CharShape) -> Result<&mut Self> {
        if let Some(raw) = &cs.raw_data {
            return self.raw_record(tags::CHAR_SHAPE, level, raw);
        }
        self.record(tags::CHAR_SHAPE, level, |w| {
            for &fid in &cs.font_ids {
                w.write_u16(fid);
            }
            for i in 0..7 {
                let ratio = if cs.ratios[i] != 100 || cs.ratio_percent == 100 {
                    cs.ratios[i]
                } else {
                    cs.ratio_percent.min(250) as u8
                };
                w.write_u8(ratio);
            }
            for i in 0..7 {
                let spacing = if cs.spacings[i] != 0 || cs.spacing_percent == 0 {
                    cs.spacings[i]
                } else {
                    cs.spacing_percent.clamp(-50, 50) as i8
                };
                w.write_i8(spacing);
            }
            for &rs in &cs.rel_sizes {
                w.write_u8(rs);
            }
            for &co in &cs.char_offsets {
                w.write_i8(co);
            }
            w.write_hwp_unit(cs.base_size)
                .write_u32(cs.encode_hwp5_attr())
                .write_i8(cs.shadow_offset_x)
                .write_i8(cs.shadow_offset_y)
                .write_color_bgr(cs.text_color)
                .write_color_bgr(cs.underline_color);
            let shade = cs
                .shade_color
                .map(ColorRef::to_hwp_bgr)
                .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
            w.write_u32(shade)
                .write_color_bgr(cs.shadow_color)
                .write_u16(cs.border_fill_id.unwrap_or(0))
                .write_color_bgr(cs.strikeout_color);
        })
    }

    /// `HWPTAG_TAB_DEF` (`0x16`, typically level 1) from [`RichTabDef`].
    pub fn rich_tab_def(&mut self, level: u16, td: &RichTabDef) -> Result<&mut Self> {
        if let Some(raw) = &td.raw_data {
            return self.raw_record(tags::TAB_DEF, level, raw);
        }
        self.record(tags::TAB_DEF, level, |w| {
            let mut props = 0u32;
            if td.auto_tab_left {
                props |= 1 << 0;
            }
            if td.auto_tab_right {
                props |= 1 << 1;
            }
            w.write_u32(props).write_u32(td.stops.len() as u32);
            for s in &td.stops {
                let align_b = match s.align {
                    TabAlign::Left => 0u8,
                    TabAlign::Right => 1,
                    TabAlign::Center => 2,
                    TabAlign::Decimal => 3,
                };
                w.write_u32(s.position.raw().max(0) as u32)
                    .write_u8(align_b)
                    .write_u8(s.leader.to_hwp5())
                    .write_u16(0);
            }
        })
    }

    /// `HWPTAG_TAB_DEF` (`0x16`, typically level 1) from canonical [`TabDef`].
    pub fn tab_def(&mut self, level: u16, td: &TabDef) -> Result<&mut Self> {
        let rich = RichTabDef::from(td);
        self.rich_tab_def(level, &rich)
    }

    /// `HWPTAG_NUMBERING` (`0x17`, typically level 1) from [`RichNumberingDef`].
    pub fn rich_numbering(&mut self, level: u16, num: &RichNumberingDef) -> Result<&mut Self> {
        if let Some(raw) = &num.raw_data {
            return self.raw_record(tags::NUMBERING, level, raw);
        }
        self.record(tags::NUMBERING, level, |w| {
            for lvl in &num.levels[0..7] {
                write_numbering_level_header(w, lvl);
                w.write_wstring(&lvl.format_string);
            }
            w.write_u16(num.start);
            for lvl in &num.levels[0..7] {
                w.write_u32(lvl.start_number);
            }
            for lvl in &num.levels[7..10] {
                write_numbering_level_header(w, lvl);
                w.write_wstring(&lvl.format_string);
            }
            for lvl in &num.levels[7..10] {
                w.write_u32(lvl.start_number);
            }
        })
    }

    /// `HWPTAG_NUMBERING` (`0x17`, typically level 1) from canonical [`NumberingDef`].
    pub fn numbering(&mut self, level: u16, num: &NumberingDef) -> Result<&mut Self> {
        let rich = RichNumberingDef::from(num);
        self.rich_numbering(level, &rich)
    }

    /// `HWPTAG_BULLET` (`0x18`, typically level 1) from [`RichBulletDef`].
    pub fn rich_bullet(&mut self, level: u16, bul: &RichBulletDef) -> Result<&mut Self> {
        if let Some(raw) = &bul.raw_data {
            return self.raw_record(tags::BULLET, level, raw);
        }
        self.record(tags::BULLET, level, |w| {
            write_numbering_level_header(w, &bul.head);
            w.write_u16(bul.bullet_char as u16)
                .write_i32(if bul.use_image { 1 } else { 0 });
            if let Some(img) = &bul.image_fill {
                w.write_i8(img.brightness)
                    .write_i8(img.contrast)
                    .write_u8(img.effect.to_hwp5())
                    .write_u16(img.bin_data_id);
            } else {
                w.write_zeros(5);
            }
            w.write_u16(bul.check_bullet_char.map(|c| c as u16).unwrap_or(0));
        })
    }

    /// `HWPTAG_BULLET` (`0x18`, typically level 1) from canonical [`BulletDef`].
    pub fn bullet(&mut self, level: u16, bul: &BulletDef) -> Result<&mut Self> {
        let rich = RichBulletDef::from(bul);
        self.rich_bullet(level, &rich)
    }

    /// `HWPTAG_PARA_SHAPE` (`0x19`, typically level 1, 54 bytes).
    pub fn para_shape(&mut self, level: u16, ps: &ParaShape) -> Result<&mut Self> {
        if let Some(raw) = &ps.raw_data {
            return self.raw_record(tags::PARA_SHAPE, level, raw);
        }
        self.record(tags::PARA_SHAPE, level, |w| {
            let (attr1, attr2, attr3) = ps.encode_hwp5_attrs();
            w.write_u32(attr1)
                .write_i32(ps.margin_left.raw().saturating_mul(2))
                .write_i32(ps.margin_right.raw().saturating_mul(2))
                .write_i32(ps.indent.raw().saturating_mul(2))
                .write_i32(ps.space_before.raw().saturating_mul(2))
                .write_i32(ps.space_after.raw().saturating_mul(2))
                .write_i32(ps.line_spacing_value)
                .write_u16(ps.tab_def_id)
                .write_u16(ps.heading_id)
                .write_u16(ps.border_fill_id)
                .write_i16(ps.border_spacing.left.raw() as i16)
                .write_i16(ps.border_spacing.right.raw() as i16)
                .write_i16(ps.border_spacing.top.raw() as i16)
                .write_i16(ps.border_spacing.bottom.raw() as i16)
                .write_u32(attr2)
                .write_u32(attr3)
                .write_i32(ps.line_spacing_value);
        })
    }

    /// `HWPTAG_STYLE` (`0x1A`, typically level 1) from [`RichStyleDef`].
    pub fn rich_style(&mut self, level: u16, st: &RichStyleDef) -> Result<&mut Self> {
        if let Some(raw) = &st.raw_data {
            return self.raw_record(tags::STYLE, level, raw);
        }
        self.record(tags::STYLE, level, |w| {
            w.write_wstring(&st.local_name)
                .write_wstring(&st.english_name)
                .write_u8(st.kind as u8)
                .write_u8(st.next_style_id)
                .write_i16(st.lang_id)
                .write_u16(st.para_shape_id)
                .write_u16(st.char_shape_id)
                .write_u16(u16::from(st.lock_form));
        })
    }

    /// `HWPTAG_STYLE` (`0x1A`, typically level 1) from canonical [`StyleDef`].
    pub fn style(&mut self, level: u16, st: &StyleDef) -> Result<&mut Self> {
        let rich = RichStyleDef::from(st);
        self.rich_style(level, &rich)
    }

    /// `HWPTAG_DOC_DATA` (`0x1B`).
    pub fn doc_data(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::DOC_DATA, level, payload)
    }

    /// `HWPTAG_DISTRIBUTE_DOC_DATA` (`0x1C`, 256-byte distribution seed).
    pub fn distribute_doc_data(&mut self, level: u16, seed_256: &[u8; 256]) -> Result<&mut Self> {
        self.raw_record(tags::DISTRIBUTE_DOC_DATA, level, seed_256)
    }

    /// `HWPTAG_COMPATIBLE_DOCUMENT` (`0x1E`) + optional `HWPTAG_LAYOUT_COMPATIBILITY` (`0x1F`).
    pub fn compatible_document(
        &mut self,
        level: u16,
        compat: &CompatibleDocument,
    ) -> Result<&mut Self> {
        if let Some(raw) = &compat.raw_data {
            self.raw_record(tags::COMPATIBLE_DOCUMENT, level, raw)?;
        } else {
            self.record(tags::COMPATIBLE_DOCUMENT, level, |w| {
                w.write_u32(compat.target_program.to_hwp5());
            })?;
        }
        if let Some(lc) = compat.layout_compatibility {
            self.layout_compatibility(level + 1, &lc)?;
        }
        Ok(self)
    }

    /// `HWPTAG_LAYOUT_COMPATIBILITY` (`0x1F`, 20 bytes).
    pub fn layout_compatibility(
        &mut self,
        level: u16,
        compat: &LayoutCompatibility,
    ) -> Result<&mut Self> {
        self.raw_record(tags::LAYOUT_COMPATIBILITY, level, &compat.to_bytes())
    }

    /// `HWPTAG_TRACKCHANGE_CONFIG` (`0x20`).
    pub fn track_change_config(
        &mut self,
        level: u16,
        cfg: &TrackChangeConfig,
    ) -> Result<&mut Self> {
        if let Some(raw) = &cfg.raw_data {
            return self.raw_record(tags::TRACKCHANGE_CONFIG, level, raw);
        }
        self.record(tags::TRACKCHANGE_CONFIG, level, |w| {
            w.write_u32(cfg.flags).write_u32(cfg.view_mode as u32);
        })
    }

    /// `HWPTAG_MEMO_SHAPE` (`0x5C`, typically level 1).
    pub fn memo_shape(&mut self, level: u16, ms: &MemoShape) -> Result<&mut Self> {
        if let Some(raw) = &ms.raw_data {
            return self.raw_record(tags::MEMO_SHAPE, level, raw);
        }
        self.record(tags::MEMO_SHAPE, level, |w| {
            w.write_u32(ms.width.raw().max(0) as u32)
                .write_u8(ms.line_type.to_hwp5())
                .write_u8(BorderLineStyle::width_to_hwp5_index(ms.line_width))
                .write_color_bgr(ms.line_color)
                .write_color_bgr(ms.fill_color)
                .write_color_bgr(ms.active_color)
                .write_u32(ms.memo_type);
        })
    }

    /// `HWPTAG_FORBIDDEN_CHAR` (`0x5E`).
    pub fn forbidden_char(&mut self, level: u16, fc: &ForbiddenChar) -> Result<&mut Self> {
        if let Some(raw) = &fc.raw_data {
            return self.raw_record(tags::FORBIDDEN_CHAR, level, raw);
        }
        self.record(tags::FORBIDDEN_CHAR, level, |w| {
            w.write_wstring(&fc.leading_forbidden)
                .write_wstring(&fc.following_forbidden);
        })
    }

    /// `HWPTAG_TRACK_CHANGE` (`0x60`).
    pub fn track_change(&mut self, level: u16, tc: &TrackChange) -> Result<&mut Self> {
        if let Some(raw) = &tc.raw_data {
            return self.raw_record(tags::TRACK_CHANGE, level, raw);
        }
        self.record(tags::TRACK_CHANGE, level, |w| {
            let kind_val = match tc.kind {
                TrackChangeKind::Insert => 0u32,
                TrackChangeKind::Delete => 1,
                TrackChangeKind::Format => 2,
            };
            w.write_u32(tc.id)
                .write_u32(kind_val)
                .write_wstring(&tc.date)
                .write_u32(tc.author_id)
                .write_u32(u32::from(tc.hide))
                .write_u16(tc.char_shape_id.unwrap_or(0xFFFF))
                .write_u16(tc.para_shape_id.unwrap_or(0xFFFF));
        })
    }

    /// `HWPTAG_TRACK_CHANGE_AUTHOR` (`0x61`).
    pub fn track_change_author(
        &mut self,
        level: u16,
        author: &TrackChangeAuthor,
    ) -> Result<&mut Self> {
        if let Some(raw) = &author.raw_data {
            return self.raw_record(tags::TRACK_CHANGE_AUTHOR, level, raw);
        }
        self.record(tags::TRACK_CHANGE_AUTHOR, level, |w| {
            let color = author
                .color
                .map(ColorRef::to_hwp_bgr)
                .unwrap_or(ColorRef::TRANSPARENT_SENTINEL);
            w.write_u32(author.id)
                .write_wstring(&author.name)
                .write_u32(u32::from(author.mark))
                .write_u32(color);
        })
    }

    // ── Fluent BodyText / Section Record Builders (0x42..=0x63) ──────────────

    /// `HWPTAG_PARA_HEADER` (`0x42`, 22 bytes or 24 bytes with track-change merge field).
    pub fn para_header(&mut self, level: u16, spec: &ParaHeaderSpec) -> Result<&mut Self> {
        self.record(tags::PARA_HEADER, level, |w| {
            let nchars = ParagraphExt::encode_char_count(spec.char_count, spec.is_last_in_scope);
            w.write_u32(nchars)
                .write_u32(spec.control_mask)
                .write_u16(spec.para_shape_id)
                .write_u8(spec.style_id)
                .write_u8(spec.column_break_mask)
                .write_u16(spec.char_shape_count)
                .write_u16(spec.range_tag_count)
                .write_u16(spec.line_align_count)
                .write_u32(spec.instance_id);
            if spec.is_merged_by_track != 0 {
                w.write_u16(spec.is_merged_by_track);
            }
        })
    }

    /// `HWPTAG_PARA_TEXT` (`0x43`) from raw UTF-16LE code units.
    pub fn para_text_utf16(&mut self, level: u16, units: &[u16]) -> Result<&mut Self> {
        self.record(tags::PARA_TEXT, level, |w| {
            w.write_utf16_units(units);
        })
    }

    /// `HWPTAG_PARA_TEXT` (`0x43`) from a UTF-8 string, appending the canonical trailing `0x000D`
    /// paragraph break code unit.
    pub fn para_text_str(&mut self, level: u16, text: &str) -> Result<&mut Self> {
        self.record(tags::PARA_TEXT, level, |w| {
            for u in text.encode_utf16() {
                w.write_u16(u);
            }
            w.write_u16(CTRL_CHAR_PARA_BREAK);
        })
    }

    /// `HWPTAG_PARA_CHAR_SHAPE` (`0x44`, 8 bytes per `(char_pos, char_shape_id)` pair).
    pub fn para_char_shape(&mut self, level: u16, runs: &[(u32, u32)]) -> Result<&mut Self> {
        self.record(tags::PARA_CHAR_SHAPE, level, |w| {
            for &(pos, shape_id) in runs {
                w.write_u32(pos).write_u32(shape_id);
            }
        })
    }

    /// `HWPTAG_PARA_LINE_SEG` (`0x45`, 36 bytes per [`LineSeg`]).
    pub fn para_line_seg(&mut self, level: u16, segs: &[LineSeg]) -> Result<&mut Self> {
        self.record(tags::PARA_LINE_SEG, level, |w| {
            for seg in segs {
                w.write_u32(seg.text_start_pos)
                    .write_hwp_unit(seg.vpos)
                    .write_hwp_unit(seg.line_height)
                    .write_hwp_unit(seg.text_height)
                    .write_hwp_unit(seg.baseline_distance)
                    .write_hwp_unit(seg.line_spacing)
                    .write_hwp_unit(seg.column_start_x)
                    .write_hwp_unit(seg.segment_width)
                    .write_u32(seg.flags);
            }
        })
    }

    /// `HWPTAG_PARA_RANGE_TAG` (`0x46`, 12 bytes per [`RangeTag`]).
    pub fn para_range_tag(&mut self, level: u16, range_tags: &[RangeTag]) -> Result<&mut Self> {
        self.record(tags::PARA_RANGE_TAG, level, |w| {
            for rt in range_tags {
                w.write_bytes(&rt.to_hwp5_bytes());
            }
        })
    }

    /// `HWPTAG_CTRL_HEADER` (`0x47`), writing the wire-reversed 4-byte `ctrl_id` followed by `body`.
    pub fn ctrl_header<F>(&mut self, level: u16, ctrl_id: [u8; 4], body: F) -> Result<&mut Self>
    where
        F: FnOnce(&mut RecordPayloadWriter<'_>),
    {
        self.record(tags::CTRL_HEADER, level, |w| {
            w.write_ctrl_id(ctrl_id);
            body(w);
        })
    }

    /// `HWPTAG_LIST_HEADER` (`0x48`): `para_count` (`u16`) + `attr` (`u32`) + optional `extra`.
    pub fn list_header<F>(
        &mut self,
        level: u16,
        para_count: u16,
        attr: u32,
        extra: F,
    ) -> Result<&mut Self>
    where
        F: FnOnce(&mut RecordPayloadWriter<'_>),
    {
        self.record(tags::LIST_HEADER, level, |w| {
            w.write_u16(para_count).write_u32(attr);
            extra(w);
        })
    }

    /// `HWPTAG_PAGE_DEF` (`0x49`, 40 bytes).
    pub fn page_def(&mut self, level: u16, page: &RichPageDef) -> Result<&mut Self> {
        self.raw_record(tags::PAGE_DEF, level, &page.to_hwp5_bytes())
    }

    /// `HWPTAG_FOOTNOTE_SHAPE` (`0x4A`, 28/30 bytes).
    pub fn footnote_shape(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::FOOTNOTE_SHAPE, level, payload)
    }

    /// `HWPTAG_PAGE_BORDER_FILL` (`0x4B`, 14 bytes).
    pub fn page_border_fill(
        &mut self,
        level: u16,
        attr: u32,
        offsets_lrtb: [u16; 4],
        border_fill_id: u16,
    ) -> Result<&mut Self> {
        self.record(tags::PAGE_BORDER_FILL, level, |w| {
            w.write_u32(attr)
                .write_u16(offsets_lrtb[0])
                .write_u16(offsets_lrtb[1])
                .write_u16(offsets_lrtb[2])
                .write_u16(offsets_lrtb[3])
                .write_u16(border_fill_id);
        })
    }

    /// `HWPTAG_SHAPE_COMPONENT` (`0x4C`).
    pub fn shape_component<F>(&mut self, level: u16, body: F) -> Result<&mut Self>
    where
        F: FnOnce(&mut RecordPayloadWriter<'_>),
    {
        self.record(tags::SHAPE_COMPONENT, level, body)
    }

    /// `HWPTAG_TABLE` (`0x4D`).
    #[allow(clippy::too_many_arguments)]
    pub fn table_record(
        &mut self,
        level: u16,
        flags: u32,
        rows: u16,
        cols: u16,
        cell_spacing: u16,
        inner_margins_lrtb: [u16; 4],
        row_sizes: &[u16],
        border_fill_id: u16,
    ) -> Result<&mut Self> {
        self.record(tags::TABLE, level, |w| {
            w.write_u32(flags)
                .write_u16(rows)
                .write_u16(cols)
                .write_u16(cell_spacing)
                .write_u16(inner_margins_lrtb[0])
                .write_u16(inner_margins_lrtb[1])
                .write_u16(inner_margins_lrtb[2])
                .write_u16(inner_margins_lrtb[3]);
            for &rs in row_sizes {
                w.write_u16(rs);
            }
            w.write_u16(border_fill_id);
        })
    }

    /// `HWPTAG_SHAPE_COMPONENT_LINE` (`0x4E`).
    pub fn shape_component_line(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_LINE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_RECTANGLE` (`0x4F`).
    pub fn shape_component_rectangle(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_RECTANGLE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_ELLIPSE` (`0x50`).
    pub fn shape_component_ellipse(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_ELLIPSE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_ARC` (`0x51`).
    pub fn shape_component_arc(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_ARC, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_POLYGON` (`0x52`).
    pub fn shape_component_polygon(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_POLYGON, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_CURVE` (`0x53`).
    pub fn shape_component_curve(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_CURVE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_OLE` (`0x54`).
    pub fn shape_component_ole(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_OLE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_PICTURE` (`0x55`).
    pub fn shape_component_picture(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_PICTURE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_CONTAINER` (`0x56`).
    pub fn shape_component_container(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_CONTAINER, level, payload)
    }

    /// `HWPTAG_CTRL_DATA` (`0x57`).
    pub fn ctrl_data(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::CTRL_DATA, level, payload)
    }

    /// `HWPTAG_EQEDIT` (`0x58`).
    #[allow(clippy::too_many_arguments)]
    pub fn eqedit(
        &mut self,
        level: u16,
        flags: u32,
        script: &str,
        base_size: HwpUnit,
        color: ColorRef,
        baseline: i16,
        version: &str,
        font_name: &str,
    ) -> Result<&mut Self> {
        self.record(tags::EQEDIT, level, |w| {
            w.write_u32(flags)
                .write_wstring(script)
                .write_hwp_unit(base_size)
                .write_color_bgr(color)
                .write_i16(baseline)
                .write_wstring(version)
                .write_wstring(font_name);
        })
    }

    /// `HWPTAG_LINE_NUMBER_SHAPE` (`0x59`).
    pub fn line_number_shape(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::LINE_NUMBER_SHAPE, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_TEXTART` (`0x5A`).
    pub fn shape_component_textart(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_TEXTART, level, payload)
    }

    /// `HWPTAG_FORM_OBJECT` (`0x5B`).
    pub fn form_object(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::FORM_OBJECT, level, payload)
    }

    /// `HWPTAG_MEMO_LIST` (`0x5D`).
    pub fn memo_list(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::MEMO_LIST, level, payload)
    }

    /// `HWPTAG_CHART_DATA` (`0x5F`).
    pub fn chart_data(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::CHART_DATA, level, payload)
    }

    /// `HWPTAG_VIDEO_DATA` (`0x62`).
    pub fn video_data(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::VIDEO_DATA, level, payload)
    }

    /// `HWPTAG_SHAPE_COMPONENT_UNKNOWN` (`0x63`).
    pub fn shape_component_unknown(&mut self, level: u16, payload: &[u8]) -> Result<&mut Self> {
        self.raw_record(tags::SHAPE_COMPONENT_UNKNOWN, level, payload)
    }
}

/// Strictly validate an arbitrary raw HWP 5.0 record stream: framing, extended lengths,
/// non-truncation, and legal `level` nesting (`next_level <= prev_level + 1`).
pub fn validate_hwp5_record_stream(bytes: &[u8]) -> Result<RecordStreamSummary> {
    let mut pos = 0usize;
    let mut last_level: Option<u16> = None;
    let mut record_count = 0usize;
    let mut extended_length_count = 0usize;
    let mut max_level = 0u16;

    while pos < bytes.len() {
        if pos + 4 > bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated HWP 5.0 record header at byte offset {pos}"
            )));
        }
        let header =
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        let (tag_id, level, mut size) = unpack_record_header(header);
        pos += 4;

        let illegal = match last_level {
            None => level > 0,
            Some(prev) => level > prev.saturating_add(1),
        };
        if illegal {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Illegal HWP 5.0 record level transition at record #{record_count} (tag=0x{tag_id:02X}): prev={last_level:?} -> next={level}"
            )));
        }

        if size == EXTENDED_SIZE_SENTINEL {
            if pos + 4 > bytes.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Truncated extended-length field at record #{record_count}"
                )));
            }
            size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
            pos += 4;
            extended_length_count += 1;
        }

        let end = pos.checked_add(size).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!(
                "Record #{record_count} size {size} overflows offset {pos}"
            ))
        })?;
        if end > bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Truncated record #{record_count} (tag=0x{tag_id:02X}): need {size} bytes, only {} remaining",
                bytes.len() - pos
            )));
        }

        pos = end;
        last_level = Some(level);
        record_count += 1;
        if level > max_level {
            max_level = level;
        }
    }

    Ok(RecordStreamSummary {
        record_count,
        total_bytes: bytes.len(),
        max_level,
        extended_length_count,
        sha256: sha256_digest(bytes),
    })
}

fn write_rich_border_edge(w: &mut RecordPayloadWriter<'_>, edge: &RichBorderEdge) {
    w.write_u8(edge.style.to_hwp5())
        .write_u8(BorderLineStyle::width_to_hwp5_index(edge.width))
        .write_color_bgr(edge.color);
}

fn write_numbering_level_header(w: &mut RecordPayloadWriter<'_>, lvl: &NumberingLevel) {
    let mut attr = u32::from(lvl.align as u8 & 0x03);
    if lvl.use_inst_width {
        attr |= 1 << 2;
    }
    if lvl.auto_indent {
        attr |= 1 << 3;
    }
    if matches!(lvl.text_offset_type, TextOffsetType::HwpUnit) {
        attr |= 1 << 4;
    }
    attr |= u32::from(lvl.num_format.to_hwp5() & 0x0F) << 5;
    w.write_u32(attr)
        .write_i16(
            lvl.width_adjust
                .raw()
                .clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        )
        .write_i16(
            lvl.text_distance
                .raw()
                .clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        )
        .write_u32(lvl.char_shape_id);
}

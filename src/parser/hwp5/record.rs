use crate::error::{Hwp2xError, Result};
use crate::model::{Alignment, HeadingKind, LineSpacingKind, UnderlineKind};
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use std::io::{Read, Write};

/// Standard HWP 5.0 record tag IDs (HWPTAG_BEGIN = 0x10 = 16).
pub mod tags {
    // ── DocInfo tags (0x10..=0x29, plus extended DocInfo 0x5C..=0x61) ───────
    pub const DOCUMENT_PROPERTIES: u16 = 16; // 0x10
    pub const ID_MAPPINGS: u16 = 17; // 0x11
    pub const BIN_DATA: u16 = 18; // 0x12
    pub const FACE_NAME: u16 = 19; // 0x13
    pub const BORDER_FILL: u16 = 20; // 0x14
    pub const CHAR_SHAPE: u16 = 21; // 0x15
    pub const TAB_DEF: u16 = 22; // 0x16
    pub const NUMBERING: u16 = 23; // 0x17
    pub const BULLET: u16 = 24; // 0x18
    pub const PARA_SHAPE: u16 = 25; // 0x19
    pub const STYLE: u16 = 26; // 0x1A
    pub const DOC_DATA: u16 = 27; // 0x1B
    pub const DISTRIBUTE_DOC_DATA: u16 = 28; // 0x1C
    pub const RESERVED_DOC_INFO_1D: u16 = 29; // 0x1D
    pub const COMPATIBLE_DOCUMENT: u16 = 30; // 0x1E
    pub const LAYOUT_COMPATIBILITY: u16 = 31; // 0x1F
    pub const TRACKCHANGE: u16 = 32; // 0x20
    pub const DOC_INFO_EXT_21: u16 = 33; // 0x21
    pub const DOC_INFO_EXT_22: u16 = 34; // 0x22
    pub const DOC_INFO_EXT_23: u16 = 35; // 0x23
    pub const DOC_INFO_EXT_24: u16 = 36; // 0x24
    pub const DOC_INFO_EXT_25: u16 = 37; // 0x25
    pub const DOC_INFO_EXT_26: u16 = 38; // 0x26
    pub const DOC_INFO_EXT_27: u16 = 39; // 0x27
    pub const DOC_INFO_EXT_28: u16 = 40; // 0x28
    pub const DOC_INFO_EXT_29: u16 = 41; // 0x29

    // Extended DocInfo tables (HWPTAG_BEGIN + 76..=81)
    pub const MEMO_SHAPE: u16 = 92; // 0x5C
    pub const FORBIDDEN_CHAR: u16 = 94; // 0x5E
    pub const TRACK_CHANGE: u16 = 96; // 0x60
    pub const TRACK_CHANGE_AUTHOR: u16 = 97; // 0x61

    // ── BodyText / Section tags (0x42..=0x6F) ───────────────────────────────
    pub const PARA_HEADER: u16 = 66; // 0x42
    pub const PARA_TEXT: u16 = 67; // 0x43
    pub const PARA_CHAR_SHAPE: u16 = 68; // 0x44
    pub const PARA_LINE_SEG: u16 = 69; // 0x45
    pub const PARA_RANGE_TAG: u16 = 70; // 0x46
    pub const CTRL_HEADER: u16 = 71; // 0x47
    pub const LIST_HEADER: u16 = 72; // 0x48
    pub const PAGE_DEF: u16 = 73; // 0x49
    pub const FOOTNOTE_SHAPE: u16 = 74; // 0x4A
    pub const PAGE_BORDER_FILL: u16 = 75; // 0x4B
    pub const SHAPE_COMPONENT: u16 = 76; // 0x4C
    pub const TABLE: u16 = 77; // 0x4D
    pub const SHAPE_COMPONENT_LINE: u16 = 78; // 0x4E
    pub const SHAPE_COMPONENT_RECTANGLE: u16 = 79; // 0x4F
    pub const SHAPE_COMPONENT_ELLIPSE: u16 = 80; // 0x50
    pub const SHAPE_COMPONENT_ARC: u16 = 81; // 0x51
    pub const SHAPE_COMPONENT_POLYGON: u16 = 82; // 0x52
    pub const SHAPE_COMPONENT_CURVE: u16 = 83; // 0x53
    pub const SHAPE_COMPONENT_OLE: u16 = 84; // 0x54
    pub const SHAPE_COMPONENT_PICTURE: u16 = 85; // 0x55
    pub const SHAPE_COMPONENT_CONTAINER: u16 = 86; // 0x56 (P0 fix: was wrongly EQEDIT!)
    pub const CTRL_DATA: u16 = 87; // 0x57 (P0 fix: was wrongly 88!)
    pub const EQEDIT: u16 = 88; // 0x58 (P0 fix: was wrongly 86!)
    pub const RESERVED_89: u16 = 89; // 0x59
    pub const SHAPE_COMPONENT_TEXTART: u16 = 90; // 0x5A
    pub const FORM_OBJECT: u16 = 91; // 0x5B
    pub const MEMO_LIST: u16 = 93; // 0x5D
    pub const CHART_DATA: u16 = 95; // 0x5F
    pub const VIDEO_DATA: u16 = 98; // 0x62
    pub const SHAPE_COMPONENT_UNKNOWN: u16 = 99; // 0x63
    pub const LINE_NUMBER_SHAPE: u16 = 100; // 0x64
    pub const BODY_EXT_65: u16 = 101; // 0x65
    pub const BODY_EXT_66: u16 = 102; // 0x66
    pub const BODY_EXT_67: u16 = 103; // 0x67
    pub const BODY_EXT_68: u16 = 104; // 0x68
    pub const BODY_EXT_69: u16 = 105; // 0x69
    pub const BODY_EXT_6A: u16 = 106; // 0x6A
    pub const BODY_EXT_6B: u16 = 107; // 0x6B
    pub const BODY_EXT_6C: u16 = 108; // 0x6C
    pub const BODY_EXT_6D: u16 = 109; // 0x6D
    pub const BODY_EXT_6E: u16 = 110; // 0x6E
    pub const BODY_EXT_6F: u16 = 111; // 0x6F
}

/// Unpack a 32-bit HWP 5.0 record header into `(tag_id, level, size_field)`.
#[inline(always)]
pub const fn unpack_record_header(header: u32) -> (u16, u16, usize) {
    let tag_id = (header & 0x3FF) as u16;
    let level = ((header >> 10) & 0x3FF) as u16;
    let size = ((header >> 20) & 0xFFF) as usize;
    (tag_id, level, size)
}

/// Pack `(tag_id, level, payload_len)` into a 32-bit HWP 5.0 record header.
#[inline(always)]
pub const fn pack_record_header(tag_id: u16, level: u16, size: usize) -> u32 {
    let size_field: u32 = if size >= 0xFFF { 0xFFF } else { size as u32 };
    ((tag_id as u32) & 0x3FF) | (((level as u32) & 0x3FF) << 10) | (size_field << 20)
}

/// Zero-copy borrowed view of an HWP 5.0 tagged record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordRef<'a> {
    pub tag_id: u16,
    pub level: u16,
    pub data: &'a [u8],
}

/// Zero-copy streaming iterator over an uncompressed HWP 5.0 record stream.
///
/// Performs zero per-record heap allocations and leniently clamps truncated
/// trailing records without panicking or overflowing offsets.
#[derive(Debug, Clone)]
pub struct RecordCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> RecordCursor<'a> {
    #[inline(always)]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    #[inline(always)]
    pub const fn position(&self) -> usize {
        self.pos
    }

    #[inline(always)]
    pub fn remaining(&self) -> &'a [u8] {
        &self.bytes[self.pos.min(self.bytes.len())..]
    }

    /// Peek at the next record without advancing the cursor.
    #[inline]
    pub fn peek(&self) -> Option<RecordRef<'a>> {
        let mut clone = self.clone();
        clone.next()
    }
}

impl<'a> Iterator for RecordCursor<'a> {
    type Item = RecordRef<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let len = self.bytes.len();
        if self.pos.saturating_add(4) > len {
            self.pos = len;
            return None;
        }
        let header = u32::from_le_bytes([
            self.bytes[self.pos],
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
        ]);
        self.pos += 4;
        let (tag_id, level, mut size) = unpack_record_header(header);
        if size == 0xFFF {
            if self.pos.saturating_add(4) > len {
                // Lenient recovery on truncated extended size header.
                self.pos = len;
                return None;
            }
            size = u32::from_le_bytes([
                self.bytes[self.pos],
                self.bytes[self.pos + 1],
                self.bytes[self.pos + 2],
                self.bytes[self.pos + 3],
            ]) as usize;
            self.pos += 4;
        }
        let end = self.pos.saturating_add(size).min(len);
        let data = &self.bytes[self.pos..end];
        self.pos = end;
        Some(RecordRef {
            tag_id,
            level,
            data,
        })
    }
}

/// Bit-packed HWP 5.0 `CHAR_SHAPE` attributes (`u32` at offset 46).
///
/// Layout per public Hancom HWP 5.0 specification:
/// - bit 0: italic
/// - bit 1: bold
/// - bits 2..=3: underline kind (0=None, 1=Bottom, 2=Center, 3=Top)
/// - bits 8..=10: outline kind (non-zero = enabled)
/// - bits 11..=12: shadow kind (non-zero = enabled)
/// - bit 13: emboss
/// - bit 14: engrave
/// - bit 15: superscript
/// - bit 16: subscript
/// - bits 18..=20: strikeout kind (non-zero = enabled)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CharShapeAttrBits(pub u32);

impl CharShapeAttrBits {
    #[inline(always)]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub const fn italic(self) -> bool {
        (self.0 & (1 << 0)) != 0
    }

    #[inline(always)]
    pub const fn with_italic(self, v: bool) -> Self {
        Self((self.0 & !(1 << 0)) | (v as u32))
    }

    #[inline(always)]
    pub fn set_italic(&mut self, v: bool) {
        *self = self.with_italic(v);
    }

    #[inline(always)]
    pub const fn bold(self) -> bool {
        (self.0 & (1 << 1)) != 0
    }

    #[inline(always)]
    pub const fn with_bold(self, v: bool) -> Self {
        Self((self.0 & !(1 << 1)) | ((v as u32) << 1))
    }

    #[inline(always)]
    pub fn set_bold(&mut self, v: bool) {
        *self = self.with_bold(v);
    }

    #[inline(always)]
    pub const fn underline(self) -> UnderlineKind {
        match (self.0 >> 2) & 0x03 {
            1 => UnderlineKind::Bottom,
            // Per Hancom HWP 5.0 erratum: Center underline requires valid line shape (0..=12),
            // rejecting inactive 3D placeholder shapes (13 / 15) in bits 4..=7.
            2 => {
                if ((self.0 >> 4) & 0x0F) <= 12 {
                    UnderlineKind::Center
                } else {
                    UnderlineKind::None
                }
            }
            3 => UnderlineKind::Top,
            _ => UnderlineKind::None,
        }
    }

    #[inline(always)]
    pub const fn with_underline(self, kind: UnderlineKind) -> Self {
        let (pos_bits, shape_bits): (u32, u32) = match kind {
            UnderlineKind::None => (0, 0),
            UnderlineKind::Bottom => (1, 1),
            UnderlineKind::Center => (2, 1),
            UnderlineKind::Top => (3, 1),
        };
        Self((self.0 & !(0x03 << 2) & !(0x0F << 4)) | (pos_bits << 2) | (shape_bits << 4))
    }

    #[inline(always)]
    pub fn set_underline(&mut self, kind: UnderlineKind) {
        *self = self.with_underline(kind);
    }

    #[inline(always)]
    pub const fn outline(self) -> bool {
        ((self.0 >> 8) & 0x07) != 0
    }

    #[inline(always)]
    pub const fn with_outline(self, v: bool) -> Self {
        Self((self.0 & !(0x07 << 8)) | ((v as u32) << 8))
    }

    #[inline(always)]
    pub fn set_outline(&mut self, v: bool) {
        *self = self.with_outline(v);
    }

    #[inline(always)]
    pub const fn shadow(self) -> bool {
        ((self.0 >> 11) & 0x03) != 0
    }

    #[inline(always)]
    pub const fn with_shadow(self, v: bool) -> Self {
        Self((self.0 & !(0x03 << 11)) | ((v as u32) << 11))
    }

    #[inline(always)]
    pub fn set_shadow(&mut self, v: bool) {
        *self = self.with_shadow(v);
    }

    #[inline(always)]
    pub const fn emboss(self) -> bool {
        (self.0 & (1 << 13)) != 0
    }

    #[inline(always)]
    pub const fn with_emboss(self, v: bool) -> Self {
        Self((self.0 & !(1 << 13)) | ((v as u32) << 13))
    }

    #[inline(always)]
    pub fn set_emboss(&mut self, v: bool) {
        *self = self.with_emboss(v);
    }

    #[inline(always)]
    pub const fn engrave(self) -> bool {
        (self.0 & (1 << 14)) != 0
    }

    #[inline(always)]
    pub const fn with_engrave(self, v: bool) -> Self {
        Self((self.0 & !(1 << 14)) | ((v as u32) << 14))
    }

    #[inline(always)]
    pub fn set_engrave(&mut self, v: bool) {
        *self = self.with_engrave(v);
    }

    #[inline(always)]
    pub const fn superscript(self) -> bool {
        (self.0 & (1 << 15)) != 0
    }

    #[inline(always)]
    pub const fn with_superscript(self, v: bool) -> Self {
        Self((self.0 & !(1 << 15)) | ((v as u32) << 15))
    }

    #[inline(always)]
    pub fn set_superscript(&mut self, v: bool) {
        *self = self.with_superscript(v);
    }

    #[inline(always)]
    pub const fn subscript(self) -> bool {
        (self.0 & (1 << 16)) != 0
    }

    #[inline(always)]
    pub const fn with_subscript(self, v: bool) -> Self {
        Self((self.0 & !(1 << 16)) | ((v as u32) << 16))
    }

    #[inline(always)]
    pub fn set_subscript(&mut self, v: bool) {
        *self = self.with_subscript(v);
    }

    /// Raw 4-bit strikeout line shape (bits 26..=29). Real line styles are `0..=12`;
    /// Hancom uses `13` / `15` (`3D` placeholder) on non-struck-out text.
    #[inline(always)]
    pub const fn strikeout_shape(self) -> u8 {
        ((self.0 >> 26) & 0x0F) as u8
    }

    /// Fail-closed strikeout check per Hancom HWP 5.0 spec erratum:
    /// active iff `bits 18..=20 != 0 && shape(bits 26..=29) <= 12`.
    #[inline(always)]
    pub const fn strikeout(self) -> bool {
        ((self.0 >> 18) & 0x07) != 0 && ((self.0 >> 26) & 0x0F) <= 12
    }

    #[inline(always)]
    pub const fn with_strikeout(self, v: bool) -> Self {
        let cleared = self.0 & !(0x07 << 18) & !(0x0F << 26);
        let flag = v as u32;
        Self(cleared | (flag << 18) | (flag << 26))
    }

    #[inline(always)]
    pub fn set_strikeout(&mut self, v: bool) {
        *self = self.with_strikeout(v);
    }
}

/// Bit-packed HWP 5.0 `PARA_SHAPE` attribute word 1 (`u32` at offset 0).
///
/// Layout per public Hancom HWP 5.0 specification:
/// - bits 0..=1: legacy line spacing kind
/// - bits 2..=4: horizontal alignment
/// - bit 16: keep with next paragraph
/// - bit 17: keep lines together
/// - bit 18: page break before
/// - bits 23..=24: heading kind (0=None, 1=Outline, 2=Number, 3=Bullet)
/// - bits 25..=27: heading level (0..=7)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParaShapeAttrBits(pub u32);

impl ParaShapeAttrBits {
    #[inline(always)]
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    #[inline(always)]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[inline(always)]
    pub const fn legacy_line_spacing_kind(self) -> LineSpacingKind {
        match self.0 & 0x03 {
            1 => LineSpacingKind::Fixed,
            2 => LineSpacingKind::BetweenLines,
            3 => LineSpacingKind::AtLeast,
            _ => LineSpacingKind::Percent,
        }
    }

    #[inline(always)]
    pub const fn with_legacy_line_spacing_kind(self, kind: LineSpacingKind) -> Self {
        let bits: u32 = match kind {
            LineSpacingKind::Percent => 0,
            LineSpacingKind::Fixed => 1,
            LineSpacingKind::BetweenLines => 2,
            LineSpacingKind::AtLeast => 3,
        };
        Self((self.0 & !0x03) | bits)
    }

    #[inline(always)]
    pub const fn alignment(self) -> Alignment {
        match (self.0 >> 2) & 0x07 {
            1 => Alignment::Left,
            2 => Alignment::Right,
            3 => Alignment::Center,
            4 => Alignment::Distribute,
            5 => Alignment::DistributeSpace,
            _ => Alignment::Justify,
        }
    }

    #[inline(always)]
    pub const fn with_alignment(self, align: Alignment) -> Self {
        let bits: u32 = match align {
            Alignment::Justify => 0,
            Alignment::Left => 1,
            Alignment::Right => 2,
            Alignment::Center => 3,
            Alignment::Distribute => 4,
            Alignment::DistributeSpace => 5,
        };
        Self((self.0 & !(0x07 << 2)) | (bits << 2))
    }

    #[inline(always)]
    pub fn set_alignment(&mut self, align: Alignment) {
        *self = self.with_alignment(align);
    }

    #[inline(always)]
    pub const fn widow_orphan(self) -> bool {
        (self.0 & (1 << 16)) != 0
    }

    #[inline(always)]
    pub const fn with_widow_orphan(self, v: bool) -> Self {
        Self((self.0 & !(1 << 16)) | ((v as u32) << 16))
    }

    #[inline(always)]
    pub fn set_widow_orphan(&mut self, v: bool) {
        *self = self.with_widow_orphan(v);
    }

    #[inline(always)]
    pub const fn keep_with_next(self) -> bool {
        (self.0 & (1 << 17)) != 0
    }

    #[inline(always)]
    pub const fn with_keep_with_next(self, v: bool) -> Self {
        Self((self.0 & !(1 << 17)) | ((v as u32) << 17))
    }

    #[inline(always)]
    pub fn set_keep_with_next(&mut self, v: bool) {
        *self = self.with_keep_with_next(v);
    }

    #[inline(always)]
    pub const fn keep_lines_together(self) -> bool {
        (self.0 & (1 << 18)) != 0
    }

    #[inline(always)]
    pub const fn with_keep_lines_together(self, v: bool) -> Self {
        Self((self.0 & !(1 << 18)) | ((v as u32) << 18))
    }

    #[inline(always)]
    pub fn set_keep_lines_together(&mut self, v: bool) {
        *self = self.with_keep_lines_together(v);
    }

    #[inline(always)]
    pub const fn page_break_before(self) -> bool {
        (self.0 & (1 << 19)) != 0
    }

    #[inline(always)]
    pub const fn with_page_break_before(self, v: bool) -> Self {
        Self((self.0 & !(1 << 19)) | ((v as u32) << 19))
    }

    #[inline(always)]
    pub fn set_page_break_before(&mut self, v: bool) {
        *self = self.with_page_break_before(v);
    }

    #[inline(always)]
    pub const fn heading_kind(self) -> HeadingKind {
        match (self.0 >> 23) & 0x03 {
            1 => HeadingKind::Outline,
            2 => HeadingKind::Number,
            3 => HeadingKind::Bullet,
            _ => HeadingKind::None,
        }
    }

    #[inline(always)]
    pub const fn with_heading_kind(self, kind: HeadingKind) -> Self {
        let bits: u32 = match kind {
            HeadingKind::None => 0,
            HeadingKind::Outline => 1,
            HeadingKind::Number => 2,
            HeadingKind::Bullet => 3,
        };
        Self((self.0 & !(0x03 << 23)) | (bits << 23))
    }

    #[inline(always)]
    pub fn set_heading_kind(&mut self, kind: HeadingKind) {
        *self = self.with_heading_kind(kind);
    }

    #[inline(always)]
    pub const fn heading_level(self) -> u8 {
        ((self.0 >> 25) & 0x07) as u8
    }

    #[inline(always)]
    pub const fn with_heading_level(self, level: u8) -> Self {
        Self((self.0 & !(0x07 << 25)) | (((level as u32) & 0x07) << 25))
    }

    #[inline(always)]
    pub fn set_heading_level(&mut self, level: u8) {
        *self = self.with_heading_level(level);
    }
}

/// SWAR helper: detect the first 16-bit lane in `word` (4 packed little-endian `u16`s)
/// whose value is strictly less than 32 (`(lane & 0xFFE0) == 0`).
///
/// Returns `Some(lane_index)` in `0..4`, or `None` if all 4 lanes are `>= 32`.
#[inline(always)]
const fn swar_first_ctrl_lane(word: u64) -> Option<usize> {
    const HIGH_BITS_MASK: u64 = 0xFFE0_FFE0_FFE0_FFE0;
    const LO16: u64 = 0x0001_0001_0001_0001;
    const HI16: u64 = 0x8000_8000_8000_8000;
    let masked = word & HIGH_BITS_MASK;
    // A 16-bit lane `v` is zero iff `(v - 1) & !v & 0x8000 != 0`.
    // Because no borrow enters the lowest zero lane from below,
    // `trailing_zeros() >> 4` yields the exact index of the first lane < 32.
    let zero_lanes = masked.wrapping_sub(LO16) & !masked & HI16;
    if zero_lanes != 0 {
        Some((zero_lanes.trailing_zeros() >> 4) as usize)
    } else {
        None
    }
}

/// Fast SWAR/chunked scanner locating the next UTF-16LE control code unit (`< 32`)
/// inside a raw UTF-16LE byte slice starting at code-unit index `start_unit`.
///
/// Processes 4 UTF-16LE code units (8 bytes) per iteration without per-unit branching.
/// Returns `bytes.len() / 2` if no control code unit is found.
#[inline]
pub fn find_next_ctrl_utf16le_bytes(bytes: &[u8], start_unit: usize) -> usize {
    let total_units = bytes.len() / 2;
    let mut unit = start_unit.min(total_units);

    while unit + 4 <= total_units {
        let off = unit * 2;
        let word = u64::from_le_bytes([
            bytes[off],
            bytes[off + 1],
            bytes[off + 2],
            bytes[off + 3],
            bytes[off + 4],
            bytes[off + 5],
            bytes[off + 6],
            bytes[off + 7],
        ]);
        if let Some(lane) = swar_first_ctrl_lane(word) {
            return unit + lane;
        }
        unit += 4;
    }

    while unit < total_units {
        let off = unit * 2;
        let u = u16::from_le_bytes([bytes[off], bytes[off + 1]]);
        if u < 32 {
            return unit;
        }
        unit += 1;
    }

    total_units
}

/// Fast SWAR/chunked scanner locating the next control code unit (`< 32`)
/// inside a `&[u16]` slice starting at `start`.
///
/// Processes 4 code units per iteration and returns `units.len()` if none is found.
#[inline]
pub fn find_next_ctrl_u16(units: &[u16], start: usize) -> usize {
    let len = units.len();
    let mut idx = start.min(len);

    while idx + 4 <= len {
        let word = (u64::from(units[idx]))
            | (u64::from(units[idx + 1]) << 16)
            | (u64::from(units[idx + 2]) << 32)
            | (u64::from(units[idx + 3]) << 48);
        if let Some(lane) = swar_first_ctrl_lane(word) {
            return idx + lane;
        }
        idx += 4;
    }

    while idx < len {
        if units[idx] < 32 {
            return idx;
        }
        idx += 1;
    }

    len
}

/// Decoded HWP 5.0 tagged record (owned variant retained for compatibility).
#[derive(Debug, Clone)]
pub struct HwpRecord {
    pub tag_id: u16,
    pub level: u16,
    pub data: Vec<u8>,
}

/// Parse all sequential records from an uncompressed HWP 5.0 stream into owned `HwpRecord`s.
pub fn parse_records(bytes: &[u8]) -> Result<Vec<HwpRecord>> {
    let mut records = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= bytes.len() {
        let header =
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]);
        pos += 4;
        let (tag_id, level, mut size) = unpack_record_header(header);
        if size == 0xFFF {
            if pos + 4 > bytes.len() {
                return Err(Hwp2xError::InvalidFormat(
                    "Truncated extended HWP record size".to_string(),
                ));
            }
            size = u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
            pos += 4;
        }
        let end = pos.saturating_add(size).min(bytes.len());
        records.push(HwpRecord {
            tag_id,
            level,
            data: bytes[pos..end].to_vec(),
        });
        pos = end;
    }
    Ok(records)
}

/// Write a single HWP 5.0 tagged record into `out`.
pub fn write_record(out: &mut Vec<u8>, tag_id: u16, level: u16, payload: &[u8]) {
    let size = payload.len();
    let header = pack_record_header(tag_id, level, size);
    out.extend_from_slice(&header.to_le_bytes());
    if size >= 0xFFF {
        out.extend_from_slice(&(size as u32).to_le_bytes());
    }
    out.extend_from_slice(payload);
}

/// Maximum allowed decompressed stream size (64 MiB) to guard against deflate bombs.
pub const MAX_DECOMPRESSED_STREAM_BYTES: usize = 64 * 1024 * 1024;

/// Decompress a raw-deflate HWP 5.0 stream (falling back to zlib or partial recovery on truncated streams),
/// bounded to `MAX_DECOMPRESSED_STREAM_BYTES` (64 MiB).
pub fn decompress_stream(raw: &[u8]) -> Result<Vec<u8>> {
    decompress_stream_bounded(raw, MAX_DECOMPRESSED_STREAM_BYTES)
}

/// Decompress a raw-deflate (or zlib fallback) HWP 5.0 stream with an explicit byte ceiling.
pub fn decompress_stream_bounded(raw: &[u8], max_bytes: usize) -> Result<Vec<u8>> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let cap_plus_one = (max_bytes as u64).saturating_add(1);
    let mut decoder = DeflateDecoder::new(raw).take(cap_plus_one);
    let mut out = Vec::new();
    match decoder.read_to_end(&mut out) {
        Ok(_) if out.len() > max_bytes => {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Decompressed HWP 5.0 stream exceeded ceiling of {max_bytes} bytes"
            )));
        }
        Ok(_) if !out.is_empty() => return Ok(out),
        // Lenient recovery: if deflate produced valid prefix bytes before truncation, preserve them.
        Err(_) if !out.is_empty() => {
            if out.len() > max_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Decompressed HWP 5.0 stream exceeded ceiling of {max_bytes} bytes"
                )));
            }
            return Ok(out);
        }
        _ => {}
    }
    // Fallback to zlib-framed stream if non-standard producer wrote zlib headers.
    let mut zdec = flate2::read::ZlibDecoder::new(raw).take(cap_plus_one);
    out.clear();
    match zdec.read_to_end(&mut out) {
        Ok(_) if out.len() > max_bytes => Err(Hwp2xError::InvalidFormat(format!(
            "Decompressed HWP 5.0 stream exceeded ceiling of {max_bytes} bytes"
        ))),
        Ok(_) => Ok(out),
        Err(_) if !out.is_empty() => {
            if out.len() > max_bytes {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Decompressed HWP 5.0 stream exceeded ceiling of {max_bytes} bytes"
                )));
            }
            Ok(out)
        }
        Err(e) => Err(Hwp2xError::InvalidFormat(format!(
            "Failed to deflate HWP 5.0 stream: {e}"
        ))),
    }
}

/// Heuristic check for whether a raw byte slice looks like an uncompressed HWP 5.0 record stream.
pub fn looks_like_record_stream(raw: &[u8]) -> bool {
    if raw.len() < 4 {
        return false;
    }
    let header = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
    let (tag_id, level, size) = unpack_record_header(header);
    (16..=120).contains(&tag_id) && level <= 16 && (size == 0xFFF || 4 + size <= raw.len())
}

/// Compress a stream with raw deflate as specified by HWP 5.0.
pub fn compress_stream(raw: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(raw)?;
    Ok(encoder.finish()?)
}

/// Decode a UTF-16LE byte slice directly into an existing `String` without intermediate `Vec<u16>`.
#[inline]
pub fn decode_utf16le_into(bytes: &[u8], out: &mut String) {
    let pairs = bytes.as_chunks::<2>().0;
    out.reserve(pairs.len());
    for ch in char::decode_utf16(pairs.iter().map(|c| u16::from_le_bytes(*c))) {
        out.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
}

/// Decode a UTF-16LE byte slice into a Rust `String`.
pub fn decode_utf16le(bytes: &[u8]) -> String {
    let mut out = String::new();
    decode_utf16le_into(bytes, &mut out);
    out
}

/// Encode a Rust `&str` into UTF-16LE bytes.
pub fn encode_utf16le(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for u in s.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

#[inline(always)]
pub fn read_u16_le(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}

#[inline(always)]
pub fn read_i16_le(b: &[u8], off: usize) -> Option<i16> {
    b.get(off..off + 2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]))
}

#[inline(always)]
pub fn read_u32_le(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline(always)]
pub fn read_i32_le(b: &[u8], off: usize) -> Option<i32> {
    b.get(off..off + 4)
        .map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline(always)]
pub fn read_f32_le(b: &[u8], off: usize) -> Option<f32> {
    b.get(off..off + 4)
        .map(|s| f32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline(always)]
pub fn read_f64_le(b: &[u8], off: usize) -> Option<f64> {
    b.get(off..off + 8)
        .map(|s| f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}

/// Read a length-prefixed UTF-16LE string (`u16` char count + `2 * count` bytes),
/// returning `(decoded_string, next_byte_offset)`.
#[inline]
pub fn read_utf16le_str(b: &[u8], off: usize) -> Option<(String, usize)> {
    let char_len = usize::from(read_u16_le(b, off)?);
    let byte_len = char_len.checked_mul(2)?;
    let start = off.checked_add(2)?;
    let end = start.checked_add(byte_len)?;
    if end > b.len() {
        return None;
    }
    Some((
        decode_utf16le(&b[start..end])
            .trim_end_matches('\0')
            .to_string(),
        end,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_cursor_zero_copy_standard_extended_and_truncated() {
        let mut buf = Vec::new();
        let small = b"hello";
        let large = vec![0xABu8; 4500];
        write_record(&mut buf, tags::PARA_HEADER, 0, small);
        write_record(&mut buf, tags::PARA_TEXT, 1, &large);
        write_record(&mut buf, tags::CTRL_HEADER, 2, b"tbl ");

        let refs: Vec<RecordRef<'_>> = RecordCursor::new(&buf).collect();
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].tag_id, tags::PARA_HEADER);
        assert_eq!(refs[0].level, 0);
        assert_eq!(refs[0].data, small);
        // Verify zero-copy pointer identity into original buffer
        assert_eq!(refs[0].data.as_ptr(), buf[4..].as_ptr());

        assert_eq!(refs[1].tag_id, tags::PARA_TEXT);
        assert_eq!(refs[1].level, 1);
        assert_eq!(refs[1].data.len(), 4500);
        assert_eq!(refs[1].data, large.as_slice());

        assert_eq!(refs[2].tag_id, tags::CTRL_HEADER);
        assert_eq!(refs[2].level, 2);
        assert_eq!(refs[2].data, b"tbl ");

        // Truncated trailing payload recovers leniently
        let truncated = &buf[..buf.len() - 2];
        let trunc_refs: Vec<RecordRef<'_>> = RecordCursor::new(truncated).collect();
        assert_eq!(trunc_refs.len(), 3);
        assert_eq!(trunc_refs[2].data, b"tb");

        // Truncated extended-size header stops cleanly without panicking
        let ext_trunc = pack_record_header(tags::PARA_TEXT, 1, 0xFFF).to_le_bytes();
        assert_eq!(RecordCursor::new(&ext_trunc).count(), 0);
    }

    #[test]
    fn char_shape_attr_bits_roundtrip_all_flags() {
        let mut bits = CharShapeAttrBits::default();
        bits.set_bold(true);
        bits.set_italic(true);
        bits.set_underline(UnderlineKind::Center);
        bits.set_strikeout(true);
        bits.set_outline(true);
        bits.set_shadow(true);
        bits.set_emboss(true);
        bits.set_engrave(true);
        bits.set_superscript(true);
        bits.set_subscript(false);

        assert!(bits.bold());
        assert!(bits.italic());
        assert_eq!(bits.underline(), UnderlineKind::Center);
        assert!(bits.strikeout());
        assert!(bits.outline());
        assert!(bits.shadow());
        assert!(bits.emboss());
        assert!(bits.engrave());
        assert!(bits.superscript());
        assert!(!bits.subscript());

        // Toggle off and verify no stray bits collide
        bits.set_bold(false);
        bits.set_underline(UnderlineKind::Top);
        bits.set_superscript(false);
        bits.set_subscript(true);
        assert!(!bits.bold());
        assert!(bits.italic());
        assert_eq!(bits.underline(), UnderlineKind::Top);
        assert!(!bits.superscript());
        assert!(bits.subscript());
    }

    #[test]
    fn para_shape_attr_bits_roundtrip_all_fields() {
        let mut bits = ParaShapeAttrBits::default()
            .with_legacy_line_spacing_kind(LineSpacingKind::BetweenLines)
            .with_alignment(Alignment::DistributeSpace)
            .with_heading_kind(HeadingKind::Outline)
            .with_heading_level(5)
            .with_keep_with_next(true)
            .with_keep_lines_together(true)
            .with_page_break_before(true);

        assert_eq!(
            bits.legacy_line_spacing_kind(),
            LineSpacingKind::BetweenLines
        );
        assert_eq!(bits.alignment(), Alignment::DistributeSpace);
        assert_eq!(bits.heading_kind(), HeadingKind::Outline);
        assert_eq!(bits.heading_level(), 5);
        assert!(bits.keep_with_next());
        assert!(bits.keep_lines_together());
        assert!(bits.page_break_before());

        bits.set_alignment(Alignment::Center);
        bits.set_heading_kind(HeadingKind::Bullet);
        bits.set_heading_level(2);
        bits.set_keep_with_next(false);
        assert_eq!(bits.alignment(), Alignment::Center);
        assert_eq!(bits.heading_kind(), HeadingKind::Bullet);
        assert_eq!(bits.heading_level(), 2);
        assert!(!bits.keep_with_next());
        assert!(bits.keep_lines_together());
        assert!(bits.page_break_before());
    }

    #[test]
    fn swar_utf16le_ctrl_scanner_matches_scalar_reference() {
        // Test every lane position (0..4), boundary values (0, 31, 32, 0x8000, 0xAC00, 0xFFFF), and tail lengths.
        let units: Vec<u16> = vec![
            0xAC00, 0x0020, 0x8000, 0xFFFF, // chunk 0: all >= 32
            0x0041, 0x0042, 0x0009, 0x0043, // chunk 1: ctrl 9 at lane 2 (idx 6)
            0x001F, 0x0020, 0x0021, 0x0022, // chunk 2: ctrl 31 at lane 0 (idx 8)
            0xD55C, 0xAE00, 0x0020, 0x000A, // chunk 3: ctrl 10 at lane 3 (idx 15)
            0x0044, 0x000D, // tail: ctrl 13 at idx 17
        ];
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for &u in &units {
            bytes.extend_from_slice(&u.to_le_bytes());
        }

        for start in 0..=units.len() {
            let expected = units[start..]
                .iter()
                .position(|&u| u < 32)
                .map(|rel| start + rel)
                .unwrap_or(units.len());
            assert_eq!(
                find_next_ctrl_utf16le_bytes(&bytes, start),
                expected,
                "byte SWAR mismatch at start={start}"
            );
            assert_eq!(
                find_next_ctrl_u16(&units, start),
                expected,
                "u16 SWAR mismatch at start={start}"
            );
        }
    }

    #[test]
    fn decompress_stream_recovers_truncated_deflate_prefix() {
        let payload = b"hwp2x clean-room deflate recovery payload ".repeat(32);
        let compressed = compress_stream(&payload).expect("compress");
        // Truncate the last few bytes of the deflate stream
        let truncated = &compressed[..compressed.len().saturating_sub(4)];
        let recovered = decompress_stream(truncated).expect("recover partial deflate");
        assert!(!recovered.is_empty());
        assert!(payload.starts_with(&recovered));
    }

    #[test]
    fn char_shape_strikeout_and_center_underline_reject_3d_placeholders() {
        // Hancom default non-struck-out text: bits 18..=20 = 1, shape bits 26..=29 = 13 or 15 (3D)
        let placeholder_13 = CharShapeAttrBits::new((1 << 18) | (13 << 26));
        let placeholder_15 = CharShapeAttrBits::new((1 << 18) | (15 << 26));
        assert!(!placeholder_13.strikeout());
        assert!(!placeholder_15.strikeout());
        assert_eq!(placeholder_13.strikeout_shape(), 13);

        // Real solid strikeout: bits 18..=20 = 1, shape = 1 (<= 12)
        let real_strike = CharShapeAttrBits::new((1 << 18) | (1 << 26));
        assert!(real_strike.strikeout());
        let max_valid_shape = CharShapeAttrBits::new((1 << 18) | (12 << 26));
        assert!(max_valid_shape.strikeout());

        // Center underline with 3D placeholder (shape 14 in bits 4..=7) must be rejected
        let bogus_center = CharShapeAttrBits::new((2 << 2) | (14 << 4));
        assert_eq!(bogus_center.underline(), UnderlineKind::None);
        let real_center = CharShapeAttrBits::new((2 << 2) | (1 << 4));
        assert_eq!(real_center.underline(), UnderlineKind::Center);
    }

    #[test]
    fn decompress_stream_bounded_rejects_oversized_payload() {
        let payload = vec![b'A'; 4096];
        let compressed = compress_stream(&payload).expect("compress");
        assert!(decompress_stream_bounded(&compressed, 4096).is_ok());
        let err = decompress_stream_bounded(&compressed, 1024).unwrap_err();
        assert!(err.to_string().contains("exceeded ceiling"));
    }
}

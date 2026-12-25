//! Deterministic Binary (`H2MP`) & JSON-Patch Serializer/Deserializer and
//! Human-Readable Unified Diff Formatter for [`DocPatch`].
//!
//! `H2MP` wire format (little-endian, zero `unsafe`, 100% `wasm32`-safe):
//! - Fixed 76-byte header:
//!   - `[0..4]`   Magic `b"H2MP"`
//!   - `[4..6]`   Format version (`u16` = 1)
//!   - `[6..8]`   Patch schema version (`u16`)
//!   - `[8..10]`  Flags (`u16`: bit 0 = semantic hashes, bit 1 = string table, bit 2 = stats)
//!   - `[10..12]` Reserved (`u16` = 0)
//!   - `[12..44]` Pre-image SHA-256 revision hash (`[u8; 32]`)
//!   - `[44..76]` Post-image SHA-256 revision hash (`[u8; 32]`)
//! - Optional 64-byte semantic fingerprint hashes (`base_semantic_hash`, `target_semantic_hash`)
//! - Deduplicated UTF-8 string table (varint count + length-prefixed entries)
//! - Patch description (string table ID) & `DiffStats` (compact varints)
//! - Typed operation stream (varint count + opcode-tagged binary operations)
//! - Trailing 4-byte IEEE 802.3 CRC32 checksum over all preceding bytes.

use crate::model::Document;
use crate::model::diff_patch::patience_myers::{
    SeqEdit, SequenceDiffConfig, diff_paragraph_sequences,
};
use crate::model::diff_patch::{
    CharShapeFieldDelta, DiffStats, DocPatch, MetadataField, ParaShapeFieldDelta,
    ParagraphAttrsDelta, PatchError, PatchOp, SectionFurnitureDelta, SectionPageSetupDelta,
    TablePropsSnapshot, alignment_code, apply_target_code, border_line_kind_code, diff_documents,
    hash_to_hex, heading_kind_code, line_spacing_kind_code, tab_align_code, underline_code,
    vertical_mode_code,
};
use crate::model::docinfo::{
    Alignment, BinDataItem, BorderEdge, BorderFill, BorderLineKind, BreakLatinWord,
    BreakNonLatinWord, BulletDef, CharShape, DocumentFormat, DocumentVersion, FontFace,
    FontMetricsHint, FontType, HeadingKind, HwpUnitCharProvenance, LineSpacingKind, NumberingDef,
    OutlineType, PanoseInfo, ParaShape, ParaVerticalAlign, ScriptGroup, ShadowType, StyleDef,
    SubstFont, SymMark, TabAlign, TabDef, TabStop, UnderlineKind,
};
use crate::model::fills::BorderLineStyle;
use crate::model::paragraph::{
    ChartKind, ChartObject, ChartSeries, EmfObject, EquationObject, FieldControl, FieldKind,
    FootnoteObject, InlineControl, LineSeg, Paragraph, PictureObject, Run, ShapeKind, ShapeObject,
    TextBoxObject,
};
use crate::model::section::{
    ApplyPageTarget, ColumnDef, HeaderFooter, MasterPage, PageDef, Section, VerticalTextMode,
};
use crate::model::table::{
    Table, TableCell, TablePageBreak, TableRow, TextWrapMode, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

// ── Constants & Header ──────────────────────────────────────────────────────

/// 4-byte magic signature identifying an `H2MP` binary semantic patch.
pub const H2MP_MAGIC: [u8; 4] = *b"H2MP";

/// Current `H2MP` binary container version.
pub const H2MP_FORMAT_VERSION: u16 = 1;

const FLAG_HAS_SEMANTIC_HASHES: u16 = 1 << 0;
const FLAG_HAS_STRING_TABLE: u16 = 1 << 1;
const FLAG_HAS_STATS: u16 = 1 << 2;

const HEADER_FIXED_LEN: usize = 76;
const CRC32_TRAILER_LEN: usize = 4;

/// Decoded header metadata from an `H2MP` binary payload (validated with CRC32).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct H2mpHeader {
    pub format_version: u16,
    pub schema_version: u16,
    pub flags: u16,
    pub base_hash: [u8; 32],
    pub target_hash: [u8; 32],
    pub base_semantic_hash: [u8; 32],
    pub target_semantic_hash: [u8; 32],
    pub crc32: u32,
}

// ── IEEE 802.3 CRC32 ────────────────────────────────────────────────────────

const fn make_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (c & 1) != 0 {
                c = 0xEDB8_8320 ^ (c >> 1);
            } else {
                c >>= 1;
            }
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = make_crc32_table();

/// Compute standard IEEE 802.3 CRC32 (reflected polynomial `0xEDB88320`).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = CRC32_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}

// ── LEB128 Unsigned & ZigZag Signed Varints ─────────────────────────────────

/// Write an unsigned 64-bit integer using compact LEB128 varint encoding.
pub fn write_varint_u64(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

/// Read an unsigned 64-bit LEB128 varint from `bytes` starting at `*cursor`.
pub fn read_varint_u64(bytes: &[u8], cursor: &mut usize) -> Result<u64, PatchError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let &byte = bytes
            .get(*cursor)
            .ok_or_else(|| PatchError::CodecError("unexpected EOF reading varint".to_string()))?;
        *cursor += 1;
        if shift == 63 && (byte & 0xFE) != 0 {
            return Err(PatchError::CodecError("varint u64 overflow".to_string()));
        }
        result |= u64::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(PatchError::CodecError(
        "varint exceeded 10 bytes".to_string(),
    ))
}

/// Write a signed 64-bit integer using ZigZag + LEB128 encoding.
pub fn write_varint_i64(out: &mut Vec<u8>, val: i64) {
    let zigzag = ((val << 1) ^ (val >> 63)) as u64;
    write_varint_u64(out, zigzag);
}

/// Read a signed 64-bit ZigZag + LEB128 integer from `bytes` starting at `*cursor`.
pub fn read_varint_i64(bytes: &[u8], cursor: &mut usize) -> Result<i64, PatchError> {
    let zigzag = read_varint_u64(bytes, cursor)?;
    let decoded = ((zigzag >> 1) as i64) ^ -((zigzag & 1) as i64);
    Ok(decoded)
}

// ── String Table & Binary Writer/Reader ─────────────────────────────────────

struct StringTableBuilder {
    index_by_str: BTreeMap<String, u32>,
    strings: Vec<String>,
}

impl StringTableBuilder {
    fn new() -> Self {
        Self {
            index_by_str: BTreeMap::new(),
            strings: Vec::new(),
        }
    }

    fn intern(&mut self, s: &str) -> u32 {
        if let Some(&id) = self.index_by_str.get(s) {
            return id;
        }
        let id = self.strings.len() as u32;
        self.strings.push(s.to_string());
        self.index_by_str.insert(s.to_string(), id);
        id
    }

    fn encode_to(&self, out: &mut Vec<u8>) {
        write_varint_u64(out, self.strings.len() as u64);
        for s in &self.strings {
            write_varint_u64(out, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
    }
}

struct BinWriter<'a> {
    out: Vec<u8>,
    strings: &'a mut StringTableBuilder,
}

impl<'a> BinWriter<'a> {
    fn new(strings: &'a mut StringTableBuilder) -> Self {
        Self {
            out: Vec::with_capacity(512),
            strings,
        }
    }

    fn u8(&mut self, v: u8) {
        self.out.push(v);
    }

    fn bool(&mut self, v: bool) {
        self.out.push(u8::from(v));
    }

    fn var_usize(&mut self, v: usize) {
        write_varint_u64(&mut self.out, v as u64);
    }

    fn var_u16(&mut self, v: u16) {
        write_varint_u64(&mut self.out, u64::from(v));
    }

    fn var_u32(&mut self, v: u32) {
        write_varint_u64(&mut self.out, u64::from(v));
    }

    fn var_i32(&mut self, v: i32) {
        write_varint_i64(&mut self.out, i64::from(v));
    }

    fn var_i16(&mut self, v: i16) {
        write_varint_i64(&mut self.out, i64::from(v));
    }

    fn i8(&mut self, v: i8) {
        self.out.push(v as u8);
    }

    fn f64(&mut self, v: f64) {
        self.out.extend_from_slice(&v.to_bits().to_le_bytes());
    }

    fn str_ref(&mut self, s: &str) {
        let id = self.strings.intern(s);
        self.var_u32(id);
    }

    fn opt_str_ref(&mut self, s: &Option<String>) {
        match s {
            Some(v) => {
                self.u8(1);
                self.str_ref(v);
            }
            None => self.u8(0),
        }
    }

    fn bytes(&mut self, b: &[u8]) {
        self.var_usize(b.len());
        self.out.extend_from_slice(b);
    }

    fn opt_bytes(&mut self, b: &Option<Vec<u8>>) {
        match b {
            Some(v) => {
                self.u8(1);
                self.bytes(v);
            }
            None => self.u8(0),
        }
    }

    fn unit(&mut self, u: HwpUnit) {
        self.var_i32(u.raw());
    }

    fn color(&mut self, c: ColorRef) {
        self.out.extend_from_slice(&[c.r, c.g, c.b]);
    }

    fn opt_color(&mut self, c: Option<ColorRef>) {
        match c {
            Some(col) => {
                self.u8(1);
                self.color(col);
            }
            None => self.u8(0),
        }
    }

    fn margins(&mut self, m: Margins) {
        self.unit(m.left);
        self.unit(m.right);
        self.unit(m.top);
        self.unit(m.bottom);
    }
}

struct BinReader<'a> {
    bytes: &'a [u8],
    cursor: usize,
    strings: Vec<String>,
}

impl<'a> BinReader<'a> {
    fn new(bytes: &'a [u8], cursor: usize, strings: Vec<String>) -> Self {
        Self {
            bytes,
            cursor,
            strings,
        }
    }

    fn u8(&mut self) -> Result<u8, PatchError> {
        let &b = self
            .bytes
            .get(self.cursor)
            .ok_or_else(|| PatchError::CodecError("unexpected EOF reading u8".to_string()))?;
        self.cursor += 1;
        Ok(b)
    }

    fn bool(&mut self) -> Result<bool, PatchError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(PatchError::CodecError(format!("invalid bool byte {other}"))),
        }
    }

    fn var_u64(&mut self) -> Result<u64, PatchError> {
        read_varint_u64(self.bytes, &mut self.cursor)
    }

    fn var_usize(&mut self) -> Result<usize, PatchError> {
        let v = self.var_u64()?;
        usize::try_from(v).map_err(|_| PatchError::CodecError("usize overflow".to_string()))
    }

    fn var_u16(&mut self) -> Result<u16, PatchError> {
        let v = self.var_u64()?;
        u16::try_from(v).map_err(|_| PatchError::CodecError("u16 overflow".to_string()))
    }

    fn var_u32(&mut self) -> Result<u32, PatchError> {
        let v = self.var_u64()?;
        u32::try_from(v).map_err(|_| PatchError::CodecError("u32 overflow".to_string()))
    }

    fn var_i32(&mut self) -> Result<i32, PatchError> {
        let v = read_varint_i64(self.bytes, &mut self.cursor)?;
        i32::try_from(v).map_err(|_| PatchError::CodecError("i32 overflow".to_string()))
    }

    fn var_i16(&mut self) -> Result<i16, PatchError> {
        let v = read_varint_i64(self.bytes, &mut self.cursor)?;
        i16::try_from(v).map_err(|_| PatchError::CodecError("i16 overflow".to_string()))
    }

    fn i8(&mut self) -> Result<i8, PatchError> {
        Ok(self.u8()? as i8)
    }

    fn f64(&mut self) -> Result<f64, PatchError> {
        let slice = self.take_exact(8)?;
        let arr: [u8; 8] = slice
            .try_into()
            .map_err(|_| PatchError::CodecError("f64 slice error".to_string()))?;
        Ok(f64::from_bits(u64::from_le_bytes(arr)))
    }

    fn take_exact(&mut self, n: usize) -> Result<&'a [u8], PatchError> {
        let end = self
            .cursor
            .checked_add(n)
            .ok_or_else(|| PatchError::CodecError("cursor overflow".to_string()))?;
        if end > self.bytes.len() {
            return Err(PatchError::CodecError(format!(
                "unexpected EOF: need {n} bytes at offset {}",
                self.cursor
            )));
        }
        let slice = &self.bytes[self.cursor..end];
        self.cursor = end;
        Ok(slice)
    }

    fn str_ref(&mut self) -> Result<String, PatchError> {
        let id = self.var_u32()? as usize;
        self.strings
            .get(id)
            .cloned()
            .ok_or_else(|| PatchError::CodecError(format!("invalid string table id {id}")))
    }

    fn opt_str_ref(&mut self) -> Result<Option<String>, PatchError> {
        if self.bool()? {
            Ok(Some(self.str_ref()?))
        } else {
            Ok(None)
        }
    }

    fn bytes(&mut self) -> Result<Vec<u8>, PatchError> {
        let len = self.var_usize()?;
        Ok(self.take_exact(len)?.to_vec())
    }

    fn opt_bytes(&mut self) -> Result<Option<Vec<u8>>, PatchError> {
        if self.bool()? {
            Ok(Some(self.bytes()?))
        } else {
            Ok(None)
        }
    }

    fn unit(&mut self) -> Result<HwpUnit, PatchError> {
        Ok(HwpUnit::new(self.var_i32()?))
    }

    fn color(&mut self) -> Result<ColorRef, PatchError> {
        let b = self.take_exact(3)?;
        Ok(ColorRef::rgb(b[0], b[1], b[2]))
    }

    fn opt_color(&mut self) -> Result<Option<ColorRef>, PatchError> {
        if self.bool()? {
            Ok(Some(self.color()?))
        } else {
            Ok(None)
        }
    }

    fn margins(&mut self) -> Result<Margins, PatchError> {
        Ok(Margins {
            left: self.unit()?,
            right: self.unit()?,
            top: self.unit()?,
            bottom: self.unit()?,
        })
    }
}

// ── Public H2MP Binary API ──────────────────────────────────────────────────

/// Inspect and CRC32-validate the header of an `H2MP` binary patch without decoding its ops.
pub fn peek_h2mp_header(bytes: &[u8]) -> Result<H2mpHeader, PatchError> {
    if bytes.len() < HEADER_FIXED_LEN + CRC32_TRAILER_LEN {
        return Err(PatchError::CodecError(format!(
            "H2MP buffer too short ({} bytes)",
            bytes.len()
        )));
    }
    if bytes[0..4] != H2MP_MAGIC {
        return Err(PatchError::CodecError(
            "invalid H2MP magic header".to_string(),
        ));
    }
    let payload_end = bytes.len() - CRC32_TRAILER_LEN;
    let stored_crc = u32::from_le_bytes([
        bytes[payload_end],
        bytes[payload_end + 1],
        bytes[payload_end + 2],
        bytes[payload_end + 3],
    ]);
    let computed_crc = crc32_ieee(&bytes[..payload_end]);
    if stored_crc != computed_crc {
        return Err(PatchError::CodecError(format!(
            "H2MP CRC32 mismatch: stored {stored_crc:#010x}, computed {computed_crc:#010x}"
        )));
    }

    let format_version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if format_version != H2MP_FORMAT_VERSION {
        return Err(PatchError::CodecError(format!(
            "unsupported H2MP format version {format_version}"
        )));
    }
    let schema_version = u16::from_le_bytes([bytes[6], bytes[7]]);
    let flags = u16::from_le_bytes([bytes[8], bytes[9]]);

    let mut base_hash = [0u8; 32];
    base_hash.copy_from_slice(&bytes[12..44]);
    let mut target_hash = [0u8; 32];
    target_hash.copy_from_slice(&bytes[44..76]);

    let mut base_semantic_hash = [0u8; 32];
    let mut target_semantic_hash = [0u8; 32];
    if (flags & FLAG_HAS_SEMANTIC_HASHES) != 0 {
        if payload_end < HEADER_FIXED_LEN + 64 {
            return Err(PatchError::CodecError(
                "truncated H2MP semantic hashes".to_string(),
            ));
        }
        base_semantic_hash.copy_from_slice(&bytes[76..108]);
        target_semantic_hash.copy_from_slice(&bytes[108..140]);
    }

    Ok(H2mpHeader {
        format_version,
        schema_version,
        flags,
        base_hash,
        target_hash,
        base_semantic_hash,
        target_semantic_hash,
        crc32: stored_crc,
    })
}

/// Deterministically serialize `patch` into the compact binary `H2MP` format with
/// SHA-256 revision hashes, LEB128 varints, deduplicated string table, and IEEE CRC32.
pub fn encode_h2mp(patch: &DocPatch) -> Result<Vec<u8>, PatchError> {
    let mut string_table = StringTableBuilder::new();
    let mut body = BinWriter::new(&mut string_table);

    body.str_ref(&patch.description);
    write_diff_stats(&mut body, &patch.stats);
    body.var_usize(patch.ops.len());
    for op in &patch.ops {
        write_patch_op(&mut body, op);
    }
    let body_bytes = body.out;

    let flags = FLAG_HAS_SEMANTIC_HASHES | FLAG_HAS_STRING_TABLE | FLAG_HAS_STATS;
    let mut out = Vec::with_capacity(HEADER_FIXED_LEN + 64 + body_bytes.len() + 64);

    // Fixed 76-byte header
    out.extend_from_slice(&H2MP_MAGIC);
    out.extend_from_slice(&H2MP_FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&patch.schema_version.to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&patch.base_hash);
    out.extend_from_slice(&patch.target_hash);

    // Semantic hashes
    out.extend_from_slice(&patch.base_semantic_hash);
    out.extend_from_slice(&patch.target_semantic_hash);

    // Deduplicated string table
    string_table.encode_to(&mut out);

    // Body (description + stats + ops)
    out.extend_from_slice(&body_bytes);

    // IEEE CRC32 footer
    let crc = crc32_ieee(&out);
    out.extend_from_slice(&crc.to_le_bytes());

    Ok(out)
}

/// Deserialize and integrity-verify an `H2MP` binary patch.
pub fn decode_h2mp(bytes: &[u8]) -> Result<DocPatch, PatchError> {
    let header = peek_h2mp_header(bytes)?;
    let payload_end = bytes.len() - CRC32_TRAILER_LEN;
    let payload = &bytes[..payload_end];

    let mut cursor = HEADER_FIXED_LEN;
    if (header.flags & FLAG_HAS_SEMANTIC_HASHES) != 0 {
        cursor += 64;
    }

    // Decode string table
    let mut strings = Vec::new();
    if (header.flags & FLAG_HAS_STRING_TABLE) != 0 {
        let count = read_varint_u64(payload, &mut cursor)? as usize;
        strings.reserve(count.min(4096));
        for _ in 0..count {
            let slen = read_varint_u64(payload, &mut cursor)? as usize;
            let end = cursor
                .checked_add(slen)
                .ok_or_else(|| PatchError::CodecError("string length overflow".to_string()))?;
            if end > payload.len() {
                return Err(PatchError::CodecError(
                    "truncated string table entry".to_string(),
                ));
            }
            let s = std::str::from_utf8(&payload[cursor..end])
                .map_err(|e| PatchError::CodecError(format!("invalid UTF-8 in string table: {e}")))?
                .to_string();
            cursor = end;
            strings.push(s);
        }
    }

    let mut reader = BinReader::new(payload, cursor, strings);
    let description = reader.str_ref()?;
    let stats = if (header.flags & FLAG_HAS_STATS) != 0 {
        read_diff_stats(&mut reader)?
    } else {
        DiffStats::default()
    };

    let op_count = reader.var_usize()?;
    let mut ops = Vec::with_capacity(op_count.min(4096));
    for _ in 0..op_count {
        ops.push(read_patch_op(&mut reader)?);
    }

    if reader.cursor != payload.len() {
        return Err(PatchError::CodecError(format!(
            "trailing {} unconsumed byte(s) in H2MP payload",
            payload.len() - reader.cursor
        )));
    }

    Ok(DocPatch {
        schema_version: header.schema_version,
        base_hash: header.base_hash,
        target_hash: header.target_hash,
        base_semantic_hash: header.base_semantic_hash,
        target_semantic_hash: header.target_semantic_hash,
        description,
        ops,
        stats,
    })
}

// ── Binary AST & PatchOp Encoders / Decoders ────────────────────────────────

fn write_diff_stats(w: &mut BinWriter<'_>, s: &DiffStats) {
    let vals = [
        s.sections_added,
        s.sections_removed,
        s.sections_modified,
        s.paragraphs_inserted,
        s.paragraphs_deleted,
        s.paragraphs_moved,
        s.paragraphs_replaced,
        s.paragraphs_modified,
        s.runs_inserted,
        s.runs_deleted,
        s.runs_text_edited,
        s.runs_style_changed,
        s.runs_replaced,
        s.table_rows_inserted,
        s.table_rows_deleted,
        s.table_rows_moved,
        s.table_cols_inserted,
        s.table_cols_deleted,
        s.table_cells_modified,
        s.table_merges_changed,
        s.char_shapes_upserted,
        s.para_shapes_upserted,
        s.border_fills_upserted,
        s.styles_upserted,
        s.fonts_upserted,
        s.bin_data_upserted,
        s.metadata_fields_changed,
        s.page_setups_changed,
        s.headers_footers_changed,
        s.total_ops,
    ];
    for v in vals {
        w.var_usize(v);
    }
}

fn read_diff_stats(r: &mut BinReader<'_>) -> Result<DiffStats, PatchError> {
    Ok(DiffStats {
        sections_added: r.var_usize()?,
        sections_removed: r.var_usize()?,
        sections_modified: r.var_usize()?,
        paragraphs_inserted: r.var_usize()?,
        paragraphs_deleted: r.var_usize()?,
        paragraphs_moved: r.var_usize()?,
        paragraphs_replaced: r.var_usize()?,
        paragraphs_modified: r.var_usize()?,
        runs_inserted: r.var_usize()?,
        runs_deleted: r.var_usize()?,
        runs_text_edited: r.var_usize()?,
        runs_style_changed: r.var_usize()?,
        runs_replaced: r.var_usize()?,
        table_rows_inserted: r.var_usize()?,
        table_rows_deleted: r.var_usize()?,
        table_rows_moved: r.var_usize()?,
        table_cols_inserted: r.var_usize()?,
        table_cols_deleted: r.var_usize()?,
        table_cells_modified: r.var_usize()?,
        table_merges_changed: r.var_usize()?,
        char_shapes_upserted: r.var_usize()?,
        para_shapes_upserted: r.var_usize()?,
        border_fills_upserted: r.var_usize()?,
        styles_upserted: r.var_usize()?,
        fonts_upserted: r.var_usize()?,
        bin_data_upserted: r.var_usize()?,
        metadata_fields_changed: r.var_usize()?,
        page_setups_changed: r.var_usize()?,
        headers_footers_changed: r.var_usize()?,
        total_ops: r.var_usize()?,
    })
}

fn doc_format_code(f: DocumentFormat) -> u8 {
    match f {
        DocumentFormat::Hwp5 => 0,
        DocumentFormat::Hwp3 => 1,
        DocumentFormat::Hwpx => 2,
        DocumentFormat::Hml => 3,
        DocumentFormat::Synthetic => 4,
    }
}

fn doc_format_from_code(c: u8) -> Result<DocumentFormat, PatchError> {
    match c {
        0 => Ok(DocumentFormat::Hwp5),
        1 => Ok(DocumentFormat::Hwp3),
        2 => Ok(DocumentFormat::Hwpx),
        3 => Ok(DocumentFormat::Hml),
        4 => Ok(DocumentFormat::Synthetic),
        _ => Err(PatchError::CodecError(format!(
            "invalid DocumentFormat code {c}"
        ))),
    }
}

fn underline_from_code(c: u8) -> Result<UnderlineKind, PatchError> {
    match c {
        0 => Ok(UnderlineKind::None),
        1 => Ok(UnderlineKind::Bottom),
        2 => Ok(UnderlineKind::Center),
        3 => Ok(UnderlineKind::Top),
        _ => Err(PatchError::CodecError(format!("invalid UnderlineKind {c}"))),
    }
}

fn alignment_from_code(c: u8) -> Result<Alignment, PatchError> {
    match c {
        0 => Ok(Alignment::Justify),
        1 => Ok(Alignment::Left),
        2 => Ok(Alignment::Right),
        3 => Ok(Alignment::Center),
        4 => Ok(Alignment::Distribute),
        5 => Ok(Alignment::DistributeSpace),
        _ => Err(PatchError::CodecError(format!("invalid Alignment {c}"))),
    }
}

fn line_spacing_kind_from_code(c: u8) -> Result<LineSpacingKind, PatchError> {
    match c {
        0 => Ok(LineSpacingKind::Percent),
        1 => Ok(LineSpacingKind::Fixed),
        2 => Ok(LineSpacingKind::BetweenLines),
        3 => Ok(LineSpacingKind::AtLeast),
        _ => Err(PatchError::CodecError(format!(
            "invalid LineSpacingKind {c}"
        ))),
    }
}

fn heading_kind_from_code(c: u8) -> Result<HeadingKind, PatchError> {
    match c {
        0 => Ok(HeadingKind::None),
        1 => Ok(HeadingKind::Outline),
        2 => Ok(HeadingKind::Number),
        3 => Ok(HeadingKind::Bullet),
        _ => Err(PatchError::CodecError(format!("invalid HeadingKind {c}"))),
    }
}

fn border_line_kind_from_code(c: u8) -> Result<BorderLineKind, PatchError> {
    match c {
        0 => Ok(BorderLineKind::None),
        1 => Ok(BorderLineKind::Solid),
        2 => Ok(BorderLineKind::Dash),
        3 => Ok(BorderLineKind::Dot),
        4 => Ok(BorderLineKind::DashDot),
        5 => Ok(BorderLineKind::DashDotDot),
        6 => Ok(BorderLineKind::LongDash),
        7 => Ok(BorderLineKind::CircleDot),
        8 => Ok(BorderLineKind::DoubleSlim),
        9 => Ok(BorderLineKind::SlimThick),
        10 => Ok(BorderLineKind::ThickSlim),
        11 => Ok(BorderLineKind::SlimThickSlim),
        _ => Err(PatchError::CodecError(format!(
            "invalid BorderLineKind {c}"
        ))),
    }
}

fn tab_align_from_code(c: u8) -> Result<TabAlign, PatchError> {
    match c {
        0 => Ok(TabAlign::Left),
        1 => Ok(TabAlign::Right),
        2 => Ok(TabAlign::Center),
        3 => Ok(TabAlign::Decimal),
        _ => Err(PatchError::CodecError(format!("invalid TabAlign {c}"))),
    }
}

fn apply_target_from_code(c: u8) -> Result<ApplyPageTarget, PatchError> {
    match c {
        0 => Ok(ApplyPageTarget::Both),
        1 => Ok(ApplyPageTarget::Even),
        2 => Ok(ApplyPageTarget::Odd),
        _ => Err(PatchError::CodecError(format!(
            "invalid ApplyPageTarget {c}"
        ))),
    }
}

fn vertical_mode_from_code(c: u8) -> Result<VerticalTextMode, PatchError> {
    match c {
        0 => Ok(VerticalTextMode::Horizontal),
        1 => Ok(VerticalTextMode::VerticalRotateLatin),
        2 => Ok(VerticalTextMode::VerticalUprightLatin),
        _ => Err(PatchError::CodecError(format!(
            "invalid VerticalTextMode {c}"
        ))),
    }
}

fn wrap_mode_code(w: TextWrapMode) -> u8 {
    match w {
        TextWrapMode::Square => 0,
        TextWrapMode::Tight => 1,
        TextWrapMode::Through => 2,
        TextWrapMode::TopAndBottom => 3,
        TextWrapMode::BehindText => 4,
        TextWrapMode::InFrontOfText => 5,
    }
}

fn wrap_mode_from_code(c: u8) -> Result<TextWrapMode, PatchError> {
    match c {
        0 => Ok(TextWrapMode::Square),
        1 => Ok(TextWrapMode::Tight),
        2 => Ok(TextWrapMode::Through),
        3 => Ok(TextWrapMode::TopAndBottom),
        4 => Ok(TextWrapMode::BehindText),
        5 => Ok(TextWrapMode::InFrontOfText),
        _ => Err(PatchError::CodecError(format!("invalid TextWrapMode {c}"))),
    }
}

fn table_page_break_code(p: TablePageBreak) -> u8 {
    match p {
        TablePageBreak::None => 0,
        TablePageBreak::Cell => 1,
        TablePageBreak::Table => 2,
    }
}

fn table_page_break_from_code(c: u8) -> Result<TablePageBreak, PatchError> {
    match c {
        0 => Ok(TablePageBreak::None),
        1 => Ok(TablePageBreak::Cell),
        2 => Ok(TablePageBreak::Table),
        _ => Err(PatchError::CodecError(format!(
            "invalid TablePageBreak {c}"
        ))),
    }
}

fn vertical_align_code(v: VerticalAlign) -> u8 {
    match v {
        VerticalAlign::Top => 0,
        VerticalAlign::Center => 1,
        VerticalAlign::Bottom => 2,
    }
}

fn vertical_align_from_code(c: u8) -> Result<VerticalAlign, PatchError> {
    match c {
        0 => Ok(VerticalAlign::Top),
        1 => Ok(VerticalAlign::Center),
        2 => Ok(VerticalAlign::Bottom),
        _ => Err(PatchError::CodecError(format!("invalid VerticalAlign {c}"))),
    }
}

fn write_opt<T, F>(w: &mut BinWriter<'_>, val: &Option<Box<T>>, mut f: F)
where
    F: FnMut(&mut BinWriter<'_>, &T),
{
    match val {
        Some(inner) => {
            w.u8(1);
            f(w, inner);
        }
        None => w.u8(0),
    }
}

fn read_opt<T, F>(r: &mut BinReader<'_>, mut f: F) -> Result<Option<Box<T>>, PatchError>
where
    F: FnMut(&mut BinReader<'_>) -> Result<T, PatchError>,
{
    if r.bool()? {
        Ok(Some(Box::new(f(r)?)))
    } else {
        Ok(None)
    }
}

fn write_font_face(w: &mut BinWriter<'_>, f: &FontFace) {
    w.var_u16(f.id);
    w.str_ref(&f.name);
    w.opt_str_ref(&f.alternate);
    w.str_ref(&f.default_fallback);
    w.u8(f.script as u8);
    w.u8(f.font_type.to_hwp5());
    match f.alt_font_type {
        Some(t) => {
            w.u8(1);
            w.u8(t.to_hwp5());
        }
        None => w.u8(0),
    }
    match f.panose {
        Some(p) => {
            w.u8(1);
            w.out.extend_from_slice(&p.to_bytes());
        }
        None => w.u8(0),
    }
    match &f.subst_font {
        Some(sf) => {
            w.u8(1);
            w.str_ref(&sf.face);
            w.u8(sf.font_type.to_hwp5());
            w.bool(sf.is_embedded);
            w.opt_str_ref(&sf.bin_item_id_ref);
        }
        None => w.u8(0),
    }
    w.opt_str_ref(&f.default_name);
    w.bool(f.is_embedded);
    w.opt_str_ref(&f.bin_item_id_ref);
    match f.metrics {
        Some(m) => {
            w.u8(1);
            w.var_i16(m.ascent);
            w.var_i16(m.descent);
            w.var_u16(m.em_size);
            w.var_u16(m.avg_width);
        }
        None => w.u8(0),
    }
    w.opt_bytes(&f.raw_data);
}

fn read_font_face(r: &mut BinReader<'_>) -> Result<FontFace, PatchError> {
    let id = r.var_u16()?;
    let name = r.str_ref()?;
    let alternate = r.opt_str_ref()?;
    let default_fallback = r.str_ref()?;
    let script = ScriptGroup::from_index(usize::from(r.u8()?))
        .ok_or_else(|| PatchError::CodecError("invalid ScriptGroup".to_string()))?;
    let font_type = FontType::from_hwp5(r.u8()?);
    let alt_font_type = if r.bool()? {
        Some(FontType::from_hwp5(r.u8()?))
    } else {
        None
    };
    let panose = if r.bool()? {
        let b = r.take_exact(10)?;
        let arr: [u8; 10] = b
            .try_into()
            .map_err(|_| PatchError::CodecError("panose slice error".to_string()))?;
        Some(PanoseInfo::from_bytes(arr))
    } else {
        None
    };
    let subst_font = if r.bool()? {
        Some(SubstFont {
            face: r.str_ref()?,
            font_type: FontType::from_hwp5(r.u8()?),
            is_embedded: r.bool()?,
            bin_item_id_ref: r.opt_str_ref()?,
        })
    } else {
        None
    };
    let default_name = r.opt_str_ref()?;
    let is_embedded = r.bool()?;
    let bin_item_id_ref = r.opt_str_ref()?;
    let metrics = if r.bool()? {
        Some(FontMetricsHint {
            ascent: r.var_i16()?,
            descent: r.var_i16()?,
            em_size: r.var_u16()?,
            avg_width: r.var_u16()?,
        })
    } else {
        None
    };
    let raw_data = r.opt_bytes()?;
    Ok(FontFace {
        id,
        name,
        alternate,
        default_fallback,
        script,
        font_type,
        alt_font_type,
        panose,
        subst_font,
        default_name,
        is_embedded,
        bin_item_id_ref,
        metrics,
        raw_data,
    })
}

fn write_char_shape(w: &mut BinWriter<'_>, cs: &CharShape) {
    w.var_u16(cs.id);
    for &fid in &cs.font_ids {
        w.var_u16(fid);
    }
    w.unit(cs.base_size);
    w.bool(cs.bold);
    w.bool(cs.italic);
    w.u8(underline_code(cs.underline));
    w.bool(cs.strikeout);
    w.bool(cs.outline);
    w.bool(cs.shadow);
    w.bool(cs.emboss);
    w.bool(cs.engrave);
    w.bool(cs.superscript);
    w.bool(cs.subscript);
    w.color(cs.text_color);
    w.opt_color(cs.shade_color);
    w.var_u16(cs.ratio_percent);
    w.var_i16(cs.spacing_percent);
    w.out.extend_from_slice(&cs.ratios);
    for &sp in &cs.spacings {
        w.i8(sp);
    }
    w.out.extend_from_slice(&cs.rel_sizes);
    for &off in &cs.char_offsets {
        w.i8(off);
    }
    w.u8(cs.underline_shape.to_hwp5());
    w.color(cs.underline_color);
    w.u8(cs.outline_type.to_hwp5());
    w.u8(cs.shadow_type.to_hwp5());
    w.i8(cs.shadow_offset_x);
    w.i8(cs.shadow_offset_y);
    w.color(cs.shadow_color);
    w.u8(cs.strikeout_shape.to_hwp5());
    w.color(cs.strikeout_color);
    w.u8(cs.overline_shape.to_hwp5());
    w.color(cs.overline_color);
    w.u8(cs.sym_mark.to_hwp5());
    w.bool(cs.use_font_space);
    w.bool(cs.use_kerning);
    match cs.border_fill_id {
        Some(id) => {
            w.u8(1);
            w.var_u16(id);
        }
        None => w.u8(0),
    }
    w.var_u32(cs.raw_attr);
    w.opt_bytes(&cs.raw_data);
}

fn read_char_shape(r: &mut BinReader<'_>) -> Result<CharShape, PatchError> {
    let id = r.var_u16()?;
    let mut font_ids = [0u16; 7];
    for slot in &mut font_ids {
        *slot = r.var_u16()?;
    }
    let base_size = r.unit()?;
    let bold = r.bool()?;
    let italic = r.bool()?;
    let underline = underline_from_code(r.u8()?)?;
    let strikeout = r.bool()?;
    let outline = r.bool()?;
    let shadow = r.bool()?;
    let emboss = r.bool()?;
    let engrave = r.bool()?;
    let superscript = r.bool()?;
    let subscript = r.bool()?;
    let text_color = r.color()?;
    let shade_color = r.opt_color()?;
    let ratio_percent = r.var_u16()?;
    let spacing_percent = r.var_i16()?;
    let mut ratios = [0u8; 7];
    ratios.copy_from_slice(r.take_exact(7)?);
    let mut spacings = [0i8; 7];
    for slot in &mut spacings {
        *slot = r.i8()?;
    }
    let mut rel_sizes = [0u8; 7];
    rel_sizes.copy_from_slice(r.take_exact(7)?);
    let mut char_offsets = [0i8; 7];
    for slot in &mut char_offsets {
        *slot = r.i8()?;
    }
    let underline_shape = BorderLineStyle::from_hwp5(r.u8()?);
    let underline_color = r.color()?;
    let outline_type = OutlineType::from_hwp5(r.u8()?);
    let shadow_type = ShadowType::from_hwp5(r.u8()?);
    let shadow_offset_x = r.i8()?;
    let shadow_offset_y = r.i8()?;
    let shadow_color = r.color()?;
    let strikeout_shape = BorderLineStyle::from_hwp5(r.u8()?);
    let strikeout_color = r.color()?;
    let overline_shape = BorderLineStyle::from_hwp5(r.u8()?);
    let overline_color = r.color()?;
    let sym_mark = SymMark::from_hwp5(r.u8()?);
    let use_font_space = r.bool()?;
    let use_kerning = r.bool()?;
    let border_fill_id = if r.bool()? { Some(r.var_u16()?) } else { None };
    let raw_attr = r.var_u32()?;
    let raw_data = r.opt_bytes()?;
    Ok(CharShape {
        id,
        font_ids,
        base_size,
        bold,
        italic,
        underline,
        strikeout,
        outline,
        shadow,
        emboss,
        engrave,
        superscript,
        subscript,
        text_color,
        shade_color,
        ratio_percent,
        spacing_percent,
        ratios,
        spacings,
        rel_sizes,
        char_offsets,
        underline_shape,
        underline_color,
        outline_type,
        shadow_type,
        shadow_offset_x,
        shadow_offset_y,
        shadow_color,
        strikeout_shape,
        strikeout_color,
        overline_shape,
        overline_color,
        sym_mark,
        use_font_space,
        use_kerning,
        border_fill_id,
        raw_attr,
        raw_data,
    })
}

fn write_para_shape(w: &mut BinWriter<'_>, ps: &ParaShape) {
    w.var_u16(ps.id);
    w.u8(alignment_code(ps.alignment));
    w.unit(ps.margin_left);
    w.unit(ps.margin_right);
    w.unit(ps.indent);
    w.unit(ps.space_before);
    w.unit(ps.space_after);
    w.u8(line_spacing_kind_code(ps.line_spacing_kind));
    w.var_i32(ps.line_spacing_value);
    w.var_u16(ps.tab_def_id);
    w.var_u16(ps.border_fill_id);
    w.u8(heading_kind_code(ps.heading_kind));
    w.var_u16(ps.heading_id);
    w.u8(ps.heading_level);
    w.bool(ps.keep_with_next);
    w.bool(ps.keep_lines_together);
    w.bool(ps.page_break_before);
    w.u8(ps.break_latin_word.to_hwp5());
    w.bool(ps.break_non_latin_word.to_hwp5_bit());
    w.bool(ps.widow_orphan);
    w.bool(ps.auto_space_ea_en);
    w.bool(ps.auto_space_ea_num);
    w.u8(ps.condense);
    w.bool(ps.snap_to_grid);
    w.bool(ps.font_line_height);
    w.bool(ps.single_line);
    w.bool(ps.suppress_line_numbers);
    w.u8(ps.vertical_align.to_hwp5());
    w.margins(ps.border_spacing);
    w.bool(ps.border_connect);
    w.bool(ps.border_ignore_margin);
    match ps.unit_provenance {
        Some(p) => {
            w.u8(1);
            w.bool(p.indent_is_char);
            w.bool(p.left_is_char);
            w.bool(p.right_is_char);
            w.bool(p.prev_is_char);
            w.bool(p.next_is_char);
        }
        None => w.u8(0),
    }
    w.var_u32(ps.raw_attrs.0);
    w.var_u32(ps.raw_attrs.1);
    w.var_u32(ps.raw_attrs.2);
    w.opt_bytes(&ps.raw_data);
}

fn read_para_shape(r: &mut BinReader<'_>) -> Result<ParaShape, PatchError> {
    let id = r.var_u16()?;
    let alignment = alignment_from_code(r.u8()?)?;
    let margin_left = r.unit()?;
    let margin_right = r.unit()?;
    let indent = r.unit()?;
    let space_before = r.unit()?;
    let space_after = r.unit()?;
    let line_spacing_kind = line_spacing_kind_from_code(r.u8()?)?;
    let line_spacing_value = r.var_i32()?;
    let tab_def_id = r.var_u16()?;
    let border_fill_id = r.var_u16()?;
    let heading_kind = heading_kind_from_code(r.u8()?)?;
    let heading_id = r.var_u16()?;
    let heading_level = r.u8()?;
    let keep_with_next = r.bool()?;
    let keep_lines_together = r.bool()?;
    let page_break_before = r.bool()?;
    let break_latin_word = BreakLatinWord::from_hwp5(r.u8()?);
    let break_non_latin_word = BreakNonLatinWord::from_hwp5_bit(r.bool()?);
    let widow_orphan = r.bool()?;
    let auto_space_ea_en = r.bool()?;
    let auto_space_ea_num = r.bool()?;
    let condense = r.u8()?;
    let snap_to_grid = r.bool()?;
    let font_line_height = r.bool()?;
    let single_line = r.bool()?;
    let suppress_line_numbers = r.bool()?;
    let vertical_align = ParaVerticalAlign::from_hwp5(r.u8()?);
    let border_spacing = r.margins()?;
    let border_connect = r.bool()?;
    let border_ignore_margin = r.bool()?;
    let unit_provenance = if r.bool()? {
        Some(HwpUnitCharProvenance {
            indent_is_char: r.bool()?,
            left_is_char: r.bool()?,
            right_is_char: r.bool()?,
            prev_is_char: r.bool()?,
            next_is_char: r.bool()?,
        })
    } else {
        None
    };
    let raw_attrs = (r.var_u32()?, r.var_u32()?, r.var_u32()?);
    let raw_data = r.opt_bytes()?;
    Ok(ParaShape {
        id,
        alignment,
        margin_left,
        margin_right,
        indent,
        space_before,
        space_after,
        line_spacing_kind,
        line_spacing_value,
        tab_def_id,
        border_fill_id,
        heading_kind,
        heading_id,
        heading_level,
        keep_with_next,
        keep_lines_together,
        page_break_before,
        break_latin_word,
        break_non_latin_word,
        widow_orphan,
        auto_space_ea_en,
        auto_space_ea_num,
        condense,
        snap_to_grid,
        font_line_height,
        single_line,
        suppress_line_numbers,
        vertical_align,
        border_spacing,
        border_connect,
        border_ignore_margin,
        unit_provenance,
        raw_attrs,
        raw_data,
    })
}

fn write_border_edge(w: &mut BinWriter<'_>, e: BorderEdge) {
    w.u8(border_line_kind_code(e.kind));
    w.unit(e.width);
    w.color(e.color);
}

fn read_border_edge(r: &mut BinReader<'_>) -> Result<BorderEdge, PatchError> {
    Ok(BorderEdge {
        kind: border_line_kind_from_code(r.u8()?)?,
        width: r.unit()?,
        color: r.color()?,
    })
}

fn write_border_fill(w: &mut BinWriter<'_>, bf: &BorderFill) {
    w.var_u16(bf.id);
    write_border_edge(w, bf.left);
    write_border_edge(w, bf.right);
    write_border_edge(w, bf.top);
    write_border_edge(w, bf.bottom);
    w.opt_color(bf.background_color);
}

fn read_border_fill(r: &mut BinReader<'_>) -> Result<BorderFill, PatchError> {
    Ok(BorderFill {
        id: r.var_u16()?,
        left: read_border_edge(r)?,
        right: read_border_edge(r)?,
        top: read_border_edge(r)?,
        bottom: read_border_edge(r)?,
        background_color: r.opt_color()?,
    })
}

fn write_style_def(w: &mut BinWriter<'_>, s: &StyleDef) {
    w.var_u16(s.id);
    w.str_ref(&s.name);
    w.str_ref(&s.english_name);
    w.var_u16(s.para_shape_id);
    w.var_u16(s.char_shape_id);
}

fn read_style_def(r: &mut BinReader<'_>) -> Result<StyleDef, PatchError> {
    Ok(StyleDef {
        id: r.var_u16()?,
        name: r.str_ref()?,
        english_name: r.str_ref()?,
        para_shape_id: r.var_u16()?,
        char_shape_id: r.var_u16()?,
    })
}

fn write_tab_def(w: &mut BinWriter<'_>, t: &TabDef) {
    w.var_u16(t.id);
    w.bool(t.auto_tab_left);
    w.bool(t.auto_tab_right);
    w.var_usize(t.stops.len());
    for s in &t.stops {
        w.unit(s.position);
        w.u8(tab_align_code(s.align));
        w.u8(border_line_kind_code(s.leader));
    }
}

fn read_tab_def(r: &mut BinReader<'_>) -> Result<TabDef, PatchError> {
    let id = r.var_u16()?;
    let auto_tab_left = r.bool()?;
    let auto_tab_right = r.bool()?;
    let n = r.var_usize()?;
    let mut stops = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        stops.push(TabStop {
            position: r.unit()?,
            align: tab_align_from_code(r.u8()?)?,
            leader: border_line_kind_from_code(r.u8()?)?,
        });
    }
    Ok(TabDef {
        id,
        auto_tab_left,
        auto_tab_right,
        stops,
    })
}

fn write_numbering_def(w: &mut BinWriter<'_>, nd: &NumberingDef) {
    w.var_u16(nd.id);
    w.var_u16(nd.start);
    w.var_usize(nd.formats.len());
    for f in &nd.formats {
        w.str_ref(f);
    }
}

fn read_numbering_def(r: &mut BinReader<'_>) -> Result<NumberingDef, PatchError> {
    let id = r.var_u16()?;
    let start = r.var_u16()?;
    let n = r.var_usize()?;
    let mut formats = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        formats.push(r.str_ref()?);
    }
    Ok(NumberingDef { id, start, formats })
}

fn write_bullet_def(w: &mut BinWriter<'_>, b: &BulletDef) {
    w.var_u16(b.id);
    w.var_u32(b.glyph as u32);
}

fn read_bullet_def(r: &mut BinReader<'_>) -> Result<BulletDef, PatchError> {
    let id = r.var_u16()?;
    let cp = r.var_u32()?;
    let glyph = char::from_u32(cp)
        .ok_or_else(|| PatchError::CodecError(format!("invalid bullet char {cp:#x}")))?;
    Ok(BulletDef { id, glyph })
}

fn write_bin_data(w: &mut BinWriter<'_>, bd: &BinDataItem) {
    w.var_u16(bd.id);
    w.str_ref(&bd.name);
    w.str_ref(&bd.ext);
    w.bytes(&bd.data);
}

fn read_bin_data(r: &mut BinReader<'_>) -> Result<BinDataItem, PatchError> {
    Ok(BinDataItem {
        id: r.var_u16()?,
        name: r.str_ref()?,
        ext: r.str_ref()?,
        data: r.bytes()?,
    })
}

fn write_page_def(w: &mut BinWriter<'_>, p: &PageDef) {
    w.unit(p.width);
    w.unit(p.height);
    w.bool(p.landscape);
    w.margins(p.margins);
    w.unit(p.header_margin);
    w.unit(p.footer_margin);
    w.unit(p.gutter);
}

fn read_page_def(r: &mut BinReader<'_>) -> Result<PageDef, PatchError> {
    Ok(PageDef {
        width: r.unit()?,
        height: r.unit()?,
        landscape: r.bool()?,
        margins: r.margins()?,
        header_margin: r.unit()?,
        footer_margin: r.unit()?,
        gutter: r.unit()?,
    })
}

fn write_column_def(w: &mut BinWriter<'_>, c: &ColumnDef) {
    w.var_u16(c.count);
    w.unit(c.gap);
    w.bool(c.same_width);
    w.bool(c.separator_line);
}

fn read_column_def(r: &mut BinReader<'_>) -> Result<ColumnDef, PatchError> {
    Ok(ColumnDef {
        count: r.var_u16()?,
        gap: r.unit()?,
        same_width: r.bool()?,
        separator_line: r.bool()?,
    })
}

fn write_line_seg(w: &mut BinWriter<'_>, s: &LineSeg) {
    w.var_u32(s.text_start_pos);
    w.unit(s.vpos);
    w.unit(s.line_height);
    w.unit(s.text_height);
    w.unit(s.baseline_distance);
    w.unit(s.line_spacing);
    w.unit(s.column_start_x);
    w.unit(s.segment_width);
    w.var_u32(s.flags);
}

fn read_line_seg(r: &mut BinReader<'_>) -> Result<LineSeg, PatchError> {
    Ok(LineSeg {
        text_start_pos: r.var_u32()?,
        vpos: r.unit()?,
        line_height: r.unit()?,
        text_height: r.unit()?,
        baseline_distance: r.unit()?,
        line_spacing: r.unit()?,
        column_start_x: r.unit()?,
        segment_width: r.unit()?,
        flags: r.var_u32()?,
    })
}

fn write_table_props(w: &mut BinWriter<'_>, p: &TablePropsSnapshot) {
    w.var_u32(p.id);
    w.var_u16(p.row_count);
    w.var_u16(p.col_count);
    w.unit(p.width);
    w.unit(p.height);
    w.unit(p.cell_spacing);
    w.u8(table_page_break_code(p.page_break));
    w.bool(p.repeat_header);
    w.bool(p.treat_as_char);
    w.u8(wrap_mode_code(p.wrap_mode));
    w.margins(p.outer_margin);
    w.var_u16(p.border_fill_id);
}

fn read_table_props(r: &mut BinReader<'_>) -> Result<TablePropsSnapshot, PatchError> {
    Ok(TablePropsSnapshot {
        id: r.var_u32()?,
        row_count: r.var_u16()?,
        col_count: r.var_u16()?,
        width: r.unit()?,
        height: r.unit()?,
        cell_spacing: r.unit()?,
        page_break: table_page_break_from_code(r.u8()?)?,
        repeat_header: r.bool()?,
        treat_as_char: r.bool()?,
        wrap_mode: wrap_mode_from_code(r.u8()?)?,
        outer_margin: r.margins()?,
        border_fill_id: r.var_u16()?,
    })
}

fn write_table_cell(w: &mut BinWriter<'_>, c: &TableCell) {
    w.var_u16(c.col);
    w.var_u16(c.row);
    w.var_u16(c.col_span);
    w.var_u16(c.row_span);
    w.unit(c.width);
    w.unit(c.height);
    w.var_u16(c.border_fill_id);
    w.margins(c.margin);
    w.u8(vertical_align_code(c.vertical_align));
    w.bool(c.is_header);
    w.opt_str_ref(&c.formula);
    w.var_usize(c.paragraphs.len());
    for p in &c.paragraphs {
        write_paragraph(w, p);
    }
}

fn read_table_cell(r: &mut BinReader<'_>) -> Result<TableCell, PatchError> {
    let col = r.var_u16()?;
    let row = r.var_u16()?;
    let col_span = r.var_u16()?;
    let row_span = r.var_u16()?;
    let width = r.unit()?;
    let height = r.unit()?;
    let border_fill_id = r.var_u16()?;
    let margin = r.margins()?;
    let vertical_align = vertical_align_from_code(r.u8()?)?;
    let is_header = r.bool()?;
    let formula = r.opt_str_ref()?;
    let pn = r.var_usize()?;
    let mut paragraphs = Vec::with_capacity(pn.min(256));
    for _ in 0..pn {
        paragraphs.push(read_paragraph(r)?);
    }
    Ok(TableCell {
        col,
        row,
        col_span,
        row_span,
        width,
        height,
        border_fill_id,
        margin,
        vertical_align,
        is_header,
        formula,
        paragraphs,
    })
}

fn write_table_row(w: &mut BinWriter<'_>, row: &TableRow) {
    w.var_usize(row.cells.len());
    for c in &row.cells {
        write_table_cell(w, c);
    }
}

fn read_table_row(r: &mut BinReader<'_>) -> Result<TableRow, PatchError> {
    let n = r.var_usize()?;
    let mut cells = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        cells.push(read_table_cell(r)?);
    }
    Ok(TableRow { cells })
}

fn write_table(w: &mut BinWriter<'_>, t: &Table) {
    write_table_props(w, &TablePropsSnapshot::from_table(t));
    w.var_usize(t.rows.len());
    for row in &t.rows {
        write_table_row(w, row);
    }
}

fn read_table(r: &mut BinReader<'_>) -> Result<Table, PatchError> {
    let p = read_table_props(r)?;
    let rn = r.var_usize()?;
    let mut rows = Vec::with_capacity(rn.min(1024));
    for _ in 0..rn {
        rows.push(read_table_row(r)?);
    }
    Ok(Table {
        id: p.id,
        row_count: p.row_count,
        col_count: p.col_count,
        width: p.width,
        height: p.height,
        cell_spacing: p.cell_spacing,
        page_break: p.page_break,
        repeat_header: p.repeat_header,
        treat_as_char: p.treat_as_char,
        wrap_mode: p.wrap_mode,
        outer_margin: p.outer_margin,
        border_fill_id: p.border_fill_id,
        rows,
    })
}

fn write_inline_control(w: &mut BinWriter<'_>, ctrl: &InlineControl) {
    match ctrl {
        InlineControl::Table(t) => {
            w.u8(1);
            write_table(w, t);
        }
        InlineControl::Equation(eq) => {
            w.u8(2);
            w.str_ref(&eq.script);
            w.unit(eq.base_size);
            w.color(eq.color);
            w.unit(eq.width);
            w.unit(eq.height);
            w.bool(eq.treat_as_char);
        }
        InlineControl::Picture(pic) => {
            w.u8(3);
            w.var_u16(pic.bin_item_id);
            w.unit(pic.width);
            w.unit(pic.height);
            w.bool(pic.treat_as_char);
            w.u8(wrap_mode_code(pic.wrap_mode));
            w.str_ref(&pic.alt_text);
        }
        InlineControl::Shape(sh) => {
            w.u8(4);
            let k = match sh.kind {
                ShapeKind::Rectangle => 0,
                ShapeKind::Ellipse => 1,
                ShapeKind::Line => 2,
                ShapeKind::Polygon => 3,
                ShapeKind::Arc => 4,
                ShapeKind::Curve => 5,
            };
            w.u8(k);
            w.unit(sh.width);
            w.unit(sh.height);
            w.unit(sh.x_offset);
            w.unit(sh.y_offset);
            w.color(sh.stroke_color);
            w.unit(sh.stroke_width);
            w.opt_color(sh.fill_color);
            w.var_usize(sh.points.len());
            for &(x, y) in &sh.points {
                w.unit(x);
                w.unit(y);
            }
            w.bool(sh.treat_as_char);
            w.u8(wrap_mode_code(sh.wrap_mode));
            w.var_usize(sh.paragraphs.len());
            for p in &sh.paragraphs {
                write_paragraph(w, p);
            }
        }
        InlineControl::TextBox(tb) => {
            w.u8(5);
            w.unit(tb.width);
            w.unit(tb.height);
            w.var_u16(tb.border_fill_id);
            w.bool(tb.treat_as_char);
            w.u8(wrap_mode_code(tb.wrap_mode));
            w.var_usize(tb.paragraphs.len());
            for p in &tb.paragraphs {
                write_paragraph(w, p);
            }
        }
        InlineControl::Field(f) => {
            w.u8(6);
            match &f.kind {
                FieldKind::ClickHere => w.u8(0),
                FieldKind::Hyperlink => w.u8(1),
                FieldKind::Bookmark => w.u8(2),
                FieldKind::Formula => w.u8(3),
                FieldKind::Date => w.u8(4),
                FieldKind::PageNum => w.u8(5),
                FieldKind::Unknown(s) => {
                    w.u8(6);
                    w.str_ref(s);
                }
            }
            w.str_ref(&f.name);
            w.str_ref(&f.command);
            w.str_ref(&f.instruction);
            w.str_ref(&f.text);
        }
        InlineControl::Footnote(note) => {
            w.u8(7);
            w.var_u16(note.number);
            w.bool(note.is_endnote);
            w.var_usize(note.paragraphs.len());
            for p in &note.paragraphs {
                write_paragraph(w, p);
            }
        }
        InlineControl::Chart(ch) => {
            w.u8(8);
            w.str_ref(&ch.title);
            let k = match ch.kind {
                ChartKind::Column => 0,
                ChartKind::Bar => 1,
                ChartKind::Line => 2,
                ChartKind::Pie => 3,
            };
            w.u8(k);
            w.var_usize(ch.categories.len());
            for cat in &ch.categories {
                w.str_ref(cat);
            }
            w.var_usize(ch.series.len());
            for s in &ch.series {
                w.str_ref(&s.name);
                w.var_usize(s.values.len());
                for &v in &s.values {
                    w.f64(v);
                }
                w.opt_color(s.color);
            }
            w.unit(ch.width);
            w.unit(ch.height);
        }
        InlineControl::Emf(emf) => {
            w.u8(9);
            w.var_u16(emf.bin_item_id);
            w.unit(emf.width);
            w.unit(emf.height);
        }
        InlineControl::Tab => w.u8(10),
        InlineControl::LineBreak => w.u8(11),
        InlineControl::PageBreak => w.u8(12),
        InlineControl::ColumnBreak => w.u8(13),
    }
}

fn read_inline_control(r: &mut BinReader<'_>) -> Result<InlineControl, PatchError> {
    match r.u8()? {
        1 => Ok(InlineControl::Table(Box::new(read_table(r)?))),
        2 => Ok(InlineControl::Equation(EquationObject {
            script: r.str_ref()?,
            base_size: r.unit()?,
            color: r.color()?,
            width: r.unit()?,
            height: r.unit()?,
            treat_as_char: r.bool()?,
        })),
        3 => Ok(InlineControl::Picture(PictureObject {
            bin_item_id: r.var_u16()?,
            width: r.unit()?,
            height: r.unit()?,
            treat_as_char: r.bool()?,
            wrap_mode: wrap_mode_from_code(r.u8()?)?,
            alt_text: r.str_ref()?,
        })),
        4 => {
            let kind = match r.u8()? {
                0 => ShapeKind::Rectangle,
                1 => ShapeKind::Ellipse,
                2 => ShapeKind::Line,
                3 => ShapeKind::Polygon,
                4 => ShapeKind::Arc,
                5 => ShapeKind::Curve,
                other => return Err(PatchError::CodecError(format!("invalid ShapeKind {other}"))),
            };
            let width = r.unit()?;
            let height = r.unit()?;
            let x_offset = r.unit()?;
            let y_offset = r.unit()?;
            let stroke_color = r.color()?;
            let stroke_width = r.unit()?;
            let fill_color = r.opt_color()?;
            let pt_n = r.var_usize()?;
            let mut points = Vec::with_capacity(pt_n.min(1024));
            for _ in 0..pt_n {
                points.push((r.unit()?, r.unit()?));
            }
            let treat_as_char = r.bool()?;
            let wrap_mode = wrap_mode_from_code(r.u8()?)?;
            let pn = r.var_usize()?;
            let mut paragraphs = Vec::with_capacity(pn.min(256));
            for _ in 0..pn {
                paragraphs.push(read_paragraph(r)?);
            }
            Ok(InlineControl::Shape(Box::new(ShapeObject {
                kind,
                width,
                height,
                x_offset,
                y_offset,
                stroke_color,
                stroke_width,
                fill_color,
                points,
                treat_as_char,
                wrap_mode,
                paragraphs,
            })))
        }
        5 => {
            let width = r.unit()?;
            let height = r.unit()?;
            let border_fill_id = r.var_u16()?;
            let treat_as_char = r.bool()?;
            let wrap_mode = wrap_mode_from_code(r.u8()?)?;
            let pn = r.var_usize()?;
            let mut paragraphs = Vec::with_capacity(pn.min(256));
            for _ in 0..pn {
                paragraphs.push(read_paragraph(r)?);
            }
            Ok(InlineControl::TextBox(Box::new(TextBoxObject {
                width,
                height,
                border_fill_id,
                treat_as_char,
                wrap_mode,
                paragraphs,
            })))
        }
        6 => {
            let kind = match r.u8()? {
                0 => FieldKind::ClickHere,
                1 => FieldKind::Hyperlink,
                2 => FieldKind::Bookmark,
                3 => FieldKind::Formula,
                4 => FieldKind::Date,
                5 => FieldKind::PageNum,
                6 => FieldKind::Unknown(r.str_ref()?),
                other => return Err(PatchError::CodecError(format!("invalid FieldKind {other}"))),
            };
            Ok(InlineControl::Field(FieldControl {
                kind,
                name: r.str_ref()?,
                command: r.str_ref()?,
                instruction: r.str_ref()?,
                text: r.str_ref()?,
            }))
        }
        7 => {
            let number = r.var_u16()?;
            let is_endnote = r.bool()?;
            let pn = r.var_usize()?;
            let mut paragraphs = Vec::with_capacity(pn.min(256));
            for _ in 0..pn {
                paragraphs.push(read_paragraph(r)?);
            }
            Ok(InlineControl::Footnote(Box::new(FootnoteObject {
                number,
                is_endnote,
                paragraphs,
            })))
        }
        8 => {
            let title = r.str_ref()?;
            let kind = match r.u8()? {
                0 => ChartKind::Column,
                1 => ChartKind::Bar,
                2 => ChartKind::Line,
                3 => ChartKind::Pie,
                other => return Err(PatchError::CodecError(format!("invalid ChartKind {other}"))),
            };
            let cn = r.var_usize()?;
            let mut categories = Vec::with_capacity(cn.min(256));
            for _ in 0..cn {
                categories.push(r.str_ref()?);
            }
            let sn = r.var_usize()?;
            let mut series = Vec::with_capacity(sn.min(256));
            for _ in 0..sn {
                let name = r.str_ref()?;
                let vn = r.var_usize()?;
                let mut values = Vec::with_capacity(vn.min(1024));
                for _ in 0..vn {
                    values.push(r.f64()?);
                }
                let color = r.opt_color()?;
                series.push(ChartSeries {
                    name,
                    values,
                    color,
                });
            }
            Ok(InlineControl::Chart(Box::new(ChartObject {
                title,
                kind,
                categories,
                series,
                width: r.unit()?,
                height: r.unit()?,
            })))
        }
        9 => Ok(InlineControl::Emf(EmfObject {
            bin_item_id: r.var_u16()?,
            width: r.unit()?,
            height: r.unit()?,
        })),
        10 => Ok(InlineControl::Tab),
        11 => Ok(InlineControl::LineBreak),
        12 => Ok(InlineControl::PageBreak),
        13 => Ok(InlineControl::ColumnBreak),
        other => Err(PatchError::CodecError(format!(
            "invalid InlineControl tag {other}"
        ))),
    }
}

fn write_run(w: &mut BinWriter<'_>, run: &Run) {
    w.var_u16(run.char_shape_id);
    w.str_ref(&run.text);
    match &run.control {
        Some(ctrl) => {
            w.u8(1);
            write_inline_control(w, ctrl);
        }
        None => w.u8(0),
    }
}

fn read_run(r: &mut BinReader<'_>) -> Result<Run, PatchError> {
    let char_shape_id = r.var_u16()?;
    let text = r.str_ref()?;
    let control = if r.bool()? {
        Some(read_inline_control(r)?)
    } else {
        None
    };
    Ok(Run {
        char_shape_id,
        text,
        control,
    })
}

fn write_paragraph(w: &mut BinWriter<'_>, p: &Paragraph) {
    w.var_u32(p.id);
    w.var_u16(p.para_shape_id);
    w.var_u16(p.style_id);
    w.bool(p.page_break);
    w.bool(p.column_break);
    w.var_usize(p.runs.len());
    for run in &p.runs {
        write_run(w, run);
    }
    w.var_usize(p.line_segs.len());
    for seg in &p.line_segs {
        write_line_seg(w, seg);
    }
}

fn read_paragraph(r: &mut BinReader<'_>) -> Result<Paragraph, PatchError> {
    let id = r.var_u32()?;
    let para_shape_id = r.var_u16()?;
    let style_id = r.var_u16()?;
    let page_break = r.bool()?;
    let column_break = r.bool()?;
    let rn = r.var_usize()?;
    let mut runs = Vec::with_capacity(rn.min(1024));
    for _ in 0..rn {
        runs.push(read_run(r)?);
    }
    let ln = r.var_usize()?;
    let mut line_segs = Vec::with_capacity(ln.min(1024));
    for _ in 0..ln {
        line_segs.push(read_line_seg(r)?);
    }
    Ok(Paragraph {
        id,
        para_shape_id,
        style_id,
        page_break,
        column_break,
        runs,
        line_segs,
    })
}

fn write_header_footer(w: &mut BinWriter<'_>, hf: &HeaderFooter) {
    w.bool(hf.is_footer);
    w.u8(apply_target_code(hf.target));
    w.var_usize(hf.paragraphs.len());
    for p in &hf.paragraphs {
        write_paragraph(w, p);
    }
}

fn read_header_footer(r: &mut BinReader<'_>) -> Result<HeaderFooter, PatchError> {
    let is_footer = r.bool()?;
    let target = apply_target_from_code(r.u8()?)?;
    let pn = r.var_usize()?;
    let mut paragraphs = Vec::with_capacity(pn.min(256));
    for _ in 0..pn {
        paragraphs.push(read_paragraph(r)?);
    }
    Ok(HeaderFooter {
        is_footer,
        target,
        paragraphs,
    })
}

fn write_master_page(w: &mut BinWriter<'_>, mp: &MasterPage) {
    w.u8(apply_target_code(mp.target));
    w.bool(mp.overlap);
    w.bool(mp.is_extension);
    w.var_usize(mp.paragraphs.len());
    for p in &mp.paragraphs {
        write_paragraph(w, p);
    }
}

fn read_master_page(r: &mut BinReader<'_>) -> Result<MasterPage, PatchError> {
    let target = apply_target_from_code(r.u8()?)?;
    let overlap = r.bool()?;
    let is_extension = r.bool()?;
    let pn = r.var_usize()?;
    let mut paragraphs = Vec::with_capacity(pn.min(256));
    for _ in 0..pn {
        paragraphs.push(read_paragraph(r)?);
    }
    Ok(MasterPage {
        target,
        overlap,
        is_extension,
        paragraphs,
    })
}

fn write_section(w: &mut BinWriter<'_>, s: &Section) {
    w.var_usize(s.index);
    write_page_def(w, &s.page_def);
    write_column_def(w, &s.column_def);
    w.u8(vertical_mode_code(s.vertical_mode));
    w.var_usize(s.headers.len());
    for h in &s.headers {
        write_header_footer(w, h);
    }
    w.var_usize(s.footers.len());
    for f in &s.footers {
        write_header_footer(w, f);
    }
    w.var_usize(s.master_pages.len());
    for m in &s.master_pages {
        write_master_page(w, m);
    }
    w.var_usize(s.paragraphs.len());
    for p in &s.paragraphs {
        write_paragraph(w, p);
    }
}

fn read_section(r: &mut BinReader<'_>) -> Result<Section, PatchError> {
    let index = r.var_usize()?;
    let page_def = read_page_def(r)?;
    let column_def = read_column_def(r)?;
    let vertical_mode = vertical_mode_from_code(r.u8()?)?;
    let hn = r.var_usize()?;
    let mut headers = Vec::with_capacity(hn.min(64));
    for _ in 0..hn {
        headers.push(read_header_footer(r)?);
    }
    let fn_len = r.var_usize()?;
    let mut footers = Vec::with_capacity(fn_len.min(64));
    for _ in 0..fn_len {
        footers.push(read_header_footer(r)?);
    }
    let mn = r.var_usize()?;
    let mut master_pages = Vec::with_capacity(mn.min(64));
    for _ in 0..mn {
        master_pages.push(read_master_page(r)?);
    }
    let pn = r.var_usize()?;
    let mut paragraphs = Vec::with_capacity(pn.min(4096));
    for _ in 0..pn {
        paragraphs.push(read_paragraph(r)?);
    }
    Ok(Section {
        index,
        page_def,
        column_def,
        vertical_mode,
        headers,
        footers,
        master_pages,
        paragraphs,
    })
}

fn write_cs_field_delta(w: &mut BinWriter<'_>, d: &CharShapeFieldDelta) {
    match d {
        CharShapeFieldDelta::Id { old, new } => {
            w.u8(0);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        CharShapeFieldDelta::FontIds { old, new } => {
            w.u8(1);
            for &v in old {
                w.var_u16(v);
            }
            for &v in new {
                w.var_u16(v);
            }
        }
        CharShapeFieldDelta::BaseSize { old, new } => {
            w.u8(2);
            w.unit(*old);
            w.unit(*new);
        }
        CharShapeFieldDelta::Bold { old, new } => {
            w.u8(3);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Italic { old, new } => {
            w.u8(4);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Underline { old, new } => {
            w.u8(5);
            w.u8(underline_code(*old));
            w.u8(underline_code(*new));
        }
        CharShapeFieldDelta::Strikeout { old, new } => {
            w.u8(6);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Outline { old, new } => {
            w.u8(7);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Shadow { old, new } => {
            w.u8(8);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Emboss { old, new } => {
            w.u8(9);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Engrave { old, new } => {
            w.u8(10);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Superscript { old, new } => {
            w.u8(11);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::Subscript { old, new } => {
            w.u8(12);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::TextColor { old, new } => {
            w.u8(13);
            w.color(*old);
            w.color(*new);
        }
        CharShapeFieldDelta::ShadeColor { old, new } => {
            w.u8(14);
            w.opt_color(*old);
            w.opt_color(*new);
        }
        CharShapeFieldDelta::RatioPercent { old, new } => {
            w.u8(15);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        CharShapeFieldDelta::SpacingPercent { old, new } => {
            w.u8(16);
            w.var_i16(*old);
            w.var_i16(*new);
        }
        CharShapeFieldDelta::Ratios { old, new } => {
            w.u8(17);
            w.out.extend_from_slice(old);
            w.out.extend_from_slice(new);
        }
        CharShapeFieldDelta::Spacings { old, new } => {
            w.u8(18);
            for &v in old {
                w.i8(v);
            }
            for &v in new {
                w.i8(v);
            }
        }
        CharShapeFieldDelta::RelSizes { old, new } => {
            w.u8(19);
            w.out.extend_from_slice(old);
            w.out.extend_from_slice(new);
        }
        CharShapeFieldDelta::CharOffsets { old, new } => {
            w.u8(20);
            for &v in old {
                w.i8(v);
            }
            for &v in new {
                w.i8(v);
            }
        }
        CharShapeFieldDelta::UnderlineShape { old, new } => {
            w.u8(21);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::UnderlineColor { old, new } => {
            w.u8(22);
            w.color(*old);
            w.color(*new);
        }
        CharShapeFieldDelta::OutlineType { old, new } => {
            w.u8(23);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::ShadowType { old, new } => {
            w.u8(24);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::ShadowOffsetX { old, new } => {
            w.u8(25);
            w.i8(*old);
            w.i8(*new);
        }
        CharShapeFieldDelta::ShadowOffsetY { old, new } => {
            w.u8(26);
            w.i8(*old);
            w.i8(*new);
        }
        CharShapeFieldDelta::ShadowColor { old, new } => {
            w.u8(27);
            w.color(*old);
            w.color(*new);
        }
        CharShapeFieldDelta::StrikeoutShape { old, new } => {
            w.u8(28);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::StrikeoutColor { old, new } => {
            w.u8(29);
            w.color(*old);
            w.color(*new);
        }
        CharShapeFieldDelta::OverlineShape { old, new } => {
            w.u8(30);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::OverlineColor { old, new } => {
            w.u8(31);
            w.color(*old);
            w.color(*new);
        }
        CharShapeFieldDelta::SymMark { old, new } => {
            w.u8(32);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        CharShapeFieldDelta::UseFontSpace { old, new } => {
            w.u8(33);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::UseKerning { old, new } => {
            w.u8(34);
            w.bool(*old);
            w.bool(*new);
        }
        CharShapeFieldDelta::BorderFillId { old, new } => {
            w.u8(35);
            for v in [old, new] {
                match v {
                    Some(id) => {
                        w.u8(1);
                        w.var_u16(*id);
                    }
                    None => w.u8(0),
                }
            }
        }
        CharShapeFieldDelta::RawAttr { old, new } => {
            w.u8(36);
            w.var_u32(*old);
            w.var_u32(*new);
        }
        CharShapeFieldDelta::RawData { old, new } => {
            w.u8(37);
            w.opt_bytes(old);
            w.opt_bytes(new);
        }
    }
}

fn read_cs_field_delta(r: &mut BinReader<'_>) -> Result<CharShapeFieldDelta, PatchError> {
    match r.u8()? {
        0 => Ok(CharShapeFieldDelta::Id {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        1 => {
            let mut old = [0u16; 7];
            let mut new = [0u16; 7];
            for s in &mut old {
                *s = r.var_u16()?;
            }
            for s in &mut new {
                *s = r.var_u16()?;
            }
            Ok(CharShapeFieldDelta::FontIds { old, new })
        }
        2 => Ok(CharShapeFieldDelta::BaseSize {
            old: r.unit()?,
            new: r.unit()?,
        }),
        3 => Ok(CharShapeFieldDelta::Bold {
            old: r.bool()?,
            new: r.bool()?,
        }),
        4 => Ok(CharShapeFieldDelta::Italic {
            old: r.bool()?,
            new: r.bool()?,
        }),
        5 => Ok(CharShapeFieldDelta::Underline {
            old: underline_from_code(r.u8()?)?,
            new: underline_from_code(r.u8()?)?,
        }),
        6 => Ok(CharShapeFieldDelta::Strikeout {
            old: r.bool()?,
            new: r.bool()?,
        }),
        7 => Ok(CharShapeFieldDelta::Outline {
            old: r.bool()?,
            new: r.bool()?,
        }),
        8 => Ok(CharShapeFieldDelta::Shadow {
            old: r.bool()?,
            new: r.bool()?,
        }),
        9 => Ok(CharShapeFieldDelta::Emboss {
            old: r.bool()?,
            new: r.bool()?,
        }),
        10 => Ok(CharShapeFieldDelta::Engrave {
            old: r.bool()?,
            new: r.bool()?,
        }),
        11 => Ok(CharShapeFieldDelta::Superscript {
            old: r.bool()?,
            new: r.bool()?,
        }),
        12 => Ok(CharShapeFieldDelta::Subscript {
            old: r.bool()?,
            new: r.bool()?,
        }),
        13 => Ok(CharShapeFieldDelta::TextColor {
            old: r.color()?,
            new: r.color()?,
        }),
        14 => Ok(CharShapeFieldDelta::ShadeColor {
            old: r.opt_color()?,
            new: r.opt_color()?,
        }),
        15 => Ok(CharShapeFieldDelta::RatioPercent {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        16 => Ok(CharShapeFieldDelta::SpacingPercent {
            old: r.var_i16()?,
            new: r.var_i16()?,
        }),
        17 => {
            let mut old = [0u8; 7];
            let mut new = [0u8; 7];
            old.copy_from_slice(r.take_exact(7)?);
            new.copy_from_slice(r.take_exact(7)?);
            Ok(CharShapeFieldDelta::Ratios { old, new })
        }
        18 => {
            let mut old = [0i8; 7];
            let mut new = [0i8; 7];
            for s in &mut old {
                *s = r.i8()?;
            }
            for s in &mut new {
                *s = r.i8()?;
            }
            Ok(CharShapeFieldDelta::Spacings { old, new })
        }
        19 => {
            let mut old = [0u8; 7];
            let mut new = [0u8; 7];
            old.copy_from_slice(r.take_exact(7)?);
            new.copy_from_slice(r.take_exact(7)?);
            Ok(CharShapeFieldDelta::RelSizes { old, new })
        }
        20 => {
            let mut old = [0i8; 7];
            let mut new = [0i8; 7];
            for s in &mut old {
                *s = r.i8()?;
            }
            for s in &mut new {
                *s = r.i8()?;
            }
            Ok(CharShapeFieldDelta::CharOffsets { old, new })
        }
        21 => Ok(CharShapeFieldDelta::UnderlineShape {
            old: BorderLineStyle::from_hwp5(r.u8()?),
            new: BorderLineStyle::from_hwp5(r.u8()?),
        }),
        22 => Ok(CharShapeFieldDelta::UnderlineColor {
            old: r.color()?,
            new: r.color()?,
        }),
        23 => Ok(CharShapeFieldDelta::OutlineType {
            old: OutlineType::from_hwp5(r.u8()?),
            new: OutlineType::from_hwp5(r.u8()?),
        }),
        24 => Ok(CharShapeFieldDelta::ShadowType {
            old: ShadowType::from_hwp5(r.u8()?),
            new: ShadowType::from_hwp5(r.u8()?),
        }),
        25 => Ok(CharShapeFieldDelta::ShadowOffsetX {
            old: r.i8()?,
            new: r.i8()?,
        }),
        26 => Ok(CharShapeFieldDelta::ShadowOffsetY {
            old: r.i8()?,
            new: r.i8()?,
        }),
        27 => Ok(CharShapeFieldDelta::ShadowColor {
            old: r.color()?,
            new: r.color()?,
        }),
        28 => Ok(CharShapeFieldDelta::StrikeoutShape {
            old: BorderLineStyle::from_hwp5(r.u8()?),
            new: BorderLineStyle::from_hwp5(r.u8()?),
        }),
        29 => Ok(CharShapeFieldDelta::StrikeoutColor {
            old: r.color()?,
            new: r.color()?,
        }),
        30 => Ok(CharShapeFieldDelta::OverlineShape {
            old: BorderLineStyle::from_hwp5(r.u8()?),
            new: BorderLineStyle::from_hwp5(r.u8()?),
        }),
        31 => Ok(CharShapeFieldDelta::OverlineColor {
            old: r.color()?,
            new: r.color()?,
        }),
        32 => Ok(CharShapeFieldDelta::SymMark {
            old: SymMark::from_hwp5(r.u8()?),
            new: SymMark::from_hwp5(r.u8()?),
        }),
        33 => Ok(CharShapeFieldDelta::UseFontSpace {
            old: r.bool()?,
            new: r.bool()?,
        }),
        34 => Ok(CharShapeFieldDelta::UseKerning {
            old: r.bool()?,
            new: r.bool()?,
        }),
        35 => {
            let old = if r.bool()? { Some(r.var_u16()?) } else { None };
            let new = if r.bool()? { Some(r.var_u16()?) } else { None };
            Ok(CharShapeFieldDelta::BorderFillId { old, new })
        }
        36 => Ok(CharShapeFieldDelta::RawAttr {
            old: r.var_u32()?,
            new: r.var_u32()?,
        }),
        37 => Ok(CharShapeFieldDelta::RawData {
            old: r.opt_bytes()?,
            new: r.opt_bytes()?,
        }),
        other => Err(PatchError::CodecError(format!(
            "invalid CharShapeFieldDelta tag {other}"
        ))),
    }
}

fn write_ps_field_delta(w: &mut BinWriter<'_>, d: &ParaShapeFieldDelta) {
    match d {
        ParaShapeFieldDelta::Id { old, new } => {
            w.u8(0);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        ParaShapeFieldDelta::Alignment { old, new } => {
            w.u8(1);
            w.u8(alignment_code(*old));
            w.u8(alignment_code(*new));
        }
        ParaShapeFieldDelta::MarginLeft { old, new } => {
            w.u8(2);
            w.unit(*old);
            w.unit(*new);
        }
        ParaShapeFieldDelta::MarginRight { old, new } => {
            w.u8(3);
            w.unit(*old);
            w.unit(*new);
        }
        ParaShapeFieldDelta::Indent { old, new } => {
            w.u8(4);
            w.unit(*old);
            w.unit(*new);
        }
        ParaShapeFieldDelta::SpaceBefore { old, new } => {
            w.u8(5);
            w.unit(*old);
            w.unit(*new);
        }
        ParaShapeFieldDelta::SpaceAfter { old, new } => {
            w.u8(6);
            w.unit(*old);
            w.unit(*new);
        }
        ParaShapeFieldDelta::LineSpacingKind { old, new } => {
            w.u8(7);
            w.u8(line_spacing_kind_code(*old));
            w.u8(line_spacing_kind_code(*new));
        }
        ParaShapeFieldDelta::LineSpacingValue { old, new } => {
            w.u8(8);
            w.var_i32(*old);
            w.var_i32(*new);
        }
        ParaShapeFieldDelta::TabDefId { old, new } => {
            w.u8(9);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        ParaShapeFieldDelta::BorderFillId { old, new } => {
            w.u8(10);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        ParaShapeFieldDelta::HeadingKind { old, new } => {
            w.u8(11);
            w.u8(heading_kind_code(*old));
            w.u8(heading_kind_code(*new));
        }
        ParaShapeFieldDelta::HeadingId { old, new } => {
            w.u8(12);
            w.var_u16(*old);
            w.var_u16(*new);
        }
        ParaShapeFieldDelta::HeadingLevel { old, new } => {
            w.u8(13);
            w.u8(*old);
            w.u8(*new);
        }
        ParaShapeFieldDelta::KeepWithNext { old, new } => {
            w.u8(14);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::KeepLinesTogether { old, new } => {
            w.u8(15);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::PageBreakBefore { old, new } => {
            w.u8(16);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::BreakLatinWord { old, new } => {
            w.u8(17);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        ParaShapeFieldDelta::BreakNonLatinWord { old, new } => {
            w.u8(18);
            w.bool(old.to_hwp5_bit());
            w.bool(new.to_hwp5_bit());
        }
        ParaShapeFieldDelta::WidowOrphan { old, new } => {
            w.u8(19);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::AutoSpaceEaEn { old, new } => {
            w.u8(20);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::AutoSpaceEaNum { old, new } => {
            w.u8(21);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::Condense { old, new } => {
            w.u8(22);
            w.u8(*old);
            w.u8(*new);
        }
        ParaShapeFieldDelta::SnapToGrid { old, new } => {
            w.u8(23);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::FontLineHeight { old, new } => {
            w.u8(24);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::SingleLine { old, new } => {
            w.u8(25);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::SuppressLineNumbers { old, new } => {
            w.u8(26);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::VerticalAlign { old, new } => {
            w.u8(27);
            w.u8(old.to_hwp5());
            w.u8(new.to_hwp5());
        }
        ParaShapeFieldDelta::BorderSpacing { old, new } => {
            w.u8(28);
            w.margins(*old);
            w.margins(*new);
        }
        ParaShapeFieldDelta::BorderConnect { old, new } => {
            w.u8(29);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::BorderIgnoreMargin { old, new } => {
            w.u8(30);
            w.bool(*old);
            w.bool(*new);
        }
        ParaShapeFieldDelta::UnitProvenance { old, new } => {
            w.u8(31);
            for item in [old, new] {
                match item {
                    Some(p) => {
                        w.u8(1);
                        w.bool(p.indent_is_char);
                        w.bool(p.left_is_char);
                        w.bool(p.right_is_char);
                        w.bool(p.prev_is_char);
                        w.bool(p.next_is_char);
                    }
                    None => w.u8(0),
                }
            }
        }
        ParaShapeFieldDelta::RawAttrs { old, new } => {
            w.u8(32);
            w.var_u32(old.0);
            w.var_u32(old.1);
            w.var_u32(old.2);
            w.var_u32(new.0);
            w.var_u32(new.1);
            w.var_u32(new.2);
        }
        ParaShapeFieldDelta::RawData { old, new } => {
            w.u8(33);
            w.opt_bytes(old);
            w.opt_bytes(new);
        }
    }
}

fn read_ps_field_delta(r: &mut BinReader<'_>) -> Result<ParaShapeFieldDelta, PatchError> {
    match r.u8()? {
        0 => Ok(ParaShapeFieldDelta::Id {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        1 => Ok(ParaShapeFieldDelta::Alignment {
            old: alignment_from_code(r.u8()?)?,
            new: alignment_from_code(r.u8()?)?,
        }),
        2 => Ok(ParaShapeFieldDelta::MarginLeft {
            old: r.unit()?,
            new: r.unit()?,
        }),
        3 => Ok(ParaShapeFieldDelta::MarginRight {
            old: r.unit()?,
            new: r.unit()?,
        }),
        4 => Ok(ParaShapeFieldDelta::Indent {
            old: r.unit()?,
            new: r.unit()?,
        }),
        5 => Ok(ParaShapeFieldDelta::SpaceBefore {
            old: r.unit()?,
            new: r.unit()?,
        }),
        6 => Ok(ParaShapeFieldDelta::SpaceAfter {
            old: r.unit()?,
            new: r.unit()?,
        }),
        7 => Ok(ParaShapeFieldDelta::LineSpacingKind {
            old: line_spacing_kind_from_code(r.u8()?)?,
            new: line_spacing_kind_from_code(r.u8()?)?,
        }),
        8 => Ok(ParaShapeFieldDelta::LineSpacingValue {
            old: r.var_i32()?,
            new: r.var_i32()?,
        }),
        9 => Ok(ParaShapeFieldDelta::TabDefId {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        10 => Ok(ParaShapeFieldDelta::BorderFillId {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        11 => Ok(ParaShapeFieldDelta::HeadingKind {
            old: heading_kind_from_code(r.u8()?)?,
            new: heading_kind_from_code(r.u8()?)?,
        }),
        12 => Ok(ParaShapeFieldDelta::HeadingId {
            old: r.var_u16()?,
            new: r.var_u16()?,
        }),
        13 => Ok(ParaShapeFieldDelta::HeadingLevel {
            old: r.u8()?,
            new: r.u8()?,
        }),
        14 => Ok(ParaShapeFieldDelta::KeepWithNext {
            old: r.bool()?,
            new: r.bool()?,
        }),
        15 => Ok(ParaShapeFieldDelta::KeepLinesTogether {
            old: r.bool()?,
            new: r.bool()?,
        }),
        16 => Ok(ParaShapeFieldDelta::PageBreakBefore {
            old: r.bool()?,
            new: r.bool()?,
        }),
        17 => Ok(ParaShapeFieldDelta::BreakLatinWord {
            old: BreakLatinWord::from_hwp5(r.u8()?),
            new: BreakLatinWord::from_hwp5(r.u8()?),
        }),
        18 => Ok(ParaShapeFieldDelta::BreakNonLatinWord {
            old: BreakNonLatinWord::from_hwp5_bit(r.bool()?),
            new: BreakNonLatinWord::from_hwp5_bit(r.bool()?),
        }),
        19 => Ok(ParaShapeFieldDelta::WidowOrphan {
            old: r.bool()?,
            new: r.bool()?,
        }),
        20 => Ok(ParaShapeFieldDelta::AutoSpaceEaEn {
            old: r.bool()?,
            new: r.bool()?,
        }),
        21 => Ok(ParaShapeFieldDelta::AutoSpaceEaNum {
            old: r.bool()?,
            new: r.bool()?,
        }),
        22 => Ok(ParaShapeFieldDelta::Condense {
            old: r.u8()?,
            new: r.u8()?,
        }),
        23 => Ok(ParaShapeFieldDelta::SnapToGrid {
            old: r.bool()?,
            new: r.bool()?,
        }),
        24 => Ok(ParaShapeFieldDelta::FontLineHeight {
            old: r.bool()?,
            new: r.bool()?,
        }),
        25 => Ok(ParaShapeFieldDelta::SingleLine {
            old: r.bool()?,
            new: r.bool()?,
        }),
        26 => Ok(ParaShapeFieldDelta::SuppressLineNumbers {
            old: r.bool()?,
            new: r.bool()?,
        }),
        27 => Ok(ParaShapeFieldDelta::VerticalAlign {
            old: ParaVerticalAlign::from_hwp5(r.u8()?),
            new: ParaVerticalAlign::from_hwp5(r.u8()?),
        }),
        28 => Ok(ParaShapeFieldDelta::BorderSpacing {
            old: r.margins()?,
            new: r.margins()?,
        }),
        29 => Ok(ParaShapeFieldDelta::BorderConnect {
            old: r.bool()?,
            new: r.bool()?,
        }),
        30 => Ok(ParaShapeFieldDelta::BorderIgnoreMargin {
            old: r.bool()?,
            new: r.bool()?,
        }),
        31 => {
            let read_prov =
                |rd: &mut BinReader<'_>| -> Result<Option<HwpUnitCharProvenance>, PatchError> {
                    if rd.bool()? {
                        Ok(Some(HwpUnitCharProvenance {
                            indent_is_char: rd.bool()?,
                            left_is_char: rd.bool()?,
                            right_is_char: rd.bool()?,
                            prev_is_char: rd.bool()?,
                            next_is_char: rd.bool()?,
                        }))
                    } else {
                        Ok(None)
                    }
                };
            let old = read_prov(r)?;
            let new = read_prov(r)?;
            Ok(ParaShapeFieldDelta::UnitProvenance { old, new })
        }
        32 => Ok(ParaShapeFieldDelta::RawAttrs {
            old: (r.var_u32()?, r.var_u32()?, r.var_u32()?),
            new: (r.var_u32()?, r.var_u32()?, r.var_u32()?),
        }),
        33 => Ok(ParaShapeFieldDelta::RawData {
            old: r.opt_bytes()?,
            new: r.opt_bytes()?,
        }),
        other => Err(PatchError::CodecError(format!(
            "invalid ParaShapeFieldDelta tag {other}"
        ))),
    }
}

fn write_patch_op(w: &mut BinWriter<'_>, op: &PatchOp) {
    match op {
        PatchOp::SetDocumentFormat { old, new } => {
            w.u8(0x01);
            w.u8(doc_format_code(*old));
            w.u8(doc_format_code(*new));
        }
        PatchOp::SetDocumentVersion { old, new } => {
            w.u8(0x02);
            w.out
                .extend_from_slice(&[old.major, old.minor, old.build, old.revision]);
            w.out
                .extend_from_slice(&[new.major, new.minor, new.build, new.revision]);
        }
        PatchOp::UpdateMetadataField {
            field,
            old_value,
            new_value,
        } => {
            w.u8(0x03);
            w.u8(*field as u8);
            w.str_ref(old_value);
            w.str_ref(new_value);
        }
        PatchOp::SetUnsupportedElements { old, new } => {
            w.u8(0x04);
            w.var_usize(old.len());
            for s in old {
                w.str_ref(s);
            }
            w.var_usize(new.len());
            for s in new {
                w.str_ref(s);
            }
        }
        PatchOp::UpsertFont { index, old, new } => {
            w.u8(0x05);
            w.var_usize(*index);
            write_opt(w, old, write_font_face);
            write_opt(w, new, write_font_face);
        }
        PatchOp::UpsertCharShape { index, old, new } => {
            w.u8(0x06);
            w.var_usize(*index);
            write_opt(w, old, write_char_shape);
            write_opt(w, new, write_char_shape);
        }
        PatchOp::PatchCharShapeFields { index, changes } => {
            w.u8(0x07);
            w.var_usize(*index);
            w.var_usize(changes.len());
            for c in changes {
                write_cs_field_delta(w, c);
            }
        }
        PatchOp::UpsertParaShape { index, old, new } => {
            w.u8(0x08);
            w.var_usize(*index);
            write_opt(w, old, write_para_shape);
            write_opt(w, new, write_para_shape);
        }
        PatchOp::PatchParaShapeFields { index, changes } => {
            w.u8(0x09);
            w.var_usize(*index);
            w.var_usize(changes.len());
            for c in changes {
                write_ps_field_delta(w, c);
            }
        }
        PatchOp::UpsertBorderFill { index, old, new } => {
            w.u8(0x0A);
            w.var_usize(*index);
            write_opt(w, old, write_border_fill);
            write_opt(w, new, write_border_fill);
        }
        PatchOp::UpsertStyleDef { index, old, new } => {
            w.u8(0x0B);
            w.var_usize(*index);
            write_opt(w, old, write_style_def);
            write_opt(w, new, write_style_def);
        }
        PatchOp::UpsertTabDef { index, old, new } => {
            w.u8(0x0C);
            w.var_usize(*index);
            write_opt(w, old, write_tab_def);
            write_opt(w, new, write_tab_def);
        }
        PatchOp::UpsertNumberingDef { index, old, new } => {
            w.u8(0x0D);
            w.var_usize(*index);
            write_opt(w, old, write_numbering_def);
            write_opt(w, new, write_numbering_def);
        }
        PatchOp::UpsertBulletDef { index, old, new } => {
            w.u8(0x0E);
            w.var_usize(*index);
            write_opt(w, old, write_bullet_def);
            write_opt(w, new, write_bullet_def);
        }
        PatchOp::UpsertBinData { index, old, new } => {
            w.u8(0x0F);
            w.var_usize(*index);
            write_opt(w, old, write_bin_data);
            write_opt(w, new, write_bin_data);
        }
        PatchOp::InsertSection {
            section_idx,
            section,
        } => {
            w.u8(0x10);
            w.var_usize(*section_idx);
            write_section(w, section);
        }
        PatchOp::DeleteSection {
            section_idx,
            section,
        } => {
            w.u8(0x11);
            w.var_usize(*section_idx);
            write_section(w, section);
        }
        PatchOp::UpdateSectionPageSetup { section_idx, delta } => {
            w.u8(0x12);
            w.var_usize(*section_idx);
            w.var_usize(delta.old_index);
            w.var_usize(delta.new_index);
            write_page_def(w, &delta.old_page_def);
            write_page_def(w, &delta.new_page_def);
            write_column_def(w, &delta.old_column_def);
            write_column_def(w, &delta.new_column_def);
            w.u8(vertical_mode_code(delta.old_vertical_mode));
            w.u8(vertical_mode_code(delta.new_vertical_mode));
        }
        PatchOp::UpdateSectionFurniture { section_idx, delta } => {
            w.u8(0x13);
            w.var_usize(*section_idx);
            for list in [
                &delta.old_headers,
                &delta.new_headers,
                &delta.old_footers,
                &delta.new_footers,
            ] {
                w.var_usize(list.len());
                for hf in list {
                    write_header_footer(w, hf);
                }
            }
            for list in [&delta.old_master_pages, &delta.new_master_pages] {
                w.var_usize(list.len());
                for mp in list {
                    write_master_page(w, mp);
                }
            }
        }
        PatchOp::InsertParagraph {
            section_idx,
            para_idx,
            paragraph,
        } => {
            w.u8(0x14);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            write_paragraph(w, paragraph);
        }
        PatchOp::DeleteParagraph {
            section_idx,
            para_idx,
            paragraph,
        } => {
            w.u8(0x15);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            write_paragraph(w, paragraph);
        }
        PatchOp::MoveParagraph {
            section_idx,
            from_idx,
            to_idx,
        } => {
            w.u8(0x16);
            w.var_usize(*section_idx);
            w.var_usize(*from_idx);
            w.var_usize(*to_idx);
        }
        PatchOp::ReplaceParagraph {
            section_idx,
            para_idx,
            old,
            new,
        } => {
            w.u8(0x17);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            write_paragraph(w, old);
            write_paragraph(w, new);
        }
        PatchOp::UpdateParagraphAttrs {
            section_idx,
            para_idx,
            delta,
        } => {
            w.u8(0x18);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_u32(delta.old_id);
            w.var_u32(delta.new_id);
            w.var_u16(delta.old_para_shape_id);
            w.var_u16(delta.new_para_shape_id);
            w.var_u16(delta.old_style_id);
            w.var_u16(delta.new_style_id);
            w.bool(delta.old_page_break);
            w.bool(delta.new_page_break);
            w.bool(delta.old_column_break);
            w.bool(delta.new_column_break);
            w.var_usize(delta.old_line_segs.len());
            for seg in &delta.old_line_segs {
                write_line_seg(w, seg);
            }
            w.var_usize(delta.new_line_segs.len());
            for seg in &delta.new_line_segs {
                write_line_seg(w, seg);
            }
        }
        PatchOp::InsertRun {
            section_idx,
            para_idx,
            run_idx,
            run,
        } => {
            w.u8(0x19);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            write_run(w, run);
        }
        PatchOp::DeleteRun {
            section_idx,
            para_idx,
            run_idx,
            run,
        } => {
            w.u8(0x1A);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            write_run(w, run);
        }
        PatchOp::ReplaceRun {
            section_idx,
            para_idx,
            run_idx,
            old,
            new,
        } => {
            w.u8(0x1B);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            write_run(w, old);
            write_run(w, new);
        }
        PatchOp::EditRunText {
            section_idx,
            para_idx,
            run_idx,
            byte_offset,
            old_text,
            new_text,
        } => {
            w.u8(0x1C);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*byte_offset);
            w.str_ref(old_text);
            w.str_ref(new_text);
        }
        PatchOp::SetRunCharShape {
            section_idx,
            para_idx,
            run_idx,
            old_char_shape_id,
            new_char_shape_id,
        } => {
            w.u8(0x1D);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_u16(*old_char_shape_id);
            w.var_u16(*new_char_shape_id);
        }
        PatchOp::UpdateTableProps {
            section_idx,
            para_idx,
            run_idx,
            old,
            new,
        } => {
            w.u8(0x1E);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            write_table_props(w, old);
            write_table_props(w, new);
        }
        PatchOp::InsertTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            row,
        } => {
            w.u8(0x1F);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*row_idx);
            write_table_row(w, row);
        }
        PatchOp::DeleteTableRow {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            row,
        } => {
            w.u8(0x20);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*row_idx);
            write_table_row(w, row);
        }
        PatchOp::MoveTableRow {
            section_idx,
            para_idx,
            run_idx,
            from_row,
            to_row,
        } => {
            w.u8(0x21);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*from_row);
            w.var_usize(*to_row);
        }
        PatchOp::InsertTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => {
            w.u8(0x22);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*col_idx);
            w.var_usize(cells.len());
            for c in cells {
                write_table_cell(w, c);
            }
        }
        PatchOp::DeleteTableCol {
            section_idx,
            para_idx,
            run_idx,
            col_idx,
            cells,
        } => {
            w.u8(0x23);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*col_idx);
            w.var_usize(cells.len());
            for c in cells {
                write_table_cell(w, c);
            }
        }
        PatchOp::UpdateTableCell {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            old,
            new,
        } => {
            w.u8(0x24);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*row_idx);
            w.var_usize(*cell_idx);
            write_table_cell(w, old);
            write_table_cell(w, new);
        }
        PatchOp::SetTableCellSpan {
            section_idx,
            para_idx,
            run_idx,
            row_idx,
            cell_idx,
            old_col_span,
            new_col_span,
            old_row_span,
            new_row_span,
        } => {
            w.u8(0x25);
            w.var_usize(*section_idx);
            w.var_usize(*para_idx);
            w.var_usize(*run_idx);
            w.var_usize(*row_idx);
            w.var_usize(*cell_idx);
            w.var_u16(*old_col_span);
            w.var_u16(*new_col_span);
            w.var_u16(*old_row_span);
            w.var_u16(*new_row_span);
        }
    }
}

fn read_patch_op(r: &mut BinReader<'_>) -> Result<PatchOp, PatchError> {
    let opcode = r.u8()?;
    match opcode {
        0x01 => Ok(PatchOp::SetDocumentFormat {
            old: doc_format_from_code(r.u8()?)?,
            new: doc_format_from_code(r.u8()?)?,
        }),
        0x02 => {
            let ob = r.take_exact(4)?;
            let nb = r.take_exact(4)?;
            Ok(PatchOp::SetDocumentVersion {
                old: DocumentVersion {
                    major: ob[0],
                    minor: ob[1],
                    build: ob[2],
                    revision: ob[3],
                },
                new: DocumentVersion {
                    major: nb[0],
                    minor: nb[1],
                    build: nb[2],
                    revision: nb[3],
                },
            })
        }
        0x03 => {
            let fc = r.u8()?;
            let field = MetadataField::from_code(fc)
                .ok_or_else(|| PatchError::CodecError(format!("invalid MetadataField {fc}")))?;
            Ok(PatchOp::UpdateMetadataField {
                field,
                old_value: r.str_ref()?,
                new_value: r.str_ref()?,
            })
        }
        0x04 => {
            let on = r.var_usize()?;
            let mut old = Vec::with_capacity(on.min(256));
            for _ in 0..on {
                old.push(r.str_ref()?);
            }
            let nn = r.var_usize()?;
            let mut new = Vec::with_capacity(nn.min(256));
            for _ in 0..nn {
                new.push(r.str_ref()?);
            }
            Ok(PatchOp::SetUnsupportedElements { old, new })
        }
        0x05 => Ok(PatchOp::UpsertFont {
            index: r.var_usize()?,
            old: read_opt(r, read_font_face)?,
            new: read_opt(r, read_font_face)?,
        }),
        0x06 => Ok(PatchOp::UpsertCharShape {
            index: r.var_usize()?,
            old: read_opt(r, read_char_shape)?,
            new: read_opt(r, read_char_shape)?,
        }),
        0x07 => {
            let index = r.var_usize()?;
            let n = r.var_usize()?;
            let mut changes = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                changes.push(read_cs_field_delta(r)?);
            }
            Ok(PatchOp::PatchCharShapeFields { index, changes })
        }
        0x08 => Ok(PatchOp::UpsertParaShape {
            index: r.var_usize()?,
            old: read_opt(r, read_para_shape)?,
            new: read_opt(r, read_para_shape)?,
        }),
        0x09 => {
            let index = r.var_usize()?;
            let n = r.var_usize()?;
            let mut changes = Vec::with_capacity(n.min(64));
            for _ in 0..n {
                changes.push(read_ps_field_delta(r)?);
            }
            Ok(PatchOp::PatchParaShapeFields { index, changes })
        }
        0x0A => Ok(PatchOp::UpsertBorderFill {
            index: r.var_usize()?,
            old: read_opt(r, read_border_fill)?,
            new: read_opt(r, read_border_fill)?,
        }),
        0x0B => Ok(PatchOp::UpsertStyleDef {
            index: r.var_usize()?,
            old: read_opt(r, read_style_def)?,
            new: read_opt(r, read_style_def)?,
        }),
        0x0C => Ok(PatchOp::UpsertTabDef {
            index: r.var_usize()?,
            old: read_opt(r, read_tab_def)?,
            new: read_opt(r, read_tab_def)?,
        }),
        0x0D => Ok(PatchOp::UpsertNumberingDef {
            index: r.var_usize()?,
            old: read_opt(r, read_numbering_def)?,
            new: read_opt(r, read_numbering_def)?,
        }),
        0x0E => Ok(PatchOp::UpsertBulletDef {
            index: r.var_usize()?,
            old: read_opt(r, read_bullet_def)?,
            new: read_opt(r, read_bullet_def)?,
        }),
        0x0F => Ok(PatchOp::UpsertBinData {
            index: r.var_usize()?,
            old: read_opt(r, read_bin_data)?,
            new: read_opt(r, read_bin_data)?,
        }),
        0x10 => Ok(PatchOp::InsertSection {
            section_idx: r.var_usize()?,
            section: Box::new(read_section(r)?),
        }),
        0x11 => Ok(PatchOp::DeleteSection {
            section_idx: r.var_usize()?,
            section: Box::new(read_section(r)?),
        }),
        0x12 => Ok(PatchOp::UpdateSectionPageSetup {
            section_idx: r.var_usize()?,
            delta: Box::new(SectionPageSetupDelta {
                old_index: r.var_usize()?,
                new_index: r.var_usize()?,
                old_page_def: read_page_def(r)?,
                new_page_def: read_page_def(r)?,
                old_column_def: read_column_def(r)?,
                new_column_def: read_column_def(r)?,
                old_vertical_mode: vertical_mode_from_code(r.u8()?)?,
                new_vertical_mode: vertical_mode_from_code(r.u8()?)?,
            }),
        }),
        0x13 => {
            let section_idx = r.var_usize()?;
            let read_hf_list = |rd: &mut BinReader<'_>| -> Result<Vec<HeaderFooter>, PatchError> {
                let n = rd.var_usize()?;
                let mut v = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    v.push(read_header_footer(rd)?);
                }
                Ok(v)
            };
            let read_mp_list = |rd: &mut BinReader<'_>| -> Result<Vec<MasterPage>, PatchError> {
                let n = rd.var_usize()?;
                let mut v = Vec::with_capacity(n.min(64));
                for _ in 0..n {
                    v.push(read_master_page(rd)?);
                }
                Ok(v)
            };
            let old_headers = read_hf_list(r)?;
            let new_headers = read_hf_list(r)?;
            let old_footers = read_hf_list(r)?;
            let new_footers = read_hf_list(r)?;
            let old_master_pages = read_mp_list(r)?;
            let new_master_pages = read_mp_list(r)?;
            Ok(PatchOp::UpdateSectionFurniture {
                section_idx,
                delta: Box::new(SectionFurnitureDelta {
                    old_headers,
                    new_headers,
                    old_footers,
                    new_footers,
                    old_master_pages,
                    new_master_pages,
                }),
            })
        }
        0x14 => Ok(PatchOp::InsertParagraph {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            paragraph: Box::new(read_paragraph(r)?),
        }),
        0x15 => Ok(PatchOp::DeleteParagraph {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            paragraph: Box::new(read_paragraph(r)?),
        }),
        0x16 => Ok(PatchOp::MoveParagraph {
            section_idx: r.var_usize()?,
            from_idx: r.var_usize()?,
            to_idx: r.var_usize()?,
        }),
        0x17 => Ok(PatchOp::ReplaceParagraph {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            old: Box::new(read_paragraph(r)?),
            new: Box::new(read_paragraph(r)?),
        }),
        0x18 => {
            let section_idx = r.var_usize()?;
            let para_idx = r.var_usize()?;
            let old_id = r.var_u32()?;
            let new_id = r.var_u32()?;
            let old_para_shape_id = r.var_u16()?;
            let new_para_shape_id = r.var_u16()?;
            let old_style_id = r.var_u16()?;
            let new_style_id = r.var_u16()?;
            let old_page_break = r.bool()?;
            let new_page_break = r.bool()?;
            let old_column_break = r.bool()?;
            let new_column_break = r.bool()?;
            let on = r.var_usize()?;
            let mut old_line_segs = Vec::with_capacity(on.min(1024));
            for _ in 0..on {
                old_line_segs.push(read_line_seg(r)?);
            }
            let nn = r.var_usize()?;
            let mut new_line_segs = Vec::with_capacity(nn.min(1024));
            for _ in 0..nn {
                new_line_segs.push(read_line_seg(r)?);
            }
            Ok(PatchOp::UpdateParagraphAttrs {
                section_idx,
                para_idx,
                delta: Box::new(ParagraphAttrsDelta {
                    old_id,
                    new_id,
                    old_para_shape_id,
                    new_para_shape_id,
                    old_style_id,
                    new_style_id,
                    old_page_break,
                    new_page_break,
                    old_column_break,
                    new_column_break,
                    old_line_segs,
                    new_line_segs,
                }),
            })
        }
        0x19 => Ok(PatchOp::InsertRun {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            run: Box::new(read_run(r)?),
        }),
        0x1A => Ok(PatchOp::DeleteRun {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            run: Box::new(read_run(r)?),
        }),
        0x1B => Ok(PatchOp::ReplaceRun {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            old: Box::new(read_run(r)?),
            new: Box::new(read_run(r)?),
        }),
        0x1C => Ok(PatchOp::EditRunText {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            byte_offset: r.var_usize()?,
            old_text: r.str_ref()?,
            new_text: r.str_ref()?,
        }),
        0x1D => Ok(PatchOp::SetRunCharShape {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            old_char_shape_id: r.var_u16()?,
            new_char_shape_id: r.var_u16()?,
        }),
        0x1E => Ok(PatchOp::UpdateTableProps {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            old: Box::new(read_table_props(r)?),
            new: Box::new(read_table_props(r)?),
        }),
        0x1F => Ok(PatchOp::InsertTableRow {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            row_idx: r.var_usize()?,
            row: Box::new(read_table_row(r)?),
        }),
        0x20 => Ok(PatchOp::DeleteTableRow {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            row_idx: r.var_usize()?,
            row: Box::new(read_table_row(r)?),
        }),
        0x21 => Ok(PatchOp::MoveTableRow {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            from_row: r.var_usize()?,
            to_row: r.var_usize()?,
        }),
        0x22 => {
            let section_idx = r.var_usize()?;
            let para_idx = r.var_usize()?;
            let run_idx = r.var_usize()?;
            let col_idx = r.var_usize()?;
            let n = r.var_usize()?;
            let mut cells = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                cells.push(read_table_cell(r)?);
            }
            Ok(PatchOp::InsertTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            })
        }
        0x23 => {
            let section_idx = r.var_usize()?;
            let para_idx = r.var_usize()?;
            let run_idx = r.var_usize()?;
            let col_idx = r.var_usize()?;
            let n = r.var_usize()?;
            let mut cells = Vec::with_capacity(n.min(1024));
            for _ in 0..n {
                cells.push(read_table_cell(r)?);
            }
            Ok(PatchOp::DeleteTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            })
        }
        0x24 => Ok(PatchOp::UpdateTableCell {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            row_idx: r.var_usize()?,
            cell_idx: r.var_usize()?,
            old: Box::new(read_table_cell(r)?),
            new: Box::new(read_table_cell(r)?),
        }),
        0x25 => Ok(PatchOp::SetTableCellSpan {
            section_idx: r.var_usize()?,
            para_idx: r.var_usize()?,
            run_idx: r.var_usize()?,
            row_idx: r.var_usize()?,
            cell_idx: r.var_usize()?,
            old_col_span: r.var_u16()?,
            new_col_span: r.var_u16()?,
            old_row_span: r.var_u16()?,
            new_row_span: r.var_u16()?,
        }),
        other => Err(PatchError::CodecError(format!(
            "unknown H2MP opcode {other:#04x}"
        ))),
    }
}

// ── JSON-Patch & RFC 6902 Interoperability ──────────────────────────────────

/// Serialize a [`DocPatch`] to canonical JSON (preserving SHA-256 pre/post hashes and full invertibility).
pub fn encode_json_patch(patch: &DocPatch, pretty: bool) -> Result<String, PatchError> {
    let res = if pretty {
        serde_json::to_string_pretty(patch)
    } else {
        serde_json::to_string(patch)
    };
    res.map_err(|e| PatchError::CodecError(format!("JSON encode failed: {e}")))
}

/// Deserialize a [`DocPatch`] from JSON.
pub fn decode_json_patch(json: &str) -> Result<DocPatch, PatchError> {
    serde_json::from_str(json)
        .map_err(|e| PatchError::CodecError(format!("JSON decode failed: {e}")))
}

/// RFC 6902 JSON-Patch operation projection of [`PatchOp`] for external tooling interoperability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum Rfc6902Op {
    Add {
        path: String,
        value: serde_json::Value,
    },
    Remove {
        path: String,
    },
    Replace {
        path: String,
        value: serde_json::Value,
    },
    Move {
        from: String,
        path: String,
    },
}

/// Project a [`DocPatch`] into a list of RFC 6902 JSON-Patch operations.
pub fn to_rfc6902_ops(patch: &DocPatch) -> Vec<Rfc6902Op> {
    let mut out = Vec::with_capacity(patch.ops.len());
    for op in &patch.ops {
        match op {
            PatchOp::SetDocumentFormat { new, .. } => out.push(Rfc6902Op::Replace {
                path: "/format".to_string(),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::SetDocumentVersion { new, .. } => out.push(Rfc6902Op::Replace {
                path: "/version".to_string(),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::UpdateMetadataField {
                field, new_value, ..
            } => out.push(Rfc6902Op::Replace {
                path: format!("/summary/{}", field.as_str()),
                value: serde_json::Value::String(new_value.clone()),
            }),
            PatchOp::SetUnsupportedElements { new, .. } => out.push(Rfc6902Op::Replace {
                path: "/unsupported_elements".to_string(),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::UpsertFont { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/fonts/{index}"), old, new);
            }
            PatchOp::UpsertCharShape { index, old, new } => {
                push_rfc_upsert(
                    &mut out,
                    &format!("/doc_info/char_shapes/{index}"),
                    old,
                    new,
                );
            }
            PatchOp::PatchCharShapeFields { index, changes } => {
                for delta in changes {
                    out.push(Rfc6902Op::Replace {
                        path: format!("/doc_info/char_shapes/{index}/{}", delta.field_name()),
                        value: serde_json::to_value(delta).unwrap_or(serde_json::Value::Null),
                    });
                }
            }
            PatchOp::UpsertParaShape { index, old, new } => {
                push_rfc_upsert(
                    &mut out,
                    &format!("/doc_info/para_shapes/{index}"),
                    old,
                    new,
                );
            }
            PatchOp::PatchParaShapeFields { index, changes } => {
                for delta in changes {
                    out.push(Rfc6902Op::Replace {
                        path: format!("/doc_info/para_shapes/{index}/{}", delta.field_name()),
                        value: serde_json::to_value(delta).unwrap_or(serde_json::Value::Null),
                    });
                }
            }
            PatchOp::UpsertBorderFill { index, old, new } => {
                push_rfc_upsert(
                    &mut out,
                    &format!("/doc_info/border_fills/{index}"),
                    old,
                    new,
                );
            }
            PatchOp::UpsertStyleDef { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/styles/{index}"), old, new);
            }
            PatchOp::UpsertTabDef { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/tab_defs/{index}"), old, new);
            }
            PatchOp::UpsertNumberingDef { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/numberings/{index}"), old, new);
            }
            PatchOp::UpsertBulletDef { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/bullets/{index}"), old, new);
            }
            PatchOp::UpsertBinData { index, old, new } => {
                push_rfc_upsert(&mut out, &format!("/doc_info/bin_data/{index}"), old, new);
            }
            PatchOp::InsertSection {
                section_idx,
                section,
            } => out.push(Rfc6902Op::Add {
                path: format!("/sections/{section_idx}"),
                value: serde_json::to_value(section).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::DeleteSection { section_idx, .. } => out.push(Rfc6902Op::Remove {
                path: format!("/sections/{section_idx}"),
            }),
            PatchOp::UpdateSectionPageSetup { section_idx, delta } => out.push(Rfc6902Op::Replace {
                path: format!("/sections/{section_idx}/page_def"),
                value: serde_json::to_value(delta.new_page_def).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::UpdateSectionFurniture { section_idx, delta } => {
                out.push(Rfc6902Op::Replace {
                    path: format!("/sections/{section_idx}/headers"),
                    value: serde_json::to_value(&delta.new_headers)
                        .unwrap_or(serde_json::Value::Null),
                });
                out.push(Rfc6902Op::Replace {
                    path: format!("/sections/{section_idx}/footers"),
                    value: serde_json::to_value(&delta.new_footers)
                        .unwrap_or(serde_json::Value::Null),
                });
            }
            PatchOp::InsertParagraph {
                section_idx,
                para_idx,
                paragraph,
            } => out.push(Rfc6902Op::Add {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}"),
                value: serde_json::to_value(paragraph).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::DeleteParagraph {
                section_idx,
                para_idx,
                ..
            } => out.push(Rfc6902Op::Remove {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}"),
            }),
            PatchOp::MoveParagraph {
                section_idx,
                from_idx,
                to_idx,
            } => out.push(Rfc6902Op::Move {
                from: format!("/sections/{section_idx}/paragraphs/{from_idx}"),
                path: format!("/sections/{section_idx}/paragraphs/{to_idx}"),
            }),
            PatchOp::ReplaceParagraph {
                section_idx,
                para_idx,
                new,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}"),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::UpdateParagraphAttrs {
                section_idx,
                para_idx,
                delta,
            } => out.push(Rfc6902Op::Replace {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}/para_shape_id"),
                value: serde_json::Value::from(delta.new_para_shape_id),
            }),
            PatchOp::InsertRun {
                section_idx,
                para_idx,
                run_idx,
                run,
            } => out.push(Rfc6902Op::Add {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}"),
                value: serde_json::to_value(run).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::DeleteRun {
                section_idx,
                para_idx,
                run_idx,
                ..
            } => out.push(Rfc6902Op::Remove {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}"),
            }),
            PatchOp::ReplaceRun {
                section_idx,
                para_idx,
                run_idx,
                new,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}"),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::EditRunText {
                section_idx,
                para_idx,
                run_idx,
                byte_offset,
                new_text,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/text@{byte_offset}"
                ),
                value: serde_json::Value::String(new_text.clone()),
            }),
            PatchOp::SetRunCharShape {
                section_idx,
                para_idx,
                run_idx,
                new_char_shape_id,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/char_shape_id"
                ),
                value: serde_json::Value::from(*new_char_shape_id),
            }),
            PatchOp::UpdateTableProps {
                section_idx,
                para_idx,
                run_idx,
                new,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!("/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table"),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::InsertTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                row,
            } => out.push(Rfc6902Op::Add {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{row_idx}"
                ),
                value: serde_json::to_value(row).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::DeleteTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                ..
            } => out.push(Rfc6902Op::Remove {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{row_idx}"
                ),
            }),
            PatchOp::MoveTableRow {
                section_idx,
                para_idx,
                run_idx,
                from_row,
                to_row,
            } => out.push(Rfc6902Op::Move {
                from: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{from_row}"
                ),
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{to_row}"
                ),
            }),
            PatchOp::InsertTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            } => out.push(Rfc6902Op::Add {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/cols/{col_idx}"
                ),
                value: serde_json::to_value(cells).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::DeleteTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                ..
            } => out.push(Rfc6902Op::Remove {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/cols/{col_idx}"
                ),
            }),
            PatchOp::UpdateTableCell {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                cell_idx,
                new,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{row_idx}/cells/{cell_idx}"
                ),
                value: serde_json::to_value(new).unwrap_or(serde_json::Value::Null),
            }),
            PatchOp::SetTableCellSpan {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                cell_idx,
                new_col_span,
                new_row_span,
                ..
            } => out.push(Rfc6902Op::Replace {
                path: format!(
                    "/sections/{section_idx}/paragraphs/{para_idx}/runs/{run_idx}/table/rows/{row_idx}/cells/{cell_idx}/span"
                ),
                value: serde_json::json!({ "col_span": new_col_span, "row_span": new_row_span }),
            }),
        }
    }
    out
}

fn push_rfc_upsert<T: Serialize>(
    out: &mut Vec<Rfc6902Op>,
    path: &str,
    old: &Option<Box<T>>,
    new: &Option<Box<T>>,
) {
    match (old, new) {
        (None, Some(v)) => out.push(Rfc6902Op::Add {
            path: path.to_string(),
            value: serde_json::to_value(v).unwrap_or(serde_json::Value::Null),
        }),
        (Some(_), None) => out.push(Rfc6902Op::Remove {
            path: path.to_string(),
        }),
        (Some(_), Some(v)) => out.push(Rfc6902Op::Replace {
            path: path.to_string(),
            value: serde_json::to_value(v).unwrap_or(serde_json::Value::Null),
        }),
        (None, None) => {}
    }
}

/// Serialize a [`DocPatch`] as an RFC 6902 JSON-Patch array string.
pub fn to_rfc6902_json(patch: &DocPatch, pretty: bool) -> Result<String, PatchError> {
    let ops = to_rfc6902_ops(patch);
    let res = if pretty {
        serde_json::to_string_pretty(&ops)
    } else {
        serde_json::to_string(&ops)
    };
    res.map_err(|e| PatchError::CodecError(format!("RFC 6902 JSON encode failed: {e}")))
}

// ── Human-Readable Unified Diff Formatter ───────────────────────────────────

/// Formatting options for [`format_unified_diff_with_options`] and [`format_document_unified_diff`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnifiedDiffOptions {
    pub context_lines: usize,
    pub show_hashes: bool,
    pub show_metadata: bool,
    pub show_styles: bool,
    pub max_line_preview: usize,
}

impl Default for UnifiedDiffOptions {
    fn default() -> Self {
        Self {
            context_lines: 2,
            show_hashes: true,
            show_metadata: true,
            show_styles: true,
            max_line_preview: 120,
        }
    }
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let clean = s.replace('\n', "\\n").replace('\r', "\\r");
    let count = clean.chars().count();
    if count <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Format a [`DocPatch`] into a concise, human-readable unified diff summary.
pub fn format_unified_diff(patch: &DocPatch) -> String {
    format_unified_diff_with_options(patch, &UnifiedDiffOptions::default())
}

/// Format a [`DocPatch`] into a human-readable unified diff summary with explicit options.
pub fn format_unified_diff_with_options(patch: &DocPatch, opts: &UnifiedDiffOptions) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(out, "--- base (h2mp v{})", patch.schema_version);
    let _ = writeln!(out, "+++ target ({})", patch.description);
    if opts.show_hashes {
        let _ = writeln!(
            out,
            "# pre-image  sha256: {}",
            &hash_to_hex(&patch.base_hash)[..16]
        );
        let _ = writeln!(
            out,
            "# post-image sha256: {}",
            &hash_to_hex(&patch.target_hash)[..16]
        );
    }

    if patch.ops.is_empty() {
        let _ = writeln!(out, "(no changes)");
        return out;
    }

    for op in &patch.ops {
        match op {
            PatchOp::SetDocumentFormat { old, new } if opts.show_metadata => {
                let _ = writeln!(out, "@@ metadata/format @@");
                let _ = writeln!(out, "-format: {old:?}");
                let _ = writeln!(out, "+format: {new:?}");
            }
            PatchOp::SetDocumentVersion { old, new } if opts.show_metadata => {
                let _ = writeln!(out, "@@ metadata/version @@");
                let _ = writeln!(out, "-version: {old}");
                let _ = writeln!(out, "+version: {new}");
            }
            PatchOp::UpdateMetadataField {
                field,
                old_value,
                new_value,
            } if opts.show_metadata => {
                let _ = writeln!(out, "@@ metadata/{} @@", field.as_str());
                let _ = writeln!(
                    out,
                    "-{}",
                    truncate_preview(old_value, opts.max_line_preview)
                );
                let _ = writeln!(
                    out,
                    "+{}",
                    truncate_preview(new_value, opts.max_line_preview)
                );
            }
            PatchOp::PatchCharShapeFields { index, changes } if opts.show_styles => {
                let names: Vec<&str> = changes
                    .iter()
                    .map(CharShapeFieldDelta::field_name)
                    .collect();
                let _ = writeln!(
                    out,
                    "@@ style/char_shape[{index}] ({}) @@",
                    names.join(", ")
                );
                for c in changes {
                    let _ = writeln!(out, "~ {c:?}");
                }
            }
            PatchOp::UpsertCharShape { index, old, new } if opts.show_styles => {
                let tag = match (old, new) {
                    (None, Some(_)) => "+",
                    (Some(_), None) => "-",
                    _ => "~",
                };
                let _ = writeln!(out, "{tag} style/char_shape[{index}]");
            }
            PatchOp::PatchParaShapeFields { index, changes } if opts.show_styles => {
                let names: Vec<&str> = changes
                    .iter()
                    .map(ParaShapeFieldDelta::field_name)
                    .collect();
                let _ = writeln!(
                    out,
                    "@@ style/para_shape[{index}] ({}) @@",
                    names.join(", ")
                );
                for c in changes {
                    let _ = writeln!(out, "~ {c:?}");
                }
            }
            PatchOp::UpsertParaShape { index, old, new } if opts.show_styles => {
                let tag = match (old, new) {
                    (None, Some(_)) => "+",
                    (Some(_), None) => "-",
                    _ => "~",
                };
                let _ = writeln!(out, "{tag} style/para_shape[{index}]");
            }
            PatchOp::UpsertBorderFill { index, old, new } if opts.show_styles => {
                let tag = match (old, new) {
                    (None, Some(_)) => "+",
                    (Some(_), None) => "-",
                    _ => "~",
                };
                let _ = writeln!(out, "{tag} style/border_fill[{index}]");
            }
            PatchOp::UpsertFont { index, old, new } if opts.show_styles => {
                let _ = writeln!(
                    out,
                    "~ style/font[{index}]: {:?} -> {:?}",
                    old.as_ref().map(|f| f.name.as_str()),
                    new.as_ref().map(|f| f.name.as_str())
                );
            }
            PatchOp::InsertSection {
                section_idx,
                section,
            } => {
                let _ = writeln!(
                    out,
                    "@@ +section[{section_idx}] ({} paragraphs) @@",
                    section.paragraphs.len()
                );
            }
            PatchOp::DeleteSection {
                section_idx,
                section,
            } => {
                let _ = writeln!(
                    out,
                    "@@ -section[{section_idx}] ({} paragraphs) @@",
                    section.paragraphs.len()
                );
            }
            PatchOp::UpdateSectionPageSetup { section_idx, delta } => {
                let _ = writeln!(out, "@@ section[{section_idx}]/page_setup @@");
                let _ = writeln!(
                    out,
                    "-{}x{} landscape={} cols={}",
                    delta.old_page_def.width.raw(),
                    delta.old_page_def.height.raw(),
                    delta.old_page_def.landscape,
                    delta.old_column_def.count
                );
                let _ = writeln!(
                    out,
                    "+{}x{} landscape={} cols={}",
                    delta.new_page_def.width.raw(),
                    delta.new_page_def.height.raw(),
                    delta.new_page_def.landscape,
                    delta.new_column_def.count
                );
            }
            PatchOp::UpdateSectionFurniture { section_idx, delta } => {
                let _ = writeln!(
                    out,
                    "~ section[{section_idx}]/furniture: headers {}->{}, footers {}->{}",
                    delta.old_headers.len(),
                    delta.new_headers.len(),
                    delta.old_footers.len(),
                    delta.new_footers.len()
                );
            }
            PatchOp::InsertParagraph {
                section_idx,
                para_idx,
                paragraph,
            } => {
                let _ = writeln!(
                    out,
                    "+ [s{section_idx}:p{para_idx}] {}",
                    truncate_preview(&paragraph.plain_text(), opts.max_line_preview)
                );
            }
            PatchOp::DeleteParagraph {
                section_idx,
                para_idx,
                paragraph,
            } => {
                let _ = writeln!(
                    out,
                    "- [s{section_idx}:p{para_idx}] {}",
                    truncate_preview(&paragraph.plain_text(), opts.max_line_preview)
                );
            }
            PatchOp::MoveParagraph {
                section_idx,
                from_idx,
                to_idx,
            } => {
                let _ = writeln!(
                    out,
                    "~ [s{section_idx}] MOVE paragraph {from_idx} -> {to_idx}"
                );
            }
            PatchOp::ReplaceParagraph {
                section_idx,
                para_idx,
                old,
                new,
            } => {
                let _ = writeln!(out, "@@ s{section_idx}:p{para_idx} @@");
                let _ = writeln!(
                    out,
                    "-{}",
                    truncate_preview(&old.plain_text(), opts.max_line_preview)
                );
                let _ = writeln!(
                    out,
                    "+{}",
                    truncate_preview(&new.plain_text(), opts.max_line_preview)
                );
            }
            PatchOp::UpdateParagraphAttrs {
                section_idx,
                para_idx,
                delta,
            } => {
                let _ = writeln!(
                    out,
                    "~ [s{section_idx}:p{para_idx}] attrs para_shape {}->{}, style {}->{}",
                    delta.old_para_shape_id,
                    delta.new_para_shape_id,
                    delta.old_style_id,
                    delta.new_style_id
                );
            }
            PatchOp::EditRunText {
                section_idx,
                para_idx,
                run_idx,
                byte_offset,
                old_text,
                new_text,
            } => {
                let _ = writeln!(
                    out,
                    "@@ s{section_idx}:p{para_idx}:r{run_idx}@{byte_offset} @@"
                );
                let _ = writeln!(
                    out,
                    "-{}",
                    truncate_preview(old_text, opts.max_line_preview)
                );
                let _ = writeln!(
                    out,
                    "+{}",
                    truncate_preview(new_text, opts.max_line_preview)
                );
            }
            PatchOp::SetRunCharShape {
                section_idx,
                para_idx,
                run_idx,
                old_char_shape_id,
                new_char_shape_id,
            } => {
                let _ = writeln!(
                    out,
                    "~ [s{section_idx}:p{para_idx}:r{run_idx}] char_shape {old_char_shape_id} -> {new_char_shape_id}"
                );
            }
            PatchOp::InsertRun {
                section_idx,
                para_idx,
                run_idx,
                run,
            } => {
                let _ = writeln!(
                    out,
                    "+ [s{section_idx}:p{para_idx}:r{run_idx}] (cs={}) {}",
                    run.char_shape_id,
                    truncate_preview(&run.text, opts.max_line_preview)
                );
            }
            PatchOp::DeleteRun {
                section_idx,
                para_idx,
                run_idx,
                run,
            } => {
                let _ = writeln!(
                    out,
                    "- [s{section_idx}:p{para_idx}:r{run_idx}] (cs={}) {}",
                    run.char_shape_id,
                    truncate_preview(&run.text, opts.max_line_preview)
                );
            }
            PatchOp::ReplaceRun {
                section_idx,
                para_idx,
                run_idx,
                old,
                new,
            } => {
                let _ = writeln!(out, "@@ s{section_idx}:p{para_idx}:r{run_idx} @@");
                let _ = writeln!(
                    out,
                    "-{}",
                    truncate_preview(&old.text, opts.max_line_preview)
                );
                let _ = writeln!(
                    out,
                    "+{}",
                    truncate_preview(&new.text, opts.max_line_preview)
                );
            }
            PatchOp::InsertTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                row,
            } => {
                let _ = writeln!(
                    out,
                    "+ [s{section_idx}:p{para_idx}:r{run_idx}] table row[{row_idx}] ({} cells)",
                    row.cells.len()
                );
            }
            PatchOp::DeleteTableRow {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                row,
            } => {
                let _ = writeln!(
                    out,
                    "- [s{section_idx}:p{para_idx}:r{run_idx}] table row[{row_idx}] ({} cells)",
                    row.cells.len()
                );
            }
            PatchOp::MoveTableRow {
                section_idx,
                para_idx,
                run_idx,
                from_row,
                to_row,
            } => {
                let _ = writeln!(
                    out,
                    "~ [s{section_idx}:p{para_idx}:r{run_idx}] MOVE table row {from_row} -> {to_row}"
                );
            }
            PatchOp::InsertTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            } => {
                let _ = writeln!(
                    out,
                    "+ [s{section_idx}:p{para_idx}:r{run_idx}] table col[{col_idx}] ({} rows)",
                    cells.len()
                );
            }
            PatchOp::DeleteTableCol {
                section_idx,
                para_idx,
                run_idx,
                col_idx,
                cells,
            } => {
                let _ = writeln!(
                    out,
                    "- [s{section_idx}:p{para_idx}:r{run_idx}] table col[{col_idx}] ({} rows)",
                    cells.len()
                );
            }
            PatchOp::UpdateTableCell {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                cell_idx,
                old,
                new,
            } => {
                let _ = writeln!(
                    out,
                    "@@ s{section_idx}:p{para_idx}:r{run_idx} cell({row_idx},{cell_idx}) @@"
                );
                let _ = writeln!(
                    out,
                    "-{}",
                    truncate_preview(&old.plain_text(), opts.max_line_preview)
                );
                let _ = writeln!(
                    out,
                    "+{}",
                    truncate_preview(&new.plain_text(), opts.max_line_preview)
                );
            }
            PatchOp::SetTableCellSpan {
                section_idx,
                para_idx,
                run_idx,
                row_idx,
                cell_idx,
                old_col_span,
                new_col_span,
                old_row_span,
                new_row_span,
            } => {
                let _ = writeln!(
                    out,
                    "~ [s{section_idx}:p{para_idx}:r{run_idx}] cell({row_idx},{cell_idx}) span ({old_col_span}x{old_row_span}) -> ({new_col_span}x{new_row_span})"
                );
            }
            _ => {}
        }
    }

    out
}

/// Format a rich context-aware unified diff directly from `(old, new)` documents,
/// displaying `@@ -old,len +new,len @@` hunks with surrounding unchanged context lines.
pub fn format_document_unified_diff(
    old: &Document,
    new: &Document,
    opts: &UnifiedDiffOptions,
) -> String {
    let patch = diff_documents(old, new);
    let mut out = String::with_capacity(1024);
    let _ = writeln!(
        out,
        "--- a/{}",
        if old.summary.title.is_empty() {
            "base.hwp"
        } else {
            &old.summary.title
        }
    );
    let _ = writeln!(
        out,
        "+++ b/{}",
        if new.summary.title.is_empty() {
            "target.hwp"
        } else {
            &new.summary.title
        }
    );
    if opts.show_hashes {
        let _ = writeln!(
            out,
            "# sha256 {} -> {} ({})",
            &hash_to_hex(&patch.base_hash)[..12],
            &hash_to_hex(&patch.target_hash)[..12],
            patch.description
        );
    }

    let seq_cfg = SequenceDiffConfig::default();
    let max_secs = old.sections.len().max(new.sections.len());
    for sec_idx in 0..max_secs {
        let old_ps: &[Paragraph] = old
            .sections
            .get(sec_idx)
            .map(|s| s.paragraphs.as_slice())
            .unwrap_or(&[]);
        let new_ps: &[Paragraph] = new
            .sections
            .get(sec_idx)
            .map(|s| s.paragraphs.as_slice())
            .unwrap_or(&[]);
        let seq = diff_paragraph_sequences(old_ps, new_ps, &seq_cfg);

        let has_change = seq.edits.iter().any(|e| !matches!(e, SeqEdit::Keep { .. }));
        if !has_change {
            continue;
        }
        let _ = writeln!(
            out,
            "@@ -1,{} +1,{} @@ section[{sec_idx}]",
            old_ps.len(),
            new_ps.len()
        );
        // Mark visible indices within `opts.context_lines` of any non-Keep edit
        let mut visible = vec![false; seq.edits.len()];
        for (idx, edit) in seq.edits.iter().enumerate() {
            if !matches!(edit, SeqEdit::Keep { .. }) {
                let lo = idx.saturating_sub(opts.context_lines);
                let hi = (idx + opts.context_lines + 1).min(seq.edits.len());
                for slot in &mut visible[lo..hi] {
                    *slot = true;
                }
            }
        }
        let mut prev_shown = true;
        for (idx, edit) in seq.edits.iter().enumerate() {
            if !visible[idx] {
                prev_shown = false;
                continue;
            }
            if !prev_shown {
                let _ = writeln!(out, " ...");
            }
            prev_shown = true;
            match *edit {
                SeqEdit::Keep { old_idx, .. } => {
                    let _ = writeln!(
                        out,
                        " {}",
                        truncate_preview(&old_ps[old_idx].plain_text(), opts.max_line_preview)
                    );
                }
                SeqEdit::Delete { old_idx } => {
                    let _ = writeln!(
                        out,
                        "-{}",
                        truncate_preview(&old_ps[old_idx].plain_text(), opts.max_line_preview)
                    );
                }
                SeqEdit::Insert { new_idx } => {
                    let _ = writeln!(
                        out,
                        "+{}",
                        truncate_preview(&new_ps[new_idx].plain_text(), opts.max_line_preview)
                    );
                }
                SeqEdit::Move {
                    old_idx, new_idx, ..
                } => {
                    let _ = writeln!(
                        out,
                        "~ [moved {old_idx}->{new_idx}] {}",
                        truncate_preview(&new_ps[new_idx].plain_text(), opts.max_line_preview)
                    );
                }
                SeqEdit::Modify {
                    old_idx, new_idx, ..
                } => {
                    let _ = writeln!(
                        out,
                        "-{}",
                        truncate_preview(&old_ps[old_idx].plain_text(), opts.max_line_preview)
                    );
                    let _ = writeln!(
                        out,
                        "+{}",
                        truncate_preview(&new_ps[new_idx].plain_text(), opts.max_line_preview)
                    );
                }
            }
        }
    }
    out
}

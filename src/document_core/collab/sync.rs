//! Compact LEB128 Varint Binary Delta Wire Protocol (`sync`).
//!
//! Provides deterministic, fuzz-resilient binary encoding and decoding for:
//! - [`encode_state_vector`] / [`decode_state_vector`] (`HWSV` frame)
//! - [`encode_state_as_update`] / [`apply_update`] for full [`CrdtDocument`] sync (`HWUP` kind `2`)
//! - [`encode_text_state_as_update`] / [`apply_text_update`] for standalone [`CrdtText`] sync (`HWUP` kind `1`)
//! - [`merge_updates`] combining arbitrary update frames into one compact, deduplicated delta frame.
//!
//! Every frame carries a magic header, version byte, strict bounds-checked LEB128 fields,
//! and an IEEE 802.3 CRC-32 integrity trailer to reject truncated, corrupt, or malicious payloads.

use crate::document_core::collab::crdt::{
    Clock, CrdtBlock, CrdtDocument, CrdtItem, CrdtParagraph, CrdtTable, CrdtText, DeleteRange,
    FormatAttr, FormatMark, FormatOp, ItemId, ReplicaId, StateVector,
};
use crate::error::{Hwp2xError, Result};
use std::collections::{BTreeMap, BTreeSet};

const MAGIC_SV: &[u8; 4] = b"HWSV";
const MAGIC_UP: &[u8; 4] = b"HWUP";
const WIRE_VERSION: u8 = 1;

const UPDATE_KIND_TEXT: u8 = 1;
const UPDATE_KIND_DOC: u8 = 2;

const BLOCK_KIND_PARAGRAPH: u8 = 1;
const BLOCK_KIND_TABLE: u8 = 2;

const ITEM_FLAG_HAS_ORIGIN_LEFT: u8 = 1 << 0;
const ITEM_FLAG_HAS_ORIGIN_RIGHT: u8 = 1 << 1;
const ITEM_FLAG_DELETED: u8 = 1 << 2;

/// Safety cap preventing maliciously crafted frames from requesting giant pre-allocations.
const MAX_FRAME_ITEMS: usize = 1_000_000;

/// Statistics returned by [`apply_update`] and [`apply_text_update`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UpdateApplyStats {
    pub items_received: usize,
    pub deletes_received: usize,
    pub formats_received: usize,
    pub blocks_touched: usize,
}

// ============================================================================
// LEB128 Varint & Safe Binary Reader / Writer
// ============================================================================

/// Encodes `value` as unsigned LEB128 varint into `out`.
pub fn encode_varint_u64(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Decodes an unsigned LEB128 varint from `input` at `*cursor`, advancing `*cursor`.
/// Rejects EOF truncation and >64-bit overflows.
pub fn decode_varint_u64(input: &[u8], cursor: &mut usize) -> Result<u64> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    for byte_idx in 0..10 {
        let byte = *input.get(*cursor).ok_or_else(|| {
            Hwp2xError::InvalidFormat("sync: unexpected EOF while decoding LEB128 varint".into())
        })?;
        *cursor += 1;
        if byte_idx == 9 && byte > 1 {
            return Err(Hwp2xError::InvalidFormat(
                "sync: LEB128 varint overflow (>64 bits)".into(),
            ));
        }
        result |= u64::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(Hwp2xError::InvalidFormat(
        "sync: unterminated LEB128 varint (>10 bytes)".into(),
    ))
}

struct WireWriter {
    buf: Vec<u8>,
}

impl WireWriter {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }

    fn write_bytes(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_varint(&mut self, v: u64) {
        encode_varint_u64(v, &mut self.buf);
    }

    fn write_str(&mut self, s: &str) {
        self.write_varint(s.len() as u64);
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn write_item_id(&mut self, id: ItemId) {
        self.write_varint(id.replica.0);
        self.write_varint(id.clock.0);
    }

    fn finish_with_crc(mut self) -> Vec<u8> {
        let crc = crc32_ieee(&self.buf);
        self.buf.extend_from_slice(&crc.to_le_bytes());
        self.buf
    }
}

struct WireReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> WireReader<'a> {
    fn new_checked_frame(raw: &'a [u8], expected_magic: &[u8; 4]) -> Result<Self> {
        if raw.len() < 4 + 1 + 4 {
            return Err(Hwp2xError::InvalidFormat(
                "sync: frame shorter than minimum header + CRC32 trailer".into(),
            ));
        }
        let body_len = raw.len() - 4;
        let body = &raw[..body_len];
        let expected_crc = u32::from_le_bytes([
            raw[body_len],
            raw[body_len + 1],
            raw[body_len + 2],
            raw[body_len + 3],
        ]);
        let actual_crc = crc32_ieee(body);
        if expected_crc != actual_crc {
            return Err(Hwp2xError::InvalidFormat(format!(
                "sync: CRC32 mismatch (expected 0x{expected_crc:08x}, got 0x{actual_crc:08x})"
            )));
        }
        if &body[0..4] != expected_magic {
            return Err(Hwp2xError::InvalidFormat(
                "sync: invalid frame magic header".into(),
            ));
        }
        let version = body[4];
        if version != WIRE_VERSION {
            return Err(Hwp2xError::Unsupported(format!(
                "sync: unsupported wire protocol version {version}"
            )));
        }
        Ok(Self { data: body, pos: 5 })
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn ensure_eof(&self) -> Result<()> {
        if self.pos != self.data.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "sync: {} trailing garbage byte(s) after frame payload",
                self.remaining()
            )));
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8> {
        let b = *self
            .data
            .get(self.pos)
            .ok_or_else(|| Hwp2xError::InvalidFormat("sync: unexpected EOF reading byte".into()))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_varint(&mut self) -> Result<u64> {
        decode_varint_u64(self.data, &mut self.pos)
    }

    fn read_count(&mut self, min_bytes_per_entry: usize) -> Result<usize> {
        let raw = self.read_varint()?;
        let count = usize::try_from(raw)
            .map_err(|_| Hwp2xError::InvalidFormat("sync: count exceeds usize".into()))?;
        if count > MAX_FRAME_ITEMS {
            return Err(Hwp2xError::InvalidFormat(
                "sync: count exceeds safety limit".into(),
            ));
        }
        let min_needed = count.saturating_mul(min_bytes_per_entry);
        if min_needed > self.remaining() {
            return Err(Hwp2xError::InvalidFormat(
                "sync: declared count exceeds remaining frame bytes".into(),
            ));
        }
        Ok(count)
    }

    fn read_str(&mut self) -> Result<String> {
        let len_u64 = self.read_varint()?;
        let len = usize::try_from(len_u64)
            .map_err(|_| Hwp2xError::InvalidFormat("sync: string length exceeds usize".into()))?;
        if len > self.remaining() {
            return Err(Hwp2xError::InvalidFormat(
                "sync: string length exceeds remaining frame bytes".into(),
            ));
        }
        let slice = &self.data[self.pos..self.pos + len];
        self.pos += len;
        let s = std::str::from_utf8(slice)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("sync: invalid UTF-8 string: {e}")))?;
        Ok(s.to_string())
    }

    fn read_item_id(&mut self) -> Result<ItemId> {
        let replica = ReplicaId(self.read_varint()?);
        let clock = Clock(self.read_varint()?);
        Ok(ItemId { replica, clock })
    }
}

/// Deterministic IEEE 802.3 CRC-32 (polynomial `0xEDB8_8320`, zero external dependencies).
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

// ============================================================================
// StateVector Wire Encoding
// ============================================================================

/// Encodes a [`StateVector`] into a compact deterministic LEB128 binary frame (`HWSV`).
pub fn encode_state_vector(sv: &StateVector) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_bytes(MAGIC_SV);
    w.write_u8(WIRE_VERSION);
    w.write_varint(sv.clocks.len() as u64);
    for (&replica, &clock) in &sv.clocks {
        w.write_varint(replica.0);
        w.write_varint(clock.0);
    }
    w.finish_with_crc()
}

/// Decodes a [`StateVector`] from a binary `HWSV` frame with full bounds & CRC checking.
pub fn decode_state_vector(bytes: &[u8]) -> Result<StateVector> {
    let mut r = WireReader::new_checked_frame(bytes, MAGIC_SV)?;
    let count = r.read_count(2)?;
    let mut sv = StateVector::new();
    for _ in 0..count {
        let replica = ReplicaId(r.read_varint()?);
        let clock = Clock(r.read_varint()?);
        sv.observe(replica, clock);
    }
    r.ensure_eof()?;
    Ok(sv)
}

// ============================================================================
// Internal Payload Models for Delta Encoding & Merging
// ============================================================================

#[derive(Debug, Clone, Default)]
struct TextDeltaPayload {
    items: Vec<CrdtItem>,
    deletes: Vec<DeleteRange>,
    formats: Vec<FormatOp>,
}

#[derive(Debug, Clone)]
enum BlockDeltaPayload {
    Paragraph {
        para_shape_id: u16,
        style_id: u16,
        text: TextDeltaPayload,
    },
    Table {
        table_num: u32,
        row_order: TextDeltaPayload,
        col_order: TextDeltaPayload,
        cells: BTreeMap<(ItemId, ItemId), TextDeltaPayload>,
    },
}

#[derive(Debug, Clone, Default)]
struct DocDeltaPayload {
    title: String,
    block_order: TextDeltaPayload,
    blocks: BTreeMap<ItemId, BlockDeltaPayload>,
}

enum DecodedUpdate {
    Text(TextDeltaPayload),
    Doc(DocDeltaPayload),
}

// ============================================================================
// Text & Format Payload Serialization
// ============================================================================

fn write_format_attr(w: &mut WireWriter, attr: &FormatAttr) {
    match attr {
        FormatAttr::Bold(v) => {
            w.write_u8(0);
            w.write_u8(u8::from(*v));
        }
        FormatAttr::Italic(v) => {
            w.write_u8(1);
            w.write_u8(u8::from(*v));
        }
        FormatAttr::Underline(v) => {
            w.write_u8(2);
            w.write_u8(u8::from(*v));
        }
        FormatAttr::Strikeout(v) => {
            w.write_u8(3);
            w.write_u8(u8::from(*v));
        }
        FormatAttr::TextColor(rgb) => {
            w.write_u8(4);
            w.write_varint(u64::from(*rgb & 0x00FF_FFFF));
        }
        FormatAttr::FontSizePt10(sz) => {
            w.write_u8(5);
            w.write_varint(u64::from(*sz));
        }
        FormatAttr::FontName(name) => {
            w.write_u8(6);
            w.write_str(name);
        }
        FormatAttr::Link(opt) => {
            w.write_u8(7);
            match opt {
                Some(url) => {
                    w.write_u8(1);
                    w.write_str(url);
                }
                None => w.write_u8(0),
            }
        }
    }
}

fn read_format_attr(r: &mut WireReader<'_>) -> Result<FormatAttr> {
    let tag = r.read_u8()?;
    match tag {
        0 => Ok(FormatAttr::Bold(read_bool(r)?)),
        1 => Ok(FormatAttr::Italic(read_bool(r)?)),
        2 => Ok(FormatAttr::Underline(read_bool(r)?)),
        3 => Ok(FormatAttr::Strikeout(read_bool(r)?)),
        4 => {
            let v = r.read_varint()?;
            if v > 0x00FF_FFFF {
                return Err(Hwp2xError::InvalidFormat(
                    "sync: RGB color out of 24-bit range".into(),
                ));
            }
            Ok(FormatAttr::TextColor(v as u32))
        }
        5 => {
            let v = r.read_varint()?;
            let sz = u16::try_from(v).map_err(|_| {
                Hwp2xError::InvalidFormat("sync: font size out of u16 range".into())
            })?;
            Ok(FormatAttr::FontSizePt10(sz))
        }
        6 => Ok(FormatAttr::FontName(r.read_str()?)),
        7 => {
            let has = read_bool(r)?;
            if has {
                Ok(FormatAttr::Link(Some(r.read_str()?)))
            } else {
                Ok(FormatAttr::Link(None))
            }
        }
        other => Err(Hwp2xError::InvalidFormat(format!(
            "sync: unknown FormatAttr tag {other}"
        ))),
    }
}

fn read_bool(r: &mut WireReader<'_>) -> Result<bool> {
    match r.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(Hwp2xError::InvalidFormat(format!(
            "sync: invalid boolean byte {other}"
        ))),
    }
}

fn write_text_delta(w: &mut WireWriter, payload: &TextDeltaPayload) {
    // 1. Items
    w.write_varint(payload.items.len() as u64);
    for item in &payload.items {
        let mut flags = 0u8;
        if item.origin_left.is_some() {
            flags |= ITEM_FLAG_HAS_ORIGIN_LEFT;
        }
        if item.origin_right.is_some() {
            flags |= ITEM_FLAG_HAS_ORIGIN_RIGHT;
        }
        if item.deleted {
            flags |= ITEM_FLAG_DELETED;
        }
        w.write_u8(flags);
        w.write_item_id(item.id);
        if let Some(ol) = item.origin_left {
            w.write_item_id(ol);
        }
        if let Some(or_id) = item.origin_right {
            w.write_item_id(or_id);
        }
        if item.deleted {
            w.write_varint(item.len);
        } else {
            w.write_str(&item.content);
        }
    }

    // 2. DeleteSet grouped by replica for compact LEB128 RLE
    let mut del_by_rep: BTreeMap<ReplicaId, Vec<(u64, u64)>> = BTreeMap::new();
    for dr in &payload.deletes {
        if dr.len > 0 {
            del_by_rep
                .entry(dr.replica)
                .or_default()
                .push((dr.start_clock.0, dr.len));
        }
    }
    w.write_varint(del_by_rep.len() as u64);
    for (replica, ranges) in del_by_rep {
        w.write_varint(replica.0);
        w.write_varint(ranges.len() as u64);
        for (start, len) in ranges {
            w.write_varint(start);
            w.write_varint(len);
        }
    }

    // 3. FormatOps
    w.write_varint(payload.formats.len() as u64);
    for op in &payload.formats {
        w.write_varint(op.mark.lamport);
        w.write_item_id(op.mark.id);
        write_format_attr(w, &op.mark.attr);
        w.write_varint(op.target_replica.0);
        w.write_varint(op.start_clock.0);
        w.write_varint(op.len);
    }
}

fn read_text_delta(r: &mut WireReader<'_>) -> Result<TextDeltaPayload> {
    // 1. Items
    let item_count = r.read_count(4)?;
    let mut items = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let flags = r.read_u8()?;
        if (flags & !0x07) != 0 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "sync: invalid item flags 0x{flags:02x}"
            )));
        }
        let id = r.read_item_id()?;
        let origin_left = if (flags & ITEM_FLAG_HAS_ORIGIN_LEFT) != 0 {
            Some(r.read_item_id()?)
        } else {
            None
        };
        let origin_right = if (flags & ITEM_FLAG_HAS_ORIGIN_RIGHT) != 0 {
            Some(r.read_item_id()?)
        } else {
            None
        };
        let deleted = (flags & ITEM_FLAG_DELETED) != 0;
        let item = if deleted {
            let len = r.read_varint()?;
            if len == 0 {
                return Err(Hwp2xError::InvalidFormat(
                    "sync: zero-length tombstone item".into(),
                ));
            }
            CrdtItem::tombstone(id, origin_left, origin_right, len)
        } else {
            let content = r.read_str()?;
            if content.is_empty() {
                return Err(Hwp2xError::InvalidFormat(
                    "sync: empty content in live CrdtItem".into(),
                ));
            }
            CrdtItem::new(id, origin_left, origin_right, content)
        };
        items.push(item);
    }

    // 2. DeleteSet
    let rep_count = r.read_count(2)?;
    let mut deletes = Vec::new();
    for _ in 0..rep_count {
        let replica = ReplicaId(r.read_varint()?);
        let range_count = r.read_count(2)?;
        for _ in 0..range_count {
            let start = Clock(r.read_varint()?);
            let len = r.read_varint()?;
            if len == 0 {
                return Err(Hwp2xError::InvalidFormat(
                    "sync: zero-length delete range".into(),
                ));
            }
            deletes.push(DeleteRange::new(replica, start, len));
        }
    }

    // 3. FormatOps
    let fmt_count = r.read_count(6)?;
    let mut formats = Vec::with_capacity(fmt_count);
    for _ in 0..fmt_count {
        let lamport = r.read_varint()?;
        let mark_id = r.read_item_id()?;
        let attr = read_format_attr(r)?;
        let target_replica = ReplicaId(r.read_varint()?);
        let start_clock = Clock(r.read_varint()?);
        let len = r.read_varint()?;
        if len == 0 {
            return Err(Hwp2xError::InvalidFormat(
                "sync: zero-length format op".into(),
            ));
        }
        formats.push(FormatOp::new(
            FormatMark::new(lamport, mark_id, attr),
            target_replica,
            start_clock,
            len,
        ));
    }

    Ok(TextDeltaPayload {
        items,
        deletes,
        formats,
    })
}

fn text_delta_from_crdt(text: &CrdtText, remote_sv: &StateVector) -> TextDeltaPayload {
    let (items, deletes, formats) = text.diff_since(remote_sv);
    TextDeltaPayload {
        items,
        deletes,
        formats,
    }
}

fn text_delta_is_empty(d: &TextDeltaPayload) -> bool {
    d.items.is_empty() && d.deletes.is_empty() && d.formats.is_empty()
}

fn apply_text_delta(text: &mut CrdtText, delta: &TextDeltaPayload, stats: &mut UpdateApplyStats) {
    for item in &delta.items {
        text.integrate_item(item.clone());
        stats.items_received += 1;
    }
    for &dr in &delta.deletes {
        text.apply_delete(dr);
        stats.deletes_received += 1;
    }
    for op in &delta.formats {
        text.apply_format_op(op.clone());
        stats.formats_received += 1;
    }
}

fn merge_text_deltas(acc: &mut TextDeltaPayload, other: TextDeltaPayload) {
    // Deduplicate items by (replica, clock, len) deterministically.
    let mut existing_keys: BTreeSet<(ReplicaId, Clock, u64)> = acc
        .items
        .iter()
        .map(|it| (it.id.replica, it.id.clock, it.len))
        .collect();
    for item in other.items {
        let key = (item.id.replica, item.id.clock, item.len);
        if existing_keys.insert(key) {
            acc.items.push(item);
        }
    }
    acc.items
        .sort_by_key(|it| (it.id.replica, it.id.clock, it.len));

    // Coalesce delete ranges per replica.
    let mut by_rep: BTreeMap<ReplicaId, Vec<(u64, u64)>> = BTreeMap::new();
    for dr in acc.deletes.drain(..).chain(other.deletes) {
        if dr.len > 0 {
            by_rep
                .entry(dr.replica)
                .or_default()
                .push((dr.start_clock.0, dr.len));
        }
    }
    for (replica, mut ranges) in by_rep {
        ranges.sort_unstable();
        let mut cur: Option<(u64, u64)> = None;
        for (start, len) in ranges {
            match cur {
                None => cur = Some((start, len)),
                Some((cs, cl)) => {
                    let cend = cs.saturating_add(cl);
                    let end = start.saturating_add(len);
                    if start <= cend {
                        cur = Some((cs, cend.max(end) - cs));
                    } else {
                        acc.deletes.push(DeleteRange::new(replica, Clock(cs), cl));
                        cur = Some((start, len));
                    }
                }
            }
        }
        if let Some((cs, cl)) = cur {
            acc.deletes.push(DeleteRange::new(replica, Clock(cs), cl));
        }
    }

    // Deduplicate format ops canonically.
    let mut fmt_set: BTreeSet<FormatOp> = acc.formats.drain(..).collect();
    for op in other.formats {
        fmt_set.insert(op);
    }
    acc.formats = fmt_set.into_iter().collect();
}

// ============================================================================
// Document Delta Serialization
// ============================================================================

fn write_doc_delta(w: &mut WireWriter, payload: &DocDeltaPayload) {
    w.write_str(&payload.title);
    write_text_delta(w, &payload.block_order);
    w.write_varint(payload.blocks.len() as u64);
    for (&block_id, block_delta) in &payload.blocks {
        w.write_item_id(block_id);
        match block_delta {
            BlockDeltaPayload::Paragraph {
                para_shape_id,
                style_id,
                text,
            } => {
                w.write_u8(BLOCK_KIND_PARAGRAPH);
                w.write_varint(u64::from(*para_shape_id));
                w.write_varint(u64::from(*style_id));
                write_text_delta(w, text);
            }
            BlockDeltaPayload::Table {
                table_num,
                row_order,
                col_order,
                cells,
            } => {
                w.write_u8(BLOCK_KIND_TABLE);
                w.write_varint(u64::from(*table_num));
                write_text_delta(w, row_order);
                write_text_delta(w, col_order);
                w.write_varint(cells.len() as u64);
                for (&(row_id, col_id), cell_delta) in cells {
                    w.write_item_id(row_id);
                    w.write_item_id(col_id);
                    write_text_delta(w, cell_delta);
                }
            }
        }
    }
}

fn read_doc_delta(r: &mut WireReader<'_>) -> Result<DocDeltaPayload> {
    let title = r.read_str()?;
    let block_order = read_text_delta(r)?;
    let block_count = r.read_count(3)?;
    let mut blocks = BTreeMap::new();
    for _ in 0..block_count {
        let block_id = r.read_item_id()?;
        let kind = r.read_u8()?;
        let delta = match kind {
            BLOCK_KIND_PARAGRAPH => {
                let para_shape_id = u16::try_from(r.read_varint()?).map_err(|_| {
                    Hwp2xError::InvalidFormat("sync: para_shape_id out of u16 range".into())
                })?;
                let style_id = u16::try_from(r.read_varint()?).map_err(|_| {
                    Hwp2xError::InvalidFormat("sync: style_id out of u16 range".into())
                })?;
                let text = read_text_delta(r)?;
                BlockDeltaPayload::Paragraph {
                    para_shape_id,
                    style_id,
                    text,
                }
            }
            BLOCK_KIND_TABLE => {
                let table_num = u32::try_from(r.read_varint()?).map_err(|_| {
                    Hwp2xError::InvalidFormat("sync: table_num out of u32 range".into())
                })?;
                let row_order = read_text_delta(r)?;
                let col_order = read_text_delta(r)?;
                let cell_count = r.read_count(5)?;
                let mut cells = BTreeMap::new();
                for _ in 0..cell_count {
                    let row_id = r.read_item_id()?;
                    let col_id = r.read_item_id()?;
                    let cell_delta = read_text_delta(r)?;
                    cells.insert((row_id, col_id), cell_delta);
                }
                BlockDeltaPayload::Table {
                    table_num,
                    row_order,
                    col_order,
                    cells,
                }
            }
            other => {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "sync: unknown block kind tag {other}"
                )));
            }
        };
        blocks.insert(block_id, delta);
    }
    Ok(DocDeltaPayload {
        title,
        block_order,
        blocks,
    })
}

fn decode_update_frame(bytes: &[u8]) -> Result<DecodedUpdate> {
    let mut r = WireReader::new_checked_frame(bytes, MAGIC_UP)?;
    let kind = r.read_u8()?;
    let decoded = match kind {
        UPDATE_KIND_TEXT => DecodedUpdate::Text(read_text_delta(&mut r)?),
        UPDATE_KIND_DOC => DecodedUpdate::Doc(read_doc_delta(&mut r)?),
        other => {
            return Err(Hwp2xError::InvalidFormat(format!(
                "sync: unknown update frame kind {other}"
            )));
        }
    };
    r.ensure_eof()?;
    Ok(decoded)
}

fn encode_text_update_frame(payload: &TextDeltaPayload) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_bytes(MAGIC_UP);
    w.write_u8(WIRE_VERSION);
    w.write_u8(UPDATE_KIND_TEXT);
    write_text_delta(&mut w, payload);
    w.finish_with_crc()
}

fn encode_doc_update_frame(payload: &DocDeltaPayload) -> Vec<u8> {
    let mut w = WireWriter::new();
    w.write_bytes(MAGIC_UP);
    w.write_u8(WIRE_VERSION);
    w.write_u8(UPDATE_KIND_DOC);
    write_doc_delta(&mut w, payload);
    w.finish_with_crc()
}

// ============================================================================
// Public Sync API
// ============================================================================

/// Encodes the missing delta of a standalone [`CrdtText`] relative to `remote_sv`.
pub fn encode_text_state_as_update(text: &CrdtText, remote_sv: &StateVector) -> Vec<u8> {
    let payload = text_delta_from_crdt(text, remote_sv);
    encode_text_update_frame(&payload)
}

/// Applies a binary `HWUP` text delta frame onto `text`.
pub fn apply_text_update(text: &mut CrdtText, bytes: &[u8]) -> Result<UpdateApplyStats> {
    let DecodedUpdate::Text(payload) = decode_update_frame(bytes)? else {
        return Err(Hwp2xError::InvalidFormat(
            "sync: expected text update frame (kind=1), got document frame".into(),
        ));
    };
    let mut stats = UpdateApplyStats::default();
    apply_text_delta(text, &payload, &mut stats);
    Ok(stats)
}

/// Encodes the missing delta of a full [`CrdtDocument`] relative to `remote_sv` as a compact
/// LEB128 binary `HWUP` frame.
pub fn encode_state_as_update(doc: &CrdtDocument, remote_sv: &StateVector) -> Vec<u8> {
    let block_order = text_delta_from_crdt(doc.block_order.inner(), remote_sv);
    let mut blocks = BTreeMap::new();

    for (&block_id, block) in &doc.blocks {
        let block_is_new = block_id.clock >= remote_sv.get(block_id.replica);
        match block {
            CrdtBlock::Paragraph(p) => {
                let text = text_delta_from_crdt(&p.text, remote_sv);
                if block_is_new || !text_delta_is_empty(&text) {
                    blocks.insert(
                        block_id,
                        BlockDeltaPayload::Paragraph {
                            para_shape_id: p.para_shape_id,
                            style_id: p.style_id,
                            text,
                        },
                    );
                }
            }
            CrdtBlock::Table(t) => {
                let row_order = text_delta_from_crdt(t.row_order.inner(), remote_sv);
                let col_order = text_delta_from_crdt(t.col_order.inner(), remote_sv);
                let mut cells = BTreeMap::new();
                for (&cell_key, cell_text) in &t.cells {
                    let cd = text_delta_from_crdt(cell_text, remote_sv);
                    if !text_delta_is_empty(&cd) {
                        cells.insert(cell_key, cd);
                    }
                }
                if block_is_new
                    || !text_delta_is_empty(&row_order)
                    || !text_delta_is_empty(&col_order)
                    || !cells.is_empty()
                {
                    blocks.insert(
                        block_id,
                        BlockDeltaPayload::Table {
                            table_num: t.table_num,
                            row_order,
                            col_order,
                            cells,
                        },
                    );
                }
            }
        }
    }

    let payload = DocDeltaPayload {
        title: doc.title.clone(),
        block_order,
        blocks,
    };
    encode_doc_update_frame(&payload)
}

/// Applies a binary `HWUP` document delta frame onto `doc`.
pub fn apply_update(doc: &mut CrdtDocument, bytes: &[u8]) -> Result<UpdateApplyStats> {
    let DecodedUpdate::Doc(payload) = decode_update_frame(bytes)? else {
        return Err(Hwp2xError::InvalidFormat(
            "sync: expected document update frame (kind=2), got text frame".into(),
        ));
    };

    let mut stats = UpdateApplyStats::default();
    if doc.title.is_empty() && !payload.title.is_empty() {
        doc.title = payload.title;
    }
    apply_text_delta(
        doc.block_order.inner_mut(),
        &payload.block_order,
        &mut stats,
    );

    let replica = doc.replica_id;
    for (block_id, block_delta) in payload.blocks {
        stats.blocks_touched += 1;
        match block_delta {
            BlockDeltaPayload::Paragraph {
                para_shape_id,
                style_id,
                text,
            } => {
                let entry = doc
                    .blocks
                    .entry(block_id)
                    .or_insert_with(|| CrdtBlock::Paragraph(CrdtParagraph::new(block_id, replica)));
                if let CrdtBlock::Paragraph(p) = entry {
                    if p.para_shape_id == 0 {
                        p.para_shape_id = para_shape_id;
                    }
                    if p.style_id == 0 {
                        p.style_id = style_id;
                    }
                    apply_text_delta(&mut p.text, &text, &mut stats);
                }
            }
            BlockDeltaPayload::Table {
                table_num,
                row_order,
                col_order,
                cells,
            } => {
                let entry = doc.blocks.entry(block_id).or_insert_with(|| {
                    CrdtBlock::Table(CrdtTable::new(block_id, table_num, replica))
                });
                if let CrdtBlock::Table(t) = entry {
                    apply_text_delta(t.row_order.inner_mut(), &row_order, &mut stats);
                    apply_text_delta(t.col_order.inner_mut(), &col_order, &mut stats);
                    for (cell_key, cell_delta) in cells {
                        let cell = t
                            .cells
                            .entry(cell_key)
                            .or_insert_with(|| CrdtText::new(replica));
                        apply_text_delta(cell, &cell_delta, &mut stats);
                    }
                }
            }
        }
    }

    let sv_clock = doc.state_vector().get(doc.replica_id).0;
    if doc.next_clock < sv_clock {
        doc.next_clock = sv_clock;
    }
    Ok(stats)
}

/// Deterministically merges multiple binary `HWUP` update frames (all of the same kind:
/// either all text frames or all document frames) into a single compact deduplicated frame.
pub fn merge_updates(updates: &[&[u8]]) -> Result<Vec<u8>> {
    if updates.is_empty() {
        return Ok(encode_doc_update_frame(&DocDeltaPayload::default()));
    }

    let first = decode_update_frame(updates[0])?;
    match first {
        DecodedUpdate::Text(mut acc) => {
            for &raw in &updates[1..] {
                match decode_update_frame(raw)? {
                    DecodedUpdate::Text(other) => merge_text_deltas(&mut acc, other),
                    DecodedUpdate::Doc(_) => {
                        return Err(Hwp2xError::InvalidFormat(
                            "sync: cannot merge text update frame with document update frame"
                                .into(),
                        ));
                    }
                }
            }
            Ok(encode_text_update_frame(&acc))
        }
        DecodedUpdate::Doc(mut acc) => {
            for &raw in &updates[1..] {
                match decode_update_frame(raw)? {
                    DecodedUpdate::Doc(other) => merge_doc_deltas(&mut acc, other),
                    DecodedUpdate::Text(_) => {
                        return Err(Hwp2xError::InvalidFormat(
                            "sync: cannot merge document update frame with text update frame"
                                .into(),
                        ));
                    }
                }
            }
            Ok(encode_doc_update_frame(&acc))
        }
    }
}

fn merge_doc_deltas(acc: &mut DocDeltaPayload, other: DocDeltaPayload) {
    if acc.title.is_empty() && !other.title.is_empty() {
        acc.title = other.title;
    }
    merge_text_deltas(&mut acc.block_order, other.block_order);
    for (block_id, other_block) in other.blocks {
        match acc.blocks.get_mut(&block_id) {
            None => {
                acc.blocks.insert(block_id, other_block);
            }
            Some(existing) => match (existing, other_block) {
                (
                    BlockDeltaPayload::Paragraph {
                        para_shape_id,
                        style_id,
                        text,
                    },
                    BlockDeltaPayload::Paragraph {
                        para_shape_id: o_ps,
                        style_id: o_st,
                        text: o_text,
                    },
                ) => {
                    if *para_shape_id == 0 {
                        *para_shape_id = o_ps;
                    }
                    if *style_id == 0 {
                        *style_id = o_st;
                    }
                    merge_text_deltas(text, o_text);
                }
                (
                    BlockDeltaPayload::Table {
                        row_order,
                        col_order,
                        cells,
                        ..
                    },
                    BlockDeltaPayload::Table {
                        row_order: o_rows,
                        col_order: o_cols,
                        cells: o_cells,
                        ..
                    },
                ) => {
                    merge_text_deltas(row_order, o_rows);
                    merge_text_deltas(col_order, o_cols);
                    for (ckey, cdelta) in o_cells {
                        match cells.get_mut(&ckey) {
                            Some(ec) => merge_text_deltas(ec, cdelta),
                            None => {
                                cells.insert(ckey, cdelta);
                            }
                        }
                    }
                }
                _ => {}
            },
        }
    }
}

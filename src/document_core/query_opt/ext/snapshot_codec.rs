//! Zero-Copy Deterministic Binary Index Snapshot Codec (`H2IX`).
//!
//! Format framing (16-byte little-endian header):
//! - `[0..4]`: Magic bytes `b"H2IX"`
//! - `[4..6]`: Format version `u16` (`H2IX_VERSION = 1`)
//! - `[6..8]`: Payload kind `u16` ([`SnapshotKind`])
//! - `[8..12]`: Payload byte length `u32`
//! - `[12..16]`: IEEE 802.3 CRC-32 checksum over header `[0..12]` + payload `[16..]`
//!
//! Persists:
//! - [`RoaringBitSet`] containers (**Array / Bitmap / Run verbatim!**)
//! - [`SortedRangeIndex<u32>`] & [`SortedRangeIndex<u8>`] (keys, postings, prefix_card, skip_blocks)
//! - [`RadixTrie`] (contiguous `edge_arena` + compact node array)
//! - [`DocumentColumns`] (SoA columnar vectors + UTF-8 text arenas)
//! - [`IndexSnapshotBundle`] (unified atomic snapshot combining all structures)
//!
//! Also provides zero-copy validated readers ([`RoaringSnapshotView`], [`ColumnsSnapshotView`])
//! that inspect and query validated `H2IX` buffers directly over `&[u8]` without allocating.

use crate::document_core::query_opt::columnar::DocumentColumns;
use crate::document_core::query_opt::range_index::{SKIP_BLOCK_SIZE, SortedRangeIndex};
use crate::document_core::query_opt::roaring::{
    BITMAP_WORDS, Container, ContainerKind, MAX_ARRAY_LEN, RoaringBitSet, Run16,
};
use crate::document_core::query_opt::trie::RadixTrie;
use serde::de::{self, DeserializeSeed, EnumAccess, SeqAccess, VariantAccess, Visitor};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};
use serde::{Deserialize, Serialize};
use std::fmt;

/// 4-byte file/buffer magic identifying Query Optimizer v4 index snapshots.
pub const H2IX_MAGIC: &[u8; 4] = b"H2IX";

/// Current binary schema version.
pub const H2IX_VERSION: u16 = 1;

/// Fixed size of the `H2IX` frame header in bytes.
pub const H2IX_HEADER_LEN: usize = 16;

const CONTAINER_TAG_ARRAY: u8 = 0;
const CONTAINER_TAG_BITMAP: u8 = 1;
const CONTAINER_TAG_RUN: u8 = 2;

/// Identifies the encoded payload type stored inside an `H2IX` snapshot frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum SnapshotKind {
    RoaringBitSet = 1,
    SortedRangeIndexU32 = 2,
    SortedRangeIndexU8 = 3,
    RadixTrie = 4,
    DocumentColumns = 5,
    IndexBundle = 6,
}

impl SnapshotKind {
    fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::RoaringBitSet),
            2 => Some(Self::SortedRangeIndexU32),
            3 => Some(Self::SortedRangeIndexU8),
            4 => Some(Self::RadixTrie),
            5 => Some(Self::DocumentColumns),
            6 => Some(Self::IndexBundle),
            _ => None,
        }
    }
}

/// Validated metadata extracted from an `H2IX` frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotHeader {
    pub version: u16,
    pub kind: SnapshotKind,
    pub payload_len: u32,
    pub crc32: u32,
}

/// Strict error type returned when decoding malformed, truncated, or tampered `H2IX` snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotError {
    TruncatedHeader {
        actual: usize,
    },
    InvalidMagic {
        found: [u8; 4],
    },
    UnsupportedVersion {
        found: u16,
        expected: u16,
    },
    UnknownKind {
        found: u16,
    },
    KindMismatch {
        expected: SnapshotKind,
        found: SnapshotKind,
    },
    LengthMismatch {
        header_payload_len: usize,
        actual_payload_len: usize,
    },
    ChecksumMismatch {
        expected: u32,
        actual: u32,
    },
    UnexpectedEof {
        offset: usize,
        needed: usize,
        remaining: usize,
    },
    TrailingBytes {
        extra: usize,
    },
    InvalidUtf8 {
        field: &'static str,
    },
    CorruptContainer(&'static str),
    CorruptRangeIndex(&'static str),
    CorruptRadixTrie(&'static str),
    CorruptColumns(&'static str),
    InternalBridge(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader { actual } => {
                write!(
                    f,
                    "H2IX truncated header: got {actual} bytes, need {H2IX_HEADER_LEN}"
                )
            }
            Self::InvalidMagic { found } => {
                write!(
                    f,
                    "H2IX invalid magic: expected {:?}, got {:?}",
                    H2IX_MAGIC, found
                )
            }
            Self::UnsupportedVersion { found, expected } => {
                write!(f, "H2IX unsupported version {found} (expected {expected})")
            }
            Self::UnknownKind { found } => write!(f, "H2IX unknown payload kind {found}"),
            Self::KindMismatch { expected, found } => {
                write!(
                    f,
                    "H2IX payload kind mismatch: expected {expected:?}, got {found:?}"
                )
            }
            Self::LengthMismatch {
                header_payload_len,
                actual_payload_len,
            } => write!(
                f,
                "H2IX payload length mismatch: header={header_payload_len}, actual={actual_payload_len}"
            ),
            Self::ChecksumMismatch { expected, actual } => write!(
                f,
                "H2IX CRC32 checksum mismatch: expected 0x{expected:08X}, computed 0x{actual:08X}"
            ),
            Self::UnexpectedEof {
                offset,
                needed,
                remaining,
            } => write!(
                f,
                "H2IX unexpected EOF at byte {offset}: needed {needed} bytes, only {remaining} left"
            ),
            Self::TrailingBytes { extra } => write!(f, "H2IX has {extra} trailing bytes"),
            Self::InvalidUtf8 { field } => write!(f, "H2IX invalid UTF-8 in {field}"),
            Self::CorruptContainer(msg) => write!(f, "H2IX corrupt Roaring container: {msg}"),
            Self::CorruptRangeIndex(msg) => write!(f, "H2IX corrupt SortedRangeIndex: {msg}"),
            Self::CorruptRadixTrie(msg) => write!(f, "H2IX corrupt RadixTrie: {msg}"),
            Self::CorruptColumns(msg) => write!(f, "H2IX corrupt DocumentColumns: {msg}"),
            Self::InternalBridge(msg) => write!(f, "H2IX internal bridge error: {msg}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

// ============================================================================
// 1. IEEE 802.3 CRC-32 (Const Table, 100% WASM-Safe, Zero Dependencies)
// ============================================================================

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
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
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Computes standard IEEE 802.3 CRC-32 (`crc32_ieee(b"123456789") == 0xCBF43926`).
#[inline]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    crc32_ieee_update(0, bytes)
}

#[inline]
fn crc32_ieee_update(seed: u32, bytes: &[u8]) -> u32 {
    let mut crc = !seed;
    for &b in bytes {
        let idx = ((crc ^ u32::from(b)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

// ============================================================================
// 2. H2IX Framing & Bounds-Checked Binary Cursor
// ============================================================================

fn wrap_h2ix_frame(kind: SnapshotKind, payload: &[u8]) -> Vec<u8> {
    let payload_len = payload.len() as u32;
    let mut out = Vec::with_capacity(H2IX_HEADER_LEN + payload.len());
    out.extend_from_slice(H2IX_MAGIC);
    out.extend_from_slice(&H2IX_VERSION.to_le_bytes());
    out.extend_from_slice(&(kind as u16).to_le_bytes());
    out.extend_from_slice(&payload_len.to_le_bytes());
    // CRC32 over header[0..12] + payload
    let crc = crc32_ieee_update(crc32_ieee(&out[0..12]), payload);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Validates an `H2IX` frame header, length, and IEEE CRC-32 checksum without allocating.
pub fn inspect_snapshot_header(bytes: &[u8]) -> Result<(SnapshotHeader, &[u8]), SnapshotError> {
    if bytes.len() < H2IX_HEADER_LEN {
        return Err(SnapshotError::TruncatedHeader {
            actual: bytes.len(),
        });
    }
    let magic: [u8; 4] = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if &magic != H2IX_MAGIC {
        return Err(SnapshotError::InvalidMagic { found: magic });
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != H2IX_VERSION {
        return Err(SnapshotError::UnsupportedVersion {
            found: version,
            expected: H2IX_VERSION,
        });
    }
    let kind_raw = u16::from_le_bytes([bytes[6], bytes[7]]);
    let Some(kind) = SnapshotKind::from_u16(kind_raw) else {
        return Err(SnapshotError::UnknownKind { found: kind_raw });
    };
    let payload_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let stored_crc = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);

    let actual_payload_len = bytes.len() - H2IX_HEADER_LEN;
    if actual_payload_len != payload_len as usize {
        return Err(SnapshotError::LengthMismatch {
            header_payload_len: payload_len as usize,
            actual_payload_len,
        });
    }

    let payload = &bytes[H2IX_HEADER_LEN..];
    let computed_crc = crc32_ieee_update(crc32_ieee(&bytes[0..12]), payload);
    if computed_crc != stored_crc {
        return Err(SnapshotError::ChecksumMismatch {
            expected: stored_crc,
            actual: computed_crc,
        });
    }

    Ok((
        SnapshotHeader {
            version,
            kind,
            payload_len,
            crc32: stored_crc,
        },
        payload,
    ))
}

fn unwrap_h2ix_frame(bytes: &[u8], expected_kind: SnapshotKind) -> Result<&[u8], SnapshotError> {
    let (hdr, payload) = inspect_snapshot_header(bytes)?;
    if hdr.kind != expected_kind {
        return Err(SnapshotError::KindMismatch {
            expected: expected_kind,
            found: hdr.kind,
        });
    }
    Ok(payload)
}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    #[inline]
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    #[inline]
    fn finish(&self) -> Result<(), SnapshotError> {
        let rem = self.remaining();
        if rem == 0 {
            Ok(())
        } else {
            Err(SnapshotError::TrailingBytes { extra: rem })
        }
    }

    #[inline]
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], SnapshotError> {
        if self.remaining() < n {
            return Err(SnapshotError::UnexpectedEof {
                offset: self.pos,
                needed: n,
                remaining: self.remaining(),
            });
        }
        let start = self.pos;
        self.pos += n;
        Ok(&self.data[start..start + n])
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.read_bytes(1)?[0])
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16, SnapshotError> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, SnapshotError> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_u64(&mut self) -> Result<u64, SnapshotError> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    /// Validates that `count * elem_bytes` fits inside remaining bytes BEFORE allocating `Vec::with_capacity`.
    #[inline]
    fn check_count(&self, count: usize, min_elem_bytes: usize) -> Result<(), SnapshotError> {
        let needed = count
            .checked_mul(min_elem_bytes)
            .ok_or(SnapshotError::UnexpectedEof {
                offset: self.pos,
                needed: usize::MAX,
                remaining: self.remaining(),
            })?;
        if needed > self.remaining() {
            return Err(SnapshotError::UnexpectedEof {
                offset: self.pos,
                needed,
                remaining: self.remaining(),
            });
        }
        Ok(())
    }

    fn read_str(&mut self, field: &'static str) -> Result<&'a str, SnapshotError> {
        let len = self.read_u32()? as usize;
        let raw = self.read_bytes(len)?;
        std::str::from_utf8(raw).map_err(|_| SnapshotError::InvalidUtf8 { field })
    }
}

// ============================================================================
// 3. Minimal Internal Serde Binary Bridge (Verbatim Private-Field Extraction)
// ============================================================================
//
// `RoaringBitSet`, `SortedRangeIndex<K>`, and `RadixTrie` keep their internal fields private
// while implementing `serde::Serialize` / `serde::Deserialize`. This lightweight in-memory
// binary serde bridge lets `snapshot_codec.rs` extract and reconstruct those exact internal
// structures verbatim (preserving Array/Bitmap/Run containers without touching files outside
// `ext/`) while our external wire format remains our explicit, zero-copy-readable `H2IX` spec.

#[derive(Debug)]
struct BridgeErr(String);

impl fmt::Display for BridgeErr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BridgeErr {}
impl ser::Error for BridgeErr {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}
impl de::Error for BridgeErr {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

struct BridgeSer {
    buf: Vec<u8>,
}

impl BridgeSer {
    fn new() -> Self {
        Self { buf: Vec::new() }
    }
}

impl ser::Serializer for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    fn serialize_bool(self, v: bool) -> Result<(), BridgeErr> {
        self.buf.push(u8::from(v));
        Ok(())
    }
    fn serialize_i8(self, v: i8) -> Result<(), BridgeErr> {
        self.buf.push(v as u8);
        Ok(())
    }
    fn serialize_i16(self, v: i16) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_i32(self, v: i32) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_i64(self, v: i64) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_u8(self, v: u8) -> Result<(), BridgeErr> {
        self.buf.push(v);
        Ok(())
    }
    fn serialize_u16(self, v: u16) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_u32(self, v: u32) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_u64(self, v: u64) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn serialize_f32(self, v: f32) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }
    fn serialize_f64(self, v: f64) -> Result<(), BridgeErr> {
        self.buf.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }
    fn serialize_char(self, v: char) -> Result<(), BridgeErr> {
        self.serialize_u32(v as u32)
    }
    fn serialize_str(self, v: &str) -> Result<(), BridgeErr> {
        self.serialize_u32(v.len() as u32)?;
        self.buf.extend_from_slice(v.as_bytes());
        Ok(())
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<(), BridgeErr> {
        self.serialize_u32(v.len() as u32)?;
        self.buf.extend_from_slice(v);
        Ok(())
    }
    fn serialize_none(self) -> Result<(), BridgeErr> {
        self.buf.push(0);
        Ok(())
    }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), BridgeErr> {
        self.buf.push(1);
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), BridgeErr> {
        Ok(())
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<(), BridgeErr> {
        Ok(())
    }
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
    ) -> Result<(), BridgeErr> {
        self.serialize_u32(variant_index)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<(), BridgeErr> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> Result<(), BridgeErr> {
        self.serialize_u32(variant_index)?;
        value.serialize(self)
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, BridgeErr> {
        let l = len.ok_or_else(|| BridgeErr("unknown seq len".to_string()))?;
        self.serialize_u32(l as u32)?;
        Ok(self)
    }
    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, BridgeErr> {
        Ok(self)
    }
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleStruct, BridgeErr> {
        Ok(self)
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, BridgeErr> {
        self.serialize_u32(variant_index)?;
        Ok(self)
    }
    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, BridgeErr> {
        let l = len.ok_or_else(|| BridgeErr("unknown map len".to_string()))?;
        self.serialize_u32(l as u32)?;
        Ok(self)
    }
    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, BridgeErr> {
        Ok(self)
    }
    fn serialize_struct_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, BridgeErr> {
        self.serialize_u32(variant_index)?;
        Ok(self)
    }
}

impl SerializeSeq for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeTuple for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeTupleStruct for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeTupleVariant for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeMap for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), BridgeErr> {
        key.serialize(&mut **self)
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeStruct for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}
impl SerializeStructVariant for &mut BridgeSer {
    type Ok = ();
    type Error = BridgeErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), BridgeErr> {
        value.serialize(&mut **self)
    }
    fn end(self) -> Result<(), BridgeErr> {
        Ok(())
    }
}

struct BridgeDe<'de> {
    data: &'de [u8],
    pos: usize,
}

impl<'de> BridgeDe<'de> {
    fn new(data: &'de [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'de [u8], BridgeErr> {
        if self.data.len().saturating_sub(self.pos) < n {
            return Err(BridgeErr("bridge EOF".to_string()));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn next_u32(&mut self) -> Result<u32, BridgeErr> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
}

struct BridgeSeq<'a, 'de> {
    de: &'a mut BridgeDe<'de>,
    remaining: usize,
}

impl<'de> SeqAccess<'de> for BridgeSeq<'_, 'de> {
    type Error = BridgeErr;
    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, BridgeErr> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }
    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}

struct BridgeEnum<'a, 'de> {
    de: &'a mut BridgeDe<'de>,
}

impl<'de> EnumAccess<'de> for BridgeEnum<'_, 'de> {
    type Error = BridgeErr;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), BridgeErr> {
        let val = seed.deserialize(&mut *self.de)?;
        Ok((val, self))
    }
}

impl<'de> VariantAccess<'de> for BridgeEnum<'_, 'de> {
    type Error = BridgeErr;
    fn unit_variant(self) -> Result<(), BridgeErr> {
        Ok(())
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, BridgeErr> {
        seed.deserialize(&mut *self.de)
    }
    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, BridgeErr> {
        visitor.visit_seq(BridgeSeq {
            de: self.de,
            remaining: len,
        })
    }
    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_seq(BridgeSeq {
            de: self.de,
            remaining: fields.len(),
        })
    }
}

impl<'de> de::Deserializer<'de> for &mut BridgeDe<'de> {
    type Error = BridgeErr;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, BridgeErr> {
        Err(BridgeErr(
            "deserialize_any unsupported in bridge".to_string(),
        ))
    }
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        visitor.visit_bool(self.take(1)?[0] != 0)
    }
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        visitor.visit_i8(self.take(1)?[0] as i8)
    }
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(2)?;
        visitor.visit_i16(i16::from_le_bytes([b[0], b[1]]))
    }
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(4)?;
        visitor.visit_i32(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(8)?;
        visitor.visit_i64(i64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        visitor.visit_u8(self.take(1)?[0])
    }
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(2)?;
        visitor.visit_u16(u16::from_le_bytes([b[0], b[1]]))
    }
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let v = self.next_u32()?;
        visitor.visit_u32(v)
    }
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(8)?;
        visitor.visit_u64(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let v = self.next_u32()?;
        visitor.visit_f32(f32::from_bits(v))
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let b = self.take(8)?;
        visitor.visit_f64(f64::from_bits(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ])))
    }
    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let code = self.next_u32()?;
        let ch = char::from_u32(code).ok_or_else(|| BridgeErr("invalid char".to_string()))?;
        visitor.visit_char(ch)
    }
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let len = self.next_u32()? as usize;
        let b = self.take(len)?;
        let s = std::str::from_utf8(b).map_err(|_| BridgeErr("invalid utf8".to_string()))?;
        visitor.visit_borrowed_str(s)
    }
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        self.deserialize_str(visitor)
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let len = self.next_u32()? as usize;
        let b = self.take(len)?;
        visitor.visit_borrowed_bytes(b)
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        self.deserialize_bytes(visitor)
    }
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        match self.take(1)?[0] {
            0 => visitor.visit_none(),
            1 => visitor.visit_some(self),
            _ => Err(BridgeErr("invalid option tag".to_string())),
        }
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        visitor.visit_unit()
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_unit()
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        let len = self.next_u32()? as usize;
        visitor.visit_seq(BridgeSeq {
            de: self,
            remaining: len,
        })
    }
    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_seq(BridgeSeq {
            de: self,
            remaining: len,
        })
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_seq(BridgeSeq {
            de: self,
            remaining: len,
        })
    }
    fn deserialize_map<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, BridgeErr> {
        Err(BridgeErr("deserialize_map unused in bridge".to_string()))
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_seq(BridgeSeq {
            de: self,
            remaining: fields.len(),
        })
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeErr> {
        visitor.visit_enum(BridgeEnum { de: self })
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, BridgeErr> {
        self.deserialize_u32(visitor)
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, BridgeErr> {
        Err(BridgeErr("deserialize_ignored_any unused".to_string()))
    }
}

fn bridge_convert<Src: Serialize, Dst: for<'de> Deserialize<'de>>(
    src: &Src,
) -> Result<Dst, SnapshotError> {
    let mut ser = BridgeSer::new();
    src.serialize(&mut ser)
        .map_err(|e| SnapshotError::InternalBridge(e.0))?;
    let mut de = BridgeDe::new(&ser.buf);
    Dst::deserialize(&mut de).map_err(|e| SnapshotError::InternalBridge(e.0))
}

#[derive(Serialize, Deserialize)]
struct RawRoaring {
    chunks: Vec<(u16, Container)>,
}

#[derive(Serialize, Deserialize)]
struct RawRangeIndex<K> {
    keys: Vec<K>,
    postings: Vec<RoaringBitSet>,
    prefix_card: Vec<u64>,
    skip_blocks: Vec<RoaringBitSet>,
}

#[derive(Serialize, Deserialize)]
struct RawTrieNode {
    edge_offset: u32,
    edge_len: u16,
    children: Vec<u32>,
    term_ids: Vec<u32>,
    subtree_max_freq: u32,
}

#[derive(Serialize, Deserialize)]
struct RawRadixTrie {
    nodes: Vec<RawTrieNode>,
    edge_arena: Vec<u8>,
}

// ============================================================================
// 4. RoaringBitSet Verbatim Container Codec & Zero-Copy View
// ============================================================================

fn write_roaring_payload(bs: &RoaringBitSet, out: &mut Vec<u8>) -> Result<(), SnapshotError> {
    let raw: RawRoaring = bridge_convert(bs)?;
    out.extend_from_slice(&(raw.chunks.len() as u32).to_le_bytes());
    for (hi, container) in raw.chunks {
        out.extend_from_slice(&hi.to_le_bytes());
        match container {
            Container::Array(vals) => {
                out.push(CONTAINER_TAG_ARRAY);
                out.extend_from_slice(&(vals.len() as u16).to_le_bytes());
                for v in vals {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            Container::Bitmap { words, cardinality } => {
                out.push(CONTAINER_TAG_BITMAP);
                out.extend_from_slice(&cardinality.to_le_bytes());
                for &w in words.iter() {
                    out.extend_from_slice(&w.to_le_bytes());
                }
            }
            Container::Run(runs) => {
                out.push(CONTAINER_TAG_RUN);
                out.extend_from_slice(&(runs.len() as u16).to_le_bytes());
                for r in runs {
                    out.extend_from_slice(&r.start.to_le_bytes());
                    out.extend_from_slice(&r.len_minus_1.to_le_bytes());
                }
            }
        }
    }
    Ok(())
}

fn read_roaring_payload(cur: &mut Cursor<'_>) -> Result<RoaringBitSet, SnapshotError> {
    let chunk_count = cur.read_u32()? as usize;
    // Each chunk is at least 2 (hi) + 1 (tag) + 2 (len) = 5 bytes
    cur.check_count(chunk_count, 5)?;
    let mut chunks = Vec::with_capacity(chunk_count);
    let mut prev_hi: Option<u16> = None;

    for _ in 0..chunk_count {
        let hi = cur.read_u16()?;
        if let Some(p) = prev_hi
            && hi <= p
        {
            return Err(SnapshotError::CorruptContainer(
                "chunk high keys are not strictly ascending",
            ));
        }
        prev_hi = Some(hi);

        let tag = cur.read_u8()?;
        let container = match tag {
            CONTAINER_TAG_ARRAY => {
                let len = cur.read_u16()? as usize;
                if len == 0 || len > MAX_ARRAY_LEN {
                    return Err(SnapshotError::CorruptContainer(
                        "Array container length out of range (1..=4096)",
                    ));
                }
                cur.check_count(len, 2)?;
                let mut vals = Vec::with_capacity(len);
                let mut prev: Option<u16> = None;
                for _ in 0..len {
                    let v = cur.read_u16()?;
                    if let Some(p) = prev
                        && v <= p
                    {
                        return Err(SnapshotError::CorruptContainer(
                            "Array container values are not strictly ascending",
                        ));
                    }
                    prev = Some(v);
                    vals.push(v);
                }
                Container::Array(vals)
            }
            CONTAINER_TAG_BITMAP => {
                let cardinality = cur.read_u32()?;
                if cardinality == 0 || cardinality > 65_536 {
                    return Err(SnapshotError::CorruptContainer(
                        "Bitmap cardinality out of range (1..=65536)",
                    ));
                }
                cur.check_count(BITMAP_WORDS, 8)?;
                let mut words = Box::new([0u64; BITMAP_WORDS]);
                let mut pop = 0u32;
                for w in words.iter_mut() {
                    let word = cur.read_u64()?;
                    pop += word.count_ones();
                    *w = word;
                }
                if pop != cardinality {
                    return Err(SnapshotError::CorruptContainer(
                        "Bitmap popcount does not match stored cardinality",
                    ));
                }
                Container::Bitmap { words, cardinality }
            }
            CONTAINER_TAG_RUN => {
                let run_count = cur.read_u16()? as usize;
                if run_count == 0 {
                    return Err(SnapshotError::CorruptContainer("Run container has 0 runs"));
                }
                cur.check_count(run_count, 4)?;
                let mut runs = Vec::with_capacity(run_count);
                let mut prev_end: Option<u32> = None;
                for _ in 0..run_count {
                    let start = cur.read_u16()?;
                    let len_minus_1 = cur.read_u16()?;
                    let end = u32::from(start) + u32::from(len_minus_1);
                    if end > u32::from(u16::MAX) {
                        return Err(SnapshotError::CorruptContainer(
                            "Run16 overflows 16-bit container universe",
                        ));
                    }
                    if let Some(pe) = prev_end
                        && u32::from(start) <= pe
                    {
                        return Err(SnapshotError::CorruptContainer(
                            "Run16 intervals overlap or are unsorted",
                        ));
                    }
                    prev_end = Some(end);
                    runs.push(Run16::new(start, len_minus_1));
                }
                Container::Run(runs)
            }
            _ => {
                return Err(SnapshotError::CorruptContainer("unknown container tag"));
            }
        };
        chunks.push((hi, container));
    }

    bridge_convert(&RawRoaring { chunks })
}

/// Serializes a [`RoaringBitSet`] verbatim (preserving `Array`, `Bitmap`, and `Run` containers)
/// into a deterministic CRC32-protected `H2IX` binary snapshot.
pub fn encode_roaring_snapshot(bs: &RoaringBitSet) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    write_roaring_payload(bs, &mut payload)?;
    Ok(wrap_h2ix_frame(SnapshotKind::RoaringBitSet, &payload))
}

/// Deserializes and strictly validates a verbatim [`RoaringBitSet`] from an `H2IX` snapshot.
pub fn decode_roaring_snapshot(bytes: &[u8]) -> Result<RoaringBitSet, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::RoaringBitSet)?;
    let mut cur = Cursor::new(payload);
    let bs = read_roaring_payload(&mut cur)?;
    cur.finish()?;
    Ok(bs)
}

/// Zero-copy validated view over a [`RoaringBitSet`] inside an `H2IX` byte slice.
/// Supports `contains(id)` and container inspection directly on `&'a [u8]` without allocating.
#[derive(Debug, Clone)]
pub struct RoaringSnapshotView<'a> {
    payload: &'a [u8],
    chunks: Vec<(u16, ContainerKind, usize, usize)>, // (hi, kind, data_offset, count)
}

impl<'a> RoaringSnapshotView<'a> {
    /// Validates `H2IX` header, CRC-32, and chunk boundaries, returning a zero-copy queryable view.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, SnapshotError> {
        let payload = unwrap_h2ix_frame(bytes, SnapshotKind::RoaringBitSet)?;
        let mut cur = Cursor::new(payload);
        let chunk_count = cur.read_u32()? as usize;
        cur.check_count(chunk_count, 5)?;
        let mut chunks = Vec::with_capacity(chunk_count);
        let mut prev_hi: Option<u16> = None;

        for _ in 0..chunk_count {
            let hi = cur.read_u16()?;
            if let Some(p) = prev_hi
                && hi <= p
            {
                return Err(SnapshotError::CorruptContainer(
                    "chunk high keys are not strictly ascending",
                ));
            }
            prev_hi = Some(hi);
            let tag = cur.read_u8()?;
            match tag {
                CONTAINER_TAG_ARRAY => {
                    let len = cur.read_u16()? as usize;
                    if len == 0 || len > MAX_ARRAY_LEN {
                        return Err(SnapshotError::CorruptContainer(
                            "Array container length out of range",
                        ));
                    }
                    let data_offset = cur.pos;
                    let _ = cur.read_bytes(len * 2)?;
                    chunks.push((hi, ContainerKind::Array, data_offset, len));
                }
                CONTAINER_TAG_BITMAP => {
                    let card = cur.read_u32()?;
                    if card == 0 || card > 65_536 {
                        return Err(SnapshotError::CorruptContainer(
                            "Bitmap cardinality out of range",
                        ));
                    }
                    let data_offset = cur.pos;
                    let _ = cur.read_bytes(BITMAP_WORDS * 8)?;
                    chunks.push((hi, ContainerKind::Bitmap, data_offset, card as usize));
                }
                CONTAINER_TAG_RUN => {
                    let runs = cur.read_u16()? as usize;
                    if runs == 0 {
                        return Err(SnapshotError::CorruptContainer("Run container has 0 runs"));
                    }
                    let data_offset = cur.pos;
                    let _ = cur.read_bytes(runs * 4)?;
                    chunks.push((hi, ContainerKind::Run, data_offset, runs));
                }
                _ => return Err(SnapshotError::CorruptContainer("unknown container tag")),
            }
        }
        cur.finish()?;
        Ok(Self { payload, chunks })
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    pub fn container_kinds(&self) -> Vec<(u16, ContainerKind)> {
        self.chunks.iter().map(|&(hi, k, _, _)| (hi, k)).collect()
    }

    /// Zero-copy `contains(id)` evaluated directly against the raw `&'a [u8]` snapshot bytes.
    pub fn contains(&self, id: u32) -> bool {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        let Ok(idx) = self.chunks.binary_search_by_key(&hi, |&(k, _, _, _)| k) else {
            return false;
        };
        let (_, kind, off, count) = self.chunks[idx];
        match kind {
            ContainerKind::Array => {
                let mut left = 0usize;
                let mut right = count;
                while left < right {
                    let mid = left + (right - left) / 2;
                    let p = off + mid * 2;
                    let v = u16::from_le_bytes([self.payload[p], self.payload[p + 1]]);
                    match v.cmp(&lo) {
                        std::cmp::Ordering::Equal => return true,
                        std::cmp::Ordering::Less => left = mid + 1,
                        std::cmp::Ordering::Greater => right = mid,
                    }
                }
                false
            }
            ContainerKind::Bitmap => {
                let w_idx = (lo >> 6) as usize;
                let p = off + w_idx * 8;
                let word = u64::from_le_bytes([
                    self.payload[p],
                    self.payload[p + 1],
                    self.payload[p + 2],
                    self.payload[p + 3],
                    self.payload[p + 4],
                    self.payload[p + 5],
                    self.payload[p + 6],
                    self.payload[p + 7],
                ]);
                ((word >> (lo & 63)) & 1) != 0
            }
            ContainerKind::Run => {
                let mut left = 0usize;
                let mut right = count;
                while left < right {
                    let mid = left + (right - left) / 2;
                    let p = off + mid * 4;
                    let start = u16::from_le_bytes([self.payload[p], self.payload[p + 1]]);
                    let len_m1 = u16::from_le_bytes([self.payload[p + 2], self.payload[p + 3]]);
                    let end = start.saturating_add(len_m1);
                    if lo < start {
                        right = mid;
                    } else if lo > end {
                        left = mid + 1;
                    } else {
                        return true;
                    }
                }
                false
            }
        }
    }
}

// ============================================================================
// 5. SortedRangeIndex<u32> & SortedRangeIndex<u8> Codec
// ============================================================================

fn write_range_u32_payload(
    index: &SortedRangeIndex<u32>,
    out: &mut Vec<u8>,
) -> Result<(), SnapshotError> {
    let raw: RawRangeIndex<u32> = bridge_convert(index)?;
    out.extend_from_slice(&(raw.keys.len() as u32).to_le_bytes());
    for &k in &raw.keys {
        out.extend_from_slice(&k.to_le_bytes());
    }
    for &pc in &raw.prefix_card {
        out.extend_from_slice(&pc.to_le_bytes());
    }
    for bs in &raw.postings {
        write_roaring_payload(bs, out)?;
    }
    out.extend_from_slice(&(raw.skip_blocks.len() as u32).to_le_bytes());
    for sb in &raw.skip_blocks {
        write_roaring_payload(sb, out)?;
    }
    Ok(())
}

fn read_range_u32_payload(cur: &mut Cursor<'_>) -> Result<SortedRangeIndex<u32>, SnapshotError> {
    let n = cur.read_u32()? as usize;
    cur.check_count(n, 4)?;
    let mut keys = Vec::with_capacity(n);
    let mut prev_k: Option<u32> = None;
    for _ in 0..n {
        let k = cur.read_u32()?;
        if let Some(pk) = prev_k
            && k <= pk
        {
            return Err(SnapshotError::CorruptRangeIndex(
                "range keys are not strictly ascending",
            ));
        }
        prev_k = Some(k);
        keys.push(k);
    }

    let pc_len = n + 1;
    cur.check_count(pc_len, 8)?;
    let mut prefix_card = Vec::with_capacity(pc_len);
    for i in 0..pc_len {
        let v = cur.read_u64()?;
        if i == 0 && v != 0 {
            return Err(SnapshotError::CorruptRangeIndex("prefix_card[0] must be 0"));
        }
        if i > 0 && v < prefix_card[i - 1] {
            return Err(SnapshotError::CorruptRangeIndex(
                "prefix_card is not monotonic",
            ));
        }
        prefix_card.push(v);
    }

    cur.check_count(n, 4)?;
    let mut postings = Vec::with_capacity(n);
    for _ in 0..n {
        postings.push(read_roaring_payload(cur)?);
    }

    let expected_blocks = n.div_ceil(SKIP_BLOCK_SIZE);
    let sb_len = cur.read_u32()? as usize;
    if sb_len != expected_blocks {
        return Err(SnapshotError::CorruptRangeIndex(
            "skip_blocks count does not match distinct_keys / SKIP_BLOCK_SIZE",
        ));
    }
    cur.check_count(sb_len, 4)?;
    let mut skip_blocks = Vec::with_capacity(sb_len);
    for _ in 0..sb_len {
        skip_blocks.push(read_roaring_payload(cur)?);
    }

    bridge_convert(&RawRangeIndex {
        keys,
        postings,
        prefix_card,
        skip_blocks,
    })
}

fn write_range_u8_payload(
    index: &SortedRangeIndex<u8>,
    out: &mut Vec<u8>,
) -> Result<(), SnapshotError> {
    let raw: RawRangeIndex<u8> = bridge_convert(index)?;
    out.extend_from_slice(&(raw.keys.len() as u32).to_le_bytes());
    out.extend_from_slice(&raw.keys);
    for &pc in &raw.prefix_card {
        out.extend_from_slice(&pc.to_le_bytes());
    }
    for bs in &raw.postings {
        write_roaring_payload(bs, out)?;
    }
    out.extend_from_slice(&(raw.skip_blocks.len() as u32).to_le_bytes());
    for sb in &raw.skip_blocks {
        write_roaring_payload(sb, out)?;
    }
    Ok(())
}

fn read_range_u8_payload(cur: &mut Cursor<'_>) -> Result<SortedRangeIndex<u8>, SnapshotError> {
    let n = cur.read_u32()? as usize;
    if n > 256 {
        return Err(SnapshotError::CorruptRangeIndex(
            "u8 range index cannot have >256 distinct keys",
        ));
    }
    let key_bytes = cur.read_bytes(n)?;
    let mut keys = Vec::with_capacity(n);
    let mut prev_k: Option<u8> = None;
    for &k in key_bytes {
        if let Some(pk) = prev_k
            && k <= pk
        {
            return Err(SnapshotError::CorruptRangeIndex(
                "u8 range keys are not strictly ascending",
            ));
        }
        prev_k = Some(k);
        keys.push(k);
    }

    let pc_len = n + 1;
    cur.check_count(pc_len, 8)?;
    let mut prefix_card = Vec::with_capacity(pc_len);
    for i in 0..pc_len {
        let v = cur.read_u64()?;
        if i == 0 && v != 0 {
            return Err(SnapshotError::CorruptRangeIndex("prefix_card[0] must be 0"));
        }
        if i > 0 && v < prefix_card[i - 1] {
            return Err(SnapshotError::CorruptRangeIndex(
                "prefix_card is not monotonic",
            ));
        }
        prefix_card.push(v);
    }

    cur.check_count(n, 4)?;
    let mut postings = Vec::with_capacity(n);
    for _ in 0..n {
        postings.push(read_roaring_payload(cur)?);
    }

    let expected_blocks = n.div_ceil(SKIP_BLOCK_SIZE);
    let sb_len = cur.read_u32()? as usize;
    if sb_len != expected_blocks {
        return Err(SnapshotError::CorruptRangeIndex(
            "skip_blocks count mismatch",
        ));
    }
    cur.check_count(sb_len, 4)?;
    let mut skip_blocks = Vec::with_capacity(sb_len);
    for _ in 0..sb_len {
        skip_blocks.push(read_roaring_payload(cur)?);
    }

    bridge_convert(&RawRangeIndex {
        keys,
        postings,
        prefix_card,
        skip_blocks,
    })
}

/// Serializes a [`SortedRangeIndex<u32>`] into a deterministic CRC32-protected `H2IX` snapshot.
pub fn encode_range_index_u32_snapshot(
    index: &SortedRangeIndex<u32>,
) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    write_range_u32_payload(index, &mut payload)?;
    Ok(wrap_h2ix_frame(SnapshotKind::SortedRangeIndexU32, &payload))
}

/// Deserializes and strictly validates a [`SortedRangeIndex<u32>`] from an `H2IX` snapshot.
pub fn decode_range_index_u32_snapshot(
    bytes: &[u8],
) -> Result<SortedRangeIndex<u32>, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::SortedRangeIndexU32)?;
    let mut cur = Cursor::new(payload);
    let idx = read_range_u32_payload(&mut cur)?;
    cur.finish()?;
    Ok(idx)
}

/// Serializes a [`SortedRangeIndex<u8>`] into a deterministic CRC32-protected `H2IX` snapshot.
pub fn encode_range_index_u8_snapshot(
    index: &SortedRangeIndex<u8>,
) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    write_range_u8_payload(index, &mut payload)?;
    Ok(wrap_h2ix_frame(SnapshotKind::SortedRangeIndexU8, &payload))
}

/// Deserializes and strictly validates a [`SortedRangeIndex<u8>`] from an `H2IX` snapshot.
pub fn decode_range_index_u8_snapshot(bytes: &[u8]) -> Result<SortedRangeIndex<u8>, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::SortedRangeIndexU8)?;
    let mut cur = Cursor::new(payload);
    let idx = read_range_u8_payload(&mut cur)?;
    cur.finish()?;
    Ok(idx)
}

// ============================================================================
// 6. RadixTrie Binary Codec
// ============================================================================

fn write_radix_trie_payload(trie: &RadixTrie, out: &mut Vec<u8>) -> Result<(), SnapshotError> {
    let raw: RawRadixTrie = bridge_convert(trie)?;
    out.extend_from_slice(&(raw.edge_arena.len() as u32).to_le_bytes());
    out.extend_from_slice(&raw.edge_arena);
    out.extend_from_slice(&(raw.nodes.len() as u32).to_le_bytes());
    for node in &raw.nodes {
        out.extend_from_slice(&node.edge_offset.to_le_bytes());
        out.extend_from_slice(&node.edge_len.to_le_bytes());
        out.extend_from_slice(&node.subtree_max_freq.to_le_bytes());
        out.extend_from_slice(&(node.children.len() as u32).to_le_bytes());
        for &ch in &node.children {
            out.extend_from_slice(&ch.to_le_bytes());
        }
        out.extend_from_slice(&(node.term_ids.len() as u32).to_le_bytes());
        for &tid in &node.term_ids {
            out.extend_from_slice(&tid.to_le_bytes());
        }
    }
    Ok(())
}

fn read_radix_trie_payload(cur: &mut Cursor<'_>) -> Result<RadixTrie, SnapshotError> {
    let arena_len = cur.read_u32()? as usize;
    let edge_arena = cur.read_bytes(arena_len)?.to_vec();
    let node_count = cur.read_u32()? as usize;
    if node_count == 0 {
        return Err(SnapshotError::CorruptRadixTrie(
            "RadixTrie must contain at least root node",
        ));
    }
    // Each node has at least 4+2+4+4+4 = 18 bytes
    cur.check_count(node_count, 18)?;

    let mut nodes = Vec::with_capacity(node_count);
    for nid in 0..node_count {
        let edge_offset = cur.read_u32()?;
        let edge_len = cur.read_u16()?;
        let end = (edge_offset as usize)
            .checked_add(edge_len as usize)
            .ok_or(SnapshotError::CorruptRadixTrie("edge offset overflow"))?;
        if end > edge_arena.len() {
            return Err(SnapshotError::CorruptRadixTrie(
                "node edge slice exceeds edge_arena bounds",
            ));
        }
        let subtree_max_freq = cur.read_u32()?;

        let ch_len = cur.read_u32()? as usize;
        cur.check_count(ch_len, 4)?;
        let mut children = Vec::with_capacity(ch_len);
        for _ in 0..ch_len {
            let ch = cur.read_u32()?;
            if (ch as usize) >= node_count || (ch as usize) == nid {
                return Err(SnapshotError::CorruptRadixTrie(
                    "child node index out of bounds or self-loop",
                ));
            }
            children.push(ch);
        }

        let tid_len = cur.read_u32()? as usize;
        cur.check_count(tid_len, 4)?;
        let mut term_ids = Vec::with_capacity(tid_len);
        for _ in 0..tid_len {
            term_ids.push(cur.read_u32()?);
        }

        nodes.push(RawTrieNode {
            edge_offset,
            edge_len,
            children,
            term_ids,
            subtree_max_freq,
        });
    }

    bridge_convert(&RawRadixTrie { nodes, edge_arena })
}

/// Serializes a [`RadixTrie`] into a deterministic CRC32-protected `H2IX` snapshot.
pub fn encode_radix_trie_snapshot(trie: &RadixTrie) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    write_radix_trie_payload(trie, &mut payload)?;
    Ok(wrap_h2ix_frame(SnapshotKind::RadixTrie, &payload))
}

/// Deserializes and strictly validates a [`RadixTrie`] from an `H2IX` snapshot.
pub fn decode_radix_trie_snapshot(bytes: &[u8]) -> Result<RadixTrie, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::RadixTrie)?;
    let mut cur = Cursor::new(payload);
    let trie = read_radix_trie_payload(&mut cur)?;
    cur.finish()?;
    Ok(trie)
}

// ============================================================================
// 7. DocumentColumns Binary Codec & Zero-Copy Borrowed View
// ============================================================================

/// Minimum fixed bytes per row in `DocumentColumns` wire format:
/// u16(sec) + u32(para) + u32(flags) + u16(fs_min) + u16(fs_max) + u32(chars)
/// + u32(p0) + u32(p1) + u16(rows) + u16(cols) + u16(style) + u8(head)
/// + 8(text_off) + 8(text_lower_off) + 4(loc_len) + 1(cell_tag) = 54 bytes.
const COLUMNS_MIN_BYTES_PER_ROW: usize = 54;

fn write_columns_payload(cols: &DocumentColumns, out: &mut Vec<u8>) -> Result<(), SnapshotError> {
    let n = cols.len();
    if cols.section_ids.len() != n
        || cols.style_flags.len() != n
        || cols.font_size_q4.len() != n
        || cols.font_size_max_q4.len() != n
        || cols.char_counts.len() != n
        || cols.page_first.len() != n
        || cols.page_last.len() != n
        || cols.table_rows.len() != n
        || cols.table_cols.len() != n
        || cols.style_ids.len() != n
        || cols.heading_levels.len() != n
        || cols.text_offsets.len() != n
        || cols.text_lower_offsets.len() != n
        || cols.locations.len() != n
        || cols.table_cells.len() != n
    {
        return Err(SnapshotError::CorruptColumns(
            "inconsistent column vector lengths in DocumentColumns",
        ));
    }

    out.extend_from_slice(&(n as u32).to_le_bytes());
    for &v in &cols.section_ids {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.para_ids {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.style_flags {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.font_size_q4 {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.font_size_max_q4 {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.char_counts {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.page_first {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.page_last {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.table_rows {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.table_cols {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for &v in &cols.style_ids {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&cols.heading_levels);

    for &(off, len) in &cols.text_offsets {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    out.extend_from_slice(&(cols.text_arena.len() as u32).to_le_bytes());
    out.extend_from_slice(cols.text_arena.as_bytes());

    for &(off, len) in &cols.text_lower_offsets {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    out.extend_from_slice(&(cols.text_lower_arena.len() as u32).to_le_bytes());
    out.extend_from_slice(cols.text_lower_arena.as_bytes());

    for loc in &cols.locations {
        out.extend_from_slice(&(loc.len() as u32).to_le_bytes());
        out.extend_from_slice(loc.as_bytes());
    }

    for cell in &cols.table_cells {
        match cell {
            None => out.push(0),
            Some((t, r, c)) => {
                out.push(1);
                out.extend_from_slice(&(*t as u32).to_le_bytes());
                out.extend_from_slice(&(*r as u32).to_le_bytes());
                out.extend_from_slice(&(*c as u32).to_le_bytes());
            }
        }
    }
    Ok(())
}

fn read_columns_payload(cur: &mut Cursor<'_>) -> Result<DocumentColumns, SnapshotError> {
    let n = cur.read_u32()? as usize;
    cur.check_count(n, COLUMNS_MIN_BYTES_PER_ROW)?;

    let mut section_ids = Vec::with_capacity(n);
    for _ in 0..n {
        section_ids.push(cur.read_u16()?);
    }
    let mut para_ids = Vec::with_capacity(n);
    for _ in 0..n {
        para_ids.push(cur.read_u32()?);
    }
    let mut style_flags = Vec::with_capacity(n);
    for _ in 0..n {
        style_flags.push(cur.read_u32()?);
    }
    let mut font_size_q4 = Vec::with_capacity(n);
    for _ in 0..n {
        font_size_q4.push(cur.read_u16()?);
    }
    let mut font_size_max_q4 = Vec::with_capacity(n);
    for _ in 0..n {
        font_size_max_q4.push(cur.read_u16()?);
    }
    let mut char_counts = Vec::with_capacity(n);
    for _ in 0..n {
        char_counts.push(cur.read_u32()?);
    }
    let mut page_first = Vec::with_capacity(n);
    for _ in 0..n {
        page_first.push(cur.read_u32()?);
    }
    let mut page_last = Vec::with_capacity(n);
    for _ in 0..n {
        page_last.push(cur.read_u32()?);
    }
    let mut table_rows = Vec::with_capacity(n);
    for _ in 0..n {
        table_rows.push(cur.read_u16()?);
    }
    let mut table_cols = Vec::with_capacity(n);
    for _ in 0..n {
        table_cols.push(cur.read_u16()?);
    }
    let mut style_ids = Vec::with_capacity(n);
    for _ in 0..n {
        style_ids.push(cur.read_u16()?);
    }
    let heading_levels = cur.read_bytes(n)?.to_vec();

    let mut text_offsets = Vec::with_capacity(n);
    for _ in 0..n {
        let off = cur.read_u32()?;
        let len = cur.read_u32()?;
        text_offsets.push((off, len));
    }
    let text_arena = cur.read_str("text_arena")?.to_string();
    validate_arena_offsets(&text_offsets, &text_arena, "text_offsets")?;

    let mut text_lower_offsets = Vec::with_capacity(n);
    for _ in 0..n {
        let off = cur.read_u32()?;
        let len = cur.read_u32()?;
        text_lower_offsets.push((off, len));
    }
    let text_lower_arena = cur.read_str("text_lower_arena")?.to_string();
    validate_arena_offsets(&text_lower_offsets, &text_lower_arena, "text_lower_offsets")?;

    let mut locations = Vec::with_capacity(n);
    for _ in 0..n {
        locations.push(cur.read_str("locations")?.to_string());
    }

    let mut table_cells = Vec::with_capacity(n);
    for _ in 0..n {
        match cur.read_u8()? {
            0 => table_cells.push(None),
            1 => {
                let t = cur.read_u32()? as usize;
                let r = cur.read_u32()? as usize;
                let c = cur.read_u32()? as usize;
                table_cells.push(Some((t, r, c)));
            }
            _ => {
                return Err(SnapshotError::CorruptColumns(
                    "invalid Option tag in table_cells",
                ));
            }
        }
    }

    Ok(DocumentColumns {
        section_ids,
        para_ids,
        style_flags,
        font_size_q4,
        font_size_max_q4,
        char_counts,
        page_first,
        page_last,
        table_rows,
        table_cols,
        style_ids,
        heading_levels,
        text_offsets,
        text_arena,
        text_lower_offsets,
        text_lower_arena,
        locations,
        table_cells,
    })
}

fn validate_arena_offsets(
    offsets: &[(u32, u32)],
    arena: &str,
    _field: &'static str,
) -> Result<(), SnapshotError> {
    let total = arena.len();
    for &(off, len) in offsets {
        let start = off as usize;
        let end = start
            .checked_add(len as usize)
            .ok_or(SnapshotError::CorruptColumns("text arena offset overflow"))?;
        if end > total || !arena.is_char_boundary(start) || !arena.is_char_boundary(end) {
            return Err(SnapshotError::CorruptColumns(
                "text arena slice out of bounds or splits UTF-8 char",
            ));
        }
    }
    Ok(())
}

/// Serializes [`DocumentColumns`] into a deterministic CRC32-protected `H2IX` snapshot.
pub fn encode_document_columns_snapshot(cols: &DocumentColumns) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    write_columns_payload(cols, &mut payload)?;
    Ok(wrap_h2ix_frame(SnapshotKind::DocumentColumns, &payload))
}

/// Deserializes and strictly validates [`DocumentColumns`] from an `H2IX` snapshot.
pub fn decode_document_columns_snapshot(bytes: &[u8]) -> Result<DocumentColumns, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::DocumentColumns)?;
    let mut cur = Cursor::new(payload);
    let cols = read_columns_payload(&mut cur)?;
    cur.finish()?;
    Ok(cols)
}

/// Zero-copy validated view over a [`DocumentColumns`] `H2IX` snapshot buffer.
/// Borrows `text_arena` and `text_lower_arena` directly as `&'a str` with zero heap copies.
#[derive(Debug, Clone)]
pub struct ColumnsSnapshotView<'a> {
    payload: &'a [u8],
    row_count: usize,
    style_flags_off: usize,
    text_offsets_off: usize,
    text_arena: &'a str,
    text_lower_offsets_off: usize,
    text_lower_arena: &'a str,
}

impl<'a> ColumnsSnapshotView<'a> {
    /// Validates the `H2IX` header, CRC-32, UTF-8 arenas, and every row slice offset in place.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, SnapshotError> {
        let payload = unwrap_h2ix_frame(bytes, SnapshotKind::DocumentColumns)?;
        let mut cur = Cursor::new(payload);
        let n = cur.read_u32()? as usize;
        cur.check_count(n, COLUMNS_MIN_BYTES_PER_ROW)?;

        // Skip section_ids (2n), para_ids (4n) -> reach style_flags (4n)
        let _ = cur.read_bytes(n * 2)?;
        let _ = cur.read_bytes(n * 4)?;
        let style_flags_off = cur.pos;
        let _ = cur.read_bytes(n * 4)?;
        // Skip font_size_q4(2n), font_size_max_q4(2n), char_counts(4n), page_first(4n),
        // page_last(4n), table_rows(2n), table_cols(2n), style_ids(2n), heading_levels(1n) = 23n
        let _ = cur.read_bytes(n * 23)?;

        let text_offsets_off = cur.pos;
        let _ = cur.read_bytes(n * 8)?;
        let text_arena = cur.read_str("text_arena")?;
        for i in 0..n {
            let p = text_offsets_off + i * 8;
            let off =
                u32::from_le_bytes([payload[p], payload[p + 1], payload[p + 2], payload[p + 3]])
                    as usize;
            let len = u32::from_le_bytes([
                payload[p + 4],
                payload[p + 5],
                payload[p + 6],
                payload[p + 7],
            ]) as usize;
            let end = off
                .checked_add(len)
                .ok_or(SnapshotError::CorruptColumns("text offset overflow"))?;
            if end > text_arena.len()
                || !text_arena.is_char_boundary(off)
                || !text_arena.is_char_boundary(end)
            {
                return Err(SnapshotError::CorruptColumns(
                    "zero-copy text offset out of bounds or invalid UTF-8 boundary",
                ));
            }
        }

        let text_lower_offsets_off = cur.pos;
        let _ = cur.read_bytes(n * 8)?;
        let text_lower_arena = cur.read_str("text_lower_arena")?;
        for i in 0..n {
            let p = text_lower_offsets_off + i * 8;
            let off =
                u32::from_le_bytes([payload[p], payload[p + 1], payload[p + 2], payload[p + 3]])
                    as usize;
            let len = u32::from_le_bytes([
                payload[p + 4],
                payload[p + 5],
                payload[p + 6],
                payload[p + 7],
            ]) as usize;
            let end = off
                .checked_add(len)
                .ok_or(SnapshotError::CorruptColumns("text_lower offset overflow"))?;
            if end > text_lower_arena.len()
                || !text_lower_arena.is_char_boundary(off)
                || !text_lower_arena.is_char_boundary(end)
            {
                return Err(SnapshotError::CorruptColumns(
                    "zero-copy text_lower offset out of bounds or invalid UTF-8 boundary",
                ));
            }
        }

        // Validate remaining locations & table_cells
        for _ in 0..n {
            let _ = cur.read_str("locations")?;
        }
        for _ in 0..n {
            match cur.read_u8()? {
                0 => {}
                1 => {
                    let _ = cur.read_bytes(12)?;
                }
                _ => {
                    return Err(SnapshotError::CorruptColumns(
                        "invalid Option tag in table_cells",
                    ));
                }
            }
        }
        cur.finish()?;

        Ok(Self {
            payload,
            row_count: n,
            style_flags_off,
            text_offsets_off,
            text_arena,
            text_lower_offsets_off,
            text_lower_arena,
        })
    }

    #[inline]
    pub fn row_count(&self) -> usize {
        self.row_count
    }

    #[inline]
    pub fn text_arena(&self) -> &'a str {
        self.text_arena
    }

    #[inline]
    pub fn text_lower_arena(&self) -> &'a str {
        self.text_lower_arena
    }

    /// Zero-copy lookup of row `idx`'s original UTF-8 text directly from the snapshot buffer.
    #[inline]
    pub fn text(&self, idx: usize) -> Option<&'a str> {
        if idx >= self.row_count {
            return None;
        }
        let p = self.text_offsets_off + idx * 8;
        let off = u32::from_le_bytes([
            self.payload[p],
            self.payload[p + 1],
            self.payload[p + 2],
            self.payload[p + 3],
        ]) as usize;
        let len = u32::from_le_bytes([
            self.payload[p + 4],
            self.payload[p + 5],
            self.payload[p + 6],
            self.payload[p + 7],
        ]) as usize;
        Some(&self.text_arena[off..off + len])
    }

    /// Zero-copy lookup of row `idx`'s lowercased UTF-8 text directly from the snapshot buffer.
    #[inline]
    pub fn text_lower(&self, idx: usize) -> Option<&'a str> {
        if idx >= self.row_count {
            return None;
        }
        let p = self.text_lower_offsets_off + idx * 8;
        let off = u32::from_le_bytes([
            self.payload[p],
            self.payload[p + 1],
            self.payload[p + 2],
            self.payload[p + 3],
        ]) as usize;
        let len = u32::from_le_bytes([
            self.payload[p + 4],
            self.payload[p + 5],
            self.payload[p + 6],
            self.payload[p + 7],
        ]) as usize;
        Some(&self.text_lower_arena[off..off + len])
    }

    /// Zero-copy lookup of row `idx`'s bit-packed `style_flags`.
    #[inline]
    pub fn style_flags(&self, idx: usize) -> Option<u32> {
        if idx >= self.row_count {
            return None;
        }
        let p = self.style_flags_off + idx * 4;
        Some(u32::from_le_bytes([
            self.payload[p],
            self.payload[p + 1],
            self.payload[p + 2],
            self.payload[p + 3],
        ]))
    }
}

// ============================================================================
// 8. Unified Atomic IndexSnapshotBundle Codec
// ============================================================================

/// Atomic binary snapshot combining core Query Optimizer v4 structures under one `H2IX` CRC-32 frame.
#[derive(Debug, Clone)]
pub struct IndexSnapshotBundle {
    pub revision: u64,
    pub columns: DocumentColumns,
    pub font_size_index: SortedRangeIndex<u32>,
    pub page_index: SortedRangeIndex<u32>,
    pub heading_index: SortedRangeIndex<u8>,
    pub radix_trie: RadixTrie,
    pub roaring_sets: Vec<(String, RoaringBitSet)>,
}

/// Serializes an [`IndexSnapshotBundle`] deterministically (sorting named roaring sets by key)
/// into a single CRC32-protected `H2IX` binary snapshot.
pub fn encode_index_bundle(bundle: &IndexSnapshotBundle) -> Result<Vec<u8>, SnapshotError> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&bundle.revision.to_le_bytes());
    write_columns_payload(&bundle.columns, &mut payload)?;
    write_range_u32_payload(&bundle.font_size_index, &mut payload)?;
    write_range_u32_payload(&bundle.page_index, &mut payload)?;
    write_range_u8_payload(&bundle.heading_index, &mut payload)?;
    write_radix_trie_payload(&bundle.radix_trie, &mut payload)?;

    // Sort roaring_sets by name for guaranteed byte-for-byte determinism
    let mut sorted_refs: Vec<(&str, &RoaringBitSet)> = bundle
        .roaring_sets
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    sorted_refs.sort_by(|a, b| a.0.cmp(b.0));

    payload.extend_from_slice(&(sorted_refs.len() as u32).to_le_bytes());
    for (name, bs) in sorted_refs {
        payload.extend_from_slice(&(name.len() as u32).to_le_bytes());
        payload.extend_from_slice(name.as_bytes());
        write_roaring_payload(bs, &mut payload)?;
    }

    Ok(wrap_h2ix_frame(SnapshotKind::IndexBundle, &payload))
}

/// Deserializes and strictly validates an [`IndexSnapshotBundle`] from an `H2IX` snapshot.
pub fn decode_index_bundle(bytes: &[u8]) -> Result<IndexSnapshotBundle, SnapshotError> {
    let payload = unwrap_h2ix_frame(bytes, SnapshotKind::IndexBundle)?;
    let mut cur = Cursor::new(payload);
    let revision = cur.read_u64()?;
    let columns = read_columns_payload(&mut cur)?;
    let font_size_index = read_range_u32_payload(&mut cur)?;
    let page_index = read_range_u32_payload(&mut cur)?;
    let heading_index = read_range_u8_payload(&mut cur)?;
    let radix_trie = read_radix_trie_payload(&mut cur)?;

    let set_count = cur.read_u32()? as usize;
    cur.check_count(set_count, 8)?;
    let mut roaring_sets = Vec::with_capacity(set_count);
    for _ in 0..set_count {
        let name = cur.read_str("roaring_set_name")?.to_string();
        let bs = read_roaring_payload(&mut cur)?;
        roaring_sets.push((name, bs));
    }
    cur.finish()?;

    Ok(IndexSnapshotBundle {
        revision,
        columns,
        font_size_index,
        page_index,
        heading_index,
        radix_trie,
        roaring_sets,
    })
}

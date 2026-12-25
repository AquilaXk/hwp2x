//! Ultra-Compact Binary AST Snapshot Codec (`H2AST`).
//!
//! Wire layout (little-endian, 100% deterministic, WASM-safe):
//! ```text
//! [0..4]     Magic:          b"H2AS"
//! [4..6]     Schema version: u16 LE (currently 1)
//! [6..8]     Flags:          u16 LE (bit 0 = raw-deflate compressed body)
//! [8..N-4]   Body:           (raw or raw-deflate compressed)
//!              - varint(string_count)
//!              - string_count × (varint(byte_len) + UTF-8 bytes)
//!              - compact positional/key-interned binary AST stream
//! [N-4..N]   CRC32:          u32 LE (IEEE 802.3 over bytes [0..N-4])
//! ```
//!
//! Key space/speed wins over JSON:
//! - Struct field names and all repeated strings (font names, styles, commands, text)
//!   are interned once into the string table and referenced by 1–2 byte LEB128 IDs.
//! - Unsigned integers use LEB128; signed integers (`HwpUnit`, offsets) use ZigZag + LEB128.
//! - Enum variants are encoded as 1-byte LEB128 variant indices instead of strings.
//! - Fixed-size arrays/tuples omit length prefixes; `Vec<u8>` bytes are stored raw.
//! - Strict bounds, depth, non-canonical varint, deflate-bomb, and CRC32 checks guard
//!   against malformed or fuzzed payloads.

use crate::error::{Hwp2xError, Result};
use crate::model::Document;
use crate::serializer::pro::crc32_ieee;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess,
    Visitor,
};
use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant,
};
use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Write};

/// 4-byte `H2AST` binary snapshot magic header.
pub const H2AST_MAGIC: [u8; 4] = *b"H2AS";

/// Current `H2AST` wire schema version.
pub const H2AST_SCHEMA_VERSION: u16 = 1;

/// Header flag indicating the body (`[8..N-4]`) is raw-deflate compressed.
pub const H2AST_FLAG_DEFLATE: u16 = 1 << 0;

const KNOWN_FLAGS_MASK: u16 = H2AST_FLAG_DEFLATE;
const HEADER_LEN: usize = 8;
const TRAILER_LEN: usize = 4;
const MIN_FRAME_LEN: usize = HEADER_LEN + TRAILER_LEN;

/// Strict safety limits against malicious or fuzzed payloads.
const MAX_RECURSION_DEPTH: usize = 128;
const MAX_STRING_TABLE_ENTRIES: usize = 1_000_000;
const MAX_COLLECTION_LEN: usize = 16_777_216;
const MAX_DECOMPRESSED_BODY_BYTES: usize = 128 * 1024 * 1024;

/// Options controlling `H2AST` binary snapshot encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct H2astOptions {
    /// Wrap the string-interned binary body in raw-deflate for even smaller archival/cache snapshots.
    /// Defaults to `false` for minimum encode/decode latency in WASM worker IPC.
    pub compress: bool,
}

/// Decoded header & integrity metadata for an `H2AST` binary snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H2astHeader {
    pub magic: [u8; 4],
    pub version: u16,
    pub flags: u16,
    pub string_count: usize,
    pub body_len: usize,
    pub crc32: u32,
}

impl H2astHeader {
    #[inline]
    pub const fn is_compressed(&self) -> bool {
        (self.flags & H2AST_FLAG_DEFLATE) != 0
    }
}

/// Encode a canonical `Document` into an ultra-compact `H2AST` binary snapshot.
pub fn encode_ast_binary(doc: &Document) -> Result<Vec<u8>> {
    encode_ast_binary_with_options(doc, &H2astOptions::default())
}

/// Encode a canonical `Document` into an `H2AST` binary snapshot with explicit options.
pub fn encode_ast_binary_with_options(doc: &Document, opts: &H2astOptions) -> Result<Vec<u8>> {
    encode_value_binary(doc, opts)
}

/// Decode and integrity-verify a canonical `Document` from an `H2AST` binary snapshot.
pub fn decode_ast_binary(bytes: &[u8]) -> Result<Document> {
    decode_value_binary(bytes)
}

/// Encode any `serde::Serialize` value (e.g. `Document`, `DocumentLossless`) into `H2AST` format.
pub fn encode_value_binary<T: Serialize>(value: &T, opts: &H2astOptions) -> Result<Vec<u8>> {
    let mut ser = H2astSerializer::new();
    value
        .serialize(&mut ser)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST encode failed: {e}")))?;

    // Assemble uncompressed body: string table + payload.
    let approx_strings: usize = ser.strings.iter().map(|s| s.len() + 2).sum();
    let mut body = Vec::with_capacity(approx_strings + ser.payload.len() + 16);
    write_varint_u64(&mut body, ser.strings.len() as u64);
    for s in &ser.strings {
        write_varint_u64(&mut body, s.len() as u64);
        body.extend_from_slice(s.as_bytes());
    }
    body.extend_from_slice(&ser.payload);

    let (flags, wire_body) = if opts.compress {
        let mut enc = DeflateEncoder::new(Vec::with_capacity(body.len() / 2), Compression::fast());
        enc.write_all(&body)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST deflate write failed: {e}")))?;
        let compressed = enc
            .finish()
            .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST deflate finish failed: {e}")))?;
        (H2AST_FLAG_DEFLATE, compressed)
    } else {
        (0u16, body)
    };

    let mut frame = Vec::with_capacity(HEADER_LEN + wire_body.len() + TRAILER_LEN);
    frame.extend_from_slice(&H2AST_MAGIC);
    frame.extend_from_slice(&H2AST_SCHEMA_VERSION.to_le_bytes());
    frame.extend_from_slice(&flags.to_le_bytes());
    frame.extend_from_slice(&wire_body);

    let crc = crc32_ieee(&frame);
    frame.extend_from_slice(&crc.to_le_bytes());
    Ok(frame)
}

/// Decode and integrity-verify any `serde::DeserializeOwned` value from `H2AST` format.
pub fn decode_value_binary<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let (header, owned_body) = unwrap_and_verify_frame(bytes)?;
    let body_slice: &[u8] = match &owned_body {
        Some(buf) => buf.as_slice(),
        None => &bytes[HEADER_LEN..bytes.len() - TRAILER_LEN],
    };

    let mut de = H2astDeserializer::from_body(body_slice)?;
    debug_assert_eq!(de.strings.len(), header.string_count);
    let value = T::deserialize(&mut de)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST decode failed: {e}")))?;
    if de.pos != de.input.len() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST trailing garbage: {} unconsumed byte(s)",
            de.input.len() - de.pos
        )));
    }
    Ok(value)
}

/// Inspect and verify the header, string table count, and CRC32 of an `H2AST` snapshot
/// without full AST deserialization.
pub fn inspect_ast_binary(bytes: &[u8]) -> Result<H2astHeader> {
    let (header, _) = unwrap_and_verify_frame(bytes)?;
    Ok(header)
}

fn unwrap_and_verify_frame(bytes: &[u8]) -> Result<(H2astHeader, Option<Vec<u8>>)> {
    if bytes.len() < MIN_FRAME_LEN {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST payload too short: {} bytes (minimum {MIN_FRAME_LEN})",
            bytes.len()
        )));
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if magic != H2AST_MAGIC {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST invalid magic: expected {:?}, got {:?}",
            H2AST_MAGIC, magic
        )));
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != H2AST_SCHEMA_VERSION {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST unsupported schema version: {version} (expected {H2AST_SCHEMA_VERSION})"
        )));
    }
    let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
    if (flags & !KNOWN_FLAGS_MASK) != 0 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST unknown header flags: 0x{flags:04X}"
        )));
    }

    let trailer_off = bytes.len() - TRAILER_LEN;
    let stored_crc = u32::from_le_bytes([
        bytes[trailer_off],
        bytes[trailer_off + 1],
        bytes[trailer_off + 2],
        bytes[trailer_off + 3],
    ]);
    let computed_crc = crc32_ieee(&bytes[..trailer_off]);
    if stored_crc != computed_crc {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST CRC32 mismatch: expected 0x{stored_crc:08X}, computed 0x{computed_crc:08X}"
        )));
    }

    let raw_body = &bytes[HEADER_LEN..trailer_off];
    let owned_body = if (flags & H2AST_FLAG_DEFLATE) != 0 {
        let mut decoder = DeflateDecoder::new(raw_body);
        let mut inflated = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let n = decoder.read(&mut chunk).map_err(|e| {
                Hwp2xError::InvalidFormat(format!("H2AST deflate inflate failed: {e}"))
            })?;
            if n == 0 {
                break;
            }
            if inflated.len().saturating_add(n) > MAX_DECOMPRESSED_BODY_BYTES {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "H2AST inflated payload exceeds safety limit ({MAX_DECOMPRESSED_BODY_BYTES} bytes)"
                )));
            }
            inflated.extend_from_slice(&chunk[..n]);
        }
        Some(inflated)
    } else {
        None
    };

    let body_ref: &[u8] = match &owned_body {
        Some(buf) => buf.as_slice(),
        None => raw_body,
    };

    let mut pos = 0usize;
    let string_count_u64 = read_varint_u64(body_ref, &mut pos)
        .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST invalid string table count: {e}")))?;
    let string_count = usize::try_from(string_count_u64)
        .map_err(|_| Hwp2xError::InvalidFormat("H2AST string table count overflow".to_string()))?;
    if string_count > MAX_STRING_TABLE_ENTRIES {
        return Err(Hwp2xError::InvalidFormat(format!(
            "H2AST string table count {string_count} exceeds limit {MAX_STRING_TABLE_ENTRIES}"
        )));
    }

    let header = H2astHeader {
        magic,
        version,
        flags,
        string_count,
        body_len: body_ref.len(),
        crc32: stored_crc,
    };
    Ok((header, owned_body))
}

// ── LEB128 & ZigZag Primitives ───────────────────────────────────────────────

#[inline]
fn write_varint_u64(out: &mut Vec<u8>, mut val: u64) {
    while val >= 0x80 {
        out.push(((val as u8) & 0x7F) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

#[inline]
fn write_varint_u128(out: &mut Vec<u8>, mut val: u128) {
    while val >= 0x80 {
        out.push(((val as u8) & 0x7F) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

#[inline]
const fn zigzag_encode_i64(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
const fn zigzag_decode_i64(z: u64) -> i64 {
    ((z >> 1) as i64) ^ -((z & 1) as i64)
}

#[inline]
const fn zigzag_encode_i128(v: i128) -> u128 {
    ((v << 1) ^ (v >> 127)) as u128
}

#[inline]
const fn zigzag_decode_i128(z: u128) -> i128 {
    ((z >> 1) as i128) ^ -((z & 1) as i128)
}

fn read_varint_u64(input: &[u8], pos: &mut usize) -> std::result::Result<u64, CodecError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for byte_idx in 0..10 {
        if *pos >= input.len() {
            return Err(CodecError("unexpected EOF while reading u64 varint".into()));
        }
        let b = input[*pos];
        *pos += 1;
        // 10th byte (shift == 63) can only carry bit 0 (value 0 or 1) without overflowing u64.
        if byte_idx == 9 && b > 1 {
            return Err(CodecError("u64 varint overflow".into()));
        }
        result |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(CodecError("overlong u64 varint (>10 bytes)".into()))
}

fn read_varint_u128(input: &[u8], pos: &mut usize) -> std::result::Result<u128, CodecError> {
    let mut result = 0u128;
    let mut shift = 0u32;
    for byte_idx in 0..19 {
        if *pos >= input.len() {
            return Err(CodecError(
                "unexpected EOF while reading u128 varint".into(),
            ));
        }
        let b = input[*pos];
        *pos += 1;
        if byte_idx == 18 && b > 3 {
            return Err(CodecError("u128 varint overflow".into()));
        }
        result |= u128::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err(CodecError("overlong u128 varint (>19 bytes)".into()))
}

// ── Internal Serde Error ─────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct CodecError(String);

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CodecError {}

impl ser::Error for CodecError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

impl de::Error for CodecError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

// ── H2AST Serde Serializer ───────────────────────────────────────────────────

struct H2astSerializer {
    string_map: HashMap<String, u32>,
    strings: Vec<String>,
    payload: Vec<u8>,
}

impl H2astSerializer {
    fn new() -> Self {
        Self {
            string_map: HashMap::with_capacity(256),
            strings: Vec::with_capacity(256),
            payload: Vec::with_capacity(4096),
        }
    }

    #[inline]
    fn intern(&mut self, s: &str) -> std::result::Result<u32, CodecError> {
        if let Some(&id) = self.string_map.get(s) {
            return Ok(id);
        }
        if self.strings.len() >= MAX_STRING_TABLE_ENTRIES {
            return Err(CodecError(format!(
                "string table exceeded maximum entries ({MAX_STRING_TABLE_ENTRIES})"
            )));
        }
        let id = self.strings.len() as u32;
        let owned = s.to_owned();
        self.strings.push(owned.clone());
        self.string_map.insert(owned, id);
        Ok(id)
    }
}

impl<'a> ser::Serializer for &'a mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    type SerializeSeq = SeqSerializer<'a>;
    type SerializeTuple = &'a mut H2astSerializer;
    type SerializeTupleStruct = &'a mut H2astSerializer;
    type SerializeTupleVariant = &'a mut H2astSerializer;
    type SerializeMap = MapSerializer<'a>;
    type SerializeStruct = &'a mut H2astSerializer;
    type SerializeStructVariant = &'a mut H2astSerializer;

    #[inline]
    fn serialize_bool(self, v: bool) -> std::result::Result<(), CodecError> {
        self.payload.push(u8::from(v));
        Ok(())
    }

    #[inline]
    fn serialize_i8(self, v: i8) -> std::result::Result<(), CodecError> {
        self.payload.push(v as u8);
        Ok(())
    }

    #[inline]
    fn serialize_i16(self, v: i16) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, zigzag_encode_i64(i64::from(v)));
        Ok(())
    }

    #[inline]
    fn serialize_i32(self, v: i32) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, zigzag_encode_i64(i64::from(v)));
        Ok(())
    }

    #[inline]
    fn serialize_i64(self, v: i64) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, zigzag_encode_i64(v));
        Ok(())
    }

    #[inline]
    fn serialize_i128(self, v: i128) -> std::result::Result<(), CodecError> {
        write_varint_u128(&mut self.payload, zigzag_encode_i128(v));
        Ok(())
    }

    #[inline]
    fn serialize_u8(self, v: u8) -> std::result::Result<(), CodecError> {
        self.payload.push(v);
        Ok(())
    }

    #[inline]
    fn serialize_u16(self, v: u16) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, u64::from(v));
        Ok(())
    }

    #[inline]
    fn serialize_u32(self, v: u32) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, u64::from(v));
        Ok(())
    }

    #[inline]
    fn serialize_u64(self, v: u64) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, v);
        Ok(())
    }

    #[inline]
    fn serialize_u128(self, v: u128) -> std::result::Result<(), CodecError> {
        write_varint_u128(&mut self.payload, v);
        Ok(())
    }

    #[inline]
    fn serialize_f32(self, v: f32) -> std::result::Result<(), CodecError> {
        self.payload.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }

    #[inline]
    fn serialize_f64(self, v: f64) -> std::result::Result<(), CodecError> {
        self.payload.extend_from_slice(&v.to_bits().to_le_bytes());
        Ok(())
    }

    #[inline]
    fn serialize_char(self, v: char) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, u64::from(v as u32));
        Ok(())
    }

    #[inline]
    fn serialize_str(self, v: &str) -> std::result::Result<(), CodecError> {
        let id = self.intern(v)?;
        write_varint_u64(&mut self.payload, u64::from(id));
        Ok(())
    }

    #[inline]
    fn serialize_bytes(self, v: &[u8]) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, v.len() as u64);
        self.payload.extend_from_slice(v);
        Ok(())
    }

    #[inline]
    fn serialize_none(self) -> std::result::Result<(), CodecError> {
        self.payload.push(0);
        Ok(())
    }

    #[inline]
    fn serialize_some<T: ?Sized + Serialize>(
        self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        self.payload.push(1);
        value.serialize(self)
    }

    #[inline]
    fn serialize_unit(self) -> std::result::Result<(), CodecError> {
        Ok(())
    }

    #[inline]
    fn serialize_unit_struct(self, _name: &'static str) -> std::result::Result<(), CodecError> {
        Ok(())
    }

    #[inline]
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
    ) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, u64::from(variant_index));
        Ok(())
    }

    #[inline]
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        value.serialize(self)
    }

    #[inline]
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        write_varint_u64(&mut self.payload, u64::from(variant_index));
        value.serialize(self)
    }

    fn serialize_seq(
        self,
        len: Option<usize>,
    ) -> std::result::Result<Self::SerializeSeq, CodecError> {
        match len {
            Some(n) => {
                write_varint_u64(&mut self.payload, n as u64);
                Ok(SeqSerializer::Direct(self))
            }
            None => Ok(SeqSerializer::Buffered {
                parent: self,
                count: 0,
                buf: Vec::new(),
            }),
        }
    }

    fn serialize_tuple(self, _len: usize) -> std::result::Result<Self::SerializeTuple, CodecError> {
        Ok(self)
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> std::result::Result<Self::SerializeTupleStruct, CodecError> {
        Ok(self)
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> std::result::Result<Self::SerializeTupleVariant, CodecError> {
        write_varint_u64(&mut self.payload, u64::from(variant_index));
        Ok(self)
    }

    fn serialize_map(
        self,
        len: Option<usize>,
    ) -> std::result::Result<Self::SerializeMap, CodecError> {
        match len {
            Some(n) => {
                write_varint_u64(&mut self.payload, n as u64);
                Ok(MapSerializer::Direct(self))
            }
            None => Ok(MapSerializer::Buffered {
                parent: self,
                count: 0,
                buf: Vec::new(),
            }),
        }
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> std::result::Result<Self::SerializeStruct, CodecError> {
        Ok(self)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> std::result::Result<Self::SerializeStructVariant, CodecError> {
        write_varint_u64(&mut self.payload, u64::from(variant_index));
        Ok(self)
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

enum SeqSerializer<'a> {
    Direct(&'a mut H2astSerializer),
    Buffered {
        parent: &'a mut H2astSerializer,
        count: usize,
        buf: Vec<u8>,
    },
}

impl SerializeSeq for SeqSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_element<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        match self {
            Self::Direct(ser) => value.serialize(&mut **ser),
            Self::Buffered { parent, count, buf } => {
                let saved = std::mem::take(&mut parent.payload);
                let res = value.serialize(&mut **parent);
                let elem_bytes = std::mem::replace(&mut parent.payload, saved);
                res?;
                buf.extend_from_slice(&elem_bytes);
                *count += 1;
                Ok(())
            }
        }
    }

    fn end(self) -> std::result::Result<(), CodecError> {
        match self {
            Self::Direct(_) => Ok(()),
            Self::Buffered { parent, count, buf } => {
                write_varint_u64(&mut parent.payload, count as u64);
                parent.payload.extend_from_slice(&buf);
                Ok(())
            }
        }
    }
}

enum MapSerializer<'a> {
    Direct(&'a mut H2astSerializer),
    Buffered {
        parent: &'a mut H2astSerializer,
        count: usize,
        buf: Vec<u8>,
    },
}

impl SerializeMap for MapSerializer<'_> {
    type Ok = ();
    type Error = CodecError;

    fn serialize_key<T: ?Sized + Serialize>(
        &mut self,
        key: &T,
    ) -> std::result::Result<(), CodecError> {
        match self {
            Self::Direct(ser) => key.serialize(&mut **ser),
            Self::Buffered { parent, count, buf } => {
                let saved = std::mem::take(&mut parent.payload);
                let res = key.serialize(&mut **parent);
                let key_bytes = std::mem::replace(&mut parent.payload, saved);
                res?;
                buf.extend_from_slice(&key_bytes);
                *count += 1;
                Ok(())
            }
        }
    }

    fn serialize_value<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        match self {
            Self::Direct(ser) => value.serialize(&mut **ser),
            Self::Buffered { parent, buf, .. } => {
                let saved = std::mem::take(&mut parent.payload);
                let res = value.serialize(&mut **parent);
                let val_bytes = std::mem::replace(&mut parent.payload, saved);
                res?;
                buf.extend_from_slice(&val_bytes);
                Ok(())
            }
        }
    }

    fn end(self) -> std::result::Result<(), CodecError> {
        match self {
            Self::Direct(_) => Ok(()),
            Self::Buffered { parent, count, buf } => {
                write_varint_u64(&mut parent.payload, count as u64);
                parent.payload.extend_from_slice(&buf);
                Ok(())
            }
        }
    }
}

impl SerializeTuple for &mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    #[inline]
    fn serialize_element<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        value.serialize(&mut **self)
    }

    #[inline]
    fn end(self) -> std::result::Result<(), CodecError> {
        Ok(())
    }
}

impl SerializeTupleStruct for &mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        value.serialize(&mut **self)
    }

    #[inline]
    fn end(self) -> std::result::Result<(), CodecError> {
        Ok(())
    }
}

impl SerializeTupleVariant for &mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        value.serialize(&mut **self)
    }

    #[inline]
    fn end(self) -> std::result::Result<(), CodecError> {
        Ok(())
    }
}

/// Structs use 0-terminated interned-key framing (`varint(key_id + 1)` + value ..., then `0x00`),
/// cleanly supporting `#[serde(skip_serializing_if = ...)]` and `#[serde(default)]` in a single pass.
impl SerializeStruct for &mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        let id = self.intern(key)?;
        write_varint_u64(&mut self.payload, u64::from(id) + 1);
        value.serialize(&mut **self)
    }

    #[inline]
    fn skip_field(&mut self, _key: &'static str) -> std::result::Result<(), CodecError> {
        Ok(())
    }

    #[inline]
    fn end(self) -> std::result::Result<(), CodecError> {
        self.payload.push(0);
        Ok(())
    }
}

impl SerializeStructVariant for &mut H2astSerializer {
    type Ok = ();
    type Error = CodecError;

    #[inline]
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> std::result::Result<(), CodecError> {
        let id = self.intern(key)?;
        write_varint_u64(&mut self.payload, u64::from(id) + 1);
        value.serialize(&mut **self)
    }

    #[inline]
    fn skip_field(&mut self, _key: &'static str) -> std::result::Result<(), CodecError> {
        Ok(())
    }

    #[inline]
    fn end(self) -> std::result::Result<(), CodecError> {
        self.payload.push(0);
        Ok(())
    }
}

// ── H2AST Serde Deserializer ─────────────────────────────────────────────────

struct H2astDeserializer<'de> {
    input: &'de [u8],
    pos: usize,
    strings: Vec<&'de str>,
    depth: usize,
}

impl<'de> H2astDeserializer<'de> {
    fn from_body(body: &'de [u8]) -> Result<Self> {
        let mut pos = 0usize;
        let count_u64 = read_varint_u64(body, &mut pos)
            .map_err(|e| Hwp2xError::InvalidFormat(format!("H2AST string table header: {e}")))?;
        let count = usize::try_from(count_u64).map_err(|_| {
            Hwp2xError::InvalidFormat("H2AST string table count overflows usize".to_string())
        })?;
        if count > MAX_STRING_TABLE_ENTRIES {
            return Err(Hwp2xError::InvalidFormat(format!(
                "H2AST string table count {count} exceeds limit {MAX_STRING_TABLE_ENTRIES}"
            )));
        }
        // Each string requires at least 1 byte (varint length 0), so count cannot exceed remaining bytes.
        if count > body.len().saturating_sub(pos) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "H2AST truncated string table: declared {count} entries with {} remaining bytes",
                body.len().saturating_sub(pos)
            )));
        }

        let mut strings = Vec::with_capacity(count.min(4096));
        for idx in 0..count {
            let slen_u64 = read_varint_u64(body, &mut pos).map_err(|e| {
                Hwp2xError::InvalidFormat(format!("H2AST string[{idx}] length: {e}"))
            })?;
            let slen = usize::try_from(slen_u64).map_err(|_| {
                Hwp2xError::InvalidFormat(format!("H2AST string[{idx}] length overflow"))
            })?;
            let end = pos.checked_add(slen).ok_or_else(|| {
                Hwp2xError::InvalidFormat(format!("H2AST string[{idx}] offset overflow"))
            })?;
            if end > body.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "H2AST string[{idx}] out of bounds: need {slen} bytes at {pos}, len {}",
                    body.len()
                )));
            }
            let s = std::str::from_utf8(&body[pos..end]).map_err(|e| {
                Hwp2xError::InvalidFormat(format!("H2AST string[{idx}] invalid UTF-8: {e}"))
            })?;
            pos = end;
            strings.push(s);
        }

        Ok(Self {
            input: body,
            pos,
            strings,
            depth: 0,
        })
    }

    #[inline]
    fn enter_nested(&mut self) -> std::result::Result<(), CodecError> {
        if self.depth >= MAX_RECURSION_DEPTH {
            return Err(CodecError(format!(
                "nesting depth exceeded safety limit ({MAX_RECURSION_DEPTH})"
            )));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline]
    fn leave_nested(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.input.len().saturating_sub(self.pos)
    }

    #[inline]
    fn read_u8(&mut self) -> std::result::Result<u8, CodecError> {
        if self.pos >= self.input.len() {
            return Err(CodecError("unexpected EOF reading byte".into()));
        }
        let b = self.input[self.pos];
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    fn read_exact(&mut self, len: usize) -> std::result::Result<&'de [u8], CodecError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| CodecError("slice offset overflow".into()))?;
        if end > self.input.len() {
            return Err(CodecError(format!(
                "unexpected EOF: need {len} bytes, only {} remaining",
                self.remaining()
            )));
        }
        let slice = &self.input[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn read_u64_varint(&mut self) -> std::result::Result<u64, CodecError> {
        read_varint_u64(self.input, &mut self.pos)
    }

    #[inline]
    fn read_u128_varint(&mut self) -> std::result::Result<u128, CodecError> {
        read_varint_u128(self.input, &mut self.pos)
    }

    #[inline]
    fn read_interned_str(&mut self) -> std::result::Result<&'de str, CodecError> {
        let id_u64 = self.read_u64_varint()?;
        let id = usize::try_from(id_u64).map_err(|_| CodecError("string id overflow".into()))?;
        self.strings
            .get(id)
            .copied()
            .ok_or_else(|| CodecError(format!("string table index {id} out of bounds")))
    }

    #[inline]
    fn read_collection_len(&mut self) -> std::result::Result<usize, CodecError> {
        let len_u64 = self.read_u64_varint()?;
        let len = usize::try_from(len_u64)
            .map_err(|_| CodecError("collection length overflow".into()))?;
        if len > MAX_COLLECTION_LEN {
            return Err(CodecError(format!(
                "collection length {len} exceeds safety limit {MAX_COLLECTION_LEN}"
            )));
        }
        Ok(len)
    }
}

impl<'de> de::Deserializer<'de> for &mut H2astDeserializer<'de> {
    type Error = CodecError;

    fn deserialize_any<V: Visitor<'de>>(
        self,
        _visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        Err(CodecError(
            "H2AST is a schema-directed binary format; deserialize_any is unsupported".into(),
        ))
    }

    fn deserialize_bool<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        match self.read_u8()? {
            0 => visitor.visit_bool(false),
            1 => visitor.visit_bool(true),
            other => Err(CodecError(format!("invalid bool byte: 0x{other:02X}"))),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        visitor.visit_i8(self.read_u8()? as i8)
    }

    fn deserialize_i16<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = zigzag_decode_i64(self.read_u64_varint()?);
        let narrowed =
            i16::try_from(v).map_err(|_| CodecError(format!("i16 out of range: {v}")))?;
        visitor.visit_i16(narrowed)
    }

    fn deserialize_i32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = zigzag_decode_i64(self.read_u64_varint()?);
        let narrowed =
            i32::try_from(v).map_err(|_| CodecError(format!("i32 out of range: {v}")))?;
        visitor.visit_i32(narrowed)
    }

    fn deserialize_i64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = zigzag_decode_i64(self.read_u64_varint()?);
        visitor.visit_i64(v)
    }

    fn deserialize_i128<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = zigzag_decode_i128(self.read_u128_varint()?);
        visitor.visit_i128(v)
    }

    fn deserialize_u8<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        visitor.visit_u8(self.read_u8()?)
    }

    fn deserialize_u16<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = self.read_u64_varint()?;
        let narrowed =
            u16::try_from(v).map_err(|_| CodecError(format!("u16 out of range: {v}")))?;
        visitor.visit_u16(narrowed)
    }

    fn deserialize_u32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = self.read_u64_varint()?;
        let narrowed =
            u32::try_from(v).map_err(|_| CodecError(format!("u32 out of range: {v}")))?;
        visitor.visit_u32(narrowed)
    }

    fn deserialize_u64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = self.read_u64_varint()?;
        visitor.visit_u64(v)
    }

    fn deserialize_u128<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let v = self.read_u128_varint()?;
        visitor.visit_u128(v)
    }

    fn deserialize_f32<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let b = self.read_exact(4)?;
        let bits = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        visitor.visit_f32(f32::from_bits(bits))
    }

    fn deserialize_f64<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let b = self.read_exact(8)?;
        let bits = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        visitor.visit_f64(f64::from_bits(bits))
    }

    fn deserialize_char<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let raw = self.read_u64_varint()?;
        let code =
            u32::try_from(raw).map_err(|_| CodecError(format!("char code out of range: {raw}")))?;
        let ch = char::from_u32(code)
            .ok_or_else(|| CodecError(format!("invalid Unicode scalar value: 0x{code:X}")))?;
        visitor.visit_char(ch)
    }

    fn deserialize_str<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let s = self.read_interned_str()?;
        visitor.visit_borrowed_str(s)
    }

    fn deserialize_string<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let s = self.read_interned_str()?;
        visitor.visit_borrowed_str(s)
    }

    fn deserialize_bytes<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let len = self.read_collection_len()?;
        let slice = self.read_exact(len)?;
        visitor.visit_borrowed_bytes(slice)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.deserialize_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        match self.read_u8()? {
            0 => visitor.visit_none(),
            1 => {
                self.enter_nested()?;
                let res = visitor.visit_some(&mut *self);
                self.leave_nested();
                res
            }
            other => Err(CodecError(format!("invalid Option tag: 0x{other:02X}"))),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        visitor.visit_unit()
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        visitor.visit_unit()
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.enter_nested()?;
        let res = visitor.visit_newtype_struct(&mut *self);
        self.leave_nested();
        res
    }

    fn deserialize_seq<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let len = self.read_collection_len()?;
        self.enter_nested()?;
        let res = visitor.visit_seq(CountedSeqAccess {
            de: self,
            remaining: len,
        });
        self.leave_nested();
        res
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.enter_nested()?;
        let res = visitor.visit_seq(CountedSeqAccess {
            de: self,
            remaining: len,
        });
        self.leave_nested();
        res
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.deserialize_tuple(len, visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        let len = self.read_collection_len()?;
        self.enter_nested()?;
        let res = visitor.visit_map(CountedMapAccess {
            de: self,
            remaining: len,
        });
        self.leave_nested();
        res
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.enter_nested()?;
        let res = visitor.visit_map(InternedStructAccess {
            de: self,
            fields_seen: 0,
        });
        self.leave_nested();
        res
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.enter_nested()?;
        let res = visitor.visit_enum(IndexedEnumAccess { de: self });
        self.leave_nested();
        res
    }

    fn deserialize_identifier<V: Visitor<'de>>(
        self,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(
        self,
        _visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        Err(CodecError(
            "unknown struct field encountered in non-self-describing H2AST stream".into(),
        ))
    }

    fn is_human_readable(&self) -> bool {
        false
    }
}

struct CountedSeqAccess<'a, 'de> {
    de: &'a mut H2astDeserializer<'de>,
    remaining: usize,
}

impl<'de> SeqAccess<'de> for CountedSeqAccess<'_, 'de> {
    type Error = CodecError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> std::result::Result<Option<T::Value>, CodecError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        // Guard against OOM preallocation from malformed length prefixes.
        Some(self.remaining.min(self.de.remaining()).min(4096))
    }
}

struct CountedMapAccess<'a, 'de> {
    de: &'a mut H2astDeserializer<'de>,
    remaining: usize,
}

impl<'de> MapAccess<'de> for CountedMapAccess<'_, 'de> {
    type Error = CodecError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, CodecError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, CodecError> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining.min(self.de.remaining()).min(4096))
    }
}

struct InternedStructAccess<'a, 'de> {
    de: &'a mut H2astDeserializer<'de>,
    fields_seen: usize,
}

impl<'de> MapAccess<'de> for InternedStructAccess<'_, 'de> {
    type Error = CodecError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> std::result::Result<Option<K::Value>, CodecError> {
        let raw = self.de.read_u64_varint()?;
        if raw == 0 {
            return Ok(None);
        }
        self.fields_seen += 1;
        if self.fields_seen > 4096 {
            return Err(CodecError(
                "struct field count exceeded safety limit".into(),
            ));
        }
        let id = usize::try_from(raw - 1)
            .map_err(|_| CodecError("struct field string id overflow".into()))?;
        let field_name = self
            .de
            .strings
            .get(id)
            .copied()
            .ok_or_else(|| CodecError(format!("struct field string id {id} out of bounds")))?;
        seed.deserialize(de::value::BorrowedStrDeserializer::<CodecError>::new(
            field_name,
        ))
        .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> std::result::Result<V::Value, CodecError> {
        seed.deserialize(&mut *self.de)
    }
}

struct IndexedEnumAccess<'a, 'de> {
    de: &'a mut H2astDeserializer<'de>,
}

impl<'a, 'de> EnumAccess<'de> for IndexedEnumAccess<'a, 'de> {
    type Error = CodecError;
    type Variant = &'a mut H2astDeserializer<'de>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> std::result::Result<(V::Value, Self::Variant), CodecError> {
        let raw = self.de.read_u64_varint()?;
        let idx = u32::try_from(raw)
            .map_err(|_| CodecError(format!("enum variant index overflow: {raw}")))?;
        let val = seed.deserialize(de::value::U32Deserializer::<CodecError>::new(idx))?;
        Ok((val, self.de))
    }
}

impl<'de> VariantAccess<'de> for &mut H2astDeserializer<'de> {
    type Error = CodecError;

    fn unit_variant(self) -> std::result::Result<(), CodecError> {
        Ok(())
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> std::result::Result<T::Value, CodecError> {
        seed.deserialize(self)
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        de::Deserializer::deserialize_tuple(self, len, visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> std::result::Result<V::Value, CodecError> {
        de::Deserializer::deserialize_struct(self, "", fields, visitor)
    }
}

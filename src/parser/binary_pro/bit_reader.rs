//! Zero-copy branchless BitStream (`BitReader`/`BitWriter`), varint/Golomb-Rice codecs,
//! canonical Huffman table decoder/encoder, SWAR 64-bit fast search, and SWAR-accelerated
//! UTF-16LE ↔ UTF-8 batch transcoding.
//!
//! 100% safe Rust and WASM-compatible (`wasm32-unknown-unknown`).

use crate::error::{Hwp2xError, Result};

/// Bit ordering within bytes for [`BitReader`] and [`BitWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BitOrder {
    /// Most-significant bit first (big-endian bit stream: JPEG, H.264, canonical MSB Huffman).
    MsbFirst,
    /// Least-significant bit first (little-endian bit stream: DEFLATE/RFC 1951, Zstd, HWP/CFB flags).
    LsbFirst,
}

/// Zero-copy, panic-free arbitrary-width (`1..=64` bits) bit stream reader over `&[u8]`.
///
/// Uses 64-bit word loads on the hot path so `peek_bits`, `read_bits`, and `skip_bits`
/// execute branchlessly without per-bit loops.
#[derive(Debug, Clone, Copy)]
pub struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
    total_bits: usize,
    order: BitOrder,
}

impl<'a> BitReader<'a> {
    /// Create a new reader over `data` with the specified [`BitOrder`].
    #[inline]
    pub const fn new(data: &'a [u8], order: BitOrder) -> Self {
        Self {
            data,
            bit_pos: 0,
            total_bits: data.len().saturating_mul(8),
            order,
        }
    }

    /// Create an MSB-first [`BitReader`].
    #[inline]
    pub const fn msb(data: &'a [u8]) -> Self {
        Self::new(data, BitOrder::MsbFirst)
    }

    /// Create an LSB-first [`BitReader`].
    #[inline]
    pub const fn lsb(data: &'a [u8]) -> Self {
        Self::new(data, BitOrder::LsbFirst)
    }

    /// Returns the configured [`BitOrder`].
    #[inline]
    pub const fn order(&self) -> BitOrder {
        self.order
    }

    /// Returns the underlying byte slice.
    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.data
    }

    /// Current bit cursor position from the start of the slice.
    #[inline]
    pub const fn bit_position(&self) -> usize {
        self.bit_pos
    }

    /// Number of unread bits remaining.
    #[inline]
    pub const fn remaining_bits(&self) -> usize {
        self.total_bits.saturating_sub(self.bit_pos)
    }

    /// Returns `true` when all bits have been consumed.
    #[inline]
    pub const fn is_eof(&self) -> bool {
        self.bit_pos >= self.total_bits
    }

    /// Align the cursor up to the next byte boundary (no-op if already aligned).
    #[inline]
    pub fn align_to_byte(&mut self) {
        let rem = self.bit_pos & 7;
        if rem != 0 {
            self.bit_pos = self.bit_pos.saturating_add(8 - rem).min(self.total_bits);
        }
    }

    /// Read `len` byte-aligned bytes zero-copy from the underlying slice.
    /// Automatically aligns to the next byte boundary first if currently unaligned.
    pub fn read_aligned_bytes(&mut self, len: usize) -> Result<&'a [u8]> {
        self.align_to_byte();
        let byte_pos = self.bit_pos >> 3;
        let end = byte_pos.checked_add(len).ok_or_else(|| {
            Hwp2xError::InvalidIndex("BitReader aligned byte read length overflow".to_string())
        })?;
        if end > self.data.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "BitReader unexpected EOF: requested {len} bytes at byte offset {byte_pos}, len={}",
                self.data.len()
            )));
        }
        self.bit_pos = end * 8;
        Ok(&self.data[byte_pos..end])
    }

    /// Peek `count` bits (`0..=64`) without advancing the cursor.
    #[inline]
    pub fn peek_bits(&self, count: u8) -> Result<u64> {
        if count == 0 {
            return Ok(0);
        }
        if count > 64 {
            return Err(Hwp2xError::InvalidIndex(format!(
                "BitReader::peek_bits count {count} exceeds 64"
            )));
        }
        let needed = usize::from(count);
        if needed > self.remaining_bits() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "BitReader unexpected EOF: requested {count} bits, remaining {}",
                self.remaining_bits()
            )));
        }
        Ok(self.peek_bits_unchecked_len(count))
    }

    /// Peek up to `count` bits (`1..=64`), zero-padding beyond EOF (useful for fast Huffman LUT probing).
    /// Returns `(bits, actual_available_bits)`.
    #[inline]
    pub fn peek_bits_padded(&self, count: u8) -> (u64, u8) {
        if count == 0 || self.is_eof() {
            return (0, 0);
        }
        let c = count.min(64);
        let avail = self.remaining_bits().min(usize::from(c)) as u8;
        let raw = self.peek_bits_unchecked_len(c);
        (raw, avail)
    }

    #[inline]
    fn load_u64_at(&self, byte_idx: usize) -> u64 {
        let rem = self.data.len().saturating_sub(byte_idx);
        if rem >= 8 {
            let chunk: [u8; 8] = self.data[byte_idx..byte_idx + 8]
                .try_into()
                .unwrap_or([0; 8]);
            match self.order {
                BitOrder::MsbFirst => u64::from_be_bytes(chunk),
                BitOrder::LsbFirst => u64::from_le_bytes(chunk),
            }
        } else {
            let mut buf = [0u8; 8];
            if rem > 0 {
                buf[..rem].copy_from_slice(&self.data[byte_idx..byte_idx + rem]);
            }
            match self.order {
                BitOrder::MsbFirst => u64::from_be_bytes(buf),
                BitOrder::LsbFirst => u64::from_le_bytes(buf),
            }
        }
    }

    #[inline]
    fn peek_bits_unchecked_len(&self, count: u8) -> u64 {
        let byte_idx = self.bit_pos >> 3;
        let bit_off = (self.bit_pos & 7) as u32;
        let count_u32 = u32::from(count);
        let word = self.load_u64_at(byte_idx);
        let avail = 64 - bit_off;

        match self.order {
            BitOrder::MsbFirst => {
                let shifted = word << bit_off;
                let hi = shifted >> (64 - count_u32);
                if count_u32 <= avail {
                    hi
                } else {
                    let rem = count_u32 - avail;
                    let next_byte = self.data.get(byte_idx + 8).copied().unwrap_or(0);
                    let lo = u64::from(next_byte >> (8 - rem));
                    hi | lo
                }
            }
            BitOrder::LsbFirst => {
                let shifted = word >> bit_off;
                if count_u32 <= avail {
                    let mask = u64::MAX >> (64 - count_u32);
                    shifted & mask
                } else {
                    let rem = count_u32 - avail;
                    let next_byte = self.data.get(byte_idx + 8).copied().unwrap_or(0);
                    let extra = u64::from(next_byte) & ((1u64 << rem) - 1);
                    shifted | (extra << avail)
                }
            }
        }
    }

    /// Advance the cursor by `count` bits.
    #[inline]
    pub fn skip_bits(&mut self, count: usize) -> Result<()> {
        if count > self.remaining_bits() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "BitReader::skip_bits overflow: skip={count}, remaining={}",
                self.remaining_bits()
            )));
        }
        self.bit_pos += count;
        Ok(())
    }

    /// Read and consume `count` bits (`0..=64`) as an unsigned `u64`.
    #[inline]
    pub fn read_bits(&mut self, count: u8) -> Result<u64> {
        let v = self.peek_bits(count)?;
        self.bit_pos += usize::from(count);
        Ok(v)
    }

    /// Read and consume a single bit.
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool> {
        Ok(self.read_bits(1)? != 0)
    }

    /// Read `count` bits (`0..=64`) as a two's-complement sign-extended `i64`.
    #[inline]
    pub fn read_signed_bits(&mut self, count: u8) -> Result<i64> {
        if count == 0 {
            return Ok(0);
        }
        let raw = self.read_bits(count)?;
        let shift = 64 - u32::from(count);
        Ok(((raw << shift) as i64) >> shift)
    }

    /// Decode a Golomb-Rice coded unsigned integer with parameter `k` (`0..=62`) from this stream.
    #[inline]
    pub fn read_golomb_rice(&mut self, k: u8) -> Result<u64> {
        read_golomb_rice(self, k)
    }

    /// Decode a signed Golomb-Rice coded integer (ZigZag-mapped) with parameter `k` (`0..=62`).
    #[inline]
    pub fn read_signed_golomb_rice(&mut self, k: u8) -> Result<i64> {
        read_signed_golomb_rice(self, k)
    }
}

/// Arbitrary-width (`1..=64` bits) bit stream writer supporting both [`BitOrder::MsbFirst`]
/// and [`BitOrder::LsbFirst`].
#[derive(Debug, Clone)]
pub struct BitWriter {
    buf: Vec<u8>,
    acc: u64,
    acc_bits: u8,
    total_bits: usize,
    order: BitOrder,
}

impl BitWriter {
    /// Create a new [`BitWriter`] with the specified [`BitOrder`].
    pub fn new(order: BitOrder) -> Self {
        Self {
            buf: Vec::new(),
            acc: 0,
            acc_bits: 0,
            total_bits: 0,
            order,
        }
    }

    /// Create an MSB-first [`BitWriter`].
    pub fn msb() -> Self {
        Self::new(BitOrder::MsbFirst)
    }

    /// Create an LSB-first [`BitWriter`].
    pub fn lsb() -> Self {
        Self::new(BitOrder::LsbFirst)
    }

    /// Create a [`BitWriter`] with pre-allocated byte capacity.
    pub fn with_capacity(order: BitOrder, byte_capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(byte_capacity),
            acc: 0,
            acc_bits: 0,
            total_bits: 0,
            order,
        }
    }

    /// Returns the configured [`BitOrder`].
    #[inline]
    pub const fn order(&self) -> BitOrder {
        self.order
    }

    /// Total number of bits written so far.
    #[inline]
    pub const fn bit_len(&self) -> usize {
        self.total_bits
    }

    /// Write the low `count` bits (`0..=64`) of `value` into the stream.
    #[inline]
    pub fn write_bits(&mut self, value: u64, count: u8) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        if count > 64 {
            return Err(Hwp2xError::InvalidIndex(format!(
                "BitWriter::write_bits count {count} exceeds 64"
            )));
        }
        let mask = u64::MAX >> (64 - u32::from(count));
        let masked = value & mask;

        // Fast exact 64-bit aligned write.
        if count == 64 && self.acc_bits == 0 {
            match self.order {
                BitOrder::MsbFirst => self.buf.extend_from_slice(&masked.to_be_bytes()),
                BitOrder::LsbFirst => self.buf.extend_from_slice(&masked.to_le_bytes()),
            }
            self.total_bits += 64;
            return Ok(());
        }

        // Keep acc_bits + count <= 64 by splitting when acc_bits is non-zero and count is large.
        let sum = u16::from(self.acc_bits) + u16::from(count);
        if sum > 64 {
            let first = 64 - self.acc_bits;
            let rest = count - first;
            match self.order {
                BitOrder::MsbFirst => {
                    self.write_bits(masked >> rest, first)?;
                    let rest_mask = (1u64 << rest) - 1;
                    self.write_bits(masked & rest_mask, rest)?;
                }
                BitOrder::LsbFirst => {
                    let first_mask = u64::MAX >> (64 - u32::from(first));
                    self.write_bits(masked & first_mask, first)?;
                    self.write_bits(masked >> first, rest)?;
                }
            }
            return Ok(());
        }

        match self.order {
            BitOrder::MsbFirst => {
                self.acc = (self.acc << u32::from(count)) | masked;
                self.acc_bits += count;
                while self.acc_bits >= 8 {
                    self.acc_bits -= 8;
                    self.buf.push((self.acc >> self.acc_bits) as u8);
                    self.acc &= if self.acc_bits == 0 {
                        0
                    } else {
                        (1u64 << self.acc_bits) - 1
                    };
                }
            }
            BitOrder::LsbFirst => {
                self.acc |= masked << self.acc_bits;
                self.acc_bits += count;
                while self.acc_bits >= 8 {
                    self.buf.push((self.acc & 0xFF) as u8);
                    self.acc >>= 8;
                    self.acc_bits -= 8;
                }
            }
        }
        self.total_bits += usize::from(count);
        Ok(())
    }

    /// Write a single bit (`true` -> 1, `false` -> 0).
    #[inline]
    pub fn write_bit(&mut self, bit: bool) -> Result<()> {
        self.write_bits(u64::from(bit), 1)
    }

    /// Write a signed integer truncated to its low `count` two's-complement bits (`0..=64`).
    #[inline]
    pub fn write_signed_bits(&mut self, value: i64, count: u8) -> Result<()> {
        self.write_bits(value as u64, count)
    }

    /// Zero-pad up to the next byte boundary.
    pub fn align_to_byte(&mut self) {
        if self.acc_bits > 0 {
            let pad = 8 - self.acc_bits;
            match self.order {
                BitOrder::MsbFirst => self.buf.push((self.acc << pad) as u8),
                BitOrder::LsbFirst => self.buf.push(self.acc as u8),
            }
            self.acc = 0;
            self.acc_bits = 0;
            self.total_bits += usize::from(pad);
        }
    }

    /// Flush any pending partial byte (zero-padded) and return the encoded bytes.
    pub fn finish(mut self) -> Vec<u8> {
        self.align_to_byte();
        self.buf
    }

    /// Encode a Golomb-Rice unsigned integer with parameter `k` (`0..=62`).
    #[inline]
    pub fn write_golomb_rice(&mut self, value: u64, k: u8) -> Result<()> {
        write_golomb_rice(self, value, k)
    }

    /// Encode a signed Golomb-Rice integer (ZigZag-mapped) with parameter `k` (`0..=62`).
    #[inline]
    pub fn write_signed_golomb_rice(&mut self, value: i64, k: u8) -> Result<()> {
        write_signed_golomb_rice(self, value, k)
    }
}

// ---------------------------------------------------------------------------
// LEB128 / ULEB128 / ZigZag Varints
// ---------------------------------------------------------------------------

/// ZigZag-encode a signed 64-bit integer into an unsigned `u64` (maps small magnitudes to small values).
#[inline]
pub const fn zigzag_encode_i64(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

/// ZigZag-decode an unsigned `u64` back into a signed `i64`.
#[inline]
pub const fn zigzag_decode_i64(encoded: u64) -> i64 {
    ((encoded >> 1) as i64) ^ -((encoded & 1) as i64)
}

/// ZigZag-encode a signed 32-bit integer into an unsigned `u32`.
#[inline]
pub const fn zigzag_encode_i32(value: i32) -> u32 {
    ((value << 1) ^ (value >> 31)) as u32
}

/// ZigZag-decode an unsigned `u32` back into a signed `i32`.
#[inline]
pub const fn zigzag_decode_i32(encoded: u32) -> i32 {
    ((encoded >> 1) as i32) ^ -((encoded & 1) as i32)
}

/// Encode an unsigned 64-bit integer as ULEB128, appending to `out`. Returns bytes written.
pub fn encode_uleb128(mut value: u64, out: &mut Vec<u8>) -> usize {
    let start = out.len();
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
    out.len() - start
}

/// Decode a ULEB128 unsigned 64-bit integer from `bytes`, returning `(value, bytes_consumed)`.
pub fn decode_uleb128(bytes: &[u8]) -> Result<(u64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in bytes.iter().enumerate() {
        if idx >= 10 {
            return Err(Hwp2xError::InvalidFormat(
                "ULEB128 varint exceeds 10 bytes (u64 overflow)".to_string(),
            ));
        }
        let low = u64::from(byte & 0x7F);
        if idx == 9 && low > 1 {
            return Err(Hwp2xError::InvalidFormat(
                "ULEB128 10th byte overflows u64".to_string(),
            ));
        }
        result |= low << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, idx + 1));
        }
        shift += 7;
    }
    Err(Hwp2xError::InvalidFormat(
        "Truncated ULEB128 varint (missing terminating byte)".to_string(),
    ))
}

/// Encode a signed 64-bit integer as SLEB128, appending to `out`. Returns bytes written.
pub fn encode_sleb128(mut value: i64, out: &mut Vec<u8>) -> usize {
    let start = out.len();
    loop {
        let mut byte = (value & 0x7F) as u8;
        let sign_bit = (byte & 0x40) != 0;
        value >>= 7;
        let done = (value == 0 && !sign_bit) || (value == -1 && sign_bit);
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        if done {
            break;
        }
    }
    out.len() - start
}

/// Decode a SLEB128 signed 64-bit integer from `bytes`, returning `(value, bytes_consumed)`.
pub fn decode_sleb128(bytes: &[u8]) -> Result<(i64, usize)> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in bytes.iter().enumerate() {
        if idx >= 10 {
            return Err(Hwp2xError::InvalidFormat(
                "SLEB128 varint exceeds 10 bytes (i64 overflow)".to_string(),
            ));
        }
        let low = byte & 0x7F;
        if idx == 9 {
            // For valid 64-bit signed value, bit 63 is the sign bit: 0x00 (non-neg) or 0x7F (neg).
            if low != 0x00 && low != 0x7F {
                return Err(Hwp2xError::InvalidFormat(
                    "SLEB128 10th byte overflows i64".to_string(),
                ));
            }
        }
        result |= u64::from(low) << shift;
        shift += 7;
        if (byte & 0x80) == 0 {
            if shift < 64 && (byte & 0x40) != 0 {
                result |= (!0u64) << shift;
            }
            return Ok((result as i64, idx + 1));
        }
    }
    Err(Hwp2xError::InvalidFormat(
        "Truncated SLEB128 varint (missing terminating byte)".to_string(),
    ))
}

/// Encode a signed 64-bit integer using ZigZag + ULEB128, appending to `out`.
#[inline]
pub fn encode_zigzag_varint(value: i64, out: &mut Vec<u8>) -> usize {
    encode_uleb128(zigzag_encode_i64(value), out)
}

/// Decode a ZigZag + ULEB128 signed 64-bit integer, returning `(value, bytes_consumed)`.
#[inline]
pub fn decode_zigzag_varint(bytes: &[u8]) -> Result<(i64, usize)> {
    let (raw, used) = decode_uleb128(bytes)?;
    Ok((zigzag_decode_i64(raw), used))
}

// ---------------------------------------------------------------------------
// Golomb-Rice Coding
// ---------------------------------------------------------------------------

/// Maximum unary quotient guard for Golomb-Rice decoding to prevent pathological inputs.
const MAX_GOLOMB_QUOTIENT: u64 = 1 << 20;

/// Write a Golomb-Rice coded unsigned integer (`q = value >> k` in unary `1..10`, then `k`-bit remainder).
pub fn write_golomb_rice(writer: &mut BitWriter, value: u64, k: u8) -> Result<()> {
    if k > 62 {
        return Err(Hwp2xError::InvalidIndex(format!(
            "Golomb-Rice parameter k={k} exceeds maximum 62"
        )));
    }
    let mut q = value >> k;
    if q > MAX_GOLOMB_QUOTIENT {
        return Err(Hwp2xError::InvalidIndex(format!(
            "Golomb-Rice quotient {q} exceeds safety bound {MAX_GOLOMB_QUOTIENT}"
        )));
    }
    while q >= 64 {
        writer.write_bits(u64::MAX, 64)?;
        q -= 64;
    }
    if q > 0 {
        writer.write_bits(u64::MAX >> (64 - q as u32), q as u8)?;
    }
    writer.write_bit(false)?;
    if k > 0 {
        let rem_mask = (1u64 << k) - 1;
        writer.write_bits(value & rem_mask, k)?;
    }
    Ok(())
}

/// Read a Golomb-Rice coded unsigned integer with parameter `k` (`0..=62`).
pub fn read_golomb_rice(reader: &mut BitReader<'_>, k: u8) -> Result<u64> {
    if k > 62 {
        return Err(Hwp2xError::InvalidIndex(format!(
            "Golomb-Rice parameter k={k} exceeds maximum 62"
        )));
    }
    let mut q = 0u64;
    loop {
        if !reader.read_bit()? {
            break;
        }
        q += 1;
        if q > MAX_GOLOMB_QUOTIENT {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Golomb-Rice unary quotient exceeded limit {MAX_GOLOMB_QUOTIENT}"
            )));
        }
    }
    let rem = if k > 0 { reader.read_bits(k)? } else { 0 };
    let shifted = q.checked_shl(u32::from(k)).ok_or_else(|| {
        Hwp2xError::InvalidFormat("Golomb-Rice decoded value overflows u64".to_string())
    })?;
    Ok(shifted | rem)
}

/// Write a signed integer using ZigZag + Golomb-Rice coding.
#[inline]
pub fn write_signed_golomb_rice(writer: &mut BitWriter, value: i64, k: u8) -> Result<()> {
    write_golomb_rice(writer, zigzag_encode_i64(value), k)
}

/// Read a signed integer encoded with ZigZag + Golomb-Rice coding.
#[inline]
pub fn read_signed_golomb_rice(reader: &mut BitReader<'_>, k: u8) -> Result<i64> {
    Ok(zigzag_decode_i64(read_golomb_rice(reader, k)?))
}

// ---------------------------------------------------------------------------
// Canonical Huffman Decoder & Encoder
// ---------------------------------------------------------------------------

/// Maximum supported canonical Huffman code bit length (matches DEFLATE / RFC 1951).
pub const MAX_HUFFMAN_BITS: usize = 15;
const HUFFMAN_LUT_BITS: usize = 9;

#[inline]
const fn reverse_low_bits(code: u16, len: u8) -> u16 {
    if len == 0 {
        0
    } else {
        code.reverse_bits() >> (16 - len)
    }
}

/// Canonical Huffman table supporting fast O(1) LUT decoding for short codes (`<= 9` bits)
/// and canonical fallback up to 15 bits, in both MSB-first and LSB-first (DEFLATE) bit orders.
#[derive(Debug, Clone)]
pub struct CanonicalHuffmanTable {
    max_bits: u8,
    lut_bits: u8,
    /// Packed LUT entry: `((len as u32) << 16) | (symbol as u32)`, `0` = invalid / longer than `lut_bits`.
    msb_lut: Vec<u32>,
    lsb_lut: Vec<u32>,
    /// Canonical decode tables (indexed by bit length `1..=MAX_HUFFMAN_BITS`).
    counts: [u16; MAX_HUFFMAN_BITS + 1],
    first_code: [u32; MAX_HUFFMAN_BITS + 1],
    first_symbol: [u16; MAX_HUFFMAN_BITS + 1],
    symbols: Vec<u16>,
    /// Per-symbol `(msb_code, bit_len)` for round-trip encoding.
    encode_codes: Vec<(u16, u8)>,
}

impl CanonicalHuffmanTable {
    /// Construct a canonical Huffman table from per-symbol bit lengths (`0` = unused symbol).
    pub fn from_code_lengths(lengths: &[u8]) -> Result<Self> {
        if lengths.len() > usize::from(u16::MAX) {
            return Err(Hwp2xError::InvalidIndex(format!(
                "Huffman alphabet size {} exceeds u16::MAX",
                lengths.len()
            )));
        }

        let mut counts = [0u16; MAX_HUFFMAN_BITS + 1];
        let mut max_bits = 0u8;
        let mut active_symbols = 0usize;

        for &len in lengths {
            if usize::from(len) > MAX_HUFFMAN_BITS {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Huffman code length {len} exceeds maximum {MAX_HUFFMAN_BITS}"
                )));
            }
            if len > 0 {
                counts[usize::from(len)] += 1;
                max_bits = max_bits.max(len);
                active_symbols += 1;
            }
        }

        if active_symbols == 0 {
            return Err(Hwp2xError::InvalidFormat(
                "Cannot build CanonicalHuffmanTable with zero active symbols".to_string(),
            ));
        }

        // Validate Kraft inequality: sum(count[l] * 2^(max_bits - l)) <= 2^max_bits
        let max_space = 1u32 << max_bits;
        let mut used_space = 0u32;
        for (len, &cnt) in counts
            .iter()
            .enumerate()
            .skip(1)
            .take(usize::from(max_bits))
        {
            used_space = used_space.saturating_add(u32::from(cnt) << (usize::from(max_bits) - len));
        }
        if used_space > max_space {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Oversubscribed Huffman tree (Kraft sum {used_space} > {max_space})"
            )));
        }

        let mut first_code = [0u32; MAX_HUFFMAN_BITS + 1];
        let mut first_symbol = [0u16; MAX_HUFFMAN_BITS + 1];
        let mut next_code = [0u32; MAX_HUFFMAN_BITS + 1];

        let mut code = 0u32;
        let mut sym_offset = 0u16;
        for len in 1..=usize::from(max_bits) {
            code = (code + u32::from(counts[len - 1])) << 1;
            first_code[len] = code;
            next_code[len] = code;
            first_symbol[len] = sym_offset;
            sym_offset = sym_offset.saturating_add(counts[len]);
        }

        let lut_bits = max_bits.min(HUFFMAN_LUT_BITS as u8);
        let lut_size = 1usize << lut_bits;
        let mut msb_lut = vec![0u32; lut_size];
        let mut lsb_lut = vec![0u32; lut_size];

        let mut symbols = vec![0u16; active_symbols];
        let mut next_sym_idx = first_symbol;
        let mut encode_codes = vec![(0u16, 0u8); lengths.len()];

        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let l = usize::from(len);
            let c = next_code[l] as u16;
            next_code[l] += 1;

            let slot = usize::from(next_sym_idx[l]);
            next_sym_idx[l] += 1;
            symbols[slot] = sym as u16;
            encode_codes[sym] = (c, len);

            if len <= lut_bits {
                let entry = (u32::from(len) << 16) | (sym as u32);
                let fill_shift = usize::from(lut_bits - len);
                let base_msb = usize::from(c) << fill_shift;
                let fill_count = 1usize << fill_shift;
                for slot_msb in &mut msb_lut[base_msb..base_msb + fill_count] {
                    *slot_msb = entry;
                }

                let rev = usize::from(reverse_low_bits(c, len));
                let step = 1usize << len;
                let mut idx = rev;
                while idx < lut_size {
                    lsb_lut[idx] = entry;
                    idx += step;
                }
            }
        }

        Ok(Self {
            max_bits,
            lut_bits,
            msb_lut,
            lsb_lut,
            counts,
            first_code,
            first_symbol,
            symbols,
            encode_codes,
        })
    }

    /// Maximum code length in bits for this table.
    #[inline]
    pub const fn max_bits(&self) -> u8 {
        self.max_bits
    }

    /// Lookup the canonical `(msb_code, bit_len)` for a symbol.
    #[inline]
    pub fn code_for(&self, symbol: u16) -> Option<(u16, u8)> {
        let &(code, len) = self.encode_codes.get(usize::from(symbol))?;
        if len == 0 { None } else { Some((code, len)) }
    }

    /// Encode a single symbol to `writer`, respecting `writer.order()` (MSB canonical vs LSB reversed).
    pub fn encode_symbol(&self, symbol: u16, writer: &mut BitWriter) -> Result<()> {
        let (msb_code, len) = self.code_for(symbol).ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("Symbol {symbol} has no Huffman code in table"))
        })?;
        match writer.order() {
            BitOrder::MsbFirst => writer.write_bits(u64::from(msb_code), len),
            BitOrder::LsbFirst => {
                writer.write_bits(u64::from(reverse_low_bits(msb_code, len)), len)
            }
        }
    }

    /// Decode a single symbol from `reader`, automatically dispatching on `reader.order()`.
    #[inline]
    pub fn decode(&self, reader: &mut BitReader<'_>) -> Result<u16> {
        match reader.order() {
            BitOrder::MsbFirst => self.decode_msb(reader),
            BitOrder::LsbFirst => self.decode_lsb(reader),
        }
    }

    /// Decode one symbol in MSB-first canonical order.
    pub fn decode_msb(&self, reader: &mut BitReader<'_>) -> Result<u16> {
        let (peek, avail) = reader.peek_bits_padded(self.lut_bits);
        if avail == 0 {
            return Err(Hwp2xError::InvalidFormat(
                "Unexpected EOF while decoding Huffman symbol".to_string(),
            ));
        }
        let lut_idx = if avail < self.lut_bits {
            (peek << (self.lut_bits - avail)) as usize
        } else {
            peek as usize
        };
        let entry = self.msb_lut[lut_idx];
        let entry_len = (entry >> 16) as u8;
        if entry_len != 0 && entry_len <= avail {
            reader.skip_bits(usize::from(entry_len))?;
            return Ok((entry & 0xFFFF) as u16);
        }

        // Canonical bit-by-bit fallback for codes longer than lut_bits (10..=15).
        let mut code = 0u32;
        for len in 1..=usize::from(self.max_bits) {
            code = (code << 1) | u32::from(reader.read_bit()?);
            let cnt = u32::from(self.counts[len]);
            if cnt > 0 {
                let first = self.first_code[len];
                if code >= first && code - first < cnt {
                    let sym_idx = usize::from(self.first_symbol[len]) + (code - first) as usize;
                    return Ok(self.symbols[sym_idx]);
                }
            }
        }
        Err(Hwp2xError::InvalidFormat(
            "Invalid MSB canonical Huffman code".to_string(),
        ))
    }

    /// Decode one symbol in LSB-first (DEFLATE-style reversed bit) canonical order.
    pub fn decode_lsb(&self, reader: &mut BitReader<'_>) -> Result<u16> {
        let (peek, avail) = reader.peek_bits_padded(self.lut_bits);
        if avail == 0 {
            return Err(Hwp2xError::InvalidFormat(
                "Unexpected EOF while decoding LSB Huffman symbol".to_string(),
            ));
        }
        let entry = self.lsb_lut[peek as usize];
        let entry_len = (entry >> 16) as u8;
        if entry_len != 0 && entry_len <= avail {
            reader.skip_bits(usize::from(entry_len))?;
            return Ok((entry & 0xFFFF) as u16);
        }

        // Canonical bit-by-bit fallback (LSB stream feeds MSB-first canonical code bit by bit).
        let mut code = 0u32;
        for len in 1..=usize::from(self.max_bits) {
            code = (code << 1) | u32::from(reader.read_bit()?);
            let cnt = u32::from(self.counts[len]);
            if cnt > 0 {
                let first = self.first_code[len];
                if code >= first && code - first < cnt {
                    let sym_idx = usize::from(self.first_symbol[len]) + (code - first) as usize;
                    return Ok(self.symbols[sym_idx]);
                }
            }
        }
        Err(Hwp2xError::InvalidFormat(
            "Invalid LSB canonical Huffman code".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// SWAR 64-bit Fast Byte & u16 Control-Char Search
// ---------------------------------------------------------------------------

const REPEAT_01: u64 = 0x0101_0101_0101_0101;
const REPEAT_80: u64 = 0x8080_8080_8080_8080;

#[inline]
const fn swar_zero_byte_mask(v: u64) -> u64 {
    v.wrapping_sub(REPEAT_01) & !v & REPEAT_80
}

/// SWAR 64-bit fast byte search (`memchr` equivalent in pure safe Rust).
/// Scans 8 bytes per step using Mycroft's zero-byte detection identity.
pub fn swar_find_byte(haystack: &[u8], needle: u8) -> Option<usize> {
    let broadcast = REPEAT_01.wrapping_mul(u64::from(needle));
    let (chunks, tail) = haystack.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(*chunk);
        let mask = swar_zero_byte_mask(word ^ broadcast);
        if mask != 0 {
            return Some(ci * 8 + (mask.trailing_zeros() as usize >> 3));
        }
    }
    let base = chunks.len() * 8;
    for (i, &b) in tail.iter().enumerate() {
        if b == needle {
            return Some(base + i);
        }
    }
    None
}

/// SWAR 64-bit search for the first occurrence of either byte `a` or byte `b`.
pub fn swar_find_any_byte2(haystack: &[u8], a: u8, b: u8) -> Option<usize> {
    let ba = REPEAT_01.wrapping_mul(u64::from(a));
    let bb = REPEAT_01.wrapping_mul(u64::from(b));
    let (chunks, tail) = haystack.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(*chunk);
        let mask = swar_zero_byte_mask(word ^ ba) | swar_zero_byte_mask(word ^ bb);
        if mask != 0 {
            return Some(ci * 8 + (mask.trailing_zeros() as usize >> 3));
        }
    }
    let base = chunks.len() * 8;
    for (i, &byte) in tail.iter().enumerate() {
        if byte == a || byte == b {
            return Some(base + i);
        }
    }
    None
}

/// SWAR 64-bit count of occurrences of `needle` in `haystack`.
pub fn swar_count_byte(haystack: &[u8], needle: u8) -> usize {
    let broadcast = REPEAT_01.wrapping_mul(u64::from(needle));
    let (chunks, tail) = haystack.as_chunks::<8>();
    let mut count = 0usize;
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        let mask = swar_zero_byte_mask(word ^ broadcast);
        count += mask.count_ones() as usize;
    }
    for &b in tail {
        if b == needle {
            count += 1;
        }
    }
    count
}

/// Compute a borrow-free 4-lane SWAR mask whose lane bit 15 (`0x8000`) is set
/// iff that 16-bit lane satisfies `unit < 0x0020` (i.e. `(unit & 0xFFE0) == 0`).
#[inline]
const fn swar_u16_control_mask(word_le_u16x4: u64) -> u64 {
    let masked = word_le_u16x4 & 0xFFE0_FFE0_FFE0_FFE0;
    let non_zero = ((masked & 0x7FFF_7FFF_7FFF_7FFF).wrapping_add(0x7FFF_7FFF_7FFF_7FFF) | masked)
        & 0x8000_8000_8000_8000;
    !non_zero & 0x8000_8000_8000_8000
}

/// SWAR 64-bit search for the first control code (`< 0x0020`, HWP5/UTF-16 control range `0..=31`)
/// in a slice of `u16` code units, inspecting 4 code units per `u64` step.
pub fn swar_find_u16_control(units: &[u16]) -> Option<usize> {
    let (chunks, tail) = units.as_chunks::<4>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from(chunk[0])
            | (u64::from(chunk[1]) << 16)
            | (u64::from(chunk[2]) << 32)
            | (u64::from(chunk[3]) << 48);
        let mask = swar_u16_control_mask(word);
        if mask != 0 {
            return Some(ci * 4 + (mask.trailing_zeros() as usize >> 4));
        }
    }
    let base = chunks.len() * 4;
    for (i, &u) in tail.iter().enumerate() {
        if u < 0x0020 {
            return Some(base + i);
        }
    }
    None
}

/// SWAR 64-bit search for the first UTF-16LE control code (`< 0x0020`) directly in raw bytes.
/// Returns the `u16` code-unit index (byte offset is `index * 2`).
pub fn swar_find_u16_control_le_bytes(bytes: &[u8]) -> Option<usize> {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (ci, chunk) in chunks.iter().enumerate() {
        let word = u64::from_le_bytes(*chunk);
        let mask = swar_u16_control_mask(word);
        if mask != 0 {
            return Some(ci * 4 + (mask.trailing_zeros() as usize >> 4));
        }
    }
    let base_units = chunks.len() * 4;
    let (tail_pairs, _) = tail.as_chunks::<2>();
    for (i, pair) in tail_pairs.iter().enumerate() {
        if u16::from_le_bytes(*pair) < 0x0020 {
            return Some(base_units + i);
        }
    }
    None
}

/// SWAR 64-bit count of control code units (`< 0x0020`) in a `u16` slice.
pub fn swar_count_u16_controls(units: &[u16]) -> usize {
    let (chunks, tail) = units.as_chunks::<4>();
    let mut count = 0usize;
    for chunk in chunks {
        let word = u64::from(chunk[0])
            | (u64::from(chunk[1]) << 16)
            | (u64::from(chunk[2]) << 32)
            | (u64::from(chunk[3]) << 48);
        count += swar_u16_control_mask(word).count_ones() as usize;
    }
    for &u in tail {
        if u < 0x0020 {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------
// Fast UTF-16LE ↔ UTF-8 Batch Transcoder with SWAR ASCII Fast Path
// ---------------------------------------------------------------------------

/// Decode raw UTF-16LE bytes into a UTF-8 `String` using an 8-byte (4-unit) SWAR ASCII fast path.
///
/// Full Unicode BMP and UTF-16 surrogate pairs are decoded accurately; lone surrogates map to `U+FFFD`.
pub fn utf16le_to_utf8_fast(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() / 2);
    utf16le_to_utf8_into(bytes, &mut out);
    out
}

/// Append decoded UTF-16LE bytes into an existing UTF-8 `String` using an 8-byte SWAR ASCII fast path.
pub fn utf16le_to_utf8_into(bytes: &[u8], out: &mut String) {
    let unit_len = bytes.len() / 2;
    let mut i = 0usize; // byte offset (always even)
    let end = unit_len * 2;
    let mut ascii_batch = [0u8; 64];
    let mut batch_len = 0usize;

    while i < end {
        // 8-byte SWAR fast path: 4 UTF-16LE units are all ASCII iff (word & 0xFF80_FF80_FF80_FF80) == 0.
        if i + 8 <= end {
            let chunk: [u8; 8] = bytes[i..i + 8].try_into().unwrap_or([0; 8]);
            let word = u64::from_le_bytes(chunk);
            if (word & 0xFF80_FF80_FF80_FF80) == 0 {
                if batch_len + 4 > ascii_batch.len() {
                    if let Ok(s) = std::str::from_utf8(&ascii_batch[..batch_len]) {
                        out.push_str(s);
                    }
                    batch_len = 0;
                }
                ascii_batch[batch_len] = chunk[0];
                ascii_batch[batch_len + 1] = chunk[2];
                ascii_batch[batch_len + 2] = chunk[4];
                ascii_batch[batch_len + 3] = chunk[6];
                batch_len += 4;
                i += 8;
                continue;
            }
        }

        // Flush accumulated ASCII batch before decoding a non-ASCII / tail unit.
        if batch_len > 0 {
            if let Ok(s) = std::str::from_utf8(&ascii_batch[..batch_len]) {
                out.push_str(s);
            }
            batch_len = 0;
        }

        let u = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        i += 2;
        if u < 0x80 {
            out.push(char::from(u as u8));
        } else if (0xD800..=0xDBFF).contains(&u) {
            if i + 2 <= end {
                let low = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
                if (0xDC00..=0xDFFF).contains(&low) {
                    i += 2;
                    let cp = 0x1_0000 + ((u32::from(u - 0xD800) << 10) | u32::from(low - 0xDC00));
                    out.push(char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER));
                    continue;
                }
            }
            out.push(char::REPLACEMENT_CHARACTER);
        } else if (0xDC00..=0xDFFF).contains(&u) {
            out.push(char::REPLACEMENT_CHARACTER);
        } else {
            out.push(char::from_u32(u32::from(u)).unwrap_or(char::REPLACEMENT_CHARACTER));
        }
    }

    if batch_len > 0
        && let Ok(s) = std::str::from_utf8(&ascii_batch[..batch_len])
    {
        out.push_str(s);
    }
}

/// Encode a UTF-8 `&str` into UTF-16LE bytes using an 8-byte SWAR ASCII fast path.
pub fn utf8_to_utf16le_fast(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len().saturating_mul(2));
    utf8_to_utf16le_into(text, &mut out);
    out
}

/// Append UTF-16LE bytes for `text` into `out` using an 8-byte SWAR ASCII fast path.
pub fn utf8_to_utf16le_into(text: &str, out: &mut Vec<u8>) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        // 8-byte SWAR ASCII fast path: expand 8 ASCII bytes into 16 UTF-16LE bytes at once.
        if i + 8 <= len {
            let chunk: [u8; 8] = bytes[i..i + 8].try_into().unwrap_or([0; 8]);
            let word = u64::from_le_bytes(chunk);
            if (word & REPEAT_80) == 0 {
                let expanded = [
                    chunk[0], 0, chunk[1], 0, chunk[2], 0, chunk[3], 0, chunk[4], 0, chunk[5], 0,
                    chunk[6], 0, chunk[7], 0,
                ];
                out.extend_from_slice(&expanded);
                i += 8;
                continue;
            }
        }

        if bytes[i] < 0x80 {
            out.push(bytes[i]);
            out.push(0);
            i += 1;
            continue;
        }

        // Decode UTF-8 scalar from the remaining valid UTF-8 slice.
        let mut chars = text[i..].chars();
        if let Some(ch) = chars.next() {
            let mut tmp = [0u16; 2];
            for &unit in ch.encode_utf16(&mut tmp).iter() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            i += ch.len_utf8();
        } else {
            break;
        }
    }
}

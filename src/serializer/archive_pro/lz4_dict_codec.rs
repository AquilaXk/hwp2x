//! Pure-Rust LZ4 Block & Frame Codec, xxHash32, and Pre-Trained HWPX/XML Dictionary Pre-Warming.
//!
//! Implements the public LZ4 Block Format, LZ4 Frame Format (v1.6.4), and xxHash32
//! specification in 100% safe, deterministic, `wasm32`-compatible Rust:
//! - [`XxHash32`] / [`xxhash32`]: Streaming and one-shot xxHash32 checksums for LZ4 frame
//!   header (`HC`), per-block checksums, and content checksums.
//! - **LZ4 Block Format**:
//!   - Fast hash-table encoder ([`lz4_compress_block_fast`], [`lz4_compress_block_fast_with_dict`])
//!     with configurable acceleration step.
//!   - High-Compression (HC) hash-chain encoder ([`lz4_compress_block_hc`],
//!     [`lz4_compress_block_hc_with_dict`]) with bounded chain depth and lazy matching.
//!   - Bounds-checked decoder ([`lz4_decompress_block`], [`lz4_decompress_block_with_dict`])
//!     handling overlapping RLE-style copies and prefix-dictionary cross-boundary matches.
//! - **LZ4 Frame Format**:
//!   - Full frame encoder/decoder ([`lz4_compress_frame`], [`lz4_compress_frame_with_dict`],
//!     [`lz4_decompress_frame`], [`lz4_decompress_frame_with_dict`]) supporting 64 KiB / 256 KiB /
//!     1 MiB / 4 MiB blocks, independent & linked blocks, content size, `DictID`, block checksums,
//!     content checksums, incompressible raw-block fallback, and skippable frames.
//! - **Pre-Trained HWPX/XML Dictionary Pre-Warming** ([`HwpxXmlDictionary`]):
//!   - Pre-loads high-frequency KS X 6101 / OWPML XML namespaces, tags (`<hp:p>`, `<hp:run>`,
//!     `<hp:t>`, `charPrIDRef`, `paraPrIDRef`, `<hp:tbl>`, `<hh:charPr>`, etc.), and Hangul
//!     document boilerplate into a 64 KiB sliding dictionary, plus a deterministic corpus trainer
//!     ([`HwpxXmlDictionary::train_from_samples`]).

use crate::error::{Hwp2xError, Result};
use crate::serializer::crypto_pro::hashes::{hex_encode, sha256_digest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// LZ4 Frame magic number (`0x184D2204`, little-endian `[0x04, 0x22, 0x4D, 0x18]`).
pub const LZ4_FRAME_MAGIC: u32 = 0x184D_2204;

/// Start of LZ4 skippable frame magic range (`0x184D2A50..=0x184D2A5F`).
pub const LZ4_SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;

/// End of LZ4 skippable frame magic range (`0x184D2A50..=0x184D2A5F`).
pub const LZ4_SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

/// Minimum match length in LZ4 block format (4 bytes).
pub const LZ4_MIN_MATCH: usize = 4;

/// Maximum backward match offset in LZ4 block format (65,535 bytes).
pub const LZ4_MAX_DISTANCE: usize = 65_535;

/// Number of trailing bytes always encoded as literals per LZ4 block specification.
pub const LZ4_LAST_LITERALS: usize = 5;

/// Minimum remaining bytes required to start a new match (spec `MFLIMIT = 12`).
pub const LZ4_MFLIMIT: usize = 12;

/// Maximum dictionary window prefix size (64 KiB).
pub const LZ4_MAX_DICT_SIZE: usize = 65_536;

/// Default maximum decompressed payload guard (128 MiB) to protect against decompression bombs.
pub const LZ4_DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 128 * 1024 * 1024;

/// Hash table bit-width for Fast mode (`1 << 14 = 16,384` slots).
const FAST_HASH_LOG: u32 = 14;
const FAST_HASH_SIZE: usize = 1 << FAST_HASH_LOG;

/// Hash table bit-width for HC mode (`1 << 15 = 32,768` head slots).
const HC_HASH_LOG: u32 = 15;
const HC_HASH_SIZE: usize = 1 << HC_HASH_LOG;
const HC_CHAIN_MASK: usize = 0xFFFF;
const HC_CHAIN_SIZE: usize = 65_536;
const HASH_MULTIPLIER: u32 = 2_654_435_761;
const NO_POS: u32 = u32::MAX;

/// Block uncompressed flag bit (bit 31 of 4-byte LE block size).
const BLOCK_UNCOMPRESSED_FLAG: u32 = 0x8000_0000;

/// Default version bits (`01`) in LZ4 Frame `FLG` byte.
const FLG_VERSION_BITS: u8 = 0b01 << 6;
const FLG_BLOCK_INDEP: u8 = 1 << 5;
const FLG_BLOCK_CHECKSUM: u8 = 1 << 4;
const FLG_CONTENT_SIZE: u8 = 1 << 3;
const FLG_CONTENT_CHECKSUM: u8 = 1 << 2;
const FLG_DICT_ID: u8 = 1 << 0;

// ── xxHash32 (Pure-Rust Official Spec) ──────────────────────────────────────

const PRIME32_1: u32 = 0x9E37_79B1;
const PRIME32_2: u32 = 0x85EB_CA77;
const PRIME32_3: u32 = 0xC2B2_AE3D;
const PRIME32_4: u32 = 0x27D4_EB2F;
const PRIME32_5: u32 = 0x1656_67B1;

/// Pure-Rust streaming xxHash32 hasher implementing the official xxHash32 specification.
#[derive(Debug, Clone)]
pub struct XxHash32 {
    seed: u32,
    total_len: u64,
    v1: u32,
    v2: u32,
    v3: u32,
    v4: u32,
    mem: [u8; 16],
    mem_len: usize,
}

impl Default for XxHash32 {
    fn default() -> Self {
        Self::new(0)
    }
}

impl XxHash32 {
    /// Construct a new streaming xxHash32 hasher initialized with `seed`.
    pub const fn new(seed: u32) -> Self {
        Self {
            seed,
            total_len: 0,
            v1: seed.wrapping_add(PRIME32_1).wrapping_add(PRIME32_2),
            v2: seed.wrapping_add(PRIME32_2),
            v3: seed,
            v4: seed.wrapping_sub(PRIME32_1),
            mem: [0u8; 16],
            mem_len: 0,
        }
    }

    /// Reset internal state to `seed` so the hasher can be reused.
    pub fn reset(&mut self, seed: u32) {
        *self = Self::new(seed);
    }

    /// Feed an arbitrary slice of bytes into the streaming xxHash32 state.
    pub fn update(&mut self, mut input: &[u8]) {
        if input.is_empty() {
            return;
        }
        self.total_len = self.total_len.wrapping_add(input.len() as u64);

        if self.mem_len + input.len() < 16 {
            self.mem[self.mem_len..self.mem_len + input.len()].copy_from_slice(input);
            self.mem_len += input.len();
            return;
        }

        if self.mem_len > 0 {
            let fill = 16 - self.mem_len;
            self.mem[self.mem_len..16].copy_from_slice(&input[..fill]);
            let block = self.mem;
            self.consume_stripe(&block);
            self.mem_len = 0;
            input = &input[fill..];
        }

        while input.len() >= 16 {
            let stripe = &input[..16];
            self.consume_stripe(stripe);
            input = &input[16..];
        }

        if !input.is_empty() {
            self.mem[..input.len()].copy_from_slice(input);
            self.mem_len = input.len();
        }
    }

    #[inline]
    fn consume_stripe(&mut self, stripe: &[u8]) {
        let l1 = read_u32_le(stripe, 0);
        let l2 = read_u32_le(stripe, 4);
        let l3 = read_u32_le(stripe, 8);
        let l4 = read_u32_le(stripe, 12);
        self.v1 = xxh32_round(self.v1, l1);
        self.v2 = xxh32_round(self.v2, l2);
        self.v3 = xxh32_round(self.v3, l3);
        self.v4 = xxh32_round(self.v4, l4);
    }

    /// Compute the final 32-bit xxHash32 digest without mutating state.
    pub fn finalize(&self) -> u32 {
        let mut h32 = if self.total_len >= 16 {
            self.v1
                .rotate_left(1)
                .wrapping_add(self.v2.rotate_left(7))
                .wrapping_add(self.v3.rotate_left(12))
                .wrapping_add(self.v4.rotate_left(18))
        } else {
            self.seed.wrapping_add(PRIME32_5)
        };

        h32 = h32.wrapping_add(self.total_len as u32);

        let mut idx = 0usize;
        while idx + 4 <= self.mem_len {
            let lane = read_u32_le(&self.mem, idx);
            h32 = h32
                .wrapping_add(lane.wrapping_mul(PRIME32_3))
                .rotate_left(17)
                .wrapping_mul(PRIME32_4);
            idx += 4;
        }

        while idx < self.mem_len {
            h32 = h32
                .wrapping_add(u32::from(self.mem[idx]).wrapping_mul(PRIME32_5))
                .rotate_left(11)
                .wrapping_mul(PRIME32_1);
            idx += 1;
        }

        xxh32_avalanche(h32)
    }
}

#[inline]
const fn xxh32_round(acc: u32, lane: u32) -> u32 {
    acc.wrapping_add(lane.wrapping_mul(PRIME32_2))
        .rotate_left(13)
        .wrapping_mul(PRIME32_1)
}

#[inline]
const fn xxh32_avalanche(mut h32: u32) -> u32 {
    h32 ^= h32 >> 15;
    h32 = h32.wrapping_mul(PRIME32_2);
    h32 ^= h32 >> 13;
    h32 = h32.wrapping_mul(PRIME32_3);
    h32 ^= h32 >> 16;
    h32
}

/// Compute one-shot xxHash32 digest over `data` with `seed`.
pub fn xxhash32(data: &[u8], seed: u32) -> u32 {
    let mut hasher = XxHash32::new(seed);
    hasher.update(data);
    hasher.finalize()
}

/// Compute the 1-byte LZ4 Frame Header Checksum (`(xxhash32(descriptor, 0) >> 8) as u8`).
#[inline]
pub fn lz4_header_checksum(descriptor_bytes: &[u8]) -> u8 {
    ((xxhash32(descriptor_bytes, 0) >> 8) & 0xFF) as u8
}

#[inline]
fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

#[inline]
fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([buf[offset], buf[offset + 1]])
}

#[inline]
const fn hash4(val: u32, log: u32) -> usize {
    (val.wrapping_mul(HASH_MULTIPLIER) >> (32 - log)) as usize
}

// ── Compression Mode & Frame Configuration ──────────────────────────────────

/// LZ4 block compression strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lz4CompressionMode {
    /// Hash-table single-probe match finder with configurable acceleration (`1` = standard fast,
    /// higher values skip bytes faster on incompressible inputs).
    Fast { acceleration: u32 },
    /// High-Compression (HC) hash-chain match finder with bounded chain depth and lazy matching
    /// (`level` clamped to `1..=12`, default `9`).
    HighCompression { level: u8 },
}

impl Default for Lz4CompressionMode {
    fn default() -> Self {
        Self::Fast { acceleration: 1 }
    }
}

impl Lz4CompressionMode {
    /// Standard LZ4 Fast mode (`acceleration = 1`).
    pub const fn fast() -> Self {
        Self::Fast { acceleration: 1 }
    }

    /// Standard LZ4 High-Compression mode at the given level (`1..=12`).
    pub const fn hc(level: u8) -> Self {
        Self::HighCompression { level }
    }

    /// Human-readable label for telemetry reports.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fast { .. } => "lz4-fast",
            Self::HighCompression { .. } => "lz4-hc",
        }
    }

    /// Maximum hash-chain steps probed per position in HC mode.
    const fn hc_max_attempts(level: u8) -> usize {
        match level {
            0..=1 => 8,
            2 => 16,
            3 => 32,
            4 => 48,
            5 => 64,
            6 => 96,
            7 => 128,
            8 => 192,
            9 => 256,
            10 => 384,
            11 => 512,
            _ => 1024,
        }
    }
}

/// Maximum uncompressed block size allowed in an LZ4 Frame (`BD` descriptor bits `6..4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Lz4BlockMaxSize {
    /// 64 KiB (`65,536` bytes, BD id = `4`).
    #[default]
    Kb64,
    /// 256 KiB (`262,144` bytes, BD id = `5`).
    Kb256,
    /// 1 MiB (`1,048,576` bytes, BD id = `6`).
    Mb1,
    /// 4 MiB (`4,194,304` bytes, BD id = `7`).
    Mb4,
}

impl Lz4BlockMaxSize {
    /// Byte capacity of a single block.
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Kb64 => 64 * 1024,
            Self::Kb256 => 256 * 1024,
            Self::Mb1 => 1024 * 1024,
            Self::Mb4 => 4 * 1024 * 1024,
        }
    }

    /// 3-bit `BD` field identifier per LZ4 Frame spec.
    pub const fn bd_id(self) -> u8 {
        match self {
            Self::Kb64 => 4,
            Self::Kb256 => 5,
            Self::Mb1 => 6,
            Self::Mb4 => 7,
        }
    }

    /// Decode `BD` byte into [`Lz4BlockMaxSize`].
    pub fn from_bd_byte(bd: u8) -> Result<Self> {
        if (bd & 0x8F) != 0 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 frame BD byte has non-zero reserved bits: 0x{bd:02X}"
            )));
        }
        match (bd >> 4) & 0x07 {
            4 => Ok(Self::Kb64),
            5 => Ok(Self::Kb256),
            6 => Ok(Self::Mb1),
            7 => Ok(Self::Mb4),
            id => Err(Hwp2xError::InvalidFormat(format!(
                "Unsupported LZ4 frame block max size ID: {id}"
            ))),
        }
    }
}

/// Options controlling LZ4 Frame encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lz4FrameOptions {
    /// Block match-finding strategy (`Fast` vs `HighCompression`).
    pub mode: Lz4CompressionMode,
    /// Maximum uncompressed bytes per LZ4 data block.
    pub block_max_size: Lz4BlockMaxSize,
    /// If `true`, each block is independent (`B.Indep = 1`). If `false`, blocks link
    /// across the 64 KiB rolling history window for stronger multi-block compression.
    pub block_independence: bool,
    /// Emit a 4-byte xxHash32 checksum after each encoded block.
    pub block_checksum: bool,
    /// Emit a 4-byte xxHash32 content checksum after the frame EndMark.
    pub content_checksum: bool,
    /// Store the 8-byte little-endian uncompressed content size in the frame header.
    pub include_content_size: bool,
    /// Optional 4-byte dictionary identifier recorded in the frame header (`DictID`).
    pub dict_id: Option<u32>,
}

impl Default for Lz4FrameOptions {
    fn default() -> Self {
        Self {
            mode: Lz4CompressionMode::fast(),
            block_max_size: Lz4BlockMaxSize::Kb64,
            block_independence: true,
            block_checksum: false,
            content_checksum: true,
            include_content_size: true,
            dict_id: None,
        }
    }
}

impl Lz4FrameOptions {
    /// Preset for fast snapshotting with content checksum.
    pub fn fast() -> Self {
        Self::default()
    }

    /// Preset for high-compression archival snapshots with linked blocks and full checksums.
    pub fn archival_hc() -> Self {
        Self {
            mode: Lz4CompressionMode::hc(9),
            block_max_size: Lz4BlockMaxSize::Kb256,
            block_independence: false,
            block_checksum: true,
            content_checksum: true,
            include_content_size: true,
            dict_id: None,
        }
    }

    /// Attach a preset dictionary identifier (`DictID`).
    pub fn with_dict_id(mut self, dict_id: u32) -> Self {
        self.dict_id = Some(dict_id);
        self
    }

    /// Configure compression mode.
    pub fn with_mode(mut self, mode: Lz4CompressionMode) -> Self {
        self.mode = mode;
        self
    }

    /// Configure linked (`false`) vs independent (`true`) blocks.
    pub fn with_block_independence(mut self, independent: bool) -> Self {
        self.block_independence = independent;
        self
    }

    /// Enable or disable per-block xxHash32 checksums.
    pub fn with_block_checksum(mut self, enabled: bool) -> Self {
        self.block_checksum = enabled;
        self
    }
}

/// Parsed LZ4 Frame Header descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lz4FrameHeader {
    pub version: u8,
    pub block_independence: bool,
    pub block_checksum: bool,
    pub content_checksum: bool,
    pub block_max_size: Lz4BlockMaxSize,
    pub content_size: Option<u64>,
    pub dict_id: Option<u32>,
    pub header_checksum: u8,
    pub header_byte_len: usize,
}

/// Encoding telemetry produced by LZ4 frame compression.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lz4EncodeStats {
    pub mode: Lz4CompressionMode,
    pub raw_bytes: usize,
    pub encoded_bytes: usize,
    pub block_count: usize,
    pub uncompressed_blocks: usize,
    pub compression_ratio: f64,
    pub dict_id: Option<u32>,
    pub content_xxhash32: u32,
}

// ── LZ4 Block Encoding Helpers ──────────────────────────────────────────────

/// Emit a single LZ4 sequence (`literals` followed by an optional match `(offset, match_len)`).
fn emit_sequence(out: &mut Vec<u8>, literals: &[u8], match_offset: Option<u16>, match_len: usize) {
    let lit_len = literals.len();
    let lit_token = lit_len.min(15) as u8;
    let match_token = if match_offset.is_some() {
        match_len.saturating_sub(LZ4_MIN_MATCH).min(15) as u8
    } else {
        0
    };
    out.push((lit_token << 4) | match_token);

    if lit_len >= 15 {
        let mut rem = lit_len - 15;
        while rem >= 255 {
            out.push(255);
            rem -= 255;
        }
        out.push(rem as u8);
    }

    out.extend_from_slice(literals);

    if let Some(offset) = match_offset {
        out.extend_from_slice(&offset.to_le_bytes());
        let ml_extra = match_len - LZ4_MIN_MATCH;
        if ml_extra >= 15 {
            let mut rem = ml_extra - 15;
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }
    }
}

/// Count common matching bytes starting at `a` and `b` up to `b_limit` (exclusive).
#[inline]
fn count_match_len(buf: &[u8], a: usize, b: usize, b_limit: usize) -> usize {
    let mut len = 0usize;
    while b + len < b_limit && buf[a + len] == buf[b + len] {
        len += 1;
    }
    len
}

/// Trim a prefix dictionary to the LZ4 maximum backward distance (`65,535` bytes).
#[inline]
fn trim_dict_tail(dict: &[u8]) -> &[u8] {
    if dict.len() > LZ4_MAX_DISTANCE {
        &dict[dict.len() - LZ4_MAX_DISTANCE..]
    } else {
        dict
    }
}

/// Compress a raw block using the LZ4 Fast hash-table encoder (no preset dictionary).
pub fn lz4_compress_block_fast(input: &[u8], acceleration: u32) -> Vec<u8> {
    lz4_compress_block_fast_with_dict(input, &[], acceleration)
}

/// Compress a raw block using the LZ4 Fast hash-table encoder pre-warmed with up to 64 KiB
/// of prefix `dict` bytes.
pub fn lz4_compress_block_fast_with_dict(input: &[u8], dict: &[u8], acceleration: u32) -> Vec<u8> {
    if input.is_empty() {
        return Vec::new();
    }

    let dict_tail = trim_dict_tail(dict);
    let base = dict_tail.len();

    // If input is too short for any match (<= MFLIMIT and no dictionary) or < MIN_MATCH + LAST_LITERALS
    if input.len() < LZ4_MFLIMIT {
        let mut out = Vec::with_capacity(input.len() + 2);
        emit_sequence(&mut out, input, None, 0);
        return out;
    }

    let mut owned_buf: Vec<u8>;
    let buf: &[u8] = if dict_tail.is_empty() {
        input
    } else {
        owned_buf = Vec::with_capacity(base + input.len());
        owned_buf.extend_from_slice(dict_tail);
        owned_buf.extend_from_slice(input);
        &owned_buf
    };

    let mut table = vec![NO_POS; FAST_HASH_SIZE];

    // Pre-warm hash table from prefix dictionary (step 1 for maximum dictionary match coverage).
    if base >= LZ4_MIN_MATCH {
        let dict_hash_limit = base.saturating_sub(3);
        for dpos in 0..dict_hash_limit {
            let h = hash4(read_u32_le(buf, dpos), FAST_HASH_LOG);
            table[h] = dpos as u32;
        }
    }

    let accel = acceleration.max(1) as usize;
    let total_len = buf.len();
    let mf_limit = total_len.saturating_sub(LZ4_MFLIMIT);
    let match_limit = total_len.saturating_sub(LZ4_LAST_LITERALS);

    let mut out = Vec::with_capacity(input.len() + (input.len() / 255) + 16);
    let mut pos = base;
    let mut anchor = base;

    while pos <= mf_limit {
        let mut step = 1usize;
        let mut search_misses = accel << 6;
        let mut candidate_pos: Option<usize> = None;

        // Probe forward until a valid 4-byte match is found or mf_limit is reached.
        let mut cur = pos;
        loop {
            let v = read_u32_le(buf, cur);
            let h = hash4(v, FAST_HASH_LOG);
            let prev = table[h];
            table[h] = cur as u32;

            if prev != NO_POS {
                let cand = prev as usize;
                let dist = cur.saturating_sub(cand);
                if dist > 0 && dist <= LZ4_MAX_DISTANCE && read_u32_le(buf, cand) == v {
                    pos = cur;
                    candidate_pos = Some(cand);
                    break;
                }
            }

            cur += step;
            search_misses += 1;
            step = search_misses >> 6;
            if cur > mf_limit {
                break;
            }
        }

        let Some(mut cand) = candidate_pos else {
            break;
        };

        // Backtrack match start as far as possible within anchor & dictionary bounds.
        while pos > anchor
            && cand > 0
            && (pos - cand) <= LZ4_MAX_DISTANCE
            && buf[pos - 1] == buf[cand - 1]
        {
            pos -= 1;
            cand -= 1;
        }

        // Extend match forward.
        let mlen = LZ4_MIN_MATCH
            + count_match_len(buf, cand + LZ4_MIN_MATCH, pos + LZ4_MIN_MATCH, match_limit);
        let offset = (pos - cand) as u16;

        emit_sequence(&mut out, &buf[anchor..pos], Some(offset), mlen);

        pos += mlen;
        anchor = pos;

        // Update hash table at tail of match for better subsequent matches.
        if pos <= mf_limit && pos >= base + 2 {
            let prev_idx = pos - 2;
            let h_prev = hash4(read_u32_le(buf, prev_idx), FAST_HASH_LOG);
            table[h_prev] = prev_idx as u32;
        }
    }

    // Emit final literals sequence (always required by LZ4 block format).
    emit_sequence(&mut out, &buf[anchor..total_len], None, 0);
    out
}

/// High-Compression (HC) hash-chain match finder state.
struct HcMatchFinder {
    head: Vec<u32>,
    chain: Vec<u16>,
    next_to_insert: usize,
}

impl HcMatchFinder {
    fn new() -> Self {
        Self {
            head: vec![NO_POS; HC_HASH_SIZE],
            chain: vec![0u16; HC_CHAIN_SIZE],
            next_to_insert: 0,
        }
    }

    /// Insert all positions `[self.next_to_insert..target)` into the hash chain.
    fn insert_up_to(&mut self, buf: &[u8], target: usize) {
        let max_idx = buf.len().saturating_sub(LZ4_MIN_MATCH);
        let end = target.min(max_idx);
        while self.next_to_insert < end {
            let p = self.next_to_insert;
            let h = hash4(read_u32_le(buf, p), HC_HASH_LOG);
            let prev = self.head[h];
            let delta = if prev == NO_POS {
                0u16
            } else {
                let d = p.saturating_sub(prev as usize);
                if d == 0 || d > LZ4_MAX_DISTANCE {
                    0u16
                } else {
                    d as u16
                }
            };
            self.chain[p & HC_CHAIN_MASK] = delta;
            self.head[h] = p as u32;
            self.next_to_insert += 1;
        }
    }

    /// Find the longest match at `pos` within `LZ4_MAX_DISTANCE` probing up to `max_attempts` chain nodes.
    fn find_best_match(
        &mut self,
        buf: &[u8],
        pos: usize,
        match_limit: usize,
        max_attempts: usize,
    ) -> Option<(usize, usize)> {
        if pos + LZ4_MIN_MATCH > match_limit {
            return None;
        }
        self.insert_up_to(buf, pos);

        let target_v = read_u32_le(buf, pos);
        let h = hash4(target_v, HC_HASH_LOG);
        let mut cand_u32 = self.head[h];
        if cand_u32 == NO_POS {
            return None;
        }

        let mut best_len = LZ4_MIN_MATCH - 1;
        let mut best_cand = 0usize;
        let mut attempts = 0usize;
        let min_cand = pos.saturating_sub(LZ4_MAX_DISTANCE);

        while attempts < max_attempts {
            let cand = cand_u32 as usize;
            if cand >= pos || cand < min_cand {
                break;
            }
            if read_u32_le(buf, cand) == target_v {
                // Quick reject using the byte at `best_len` before full scan.
                if pos + best_len < match_limit && buf[cand + best_len] == buf[pos + best_len] {
                    let mlen = LZ4_MIN_MATCH
                        + count_match_len(
                            buf,
                            cand + LZ4_MIN_MATCH,
                            pos + LZ4_MIN_MATCH,
                            match_limit,
                        );
                    if mlen > best_len {
                        best_len = mlen;
                        best_cand = cand;
                        if pos + best_len >= match_limit {
                            break;
                        }
                    }
                }
            }

            let delta = self.chain[cand & HC_CHAIN_MASK] as usize;
            if delta == 0 || delta > cand {
                break;
            }
            cand_u32 = (cand - delta) as u32;
            attempts += 1;
        }

        if best_len >= LZ4_MIN_MATCH {
            Some((best_cand, best_len))
        } else {
            None
        }
    }
}

/// Compress a raw block using the LZ4 High-Compression (HC) hash-chain encoder with lazy matching.
pub fn lz4_compress_block_hc(input: &[u8], level: u8) -> Vec<u8> {
    lz4_compress_block_hc_with_dict(input, &[], level)
}

/// Compress a raw block using the LZ4 High-Compression (HC) encoder pre-warmed with up to 64 KiB
/// of prefix `dict` bytes.
pub fn lz4_compress_block_hc_with_dict(input: &[u8], dict: &[u8], level: u8) -> Vec<u8> {
    if input.is_empty() {
        return Vec::new();
    }
    if input.len() < LZ4_MFLIMIT {
        let mut out = Vec::with_capacity(input.len() + 2);
        emit_sequence(&mut out, input, None, 0);
        return out;
    }

    let dict_tail = trim_dict_tail(dict);
    let base = dict_tail.len();

    let mut owned_buf: Vec<u8>;
    let buf: &[u8] = if dict_tail.is_empty() {
        input
    } else {
        owned_buf = Vec::with_capacity(base + input.len());
        owned_buf.extend_from_slice(dict_tail);
        owned_buf.extend_from_slice(input);
        &owned_buf
    };

    let max_attempts = Lz4CompressionMode::hc_max_attempts(level);
    let use_double_lazy = level >= 6;
    let total_len = buf.len();
    let mf_limit = total_len.saturating_sub(LZ4_MFLIMIT);
    let match_limit = total_len.saturating_sub(LZ4_LAST_LITERALS);

    let mut finder = HcMatchFinder::new();
    if base > 0 {
        finder.insert_up_to(buf, base);
    }

    let mut out = Vec::with_capacity(input.len() + (input.len() / 255) + 16);
    let mut pos = base;
    let mut anchor = base;

    while pos <= mf_limit {
        let Some((mut best_cand, mut best_len)) =
            finder.find_best_match(buf, pos, match_limit, max_attempts)
        else {
            pos += 1;
            continue;
        };

        // Lazy evaluation: check pos+1 (and pos+2 at higher levels) for a strictly better match.
        loop {
            if pos < mf_limit
                && let Some((next_cand, next_len)) =
                    finder.find_best_match(buf, pos + 1, match_limit, max_attempts)
                && next_len > best_len + 1
            {
                pos += 1;
                best_cand = next_cand;
                best_len = next_len;
                continue;
            }

            if use_double_lazy
                && pos + 2 <= mf_limit
                && let Some((next2_cand, next2_len)) =
                    finder.find_best_match(buf, pos + 2, match_limit, max_attempts / 2)
                && next2_len > best_len + 2
            {
                pos += 2;
                best_cand = next2_cand;
                best_len = next2_len;
                continue;
            }
            break;
        }

        let offset = (pos - best_cand) as u16;
        emit_sequence(&mut out, &buf[anchor..pos], Some(offset), best_len);

        pos += best_len;
        anchor = pos;
    }

    emit_sequence(&mut out, &buf[anchor..total_len], None, 0);
    out
}

/// Compress a raw block using the specified [`Lz4CompressionMode`] and optional prefix dictionary.
pub fn lz4_compress_block(input: &[u8], mode: Lz4CompressionMode, dict: &[u8]) -> Vec<u8> {
    match mode {
        Lz4CompressionMode::Fast { acceleration } => {
            lz4_compress_block_fast_with_dict(input, dict, acceleration)
        }
        Lz4CompressionMode::HighCompression { level } => {
            lz4_compress_block_hc_with_dict(input, dict, level)
        }
    }
}

// ── LZ4 Block Decoding ──────────────────────────────────────────────────────

/// Decompress a raw LZ4 block without a preset dictionary, enforcing `max_output_size`.
pub fn lz4_decompress_block(src: &[u8], max_output_size: usize) -> Result<Vec<u8>> {
    lz4_decompress_block_with_dict(src, &[], max_output_size)
}

/// Decompress a raw LZ4 block using an optional prefix dictionary (last 64 KiB used),
/// with strict bounds and overflow validation.
pub fn lz4_decompress_block_with_dict(
    src: &[u8],
    dict: &[u8],
    max_output_size: usize,
) -> Result<Vec<u8>> {
    if src.is_empty() {
        return Ok(Vec::new());
    }

    let dict_tail = trim_dict_tail(dict);
    let mut out = Vec::with_capacity((src.len().saturating_mul(2)).min(max_output_size));
    let mut ip = 0usize;

    while ip < src.len() {
        let token = src[ip];
        ip += 1;

        // 1. Decode literal length.
        let mut lit_len = usize::from(token >> 4);
        if lit_len == 15 {
            loop {
                if ip >= src.len() {
                    return Err(Hwp2xError::InvalidFormat(
                        "LZ4 block truncated while reading extended literal length".to_string(),
                    ));
                }
                let add = usize::from(src[ip]);
                ip += 1;
                lit_len = lit_len.checked_add(add).ok_or_else(|| {
                    Hwp2xError::InvalidFormat("LZ4 block literal length overflow".to_string())
                })?;
                if add != 255 {
                    break;
                }
            }
        }

        // 2. Copy literals.
        let lit_end = ip.checked_add(lit_len).ok_or_else(|| {
            Hwp2xError::InvalidFormat("LZ4 block literal slice overflow".to_string())
        })?;
        if lit_end > src.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 block literal run ({lit_len} bytes) exceeds remaining input ({} bytes)",
                src.len() - ip
            )));
        }
        let new_len = out
            .len()
            .checked_add(lit_len)
            .ok_or_else(|| Hwp2xError::InvalidFormat("LZ4 output size overflow".to_string()))?;
        if new_len > max_output_size {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 decompressed size exceeds limit ({new_len} > {max_output_size})"
            )));
        }
        out.extend_from_slice(&src[ip..lit_end]);
        ip = lit_end;

        // End of block is reached immediately after the final literal sequence.
        if ip >= src.len() {
            break;
        }

        // 3. Read 16-bit little-endian match offset.
        if ip + 2 > src.len() {
            return Err(Hwp2xError::InvalidFormat(
                "LZ4 block truncated while reading 16-bit match offset".to_string(),
            ));
        }
        let offset = usize::from(read_u16_le(src, ip));
        ip += 2;
        if offset == 0 {
            return Err(Hwp2xError::InvalidFormat(
                "LZ4 block contains illegal zero match offset".to_string(),
            ));
        }

        // 4. Decode match length.
        let mut match_len = usize::from(token & 0x0F) + LZ4_MIN_MATCH;
        if (token & 0x0F) == 15 {
            loop {
                if ip >= src.len() {
                    return Err(Hwp2xError::InvalidFormat(
                        "LZ4 block truncated while reading extended match length".to_string(),
                    ));
                }
                let add = usize::from(src[ip]);
                ip += 1;
                match_len = match_len.checked_add(add).ok_or_else(|| {
                    Hwp2xError::InvalidFormat("LZ4 block match length overflow".to_string())
                })?;
                if add != 255 {
                    break;
                }
            }
        }

        let target_len = out.len().checked_add(match_len).ok_or_else(|| {
            Hwp2xError::InvalidFormat("LZ4 match output size overflow".to_string())
        })?;
        if target_len > max_output_size {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 decompressed match exceeds limit ({target_len} > {max_output_size})"
            )));
        }

        // 5. Copy match bytes (supports dictionary tail, cross-boundary, and overlapping RLE).
        if offset > out.len() {
            let dict_needed = offset - out.len();
            if dict_needed > dict_tail.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 match offset {offset} exceeds available output ({}) + dictionary ({})",
                    out.len(),
                    dict_tail.len()
                )));
            }
            let dict_start = dict_tail.len() - dict_needed;
            let from_dict = dict_needed.min(match_len);
            out.extend_from_slice(&dict_tail[dict_start..dict_start + from_dict]);

            let rem = match_len - from_dict;
            if rem > 0 {
                // After copying `dict_needed` bytes, `out.len() == offset`, so continuation starts at index 0.
                out.reserve(rem);
                for src_idx in (out.len() - offset..).take(rem) {
                    let b = out[src_idx];
                    out.push(b);
                }
            }
        } else {
            let mut src_idx = out.len() - offset;
            if offset >= match_len {
                // Non-overlapping copy inside `out`.
                out.extend_from_within(src_idx..src_idx + match_len);
            } else {
                // Overlapping RLE-style match copy (e.g., offset == 1 repeating single byte).
                out.reserve(match_len);
                for _ in 0..match_len {
                    let b = out[src_idx];
                    out.push(b);
                    src_idx += 1;
                }
            }
        }
    }

    Ok(out)
}

// ── LZ4 Frame Format Encoder & Decoder ──────────────────────────────────────

/// Encode `input` into a standard LZ4 Frame (v1.6.4) without a preset dictionary.
pub fn lz4_compress_frame(
    input: &[u8],
    opts: &Lz4FrameOptions,
) -> Result<(Vec<u8>, Lz4EncodeStats)> {
    lz4_compress_frame_with_dict(input, &[], opts)
}

/// Encode `input` into a standard LZ4 Frame (v1.6.4) pre-warmed with `dict`.
pub fn lz4_compress_frame_with_dict(
    input: &[u8],
    dict: &[u8],
    opts: &Lz4FrameOptions,
) -> Result<(Vec<u8>, Lz4EncodeStats)> {
    let mut out = Vec::with_capacity(input.len() + 32);

    // 1. Magic number (4 bytes LE)
    out.extend_from_slice(&LZ4_FRAME_MAGIC.to_le_bytes());

    // 2. Frame descriptor bytes (FLG, BD, [Content Size], [DictID])
    let mut flg = FLG_VERSION_BITS;
    if opts.block_independence {
        flg |= FLG_BLOCK_INDEP;
    }
    if opts.block_checksum {
        flg |= FLG_BLOCK_CHECKSUM;
    }
    if opts.include_content_size {
        flg |= FLG_CONTENT_SIZE;
    }
    if opts.content_checksum {
        flg |= FLG_CONTENT_CHECKSUM;
    }
    if opts.dict_id.is_some() {
        flg |= FLG_DICT_ID;
    }

    let bd = opts.block_max_size.bd_id() << 4;

    let descriptor_start = out.len();
    out.push(flg);
    out.push(bd);
    if opts.include_content_size {
        out.extend_from_slice(&(input.len() as u64).to_le_bytes());
    }
    if let Some(did) = opts.dict_id {
        out.extend_from_slice(&did.to_le_bytes());
    }
    let hc = lz4_header_checksum(&out[descriptor_start..]);
    out.push(hc);

    // 3. Encode data blocks.
    let block_cap = opts.block_max_size.byte_size();
    let mut content_hasher = XxHash32::new(0);
    let mut rolling_dict: Vec<u8> = trim_dict_tail(dict).to_vec();
    let mut block_count = 0usize;
    let mut uncompressed_blocks = 0usize;

    let mut offset = 0usize;
    while offset < input.len() {
        let end = (offset + block_cap).min(input.len());
        let chunk = &input[offset..end];
        content_hasher.update(chunk);

        let active_dict: &[u8] = if opts.block_independence {
            if block_count == 0 {
                trim_dict_tail(dict)
            } else {
                &[]
            }
        } else {
            &rolling_dict
        };

        let compressed = lz4_compress_block(chunk, opts.mode, active_dict);
        if compressed.len() < chunk.len() {
            let block_size = compressed.len() as u32;
            out.extend_from_slice(&block_size.to_le_bytes());
            out.extend_from_slice(&compressed);
            if opts.block_checksum {
                let bc = xxhash32(&compressed, 0);
                out.extend_from_slice(&bc.to_le_bytes());
            }
        } else {
            // Incompressible block: emit raw payload with bit 31 set.
            let block_size = (chunk.len() as u32) | BLOCK_UNCOMPRESSED_FLAG;
            out.extend_from_slice(&block_size.to_le_bytes());
            out.extend_from_slice(chunk);
            if opts.block_checksum {
                let bc = xxhash32(chunk, 0);
                out.extend_from_slice(&bc.to_le_bytes());
            }
            uncompressed_blocks += 1;
        }

        if !opts.block_independence {
            update_rolling_window(&mut rolling_dict, chunk);
        }

        block_count += 1;
        offset = end;
    }

    // 4. EndMark (0x00000000)
    out.extend_from_slice(&0u32.to_le_bytes());

    // 5. Optional Content Checksum (4 bytes LE xxHash32)
    let content_xx = content_hasher.finalize();
    if opts.content_checksum {
        out.extend_from_slice(&content_xx.to_le_bytes());
    }

    let ratio = if input.is_empty() {
        1.0
    } else {
        out.len() as f64 / input.len() as f64
    };

    let stats = Lz4EncodeStats {
        mode: opts.mode,
        raw_bytes: input.len(),
        encoded_bytes: out.len(),
        block_count,
        uncompressed_blocks,
        compression_ratio: ratio,
        dict_id: opts.dict_id,
        content_xxhash32: content_xx,
    };

    Ok((out, stats))
}

/// Maintain a rolling 64 KiB suffix history window for linked-block LZ4 frames.
fn update_rolling_window(window: &mut Vec<u8>, chunk: &[u8]) {
    if chunk.len() >= LZ4_MAX_DISTANCE {
        window.clear();
        window.extend_from_slice(&chunk[chunk.len() - LZ4_MAX_DISTANCE..]);
    } else {
        window.extend_from_slice(chunk);
        if window.len() > LZ4_MAX_DISTANCE {
            let excess = window.len() - LZ4_MAX_DISTANCE;
            window.drain(..excess);
        }
    }
}

/// Parse and validate an LZ4 Frame Header (including header checksum `HC`) without decompressing.
pub fn inspect_lz4_frame_header(data: &[u8]) -> Result<Lz4FrameHeader> {
    if data.len() < 7 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "LZ4 frame too short for header ({} bytes < 7)",
            data.len()
        )));
    }
    let magic = read_u32_le(data, 0);
    if magic != LZ4_FRAME_MAGIC {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid LZ4 frame magic: 0x{magic:08X} (expected 0x{LZ4_FRAME_MAGIC:08X})"
        )));
    }

    let flg = data[4];
    let bd = data[5];
    let version = (flg >> 6) & 0x03;
    if version != 1 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Unsupported LZ4 frame version: {version} (expected 1)"
        )));
    }
    if (flg & 0x02) != 0 {
        return Err(Hwp2xError::InvalidFormat(
            "LZ4 frame FLG reserved bit 1 must be zero".to_string(),
        ));
    }

    let block_independence = (flg & FLG_BLOCK_INDEP) != 0;
    let block_checksum = (flg & FLG_BLOCK_CHECKSUM) != 0;
    let has_content_size = (flg & FLG_CONTENT_SIZE) != 0;
    let content_checksum = (flg & FLG_CONTENT_CHECKSUM) != 0;
    let has_dict_id = (flg & FLG_DICT_ID) != 0;

    let block_max_size = Lz4BlockMaxSize::from_bd_byte(bd)?;

    let mut pos = 6usize;
    let content_size = if has_content_size {
        if pos + 8 > data.len() {
            return Err(Hwp2xError::InvalidFormat(
                "LZ4 frame truncated while reading Content Size field".to_string(),
            ));
        }
        let sz = u64::from_le_bytes([
            data[pos],
            data[pos + 1],
            data[pos + 2],
            data[pos + 3],
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]);
        pos += 8;
        Some(sz)
    } else {
        None
    };

    let dict_id = if has_dict_id {
        if pos + 4 > data.len() {
            return Err(Hwp2xError::InvalidFormat(
                "LZ4 frame truncated while reading DictID field".to_string(),
            ));
        }
        let did = read_u32_le(data, pos);
        pos += 4;
        Some(did)
    } else {
        None
    };

    if pos >= data.len() {
        return Err(Hwp2xError::InvalidFormat(
            "LZ4 frame truncated before Header Checksum (HC)".to_string(),
        ));
    }

    let expected_hc = lz4_header_checksum(&data[4..pos]);
    let actual_hc = data[pos];
    if actual_hc != expected_hc {
        return Err(Hwp2xError::InvalidFormat(format!(
            "LZ4 frame header checksum mismatch: got 0x{actual_hc:02X}, expected 0x{expected_hc:02X}"
        )));
    }
    pos += 1;

    Ok(Lz4FrameHeader {
        version,
        block_independence,
        block_checksum,
        content_checksum,
        block_max_size,
        content_size,
        dict_id,
        header_checksum: actual_hc,
        header_byte_len: pos,
    })
}

/// Decompress a standard LZ4 Frame without an external dictionary.
pub fn lz4_decompress_frame(data: &[u8]) -> Result<Vec<u8>> {
    lz4_decompress_frame_with_dict(data, &[], None, LZ4_DEFAULT_MAX_DECOMPRESSED_BYTES)
}

/// Decompress a standard LZ4 Frame (supporting concatenated & skippable frames) with an optional
/// preset dictionary, optional `expected_dict_id` check, and `max_output_size` safety guard.
pub fn lz4_decompress_frame_with_dict(
    data: &[u8],
    dict: &[u8],
    expected_dict_id: Option<u32>,
    max_output_size: usize,
) -> Result<Vec<u8>> {
    if data.len() < 4 {
        return Err(Hwp2xError::InvalidFormat(
            "LZ4 frame payload is empty or truncated".to_string(),
        ));
    }

    let mut out = Vec::new();
    let mut cursor = 0usize;
    let mut saw_data_frame = false;

    while cursor < data.len() {
        if cursor + 4 > data.len() {
            return Err(Hwp2xError::InvalidFormat(
                "Trailing truncated bytes after LZ4 frame".to_string(),
            ));
        }
        let magic = read_u32_le(data, cursor);

        // Handle LZ4 skippable frames (`0x184D2A50..=0x184D2A5F`).
        if (LZ4_SKIPPABLE_MAGIC_MIN..=LZ4_SKIPPABLE_MAGIC_MAX).contains(&magic) {
            if cursor + 8 > data.len() {
                return Err(Hwp2xError::InvalidFormat(
                    "LZ4 skippable frame truncated while reading frame size".to_string(),
                ));
            }
            let skip_len = read_u32_le(data, cursor + 4) as usize;
            let next = cursor
                .checked_add(8)
                .and_then(|v| v.checked_add(skip_len))
                .ok_or_else(|| {
                    Hwp2xError::InvalidFormat("LZ4 skippable frame size overflow".to_string())
                })?;
            if next > data.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 skippable frame length ({skip_len}) exceeds input bounds"
                )));
            }
            cursor = next;
            continue;
        }

        let hdr = inspect_lz4_frame_header(&data[cursor..])?;
        saw_data_frame = true;

        if let Some(frame_did) = hdr.dict_id {
            if let Some(exp_did) = expected_dict_id
                && frame_did != exp_did
            {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 frame DictID mismatch: frame requires 0x{frame_did:08X}, supplied 0x{exp_did:08X}"
                )));
            }
            if dict.is_empty() && expected_dict_id.is_some() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 frame requires dictionary 0x{frame_did:08X} but empty dictionary was supplied"
                )));
            }
        }

        if let Some(cs) = hdr.content_size
            && cs > max_output_size as u64
        {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 frame declared Content Size ({cs}) exceeds safety limit ({max_output_size})"
            )));
        }

        let mut pos = cursor + hdr.header_byte_len;
        let block_max = hdr.block_max_size.byte_size();
        let mut frame_hasher = XxHash32::new(0);
        let mut frame_written = 0usize;
        let mut block_idx = 0usize;
        let mut rolling_dict: Vec<u8> = trim_dict_tail(dict).to_vec();

        loop {
            if pos + 4 > data.len() {
                return Err(Hwp2xError::InvalidFormat(
                    "LZ4 frame truncated while reading block header".to_string(),
                ));
            }
            let raw_size = read_u32_le(data, pos);
            pos += 4;

            if raw_size == 0 {
                // EndMark reached.
                break;
            }

            let is_uncompressed = (raw_size & BLOCK_UNCOMPRESSED_FLAG) != 0;
            let payload_len = (raw_size & !BLOCK_UNCOMPRESSED_FLAG) as usize;
            if payload_len > block_max {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 block size ({payload_len}) exceeds frame block maximum ({block_max})"
                )));
            }

            let block_end = pos.checked_add(payload_len).ok_or_else(|| {
                Hwp2xError::InvalidFormat("LZ4 block length overflow".to_string())
            })?;
            if block_end > data.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 block payload ({payload_len} bytes) truncated"
                )));
            }
            let block_payload = &data[pos..block_end];
            pos = block_end;

            if hdr.block_checksum {
                if pos + 4 > data.len() {
                    return Err(Hwp2xError::InvalidFormat(
                        "LZ4 frame truncated while reading block checksum".to_string(),
                    ));
                }
                let stored_bc = read_u32_le(data, pos);
                pos += 4;
                let actual_bc = xxhash32(block_payload, 0);
                if stored_bc != actual_bc {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "LZ4 block {block_idx} checksum mismatch: got 0x{actual_bc:08X}, expected 0x{stored_bc:08X}"
                    )));
                }
            }

            let remaining_budget = max_output_size.saturating_sub(out.len());
            let block_limit = block_max.min(remaining_budget);

            let decoded = if is_uncompressed {
                if payload_len > block_limit {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "LZ4 uncompressed block exceeds max output limit ({payload_len} > {block_limit})"
                    )));
                }
                block_payload.to_vec()
            } else {
                let active_dict: &[u8] = if hdr.block_independence {
                    if block_idx == 0 {
                        trim_dict_tail(dict)
                    } else {
                        &[]
                    }
                } else {
                    &rolling_dict
                };
                lz4_decompress_block_with_dict(block_payload, active_dict, block_limit)?
            };

            if hdr.content_checksum {
                frame_hasher.update(&decoded);
            }
            if !hdr.block_independence {
                update_rolling_window(&mut rolling_dict, &decoded);
            }

            frame_written += decoded.len();
            out.extend_from_slice(&decoded);
            block_idx += 1;
        }

        if let Some(expected_sz) = hdr.content_size
            && (frame_written as u64) != expected_sz
        {
            return Err(Hwp2xError::InvalidFormat(format!(
                "LZ4 frame decompressed size mismatch: got {frame_written}, header declared {expected_sz}"
            )));
        }

        if hdr.content_checksum {
            if pos + 4 > data.len() {
                return Err(Hwp2xError::InvalidFormat(
                    "LZ4 frame truncated while reading content checksum".to_string(),
                ));
            }
            let stored_cc = read_u32_le(data, pos);
            pos += 4;
            let actual_cc = frame_hasher.finalize();
            if stored_cc != actual_cc {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "LZ4 frame content checksum mismatch: got 0x{actual_cc:08X}, expected 0x{stored_cc:08X}"
                )));
            }
        }

        cursor = pos;
    }

    if !saw_data_frame {
        return Err(Hwp2xError::InvalidFormat(
            "LZ4 stream contained only skippable frames and no data frame".to_string(),
        ));
    }

    Ok(out)
}

// ── Pre-Trained HWPX/XML Dictionary Pre-Warming ─────────────────────────────

/// Canonical HWPX/OWPML XML boilerplate segments ordered with the highest-frequency
/// section/paragraph/run/table patterns closest to the tail (smallest LZ4 backward offsets!).
const HWPX_DICT_SEGMENTS: &[&str] = &[
    // --- Tier 1: Archive metadata, OPF, ODF manifest, version & settings ---
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    "application/hwp+zip",
    "application/hwpml-package+xml",
    "urn:oasis:names:tc:opendocument:xmlns:container",
    "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0",
    "<ocf:container xmlns:ocf=\"urn:oasis:names:tc:opendocument:xmlns:container\"><ocf:rootfiles><ocf:rootfile full-path=\"Contents/content.hpf\" media-type=\"application/hwpml-package+xml\"/></ocf:rootfiles></ocf:container>",
    "<hv:HCFVersion xmlns:hv=\"http://www.hancom.co.kr/hwpml/2011/version\" tagetApplication=\"WORDPROCESSOR\" major=\"5\" minor=\"1\" micro=\"0\" buildNumber=\"0\" os=\"1\" xmlVersion=\"1.4\" application=\"hwp2x\" appVersion=\"0.3.0\"/>",
    "<ha:HWPApplicationSetting xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\"><ha:CaretPosition listIDRef=\"0\" paraIDRef=\"0\" pos=\"0\"/></ha:HWPApplicationSetting>",
    "<opf:package xmlns:opf=\"http://www.idpf.org/2007/opf/\" version=\"\" unique-identifier=\"\" id=\"\"><opf:metadata><opf:title>",
    "</opf:title><opf:language>ko</opf:language><opf:meta name=\"creator\" content=\"text\">",
    "</opf:meta><opf:meta name=\"subject\" content=\"text\"></opf:meta></opf:metadata><opf:manifest>",
    "<opf:item id=\"header\" href=\"Contents/header.xml\" media-type=\"application/xml\"/>",
    "<opf:item id=\"section0\" href=\"Contents/section0.xml\" media-type=\"application/xml\"/>",
    "<opf:item id=\"BIN0001\" href=\"BinData/BIN0001.png\" media-type=\"image/png\" isEmbeded=\"1\"/>",
    "<opf:spine><opf:itemref idref=\"header\" linear=\"yes\"/><opf:itemref idref=\"section0\" linear=\"yes\"/></opf:spine></opf:package>",
    "<odf:file-entry odf:full-path=\"Contents/section0.xml\" odf:media-type=\"application/xml\"/>",
    "<odf:file-entry odf:full-path=\"BinData/BIN0001.png\" odf:media-type=\"image/png\"/>",
    // --- Tier 2: OWPML / KS X 6101 full namespace declarations ---
    "xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\" ",
    "xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" ",
    "xmlns:hp10=\"http://www.hancom.co.kr/hwpml/2016/paragraph\" ",
    "xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" ",
    "xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" ",
    "xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\" ",
    "xmlns:hhs=\"http://www.hancom.co.kr/hwpml/2011/history\" ",
    "xmlns:hm=\"http://www.hancom.co.kr/hwpml/2011/master-page\" ",
    "xmlns:hpf=\"http://www.hancom.co.kr/schema/2011/hpf\" ",
    "xmlns:dc=\"http://purl.org/dc/elements/1.1/\" ",
    "xmlns:opf=\"http://www.idpf.org/2007/opf/\" ",
    "xmlns:ooxmlchart=\"http://www.hancom.co.kr/hwpml/2016/ooxmlchart\" ",
    "xmlns:hwpunitchar=\"http://www.hancom.co.kr/hwpml/2016/HwpUnitChar\" ",
    "xmlns:epub=\"http://www.idpf.org/2007/ops\" ",
    "xmlns:config=\"urn:oasis:names:tc:opendocument:xmlns:config:1.0\"",
    // --- Tier 3: Contents/header.xml structures ---
    "<hh:head version=\"1.4\" secCnt=\"1\"><hh:beginNum page=\"1\" footnote=\"1\" endnote=\"1\" pic=\"1\" tbl=\"1\" equation=\"1\"/>",
    "<hh:refList><hh:fontfaces itemCnt=\"7\"><hh:fontface lang=\"HANGUL\" fontCnt=\"2\">",
    "<hh:font id=\"0\" face=\"함초롬바탕\" type=\"TTF\" isEmbedded=\"0\"><hh:typeInfo familyType=\"FCAT_GOTHIC\" weight=\"6\" proportion=\"4\" contrast=\"0\" strokeVariation=\"1\" armStyle=\"1\" letterform=\"1\" midline=\"1\" xHeight=\"1\"/></hh:font>",
    "<hh:font id=\"1\" face=\"함초롬돋움\" type=\"TTF\" isEmbedded=\"0\"/>",
    "<hh:fontface lang=\"LATIN\" fontCnt=\"2\"><hh:fontface lang=\"HANJA\" fontCnt=\"2\"><hh:fontface lang=\"JAPANESE\" fontCnt=\"2\"><hh:fontface lang=\"OTHER\" fontCnt=\"2\"><hh:fontface lang=\"SYMBOL\" fontCnt=\"2\"><hh:fontface lang=\"USER\" fontCnt=\"2\">",
    "</hh:fontface></hh:fontfaces>",
    "<hh:borderFills itemCnt=\"3\"><hh:borderFill id=\"1\" threeD=\"0\" shadow=\"0\" centerLine=\"NONE\" breakCellSeparateLine=\"0\">",
    "<hh:slash type=\"NONE\" Crooked=\"0\" isCounter=\"0\"/><hh:backSlash type=\"NONE\" Crooked=\"0\" isCounter=\"0\"/>",
    "<hh:leftBorder type=\"SOLID\" width=\"0.12 mm\" color=\"#000000\"/><hh:rightBorder type=\"SOLID\" width=\"0.12 mm\" color=\"#000000\"/><hh:topBorder type=\"SOLID\" width=\"0.12 mm\" color=\"#000000\"/><hh:bottomBorder type=\"SOLID\" width=\"0.12 mm\" color=\"#000000\"/>",
    "<hh:diagonal type=\"SOLID\" width=\"0.1 mm\" color=\"#000000\"/><hc:fillBrush><hc:winBrush faceColor=\"#FFFFFF\" hatchColor=\"#999999\" alpha=\"0\"/></hc:fillBrush></hh:borderFill></hh:borderFills>",
    "<hh:charProperties itemCnt=\"1\"><hh:charPr id=\"0\" height=\"1000\" textColor=\"#000000\" shadeColor=\"none\" useFontSpace=\"0\" useKerning=\"0\" symMark=\"NONE\" borderFillIDRef=\"2\">",
    "<hh:fontRef hangul=\"0\" latin=\"0\" hanja=\"0\" japanese=\"0\" other=\"0\" symbol=\"0\" user=\"0\"/>",
    "<hh:ratio hangul=\"100\" latin=\"100\" hanja=\"100\" japanese=\"100\" other=\"100\" symbol=\"100\" user=\"100\"/>",
    "<hh:spacing hangul=\"0\" latin=\"0\" hanja=\"0\" japanese=\"0\" other=\"0\" symbol=\"0\" user=\"0\"/>",
    "<hh:relSz hangul=\"100\" latin=\"100\" hanja=\"100\" japanese=\"100\" other=\"100\" symbol=\"100\" user=\"100\"/>",
    "<hh:offset hangul=\"0\" latin=\"0\" hanja=\"0\" japanese=\"0\" other=\"0\" symbol=\"0\" user=\"0\"/>",
    "<hh:bold/><hh:italic/><hh:underline type=\"NONE\" shape=\"SOLID\" color=\"#000000\"/><hh:strikeout shape=\"NONE\" color=\"#000000\"/><hh:outline type=\"NONE\"/><hh:shadow type=\"NONE\" color=\"#C0C0C0\" offsetX=\"10\" offsetY=\"10\"/></hh:charPr></hh:charProperties>",
    "<hh:tabProperties itemCnt=\"1\"><hh:tabPr id=\"0\" autoTabLeft=\"0\" autoTabRight=\"0\"/></hh:tabProperties>",
    "<hh:numberings itemCnt=\"1\"><hh:numbering id=\"1\" start=\"0\"><hh:paraHead start=\"1\" level=\"1\" align=\"LEFT\" useInstWidth=\"1\" autoIndent=\"1\" widthAdjust=\"0\" textOffsetType=\"PERCENT\" textOffset=\"50\" numFormat=\"DIGIT\" charPrIDRef=\"4294967295\" checkable=\"0\">^1.</hh:paraHead></hh:numbering></hh:numberings>",
    "<hh:bullets itemCnt=\"1\"><hh:bullet id=\"1\" char=\"•\" useImage=\"0\"/></hh:bullets>",
    "<hh:paraProperties itemCnt=\"1\"><hh:paraPr id=\"0\" tabPrIDRef=\"0\" condense=\"0\" fontLineHeight=\"0\" snapToGrid=\"1\" suppressLineNumbers=\"0\" checked=\"0\">",
    "<hh:align horizontal=\"JUSTIFY\" vertical=\"BASELINE\"/><hh:heading type=\"NONE\" idRef=\"0\" level=\"0\"/><hh:breakSetting breakLatinWord=\"KEEP_WORD\" breakNonLatinWord=\"KEEP_WORD\" widowOrphan=\"0\" keepWithNext=\"0\" keepLines=\"0\" pageBreakBefore=\"0\" lineWrap=\"BREAK\"/>",
    "<hh:autoSpacing eAsianEng=\"0\" eAsianNum=\"0\"/><hh:margin><hc:intent value=\"0\" unit=\"HWPUNIT\"/><hc:left value=\"0\" unit=\"HWPUNIT\"/><hc:right value=\"0\" unit=\"HWPUNIT\"/><hc:prev value=\"0\" unit=\"HWPUNIT\"/><hc:next value=\"0\" unit=\"HWPUNIT\"/></hh:margin>",
    "<hh:lineSpacing type=\"PERCENT\" value=\"160\" unit=\"HWPUNIT\"/><hh:border borderFillIDRef=\"2\" offsetLeft=\"0\" offsetRight=\"0\" offsetTop=\"0\" offsetBottom=\"0\" connect=\"0\" ignoreMargin=\"0\"/></hh:paraPr></hh:paraProperties>",
    "<hh:styles itemCnt=\"1\"><hh:style id=\"0\" type=\"PARA\" name=\"바탕글\" engName=\"Normal\" paraPrIDRef=\"0\" charPrIDRef=\"0\" nextStyleIDRef=\"0\" langID=\"1042\" lockForm=\"0\"/></hh:styles>",
    "<hh:compatibleDocument targetProgram=\"HWP201X\"><hh:layoutCompatibility/></hh:compatibleDocument></hh:refList></hh:head>",
    // --- Tier 4: Section properties, tables, pictures, equations, shapes, controls ---
    "<hs:sec xmlns:ha=\"http://www.hancom.co.kr/hwpml/2011/app\" xmlns:hp=\"http://www.hancom.co.kr/hwpml/2011/paragraph\" xmlns:hs=\"http://www.hancom.co.kr/hwpml/2011/section\" xmlns:hc=\"http://www.hancom.co.kr/hwpml/2011/core\" xmlns:hh=\"http://www.hancom.co.kr/hwpml/2011/head\">",
    "<hp:secPr id=\"\" textDirection=\"HORIZONTAL\" spaceColumns=\"1134\" tabStop=\"8000\" tabStopVal=\"4000\" tabStopUnit=\"HWPUNIT\" outlineShapeIDRef=\"1\" memoShapeIDRef=\"0\" textVerticalWidthHead=\"0\" masterPageCnt=\"0\">",
    "<hp:grid lineGrid=\"0\" charGrid=\"0\" wonggojiFormat=\"0\"/><hp:startNum pageStartsOn=\"BOTH\" page=\"0\" pic=\"0\" tbl=\"0\" equation=\"0\"/><hp:visibility hideFirstHeader=\"0\" hideFirstFooter=\"0\" hideFirstMasterPage=\"0\" border=\"SHOW_ALL\" fill=\"SHOW_ALL\" hideFirstPageNum=\"0\" hideFirstEmptyLine=\"0\" showLineNumber=\"0\"/>",
    "<hp:lineNumberShape restartType=\"0\" countBy=\"0\" distance=\"0\" startNumber=\"0\"/><hp:pagePr landscape=\"WIDELY\" width=\"59528\" height=\"84188\" gutterType=\"LEFT_ONLY\"><hp:margin header=\"4252\" footer=\"4252\" gutter=\"0\" left=\"8504\" right=\"8504\" top=\"5668\" bottom=\"4252\"/></hp:pagePr>",
    "<hp:footNotePr><hp:autoNumFormat type=\"DIGIT\" userChar=\"\" prefixChar=\"\" suffixChar=\")\" supscript=\"0\"/><hp:noteLine length=\"-1\" type=\"SOLID\" width=\"0.12 mm\" color=\"#000000\"/><hp:noteSpacing betweenNotes=\"283\" belowLine=\"567\" aboveLine=\"850\"/><hp:numbering type=\"CONTINUOUS\" newNum=\"1\"/><hp:placement place=\"EACH_COLUMN\" beneathText=\"0\"/></hp:footNotePr>",
    "<hp:pageBorderFill type=\"BOTH\" borderFillIDRef=\"1\" textBorder=\"PAPER\" headerInside=\"0\" footerInside=\"0\" fillArea=\"PAPER\"><hp:offset left=\"1417\" right=\"1417\" top=\"1417\" bottom=\"1417\"/></hp:pageBorderFill></hp:secPr>",
    "<hp:ctrl><hp:colPr id=\"\" type=\"NEWSPAPER\" layout=\"LEFT\" colCount=\"1\" sameSz=\"1\" sameGap=\"0\"/></hp:ctrl>",
    "<hp:ctrl><hp:header id=\"0\" applyPageType=\"BOTH\"><hp:subList id=\"\" textDirection=\"HORIZONTAL\" lineWrap=\"BREAK\" vertAlign=\"TOP\" linkListIDRef=\"0\" linkListNextIDRef=\"0\" textWidth=\"0\" textHeight=\"0\" hasTextRef=\"0\" hasNumRef=\"0\">",
    "<hp:ctrl><hp:footer id=\"0\" applyPageType=\"BOTH\"><hp:subList id=\"\" textDirection=\"HORIZONTAL\" lineWrap=\"BREAK\" vertAlign=\"TOP\" linkListIDRef=\"0\" linkListNextIDRef=\"0\" textWidth=\"0\" textHeight=\"0\" hasTextRef=\"0\" hasNumRef=\"0\">",
    "<hp:tbl id=\"1\" zOrder=\"0\" numberingType=\"TABLE\" textWrap=\"TOP_AND_BOTTOM\" textFlow=\"BOTH_SIDES\" lock=\"0\" dropcapstyle=\"None\" pageBreak=\"CELL\" repeatHeader=\"1\" rowCnt=\"4\" colCnt=\"3\" cellSpacing=\"0\" borderFillIDRef=\"2\" noAdjust=\"0\">",
    "<hp:sz width=\"42520\" widthRelTo=\"ABSOLUTE\" height=\"12000\" heightRelTo=\"ABSOLUTE\" protect=\"0\"/><hp:pos treatAsChar=\"1\" affectLSpacing=\"0\" flowWithText=\"1\" allowOverlap=\"0\" holdAnchorAndSO=\"0\" vertRelTo=\"PARA\" horzRelTo=\"COLUMN\" vertAlign=\"TOP\" horzAlign=\"LEFT\" vertOffset=\"0\" horzOffset=\"0\"/>",
    "<hp:outMargin left=\"283\" right=\"283\" top=\"283\" bottom=\"283\"/><hp:inMargin left=\"510\" right=\"510\" top=\"141\" bottom=\"141\"/>",
    "<hp:tr><hp:tc name=\"\" header=\"0\" hasMargin=\"0\" protect=\"0\" editable=\"0\" dirty=\"0\" borderFillIDRef=\"2\"><hp:subList id=\"\" textDirection=\"HORIZONTAL\" lineWrap=\"BREAK\" vertAlign=\"CENTER\" linkListIDRef=\"0\" linkListNextIDRef=\"0\" textWidth=\"0\" textHeight=\"0\" hasTextRef=\"0\" hasNumRef=\"0\">",
    "</hp:subList><hp:cellAddr colAddr=\"0\" rowAddr=\"0\"/><hp:cellSpan colSpan=\"1\" rowSpan=\"1\"/><hp:cellSz width=\"14173\" height=\"2800\"/><hp:cellMargin left=\"510\" right=\"510\" top=\"141\" bottom=\"141\"/></hp:tc></hp:tr></hp:tbl>",
    "<hp:pic id=\"2\" zOrder=\"0\" numberingType=\"PICTURE\" textWrap=\"TOP_AND_BOTTOM\" textFlow=\"BOTH_SIDES\" lock=\"0\" dropcapstyle=\"None\" href=\"\" groupLevel=\"0\" instid=\"\" reverse=\"0\">",
    "<hp:offset x=\"0\" y=\"0\"/><hp:orgSz width=\"14173\" height=\"8504\"/><hp:curSz width=\"14173\" height=\"8504\"/><hp:flip horizontal=\"0\" vertical=\"0\"/><hp:rotationInfo angle=\"0\" centerX=\"7086\" centerY=\"4252\" rotateimage=\"1\"/>",
    "<hp:imgRect><hc:pt0 x=\"0\" y=\"0\"/><hc:pt1 x=\"14173\" y=\"0\"/><hc:pt2 x=\"14173\" y=\"8504\"/><hc:pt3 x=\"0\" y=\"8504\"/></hp:imgRect><hp:imgClip left=\"0\" right=\"14173\" top=\"0\" bottom=\"8504\"/><hp:imgDim dimwidth=\"14173\" dimheight=\"8504\"/>",
    "<hc:img binaryItemIDRef=\"BIN0001\" bright=\"0\" contrast=\"0\" effect=\"REAL_PIC\" alpha=\"0\"/></hp:pic>",
    "<hp:equation id=\"3\" zOrder=\"0\" numberingType=\"EQUATION\" textWrap=\"TOP_AND_BOTTOM\" textFlow=\"BOTH_SIDES\" lock=\"0\" version=\"Equation Version 60\" baseLine=\"85\" textColor=\"#000000\" baseUnit=\"1100\" lineMode=\"CHAR\" font=\"HYhwpEQ\"><hp:script>",
    "</hp:script></hp:equation>",
    "<hp:ctrl><hp:fieldBegin id=\"1\" type=\"CLICK_HERE\" name=\"\" editable=\"1\" dirty=\"0\" zorder=\"-1\" fieldid=\"0\"><hp:parameters cnt=\"1\" name=\"\"><hp:stringParam name=\"Command\">clickhere</hp:stringParam></hp:parameters></hp:fieldBegin></hp:ctrl><hp:ctrl><hp:fieldEnd beginIDRef=\"1\" fieldid=\"0\"/></hp:ctrl>",
    // --- Tier 5: Ultra-high-frequency paragraph, run, text, and lineseg patterns (placed at tail!) ---
    "<hp:linesegarray><hp:lineseg textpos=\"0\" vertpos=\"0\" vertsize=\"1000\" textheight=\"1000\" baseline=\"850\" spacing=\"600\" horzpos=\"0\" horzsize=\"42520\" flags=\"393216\"/></hp:linesegarray>",
    "<hp:p id=\"0\" paraPrIDRef=\"0\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"><hp:run charPrIDRef=\"0\"><hp:t></hp:t></hp:run></hp:p>",
    "<hp:p id=\"1\" paraPrIDRef=\"1\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"><hp:run charPrIDRef=\"1\"><hp:t>",
    "<hp:p id=\"2\" paraPrIDRef=\"2\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"><hp:run charPrIDRef=\"0\"><hp:t>",
    "</hp:t></hp:run><hp:run charPrIDRef=\"0\"><hp:t>",
    "</hp:t></hp:run><hp:run charPrIDRef=\"1\"><hp:t>",
    "</hp:t></hp:run></hp:p>\n",
    "  <hp:p id=\"",
    "\" paraPrIDRef=\"0\" styleIDRef=\"0\" pageBreak=\"0\" columnBreak=\"0\" merged=\"0\">\n    <hp:run charPrIDRef=\"0\">\n      <hp:t>",
    "</hp:t>\n    </hp:run>\n  </hp:p>\n",
    "paraPrIDRef=\"",
    "charPrIDRef=\"",
    "styleIDRef=\"",
    "borderFillIDRef=\"",
    "binaryItemIDRef=\"",
    "pageBreak=\"0\" columnBreak=\"0\" merged=\"0\"",
    "<hp:p ",
    "<hp:run ",
    "<hp:t>",
    "</hp:t>",
    "</hp:run>",
    "</hp:p>",
    "</hs:sec>\n",
];

/// Pre-trained LZ4 sliding dictionary for HWPX / OWPML XML compression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HwpxXmlDictionary {
    bytes: Vec<u8>,
    dict_id: u32,
}

impl Default for HwpxXmlDictionary {
    fn default() -> Self {
        Self::build_default()
    }
}

impl HwpxXmlDictionary {
    /// Build the canonical built-in HWPX/OWPML XML pre-warming dictionary (up to 64 KiB).
    ///
    /// High-frequency paragraph/run/text tokens (`<hp:p>`, `<hp:run>`, `<hp:t>`,
    /// `charPrIDRef`, `paraPrIDRef`, `styleIDRef`, `binaryItemIDRef`) are placed at the
    /// tail of the dictionary so LZ4 matches achieve minimal offsets.
    pub fn build_default() -> Self {
        let mut buf = Vec::with_capacity(16 * 1024);
        for seg in HWPX_DICT_SEGMENTS {
            buf.extend_from_slice(seg.as_bytes());
        }
        if buf.len() > LZ4_MAX_DICT_SIZE {
            let start = buf.len() - LZ4_MAX_DICT_SIZE;
            buf.drain(..start);
        }
        let dict_id = xxhash32(&buf, 0x4857_5058); // "HWPX" seed
        Self {
            bytes: buf,
            dict_id,
        }
    }

    /// Wrap arbitrary raw dictionary bytes (trimmed to the last 64 KiB) with a deterministic
    /// xxHash32 `DictID`.
    pub fn from_bytes(raw: &[u8]) -> Self {
        let trimmed = trim_dict_tail(raw).to_vec();
        let dict_id = xxhash32(&trimmed, 0x4857_5058);
        Self {
            bytes: trimmed,
            dict_id,
        }
    }

    /// Deterministically train a custom sliding dictionary from a corpus of sample payloads
    /// by ranking repeated 16-byte to 64-byte substrings (weighted by `frequency * length`)
    /// and packing the highest-value motifs at the tail of the dictionary.
    pub fn train_from_samples(samples: &[&[u8]], max_size: usize) -> Self {
        let cap = max_size.clamp(256, LZ4_MAX_DICT_SIZE);
        let mut counts: BTreeMap<Vec<u8>, usize> = BTreeMap::new();

        for &sample in samples {
            if sample.len() < 8 {
                continue;
            }
            for &window in &[48usize, 32, 20, 12] {
                if sample.len() < window {
                    continue;
                }
                let stride = (window / 4).max(1);
                let mut i = 0usize;
                while i + window <= sample.len() {
                    let slice = &sample[i..i + window];
                    *counts.entry(slice.to_vec()).or_insert(0) += 1;
                    i += stride;
                }
            }
        }

        // Rank motifs by compression savings score `(freq - 1) * len`, tie-breaking lexicographically.
        let mut scored: Vec<(usize, Vec<u8>)> = counts
            .into_iter()
            .filter(|(_, freq)| *freq >= 2)
            .map(|(motif, freq)| ((freq - 1).saturating_mul(motif.len()), motif))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        // Assemble motifs with the highest-scoring motifs placed closest to the tail.
        let mut selected: Vec<Vec<u8>> = Vec::new();
        let mut total = 0usize;
        for (_, motif) in scored {
            if total + motif.len() > cap {
                continue;
            }
            // Skip motifs already contained verbatim inside an already-selected higher-value motif.
            if selected
                .iter()
                .any(|existing| existing.windows(motif.len()).any(|w| w == motif.as_slice()))
            {
                continue;
            }
            total += motif.len();
            selected.push(motif);
            if total >= cap {
                break;
            }
        }

        // Reverse so highest-scored motifs sit at the tail (lowest backward distance in LZ4).
        selected.reverse();
        let mut bytes = Vec::with_capacity(total);
        for motif in selected {
            bytes.extend_from_slice(&motif);
        }

        // If corpus was tiny or had no repeats, fall back to concatenating sample tails.
        if bytes.is_empty() {
            for &sample in samples {
                let remaining = cap.saturating_sub(bytes.len());
                if remaining == 0 {
                    break;
                }
                let take = sample.len().min(remaining);
                bytes.extend_from_slice(&sample[..take]);
            }
        }

        Self::from_bytes(&bytes)
    }

    /// Raw dictionary bytes.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Byte length of the dictionary (`<= 65,536`).
    #[inline]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Returns `true` if the dictionary has zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Deterministic 32-bit LZ4 Frame `DictID`.
    #[inline]
    pub const fn dict_id(&self) -> u32 {
        self.dict_id
    }

    /// Hex-encoded SHA-256 fingerprint of the dictionary bytes.
    pub fn sha256_hex(&self) -> String {
        hex_encode(&sha256_digest(&self.bytes))
    }

    /// Compress `payload` into an LZ4 Frame pre-warmed with this dictionary, stamping `DictID`.
    pub fn compress_frame(
        &self,
        payload: &[u8],
        opts: &Lz4FrameOptions,
    ) -> Result<(Vec<u8>, Lz4EncodeStats)> {
        let mut dict_opts = opts.clone();
        dict_opts.dict_id = Some(self.dict_id);
        lz4_compress_frame_with_dict(payload, &self.bytes, &dict_opts)
    }

    /// Decompress an LZ4 Frame using this dictionary and verifying `DictID` matches.
    pub fn decompress_frame(&self, frame: &[u8]) -> Result<Vec<u8>> {
        lz4_decompress_frame_with_dict(
            frame,
            &self.bytes,
            Some(self.dict_id),
            LZ4_DEFAULT_MAX_DECOMPRESSED_BYTES,
        )
    }
}

/// Comparison metrics quantifying dictionary pre-warming compression gains.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DictCompressionComparison {
    pub raw_bytes: usize,
    pub plain_compressed_bytes: usize,
    pub dict_compressed_bytes: usize,
    pub plain_ratio: f64,
    pub dict_ratio: f64,
    pub space_reduction_percent: f64,
    pub dict_id: u32,
}

/// Compress an HWPX XML payload using the default pre-trained [`HwpxXmlDictionary`].
pub fn compress_hwpx_xml_with_dict(
    xml_bytes: &[u8],
    mode: Lz4CompressionMode,
) -> Result<(Vec<u8>, Lz4EncodeStats)> {
    let dict = HwpxXmlDictionary::build_default();
    let opts = Lz4FrameOptions {
        mode,
        block_independence: false,
        content_checksum: true,
        include_content_size: true,
        dict_id: Some(dict.dict_id()),
        ..Lz4FrameOptions::default()
    };
    dict.compress_frame(xml_bytes, &opts)
}

/// Decompress an HWPX XML LZ4 Frame encoded with the default [`HwpxXmlDictionary`].
pub fn decompress_hwpx_xml_with_dict(frame_bytes: &[u8]) -> Result<Vec<u8>> {
    let dict = HwpxXmlDictionary::build_default();
    dict.decompress_frame(frame_bytes)
}

/// Measure compression size difference between plain LZ4 framing and dictionary-prewarmed LZ4
/// framing on the same `payload`.
pub fn benchmark_dict_gain(
    payload: &[u8],
    dict: &HwpxXmlDictionary,
    mode: Lz4CompressionMode,
) -> Result<DictCompressionComparison> {
    let plain_opts = Lz4FrameOptions {
        mode,
        block_independence: false,
        content_checksum: true,
        include_content_size: true,
        dict_id: None,
        ..Lz4FrameOptions::default()
    };
    let (plain_bytes, _) = lz4_compress_frame(payload, &plain_opts)?;
    let (dict_bytes, _) = dict.compress_frame(payload, &plain_opts)?;

    let raw = payload.len();
    let plain_len = plain_bytes.len();
    let dict_len = dict_bytes.len();
    let plain_ratio = if raw == 0 {
        1.0
    } else {
        plain_len as f64 / raw as f64
    };
    let dict_ratio = if raw == 0 {
        1.0
    } else {
        dict_len as f64 / raw as f64
    };
    let reduction = if plain_len == 0 {
        0.0
    } else {
        ((plain_len as f64 - dict_len as f64) / plain_len as f64) * 100.0
    };

    Ok(DictCompressionComparison {
        raw_bytes: raw,
        plain_compressed_bytes: plain_len,
        dict_compressed_bytes: dict_len,
        plain_ratio,
        dict_ratio,
        space_reduction_percent: reduction,
        dict_id: dict.dict_id(),
    })
}

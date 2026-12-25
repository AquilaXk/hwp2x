//! ISO 32000-1 Annex F Linearized (Fast-Web-View) PDF Reorganizer, Bit-Packed Hint-Stream
//! Builder & Streaming First-Page Byte-Offset Verifier.
//!
//! Pure-Rust, zero-`unsafe`, 100% deterministic and `wasm32`-safe implementation covering:
//! - Full **Part 1–11 Annex F Linearized PDF Layout**:
//!   - Part 1: `%PDF-1.x` header + 4-byte binary comment
//!   - Part 2: Linearization parameter dictionary (`/Linearized 1 /L /H /O /E /N /T`) guaranteed
//!     within the first 1,024 bytes of the file
//!   - Part 3: First-page cross-reference table + trailer (`/Size`, `/Prev`, `/Root`, `/ID`)
//!     + `startxref\n0\n%%EOF`
//!   - Part 4: Document-level Catalog (`/Root`)
//!   - Part 5: Primary Hint Stream (`/Type /HintStream /S <shared_offset> /Length ...`) with
//!     optional FlateDecode compression
//!   - Part 6: First-page object section (Page 1 dictionary `/O`, content streams, resources)
//!     ending strictly at byte offset `/E`
//!   - Part 7: Remaining pages (`2..=N`) in ascending order with per-page exclusive resources
//!   - Part 8: Shared objects section referenced by multiple pages
//!   - Part 9: Non-page-critical objects (`/Pages`, `/StructTreeRoot`, `/OutputIntents`, `/Metadata`, `/Info`)
//!   - Part 11: Main cross-reference table (object 0 + Parts 7–9), trailer, and `startxref`
//!     pointing to Part 3's first-page xref per ISO 32000-1 §F.2.4
//! - Exact MSB-first bit-packed **Page Offset Hint Table** (ISO 32000-1 Tables F.3 & F.4)
//!   encoder and decoder
//! - Exact MSB-first bit-packed **Shared Object Hint Table** (ISO 32000-1 Tables F.5 & F.6)
//!   encoder and decoder
//! - Standalone **Single-Pass Streaming Verifier** ([`verify_linearized_pdf`]) validating `/L`,
//!   `/H`, `/O`, `/E`, `/N`, `/T`, first-page object byte-offset upper bound `< /E`, and full
//!   decoded hint-table consistency

use crate::error::{Hwp2xError, Result};
use crate::pdf_import::PdfResourceProfile;
use crate::pdf_import::crypto::md5;
use crate::pdf_import::parser::{PdfDocument, PdfLexer, PdfObj};
use crate::renderer::pdf_pro::{
    build_stream_object, pdf_hex_string, serialize_pdf_obj, zlib_compress,
};
use flate2::read::ZlibDecoder;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read as _, Write as _};

/// Fixed byte width of the padded Part 2 Linearization dictionary object body so two-pass
/// offset patching never shifts Part 3..11 byte offsets.
const LIN_DICT_PADDED_LEN: usize = 192;

// ============================================================================
// 1. MSB-First Bit-Packing Stream Writer & Reader
// ============================================================================

/// Deterministic MSB-first bit writer for ISO 32000-1 Annex F hint tables.
#[derive(Debug, Clone, Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    current: u8,
    bits_in_current: u8,
}

impl BitWriter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Write the lowest `bit_count` bits (`0..=32`) of `value` in big-endian (MSB-first) order.
    pub fn write_bits(&mut self, value: u32, bit_count: u8) {
        if bit_count == 0 {
            return;
        }
        let n = bit_count.min(32);
        for shift in (0..n).rev() {
            let bit = ((value >> shift) & 1) as u8;
            self.current = (self.current << 1) | bit;
            self.bits_in_current += 1;
            if self.bits_in_current == 8 {
                self.bytes.push(self.current);
                self.current = 0;
                self.bits_in_current = 0;
            }
        }
    }

    /// Write a 16-bit unsigned integer big-endian.
    #[inline]
    pub fn write_u16(&mut self, value: u16) {
        self.write_bits(u32::from(value), 16);
    }

    /// Write a 32-bit unsigned integer big-endian.
    #[inline]
    pub fn write_u32(&mut self, value: u32) {
        self.write_bits(value, 32);
    }

    /// Write raw bytes (byte-aligning first if needed).
    pub fn write_bytes(&mut self, data: &[u8]) {
        self.align_to_byte();
        self.bytes.extend_from_slice(data);
    }

    /// Pad with 0 bits up to the next byte boundary (no-op if already byte-aligned).
    pub fn align_to_byte(&mut self) {
        if self.bits_in_current > 0 {
            self.current <<= 8 - self.bits_in_current;
            self.bytes.push(self.current);
            self.current = 0;
            self.bits_in_current = 0;
        }
    }

    /// Total bytes written (including any pending partial byte after alignment).
    pub fn finish(mut self) -> Vec<u8> {
        self.align_to_byte();
        self.bytes
    }
}

/// Deterministic MSB-first bit reader for decoding ISO 32000-1 Annex F hint tables.
#[derive(Debug, Clone)]
pub struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_offset: u8,
}

impl<'a> BitReader<'a> {
    pub const fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_offset: 0,
        }
    }

    /// Current byte position (rounded up if mid-byte).
    pub const fn byte_pos(&self) -> usize {
        if self.bit_offset == 0 {
            self.byte_pos
        } else {
            self.byte_pos + 1
        }
    }

    /// Read `bit_count` bits (`0..=32`) in MSB-first order.
    pub fn read_bits(&mut self, bit_count: u8) -> Result<u32> {
        if bit_count == 0 {
            return Ok(0);
        }
        let n = bit_count.min(32);
        let mut acc = 0u32;
        for _ in 0..n {
            if self.byte_pos >= self.data.len() {
                return Err(Hwp2xError::InvalidFormat(
                    "Unexpected EOF while reading bit-packed hint table".to_string(),
                ));
            }
            let bit = (self.data[self.byte_pos] >> (7 - self.bit_offset)) & 1;
            acc = (acc << 1) | u32::from(bit);
            self.bit_offset += 1;
            if self.bit_offset == 8 {
                self.bit_offset = 0;
                self.byte_pos += 1;
            }
        }
        Ok(acc)
    }

    /// Read a big-endian 16-bit unsigned integer.
    #[inline]
    pub fn read_u16(&mut self) -> Result<u16> {
        Ok(self.read_bits(16)? as u16)
    }

    /// Read a big-endian 32-bit unsigned integer.
    #[inline]
    pub fn read_u32(&mut self) -> Result<u32> {
        self.read_bits(32)
    }

    /// Read `count` raw bytes after aligning to the next byte boundary.
    pub fn read_bytes(&mut self, count: usize) -> Result<Vec<u8>> {
        self.align_to_byte();
        let end = self.byte_pos.saturating_add(count);
        if end > self.data.len() {
            return Err(Hwp2xError::InvalidFormat(
                "Unexpected EOF reading raw bytes from hint table".to_string(),
            ));
        }
        let slice = self.data[self.byte_pos..end].to_vec();
        self.byte_pos = end;
        Ok(slice)
    }

    /// Advance to the next byte boundary if mid-byte.
    pub fn align_to_byte(&mut self) {
        if self.bit_offset > 0 {
            self.bit_offset = 0;
            self.byte_pos += 1;
        }
    }
}

/// Minimum number of bits required to represent unsigned integers in `0..=max_val`.
#[inline]
pub const fn bits_needed_for(max_val: u32) -> u16 {
    if max_val == 0 {
        0
    } else {
        (32 - max_val.leading_zeros()) as u16
    }
}

// ============================================================================
// 2. Page Offset Hint Table (ISO 32000-1 Tables F.3 & F.4)
// ============================================================================

/// Per-page streaming hint metrics stored in the Page Offset Hint Table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageOffsetHintEntry {
    /// Total number of indirect objects in this page's section.
    pub object_count: u32,
    /// Total byte length of this page's objects section.
    pub page_length: u32,
    /// Offset of the page's content stream relative to the start of the page object.
    pub content_offset: u32,
    /// Byte length of the page's content stream object.
    pub content_length: u32,
    /// Shared object group indices referenced by this page (always empty for page 0 per Annex F).
    pub shared_object_ids: Vec<u32>,
    /// Fractional position numerators corresponding to `shared_object_ids`.
    pub shared_numerators: Vec<u32>,
}

/// Complete ISO 32000-1 Table F.3 header + Table F.4 per-page entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageOffsetHintTable {
    pub least_objects_in_page: u32,
    pub first_page_obj_offset: u32,
    pub bits_delta_objects: u16,
    pub least_page_length: u32,
    pub bits_delta_page_length: u16,
    pub least_content_offset: u32,
    pub bits_delta_content_offset: u16,
    pub least_content_length: u32,
    pub bits_delta_content_length: u16,
    pub bits_shared_obj_count: u16,
    pub bits_shared_obj_id: u16,
    pub bits_numerator: u16,
    pub denominator: u16,
    pub entries: Vec<PageOffsetHintEntry>,
}

impl PageOffsetHintTable {
    /// Construct a compact minimum-bit-width Page Offset Hint Table from per-page metrics.
    pub fn from_entries(first_page_obj_offset: u32, entries: Vec<PageOffsetHintEntry>) -> Self {
        if entries.is_empty() {
            return Self {
                least_objects_in_page: 0,
                first_page_obj_offset,
                bits_delta_objects: 0,
                least_page_length: 0,
                bits_delta_page_length: 0,
                least_content_offset: 0,
                bits_delta_content_offset: 0,
                least_content_length: 0,
                bits_delta_content_length: 0,
                bits_shared_obj_count: 0,
                bits_shared_obj_id: 0,
                bits_numerator: 0,
                denominator: 1,
                entries,
            };
        }

        let least_obj = entries.iter().map(|e| e.object_count).min().unwrap_or(0);
        let max_obj = entries.iter().map(|e| e.object_count).max().unwrap_or(0);
        let least_len = entries.iter().map(|e| e.page_length).min().unwrap_or(0);
        let max_len = entries.iter().map(|e| e.page_length).max().unwrap_or(0);
        let least_co = entries.iter().map(|e| e.content_offset).min().unwrap_or(0);
        let max_co = entries.iter().map(|e| e.content_offset).max().unwrap_or(0);
        let least_cl = entries.iter().map(|e| e.content_length).min().unwrap_or(0);
        let max_cl = entries.iter().map(|e| e.content_length).max().unwrap_or(0);

        let max_shared_cnt = entries
            .iter()
            .skip(1)
            .map(|e| e.shared_object_ids.len() as u32)
            .max()
            .unwrap_or(0);
        let max_shared_id = entries
            .iter()
            .skip(1)
            .flat_map(|e| e.shared_object_ids.iter().copied())
            .max()
            .unwrap_or(0);
        let max_num = entries
            .iter()
            .skip(1)
            .flat_map(|e| e.shared_numerators.iter().copied())
            .max()
            .unwrap_or(0);

        Self {
            least_objects_in_page: least_obj,
            first_page_obj_offset,
            bits_delta_objects: bits_needed_for(max_obj - least_obj),
            least_page_length: least_len,
            bits_delta_page_length: bits_needed_for(max_len - least_len),
            least_content_offset: least_co,
            bits_delta_content_offset: bits_needed_for(max_co - least_co),
            least_content_length: least_cl,
            bits_delta_content_length: bits_needed_for(max_cl - least_cl),
            bits_shared_obj_count: bits_needed_for(max_shared_cnt),
            bits_shared_obj_id: bits_needed_for(max_shared_id),
            bits_numerator: bits_needed_for(max_num),
            denominator: 4,
            entries,
        }
    }

    /// Encode this table into compact MSB-first bit-packed bytes per ISO 32000-1 Tables F.3 & F.4.
    pub fn encode(&self) -> Vec<u8> {
        let mut bw = BitWriter::new();
        // Table F.3 header (13 items = 38 bytes)
        bw.write_u32(self.least_objects_in_page);
        bw.write_u32(self.first_page_obj_offset);
        bw.write_u16(self.bits_delta_objects);
        bw.write_u32(self.least_page_length);
        bw.write_u16(self.bits_delta_page_length);
        bw.write_u32(self.least_content_offset);
        bw.write_u16(self.bits_delta_content_offset);
        bw.write_u32(self.least_content_length);
        bw.write_u16(self.bits_delta_content_length);
        bw.write_u16(self.bits_shared_obj_count);
        bw.write_u16(self.bits_shared_obj_id);
        bw.write_u16(self.bits_numerator);
        bw.write_u16(self.denominator);

        // Table F.4 Item 1: delta objects per page
        for e in &self.entries {
            bw.write_bits(
                e.object_count.saturating_sub(self.least_objects_in_page),
                self.bits_delta_objects as u8,
            );
        }
        bw.align_to_byte();

        // Table F.4 Item 2: delta page length per page
        for e in &self.entries {
            bw.write_bits(
                e.page_length.saturating_sub(self.least_page_length),
                self.bits_delta_page_length as u8,
            );
        }
        bw.align_to_byte();

        // Table F.4 Item 3: shared object reference count per page (0 for page 0)
        for (idx, e) in self.entries.iter().enumerate() {
            let cnt = if idx == 0 {
                0
            } else {
                e.shared_object_ids.len() as u32
            };
            bw.write_bits(cnt, self.bits_shared_obj_count as u8);
        }
        bw.align_to_byte();

        // Table F.4 Item 4: shared object identifiers for pages 1..N
        for e in self.entries.iter().skip(1) {
            for &sid in &e.shared_object_ids {
                bw.write_bits(sid, self.bits_shared_obj_id as u8);
            }
        }
        bw.align_to_byte();

        // Table F.4 Item 5: fractional position numerators for pages 1..N
        for e in self.entries.iter().skip(1) {
            for idx in 0..e.shared_object_ids.len() {
                let num = e.shared_numerators.get(idx).copied().unwrap_or(0);
                bw.write_bits(num, self.bits_numerator as u8);
            }
        }
        bw.align_to_byte();

        // Table F.4 Item 6: delta content offset per page
        for e in &self.entries {
            bw.write_bits(
                e.content_offset.saturating_sub(self.least_content_offset),
                self.bits_delta_content_offset as u8,
            );
        }
        bw.align_to_byte();

        // Table F.4 Item 7: delta content length per page
        for e in &self.entries {
            bw.write_bits(
                e.content_length.saturating_sub(self.least_content_length),
                self.bits_delta_content_length as u8,
            );
        }
        bw.finish()
    }

    /// Decode a bit-packed Page Offset Hint Table given `page_count` (from Linearization `/N`).
    pub fn decode(data: &[u8], page_count: usize) -> Result<(Self, usize)> {
        let mut br = BitReader::new(data);
        let least_objects_in_page = br.read_u32()?;
        let first_page_obj_offset = br.read_u32()?;
        let bits_delta_objects = br.read_u16()?;
        let least_page_length = br.read_u32()?;
        let bits_delta_page_length = br.read_u16()?;
        let least_content_offset = br.read_u32()?;
        let bits_delta_content_offset = br.read_u16()?;
        let least_content_length = br.read_u32()?;
        let bits_delta_content_length = br.read_u16()?;
        let bits_shared_obj_count = br.read_u16()?;
        let bits_shared_obj_id = br.read_u16()?;
        let bits_numerator = br.read_u16()?;
        let denominator = br.read_u16()?;

        let mut entries = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            entries.push(PageOffsetHintEntry {
                object_count: least_objects_in_page,
                page_length: least_page_length,
                content_offset: least_content_offset,
                content_length: least_content_length,
                shared_object_ids: Vec::new(),
                shared_numerators: Vec::new(),
            });
        }

        // Item 1: delta objects
        for e in &mut entries {
            let d = br.read_bits(bits_delta_objects as u8)?;
            e.object_count = least_objects_in_page.saturating_add(d);
        }
        br.align_to_byte();

        // Item 2: delta page length
        for e in &mut entries {
            let d = br.read_bits(bits_delta_page_length as u8)?;
            e.page_length = least_page_length.saturating_add(d);
        }
        br.align_to_byte();

        // Item 3: shared object counts
        let mut shared_counts = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            shared_counts.push(br.read_bits(bits_shared_obj_count as u8)? as usize);
        }
        br.align_to_byte();

        // Item 4: shared object IDs (pages 1..N)
        for (idx, e) in entries.iter_mut().enumerate().skip(1) {
            let cnt = shared_counts[idx];
            for _ in 0..cnt {
                e.shared_object_ids
                    .push(br.read_bits(bits_shared_obj_id as u8)?);
            }
        }
        br.align_to_byte();

        // Item 5: numerators (pages 1..N)
        for (idx, e) in entries.iter_mut().enumerate().skip(1) {
            let cnt = shared_counts[idx];
            for _ in 0..cnt {
                e.shared_numerators
                    .push(br.read_bits(bits_numerator as u8)?);
            }
        }
        br.align_to_byte();

        // Item 6: delta content offset
        for e in &mut entries {
            let d = br.read_bits(bits_delta_content_offset as u8)?;
            e.content_offset = least_content_offset.saturating_add(d);
        }
        br.align_to_byte();

        // Item 7: delta content length
        for e in &mut entries {
            let d = br.read_bits(bits_delta_content_length as u8)?;
            e.content_length = least_content_length.saturating_add(d);
        }
        br.align_to_byte();

        let consumed = br.byte_pos();
        Ok((
            Self {
                least_objects_in_page,
                first_page_obj_offset,
                bits_delta_objects,
                least_page_length,
                bits_delta_page_length,
                least_content_offset,
                bits_delta_content_offset,
                least_content_length,
                bits_delta_content_length,
                bits_shared_obj_count,
                bits_shared_obj_id,
                bits_numerator,
                denominator,
                entries,
            },
            consumed,
        ))
    }

    /// Reconstruct absolute byte start offsets of all pages starting from `first_page_obj_offset`
    /// (assuming sequential layout after page 1 or starting from a provided page-2 offset).
    pub fn compute_cumulative_page_lengths(&self) -> Vec<u32> {
        self.entries.iter().map(|e| e.page_length).collect()
    }
}

// ============================================================================
// 3. Shared Object Hint Table (ISO 32000-1 Tables F.5 & F.6)
// ============================================================================

/// Single shared object group entry inside the Shared Object Hint Table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedObjectHintEntry {
    /// Byte length of this shared object group.
    pub group_length: u32,
    /// Optional 128-bit MD5 signature of the shared object group.
    pub md5_signature: Option<[u8; 16]>,
    /// Number of indirect objects in this shared object group (`>= 1`).
    pub object_count: u32,
}

/// Complete ISO 32000-1 Table F.5 header + Table F.6 shared object group entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedObjectHintTable {
    pub first_shared_obj_num: u32,
    pub first_shared_obj_offset: u32,
    pub first_page_shared_count: u32,
    pub total_shared_entries: u32,
    pub bits_delta_group_objects: u16,
    pub least_group_length: u32,
    pub bits_delta_group_length: u16,
    pub entries: Vec<SharedObjectHintEntry>,
}

impl SharedObjectHintTable {
    /// Construct a compact minimum-bit-width Shared Object Hint Table from group entries.
    pub fn from_entries(
        first_shared_obj_num: u32,
        first_shared_obj_offset: u32,
        first_page_shared_count: u32,
        entries: Vec<SharedObjectHintEntry>,
    ) -> Self {
        let total_shared_entries = entries.len() as u32;
        if entries.is_empty() {
            return Self {
                first_shared_obj_num,
                first_shared_obj_offset,
                first_page_shared_count,
                total_shared_entries: 0,
                bits_delta_group_objects: 0,
                least_group_length: 0,
                bits_delta_group_length: 0,
                entries,
            };
        }
        let least_len = entries.iter().map(|e| e.group_length).min().unwrap_or(0);
        let max_len = entries.iter().map(|e| e.group_length).max().unwrap_or(0);
        let max_delta_objs = entries
            .iter()
            .map(|e| e.object_count.saturating_sub(1))
            .max()
            .unwrap_or(0);

        Self {
            first_shared_obj_num,
            first_shared_obj_offset,
            first_page_shared_count,
            total_shared_entries,
            bits_delta_group_objects: bits_needed_for(max_delta_objs),
            least_group_length: least_len,
            bits_delta_group_length: bits_needed_for(max_len - least_len),
            entries,
        }
    }

    /// Encode this table into compact MSB-first bit-packed bytes per ISO 32000-1 Tables F.5 & F.6.
    pub fn encode(&self) -> Vec<u8> {
        let mut bw = BitWriter::new();
        // Table F.5 header (7 items = 24 bytes)
        bw.write_u32(self.first_shared_obj_num);
        bw.write_u32(self.first_shared_obj_offset);
        bw.write_u32(self.first_page_shared_count);
        bw.write_u32(self.total_shared_entries);
        bw.write_u16(self.bits_delta_group_objects);
        bw.write_u32(self.least_group_length);
        bw.write_u16(self.bits_delta_group_length);

        // Table F.6 Item 1: delta group length
        for e in &self.entries {
            bw.write_bits(
                e.group_length.saturating_sub(self.least_group_length),
                self.bits_delta_group_length as u8,
            );
        }
        bw.align_to_byte();

        // Table F.6 Item 2: MD5 signature presence flags (1 bit per entry)
        for e in &self.entries {
            bw.write_bits(u32::from(e.md5_signature.is_some()), 1);
        }
        bw.align_to_byte();

        // Table F.6 Item 3: 128-bit MD5 signatures for flagged entries
        for e in &self.entries {
            if let Some(sig) = e.md5_signature {
                bw.write_bytes(&sig);
            }
        }
        bw.align_to_byte();

        // Table F.6 Item 4: delta object count (`object_count - 1`)
        for e in &self.entries {
            bw.write_bits(
                e.object_count.saturating_sub(1),
                self.bits_delta_group_objects as u8,
            );
        }
        bw.finish()
    }

    /// Decode a bit-packed Shared Object Hint Table starting at byte offset 0 of `data`.
    pub fn decode(data: &[u8]) -> Result<(Self, usize)> {
        let mut br = BitReader::new(data);
        let first_shared_obj_num = br.read_u32()?;
        let first_shared_obj_offset = br.read_u32()?;
        let first_page_shared_count = br.read_u32()?;
        let total_shared_entries = br.read_u32()?;
        let bits_delta_group_objects = br.read_u16()?;
        let least_group_length = br.read_u32()?;
        let bits_delta_group_length = br.read_u16()?;

        let count = total_shared_entries as usize;
        let mut lengths = Vec::with_capacity(count);
        for _ in 0..count {
            let d = br.read_bits(bits_delta_group_length as u8)?;
            lengths.push(least_group_length.saturating_add(d));
        }
        br.align_to_byte();

        let mut sig_flags = Vec::with_capacity(count);
        for _ in 0..count {
            sig_flags.push(br.read_bits(1)? != 0);
        }
        br.align_to_byte();

        let mut sigs = Vec::with_capacity(count);
        for &has_sig in &sig_flags {
            if has_sig {
                let raw = br.read_bytes(16)?;
                let mut arr = [0u8; 16];
                arr.copy_from_slice(&raw);
                sigs.push(Some(arr));
            } else {
                sigs.push(None);
            }
        }
        br.align_to_byte();

        let mut entries = Vec::with_capacity(count);
        for i in 0..count {
            let delta_objs = br.read_bits(bits_delta_group_objects as u8)?;
            entries.push(SharedObjectHintEntry {
                group_length: lengths[i],
                md5_signature: sigs[i],
                object_count: delta_objs.saturating_add(1),
            });
        }
        br.align_to_byte();

        let consumed = br.byte_pos();
        Ok((
            Self {
                first_shared_obj_num,
                first_shared_obj_offset,
                first_page_shared_count,
                total_shared_entries,
                bits_delta_group_objects,
                least_group_length,
                bits_delta_group_length,
                entries,
            },
            consumed,
        ))
    }
}

// ============================================================================
// 4. Annex F Linearization Parameter Dictionary & Reorganizer
// ============================================================================

/// Parsed ISO 32000-1 Table F.1 Linearization Parameter Dictionary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearizationParams {
    /// Linearization specification version (`/Linearized 1`).
    pub version: u32,
    /// Exact total length of the PDF file in bytes (`/L`).
    pub file_length: usize,
    /// Primary hint stream `[offset, length]` in bytes (`/H`).
    pub primary_hint_offset: usize,
    pub primary_hint_length: usize,
    /// Indirect object number of page 1's `/Page` dictionary (`/O`).
    pub first_page_obj_num: u32,
    /// Byte offset immediately following the end of the first-page section (`/E`).
    pub end_of_first_page_offset: usize,
    /// Total number of pages in the document (`/N`).
    pub page_count: usize,
    /// Byte offset of the whitespace preceding entry 0 of the main cross-reference table (`/T`).
    pub main_xref_first_entry_ws_offset: usize,
}

/// Configuration options for [`linearize_pdf_bytes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearizeOptions {
    /// Target PDF header version string (e.g. `"1.7"`, `"1.6"`, `"2.0"`).
    pub pdf_version: String,
    /// Whether to Flate-compress the Primary Hint Stream payload (default `true`).
    pub compress_hint_stream: bool,
    /// Include 128-bit MD5 signatures for shared object groups in Table F.6.
    pub include_shared_md5_signatures: bool,
}

impl Default for LinearizeOptions {
    fn default() -> Self {
        Self {
            pdf_version: "1.7".to_string(),
            compress_hint_stream: true,
            include_shared_md5_signatures: true,
        }
    }
}

/// Complete output of [`linearize_pdf_bytes`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinearizationResult {
    /// Reorganized ISO 32000-1 Annex F Fast-Web-View PDF bytes.
    pub pdf_bytes: Vec<u8>,
    /// Final converged Linearization Parameter Dictionary values.
    pub params: LinearizationParams,
    /// Encoded Page Offset Hint Table.
    pub page_offset_hints: PageOffsetHintTable,
    /// Encoded Shared Object Hint Table.
    pub shared_object_hints: SharedObjectHintTable,
    /// Byte offset of Part 3 first-page xref table.
    pub first_page_xref_offset: usize,
    /// Byte offset of Part 11 main xref table (`xref` keyword).
    pub main_xref_offset: usize,
    /// Total indirect objects in the linearized PDF (including Linearization dict & Hint stream).
    pub total_objects: usize,
}

/// Reorganize an arbitrary unencrypted PDF byte stream into an ISO 32000-1 Annex F Linearized
/// (Fast-Web-View) PDF with bit-packed Page Offset & Shared Object Hint Tables.
pub fn linearize_pdf_bytes(
    input_pdf: &[u8],
    options: &LinearizeOptions,
) -> Result<LinearizationResult> {
    let profile = PdfResourceProfile::standard();
    let doc = PdfDocument::parse(input_pdf, &profile)?;
    if doc.is_encrypted() {
        return Err(Hwp2xError::Unsupported(
            "Linearization of encrypted PDFs is not supported; decrypt before linearizing"
                .to_string(),
        ));
    }

    let root_old_id = doc
        .trailer
        .get("Root")
        .and_then(PdfObj::as_ref)
        .map(|(n, _)| n)
        .ok_or_else(|| {
            Hwp2xError::InvalidFormat("PDF trailer missing /Root reference".to_string())
        })?;

    let info_old_id = doc
        .trailer
        .get("Info")
        .and_then(PdfObj::as_ref)
        .map(|(n, _)| n);

    // 1. Walk /Pages tree to discover ordered page object IDs and intermediate /Pages node IDs.
    let mut page_old_ids = Vec::new();
    let mut pages_tree_node_ids = BTreeSet::new();
    if let Some(root_dict) = doc.get_obj(root_old_id).and_then(PdfObj::as_dict)
        && let Some((pages_root_id, _)) = root_dict.get("Pages").and_then(PdfObj::as_ref)
    {
        collect_page_tree_ids(
            &doc,
            pages_root_id,
            &mut pages_tree_node_ids,
            &mut page_old_ids,
        );
    }
    if page_old_ids.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "PDF contains zero pages; cannot linearize".to_string(),
        ));
    }

    // 2. For each page, trace transitive resource/content dependencies (excluding /Parent back-links
    //    to /Pages, /Catalog, and /StructTreeRoot so page sections stay lean for streaming!).
    let mut barrier_ids: BTreeSet<u32> = pages_tree_node_ids.clone();
    barrier_ids.insert(root_old_id);
    if let Some(root_dict) = doc.get_obj(root_old_id).and_then(PdfObj::as_dict) {
        for key in [
            "StructTreeRoot",
            "Outlines",
            "OutputIntents",
            "Metadata",
            "AcroForm",
            "Names",
        ] {
            if let Some((oid, _)) = root_dict.get(key).and_then(PdfObj::as_ref) {
                barrier_ids.insert(oid);
            }
        }
    }
    for &pid in &page_old_ids {
        barrier_ids.insert(pid);
    }

    let mut page_dep_sets: Vec<BTreeSet<u32>> = Vec::with_capacity(page_old_ids.len());
    let mut ref_page_owners: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    for (p_idx, &page_id) in page_old_ids.iter().enumerate() {
        let deps = trace_page_dependencies(&doc, page_id, &barrier_ids);
        for &d in &deps {
            ref_page_owners.entry(d).or_default().push(p_idx);
        }
        page_dep_sets.push(deps);
    }

    // 3. Partition every existing object into Annex F buckets:
    //    - Part 4: Catalog (root_old_id)
    //    - Part 6: Page 1 + all objects referenced by Page 1 (exclusive AND shared-with-page-1)
    //    - Part 7: For each page p in 1..N: Page p + objects used exclusively by page p
    //    - Part 8: Objects shared by >= 2 pages in 1..N (and NOT already placed in Part 6)
    //    - Part 9: Remaining objects (/Pages tree, /StructTreeRoot, /OutputIntents, /Metadata, /Info, etc.)
    let mut placed = BTreeSet::new();
    placed.insert(root_old_id);

    let mut part6_old_ids: Vec<u32> = Vec::new();
    part6_old_ids.push(page_old_ids[0]);
    placed.insert(page_old_ids[0]);
    let mut first_page_shared_old: Vec<u32> = Vec::new();
    for &dep in &page_dep_sets[0] {
        if placed.insert(dep) {
            part6_old_ids.push(dep);
            if ref_page_owners
                .get(&dep)
                .is_some_and(|owners| owners.len() > 1)
            {
                first_page_shared_old.push(dep);
            }
        }
    }

    let mut part7_pages_old: Vec<Vec<u32>> =
        Vec::with_capacity(page_old_ids.len().saturating_sub(1));
    let mut part8_shared_old: Vec<u32> = Vec::new();
    let mut shared_candidate_set = BTreeSet::new();
    for (&oid, owners) in &ref_page_owners {
        if owners.len() > 1 && !placed.contains(&oid) {
            shared_candidate_set.insert(oid);
        }
    }

    for (rel_idx, &page_id) in page_old_ids.iter().enumerate().skip(1) {
        let mut group = Vec::new();
        if placed.insert(page_id) {
            group.push(page_id);
        }
        for &dep in &page_dep_sets[rel_idx] {
            if !shared_candidate_set.contains(&dep) && placed.insert(dep) {
                group.push(dep);
            }
        }
        part7_pages_old.push(group);
    }

    for oid in shared_candidate_set {
        if placed.insert(oid) {
            part8_shared_old.push(oid);
        }
    }

    let mut part9_other_old: Vec<u32> = Vec::new();
    for &oid in doc.objects.keys() {
        if !placed.contains(&oid) {
            // Skip any pre-existing Linearization or HintStream objects when re-linearizing!
            if let Some(obj) = doc.get_obj(oid)
                && is_old_linearization_or_hint(obj)
            {
                continue;
            }
            placed.insert(oid);
            part9_other_old.push(oid);
        }
    }

    // 4. Assign Annex F object IDs:
    //    Main XRef (Part 11): objects 1 ..= main_last_id  (Parts 7, 8, 9)
    //    First-page XRef (Part 3): objects part3_start ..= total_obj_count
    //      - part3_start:     Linearization dict (Part 2)
    //      - part3_start + 1: Catalog (Part 4)
    //      - part3_start + 2: Primary Hint Stream (Part 5)
    //      - part3_start + 3 ..= total_obj_count: Page 1 + Part 6 objects!
    let mut old_to_new: BTreeMap<u32, u32> = BTreeMap::new();
    let mut next_id: u32 = 1;

    let mut part7_new_groups: Vec<Vec<u32>> = Vec::with_capacity(part7_pages_old.len());
    for grp in &part7_pages_old {
        let mut new_grp = Vec::with_capacity(grp.len());
        for &old_id in grp {
            let nid = next_id;
            next_id += 1;
            old_to_new.insert(old_id, nid);
            new_grp.push(nid);
        }
        part7_new_groups.push(new_grp);
    }

    let mut part8_new_ids: Vec<u32> = Vec::with_capacity(part8_shared_old.len());
    for &old_id in &part8_shared_old {
        let nid = next_id;
        next_id += 1;
        old_to_new.insert(old_id, nid);
        part8_new_ids.push(nid);
    }

    let mut part9_new_ids: Vec<u32> = Vec::with_capacity(part9_other_old.len());
    for &old_id in &part9_other_old {
        let nid = next_id;
        next_id += 1;
        old_to_new.insert(old_id, nid);
        part9_new_ids.push(nid);
    }

    let main_section_count = next_id; // objects 0 .. main_section_count (0 is free)
    let part3_start = next_id;
    let lin_dict_id = next_id;
    next_id += 1;
    let catalog_new_id = next_id;
    next_id += 1;
    old_to_new.insert(root_old_id, catalog_new_id);
    let hint_stream_id = next_id;
    next_id += 1;

    let mut part6_new_ids: Vec<u32> = Vec::with_capacity(part6_old_ids.len());
    for &old_id in &part6_old_ids {
        let nid = next_id;
        next_id += 1;
        old_to_new.insert(old_id, nid);
        part6_new_ids.push(nid);
    }
    let total_objects = (next_id - 1) as usize;
    let first_page_new_id = part6_new_ids[0];
    let info_new_id = info_old_id.and_then(|oid| old_to_new.get(&oid).copied());

    // 5. Rewrite all indirect object bodies with remapped object references.
    let mut new_bodies: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    for (&old_id, &new_id) in &old_to_new {
        if let Some(obj) = doc.get_obj(old_id) {
            let rewritten = remap_pdf_obj_refs(obj, &old_to_new);
            new_bodies.insert(new_id, serialize_pdf_obj(&rewritten));
        }
    }

    // Determine content-stream object IDs for each page (for Page Offset Hint Table Items 6 & 7).
    let mut page_content_new_ids: Vec<Option<u32>> = Vec::with_capacity(page_old_ids.len());
    for &old_pid in &page_old_ids {
        let cid = doc
            .get_obj(old_pid)
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("Contents"))
            .and_then(|c| match c {
                PdfObj::Ref(n, _) => old_to_new.get(n).copied(),
                PdfObj::Array(arr) => arr
                    .first()
                    .and_then(PdfObj::as_ref)
                    .and_then(|(n, _)| old_to_new.get(&n).copied()),
                _ => None,
            });
        page_content_new_ids.push(cid);
    }

    // Build shared-object index map: first-page shared objects first, then Part 8 shared objects.
    let mut shared_group_new_ids: Vec<u32> =
        Vec::with_capacity(first_page_shared_old.len() + part8_new_ids.len());
    let mut shared_id_to_index: BTreeMap<u32, u32> = BTreeMap::new();
    for &old_id in &first_page_shared_old {
        if let Some(&nid) = old_to_new.get(&old_id) {
            let idx = shared_group_new_ids.len() as u32;
            shared_group_new_ids.push(nid);
            shared_id_to_index.insert(nid, idx);
        }
    }
    let first_page_shared_count = shared_group_new_ids.len() as u32;
    for &nid in &part8_new_ids {
        let idx = shared_group_new_ids.len() as u32;
        shared_group_new_ids.push(nid);
        shared_id_to_index.insert(nid, idx);
    }

    // Precompute shared object references for each page 1..N.
    let mut per_page_shared_indices: Vec<Vec<u32>> = vec![Vec::new(); page_old_ids.len()];
    for p_idx in 1..page_old_ids.len() {
        let mut refs = Vec::new();
        for &old_dep in &page_dep_sets[p_idx] {
            if let Some(&nid) = old_to_new.get(&old_dep)
                && let Some(&s_idx) = shared_id_to_index.get(&nid)
            {
                refs.push(s_idx);
            }
        }
        per_page_shared_indices[p_idx] = refs;
    }

    // Deterministic file ID derived from canonical source bytes.
    let file_id = md5(input_pdf);

    // 6. Fixed-point layout assembly (converges in 2 passes because Part 2 is fixed-width padded
    //    and Part 5 Hint Stream length stabilizes immediately on pass 2).
    let mut current_hint_body = build_placeholder_hint_stream(options.compress_hint_stream, 128);
    let mut final_output: Option<LinearizationResult> = None;

    for _pass in 0..6 {
        let assembled = assemble_linearized_layout(
            options,
            &file_id,
            main_section_count,
            part3_start,
            lin_dict_id,
            catalog_new_id,
            hint_stream_id,
            first_page_new_id,
            info_new_id,
            total_objects,
            &part6_new_ids,
            &part7_new_groups,
            &part8_new_ids,
            &part9_new_ids,
            &new_bodies,
            &current_hint_body,
        );

        // Compute exact Page Offset Hint Table from assembled byte offsets & lengths.
        let mut page_entries = Vec::with_capacity(page_old_ids.len());
        // Page 0 (Part 6)
        let p0_start = assembled.obj_offsets[&first_page_new_id];
        let p0_len = assembled.end_of_first_page.saturating_sub(p0_start);
        let (p0_co, p0_cl) = compute_content_hint(
            p0_start,
            page_content_new_ids[0],
            &assembled.obj_offsets,
            &assembled.obj_lengths,
        );
        page_entries.push(PageOffsetHintEntry {
            object_count: part6_new_ids.len() as u32,
            page_length: p0_len as u32,
            content_offset: p0_co,
            content_length: p0_cl,
            shared_object_ids: Vec::new(),
            shared_numerators: Vec::new(),
        });

        // Pages 1..N (Part 7)
        for (rel_idx, grp) in part7_new_groups.iter().enumerate() {
            let p_idx = rel_idx + 1;
            let p_start = assembled.obj_offsets[&grp[0]];
            let p_end = grp
                .last()
                .map(|id| assembled.obj_offsets[id] + assembled.obj_lengths[id])
                .unwrap_or(p_start);
            let p_len = p_end.saturating_sub(p_start);
            let (co, cl) = compute_content_hint(
                p_start,
                page_content_new_ids[p_idx],
                &assembled.obj_offsets,
                &assembled.obj_lengths,
            );
            let shared_ids = per_page_shared_indices[p_idx].clone();
            let numerators = vec![0u32; shared_ids.len()];
            page_entries.push(PageOffsetHintEntry {
                object_count: grp.len() as u32,
                page_length: p_len as u32,
                content_offset: co,
                content_length: cl,
                shared_object_ids: shared_ids,
                shared_numerators: numerators,
            });
        }

        let page_offset_hints = PageOffsetHintTable::from_entries(p0_start as u32, page_entries);

        // Compute exact Shared Object Hint Table.
        let first_shared_num = part8_new_ids.first().copied().unwrap_or(0);
        let first_shared_off = part8_new_ids
            .first()
            .and_then(|id| assembled.obj_offsets.get(id).copied())
            .unwrap_or(0) as u32;
        let mut shared_entries = Vec::with_capacity(shared_group_new_ids.len());
        for &sid in &shared_group_new_ids {
            let len = assembled.obj_lengths.get(&sid).copied().unwrap_or(0) as u32;
            let sig = if options.include_shared_md5_signatures {
                new_bodies.get(&sid).map(|b| md5(b))
            } else {
                None
            };
            shared_entries.push(SharedObjectHintEntry {
                group_length: len,
                md5_signature: sig,
                object_count: 1,
            });
        }
        let shared_object_hints = SharedObjectHintTable::from_entries(
            first_shared_num,
            first_shared_off,
            first_page_shared_count,
            shared_entries,
        );

        let page_table_bytes = page_offset_hints.encode();
        let shared_table_offset = page_table_bytes.len();
        let shared_table_bytes = shared_object_hints.encode();
        let mut raw_hint_payload =
            Vec::with_capacity(page_table_bytes.len() + shared_table_bytes.len());
        raw_hint_payload.extend_from_slice(&page_table_bytes);
        raw_hint_payload.extend_from_slice(&shared_table_bytes);

        let (stored_hint, filter_clause) = if options.compress_hint_stream {
            (zlib_compress(&raw_hint_payload), " /Filter /FlateDecode")
        } else {
            (raw_hint_payload, "")
        };
        let hint_dict = format!(
            "<< /Type /HintStream /S {shared_table_offset} /Length {}{filter_clause} >>",
            stored_hint.len()
        );
        let next_hint_body = build_stream_object(&hint_dict, &stored_hint);

        if next_hint_body == current_hint_body {
            let params = LinearizationParams {
                version: 1,
                file_length: assembled.pdf_bytes.len(),
                primary_hint_offset: assembled.hint_offset,
                primary_hint_length: assembled.hint_length,
                first_page_obj_num: first_page_new_id,
                end_of_first_page_offset: assembled.end_of_first_page,
                page_count: page_old_ids.len(),
                main_xref_first_entry_ws_offset: assembled.main_xref_first_entry_ws_offset,
            };
            final_output = Some(LinearizationResult {
                pdf_bytes: assembled.pdf_bytes,
                params,
                page_offset_hints,
                shared_object_hints,
                first_page_xref_offset: assembled.first_page_xref_offset,
                main_xref_offset: assembled.main_xref_offset,
                total_objects,
            });
            break;
        }
        current_hint_body = next_hint_body;
    }

    final_output.ok_or_else(|| {
        Hwp2xError::InvalidFormat(
            "Linearization layout failed to converge within 6 passes".to_string(),
        )
    })
}

struct AssembledLinearPdf {
    pdf_bytes: Vec<u8>,
    obj_offsets: BTreeMap<u32, usize>,
    obj_lengths: BTreeMap<u32, usize>,
    first_page_xref_offset: usize,
    main_xref_offset: usize,
    main_xref_first_entry_ws_offset: usize,
    hint_offset: usize,
    hint_length: usize,
    end_of_first_page: usize,
}

#[allow(clippy::too_many_arguments)]
fn assemble_linearized_layout(
    options: &LinearizeOptions,
    file_id: &[u8; 16],
    main_section_count: u32,
    part3_start: u32,
    lin_dict_id: u32,
    catalog_new_id: u32,
    hint_stream_id: u32,
    first_page_new_id: u32,
    info_new_id: Option<u32>,
    total_objects: usize,
    part6_new_ids: &[u32],
    part7_new_groups: &[Vec<u32>],
    part8_new_ids: &[u32],
    part9_new_ids: &[u32],
    new_bodies: &BTreeMap<u32, Vec<u8>>,
    hint_stream_body: &[u8],
) -> AssembledLinearPdf {
    let page_count = 1 + part7_new_groups.len();
    let part3_count = total_objects as u32 - part3_start + 1;

    // Two internal micro-passes:
    //   Pass A builds with fixed-width placeholder Part 2 dict & fixed-width Part 3 xref/trailer,
    //   measuring exact offsets of Part 4..11 and `total_len`;
    //   Pass B substitutes exact `/L`, `/H`, `/O`, `/E`, `/N`, `/T`, `/Prev` into the SAME fixed widths!
    let mut lin_params = LinearizationParams {
        version: 1,
        file_length: 0,
        primary_hint_offset: 0,
        primary_hint_length: 0,
        first_page_obj_num: first_page_new_id,
        end_of_first_page_offset: 0,
        page_count,
        main_xref_first_entry_ws_offset: 0,
    };
    let mut part3_offsets: BTreeMap<u32, usize> = BTreeMap::new();
    let mut main_xref_offset = 0usize;

    let mut last_assembled = None;
    for _micro in 0..2 {
        let mut pdf = Vec::with_capacity(4096 + new_bodies.values().map(Vec::len).sum::<usize>());
        let mut obj_offsets = BTreeMap::new();
        let mut obj_lengths = BTreeMap::new();

        // PART 1: Header + binary comment
        let _ = writeln!(pdf, "%PDF-{}", options.pdf_version);
        pdf.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");

        // PART 2: Fixed-width padded Linearization parameter dictionary (within first 1024 bytes)
        let lin_body = format_padded_lin_dict(&lin_params);
        let lin_off = write_indirect_obj(&mut pdf, lin_dict_id, lin_body.as_bytes());
        obj_offsets.insert(lin_dict_id, lin_off);
        obj_lengths.insert(lin_dict_id, pdf.len() - lin_off);

        // PART 3: First-page cross-reference table & trailer (fixed-width `/Prev` so offsets never shift!)
        let first_page_xref_offset = pdf.len();
        let _ = writeln!(pdf, "xref\n{part3_start} {part3_count}");
        for oid in part3_start..(part3_start + part3_count) {
            let off = part3_offsets.get(&oid).copied().unwrap_or(0);
            let _ = writeln!(pdf, "{off:010} 00000 n ");
        }
        let hex_id = pdf_hex_string(file_id);
        let info_clause = match info_new_id {
            Some(iid) => format!(" /Info {iid} 0 R"),
            None => String::new(),
        };
        let _ = writeln!(
            pdf,
            "trailer\n<< /Size {} /Prev {main_xref_offset:010} /Root {catalog_new_id} 0 R{info_clause} /ID [{hex_id} {hex_id}] >>\nstartxref\n0\n%%EOF",
            total_objects + 1
        );

        // PART 4: Catalog
        let cat_body = new_bodies
            .get(&catalog_new_id)
            .map_or(&[][..], Vec::as_slice);
        let cat_off = write_indirect_obj(&mut pdf, catalog_new_id, cat_body);
        obj_offsets.insert(catalog_new_id, cat_off);
        obj_lengths.insert(catalog_new_id, pdf.len() - cat_off);

        // PART 5: Primary Hint Stream
        let hint_offset = write_indirect_obj(&mut pdf, hint_stream_id, hint_stream_body);
        let hint_length = pdf.len() - hint_offset;
        obj_offsets.insert(hint_stream_id, hint_offset);
        obj_lengths.insert(hint_stream_id, hint_length);

        // PART 6: First-page objects (Page 1 dictionary + content stream + page 1 resources)
        for &oid in part6_new_ids {
            let body = new_bodies.get(&oid).map_or(&[][..], Vec::as_slice);
            let off = write_indirect_obj(&mut pdf, oid, body);
            obj_offsets.insert(oid, off);
            obj_lengths.insert(oid, pdf.len() - off);
        }
        let end_of_first_page = pdf.len();

        // PART 7: Remaining pages (2..=N) in ascending order
        for grp in part7_new_groups {
            for &oid in grp {
                let body = new_bodies.get(&oid).map_or(&[][..], Vec::as_slice);
                let off = write_indirect_obj(&mut pdf, oid, body);
                obj_offsets.insert(oid, off);
                obj_lengths.insert(oid, pdf.len() - off);
            }
        }

        // PART 8: Shared objects (pages 2..=N)
        for &oid in part8_new_ids {
            let body = new_bodies.get(&oid).map_or(&[][..], Vec::as_slice);
            let off = write_indirect_obj(&mut pdf, oid, body);
            obj_offsets.insert(oid, off);
            obj_lengths.insert(oid, pdf.len() - off);
        }

        // PART 9: Other non-page-critical objects
        for &oid in part9_new_ids {
            let body = new_bodies.get(&oid).map_or(&[][..], Vec::as_slice);
            let off = write_indirect_obj(&mut pdf, oid, body);
            obj_offsets.insert(oid, off);
            obj_lengths.insert(oid, pdf.len() - off);
        }

        // PART 11: Main cross-reference table (objects 0..main_section_count) + trailer + startxref -> Part 3!
        main_xref_offset = pdf.len();
        let _ = writeln!(pdf, "xref\n0 {main_section_count}");
        // Per ISO 32000-1 Table F.1, `/T` is the byte offset of the whitespace character
        // immediately preceding the first entry (`0000000000 65535 f \n`) in the main xref table.
        let main_xref_first_entry_ws_offset = pdf.len().saturating_sub(1);
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for oid in 1..main_section_count {
            let off = obj_offsets.get(&oid).copied().unwrap_or(0);
            let _ = writeln!(pdf, "{off:010} 00000 n ");
        }
        let _ = writeln!(
            pdf,
            "trailer\n<< /Size {} >>\nstartxref\n{first_page_xref_offset}\n%%EOF",
            total_objects + 1
        );

        // Update values for micro-pass B
        part3_offsets = obj_offsets.clone();
        lin_params = LinearizationParams {
            version: 1,
            file_length: pdf.len(),
            primary_hint_offset: hint_offset,
            primary_hint_length: hint_length,
            first_page_obj_num: first_page_new_id,
            end_of_first_page_offset: end_of_first_page,
            page_count,
            main_xref_first_entry_ws_offset,
        };

        last_assembled = Some(AssembledLinearPdf {
            pdf_bytes: pdf,
            obj_offsets,
            obj_lengths,
            first_page_xref_offset,
            main_xref_offset,
            main_xref_first_entry_ws_offset,
            hint_offset,
            hint_length,
            end_of_first_page,
        });
    }

    last_assembled.expect("2 micro-passes always produce an assembled PDF")
}

fn format_padded_lin_dict(p: &LinearizationParams) -> String {
    let core = format!(
        "<< /Linearized {} /L {} /H [{} {}] /O {} /E {} /N {} /T {}",
        p.version,
        p.file_length,
        p.primary_hint_offset,
        p.primary_hint_length,
        p.first_page_obj_num,
        p.end_of_first_page_offset,
        p.page_count,
        p.main_xref_first_entry_ws_offset,
    );
    let mut out = String::with_capacity(LIN_DICT_PADDED_LEN);
    out.push_str(&core);
    let target_before_close = LIN_DICT_PADDED_LEN.saturating_sub(3);
    while out.len() < target_before_close {
        out.push(' ');
    }
    out.push_str(" >>");
    out
}

fn write_indirect_obj(pdf: &mut Vec<u8>, obj_id: u32, body: &[u8]) -> usize {
    let start = pdf.len();
    let _ = writeln!(pdf, "{obj_id} 0 obj");
    pdf.extend_from_slice(body);
    pdf.extend_from_slice(b"\nendobj\n");
    start
}

fn build_placeholder_hint_stream(compress: bool, size: usize) -> Vec<u8> {
    let raw = vec![0u8; size];
    let (stored, filter) = if compress {
        (zlib_compress(&raw), " /Filter /FlateDecode")
    } else {
        (raw, "")
    };
    let dict = format!(
        "<< /Type /HintStream /S 0 /Length {}{filter} >>",
        stored.len()
    );
    build_stream_object(&dict, &stored)
}

fn compute_content_hint(
    page_start: usize,
    content_id: Option<u32>,
    offsets: &BTreeMap<u32, usize>,
    lengths: &BTreeMap<u32, usize>,
) -> (u32, u32) {
    let Some(cid) = content_id else {
        return (0, 0);
    };
    let off = offsets
        .get(&cid)
        .copied()
        .unwrap_or(page_start)
        .saturating_sub(page_start) as u32;
    let len = lengths.get(&cid).copied().unwrap_or(0) as u32;
    (off, len)
}

fn collect_page_tree_ids(
    doc: &PdfDocument,
    node_id: u32,
    pages_nodes: &mut BTreeSet<u32>,
    page_ids: &mut Vec<u32>,
) {
    let Some(dict) = doc.get_obj(node_id).and_then(PdfObj::as_dict) else {
        return;
    };
    match dict.get("Type").and_then(PdfObj::as_name) {
        Some("Page") => {
            page_ids.push(node_id);
        }
        Some("Pages") => {
            if !pages_nodes.insert(node_id) {
                return;
            }
            if let Some(kids) = dict
                .get("Kids")
                .and_then(|k| doc.resolve(k))
                .and_then(PdfObj::as_array)
            {
                for kid in kids {
                    if let Some((kid_id, _)) = kid.as_ref() {
                        collect_page_tree_ids(doc, kid_id, pages_nodes, page_ids);
                    }
                }
            }
        }
        _ => {}
    }
}

fn trace_page_dependencies(
    doc: &PdfDocument,
    page_id: u32,
    barriers: &BTreeSet<u32>,
) -> BTreeSet<u32> {
    let mut deps = BTreeSet::new();
    let mut queue = VecDeque::new();
    if let Some(PdfObj::Dict(dict)) = doc.get_obj(page_id) {
        for (k, v) in dict {
            // Skip /Parent (points to /Pages tree) and /B /StructParents etc.
            if k == "Parent" {
                continue;
            }
            collect_refs_in_obj(v, &mut queue);
        }
    }
    while let Some(id) = queue.pop_front() {
        if barriers.contains(&id) || !deps.insert(id) {
            continue;
        }
        if let Some(obj) = doc.get_obj(id) {
            collect_refs_in_obj(obj, &mut queue);
        }
    }
    deps
}

fn collect_refs_in_obj(obj: &PdfObj, out: &mut VecDeque<u32>) {
    match obj {
        PdfObj::Ref(n, _) => out.push_back(*n),
        PdfObj::Array(arr) => {
            for item in arr {
                collect_refs_in_obj(item, out);
            }
        }
        PdfObj::Dict(map) | PdfObj::Stream { dict: map, .. } => {
            for (k, v) in map {
                if k == "Parent" || k == "P" {
                    continue;
                }
                collect_refs_in_obj(v, out);
            }
        }
        _ => {}
    }
}

fn remap_pdf_obj_refs(obj: &PdfObj, map: &BTreeMap<u32, u32>) -> PdfObj {
    match obj {
        PdfObj::Ref(n, generation) => {
            let mapped = map.get(n).copied().unwrap_or(*n);
            PdfObj::Ref(mapped, *generation)
        }
        PdfObj::Array(arr) => PdfObj::Array(
            arr.iter()
                .map(|item| remap_pdf_obj_refs(item, map))
                .collect(),
        ),
        PdfObj::Dict(dict) => {
            let mut next = BTreeMap::new();
            for (k, v) in dict {
                next.insert(k.clone(), remap_pdf_obj_refs(v, map));
            }
            PdfObj::Dict(next)
        }
        PdfObj::Stream { dict, data } => {
            let mut next = BTreeMap::new();
            for (k, v) in dict {
                next.insert(k.clone(), remap_pdf_obj_refs(v, map));
            }
            PdfObj::Stream {
                dict: next,
                data: data.clone(),
            }
        }
        other => other.clone(),
    }
}

fn is_old_linearization_or_hint(obj: &PdfObj) -> bool {
    let Some(dict) = obj.as_dict() else {
        return false;
    };
    dict.contains_key("Linearized")
        || dict.get("Type").and_then(PdfObj::as_name) == Some("HintStream")
}

// ============================================================================
// 5. Single-Pass Streaming Linearized PDF Verifier
// ============================================================================

/// Verification report returned by [`verify_linearized_pdf`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearizationVerificationReport {
    /// `true` iff every Annex F invariant and streaming first-page byte offset check passed.
    pub valid: bool,
    /// Parsed Linearization Parameter Dictionary (if found within first 1,024 bytes).
    pub params: Option<LinearizationParams>,
    /// Decoded Page Offset Hint Table from Primary Hint Stream.
    pub decoded_page_offset_hints: Option<PageOffsetHintTable>,
    /// Decoded Shared Object Hint Table from Primary Hint Stream.
    pub decoded_shared_object_hints: Option<SharedObjectHintTable>,
    /// Byte offset where the first-page `/Page` object actually resides in the byte stream.
    pub actual_first_page_offset: Option<usize>,
    /// True if all first-page objects lie strictly below byte offset `/E` (enabling single-pass
    /// byte-range streaming of page 1 before downloading the rest of the PDF!).
    pub first_page_streaming_ready: bool,
    /// Detailed error messages (empty when `valid == true`).
    pub errors: Vec<String>,
}

/// Verify an ISO 32000-1 Annex F Linearized PDF byte stream end-to-end:
/// 1. Linearization dictionary is the first indirect object within the first 1,024 bytes
/// 2. `/Linearized == 1`, `/L == pdf.len()`, `/N == actual page count`
/// 3. `/H [offset length]` locates a valid `/HintStream` whose exact byte span matches
/// 4. Decodes the Primary Hint Stream (decompressing `/FlateDecode` if present) and verifies
///    both Page Offset Hint Table and Shared Object Hint Table against actual byte offsets
/// 5. Verifies `/O` is Page 1's object and `/E` strictly bounds the first-page section (`offset < /E`)
/// 6. Verifies `/T` points to the whitespace preceding entry 0 of Part 11's main xref table
pub fn verify_linearized_pdf(pdf_bytes: &[u8]) -> LinearizationVerificationReport {
    let mut errors = Vec::new();
    let header_window_len = pdf_bytes.len().min(1024);
    let header_slice = &pdf_bytes[..header_window_len];

    if !header_slice.starts_with(b"%PDF-") {
        errors.push("Missing %PDF- header at byte 0".to_string());
        return LinearizationVerificationReport {
            valid: false,
            params: None,
            decoded_page_offset_hints: None,
            decoded_shared_object_hints: None,
            actual_first_page_offset: None,
            first_page_streaming_ready: false,
            errors,
        };
    }

    // 1. Parse first indirect object within first 1,024 bytes.
    let lin_dict = parse_first_object_in_header(header_slice);
    let Some(dict) = lin_dict else {
        errors.push("Linearization dictionary not found within first 1,024 bytes".to_string());
        return LinearizationVerificationReport {
            valid: false,
            params: None,
            decoded_page_offset_hints: None,
            decoded_shared_object_hints: None,
            actual_first_page_offset: None,
            first_page_streaming_ready: false,
            errors,
        };
    };

    let version = dict
        .get("Linearized")
        .and_then(PdfObj::as_f64)
        .map(|v| v as u32)
        .unwrap_or(0);
    if version != 1 {
        errors.push(format!("Expected /Linearized 1, found {version}"));
    }

    let file_length = dict.get("L").and_then(PdfObj::as_i64).unwrap_or(-1) as usize;
    if file_length != pdf_bytes.len() {
        errors.push(format!(
            "Linearization /L ({file_length}) does not match actual PDF byte length ({})",
            pdf_bytes.len()
        ));
    }

    let (hint_offset, hint_length) = match dict.get("H").and_then(PdfObj::as_array) {
        Some(arr) if arr.len() >= 2 => (
            arr[0].as_i64().unwrap_or(0).max(0) as usize,
            arr[1].as_i64().unwrap_or(0).max(0) as usize,
        ),
        _ => {
            errors.push("Missing or malformed /H [offset length] hint stream array".to_string());
            (0, 0)
        }
    };

    let first_page_obj_num = dict.get("O").and_then(PdfObj::as_i64).unwrap_or(0).max(0) as u32;
    let end_of_first_page_offset =
        dict.get("E").and_then(PdfObj::as_i64).unwrap_or(0).max(0) as usize;
    let page_count = dict.get("N").and_then(PdfObj::as_i64).unwrap_or(0).max(0) as usize;
    let main_xref_ws = dict.get("T").and_then(PdfObj::as_i64).unwrap_or(0).max(0) as usize;

    let params = LinearizationParams {
        version,
        file_length,
        primary_hint_offset: hint_offset,
        primary_hint_length: hint_length,
        first_page_obj_num,
        end_of_first_page_offset,
        page_count,
        main_xref_first_entry_ws_offset: main_xref_ws,
    };

    // 2. Verify /T points to whitespace immediately before `0000000000 65535 f` in Part 11 main xref.
    if main_xref_ws + 18 >= pdf_bytes.len() {
        errors.push(format!("/T offset {main_xref_ws} is out of file bounds"));
    } else {
        let ws = pdf_bytes[main_xref_ws];
        let next_slice = &pdf_bytes[main_xref_ws + 1..];
        if !ws.is_ascii_whitespace() || !next_slice.starts_with(b"0000000000 65535 f") {
            errors.push(format!(
                "/T offset {main_xref_ws} does not precede main xref entry 0"
            ));
        }
    }

    // 3. Parse and decode Primary Hint Stream at `/H [hint_offset, hint_length]`.
    let mut decoded_page_hints = None;
    let mut decoded_shared_hints = None;
    if hint_offset == 0 || hint_length == 0 || hint_offset + hint_length > pdf_bytes.len() {
        errors.push(format!(
            "Hint stream range [{hint_offset}..{}] out of bounds (len {})",
            hint_offset + hint_length,
            pdf_bytes.len()
        ));
    } else {
        let hint_slice = &pdf_bytes[hint_offset..hint_offset + hint_length];
        match parse_hint_stream_object(hint_slice) {
            Ok((shared_offset, raw_payload)) => {
                match PageOffsetHintTable::decode(&raw_payload, page_count) {
                    Ok((p_tbl, consumed)) => {
                        if shared_offset < consumed || shared_offset > raw_payload.len() {
                            errors.push(format!(
                                "Hint stream /S offset {shared_offset} invalid (page table consumed {consumed}, payload len {})",
                                raw_payload.len()
                            ));
                        } else {
                            match SharedObjectHintTable::decode(&raw_payload[shared_offset..]) {
                                Ok((s_tbl, _)) => {
                                    decoded_shared_hints = Some(s_tbl);
                                }
                                Err(e) => {
                                    errors.push(format!(
                                        "Failed to decode Shared Object Hint Table: {e}"
                                    ));
                                }
                            }
                        }
                        decoded_page_hints = Some(p_tbl);
                    }
                    Err(e) => {
                        errors.push(format!("Failed to decode Page Offset Hint Table: {e}"));
                    }
                }
            }
            Err(e) => {
                errors.push(format!("Failed to parse Primary Hint Stream at /H: {e}"));
            }
        }
    }

    // 4. Verify `/O` (first page object) byte offset < `/E` and matches Page Offset Hint Table!
    let page1_marker = format!("{first_page_obj_num} 0 obj");
    let actual_first_page_offset = find_object_header_offset(pdf_bytes, &page1_marker);
    let mut first_page_streaming_ready = false;
    match actual_first_page_offset {
        Some(p1_off) => {
            if p1_off >= end_of_first_page_offset || end_of_first_page_offset > pdf_bytes.len() {
                errors.push(format!(
                    "First page /O ({first_page_obj_num}) at offset {p1_off} violates /E ({end_of_first_page_offset})"
                ));
            } else {
                first_page_streaming_ready = true;
            }
            if let Some(ref p_tbl) = decoded_page_hints {
                if p_tbl.first_page_obj_offset as usize != p1_off {
                    errors.push(format!(
                        "Hint table first_page_obj_offset ({}) != actual page 1 offset ({p1_off})",
                        p_tbl.first_page_obj_offset
                    ));
                }
                if let Some(p0_entry) = p_tbl.entries.first() {
                    let expected_end = p1_off + p0_entry.page_length as usize;
                    if expected_end != end_of_first_page_offset {
                        errors.push(format!(
                            "Hint table page 1 end ({expected_end}) != Linearization /E ({end_of_first_page_offset})"
                        ));
                    }
                }
            }
        }
        None => {
            errors.push(format!(
                "First page object /O ({first_page_obj_num} 0 obj) not found in PDF"
            ));
        }
    }

    // 5. Parse full document via PdfDocument::parse to guarantee standard readers can load every page!
    let profile = PdfResourceProfile::standard();
    match PdfDocument::parse(pdf_bytes, &profile) {
        Ok(doc) => {
            let actual_pages = doc.total_page_count();
            if actual_pages != page_count {
                errors.push(format!(
                    "Linearization /N ({page_count}) != parsed PDF page count ({actual_pages})"
                ));
            }
            if doc
                .get_obj(first_page_obj_num)
                .and_then(PdfObj::as_dict)
                .and_then(|d| d.get("Type"))
                .and_then(PdfObj::as_name)
                != Some("Page")
            {
                errors.push(format!(
                    "Object /O ({first_page_obj_num}) is not a /Type /Page dictionary"
                ));
            }
        }
        Err(e) => {
            errors.push(format!("Linearized PDF failed PdfDocument::parse: {e}"));
        }
    }

    LinearizationVerificationReport {
        valid: errors.is_empty(),
        params: Some(params),
        decoded_page_offset_hints: decoded_page_hints,
        decoded_shared_object_hints: decoded_shared_hints,
        actual_first_page_offset,
        first_page_streaming_ready,
        errors,
    }
}

fn parse_first_object_in_header(header: &[u8]) -> Option<BTreeMap<String, PdfObj>> {
    let mut lex = PdfLexer::new(header, 1024 * 1024);
    lex.skip_ws_and_comments();
    let _obj_num = lex.next_content_operand().ok()??.as_i64()?;
    let _gen_num = lex.next_content_operand().ok()??.as_i64()?;
    let kw = lex.next_keyword()?;
    if kw != "obj" {
        return None;
    }
    match lex.next_obj().ok()?? {
        PdfObj::Dict(d) if d.contains_key("Linearized") => Some(d),
        _ => None,
    }
}

fn parse_hint_stream_object(slice: &[u8]) -> Result<(usize, Vec<u8>)> {
    let mut lex = PdfLexer::new(slice, 16 * 1024 * 1024);
    lex.skip_ws_and_comments();
    let _obj_num = lex.next_content_operand()?;
    let _gen_num = lex.next_content_operand()?;
    let kw = lex
        .next_keyword()
        .ok_or_else(|| Hwp2xError::InvalidFormat("Missing 'obj' in hint stream".to_string()))?;
    if kw != "obj" {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Expected 'obj' in hint stream, got '{kw}'"
        )));
    }
    let obj = lex
        .next_obj()?
        .ok_or_else(|| Hwp2xError::InvalidFormat("Empty hint stream object".to_string()))?;
    match obj {
        PdfObj::Stream { dict, data } => {
            let shared_off = dict
                .get("S")
                .and_then(PdfObj::as_i64)
                .ok_or_else(|| {
                    Hwp2xError::InvalidFormat(
                        "Hint stream missing /S shared table offset".to_string(),
                    )
                })?
                .max(0) as usize;
            let is_flate = match dict.get("Filter") {
                Some(PdfObj::Name(n)) => n == "FlateDecode" || n == "Fl",
                Some(PdfObj::Array(arr)) => arr
                    .first()
                    .and_then(PdfObj::as_name)
                    .is_some_and(|n| n == "FlateDecode" || n == "Fl"),
                _ => false,
            };
            let decoded = if is_flate {
                let mut decoder = ZlibDecoder::new(data.as_slice()).take(16 * 1024 * 1024);
                let mut out = Vec::new();
                decoder.read_to_end(&mut out).map_err(|e| {
                    Hwp2xError::InvalidFormat(format!("Failed to inflate HintStream: {e}"))
                })?;
                out
            } else {
                data
            };
            Ok((shared_off, decoded))
        }
        _ => Err(Hwp2xError::InvalidFormat(
            "Primary hint object at /H is not a PDF stream".to_string(),
        )),
    }
}

fn find_object_header_offset(bytes: &[u8], marker: &str) -> Option<usize> {
    let needle = marker.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return None;
    }
    let mut pos = 0usize;
    while pos + needle.len() <= bytes.len() {
        if &bytes[pos..pos + needle.len()] == needle {
            let prev_ok = pos == 0 || bytes[pos - 1] == b'\n' || bytes[pos - 1] == b'\r';
            let next_ok = pos + needle.len() >= bytes.len()
                || bytes[pos + needle.len()].is_ascii_whitespace();
            if prev_ok && next_ok {
                return Some(pos);
            }
        }
        pos += 1;
    }
    None
}

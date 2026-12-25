//! Cache-line-aligned (`#[repr(C, align(64))]`) zero-allocation string & style interner.
//!
//! Inspired by Google's SwissTable design, control metadata is stored in 64-byte cache-line
//! aligned blocks ([`CtrlCacheLine`]) and probed 8 slots at a time using portable `u64` SWAR
//! (SIMD Within A Register) bit-parallel masks with 7-bit `h2` hash tags.
//!
//! All interned strings live in a single contiguous [`String`] arena indexed by compact
//! `(offset, len)` spans, enabling O(1) zero-allocation [`StringInterner::intern`] hits and
//! O(1) [`StringInterner::resolve`] lookups.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Write as _;

/// Number of control slots matched simultaneously by one `u64` SWAR word.
pub const GROUP_WIDTH: usize = 8;

/// Number of control slots per 64-byte L1 cache line.
pub const CACHE_LINE_SLOTS: usize = 64;

/// Control byte marker for an unoccupied bucket (bit 7 = 1).
pub const CTRL_EMPTY: u8 = 0x80;

const LO_U64: u64 = 0x0101_0101_0101_0101;
const HI_U64: u64 = 0x8080_8080_8080_8080;
const LOW7_U64: u64 = 0x7F7F_7F7F_7F7F_7F7F;
const EMPTY_SYM: SymId = SymId(u32::MAX);

/// Compact 32-bit handle referencing an interned string or canonical style key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SymId(pub u32);

impl SymId {
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

impl fmt::Display for SymId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SymId({})", self.0)
    }
}

/// 64-byte cache-line-aligned block of 64 SwissTable control bytes (8 SWAR groups).
#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
pub struct CtrlCacheLine {
    pub bytes: [u8; CACHE_LINE_SLOTS],
}

impl CtrlCacheLine {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            bytes: [CTRL_EMPTY; CACHE_LINE_SLOTS],
        }
    }

    #[inline]
    fn load_group(&self, group_in_line: usize) -> u64 {
        let base = group_in_line << 3;
        let slice = &self.bytes[base..base + GROUP_WIDTH];
        u64::from_le_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ])
    }
}

/// Exact zero-false-positive SWAR byte match across 8 control bytes in one `u64`.
///
/// Sets bit `lane * 8 + 7` (`0x80`) in the returned mask if and only if byte `lane` of `group`
/// equals `byte`. Never carries across byte lanes.
#[inline]
pub const fn swar_match_byte(group: u64, byte: u8) -> u64 {
    let cmp = group ^ LO_U64.wrapping_mul(byte as u64);
    let non_zero_hi = ((cmp & LOW7_U64).wrapping_add(LOW7_U64) | cmp) & HI_U64;
    non_zero_hi ^ HI_U64
}

/// Matches all `CTRL_EMPTY` lanes (`0x80`) across 8 control bytes in a single bitwise AND.
#[inline]
pub const fn swar_match_empty(group: u64) -> u64 {
    group & HI_U64
}

/// Extracts the 7-bit SwissTable `h2` control tag (`0x00..=0x7F`, top bit clear) from a 64-bit hash.
#[inline]
pub const fn h2_tag(hash: u64) -> u8 {
    ((hash >> 57) as u8) & 0x7F
}

/// Deterministic, WASM-safe 64-bit hash with Murmur3 `fmix64` avalanche for independent `h1`/`h2`.
#[inline]
pub fn default_hash_str(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let word = u64::from_le_bytes([
            bytes[i],
            bytes[i + 1],
            bytes[i + 2],
            bytes[i + 3],
            bytes[i + 4],
            bytes[i + 5],
            bytes[i + 6],
            bytes[i + 7],
        ]);
        h ^= word;
        h = h.wrapping_mul(0x0100_0000_01b3);
        h = h.rotate_left(27);
        i += 8;
    }
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += 1;
    }
    h ^= bytes.len() as u64;
    // Murmur3 fmix64 finalizer ensures strong entropy in both low (`h1`) and top 7 (`h2`) bits.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// Canonical style descriptor for zero-allocation style key interning.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StyleDescriptor<'a> {
    pub font_family: &'a str,
    /// Font size in HWP units (e.g. 1000 = 10pt).
    pub font_size_hu: i32,
    /// Bitmask for bold/italic/underline/strikeout/super/subscript flags.
    pub style_flags: u32,
    /// Packed `0xRRGGBBAA` foreground color.
    pub color_rgba: u32,
    /// Packed `0xRRGGBBAA` highlight/background color.
    pub bg_rgba: u32,
}

/// Telemetry counters for [`StringInterner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternerStats {
    pub len: usize,
    pub capacity: usize,
    pub arena_bytes: usize,
    pub rehashes: usize,
    pub probe_steps: u64,
}

#[derive(Debug, Clone, Copy)]
struct ArenaSpan {
    offset: u32,
    len: u32,
}

/// Cache-line-aligned (`#[repr(C, align(64))]`) SwissTable SWAR string & style interner.
#[derive(Clone)]
#[repr(C, align(64))]
pub struct StringInterner {
    ctrl: Vec<CtrlCacheLine>,
    slots: Vec<SymId>,
    spans: Vec<ArenaSpan>,
    arena: String,
    capacity: usize,
    growth_limit: usize,
    rehashes: usize,
    probe_steps: u64,
    hash_fn: fn(&str) -> u64,
}

/// Convenient alias for [`StringInterner`].
pub type Interner = StringInterner;

impl fmt::Debug for StringInterner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StringInterner")
            .field("len", &self.spans.len())
            .field("capacity", &self.capacity)
            .field("arena_bytes", &self.arena.len())
            .field("rehashes", &self.rehashes)
            .finish()
    }
}

impl Default for StringInterner {
    fn default() -> Self {
        Self::new()
    }
}

impl StringInterner {
    /// Creates an empty interner initialized to 1 cache line (64 slots).
    pub fn new() -> Self {
        Self::with_capacity_and_hasher(CACHE_LINE_SLOTS, default_hash_str)
    }

    /// Creates an interner pre-sized for at least `min_entries` symbols without rehashing.
    pub fn with_capacity(min_entries: usize) -> Self {
        Self::with_capacity_and_hasher(min_entries, default_hash_str)
    }

    /// Creates an interner with a custom deterministic hash function (useful for adversarial
    /// collision testing or domain-specific hashing).
    pub fn with_capacity_and_hasher(min_entries: usize, hash_fn: fn(&str) -> u64) -> Self {
        // Ensure load factor <= 7/8 and capacity is a power-of-two multiple of CACHE_LINE_SLOTS (64).
        let required_slots = min_entries
            .saturating_mul(8)
            .div_ceil(7)
            .max(CACHE_LINE_SLOTS);
        let capacity = required_slots.next_power_of_two().max(CACHE_LINE_SLOTS);
        let cache_lines = capacity / CACHE_LINE_SLOTS;
        Self {
            ctrl: vec![CtrlCacheLine::empty(); cache_lines],
            slots: vec![EMPTY_SYM; capacity],
            spans: Vec::with_capacity(min_entries),
            arena: String::with_capacity(min_entries.saturating_mul(16)),
            capacity,
            growth_limit: capacity * 7 / 8,
            rehashes: 0,
            probe_steps: 0,
            hash_fn,
        }
    }

    /// Number of unique interned symbols.
    #[inline]
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Returns `true` if no strings have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Current hash-table slot capacity (always a power-of-two multiple of 64).
    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total UTF-8 bytes stored in the contiguous string arena.
    #[inline]
    pub fn arena_bytes(&self) -> usize {
        self.arena.len()
    }

    /// Returns diagnostic statistics for the interner.
    #[inline]
    pub fn stats(&self) -> InternerStats {
        InternerStats {
            len: self.spans.len(),
            capacity: self.capacity,
            arena_bytes: self.arena.len(),
            rehashes: self.rehashes,
            probe_steps: self.probe_steps,
        }
    }

    #[inline]
    fn num_groups(&self) -> usize {
        self.capacity >> 3
    }

    #[inline]
    fn load_group(&self, group_idx: usize) -> u64 {
        let line_idx = group_idx >> 3;
        let group_in_line = group_idx & 7;
        self.ctrl[line_idx].load_group(group_in_line)
    }

    #[inline]
    fn set_ctrl(&mut self, slot_idx: usize, byte: u8) {
        let line_idx = slot_idx >> 6;
        let offset_in_line = slot_idx & 63;
        self.ctrl[line_idx].bytes[offset_in_line] = byte;
    }

    #[inline]
    fn span_str(&self, sym: SymId) -> &str {
        let span = self.spans[sym.as_usize()];
        let start = span.offset as usize;
        let end = start + span.len as usize;
        &self.arena[start..end]
    }

    /// Looks up `s` in O(1) with zero heap allocations.
    #[inline]
    pub fn get(&self, s: &str) -> Option<SymId> {
        let hash = (self.hash_fn)(s);
        let tag = h2_tag(hash);
        let group_mask = self.num_groups() - 1;
        let mut group_idx = (hash as usize) & group_mask;
        let mut step = 0usize;

        loop {
            let group_word = self.load_group(group_idx);
            let mut hits = swar_match_byte(group_word, tag);
            while hits != 0 {
                let lane = (hits.trailing_zeros() >> 3) as usize;
                hits &= hits.wrapping_sub(1);
                let slot_idx = (group_idx << 3) | lane;
                let sym = self.slots[slot_idx];
                if self.span_str(sym) == s {
                    return Some(sym);
                }
            }
            if swar_match_empty(group_word) != 0 {
                return None;
            }
            step += 1;
            group_idx = (group_idx + step) & group_mask;
        }
    }

    /// Interns `s`, returning its canonical [`SymId`] in O(1), or `None` if the
    /// 4 GiB arena / `u32` symbol limit or table capacity limit is exceeded.
    pub fn try_intern(&mut self, s: &str) -> Option<SymId> {
        let hash = (self.hash_fn)(s);
        let tag = h2_tag(hash);
        let group_mask = self.num_groups() - 1;
        let mut group_idx = (hash as usize) & group_mask;
        let mut step = 0usize;

        loop {
            self.probe_steps += 1;
            let group_word = self.load_group(group_idx);
            let mut hits = swar_match_byte(group_word, tag);
            while hits != 0 {
                let lane = (hits.trailing_zeros() >> 3) as usize;
                hits &= hits.wrapping_sub(1);
                let slot_idx = (group_idx << 3) | lane;
                let sym = self.slots[slot_idx];
                if self.span_str(sym) == s {
                    return Some(sym);
                }
            }
            let empties = swar_match_empty(group_word);
            if empties != 0 {
                if self.spans.len() >= self.growth_limit {
                    if !self.grow() {
                        return None;
                    }
                    return self.insert_fresh(s, hash, tag);
                }
                let lane = (empties.trailing_zeros() >> 3) as usize;
                let slot_idx = (group_idx << 3) | lane;
                return self.commit_new_entry(slot_idx, tag, s);
            }
            step += 1;
            group_idx = (group_idx + step) & group_mask;
        }
    }

    /// Interns `s`, returning its canonical [`SymId`] in O(1).
    ///
    /// Cache hits perform **zero heap allocations**. New strings are appended directly to
    /// the contiguous [`String`] arena. Returns a sentinel invalid [`SymId`] (`u32::MAX`)
    /// without panicking if the 4 GiB addressable arena limit is exceeded.
    pub fn intern(&mut self, s: &str) -> SymId {
        self.try_intern(s).unwrap_or(EMPTY_SYM)
    }

    /// Interns a [`StyleDescriptor`] into a canonical style [`SymId`] with **zero heap
    /// allocation** on hits (and for typical font names up to 192 bytes) via a stack buffer.
    pub fn intern_style(&mut self, style: &StyleDescriptor<'_>) -> SymId {
        let mut stack_buf = [0u8; 256];
        let mut cursor = std::io::Cursor::new(&mut stack_buf[..]);
        let wrote = write!(
            cursor,
            "{}|{}|{:08x}|{:08x}|{:08x}",
            style.font_family,
            style.font_size_hu,
            style.style_flags,
            style.color_rgba,
            style.bg_rgba
        );
        if wrote.is_ok() {
            let len = cursor.position() as usize;
            // All formatted fields are valid UTF-8 (`font_family` is `&str` and rest is ASCII).
            if let Ok(key) = std::str::from_utf8(&stack_buf[..len]) {
                return self.intern(key);
            }
        }
        let fallback = format!(
            "{}|{}|{:08x}|{:08x}|{:08x}",
            style.font_family,
            style.font_size_hu,
            style.style_flags,
            style.color_rgba,
            style.bg_rgba
        );
        self.intern(&fallback)
    }

    /// Resolves `id` back to its interned `&str` slice in O(1), returning `""` if `id`
    /// does not belong to this interner.
    #[inline]
    pub fn resolve(&self, id: SymId) -> &str {
        self.try_resolve(id).unwrap_or("")
    }

    /// Fallible O(1) resolution of `id` to its interned `&str` slice.
    #[inline]
    pub fn try_resolve(&self, id: SymId) -> Option<&str> {
        let span = self.spans.get(id.as_usize())?;
        let start = span.offset as usize;
        let end = start + span.len as usize;
        self.arena.get(start..end)
    }

    /// Clears all interned symbols while retaining allocated table and arena capacity.
    pub fn clear(&mut self) {
        for line in &mut self.ctrl {
            *line = CtrlCacheLine::empty();
        }
        self.slots.fill(EMPTY_SYM);
        self.spans.clear();
        self.arena.clear();
    }

    /// Iterates over all `(SymId, &str)` pairs in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (SymId, &str)> {
        self.spans.iter().enumerate().map(|(i, span)| {
            let start = span.offset as usize;
            let end = start + span.len as usize;
            (SymId(i as u32), &self.arena[start..end])
        })
    }

    fn commit_new_entry(&mut self, slot_idx: usize, tag: u8, s: &str) -> Option<SymId> {
        let offset = u32::try_from(self.arena.len()).ok()?;
        let len = u32::try_from(s.len()).ok()?;
        let _end = offset.checked_add(len)?;
        let raw_sym = u32::try_from(self.spans.len()).ok()?;
        if raw_sym == EMPTY_SYM.0 {
            return None;
        }
        self.arena.push_str(s);
        let sym = SymId(raw_sym);
        self.spans.push(ArenaSpan { offset, len });
        self.set_ctrl(slot_idx, tag);
        self.slots[slot_idx] = sym;
        Some(sym)
    }

    fn insert_fresh(&mut self, s: &str, hash: u64, tag: u8) -> Option<SymId> {
        let group_mask = self.num_groups() - 1;
        let mut group_idx = (hash as usize) & group_mask;
        let mut step = 0usize;

        loop {
            let group_word = self.load_group(group_idx);
            let empties = swar_match_empty(group_word);
            if empties != 0 {
                let lane = (empties.trailing_zeros() >> 3) as usize;
                let slot_idx = (group_idx << 3) | lane;
                return self.commit_new_entry(slot_idx, tag, s);
            }
            step += 1;
            group_idx = (group_idx + step) & group_mask;
        }
    }

    fn grow(&mut self) -> bool {
        let Some(new_capacity) = self.capacity.checked_mul(2) else {
            return false;
        };
        let new_lines = new_capacity / CACHE_LINE_SLOTS;
        self.ctrl = vec![CtrlCacheLine::empty(); new_lines];
        self.slots = vec![EMPTY_SYM; new_capacity];
        self.capacity = new_capacity;
        self.growth_limit = new_capacity * 7 / 8;
        self.rehashes += 1;

        let group_mask = self.num_groups() - 1;
        for sym_idx in 0..self.spans.len() {
            let sym = SymId(sym_idx as u32);
            let span = self.spans[sym_idx];
            let s = &self.arena[span.offset as usize..(span.offset + span.len) as usize];
            let hash = (self.hash_fn)(s);
            let tag = h2_tag(hash);

            let mut group_idx = (hash as usize) & group_mask;
            let mut step = 0usize;
            loop {
                let group_word = self.load_group(group_idx);
                let empties = swar_match_empty(group_word);
                if empties != 0 {
                    let lane = (empties.trailing_zeros() >> 3) as usize;
                    let slot_idx = (group_idx << 3) | lane;
                    self.set_ctrl(slot_idx, tag);
                    self.slots[slot_idx] = sym;
                    break;
                }
                step += 1;
                group_idx = (group_idx + step) & group_mask;
            }
        }
        true
    }
}

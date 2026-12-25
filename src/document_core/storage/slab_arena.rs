//! Generational bit-packed slab arena (`SlabArena<T>`) with `[u64]` free-slot bitmaps
//! and ABA-safe [`GenIndex`] handles.
//!
//! # Architecture
//! - **O(1) Allocation**: A two-level `[u64]` free bitmap (`free_bitmap` + `summary_bitmap`)
//!   locates the lowest free slot in two `trailing_zeros()` instructions without maintaining
//!   an intrusive linked freelist inside slots.
//! - **Zero ABA Bugs**: Every slot carries a monotonic `u32` generation counter (starting at `1`).
//!   Removing an item bumps the slot's generation, immediately invalidating all stale [`GenIndex`]
//!   handles. If a slot ever exhausts `u32::MAX`, it is permanently retired rather than wrapping.
//! - **Cache-Friendly Contiguous Iteration**: Slots live in a contiguous `Vec`, and iterators
//!   use the bit-packed `[u64]` occupancy mask to skip empty 64-slot blocks in a single word check.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Generational handle referencing a live object inside a [`SlabArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct GenIndex {
    /// 0-based slot index within the arena.
    pub index: u32,
    /// Generation tag matching the slot's current epoch (`>= 1`).
    pub generation: u32,
}

impl GenIndex {
    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    /// Packs `(generation, index)` into a single `u64` key.
    #[inline]
    pub const fn to_u64(self) -> u64 {
        ((self.generation as u64) << 32) | (self.index as u64)
    }

    /// Unpacks a `u64` previously created by [`Self::to_u64`].
    #[inline]
    pub const fn from_u64(raw: u64) -> Self {
        Self {
            index: raw as u32,
            generation: (raw >> 32) as u32,
        }
    }

    #[inline]
    pub const fn index_usize(self) -> usize {
        self.index as usize
    }
}

impl fmt::Display for GenIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GenIndex({}@gen{})", self.index, self.generation)
    }
}

#[derive(Debug, Clone)]
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// Generational bit-packed slab arena for fast, ABA-safe document node/style/object pools.
#[derive(Debug, Clone)]
pub struct SlabArena<T> {
    slots: Vec<Slot<T>>,
    /// Bit `i` is `1` iff slot `i` is free and reusable (`0` if occupied, retired, or unallocated).
    free_bitmap: Vec<u64>,
    /// Level-2 summary bitmap: bit `w` is `1` iff `free_bitmap[w] != 0`.
    summary_bitmap: Vec<u64>,
    /// Lowest `summary_bitmap` word index that may contain a set bit.
    first_free_summary: usize,
    live_len: usize,
    free_count: usize,
    retired_count: usize,
}

impl<T> Default for SlabArena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> SlabArena<T> {
    /// Creates an empty [`SlabArena`].
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_bitmap: Vec::new(),
            summary_bitmap: Vec::new(),
            first_free_summary: 0,
            live_len: 0,
            free_count: 0,
            retired_count: 0,
        }
    }

    /// Creates an empty [`SlabArena`] with pre-allocated capacity for `capacity` slots.
    pub fn with_capacity(capacity: usize) -> Self {
        let free_words = capacity.div_ceil(64);
        let summary_words = free_words.div_ceil(64);
        Self {
            slots: Vec::with_capacity(capacity),
            free_bitmap: Vec::with_capacity(free_words),
            summary_bitmap: Vec::with_capacity(summary_words),
            first_free_summary: 0,
            live_len: 0,
            free_count: 0,
            retired_count: 0,
        }
    }

    /// Number of currently live objects in the arena.
    #[inline]
    pub fn len(&self) -> usize {
        self.live_len
    }

    /// Returns `true` if no live objects exist in the arena.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len == 0
    }

    /// Total number of slots ever allocated (live + free + retired).
    #[inline]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// Number of currently free, reusable slots tracked by the bitmap.
    #[inline]
    pub fn free_slot_count(&self) -> usize {
        self.free_count
    }

    /// Number of permanently retired slots whose generation reached `u32::MAX`.
    #[inline]
    pub fn retired_slot_count(&self) -> usize {
        self.retired_count
    }

    /// Exposes the underlying `[u64]` free-slot bitmap (`1` = free, `0` = occupied/retired).
    #[inline]
    pub fn free_bitmap(&self) -> &[u64] {
        &self.free_bitmap
    }

    /// Reserves a slot (reusing the lowest free bit via `trailing_zeros` in O(1), or pushing a new
    /// slot) and returns its [`GenIndex`], or `None` if the arena has reached `u32::MAX` slots.
    fn try_alloc_slot(&mut self) -> Option<GenIndex> {
        if self.free_count > 0 {
            let mut sum_idx = self.first_free_summary;
            while sum_idx < self.summary_bitmap.len() && self.summary_bitmap[sum_idx] == 0 {
                sum_idx += 1;
            }
            debug_assert!(
                sum_idx < self.summary_bitmap.len(),
                "free_count > 0 but summary_bitmap is empty"
            );
            self.first_free_summary = sum_idx;

            let sum_bit = self.summary_bitmap[sum_idx].trailing_zeros() as usize;
            let word_idx = (sum_idx << 6) | sum_bit;
            let slot_bit = self.free_bitmap[word_idx].trailing_zeros() as usize;
            let slot_idx = (word_idx << 6) | slot_bit;

            // Clear free bit in level-1 bitmap; clear summary bit if word is now exhausted.
            self.free_bitmap[word_idx] &= !(1u64 << slot_bit);
            if self.free_bitmap[word_idx] == 0 {
                self.summary_bitmap[sum_idx] &= !(1u64 << sum_bit);
                if self.summary_bitmap[sum_idx] == 0 {
                    self.first_free_summary = sum_idx + 1;
                }
            }
            self.free_count -= 1;

            let generation = self.slots[slot_idx].generation;
            return Some(GenIndex {
                index: slot_idx as u32,
                generation,
            });
        }

        let slot_idx = self.slots.len();
        let index = u32::try_from(slot_idx).ok()?;
        let word_idx = slot_idx >> 6;
        if word_idx >= self.free_bitmap.len() {
            self.free_bitmap.push(0);
            let sum_idx = word_idx >> 6;
            if sum_idx >= self.summary_bitmap.len() {
                self.summary_bitmap.push(0);
            }
        }
        self.slots.push(Slot {
            generation: 1,
            value: None,
        });
        Some(GenIndex {
            index,
            generation: 1,
        })
    }

    /// Fallibly inserts `value` into the arena in O(1), returning `None` if `u32::MAX` slots
    /// have already been allocated.
    #[inline]
    pub fn try_insert(&mut self, value: T) -> Option<GenIndex> {
        let handle = self.try_alloc_slot()?;
        self.slots[handle.index_usize()].value = Some(value);
        self.live_len += 1;
        Some(handle)
    }

    /// Fallibly allocates a [`GenIndex`] first and passes it to `f` to construct a
    /// self-referential `T`.
    #[inline]
    pub fn try_insert_with(&mut self, f: impl FnOnce(GenIndex) -> T) -> Option<GenIndex> {
        let handle = self.try_alloc_slot()?;
        let value = f(handle);
        self.slots[handle.index_usize()].value = Some(value);
        self.live_len += 1;
        Some(handle)
    }

    /// Inserts `value` into the arena in O(1), returning its generational handle.
    ///
    /// Returns an invalid sentinel handle (`generation == 0`) without panicking if the
    /// arena exceeds `u32::MAX` slots.
    #[inline]
    pub fn insert(&mut self, value: T) -> GenIndex {
        self.try_insert(value).unwrap_or(GenIndex::new(u32::MAX, 0))
    }

    /// Allocates a [`GenIndex`] first and passes it to `f` to construct a self-referential `T`.
    ///
    /// Returns an invalid sentinel handle (`generation == 0`) without panicking if the
    /// arena exceeds `u32::MAX` slots.
    #[inline]
    pub fn insert_with(&mut self, f: impl FnOnce(GenIndex) -> T) -> GenIndex {
        self.try_insert_with(f)
            .unwrap_or(GenIndex::new(u32::MAX, 0))
    }

    /// Returns a shared reference if `handle` points to a live object with matching generation.
    #[inline]
    pub fn get(&self, handle: GenIndex) -> Option<&T> {
        let slot = self.slots.get(handle.index_usize())?;
        if slot.generation == handle.generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    /// Returns a mutable reference if `handle` points to a live object with matching generation.
    #[inline]
    pub fn get_mut(&mut self, handle: GenIndex) -> Option<&mut T> {
        let slot = self.slots.get_mut(handle.index_usize())?;
        if slot.generation == handle.generation {
            slot.value.as_mut()
        } else {
            None
        }
    }

    /// Returns `true` iff `handle` is currently live and matches the slot's generation.
    #[inline]
    pub fn contains(&self, handle: GenIndex) -> bool {
        self.get(handle).is_some()
    }

    /// Removes and returns the object at `handle`, bumping the slot's generation so all
    /// stale copies of `handle` are permanently rejected (zero ABA bugs).
    pub fn remove(&mut self, handle: GenIndex) -> Option<T> {
        let idx = handle.index_usize();
        let slot = self.slots.get_mut(idx)?;
        if slot.generation != handle.generation {
            return None;
        }
        let val = slot.value.take()?;
        self.live_len -= 1;
        self.mark_slot_freed(idx);
        Some(val)
    }

    /// Removes all live objects while incrementing every previously live slot's generation,
    /// invalidating all outstanding handles.
    pub fn clear(&mut self) {
        if self.live_len == 0 {
            return;
        }
        for idx in 0..self.slots.len() {
            if self.slots[idx].value.take().is_some() {
                self.live_len -= 1;
                self.mark_slot_freed(idx);
            }
        }
        debug_assert_eq!(self.live_len, 0);
    }

    /// Retains only objects for which `predicate(handle, value)` returns `true`.
    pub fn retain(&mut self, mut predicate: impl FnMut(GenIndex, &mut T) -> bool) {
        for idx in 0..self.slots.len() {
            let keep = {
                let slot = &mut self.slots[idx];
                let generation = slot.generation;
                if let Some(val) = slot.value.as_mut() {
                    let handle = GenIndex {
                        index: idx as u32,
                        generation,
                    };
                    Some(predicate(handle, val))
                } else {
                    None
                }
            };
            if keep == Some(false) {
                self.slots[idx].value = None;
                self.live_len -= 1;
                self.mark_slot_freed(idx);
            }
        }
    }

    /// Advances the slot's generation and sets its free-bitmap bit (or retires it on `u32::MAX`).
    #[inline]
    fn mark_slot_freed(&mut self, idx: usize) {
        let slot = &mut self.slots[idx];
        if let Some(next_gen) = slot.generation.checked_add(1) {
            slot.generation = next_gen;
            let word_idx = idx >> 6;
            let slot_bit = idx & 63;
            let sum_idx = word_idx >> 6;
            let sum_bit = word_idx & 63;

            self.free_bitmap[word_idx] |= 1u64 << slot_bit;
            self.summary_bitmap[sum_idx] |= 1u64 << sum_bit;
            if sum_idx < self.first_free_summary {
                self.first_free_summary = sum_idx;
            }
            self.free_count += 1;
        } else {
            // Generation exhausted u32::MAX: retire slot permanently so ABA can never happen.
            self.retired_count += 1;
        }
    }

    /// Cache-friendly contiguous iterator over all live `(GenIndex, &T)` entries,
    /// using the `[u64]` bitmap to skip empty 64-slot blocks in O(1).
    pub fn iter(&self) -> SlabIter<'_, T> {
        SlabIter {
            slots: &self.slots,
            free_bitmap: &self.free_bitmap,
            word_idx: 0,
            current_occ_mask: 0,
            remaining: self.live_len,
        }
    }

    /// Cache-friendly contiguous mutable iterator over all live `(GenIndex, &mut T)` entries,
    /// skipping completely free 64-slot blocks via the `[u64]` bitmap.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (GenIndex, &mut T)> {
        let free_bitmap = &self.free_bitmap;
        self.slots
            .chunks_mut(64)
            .enumerate()
            .filter(move |&(word_idx, _)| free_bitmap[word_idx] != u64::MAX)
            .flat_map(|(word_idx, chunk)| {
                let base = word_idx << 6;
                chunk.iter_mut().enumerate().filter_map(move |(bit, slot)| {
                    let generation = slot.generation;
                    slot.value
                        .as_mut()
                        .map(|val| (GenIndex::new((base + bit) as u32, generation), val))
                })
            })
    }

    /// Iterates over references to all live values in contiguous slot order.
    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.iter().map(|(_, v)| v)
    }

    /// Iterates over all live [`GenIndex`] handles in contiguous slot order.
    pub fn handles(&self) -> impl Iterator<Item = GenIndex> + '_ {
        self.iter().map(|(h, _)| h)
    }
}

/// Bit-accelerated contiguous iterator over live entries of a [`SlabArena`].
pub struct SlabIter<'a, T> {
    slots: &'a [Slot<T>],
    free_bitmap: &'a [u64],
    word_idx: usize,
    current_occ_mask: u64,
    remaining: usize,
}

impl<'a, T> Iterator for SlabIter<'a, T> {
    type Item = (GenIndex, &'a T);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            while self.current_occ_mask == 0 {
                if self.word_idx >= self.free_bitmap.len() {
                    return None;
                }
                let base = self.word_idx << 6;
                let slots_in_word = (self.slots.len() - base).min(64);
                let valid_mask = if slots_in_word == 64 {
                    u64::MAX
                } else {
                    (1u64 << slots_in_word) - 1
                };
                // Occupied-or-retired bits = (!free_bitmap) & valid_mask.
                self.current_occ_mask = (!self.free_bitmap[self.word_idx]) & valid_mask;
                self.word_idx += 1;
            }
            let bit = self.current_occ_mask.trailing_zeros() as usize;
            self.current_occ_mask &= self.current_occ_mask.wrapping_sub(1);
            let slot_idx = ((self.word_idx - 1) << 6) | bit;
            let slot = &self.slots[slot_idx];
            if let Some(ref val) = slot.value {
                self.remaining = self.remaining.saturating_sub(1);
                return Some((GenIndex::new(slot_idx as u32, slot.generation), val));
            }
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl<T> ExactSizeIterator for SlabIter<'_, T> {}

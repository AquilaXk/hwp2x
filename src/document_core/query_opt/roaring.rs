//! 3-Container Roaring Hybrid Compressed BitSet.
//!
//! Splits 32-bit posting IDs into:
//! - High 16-bit chunk key (`u16`)
//! - Low 16-bit value (`u16`, universe 65,536 per chunk)
//!
//! Each chunk adaptively selects among three container representations:
//! - [`Container::Array`]: sorted `Vec<u16>` for sparse chunks (`<= 4,096` elements)
//! - [`Container::Bitmap`]: 8 KiB `Box<[u64; 1024]>` dense bitset for `> 4,096` elements,
//!   using hardware `POPCNT` (`count_ones`) and `TZCNT` (`trailing_zeros`)
//! - [`Container::Run`]: sorted disjoint inclusive `(start, len_minus_1)` run-length spans
//!   for contiguous intervals (compressing a full 65,536-bit chunk down to 4 bytes).

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::ops::RangeInclusive;

/// Maximum cardinality of an [`Container::Array`] before promoting to [`Container::Bitmap`].
pub const MAX_ARRAY_LEN: usize = 4096;

/// Number of `u64` words in a dense 65,536-bit [`Container::Bitmap`] (8,192 bytes).
pub const BITMAP_WORDS: usize = 1024;

/// Maximum run count for which a [`Container::Run`] uses strictly less memory than an 8 KiB bitmap.
pub const MAX_RUNS_OVER_BITMAP: usize = 2048;

/// Inclusive 16-bit run `[start ..= start + len_minus_1]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Run16 {
    pub start: u16,
    pub len_minus_1: u16,
}

impl Run16 {
    #[inline]
    pub const fn new(start: u16, len_minus_1: u16) -> Self {
        Self { start, len_minus_1 }
    }

    #[inline]
    pub const fn from_inclusive(start: u16, end: u16) -> Self {
        debug_assert!(start <= end);
        Self {
            start,
            len_minus_1: end - start,
        }
    }

    #[inline]
    pub const fn end(self) -> u16 {
        self.start.saturating_add(self.len_minus_1)
    }

    #[inline]
    pub const fn len(self) -> u32 {
        (self.len_minus_1 as u32) + 1
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        false
    }

    #[inline]
    pub const fn contains(self, v: u16) -> bool {
        v >= self.start && v <= self.end()
    }
}

/// Identifies the physical container representation of a 16-bit Roaring chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ContainerKind {
    Array,
    Bitmap,
    Run,
}

impl ContainerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Array => "Array",
            Self::Bitmap => "Bitmap",
            Self::Run => "Run",
        }
    }
}

mod bitmap_serde {
    use super::BITMAP_WORDS;
    use serde::{Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(words: &[u64; BITMAP_WORDS], s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = s.serialize_seq(Some(BITMAP_WORDS))?;
        for &w in words.iter() {
            seq.serialize_element(&w)?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Box<[u64; BITMAP_WORDS]>, D::Error> {
        let vec: Vec<u64> = serde::Deserialize::deserialize(d)?;
        if vec.len() != BITMAP_WORDS {
            return Err(D::Error::custom(format!(
                "expected {BITMAP_WORDS} u64 words for Roaring bitmap, got {}",
                vec.len()
            )));
        }
        let mut boxed = Box::new([0u64; BITMAP_WORDS]);
        boxed.copy_from_slice(&vec);
        Ok(boxed)
    }
}

/// Adaptive 16-bit Roaring container storing low bits in `[0..=65535]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Container {
    /// Strictly ascending `u16` values (`len <= 4096`).
    Array(Vec<u16>),
    /// Fixed 8 KiB dense bitset with cached exact cardinality (`1..=65536`).
    Bitmap {
        #[serde(with = "bitmap_serde")]
        words: Box<[u64; BITMAP_WORDS]>,
        cardinality: u32,
    },
    /// Strictly ascending, disjoint, non-adjacent inclusive runs.
    Run(Vec<Run16>),
}

impl PartialEq for Container {
    fn eq(&self, other: &Self) -> bool {
        let card = self.cardinality();
        if card != other.cardinality() {
            return false;
        }
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => a == b,
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => a == b,
            (Self::Run(a), Self::Run(b)) => a == b,
            _ => self.and_cardinality(other) == card,
        }
    }
}

impl Eq for Container {}

#[inline]
fn word_range_masks(lo: u16, hi: u16) -> (usize, usize, u64, u64) {
    let w_lo = (lo >> 6) as usize;
    let w_hi = (hi >> 6) as usize;
    let first_mask = u64::MAX << (lo & 63);
    let last_mask = u64::MAX >> (63 - (hi & 63));
    (w_lo, w_hi, first_mask, last_mask)
}

#[inline]
fn set_range_in_words(words: &mut [u64; BITMAP_WORDS], lo: u16, hi: u16) {
    let (w_lo, w_hi, first_mask, last_mask) = word_range_masks(lo, hi);
    if w_lo == w_hi {
        words[w_lo] |= first_mask & last_mask;
    } else {
        words[w_lo] |= first_mask;
        for w in &mut words[(w_lo + 1)..w_hi] {
            *w = u64::MAX;
        }
        words[w_hi] |= last_mask;
    }
}

#[inline]
fn clear_range_in_words(words: &mut [u64; BITMAP_WORDS], lo: u16, hi: u16) {
    let (w_lo, w_hi, first_mask, last_mask) = word_range_masks(lo, hi);
    if w_lo == w_hi {
        words[w_lo] &= !(first_mask & last_mask);
    } else {
        words[w_lo] &= !first_mask;
        for w in &mut words[(w_lo + 1)..w_hi] {
            *w = 0;
        }
        words[w_hi] &= !last_mask;
    }
}

#[inline]
fn xor_range_in_words(words: &mut [u64; BITMAP_WORDS], lo: u16, hi: u16) {
    let (w_lo, w_hi, first_mask, last_mask) = word_range_masks(lo, hi);
    if w_lo == w_hi {
        words[w_lo] ^= first_mask & last_mask;
    } else {
        words[w_lo] ^= first_mask;
        for w in &mut words[(w_lo + 1)..w_hi] {
            *w = !*w;
        }
        words[w_hi] ^= last_mask;
    }
}

#[inline]
fn count_range_in_words(words: &[u64; BITMAP_WORDS], lo: u16, hi: u16) -> u32 {
    let (w_lo, w_hi, first_mask, last_mask) = word_range_masks(lo, hi);
    if w_lo == w_hi {
        (words[w_lo] & first_mask & last_mask).count_ones()
    } else {
        let mut count = (words[w_lo] & first_mask).count_ones();
        for &w in &words[(w_lo + 1)..w_hi] {
            count += w.count_ones();
        }
        count += (words[w_hi] & last_mask).count_ones();
        count
    }
}

#[inline]
fn bitmap_cardinality(words: &[u64; BITMAP_WORDS]) -> u32 {
    let mut total = 0u32;
    for &w in words.iter() {
        total += w.count_ones();
    }
    total
}

#[inline]
fn extract_words_to_array(words: &[u64; BITMAP_WORDS], expected_card: u32) -> Vec<u16> {
    let mut out = Vec::with_capacity(expected_card as usize);
    for (w_idx, &word) in words.iter().enumerate() {
        let mut w = word;
        let base = (w_idx as u16) << 6;
        while w != 0 {
            let tz = w.trailing_zeros() as u16;
            out.push(base + tz);
            w &= w - 1;
        }
    }
    out
}

#[inline]
fn container_from_words(words: Box<[u64; BITMAP_WORDS]>, card: u32) -> Option<Container> {
    if card == 0 {
        None
    } else if (card as usize) <= MAX_ARRAY_LEN {
        Some(Container::Array(extract_words_to_array(&words, card)))
    } else {
        Some(Container::Bitmap {
            words,
            cardinality: card,
        })
    }
}

#[inline]
fn normalize_runs(mut runs: Vec<Run16>) -> Option<Container> {
    if runs.is_empty() {
        return None;
    }
    let mut merged: Vec<Run16> = Vec::with_capacity(runs.len());
    for r in runs.drain(..) {
        if let Some(last) = merged.last_mut() {
            let last_end = u32::from(last.end());
            let next_start = u32::from(r.start);
            if next_start <= last_end + 1 {
                let new_end = last_end.max(u32::from(r.end())) as u16;
                *last = Run16::from_inclusive(last.start, new_end);
                continue;
            }
        }
        merged.push(r);
    }
    if merged.is_empty() {
        None
    } else {
        Some(Container::Run(merged))
    }
}

fn count_runs_in_words(words: &[u64; BITMAP_WORDS]) -> usize {
    let mut runs = 0usize;
    let mut prev_high_bit = 0u64;
    for &w in words.iter() {
        // Rising edges (0 -> 1 transitions) across bit boundaries
        let shifted = (w << 1) | prev_high_bit;
        let rising = w & !shifted;
        runs += rising.count_ones() as usize;
        prev_high_bit = w >> 63;
    }
    runs
}

fn extract_runs_from_words(words: &[u64; BITMAP_WORDS]) -> Vec<Run16> {
    let mut runs = Vec::new();
    let mut in_run = false;
    let mut run_start = 0u16;

    for (w_idx, &w) in words.iter().enumerate() {
        let base = (w_idx as u32) << 6;
        if w == 0 {
            if in_run {
                runs.push(Run16::from_inclusive(run_start, (base - 1) as u16));
                in_run = false;
            }
            continue;
        }
        if w == u64::MAX {
            if !in_run {
                run_start = base as u16;
                in_run = true;
            }
            continue;
        }
        let mut bit = 0u32;
        while bit < 64 {
            let cur = (w >> bit) & 1;
            if cur == 1 {
                if !in_run {
                    run_start = (base + bit) as u16;
                    in_run = true;
                }
                // Skip contiguous 1s
                let inv = !(w >> bit);
                let ones = inv.trailing_zeros().min(64 - bit);
                bit += ones;
            } else {
                if in_run {
                    runs.push(Run16::from_inclusive(run_start, (base + bit - 1) as u16));
                    in_run = false;
                }
                let zeros = (w >> bit).trailing_zeros().min(64 - bit);
                bit += zeros;
            }
        }
    }
    if in_run {
        runs.push(Run16::from_inclusive(run_start, u16::MAX));
    }
    runs
}

fn count_runs_in_array(vals: &[u16]) -> usize {
    if vals.is_empty() {
        return 0;
    }
    let mut runs = 1usize;
    for pair in vals.windows(2) {
        if u32::from(pair[1]) != u32::from(pair[0]) + 1 {
            runs += 1;
        }
    }
    runs
}

fn extract_runs_from_array(vals: &[u16]) -> Vec<Run16> {
    if vals.is_empty() {
        return Vec::new();
    }
    let mut runs = Vec::new();
    let mut start = vals[0];
    let mut prev = vals[0];
    for &v in &vals[1..] {
        if u32::from(v) == u32::from(prev) + 1 {
            prev = v;
        } else {
            runs.push(Run16::from_inclusive(start, prev));
            start = v;
            prev = v;
        }
    }
    runs.push(Run16::from_inclusive(start, prev));
    runs
}

fn intersect_array_array(a: &[u16], b: &[u16]) -> Vec<u16> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(small.len());

    // Galloping intersection when sizes are heavily skewed
    if large.len() > small.len().saturating_mul(64) {
        let mut lo = 0usize;
        for &target in small {
            if lo >= large.len() {
                break;
            }
            match large[lo].cmp(&target) {
                Ordering::Equal => {
                    out.push(target);
                    lo += 1;
                    continue;
                }
                Ordering::Greater => continue,
                Ordering::Less => {}
            }
            let mut step = 1usize;
            let mut hi = lo + step;
            while hi < large.len() && large[hi] < target {
                lo = hi;
                step <<= 1;
                hi = lo.saturating_add(step);
            }
            let bound = hi.min(large.len());
            match large[lo..bound].binary_search(&target) {
                Ok(rel) => {
                    out.push(target);
                    lo = lo + rel + 1;
                }
                Err(rel) => {
                    lo += rel;
                }
            }
        }
        return out;
    }

    // Balanced two-pointer merge
    let (mut i, mut j) = (0usize, 0usize);
    while i < small.len() && j < large.len() {
        match small[i].cmp(&large[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                out.push(small[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

fn intersect_array_array_card(a: &[u16], b: &[u16]) -> u32 {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut count = 0u32;
    if large.len() > small.len().saturating_mul(64) {
        let mut lo = 0usize;
        for &target in small {
            if lo >= large.len() {
                break;
            }
            if large[lo] == target {
                count += 1;
                lo += 1;
                continue;
            }
            if large[lo] > target {
                continue;
            }
            let mut step = 1usize;
            let mut hi = lo + step;
            while hi < large.len() && large[hi] < target {
                lo = hi;
                step <<= 1;
                hi = lo.saturating_add(step);
            }
            let bound = hi.min(large.len());
            match large[lo..bound].binary_search(&target) {
                Ok(rel) => {
                    count += 1;
                    lo = lo + rel + 1;
                }
                Err(rel) => lo += rel,
            }
        }
        return count;
    }
    let (mut i, mut j) = (0usize, 0usize);
    while i < small.len() && j < large.len() {
        match small[i].cmp(&large[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                count += 1;
                i += 1;
                j += 1;
            }
        }
    }
    count
}

fn intersect_run_array(runs: &[Run16], vals: &[u16]) -> Vec<u16> {
    let mut out = Vec::new();
    let (mut r_idx, mut v_idx) = (0usize, 0usize);
    while r_idx < runs.len() && v_idx < vals.len() {
        let r = runs[r_idx];
        let v = vals[v_idx];
        if v < r.start {
            v_idx += 1;
        } else if v > r.end() {
            r_idx += 1;
        } else {
            out.push(v);
            v_idx += 1;
        }
    }
    out
}

fn intersect_run_array_card(runs: &[Run16], vals: &[u16]) -> u32 {
    let mut count = 0u32;
    let (mut r_idx, mut v_idx) = (0usize, 0usize);
    while r_idx < runs.len() && v_idx < vals.len() {
        let r = runs[r_idx];
        let v = vals[v_idx];
        if v < r.start {
            v_idx += 1;
        } else if v > r.end() {
            r_idx += 1;
        } else {
            count += 1;
            v_idx += 1;
        }
    }
    count
}

fn intersect_run_run(a: &[Run16], b: &[Run16]) -> Vec<Run16> {
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let ra = a[i];
        let rb = b[j];
        let lo = ra.start.max(rb.start);
        let hi = ra.end().min(rb.end());
        if lo <= hi {
            out.push(Run16::from_inclusive(lo, hi));
        }
        if ra.end() <= rb.end() {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

fn intersect_run_run_card(a: &[Run16], b: &[Run16]) -> u32 {
    let mut count = 0u32;
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() && j < b.len() {
        let ra = a[i];
        let rb = b[j];
        let lo = ra.start.max(rb.start);
        let hi = ra.end().min(rb.end());
        if lo <= hi {
            count += u32::from(hi - lo) + 1;
        }
        if ra.end() <= rb.end() {
            i += 1;
        } else {
            j += 1;
        }
    }
    count
}

fn diff_run_run(a: &[Run16], b: &[Run16]) -> Vec<Run16> {
    let mut out = Vec::new();
    let mut j = 0usize;
    for &ra in a {
        let mut cur_start = u32::from(ra.start);
        let ra_end = u32::from(ra.end());
        while j < b.len() && u32::from(b[j].end()) < cur_start {
            j += 1;
        }
        let mut k = j;
        while k < b.len() && u32::from(b[k].start) <= ra_end {
            let b_start = u32::from(b[k].start);
            let b_end = u32::from(b[k].end());
            if b_start > cur_start {
                out.push(Run16::from_inclusive(
                    cur_start as u16,
                    (b_start - 1) as u16,
                ));
            }
            cur_start = b_end + 1;
            if cur_start > ra_end {
                break;
            }
            k += 1;
        }
        if cur_start <= ra_end {
            out.push(Run16::from_inclusive(cur_start as u16, ra_end as u16));
        }
    }
    out
}

impl Container {
    #[inline]
    pub fn kind(&self) -> ContainerKind {
        match self {
            Self::Array(_) => ContainerKind::Array,
            Self::Bitmap { .. } => ContainerKind::Bitmap,
            Self::Run(_) => ContainerKind::Run,
        }
    }

    #[inline]
    pub fn cardinality(&self) -> u32 {
        match self {
            Self::Array(v) => v.len() as u32,
            Self::Bitmap { cardinality, .. } => *cardinality,
            Self::Run(runs) => runs.iter().map(|r| r.len()).sum(),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.cardinality() == 0
    }

    #[inline]
    pub fn memory_bytes(&self) -> usize {
        match self {
            Self::Array(v) => std::mem::size_of::<Self>() + v.capacity() * 2,
            Self::Bitmap { .. } => std::mem::size_of::<Self>() + BITMAP_WORDS * 8,
            Self::Run(r) => {
                std::mem::size_of::<Self>() + r.capacity() * std::mem::size_of::<Run16>()
            }
        }
    }

    #[inline]
    pub fn contains(&self, low: u16) -> bool {
        match self {
            Self::Array(v) => v.binary_search(&low).is_ok(),
            Self::Bitmap { words, .. } => (words[(low >> 6) as usize] >> (low & 63)) & 1 != 0,
            Self::Run(runs) => {
                // Binary search the last run with start <= low
                let pos = runs.partition_point(|r| r.start <= low);
                pos > 0 && runs[pos - 1].contains(low)
            }
        }
    }

    /// Number of elements in this container `<= low`.
    pub fn rank(&self, low: u16) -> u32 {
        match self {
            Self::Array(v) => v.partition_point(|&x| x <= low) as u32,
            Self::Bitmap { words, .. } => count_range_in_words(words, 0, low),
            Self::Run(runs) => {
                let mut total = 0u32;
                for r in runs {
                    if r.start > low {
                        break;
                    }
                    let hi = r.end().min(low);
                    total += u32::from(hi - r.start) + 1;
                }
                total
            }
        }
    }

    /// Returns the 0-based `nth` smallest value in this container.
    pub fn select(&self, mut nth: u32) -> Option<u16> {
        match self {
            Self::Array(v) => v.get(nth as usize).copied(),
            Self::Bitmap { words, cardinality } => {
                if nth >= *cardinality {
                    return None;
                }
                for (w_idx, &word) in words.iter().enumerate() {
                    let ones = word.count_ones();
                    if nth < ones {
                        let mut w = word;
                        let mut rem = nth;
                        while rem > 0 {
                            w &= w - 1;
                            rem -= 1;
                        }
                        return Some(((w_idx as u16) << 6) + (w.trailing_zeros() as u16));
                    }
                    nth -= ones;
                }
                None
            }
            Self::Run(runs) => {
                for r in runs {
                    let len = r.len();
                    if nth < len {
                        return Some(r.start + (nth as u16));
                    }
                    nth -= len;
                }
                None
            }
        }
    }

    pub fn min_val(&self) -> Option<u16> {
        match self {
            Self::Array(v) => v.first().copied(),
            Self::Bitmap { words, .. } => {
                for (w_idx, &w) in words.iter().enumerate() {
                    if w != 0 {
                        return Some(((w_idx as u16) << 6) + (w.trailing_zeros() as u16));
                    }
                }
                None
            }
            Self::Run(runs) => runs.first().map(|r| r.start),
        }
    }

    pub fn max_val(&self) -> Option<u16> {
        match self {
            Self::Array(v) => v.last().copied(),
            Self::Bitmap { words, .. } => {
                for (w_idx, &w) in words.iter().enumerate().rev() {
                    if w != 0 {
                        return Some(((w_idx as u16) << 6) + (63 - w.leading_zeros() as u16));
                    }
                }
                None
            }
            Self::Run(runs) => runs.last().map(|r| r.end()),
        }
    }

    pub fn to_bitmap_words(&self) -> Box<[u64; BITMAP_WORDS]> {
        let mut words = Box::new([0u64; BITMAP_WORDS]);
        match self {
            Self::Array(vals) => {
                for &v in vals {
                    words[(v >> 6) as usize] |= 1u64 << (v & 63);
                }
            }
            Self::Bitmap { words: src, .. } => {
                words.copy_from_slice(src.as_ref());
            }
            Self::Run(runs) => {
                for &r in runs {
                    set_range_in_words(&mut words, r.start, r.end());
                }
            }
        }
        words
    }

    pub fn insert(&mut self, low: u16) -> bool {
        match self {
            Self::Array(vals) => match vals.binary_search(&low) {
                Ok(_) => false,
                Err(pos) => {
                    if vals.len() < MAX_ARRAY_LEN {
                        vals.insert(pos, low);
                    } else {
                        let mut words = Box::new([0u64; BITMAP_WORDS]);
                        for &v in vals.iter() {
                            words[(v >> 6) as usize] |= 1u64 << (v & 63);
                        }
                        words[(low >> 6) as usize] |= 1u64 << (low & 63);
                        let card = (vals.len() + 1) as u32;
                        *self = Self::Bitmap {
                            words,
                            cardinality: card,
                        };
                    }
                    true
                }
            },
            Self::Bitmap { words, cardinality } => {
                let w = &mut words[(low >> 6) as usize];
                let bit = 1u64 << (low & 63);
                if (*w & bit) != 0 {
                    false
                } else {
                    *w |= bit;
                    *cardinality += 1;
                    true
                }
            }
            Self::Run(runs) => {
                let pos = runs.partition_point(|r| r.start <= low);
                if pos > 0 && runs[pos - 1].contains(low) {
                    return false;
                }
                let merge_left = pos > 0 && u32::from(runs[pos - 1].end()) + 1 == u32::from(low);
                let merge_right =
                    pos < runs.len() && u32::from(low) + 1 == u32::from(runs[pos].start);
                match (merge_left, merge_right) {
                    (true, true) => {
                        let new_end = runs[pos].end();
                        let start = runs[pos - 1].start;
                        runs[pos - 1] = Run16::from_inclusive(start, new_end);
                        runs.remove(pos);
                    }
                    (true, false) => {
                        runs[pos - 1].len_minus_1 += 1;
                    }
                    (false, true) => {
                        let end = runs[pos].end();
                        runs[pos] = Run16::from_inclusive(low, end);
                    }
                    (false, false) => {
                        runs.insert(pos, Run16::new(low, 0));
                    }
                }
                true
            }
        }
    }

    /// Removes `low`. Returns `(was_present, is_now_empty)`.
    pub fn remove(&mut self, low: u16) -> (bool, bool) {
        match self {
            Self::Array(vals) => match vals.binary_search(&low) {
                Ok(pos) => {
                    vals.remove(pos);
                    (true, vals.is_empty())
                }
                Err(_) => (false, false),
            },
            Self::Bitmap { words, cardinality } => {
                let w = &mut words[(low >> 6) as usize];
                let bit = 1u64 << (low & 63);
                if (*w & bit) == 0 {
                    return (false, false);
                }
                *w &= !bit;
                *cardinality -= 1;
                if *cardinality == 0 {
                    return (true, true);
                }
                if (*cardinality as usize) <= MAX_ARRAY_LEN {
                    let arr = extract_words_to_array(words, *cardinality);
                    *self = Self::Array(arr);
                }
                (true, false)
            }
            Self::Run(runs) => {
                let pos = runs.partition_point(|r| r.start <= low);
                if pos == 0 || !runs[pos - 1].contains(low) {
                    return (false, false);
                }
                let r = runs[pos - 1];
                let end = r.end();
                if r.start == low && end == low {
                    runs.remove(pos - 1);
                } else if r.start == low {
                    runs[pos - 1] = Run16::from_inclusive(low + 1, end);
                } else if end == low {
                    runs[pos - 1] = Run16::from_inclusive(r.start, low - 1);
                } else {
                    runs[pos - 1] = Run16::from_inclusive(r.start, low - 1);
                    runs.insert(pos, Run16::from_inclusive(low + 1, end));
                }
                (true, runs.is_empty())
            }
        }
    }

    /// Re-encodes this container into the minimum-memory representation (`Array`, `Bitmap`, or `Run`).
    pub fn optimize(&mut self) {
        match self {
            Self::Array(vals) => {
                let k = vals.len();
                if k == 0 {
                    return;
                }
                let r = count_runs_in_array(vals);
                if 2 * r < k {
                    *self = Self::Run(extract_runs_from_array(vals));
                }
            }
            Self::Bitmap { words, cardinality } => {
                let k = *cardinality as usize;
                let r = count_runs_in_words(words);
                let run_bytes = 4 * r;
                let array_bytes = if k <= MAX_ARRAY_LEN {
                    2 * k
                } else {
                    usize::MAX
                };
                if r <= MAX_RUNS_OVER_BITMAP
                    && run_bytes < array_bytes
                    && run_bytes < BITMAP_WORDS * 8
                {
                    *self = Self::Run(extract_runs_from_words(words));
                } else if k <= MAX_ARRAY_LEN {
                    *self = Self::Array(extract_words_to_array(words, *cardinality));
                }
            }
            Self::Run(runs) => {
                let r = runs.len();
                let k = runs.iter().map(|x| x.len() as usize).sum::<usize>();
                if k <= MAX_ARRAY_LEN && 2 * r >= k {
                    let mut arr = Vec::with_capacity(k);
                    for run in runs.iter() {
                        for v in run.start..=run.end() {
                            arr.push(v);
                        }
                    }
                    *self = Self::Array(arr);
                } else if k > MAX_ARRAY_LEN && r > MAX_RUNS_OVER_BITMAP {
                    let words = Self::Run(runs.clone()).to_bitmap_words();
                    *self = Self::Bitmap {
                        words,
                        cardinality: k as u32,
                    };
                }
            }
        }
    }

    pub fn and(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => {
                let res = intersect_array_array(a, b);
                if res.is_empty() {
                    None
                } else {
                    Some(Self::Array(res))
                }
            }
            (Self::Array(a), Self::Bitmap { words, .. })
            | (Self::Bitmap { words, .. }, Self::Array(a)) => {
                let mut out = Vec::new();
                for &v in a {
                    if (words[(v >> 6) as usize] >> (v & 63)) & 1 != 0 {
                        out.push(v);
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(Self::Array(out))
                }
            }
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => {
                let mut out = Box::new([0u64; BITMAP_WORDS]);
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    let w = a[i] & b[i];
                    out[i] = w;
                    card += w.count_ones();
                }
                container_from_words(out, card)
            }
            (Self::Run(a), Self::Run(b)) => normalize_runs(intersect_run_run(a, b)),
            (Self::Run(runs), Self::Array(vals)) | (Self::Array(vals), Self::Run(runs)) => {
                let res = intersect_run_array(runs, vals);
                if res.is_empty() {
                    None
                } else {
                    Some(Self::Array(res))
                }
            }
            (Self::Run(runs), Self::Bitmap { words, .. })
            | (Self::Bitmap { words, .. }, Self::Run(runs)) => {
                let mut out = Box::new([0u64; BITMAP_WORDS]);
                let mut card = 0u32;
                for &r in runs {
                    let (w_lo, w_hi, first_mask, last_mask) = word_range_masks(r.start, r.end());
                    if w_lo == w_hi {
                        let w = words[w_lo] & first_mask & last_mask;
                        out[w_lo] |= w;
                    } else {
                        out[w_lo] |= words[w_lo] & first_mask;
                        for i in (w_lo + 1)..w_hi {
                            out[i] |= words[i];
                        }
                        out[w_hi] |= words[w_hi] & last_mask;
                    }
                }
                for &w in out.iter() {
                    card += w.count_ones();
                }
                container_from_words(out, card)
            }
        }
    }

    pub fn and_cardinality(&self, other: &Self) -> u32 {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => intersect_array_array_card(a, b),
            (Self::Array(a), Self::Bitmap { words, .. })
            | (Self::Bitmap { words, .. }, Self::Array(a)) => {
                let mut count = 0u32;
                for &v in a {
                    count += ((words[(v >> 6) as usize] >> (v & 63)) & 1) as u32;
                }
                count
            }
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => {
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    card += (a[i] & b[i]).count_ones();
                }
                card
            }
            (Self::Run(a), Self::Run(b)) => intersect_run_run_card(a, b),
            (Self::Run(runs), Self::Array(vals)) | (Self::Array(vals), Self::Run(runs)) => {
                intersect_run_array_card(runs, vals)
            }
            (Self::Run(runs), Self::Bitmap { words, .. })
            | (Self::Bitmap { words, .. }, Self::Run(runs)) => {
                let mut count = 0u32;
                for &r in runs {
                    count += count_range_in_words(words, r.start, r.end());
                }
                count
            }
        }
    }

    pub fn or(&self, other: &Self) -> Self {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => {
                let mut merged = Vec::with_capacity((a.len() + b.len()).min(MAX_ARRAY_LEN + 1));
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        Ordering::Less => {
                            merged.push(a[i]);
                            i += 1;
                        }
                        Ordering::Greater => {
                            merged.push(b[j]);
                            j += 1;
                        }
                        Ordering::Equal => {
                            merged.push(a[i]);
                            i += 1;
                            j += 1;
                        }
                    }
                    if merged.len() > MAX_ARRAY_LEN {
                        let mut words = Box::new([0u64; BITMAP_WORDS]);
                        for &v in &merged {
                            words[(v >> 6) as usize] |= 1u64 << (v & 63);
                        }
                        for &v in &a[i..] {
                            words[(v >> 6) as usize] |= 1u64 << (v & 63);
                        }
                        for &v in &b[j..] {
                            words[(v >> 6) as usize] |= 1u64 << (v & 63);
                        }
                        let card = bitmap_cardinality(&words);
                        return Self::Bitmap {
                            words,
                            cardinality: card,
                        };
                    }
                }
                merged.extend_from_slice(&a[i..]);
                merged.extend_from_slice(&b[j..]);
                if merged.len() > MAX_ARRAY_LEN {
                    let mut words = Box::new([0u64; BITMAP_WORDS]);
                    for &v in &merged {
                        words[(v >> 6) as usize] |= 1u64 << (v & 63);
                    }
                    let card = merged.len() as u32;
                    Self::Bitmap {
                        words,
                        cardinality: card,
                    }
                } else {
                    Self::Array(merged)
                }
            }
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => {
                let mut out = Box::new([0u64; BITMAP_WORDS]);
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    let w = a[i] | b[i];
                    out[i] = w;
                    card += w.count_ones();
                }
                Self::Bitmap {
                    words: out,
                    cardinality: card,
                }
            }
            (Self::Bitmap { words, cardinality }, Self::Array(vals))
            | (Self::Array(vals), Self::Bitmap { words, cardinality }) => {
                let mut out = words.clone();
                let mut card = *cardinality;
                for &v in vals {
                    let w = &mut out[(v >> 6) as usize];
                    let bit = 1u64 << (v & 63);
                    if (*w & bit) == 0 {
                        *w |= bit;
                        card += 1;
                    }
                }
                Self::Bitmap {
                    words: out,
                    cardinality: card,
                }
            }
            (Self::Run(a), Self::Run(b)) => {
                let mut combined = Vec::with_capacity(a.len() + b.len());
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    if a[i].start <= b[j].start {
                        combined.push(a[i]);
                        i += 1;
                    } else {
                        combined.push(b[j]);
                        j += 1;
                    }
                }
                combined.extend_from_slice(&a[i..]);
                combined.extend_from_slice(&b[j..]);
                let mut c = normalize_runs(combined).unwrap_or_else(|| Self::Run(Vec::new()));
                c.optimize();
                c
            }
            (Self::Run(runs), Self::Bitmap { words, .. })
            | (Self::Bitmap { words, .. }, Self::Run(runs)) => {
                let mut out = words.clone();
                for &r in runs {
                    set_range_in_words(&mut out, r.start, r.end());
                }
                let card = bitmap_cardinality(&out);
                Self::Bitmap {
                    words: out,
                    cardinality: card,
                }
            }
            (Self::Run(runs), Self::Array(vals)) | (Self::Array(vals), Self::Run(runs)) => {
                let mut out = Self::Run(runs.clone()).to_bitmap_words();
                for &v in vals {
                    out[(v >> 6) as usize] |= 1u64 << (v & 63);
                }
                let card = bitmap_cardinality(&out);
                let mut c =
                    container_from_words(out, card).unwrap_or_else(|| Self::Array(Vec::new()));
                c.optimize();
                c
            }
        }
    }

    pub fn and_not(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => {
                let mut out = Vec::with_capacity(a.len());
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        Ordering::Less => {
                            out.push(a[i]);
                            i += 1;
                        }
                        Ordering::Greater => j += 1,
                        Ordering::Equal => {
                            i += 1;
                            j += 1;
                        }
                    }
                }
                out.extend_from_slice(&a[i..]);
                if out.is_empty() {
                    None
                } else {
                    Some(Self::Array(out))
                }
            }
            (Self::Array(a), Self::Bitmap { words, .. }) => {
                let mut out = Vec::new();
                for &v in a {
                    if (words[(v >> 6) as usize] >> (v & 63)) & 1 == 0 {
                        out.push(v);
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(Self::Array(out))
                }
            }
            (Self::Array(a), Self::Run(runs)) => {
                let mut out = Vec::new();
                let (mut i, mut r_idx) = (0usize, 0usize);
                while i < a.len() {
                    while r_idx < runs.len() && runs[r_idx].end() < a[i] {
                        r_idx += 1;
                    }
                    if r_idx >= runs.len() || a[i] < runs[r_idx].start {
                        out.push(a[i]);
                    }
                    i += 1;
                }
                if out.is_empty() {
                    None
                } else {
                    Some(Self::Array(out))
                }
            }
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => {
                let mut out = Box::new([0u64; BITMAP_WORDS]);
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    let w = a[i] & !b[i];
                    out[i] = w;
                    card += w.count_ones();
                }
                container_from_words(out, card)
            }
            (Self::Bitmap { words, cardinality }, Self::Array(vals)) => {
                let mut out = words.clone();
                let mut card = *cardinality;
                for &v in vals {
                    let w = &mut out[(v >> 6) as usize];
                    let bit = 1u64 << (v & 63);
                    if (*w & bit) != 0 {
                        *w &= !bit;
                        card -= 1;
                    }
                }
                container_from_words(out, card)
            }
            (Self::Bitmap { words, .. }, Self::Run(runs)) => {
                let mut out = words.clone();
                for &r in runs {
                    clear_range_in_words(&mut out, r.start, r.end());
                }
                let card = bitmap_cardinality(&out);
                container_from_words(out, card)
            }
            (Self::Run(a), Self::Run(b)) => normalize_runs(diff_run_run(a, b)),
            (Self::Run(runs), Self::Array(vals)) => {
                let b_runs = extract_runs_from_array(vals);
                normalize_runs(diff_run_run(runs, &b_runs))
            }
            (Self::Run(runs), Self::Bitmap { words, .. }) => {
                let mut out = self.to_bitmap_words();
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    out[i] &= !words[i];
                    card += out[i].count_ones();
                }
                let mut res = container_from_words(out, card)?;
                if runs.len() <= 64 {
                    res.optimize();
                }
                Some(res)
            }
        }
    }

    pub fn xor(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Self::Array(a), Self::Array(b)) => {
                let mut out = Vec::with_capacity((a.len() + b.len()).min(MAX_ARRAY_LEN + 1));
                let (mut i, mut j) = (0usize, 0usize);
                while i < a.len() && j < b.len() {
                    match a[i].cmp(&b[j]) {
                        Ordering::Less => {
                            out.push(a[i]);
                            i += 1;
                        }
                        Ordering::Greater => {
                            out.push(b[j]);
                            j += 1;
                        }
                        Ordering::Equal => {
                            i += 1;
                            j += 1;
                        }
                    }
                }
                out.extend_from_slice(&a[i..]);
                out.extend_from_slice(&b[j..]);
                if out.is_empty() {
                    None
                } else if out.len() <= MAX_ARRAY_LEN {
                    Some(Self::Array(out))
                } else {
                    let mut words = Box::new([0u64; BITMAP_WORDS]);
                    for &v in &out {
                        words[(v >> 6) as usize] |= 1u64 << (v & 63);
                    }
                    Some(Self::Bitmap {
                        words,
                        cardinality: out.len() as u32,
                    })
                }
            }
            (Self::Bitmap { words: a, .. }, Self::Bitmap { words: b, .. }) => {
                let mut out = Box::new([0u64; BITMAP_WORDS]);
                let mut card = 0u32;
                for i in 0..BITMAP_WORDS {
                    let w = a[i] ^ b[i];
                    out[i] = w;
                    card += w.count_ones();
                }
                container_from_words(out, card)
            }
            (Self::Bitmap { words, cardinality }, Self::Array(vals))
            | (Self::Array(vals), Self::Bitmap { words, cardinality }) => {
                let mut out = words.clone();
                let mut card = *cardinality;
                for &v in vals {
                    let w = &mut out[(v >> 6) as usize];
                    let bit = 1u64 << (v & 63);
                    if (*w & bit) != 0 {
                        *w &= !bit;
                        card -= 1;
                    } else {
                        *w |= bit;
                        card += 1;
                    }
                }
                container_from_words(out, card)
            }
            (Self::Bitmap { words, .. }, Self::Run(runs))
            | (Self::Run(runs), Self::Bitmap { words, .. }) => {
                let mut out = words.clone();
                for &r in runs {
                    xor_range_in_words(&mut out, r.start, r.end());
                }
                let card = bitmap_cardinality(&out);
                container_from_words(out, card)
            }
            (Self::Run(a), Self::Run(b)) => {
                let mut left = diff_run_run(a, b);
                let right = diff_run_run(b, a);
                left.extend(right);
                left.sort_unstable_by_key(|r| r.start);
                normalize_runs(left)
            }
            (Self::Run(runs), Self::Array(vals)) | (Self::Array(vals), Self::Run(runs)) => {
                let mut out = Self::Run(runs.clone()).to_bitmap_words();
                for &v in vals {
                    out[(v >> 6) as usize] ^= 1u64 << (v & 63);
                }
                let card = bitmap_cardinality(&out);
                let mut res = container_from_words(out, card)?;
                res.optimize();
                Some(res)
            }
        }
    }
}

/// 3-Container Roaring Hybrid Compressed BitSet for `u32` document posting IDs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoaringBitSet {
    chunks: Vec<(u16, Container)>,
}

impl RoaringBitSet {
    #[inline]
    pub const fn new() -> Self {
        Self { chunks: Vec::new() }
    }

    #[inline]
    pub fn with_chunk_capacity(cap: usize) -> Self {
        Self {
            chunks: Vec::with_capacity(cap),
        }
    }

    /// Builds a compressed [`RoaringBitSet`] containing all values in `[0..n)` using `Run` containers.
    pub fn all_ones(n: u32) -> Self {
        if n == 0 {
            return Self::new();
        }
        Self::from_range(0..=(n - 1))
    }

    /// Builds a compressed [`RoaringBitSet`] containing every ID in `range` using `Run` containers.
    pub fn from_range(range: RangeInclusive<u32>) -> Self {
        let start = *range.start();
        let end = *range.end();
        if start > end {
            return Self::new();
        }
        let hi_start = (start >> 16) as u16;
        let hi_end = (end >> 16) as u16;
        let mut chunks = Vec::with_capacity((hi_end - hi_start) as usize + 1);
        for hi in hi_start..=hi_end {
            let lo_start = if hi == hi_start {
                (start & 0xFFFF) as u16
            } else {
                0
            };
            let lo_end = if hi == hi_end {
                (end & 0xFFFF) as u16
            } else {
                u16::MAX
            };
            chunks.push((
                hi,
                Container::Run(vec![Run16::from_inclusive(lo_start, lo_end)]),
            ));
        }
        Self { chunks }
    }

    /// Constructs a [`RoaringBitSet`] from a strictly or non-strictly ascending iterator of `u32` IDs.
    pub fn from_sorted_ids(ids: &[u32]) -> Self {
        let mut bs = Self::new();
        let mut idx = 0usize;
        while idx < ids.len() {
            let hi = (ids[idx] >> 16) as u16;
            let mut lows = Vec::new();
            let mut prev: Option<u16> = None;
            while idx < ids.len() && ((ids[idx] >> 16) as u16) == hi {
                let lo = (ids[idx] & 0xFFFF) as u16;
                if prev != Some(lo) {
                    lows.push(lo);
                    prev = Some(lo);
                }
                idx += 1;
            }
            let container = if lows.len() <= MAX_ARRAY_LEN {
                Container::Array(lows)
            } else {
                let mut words = Box::new([0u64; BITMAP_WORDS]);
                for &v in &lows {
                    words[(v >> 6) as usize] |= 1u64 << (v & 63);
                }
                Container::Bitmap {
                    words,
                    cardinality: lows.len() as u32,
                }
            };
            bs.chunks.push((hi, container));
        }
        bs
    }

    #[inline]
    pub fn insert(&mut self, id: u32) -> bool {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        match self.chunks.binary_search_by_key(&hi, |(k, _)| *k) {
            Ok(pos) => self.chunks[pos].1.insert(lo),
            Err(pos) => {
                self.chunks.insert(pos, (hi, Container::Array(vec![lo])));
                true
            }
        }
    }

    #[inline]
    pub fn remove(&mut self, id: u32) -> bool {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        match self.chunks.binary_search_by_key(&hi, |(k, _)| *k) {
            Ok(pos) => {
                let (removed, empty) = self.chunks[pos].1.remove(lo);
                if empty {
                    self.chunks.remove(pos);
                }
                removed
            }
            Err(_) => false,
        }
    }

    /// Inserts all IDs in `[start..=end_inclusive]`, using `Run` containers where optimal.
    pub fn insert_range(&mut self, start: u32, end_inclusive: u32) {
        if start > end_inclusive {
            return;
        }
        let range_bs = Self::from_range(start..=end_inclusive);
        self.or_assign(&range_bs);
    }

    #[inline]
    pub fn contains(&self, id: u32) -> bool {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        match self.chunks.binary_search_by_key(&hi, |(k, _)| *k) {
            Ok(pos) => self.chunks[pos].1.contains(lo),
            Err(_) => false,
        }
    }

    /// Optimizes every chunk container among `Array`, `Bitmap`, and `Run` for minimum memory.
    pub fn optimize(&mut self) {
        self.chunks.retain_mut(|(_, c)| {
            c.optimize();
            !c.is_empty()
        });
    }

    /// Spec alias for [`Self::optimize`].
    #[inline]
    pub fn run_optimize(&mut self) {
        self.optimize();
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    #[inline]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    #[inline]
    pub fn cardinality(&self) -> u64 {
        self.chunks
            .iter()
            .map(|(_, c)| u64::from(c.cardinality()))
            .sum()
    }

    #[inline]
    pub fn len(&self) -> u64 {
        self.cardinality()
    }

    /// Returns exact count of elements `<= id`.
    pub fn rank(&self, id: u32) -> u64 {
        let hi = (id >> 16) as u16;
        let lo = (id & 0xFFFF) as u16;
        let mut total = 0u64;
        for (k, c) in &self.chunks {
            match k.cmp(&hi) {
                Ordering::Less => total += u64::from(c.cardinality()),
                Ordering::Equal => {
                    total += u64::from(c.rank(lo));
                    break;
                }
                Ordering::Greater => break,
            }
        }
        total
    }

    /// Returns the 0-based `nth` smallest element, if present.
    pub fn select(&self, mut nth: u64) -> Option<u32> {
        for (k, c) in &self.chunks {
            let card = u64::from(c.cardinality());
            if nth < card {
                let lo = c.select(nth as u32)?;
                return Some((u32::from(*k) << 16) | u32::from(lo));
            }
            nth -= card;
        }
        None
    }

    pub fn min(&self) -> Option<u32> {
        let (hi, c) = self.chunks.first()?;
        c.min_val().map(|lo| (u32::from(*hi) << 16) | u32::from(lo))
    }

    pub fn max(&self) -> Option<u32> {
        let (hi, c) = self.chunks.last()?;
        c.max_val().map(|lo| (u32::from(*hi) << 16) | u32::from(lo))
    }

    pub fn container_kinds(&self) -> Vec<(u16, ContainerKind)> {
        self.chunks.iter().map(|(k, c)| (*k, c.kind())).collect()
    }

    /// Summarizes the container representation for `EXPLAIN ANALYZE` telemetry.
    pub fn container_summary(&self) -> String {
        if self.chunks.is_empty() {
            return "Roaring(Empty)".to_string();
        }
        let mut arrays = 0usize;
        let mut bitmaps = 0usize;
        let mut runs = 0usize;
        for (_, c) in &self.chunks {
            match c.kind() {
                ContainerKind::Array => arrays += 1,
                ContainerKind::Bitmap => bitmaps += 1,
                ContainerKind::Run => runs += 1,
            }
        }
        match (arrays > 0, bitmaps > 0, runs > 0) {
            (true, false, false) => "Roaring(Array)".to_string(),
            (false, true, false) => "Roaring(Bitmap)".to_string(),
            (false, false, true) => "Roaring(Run)".to_string(),
            _ => format!("Roaring(A:{arrays},B:{bitmaps},R:{runs})"),
        }
    }

    /// Returns total estimated memory footprint in bytes (struct + chunk buffers).
    pub fn memory_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.chunks.capacity() * std::mem::size_of::<(u16, Container)>()
            + self
                .chunks
                .iter()
                .map(|(_, c)| {
                    c.memory_bytes()
                        .saturating_sub(std::mem::size_of::<Container>())
                })
                .sum::<usize>()
    }

    /// Pairwise intersection (`self ∩ other`).
    pub fn and(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.chunks.len().min(other.chunks.len()));
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.chunks.len() && j < other.chunks.len() {
            let (ka, ref ca) = self.chunks[i];
            let (kb, ref cb) = other.chunks[j];
            match ka.cmp(&kb) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    if let Some(c) = ca.and(cb) {
                        out.push((ka, c));
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        Self { chunks: out }
    }

    /// Allocation-free intersection cardinality (`|self ∩ other|`).
    pub fn and_cardinality(&self, other: &Self) -> u64 {
        let mut total = 0u64;
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.chunks.len() && j < other.chunks.len() {
            let (ka, ref ca) = self.chunks[i];
            let (kb, ref cb) = other.chunks[j];
            match ka.cmp(&kb) {
                Ordering::Less => i += 1,
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    total += u64::from(ca.and_cardinality(cb));
                    i += 1;
                    j += 1;
                }
            }
        }
        total
    }

    #[inline]
    pub fn and_assign(&mut self, other: &Self) {
        *self = self.and(other);
    }

    /// Pairwise union (`self ∪ other`).
    pub fn or(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.chunks.len() + other.chunks.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.chunks.len() && j < other.chunks.len() {
            let (ka, ref ca) = self.chunks[i];
            let (kb, ref cb) = other.chunks[j];
            match ka.cmp(&kb) {
                Ordering::Less => {
                    out.push((ka, ca.clone()));
                    i += 1;
                }
                Ordering::Greater => {
                    out.push((kb, cb.clone()));
                    j += 1;
                }
                Ordering::Equal => {
                    out.push((ka, ca.or(cb)));
                    i += 1;
                    j += 1;
                }
            }
        }
        for (k, c) in &self.chunks[i..] {
            out.push((*k, c.clone()));
        }
        for (k, c) in &other.chunks[j..] {
            out.push((*k, c.clone()));
        }
        Self { chunks: out }
    }

    #[inline]
    pub fn or_assign(&mut self, other: &Self) {
        *self = self.or(other);
    }

    /// Pairwise difference (`self \ other`).
    pub fn and_not(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.chunks.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.chunks.len() && j < other.chunks.len() {
            let (ka, ref ca) = self.chunks[i];
            let (kb, ref cb) = other.chunks[j];
            match ka.cmp(&kb) {
                Ordering::Less => {
                    out.push((ka, ca.clone()));
                    i += 1;
                }
                Ordering::Greater => j += 1,
                Ordering::Equal => {
                    if let Some(c) = ca.and_not(cb) {
                        out.push((ka, c));
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        for (k, c) in &self.chunks[i..] {
            out.push((*k, c.clone()));
        }
        Self { chunks: out }
    }

    #[inline]
    pub fn and_not_assign(&mut self, other: &Self) {
        *self = self.and_not(other);
    }

    /// Pairwise symmetric difference (`self ⊕ other`).
    pub fn xor(&self, other: &Self) -> Self {
        let mut out = Vec::with_capacity(self.chunks.len() + other.chunks.len());
        let (mut i, mut j) = (0usize, 0usize);
        while i < self.chunks.len() && j < other.chunks.len() {
            let (ka, ref ca) = self.chunks[i];
            let (kb, ref cb) = other.chunks[j];
            match ka.cmp(&kb) {
                Ordering::Less => {
                    out.push((ka, ca.clone()));
                    i += 1;
                }
                Ordering::Greater => {
                    out.push((kb, cb.clone()));
                    j += 1;
                }
                Ordering::Equal => {
                    if let Some(c) = ca.xor(cb) {
                        out.push((ka, c));
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        for (k, c) in &self.chunks[i..] {
            out.push((*k, c.clone()));
        }
        for (k, c) in &other.chunks[j..] {
            out.push((*k, c.clone()));
        }
        Self { chunks: out }
    }

    #[inline]
    pub fn xor_assign(&mut self, other: &Self) {
        *self = self.xor(other);
    }

    /// Multi-way intersection sorted by ascending cardinality with immediate empty short-circuit.
    pub fn intersect_many(sets: &[&Self]) -> Self {
        if sets.is_empty() {
            return Self::new();
        }
        let mut ordered: Vec<&Self> = sets.to_vec();
        ordered.sort_by_key(|s| s.cardinality());
        if ordered[0].is_empty() {
            return Self::new();
        }
        let mut acc = ordered[0].clone();
        for s in &ordered[1..] {
            if acc.is_empty() {
                break;
            }
            acc = acc.and(s);
        }
        acc
    }

    /// Multi-way union over a slice of Roaring bitsets.
    pub fn union_many(sets: &[&Self]) -> Self {
        let mut acc = Self::new();
        for s in sets {
            if !s.is_empty() {
                acc = acc.or(s);
            }
        }
        acc
    }

    /// Branchless ascending iterator using `trailing_zeros()` + `word &= word - 1`.
    pub fn iter(&self) -> RoaringIter<'_> {
        let mut it = RoaringIter {
            chunks: &self.chunks,
            chunk_idx: 0,
            high_prefix: 0,
            state: ChunkIterState::Done,
        };
        it.advance_chunk();
        it
    }

    pub fn to_vec(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.cardinality() as usize);
        out.extend(self.iter());
        out
    }
}

impl FromIterator<u32> for RoaringBitSet {
    fn from_iter<T: IntoIterator<Item = u32>>(iter: T) -> Self {
        let mut bs = Self::new();
        for id in iter {
            bs.insert(id);
        }
        bs
    }
}

enum ChunkIterState<'a> {
    Done,
    Array {
        slice: &'a [u16],
        idx: usize,
    },
    Bitmap {
        words: &'a [u64; BITMAP_WORDS],
        word_idx: usize,
        current_word: u64,
    },
    Run {
        runs: &'a [Run16],
        run_idx: usize,
        cur: u32,
        end: u32,
    },
}

/// Fast ascending iterator over a [`RoaringBitSet`].
pub struct RoaringIter<'a> {
    chunks: &'a [(u16, Container)],
    chunk_idx: usize,
    high_prefix: u32,
    state: ChunkIterState<'a>,
}

impl<'a> RoaringIter<'a> {
    fn advance_chunk(&mut self) -> bool {
        if self.chunk_idx >= self.chunks.len() {
            self.state = ChunkIterState::Done;
            return false;
        }
        let (hi, ref container) = self.chunks[self.chunk_idx];
        self.chunk_idx += 1;
        self.high_prefix = u32::from(hi) << 16;
        self.state = match container {
            Container::Array(vals) => ChunkIterState::Array {
                slice: vals.as_slice(),
                idx: 0,
            },
            Container::Bitmap { words, .. } => ChunkIterState::Bitmap {
                words,
                word_idx: 0,
                current_word: words[0],
            },
            Container::Run(runs) => {
                if let Some(&first) = runs.first() {
                    ChunkIterState::Run {
                        runs: runs.as_slice(),
                        run_idx: 0,
                        cur: u32::from(first.start),
                        end: u32::from(first.end()),
                    }
                } else {
                    ChunkIterState::Done
                }
            }
        };
        true
    }
}

impl Iterator for RoaringIter<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        loop {
            match &mut self.state {
                ChunkIterState::Done => return None,
                ChunkIterState::Array { slice, idx } => {
                    if *idx < slice.len() {
                        let lo = slice[*idx];
                        *idx += 1;
                        return Some(self.high_prefix | u32::from(lo));
                    }
                    if !self.advance_chunk() {
                        return None;
                    }
                }
                ChunkIterState::Bitmap {
                    words,
                    word_idx,
                    current_word,
                } => {
                    while *current_word == 0 {
                        *word_idx += 1;
                        if *word_idx >= BITMAP_WORDS {
                            break;
                        }
                        *current_word = words[*word_idx];
                    }
                    if *current_word != 0 {
                        let tz = current_word.trailing_zeros();
                        *current_word &= *current_word - 1;
                        let lo = ((*word_idx as u32) << 6) | tz;
                        return Some(self.high_prefix | lo);
                    }
                    if !self.advance_chunk() {
                        return None;
                    }
                }
                ChunkIterState::Run {
                    runs,
                    run_idx,
                    cur,
                    end,
                } => {
                    if *cur <= *end {
                        let lo = *cur;
                        *cur += 1;
                        return Some(self.high_prefix | lo);
                    }
                    *run_idx += 1;
                    if *run_idx < runs.len() {
                        let r = runs[*run_idx];
                        *cur = u32::from(r.start);
                        *end = u32::from(r.end());
                        continue;
                    }
                    if !self.advance_chunk() {
                        return None;
                    }
                }
            }
        }
    }
}

impl std::iter::FusedIterator for RoaringIter<'_> {}

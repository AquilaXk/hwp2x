//! Lock-free `#[repr(C, align(64))]` Structure-of-Arrays (SoA) glyph metrics &
//! bounding-box arena with bit-packed `(font_slot:12 | gid:20)` cache keys.
//!
//! Designed for zero-contention multi-threaded line breaking and glyph layout:
//! - Bit-packed 32-bit [`GlyphKey`] encodes up to 4,096 font slots and 1,048,576 glyph IDs.
//! - Separate contiguous atomic SoA arrays keep hot `advance_x` lookups isolated from
//!   bounding-box arrays in CPU L1 cache.
//! - Two-phase Release/Acquire publication (`EMPTY -> WRITING -> READY`) guarantees
//!   readers never observe torn multi-field updates using 100% safe, lock-free Rust.
//! - Cache-line-aligned (`align(64)`) counters eliminate false sharing across worker threads.
//!
//! 100% pure Rust, zero `unsafe`, and fully WASM-safe.

use std::hint::spin_loop;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Maximum number of font slots representable in the 12-bit slot field (`0..=4095`).
pub const MAX_FONT_SLOTS: u16 = 1 << 12;
/// Maximum glyph ID representable in the 20-bit GID field (`0..=1_048_575`).
pub const MAX_GLYPH_ID: u32 = (1 << 20) - 1;
/// Minimum power-of-two capacity of a [`GlyphMetricsArena`].
pub const MIN_ARENA_CAPACITY: usize = 64;
/// Default power-of-two capacity (65,536 entries).
pub const DEFAULT_ARENA_CAPACITY: usize = 65_536;

/// Bitflag indicating the glyph has non-empty vector outline contours.
pub const GLYPH_FLAG_HAS_OUTLINE: u16 = 1 << 0;
/// Bitflag indicating the glyph is whitespace / empty outline (zero bbox).
pub const GLYPH_FLAG_EMPTY: u16 = 1 << 1;
/// Bitflag indicating vertical layout advance metrics (`advance_y`) are populated.
pub const GLYPH_FLAG_VERTICAL_METRICS: u16 = 1 << 2;

const STATE_EMPTY: u64 = 0;
const STATE_WRITING: u64 = 1;
const STATE_READY_TAG: u64 = 2;
const STATE_TAG_MASK: u64 = 0b11;

/// Bit-packed 32-bit glyph cache key: `(font_slot:12 | gid:20)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct GlyphKey(u32);

impl GlyphKey {
    /// Construct a validated bit-packed key for `font_slot < 4096` and `gid <= 0xFFFFF`.
    #[inline]
    pub const fn try_new(font_slot: u16, gid: u32) -> Option<Self> {
        if font_slot >= MAX_FONT_SLOTS || gid > MAX_GLYPH_ID {
            return None;
        }
        Some(Self(((font_slot as u32) << 20) | gid))
    }

    /// Construct a bit-packed key, masking `font_slot` to 12 bits and `gid` to 20 bits.
    #[inline]
    pub const fn new_masked(font_slot: u16, gid: u32) -> Self {
        let slot = (font_slot as u32) & 0x0FFF;
        let g = gid & MAX_GLYPH_ID;
        Self((slot << 20) | g)
    }

    /// Construct directly from raw packed `u32`.
    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    /// Raw packed 32-bit representation `(font_slot << 20) | gid`.
    #[inline]
    pub const fn as_raw(self) -> u32 {
        self.0
    }

    /// Extract the 12-bit font slot index (`0..=4095`).
    #[inline]
    pub const fn font_slot(self) -> u16 {
        (self.0 >> 20) as u16
    }

    /// Extract the 20-bit glyph ID (`0..=1_048_575`).
    #[inline]
    pub const fn gid(self) -> u32 {
        self.0 & MAX_GLYPH_ID
    }
}

/// Cache-line-aligned glyph metrics & bounding-box value returned by [`GlyphMetricsArena`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C, align(64))]
pub struct GlyphMetrics {
    pub advance_x: f32,
    pub advance_y: f32,
    pub lsb: f32,
    pub bbox_min_x: f32,
    pub bbox_min_y: f32,
    pub bbox_max_x: f32,
    pub bbox_max_y: f32,
    pub units_per_em: u16,
    pub flags: u16,
}

impl Default for GlyphMetrics {
    fn default() -> Self {
        Self {
            advance_x: 0.0,
            advance_y: 0.0,
            lsb: 0.0,
            bbox_min_x: 0.0,
            bbox_min_y: 0.0,
            bbox_max_x: 0.0,
            bbox_max_y: 0.0,
            units_per_em: 1000,
            flags: GLYPH_FLAG_EMPTY,
        }
    }
}

impl GlyphMetrics {
    /// Construct metrics from design-unit advance, left-side-bearing, and optional bounding box.
    #[inline]
    pub const fn new(
        advance_x: f32,
        advance_y: f32,
        lsb: f32,
        bbox: Option<[f32; 4]>,
        units_per_em: u16,
    ) -> Self {
        match bbox {
            Some([min_x, min_y, max_x, max_y]) => Self {
                advance_x,
                advance_y,
                lsb,
                bbox_min_x: min_x,
                bbox_min_y: min_y,
                bbox_max_x: max_x,
                bbox_max_y: max_y,
                units_per_em,
                flags: GLYPH_FLAG_HAS_OUTLINE,
            },
            None => Self {
                advance_x,
                advance_y,
                lsb,
                bbox_min_x: 0.0,
                bbox_min_y: 0.0,
                bbox_max_x: 0.0,
                bbox_max_y: 0.0,
                units_per_em,
                flags: GLYPH_FLAG_EMPTY,
            },
        }
    }

    /// Return `[min_x, min_y, max_x, max_y]` if the glyph carries a non-empty outline bbox.
    #[inline]
    pub const fn bbox(&self) -> Option<[f32; 4]> {
        if (self.flags & GLYPH_FLAG_HAS_OUTLINE) != 0 {
            Some([
                self.bbox_min_x,
                self.bbox_min_y,
                self.bbox_max_x,
                self.bbox_max_y,
            ])
        } else {
            None
        }
    }

    /// Scale horizontal advance to pixel units for `font_size_px`.
    #[inline]
    pub fn advance_x_px(&self, font_size_px: f64) -> f64 {
        let upem = f64::from(self.units_per_em.max(1));
        f64::from(self.advance_x) * (font_size_px / upem)
    }
}

/// Snapshot of runtime statistics from a [`GlyphMetricsArena`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArenaStats {
    pub capacity: usize,
    pub occupied: u64,
    pub hits: u64,
    pub misses: u64,
    pub insertions: u64,
    pub table_full_drops: u64,
}

impl ArenaStats {
    /// Current load factor in `[0.0, 1.0]`.
    pub fn load_factor(&self) -> f64 {
        if self.capacity == 0 {
            0.0
        } else {
            (self.occupied as f64) / (self.capacity as f64)
        }
    }

    /// Cache hit ratio in `[0.0, 1.0]`.
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            (self.hits as f64) / (total as f64)
        }
    }
}

/// Cache-line padded atomic counter preventing false sharing across threads.
#[repr(C, align(64))]
struct CacheLineCounter {
    value: AtomicU64,
}

impl CacheLineCounter {
    const fn new(v: u64) -> Self {
        Self {
            value: AtomicU64::new(v),
        }
    }

    #[inline]
    fn inc(&self) {
        self.value.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    fn load(&self) -> u64 {
        self.value.load(Ordering::Relaxed)
    }

    #[inline]
    fn reset(&mut self) {
        *self.value.get_mut() = 0;
    }
}

/// Lock-free `#[repr(C, align(64))]` SoA glyph metrics & bounding-box arena.
///
/// Safe to share across threads via `Arc<GlyphMetricsArena>` with zero mutex contention.
#[repr(C, align(64))]
pub struct GlyphMetricsArena {
    capacity: usize,
    mask: usize,
    max_probe: usize,
    // Separate contiguous SoA slabs
    states: Box<[AtomicU64]>,
    advance_x: Box<[AtomicU32]>,
    advance_y: Box<[AtomicU32]>,
    lsb: Box<[AtomicU32]>,
    bbox_min_x: Box<[AtomicU32]>,
    bbox_min_y: Box<[AtomicU32]>,
    bbox_max_x: Box<[AtomicU32]>,
    bbox_max_y: Box<[AtomicU32]>,
    meta: Box<[AtomicU32]>,
    // Cache-line isolated telemetry counters
    occupied: CacheLineCounter,
    hits: CacheLineCounter,
    misses: CacheLineCounter,
    insertions: CacheLineCounter,
    table_full_drops: CacheLineCounter,
}

// Compile-time guarantees for 64-byte cache-line alignment and thread safety.
const _: () = {
    assert!(core::mem::align_of::<GlyphMetricsArena>() == 64);
    assert!(core::mem::align_of::<GlyphMetrics>() == 64);
    assert!(core::mem::align_of::<CacheLineCounter>() == 64);
};

impl Default for GlyphMetricsArena {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_ARENA_CAPACITY)
    }
}

impl GlyphMetricsArena {
    /// Allocate a new lock-free SoA arena rounded up to the next power of two (`>= 64`).
    pub fn with_capacity(requested_capacity: usize) -> Self {
        let capacity = requested_capacity
            .max(MIN_ARENA_CAPACITY)
            .next_power_of_two();
        let mask = capacity - 1;
        let max_probe = capacity.min(256);

        let alloc_u64 =
            || -> Box<[AtomicU64]> { (0..capacity).map(|_| AtomicU64::new(STATE_EMPTY)).collect() };
        let alloc_u32 =
            || -> Box<[AtomicU32]> { (0..capacity).map(|_| AtomicU32::new(0)).collect() };

        Self {
            capacity,
            mask,
            max_probe,
            states: alloc_u64(),
            advance_x: alloc_u32(),
            advance_y: alloc_u32(),
            lsb: alloc_u32(),
            bbox_min_x: alloc_u32(),
            bbox_min_y: alloc_u32(),
            bbox_max_x: alloc_u32(),
            bbox_max_y: alloc_u32(),
            meta: alloc_u32(),
            occupied: CacheLineCounter::new(0),
            hits: CacheLineCounter::new(0),
            misses: CacheLineCounter::new(0),
            insertions: CacheLineCounter::new(0),
            table_full_drops: CacheLineCounter::new(0),
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Lock-free lookup of full [`GlyphMetrics`] for bit-packed `key`.
    pub fn get(&self, key: GlyphKey) -> Option<GlyphMetrics> {
        let idx = self.probe_slot(key)?;
        let meta_packed = self.meta[idx].load(Ordering::Relaxed);
        Some(GlyphMetrics {
            advance_x: f32::from_bits(self.advance_x[idx].load(Ordering::Relaxed)),
            advance_y: f32::from_bits(self.advance_y[idx].load(Ordering::Relaxed)),
            lsb: f32::from_bits(self.lsb[idx].load(Ordering::Relaxed)),
            bbox_min_x: f32::from_bits(self.bbox_min_x[idx].load(Ordering::Relaxed)),
            bbox_min_y: f32::from_bits(self.bbox_min_y[idx].load(Ordering::Relaxed)),
            bbox_max_x: f32::from_bits(self.bbox_max_x[idx].load(Ordering::Relaxed)),
            bbox_max_y: f32::from_bits(self.bbox_max_y[idx].load(Ordering::Relaxed)),
            units_per_em: (meta_packed >> 16) as u16,
            flags: (meta_packed & 0xFFFF) as u16,
        })
    }

    /// Cache-friendly hot-path SoA lookup reading ONLY `states` and `advance_x`
    /// without touching bounding-box slabs.
    #[inline]
    pub fn get_advance_x(&self, key: GlyphKey) -> Option<f32> {
        let idx = self.probe_slot(key)?;
        Some(f32::from_bits(self.advance_x[idx].load(Ordering::Relaxed)))
    }

    /// SoA lookup reading ONLY bounding-box slabs (`bbox_min_x..bbox_max_y`) and `meta`.
    pub fn get_bbox(&self, key: GlyphKey) -> Option<Option<[f32; 4]>> {
        let idx = self.probe_slot(key)?;
        let flags = (self.meta[idx].load(Ordering::Relaxed) & 0xFFFF) as u16;
        if (flags & GLYPH_FLAG_HAS_OUTLINE) == 0 {
            return Some(None);
        }
        Some(Some([
            f32::from_bits(self.bbox_min_x[idx].load(Ordering::Relaxed)),
            f32::from_bits(self.bbox_min_y[idx].load(Ordering::Relaxed)),
            f32::from_bits(self.bbox_max_x[idx].load(Ordering::Relaxed)),
            f32::from_bits(self.bbox_max_y[idx].load(Ordering::Relaxed)),
        ]))
    }

    /// Batch SoA lookup for horizontal advances across a run of glyphs.
    pub fn get_advances_batch(&self, keys: &[GlyphKey], out: &mut [Option<f32>]) {
        let n = keys.len().min(out.len());
        for i in 0..n {
            out[i] = self.get_advance_x(keys[i]);
        }
    }

    /// Lock-free insert of `metrics` under bit-packed `key`.
    ///
    /// Returns `true` if `key` is now present in the arena (either newly inserted or already
    /// populated by a racing thread), or `false` if the probe window was exhausted.
    pub fn insert(&self, key: GlyphKey, metrics: GlyphMetrics) -> bool {
        let ready_state = encode_ready_state(key);
        let mut idx = hash_key(key) & self.mask;

        for _ in 0..self.max_probe {
            let mut st = self.states[idx].load(Ordering::Acquire);

            // If another thread is mid-write on this exact slot, wait until published.
            let mut spins = 0u32;
            while st == STATE_WRITING {
                if spins < 128 {
                    spin_loop();
                } else {
                    #[cfg(not(target_arch = "wasm32"))]
                    std::thread::yield_now();
                    #[cfg(target_arch = "wasm32")]
                    spin_loop();
                }
                st = self.states[idx].load(Ordering::Acquire);
                spins = spins.saturating_add(1);
            }

            if st == ready_state {
                // Already inserted by another thread (idempotent deduplication).
                return true;
            }

            if st == STATE_EMPTY {
                match self.states[idx].compare_exchange(
                    STATE_EMPTY,
                    STATE_WRITING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => {
                        // Exclusive writer ownership of slot `idx`: populate all SoA fields.
                        self.advance_x[idx].store(metrics.advance_x.to_bits(), Ordering::Relaxed);
                        self.advance_y[idx].store(metrics.advance_y.to_bits(), Ordering::Relaxed);
                        self.lsb[idx].store(metrics.lsb.to_bits(), Ordering::Relaxed);
                        self.bbox_min_x[idx].store(metrics.bbox_min_x.to_bits(), Ordering::Relaxed);
                        self.bbox_min_y[idx].store(metrics.bbox_min_y.to_bits(), Ordering::Relaxed);
                        self.bbox_max_x[idx].store(metrics.bbox_max_x.to_bits(), Ordering::Relaxed);
                        self.bbox_max_y[idx].store(metrics.bbox_max_y.to_bits(), Ordering::Relaxed);
                        let meta_packed =
                            (u32::from(metrics.units_per_em) << 16) | u32::from(metrics.flags);
                        self.meta[idx].store(meta_packed, Ordering::Relaxed);

                        // Release publication makes all preceding Relaxed stores visible to
                        // any reader performing an Acquire load of `states[idx]`.
                        self.states[idx].store(ready_state, Ordering::Release);
                        self.occupied.inc();
                        self.insertions.inc();
                        return true;
                    }
                    Err(observed) => {
                        let mut cur = observed;
                        let mut inner_spins = 0u32;
                        while cur == STATE_WRITING {
                            if inner_spins < 128 {
                                spin_loop();
                            } else {
                                #[cfg(not(target_arch = "wasm32"))]
                                std::thread::yield_now();
                                #[cfg(target_arch = "wasm32")]
                                spin_loop();
                            }
                            cur = self.states[idx].load(Ordering::Acquire);
                            inner_spins = inner_spins.saturating_add(1);
                        }
                        if cur == ready_state {
                            return true;
                        }
                    }
                }
            }

            idx = (idx + 1) & self.mask;
        }

        self.table_full_drops.inc();
        false
    }

    /// Lock-free cache-aside lookup: returns cached [`GlyphMetrics`] or computes and caches it.
    pub fn get_or_insert_with<F>(&self, key: GlyphKey, compute: F) -> GlyphMetrics
    where
        F: FnOnce() -> GlyphMetrics,
    {
        if let Some(existing) = self.get(key) {
            return existing;
        }
        let metrics = compute();
        let _ = self.insert(key, metrics);
        metrics
    }

    /// Extract metrics directly from a `ttf_parser::Face` for `(font_slot, gid)` and cache them.
    pub fn insert_from_ttf_face(
        &self,
        font_slot: u16,
        face: &ttf_parser::Face<'_>,
        gid: u16,
    ) -> Option<GlyphMetrics> {
        let key = GlyphKey::try_new(font_slot, u32::from(gid))?;
        let glyph_id = ttf_parser::GlyphId(gid);
        let units_per_em = face.units_per_em().max(1);
        let advance_x = f32::from(face.glyph_hor_advance(glyph_id).unwrap_or(0));
        let advance_y = f32::from(face.glyph_ver_advance(glyph_id).unwrap_or(0));
        let lsb = f32::from(face.glyph_hor_side_bearing(glyph_id).unwrap_or(0));
        let bbox = face.glyph_bounding_box(glyph_id).map(|bb| {
            [
                f32::from(bb.x_min),
                f32::from(bb.y_min),
                f32::from(bb.x_max),
                f32::from(bb.y_max),
            ]
        });
        let mut metrics = GlyphMetrics::new(advance_x, advance_y, lsb, bbox, units_per_em);
        if face.glyph_ver_advance(glyph_id).is_some() {
            metrics.flags |= GLYPH_FLAG_VERTICAL_METRICS;
        }
        let _ = self.insert(key, metrics);
        Some(metrics)
    }

    /// Reset all slots and telemetry counters (requires exclusive `&mut self`).
    pub fn clear(&mut self) {
        for slot in self.states.iter_mut() {
            *slot.get_mut() = STATE_EMPTY;
        }
        self.occupied.reset();
        self.hits.reset();
        self.misses.reset();
        self.insertions.reset();
        self.table_full_drops.reset();
    }

    /// Snapshot current occupancy and hit/miss statistics.
    pub fn stats(&self) -> ArenaStats {
        ArenaStats {
            capacity: self.capacity,
            occupied: self.occupied.load(),
            hits: self.hits.load(),
            misses: self.misses.load(),
            insertions: self.insertions.load(),
            table_full_drops: self.table_full_drops.load(),
        }
    }

    #[inline]
    fn probe_slot(&self, key: GlyphKey) -> Option<usize> {
        let ready_state = encode_ready_state(key);
        let mut idx = hash_key(key) & self.mask;

        for _ in 0..self.max_probe {
            let mut st = self.states[idx].load(Ordering::Acquire);
            if st == ready_state {
                self.hits.inc();
                return Some(idx);
            }
            if st == STATE_EMPTY {
                self.misses.inc();
                return None;
            }
            if st == STATE_WRITING {
                let mut spins = 0u32;
                while st == STATE_WRITING && spins < 64 {
                    spin_loop();
                    st = self.states[idx].load(Ordering::Acquire);
                    spins += 1;
                }
                if st == ready_state {
                    self.hits.inc();
                    return Some(idx);
                }
            }
            debug_assert!(st == STATE_WRITING || (st & STATE_TAG_MASK) == STATE_READY_TAG);
            idx = (idx + 1) & self.mask;
        }

        self.misses.inc();
        None
    }
}

#[inline]
const fn encode_ready_state(key: GlyphKey) -> u64 {
    ((key.as_raw() as u64) << 2) | STATE_READY_TAG
}

/// Fast avalanche mix hash for bit-packed 32-bit `(font_slot:12 | gid:20)` keys.
#[inline]
const fn hash_key(key: GlyphKey) -> usize {
    let mut x = key.as_raw();
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x as usize
}

//! Bit-packed Arena Shared Vector Outline Cache (`outline_cache`).
//!
//! Content-addressed geometry deduplication backed by streaming 64-bit FNV-1a hashing
//! and a contiguous flat `PathVerb` slab. Repeated CAD block instances, chart data-point
//! markers, and glyph outlines across multi-page documents share a single immutable
//! geometry slice via compact bit-packed [`OutlineHandle`] identifiers.
//!
//! 100% safe Rust (zero `unsafe`, zero `std::time`), deterministic, and WASM-compatible.

use crate::paint::{PathCmd, PathVerb, VectorPath};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Standard 64-bit FNV-1a offset basis.
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// Standard 64-bit FNV-1a prime.
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

/// Default coordinate quantization scale (`10_000.0` => `0.0001 px` deterministic grid).
pub const DEFAULT_QUANTIZE_SCALE: f64 = 10_000.0;

/// Bit flags packed into bits `60..64` of [`OutlineHandle`].
pub struct OutlineFlags;

impl OutlineFlags {
    /// Outline contains at least one quadratic or cubic Bezier curve.
    pub const HAS_CURVES: u8 = 0b0001;
    /// Outline contains at least one `Close` verb.
    pub const IS_CLOSED: u8 = 0b0010;
    /// Outline was translation-normalized to `(0, 0)` bounding-box origin before interning.
    pub const TRANSLATION_NORMALIZED: u8 = 0b0100;
    /// Outline represents a glyph or repeated symbol/marker geometry.
    pub const SYMBOL_OR_GLYPH: u8 = 0b1000;
}

/// Compact 64-bit bit-packed handle to a deduplicated outline stored in [`OutlineCache`]
/// or [`FrozenOutlineArena`].
///
/// Bit layout (LSB to MSB):
/// - `0..32`  (32 bits): arena entry index (`u32`)
/// - `32..48` (16 bits): saturated verb count hint (`u16`)
/// - `48..60` (12 bits): low 12 bits of geometry FNV-1a hash (fast tag filter)
/// - `60..64` (4 bits):  [`OutlineFlags`] bitfield
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct OutlineHandle(pub u64);

impl OutlineHandle {
    const INDEX_MASK: u64 = 0x0000_0000_FFFF_FFFF;
    const VERB_SHIFT: u32 = 32;
    const VERB_MASK: u64 = 0xFFFF;
    const TAG_SHIFT: u32 = 48;
    const TAG_MASK: u64 = 0x0FFF;
    const FLAGS_SHIFT: u32 = 60;
    const FLAGS_MASK: u64 = 0x0F;

    /// Pack arena index, verb count, geometry hash tag, and flags into one `u64`.
    #[inline]
    pub const fn pack(index: u32, verb_count: usize, hash: u64, flags: u8) -> Self {
        let clamped_verbs = if verb_count > u16::MAX as usize {
            u16::MAX as u64
        } else {
            verb_count as u64
        };
        let tag = (hash ^ (hash >> 32)) & Self::TAG_MASK;
        let fl = (flags as u64) & Self::FLAGS_MASK;
        let packed = (index as u64)
            | (clamped_verbs << Self::VERB_SHIFT)
            | (tag << Self::TAG_SHIFT)
            | (fl << Self::FLAGS_SHIFT);
        Self(packed)
    }

    /// Arena entry index (`0..u32::MAX`).
    #[inline]
    pub const fn index(self) -> u32 {
        (self.0 & Self::INDEX_MASK) as u32
    }

    /// Saturated verb count stored inline for O(1) complexity checks without dereferencing.
    #[inline]
    pub const fn verb_count_hint(self) -> u16 {
        ((self.0 >> Self::VERB_SHIFT) & Self::VERB_MASK) as u16
    }

    /// 12-bit FNV-1a fingerprint tag.
    #[inline]
    pub const fn hash_tag(self) -> u16 {
        ((self.0 >> Self::TAG_SHIFT) & Self::TAG_MASK) as u16
    }

    /// 4-bit [`OutlineFlags`] bitfield.
    #[inline]
    pub const fn flags(self) -> u8 {
        ((self.0 >> Self::FLAGS_SHIFT) & Self::FLAGS_MASK) as u8
    }

    /// Returns `true` if the cached outline contains quadratic or cubic Bezier curves.
    #[inline]
    pub const fn has_curves(self) -> bool {
        (self.flags() & OutlineFlags::HAS_CURVES) != 0
    }

    /// Returns `true` if the cached outline contains a `Close` verb.
    #[inline]
    pub const fn is_closed(self) -> bool {
        (self.flags() & OutlineFlags::IS_CLOSED) != 0
    }

    /// Returns `true` if the cached outline was origin-normalized before interning.
    #[inline]
    pub const fn is_normalized(self) -> bool {
        (self.flags() & OutlineFlags::TRANSLATION_NORMALIZED) != 0
    }

    /// Returns `true` if the cached outline was tagged as a glyph or symbol marker.
    #[inline]
    pub const fn is_symbol_or_glyph(self) -> bool {
        (self.flags() & OutlineFlags::SYMBOL_OR_GLYPH) != 0
    }

    /// Raw packed `u64` representation.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Telemetry counters reported by [`OutlineCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutlineCacheStats {
    pub unique_outlines: usize,
    pub total_interns: usize,
    pub cache_hits: usize,
    pub cache_misses: usize,
    pub total_slab_verbs: usize,
    pub deduplicated_verbs_saved: usize,
    pub lookup_count: usize,
}

impl OutlineCacheStats {
    /// Cache hit ratio in `[0.0, 1.0]`.
    pub fn hit_ratio(&self) -> f64 {
        if self.total_interns == 0 {
            0.0
        } else {
            self.cache_hits as f64 / self.total_interns as f64
        }
    }
}

/// Metadata entry for one unique outline inside the contiguous verb slab.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OutlineEntryMeta {
    pub handle: OutlineHandle,
    pub hash: u64,
    pub verb_offset: u32,
    pub verb_len: u32,
    pub ref_count: u32,
    pub bounds: Option<RectPx>,
}

/// Content-addressed arena cache deduplicating repeated vector outlines via 64-bit FNV-1a.
#[derive(Debug)]
pub struct OutlineCache {
    quantize_scale: f64,
    verb_slab: Vec<PathVerb>,
    entries: Vec<OutlineEntryMeta>,
    /// Deterministic bucket index: `hash -> Vec<entry_index>`.
    buckets: BTreeMap<u64, Vec<u32>>,
    total_interns: usize,
    cache_hits: usize,
    cache_misses: usize,
    deduplicated_verbs_saved: usize,
    /// Lock-free read counter safe on both native and WASM targets.
    lookup_counter: AtomicUsize,
}

impl Default for OutlineCache {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for OutlineCache {
    fn clone(&self) -> Self {
        Self {
            quantize_scale: self.quantize_scale,
            verb_slab: self.verb_slab.clone(),
            entries: self.entries.clone(),
            buckets: self.buckets.clone(),
            total_interns: self.total_interns,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            deduplicated_verbs_saved: self.deduplicated_verbs_saved,
            lookup_counter: AtomicUsize::new(self.lookup_counter.load(Ordering::Relaxed)),
        }
    }
}

impl OutlineCache {
    /// Create a new outline cache using [`DEFAULT_QUANTIZE_SCALE`] (`1e-4 px` grid).
    pub fn new() -> Self {
        Self::with_quantize_scale(DEFAULT_QUANTIZE_SCALE)
    }

    /// Create a new outline cache with a custom coordinate quantization scale.
    pub fn with_quantize_scale(scale: f64) -> Self {
        let valid_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            DEFAULT_QUANTIZE_SCALE
        };
        Self {
            quantize_scale: valid_scale,
            verb_slab: Vec::new(),
            entries: Vec::new(),
            buckets: BTreeMap::new(),
            total_interns: 0,
            cache_hits: 0,
            cache_misses: 0,
            deduplicated_verbs_saved: 0,
            lookup_counter: AtomicUsize::new(0),
        }
    }

    /// Number of unique outlines stored in the arena.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no outlines have been interned.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Quantization scale used for canonical geometry hashing and equality checks.
    #[inline]
    pub fn quantize_scale(&self) -> f64 {
        self.quantize_scale
    }

    /// Intern a [`VectorPath`] at its exact coordinates, returning its bit-packed [`OutlineHandle`].
    pub fn intern(&mut self, path: &VectorPath) -> OutlineHandle {
        self.intern_verbs_with_flags(&path.verbs, 0)
    }

    /// Intern a slice of legacy [`PathCmd`] verbs directly.
    pub fn intern_path_cmds(&mut self, cmds: &[PathCmd]) -> OutlineHandle {
        let verbs: Vec<PathVerb> = cmds.iter().copied().map(PathVerb::from).collect();
        self.intern_verbs_with_flags(&verbs, 0)
    }

    /// Intern a glyph outline or repeated symbol marker with translation normalization.
    ///
    /// Translates the path so its bounding-box origin `(min_x, min_y)` sits at `(0.0, 0.0)`,
    /// deduplicating identical shapes appearing at arbitrary `(x, y)` coordinates across pages.
    /// Returns `(handle, (origin_x, origin_y))`.
    pub fn intern_normalized(&mut self, path: &VectorPath) -> (OutlineHandle, (f64, f64)) {
        self.intern_normalized_with_extra_flags(path, 0)
    }

    /// Intern a glyph or chart marker outline with translation normalization and the
    /// [`OutlineFlags::SYMBOL_OR_GLYPH`] tag bit set.
    pub fn intern_glyph_or_marker(&mut self, path: &VectorPath) -> (OutlineHandle, (f64, f64)) {
        self.intern_normalized_with_extra_flags(path, OutlineFlags::SYMBOL_OR_GLYPH)
    }

    fn intern_normalized_with_extra_flags(
        &mut self,
        path: &VectorPath,
        extra_flags: u8,
    ) -> (OutlineHandle, (f64, f64)) {
        let Some(bbox) = path.bounding_box() else {
            let h = self.intern_verbs_with_flags(
                &path.verbs,
                OutlineFlags::TRANSLATION_NORMALIZED | extra_flags,
            );
            return (h, (0.0, 0.0));
        };
        let ox = if bbox.x.is_finite() { bbox.x } else { 0.0 };
        let oy = if bbox.y.is_finite() { bbox.y } else { 0.0 };
        let shifted = translate_verbs(&path.verbs, -ox, -oy);
        let handle = self
            .intern_verbs_with_flags(&shifted, OutlineFlags::TRANSLATION_NORMALIZED | extra_flags);
        (handle, (ox, oy))
    }

    fn intern_verbs_with_flags(&mut self, verbs: &[PathVerb], extra_flags: u8) -> OutlineHandle {
        self.total_interns += 1;
        let geom_flags = compute_geometry_flags(verbs) | extra_flags;
        let hash = hash_verbs_fnv1a(verbs, self.quantize_scale, extra_flags);

        if let Some(bucket) = self.buckets.get(&hash) {
            for &entry_idx in bucket {
                let meta = &self.entries[entry_idx as usize];
                let existing = self.slice_for_meta(meta);
                if meta.handle.flags() == geom_flags
                    && quantized_verbs_equal(existing, verbs, self.quantize_scale)
                {
                    let handle = meta.handle;
                    self.entries[entry_idx as usize].ref_count =
                        self.entries[entry_idx as usize].ref_count.saturating_add(1);
                    self.cache_hits += 1;
                    self.deduplicated_verbs_saved += verbs.len();
                    return handle;
                }
            }
        }

        self.cache_misses += 1;
        let entry_idx = self.entries.len() as u32;
        let verb_offset = self.verb_slab.len() as u32;
        let verb_len = verbs.len() as u32;
        self.verb_slab.extend_from_slice(verbs);

        let bounds = VectorPath::from_verbs(verbs.to_vec()).bounding_box();
        let handle = OutlineHandle::pack(entry_idx, verbs.len(), hash, geom_flags);
        self.entries.push(OutlineEntryMeta {
            handle,
            hash,
            verb_offset,
            verb_len,
            ref_count: 1,
            bounds,
        });
        self.buckets.entry(hash).or_default().push(entry_idx);
        handle
    }

    #[inline]
    fn slice_for_meta(&self, meta: &OutlineEntryMeta) -> &[PathVerb] {
        let start = meta.verb_offset as usize;
        let end = start + meta.verb_len as usize;
        &self.verb_slab[start..end]
    }

    /// Look up the verb slice for `handle`, validating both arena bounds and packed hash tag.
    pub fn get(&self, handle: OutlineHandle) -> Option<&[PathVerb]> {
        self.lookup_counter.fetch_add(1, Ordering::Relaxed);
        let meta = self.entries.get(handle.index() as usize)?;
        if meta.handle != handle {
            return None;
        }
        Some(self.slice_for_meta(meta))
    }

    /// Retrieve full entry metadata for `handle`.
    pub fn metadata(&self, handle: OutlineHandle) -> Option<OutlineEntryMeta> {
        let meta = self.entries.get(handle.index() as usize)?;
        (meta.handle == handle).then_some(*meta)
    }

    /// Reference count (number of times this unique outline was interned).
    pub fn ref_count(&self, handle: OutlineHandle) -> u32 {
        self.metadata(handle).map_or(0, |m| m.ref_count)
    }

    /// Materialize a cached outline back into an owned [`VectorPath`].
    pub fn materialize(&self, handle: OutlineHandle) -> Option<VectorPath> {
        Some(VectorPath::from_verbs(self.get(handle)?.to_vec()))
    }

    /// Materialize a cached (typically normalized) outline translated by `(dx, dy)`.
    pub fn materialize_at(&self, handle: OutlineHandle, dx: f64, dy: f64) -> Option<VectorPath> {
        let verbs = self.get(handle)?;
        Some(VectorPath::from_verbs(translate_verbs(verbs, dx, dy)))
    }

    /// Snapshot telemetry statistics.
    pub fn stats(&self) -> OutlineCacheStats {
        OutlineCacheStats {
            unique_outlines: self.entries.len(),
            total_interns: self.total_interns,
            cache_hits: self.cache_hits,
            cache_misses: self.cache_misses,
            total_slab_verbs: self.verb_slab.len(),
            deduplicated_verbs_saved: self.deduplicated_verbs_saved,
            lookup_count: self.lookup_counter.load(Ordering::Relaxed),
        }
    }

    /// Freeze this arena into an immutable, lock-free [`FrozenOutlineArena`] suitable for
    /// shared concurrent multi-page rendering without mutexes.
    pub fn freeze(&self) -> FrozenOutlineArena {
        FrozenOutlineArena {
            verb_slab: Arc::from(self.verb_slab.as_slice()),
            entries: Arc::from(self.entries.as_slice()),
        }
    }
}

/// Lock-free immutable snapshot of an [`OutlineCache`] backed by contiguous `Arc` slices.
#[derive(Debug, Clone)]
pub struct FrozenOutlineArena {
    verb_slab: Arc<[PathVerb]>,
    entries: Arc<[OutlineEntryMeta]>,
}

impl FrozenOutlineArena {
    /// Number of unique outlines stored in this frozen arena.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the arena is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Lock-free O(1) lookup of a cached outline slice by [`OutlineHandle`].
    #[inline]
    pub fn get(&self, handle: OutlineHandle) -> Option<&[PathVerb]> {
        let meta = self.entries.get(handle.index() as usize)?;
        if meta.handle != handle {
            return None;
        }
        let start = meta.verb_offset as usize;
        let end = start + meta.verb_len as usize;
        self.verb_slab.get(start..end)
    }

    /// Materialize a cached outline translated by `(dx, dy)`.
    pub fn materialize_at(&self, handle: OutlineHandle, dx: f64, dy: f64) -> Option<VectorPath> {
        let verbs = self.get(handle)?;
        Some(VectorPath::from_verbs(translate_verbs(verbs, dx, dy)))
    }
}

/// Compute a deterministic 64-bit FNV-1a geometry hash for a [`VectorPath`].
pub fn hash_vector_path_fnv1a(path: &VectorPath) -> u64 {
    hash_verbs_fnv1a(&path.verbs, DEFAULT_QUANTIZE_SCALE, 0)
}

/// Compute a deterministic 64-bit FNV-1a geometry hash for a legacy [`PathCmd`] slice.
pub fn hash_path_cmds_fnv1a(cmds: &[PathCmd]) -> u64 {
    let mut hasher = Fnv1a64::new();
    hasher.write_u64(cmds.len() as u64);
    for &cmd in cmds {
        match cmd {
            PathCmd::MoveTo { x, y } => {
                hasher.write_u8(1);
                hasher.write_q(x, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y, DEFAULT_QUANTIZE_SCALE);
            }
            PathCmd::LineTo { x, y } => {
                hasher.write_u8(2);
                hasher.write_q(x, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y, DEFAULT_QUANTIZE_SCALE);
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                hasher.write_u8(3);
                hasher.write_q(x1, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y1, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(x, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y, DEFAULT_QUANTIZE_SCALE);
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                hasher.write_u8(4);
                hasher.write_q(x1, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y1, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(x2, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y2, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(x, DEFAULT_QUANTIZE_SCALE);
                hasher.write_q(y, DEFAULT_QUANTIZE_SCALE);
            }
            PathCmd::Close => {
                hasher.write_u8(5);
            }
        }
    }
    hasher.finish()
}

struct Fnv1a64(u64);

impl Fnv1a64 {
    #[inline]
    const fn new() -> Self {
        Self(FNV1A_OFFSET_BASIS)
    }

    #[inline]
    fn write_u8(&mut self, b: u8) {
        self.0 ^= u64::from(b);
        self.0 = self.0.wrapping_mul(FNV1A_PRIME);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u8(b);
        }
    }

    #[inline]
    fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    fn write_q(&mut self, v: f64, scale: f64) {
        let q = quantize_coord(v, scale);
        self.write_bytes(&q.to_le_bytes());
    }

    #[inline]
    const fn finish(self) -> u64 {
        self.0
    }
}

#[inline]
fn quantize_coord(v: f64, scale: f64) -> i64 {
    if !v.is_finite() {
        return 0;
    }
    let scaled = (v * scale).round();
    if scaled == 0.0 {
        0
    } else {
        scaled.clamp(i64::MIN as f64 / 2.0, i64::MAX as f64 / 2.0) as i64
    }
}

fn hash_verbs_fnv1a(verbs: &[PathVerb], scale: f64, extra_flags: u8) -> u64 {
    let mut hasher = Fnv1a64::new();
    hasher.write_u8(extra_flags);
    hasher.write_u64(verbs.len() as u64);
    for &verb in verbs {
        match verb {
            PathVerb::MoveTo { x, y } => {
                hasher.write_u8(1);
                hasher.write_q(x, scale);
                hasher.write_q(y, scale);
            }
            PathVerb::LineTo { x, y } => {
                hasher.write_u8(2);
                hasher.write_q(x, scale);
                hasher.write_q(y, scale);
            }
            PathVerb::QuadTo { x1, y1, x, y } => {
                hasher.write_u8(3);
                hasher.write_q(x1, scale);
                hasher.write_q(y1, scale);
                hasher.write_q(x, scale);
                hasher.write_q(y, scale);
            }
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                hasher.write_u8(4);
                hasher.write_q(x1, scale);
                hasher.write_q(y1, scale);
                hasher.write_q(x2, scale);
                hasher.write_q(y2, scale);
                hasher.write_q(x, scale);
                hasher.write_q(y, scale);
            }
            PathVerb::Close => {
                hasher.write_u8(5);
            }
        }
    }
    hasher.finish()
}

fn quantized_verbs_equal(a: &[PathVerb], b: &[PathVerb], scale: f64) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let eq = |u: f64, v: f64| quantize_coord(u, scale) == quantize_coord(v, scale);
    a.iter().zip(b.iter()).all(|(&va, &vb)| match (va, vb) {
        (PathVerb::MoveTo { x: x1, y: y1 }, PathVerb::MoveTo { x: x2, y: y2 })
        | (PathVerb::LineTo { x: x1, y: y1 }, PathVerb::LineTo { x: x2, y: y2 }) => {
            eq(x1, x2) && eq(y1, y2)
        }
        (
            PathVerb::QuadTo {
                x1: ax1,
                y1: ay1,
                x: ax,
                y: ay,
            },
            PathVerb::QuadTo {
                x1: bx1,
                y1: by1,
                x: bx,
                y: by,
            },
        ) => eq(ax1, bx1) && eq(ay1, by1) && eq(ax, bx) && eq(ay, by),
        (
            PathVerb::CubicTo {
                x1: ax1,
                y1: ay1,
                x2: ax2,
                y2: ay2,
                x: ax,
                y: ay,
            },
            PathVerb::CubicTo {
                x1: bx1,
                y1: by1,
                x2: bx2,
                y2: by2,
                x: bx,
                y: by,
            },
        ) => {
            eq(ax1, bx1) && eq(ay1, by1) && eq(ax2, bx2) && eq(ay2, by2) && eq(ax, bx) && eq(ay, by)
        }
        (PathVerb::Close, PathVerb::Close) => true,
        _ => false,
    })
}

fn compute_geometry_flags(verbs: &[PathVerb]) -> u8 {
    let mut flags = 0u8;
    for &verb in verbs {
        match verb {
            PathVerb::QuadTo { .. } | PathVerb::CubicTo { .. } => {
                flags |= OutlineFlags::HAS_CURVES;
            }
            PathVerb::Close => {
                flags |= OutlineFlags::IS_CLOSED;
            }
            PathVerb::MoveTo { .. } | PathVerb::LineTo { .. } => {}
        }
    }
    flags
}

fn translate_verbs(verbs: &[PathVerb], dx: f64, dy: f64) -> Vec<PathVerb> {
    verbs
        .iter()
        .map(|&v| match v {
            PathVerb::MoveTo { x, y } => PathVerb::MoveTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::LineTo { x, y } => PathVerb::LineTo {
                x: x + dx,
                y: y + dy,
            },
            PathVerb::QuadTo { x1, y1, x, y } => PathVerb::QuadTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::CubicTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => PathVerb::CubicTo {
                x1: x1 + dx,
                y1: y1 + dy,
                x2: x2 + dx,
                y2: y2 + dy,
                x: x + dx,
                y: y + dy,
            },
            PathVerb::Close => PathVerb::Close,
        })
        .collect()
}

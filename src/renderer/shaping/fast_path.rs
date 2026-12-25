//! Lock-free ASCII (`[AtomicU32; 128]`) and lazy 11,172-syllable Modern Hangul
//! (`OnceLock<Vec<AtomicU32>>`, `U+AC00..=U+D7A3`) fast-path shaping tables.
//!
//! Eliminates `RwLock` contention across multi-threaded batch rendering (`corpus-test`,
//! parallel PDF/PNG export) by packing `(gid: u16) | ((advance_du: u16) << 16)` into
//! a single `AtomicU32` with `Ordering::Relaxed` lazy population.

use super::buffer::{GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_IS_SPACE, ShapedGlyphBuffer};
use super::cmap::CmapTable;
use super::gpos::GposTable;
use super::gsub::GsubTable;
use super::metrics::FontMetricsTable;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

/// Sentinel value indicating an uncomputed `(gid, advance_du)` slot.
pub const FAST_ENTRY_UNCOMPUTED: u32 = u32::MAX;
/// Sentinel value indicating an uncomputed pair kerning entry.
pub const KERN_UNCOMPUTED: i32 = i32::MIN;
/// Total number of Modern Hangul precomposed syllables (`U+AC00..=U+D7A3`).
pub const HANGUL_SYLLABLE_COUNT: usize = 11_172;
/// First Modern Hangul syllable scalar (`가`).
pub const HANGUL_BASE: u32 = 0xAC00;
/// Last Modern Hangul syllable scalar (`힣`).
pub const HANGUL_END: u32 = 0xD7A3;

#[inline(always)]
pub const fn pack_gid_advance(gid: u16, advance_du: u16) -> u32 {
    (gid as u32) | ((advance_du as u32) << 16)
}

#[inline(always)]
pub const fn unpack_gid_advance(packed: u32) -> (u16, u16) {
    ((packed & 0xFFFF) as u16, (packed >> 16) as u16)
}

/// Lock-free flat `[AtomicU32; 128]` ASCII glyph/advance table plus `128 × 128` atomic kerning cache.
pub struct AsciiFastTable {
    entries: [AtomicU32; 128],
    kern_matrix: OnceLock<Box<[AtomicI32]>>,
    /// True if the face's `GSUB` `liga`/`clig` features cover any printable ASCII glyph.
    pub has_ascii_ligatures: bool,
    /// True if `GPOS` has a `kern` feature (so legacy `kern` table must NOT also be applied).
    pub has_gpos_kern: bool,
}

impl std::fmt::Debug for AsciiFastTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsciiFastTable")
            .field("has_ascii_ligatures", &self.has_ascii_ligatures)
            .field("has_gpos_kern", &self.has_gpos_kern)
            .finish()
    }
}

impl AsciiFastTable {
    /// Initialize a lock-free ASCII fast table by inspecting `GSUB`/`GPOS` once per face.
    pub fn new(
        cmap: Option<&CmapTable<'_>>,
        gsub: Option<&GsubTable<'_>>,
        gpos: Option<&GposTable<'_>>,
    ) -> Self {
        let mut ascii_gids = [0u16; 95];
        if let Some(c) = cmap {
            for b in 0x20u8..=0x7Eu8 {
                ascii_gids[(b - 0x20) as usize] = c.lookup(b as char);
            }
        }
        let has_ascii_ligatures = gsub.is_some_and(|g| {
            g.features_touch_any(
                &[*b"latn", *b"DFLT"],
                None,
                &[*b"liga", *b"clig"],
                &ascii_gids,
            )
        });
        let has_gpos_kern = gpos.is_some_and(|g| g.has_kern_feature(&[*b"latn", *b"DFLT"], None));

        Self {
            entries: std::array::from_fn(|_| AtomicU32::new(FAST_ENTRY_UNCOMPUTED)),
            kern_matrix: OnceLock::new(),
            has_ascii_ligatures,
            has_gpos_kern,
        }
    }

    /// Lock-free lookup of `(gid, advance_du)` for ASCII byte `b < 128`.
    #[inline]
    pub fn get_or_compute(
        &self,
        b: u8,
        cmap: Option<&CmapTable<'_>>,
        metrics: &FontMetricsTable<'_>,
    ) -> (u16, u16) {
        let idx = usize::from(b & 0x7F);
        let raw = self.entries[idx].load(Ordering::Relaxed);
        if raw != FAST_ENTRY_UNCOMPUTED {
            return unpack_gid_advance(raw);
        }
        let gid = cmap.map(|c| c.lookup(b as char)).unwrap_or(0);
        let adv = metrics.hor_advance(gid);
        let packed = pack_gid_advance(gid, adv);
        // Never store the sentinel value (in the impossible case gid==0xFFFF && adv==0xFFFF)
        if packed != FAST_ENTRY_UNCOMPUTED {
            self.entries[idx].store(packed, Ordering::Relaxed);
        }
        (gid, adv)
    }

    /// Lock-free lookup of pair kerning (design units) between ASCII bytes `left` and `right`.
    #[inline]
    pub fn get_or_compute_kern(
        &self,
        left: u8,
        right: u8,
        left_gid: u16,
        right_gid: u16,
        metrics: &FontMetricsTable<'_>,
        gpos: Option<&GposTable<'_>>,
    ) -> i32 {
        let matrix = self.kern_matrix.get_or_init(|| {
            (0..128 * 128)
                .map(|_| AtomicI32::new(KERN_UNCOMPUTED))
                .collect::<Vec<_>>()
                .into_boxed_slice()
        });
        let slot = usize::from(left & 0x7F) * 128 + usize::from(right & 0x7F);
        let cached = matrix[slot].load(Ordering::Relaxed);
        if cached != KERN_UNCOMPUTED {
            return cached;
        }
        let kern = if self.has_gpos_kern {
            gpos.map(|g| g.query_pair_kern(&[*b"latn", *b"DFLT"], None, left_gid, right_gid))
                .unwrap_or(0)
        } else {
            i32::from(metrics.legacy_kern(left_gid, right_gid))
        };
        matrix[slot].store(kern, Ordering::Relaxed);
        kern
    }

    /// Attempt to shape a horizontal ASCII run (`0x20..=0x7E`) directly into `out` with zero locks.
    /// Returns `true` if handled on the fast path, `false` if full shaping is required.
    #[allow(clippy::too_many_arguments)]
    pub fn try_shape_ascii(
        &self,
        text: &str,
        use_kerning: bool,
        liga_enabled: bool,
        cmap: Option<&CmapTable<'_>>,
        metrics: &FontMetricsTable<'_>,
        gpos: Option<&GposTable<'_>>,
        out: &mut ShapedGlyphBuffer,
    ) -> bool {
        if liga_enabled && self.has_ascii_ligatures {
            return false;
        }
        let bytes = text.as_bytes();
        if !bytes.iter().all(|&b| (0x20..=0x7E).contains(&b)) {
            return false;
        }

        out.clear();
        out.units_per_em = metrics.units_per_em;
        out.reserve(bytes.len());

        let mut prev_b = 0u8;
        let mut prev_gid = 0u16;
        for (i, &b) in bytes.iter().enumerate() {
            let (gid, adv) = self.get_or_compute(b, cmap, metrics);
            if use_kerning && i > 0 {
                let k = self.get_or_compute_kern(prev_b, b, prev_gid, gid, metrics, gpos);
                if k != 0 {
                    out.x_advances[i - 1] += k;
                }
            }
            let mut flags = GLYPH_FLAG_CLUSTER_START;
            if b == b' ' {
                flags |= GLYPH_FLAG_IS_SPACE;
            }
            out.push(gid, i as u32, i32::from(adv), 0, 0, 0, flags);
            prev_b = b;
            prev_gid = gid;
        }
        true
    }
}

/// Lazy lock-free 11,172-syllable Modern Hangul (`U+AC00..=U+D7A3`) advance/GID table.
pub struct HangulFastTable {
    /// Lazily allocated `Vec<AtomicU32>` of length `11_172` (44.7 KB) on first Hangul hit.
    entries: OnceLock<Vec<AtomicU32>>,
    /// True when no `GSUB` `hang`/`KOR ` lookup touches precomposed Hangul syllables.
    pub hangul_shaping_invariant: bool,
    /// `Some(adv)` if sampled Hangul syllables share an identical uniform horizontal advance width.
    pub uniform_advance_du: Option<u16>,
}

impl std::fmt::Debug for HangulFastTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HangulFastTable")
            .field("initialized", &self.entries.get().is_some())
            .field("hangul_shaping_invariant", &self.hangul_shaping_invariant)
            .field("uniform_advance_du", &self.uniform_advance_du)
            .finish()
    }
}

impl HangulFastTable {
    /// Initialize metadata for a face without allocating the 11,172-entry table until first Hangul hit.
    pub fn new(
        cmap: Option<&CmapTable<'_>>,
        metrics: &FontMetricsTable<'_>,
        gsub: Option<&GsubTable<'_>>,
    ) -> Self {
        // Probe representative modern Hangul syllables across the full U+AC00..=U+D7A3 range
        const SAMPLE_SYLLABLES: [char; 16] = [
            '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하',
            '한', '힣',
        ];
        let mut sample_gids = [0u16; 16];
        let mut uniform_adv: Option<u16> = None;
        let mut uniform_ok = true;
        let mut any_found = false;

        if let Some(c) = cmap {
            for (i, &ch) in SAMPLE_SYLLABLES.iter().enumerate() {
                let g = c.lookup(ch);
                sample_gids[i] = g;
                if g != 0 {
                    any_found = true;
                    let adv = metrics.hor_advance(g);
                    match uniform_adv {
                        None => uniform_adv = Some(adv),
                        Some(prev) if prev != adv => uniform_ok = false,
                        _ => {}
                    }
                }
            }
        }

        let touches_hangul = gsub.is_some_and(|g| {
            g.features_touch_any(
                &[*b"hang", *b"DFLT"],
                Some(*b"KOR "),
                &[*b"ccmp", *b"locl", *b"liga", *b"calt", *b"rlig"],
                &sample_gids,
            )
        });

        Self {
            entries: OnceLock::new(),
            hangul_shaping_invariant: !touches_hangul,
            uniform_advance_du: if any_found && uniform_ok {
                uniform_adv
            } else {
                None
            },
        }
    }

    /// Returns true if the lazy 11,172-entry atomic table has been allocated.
    #[inline]
    pub fn is_allocated(&self) -> bool {
        self.entries.get().is_some()
    }

    #[inline]
    fn table(&self) -> &Vec<AtomicU32> {
        self.entries.get_or_init(|| {
            (0..HANGUL_SYLLABLE_COUNT)
                .map(|_| AtomicU32::new(FAST_ENTRY_UNCOMPUTED))
                .collect()
        })
    }

    /// Lock-free O(1) lookup of `(gid, advance_du)` for a precomposed Hangul syllable `U+AC00..=U+D7A3`.
    #[inline]
    pub fn get_or_compute(
        &self,
        ch: char,
        cmap: Option<&CmapTable<'_>>,
        metrics: &FontMetricsTable<'_>,
    ) -> (u16, u16) {
        let cp = ch as u32;
        debug_assert!((HANGUL_BASE..=HANGUL_END).contains(&cp));
        let idx = (cp - HANGUL_BASE) as usize;
        let tbl = self.table();
        let raw = tbl[idx].load(Ordering::Relaxed);
        if raw != FAST_ENTRY_UNCOMPUTED {
            return unpack_gid_advance(raw);
        }
        let gid = cmap.map(|c| c.lookup_u32(cp)).unwrap_or(0);
        let adv = metrics.hor_advance(gid);
        let packed = pack_gid_advance(gid, adv);
        if packed != FAST_ENTRY_UNCOMPUTED {
            tbl[idx].store(packed, Ordering::Relaxed);
        }
        (gid, adv)
    }

    /// Attempt to shape a horizontal run consisting strictly of Modern Hangul syllables
    /// (`U+AC00..=U+D7A3`) and ASCII spaces (`' '`) without touching `GSUB`/`GPOS` or any lock.
    pub fn try_shape_hangul(
        &self,
        text: &str,
        cmap: Option<&CmapTable<'_>>,
        metrics: &FontMetricsTable<'_>,
        ascii: &AsciiFastTable,
        out: &mut ShapedGlyphBuffer,
    ) -> bool {
        if !self.hangul_shaping_invariant {
            return false;
        }
        let mut char_count = 0usize;
        for ch in text.chars() {
            let cp = ch as u32;
            if !((HANGUL_BASE..=HANGUL_END).contains(&cp) || ch == ' ') {
                return false;
            }
            char_count += 1;
        }
        if char_count == 0 {
            out.clear();
            out.units_per_em = metrics.units_per_em;
            return true;
        }

        out.clear();
        out.units_per_em = metrics.units_per_em;
        out.reserve(char_count);

        for (byte_idx, ch) in text.char_indices() {
            if ch == ' ' {
                let (gid, adv) = ascii.get_or_compute(b' ', cmap, metrics);
                out.push(
                    gid,
                    byte_idx as u32,
                    i32::from(adv),
                    0,
                    0,
                    0,
                    GLYPH_FLAG_CLUSTER_START | GLYPH_FLAG_IS_SPACE,
                );
            } else {
                let (gid, adv) = self.get_or_compute(ch, cmap, metrics);
                out.push(
                    gid,
                    byte_idx as u32,
                    i32::from(adv),
                    0,
                    0,
                    0,
                    GLYPH_FLAG_CLUSTER_START,
                );
            }
        }
        true
    }
}

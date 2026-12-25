//! Cache-line aligned Structure-of-Arrays (SoA) `ShapedGlyphBuffer`
//! and collision-free bit-packed `ShapingStyleKey(u64)`.

/// Glyph flag bit: unsafe to break a line immediately before this glyph.
pub const GLYPH_FLAG_UNSAFE_TO_BREAK: u16 = 1 << 0;
/// Glyph flag bit: combining mark (`GDEF` class 3 or Unicode `Mn`).
pub const GLYPH_FLAG_IS_MARK: u16 = 1 << 1;
/// Glyph flag bit: glyph was formed by a `GSUB` ligature substitution.
pub const GLYPH_FLAG_IS_LIGATURE: u16 = 1 << 2;
/// Glyph flag bit: glyph requires 90° clockwise rotation in vertical writing mode.
pub const GLYPH_FLAG_NEEDS_CW90_ROTATION: u16 = 1 << 3;
/// Glyph flag bit: whitespace glyph.
pub const GLYPH_FLAG_IS_SPACE: u16 = 1 << 4;
/// Glyph flag bit: first glyph of its UTF-8 cluster.
pub const GLYPH_FLAG_CLUSTER_START: u16 = 1 << 5;
/// Glyph flag bit: Old Hangul Jamo synthesized geometrically (font lacked `ljmo`/`vjmo`/`tjmo`).
pub const GLYPH_FLAG_SYNTH_JAMO: u16 = 1 << 6;
/// Glyph flag bit: glyph belongs to a right-to-left visual run.
pub const GLYPH_FLAG_RTL: u16 = 1 << 7;

/// 64-byte cache-line-aligned Structure-of-Arrays (SoA) shaped glyph buffer.
///
/// Storing parallel contiguous lanes (`gids`, `clusters`, `x_advances`, `y_advances`,
/// `x_offsets`, `y_offsets`, `flags`) eliminates per-glyph struct padding and enables
/// auto-vectorized advance prefix sums and zero-allocation buffer reuse via [`clear`](Self::clear).
#[repr(C, align(64))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShapedGlyphBuffer {
    pub gids: Vec<u16>,
    pub clusters: Vec<u32>,
    pub x_advances: Vec<i32>,
    pub y_advances: Vec<i32>,
    pub x_offsets: Vec<i32>,
    pub y_offsets: Vec<i32>,
    pub flags: Vec<u16>,
    /// Units per em of the face that shaped this buffer (0 if fallback/empty).
    pub units_per_em: u16,
    /// True if any glyph carries a non-zero `x_offset` or `y_offset`.
    pub has_offsets: bool,
}

impl ShapedGlyphBuffer {
    /// Allocate an empty buffer with pre-reserved lane capacity.
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            gids: Vec::with_capacity(cap),
            clusters: Vec::with_capacity(cap),
            x_advances: Vec::with_capacity(cap),
            y_advances: Vec::with_capacity(cap),
            x_offsets: Vec::with_capacity(cap),
            y_offsets: Vec::with_capacity(cap),
            flags: Vec::with_capacity(cap),
            units_per_em: 0,
            has_offsets: false,
        }
    }

    /// Clear all lanes while retaining allocated heap capacity (zero-alloc steady-state reuse).
    #[inline]
    pub fn clear(&mut self) {
        self.gids.clear();
        self.clusters.clear();
        self.x_advances.clear();
        self.y_advances.clear();
        self.x_offsets.clear();
        self.y_offsets.clear();
        self.flags.clear();
        self.units_per_em = 0;
        self.has_offsets = false;
    }

    /// Reserve additional capacity across all 7 parallel SoA lanes.
    #[inline]
    pub fn reserve(&mut self, additional: usize) {
        self.gids.reserve(additional);
        self.clusters.reserve(additional);
        self.x_advances.reserve(additional);
        self.y_advances.reserve(additional);
        self.x_offsets.reserve(additional);
        self.y_offsets.reserve(additional);
        self.flags.reserve(additional);
    }

    /// Number of shaped glyphs in the buffer.
    #[inline]
    pub fn len(&self) -> usize {
        self.gids.len()
    }

    /// Returns true if the buffer contains zero shaped glyphs.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.gids.is_empty()
    }

    /// Append a single shaped glyph across all parallel lanes.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn push(
        &mut self,
        gid: u16,
        cluster: u32,
        x_advance: i32,
        y_advance: i32,
        x_offset: i32,
        y_offset: i32,
        flags: u16,
    ) {
        self.gids.push(gid);
        self.clusters.push(cluster);
        self.x_advances.push(x_advance);
        self.y_advances.push(y_advance);
        self.x_offsets.push(x_offset);
        self.y_offsets.push(y_offset);
        self.flags.push(flags);
        if x_offset != 0 || y_offset != 0 {
            self.has_offsets = true;
        }
    }

    /// Sum of horizontal advances in design units (auto-vectorizable tight loop).
    #[inline]
    pub fn total_x_advance(&self) -> i64 {
        let mut sum = 0i64;
        for &adv in &self.x_advances {
            sum += i64::from(adv);
        }
        sum
    }

    /// Sum of vertical advances in design units.
    #[inline]
    pub fn total_y_advance(&self) -> i64 {
        let mut sum = 0i64;
        for &adv in &self.y_advances {
            sum += i64::from(adv);
        }
        sum
    }

    /// Total horizontal advance scaled to CSS pixels for a given `font_size_px`.
    #[inline]
    pub fn total_width_px(&self, font_size_px: f64) -> f64 {
        let upem = f64::from(self.units_per_em.max(1));
        (self.total_x_advance() as f64 / upem) * font_size_px
    }

    /// Reverse all SoA lanes in-place (used for visual LTR emission of RTL runs).
    pub fn reverse_range(&mut self, start: usize, end: usize) {
        let end = end.min(self.gids.len());
        if start >= end {
            return;
        }
        self.gids[start..end].reverse();
        self.clusters[start..end].reverse();
        self.x_advances[start..end].reverse();
        self.y_advances[start..end].reverse();
        self.x_offsets[start..end].reverse();
        self.y_offsets[start..end].reverse();
        self.flags[start..end].reverse();
    }
}

/// Bit-packed 64-bit shaping style cache key (`0` heap allocations, `0` collisions in domain):
///
/// - Bits `0..16`  (`16` bits): `font_id`
/// - Bits `16..30` (`14` bits): `size_q4` (quarter-pixel quantized font size, `0..=16383`)
/// - Bits `30..34` (`4`  bits): `script` (`0..=15`)
/// - Bits `34..50` (`16` bits): `features_mask`
/// - Bit  `50`     (`1`  bit):  `vertical`
/// - Bit  `51`     (`1`  bit):  `bold`
/// - Bit  `52`     (`1`  bit):  `italic`
/// - Bit  `53`     (`1`  bit):  `direction` (`0` = LTR, `1` = RTL)
/// - Bits `54..64` (`10` bits): `reserved`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(transparent)]
pub struct ShapingStyleKey(pub u64);

impl ShapingStyleKey {
    /// Pack all shaping style attributes into a single collision-free `u64`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub const fn pack(
        font_id: u16,
        size_q4: u16,
        script: u8,
        features_mask: u16,
        vertical: bool,
        bold: bool,
        italic: bool,
        rtl: bool,
    ) -> Self {
        let v = (font_id as u64)
            | (((size_q4 & 0x3FFF) as u64) << 16)
            | (((script & 0x0F) as u64) << 30)
            | ((features_mask as u64) << 34)
            | ((vertical as u64) << 50)
            | ((bold as u64) << 51)
            | ((italic as u64) << 52)
            | ((rtl as u64) << 53);
        Self(v)
    }

    /// Quantize a CSS pixel font size into 14-bit quarter-pixel units (`0.25 px` precision).
    #[inline]
    pub fn quantize_size_q4(font_size_px: f64) -> u16 {
        (font_size_px.clamp(0.0, 4095.75) * 4.0).round() as u16
    }

    #[inline]
    pub const fn font_id(self) -> u16 {
        (self.0 & 0xFFFF) as u16
    }

    #[inline]
    pub const fn size_q4(self) -> u16 {
        ((self.0 >> 16) & 0x3FFF) as u16
    }

    #[inline]
    pub const fn script(self) -> u8 {
        ((self.0 >> 30) & 0x0F) as u8
    }

    #[inline]
    pub const fn features_mask(self) -> u16 {
        ((self.0 >> 34) & 0xFFFF) as u16
    }

    #[inline]
    pub const fn vertical(self) -> bool {
        ((self.0 >> 50) & 1) != 0
    }

    #[inline]
    pub const fn bold(self) -> bool {
        ((self.0 >> 51) & 1) != 0
    }

    #[inline]
    pub const fn italic(self) -> bool {
        ((self.0 >> 52) & 1) != 0
    }

    #[inline]
    pub const fn rtl(self) -> bool {
        ((self.0 >> 53) & 1) != 0
    }
}

/// 128-bit cache key for a shaped text run: `(ShapingStyleKey, mix64(fnv1a(text), len))`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapedRunCacheKey(pub u64, pub u64);

impl ShapedRunCacheKey {
    /// Compute deterministic 128-bit key without cloning `text`.
    #[inline]
    pub fn from_run(style: ShapingStyleKey, text: &str) -> Self {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in text.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Finalize avalanche mix with byte length
        let mut z = h ^ (text.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        Self(style.0, z)
    }
}

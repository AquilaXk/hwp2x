use crate::paint::PathCmd;
use crate::renderer::fast_fmt::{write_f2, write_f3};
use crate::renderer::font_env::{self, SystemFaceSlot};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use ttf_parser::{Face, GlyphId, OutlineBuilder, Tag};

struct CachedOutline {
    advance: f64,
    cmds: Vec<PathCmd>,
    /// Lazily pre-formatted PDF Y-up relative path string in points (`PX_TO_PT = 72/96`),
    /// computed once per unique glyph so repeated PDF emission is a single `memcpy` + `cm`.
    pdf_rel_path: OnceLock<String>,
}

impl CachedOutline {
    fn pdf_rel_path(&self) -> &str {
        self.pdf_rel_path.get_or_init(|| {
            if self.cmds.is_empty() {
                return String::new();
            }
            const PX_TO_PT: f64 = 72.0 / 96.0;
            let mut out = String::with_capacity(self.cmds.len() * 24);
            let mut cur_x = 0.0f64;
            let mut cur_y = 0.0f64;
            for cmd in &self.cmds {
                match *cmd {
                    PathCmd::MoveTo { x, y } => {
                        let px = x * PX_TO_PT;
                        let py = -y * PX_TO_PT;
                        write_f3(&mut out, px);
                        out.push(' ');
                        write_f3(&mut out, py);
                        out.push_str(" m ");
                        cur_x = px;
                        cur_y = py;
                    }
                    PathCmd::LineTo { x, y } => {
                        let px = x * PX_TO_PT;
                        let py = -y * PX_TO_PT;
                        write_f3(&mut out, px);
                        out.push(' ');
                        write_f3(&mut out, py);
                        out.push_str(" l ");
                        cur_x = px;
                        cur_y = py;
                    }
                    PathCmd::QuadTo { x1, y1, x, y } => {
                        let qx = x1 * PX_TO_PT;
                        let qy = -y1 * PX_TO_PT;
                        let px = x * PX_TO_PT;
                        let py = -y * PX_TO_PT;
                        let c1x = cur_x + (2.0 / 3.0) * (qx - cur_x);
                        let c1y = cur_y + (2.0 / 3.0) * (qy - cur_y);
                        let c2x = px + (2.0 / 3.0) * (qx - px);
                        let c2y = py + (2.0 / 3.0) * (qy - py);
                        write_f3(&mut out, c1x);
                        out.push(' ');
                        write_f3(&mut out, c1y);
                        out.push(' ');
                        write_f3(&mut out, c2x);
                        out.push(' ');
                        write_f3(&mut out, c2y);
                        out.push(' ');
                        write_f3(&mut out, px);
                        out.push(' ');
                        write_f3(&mut out, py);
                        out.push_str(" c ");
                        cur_x = px;
                        cur_y = py;
                    }
                    PathCmd::CurveTo {
                        x1,
                        y1,
                        x2,
                        y2,
                        x,
                        y,
                    } => {
                        let c1x = x1 * PX_TO_PT;
                        let c1y = -y1 * PX_TO_PT;
                        let c2x = x2 * PX_TO_PT;
                        let c2y = -y2 * PX_TO_PT;
                        let px = x * PX_TO_PT;
                        let py = -y * PX_TO_PT;
                        write_f3(&mut out, c1x);
                        out.push(' ');
                        write_f3(&mut out, c1y);
                        out.push(' ');
                        write_f3(&mut out, c2x);
                        out.push(' ');
                        write_f3(&mut out, c2y);
                        out.push(' ');
                        write_f3(&mut out, px);
                        out.push(' ');
                        write_f3(&mut out, py);
                        out.push_str(" c ");
                        cur_x = px;
                        cur_y = py;
                    }
                    PathCmd::Close => {
                        out.push_str("h ");
                    }
                }
            }
            out
        })
    }
}

type AsciiTable = Arc<[f64; 128]>;
type AsciiSlot = Option<(u64, u32, AsciiTable)>;

const ASCII_KERN_UNCOMPUTED: i32 = i32::MIN;
const ASCII_KERN_LEN: usize = 128 * 128;

/// Lock-free flat `[AtomicI32; 128 * 128]` kerning cache storing OpenType design units per ASCII pair.
/// Eliminates multi-threaded `RwLock` contention during parallel `corpus-test` and `export-png`.
struct AsciiKernTable {
    inv_upem: f64,
    entries: Box<[AtomicI32]>,
    populated: AtomicUsize,
}

impl AsciiKernTable {
    fn new(inv_upem: f64) -> Self {
        let entries: Vec<AtomicI32> = (0..ASCII_KERN_LEN)
            .map(|_| AtomicI32::new(ASCII_KERN_UNCOMPUTED))
            .collect();
        Self {
            inv_upem,
            entries: entries.into_boxed_slice(),
            populated: AtomicUsize::new(0),
        }
    }

    fn clear(&self) {
        for slot in &self.entries {
            slot.store(ASCII_KERN_UNCOMPUTED, Ordering::Relaxed);
        }
        self.populated.store(0, Ordering::Relaxed);
    }
}

struct MetricsCaches {
    ascii_tables: RwLock<HashMap<u32, AsciiTable>>,
    advances: RwLock<HashMap<u64, f64>>,
    kerns: RwLock<HashMap<u64, f64>>,
    outlines: RwLock<HashMap<u64, Arc<CachedOutline>>>,
}

impl MetricsCaches {
    fn new() -> Self {
        Self {
            ascii_tables: RwLock::new(HashMap::new()),
            advances: RwLock::new(HashMap::new()),
            kerns: RwLock::new(HashMap::new()),
            outlines: RwLock::new(HashMap::new()),
        }
    }
}

static CACHES: OnceLock<MetricsCaches> = OnceLock::new();
static ASCII_KERN_REGULAR: OnceLock<AsciiKernTable> = OnceLock::new();
static ASCII_KERN_BOLD: OnceLock<AsciiKernTable> = OnceLock::new();
static ASCII_KERN_BY_CAT: [[OnceLock<AsciiKernTable>; 2]; 5] =
    [const { [const { OnceLock::new() }; 2] }; 5];
static CACHE_GENERATION: AtomicU64 = AtomicU64::new(1);

const TL_DIRECT_CACHE_LEN: usize = 512;
const TL_DIRECT_CACHE_MASK: usize = TL_DIRECT_CACHE_LEN - 1;

struct TlF64Cache {
    generation: u64,
    keys: [u64; TL_DIRECT_CACHE_LEN],
    vals: [f64; TL_DIRECT_CACHE_LEN],
}

impl TlF64Cache {
    const fn new() -> Self {
        Self {
            generation: 0,
            keys: [u64::MAX; TL_DIRECT_CACHE_LEN],
            vals: [0.0; TL_DIRECT_CACHE_LEN],
        }
    }

    #[inline(always)]
    fn slot(key: u64) -> usize {
        ((key ^ (key >> 13) ^ (key >> 27)) as usize) & TL_DIRECT_CACHE_MASK
    }

    #[inline]
    fn get(&self, generation: u64, key: u64) -> Option<f64> {
        if self.generation != generation {
            return None;
        }
        let idx = Self::slot(key);
        if self.keys[idx] == key {
            Some(self.vals[idx])
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, generation: u64, key: u64, val: f64) {
        if self.generation != generation {
            self.keys.fill(u64::MAX);
            self.generation = generation;
        }
        let idx = Self::slot(key);
        self.keys[idx] = key;
        self.vals[idx] = val;
    }
}

struct TlKernUnitsCache {
    generation: u64,
    keys: [u64; TL_DIRECT_CACHE_LEN],
    vals: [i16; TL_DIRECT_CACHE_LEN],
    inv_upems: [f64; TL_DIRECT_CACHE_LEN],
}

impl TlKernUnitsCache {
    const fn new() -> Self {
        Self {
            generation: 0,
            keys: [u64::MAX; TL_DIRECT_CACHE_LEN],
            vals: [0; TL_DIRECT_CACHE_LEN],
            inv_upems: [0.0; TL_DIRECT_CACHE_LEN],
        }
    }

    #[inline(always)]
    fn slot(key: u64) -> usize {
        ((key ^ (key >> 11) ^ (key >> 23)) as usize) & TL_DIRECT_CACHE_MASK
    }

    #[inline]
    fn get(&self, generation: u64, key: u64) -> Option<(i16, f64)> {
        if self.generation != generation {
            return None;
        }
        let idx = Self::slot(key);
        if self.keys[idx] == key {
            Some((self.vals[idx], self.inv_upems[idx]))
        } else {
            None
        }
    }

    #[inline]
    fn insert(&mut self, generation: u64, key: u64, units: i16, inv_upem: f64) {
        if self.generation != generation {
            self.keys.fill(u64::MAX);
            self.generation = generation;
        }
        let idx = Self::slot(key);
        self.keys[idx] = key;
        self.vals[idx] = units;
        self.inv_upems[idx] = inv_upem;
    }
}

type OutlineCacheSlot = Option<(u64, Arc<CachedOutline>)>;

struct TlOutlineCache {
    generation: u64,
    entries: Box<[OutlineCacheSlot]>,
}

impl TlOutlineCache {
    fn new() -> Self {
        Self {
            generation: 0,
            entries: vec![None; TL_DIRECT_CACHE_LEN].into_boxed_slice(),
        }
    }

    #[inline(always)]
    fn slot(key: u64) -> usize {
        ((key ^ (key >> 13) ^ (key >> 27)) as usize) & TL_DIRECT_CACHE_MASK
    }

    #[inline]
    fn get(&self, generation: u64, key: u64) -> Option<Arc<CachedOutline>> {
        if self.generation != generation {
            return None;
        }
        let idx = Self::slot(key);
        if let Some((k, ref arc)) = self.entries[idx]
            && k == key
        {
            return Some(Arc::clone(arc));
        }
        None
    }

    #[inline]
    fn insert(&mut self, generation: u64, key: u64, val: Arc<CachedOutline>) {
        if self.generation != generation {
            for slot in &mut self.entries {
                *slot = None;
            }
            self.generation = generation;
        }
        let idx = Self::slot(key);
        self.entries[idx] = Some((key, val));
    }
}

thread_local! {
    static TL_ASCII_SLOT: RefCell<AsciiSlot> = const { RefCell::new(None) };
    static TL_ADVANCE_CACHE: RefCell<TlF64Cache> = const { RefCell::new(TlF64Cache::new()) };
    static TL_CAT_KERN_CACHE: RefCell<TlKernUnitsCache> =
        const { RefCell::new(TlKernUnitsCache::new()) };
    static TL_OUTLINE_CACHE: RefCell<TlOutlineCache> = RefCell::new(TlOutlineCache::new());
}

fn caches() -> &'static MetricsCaches {
    CACHES.get_or_init(MetricsCaches::new)
}

#[inline]
fn ascii_kern_table(bold: bool) -> &'static AsciiKernTable {
    let lock = if bold {
        &ASCII_KERN_BOLD
    } else {
        &ASCII_KERN_REGULAR
    };
    lock.get_or_init(|| {
        let inv_upem = select_font('A', bold)
            .map(|s| 1.0 / f64::from(s.metrics.units_per_em.max(1)))
            .unwrap_or(0.0);
        AsciiKernTable::new(inv_upem)
    })
}

#[inline]
fn ascii_kern_table_for_category(
    category: font_env::FontCategory,
    bold: bool,
) -> &'static AsciiKernTable {
    let cat_idx = (category as usize).min(4);
    let bold_idx = usize::from(bold);
    ASCII_KERN_BY_CAT[cat_idx][bold_idx].get_or_init(|| {
        let inv_upem = font_env::select_system_slot(category, bold)
            .map(|s| 1.0 / f64::from(s.metrics.units_per_em.max(1)))
            .unwrap_or(0.0);
        AsciiKernTable::new(inv_upem)
    })
}

fn select_font(ch: char, bold: bool) -> Option<&'static SystemFaceSlot> {
    let cat = font_env::system_catalog();
    let is_cjk = is_wide_cjk(ch);
    if is_cjk {
        if bold {
            cat.cjk_sans_bold()
                .or_else(|| cat.cjk_serif_bold())
                .or_else(|| cat.cjk_sans_regular())
                .or_else(|| cat.cjk_serif_regular())
        } else {
            cat.cjk_sans_regular()
                .or_else(|| cat.cjk_serif_regular())
                .or_else(|| cat.cjk_sans_bold())
        }
    } else if bold {
        cat.latin_sans_bold()
            .or_else(|| cat.latin_serif_bold())
            .or_else(|| cat.latin_sans_regular())
            .or_else(|| cat.cjk_sans_bold())
    } else {
        cat.latin_sans_regular()
            .or_else(|| cat.latin_serif_regular())
            .or_else(|| cat.cjk_sans_regular())
    }
}

/// Resolve the first system face containing a non-zero glyph ID for `ch`,
/// loading fallback faces lazily so common documents only touch 1–2 font files.
fn select_font_with_glyph(ch: char, bold: bool) -> Option<(&'static SystemFaceSlot, GlyphId)> {
    let cat = font_env::system_catalog();
    if let Some(primary) = select_font(ch, bold)
        && let Some(gid) = primary.face.glyph_index(ch)
        && gid.0 != 0
    {
        return Some((primary, gid));
    }

    let check =
        |slot: Option<&'static SystemFaceSlot>| -> Option<(&'static SystemFaceSlot, GlyphId)> {
            let s = slot?;
            let gid = s.face.glyph_index(ch)?;
            (gid.0 != 0).then_some((s, gid))
        };

    if bold {
        check(cat.cjk_serif_bold())
            .or_else(|| check(cat.cjk_sans_bold()))
            .or_else(|| check(cat.cjk_serif_regular()))
            .or_else(|| check(cat.cjk_sans_regular()))
            .or_else(|| check(cat.latin_serif_bold()))
            .or_else(|| check(cat.latin_sans_regular()))
            .or_else(|| check(cat.unicode_fallback()))
    } else {
        check(cat.cjk_serif_regular())
            .or_else(|| check(cat.cjk_sans_regular()))
            .or_else(|| check(cat.latin_serif_regular()))
            .or_else(|| check(cat.latin_sans_regular()))
            .or_else(|| check(cat.mono_regular()))
            .or_else(|| check(cat.cjk_sans_bold()))
            .or_else(|| check(cat.unicode_fallback()))
    }
}

/// Quantize a CSS pixel font size to tenths of a pixel (`0.1 px` resolution, 16-bit).
#[inline(always)]
pub fn size_to_tenths(font_size_px: f64) -> u16 {
    (font_size_px.clamp(0.1, 6553.5) * 10.0).round() as u16
}

/// Bit-packed 64-bit glyph cache key:
/// - bits  0..21: Unicode scalar value (`ch as u32`, max `0x10FFFF`)
/// - bits 21..37: `size_tenths` (`u16`)
/// - bit  37:     `bold` flag
#[inline(always)]
pub const fn pack_glyph_key(ch: char, size_tenths: u16, bold: bool) -> u64 {
    (ch as u32 as u64) | ((size_tenths as u64) << 21) | ((bold as u64) << 37)
}

/// Bit-packed 64-bit styled glyph cache key distinguishing font category and italic style
/// without ever colliding with legacy [`pack_glyph_key`] entries (sentinel bit 42 = `1`):
/// - bits  0..21: Unicode scalar value (`ch as u32`, max `0x10FFFF`)
/// - bits 21..37: `size_tenths` (`u16`)
/// - bit  37:     `bold` flag
/// - bit  38:     `italic` flag
/// - bits 39..42: `FontCategory as u64` (`0..=4`)
/// - bit  42:     styled-key sentinel (`1`)
#[inline(always)]
pub(crate) const fn pack_styled_glyph_key(
    ch: char,
    size_tenths: u16,
    category: font_env::FontCategory,
    bold: bool,
    italic: bool,
) -> u64 {
    (ch as u32 as u64)
        | ((size_tenths as u64) << 21)
        | ((bold as u64) << 37)
        | ((italic as u64) << 38)
        | (((category as usize as u64) & 0x7) << 39)
        | (1u64 << 42)
}

/// Resolve the first system face containing a non-zero glyph ID for `ch` matching
/// `(category, bold, italic)`, returning `(slot, glyph_id, needs_synthetic_italic)`.
fn select_font_with_glyph_styled(
    ch: char,
    category: font_env::FontCategory,
    bold: bool,
    italic: bool,
) -> Option<(&'static SystemFaceSlot, GlyphId, bool)> {
    let is_cjk = is_wide_cjk(ch);
    let preferred_category = if is_cjk {
        match category {
            font_env::FontCategory::LatinSerif => font_env::FontCategory::CjkSerif,
            font_env::FontCategory::LatinSans => font_env::FontCategory::CjkSans,
            other => other,
        }
    } else if italic {
        match category {
            font_env::FontCategory::CjkSerif => font_env::FontCategory::LatinSerif,
            font_env::FontCategory::CjkSans => font_env::FontCategory::LatinSans,
            other => other,
        }
    } else {
        category
    };

    let (primary, synth_italic) =
        font_env::select_system_slot_styled(preferred_category, bold, italic);
    if let Some(slot) = primary
        && let Some(gid) = slot.face.glyph_index(ch)
        && gid.0 != 0
    {
        return Some((slot, gid, synth_italic));
    }

    // If italic Latin slot missed a non-Latin/extended glyph, try the requested category directly.
    if preferred_category != category {
        let (alt_slot, alt_synth) = font_env::select_system_slot_styled(category, bold, italic);
        if let Some(slot) = alt_slot
            && let Some(gid) = slot.face.glyph_index(ch)
            && gid.0 != 0
        {
            return Some((slot, gid, alt_synth));
        }
    }

    // Fallback to broad glyph-aware chain (applying synthetic shear when italic).
    select_font_with_glyph(ch, bold).map(|(slot, gid)| (slot, gid, italic))
}

/// Bit-packed 64-bit kerning pair cache key (collision-free across all Unicode pairs):
/// - bits  0..21: `prev` Unicode scalar value
/// - bits 21..42: `next` Unicode scalar value
/// - bits 42..58: `size_tenths` (`u16`)
/// - bit  58:     `bold` flag
#[inline(always)]
pub const fn pack_kern_key(prev: char, next: char, size_tenths: u16, bold: bool) -> u64 {
    (prev as u32 as u64)
        | ((next as u32 as u64) << 21)
        | ((size_tenths as u64) << 42)
        | ((bold as u64) << 58)
}

#[inline(always)]
const fn pack_ascii_table_key(size_tenths: u16, bold: bool) -> u32 {
    (size_tenths as u32) | ((bold as u32) << 16)
}

#[inline(always)]
const fn pack_styled_ascii_table_key(
    size_tenths: u16,
    category: font_env::FontCategory,
    bold: bool,
    italic: bool,
) -> u32 {
    (size_tenths as u32)
        | ((bold as u32) << 16)
        | ((italic as u32) << 17)
        | (((category as usize as u32) & 0x7) << 18)
        | (1u32 << 21)
}

/// Clear all font metrics, kerning, and glyph outline caches (primarily for benchmarks and tests).
pub fn clear_metrics_caches() {
    let c = caches();
    if let Ok(mut g) = c.ascii_tables.write() {
        g.clear();
    }
    if let Ok(mut g) = c.advances.write() {
        g.clear();
    }
    if let Ok(mut g) = c.kerns.write() {
        g.clear();
    }
    if let Ok(mut g) = c.outlines.write() {
        g.clear();
    }
    if let Some(t) = ASCII_KERN_REGULAR.get() {
        t.clear();
    }
    if let Some(t) = ASCII_KERN_BOLD.get() {
        t.clear();
    }
    for cat_pair in &ASCII_KERN_BY_CAT {
        for lock in cat_pair {
            if let Some(t) = lock.get() {
                t.clear();
            }
        }
    }
    CACHE_GENERATION.fetch_add(1, Ordering::Release);
}

/// Return current `(ascii_table_entries, non_ascii_advance_entries, outline_entries)` counts.
pub fn cache_stats() -> (usize, usize, usize) {
    let c = caches();
    let a = c.ascii_tables.read().map(|g| g.len()).unwrap_or(0);
    let m = c.advances.read().map(|g| g.len()).unwrap_or(0);
    let o = c.outlines.read().map(|g| g.len()).unwrap_or(0);
    (a, m, o)
}

/// Return current kerning cache entry count (lock-free ASCII table + non-ASCII packed `u64` map).
pub fn kerning_cache_len() -> usize {
    let ascii_reg = ASCII_KERN_REGULAR
        .get()
        .map(|t| t.populated.load(Ordering::Relaxed))
        .unwrap_or(0);
    let ascii_bold = ASCII_KERN_BOLD
        .get()
        .map(|t| t.populated.load(Ordering::Relaxed))
        .unwrap_or(0);
    let non_ascii = caches().kerns.read().map(|g| g.len()).unwrap_or(0);
    ascii_reg + ascii_bold + non_ascii
}

#[inline]
fn compute_glyph_advance_uncached(ch: char, font_size_px: f64, bold: bool) -> f64 {
    if is_pua_char(ch) {
        if let Some((slot, gid)) = select_font_with_glyph(ch, bold)
            && let Some(adv) = slot.face.glyph_hor_advance(gid)
            && adv > 0
        {
            let upem = f64::from(slot.metrics.units_per_em.max(1));
            return (f64::from(adv) / upem) * font_size_px;
        }
        return fallback_char_width_px(ch, font_size_px, bold);
    }

    if let Some((slot, gid)) = select_font_with_glyph(ch, bold)
        && let Some(adv) = slot.face.glyph_hor_advance(gid)
        && (adv > 0 || ch.is_whitespace() || is_old_hangul_combining_jamo(ch))
    {
        let upem = f64::from(slot.metrics.units_per_em.max(1));
        return (f64::from(adv) / upem) * font_size_px;
    }
    fallback_char_width_px(ch, font_size_px, bold)
}

fn get_or_build_ascii_table(size_tenths: u16, bold: bool) -> Arc<[f64; 128]> {
    let table_key = pack_ascii_table_key(size_tenths, bold);
    let generation = CACHE_GENERATION.load(Ordering::Acquire);

    if let Some(table) = TL_ASCII_SLOT.with(|slot| {
        let borrow = slot.borrow();
        if let Some((slot_gen, slot_key, ref tbl)) = *borrow
            && slot_gen == generation
            && slot_key == table_key
        {
            return Some(Arc::clone(tbl));
        }
        None
    }) {
        return table;
    }

    let c = caches();
    if let Ok(guard) = c.ascii_tables.read()
        && let Some(tbl) = guard.get(&table_key)
    {
        let cloned = Arc::clone(tbl);
        TL_ASCII_SLOT.with(|slot| {
            *slot.borrow_mut() = Some((generation, table_key, Arc::clone(&cloned)));
        });
        return cloned;
    }

    let effective_size = f64::from(size_tenths) / 10.0;
    let mut table = [0.0f64; 128];
    for (b, slot) in table.iter_mut().enumerate() {
        *slot = compute_glyph_advance_uncached(b as u8 as char, effective_size, bold);
    }
    let arc_tbl = Arc::new(table);

    if let Ok(mut guard) = c.ascii_tables.write() {
        guard.insert(table_key, Arc::clone(&arc_tbl));
    }
    TL_ASCII_SLOT.with(|slot| {
        *slot.borrow_mut() = Some((generation, table_key, Arc::clone(&arc_tbl)));
    });
    arc_tbl
}

/// Measure a single character's horizontal advance in CSS px using cached OpenType/TTF metrics
/// when available, with a flat `[f64; 128]` ASCII fast-path table and a bit-packed `u64` cache
/// for non-ASCII glyphs.
pub fn measure_glyph_advance_px(ch: char, font_size_px: f64, bold: bool) -> f64 {
    let size_tenths = size_to_tenths(font_size_px);
    let code = ch as u32;
    if code < 128 {
        let table = get_or_build_ascii_table(size_tenths, bold);
        return table[code as usize];
    }

    let key = pack_glyph_key(ch, size_tenths, bold);
    let c = caches();
    if let Ok(guard) = c.advances.read()
        && let Some(&adv) = guard.get(&key)
    {
        return adv;
    }

    let effective_size = f64::from(size_tenths) / 10.0;
    let adv = compute_glyph_advance_uncached(ch, effective_size, bold);
    if let Ok(mut guard) = c.advances.write() {
        guard.insert(key, adv);
    }
    adv
}

/// Extract horizontal pair kerning in font design units from either the legacy `kern` table
/// or the OpenType `GPOS` `kern` feature (`PairAdjustment` Format 1 & Format 2).
fn lookup_face_kerning_units(face: &Face<'_>, gid1: GlyphId, gid2: GlyphId) -> i16 {
    if let Some(kern) = face.tables().kern {
        for st in kern.subtables {
            if st.horizontal
                && !st.variable
                && !st.has_cross_stream
                && let Some(val) = st.glyphs_kerning(gid1, gid2)
                && val != 0
            {
                return val;
            }
        }
    }

    if let Some(gpos) = face.tables().gpos {
        let kern_tag = Tag::from_bytes(b"kern");
        for feature in gpos.features {
            if feature.tag != kern_tag {
                continue;
            }
            for lookup_idx in feature.lookup_indices {
                if let Some(lookup) = gpos.lookups.get(lookup_idx) {
                    for subtable in lookup
                        .subtables
                        .into_iter::<ttf_parser::gpos::PositioningSubtable<'_>>()
                    {
                        if let ttf_parser::gpos::PositioningSubtable::Pair(pair) = subtable {
                            match pair {
                                ttf_parser::gpos::PairAdjustment::Format1 { coverage, sets } => {
                                    if let Some(cov_idx) = coverage.get(gid1)
                                        && let Some(set) = sets.get(cov_idx)
                                        && let Some((v1, _)) = set.get(gid2)
                                        && v1.x_advance != 0
                                    {
                                        return v1.x_advance;
                                    }
                                }
                                ttf_parser::gpos::PairAdjustment::Format2 {
                                    coverage,
                                    classes,
                                    matrix,
                                } => {
                                    if coverage.get(gid1).is_some() {
                                        let c1 = classes.0.get(gid1);
                                        let c2 = classes.1.get(gid2);
                                        if let Some((v1, _)) = matrix.get((c1, c2))
                                            && v1.x_advance != 0
                                        {
                                            return v1.x_advance;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    0
}

fn compute_kerning_units_uncached(prev: char, next: char, bold: bool) -> i16 {
    let Some(slot) = select_font(prev, bold) else {
        return 0;
    };
    let (Some(g1), Some(g2)) = (slot.face.glyph_index(prev), slot.face.glyph_index(next)) else {
        return 0;
    };
    if g1.0 == 0 || g2.0 == 0 {
        return 0;
    }
    lookup_face_kerning_units(&slot.face, g1, g2)
}

fn compute_kerning_uncached(prev: char, next: char, font_size_px: f64, bold: bool) -> f64 {
    let Some(slot) = select_font(prev, bold) else {
        return 0.0;
    };
    let (Some(g1), Some(g2)) = (slot.face.glyph_index(prev), slot.face.glyph_index(next)) else {
        return 0.0;
    };
    if g1.0 == 0 || g2.0 == 0 {
        return 0.0;
    }
    let kern_units = lookup_face_kerning_units(&slot.face, g1, g2);
    if kern_units == 0 {
        return 0.0;
    }
    let upem = f64::from(slot.metrics.units_per_em.max(1));
    (f64::from(kern_units) / upem) * font_size_px
}

/// Fast pair kerning adjustment in CSS px for `(prev, next)` at `font_size_px`.
/// - ASCII pairs use a **lock-free** flat `[AtomicI32; 128 * 128]` design-unit cache (zero `RwLock` contention).
/// - Non-ASCII pairs use the collision-free bit-packed `u64` key cache (`pack_kern_key`).
#[inline]
pub fn measure_kerning_px(prev: char, next: char, font_size_px: f64, bold: bool) -> f64 {
    let p_code = prev as u32;
    let n_code = next as u32;

    // Lock-free ASCII hot path (0 RwLock acquisitions, 0 allocations, 0 hashing)
    if p_code < 128 && n_code < 128 {
        if p_code < 32 || n_code < 32 || p_code == 127 || n_code == 127 {
            return 0.0;
        }
        let table = ascii_kern_table(bold);
        let idx = (p_code as usize) * 128 + (n_code as usize);
        let raw = table.entries[idx].load(Ordering::Relaxed);
        let units = if raw != ASCII_KERN_UNCOMPUTED {
            raw
        } else {
            let computed = i32::from(compute_kerning_units_uncached(prev, next, bold));
            if table.entries[idx].swap(computed, Ordering::Relaxed) == ASCII_KERN_UNCOMPUTED {
                table.populated.fetch_add(1, Ordering::Relaxed);
            }
            computed
        };
        if units == 0 {
            return 0.0;
        }
        let effective_size = f64::from(size_to_tenths(font_size_px)) / 10.0;
        return f64::from(units) * table.inv_upem * effective_size;
    }

    // Fast skip for control, CJK-to-CJK, Old Hangul, and PUA pairs.
    if prev.is_control()
        || next.is_control()
        || (is_wide_cjk(prev) && is_wide_cjk(next))
        || is_pua_char(prev)
        || is_pua_char(next)
        || is_old_hangul_jamo(prev)
        || is_old_hangul_jamo(next)
    {
        return 0.0;
    }

    let size_tenths = size_to_tenths(font_size_px);
    let key = pack_kern_key(prev, next, size_tenths, bold);
    let c = caches();
    if let Ok(guard) = c.kerns.read()
        && let Some(&k) = guard.get(&key)
    {
        return k;
    }

    let effective_size = f64::from(size_tenths) / 10.0;
    let k = compute_kerning_uncached(prev, next, effective_size, bold);
    if let Ok(mut guard) = c.kerns.write() {
        guard.insert(key, k);
    }
    k
}

pub fn fallback_char_width_px(ch: char, font_size_px: f64, bold: bool) -> f64 {
    let base = if is_pua_char(ch) || is_wide_cjk(ch) {
        1.0
    } else if ch == ' ' {
        0.33
    } else if ch.is_ascii_uppercase() {
        0.64
    } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
        0.54
    } else {
        0.5
    };
    font_size_px * base * if bold { 1.05 } else { 1.0 }
}

/// Returns `true` if `c` is an Old/Conjoining Hangul Jamo character
/// (`U+1100..=U+11FF`, Hangul Jamo Extended-A `U+A960..=U+A97F`, or Extended-B `U+D7B0..=U+D7FF`).
#[inline]
pub fn is_old_hangul_jamo(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF | 0xA960..=0xA97F | 0xD7B0..=0xD7FF
    )
}

/// Leading consonant (Choseong) Jamo (`U+1100..=U+115F`, `U+A960..=U+A97F`).
#[inline]
pub fn is_old_hangul_choseong(c: char) -> bool {
    matches!(c as u32, 0x1100..=0x115F | 0xA960..=0xA97F)
}

/// Medial vowel (Jungseong) Jamo (`U+1160..=U+11A7`, `U+D7B0..=U+D7C6`).
#[inline]
pub fn is_old_hangul_jungseong(c: char) -> bool {
    matches!(c as u32, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6)
}

/// Trailing consonant (Jongseong) Jamo (`U+11A8..=U+11FF`, `U+D7CB..=U+D7FB`).
#[inline]
pub fn is_old_hangul_jongseong(c: char) -> bool {
    matches!(c as u32, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB)
}

/// Combining (non-leading) Hangul Jamo (`Jungseong` or `Jongseong`) that compose with a preceding Jamo.
#[inline]
pub fn is_old_hangul_combining_jamo(c: char) -> bool {
    is_old_hangul_jungseong(c) || is_old_hangul_jongseong(c)
}

/// Returns `true` if `c` lies in the Unicode Private Use Area (`U+E000..=U+F8FF`),
/// commonly used by Hancom for Old Hangul precomposed glyphs and custom symbols.
#[inline]
pub fn is_pua_char(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF)
}

/// Returns `true` if `c` lies in the Hancom Old-Hangul / legacy symbol PUA range (`U+E0BC..=U+F8F7`).
#[inline]
pub fn is_hancom_pua_char(c: char) -> bool {
    matches!(c as u32, 0xE0BC..=0xF8F7)
}

/// Losslessly compose a modern Hangul Conjoining Jamo sequence `(L, V, optional T)` into a
/// precomposed NFC Hangul Syllable (`U+AC00..=U+D7A3`) per Unicode Standard §3.12.
/// Returns `None` for archaic/Old-Hangul Jamo outside the modern `L(19) × V(21) × T(28)` table.
#[inline]
pub fn try_compose_hangul_jamo(l: char, v: char, t: Option<char>) -> Option<char> {
    let l_cp = l as u32;
    let v_cp = v as u32;
    if !(0x1100..=0x1112).contains(&l_cp) || !(0x1161..=0x1175).contains(&v_cp) {
        return None;
    }
    let l_idx = l_cp - 0x1100;
    let v_idx = v_cp - 0x1161;
    let t_idx = match t {
        None => 0,
        Some(tc) => {
            let t_cp = tc as u32;
            if !(0x11A8..=0x11C2).contains(&t_cp) {
                return None;
            }
            (t_cp - 0x11A8) + 1
        }
    };
    let syllable_cp = 0xAC00 + (l_idx * 21 + v_idx) * 28 + t_idx;
    char::from_u32(syllable_cp)
}

/// Measure a single character's horizontal advance using a resolved `FontCategory` face first,
/// falling back to the glyph-aware system fallback chain when the preferred category lacks `ch`.
pub fn measure_glyph_advance_for_category_px(
    ch: char,
    category: font_env::FontCategory,
    font_size_px: f64,
    bold: bool,
) -> f64 {
    if is_pua_char(ch) {
        return measure_glyph_advance_px(ch, font_size_px, bold).max(font_size_px * 0.85);
    }
    if let Some(slot) = font_env::select_system_slot(category, bold)
        && let Some(gid) = slot.face.glyph_index(ch)
        && gid.0 != 0
        && let Some(adv) = slot.face.glyph_hor_advance(gid)
        && (adv > 0 || ch.is_whitespace() || is_old_hangul_combining_jamo(ch))
    {
        let upem = f64::from(slot.metrics.units_per_em.max(1));
        return (f64::from(adv) / upem) * font_size_px;
    }
    measure_glyph_advance_px(ch, font_size_px, bold)
}

/// Measure inter-word space (`U+0020`) advance obeying Hancom `use_font_space`:
/// - `use_font_space = false`: canonical half-em (`0.5 * font_size_px`)
/// - `use_font_space = true`: actual `U+0020` glyph advance from the resolved font face.
#[inline]
pub fn measure_font_space_advance_px(
    category: font_env::FontCategory,
    font_size_px: f64,
    bold: bool,
    use_font_space: bool,
) -> f64 {
    if use_font_space {
        measure_glyph_advance_for_category_px(' ', category, font_size_px, bold)
    } else {
        font_size_px * 0.5
    }
}

/// Measure pairwise OpenType `kern`/`GPOS` horizontal kerning in CSS px using a resolved `FontCategory`.
pub fn measure_kerning_for_category_px(
    prev: char,
    next: char,
    category: font_env::FontCategory,
    font_size_px: f64,
    bold: bool,
) -> f64 {
    if prev.is_control()
        || next.is_control()
        || (is_wide_cjk(prev) && is_wide_cjk(next))
        || is_pua_char(prev)
        || is_pua_char(next)
        || is_old_hangul_jamo(prev)
        || is_old_hangul_jamo(next)
    {
        return 0.0;
    }

    let p_code = prev as u32;
    let n_code = next as u32;
    if p_code < 128 && n_code < 128 {
        let table = ascii_kern_table_for_category(category, bold);
        if table.inv_upem == 0.0 {
            return measure_kerning_px(prev, next, font_size_px, bold);
        }
        let idx = ((p_code as usize) << 7) | (n_code as usize);
        let cached = table.entries[idx].load(Ordering::Relaxed);
        let units = if cached != ASCII_KERN_UNCOMPUTED {
            cached
        } else {
            let computed = if let Some(slot) = font_env::select_system_slot(category, bold)
                && let (Some(g1), Some(g2)) =
                    (slot.face.glyph_index(prev), slot.face.glyph_index(next))
                && g1.0 != 0
                && g2.0 != 0
            {
                i32::from(lookup_face_kerning_units(&slot.face, g1, g2))
            } else {
                0
            };
            if table.entries[idx]
                .compare_exchange(
                    ASCII_KERN_UNCOMPUTED,
                    computed,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                table.populated.fetch_add(1, Ordering::Relaxed);
            }
            computed
        };
        return if units == 0 {
            0.0
        } else {
            (f64::from(units) * table.inv_upem) * font_size_px
        };
    }

    let generation = CACHE_GENERATION.load(Ordering::Acquire);
    let pair_key = (p_code as u64)
        | ((n_code as u64) << 21)
        | (((category as usize as u64) & 0x7) << 42)
        | ((bold as u64) << 45);
    if let Some((units, inv_upem)) =
        TL_CAT_KERN_CACHE.with(|c| c.borrow().get(generation, pair_key))
    {
        return if units == 0 {
            0.0
        } else {
            (f64::from(units) * inv_upem) * font_size_px
        };
    }

    if let Some(slot) = font_env::select_system_slot(category, bold)
        && let (Some(g1), Some(g2)) = (slot.face.glyph_index(prev), slot.face.glyph_index(next))
        && g1.0 != 0
        && g2.0 != 0
    {
        let units = lookup_face_kerning_units(&slot.face, g1, g2);
        let inv_upem = 1.0 / f64::from(slot.metrics.units_per_em.max(1));
        TL_CAT_KERN_CACHE.with(|c| c.borrow_mut().insert(generation, pair_key, units, inv_upem));
        if units == 0 {
            return 0.0;
        }
        return (f64::from(units) * inv_upem) * font_size_px;
    }
    let fallback = measure_kerning_px(prev, next, font_size_px, bold);
    if fallback == 0.0 {
        TL_CAT_KERN_CACHE.with(|c| c.borrow_mut().insert(generation, pair_key, 0, 0.0));
    }
    fallback
}

pub fn is_wide_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xE000..=0xF8FF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
    )
}

/// Measure a cluster/run taking Old Hangul Jamo composition (`L+ V+ T*` occupies a single syllable
/// cell width), Boxed-PUA full-width cells, and OpenType pair kerning into account.
pub fn measure_cluster_width_px(cluster: &str, font_size_px: f64, bold: bool) -> f64 {
    let mut total = 0.0;
    let mut prev: Option<char> = None;
    let mut in_hangul_syllable = false;

    for ch in cluster.chars() {
        if is_old_hangul_choseong(ch) {
            if !prev.is_some_and(is_old_hangul_choseong) {
                let adv = measure_glyph_advance_px(ch, font_size_px, bold);
                total += adv.max(font_size_px * 0.85);
            }
            in_hangul_syllable = true;
        } else if is_old_hangul_combining_jamo(ch) {
            if !in_hangul_syllable {
                let adv = measure_glyph_advance_px(ch, font_size_px, bold);
                total += adv.max(font_size_px * 0.85);
                in_hangul_syllable = true;
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                total += measure_kerning_px(p, ch, font_size_px, bold);
            }
            let adv = measure_glyph_advance_px(ch, font_size_px, bold);
            if is_pua_char(ch) {
                total += adv.max(font_size_px * 0.85);
            } else {
                total += adv;
            }
        }
        prev = Some(ch);
    }

    total
}

struct RelativePathCollector {
    scale: f64,
    cmds: Vec<PathCmd>,
}

impl OutlineBuilder for RelativePathCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::MoveTo {
            x: f64::from(x) * self.scale,
            y: -f64::from(y) * self.scale,
        });
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::LineTo {
            x: f64::from(x) * self.scale,
            y: -f64::from(y) * self.scale,
        });
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::QuadTo {
            x1: f64::from(x1) * self.scale,
            y1: -f64::from(y1) * self.scale,
            x: f64::from(x) * self.scale,
            y: -f64::from(y) * self.scale,
        });
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::CurveTo {
            x1: f64::from(x1) * self.scale,
            y1: -f64::from(y1) * self.scale,
            x2: f64::from(x2) * self.scale,
            y2: -f64::from(y2) * self.scale,
            x: f64::from(x) * self.scale,
            y: -f64::from(y) * self.scale,
        });
    }

    fn close(&mut self) {
        self.cmds.push(PathCmd::Close);
    }
}

/// Emit a deterministic hollow framed glyph box (outer CW + inner CCW contour) for missing/PUA glyphs
/// so no visible character is ever silently dropped.
fn push_boxed_fallback_glyph(cmds: &mut Vec<PathCmd>, advance: f64, font_size_px: f64) {
    let w = (advance * 0.78).max(font_size_px * 0.55);
    let x0 = (advance - w) * 0.5;
    let h = font_size_px * 0.78;
    let y_top = -h;
    let y_bot = 0.0;
    let stroke = (font_size_px * 0.08).clamp(0.7, 2.0);

    cmds.push(PathCmd::MoveTo { x: x0, y: y_top });
    cmds.push(PathCmd::LineTo {
        x: x0 + w,
        y: y_top,
    });
    cmds.push(PathCmd::LineTo {
        x: x0 + w,
        y: y_bot,
    });
    cmds.push(PathCmd::LineTo { x: x0, y: y_bot });
    cmds.push(PathCmd::Close);

    if w > stroke * 2.5 && h > stroke * 2.5 {
        let ix0 = x0 + stroke;
        let ix1 = x0 + w - stroke;
        let iy0 = y_top + stroke;
        let iy1 = y_bot - stroke;
        cmds.push(PathCmd::MoveTo { x: ix0, y: iy0 });
        cmds.push(PathCmd::LineTo { x: ix0, y: iy1 });
        cmds.push(PathCmd::LineTo { x: ix1, y: iy1 });
        cmds.push(PathCmd::LineTo { x: ix1, y: iy0 });
        cmds.push(PathCmd::Close);
    }
}

fn get_or_build_outline(ch: char, size_tenths: u16, bold: bool) -> Arc<CachedOutline> {
    let key = pack_glyph_key(ch, size_tenths, bold);
    let c = caches();
    if let Ok(guard) = c.outlines.read()
        && let Some(entry) = guard.get(&key)
    {
        return Arc::clone(entry);
    }

    let font_size_px = f64::from(size_tenths) / 10.0;
    let mut outlined = false;
    let mut advance = fallback_char_width_px(ch, font_size_px, bold);
    let mut cmds = Vec::new();

    if let Some((slot, gid)) = select_font_with_glyph(ch, bold) {
        let upem = f64::from(slot.metrics.units_per_em.max(1));
        let scale = font_size_px / upem;
        if let Some(adv) = slot.face.glyph_hor_advance(gid)
            && (adv > 0 || ch.is_whitespace() || is_old_hangul_combining_jamo(ch))
        {
            advance = f64::from(adv) * scale;
        }
        let mut collector = RelativePathCollector {
            scale,
            cmds: Vec::with_capacity(24),
        };
        if slot.face.outline_glyph(gid, &mut collector).is_some() && !collector.cmds.is_empty() {
            cmds = collector.cmds;
            outlined = true;
        }
    }

    if !outlined && !ch.is_whitespace() && !ch.is_control() {
        if is_pua_char(ch) || is_old_hangul_jamo(ch) {
            advance = advance.max(font_size_px * 0.9);
        }
        push_boxed_fallback_glyph(&mut cmds, advance, font_size_px);
    }

    let entry = Arc::new(CachedOutline {
        advance,
        cmds,
        pdf_rel_path: OnceLock::new(),
    });
    if let Ok(mut guard) = c.outlines.write() {
        guard.insert(key, Arc::clone(&entry));
    }
    entry
}

#[inline]
fn compute_glyph_advance_styled_uncached(
    ch: char,
    category: font_env::FontCategory,
    effective_size: f64,
    bold: bool,
    italic: bool,
) -> f64 {
    if let Some((slot, gid, _)) = select_font_with_glyph_styled(ch, category, bold, italic)
        && let Some(raw_adv) = slot.face.glyph_hor_advance(gid)
        && (raw_adv > 0 || ch.is_whitespace() || is_old_hangul_combining_jamo(ch))
    {
        let upem = f64::from(slot.metrics.units_per_em.max(1));
        (f64::from(raw_adv) / upem) * effective_size
    } else {
        fallback_char_width_px(ch, effective_size, bold)
    }
}

fn get_or_build_styled_ascii_table(
    size_tenths: u16,
    category: font_env::FontCategory,
    bold: bool,
    italic: bool,
) -> Arc<[f64; 128]> {
    let table_key = pack_styled_ascii_table_key(size_tenths, category, bold, italic);
    let generation = CACHE_GENERATION.load(Ordering::Acquire);

    if let Some(table) = TL_ASCII_SLOT.with(|slot| {
        let borrow = slot.borrow();
        if let Some((slot_gen, slot_key, ref tbl)) = *borrow
            && slot_gen == generation
            && slot_key == table_key
        {
            return Some(Arc::clone(tbl));
        }
        None
    }) {
        return table;
    }

    let c = caches();
    if let Ok(guard) = c.ascii_tables.read()
        && let Some(tbl) = guard.get(&table_key)
    {
        let cloned = Arc::clone(tbl);
        TL_ASCII_SLOT.with(|slot| {
            *slot.borrow_mut() = Some((generation, table_key, Arc::clone(&cloned)));
        });
        return cloned;
    }

    let effective_size = f64::from(size_tenths) / 10.0;
    let mut table = [0.0f64; 128];
    for (b, slot) in table.iter_mut().enumerate() {
        *slot = compute_glyph_advance_styled_uncached(
            b as u8 as char,
            category,
            effective_size,
            bold,
            italic,
        );
    }
    let arc_tbl = Arc::new(table);

    if let Ok(mut guard) = c.ascii_tables.write() {
        guard.insert(table_key, Arc::clone(&arc_tbl));
    }
    TL_ASCII_SLOT.with(|slot| {
        *slot.borrow_mut() = Some((generation, table_key, Arc::clone(&arc_tbl)));
    });
    arc_tbl
}

/// Measure a single character's horizontal advance in CSS px using the styled
/// `(category, bold, italic)` face with a thread-local `[f64; 128]` ASCII fast path
/// and bit-packed non-ASCII caching.
pub(crate) fn measure_glyph_advance_styled_px(
    ch: char,
    category: font_env::FontCategory,
    font_size_px: f64,
    bold: bool,
    italic: bool,
) -> f64 {
    let size_tenths = size_to_tenths(font_size_px);
    let code = ch as u32;
    if code < 128 {
        let table = get_or_build_styled_ascii_table(size_tenths, category, bold, italic);
        return table[code as usize];
    }

    let key = pack_styled_glyph_key(ch, size_tenths, category, bold, italic);
    let generation = CACHE_GENERATION.load(Ordering::Acquire);
    if let Some(adv) = TL_ADVANCE_CACHE.with(|c| c.borrow().get(generation, key)) {
        return adv;
    }

    let c = caches();
    if let Ok(guard) = c.advances.read()
        && let Some(&adv) = guard.get(&key)
    {
        TL_ADVANCE_CACHE.with(|c| c.borrow_mut().insert(generation, key, adv));
        return adv;
    }

    let effective_size = f64::from(size_tenths) / 10.0;
    let adv = compute_glyph_advance_styled_uncached(ch, category, effective_size, bold, italic);
    if let Ok(mut guard) = c.advances.write() {
        guard.insert(key, adv);
    }
    TL_ADVANCE_CACHE.with(|c| c.borrow_mut().insert(generation, key, adv));
    adv
}

fn get_or_build_outline_styled(
    ch: char,
    size_tenths: u16,
    category: font_env::FontCategory,
    bold: bool,
    italic: bool,
) -> Arc<CachedOutline> {
    let key = pack_styled_glyph_key(ch, size_tenths, category, bold, italic);
    let generation = CACHE_GENERATION.load(Ordering::Acquire);
    if let Some(entry) = TL_OUTLINE_CACHE.with(|c| c.borrow().get(generation, key)) {
        return entry;
    }

    let c = caches();
    if let Ok(guard) = c.outlines.read()
        && let Some(entry) = guard.get(&key)
    {
        let cloned = Arc::clone(entry);
        TL_OUTLINE_CACHE.with(|c| c.borrow_mut().insert(generation, key, Arc::clone(&cloned)));
        return cloned;
    }

    let font_size_px = f64::from(size_tenths) / 10.0;
    let mut outlined = false;
    let mut advance = fallback_char_width_px(ch, font_size_px, bold);
    let mut cmds = Vec::new();
    let mut needs_shear = italic;

    if let Some((slot, gid, synth_italic)) =
        select_font_with_glyph_styled(ch, category, bold, italic)
    {
        needs_shear = synth_italic;
        let upem = f64::from(slot.metrics.units_per_em.max(1));
        let scale = font_size_px / upem;
        if let Some(adv) = slot.face.glyph_hor_advance(gid)
            && (adv > 0 || ch.is_whitespace() || is_old_hangul_combining_jamo(ch))
        {
            advance = f64::from(adv) * scale;
        }
        let mut collector = RelativePathCollector {
            scale,
            cmds: Vec::with_capacity(24),
        };
        if slot.face.outline_glyph(gid, &mut collector).is_some() && !collector.cmds.is_empty() {
            cmds = collector.cmds;
            outlined = true;
        }
    }

    if !outlined && !ch.is_whitespace() && !ch.is_control() {
        if is_pua_char(ch) || is_old_hangul_jamo(ch) {
            advance = advance.max(font_size_px * 0.9);
        }
        push_boxed_fallback_glyph(&mut cmds, advance, font_size_px);
    }

    if needs_shear && !cmds.is_empty() {
        cmds = shear_path_cmds(&cmds, 0.0, 12.0);
    }

    let entry = Arc::new(CachedOutline {
        advance,
        cmds,
        pdf_rel_path: OnceLock::new(),
    });
    if let Ok(mut guard) = c.outlines.write() {
        guard.insert(key, Arc::clone(&entry));
    }
    TL_OUTLINE_CACHE.with(|c| c.borrow_mut().insert(generation, key, Arc::clone(&entry)));
    entry
}

/// Stream cached per-glyph PDF path strings directly into `out` using per-glyph `cm` translation,
/// avoiding intermediate `Vec<PathCmd>` allocations and repeated `write_f2` formatting on dense CJK serif outlines.
/// Returns `true` if at least one glyph path was emitted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn write_text_run_pdf_paths(
    out: &mut String,
    text: &str,
    x: f64,
    baseline_y: f64,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    ratio_percent: u16,
    spacing_percent: i16,
    color: crate::units::ColorRef,
    page_h_pt: f64,
) -> bool {
    const PX_TO_PT: f64 = 72.0 / 96.0;
    let (_, category, _) = font_env::classify_hancom_alias(font_family);
    let size_tenths = size_to_tenths(font_size_px);
    let ratio = f64::from(ratio_percent.max(10)) / 100.0;
    let has_ratio = (ratio - 1.0).abs() > 1e-6;
    let spacing_mult = (1.0 + f64::from(spacing_percent) / 100.0).max(0.4);
    let mut pen_x = x;
    let mut prev: Option<char> = None;
    let mut syllable_origin_x = x;
    let mut in_hangul_syllable = false;
    let mut emitted_any = false;

    for ch in text.chars() {
        let cached = get_or_build_outline_styled(ch, size_tenths, category, bold, italic);
        let (draw_x, draw_y, advance_step) = if is_old_hangul_choseong(ch) {
            if prev.is_some_and(is_old_hangul_choseong) {
                (syllable_origin_x, baseline_y, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else if is_old_hangul_combining_jamo(ch) {
            if in_hangul_syllable {
                let y_off = if is_old_hangul_jongseong(ch) {
                    font_size_px * 0.08
                } else {
                    0.0
                };
                (syllable_origin_x, baseline_y + y_off, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                let kern = measure_kerning_for_category_px(p, ch, category, font_size_px, bold);
                pen_x += kern * ratio;
            }
            let base_adv = if is_pua_char(ch) {
                cached.advance.max(font_size_px * 0.85)
            } else {
                cached.advance
            };
            (pen_x, baseline_y, base_adv * ratio * spacing_mult)
        };

        let rel_pdf = cached.pdf_rel_path();
        if !rel_pdf.is_empty() {
            if !emitted_any {
                out.push_str("q ");
                crate::renderer::fast_fmt::write_pdf_rgb(out, color);
                out.push_str(" rg\n");
                emitted_any = true;
            }
            out.push_str("q ");
            if has_ratio {
                write_f3(out, ratio);
            } else {
                out.push('1');
            }
            out.push_str(" 0 0 1 ");
            write_f3(out, draw_x * PX_TO_PT);
            out.push(' ');
            write_f3(out, page_h_pt - draw_y * PX_TO_PT);
            out.push_str(" cm ");
            out.push_str(rel_pdf);
            out.push_str("f Q\n");
        }
        pen_x += advance_step;
        prev = Some(ch);
    }

    if emitted_any {
        out.push_str("Q\n");
    }
    emitted_any
}

/// Extract vector glyph outline commands for a string at `(x, baseline_y)` honoring
/// `font_family` (serif/sans/monospace/CJK category), `bold`, `italic` (native italic face
/// or deterministic 12° baseline shear), horizontal `ratio_percent`, and `spacing_percent`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn outline_text_run_with_font(
    text: &str,
    x: f64,
    baseline_y: f64,
    font_family: &str,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    ratio_percent: u16,
    spacing_percent: i16,
) -> (Vec<PathCmd>, f64) {
    let (_, category, _) = font_env::classify_hancom_alias(font_family);
    outline_text_run_for_category(
        text,
        x,
        baseline_y,
        category,
        font_size_px,
        bold,
        italic,
        ratio_percent,
        spacing_percent,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn outline_text_run_for_category(
    text: &str,
    x: f64,
    baseline_y: f64,
    category: font_env::FontCategory,
    font_size_px: f64,
    bold: bool,
    italic: bool,
    ratio_percent: u16,
    spacing_percent: i16,
) -> (Vec<PathCmd>, f64) {
    let size_tenths = size_to_tenths(font_size_px);
    let ratio = f64::from(ratio_percent.max(10)) / 100.0;
    let spacing_mult = (1.0 + f64::from(spacing_percent) / 100.0).max(0.4);
    let mut cmds = Vec::with_capacity(text.len() * 16);
    let mut pen_x = x;
    let mut prev: Option<char> = None;
    let mut syllable_origin_x = x;
    let mut in_hangul_syllable = false;

    for ch in text.chars() {
        let cached = get_or_build_outline_styled(ch, size_tenths, category, bold, italic);

        let (draw_x, draw_y, advance_step) = if is_old_hangul_choseong(ch) {
            if prev.is_some_and(is_old_hangul_choseong) {
                (syllable_origin_x, baseline_y, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else if is_old_hangul_combining_jamo(ch) {
            if in_hangul_syllable {
                let y_off = if is_old_hangul_jongseong(ch) {
                    font_size_px * 0.08
                } else {
                    0.0
                };
                (syllable_origin_x, baseline_y + y_off, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                let kern = measure_kerning_for_category_px(p, ch, category, font_size_px, bold);
                pen_x += kern * ratio;
            }
            let base_adv = if is_pua_char(ch) {
                cached.advance.max(font_size_px * 0.85)
            } else {
                cached.advance
            };
            (pen_x, baseline_y, base_adv * ratio * spacing_mult)
        };

        for cmd in &cached.cmds {
            cmds.push(match *cmd {
                PathCmd::MoveTo { x: gx, y: gy } => PathCmd::MoveTo {
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::LineTo { x: gx, y: gy } => PathCmd::LineTo {
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::QuadTo {
                    x1,
                    y1,
                    x: gx,
                    y: gy,
                } => PathCmd::QuadTo {
                    x1: draw_x + x1 * ratio,
                    y1: draw_y + y1,
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::CurveTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x: gx,
                    y: gy,
                } => PathCmd::CurveTo {
                    x1: draw_x + x1 * ratio,
                    y1: draw_y + y1,
                    x2: draw_x + x2 * ratio,
                    y2: draw_y + y2,
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::Close => PathCmd::Close,
            });
        }
        pen_x += advance_step;
        prev = Some(ch);
    }

    (cmds, pen_x - x)
}

/// Extract vector glyph outline commands for a string at `(x, baseline_y)`.
/// Uses the bit-keyed outline cache to avoid repeated font parsing and outline extraction.
/// Returns `(cmds, total_advance_px)`.
pub fn outline_text_run(
    text: &str,
    x: f64,
    baseline_y: f64,
    font_size_px: f64,
    bold: bool,
) -> (Vec<PathCmd>, f64) {
    outline_text_run_styled(text, x, baseline_y, font_size_px, bold, 100, 0)
}

/// Extract vector glyph outline commands with horizontal scaling (`ratio_percent`, default 100),
/// character spacing (`spacing_percent`, default 0), OpenType pair kerning, and safe Old Hangul /
/// Boxed-PUA cluster composition matching `layout::measure_text_px`.
/// Returns `(cmds, total_advance_px)`.
pub fn outline_text_run_styled(
    text: &str,
    x: f64,
    baseline_y: f64,
    font_size_px: f64,
    bold: bool,
    ratio_percent: u16,
    spacing_percent: i16,
) -> (Vec<PathCmd>, f64) {
    let size_tenths = size_to_tenths(font_size_px);
    let ratio = f64::from(ratio_percent.max(10)) / 100.0;
    let spacing_mult = (1.0 + f64::from(spacing_percent) / 100.0).max(0.4);
    let mut cmds = Vec::with_capacity(text.len() * 16);
    let mut pen_x = x;
    let mut prev: Option<char> = None;
    let mut syllable_origin_x = x;
    let mut in_hangul_syllable = false;

    for ch in text.chars() {
        let cached = get_or_build_outline(ch, size_tenths, bold);

        let (draw_x, draw_y, advance_step) = if is_old_hangul_choseong(ch) {
            if prev.is_some_and(is_old_hangul_choseong) {
                (syllable_origin_x, baseline_y, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else if is_old_hangul_combining_jamo(ch) {
            if in_hangul_syllable {
                let y_off = if is_old_hangul_jongseong(ch) {
                    font_size_px * 0.08
                } else {
                    0.0
                };
                (syllable_origin_x, baseline_y + y_off, 0.0)
            } else {
                syllable_origin_x = pen_x;
                in_hangul_syllable = true;
                let cell_adv = cached.advance.max(font_size_px * 0.85) * ratio * spacing_mult;
                (pen_x, baseline_y, cell_adv)
            }
        } else {
            in_hangul_syllable = false;
            if let Some(p) = prev {
                let kern = measure_kerning_px(p, ch, font_size_px, bold);
                pen_x += kern * ratio;
            }
            let base_adv = if is_pua_char(ch) {
                cached.advance.max(font_size_px * 0.85)
            } else {
                cached.advance
            };
            (pen_x, baseline_y, base_adv * ratio * spacing_mult)
        };

        for cmd in &cached.cmds {
            cmds.push(match *cmd {
                PathCmd::MoveTo { x: gx, y: gy } => PathCmd::MoveTo {
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::LineTo { x: gx, y: gy } => PathCmd::LineTo {
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::QuadTo {
                    x1,
                    y1,
                    x: gx,
                    y: gy,
                } => PathCmd::QuadTo {
                    x1: draw_x + x1 * ratio,
                    y1: draw_y + y1,
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::CurveTo {
                    x1,
                    y1,
                    x2,
                    y2,
                    x: gx,
                    y: gy,
                } => PathCmd::CurveTo {
                    x1: draw_x + x1 * ratio,
                    y1: draw_y + y1,
                    x2: draw_x + x2 * ratio,
                    y2: draw_y + y2,
                    x: draw_x + gx * ratio,
                    y: draw_y + gy,
                },
                PathCmd::Close => PathCmd::Close,
            });
        }
        pen_x += advance_step;
        prev = Some(ch);
    }

    (cmds, pen_x - x)
}

/// Rotate a slice of `PathCmd` clockwise by `angle_deg` around `(cx, cy)` in CSS Y-down coordinates.
pub fn rotate_path_cmds(cmds: &[PathCmd], cx: f64, cy: f64, angle_deg: f64) -> Vec<PathCmd> {
    if angle_deg.abs() < 1e-6 {
        return cmds.to_vec();
    }
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let rot = |x: f64, y: f64| -> (f64, f64) {
        let dx = x - cx;
        let dy = y - cy;
        (cx + dx * cos_a - dy * sin_a, cy + dx * sin_a + dy * cos_a)
    };
    cmds.iter()
        .map(|cmd| match *cmd {
            PathCmd::MoveTo { x, y } => {
                let (nx, ny) = rot(x, y);
                PathCmd::MoveTo { x: nx, y: ny }
            }
            PathCmd::LineTo { x, y } => {
                let (nx, ny) = rot(x, y);
                PathCmd::LineTo { x: nx, y: ny }
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                let (nx1, ny1) = rot(x1, y1);
                let (nx, ny) = rot(x, y);
                PathCmd::QuadTo {
                    x1: nx1,
                    y1: ny1,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (nx1, ny1) = rot(x1, y1);
                let (nx2, ny2) = rot(x2, y2);
                let (nx, ny) = rot(x, y);
                PathCmd::CurveTo {
                    x1: nx1,
                    y1: ny1,
                    x2: nx2,
                    y2: ny2,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::Close => PathCmd::Close,
        })
        .collect()
}

/// Apply horizontal baseline shear (`shear_deg` clockwise-lean / italic slant, typically `12.0°`)
/// around `baseline_y` in CSS Y-down coordinates for deterministic synthetic italic rendering.
pub fn shear_path_cmds(cmds: &[PathCmd], baseline_y: f64, shear_deg: f64) -> Vec<PathCmd> {
    if shear_deg.abs() < 1e-6 {
        return cmds.to_vec();
    }
    let k = shear_deg.to_radians().tan();
    let shear = |x: f64, y: f64| -> (f64, f64) { (x - (y - baseline_y) * k, y) };
    cmds.iter()
        .map(|cmd| match *cmd {
            PathCmd::MoveTo { x, y } => {
                let (nx, ny) = shear(x, y);
                PathCmd::MoveTo { x: nx, y: ny }
            }
            PathCmd::LineTo { x, y } => {
                let (nx, ny) = shear(x, y);
                PathCmd::LineTo { x: nx, y: ny }
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                let (nx1, ny1) = shear(x1, y1);
                let (nx, ny) = shear(x, y);
                PathCmd::QuadTo {
                    x1: nx1,
                    y1: ny1,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                let (nx1, ny1) = shear(x1, y1);
                let (nx2, ny2) = shear(x2, y2);
                let (nx, ny) = shear(x, y);
                PathCmd::CurveTo {
                    x1: nx1,
                    y1: ny1,
                    x2: nx2,
                    y2: ny2,
                    x: nx,
                    y: ny,
                }
            }
            PathCmd::Close => PathCmd::Close,
        })
        .collect()
}

/// Write `PathCmd` list directly into a pre-allocated SVG `d` string buffer using zero-allocation `write_f2`.
pub fn write_path_cmds_svg_d(out: &mut String, cmds: &[PathCmd]) {
    for cmd in cmds {
        match *cmd {
            PathCmd::MoveTo { x, y } => {
                out.push('M');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
                out.push(' ');
            }
            PathCmd::LineTo { x, y } => {
                out.push('L');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
                out.push(' ');
            }
            PathCmd::QuadTo { x1, y1, x, y } => {
                out.push('Q');
                write_f2(out, x1);
                out.push(' ');
                write_f2(out, y1);
                out.push(' ');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
                out.push(' ');
            }
            PathCmd::CurveTo {
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => {
                out.push('C');
                write_f2(out, x1);
                out.push(' ');
                write_f2(out, y1);
                out.push(' ');
                write_f2(out, x2);
                out.push(' ');
                write_f2(out, y2);
                out.push(' ');
                write_f2(out, x);
                out.push(' ');
                write_f2(out, y);
                out.push(' ');
            }
            PathCmd::Close => out.push_str("Z "),
        }
    }
}

/// Convert `PathCmd` list into an SVG `d="..."` path string.
pub fn path_cmds_to_svg_d(cmds: &[PathCmd]) -> String {
    let mut d = String::with_capacity(cmds.len() * 20);
    write_path_cmds_svg_d(&mut d, cmds);
    d
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn bit_packed_glyph_key_has_no_collisions() {
        let k1 = pack_glyph_key('한', 160, false);
        let k2 = pack_glyph_key('한', 160, true);
        let k3 = pack_glyph_key('한', 161, false);
        let k4 = pack_glyph_key('글', 160, false);
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
        assert_eq!(k1 & 0x1F_FFFF, '한' as u64);
        assert_eq!((k1 >> 21) & 0xFFFF, 160);
        assert_eq!((k2 >> 37) & 1, 1);
    }

    #[test]
    fn bit_packed_kern_key_and_lock_free_ascii_pair_kerning_cache() {
        let k1 = pack_kern_key('A', 'V', 160, false);
        let k2 = pack_kern_key('V', 'A', 160, false);
        let k3 = pack_kern_key('A', 'V', 160, true);
        let k4 = pack_kern_key('A', 'V', 161, false);
        assert_ne!(k1, k2);
        assert_ne!(k1, k3);
        assert_ne!(k1, k4);
        assert_eq!(k1 & 0x1F_FFFF, 'A' as u64);
        assert_eq!((k1 >> 21) & 0x1F_FFFF, 'V' as u64);
        assert_eq!((k1 >> 42) & 0xFFFF, 160);
        assert_eq!((k3 >> 58) & 1, 1);

        let pairs = [('A', 'V'), ('V', 'A'), ('T', 'o'), ('W', 'a'), ('Y', 'o')];
        let mut saw_nonzero = false;
        for &(a, b) in &pairs {
            let k_cold = measure_kerning_px(a, b, 24.0, false);
            let k_warm = measure_kerning_px(a, b, 24.0, false);
            let k_half = measure_kerning_px(a, b, 12.0, false);
            assert!((k_cold - k_warm).abs() < 1e-12);
            assert!(
                (k_cold - k_half * 2.0).abs() < 1e-9,
                "Design-unit ASCII kern table must scale linearly with font size"
            );
            assert!(k_cold.is_finite());
            if k_cold.abs() > 1e-6 {
                saw_nonzero = true;
            }
        }
        assert!(
            kerning_cache_len() >= pairs.len(),
            "Kerning pairs must be cached in the lock-free ASCII table"
        );
        if font_env::system_catalog().latin_sans_regular().is_some() {
            assert!(
                saw_nonzero,
                "Expected non-zero OpenType kerning for classic Latin pairs"
            );
        }
    }

    #[test]
    fn old_hangul_jamo_and_boxed_pua_preserve_glyphs_and_cluster_widths() {
        let old_hangul_std = "\u{1100}\u{1161}\u{11A8}";
        let old_hangul_ext = "\u{A960}\u{D7B0}\u{D7CB}";
        let boxed_pua = "\u{E000}\u{F001}\u{F8FF}";

        assert!(is_old_hangul_jamo('\u{1100}'));
        assert!(is_old_hangul_jamo('\u{A960}'));
        assert!(is_old_hangul_jamo('\u{D7B0}'));
        assert!(is_pua_char('\u{E000}'));
        assert!(is_pua_char('\u{F8FF}'));

        let fs = 16.0;
        let w_std = measure_cluster_width_px(old_hangul_std, fs, false);
        let w_ext = measure_cluster_width_px(old_hangul_ext, fs, false);
        let w_pua = measure_cluster_width_px(boxed_pua, fs, false);

        assert!(
            w_std >= fs * 0.8 && w_std <= fs * 1.4,
            "Old Hangul syllable width should be ~1 em, got {w_std}"
        );
        assert!(
            w_ext >= fs * 0.8 && w_ext <= fs * 1.4,
            "Extended Old Hangul syllable width should be ~1 em, got {w_ext}"
        );
        assert!(
            w_pua >= fs * 2.5,
            "3 PUA glyphs must have ~3 em total width, got {w_pua}"
        );

        let (cmds_std, out_w_std) = outline_text_run(old_hangul_std, 10.0, 24.0, fs, false);
        let (cmds_ext, out_w_ext) = outline_text_run(old_hangul_ext, 10.0, 24.0, fs, false);
        let (cmds_pua, out_w_pua) = outline_text_run(boxed_pua, 10.0, 24.0, fs, false);
        assert!(
            !cmds_std.is_empty(),
            "Standard Old Hangul must emit outlines"
        );
        assert!(
            !cmds_ext.is_empty(),
            "Extended Old Hangul must emit outlines"
        );
        assert!(
            cmds_pua.len() >= 15,
            "Each PUA glyph must emit a visible boxed fallback outline, got {}",
            cmds_pua.len()
        );
        assert!((out_w_std - w_std).abs() < 1e-6);
        assert!((out_w_ext - w_ext).abs() < 1e-6);
        assert!((out_w_pua - w_pua).abs() < 1e-6);
    }

    #[test]
    fn ascii_fast_path_and_non_ascii_cache_speedup() {
        clear_metrics_caches();
        let sample = "Hello, World! 0123456789 대한민국 한글 렌더링 최적화 테스트.";

        let t_cold = Instant::now();
        let mut cold_sum = 0.0;
        for ch in sample.chars() {
            cold_sum += measure_glyph_advance_px(ch, 14.0, false);
        }
        let (cold_cmds, cold_w) = outline_text_run(sample, 10.0, 20.0, 14.0, false);
        let cold_elapsed = t_cold.elapsed();

        let (ascii_n, non_ascii_n, outline_n) = cache_stats();
        assert!(ascii_n >= 1, "ASCII table must be populated");
        assert!(
            non_ascii_n >= 10,
            "Non-ASCII metrics cache must be populated"
        );
        assert!(outline_n >= 15, "Outline cache must be populated");

        let iters = 200;
        let t_warm = Instant::now();
        let mut warm_sum = 0.0;
        for _ in 0..iters {
            warm_sum = 0.0;
            for ch in sample.chars() {
                warm_sum += measure_glyph_advance_px(ch, 14.0, false);
            }
        }
        let warm_per_iter = t_warm.elapsed() / iters;
        let (warm_cmds, warm_w) = outline_text_run(sample, 10.0, 20.0, 14.0, false);

        assert!((cold_sum - warm_sum).abs() < 1e-9);
        assert!((cold_w - warm_w).abs() < 1e-9);
        assert_eq!(cold_cmds.len(), warm_cmds.len());
        assert!(
            warm_per_iter <= cold_elapsed + std::time::Duration::from_micros(50),
            "warm per-iter ({warm_per_iter:?}) should not exceed cold ({cold_elapsed:?})"
        );
    }

    #[test]
    fn styled_glyph_keys_and_outlines_distinguish_family_and_italic() {
        let size_t = size_to_tenths(16.0);
        let legacy = pack_glyph_key('A', size_t, false);
        let k_serif = pack_styled_glyph_key(
            'A',
            size_t,
            font_env::FontCategory::LatinSerif,
            false,
            false,
        );
        let k_sans =
            pack_styled_glyph_key('A', size_t, font_env::FontCategory::LatinSans, false, false);
        let k_mono =
            pack_styled_glyph_key('A', size_t, font_env::FontCategory::Monospace, false, false);
        let k_italic =
            pack_styled_glyph_key('A', size_t, font_env::FontCategory::LatinSerif, false, true);
        let k_bold =
            pack_styled_glyph_key('A', size_t, font_env::FontCategory::LatinSerif, true, false);

        let keys = [legacy, k_serif, k_sans, k_mono, k_italic, k_bold];
        for i in 0..keys.len() {
            for j in (i + 1)..keys.len() {
                assert_ne!(
                    keys[i], keys[j],
                    "glyph cache keys {i} and {j} must not collide"
                );
            }
        }

        let (serif_cmds, _) = outline_text_run_with_font(
            "Hello",
            10.0,
            24.0,
            "Times New Roman",
            16.0,
            false,
            false,
            100,
            0,
        );
        let (sans_cmds, _) =
            outline_text_run_with_font("Hello", 10.0, 24.0, "Arial", 16.0, false, false, 100, 0);
        let (mono_cmds, _) =
            outline_text_run_with_font("Hello", 10.0, 24.0, "D2Coding", 16.0, false, false, 100, 0);
        let (italic_cmds, _) = outline_text_run_with_font(
            "Hello",
            10.0,
            24.0,
            "Times New Roman",
            16.0,
            false,
            true,
            100,
            0,
        );
        assert!(!serif_cmds.is_empty());
        assert!(!sans_cmds.is_empty());
        assert!(!mono_cmds.is_empty());
        assert!(!italic_cmds.is_empty());
        assert_ne!(
            serif_cmds, italic_cmds,
            "italic outlines must differ from regular"
        );

        let cat = font_env::system_catalog();
        if cat.latin_serif_regular().is_some()
            && cat.latin_sans_regular().is_some()
            && cat.mono_regular().is_some()
        {
            assert_ne!(
                serif_cmds, sans_cmds,
                "serif outlines must differ from sans"
            );
            assert_ne!(sans_cmds, mono_cmds, "sans outlines must differ from mono");
        }

        // Korean serif vs sans must also produce distinct outlines when distinct CJK faces exist.
        let (kr_serif, _) = outline_text_run_with_font(
            "한글",
            10.0,
            24.0,
            "함초롬바탕",
            16.0,
            false,
            false,
            100,
            0,
        );
        let (kr_sans, _) = outline_text_run_with_font(
            "한글",
            10.0,
            24.0,
            "함초롬돋움",
            16.0,
            false,
            false,
            100,
            0,
        );
        assert!(!kr_serif.is_empty());
        assert!(!kr_sans.is_empty());
        if let (Some(cs), Some(cg)) = (cat.cjk_serif_regular(), cat.cjk_sans_regular())
            && (cs.path, cs.face_index) != (cg.path, cg.face_index)
        {
            assert_ne!(
                kr_serif, kr_sans,
                "CJK serif and CJK sans outlines must differ"
            );
        }
    }
}

//! Pure-Rust OpenType `GSUB`/`GPOS` shaping engine (Wave 12).
//!
//! Modular architecture:
//! - [`buffer`]: `#[repr(C, align(64))]` SoA [`ShapedGlyphBuffer`] & bit-packed [`ShapingStyleKey`]
//! - [`cmap`]: OpenType `cmap` Formats 4, 12, and 14 (Variation Selectors)
//! - [`metrics`]: `hhea`/`hmtx`, `vhea`/`vmtx`/`VORG`, and legacy `kern` Format 0
//! - [`gdef`]: `GDEF` glyph classes, mark attachment classes, `Coverage`, `ClassDef`
//! - [`gsub`]: `GSUB` LookupTypes 1–8 with `majorVersion != 1` malformed guard
//! - [`gpos`]: `GPOS` LookupTypes 1–9 (Single, Pair Format 1/2, Cursive, Mark-to-Base/Lig/Mark, Context/Chaining/Ext)
//! - [`fast_path`]: Lock-free `[AtomicU32; 128]` ASCII & lazy 11,172-syllable Hangul tables

pub mod adv;
pub mod buffer;
pub mod cmap;
pub mod complex_pro;
pub mod fast_path;
pub mod gdef;
pub mod gpos;
pub mod gsub;
pub mod metrics;

#[cfg(test)]
mod tests;

pub use buffer::{
    GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_IS_LIGATURE, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_IS_SPACE,
    GLYPH_FLAG_NEEDS_CW90_ROTATION, GLYPH_FLAG_RTL, GLYPH_FLAG_SYNTH_JAMO,
    GLYPH_FLAG_UNSAFE_TO_BREAK, ShapedGlyphBuffer, ShapedRunCacheKey, ShapingStyleKey,
};
pub use cmap::CmapTable;
pub use fast_path::{
    AsciiFastTable, HANGUL_BASE, HANGUL_END, HANGUL_SYLLABLE_COUNT, HangulFastTable,
};
pub use gdef::{ClassDef, Coverage, GdefTable, GlyphClass};
pub use gpos::GposTable;
pub use gsub::{GsubTable, WorkGlyph};
pub use metrics::FontMetricsTable;

use std::collections::BTreeMap;

// Per-glyph OpenType feature activation bitmasks for Jamo & Arabic joining.
const MASK_LJMO: u32 = 1 << 0;
const MASK_VJMO: u32 = 1 << 1;
const MASK_TJMO: u32 = 1 << 2;
const MASK_ISOL: u32 = 1 << 3;
const MASK_INIT: u32 = 1 << 4;
const MASK_MEDI: u32 = 1 << 5;
const MASK_FINA: u32 = 1 << 6;

// Feature mask bit positions inside `ShapingStyleKey.features_mask` (16-bit).
pub const FEAT_BIT_KERN: u16 = 1 << 0;
pub const FEAT_BIT_LIGA: u16 = 1 << 1;
pub const FEAT_BIT_CLIG: u16 = 1 << 2;
pub const FEAT_BIT_VERT: u16 = 1 << 3;
pub const FEAT_BIT_VRT2: u16 = 1 << 4;
pub const FEAT_BIT_JAMO: u16 = 1 << 5;
pub const FEAT_BIT_CCMP: u16 = 1 << 6;
pub const FEAT_BIT_LOCL: u16 = 1 << 7;
pub const FEAT_BIT_CALT: u16 = 1 << 8;
pub const FEAT_BIT_RLIG: u16 = 1 << 9;

/// Logical text direction for a shaping run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

/// High-level shaping configuration for [`shape_run`] and [`ShaperFace::shape_run_into`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapingOptions {
    /// Explicit OpenType script tag (auto-detected from run text when `None`).
    pub script: Option<[u8; 4]>,
    /// Explicit OpenType language tag (auto-selected per script when `None`).
    pub language: Option<[u8; 4]>,
    /// Run direction (`Ltr` or `Rtl`).
    pub direction: Direction,
    /// Enable vertical (`tategaki`) shaping (`vert`/`vrt2`, `vmtx`, vertical punctuation fallbacks).
    pub vertical: bool,
    /// Enable pair kerning (`GPOS` `kern`, falling back to legacy `kern` Format 0 only when absent).
    /// Matches Hancom Viewer default (`false` unless `CharShape.use_kerning` is enabled).
    pub use_kerning: bool,
    /// Enable standard ligatures (`liga`, `clig`). Automatically disabled when `letter_spacing_du != 0`
    /// or `distribute_justify == true`.
    pub enable_ligatures: bool,
    /// Explicit inter-character tracking/letter-spacing in design units (disables `liga` when non-zero).
    pub letter_spacing_du: i32,
    /// True when paragraph uses `Distribute` alignment (disables `liga`).
    pub distribute_justify: bool,
    /// Interned font identifier for [`ShapingStyleKey`].
    pub font_id: u16,
    /// Target CSS pixel font size for [`ShapingStyleKey`].
    pub font_size_px: f64,
    /// Bold flag for [`ShapingStyleKey`].
    pub bold: bool,
    /// Italic flag for [`ShapingStyleKey`].
    pub italic: bool,
}

impl Default for ShapingOptions {
    fn default() -> Self {
        Self {
            script: None,
            language: None,
            direction: Direction::Ltr,
            vertical: false,
            use_kerning: false,
            enable_ligatures: true,
            letter_spacing_du: 0,
            distribute_justify: false,
            font_id: 0,
            font_size_px: 13.33,
            bold: false,
            italic: false,
        }
    }
}

impl ShapingOptions {
    /// Returns true if ligatures (`liga`/`clig`) are effectively active for this run.
    #[inline]
    pub const fn effective_ligatures(&self) -> bool {
        self.enable_ligatures && self.letter_spacing_du == 0 && !self.distribute_justify
    }

    /// Compute the 16-bit feature bitmask for [`ShapingStyleKey`].
    #[inline]
    pub const fn features_mask(&self) -> u16 {
        let mut mask =
            FEAT_BIT_CCMP | FEAT_BIT_LOCL | FEAT_BIT_CALT | FEAT_BIT_RLIG | FEAT_BIT_JAMO;
        if self.use_kerning {
            mask |= FEAT_BIT_KERN;
        }
        if self.effective_ligatures() {
            mask |= FEAT_BIT_LIGA | FEAT_BIT_CLIG;
        }
        if self.vertical {
            mask |= FEAT_BIT_VERT | FEAT_BIT_VRT2;
        }
        mask
    }

    /// Build a collision-free bit-packed [`ShapingStyleKey`] for caching.
    #[inline]
    pub fn style_key(&self, script_code: u8) -> ShapingStyleKey {
        ShapingStyleKey::pack(
            self.font_id,
            ShapingStyleKey::quantize_size_q4(self.font_size_px),
            script_code,
            self.features_mask(),
            self.vertical,
            self.bold,
            self.italic,
            self.direction == Direction::Rtl,
        )
    }
}

/// Parsed reusable OpenType shaper face with lock-free ASCII & Hangul fast-path tables.
#[derive(Debug)]
pub struct ShaperFace<'a> {
    pub cmap: Option<CmapTable<'a>>,
    pub metrics: FontMetricsTable<'a>,
    pub gdef: GdefTable<'a>,
    pub gsub: Option<GsubTable<'a>>,
    pub gpos: Option<GposTable<'a>>,
    pub ascii: AsciiFastTable,
    pub hangul: HangulFastTable,
}

impl<'a> ShaperFace<'a> {
    /// Parse a single font face from `.ttf`, `.otf`, or `.ttc` raw bytes.
    pub fn parse(font_bytes: &'a [u8], face_index: u32) -> Option<Self> {
        let tables = extract_sfnt_tables(font_bytes, face_index)?;
        let cmap = tables.get(b"cmap").copied().and_then(CmapTable::parse);
        let metrics = FontMetricsTable::parse(
            tables.get(b"head").copied(),
            tables.get(b"maxp").copied(),
            tables.get(b"hhea").copied(),
            tables.get(b"hmtx").copied(),
            tables.get(b"vhea").copied(),
            tables.get(b"vmtx").copied(),
            tables.get(b"VORG").copied(),
            tables.get(b"kern").copied(),
        );
        let gdef = tables
            .get(b"GDEF")
            .copied()
            .and_then(GdefTable::parse)
            .unwrap_or_default();
        let gsub = tables.get(b"GSUB").copied().and_then(GsubTable::parse);
        let gpos = tables.get(b"GPOS").copied().and_then(GposTable::parse);

        let ascii = AsciiFastTable::new(cmap.as_ref(), gsub.as_ref(), gpos.as_ref());
        let hangul = HangulFastTable::new(cmap.as_ref(), &metrics, gsub.as_ref());

        Some(Self {
            cmap,
            metrics,
            gdef,
            gsub,
            gpos,
            ascii,
            hangul,
        })
    }

    /// Shape `text` into a freshly allocated [`ShapedGlyphBuffer`].
    pub fn shape_run(&self, text: &str, opts: &ShapingOptions) -> ShapedGlyphBuffer {
        let mut out = ShapedGlyphBuffer::with_capacity(text.len());
        self.shape_run_into(text, opts, &mut out);
        out
    }

    /// Shape `text` directly into a reusable `out` [`ShapedGlyphBuffer`] (zero-alloc steady state).
    pub fn shape_run_into(&self, text: &str, opts: &ShapingOptions, out: &mut ShapedGlyphBuffer) {
        if text.is_empty() {
            out.clear();
            out.units_per_em = self.metrics.units_per_em;
            return;
        }

        // Fast Path 1 & 2: Lock-free ASCII & Modern Hangul horizontal fast paths
        if !opts.vertical && opts.direction == Direction::Ltr && opts.letter_spacing_du == 0 {
            if self.ascii.try_shape_ascii(
                text,
                opts.use_kerning,
                opts.effective_ligatures(),
                self.cmap.as_ref(),
                &self.metrics,
                self.gpos.as_ref(),
                out,
            ) {
                return;
            }
            if !opts.use_kerning
                && self.hangul.try_shape_hangul(
                    text,
                    self.cmap.as_ref(),
                    &self.metrics,
                    &self.ascii,
                    out,
                )
            {
                return;
            }
        }

        // Full OpenType shaping pipeline
        let (detected_script, default_lang) = detect_script_and_lang(text);
        let primary_script = opts.script.unwrap_or(detected_script);
        let lang = opts.language.or(default_lang);
        let preferred_scripts = [primary_script, *b"DFLT"];

        // Stage 1: Preprocess text (UVS Format 14, Old Hangul Jamo segmentation + NFC composition)
        let mut work = self.build_initial_glyphs(text, primary_script);
        let orig_chars_for_vert: Vec<(u32, char, u16)> = if opts.vertical {
            work.iter()
                .map(|g| {
                    let ch = text
                        .get(g.cluster as usize..)
                        .and_then(|s| s.chars().next())
                        .unwrap_or('\0');
                    (g.cluster, ch, g.gid)
                })
                .collect()
        } else {
            Vec::new()
        };

        let has_archaic_jamo = work
            .iter()
            .any(|g| (g.feature_mask & (MASK_LJMO | MASK_VJMO | MASK_TJMO)) != 0);
        let is_arabic = primary_script == *b"arab";
        if is_arabic {
            assign_arabic_joining_masks(text, &mut work);
        }

        // Stage 2: GSUB execution in canonical lookup-index order
        let mut jamo_gsub_applied = false;
        if let Some(gsub) = self.gsub {
            // 2a. Old Hangul per-glyph Jamo features (ljmo, vjmo, tjmo)
            if has_archaic_jamo {
                let ljmo = gsub.collect_lookups(&preferred_scripts, lang, &[*b"ljmo"]);
                let vjmo = gsub.collect_lookups(&preferred_scripts, lang, &[*b"vjmo"]);
                let tjmo = gsub.collect_lookups(&preferred_scripts, lang, &[*b"tjmo"]);
                if !ljmo.is_empty() || !vjmo.is_empty() || !tjmo.is_empty() {
                    jamo_gsub_applied = true;
                    gsub.apply_lookups(&ljmo, &mut work, &self.gdef, MASK_LJMO);
                    gsub.apply_lookups(&vjmo, &mut work, &self.gdef, MASK_VJMO);
                    gsub.apply_lookups(&tjmo, &mut work, &self.gdef, MASK_TJMO);
                }
            }

            // 2b. Arabic positional joining features (isol, init, medi, fina)
            if is_arabic {
                for &(tag, mask) in &[
                    (*b"isol", MASK_ISOL),
                    (*b"init", MASK_INIT),
                    (*b"medi", MASK_MEDI),
                    (*b"fina", MASK_FINA),
                ] {
                    let lookups = gsub.collect_lookups(&preferred_scripts, lang, &[tag]);
                    if !lookups.is_empty() {
                        gsub.apply_lookups(&lookups, &mut work, &self.gdef, mask);
                    }
                }
            }

            // 2c. Global structural & stylistic features
            let mut features: Vec<[u8; 4]> = vec![*b"ccmp", *b"locl", *b"rlig", *b"calt"];
            if opts.effective_ligatures() {
                features.push(*b"liga");
                features.push(*b"clig");
            }
            if opts.vertical {
                features.push(*b"vrt2");
                features.push(*b"vert");
            }
            let lookups = gsub.collect_lookups(&preferred_scripts, lang, &features);
            if !lookups.is_empty() {
                gsub.apply_lookups(&lookups, &mut work, &self.gdef, 0);
            }
        }

        // 2d. Vertical writing fallback when `vert`/`vrt2` did not substitute CJK punctuation
        if opts.vertical {
            self.apply_vertical_fallbacks(&mut work, &orig_chars_for_vert);
        }

        // Stage 3: Populate base metrics (`hmtx` or `vmtx`)
        for g in &mut work {
            if self.gdef.glyph_class(g.gid) == GlyphClass::Mark {
                g.flags |= GLYPH_FLAG_IS_MARK;
            }
            if opts.vertical {
                g.x_advance = 0;
                g.y_advance = -i32::from(self.metrics.ver_advance(g.gid));
            } else {
                g.x_advance = i32::from(self.metrics.hor_advance(g.gid));
                g.y_advance = 0;
            }
        }

        // 3a. Geometric Old Hangul Jamo synthesis fallback if font lacks ljmo/vjmo/tjmo
        if has_archaic_jamo && !jamo_gsub_applied {
            apply_geometric_jamo_synthesis(&mut work, self.metrics.units_per_em);
        }

        // Stage 4: GPOS positioning (`kern`, `mark`, `mkmk`, `curs`, `vkrn`)
        let mut gpos_had_kern = false;
        if let Some(gpos) = self.gpos {
            let mut pos_features: Vec<[u8; 4]> = vec![*b"curs", *b"mark", *b"mkmk"];
            if opts.use_kerning {
                if opts.vertical {
                    pos_features.push(*b"vkrn");
                } else {
                    gpos_had_kern = gpos.has_kern_feature(&preferred_scripts, lang);
                    if gpos_had_kern {
                        pos_features.push(*b"kern");
                    }
                }
            }
            let lookups = gpos.collect_lookups(&preferred_scripts, lang, &pos_features);
            if !lookups.is_empty() {
                gpos.apply_lookups(&lookups, &mut work, &self.gdef);
            }
        }

        // 4a. Legacy `kern` Format 0 fallback ONLY when use_kerning && !GPOS kern
        if opts.use_kerning && !opts.vertical && !gpos_had_kern && work.len() >= 2 {
            for i in 0..(work.len() - 1) {
                let k = self.metrics.legacy_kern(work[i].gid, work[i + 1].gid);
                if k != 0 {
                    work[i].x_advance += i32::from(k);
                }
            }
        }

        // 4b. Deterministic fallback centering for combining marks lacking GPOS anchors
        apply_fallback_mark_positioning(&mut work, self.metrics.ascender);

        // 4c. Apply explicit letter spacing
        if opts.letter_spacing_du != 0 {
            for g in &mut work {
                if (g.flags & GLYPH_FLAG_IS_MARK) == 0 {
                    if opts.vertical {
                        g.y_advance -= opts.letter_spacing_du;
                    } else {
                        g.x_advance += opts.letter_spacing_du;
                    }
                }
            }
        }

        // Stage 5: Emit into 64-byte aligned SoA ShapedGlyphBuffer (with RTL visual reversal)
        out.clear();
        out.units_per_em = self.metrics.units_per_em;
        out.reserve(work.len());
        let rtl_flag = if opts.direction == Direction::Rtl {
            GLYPH_FLAG_RTL
        } else {
            0
        };
        for g in &work {
            out.push(
                g.gid,
                g.cluster,
                g.x_advance,
                g.y_advance,
                g.x_offset,
                g.y_offset,
                g.flags | rtl_flag,
            );
        }
        if opts.direction == Direction::Rtl && out.len() > 1 {
            out.reverse_range(0, out.len());
        }
    }

    fn build_initial_glyphs(&self, text: &str, _script: [u8; 4]) -> Vec<WorkGlyph> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let mut work = Vec::with_capacity(chars.len());
        let mut i = 0usize;

        while i < chars.len() {
            let (byte_idx, ch) = chars[i];

            // 1. Check Conjoining Jamo runs (Old Hangul + Modern Jamo NFC normalization)
            if is_leading_jamo(ch) {
                let end = consume_jamo_syllable(&chars, i, self.cmap.as_ref(), &mut work);
                i = end;
                continue;
            }

            // 2. Check cmap Format 14 Variation Selector following base char
            let mut gid = self.cmap.map(|c| c.lookup(ch)).unwrap_or(0);
            if i + 1 < chars.len()
                && CmapTable::is_variation_selector(chars[i + 1].1)
                && let Some(c) = self.cmap
                && let Some(uvs_gid) = c.lookup_variation(ch, chars[i + 1].1)
            {
                gid = uvs_gid;
                i += 1; // consume variation selector into base cluster
            } else if CmapTable::is_variation_selector(ch) {
                // Standalone variation selector: skip emitting tofu glyph
                i += 1;
                continue;
            }

            let mut flags = GLYPH_FLAG_CLUSTER_START;
            if ch.is_whitespace() {
                flags |= GLYPH_FLAG_IS_SPACE;
            }
            if is_combining_mark(ch) {
                flags |= GLYPH_FLAG_IS_MARK;
            }
            work.push(WorkGlyph::new(gid, byte_idx as u32, flags));
            i += 1;
        }
        work
    }

    fn apply_vertical_fallbacks(&self, work: &mut [WorkGlyph], orig_chars: &[(u32, char, u16)]) {
        for g in work.iter_mut() {
            let Some(&(_, ch, orig_gid)) = orig_chars.iter().find(|&&(cl, _, _)| cl == g.cluster)
            else {
                continue;
            };
            // Only apply fallback if GSUB `vert`/`vrt2` did not already substitute the glyph
            if g.gid != orig_gid {
                continue;
            }
            if let Some(vert_ch) = unicode_vertical_form(ch)
                && let Some(c) = self.cmap
            {
                let vgid = c.lookup(vert_ch);
                if vgid != 0 {
                    g.gid = vgid;
                    continue;
                }
            }
            if needs_vertical_cw90_rotation(ch) {
                g.flags |= GLYPH_FLAG_NEEDS_CW90_ROTATION;
            }
        }
    }
}

/// High-level convenience entry point: parse and shape `text` with `opts` into a [`ShapedGlyphBuffer`].
pub fn shape_run(
    font_bytes: &[u8],
    face_index: u32,
    text: &str,
    opts: &ShapingOptions,
) -> ShapedGlyphBuffer {
    let mut out = ShapedGlyphBuffer::with_capacity(text.len());
    shape_run_into(font_bytes, face_index, text, opts, &mut out);
    out
}

/// High-level convenience entry point writing into a reusable [`ShapedGlyphBuffer`].
pub fn shape_run_into(
    font_bytes: &[u8],
    face_index: u32,
    text: &str,
    opts: &ShapingOptions,
    out: &mut ShapedGlyphBuffer,
) {
    match ShaperFace::parse(font_bytes, face_index) {
        Some(face) => face.shape_run_into(text, opts, out),
        None => {
            out.clear();
            out.units_per_em = 1000;
            for (byte_idx, ch) in text.char_indices() {
                let flags = GLYPH_FLAG_CLUSTER_START
                    | if ch.is_whitespace() {
                        GLYPH_FLAG_IS_SPACE
                    } else {
                        0
                    };
                let adv = if is_wide_cjk_char(ch) { 1000 } else { 500 };
                out.push(0, byte_idx as u32, adv, 0, 0, 0, flags);
            }
        }
    }
}

// --- SFNT/TTC minimal zero-copy table directory extractor ---

fn extract_sfnt_tables(font_bytes: &[u8], face_index: u32) -> Option<BTreeMap<[u8; 4], &[u8]>> {
    if font_bytes.len() < 12 {
        return None;
    }
    let face_offset = if &font_bytes[0..4] == b"ttcf" {
        let num_fonts = gdef::read_u32(font_bytes, 8)?;
        if face_index >= num_fonts {
            return None;
        }
        gdef::read_u32(font_bytes, 12 + (face_index as usize) * 4)? as usize
    } else {
        if face_index != 0 {
            return None;
        }
        0usize
    };

    let num_tables = usize::from(gdef::read_u16(font_bytes, face_offset + 4)?);
    if num_tables == 0 || num_tables > 64 {
        return None;
    }
    let records_start = face_offset + 12;
    if records_start + num_tables * 16 > font_bytes.len() {
        return None;
    }

    let mut map = BTreeMap::new();
    for i in 0..num_tables {
        let rec = records_start + i * 16;
        let tag = [
            font_bytes[rec],
            font_bytes[rec + 1],
            font_bytes[rec + 2],
            font_bytes[rec + 3],
        ];
        let off = gdef::read_u32(font_bytes, rec + 8)? as usize;
        let len = gdef::read_u32(font_bytes, rec + 12)? as usize;
        let end = off.checked_add(len)?;
        if end <= font_bytes.len() {
            map.insert(tag, &font_bytes[off..end]);
        }
    }
    Some(map)
}

// --- Script & Language Detection ---

fn detect_script_and_lang(text: &str) -> ([u8; 4], Option<[u8; 4]>) {
    for ch in text.chars() {
        let cp = ch as u32;
        if (0xAC00..=0xD7A3).contains(&cp)
            || (0x1100..=0x11FF).contains(&cp)
            || (0x3130..=0x318F).contains(&cp)
            || (0xA960..=0xA97F).contains(&cp)
            || (0xD7B0..=0xD7FF).contains(&cp)
        {
            return (*b"hang", Some(*b"KOR "));
        }
        if (0x3040..=0x30FF).contains(&cp) || (0x31F0..=0x31FF).contains(&cp) {
            return (*b"kana", Some(*b"JAN "));
        }
        if (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0x20000..=0x2FA1F).contains(&cp)
        {
            return (*b"hani", Some(*b"KOR "));
        }
        if (0x0600..=0x06FF).contains(&cp) || (0x0750..=0x077F).contains(&cp) {
            return (*b"arab", None);
        }
        if (0x0590..=0x05FF).contains(&cp) {
            return (*b"hebr", None);
        }
        if (0x0370..=0x03FF).contains(&cp) {
            return (*b"grek", None);
        }
        if (0x0400..=0x04FF).contains(&cp) {
            return (*b"cyrl", None);
        }
        if ch.is_ascii_alphabetic() {
            return (*b"latn", None);
        }
    }
    (*b"latn", None)
}

// --- Old Hangul Conjoining Jamo Pipeline (`ljmo`, `vjmo`, `tjmo` + NFC + Geometric Fallback) ---

#[inline]
fn is_leading_jamo(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x115F | 0xA960..=0xA97C)
}

#[inline]
fn is_medial_jamo(ch: char) -> bool {
    matches!(ch as u32, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6)
}

#[inline]
fn is_trailing_jamo(ch: char) -> bool {
    matches!(ch as u32, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB)
}

#[inline]
fn is_hangul_tone_mark(ch: char) -> bool {
    matches!(ch as u32, 0x302E | 0x302F)
}

/// Segment one canonical Hangul Jamo syllable (`L+ V+ T*` + optional tone mark) starting at `start`.
/// Losslessly normalizes modern composable `(L, V, T?)` to NFC `U+AC00..=U+D7A3` when present in `cmap`;
/// otherwise emits individual Jamo with per-glyph `ljmo`/`vjmo`/`tjmo` feature masks sharing one cluster.
fn consume_jamo_syllable(
    chars: &[(usize, char)],
    start: usize,
    cmap: Option<&CmapTable<'_>>,
    out: &mut Vec<WorkGlyph>,
) -> usize {
    let cluster = chars[start].0 as u32;
    let mut pos = start;

    let l_start = pos;
    while pos < chars.len() && is_leading_jamo(chars[pos].1) {
        pos += 1;
    }
    let l_end = pos;

    let v_start = pos;
    while pos < chars.len() && is_medial_jamo(chars[pos].1) {
        pos += 1;
    }
    let v_end = pos;

    let t_start = pos;
    while pos < chars.len() && is_trailing_jamo(chars[pos].1) {
        pos += 1;
    }
    let t_end = pos;

    let tone_start = pos;
    while pos < chars.len() && is_hangul_tone_mark(chars[pos].1) {
        pos += 1;
    }
    let tone_end = pos;

    // Check lossless modern NFC composition: exactly 1 modern L, 1 modern V, and 0 or 1 modern T
    if l_end - l_start == 1 && v_end - v_start == 1 && t_end - t_start <= 1 {
        let l_cp = chars[l_start].1 as u32;
        let v_cp = chars[v_start].1 as u32;
        let t_opt = if t_end > t_start {
            Some(chars[t_start].1 as u32)
        } else {
            None
        };
        if (0x1100..=0x1112).contains(&l_cp)
            && (0x1161..=0x1175).contains(&v_cp)
            && t_opt.is_none_or(|t| (0x11A8..=0x11C2).contains(&t))
        {
            let l_idx = l_cp - 0x1100;
            let v_idx = v_cp - 0x1161;
            let t_idx = t_opt.map(|t| t - 0x11A8 + 1).unwrap_or(0);
            let nfc_cp = HANGUL_BASE + (l_idx * 21 + v_idx) * 28 + t_idx;
            let nfc_gid = cmap.map(|c| c.lookup_u32(nfc_cp)).unwrap_or(0);
            if nfc_gid != 0 {
                out.push(WorkGlyph::new(nfc_gid, cluster, GLYPH_FLAG_CLUSTER_START));
                for &(_, tone_ch) in &chars[tone_start..tone_end] {
                    let tgid = cmap.map(|c| c.lookup(tone_ch)).unwrap_or(0);
                    out.push(WorkGlyph::new(tgid, cluster, GLYPH_FLAG_IS_MARK));
                }
                return pos;
            }
        }
    }

    // Archaic Old Hangul syllable (or font without precomposed NFC): emit L/V/T with feature masks
    let mut first = true;
    for &(range_start, range_end, mask, extra_flag) in &[
        (l_start, l_end, MASK_LJMO, 0u16),
        (v_start, v_end, MASK_VJMO, 0u16),
        (t_start, t_end, MASK_TJMO, 0u16),
        (tone_start, tone_end, 0u32, GLYPH_FLAG_IS_MARK),
    ] {
        for &(_, ch) in &chars[range_start..range_end] {
            let gid = cmap.map(|c| c.lookup(ch)).unwrap_or(0);
            let flag = extra_flag
                | if first {
                    GLYPH_FLAG_CLUSTER_START
                } else {
                    GLYPH_FLAG_UNSAFE_TO_BREAK
                };
            first = false;
            let mut g = WorkGlyph::new(gid, cluster, flag);
            g.feature_mask = mask;
            out.push(g);
        }
    }
    pos
}

/// Geometric Jamo synthesis fallback when the active font lacks `ljmo`/`vjmo`/`tjmo` OpenType tables:
/// packs L/V/T glyphs of each archaic cluster into a single normalized em-square box.
fn apply_geometric_jamo_synthesis(work: &mut [WorkGlyph], upem: u16) {
    let em = i32::from(upem.max(1));
    let mut i = 0usize;
    while i < work.len() {
        if (work[i].feature_mask & (MASK_LJMO | MASK_VJMO | MASK_TJMO)) == 0 {
            i += 1;
            continue;
        }
        let cluster = work[i].cluster;
        let start = i;
        while i < work.len()
            && work[i].cluster == cluster
            && (work[i].feature_mask & (MASK_LJMO | MASK_VJMO | MASK_TJMO)) != 0
        {
            i += 1;
        }
        let end = i;
        let has_t = work[start..end]
            .iter()
            .any(|g| (g.feature_mask & MASK_TJMO) != 0);

        for (slot, g) in work[start..end].iter_mut().enumerate() {
            g.flags |= GLYPH_FLAG_SYNTH_JAMO;
            if (g.feature_mask & MASK_LJMO) != 0 {
                g.x_offset = 0;
                g.y_offset = if has_t { em / 8 } else { 0 };
            } else if (g.feature_mask & MASK_VJMO) != 0 {
                g.x_offset = em / 3;
                g.y_offset = if has_t { em / 12 } else { 0 };
            } else if (g.feature_mask & MASK_TJMO) != 0 {
                g.x_offset = em / 6;
                g.y_offset = -(em / 4);
            }
            // Only the last Jamo in the syllable advances the pen by 1 em-square
            if slot + 1 < end - start {
                g.x_advance = 0;
            } else {
                g.x_advance = em;
            }
        }
    }
}

// --- Arabic Joining (UAX #9 / OpenType `isol`/`init`/`medi`/`fina`) ---

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArabicJoin {
    NonJoining,
    RightJoining,
    DualJoining,
    Transparent,
}

fn arabic_joining_type(ch: char) -> ArabicJoin {
    let cp = ch as u32;
    if is_combining_mark(ch) || matches!(cp, 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06ED) {
        return ArabicJoin::Transparent;
    }
    match cp {
        // Right-joining letters (alef, dal, thal, reh, zain, waw, teh marbuta, etc.)
        0x0622..=0x0625 | 0x0627 | 0x0629 | 0x062F..=0x0632 | 0x0648 | 0x0671..=0x0677 => {
            ArabicJoin::RightJoining
        }
        // Dual-joining standard Arabic letters & tatweel
        0x0626 | 0x0628 | 0x062A..=0x062E | 0x0633..=0x0647 | 0x0649..=0x064A | 0x0678..=0x06D3 => {
            ArabicJoin::DualJoining
        }
        _ => ArabicJoin::NonJoining,
    }
}

fn assign_arabic_joining_masks(text: &str, work: &mut [WorkGlyph]) {
    let types: Vec<ArabicJoin> = work
        .iter()
        .map(|g| {
            text.get(g.cluster as usize..)
                .and_then(|s| s.chars().next())
                .map(arabic_joining_type)
                .unwrap_or(ArabicJoin::NonJoining)
        })
        .collect();

    for i in 0..work.len() {
        let jt = types[i];
        if jt == ArabicJoin::NonJoining || jt == ArabicJoin::Transparent {
            continue;
        }
        // Check if previous non-transparent char joins left (DualJoining)
        let prev_joins = (0..i)
            .rev()
            .find(|&p| types[p] != ArabicJoin::Transparent)
            .is_some_and(|p| types[p] == ArabicJoin::DualJoining);

        // Check if next non-transparent char joins right (RightJoining or DualJoining)
        let next_joins = ((i + 1)..work.len())
            .find(|&n| types[n] != ArabicJoin::Transparent)
            .is_some_and(|n| {
                matches!(types[n], ArabicJoin::RightJoining | ArabicJoin::DualJoining)
            });

        work[i].feature_mask |= match (prev_joins, next_joins && jt == ArabicJoin::DualJoining) {
            (false, false) => MASK_ISOL,
            (false, true) => MASK_INIT,
            (true, true) => MASK_MEDI,
            (true, false) => MASK_FINA,
        };
    }
}

// --- Vertical Punctuation & Mark Fallback Helpers ---

fn unicode_vertical_form(ch: char) -> Option<char> {
    Some(match ch {
        ',' => '\u{FE10}',
        '、' => '\u{FE11}',
        '。' => '\u{FE12}',
        ':' => '\u{FE13}',
        ';' => '\u{FE14}',
        '!' => '\u{FE15}',
        '?' => '\u{FE16}',
        '…' => '\u{FE19}',
        '‥' => '\u{FE30}',
        '—' => '\u{FE31}',
        '–' => '\u{FE32}',
        '(' | '（' => '\u{FE35}',
        ')' | '）' => '\u{FE36}',
        '{' | '｛' => '\u{FE37}',
        '}' | '｝' => '\u{FE38}',
        '〔' => '\u{FE39}',
        '〕' => '\u{FE3A}',
        '【' => '\u{FE3B}',
        '】' => '\u{FE3C}',
        '《' => '\u{FE3D}',
        '》' => '\u{FE3E}',
        '〈' => '\u{FE3F}',
        '〉' => '\u{FE40}',
        '「' => '\u{FE41}',
        '」' => '\u{FE42}',
        '『' => '\u{FE43}',
        '』' => '\u{FE44}',
        '[' | '［' => '\u{FE47}',
        ']' | '］' => '\u{FE48}',
        _ => return None,
    })
}

fn needs_vertical_cw90_rotation(ch: char) -> bool {
    ch.is_ascii_graphic()
        || matches!(
            ch,
            'ー' | '〜'
                | '～'
                | '—'
                | '–'
                | '…'
                | '‥'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '【'
                | '】'
        )
}

#[inline]
fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x064B..=0x065F
            | 0x0670
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x302A..=0x302F
            | 0xFE20..=0xFE2F
    )
}

#[inline]
fn is_wide_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x9FFF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF | 0xFF00..=0xFF60
    )
}

/// Deterministic fallback mark positioning when a font lacks `GPOS` anchors for a combining mark.
fn apply_fallback_mark_positioning(work: &mut [WorkGlyph], ascender: i16) {
    for i in 1..work.len() {
        if (work[i].flags & GLYPH_FLAG_IS_MARK) != 0
            && work[i].x_offset == 0
            && work[i].y_offset == 0
        {
            let prev_adv = work[i - 1].x_advance;
            let mark_adv = work[i].x_advance;
            if mark_adv > 0 && prev_adv > 0 {
                // Center over previous base glyph and suppress pen advance
                work[i].x_offset = -(prev_adv + mark_adv) / 2;
                work[i].y_offset = i32::from(ascender) / 8;
                work[i].x_advance = 0;
            }
        }
    }
}

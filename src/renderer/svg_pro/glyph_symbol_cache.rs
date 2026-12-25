//! Font-outline `<symbol>`/`<use>` caching engine for SVG 2.0 Pro.
//!
//! Hashes `(font_id, glyph_id)` outlines into compact relative/absolute SVG path `d`
//! commands (`m`/`l`/`h`/`v`/`c`/`q`/`s`/`t`/`z`) via [`CompactPathEncoder`], emits each
//! unique glyph once as `<symbol id="gN" overflow="visible"><path d="..."/></symbol>`, and
//! stamps every occurrence with a compact `<use href="#gN" x="..." y="..." transform="..."/>`.
//!
//! On typical outline-mode multi-paragraph exports where common glyphs repeat tens or
//! hundreds of times, this achieves 3x–8x+ SVG payload reduction compared to inlining
//! every glyph contour as a full `<path d="..."/>`.

use super::defs_dedup::Fnv1aHasher;
use super::path_encoder::{
    CompactPathEncoder, MAX_PRECISION, PathEncoderOptions, SvgChunkSink, SvgChunkWriter,
    SvgStreamError, encode_verbose_path_d, hash_path_d, normalize_path_to_origin,
    write_compact_number, write_compact_transform, write_xml_attr,
};
use crate::paint::{FontResourceId, PathCmd, Transform2D, VectorPath, fnv1a_64};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Composite cache key identifying a glyph within a specific font face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphKey {
    /// Deterministic font identifier (e.g., hashed font family + style or `FontResourceId`).
    pub font_id: u64,
    /// Glyph index within the font (or Unicode scalar / outline sub-ID).
    pub glyph_id: u32,
}

impl GlyphKey {
    /// Construct directly from `(font_id, glyph_id)`.
    #[inline]
    pub const fn new(font_id: u64, glyph_id: u32) -> Self {
        Self { font_id, glyph_id }
    }

    /// Construct from a Paint IR v2 [`FontResourceId`] and font glyph ID.
    #[inline]
    pub const fn from_resource(font_res: FontResourceId, glyph_id: u32) -> Self {
        Self {
            font_id: (1u64 << 63) | (font_res.0 as u64),
            glyph_id,
        }
    }

    /// Derive a deterministic `font_id` hash for `(family, bold, italic)`.
    pub fn font_id_for_family(family: &str, bold: bool, italic: bool) -> u64 {
        let mut h = Fnv1aHasher::new();
        h.write_str(family);
        h.write_bool(bold);
        h.write_bool(italic);
        h.finish()
    }

    /// Construct a key from `(family, bold, italic, ch)`.
    pub fn from_family_char(family: &str, bold: bool, italic: bool, ch: char) -> Self {
        Self {
            font_id: Self::font_id_for_family(family, bold, italic),
            glyph_id: ch as u32,
        }
    }

    /// Construct a key from a normalized outline hash when no explicit glyph ID is available.
    pub const fn from_outline_hash(font_id: u64, outline_hash: u64) -> Self {
        Self {
            font_id,
            glyph_id: (outline_hash ^ (outline_hash >> 32)) as u32,
        }
    }
}

/// Configuration for [`GlyphSymbolCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphCacheOptions {
    /// Decimal precision for glyph path coordinates (`0..=6`, default `2`).
    pub precision: u8,
    /// Minify emitted `<symbol>` and `<use>` markup.
    pub minify: bool,
    /// Deduplicate two distinct `(font_id, glyph_id)` keys if their compact `d` geometry matches.
    pub dedup_identical_geometry: bool,
    /// Include `overflow="visible"` on `<symbol>` so glyphs extending past `(0,0)` never clip.
    pub include_overflow_visible: bool,
    /// Emit `viewBox` on `<symbol>` when local bounds are non-empty.
    pub emit_symbol_viewbox: bool,
}

impl Default for GlyphCacheOptions {
    fn default() -> Self {
        Self {
            precision: 2,
            minify: false,
            dedup_identical_geometry: true,
            include_overflow_visible: true,
            emit_symbol_viewbox: false,
        }
    }
}

/// Stored glyph `<symbol>` entry inside [`GlyphSymbolCache`].
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphSymbolEntry {
    pub id: String,
    pub key: GlyphKey,
    pub content_hash: u64,
    pub compact_d: String,
    pub raw_d_bytes: usize,
    pub bounds: Option<RectPx>,
    pub units_per_em: f64,
    pub use_count: usize,
}

/// Handle returned after interning a glyph outline into [`GlyphSymbolCache`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphSymbolHandle {
    pub symbol_id: String,
    pub content_hash: u64,
    pub was_cache_hit: bool,
    pub compact_d_bytes: usize,
    pub raw_d_bytes: usize,
}

/// Concrete placement of a cached glyph symbol (`<use href="#gN" .../>`).
#[derive(Debug, Clone, PartialEq)]
pub struct GlyphUsePlacement {
    pub symbol_id: String,
    pub x: f64,
    pub y: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub rotation_deg: f64,
    pub extra_transform: Option<Transform2D>,
    pub css_class: Option<String>,
    pub fill_attr: Option<String>,
    pub fill_opacity: Option<f64>,
    pub stroke_attr: Option<String>,
    pub stroke_width: Option<f64>,
}

impl GlyphUsePlacement {
    /// Create a simple translation-only placement at `(x, y)`.
    pub fn at(symbol_id: impl Into<String>, x: f64, y: f64) -> Self {
        Self {
            symbol_id: symbol_id.into(),
            x,
            y,
            scale_x: 1.0,
            scale_y: 1.0,
            rotation_deg: 0.0,
            extra_transform: None,
            css_class: None,
            fill_attr: None,
            fill_opacity: None,
            stroke_attr: None,
            stroke_width: None,
        }
    }

    /// Create a scaled placement at `(x, y)` (for normalized em-square symbols).
    pub fn scaled(
        symbol_id: impl Into<String>,
        x: f64,
        y: f64,
        scale_x: f64,
        scale_y: f64,
    ) -> Self {
        Self {
            scale_x,
            scale_y,
            ..Self::at(symbol_id, x, y)
        }
    }
}

/// Compression and cache efficiency statistics for [`GlyphSymbolCache`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlyphCacheStats {
    pub unique_symbols: usize,
    pub total_uses: usize,
    pub cache_hits: usize,
    /// Estimated byte size if every glyph occurrence had been emitted inline as `<path d="..."/>`.
    pub raw_inline_bytes: usize,
    /// Total bytes occupied by all `<symbol id="gN">...</symbol>` definitions.
    pub emitted_symbol_bytes: usize,
    /// Total bytes occupied by all emitted `<use href="#gN" .../>` references.
    pub emitted_use_bytes: usize,
}

impl GlyphCacheStats {
    /// Total deduplicated bytes (`emitted_symbol_bytes + emitted_use_bytes`).
    pub const fn total_emitted_bytes(&self) -> usize {
        self.emitted_symbol_bytes + self.emitted_use_bytes
    }

    /// Overall compression ratio (`raw_inline_bytes / total_emitted_bytes`), or `1.0` when empty.
    pub fn compression_ratio(&self) -> f64 {
        let emitted = self.total_emitted_bytes();
        if emitted == 0 {
            1.0
        } else {
            self.raw_inline_bytes as f64 / emitted as f64
        }
    }

    /// Bytes saved by `<symbol>`/`<use>` caching vs inline `<path>` emission.
    pub const fn bytes_saved(&self) -> usize {
        self.raw_inline_bytes
            .saturating_sub(self.total_emitted_bytes())
    }
}

/// Deterministic font-outline `<symbol>`/`<use>` caching engine.
#[derive(Debug, Clone)]
pub struct GlyphSymbolCache {
    options: GlyphCacheOptions,
    encoder: CompactPathEncoder,
    entries: Vec<GlyphSymbolEntry>,
    by_key: BTreeMap<GlyphKey, usize>,
    by_geom_hash: BTreeMap<u64, Vec<usize>>,
    total_uses: usize,
    cache_hits: usize,
    raw_inline_bytes: usize,
    emitted_use_bytes: usize,
}

impl Default for GlyphSymbolCache {
    fn default() -> Self {
        Self::new(GlyphCacheOptions::default())
    }
}

impl GlyphSymbolCache {
    /// Create a new glyph symbol cache with explicit configuration.
    pub fn new(options: GlyphCacheOptions) -> Self {
        let precision = options.precision.min(MAX_PRECISION);
        let enc_opts = PathEncoderOptions {
            precision,
            use_relative_heuristic: true,
            emit_shorthand_hv: true,
            emit_smooth_curves: true,
            omit_redundant_spaces: true,
            collapse_zero_length_segments: true,
        };
        Self {
            options: GlyphCacheOptions {
                precision,
                ..options
            },
            encoder: CompactPathEncoder::new(enc_opts),
            entries: Vec::new(),
            by_key: BTreeMap::new(),
            by_geom_hash: BTreeMap::new(),
            total_uses: 0,
            cache_hits: 0,
            raw_inline_bytes: 0,
            emitted_use_bytes: 0,
        }
    }

    /// Returns `true` when no glyph symbols are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of unique cached `<symbol>` entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Read-only slice of all cached glyph symbol entries in deterministic ID order.
    pub fn entries(&self) -> &[GlyphSymbolEntry] {
        &self.entries
    }

    /// Look up an existing symbol entry by `(font_id, glyph_id)`.
    pub fn get_by_key(&self, key: GlyphKey) -> Option<&GlyphSymbolEntry> {
        self.by_key.get(&key).and_then(|&idx| self.entries.get(idx))
    }

    /// Intern a `(font_id, glyph_id)` outline from a [`VectorPath`].
    ///
    /// Returns `None` if the path has no verbs (e.g., whitespace glyph).
    pub fn intern_glyph(
        &mut self,
        font_id: u64,
        glyph_id: u32,
        path: &VectorPath,
        units_per_em: f64,
    ) -> Option<GlyphSymbolHandle> {
        if path.is_empty() {
            return None;
        }
        let key = GlyphKey::new(font_id, glyph_id);
        if let Some(&idx) = self.by_key.get(&key) {
            self.entries[idx].use_count += 1;
            self.total_uses += 1;
            self.cache_hits += 1;
            // Inline equivalent: `<path d="{verbose_d}"/>`
            self.raw_inline_bytes += self.entries[idx].raw_d_bytes + 14;
            return Some(GlyphSymbolHandle {
                symbol_id: self.entries[idx].id.clone(),
                content_hash: self.entries[idx].content_hash,
                was_cache_hit: true,
                compact_d_bytes: self.entries[idx].compact_d.len(),
                raw_d_bytes: self.entries[idx].raw_d_bytes,
            });
        }

        let compact_d = self.encoder.encode_vector_path(path);
        if compact_d.is_empty() {
            return None;
        }
        let raw_d_bytes = encode_verbose_path_d(path, self.options.precision).len();
        let content_hash = hash_path_d(&compact_d);

        // Optional structural geometry deduplication across identical outlines.
        if self.options.dedup_identical_geometry
            && let Some(candidates) = self.by_geom_hash.get(&content_hash)
        {
            for &idx in candidates {
                if self.entries[idx].compact_d == compact_d {
                    self.by_key.insert(key, idx);
                    self.entries[idx].use_count += 1;
                    self.total_uses += 1;
                    self.cache_hits += 1;
                    self.raw_inline_bytes += self.entries[idx].raw_d_bytes + 14;
                    return Some(GlyphSymbolHandle {
                        symbol_id: self.entries[idx].id.clone(),
                        content_hash,
                        was_cache_hit: true,
                        compact_d_bytes: self.entries[idx].compact_d.len(),
                        raw_d_bytes: self.entries[idx].raw_d_bytes,
                    });
                }
            }
        }

        let seq = self.entries.len();
        let mut id = String::with_capacity(8);
        id.push('g');
        let _ = write!(id, "{seq}");

        let bounds = path.bounding_box();
        let upem = if units_per_em.is_finite() && units_per_em > 0.0 {
            units_per_em
        } else {
            1000.0
        };

        let entry = GlyphSymbolEntry {
            id: id.clone(),
            key,
            content_hash,
            compact_d: compact_d.clone(),
            raw_d_bytes,
            bounds,
            units_per_em: upem,
            use_count: 1,
        };
        self.entries.push(entry);
        self.by_key.insert(key, seq);
        self.by_geom_hash.entry(content_hash).or_default().push(seq);
        self.total_uses += 1;
        self.raw_inline_bytes += raw_d_bytes + 14;

        Some(GlyphSymbolHandle {
            symbol_id: id,
            content_hash,
            was_cache_hit: false,
            compact_d_bytes: compact_d.len(),
            raw_d_bytes,
        })
    }

    /// Intern a `(font_id, glyph_id)` outline from legacy Paint IR v1 [`PathCmd`] commands.
    pub fn intern_glyph_cmds(
        &mut self,
        font_id: u64,
        glyph_id: u32,
        cmds: &[PathCmd],
        units_per_em: f64,
    ) -> Option<GlyphSymbolHandle> {
        let vp = VectorPath::from_path_cmds(cmds);
        self.intern_glyph(font_id, glyph_id, &vp, units_per_em)
    }

    /// Normalize a positioned `DrawGlyphOutline` path to its local top-left origin `(0, 0)`,
    /// intern its canonical geometry, and return `(handle, origin_x, origin_y)`.
    ///
    /// This allows identical glyph outlines positioned at different `(x, y)` coordinates across
    /// pages to collapse automatically onto a single `<symbol id="gN">`.
    pub fn intern_positioned_outline(
        &mut self,
        font_id: u64,
        path: &VectorPath,
    ) -> Option<(GlyphSymbolHandle, f64, f64)> {
        let (normalized, ox, oy, _) = normalize_path_to_origin(path)?;
        let compact_preview = self.encoder.encode_vector_path(&normalized);
        if compact_preview.is_empty() {
            return None;
        }
        let geom_hash = hash_path_d(&compact_preview);
        let key = GlyphKey::from_outline_hash(font_id, geom_hash);
        let handle = self.intern_glyph(key.font_id, key.glyph_id, &normalized, 1.0)?;
        Some((handle, ox, oy))
    }

    /// Extract and intern a glyph directly from a parsed `ttf_parser::Face` at normalized
    /// 1-px unit scale (so `<use transform="translate(x y) scale(font_size)">` works for
    /// every font size without duplicating the symbol!).
    pub fn intern_ttf_glyph(
        &mut self,
        font_id: u64,
        face: &Face<'_>,
        glyph_id: GlyphId,
    ) -> Option<(GlyphSymbolHandle, f64)> {
        let upem = f64::from(face.units_per_em().max(1));
        let scale = 1.0 / upem;
        let advance = face
            .glyph_hor_advance(glyph_id)
            .map_or(0.5, |a| f64::from(a) * scale);

        let key = GlyphKey::new(font_id, u32::from(glyph_id.0));
        if let Some(&idx) = self.by_key.get(&key) {
            self.entries[idx].use_count += 1;
            self.total_uses += 1;
            self.cache_hits += 1;
            self.raw_inline_bytes += self.entries[idx].raw_d_bytes + 14;
            return Some((
                GlyphSymbolHandle {
                    symbol_id: self.entries[idx].id.clone(),
                    content_hash: self.entries[idx].content_hash,
                    was_cache_hit: true,
                    compact_d_bytes: self.entries[idx].compact_d.len(),
                    raw_d_bytes: self.entries[idx].raw_d_bytes,
                },
                advance,
            ));
        }

        // Extract in em-normalized coordinates scaled by 100 units so 2-decimal precision
        // retains crisp 0.01% em fidelity (~0.001px at 10pt) with short integers!
        const SYMBOL_EM_GRID: f64 = 100.0;
        let path = extract_ttf_glyph_outline(face, glyph_id, SYMBOL_EM_GRID / upem)?;
        let handle = self.intern_glyph(font_id, u32::from(glyph_id.0), &path, SYMBOL_EM_GRID)?;
        Some((handle, advance))
    }

    /// Outline an entire text string using embedded TTF/OTF font bytes, caching each unique
    /// `(font_id, glyph_id)` into `<symbol>` entries and returning compact `<use>` placements.
    #[allow(clippy::too_many_arguments)]
    pub fn outline_text_with_ttf_bytes(
        &mut self,
        font_bytes: &[u8],
        text: &str,
        x: f64,
        baseline_y: f64,
        font_size_px: f64,
        ratio_percent: u16,
        spacing_percent: i16,
    ) -> Option<Vec<GlyphUsePlacement>> {
        let face = Face::parse(font_bytes, 0).ok()?;
        let font_id = fnv1a_64(font_bytes);
        let ratio = (f64::from(ratio_percent.max(10)) / 100.0).clamp(0.1, 5.0);
        let extra_spacing = font_size_px * (f64::from(spacing_percent) / 100.0);
        let upem = f64::from(face.units_per_em().max(1));

        let mut placements = Vec::with_capacity(text.chars().count());
        let mut cursor_x = x;

        for ch in text.chars() {
            if ch == ' ' {
                let space_adv = face
                    .glyph_index(' ')
                    .and_then(|g| face.glyph_hor_advance(g))
                    .map_or(0.33, |a| f64::from(a) / upem);
                cursor_x += space_adv * font_size_px * ratio + extra_spacing;
                continue;
            }
            let Some(gid) = face.glyph_index(ch) else {
                cursor_x += font_size_px * 0.5 * ratio + extra_spacing;
                continue;
            };
            if let Some((handle, norm_adv)) = self.intern_ttf_glyph(font_id, &face, gid) {
                let sx = (font_size_px * ratio) / 100.0;
                let sy = font_size_px / 100.0;
                placements.push(GlyphUsePlacement::scaled(
                    handle.symbol_id,
                    cursor_x,
                    baseline_y,
                    sx,
                    sy,
                ));
                cursor_x += norm_adv * font_size_px * ratio + extra_spacing;
            } else {
                let adv = face
                    .glyph_hor_advance(gid)
                    .map_or(0.5, |a| f64::from(a) / upem);
                cursor_x += adv * font_size_px * ratio + extra_spacing;
            }
        }
        Some(placements)
    }

    /// Format a `<use href="#gN" .../>` element into `out` and account for emitted use bytes.
    pub fn write_use_element(&mut self, placement: &GlyphUsePlacement, out: &mut String) {
        let start = out.len();
        format_use_element_with_precision(placement, self.options.precision, out);
        self.emitted_use_bytes += out.len().saturating_sub(start);
    }

    /// Emit all cached `<symbol id="gN">...</symbol>` definitions into `out`.
    pub fn emit_symbols(&self, out: &mut String, indent: usize) {
        let pad = if !self.options.minify && indent > 0 {
            " ".repeat(indent)
        } else {
            String::new()
        };
        for entry in &self.entries {
            if !pad.is_empty() {
                out.push_str(&pad);
            }
            write_symbol_xml(entry, self.options, out);
            if !self.options.minify {
                out.push('\n');
            }
        }
    }

    /// Stream all cached `<symbol id="gN">...</symbol>` definitions through [`SvgChunkWriter`].
    pub fn stream_symbols<S: SvgChunkSink + ?Sized>(
        &self,
        writer: &mut SvgChunkWriter<'_, S>,
        indent: usize,
    ) -> Result<(), SvgStreamError> {
        let pad = if !self.options.minify && indent > 0 {
            " ".repeat(indent)
        } else {
            String::new()
        };
        let mut scratch = String::with_capacity(256);
        for entry in &self.entries {
            if !pad.is_empty() {
                writer.push_str(&pad)?;
            }
            scratch.clear();
            write_symbol_xml(entry, self.options, &mut scratch);
            writer.push_str(&scratch)?;
            if !self.options.minify {
                writer.push_char('\n')?;
            }
        }
        Ok(())
    }

    /// Compute current cache statistics including symbol and `<use>` byte sizes.
    pub fn stats(&self) -> GlyphCacheStats {
        let mut emitted_symbol_bytes = 0usize;
        let mut scratch = String::with_capacity(128);
        for entry in &self.entries {
            scratch.clear();
            write_symbol_xml(entry, self.options, &mut scratch);
            emitted_symbol_bytes += scratch.len();
        }
        GlyphCacheStats {
            unique_symbols: self.entries.len(),
            total_uses: self.total_uses,
            cache_hits: self.cache_hits,
            raw_inline_bytes: self.raw_inline_bytes,
            emitted_symbol_bytes,
            emitted_use_bytes: self.emitted_use_bytes,
        }
    }
}

/// Format a single `<use href="#gN" .../>` element without mutating cache state.
pub fn format_use_element_with_precision(
    placement: &GlyphUsePlacement,
    precision: u8,
    out: &mut String,
) {
    let p = precision.min(MAX_PRECISION);
    let has_scale =
        (placement.scale_x - 1.0).abs() > 1e-6 || (placement.scale_y - 1.0).abs() > 1e-6;
    let has_rot = placement.rotation_deg.abs() > 1e-6;
    let has_extra = placement.extra_transform.is_some_and(|m| !m.is_identity());

    out.push_str("<use href=\"#");
    write_xml_attr(out, &placement.symbol_id);
    out.push('"');

    if !has_scale && !has_rot && !has_extra {
        if placement.x.abs() >= 1e-9 {
            out.push_str(" x=\"");
            write_compact_number(out, placement.x, p);
            out.push('"');
        }
        if placement.y.abs() >= 1e-9 {
            out.push_str(" y=\"");
            write_compact_number(out, placement.y, p);
            out.push('"');
        }
    } else {
        // Combine translate + rotate + scale + extra_transform cleanly into a single SVG transform.
        let mut combined = Transform2D::translate(placement.x, placement.y);
        if has_rot {
            combined = combined.compose(&Transform2D::rotate_deg(placement.rotation_deg));
        }
        if has_scale {
            combined = combined.compose(&Transform2D::scale(placement.scale_x, placement.scale_y));
        }
        if let Some(extra) = placement.extra_transform
            && !extra.is_identity()
        {
            combined = combined.compose(&extra);
        }
        if !combined.is_identity() {
            out.push_str(" transform=\"");
            write_compact_transform(out, &combined, p);
            out.push('"');
        }
    }

    if let Some(cls) = &placement.css_class
        && !cls.is_empty()
    {
        out.push_str(" class=\"");
        write_xml_attr(out, cls);
        out.push('"');
    }
    if let Some(fill) = &placement.fill_attr {
        out.push_str(" fill=\"");
        write_xml_attr(out, fill);
        out.push('"');
    }
    if let Some(op) = placement.fill_opacity
        && (op - 1.0).abs() > 1e-4
    {
        out.push_str(" fill-opacity=\"");
        write_compact_number(out, op.clamp(0.0, 1.0), 3);
        out.push('"');
    }
    if let Some(stroke) = &placement.stroke_attr {
        out.push_str(" stroke=\"");
        write_xml_attr(out, stroke);
        out.push('"');
    }
    if let Some(sw) = placement.stroke_width
        && sw > 0.0
    {
        out.push_str(" stroke-width=\"");
        write_compact_number(out, sw, p);
        out.push('"');
    }

    out.push_str("/>");
}

fn write_symbol_xml(entry: &GlyphSymbolEntry, options: GlyphCacheOptions, out: &mut String) {
    out.push_str("<symbol id=\"");
    out.push_str(&entry.id);
    out.push('"');
    if options.include_overflow_visible {
        out.push_str(" overflow=\"visible\"");
    }
    if options.emit_symbol_viewbox
        && let Some(bb) = entry.bounds
        && bb.width > 0.0
        && bb.height > 0.0
    {
        out.push_str(" viewBox=\"");
        write_compact_number(out, bb.x, options.precision);
        out.push(' ');
        write_compact_number(out, bb.y, options.precision);
        out.push(' ');
        write_compact_number(out, bb.width, options.precision);
        out.push(' ');
        write_compact_number(out, bb.height, options.precision);
        out.push('"');
    }
    out.push_str("><path d=\"");
    out.push_str(&entry.compact_d);
    out.push_str("\"/></symbol>");
}

struct VectorPathOutlineBuilder {
    scale: f64,
    path: VectorPath,
}

impl OutlineBuilder for VectorPathOutlineBuilder {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path
            .move_to(f64::from(x) * self.scale, -f64::from(y) * self.scale);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path
            .line_to(f64::from(x) * self.scale, -f64::from(y) * self.scale);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.path.quad_to(
            f64::from(x1) * self.scale,
            -f64::from(y1) * self.scale,
            f64::from(x) * self.scale,
            -f64::from(y) * self.scale,
        );
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.path.cubic_to(
            f64::from(x1) * self.scale,
            -f64::from(y1) * self.scale,
            f64::from(x2) * self.scale,
            -f64::from(y2) * self.scale,
            f64::from(x) * self.scale,
            -f64::from(y) * self.scale,
        );
    }

    fn close(&mut self) {
        self.path.close();
    }
}

/// Extract a scaled [`VectorPath`] outline from a `ttf_parser::Face` for `glyph_id`.
///
/// Y coordinates are flipped from font Y-up into SVG Y-down coordinates.
pub fn extract_ttf_glyph_outline(
    face: &Face<'_>,
    glyph_id: GlyphId,
    scale: f64,
) -> Option<VectorPath> {
    let mut builder = VectorPathOutlineBuilder {
        scale,
        path: VectorPath::with_capacity(32),
    };
    face.outline_glyph(glyph_id, &mut builder)?;
    if builder.path.is_empty() {
        None
    } else {
        Some(builder.path)
    }
}

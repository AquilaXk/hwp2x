//! Complete binary OpenType `GPOS` Lookup Types 1–9 evaluator specializing in complex
//! anchor and cursive positioning:
//! - **LookupType 3 (`CursivePos`)**: Entry/Exit anchor alignment & multi-glyph chain
//!   propagation across both LTR and RTL (`LOOKUP_FLAG_RIGHT_TO_LEFT`) runs
//! - **LookupType 4 (`MarkBasePos`)**: Mark-to-Base attachment
//! - **LookupType 5 (`MarkLigPos`)**: Component-indexed Mark-to-Ligature attachment
//! - **LookupType 6 (`MarkMarkPos`)**: Recursive Mark-to-Mark stacking chains
//! - **LookupTypes 7 & 8 (`ContextPos` / `ChainContextPos`)**: Formats 1, 2, 3 with
//!   nested `SequenceLookupRecord` recursion (capped at depth 16)
//! - **LookupType 9 (`ExtensionPos`)**: 32-bit offset indirection for Types 1–8
//! - **Anchor Formats 1, 2, 3** with full `Device` (2/4/8-bit ppem deltas) and
//!   `VariationIndex` (`0x8000` -> `GDEF` v1.3 [`ItemVariationStore`]) delta resolution
//! - **Full `GDEF` v1.0 / v1.2 / v1.3** filtering (`GlyphClassDef`, `MarkAttachClassDef`,
//!   `MarkGlyphSetsDef`, `AttachList`, `LigCaretList`, `ItemVarStore`).

use super::{ComplexGlyphItem, read_i16, read_u16, read_u32};
use crate::renderer::shaping::Direction;
use crate::renderer::shaping::adv::var_font::ItemVariationStore;
use crate::renderer::shaping::buffer::{GLYPH_FLAG_IS_LIGATURE, GLYPH_FLAG_IS_MARK};
use crate::renderer::shaping::gdef::{
    ClassDef, Coverage, GlyphClass, LOOKUP_FLAG_IGNORE_BASE_GLYPHS, LOOKUP_FLAG_IGNORE_LIGATURES,
    LOOKUP_FLAG_IGNORE_MARKS, LOOKUP_FLAG_MARK_ATTACHMENT_TYPE_MASK, LOOKUP_FLAG_RIGHT_TO_LEFT,
    LOOKUP_FLAG_USE_MARK_FILTERING_SET, collect_feature_lookups,
};

/// Maximum nested contextual GPOS lookup recursion depth.
const MAX_GPOS_RECURSION: usize = 16;

/// OpenType `DeviceTable` delta format code for `VariationIndex` tables (`GDEF` v1.3).
pub const DEVICE_FORMAT_VARIATION_INDEX: u16 = 0x8000;

// ============================================================================
// 1. Attachment Type & Evaluation Context
// ============================================================================

/// Attachment relationship linking a child glyph to a parent glyph in the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum AttachType {
    /// Unattached independent glyph.
    #[default]
    None = 0,
    /// Cursive attachment (`GPOS` LookupType 3) propagating cumulative baseline Y shifts.
    Cursive = 1,
    /// Mark attachment (`GPOS` LookupTypes 4, 5, 6) propagating full `(x, y)` parent offsets.
    Mark = 2,
}

/// Evaluation parameters for resolving Anchor Format 3 `Device` and `VariationIndex` deltas.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnchorEvalContext<'a> {
    /// Horizontal pixels-per-em for `Device` hinting tables (`0` disables ppem deltas).
    pub ppem_x: u16,
    /// Vertical pixels-per-em for `Device` hinting tables (`0` disables ppem deltas).
    pub ppem_y: u16,
    /// Normalized variable font coordinates in `[-1.0, 1.0]`.
    pub variation_coords: &'a [f32],
    /// Optional `GDEF` v1.3 `ItemVariationStore` for `VariationIndex` delta resolution.
    pub var_store: Option<ItemVariationStore<'a>>,
}

// ============================================================================
// 2. OpenType `Device` & `VariationIndex` Tables
// ============================================================================

/// Parsed OpenType `Device` (Formats 1/2/3 bit-packed ppem deltas) or `VariationIndex`
/// (`deltaFormat == 0x8000`) table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceTable<'a> {
    /// Pixel-size hinting delta table (`deltaFormat` 1 = 2-bit, 2 = 4-bit, 3 = 8-bit signed).
    Delta {
        start_size: u16,
        end_size: u16,
        format: u16,
        words: &'a [u8],
    },
    /// Variable font delta-set index pair (`deltaFormat == 0x8000`).
    VariationIndex { outer_index: u16, inner_index: u16 },
}

impl<'a> DeviceTable<'a> {
    /// Parse a `Device` or `VariationIndex` table starting at `off` within `buf`.
    pub fn parse(buf: &'a [u8], off: usize) -> Option<Self> {
        if off == 0 {
            return None;
        }
        let sub = buf.get(off..)?;
        if sub.len() < 6 {
            return None;
        }
        let first = read_u16(sub, 0)?;
        let second = read_u16(sub, 2)?;
        let format = read_u16(sub, 4)?;

        if format == DEVICE_FORMAT_VARIATION_INDEX {
            return Some(Self::VariationIndex {
                outer_index: first,
                inner_index: second,
            });
        }

        if !matches!(format, 1..=3) || first > second {
            return None;
        }
        let count = usize::from(second - first) + 1;
        let bits_per_value = 1usize << format; // 2, 4, or 8 bits
        let values_per_word = 16 / bits_per_value;
        let word_count = count.div_ceil(values_per_word);
        let byte_len = word_count.checked_mul(2)?;
        let words = sub.get(6..6usize.checked_add(byte_len)?)?;

        Some(Self::Delta {
            start_size: first,
            end_size: second,
            format,
            words,
        })
    }

    /// Evaluate the integer design-unit / pixel delta at `ppem` (for `Delta`) or at
    /// `variation_coords` via `var_store` (for `VariationIndex`).
    pub fn evaluate(
        &self,
        ppem: u16,
        var_store: Option<ItemVariationStore<'_>>,
        variation_coords: &[f32],
    ) -> i32 {
        match *self {
            Self::Delta {
                start_size,
                end_size,
                format,
                words,
            } => {
                if ppem == 0 || ppem < start_size || ppem > end_size {
                    return 0;
                }
                let idx = usize::from(ppem - start_size);
                let bits = 1usize << format; // 2, 4, or 8
                let per_word = 16 / bits;
                let word_idx = idx / per_word;
                let slot_in_word = idx % per_word;
                let Some(word) = read_u16(words, word_idx * 2) else {
                    return 0;
                };
                // Values are packed MSB-first within each big-endian u16 word.
                let shift = 16 - (slot_in_word + 1) * bits;
                let mask = (1u16 << bits) - 1;
                let raw = (word >> shift) & mask;
                // Sign-extend from `bits` bits to `i32`
                let sign_bit = 1u16 << (bits - 1);
                if (raw & sign_bit) != 0 {
                    i32::from(raw) - (1i32 << bits)
                } else {
                    i32::from(raw)
                }
            }
            Self::VariationIndex {
                outer_index,
                inner_index,
            } => {
                if variation_coords.is_empty() {
                    return 0;
                }
                let Some(store) = var_store else {
                    return 0;
                };
                store
                    .evaluate_delta(outer_index, inner_index, variation_coords)
                    .round() as i32
            }
        }
    }
}

// ============================================================================
// 3. OpenType `Anchor` Table (Formats 1, 2, 3)
// ============================================================================

/// Parsed OpenType `Anchor` table (Formats 1, 2, or 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnchorTable<'a> {
    pub format: u16,
    pub x: i16,
    pub y: i16,
    /// Optional contour point index (Format 2 only).
    pub contour_point: Option<u16>,
    /// Optional X `Device` or `VariationIndex` delta table (Format 3 only).
    pub x_device: Option<DeviceTable<'a>>,
    /// Optional Y `Device` or `VariationIndex` delta table (Format 3 only).
    pub y_device: Option<DeviceTable<'a>>,
}

impl<'a> AnchorTable<'a> {
    /// Parse an OpenType `Anchor` table at `off` within `buf`.
    pub fn parse(buf: &'a [u8], off: usize) -> Option<Self> {
        if off == 0 {
            return None;
        }
        let sub = buf.get(off..)?;
        if sub.len() < 6 {
            return None;
        }
        let format = read_u16(sub, 0)?;
        let x = read_i16(sub, 2)?;
        let y = read_i16(sub, 4)?;

        match format {
            1 => Some(Self {
                format,
                x,
                y,
                contour_point: None,
                x_device: None,
                y_device: None,
            }),
            2 => {
                let pt = read_u16(sub, 6)?;
                Some(Self {
                    format,
                    x,
                    y,
                    contour_point: Some(pt),
                    x_device: None,
                    y_device: None,
                })
            }
            3 => {
                let x_dev_off = usize::from(read_u16(sub, 6)?);
                let y_dev_off = usize::from(read_u16(sub, 8)?);
                let x_device = DeviceTable::parse(sub, x_dev_off);
                let y_device = DeviceTable::parse(sub, y_dev_off);
                Some(Self {
                    format,
                    x,
                    y,
                    contour_point: None,
                    x_device,
                    y_device,
                })
            }
            _ => None,
        }
    }

    /// Resolve this anchor's `(x, y)` coordinates in design units, applying any Format 3
    /// `Device` or `VariationIndex` deltas from `ctx`.
    #[inline]
    pub fn resolve(&self, ctx: &AnchorEvalContext<'_>) -> (i32, i32) {
        let dx = self.x_device.map_or(0, |d| {
            d.evaluate(ctx.ppem_x, ctx.var_store, ctx.variation_coords)
        });
        let dy = self.y_device.map_or(0, |d| {
            d.evaluate(ctx.ppem_y, ctx.var_store, ctx.variation_coords)
        });
        (i32::from(self.x) + dx, i32::from(self.y) + dy)
    }
}

// ============================================================================
// 4. Full `GDEF` v1.0 / v1.2 / v1.3 Context (`MarkGlyphSetsDef` + `ItemVarStore`)
// ============================================================================

/// Enhanced zero-copy `GDEF` parser supporting v1.0, v1.2 (`MarkGlyphSetsDef`),
/// and v1.3 (`ItemVarStore`), plus `AttachList` and `LigCaretList`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GdefContext<'a> {
    data: &'a [u8],
    glyph_class_def: Option<ClassDef<'a>>,
    attach_list_off: Option<usize>,
    lig_caret_list_off: Option<usize>,
    mark_attach_class_def: Option<ClassDef<'a>>,
    mark_glyph_sets_off: Option<usize>,
    var_store: Option<ItemVariationStore<'a>>,
}

impl<'a> GdefContext<'a> {
    /// Parse an OpenType `GDEF` table (v1.0, v1.2, or v1.3).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 12 {
            return None;
        }
        let major = read_u16(data, 0)?;
        let minor = read_u16(data, 2)?;
        if major != 1 {
            return None;
        }
        let glyph_class_off = usize::from(read_u16(data, 4)?);
        let attach_list_raw = usize::from(read_u16(data, 6)?);
        let lig_caret_raw = usize::from(read_u16(data, 8)?);
        let mark_attach_off = usize::from(read_u16(data, 10)?);

        let mark_glyph_sets_off = if minor >= 2 && data.len() >= 14 {
            let off = usize::from(read_u16(data, 12)?);
            (off != 0 && off < data.len()).then_some(off)
        } else {
            None
        };

        let var_store = if minor >= 3 && data.len() >= 18 {
            let off = read_u32(data, 14)? as usize;
            if off != 0 && off < data.len() {
                ItemVariationStore::parse(&data[off..])
            } else {
                None
            }
        } else {
            None
        };

        let glyph_class_def = (glyph_class_off != 0 && glyph_class_off < data.len())
            .then(|| ClassDef::parse(&data[glyph_class_off..]))
            .flatten();
        let mark_attach_class_def = (mark_attach_off != 0 && mark_attach_off < data.len())
            .then(|| ClassDef::parse(&data[mark_attach_off..]))
            .flatten();
        let attach_list_off =
            (attach_list_raw != 0 && attach_list_raw < data.len()).then_some(attach_list_raw);
        let lig_caret_list_off =
            (lig_caret_raw != 0 && lig_caret_raw < data.len()).then_some(lig_caret_raw);

        Some(Self {
            data,
            glyph_class_def,
            attach_list_off,
            lig_caret_list_off,
            mark_attach_class_def,
            mark_glyph_sets_off,
            var_store,
        })
    }

    /// Return the `GDEF` [`GlyphClass`] for `gid`.
    #[inline]
    pub fn glyph_class(&self, gid: u16) -> GlyphClass {
        self.glyph_class_def
            .map_or(GlyphClass::Unknown, |c| GlyphClass::from_u16(c.get(gid)))
    }

    /// Return the `GDEF` `MarkAttachClassDef` value for `gid` (`0` if unassigned).
    #[inline]
    pub fn mark_attach_class(&self, gid: u16) -> u16 {
        self.mark_attach_class_def.map_or(0, |c| c.get(gid))
    }

    /// Return the parsed `GDEF` v1.3 [`ItemVariationStore`], if present.
    #[inline]
    pub const fn var_store(&self) -> Option<ItemVariationStore<'a>> {
        self.var_store
    }

    /// Check whether `gid` belongs to `MarkGlyphSetsDef[set_index]`.
    pub fn is_in_mark_glyph_set(&self, set_index: u16, gid: u16) -> bool {
        let Some(off) = self.mark_glyph_sets_off else {
            return false;
        };
        let Some(table) = self.data.get(off..) else {
            return false;
        };
        if table.len() < 4 || read_u16(table, 0) != Some(1) {
            return false;
        }
        let count = read_u16(table, 2).unwrap_or(0);
        if set_index >= count {
            return false;
        }
        let Some(cov_off) = read_u32(table, 4 + usize::from(set_index) * 4).map(|v| v as usize)
        else {
            return false;
        };
        let Some(cov_slice) = table.get(cov_off..) else {
            return false;
        };
        Coverage::parse(cov_slice).is_some_and(|cov| cov.get(gid).is_some())
    }

    /// Evaluate OpenType `LookupFlag` filtering rules for `gid`.
    #[inline]
    pub fn should_ignore(
        &self,
        gid: u16,
        lookup_flag: u16,
        mark_filtering_set: Option<u16>,
    ) -> bool {
        match self.glyph_class(gid) {
            GlyphClass::Base => (lookup_flag & LOOKUP_FLAG_IGNORE_BASE_GLYPHS) != 0,
            GlyphClass::Ligature => (lookup_flag & LOOKUP_FLAG_IGNORE_LIGATURES) != 0,
            GlyphClass::Mark => {
                if (lookup_flag & LOOKUP_FLAG_IGNORE_MARKS) != 0 {
                    return true;
                }
                let attach_type = (lookup_flag & LOOKUP_FLAG_MARK_ATTACHMENT_TYPE_MASK) >> 8;
                if attach_type != 0 && self.mark_attach_class(gid) != attach_type {
                    return true;
                }
                if (lookup_flag & LOOKUP_FLAG_USE_MARK_FILTERING_SET) != 0
                    && let Some(set_idx) = mark_filtering_set
                    && !self.is_in_mark_glyph_set(set_idx, gid)
                {
                    return true;
                }
                false
            }
            GlyphClass::Component | GlyphClass::Unknown => false,
        }
    }

    /// Read contour attachment point indices for `gid` from `GDEF::AttachList`, if present.
    pub fn attach_points(&self, gid: u16) -> Vec<u16> {
        let Some(off) = self.attach_list_off else {
            return Vec::new();
        };
        let Some(table) = self.data.get(off..) else {
            return Vec::new();
        };
        let Some(cov_off) = read_u16(table, 0).map(usize::from) else {
            return Vec::new();
        };
        let Some(cov) = table.get(cov_off..).and_then(Coverage::parse) else {
            return Vec::new();
        };
        let Some(cov_idx) = cov.get(gid).map(usize::from) else {
            return Vec::new();
        };
        let Some(glyph_count) = read_u16(table, 2).map(usize::from) else {
            return Vec::new();
        };
        if cov_idx >= glyph_count {
            return Vec::new();
        }
        let Some(ap_off) = read_u16(table, 4 + cov_idx * 2).map(usize::from) else {
            return Vec::new();
        };
        let Some(ap_table) = table.get(ap_off..) else {
            return Vec::new();
        };
        let Some(pt_count) = read_u16(ap_table, 0).map(usize::from) else {
            return Vec::new();
        };
        let mut pts = Vec::with_capacity(pt_count);
        for i in 0..pt_count {
            if let Some(p) = read_u16(ap_table, 2 + i * 2) {
                pts.push(p);
            }
        }
        pts
    }

    /// Read ligature caret coordinates for `gid` from `GDEF::LigCaretList` (CaretValue Formats
    /// 1, 2, and 3 with `Device`/`VariationIndex` delta resolution).
    pub fn ligature_carets(&self, gid: u16, ctx: &AnchorEvalContext<'_>) -> Vec<i32> {
        let Some(off) = self.lig_caret_list_off else {
            return Vec::new();
        };
        let Some(table) = self.data.get(off..) else {
            return Vec::new();
        };
        let Some(cov_off) = read_u16(table, 0).map(usize::from) else {
            return Vec::new();
        };
        let Some(cov) = table.get(cov_off..).and_then(Coverage::parse) else {
            return Vec::new();
        };
        let Some(cov_idx) = cov.get(gid).map(usize::from) else {
            return Vec::new();
        };
        let Some(lig_count) = read_u16(table, 2).map(usize::from) else {
            return Vec::new();
        };
        if cov_idx >= lig_count {
            return Vec::new();
        }
        let Some(lig_off) = read_u16(table, 4 + cov_idx * 2).map(usize::from) else {
            return Vec::new();
        };
        let Some(lig_table) = table.get(lig_off..) else {
            return Vec::new();
        };
        let Some(caret_count) = read_u16(lig_table, 0).map(usize::from) else {
            return Vec::new();
        };

        let mut carets = Vec::with_capacity(caret_count);
        for i in 0..caret_count {
            let Some(cv_off) = read_u16(lig_table, 2 + i * 2).map(usize::from) else {
                continue;
            };
            let Some(cv) = lig_table.get(cv_off..) else {
                continue;
            };
            let Some(fmt) = read_u16(cv, 0) else {
                continue;
            };
            match fmt {
                1 => {
                    if let Some(coord) = read_i16(cv, 2) {
                        carets.push(i32::from(coord));
                    }
                }
                2 => {
                    if let Some(pt_idx) = read_u16(cv, 2) {
                        carets.push(i32::from(pt_idx));
                    }
                }
                3 => {
                    if let Some(coord) = read_i16(cv, 2) {
                        let dev_off = read_u16(cv, 4).map(usize::from).unwrap_or(0);
                        let delta = DeviceTable::parse(cv, dev_off).map_or(0, |d| {
                            d.evaluate(ctx.ppem_x, ctx.var_store, ctx.variation_coords)
                        });
                        carets.push(i32::from(coord) + delta);
                    }
                }
                _ => {}
            }
        }
        carets
    }
}

// ============================================================================
// 5. OpenType `ValueRecord` with `Device` / `VariationIndex` Deltas
// ============================================================================

#[derive(Debug, Clone, Copy, Default)]
struct ResolvedValueRecord {
    x_placement: i32,
    y_placement: i32,
    x_advance: i32,
    y_advance: i32,
}

impl ResolvedValueRecord {
    #[inline]
    fn byte_size(format: u16) -> usize {
        ((format & 0x00FF).count_ones() as usize) * 2
    }

    fn parse_and_resolve(
        subtable: &[u8],
        off: usize,
        format: u16,
        ctx: &AnchorEvalContext<'_>,
    ) -> Option<Self> {
        let mut pos = off;
        let mut rec = Self::default();
        if (format & 0x0001) != 0 {
            rec.x_placement = i32::from(read_i16(subtable, pos)?);
            pos += 2;
        }
        if (format & 0x0002) != 0 {
            rec.y_placement = i32::from(read_i16(subtable, pos)?);
            pos += 2;
        }
        if (format & 0x0004) != 0 {
            rec.x_advance = i32::from(read_i16(subtable, pos)?);
            pos += 2;
        }
        if (format & 0x0008) != 0 {
            rec.y_advance = i32::from(read_i16(subtable, pos)?);
            pos += 2;
        }
        if (format & 0x0010) != 0 {
            let dev_off = usize::from(read_u16(subtable, pos)?);
            pos += 2;
            if let Some(dev) = DeviceTable::parse(subtable, dev_off) {
                rec.x_placement += dev.evaluate(ctx.ppem_x, ctx.var_store, ctx.variation_coords);
            }
        }
        if (format & 0x0020) != 0 {
            let dev_off = usize::from(read_u16(subtable, pos)?);
            pos += 2;
            if let Some(dev) = DeviceTable::parse(subtable, dev_off) {
                rec.y_placement += dev.evaluate(ctx.ppem_y, ctx.var_store, ctx.variation_coords);
            }
        }
        if (format & 0x0040) != 0 {
            let dev_off = usize::from(read_u16(subtable, pos)?);
            pos += 2;
            if let Some(dev) = DeviceTable::parse(subtable, dev_off) {
                rec.x_advance += dev.evaluate(ctx.ppem_x, ctx.var_store, ctx.variation_coords);
            }
        }
        if (format & 0x0080) != 0 {
            let dev_off = usize::from(read_u16(subtable, pos)?);
            if let Some(dev) = DeviceTable::parse(subtable, dev_off) {
                rec.y_advance += dev.evaluate(ctx.ppem_y, ctx.var_store, ctx.variation_coords);
            }
        }
        Some(rec)
    }

    #[inline]
    fn apply_to(self, g: &mut ComplexGlyphItem) {
        g.x_offset += self.x_placement;
        g.y_offset += self.y_placement;
        g.x_advance += self.x_advance;
        g.y_advance += self.y_advance;
    }

    #[inline]
    fn is_non_zero(self) -> bool {
        self.x_placement != 0 || self.y_placement != 0 || self.x_advance != 0 || self.y_advance != 0
    }
}

// ============================================================================
// 6. `GposAnchorEvaluator` — Binary OpenType GPOS LookupTypes 1–9
// ============================================================================

/// Execution counters returned by [`GposAnchorEvaluator::apply_lookups`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GposAnchorStats {
    pub single_applied: usize,
    pub pair_applied: usize,
    pub cursive_applied: usize,
    pub mark_to_base_applied: usize,
    pub mark_to_ligature_applied: usize,
    pub mark_to_mark_applied: usize,
    pub context_applied: usize,
    pub chains_resolved: usize,
}

impl GposAnchorStats {
    #[inline]
    pub const fn total_anchor_ops(&self) -> usize {
        self.cursive_applied
            + self.mark_to_base_applied
            + self.mark_to_ligature_applied
            + self.mark_to_mark_applied
    }
}

/// Zero-copy binary OpenType `GPOS` evaluator for Lookup Types 1–9 with full Anchor Formats
/// 1/2/3, `Device`/`VariationIndex` delta resolution, and `GDEF` v1.0/v1.2/v1.3 filtering.
#[derive(Debug, Clone, Copy)]
pub struct GposAnchorEvaluator<'a> {
    data: &'a [u8],
    script_list_off: usize,
    feature_list_off: usize,
    lookup_list_off: usize,
}

impl<'a> GposAnchorEvaluator<'a> {
    /// Parse a binary OpenType `GPOS` table (v1.0 or v1.1).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let major = read_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let script_list_off = usize::from(read_u16(data, 4)?);
        let feature_list_off = usize::from(read_u16(data, 6)?);
        let lookup_list_off = usize::from(read_u16(data, 8)?);
        if script_list_off >= data.len()
            || feature_list_off >= data.len()
            || lookup_list_off >= data.len()
        {
            return None;
        }
        Some(Self {
            data,
            script_list_off,
            feature_list_off,
            lookup_list_off,
        })
    }

    /// Total number of lookups in this `GPOS` `LookupList`.
    pub fn lookup_count(&self) -> usize {
        read_u16(self.data, self.lookup_list_off)
            .map(usize::from)
            .unwrap_or(0)
    }

    /// Collect sorted deduplicated lookup indices for the requested script, language, and features.
    pub fn collect_lookups(
        &self,
        preferred_scripts: &[[u8; 4]],
        preferred_lang: Option<[u8; 4]>,
        enabled_features: &[[u8; 4]],
    ) -> Vec<u16> {
        collect_feature_lookups(
            self.data,
            self.script_list_off,
            self.feature_list_off,
            preferred_scripts,
            preferred_lang,
            enabled_features,
        )
    }

    /// Apply the specified GPOS `lookup_indices` in order, then propagate all cursive and
    /// mark attachment chains into final renderable `(x_offset, y_offset)` coordinates.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_lookups(
        &self,
        lookup_indices: &[u16],
        items: &mut [ComplexGlyphItem],
        gdef: &GdefContext<'_>,
        direction: Direction,
        ppem_x: u16,
        ppem_y: u16,
        variation_coords: &[f32],
    ) -> GposAnchorStats {
        let ctx = AnchorEvalContext {
            ppem_x,
            ppem_y,
            variation_coords,
            var_store: gdef.var_store(),
        };
        let mut stats = GposAnchorStats::default();
        for &l_idx in lookup_indices {
            self.apply_single_lookup(l_idx, items, gdef, direction, &ctx, 0, &mut stats);
        }
        stats.chains_resolved = propagate_attachment_chains(items, direction);
        stats
    }

    /// Convenience helper applying every lookup in `0..lookup_count()` sequentially.
    pub fn apply_all_lookups(
        &self,
        items: &mut [ComplexGlyphItem],
        gdef: &GdefContext<'_>,
        direction: Direction,
        ppem_x: u16,
        ppem_y: u16,
        variation_coords: &[f32],
    ) -> GposAnchorStats {
        let count = self.lookup_count();
        let indices: Vec<u16> = (0..count).filter_map(|i| u16::try_from(i).ok()).collect();
        self.apply_lookups(
            &indices,
            items,
            gdef,
            direction,
            ppem_x,
            ppem_y,
            variation_coords,
        )
    }

    fn get_lookup(&self, lookup_idx: u16) -> Option<(u16, u16, Option<u16>, Vec<usize>)> {
        let count = usize::from(read_u16(self.data, self.lookup_list_off)?);
        let idx = usize::from(lookup_idx);
        if idx >= count {
            return None;
        }
        let rel_off = usize::from(read_u16(self.data, self.lookup_list_off + 2 + idx * 2)?);
        let lookup_off = self.lookup_list_off.checked_add(rel_off)?;
        let ltype = read_u16(self.data, lookup_off)?;
        let lflag = read_u16(self.data, lookup_off + 2)?;
        let sub_count = usize::from(read_u16(self.data, lookup_off + 4)?);
        let mut subs = Vec::with_capacity(sub_count);
        for s in 0..sub_count {
            let s_rel = usize::from(read_u16(self.data, lookup_off + 6 + s * 2)?);
            if let Some(abs_off) = lookup_off.checked_add(s_rel)
                && abs_off < self.data.len()
            {
                subs.push(abs_off);
            }
        }
        let mfs = if (lflag & LOOKUP_FLAG_USE_MARK_FILTERING_SET) != 0 {
            read_u16(self.data, lookup_off + 6 + sub_count * 2)
        } else {
            None
        };
        Some((ltype, lflag, mfs, subs))
    }

    fn resolve_extension(&self, ltype: u16, sub_off: usize) -> Option<(u16, usize)> {
        if ltype != 9 {
            return Some((ltype, sub_off));
        }
        let sub = self.data.get(sub_off..)?;
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let ext_type = read_u16(sub, 2)?;
        let ext_rel = read_u32(sub, 4)? as usize;
        if ext_type == 9 {
            return None;
        }
        let abs_off = sub_off.checked_add(ext_rel)?;
        (abs_off < self.data.len()).then_some((ext_type, abs_off))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_single_lookup(
        &self,
        lookup_idx: u16,
        items: &mut [ComplexGlyphItem],
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) {
        if depth > MAX_GPOS_RECURSION || items.is_empty() {
            return;
        }
        let Some((ltype, lflag, mfs, subtables)) = self.get_lookup(lookup_idx) else {
            return;
        };

        let mut i = 0usize;
        while i < items.len() {
            if gdef.should_ignore(items[i].gid, lflag, mfs) {
                i += 1;
                continue;
            }
            let mut matched = false;
            for &sub_off in &subtables {
                let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                    continue;
                };
                if let Some(advance) = self.apply_subtable_at(
                    eff_type, eff_off, lflag, mfs, items, i, gdef, direction, ctx, depth, stats,
                ) {
                    i += advance.max(1);
                    matched = true;
                    break;
                }
            }
            if !matched {
                i += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_lookup_at_index(
        &self,
        lookup_idx: u16,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) {
        if depth > MAX_GPOS_RECURSION || idx >= items.len() {
            return;
        }
        let Some((ltype, lflag, mfs, subtables)) = self.get_lookup(lookup_idx) else {
            return;
        };
        if gdef.should_ignore(items[idx].gid, lflag, mfs) {
            return;
        }
        for &sub_off in &subtables {
            let Some((eff_type, eff_off)) = self.resolve_extension(ltype, sub_off) else {
                continue;
            };
            if self
                .apply_subtable_at(
                    eff_type, eff_off, lflag, mfs, items, idx, gdef, direction, ctx, depth, stats,
                )
                .is_some()
            {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_subtable_at(
        &self,
        ltype: u16,
        sub_off: usize,
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        let sub = self.data.get(sub_off..)?;
        match ltype {
            1 => self.apply_single_pos(sub, items, idx, ctx, stats),
            2 => self.apply_pair_pos(sub, lflag, mfs, items, idx, gdef, ctx, stats),
            3 => self.apply_cursive_pos(sub, lflag, mfs, items, idx, gdef, direction, ctx, stats),
            4 => self.apply_mark_to_base(sub, items, idx, gdef, ctx, stats),
            5 => self.apply_mark_to_ligature(sub, items, idx, gdef, ctx, stats),
            6 => self.apply_mark_to_mark(sub, lflag, mfs, items, idx, gdef, ctx, stats),
            7 => self.apply_context_pos(
                sub, lflag, mfs, items, idx, gdef, direction, ctx, depth, stats,
            ),
            8 => self.apply_chaining_context_pos(
                sub, lflag, mfs, items, idx, gdef, direction, ctx, depth, stats,
            ),
            _ => None,
        }
    }

    // ------------------------------------------------------------------------
    // LookupType 1: SinglePos (Format 1 & Format 2)
    // ------------------------------------------------------------------------

    fn apply_single_pos(
        &self,
        sub: &[u8],
        items: &mut [ComplexGlyphItem],
        idx: usize,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        let fmt = read_u16(sub, 0)?;
        let cov_off = usize::from(read_u16(sub, 2)?);
        let val_fmt = read_u16(sub, 4)?;
        let cov_idx = Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;

        let vr = match fmt {
            1 => ResolvedValueRecord::parse_and_resolve(sub, 6, val_fmt, ctx)?,
            2 => {
                let count = read_u16(sub, 6)?;
                if cov_idx >= count {
                    return None;
                }
                let rec_size = ResolvedValueRecord::byte_size(val_fmt);
                let rec_off = 8usize.checked_add(usize::from(cov_idx).checked_mul(rec_size)?)?;
                ResolvedValueRecord::parse_and_resolve(sub, rec_off, val_fmt, ctx)?
            }
            _ => return None,
        };
        vr.apply_to(&mut items[idx]);
        stats.single_applied += 1;
        Some(1)
    }

    // ------------------------------------------------------------------------
    // LookupType 2: PairPos (Format 1 explicit pairs & Format 2 class kerning)
    // ------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn apply_pair_pos(
        &self,
        sub: &[u8],
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        let next_idx = find_next_non_ignored(items, idx + 1, lflag, mfs, gdef)?;
        let fmt = read_u16(sub, 0)?;
        let cov_off = usize::from(read_u16(sub, 2)?);
        let val_fmt1 = read_u16(sub, 4)?;
        let val_fmt2 = read_u16(sub, 6)?;
        let cov_idx = Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;
        let sz1 = ResolvedValueRecord::byte_size(val_fmt1);
        let sz2 = ResolvedValueRecord::byte_size(val_fmt2);

        match fmt {
            1 => {
                let pair_set_count = read_u16(sub, 8)?;
                if cov_idx >= pair_set_count {
                    return None;
                }
                let ps_off = usize::from(read_u16(sub, 10 + usize::from(cov_idx) * 2)?);
                let ps = sub.get(ps_off..)?;
                let pvr_count = usize::from(read_u16(ps, 0)?);
                let rec_stride = 2 + sz1 + sz2;
                let second_gid = items[next_idx].gid;

                // Binary search sorted PairValueRecords by secondGlyph
                let mut lo = 0usize;
                let mut hi = pvr_count;
                while lo < hi {
                    let mid = lo + (hi - lo) / 2;
                    let rec_off = 2 + mid * rec_stride;
                    let g2 = read_u16(ps, rec_off)?;
                    if second_gid < g2 {
                        hi = mid;
                    } else if second_gid > g2 {
                        lo = mid + 1;
                    } else {
                        let v1 = ResolvedValueRecord::parse_and_resolve(
                            sub,
                            ps_off + rec_off + 2,
                            val_fmt1,
                            ctx,
                        )?;
                        let v2 = ResolvedValueRecord::parse_and_resolve(
                            sub,
                            ps_off + rec_off + 2 + sz1,
                            val_fmt2,
                            ctx,
                        )?;
                        v1.apply_to(&mut items[idx]);
                        v2.apply_to(&mut items[next_idx]);
                        stats.pair_applied += 1;
                        return Some(if v2.is_non_zero() {
                            next_idx - idx + 1
                        } else {
                            1
                        });
                    }
                }
                None
            }
            2 => {
                let cdef1_off = usize::from(read_u16(sub, 8)?);
                let cdef2_off = usize::from(read_u16(sub, 10)?);
                let c1_count = usize::from(read_u16(sub, 12)?);
                let c2_count = usize::from(read_u16(sub, 14)?);
                let c1 = usize::from(ClassDef::parse(sub.get(cdef1_off..)?)?.get(items[idx].gid));
                let c2 =
                    usize::from(ClassDef::parse(sub.get(cdef2_off..)?)?.get(items[next_idx].gid));
                if c1 >= c1_count || c2 >= c2_count {
                    return None;
                }
                let pair_stride = sz1 + sz2;
                let rec_off = 16usize.checked_add(
                    c1.checked_mul(c2_count)?
                        .checked_add(c2)?
                        .checked_mul(pair_stride)?,
                )?;
                let v1 = ResolvedValueRecord::parse_and_resolve(sub, rec_off, val_fmt1, ctx)?;
                let v2 = ResolvedValueRecord::parse_and_resolve(sub, rec_off + sz1, val_fmt2, ctx)?;
                if !v1.is_non_zero() && !v2.is_non_zero() {
                    return None;
                }
                v1.apply_to(&mut items[idx]);
                v2.apply_to(&mut items[next_idx]);
                stats.pair_applied += 1;
                Some(if v2.is_non_zero() {
                    next_idx - idx + 1
                } else {
                    1
                })
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------------------
    // LookupType 3: CursivePos (Format 1) with LTR & RTL Chain Propagation
    // ------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn apply_cursive_pos(
        &self,
        sub: &[u8],
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let cov_off = usize::from(read_u16(sub, 2)?);
        let entry_exit_count = read_u16(sub, 4)?;
        let cov = Coverage::parse(sub.get(cov_off..)?)?;

        let cov1 = cov.get(items[idx].gid)?;
        if cov1 >= entry_exit_count {
            return None;
        }
        let exit1_off = usize::from(read_u16(sub, 6 + usize::from(cov1) * 4 + 2)?);
        if exit1_off == 0 {
            return None;
        }
        let exit1 = AnchorTable::parse(sub, exit1_off)?.resolve(ctx);

        let next_idx = find_next_non_ignored(items, idx + 1, lflag, mfs, gdef)?;
        let cov2 = cov.get(items[next_idx].gid)?;
        if cov2 >= entry_exit_count {
            return None;
        }
        let entry2_off = usize::from(read_u16(sub, 6 + usize::from(cov2) * 4)?);
        if entry2_off == 0 {
            return None;
        }
        let entry2 = AnchorTable::parse(sub, entry2_off)?.resolve(ctx);

        let is_rtl = (lflag & LOOKUP_FLAG_RIGHT_TO_LEFT) != 0 || direction == Direction::Rtl;
        let delta_idx = next_idx - idx;
        let chain_delta = i16::try_from(delta_idx).ok()?;

        if !is_rtl {
            // LTR Cursive: glyph `idx` exits to glyph `next_idx`'s entry.
            // `next_idx` attaches to parent `idx` (negative attach_chain).
            items[idx].x_advance = exit1.0 + items[idx].x_offset;
            items[next_idx].x_offset -= entry2.0;
            items[next_idx].x_advance -= entry2.0;
            items[next_idx].y_offset = exit1.1 - entry2.1;
            items[next_idx].attach_type = AttachType::Cursive;
            items[next_idx].attach_chain = -chain_delta;
        } else {
            // RTL Cursive: visually `next_idx` sits to the left of `idx`.
            // `idx` attaches to parent `next_idx` (positive attach_chain) so that when
            // reversed for visual LTR rendering, `idx`'s exit anchor aligns exactly to
            // `next_idx`'s entry anchor across arbitrarily long Nastaliq/Arabic chains!
            items[idx].x_offset -= exit1.0;
            items[idx].x_advance -= exit1.0;
            items[next_idx].x_advance = entry2.0 + items[next_idx].x_offset;
            items[idx].y_offset = entry2.1 - exit1.1;
            items[idx].attach_type = AttachType::Cursive;
            items[idx].attach_chain = chain_delta;
        }

        stats.cursive_applied += 1;
        // Advance by 1 (not next_idx) so glyph `next_idx` can chain its own exit to `next_idx + 1`!
        Some(1)
    }

    // ------------------------------------------------------------------------
    // LookupType 4: MarkToBase (Format 1)
    // ------------------------------------------------------------------------

    fn apply_mark_to_base(
        &self,
        sub: &[u8],
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let mark_cov_off = usize::from(read_u16(sub, 2)?);
        let base_cov_off = usize::from(read_u16(sub, 4)?);
        let class_count = usize::from(read_u16(sub, 6)?);
        let mark_arr_off = usize::from(read_u16(sub, 8)?);
        let base_arr_off = usize::from(read_u16(sub, 10)?);

        let mark_idx = Coverage::parse(sub.get(mark_cov_off..)?)?.get(items[idx].gid)?;
        let (mark_class, mark_anchor) = parse_mark_record(sub, mark_arr_off, mark_idx, ctx)?;
        if usize::from(mark_class) >= class_count {
            return None;
        }

        // Scan backwards for preceding base glyph (skipping intervening marks)
        let base_pos = find_prev_base_glyph(items, idx, gdef)?;
        let base_cov_idx = Coverage::parse(sub.get(base_cov_off..)?)?.get(items[base_pos].gid)?;

        let base_arr = sub.get(base_arr_off..)?;
        let base_count = read_u16(base_arr, 0)?;
        if base_cov_idx >= base_count {
            return None;
        }
        let anchor_cell_off = 2usize.checked_add(
            usize::from(base_cov_idx)
                .checked_mul(class_count)?
                .checked_add(usize::from(mark_class))?
                .checked_mul(2)?,
        )?;
        let base_anchor_rel = usize::from(read_u16(base_arr, anchor_cell_off)?);
        let base_anchor = AnchorTable::parse(base_arr, base_anchor_rel)?.resolve(ctx);

        let chain_delta = i16::try_from(idx - base_pos).ok()?;
        items[idx].x_offset = base_anchor.0 - mark_anchor.0;
        items[idx].y_offset = base_anchor.1 - mark_anchor.1;
        items[idx].attach_type = AttachType::Mark;
        items[idx].attach_chain = -chain_delta;
        items[idx].flags |= GLYPH_FLAG_IS_MARK;

        stats.mark_to_base_applied += 1;
        Some(1)
    }

    // ------------------------------------------------------------------------
    // LookupType 5: MarkToLigature (Format 1, Component-Indexed)
    // ------------------------------------------------------------------------

    fn apply_mark_to_ligature(
        &self,
        sub: &[u8],
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let mark_cov_off = usize::from(read_u16(sub, 2)?);
        let lig_cov_off = usize::from(read_u16(sub, 4)?);
        let class_count = usize::from(read_u16(sub, 6)?);
        let mark_arr_off = usize::from(read_u16(sub, 8)?);
        let lig_arr_off = usize::from(read_u16(sub, 10)?);

        let mark_idx = Coverage::parse(sub.get(mark_cov_off..)?)?.get(items[idx].gid)?;
        let (mark_class, mark_anchor) = parse_mark_record(sub, mark_arr_off, mark_idx, ctx)?;
        if usize::from(mark_class) >= class_count {
            return None;
        }

        let lig_pos = find_prev_ligature_glyph(items, idx, gdef)?;
        let lig_cov_idx = Coverage::parse(sub.get(lig_cov_off..)?)?.get(items[lig_pos].gid)?;

        let lig_arr = sub.get(lig_arr_off..)?;
        let lig_count = read_u16(lig_arr, 0)?;
        if lig_cov_idx >= lig_count {
            return None;
        }
        let lig_attach_rel = usize::from(read_u16(lig_arr, 2 + usize::from(lig_cov_idx) * 2)?);
        let lig_attach = lig_arr.get(lig_attach_rel..)?;
        let comp_count = usize::from(read_u16(lig_attach, 0)?);
        if comp_count == 0 {
            return None;
        }

        // OpenType component index selection:
        // If the mark shares a non-zero `lig_id` with the ligature, attach to `mark.lig_comp`;
        // otherwise attach to the final component (`comp_count - 1`).
        let comp_idx = if items[idx].lig_id != 0 && items[idx].lig_id == items[lig_pos].lig_id {
            usize::from(items[idx].lig_comp).min(comp_count - 1)
        } else {
            comp_count - 1
        };

        let anchor_cell_off = 2usize.checked_add(
            comp_idx
                .checked_mul(class_count)?
                .checked_add(usize::from(mark_class))?
                .checked_mul(2)?,
        )?;
        let lig_anchor_rel = usize::from(read_u16(lig_attach, anchor_cell_off)?);
        let lig_anchor = AnchorTable::parse(lig_attach, lig_anchor_rel)?.resolve(ctx);

        let chain_delta = i16::try_from(idx - lig_pos).ok()?;
        items[idx].x_offset = lig_anchor.0 - mark_anchor.0;
        items[idx].y_offset = lig_anchor.1 - mark_anchor.1;
        items[idx].attach_type = AttachType::Mark;
        items[idx].attach_chain = -chain_delta;
        items[idx].flags |= GLYPH_FLAG_IS_MARK;

        stats.mark_to_ligature_applied += 1;
        Some(1)
    }

    // ------------------------------------------------------------------------
    // LookupType 6: MarkToMark (Format 1, Recursive Stacking Chains)
    // ------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn apply_mark_to_mark(
        &self,
        sub: &[u8],
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        ctx: &AnchorEvalContext<'_>,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        if read_u16(sub, 0)? != 1 {
            return None;
        }
        let mark1_cov_off = usize::from(read_u16(sub, 2)?);
        let mark2_cov_off = usize::from(read_u16(sub, 4)?);
        let class_count = usize::from(read_u16(sub, 6)?);
        let mark1_arr_off = usize::from(read_u16(sub, 8)?);
        let mark2_arr_off = usize::from(read_u16(sub, 10)?);

        let mark1_idx = Coverage::parse(sub.get(mark1_cov_off..)?)?.get(items[idx].gid)?;
        let (mark_class, mark1_anchor) = parse_mark_record(sub, mark1_arr_off, mark1_idx, ctx)?;
        if usize::from(mark_class) >= class_count {
            return None;
        }

        // Find immediately preceding non-ignored glyph per this lookup's `LookupFlag`
        let mark2_pos = find_prev_non_ignored(items, idx, lflag, mfs, gdef)?;
        // Must be a mark glyph (via GDEF class or GLYPH_FLAG_IS_MARK)
        let is_m2_mark = gdef.glyph_class(items[mark2_pos].gid) == GlyphClass::Mark
            || (items[mark2_pos].flags & GLYPH_FLAG_IS_MARK) != 0;
        if !is_m2_mark {
            return None;
        }
        // Ligature component guard: marks from different ligature components must not stack
        if items[idx].lig_id != 0
            && items[idx].lig_id == items[mark2_pos].lig_id
            && items[idx].lig_comp != items[mark2_pos].lig_comp
        {
            return None;
        }

        let mark2_cov_idx =
            Coverage::parse(sub.get(mark2_cov_off..)?)?.get(items[mark2_pos].gid)?;
        let mark2_arr = sub.get(mark2_arr_off..)?;
        let mark2_count = read_u16(mark2_arr, 0)?;
        if mark2_cov_idx >= mark2_count {
            return None;
        }
        let anchor_cell_off = 2usize.checked_add(
            usize::from(mark2_cov_idx)
                .checked_mul(class_count)?
                .checked_add(usize::from(mark_class))?
                .checked_mul(2)?,
        )?;
        let mark2_anchor_rel = usize::from(read_u16(mark2_arr, anchor_cell_off)?);
        let mark2_anchor = AnchorTable::parse(mark2_arr, mark2_anchor_rel)?.resolve(ctx);

        let chain_delta = i16::try_from(idx - mark2_pos).ok()?;
        items[idx].x_offset = mark2_anchor.0 - mark1_anchor.0;
        items[idx].y_offset = mark2_anchor.1 - mark1_anchor.1;
        items[idx].attach_type = AttachType::Mark;
        items[idx].attach_chain = -chain_delta;
        items[idx].flags |= GLYPH_FLAG_IS_MARK;

        stats.mark_to_mark_applied += 1;
        Some(1)
    }

    // ------------------------------------------------------------------------
    // LookupType 7: ContextPos (Formats 1, 2, 3)
    // ------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn apply_context_pos(
        &self,
        sub: &[u8],
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        let fmt = read_u16(sub, 0)?;
        match fmt {
            1 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let set_count = read_u16(sub, 4)?;
                let cov_idx = Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;
                if cov_idx >= set_count {
                    return None;
                }
                let rs_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
                let rs = sub.get(rs_off..)?;
                let rule_count = usize::from(read_u16(rs, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rs, 2 + r * 2)?);
                    let rule = rs.get(r_off..)?;
                    let glyph_count = usize::from(read_u16(rule, 0)?);
                    let seq_count = usize::from(read_u16(rule, 2)?);
                    if glyph_count == 0 {
                        continue;
                    }
                    let mut input_gids = Vec::with_capacity(glyph_count - 1);
                    for g in 0..(glyph_count - 1) {
                        input_gids.push(read_u16(rule, 4 + g * 2)?);
                    }
                    if let Some(matched) =
                        match_forward_gids(items, idx, &input_gids, lflag, mfs, gdef)
                    {
                        let seq_off = 4 + (glyph_count - 1) * 2;
                        self.exec_seq_lookups(
                            rule, seq_off, seq_count, &matched, items, gdef, direction, ctx, depth,
                            stats,
                        );
                        stats.context_applied += 1;
                        return Some(1);
                    }
                }
                None
            }
            2 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let cdef_off = usize::from(read_u16(sub, 4)?);
                let cset_count = read_u16(sub, 6)?;
                Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;
                let cdef = ClassDef::parse(sub.get(cdef_off..)?)?;
                let first_cls = cdef.get(items[idx].gid);
                if first_cls >= cset_count {
                    return None;
                }
                let cs_off = usize::from(read_u16(sub, 8 + usize::from(first_cls) * 2)?);
                if cs_off == 0 {
                    return None;
                }
                let cs = sub.get(cs_off..)?;
                let rule_count = usize::from(read_u16(cs, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(cs, 2 + r * 2)?);
                    let rule = cs.get(r_off..)?;
                    let glyph_count = usize::from(read_u16(rule, 0)?);
                    let seq_count = usize::from(read_u16(rule, 2)?);
                    if glyph_count == 0 {
                        continue;
                    }
                    let mut input_classes = Vec::with_capacity(glyph_count - 1);
                    for g in 0..(glyph_count - 1) {
                        input_classes.push(read_u16(rule, 4 + g * 2)?);
                    }
                    if let Some(matched) =
                        match_forward_classes(items, idx, &input_classes, cdef, lflag, mfs, gdef)
                    {
                        let seq_off = 4 + (glyph_count - 1) * 2;
                        self.exec_seq_lookups(
                            rule, seq_off, seq_count, &matched, items, gdef, direction, ctx, depth,
                            stats,
                        );
                        stats.context_applied += 1;
                        return Some(1);
                    }
                }
                None
            }
            3 => {
                let glyph_count = usize::from(read_u16(sub, 2)?);
                let seq_count = usize::from(read_u16(sub, 4)?);
                if glyph_count == 0 {
                    return None;
                }
                let mut covs = Vec::with_capacity(glyph_count);
                for g in 0..glyph_count {
                    let c_off = usize::from(read_u16(sub, 6 + g * 2)?);
                    covs.push(Coverage::parse(sub.get(c_off..)?)?);
                }
                let matched = match_forward_coverages(items, idx, &covs, lflag, mfs, gdef)?;
                let seq_off = 6 + glyph_count * 2;
                self.exec_seq_lookups(
                    sub, seq_off, seq_count, &matched, items, gdef, direction, ctx, depth, stats,
                );
                stats.context_applied += 1;
                Some(1)
            }
            _ => None,
        }
    }

    // ------------------------------------------------------------------------
    // LookupType 8: ChainingContextPos (Formats 1, 2, 3)
    // ------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn apply_chaining_context_pos(
        &self,
        sub: &[u8],
        lflag: u16,
        mfs: Option<u16>,
        items: &mut [ComplexGlyphItem],
        idx: usize,
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) -> Option<usize> {
        let fmt = read_u16(sub, 0)?;
        match fmt {
            1 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let set_count = read_u16(sub, 4)?;
                let cov_idx = Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;
                if cov_idx >= set_count {
                    return None;
                }
                let rs_off = usize::from(read_u16(sub, 6 + usize::from(cov_idx) * 2)?);
                let rs = sub.get(rs_off..)?;
                let rule_count = usize::from(read_u16(rs, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(rs, 2 + r * 2)?);
                    let rule = rs.get(r_off..)?;
                    let mut p = 0usize;
                    let bt_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    let mut bt_gids = Vec::with_capacity(bt_count);
                    for _ in 0..bt_count {
                        bt_gids.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let in_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    if in_count == 0 {
                        continue;
                    }
                    let mut in_gids = Vec::with_capacity(in_count - 1);
                    for _ in 0..(in_count - 1) {
                        in_gids.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let la_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    let mut la_gids = Vec::with_capacity(la_count);
                    for _ in 0..la_count {
                        la_gids.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let seq_count = usize::from(read_u16(rule, p)?);
                    p += 2;

                    if !match_backtrack_gids(items, idx, &bt_gids, lflag, mfs, gdef) {
                        continue;
                    }
                    let Some(matched) = match_forward_gids(items, idx, &in_gids, lflag, mfs, gdef)
                    else {
                        continue;
                    };
                    let last_in = *matched.last()?;
                    if !match_lookahead_gids(items, last_in, &la_gids, lflag, mfs, gdef) {
                        continue;
                    }
                    self.exec_seq_lookups(
                        rule, p, seq_count, &matched, items, gdef, direction, ctx, depth, stats,
                    );
                    stats.context_applied += 1;
                    return Some(1);
                }
                None
            }
            2 => {
                let cov_off = usize::from(read_u16(sub, 2)?);
                let bt_cd_off = usize::from(read_u16(sub, 4)?);
                let in_cd_off = usize::from(read_u16(sub, 6)?);
                let la_cd_off = usize::from(read_u16(sub, 8)?);
                let cset_count = read_u16(sub, 10)?;
                Coverage::parse(sub.get(cov_off..)?)?.get(items[idx].gid)?;
                let bt_cd = (bt_cd_off != 0)
                    .then(|| sub.get(bt_cd_off..).and_then(ClassDef::parse))
                    .flatten();
                let in_cd = ClassDef::parse(sub.get(in_cd_off..)?)?;
                let la_cd = (la_cd_off != 0)
                    .then(|| sub.get(la_cd_off..).and_then(ClassDef::parse))
                    .flatten();

                let first_cls = in_cd.get(items[idx].gid);
                if first_cls >= cset_count {
                    return None;
                }
                let cs_off = usize::from(read_u16(sub, 12 + usize::from(first_cls) * 2)?);
                if cs_off == 0 {
                    return None;
                }
                let cs = sub.get(cs_off..)?;
                let rule_count = usize::from(read_u16(cs, 0)?);
                for r in 0..rule_count {
                    let r_off = usize::from(read_u16(cs, 2 + r * 2)?);
                    let rule = cs.get(r_off..)?;
                    let mut p = 0usize;
                    let bt_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    let mut bt_cls = Vec::with_capacity(bt_count);
                    for _ in 0..bt_count {
                        bt_cls.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let in_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    if in_count == 0 {
                        continue;
                    }
                    let mut in_cls = Vec::with_capacity(in_count - 1);
                    for _ in 0..(in_count - 1) {
                        in_cls.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let la_count = usize::from(read_u16(rule, p)?);
                    p += 2;
                    let mut la_cls = Vec::with_capacity(la_count);
                    for _ in 0..la_count {
                        la_cls.push(read_u16(rule, p)?);
                        p += 2;
                    }
                    let seq_count = usize::from(read_u16(rule, p)?);
                    p += 2;

                    if bt_count > 0 {
                        let Some(cd) = bt_cd else { continue };
                        if !match_backtrack_classes(items, idx, &bt_cls, cd, lflag, mfs, gdef) {
                            continue;
                        }
                    }
                    let Some(matched) =
                        match_forward_classes(items, idx, &in_cls, in_cd, lflag, mfs, gdef)
                    else {
                        continue;
                    };
                    let last_in = *matched.last()?;
                    if la_count > 0 {
                        let Some(cd) = la_cd else { continue };
                        if !match_lookahead_classes(items, last_in, &la_cls, cd, lflag, mfs, gdef) {
                            continue;
                        }
                    }
                    self.exec_seq_lookups(
                        rule, p, seq_count, &matched, items, gdef, direction, ctx, depth, stats,
                    );
                    stats.context_applied += 1;
                    return Some(1);
                }
                None
            }
            3 => {
                let mut p = 2usize;
                let bt_count = usize::from(read_u16(sub, p)?);
                p += 2;
                let mut bt_covs = Vec::with_capacity(bt_count);
                for _ in 0..bt_count {
                    let off = usize::from(read_u16(sub, p)?);
                    p += 2;
                    bt_covs.push(Coverage::parse(sub.get(off..)?)?);
                }
                let in_count = usize::from(read_u16(sub, p)?);
                p += 2;
                if in_count == 0 {
                    return None;
                }
                let mut in_covs = Vec::with_capacity(in_count);
                for _ in 0..in_count {
                    let off = usize::from(read_u16(sub, p)?);
                    p += 2;
                    in_covs.push(Coverage::parse(sub.get(off..)?)?);
                }
                let la_count = usize::from(read_u16(sub, p)?);
                p += 2;
                let mut la_covs = Vec::with_capacity(la_count);
                for _ in 0..la_count {
                    let off = usize::from(read_u16(sub, p)?);
                    p += 2;
                    la_covs.push(Coverage::parse(sub.get(off..)?)?);
                }
                let seq_count = usize::from(read_u16(sub, p)?);
                p += 2;

                if !match_backtrack_coverages(items, idx, &bt_covs, lflag, mfs, gdef) {
                    return None;
                }
                let matched = match_forward_coverages(items, idx, &in_covs, lflag, mfs, gdef)?;
                let last_in = *matched.last()?;
                if !match_lookahead_coverages(items, last_in, &la_covs, lflag, mfs, gdef) {
                    return None;
                }
                self.exec_seq_lookups(
                    sub, p, seq_count, &matched, items, gdef, direction, ctx, depth, stats,
                );
                stats.context_applied += 1;
                Some(1)
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_seq_lookups(
        &self,
        table: &[u8],
        seq_off: usize,
        seq_count: usize,
        matched_indices: &[usize],
        items: &mut [ComplexGlyphItem],
        gdef: &GdefContext<'_>,
        direction: Direction,
        ctx: &AnchorEvalContext<'_>,
        depth: usize,
        stats: &mut GposAnchorStats,
    ) {
        for s in 0..seq_count {
            let Some(seq_idx) = read_u16(table, seq_off + s * 4).map(usize::from) else {
                break;
            };
            let Some(nested_lookup) = read_u16(table, seq_off + s * 4 + 2) else {
                break;
            };
            if let Some(&target_idx) = matched_indices.get(seq_idx) {
                self.apply_lookup_at_index(
                    nested_lookup,
                    items,
                    target_idx,
                    gdef,
                    direction,
                    ctx,
                    depth + 1,
                    stats,
                );
            }
        }
    }
}

// ============================================================================
// 7. Attachment Chain Propagation (Recursive Mark & Cursive Stacking)
// ============================================================================

/// Resolve all cursive (`LookupType 3`) and mark (`LookupTypes 4, 5, 6`) attachment chains
/// in `items` into final renderable `(x_offset, y_offset)` coordinates.
///
/// Uses cycle-safe memoized topological traversal so arbitrarily deep chains
/// (`Mark3 -> Mark2 -> Mark1 -> Base` or `Glyph_n -> ... -> Glyph_0`) accumulate offsets
/// accurately in both LTR and RTL runs. Returns the number of glyphs resolved.
pub fn propagate_attachment_chains(items: &mut [ComplexGlyphItem], direction: Direction) -> usize {
    let n = items.len();
    if n == 0 {
        return 0;
    }

    // State per glyph: 0 = unvisited, 1 = visiting (cycle guard), 2 = resolved
    let mut state = vec![0u8; n];
    let mut resolved_count = 0usize;

    for i in 0..n {
        if items[i].attach_type != AttachType::None && state[i] == 0 {
            resolved_count += resolve_chain_node(items, i, direction, &mut state);
        }
    }

    resolved_count
}

fn resolve_chain_node(
    items: &mut [ComplexGlyphItem],
    idx: usize,
    direction: Direction,
    state: &mut [u8],
) -> usize {
    if state[idx] != 0 {
        return 0;
    }
    let attach_type = items[idx].attach_type;
    let chain = items[idx].attach_chain;
    if attach_type == AttachType::None || chain == 0 {
        state[idx] = 2;
        return 0;
    }

    let parent_isize = idx as isize + isize::from(chain);
    if parent_isize < 0 || parent_isize >= items.len() as isize {
        state[idx] = 2;
        return 0;
    }
    let parent = parent_isize as usize;
    if parent == idx {
        state[idx] = 2;
        return 0;
    }

    state[idx] = 1; // mark visiting for cycle safety
    let mut resolved = 0usize;
    if state[parent] == 0 {
        resolved += resolve_chain_node(items, parent, direction, state);
    }

    let parent_x_off = items[parent].x_offset;
    let parent_y_off = items[parent].y_offset;

    match attach_type {
        AttachType::Cursive => {
            // Propagate cumulative vertical shift along the cursive chain.
            items[idx].y_offset += parent_y_off;
        }
        AttachType::Mark => {
            items[idx].x_offset += parent_x_off;
            items[idx].y_offset += parent_y_off;

            // Compensate for intervening pen advances between parent and mark so the mark's
            // final `(x_offset, y_offset)` is relative to its own visual pen origin.
            let mut dx = 0i32;
            let mut dy = 0i32;
            if direction == Direction::Ltr {
                if parent < idx {
                    for g in &items[parent..idx] {
                        dx -= g.x_advance;
                        dy -= g.y_advance;
                    }
                } else {
                    for g in &items[idx..parent] {
                        dx += g.x_advance;
                        dy += g.y_advance;
                    }
                }
            } else {
                // RTL visual emission reverses the slice, so a logical child at `idx > parent`
                // is drawn visually BEFORE `parent` by `sum(adv[(parent+1)..=idx])`.
                if parent < idx {
                    for g in &items[(parent + 1)..=idx] {
                        dx += g.x_advance;
                        dy += g.y_advance;
                    }
                } else {
                    for g in &items[(idx + 1)..=parent] {
                        dx -= g.x_advance;
                        dy -= g.y_advance;
                    }
                }
            }
            items[idx].x_offset += dx;
            items[idx].y_offset += dy;
        }
        AttachType::None => {}
    }

    state[idx] = 2;
    resolved + 1
}

// ============================================================================
// 8. Internal OpenType Helper Functions (MarkArray & Context Matchers)
// ============================================================================

fn parse_mark_record(
    sub: &[u8],
    mark_arr_off: usize,
    mark_idx: u16,
    ctx: &AnchorEvalContext<'_>,
) -> Option<(u16, (i32, i32))> {
    let arr = sub.get(mark_arr_off..)?;
    let count = read_u16(arr, 0)?;
    if mark_idx >= count {
        return None;
    }
    let rec_off = 2 + usize::from(mark_idx) * 4;
    let mark_class = read_u16(arr, rec_off)?;
    let anchor_rel = usize::from(read_u16(arr, rec_off + 2)?);
    let anchor = AnchorTable::parse(arr, anchor_rel)?.resolve(ctx);
    Some((mark_class, anchor))
}

fn find_next_non_ignored(
    items: &[ComplexGlyphItem],
    start: usize,
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> Option<usize> {
    (start..items.len()).find(|&i| !gdef.should_ignore(items[i].gid, lflag, mfs))
}

fn find_prev_non_ignored(
    items: &[ComplexGlyphItem],
    before: usize,
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> Option<usize> {
    (0..before)
        .rev()
        .find(|&i| !gdef.should_ignore(items[i].gid, lflag, mfs))
}

fn find_prev_base_glyph(
    items: &[ComplexGlyphItem],
    mark_idx: usize,
    gdef: &GdefContext<'_>,
) -> Option<usize> {
    for i in (0..mark_idx).rev() {
        let cls = gdef.glyph_class(items[i].gid);
        let is_mark = cls == GlyphClass::Mark || (items[i].flags & GLYPH_FLAG_IS_MARK) != 0;
        if is_mark {
            continue;
        }
        if matches!(cls, GlyphClass::Base | GlyphClass::Unknown) {
            return Some(i);
        }
        // Encountered a Ligature or Component barrier
        return None;
    }
    None
}

fn find_prev_ligature_glyph(
    items: &[ComplexGlyphItem],
    mark_idx: usize,
    gdef: &GdefContext<'_>,
) -> Option<usize> {
    for i in (0..mark_idx).rev() {
        let cls = gdef.glyph_class(items[i].gid);
        let is_mark = cls == GlyphClass::Mark || (items[i].flags & GLYPH_FLAG_IS_MARK) != 0;
        if is_mark {
            continue;
        }
        if cls == GlyphClass::Ligature || (items[i].flags & GLYPH_FLAG_IS_LIGATURE) != 0 {
            return Some(i);
        }
        return None;
    }
    None
}

fn match_forward_gids(
    items: &[ComplexGlyphItem],
    start: usize,
    expected: &[u16],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> Option<Vec<usize>> {
    let mut matched = Vec::with_capacity(expected.len() + 1);
    matched.push(start);
    let mut pos = start + 1;
    for &want_gid in expected {
        let next = find_next_non_ignored(items, pos, lflag, mfs, gdef)?;
        if items[next].gid != want_gid {
            return None;
        }
        matched.push(next);
        pos = next + 1;
    }
    Some(matched)
}

fn match_forward_classes(
    items: &[ComplexGlyphItem],
    start: usize,
    expected: &[u16],
    cdef: ClassDef<'_>,
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> Option<Vec<usize>> {
    let mut matched = Vec::with_capacity(expected.len() + 1);
    matched.push(start);
    let mut pos = start + 1;
    for &want_cls in expected {
        let next = find_next_non_ignored(items, pos, lflag, mfs, gdef)?;
        if cdef.get(items[next].gid) != want_cls {
            return None;
        }
        matched.push(next);
        pos = next + 1;
    }
    Some(matched)
}

fn match_forward_coverages(
    items: &[ComplexGlyphItem],
    start: usize,
    covs: &[Coverage<'_>],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> Option<Vec<usize>> {
    if covs.is_empty() || covs[0].get(items[start].gid).is_none() {
        return None;
    }
    let mut matched = Vec::with_capacity(covs.len());
    matched.push(start);
    let mut pos = start + 1;
    for cov in &covs[1..] {
        let next = find_next_non_ignored(items, pos, lflag, mfs, gdef)?;
        cov.get(items[next].gid)?;
        matched.push(next);
        pos = next + 1;
    }
    Some(matched)
}

fn match_backtrack_gids(
    items: &[ComplexGlyphItem],
    start: usize,
    expected: &[u16],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = start;
    for &want_gid in expected {
        let Some(prev) = find_prev_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if items[prev].gid != want_gid {
            return false;
        }
        pos = prev;
    }
    true
}

fn match_backtrack_classes(
    items: &[ComplexGlyphItem],
    start: usize,
    expected: &[u16],
    cdef: ClassDef<'_>,
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = start;
    for &want_cls in expected {
        let Some(prev) = find_prev_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if cdef.get(items[prev].gid) != want_cls {
            return false;
        }
        pos = prev;
    }
    true
}

fn match_backtrack_coverages(
    items: &[ComplexGlyphItem],
    start: usize,
    covs: &[Coverage<'_>],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = start;
    for cov in covs {
        let Some(prev) = find_prev_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if cov.get(items[prev].gid).is_none() {
            return false;
        }
        pos = prev;
    }
    true
}

fn match_lookahead_gids(
    items: &[ComplexGlyphItem],
    last_in: usize,
    expected: &[u16],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = last_in + 1;
    for &want_gid in expected {
        let Some(next) = find_next_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if items[next].gid != want_gid {
            return false;
        }
        pos = next + 1;
    }
    true
}

fn match_lookahead_classes(
    items: &[ComplexGlyphItem],
    last_in: usize,
    expected: &[u16],
    cdef: ClassDef<'_>,
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = last_in + 1;
    for &want_cls in expected {
        let Some(next) = find_next_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if cdef.get(items[next].gid) != want_cls {
            return false;
        }
        pos = next + 1;
    }
    true
}

fn match_lookahead_coverages(
    items: &[ComplexGlyphItem],
    last_in: usize,
    covs: &[Coverage<'_>],
    lflag: u16,
    mfs: Option<u16>,
    gdef: &GdefContext<'_>,
) -> bool {
    let mut pos = last_in + 1;
    for cov in covs {
        let Some(next) = find_next_non_ignored(items, pos, lflag, mfs, gdef) else {
            return false;
        };
        if cov.get(items[next].gid).is_none() {
            return false;
        }
        pos = next + 1;
    }
    true
}

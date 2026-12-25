//! Pure-Rust OpenType `MATH` table parser & Horizontal/Vertical Extensible Glyph Assembler.
//!
//! Implements the OpenType `MATH` v1.0 specification (zero `unsafe`, 100% `wasm32`-safe):
//! - **`MathConstants`**: All layout constants (`axisHeight`, `fractionRuleThickness`,
//!   `radicalVerticalGap`, `superscriptShiftUp`, `subscriptShiftDown`, etc.)
//! - **`MathGlyphInfo`**: Italics correction, top accent attachment, extended shape coverage,
//!   and staircase `MathKern` corner kerning lookup
//! - **`MathVariants`**: `minConnectorOverlap`, `VertGlyphCoverage`, `HorizGlyphCoverage`,
//!   `MathGlyphConstruction`, discrete `MathGlyphVariantRecord` selection, and multi-part
//!   `GlyphAssembly` (`start`, `extender×k`, `mid`, `extender×k`, `end`) stretching
//! - **Exact Connector-Overlap Solver**: Finds the minimal symmetric extender repeat count `k`
//!   meeting `target_span` and distributes excess span evenly across inter-part connector joints
//!   within `[minConnectorOverlap, min(prev.endConnector, next.startConnector)]`.

use super::gpos_anchors::{AnchorEvalContext, DeviceTable};
use super::{ComplexGlyphItem, FEAT_SSTY, read_i16, read_u16};
use crate::renderer::shaping::buffer::{
    GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_UNSAFE_TO_BREAK, ShapedGlyphBuffer,
};
use crate::renderer::shaping::gdef::Coverage;

/// OpenType `GlyphPartRecord` flag indicating an infinitely repeatable extender piece.
pub const MATH_PART_FLAG_EXTENDER: u16 = 0x0001;

/// Safety cap on extender repetitions to guard against pathological target spans.
const MAX_EXTENDER_REPEATS: usize = 512;

/// Orientation axis for OpenType `MATH` extensible glyph construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathAxis {
    /// Vertical growth: parentheses `()`, brackets `[]`, braces `{}`, radicals `√`, integrals `∫`.
    Vertical,
    /// Horizontal growth: overbraces `⏞`, underbraces `⏟`, wide hats/tildes, extensible arrows `⟶`.
    Horizontal,
}

/// Corner selector for OpenType `MathKernInfoRecord` staircase kerning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathKernCorner {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

/// OpenType `MathValueRecord`: signed design-unit metric plus optional `Device`/`VariationIndex`
/// table offset relative to its containing subtable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MathValueRecord {
    pub value: i16,
    pub device_offset: u16,
}

impl MathValueRecord {
    #[inline]
    fn parse(buf: &[u8], off: usize) -> Option<Self> {
        Some(Self {
            value: read_i16(buf, off)?,
            device_offset: read_u16(buf, off + 2)?,
        })
    }

    /// Resolve value with optional `Device`/`VariationIndex` delta relative to `parent_table`.
    pub fn resolve(
        self,
        parent_table: &[u8],
        ppem: u16,
        ctx: Option<&AnchorEvalContext<'_>>,
    ) -> i32 {
        let base = i32::from(self.value);
        if self.device_offset == 0 {
            return base;
        }
        let Some(dev) = DeviceTable::parse(parent_table, usize::from(self.device_offset)) else {
            return base;
        };
        let (var_store, coords) = match ctx {
            Some(c) => (c.var_store, c.variation_coords),
            None => (None, &[][..]),
        };
        base + dev.evaluate(ppem, var_store, coords)
    }
}

// ============================================================================
// 1. `MathConstants` Table
// ============================================================================

/// Parsed OpenType `MathConstants` metrics in font design units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MathConstants {
    pub script_percent_scale_down: i16,
    pub script_script_percent_scale_down: i16,
    pub delimited_sub_formula_min_height: u16,
    pub display_operator_min_height: u16,
    pub math_leading: i16,
    pub axis_height: i16,
    pub accent_base_height: i16,
    pub flattened_accent_base_height: i16,
    pub subscript_shift_down: i16,
    pub subscript_top_max: i16,
    pub subscript_baseline_drop_min: i16,
    pub superscript_shift_up: i16,
    pub superscript_shift_up_cramped: i16,
    pub superscript_bottom_min: i16,
    pub superscript_baseline_drop_max: i16,
    pub sub_superscript_gap_min: i16,
    pub superscript_bottom_max_with_subscript: i16,
    pub space_after_script: i16,
    pub upper_limit_gap_min: i16,
    pub upper_limit_baseline_rise_min: i16,
    pub lower_limit_gap_min: i16,
    pub lower_limit_baseline_drop_min: i16,
    pub stack_top_shift_up: i16,
    pub stack_top_display_style_shift_up: i16,
    pub stack_bottom_shift_down: i16,
    pub stack_bottom_display_style_shift_down: i16,
    pub stack_gap_min: i16,
    pub stack_display_style_gap_min: i16,
    pub stretch_stack_top_shift_up: i16,
    pub stretch_stack_bottom_shift_down: i16,
    pub stretch_stack_gap_above_min: i16,
    pub stretch_stack_gap_below_min: i16,
    pub fraction_numerator_shift_up: i16,
    pub fraction_numerator_display_style_shift_up: i16,
    pub fraction_denominator_shift_down: i16,
    pub fraction_denominator_display_style_shift_down: i16,
    pub fraction_numerator_gap_min: i16,
    pub fraction_num_display_style_gap_min: i16,
    pub fraction_rule_thickness: i16,
    pub fraction_denominator_gap_min: i16,
    pub fraction_denom_display_style_gap_min: i16,
    pub skewed_fraction_horizontal_gap: i16,
    pub skewed_fraction_vertical_gap: i16,
    pub overbar_vertical_gap: i16,
    pub overbar_rule_thickness: i16,
    pub overbar_extra_ascender: i16,
    pub underbar_vertical_gap: i16,
    pub underbar_rule_thickness: i16,
    pub underbar_extra_descender: i16,
    pub radical_vertical_gap: i16,
    pub radical_display_style_vertical_gap: i16,
    pub radical_rule_thickness: i16,
    pub radical_extra_ascender: i16,
    pub radical_kern_before_degree: i16,
    pub radical_kern_after_degree: i16,
    pub radical_degree_bottom_raise_percent: i16,
}

impl MathConstants {
    /// Parse a binary OpenType `MathConstants` subtable (214 bytes).
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 214 {
            return None;
        }
        let mvr = |idx: usize| -> Option<i16> { read_i16(data, 8 + idx * 4) };
        Some(Self {
            script_percent_scale_down: read_i16(data, 0)?,
            script_script_percent_scale_down: read_i16(data, 2)?,
            delimited_sub_formula_min_height: read_u16(data, 4)?,
            display_operator_min_height: read_u16(data, 6)?,
            math_leading: mvr(0)?,
            axis_height: mvr(1)?,
            accent_base_height: mvr(2)?,
            flattened_accent_base_height: mvr(3)?,
            subscript_shift_down: mvr(4)?,
            subscript_top_max: mvr(5)?,
            subscript_baseline_drop_min: mvr(6)?,
            superscript_shift_up: mvr(7)?,
            superscript_shift_up_cramped: mvr(8)?,
            superscript_bottom_min: mvr(9)?,
            superscript_baseline_drop_max: mvr(10)?,
            sub_superscript_gap_min: mvr(11)?,
            superscript_bottom_max_with_subscript: mvr(12)?,
            space_after_script: mvr(13)?,
            upper_limit_gap_min: mvr(14)?,
            upper_limit_baseline_rise_min: mvr(15)?,
            lower_limit_gap_min: mvr(16)?,
            lower_limit_baseline_drop_min: mvr(17)?,
            stack_top_shift_up: mvr(18)?,
            stack_top_display_style_shift_up: mvr(19)?,
            stack_bottom_shift_down: mvr(20)?,
            stack_bottom_display_style_shift_down: mvr(21)?,
            stack_gap_min: mvr(22)?,
            stack_display_style_gap_min: mvr(23)?,
            stretch_stack_top_shift_up: mvr(24)?,
            stretch_stack_bottom_shift_down: mvr(25)?,
            stretch_stack_gap_above_min: mvr(26)?,
            stretch_stack_gap_below_min: mvr(27)?,
            fraction_numerator_shift_up: mvr(28)?,
            fraction_numerator_display_style_shift_up: mvr(29)?,
            fraction_denominator_shift_down: mvr(30)?,
            fraction_denominator_display_style_shift_down: mvr(31)?,
            fraction_numerator_gap_min: mvr(32)?,
            fraction_num_display_style_gap_min: mvr(33)?,
            fraction_rule_thickness: mvr(34)?,
            fraction_denominator_gap_min: mvr(35)?,
            fraction_denom_display_style_gap_min: mvr(36)?,
            skewed_fraction_horizontal_gap: mvr(37)?,
            skewed_fraction_vertical_gap: mvr(38)?,
            overbar_vertical_gap: mvr(39)?,
            overbar_rule_thickness: mvr(40)?,
            overbar_extra_ascender: mvr(41)?,
            underbar_vertical_gap: mvr(42)?,
            underbar_rule_thickness: mvr(43)?,
            underbar_extra_descender: mvr(44)?,
            radical_vertical_gap: mvr(45)?,
            radical_display_style_vertical_gap: mvr(46)?,
            radical_rule_thickness: mvr(47)?,
            radical_extra_ascender: mvr(48)?,
            radical_kern_before_degree: mvr(49)?,
            radical_kern_after_degree: mvr(50)?,
            radical_degree_bottom_raise_percent: read_i16(data, 212)?,
        })
    }
}

// ============================================================================
// 2. `MathVariants`, `MathGlyphConstruction`, `GlyphAssembly`
// ============================================================================

/// Discrete pre-designed size variant of an extensible math glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MathGlyphVariantRecord {
    pub variant_glyph: u16,
    pub advance_measurement: u16,
}

/// Single structural or repeatable extender part in an OpenType `GlyphAssembly`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphPartRecord {
    pub glyph_id: u16,
    /// Maximum overlap allowed at the start (bottom for vertical, left for horizontal) connector.
    pub start_connector_length: u16,
    /// Maximum overlap allowed at the end (top for vertical, right for horizontal) connector.
    pub end_connector_length: u16,
    /// Full advance of this part along the stretch axis.
    pub full_advance: u16,
    /// Bit `0x0001` = [`MATH_PART_FLAG_EXTENDER`].
    pub part_flags: u16,
}

impl GlyphPartRecord {
    /// True if this part is an extender that may be repeated `0, 1, 2, ...` times.
    #[inline]
    pub const fn is_extender(&self) -> bool {
        (self.part_flags & MATH_PART_FLAG_EXTENDER) != 0
    }
}

/// Parsed OpenType `GlyphAssembly` recipe for building arbitrarily large glyphs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphAssembly {
    pub italics_correction: MathValueRecord,
    pub parts: Vec<GlyphPartRecord>,
}

impl GlyphAssembly {
    /// Parse a binary `GlyphAssembly` subtable.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 6 {
            return None;
        }
        let italics_correction = MathValueRecord::parse(data, 0)?;
        let part_count = usize::from(read_u16(data, 4)?);
        let needed = 6usize.checked_add(part_count.checked_mul(10)?)?;
        if needed > data.len() {
            return None;
        }
        let mut parts = Vec::with_capacity(part_count);
        for i in 0..part_count {
            let off = 6 + i * 10;
            parts.push(GlyphPartRecord {
                glyph_id: read_u16(data, off)?,
                start_connector_length: read_u16(data, off + 2)?,
                end_connector_length: read_u16(data, off + 4)?,
                full_advance: read_u16(data, off + 6)?,
                part_flags: read_u16(data, off + 8)?,
            });
        }
        Some(Self {
            italics_correction,
            parts,
        })
    }
}

/// Parsed OpenType `MathGlyphConstruction` containing discrete size variants and an optional
/// multi-part [`GlyphAssembly`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathGlyphConstruction {
    pub glyph_assembly: Option<GlyphAssembly>,
    pub variants: Vec<MathGlyphVariantRecord>,
}

impl MathGlyphConstruction {
    /// Parse a binary `MathGlyphConstruction` subtable.
    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < 4 {
            return None;
        }
        let asm_off = usize::from(read_u16(data, 0)?);
        let variant_count = usize::from(read_u16(data, 2)?);
        let needed = 4usize.checked_add(variant_count.checked_mul(4)?)?;
        if needed > data.len() {
            return None;
        }

        let glyph_assembly = if asm_off != 0 {
            data.get(asm_off..).and_then(GlyphAssembly::parse)
        } else {
            None
        };

        let mut variants = Vec::with_capacity(variant_count);
        for i in 0..variant_count {
            let off = 4 + i * 4;
            variants.push(MathGlyphVariantRecord {
                variant_glyph: read_u16(data, off)?,
                advance_measurement: read_u16(data, off + 2)?,
            });
        }

        Some(Self {
            glyph_assembly,
            variants,
        })
    }
}

/// Zero-copy parser for the OpenType `MathVariants` subtable.
#[derive(Debug, Clone, Copy)]
pub struct MathVariantsTable<'a> {
    data: &'a [u8],
    pub min_connector_overlap: u16,
    vert_coverage: Option<Coverage<'a>>,
    horiz_coverage: Option<Coverage<'a>>,
    vert_count: u16,
    horiz_count: u16,
}

impl<'a> MathVariantsTable<'a> {
    /// Parse a binary `MathVariants` subtable.
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let min_connector_overlap = read_u16(data, 0)?;
        let vert_cov_off = usize::from(read_u16(data, 2)?);
        let horiz_cov_off = usize::from(read_u16(data, 4)?);
        let vert_count = read_u16(data, 6)?;
        let horiz_count = read_u16(data, 8)?;

        let total_offsets = usize::from(vert_count).checked_add(usize::from(horiz_count))?;
        if 10usize.checked_add(total_offsets.checked_mul(2)?)? > data.len() {
            return None;
        }

        let vert_coverage = (vert_cov_off != 0)
            .then(|| data.get(vert_cov_off..).and_then(Coverage::parse))
            .flatten();
        let horiz_coverage = (horiz_cov_off != 0)
            .then(|| data.get(horiz_cov_off..).and_then(Coverage::parse))
            .flatten();

        Some(Self {
            data,
            min_connector_overlap,
            vert_coverage,
            horiz_coverage,
            vert_count,
            horiz_count,
        })
    }

    /// Look up the [`MathGlyphConstruction`] for `gid` along `axis`.
    pub fn construction(&self, gid: u16, axis: MathAxis) -> Option<MathGlyphConstruction> {
        match axis {
            MathAxis::Vertical => {
                let idx = self.vert_coverage?.get(gid)?;
                if idx >= self.vert_count {
                    return None;
                }
                let off = usize::from(read_u16(self.data, 10 + usize::from(idx) * 2)?);
                self.data.get(off..).and_then(MathGlyphConstruction::parse)
            }
            MathAxis::Horizontal => {
                let idx = self.horiz_coverage?.get(gid)?;
                if idx >= self.horiz_count {
                    return None;
                }
                let base = 10 + usize::from(self.vert_count) * 2;
                let off = usize::from(read_u16(self.data, base + usize::from(idx) * 2)?);
                self.data.get(off..).and_then(MathGlyphConstruction::parse)
            }
        }
    }
}

// ============================================================================
// 3. Top-Level OpenType `MATH` Table Parser
// ============================================================================

/// Zero-copy parser for the OpenType `MATH` table (v1.0).
#[derive(Debug, Clone, Copy)]
pub struct MathTable<'a> {
    data: &'a [u8],
    constants_off: Option<usize>,
    glyph_info_off: Option<usize>,
    variants_off: Option<usize>,
}

impl<'a> MathTable<'a> {
    /// Parse an OpenType `MATH` table (majorVersion == 1).
    pub fn parse(data: &'a [u8]) -> Option<Self> {
        if data.len() < 10 {
            return None;
        }
        let major = read_u16(data, 0)?;
        if major != 1 {
            return None;
        }
        let c_off = usize::from(read_u16(data, 4)?);
        let g_off = usize::from(read_u16(data, 6)?);
        let v_off = usize::from(read_u16(data, 8)?);

        Some(Self {
            data,
            constants_off: (c_off != 0 && c_off < data.len()).then_some(c_off),
            glyph_info_off: (g_off != 0 && g_off < data.len()).then_some(g_off),
            variants_off: (v_off != 0 && v_off < data.len()).then_some(v_off),
        })
    }

    /// Parse and return [`MathConstants`] if present.
    pub fn constants(&self) -> Option<MathConstants> {
        let off = self.constants_off?;
        MathConstants::parse(self.data.get(off..)?)
    }

    /// Parse and return [`MathVariantsTable`] if present.
    pub fn variants(&self) -> Option<MathVariantsTable<'a>> {
        let off = self.variants_off?;
        MathVariantsTable::parse(self.data.get(off..)?)
    }

    /// Look up `MathItalicsCorrectionInfo` for `gid` in design units.
    pub fn italics_correction(&self, gid: u16) -> Option<i16> {
        let ginfo = self.data.get(self.glyph_info_off?..)?;
        let ic_off = usize::from(read_u16(ginfo, 0)?);
        if ic_off == 0 {
            return None;
        }
        parse_coverage_value_record(ginfo.get(ic_off..)?, gid).map(|r| r.value)
    }

    /// Look up `MathTopAccentAttachment` horizontal center coordinate for `gid`.
    pub fn top_accent_attachment(&self, gid: u16) -> Option<i16> {
        let ginfo = self.data.get(self.glyph_info_off?..)?;
        let ta_off = usize::from(read_u16(ginfo, 2)?);
        if ta_off == 0 {
            return None;
        }
        parse_coverage_value_record(ginfo.get(ta_off..)?, gid).map(|r| r.value)
    }

    /// Check whether `gid` is listed in `ExtendedShapeCoverage`.
    pub fn is_extended_shape(&self, gid: u16) -> bool {
        let Some(ginfo) = self.glyph_info_off.and_then(|o| self.data.get(o..)) else {
            return false;
        };
        let Some(cov_off) = read_u16(ginfo, 4).map(usize::from) else {
            return false;
        };
        if cov_off == 0 {
            return false;
        }
        ginfo
            .get(cov_off..)
            .and_then(Coverage::parse)
            .is_some_and(|cov| cov.get(gid).is_some())
    }

    /// Evaluate staircase `MathKern` adjustment for `gid` at `corner` and `correction_height`.
    pub fn math_kern(&self, gid: u16, corner: MathKernCorner, correction_height: i16) -> i16 {
        let Some(ginfo) = self.glyph_info_off.and_then(|o| self.data.get(o..)) else {
            return 0;
        };
        let Some(kern_info_off) = read_u16(ginfo, 6).map(usize::from) else {
            return 0;
        };
        if kern_info_off == 0 {
            return 0;
        }
        let Some(ki) = ginfo.get(kern_info_off..) else {
            return 0;
        };
        let Some(cov_off) = read_u16(ki, 0).map(usize::from) else {
            return 0;
        };
        let Some(cov) = ki.get(cov_off..).and_then(Coverage::parse) else {
            return 0;
        };
        let Some(cov_idx) = cov.get(gid) else {
            return 0;
        };
        let Some(count) = read_u16(ki, 2) else {
            return 0;
        };
        if cov_idx >= count {
            return 0;
        }
        let corner_slot = match corner {
            MathKernCorner::TopRight => 0usize,
            MathKernCorner::TopLeft => 1usize,
            MathKernCorner::BottomRight => 2usize,
            MathKernCorner::BottomLeft => 3usize,
        };
        let rec_off = 4 + usize::from(cov_idx) * 8 + corner_slot * 2;
        let Some(mk_off) = read_u16(ki, rec_off).map(usize::from) else {
            return 0;
        };
        if mk_off == 0 {
            return 0;
        }
        let Some(mk) = ki.get(mk_off..) else {
            return 0;
        };
        let Some(height_count) = read_u16(mk, 0).map(usize::from) else {
            return 0;
        };

        // Staircase search: find first height > correction_height, or last slot if >= all heights
        let mut slot = height_count;
        for i in 0..height_count {
            let Some(h) = read_i16(mk, 2 + i * 4) else {
                return 0;
            };
            if correction_height < h {
                slot = i;
                break;
            }
        }
        let kern_val_off = 2 + height_count * 4 + slot * 4;
        read_i16(mk, kern_val_off).unwrap_or(0)
    }
}

fn parse_coverage_value_record(table: &[u8], gid: u16) -> Option<MathValueRecord> {
    if table.len() < 4 {
        return None;
    }
    let cov_off = usize::from(read_u16(table, 0)?);
    let count = read_u16(table, 2)?;
    let cov_idx = Coverage::parse(table.get(cov_off..)?)?.get(gid)?;
    if cov_idx >= count {
        return None;
    }
    MathValueRecord::parse(table, 4 + usize::from(cov_idx) * 4)
}

// ============================================================================
// 4. Extensible Glyph Assembly Solver (`MathGlyphAssembler`)
// ============================================================================

/// Single placed piece inside a multi-part [`AssembledMathGlyph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssembledPart {
    pub gid: u16,
    /// Placement origin along the growth axis (bottom-to-top for Vertical, left-to-right for Horizontal).
    pub position: i32,
    /// Full advance of this part glyph in design units.
    pub advance: u16,
    /// True if this piece came from an extender `GlyphPartRecord`.
    pub is_extender: bool,
    /// Connector overlap applied between this part and the immediately preceding part (`0` for part 0).
    pub overlap_with_prev: u16,
}

/// Output of [`MathGlyphAssembler::assemble`]: either a single discrete size variant or a
/// stitched multi-part glyph assembly meeting the requested target span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssembledMathGlyph {
    SingleVariant {
        gid: u16,
        advance: u16,
        italics_correction: i16,
    },
    MultiPartAssembly {
        axis: MathAxis,
        parts: Vec<AssembledPart>,
        total_advance: u32,
        italics_correction: i16,
        extender_repeats: usize,
        min_overlap: u16,
    },
}

impl AssembledMathGlyph {
    /// Total spanned advance along the assembly axis in design units.
    #[inline]
    pub const fn total_advance(&self) -> u32 {
        match *self {
            Self::SingleVariant { advance, .. } => advance as u32,
            Self::MultiPartAssembly { total_advance, .. } => total_advance,
        }
    }

    /// Number of emitted glyph pieces (`1` for a single variant, `parts.len()` for an assembly).
    #[inline]
    pub fn part_count(&self) -> usize {
        match self {
            Self::SingleVariant { .. } => 1,
            Self::MultiPartAssembly { parts, .. } => parts.len(),
        }
    }

    /// Convert this assembled math glyph into [`ComplexGlyphItem`] entries suitable for the
    /// unified shaping pipeline.
    pub fn to_complex_glyph_items(&self, cluster: u32) -> Vec<ComplexGlyphItem> {
        match self {
            Self::SingleVariant { gid, advance, .. } => {
                let mut g = ComplexGlyphItem::new('\0', *gid, cluster, 0);
                g.x_advance = i32::from(*advance);
                g.flags = GLYPH_FLAG_CLUSTER_START;
                g.add_feature(FEAT_SSTY);
                vec![g]
            }
            Self::MultiPartAssembly { axis, parts, .. } => {
                let mut out = Vec::with_capacity(parts.len());
                for (idx, part) in parts.iter().enumerate() {
                    let mut g = ComplexGlyphItem::new('\0', part.gid, cluster, idx as u32);
                    let net_adv = i32::from(part.advance)
                        - i32::from(parts.get(idx + 1).map_or(0, |next| next.overlap_with_prev));
                    match axis {
                        MathAxis::Horizontal => {
                            g.x_advance = net_adv.max(0);
                            g.y_advance = 0;
                            g.x_offset = 0;
                            g.y_offset = 0;
                        }
                        MathAxis::Vertical => {
                            // Vertical assembly: position each piece along +Y from origin `0`,
                            // advancing X only on the final glyph if needed.
                            g.x_advance = 0;
                            g.y_advance = 0;
                            g.x_offset = 0;
                            g.y_offset = part.position;
                        }
                    }
                    g.flags = if idx == 0 {
                        GLYPH_FLAG_CLUSTER_START
                    } else {
                        GLYPH_FLAG_UNSAFE_TO_BREAK
                    };
                    g.add_feature(FEAT_SSTY);
                    out.push(g);
                }
                out
            }
        }
    }

    /// Emit directly into a 64-byte aligned [`ShapedGlyphBuffer`].
    pub fn emit_to_buffer(&self, cluster: u32, units_per_em: u16, out: &mut ShapedGlyphBuffer) {
        let items = self.to_complex_glyph_items(cluster);
        out.clear();
        out.units_per_em = units_per_em;
        out.reserve(items.len());
        for g in &items {
            out.push(
                g.gid,
                g.cluster,
                g.x_advance,
                g.y_advance,
                g.x_offset,
                g.y_offset,
                g.flags,
            );
        }
    }
}

/// OpenType `MATH` extensible glyph assembler supporting both discrete variant lookup and
/// multi-part `(start, extender×k, mid, extender×k, end)` construction.
#[derive(Debug, Clone, Copy)]
pub struct MathGlyphAssembler<'a> {
    table: MathTable<'a>,
}

impl<'a> MathGlyphAssembler<'a> {
    /// Wrap a parsed [`MathTable`].
    #[inline]
    pub const fn new(table: MathTable<'a>) -> Self {
        Self { table }
    }

    /// Parse raw `MATH` table bytes directly into an assembler.
    #[inline]
    pub fn from_bytes(data: &'a [u8]) -> Option<Self> {
        MathTable::parse(data).map(Self::new)
    }

    /// Access the underlying [`MathTable`].
    #[inline]
    pub const fn table(&self) -> MathTable<'a> {
        self.table
    }

    /// Select the best discrete size variant or build a multi-part extensible glyph assembly
    /// for `base_gid` along `axis` covering at least `target_span` design units.
    pub fn assemble(
        &self,
        base_gid: u16,
        axis: MathAxis,
        target_span: u32,
    ) -> Option<AssembledMathGlyph> {
        let variants_table = self.table.variants()?;
        let construction = variants_table.construction(base_gid, axis)?;
        let mut assembled = Self::assemble_construction(
            &construction,
            axis,
            variants_table.min_connector_overlap,
            target_span,
        )?;
        // Populate italics correction for discrete variants from `MathGlyphInfo` if present
        if let AssembledMathGlyph::SingleVariant {
            gid,
            ref mut italics_correction,
            ..
        } = assembled
            && let Some(ic) = self.table.italics_correction(gid)
        {
            *italics_correction = ic;
        }
        Some(assembled)
    }

    /// Assemble a glyph directly from a parsed [`MathGlyphConstruction`] and
    /// `min_connector_overlap` for any target span.
    pub fn assemble_construction(
        construction: &MathGlyphConstruction,
        axis: MathAxis,
        min_connector_overlap: u16,
        target_span: u32,
    ) -> Option<AssembledMathGlyph> {
        // Step 1: Try discrete size variants — choose the smallest variant meeting `target_span`.
        let mut best_fitting: Option<MathGlyphVariantRecord> = None;
        let mut largest_variant: Option<MathGlyphVariantRecord> = None;

        for &v in &construction.variants {
            if largest_variant.is_none_or(|cur| v.advance_measurement > cur.advance_measurement) {
                largest_variant = Some(v);
            }
            if u32::from(v.advance_measurement) >= target_span
                && best_fitting.is_none_or(|cur| v.advance_measurement < cur.advance_measurement)
            {
                best_fitting = Some(v);
            }
        }

        if let Some(fit) = best_fitting {
            return Some(AssembledMathGlyph::SingleVariant {
                gid: fit.variant_glyph,
                advance: fit.advance_measurement,
                italics_correction: 0,
            });
        }

        // Step 2: Target exceeds all discrete variants (or none exist) -> build multi-part assembly.
        if let Some(ref asm) = construction.glyph_assembly
            && !asm.parts.is_empty()
        {
            return build_multi_part_assembly(asm, axis, min_connector_overlap, target_span);
        }

        // Step 3: Fallback to largest discrete variant if no assembly recipe exists.
        largest_variant.map(|v| AssembledMathGlyph::SingleVariant {
            gid: v.variant_glyph,
            advance: v.advance_measurement,
            italics_correction: 0,
        })
    }
}

/// Core OpenType `GlyphAssembly` solver:
/// 1. Finds the minimal symmetric repeat count `k >= 0` for all `EXTENDER` parts such that
///    the maximum legal span (at `min_connector_overlap`) is `>= target_span`.
/// 2. Computes per-joint legal overlap intervals `[min_ov_i, max_ov_i]` where
///    `max_ov_i = min(prev.end_connector, next.start_connector, prev.full_advance, next.full_advance)`.
/// 3. Distributes excess span `(max_span - target_span)` evenly across all joints so the
///    resulting total advance hits `target_span` accurately with symmetric connector overlaps.
fn build_multi_part_assembly(
    asm: &GlyphAssembly,
    axis: MathAxis,
    min_connector_overlap: u16,
    target_span: u32,
) -> Option<AssembledMathGlyph> {
    let has_extenders = asm.parts.iter().any(GlyphPartRecord::is_extender);
    let has_fixed = asm.parts.iter().any(|p| !p.is_extender());

    let start_k = if has_fixed { 0usize } else { 1usize };
    let mut chosen_k = start_k;
    let mut prev_max_span = 0u32;

    if has_extenders {
        for k in start_k..=MAX_EXTENDER_REPEATS {
            let seq = expand_parts(&asm.parts, k);
            if seq.is_empty() {
                continue;
            }
            let (max_span, _) = measure_span_bounds(&seq, min_connector_overlap);
            chosen_k = k;
            if max_span >= target_span {
                break;
            }
            // Guard against non-increasing degenerate extenders
            if k > start_k && max_span <= prev_max_span {
                break;
            }
            prev_max_span = max_span;
        }
    }

    let seq = expand_parts(&asm.parts, chosen_k);
    if seq.is_empty() {
        return None;
    }

    let joint_count = seq.len().saturating_sub(1);
    let mut min_ovs = Vec::with_capacity(joint_count);
    let mut max_ovs = Vec::with_capacity(joint_count);
    let mut sum_adv = 0u32;

    for (i, part) in seq.iter().enumerate() {
        sum_adv = sum_adv.saturating_add(u32::from(part.full_advance));
        if i > 0 {
            let prev = seq[i - 1];
            let max_ov = prev
                .end_connector_length
                .min(part.start_connector_length)
                .min(prev.full_advance)
                .min(part.full_advance);
            let min_ov = min_connector_overlap.min(max_ov);
            min_ovs.push(min_ov);
            max_ovs.push(max_ov);
        }
    }

    let min_ov_sum: u32 = min_ovs.iter().map(|&v| u32::from(v)).sum();
    let max_span = sum_adv.saturating_sub(min_ov_sum);
    let mut overlaps = min_ovs.clone();

    // Distribute excess span evenly across joints that have available connector slack
    if max_span > target_span && joint_count > 0 {
        let mut remaining_excess = max_span - target_span;
        let mut slacks: Vec<u16> = max_ovs
            .iter()
            .zip(min_ovs.iter())
            .map(|(&mx, &mn)| mx.saturating_sub(mn))
            .collect();

        // Iterative water-filling distribution for maximum symmetry across all joints
        while remaining_excess > 0 {
            let active_joints = slacks.iter().filter(|&&s| s > 0).count();
            if active_joints == 0 {
                break;
            }
            let share = (remaining_excess / (active_joints as u32)).max(1);
            let mut progress = false;
            for (ov, sl) in overlaps.iter_mut().zip(slacks.iter_mut()) {
                if *sl == 0 || remaining_excess == 0 {
                    continue;
                }
                let take = share.min(u32::from(*sl)).min(remaining_excess) as u16;
                *ov = ov.saturating_add(take);
                *sl = sl.saturating_sub(take);
                remaining_excess = remaining_excess.saturating_sub(u32::from(take));
                progress = true;
            }
            if !progress {
                break;
            }
        }
    }

    // Emit placed part coordinates
    let mut placed = Vec::with_capacity(seq.len());
    let mut cursor = 0i32;
    let mut actual_min_ov = u16::MAX;

    for (i, part) in seq.iter().enumerate() {
        let ov = if i == 0 {
            0
        } else {
            let v = overlaps[i - 1];
            actual_min_ov = actual_min_ov.min(v);
            v
        };
        if i > 0 {
            cursor -= i32::from(ov);
        }
        placed.push(AssembledPart {
            gid: part.glyph_id,
            position: cursor,
            advance: part.full_advance,
            is_extender: part.is_extender(),
            overlap_with_prev: ov,
        });
        cursor += i32::from(part.full_advance);
    }

    let total_advance = cursor.max(0) as u32;
    if actual_min_ov == u16::MAX {
        actual_min_ov = 0;
    }

    Some(AssembledMathGlyph::MultiPartAssembly {
        axis,
        parts: placed,
        total_advance,
        italics_correction: asm.italics_correction.value,
        extender_repeats: chosen_k,
        min_overlap: actual_min_ov,
    })
}

fn expand_parts(parts: &[GlyphPartRecord], k: usize) -> Vec<GlyphPartRecord> {
    let mut seq = Vec::with_capacity(parts.len() + k * 2);
    for &p in parts {
        if p.is_extender() {
            for _ in 0..k {
                seq.push(p);
            }
        } else {
            seq.push(p);
        }
    }
    seq
}

fn measure_span_bounds(seq: &[GlyphPartRecord], min_connector_overlap: u16) -> (u32, u32) {
    let mut sum_adv = 0u32;
    let mut sum_min_ov = 0u32;
    let mut sum_max_ov = 0u32;
    for (i, part) in seq.iter().enumerate() {
        sum_adv = sum_adv.saturating_add(u32::from(part.full_advance));
        if i > 0 {
            let prev = seq[i - 1];
            let max_ov = prev
                .end_connector_length
                .min(part.start_connector_length)
                .min(prev.full_advance)
                .min(part.full_advance);
            let min_ov = min_connector_overlap.min(max_ov);
            sum_min_ov = sum_min_ov.saturating_add(u32::from(min_ov));
            sum_max_ov = sum_max_ov.saturating_add(u32::from(max_ov));
        }
    }
    (
        sum_adv.saturating_sub(sum_min_ov),
        sum_adv.saturating_sub(sum_max_ov),
    )
}

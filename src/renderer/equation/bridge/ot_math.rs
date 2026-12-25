//! Pure-Rust OpenType `MATH` table binary parser, default Computer-Modern / Cambria-Math
//! fallback metrics, and optical size-variant / `GlyphAssembly` layout engine.
//!
//! Implements the public OpenType `MATH` table v1.0 specification:
//! - All 56 `MathConstants` fields
//! - `MathGlyphInfo` (italics corrections, top accent attachments, extended shapes, staircase `MathKern`)
//! - `MathVariants` (vertical & horizontal size-variant ladders + `GlyphAssembly` part lists
//!   with `start`/`middle`/`end`/`extender` overlap solver for tall radicals, integrals, braces,
//!   brackets, and extensible arrows)
//! - Zero external font-parser dependencies; 100% WASM-safe and deterministic.

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{Hwp2xError, Result};

/// Bit flag in `GlyphPartRecord::part_flags` indicating a repeatable extender glyph.
pub const GLYPH_PART_EXTENDER_FLAG: u16 = 0x0001;

/// Maximum extender repeat count during optical glyph assembly (DoS guard).
const MAX_EXTENDER_REPEATS: usize = 256;

/// All 56 typographic constants defined in the OpenType `MATH` `MathConstants` subtable.
///
/// Distances are expressed in font design units (FUnits) relative to `units_per_em`,
/// except percentage fields (`*_percent*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathConstants {
    // 1–2: Script scaling percentages
    pub script_percent_scale_down: i16,
    pub script_script_percent_scale_down: i16,
    // 3–4: Minimum heights (u16)
    pub delimited_sub_formula_min_height: u16,
    pub display_operator_min_height: u16,
    // 5–8: General axis & accents
    pub math_leading: i16,
    pub axis_height: i16,
    pub accent_base_height: i16,
    pub flattened_accent_base_height: i16,
    // 9–18: Subscripts & superscripts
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
    // 19–22: Limits
    pub upper_limit_gap_min: i16,
    pub upper_limit_baseline_rise_min: i16,
    pub lower_limit_gap_min: i16,
    pub lower_limit_baseline_drop_min: i16,
    // 23–28: Stacks
    pub stack_top_shift_up: i16,
    pub stack_top_display_style_shift_up: i16,
    pub stack_bottom_shift_down: i16,
    pub stack_bottom_display_style_shift_down: i16,
    pub stack_gap_min: i16,
    pub stack_display_style_gap_min: i16,
    // 29–32: Stretch stacks
    pub stretch_stack_top_shift_up: i16,
    pub stretch_stack_bottom_shift_down: i16,
    pub stretch_stack_gap_above_min: i16,
    pub stretch_stack_gap_below_min: i16,
    // 33–43: Fractions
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
    // 44–49: Overbar & underbar
    pub overbar_vertical_gap: i16,
    pub overbar_rule_thickness: i16,
    pub overbar_extra_ascender: i16,
    pub underbar_vertical_gap: i16,
    pub underbar_rule_thickness: i16,
    pub underbar_extra_descender: i16,
    // 50–56: Radicals
    pub radical_vertical_gap: i16,
    pub radical_display_style_vertical_gap: i16,
    pub radical_rule_thickness: i16,
    pub radical_extra_ascender: i16,
    pub radical_kern_before_degree: i16,
    pub radical_kern_after_degree: i16,
    pub radical_degree_bottom_raise_percent: i16,
}

impl MathConstants {
    /// Standard Computer Modern / Latin Modern Math fallback constants (1000 UPM baseline,
    /// linearly scaled if `units_per_em != 1000`).
    pub fn computer_modern_defaults(units_per_em: u16) -> Self {
        let upm = units_per_em.max(1) as f64;
        let s = |v: i16| -> i16 { (f64::from(v) * upm / 1000.0).round() as i16 };
        let su = |v: u16| -> u16 { (f64::from(v) * upm / 1000.0).round() as u16 };
        Self {
            script_percent_scale_down: 70,
            script_script_percent_scale_down: 50,
            delimited_sub_formula_min_height: su(1500),
            display_operator_min_height: su(1300),
            math_leading: s(160),
            axis_height: s(250),
            accent_base_height: s(450),
            flattened_accent_base_height: s(664),
            subscript_shift_down: s(247),
            subscript_top_max: s(344),
            subscript_baseline_drop_min: s(50),
            superscript_shift_up: s(413),
            superscript_shift_up_cramped: s(289),
            superscript_bottom_min: s(108),
            superscript_baseline_drop_max: s(386),
            sub_superscript_gap_min: s(160),
            superscript_bottom_max_with_subscript: s(344),
            space_after_script: s(42),
            upper_limit_gap_min: s(200),
            upper_limit_baseline_rise_min: s(111),
            lower_limit_gap_min: s(167),
            lower_limit_baseline_drop_min: s(600),
            stack_top_shift_up: s(444),
            stack_top_display_style_shift_up: s(677),
            stack_bottom_shift_down: s(345),
            stack_bottom_display_style_shift_down: s(686),
            stack_gap_min: s(120),
            stack_display_style_gap_min: s(280),
            stretch_stack_top_shift_up: s(111),
            stretch_stack_bottom_shift_down: s(600),
            stretch_stack_gap_above_min: s(200),
            stretch_stack_gap_below_min: s(167),
            fraction_numerator_shift_up: s(394),
            fraction_numerator_display_style_shift_up: s(677),
            fraction_denominator_shift_down: s(345),
            fraction_denominator_display_style_shift_down: s(686),
            fraction_numerator_gap_min: s(40),
            fraction_num_display_style_gap_min: s(120),
            fraction_rule_thickness: s(40),
            fraction_denominator_gap_min: s(40),
            fraction_denom_display_style_gap_min: s(120),
            skewed_fraction_horizontal_gap: s(350),
            skewed_fraction_vertical_gap: s(96),
            overbar_vertical_gap: s(120),
            overbar_rule_thickness: s(40),
            overbar_extra_ascender: s(40),
            underbar_vertical_gap: s(120),
            underbar_rule_thickness: s(40),
            underbar_extra_descender: s(40),
            radical_vertical_gap: s(50),
            radical_display_style_vertical_gap: s(60),
            radical_rule_thickness: s(40),
            radical_extra_ascender: s(40),
            radical_kern_before_degree: s(278),
            radical_kern_after_degree: s(-556),
            radical_degree_bottom_raise_percent: 60,
        }
    }

    /// Standard Cambria Math fallback constants (2048 UPM baseline, linearly scaled to `units_per_em`).
    pub fn cambria_math_defaults(units_per_em: u16) -> Self {
        let upm = units_per_em.max(1) as f64;
        let s = |v: i16| -> i16 { (f64::from(v) * upm / 2048.0).round() as i16 };
        let su = |v: u16| -> u16 { (f64::from(v) * upm / 2048.0).round() as u16 };
        Self {
            script_percent_scale_down: 73,
            script_script_percent_scale_down: 60,
            delimited_sub_formula_min_height: su(3072),
            display_operator_min_height: su(2662),
            math_leading: s(316),
            axis_height: s(532),
            accent_base_height: s(983),
            flattened_accent_base_height: s(1364),
            subscript_shift_down: s(512),
            subscript_top_max: s(768),
            subscript_baseline_drop_min: s(246),
            superscript_shift_up: s(743),
            superscript_shift_up_cramped: s(592),
            superscript_bottom_min: s(256),
            superscript_baseline_drop_max: s(485),
            sub_superscript_gap_min: s(340),
            superscript_bottom_max_with_subscript: s(768),
            space_after_script: s(85),
            upper_limit_gap_min: s(256),
            upper_limit_baseline_rise_min: s(614),
            lower_limit_gap_min: s(256),
            lower_limit_baseline_drop_min: s(1229),
            stack_top_shift_up: s(963),
            stack_top_display_style_shift_up: s(1386),
            stack_bottom_shift_down: s(707),
            stack_bottom_display_style_shift_down: s(1405),
            stack_gap_min: s(246),
            stack_display_style_gap_min: s(573),
            stretch_stack_top_shift_up: s(256),
            stretch_stack_bottom_shift_down: s(1229),
            stretch_stack_gap_above_min: s(256),
            stretch_stack_gap_below_min: s(256),
            fraction_numerator_shift_up: s(963),
            fraction_numerator_display_style_shift_up: s(1386),
            fraction_denominator_shift_down: s(707),
            fraction_denominator_display_style_shift_down: s(1405),
            fraction_numerator_gap_min: s(111),
            fraction_num_display_style_gap_min: s(256),
            fraction_rule_thickness: s(135),
            fraction_denominator_gap_min: s(111),
            fraction_denom_display_style_gap_min: s(256),
            skewed_fraction_horizontal_gap: s(717),
            skewed_fraction_vertical_gap: s(197),
            overbar_vertical_gap: s(256),
            overbar_rule_thickness: s(135),
            overbar_extra_ascender: s(135),
            underbar_vertical_gap: s(256),
            underbar_rule_thickness: s(135),
            underbar_extra_descender: s(135),
            radical_vertical_gap: s(128),
            radical_display_style_vertical_gap: s(164),
            radical_rule_thickness: s(135),
            radical_extra_ascender: s(135),
            radical_kern_before_degree: s(569),
            radical_kern_after_degree: s(-1139),
            radical_degree_bottom_raise_percent: 65,
        }
    }

    /// Convert a signed design-unit metric to pixels for a given `units_per_em` and `font_size_px`.
    #[inline]
    pub fn to_px(value: i16, units_per_em: u16, font_size_px: f64) -> f64 {
        f64::from(value) * font_size_px / f64::from(units_per_em.max(1))
    }

    /// Scale factor for first-level scripts (`Script` style).
    #[inline]
    pub fn script_scale(&self) -> f64 {
        f64::from(self.script_percent_scale_down) / 100.0
    }

    /// Scale factor for second-level scripts (`ScriptScript` style).
    #[inline]
    pub fn script_script_scale(&self) -> f64 {
        f64::from(self.script_script_percent_scale_down) / 100.0
    }
}

impl Default for MathConstants {
    fn default() -> Self {
        Self::computer_modern_defaults(1000)
    }
}

/// Corner selector for OpenType `MATH` cut-in kerning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathKernCorner {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

/// Staircase cut-in kerning table (`MathKern` subtable).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathKern {
    /// Ascending boundary heights (length `N`).
    pub correction_heights: Vec<i16>,
    /// Kerning values (length `N + 1`).
    pub kern_values: Vec<i16>,
}

impl MathKern {
    /// Evaluate the OpenType `MATH` staircase kern lookup at `correction_height`.
    pub fn evaluate(&self, correction_height: i16) -> i16 {
        if self.kern_values.is_empty() {
            return 0;
        }
        for (i, &h) in self.correction_heights.iter().enumerate() {
            if correction_height < h {
                return self.kern_values[i];
            }
        }
        *self.kern_values.last().unwrap_or(&0)
    }
}

/// Four-corner cut-in kerning record for a single glyph (`MathKernInfoRecord`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathKernInfoRecord {
    pub top_right: Option<MathKern>,
    pub top_left: Option<MathKern>,
    pub bottom_right: Option<MathKern>,
    pub bottom_left: Option<MathKern>,
}

impl MathKernInfoRecord {
    pub fn for_corner(&self, corner: MathKernCorner) -> Option<&MathKern> {
        match corner {
            MathKernCorner::TopRight => self.top_right.as_ref(),
            MathKernCorner::TopLeft => self.top_left.as_ref(),
            MathKernCorner::BottomRight => self.bottom_right.as_ref(),
            MathKernCorner::BottomLeft => self.bottom_left.as_ref(),
        }
    }
}

/// Parsed `MathGlyphInfo` subtable.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathGlyphInfo {
    /// Glyph ID -> italics correction in design units.
    pub italics_correction: BTreeMap<u16, i16>,
    /// Glyph ID -> horizontal top accent attachment point in design units.
    pub top_accent_attachment: BTreeMap<u16, i16>,
    /// Set of glyph IDs classified as extended shapes (tall delimiters/integrals).
    pub extended_shapes: BTreeSet<u16>,
    /// Glyph ID -> four-corner staircase math kerning tables.
    pub math_kern: BTreeMap<u16, MathKernInfoRecord>,
}

impl MathGlyphInfo {
    /// Lookup italics correction for `glyph_id` (0 if absent).
    pub fn italics_correction_for(&self, glyph_id: u16) -> i16 {
        self.italics_correction.get(&glyph_id).copied().unwrap_or(0)
    }

    /// Lookup top accent attachment X coordinate for `glyph_id`.
    pub fn top_accent_attachment_for(&self, glyph_id: u16) -> Option<i16> {
        self.top_accent_attachment.get(&glyph_id).copied()
    }

    /// Returns `true` if `glyph_id` is marked as an extended shape.
    pub fn is_extended_shape(&self, glyph_id: u16) -> bool {
        self.extended_shapes.contains(&glyph_id)
    }

    /// Evaluate cut-in kerning at `corner` and `correction_height` for `glyph_id`.
    pub fn kern_at(&self, glyph_id: u16, corner: MathKernCorner, correction_height: i16) -> i16 {
        self.math_kern
            .get(&glyph_id)
            .and_then(|rec| rec.for_corner(corner))
            .map(|k| k.evaluate(correction_height))
            .unwrap_or(0)
    }
}

/// Single pre-drawn optical size variant (`MathGlyphVariantRecord`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MathGlyphVariantRecord {
    pub variant_glyph: u16,
    pub advance_measurement: u16,
}

/// Single assembly piece (`GlyphPartRecord`) within a `GlyphAssembly`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphPartRecord {
    pub glyph_id: u16,
    pub start_connector_length: u16,
    pub end_connector_length: u16,
    pub full_advance: u16,
    pub part_flags: u16,
}

impl GlyphPartRecord {
    /// Returns `true` if this part is an extensible filler (`EXTENDER_FLAG`).
    #[inline]
    pub const fn is_extender(self) -> bool {
        (self.part_flags & GLYPH_PART_EXTENDER_FLAG) != 0
    }
}

/// Extensible glyph construction recipe (`GlyphAssembly` subtable).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlyphAssembly {
    pub italics_correction: i16,
    pub parts: Vec<GlyphPartRecord>,
}

/// Size-variant ladder and optional part assembly for a single glyph (`MathGlyphConstruction`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathGlyphConstruction {
    pub variants: Vec<MathGlyphVariantRecord>,
    pub assembly: Option<GlyphAssembly>,
}

/// Parsed `MathVariants` subtable for vertical and horizontal optical growth.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MathVariants {
    pub min_connector_overlap: u16,
    pub vert_constructions: BTreeMap<u16, MathGlyphConstruction>,
    pub horiz_constructions: BTreeMap<u16, MathGlyphConstruction>,
}

/// Concrete placement of a single part within an assembled stretched glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphPartPlacement {
    pub glyph_id: u16,
    /// Offset along the growth axis (bottom-to-top for vertical, left-to-right for horizontal)
    /// in font design units.
    pub offset: u32,
    pub full_advance: u16,
    pub is_extender: bool,
}

/// Fully solved optical glyph assembly with concrete per-part offsets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledGlyph {
    pub parts: Vec<GlyphPartPlacement>,
    pub total_advance: u32,
    pub italics_correction: i16,
}

/// Outcome of optical size selection for a stretchy delimiter, radical, integral, or arrow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpticalSelection {
    /// Selected a pre-drawn optical glyph variant from the size ladder.
    Variant { glyph_id: u16, advance: u16 },
    /// Assembled from start/middle/end/extender parts.
    Assembly(AssembledGlyph),
    /// Font has no `MATH` variant or assembly for this glyph; use analytical vector fallback.
    FallbackVector,
}

/// Complete parsed OpenType `MATH` table with associated `units_per_em`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MathTable {
    pub major_version: u16,
    pub minor_version: u16,
    pub units_per_em: u16,
    pub constants: MathConstants,
    pub glyph_info: MathGlyphInfo,
    pub variants: MathVariants,
}

impl Default for MathTable {
    fn default() -> Self {
        Self::default_computer_modern()
    }
}

impl MathTable {
    /// Fallback table using Computer Modern / Latin Modern Math constants (1000 UPM).
    pub fn default_computer_modern() -> Self {
        Self {
            major_version: 1,
            minor_version: 0,
            units_per_em: 1000,
            constants: MathConstants::computer_modern_defaults(1000),
            glyph_info: MathGlyphInfo::default(),
            variants: MathVariants::default(),
        }
    }

    /// Fallback table using Cambria Math constants (2048 UPM).
    pub fn default_cambria_math() -> Self {
        Self {
            major_version: 1,
            minor_version: 0,
            units_per_em: 2048,
            constants: MathConstants::cambria_math_defaults(2048),
            glyph_info: MathGlyphInfo::default(),
            variants: MathVariants::default(),
        }
    }

    /// Parse a binary OpenType `MATH` table buffer.
    pub fn parse(data: &[u8], units_per_em: u16) -> Result<Self> {
        if data.len() < 10 {
            return Err(Hwp2xError::InvalidFormat(
                "OpenType MATH table shorter than 10-byte header".to_string(),
            ));
        }
        let major_version = read_u16(data, 0)?;
        let minor_version = read_u16(data, 2)?;
        if major_version != 1 {
            return Err(Hwp2xError::Unsupported(format!(
                "Unsupported OpenType MATH table major version {major_version}"
            )));
        }
        let constants_off = read_u16(data, 4)? as usize;
        let glyph_info_off = read_u16(data, 6)? as usize;
        let variants_off = read_u16(data, 8)? as usize;

        let constants = if constants_off > 0 {
            parse_math_constants(data, constants_off)?
        } else {
            MathConstants::computer_modern_defaults(units_per_em)
        };

        let glyph_info = if glyph_info_off > 0 {
            parse_math_glyph_info(data, glyph_info_off)?
        } else {
            MathGlyphInfo::default()
        };

        let variants = if variants_off > 0 {
            parse_math_variants(data, variants_off)?
        } else {
            MathVariants::default()
        };

        Ok(Self {
            major_version,
            minor_version,
            units_per_em: units_per_em.max(1),
            constants,
            glyph_info,
            variants,
        })
    }

    /// Select the best vertical optical glyph variant or part assembly for `target_height` (in FUnits).
    pub fn select_vertical_size(&self, glyph_id: u16, target_height: u16) -> OpticalSelection {
        match self.variants.vert_constructions.get(&glyph_id) {
            Some(cons) => select_optical_construction(
                cons,
                self.variants.min_connector_overlap,
                target_height,
            ),
            None => OpticalSelection::FallbackVector,
        }
    }

    /// Select the best horizontal optical glyph variant or part assembly for `target_width` (in FUnits).
    pub fn select_horizontal_size(&self, glyph_id: u16, target_width: u16) -> OpticalSelection {
        match self.variants.horiz_constructions.get(&glyph_id) {
            Some(cons) => {
                select_optical_construction(cons, self.variants.min_connector_overlap, target_width)
            }
            None => OpticalSelection::FallbackVector,
        }
    }

    /// Convert a signed design-unit constant into pixels at `font_size_px`.
    #[inline]
    pub fn metric_px(&self, value: i16, font_size_px: f64) -> f64 {
        MathConstants::to_px(value, self.units_per_em, font_size_px)
    }

    /// Encode this `MathTable` into a spec-compliant binary OpenType `MATH` buffer.
    pub fn to_binary(&self) -> Vec<u8> {
        encode_math_table(self)
    }
}

/// Extract raw `MATH` table bytes and `unitsPerEm` from an OpenType/TrueType SFNT font buffer.
///
/// Supports standard `OTTO` / `0x00010000` / `true` single-font SFNT headers as well as
/// `ttcf` TrueType Collections (inspecting font index 0).
pub fn extract_math_table_from_sfnt(font_bytes: &[u8]) -> Option<(&[u8], u16)> {
    if font_bytes.len() < 12 {
        return None;
    }
    let sfnt_offset = if &font_bytes[0..4] == b"ttcf" {
        if font_bytes.len() < 16 {
            return None;
        }
        let num_fonts =
            u32::from_be_bytes([font_bytes[8], font_bytes[9], font_bytes[10], font_bytes[11]]);
        if num_fonts == 0 {
            return None;
        }
        u32::from_be_bytes([
            font_bytes[12],
            font_bytes[13],
            font_bytes[14],
            font_bytes[15],
        ]) as usize
    } else {
        0
    };

    if sfnt_offset + 12 > font_bytes.len() {
        return None;
    }
    let num_tables =
        u16::from_be_bytes([font_bytes[sfnt_offset + 4], font_bytes[sfnt_offset + 5]]) as usize;

    let mut math_slice: Option<&[u8]> = None;
    let mut upm: u16 = 1000;

    for i in 0..num_tables {
        let rec = sfnt_offset + 12 + i * 16;
        if rec + 16 > font_bytes.len() {
            break;
        }
        let tag = &font_bytes[rec..rec + 4];
        let offset = u32::from_be_bytes([
            font_bytes[rec + 8],
            font_bytes[rec + 9],
            font_bytes[rec + 10],
            font_bytes[rec + 11],
        ]) as usize;
        let length = u32::from_be_bytes([
            font_bytes[rec + 12],
            font_bytes[rec + 13],
            font_bytes[rec + 14],
            font_bytes[rec + 15],
        ]) as usize;

        if offset
            .checked_add(length)
            .is_none_or(|end| end > font_bytes.len())
        {
            continue;
        }
        if tag == b"MATH" {
            math_slice = Some(&font_bytes[offset..offset + length]);
        } else if tag == b"head" && length >= 20 {
            let candidate = u16::from_be_bytes([font_bytes[offset + 18], font_bytes[offset + 19]]);
            if candidate > 0 {
                upm = candidate;
            }
        }
    }

    math_slice.map(|s| (s, upm))
}

// ============================================================================
// Optical Size-Variant Ladder & Glyph Assembly Solver
// ============================================================================

fn select_optical_construction(
    cons: &MathGlyphConstruction,
    min_connector_overlap: u16,
    target_size: u16,
) -> OpticalSelection {
    // 1. Walk the pre-drawn optical size-variant ladder in ascending advance order.
    let mut best_fit: Option<MathGlyphVariantRecord> = None;
    let mut largest: Option<MathGlyphVariantRecord> = None;
    for &v in &cons.variants {
        if v.advance_measurement >= target_size
            && best_fit.is_none_or(|b| v.advance_measurement < b.advance_measurement)
        {
            best_fit = Some(v);
        }
        if largest.is_none_or(|l| v.advance_measurement > l.advance_measurement) {
            largest = Some(v);
        }
    }
    if let Some(fit) = best_fit {
        return OpticalSelection::Variant {
            glyph_id: fit.variant_glyph,
            advance: fit.advance_measurement,
        };
    }

    // 2. No pre-drawn variant is large enough -> assemble from parts if available.
    if let Some(ref asm) = cons.assembly
        && !asm.parts.is_empty()
    {
        return OpticalSelection::Assembly(solve_glyph_assembly(
            asm,
            min_connector_overlap,
            target_size,
        ));
    }

    // 3. Otherwise fall back to the largest available variant, or analytical vector drawing.
    if let Some(big) = largest {
        OpticalSelection::Variant {
            glyph_id: big.variant_glyph,
            advance: big.advance_measurement,
        }
    } else {
        OpticalSelection::FallbackVector
    }
}

fn solve_glyph_assembly(
    asm: &GlyphAssembly,
    min_connector_overlap: u16,
    target_size: u16,
) -> AssembledGlyph {
    let has_extender = asm.parts.iter().any(|p| p.is_extender());
    let target = u32::from(target_size);

    let expand = |extender_reps: usize| -> Vec<GlyphPartRecord> {
        let mut expanded = Vec::new();
        for &p in &asm.parts {
            if p.is_extender() {
                for _ in 0..extender_reps {
                    expanded.push(p);
                }
            } else {
                expanded.push(p);
            }
        }
        expanded
    };

    let measure_bounds = |seq: &[GlyphPartRecord]| -> (u32, u32) {
        if seq.is_empty() {
            return (0, 0);
        }
        let mut min_span: u32 = u32::from(seq[0].full_advance);
        let mut max_span: u32 = u32::from(seq[0].full_advance);
        for pair in seq.windows(2) {
            let max_ov = pair[0]
                .end_connector_length
                .min(pair[1].start_connector_length);
            let min_ov = min_connector_overlap.min(max_ov);
            let adv = u32::from(pair[1].full_advance);
            max_span = max_span.saturating_add(adv.saturating_sub(u32::from(min_ov)));
            min_span = min_span.saturating_add(adv.saturating_sub(u32::from(max_ov)));
        }
        (min_span, max_span)
    };

    let mut reps = if asm.parts.iter().all(|p| p.is_extender()) {
        1usize
    } else {
        0usize
    };
    let mut chosen = expand(reps);
    if has_extender {
        while reps < MAX_EXTENDER_REPEATS {
            let (_, max_span) = measure_bounds(&chosen);
            if max_span >= target && !chosen.is_empty() {
                break;
            }
            reps += 1;
            let next = expand(reps);
            let (_, next_max) = measure_bounds(&next);
            chosen = next;
            if next_max <= max_span {
                // Non-growing extender (degenerate font data); stop immediately.
                break;
            }
        }
    }

    if chosen.is_empty() {
        return AssembledGlyph {
            parts: Vec::new(),
            total_advance: 0,
            italics_correction: asm.italics_correction,
        };
    }

    // Compute per-joint overlap range [min_ov, max_ov], then distribute excess slack evenly.
    let mut joint_ranges: Vec<(u32, u32)> = Vec::with_capacity(chosen.len().saturating_sub(1));
    let mut max_span = u32::from(chosen[0].full_advance);
    let mut total_slack: u32 = 0;
    for pair in chosen.windows(2) {
        let max_ov = u32::from(
            pair[0]
                .end_connector_length
                .min(pair[1].start_connector_length),
        );
        let min_ov = u32::from(min_connector_overlap).min(max_ov);
        max_span = max_span.saturating_add(u32::from(pair[1].full_advance).saturating_sub(min_ov));
        total_slack = total_slack.saturating_add(max_ov.saturating_sub(min_ov));
        joint_ranges.push((min_ov, max_ov));
    }

    let extra_overlap_needed = max_span.saturating_sub(target).min(total_slack);
    let mut placements = Vec::with_capacity(chosen.len());
    let mut cursor: u32 = 0;

    placements.push(GlyphPartPlacement {
        glyph_id: chosen[0].glyph_id,
        offset: 0,
        full_advance: chosen[0].full_advance,
        is_extender: chosen[0].is_extender(),
    });

    let mut remaining_extra = extra_overlap_needed;
    let mut remaining_slack = total_slack;

    for (idx, &(min_ov, max_ov)) in joint_ranges.iter().enumerate() {
        let slack = max_ov.saturating_sub(min_ov);
        let share = if remaining_slack > 0 {
            ((u64::from(remaining_extra) * u64::from(slack)) / u64::from(remaining_slack)) as u32
        } else {
            0
        };
        let overlap = min_ov.saturating_add(share.min(slack));
        remaining_extra = remaining_extra.saturating_sub(share.min(slack));
        remaining_slack = remaining_slack.saturating_sub(slack);

        let prev_adv = u32::from(chosen[idx].full_advance);
        cursor = cursor.saturating_add(prev_adv.saturating_sub(overlap));
        let part = chosen[idx + 1];
        placements.push(GlyphPartPlacement {
            glyph_id: part.glyph_id,
            offset: cursor,
            full_advance: part.full_advance,
            is_extender: part.is_extender(),
        });
    }

    let total_advance = placements
        .last()
        .map(|p| p.offset.saturating_add(u32::from(p.full_advance)))
        .unwrap_or(0);

    AssembledGlyph {
        parts: placements,
        total_advance,
        italics_correction: asm.italics_correction,
    }
}

// ============================================================================
// Binary Parsing Primitives (Big-Endian OpenType)
// ============================================================================

fn read_u16(data: &[u8], offset: usize) -> Result<u16> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| Hwp2xError::InvalidFormat("MATH table offset overflow".to_string()))?;
    if end > data.len() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "MATH table truncated at offset {offset} (len {})",
            data.len()
        )));
    }
    Ok(u16::from_be_bytes([data[offset], data[offset + 1]]))
}

fn read_i16(data: &[u8], offset: usize) -> Result<i16> {
    Ok(read_u16(data, offset)? as i16)
}

fn read_math_value_record(data: &[u8], offset: usize) -> Result<i16> {
    let val = read_i16(data, offset)?;
    // Skip 2-byte deviceOffset (device tables are legacy pixel hints).
    let _device_offset = read_u16(data, offset + 2)?;
    Ok(val)
}

fn parse_coverage(data: &[u8], offset: usize) -> Result<Vec<u16>> {
    let format = read_u16(data, offset)?;
    match format {
        1 => {
            let count = read_u16(data, offset + 2)? as usize;
            let mut glyphs = Vec::with_capacity(count);
            for i in 0..count {
                glyphs.push(read_u16(data, offset + 4 + i * 2)?);
            }
            Ok(glyphs)
        }
        2 => {
            let range_count = read_u16(data, offset + 2)? as usize;
            let mut pairs: Vec<(u16, u16)> = Vec::new();
            for i in 0..range_count {
                let base = offset + 4 + i * 6;
                let start_gid = read_u16(data, base)?;
                let end_gid = read_u16(data, base + 2)?;
                let start_cov_idx = read_u16(data, base + 4)?;
                if end_gid < start_gid {
                    continue;
                }
                for (delta, gid) in (start_gid..=end_gid).enumerate() {
                    let cov_idx = start_cov_idx.saturating_add(delta as u16);
                    pairs.push((cov_idx, gid));
                }
            }
            pairs.sort_by_key(|&(idx, _)| idx);
            Ok(pairs.into_iter().map(|(_, gid)| gid).collect())
        }
        other => Err(Hwp2xError::InvalidFormat(format!(
            "Unsupported OpenType Coverage format {other}"
        ))),
    }
}

fn parse_math_constants(data: &[u8], offset: usize) -> Result<MathConstants> {
    // 2*i16 + 2*u16 + 51*MathValueRecord(4B) + 1*i16 = 214 bytes
    let end = offset
        .checked_add(214)
        .ok_or_else(|| Hwp2xError::InvalidFormat("MathConstants offset overflow".to_string()))?;
    if end > data.len() {
        return Err(Hwp2xError::InvalidFormat(
            "OpenType MathConstants subtable truncated (requires 214 bytes)".to_string(),
        ));
    }

    let mut cur = offset;
    let script_percent_scale_down = read_i16(data, cur)?;
    cur += 2;
    let script_script_percent_scale_down = read_i16(data, cur)?;
    cur += 2;
    let delimited_sub_formula_min_height = read_u16(data, cur)?;
    cur += 2;
    let display_operator_min_height = read_u16(data, cur)?;
    cur += 2;

    let mut mvr = || -> Result<i16> {
        let v = read_math_value_record(data, cur)?;
        cur += 4;
        Ok(v)
    };

    let math_leading = mvr()?;
    let axis_height = mvr()?;
    let accent_base_height = mvr()?;
    let flattened_accent_base_height = mvr()?;
    let subscript_shift_down = mvr()?;
    let subscript_top_max = mvr()?;
    let subscript_baseline_drop_min = mvr()?;
    let superscript_shift_up = mvr()?;
    let superscript_shift_up_cramped = mvr()?;
    let superscript_bottom_min = mvr()?;
    let superscript_baseline_drop_max = mvr()?;
    let sub_superscript_gap_min = mvr()?;
    let superscript_bottom_max_with_subscript = mvr()?;
    let space_after_script = mvr()?;
    let upper_limit_gap_min = mvr()?;
    let upper_limit_baseline_rise_min = mvr()?;
    let lower_limit_gap_min = mvr()?;
    let lower_limit_baseline_drop_min = mvr()?;
    let stack_top_shift_up = mvr()?;
    let stack_top_display_style_shift_up = mvr()?;
    let stack_bottom_shift_down = mvr()?;
    let stack_bottom_display_style_shift_down = mvr()?;
    let stack_gap_min = mvr()?;
    let stack_display_style_gap_min = mvr()?;
    let stretch_stack_top_shift_up = mvr()?;
    let stretch_stack_bottom_shift_down = mvr()?;
    let stretch_stack_gap_above_min = mvr()?;
    let stretch_stack_gap_below_min = mvr()?;
    let fraction_numerator_shift_up = mvr()?;
    let fraction_numerator_display_style_shift_up = mvr()?;
    let fraction_denominator_shift_down = mvr()?;
    let fraction_denominator_display_style_shift_down = mvr()?;
    let fraction_numerator_gap_min = mvr()?;
    let fraction_num_display_style_gap_min = mvr()?;
    let fraction_rule_thickness = mvr()?;
    let fraction_denominator_gap_min = mvr()?;
    let fraction_denom_display_style_gap_min = mvr()?;
    let skewed_fraction_horizontal_gap = mvr()?;
    let skewed_fraction_vertical_gap = mvr()?;
    let overbar_vertical_gap = mvr()?;
    let overbar_rule_thickness = mvr()?;
    let overbar_extra_ascender = mvr()?;
    let underbar_vertical_gap = mvr()?;
    let underbar_rule_thickness = mvr()?;
    let underbar_extra_descender = mvr()?;
    let radical_vertical_gap = mvr()?;
    let radical_display_style_vertical_gap = mvr()?;
    let radical_rule_thickness = mvr()?;
    let radical_extra_ascender = mvr()?;
    let radical_kern_before_degree = mvr()?;
    let radical_kern_after_degree = mvr()?;

    let radical_degree_bottom_raise_percent = read_i16(data, cur)?;

    Ok(MathConstants {
        script_percent_scale_down,
        script_script_percent_scale_down,
        delimited_sub_formula_min_height,
        display_operator_min_height,
        math_leading,
        axis_height,
        accent_base_height,
        flattened_accent_base_height,
        subscript_shift_down,
        subscript_top_max,
        subscript_baseline_drop_min,
        superscript_shift_up,
        superscript_shift_up_cramped,
        superscript_bottom_min,
        superscript_baseline_drop_max,
        sub_superscript_gap_min,
        superscript_bottom_max_with_subscript,
        space_after_script,
        upper_limit_gap_min,
        upper_limit_baseline_rise_min,
        lower_limit_gap_min,
        lower_limit_baseline_drop_min,
        stack_top_shift_up,
        stack_top_display_style_shift_up,
        stack_bottom_shift_down,
        stack_bottom_display_style_shift_down,
        stack_gap_min,
        stack_display_style_gap_min,
        stretch_stack_top_shift_up,
        stretch_stack_bottom_shift_down,
        stretch_stack_gap_above_min,
        stretch_stack_gap_below_min,
        fraction_numerator_shift_up,
        fraction_numerator_display_style_shift_up,
        fraction_denominator_shift_down,
        fraction_denominator_display_style_shift_down,
        fraction_numerator_gap_min,
        fraction_num_display_style_gap_min,
        fraction_rule_thickness,
        fraction_denominator_gap_min,
        fraction_denom_display_style_gap_min,
        skewed_fraction_horizontal_gap,
        skewed_fraction_vertical_gap,
        overbar_vertical_gap,
        overbar_rule_thickness,
        overbar_extra_ascender,
        underbar_vertical_gap,
        underbar_rule_thickness,
        underbar_extra_descender,
        radical_vertical_gap,
        radical_display_style_vertical_gap,
        radical_rule_thickness,
        radical_extra_ascender,
        radical_kern_before_degree,
        radical_kern_after_degree,
        radical_degree_bottom_raise_percent,
    })
}

fn parse_math_glyph_info(data: &[u8], offset: usize) -> Result<MathGlyphInfo> {
    let italics_off = read_u16(data, offset)? as usize;
    let accent_off = read_u16(data, offset + 2)? as usize;
    let ext_shape_off = read_u16(data, offset + 4)? as usize;
    let kern_off = read_u16(data, offset + 6)? as usize;

    let mut info = MathGlyphInfo::default();

    if italics_off > 0 {
        let base = offset + italics_off;
        let cov_off = read_u16(data, base)? as usize;
        let count = read_u16(data, base + 2)? as usize;
        let glyphs = parse_coverage(data, base + cov_off)?;
        for (i, gid) in glyphs.into_iter().take(count).enumerate() {
            let val = read_math_value_record(data, base + 4 + i * 4)?;
            info.italics_correction.insert(gid, val);
        }
    }

    if accent_off > 0 {
        let base = offset + accent_off;
        let cov_off = read_u16(data, base)? as usize;
        let count = read_u16(data, base + 2)? as usize;
        let glyphs = parse_coverage(data, base + cov_off)?;
        for (i, gid) in glyphs.into_iter().take(count).enumerate() {
            let val = read_math_value_record(data, base + 4 + i * 4)?;
            info.top_accent_attachment.insert(gid, val);
        }
    }

    if ext_shape_off > 0 {
        let glyphs = parse_coverage(data, offset + ext_shape_off)?;
        info.extended_shapes.extend(glyphs);
    }

    if kern_off > 0 {
        let base = offset + kern_off;
        let cov_off = read_u16(data, base)? as usize;
        let count = read_u16(data, base + 2)? as usize;
        let glyphs = parse_coverage(data, base + cov_off)?;
        for (i, gid) in glyphs.into_iter().take(count).enumerate() {
            let rec_off = base + 4 + i * 8;
            let tr = read_u16(data, rec_off)? as usize;
            let tl = read_u16(data, rec_off + 2)? as usize;
            let br = read_u16(data, rec_off + 4)? as usize;
            let bl = read_u16(data, rec_off + 6)? as usize;
            let record = MathKernInfoRecord {
                top_right: if tr > 0 {
                    Some(parse_math_kern(data, base + tr)?)
                } else {
                    None
                },
                top_left: if tl > 0 {
                    Some(parse_math_kern(data, base + tl)?)
                } else {
                    None
                },
                bottom_right: if br > 0 {
                    Some(parse_math_kern(data, base + br)?)
                } else {
                    None
                },
                bottom_left: if bl > 0 {
                    Some(parse_math_kern(data, base + bl)?)
                } else {
                    None
                },
            };
            info.math_kern.insert(gid, record);
        }
    }

    Ok(info)
}

fn parse_math_kern(data: &[u8], offset: usize) -> Result<MathKern> {
    let height_count = read_u16(data, offset)? as usize;
    let mut cur = offset + 2;
    let mut correction_heights = Vec::with_capacity(height_count);
    for _ in 0..height_count {
        correction_heights.push(read_math_value_record(data, cur)?);
        cur += 4;
    }
    let mut kern_values = Vec::with_capacity(height_count + 1);
    for _ in 0..=height_count {
        kern_values.push(read_math_value_record(data, cur)?);
        cur += 4;
    }
    Ok(MathKern {
        correction_heights,
        kern_values,
    })
}

fn parse_math_variants(data: &[u8], offset: usize) -> Result<MathVariants> {
    let min_connector_overlap = read_u16(data, offset)?;
    let vert_cov_off = read_u16(data, offset + 2)? as usize;
    let horiz_cov_off = read_u16(data, offset + 4)? as usize;
    let vert_count = read_u16(data, offset + 6)? as usize;
    let horiz_count = read_u16(data, offset + 8)? as usize;

    let mut vert_constructions = BTreeMap::new();
    let mut horiz_constructions = BTreeMap::new();

    if vert_cov_off > 0 && vert_count > 0 {
        let glyphs = parse_coverage(data, offset + vert_cov_off)?;
        for (i, gid) in glyphs.into_iter().take(vert_count).enumerate() {
            let cons_off = read_u16(data, offset + 10 + i * 2)? as usize;
            if cons_off > 0 {
                let cons = parse_glyph_construction(data, offset + cons_off)?;
                vert_constructions.insert(gid, cons);
            }
        }
    }

    if horiz_cov_off > 0 && horiz_count > 0 {
        let glyphs = parse_coverage(data, offset + horiz_cov_off)?;
        let horiz_array_base = offset + 10 + vert_count * 2;
        for (i, gid) in glyphs.into_iter().take(horiz_count).enumerate() {
            let cons_off = read_u16(data, horiz_array_base + i * 2)? as usize;
            if cons_off > 0 {
                let cons = parse_glyph_construction(data, offset + cons_off)?;
                horiz_constructions.insert(gid, cons);
            }
        }
    }

    Ok(MathVariants {
        min_connector_overlap,
        vert_constructions,
        horiz_constructions,
    })
}

fn parse_glyph_construction(data: &[u8], offset: usize) -> Result<MathGlyphConstruction> {
    let assembly_off = read_u16(data, offset)? as usize;
    let variant_count = read_u16(data, offset + 2)? as usize;
    let mut variants = Vec::with_capacity(variant_count);
    for i in 0..variant_count {
        let base = offset + 4 + i * 4;
        variants.push(MathGlyphVariantRecord {
            variant_glyph: read_u16(data, base)?,
            advance_measurement: read_u16(data, base + 2)?,
        });
    }
    let assembly = if assembly_off > 0 {
        Some(parse_glyph_assembly(data, offset + assembly_off)?)
    } else {
        None
    };
    Ok(MathGlyphConstruction { variants, assembly })
}

fn parse_glyph_assembly(data: &[u8], offset: usize) -> Result<GlyphAssembly> {
    let italics_correction = read_math_value_record(data, offset)?;
    let part_count = read_u16(data, offset + 4)? as usize;
    let mut parts = Vec::with_capacity(part_count);
    for i in 0..part_count {
        let base = offset + 6 + i * 10;
        parts.push(GlyphPartRecord {
            glyph_id: read_u16(data, base)?,
            start_connector_length: read_u16(data, base + 2)?,
            end_connector_length: read_u16(data, base + 4)?,
            full_advance: read_u16(data, base + 6)?,
            part_flags: read_u16(data, base + 8)?,
        });
    }
    Ok(GlyphAssembly {
        italics_correction,
        parts,
    })
}

// ============================================================================
// Binary Serializer (Spec-Compliant OpenType MATH v1.0 Encoder)
// ============================================================================

fn push_u16(buf: &mut Vec<u8>, v: u16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_i16(buf: &mut Vec<u8>, v: i16) {
    buf.extend_from_slice(&v.to_be_bytes());
}

fn push_mvr(buf: &mut Vec<u8>, v: i16) {
    push_i16(buf, v);
    push_u16(buf, 0);
}

fn encode_coverage_format1(glyphs: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + glyphs.len() * 2);
    push_u16(&mut out, 1);
    push_u16(&mut out, glyphs.len() as u16);
    for &g in glyphs {
        push_u16(&mut out, g);
    }
    out
}

fn encode_math_constants(c: &MathConstants) -> Vec<u8> {
    let mut out = Vec::with_capacity(214);
    push_i16(&mut out, c.script_percent_scale_down);
    push_i16(&mut out, c.script_script_percent_scale_down);
    push_u16(&mut out, c.delimited_sub_formula_min_height);
    push_u16(&mut out, c.display_operator_min_height);
    for v in [
        c.math_leading,
        c.axis_height,
        c.accent_base_height,
        c.flattened_accent_base_height,
        c.subscript_shift_down,
        c.subscript_top_max,
        c.subscript_baseline_drop_min,
        c.superscript_shift_up,
        c.superscript_shift_up_cramped,
        c.superscript_bottom_min,
        c.superscript_baseline_drop_max,
        c.sub_superscript_gap_min,
        c.superscript_bottom_max_with_subscript,
        c.space_after_script,
        c.upper_limit_gap_min,
        c.upper_limit_baseline_rise_min,
        c.lower_limit_gap_min,
        c.lower_limit_baseline_drop_min,
        c.stack_top_shift_up,
        c.stack_top_display_style_shift_up,
        c.stack_bottom_shift_down,
        c.stack_bottom_display_style_shift_down,
        c.stack_gap_min,
        c.stack_display_style_gap_min,
        c.stretch_stack_top_shift_up,
        c.stretch_stack_bottom_shift_down,
        c.stretch_stack_gap_above_min,
        c.stretch_stack_gap_below_min,
        c.fraction_numerator_shift_up,
        c.fraction_numerator_display_style_shift_up,
        c.fraction_denominator_shift_down,
        c.fraction_denominator_display_style_shift_down,
        c.fraction_numerator_gap_min,
        c.fraction_num_display_style_gap_min,
        c.fraction_rule_thickness,
        c.fraction_denominator_gap_min,
        c.fraction_denom_display_style_gap_min,
        c.skewed_fraction_horizontal_gap,
        c.skewed_fraction_vertical_gap,
        c.overbar_vertical_gap,
        c.overbar_rule_thickness,
        c.overbar_extra_ascender,
        c.underbar_vertical_gap,
        c.underbar_rule_thickness,
        c.underbar_extra_descender,
        c.radical_vertical_gap,
        c.radical_display_style_vertical_gap,
        c.radical_rule_thickness,
        c.radical_extra_ascender,
        c.radical_kern_before_degree,
        c.radical_kern_after_degree,
    ] {
        push_mvr(&mut out, v);
    }
    push_i16(&mut out, c.radical_degree_bottom_raise_percent);
    out
}

fn encode_value_map_subtable(map: &BTreeMap<u16, i16>) -> Vec<u8> {
    let glyphs: Vec<u16> = map.keys().copied().collect();
    let cov = encode_coverage_format1(&glyphs);
    let cov_off = (4 + glyphs.len() * 4) as u16;
    let mut out = Vec::with_capacity(cov_off as usize + cov.len());
    push_u16(&mut out, cov_off);
    push_u16(&mut out, glyphs.len() as u16);
    for &val in map.values() {
        push_mvr(&mut out, val);
    }
    out.extend_from_slice(&cov);
    out
}

fn encode_math_kern(k: &MathKern) -> Vec<u8> {
    let mut out = Vec::new();
    push_u16(&mut out, k.correction_heights.len() as u16);
    for &h in &k.correction_heights {
        push_mvr(&mut out, h);
    }
    for &v in &k.kern_values {
        push_mvr(&mut out, v);
    }
    out
}

fn encode_math_kern_info(map: &BTreeMap<u16, MathKernInfoRecord>) -> Vec<u8> {
    let glyphs: Vec<u16> = map.keys().copied().collect();
    let cov = encode_coverage_format1(&glyphs);
    let header_len = 4 + glyphs.len() * 8;
    let cov_off = header_len as u16;
    let mut body = Vec::new();
    body.extend_from_slice(&cov);

    let mut records_bytes = Vec::with_capacity(glyphs.len() * 8);
    for rec in map.values() {
        for maybe_kern in [
            &rec.top_right,
            &rec.top_left,
            &rec.bottom_right,
            &rec.bottom_left,
        ] {
            if let Some(k) = maybe_kern {
                let off = (header_len + body.len()) as u16;
                push_u16(&mut records_bytes, off);
                body.extend_from_slice(&encode_math_kern(k));
            } else {
                push_u16(&mut records_bytes, 0);
            }
        }
    }

    let mut out = Vec::with_capacity(header_len + body.len());
    push_u16(&mut out, cov_off);
    push_u16(&mut out, glyphs.len() as u16);
    out.extend_from_slice(&records_bytes);
    out.extend_from_slice(&body);
    out
}

fn encode_math_glyph_info(info: &MathGlyphInfo) -> Vec<u8> {
    let mut body = Vec::new();
    let header_len = 8usize;

    let italics_off = if !info.italics_correction.is_empty() {
        let off = (header_len + body.len()) as u16;
        body.extend_from_slice(&encode_value_map_subtable(&info.italics_correction));
        off
    } else {
        0
    };
    let accent_off = if !info.top_accent_attachment.is_empty() {
        let off = (header_len + body.len()) as u16;
        body.extend_from_slice(&encode_value_map_subtable(&info.top_accent_attachment));
        off
    } else {
        0
    };
    let ext_off = if !info.extended_shapes.is_empty() {
        let off = (header_len + body.len()) as u16;
        let glyphs: Vec<u16> = info.extended_shapes.iter().copied().collect();
        body.extend_from_slice(&encode_coverage_format1(&glyphs));
        off
    } else {
        0
    };
    let kern_off = if !info.math_kern.is_empty() {
        let off = (header_len + body.len()) as u16;
        body.extend_from_slice(&encode_math_kern_info(&info.math_kern));
        off
    } else {
        0
    };

    let mut out = Vec::with_capacity(header_len + body.len());
    push_u16(&mut out, italics_off);
    push_u16(&mut out, accent_off);
    push_u16(&mut out, ext_off);
    push_u16(&mut out, kern_off);
    out.extend_from_slice(&body);
    out
}

fn encode_glyph_construction(cons: &MathGlyphConstruction) -> Vec<u8> {
    let header_len = 4 + cons.variants.len() * 4;
    let asm_off = if cons.assembly.is_some() {
        header_len as u16
    } else {
        0
    };
    let mut out = Vec::new();
    push_u16(&mut out, asm_off);
    push_u16(&mut out, cons.variants.len() as u16);
    for v in &cons.variants {
        push_u16(&mut out, v.variant_glyph);
        push_u16(&mut out, v.advance_measurement);
    }
    if let Some(ref asm) = cons.assembly {
        push_mvr(&mut out, asm.italics_correction);
        push_u16(&mut out, asm.parts.len() as u16);
        for p in &asm.parts {
            push_u16(&mut out, p.glyph_id);
            push_u16(&mut out, p.start_connector_length);
            push_u16(&mut out, p.end_connector_length);
            push_u16(&mut out, p.full_advance);
            push_u16(&mut out, p.part_flags);
        }
    }
    out
}

fn encode_math_variants(v: &MathVariants) -> Vec<u8> {
    let vert_glyphs: Vec<u16> = v.vert_constructions.keys().copied().collect();
    let horiz_glyphs: Vec<u16> = v.horiz_constructions.keys().copied().collect();

    let header_len = 10 + (vert_glyphs.len() + horiz_glyphs.len()) * 2;
    let mut body = Vec::new();

    let vert_cov_off = if !vert_glyphs.is_empty() {
        let off = (header_len + body.len()) as u16;
        body.extend_from_slice(&encode_coverage_format1(&vert_glyphs));
        off
    } else {
        0
    };
    let horiz_cov_off = if !horiz_glyphs.is_empty() {
        let off = (header_len + body.len()) as u16;
        body.extend_from_slice(&encode_coverage_format1(&horiz_glyphs));
        off
    } else {
        0
    };

    let mut vert_offsets = Vec::with_capacity(vert_glyphs.len());
    for cons in v.vert_constructions.values() {
        let off = (header_len + body.len()) as u16;
        vert_offsets.push(off);
        body.extend_from_slice(&encode_glyph_construction(cons));
    }

    let mut horiz_offsets = Vec::with_capacity(horiz_glyphs.len());
    for cons in v.horiz_constructions.values() {
        let off = (header_len + body.len()) as u16;
        horiz_offsets.push(off);
        body.extend_from_slice(&encode_glyph_construction(cons));
    }

    let mut out = Vec::with_capacity(header_len + body.len());
    push_u16(&mut out, v.min_connector_overlap);
    push_u16(&mut out, vert_cov_off);
    push_u16(&mut out, horiz_cov_off);
    push_u16(&mut out, vert_glyphs.len() as u16);
    push_u16(&mut out, horiz_glyphs.len() as u16);
    for off in vert_offsets {
        push_u16(&mut out, off);
    }
    for off in horiz_offsets {
        push_u16(&mut out, off);
    }
    out.extend_from_slice(&body);
    out
}

fn encode_math_table(table: &MathTable) -> Vec<u8> {
    let constants_bytes = encode_math_constants(&table.constants);
    let glyph_info_bytes = encode_math_glyph_info(&table.glyph_info);
    let variants_bytes = encode_math_variants(&table.variants);

    let constants_off = 10u16;
    let glyph_info_off = constants_off + constants_bytes.len() as u16;
    let variants_off = glyph_info_off + glyph_info_bytes.len() as u16;

    let mut out = Vec::with_capacity(variants_off as usize + variants_bytes.len());
    push_u16(&mut out, table.major_version);
    push_u16(&mut out, table.minor_version);
    push_u16(&mut out, constants_off);
    push_u16(&mut out, glyph_info_off);
    push_u16(&mut out, variants_off);
    out.extend_from_slice(&constants_bytes);
    out.extend_from_slice(&glyph_info_bytes);
    out.extend_from_slice(&variants_bytes);
    out
}

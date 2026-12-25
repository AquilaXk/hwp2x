//! OpenType Complex Script Shaper (`complex_pro`, Wave 20):
//! - [`use_engine`]: Pure-Rust OpenType Universal Shaping Engine (USE) syllable classifier,
//!   state machine, dotted-circle (`U+25CC`) recovery, canonical mark reordering, and feature masking
//! - [`indic_sea`]: Indic (9 scripts), Southeast Asian (Thai, Lao, Myanmar, Khmer), and
//!   Old Hangul Jamo (`ljmo`/`vjmo`/`tjmo`) syllable reordering & decomposition engine
//! - [`gpos_anchors`]: Binary OpenType `GPOS` LookupTypes 1–9 evaluator (Cursive LTR/RTL chains,
//!   Mark-to-Base, component-indexed Mark-to-Ligature, recursive Mark-to-Mark stacking, Context &
//!   Chaining Context, Anchor Formats 1/2/3, `Device`/`VariationIndex` deltas, `GDEF` v1.0–v1.3)
//! - [`math_assembly`]: OpenType `MATH` Horizontal & Vertical Extensible Glyph Assembler
//!   (`MathConstants`, `MathGlyphInfo`, `MathVariants`, discrete variants & multi-part extenders)

pub mod gpos_anchors;
pub mod indic_sea;
pub mod math_assembly;
pub mod use_engine;

#[cfg(test)]
mod tests;

pub use gpos_anchors::{
    AnchorEvalContext, AnchorTable, AttachType, DEVICE_FORMAT_VARIATION_INDEX, DeviceTable,
    GdefContext, GposAnchorEvaluator, GposAnchorStats, propagate_attachment_chains,
};
pub use indic_sea::{
    BasePosition, HangulJamoClass, HangulJamoReport, IndicCategory, IndicMatraPosition,
    IndicScript, IndicScriptConfig, IndicShapingReport, IndicSyllableSpan, IndicSyllableType,
    KhmerCategory, MyanmarCategory, RephMode, RephPosition, SeaShapingReport, ThaiLaoClass,
    classify_hangul_jamo, classify_indic_char, classify_khmer_char, classify_myanmar_char,
    classify_thai_lao_char, decompose_indic_split_vowel, decompose_khmer_split_vowel,
    decompose_modern_hangul, detect_indic_script, indic_script_from_tag,
    shape_hangul_jamo_sequence, shape_indic_sequence, shape_khmer_sequence, shape_myanmar_sequence,
    shape_thai_lao_sequence,
};
pub use math_assembly::{
    AssembledMathGlyph, AssembledPart, GlyphAssembly, GlyphPartRecord, MATH_PART_FLAG_EXTENDER,
    MathAxis, MathConstants, MathGlyphAssembler, MathGlyphConstruction, MathGlyphVariantRecord,
    MathKernCorner, MathTable, MathValueRecord, MathVariantsTable,
};
pub use use_engine::{
    USE_FLAG_IS_MARK, USE_FLAG_NONE, USE_FLAG_SPLIT_VOWEL, UseCategory, UseCharInfo, UsePosition,
    UseShapingReport, UseSyllableSpan, UseSyllableType, annotate_use_categories,
    assign_use_feature_masks, classify_use_char, decompose_use_vowel, expand_use_split_vowels,
    insert_use_dotted_circles, reorder_use_syllables, segment_use_syllables, shape_use_sequence,
};

use super::buffer::{
    GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_IS_SPACE, GLYPH_FLAG_RTL,
    ShapedGlyphBuffer,
};
use super::gdef::GlyphClass;
use super::gsub::WorkGlyph;
use super::{Direction, ShaperFace, ShapingOptions};

/// Unicode Dotted Circle (`U+25CC`) inserted for malformed / broken complex clusters.
pub const DOTTED_CIRCLE: char = '\u{25CC}';

// ============================================================================
// 1. 64-Bit OpenType Complex Feature Bitmask Constants
// ============================================================================

pub const FEAT_LOCL: u64 = 1 << 0;
pub const FEAT_CCMP: u64 = 1 << 1;
pub const FEAT_NUKT: u64 = 1 << 2;
pub const FEAT_AKHN: u64 = 1 << 3;
pub const FEAT_RPHF: u64 = 1 << 4;
pub const FEAT_RKRF: u64 = 1 << 5;
pub const FEAT_PREF: u64 = 1 << 6;
pub const FEAT_BLWF: u64 = 1 << 7;
pub const FEAT_ABVF: u64 = 1 << 8;
pub const FEAT_HALF: u64 = 1 << 9;
pub const FEAT_PSTF: u64 = 1 << 10;
pub const FEAT_VATU: u64 = 1 << 11;
pub const FEAT_CJCT: u64 = 1 << 12;
pub const FEAT_CFAR: u64 = 1 << 13;
pub const FEAT_INIT: u64 = 1 << 14;
pub const FEAT_MEDI: u64 = 1 << 15;
pub const FEAT_FINA: u64 = 1 << 16;
pub const FEAT_ISOL: u64 = 1 << 17;
pub const FEAT_PRES: u64 = 1 << 18;
pub const FEAT_ABVS: u64 = 1 << 19;
pub const FEAT_BLWS: u64 = 1 << 20;
pub const FEAT_PSTS: u64 = 1 << 21;
pub const FEAT_HALN: u64 = 1 << 22;
pub const FEAT_CALT: u64 = 1 << 23;
pub const FEAT_CLIG: u64 = 1 << 24;
pub const FEAT_LIGA: u64 = 1 << 25;
pub const FEAT_RLIG: u64 = 1 << 26;
pub const FEAT_LJMO: u64 = 1 << 27;
pub const FEAT_VJMO: u64 = 1 << 28;
pub const FEAT_TJMO: u64 = 1 << 29;
pub const FEAT_DIST: u64 = 1 << 30;
pub const FEAT_ABVM: u64 = 1 << 31;
pub const FEAT_BLWM: u64 = 1 << 32;
pub const FEAT_MARK: u64 = 1 << 33;
pub const FEAT_MKMK: u64 = 1 << 34;
pub const FEAT_CURS: u64 = 1 << 35;
pub const FEAT_KERN: u64 = 1 << 36;
pub const FEAT_SSTY: u64 = 1 << 37;
pub const FEAT_MED2: u64 = 1 << 38;
pub const FEAT_FIN2: u64 = 1 << 39;
pub const FEAT_FIN3: u64 = 1 << 40;
pub const FEAT_STCH: u64 = 1 << 41;

/// Map a 4-byte OpenType feature tag to its corresponding `FEAT_*` bitmask, if recognized.
pub const fn feature_tag_to_mask(tag: [u8; 4]) -> u64 {
    match &tag {
        b"locl" => FEAT_LOCL,
        b"ccmp" => FEAT_CCMP,
        b"nukt" => FEAT_NUKT,
        b"akhn" => FEAT_AKHN,
        b"rphf" => FEAT_RPHF,
        b"rkrf" => FEAT_RKRF,
        b"pref" => FEAT_PREF,
        b"blwf" => FEAT_BLWF,
        b"abvf" => FEAT_ABVF,
        b"half" => FEAT_HALF,
        b"pstf" => FEAT_PSTF,
        b"vatu" => FEAT_VATU,
        b"cjct" => FEAT_CJCT,
        b"cfar" => FEAT_CFAR,
        b"init" => FEAT_INIT,
        b"medi" => FEAT_MEDI,
        b"fina" => FEAT_FINA,
        b"isol" => FEAT_ISOL,
        b"pres" => FEAT_PRES,
        b"abvs" => FEAT_ABVS,
        b"blws" => FEAT_BLWS,
        b"psts" => FEAT_PSTS,
        b"haln" => FEAT_HALN,
        b"calt" => FEAT_CALT,
        b"clig" => FEAT_CLIG,
        b"liga" => FEAT_LIGA,
        b"rlig" => FEAT_RLIG,
        b"ljmo" => FEAT_LJMO,
        b"vjmo" => FEAT_VJMO,
        b"tjmo" => FEAT_TJMO,
        b"dist" => FEAT_DIST,
        b"abvm" => FEAT_ABVM,
        b"blwm" => FEAT_BLWM,
        b"mark" => FEAT_MARK,
        b"mkmk" => FEAT_MKMK,
        b"curs" => FEAT_CURS,
        b"kern" => FEAT_KERN,
        b"ssty" => FEAT_SSTY,
        b"med2" => FEAT_MED2,
        b"fin2" => FEAT_FIN2,
        b"fin3" => FEAT_FIN3,
        b"stch" => FEAT_STCH,
        _ => 0,
    }
}

/// Ordered table of `(mask_bit, opentype_tag)` used to extract OpenType feature tag lists.
const FEATURE_MASK_TABLE: &[(u64, [u8; 4])] = &[
    (FEAT_LOCL, *b"locl"),
    (FEAT_CCMP, *b"ccmp"),
    (FEAT_NUKT, *b"nukt"),
    (FEAT_AKHN, *b"akhn"),
    (FEAT_RPHF, *b"rphf"),
    (FEAT_RKRF, *b"rkrf"),
    (FEAT_PREF, *b"pref"),
    (FEAT_BLWF, *b"blwf"),
    (FEAT_ABVF, *b"abvf"),
    (FEAT_HALF, *b"half"),
    (FEAT_PSTF, *b"pstf"),
    (FEAT_VATU, *b"vatu"),
    (FEAT_CJCT, *b"cjct"),
    (FEAT_CFAR, *b"cfar"),
    (FEAT_ISOL, *b"isol"),
    (FEAT_INIT, *b"init"),
    (FEAT_MEDI, *b"medi"),
    (FEAT_MED2, *b"med2"),
    (FEAT_FINA, *b"fina"),
    (FEAT_FIN2, *b"fin2"),
    (FEAT_FIN3, *b"fin3"),
    (FEAT_LJMO, *b"ljmo"),
    (FEAT_VJMO, *b"vjmo"),
    (FEAT_TJMO, *b"tjmo"),
    (FEAT_PRES, *b"pres"),
    (FEAT_ABVS, *b"abvs"),
    (FEAT_BLWS, *b"blws"),
    (FEAT_PSTS, *b"psts"),
    (FEAT_HALN, *b"haln"),
    (FEAT_RLIG, *b"rlig"),
    (FEAT_CALT, *b"calt"),
    (FEAT_LIGA, *b"liga"),
    (FEAT_CLIG, *b"clig"),
    (FEAT_SSTY, *b"ssty"),
    (FEAT_STCH, *b"stch"),
    (FEAT_CURS, *b"curs"),
    (FEAT_DIST, *b"dist"),
    (FEAT_ABVM, *b"abvm"),
    (FEAT_BLWM, *b"blwm"),
    (FEAT_MARK, *b"mark"),
    (FEAT_MKMK, *b"mkmk"),
    (FEAT_KERN, *b"kern"),
];

/// Collect all OpenType 4-byte feature tags whose bit is set in `mask`.
pub fn feature_mask_to_tags(mask: u64) -> Vec<[u8; 4]> {
    let mut tags = Vec::new();
    for &(bit, tag) in FEATURE_MASK_TABLE {
        if (mask & bit) != 0 {
            tags.push(tag);
        }
    }
    tags
}

// ============================================================================
// 2. Unified Script Router, Shaping Stages & Complex Glyph Item
// ============================================================================

/// Unified complex script shaper route selected by [`ComplexScriptEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ComplexScriptRouter {
    /// Dedicated 9-script Indic engine (Devanagari, Bengali, Gurmukhi, Gujarati, Oriya,
    /// Tamil, Telugu, Kannada, Malayalam).
    Indic(IndicScript),
    /// Universal Shaping Engine (Tibetan, Sinhala, Balinese, Javanese, Sundanese, Batak,
    /// Lepcha, Limbu, Buginese, Tai Tham, Cham, Meetei Mayek, Chakma, Grantha, Siddham, etc.).
    Use,
    /// Khmer (`khmr`) shaper with `Coeng + Ro` `pref` and split vowel decomposition.
    Khmer,
    /// Myanmar (`mym2`) shaper with Kinzi, pre-base vowel, and medial Ra reordering.
    Myanmar,
    /// Thai (`thai`) & Lao (`lao `) shaper with `SARA AM` / `AM` decomposition and tone reordering.
    ThaiLao,
    /// Old Hangul Conjoining Jamo (`ljmo`/`vjmo`/`tjmo`) & Bangjeom tone shaper.
    HangulJamo,
    /// Arabic, Syriac, N'Ko, and Mandaic cursive joining (`isol`/`init`/`medi`/`fina` + `curs`).
    ArabicCursive,
    /// OpenType `MATH` horizontal & vertical extensible glyph assembly route.
    MathAssembly,
    /// Standard OpenType default route (Latin, Greek, Cyrillic, CJK, Hebrew, etc.).
    #[default]
    Default,
}

/// Ordered execution stages within a [`ComplexShapingPlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShapingStage {
    NormalizeAndDecompose,
    SyllableSegmentation,
    DottedCircleInsertion,
    InitialReordering,
    FeatureMasking,
    GsubBasicForms,
    GsubConjunctAndLigature,
    FinalReordering,
    GsubPresentation,
    GposAnchorAndCursive,
    MathExtensibleAssembly,
    BufferEmission,
}

/// Rich working glyph item carried through every stage of the complex shaping pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComplexGlyphItem {
    pub codepoint: char,
    pub gid: u16,
    pub cluster: u32,
    pub original_index: u32,
    pub syllable_id: u32,
    pub syllable_kind: u8,
    pub category: u8,
    pub position: u8,
    pub feature_mask: u64,
    pub x_advance: i32,
    pub y_advance: i32,
    pub x_offset: i32,
    pub y_offset: i32,
    pub flags: u16,
    pub lig_id: u16,
    pub lig_comp: u8,
    pub attach_type: AttachType,
    pub attach_chain: i16,
    pub is_dotted_circle: bool,
    pub is_decomposed: bool,
}

impl ComplexGlyphItem {
    /// Create a fresh [`ComplexGlyphItem`] for a source codepoint and GID.
    #[inline]
    pub fn new(codepoint: char, gid: u16, cluster: u32, original_index: u32) -> Self {
        let mut flags = GLYPH_FLAG_CLUSTER_START;
        if codepoint.is_whitespace() {
            flags |= GLYPH_FLAG_IS_SPACE;
        }
        Self {
            codepoint,
            gid,
            cluster,
            original_index,
            syllable_id: 0,
            syllable_kind: 0,
            category: 0,
            position: 0,
            feature_mask: 0,
            x_advance: 0,
            y_advance: 0,
            x_offset: 0,
            y_offset: 0,
            flags,
            lig_id: 0,
            lig_comp: 0,
            attach_type: AttachType::None,
            attach_chain: 0,
            is_dotted_circle: codepoint == DOTTED_CIRCLE,
            is_decomposed: false,
        }
    }

    /// Create a synthetic dotted-circle (`U+25CC`) glyph item for broken cluster recovery.
    #[inline]
    pub fn dotted_circle(gid: u16, cluster: u32, original_index: u32) -> Self {
        let mut g = Self::new(DOTTED_CIRCLE, gid, cluster, original_index);
        g.is_dotted_circle = true;
        g
    }

    /// Convert to a [`WorkGlyph`] compatible with the core `GSUB` / `GPOS` engines in `shaping`.
    #[inline]
    pub fn to_work_glyph(&self) -> WorkGlyph {
        let mut wg = WorkGlyph::new(self.gid, self.cluster, self.flags);
        wg.x_advance = self.x_advance;
        wg.y_advance = self.y_advance;
        wg.x_offset = self.x_offset;
        wg.y_offset = self.y_offset;
        wg.feature_mask = (self.feature_mask & 0xFFFF_FFFF) as u32;
        wg.lig_id = self.lig_id;
        wg.lig_comp = self.lig_comp;
        wg
    }

    /// Synchronize fields updated by core `GSUB` back into this [`ComplexGlyphItem`].
    #[inline]
    pub fn apply_work_glyph(&mut self, wg: &WorkGlyph) {
        self.gid = wg.gid;
        self.cluster = wg.cluster;
        self.x_advance = wg.x_advance;
        self.y_advance = wg.y_advance;
        self.x_offset = wg.x_offset;
        self.y_offset = wg.y_offset;
        self.flags = wg.flags;
        self.lig_id = wg.lig_id;
        self.lig_comp = wg.lig_comp;
    }

    /// True if all bits in `mask` are active on this glyph.
    #[inline]
    pub const fn has_feature(&self, mask: u64) -> bool {
        (self.feature_mask & mask) == mask
    }

    /// Enable one or more feature bits on this glyph.
    #[inline]
    pub fn add_feature(&mut self, mask: u64) {
        self.feature_mask |= mask;
    }

    /// Clear one or more feature bits on this glyph.
    #[inline]
    pub fn clear_feature(&mut self, mask: u64) {
        self.feature_mask &= !mask;
    }
}

// ============================================================================
// 3. `ComplexShapingPlan` & `ComplexShapingResult`
// ============================================================================

/// Compiled execution plan specifying script route, stages, feature masks, and GPOS options.
#[derive(Debug, Clone, PartialEq)]
pub struct ComplexShapingPlan {
    pub router: ComplexScriptRouter,
    pub script_tag: [u8; 4],
    pub language_tag: Option<[u8; 4]>,
    pub direction: Direction,
    pub stages: Vec<ShapingStage>,
    pub global_features: u64,
    pub gpos_features: Vec<[u8; 4]>,
    pub insert_dotted_circles: bool,
    pub dotted_circle_gid: u16,
    pub decompose_modern_hangul_before_archaic: bool,
    pub ppem_x: u16,
    pub ppem_y: u16,
    pub variation_coords: Vec<f32>,
}

impl ComplexShapingPlan {
    /// Build a canonical [`ComplexShapingPlan`] tailored to `router`, `script_tag`, and `opts`.
    pub fn for_router(
        router: ComplexScriptRouter,
        script_tag: [u8; 4],
        language_tag: Option<[u8; 4]>,
        opts: &ShapingOptions,
    ) -> Self {
        let direction = if router == ComplexScriptRouter::ArabicCursive {
            Direction::Rtl
        } else {
            opts.direction
        };

        let mut gpos_features = vec![*b"curs", *b"dist", *b"abvm", *b"blwm", *b"mark", *b"mkmk"];
        if opts.use_kerning {
            gpos_features.push(*b"kern");
        }

        let (stages, global_features) = match router {
            ComplexScriptRouter::Indic(_) => (
                vec![
                    ShapingStage::NormalizeAndDecompose,
                    ShapingStage::SyllableSegmentation,
                    ShapingStage::DottedCircleInsertion,
                    ShapingStage::InitialReordering,
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubBasicForms,
                    ShapingStage::GsubConjunctAndLigature,
                    ShapingStage::FinalReordering,
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL
                    | FEAT_CCMP
                    | FEAT_NUKT
                    | FEAT_AKHN
                    | FEAT_PRES
                    | FEAT_ABVS
                    | FEAT_BLWS
                    | FEAT_PSTS
                    | FEAT_HALN
                    | FEAT_DIST
                    | FEAT_ABVM
                    | FEAT_BLWM,
            ),
            ComplexScriptRouter::Use => (
                vec![
                    ShapingStage::NormalizeAndDecompose,
                    ShapingStage::SyllableSegmentation,
                    ShapingStage::DottedCircleInsertion,
                    ShapingStage::InitialReordering,
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubBasicForms,
                    ShapingStage::GsubConjunctAndLigature,
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL
                    | FEAT_CCMP
                    | FEAT_PRES
                    | FEAT_ABVS
                    | FEAT_BLWS
                    | FEAT_PSTS
                    | FEAT_HALN
                    | FEAT_DIST
                    | FEAT_ABVM
                    | FEAT_BLWM,
            ),
            ComplexScriptRouter::Khmer | ComplexScriptRouter::Myanmar => (
                vec![
                    ShapingStage::NormalizeAndDecompose,
                    ShapingStage::SyllableSegmentation,
                    ShapingStage::DottedCircleInsertion,
                    ShapingStage::InitialReordering,
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubBasicForms,
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL | FEAT_CCMP | FEAT_PRES | FEAT_ABVS | FEAT_BLWS | FEAT_PSTS | FEAT_DIST,
            ),
            ComplexScriptRouter::ThaiLao => (
                vec![
                    ShapingStage::NormalizeAndDecompose,
                    ShapingStage::SyllableSegmentation,
                    ShapingStage::DottedCircleInsertion,
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL | FEAT_CCMP | FEAT_MARK | FEAT_MKMK,
            ),
            ComplexScriptRouter::HangulJamo => (
                vec![
                    ShapingStage::NormalizeAndDecompose,
                    ShapingStage::SyllableSegmentation,
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubBasicForms,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL | FEAT_CCMP | FEAT_LJMO | FEAT_VJMO | FEAT_TJMO,
            ),
            ComplexScriptRouter::ArabicCursive => (
                vec![
                    ShapingStage::FeatureMasking,
                    ShapingStage::GsubBasicForms,
                    ShapingStage::GsubConjunctAndLigature,
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL
                    | FEAT_CCMP
                    | FEAT_RLIG
                    | FEAT_CALT
                    | FEAT_LIGA
                    | FEAT_CURS
                    | FEAT_MARK
                    | FEAT_MKMK,
            ),
            ComplexScriptRouter::MathAssembly => (
                vec![
                    ShapingStage::MathExtensibleAssembly,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_SSTY | FEAT_CCMP,
            ),
            ComplexScriptRouter::Default => (
                vec![
                    ShapingStage::GsubPresentation,
                    ShapingStage::GposAnchorAndCursive,
                    ShapingStage::BufferEmission,
                ],
                FEAT_LOCL | FEAT_CCMP | FEAT_CALT | FEAT_LIGA | FEAT_CLIG | FEAT_MARK | FEAT_MKMK,
            ),
        };

        let ppem = opts.font_size_px.clamp(0.0, 4096.0).round() as u16;
        Self {
            router,
            script_tag,
            language_tag,
            direction,
            stages,
            global_features,
            gpos_features,
            insert_dotted_circles: true,
            dotted_circle_gid: 0,
            decompose_modern_hangul_before_archaic: false,
            ppem_x: ppem,
            ppem_y: ppem,
            variation_coords: Vec::new(),
        }
    }
}

/// Complete output of [`ComplexScriptEngine::shape_complex`], including the shaped
/// [`ComplexGlyphItem`] list, final 64-byte aligned [`ShapedGlyphBuffer`], and telemetry.
#[derive(Debug, Clone)]
pub struct ComplexShapingResult {
    pub glyphs: Vec<ComplexGlyphItem>,
    pub buffer: ShapedGlyphBuffer,
    pub router: ComplexScriptRouter,
    pub script_tag: [u8; 4],
    pub direction: Direction,
    pub syllable_count: usize,
    pub dotted_circles_inserted: usize,
    pub decomposed_count: usize,
    pub reordered_glyphs: usize,
    pub gpos_stats: GposAnchorStats,
    pub stages_executed: Vec<ShapingStage>,
}

impl ComplexShapingResult {
    /// Emit `self.glyphs` into a reusable [`ShapedGlyphBuffer`] (with RTL visual reversal).
    pub fn emit_to_buffer(&self, units_per_em: u16, out: &mut ShapedGlyphBuffer) {
        emit_complex_items_to_buffer(&self.glyphs, units_per_em, self.direction, out);
    }
}

/// Emit a slice of [`ComplexGlyphItem`] directly into a 64-byte aligned [`ShapedGlyphBuffer`].
pub fn emit_complex_items_to_buffer(
    items: &[ComplexGlyphItem],
    units_per_em: u16,
    direction: Direction,
    out: &mut ShapedGlyphBuffer,
) {
    out.clear();
    out.units_per_em = units_per_em;
    out.reserve(items.len());
    let rtl_flag = if direction == Direction::Rtl {
        GLYPH_FLAG_RTL
    } else {
        0
    };
    for g in items {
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
    if direction == Direction::Rtl && out.len() > 1 {
        out.reverse_range(0, out.len());
    }
}

// ============================================================================
// 4. Arabic / Syriac / N'Ko / Mandaic Cursive Joining Engine
// ============================================================================

/// Unicode ArabicShaping.txt joining types (`U`, `R`, `L`, `D`, `C`, `T`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ArabicJoiningClass {
    NonJoining = 0,   // U
    RightJoining = 1, // R
    LeftJoining = 2,  // L
    DualJoining = 3,  // D
    JoinCausing = 4,  // C (Tatweel U+0640, ZWJ U+200D)
    Transparent = 5,  // T (combining marks, harakat)
}

/// Classify a Unicode character into its [`ArabicJoiningClass`] across Arabic, Syriac,
/// N'Ko, and Mandaic blocks.
pub const fn classify_arabic_joining(ch: char) -> ArabicJoiningClass {
    let cp = ch as u32;
    match cp {
        // Join-causing: Tatweel / Kashida, ZWJ, N'Ko Lajanyalan
        0x0640 | 0x07FA | 0x200D => ArabicJoiningClass::JoinCausing,
        // Transparent combining marks (Arabic harakat, Syriac points, N'Ko tones, ZWNJ excluded)
        0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0711
        | 0x0730..=0x074A
        | 0x07EB..=0x07F3
        | 0x0859..=0x085B => ArabicJoiningClass::Transparent,
        // Right-joining Arabic & Syriac letters (Alef, Dal, Thal, Reh, Zain, Waw, Teh Marbuta, etc.)
        0x0622..=0x0625
        | 0x0627
        | 0x0629
        | 0x062F..=0x0632
        | 0x0648
        | 0x0671..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C3..=0x06CB
        | 0x06CD
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF
        | 0x0710
        | 0x0715..=0x0719
        | 0x071E
        | 0x0728
        | 0x072A
        | 0x072C
        | 0x0840
        | 0x0846..=0x0847
        | 0x0849
        | 0x0854 => ArabicJoiningClass::RightJoining,
        // Dual-joining Arabic, Syriac, N'Ko, and Mandaic letters
        0x0620
        | 0x0626
        | 0x0628
        | 0x062A..=0x062E
        | 0x0633..=0x063F
        | 0x0641..=0x0647
        | 0x0649..=0x064A
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1..=0x06C2
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF
        | 0x0712..=0x0714
        | 0x071A..=0x071D
        | 0x071F..=0x0727
        | 0x0729
        | 0x072B
        | 0x07CA..=0x07EA
        | 0x0841..=0x0845
        | 0x0848
        | 0x084A..=0x0853 => ArabicJoiningClass::DualJoining,
        _ => ArabicJoiningClass::NonJoining,
    }
}

/// Assign Arabic/Syriac/N'Ko contextual joining feature masks (`isol`, `init`, `medi`, `fina`,
/// plus `curs`/`mark`/`mkmk`) to `items` following Unicode Arabic Joining rules (R1–R7).
pub fn assign_arabic_cursive_masks(items: &mut [ComplexGlyphItem]) {
    let classes: Vec<ArabicJoiningClass> = items
        .iter()
        .map(|g| classify_arabic_joining(g.codepoint))
        .collect();

    for i in 0..items.len() {
        let jc = classes[i];
        items[i].category = jc as u8;
        items[i].add_feature(
            FEAT_LOCL | FEAT_CCMP | FEAT_RLIG | FEAT_CALT | FEAT_CURS | FEAT_MARK | FEAT_MKMK,
        );
        if matches!(
            jc,
            ArabicJoiningClass::NonJoining
                | ArabicJoiningClass::Transparent
                | ArabicJoiningClass::JoinCausing
        ) {
            if jc == ArabicJoiningClass::Transparent {
                items[i].flags |= GLYPH_FLAG_IS_MARK;
            }
            continue;
        }

        // Previous non-transparent character causes left join (Dual, Left, or JoinCausing)
        let prev_joins_next = (0..i)
            .rev()
            .find(|&p| classes[p] != ArabicJoiningClass::Transparent)
            .is_some_and(|p| {
                matches!(
                    classes[p],
                    ArabicJoiningClass::DualJoining
                        | ArabicJoiningClass::LeftJoining
                        | ArabicJoiningClass::JoinCausing
                )
            });

        // Next non-transparent character accepts right join (Dual, Right, or JoinCausing)
        let next_joins_prev = ((i + 1)..items.len())
            .find(|&n| classes[n] != ArabicJoiningClass::Transparent)
            .is_some_and(|n| {
                matches!(
                    classes[n],
                    ArabicJoiningClass::DualJoining
                        | ArabicJoiningClass::RightJoining
                        | ArabicJoiningClass::JoinCausing
                )
            });

        let can_join_prev = matches!(
            jc,
            ArabicJoiningClass::RightJoining | ArabicJoiningClass::DualJoining
        );
        let can_join_next = matches!(
            jc,
            ArabicJoiningClass::LeftJoining | ArabicJoiningClass::DualJoining
        );

        let joins_prev = can_join_prev && prev_joins_next;
        let joins_next = can_join_next && next_joins_prev;

        let form_mask = match (joins_prev, joins_next) {
            (false, false) => FEAT_ISOL,
            (false, true) => FEAT_INIT,
            (true, true) => FEAT_MEDI,
            (true, false) => FEAT_FINA,
        };
        items[i].add_feature(form_mask);
    }
}

// ============================================================================
// 5. `ComplexScriptEngine` — Unified Script Router & Multi-Stage Orchestrator
// ============================================================================

/// Unified OpenType Complex Script Shaper orchestrating Indic, USE, Khmer, Myanmar,
/// Thai/Lao, Hangul Old Jamo, Arabic Cursive, Binary GPOS Anchors, and OpenType MATH Assembly.
#[derive(Debug, Clone, Copy)]
pub struct ComplexScriptEngine {
    /// Insert synthetic `U+25CC` dotted circles on malformed clusters (default: `true`).
    pub insert_dotted_circles: bool,
}

impl Default for ComplexScriptEngine {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ComplexScriptEngine {
    /// Create a new [`ComplexScriptEngine`] with dotted-circle recovery enabled.
    #[inline]
    pub const fn new() -> Self {
        Self {
            insert_dotted_circles: true,
        }
    }

    /// Detect the primary OpenType script tag and [`ComplexScriptRouter`] for `text`.
    pub fn detect_script_router(text: &str) -> ([u8; 4], ComplexScriptRouter) {
        for ch in text.chars() {
            let cp = ch as u32;
            // 1. Dedicated 9-script Indic router
            if let Some(indic) = detect_indic_script(ch) {
                return (indic.config().v2_tag, ComplexScriptRouter::Indic(indic));
            }
            // 2. Southeast Asian dedicated routers
            if (0x0E00..=0x0E7F).contains(&cp) {
                return (*b"thai", ComplexScriptRouter::ThaiLao);
            }
            if (0x0E80..=0x0EFF).contains(&cp) {
                return (*b"lao ", ComplexScriptRouter::ThaiLao);
            }
            if matches!(cp, 0x1000..=0x109F | 0xA9E0..=0xA9FF | 0xAA60..=0xAA7F) {
                return (*b"mym2", ComplexScriptRouter::Myanmar);
            }
            if matches!(cp, 0x1780..=0x17FF | 0x19E0..=0x19FF) {
                return (*b"khmr", ComplexScriptRouter::Khmer);
            }
            // 3. Old Hangul Conjoining Jamo router
            if matches!(
                cp,
                0x1100..=0x11FF | 0xA960..=0xA97C | 0xD7B0..=0xD7FB | 0x302E..=0x302F
            ) {
                return (*b"hang", ComplexScriptRouter::HangulJamo);
            }
            // 4. Arabic / Syriac / N'Ko / Mandaic cursive joining router
            if matches!(cp, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF) {
                return (*b"arab", ComplexScriptRouter::ArabicCursive);
            }
            if (0x0700..=0x074F).contains(&cp) {
                return (*b"syrc", ComplexScriptRouter::ArabicCursive);
            }
            if (0x07C0..=0x07FF).contains(&cp) {
                return (*b"nko ", ComplexScriptRouter::ArabicCursive);
            }
            if (0x0840..=0x085F).contains(&cp) {
                return (*b"mand", ComplexScriptRouter::ArabicCursive);
            }
            // 5. Universal Shaping Engine (USE) scripts
            if let Some(tag) = detect_use_script_tag(cp) {
                return (tag, ComplexScriptRouter::Use);
            }
            // 6. Mathematical Operators / Extensible Symbols
            if matches!(
                cp,
                0x2200..=0x22FF | 0x2308..=0x232B | 0x239B..=0x23B9 | 0x23DC..=0x23E1
                    | 0x27C0..=0x27EF | 0x2980..=0x29FF | 0x2A00..=0x2AFF
            ) {
                return (*b"math", ComplexScriptRouter::MathAssembly);
            }
        }
        (*b"DFLT", ComplexScriptRouter::Default)
    }

    /// Resolve a router from an explicit 4-byte OpenType script tag.
    pub fn router_for_script_tag(tag: [u8; 4]) -> ComplexScriptRouter {
        if let Some(indic) = indic_script_from_tag(tag) {
            return ComplexScriptRouter::Indic(indic);
        }
        match &tag {
            b"khmr" => ComplexScriptRouter::Khmer,
            b"mymr" | b"mym2" => ComplexScriptRouter::Myanmar,
            b"thai" | b"lao " => ComplexScriptRouter::ThaiLao,
            b"hang" | b"jamo" => ComplexScriptRouter::HangulJamo,
            b"arab" | b"syrc" | b"nko " | b"mand" => ComplexScriptRouter::ArabicCursive,
            b"math" => ComplexScriptRouter::MathAssembly,
            b"tibt" | b"sinh" | b"bali" | b"java" | b"sund" | b"batk" | b"lepc" | b"limb"
            | b"bugi" | b"lana" | b"cham" | b"mtei" | b"tglg" | b"hano" | b"buhd" | b"tagb"
            | b"sylo" | b"saur" | b"cakm" | b"gran" | b"sidd" | b"modi" | b"shrd" | b"tirh" => {
                ComplexScriptRouter::Use
            }
            _ => ComplexScriptRouter::Default,
        }
    }

    /// Build a [`ComplexShapingPlan`] for `text` and `opts`, honoring any explicit `opts.script`.
    pub fn build_plan(&self, text: &str, opts: &ShapingOptions) -> ComplexShapingPlan {
        let (script_tag, router) = match opts.script {
            Some(tag) => (tag, Self::router_for_script_tag(tag)),
            None => Self::detect_script_router(text),
        };
        let mut plan = ComplexShapingPlan::for_router(router, script_tag, opts.language, opts);
        plan.insert_dotted_circles = self.insert_dotted_circles;
        plan
    }

    /// Shape `text` using auto-detected (or `opts.script`-specified) complex shaping plan,
    /// optionally leveraging a parsed [`ShaperFace`] and raw binary `GPOS`/`GDEF` tables.
    pub fn shape_complex(
        &self,
        text: &str,
        opts: &ShapingOptions,
        face: Option<&ShaperFace<'_>>,
        gpos_bytes: Option<&[u8]>,
        gdef_bytes: Option<&[u8]>,
    ) -> ComplexShapingResult {
        let mut plan = self.build_plan(text, opts);
        if let Some(f) = face
            && let Some(cmap) = f.cmap
        {
            plan.dotted_circle_gid = cmap.lookup(DOTTED_CIRCLE);
        }
        self.shape_with_plan(text, &plan, face, gpos_bytes, gdef_bytes)
    }

    /// Execute a compiled [`ComplexShapingPlan`] over `text`.
    pub fn shape_with_plan(
        &self,
        text: &str,
        plan: &ComplexShapingPlan,
        face: Option<&ShaperFace<'_>>,
        gpos_bytes: Option<&[u8]>,
        gdef_bytes: Option<&[u8]>,
    ) -> ComplexShapingResult {
        // Stage 0: Map UTF-8 scalar values into initial `ComplexGlyphItem` stream
        let mut items: Vec<ComplexGlyphItem> = text
            .char_indices()
            .enumerate()
            .map(|(ord, (byte_idx, ch))| {
                let gid = face.and_then(|f| f.cmap).map_or(0, |c| c.lookup(ch));
                ComplexGlyphItem::new(ch, gid, byte_idx as u32, ord as u32)
            })
            .collect();

        let syllable_count;
        let mut dotted_circles_inserted = 0usize;
        let mut decomposed_count = 0usize;
        let mut reordered_glyphs = 0usize;
        let mut stages_executed = Vec::with_capacity(plan.stages.len());

        // Stage 1: Script-specific decomposition, segmentation, dotted-circle recovery,
        // reordering, and per-glyph feature masking
        match plan.router {
            ComplexScriptRouter::Indic(script) => {
                stages_executed.push(ShapingStage::NormalizeAndDecompose);
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::DottedCircleInsertion);
                stages_executed.push(ShapingStage::InitialReordering);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_indic_sequence(
                    &mut items,
                    script,
                    plan.insert_dotted_circles,
                    plan.dotted_circle_gid,
                );
                syllable_count = report.syllables.len();
                dotted_circles_inserted = report.dotted_circles_inserted;
                decomposed_count = report.decomposed_count;
                reordered_glyphs = report.reordered_count;
            }
            ComplexScriptRouter::Use => {
                stages_executed.push(ShapingStage::NormalizeAndDecompose);
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::DottedCircleInsertion);
                stages_executed.push(ShapingStage::InitialReordering);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_use_sequence(
                    &mut items,
                    plan.insert_dotted_circles,
                    plan.dotted_circle_gid,
                );
                syllable_count = report.syllables.len();
                dotted_circles_inserted = report.dotted_circles_inserted;
                decomposed_count = report.decomposed_count;
                reordered_glyphs = report.reordered_count;
            }
            ComplexScriptRouter::ThaiLao => {
                stages_executed.push(ShapingStage::NormalizeAndDecompose);
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::DottedCircleInsertion);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_thai_lao_sequence(
                    &mut items,
                    plan.insert_dotted_circles,
                    plan.dotted_circle_gid,
                );
                syllable_count = report.cluster_count;
                dotted_circles_inserted = report.dotted_circles_inserted;
                decomposed_count = report.decomposed_count;
                reordered_glyphs = report.reordered_count;
            }
            ComplexScriptRouter::Myanmar => {
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::DottedCircleInsertion);
                stages_executed.push(ShapingStage::InitialReordering);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_myanmar_sequence(
                    &mut items,
                    plan.insert_dotted_circles,
                    plan.dotted_circle_gid,
                );
                syllable_count = report.cluster_count;
                dotted_circles_inserted = report.dotted_circles_inserted;
                reordered_glyphs = report.reordered_count;
            }
            ComplexScriptRouter::Khmer => {
                stages_executed.push(ShapingStage::NormalizeAndDecompose);
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::DottedCircleInsertion);
                stages_executed.push(ShapingStage::InitialReordering);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_khmer_sequence(
                    &mut items,
                    plan.insert_dotted_circles,
                    plan.dotted_circle_gid,
                );
                syllable_count = report.cluster_count;
                dotted_circles_inserted = report.dotted_circles_inserted;
                decomposed_count = report.decomposed_count;
                reordered_glyphs = report.reordered_count;
            }
            ComplexScriptRouter::HangulJamo => {
                stages_executed.push(ShapingStage::NormalizeAndDecompose);
                stages_executed.push(ShapingStage::SyllableSegmentation);
                stages_executed.push(ShapingStage::FeatureMasking);
                let report = shape_hangul_jamo_sequence(
                    &mut items,
                    plan.decompose_modern_hangul_before_archaic,
                );
                syllable_count = report.syllable_count;
                decomposed_count = report.decomposed_syllables;
                reordered_glyphs = report.tone_reordered;
            }
            ComplexScriptRouter::ArabicCursive => {
                stages_executed.push(ShapingStage::FeatureMasking);
                assign_arabic_cursive_masks(&mut items);
                syllable_count = items.len();
            }
            ComplexScriptRouter::MathAssembly => {
                stages_executed.push(ShapingStage::MathExtensibleAssembly);
                for g in &mut items {
                    g.add_feature(plan.global_features);
                }
                syllable_count = items.len();
            }
            ComplexScriptRouter::Default => {
                for g in &mut items {
                    g.add_feature(plan.global_features);
                }
                syllable_count = items.len();
            }
        }

        // Refresh GIDs for any newly decomposed or inserted glyphs when a cmap is available
        if let Some(f) = face
            && let Some(cmap) = f.cmap
        {
            for g in &mut items {
                if g.is_decomposed || (g.is_dotted_circle && g.gid == 0) {
                    g.gid = cmap.lookup(g.codepoint);
                }
            }
        }

        // Stage 2: Optional GSUB execution through `ShaperFace::gsub`
        if let Some(f) = face
            && let Some(gsub) = f.gsub
        {
            stages_executed.push(ShapingStage::GsubBasicForms);
            let preferred_scripts = [plan.script_tag, *b"DFLT"];
            let mut work: Vec<WorkGlyph> =
                items.iter().map(ComplexGlyphItem::to_work_glyph).collect();

            // Apply masked per-glyph features (reph, pre-base, half, jamo, arabic forms)
            for &(bit, tag) in &[
                (FEAT_RPHF, *b"rphf"),
                (FEAT_PREF, *b"pref"),
                (FEAT_BLWF, *b"blwf"),
                (FEAT_ABVF, *b"abvf"),
                (FEAT_HALF, *b"half"),
                (FEAT_PSTF, *b"pstf"),
                (FEAT_VATU, *b"vatu"),
                (FEAT_CJCT, *b"cjct"),
                (FEAT_LJMO, *b"ljmo"),
                (FEAT_VJMO, *b"vjmo"),
                (FEAT_TJMO, *b"tjmo"),
                (FEAT_ISOL, *b"isol"),
                (FEAT_INIT, *b"init"),
                (FEAT_MEDI, *b"medi"),
                (FEAT_FINA, *b"fina"),
            ] {
                if items.iter().any(|g| g.has_feature(bit)) {
                    let lookups =
                        gsub.collect_lookups(&preferred_scripts, plan.language_tag, &[tag]);
                    if !lookups.is_empty() {
                        gsub.apply_lookups(
                            &lookups,
                            &mut work,
                            &f.gdef,
                            (bit & 0xFFFF_FFFF) as u32,
                        );
                    }
                }
            }

            // Apply global presentation features
            stages_executed.push(ShapingStage::GsubPresentation);
            let global_tags = feature_mask_to_tags(plan.global_features);
            let global_lookups =
                gsub.collect_lookups(&preferred_scripts, plan.language_tag, &global_tags);
            if !global_lookups.is_empty() {
                gsub.apply_lookups(&global_lookups, &mut work, &f.gdef, 0);
            }

            // Re-sync working glyphs back into `items`
            if work.len() == items.len() {
                for (item, wg) in items.iter_mut().zip(work.iter()) {
                    item.apply_work_glyph(wg);
                }
            } else {
                items = work
                    .iter()
                    .enumerate()
                    .map(|(i, wg)| {
                        let mut g = ComplexGlyphItem::new('\0', wg.gid, wg.cluster, i as u32);
                        g.apply_work_glyph(wg);
                        g
                    })
                    .collect();
            }
        }

        // Stage 3: Populate horizontal advances from font metrics when a face is present
        let units_per_em = if let Some(f) = face {
            for g in &mut items {
                if f.gdef.glyph_class(g.gid) == GlyphClass::Mark {
                    g.flags |= GLYPH_FLAG_IS_MARK;
                }
                g.x_advance = i32::from(f.metrics.hor_advance(g.gid));
                g.y_advance = 0;
            }
            f.metrics.units_per_em
        } else {
            1000
        };

        // Stage 4: Binary GPOS Anchors & Cursive Attachment (`gpos_anchors`)
        let gdef_ctx = gdef_bytes.and_then(GdefContext::parse).unwrap_or_default();
        let gpos_stats = if let Some(gpos_raw) = gpos_bytes
            && let Some(eval) = GposAnchorEvaluator::parse(gpos_raw)
        {
            stages_executed.push(ShapingStage::GposAnchorAndCursive);
            let preferred_scripts = [plan.script_tag, *b"DFLT"];
            let lookups =
                eval.collect_lookups(&preferred_scripts, plan.language_tag, &plan.gpos_features);
            eval.apply_lookups(
                &lookups,
                &mut items,
                &gdef_ctx,
                plan.direction,
                plan.ppem_x,
                plan.ppem_y,
                &plan.variation_coords,
            )
        } else {
            GposAnchorStats::default()
        };

        // Stage 5: Emit into 64-byte aligned `ShapedGlyphBuffer`
        stages_executed.push(ShapingStage::BufferEmission);
        let mut buffer = ShapedGlyphBuffer::with_capacity(items.len());
        emit_complex_items_to_buffer(&items, units_per_em, plan.direction, &mut buffer);

        ComplexShapingResult {
            glyphs: items,
            buffer,
            router: plan.router,
            script_tag: plan.script_tag,
            direction: plan.direction,
            syllable_count,
            dotted_circles_inserted,
            decomposed_count,
            reordered_glyphs,
            gpos_stats,
            stages_executed,
        }
    }

    /// Convenience helper to assemble an extensible OpenType `MATH` glyph directly.
    pub fn assemble_math_glyph(
        math_table_bytes: &[u8],
        base_gid: u16,
        axis: MathAxis,
        target_span: u32,
    ) -> Option<AssembledMathGlyph> {
        MathGlyphAssembler::from_bytes(math_table_bytes)?.assemble(base_gid, axis, target_span)
    }
}

fn detect_use_script_tag(cp: u32) -> Option<[u8; 4]> {
    match cp {
        0x0D80..=0x0DFF => Some(*b"sinh"),
        0x0F00..=0x0FFF => Some(*b"tibt"),
        0x1700..=0x171F => Some(*b"tglg"),
        0x1720..=0x173F => Some(*b"hano"),
        0x1740..=0x175F => Some(*b"buhd"),
        0x1760..=0x177F => Some(*b"tagb"),
        0x1900..=0x194F => Some(*b"limb"),
        0x1A00..=0x1A1F => Some(*b"bugi"),
        0x1A20..=0x1AAF => Some(*b"lana"),
        0x1B00..=0x1B7F => Some(*b"bali"),
        0x1B80..=0x1BBF => Some(*b"sund"),
        0x1BC0..=0x1BFF => Some(*b"batk"),
        0x1C00..=0x1C4F => Some(*b"lepc"),
        0xA800..=0xA82F => Some(*b"sylo"),
        0xA880..=0xA8DF => Some(*b"saur"),
        0xA980..=0xA9DF => Some(*b"java"),
        0xAA00..=0xAA5F => Some(*b"cham"),
        0xAAE0..=0xAAFF | 0xABC0..=0xABFF => Some(*b"mtei"),
        0x11100..=0x1114F => Some(*b"cakm"),
        0x11300..=0x1137F => Some(*b"gran"),
        0x11580..=0x115FF => Some(*b"sidd"),
        _ => None,
    }
}

// ============================================================================
// 6. Checked Big-Endian Binary Readers (Zero `unsafe`)
// ============================================================================

#[inline]
pub(crate) fn read_u16(buf: &[u8], off: usize) -> Option<u16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn read_i16(buf: &[u8], off: usize) -> Option<i16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(i16::from_be_bytes([s[0], s[1]]))
}

#[inline]
pub(crate) fn read_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

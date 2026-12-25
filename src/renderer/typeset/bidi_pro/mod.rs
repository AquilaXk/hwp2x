//! Complete Unicode UAX #9 Bidirectional Algorithm, Paired-Bracket Algorithm (BPA),
//! Visual↔Logical Caret Mapping, and RTL Layout Mirroring Engine (Wave 19).
//!
//! Clean-room, pure-Rust, `wasm32`-safe (`zero unsafe`, zero `std::time`) implementation
//! of the full Unicode Bidirectional Algorithm (UAX #9) and high-precision document
//! layout helpers for mixed Korean (Hangul), CJK, Latin, Arabic, Hebrew, Syriac, Thaana,
//! and N'Ko typesetting.
//!
//! # Modular Architecture
//! - [`class_tables`]: Bit-packed 5-bit-per-codepoint UAX #9 `BidiClass` lookup slabs,
//!   `Bidi_Paired_Bracket_Type` (`o`/`c`/`n`) + canonical equivalence table, and exact
//!   `Bidi_Mirrored` glyph substitution table.
//! - [`uba_solver`]: Full spec-faithful UAX #9 solver implementing P1–P3 paragraph level
//!   detection, X1–X10 explicit embeddings/overrides/isolates (max depth 125) and BD13
//!   isolating run sequences, W1–W7 weak type resolution, N0 Paired Bracket Algorithm
//!   (63-entry bracket stack) + N1/N2 neutral resolution, I1/I2 implicit levels, and
//!   L1–L4 line-level trailing whitespace reset, run reversal, and glyph mirroring.
//! - [`visual_caret`]: Logical ↔ Visual caret placement, strong/weak dual-caret boundary
//!   geometry, split/disjoint visual selection rectangles across mixed LTR/RTL runs,
//!   visual Left/Right/Word arrow navigation, and mouse X-coordinate hit-testing back to
//!   exact UTF-8 byte offsets.
//! - [`rtl_mirror`]: Document/Table/List RTL layout mirroring engine reversing column
//!   order (including `col_span`/`row_span` merged cells), swapping cell borders and
//!   margins, flipping bullet/numbering hang-indent sides, mirroring tab stops and page
//!   columns, and converting European ↔ Arabic-Indic / Extended Arabic-Indic digits.

pub mod class_tables;
pub mod rtl_mirror;
pub mod uba_solver;
pub mod visual_caret;

#[cfg(test)]
mod tests;

pub use class_tables::{
    BMP_PAGE_COUNT, BidiClassHistogram, BidiPairedBracketType, BidiTableStats, PACKED_SLAB_COUNT,
    PairedBracketEntry, SLAB_BYTES, SLAB_CODEPOINTS, bidi_class, bidi_class_u32, brackets_match,
    canonical_bracket_equiv, contains_rtl_script, histogram_bidi_classes, is_bidi_mirrored,
    is_bidi_mirrored_no_best_fit, is_rtl_script_char, lookup_bidi_mirror, mirror_char, mirror_str,
    pack_5bit_entry, paired_bracket, paired_bracket_type, table_stats, unpack_5bit_entry,
};
pub use rtl_mirror::{
    BorderEdgeSpec, CellBorders, DigitScript, ListHangLayout, LogicalTableCellSpec,
    MirrorDirection, MirroredColumnStrip, MirroredTableCell, MirroredTableLayout,
    ParagraphMirrorSpec, RtlCounterStyle, arabic_digits_to_european, convert_digits,
    european_to_arabic_indic, european_to_extended_arabic_indic, format_rtl_counter,
    isolate_list_marker, localize_numeric_punctuation, mirror_alignment, mirror_list_hang_layout,
    mirror_model_border_fill, mirror_model_margins, mirror_model_para_shape,
    mirror_model_rich_border_fill, mirror_model_tab_def, mirror_model_table,
    mirror_model_table_zone, mirror_page_columns, mirror_paragraph_spec, mirror_tab_align,
    mirror_tab_positions_px, mirror_table_grid,
};
pub use uba_solver::{
    BPA_MAX_STACK_SIZE, BracketPair, DirectionalStatus, IsolatingRunSequence, LevelRun,
    OverrideStatus, ReorderedLine, SolvedParagraph, UBA_MAX_DEPTH, UbaOptions, UbaTrace,
    apply_l1_whitespace_reset, detect_paragraph_level, find_matching_pdi, reorder_levels_l2,
    reorder_line, solve_document, solve_paragraph, solve_paragraph_simple, split_paragraphs,
};
pub use visual_caret::{
    BidiLineMapper, CaretAffinity, DualCaretPlacement, HitTestResult, LineClampSide, LogicalCaret,
    MultiLineCaretNavigator, VisualBoundaryStop, VisualClusterBox, VisualSelectionRect,
};

use crate::model::{BorderFill, ParaShape, RichBorderFill, RichTabDef, Table};
use crate::renderer::typeset::intl::arabic_shaping::shape_arabic_to_string;
use crate::units::{HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::Range;

// ============================================================================
// Core Unicode UAX #9 Bidirectional Character Classes (All 23 Classes)
// ============================================================================

/// Complete set of all 23 Unicode UAX #9 Bidirectional Character Classes (`Bidi_Class`).
///
/// Discriminants `0..=22` match the 5-bit packed encoding used in [`class_tables`].
#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum BidiClass {
    /// Strong Left-to-Right (`L`): Latin, Hangul, CJK, Kana, Greek, Cyrillic, LRM (`U+200E`).
    L = 0,
    /// Strong Right-to-Left (`R`): Hebrew, N'Ko, Samaritan, Mandaic, RLM (`U+200F`).
    R = 1,
    /// Strong Right-to-Left Arabic (`AL`): Arabic, Syriac, Thaana, ALM (`U+061C`).
    AL = 2,
    /// Weak European Number (`EN`): ASCII digits `0-9`, Extended Arabic-Indic `۰-۹`.
    EN = 3,
    /// Weak European Number Separator (`ES`): `+`, `-`, `−` (`U+2212`).
    ES = 4,
    /// Weak European Number Terminator (`ET`): `#`, `$`, `%`, `₩`, `€`, `±`, `٪`.
    ET = 5,
    /// Weak Arabic Number (`AN`): Arabic-Indic digits `٠-٩`, `٫`, `٬`, `U+0600..=U+0605`.
    AN = 6,
    /// Weak Common Number Separator (`CS`): `,`, `.`, `/`, `:`, NBSP (`U+00A0`), `،`.
    CS = 7,
    /// Weak Nonspacing Mark (`NSM`): Combining diacritical marks, Hebrew niqqud, Arabic harakat.
    NSM = 8,
    /// Weak Boundary Neutral (`BN`): Default-ignorable controls, ZWSP/ZWNJ/ZWJ, soft hyphen.
    BN = 9,
    /// Neutral Paragraph Separator (`B`): `\n`, `\r`, `U+0085`, `U+001C..=U+001E`, `U+2029`.
    B = 10,
    /// Neutral Segment Separator (`S`): `\t`, `U+000B`, `U+001F`.
    S = 11,
    /// Neutral Whitespace (`WS`): Space `U+0020`, `\x0C`, `U+2000..=U+200A`, `U+2028`, `U+3000`.
    WS = 12,
    /// Neutral Other Neutral (`ON`): Brackets, quotes, punctuation, symbols, emojis.
    ON = 13,
    /// Explicit Left-to-Right Embedding (`LRE`, `U+202A`).
    LRE = 14,
    /// Explicit Left-to-Right Override (`LRO`, `U+202D`).
    LRO = 15,
    /// Explicit Right-to-Left Embedding (`RLE`, `U+202B`).
    RLE = 16,
    /// Explicit Right-to-Left Override (`RLO`, `U+202E`).
    RLO = 17,
    /// Explicit Pop Directional Format (`PDF`, `U+202C`).
    PDF = 18,
    /// Explicit Left-to-Right Isolate (`LRI`, `U+2066`).
    LRI = 19,
    /// Explicit Right-to-Left Isolate (`RLI`, `U+2067`).
    RLI = 20,
    /// Explicit First Strong Isolate (`FSI`, `U+2068`).
    FSI = 21,
    /// Explicit Pop Directional Isolate (`PDI`, `U+2069`).
    PDI = 22,
}

impl BidiClass {
    /// Total number of Unicode UAX #9 bidirectional character classes.
    pub const COUNT: usize = 23;

    /// All 23 UAX #9 classes in discriminant order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::L,
        Self::R,
        Self::AL,
        Self::EN,
        Self::ES,
        Self::ET,
        Self::AN,
        Self::CS,
        Self::NSM,
        Self::BN,
        Self::B,
        Self::S,
        Self::WS,
        Self::ON,
        Self::LRE,
        Self::LRO,
        Self::RLE,
        Self::RLO,
        Self::PDF,
        Self::LRI,
        Self::RLI,
        Self::FSI,
        Self::PDI,
    ];

    /// Encode this class to its compact 5-bit discriminant (`0..=22`).
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decode a 5-bit discriminant (`0..=22`) into a [`BidiClass`], defaulting unknown
    /// values safely to [`BidiClass::L`].
    #[inline]
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0 => Self::L,
            1 => Self::R,
            2 => Self::AL,
            3 => Self::EN,
            4 => Self::ES,
            5 => Self::ET,
            6 => Self::AN,
            7 => Self::CS,
            8 => Self::NSM,
            9 => Self::BN,
            10 => Self::B,
            11 => Self::S,
            12 => Self::WS,
            13 => Self::ON,
            14 => Self::LRE,
            15 => Self::LRO,
            16 => Self::RLE,
            17 => Self::RLO,
            18 => Self::PDF,
            19 => Self::LRI,
            20 => Self::RLI,
            21 => Self::FSI,
            22 => Self::PDI,
            _ => Self::L,
        }
    }

    /// Canonical Unicode UAX #9 short property value name (e.g., `"L"`, `"AL"`, `"FSI"`).
    #[inline]
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::L => "L",
            Self::R => "R",
            Self::AL => "AL",
            Self::EN => "EN",
            Self::ES => "ES",
            Self::ET => "ET",
            Self::AN => "AN",
            Self::CS => "CS",
            Self::NSM => "NSM",
            Self::BN => "BN",
            Self::B => "B",
            Self::S => "S",
            Self::WS => "WS",
            Self::ON => "ON",
            Self::LRE => "LRE",
            Self::LRO => "LRO",
            Self::RLE => "RLE",
            Self::RLO => "RLO",
            Self::PDF => "PDF",
            Self::LRI => "LRI",
            Self::RLI => "RLI",
            Self::FSI => "FSI",
            Self::PDI => "PDI",
        }
    }

    /// Parse a canonical Unicode UAX #9 short property name (case-insensitive).
    pub fn from_short_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_uppercase().as_str() {
            "L" => Some(Self::L),
            "R" => Some(Self::R),
            "AL" => Some(Self::AL),
            "EN" => Some(Self::EN),
            "ES" => Some(Self::ES),
            "ET" => Some(Self::ET),
            "AN" => Some(Self::AN),
            "CS" => Some(Self::CS),
            "NSM" => Some(Self::NSM),
            "BN" => Some(Self::BN),
            "B" => Some(Self::B),
            "S" => Some(Self::S),
            "WS" => Some(Self::WS),
            "ON" => Some(Self::ON),
            "LRE" => Some(Self::LRE),
            "LRO" => Some(Self::LRO),
            "RLE" => Some(Self::RLE),
            "RLO" => Some(Self::RLO),
            "PDF" => Some(Self::PDF),
            "LRI" => Some(Self::LRI),
            "RLI" => Some(Self::RLI),
            "FSI" => Some(Self::FSI),
            "PDI" => Some(Self::PDI),
            _ => None,
        }
    }

    /// Returns `true` for strong directional types (`L`, `R`, `AL`).
    #[inline]
    pub const fn is_strong(self) -> bool {
        matches!(self, Self::L | Self::R | Self::AL)
    }

    /// Returns `true` for strong right-to-left types (`R`, `AL`).
    #[inline]
    pub const fn is_strong_rtl(self) -> bool {
        matches!(self, Self::R | Self::AL)
    }

    /// Returns `true` for weak types (`EN`, `ES`, `ET`, `AN`, `CS`, `NSM`, `BN`).
    #[inline]
    pub const fn is_weak(self) -> bool {
        matches!(
            self,
            Self::EN | Self::ES | Self::ET | Self::AN | Self::CS | Self::NSM | Self::BN
        )
    }

    /// Returns `true` for neutral types (`B`, `S`, `WS`, `ON`).
    #[inline]
    pub const fn is_neutral(self) -> bool {
        matches!(self, Self::B | Self::S | Self::WS | Self::ON)
    }

    /// Returns `true` for Neutral or Isolate (`NI`) per UAX #9 N1–N2:
    /// `B`, `S`, `WS`, `ON`, `FSI`, `LRI`, `RLI`, `PDI`.
    #[inline]
    pub const fn is_ni(self) -> bool {
        matches!(
            self,
            Self::B | Self::S | Self::WS | Self::ON | Self::FSI | Self::LRI | Self::RLI | Self::PDI
        )
    }

    /// Returns `true` for isolate initiator controls (`LRI`, `RLI`, `FSI`).
    #[inline]
    pub const fn is_isolate_initiator(self) -> bool {
        matches!(self, Self::LRI | Self::RLI | Self::FSI)
    }

    /// Returns `true` for any isolate formatting character (`LRI`, `RLI`, `FSI`, `PDI`).
    #[inline]
    pub const fn is_isolate_formatting(self) -> bool {
        matches!(self, Self::LRI | Self::RLI | Self::FSI | Self::PDI)
    }

    /// Returns `true` for explicit embedding or override initiators (`LRE`, `RLE`, `LRO`, `RLO`).
    #[inline]
    pub const fn is_explicit_embedding_or_override(self) -> bool {
        matches!(self, Self::LRE | Self::RLE | Self::LRO | Self::RLO)
    }

    /// Returns `true` for all 9 explicit directional formatting characters.
    #[inline]
    pub const fn is_explicit_formatting(self) -> bool {
        matches!(
            self,
            Self::LRE
                | Self::LRO
                | Self::RLE
                | Self::RLO
                | Self::PDF
                | Self::LRI
                | Self::RLI
                | Self::FSI
                | Self::PDI
        )
    }

    /// Returns `true` for characters logically removed by UAX #9 Rule X9
    /// (`RLE`, `LRE`, `RLO`, `LRO`, `PDF`, `BN`).
    #[inline]
    pub const fn is_removed_by_x9(self) -> bool {
        matches!(
            self,
            Self::RLE | Self::LRE | Self::RLO | Self::LRO | Self::PDF | Self::BN
        )
    }

    /// Returns `true` for strong types treated as `R` in N0/N1 (`R`, `EN`, `AN`).
    #[inline]
    pub const fn is_strong_or_numeric_for_neutral(self) -> bool {
        matches!(self, Self::L | Self::R | Self::EN | Self::AN)
    }

    /// Collapse `EN`/`AN`/`AL` to `R` for UAX #9 N0/N1 strong-context matching.
    #[inline]
    pub const fn to_neutral_strong_context(self) -> Option<Self> {
        match self {
            Self::L => Some(Self::L),
            Self::R | Self::AL | Self::EN | Self::AN => Some(Self::R),
            _ => None,
        }
    }
}

impl fmt::Display for BidiClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_name())
    }
}

// ============================================================================
// Direction, BaseDirection & BidiLevel
// ============================================================================

/// Resolved horizontal writing direction (`Ltr` or `Rtl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
}

impl Direction {
    /// Returns `true` if left-to-right.
    #[inline]
    pub const fn is_ltr(self) -> bool {
        matches!(self, Self::Ltr)
    }

    /// Returns `true` if right-to-left.
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }

    /// Returns the opposite horizontal direction.
    #[inline]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Ltr => Self::Rtl,
            Self::Rtl => Self::Ltr,
        }
    }

    /// Convert to the corresponding strong [`BidiClass`] (`L` or `R`).
    #[inline]
    pub const fn to_strong_class(self) -> BidiClass {
        match self {
            Self::Ltr => BidiClass::L,
            Self::Rtl => BidiClass::R,
        }
    }

    /// Convert to the base [`BidiLevel`] (`0` for `Ltr`, `1` for `Rtl`).
    #[inline]
    pub const fn base_level(self) -> BidiLevel {
        match self {
            Self::Ltr => BidiLevel::LTR,
            Self::Rtl => BidiLevel::RTL,
        }
    }

    /// Convert to [`MirrorDirection`].
    #[inline]
    pub const fn to_mirror_direction(self) -> MirrorDirection {
        match self {
            Self::Ltr => MirrorDirection::Ltr,
            Self::Rtl => MirrorDirection::Rtl,
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ltr => f.write_str("LTR"),
            Self::Rtl => f.write_str("RTL"),
        }
    }
}

/// Paragraph base direction policy for UAX #9 Rules P2–P3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BaseDirection {
    /// Auto-detect from first strong character (P2/P3), defaulting to LTR if none exists.
    #[default]
    AutoLtr,
    /// Auto-detect from first strong character (P2/P3), defaulting to RTL if none exists.
    AutoRtl,
    /// Force paragraph embedding level `0` (LTR).
    Ltr,
    /// Force paragraph embedding level `1` (RTL).
    Rtl,
}

impl BaseDirection {
    /// Fallback level used when `Auto*` finds no strong character in the paragraph.
    #[inline]
    pub const fn fallback_level(self) -> BidiLevel {
        match self {
            Self::AutoLtr | Self::Ltr => BidiLevel::LTR,
            Self::AutoRtl | Self::Rtl => BidiLevel::RTL,
        }
    }

    /// Returns `true` if this policy uses P2/P3 automatic detection.
    #[inline]
    pub const fn is_auto(self) -> bool {
        matches!(self, Self::AutoLtr | Self::AutoRtl)
    }
}

/// Unicode UAX #9 Bidirectional Embedding Level (`0..=125` explicit, up to `126` implicit).
///
/// Even levels represent left-to-right (LTR) runs; odd levels represent right-to-left (RTL) runs.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
pub struct BidiLevel(pub u8);

impl BidiLevel {
    /// Base LTR embedding level (`0`).
    pub const LTR: Self = Self(0);
    /// Base RTL embedding level (`1`).
    pub const RTL: Self = Self(1);
    /// Maximum explicit embedding depth per UAX #9 (`125`).
    pub const MAX_EXPLICIT_DEPTH: u8 = 125;
    /// Maximum implicit embedding level after Rules I1/I2 (`126`, or `127` in worst case).
    pub const MAX_IMPLICIT_DEPTH: u8 = 126;

    /// Construct a validated [`BidiLevel`] clamped to `0..=127`.
    #[inline]
    pub const fn new(level: u8) -> Self {
        if level > 127 { Self(127) } else { Self(level) }
    }

    /// Raw numeric embedding level.
    #[inline]
    pub const fn number(self) -> u8 {
        self.0
    }

    /// Returns `true` if this level is even (LTR).
    #[inline]
    pub const fn is_ltr(self) -> bool {
        (self.0 & 1) == 0
    }

    /// Returns `true` if this level is odd (RTL).
    #[inline]
    pub const fn is_rtl(self) -> bool {
        (self.0 & 1) == 1
    }

    /// Horizontal [`Direction`] corresponding to this level's parity.
    #[inline]
    pub const fn direction(self) -> Direction {
        if self.is_rtl() {
            Direction::Rtl
        } else {
            Direction::Ltr
        }
    }

    /// Embedding direction as strong [`BidiClass`] (`L` for even, `R` for odd).
    #[inline]
    pub const fn strong_class(self) -> BidiClass {
        if self.is_rtl() {
            BidiClass::R
        } else {
            BidiClass::L
        }
    }

    /// Least greater odd level (UAX #9 X2/X4/X5a), or `None` if it exceeds `MAX_EXPLICIT_DEPTH` (`125`).
    #[inline]
    pub const fn next_odd(self) -> Option<Self> {
        let next = (self.0 + 1) | 1;
        if next <= Self::MAX_EXPLICIT_DEPTH {
            Some(Self(next))
        } else {
            None
        }
    }

    /// Least greater even level (UAX #9 X3/X5/X5b), or `None` if it exceeds `MAX_EXPLICIT_DEPTH` (`125`).
    #[inline]
    pub const fn next_even(self) -> Option<Self> {
        let next = (self.0 + 2) & !1;
        if next <= Self::MAX_EXPLICIT_DEPTH {
            Some(Self(next))
        } else {
            None
        }
    }

    /// Raise embedding level by `delta` (saturating at `127`).
    #[inline]
    pub const fn raise(self, delta: u8) -> Self {
        let next = self.0.saturating_add(delta);
        if next > 127 { Self(127) } else { Self(next) }
    }

    /// Lower embedding level by `delta` (saturating at `0`).
    #[inline]
    pub const fn lower(self, delta: u8) -> Self {
        Self(self.0.saturating_sub(delta))
    }

    /// Check whether `self` and `other` have the same directional parity.
    #[inline]
    pub const fn same_direction(self, other: Self) -> bool {
        (self.0 & 1) == (other.0 & 1)
    }
}

impl fmt::Display for BidiLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "L{}({})", self.0, self.direction())
    }
}

impl From<u8> for BidiLevel {
    #[inline]
    fn from(value: u8) -> Self {
        Self::new(value)
    }
}

impl From<BidiLevel> for u8 {
    #[inline]
    fn from(level: BidiLevel) -> Self {
        level.0
    }
}

// ============================================================================
// VisualRun, BidiLine & BidiParagraph
// ============================================================================

/// A contiguous directional run in visual left-to-right order on a single line.
///
/// Preserves exact logical character and UTF-8 byte ranges for round-trip caret mapping,
/// hit-testing, and text extraction, while providing L4-mirrored display text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualRun {
    /// Zero-based visual index of this run on its line (leftmost = `0`).
    pub visual_index: usize,
    /// Logical character index range `start..end` within the paragraph.
    pub logical_char_range: Range<usize>,
    /// Logical UTF-8 byte range `start..end` within the paragraph string.
    pub logical_byte_range: Range<usize>,
    /// Resolved UAX #9 embedding level for all characters in this run.
    pub level: BidiLevel,
    /// Horizontal direction (`Ltr` if `level` even, `Rtl` if `level` odd).
    pub direction: Direction,
    /// Original logical substring for this run.
    pub logical_text: String,
    /// Display substring in visual left-to-right glyph order with L4 mirroring applied
    /// to odd-level mirrored characters.
    pub visual_text: String,
    /// Number of characters mirrored by UAX #9 Rule L4 within this run.
    pub mirrored_char_count: usize,
}

impl VisualRun {
    /// Returns `true` if this run is right-to-left.
    #[inline]
    pub const fn is_rtl(&self) -> bool {
        self.direction.is_rtl()
    }

    /// Returns `true` if this run is left-to-right.
    #[inline]
    pub const fn is_ltr(&self) -> bool {
        self.direction.is_ltr()
    }

    /// Number of Unicode scalar values in this run.
    #[inline]
    pub const fn char_len(&self) -> usize {
        self.logical_char_range.end - self.logical_char_range.start
    }

    /// Number of UTF-8 bytes in this run.
    #[inline]
    pub const fn byte_len(&self) -> usize {
        self.logical_byte_range.end - self.logical_byte_range.start
    }

    /// Returns `true` if the run contains zero characters.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.logical_char_range.start >= self.logical_char_range.end
    }

    /// Shape Arabic letters inside this run into presentation forms (when RTL and containing
    /// Arabic letters) in logical order, then reverse for visual left-to-right emission.
    pub fn shaped_visual_text(&self) -> String {
        if !self.is_rtl() {
            return self.visual_text.clone();
        }
        let mirrored_logical: String = self
            .logical_text
            .chars()
            .map(class_tables::mirror_char)
            .collect();
        let shaped = shape_arabic_to_string(&mirrored_logical);
        shaped.chars().rev().collect()
    }
}

/// A resolved visual line slice within a [`BidiParagraph`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BidiLine {
    /// Logical character range covered by this line.
    pub logical_char_range: Range<usize>,
    /// Logical UTF-8 byte range covered by this line.
    pub logical_byte_range: Range<usize>,
    /// Paragraph base embedding level.
    pub base_level: BidiLevel,
    /// Post-L1 resolved levels for each character on this line (logical order).
    pub line_levels: Vec<BidiLevel>,
    /// Visual-to-logical character index mapping (indices relative to the paragraph).
    pub visual_order: Vec<usize>,
    /// Contiguous visual runs ordered left-to-right.
    pub visual_runs: Vec<VisualRun>,
    /// Concatenated visual display string (left-to-right, L4-mirrored).
    pub visual_text: String,
    /// `true` if any character on this line resolved to an odd (RTL) level.
    pub has_rtl: bool,
}

impl BidiLine {
    /// Number of characters on this line.
    #[inline]
    pub fn char_len(&self) -> usize {
        self.logical_char_range.end - self.logical_char_range.start
    }

    /// Returns `true` if the line is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.logical_char_range.start >= self.logical_char_range.end
    }

    /// Base direction of the enclosing paragraph.
    #[inline]
    pub const fn base_direction(&self) -> Direction {
        self.base_level.direction()
    }

    /// Return the visual run containing `logical_char_index`, if any.
    pub fn run_for_logical_char(&self, logical_char_index: usize) -> Option<&VisualRun> {
        self.visual_runs
            .iter()
            .find(|r| r.logical_char_range.contains(&logical_char_index))
    }

    /// Return the visual run containing `logical_byte_offset`, if any.
    pub fn run_for_logical_byte(&self, logical_byte_offset: usize) -> Option<&VisualRun> {
        self.visual_runs
            .iter()
            .find(|r| r.logical_byte_range.contains(&logical_byte_offset))
    }

    /// Concatenate all visual runs with Arabic contextual shaping applied to RTL runs.
    pub fn shaped_visual_text(&self) -> String {
        let mut out = String::with_capacity(self.visual_text.len());
        for run in &self.visual_runs {
            out.push_str(&run.shaped_visual_text());
        }
        out
    }
}

/// Complete resolved bidirectional paragraph produced by [`BidiEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BidiParagraph {
    /// Original paragraph text in logical order.
    pub text: String,
    /// Byte offset of every character in `text`, plus a final sentinel `text.len()`.
    pub char_byte_offsets: Vec<usize>,
    /// Original UAX #9 `BidiClass` of each character.
    pub original_classes: Vec<BidiClass>,
    /// Paragraph-level resolved embedding levels (after I1/I2, before line-specific L1).
    pub levels: Vec<BidiLevel>,
    /// Paragraph base embedding level (determined by P2/P3 or explicit override).
    pub base_level: BidiLevel,
    /// `true` if any character resolved to an odd (RTL) level or base level is RTL.
    pub has_rtl: bool,
    /// `true` if the paragraph contains explicit UAX #9 formatting controls.
    pub has_explicit_controls: bool,
    /// Underlying full UBA solver output (including optional diagnostic trace).
    pub solved: SolvedParagraph,
}

impl BidiParagraph {
    /// Resolve a single paragraph using default UAX #9 options and the specified `base_direction`.
    pub fn new(text: &str, base_direction: BaseDirection) -> Self {
        let options = UbaOptions {
            base_direction,
            ..UbaOptions::default()
        };
        Self::with_options(text, &options)
    }

    /// Resolve a single paragraph using explicit [`UbaOptions`].
    pub fn with_options(text: &str, options: &UbaOptions) -> Self {
        let solved = uba_solver::solve_paragraph(text, options);
        Self::from_solved(solved)
    }

    /// Wrap an already-solved [`SolvedParagraph`].
    pub fn from_solved(solved: SolvedParagraph) -> Self {
        Self {
            text: solved.text.clone(),
            char_byte_offsets: solved.char_byte_offsets.clone(),
            original_classes: solved.original_classes.clone(),
            levels: solved.resolved_levels.clone(),
            base_level: solved.base_level,
            has_rtl: solved.has_rtl,
            has_explicit_controls: solved.has_explicit_controls,
            solved,
        }
    }

    /// Number of Unicode scalar values in this paragraph.
    #[inline]
    pub fn char_len(&self) -> usize {
        self.levels.len()
    }

    /// Returns `true` if the paragraph has no characters.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }

    /// Paragraph base horizontal direction.
    #[inline]
    pub const fn base_direction(&self) -> Direction {
        self.base_level.direction()
    }

    /// Returns `true` if every character is level 0 (pure LTR fast path).
    #[inline]
    pub fn is_pure_ltr(&self) -> bool {
        !self.has_rtl && self.base_level.is_ltr()
    }

    /// UTF-8 byte range for a logical character index range.
    pub fn byte_range_for_chars(&self, char_range: Range<usize>) -> Range<usize> {
        let n = self.levels.len();
        let s = char_range.start.min(n);
        let e = char_range.end.min(n).max(s);
        let b_start = self
            .char_byte_offsets
            .get(s)
            .copied()
            .unwrap_or(self.text.len());
        let b_end = self
            .char_byte_offsets
            .get(e)
            .copied()
            .unwrap_or(self.text.len());
        b_start..b_end
    }

    /// Convert a UTF-8 byte offset (clamped to nearest valid char boundary) into a char index.
    pub fn byte_offset_to_char_index(&self, byte_offset: usize) -> usize {
        let clamped = byte_offset.min(self.text.len());
        match self.char_byte_offsets.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(insert_pos) => insert_pos.saturating_sub(1),
        }
    }

    /// Resolve visual runs for the entire paragraph as a single line (applying L1, L2, and L4).
    pub fn visual_line(&self) -> BidiLine {
        self.visual_line_for_char_range(0..self.char_len())
    }

    /// Resolve visual runs for a specific logical character range `char_range` (applying L1, L2, L4).
    pub fn visual_line_for_char_range(&self, char_range: Range<usize>) -> BidiLine {
        let reordered = uba_solver::reorder_line(&self.solved, char_range, true);
        BidiLine {
            logical_char_range: reordered.char_range,
            logical_byte_range: reordered.byte_range,
            base_level: self.base_level,
            line_levels: reordered.line_levels,
            visual_order: reordered.visual_order,
            visual_runs: reordered.visual_runs,
            visual_text: reordered.visual_text,
            has_rtl: reordered.has_rtl,
        }
    }

    /// Resolve visual runs for a specific UTF-8 byte range `byte_range`.
    pub fn visual_line_for_byte_range(&self, byte_range: Range<usize>) -> BidiLine {
        let c_start = self.byte_offset_to_char_index(byte_range.start);
        let c_end = self.byte_offset_to_char_index(byte_range.end);
        self.visual_line_for_char_range(c_start..c_end)
    }

    /// Convenience helper returning just the visual runs for the entire paragraph as one line.
    pub fn visual_runs(&self) -> Vec<VisualRun> {
        self.visual_line().visual_runs
    }

    /// Convenience helper returning the reordered, L4-mirrored display text for the whole paragraph.
    pub fn visual_text(&self) -> String {
        self.visual_line().visual_text
    }

    /// Build a [`BidiLineMapper`] for the entire paragraph using per-character advance widths.
    pub fn build_line_mapper(
        &self,
        char_widths: &[f64],
        line_origin_x: f64,
        line_top_y: f64,
        line_height: f64,
    ) -> BidiLineMapper {
        let reordered = uba_solver::reorder_line(&self.solved, 0..self.char_len(), true);
        BidiLineMapper::from_reordered_line(
            &self.text,
            &reordered,
            char_widths,
            line_origin_x,
            line_top_y,
            line_height,
            self.base_direction(),
        )
    }

    /// Build a [`BidiLineMapper`] for a wrapped sub-line using uniform glyph width (ideal for
    /// tests, monospace rendering, and rapid geometry checks).
    pub fn build_uniform_line_mapper(
        &self,
        char_range: Range<usize>,
        cell_width: f64,
        line_height: f64,
    ) -> BidiLineMapper {
        let reordered = uba_solver::reorder_line(&self.solved, char_range, true);
        BidiLineMapper::from_uniform_width(
            &self.text,
            &reordered,
            cell_width,
            line_height,
            self.base_direction(),
        )
    }

    /// Access the optional UBA diagnostic trace if `UbaOptions::record_trace` was enabled.
    pub fn trace(&self) -> Option<&UbaTrace> {
        self.solved.trace.as_ref()
    }
}

// ============================================================================
// High-Level BidiEngine Configuration & Orchestrator
// ============================================================================

/// Configuration for [`BidiEngine`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BidiEngineConfig {
    /// Default paragraph base direction policy (P2/P3).
    pub base_direction: BaseDirection,
    /// Apply UAX #9 Rule L4 glyph mirroring on odd-level runs.
    pub apply_mirroring: bool,
    /// Apply Arabic contextual presentation-form shaping when emitting display runs.
    pub shape_arabic_runs: bool,
    /// Digit shaping mode for document/paragraph output.
    pub digit_script: DigitScript,
    /// Record detailed intermediate UBA trace snapshots for inspection/debugging.
    pub record_trace: bool,
}

impl Default for BidiEngineConfig {
    fn default() -> Self {
        Self {
            base_direction: BaseDirection::AutoLtr,
            apply_mirroring: true,
            shape_arabic_runs: false,
            digit_script: DigitScript::European,
            record_trace: false,
        }
    }
}

/// Summary report of bidirectional properties across a multi-paragraph document.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DocumentBidiSummary {
    pub paragraph_count: usize,
    pub rtl_paragraph_count: usize,
    pub mixed_paragraph_count: usize,
    pub total_chars: usize,
    pub rtl_char_count: usize,
    pub explicit_control_count: usize,
    pub max_resolved_level: u8,
    pub suggested_document_direction: Direction,
}

/// High-level Unicode UAX #9 Bidirectional Layout & Mirroring Engine.
///
/// Coordinates character classification ([`class_tables`]), full UAX #9 resolution
/// ([`uba_solver`]), visual caret / hit-testing / split selection ([`visual_caret`]),
/// and document/table/list RTL mirroring ([`rtl_mirror`]).
#[derive(Debug, Clone, Default)]
pub struct BidiEngine {
    config: BidiEngineConfig,
}

impl BidiEngine {
    /// Create a new [`BidiEngine`] with default configuration (`BaseDirection::AutoLtr`).
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a [`BidiEngine`] with explicit configuration.
    pub fn with_config(config: BidiEngineConfig) -> Self {
        Self { config }
    }

    /// Current engine configuration.
    #[inline]
    pub fn config(&self) -> &BidiEngineConfig {
        &self.config
    }

    /// Mutable access to engine configuration.
    #[inline]
    pub fn config_mut(&mut self) -> &mut BidiEngineConfig {
        &mut self.config
    }

    /// Build [`UbaOptions`] from the current engine config and an optional direction override.
    pub fn uba_options(&self, direction_override: Option<BaseDirection>) -> UbaOptions {
        UbaOptions {
            base_direction: direction_override.unwrap_or(self.config.base_direction),
            record_trace: self.config.record_trace,
            apply_l3_combining_marks: true,
            apply_l4_mirroring: self.config.apply_mirroring,
        }
    }

    /// Classify a single Unicode scalar value using the bit-packed UAX #9 tables.
    #[inline]
    pub fn classify(&self, ch: char) -> BidiClass {
        class_tables::bidi_class(ch)
    }

    /// Mirror a single character according to `BidiMirroring.txt`.
    #[inline]
    pub fn mirror_char(&self, ch: char) -> char {
        class_tables::mirror_char(ch)
    }

    /// Resolve a single paragraph according to UAX #9.
    pub fn resolve_paragraph(&self, text: &str) -> BidiParagraph {
        let shaped_input = self.preprocess_digits(text);
        let opts = self.uba_options(None);
        BidiParagraph::with_options(&shaped_input, &opts)
    }

    /// Resolve a single paragraph with an explicit [`BaseDirection`] override.
    pub fn resolve_paragraph_with_direction(
        &self,
        text: &str,
        base_direction: BaseDirection,
    ) -> BidiParagraph {
        let shaped_input = self.preprocess_digits(text);
        let opts = self.uba_options(Some(base_direction));
        BidiParagraph::with_options(&shaped_input, &opts)
    }

    /// Split multi-paragraph text per UAX #9 Rule P1 and resolve every paragraph independently.
    pub fn resolve_document(&self, text: &str) -> Vec<BidiParagraph> {
        let shaped_input = self.preprocess_digits(text);
        let opts = self.uba_options(None);
        uba_solver::solve_document(&shaped_input, &opts)
            .into_iter()
            .map(BidiParagraph::from_solved)
            .collect()
    }

    /// Resolve a single visual line and return its ordered [`VisualRun`]s.
    pub fn resolve_visual_runs(&self, text: &str) -> Vec<VisualRun> {
        let para = self.resolve_paragraph(text);
        let line = para.visual_line();
        if self.config.shape_arabic_runs {
            line.visual_runs
                .into_iter()
                .map(|mut run| {
                    if run.is_rtl() {
                        run.visual_text = run.shaped_visual_text();
                    }
                    run
                })
                .collect()
        } else {
            line.visual_runs
        }
    }

    /// Produce visual left-to-right display text for a single-line paragraph.
    pub fn visual_display_text(&self, text: &str) -> String {
        let runs = self.resolve_visual_runs(text);
        let mut out = String::with_capacity(text.len());
        for run in runs {
            out.push_str(&run.visual_text);
        }
        out
    }

    /// Analyze a multi-paragraph document and produce directional statistics.
    pub fn summarize_document(&self, text: &str) -> DocumentBidiSummary {
        let paragraphs = self.resolve_document(text);
        let mut summary = DocumentBidiSummary {
            paragraph_count: paragraphs.len(),
            ..DocumentBidiSummary::default()
        };
        for p in &paragraphs {
            if p.base_level.is_rtl() {
                summary.rtl_paragraph_count += 1;
            }
            let mut has_even = false;
            let mut has_odd = false;
            for &lvl in &p.levels {
                summary.total_chars += 1;
                if lvl.is_rtl() {
                    summary.rtl_char_count += 1;
                    has_odd = true;
                } else {
                    has_even = true;
                }
                if lvl.number() > summary.max_resolved_level {
                    summary.max_resolved_level = lvl.number();
                }
            }
            if has_even && has_odd {
                summary.mixed_paragraph_count += 1;
            }
            summary.explicit_control_count += p
                .original_classes
                .iter()
                .filter(|c| c.is_explicit_formatting())
                .count();
        }
        summary.suggested_document_direction =
            if summary.rtl_paragraph_count * 2 > summary.paragraph_count {
                Direction::Rtl
            } else {
                Direction::Ltr
            };
        summary
    }

    /// Build a [`BidiLineMapper`] for interactive caret placement, selection, and hit-testing.
    pub fn build_caret_mapper(
        &self,
        text: &str,
        char_widths: &[f64],
        line_origin_x: f64,
        line_top_y: f64,
        line_height: f64,
    ) -> BidiLineMapper {
        let para = self.resolve_paragraph(text);
        para.build_line_mapper(char_widths, line_origin_x, line_top_y, line_height)
    }

    /// Mirror a [`Table`] model according to `direction`.
    pub fn mirror_table(&self, table: &Table, direction: Direction) -> Table {
        rtl_mirror::mirror_model_table(table, direction.to_mirror_direction())
    }

    /// Mirror a [`BorderFill`] model (`left` ↔ `right`).
    pub fn mirror_border_fill(&self, bf: &BorderFill, direction: Direction) -> BorderFill {
        rtl_mirror::mirror_model_border_fill(bf, direction.to_mirror_direction())
    }

    /// Mirror a [`RichBorderFill`] model (`left` ↔ `right`, diagonals).
    pub fn mirror_rich_border_fill(
        &self,
        bf: &RichBorderFill,
        direction: Direction,
    ) -> RichBorderFill {
        rtl_mirror::mirror_model_rich_border_fill(bf, direction.to_mirror_direction())
    }

    /// Mirror a [`ParaShape`] (`margin_left` ↔ `margin_right`, alignment, border spacing).
    pub fn mirror_para_shape(&self, ps: &ParaShape, direction: Direction) -> ParaShape {
        rtl_mirror::mirror_model_para_shape(ps, direction.to_mirror_direction())
    }

    /// Mirror a [`RichTabDef`] relative to `content_width`.
    pub fn mirror_tab_def(
        &self,
        tab_def: &RichTabDef,
        content_width: HwpUnit,
        direction: Direction,
    ) -> RichTabDef {
        rtl_mirror::mirror_model_tab_def(tab_def, content_width, direction.to_mirror_direction())
    }

    /// Mirror page or cell [`Margins`] (`left` ↔ `right`).
    pub fn mirror_margins(&self, margins: Margins, direction: Direction) -> Margins {
        rtl_mirror::mirror_model_margins(margins, direction.to_mirror_direction())
    }

    /// Convert digits according to the engine's configured [`DigitScript`].
    pub fn shape_digits(&self, text: &str) -> String {
        rtl_mirror::convert_digits(text, self.config.digit_script)
    }

    fn preprocess_digits(&self, text: &str) -> String {
        if self.config.digit_script == DigitScript::European {
            text.to_string()
        } else {
            rtl_mirror::convert_digits(text, self.config.digit_script)
        }
    }
}

//! Pure-Rust OpenType Universal Shaping Engine (USE) syllable classifier, state machine,
//! dotted-circle (`U+25CC`) recovery, canonical mark reordering, and feature masking.
//!
//! Implements the Microsoft/OpenType Universal Shaping Engine specification cleanly without
//! `unsafe` or external Unicode crates:
//! - Compact bit-packed range table encoding [`UseCategory`], [`UsePosition`], mark order,
//!   and structural flags with O(log N) binary search.
//! - Greedy longest-match cluster segmentation producing [`UseSyllableType`] spans:
//!   `StandardCluster`, `ViramaTerminatedCluster`, `SakotTerminatedCluster`, `NumberCluster`,
//!   `NumberJoinerTerminated`, `SymbolCluster`, `IndependentCluster`, `BrokenCluster`, and
//!   `NonCluster`.
//! - Canonical split-vowel decomposition (Sinhala, Tibetan, Balinese, Javanese, Chakma, etc.).
//! - Dotted-circle (`U+25CC`) insertion for malformed / broken clusters.
//! - Topographical pre-base matra / medial reordering and canonical combining-mark sorting
//!   respecting `CGJ` (`U+034F`) barriers.
//! - Per-glyph OpenType feature mask assignment (`rphf`, `pref`, `abvf`, `blwf`, `pstf`,
//!   `half`, `vatu`, `cjct`, `cfar`, `pres`, `abvs`, `blws`, `psts`, `haln`, `dist`, `abvm`,
//!   `blwm`).

use super::{
    ComplexGlyphItem, DOTTED_CIRCLE, FEAT_ABVF, FEAT_ABVM, FEAT_ABVS, FEAT_BLWF, FEAT_BLWM,
    FEAT_BLWS, FEAT_CCMP, FEAT_CFAR, FEAT_CJCT, FEAT_DIST, FEAT_HALF, FEAT_HALN, FEAT_LOCL,
    FEAT_PREF, FEAT_PRES, FEAT_PSTF, FEAT_PSTS, FEAT_RPHF, FEAT_VATU,
};
use crate::renderer::shaping::buffer::{
    GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_UNSAFE_TO_BREAK,
};

// ============================================================================
// 1. USE Categories, Positions & Compact Bit-Packed Entry Encoding
// ============================================================================

/// Canonical OpenType Universal Shaping Engine (USE) character categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum UseCategory {
    /// Other / non-USE punctuation, Latin, whitespace.
    #[default]
    O = 0,
    /// Base consonant or independent vowel acting as cluster base (`B`).
    B = 1,
    /// Combining Grapheme Joiner `U+034F` (`CGJ`).
    CGJ = 2,
    /// Consonant Medial (`CM`).
    CM = 3,
    /// Consonant with Stacker (`CS`).
    CS = 4,
    /// Final consonant (`F`).
    F = 5,
    /// Final modifier (`FM`).
    FM = 6,
    /// Generic base: `U+25CC` dotted circle, `U+00A0` NBSP, placeholders (`GB`).
    GB = 7,
    /// Halant / Virama (`H`).
    H = 8,
    /// Halant Number / Number Joiner (`HN`).
    HN = 9,
    /// Independent base / Base_Other (`IND`).
    IND = 10,
    /// Medial consonant / Ra-like medial (`M`).
    M = 11,
    /// Base numeral (`N`).
    N = 12,
    /// Repha (`R`).
    R = 13,
    /// Symbol base (`S`).
    S = 14,
    /// Symbol modifier (`SM`).
    SM = 15,
    /// Consonant subjoined (`SUB`).
    SUB = 16,
    /// Dependent vowel (`V`).
    V = 17,
    /// Vowel modifier (`VM`).
    VM = 18,
    /// Variation selector (`VS`).
    VS = 19,
    /// Zero Width Non-Joiner `U+200C` (`ZWNJ`).
    ZWNJ = 20,
    /// Zero Width Joiner `U+200D` (`ZWJ`).
    ZWJ = 21,
    /// Word Joiner `U+2060` (`WJ`).
    WJ = 22,
    /// Sakot / invisible stacker (`IS`).
    IS = 23,
    /// Halant or Vowel Modifier (`HVM`).
    HVM = 24,
    /// Nukta / consonant modifier below (`NUKTA`).
    Nukta = 25,
}

impl UseCategory {
    /// Decode a raw `u8` discriminant into a [`UseCategory`].
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::B,
            2 => Self::CGJ,
            3 => Self::CM,
            4 => Self::CS,
            5 => Self::F,
            6 => Self::FM,
            7 => Self::GB,
            8 => Self::H,
            9 => Self::HN,
            10 => Self::IND,
            11 => Self::M,
            12 => Self::N,
            13 => Self::R,
            14 => Self::S,
            15 => Self::SM,
            16 => Self::SUB,
            17 => Self::V,
            18 => Self::VM,
            19 => Self::VS,
            20 => Self::ZWNJ,
            21 => Self::ZWJ,
            22 => Self::WJ,
            23 => Self::IS,
            24 => Self::HVM,
            25 => Self::Nukta,
            _ => Self::O,
        }
    }

    /// Encode this category to its compact `u8` discriminant.
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Canonical USE mnemonic tag for diagnostics and debugging.
    #[inline]
    pub const fn short_name(self) -> &'static str {
        match self {
            Self::O => "O",
            Self::B => "B",
            Self::CGJ => "CGJ",
            Self::CM => "CM",
            Self::CS => "CS",
            Self::F => "F",
            Self::FM => "FM",
            Self::GB => "GB",
            Self::H => "H",
            Self::HN => "HN",
            Self::IND => "IND",
            Self::M => "M",
            Self::N => "N",
            Self::R => "R",
            Self::S => "S",
            Self::SM => "SM",
            Self::SUB => "SUB",
            Self::V => "V",
            Self::VM => "VM",
            Self::VS => "VS",
            Self::ZWNJ => "ZWNJ",
            Self::ZWJ => "ZWJ",
            Self::WJ => "WJ",
            Self::IS => "IS",
            Self::HVM => "HVM",
            Self::Nukta => "NUKTA",
        }
    }

    /// True if this category represents a combining mark or dependent attachment that cannot
    /// legally start a well-formed cluster without a base.
    #[inline]
    pub const fn is_dependent_mark(self) -> bool {
        matches!(
            self,
            Self::CM
                | Self::F
                | Self::FM
                | Self::H
                | Self::HN
                | Self::M
                | Self::SM
                | Self::SUB
                | Self::V
                | Self::VM
                | Self::IS
                | Self::HVM
                | Self::Nukta
        )
    }

    /// True if this category represents a cluster-initiating base glyph.
    #[inline]
    pub const fn is_base(self) -> bool {
        matches!(self, Self::B | Self::GB)
    }
}

/// Positional sub-class for USE dependent vowels, medials, finals, and modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum UsePosition {
    #[default]
    None = 0,
    /// Visually precedes the base consonant (`Pre`).
    Pre = 1,
    /// Positioned above the base (`Abv`).
    Abv = 2,
    /// Positioned below the base (`Blw`).
    Blw = 3,
    /// Positioned to the right / after the base (`Pst`).
    Pst = 4,
    /// Pre-base and post-base multipart vowel (should decompose prior to reordering).
    PreAndPst = 5,
    /// Above and below multipart mark.
    AbvAndBlw = 6,
    /// Overstruck / centered mark.
    Overstruck = 7,
}

impl UsePosition {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Pre,
            2 => Self::Abv,
            3 => Self::Blw,
            4 => Self::Pst,
            5 => Self::PreAndPst,
            6 => Self::AbvAndBlw,
            7 => Self::Overstruck,
            _ => Self::None,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Bit flags stored inside the compact 16-bit packed USE table value.
pub const USE_FLAG_NONE: u8 = 0;
/// Character is a split two-part vowel that should decompose before USE segmentation.
pub const USE_FLAG_SPLIT_VOWEL: u8 = 1 << 0;
/// Character is a combining non-spacing mark (`Mn`).
pub const USE_FLAG_IS_MARK: u8 = 1 << 1;

/// Full decoded USE character classification record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UseCharInfo {
    pub category: UseCategory,
    pub position: UsePosition,
    /// Sub-ordering rank within the same category/position (`0..=15`).
    pub mark_order: u8,
    pub flags: u8,
}

impl UseCharInfo {
    pub const OTHER: Self = Self {
        category: UseCategory::O,
        position: UsePosition::None,
        mark_order: 0,
        flags: 0,
    };

    #[inline]
    pub const fn pack(
        category: UseCategory,
        position: UsePosition,
        mark_order: u8,
        flags: u8,
    ) -> u16 {
        ((category as u16) & 0x1F)
            | (((position as u16) & 0x07) << 5)
            | (((mark_order as u16) & 0x0F) << 8)
            | (((flags as u16) & 0x0F) << 12)
    }

    #[inline]
    pub const fn unpack(packed: u16) -> Self {
        Self {
            category: UseCategory::from_u8((packed & 0x1F) as u8),
            position: UsePosition::from_u8(((packed >> 5) & 0x07) as u8),
            mark_order: ((packed >> 8) & 0x0F) as u8,
            flags: ((packed >> 12) & 0x0F) as u8,
        }
    }

    #[inline]
    pub const fn is_mark(self) -> bool {
        (self.flags & USE_FLAG_IS_MARK) != 0 || self.category.is_dependent_mark()
    }

    #[inline]
    pub const fn is_split_vowel(self) -> bool {
        (self.flags & USE_FLAG_SPLIT_VOWEL) != 0
    }
}

/// Compact bit-packed range entry (`10` bytes per entry with padding -> `12` bytes).
#[derive(Debug, Clone, Copy)]
struct UseRangeEntry {
    start: u32,
    end: u32,
    packed: u16,
}

const fn e(
    start: u32,
    end: u32,
    cat: UseCategory,
    pos: UsePosition,
    order: u8,
    flags: u8,
) -> UseRangeEntry {
    UseRangeEntry {
        start,
        end,
        packed: UseCharInfo::pack(cat, pos, order, flags),
    }
}

/// Sorted, non-overlapping compact bit-packed USE property table covering major USE scripts
/// and controls. Queried in O(log N) time with zero heap allocation.
const USE_TABLE: &[UseRangeEntry] = &[
    // Generic bases & common joiners/controls
    e(0x00A0, 0x00A0, UseCategory::GB, UsePosition::None, 0, 0), // NBSP
    e(
        0x034F,
        0x034F,
        UseCategory::CGJ,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ), // CGJ
    // Devanagari (U+0900..=U+097F) for USE fallback compatibility
    e(
        0x0900,
        0x0902,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x0903, 0x0903, UseCategory::VM, UsePosition::Pst, 2, 0),
    e(0x0904, 0x0914, UseCategory::B, UsePosition::None, 0, 0),
    e(0x0915, 0x0939, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x093A,
        0x093A,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x093B, 0x093B, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x093C,
        0x093C,
        UseCategory::Nukta,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x093D, 0x093D, UseCategory::B, UsePosition::None, 0, 0),
    e(0x093E, 0x093E, UseCategory::V, UsePosition::Pst, 1, 0),
    e(0x093F, 0x093F, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x0940, 0x0940, UseCategory::V, UsePosition::Pst, 2, 0),
    e(
        0x0941,
        0x0944,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0945,
        0x0948,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x0949, 0x094C, UseCategory::V, UsePosition::Pst, 2, 0),
    e(
        0x094D,
        0x094D,
        UseCategory::H,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x094E, 0x094E, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x094F, 0x094F, UseCategory::V, UsePosition::Pst, 2, 0),
    e(0x0950, 0x0950, UseCategory::IND, UsePosition::None, 0, 0),
    e(
        0x0951,
        0x0951,
        UseCategory::VM,
        UsePosition::Abv,
        3,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0952,
        0x0952,
        UseCategory::VM,
        UsePosition::Blw,
        3,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0953,
        0x0954,
        UseCategory::VM,
        UsePosition::Abv,
        3,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0955,
        0x0955,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0956,
        0x0957,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x0958, 0x0961, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x0962,
        0x0963,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x0966, 0x096F, UseCategory::N, UsePosition::None, 0, 0),
    e(0x0971, 0x097F, UseCategory::B, UsePosition::None, 0, 0),
    // Sinhala (U+0D80..=U+0DFF) — native USE script
    e(
        0x0D81,
        0x0D81,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x0D82, 0x0D83, UseCategory::VM, UsePosition::Pst, 2, 0),
    e(0x0D85, 0x0D96, UseCategory::B, UsePosition::None, 0, 0),
    e(0x0D9A, 0x0DC6, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x0DCA,
        0x0DCA,
        UseCategory::H,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x0DCF, 0x0DD1, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x0DD2,
        0x0DD3,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0DD4,
        0x0DD4,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0DD6,
        0x0DD6,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x0DD8, 0x0DD8, UseCategory::V, UsePosition::Pst, 1, 0),
    e(0x0DD9, 0x0DD9, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0x0DDA,
        0x0DDE,
        UseCategory::V,
        UsePosition::PreAndPst,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(0x0DDF, 0x0DDF, UseCategory::V, UsePosition::Pst, 2, 0),
    e(0x0DE6, 0x0DEF, UseCategory::N, UsePosition::None, 0, 0),
    e(0x0DF2, 0x0DF3, UseCategory::V, UsePosition::Pst, 3, 0),
    // Tibetan (U+0F00..=U+0FFF) — native USE script
    e(0x0F00, 0x0F00, UseCategory::B, UsePosition::None, 0, 0),
    e(0x0F01, 0x0F17, UseCategory::S, UsePosition::None, 0, 0),
    e(
        0x0F18,
        0x0F19,
        UseCategory::VM,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x0F20, 0x0F29, UseCategory::N, UsePosition::None, 0, 0),
    e(
        0x0F35,
        0x0F35,
        UseCategory::FM,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F37,
        0x0F37,
        UseCategory::FM,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F39,
        0x0F39,
        UseCategory::Nukta,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x0F3E, 0x0F3E, UseCategory::VM, UsePosition::Pst, 2, 0),
    e(0x0F3F, 0x0F3F, UseCategory::VM, UsePosition::Pre, 2, 0),
    e(0x0F40, 0x0F6C, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x0F71,
        0x0F71,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F72,
        0x0F72,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F73,
        0x0F73,
        UseCategory::V,
        UsePosition::AbvAndBlw,
        2,
        USE_FLAG_SPLIT_VOWEL | USE_FLAG_IS_MARK,
    ),
    e(
        0x0F74,
        0x0F74,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F75,
        0x0F75,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_SPLIT_VOWEL | USE_FLAG_IS_MARK,
    ),
    e(
        0x0F76,
        0x0F79,
        UseCategory::V,
        UsePosition::AbvAndBlw,
        2,
        USE_FLAG_SPLIT_VOWEL | USE_FLAG_IS_MARK,
    ),
    e(
        0x0F7A,
        0x0F7D,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F7E,
        0x0F7E,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x0F7F, 0x0F7F, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(
        0x0F80,
        0x0F80,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F81,
        0x0F81,
        UseCategory::V,
        UsePosition::AbvAndBlw,
        2,
        USE_FLAG_SPLIT_VOWEL | USE_FLAG_IS_MARK,
    ),
    e(
        0x0F82,
        0x0F83,
        UseCategory::VM,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F84,
        0x0F84,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0F86,
        0x0F87,
        UseCategory::VM,
        UsePosition::Abv,
        3,
        USE_FLAG_IS_MARK,
    ),
    e(0x0F88, 0x0F8C, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x0F8D,
        0x0FBC,
        UseCategory::SUB,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x0FC6,
        0x0FC6,
        UseCategory::SM,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    // Tagalog / Hanunoo / Buhid / Tagbanwa (U+1700..=U+177F)
    e(0x1700, 0x1711, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1712,
        0x1712,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1713,
        0x1713,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1714,
        0x1715,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1720, 0x1731, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1732,
        0x1732,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1733,
        0x1733,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1734,
        0x1734,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1740, 0x1751, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1752,
        0x1752,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1753,
        0x1753,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1760, 0x1770, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1772,
        0x1772,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1773,
        0x1773,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    // Limbu (U+1900..=U+194F)
    e(0x1900, 0x191E, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1920,
        0x1921,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1922,
        0x1922,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1923, 0x1926, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1927,
        0x1928,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1929, 0x192B, UseCategory::M, UsePosition::Pst, 1, 0),
    e(0x1930, 0x1931, UseCategory::F, UsePosition::Pst, 1, 0),
    e(
        0x1932,
        0x1932,
        UseCategory::VM,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1933, 0x1938, UseCategory::F, UsePosition::Pst, 2, 0),
    e(
        0x1939,
        0x1939,
        UseCategory::FM,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x193A,
        0x193A,
        UseCategory::FM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x193B,
        0x193B,
        UseCategory::FM,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1946, 0x194F, UseCategory::N, UsePosition::None, 0, 0),
    // Buginese (U+1A00..=U+1A1F)
    e(0x1A00, 0x1A16, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1A17,
        0x1A17,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A18,
        0x1A18,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1A19, 0x1A19, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x1A1A, 0x1A1A, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1A1B,
        0x1A1B,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    // Tai Tham (U+1A20..=U+1AAF)
    e(0x1A20, 0x1A54, UseCategory::B, UsePosition::None, 0, 0),
    e(0x1A55, 0x1A55, UseCategory::M, UsePosition::Pre, 1, 0),
    e(
        0x1A56,
        0x1A56,
        UseCategory::M,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1A57, 0x1A57, UseCategory::M, UsePosition::Pst, 1, 0),
    e(
        0x1A58,
        0x1A5E,
        UseCategory::F,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A60,
        0x1A60,
        UseCategory::IS,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ), // SAKOT
    e(0x1A61, 0x1A61, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1A62,
        0x1A62,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1A63, 0x1A64, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1A65,
        0x1A68,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A69,
        0x1A6A,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A6B,
        0x1A6C,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1A6D, 0x1A6D, UseCategory::V, UsePosition::Pst, 2, 0),
    e(0x1A6E, 0x1A72, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0x1A73,
        0x1A74,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A75,
        0x1A79,
        UseCategory::VM,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1A7A,
        0x1A7C,
        UseCategory::FM,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1A80, 0x1A99, UseCategory::N, UsePosition::None, 0, 0),
    // Balinese (U+1B00..=U+1B7F)
    e(
        0x1B00,
        0x1B02,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B03,
        0x1B03,
        UseCategory::R,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ), // SURANG (Repha)
    e(0x1B04, 0x1B04, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0x1B05, 0x1B33, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1B34,
        0x1B34,
        UseCategory::Nukta,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1B35, 0x1B35, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1B36,
        0x1B37,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B38,
        0x1B3A,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B3B,
        0x1B3B,
        UseCategory::V,
        UsePosition::AbvAndBlw,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(
        0x1B3C,
        0x1B3C,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B3D,
        0x1B3D,
        UseCategory::V,
        UsePosition::PreAndPst,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(0x1B3E, 0x1B3F, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0x1B40,
        0x1B41,
        UseCategory::V,
        UsePosition::PreAndPst,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(
        0x1B42,
        0x1B42,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B43,
        0x1B43,
        UseCategory::V,
        UsePosition::PreAndPst,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(0x1B44, 0x1B44, UseCategory::H, UsePosition::Pst, 0, 0), // ADEG ADEG
    e(0x1B45, 0x1B4C, UseCategory::B, UsePosition::None, 0, 0),
    e(0x1B50, 0x1B59, UseCategory::N, UsePosition::None, 0, 0),
    e(0x1B61, 0x1B6A, UseCategory::S, UsePosition::None, 0, 0),
    e(
        0x1B6B,
        0x1B73,
        UseCategory::SM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    // Sundanese (U+1B80..=U+1BBF)
    e(
        0x1B80,
        0x1B80,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1B81,
        0x1B81,
        UseCategory::F,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1B82, 0x1B82, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0x1B83, 0x1BA0, UseCategory::B, UsePosition::None, 0, 0),
    e(0x1BA1, 0x1BA1, UseCategory::M, UsePosition::Pst, 1, 0),
    e(
        0x1BA2,
        0x1BA3,
        UseCategory::M,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1BA4,
        0x1BA4,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1BA5,
        0x1BA5,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BA6, 0x1BA6, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x1BA7, 0x1BA7, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1BA8,
        0x1BA9,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BAA, 0x1BAA, UseCategory::H, UsePosition::Pst, 0, 0),
    e(
        0x1BAB,
        0x1BAB,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1BAC,
        0x1BAD,
        UseCategory::SUB,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BAE, 0x1BAF, UseCategory::B, UsePosition::None, 0, 0),
    e(0x1BB0, 0x1BB9, UseCategory::N, UsePosition::None, 0, 0),
    // Batak (U+1BC0..=U+1BFF)
    e(0x1BC0, 0x1BE5, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1BE6,
        0x1BE6,
        UseCategory::Nukta,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BE7, 0x1BE7, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1BE8,
        0x1BE9,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BEA, 0x1BEC, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x1BED,
        0x1BED,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BEE, 0x1BEE, UseCategory::V, UsePosition::Pst, 2, 0),
    e(
        0x1BEF,
        0x1BF1,
        UseCategory::F,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1BF2, 0x1BF3, UseCategory::H, UsePosition::Pst, 0, 0),
    // Lepcha (U+1C00..=U+1C4F)
    e(0x1C00, 0x1C23, UseCategory::B, UsePosition::None, 0, 0),
    e(0x1C24, 0x1C25, UseCategory::M, UsePosition::Pst, 1, 0),
    e(0x1C26, 0x1C26, UseCategory::V, UsePosition::Pst, 1, 0),
    e(0x1C27, 0x1C28, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x1C29, 0x1C2B, UseCategory::V, UsePosition::Pst, 2, 0),
    e(
        0x1C2C,
        0x1C2C,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1C2D,
        0x1C33,
        UseCategory::F,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1C34, 0x1C35, UseCategory::VM, UsePosition::Pre, 1, 0),
    e(
        0x1C36,
        0x1C36,
        UseCategory::FM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1C37,
        0x1C37,
        UseCategory::Nukta,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1C40, 0x1C49, UseCategory::N, UsePosition::None, 0, 0),
    e(0x1C4D, 0x1C4F, UseCategory::B, UsePosition::None, 0, 0),
    // Vedic Extensions (U+1CD0..=U+1CFF)
    e(
        0x1CD0,
        0x1CD2,
        UseCategory::VM,
        UsePosition::Abv,
        4,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1CD4,
        0x1CD9,
        UseCategory::VM,
        UsePosition::Blw,
        4,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1CDA,
        0x1CDB,
        UseCategory::VM,
        UsePosition::Abv,
        4,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1CDC,
        0x1CDF,
        UseCategory::VM,
        UsePosition::Blw,
        4,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1CE0,
        0x1CE0,
        UseCategory::VM,
        UsePosition::Abv,
        4,
        USE_FLAG_IS_MARK,
    ),
    // Format controls & generic base
    e(0x200C, 0x200C, UseCategory::ZWNJ, UsePosition::None, 0, 0),
    e(0x200D, 0x200D, UseCategory::ZWJ, UsePosition::None, 0, 0),
    e(0x2060, 0x2060, UseCategory::WJ, UsePosition::None, 0, 0),
    e(0x25CC, 0x25CC, UseCategory::GB, UsePosition::None, 0, 0), // DOTTED CIRCLE
    // Syloti Nagri (U+A800..=U+A82F)
    e(0xA800, 0xA801, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0xA802,
        0xA802,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA803, 0xA805, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0xA806,
        0xA806,
        UseCategory::H,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0xA807, 0xA80A, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0xA80B,
        0xA80B,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA80C, 0xA822, UseCategory::B, UsePosition::None, 0, 0),
    e(0xA823, 0xA824, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0xA825,
        0xA825,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xA826,
        0xA826,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA827, 0xA827, UseCategory::V, UsePosition::Pst, 2, 0),
    // Saurashtra (U+A880..=U+A8DF)
    e(0xA880, 0xA881, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0xA882, 0xA8B3, UseCategory::B, UsePosition::None, 0, 0),
    e(0xA8B4, 0xA8C3, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0xA8C4,
        0xA8C4,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xA8C5,
        0xA8C5,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA8D0, 0xA8D9, UseCategory::N, UsePosition::None, 0, 0),
    // Javanese (U+A980..=U+A9DF)
    e(
        0xA980,
        0xA981,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xA982,
        0xA982,
        UseCategory::R,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ), // LAYAR (Repha)
    e(0xA983, 0xA983, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0xA984, 0xA9B2, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0xA9B3,
        0xA9B3,
        UseCategory::Nukta,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0xA9B4, 0xA9B5, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0xA9B6,
        0xA9B7,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xA9B8,
        0xA9B9,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA9BA, 0xA9BB, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0xA9BC,
        0xA9BC,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xA9BD,
        0xA9BD,
        UseCategory::CM,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA9BE, 0xA9BE, UseCategory::M, UsePosition::Pst, 1, 0),
    e(
        0xA9BF,
        0xA9BF,
        UseCategory::M,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xA9C0, 0xA9C0, UseCategory::H, UsePosition::Pst, 0, 0), // PANGKON
    e(0xA9D0, 0xA9D9, UseCategory::N, UsePosition::None, 0, 0),
    // Cham (U+AA00..=U+AA5F)
    e(0xAA00, 0xAA28, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0xAA29,
        0xAA2C,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xAA2D,
        0xAA2D,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xAA2E,
        0xAA2E,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0xAA2F, 0xAA30, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0xAA31,
        0xAA31,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xAA32,
        0xAA32,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0xAA33, 0xAA33, UseCategory::M, UsePosition::Pst, 1, 0),
    e(0xAA34, 0xAA34, UseCategory::M, UsePosition::Pre, 1, 0),
    e(
        0xAA35,
        0xAA36,
        UseCategory::M,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xAA40, 0xAA42, UseCategory::F, UsePosition::Pst, 1, 0),
    e(
        0xAA43,
        0xAA43,
        UseCategory::F,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xAA44, 0xAA4B, UseCategory::F, UsePosition::Pst, 1, 0),
    e(
        0xAA4C,
        0xAA4C,
        UseCategory::F,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(0xAA4D, 0xAA4D, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0xAA50, 0xAA59, UseCategory::N, UsePosition::None, 0, 0),
    // Meetei Mayek Extensions & Main (U+AAE0..=U+ABFF)
    e(0xAAE0, 0xAAEA, UseCategory::B, UsePosition::None, 0, 0),
    e(0xAAEB, 0xAAEB, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0xAAEC,
        0xAAEC,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0xAAED,
        0xAAED,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xAAEE, 0xAAEF, UseCategory::V, UsePosition::Pst, 1, 0),
    e(0xAAF5, 0xAAF5, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(
        0xAAF6,
        0xAAF6,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0xABC0, 0xABE2, UseCategory::B, UsePosition::None, 0, 0),
    e(0xABE3, 0xABE4, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0xABE5,
        0xABE5,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xABE6, 0xABE7, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0xABE8,
        0xABE8,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0xABE9, 0xABEA, UseCategory::V, UsePosition::Pst, 2, 0),
    e(0xABEC, 0xABEC, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(
        0xABED,
        0xABED,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0xABF0, 0xABF9, UseCategory::N, UsePosition::None, 0, 0),
    // Variation Selectors (U+FE00..=U+FE0F)
    e(
        0xFE00,
        0xFE0F,
        UseCategory::VS,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ),
    // Brahmi Number Joiner & Chakma (SMP U+1107F..=U+1114F)
    e(
        0x1107F,
        0x1107F,
        UseCategory::HN,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ), // Brahmi Number Joiner
    e(
        0x11100,
        0x11102,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x11103, 0x11126, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x11127,
        0x11129,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1112A,
        0x1112B,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x1112C, 0x1112C, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0x1112D,
        0x1112D,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x1112E,
        0x1112F,
        UseCategory::V,
        UsePosition::AbvAndBlw,
        2,
        USE_FLAG_SPLIT_VOWEL | USE_FLAG_IS_MARK,
    ),
    e(
        0x11130,
        0x11130,
        UseCategory::V,
        UsePosition::Abv,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x11131,
        0x11132,
        UseCategory::V,
        UsePosition::Blw,
        2,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x11133,
        0x11134,
        UseCategory::H,
        UsePosition::Abv,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x11136, 0x1113F, UseCategory::N, UsePosition::None, 0, 0),
    // Grantha (U+11300..=U+1137F)
    e(
        0x11300,
        0x11301,
        UseCategory::VM,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x11302, 0x11303, UseCategory::VM, UsePosition::Pst, 1, 0),
    e(0x11305, 0x11339, UseCategory::B, UsePosition::None, 0, 0),
    e(
        0x1133B,
        0x1133C,
        UseCategory::Nukta,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(0x1133E, 0x11340, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x11341,
        0x11344,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(0x11347, 0x11348, UseCategory::V, UsePosition::Pre, 1, 0),
    e(
        0x1134B,
        0x1134C,
        UseCategory::V,
        UsePosition::PreAndPst,
        2,
        USE_FLAG_SPLIT_VOWEL,
    ),
    e(0x1134D, 0x1134D, UseCategory::H, UsePosition::Pst, 0, 0),
    // Siddham (U+11580..=U+115FF)
    e(0x11580, 0x115B5, UseCategory::B, UsePosition::None, 0, 0),
    e(0x115B8, 0x115B8, UseCategory::V, UsePosition::Pst, 1, 0),
    e(0x115B9, 0x115B9, UseCategory::V, UsePosition::Pre, 1, 0),
    e(0x115BA, 0x115BA, UseCategory::V, UsePosition::Pst, 1, 0),
    e(
        0x115BB,
        0x115BD,
        UseCategory::V,
        UsePosition::Blw,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x115BE,
        0x115BE,
        UseCategory::V,
        UsePosition::Abv,
        1,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x115BF,
        0x115BF,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    e(
        0x115C0,
        0x115C0,
        UseCategory::Nukta,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    // Kaithi / General Number Joiner (U+110BD, U+110CD handled; U+11C3F Bhaiksuki etc.)
    e(
        0x11C3F,
        0x11C3F,
        UseCategory::H,
        UsePosition::Blw,
        0,
        USE_FLAG_IS_MARK,
    ),
    // Variation Selectors Supplement (U+E0100..=U+E01EF)
    e(
        0xE0100,
        0xE01EF,
        UseCategory::VS,
        UsePosition::None,
        0,
        USE_FLAG_IS_MARK,
    ),
];

/// Classify any Unicode scalar value into its [`UseCharInfo`] via O(log N) binary search
/// over the compact bit-packed [`USE_TABLE`].
#[inline]
pub fn classify_use_char(ch: char) -> UseCharInfo {
    let cp = ch as u32;
    let mut lo = 0usize;
    let mut hi = USE_TABLE.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = USE_TABLE[mid];
        if cp < entry.start {
            hi = mid;
        } else if cp > entry.end {
            lo = mid + 1;
        } else {
            return UseCharInfo::unpack(entry.packed);
        }
    }
    // Check Unicode general fallback for ASCII digits / symbols if explicitly needed
    if ch == '\u{2010}' || ch == '\u{2011}' {
        return UseCharInfo {
            category: UseCategory::O,
            position: UsePosition::None,
            mark_order: 0,
            flags: 0,
        };
    }
    UseCharInfo::OTHER
}

/// Verify table monotonicity (used in unit tests to guarantee binary search soundness).
#[cfg(test)]
pub(crate) fn verify_use_table_sorted() -> bool {
    for pair in USE_TABLE.windows(2) {
        if pair[0].start > pair[0].end || pair[0].end >= pair[1].start {
            return false;
        }
    }
    true
}

// ============================================================================
// 2. Canonical Split-Vowel Decomposition for USE Scripts
// ============================================================================

/// Decompose multi-part USE dependent vowels into canonical ordered components prior to
/// syllable segmentation and pre-base reordering.
pub fn decompose_use_vowel(ch: char) -> Option<&'static [char]> {
    match ch {
        // Sinhala two-part vowels
        '\u{0DDA}' => Some(&['\u{0DD9}', '\u{0DCA}']), // KOMBUVA + AL-LAKUNA
        '\u{0DDB}' => Some(&['\u{0DD9}', '\u{0DD9}']), // KOMBU DEKA
        '\u{0DDC}' => Some(&['\u{0DD9}', '\u{0DCF}']), // KOMBUVA + AELA-PILLA
        '\u{0DDD}' => Some(&['\u{0DD9}', '\u{0DCF}', '\u{0DCA}']), // KOMBUVA + AELA-PILLA + AL-LAKUNA
        '\u{0DDE}' => Some(&['\u{0DD9}', '\u{0DDF}']),             // KOMBUVA + GAYANUKITTA
        // Tibetan canonical vowel decompositions
        '\u{0F73}' => Some(&['\u{0F71}', '\u{0F72}']),
        '\u{0F75}' => Some(&['\u{0F71}', '\u{0F74}']),
        '\u{0F76}' => Some(&['\u{0FB2}', '\u{0F80}']),
        '\u{0F77}' => Some(&['\u{0FB2}', '\u{0F71}', '\u{0F80}']),
        '\u{0F78}' => Some(&['\u{0FB3}', '\u{0F80}']),
        '\u{0F79}' => Some(&['\u{0FB3}', '\u{0F71}', '\u{0F80}']),
        '\u{0F81}' => Some(&['\u{0F71}', '\u{0F80}']),
        // Balinese two-part vowels
        '\u{1B3B}' => Some(&['\u{1B3A}', '\u{1B35}']),
        '\u{1B3D}' => Some(&['\u{1B3C}', '\u{1B35}']),
        '\u{1B40}' => Some(&['\u{1B3E}', '\u{1B35}']),
        '\u{1B41}' => Some(&['\u{1B3F}', '\u{1B35}']),
        '\u{1B43}' => Some(&['\u{1B42}', '\u{1B35}']),
        // Chakma two-part vowels
        '\u{1112E}' => Some(&['\u{11131}', '\u{11127}']),
        '\u{1112F}' => Some(&['\u{11132}', '\u{11127}']),
        // Grantha two-part vowels
        '\u{1134B}' => Some(&['\u{11347}', '\u{1133E}']),
        '\u{1134C}' => Some(&['\u{11347}', '\u{11357}']),
        _ => None,
    }
}

/// Expand any multi-part USE vowels in `items` in-place, preserving cluster IDs and marking
/// decomposed pieces with `is_decomposed = true`. Returns the number of decompositions performed.
pub fn expand_use_split_vowels(items: &mut Vec<ComplexGlyphItem>) -> usize {
    let mut decomposed = 0usize;
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter() {
        if let Some(parts) = decompose_use_vowel(item.codepoint) {
            decomposed += 1;
            for (idx, &cp) in parts.iter().enumerate() {
                let info = classify_use_char(cp);
                let mut piece = *item;
                piece.codepoint = cp;
                piece.category = info.category.as_u8();
                piece.position = info.position.as_u8();
                piece.is_decomposed = true;
                if idx > 0 {
                    piece.flags &= !GLYPH_FLAG_CLUSTER_START;
                    piece.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                }
                if info.is_mark() {
                    piece.flags |= GLYPH_FLAG_IS_MARK;
                }
                out.push(piece);
            }
        } else {
            out.push(*item);
        }
    }
    if decomposed > 0 {
        *items = out;
    }
    decomposed
}

// ============================================================================
// 3. USE Syllable Grammar & State Machine
// ============================================================================

/// Syllable cluster types recognized by the USE state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum UseSyllableType {
    /// Standard base + optional consonant stack + medials + vowels + modifiers + finals.
    StandardCluster = 0,
    /// Numeral cluster `<N> (<HN> <N>)*`.
    NumberCluster = 1,
    /// Numeral cluster ending with a trailing number joiner `<N> (<HN> <N>)* <HN>`.
    NumberJoinerTerminated = 2,
    /// Symbol cluster `<S> <VS>? <SM>*`.
    SymbolCluster = 3,
    /// Consonant stack ending with a trailing Halant/Virama (explicit virama / half-form).
    ViramaTerminatedCluster = 4,
    /// Consonant cluster ending with a trailing Sakot (`IS`).
    SakotTerminatedCluster = 5,
    /// Standalone independent character (`IND <VS>?`).
    IndependentCluster = 6,
    /// Malformed / orphaned dependent marks lacking a valid base (dotted-circle recovery).
    BrokenCluster = 7,
    /// Non-cluster character (whitespace, punctuation, Latin, etc.).
    NonCluster = 8,
}

impl UseSyllableType {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::StandardCluster,
            1 => Self::NumberCluster,
            2 => Self::NumberJoinerTerminated,
            3 => Self::SymbolCluster,
            4 => Self::ViramaTerminatedCluster,
            5 => Self::SakotTerminatedCluster,
            6 => Self::IndependentCluster,
            7 => Self::BrokenCluster,
            _ => Self::NonCluster,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Identified syllable span over a `ComplexGlyphItem` slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UseSyllableSpan {
    pub start: usize,
    pub end: usize,
    pub kind: UseSyllableType,
    pub syllable_id: u32,
    pub has_repha: bool,
    pub has_dotted_circle: bool,
}

/// Summary report produced by [`shape_use_sequence`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UseShapingReport {
    pub syllables: Vec<UseSyllableSpan>,
    pub dotted_circles_inserted: usize,
    pub reordered_count: usize,
    pub decomposed_count: usize,
}

/// Annotate every item in `items` with its [`UseCategory`] and [`UsePosition`].
pub fn annotate_use_categories(items: &mut [ComplexGlyphItem]) {
    for item in items.iter_mut() {
        let info = classify_use_char(item.codepoint);
        item.category = info.category.as_u8();
        item.position = info.position.as_u8();
        if info.is_mark() {
            item.flags |= GLYPH_FLAG_IS_MARK;
        }
    }
}

/// Segment `items` into USE syllables using a deterministic longest-match state machine.
///
/// Updates `syllable_id`, `syllable_kind`, `category`, `position`, and cluster-start flags
/// on every glyph item in `items`.
pub fn segment_use_syllables(items: &mut [ComplexGlyphItem]) -> Vec<UseSyllableSpan> {
    annotate_use_categories(items);
    let n = items.len();
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut next_syllable_id = 1u32;

    while pos < n {
        let (end, kind, has_repha) = match_use_syllable_at(items, pos);
        let safe_end = end.max(pos + 1).min(n);
        let sid = next_syllable_id;
        next_syllable_id = next_syllable_id.saturating_add(1);

        let cluster_val = items[pos].cluster;
        for (offset, item) in items[pos..safe_end].iter_mut().enumerate() {
            item.syllable_id = sid;
            item.syllable_kind = kind.as_u8();
            // Unify cluster ID inside valid multi-glyph clusters so cursor/line breaking
            // never splits inside a complex syllable.
            if !matches!(kind, UseSyllableType::NonCluster) {
                item.cluster = cluster_val;
            }
            if offset == 0 {
                item.flags |= GLYPH_FLAG_CLUSTER_START;
            } else if !matches!(kind, UseSyllableType::NonCluster) {
                item.flags &= !GLYPH_FLAG_CLUSTER_START;
                item.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
        }

        spans.push(UseSyllableSpan {
            start: pos,
            end: safe_end,
            kind,
            syllable_id: sid,
            has_repha,
            has_dotted_circle: items[pos..safe_end]
                .iter()
                .any(|g| g.codepoint == DOTTED_CIRCLE),
        });
        pos = safe_end;
    }

    spans
}

/// Match the longest valid USE syllable starting at `start`.
fn match_use_syllable_at(
    items: &[ComplexGlyphItem],
    start: usize,
) -> (usize, UseSyllableType, bool) {
    let n = items.len();
    let cat0 = UseCategory::from_u8(items[start].category);

    match cat0 {
        UseCategory::B | UseCategory::GB | UseCategory::R => {
            match_standard_or_virama_cluster(items, start)
        }
        UseCategory::N => match_number_cluster(items, start),
        UseCategory::S => match_symbol_cluster(items, start),
        UseCategory::IND => {
            let mut end = start + 1;
            if end < n && UseCategory::from_u8(items[end].category) == UseCategory::VS {
                end += 1;
            }
            (end, UseSyllableType::IndependentCluster, false)
        }
        UseCategory::O | UseCategory::WJ | UseCategory::ZWNJ | UseCategory::ZWJ => {
            (start + 1, UseSyllableType::NonCluster, false)
        }
        // Any orphaned dependent category (V, VM, M, CM, F, FM, H, HN, SUB, SM, IS, HVM, Nukta,
        // VS, CGJ, CS) without a preceding base forms a BrokenCluster for dotted-circle recovery.
        _ => match_broken_cluster(items, start),
    }
}

/// Match `StandardCluster`, `ViramaTerminatedCluster`, or `SakotTerminatedCluster` starting at
/// `start` where `items[start]` is `R`, `B`, or `GB`.
fn match_standard_or_virama_cluster(
    items: &[ComplexGlyphItem],
    start: usize,
) -> (usize, UseSyllableType, bool) {
    let n = items.len();
    let mut p = start;
    let mut has_repha = false;

    // Optional leading Repha (`R` or `CS + H` style)
    if UseCategory::from_u8(items[p].category) == UseCategory::R {
        if p + 1 < n && UseCategory::from_u8(items[p + 1].category).is_base() {
            has_repha = true;
            p += 1;
        } else {
            // Isolated Repha with no following base is broken
            return match_broken_cluster(items, start);
        }
    }

    // Consume base (`B` or `GB`) + optional `VS` + optional `Nukta` / `CM`
    if p >= n || !UseCategory::from_u8(items[p].category).is_base() {
        return match_broken_cluster(items, start);
    }
    p += 1;
    p = consume_optional_vs_and_nukta(items, p);

    // Phase A: Consonant stack `((ZWJ|ZWNJ)? (H|IS) (ZWJ|ZWNJ)? (B|GB) VS? Nukta* | SUB VS? Nukta*)*`
    let mut terminated_by_virama = false;
    let mut terminated_by_sakot = false;

    while p < n {
        let c = UseCategory::from_u8(items[p].category);
        if c == UseCategory::SUB {
            terminated_by_virama = false;
            terminated_by_sakot = false;
            p += 1;
            p = consume_optional_vs_and_nukta(items, p);
            continue;
        }
        if c == UseCategory::H || c == UseCategory::IS || c == UseCategory::HVM {
            let is_sakot = c == UseCategory::IS;
            // Peek past optional ZWJ/ZWNJ to see if another base consonant continues the stack
            let mut look = p + 1;
            let mut has_zwnj = false;
            if look < n {
                let nc = UseCategory::from_u8(items[look].category);
                if nc == UseCategory::ZWJ {
                    look += 1;
                } else if nc == UseCategory::ZWNJ {
                    has_zwnj = true;
                    look += 1;
                }
            }
            if !has_zwnj && look < n && UseCategory::from_u8(items[look].category).is_base() {
                // Valid conjunct continuation: consume H/IS + optional ZWJ + next base
                p = look + 1;
                p = consume_optional_vs_and_nukta(items, p);
                terminated_by_virama = false;
                terminated_by_sakot = false;
                continue;
            }
            // Trailing halant/sakot (optionally followed by ZWNJ/ZWJ)
            p += 1;
            if p < n
                && matches!(
                    UseCategory::from_u8(items[p].category),
                    UseCategory::ZWNJ | UseCategory::ZWJ
                )
            {
                p += 1;
            }
            if is_sakot {
                terminated_by_sakot = true;
            } else {
                terminated_by_virama = true;
            }
            break;
        }
        if c == UseCategory::ZWJ
            && p + 1 < n
            && matches!(
                UseCategory::from_u8(items[p + 1].category),
                UseCategory::H | UseCategory::IS | UseCategory::SUB
            )
        {
            p += 1;
            continue;
        }
        break;
    }

    // If explicitly terminated by a virama/sakot with no trailing vowels/modifiers, emit the
    // dedicated virama/sakot-terminated cluster type.
    if terminated_by_virama || terminated_by_sakot {
        // Still allow trailing VM/FM/CGJ if attached after an explicit halant
        let mark_end = consume_post_base_marks(items, p, false);
        if mark_end == p {
            let kind = if terminated_by_sakot {
                UseSyllableType::SakotTerminatedCluster
            } else {
                UseSyllableType::ViramaTerminatedCluster
            };
            return (p, kind, has_repha);
        }
        return (mark_end, UseSyllableType::StandardCluster, has_repha);
    }

    // Phase B: Medials (`CM`, `M`), Vowels (`V`), Vowel Modifiers (`VM`), Finals (`F`, `FM`),
    // trailing Repha (e.g. Balinese Surang / Javanese Layar), and `CGJ`.
    let end = consume_post_base_marks(items, p, true);
    (end, UseSyllableType::StandardCluster, has_repha)
}

#[inline]
fn consume_optional_vs_and_nukta(items: &[ComplexGlyphItem], mut p: usize) -> usize {
    let n = items.len();
    while p < n {
        match UseCategory::from_u8(items[p].category) {
            UseCategory::VS | UseCategory::Nukta | UseCategory::CGJ => p += 1,
            _ => break,
        }
    }
    p
}

/// Consume valid post-base USE modifiers in monotonic stage order:
/// `CM* -> M* -> V* -> VM* -> F* -> FM*` (also allowing out-of-order marks within the same
/// syllable that canonical reordering will normalize, plus `CGJ`/`VS`/`R` final repha).
fn consume_post_base_marks(items: &[ComplexGlyphItem], mut p: usize, allow_vowels: bool) -> usize {
    let n = items.len();
    // Track highest major stage seen so we don't greedily swallow a separate syllable's items,
    // while still tolerating common non-canonical mark permutations within a cluster.
    let mut seen_final = false;
    while p < n {
        let c = UseCategory::from_u8(items[p].category);
        match c {
            UseCategory::CM | UseCategory::M | UseCategory::Nukta => {
                if seen_final || !allow_vowels {
                    break;
                }
                p += 1;
            }
            UseCategory::V => {
                if seen_final || !allow_vowels {
                    break;
                }
                p += 1;
            }
            UseCategory::VM => {
                p += 1;
            }
            UseCategory::F => {
                seen_final = true;
                p += 1;
            }
            UseCategory::FM => {
                seen_final = true;
                p += 1;
            }
            UseCategory::R => {
                // Post-base Repha mark such as Balinese SURANG (U+1B03) or Javanese LAYAR (U+A982)
                if p + 1 < n && UseCategory::from_u8(items[p + 1].category).is_base() {
                    // Could belong to next syllable if it's an explicit leading Repha;
                    // however Balinese/Javanese final Repha attaches to the current syllable.
                    let pos = UsePosition::from_u8(items[p].position);
                    if pos == UsePosition::Abv {
                        seen_final = true;
                        p += 1;
                    } else {
                        break;
                    }
                } else {
                    seen_final = true;
                    p += 1;
                }
            }
            UseCategory::CGJ | UseCategory::VS => {
                // Consume CGJ/VS only if it binds to this cluster
                p += 1;
            }
            UseCategory::H => {
                // Post-vowel killer/asat (e.g. Virama after a vowel or final in SEA/USE)
                if allow_vowels {
                    p += 1;
                    seen_final = true;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    p
}

/// Match `NumberCluster` (`<N> (<HN> <N>)*`) or `NumberJoinerTerminated` (`<N> (<HN> <N>)* <HN>`).
fn match_number_cluster(
    items: &[ComplexGlyphItem],
    start: usize,
) -> (usize, UseSyllableType, bool) {
    let n = items.len();
    let mut p = start + 1;
    let mut ended_with_hn = false;
    while p < n {
        let c = UseCategory::from_u8(items[p].category);
        if c == UseCategory::HN {
            p += 1;
            if p < n && UseCategory::from_u8(items[p].category) == UseCategory::N {
                p += 1;
                ended_with_hn = false;
            } else {
                ended_with_hn = true;
                break;
            }
        } else {
            break;
        }
    }
    let kind = if ended_with_hn {
        UseSyllableType::NumberJoinerTerminated
    } else {
        UseSyllableType::NumberCluster
    };
    (p, kind, false)
}

/// Match `SymbolCluster` (`<S> <VS>? <SM>*`).
fn match_symbol_cluster(
    items: &[ComplexGlyphItem],
    start: usize,
) -> (usize, UseSyllableType, bool) {
    let n = items.len();
    let mut p = start + 1;
    if p < n && UseCategory::from_u8(items[p].category) == UseCategory::VS {
        p += 1;
    }
    while p < n && UseCategory::from_u8(items[p].category) == UseCategory::SM {
        p += 1;
    }
    (p, UseSyllableType::SymbolCluster, false)
}

/// Match a malformed `BrokenCluster` of consecutive orphaned dependent marks so a single
/// dotted circle (`U+25CC`) can recover the entire broken sequence.
fn match_broken_cluster(
    items: &[ComplexGlyphItem],
    start: usize,
) -> (usize, UseSyllableType, bool) {
    let n = items.len();
    let mut p = start + 1;
    while p < n {
        let c = UseCategory::from_u8(items[p].category);
        if c.is_dependent_mark() || matches!(c, UseCategory::VS | UseCategory::CGJ) {
            p += 1;
        } else {
            break;
        }
    }
    (p, UseSyllableType::BrokenCluster, false)
}

// ============================================================================
// 4. Dotted-Circle (`U+25CC`) Insertion for Broken Clusters
// ============================================================================

/// Insert a synthetic dotted circle (`U+25CC`, category `GB`) at the base position of every
/// [`UseSyllableType::BrokenCluster`].
///
/// Updates all [`UseSyllableSpan`] ranges in-place to account for inserted glyphs and returns
/// the number of dotted circles inserted.
pub fn insert_use_dotted_circles(
    items: &mut Vec<ComplexGlyphItem>,
    syllables: &mut [UseSyllableSpan],
    dotted_circle_gid: u16,
) -> usize {
    let mut inserted = 0usize;
    let mut rebuilt = Vec::with_capacity(items.len() + syllables.len());
    let gb_info = classify_use_char(DOTTED_CIRCLE);

    for span in syllables.iter_mut() {
        let new_start = rebuilt.len();
        let slice = &items[span.start..span.end];

        if span.kind == UseSyllableType::BrokenCluster
            && !span.has_dotted_circle
            && !slice.is_empty()
        {
            let first = slice[0];
            let mut dc = ComplexGlyphItem::dotted_circle(
                dotted_circle_gid,
                first.cluster,
                first.original_index,
            );
            dc.syllable_id = span.syllable_id;
            dc.syllable_kind = span.kind.as_u8();
            dc.category = gb_info.category.as_u8();
            dc.position = gb_info.position.as_u8();
            dc.flags |= GLYPH_FLAG_CLUSTER_START;

            // Place dotted circle right after a leading Repha if one exists, else at start.
            let insert_at = if UseCategory::from_u8(first.category) == UseCategory::R {
                1
            } else {
                0
            };

            for (idx, &orig) in slice.iter().enumerate() {
                if idx == insert_at {
                    rebuilt.push(dc);
                    inserted += 1;
                }
                let mut g = orig;
                if insert_at == 0 {
                    g.flags &= !GLYPH_FLAG_CLUSTER_START;
                    g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                }
                rebuilt.push(g);
            }
            if insert_at >= slice.len() {
                rebuilt.push(dc);
                inserted += 1;
            }
            span.has_dotted_circle = true;
        } else {
            rebuilt.extend_from_slice(slice);
        }

        span.start = new_start;
        span.end = rebuilt.len();
    }

    if inserted > 0 {
        *items = rebuilt;
    }
    inserted
}

// ============================================================================
// 5. Canonical USE Reordering & Topographical Mark Sorting
// ============================================================================

/// Compute canonical USE sorting priority key for a glyph inside a syllable.
///
/// Lower keys sort earlier visually:
/// 1. `VPre` / `MPre` / `VMPre` (pre-base signs moved left of the base)
/// 2. Base consonants, halant stacks, subjoined consonants, nuktas
/// 3. Non-pre medials (`CM`, `MAbv`, `MBlw`, `MPst`)
/// 4. Non-pre dependent vowels (`VAbv`, `VBlw`, `VPst`)
/// 5. Vowel modifiers (`VMAbv`, `VMBlw`, `VMPst`)
/// 6. Final consonants & final modifiers (`FAbv`, `FBlw`, `FPst`, `FM`)
fn use_reorder_rank(item: &ComplexGlyphItem) -> u8 {
    let cat = UseCategory::from_u8(item.category);
    let pos = UsePosition::from_u8(item.position);

    match (cat, pos) {
        // Pre-base elements move to the visual start of the syllable
        (UseCategory::V, UsePosition::Pre) => 10,
        (UseCategory::M, UsePosition::Pre) => 12,
        (UseCategory::VM, UsePosition::Pre) => 14,
        // Leading Repha sits before base (or after VPre depending on phase)
        (UseCategory::R, UsePosition::None) => 16,
        // Base cluster core (B, GB, H, IS, SUB, VS, Nukta, ZWJ, ZWNJ)
        (
            UseCategory::B
            | UseCategory::GB
            | UseCategory::H
            | UseCategory::IS
            | UseCategory::HVM
            | UseCategory::SUB
            | UseCategory::Nukta
            | UseCategory::VS
            | UseCategory::ZWJ
            | UseCategory::ZWNJ,
            _,
        ) => 30,
        // Consonant medials & non-pre medials
        (UseCategory::CM, _) => 40,
        (UseCategory::M, UsePosition::Abv) => 42,
        (UseCategory::M, UsePosition::Blw) => 44,
        (UseCategory::M, _) => 46,
        // Non-pre dependent vowels
        (UseCategory::V, UsePosition::Abv) => 52,
        (UseCategory::V, UsePosition::Blw) => 54,
        (UseCategory::V, UsePosition::Pst | UsePosition::None | _) => 56,
        // Vowel modifiers
        (UseCategory::VM, UsePosition::Abv) => 62,
        (UseCategory::VM, UsePosition::Blw) => 64,
        (UseCategory::VM, _) => 66,
        // Final consonants & final Repha
        (UseCategory::R, UsePosition::Abv) => 70,
        (UseCategory::F, UsePosition::Abv) => 72,
        (UseCategory::F, UsePosition::Blw) => 74,
        (UseCategory::F, _) => 76,
        // Final modifiers & symbol modifiers
        (UseCategory::FM, UsePosition::Abv) => 82,
        (UseCategory::FM, UsePosition::Blw) => 84,
        (UseCategory::FM | UseCategory::SM, _) => 86,
        // CGJ acts as a barrier (handled explicitly during sorting)
        (UseCategory::CGJ, _) => 90,
        _ => 95,
    }
}

/// Reorder all USE syllables in `items` into canonical visual order:
/// - Moves pre-base vowels (`VPre`), pre-base medials (`MPre`), and pre-base vowel modifiers
///   (`VMPre`) to the start of their cluster.
/// - Canonically sorts post-base combining marks (`CM`, `M`, `V`, `VM`, `F`, `FM`) while
///   preserving relative order of marks within the same rank and never crossing a `CGJ` barrier.
///
/// Returns the number of glyphs whose position within their syllable changed.
pub fn reorder_use_syllables(
    items: &mut [ComplexGlyphItem],
    syllables: &[UseSyllableSpan],
) -> usize {
    let mut moved_total = 0usize;

    for span in syllables {
        if span.end <= span.start + 1 {
            continue;
        }
        if !matches!(
            span.kind,
            UseSyllableType::StandardCluster
                | UseSyllableType::BrokenCluster
                | UseSyllableType::ViramaTerminatedCluster
        ) {
            continue;
        }

        let slice = &mut items[span.start..span.end];
        let before_order: Vec<u32> = slice.iter().map(|g| g.original_index).collect();

        // Step 1: Identify the boundary where the base/stack ends and post-base marks begin.
        // We never reorder base consonants past one another, only move pre-base items left
        // of the base and canonically sort post-base mark segments separated by CGJ.
        let mut base_start = 0usize;
        if UseCategory::from_u8(slice[0].category) == UseCategory::R && slice.len() > 1 {
            base_start = 1;
        }

        // Pull all pre-base items (`VPre`, `MPre`, `VMPre`) before `base_start`, preserving
        // their relative order and respecting any `CGJ` barrier before them.
        let mut pre_indices = Vec::new();
        let mut saw_cgj = false;
        for (i, g) in slice.iter().enumerate().skip(base_start) {
            let cat = UseCategory::from_u8(g.category);
            if cat == UseCategory::CGJ {
                saw_cgj = true;
                continue;
            }
            if !saw_cgj && UsePosition::from_u8(g.position) == UsePosition::Pre {
                pre_indices.push(i);
            }
        }

        if !pre_indices.is_empty() {
            let mut pre_items = Vec::with_capacity(pre_indices.len());
            let mut rest_items = Vec::with_capacity(slice.len() - pre_indices.len());
            for (i, &g) in slice.iter().enumerate() {
                if pre_indices.contains(&i) {
                    pre_items.push(g);
                } else {
                    rest_items.push(g);
                }
            }
            // Stable-sort pre-base items by rank (`VPre` before `MPre` before `VMPre`)
            pre_items.sort_by_key(use_reorder_rank);

            // Reassemble: `pre_items` come first (left of base)
            let mut idx = 0usize;
            for g in pre_items {
                slice[idx] = g;
                idx += 1;
            }
            for g in rest_items {
                slice[idx] = g;
                idx += 1;
            }
        }

        // Step 2: Find end of the base/consonant-stack core after pre-base items
        let mut mark_start = 0usize;
        for (i, g) in slice.iter().enumerate() {
            let cat = UseCategory::from_u8(g.category);
            if matches!(
                cat,
                UseCategory::B
                    | UseCategory::GB
                    | UseCategory::H
                    | UseCategory::IS
                    | UseCategory::HVM
                    | UseCategory::SUB
                    | UseCategory::Nukta
                    | UseCategory::VS
                    | UseCategory::ZWJ
                    | UseCategory::ZWNJ
            ) || UsePosition::from_u8(g.position) == UsePosition::Pre
            {
                mark_start = i + 1;
            }
        }

        // Step 3: Canonically sort contiguous post-base mark runs split at CGJ barriers.
        let mut run_start = mark_start;
        while run_start < slice.len() {
            let mut run_end = run_start;
            while run_end < slice.len()
                && UseCategory::from_u8(slice[run_end].category) != UseCategory::CGJ
            {
                run_end += 1;
            }
            if run_end > run_start + 1 {
                slice[run_start..run_end].sort_by_key(use_reorder_rank);
            }
            run_start = run_end + 1; // skip past CGJ barrier
        }

        // Step 4: Restore cluster-start flag on the new first glyph of the syllable
        for (i, g) in slice.iter_mut().enumerate() {
            if i == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
                g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            } else {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
        }

        // Count how many positions changed
        for (i, g) in slice.iter().enumerate() {
            if g.original_index != before_order[i] {
                moved_total += 1;
            }
        }
    }

    moved_total
}

// ============================================================================
// 6. OpenType USE Feature Masking (`rphf`/`pref`/`abvf`/`blwf`/`pstf`/`half`/`vatu`/`cjct`)
// ============================================================================

/// Assign per-glyph OpenType USE feature masks to every syllable in `items`.
///
/// Follows the OpenType USE feature pipeline order:
/// - Topological/basic forms: `locl`, `ccmp`, `rphf`, `pref`, `abvf`, `blwf`, `pstf`, `half`,
///   `vatu`, `cjct`, `cfar`
/// - Presentation forms: `pres`, `abvs`, `blws`, `psts`, `haln`
/// - Positioning: `dist`, `abvm`, `blwm`
pub fn assign_use_feature_masks(items: &mut [ComplexGlyphItem], syllables: &[UseSyllableSpan]) {
    let base_global = FEAT_LOCL
        | FEAT_CCMP
        | FEAT_PRES
        | FEAT_ABVS
        | FEAT_BLWS
        | FEAT_PSTS
        | FEAT_HALN
        | FEAT_DIST
        | FEAT_ABVM
        | FEAT_BLWM;

    for span in syllables {
        if span.start >= span.end {
            continue;
        }
        let slice = &mut items[span.start..span.end];
        if span.kind == UseSyllableType::NonCluster {
            for g in slice.iter_mut() {
                g.add_feature(FEAT_LOCL | FEAT_CCMP);
            }
            continue;
        }

        // Identify the primary base index (first `B`/`GB` in the reordered syllable)
        let base_idx = slice
            .iter()
            .position(|g| UseCategory::from_u8(g.category).is_base())
            .unwrap_or(0);

        // Detect halant-joined pairs so `half`, `blwf`, `vatu`, `cjct` are scoped accurately
        let has_halant_stack = slice.iter().any(|g| {
            matches!(
                UseCategory::from_u8(g.category),
                UseCategory::H | UseCategory::IS | UseCategory::SUB
            )
        });

        for (i, g) in slice.iter_mut().enumerate() {
            g.add_feature(base_global);
            let cat = UseCategory::from_u8(g.category);
            let pos = UsePosition::from_u8(g.position);

            // Repha feature (`rphf`)
            if cat == UseCategory::R {
                g.add_feature(FEAT_RPHF);
            }

            // Positional form features (`pref`, `abvf`, `blwf`, `pstf`)
            match pos {
                UsePosition::Pre => g.add_feature(FEAT_PREF),
                UsePosition::Abv => g.add_feature(FEAT_ABVF),
                UsePosition::Blw => g.add_feature(FEAT_BLWF),
                UsePosition::Pst => g.add_feature(FEAT_PSTF),
                _ => {}
            }

            // Subjoined & virama-stacked forms (`half`, `blwf`, `vatu`, `cjct`)
            if has_halant_stack {
                if i < base_idx && matches!(cat, UseCategory::B | UseCategory::H) {
                    g.add_feature(FEAT_HALF);
                }
                if matches!(
                    cat,
                    UseCategory::H | UseCategory::IS | UseCategory::SUB | UseCategory::B
                ) {
                    g.add_feature(FEAT_BLWF | FEAT_VATU | FEAT_CJCT);
                }
                if i > base_idx && matches!(cat, UseCategory::B | UseCategory::H) {
                    g.add_feature(FEAT_PSTF | FEAT_CFAR);
                }
            }

            // Medials receive `pref`/`blwf`/`pstf`/`vatu` according to position
            if matches!(cat, UseCategory::M | UseCategory::CM) {
                g.add_feature(FEAT_VATU);
            }
        }
    }
}

// ============================================================================
// 7. End-to-End USE Sequence Driver
// ============================================================================

/// Run the full OpenType Universal Shaping Engine preprocessing pipeline over `items`:
/// 1. Split-vowel canonical decomposition
/// 2. USE syllable segmentation state machine
/// 3. Dotted-circle (`U+25CC`) insertion for malformed/broken clusters
/// 4. Canonical pre-base & combining-mark reordering
/// 5. Per-glyph USE feature masking (`rphf`/`pref`/`abvf`/`blwf`/`pstf`/`half`/`vatu`/`cjct`)
pub fn shape_use_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    insert_dotted_circles: bool,
    dotted_circle_gid: u16,
) -> UseShapingReport {
    let decomposed_count = expand_use_split_vowels(items);
    let mut syllables = segment_use_syllables(items);
    let dotted_circles_inserted = if insert_dotted_circles {
        insert_use_dotted_circles(items, &mut syllables, dotted_circle_gid)
    } else {
        0
    };
    let reordered_count = reorder_use_syllables(items, &syllables);
    assign_use_feature_masks(items, &syllables);

    UseShapingReport {
        syllables,
        dotted_circles_inserted,
        reordered_count,
        decomposed_count,
    }
}

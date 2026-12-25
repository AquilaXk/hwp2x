//! Pure-Rust UAX #50 Vertical Orientation Property Engine & `vert`/`vrt2` Substitution Tables.
//!
//! Implements the Unicode Standard Annex #50 (*Unicode Vertical Text Layout*) property
//! classifications (`U`, `R`, `Tu`, `Tr`) using a two-level bit-packed 2-bit-per-codepoint
//! compact slab table covering the entire Basic Multilingual Plane (`U+0000..=U+FFFF`) plus
//! supplementary CJK Extension B–I, Kana, Enclosed Ideographic, and Emoji planes.
//!
//! Also provides:
//! - Complete OpenType `vert` (Vertical Alternates) and `vrt2` (Vertical Alternates and Rotation)
//!   glyph substitution mappings to Unicode Vertical Forms (`U+FE10..=U+FE19`) and CJK
//!   Compatibility Forms (`U+FE30..=U+FE4F`).
//! - Fallback rotation angles and optical `(dx_em, dy_em)` shifts for `Tu`/`Tr` glyphs when
//!   rendering with fonts that lack `vert`/`vrt2` GSUB tables.
//! - Contiguous orientation run segmentation honoring Hancom's `VerticalRotateLatin` and
//!   `VerticalUprightLatin` text-orientation policies.

use crate::model::VerticalTextMode;

/// Number of code points represented by one compact slab (`256` = one BMP high-byte page).
pub const SLAB_CODEPOINTS: usize = 256;

/// Number of bytes per bit-packed 2-bit-per-codepoint slab (`256 * 2 / 8 = 64` bytes).
pub const SLAB_BYTES: usize = 64;

/// Sentinel page indices representing uniform 256-codepoint BMP pages without allocating a slab.
const PAGE_UNIFORM_U: u8 = 0xFC;
const PAGE_UNIFORM_R: u8 = 0xFD;
const PAGE_UNIFORM_TU: u8 = 0xFE;
const PAGE_UNIFORM_TR: u8 = 0xFF;

/// UAX #50 `Vertical_Orientation` property value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum VerticalOrientation {
    /// `U` — Upright: glyphs are set upright with 0° rotation.
    #[default]
    U = 0,
    /// `R` — Rotated: glyphs are rotated 90° clockwise (sideways right).
    R = 1,
    /// `Tu` — Transformed Upright: prefers an upright alternate from `vert` GSUB; if
    /// unavailable, falls back to an upright glyph with optional optical repositioning.
    Tu = 2,
    /// `Tr` — Transformed Rotated: prefers an upright alternate from `vert` GSUB; if
    /// unavailable, falls back to rotating the horizontal glyph 90° clockwise.
    Tr = 3,
}

impl VerticalOrientation {
    /// Decode a 2-bit packed value (`0..=3`) into a [`VerticalOrientation`].
    #[inline]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0 => Self::U,
            1 => Self::R,
            2 => Self::Tu,
            _ => Self::Tr,
        }
    }

    /// Encode this orientation into its 2-bit representation (`0..=3`).
    #[inline]
    pub const fn to_bits(self) -> u8 {
        self as u8
    }

    /// Returns the official UAX #50 short property value code (`"U"`, `"R"`, `"Tu"`, `"Tr"`).
    #[inline]
    pub const fn short_code(self) -> &'static str {
        match self {
            Self::U => "U",
            Self::R => "R",
            Self::Tu => "Tu",
            Self::Tr => "Tr",
        }
    }

    /// Returns `true` if the character is naturally upright (`U` or `Tu`).
    #[inline]
    pub const fn is_upright_default(self) -> bool {
        matches!(self, Self::U | Self::Tu)
    }

    /// Returns `true` if the character rotates 90° clockwise when no `vert` glyph is applied (`R` or `Tr`).
    #[inline]
    pub const fn is_rotated_fallback(self) -> bool {
        matches!(self, Self::R | Self::Tr)
    }

    /// Returns `true` if UAX #50 requests OpenType `vert` alternate lookup (`Tu` or `Tr`).
    #[inline]
    pub const fn prefers_vert_feature(self) -> bool {
        matches!(self, Self::Tu | Self::Tr)
    }

    /// Effective clockwise rotation in degrees given whether the active font supplies a
    /// vertical presentation alternate (`vert` GSUB glyph or Unicode Vertical Form).
    #[inline]
    pub const fn effective_rotation_deg(self, has_vert_glyph: bool) -> f64 {
        match self {
            Self::U => 0.0,
            Self::R => 90.0,
            Self::Tu => 0.0,
            Self::Tr => {
                if has_vert_glyph {
                    0.0
                } else {
                    90.0
                }
            }
        }
    }
}

/// Pack a single 2-bit [`VerticalOrientation`] into a 64-byte slab at index `low` (`0..=255`).
#[inline]
pub const fn pack_slab_entry(slab: &mut [u8; SLAB_BYTES], low: u8, orient: VerticalOrientation) {
    let byte_idx = (low >> 2) as usize;
    let shift = (low & 0b11) * 2;
    let mask = !(0b11u8 << shift);
    slab[byte_idx] = (slab[byte_idx] & mask) | (orient.to_bits() << shift);
}

/// Unpack a single 2-bit [`VerticalOrientation`] from a 64-byte slab at index `low` (`0..=255`).
#[inline]
pub const fn unpack_slab_entry(slab: &[u8; SLAB_BYTES], low: u8) -> VerticalOrientation {
    let byte_idx = (low >> 2) as usize;
    let shift = (low & 0b11) * 2;
    VerticalOrientation::from_bits((slab[byte_idx] >> shift) & 0b11)
}

/// Construct a 64-byte uniform slab filled with `default` orientation.
const fn uniform_slab(default: VerticalOrientation) -> [u8; SLAB_BYTES] {
    let b = default.to_bits();
    let packed_byte = b | (b << 2) | (b << 4) | (b << 6);
    [packed_byte; SLAB_BYTES]
}

/// Build a bit-packed 64-byte slab starting from `default` and applying inclusive `(start, end, orient)` overrides.
const fn build_slab(
    default: VerticalOrientation,
    overrides: &[(u8, u8, VerticalOrientation)],
) -> [u8; SLAB_BYTES] {
    let mut slab = uniform_slab(default);
    let mut i = 0;
    while i < overrides.len() {
        let (start, end, orient) = overrides[i];
        let mut lo = start as u16;
        let hi = end as u16;
        while lo <= hi {
            pack_slab_entry(&mut slab, lo as u8, orient);
            lo += 1;
        }
        i += 1;
    }
    slab
}

// ============================================================================
// Bit-packed BMP UAX #50 Custom Slabs (64 bytes each = 256 × 2 bits)
// ============================================================================

/// Page `0x00`: Basic Latin (`U+0000..=U+007F`) + Latin-1 Supplement (`U+0080..=U+00FF`).
const SLAB_00: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0xA9, 0xA9, VerticalOrientation::U), // © COPYRIGHT SIGN
        (0xAE, 0xAE, VerticalOrientation::U), // ® REGISTERED SIGN
        (0xB1, 0xB1, VerticalOrientation::U), // ± PLUS-MINUS SIGN
        (0xBC, 0xBE, VerticalOrientation::U), // ¼ ½ ¾ VULGAR FRACTIONS
        (0xD7, 0xD7, VerticalOrientation::U), // × MULTIPLICATION SIGN
        (0xF7, 0xF7, VerticalOrientation::U), // ÷ DIVISION SIGN
    ],
);

/// Page `0x02`: IPA Extensions + Spacing Modifier Letters (`U+0200..=U+02FF`).
const SLAB_02: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[(0xEA, 0xEB, VerticalOrientation::U)], // ˪ ˫ MODIFIER LETTER YIN/YANG DEPARTING TONE
);

/// Page `0x16`: Unified Canadian Aboriginal Syllabics tail (`1600..=167F` U) + Ogham/Runic (`R`).
const SLAB_16: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[(0x00, 0x7F, VerticalOrientation::U)],
);

/// Page `0x18`: Mongolian (`R`) + Unified Canadian Aboriginal Syllabics Extended (`18B0..=18FF` U).
const SLAB_18: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[(0xB0, 0xFF, VerticalOrientation::U)],
);

/// Page `0x20`: General Punctuation (`U+2000..=U+206F`) + Superscripts/Subscripts + Currency.
const SLAB_20: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x16, 0x16, VerticalOrientation::U), // ‖ DOUBLE VERTICAL LINE
        (0x20, 0x21, VerticalOrientation::U), // † ‡ DAGGER, DOUBLE DAGGER
        (0x30, 0x31, VerticalOrientation::U), // ‰ ‱ PER MILLE, PER TEN THOUSAND
        (0x3B, 0x3C, VerticalOrientation::U), // ※ ‼ REFERENCE MARK, DOUBLE EXCLAMATION
        (0x42, 0x42, VerticalOrientation::U), // ⁂ ASTERISM
        (0x47, 0x49, VerticalOrientation::U), // ⁇ ⁈ ⁉ QUESTION/EXCLAMATION DIGRAPHS
        (0x51, 0x51, VerticalOrientation::U), // ⁑ TWO ASTERISKS ALIGNED VERTICALLY
        (0x65, 0x65, VerticalOrientation::U), // Reserved
        (0xDD, 0xE0, VerticalOrientation::U), // Combining enclosing symbols
        (0xE2, 0xE4, VerticalOrientation::U), // Combining enclosing screen/keycap/triangle
    ],
);

/// Page `0x21`: Letterlike Symbols, Number Forms (`U`), Arrows (`R`).
const SLAB_21: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x00, 0x01, VerticalOrientation::U), // ℀ ℁
        (0x03, 0x09, VerticalOrientation::U), // ℃ ℄ ℅ ℆ ℇ ℈ ℉
        (0x0F, 0x0F, VerticalOrientation::U), // ℏ
        (0x13, 0x14, VerticalOrientation::U), // ℓ ℔
        (0x16, 0x17, VerticalOrientation::U), // № ℗
        (0x1E, 0x23, VerticalOrientation::U), // ℞ ℟ ℠ ℡ ™ ℣
        (0x25, 0x25, VerticalOrientation::U), // ℥
        (0x27, 0x27, VerticalOrientation::U), // ℧
        (0x29, 0x29, VerticalOrientation::U), // ℩
        (0x2E, 0x2E, VerticalOrientation::U), // ℮
        (0x35, 0x3F, VerticalOrientation::U), // ℵ..ℿ
        (0x45, 0x4A, VerticalOrientation::U), // ⅅ..⅊
        (0x4C, 0x4D, VerticalOrientation::U), // ⅌ ⅍
        (0x4F, 0x89, VerticalOrientation::U), // ⅏ + Vulgar Fractions + Roman Numerals
        (0x8A, 0x8B, VerticalOrientation::U), // ↊ ↋
    ],
);

/// Page `0x22`: Mathematical Operators (`R` with upright exceptions `∞ ∴ ∵ ⋮ ⋯`).
const SLAB_22: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x1E, 0x1E, VerticalOrientation::U), // ∞ INFINITY
        (0x34, 0x35, VerticalOrientation::U), // ∴ ∵ THEREFORE, BECAUSE
        (0xEE, 0xEF, VerticalOrientation::U), // ⋮ ⋯ VERTICAL/MIDLINE ELLIPSIS
    ],
);

/// Page `0x23`: Miscellaneous Technical (`U+2300..=U+23FF`).
const SLAB_23: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x00, 0x07, VerticalOrientation::U),
        (0x0C, 0x1F, VerticalOrientation::U),
        (0x24, 0x28, VerticalOrientation::U),
        (0x29, 0x2A, VerticalOrientation::Tr), // 〈 〉 LEFT/RIGHT-POINTING ANGLE BRACKET
        (0x2B, 0x2B, VerticalOrientation::U),
        (0x7D, 0x9A, VerticalOrientation::U),
        (0xBE, 0xCD, VerticalOrientation::U),
        (0xCF, 0xCF, VerticalOrientation::U),
        (0xD1, 0xDB, VerticalOrientation::U),
        (0xE2, 0xFF, VerticalOrientation::U),
    ],
);

/// Page `0x24`: Control Pictures, Optical Character Recognition, Enclosed Alphanumerics (`U`).
const SLAB_24: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[(0x27, 0x3F, VerticalOrientation::R)],
);

/// Page `0x25`: Box Drawing (`R`), Block Elements (`U`), Geometric Shapes (`U`).
const SLAB_25: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[(0x00, 0x7F, VerticalOrientation::R)],
);

/// Page `0x27`: Dingbats (`U` except ornamental brackets `2768..=2775` `R`) & Misc Math/Arrows (`R`).
const SLAB_27: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x00, 0x67, VerticalOrientation::U),
        (0x76, 0xBF, VerticalOrientation::U),
    ],
);

/// Page `0x2B`: Miscellaneous Symbols and Arrows (`U+2B00..=U+2BFF`).
const SLAB_2B: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x12, 0x2F, VerticalOrientation::U),
        (0x50, 0x59, VerticalOrientation::U),
        (0xBB, 0xFF, VerticalOrientation::U),
    ],
);

/// Page `0x2E`: Supplemental Punctuation (`R`) + CJK Radicals Supplement (`2E80..=2EFF` `U`).
const SLAB_2E: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[(0x80, 0xFF, VerticalOrientation::U)],
);

/// Page `0x30`: CJK Symbols & Punctuation (`3000..=303F`), Hiragana (`3040..=309F`), Katakana (`30A0..=30FF`).
const SLAB_30: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[
        // CJK Symbols & Punctuation
        (0x01, 0x02, VerticalOrientation::Tu), // 、 。 IDEOGRAPHIC COMMA, FULL STOP
        (0x08, 0x11, VerticalOrientation::Tr), // 〈 〉 《 》 「 」 『 』 【 】
        (0x14, 0x1F, VerticalOrientation::Tr), // 〔 〕 〖 〗 〘 〙 〚 〛 〜 〝 〞 〟
        (0x30, 0x30, VerticalOrientation::Tr), // 〰 WAVY DASH
        // Small Hiragana (Tu: optically shifted toward top-right in vertical writing)
        (0x41, 0x41, VerticalOrientation::Tu), // ぁ
        (0x43, 0x43, VerticalOrientation::Tu), // ぃ
        (0x45, 0x45, VerticalOrientation::Tu), // ぅ
        (0x47, 0x47, VerticalOrientation::Tu), // ぇ
        (0x49, 0x49, VerticalOrientation::Tu), // ぉ
        (0x63, 0x63, VerticalOrientation::Tu), // っ
        (0x83, 0x83, VerticalOrientation::Tu), // ゃ
        (0x85, 0x85, VerticalOrientation::Tu), // ゅ
        (0x87, 0x87, VerticalOrientation::Tu), // ょ
        (0x8E, 0x8E, VerticalOrientation::Tu), // ゎ
        (0x95, 0x96, VerticalOrientation::Tu), // ゕ ゖ
        // Katakana punctuation & small Katakana
        (0xA0, 0xA0, VerticalOrientation::Tr), // ゠ KATAKANA-HIRAGANA DOUBLE HYPHEN
        (0xA1, 0xA1, VerticalOrientation::Tu), // ァ
        (0xA3, 0xA3, VerticalOrientation::Tu), // ィ
        (0xA5, 0xA5, VerticalOrientation::Tu), // ゥ
        (0xA7, 0xA7, VerticalOrientation::Tu), // ェ
        (0xA9, 0xA9, VerticalOrientation::Tu), // ォ
        (0xC3, 0xC3, VerticalOrientation::Tu), // ッ
        (0xE3, 0xE3, VerticalOrientation::Tu), // ャ
        (0xE5, 0xE5, VerticalOrientation::Tu), // ュ
        (0xE7, 0xE7, VerticalOrientation::Tu), // ョ
        (0xEE, 0xEE, VerticalOrientation::Tu), // ヮ
        (0xF5, 0xF6, VerticalOrientation::Tu), // ヵ ヶ
        (0xFC, 0xFC, VerticalOrientation::Tr), // ー KATAKANA-HIRAGANA PROLONGED SOUND MARK
    ],
);

/// Page `0x31`: Bopomofo, Hangul Compat Jamo, Kanbun, CJK Strokes (`U`) + Katakana Phonetic Ext (`Tu`).
const SLAB_31: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[(0xF0, 0xFF, VerticalOrientation::Tu)],
);

/// Page `0x32`: Enclosed CJK Letters and Months (`U` with `327F` etc. `U`, `32FF` Reiwa `Tu`).
const SLAB_32: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[
        (0x00, 0x1E, VerticalOrientation::U),
        (0xFF, 0xFF, VerticalOrientation::Tu), // ㋿ SQUARE ERA NAME REIWA
    ],
);

/// Page `0x33`: CJK Compatibility (`3300..=3357` square katakana & `337B..=337F` era names are `Tu`).
const SLAB_33: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[
        (0x00, 0x57, VerticalOrientation::Tu),
        (0x7B, 0x7F, VerticalOrientation::Tu),
    ],
);

/// Page `0xA4`: Yi Radicals (`A490..=A4CF` `U`) + Lisu (`A4D0..=A4FF` `R`).
const SLAB_A4: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::U,
    &[(0xD0, 0xFF, VerticalOrientation::R)],
);

/// Page `0xA9`: Kayah Li/Rejang (`R`) + Hangul Jamo Extended-A (`A960..=A97F` `U`) + Javanese (`R`).
const SLAB_A9: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[(0x60, 0x7F, VerticalOrientation::U)],
);

/// Page `0xFE`: Variation Selectors, Vertical Forms, CJK Compatibility Forms, Small Form Variants.
const SLAB_FE: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x00, 0x1F, VerticalOrientation::U), // Variation Selectors + Vertical Forms
        (0x30, 0x4F, VerticalOrientation::U), // CJK Compatibility Forms (already vertical)
        (0x50, 0x52, VerticalOrientation::Tu), // ﹐ ﹑ ﹒ SMALL COMMA/IDEOGRAPHIC COMMA/FULL STOP
        (0x53, 0x57, VerticalOrientation::U),
        (0x58, 0x58, VerticalOrientation::R), // ﹘ SMALL EM DASH
        (0x59, 0x5E, VerticalOrientation::Tr), // ﹙ ﹚ ﹛ ﹜ ﹝ ﹞ SMALL BRACKETS
        (0x5F, 0x62, VerticalOrientation::U),
        (0x63, 0x66, VerticalOrientation::R), // ﹣ ﹢ ﹤ ﹥
        (0x67, 0x6F, VerticalOrientation::U),
    ],
);

/// Page `0xFF`: Halfwidth and Fullwidth Forms (`U+FF00..=U+FFFF`).
const SLAB_FF: [u8; SLAB_BYTES] = build_slab(
    VerticalOrientation::R,
    &[
        (0x01, 0x01, VerticalOrientation::Tu), // ！ FULLWIDTH EXCLAMATION MARK
        (0x02, 0x07, VerticalOrientation::U),  // ＂ ＃ ＄ ％ ＆ ＇
        (0x08, 0x09, VerticalOrientation::Tr), // （ ） FULLWIDTH PARENTHESES
        (0x0A, 0x0B, VerticalOrientation::U),  // ＊ ＋
        (0x0C, 0x0C, VerticalOrientation::Tu), // ， FULLWIDTH COMMA
        (0x0D, 0x0D, VerticalOrientation::R),  // － FULLWIDTH HYPHEN-MINUS
        (0x0E, 0x0E, VerticalOrientation::Tu), // ． FULLWIDTH FULL STOP
        (0x0F, 0x19, VerticalOrientation::U),  // ／ ０..９ FULLWIDTH DIGITS
        (0x1A, 0x1B, VerticalOrientation::Tr), // ： ； FULLWIDTH COLON, SEMICOLON
        (0x1C, 0x1E, VerticalOrientation::R),  // ＜ ＝ ＞
        (0x1F, 0x1F, VerticalOrientation::Tu), // ？ FULLWIDTH QUESTION MARK
        (0x20, 0x3A, VerticalOrientation::U),  // ＠ Ａ..Ｚ FULLWIDTH UPPERCASE LATIN
        (0x3B, 0x3B, VerticalOrientation::Tr), // ［ FULLWIDTH LEFT SQUARE BRACKET
        (0x3C, 0x3C, VerticalOrientation::U),  // ＼ FULLWIDTH REVERSE SOLIDUS
        (0x3D, 0x3D, VerticalOrientation::Tr), // ］ FULLWIDTH RIGHT SQUARE BRACKET
        (0x3E, 0x3E, VerticalOrientation::U),  // ＾ FULLWIDTH CIRCUMFLEX ACCENT
        (0x3F, 0x3F, VerticalOrientation::Tr), // ＿ FULLWIDTH LOW LINE
        (0x40, 0x5A, VerticalOrientation::U),  // ｀ ａ..ｚ FULLWIDTH LOWERCASE LATIN
        (0x5B, 0x60, VerticalOrientation::Tr), // ｛ ｜ ｝ ～ ｟ ｠
        (0xE0, 0xE2, VerticalOrientation::U),  // ￠ ￡ ￢
        (0xE3, 0xE3, VerticalOrientation::Tr), // ￣ FULLWIDTH MACRON
        (0xE4, 0xE7, VerticalOrientation::U),  // ￤ ￥ ￦
        (0xFC, 0xFD, VerticalOrientation::U),  // Object Replacement / Replacement Character
    ],
);

/// Compact pool of heterogeneous BMP slabs indexed by [`BMP_PAGE_INDEX`].
pub const BMP_CUSTOM_SLABS: [[u8; SLAB_BYTES]; 19] = [
    SLAB_00, // 0
    SLAB_02, // 1
    SLAB_16, // 2
    SLAB_18, // 3
    SLAB_20, // 4
    SLAB_21, // 5
    SLAB_22, // 6
    SLAB_23, // 7
    SLAB_24, // 8
    SLAB_25, // 9
    SLAB_27, // 10
    SLAB_2B, // 11
    SLAB_2E, // 12
    SLAB_30, // 13
    SLAB_31, // 14
    SLAB_32, // 15
    SLAB_33, // 16
    SLAB_A4, // 17
    SLAB_A9, // 18
];

/// Separate custom indices for pages `0xFE` and `0xFF` to keep total slab pool tight and clear.
const SLAB_IDX_FE: u8 = 19;
const SLAB_IDX_FF: u8 = 20;

/// Build the 256-entry BMP page index mapping `(cp >> 8)` to either a slab pool index
/// or a uniform sentinel (`PAGE_UNIFORM_U` / `PAGE_UNIFORM_R`).
const fn build_bmp_page_index() -> [u8; 256] {
    let mut table = [PAGE_UNIFORM_R; 256];

    // Hangul Jamo (U+1100..=U+11FF)
    table[0x11] = PAGE_UNIFORM_U;
    // Unified Canadian Aboriginal Syllabics (U+1400..=U+15FF)
    table[0x14] = PAGE_UNIFORM_U;
    table[0x15] = PAGE_UNIFORM_U;
    // Miscellaneous Symbols (U+2600..=U+26FF)
    table[0x26] = PAGE_UNIFORM_U;
    // Kangxi Radicals + Ideographic Description (U+2F00..=U+2FFF)
    table[0x2F] = PAGE_UNIFORM_U;

    // CJK Unified Ideographs Ext A (U+3400..=U+4DBF), Yijing (4DC0..=4DFF),
    // CJK Unified Ideographs (U+4E00..=U+9FFF), Yi Syllables (U+A000..=U+A3FF)
    let mut page = 0x34usize;
    while page <= 0xA3 {
        table[page] = PAGE_UNIFORM_U;
        page += 1;
    }

    // Hangul Syllables (U+AC00..=U+D7AF) + Hangul Jamo Extended-B (U+D7B0..=U+D7FF)
    page = 0xAC;
    while page <= 0xD7 {
        table[page] = PAGE_UNIFORM_U;
        page += 1;
    }

    // Private Use Area (U+E000..=U+F8FF — includes Hancom Old Hangul PUA U+E0BC..=U+F8F7)
    page = 0xE0;
    while page <= 0xF8 {
        table[page] = PAGE_UNIFORM_U;
        page += 1;
    }

    // CJK Compatibility Ideographs (U+F900..=U+FAFF)
    table[0xF9] = PAGE_UNIFORM_U;
    table[0xFA] = PAGE_UNIFORM_U;

    // Heterogeneous custom slab pages
    table[0x00] = 0;
    table[0x02] = 1;
    table[0x16] = 2;
    table[0x18] = 3;
    table[0x20] = 4;
    table[0x21] = 5;
    table[0x22] = 6;
    table[0x23] = 7;
    table[0x24] = 8;
    table[0x25] = 9;
    table[0x27] = 10;
    table[0x2B] = 11;
    table[0x2E] = 12;
    table[0x30] = 13;
    table[0x31] = 14;
    table[0x32] = 15;
    table[0x33] = 16;
    table[0xA4] = 17;
    table[0xA9] = 18;
    table[0xFE] = SLAB_IDX_FE;
    table[0xFF] = SLAB_IDX_FF;

    table
}

/// 256-byte BMP high-page directory for O(1) UAX #50 slab lookup.
pub const BMP_PAGE_INDEX: [u8; 256] = build_bmp_page_index();

/// Total compact table memory footprint in bytes (page directory + all 21 custom 64-byte slabs).
pub const UAX50_TABLE_FOOTPRINT_BYTES: usize = 256 + (21 * SLAB_BYTES);

/// Lookup UAX #50 [`VerticalOrientation`] for any supplementary Unicode scalar value (`>= U+10000`).
#[inline]
pub const fn lookup_supplementary_orientation(cp: u32) -> VerticalOrientation {
    match cp {
        // Egyptian & Anatolian Hieroglyphs, Ideographic Symbols, Tangut, Khitan, Nushu
        0x13000..=0x1345F
        | 0x14400..=0x1467F
        | 0x16FE0..=0x18D7F
        | 0x1AFF0..=0x1B12F
        | 0x1B170..=0x1B2FF
        | 0x1CF00..=0x1CFCF => VerticalOrientation::U,
        // Small Kana Extension (U+1B130..=U+1B16F): Tu
        0x1B130..=0x1B16F => VerticalOrientation::Tu,
        // Tai Xuan Jing Symbols & Counting Rod Numerals
        0x1D300..=0x1D37F => VerticalOrientation::U,
        // Sutton SignWriting
        0x1D800..=0x1DAAF => VerticalOrientation::U,
        // Square Hiragana Hoka & Squared Katakana Koko (Tu)
        0x1F200..=0x1F201 => VerticalOrientation::Tu,
        // Mahjong, Domino, Playing Cards, Enclosed Alphanumeric/Ideographic Supp, Emoji, Pictographs
        0x1F000..=0x1F1FF | 0x1F202..=0x1FAFF => VerticalOrientation::U,
        // SIP (Plane 2: CJK Unified Ideographs Ext B–F, CJK Compat Ideographs Supplement)
        // TIP (Plane 3: CJK Unified Ideographs Ext G–I and reserved ideographic planes)
        0x20000..=0x3FFFD => VerticalOrientation::U,
        // Supplementary Private Use Area A & B
        0xF0000..=0x10FFFD => VerticalOrientation::U,
        // All other supplementary scripts (historic alphabetic, math alphanumerics, etc.)
        _ => VerticalOrientation::R,
    }
}

/// O(1) lookup of the UAX #50 [`VerticalOrientation`] property for any Unicode code point (`u32`).
#[inline]
pub const fn vertical_orientation_u32(cp: u32) -> VerticalOrientation {
    if cp <= 0xFFFF {
        let page = (cp >> 8) as usize;
        let low = (cp & 0xFF) as u8;
        let idx = BMP_PAGE_INDEX[page];
        match idx {
            PAGE_UNIFORM_U => VerticalOrientation::U,
            PAGE_UNIFORM_R => VerticalOrientation::R,
            PAGE_UNIFORM_TU => VerticalOrientation::Tu,
            PAGE_UNIFORM_TR => VerticalOrientation::Tr,
            SLAB_IDX_FE => unpack_slab_entry(&SLAB_FE, low),
            SLAB_IDX_FF => unpack_slab_entry(&SLAB_FF, low),
            slab_idx => unpack_slab_entry(&BMP_CUSTOM_SLABS[slab_idx as usize], low),
        }
    } else {
        lookup_supplementary_orientation(cp)
    }
}

/// O(1) lookup of the UAX #50 [`VerticalOrientation`] property for a Rust `char`.
#[inline]
pub const fn vertical_orientation(ch: char) -> VerticalOrientation {
    vertical_orientation_u32(ch as u32)
}

/// Returns `true` if `ch` belongs to a CJK Unified Ideographs range (BMP, Ext A, Compatibility,
/// or SIP/TIP Extensions B–I).
#[inline]
pub const fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x3134F
            | 0x31350..=0x323AF
    )
}

/// Returns `true` if `ch` is a Hangul syllable, modern/old conjoining Jamo, or Hangul compatibility Jamo.
#[inline]
pub const fn is_hangul_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
    )
}

// ============================================================================
// OpenType `vert` / `vrt2` Glyph Substitution & Optical Fallback Mapping
// ============================================================================

/// OpenType vertical feature tag applicable to a glyph substitution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VertFeatureTag {
    /// Standard OpenType `vert` feature (Vertical Alternates for `Tu`/`Tr` punctuation & kana).
    Vert,
    /// OpenType `vrt2` feature (Vertical Alternates and Rotation — includes rotated Latin/halfwidth).
    Vrt2,
    /// No vertical alternate needed (identity upright glyph).
    None,
}

/// Resolution mode describing what OpenType vertical features the active font provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VertFontSupport {
    /// Font has full OpenType `vert` GSUB table (or Unicode Vertical Presentation Form glyphs).
    #[default]
    VertFormsAvailable,
    /// Font supports `vrt2` pre-rotated alternates in addition to `vert`.
    Vrt2Available,
    /// Fallback font lacks `vert`/`vrt2` GSUB tables; rely on rotation and optical shifts.
    NoVertGsub,
}

/// Category of vertical glyph transformation applied to a single code point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VertSubstitutionKind {
    /// Substituted directly with a Unicode Vertical Presentation Form (`U+FE10..=U+FE4F`).
    PresentationForm(char),
    /// Kept upright with an optical `(dx_em, dy_em)` shift (e.g., small Kana or `、。` without `vert`).
    OpticalShift { dx_em: f64, dy_em: f64 },
    /// Rotated 90° clockwise fallback (for `Tr` punctuation without `vert` or `R` sideways chars).
    Rotate90Cw,
    /// Pre-rotated glyph provided by `vrt2` (0° engine rotation because glyph outline is rotated).
    Vrt2PreRotated,
    /// Unchanged upright glyph (`0°`, no shift).
    Identity,
}

/// Complete `vert`/`vrt2` substitution mapping descriptor for a single code point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertSubstitutionEntry {
    /// Source horizontal Unicode code point.
    pub source: char,
    /// Unicode Vertical Form / CJK Compatibility Form code point, if one exists in Unicode.
    pub vertical_form: Option<char>,
    /// UAX #50 property of `source`.
    pub orientation: VerticalOrientation,
    /// Applicable OpenType feature tag (`vert` vs `vrt2`).
    pub feature_tag: VertFeatureTag,
    /// Fallback optical shift in em units when rendered upright without a `vert` glyph.
    pub fallback_dx_em: f64,
    pub fallback_dy_em: f64,
    /// Clockwise rotation in degrees when no `vert` glyph is available (`0.0` or `90.0`).
    pub fallback_rotation_deg: f64,
}

/// Resolved glyph display directive for a single character in vertical layout.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedVerticalGlyph {
    pub source: char,
    pub display_char: char,
    pub orientation: VerticalOrientation,
    pub kind: VertSubstitutionKind,
    pub feature_tag: VertFeatureTag,
    /// Effective clockwise rotation angle in degrees (`0.0` or `90.0`).
    pub rotation_deg: f64,
    /// Optical horizontal offset relative to column centerline, in em units.
    pub optical_dx_em: f64,
    /// Optical vertical offset relative to cell top, in em units.
    pub optical_dy_em: f64,
}

/// Comprehensive `vert`/`vrt2` substitution table for brackets, quotes, dashes, wave dashes,
/// ellipses, CJK punctuation, and fullwidth punctuation.
pub const VERT_SUBSTITUTION_TABLE: &[VertSubstitutionEntry] = &[
    // --- CJK Ideographic & Fullwidth Punctuation (Tu / Tr) ---
    VertSubstitutionEntry {
        source: '、',
        vertical_form: Some('\u{FE11}'), // ︑ PRESENTATION FORM FOR VERTICAL IDEOGRAPHIC COMMA
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.30,
        fallback_dy_em: -0.28,
        fallback_rotation_deg: 0.0,
    },
    VertSubstitutionEntry {
        source: '。',
        vertical_form: Some('\u{FE12}'), // ︒ PRESENTATION FORM FOR VERTICAL IDEOGRAPHIC FULL STOP
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.30,
        fallback_dy_em: -0.28,
        fallback_rotation_deg: 0.0,
    },
    VertSubstitutionEntry {
        source: '，',
        vertical_form: Some('\u{FE10}'), // ︐ PRESENTATION FORM FOR VERTICAL COMMA
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.28,
        fallback_dy_em: -0.26,
        fallback_rotation_deg: 0.0,
    },
    VertSubstitutionEntry {
        source: '．',
        vertical_form: Some('\u{FE12}'),
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.28,
        fallback_dy_em: -0.26,
        fallback_rotation_deg: 0.0,
    },
    VertSubstitutionEntry {
        source: '：',
        vertical_form: Some('\u{FE13}'), // ︓ PRESENTATION FORM FOR VERTICAL COLON
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '；',
        vertical_form: Some('\u{FE14}'), // ︔ PRESENTATION FORM FOR VERTICAL SEMICOLON
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '！',
        vertical_form: Some('\u{FE15}'), // ︕ PRESENTATION FORM FOR VERTICAL EXCLAMATION MARK
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 0.0,
    },
    VertSubstitutionEntry {
        source: '？',
        vertical_form: Some('\u{FE16}'), // ︖ PRESENTATION FORM FOR VERTICAL QUESTION MARK
        orientation: VerticalOrientation::Tu,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 0.0,
    },
    // --- Corner Brackets, Angle Brackets, Lenticular & Tortoise Brackets ---
    VertSubstitutionEntry {
        source: '「',
        vertical_form: Some('\u{FE41}'), // ﹁
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '」',
        vertical_form: Some('\u{FE42}'), // ﹂
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '『',
        vertical_form: Some('\u{FE43}'), // ﹃
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '』',
        vertical_form: Some('\u{FE44}'), // ﹄
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〈',
        vertical_form: Some('\u{FE3F}'), // ︿
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〉',
        vertical_form: Some('\u{FE40}'), // ﹀
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '《',
        vertical_form: Some('\u{FE3D}'), // ︽
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '》',
        vertical_form: Some('\u{FE3E}'), // ︾
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '【',
        vertical_form: Some('\u{FE3B}'), // ︻
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '】',
        vertical_form: Some('\u{FE3C}'), // ︼
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〔',
        vertical_form: Some('\u{FE39}'), // ︹
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〕',
        vertical_form: Some('\u{FE3A}'), // ︺
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〖',
        vertical_form: Some('\u{FE17}'), // ︗
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〗',
        vertical_form: Some('\u{FE18}'), // ︘
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    // --- Fullwidth & ASCII Parentheses, Square Brackets, Curly Braces ---
    VertSubstitutionEntry {
        source: '（',
        vertical_form: Some('\u{FE35}'), // ︵
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '）',
        vertical_form: Some('\u{FE36}'), // ︶
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '(',
        vertical_form: Some('\u{FE35}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: ')',
        vertical_form: Some('\u{FE36}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '｛',
        vertical_form: Some('\u{FE37}'), // ︷
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '｝',
        vertical_form: Some('\u{FE38}'), // ︸
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '{',
        vertical_form: Some('\u{FE37}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '}',
        vertical_form: Some('\u{FE38}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '［',
        vertical_form: Some('\u{FE47}'), // ﹇
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '］',
        vertical_form: Some('\u{FE48}'), // ﹈
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '[',
        vertical_form: Some('\u{FE47}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: ']',
        vertical_form: Some('\u{FE48}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vrt2,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    // --- Quotation Marks (Curly & Double-Prime) ---
    VertSubstitutionEntry {
        source: '‘',
        vertical_form: Some('\u{FE41}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '’',
        vertical_form: Some('\u{FE42}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '“',
        vertical_form: Some('\u{301D}'), // 〝 REVERSED DOUBLE PRIME QUOTATION MARK
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '”',
        vertical_form: Some('\u{301F}'), // 〟 LOW DOUBLE PRIME QUOTATION MARK
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〝',
        vertical_form: None,
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〞',
        vertical_form: None,
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    // --- Dashes, Wave Dashes, Prolonged Sound Mark, Low Line ---
    VertSubstitutionEntry {
        source: '—',                     // EM DASH
        vertical_form: Some('\u{FE31}'), // ︱ PRESENTATION FORM FOR VERTICAL EM DASH
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '―', // HORIZONTAL BAR
        vertical_form: Some('\u{FE31}'),
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '–',                     // EN DASH
        vertical_form: Some('\u{FE32}'), // ︲ PRESENTATION FORM FOR VERTICAL EN DASH
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '＿',                    // FULLWIDTH LOW LINE
        vertical_form: Some('\u{FE33}'), // ︳ PRESENTATION FORM FOR VERTICAL LOW LINE
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〜',                    // WAVE DASH (U+301C)
        vertical_form: Some('\u{FE34}'), // ︴ PRESENTATION FORM FOR VERTICAL WAVY LOW LINE
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '～', // FULLWIDTH TILDE (U+FF5E)
        vertical_form: Some('\u{FE34}'),
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '〰', // WAVY DASH (U+3030)
        vertical_form: Some('\u{FE34}'),
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: 'ー', // KATAKANA-HIRAGANA PROLONGED SOUND MARK (U+30FC)
        vertical_form: None,
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '゠', // KATAKANA-HIRAGANA DOUBLE HYPHEN (U+30A0)
        vertical_form: None,
        orientation: VerticalOrientation::Tr,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    // --- Ellipses ---
    VertSubstitutionEntry {
        source: '…',                     // HORIZONTAL ELLIPSIS (U+2026)
        vertical_form: Some('\u{FE19}'), // ︙ PRESENTATION FORM FOR VERTICAL HORIZONTAL ELLIPSIS
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
    VertSubstitutionEntry {
        source: '‥',                     // TWO DOT LEADER (U+2025)
        vertical_form: Some('\u{FE30}'), // ︰ PRESENTATION FORM FOR VERTICAL TWO DOT LEADER
        orientation: VerticalOrientation::R,
        feature_tag: VertFeatureTag::Vert,
        fallback_dx_em: 0.0,
        fallback_dy_em: 0.0,
        fallback_rotation_deg: 90.0,
    },
];

/// Look up an explicit `vert`/`vrt2` substitution entry for `ch`.
pub fn lookup_vert_substitution(ch: char) -> Option<&'static VertSubstitutionEntry> {
    VERT_SUBSTITUTION_TABLE.iter().find(|e| e.source == ch)
}

/// Returns `true` if `ch` is a small Hiragana, small Katakana, or Katakana Phonetic Extension
/// character that receives a top-right optical shift in vertical writing when `vert` is absent.
#[inline]
pub const fn is_small_kana(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3041
            | 0x3043
            | 0x3045
            | 0x3047
            | 0x3049
            | 0x3063
            | 0x3083
            | 0x3085
            | 0x3087
            | 0x308E
            | 0x3095..=0x3096
            | 0x30A1
            | 0x30A3
            | 0x30A5
            | 0x30A7
            | 0x30A9
            | 0x30C3
            | 0x30E3
            | 0x30E5
            | 0x30E7
            | 0x30EE
            | 0x30F5..=0x30F6
            | 0x31F0..=0x31FF
            | 0x1B130..=0x1B16F
    )
}

/// Policy controlling how `R` (Rotated) characters behave in vertical writing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextOrientationPolicy {
    /// CSS `text-orientation: mixed` / Hancom `VerticalRotateLatin`:
    /// `U`/`Tu` upright, `Tr` uses `vert` or rotates 90° CW, `R` rotates 90° CW.
    #[default]
    Mixed,
    /// CSS `text-orientation: upright` / Hancom `VerticalUprightLatin`:
    /// All characters (including Latin & digits) are set upright except brackets/dashes with `vert`.
    Upright,
    /// CSS `text-orientation: sideways`:
    /// Every glyph is rotated 90° clockwise regardless of UAX #50 class.
    Sideways,
}

impl TextOrientationPolicy {
    /// Convert Hancom's [`VerticalTextMode`] to the corresponding [`TextOrientationPolicy`].
    #[inline]
    pub const fn from_vertical_text_mode(mode: VerticalTextMode) -> Self {
        match mode {
            VerticalTextMode::Horizontal | VerticalTextMode::VerticalRotateLatin => Self::Mixed,
            VerticalTextMode::VerticalUprightLatin => Self::Upright,
        }
    }
}

/// Resolve the display character, rotation angle, and optical shift for a single character `ch`
/// under UAX #50 + `vert`/`vrt2` substitution rules.
pub fn resolve_vertical_glyph(
    ch: char,
    policy: TextOrientationPolicy,
    font_support: VertFontSupport,
) -> ResolvedVerticalGlyph {
    let orient = vertical_orientation(ch);

    if policy == TextOrientationPolicy::Sideways {
        return ResolvedVerticalGlyph {
            source: ch,
            display_char: ch,
            orientation: orient,
            kind: VertSubstitutionKind::Rotate90Cw,
            feature_tag: VertFeatureTag::None,
            rotation_deg: 90.0,
            optical_dx_em: 0.0,
            optical_dy_em: 0.0,
        };
    }

    // Check explicit vert/vrt2 substitution table first
    if let Some(entry) = lookup_vert_substitution(ch) {
        let can_use_vert = match (entry.feature_tag, font_support) {
            (VertFeatureTag::Vert, VertFontSupport::VertFormsAvailable)
            | (VertFeatureTag::Vert | VertFeatureTag::Vrt2, VertFontSupport::Vrt2Available) => true,
            (VertFeatureTag::Vrt2, VertFontSupport::VertFormsAvailable) => {
                // ASCII brackets in upright/mixed CJK contexts can map to vertical forms when
                // explicitly requested via PresentationForm; keep ASCII rotated in Mixed mode
                // unless font supports Vrt2 or policy is Upright.
                policy == TextOrientationPolicy::Upright
            }
            _ => false,
        };

        if can_use_vert && let Some(vform) = entry.vertical_form {
            return ResolvedVerticalGlyph {
                source: ch,
                display_char: vform,
                orientation: orient,
                kind: VertSubstitutionKind::PresentationForm(vform),
                feature_tag: entry.feature_tag,
                rotation_deg: 0.0,
                optical_dx_em: 0.0,
                optical_dy_em: 0.0,
            };
        }

        // No vertical presentation form available (or NoVertGsub): apply UAX #50 fallback
        if entry.fallback_rotation_deg.abs() > 1e-6 {
            return ResolvedVerticalGlyph {
                source: ch,
                display_char: ch,
                orientation: orient,
                kind: VertSubstitutionKind::Rotate90Cw,
                feature_tag: entry.feature_tag,
                rotation_deg: entry.fallback_rotation_deg,
                optical_dx_em: 0.0,
                optical_dy_em: 0.0,
            };
        }

        if entry.fallback_dx_em.abs() > 1e-6 || entry.fallback_dy_em.abs() > 1e-6 {
            return ResolvedVerticalGlyph {
                source: ch,
                display_char: ch,
                orientation: orient,
                kind: VertSubstitutionKind::OpticalShift {
                    dx_em: entry.fallback_dx_em,
                    dy_em: entry.fallback_dy_em,
                },
                feature_tag: entry.feature_tag,
                rotation_deg: 0.0,
                optical_dx_em: entry.fallback_dx_em,
                optical_dy_em: entry.fallback_dy_em,
            };
        }
    }

    // Small Kana optical shift in Tu mode when font lacks `vert` GSUB
    if is_small_kana(ch) {
        if font_support == VertFontSupport::NoVertGsub {
            return ResolvedVerticalGlyph {
                source: ch,
                display_char: ch,
                orientation: orient,
                kind: VertSubstitutionKind::OpticalShift {
                    dx_em: 0.10,
                    dy_em: -0.08,
                },
                feature_tag: VertFeatureTag::Vert,
                rotation_deg: 0.0,
                optical_dx_em: 0.10,
                optical_dy_em: -0.08,
            };
        }
        return ResolvedVerticalGlyph {
            source: ch,
            display_char: ch,
            orientation: orient,
            kind: VertSubstitutionKind::Identity,
            feature_tag: VertFeatureTag::Vert,
            rotation_deg: 0.0,
            optical_dx_em: 0.0,
            optical_dy_em: 0.0,
        };
    }

    // General UAX #50 dispatch
    match orient {
        VerticalOrientation::U | VerticalOrientation::Tu => ResolvedVerticalGlyph {
            source: ch,
            display_char: ch,
            orientation: orient,
            kind: VertSubstitutionKind::Identity,
            feature_tag: if orient == VerticalOrientation::Tu {
                VertFeatureTag::Vert
            } else {
                VertFeatureTag::None
            },
            rotation_deg: 0.0,
            optical_dx_em: 0.0,
            optical_dy_em: 0.0,
        },
        VerticalOrientation::Tr => {
            if font_support == VertFontSupport::NoVertGsub {
                ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: orient,
                    kind: VertSubstitutionKind::Rotate90Cw,
                    feature_tag: VertFeatureTag::Vert,
                    rotation_deg: 90.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                }
            } else {
                ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: orient,
                    kind: VertSubstitutionKind::Identity,
                    feature_tag: VertFeatureTag::Vert,
                    rotation_deg: 0.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                }
            }
        }
        VerticalOrientation::R => {
            if policy == TextOrientationPolicy::Upright {
                ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: orient,
                    kind: VertSubstitutionKind::Identity,
                    feature_tag: VertFeatureTag::None,
                    rotation_deg: 0.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                }
            } else if font_support == VertFontSupport::Vrt2Available {
                ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: orient,
                    kind: VertSubstitutionKind::Vrt2PreRotated,
                    feature_tag: VertFeatureTag::Vrt2,
                    rotation_deg: 0.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                }
            } else {
                ResolvedVerticalGlyph {
                    source: ch,
                    display_char: ch,
                    orientation: orient,
                    kind: VertSubstitutionKind::Rotate90Cw,
                    feature_tag: VertFeatureTag::None,
                    rotation_deg: 90.0,
                    optical_dx_em: 0.0,
                    optical_dy_em: 0.0,
                }
            }
        }
    }
}

/// High-level run orientation bucket used for shaping contiguous text runs in vertical layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OrientationRunBucket {
    /// Upright glyphs (`0°`, including substituted `vert` presentation forms).
    Upright,
    /// Sideways 90° clockwise glyphs (Latin/numeric/symbol runs).
    Rotated90Cw,
    /// Pre-rotated `vrt2` glyphs (logically sideways, 0° transform in paint).
    Vrt2Sideways,
}

/// A contiguous run of characters sharing the same resolved vertical orientation bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct OrientationRun {
    /// Byte start offset in the input `&str`.
    pub byte_start: usize,
    /// Byte end offset (exclusive) in the input `&str`.
    pub byte_end: usize,
    /// Character index start in the input `&str`.
    pub char_start: usize,
    /// Character index end (exclusive) in the input `&str`.
    pub char_end: usize,
    /// Orientation bucket of all glyphs in this run.
    pub bucket: OrientationRunBucket,
    /// Original substring slice.
    pub source_text: String,
    /// Display string with Unicode Vertical Forms substituted where applicable.
    pub display_text: String,
    /// Per-glyph resolution records.
    pub glyphs: Vec<ResolvedVerticalGlyph>,
}

/// Segment an input string into contiguous [`OrientationRun`]s according to UAX #50,
/// [`TextOrientationPolicy`], and [`VertFontSupport`].
///
/// Spaces (`' '`) sitting strictly between two rotated Latin runs are absorbed into the
/// sideways run so multi-word English phrases (e.g., `"Hello World"`) stay in a single
/// continuous 90° clockwise run rather than fragmenting on spaces.
pub fn segment_orientation_runs(
    text: &str,
    policy: TextOrientationPolicy,
    font_support: VertFontSupport,
) -> Vec<OrientationRun> {
    if text.is_empty() {
        return Vec::new();
    }

    let entries: Vec<(usize, char)> = text.char_indices().collect();
    let mut resolved: Vec<(usize, usize, ResolvedVerticalGlyph, OrientationRunBucket)> =
        Vec::with_capacity(entries.len());

    for &(byte_pos, ch) in &entries {
        let byte_end = byte_pos + ch.len_utf8();
        let glyph = resolve_vertical_glyph(ch, policy, font_support);
        let bucket = match glyph.kind {
            VertSubstitutionKind::Rotate90Cw => OrientationRunBucket::Rotated90Cw,
            VertSubstitutionKind::Vrt2PreRotated => OrientationRunBucket::Vrt2Sideways,
            VertSubstitutionKind::PresentationForm(_)
            | VertSubstitutionKind::OpticalShift { .. }
            | VertSubstitutionKind::Identity => OrientationRunBucket::Upright,
        };
        resolved.push((byte_pos, byte_end, glyph, bucket));
    }

    // Coalesce single ASCII spaces between two sideways runs of the same bucket.
    for i in 1..resolved.len().saturating_sub(1) {
        if resolved[i].2.source == ' ' {
            let prev_bucket = resolved[i - 1].3;
            let next_bucket = resolved[i + 1].3;
            if prev_bucket == next_bucket
                && matches!(
                    prev_bucket,
                    OrientationRunBucket::Rotated90Cw | OrientationRunBucket::Vrt2Sideways
                )
            {
                resolved[i].3 = prev_bucket;
                resolved[i].2.rotation_deg = if prev_bucket == OrientationRunBucket::Rotated90Cw {
                    90.0
                } else {
                    0.0
                };
            }
        }
    }

    let mut runs: Vec<OrientationRun> = Vec::new();
    let mut i = 0usize;
    while i < resolved.len() {
        let bucket = resolved[i].3;
        let start_idx = i;
        let byte_start = resolved[i].0;
        let mut source_text = String::new();
        let mut display_text = String::new();
        let mut glyphs = Vec::new();

        while i < resolved.len() && resolved[i].3 == bucket {
            let g = resolved[i].2;
            source_text.push(g.source);
            display_text.push(g.display_char);
            glyphs.push(g);
            i += 1;
        }
        let byte_end = resolved[i - 1].1;
        runs.push(OrientationRun {
            byte_start,
            byte_end,
            char_start: start_idx,
            char_end: i,
            bucket,
            source_text,
            display_text,
            glyphs,
        });
    }

    runs
}

/// Convenience helper returning the Unicode Vertical Presentation Form for `ch` if one exists
/// in [`VERT_SUBSTITUTION_TABLE`].
#[inline]
pub fn vertical_presentation_form(ch: char) -> Option<char> {
    lookup_vert_substitution(ch).and_then(|e| e.vertical_form)
}

/// Yakumono (CJK punctuation) role in vertical typesetting for kinsoku line-breaking
/// and consecutive-punctuation vertical kerning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerticalPunctuationClass {
    /// Opening brackets prohibited at column end (`「 『 （ 【 《 〈 〔 〖 〘 〚`).
    OpeningBracket,
    /// Closing brackets prohibited at column start (`」 』 ） 】 》 〉 〕 〗 〙 〛`).
    ClosingBracket,
    /// Sentence-ending full stops (`。 ．`).
    FullStop,
    /// Ideographic / fullwidth commas (`、 ，`).
    Comma,
    /// Middle dots, colons, semicolons (`・ · ： ；`).
    MiddleDotOrColon,
    /// Inseparable dashes and ellipses (`— ― ‥ … 〜 ～`).
    Inseparable,
    /// Iteration marks and prolonged sound marks prohibited at column start (`ー 々 ゝ ゞ ヽ ヾ`).
    ProlongedOrIteration,
    /// Ordinary non-yakumono character.
    None,
}

/// Classify a character's vertical yakumono / kinsoku role.
#[inline]
pub const fn classify_vertical_punctuation(ch: char) -> VerticalPunctuationClass {
    match ch {
        '「' | '『' | '（' | '【' | '《' | '〈' | '〔' | '〖' | '〘' | '〚' | '［' | '｛'
        | '｟' | '〝' | '‘' | '“' | '\u{FE35}' | '\u{FE37}' | '\u{FE39}' | '\u{FE3B}'
        | '\u{FE3D}' | '\u{FE3F}' | '\u{FE41}' | '\u{FE43}' | '\u{FE47}' => {
            VerticalPunctuationClass::OpeningBracket
        }
        '」' | '』' | '）' | '】' | '》' | '〉' | '〕' | '〗' | '〙' | '〛' | '］' | '｝'
        | '｠' | '〞' | '〟' | '’' | '”' | '\u{FE36}' | '\u{FE38}' | '\u{FE3A}' | '\u{FE3C}'
        | '\u{FE3E}' | '\u{FE40}' | '\u{FE42}' | '\u{FE44}' | '\u{FE48}' => {
            VerticalPunctuationClass::ClosingBracket
        }
        '。' | '．' | '\u{FE12}' => VerticalPunctuationClass::FullStop,
        '、' | '，' | '\u{FE10}' | '\u{FE11}' => VerticalPunctuationClass::Comma,
        '・' | '·' | '：' | '；' | '\u{FE13}' | '\u{FE14}' => {
            VerticalPunctuationClass::MiddleDotOrColon
        }
        '—' | '―' | '–' | '‥' | '…' | '〜' | '～' | '〰' | '\u{FE19}' | '\u{FE30}' | '\u{FE31}'
        | '\u{FE32}' | '\u{FE34}' => VerticalPunctuationClass::Inseparable,
        'ー' | '々' | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ' | '〻' | '！' | '？' | '\u{FE15}' | '\u{FE16}' => {
            VerticalPunctuationClass::ProlongedOrIteration
        }
        _ => VerticalPunctuationClass::None,
    }
}

/// Returns `true` if `ch` is prohibited at the start of a vertical column (행두 금칙 / gyōtō kinsoku).
#[inline]
pub const fn is_vertical_line_start_prohibited(ch: char) -> bool {
    matches!(
        classify_vertical_punctuation(ch),
        VerticalPunctuationClass::ClosingBracket
            | VerticalPunctuationClass::FullStop
            | VerticalPunctuationClass::Comma
            | VerticalPunctuationClass::MiddleDotOrColon
            | VerticalPunctuationClass::ProlongedOrIteration
    ) || is_small_kana(ch)
}

/// Returns `true` if `ch` is prohibited at the end of a vertical column (행말 금칙 / gyōmatsu kinsoku).
#[inline]
pub const fn is_vertical_line_end_prohibited(ch: char) -> bool {
    matches!(
        classify_vertical_punctuation(ch),
        VerticalPunctuationClass::OpeningBracket
    )
}

/// Compute JLREQ/KLREQ vertical yakumono advance squeeze delta (in em units, `<= 0.0`)
/// between two adjacent characters in a vertical column.
///
/// For example, adjacent closing bracket + comma (`」、`) or closing + opening (`」「`)
/// compresses by `-0.5em` so consecutive half-filled em squares do not leave awkward gaps.
#[inline]
pub const fn vertical_yakumono_pair_squeeze_em(prev: char, next: char) -> f64 {
    let p = classify_vertical_punctuation(prev);
    let n = classify_vertical_punctuation(next);
    match (p, n) {
        (
            VerticalPunctuationClass::ClosingBracket,
            VerticalPunctuationClass::ClosingBracket
            | VerticalPunctuationClass::Comma
            | VerticalPunctuationClass::FullStop
            | VerticalPunctuationClass::OpeningBracket,
        ) => -0.5,
        (
            VerticalPunctuationClass::Comma | VerticalPunctuationClass::FullStop,
            VerticalPunctuationClass::OpeningBracket | VerticalPunctuationClass::ClosingBracket,
        ) => -0.5,
        (VerticalPunctuationClass::OpeningBracket, VerticalPunctuationClass::OpeningBracket) => {
            -0.5
        }
        (VerticalPunctuationClass::MiddleDotOrColon, VerticalPunctuationClass::OpeningBracket)
        | (VerticalPunctuationClass::ClosingBracket, VerticalPunctuationClass::MiddleDotOrColon) => {
            -0.25
        }
        _ => 0.0,
    }
}

/// Statistics summarizing UAX #50 orientation distribution across a text slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OrientationSummary {
    pub total_chars: usize,
    pub upright_count: usize,
    pub rotated_count: usize,
    pub transformed_upright_count: usize,
    pub transformed_rotated_count: usize,
}

/// Compute UAX #50 class counts across `text` for diagnostics and script profiling.
pub fn summarize_orientations(text: &str) -> OrientationSummary {
    let mut summary = OrientationSummary::default();
    for ch in text.chars() {
        summary.total_chars += 1;
        match vertical_orientation(ch) {
            VerticalOrientation::U => summary.upright_count += 1,
            VerticalOrientation::R => summary.rotated_count += 1,
            VerticalOrientation::Tu => summary.transformed_upright_count += 1,
            VerticalOrientation::Tr => summary.transformed_rotated_count += 1,
        }
    }
    summary
}

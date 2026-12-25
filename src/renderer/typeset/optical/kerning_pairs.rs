//! Built-in Optical Kerning Pair Matrix (Latin + CJK/Hangul-Punctuation).
//!
//! All kerning pairs are bit-packed into a compact, strictly sorted `&[(u32, i16)]`
//! binary-search table where:
//! - Key (`u32`): `(left_token << 16) | right_token`, where each 16-bit token is either
//!   a BMP Unicode scalar value (`U+0000..=U+FFFF`) or a canonical script-class sentinel
//!   (`CLASS_HANGUL_SYLLABLE`, `CLASS_CJK_IDEOGRAPH`, `CLASS_KANA`) so all 11,172 Hangul
//!   syllables and 20,000+ Hanja/Kanji share compact optical punctuation spacing rules.
//! - Value (`i16`): Signed optical kerning adjustment in **milli-em** (`1/1000 em`;
//!   negative tightens spacing, positive loosens spacing).

use crate::renderer::typeset::script::ShapedCluster;

/// Canonical 16-bit token representing any modern Hangul syllable (`U+AC00..=U+D7A3`) or Jamo.
pub const CLASS_HANGUL_SYLLABLE: u16 = 0xE001;
/// Canonical 16-bit token representing any CJK Unified Ideograph (`U+4E00..=U+9FFF`, Ext A, Compat).
pub const CLASS_CJK_IDEOGRAPH: u16 = 0xE002;
/// Canonical 16-bit token representing Hiragana or Katakana (`U+3040..=U+30FF`).
pub const CLASS_KANA: u16 = 0xE003;

/// Bit-pack two 16-bit kerning tokens into a single `u32` search key.
#[inline]
pub const fn pack_kerning_key(left: u16, right: u16) -> u32 {
    ((left as u32) << 16) | (right as u32)
}

/// Unpack a bit-packed `u32` kerning key back into `(left_token, right_token)`.
#[inline]
pub const fn unpack_kerning_key(key: u32) -> (u16, u16) {
    ((key >> 16) as u16, (key & 0xFFFF) as u16)
}

#[inline]
const fn b16(byte: u8) -> u16 {
    byte as u16
}

/// Map a BMP character to its exact 16-bit token, or `None` for supplementary-plane chars.
#[inline]
pub const fn char_to_exact_token(ch: char) -> Option<u16> {
    let cp = ch as u32;
    if cp <= 0xFFFF { Some(cp as u16) } else { None }
}

/// Map a character to its script-class kerning sentinel token if it belongs to a bulk CJK/Hangul range.
#[inline]
pub const fn char_to_class_token(ch: char) -> Option<u16> {
    let cp = ch as u32;
    match cp {
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7A3 | 0xA960..=0xA97F | 0xD7B0..=0xD7FF => {
            Some(CLASS_HANGUL_SYLLABLE)
        }
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2FA1F => {
            Some(CLASS_CJK_IDEOGRAPH)
        }
        0x3040..=0x309F | 0x30A0..=0x30FF | 0x31F0..=0x31FF => Some(CLASS_KANA),
        _ => None,
    }
}

/// Compact, strictly ascending sorted `(packed_pair_u32, milli_em_i16)` optical kerning matrix.
///
/// Covers classic Latin kerning pairs (`AV`, `To`, `Wa`, `LT`, `Ye`, `VA`, `P.`, `T,`, etc.),
/// Hangul/CJK + punctuation optical spacing pairs (opening/closing brackets, middle dots `·`/`・`,
/// stops/commas), and adjacent CJK bracket/punctuation optical tightening.
pub const OPTICAL_KERNING_PAIRS: &[(u32, i16)] = &[
    (pack_kerning_key(b16(b'"'), b16(b'A')), -55),
    (pack_kerning_key(b16(b'('), b16(b'f')), 25),
    (pack_kerning_key(b16(b'('), b16(b'j')), 35),
    (pack_kerning_key(b16(b'('), CLASS_HANGUL_SYLLABLE), -60),
    (pack_kerning_key(b16(b','), b16(b'"')), -65),
    (pack_kerning_key(b16(b','), 0x201D), -70),
    (pack_kerning_key(b16(b'.'), b16(b'"')), -65),
    (pack_kerning_key(b16(b'.'), 0x201D), -70),
    (pack_kerning_key(b16(b'1'), b16(b'1')), -40),
    (pack_kerning_key(b16(b'4'), b16(b'7')), -25),
    (pack_kerning_key(b16(b'7'), b16(b',')), -80),
    (pack_kerning_key(b16(b'7'), b16(b'.')), -80),
    (pack_kerning_key(b16(b'7'), b16(b'4')), -40),
    (pack_kerning_key(b16(b'A'), b16(b'"')), -55),
    (pack_kerning_key(b16(b'A'), b16(b'C')), -25),
    (pack_kerning_key(b16(b'A'), b16(b'G')), -25),
    (pack_kerning_key(b16(b'A'), b16(b'O')), -25),
    (pack_kerning_key(b16(b'A'), b16(b'Q')), -25),
    (pack_kerning_key(b16(b'A'), b16(b'T')), -80),
    (pack_kerning_key(b16(b'A'), b16(b'V')), -95),
    (pack_kerning_key(b16(b'A'), b16(b'W')), -75),
    (pack_kerning_key(b16(b'A'), b16(b'Y')), -90),
    (pack_kerning_key(b16(b'A'), b16(b'v')), -45),
    (pack_kerning_key(b16(b'A'), b16(b'w')), -35),
    (pack_kerning_key(b16(b'A'), b16(b'y')), -45),
    (pack_kerning_key(b16(b'A'), 0x201D), -65),
    (pack_kerning_key(b16(b'F'), b16(b',')), -95),
    (pack_kerning_key(b16(b'F'), b16(b'.')), -95),
    (pack_kerning_key(b16(b'F'), b16(b'A')), -75),
    (pack_kerning_key(b16(b'F'), b16(b'J')), -45),
    (pack_kerning_key(b16(b'F'), b16(b'a')), -45),
    (pack_kerning_key(b16(b'F'), b16(b'e')), -40),
    (pack_kerning_key(b16(b'F'), b16(b'o')), -45),
    (pack_kerning_key(b16(b'F'), b16(b'r')), -30),
    (pack_kerning_key(b16(b'F'), b16(b'u')), -30),
    (pack_kerning_key(b16(b'K'), b16(b'C')), -25),
    (pack_kerning_key(b16(b'K'), b16(b'G')), -25),
    (pack_kerning_key(b16(b'K'), b16(b'O')), -30),
    (pack_kerning_key(b16(b'K'), b16(b'Q')), -25),
    (pack_kerning_key(b16(b'K'), b16(b'e')), -25),
    (pack_kerning_key(b16(b'K'), b16(b'o')), -30),
    (pack_kerning_key(b16(b'K'), b16(b'u')), -25),
    (pack_kerning_key(b16(b'K'), b16(b'y')), -35),
    (pack_kerning_key(b16(b'L'), b16(b'"')), -75),
    (pack_kerning_key(b16(b'L'), 0x0027), -75),
    (pack_kerning_key(b16(b'L'), b16(b'O')), -20),
    (pack_kerning_key(b16(b'L'), b16(b'T')), -85),
    (pack_kerning_key(b16(b'L'), b16(b'V')), -85),
    (pack_kerning_key(b16(b'L'), b16(b'W')), -70),
    (pack_kerning_key(b16(b'L'), b16(b'Y')), -90),
    (pack_kerning_key(b16(b'L'), 0x2019), -75),
    (pack_kerning_key(b16(b'L'), 0x201D), -75),
    (pack_kerning_key(b16(b'P'), b16(b',')), -105),
    (pack_kerning_key(b16(b'P'), b16(b'.')), -105),
    (pack_kerning_key(b16(b'P'), b16(b'A')), -80),
    (pack_kerning_key(b16(b'P'), b16(b'J')), -45),
    (pack_kerning_key(b16(b'P'), b16(b'a')), -35),
    (pack_kerning_key(b16(b'P'), b16(b'e')), -30),
    (pack_kerning_key(b16(b'P'), b16(b'o')), -35),
    (pack_kerning_key(b16(b'Q'), b16(b'U')), -15),
    (pack_kerning_key(b16(b'R'), b16(b'T')), -35),
    (pack_kerning_key(b16(b'R'), b16(b'V')), -40),
    (pack_kerning_key(b16(b'R'), b16(b'W')), -30),
    (pack_kerning_key(b16(b'R'), b16(b'Y')), -45),
    (pack_kerning_key(b16(b'T'), b16(b',')), -85),
    (pack_kerning_key(b16(b'T'), b16(b'-')), -65),
    (pack_kerning_key(b16(b'T'), b16(b'.')), -85),
    (pack_kerning_key(b16(b'T'), b16(b':')), -45),
    (pack_kerning_key(b16(b'T'), b16(b';')), -45),
    (pack_kerning_key(b16(b'T'), b16(b'A')), -80),
    (pack_kerning_key(b16(b'T'), b16(b'J')), -40),
    (pack_kerning_key(b16(b'T'), b16(b'O')), -25),
    (pack_kerning_key(b16(b'T'), b16(b'a')), -70),
    (pack_kerning_key(b16(b'T'), b16(b'c')), -65),
    (pack_kerning_key(b16(b'T'), b16(b'e')), -70),
    (pack_kerning_key(b16(b'T'), b16(b'o')), -75),
    (pack_kerning_key(b16(b'T'), b16(b'r')), -60),
    (pack_kerning_key(b16(b'T'), b16(b's')), -55),
    (pack_kerning_key(b16(b'T'), b16(b'u')), -60),
    (pack_kerning_key(b16(b'T'), b16(b'w')), -55),
    (pack_kerning_key(b16(b'T'), b16(b'y')), -60),
    (pack_kerning_key(b16(b'V'), b16(b',')), -95),
    (pack_kerning_key(b16(b'V'), b16(b'-')), -55),
    (pack_kerning_key(b16(b'V'), b16(b'.')), -95),
    (pack_kerning_key(b16(b'V'), b16(b':')), -45),
    (pack_kerning_key(b16(b'V'), b16(b';')), -45),
    (pack_kerning_key(b16(b'V'), b16(b'A')), -95),
    (pack_kerning_key(b16(b'V'), b16(b'J')), -40),
    (pack_kerning_key(b16(b'V'), b16(b'O')), -25),
    (pack_kerning_key(b16(b'V'), b16(b'a')), -65),
    (pack_kerning_key(b16(b'V'), b16(b'e')), -65),
    (pack_kerning_key(b16(b'V'), b16(b'o')), -70),
    (pack_kerning_key(b16(b'V'), b16(b'r')), -55),
    (pack_kerning_key(b16(b'V'), b16(b'u')), -55),
    (pack_kerning_key(b16(b'V'), b16(b'y')), -45),
    (pack_kerning_key(b16(b'W'), b16(b',')), -80),
    (pack_kerning_key(b16(b'W'), b16(b'-')), -45),
    (pack_kerning_key(b16(b'W'), b16(b'.')), -80),
    (pack_kerning_key(b16(b'W'), b16(b':')), -35),
    (pack_kerning_key(b16(b'W'), b16(b';')), -35),
    (pack_kerning_key(b16(b'W'), b16(b'A')), -75),
    (pack_kerning_key(b16(b'W'), b16(b'J')), -35),
    (pack_kerning_key(b16(b'W'), b16(b'O')), -20),
    (pack_kerning_key(b16(b'W'), b16(b'a')), -65),
    (pack_kerning_key(b16(b'W'), b16(b'e')), -60),
    (pack_kerning_key(b16(b'W'), b16(b'o')), -60),
    (pack_kerning_key(b16(b'W'), b16(b'r')), -45),
    (pack_kerning_key(b16(b'W'), b16(b'u')), -45),
    (pack_kerning_key(b16(b'W'), b16(b'y')), -40),
    (pack_kerning_key(b16(b'Y'), b16(b',')), -95),
    (pack_kerning_key(b16(b'Y'), b16(b'-')), -65),
    (pack_kerning_key(b16(b'Y'), b16(b'.')), -95),
    (pack_kerning_key(b16(b'Y'), b16(b':')), -50),
    (pack_kerning_key(b16(b'Y'), b16(b';')), -50),
    (pack_kerning_key(b16(b'Y'), b16(b'A')), -90),
    (pack_kerning_key(b16(b'Y'), b16(b'J')), -45),
    (pack_kerning_key(b16(b'Y'), b16(b'O')), -30),
    (pack_kerning_key(b16(b'Y'), b16(b'a')), -70),
    (pack_kerning_key(b16(b'Y'), b16(b'e')), -75),
    (pack_kerning_key(b16(b'Y'), b16(b'i')), -30),
    (pack_kerning_key(b16(b'Y'), b16(b'o')), -75),
    (pack_kerning_key(b16(b'Y'), b16(b'p')), -55),
    (pack_kerning_key(b16(b'Y'), b16(b'u')), -60),
    (pack_kerning_key(b16(b'Y'), b16(b'v')), -45),
    (pack_kerning_key(b16(b'['), CLASS_HANGUL_SYLLABLE), -60),
    (pack_kerning_key(b16(b'a'), b16(b'v')), -20),
    (pack_kerning_key(b16(b'a'), b16(b'w')), -15),
    (pack_kerning_key(b16(b'a'), b16(b'y')), -20),
    (pack_kerning_key(b16(b'e'), b16(b'v')), -20),
    (pack_kerning_key(b16(b'e'), b16(b'x')), -15),
    (pack_kerning_key(b16(b'e'), b16(b'y')), -20),
    (pack_kerning_key(b16(b'f'), b16(b'"')), 40),
    (pack_kerning_key(b16(b'f'), 0x0027), 45),
    (pack_kerning_key(b16(b'f'), b16(b')')), 40),
    (pack_kerning_key(b16(b'f'), b16(b']')), 35),
    (pack_kerning_key(b16(b'f'), 0x2019), 45),
    (pack_kerning_key(b16(b'f'), 0x201D), 40),
    (pack_kerning_key(b16(b'k'), b16(b'e')), -20),
    (pack_kerning_key(b16(b'k'), b16(b'o')), -20),
    (pack_kerning_key(b16(b'o'), b16(b'v')), -20),
    (pack_kerning_key(b16(b'o'), b16(b'w')), -15),
    (pack_kerning_key(b16(b'o'), b16(b'x')), -20),
    (pack_kerning_key(b16(b'o'), b16(b'y')), -20),
    (pack_kerning_key(b16(b'r'), b16(b',')), -65),
    (pack_kerning_key(b16(b'r'), b16(b'.')), -65),
    (pack_kerning_key(b16(b'v'), b16(b',')), -65),
    (pack_kerning_key(b16(b'v'), b16(b'.')), -65),
    (pack_kerning_key(b16(b'w'), b16(b',')), -55),
    (pack_kerning_key(b16(b'w'), b16(b'.')), -55),
    (pack_kerning_key(b16(b'y'), b16(b',')), -65),
    (pack_kerning_key(b16(b'y'), b16(b'.')), -65),
    (pack_kerning_key(0x00B7, 0x300C), -300),
    (pack_kerning_key(0x00B7, CLASS_HANGUL_SYLLABLE), -160),
    (pack_kerning_key(0x00B7, CLASS_CJK_IDEOGRAPH), -160),
    (pack_kerning_key(0x2018, CLASS_HANGUL_SYLLABLE), -90),
    (pack_kerning_key(0x2019, CLASS_HANGUL_SYLLABLE), -160),
    (pack_kerning_key(0x201C, b16(b'A')), -65),
    (pack_kerning_key(0x201C, CLASS_HANGUL_SYLLABLE), -90),
    (pack_kerning_key(0x201D, CLASS_HANGUL_SYLLABLE), -160),
    (pack_kerning_key(0x3001, 0x300C), -480),
    (pack_kerning_key(0x3001, 0x300E), -480),
    (pack_kerning_key(0x3001, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0x3001, 0xFF08), -480),
    (pack_kerning_key(0x3002, 0x300C), -480),
    (pack_kerning_key(0x3002, 0x300E), -480),
    (pack_kerning_key(0x3002, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0x3002, 0xFF08), -480),
    (pack_kerning_key(0x3008, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0x3009, 0x3008), -480),
    (pack_kerning_key(0x3009, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0x300A, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0x300B, 0x300A), -480),
    (pack_kerning_key(0x300B, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0x300C, 0x300E), -450),
    (pack_kerning_key(0x300C, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0x300C, CLASS_CJK_IDEOGRAPH), -100),
    (pack_kerning_key(0x300D, 0x00B7), -300),
    (pack_kerning_key(0x300D, 0x3001), -420),
    (pack_kerning_key(0x300D, 0x3002), -420),
    (pack_kerning_key(0x300D, 0x300C), -480),
    (pack_kerning_key(0x300D, 0x300E), -480),
    (pack_kerning_key(0x300D, 0x300F), -450),
    (pack_kerning_key(0x300D, 0x30FB), -350),
    (pack_kerning_key(0x300D, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0x300D, CLASS_CJK_IDEOGRAPH), -220),
    (pack_kerning_key(0x300D, CLASS_KANA), -200),
    (pack_kerning_key(0x300E, 0x300C), -450),
    (pack_kerning_key(0x300E, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0x300E, CLASS_CJK_IDEOGRAPH), -100),
    (pack_kerning_key(0x300F, 0x300C), -480),
    (pack_kerning_key(0x300F, 0x300D), -450),
    (pack_kerning_key(0x300F, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0x300F, CLASS_CJK_IDEOGRAPH), -220),
    (pack_kerning_key(0x3010, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0x3011, 0x3010), -480),
    (pack_kerning_key(0x3011, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0x3014, CLASS_HANGUL_SYLLABLE), -90),
    (pack_kerning_key(0x3015, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0x30FB, 0x300C), -350),
    (pack_kerning_key(0x30FB, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0x30FB, CLASS_CJK_IDEOGRAPH), -220),
    (pack_kerning_key(0x30FB, CLASS_KANA), -200),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, b16(b')')), -60),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, b16(b']')), -60),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x00B7), -160),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x2018), -160),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x2019), -90),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x201C), -160),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x201D), -90),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3001), -80),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3002), -80),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3008), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3009), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300A), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300B), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300C), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300D), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300E), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x300F), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3010), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3011), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3014), -200),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x3015), -90),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0x30FB), -200),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0xFF08), -220),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0xFF09), -100),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0xFF0C), -80),
    (pack_kerning_key(CLASS_HANGUL_SYLLABLE, 0xFF0E), -80),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x00B7), -160),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x300C), -220),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x300D), -100),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x300E), -220),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x300F), -100),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0x30FB), -220),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0xFF08), -220),
    (pack_kerning_key(CLASS_CJK_IDEOGRAPH, 0xFF09), -100),
    (pack_kerning_key(CLASS_KANA, 0x300C), -200),
    (pack_kerning_key(CLASS_KANA, 0x30FB), -200),
    (pack_kerning_key(CLASS_KANA, 0xFF08), -200),
    (pack_kerning_key(0xFF08, CLASS_HANGUL_SYLLABLE), -100),
    (pack_kerning_key(0xFF08, CLASS_CJK_IDEOGRAPH), -100),
    (pack_kerning_key(0xFF09, 0x3001), -420),
    (pack_kerning_key(0xFF09, 0x3002), -420),
    (pack_kerning_key(0xFF09, CLASS_HANGUL_SYLLABLE), -220),
    (pack_kerning_key(0xFF09, CLASS_CJK_IDEOGRAPH), -220),
    (pack_kerning_key(0xFF09, CLASS_KANA), -200),
    (pack_kerning_key(0xFF09, 0xFF08), -480),
    (pack_kerning_key(0xFF0C, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0xFF0C, 0xFF08), -480),
    (pack_kerning_key(0xFF0E, CLASS_HANGUL_SYLLABLE), -200),
    (pack_kerning_key(0xFF0E, 0xFF08), -480),
];

// Compile-time invariant: table MUST be strictly ascending with zero duplicate keys.
const _: () = {
    let mut i = 1;
    while i < OPTICAL_KERNING_PAIRS.len() {
        assert!(
            OPTICAL_KERNING_PAIRS[i - 1].0 < OPTICAL_KERNING_PAIRS[i].0,
            "OPTICAL_KERNING_PAIRS must be strictly sorted with unique keys"
        );
        i += 1;
    }
};

/// Binary search a sorted `(u32, i16)` pair slice for `key`.
#[inline]
pub fn binary_search_kerning_slice(table: &[(u32, i16)], key: u32) -> Option<i16> {
    table
        .binary_search_by_key(&key, |&(k, _)| k)
        .ok()
        .map(|idx| table[idx].1)
}

/// Look up an optical kerning value in milli-em directly in a sorted `(u32, i16)` slice,
/// falling back from exact BMP code-point pairs to CJK/Hangul script-class sentinel pairs.
pub fn lookup_kerning_in_slice(table: &[(u32, i16)], left: char, right: char) -> Option<i16> {
    let exact_l = char_to_exact_token(left);
    let exact_r = char_to_exact_token(right);

    if let (Some(l), Some(r)) = (exact_l, exact_r)
        && let Some(v) = binary_search_kerning_slice(table, pack_kerning_key(l, r))
    {
        return Some(v);
    }

    let class_l = char_to_class_token(left);
    let class_r = char_to_class_token(right);

    if let (Some(cl), Some(r)) = (class_l, exact_r)
        && let Some(v) = binary_search_kerning_slice(table, pack_kerning_key(cl, r))
    {
        return Some(v);
    }

    if let (Some(l), Some(cr)) = (exact_l, class_r)
        && let Some(v) = binary_search_kerning_slice(table, pack_kerning_key(l, cr))
    {
        return Some(v);
    }

    if let (Some(cl), Some(cr)) = (class_l, class_r)
        && let Some(v) = binary_search_kerning_slice(table, pack_kerning_key(cl, cr))
    {
        return Some(v);
    }

    None
}

/// Built-in + optional custom override optical kerning pair matrix backed by binary search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpticalKerningTable {
    base: &'static [(u32, i16)],
    overrides: Vec<(u32, i16)>,
}

impl Default for OpticalKerningTable {
    fn default() -> Self {
        Self::builtin()
    }
}

impl OpticalKerningTable {
    /// Create a zero-allocation view over the built-in sorted optical kerning table.
    pub const fn builtin() -> Self {
        Self {
            base: OPTICAL_KERNING_PAIRS,
            overrides: Vec::new(),
        }
    }

    /// Create a table with custom sorted override pairs (which take precedence over built-in pairs).
    pub fn with_overrides(mut pairs: Vec<(u32, i16)>) -> Self {
        pairs.sort_by_key(|&(k, _)| k);
        // Keep last value for duplicate keys
        let mut deduped: Vec<(u32, i16)> = Vec::with_capacity(pairs.len());
        for (k, v) in pairs {
            if let Some(last) = deduped.last_mut()
                && last.0 == k
            {
                last.1 = v;
            } else {
                deduped.push((k, v));
            }
        }
        Self {
            base: OPTICAL_KERNING_PAIRS,
            overrides: deduped,
        }
    }

    /// Insert or replace a single exact character pair override (milli-em).
    pub fn insert_pair(&mut self, left: char, right: char, milli_em: i16) {
        let (Some(l), Some(r)) = (char_to_exact_token(left), char_to_exact_token(right)) else {
            return;
        };
        let key = pack_kerning_key(l, r);
        match self.overrides.binary_search_by_key(&key, |&(k, _)| k) {
            Ok(idx) => self.overrides[idx].1 = milli_em,
            Err(idx) => self.overrides.insert(idx, (key, milli_em)),
        }
    }

    /// Total number of entries in the built-in base table.
    #[inline]
    pub const fn base_len(&self) -> usize {
        self.base.len()
    }

    /// Number of custom override entries.
    #[inline]
    pub fn override_len(&self) -> usize {
        self.overrides.len()
    }

    /// Look up the signed kerning adjustment in **milli-em** (`0` when no pair matches).
    #[inline]
    pub fn lookup_milli_em(&self, left: char, right: char) -> i16 {
        if !self.overrides.is_empty()
            && let Some(v) = lookup_kerning_in_slice(&self.overrides, left, right)
        {
            return v;
        }
        lookup_kerning_in_slice(self.base, left, right).unwrap_or(0)
    }

    /// Look up the signed kerning adjustment in CSS px at `font_size_px`.
    #[inline]
    pub fn lookup_px(&self, left: char, right: char, font_size_px: f64) -> f64 {
        let milli = self.lookup_milli_em(left, right);
        if milli == 0 || font_size_px <= 0.0 {
            return 0.0;
        }
        (f64::from(milli) / 1000.0) * font_size_px
    }

    /// Apply optical kerning pairs across a line's [`ShapedCluster`] slice, adding scaled kerning
    /// into `cluster.kerning_px` (only for clusters with `style.use_kerning` enabled or when
    /// `force_all` is `true`). Returns the net total kerning delta applied in px.
    pub fn apply_to_clusters(
        &self,
        clusters: &mut [ShapedCluster],
        strength: f64,
        force_all: bool,
    ) -> f64 {
        let s = strength.clamp(0.0, 2.0);
        if s <= 0.0 || clusters.len() < 2 {
            return 0.0;
        }
        let mut total_delta = 0.0;
        for idx in 1..clusters.len() {
            let (left_slice, right_slice) = clusters.split_at_mut(idx);
            let prev = &left_slice[idx - 1];
            let curr = &mut right_slice[0];
            if prev.is_whitespace()
                || prev.is_tab()
                || prev.is_hard_break()
                || curr.is_whitespace()
                || curr.is_tab()
                || curr.is_hard_break()
            {
                continue;
            }
            if !force_all && !curr.style.use_kerning {
                continue;
            }
            let (Some(l_ch), Some(r_ch)) = (prev.text.chars().last(), curr.primary_char()) else {
                continue;
            };
            let fs = prev
                .style
                .effective_size_px
                .min(curr.style.effective_size_px);
            let delta = self.lookup_px(l_ch, r_ch, fs) * s;
            if delta.abs() > 1e-9 {
                curr.kerning_px += delta;
                total_delta += delta;
            }
        }
        total_delta
    }
}

/// Convenience helper: look up built-in optical kerning in milli-em for `(left, right)`.
#[inline]
pub fn lookup_optical_kerning_milli_em(left: char, right: char) -> i16 {
    lookup_kerning_in_slice(OPTICAL_KERNING_PAIRS, left, right).unwrap_or(0)
}

/// Convenience helper: look up built-in optical kerning in CSS px for `(left, right)` at `font_size_px`.
#[inline]
pub fn lookup_optical_kerning_px(left: char, right: char, font_size_px: f64) -> f64 {
    let milli = lookup_optical_kerning_milli_em(left, right);
    if milli == 0 || font_size_px <= 0.0 {
        return 0.0;
    }
    (f64::from(milli) / 1000.0) * font_size_px
}

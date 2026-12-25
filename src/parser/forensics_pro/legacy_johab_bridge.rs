//! Legacy HWP 1.x / 2.x / Hangul-97 KSSM (조합형 Johab) & KS C 5601 Encoding Bridge.
//!
//! Pure-Rust clean-room implementation of:
//! - Bit-level KSSM 16-bit Johab (`0x8441..=0xD3FE`, 5-5-5 bit Choseong / Jungseong /
//!   Jongseong decomposition) ↔ Unicode Modern Hangul Syllables (`U+AC00..=U+D7A3`),
//!   Compatibility Jamo (`U+3131..=U+3163`), and Old Hangul Jamo (`U+1100..=U+11FF`)
//!   ([`JohabSyllable`], [`decode_johab_code`], [`encode_johab_char`],
//!   [`encode_johab_jamo_sequence`], [`decode_kssm_johab_bytes`], [`encode_kssm_johab_bytes`]).
//! - KS C 5601-1987 Annex 3 row/column (`0xA1..=0xFE`) ↔ KSSM Johab non-Hangul interleaving
//!   (`0xD931..=0xDEFE` symbols & `0xE031..=0xF9FE` all 4,888 KS C 5601 Hanja) via
//!   [`johab_to_ksc5601_pair`], [`ksc5601_pair_to_johab`], [`decode_ksc5601_pair`], and
//!   [`encode_ksc5601_char`].
//! - Hancom HWP 1.x / 2.x / Hangul-97 special control & escape-code stream decoder
//!   ([`HancomSpecialCode`], [`LegacyToken`], [`decode_hancom_escape_stream`]).
//! - Legacy HWP 1.x (`V1.00`..`V1.53`), 2.x (`V2.00`/`V2.10`), and 3.00 / Hangul-97 signature
//!   detector, encoding likelihood scorer ([`score_kssm_johab_likelihood`]), text extractor
//!   ([`probe_legacy_hwp`], [`extract_legacy_hwp_text`]), and deterministic HWP 1.x fixture
//!   builder ([`synthesize_legacy_hwp1_fixture`]).
//!
//! 100% pure safe Rust, zero `unsafe`, WASM32-safe.

use crate::model::{Document, DocumentFormat, DocumentVersion, Paragraph, Section};
use crate::parser::hwp3::hanja_table::{
    KSC5601_HANJA_START, decode_ksc5601_hanja, encode_ksc5601_hanja,
};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use std::io::Read;

// ============================================================================
// 1. KSSM 16-bit Johab 5-5-5 Bit Tables (KS C 5601-1987 Annex 3 + Old Hangul)
// ============================================================================

/// Fill code for absent Choseong (`0b00001`).
pub const JOHAB_CHO_FILL: u8 = 1;
/// Fill code for absent Jungseong (`0b00010`).
pub const JOHAB_JUNG_FILL: u8 = 2;
/// Fill code for absent Jongseong (`0b00001`).
pub const JOHAB_JONG_FILL: u8 = 1;

/// Modern 19 Choseong (`0..19`) -> 5-bit KSSM Johab Choseong code (`2..=20`).
const MODERN_CHO_TO_JOHAB: [u8; 19] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20,
];

/// Modern 21 Jungseong (`0..21`) -> 5-bit KSSM Johab Jungseong code.
/// Skips `0, 1, 8, 9, 16, 17, 24, 25` per KS C 5601 Annex 3 so trail bytes stay valid.
const MODERN_JUNG_TO_JOHAB: [u8; 21] = [
    3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 15, 18, 19, 20, 21, 22, 23, 26, 27, 28, 29,
];

/// Modern 28 Jongseong (`0=none`, `1..=27`) -> 5-bit KSSM Johab Jongseong code.
/// Code `18` is skipped in KS C 5601 Annex 3.
const MODERN_JONG_TO_JOHAB: [u8; 28] = [
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29,
];

/// Compatibility Jamo for standalone Choseong (`0..19`).
const COMPAT_CHO: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

/// Compatibility Jamo for standalone Jungseong (`0..21`).
const COMPAT_JUNG: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];

/// Compatibility Jamo for standalone Jongseong (`1..=27`, index 0 unused).
const COMPAT_JONG: [char; 27] = [
    'ㄱ', 'ㄲ', 'ㄳ', 'ㄴ', 'ㄵ', 'ㄶ', 'ㄷ', 'ㄹ', 'ㄺ', 'ㄻ', 'ㄼ', 'ㄽ', 'ㄾ', 'ㄿ', 'ㅀ', 'ㅁ',
    'ㅂ', 'ㅄ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
];

/// Old Hangul Choseong extensions in 5-bit slots `21..=31` -> Unicode Hangul Jamo `U+1100..=U+115F`.
const OLD_CHO_TABLE: &[(u8, char)] = &[
    (21, '\u{1140}'), // ᅀ (Bansiot ㅿ)
    (22, '\u{114C}'), // ᅌ (Yesieung ㆁ)
    (23, '\u{1159}'), // ᅙ (Yeorinhieuh ㆆ)
    (24, '\u{112B}'), // ᄫ (Kapyeounpieup ㅸ)
    (25, '\u{112C}'), // ᄬ (Kapyeounssangpieup ㅹ)
    (26, '\u{111D}'), // ᄝ (Kapyeounmieum ㅱ)
    (27, '\u{112D}'), // ᄭ (Sios-kiyeok ㅺ)
    (28, '\u{112E}'), // ᄮ (Sios-nieun ㅻ)
    (29, '\u{112F}'), // ᄯ (Sios-tikeut ㅼ)
    (30, '\u{1132}'), // ᄲ (Sios-pieup ㅽ)
    (31, '\u{1136}'), // ᄶ (Sios-cieuc ㅾ)
];

/// Old Hangul Jungseong extensions in spare 5-bit slots -> Unicode Hangul Jamo `U+1160..=U+11A7`.
const OLD_JUNG_TABLE: &[(u8, char)] = &[
    (8, '\u{119E}'),  // ㆍ (Araea)
    (9, '\u{11A1}'),  // ᆡ (Araea-I ㆎ)
    (16, '\u{11A2}'), // ᆢ (Ssangaraea)
    (17, '\u{1184}'), // ᆄ (Yo-Ya ㆇ)
    (24, '\u{1185}'), // ᆅ (Yo-Yae ㆈ)
    (25, '\u{1188}'), // ᆈ (Yo-I ㆉ)
    (30, '\u{1191}'), // ᆑ (Yu-Yeo ㆊ)
    (31, '\u{1194}'), // ᆔ (Yu-I ㆌ)
];

/// Old Hangul Jongseong extensions in spare 5-bit slots (`18, 30, 31`) -> Unicode `U+11A8..=U+11FF`.
const OLD_JONG_TABLE: &[(u8, char)] = &[
    (18, '\u{11EB}'), // ᇫ (Bansiot final ㅿ)
    (30, '\u{11F0}'), // ᇰ (Yesieung final ㆁ)
    (31, '\u{11F9}'), // ᇹ (Yeorinhieuh final ㆆ)
];

/// Decomposed 5-5-5 bit KSSM 16-bit Johab Hangul syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JohabSyllable {
    /// 5-bit Choseong field (`bits 14..=10`).
    pub cho_bits: u8,
    /// 5-bit Jungseong field (`bits 9..=5`).
    pub jung_bits: u8,
    /// 5-bit Jongseong field (`bits 4..=0`).
    pub jong_bits: u8,
}

impl JohabSyllable {
    /// Unpack a 16-bit big-endian Johab word (`MSB == 1`) into 5-5-5 bit fields.
    #[inline]
    pub const fn unpack(code: u16) -> Option<Self> {
        if (code & 0x8000) == 0 {
            return None;
        }
        Some(Self {
            cho_bits: ((code >> 10) & 0x1F) as u8,
            jung_bits: ((code >> 5) & 0x1F) as u8,
            jong_bits: (code & 0x1F) as u8,
        })
    }

    /// Pack 5-5-5 bit Choseong/Jungseong/Jongseong fields into a 16-bit Johab code.
    #[inline]
    pub const fn pack(self) -> u16 {
        0x8000
            | ((self.cho_bits as u16 & 0x1F) << 10)
            | ((self.jung_bits as u16 & 0x1F) << 5)
            | (self.jong_bits as u16 & 0x1F)
    }

    /// High (lead) byte of the packed 16-bit Johab code.
    #[inline]
    pub const fn lead_byte(self) -> u8 {
        (self.pack() >> 8) as u8
    }

    /// Low (trail) byte of the packed 16-bit Johab code.
    #[inline]
    pub const fn trail_byte(self) -> u8 {
        (self.pack() & 0xFF) as u8
    }
}

/// Decoded semantic unit from a 16-bit KSSM Johab code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JohabDecodeUnit {
    /// Precomposed modern Hangul syllable (`U+AC00..=U+D7A3`).
    ModernSyllable(char),
    /// Standalone Hangul Compatibility Jamo (`U+3131..=U+3163`).
    CompatJamo(char),
    /// Old Hangul / archaic Jamo composition (`U+1100..=U+11FF`).
    OldHangulJamo(String),
    /// KS C 5601 non-Hangul symbol (`0xD931..=0xDEFE`).
    KscSymbol(char),
    /// KS C 5601 Hanja ideograph (`0xE031..=0xF9FE`, 4,888 chars).
    KscHanja(char),
}

impl JohabDecodeUnit {
    /// Append the decoded Unicode character(s) to `out`.
    pub fn push_to(&self, out: &mut String) {
        match self {
            Self::ModernSyllable(c)
            | Self::CompatJamo(c)
            | Self::KscSymbol(c)
            | Self::KscHanja(c) => out.push(*c),
            Self::OldHangulJamo(s) => out.push_str(s),
        }
    }
}

#[inline]
const fn johab_to_modern_cho(bits: u8) -> Option<u8> {
    match bits {
        2..=20 => Some(bits - 2),
        _ => None,
    }
}

#[inline]
const fn johab_to_modern_jung(bits: u8) -> Option<u8> {
    match bits {
        3..=7 => Some(bits - 3),
        10..=15 => Some(bits - 5),
        18..=23 => Some(bits - 7),
        26..=29 => Some(bits - 9),
        _ => None,
    }
}

#[inline]
const fn johab_to_modern_jong(bits: u8) -> Option<u8> {
    match bits {
        1 => Some(0),
        2..=17 => Some(bits - 1),
        19..=29 => Some(bits - 2),
        _ => None,
    }
}

fn johab_to_old_cho(bits: u8) -> Option<char> {
    OLD_CHO_TABLE
        .iter()
        .find(|&&(b, _)| b == bits)
        .map(|&(_, c)| c)
}

fn johab_to_old_jung(bits: u8) -> Option<char> {
    OLD_JUNG_TABLE
        .iter()
        .find(|&&(b, _)| b == bits)
        .map(|&(_, c)| c)
}

fn johab_to_old_jong(bits: u8) -> Option<char> {
    OLD_JONG_TABLE
        .iter()
        .find(|&&(b, _)| b == bits)
        .map(|&(_, c)| c)
}

fn jamo_char_to_johab_cho(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x1100..=0x1112).contains(&cp) {
        return Some(MODERN_CHO_TO_JOHAB[(cp - 0x1100) as usize]);
    }
    OLD_CHO_TABLE
        .iter()
        .find(|&&(_, c)| c == ch)
        .map(|&(b, _)| b)
}

fn jamo_char_to_johab_jung(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x1161..=0x1175).contains(&cp) {
        return Some(MODERN_JUNG_TO_JOHAB[(cp - 0x1161) as usize]);
    }
    OLD_JUNG_TABLE
        .iter()
        .find(|&&(_, c)| c == ch)
        .map(|&(b, _)| b)
}

fn jamo_char_to_johab_jong(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x11A8..=0x11C2).contains(&cp) {
        return Some(MODERN_JONG_TO_JOHAB[(cp - 0x11A8 + 1) as usize]);
    }
    OLD_JONG_TABLE
        .iter()
        .find(|&&(_, c)| c == ch)
        .map(|&(b, _)| b)
}

/// Validate whether a 16-bit code is a well-formed KSSM Johab Hangul (`0x8441..=0xD3FE`)
/// or KS C 5601 Johab symbol/Hanja (`0xD931..=0xDEFE`, `0xE031..=0xF9FE`) codepoint.
pub fn is_valid_kssm_johab_code(code: u16) -> bool {
    let lead = (code >> 8) as u8;
    let trail = (code & 0xFF) as u8;

    // Standard KSSM Hangul range: lead 0x84..=0xD3, trail 0x41..=0x7E or 0x81..=0xFE
    if (0x84..=0xD3).contains(&lead)
        && ((0x41..=0x7E).contains(&trail) || (0x81..=0xFE).contains(&trail))
        && let Some(syl) = JohabSyllable::unpack(code)
    {
        let cho_ok = syl.cho_bits == JOHAB_CHO_FILL || johab_to_modern_cho(syl.cho_bits).is_some();
        let jung_ok = syl.jung_bits == JOHAB_JUNG_FILL
            || johab_to_modern_jung(syl.jung_bits).is_some()
            || johab_to_old_jung(syl.jung_bits).is_some();
        let jong_ok = syl.jong_bits == JOHAB_JONG_FILL
            || johab_to_modern_jong(syl.jong_bits).is_some()
            || johab_to_old_jong(syl.jong_bits).is_some();
        return cho_ok && jung_ok && jong_ok;
    }

    // KS C 5601 non-Hangul range in Johab: symbols (0xD9..=0xDE) & Hanja (0xE0..=0xF9)
    ((0xD9..=0xDE).contains(&lead) || (0xE0..=0xF9).contains(&lead))
        && ((0x31..=0x7E).contains(&trail) || (0x91..=0xFE).contains(&trail))
}

/// Decode a single 16-bit KSSM Johab code (modern Hangul, Compatibility Jamo, Old Hangul Jamo,
/// KS C 5601 symbols, or KS C 5601 Hanja) into a [`JohabDecodeUnit`].
pub fn decode_johab_code(code: u16) -> Option<JohabDecodeUnit> {
    let lead = (code >> 8) as u8;
    let trail = (code & 0xFF) as u8;

    // 1. KS C 5601 non-Hangul (Symbols 0xD9..=0xDE, Hanja 0xE0..=0xF9)
    if ((0xD9..=0xDE).contains(&lead) || (0xE0..=0xF9).contains(&lead))
        && ((0x31..=0x7E).contains(&trail) || (0x91..=0xFE).contains(&trail))
        && let Some((row, col)) = johab_to_ksc5601_pair(code)
    {
        if (0xCA..=0xFD).contains(&row) {
            return decode_ksc5601_pair(row, col).map(JohabDecodeUnit::KscHanja);
        }
        return decode_ksc5601_pair(row, col).map(JohabDecodeUnit::KscSymbol);
    }

    // 2. 5-5-5 bit Johab Hangul (Modern + Compatibility Jamo + Old Hangul Jamo)
    let syl = JohabSyllable::unpack(code)?;

    let m_cho = johab_to_modern_cho(syl.cho_bits);
    let m_jung = johab_to_modern_jung(syl.jung_bits);
    let m_jong = johab_to_modern_jong(syl.jong_bits);

    // 2a. Precomposed Modern Hangul syllable (U+AC00..=U+D7A3)
    if let (Some(c), Some(v), Some(t)) = (m_cho, m_jung, m_jong) {
        let scalar = 0xAC00 + u32::from(c) * 588 + u32::from(v) * 28 + u32::from(t);
        return char::from_u32(scalar).map(JohabDecodeUnit::ModernSyllable);
    }

    // 2b. Standalone Compatibility Jamo (Choseong only, Jungseong only, or Jongseong only)
    if let Some(c) = m_cho
        && syl.jung_bits == JOHAB_JUNG_FILL
        && syl.jong_bits == JOHAB_JONG_FILL
    {
        return Some(JohabDecodeUnit::CompatJamo(COMPAT_CHO[usize::from(c)]));
    }
    if syl.cho_bits == JOHAB_CHO_FILL
        && let Some(v) = m_jung
        && syl.jong_bits == JOHAB_JONG_FILL
    {
        return Some(JohabDecodeUnit::CompatJamo(COMPAT_JUNG[usize::from(v)]));
    }
    if syl.cho_bits == JOHAB_CHO_FILL
        && syl.jung_bits == JOHAB_JUNG_FILL
        && let Some(t) = m_jong
        && t > 0
    {
        return Some(JohabDecodeUnit::CompatJamo(COMPAT_JONG[usize::from(t - 1)]));
    }

    // 2c. Old Hangul Jamo sequence (U+1100..=U+11FF)
    let cho_jamo = if let Some(c) = m_cho {
        char::from_u32(0x1100 + u32::from(c))
    } else if syl.cho_bits == JOHAB_CHO_FILL {
        None
    } else {
        johab_to_old_cho(syl.cho_bits)
    };

    let jung_jamo = if let Some(v) = m_jung {
        char::from_u32(0x1161 + u32::from(v))
    } else if syl.jung_bits == JOHAB_JUNG_FILL {
        None
    } else {
        johab_to_old_jung(syl.jung_bits)
    };

    let jong_jamo = if let Some(t) = m_jong {
        if t == 0 {
            None
        } else {
            char::from_u32(0x11A8 + u32::from(t - 1))
        }
    } else {
        johab_to_old_jong(syl.jong_bits)
    };

    // Ensure non-fill fields were recognized
    if (syl.cho_bits != JOHAB_CHO_FILL && cho_jamo.is_none())
        || (syl.jung_bits != JOHAB_JUNG_FILL && jung_jamo.is_none())
        || (syl.jong_bits != JOHAB_JONG_FILL && jong_jamo.is_none())
    {
        return None;
    }

    let mut out = String::new();
    if let Some(ch) = cho_jamo {
        out.push(ch);
    }
    if let Some(ch) = jung_jamo {
        out.push(ch);
    }
    if let Some(ch) = jong_jamo {
        out.push(ch);
    }
    if out.is_empty() {
        None
    } else {
        Some(JohabDecodeUnit::OldHangulJamo(out))
    }
}

/// Encode a single Unicode `char` (modern Hangul syllable, Compatibility Jamo,
/// standalone Old Hangul Jamo, KS C 5601 symbol, or KS C 5601 Hanja) into a 16-bit KSSM Johab code.
pub fn encode_johab_char(ch: char) -> Option<u16> {
    let cp = ch as u32;

    // 1. Modern Hangul syllable (U+AC00..=U+D7A3) -> exact 5-5-5 bit Johab
    if (0xAC00..=0xD7A3).contains(&cp) {
        let s = cp - 0xAC00;
        let cho = (s / 588) as usize;
        let jung = ((s % 588) / 28) as usize;
        let jong = (s % 28) as usize;
        return Some(
            JohabSyllable {
                cho_bits: MODERN_CHO_TO_JOHAB[cho],
                jung_bits: MODERN_JUNG_TO_JOHAB[jung],
                jong_bits: MODERN_JONG_TO_JOHAB[jong],
            }
            .pack(),
        );
    }

    // 2. Standalone Compatibility Jamo (`ㄱ..ㅎ`, `ㅏ..ㅣ`)
    if let Some(idx) = COMPAT_CHO.iter().position(|&c| c == ch) {
        return Some(
            JohabSyllable {
                cho_bits: MODERN_CHO_TO_JOHAB[idx],
                jung_bits: JOHAB_JUNG_FILL,
                jong_bits: JOHAB_JONG_FILL,
            }
            .pack(),
        );
    }
    if let Some(idx) = COMPAT_JUNG.iter().position(|&c| c == ch) {
        return Some(
            JohabSyllable {
                cho_bits: JOHAB_CHO_FILL,
                jung_bits: MODERN_JUNG_TO_JOHAB[idx],
                jong_bits: JOHAB_JONG_FILL,
            }
            .pack(),
        );
    }

    // 3. Standalone Old Hangul Jamo
    if let Some(cb) = jamo_char_to_johab_cho(ch) {
        return Some(
            JohabSyllable {
                cho_bits: cb,
                jung_bits: JOHAB_JUNG_FILL,
                jong_bits: JOHAB_JONG_FILL,
            }
            .pack(),
        );
    }
    if let Some(vb) = jamo_char_to_johab_jung(ch) {
        return Some(
            JohabSyllable {
                cho_bits: JOHAB_CHO_FILL,
                jung_bits: vb,
                jong_bits: JOHAB_JONG_FILL,
            }
            .pack(),
        );
    }
    if let Some(tb) = jamo_char_to_johab_jong(ch) {
        return Some(
            JohabSyllable {
                cho_bits: JOHAB_CHO_FILL,
                jung_bits: JOHAB_JUNG_FILL,
                jong_bits: tb,
            }
            .pack(),
        );
    }

    // 4. KS C 5601 Symbol or Hanja
    if let Some((row, col)) = encode_ksc5601_char(ch) {
        return ksc5601_pair_to_johab(row, col);
    }

    None
}

/// Encode an Old Hangul Jamo sequence (`L + V [+ T]` from `U+1100..=U+11FF`) into one 16-bit Johab code.
pub fn encode_johab_jamo_sequence(
    cho: Option<char>,
    jung: Option<char>,
    jong: Option<char>,
) -> Option<u16> {
    let cho_bits = match cho {
        Some(c) => jamo_char_to_johab_cho(c)?,
        None => JOHAB_CHO_FILL,
    };
    let jung_bits = match jung {
        Some(v) => jamo_char_to_johab_jung(v)?,
        None => JOHAB_JUNG_FILL,
    };
    let jong_bits = match jong {
        Some(t) => jamo_char_to_johab_jong(t)?,
        None => JOHAB_JONG_FILL,
    };
    if cho_bits == JOHAB_CHO_FILL && jung_bits == JOHAB_JUNG_FILL && jong_bits == JOHAB_JONG_FILL {
        return None;
    }
    Some(
        JohabSyllable {
            cho_bits,
            jung_bits,
            jong_bits,
        }
        .pack(),
    )
}

// ============================================================================
// 2. KS C 5601-1987 Row/Column ↔ KSSM Johab Symbol & Hanja Bridge
// ============================================================================

/// Convert a KSSM Johab non-Hangul 16-bit code (`0xD931..=0xDEFE` or `0xE031..=0xF9FE`)
/// into its KS C 5601 `(row, col)` byte pair (`0xA1..=0xFE`, `0xA1..=0xFE`).
pub fn johab_to_ksc5601_pair(code: u16) -> Option<(u8, u8)> {
    let lead = (code >> 8) as u8;
    let trail = (code & 0xFF) as u8;

    let base_row = if (0xD9..=0xDE).contains(&lead) {
        0xA1u8 + (lead - 0xD9) * 2
    } else if (0xE0..=0xF9).contains(&lead) {
        0xCAu8 + (lead - 0xE0) * 2
    } else {
        return None;
    };

    if (0x31..=0x7E).contains(&trail) {
        Some((base_row, 0xA1 + (trail - 0x31)))
    } else if (0x91..=0xA0).contains(&trail) {
        Some((base_row, 0xEF + (trail - 0x91)))
    } else if (0xA1..=0xFE).contains(&trail) {
        Some((base_row + 1, trail))
    } else {
        None
    }
}

/// Convert a KS C 5601 non-Hangul `(row, col)` pair (`row ∈ 0xA1..=0xAC` or `0xCA..=0xFD`,
/// `col ∈ 0xA1..=0xFE`) into its 16-bit KSSM Johab code.
pub fn ksc5601_pair_to_johab(row: u8, col: u8) -> Option<u16> {
    if !(0xA1..=0xFE).contains(&col) {
        return None;
    }
    let (lead, is_odd) = if (0xA1..=0xAC).contains(&row) {
        let r = row - 0xA1;
        (0xD9 + (r / 2), !r.is_multiple_of(2))
    } else if (0xCA..=0xFD).contains(&row) {
        let r = row - 0xCA;
        (0xE0 + (r / 2), !r.is_multiple_of(2))
    } else {
        return None;
    };

    let trail = if !is_odd {
        if col <= 0xEE {
            0x31 + (col - 0xA1)
        } else {
            0x91 + (col - 0xEF)
        }
    } else {
        col
    };

    Some(u16::from_be_bytes([lead, trail]))
}

/// KS C 5601 Row `0xA1` punctuation & math symbols (`0xA1A1..=0xA1FE`, first 64 core glyphs).
const KSC_ROW_A1: &[(u8, char)] = &[
    (0xA1, '\u{3000}'),
    (0xA2, '、'),
    (0xA3, '。'),
    (0xA4, '·'),
    (0xA5, '‥'),
    (0xA6, '…'),
    (0xA7, '¨'),
    (0xA8, '〃'),
    (0xAA, '―'),
    (0xAB, '‖'),
    (0xAC, '＼'),
    (0xAD, '∼'),
    (0xAE, '‘'),
    (0xAF, '’'),
    (0xB0, '“'),
    (0xB1, '”'),
    (0xB2, '〔'),
    (0xB3, '〕'),
    (0xB4, '〈'),
    (0xB5, '〉'),
    (0xB6, '《'),
    (0xB7, '》'),
    (0xB8, '「'),
    (0xB9, '」'),
    (0xBA, '『'),
    (0xBB, '』'),
    (0xBC, '【'),
    (0xBD, '】'),
    (0xBE, '±'),
    (0xBF, '×'),
    (0xC0, '÷'),
    (0xC1, '≠'),
    (0xC2, '≤'),
    (0xC3, '≥'),
    (0xC4, '∞'),
    (0xC5, '∴'),
    (0xC6, '°'),
    (0xC7, '′'),
    (0xC8, '″'),
    (0xC9, '℃'),
    (0xCC, '¢'),
    (0xCD, '£'),
    (0xCE, '¥'),
    (0xCF, '♂'),
    (0xD0, '♀'),
    (0xD9, '※'),
    (0xDA, '☆'),
    (0xDB, '★'),
    (0xDC, '○'),
    (0xDD, '●'),
    (0xDE, '◎'),
    (0xDF, '◇'),
    (0xE0, '◆'),
    (0xE1, '□'),
    (0xE2, '■'),
    (0xE3, '△'),
    (0xE4, '▲'),
    (0xE5, '▽'),
    (0xE6, '▼'),
    (0xE7, '→'),
    (0xE8, '←'),
    (0xE9, '↑'),
    (0xEA, '↓'),
    (0xEB, '↔'),
];

/// KS C 5601 Row `0xA6` box-drawing characters (`0xA6A1..=0xA6E4`).
const KSC_ROW_A6_BOX: [char; 68] = [
    '─', '│', '┌', '┐', '┘', '└', '├', '┬', '┤', '┴', '┼', '━', '┃', '┏', '┓', '┛', '┗', '┣', '┳',
    '┫', '┻', '╋', '┠', '┯', '┨', '┷', '┿', '┝', '┰', '┥', '┸', '╂', '┒', '┑', '┚', '┙', '┖', '┕',
    '┎', '┍', '┞', '┟', '┡', '┢', '┦', '┧', '┩', '┪', '┭', '┮', '┱', '┲', '┵', '┶', '┹', '┺', '┽',
    '┾', '╀', '╁', '╃', '╄', '╅', '╆', '╇', '╈', '╉', '╊',
];

/// Decode a KS C 5601 `(row, col)` non-Hangul byte pair into Unicode `char`
/// (covering symbols, fullwidth ASCII, Hiragana/Katakana, box drawing, and all 4,888 Hanja).
pub fn decode_ksc5601_pair(row: u8, col: u8) -> Option<char> {
    if !(0xA1..=0xFE).contains(&col) {
        return None;
    }
    let idx = usize::from(col - 0xA1);
    match row {
        // Hanja rows 0xCA..=0xFD (4,888 characters via crate's KS C 5601 Hanja table)
        0xCA..=0xFD => {
            let flat = usize::from(row - 0xCA) * 94 + idx;
            let hnchar = KSC5601_HANJA_START.checked_add(u16::try_from(flat).ok()?)?;
            decode_ksc5601_hanja(hnchar)
        }
        // Row 0xA1: punctuation & geometric symbols
        0xA1 => KSC_ROW_A1
            .iter()
            .find(|&&(c, _)| c == col)
            .map(|&(_, ch)| ch),
        // Row 0xA3: fullwidth ASCII `！..～` (`U+FF01..=U+FF5E`)
        0xA3 if idx < 94 => char::from_u32(0xFF01 + idx as u32),
        // Row 0xA4: Compatibility Hangul Jamo (`U+3131..=U+3163`)
        0xA4 if idx < 51 => char::from_u32(0x3131 + idx as u32),
        // Row 0xA6: Box drawing
        0xA6 => KSC_ROW_A6_BOX.get(idx).copied(),
        // Row 0xAA: Hiragana (`U+3041..=U+3093`)
        0xAA if idx < 83 => char::from_u32(0x3041 + idx as u32),
        // Row 0xAB: Katakana (`U+30A1..=U+30F6`)
        0xAB if idx < 86 => char::from_u32(0x30A1 + idx as u32),
        _ => None,
    }
}

/// Encode a Unicode non-Hangul `char` (Hanja or KS C 5601 symbol) to its KS C 5601 `(row, col)`.
pub fn encode_ksc5601_char(ch: char) -> Option<(u8, u8)> {
    // 1. All 4,888 KS C 5601 Hanja
    if let Some(hnchar) = encode_ksc5601_hanja(ch) {
        let flat = usize::from(hnchar - KSC5601_HANJA_START);
        let row = 0xCAu8 + (flat / 94) as u8;
        let col = 0xA1u8 + (flat % 94) as u8;
        return Some((row, col));
    }
    // 2. Row 0xA1 symbols
    if let Some(&(col, _)) = KSC_ROW_A1.iter().find(|&&(_, c)| c == ch) {
        return Some((0xA1, col));
    }
    let cp = ch as u32;
    // 3. Fullwidth ASCII
    if (0xFF01..=0xFF5E).contains(&cp) {
        return Some((0xA3, 0xA1 + (cp - 0xFF01) as u8));
    }
    // 4. Box drawing
    if let Some(idx) = KSC_ROW_A6_BOX.iter().position(|&c| c == ch) {
        return Some((0xA6, 0xA1 + idx as u8));
    }
    // 5. Hiragana / Katakana
    if (0x3041..=0x3093).contains(&cp) {
        return Some((0xAA, 0xA1 + (cp - 0x3041) as u8));
    }
    if (0x30A1..=0x30F6).contains(&cp) {
        return Some((0xAB, 0xA1 + (cp - 0x30A1) as u8));
    }
    None
}

// ============================================================================
// 3. Streaming Mixed-Byte KSSM Johab Byte Codec
// ============================================================================

/// Decode a mixed 8-bit ASCII (`< 0x80`) + 16-bit big-endian KSSM Johab (`>= 0x80`) byte stream
/// into Unicode UTF-8, preserving tabs/newlines and cleanly handling Old Hangul & Hanja.
pub fn decode_kssm_johab_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            match b0 {
                0x00 => {}
                0x0D => {
                    out.push('\n');
                    if i + 1 < bytes.len() && bytes[i + 1] == 0x0A {
                        i += 1;
                    }
                }
                0x09 | 0x0A | 0x20..=0x7E => out.push(b0 as char),
                _ => {}
            }
            i += 1;
        } else if i + 1 < bytes.len() {
            let code = u16::from_be_bytes([b0, bytes[i + 1]]);
            if let Some(unit) = decode_johab_code(code) {
                unit.push_to(&mut out);
                i += 2;
            } else {
                out.push('\u{FFFD}');
                i += 2;
            }
        } else {
            out.push('\u{FFFD}');
            break;
        }
    }
    out
}

/// Encode a Unicode UTF-8 string into mixed 8-bit ASCII + 16-bit big-endian KSSM Johab bytes,
/// automatically combining Old Hangul Jamo runs (`L + V [+ T]`) into single 16-bit Johab words.
pub fn encode_kssm_johab_bytes(text: &str) -> Vec<u8> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        let cp = ch as u32;
        if cp < 0x80 {
            out.push(cp as u8);
            i += 1;
            continue;
        }

        // Check for Old Hangul Jamo cluster (L + V [+ T])
        if jamo_char_to_johab_cho(ch).is_some() {
            let mut jung = None;
            let mut jong = None;
            let mut step = 1usize;
            if i + step < chars.len() && jamo_char_to_johab_jung(chars[i + step]).is_some() {
                jung = Some(chars[i + step]);
                step += 1;
                if i + step < chars.len() && jamo_char_to_johab_jong(chars[i + step]).is_some() {
                    jong = Some(chars[i + step]);
                    step += 1;
                }
            }
            if let Some(code) = encode_johab_jamo_sequence(Some(ch), jung, jong) {
                out.extend_from_slice(&code.to_be_bytes());
                i += step;
                continue;
            }
        }

        if let Some(code) = encode_johab_char(ch) {
            out.extend_from_slice(&code.to_be_bytes());
        } else {
            out.push(b'?');
        }
        i += 1;
    }

    out
}

// ============================================================================
// 4. Hancom Special-Char & Hanja Escape-Code Stream Decoder
// ============================================================================

/// Legacy HWP 1.x / 2.x / Hangul-97 special inline control code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HancomSpecialCode {
    FieldCode,
    DateCode,
    Tab,
    TableOrBox,
    Picture,
    LineOrShape,
    ParagraphBreak,
    FootnoteOrEndnote,
    HeaderOrFooter,
    PageBreak,
    AutoNumber,
    Bookmark,
    ComposeChar,
    Hyphen,
    NonBreakingSpace,
    HanjaShiftIn,
    HanjaShiftOut,
    AttributeEscape(u8),
    Unknown(u8),
}

/// Structured token emitted by [`decode_hancom_escape_stream`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LegacyToken {
    Text(String),
    Hanja(char),
    SpecialSymbol(char),
    Control(HancomSpecialCode),
    FormatAttribute { code: u8, description: String },
    ParagraphBreak,
    PageBreak,
}

/// Decode a legacy HWP 1.x / DOS KSSM text stream containing inline control codes
/// (`0x01..=0x1F`), `0x1B` ESC attribute sequences, and `0x0E`/`0x0F` Hanja shift markers.
pub fn decode_hancom_escape_stream(raw: &[u8]) -> Vec<LegacyToken> {
    let mut tokens = Vec::new();
    let mut text_buf = String::new();
    let mut i = 0usize;

    let flush_text = |buf: &mut String, toks: &mut Vec<LegacyToken>| {
        if !buf.is_empty() {
            toks.push(LegacyToken::Text(std::mem::take(buf)));
        }
    };

    while i < raw.len() {
        let b = raw[i];
        match b {
            0x00 => {
                i += 1;
            }
            // Paragraph break (CR / CRLF / LF)
            0x0D => {
                flush_text(&mut text_buf, &mut tokens);
                tokens.push(LegacyToken::ParagraphBreak);
                if i + 1 < raw.len() && raw[i + 1] == 0x0A {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            0x0A => {
                flush_text(&mut text_buf, &mut tokens);
                tokens.push(LegacyToken::ParagraphBreak);
                i += 1;
            }
            // Tab
            0x09 => {
                text_buf.push('\t');
                i += 1;
            }
            // Form feed / Page break
            0x0C => {
                flush_text(&mut text_buf, &mut tokens);
                tokens.push(LegacyToken::PageBreak);
                i += 1;
            }
            // Legacy Hancom ESC attribute sequence (`0x1B <attr_byte>`)
            0x1B => {
                flush_text(&mut text_buf, &mut tokens);
                let attr = raw.get(i + 1).copied().unwrap_or(0);
                let desc = match attr {
                    b'B' | 0x01 => "BoldToggle",
                    b'U' | 0x02 => "UnderlineToggle",
                    b'I' | 0x03 => "ItalicToggle",
                    b'E' | 0x04 => "DoubleWidthEnlarge",
                    b'H' | 0x05 => "HanjaDisplayMode",
                    b'N' | 0x00 => "NormalReset",
                    _ => "LegacyFormatAttribute",
                };
                tokens.push(LegacyToken::FormatAttribute {
                    code: attr,
                    description: desc.to_string(),
                });
                i += if i + 1 < raw.len() { 2 } else { 1 };
            }
            // Shift-Out (0x0E) / Shift-In (0x0F): legacy Hanja/special-char shift escape
            0x0E => {
                flush_text(&mut text_buf, &mut tokens);
                tokens.push(LegacyToken::Control(HancomSpecialCode::HanjaShiftIn));
                i += 1;
            }
            0x0F => {
                flush_text(&mut text_buf, &mut tokens);
                tokens.push(LegacyToken::Control(HancomSpecialCode::HanjaShiftOut));
                i += 1;
            }
            // Legacy HWP 1.x / 2.x special punctuation codes
            0x1E => {
                text_buf.push('-');
                i += 1;
            }
            0x1F => {
                text_buf.push('\u{00A0}');
                i += 1;
            }
            // Other control codes (`0x01..=0x1D`)
            0x01..=0x1D => {
                flush_text(&mut text_buf, &mut tokens);
                let ctrl = match b {
                    0x05 => HancomSpecialCode::FieldCode,
                    0x06 => HancomSpecialCode::Bookmark,
                    0x07 => HancomSpecialCode::DateCode,
                    0x08 => HancomSpecialCode::AutoNumber,
                    0x0B => HancomSpecialCode::TableOrBox,
                    0x10 => HancomSpecialCode::HeaderOrFooter,
                    0x11 => HancomSpecialCode::FootnoteOrEndnote,
                    0x15 => HancomSpecialCode::ComposeChar,
                    0x16 => HancomSpecialCode::Picture,
                    0x17 => HancomSpecialCode::LineOrShape,
                    other => HancomSpecialCode::Unknown(other),
                };
                tokens.push(LegacyToken::Control(ctrl));
                i += 1;
            }
            // Printable ASCII
            0x20..=0x7E => {
                text_buf.push(b as char);
                i += 1;
            }
            0x7F => {
                i += 1;
            }
            // 2-byte big-endian KSSM Johab / KS C 5601
            0x80..=0xFF => {
                if i + 1 < raw.len() {
                    let code = u16::from_be_bytes([b, raw[i + 1]]);
                    match decode_johab_code(code) {
                        Some(JohabDecodeUnit::KscHanja(c)) => {
                            flush_text(&mut text_buf, &mut tokens);
                            tokens.push(LegacyToken::Hanja(c));
                        }
                        Some(JohabDecodeUnit::KscSymbol(c)) => {
                            flush_text(&mut text_buf, &mut tokens);
                            tokens.push(LegacyToken::SpecialSymbol(c));
                        }
                        Some(other) => other.push_to(&mut text_buf),
                        None => text_buf.push('\u{FFFD}'),
                    }
                    i += 2;
                } else {
                    break;
                }
            }
        }
    }

    flush_text(&mut text_buf, &mut tokens);
    tokens
}

// ============================================================================
// 5. Legacy HWP 1.x / 2.x / Hangul-97 Signature & Text-Stream Extractor
// ============================================================================

/// Recognized pre-HWP-5.0 legacy Hancom document version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LegacyHwpVersion {
    Hwp10Dos,
    Hwp12Dos,
    Hwp15(u8),
    Hwp20,
    Hwp21,
    Hwp30Hangul97,
}

impl LegacyHwpVersion {
    pub const fn to_document_version(self) -> DocumentVersion {
        match self {
            Self::Hwp10Dos => DocumentVersion {
                major: 1,
                minor: 0,
                build: 0,
                revision: 0,
            },
            Self::Hwp12Dos => DocumentVersion {
                major: 1,
                minor: 2,
                build: 0,
                revision: 0,
            },
            Self::Hwp15(p) => DocumentVersion {
                major: 1,
                minor: 5,
                build: p,
                revision: 0,
            },
            Self::Hwp20 => DocumentVersion {
                major: 2,
                minor: 0,
                build: 0,
                revision: 0,
            },
            Self::Hwp21 => DocumentVersion {
                major: 2,
                minor: 1,
                build: 0,
                revision: 0,
            },
            Self::Hwp30Hangul97 => DocumentVersion {
                major: 3,
                minor: 0,
                build: 0,
                revision: 0,
            },
        }
    }
}

/// Statistical likelihood scores comparing KSSM Johab vs UTF-8 vs EUC-KR/CP949 on raw bytes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EncodingLikelihood {
    pub johab_score: f64,
    pub utf8_score: f64,
    pub euckr_score: f64,
    pub valid_johab_pairs: usize,
    pub invalid_high_pairs: usize,
    pub ascii_bytes: usize,
    pub probable_encoding: String,
}

/// Score how likely `bytes` is encoded in KSSM 16-bit Johab vs UTF-8 vs EUC-KR/CP949.
pub fn score_kssm_johab_likelihood(bytes: &[u8]) -> EncodingLikelihood {
    if bytes.is_empty() {
        return EncodingLikelihood {
            probable_encoding: "empty".to_string(),
            ..EncodingLikelihood::default()
        };
    }

    let utf8_score = if std::str::from_utf8(bytes).is_ok() {
        // Pure valid UTF-8 with multibyte Hangul strongly favors UTF-8 over Johab
        let has_utf8_hangul = std::str::from_utf8(bytes)
            .map(|s| s.chars().any(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c)))
            .unwrap_or(false);
        if has_utf8_hangul { 0.98 } else { 0.60 }
    } else {
        0.0
    };

    let mut valid_johab = 0usize;
    let mut invalid_johab = 0usize;
    let mut valid_euckr = 0usize;
    let mut invalid_euckr = 0usize;
    let mut ascii_bytes = 0usize;

    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            if b0.is_ascii_graphic() || b0.is_ascii_whitespace() {
                ascii_bytes += 1;
            }
            i += 1;
        } else if i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            let code = u16::from_be_bytes([b0, b1]);
            if is_valid_kssm_johab_code(code) {
                valid_johab += 1;
            } else {
                invalid_johab += 1;
            }
            // EUC-KR Wansung Hangul is 0xB0..=0xC8 / 0xA1..=0xFE
            if (0xA1..=0xFE).contains(&b0) && (0xA1..=0xFE).contains(&b1) {
                valid_euckr += 1;
            } else {
                invalid_euckr += 1;
            }
            i += 2;
        } else {
            invalid_johab += 1;
            invalid_euckr += 1;
            break;
        }
    }

    let total_pairs = valid_johab + invalid_johab;
    let johab_score = if total_pairs == 0 {
        0.0
    } else {
        let ratio = (valid_johab as f64) / (total_pairs as f64);
        // Bonus when trail bytes fall in Johab-exclusive range 0x41..=0x7E (impossible in EUC-KR!)
        let mut johab_exclusive = 0usize;
        let mut j = 0usize;
        while j + 1 < bytes.len() {
            if bytes[j] >= 0x80 {
                if (0x84..=0xD3).contains(&bytes[j]) && (0x41..=0x7E).contains(&bytes[j + 1]) {
                    johab_exclusive += 1;
                }
                j += 2;
            } else {
                j += 1;
            }
        }
        let bonus = if johab_exclusive > 0 { 0.15 } else { 0.0 };
        (ratio * 0.85 + bonus).min(1.0)
    };

    let euckr_total = valid_euckr + invalid_euckr;
    let euckr_score = if euckr_total == 0 {
        0.0
    } else {
        (valid_euckr as f64) / (euckr_total as f64) * 0.85
    };

    let probable_encoding = if utf8_score > johab_score && utf8_score > euckr_score {
        "UTF-8".to_string()
    } else if johab_score >= euckr_score && johab_score >= 0.50 {
        "KSSM-Johab".to_string()
    } else if euckr_score >= 0.50 {
        "EUC-KR/CP949".to_string()
    } else if ascii_bytes == bytes.len() {
        "ASCII".to_string()
    } else {
        "UnknownBinary".to_string()
    };

    EncodingLikelihood {
        johab_score,
        utf8_score,
        euckr_score,
        valid_johab_pairs: valid_johab,
        invalid_high_pairs: invalid_johab,
        ascii_bytes,
        probable_encoding,
    }
}

/// Parsed header fields from a legacy HWP 1.x / 2.x / 3.00 file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyHwpHeader {
    pub version: LegacyHwpVersion,
    pub signature_len: usize,
    pub compressed: bool,
    pub encrypted: bool,
    pub body_offset: usize,
}

/// Lightweight probe report returned by [`probe_legacy_hwp`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LegacyProbeReport {
    pub detected_version: Option<LegacyHwpVersion>,
    pub header: Option<LegacyHwpHeader>,
    pub johab_likelihood: EncodingLikelihood,
    pub preview_text: String,
    pub hanja_count: usize,
    pub old_hangul_count: usize,
}

/// Full text & token extraction result returned by [`extract_legacy_hwp_text`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegacyExtractionResult {
    pub version: Option<LegacyHwpVersion>,
    pub paragraphs: Vec<String>,
    pub tokens: Vec<LegacyToken>,
    pub hanja_count: usize,
    pub old_hangul_count: usize,
    pub control_code_count: usize,
    pub decompressed_body_bytes: usize,
}

impl LegacyExtractionResult {
    /// Convert extracted legacy paragraphs into a canonical [`Document`].
    pub fn to_document(&self) -> Document {
        let mut doc = Document::new_blank();
        doc.format = DocumentFormat::Hwp3;
        if let Some(ver) = self.version {
            doc.version = ver.to_document_version();
        }
        let mut sec = Section::new(0);
        for p in &self.paragraphs {
            if !p.trim().is_empty() {
                sec.paragraphs.push(Paragraph::from_text(p.clone()));
            }
        }
        if sec.paragraphs.is_empty() {
            sec.paragraphs.push(Paragraph::default());
        }
        doc.sections = vec![sec];
        doc
    }
}

/// Detect legacy HWP 1.x / 2.x / 3.00 signature and header layout.
fn parse_legacy_hwp_header(data: &[u8]) -> Option<LegacyHwpHeader> {
    if data.len() < 17 {
        return None;
    }

    // Standard 30-byte HWP V1.5x / V2.00 / V2.10 / V3.00 signatures
    if data.len() >= 30 && &data[..19] == b"HWP Document File V" {
        let version = match &data[19..23] {
            b"3.00" => Some(LegacyHwpVersion::Hwp30Hangul97),
            b"2.10" => Some(LegacyHwpVersion::Hwp21),
            b"2.00" => Some(LegacyHwpVersion::Hwp20),
            [b'1', b'.', b'5', p] if p.is_ascii_digit() => Some(LegacyHwpVersion::Hwp15(p - b'0')),
            b"1.20" => Some(LegacyHwpVersion::Hwp12Dos),
            b"1.00" | b"1.10" => Some(LegacyHwpVersion::Hwp10Dos),
            _ => None,
        }?;

        // Check standard 128-byte Document Information header at offset 30..158 when present
        let (encrypted, compressed, body_offset) = if data.len() >= 158 {
            let enc = u16::from_le_bytes([data[30 + 96], data[30 + 97]]) != 0;
            let comp = data[30 + 124] != 0;
            // HWP 1.5x/2.x/3.00 standard header = 30B sig + 128B doc_info (+ optional 1008B summary)
            let off = if data.len() > 30 + 128 + 1008
                && matches!(
                    version,
                    LegacyHwpVersion::Hwp20
                        | LegacyHwpVersion::Hwp21
                        | LegacyHwpVersion::Hwp30Hangul97
                ) {
                30 + 128 + 1008
            } else {
                30 + 128
            };
            (enc, comp, off)
        } else {
            (false, false, 30)
        };

        return Some(LegacyHwpHeader {
            version,
            signature_len: 30,
            compressed,
            encrypted,
            body_offset,
        });
    }

    // Early DOS HWP 1.0 / 1.2 short signature (`"HWP Document File"` + optional control terminator)
    if &data[..17] == b"HWP Document File" {
        let sig_len = data[17..data.len().min(32)]
            .iter()
            .position(|&b| b == 0x1A)
            .map(|p| 17 + p + 1)
            .unwrap_or(17);
        return Some(LegacyHwpHeader {
            version: LegacyHwpVersion::Hwp10Dos,
            signature_len: sig_len,
            compressed: false,
            encrypted: false,
            body_offset: sig_len,
        });
    }

    None
}

/// Probe arbitrary bytes for legacy HWP 1.x / 2.x / 3.00 signatures and KSSM Johab text.
pub fn probe_legacy_hwp(data: &[u8]) -> LegacyProbeReport {
    let header = parse_legacy_hwp_header(data);
    let body_slice = match &header {
        Some(h) if h.body_offset < data.len() => &data[h.body_offset..],
        _ => data,
    };

    let johab_likelihood = score_kssm_johab_likelihood(&body_slice[..body_slice.len().min(4096)]);
    let extracted = extract_legacy_hwp_text(data);
    let preview_text: String = extracted.paragraphs.join("\n").chars().take(240).collect();

    LegacyProbeReport {
        detected_version: header.as_ref().map(|h| h.version),
        header,
        johab_likelihood,
        preview_text,
        hanja_count: extracted.hanja_count,
        old_hangul_count: extracted.old_hangul_count,
    }
}

/// Extract Unicode paragraphs, Hanja, Old Hangul, and structured escape tokens from a
/// legacy HWP 1.x / 2.x / Hangul-97 file or raw KSSM Johab stream.
pub fn extract_legacy_hwp_text(data: &[u8]) -> LegacyExtractionResult {
    let header = parse_legacy_hwp_header(data);
    let (version, raw_body) = match &header {
        Some(h) => {
            let slice = data.get(h.body_offset..).unwrap_or(&[]);
            if h.compressed && !h.encrypted && !slice.is_empty() {
                let mut dec = DeflateDecoder::new(slice);
                let mut inflated = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = dec.read(&mut buf) {
                    if n == 0 || inflated.len() + n > 16 * 1024 * 1024 {
                        break;
                    }
                    inflated.extend_from_slice(&buf[..n]);
                }
                if !inflated.is_empty() {
                    (Some(h.version), inflated)
                } else {
                    (Some(h.version), slice.to_vec())
                }
            } else {
                (Some(h.version), slice.to_vec())
            }
        }
        None => (None, data.to_vec()),
    };

    let decompressed_body_bytes = raw_body.len();
    let tokens = decode_hancom_escape_stream(&raw_body);

    let mut paragraphs = Vec::new();
    let mut cur = String::new();
    let mut hanja_count = 0usize;
    let mut old_hangul_count = 0usize;
    let mut control_code_count = 0usize;

    for tok in &tokens {
        match tok {
            LegacyToken::Text(s) => {
                for ch in s.chars() {
                    if ('\u{1100}'..='\u{11FF}').contains(&ch) {
                        old_hangul_count += 1;
                    }
                }
                cur.push_str(s);
            }
            LegacyToken::Hanja(c) => {
                hanja_count += 1;
                cur.push(*c);
            }
            LegacyToken::SpecialSymbol(c) => {
                cur.push(*c);
            }
            LegacyToken::ParagraphBreak | LegacyToken::PageBreak => {
                if !cur.trim().is_empty() {
                    paragraphs.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            LegacyToken::Control(_) | LegacyToken::FormatAttribute { .. } => {
                control_code_count += 1;
            }
        }
    }
    if !cur.trim().is_empty() {
        paragraphs.push(cur);
    }

    LegacyExtractionResult {
        version,
        paragraphs,
        tokens,
        hanja_count,
        old_hangul_count,
        control_code_count,
        decompressed_body_bytes,
    }
}

/// Synthesize a deterministic clean-room legacy HWP 1.52 binary fixture with a 30-byte signature,
/// 128-byte Document Information header, and mixed ASCII + KSSM Johab body text (for testing).
pub fn synthesize_legacy_hwp1_fixture(paragraphs: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"HWP Document File V1.52 \x1A\x01\x02\x03\x04\x05");
    // 128-byte fixed Document Information block (uncompressed, unencrypted)
    out.extend_from_slice(&[0u8; 128]);
    for (idx, para) in paragraphs.iter().enumerate() {
        if idx > 0 {
            out.push(0x0D);
        }
        out.extend_from_slice(&encode_kssm_johab_bytes(para));
    }
    out.push(0x0D);
    out
}

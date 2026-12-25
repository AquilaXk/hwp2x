//! Clean-room HWP 3.x `hnchar` (16-bit) & KSSM Johab character codec.
//!
//! Covers:
//! - ASCII (`0x0020..=0x007E`) and HWP 3.x extended 1-byte punctuation (`0x0080..=0x00FF`)
//! - 15-bit Johab Hangul (`0x8000..=0xFFFF`):
//!   - Modern Hangul syllables (`U+AC00..=U+D7A3`)
//!   - Standalone compatibility Jamo (`U+3131..=U+3163`)
//!   - Old Hangul / Araea combinations -> Unicode Jamo sequences (`U+1100..=U+11FF`, `U+A960..=U+A97F`, `U+D7B0..=U+D7FF`)
//! - Extended symbols (`0x2000..=0x3FFF`): punctuation, math, box drawing, Greek, Cyrillic,
//!   Hiragana, Katakana, circled digits/letters/Hangul
//! - KS X 1001 / KSC 5601 Hanja (`0x4000..=0x5317`) via [`super::hanja_table`]
//! - Matching [`encode_hnchar_string`] round-trip encoder and KSSM font/style string decoder.

use super::hanja_table::{decode_ksc5601_hanja, encode_ksc5601_hanja};

const COMPAT_CHO: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

const COMPAT_JUNG: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];

const COMPAT_JONG: [char; 27] = [
    'ㄱ', 'ㄲ', 'ㄳ', 'ㄴ', 'ㄵ', 'ㄶ', 'ㄷ', 'ㄹ', 'ㄺ', 'ㄻ', 'ㄼ', 'ㄽ', 'ㄾ', 'ㄿ', 'ㅀ', 'ㅁ',
    'ㅂ', 'ㅄ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
];

/// Box drawing characters mapped in HWP3 `0x3500..=0x3543` (KS X 1001 row `0xA6`).
const BOX_DRAWING: [char; 68] = [
    '─', '│', '┌', '┐', '┘', '└', '├', '┬', '┤', '┴', '┼', '━', '┃', '┏', '┓', '┛', '┗', '┣', '┳',
    '┫', '┻', '╋', '┠', '┯', '┨', '┷', '┿', '┝', '┰', '┥', '┸', '╂', '┒', '┑', '┚', '┙', '┖', '┕',
    '┎', '┍', '┞', '┟', '┡', '┢', '┦', '┧', '┩', '┪', '┭', '┮', '┱', '┲', '┵', '┶', '┹', '┺', '┽',
    '┾', '╀', '╁', '╃', '╄', '╅', '╆', '╇', '╈', '╉', '╊',
];

/// Roman numerals mapped in HWP3 `0x3550..=0x3563`.
const ROMAN_NUMERALS: [char; 20] = [
    'ⅰ', 'ⅱ', 'ⅲ', 'ⅳ', 'ⅴ', 'ⅵ', 'ⅶ', 'ⅷ', 'ⅸ', 'ⅹ', 'Ⅰ', 'Ⅱ', 'Ⅲ', 'Ⅳ', 'Ⅴ', 'Ⅵ', 'Ⅶ', 'Ⅷ', 'Ⅸ',
    'Ⅹ',
];

/// Greek alphabet mapped in HWP3 `0x3580..=0x35AF` (24 upper + 24 lower).
const GREEK_ALPHA: [char; 48] = [
    'Α', 'Β', 'Γ', 'Δ', 'Ε', 'Ζ', 'Η', 'Θ', 'Ι', 'Κ', 'Λ', 'Μ', 'Ν', 'Ξ', 'Ο', 'Π', 'Ρ', 'Σ', 'Τ',
    'Υ', 'Φ', 'Χ', 'Ψ', 'Ω', 'α', 'β', 'γ', 'δ', 'ε', 'ζ', 'η', 'θ', 'ι', 'κ', 'λ', 'μ', 'ν', 'ξ',
    'ο', 'π', 'ρ', 'σ', 'τ', 'υ', 'φ', 'χ', 'ψ', 'ω',
];

/// Cyrillic alphabet mapped in HWP3 `0x35B0..=0x35F1` (33 upper + 33 lower).
const CYRILLIC_ALPHA: [char; 66] = [
    'А', 'Б', 'В', 'Г', 'Д', 'Е', 'Ё', 'Ж', 'З', 'И', 'Й', 'К', 'Л', 'М', 'Н', 'О', 'П', 'Р', 'С',
    'Т', 'У', 'Ф', 'Х', 'Ц', 'Ч', 'Ш', 'Щ', 'Ъ', 'Ы', 'Ь', 'Э', 'Ю', 'Я', 'а', 'б', 'в', 'г', 'д',
    'е', 'ё', 'ж', 'з', 'и', 'й', 'к', 'л', 'м', 'н', 'о', 'п', 'р', 'с', 'т', 'у', 'ф', 'х', 'ц',
    'ч', 'ш', 'щ', 'ъ', 'ы', 'ь', 'э', 'ю', 'я',
];

/// Common HWP 3.x special punctuation, math, arrows, and geometric symbols in `0x3400..=0x348F`.
const HWP3_SYM_3400: &[(u16, char)] = &[
    (0x3400, ' '),
    (0x3401, '·'),
    (0x3402, '…'),
    (0x3403, '¨'),
    (0x3404, '〃'),
    (0x3405, '\u{AD}'),
    (0x3406, '―'),
    (0x3407, '‖'),
    (0x3408, '＼'),
    (0x3409, '∼'),
    (0x340A, '、'),
    (0x340B, '。'),
    (0x340C, '‥'),
    (0x340D, '±'),
    (0x340E, '×'),
    (0x340F, '÷'),
    (0x3410, '≠'),
    (0x3411, '≤'),
    (0x3412, '≥'),
    (0x3413, '∞'),
    (0x3414, '∴'),
    (0x3415, '°'),
    (0x3416, '′'),
    (0x3417, '″'),
    (0x3418, '℃'),
    (0x3419, 'Å'),
    (0x341A, '¢'),
    (0x341B, '£'),
    (0x341C, '¥'),
    (0x341D, '♂'),
    (0x341E, '♀'),
    (0x341F, '∠'),
    (0x3420, '⊥'),
    (0x3421, '⌒'),
    (0x3422, '∂'),
    (0x3423, '∇'),
    (0x3424, '‘'),
    (0x3425, '’'),
    (0x3426, '“'),
    (0x3427, '”'),
    (0x3428, '〔'),
    (0x3429, '〕'),
    (0x342A, '〈'),
    (0x342B, '〉'),
    (0x342C, '《'),
    (0x342D, '》'),
    (0x342E, '「'),
    (0x342F, '」'),
    (0x3430, '『'),
    (0x3431, '』'),
    (0x3432, '【'),
    (0x3433, '】'),
    (0x3434, '≡'),
    (0x3435, '≒'),
    (0x3436, '≪'),
    (0x3437, '≫'),
    (0x3438, '√'),
    (0x3439, '∽'),
    (0x343A, '∝'),
    (0x343B, '∵'),
    (0x343C, '∫'),
    (0x343D, '∬'),
    (0x343E, '∈'),
    (0x343F, '∋'),
    (0x3440, '⊆'),
    (0x3441, '⊇'),
    (0x3442, '⊂'),
    (0x3443, '⊃'),
    (0x3444, '∪'),
    (0x3445, '∩'),
    (0x3446, '∧'),
    (0x3447, '∨'),
    (0x3448, '⇒'),
    (0x3449, '⇔'),
    (0x344A, '∀'),
    (0x344B, '∃'),
    (0x344C, '→'),
    (0x344D, '←'),
    (0x344E, '↑'),
    (0x344F, '↓'),
    (0x3450, '↔'),
    (0x3451, '※'),
    (0x3452, '☆'),
    (0x3453, '★'),
    (0x3454, '○'),
    (0x3455, '●'),
    (0x3456, '◎'),
    (0x3457, '◇'),
    (0x3458, '◆'),
    (0x3459, '□'),
    (0x345A, '■'),
    (0x345B, '△'),
    (0x345C, '▲'),
    (0x345D, '▽'),
    (0x345E, '▼'),
    (0x345F, '◁'),
    (0x3460, '◀'),
    (0x3461, '▷'),
    (0x3462, '▶'),
    (0x3463, '♤'),
    (0x3464, '♠'),
    (0x3465, '♡'),
    (0x3466, '♥'),
    (0x3467, '♧'),
    (0x3468, '♣'),
    (0x3469, '⊙'),
    (0x346A, '◈'),
    (0x346B, '▣'),
    (0x346C, '◐'),
    (0x346D, '◑'),
    (0x346E, '▒'),
    (0x346F, '§'),
    (0x3470, '¶'),
    (0x3471, '†'),
    (0x3472, '‡'),
    (0x3473, '‰'),
    (0x3474, '∑'),
    (0x3475, '∏'),
    (0x3476, '∮'),
];

/// Decode a NUL-terminated fixed-width byte slice of little-endian `hnchar` units.
pub fn decode_hnchar_field(slice: &[u8]) -> String {
    let mut u16s = Vec::new();
    for chunk in slice.as_chunks::<2>().0 {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        if code == 0 {
            break;
        }
        u16s.push(code);
    }
    decode_hnchar_u16s(&u16s)
}

/// Write a string as little-endian `hnchar` units into a fixed-width byte buffer.
pub fn write_hnchar_field(dst: &mut [u8], text: &str) {
    let units = encode_hnchar_string(text);
    for (i, u) in units.into_iter().enumerate() {
        if i * 2 + 2 > dst.len() {
            break;
        }
        dst[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
    }
}

/// Decode a slice of 16-bit `hnchar` units into a UTF-8 `String` (including multi-codepoint Old Hangul Jamo sequences).
pub fn decode_hnchar_u16s(codes: &[u16]) -> String {
    let mut out = String::new();
    for &code in codes {
        match code {
            0x0000 | 0x000D => {}
            0x0009 => out.push('\t'),
            0x001E => out.push('-'),
            0x001F => out.push('\u{00A0}'),
            _ => push_hnchar(&mut out, code),
        }
    }
    out
}

/// Append the decoded Unicode character (or Jamo sequence for Old Hangul / Araea) of a single `hnchar` unit.
pub fn push_hnchar(out: &mut String, code: u16) {
    if code < 0x0020 {
        return;
    }
    if code < 0x0080 {
        out.push((code as u8) as char);
        return;
    }
    if code <= 0x00FF {
        let ch = match code {
            0x0081 => '“',
            0x0082 => '”',
            0x0083 => '‘',
            0x0084 => '’',
            0x0085 => '…',
            0x0086 => '—',
            0x0087 => '–',
            0x0088 => '·',
            _ => (code as u8) as char,
        };
        out.push(ch);
        return;
    }
    if (code & 0x8000) != 0 {
        push_johab_hangul(out, code);
        return;
    }
    if let Some(ch) = decode_non_hangul_hnchar(code) {
        out.push(ch);
    }
}

/// Decode a single 16-bit Hancom `hnchar` unit into a single `char` when representable as one scalar.
pub fn decode_hnchar_unit(code: u16) -> Option<char> {
    let mut tmp = String::new();
    push_hnchar(&mut tmp, code);
    tmp.chars().next()
}

fn push_johab_hangul(out: &mut String, code: u16) {
    let cho_raw = ((code >> 10) & 0x1F) as u8;
    let jung_raw = ((code >> 5) & 0x1F) as u8;
    let jong_raw = (code & 0x1F) as u8;

    let cho_idx = johab_cho_to_modern(cho_raw);
    let jung_idx = johab_jung_to_modern(jung_raw);
    let jong_idx = johab_jong_to_modern(jong_raw);

    // 1. Modern Hangul syllable (U+AC00..=U+D7A3)
    if let (Some(cho), Some(jung), Some(jong)) = (cho_idx, jung_idx, jong_idx) {
        let scalar = 0xAC00 + (cho * 21 + jung) * 28 + jong;
        if let Some(ch) = char::from_u32(scalar) {
            out.push(ch);
            return;
        }
    }

    // 2. Standalone modern Compatibility Jamo
    if let Some(cho) = cho_idx
        && jung_raw == 2
        && jong_raw == 1
        && let Some(&ch) = COMPAT_CHO.get(cho as usize)
    {
        out.push(ch);
        return;
    }
    if cho_raw == 1
        && jong_raw == 1
        && let Some(jung) = jung_idx
        && let Some(&ch) = COMPAT_JUNG.get(jung as usize)
    {
        out.push(ch);
        return;
    }
    if cho_raw == 1
        && jung_raw == 2
        && let Some(jong) = jong_idx
        && jong > 0
        && let Some(&ch) = COMPAT_JONG.get((jong - 1) as usize)
    {
        out.push(ch);
        return;
    }

    // 3. Old Hangul / Araea combination -> Unicode Hangul Jamo sequence (U+1100..=U+11FF, U+A960..=U+A97F, U+D7B0..=U+D7FF)
    let l_jamo = johab_cho_to_jamo(cho_raw);
    let v_jamo = johab_jung_to_jamo(jung_raw);
    let t_jamo = johab_jong_to_jamo(jong_raw);

    if l_jamo.is_some() || v_jamo.is_some() || t_jamo.is_some() {
        if let Some(l) = l_jamo {
            out.push(l);
        } else if cho_raw == 1 && v_jamo.is_some() {
            // Standalone Old Hangul medial (e.g. Araea ㆍ) — omit filler when no onset
        }
        if let Some(v) = v_jamo {
            out.push(v);
        }
        if let Some(t) = t_jamo {
            out.push(t);
        }
        return;
    }

    // 4. Direct BMP fallback
    if let Some(ch) = char::from_u32(u32::from(code)) {
        out.push(ch);
    }
}

fn decode_non_hangul_hnchar(code: u16) -> Option<char> {
    // KS X 1001 / KSC 5601 Hanja (0x4000..=0x5317, 4888 characters)
    if (0x4000..=0x5317).contains(&code)
        && let Some(ch) = decode_ksc5601_hanja(code)
    {
        return Some(ch);
    }

    // Extended HWP 3.x symbol plane (0x3400..=0x37FF)
    if (0x3400..=0x348F).contains(&code)
        && let Some(&(_, ch)) = HWP3_SYM_3400.iter().find(|&&(c, _)| c == code)
    {
        return Some(ch);
    }

    // Box drawing (0x3500..=0x3543)
    if (0x3500..=0x3543).contains(&code) {
        return BOX_DRAWING.get(usize::from(code - 0x3500)).copied();
    }
    // Roman numerals (0x3550..=0x3563)
    if (0x3550..=0x3563).contains(&code) {
        return ROMAN_NUMERALS.get(usize::from(code - 0x3550)).copied();
    }
    // Greek alphabet (0x3580..=0x35AF)
    if (0x3580..=0x35AF).contains(&code) {
        return GREEK_ALPHA.get(usize::from(code - 0x3580)).copied();
    }
    // Cyrillic alphabet (0x35B0..=0x35F1)
    if (0x35B0..=0x35F1).contains(&code) {
        return CYRILLIC_ALPHA.get(usize::from(code - 0x35B0)).copied();
    }
    // Hiragana (0x3600..=0x3652 -> U+3041..=U+3093)
    if (0x3600..=0x3652).contains(&code) {
        return char::from_u32(0x3041 + u32::from(code - 0x3600));
    }
    // Katakana (0x3660..=0x36B5 -> U+30A1..=U+30F6)
    if (0x3660..=0x36B5).contains(&code) {
        return char::from_u32(0x30A1 + u32::from(code - 0x3660));
    }
    // Circled digits 1..=20 (0x3700..=0x3713 -> U+2460..=U+2473)
    if (0x3700..=0x3713).contains(&code) {
        return char::from_u32(0x2460 + u32::from(code - 0x3700));
    }
    // Parenthesized digits 1..=20 (0x3714..=0x3727 -> U+2474..=U+2487)
    if (0x3714..=0x3727).contains(&code) {
        return char::from_u32(0x2474 + u32::from(code - 0x3714));
    }
    // Circled uppercase Latin A..=Z (0x3730..=0x3749 -> U+24B6..=U+24CF)
    if (0x3730..=0x3749).contains(&code) {
        return char::from_u32(0x24B6 + u32::from(code - 0x3730));
    }
    // Circled lowercase Latin a..=z (0x374A..=0x3763 -> U+24D0..=U+24E9)
    if (0x374A..=0x3763).contains(&code) {
        return char::from_u32(0x24D0 + u32::from(code - 0x374A));
    }
    // Circled Hangul Jamo & Syllables (0x3770..=0x378B -> U+3260..=U+327B)
    if (0x3770..=0x378B).contains(&code) {
        return char::from_u32(0x3260 + u32::from(code - 0x3770));
    }

    // 0x2000..=0x33FF and remaining BMP scalars (e.g., 0x2022 '•')
    char::from_u32(u32::from(code))
}

/// Decode a fixed-width HWP 3.x KSSM string (font names, style names, annotation).
///
/// Accepts UTF-8/ASCII strings cleanly (including synthetic fixtures), and falls back to
/// 2-byte big-endian KSSM Johab decoding used in real Hancom HWP 3.00 files.
pub fn decode_kssm_str(raw: &[u8]) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let trimmed = &raw[..end];
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(trimmed) {
        return s.trim().to_string();
    }
    let mut out = String::new();
    let mut i = 0usize;
    while i < trimmed.len() {
        let b0 = trimmed[i];
        if b0 < 0x80 {
            if b0 >= 0x20 {
                out.push(b0 as char);
            }
            i += 1;
        } else if i + 1 < trimmed.len() {
            let code = u16::from_be_bytes([b0, trimmed[i + 1]]);
            push_hnchar(&mut out, code);
            i += 2;
        } else {
            break;
        }
    }
    out.trim().to_string()
}

/// Encode a UTF-8 Rust string into HWP 3.x 16-bit `hnchar` code units.
///
/// Supports round-trip encoding for:
/// - ASCII, tab (`0x0009`), NBSP (`0x001F`)
/// - Modern Hangul syllables (`U+AC00..=U+D7A3`) -> 15-bit Johab
/// - Old Hangul Jamo sequences (`L + V [+ T]` from `U+1100..=U+11FF`, `U+A960..=U+A97F`, `U+D7B0..=U+D7FF`) -> 15-bit Johab
/// - Standalone compatibility Jamo (`ㄱ..ㅎ`, `ㅏ..ㅣ`)
/// - KS C 5601 Hanja -> `0x4000..=0x5317`
/// - Extended symbols (punctuation, math, box drawing, Greek, Cyrillic, Hiragana, Katakana, circled chars)
pub fn encode_hnchar_string(text: &str) -> Vec<u16> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\t' {
            out.push(0x0009);
            i += 1;
            continue;
        }
        if ch == '\u{00A0}' {
            out.push(0x001F);
            i += 1;
            continue;
        }
        let cp = ch as u32;
        if cp < 0x80 {
            out.push(cp as u16);
            i += 1;
            continue;
        }

        // Modern Hangul syllable
        if (0xAC00..=0xD7A3).contains(&cp) {
            let s = cp - 0xAC00;
            let cho = (s / (21 * 28)) as u8;
            let jung = ((s % (21 * 28)) / 28) as u8;
            let jong = (s % 28) as u8;
            let packed = pack_johab(
                unicode_cho_to_johab(cho),
                unicode_jung_to_johab(jung),
                unicode_jong_to_johab(jong),
            );
            out.push(packed);
            i += 1;
            continue;
        }

        // Old Hangul Jamo sequence: Choseong + optional Jungseong + optional Jongseong
        if let Some(j_cho) = jamo_cho_to_johab(ch) {
            let mut j_jung = 2u8; // fill
            let mut j_jong = 1u8; // none
            let mut step = 1usize;
            if i + step < chars.len()
                && let Some(jv) = jamo_jung_to_johab(chars[i + step])
            {
                j_jung = jv;
                step += 1;
                if i + step < chars.len()
                    && let Some(jt) = jamo_jong_to_johab(chars[i + step])
                {
                    j_jong = jt;
                    step += 1;
                }
            }
            out.push(pack_johab(j_cho, j_jung, j_jong));
            i += step;
            continue;
        }
        // Standalone Old Hangul Jungseong (e.g., Araea ㆍ)
        if let Some(j_jung) = jamo_jung_to_johab(ch) {
            let mut j_jong = 1u8;
            let mut step = 1usize;
            if i + step < chars.len()
                && let Some(jt) = jamo_jong_to_johab(chars[i + step])
            {
                j_jong = jt;
                step += 1;
            }
            out.push(pack_johab(1, j_jung, j_jong));
            i += step;
            continue;
        }
        if let Some(j_jong) = jamo_jong_to_johab(ch) {
            out.push(pack_johab(1, 2, j_jong));
            i += 1;
            continue;
        }

        // Standalone Compatibility Jamo
        if let Some(idx) = COMPAT_CHO.iter().position(|&c| c == ch) {
            out.push(pack_johab(unicode_cho_to_johab(idx as u8), 2, 1));
            i += 1;
            continue;
        }
        if let Some(idx) = COMPAT_JUNG.iter().position(|&c| c == ch) {
            out.push(pack_johab(1, unicode_jung_to_johab(idx as u8), 1));
            i += 1;
            continue;
        }

        // KS X 1001 Hanja -> 0x4000..=0x5317
        if let Some(hanja_code) = encode_ksc5601_hanja(ch) {
            out.push(hanja_code);
            i += 1;
            continue;
        }

        // Extended symbol tables (0x3400..=0x37FF)
        if let Some(sym_code) = encode_extended_symbol(ch) {
            out.push(sym_code);
            i += 1;
            continue;
        }

        // Direct BMP fallback for <= 0x7FFF (excluding Hanja/symbol collision ranges where needed)
        if cp <= 0x7FFF {
            out.push(cp as u16);
        }
        i += 1;
    }

    out
}

fn encode_extended_symbol(ch: char) -> Option<u16> {
    if let Some(&(code, _)) = HWP3_SYM_3400.iter().find(|&&(_, c)| c == ch) {
        return Some(code);
    }
    if let Some(idx) = BOX_DRAWING.iter().position(|&c| c == ch) {
        return Some(0x3500 + idx as u16);
    }
    if let Some(idx) = ROMAN_NUMERALS.iter().position(|&c| c == ch) {
        return Some(0x3550 + idx as u16);
    }
    if let Some(idx) = GREEK_ALPHA.iter().position(|&c| c == ch) {
        return Some(0x3580 + idx as u16);
    }
    if let Some(idx) = CYRILLIC_ALPHA.iter().position(|&c| c == ch) {
        return Some(0x35B0 + idx as u16);
    }
    let cp = ch as u32;
    if (0x3041..=0x3093).contains(&cp) {
        return Some(0x3600 + (cp - 0x3041) as u16);
    }
    if (0x30A1..=0x30F6).contains(&cp) {
        return Some(0x3660 + (cp - 0x30A1) as u16);
    }
    if (0x2460..=0x2473).contains(&cp) {
        return Some(0x3700 + (cp - 0x2460) as u16);
    }
    if (0x2474..=0x2487).contains(&cp) {
        return Some(0x3714 + (cp - 0x2474) as u16);
    }
    if (0x24B6..=0x24CF).contains(&cp) {
        return Some(0x3730 + (cp - 0x24B6) as u16);
    }
    if (0x24D0..=0x24E9).contains(&cp) {
        return Some(0x374A + (cp - 0x24D0) as u16);
    }
    if (0x3260..=0x327B).contains(&cp) {
        return Some(0x3770 + (cp - 0x3260) as u16);
    }
    None
}

#[inline]
pub const fn pack_johab(cho: u8, jung: u8, jong: u8) -> u16 {
    0x8000u16 | ((cho as u16 & 0x1F) << 10) | ((jung as u16 & 0x1F) << 5) | (jong as u16 & 0x1F)
}

fn johab_cho_to_modern(v: u8) -> Option<u32> {
    if (2..=20).contains(&v) {
        Some(u32::from(v - 2))
    } else {
        None
    }
}

fn unicode_cho_to_johab(u: u8) -> u8 {
    u + 2
}

fn johab_jung_to_modern(v: u8) -> Option<u32> {
    const TABLE: &[(u8, u32)] = &[
        (3, 0),
        (4, 1),
        (5, 2),
        (6, 3),
        (7, 4),
        (10, 5),
        (11, 6),
        (12, 7),
        (13, 8),
        (14, 9),
        (15, 10),
        (18, 11),
        (19, 12),
        (20, 13),
        (21, 14),
        (22, 15),
        (23, 16),
        (26, 17),
        (27, 18),
        (28, 19),
        (29, 20),
    ];
    TABLE.iter().find(|&&(j, _)| j == v).map(|&(_, u)| u)
}

fn unicode_jung_to_johab(u: u8) -> u8 {
    const TABLE: [u8; 21] = [
        3, 4, 5, 6, 7, 10, 11, 12, 13, 14, 15, 18, 19, 20, 21, 22, 23, 26, 27, 28, 29,
    ];
    TABLE.get(usize::from(u)).copied().unwrap_or(3)
}

fn johab_jong_to_modern(v: u8) -> Option<u32> {
    match v {
        1 => Some(0),
        2..=17 => Some(u32::from(v - 1)),
        19..=29 => Some(u32::from(v - 2)),
        _ => None,
    }
}

fn unicode_jong_to_johab(u: u8) -> u8 {
    match u {
        0 => 1,
        1..=16 => u + 1,
        17..=27 => u + 2,
        _ => 1,
    }
}

fn johab_cho_to_jamo(v: u8) -> Option<char> {
    match v {
        2..=20 => char::from_u32(0x1100 + u32::from(v - 2)),
        21 => Some('\u{1140}'), // ᅀ (Pansios)
        22 => Some('\u{114C}'), // ᅌ (Yesieung)
        23 => Some('\u{1159}'), // ᅙ (Yeorinhieuh)
        24 => Some('\u{112B}'), // ᄫ (Kapyeounpieup)
        25 => Some('\u{111D}'), // ᄝ (Kapyeounmieum)
        26 => Some('\u{112D}'), // ᄭ (Sios-Kiyeok)
        27 => Some('\u{112E}'), // ᄮ (Sios-Nieun)
        28 => Some('\u{112F}'), // ᄯ (Sios-Tikeut)
        29 => Some('\u{1132}'), // ᄲ (Sios-Pieup)
        30 => Some('\u{1136}'), // ᄶ (Sios-Cieuc)
        31 => Some('\u{A960}'), // ꥠ (Extended-A)
        _ => None,
    }
}

fn jamo_cho_to_johab(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x1100..=0x1112).contains(&cp) {
        return Some((cp - 0x1100) as u8 + 2);
    }
    match ch {
        '\u{1140}' => Some(21),
        '\u{114C}' => Some(22),
        '\u{1159}' => Some(23),
        '\u{112B}' => Some(24),
        '\u{111D}' => Some(25),
        '\u{112D}' => Some(26),
        '\u{112E}' => Some(27),
        '\u{112F}' => Some(28),
        '\u{1132}' => Some(29),
        '\u{1136}' => Some(30),
        '\u{A960}' => Some(31),
        _ => None,
    }
}

fn johab_jung_to_jamo(v: u8) -> Option<char> {
    if let Some(m) = johab_jung_to_modern(v) {
        return char::from_u32(0x1161 + m);
    }
    match v {
        0 | 30 => Some('\u{119E}'), // ㆍ (Araea)
        1 => Some('\u{11A1}'),      // ᆡ (Araea-I)
        8 => Some('\u{1184}'),      // ᆄ (Yo-Ya)
        9 => Some('\u{1185}'),      // ᆅ (Yo-Yae)
        16 => Some('\u{1188}'),     // ᆈ (Yo-I)
        17 => Some('\u{1191}'),     // ᆑ (Yu-Yeo)
        24 => Some('\u{1192}'),     // ᆒ (Yu-Ye)
        25 => Some('\u{1194}'),     // ᆔ (Yu-I)
        31 => Some('\u{11A2}'),     // ᆢ (Ssang-Araea)
        _ => None,
    }
}

fn jamo_jung_to_johab(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x1161..=0x1175).contains(&cp) {
        return Some(unicode_jung_to_johab((cp - 0x1161) as u8));
    }
    match ch {
        '\u{119E}' => Some(30),
        '\u{11A1}' => Some(1),
        '\u{1184}' => Some(8),
        '\u{1185}' => Some(9),
        '\u{1188}' => Some(16),
        '\u{1191}' => Some(17),
        '\u{1192}' => Some(24),
        '\u{1194}' => Some(25),
        '\u{11A2}' => Some(31),
        _ => None,
    }
}

fn johab_jong_to_jamo(v: u8) -> Option<char> {
    if let Some(m) = johab_jong_to_modern(v) {
        return if m == 0 {
            None
        } else {
            char::from_u32(0x11A8 + m - 1)
        };
    }
    match v {
        0 => Some('\u{11EB}'),  // ᇫ (Jongseong Pansios)
        18 => Some('\u{11F0}'), // ᇰ (Jongseong Yesieung)
        30 => Some('\u{11F9}'), // ᇹ (Jongseong Yeorinhieuh)
        31 => Some('\u{D7CB}'), // ퟋ (Extended-B)
        _ => None,
    }
}

fn jamo_jong_to_johab(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if (0x11A8..=0x11C2).contains(&cp) {
        return Some(unicode_jong_to_johab((cp - 0x11A8) as u8 + 1));
    }
    match ch {
        '\u{11EB}' => Some(0),
        '\u{11F0}' => Some(18),
        '\u{11F9}' => Some(30),
        '\u{D7CB}' => Some(31),
        _ => None,
    }
}

//! Korean Typography, Batchim-Aware Josa Auto-Inflector & Number-to-Hangul/Hanja Engine.
//!
//! 100% clean-room, zero external NLP crates, and 100% WASM-safe.
//!
//! Capabilities:
//! - **Batchim-Aware Korean Josa (`조사`) Selector**: [`attach_josa`], [`select_josa`],
//!   [`detect_batchim`], and [`replace_josa_placeholders`] handling Hangul syllables,
//!   `ㄹ`-batchim exemption (`서울로` vs `부산으로`), Arabic numerals (`1을`/`1로`, `2를`, `3을`, `10을`),
//!   English acronyms (`PDF를`, `HWP를`, `API를`, `URL로`, `LLM을`), and loanwords.
//! - **Korean Number-to-Hangul & Formal Legal Hanja (`갖은자`) Converter**:
//!   [`number_to_korean`], [`number_to_korean_natural`], [`number_to_korean_hanja`],
//!   [`format_korean_currency`], and [`format_korean_currency_hanja`].
//! - **Auto-Correct & Typography Normalizer**: Smart quotes (`"..."`→`“...”`, `'...'`→`‘...’`),
//!   dashes/ellipsis (`--`→`—`, `...`→`…`), Hancom PUA → NFC Unicode normalization
//!   (including algorithmic Hangul NFD→NFC syllable composition), Hangul-Latin spacing normalizer,
//!   and atomic [`DocumentCore`] whole-document typography normalization.

use crate::document_core::DocumentCore;
use crate::document_core::editing::commit_editing_mutation;
use crate::document_core::layout_cache::DirtyRegion;
use crate::error::Result;
use crate::model::{InlineControl, Paragraph};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// 1. Batchim Detection & Korean Josa (조사) Auto-Inflector
// ---------------------------------------------------------------------------

/// Phonetic final-consonant (`받침` / 종성) classification of a Korean/numeric/Latin noun.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BatchimKind {
    /// No final consonant (open syllable, e.g., `사과`, `2`, `PDF`, `API`).
    None,
    /// Non-`ㄹ` final consonant (e.g., `부산`, `책`, `3`, `10`, `LLM`, `JSON`).
    Consonant,
    /// `ㄹ` final consonant — triggers `(으)로` exemption (`서울로`, `1로`, `URL로`).
    Rieul,
}

impl BatchimKind {
    /// Returns `true` if the noun has any final consonant (`Consonant` or `Rieul`).
    pub const fn has_batchim(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Returns `true` if the noun requires `으로` (i.e. has a non-`ㄹ` batchim).
    pub const fn needs_euro(self) -> bool {
        matches!(self, Self::Consonant)
    }
}

/// Detects the phonetic final consonant (`받침`) of `noun` across Hangul syllables,
/// Hangul Jamo, Arabic numerals (including comma-grouped numbers & decimals),
/// English acronyms (`PDF`, `HWP`, `API`, `URL`, `LLM`, `JSON`), and Latin loanwords.
pub fn detect_batchim(noun: &str) -> BatchimKind {
    let cleaned = strip_trailing_decorations(noun);
    if cleaned.is_empty() {
        return BatchimKind::None;
    }

    // 1. Check trailing Arabic number token (e.g., "10", "1,230", "3.14", "제1", "2026").
    if let Some(last_ch) = cleaned.chars().last()
        && last_ch.is_ascii_digit()
    {
        return detect_trailing_number_batchim(cleaned);
    }

    // 2. Check trailing ASCII alphabetic token (acronyms & loanwords).
    if let Some(last_ch) = cleaned.chars().last()
        && last_ch.is_ascii_alphabetic()
    {
        let word = extract_trailing_ascii_word(cleaned);
        return detect_english_batchim(word);
    }

    // 3. Inspect last meaningful character (Hangul syllable, Jamo, etc.).
    let Some(last_ch) = cleaned.chars().last() else {
        return BatchimKind::None;
    };
    detect_char_batchim(last_ch)
}

/// Selects the phonologically correct Korean particle (`조사`) for `noun` given a
/// slash/parenthetical pattern such as `"은/는"`, `"이/가"`, `"을/를"`, `"과/와"`,
/// `"으로/로"`, `"(으)로"`, `"아/야"`, `"이나/나"`, `"이랑/랑"`, or `"이다/다"`.
pub fn select_josa(noun: &str, pattern: &str) -> String {
    let batchim = detect_batchim(noun);
    let pat = pattern.trim();

    // Normalize common canonical patterns (accepting either order like "은/는" or "는/은",
    // as well as parenthetical forms like "(으)로" or "(이)라").
    match pat {
        "은/는" | "는/은" | "은" | "는" => {
            return if batchim.has_batchim() { "은" } else { "는" }.to_string();
        }
        "이/가" | "가/이" | "이" | "가" => {
            return if batchim.has_batchim() { "이" } else { "가" }.to_string();
        }
        "을/를" | "를/을" | "을" | "를" => {
            return if batchim.has_batchim() { "을" } else { "를" }.to_string();
        }
        "과/와" | "와/과" | "과" | "와" => {
            return if batchim.has_batchim() { "과" } else { "와" }.to_string();
        }
        "으로/로" | "로/으로" | "(으)로" | "으로" | "로" => {
            return if batchim.needs_euro() {
                "으로"
            } else {
                "로"
            }
            .to_string();
        }
        "으로서/로서" | "로서/으로서" | "(으)로서" => {
            return if batchim.needs_euro() {
                "으로서"
            } else {
                "로서"
            }
            .to_string();
        }
        "으로써/로써" | "로써/으로써" | "(으)로써" => {
            return if batchim.needs_euro() {
                "으로써"
            } else {
                "로써"
            }
            .to_string();
        }
        "으로부터/로부터" | "로부터/으로부터" | "(으)로부터" => {
            return if batchim.needs_euro() {
                "으로부터"
            } else {
                "로부터"
            }
            .to_string();
        }
        "아/야" | "야/아" => {
            return if batchim.has_batchim() { "아" } else { "야" }.to_string();
        }
        "이나/나" | "나/이나" | "(이)나" => {
            return if batchim.has_batchim() {
                "이나"
            } else {
                "나"
            }
            .to_string();
        }
        "이랑/랑" | "랑/이랑" | "(이)랑" => {
            return if batchim.has_batchim() {
                "이랑"
            } else {
                "랑"
            }
            .to_string();
        }
        "이다/다" | "다/이다" | "(이)다" => {
            return if batchim.has_batchim() {
                "이다"
            } else {
                "다"
            }
            .to_string();
        }
        "이야/야" | "야/이야" | "(이)야" => {
            return if batchim.has_batchim() {
                "이야"
            } else {
                "야"
            }
            .to_string();
        }
        "이라/라" | "라/이라" | "(이)라" => {
            return if batchim.has_batchim() {
                "이라"
            } else {
                "라"
            }
            .to_string();
        }
        "이란/란" | "란/이란" | "(이)란" => {
            return if batchim.has_batchim() {
                "이란"
            } else {
                "란"
            }
            .to_string();
        }
        "이며/며" | "며/이며" | "(이)며" => {
            return if batchim.has_batchim() {
                "이며"
            } else {
                "며"
            }
            .to_string();
        }
        "이면/면" | "면/이면" | "(이)면" => {
            return if batchim.has_batchim() {
                "이면"
            } else {
                "면"
            }
            .to_string();
        }
        "이여/여" | "여/이여" | "(이)여" => {
            return if batchim.has_batchim() {
                "이여"
            } else {
                "여"
            }
            .to_string();
        }
        "이든/든" | "든/이든" | "(이)든" => {
            return if batchim.has_batchim() {
                "이든"
            } else {
                "든"
            }
            .to_string();
        }
        "이든지/든지" | "든지/이든지" | "(이)든지" => {
            return if batchim.has_batchim() {
                "이든지"
            } else {
                "든지"
            }
            .to_string();
        }
        _ => {}
    }

    // Parenthetical shorthand: "(으)X" -> needs_euro, "(이)X" -> has_batchim.
    if let Some(rest) = pat.strip_prefix("(으)") {
        return if batchim.needs_euro() {
            format!("으{rest}")
        } else {
            rest.to_string()
        };
    }
    if let Some(rest) = pat.strip_prefix("(이)") {
        return if batchim.has_batchim() {
            format!("이{rest}")
        } else {
            rest.to_string()
        };
    }

    // Generic "with_batchim/without_batchim" pattern.
    if let Some((a, b)) = pat.split_once('/') {
        let a = a.trim();
        let b = b.trim();
        let is_euro_pair = a.starts_with("으") && !b.starts_with("으");
        let use_first = if is_euro_pair {
            batchim.needs_euro()
        } else {
            batchim.has_batchim()
        };
        return if use_first { a } else { b }.to_string();
    }

    pat.to_string()
}

/// Attaches the phonologically appropriate Korean particle (`조사`) to `noun`.
///
/// # Examples
/// - `attach_josa("서울", "으로/로")` → `"서울로"` (`ㄹ`-batchim exemption)
/// - `attach_josa("부산", "으로/로")` → `"부산으로"`
/// - `attach_josa("PDF", "을/를")` → `"PDF를"`
/// - `attach_josa("1", "을/를")` → `"1을"`
/// - `attach_josa("2", "을/를")` → `"2를"`
/// - `attach_josa("10", "을/를")` → `"10을"`
pub fn attach_josa(noun: &str, pattern: &str) -> String {
    let josa = select_josa(noun, pattern);
    let mut out = String::with_capacity(noun.len() + josa.len());
    out.push_str(noun);
    out.push_str(&josa);
    out
}

/// Resolves inline parenthetical josa markers inside running Korean prose, e.g.:
/// `"서울(으)로 가서 PDF(을/를) 열다"` → `"서울로 가서 PDF를 열다"`.
pub fn replace_josa_placeholders(text: &str) -> String {
    const MARKERS: &[(&str, &str)] = &[
        ("(으)로부터", "으로부터/로부터"),
        ("(으)로서", "으로서/로서"),
        ("(으)로써", "으로써/로써"),
        ("(으)로", "으로/로"),
        ("(으로/로)", "으로/로"),
        ("(은/는)", "은/는"),
        ("(는/은)", "은/는"),
        ("(이/가)", "이/가"),
        ("(가/이)", "이/가"),
        ("(을/를)", "을/를"),
        ("(를/을)", "을/를"),
        ("(과/와)", "과/와"),
        ("(와/과)", "과/와"),
        ("(아/야)", "아/야"),
        ("(이나/나)", "이나/나"),
        ("(이랑/랑)", "이랑/랑"),
        ("(이다/다)", "이다/다"),
        ("(이)나", "이나/나"),
        ("(이)랑", "이랑/랑"),
        ("(이)다", "이다/다"),
        ("(이)라", "이라/라"),
        ("(이)란", "이란/란"),
    ];

    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        let rest = &text[i..];
        let mut matched = false;
        if rest.starts_with('(') {
            for &(marker, pattern) in MARKERS {
                if rest.starts_with(marker) && !out.is_empty() {
                    let prev_word = out.rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
                    if !prev_word.is_empty() {
                        out.push_str(&select_josa(prev_word, pattern));
                        i += marker.len();
                        matched = true;
                        break;
                    }
                }
            }
        }
        if !matched {
            let ch = rest.chars().next().expect("non-empty rest");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn strip_trailing_decorations(input: &str) -> &str {
    let mut s = input.trim();
    loop {
        let before = s;
        // Strip trailing quotes and non-alphanumeric punctuation.
        s = s.trim_end_matches(|c: char| {
            matches!(
                c,
                '"' | '\''
                    | '”'
                    | '’'
                    | '」'
                    | '』'
                    | '》'
                    | '〉'
                    | '>'
                    | '.'
                    | ','
                    | '!'
                    | '?'
                    | ';'
                    | ':'
            ) || c.is_whitespace()
        });
        // Strip trailing balanced parenthetical if preceded by stem text:
        // e.g., "대한민국(大韓民國)" -> "대한민국".
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            if s.ends_with(close)
                && let Some(open_idx) = s.rfind(open)
            {
                let stem = s[..open_idx].trim();
                if !stem.is_empty() {
                    s = stem;
                }
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn detect_char_batchim(ch: char) -> BatchimKind {
    let cp = ch as u32;
    // Precomposed Hangul Syllables: U+AC00..=U+D7A3
    if (0xAC00..=0xD7A3).contains(&cp) {
        let jong = (cp - 0xAC00) % 28;
        return match jong {
            0 => BatchimKind::None,
            8 => BatchimKind::Rieul, // ㄹ
            _ => BatchimKind::Consonant,
        };
    }
    // Hangul Compatibility Consonants: ㄱ..ㅎ (U+3131..=U+314E)
    if (0x3131..=0x314E).contains(&cp) {
        return if ch == 'ㄹ' {
            BatchimKind::Rieul
        } else {
            BatchimKind::Consonant
        };
    }
    // Hangul Jongseong Jamo: U+11A8..=U+11C2
    if (0x11A8..=0x11C2).contains(&cp) {
        return if cp == 0x11AF {
            BatchimKind::Rieul
        } else {
            BatchimKind::Consonant
        };
    }
    BatchimKind::None
}

fn detect_trailing_number_batchim(s: &str) -> BatchimKind {
    // Extract contiguous trailing numeric segment (digits, commas, decimal point).
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 {
        let b = bytes[start - 1];
        if b.is_ascii_digit() || b == b',' || b == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    let num_str = &s[start..];

    // If fractional (contains '.'), read the last fractional digit individually.
    if let Some((_, frac)) = num_str.rsplit_once('.')
        && let Some(last_digit) = frac.bytes().rev().find(|b| b.is_ascii_digit())
    {
        return digit_batchim(last_digit);
    }

    // Integer part: strip commas.
    let digits: Vec<u8> = num_str.bytes().filter(|b| b.is_ascii_digit()).collect();
    if digits.is_empty() {
        return BatchimKind::None;
    }

    let last = *digits.last().expect("non-empty digits");
    if last != b'0' {
        return digit_batchim(last);
    }

    // Trailing zero(s): check whether the number is zero ("0" -> 영) or a power-of-10 multiple.
    let trailing_zeros = digits.iter().rev().take_while(|&&b| b == b'0').count();
    if trailing_zeros == digits.len() {
        // Pure "0" -> 영 (ㅇ batchim).
        return BatchimKind::Consonant;
    }

    // Korean Sino-Korean magnitude place readings:
    // 1 zero -> 십 (ㅂ), 2 -> 백 (ㄱ), 3 -> 천 (ㄴ), 4..7 -> 만 (ㄴ),
    // 8..11 -> 억 (ㄱ), 12..15 -> 조 (no batchim!), 16+ -> 경 (ㅇ).
    match trailing_zeros {
        12..=15 => BatchimKind::None, // 조
        _ => BatchimKind::Consonant,  // 십, 백, 천, 만, 억, 경
    }
}

fn digit_batchim(digit: u8) -> BatchimKind {
    match digit {
        b'0' => BatchimKind::Consonant, // 영 (ㅇ)
        b'1' => BatchimKind::Rieul,     // 일 (ㄹ)
        b'2' => BatchimKind::None,      // 이
        b'3' => BatchimKind::Consonant, // 삼 (ㅁ)
        b'4' => BatchimKind::None,      // 사
        b'5' => BatchimKind::None,      // 오
        b'6' => BatchimKind::Consonant, // 육 (ㄱ)
        b'7' => BatchimKind::Rieul,     // 칠 (ㄹ)
        b'8' => BatchimKind::Rieul,     // 팔 (ㄹ)
        b'9' => BatchimKind::None,      // 구
        _ => BatchimKind::None,
    }
}

fn extract_trailing_ascii_word(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 && bytes[start - 1].is_ascii_alphabetic() {
        start -= 1;
    }
    &s[start..]
}

fn detect_english_batchim(word: &str) -> BatchimKind {
    if word.is_empty() {
        return BatchimKind::None;
    }

    let is_single_letter = word.len() == 1;
    let is_all_upper = word.bytes().all(|b| b.is_ascii_uppercase());
    let is_all_consonants = word.bytes().all(|b| {
        !matches!(
            b.to_ascii_lowercase(),
            b'a' | b'e' | b'i' | b'o' | b'u' | b'y'
        )
    });

    // Letter-by-letter acronym reading:
    // A(에이), B(비), C(씨), D(디), E(이), F(에프), G(지), H(에이치), I(아이), J(제이),
    // K(케이), L(엘 -> ㄹ), M(엠 -> ㅁ), N(엔 -> ㄴ), O(오), P(피), Q(큐), R(알 -> ㄹ),
    // S(에스), T(티), U(유), V(브이), W(더블유), X(엑스), Y(와이), Z(제트/지).
    if is_single_letter || is_all_upper || is_all_consonants {
        let last = word.as_bytes()[word.len() - 1].to_ascii_uppercase();
        return match last {
            b'L' | b'R' => BatchimKind::Rieul,
            b'M' | b'N' => BatchimKind::Consonant,
            _ => BatchimKind::None,
        };
    }

    // Pronounced English loanword phonetic heuristic (Korean loanword orthography).
    let lower = word.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();
    let is_vowel = |b: u8| matches!(b, b'a' | b'e' | b'i' | b'o' | b'u' | b'y');

    // "-le" after consonant -> "을/플/글/블" (ㄹ batchim, e.g., Google, Apple, Table, Oracle).
    if len >= 3 && bytes[len - 2] == b'l' && bytes[len - 1] == b'e' && !is_vowel(bytes[len - 3]) {
        return BatchimKind::Rieul;
    }

    let last = bytes[len - 1];
    match last {
        b'l' => BatchimKind::Rieul,            // Excel, Mail, Kernel
        b'm' | b'n' => BatchimKind::Consonant, // Python, System, Kotlin
        b'g' if len >= 2 && bytes[len - 2] == b'n' => BatchimKind::Consonant, // Spring, String
        b'k' | b'c' | b'p' | b'b' => {
            // Single final stop after vowel (Mac, App, Web, Book, Slack, Zip) -> batchim.
            if len >= 2 && (is_vowel(bytes[len - 2]) || (last == b'k' && bytes[len - 2] == b'c')) {
                BatchimKind::Consonant
            } else {
                BatchimKind::None
            }
        }
        _ => BatchimKind::None, // Rust, Docker, Java, Linux, Cloud, etc.
    }
}

// ---------------------------------------------------------------------------
// 2. Korean Number-to-Hangul & Formal Legal Hanja (갖은자) Converter
// ---------------------------------------------------------------------------

const HANGUL_DIGITS: [&str; 10] = ["", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
const HANGUL_SMALL_UNITS: [&str; 4] = ["", "십", "백", "천"];
const HANGUL_LARGE_UNITS: [&str; 6] = ["", "만", "억", "조", "경", "해"];

// Formal Korean legal/financial anti-forgery Hanja (갖은자 / 大字):
// 1=壹, 2=貳, 3=參, 4=四, 5=五, 6=陸, 7=七, 8=八, 9=九, 10=拾, 100=百, 1000=千, 10000=萬.
const HANJA_DIGITS: [&str; 10] = ["", "壹", "貳", "參", "四", "五", "陸", "七", "八", "九"];
const HANJA_SMALL_UNITS: [&str; 4] = ["", "拾", "百", "千"];
const HANJA_LARGE_UNITS: [&str; 6] = ["", "萬", "億", "兆", "京", "垓"];

/// Converts an integer into formal Korean Hangul numerals (retaining leading `일` before
/// `십`/`백`/`천` as required in legal contracts, financial statements, and official documents).
///
/// # Examples
/// - `number_to_korean(0)` → `"영"`
/// - `number_to_korean(12345678)` → `"일천이백삼십사만오천육백칠십팔"`
/// - `number_to_korean(1_230_000)` → `"일백이십삼만"`
pub fn number_to_korean(n: i64) -> String {
    convert_number_korean_impl(
        i128::from(n),
        &HANGUL_DIGITS,
        &HANGUL_SMALL_UNITS,
        &HANGUL_LARGE_UNITS,
        "영",
        "마이너스 ",
        false,
    )
}

/// Converts an integer into natural spoken Korean Hangul numerals (omitting redundant `일`
/// before `십`/`백`/`천` and leading `일만`).
///
/// # Examples
/// - `number_to_korean_natural(10)` → `"십"`
/// - `number_to_korean_natural(10000)` → `"만"`
/// - `number_to_korean_natural(12345)` → `"만이천삼백사십오"`
pub fn number_to_korean_natural(n: i64) -> String {
    convert_number_korean_impl(
        i128::from(n),
        &HANGUL_DIGITS,
        &HANGUL_SMALL_UNITS,
        &HANGUL_LARGE_UNITS,
        "영",
        "마이너스 ",
        true,
    )
}

/// Converts an integer into formal Korean legal Hanja (`갖은자`) numerals.
///
/// # Examples
/// - `number_to_korean_hanja(0)` → `"零"`
/// - `number_to_korean_hanja(12345)` → `"壹萬貳千參百四拾五"`
pub fn number_to_korean_hanja(n: i64) -> String {
    convert_number_korean_impl(
        i128::from(n),
        &HANJA_DIGITS,
        &HANJA_SMALL_UNITS,
        &HANJA_LARGE_UNITS,
        "零",
        "負",
        false,
    )
}

fn convert_number_korean_impl(
    n: i128,
    digits: &[&str; 10],
    small_units: &[&str; 4],
    large_units: &[&str; 6],
    zero_word: &str,
    minus_prefix: &str,
    omit_one: bool,
) -> String {
    if n == 0 {
        return zero_word.to_string();
    }

    let negative = n < 0;
    let mut abs_val = n.unsigned_abs();
    let mut groups: Vec<u16> = Vec::new();
    while abs_val > 0 {
        groups.push((abs_val % 10_000) as u16);
        abs_val /= 10_000;
    }

    let mut out = String::new();
    if negative {
        out.push_str(minus_prefix);
    }

    let top_group_idx = groups.len().saturating_sub(1);
    for (g_idx, &chunk) in groups.iter().enumerate().rev() {
        if chunk == 0 {
            continue;
        }
        let unit = large_units.get(g_idx).copied().unwrap_or("");
        // Natural Korean omits leading "일" on exact 1만 (top group only), but keeps 일억/일조.
        if omit_one && chunk == 1 && g_idx == 1 && g_idx == top_group_idx {
            out.push_str(unit);
            continue;
        }
        let d_vals = [
            ((chunk / 1000) % 10) as usize,
            ((chunk / 100) % 10) as usize,
            ((chunk / 10) % 10) as usize,
            (chunk % 10) as usize,
        ];
        for (pos, &d) in d_vals.iter().enumerate() {
            if d == 0 {
                continue;
            }
            let small_idx = 3 - pos; // 3=천, 2=백, 1=십, 0=""
            if !(omit_one && d == 1 && small_idx > 0) {
                out.push_str(digits[d]);
            }
            out.push_str(small_units[small_idx]);
        }
        out.push_str(unit);
    }

    out
}

/// Formats an integer Won amount with comma grouping (e.g. `1_230_000` → `"1,230,000"`).
pub fn format_commas_i64(n: i64) -> String {
    let neg = n < 0;
    let s = i128::from(n).unsigned_abs().to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Formats a KRW currency amount in formal Korean contract/invoice style:
/// `format_korean_currency(1_230_000)` → `"금 일백이십삼만원정 (₩1,230,000)"`.
pub fn format_korean_currency(amount: i64) -> String {
    let ko = number_to_korean(amount);
    if amount < 0 {
        let abs_commas = format_commas_i64(amount.saturating_abs());
        format!("금 {ko}원정 (-₩{abs_commas})")
    } else {
        let commas = format_commas_i64(amount);
        format!("금 {ko}원정 (₩{commas})")
    }
}

/// Formats a KRW currency amount in formal Korean legal Hanja (`갖은자`) style:
/// `format_korean_currency_hanja(1_230_000)` → `"金 壹百貳拾參萬원整 (₩1,230,000)"`.
pub fn format_korean_currency_hanja(amount: i64) -> String {
    let hj = number_to_korean_hanja(amount);
    if amount < 0 {
        let abs_commas = format_commas_i64(amount.saturating_abs());
        format!("金 {hj}원整 (-₩{abs_commas})")
    } else {
        let commas = format_commas_i64(amount);
        format!("金 {hj}원整 (₩{commas})")
    }
}

// ---------------------------------------------------------------------------
// 3. Auto-Correct & Typography Normalizer
// ---------------------------------------------------------------------------

/// Configuration flags for [`normalize_typography`] and [`normalize_document_typography`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypographyOptions {
    /// Convert straight quotes (`"..."`, `'...'`) into typographic curly quotes (`“...”`, `‘...’`).
    pub smart_quotes: bool,
    /// Convert `--` / `---` → `—` (em-dash) and `...` → `…` (ellipsis).
    pub dashes_and_ellipsis: bool,
    /// Map legacy Hancom PUA codepoints (`U+E000..=U+F8FF`) to standard Unicode and compose
    /// Hangul NFD Jamo sequences into canonical Unicode NFC syllables.
    pub hancom_pua_to_nfc: bool,
    /// Normalize spacing between Hangul syllables and Latin letters (`"한글Rust엔진"` → `"한글 Rust 엔진"`).
    pub hangul_latin_spacing: bool,
    /// When `hangul_latin_spacing` is enabled, keep Korean particles attached directly after
    /// Latin words/acronyms (`"PDF를"` stays `"PDF를"` instead of `"PDF 를"`).
    pub preserve_attached_josa: bool,
}

impl Default for TypographyOptions {
    fn default() -> Self {
        Self {
            smart_quotes: true,
            dashes_and_ellipsis: true,
            hancom_pua_to_nfc: true,
            hangul_latin_spacing: true,
            preserve_attached_josa: true,
        }
    }
}

/// Summary returned by [`normalize_document_typography`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypographyReport {
    pub runs_modified: usize,
    pub paragraphs_modified: usize,
    pub revision_after: u64,
}

/// Applies the configured Korean & typographic normalization passes to `input`.
pub fn normalize_typography(input: &str, opts: &TypographyOptions) -> String {
    let mut s = input.to_string();
    if opts.hancom_pua_to_nfc {
        s = normalize_hancom_pua_and_nfc(&s);
    }
    if opts.dashes_and_ellipsis {
        s = normalize_dashes_and_ellipsis(&s);
    }
    if opts.smart_quotes {
        s = convert_smart_quotes(&s);
    }
    if opts.hangul_latin_spacing {
        s = normalize_hangul_latin_spacing(&s, opts.preserve_attached_josa);
    }
    s
}

/// Converts ASCII straight quotes (`"`, `'`) to balanced typographic curly quotes
/// (`“...”`, `‘...’`), preserving intra-word English apostrophes (`don't` → `don’t`).
pub fn convert_smart_quotes(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);
    let mut double_open = false;
    let mut single_open = false;

    for (i, &ch) in chars.iter().enumerate() {
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();

        match ch {
            '"' => {
                let starts_quote = match prev {
                    None => true,
                    Some(p)
                        if p.is_whitespace()
                            || matches!(p, '(' | '[' | '{' | '—' | '–' | '‘' | '/') =>
                    {
                        true
                    }
                    _ => {
                        !double_open
                            && next.is_some_and(|n| !n.is_whitespace() && !is_closing_punct(n))
                    }
                };
                if starts_quote && !double_open {
                    out.push('“');
                    double_open = true;
                } else {
                    out.push('”');
                    double_open = false;
                }
            }
            '\'' => {
                // Intra-word apostrophe (e.g., don't, it's, Hancom's): closing right single quote.
                let is_apostrophe = prev.is_some_and(|p| p.is_alphanumeric())
                    && next.is_some_and(|n| n.is_alphanumeric());
                if is_apostrophe {
                    out.push('’');
                    continue;
                }
                let starts_quote = match prev {
                    None => true,
                    Some(p)
                        if p.is_whitespace()
                            || matches!(p, '(' | '[' | '{' | '—' | '–' | '“' | '/') =>
                    {
                        true
                    }
                    _ => {
                        !single_open
                            && next.is_some_and(|n| !n.is_whitespace() && !is_closing_punct(n))
                    }
                };
                if starts_quote && !single_open {
                    out.push('‘');
                    single_open = true;
                } else {
                    out.push('’');
                    single_open = false;
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

fn is_closing_punct(c: char) -> bool {
    matches!(c, ')' | ']' | '}' | '.' | ',' | ';' | ':' | '!' | '?')
}

/// Converts `...` → `…` (U+2026) and `---` / `--` → `—` (U+2014).
pub fn normalize_dashes_and_ellipsis(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '.' && i + 2 < chars.len() && chars[i + 1] == '.' && chars[i + 2] == '.' {
            out.push('…');
            i += 3;
        } else if chars[i] == '-' && i + 1 < chars.len() && chars[i + 1] == '-' {
            out.push('—');
            if i + 2 < chars.len() && chars[i + 2] == '-' {
                i += 3;
            } else {
                i += 2;
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// Maps common legacy Hancom Office PUA characters (`U+E000..=U+F8FF`) to standard Unicode
/// equivalents and canonically composes Hangul NFD Jamo sequences (`U+1100..U+11C2`) into
/// precomposed Unicode NFC Hangul syllables (`U+AC00..=U+D7A3`).
pub fn normalize_hancom_pua_and_nfc(input: &str) -> String {
    // Pass 1: Map legacy Hancom/Wingdings/Symbol PUA codepoints to standard Unicode.
    let mut mapped = String::with_capacity(input.len());
    for ch in input.chars() {
        match map_hancom_pua_char(ch) {
            Some(replacement) => mapped.push_str(replacement),
            None => mapped.push(ch),
        }
    }

    // Pass 2: Algorithmic Hangul NFD -> NFC composition (Unicode Standard 3.12).
    compose_hangul_nfc(&mapped)
}

fn map_hancom_pua_char(ch: char) -> Option<&'static str> {
    match ch as u32 {
        // Common Hancom / Wingdings / Symbol PUA bullets, arrows, boxes & dashes
        0xF020 => Some(" "),
        0xF02D => Some("-"),
        0xF06C | 0xF0B7 => Some("•"),
        0xF06E => Some("■"),
        0xF06F => Some("□"),
        0xF070 => Some("□"),
        0xF071 => Some("❑"),
        0xF075 => Some("◆"),
        0xF076 => Some("❖"),
        0xF077 => Some("◆"),
        0xF0A7 => Some("▪"),
        0xF0A8 => Some("▫"),
        0xF0B0 => Some("°"),
        0xF0B1 => Some("±"),
        0xF0B4 => Some("×"),
        0xF0B8 => Some("÷"),
        0xF0D8 => Some("➢"),
        0xF0E0 => Some("☞"),
        0xF0FC => Some("✓"),
        0xF0FD => Some("☒"),
        0xF0FE => Some("☑"),
        // Common HWP 2.x/3.x/5.0 PUA symbols & punctuation (U+E000..U+E0FF region)
        0xE0BC => Some("※"),
        0xE0BD => Some("•"),
        0xE0BE => Some("◦"),
        0xE0BF => Some("▪"),
        0xE0C0 => Some("▫"),
        0xE0C1 => Some("▶"),
        0xE0C2 => Some("▷"),
        0xE0C3 => Some("■"),
        0xE0C4 => Some("□"),
        0xE0C5 => Some("●"),
        0xE0C6 => Some("○"),
        0xE0C7 => Some("◆"),
        0xE0C8 => Some("◇"),
        0xE0C9 => Some("★"),
        0xE0CA => Some("☆"),
        0xE0CB => Some("→"),
        0xE0CC => Some("←"),
        0xE0CD => Some("↑"),
        0xE0CE => Some("↓"),
        // Hancom Old Hangul PUA compatibility (common modern equivalents)
        0xEBC0 => Some("ㆍ"),
        // Fullwidth space normalization for Hancom ideographic padding? Keep U+3000 intact,
        // only normalize Hancom PUA non-breaking/zero-width artifacts.
        0xF0A0 => Some(" "),
        _ => None,
    }
}

/// Composes Hangul NFD Jamo (`L + V` and `L + V + T`, plus `LV + T`) into canonical Unicode NFC
/// syllables (`U+AC00..=U+D7A3`) per Unicode Standard Section 3.12.
pub fn compose_hangul_nfc(input: &str) -> String {
    const S_BASE: u32 = 0xAC00;
    const L_BASE: u32 = 0x1100;
    const V_BASE: u32 = 0x1161;
    const T_BASE: u32 = 0x11A7;
    const L_COUNT: u32 = 19;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;
    const N_COUNT: u32 = V_COUNT * T_COUNT; // 588
    const S_COUNT: u32 = L_COUNT * N_COUNT; // 11172

    let mut out: Vec<char> = Vec::with_capacity(input.chars().count());
    for ch in input.chars() {
        let cp = ch as u32;
        if let Some(&prev) = out.last() {
            let prev_cp = prev as u32;
            // Case 1: L + V -> LV syllable
            if (L_BASE..L_BASE + L_COUNT).contains(&prev_cp)
                && (V_BASE..V_BASE + V_COUNT).contains(&cp)
            {
                let l_idx = prev_cp - L_BASE;
                let v_idx = cp - V_BASE;
                let composed = S_BASE + (l_idx * V_COUNT + v_idx) * T_COUNT;
                if let Some(syllable) = char::from_u32(composed) {
                    *out.last_mut().expect("non-empty") = syllable;
                    continue;
                }
            }
            // Case 2: LV syllable + T -> LVT syllable
            if (S_BASE..S_BASE + S_COUNT).contains(&prev_cp)
                && (prev_cp - S_BASE).is_multiple_of(T_COUNT)
                && (T_BASE + 1..T_BASE + T_COUNT).contains(&cp)
            {
                let t_idx = cp - T_BASE;
                if let Some(syllable) = char::from_u32(prev_cp + t_idx) {
                    *out.last_mut().expect("non-empty") = syllable;
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out.into_iter().collect()
}

/// Inserts a single space at Hangul↔Latin script boundaries (`"한글Rust엔진"` → `"한글 Rust 엔진"`).
/// When `preserve_attached_josa` is `true`, Korean particles directly attached to a Latin token
/// (e.g., `"PDF를"`, `"API는"`, `"URL로"`, `"Rust에서"`) remain attached without an extra space.
pub fn normalize_hangul_latin_spacing(input: &str, preserve_attached_josa: bool) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len() + 8);

    for i in 0..chars.len() {
        let cur = chars[i];
        out.push(cur);

        let Some(&next) = chars.get(i + 1) else {
            break;
        };

        // Hangul -> Latin: always insert space ("한글Rust" -> "한글 Rust").
        if is_hangul_syllable(cur) && next.is_ascii_alphabetic() {
            out.push(' ');
            continue;
        }

        // Latin -> Hangul: insert space unless the following Hangul segment is an attached Josa.
        if cur.is_ascii_alphabetic() && is_hangul_syllable(next) {
            if preserve_attached_josa && is_attached_josa_at(&chars, i + 1) {
                continue;
            }
            out.push(' ');
        }
    }
    out
}

fn is_hangul_syllable(ch: char) -> bool {
    matches!(ch as u32, 0xAC00..=0xD7A3)
}

fn is_attached_josa_at(chars: &[char], start: usize) -> bool {
    // Collect contiguous Hangul syllables starting at `start`.
    let mut end = start;
    while end < chars.len() && is_hangul_syllable(chars[end]) {
        end += 1;
    }
    let seg: String = chars[start..end].iter().collect();
    // Only treat as attached Josa if the entire Hangul run before whitespace/punctuation/EOF
    // is a recognized Korean particle/copula.
    matches!(
        seg.as_str(),
        "은" | "는"
            | "이"
            | "가"
            | "을"
            | "를"
            | "과"
            | "와"
            | "의"
            | "에"
            | "에서"
            | "에게"
            | "한테"
            | "로"
            | "으로"
            | "로서"
            | "으로서"
            | "로써"
            | "으로써"
            | "로부터"
            | "으로부터"
            | "도"
            | "만"
            | "까지"
            | "부터"
            | "보다"
            | "처럼"
            | "같이"
            | "마다"
            | "조차"
            | "마저"
            | "이나"
            | "나"
            | "이랑"
            | "랑"
            | "이다"
            | "다"
            | "입니다"
            | "이며"
            | "며"
            | "이면"
            | "면"
            | "이라"
            | "라"
            | "이란"
            | "란"
    )
}

/// Applies [`normalize_typography`] across all text runs in a [`DocumentCore`] inside a
/// **single atomic Undo transaction**. If no runs change, the undo stack and revision are untouched.
pub fn normalize_document_typography(
    core: &mut DocumentCore,
    opts: &TypographyOptions,
) -> Result<TypographyReport> {
    let mut runs_modified = 0usize;
    let mut paragraphs_modified = 0usize;

    // Preview whether anything actually changes before pushing an undo frame.
    let mut probe = core.document().clone();
    for sec in &mut probe.sections {
        normalize_paragraphs_in_place(
            &mut sec.paragraphs,
            opts,
            &mut runs_modified,
            &mut paragraphs_modified,
        );
        for h in &mut sec.headers {
            normalize_paragraphs_in_place(
                &mut h.paragraphs,
                opts,
                &mut runs_modified,
                &mut paragraphs_modified,
            );
        }
        for f in &mut sec.footers {
            normalize_paragraphs_in_place(
                &mut f.paragraphs,
                opts,
                &mut runs_modified,
                &mut paragraphs_modified,
            );
        }
        for mp in &mut sec.master_pages {
            normalize_paragraphs_in_place(
                &mut mp.paragraphs,
                opts,
                &mut runs_modified,
                &mut paragraphs_modified,
            );
        }
    }

    if runs_modified == 0 {
        return Ok(TypographyReport {
            runs_modified: 0,
            paragraphs_modified: 0,
            revision_after: core.revision(),
        });
    }

    commit_editing_mutation(core, "NormalizeTypography", DirtyRegion::Full, |doc| {
        *doc = probe;
        Ok(())
    })?;

    Ok(TypographyReport {
        runs_modified,
        paragraphs_modified,
        revision_after: core.revision(),
    })
}

fn normalize_paragraphs_in_place(
    paragraphs: &mut [Paragraph],
    opts: &TypographyOptions,
    runs_modified: &mut usize,
    paragraphs_modified: &mut usize,
) {
    for para in paragraphs {
        let mut para_changed = false;
        for run in &mut para.runs {
            if run.control.is_none() && !run.text.is_empty() {
                let normalized = normalize_typography(&run.text, opts);
                if normalized != run.text {
                    run.text = normalized;
                    *runs_modified += 1;
                    para_changed = true;
                }
            }
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Table(t) => {
                        for row in &mut t.rows {
                            for cell in &mut row.cells {
                                normalize_paragraphs_in_place(
                                    &mut cell.paragraphs,
                                    opts,
                                    runs_modified,
                                    paragraphs_modified,
                                );
                            }
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        normalize_paragraphs_in_place(
                            &mut fn_obj.paragraphs,
                            opts,
                            runs_modified,
                            paragraphs_modified,
                        );
                    }
                    InlineControl::TextBox(tb) => {
                        normalize_paragraphs_in_place(
                            &mut tb.paragraphs,
                            opts,
                            runs_modified,
                            paragraphs_modified,
                        );
                    }
                    InlineControl::Shape(sh) => {
                        normalize_paragraphs_in_place(
                            &mut sh.paragraphs,
                            opts,
                            runs_modified,
                            paragraphs_modified,
                        );
                    }
                    _ => {}
                }
            }
        }
        if para_changed {
            para.line_segs.clear();
            *paragraphs_modified += 1;
        }
    }
}

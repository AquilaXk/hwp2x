//! Full UAX #29 Unicode Word & Sentence Segmentation (WB1–WB16, SB1–SB11).
//!
//! Provides:
//! - Complete UAX #29 Word Boundary segmentation (WB1–WB16 + WB999) supporting Latin
//!   contractions (`don't`), decimals/thousands (`3.14`, `1,000`), Hebrew quotes, Katakana
//!   runs, Hangul eojeols, CJK ideographs, ZWJ emoji sequences (`👨‍👩‍👧`), and Regional
//!   Indicator flag pairs (`🇰🇷🇺🇸`).
//! - Double-click selection range resolver (`double_click_word_range`) and document word counter
//!   (`count_words`).
//! - Korean eojeol (`어절`) stem + particle (`조사`) splitter (`segment_korean_eojeol`) with
//!   batchim (`받침`) phonological validation.
//! - Complete UAX #29 Sentence Boundary segmentation (SB1–SB11 + SB998) with optional
//!   abbreviation suppression (`Dr.`, `Mr.`, `e.g.`, `i.e.`, `etc.`, `Fig.`, `No.`, etc.).

use crate::renderer::typeset::uax::tables::{SentenceBreakClass, WordBreakClass, char_props};
use std::ops::Range;

// ============================================================================
// Word Segmentation (UAX #29 WB1–WB16)
// ============================================================================

/// Semantic category of a segmented UAX #29 word slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WordKind {
    /// Alphabetic / Hangul word (including contractions like `don't`).
    Word,
    /// Numeric token (including decimals and thousands separators like `3.14`, `1,000`).
    Number,
    /// Single CJK Han ideograph or Hiragana character.
    Ideograph,
    /// Katakana word run.
    Katakana,
    /// Emoji, ZWJ emoji sequence, or Regional Indicator flag pair.
    Emoji,
    /// Horizontal whitespace (`SP`, `U+3000`, etc.).
    Whitespace,
    /// Line break (`\r\n`, `\n`, `\r`, `LS`, `PS`).
    Newline,
    /// Punctuation or other non-word symbol.
    Punctuation,
}

impl WordKind {
    /// True if this segment counts as a lexical word in document word counts.
    #[inline]
    pub const fn is_countable_word(self) -> bool {
        matches!(
            self,
            Self::Word | Self::Number | Self::Ideograph | Self::Katakana | Self::Emoji
        )
    }
}

/// A segmented word slice produced by UAX #29 word boundary analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordSegment<'a> {
    pub text: &'a str,
    pub byte_range: Range<usize>,
    pub char_range: Range<usize>,
    pub kind: WordKind,
}

#[derive(Debug, Clone, Copy)]
struct WbItem {
    byte_offset: usize,
    char_offset: usize,
    ch: char,
    raw: WordBreakClass,
    wb4_absorbed: bool,
    is_ext_picto: bool,
    is_cjk_ideograph: bool,
}

fn prepare_wb_items(text: &str) -> Vec<WbItem> {
    let mut items = Vec::with_capacity(text.len());
    for (char_offset, (byte_offset, ch)) in text.char_indices().enumerate() {
        let p = char_props(ch);
        let raw = p.word_break();
        let wb4_absorbed = matches!(
            raw,
            WordBreakClass::Extend | WordBreakClass::Format | WordBreakClass::ZWJ
        ) && items
            .last()
            .is_some_and(|prev: &WbItem| !prev.raw.is_newline_like());

        items.push(WbItem {
            byte_offset,
            char_offset,
            ch,
            raw,
            wb4_absorbed,
            is_ext_picto: p.is_extended_pictographic(),
            is_cjk_ideograph: p.is_cjk_ideograph(),
        });
    }
    items
}

#[inline]
fn wb_prev_base(items: &[WbItem], mut idx: usize) -> usize {
    while idx > 0 && items[idx].wb4_absorbed {
        idx -= 1;
    }
    idx
}

#[inline]
fn wb_prev_non_absorbed(items: &[WbItem], idx: usize) -> Option<usize> {
    if idx == 0 {
        return None;
    }
    let b = wb_prev_base(items, idx - 1);
    if items[b].wb4_absorbed { None } else { Some(b) }
}

#[inline]
fn wb_next_non_absorbed(items: &[WbItem], mut idx: usize) -> Option<usize> {
    while idx < items.len() {
        if !items[idx].wb4_absorbed {
            return Some(idx);
        }
        idx += 1;
    }
    None
}

fn count_preceding_wb_ri(items: &[WbItem], base_idx: usize) -> usize {
    let mut count = 0usize;
    let mut cur = Some(base_idx);
    while let Some(idx) = cur {
        if items[idx].raw == WordBreakClass::RegionalIndicator {
            count += 1;
            cur = wb_prev_non_absorbed(items, idx);
        } else {
            break;
        }
    }
    count
}

/// Evaluate whether there is a UAX #29 word boundary strictly before `items[i]` (`1..items.len()`).
fn is_word_boundary(items: &[WbItem], i: usize) -> bool {
    use WordBreakClass::*;

    let prev = items[i - 1];
    let next = items[i];

    // WB3: CR × LF
    if prev.raw == CR && next.raw == LF {
        return false;
    }
    // WB3a: (Newline | CR | LF) ÷
    if prev.raw.is_newline_like() {
        return true;
    }
    // WB3b: ÷ (Newline | CR | LF)
    if next.raw.is_newline_like() {
        return true;
    }
    // WB3c: ZWJ × \p{Extended_Pictographic}
    if prev.raw == ZWJ && next.is_ext_picto {
        return false;
    }
    // WB3d: WSegSpace × WSegSpace
    if prev.raw == WSegSpace && next.raw == WSegSpace {
        return false;
    }
    // WB4: X (Extend | Format | ZWJ)* -> X
    if next.wb4_absorbed {
        return false;
    }

    let left_idx = wb_prev_base(items, i - 1);
    let left = items[left_idx].raw;
    let right = next.raw;

    // WB5: AHLetter × AHLetter
    if left.is_ah_letter() && right.is_ah_letter() {
        return false;
    }

    let left2 = wb_prev_non_absorbed(items, left_idx).map(|idx| items[idx].raw);
    let right2 = wb_next_non_absorbed(items, i + 1).map(|idx| items[idx].raw);

    // WB6: AHLetter × (MidLetter | MidNumLetQ) AHLetter
    if left.is_ah_letter()
        && (right == MidLetter || right.is_mid_num_let_q())
        && right2.is_some_and(WordBreakClass::is_ah_letter)
    {
        return false;
    }
    // WB7: AHLetter (MidLetter | MidNumLetQ) × AHLetter
    if left2.is_some_and(WordBreakClass::is_ah_letter)
        && (left == MidLetter || left.is_mid_num_let_q())
        && right.is_ah_letter()
    {
        return false;
    }
    // WB7a: Hebrew_Letter × Single_Quote
    if left == HebrewLetter && right == SingleQuote {
        return false;
    }
    // WB7b: Hebrew_Letter × Double_Quote Hebrew_Letter
    if left == HebrewLetter && right == DoubleQuote && right2 == Some(HebrewLetter) {
        return false;
    }
    // WB7c: Hebrew_Letter Double_Quote × Hebrew_Letter
    if left2 == Some(HebrewLetter) && left == DoubleQuote && right == HebrewLetter {
        return false;
    }
    // WB8: Numeric × Numeric
    if left == Numeric && right == Numeric {
        return false;
    }
    // WB9: AHLetter × Numeric
    if left.is_ah_letter() && right == Numeric {
        return false;
    }
    // WB10: Numeric × AHLetter
    if left == Numeric && right.is_ah_letter() {
        return false;
    }
    // WB11: Numeric (MidNum | MidNumLetQ) × Numeric
    if left2 == Some(Numeric) && (left == MidNum || left.is_mid_num_let_q()) && right == Numeric {
        return false;
    }
    // WB12: Numeric × (MidNum | MidNumLetQ) Numeric
    if left == Numeric && (right == MidNum || right.is_mid_num_let_q()) && right2 == Some(Numeric) {
        return false;
    }
    // WB13: Katakana × Katakana
    if left == Katakana && right == Katakana {
        return false;
    }
    // WB13a: (AHLetter | Numeric | Katakana | ExtendNumLet) × ExtendNumLet
    if matches!(
        left,
        ALetter | HebrewLetter | Numeric | Katakana | ExtendNumLet
    ) && right == ExtendNumLet
    {
        return false;
    }
    // WB13b: ExtendNumLet × (AHLetter | Numeric | Katakana)
    if left == ExtendNumLet && matches!(right, ALetter | HebrewLetter | Numeric | Katakana) {
        return false;
    }
    // WB15 & WB16: sot (RI RI)* RI × RI; [^RI] (RI RI)* RI × RI
    if left == RegionalIndicator && right == RegionalIndicator {
        let count = count_preceding_wb_ri(items, left_idx);
        if count % 2 == 1 {
            return false;
        }
    }

    // WB999: Any ÷ Any
    true
}

fn classify_word_segment(items: &[WbItem]) -> WordKind {
    if items.is_empty() {
        return WordKind::Punctuation;
    }
    let first = items[0];
    if first.raw.is_newline_like() {
        return WordKind::Newline;
    }
    if first.raw == WordBreakClass::WSegSpace || items.iter().all(|it| it.ch.is_whitespace()) {
        return WordKind::Whitespace;
    }
    if first.raw == WordBreakClass::RegionalIndicator || items.iter().any(|it| it.is_ext_picto) {
        return WordKind::Emoji;
    }
    if items.iter().any(|it| it.raw == WordBreakClass::Katakana) {
        return WordKind::Katakana;
    }
    let has_letter = items.iter().any(|it| it.raw.is_ah_letter());
    let has_num = items.iter().any(|it| it.raw == WordBreakClass::Numeric);
    if has_letter {
        return WordKind::Word;
    }
    if has_num {
        return WordKind::Number;
    }
    if items
        .iter()
        .any(|it| it.is_cjk_ideograph || matches!(it.ch as u32, 0x3041..=0x3096))
    {
        return WordKind::Ideograph;
    }
    WordKind::Punctuation
}

/// Return all UAX #29 word boundary UTF-8 byte offsets (including `0` for WB1 and `text.len()` for WB2).
pub fn word_boundaries(text: &str) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let items = prepare_wb_items(text);
    let mut bounds = Vec::with_capacity(items.len() / 2 + 2);
    bounds.push(0); // WB1
    for i in 1..items.len() {
        if is_word_boundary(&items, i) {
            bounds.push(items[i].byte_offset);
        }
    }
    bounds.push(text.len()); // WB2
    bounds
}

/// Segment `text` into typed [`WordSegment`]s per UAX #29 (WB1–WB16).
pub fn segment_words(text: &str) -> Vec<WordSegment<'_>> {
    if text.is_empty() {
        return Vec::new();
    }
    let items = prepare_wb_items(text);
    let mut out = Vec::new();
    let mut seg_start = 0usize;

    for i in 1..=items.len() {
        if i == items.len() || is_word_boundary(&items, i) {
            let byte_start = items[seg_start].byte_offset;
            let byte_end = if i < items.len() {
                items[i].byte_offset
            } else {
                text.len()
            };
            let char_start = items[seg_start].char_offset;
            let char_end = if i < items.len() {
                items[i].char_offset
            } else {
                items.len()
            };
            let kind = classify_word_segment(&items[seg_start..i]);
            out.push(WordSegment {
                text: &text[byte_start..byte_end],
                byte_range: byte_start..byte_end,
                char_range: char_start..char_end,
                kind,
            });
            seg_start = i;
        }
    }
    out
}

/// Count lexical words in `text` (letters, Hangul eojeols, numbers, CJK ideographs, katakana, emojis),
/// excluding pure whitespace, newlines, and standalone punctuation.
pub fn count_words(text: &str) -> usize {
    segment_words(text)
        .into_iter()
        .filter(|seg| seg.kind.is_countable_word())
        .count()
}

/// Resolve the `(start_char, end_char)` selection span for a double-click at `char_offset`.
///
/// Matches standard editor/word-processor semantics: selects the UAX #29 word segment containing
/// `char_offset` (or the final segment if `char_offset` is at the end of `text`).
pub fn double_click_word_range(text: &str, char_offset: usize) -> Range<usize> {
    let segs = segment_words(text);
    if segs.is_empty() {
        return 0..0;
    }
    for seg in &segs {
        if char_offset >= seg.char_range.start && char_offset < seg.char_range.end {
            return seg.char_range.clone();
        }
    }
    segs.last().map_or(0..0, |s| s.char_range.clone())
}

// ============================================================================
// Korean Eojeol (`어절`) & Particle (`조사`) Splitting
// ============================================================================

/// Result of decomposing a Korean eojeol (`어절`) into its stem and optional particle (`조사`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KoreanEojeolSplit<'a> {
    /// Lexical stem (체언/어간).
    pub stem: &'a str,
    /// Detached Korean particle (`조사`), if matched with valid batchim agreement.
    pub particle: Option<&'a str>,
}

/// Batchim (`받침` / final consonant) requirement for a Korean particle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BatchimReq {
    /// Allowed after any Hangul syllable.
    Any,
    /// Requires a final consonant (종성 != 0), e.g., `은`, `이`, `을`, `과`, `으로`.
    WithBatchim,
    /// Requires no final consonant (종성 == 0), e.g., `는`, `가`, `를`, `와`, `로` (note `로` also follows ㄹ!).
    WithoutBatchim,
    /// `로`: valid after open syllable OR `ㄹ` batchim (jongseong == 8).
    WithoutBatchimOrRieul,
}

const KOREAN_PARTICLES: &[(&str, BatchimReq)] = &[
    // 3-syllable particles
    ("에서는", BatchimReq::Any),
    ("에게서", BatchimReq::Any),
    ("으로는", BatchimReq::WithBatchim),
    ("이라도", BatchimReq::WithBatchim),
    ("로부터", BatchimReq::WithoutBatchimOrRieul),
    // 2-syllable particles
    ("에서", BatchimReq::Any),
    ("에게", BatchimReq::Any),
    ("으로", BatchimReq::WithBatchim),
    ("까지", BatchimReq::Any),
    ("부터", BatchimReq::Any),
    ("처럼", BatchimReq::Any),
    ("보다", BatchimReq::Any),
    ("마다", BatchimReq::Any),
    ("밖에", BatchimReq::Any),
    ("께서", BatchimReq::Any),
    ("한테", BatchimReq::Any),
    ("하고", BatchimReq::Any),
    ("이나", BatchimReq::WithBatchim),
    ("라도", BatchimReq::WithoutBatchim),
    ("이며", BatchimReq::WithBatchim),
    ("에는", BatchimReq::Any),
    ("에도", BatchimReq::Any),
    ("로만", BatchimReq::WithoutBatchimOrRieul),
    // 1-syllable particles
    ("은", BatchimReq::WithBatchim),
    ("는", BatchimReq::WithoutBatchim),
    ("이", BatchimReq::WithBatchim),
    ("가", BatchimReq::WithoutBatchim),
    ("을", BatchimReq::WithBatchim),
    ("를", BatchimReq::WithoutBatchim),
    ("과", BatchimReq::WithBatchim),
    ("와", BatchimReq::WithoutBatchim),
    ("의", BatchimReq::Any),
    ("에", BatchimReq::Any),
    ("로", BatchimReq::WithoutBatchimOrRieul),
    ("도", BatchimReq::Any),
    ("만", BatchimReq::Any),
    ("께", BatchimReq::Any),
];

#[inline]
fn hangul_jongseong(ch: char) -> Option<u32> {
    let cp = ch as u32;
    if (0xAC00..=0xD7A3).contains(&cp) {
        Some((cp - 0xAC00) % 28)
    } else {
        None
    }
}

/// Split a Korean Hangul eojeol (`어절`) into `(stem, Option<particle>)` honoring Korean
/// phonological batchim (`받침`) rules (e.g., `"대한민국은"` -> `("대한민국", Some("은"))`,
/// `"학교에서"` -> `("학교", Some("에서"))`, `"서울로"` -> `("서울", Some("로"))`).
///
/// Requires the stem to contain at least 1 character (and at least 2 syllables when detaching
/// a 1-syllable particle unless the stem is a single Hangul noun with unambiguous 2+ char particle).
pub fn segment_korean_eojeol(eojeol: &str) -> KoreanEojeolSplit<'_> {
    let total_chars = eojeol.chars().count();
    if total_chars < 2 {
        return KoreanEojeolSplit {
            stem: eojeol,
            particle: None,
        };
    }

    for &(particle, req) in KOREAN_PARTICLES {
        if let Some(stem) = eojeol.strip_suffix(particle) {
            let stem_chars = stem.chars().count();
            let particle_chars = particle.chars().count();
            // Avoid over-splitting 2-syllable nouns on 1-char particles unless stem >= 2 chars
            // or particle is 2+ chars (e.g. "집에서" -> "집" + "에서").
            if stem_chars == 0 || (particle_chars == 1 && stem_chars < 2) {
                continue;
            }
            let Some(last_ch) = stem.chars().next_back() else {
                continue;
            };
            let Some(jong) = hangul_jongseong(last_ch) else {
                // Allow particles attached to Latin/digits/Hanja stems (e.g., "HWP에서", "3은")
                if req == BatchimReq::Any || last_ch.is_ascii_alphanumeric() {
                    return KoreanEojeolSplit {
                        stem,
                        particle: Some(particle),
                    };
                }
                continue;
            };

            let batchim_ok = match req {
                BatchimReq::Any => true,
                // Note: `으로` is NOT used after `ㄹ` (jong == 8); `로` is used instead
                BatchimReq::WithBatchim => {
                    if particle.starts_with("으로") {
                        jong != 0 && jong != 8
                    } else {
                        jong != 0
                    }
                }
                BatchimReq::WithoutBatchim => jong == 0,
                BatchimReq::WithoutBatchimOrRieul => jong == 0 || jong == 8,
            };

            if batchim_ok {
                return KoreanEojeolSplit {
                    stem,
                    particle: Some(particle),
                };
            }
        }
    }

    KoreanEojeolSplit {
        stem: eojeol,
        particle: None,
    }
}

// ============================================================================
// Sentence Segmentation (UAX #29 SB1–SB11) + Abbreviation Suppression
// ============================================================================

/// Configuration for UAX #29 sentence segmentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SentenceBreakConfig {
    /// Suppress false sentence breaks after common abbreviations (`Dr.`, `Mr.`, `e.g.`, `Fig.`, etc.).
    pub suppress_abbreviations: bool,
}

impl Default for SentenceBreakConfig {
    fn default() -> Self {
        Self {
            suppress_abbreviations: true,
        }
    }
}

impl SentenceBreakConfig {
    /// Pure Unicode UAX #29 SB1–SB11 without dictionary abbreviation suppression.
    pub const fn strict_uax29() -> Self {
        Self {
            suppress_abbreviations: false,
        }
    }
}

/// A segmented sentence slice produced by UAX #29 sentence boundary analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentenceSegment<'a> {
    pub text: &'a str,
    pub byte_range: Range<usize>,
    pub char_range: Range<usize>,
}

const COMMON_ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "prof", "sr", "jr", "st", "rev", "gen", "col", "lt", "sgt", "capt",
    "inc", "ltd", "corp", "co", "vs", "etc", "fig", "no", "vol", "pp", "ch", "sec", "art", "dept",
    "approx", "est", "min", "max", "jan", "feb", "mar", "apr", "jun", "jul", "aug", "sep", "sept",
    "oct", "nov", "dec", "mon", "tue", "wed", "thu", "fri", "sat", "sun", "e.g", "i.e", "cf", "al",
    "ph.d", "m.d", "b.a", "m.a", "u.s", "u.k",
];

#[derive(Debug, Clone, Copy)]
struct SbItem {
    byte_offset: usize,
    char_offset: usize,
    ch: char,
    raw: SentenceBreakClass,
    sb5_absorbed: bool,
}

fn prepare_sb_items(text: &str) -> Vec<SbItem> {
    let mut items = Vec::with_capacity(text.len());
    for (char_offset, (byte_offset, ch)) in text.char_indices().enumerate() {
        let raw = char_props(ch).sentence_break();
        let sb5_absorbed = matches!(raw, SentenceBreakClass::Extend | SentenceBreakClass::Format)
            && items
                .last()
                .is_some_and(|prev: &SbItem| !prev.raw.is_para_sep());
        items.push(SbItem {
            byte_offset,
            char_offset,
            ch,
            raw,
            sb5_absorbed,
        });
    }
    items
}

#[inline]
fn sb_prev_base(items: &[SbItem], mut idx: usize) -> usize {
    while idx > 0 && items[idx].sb5_absorbed {
        idx -= 1;
    }
    idx
}

#[inline]
fn sb_prev_non_absorbed(items: &[SbItem], idx: usize) -> Option<usize> {
    if idx == 0 {
        return None;
    }
    let b = sb_prev_base(items, idx - 1);
    if items[b].sb5_absorbed { None } else { Some(b) }
}

/// Match `(STerm | ATerm) Close* Sp*` ending at `idx`.
/// Returns `Some((term_idx, term_class, saw_sp))` if matched.
fn match_term_close_sp(items: &[SbItem], idx: usize) -> Option<(usize, SentenceBreakClass, bool)> {
    use SentenceBreakClass::*;
    let mut cur = sb_prev_base(items, idx);
    let mut saw_sp = false;

    while items[cur].raw == Sp {
        saw_sp = true;
        cur = sb_prev_non_absorbed(items, cur)?;
    }
    while items[cur].raw == Close {
        cur = sb_prev_non_absorbed(items, cur)?;
    }
    if items[cur].raw.is_term() {
        Some((cur, items[cur].raw, saw_sp))
    } else {
        None
    }
}

/// Check if the `ATerm` at `aterm_idx` terminates a known abbreviation (e.g., `Dr.`, `e.g.`, `Fig.`).
fn is_abbreviation_at(text: &str, items: &[SbItem], aterm_idx: usize) -> bool {
    if items[aterm_idx].ch != '.' {
        return false;
    }
    let end_byte = items[aterm_idx].byte_offset;
    let mut start_idx = aterm_idx;
    while start_idx > 0 {
        let prev_ch = items[start_idx - 1].ch;
        if prev_ch.is_ascii_alphabetic() || prev_ch == '.' {
            start_idx -= 1;
        } else {
            break;
        }
    }
    let start_byte = items[start_idx].byte_offset;
    if start_byte >= end_byte {
        return false;
    }
    let token = &text[start_byte..end_byte];
    let lower = token.to_ascii_lowercase();
    if COMMON_ABBREVIATIONS.contains(&lower.as_str()) {
        return true;
    }
    // Single uppercase initial like "J. Smith"
    if token.len() == 1 && token.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
        return true;
    }
    false
}

/// Evaluate whether there is a UAX #29 sentence boundary strictly before `items[i]` (`1..items.len()`).
fn is_sentence_boundary(
    text: &str,
    items: &[SbItem],
    i: usize,
    config: &SentenceBreakConfig,
) -> bool {
    use SentenceBreakClass::*;

    let prev = items[i - 1];
    let next = items[i];

    // SB3: CR × LF
    if prev.raw == CR && next.raw == LF {
        return false;
    }
    // SB4: (Sep | CR | LF) ÷
    if prev.raw.is_para_sep() {
        return true;
    }
    // SB5: Ignore Extend and Format
    if next.sb5_absorbed {
        return false;
    }

    let left_idx = sb_prev_base(items, i - 1);
    let left = items[left_idx].raw;
    let right = next.raw;

    // SB6: ATerm × Numeric
    if left == ATerm && right == Numeric {
        return false;
    }
    // SB7: (Upper | Lower) ATerm × Upper
    if left == ATerm
        && right == Upper
        && let Some(l2) = sb_prev_non_absorbed(items, left_idx)
        && matches!(items[l2].raw, Upper | Lower)
    {
        return false;
    }

    // Check `(STerm | ATerm) Close* Sp*` ending at `left_idx`
    if let Some((term_idx, term_cls, saw_sp)) = match_term_close_sp(items, left_idx) {
        // SB8: ATerm Close* Sp* × (¬(OLetter | Upper | Lower | Sep | CR | LF | STerm | ATerm))* Lower
        if term_cls == ATerm {
            let mut k = i;
            while k < items.len() {
                if items[k].sb5_absorbed {
                    k += 1;
                    continue;
                }
                match items[k].raw {
                    Lower => return false,
                    OLetter | Upper | Sep | CR | LF | STerm | ATerm => break,
                    _ => k += 1,
                }
            }
        }

        // SB8a: (STerm | ATerm) Close* Sp* × (SContinue | STerm | ATerm)
        if matches!(right, SContinue | STerm | ATerm) {
            return false;
        }
        // SB9: (STerm | ATerm) Close* × (Close | Sp | Sep | CR | LF)
        if !saw_sp && matches!(right, Close | Sp | Sep | CR | LF) {
            return false;
        }
        // SB10: (STerm | ATerm) Close* Sp* × (Sp | Sep | CR | LF)
        if matches!(right, Sp | Sep | CR | LF) {
            return false;
        }
        // Optional abbreviation suppression before SB11
        if config.suppress_abbreviations
            && term_cls == ATerm
            && !right.is_para_sep()
            && is_abbreviation_at(text, items, term_idx)
        {
            return false;
        }
        // SB11: (STerm | ATerm) Close* Sp* (Sep | CR | LF)? ÷
        return true;
    }

    // SB998: Any × Any
    false
}

/// Return UAX #29 sentence boundary UTF-8 byte offsets (with default abbreviation suppression).
pub fn sentence_boundaries(text: &str) -> Vec<usize> {
    sentence_boundaries_with_config(text, &SentenceBreakConfig::default())
}

/// Return strict UAX #29 sentence boundary UTF-8 byte offsets (pure SB1–SB11).
pub fn sentence_boundaries_strict(text: &str) -> Vec<usize> {
    sentence_boundaries_with_config(text, &SentenceBreakConfig::strict_uax29())
}

/// Return UAX #29 sentence boundary UTF-8 byte offsets under `config`.
pub fn sentence_boundaries_with_config(text: &str, config: &SentenceBreakConfig) -> Vec<usize> {
    if text.is_empty() {
        return Vec::new();
    }
    let items = prepare_sb_items(text);
    let mut bounds = Vec::new();
    bounds.push(0); // SB1
    for i in 1..items.len() {
        if is_sentence_boundary(text, &items, i, config) {
            bounds.push(items[i].byte_offset);
        }
    }
    bounds.push(text.len()); // SB2
    bounds
}

/// Segment `text` into [`SentenceSegment`] slices under `config`.
pub fn segment_sentences_with_config<'a>(
    text: &'a str,
    config: &SentenceBreakConfig,
) -> Vec<SentenceSegment<'a>> {
    if text.is_empty() {
        return Vec::new();
    }
    let items = prepare_sb_items(text);
    let mut out = Vec::new();
    let mut seg_start = 0usize;

    for i in 1..=items.len() {
        if i == items.len() || is_sentence_boundary(text, &items, i, config) {
            let byte_start = items[seg_start].byte_offset;
            let byte_end = if i < items.len() {
                items[i].byte_offset
            } else {
                text.len()
            };
            let char_start = items[seg_start].char_offset;
            let char_end = if i < items.len() {
                items[i].char_offset
            } else {
                items.len()
            };
            out.push(SentenceSegment {
                text: &text[byte_start..byte_end],
                byte_range: byte_start..byte_end,
                char_range: char_start..char_end,
            });
            seg_start = i;
        }
    }
    out
}

/// Segment `text` into sentences with default abbreviation suppression enabled.
pub fn segment_sentences(text: &str) -> Vec<SentenceSegment<'_>> {
    segment_sentences_with_config(text, &SentenceBreakConfig::default())
}

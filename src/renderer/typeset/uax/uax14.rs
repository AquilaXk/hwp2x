//! Full UAX #14 Unicode Line Breaking Algorithm (LB1–LB31) + Pairwise Break Matrix
//! + Hancom `BreakLatinWord` / `BreakNonLatinWord` & URL-Aware Tailoring.
//!
//! Implements:
//! - Complete 43×43 compile-time pairwise break action matrix (`PAIR_TABLE`) covering
//!   `Mandatory`, `Direct`, `Indirect`, and `Prohibited` break actions.
//! - Full contextual LB1–LB31 rule engine including combining marks (LB9/LB10),
//!   space-skipping prohibitions (LB8, LB14–LB17), word-initial hyphen (LB20a),
//!   Hebrew+Hyphen (LB21a), extended numeric sequences (LB25), Korean Jamo/Syllable
//!   composition (LB26/LB27), non-East-Asian parenthesis rules (LB30), Regional Indicator
//!   flag pairs (LB30a), and Emoji Base+Modifier / ZWJ sequences (LB8a/LB30b).
//! - Hancom `BreakLatinWord` (`KeepWord` / `Hyphenation` / `BreakWord`) and
//!   `BreakNonLatinWord` (`Word` / `Char`) integration, plus URL-aware line-break points.

use crate::model::{BreakLatinWord, BreakNonLatinWord, ParaShape};
use crate::renderer::typeset::uax::tables::{EastAsianWidth, LineBreakClass, char_props};

/// Pairwise line-break action stored in the 43×43 UAX #14 pair table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PairBreakAction {
    /// Mandatory break (`!`): unconditional line break.
    Mandatory = 0,
    /// Direct break (`_`): break allowed even without intervening spaces (`SP`).
    Direct = 1,
    /// Indirect break (`%`): break allowed only if one or more spaces (`SP`) intervene.
    Indirect = 2,
    /// Prohibited break (`^` / `×`): break prohibited even across intervening spaces.
    Prohibited = 3,
}

/// Resolved line-break decision at a specific boundary in a string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineBreakOpportunity {
    /// Mandatory break (e.g., after `\n`, `\r`, `\r\n`, `BK`, `NL`, or end-of-text LB3).
    Mandatory,
    /// Allowed break opportunity (soft wrap candidate).
    Allowed,
    /// Prohibited break (do not wrap here).
    Prohibited,
}

impl LineBreakOpportunity {
    #[inline]
    pub const fn is_break_allowed(self) -> bool {
        matches!(self, Self::Mandatory | Self::Allowed)
    }

    #[inline]
    pub const fn is_mandatory(self) -> bool {
        matches!(self, Self::Mandatory)
    }
}

/// A single evaluated boundary between characters (or at end-of-text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBreakPoint {
    /// UTF-8 byte offset in the input string (`1..=text.len()`).
    pub byte_offset: usize,
    /// Unicode scalar value index (`1..=char_count`).
    pub char_offset: usize,
    /// Break decision (`Mandatory`, `Allowed`, or `Prohibited`).
    pub opportunity: LineBreakOpportunity,
    /// The governing UAX #14 or Hancom tailoring rule identifier (e.g. `"LB5"`, `"LB25"`, `"LB31"`).
    pub rule: &'static str,
}

/// Configuration for UAX #14 line breaking with optional Hancom & URL tailoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uax14Config {
    /// Latin word-wrapping mode (`KeepWord`, `Hyphenation`, `BreakWord`).
    pub break_latin_word: BreakLatinWord,
    /// Non-Latin (Hangul/CJK) word-wrapping mode (`Word` = 어절, `Char` = 글자).
    pub break_non_latin_word: BreakNonLatinWord,
    /// Resolve `CJ` (Conditional Japanese Starter: small kana) as `NS` (strict, default) vs `ID` (loose).
    pub strict_cj: bool,
    /// Enable URL-aware break opportunities inside `http://`, `https://`, `ftp://`, `mailto:`, `www.` spans.
    pub url_aware: bool,
    /// Apply Hancom `BreakLatinWord` / `BreakNonLatinWord` rules on top of UAX #14.
    pub hancom_tailoring: bool,
}

impl Default for Uax14Config {
    fn default() -> Self {
        Self::standard_uax14()
    }
}

impl Uax14Config {
    /// Pure Unicode UAX #14 defaults (strict `CJ -> NS`, no Hancom overrides, no URL tailoring).
    pub const fn standard_uax14() -> Self {
        Self {
            break_latin_word: BreakLatinWord::KeepWord,
            break_non_latin_word: BreakNonLatinWord::Char,
            strict_cj: true,
            url_aware: false,
            hancom_tailoring: false,
        }
    }

    /// Hancom HWP/HWPX typesetting configuration derived from a [`ParaShape`].
    pub const fn from_para_shape(para_shape: &ParaShape) -> Self {
        Self {
            break_latin_word: para_shape.break_latin_word,
            break_non_latin_word: para_shape.break_non_latin_word,
            strict_cj: true,
            url_aware: true,
            hancom_tailoring: true,
        }
    }

    /// Loose CJK line breaking (allows breaking before small Japanese kana `CJ -> ID`).
    pub const fn loose_cjk() -> Self {
        Self {
            break_latin_word: BreakLatinWord::KeepWord,
            break_non_latin_word: BreakNonLatinWord::Char,
            strict_cj: false,
            url_aware: true,
            hancom_tailoring: false,
        }
    }
}

// ============================================================================
// Compile-Time 43×43 UAX #14 Pairwise Break Matrix
// ============================================================================

/// Resolve LB1 class remapping for pair-table construction and evaluation.
#[inline]
pub const fn resolve_lb1(cls: LineBreakClass, strict_cj: bool) -> LineBreakClass {
    match cls {
        LineBreakClass::AI | LineBreakClass::SG | LineBreakClass::XX | LineBreakClass::SA => {
            LineBreakClass::AL
        }
        LineBreakClass::CJ => {
            if strict_cj {
                LineBreakClass::NS
            } else {
                LineBreakClass::ID
            }
        }
        other => other,
    }
}

const fn compute_pair_action(
    before_raw: LineBreakClass,
    after_raw: LineBreakClass,
) -> PairBreakAction {
    use LineBreakClass::*;
    use PairBreakAction::*;

    // Resolve LB1 defaults (strict CJ -> NS)
    let before = resolve_lb1(before_raw, true);
    let after = resolve_lb1(after_raw, true);

    // LB4: BK !
    if matches!(before, BK) {
        return Mandatory;
    }
    // LB5: CR × LF; CR !; LF !; NL !
    if matches!(before, CR) && matches!(after, LF) {
        return Prohibited;
    }
    if matches!(before, CR | LF | NL) {
        return Mandatory;
    }
    // LB6: × (BK | CR | LF | NL)
    if matches!(after, BK | CR | LF | NL) {
        return Prohibited;
    }
    // LB7: × SP; × ZW
    if matches!(after, SP | ZW) {
        return Prohibited;
    }
    // LB8: ZW SP* ÷
    if matches!(before, ZW) {
        return Direct;
    }
    // LB8a: ZWJ ×
    if matches!(before, ZWJ) {
        return Prohibited;
    }
    // LB9: X × (CM | ZWJ) where X not in {BK, CR, LF, NL, SP, ZW}
    if matches!(after, CM | ZWJ) && !matches!(before, SP) {
        return Prohibited;
    }
    // LB10: Remaining CM / ZWJ act as AL
    let before = if matches!(before, CM | ZWJ) {
        AL
    } else {
        before
    };
    let after = if matches!(after, CM | ZWJ) { AL } else { after };

    // LB11: × WJ (Prohibited even after SP), WJ × (Indirect across SP)
    if matches!(after, WJ) {
        return Prohibited;
    }
    if matches!(before, WJ) {
        return Indirect;
    }
    // LB12: GL ×
    if matches!(before, GL) {
        return Indirect;
    }
    // LB12a: [^SP BA HY] × GL
    if matches!(after, GL) && !matches!(before, SP | BA | HY) {
        return Indirect;
    }
    // LB13: × CL; × CP; × EX; × IS; × SY (Prohibited even across SP)
    if matches!(after, CL | CP | EX | IS | SY) {
        return Prohibited;
    }
    // LB14: OP SP* × (Prohibited even across SP)
    if matches!(before, OP) {
        return Prohibited;
    }
    // LB15: QU SP* × OP (Prohibited even across SP)
    if matches!(before, QU) && matches!(after, OP) {
        return Prohibited;
    }
    // LB16: (CL | CP) SP* × NS (Prohibited even across SP)
    if matches!(before, CL | CP) && matches!(after, NS) {
        return Prohibited;
    }
    // LB17: B2 SP* × B2 (Prohibited even across SP)
    if matches!(before, B2) && matches!(after, B2) {
        return Prohibited;
    }
    // LB18: SP ÷
    if matches!(before, SP) {
        return Direct;
    }
    // LB19: × QU; QU ×
    if matches!(before, QU) || matches!(after, QU) {
        return Indirect;
    }
    // LB20: ÷ CB; CB ÷
    if matches!(before, CB) || matches!(after, CB) {
        return Direct;
    }
    // LB21: × BA; × HY; × NS; BB ×
    if matches!(after, BA | HY | NS) || matches!(before, BB) {
        return Indirect;
    }
    // LB21b: SY × HL
    if matches!(before, SY) && matches!(after, HL) {
        return Indirect;
    }
    // LB22: × IN
    if matches!(after, IN) {
        return Indirect;
    }
    // LB23: (AL | HL) × NU; NU × (AL | HL)
    if (matches!(before, AL | HL) && matches!(after, NU))
        || (matches!(before, NU) && matches!(after, AL | HL))
    {
        return Indirect;
    }
    // LB23a: PR × (ID | EB | EM); (ID | EB | EM) × PO
    if (matches!(before, PR) && matches!(after, ID | EB | EM))
        || (matches!(before, ID | EB | EM) && matches!(after, PO))
    {
        return Indirect;
    }
    // LB24: (PR | PO) × (AL | HL); (AL | HL) × (PR | PO)
    if (matches!(before, PR | PO) && matches!(after, AL | HL))
        || (matches!(before, AL | HL) && matches!(after, PR | PO))
    {
        return Indirect;
    }
    // LB25: Numeric pairs
    if (matches!(before, CL | CP | NU) && matches!(after, PO | PR))
        || (matches!(before, PO | PR) && matches!(after, OP | NU))
        || (matches!(before, HY | IS | NU | SY) && matches!(after, NU))
    {
        return Indirect;
    }
    // LB26: Korean syllable composition
    if (matches!(before, JL) && matches!(after, JL | JV | H2 | H3))
        || (matches!(before, JV | H2) && matches!(after, JV | JT))
        || (matches!(before, JT | H3) && matches!(after, JT))
    {
        return Indirect;
    }
    // LB27: Korean syllable block + PO / PR
    if (matches!(before, JL | JV | JT | H2 | H3) && matches!(after, PO))
        || (matches!(before, PR) && matches!(after, JL | JV | JT | H2 | H3))
    {
        return Indirect;
    }
    // LB28: (AL | HL) × (AL | HL)
    if matches!(before, AL | HL) && matches!(after, AL | HL) {
        return Indirect;
    }
    // LB29: IS × (AL | HL)
    if matches!(before, IS) && matches!(after, AL | HL) {
        return Indirect;
    }
    // LB30: (AL | HL | NU) × OP; CP × (AL | HL | NU) (non-EA check refined at runtime)
    if (matches!(before, AL | HL | NU) && matches!(after, OP))
        || (matches!(before, CP) && matches!(after, AL | HL | NU))
    {
        return Indirect;
    }
    // LB30a: RI × RI (parity refined at runtime)
    if matches!(before, RI) && matches!(after, RI) {
        return Indirect;
    }
    // LB30b: EB × EM
    if matches!(before, EB) && matches!(after, EM) {
        return Indirect;
    }
    // LB31: Break everywhere else
    Direct
}

const fn build_pair_table() -> [[PairBreakAction; LineBreakClass::COUNT]; LineBreakClass::COUNT] {
    let mut table = [[PairBreakAction::Direct; LineBreakClass::COUNT]; LineBreakClass::COUNT];
    let mut r = 0usize;
    while r < LineBreakClass::COUNT {
        let mut c = 0usize;
        while c < LineBreakClass::COUNT {
            table[r][c] = compute_pair_action(
                LineBreakClass::from_u8(r as u8),
                LineBreakClass::from_u8(c as u8),
            );
            c += 1;
        }
        r += 1;
    }
    table
}

/// Complete 43×43 UAX #14 pairwise line-break action matrix.
pub const PAIR_TABLE: [[PairBreakAction; LineBreakClass::COUNT]; LineBreakClass::COUNT] =
    build_pair_table();

/// O(1) lookup in the 43×43 UAX #14 pairwise break matrix.
#[inline]
pub const fn pair_break_action(before: LineBreakClass, after: LineBreakClass) -> PairBreakAction {
    PAIR_TABLE[before.as_usize()][after.as_usize()]
}

// ============================================================================
// Contextual UAX #14 Engine (LB1–LB31 + Hancom + URL Tailoring)
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct CharItem {
    byte_offset: usize,
    ch: char,
    raw_lb: LineBreakClass,
    /// Effective class after LB1, LB9 combining-mark absorption & LB10 fallback.
    eff_lb: LineBreakClass,
    /// True if this char was absorbed by LB9 onto a preceding base.
    lb9_absorbed: bool,
    eaw: EastAsianWidth,
    is_ext_picto: bool,
    is_hangul: bool,
    is_cjk_ideograph: bool,
}

/// Detect byte ranges of URL-like tokens (`http://`, `https://`, `ftp://`, `mailto:`, `www.`).
fn detect_url_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let rest = &text[i..];
        let is_scheme = rest.starts_with("https://")
            || rest.starts_with("http://")
            || rest.starts_with("ftp://")
            || rest.starts_with("mailto:")
            || (rest.starts_with("www.")
                && (i == 0
                    || text[..i]
                        .chars()
                        .next_back()
                        .is_none_or(|c| !c.is_alphanumeric())));

        if is_scheme {
            let start = i;
            let mut end = i;
            for (rel_idx, ch) in rest.char_indices() {
                if ch.is_whitespace()
                    || matches!(ch, '<' | '>' | '"' | '\'' | '「' | '」' | '（' | '）')
                {
                    break;
                }
                end = start + rel_idx + ch.len_utf8();
            }
            // Trim trailing sentence punctuation (`.`, `,`, `;`, `)`, `]`, `!`, `?`)
            while end > start {
                let last = text[start..end].chars().next_back();
                if matches!(last, Some('.' | ',' | ';' | ')' | ']' | '!' | '?')) {
                    end -= last.map_or(0, char::len_utf8);
                } else {
                    break;
                }
            }
            if end > start + 4 {
                spans.push((start, end));
                i = end;
                continue;
            }
        }
        // Advance to next UTF-8 character boundary
        let step = rest.chars().next().map_or(1, char::len_utf8);
        i += step;
    }
    spans
}

fn find_url_span(spans: &[(usize, usize)], byte_offset: usize) -> Option<(usize, usize)> {
    spans
        .iter()
        .copied()
        .find(|&(s, e)| byte_offset > s && byte_offset < e)
}

/// Find the index of the base character for `idx` (skipping LB9-absorbed `CM`/`ZWJ` backwards).
#[inline]
fn base_index(items: &[CharItem], mut idx: usize) -> usize {
    while idx > 0 && items[idx].lb9_absorbed {
        idx -= 1;
    }
    idx
}

/// Find the index of the previous non-`SP` base character strictly before or at `idx`.
/// Returns `(Option<base_idx>, saw_space)`.
fn prev_non_space_base(items: &[CharItem], idx: usize) -> (Option<usize>, bool) {
    let mut cur = idx;
    let mut saw_sp = false;
    loop {
        let b = base_index(items, cur);
        if items[b].eff_lb == LineBreakClass::SP {
            saw_sp = true;
            if b == 0 {
                return (None, saw_sp);
            }
            cur = b - 1;
        } else {
            return (Some(b), saw_sp);
        }
    }
}

/// Count contiguous preceding `RI` bases ending at `base_idx` (inclusive).
fn count_preceding_ri(items: &[CharItem], base_idx: usize) -> usize {
    let mut count = 0usize;
    let mut cur = Some(base_idx);
    while let Some(idx) = cur {
        let b = base_index(items, idx);
        if items[b].eff_lb == LineBreakClass::RI {
            count += 1;
            cur = b.checked_sub(1);
        } else {
            break;
        }
    }
    count
}

/// Evaluate extended LB25 numeric context rules between `prev_base` and `next_idx` (no SP intervening).
fn matches_lb25(items: &[CharItem], prev_base: usize, next_idx: usize) -> bool {
    use LineBreakClass::*;
    let b = items[prev_base].eff_lb;
    let a = items[next_idx].eff_lb;

    // Basic LB25 pairs
    if (matches!(b, CL | CP | NU) && matches!(a, PO | PR))
        || (matches!(b, PO | PR) && matches!(a, OP | NU))
        || (matches!(b, HY | IS | NU | SY) && matches!(a, NU))
    {
        return true;
    }

    // Extended LB25: (PR | PO) × (OP | HY)? NU
    if matches!(b, PR | PO) && matches!(a, HY) {
        // Look ahead past any LB9 combining marks to check for NU
        let mut k = next_idx + 1;
        while k < items.len() && items[k].lb9_absorbed {
            k += 1;
        }
        if k < items.len() && items[k].eff_lb == NU {
            return true;
        }
    }

    // Extended LB25: OP × NU (only when preceded by PR|PO or standard numeric context: e.g. $(100))
    if matches!(b, OP)
        && matches!(a, NU)
        && prev_base > 0
        && matches!(items[base_index(items, prev_base - 1)].eff_lb, PR | PO)
    {
        return true;
    }

    // Extended LB25: NU (SY | IS)* × (CL | CP)? (PO | PR)
    if matches!(b, SY | IS) && matches!(a, PO | PR) {
        let mut k = prev_base;
        while k > 0 {
            let pb = base_index(items, k - 1);
            match items[pb].eff_lb {
                SY | IS => k = pb,
                NU => return true,
                _ => break,
            }
        }
    }

    false
}

/// Evaluate a single boundary `i` (`1..items.len()`) between `items[i - 1]` and `items[i]`.
fn eval_boundary(
    items: &[CharItem],
    i: usize,
    text: &str,
    url_spans: &[(usize, usize)],
    config: &Uax14Config,
) -> (LineBreakOpportunity, &'static str) {
    use LineBreakClass::*;
    use LineBreakOpportunity::*;

    let prev = items[i - 1];
    let next = items[i];

    // LB4: Always break after hard line breaks
    if prev.raw_lb == BK {
        return (Mandatory, "LB4");
    }
    // LB5: Treat CR followed by LF, as well as CR, LF, and NL as hard line breaks
    if prev.raw_lb == CR && next.raw_lb == LF {
        return (Prohibited, "LB5");
    }
    if matches!(prev.raw_lb, CR | LF | NL) {
        return (Mandatory, "LB5");
    }
    // LB6: Do not break before hard line breaks
    if matches!(next.raw_lb, BK | CR | LF | NL) {
        return (Prohibited, "LB6");
    }
    // LB7: Do not break before spaces or zero width space
    if matches!(next.raw_lb, SP | ZW) {
        return (Prohibited, "LB7");
    }

    // LB8: Break before any character following a zero-width space, even with intervening SP*
    let (prev_non_sp, saw_sp) = prev_non_space_base(items, i - 1);
    if let Some(pns) = prev_non_sp
        && items[pns].eff_lb == ZW
    {
        return (Allowed, "LB8");
    }

    // LB8a: Do not break after a zero width joiner
    if prev.raw_lb == ZWJ {
        return (Prohibited, "LB8a");
    }

    // LB9: Do not break a combining character sequence
    if next.lb9_absorbed {
        return (Prohibited, "LB9");
    }

    // Effective classes (LB9 + LB10 applied)
    let pb_idx = base_index(items, i - 1);
    let prev_eff = items[pb_idx].eff_lb;
    let next_eff = next.eff_lb;

    // LB11: Do not break before or after Word joiner
    if next_eff == WJ || prev_eff == WJ {
        return (Prohibited, "LB11");
    }
    // LB12: Do not break after NBSP and related characters
    if prev_eff == GL {
        return (Prohibited, "LB12");
    }
    // LB12a: Do not break before NBSP and related characters, except after spaces and hyphens
    if next_eff == GL && !matches!(prev_eff, SP | BA | HY) {
        return (Prohibited, "LB12a");
    }
    // LB13: Do not break before `]`, `!`, `;`, `/`, etc. even after spaces
    if matches!(next_eff, CL | CP | EX | IS | SY) {
        return (Prohibited, "LB13");
    }
    // LB14: Do not break after `[`, even after spaces (OP SP* ×)
    if let Some(pns) = prev_non_sp
        && items[pns].eff_lb == OP
    {
        return (Prohibited, "LB14");
    }
    // LB15: Do not break within `"[`, even with intervening spaces (QU SP* × OP)
    if next_eff == OP
        && let Some(pns) = prev_non_sp
        && items[pns].eff_lb == QU
    {
        return (Prohibited, "LB15");
    }
    // LB16: Do not break between closing punctuation and a nonstarter, even with SP*
    if next_eff == NS
        && let Some(pns) = prev_non_sp
        && matches!(items[pns].eff_lb, CL | CP)
    {
        return (Prohibited, "LB16");
    }
    // LB17: Do not break within `——`, even with intervening spaces (B2 SP* × B2)
    if next_eff == B2
        && let Some(pns) = prev_non_sp
        && items[pns].eff_lb == B2
    {
        return (Prohibited, "LB17");
    }
    // LB18: Break after spaces
    if prev_eff == SP || saw_sp {
        return (Allowed, "LB18");
    }

    // URL-aware tailoring (inside detected URL spans, before standard punctuation/word rules)
    if config.url_aware
        && let Some((url_start, _url_end)) = find_url_span(url_spans, next.byte_offset)
    {
        // Keep `://` glued together (no break between `:`, `/`, `/` or right after `://`)
        let rel = &text[url_start..next.byte_offset];
        if rel.ends_with(":/") || rel.ends_with("://") || (prev.ch == ':' && next.ch == '/') {
            return (Prohibited, "URL_SCHEME");
        }
        // Allow breaking right after `/`, `?`, `&`, `=` inside URL path/query
        if matches!(prev.ch, '/' | '?' | '&' | '=') && !matches!(next.ch, '/' | '?' | '&' | '=') {
            return (Allowed, "URL_BREAK");
        }
    }

    // LB19: Do not break before or after quotation marks
    if prev_eff == QU || next_eff == QU {
        return (Prohibited, "LB19");
    }
    // LB20: Break before and after unresolved CB
    if prev_eff == CB || next_eff == CB {
        return (Allowed, "LB20");
    }
    // LB20a: Do not break after a word-initial hyphen
    if (prev_eff == HY || prev.ch == '\u{2010}') && matches!(next_eff, AL | HL) {
        let word_initial = if pb_idx == 0 {
            true
        } else {
            let before_hy = items[base_index(items, pb_idx - 1)].eff_lb;
            matches!(before_hy, BK | CR | LF | NL | SP | ZW | CB | GL)
        };
        if word_initial {
            return (Prohibited, "LB20a");
        }
    }
    // LB21: Do not break before hyphen-minus, other hyphens, fixed-width spaces, small kana,
    // and other non-starters, or after acute accents
    if matches!(next_eff, BA | HY | NS) || prev_eff == BB {
        return (Prohibited, "LB21");
    }
    // LB21a: Don't break after Hebrew + Hyphen
    if matches!(prev_eff, HY | BA)
        && next_eff != HL
        && pb_idx > 0
        && items[base_index(items, pb_idx - 1)].eff_lb == HL
    {
        return (Prohibited, "LB21a");
    }
    // LB21b: Don't break between Solidus and Hebrew letters
    if prev_eff == SY && next_eff == HL {
        return (Prohibited, "LB21b");
    }
    // LB22: Do not break before ellipses
    if next_eff == IN {
        return (Prohibited, "LB22");
    }

    // Hancom BreakLatinWord::BreakWord relaxes LB23/LB28/LB29 inside Latin word sequences
    let relax_latin =
        config.hancom_tailoring && config.break_latin_word == BreakLatinWord::BreakWord;

    // LB23: Do not break between digits and letters
    if (matches!(prev_eff, AL | HL) && next_eff == NU)
        || (prev_eff == NU && matches!(next_eff, AL | HL))
    {
        if relax_latin && prev.ch.is_ascii_alphanumeric() && next.ch.is_ascii_alphanumeric() {
            return (Allowed, "HANCOM_LATIN_BREAK_WORD");
        }
        return (Prohibited, "LB23");
    }
    // LB23a: Do not break between numeric prefixes and ideographs, or between ideographs and postfixes
    if (prev_eff == PR && matches!(next_eff, ID | EB | EM))
        || (matches!(prev_eff, ID | EB | EM) && next_eff == PO)
    {
        return (Prohibited, "LB23a");
    }
    // LB24: Do not break between numeric prefix/postfix and letters, or vice versa
    if (matches!(prev_eff, PR | PO) && matches!(next_eff, AL | HL))
        || (matches!(prev_eff, AL | HL) && matches!(next_eff, PR | PO))
    {
        return (Prohibited, "LB24");
    }
    // LB25: Do not break between the following pairs of classes relevant to numbers
    if matches_lb25(items, pb_idx, i) {
        return (Prohibited, "LB25");
    }
    // LB26: Do not break a Korean syllable
    if (prev_eff == JL && matches!(next_eff, JL | JV | H2 | H3))
        || (matches!(prev_eff, JV | H2) && matches!(next_eff, JV | JT))
        || (matches!(prev_eff, JT | H3) && next_eff == JT)
    {
        return (Prohibited, "LB26");
    }
    // LB27: Treat a Korean Syllable Block the same as ID (for PO/PR)
    if (prev_eff.is_hangul_syllable_or_jamo() && next_eff == PO)
        || (prev_eff == PR && next_eff.is_hangul_syllable_or_jamo())
    {
        return (Prohibited, "LB27");
    }
    // LB28: Do not break between alphabetics
    if matches!(prev_eff, AL | HL) && matches!(next_eff, AL | HL) {
        if relax_latin && prev.ch.is_ascii_alphabetic() && next.ch.is_ascii_alphabetic() {
            return (Allowed, "HANCOM_LATIN_BREAK_WORD");
        }
        return (Prohibited, "LB28");
    }
    // LB29: Do not break between numeric punctuation and alphabetics
    if prev_eff == IS && matches!(next_eff, AL | HL) {
        return (Prohibited, "LB29");
    }
    // LB30: Do not break between letters, numbers, or ordinary symbols and opening or closing
    // non-East-Asian parentheses
    if (matches!(prev_eff, AL | HL | NU) && next_eff == OP && !next.eaw.is_east_asian_fwh())
        || (prev_eff == CP
            && !items[pb_idx].eaw.is_east_asian_fwh()
            && matches!(next_eff, AL | HL | NU))
    {
        return (Prohibited, "LB30");
    }
    // LB30a: Break between two regional indicator symbols iff an even number of RIs precede
    if prev_eff == RI && next_eff == RI {
        let ri_count = count_preceding_ri(items, pb_idx);
        if ri_count % 2 == 1 {
            return (Prohibited, "LB30a");
        }
    }
    // LB30b: Do not break between an emoji base (or extended pictographic) and an emoji modifier
    if next_eff == EM && (prev_eff == EB || items[pb_idx].is_ext_picto) {
        return (Prohibited, "LB30b");
    }

    // Hancom BreakNonLatinWord::Word (어절 단위): keep Hangul & CJK word characters together
    if config.hancom_tailoring && config.break_non_latin_word == BreakNonLatinWord::Word {
        let prev_non_latin = items[pb_idx].is_hangul || items[pb_idx].is_cjk_ideograph;
        let next_non_latin = next.is_hangul || next.is_cjk_ideograph;
        if prev_non_latin && next_non_latin {
            return (Prohibited, "HANCOM_NONLATIN_WORD");
        }
    }

    // LB31: Break everywhere else
    (Allowed, "LB31")
}

fn prepare_items(text: &str, strict_cj: bool) -> Vec<CharItem> {
    let mut items: Vec<CharItem> = Vec::with_capacity(text.len());
    for (byte_offset, ch) in text.char_indices() {
        let p = char_props(ch);
        let raw_lb = p.line_break();
        let lb1 = resolve_lb1(raw_lb, strict_cj);
        let mut eff_lb = lb1;
        let mut lb9_absorbed = false;

        if matches!(raw_lb, LineBreakClass::CM | LineBreakClass::ZWJ) {
            if let Some(prev) = items.last() {
                if !matches!(
                    prev.raw_lb,
                    LineBreakClass::BK
                        | LineBreakClass::CR
                        | LineBreakClass::LF
                        | LineBreakClass::NL
                        | LineBreakClass::SP
                        | LineBreakClass::ZW
                ) {
                    // LB9: absorb into preceding base's effective class
                    eff_lb = prev.eff_lb;
                    lb9_absorbed = true;
                } else {
                    // LB10: remaining CM/ZWJ acts as AL
                    eff_lb = LineBreakClass::AL;
                }
            } else {
                // LB10 at start of text
                eff_lb = LineBreakClass::AL;
            }
        }

        items.push(CharItem {
            byte_offset,
            ch,
            raw_lb,
            eff_lb,
            lb9_absorbed,
            eaw: p.east_asian_width(),
            is_ext_picto: p.is_extended_pictographic(),
            is_hangul: p.is_hangul(),
            is_cjk_ideograph: p.is_cjk_ideograph(),
        });
    }
    items
}

/// Compute all UAX #14 line break opportunities (pure Unicode UAX #14 defaults).
///
/// Returns every allowed or mandatory break point (`1..=text.len()`), always ending with
/// LB3 (`Mandatory` at `text.len()`) for non-empty text.
pub fn line_break_opportunities(text: &str) -> Vec<LineBreakPoint> {
    line_break_opportunities_with_config(text, &Uax14Config::standard_uax14())
}

/// Compute all allowed & mandatory line break points under `config`.
pub fn line_break_opportunities_with_config(
    text: &str,
    config: &Uax14Config,
) -> Vec<LineBreakPoint> {
    let all = evaluate_all_boundaries(text, config);
    all.into_iter()
        .filter(|pt| pt.opportunity.is_break_allowed())
        .collect()
}

/// Evaluate EVERY interior boundary `1..char_count` plus end-of-text `char_count` (LB3),
/// returning `Mandatory`, `Allowed`, or `Prohibited` along with the governing rule name.
pub fn evaluate_all_boundaries(text: &str, config: &Uax14Config) -> Vec<LineBreakPoint> {
    if text.is_empty() {
        return Vec::new();
    }
    let items = prepare_items(text, config.strict_cj);
    let url_spans = if config.url_aware {
        detect_url_spans(text)
    } else {
        Vec::new()
    };

    let mut out = Vec::with_capacity(items.len());
    for i in 1..items.len() {
        let (opportunity, rule) = eval_boundary(&items, i, text, &url_spans, config);
        out.push(LineBreakPoint {
            byte_offset: items[i].byte_offset,
            char_offset: i,
            opportunity,
            rule,
        });
    }

    // LB3: Always break at the end of text
    out.push(LineBreakPoint {
        byte_offset: text.len(),
        char_offset: items.len(),
        opportunity: LineBreakOpportunity::Mandatory,
        rule: "LB3",
    });

    out
}

/// Convenience helper: compute Hancom-tailored UAX #14 break points directly from a [`ParaShape`].
pub fn line_breaks_for_para_shape(text: &str, para_shape: &ParaShape) -> Vec<LineBreakPoint> {
    let cfg = Uax14Config::from_para_shape(para_shape);
    line_break_opportunities_with_config(text, &cfg)
}

/// Query the break opportunity at a specific UTF-8 `byte_offset` in `text`.
///
/// Returns `Prohibited` at `byte_offset == 0` (LB2) and `Mandatory` at `byte_offset == text.len()` (LB3).
pub fn break_opportunity_at_byte(
    text: &str,
    byte_offset: usize,
    config: &Uax14Config,
) -> LineBreakOpportunity {
    if byte_offset == 0 {
        // LB2: Never break at start of text
        return LineBreakOpportunity::Prohibited;
    }
    if byte_offset >= text.len() {
        return if text.is_empty() {
            LineBreakOpportunity::Prohibited
        } else {
            LineBreakOpportunity::Mandatory
        };
    }
    evaluate_all_boundaries(text, config)
        .into_iter()
        .find(|pt| pt.byte_offset == byte_offset)
        .map_or(LineBreakOpportunity::Prohibited, |pt| pt.opportunity)
}

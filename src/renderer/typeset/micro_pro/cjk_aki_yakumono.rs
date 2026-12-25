//! JLREQ / KLREQ CJK-Latin Spacing (`aki`) & Punctuation Compression (`약물 압축`)
//! 18-Class Finite-State Machine.
//!
//! Implements a clean-room, publication-grade East Asian mojikumi (문자조판 / 文字組版)
//! engine grounded in W3C JLREQ (Requirements for Japanese Text Layout) and KLREQ
//! (Requirements for Korean Text Layout), plus Hancom Office classic inter-script
//! spacing (`auto_space_ea_en` / `auto_space_ea_num`) and fullwidth punctuation
//! compression rules:
//!
//! - **18-Class Character Matrix** ([`YakumonoClass`]): covers opening brackets
//!   (`「『（【`), closing brackets (`」』）】`), full stops (`。．`), commas (`、，`),
//!   middle dots (`・·`), colons/semicolons (`：；`), divided punctuation (`！？`),
//!   inseparable dashes/ellipses (`—…`), prefix currency symbols (`₩¥$`), postfix
//!   units (`%℃°`), Hangul syllables, Hanja ideographs, Hiragana/Katakana, Western
//!   alphanumerics, digits, context-sensitive numeric units, ideographic space, and
//!   word space.
//! - **Automatic 1/4-em CJK–Latin `aki` Buffers**: inserts configurable quarter-em
//!   (`0.25em`, or Hancom `1/6em` in classic mode) breathing buffers across CJK↔Latin
//!   and CJK↔Digit boundaries while suppressing spurious buffers inside numeric
//!   literals (`3.14`, `1,000`, `12:30`, `2026-12-21`).
//! - **Consecutive Punctuation Compression (`약물 압축`)**: collapses adjacent
//!   fullwidth punctuation bearings without glyph ink clipping:
//!   - `」「` → `0.5em` collapse (adjacent closing + opening bracket)
//!   - `。」` / `、」` → `0.5em` collapse (full stop/comma + closing bracket)
//!   - `、「` / `。「` → `0.5em` collapse (comma/full stop + opening bracket)
//!   - `「（` / `）」` → `0.5em` nested bracket collapse (with multi-bracket depth guard)
//!   - `・` / `·` middle-dot adjacency → `0.25em` balanced bearing trim
//!   - Line-start opening bracket (`행두 여는 괄호`) and line-end closing/stop
//!     (`행말 닫는 괄호/마침표`) half-em bearing trims (`gyoto` / `gyomatsu`).
//! - **Non-Clipping Safety Invariant**: every glyph carries an explicit minimum
//!   ink width floor (`min_ink_ratio`, default `0.50em` for half-ink yakumono and
//!   `0.85em` for full-ink ideographs) so cumulative left+right trims never invade
//!   actual glyph ink or produce overlapping bounding boxes.

use crate::renderer::typeset::script::ShapedCluster;
use serde::{Deserialize, Serialize};
use std::fmt;

// ============================================================================
// Constants & Em-Ratio Defaults
// ============================================================================

/// Standard JLREQ/KLREQ CJK–Latin `aki` buffer width (`1/4 em = 0.25 em`).
pub const AKI_QUARTER_EM: f64 = 0.25;
/// Hancom classic auto-space buffer width (`1/6 em ≈ 0.1667 em`).
pub const AKI_HANCOM_SIXTH_EM: f64 = 1.0 / 6.0;
/// Standard half-em yakumono bearing compression (`0.50 em`).
pub const YAKUMONO_HALF_EM: f64 = 0.50;
/// Standard quarter-em middle-dot / colon bearing compression (`0.25 em`).
pub const YAKUMONO_QUARTER_EM: f64 = 0.25;
/// Default minimum ink width fraction of em for fullwidth half-ink yakumono (`0.50 em`).
pub const DEFAULT_YAKUMONO_MIN_INK_EM: f64 = 0.50;
/// Default minimum ink width fraction of em for full-ink glyphs (`0.85 em`).
pub const DEFAULT_FULL_GLYPH_MIN_INK_EM: f64 = 0.85;

// ============================================================================
// 18-Class Yakumono / Mojikumi Classification
// ============================================================================

/// 18-class character classification for the JLREQ / KLREQ CJK–Latin `aki`
/// and punctuation compression (`약물 압축`) finite-state machine.
///
/// Discriminants `0..=17` directly index the `18 × 18` [`AKI_YAKUMONO_MATRIX`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(u8)]
pub enum YakumonoClass {
    /// Class 0: Opening brackets & opening quotes (`「『（【〈《〔〖〘〚“‘([{`).
    OpenBracket = 0,
    /// Class 1: Closing brackets & closing quotes (`」』）】〉》〕〗〙〛”’)]}`).
    CloseBracket = 1,
    /// Class 2: Full stops / sentence periods (`。．.`).
    FullStop = 2,
    /// Class 3: Commas & ideographic enumeration commas (`、，,`).
    Comma = 3,
    /// Class 4: Middle dots & interpuncts (`・·ㆍ•‧`).
    MiddleDot = 4,
    /// Class 5: Colons & semicolons (`：；:;`).
    ColonSemicolon = 5,
    /// Class 6: Exclamation & question marks (`！？!?`).
    DividedPunct = 6,
    /// Class 7: Inseparable dashes, leaders & ellipses (`—―…‥〜～`).
    Inseparable = 7,
    /// Class 8: Prefix currency & sign symbols (`₩¥$€£¢#￥＄`).
    PrefixSymbol = 8,
    /// Class 9: Postfix measurement/degree/percent units (`%‰℃℉°′″％`).
    PostfixUnit = 9,
    /// Class 10: Korean Hangul syllables & Jamo (`가-힣`, `ㄱ-ㅎ`, `ㅏ-ㅣ`, Old Hangul).
    HangulSyllable = 10,
    /// Class 11: Hanja / CJK Unified Ideographs & Compatibility Ideographs.
    HanjaIdeograph = 11,
    /// Class 12: Japanese Hiragana, Katakana, small kana & iteration marks (`ー々〆`).
    HiraganaKatakana = 12,
    /// Class 13: Western alphabetic letters (Latin, Greek, Cyrillic, etc.).
    WesternAlpha = 13,
    /// Class 14: Western / fullwidth digits (`0-9`, `０-９`).
    WesternDigit = 14,
    /// Class 15: Context-sensitive numeric units & operators (`.`, `,`, `/`, `:`, `+`, `-`, `±`, `×`, `÷`, `=`).
    NumericUnit = 15,
    /// Class 16: Fullwidth ideographic space (`U+3000`) and fixed em/en quads.
    IdeographicSpace = 16,
    /// Class 17: Standard inter-word whitespace (`U+0020`, `U+00A0`, thin spaces).
    WordSpace = 17,
}

impl YakumonoClass {
    /// Total number of classes in the state machine (`18`).
    pub const COUNT: usize = 18;

    /// Canonical ordered array of all 18 classes.
    pub const ALL: [Self; Self::COUNT] = [
        Self::OpenBracket,
        Self::CloseBracket,
        Self::FullStop,
        Self::Comma,
        Self::MiddleDot,
        Self::ColonSemicolon,
        Self::DividedPunct,
        Self::Inseparable,
        Self::PrefixSymbol,
        Self::PostfixUnit,
        Self::HangulSyllable,
        Self::HanjaIdeograph,
        Self::HiraganaKatakana,
        Self::WesternAlpha,
        Self::WesternDigit,
        Self::NumericUnit,
        Self::IdeographicSpace,
        Self::WordSpace,
    ];

    /// Zero-based matrix index `0..18`.
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Convert a matrix index `0..18` back into a [`YakumonoClass`].
    #[inline]
    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::OpenBracket),
            1 => Some(Self::CloseBracket),
            2 => Some(Self::FullStop),
            3 => Some(Self::Comma),
            4 => Some(Self::MiddleDot),
            5 => Some(Self::ColonSemicolon),
            6 => Some(Self::DividedPunct),
            7 => Some(Self::Inseparable),
            8 => Some(Self::PrefixSymbol),
            9 => Some(Self::PostfixUnit),
            10 => Some(Self::HangulSyllable),
            11 => Some(Self::HanjaIdeograph),
            12 => Some(Self::HiraganaKatakana),
            13 => Some(Self::WesternAlpha),
            14 => Some(Self::WesternDigit),
            15 => Some(Self::NumericUnit),
            16 => Some(Self::IdeographicSpace),
            17 => Some(Self::WordSpace),
            _ => None,
        }
    }

    /// Human-readable short code matching JLREQ/KLREQ mojikumi notation.
    #[inline]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::OpenBracket => "cl-01:OpenBracket",
            Self::CloseBracket => "cl-02:CloseBracket",
            Self::FullStop => "cl-06:FullStop",
            Self::Comma => "cl-07:Comma",
            Self::MiddleDot => "cl-05:MiddleDot",
            Self::ColonSemicolon => "cl-05b:ColonSemi",
            Self::DividedPunct => "cl-04:DividedPunct",
            Self::Inseparable => "cl-08:Inseparable",
            Self::PrefixSymbol => "cl-12:PrefixSym",
            Self::PostfixUnit => "cl-13:PostfixUnit",
            Self::HangulSyllable => "cl-19k:Hangul",
            Self::HanjaIdeograph => "cl-19:Hanja",
            Self::HiraganaKatakana => "cl-15:Kana",
            Self::WesternAlpha => "cl-27a:WesternAlpha",
            Self::WesternDigit => "cl-27n:WesternDigit",
            Self::NumericUnit => "cl-27u:NumericUnit",
            Self::IdeographicSpace => "cl-14:IdeoSpace",
            Self::WordSpace => "cl-26:WordSpace",
        }
    }

    /// Returns `true` if this class is an East Asian full-ink body script
    /// (Hangul, Hanja, or Hiragana/Katakana).
    #[inline]
    pub const fn is_cjk_body(self) -> bool {
        matches!(
            self,
            Self::HangulSyllable | Self::HanjaIdeograph | Self::HiraganaKatakana
        )
    }

    /// Returns `true` if this class is Western alphanumeric (letter or digit).
    #[inline]
    pub const fn is_western_alnum(self) -> bool {
        matches!(self, Self::WesternAlpha | Self::WesternDigit)
    }

    /// Returns `true` if this class is a compressible East Asian punctuation (yakumono).
    #[inline]
    pub const fn is_yakumono_punct(self) -> bool {
        matches!(
            self,
            Self::OpenBracket
                | Self::CloseBracket
                | Self::FullStop
                | Self::Comma
                | Self::MiddleDot
                | Self::ColonSemicolon
                | Self::DividedPunct
        )
    }

    /// Returns `true` if this class has a built-in fullwidth leading half-em bearing
    /// (opening brackets, middle dots).
    #[inline]
    pub const fn has_leading_half_bearing(self) -> bool {
        matches!(self, Self::OpenBracket | Self::MiddleDot)
    }

    /// Returns `true` if this class has a built-in fullwidth trailing half-em bearing
    /// (closing brackets, full stops, commas, middle dots, colons/semicolons).
    #[inline]
    pub const fn has_trailing_half_bearing(self) -> bool {
        matches!(
            self,
            Self::CloseBracket
                | Self::FullStop
                | Self::Comma
                | Self::MiddleDot
                | Self::ColonSemicolon
        )
    }

    /// Returns `true` if this class is whitespace (`IdeographicSpace` or `WordSpace`).
    #[inline]
    pub const fn is_space(self) -> bool {
        matches!(self, Self::IdeographicSpace | Self::WordSpace)
    }
}

impl fmt::Display for YakumonoClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.short_label())
    }
}

// ============================================================================
// Character Classification Functions
// ============================================================================

/// Returns `true` if `ch` is a fullwidth CJK yakumono glyph whose em-square
/// naturally embeds half-em whitespace bearing (so compression trims bearing
/// rather than squeezing ink).
#[inline]
pub fn is_fullwidth_yakumono_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3001..=0x3002      // 、 。
            | 0x3008..=0x3011 // 〈 》 「 」 『 』 【 】
            | 0x3014..=0x301B // 〔 〕 〖 〗 〘 〙 〚 〛
            | 0x301D..=0x301F // 〝 〞 〟
            | 0x30FB          // ・
            | 0xFF01          // ！
            | 0xFF08..=0xFF09 // （ ）
            | 0xFF0C          // ，
            | 0xFF0E          // ．
            | 0xFF1A..=0xFF1B // ： ；
            | 0xFF1F          // ？
            | 0xFF3B          // ［
            | 0xFF3D          // ］
            | 0xFF5B          // ｛
            | 0xFF5D          // ｝
            | 0xFF5F..=0xFF60 // ｟ ｠
    )
}

/// Classify a single Unicode scalar value into one of the 18 [`YakumonoClass`] buckets
/// without neighbor context. Use [`classify_yakumono_with_context`] to promote numeric
/// punctuation (`.`, `,`, `:`, `/`, `-`, `+`) inside numeric expressions into
/// [`YakumonoClass::NumericUnit`].
pub fn classify_yakumono_char(ch: char) -> YakumonoClass {
    let cp = ch as u32;

    // 1. Whitespace
    if ch == '\u{3000}' || cp == 0x2000 || cp == 0x2001 || cp == 0x2002 || cp == 0x2003 {
        return YakumonoClass::IdeographicSpace;
    }
    if ch.is_whitespace() || cp == 0x00A0 || (0x2004..=0x200A).contains(&cp) || cp == 0x202F {
        return YakumonoClass::WordSpace;
    }

    // 2. Opening brackets & quotes
    if matches!(
        ch,
        '「' | '『'
            | '（'
            | '【'
            | '〈'
            | '《'
            | '〔'
            | '〖'
            | '〘'
            | '〚'
            | '［'
            | '｛'
            | '｟'
            | '〝'
            | '“'
            | '‘'
            | '‹'
            | '«'
            | '('
            | '['
            | '{'
    ) {
        return YakumonoClass::OpenBracket;
    }

    // 3. Closing brackets & quotes
    if matches!(
        ch,
        '」' | '』'
            | '）'
            | '】'
            | '〉'
            | '》'
            | '〕'
            | '〗'
            | '〙'
            | '〛'
            | '］'
            | '｝'
            | '｠'
            | '〞'
            | '〟'
            | '”'
            | '’'
            | '›'
            | '»'
            | ')'
            | ']'
            | '}'
    ) {
        return YakumonoClass::CloseBracket;
    }

    // 4. Full stops
    if matches!(ch, '。' | '．' | '｡' | '.') {
        return YakumonoClass::FullStop;
    }

    // 5. Commas
    if matches!(ch, '、' | '，' | '､' | ',') {
        return YakumonoClass::Comma;
    }

    // 6. Middle dots
    if matches!(ch, '・' | '·' | 'ㆍ' | '•' | '‧' | '･') {
        return YakumonoClass::MiddleDot;
    }

    // 7. Colons & semicolons
    if matches!(ch, '：' | '；' | ':' | ';') {
        return YakumonoClass::ColonSemicolon;
    }

    // 8. Exclamation & question marks
    if matches!(ch, '！' | '？' | '!' | '?' | '‼' | '⁇' | '⁈' | '⁉') {
        return YakumonoClass::DividedPunct;
    }

    // 9. Inseparable dashes & ellipses
    if matches!(
        ch,
        '—' | '―' | '…' | '‥' | '〜' | '～' | '–' | '‐' | '‑' | '⁃'
    ) {
        return YakumonoClass::Inseparable;
    }

    // 10. Prefix currency & number signs
    if matches!(
        ch,
        '₩' | '¥' | '$' | '€' | '£' | '¢' | '#' | '￥' | '＄' | '￡' | '￠' | '№' | '§'
    ) {
        return YakumonoClass::PrefixSymbol;
    }

    // 11. Postfix units & degree/percent signs
    if matches!(
        ch,
        '%' | '‰'
            | '‱'
            | '℃'
            | '℉'
            | '°'
            | '′'
            | '″'
            | '％'
            | '㎜'
            | '㎝'
            | '㎞'
            | '㎏'
            | '㎡'
            | '㏄'
    ) {
        return YakumonoClass::PostfixUnit;
    }

    // 12. Digits (ASCII + fullwidth)
    if ch.is_ascii_digit() || (0xFF10..=0xFF19).contains(&cp) {
        return YakumonoClass::WesternDigit;
    }

    // 13. Explicit math/numeric operators & unit separators
    if matches!(
        ch,
        '+' | '-' | '−' | '±' | '×' | '÷' | '=' | '/' | '⁄' | '≈' | '≤' | '≥'
    ) {
        return YakumonoClass::NumericUnit;
    }

    // 14. Korean Hangul (Syllables, Jamo, Compat Jamo, Extended Jamo, Halfwidth Hangul)
    if matches!(
        cp,
        0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7AF
            | 0xD7B0..=0xD7FF
            | 0xFFA0..=0xFFDC
    ) {
        return YakumonoClass::HangulSyllable;
    }

    // 15. Japanese Hiragana & Katakana (including small kana, prolonged sound mark, iteration marks)
    if matches!(
        cp,
        0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0x31F0..=0x31FF
            | 0xFF66..=0xFF9F
            | 0x1B000..=0x1B16F
            | 0x3005..=0x3007
    ) {
        return YakumonoClass::HiraganaKatakana;
    }

    // 16. Hanja / CJK Unified Ideographs + Extensions + Radicals + Compatibility
    if matches!(
        cp,
        0x2E80..=0x2FDF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x323AF
    ) {
        return YakumonoClass::HanjaIdeograph;
    }

    // 17. Western alphabetic letters (Latin, Greek, Cyrillic, etc.)
    if ch.is_alphabetic() {
        return YakumonoClass::WesternAlpha;
    }

    // Default fallback for miscellaneous ASCII punctuation or symbols
    YakumonoClass::NumericUnit
}

/// Context-sensitive classification: promotes ASCII `.`, `,`, `:`, `/` when flanked
/// by digits (e.g. `3.14`, `1,000`, `12:30`, `3/4`) into [`YakumonoClass::NumericUnit`]
/// so they never trigger East Asian fullwidth punctuation compression or unwanted `aki`.
/// Also detects metric/unit abbreviations attached to digits (`10px`, `50kg`, `20ms`).
pub fn classify_yakumono_with_context(
    prev: Option<char>,
    curr: char,
    next: Option<char>,
) -> YakumonoClass {
    let prev_is_digit = prev.is_some_and(|c| c.is_ascii_digit() || ('０'..='９').contains(&c));
    let next_is_digit = next.is_some_and(|c| c.is_ascii_digit() || ('０'..='９').contains(&c));

    if matches!(curr, '.' | ',' | ':' | '/' | '-') && prev_is_digit && next_is_digit {
        return YakumonoClass::NumericUnit;
    }
    // Leading sign before digit (`-42`, `+10`)
    if matches!(curr, '+' | '-' | '−' | '±') && next_is_digit {
        return YakumonoClass::NumericUnit;
    }
    // Trailing ASCII percent/unit symbol immediately following digit (`50%`)
    if matches!(curr, '%' | '°') && prev_is_digit {
        return YakumonoClass::PostfixUnit;
    }

    classify_yakumono_char(curr)
}

// ============================================================================
// 18 × 18 Transition Action & Rule Specification
// ============================================================================

/// Semantic action performed at the boundary between `(prev_class, next_class)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PairTransitionAction {
    /// Zero adjustment; natural glyph advances apply unchanged.
    None,
    /// Insert CJK–Latin or CJK–Numeric `aki` micro-buffer (nominally `0.25 em`).
    InsertAki,
    /// Collapse consecutive fullwidth yakumono bearings by `0.50 em` (e.g. `」「`, `。」`).
    CollapseHalfEm,
    /// Collapse middle-dot / colon / divided punctuation adjacency by `0.25 em`.
    CollapseQuarterEm,
    /// Keep pair tightly glued (`0.0` nominal, no stretch) for inseparable runs (`——`, `……`).
    InseparableLock,
    /// Adjacent word space or ideographic space absorbs fullwidth bearing cleanly.
    SpaceAbsorb,
}

/// Single cell in the `18 × 18` JLREQ / KLREQ mojikumi transition matrix.
///
/// All metric values are expressed in **em units** (`1.0` = current font size in px).
/// Invariant enforced across all 324 cells:
/// `min_gap_em <= nominal_gap_em <= max_gap_em`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PairTransitionRule {
    /// Nominal horizontal adjustment in em units (`> 0` adds `aki`, `< 0` trims bearing).
    pub nominal_gap_em: f64,
    /// Minimum permissible horizontal adjustment in em units during compression (clipping floor).
    pub min_gap_em: f64,
    /// Maximum permissible horizontal adjustment in em units during justification stretch.
    pub max_gap_em: f64,
    /// Primary typographic action for this boundary pair.
    pub action: PairTransitionAction,
    /// Justification stretch priority (`1` = highest priority after word space, `0` = never stretch).
    pub stretch_priority: u8,
    /// Compression shrink priority (`1` = compress first, `0` = never compress).
    pub shrink_priority: u8,
    /// True if a line break is strictly forbidden between these two classes (kinsoku tie).
    pub forbid_break: bool,
}

impl PairTransitionRule {
    /// Neutral zero-adjustment rule with no stretch or shrink.
    pub const ZERO: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: 0.0,
        max_gap_em: 0.0,
        action: PairTransitionAction::None,
        stretch_priority: 0,
        shrink_priority: 0,
        forbid_break: false,
    };

    /// Standard CJK ↔ CJK body boundary (zero nominal gap, stretchable at Tier 3 micro-tracking).
    pub const CJK_BODY: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: -0.02,
        max_gap_em: 0.12,
        action: PairTransitionAction::None,
        stretch_priority: 3,
        shrink_priority: 4,
        forbid_break: false,
    };

    /// CJK ↔ Latin / Digit `aki` boundary (`0.25em` nominal, `[0.125em, 0.375em]` elastic).
    pub const AKI_QUARTER: Self = Self {
        nominal_gap_em: AKI_QUARTER_EM,
        min_gap_em: 0.125,
        max_gap_em: 0.375,
        action: PairTransitionAction::InsertAki,
        stretch_priority: 1,
        shrink_priority: 2,
        forbid_break: false,
    };

    /// CJK ↔ NumericUnit / Prefix / Postfix subtle `aki` (`0.125em` nominal, `[0.0, 0.25em]`).
    pub const AKI_EIGHTH: Self = Self {
        nominal_gap_em: 0.125,
        min_gap_em: 0.0,
        max_gap_em: 0.25,
        action: PairTransitionAction::InsertAki,
        stretch_priority: 2,
        shrink_priority: 2,
        forbid_break: false,
    };

    /// Adjacent fullwidth yakumono `0.50em` bearing collapse (`」「`, `。」`, `、「`, `「（`).
    pub const COLLAPSE_HALF: Self = Self {
        nominal_gap_em: -YAKUMONO_HALF_EM,
        min_gap_em: -YAKUMONO_HALF_EM,
        max_gap_em: -0.25,
        action: PairTransitionAction::CollapseHalfEm,
        stretch_priority: 2,
        shrink_priority: 1,
        forbid_break: true,
    };

    /// Adjacent fullwidth yakumono `0.50em` collapse where line break is still allowed (`」「`).
    pub const COLLAPSE_HALF_BREAKABLE: Self = Self {
        nominal_gap_em: -YAKUMONO_HALF_EM,
        min_gap_em: -YAKUMONO_HALF_EM,
        max_gap_em: -0.25,
        action: PairTransitionAction::CollapseHalfEm,
        stretch_priority: 2,
        shrink_priority: 1,
        forbid_break: false,
    };

    /// Middle-dot or colon/semicolon `0.25em` bearing trim without clipping.
    pub const COLLAPSE_QUARTER: Self = Self {
        nominal_gap_em: -YAKUMONO_QUARTER_EM,
        min_gap_em: -YAKUMONO_QUARTER_EM,
        max_gap_em: 0.0,
        action: PairTransitionAction::CollapseQuarterEm,
        stretch_priority: 2,
        shrink_priority: 1,
        forbid_break: false,
    };

    /// Inseparable pair (e.g., `——`, `……`, or prefix-to-digit `₩100`).
    pub const INSEPARABLE: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: 0.0,
        max_gap_em: 0.0,
        action: PairTransitionAction::InseparableLock,
        stretch_priority: 0,
        shrink_priority: 0,
        forbid_break: true,
    };

    /// Fullwidth yakumono adjacent to explicit whitespace absorbs redundant bearing.
    pub const SPACE_ABSORB: Self = Self {
        nominal_gap_em: -0.25,
        min_gap_em: -0.375,
        max_gap_em: 0.0,
        action: PairTransitionAction::SpaceAbsorb,
        stretch_priority: 1,
        shrink_priority: 1,
        forbid_break: false,
    };

    /// Opening bracket into CJK body: zero nominal, can absorb up to `-0.25em` bearing if tight.
    pub const OPEN_TO_BODY: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: -0.25,
        max_gap_em: 0.125,
        action: PairTransitionAction::None,
        stretch_priority: 3,
        shrink_priority: 1,
        forbid_break: true,
    };

    /// CJK body into closing bracket / full stop / comma: zero nominal, kinsoku locked.
    pub const BODY_TO_CLOSE: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: -0.125,
        max_gap_em: 0.0625,
        action: PairTransitionAction::None,
        stretch_priority: 4,
        shrink_priority: 2,
        forbid_break: true,
    };

    /// Closing bracket / comma / full stop into CJK body: trailing half-em bearing can compress up to `-0.25em`.
    pub const CLOSE_TO_BODY: Self = Self {
        nominal_gap_em: 0.0,
        min_gap_em: -0.25,
        max_gap_em: 0.25,
        action: PairTransitionAction::None,
        stretch_priority: 2,
        shrink_priority: 1,
        forbid_break: false,
    };

    /// Returns `true` if the rule satisfies the mathematical monotonicity invariant.
    #[inline]
    pub fn is_valid(self) -> bool {
        self.min_gap_em <= self.nominal_gap_em + 1e-12
            && self.nominal_gap_em <= self.max_gap_em + 1e-12
    }

    /// Available positive stretch room from nominal in em units (`>= 0.0`).
    #[inline]
    pub fn stretch_capacity_em(self) -> f64 {
        (self.max_gap_em - self.nominal_gap_em).max(0.0)
    }

    /// Available negative shrink room from nominal in em units (`>= 0.0`).
    #[inline]
    pub fn shrink_capacity_em(self) -> f64 {
        (self.nominal_gap_em - self.min_gap_em).max(0.0)
    }
}

/// Build a single `PairTransitionRule` at compile time for `(prev, next)`.
///
/// Encoding the full `18 × 18 = 324` transition table via `const fn` guarantees
/// zero runtime initialization cost, `wasm32` safety, and complete auditability.
const fn build_pair_rule(prev: YakumonoClass, next: YakumonoClass) -> PairTransitionRule {
    use YakumonoClass as C;

    match (prev, next) {
        // ------------------------------------------------------------------
        // 1. Consecutive Yakumono Collapsing (JLREQ Table 3 / KLREQ §3.2)
        // ------------------------------------------------------------------
        // Closing bracket + Opening bracket: `」「`, `）（`, `】「` → 0.5em collapse
        (C::CloseBracket, C::OpenBracket) => PairTransitionRule::COLLAPSE_HALF_BREAKABLE,
        // Full stop or Comma + Closing bracket: `。」`, `、」`, `。）` → 0.5em collapse
        (C::FullStop | C::Comma, C::CloseBracket) => PairTransitionRule::COLLAPSE_HALF,
        // Full stop or Comma + Opening bracket: `。「`, `、「` → 0.5em collapse
        (C::FullStop | C::Comma, C::OpenBracket) => PairTransitionRule::COLLAPSE_HALF_BREAKABLE,
        // Nested opening brackets: `「『`, `「（`, `（【` → 0.5em collapse
        (C::OpenBracket, C::OpenBracket) => PairTransitionRule::COLLAPSE_HALF,
        // Nested closing brackets: `』」`, `）」`, `】）` → 0.5em collapse
        (C::CloseBracket, C::CloseBracket) => PairTransitionRule::COLLAPSE_HALF,
        // Closing bracket + Full stop or Comma: `」。`, `」、`, `），` → 0.5em collapse
        (C::CloseBracket, C::FullStop | C::Comma) => PairTransitionRule::COLLAPSE_HALF,
        // Full stop / Comma + Full stop / Comma (rare, e.g. `。、` or `、、`): 0.5em collapse
        (C::FullStop | C::Comma, C::FullStop | C::Comma) => PairTransitionRule::COLLAPSE_HALF,
        // Closing bracket / Full stop / Comma + Middle dot or Colon/Semicolon: 0.5em collapse
        (C::CloseBracket | C::FullStop | C::Comma, C::MiddleDot | C::ColonSemicolon) => {
            PairTransitionRule::COLLAPSE_HALF
        }
        // Middle dot or Colon/Semicolon + Opening bracket: 0.5em collapse
        (C::MiddleDot | C::ColonSemicolon, C::OpenBracket) => {
            PairTransitionRule::COLLAPSE_HALF_BREAKABLE
        }
        // Middle dot + Closing bracket / Full stop / Comma: 0.25em collapse
        (C::MiddleDot | C::ColonSemicolon, C::CloseBracket | C::FullStop | C::Comma) => {
            PairTransitionRule::COLLAPSE_QUARTER
        }
        // Opening bracket + Middle dot: 0.25em collapse
        (C::OpenBracket, C::MiddleDot) => PairTransitionRule::COLLAPSE_QUARTER,
        // Consecutive middle dots or colons: 0.25em collapse
        (C::MiddleDot, C::MiddleDot) | (C::ColonSemicolon, C::ColonSemicolon) => {
            PairTransitionRule::COLLAPSE_QUARTER
        }
        // Divided punctuation (`！？`) + Closing bracket / Opening bracket: 0.5em collapse
        (C::DividedPunct, C::CloseBracket) => PairTransitionRule::COLLAPSE_HALF,
        (C::DividedPunct, C::OpenBracket) => PairTransitionRule::COLLAPSE_HALF_BREAKABLE,
        // Closing bracket + Divided punctuation (`」？`): 0.25em collapse
        (C::CloseBracket, C::DividedPunct) => PairTransitionRule::COLLAPSE_QUARTER,
        // Consecutive divided punctuation (`！？`, `！！`): inseparable zero
        (C::DividedPunct, C::DividedPunct) => PairTransitionRule::INSEPARABLE,

        // ------------------------------------------------------------------
        // 2. CJK Body ↔ Western Alphanumeric `aki` (1/4 em = 0.25 em)
        // ------------------------------------------------------------------
        (
            C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana,
            C::WesternAlpha | C::WesternDigit,
        )
        | (
            C::WesternAlpha | C::WesternDigit,
            C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana,
        ) => PairTransitionRule::AKI_QUARTER,

        // CJK Body ↔ Prefix currency (`₩100` after Korean) or Postfix unit (`100%` before Korean)
        (C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana, C::PrefixSymbol)
        | (C::PostfixUnit, C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana) => {
            PairTransitionRule::AKI_QUARTER
        }

        // CJK Body ↔ NumericUnit (`한국+미국`, `가=나`): subtle 1/8 em aki
        (C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana, C::NumericUnit)
        | (C::NumericUnit, C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana) => {
            PairTransitionRule::AKI_EIGHTH
        }

        // PostfixUnit + WesternAlpha (`50% off` without space or `100°C`): subtle 1/8 em
        (C::PostfixUnit, C::WesternAlpha) => PairTransitionRule::AKI_EIGHTH,

        // ------------------------------------------------------------------
        // 3. Inseparable Rules (Dashes, Ellipses, Currency-Digit, Digit-Unit)
        // ------------------------------------------------------------------
        (C::Inseparable, C::Inseparable) => PairTransitionRule::INSEPARABLE,
        (C::PrefixSymbol, C::WesternDigit | C::WesternAlpha) => PairTransitionRule::INSEPARABLE,
        (C::WesternDigit, C::PostfixUnit) => PairTransitionRule::INSEPARABLE,
        (C::WesternDigit, C::NumericUnit) | (C::NumericUnit, C::WesternDigit) => {
            PairTransitionRule::INSEPARABLE
        }

        // ------------------------------------------------------------------
        // 4. Yakumono ↔ CJK Body & Western Alphanumeric
        // ------------------------------------------------------------------
        (
            C::OpenBracket,
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit
            | C::PrefixSymbol
            | C::Inseparable,
        ) => PairTransitionRule::OPEN_TO_BODY,

        (
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit
            | C::PostfixUnit
            | C::Inseparable,
            C::CloseBracket | C::FullStop | C::Comma | C::ColonSemicolon | C::DividedPunct,
        ) => PairTransitionRule::BODY_TO_CLOSE,

        (
            C::CloseBracket | C::FullStop | C::Comma | C::ColonSemicolon | C::DividedPunct,
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit
            | C::PrefixSymbol
            | C::Inseparable,
        ) => PairTransitionRule::CLOSE_TO_BODY,

        // Middle dot adjacent to CJK body or Western alphanumeric: 0.25em bearing trim
        (
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit,
            C::MiddleDot,
        )
        | (
            C::MiddleDot,
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit,
        ) => PairTransitionRule::COLLAPSE_QUARTER,

        // Body → Opening bracket (natural half-em before `「`, can compress up to -0.25em)
        (
            C::HangulSyllable
            | C::HanjaIdeograph
            | C::HiraganaKatakana
            | C::WesternAlpha
            | C::WesternDigit
            | C::PostfixUnit
            | C::Inseparable,
            C::OpenBracket,
        ) => PairTransitionRule::CLOSE_TO_BODY,

        // ------------------------------------------------------------------
        // 5. Yakumono ↔ Explicit Whitespace Absorption
        // ------------------------------------------------------------------
        (C::CloseBracket | C::FullStop | C::Comma, C::WordSpace | C::IdeographicSpace)
        | (C::WordSpace | C::IdeographicSpace, C::OpenBracket) => PairTransitionRule::SPACE_ABSORB,

        // ------------------------------------------------------------------
        // 6. CJK Body ↔ CJK Body (Micro-tracking eligible)
        // ------------------------------------------------------------------
        (
            C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana,
            C::HangulSyllable | C::HanjaIdeograph | C::HiraganaKatakana,
        ) => PairTransitionRule::CJK_BODY,

        // ------------------------------------------------------------------
        // 7. Everything Else (Western-Western, Space-Body, etc.)
        // ------------------------------------------------------------------
        _ => PairTransitionRule::ZERO,
    }
}

/// Compile-time construction of the complete `18 × 18` JLREQ/KLREQ transition matrix.
const fn build_full_matrix() -> [[PairTransitionRule; YakumonoClass::COUNT]; YakumonoClass::COUNT] {
    let mut matrix = [[PairTransitionRule::ZERO; YakumonoClass::COUNT]; YakumonoClass::COUNT];
    let mut r = 0usize;
    while r < YakumonoClass::COUNT {
        let mut c = 0usize;
        while c < YakumonoClass::COUNT {
            let prev = YakumonoClass::ALL[r];
            let next = YakumonoClass::ALL[c];
            matrix[r][c] = build_pair_rule(prev, next);
            c += 1;
        }
        r += 1;
    }
    matrix
}

/// Complete static `18 × 18` JLREQ / KLREQ CJK–Latin `aki` & yakumono compression table.
pub static AKI_YAKUMONO_MATRIX: [[PairTransitionRule; YakumonoClass::COUNT]; YakumonoClass::COUNT] =
    build_full_matrix();

/// Fast `O(1)` lookup in the `18 × 18` [`AKI_YAKUMONO_MATRIX`].
#[inline]
pub fn lookup_pair_rule(prev: YakumonoClass, next: YakumonoClass) -> PairTransitionRule {
    AKI_YAKUMONO_MATRIX[prev.index()][next.index()]
}

// ============================================================================
// Configuration & Operating Modes
// ============================================================================

/// High-level mojikumi / yakumono operating profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum YakumonoMode {
    /// Full W3C JLREQ standard: `0.25em` CJK–Latin `aki`, `0.5em` consecutive yakumono collapse,
    /// line-start and line-end half-em bracket/stop trim.
    #[default]
    JlreqStandard,
    /// KLREQ Korean editorial profile: `0.25em` Hangul–Latin `aki` (respects Korean spaces),
    /// `0.5em` fullwidth bracket/stop collapse, conservative halfwidth ASCII punctuation.
    KlreqHangul,
    /// Hancom Office classic compatibility: `1/6em` (`auto_space_ea_en` / `auto_space_ea_num`),
    /// conservative yakumono compression (`0.25em`–`0.5em`).
    HancomClassic,
    /// Aggressive magazine/book mojikumi: allows up to `0.5em` collapse on single-side bearings
    /// when needed to avoid line overflow.
    AggressiveMojikumi,
    /// Fixed fullwidth (monospaced East Asian grid): disables yakumono collapse and `aki`.
    FixedFullWidth,
}

/// Complete configuration for the JLREQ/KLREQ `aki` & yakumono finite-state machine.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AkiYakumonoConfig {
    /// Operating profile governing nominal `aki` width and compression aggressiveness.
    pub mode: YakumonoMode,
    /// Enable automatic CJK ↔ Latin alphabetic `aki` insertion.
    pub enable_cjk_latin_aki: bool,
    /// Enable automatic CJK ↔ Digit `aki` insertion.
    pub enable_cjk_digit_aki: bool,
    /// Nominal CJK–Latin `aki` width in em units (`0.25` for JLREQ/KLREQ, `1/6` for Hancom classic).
    pub nominal_aki_em: f64,
    /// Minimum permissible `aki` width in em units under tight compression.
    pub min_aki_em: f64,
    /// Maximum permissible `aki` width in em units under justification expansion.
    pub max_aki_em: f64,
    /// Enable consecutive fullwidth yakumono compression (`」「` → `0.5em`, `。」` → `0.5em`).
    pub enable_yakumono_collapse: bool,
    /// Trim leading `0.5em` bearing on fullwidth opening brackets at line start (`행두 반각`).
    pub trim_line_start_open_bracket: bool,
    /// Trim trailing `0.5em` bearing on fullwidth closing brackets/full stops at line end (`행말 반각`).
    pub trim_line_end_close_punct: bool,
    /// Enable middle-dot (`・`, `·`) balanced quarter-em bearing trim.
    pub enable_middle_dot_trim: bool,
    /// Minimum remaining glyph ink width as fraction of em for fullwidth yakumono (`>= 0.45`).
    pub min_yakumono_ink_em: f64,
    /// Minimum remaining glyph ink width as fraction of em for full-ink glyphs (`>= 0.80`).
    pub min_full_glyph_ink_em: f64,
    /// Maximum consecutive bracket collapse depth before dampening to protect visual separation.
    pub max_consecutive_collapse_run: usize,
    /// Only compress ASCII halfwidth punctuation if explicitly requested (default `false` so
    /// proportional Latin `.` `,` `(` `)` are never clipped).
    pub compress_ascii_punctuation: bool,
}

impl Default for AkiYakumonoConfig {
    fn default() -> Self {
        Self::jlreq_standard()
    }
}

impl AkiYakumonoConfig {
    /// Standard JLREQ publication profile (`0.25em` `aki`, `0.5em` yakumono collapse).
    pub const fn jlreq_standard() -> Self {
        Self {
            mode: YakumonoMode::JlreqStandard,
            enable_cjk_latin_aki: true,
            enable_cjk_digit_aki: true,
            nominal_aki_em: AKI_QUARTER_EM,
            min_aki_em: 0.125,
            max_aki_em: 0.375,
            enable_yakumono_collapse: true,
            trim_line_start_open_bracket: true,
            trim_line_end_close_punct: true,
            enable_middle_dot_trim: true,
            min_yakumono_ink_em: DEFAULT_YAKUMONO_MIN_INK_EM,
            min_full_glyph_ink_em: DEFAULT_FULL_GLYPH_MIN_INK_EM,
            max_consecutive_collapse_run: 4,
            compress_ascii_punctuation: false,
        }
    }

    /// KLREQ Korean editorial profile (`0.25em` Hangul–Latin `aki`, fullwidth yakumono collapse).
    pub const fn klreq_hangul() -> Self {
        Self {
            mode: YakumonoMode::KlreqHangul,
            enable_cjk_latin_aki: true,
            enable_cjk_digit_aki: true,
            nominal_aki_em: AKI_QUARTER_EM,
            min_aki_em: 0.125,
            max_aki_em: 0.375,
            enable_yakumono_collapse: true,
            trim_line_start_open_bracket: true,
            trim_line_end_close_punct: true,
            enable_middle_dot_trim: true,
            min_yakumono_ink_em: DEFAULT_YAKUMONO_MIN_INK_EM,
            min_full_glyph_ink_em: DEFAULT_FULL_GLYPH_MIN_INK_EM,
            max_consecutive_collapse_run: 4,
            compress_ascii_punctuation: false,
        }
    }

    /// Hancom Office classic compatibility profile (`1/6em` `aki`).
    pub const fn hancom_classic() -> Self {
        Self {
            mode: YakumonoMode::HancomClassic,
            enable_cjk_latin_aki: true,
            enable_cjk_digit_aki: true,
            nominal_aki_em: AKI_HANCOM_SIXTH_EM,
            min_aki_em: 0.08,
            max_aki_em: 0.30,
            enable_yakumono_collapse: true,
            trim_line_start_open_bracket: true,
            trim_line_end_close_punct: true,
            enable_middle_dot_trim: true,
            min_yakumono_ink_em: DEFAULT_YAKUMONO_MIN_INK_EM,
            min_full_glyph_ink_em: DEFAULT_FULL_GLYPH_MIN_INK_EM,
            max_consecutive_collapse_run: 3,
            compress_ascii_punctuation: false,
        }
    }

    /// Fixed fullwidth grid profile (disables all `aki` and yakumono collapse).
    pub const fn fixed_fullwidth() -> Self {
        Self {
            mode: YakumonoMode::FixedFullWidth,
            enable_cjk_latin_aki: false,
            enable_cjk_digit_aki: false,
            nominal_aki_em: 0.0,
            min_aki_em: 0.0,
            max_aki_em: 0.0,
            enable_yakumono_collapse: false,
            trim_line_start_open_bracket: false,
            trim_line_end_close_punct: false,
            enable_middle_dot_trim: false,
            min_yakumono_ink_em: DEFAULT_YAKUMONO_MIN_INK_EM,
            min_full_glyph_ink_em: DEFAULT_FULL_GLYPH_MIN_INK_EM,
            max_consecutive_collapse_run: 0,
            compress_ascii_punctuation: false,
        }
    }

    /// Sanitized nominal `aki` em width clamped to `[0.0, 0.50]`.
    #[inline]
    pub fn effective_aki_em(&self) -> f64 {
        if self.mode == YakumonoMode::FixedFullWidth {
            0.0
        } else {
            self.nominal_aki_em.clamp(0.0, 0.50)
        }
    }
}

// ============================================================================
// Input / Output Glyph Structures & Transition Diagnostics
// ============================================================================

/// Input glyph cell fed into the [`AkiYakumonoFsm`].
#[derive(Debug, Clone, PartialEq)]
pub struct AkiGlyphInput {
    /// Primary Unicode scalar value of the glyph/cluster.
    pub ch: char,
    /// Font em-square size in CSS px (e.g. `13.333` for `10pt`).
    pub em_size_px: f64,
    /// Natural unadjusted horizontal advance in CSS px.
    pub advance_px: f64,
    /// True if this glyph is at the visual start of a line.
    pub at_line_start: bool,
    /// True if this glyph is at the visual end of a line.
    pub at_line_end: bool,
}

impl AkiGlyphInput {
    /// Convenience constructor for an interior glyph with standard fullwidth/proportional advance.
    pub fn new(ch: char, em_size_px: f64, advance_px: f64) -> Self {
        Self {
            ch,
            em_size_px,
            advance_px,
            at_line_start: false,
            at_line_end: false,
        }
    }
}

/// Output micro-adjustment computed for a single glyph by [`AkiYakumonoFsm`].
#[derive(Debug, Clone, PartialEq)]
pub struct AkiGlyphAdjustment {
    /// Index of the glyph in the input slice.
    pub glyph_index: usize,
    /// Primary Unicode scalar value.
    pub ch: char,
    /// Resolved 18-class category (with numeric context promotion applied).
    pub class: YakumonoClass,
    /// Positive `aki` micro-buffer inserted BEFORE this glyph (px).
    pub aki_before_px: f64,
    /// Stretch capacity available on `aki_before_px` for Tier 2 justification (px).
    pub aki_before_stretch_px: f64,
    /// Shrink capacity available on `aki_before_px` for Tier 2 compression (px).
    pub aki_before_shrink_px: f64,
    /// Positive amount of leading bearing trimmed off the left side of this glyph (px, `>= 0.0`).
    pub trim_left_px: f64,
    /// Positive amount of trailing bearing trimmed off the right side of this glyph (px, `>= 0.0`).
    pub trim_right_px: f64,
    /// Effective minimum non-clipping advance floor enforced for this glyph (px).
    pub min_non_clipping_advance_px: f64,
    /// Final net advance of this glyph (`advance_px + aki_before_px - trim_left_px - trim_right_px`).
    pub adjusted_advance_px: f64,
    /// True if a clipping guard clamped a requested trim to protect glyph ink.
    pub clipping_guard_triggered: bool,
    /// Boundary transition action that applied between `glyph_index - 1` and `glyph_index`.
    pub incoming_action: PairTransitionAction,
}

impl AkiGlyphAdjustment {
    /// Net delta in advance compared to the raw input advance (`adjusted - natural`).
    #[inline]
    pub fn net_delta_px(&self, natural_advance_px: f64) -> f64 {
        self.adjusted_advance_px - natural_advance_px
    }

    /// Total bearing removed from both sides (`trim_left_px + trim_right_px`).
    #[inline]
    pub fn total_trim_px(&self) -> f64 {
        self.trim_left_px + self.trim_right_px
    }
}

/// Detailed audit record of a single boundary transition inside the FSM.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FsmTransitionRecord {
    pub left_index: usize,
    pub right_index: usize,
    pub left_class: YakumonoClass,
    pub right_class: YakumonoClass,
    pub action: PairTransitionAction,
    pub applied_delta_px: f64,
    pub clipping_clamped: bool,
}

/// Aggregate result and telemetry produced by running [`AkiYakumonoFsm`] over a line.
#[derive(Debug, Clone, PartialEq)]
pub struct AkiYakumonoReport {
    /// Per-glyph adjustments aligned 1-to-1 with input glyphs.
    pub adjustments: Vec<AkiGlyphAdjustment>,
    /// Detailed boundary transition trace (length `n.saturating_sub(1)`).
    pub transitions: Vec<FsmTransitionRecord>,
    /// Total positive `aki` spacing added across the line (px).
    pub total_aki_added_px: f64,
    /// Total yakumono bearing collapsed across the line (px, positive magnitude).
    pub total_yakumono_collapsed_px: f64,
    /// Total line-edge bearing trimmed at line start + line end (px).
    pub total_edge_trimmed_px: f64,
    /// Number of CJK–Latin / CJK–Digit `aki` boundaries inserted.
    pub aki_boundary_count: usize,
    /// Number of consecutive yakumono collapse pairs executed.
    pub collapse_pair_count: usize,
    /// Number of times the non-clipping ink floor clamped a trim.
    pub clipping_guard_count: usize,
    /// Per-class frequency histogram over the processed line.
    pub class_histogram: [usize; YakumonoClass::COUNT],
}

impl AkiYakumonoReport {
    /// Net line width change (`total_aki_added_px - total_yakumono_collapsed_px - total_edge_trimmed_px`).
    #[inline]
    pub fn net_width_delta_px(&self) -> f64 {
        self.total_aki_added_px - self.total_yakumono_collapsed_px - self.total_edge_trimmed_px
    }

    /// Verify that every single glyph obeys its non-clipping advance floor.
    pub fn verify_no_clipping(&self) -> bool {
        self.adjustments
            .iter()
            .all(|adj| adj.adjusted_advance_px + 1e-6 >= adj.min_non_clipping_advance_px)
    }
}

// ============================================================================
// Finite-State Machine Implementation
// ============================================================================

/// Stateful 18-class JLREQ / KLREQ CJK–Latin `aki` & yakumono compression FSM.
#[derive(Debug, Clone)]
pub struct AkiYakumonoFsm {
    config: AkiYakumonoConfig,
    /// Current state: last classified glyph class (None at start of line).
    prev_class: Option<YakumonoClass>,
    /// Last character seen (for fullwidth vs ASCII halfwidth discrimination).
    prev_char: Option<char>,
    /// Number of consecutive yakumono collapses applied in the current unbroken run.
    consecutive_collapse_run: usize,
}

impl Default for AkiYakumonoFsm {
    fn default() -> Self {
        Self::new(AkiYakumonoConfig::default())
    }
}

impl AkiYakumonoFsm {
    /// Create a new FSM initialized with `config`.
    pub fn new(config: AkiYakumonoConfig) -> Self {
        Self {
            config,
            prev_class: None,
            prev_char: None,
            consecutive_collapse_run: 0,
        }
    }

    /// Borrow the active configuration.
    #[inline]
    pub fn config(&self) -> &AkiYakumonoConfig {
        &self.config
    }

    /// Reset transient per-line state without reallocating.
    pub fn reset(&mut self) {
        self.prev_class = None;
        self.prev_char = None;
        self.consecutive_collapse_run = 0;
    }

    /// Last character class observed by the FSM during the most recent line pass.
    #[inline]
    pub fn last_class(&self) -> Option<YakumonoClass> {
        self.prev_class
    }

    /// Last scalar value observed by the FSM during the most recent line pass.
    #[inline]
    pub fn last_char(&self) -> Option<char> {
        self.prev_char
    }

    /// Length of the trailing consecutive yakumono collapse run at the end of the line.
    #[inline]
    pub fn consecutive_collapse_run(&self) -> usize {
        self.consecutive_collapse_run
    }

    /// Compute the strict non-clipping minimum advance floor for a glyph in px.
    ///
    /// - Fullwidth half-ink yakumono (`「」『』（）【】。、，．・：；`) occupy half an em of
    ///   actual ink, so their advance can safely compress down to `min_yakumono_ink_em * em_size_px`
    ///   (typically `0.50 em`) without ever touching the glyph outlines.
    /// - Halfwidth ASCII punctuation or proportional Latin glyphs already have tight bearings
    ///   and must retain at least `advance_px * 0.92` (or full `advance_px` when ASCII compression
    ///   is disabled).
    /// - CJK ideographs / Hangul syllables / Kana occupy near-full em boxes and keep at least
    ///   `min_full_glyph_ink_em * em_size_px` (typically `0.85 em`).
    #[inline]
    pub fn compute_min_non_clipping_advance(
        &self,
        glyph: &AkiGlyphInput,
        class: YakumonoClass,
    ) -> f64 {
        let adv = glyph.advance_px.max(0.0);
        let em = glyph.em_size_px.max(1.0);
        if class.is_space() {
            return (adv * 0.25).min(adv);
        }
        if is_fullwidth_yakumono_char(glyph.ch) {
            let floor = em * self.config.min_yakumono_ink_em.clamp(0.45, 0.75);
            return floor.min(adv);
        }
        if class.is_cjk_body() {
            let floor = em * self.config.min_full_glyph_ink_em.clamp(0.80, 1.0);
            return floor.min(adv);
        }
        if !self.config.compress_ascii_punctuation {
            return adv;
        }
        adv * 0.92
    }

    /// Run the complete 18-class FSM over a line of [`AkiGlyphInput`]s.
    ///
    /// Guarantees:
    /// 1. Context-sensitive classification promotes numeric separators (`3.14`, `1,000`, `12:30`).
    /// 2. Pairwise `18 × 18` matrix lookup inserts `aki` buffers and collapses adjacent yakumono.
    /// 3. Consecutive bracket/stop chains (`「（『`, `。」）`) distribute trims across bearings
    ///    while honoring `max_consecutive_collapse_run` and strict non-clipping floors.
    /// 4. Line-start opening brackets and line-end closing/stop punctuation receive optional
    ///    half-em edge trims (`gyoto` / `gyomatsu`) without violating non-clipping floors.
    pub fn process_line(&mut self, glyphs: &[AkiGlyphInput]) -> AkiYakumonoReport {
        self.reset();
        let n = glyphs.len();
        if n == 0 {
            return AkiYakumonoReport {
                adjustments: Vec::new(),
                transitions: Vec::new(),
                total_aki_added_px: 0.0,
                total_yakumono_collapsed_px: 0.0,
                total_edge_trimmed_px: 0.0,
                aki_boundary_count: 0,
                collapse_pair_count: 0,
                clipping_guard_count: 0,
                class_histogram: [0; YakumonoClass::COUNT],
            };
        }

        // Phase 1: Context-sensitive 18-class classification & initial adjustment slots.
        let mut classes = Vec::with_capacity(n);
        let mut histogram = [0usize; YakumonoClass::COUNT];
        for i in 0..n {
            let prev_c = if i > 0 { Some(glyphs[i - 1].ch) } else { None };
            let next_c = if i + 1 < n {
                Some(glyphs[i + 1].ch)
            } else {
                None
            };
            let cls = classify_yakumono_with_context(prev_c, glyphs[i].ch, next_c);
            classes.push(cls);
            histogram[cls.index()] += 1;
        }

        let mut adjustments = Vec::with_capacity(n);
        for (idx, glyph) in glyphs.iter().enumerate() {
            let cls = classes[idx];
            let floor = self.compute_min_non_clipping_advance(glyph, cls);
            adjustments.push(AkiGlyphAdjustment {
                glyph_index: idx,
                ch: glyph.ch,
                class: cls,
                aki_before_px: 0.0,
                aki_before_stretch_px: 0.0,
                aki_before_shrink_px: 0.0,
                trim_left_px: 0.0,
                trim_right_px: 0.0,
                min_non_clipping_advance_px: floor,
                adjusted_advance_px: glyph.advance_px.max(0.0),
                clipping_guard_triggered: false,
                incoming_action: PairTransitionAction::None,
            });
        }

        let mut transitions = Vec::with_capacity(n.saturating_sub(1));
        let mut total_aki_added_px = 0.0;
        let mut total_yakumono_collapsed_px = 0.0;
        let mut total_edge_trimmed_px = 0.0;
        let mut aki_boundary_count = 0usize;
        let mut collapse_pair_count = 0usize;
        let mut clipping_guard_count = 0usize;

        // Phase 2: Line-start edge trim (`행두 여는 괄호 반각`)
        if self.config.mode != YakumonoMode::FixedFullWidth
            && self.config.trim_line_start_open_bracket
            && glyphs[0].at_line_start
            && classes[0] == YakumonoClass::OpenBracket
            && is_fullwidth_yakumono_char(glyphs[0].ch)
        {
            let desired = glyphs[0].em_size_px * YAKUMONO_HALF_EM;
            let (applied, clamped) = apply_safe_left_trim(&mut adjustments[0], &glyphs[0], desired);
            total_edge_trimmed_px += applied;
            if clamped {
                clipping_guard_count += 1;
            }
        }

        // Phase 3: Pairwise 18 × 18 FSM sweep across all adjacent boundaries `(i - 1, i)`
        self.prev_class = Some(classes[0]);
        self.prev_char = Some(glyphs[0].ch);

        for i in 1..n {
            let left_cls = classes[i - 1];
            let right_cls = classes[i];
            let left_glyph = &glyphs[i - 1];
            let right_glyph = &glyphs[i];
            let rule = lookup_pair_rule(left_cls, right_cls);
            let pair_em = left_glyph.em_size_px.max(right_glyph.em_size_px).max(1.0);

            let mut applied_delta_px = 0.0;
            let mut clamped_here = false;
            let mut effective_action = PairTransitionAction::None;

            if self.config.mode != YakumonoMode::FixedFullWidth {
                match rule.action {
                    PairTransitionAction::InsertAki => {
                        let aki_allowed = self.is_aki_pair_enabled(left_cls, right_cls);
                        if aki_allowed {
                            let scale = if (rule.nominal_gap_em - AKI_QUARTER_EM).abs() < 1e-6 {
                                self.config.effective_aki_em()
                            } else {
                                // 1/8-em subtle aki scales proportionally with profile
                                rule.nominal_gap_em
                                    * (self.config.effective_aki_em() / AKI_QUARTER_EM)
                            };
                            let aki_px = (pair_em * scale).max(0.0);
                            let stretch_px =
                                (pair_em * (self.config.max_aki_em - scale).max(0.0)).max(0.0);
                            let shrink_px =
                                (pair_em * (scale - self.config.min_aki_em).max(0.0)).max(0.0);

                            adjustments[i].aki_before_px += aki_px;
                            adjustments[i].aki_before_stretch_px += stretch_px;
                            adjustments[i].aki_before_shrink_px += shrink_px;
                            total_aki_added_px += aki_px;
                            aki_boundary_count += 1;
                            applied_delta_px = aki_px;
                            effective_action = PairTransitionAction::InsertAki;
                        }
                        self.consecutive_collapse_run = 0;
                    }
                    PairTransitionAction::CollapseHalfEm => {
                        let can_compress = self.config.enable_yakumono_collapse
                            && self.pair_has_compressible_bearing(left_glyph.ch, right_glyph.ch);
                        if can_compress {
                            let dampening = self.collapse_run_dampening();
                            let target_collapse_px = pair_em * YAKUMONO_HALF_EM * dampening;
                            let (collapsed, clamped) = self.distribute_pair_collapse(
                                &mut adjustments,
                                glyphs,
                                i - 1,
                                i,
                                left_cls,
                                right_cls,
                                target_collapse_px,
                            );
                            total_yakumono_collapsed_px += collapsed;
                            if collapsed > 1e-6 {
                                collapse_pair_count += 1;
                                self.consecutive_collapse_run += 1;
                                applied_delta_px = -collapsed;
                                effective_action = PairTransitionAction::CollapseHalfEm;
                            }
                            if clamped {
                                clamped_here = true;
                                clipping_guard_count += 1;
                            }
                        } else {
                            self.consecutive_collapse_run = 0;
                        }
                    }
                    PairTransitionAction::CollapseQuarterEm => {
                        let middle_dot_involved = left_cls == YakumonoClass::MiddleDot
                            || right_cls == YakumonoClass::MiddleDot;
                        let can_compress = self.config.enable_yakumono_collapse
                            && (!middle_dot_involved || self.config.enable_middle_dot_trim)
                            && self.pair_has_compressible_bearing(left_glyph.ch, right_glyph.ch);
                        if can_compress {
                            let dampening = self.collapse_run_dampening();
                            let target_collapse_px = pair_em * YAKUMONO_QUARTER_EM * dampening;
                            let (collapsed, clamped) = self.distribute_pair_collapse(
                                &mut adjustments,
                                glyphs,
                                i - 1,
                                i,
                                left_cls,
                                right_cls,
                                target_collapse_px,
                            );
                            total_yakumono_collapsed_px += collapsed;
                            if collapsed > 1e-6 {
                                collapse_pair_count += 1;
                                self.consecutive_collapse_run += 1;
                                applied_delta_px = -collapsed;
                                effective_action = PairTransitionAction::CollapseQuarterEm;
                            }
                            if clamped {
                                clamped_here = true;
                                clipping_guard_count += 1;
                            }
                        } else {
                            self.consecutive_collapse_run = 0;
                        }
                    }
                    PairTransitionAction::SpaceAbsorb => {
                        let can_absorb = self.config.enable_yakumono_collapse
                            && self.pair_has_compressible_bearing(left_glyph.ch, right_glyph.ch);
                        if can_absorb {
                            let target_trim_px = pair_em * YAKUMONO_QUARTER_EM;
                            let (collapsed, clamped) = if left_cls.is_yakumono_punct()
                                && is_fullwidth_yakumono_char(left_glyph.ch)
                            {
                                apply_safe_right_trim(
                                    &mut adjustments[i - 1],
                                    left_glyph,
                                    target_trim_px,
                                )
                            } else if right_cls.is_yakumono_punct()
                                && is_fullwidth_yakumono_char(right_glyph.ch)
                            {
                                apply_safe_left_trim(
                                    &mut adjustments[i],
                                    right_glyph,
                                    target_trim_px,
                                )
                            } else {
                                (0.0, false)
                            };
                            total_yakumono_collapsed_px += collapsed;
                            if collapsed > 1e-6 {
                                collapse_pair_count += 1;
                                applied_delta_px = -collapsed;
                                effective_action = PairTransitionAction::SpaceAbsorb;
                            }
                            if clamped {
                                clamped_here = true;
                                clipping_guard_count += 1;
                            }
                        }
                        self.consecutive_collapse_run = 0;
                    }
                    PairTransitionAction::InseparableLock => {
                        effective_action = PairTransitionAction::InseparableLock;
                        self.consecutive_collapse_run = 0;
                    }
                    PairTransitionAction::None => {
                        self.consecutive_collapse_run = 0;
                    }
                }
            }

            adjustments[i].incoming_action = effective_action;
            transitions.push(FsmTransitionRecord {
                left_index: i - 1,
                right_index: i,
                left_class: left_cls,
                right_class: right_cls,
                action: effective_action,
                applied_delta_px,
                clipping_clamped: clamped_here,
            });

            self.prev_class = Some(right_cls);
            self.prev_char = Some(right_glyph.ch);
        }

        // Phase 4: Line-end edge trim (`행말 닫는 괄호 / 마침표 반각`)
        let last_idx = n - 1;
        if self.config.mode != YakumonoMode::FixedFullWidth
            && self.config.trim_line_end_close_punct
            && glyphs[last_idx].at_line_end
            && classes[last_idx].has_trailing_half_bearing()
            && is_fullwidth_yakumono_char(glyphs[last_idx].ch)
        {
            let desired = if classes[last_idx] == YakumonoClass::MiddleDot {
                glyphs[last_idx].em_size_px * YAKUMONO_QUARTER_EM
            } else {
                glyphs[last_idx].em_size_px * YAKUMONO_HALF_EM
            };
            let (applied, clamped) =
                apply_safe_right_trim(&mut adjustments[last_idx], &glyphs[last_idx], desired);
            total_edge_trimmed_px += applied;
            if clamped {
                clipping_guard_count += 1;
            }
        }

        // Phase 5: Recompute final adjusted advances with hard non-clipping assertion.
        for (adj, glyph) in adjustments.iter_mut().zip(glyphs.iter()) {
            let raw = glyph.advance_px.max(0.0) + adj.aki_before_px
                - adj.trim_left_px
                - adj.trim_right_px;
            adj.adjusted_advance_px = raw.max(adj.min_non_clipping_advance_px);
        }

        AkiYakumonoReport {
            adjustments,
            transitions,
            total_aki_added_px,
            total_yakumono_collapsed_px,
            total_edge_trimmed_px,
            aki_boundary_count,
            collapse_pair_count,
            clipping_guard_count,
            class_histogram: histogram,
        }
    }

    #[inline]
    fn is_aki_pair_enabled(&self, left: YakumonoClass, right: YakumonoClass) -> bool {
        let involves_digit =
            left == YakumonoClass::WesternDigit || right == YakumonoClass::WesternDigit;
        let involves_alpha =
            left == YakumonoClass::WesternAlpha || right == YakumonoClass::WesternAlpha;
        if involves_digit {
            return self.config.enable_cjk_digit_aki;
        }
        if involves_alpha {
            return self.config.enable_cjk_latin_aki;
        }
        self.config.enable_cjk_latin_aki || self.config.enable_cjk_digit_aki
    }

    #[inline]
    fn pair_has_compressible_bearing(&self, left_ch: char, right_ch: char) -> bool {
        if self.config.compress_ascii_punctuation {
            return true;
        }
        is_fullwidth_yakumono_char(left_ch) || is_fullwidth_yakumono_char(right_ch)
    }

    #[inline]
    fn collapse_run_dampening(&self) -> f64 {
        let limit = self.config.max_consecutive_collapse_run;
        if limit == 0 {
            return 0.0;
        }
        if self.consecutive_collapse_run < limit {
            1.0
        } else {
            // Smoothly dampen overly long chains (`「（『【...`) so visual hierarchy remains legible
            0.5
        }
    }

    /// Distribute `target_collapse_px` across the facing bearings of `glyphs[left_idx]`
    /// (trailing bearing) and `glyphs[right_idx]` (leading bearing) without violating either
    /// glyph's non-clipping ink floor.
    #[allow(clippy::too_many_arguments)]
    fn distribute_pair_collapse(
        &self,
        adjustments: &mut [AkiGlyphAdjustment],
        glyphs: &[AkiGlyphInput],
        left_idx: usize,
        right_idx: usize,
        left_cls: YakumonoClass,
        right_cls: YakumonoClass,
        target_collapse_px: f64,
    ) -> (f64, bool) {
        if target_collapse_px <= 1e-6 {
            return (0.0, false);
        }

        let left_full = is_fullwidth_yakumono_char(glyphs[left_idx].ch)
            || self.config.compress_ascii_punctuation;
        let right_full = is_fullwidth_yakumono_char(glyphs[right_idx].ch)
            || self.config.compress_ascii_punctuation;

        let left_has_right_bearing = left_full && left_cls.has_trailing_half_bearing();
        let right_has_left_bearing = right_full && right_cls.has_leading_half_bearing();

        let mut total_applied = 0.0;
        let mut any_clamped = false;

        match (left_has_right_bearing, right_has_left_bearing) {
            (true, true) => {
                // Both glyphs contribute facing half-em bearings (e.g. `」「`, `。「`):
                // split evenly (`0.25em` from left trailing + `0.25em` from right leading = `0.50em`),
                // then spill any remainder to whichever side still has headroom!
                let half = target_collapse_px * 0.5;
                let (a1, c1) =
                    apply_safe_right_trim(&mut adjustments[left_idx], &glyphs[left_idx], half);
                let (a2, c2) =
                    apply_safe_left_trim(&mut adjustments[right_idx], &glyphs[right_idx], half);
                total_applied += a1 + a2;
                let deficit = (target_collapse_px - total_applied).max(0.0);
                if deficit > 1e-6 {
                    if !c1 {
                        let (extra, c_ex) = apply_safe_right_trim(
                            &mut adjustments[left_idx],
                            &glyphs[left_idx],
                            deficit,
                        );
                        total_applied += extra;
                        any_clamped |= c_ex;
                    } else if !c2 {
                        let (extra, c_ex) = apply_safe_left_trim(
                            &mut adjustments[right_idx],
                            &glyphs[right_idx],
                            deficit,
                        );
                        total_applied += extra;
                        any_clamped |= c_ex;
                    } else {
                        any_clamped = true;
                    }
                }
                if total_applied + 1e-6 < target_collapse_px {
                    any_clamped = true;
                }
            }
            (true, false) => {
                // Left glyph owns the trailing bearing (e.g. `。」`, `）」`, `。、` -> left fullstop/bracket)
                let (a, c) = apply_safe_right_trim(
                    &mut adjustments[left_idx],
                    &glyphs[left_idx],
                    target_collapse_px,
                );
                total_applied += a;
                any_clamped |= c;
            }
            (false, true) => {
                // Right glyph owns the leading bearing (e.g. `「『`, `「（` -> right opening bracket)
                let (a, c) = apply_safe_left_trim(
                    &mut adjustments[right_idx],
                    &glyphs[right_idx],
                    target_collapse_px,
                );
                total_applied += a;
                any_clamped |= c;
            }
            (false, false) => {
                // Neither glyph has an explicit facing half-em bearing (e.g. `「` followed by `「`
                // where left `「` already has leading bearing or `」` followed by `」`):
                // trim right side of left glyph if fullwidth, else left side of right glyph.
                if left_full {
                    let (a, c) = apply_safe_right_trim(
                        &mut adjustments[left_idx],
                        &glyphs[left_idx],
                        target_collapse_px,
                    );
                    total_applied += a;
                    any_clamped |= c;
                } else if right_full {
                    let (a, c) = apply_safe_left_trim(
                        &mut adjustments[right_idx],
                        &glyphs[right_idx],
                        target_collapse_px,
                    );
                    total_applied += a;
                    any_clamped |= c;
                }
            }
        }

        (total_applied, any_clamped)
    }
}

/// Safely apply a left-side bearing trim without breaching `min_non_clipping_advance_px`.
fn apply_safe_left_trim(
    adj: &mut AkiGlyphAdjustment,
    glyph: &AkiGlyphInput,
    desired_px: f64,
) -> (f64, bool) {
    if desired_px <= 1e-9 {
        return (0.0, false);
    }
    let current_effective =
        (glyph.advance_px.max(0.0) - adj.trim_left_px - adj.trim_right_px).max(0.0);
    let headroom = (current_effective - adj.min_non_clipping_advance_px).max(0.0);
    let applied = desired_px.min(headroom);
    let clamped = applied + 1e-6 < desired_px;
    adj.trim_left_px += applied;
    if clamped {
        adj.clipping_guard_triggered = true;
    }
    (applied, clamped)
}

/// Safely apply a right-side bearing trim without breaching `min_non_clipping_advance_px`.
fn apply_safe_right_trim(
    adj: &mut AkiGlyphAdjustment,
    glyph: &AkiGlyphInput,
    desired_px: f64,
) -> (f64, bool) {
    if desired_px <= 1e-9 {
        return (0.0, false);
    }
    let current_effective =
        (glyph.advance_px.max(0.0) - adj.trim_left_px - adj.trim_right_px).max(0.0);
    let headroom = (current_effective - adj.min_non_clipping_advance_px).max(0.0);
    let applied = desired_px.min(headroom);
    let clamped = applied + 1e-6 < desired_px;
    adj.trim_right_px += applied;
    if clamped {
        adj.clipping_guard_triggered = true;
    }
    (applied, clamped)
}

// ============================================================================
// High-Level Helper Functions & ShapedCluster Adapter
// ============================================================================

/// Convenience one-shot solver over a slice of [`AkiGlyphInput`]s.
pub fn solve_aki_yakumono_glyphs(
    glyphs: &[AkiGlyphInput],
    config: &AkiYakumonoConfig,
) -> AkiYakumonoReport {
    let mut fsm = AkiYakumonoFsm::new(*config);
    fsm.process_line(glyphs)
}

/// Build [`AkiGlyphInput`]s from raw UTF-8 text using canonical fullwidth/proportional
/// em-advance estimates (`1.0em` for CJK/fullwidth yakumono, `0.55em` for Latin letters/digits,
/// `0.28em` for ASCII space). Useful for rapid pre-layout measurement and testing.
pub fn text_to_aki_inputs(text: &str, em_size_px: f64) -> Vec<AkiGlyphInput> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = Vec::with_capacity(n);
    for (i, &ch) in chars.iter().enumerate() {
        let adv = estimate_canonical_advance_px(ch, em_size_px);
        out.push(AkiGlyphInput {
            ch,
            em_size_px,
            advance_px: adv,
            at_line_start: i == 0,
            at_line_end: i + 1 == n,
        });
    }
    out
}

/// Estimate canonical glyph advance in CSS px for `ch` at `em_size_px`.
#[inline]
pub fn estimate_canonical_advance_px(ch: char, em_size_px: f64) -> f64 {
    let em = em_size_px.max(1.0);
    if ch == '\u{3000}' {
        return em;
    }
    if ch.is_whitespace() {
        return em * 0.28;
    }
    if is_fullwidth_yakumono_char(ch) {
        return em;
    }
    match classify_yakumono_char(ch) {
        YakumonoClass::HangulSyllable
        | YakumonoClass::HanjaIdeograph
        | YakumonoClass::HiraganaKatakana => em,
        YakumonoClass::Inseparable => em,
        YakumonoClass::WesternDigit => em * 0.54,
        YakumonoClass::WesternAlpha => {
            if matches!(ch, 'i' | 'l' | 'I' | 'j' | 'f' | 't' | 'r') {
                em * 0.34
            } else if matches!(ch, 'm' | 'w' | 'M' | 'W') {
                em * 0.80
            } else if ch.is_ascii_uppercase() {
                em * 0.66
            } else {
                em * 0.54
            }
        }
        YakumonoClass::FullStop
        | YakumonoClass::Comma
        | YakumonoClass::ColonSemicolon
        | YakumonoClass::MiddleDot => {
            if ch.is_ascii() {
                em * 0.28
            } else {
                em
            }
        }
        YakumonoClass::OpenBracket | YakumonoClass::CloseBracket => {
            if ch.is_ascii() {
                em * 0.34
            } else {
                em
            }
        }
        YakumonoClass::DividedPunct => {
            if ch.is_ascii() {
                em * 0.40
            } else {
                em
            }
        }
        YakumonoClass::PrefixSymbol | YakumonoClass::PostfixUnit => {
            if ch.is_ascii() {
                em * 0.62
            } else {
                em
            }
        }
        YakumonoClass::NumericUnit => em * 0.50,
        YakumonoClass::IdeographicSpace => em,
        YakumonoClass::WordSpace => em * 0.28,
    }
}

/// Apply the 18-class JLREQ/KLREQ `aki` & yakumono FSM directly onto a mutable slice of
/// [`ShapedCluster`]s representing a single visual line.
///
/// Updates each cluster's `auto_space_before_px` (with computed `aki`) and `condense_delta_px`
/// (incorporating yakumono bearing trims without overriding positive tracking), returning the
/// complete [`AkiYakumonoReport`].
pub fn apply_aki_yakumono_to_clusters(
    clusters: &mut [ShapedCluster],
    config: &AkiYakumonoConfig,
) -> AkiYakumonoReport {
    let n = clusters.len();
    if n == 0 {
        return AkiYakumonoFsm::new(*config).process_line(&[]);
    }

    let mut inputs = Vec::with_capacity(n);
    for (i, c) in clusters.iter().enumerate() {
        let ch = c.primary_char().unwrap_or(' ');
        inputs.push(AkiGlyphInput {
            ch,
            em_size_px: c.style.effective_size_px.max(1.0),
            advance_px: c.glyph_advance_px.max(0.0),
            at_line_start: i == 0,
            at_line_end: i + 1 == n,
        });
    }

    let mut fsm = AkiYakumonoFsm::new(*config);
    let report = fsm.process_line(&inputs);

    for (cluster, adj) in clusters.iter_mut().zip(report.adjustments.iter()) {
        // Replace any coarse legacy auto_space_before_px with exact FSM aki_before_px
        cluster.auto_space_before_px = adj.aki_before_px;
        let total_trim = adj.total_trim_px();
        if total_trim > 1e-6 {
            cluster.condense_delta_px -= total_trim;
        }
    }

    report
}

/// Verify all 324 cells (`18 × 18`) of [`AKI_YAKUMONO_MATRIX`] satisfy monotonicity and
/// boundedness invariants (`-0.5 <= min <= nominal <= max <= 0.5`).
pub fn validate_aki_yakumono_matrix() -> bool {
    for row in &AKI_YAKUMONO_MATRIX {
        for rule in row {
            if !rule.is_valid() {
                return false;
            }
            if rule.min_gap_em < -0.501 || rule.max_gap_em > 0.501 {
                return false;
            }
        }
    }
    true
}

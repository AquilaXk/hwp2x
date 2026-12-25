//! Pure-Rust Unicode Script (`UScript`) itemizer with UAX #24 paired-bracket script inheritance
//! and UAX #51 Emoji presentation & sequence segmentation (`VS15` text vs `VS16` emoji,
//! ZWJ sequences, Fitzpatrick skin-tone modifiers, keycap sequences, and regional-indicator flags).

/// Unicode Text Presentation Selector (`VS15`).
pub const VS15_TEXT: char = '\u{FE0E}';
/// Unicode Emoji Presentation Selector (`VS16`).
pub const VS16_EMOJI: char = '\u{FE0F}';
/// Unicode Zero Width Joiner (`ZWJ`).
pub const ZWJ: char = '\u{200D}';
/// Combining Enclosing Keycap (`U+20E3`).
pub const COMBINING_ENCLOSING_KEYCAP: char = '\u{20E3}';
/// Waving Black Flag (base for tag subdivision flag sequences).
const WAVING_BLACK_FLAG: char = '\u{1F3F4}';
/// Tag Cancel (`U+E007F`).
const CANCEL_TAG: char = '\u{E007F}';

/// Maximum open-bracket stack depth for UAX #24 paired-bracket script resolution.
const MAX_BRACKET_STACK: usize = 64;

/// Unicode Script identifier covering major world scripts plus `Common` and `Inherited`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UScript {
    Hangul,
    Han,
    Hiragana,
    Katakana,
    Latin,
    Greek,
    Cyrillic,
    Arabic,
    Hebrew,
    Devanagari,
    Thai,
    Common,
    Inherited,
}

impl UScript {
    /// Returns true if this script is a concrete (non-`Common`, non-`Inherited`) script.
    #[inline]
    pub const fn is_concrete(self) -> bool {
        !matches!(self, Self::Common | Self::Inherited)
    }

    /// Returns true for right-to-left scripts (`Arabic`, `Hebrew`).
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Arabic | Self::Hebrew)
    }

    /// Canonical 4-byte OpenType script tag corresponding to this `UScript`.
    #[inline]
    pub const fn opentype_tag(self) -> [u8; 4] {
        match self {
            Self::Hangul => *b"hang",
            Self::Han => *b"hani",
            Self::Hiragana | Self::Katakana => *b"kana",
            Self::Latin => *b"latn",
            Self::Greek => *b"grek",
            Self::Cyrillic => *b"cyrl",
            Self::Arabic => *b"arab",
            Self::Hebrew => *b"hebr",
            Self::Devanagari => *b"deva",
            Self::Thai => *b"thai",
            Self::Common | Self::Inherited => *b"DFLT",
        }
    }
}

/// UAX #51 presentation mode for an itemized run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EmojiPresentation {
    /// Standard monochrome/text font presentation (including explicit `VS15` `U+FE0E` overrides).
    #[default]
    Text,
    /// Color emoji presentation (default emoji pictographs, `VS16` `U+FE0F`, ZWJ, skin-tone, keycap, or flags).
    Emoji,
}

/// Single contiguous script & presentation run over the input UTF-8 string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptRun {
    pub byte_start: usize,
    pub byte_end: usize,
    pub script: UScript,
    pub presentation: EmojiPresentation,
    pub is_zwj_sequence: bool,
    pub has_skin_tone_modifier: bool,
}

impl ScriptRun {
    /// Borrow the underlying UTF-8 slice from `text`.
    #[inline]
    pub fn as_str<'a>(&self, text: &'a str) -> &'a str {
        &text[self.byte_start..self.byte_end]
    }
}

/// Classify a Unicode scalar value into its primary [`UScript`] property (UAX #24).
pub const fn char_script(ch: char) -> UScript {
    let cp = ch as u32;
    match cp {
        // Inherited: combining diacritical marks, variation selectors, ZWJ/ZWNJ, Devanagari Vedic/Kana voice marks
        0x0300..=0x036F
        | 0x0485..=0x0486
        | 0x064B..=0x0655
        | 0x0670
        | 0x0951..=0x0954
        | 0x1AB0..=0x1AFF
        | 0x1CD0..=0x1CD2
        | 0x1CD4..=0x1CE0
        | 0x1CE2..=0x1CE8
        | 0x1CED
        | 0x1CF4
        | 0x1CF8..=0x1CF9
        | 0x1DC0..=0x1DFF
        | 0x200C..=0x200D
        | 0x20D0..=0x20FF
        | 0x302A..=0x302D
        | 0x3099..=0x309A
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2D
        | 0xE0100..=0xE01EF => UScript::Inherited,

        // Hangul: Jamo, Compatibility Jamo, Tone marks, Ext-A, Syllables, Ext-B, Halfwidth Hangul
        0x1100..=0x11FF
        | 0x302E..=0x302F
        | 0x3131..=0x318E
        | 0x3200..=0x321E
        | 0x3260..=0x327E
        | 0xA960..=0xA97C
        | 0xAC00..=0xD7A3
        | 0xD7B0..=0xD7FB
        | 0xFFA0..=0xFFBE
        | 0xFFC2..=0xFFC7
        | 0xFFCA..=0xFFCF
        | 0xFFD2..=0xFFD7
        | 0xFFDA..=0xFFDC => UScript::Hangul,

        // Hiragana (excluding shared voice/iteration marks U+3099..=U+309C handled above/Common)
        0x3041..=0x3096 | 0x309D..=0x309F | 0x1B001..=0x1B11F | 0x1B132 | 0x1B150..=0x1B152 => {
            UScript::Hiragana
        }

        // Katakana (excluding U+30A0, U+30FB, U+30FC which are Common)
        0x30A1..=0x30FA
        | 0x30FD..=0x30FF
        | 0x31F0..=0x31FF
        | 0x32D0..=0x32FE
        | 0x3300..=0x3357
        | 0xFF66..=0xFF6F
        | 0xFF71..=0xFF9D
        | 0x1B000
        | 0x1B120..=0x1B122
        | 0x1B155
        | 0x1B164..=0x1B167 => UScript::Katakana,

        // Han (CJK Unified Ideographs, Ext A–H, Radicals, Compatibility Ideographs)
        0x2E80..=0x2EF3
        | 0x2F00..=0x2FD5
        | 0x3005
        | 0x3007
        | 0x3021..=0x3029
        | 0x3038..=0x303B
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xF900..=0xFAFF
        | 0x20000..=0x2A6DF
        | 0x2A700..=0x2B73F
        | 0x2B740..=0x2B81F
        | 0x2B820..=0x2CEAF
        | 0x2CEB0..=0x2EBEF
        | 0x2F800..=0x2FA1F
        | 0x30000..=0x323AF => UScript::Han,

        // Latin: Basic, Latin-1 letters, Ext-A/B, IPA, Phonetic Ext, Ext Additional, Ext-C/D/E/F/G, Fullwidth Latin
        0x0041..=0x005A
        | 0x0061..=0x007A
        | 0x00AA
        | 0x00BA
        | 0x00C0..=0x00D6
        | 0x00D8..=0x00F6
        | 0x00F8..=0x02B8
        | 0x02E0..=0x02E4
        | 0x1D00..=0x1D25
        | 0x1D2C..=0x1D5C
        | 0x1D62..=0x1D65
        | 0x1D6B..=0x1D77
        | 0x1D79..=0x1DBE
        | 0x1E00..=0x1EFF
        | 0x2071
        | 0x207F
        | 0x2090..=0x209C
        | 0x212A..=0x212B
        | 0x2132
        | 0x214E
        | 0x2160..=0x2188
        | 0x2C60..=0x2C7F
        | 0xA722..=0xA787
        | 0xA78B..=0xA7CA
        | 0xA7D0..=0xA7FF
        | 0xAB30..=0xAB64
        | 0xAB66..=0xAB6B
        | 0xFB00..=0xFB06
        | 0xFF21..=0xFF3A
        | 0xFF41..=0xFF5A => UScript::Latin,

        // Greek & Coptic, Greek Extended, Ancient Greek Numbers
        0x0370..=0x0373
        | 0x0375..=0x0377
        | 0x037A..=0x037D
        | 0x037F
        | 0x0384
        | 0x0386
        | 0x0388..=0x038A
        | 0x038C
        | 0x038E..=0x03A1
        | 0x03A3..=0x03E1
        | 0x03F0..=0x03FF
        | 0x1D26..=0x1D2A
        | 0x1D5D..=0x1D61
        | 0x1D66..=0x1D6A
        | 0x1DBF
        | 0x1F00..=0x1FFF
        | 0x2126
        | 0xAB65
        | 0x10140..=0x1018E => UScript::Greek,

        // Cyrillic, Cyrillic Supplement, Extended-A/B/C/D
        0x0400..=0x0484
        | 0x0487..=0x052F
        | 0x1C80..=0x1C8F
        | 0x1D2B
        | 0x1D78
        | 0x2DE0..=0x2DFF
        | 0xA640..=0xA69F
        | 0xFE2E..=0xFE2F => UScript::Cyrillic,

        // Hebrew & Hebrew Presentation Forms
        0x0591..=0x05F4 | 0xFB1D..=0xFB4F => UScript::Hebrew,

        // Arabic, Supplement, Extended-A/B/C, Presentation Forms A/B
        0x0600..=0x0604
        | 0x0606..=0x060B
        | 0x060D..=0x061A
        | 0x061C..=0x061E
        | 0x0620..=0x063F
        | 0x0641..=0x064A
        | 0x0656..=0x066F
        | 0x0671..=0x06DC
        | 0x06DE..=0x06FF
        | 0x0750..=0x077F
        | 0x0870..=0x089F
        | 0x08A0..=0x08FF
        | 0xFB50..=0xFDFF
        | 0xFE70..=0xFEFF
        | 0x10EC0..=0x10EFF
        | 0x1EE00..=0x1EEFF => UScript::Arabic,

        // Devanagari & Devanagari Extended
        0x0900..=0x0950 | 0x0955..=0x0963 | 0x0966..=0x097F | 0xA8E0..=0xA8FF => {
            UScript::Devanagari
        }

        // Thai (excluding U+0E3F Thai Baht sign which is Common)
        0x0E01..=0x0E3A | 0x0E40..=0x0E5B => UScript::Thai,

        // Everything else (digits, spaces, punctuation, symbols, emoji) defaults to Common.
        _ => UScript::Common,
    }
}

// ============================================================================
// UAX #51 Emoji Predicates & Sequence Scanner
// ============================================================================

/// Returns true for Fitzpatrick skin-tone modifiers (`U+1F3FB..=U+1F3FF`).
#[inline]
pub const fn is_emoji_modifier(ch: char) -> bool {
    matches!(ch as u32, 0x1F3FB..=0x1F3FF)
}

/// Returns true for Regional Indicator Symbols (`U+1F1E6..=U+1F1FF`, used in 2-char flag pairs).
#[inline]
pub const fn is_regional_indicator(ch: char) -> bool {
    matches!(ch as u32, 0x1F1E6..=0x1F1FF)
}

/// Returns true for Tag characters (`U+E0020..=U+E007E`) used inside subdivision flag sequences.
#[inline]
const fn is_tag_spec_char(ch: char) -> bool {
    matches!(ch as u32, 0xE0020..=0xE007E)
}

/// Returns true for valid keycap base characters (`0`..=`9`, `#`, `*`).
#[inline]
const fn is_keycap_base(ch: char) -> bool {
    matches!(ch, '0'..='9' | '#' | '*')
}

/// Returns true for characters with default `Emoji_Presentation = Yes` per UAX #51.
pub const fn is_emoji_presentation_default(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x231A..=0x231B
        | 0x23E9..=0x23EC
        | 0x23F0
        | 0x23F3
        | 0x25FD..=0x25FE
        | 0x2614..=0x2615
        | 0x2648..=0x2653
        | 0x267F
        | 0x2693
        | 0x26A1
        | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE
        | 0x26C4..=0x26C5
        | 0x26CE
        | 0x26D4
        | 0x26EA
        | 0x26F2..=0x26F3
        | 0x26F5
        | 0x26FA
        | 0x26FD
        | 0x2705
        | 0x270A..=0x270B
        | 0x2728
        | 0x274C
        | 0x274E
        | 0x2753..=0x2755
        | 0x2757
        | 0x2795..=0x2797
        | 0x27B0
        | 0x27BF
        | 0x2B1B..=0x2B1C
        | 0x2B50
        | 0x2B55
        | 0x1F004
        | 0x1F0CF
        | 0x1F18E
        | 0x1F191..=0x1F19A
        | 0x1F201
        | 0x1F21A
        | 0x1F22F
        | 0x1F232..=0x1F236
        | 0x1F238..=0x1F23A
        | 0x1F250..=0x1F251
        | 0x1F300..=0x1F320
        | 0x1F32D..=0x1F335
        | 0x1F337..=0x1F37C
        | 0x1F37E..=0x1F393
        | 0x1F3A0..=0x1F3CA
        | 0x1F3CF..=0x1F3D3
        | 0x1F3E0..=0x1F3F0
        | 0x1F3F4
        | 0x1F3F8..=0x1F3FA
        | 0x1F400..=0x1F43E
        | 0x1F440
        | 0x1F442..=0x1F4FC
        | 0x1F4FF..=0x1F53D
        | 0x1F54B..=0x1F54E
        | 0x1F550..=0x1F567
        | 0x1F57A
        | 0x1F595..=0x1F596
        | 0x1F5A4
        | 0x1F5FB..=0x1F64F
        | 0x1F680..=0x1F6C5
        | 0x1F6CC
        | 0x1F6D0..=0x1F6D2
        | 0x1F6D5..=0x1F6D7
        | 0x1F6DC..=0x1F6DF
        | 0x1F6EB..=0x1F6EC
        | 0x1F6F4..=0x1F6FC
        | 0x1F7E0..=0x1F7EB
        | 0x1F7F0
        | 0x1F90C..=0x1F93A
        | 0x1F93C..=0x1F945
        | 0x1F947..=0x1F9FF
        | 0x1FA70..=0x1FAFF
    )
}

/// Returns true for characters with `Emoji = Yes` and `Emoji_Presentation = No`
/// (default text presentation, upgraded to emoji presentation when followed by `VS16` `U+FE0F`).
pub const fn is_emoji_text_default(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0023
        | 0x002A
        | 0x0030..=0x0039
        | 0x00A9
        | 0x00AE
        | 0x203C
        | 0x2049
        | 0x2122
        | 0x2139
        | 0x2194..=0x2199
        | 0x21A9..=0x21AA
        | 0x2328
        | 0x23CF
        | 0x23ED..=0x23EF
        | 0x23F1..=0x23F2
        | 0x23F8..=0x23FA
        | 0x24C2
        | 0x25AA..=0x25AB
        | 0x25B6
        | 0x25C0
        | 0x25FB..=0x25FC
        | 0x2600..=0x2604
        | 0x260E
        | 0x2611
        | 0x2618
        | 0x261D
        | 0x2620
        | 0x2622..=0x2623
        | 0x2626
        | 0x262A
        | 0x262E..=0x262F
        | 0x2638..=0x263A
        | 0x2640
        | 0x2642
        | 0x265F..=0x2660
        | 0x2663
        | 0x2665..=0x2666
        | 0x2668
        | 0x267B
        | 0x267E
        | 0x2692
        | 0x2694..=0x2697
        | 0x2699
        | 0x269B..=0x269C
        | 0x26A0
        | 0x26A7
        | 0x26B0..=0x26B1
        | 0x26C8
        | 0x26CF
        | 0x26D1
        | 0x26D3
        | 0x26E9
        | 0x26F0..=0x26F1
        | 0x26F4
        | 0x26F7..=0x26F9
        | 0x2702
        | 0x2708..=0x2709
        | 0x270C..=0x270D
        | 0x270F
        | 0x2712
        | 0x2714
        | 0x2716
        | 0x271D
        | 0x2721
        | 0x2733..=0x2734
        | 0x2744
        | 0x2747
        | 0x2763..=0x2764
        | 0x27A1
        | 0x2934..=0x2935
        | 0x2B05..=0x2B07
        | 0x3030
        | 0x303D
        | 0x3297
        | 0x3299
        | 0x1F170..=0x1F171
        | 0x1F17E..=0x1F17F
        | 0x1F202
        | 0x1F237
        | 0x1F321
        | 0x1F324..=0x1F32C
        | 0x1F336
        | 0x1F37D
        | 0x1F396..=0x1F397
        | 0x1F399..=0x1F39B
        | 0x1F39E..=0x1F39F
        | 0x1F3CB..=0x1F3CE
        | 0x1F3D4..=0x1F3DF
        | 0x1F3F3
        | 0x1F3F5
        | 0x1F3F7
        | 0x1F43F
        | 0x1F441
        | 0x1F4FD
        | 0x1F549..=0x1F54A
        | 0x1F56F..=0x1F570
        | 0x1F573..=0x1F579
        | 0x1F587
        | 0x1F58A..=0x1F58D
        | 0x1F590
        | 0x1F5A5
        | 0x1F5A8
        | 0x1F5B1..=0x1F5B2
        | 0x1F5BC
        | 0x1F5C2..=0x1F5C4
        | 0x1F5D1..=0x1F5D3
        | 0x1F5DC..=0x1F5DE
        | 0x1F5E1
        | 0x1F5E3
        | 0x1F5E8
        | 0x1F5EF
        | 0x1F5F3
        | 0x1F5FA
        | 0x1F6CB
        | 0x1F6CD..=0x1F6CF
        | 0x1F6E0..=0x1F6E5
        | 0x1F6E9
        | 0x1F6F0
        | 0x1F6F3
    )
}

/// Returns true if `ch` is any Unicode `Emoji = Yes` scalar value.
#[inline]
const fn is_emoji_capable(ch: char) -> bool {
    is_emoji_presentation_default(ch) || is_emoji_text_default(ch)
}

#[derive(Debug, Clone, Copy)]
struct EmojiScan {
    end_idx: usize,
    presentation: EmojiPresentation,
    is_zwj: bool,
    has_skin_tone: bool,
}

/// Attempt to scan a single UAX #51 emoji cluster (or explicit `VS15` text-override cluster)
/// starting at `chars[start]`.
fn scan_emoji_cluster(chars: &[(usize, char)], start: usize) -> Option<EmojiScan> {
    let ch0 = chars[start].1;

    // 1. Regional Indicator flag pair (e.g. 🇰🇷 = U+1F1F0 U+1F1F7)
    if is_regional_indicator(ch0)
        && start + 1 < chars.len()
        && is_regional_indicator(chars[start + 1].1)
    {
        return Some(EmojiScan {
            end_idx: start + 2,
            presentation: EmojiPresentation::Emoji,
            is_zwj: false,
            has_skin_tone: false,
        });
    }

    // 2. Keycap sequence: [0-9#*] VS16? U+20E3
    if is_keycap_base(ch0) {
        if start + 2 < chars.len()
            && chars[start + 1].1 == VS16_EMOJI
            && chars[start + 2].1 == COMBINING_ENCLOSING_KEYCAP
        {
            return Some(EmojiScan {
                end_idx: start + 3,
                presentation: EmojiPresentation::Emoji,
                is_zwj: false,
                has_skin_tone: false,
            });
        }
        if start + 1 < chars.len() && chars[start + 1].1 == COMBINING_ENCLOSING_KEYCAP {
            return Some(EmojiScan {
                end_idx: start + 2,
                presentation: EmojiPresentation::Emoji,
                is_zwj: false,
                has_skin_tone: false,
            });
        }
    }

    // 3. Tag subdivision flag sequence: U+1F3F4 [U+E0020..=U+E007E]+ U+E007F
    if ch0 == WAVING_BLACK_FLAG && start + 2 < chars.len() && is_tag_spec_char(chars[start + 1].1) {
        let mut p = start + 1;
        while p < chars.len() && is_tag_spec_char(chars[p].1) {
            p += 1;
        }
        if p < chars.len() && chars[p].1 == CANCEL_TAG {
            return Some(EmojiScan {
                end_idx: p + 1,
                presentation: EmojiPresentation::Emoji,
                is_zwj: false,
                has_skin_tone: false,
            });
        }
    }

    if !is_emoji_capable(ch0) {
        return None;
    }

    // 4. Single emoji element with optional VS15 / VS16 / Fitzpatrick skin-tone modifier,
    //    optionally chained via ZWJ (U+200D) into a multi-codepoint ZWJ sequence.
    let mut pos = start;
    let mut is_emoji = false;
    let mut is_zwj = false;
    let mut has_skin_tone = false;

    loop {
        let base = chars[pos].1;
        let default_emoji = is_emoji_presentation_default(base);
        pos += 1;

        let mut element_emoji = default_emoji;
        if pos < chars.len() {
            let next = chars[pos].1;
            if next == VS15_TEXT {
                pos += 1;
                element_emoji = false;
            } else if next == VS16_EMOJI {
                pos += 1;
                element_emoji = true;
            } else if is_emoji_modifier(next) {
                pos += 1;
                element_emoji = true;
                has_skin_tone = true;
            }
        }
        // Handle rare VS16 followed by skin-tone or skin-tone followed by VS16
        if pos < chars.len() && is_emoji_modifier(chars[pos].1) {
            pos += 1;
            element_emoji = true;
            has_skin_tone = true;
        }

        if pos == start + 1 && !element_emoji && !is_zwj {
            // Plain text-default emoji char without VS16/modifier/ZWJ (e.g. '1', '©', '❤' bare)
            if !(pos < chars.len()
                && chars[pos].1 == ZWJ
                && pos + 1 < chars.len()
                && is_emoji_capable(chars[pos + 1].1))
            {
                return None;
            }
        }

        is_emoji |= element_emoji;

        // If followed by ZWJ + another emoji-capable scalar, extend the ZWJ sequence.
        if pos + 1 < chars.len() && chars[pos].1 == ZWJ && is_emoji_capable(chars[pos + 1].1) {
            pos += 1; // consume ZWJ
            is_zwj = true;
            is_emoji = true;
            continue;
        }
        break;
    }

    Some(EmojiScan {
        end_idx: pos,
        presentation: if is_emoji {
            EmojiPresentation::Emoji
        } else {
            EmojiPresentation::Text
        },
        is_zwj,
        has_skin_tone,
    })
}

// ============================================================================
// UAX #24 Paired-Bracket Table & Script Run Itemizer
// ============================================================================

/// Canonical paired punctuation brackets `(open, close)` for UAX #24 script inheritance.
const PAIRED_BRACKETS: &[(char, char)] = &[
    ('(', ')'),
    ('[', ']'),
    ('{', '}'),
    ('«', '»'),
    ('‹', '›'),
    ('“', '”'),
    ('‘', '’'),
    ('「', '」'),
    ('『', '』'),
    ('【', '】'),
    ('〔', '〕'),
    ('〈', '〉'),
    ('《', '》'),
    ('（', '）'),
    ('［', '］'),
    ('｛', '｝'),
    ('〖', '〗'),
    ('〘', '〙'),
    ('〚', '〛'),
];

fn opening_bracket_pair_id(ch: char) -> Option<usize> {
    PAIRED_BRACKETS.iter().position(|&(open, _)| open == ch)
}

fn closing_bracket_pair_id(ch: char) -> Option<usize> {
    PAIRED_BRACKETS.iter().position(|&(_, close)| close == ch)
}

#[derive(Debug, Clone, Copy)]
struct BracketEntry {
    pair_id: usize,
    char_idx: usize,
    script: Option<UScript>,
}

#[derive(Debug, Clone, Copy)]
struct CharItem {
    byte_start: usize,
    byte_end: usize,
    script: UScript,
    presentation: EmojiPresentation,
    is_zwj: bool,
    has_skin_tone: bool,
}

/// Itemize `text` into contiguous [`ScriptRun`]s with:
/// 1. Full Unicode Script (`UScript`) classification
/// 2. UAX #24 paired-bracket script inheritance (so matched brackets like `(한글)` or `「ABC」`
///    resolve to a consistent script)
/// 3. UAX #51 Emoji presentation & cluster segmentation (`VS15` text vs `VS16` emoji,
///    ZWJ sequences, Fitzpatrick skin-tone modifiers, keycaps, and regional-indicator flags)
pub fn itemize_script_runs(text: &str) -> Vec<ScriptRun> {
    if text.is_empty() {
        return Vec::new();
    }

    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let total_bytes = text.len();

    // Pass 1: Segment into atomic items (keeping UAX #51 emoji sequences and VS15 overrides intact).
    let mut items: Vec<CharItem> = Vec::with_capacity(chars.len());
    let mut i = 0usize;
    while i < chars.len() {
        let byte_start = chars[i].0;
        if let Some(scan) = scan_emoji_cluster(&chars, i) {
            let byte_end = if scan.end_idx < chars.len() {
                chars[scan.end_idx].0
            } else {
                total_bytes
            };
            items.push(CharItem {
                byte_start,
                byte_end,
                script: UScript::Common,
                presentation: scan.presentation,
                is_zwj: scan.is_zwj,
                has_skin_tone: scan.has_skin_tone,
            });
            i = scan.end_idx;
            continue;
        }
        let ch = chars[i].1;
        let byte_end = byte_start + ch.len_utf8();
        items.push(CharItem {
            byte_start,
            byte_end,
            script: char_script(ch),
            presentation: EmojiPresentation::Text,
            is_zwj: false,
            has_skin_tone: false,
        });
        i += 1;
    }

    // Pass 2: Resolve `Common` and `Inherited` scripts on Text items using UAX #24
    // paired-bracket script inheritance + leading/trailing script propagation.
    let mut resolved: Vec<UScript> = items.iter().map(|it| it.script).collect();
    let mut stack: Vec<BracketEntry> = Vec::with_capacity(16);
    let mut last_concrete: Option<UScript> = None;

    for idx in 0..items.len() {
        if items[idx].presentation == EmojiPresentation::Emoji {
            // Emoji runs stay in Common script (independent of surrounding prose script).
            resolved[idx] = UScript::Common;
            continue;
        }

        let sc = items[idx].script;
        if sc.is_concrete() {
            // Backfill any unresolved prefix items before the first concrete script.
            if last_concrete.is_none() {
                for prev in 0..idx {
                    if items[prev].presentation == EmojiPresentation::Text
                        && !resolved[prev].is_concrete()
                    {
                        resolved[prev] = sc;
                    }
                }
            }
            // Backfill any unresolved open brackets waiting for the script inside them.
            for entry in &mut stack {
                if entry.script.is_none() {
                    entry.script = Some(sc);
                    resolved[entry.char_idx] = sc;
                }
            }
            last_concrete = Some(sc);
            resolved[idx] = sc;
            continue;
        }

        // Handle Inherited (combining marks, ZWJ/ZWNJ, variation selectors)
        if sc == UScript::Inherited {
            if let Some(prev_sc) = last_concrete {
                resolved[idx] = prev_sc;
            }
            continue;
        }

        // Common character: check paired brackets first (single-char items).
        let slice = &text[items[idx].byte_start..items[idx].byte_end];
        let mut ch_iter = slice.chars();
        if let (Some(ch), None) = (ch_iter.next(), ch_iter.next()) {
            if let Some(pair_id) = opening_bracket_pair_id(ch) {
                if stack.len() < MAX_BRACKET_STACK {
                    stack.push(BracketEntry {
                        pair_id,
                        char_idx: idx,
                        script: last_concrete,
                    });
                }
                if let Some(sc_cur) = last_concrete {
                    resolved[idx] = sc_cur;
                }
                continue;
            }
            if let Some(pair_id) = closing_bracket_pair_id(ch)
                && let Some(pos) = stack.iter().rposition(|e| e.pair_id == pair_id)
            {
                let matched = stack[pos];
                stack.truncate(pos);
                if let Some(open_sc) = matched.script {
                    resolved[idx] = open_sc;
                    last_concrete = Some(open_sc);
                } else if let Some(sc_cur) = last_concrete {
                    resolved[idx] = sc_cur;
                }
                continue;
            }
        }

        // Non-bracket Common character inherits the active concrete script if available.
        if let Some(sc_cur) = last_concrete {
            resolved[idx] = sc_cur;
        }
    }

    // Pass 3: Merge adjacent items sharing `(resolved_script, presentation)` into `ScriptRun`s.
    let mut runs: Vec<ScriptRun> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let sc = resolved[idx];
        if let Some(last) = runs.last_mut()
            && last.script == sc
            && last.presentation == item.presentation
            && last.byte_end == item.byte_start
        {
            last.byte_end = item.byte_end;
            last.is_zwj_sequence |= item.is_zwj;
            last.has_skin_tone_modifier |= item.has_skin_tone;
            continue;
        }
        runs.push(ScriptRun {
            byte_start: item.byte_start,
            byte_end: item.byte_end,
            script: sc,
            presentation: item.presentation,
            is_zwj_sequence: item.is_zwj,
            has_skin_tone_modifier: item.has_skin_tone,
        });
    }

    runs
}

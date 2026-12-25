//! Southeast Asian & Indic Orthographic Cluster Segmentation for International Line Wrapping.
//!
//! Clean-room implementation following Unicode UAX #29 (`Indic_Conjunct_Break` / GB9c),
//! standard Brahmic akshar (orthographic syllable) grammar, and Southeast Asian syllable
//! structure:
//! - **Indic scripts** (Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu,
//!   Kannada, Malayalam): Virama/Halant conjunct clusters (`C [N] (H [ZWJ|ZWNJ] C [N])* M* S*`)
//!   are kept strictly intact as unbreakable akshar clusters.
//! - **Southeast Asian scripts** (Thai, Lao, Khmer, Myanmar): Orthographic syllable-level
//!   segmentation preserving leading vowels (`เ แ โ ใ ไ`), consonant clusters, tone marks,
//!   Khmer `Coeng` (`U+17D2`) subjoined consonants, Myanmar stacked consonants (`U+1039`) &
//!   `Asat` (`U+103A`) codas, and silenced `Thanthakhat` (`U+0E4C`) finals, emitting clean
//!   line-wrap break boundaries between syllables.

/// Supported Indic and Southeast Asian scripts for orthographic clustering and wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicSeaScript {
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Oriya,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
    Thai,
    Lao,
    Khmer,
    Myanmar,
}

impl IndicSeaScript {
    /// Returns `true` if this script uses Brahmic Virama/Halant akshar clusters.
    #[inline]
    pub const fn is_indic(self) -> bool {
        matches!(
            self,
            Self::Devanagari
                | Self::Bengali
                | Self::Gurmukhi
                | Self::Gujarati
                | Self::Oriya
                | Self::Tamil
                | Self::Telugu
                | Self::Kannada
                | Self::Malayalam
        )
    }

    /// Returns `true` if this script is a spaceless Southeast Asian script requiring
    /// syllable-level line-break boundaries.
    #[inline]
    pub const fn is_sea(self) -> bool {
        matches!(self, Self::Thai | Self::Lao | Self::Khmer | Self::Myanmar)
    }
}

/// Kind of orthographic cluster produced by [`segment_indic_sea_clusters`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClusterCategory {
    /// Indic akshar (consonant/conjunct or independent vowel + matras + modifiers).
    IndicAkshar,
    /// Southeast Asian syllable (Thai / Lao / Khmer / Myanmar).
    SeaSyllable,
    /// Whitespace or explicit separator.
    Whitespace,
    /// Punctuation or script-specific sign (e.g., Danda `।`, Double Danda `॥`, Khmer Khan `។`).
    Punctuation,
    /// Non-Indic / non-SEA character run unit.
    Other,
}

/// A segmented orthographic cluster with byte offsets and wrap-permission metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrthographicCluster {
    /// UTF-8 text of the cluster.
    pub text: String,
    /// Byte start offset in the source `&str`.
    pub byte_start: usize,
    /// Byte end offset (exclusive) in the source `&str`.
    pub byte_end: usize,
    /// Logical Unicode scalar start offset.
    pub char_start: usize,
    /// Number of Unicode scalar values in this cluster.
    pub char_len: usize,
    /// Detected Indic/SEA script, if any.
    pub script: Option<IndicSeaScript>,
    /// Semantic category of this cluster.
    pub category: ClusterCategory,
    /// `true` if line wrapping is permitted immediately BEFORE this cluster.
    pub can_break_before: bool,
    /// `true` if this cluster contains a Virama/Halant/Coeng/Stacked consonant conjunct.
    pub has_conjunct: bool,
}

/// Detect the [`IndicSeaScript`] of a Unicode scalar value, if it belongs to one.
#[inline]
pub const fn detect_indic_sea_script(ch: char) -> Option<IndicSeaScript> {
    let cp = ch as u32;
    match cp {
        0x0900..=0x097F | 0xA8E0..=0xA8FF => Some(IndicSeaScript::Devanagari),
        0x0980..=0x09FF => Some(IndicSeaScript::Bengali),
        0x0A00..=0x0A7F => Some(IndicSeaScript::Gurmukhi),
        0x0A80..=0x0AFF => Some(IndicSeaScript::Gujarati),
        0x0B00..=0x0B7F => Some(IndicSeaScript::Oriya),
        0x0B80..=0x0BFF => Some(IndicSeaScript::Tamil),
        0x0C00..=0x0C7F => Some(IndicSeaScript::Telugu),
        0x0C80..=0x0CFF => Some(IndicSeaScript::Kannada),
        0x0D00..=0x0D7F => Some(IndicSeaScript::Malayalam),
        0x0E00..=0x0E7F => Some(IndicSeaScript::Thai),
        0x0E80..=0x0EFF => Some(IndicSeaScript::Lao),
        0x1000..=0x109F | 0xAA60..=0xAA7F => Some(IndicSeaScript::Myanmar),
        0x1780..=0x17FF => Some(IndicSeaScript::Khmer),
        _ => None,
    }
}

// ============================================================================
// Indic Character Classification (Devanagari, Bengali, Tamil, & sibling scripts)
// ============================================================================

#[inline]
const fn is_indic_virama(ch: char) -> bool {
    matches!(
        ch as u32,
        0x094D // Devanagari Virama (Halant)
            | 0x09CD // Bengali Virama (Hasant)
            | 0x0A4D // Gurmukhi Virama
            | 0x0ACD // Gujarati Virama
            | 0x0B4D // Oriya Virama
            | 0x0BCD // Tamil Virama (Pulli)
            | 0x0C4D // Telugu Virama
            | 0x0CCD // Kannada Virama
            | 0x0D4D // Malayalam Virama
    )
}

#[inline]
const fn is_indic_nukta(ch: char) -> bool {
    matches!(
        ch as u32,
        0x093C | 0x09BC | 0x0A3C | 0x0ABC | 0x0B3C | 0x0CBC | 0x0D3B | 0x0D3C
    )
}

#[inline]
const fn is_indic_consonant(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        // Devanagari consonants + Nukta precomposed + Ra variants
        0x0915..=0x0939 | 0x0958..=0x095F | 0x0978..=0x097F
        // Bengali
        | 0x0995..=0x09B9 | 0x09CE | 0x09DC..=0x09DF | 0x09F0..=0x09F1
        // Gurmukhi
        | 0x0A15..=0x0A39 | 0x0A59..=0x0A5E
        // Gujarati
        | 0x0A95..=0x0AB9 | 0x0AF9
        // Oriya
        | 0x0B15..=0x0B39 | 0x0B5C..=0x0B5D | 0x0B5F | 0x0B71
        // Tamil
        | 0x0B95..=0x0BB9
        // Telugu
        | 0x0C15..=0x0C39 | 0x0C58..=0x0C5A
        // Kannada
        | 0x0C95..=0x0CB9 | 0x0CDE
        // Malayalam
        | 0x0D15..=0x0D3A
    )
}

#[inline]
const fn is_indic_independent_vowel(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0904..=0x0914 | 0x0960..=0x0961 | 0x0972..=0x0977 // Devanagari
        | 0x0985..=0x0994 | 0x09E0..=0x09E1 // Bengali
        | 0x0A05..=0x0A14 // Gurmukhi
        | 0x0A85..=0x0A94 | 0x0AE0..=0x0AE1 // Gujarati
        | 0x0B05..=0x0B14 | 0x0B60..=0x0B61 // Oriya
        | 0x0B85..=0x0B94 // Tamil
        | 0x0C05..=0x0C14 | 0x0C60..=0x0C61 // Telugu
        | 0x0C85..=0x0C94 | 0x0CE0..=0x0CE1 // Kannada
        | 0x0D05..=0x0D14 | 0x0D60..=0x0D61 // Malayalam
    )
}

#[inline]
const fn is_indic_matra(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        // Devanagari dependent vowels
        0x093A..=0x093B | 0x093E..=0x094C | 0x094E..=0x094F | 0x0955..=0x0957 | 0x0962..=0x0963
        // Bengali
        | 0x09BE..=0x09CC | 0x09D7 | 0x09E2..=0x09E3
        // Gurmukhi
        | 0x0A3E..=0x0A4C | 0x0A51
        // Gujarati
        | 0x0ABE..=0x0ACC | 0x0AE2..=0x0AE3
        // Oriya
        | 0x0B3E..=0x0B4C | 0x0B55..=0x0B57 | 0x0B62..=0x0B63
        // Tamil
        | 0x0BBE..=0x0BCC | 0x0BD7
        // Telugu
        | 0x0C3E..=0x0C4C | 0x0C55..=0x0C56 | 0x0C62..=0x0C63
        // Kannada
        | 0x0CBE..=0x0CCC | 0x0CD5..=0x0CD6 | 0x0CE2..=0x0CE3
        // Malayalam
        | 0x0D3E..=0x0D4C | 0x0D57 | 0x0D62..=0x0D63
    )
}

#[inline]
const fn is_indic_modifier(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x0900..=0x0903 | 0x0951..=0x0954 | 0xA8E0..=0xA8F1 // Devanagari Anusvara/Visarga/Vedic
        | 0x0981..=0x0983 | 0x09FE // Bengali
        | 0x0A01..=0x0A03 | 0x0A70..=0x0A71 | 0x0A75 // Gurmukhi
        | 0x0A81..=0x0A83 | 0x0AFA..=0x0AFF // Gujarati
        | 0x0B01..=0x0B03 // Oriya
        | 0x0B82..=0x0B83 // Tamil
        | 0x0C00..=0x0C04 // Telugu
        | 0x0C80..=0x0C83 // Kannada
        | 0x0D00..=0x0D03 // Malayalam
    )
}

#[inline]
const fn is_indic_punctuation(ch: char) -> bool {
    matches!(ch as u32, 0x0964 | 0x0965 | 0x0970 | 0x0971 | 0x09F7)
}

#[inline]
const fn is_join_control(ch: char) -> bool {
    ch == '\u{200C}' || ch == '\u{200D}'
}

/// Consume a single Indic akshar cluster starting at `idx`.
/// Returns `(end_idx, has_conjunct)`.
fn consume_indic_akshar(chars: &[char], idx: usize) -> (usize, bool) {
    let n = chars.len();
    let ch = chars[idx];
    let script = detect_indic_sea_script(ch);

    // Case 1: Consonant-headed akshar: C [N] ((H [Z] | [Z] H) C [N])* (H [Z] | M* S*)
    if is_indic_consonant(ch) {
        let mut i = idx + 1;
        let mut has_conjunct = false;

        // Optional Nukta on initial consonant
        if i < n && is_indic_nukta(chars[i]) {
            i += 1;
        }

        // Loop over Virama-linked conjunct consonants
        loop {
            let saved = i;
            // Optional ZWNJ/ZWJ before Virama
            let had_pre_join = if i < n && is_join_control(chars[i]) {
                i += 1;
                true
            } else {
                false
            };

            if i < n && is_indic_virama(chars[i]) && detect_indic_sea_script(chars[i]) == script {
                i += 1;
                // Optional ZWJ/ZWNJ after Virama
                if i < n && is_join_control(chars[i]) {
                    i += 1;
                }
                // Check if another consonant of the same script follows (forming a conjunct)
                if i < n
                    && is_indic_consonant(chars[i])
                    && detect_indic_sea_script(chars[i]) == script
                {
                    has_conjunct = true;
                    i += 1;
                    if i < n && is_indic_nukta(chars[i]) {
                        i += 1;
                    }
                    continue;
                }
                // Trailing dead-consonant Virama (e.g., word-final Halant) ends the akshar's consonant core.
                break;
            }
            if had_pre_join {
                i = saved;
            }
            break;
        }

        // Dependent vowel signs (Matras), Nukta, and syllable modifiers (Anusvara/Candrabindu/Visarga)
        while i < n
            && (is_indic_matra(chars[i]) || is_indic_modifier(chars[i]) || is_indic_nukta(chars[i]))
        {
            i += 1;
        }

        return (i, has_conjunct);
    }

    // Case 2: Independent vowel-headed akshar: V [N] M* S*
    if is_indic_independent_vowel(ch) {
        let mut i = idx + 1;
        while i < n
            && (is_indic_nukta(chars[i]) || is_indic_matra(chars[i]) || is_indic_modifier(chars[i]))
        {
            i += 1;
        }
        return (i, false);
    }

    // Case 3: Standalone Indic digit, punctuation, or stray combining mark
    (idx + 1, false)
}

// ============================================================================
// Thai & Lao Orthographic Syllable Segmentation
// ============================================================================

#[inline]
const fn is_thai_leading_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0E40..=0x0E44)
}

#[inline]
const fn is_thai_consonant(ch: char) -> bool {
    matches!(ch as u32, 0x0E01..=0x0E2E)
}

#[inline]
const fn is_thai_above_below_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0E31 | 0x0E34..=0x0E3A)
}

#[inline]
const fn is_thai_tone_or_diacritic(ch: char) -> bool {
    matches!(ch as u32, 0x0E47..=0x0E4E)
}

#[inline]
const fn is_thai_following_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0E30 | 0x0E32..=0x0E33 | 0x0E45)
}

#[inline]
const fn is_thai_post_modifier(ch: char) -> bool {
    // Mai Yamok (ๆ U+0E46) & Paiyannoi (ฯ U+0E2F) never start a line
    matches!(ch as u32, 0x0E2F | 0x0E46)
}

#[inline]
const fn is_thai_cluster_pair(c1: char, c2: char) -> bool {
    // Standard Thai true consonant clusters: C1 in {ก ข ค ต ป ผ พ บ} + C2 in {ร ล ว}
    let valid_c2 = matches!(c2, 'ร' | 'ล' | 'ว');
    if valid_c2 && matches!(c1, 'ก' | 'ข' | 'ค' | 'ต' | 'ป' | 'ผ' | 'พ' | 'บ' | 'ฟ')
    {
        return true;
    }
    // Leading ห (Ho Nam) before low-class sonorants {ง ญ น ม ย ร ล ว}
    c1 == 'ห' && matches!(c2, 'ง' | 'ญ' | 'น' | 'ม' | 'ย' | 'ร' | 'ล' | 'ว')
}

#[inline]
const fn is_thai_vowel_or_tone(ch: char) -> bool {
    is_thai_above_below_vowel(ch) || is_thai_tone_or_diacritic(ch) || is_thai_following_vowel(ch)
}

/// Consume a single Thai orthographic syllable starting at `idx`.
fn consume_thai_syllable(chars: &[char], idx: usize) -> usize {
    let n = chars.len();
    let mut i = idx;

    // 1. Optional leading vowel (เ แ โ ใ ไ)
    let has_leading_vowel = if i < n && is_thai_leading_vowel(chars[i]) {
        i += 1;
        true
    } else {
        false
    };

    // 2. Base onset consonant
    let onset = if i < n && is_thai_consonant(chars[i]) {
        let c = chars[i];
        i += 1;
        Some(c)
    } else {
        // Standalone leading vowel or symbol/digit
        return (idx + 1).max(i);
    };

    // 3. Optional cluster second consonant (e.g., ปร, กร, ขว, หม) when it is followed by a
    //    combining/following vowel or tone mark (confirming it belongs to this onset).
    if let Some(c1) = onset
        && i < n
        && is_thai_consonant(chars[i])
        && is_thai_cluster_pair(c1, chars[i])
        && i + 1 < n
        && is_thai_vowel_or_tone(chars[i + 1])
    {
        i += 1;
    }

    // 4. Combining above/below vowels & tone marks (Mai Han-Akat ั, Sara I/Ii/Ue/U/Uu, tones, Maitaikhu ็)
    let mut requires_coda = false;
    let mut has_explicit_vowel = has_leading_vowel;
    while i < n && (is_thai_above_below_vowel(chars[i]) || is_thai_tone_or_diacritic(chars[i])) {
        if chars[i] == '\u{0E31}' || chars[i] == '\u{0E47}' {
            requires_coda = true;
        }
        if is_thai_above_below_vowel(chars[i]) {
            has_explicit_vowel = true;
        }
        i += 1;
    }

    // 5. Following vowels (ะ า ำ ๅ) — note ะ (0E30) and ำ (0E33) close the syllable immediately.
    let mut closed_open_vowel = false;
    while i < n && is_thai_following_vowel(chars[i]) {
        has_explicit_vowel = true;
        if chars[i] == '\u{0E30}' || chars[i] == '\u{0E33}' {
            closed_open_vowel = true;
        }
        i += 1;
    }

    // 6. Optional final coda consonant:
    //    Attach a following bare consonant when:
    //    (a) It is silenced with Thanthakhat (การันต์ U+0E4C) — e.g., ย + ์
    //    (b) The syllable has an explicit vowel that accepts/requires a coda (not ะ/ำ),
    //        and the consonant is NOT itself followed by a vowel/tone (which would make it
    //        the onset of the next syllable) AND not followed by a cluster-forming consonant+vowel.
    if !closed_open_vowel
        && (requires_coda || has_explicit_vowel)
        && i < n
        && is_thai_consonant(chars[i])
    {
        let next_has_vowel = i + 1 < n && is_thai_vowel_or_tone(chars[i + 1]);
        let next_is_thanthakhat = i + 1 < n && chars[i + 1] == '\u{0E4C}';
        let next_starts_cluster = i + 2 < n
            && is_thai_consonant(chars[i + 1])
            && is_thai_cluster_pair(chars[i], chars[i + 1])
            && is_thai_vowel_or_tone(chars[i + 2]);
        // Only swallow a bare consonant as coda if it is at word end, before a leading vowel,
        // before a non-Thai char, or required by Mai Han-Akat (ั) / Maitaikhu (็), or before
        // another consonant that starts a new vowel-bearing syllable.
        let next_is_boundary = i + 1 >= n
            || is_thai_leading_vowel(chars[i + 1])
            || is_thai_post_modifier(chars[i + 1])
            || detect_indic_sea_script(chars[i + 1]) != Some(IndicSeaScript::Thai)
            || (i + 2 < n
                && is_thai_consonant(chars[i + 1])
                && is_thai_vowel_or_tone(chars[i + 2]));

        if next_is_thanthakhat {
            i += 2;
        } else if !next_has_vowel && !next_starts_cluster && (requires_coda || next_is_boundary) {
            i += 1;
        }
    }

    // 7. Attach any trailing silenced consonant + Thanthakhat (e.g., จารย์: ร coda + ย + ์)
    if i + 1 < n && is_thai_consonant(chars[i]) && chars[i + 1] == '\u{0E4C}' {
        i += 2;
    }

    // 8. Attach non-line-starting post modifiers (ๆ U+0E46, ฯ U+0E2F)
    while i < n && is_thai_post_modifier(chars[i]) {
        i += 1;
    }

    i
}

#[inline]
const fn is_lao_leading_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0EC0..=0x0EC4)
}

#[inline]
const fn is_lao_consonant(ch: char) -> bool {
    matches!(ch as u32, 0x0E81..=0x0EAE | 0x0EDC..=0x0EDF)
}

#[inline]
const fn is_lao_combining(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE
    )
}

#[inline]
const fn is_lao_following_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0EB0 | 0x0EB2..=0x0EB3 | 0x0EBD)
}

/// Consume a single Lao orthographic syllable starting at `idx`.
fn consume_lao_syllable(chars: &[char], idx: usize) -> usize {
    let n = chars.len();
    let mut i = idx;

    let has_leading = if i < n && is_lao_leading_vowel(chars[i]) {
        i += 1;
        true
    } else {
        false
    };

    if i < n && is_lao_consonant(chars[i]) {
        i += 1;
    } else {
        return (idx + 1).max(i);
    }

    let mut requires_coda = false;
    let mut has_vowel = has_leading;
    while i < n && is_lao_combining(chars[i]) {
        if chars[i] == '\u{0EB1}' {
            requires_coda = true;
        }
        has_vowel = true;
        i += 1;
    }

    let mut closed = false;
    while i < n && is_lao_following_vowel(chars[i]) {
        has_vowel = true;
        if chars[i] == '\u{0EB0}' || chars[i] == '\u{0EB3}' {
            closed = true;
        }
        i += 1;
    }

    if !closed && (requires_coda || has_vowel) && i < n && is_lao_consonant(chars[i]) {
        let next_has_vowel =
            i + 1 < n && (is_lao_combining(chars[i + 1]) || is_lao_following_vowel(chars[i + 1]));
        let next_is_boundary = i + 1 >= n
            || is_lao_leading_vowel(chars[i + 1])
            || detect_indic_sea_script(chars[i + 1]) != Some(IndicSeaScript::Lao)
            || (i + 2 < n
                && is_lao_consonant(chars[i + 1])
                && (is_lao_combining(chars[i + 2]) || is_lao_following_vowel(chars[i + 2])));
        if !next_has_vowel && (requires_coda || next_is_boundary) {
            i += 1;
        }
    }

    // Lao Ko La repetition sign (ໆ U+0EC6)
    while i < n && chars[i] == '\u{0EC6}' {
        i += 1;
    }

    i
}

// ============================================================================
// Khmer Orthographic Syllable Segmentation (Coeng U+17D2 subjoined clusters)
// ============================================================================

#[inline]
const fn is_khmer_consonant_or_ind_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x1780..=0x17B3)
}

#[inline]
const fn is_khmer_coeng(ch: char) -> bool {
    ch == '\u{17D2}'
}

#[inline]
const fn is_khmer_dependent_or_sign(ch: char) -> bool {
    matches!(ch as u32, 0x17B6..=0x17D1 | 0x17D3 | 0x17DD)
}

/// Consume a single Khmer orthographic syllable: `C (Coeng C)* (Reg|Vowel|Sign)*`.
fn consume_khmer_syllable(chars: &[char], idx: usize) -> (usize, bool) {
    let n = chars.len();
    if !is_khmer_consonant_or_ind_vowel(chars[idx]) {
        return (idx + 1, false);
    }
    let mut i = idx + 1;
    let mut has_conjunct = false;

    loop {
        if i + 1 < n && is_khmer_coeng(chars[i]) && is_khmer_consonant_or_ind_vowel(chars[i + 1]) {
            has_conjunct = true;
            i += 2;
            continue;
        }
        if i < n && is_khmer_dependent_or_sign(chars[i]) {
            i += 1;
            continue;
        }
        break;
    }

    (i, has_conjunct)
}

// ============================================================================
// Myanmar Orthographic Syllable Segmentation (Stacked U+1039 & Asat U+103A codas)
// ============================================================================

#[inline]
const fn is_myanmar_consonant(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1000..=0x102A | 0x103F | 0x1050..=0x1055 | 0x105A..=0x105D | 0x1061 | 0x1065..=0x1066 | 0x106E..=0x1070 | 0x1075..=0x1081 | 0x108E
    )
}

#[inline]
const fn is_myanmar_virama(ch: char) -> bool {
    ch == '\u{1039}'
}

#[inline]
const fn is_myanmar_asat(ch: char) -> bool {
    ch == '\u{103A}'
}

#[inline]
const fn is_myanmar_dependent(ch: char) -> bool {
    matches!(
        ch as u32,
        0x102B..=0x1038
            | 0x103A..=0x103E
            | 0x1056..=0x1059
            | 0x105E..=0x1060
            | 0x1062..=0x1064
            | 0x1067..=0x106D
            | 0x1071..=0x1074
            | 0x1082..=0x108D
            | 0x108F
            | 0x109A..=0x109D
    )
}

/// Consume a single Myanmar orthographic syllable:
/// `C (Virama C)* Dep* (C Asat Dep*)*`.
fn consume_myanmar_syllable(chars: &[char], idx: usize) -> (usize, bool) {
    let n = chars.len();
    if !is_myanmar_consonant(chars[idx]) {
        return (idx + 1, false);
    }
    let mut i = idx + 1;
    let mut has_conjunct = false;

    // Stacked consonants via Virama (U+1039) and Kinzi (nga + asat + virama + C)
    loop {
        if i + 1 < n && is_myanmar_virama(chars[i]) && is_myanmar_consonant(chars[i + 1]) {
            has_conjunct = true;
            i += 2;
            continue;
        }
        if i + 2 < n
            && is_myanmar_asat(chars[i])
            && is_myanmar_virama(chars[i + 1])
            && is_myanmar_consonant(chars[i + 2])
        {
            has_conjunct = true;
            i += 3;
            continue;
        }
        break;
    }

    // Medials, dependent vowels, tones, and signs
    while i < n && is_myanmar_dependent(chars[i]) {
        i += 1;
    }

    // Killed final consonant coda: C + Asat (U+103A) + optional tone marks
    if i + 1 < n && is_myanmar_consonant(chars[i]) && is_myanmar_asat(chars[i + 1]) {
        // Ensure it isn't a Kinzi sequence (nga + asat + virama + next_C)
        let is_kinzi = i + 2 < n && is_myanmar_virama(chars[i + 2]);
        if !is_kinzi {
            i += 2;
            while i < n && is_myanmar_dependent(chars[i]) {
                i += 1;
            }
        }
    }

    (i, has_conjunct)
}

// ============================================================================
// Public Segmentation & Line-Break Opportunity API
// ============================================================================

/// Segment `text` into orthographic clusters preserving Indic Virama/Halant akshars and
/// Southeast Asian (Thai/Lao/Khmer/Myanmar) syllables with line-break boundary flags.
pub fn segment_indic_sea_clusters(text: &str) -> Vec<OrthographicCluster> {
    let char_indices: Vec<(usize, char)> = text.char_indices().collect();
    let chars: Vec<char> = char_indices.iter().map(|&(_, c)| c).collect();
    let n = chars.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0usize;

    while i < n {
        let ch = chars[i];
        let byte_start = char_indices[i].0;
        let script = detect_indic_sea_script(ch);

        let (end, category, has_conjunct) = if ch.is_whitespace() {
            (i + 1, ClusterCategory::Whitespace, false)
        } else if let Some(sc) = script {
            if sc.is_indic() {
                if is_indic_punctuation(ch) {
                    (i + 1, ClusterCategory::Punctuation, false)
                } else {
                    let (e, conj) = consume_indic_akshar(&chars, i);
                    (e, ClusterCategory::IndicAkshar, conj)
                }
            } else {
                match sc {
                    IndicSeaScript::Thai => {
                        if matches!(ch as u32, 0x0E4F | 0x0E5A | 0x0E5B) {
                            (i + 1, ClusterCategory::Punctuation, false)
                        } else {
                            (
                                consume_thai_syllable(&chars, i),
                                ClusterCategory::SeaSyllable,
                                false,
                            )
                        }
                    }
                    IndicSeaScript::Lao => (
                        consume_lao_syllable(&chars, i),
                        ClusterCategory::SeaSyllable,
                        false,
                    ),
                    IndicSeaScript::Khmer => {
                        if matches!(ch as u32, 0x17D4..=0x17DC) {
                            (i + 1, ClusterCategory::Punctuation, false)
                        } else {
                            let (e, conj) = consume_khmer_syllable(&chars, i);
                            (e, ClusterCategory::SeaSyllable, conj)
                        }
                    }
                    IndicSeaScript::Myanmar => {
                        if matches!(ch as u32, 0x104A | 0x104B) {
                            (i + 1, ClusterCategory::Punctuation, false)
                        } else {
                            let (e, conj) = consume_myanmar_syllable(&chars, i);
                            (e, ClusterCategory::SeaSyllable, conj)
                        }
                    }
                    _ => (i + 1, ClusterCategory::Other, false),
                }
            }
        } else if ch.is_ascii_punctuation() {
            (i + 1, ClusterCategory::Punctuation, false)
        } else {
            (i + 1, ClusterCategory::Other, false)
        };

        let byte_end = if end < n {
            char_indices[end].0
        } else {
            text.len()
        };

        // Determine if line wrapping is allowed immediately BEFORE this cluster:
        // - Never break at offset 0.
        // - Never break before punctuation or whitespace.
        // - Allow break after whitespace.
        // - Allow break between consecutive SEA syllables (Thai/Lao/Khmer/Myanmar).
        // - Allow break at script transitions between SEA/Indic and other scripts (except before punct).
        // - Within an Indic word, Indic languages break at spaces (not mid-word between akshars),
        //   while still keeping each akshar strictly indivisible.
        let can_break_before = if out.is_empty()
            || category == ClusterCategory::Whitespace
            || category == ClusterCategory::Punctuation
        {
            false
        } else {
            let prev: &OrthographicCluster = &out[out.len() - 1];
            match prev.category {
                ClusterCategory::Whitespace => true,
                ClusterCategory::SeaSyllable => {
                    // Break freely between SEA syllables (Thai/Lao/Khmer/Myanmar) or transitioning out of SEA.
                    category == ClusterCategory::SeaSyllable || prev.script != script
                }
                ClusterCategory::IndicAkshar => {
                    // Do not break mid-word between Indic akshars of the same script;
                    // allow break when transitioning to a different script (e.g., SEA or Latin).
                    prev.script != script
                }
                ClusterCategory::Punctuation => true,
                ClusterCategory::Other => {
                    // Allow break when entering an SEA script from another script.
                    category == ClusterCategory::SeaSyllable
                }
            }
        };

        out.push(OrthographicCluster {
            text: text[byte_start..byte_end].to_string(),
            byte_start,
            byte_end,
            char_start: i,
            char_len: end - i,
            script,
            category,
            can_break_before,
            has_conjunct,
        });

        i = end;
    }

    out
}

/// Return all valid byte offsets in `text` where line wrapping may occur according to
/// Indic akshar preservation and Southeast Asian syllable-level wrapping rules.
pub fn indic_sea_break_opportunities(text: &str) -> Vec<usize> {
    segment_indic_sea_clusters(text)
        .into_iter()
        .filter(|c| c.can_break_before)
        .map(|c| c.byte_start)
        .collect()
}

/// Returns `true` if `byte_offset` is a permitted line-wrap boundary (never splitting inside an
/// Indic Virama conjunct/akshar or an SEA syllable).
pub fn can_wrap_between_indic_sea(text: &str, byte_offset: usize) -> bool {
    if byte_offset == 0 || byte_offset >= text.len() {
        return false;
    }
    segment_indic_sea_clusters(text)
        .into_iter()
        .any(|c| c.byte_start == byte_offset && c.can_break_before)
}

//! Pure-Rust Indic (9 scripts), Southeast Asian (Thai, Lao, Myanmar, Khmer), and
//! Old Hangul Jamo complex script syllable segmentation, decomposition, reordering,
//! and OpenType feature masking engine.
//!
//! Supported shaping models:
//! 1. **Indic (`deva`/`dev2`, `beng`/`bng2`, `guru`/`gur2`, `gujr`/`gjr2`, `orya`/`ory2`,
//!    `taml`/`tml2`, `telu`/`tel2`, `knda`/`knd2`, `mlym`/`mlm2`)**:
//!    - Canonical split two-part/three-part vowel decomposition (`O` -> `E` + `AA`, etc.)
//!    - Syllable state machine & dotted-circle (`U+25CC`) recovery
//!    - Script-specific base consonant discovery (`BasePosition::Last` vs `BasePosition::First`)
//!    - Reph (`Ra + Virama`) detection, `rphf` masking, and visual repositioning
//!    - Pre-base matra (`U+093F` etc.) left-reordering across single bases and half-form conjuncts
//!    - Full OpenType Indic feature masking (`nukt`, `akhn`, `rphf`, `rkrf`, `pref`, `blwf`,
//!      `abvf`, `half`, `pstf`, `vatu`, `cjct`, `init`, `pres`, `abvs`, `blws`, `psts`, `haln`)
//! 2. **Thai & Lao (`thai`, `lao `)**:
//!    - Thai `SARA AM` (`U+0E33`) -> `NIKHAHIT` (`U+0E4D`) + `SARA AA` (`U+0E32`) with tone-mark
//!      reordering (`<Base> <Tone> <SARA AM>` -> `<Base> <NIKHAHIT> <Tone> <SARA AA>`)
//!    - Lao `AM` (`U+0EB3`) -> `NIGGAHITA` (`U+0ECD`) + `AA` (`U+0EB2`) with tone-mark reordering
//! 3. **Myanmar (`mym2`)**:
//!    - Kinzi (`U+1004 U+103A U+1039`) detection & post-base movement
//!    - Pre-base vowel (`U+1031`) and Medial Ra (`U+103C`) left-reordering
//! 4. **Khmer (`khmr`)**:
//!    - Split vowel decomposition (`U+17BE`..`U+17C5`)
//!    - `Coeng + Ro` (`U+17D2 U+179A`) pre-base reordering (`pref`) and `cfar`/`blwf`/`pstf` masking
//! 5. **Hangul Old Jamo (`hang`)**:
//!    - `L+ V+ T*` archaic syllable segmentation, NFD decomposition before archaic jamo/tones,
//!      `ljmo`/`vjmo`/`tjmo` feature masking, and Bangjeom (`U+302E`/`U+302F`) tone reordering.

use super::{
    ComplexGlyphItem, DOTTED_CIRCLE, FEAT_ABVF, FEAT_ABVM, FEAT_ABVS, FEAT_AKHN, FEAT_BLWF,
    FEAT_BLWM, FEAT_BLWS, FEAT_CCMP, FEAT_CFAR, FEAT_CJCT, FEAT_DIST, FEAT_HALF, FEAT_HALN,
    FEAT_INIT, FEAT_LJMO, FEAT_LOCL, FEAT_MARK, FEAT_MKMK, FEAT_NUKT, FEAT_PREF, FEAT_PRES,
    FEAT_PSTF, FEAT_PSTS, FEAT_RKRF, FEAT_RPHF, FEAT_TJMO, FEAT_VATU, FEAT_VJMO,
};
use crate::renderer::shaping::buffer::{
    GLYPH_FLAG_CLUSTER_START, GLYPH_FLAG_IS_MARK, GLYPH_FLAG_UNSAFE_TO_BREAK,
};

// ============================================================================
// 1. Indic Script Configuration & Character Classification
// ============================================================================

/// The 9 major Indic scripts supported by the dedicated Indic shaping state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndicScript {
    Devanagari,
    Bengali,
    Gurmukhi,
    Gujarati,
    Oriya,
    Tamil,
    Telugu,
    Kannada,
    Malayalam,
}

/// Target visual position for a Reph (`Ra + Virama`) glyph inside an Indic syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RephPosition {
    /// Immediately after the main base consonant (Bengali, Gurmukhi, Oriya).
    AfterMain,
    /// After subjoined / below-base forms (Telugu, Kannada).
    AfterSub,
    /// After post-base consonants and matras (Devanagari, Gujarati).
    AfterPost,
    /// Before below-base / subjoined forms (Malayalam).
    BeforeSub,
    /// Remains in logical position (Tamil — no Reph reordering).
    Logical,
}

/// How Reph is formed in the script.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RephMode {
    /// Standard implicit `Ra + Virama` at start of syllable.
    Implicit,
    /// Explicit Reph only when joined with ZWJ.
    Explicit,
    /// Script does not form Reph.
    None,
}

/// Strategy for locating the primary base consonant in a multi-consonant Indic syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BasePosition {
    /// First consonant is the base; following virama-joined consonants form below/post forms
    /// (Telugu, Kannada, Tamil, Malayalam).
    First,
    /// Last non-post/below consonant is the base; preceding consonants form half-forms
    /// (Devanagari, Bengali, Gurmukhi, Gujarati, Oriya).
    Last,
}

/// Static per-script configuration parameters for Indic shaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicScriptConfig {
    pub script: IndicScript,
    pub v2_tag: [u8; 4],
    pub v1_tag: [u8; 4],
    pub virama: char,
    pub ra: char,
    pub nukta: Option<char>,
    pub reph_pos: RephPosition,
    pub reph_mode: RephMode,
    pub base_pos: BasePosition,
    pub has_pref_ra: bool,
}

impl IndicScript {
    /// Return the canonical [`IndicScriptConfig`] for this Indic script.
    pub const fn config(self) -> IndicScriptConfig {
        match self {
            Self::Devanagari => IndicScriptConfig {
                script: self,
                v2_tag: *b"dev2",
                v1_tag: *b"deva",
                virama: '\u{094D}',
                ra: '\u{0930}',
                nukta: Some('\u{093C}'),
                reph_pos: RephPosition::AfterPost,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::Last,
                has_pref_ra: false,
            },
            Self::Bengali => IndicScriptConfig {
                script: self,
                v2_tag: *b"bng2",
                v1_tag: *b"beng",
                virama: '\u{09CD}',
                ra: '\u{09B0}',
                nukta: Some('\u{09BC}'),
                reph_pos: RephPosition::AfterMain,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::Last,
                has_pref_ra: true,
            },
            Self::Gurmukhi => IndicScriptConfig {
                script: self,
                v2_tag: *b"gur2",
                v1_tag: *b"guru",
                virama: '\u{0A4D}',
                ra: '\u{0A30}',
                nukta: Some('\u{0A3C}'),
                reph_pos: RephPosition::AfterMain,
                reph_mode: RephMode::None,
                base_pos: BasePosition::Last,
                has_pref_ra: false,
            },
            Self::Gujarati => IndicScriptConfig {
                script: self,
                v2_tag: *b"gjr2",
                v1_tag: *b"gujr",
                virama: '\u{0ACD}',
                ra: '\u{0AB0}',
                nukta: Some('\u{0ABC}'),
                reph_pos: RephPosition::AfterPost,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::Last,
                has_pref_ra: false,
            },
            Self::Oriya => IndicScriptConfig {
                script: self,
                v2_tag: *b"ory2",
                v1_tag: *b"orya",
                virama: '\u{0B4D}',
                ra: '\u{0B30}',
                nukta: Some('\u{0B3C}'),
                reph_pos: RephPosition::AfterMain,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::Last,
                has_pref_ra: false,
            },
            Self::Tamil => IndicScriptConfig {
                script: self,
                v2_tag: *b"tml2",
                v1_tag: *b"taml",
                virama: '\u{0BCD}',
                ra: '\u{0BB0}',
                nukta: None,
                reph_pos: RephPosition::Logical,
                reph_mode: RephMode::None,
                base_pos: BasePosition::First,
                has_pref_ra: false,
            },
            Self::Telugu => IndicScriptConfig {
                script: self,
                v2_tag: *b"tel2",
                v1_tag: *b"telu",
                virama: '\u{0C4D}',
                ra: '\u{0C30}',
                nukta: Some('\u{0C3C}'),
                reph_pos: RephPosition::AfterPost,
                reph_mode: RephMode::Explicit,
                base_pos: BasePosition::First,
                has_pref_ra: true,
            },
            Self::Kannada => IndicScriptConfig {
                script: self,
                v2_tag: *b"knd2",
                v1_tag: *b"knda",
                virama: '\u{0CCD}',
                ra: '\u{0CB0}',
                nukta: Some('\u{0CBC}'),
                reph_pos: RephPosition::AfterPost,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::First,
                has_pref_ra: false,
            },
            Self::Malayalam => IndicScriptConfig {
                script: self,
                v2_tag: *b"mlm2",
                v1_tag: *b"mlym",
                virama: '\u{0D4D}',
                ra: '\u{0D30}',
                nukta: None,
                reph_pos: RephPosition::BeforeSub,
                reph_mode: RephMode::Implicit,
                base_pos: BasePosition::First,
                has_pref_ra: true,
            },
        }
    }
}

/// Detect which of the 9 Indic scripts `ch` belongs to, if any.
#[inline]
pub const fn detect_indic_script(ch: char) -> Option<IndicScript> {
    match ch as u32 {
        0x0900..=0x097F => Some(IndicScript::Devanagari),
        0x0980..=0x09FF => Some(IndicScript::Bengali),
        0x0A00..=0x0A7F => Some(IndicScript::Gurmukhi),
        0x0A80..=0x0AFF => Some(IndicScript::Gujarati),
        0x0B00..=0x0B7F => Some(IndicScript::Oriya),
        0x0B80..=0x0BFF => Some(IndicScript::Tamil),
        0x0C00..=0x0C7F => Some(IndicScript::Telugu),
        0x0C80..=0x0CFF => Some(IndicScript::Kannada),
        0x0D00..=0x0D7F => Some(IndicScript::Malayalam),
        _ => None,
    }
}

/// Map an OpenType v1 or v2 Indic script tag to [`IndicScript`].
#[inline]
pub const fn indic_script_from_tag(tag: [u8; 4]) -> Option<IndicScript> {
    match &tag {
        b"deva" | b"dev2" => Some(IndicScript::Devanagari),
        b"beng" | b"bng2" => Some(IndicScript::Bengali),
        b"guru" | b"gur2" => Some(IndicScript::Gurmukhi),
        b"gujr" | b"gjr2" => Some(IndicScript::Gujarati),
        b"orya" | b"ory2" => Some(IndicScript::Oriya),
        b"taml" | b"tml2" => Some(IndicScript::Tamil),
        b"telu" | b"tel2" => Some(IndicScript::Telugu),
        b"knda" | b"knd2" => Some(IndicScript::Kannada),
        b"mlym" | b"mlm2" => Some(IndicScript::Malayalam),
        _ => None,
    }
}

/// Indic syllable grammatical categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum IndicCategory {
    #[default]
    Other = 0,
    /// Regular consonant (`C`).
    Consonant = 1,
    /// Script Ra consonant (`Ra`) eligible for Reph / Vattu / Pref.
    Ra = 2,
    /// Independent vowel (`V`).
    IndependentVowel = 3,
    /// Dependent vowel matra (`M`).
    Matra = 4,
    /// Virama / Halant (`H`).
    Halant = 5,
    /// Nukta (`N`).
    Nukta = 6,
    /// Syllable modifier: Anusvara, Visarga, Candrabindu (`SM`).
    SyllableModifier = 7,
    /// Vedic tone / stress mark (`VD`).
    VedicMark = 8,
    /// Zero Width Joiner (`ZWJ`).
    Zwj = 9,
    /// Zero Width Non-Joiner (`ZWNJ`).
    Zwnj = 10,
    /// Dotted circle (`U+25CC`).
    DottedCircle = 11,
    /// Generic placeholder (`U+00A0`, `U+2010`, etc.).
    Placeholder = 12,
    /// Standalone symbol / digit / Avagraha / Om (`Symbol`).
    Symbol = 13,
    /// Reph (reclassified after initial Reph detection).
    Reph = 14,
}

impl IndicCategory {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Consonant,
            2 => Self::Ra,
            3 => Self::IndependentVowel,
            4 => Self::Matra,
            5 => Self::Halant,
            6 => Self::Nukta,
            7 => Self::SyllableModifier,
            8 => Self::VedicMark,
            9 => Self::Zwj,
            10 => Self::Zwnj,
            11 => Self::DottedCircle,
            12 => Self::Placeholder,
            13 => Self::Symbol,
            14 => Self::Reph,
            _ => Self::Other,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn is_consonant(self) -> bool {
        matches!(self, Self::Consonant | Self::Ra)
    }

    #[inline]
    pub const fn is_dependent(self) -> bool {
        matches!(
            self,
            Self::Matra | Self::Halant | Self::Nukta | Self::SyllableModifier | Self::VedicMark
        )
    }
}

/// Visual reordering position slot inside an Indic syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(u8)]
pub enum IndicMatraPosition {
    /// Start of syllable (left-reordering pre-base matras).
    PreM = 1,
    /// Pre-base consonant / half-forms before base.
    PreC = 2,
    /// Primary base consonant.
    BaseC = 3,
    /// Immediately after main base consonant.
    AfterMain = 4,
    /// Above-base marks/matras.
    AboveC = 5,
    /// Before below-base / subjoined forms.
    BeforeSub = 6,
    /// Below-base forms & matras.
    BelowC = 7,
    /// Immediately after below-base forms.
    AfterSub = 8,
    /// Post-base consonants & matras.
    PostC = 9,
    /// After post-base forms (Devanagari/Gujarati Reph target).
    AfterPost = 10,
    /// Final syllable modifiers (Anusvara, Visarga, Vedic marks).
    FinalC = 11,
    #[default]
    None = 0,
}

impl IndicMatraPosition {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PreM,
            2 => Self::PreC,
            3 => Self::BaseC,
            4 => Self::AfterMain,
            5 => Self::AboveC,
            6 => Self::BeforeSub,
            7 => Self::BelowC,
            8 => Self::AfterSub,
            9 => Self::PostC,
            10 => Self::AfterPost,
            11 => Self::FinalC,
            _ => Self::None,
        }
    }

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Classify an Indic codepoint into `(IndicCategory, IndicMatraPosition)`.
pub const fn classify_indic_char(
    ch: char,
    script: IndicScript,
) -> (IndicCategory, IndicMatraPosition) {
    let cp = ch as u32;
    let cfg = script.config();

    // Shared controls & generic bases
    if ch == DOTTED_CIRCLE {
        return (IndicCategory::DottedCircle, IndicMatraPosition::BaseC);
    }
    if ch == '\u{200D}' {
        return (IndicCategory::Zwj, IndicMatraPosition::None);
    }
    if ch == '\u{200C}' {
        return (IndicCategory::Zwnj, IndicMatraPosition::None);
    }
    if ch == '\u{00A0}' {
        return (IndicCategory::Placeholder, IndicMatraPosition::BaseC);
    }
    if ch == cfg.virama {
        return (IndicCategory::Halant, IndicMatraPosition::BelowC);
    }
    if ch == cfg.ra {
        return (IndicCategory::Ra, IndicMatraPosition::BaseC);
    }
    if matches!(cfg.nukta, Some(nukta) if ch == nukta) {
        return (IndicCategory::Nukta, IndicMatraPosition::BelowC);
    }

    // Vedic tone extensions shared across Indic scripts
    if matches!(cp, 0x0951..=0x0954 | 0x1CD0..=0x1CFF) {
        return (IndicCategory::VedicMark, IndicMatraPosition::FinalC);
    }

    match script {
        IndicScript::Devanagari => match cp {
            0x0900..=0x0903 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0904..=0x0914 | 0x0960..=0x0961 | 0x0972..=0x0977 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0915..=0x0939 | 0x0958..=0x095F | 0x0978..=0x097F => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x093F | 0x094E => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x093A | 0x0945..=0x0948 | 0x0955 => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0941..=0x0944 | 0x0956..=0x0957 | 0x0962..=0x0963 => {
                (IndicCategory::Matra, IndicMatraPosition::BelowC)
            }
            0x093B | 0x093E | 0x0940 | 0x0949..=0x094C | 0x094F => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x093D | 0x0950 | 0x0966..=0x096F => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Bengali => match cp {
            0x0981..=0x0983 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0985..=0x0994 | 0x09E0..=0x09E1 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0995..=0x09B9 | 0x09CE | 0x09DC..=0x09DF | 0x09F0..=0x09F1 => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x09BF | 0x09C7 | 0x09C8 => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x09C1..=0x09C4 | 0x09E2..=0x09E3 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x09BE | 0x09C0 | 0x09CB | 0x09CC | 0x09D7 => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x09BD | 0x09E6..=0x09EF => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Gurmukhi => match cp {
            0x0A01..=0x0A03 | 0x0A70..=0x0A71 => {
                (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC)
            }
            0x0A05..=0x0A14 | 0x0A72..=0x0A74 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0A15..=0x0A39 | 0x0A59..=0x0A5E => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x0A3F => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x0A47..=0x0A48 | 0x0A4B..=0x0A4C => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0A41..=0x0A42 | 0x0A75 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0A3E | 0x0A40 => (IndicCategory::Matra, IndicMatraPosition::PostC),
            0x0A66..=0x0A6F => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Gujarati => match cp {
            0x0A81..=0x0A83 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0A85..=0x0A94 | 0x0AE0..=0x0AE1 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0A95..=0x0AB9 | 0x0AF9 => (IndicCategory::Consonant, IndicMatraPosition::BaseC),
            0x0ABF => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x0AC5 | 0x0AC7..=0x0AC8 => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0AC1..=0x0AC4 | 0x0AE2..=0x0AE3 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0ABE | 0x0AC0 | 0x0AC9 | 0x0ACB..=0x0ACC => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x0ABD | 0x0AD0 | 0x0AE6..=0x0AEF => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Oriya => match cp {
            0x0B01..=0x0B03 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0B05..=0x0B14 | 0x0B60..=0x0B61 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0B15..=0x0B39 | 0x0B5C..=0x0B5F | 0x0B71 => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x0B47 => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x0B3F | 0x0B56 => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0B41..=0x0B44 | 0x0B62..=0x0B63 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0B3E | 0x0B40 | 0x0B48 | 0x0B4B..=0x0B4C | 0x0B57 => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x0B3D | 0x0B66..=0x0B6F => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Tamil => match cp {
            0x0B82..=0x0B83 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0B85..=0x0B94 => (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC),
            0x0B95..=0x0BB9 => (IndicCategory::Consonant, IndicMatraPosition::BaseC),
            0x0BC6..=0x0BC8 => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x0BC0 => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0BBE | 0x0BBF | 0x0BC1..=0x0BC2 | 0x0BCA..=0x0BCC | 0x0BD7 => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x0BD0 | 0x0BE6..=0x0BEF => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Telugu => match cp {
            0x0C00..=0x0C04 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0C05..=0x0C14 | 0x0C60..=0x0C61 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0C15..=0x0C39 | 0x0C58..=0x0C5A => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x0C3E..=0x0C40 | 0x0C46..=0x0C48 | 0x0C4A..=0x0C4C | 0x0C55 => {
                (IndicCategory::Matra, IndicMatraPosition::AboveC)
            }
            0x0C56 | 0x0C62..=0x0C63 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0C41..=0x0C44 => (IndicCategory::Matra, IndicMatraPosition::PostC),
            0x0C3D | 0x0C66..=0x0C6F => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Kannada => match cp {
            0x0C80..=0x0C83 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0C85..=0x0C94 | 0x0CE0..=0x0CE1 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0C95..=0x0CB9 | 0x0CDE => (IndicCategory::Consonant, IndicMatraPosition::BaseC),
            0x0CBF | 0x0CC6 => (IndicCategory::Matra, IndicMatraPosition::AboveC),
            0x0CE2..=0x0CE3 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0CBE | 0x0CC0..=0x0CC4 | 0x0CC7..=0x0CC8 | 0x0CCA..=0x0CCC | 0x0CD5..=0x0CD6 => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x0CBD | 0x0CE6..=0x0CEF => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
        IndicScript::Malayalam => match cp {
            0x0D00..=0x0D03 => (IndicCategory::SyllableModifier, IndicMatraPosition::FinalC),
            0x0D05..=0x0D14 | 0x0D60..=0x0D61 => {
                (IndicCategory::IndependentVowel, IndicMatraPosition::BaseC)
            }
            0x0D15..=0x0D3A | 0x0D7A..=0x0D7F => {
                (IndicCategory::Consonant, IndicMatraPosition::BaseC)
            }
            0x0D46..=0x0D48 => (IndicCategory::Matra, IndicMatraPosition::PreM),
            0x0D41..=0x0D44 | 0x0D62..=0x0D63 => (IndicCategory::Matra, IndicMatraPosition::BelowC),
            0x0D3E..=0x0D40 | 0x0D4A..=0x0D4C | 0x0D57 => {
                (IndicCategory::Matra, IndicMatraPosition::PostC)
            }
            0x0D3D | 0x0D66..=0x0D6F => (IndicCategory::Symbol, IndicMatraPosition::BaseC),
            _ => (IndicCategory::Other, IndicMatraPosition::None),
        },
    }
}

// ============================================================================
// 2. Indic Split Vowel Decomposition & Nukta Canonicalization
// ============================================================================

/// Decompose multi-part Indic dependent vowels into their canonical two-part or three-part
/// visual components (`O` -> `E` + `AA`, `AU` -> `E` + `AU_LENGTH`, etc.).
pub fn decompose_indic_split_vowel(ch: char) -> Option<&'static [char]> {
    match ch {
        // Bengali
        '\u{09CB}' => Some(&['\u{09C7}', '\u{09BE}']), // O = E + AA
        '\u{09CC}' => Some(&['\u{09C7}', '\u{09D7}']), // AU = E + AU LENGTH MARK
        // Oriya
        '\u{0B48}' => Some(&['\u{0B47}', '\u{0B56}']), // AI = E + AI LENGTH MARK
        '\u{0B4B}' => Some(&['\u{0B47}', '\u{0B3E}']), // O = E + AA
        '\u{0B4C}' => Some(&['\u{0B47}', '\u{0B57}']), // AU = E + AU LENGTH MARK
        // Tamil
        '\u{0BCA}' => Some(&['\u{0BC6}', '\u{0BBE}']), // O = E + AA
        '\u{0BCB}' => Some(&['\u{0BC7}', '\u{0BBE}']), // OO = EE + AA
        '\u{0BCC}' => Some(&['\u{0BC6}', '\u{0BD7}']), // AU = E + AU LENGTH MARK
        // Telugu
        '\u{0C48}' => Some(&['\u{0C46}', '\u{0C56}']), // AI = E + AI LENGTH MARK
        // Kannada
        '\u{0CC0}' => Some(&['\u{0CBF}', '\u{0CD5}']), // II = I + LENGTH MARK
        '\u{0CC7}' => Some(&['\u{0CC6}', '\u{0CD5}']), // EE = E + LENGTH MARK
        '\u{0CC8}' => Some(&['\u{0CC6}', '\u{0CD6}']), // AI = E + AI LENGTH MARK
        '\u{0CCA}' => Some(&['\u{0CC6}', '\u{0CC2}']), // O = E + UU
        '\u{0CCB}' => Some(&['\u{0CC6}', '\u{0CC2}', '\u{0CD5}']), // OO = E + UU + LENGTH MARK
        // Malayalam
        '\u{0D4A}' => Some(&['\u{0D46}', '\u{0D3E}']), // O = E + AA
        '\u{0D4B}' => Some(&['\u{0D47}', '\u{0D3E}']), // OO = EE + AA
        '\u{0D4C}' => Some(&['\u{0D46}', '\u{0D57}']), // AU = E + AU LENGTH MARK
        _ => None,
    }
}

/// Expand all split Indic vowels in `items`, preserving cluster indices and updating categories.
fn expand_indic_split_vowels(items: &mut Vec<ComplexGlyphItem>, script: IndicScript) -> usize {
    let mut decomposed = 0usize;
    let mut out = Vec::with_capacity(items.len());
    for item in items.iter() {
        if let Some(parts) = decompose_indic_split_vowel(item.codepoint) {
            decomposed += 1;
            for (idx, &cp) in parts.iter().enumerate() {
                let (cat, pos) = classify_indic_char(cp, script);
                let mut piece = *item;
                piece.codepoint = cp;
                piece.category = cat.as_u8();
                piece.position = pos.as_u8();
                piece.is_decomposed = true;
                if idx > 0 {
                    piece.flags &= !GLYPH_FLAG_CLUSTER_START;
                    piece.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                }
                if cat.is_dependent() {
                    piece.flags |= GLYPH_FLAG_IS_MARK;
                }
                out.push(piece);
            }
        } else {
            out.push(*item);
        }
    }
    if decomposed > 0 {
        *items = out;
    }
    decomposed
}

// ============================================================================
// 3. Indic Syllable State Machine, Reph & Pre-Base Matra Reordering
// ============================================================================

/// Grammatical type of an Indic syllable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum IndicSyllableType {
    ConsonantSyllable = 0,
    VowelSyllable = 1,
    StandaloneCluster = 2,
    SymbolCluster = 3,
    BrokenCluster = 4,
    NonIndic = 5,
}

impl IndicSyllableType {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Identified Indic syllable span with base consonant and Reph metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IndicSyllableSpan {
    pub start: usize,
    pub end: usize,
    pub kind: IndicSyllableType,
    pub syllable_id: u32,
    pub base_offset: usize,
    pub has_reph: bool,
    pub has_dotted_circle: bool,
}

/// Summary report returned by [`shape_indic_sequence`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndicShapingReport {
    pub syllables: Vec<IndicSyllableSpan>,
    pub dotted_circles_inserted: usize,
    pub reordered_count: usize,
    pub decomposed_count: usize,
}

/// Segment an Indic glyph sequence into grammatical syllables.
fn segment_indic_syllables(
    items: &mut [ComplexGlyphItem],
    script: IndicScript,
) -> Vec<IndicSyllableSpan> {
    for g in items.iter_mut() {
        let (cat, pos) = classify_indic_char(g.codepoint, script);
        g.category = cat.as_u8();
        g.position = pos.as_u8();
        if cat.is_dependent() {
            g.flags |= GLYPH_FLAG_IS_MARK;
        }
    }

    let n = items.len();
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut next_sid = 1u32;

    while pos < n {
        let (end, kind) = match_indic_syllable_at(items, pos);
        let safe_end = end.max(pos + 1).min(n);
        let sid = next_sid;
        next_sid = next_sid.saturating_add(1);

        let cluster = items[pos].cluster;
        for (off, g) in items[pos..safe_end].iter_mut().enumerate() {
            g.syllable_id = sid;
            g.syllable_kind = kind.as_u8();
            if kind != IndicSyllableType::NonIndic {
                g.cluster = cluster;
            }
            if off == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
            } else if kind != IndicSyllableType::NonIndic {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
        }

        spans.push(IndicSyllableSpan {
            start: pos,
            end: safe_end,
            kind,
            syllable_id: sid,
            base_offset: 0,
            has_reph: false,
            has_dotted_circle: items[pos..safe_end]
                .iter()
                .any(|g| g.codepoint == DOTTED_CIRCLE),
        });
        pos = safe_end;
    }

    spans
}

fn match_indic_syllable_at(items: &[ComplexGlyphItem], start: usize) -> (usize, IndicSyllableType) {
    let n = items.len();
    let c0 = IndicCategory::from_u8(items[start].category);

    match c0 {
        IndicCategory::Consonant | IndicCategory::Ra => {
            let mut p = start;
            // Consume consonant clusters joined by Halant (+ optional Nukta / ZWJ / ZWNJ)
            loop {
                p += 1; // consume C/Ra
                // Optional Nukta(s)
                while p < n && IndicCategory::from_u8(items[p].category) == IndicCategory::Nukta {
                    p += 1;
                }
                // Check for Halant
                let mut halant_pos = p;
                if halant_pos < n
                    && matches!(
                        IndicCategory::from_u8(items[halant_pos].category),
                        IndicCategory::Zwj | IndicCategory::Zwnj
                    )
                {
                    // ZWJ/ZWNJ before Halant (e.g., eyelash Ra or explicit halant prevention)
                    if halant_pos + 1 < n
                        && IndicCategory::from_u8(items[halant_pos + 1].category)
                            == IndicCategory::Halant
                    {
                        halant_pos += 1;
                    }
                }
                if halant_pos < n
                    && IndicCategory::from_u8(items[halant_pos].category) == IndicCategory::Halant
                {
                    p = halant_pos + 1;
                    // Optional ZWJ/ZWNJ after Halant
                    let mut saw_zwnj = false;
                    if p < n {
                        match IndicCategory::from_u8(items[p].category) {
                            IndicCategory::Zwj => p += 1,
                            IndicCategory::Zwnj => {
                                saw_zwnj = true;
                                p += 1;
                            }
                            _ => {}
                        }
                    }
                    // If followed by another consonant (and not explicitly broken by ZWNJ), continue
                    if !saw_zwnj
                        && p < n
                        && IndicCategory::from_u8(items[p].category).is_consonant()
                    {
                        continue;
                    }
                    // Trailing halant (explicit virama / dead consonant)
                    p = consume_indic_tail(items, p, false);
                    return (p, IndicSyllableType::ConsonantSyllable);
                }
                break;
            }
            p = consume_indic_tail(items, p, true);
            (p, IndicSyllableType::ConsonantSyllable)
        }
        IndicCategory::IndependentVowel => {
            let mut p = start + 1;
            while p < n && IndicCategory::from_u8(items[p].category) == IndicCategory::Nukta {
                p += 1;
            }
            p = consume_indic_tail(items, p, true);
            (p, IndicSyllableType::VowelSyllable)
        }
        IndicCategory::DottedCircle | IndicCategory::Placeholder => {
            let p = consume_indic_tail(items, start + 1, true);
            (p, IndicSyllableType::StandaloneCluster)
        }
        IndicCategory::Symbol => (start + 1, IndicSyllableType::SymbolCluster),
        IndicCategory::Other | IndicCategory::Zwj | IndicCategory::Zwnj => {
            (start + 1, IndicSyllableType::NonIndic)
        }
        // Orphaned Matra / Halant / Nukta / SyllableModifier / VedicMark -> BrokenCluster
        _ => {
            let p = consume_indic_tail(items, start + 1, true);
            (p, IndicSyllableType::BrokenCluster)
        }
    }
}

/// Consume trailing matras, nuktas, halants, syllable modifiers (Anusvara/Visarga), and Vedic marks.
fn consume_indic_tail(items: &[ComplexGlyphItem], mut p: usize, allow_matras: bool) -> usize {
    let n = items.len();
    while p < n {
        match IndicCategory::from_u8(items[p].category) {
            IndicCategory::Matra | IndicCategory::Nukta if allow_matras => p += 1,
            IndicCategory::SyllableModifier | IndicCategory::VedicMark => p += 1,
            IndicCategory::Halant if allow_matras => p += 1,
            _ => break,
        }
    }
    p
}

/// Insert dotted circles (`U+25CC`) at the start of every broken Indic syllable.
fn insert_indic_dotted_circles(
    items: &mut Vec<ComplexGlyphItem>,
    syllables: &mut [IndicSyllableSpan],
    dotted_circle_gid: u16,
) -> usize {
    let mut inserted = 0usize;
    let mut rebuilt = Vec::with_capacity(items.len() + syllables.len());

    for span in syllables.iter_mut() {
        let new_start = rebuilt.len();
        let slice = &items[span.start..span.end];
        if span.kind == IndicSyllableType::BrokenCluster
            && !span.has_dotted_circle
            && !slice.is_empty()
        {
            let first = slice[0];
            let mut dc = ComplexGlyphItem::dotted_circle(
                dotted_circle_gid,
                first.cluster,
                first.original_index,
            );
            dc.syllable_id = span.syllable_id;
            dc.syllable_kind = span.kind.as_u8();
            dc.category = IndicCategory::DottedCircle.as_u8();
            dc.position = IndicMatraPosition::BaseC.as_u8();
            dc.flags |= GLYPH_FLAG_CLUSTER_START;
            rebuilt.push(dc);
            inserted += 1;

            for &orig in slice {
                let mut g = orig;
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                rebuilt.push(g);
            }
            span.has_dotted_circle = true;
        } else {
            rebuilt.extend_from_slice(slice);
        }
        span.start = new_start;
        span.end = rebuilt.len();
    }

    if inserted > 0 {
        *items = rebuilt;
    }
    inserted
}

/// Perform initial Indic reordering, Reph detection/movement, pre-base matra left-reordering,
/// and OpenType Indic feature mask assignment over all syllables.
fn reorder_and_mask_indic_syllables(
    items: &mut [ComplexGlyphItem],
    syllables: &mut [IndicSyllableSpan],
    script: IndicScript,
) -> usize {
    let cfg = script.config();
    let global_mask = FEAT_LOCL
        | FEAT_CCMP
        | FEAT_NUKT
        | FEAT_AKHN
        | FEAT_PRES
        | FEAT_ABVS
        | FEAT_BLWS
        | FEAT_PSTS
        | FEAT_HALN
        | FEAT_DIST
        | FEAT_ABVM
        | FEAT_BLWM;

    let mut total_reordered = 0usize;

    for (syllable_idx, span) in syllables.iter_mut().enumerate() {
        if span.start >= span.end {
            continue;
        }
        let slice = &mut items[span.start..span.end];
        if span.kind == IndicSyllableType::NonIndic || span.kind == IndicSyllableType::SymbolCluster
        {
            for g in slice.iter_mut() {
                g.add_feature(FEAT_LOCL | FEAT_CCMP);
            }
            continue;
        }

        let before_order: Vec<u32> = slice.iter().map(|g| g.original_index).collect();

        // Step 1: Detect initial Reph (`Ra + Virama` followed by at least one consonant,
        // and NOT followed by ZWJ/ZWNJ which requests eyelash Ra or explicit halant).
        let mut has_reph = false;
        let mut reph_len = 0usize;
        if cfg.reph_mode == RephMode::Implicit
            && slice.len() >= 3
            && IndicCategory::from_u8(slice[0].category) == IndicCategory::Ra
            && IndicCategory::from_u8(slice[1].category) == IndicCategory::Halant
            && IndicCategory::from_u8(slice[2].category).is_consonant()
        {
            has_reph = true;
            reph_len = 2;
        } else if cfg.reph_mode == RephMode::Explicit
            && slice.len() >= 4
            && IndicCategory::from_u8(slice[0].category) == IndicCategory::Ra
            && IndicCategory::from_u8(slice[1].category) == IndicCategory::Halant
            && IndicCategory::from_u8(slice[2].category) == IndicCategory::Zwj
            && IndicCategory::from_u8(slice[3].category).is_consonant()
        {
            has_reph = true;
            reph_len = 3;
        }
        span.has_reph = has_reph;

        // Step 2: Locate the primary base consonant index within `slice[reph_len..]`.
        let consonant_indices: Vec<usize> = slice
            .iter()
            .enumerate()
            .skip(reph_len)
            .filter(|(_, g)| {
                matches!(
                    IndicCategory::from_u8(g.category),
                    IndicCategory::Consonant
                        | IndicCategory::Ra
                        | IndicCategory::IndependentVowel
                        | IndicCategory::DottedCircle
                        | IndicCategory::Placeholder
                )
            })
            .map(|(i, _)| i)
            .collect();

        let base_idx = if consonant_indices.is_empty() {
            reph_len.min(slice.len().saturating_sub(1))
        } else {
            match cfg.base_pos {
                BasePosition::First => consonant_indices[0],
                BasePosition::Last => {
                    // For `BasePosition::Last` (Devanagari/Bengali/Gujarati/Oriya/Gurmukhi):
                    // pick the last consonant that is not followed by an explicit trailing halant
                    // unless it is the only consonant, or simply the final consonant in the stack.
                    *consonant_indices.last().unwrap_or(&0)
                }
            }
        };
        span.base_offset = base_idx;

        // Step 3: Assign positional roles & feature masks before moving glyphs.
        for (i, g) in slice.iter_mut().enumerate() {
            g.add_feature(global_mask);
            let cat = IndicCategory::from_u8(g.category);

            if has_reph && i < reph_len {
                g.add_feature(FEAT_RPHF);
                g.category = IndicCategory::Reph.as_u8();
                g.position = match cfg.reph_pos {
                    RephPosition::AfterMain => IndicMatraPosition::AfterMain.as_u8(),
                    RephPosition::AfterSub => IndicMatraPosition::AfterSub.as_u8(),
                    RephPosition::AfterPost => IndicMatraPosition::AfterPost.as_u8(),
                    RephPosition::BeforeSub => IndicMatraPosition::BeforeSub.as_u8(),
                    RephPosition::Logical => IndicMatraPosition::PreC.as_u8(),
                };
                continue;
            }

            if i < base_idx {
                // Pre-base consonant / halant sequence receives `half` / `rkrf` / `vatu` / `cjct`
                if cat.is_consonant() || cat == IndicCategory::Halant || cat == IndicCategory::Nukta
                {
                    g.position = IndicMatraPosition::PreC.as_u8();
                    g.add_feature(FEAT_HALF | FEAT_RKRF | FEAT_VATU | FEAT_CJCT);
                }
            } else if i == base_idx {
                g.position = IndicMatraPosition::BaseC.as_u8();
                g.add_feature(FEAT_CJCT);
            } else {
                // Post-base items: below/post consonants, pre-base matras, above/below/post matras
                match cat {
                    IndicCategory::Ra if cfg.has_pref_ra => {
                        g.position = IndicMatraPosition::PreM.as_u8();
                        g.add_feature(FEAT_PREF | FEAT_BLWF | FEAT_VATU);
                    }
                    IndicCategory::Consonant | IndicCategory::Ra => {
                        g.position = IndicMatraPosition::BelowC.as_u8();
                        g.add_feature(FEAT_BLWF | FEAT_PSTF | FEAT_VATU | FEAT_CJCT);
                    }
                    IndicCategory::Halant => {
                        // Halant after base or joining post-base consonants
                        g.position = IndicMatraPosition::BelowC.as_u8();
                        g.add_feature(FEAT_BLWF | FEAT_PSTF | FEAT_HALN | FEAT_VATU);
                    }
                    IndicCategory::Matra => {
                        let mpos = IndicMatraPosition::from_u8(g.position);
                        match mpos {
                            IndicMatraPosition::PreM => {
                                g.add_feature(FEAT_PREF);
                                if syllable_idx == 0 {
                                    g.add_feature(FEAT_INIT);
                                }
                            }
                            IndicMatraPosition::AboveC => g.add_feature(FEAT_ABVF),
                            IndicMatraPosition::BelowC => g.add_feature(FEAT_BLWF),
                            IndicMatraPosition::PostC => g.add_feature(FEAT_PSTF),
                            _ => {}
                        }
                    }
                    IndicCategory::SyllableModifier | IndicCategory::VedicMark => {
                        g.position = IndicMatraPosition::FinalC.as_u8();
                    }
                    _ => {}
                }
            }
        }

        // Step 4: Reorder Pre-base Matras (`PreM`) left of the consonant cluster (respecting ZWNJ
        // barriers!), and reposition Reph to its target `RephPosition`!
        reorder_indic_syllable_slice(slice, has_reph, reph_len, cfg.reph_pos);

        // Step 5: Restore cluster-start / unsafe-to-break flags and recompute base_offset
        for (i, g) in slice.iter_mut().enumerate() {
            if i == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
                g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            } else {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
        }
        if let Some(new_base) = slice
            .iter()
            .position(|g| IndicMatraPosition::from_u8(g.position) == IndicMatraPosition::BaseC)
        {
            span.base_offset = new_base;
        }

        for (i, g) in slice.iter().enumerate() {
            if g.original_index != before_order[i] {
                total_reordered += 1;
            }
        }
    }

    total_reordered
}

/// Reorder a single Indic syllable slice in-place:
/// 1. Pull pre-base matras (`PreM`) left to the start of the syllable (or right after an explicit
///    `ZWNJ` barrier before the base consonant).
/// 2. Move Reph (`slice[0..reph_len]` tagged `IndicCategory::Reph`) to its script-specific visual
///    position (`AfterMain`, `BeforeSub`, `AfterSub`, `AfterPost`).
fn reorder_indic_syllable_slice(
    slice: &mut [ComplexGlyphItem],
    has_reph: bool,
    reph_len: usize,
    reph_pos: RephPosition,
) {
    if slice.len() <= 1 {
        return;
    }

    // 1. Extract Reph items if they should move from logical start to a post-base position.
    let mut reph_items = Vec::new();
    let mut working: Vec<ComplexGlyphItem> = if has_reph && reph_pos != RephPosition::Logical {
        reph_items.extend_from_slice(&slice[..reph_len]);
        slice[reph_len..].to_vec()
    } else {
        slice.to_vec()
    };

    // 2. Move any PreM matras left of the base/half-form consonant cluster.
    // Respect ZWNJ barriers: if there is a `ZWNJ` between an earlier half-form and the base,
    // the pre-base matra lands right after that `ZWNJ`, not across it.
    let pre_positions: Vec<usize> = working
        .iter()
        .enumerate()
        .filter(|(_, g)| IndicMatraPosition::from_u8(g.position) == IndicMatraPosition::PreM)
        .map(|(i, _)| i)
        .collect();

    if !pre_positions.is_empty() {
        let base_in_work = working
            .iter()
            .position(|g| IndicMatraPosition::from_u8(g.position) == IndicMatraPosition::BaseC)
            .unwrap_or(0);

        // Scan backwards from `base_in_work` to find the earliest pre-base consonant without
        // crossing a `ZWNJ`.
        let mut target_insert = 0usize;
        for idx in (0..base_in_work).rev() {
            if IndicCategory::from_u8(working[idx].category) == IndicCategory::Zwnj {
                target_insert = idx + 1;
                break;
            }
        }

        let mut extracted_pre = Vec::with_capacity(pre_positions.len());
        let mut remaining = Vec::with_capacity(working.len());
        let mut adjusted_insert = target_insert;

        for (i, g) in working.into_iter().enumerate() {
            if pre_positions.contains(&i) {
                extracted_pre.push(g);
                if i < target_insert {
                    adjusted_insert = adjusted_insert.saturating_sub(1);
                }
            } else {
                remaining.push(g);
            }
        }

        let insert_at = adjusted_insert.min(remaining.len());
        let mut merged = Vec::with_capacity(remaining.len() + extracted_pre.len());
        merged.extend_from_slice(&remaining[..insert_at]);
        merged.extend(extracted_pre);
        merged.extend_from_slice(&remaining[insert_at..]);
        working = merged;
    }

    // 3. Reinsert Reph at its script-specific visual target slot.
    if !reph_items.is_empty() {
        let target_rank = match reph_pos {
            RephPosition::AfterMain => IndicMatraPosition::AfterMain,
            RephPosition::BeforeSub => IndicMatraPosition::BeforeSub,
            RephPosition::AfterSub => IndicMatraPosition::AfterSub,
            RephPosition::AfterPost => IndicMatraPosition::AfterPost,
            RephPosition::Logical => IndicMatraPosition::PreC,
        };

        // Find the first glyph whose position rank is strictly greater than `target_rank`
        // (e.g., for `AfterPost`, Reph goes after post-base matras and before `FinalC`
        // Anusvara/Visarga/Vedic marks!).
        let insert_at = working
            .iter()
            .position(|g| {
                let p = IndicMatraPosition::from_u8(g.position);
                p != IndicMatraPosition::None && p > target_rank
            })
            .unwrap_or(working.len());

        let mut merged = Vec::with_capacity(working.len() + reph_items.len());
        merged.extend_from_slice(&working[..insert_at]);
        merged.extend(reph_items);
        merged.extend_from_slice(&working[insert_at..]);
        working = merged;
    }

    if working.len() == slice.len() {
        slice.copy_from_slice(&working);
    }
}

/// Run the full Indic shaping pipeline over `items` for `script`:
/// 1. Split two-part / three-part vowel decomposition
/// 2. Indic syllable segmentation
/// 3. Dotted-circle (`U+25CC`) insertion for broken syllables
/// 4. Reph detection & repositioning + pre-base matra left-reordering + OpenType feature masking
pub fn shape_indic_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    script: IndicScript,
    insert_dotted_circles: bool,
    dotted_circle_gid: u16,
) -> IndicShapingReport {
    let decomposed_count = expand_indic_split_vowels(items, script);
    let mut syllables = segment_indic_syllables(items, script);
    let dotted_circles_inserted = if insert_dotted_circles {
        insert_indic_dotted_circles(items, &mut syllables, dotted_circle_gid)
    } else {
        0
    };
    let reordered_count = reorder_and_mask_indic_syllables(items, &mut syllables, script);

    IndicShapingReport {
        syllables,
        dotted_circles_inserted,
        reordered_count,
        decomposed_count,
    }
}

// ============================================================================
// 4. SEA Shaper — Thai & Lao (`SARA AM` / `AM` Decomposition & Tone Reordering)
// ============================================================================

/// Summary report shared by the Southeast Asian shapers (Thai/Lao, Myanmar, Khmer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SeaShapingReport {
    pub cluster_count: usize,
    pub decomposed_count: usize,
    pub reordered_count: usize,
    pub dotted_circles_inserted: usize,
}

/// Character classification for Thai (`U+0E00..=U+0E7F`) and Lao (`U+0E80..=U+0EFF`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ThaiLaoClass {
    Other = 0,
    Consonant = 1,
    /// Tall ascender consonant (`ป`, `ฝ`, `ฟ`, Lao `ປ`, `ຝ`, `ຟ`) affecting above-mark avoidance.
    AscenderConsonant = 2,
    /// Descender consonant (`ฎ`, `ฏ`, `ญ`, `ฐ`) affecting below-vowel variant selection.
    DescenderConsonant = 3,
    /// Leading visual vowel (`เ`, `แ`, `โ`, `ใ`, `ไ`, Lao `ເ`..`ໄ`).
    LeadingVowel = 4,
    /// Following spacing vowel (`ะ`, `า`, `ๅ`, Lao `ະ`, `າ`).
    FollowingVowel = 5,
    /// `SARA AM` (`U+0E33`) / Lao `AM` (`U+0EB3`) requiring canonical decomposition.
    SaraAm = 6,
    /// Combining above-vowel (`ั`, `ิ`, `ี`, `ึ`, `ื`, `็`, `ํ`, Lao `ັ`, `ິ`..`ື`, `ົ`, `ໍ`).
    AboveVowel = 7,
    /// Combining below-vowel (`ุ`, `ู`, `ฺ`, Lao `ຸ`, `ູ`, `ຼ`).
    BelowVowel = 8,
    /// Combining tone mark (`่`, `้`, `๊`, `๋`, Lao `່`..`໋`).
    ToneMark = 9,
    /// Above diacritic / cancellation sign (`์`, `๎`, Lao `໌`).
    AboveSign = 10,
}

impl ThaiLaoClass {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn is_consonant(self) -> bool {
        matches!(
            self,
            Self::Consonant | Self::AscenderConsonant | Self::DescenderConsonant
        )
    }

    #[inline]
    pub const fn is_combining_mark(self) -> bool {
        matches!(
            self,
            Self::AboveVowel | Self::BelowVowel | Self::ToneMark | Self::AboveSign
        )
    }
}

/// Classify a Thai or Lao character for canonical decomposition and clustering.
pub const fn classify_thai_lao_char(ch: char) -> ThaiLaoClass {
    match ch as u32 {
        // Thai consonants
        0x0E1B | 0x0E1D | 0x0E1F => ThaiLaoClass::AscenderConsonant,
        0x0E0D..=0x0E10 => ThaiLaoClass::DescenderConsonant,
        0x0E01..=0x0E2E => ThaiLaoClass::Consonant,
        // Thai vowels & signs
        0x0E30 | 0x0E32 | 0x0E45 => ThaiLaoClass::FollowingVowel,
        0x0E33 => ThaiLaoClass::SaraAm,
        0x0E31 | 0x0E34..=0x0E37 | 0x0E47 | 0x0E4D => ThaiLaoClass::AboveVowel,
        0x0E38..=0x0E3A => ThaiLaoClass::BelowVowel,
        0x0E40..=0x0E44 => ThaiLaoClass::LeadingVowel,
        0x0E48..=0x0E4B => ThaiLaoClass::ToneMark,
        0x0E4C | 0x0E4E => ThaiLaoClass::AboveSign,
        // Lao consonants
        0x0E9B | 0x0E9D | 0x0E9F | 0x0EA2 => ThaiLaoClass::AscenderConsonant,
        0x0E81..=0x0EAE => ThaiLaoClass::Consonant,
        // Lao vowels & signs
        0x0EB0 | 0x0EB2 => ThaiLaoClass::FollowingVowel,
        0x0EB3 => ThaiLaoClass::SaraAm,
        0x0EB1 | 0x0EB4..=0x0EB7 | 0x0EBB | 0x0ECD => ThaiLaoClass::AboveVowel,
        0x0EB8..=0x0EB9 | 0x0EBC => ThaiLaoClass::BelowVowel,
        0x0EC0..=0x0EC4 => ThaiLaoClass::LeadingVowel,
        0x0EC8..=0x0ECB => ThaiLaoClass::ToneMark,
        0x0ECC | 0x0ECE => ThaiLaoClass::AboveSign,
        _ => ThaiLaoClass::Other,
    }
}

/// Shape a Thai / Lao glyph sequence:
/// 1. Decompose Thai `SARA AM` (`U+0E33`) -> `NIKHAHIT` (`U+0E4D`) + `SARA AA` (`U+0E32`)
///    and Lao `AM` (`U+0EB3`) -> `NIGGAHITA` (`U+0ECD`) + `AA` (`U+0EB2`).
/// 2. Reorder `NIKHAHIT`/`NIGGAHITA` before any immediately preceding tone mark(s) so
///    `<Base> <Tone> <SARA AM>` becomes `<Base> <NIKHAHIT> <Tone> <SARA AA>`.
/// 3. Assign Thai/Lao cluster boundaries, optional dotted-circle recovery for orphaned
///    combining marks, and `ccmp`/`mark`/`mkmk` feature masks.
pub fn shape_thai_lao_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    insert_dotted_circles: bool,
    dotted_circle_gid: u16,
) -> SeaShapingReport {
    let mut decomposed_count = 0usize;
    let mut reordered_count = 0usize;
    let mut dotted_circles_inserted = 0usize;

    // Step 1 & 2: Decompose SARA AM / Lao AM and reorder NIKHAHIT before preceding tone marks
    let mut expanded: Vec<ComplexGlyphItem> = Vec::with_capacity(items.len() + 4);
    for &item in items.iter() {
        let decomp = match item.codepoint {
            '\u{0E33}' => Some(('\u{0E4D}', '\u{0E32}')), // Thai NIKHAHIT + SARA AA
            '\u{0EB3}' => Some(('\u{0ECD}', '\u{0EB2}')), // Lao NIGGAHITA + AA
            _ => None,
        };

        if let Some((nikhahit_cp, aa_cp)) = decomp {
            decomposed_count += 1;

            let mut nikhahit = item;
            nikhahit.codepoint = nikhahit_cp;
            nikhahit.category = ThaiLaoClass::AboveVowel.as_u8();
            nikhahit.is_decomposed = true;
            nikhahit.flags |= GLYPH_FLAG_IS_MARK | GLYPH_FLAG_UNSAFE_TO_BREAK;
            nikhahit.flags &= !GLYPH_FLAG_CLUSTER_START;

            let mut sara_aa = item;
            sara_aa.codepoint = aa_cp;
            sara_aa.category = ThaiLaoClass::FollowingVowel.as_u8();
            sara_aa.is_decomposed = true;
            sara_aa.flags &= !(GLYPH_FLAG_IS_MARK | GLYPH_FLAG_CLUSTER_START);
            sara_aa.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;

            // Scan backwards past immediately preceding tone marks (`MAI EK`..`MAI CHATTAWA`)
            // so NIKHAHIT sits directly above the base consonant and underneath the tone mark.
            let mut insert_at = expanded.len();
            while insert_at > 0
                && classify_thai_lao_char(expanded[insert_at - 1].codepoint)
                    == ThaiLaoClass::ToneMark
            {
                insert_at -= 1;
            }
            if insert_at < expanded.len() {
                // Inherit the base/tone cluster so cursor motion stays atomic
                nikhahit.cluster = expanded[insert_at].cluster;
                sara_aa.cluster = expanded[insert_at].cluster;
                expanded.insert(insert_at, nikhahit);
                reordered_count += 1;
            } else {
                if let Some(prev) = expanded.last()
                    && classify_thai_lao_char(prev.codepoint).is_consonant()
                {
                    nikhahit.cluster = prev.cluster;
                    sara_aa.cluster = prev.cluster;
                }
                expanded.push(nikhahit);
            }
            expanded.push(sara_aa);
        } else {
            let mut g = item;
            let cls = classify_thai_lao_char(g.codepoint);
            g.category = cls.as_u8();
            if cls.is_combining_mark() {
                g.flags |= GLYPH_FLAG_IS_MARK;
            }
            expanded.push(g);
        }
    }

    // Step 3: Cluster assignment & optional dotted-circle recovery for orphaned marks
    let mut final_items: Vec<ComplexGlyphItem> = Vec::with_capacity(expanded.len() + 2);
    let mut has_base = false;
    let mut cur_cluster = 0u32;
    let mut cur_sid = 0u32;

    for g_orig in expanded {
        let mut g = g_orig;
        let cls = classify_thai_lao_char(g.codepoint);
        g.add_feature(FEAT_LOCL | FEAT_CCMP | FEAT_MARK | FEAT_MKMK);

        if cls.is_combining_mark() {
            if !has_base {
                cur_sid = cur_sid.saturating_add(1);
                cur_cluster = g.cluster;
                if insert_dotted_circles {
                    let mut dc = ComplexGlyphItem::dotted_circle(
                        dotted_circle_gid,
                        cur_cluster,
                        g.original_index,
                    );
                    dc.syllable_id = cur_sid;
                    dc.add_feature(FEAT_LOCL | FEAT_CCMP | FEAT_MARK | FEAT_MKMK);
                    final_items.push(dc);
                    dotted_circles_inserted += 1;
                    has_base = true;
                }
            }
            g.syllable_id = cur_sid;
            g.cluster = cur_cluster;
            g.flags &= !GLYPH_FLAG_CLUSTER_START;
            g.flags |= GLYPH_FLAG_IS_MARK | GLYPH_FLAG_UNSAFE_TO_BREAK;
            final_items.push(g);
        } else if cls == ThaiLaoClass::FollowingVowel && g.is_decomposed && has_base {
            // Keep decomposed SARA AA attached to its syllable
            g.syllable_id = cur_sid;
            g.cluster = cur_cluster;
            g.flags &= !GLYPH_FLAG_CLUSTER_START;
            g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            final_items.push(g);
            has_base = false;
        } else {
            cur_sid = cur_sid.saturating_add(1);
            cur_cluster = g.cluster;
            g.syllable_id = cur_sid;
            g.flags |= GLYPH_FLAG_CLUSTER_START;
            g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            has_base = cls.is_consonant() || g.codepoint == DOTTED_CIRCLE;
            final_items.push(g);
        }
    }

    *items = final_items;
    SeaShapingReport {
        cluster_count: cur_sid as usize,
        decomposed_count,
        reordered_count,
        dotted_circles_inserted,
    }
}

// ============================================================================
// 5. SEA Shaper — Myanmar (`mym2`: Kinzi, Pre-Base Vowel & Medial Ra)
// ============================================================================

/// Myanmar OpenType (`mym2`) character categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum MyanmarCategory {
    Other = 0,
    Consonant = 1,
    /// `U+1004` MYANMAR LETTER NGA (Kinzi initiator).
    Nga = 2,
    /// `U+103A` MYANMAR SIGN ASAT.
    Asat = 3,
    /// `U+1039` MYANMAR SIGN VIRAMA (subjoined stacker).
    Virama = 4,
    /// `U+103B` Medial Ya.
    MedialY = 5,
    /// `U+103C` Medial Ra (reorders left of base consonant).
    MedialR = 6,
    /// `U+103D` Medial Wa.
    MedialW = 7,
    /// `U+103E` Medial Ha.
    MedialH = 8,
    /// `U+1031` / `U+1084` Pre-base vowel E (reorders to syllable start, before Medial Ra).
    VowelPre = 9,
    VowelAbove = 10,
    VowelBelow = 11,
    VowelPost = 12,
    Anusvara = 13,
    Tone = 14,
    DottedCircle = 15,
}

impl MyanmarCategory {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn is_base(self) -> bool {
        matches!(self, Self::Consonant | Self::Nga | Self::DottedCircle)
    }

    #[inline]
    pub const fn is_dependent(self) -> bool {
        matches!(
            self,
            Self::Asat
                | Self::Virama
                | Self::MedialY
                | Self::MedialR
                | Self::MedialW
                | Self::MedialH
                | Self::VowelPre
                | Self::VowelAbove
                | Self::VowelBelow
                | Self::VowelPost
                | Self::Anusvara
                | Self::Tone
        )
    }
}

/// Classify a Myanmar codepoint into its [`MyanmarCategory`].
pub const fn classify_myanmar_char(ch: char) -> MyanmarCategory {
    if ch == DOTTED_CIRCLE {
        return MyanmarCategory::DottedCircle;
    }
    match ch as u32 {
        0x1004 => MyanmarCategory::Nga,
        0x1000..=0x102A
        | 0x103F
        | 0x1050..=0x1055
        | 0x105A..=0x105D
        | 0x1061
        | 0x1065..=0x1066
        | 0x106E..=0x1070
        | 0x1075..=0x1081
        | 0x108E
        | 0xAA60..=0xAA76
        | 0xA9E0..=0xA9E4 => MyanmarCategory::Consonant,
        0x1039 => MyanmarCategory::Virama,
        0x103A => MyanmarCategory::Asat,
        0x103B | 0x105E..=0x1060 => MyanmarCategory::MedialY,
        0x103C => MyanmarCategory::MedialR,
        0x103D | 0x1082 => MyanmarCategory::MedialW,
        0x103E => MyanmarCategory::MedialH,
        0x1031 | 0x1084 => MyanmarCategory::VowelPre,
        0x102D..=0x102E | 0x1032..=0x1035 | 0x1071..=0x1074 | 0x1085..=0x1086 => {
            MyanmarCategory::VowelAbove
        }
        0x102F..=0x1030 => MyanmarCategory::VowelBelow,
        0x102B..=0x102C | 0x1062 | 0x1083 => MyanmarCategory::VowelPost,
        0x1036 => MyanmarCategory::Anusvara,
        0x1037..=0x1038 | 0x1063..=0x1064 | 0x1087..=0x108D | 0x109A..=0x109D => {
            MyanmarCategory::Tone
        }
        _ => MyanmarCategory::Other,
    }
}

/// Shape a Myanmar (`mym2`) glyph sequence:
/// - Segments syllables (including Kinzi `NGA + ASAT + VIRAMA` prefix and Virama-stacked bases)
/// - Inserts dotted circles for broken clusters when enabled
/// - Reorders `VowelPre` (`U+1031`) -> `MedialR` (`U+103C`) -> `Base` -> `Kinzi` -> `Medials`
///   -> `Vowels` -> `Tones`
/// - Assigns `rphf`, `pref`, `blwf`, `pstf`, `pres`, `abvs`, `blws`, `psts` feature masks.
pub fn shape_myanmar_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    insert_dotted_circles: bool,
    dotted_circle_gid: u16,
) -> SeaShapingReport {
    for g in items.iter_mut() {
        let cat = classify_myanmar_char(g.codepoint);
        g.category = cat.as_u8();
        if cat.is_dependent() {
            g.flags |= GLYPH_FLAG_IS_MARK;
        }
    }

    let n = items.len();
    let mut pos = 0usize;
    let mut sid = 0u32;
    let mut reordered_count = 0usize;
    let mut dotted_circles_inserted = 0usize;
    let mut out = Vec::with_capacity(n + 4);

    let global_mask = FEAT_LOCL
        | FEAT_CCMP
        | FEAT_PRES
        | FEAT_ABVS
        | FEAT_BLWS
        | FEAT_PSTS
        | FEAT_DIST
        | FEAT_ABVM
        | FEAT_BLWM;

    while pos < n {
        sid = sid.saturating_add(1);
        let start = pos;
        let has_kinzi = pos + 3 < n
            && classify_myanmar_char(items[pos].codepoint) == MyanmarCategory::Nga
            && classify_myanmar_char(items[pos + 1].codepoint) == MyanmarCategory::Asat
            && classify_myanmar_char(items[pos + 2].codepoint) == MyanmarCategory::Virama
            && classify_myanmar_char(items[pos + 3].codepoint).is_base();

        if has_kinzi {
            pos += 3;
        }

        let is_broken = !classify_myanmar_char(items[pos].codepoint).is_base()
            && classify_myanmar_char(items[pos].codepoint).is_dependent();

        if classify_myanmar_char(items[pos].codepoint).is_base() {
            pos += 1;
            // Virama-stacked consonant pairs
            while pos + 1 < n
                && classify_myanmar_char(items[pos].codepoint) == MyanmarCategory::Virama
                && classify_myanmar_char(items[pos + 1].codepoint).is_base()
            {
                pos += 2;
            }
            // Trailing medials, vowels, asat, anusvara, tones
            while pos < n && classify_myanmar_char(items[pos].codepoint).is_dependent() {
                // Do not swallow Virama that starts a Kinzi on a subsequent syllable
                if classify_myanmar_char(items[pos].codepoint) == MyanmarCategory::Virama {
                    break;
                }
                pos += 1;
            }
        } else if is_broken {
            pos += 1;
            while pos < n && classify_myanmar_char(items[pos].codepoint).is_dependent() {
                pos += 1;
            }
        } else {
            pos += 1;
        }

        let cluster = items[start].cluster;
        let mut syl: Vec<ComplexGlyphItem> = items[start..pos].to_vec();
        if is_broken && insert_dotted_circles {
            let mut dc = ComplexGlyphItem::dotted_circle(
                dotted_circle_gid,
                cluster,
                items[start].original_index,
            );
            dc.category = MyanmarCategory::DottedCircle.as_u8();
            syl.insert(0, dc);
            dotted_circles_inserted += 1;
        }

        let before: Vec<u32> = syl.iter().map(|g| g.original_index).collect();

        // Assign feature masks & reorder Myanmar syllable
        let kinzi_slice: Vec<ComplexGlyphItem> = if has_kinzi && syl.len() >= 4 {
            let mut k = syl[0..3].to_vec();
            for g in &mut k {
                g.add_feature(global_mask | FEAT_RPHF);
            }
            k
        } else {
            Vec::new()
        };

        let body_start = if has_kinzi && syl.len() >= 4 { 3 } else { 0 };
        let mut vpre = Vec::new();
        let mut med_r = Vec::new();
        let mut base_and_stack = Vec::new();
        let mut trailing = Vec::new();
        let mut in_base_core = true;

        for mut g in syl.into_iter().skip(body_start) {
            g.add_feature(global_mask);
            let cat = classify_myanmar_char(g.codepoint);
            match cat {
                MyanmarCategory::VowelPre => {
                    in_base_core = false;
                    g.add_feature(FEAT_PREF);
                    vpre.push(g);
                }
                MyanmarCategory::MedialR => {
                    in_base_core = false;
                    g.add_feature(FEAT_PREF);
                    med_r.push(g);
                }
                MyanmarCategory::Consonant
                | MyanmarCategory::Nga
                | MyanmarCategory::DottedCircle
                | MyanmarCategory::Virama
                    if in_base_core =>
                {
                    if cat == MyanmarCategory::Virama {
                        g.add_feature(FEAT_BLWF);
                    }
                    base_and_stack.push(g);
                }
                MyanmarCategory::MedialY | MyanmarCategory::MedialW | MyanmarCategory::MedialH => {
                    in_base_core = false;
                    g.add_feature(FEAT_BLWF | FEAT_PSTF);
                    trailing.push(g);
                }
                _ => {
                    in_base_core = false;
                    if matches!(cat, MyanmarCategory::VowelBelow) {
                        g.add_feature(FEAT_BLWF);
                    } else if matches!(cat, MyanmarCategory::VowelPost) {
                        g.add_feature(FEAT_PSTF);
                    }
                    trailing.push(g);
                }
            }
        }

        // Visual Myanmar order: VPre -> MedialR -> Base/Stack -> Kinzi -> Other Medials/Vowels/Tones
        let mut reordered = Vec::with_capacity(
            vpre.len() + med_r.len() + base_and_stack.len() + kinzi_slice.len() + trailing.len(),
        );
        reordered.extend(vpre);
        reordered.extend(med_r);
        reordered.extend(base_and_stack);
        reordered.extend(kinzi_slice);
        reordered.extend(trailing);

        for (i, g) in reordered.iter_mut().enumerate() {
            g.syllable_id = sid;
            g.cluster = cluster;
            if i == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
                g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            } else {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
            if i < before.len() && g.original_index != before[i] {
                reordered_count += 1;
            }
        }

        out.extend(reordered);
    }

    *items = out;
    SeaShapingReport {
        cluster_count: sid as usize,
        decomposed_count: 0,
        reordered_count,
        dotted_circles_inserted,
    }
}

// ============================================================================
// 6. SEA Shaper — Khmer (`khmr`: Coeng+Ro `pref` & Split Vowel Decomposition)
// ============================================================================

/// Khmer OpenType (`khmr`) character categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum KhmerCategory {
    Other = 0,
    Consonant = 1,
    /// `U+179A` KHMER LETTER RO (forms pre-base `pref` when preceded by Coeng `U+17D2`).
    Ro = 2,
    /// `U+17D2` KHMER SIGN COENG.
    Coeng = 3,
    /// `U+17CC` KHMER SIGN ROBAT.
    Robat = 4,
    /// `U+17C9`/`U+17CA` Register shifters (MUUSIKATOAN / TRIISAP).
    RegisterShifter = 5,
    /// `U+17C1..=U+17C3` Pre-base vowels.
    VowelPre = 6,
    VowelAbove = 7,
    VowelBelow = 8,
    VowelPost = 9,
    Sign = 10,
    DottedCircle = 11,
}

impl KhmerCategory {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn is_consonant(self) -> bool {
        matches!(self, Self::Consonant | Self::Ro)
    }

    #[inline]
    pub const fn is_dependent(self) -> bool {
        matches!(
            self,
            Self::Coeng
                | Self::Robat
                | Self::RegisterShifter
                | Self::VowelPre
                | Self::VowelAbove
                | Self::VowelBelow
                | Self::VowelPost
                | Self::Sign
        )
    }
}

/// Classify a Khmer codepoint into its [`KhmerCategory`].
pub const fn classify_khmer_char(ch: char) -> KhmerCategory {
    if ch == DOTTED_CIRCLE {
        return KhmerCategory::DottedCircle;
    }
    match ch as u32 {
        0x179A => KhmerCategory::Ro,
        0x1780..=0x17B3 => KhmerCategory::Consonant,
        0x17D2 => KhmerCategory::Coeng,
        0x17CC => KhmerCategory::Robat,
        0x17C9..=0x17CA => KhmerCategory::RegisterShifter,
        0x17C1..=0x17C3 => KhmerCategory::VowelPre,
        0x17B7..=0x17BA | 0x17C6 | 0x17CB | 0x17CD..=0x17D1 | 0x17D3 | 0x17DD => {
            KhmerCategory::VowelAbove
        }
        0x17BB..=0x17BD => KhmerCategory::VowelBelow,
        0x17B6 | 0x17BE..=0x17C0 | 0x17C4..=0x17C5 => KhmerCategory::VowelPost,
        0x17C7..=0x17C8 => KhmerCategory::Sign,
        _ => KhmerCategory::Other,
    }
}

/// Decompose Khmer two-part split vowels (`U+17BE`, `U+17BF`, `U+17C0`, `U+17C4`, `U+17C5`).
pub fn decompose_khmer_split_vowel(ch: char) -> Option<&'static [char]> {
    match ch {
        '\u{17BE}' => Some(&['\u{17C1}', '\u{17B8}']), // OE = E + II
        '\u{17BF}' => Some(&['\u{17C1}', '\u{17BF}']), // YA = E + YA_post
        '\u{17C0}' => Some(&['\u{17C1}', '\u{17C0}']), // IE = E + IE_post
        '\u{17C4}' => Some(&['\u{17C1}', '\u{17B6}']), // OO = E + AA
        '\u{17C5}' => Some(&['\u{17C1}', '\u{17C5}']), // AU = E + AU_post
        _ => None,
    }
}

/// Shape a Khmer (`khmr`) glyph sequence:
/// - Expands two-part Khmer split vowels (`U+17BE`, `U+17BF`, `U+17C0`, `U+17C4`, `U+17C5`)
/// - Segments Khmer syllables (`Base + (Coeng + C)* + RegisterShifter/Robat + Vowels + Signs`)
/// - Reorders `VowelPre` to syllable start and `Coeng + Ro` (`pref`) right before the base
///   consonant (after `VowelPre`), masking `pref`, `blwf`, `pstf`, `cfar`, `pres`, `abvs`, `blws`, `psts`.
pub fn shape_khmer_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    insert_dotted_circles: bool,
    dotted_circle_gid: u16,
) -> SeaShapingReport {
    // Step 1: Decompose Khmer split vowels
    let mut decomposed_count = 0usize;
    let mut expanded = Vec::with_capacity(items.len() + 4);
    for &item in items.iter() {
        if let Some(parts) = decompose_khmer_split_vowel(item.codepoint) {
            decomposed_count += 1;
            for (idx, &cp) in parts.iter().enumerate() {
                let mut piece = item;
                piece.codepoint = cp;
                piece.category = classify_khmer_char(cp).as_u8();
                piece.is_decomposed = true;
                if idx > 0 {
                    piece.flags &= !GLYPH_FLAG_CLUSTER_START;
                    piece.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                }
                expanded.push(piece);
            }
        } else {
            let mut g = item;
            g.category = classify_khmer_char(g.codepoint).as_u8();
            expanded.push(g);
        }
    }

    let n = expanded.len();
    let mut pos = 0usize;
    let mut sid = 0u32;
    let mut reordered_count = 0usize;
    let mut dotted_circles_inserted = 0usize;
    let mut out = Vec::with_capacity(n + 4);

    let global_mask = FEAT_LOCL
        | FEAT_CCMP
        | FEAT_PRES
        | FEAT_ABVS
        | FEAT_BLWS
        | FEAT_PSTS
        | FEAT_DIST
        | FEAT_ABVM
        | FEAT_BLWM;

    while pos < n {
        sid = sid.saturating_add(1);
        let start = pos;
        let c0 = classify_khmer_char(expanded[pos].codepoint);
        let is_broken = c0.is_dependent();

        if c0.is_consonant() || c0 == KhmerCategory::DottedCircle {
            pos += 1;
            while pos < n {
                let c = classify_khmer_char(expanded[pos].codepoint);
                if c == KhmerCategory::Coeng
                    && pos + 1 < n
                    && classify_khmer_char(expanded[pos + 1].codepoint).is_consonant()
                {
                    pos += 2;
                } else if c.is_dependent() {
                    pos += 1;
                } else {
                    break;
                }
            }
        } else if is_broken {
            pos += 1;
            while pos < n && classify_khmer_char(expanded[pos].codepoint).is_dependent() {
                pos += 1;
            }
        } else {
            pos += 1;
        }

        let cluster = expanded[start].cluster;
        let mut syl: Vec<ComplexGlyphItem> = expanded[start..pos].to_vec();
        if is_broken && insert_dotted_circles {
            let mut dc = ComplexGlyphItem::dotted_circle(
                dotted_circle_gid,
                cluster,
                expanded[start].original_index,
            );
            dc.category = KhmerCategory::DottedCircle.as_u8();
            syl.insert(0, dc);
            dotted_circles_inserted += 1;
        }

        let before: Vec<u32> = syl.iter().map(|g| g.original_index).collect();

        // Separate into visual Khmer buckets:
        // VPre -> Coeng+Ro (pref) -> Base -> Robat/RegShifter -> Other Coengs (blwf/pstf) -> Vowels/Signs
        let mut vpre = Vec::new();
        let mut pref_ro = Vec::new();
        let mut base = Vec::new();
        let mut middle = Vec::new();
        let mut post = Vec::new();

        let mut idx = 0usize;
        let mut saw_base = false;
        while idx < syl.len() {
            let mut g = syl[idx];
            g.add_feature(global_mask);
            let cat = classify_khmer_char(g.codepoint);

            if !saw_base && (cat.is_consonant() || cat == KhmerCategory::DottedCircle) {
                saw_base = true;
                base.push(g);
                idx += 1;
                continue;
            }

            // Detect Coeng + Ro (`U+17D2 U+179A`) -> `pref`
            if cat == KhmerCategory::Coeng
                && idx + 1 < syl.len()
                && classify_khmer_char(syl[idx + 1].codepoint) == KhmerCategory::Ro
            {
                let mut ro = syl[idx + 1];
                g.add_feature(FEAT_PREF | FEAT_CFAR);
                ro.add_feature(global_mask | FEAT_PREF | FEAT_CFAR);
                pref_ro.push(g);
                pref_ro.push(ro);
                idx += 2;
                continue;
            }

            // Detect other Coeng + C -> `blwf` / `pstf` / `cfar`
            if cat == KhmerCategory::Coeng
                && idx + 1 < syl.len()
                && classify_khmer_char(syl[idx + 1].codepoint).is_consonant()
            {
                let mut sub_c = syl[idx + 1];
                g.add_feature(FEAT_BLWF | FEAT_PSTF | FEAT_CFAR);
                sub_c.add_feature(global_mask | FEAT_BLWF | FEAT_PSTF | FEAT_CFAR);
                middle.push(g);
                middle.push(sub_c);
                idx += 2;
                continue;
            }

            match cat {
                KhmerCategory::VowelPre => {
                    g.add_feature(FEAT_PREF);
                    vpre.push(g);
                }
                KhmerCategory::Robat | KhmerCategory::RegisterShifter => {
                    g.add_feature(FEAT_ABVF);
                    middle.push(g);
                }
                KhmerCategory::VowelBelow => {
                    g.add_feature(FEAT_BLWF);
                    post.push(g);
                }
                KhmerCategory::VowelAbove => {
                    g.add_feature(FEAT_ABVF);
                    post.push(g);
                }
                _ => {
                    g.add_feature(FEAT_PSTF);
                    post.push(g);
                }
            }
            idx += 1;
        }

        let mut reordered =
            Vec::with_capacity(vpre.len() + pref_ro.len() + base.len() + middle.len() + post.len());
        reordered.extend(vpre);
        reordered.extend(pref_ro);
        reordered.extend(base);
        reordered.extend(middle);
        reordered.extend(post);

        for (i, g) in reordered.iter_mut().enumerate() {
            g.syllable_id = sid;
            g.cluster = cluster;
            if i == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
                g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            } else {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
            if i < before.len() && g.original_index != before[i] {
                reordered_count += 1;
            }
        }
        out.extend(reordered);
    }

    *items = out;
    SeaShapingReport {
        cluster_count: sid as usize,
        decomposed_count,
        reordered_count,
        dotted_circles_inserted,
    }
}

// ============================================================================
// 7. Hangul Old Jamo (`ljmo`/`vjmo`/`tjmo`) Feature Masking & Tone Reordering
// ============================================================================

/// Hangul Conjoining Jamo classification (Modern + Extended-A + Extended-B + Bangjeom tones).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum HangulJamoClass {
    Other = 0,
    /// Leading consonant (Choseong): `U+1100..=U+115F`, `U+A960..=U+A97C`.
    Leading = 1,
    /// Medial vowel (Jungseong): `U+1160..=U+11A7`, `U+D7B0..=U+D7C6`.
    Medial = 2,
    /// Trailing consonant (Jongseong): `U+11A8..=U+11FF`, `U+D7CB..=U+D7FB`.
    Trailing = 3,
    /// Precomposed modern Hangul syllable: `U+AC00..=U+D7A3`.
    Syllable = 4,
    /// Hangul Bangjeom tone mark (`U+302E` single dot, `U+302F` double dot).
    ToneMark = 5,
}

impl HangulJamoClass {
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

/// Report produced by [`shape_hangul_jamo_sequence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HangulJamoReport {
    pub syllable_count: usize,
    pub archaic_syllables: usize,
    pub decomposed_syllables: usize,
    pub tone_reordered: usize,
}

/// Classify a Unicode scalar value into its [`HangulJamoClass`].
#[inline]
pub const fn classify_hangul_jamo(ch: char) -> HangulJamoClass {
    match ch as u32 {
        0x1100..=0x115F | 0xA960..=0xA97C => HangulJamoClass::Leading,
        0x1160..=0x11A7 | 0xD7B0..=0xD7C6 => HangulJamoClass::Medial,
        0x11A8..=0x11FF | 0xD7CB..=0xD7FB => HangulJamoClass::Trailing,
        0xAC00..=0xD7A3 => HangulJamoClass::Syllable,
        0x302E | 0x302F => HangulJamoClass::ToneMark,
        _ => HangulJamoClass::Other,
    }
}

/// Algorithmically decompose a modern Hangul precomposed syllable (`U+AC00..=U+D7A3`) into
/// `(L, V, Option<T>)` per Unicode Section 3.12.
#[inline]
pub fn decompose_modern_hangul(ch: char) -> Option<(char, char, Option<char>)> {
    let cp = ch as u32;
    if !(0xAC00..=0xD7A3).contains(&cp) {
        return None;
    }
    let s_idx = cp - 0xAC00;
    let l_idx = s_idx / (21 * 28);
    let v_idx = (s_idx % (21 * 28)) / 28;
    let t_idx = s_idx % 28;

    let l = char::from_u32(0x1100 + l_idx)?;
    let v = char::from_u32(0x1161 + v_idx)?;
    let t = if t_idx > 0 {
        char::from_u32(0x11A7 + t_idx)
    } else {
        None
    };
    Some((l, v, t))
}

/// Segment and mask Hangul Old Jamo (`L+ V+ T*` + optional Bangjeom tone marks `U+302E`/`U+302F`):
/// - Optionally decomposes precomposed modern syllables (`U+AC00..=U+D7A3`) into `L + V (+ T)`
///   when followed by archaic Jamo (e.g., `LV` + archaic `T`) or when `decompose_modern` is set.
/// - Assigns per-glyph `ljmo`, `vjmo`, and `tjmo` OpenType feature masks strictly to `L`, `V`,
///   and `T` sequences inside each syllable.
/// - Reorders trailing Hangul Bangjeom tone marks (`U+302E`/`U+302F`) to the visual left edge
///   of their syllable per OpenType Hangul shaping specification.
pub fn shape_hangul_jamo_sequence(
    items: &mut Vec<ComplexGlyphItem>,
    decompose_modern_before_archaic: bool,
) -> HangulJamoReport {
    let mut decomposed_syllables = 0usize;

    // Step 1: Decompose precomposed modern Hangul syllables if requested or if followed by
    // an archaic Trailing/Medial Jamo that extends the syllable.
    let mut expanded = Vec::with_capacity(items.len() + 8);
    for (i, &item) in items.iter().enumerate() {
        let cls = classify_hangul_jamo(item.codepoint);
        let next_is_extending_jamo = items.get(i + 1).is_some_and(|n| {
            matches!(
                classify_hangul_jamo(n.codepoint),
                HangulJamoClass::Trailing | HangulJamoClass::Medial
            )
        });

        if cls == HangulJamoClass::Syllable
            && (decompose_modern_before_archaic || next_is_extending_jamo)
            && let Some((l, v, t_opt)) = decompose_modern_hangul(item.codepoint)
        {
            decomposed_syllables += 1;
            let mut l_item = item;
            l_item.codepoint = l;
            l_item.category = HangulJamoClass::Leading.as_u8();
            l_item.is_decomposed = true;
            expanded.push(l_item);

            let mut v_item = item;
            v_item.codepoint = v;
            v_item.category = HangulJamoClass::Medial.as_u8();
            v_item.is_decomposed = true;
            v_item.flags &= !GLYPH_FLAG_CLUSTER_START;
            v_item.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            expanded.push(v_item);

            if let Some(t) = t_opt {
                let mut t_item = item;
                t_item.codepoint = t;
                t_item.category = HangulJamoClass::Trailing.as_u8();
                t_item.is_decomposed = true;
                t_item.flags &= !GLYPH_FLAG_CLUSTER_START;
                t_item.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
                expanded.push(t_item);
            }
            continue;
        }
        let mut g = item;
        g.category = cls.as_u8();
        expanded.push(g);
    }

    // Step 2: Segment `L+ V+ T* Tone*` (or `Syllable Tone*`) and apply `ljmo`/`vjmo`/`tjmo` masks
    let n = expanded.len();
    let mut pos = 0usize;
    let mut sid = 0u32;
    let mut archaic_syllables = 0usize;
    let mut tone_reordered = 0usize;
    let mut out = Vec::with_capacity(n);

    while pos < n {
        sid = sid.saturating_add(1);
        let start = pos;
        let c0 = classify_hangul_jamo(expanded[pos].codepoint);
        let mut is_jamo_syllable = false;

        match c0 {
            HangulJamoClass::Leading => {
                is_jamo_syllable = true;
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Leading
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Medial
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Trailing
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::ToneMark
                {
                    pos += 1;
                }
            }
            HangulJamoClass::Medial => {
                is_jamo_syllable = true;
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Medial
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Trailing
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::ToneMark
                {
                    pos += 1;
                }
            }
            HangulJamoClass::Trailing => {
                is_jamo_syllable = true;
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::Trailing
                {
                    pos += 1;
                }
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::ToneMark
                {
                    pos += 1;
                }
            }
            HangulJamoClass::Syllable => {
                pos += 1;
                while pos < n
                    && classify_hangul_jamo(expanded[pos].codepoint) == HangulJamoClass::ToneMark
                {
                    pos += 1;
                }
            }
            _ => {
                pos += 1;
            }
        }

        if is_jamo_syllable {
            archaic_syllables += 1;
        }

        let cluster = expanded[start].cluster;
        let mut tones = Vec::new();
        let mut body = Vec::new();

        for mut g in expanded[start..pos].iter().copied() {
            let cls = classify_hangul_jamo(g.codepoint);
            g.syllable_id = sid;
            g.cluster = cluster;
            g.add_feature(FEAT_LOCL | FEAT_CCMP);

            match cls {
                HangulJamoClass::Leading => {
                    g.add_feature(FEAT_LJMO);
                    body.push(g);
                }
                HangulJamoClass::Medial => {
                    g.add_feature(FEAT_VJMO);
                    body.push(g);
                }
                HangulJamoClass::Trailing => {
                    g.add_feature(FEAT_TJMO);
                    body.push(g);
                }
                HangulJamoClass::ToneMark => {
                    g.flags |= GLYPH_FLAG_IS_MARK;
                    tones.push(g);
                }
                _ => {
                    body.push(g);
                }
            }
        }

        // Reorder Hangul Bangjeom tone mark (`U+302E`/`U+302F`) to the visual left of the syllable
        if !tones.is_empty() && !body.is_empty() {
            tone_reordered += tones.len();
        }
        let mut merged = Vec::with_capacity(tones.len() + body.len());
        merged.extend(tones);
        merged.extend(body);

        for (i, g) in merged.iter_mut().enumerate() {
            if i == 0 {
                g.flags |= GLYPH_FLAG_CLUSTER_START;
                g.flags &= !GLYPH_FLAG_UNSAFE_TO_BREAK;
            } else {
                g.flags &= !GLYPH_FLAG_CLUSTER_START;
                g.flags |= GLYPH_FLAG_UNSAFE_TO_BREAK;
            }
        }
        out.extend(merged);
    }

    *items = out;
    HangulJamoReport {
        syllable_count: sid as usize,
        archaic_syllables,
        decomposed_syllables,
        tone_reordered,
    }
}

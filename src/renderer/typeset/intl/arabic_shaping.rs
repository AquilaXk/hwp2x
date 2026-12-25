//! Unicode Arabic Contextual Joining, Presentation-Form Shaping, Mandatory Lam-Alef Ligatures,
//! and Harakat Diacritic Mark Positioning.
//!
//! Clean-room implementation following the Unicode Standard Chapter 9 (Middle East-I: Arabic),
//! `ArabicShaping.txt` joining types (`R`, `D`, `L`, `U`, `T`, `C`), Arabic Presentation Forms-B
//! (`U+FE70..=U+FEFF`), Arabic Presentation Forms-A (`U+FB50..=U+FDFF`) for extended Persian/Urdu
//! letters, and calligraphic anchor positioning for Arabic harakat (tashkil) diacritical marks.

/// Unicode Arabic Joining Type (`Joining_Type` property from `ArabicShaping.txt`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoiningType {
    /// Right-joining (`R`): connects only to the preceding logical character (visual right in RTL).
    /// Examples: `ا` (`U+0627`), `د`, `ذ`, `ر`, `ز`, `و`, `ة`.
    Right,
    /// Dual-joining (`D`): connects to both preceding and following logical characters.
    /// Examples: `ب`, `ت`, `س`, `ع`, `ف`, `ق`, `ك`, `ل`, `م`, `ن`, `ه`, `ي`.
    Dual,
    /// Left-joining (`L`): connects only to the following logical character (visual left in RTL).
    Left,
    /// Non-joining (`U`): does not connect on either side.
    /// Examples: `ء` (`U+0621` Hamza), `ZWNJ` (`U+200C`), digits, spaces, non-Arabic characters.
    NonJoining,
    /// Transparent (`T`): ignored when resolving adjacent joining contexts.
    /// Examples: Arabic harakat (`U+064B..=U+065F`), superscript Alef (`U+0670`), Quranic marks.
    Transparent,
    /// Join-causing (`C`): forces adjacent compatible letters to join without taking a glyph form itself.
    /// Examples: Arabic Tatweel / Kashida (`U+0640`), Zero Width Joiner (`U+200D`).
    JoinCausing,
}

impl JoiningType {
    /// Returns `true` if a character with this joining type can connect to a preceding logical
    /// character (its visual right side in RTL Arabic).
    #[inline]
    pub const fn joins_preceding(self) -> bool {
        matches!(self, Self::Right | Self::Dual | Self::JoinCausing)
    }

    /// Returns `true` if a character with this joining type can connect to a following logical
    /// character (its visual left side in RTL Arabic).
    #[inline]
    pub const fn joins_following(self) -> bool {
        matches!(self, Self::Left | Self::Dual | Self::JoinCausing)
    }

    /// Returns `true` if this character is transparent to joining analysis.
    #[inline]
    pub const fn is_transparent(self) -> bool {
        matches!(self, Self::Transparent)
    }
}

/// Contextual presentation form assigned by Unicode Arabic Joining Rules R1–R7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextualForm {
    /// Standalone form (connects to neither neighbor).
    Isolated,
    /// Connects to the preceding logical character only (visual right in RTL).
    Final,
    /// Connects to the following logical character only (visual left in RTL).
    Initial,
    /// Connects to both preceding and following logical characters.
    Medial,
}

/// Presentation-form code point quadruple for a shapeable Arabic letter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArabicPresentationForms {
    pub isolated: char,
    pub final_form: char,
    pub initial: Option<char>,
    pub medial: Option<char>,
}

impl ArabicPresentationForms {
    /// Select the presentation form corresponding to `form`, gracefully falling back
    /// (`Medial -> Final -> Isolated`, `Initial -> Isolated`) for right-joining or limited letters.
    #[inline]
    pub const fn select(self, form: ContextualForm) -> char {
        match form {
            ContextualForm::Isolated => self.isolated,
            ContextualForm::Final => self.final_form,
            ContextualForm::Initial => match self.initial {
                Some(c) => c,
                None => self.isolated,
            },
            ContextualForm::Medial => match self.medial {
                Some(c) => c,
                None => self.final_form,
            },
        }
    }
}

/// Classification of an Arabic harakat / tashkil combining mark for vertical & stacking placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HarakatPlacement {
    /// Mark placed above the base letter (e.g., Fatha `َ`, Damma `ُ`, Sukun `ْ`, Fathatan `ً`, Dammatan `ٌ`).
    Above,
    /// Mark placed below the base letter (e.g., Kasra `ِ`, Kasratan `ٍ`, Hamza Below `ٕ`, Subscript Alef `ٖ`).
    Below,
    /// Gemination mark Shadda (`ّ`, `U+0651`), placed above the base; vowels stack relative to Shadda.
    Shadda,
}

/// Relative placement anchor for a single harakat diacritic mark attached to a base glyph or ligature.
///
/// Coordinates are expressed in normalized em-square units relative to the base glyph's origin:
/// - `dx_em`: horizontal offset from glyph left edge (`0.5` = glyph center; for Lam-Alef ligatures,
///   `~0.72` targets the right-side Lam stem and `~0.28` targets the left-side Alef stem in visual RTL).
/// - `dy_em`: vertical offset from the baseline (negative = above baseline in Y-down screen coordinates,
///   positive = below baseline).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedHarakat {
    /// Original Unicode scalar value of the diacritic mark.
    pub mark: char,
    /// Placement band (`Above`, `Below`, `Shadda`).
    pub placement: HarakatPlacement,
    /// Horizontal anchor offset in em units within the base glyph's advance box `[0.0, 1.0]`.
    pub dx_em: f64,
    /// Vertical offset in em units relative to baseline (negative = above, positive = below).
    pub dy_em: f64,
    /// Stacking tier (`0` = primary mark closest to base, `1+` = stacked above/below prior marks).
    pub stack_level: u8,
    /// For mandatory Lam-Alef ligatures, indicates whether this mark originated on the Lam (`true`)
    /// or on the Alef (`false`). For non-ligatures, always `false`.
    pub on_ligature_first: bool,
}

/// A single shaped output unit produced by [`shape_arabic`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedArabicGlyph {
    /// Shaped Unicode presentation-form glyph (or original character if unshaped / non-Arabic).
    pub glyph: char,
    /// Original logical base character(s) (1 char for normal glyphs, 2 chars `[lam, alef]` for ligatures).
    pub source_chars: Vec<char>,
    /// Start index in the input character stream (logical char offset).
    pub logical_start: usize,
    /// Number of input scalar values consumed (including any attached harakat and ligature halves).
    pub logical_len: usize,
    /// Resolved Unicode contextual joining form.
    pub form: ContextualForm,
    /// `true` if this glyph is a mandatory Lam-Alef ligature (`لا`/`لأ`/`لإ`/`لآ`).
    pub is_ligature: bool,
    /// Attached harakat diacritical marks with computed anchor offsets.
    pub marks: Vec<PositionedHarakat>,
}

/// Classify a Unicode scalar value into its Arabic [`JoiningType`].
pub const fn joining_type(ch: char) -> JoiningType {
    use JoiningType::*;
    let cp = ch as u32;
    match cp {
        // Join-Causing (C): Tatweel / Kashida, ZWJ, Arabic/Syriac/Mandaic join-causers
        0x0640 | 0x200D | 0x07FA | 0x0883..=0x0885 => JoinCausing,

        // Transparent (T): Arabic harakat, Quranic annotations, combining marks, format controls
        0x0300..=0x036F
        | 0x0610..=0x061A
        | 0x061C
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED
        | 0x0898..=0x089F
        | 0x08CA..=0x08E1
        | 0x08E3..=0x08FF
        | 0x200E..=0x200F
        | 0x202A..=0x202E
        | 0x2066..=0x2069
        | 0xFE00..=0xFE0F
        | 0xFE20..=0xFE2F => Transparent,

        // Right-Joining (R): Alef, Waw, Teh Marbuta, Dal, Thal, Reh, Zain, Yeh Barree & extended R letters
        0x0622..=0x0625
        | 0x0627
        | 0x0629
        | 0x062F..=0x0632
        | 0x0648
        | 0x0671..=0x0673
        | 0x0675..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C2..=0x06CB
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF
        | 0x0759..=0x075B
        | 0x076B..=0x076C
        | 0x0771
        | 0x0773..=0x0774
        | 0x0778..=0x0779
        | 0x08AA..=0x08AC
        | 0x08AE
        | 0x08B1..=0x08B2
        | 0x08B9 => Right,

        // Left-Joining (L): Unicode Joining_Type=L characters (Phags-pa, Manichaean, Rohingya)
        0xA872 | 0x10AC0 | 0x10AD6..=0x10AD7 | 0x10D00 => Left,

        // Dual-Joining (D): Core Arabic, Persian, Urdu, Sindhi, Pashto, Arabic Supplement & Extended-A
        0x0620
        | 0x0626
        | 0x0628
        | 0x062A..=0x062E
        | 0x0633..=0x063F
        | 0x0641..=0x0647
        | 0x0649..=0x064A
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF
        | 0x0750..=0x0758
        | 0x075C..=0x076A
        | 0x076D..=0x0770
        | 0x0772
        | 0x0775..=0x0777
        | 0x077A..=0x077F
        | 0x08A0..=0x08A9
        | 0x08AF..=0x08B0
        | 0x08B3..=0x08B8
        | 0x08BA..=0x08BD => Dual,

        // Non-Joining (U): Hamza (0x0621), ZWNJ (0x200C), Arabic-Indic digits, punctuation, non-Arabic
        _ => NonJoining,
    }
}

/// Returns `true` if `ch` is an Arabic harakat / tashkil diacritical mark.
#[inline]
pub const fn is_arabic_harakat(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x08D3..=0x08E1
            | 0x08E3..=0x08FF
    )
}

/// Classify an Arabic harakat mark into its vertical placement band.
#[inline]
pub const fn classify_harakat(ch: char) -> Option<HarakatPlacement> {
    let cp = ch as u32;
    match cp {
        0x0651 => Some(HarakatPlacement::Shadda),
        0x064D | 0x0650 | 0x0655 | 0x0656 | 0x065C | 0x06EA..=0x06ED | 0x08E6 | 0x08E9 => {
            Some(HarakatPlacement::Below)
        }
        0x0610..=0x061A
        | 0x064B..=0x064C
        | 0x064E..=0x064F
        | 0x0652..=0x0654
        | 0x0657..=0x065B
        | 0x065D..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x08D3..=0x08E1
        | 0x08E3..=0x08E5
        | 0x08E7..=0x08E8
        | 0x08EA..=0x08FF => Some(HarakatPlacement::Above),
        _ => None,
    }
}

/// Lookup the Unicode Arabic Presentation Forms-B (and selected Forms-A for Persian/Urdu/Sindhi)
/// glyphs for `ch`.
pub const fn presentation_forms(ch: char) -> Option<ArabicPresentationForms> {
    const fn dual(iso: char, fin: char, ini: char, med: char) -> Option<ArabicPresentationForms> {
        Some(ArabicPresentationForms {
            isolated: iso,
            final_form: fin,
            initial: Some(ini),
            medial: Some(med),
        })
    }
    const fn right(iso: char, fin: char) -> Option<ArabicPresentationForms> {
        Some(ArabicPresentationForms {
            isolated: iso,
            final_form: fin,
            initial: None,
            medial: None,
        })
    }
    const fn iso_only(iso: char) -> Option<ArabicPresentationForms> {
        Some(ArabicPresentationForms {
            isolated: iso,
            final_form: iso,
            initial: None,
            medial: None,
        })
    }

    match ch {
        // Core Arabic Presentation Forms-B (U+0621..=U+064A -> U+FE80..=U+FEF4)
        '\u{0621}' => iso_only('\u{FE80}'),          // HAMZA
        '\u{0622}' => right('\u{FE81}', '\u{FE82}'), // ALEF WITH MADDA ABOVE
        '\u{0623}' => right('\u{FE83}', '\u{FE84}'), // ALEF WITH HAMZA ABOVE
        '\u{0624}' => right('\u{FE85}', '\u{FE86}'), // WAW WITH HAMZA ABOVE
        '\u{0625}' => right('\u{FE87}', '\u{FE88}'), // ALEF WITH HAMZA BELOW
        '\u{0626}' => dual('\u{FE89}', '\u{FE8A}', '\u{FE8B}', '\u{FE8C}'), // YEH WITH HAMZA ABOVE
        '\u{0627}' => right('\u{FE8D}', '\u{FE8E}'), // ALEF
        '\u{0628}' => dual('\u{FE8F}', '\u{FE90}', '\u{FE91}', '\u{FE92}'), // BEH
        '\u{0629}' => right('\u{FE93}', '\u{FE94}'), // TEH MARBUTA
        '\u{062A}' => dual('\u{FE95}', '\u{FE96}', '\u{FE97}', '\u{FE98}'), // TEH
        '\u{062B}' => dual('\u{FE99}', '\u{FE9A}', '\u{FE9B}', '\u{FE9C}'), // THEH
        '\u{062C}' => dual('\u{FE9D}', '\u{FE9E}', '\u{FE9F}', '\u{FEA0}'), // JEEM
        '\u{062D}' => dual('\u{FEA1}', '\u{FEA2}', '\u{FEA3}', '\u{FEA4}'), // HAH
        '\u{062E}' => dual('\u{FEA5}', '\u{FEA6}', '\u{FEA7}', '\u{FEA8}'), // KHAH
        '\u{062F}' => right('\u{FEA9}', '\u{FEAA}'), // DAL
        '\u{0630}' => right('\u{FEAB}', '\u{FEAC}'), // THAL
        '\u{0631}' => right('\u{FEAD}', '\u{FEAE}'), // REH
        '\u{0632}' => right('\u{FEAF}', '\u{FEB0}'), // ZAIN
        '\u{0633}' => dual('\u{FEB1}', '\u{FEB2}', '\u{FEB3}', '\u{FEB4}'), // SEEN
        '\u{0634}' => dual('\u{FEB5}', '\u{FEB6}', '\u{FEB7}', '\u{FEB8}'), // SHEEN
        '\u{0635}' => dual('\u{FEB9}', '\u{FEBA}', '\u{FEBB}', '\u{FEBC}'), // SAD
        '\u{0636}' => dual('\u{FEBD}', '\u{FEBE}', '\u{FEBF}', '\u{FEC0}'), // DAD
        '\u{0637}' => dual('\u{FEC1}', '\u{FEC2}', '\u{FEC3}', '\u{FEC4}'), // TAH
        '\u{0638}' => dual('\u{FEC5}', '\u{FEC6}', '\u{FEC7}', '\u{FEC8}'), // ZAH
        '\u{0639}' => dual('\u{FEC9}', '\u{FECA}', '\u{FECB}', '\u{FECC}'), // AIN
        '\u{063A}' => dual('\u{FECD}', '\u{FECE}', '\u{FECF}', '\u{FED0}'), // GHAIN
        '\u{0641}' => dual('\u{FED1}', '\u{FED2}', '\u{FED3}', '\u{FED4}'), // FEH
        '\u{0642}' => dual('\u{FED5}', '\u{FED6}', '\u{FED7}', '\u{FED8}'), // QAF
        '\u{0643}' => dual('\u{FED9}', '\u{FEDA}', '\u{FEDB}', '\u{FEDC}'), // KAF
        '\u{0644}' => dual('\u{FEDD}', '\u{FEDE}', '\u{FEDF}', '\u{FEE0}'), // LAM
        '\u{0645}' => dual('\u{FEE1}', '\u{FEE2}', '\u{FEE3}', '\u{FEE4}'), // MEEM
        '\u{0646}' => dual('\u{FEE5}', '\u{FEE6}', '\u{FEE7}', '\u{FEE8}'), // NOON
        '\u{0647}' => dual('\u{FEE9}', '\u{FEEA}', '\u{FEEB}', '\u{FEEC}'), // HEH
        '\u{0648}' => right('\u{FEED}', '\u{FEEE}'), // WAW
        '\u{0649}' => dual('\u{FEEF}', '\u{FEF0}', '\u{FBE8}', '\u{FBE9}'), // ALEF MAKSURA
        '\u{064A}' => dual('\u{FEF1}', '\u{FEF2}', '\u{FEF3}', '\u{FEF4}'), // YEH

        // Extended Arabic Presentation Forms-A (Persian, Urdu, Sindhi, Pashto, Kazakh, Uighur)
        '\u{0671}' => right('\u{FB50}', '\u{FB51}'), // ALEF WASLA
        '\u{0679}' => dual('\u{FB66}', '\u{FB67}', '\u{FB68}', '\u{FB69}'), // TTEH
        '\u{067A}' => dual('\u{FB5E}', '\u{FB5F}', '\u{FB60}', '\u{FB61}'), // TTEHEH
        '\u{067B}' => dual('\u{FB52}', '\u{FB53}', '\u{FB54}', '\u{FB55}'), // BEEH
        '\u{067E}' => dual('\u{FB56}', '\u{FB57}', '\u{FB58}', '\u{FB59}'), // PEH
        '\u{067F}' => dual('\u{FB62}', '\u{FB63}', '\u{FB64}', '\u{FB65}'), // TEHEH
        '\u{0680}' => dual('\u{FB5A}', '\u{FB5B}', '\u{FB5C}', '\u{FB5D}'), // BEHEH
        '\u{0683}' => dual('\u{FB76}', '\u{FB77}', '\u{FB78}', '\u{FB79}'), // NYEH
        '\u{0684}' => dual('\u{FB72}', '\u{FB73}', '\u{FB74}', '\u{FB75}'), // DYEH
        '\u{0686}' => dual('\u{FB7A}', '\u{FB7B}', '\u{FB7C}', '\u{FB7D}'), // TCHEH
        '\u{0687}' => dual('\u{FB7E}', '\u{FB7F}', '\u{FB80}', '\u{FB81}'), // TCHEHEH
        '\u{0688}' => right('\u{FB88}', '\u{FB89}'), // DDAL
        '\u{068C}' => right('\u{FB84}', '\u{FB85}'), // DAHAL
        '\u{068D}' => right('\u{FB82}', '\u{FB83}'), // DDAHAL
        '\u{068E}' => right('\u{FB86}', '\u{FB87}'), // DUL
        '\u{0691}' => right('\u{FB8C}', '\u{FB8D}'), // RREH
        '\u{0698}' => right('\u{FB8A}', '\u{FB8B}'), // JEH
        '\u{06A4}' => dual('\u{FB6A}', '\u{FB6B}', '\u{FB6C}', '\u{FB6D}'), // VEH
        '\u{06A6}' => dual('\u{FB6E}', '\u{FB6F}', '\u{FB70}', '\u{FB71}'), // PEHEH
        '\u{06A9}' => dual('\u{FB8E}', '\u{FB8F}', '\u{FB90}', '\u{FB91}'), // KEHEH
        '\u{06AD}' => dual('\u{FBD3}', '\u{FBD4}', '\u{FBD5}', '\u{FBD6}'), // NG
        '\u{06AF}' => dual('\u{FB92}', '\u{FB93}', '\u{FB94}', '\u{FB95}'), // GAF
        '\u{06B1}' => dual('\u{FB9A}', '\u{FB9B}', '\u{FB9C}', '\u{FB9D}'), // NGOEH
        '\u{06B3}' => dual('\u{FB96}', '\u{FB97}', '\u{FB98}', '\u{FB99}'), // GUEH
        '\u{06BA}' => right('\u{FB9E}', '\u{FB9F}'), // NOON GHUNNA
        '\u{06BB}' => dual('\u{FBA0}', '\u{FBA1}', '\u{FBA2}', '\u{FBA3}'), // RNOON
        '\u{06BE}' => dual('\u{FBAA}', '\u{FBAB}', '\u{FBAC}', '\u{FBAD}'), // HEH DOACHASHMEE
        '\u{06C0}' => right('\u{FBA4}', '\u{FBA5}'), // HEH WITH YEH ABOVE
        '\u{06C1}' => dual('\u{FBA6}', '\u{FBA7}', '\u{FBA8}', '\u{FBA9}'), // HEH GOAL
        '\u{06C5}' => right('\u{FBE0}', '\u{FBE1}'), // KIRGHIZ OE
        '\u{06C6}' => right('\u{FBD9}', '\u{FBDA}'), // OE
        '\u{06C7}' => right('\u{FBD7}', '\u{FBD8}'), // U
        '\u{06C8}' => right('\u{FBDB}', '\u{FBDC}'), // YU
        '\u{06C9}' => right('\u{FBE2}', '\u{FBE3}'), // KIRGHIZ YU
        '\u{06CB}' => right('\u{FBDE}', '\u{FBDF}'), // VE
        '\u{06CC}' => dual('\u{FBFC}', '\u{FBFD}', '\u{FBFE}', '\u{FBFF}'), // FARSI YEH
        '\u{06D0}' => dual('\u{FBE4}', '\u{FBE5}', '\u{FBE6}', '\u{FBE7}'), // E
        '\u{06D2}' => right('\u{FBAE}', '\u{FBAF}'), // YEH BARREE
        '\u{06D3}' => right('\u{FBB0}', '\u{FBB1}'), // YEH BARREE WITH HAMZA ABOVE
        _ => None,
    }
}

/// Lookup the mandatory Arabic Lam-Alef ligature (`لا` / `لأ` / `لإ` / `لآ`) presentation form.
///
/// Returns `Some(ligature_char)` when `first == 'ل'` (`U+0644`) and `second` is one of
/// `آ` (`U+0622`), `أ` (`U+0623`), `إ` (`U+0625`), or `ا` (`U+0627`).
/// When `connects_preceding` is `true`, returns the **Final** ligature form; otherwise returns
/// the **Isolated** ligature form.
#[inline]
pub const fn mandatory_lam_alef_ligature(
    first: char,
    second: char,
    connects_preceding: bool,
) -> Option<char> {
    if first != '\u{0644}' {
        return None;
    }
    match (second, connects_preceding) {
        ('\u{0622}', false) => Some('\u{FEF5}'), // ARABIC LIGATURE LAM WITH ALEF WITH MADDA ABOVE ISOLATED FORM
        ('\u{0622}', true) => Some('\u{FEF6}'), // ARABIC LIGATURE LAM WITH ALEF WITH MADDA ABOVE FINAL FORM
        ('\u{0623}', false) => Some('\u{FEF7}'), // ARABIC LIGATURE LAM WITH ALEF WITH HAMZA ABOVE ISOLATED FORM
        ('\u{0623}', true) => Some('\u{FEF8}'), // ARABIC LIGATURE LAM WITH ALEF WITH HAMZA ABOVE FINAL FORM
        ('\u{0625}', false) => Some('\u{FEF9}'), // ARABIC LIGATURE LAM WITH ALEF WITH HAMZA BELOW ISOLATED FORM
        ('\u{0625}', true) => Some('\u{FEFA}'), // ARABIC LIGATURE LAM WITH ALEF WITH HAMZA BELOW FINAL FORM
        ('\u{0627}', false) => Some('\u{FEFB}'), // ARABIC LIGATURE LAM WITH ALEF ISOLATED FORM
        ('\u{0627}', true) => Some('\u{FEFC}'), // ARABIC LIGATURE LAM WITH ALEF FINAL FORM
        _ => None,
    }
}

/// Returns `true` if `ch` is a tall Arabic ascender letter requiring a raised top harakat anchor.
#[inline]
const fn is_tall_arabic_base(ch: char) -> bool {
    matches!(
        ch,
        '\u{0622}'
            | '\u{0623}'
            | '\u{0625}'
            | '\u{0627}'
            | '\u{0637}'
            | '\u{0638}'
            | '\u{0643}'
            | '\u{0644}'
            | '\u{0671}'
            | '\u{06A9}'
            | '\u{06AF}'
    )
}

/// Returns `true` if `ch` has a deep calligraphic descender in its isolated/final form,
/// requiring a slightly lowered below-base harakat anchor.
#[inline]
const fn has_deep_arabic_descender(ch: char, form: ContextualForm) -> bool {
    let is_end = matches!(form, ContextualForm::Isolated | ContextualForm::Final);
    match ch {
        '\u{0624}' | '\u{0631}' | '\u{0632}' | '\u{0648}' | '\u{0698}' => true,
        '\u{062C}' | '\u{062D}' | '\u{062E}' | '\u{0633}' | '\u{0634}' | '\u{0635}'
        | '\u{0636}' | '\u{0639}' | '\u{063A}' | '\u{0642}' | '\u{0644}' | '\u{0645}'
        | '\u{0646}' | '\u{0649}' | '\u{064A}' | '\u{06CC}' => is_end,
        _ => false,
    }
}

/// Compute calligraphic anchor coordinates for a sequence of harakat marks attached to a base
/// character (or Lam-Alef ligature).
///
/// Honors Shadda stacking: when Shadda (`U+0651`) combines with Fatha/Damma/Fathatan/Dammatan,
/// the vowel is stacked cleanly above Shadda; Kasra/Kasratan sits below the base glyph.
pub fn position_harakat(
    base_char: char,
    form: ContextualForm,
    raw_marks: &[(char, bool)],
    is_lam_alef: bool,
) -> Vec<PositionedHarakat> {
    let mut out = Vec::with_capacity(raw_marks.len());
    let base_top_y = if is_tall_arabic_base(base_char) || is_lam_alef {
        -0.88
    } else {
        -0.66
    };
    let base_bottom_y = if has_deep_arabic_descender(base_char, form) {
        0.34
    } else {
        0.22
    };

    // Track stacking tiers separately per horizontal anchor (important for Lam-Alef ligatures
    // where Lam's marks sit on the visual right ~0.72 and Alef's marks on the visual left ~0.28).
    let mut above_tier_primary: u8 = 0;
    let mut above_tier_secondary: u8 = 0;
    let mut below_tier_primary: u8 = 0;
    let mut below_tier_secondary: u8 = 0;

    // If Shadda appears after a vowel mark in non-canonical input order, normalize Shadda to tier 0
    // so the vowel stacks above Shadda rather than colliding.
    let mut ordered: Vec<(char, bool, HarakatPlacement)> = raw_marks
        .iter()
        .filter_map(|&(m, on_first)| classify_harakat(m).map(|p| (m, on_first, p)))
        .collect();
    // Stable sort within each ligature half so Shadda precedes other Above marks.
    ordered.sort_by_key(|&(_, on_first, placement)| {
        let half_key = u8::from(!on_first);
        let band_key = match placement {
            HarakatPlacement::Shadda => 0u8,
            HarakatPlacement::Above => 1u8,
            HarakatPlacement::Below => 2u8,
        };
        (half_key, band_key)
    });

    for (mark, on_first, placement) in ordered {
        let dx_em = if is_lam_alef {
            if on_first { 0.72 } else { 0.28 }
        } else {
            0.50
        };

        let (dy_em, stack_level) = match placement {
            HarakatPlacement::Shadda | HarakatPlacement::Above => {
                let tier = if is_lam_alef && !on_first {
                    let t = above_tier_secondary;
                    above_tier_secondary = above_tier_secondary.saturating_add(1);
                    t
                } else {
                    let t = above_tier_primary;
                    above_tier_primary = above_tier_primary.saturating_add(1);
                    t
                };
                (base_top_y - f64::from(tier) * 0.20, tier)
            }
            HarakatPlacement::Below => {
                let tier = if is_lam_alef && !on_first {
                    let t = below_tier_secondary;
                    below_tier_secondary = below_tier_secondary.saturating_add(1);
                    t
                } else {
                    let t = below_tier_primary;
                    below_tier_primary = below_tier_primary.saturating_add(1);
                    t
                };
                (base_bottom_y + f64::from(tier) * 0.18, tier)
            }
        };

        out.push(PositionedHarakat {
            mark,
            placement,
            dx_em,
            dy_em,
            stack_level,
            on_ligature_first: is_lam_alef && on_first,
        });
    }

    out
}

/// Find the nearest non-transparent neighbor before `idx`.
fn prev_non_transparent(chars: &[char], idx: usize) -> Option<char> {
    let mut i = idx;
    while i > 0 {
        i -= 1;
        if !joining_type(chars[i]).is_transparent() {
            return Some(chars[i]);
        }
    }
    None
}

/// Find the index and char of the nearest non-transparent neighbor after `idx`.
fn next_non_transparent(chars: &[char], idx: usize) -> Option<(usize, char)> {
    let mut i = idx + 1;
    while i < chars.len() {
        if !joining_type(chars[i]).is_transparent() {
            return Some((i, chars[i]));
        }
        i += 1;
    }
    None
}

/// Resolve the [`ContextualForm`] for every scalar value in `text` (without collapsing ligatures).
///
/// Transparent characters inherit [`ContextualForm::Isolated`].
pub fn resolve_contextual_forms(text: &str) -> Vec<(char, ContextualForm)> {
    let chars: Vec<char> = text.chars().collect();
    let mut result = Vec::with_capacity(chars.len());

    for (i, &ch) in chars.iter().enumerate() {
        let jt = joining_type(ch);
        if jt.is_transparent() || jt == JoiningType::NonJoining {
            result.push((ch, ContextualForm::Isolated));
            continue;
        }
        let prev_joins = jt.joins_preceding()
            && prev_non_transparent(&chars, i).is_some_and(|p| joining_type(p).joins_following());
        let next_joins = jt.joins_following()
            && next_non_transparent(&chars, i)
                .is_some_and(|(_, n)| joining_type(n).joins_preceding());

        let form = match (prev_joins, next_joins) {
            (false, false) => ContextualForm::Isolated,
            (true, false) => ContextualForm::Final,
            (false, true) => ContextualForm::Initial,
            (true, true) => ContextualForm::Medial,
        };
        result.push((ch, form));
    }

    result
}

/// Shape logical Arabic text into contextual presentation glyphs with mandatory Lam-Alef
/// ligatures (`لا`/`لأ`/`لإ`/`لآ`) and positioned harakat diacritical marks.
///
/// Non-Arabic characters pass through cleanly in logical order with [`ContextualForm::Isolated`].
pub fn shape_arabic(text: &str) -> Vec<ShapedArabicGlyph> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::with_capacity(chars.len());
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        let jt = joining_type(ch);

        // Stray leading transparent mark (no preceding base) passes through as-is.
        if jt.is_transparent() {
            out.push(ShapedArabicGlyph {
                glyph: ch,
                source_chars: vec![ch],
                logical_start: i,
                logical_len: 1,
                form: ContextualForm::Isolated,
                is_ligature: false,
                marks: Vec::new(),
            });
            i += 1;
            continue;
        }

        // Collect any transparent marks immediately following `chars[i]`.
        let mut marks_end = i + 1;
        while marks_end < chars.len() && joining_type(chars[marks_end]).is_transparent() {
            marks_end += 1;
        }

        let prev_joins = jt.joins_preceding()
            && prev_non_transparent(&chars, i).is_some_and(|p| joining_type(p).joins_following());

        // Check mandatory Lam-Alef ligature across intervening transparent marks!
        if ch == '\u{0644}'
            && let Some((alef_idx, alef_ch)) = next_non_transparent(&chars, i)
            && let Some(lig_glyph) = mandatory_lam_alef_ligature(ch, alef_ch, prev_joins)
        {
            let mut alef_marks_end = alef_idx + 1;
            while alef_marks_end < chars.len()
                && joining_type(chars[alef_marks_end]).is_transparent()
            {
                alef_marks_end += 1;
            }

            let mut raw_marks = Vec::new();
            for &m in &chars[(i + 1)..alef_idx] {
                if is_arabic_harakat(m) {
                    raw_marks.push((m, true));
                }
            }
            for &m in &chars[(alef_idx + 1)..alef_marks_end] {
                if is_arabic_harakat(m) {
                    raw_marks.push((m, false));
                }
            }

            let lig_form = if prev_joins {
                ContextualForm::Final
            } else {
                ContextualForm::Isolated
            };
            let positioned = position_harakat(ch, lig_form, &raw_marks, true);

            out.push(ShapedArabicGlyph {
                glyph: lig_glyph,
                source_chars: vec![ch, alef_ch],
                logical_start: i,
                logical_len: alef_marks_end - i,
                form: lig_form,
                is_ligature: true,
                marks: positioned,
            });
            i = alef_marks_end;
            continue;
        }

        // Standard contextual joining (R1-R7).
        let next_joins = jt.joins_following()
            && next_non_transparent(&chars, i)
                .is_some_and(|(_, n)| joining_type(n).joins_preceding());

        let form = if jt == JoiningType::NonJoining || jt == JoiningType::JoinCausing {
            ContextualForm::Isolated
        } else {
            match (prev_joins, next_joins) {
                (false, false) => ContextualForm::Isolated,
                (true, false) => ContextualForm::Final,
                (false, true) => ContextualForm::Initial,
                (true, true) => ContextualForm::Medial,
            }
        };

        let shaped_char = match presentation_forms(ch) {
            Some(pf) => pf.select(form),
            None => ch,
        };

        let raw_marks: Vec<(char, bool)> = chars[(i + 1)..marks_end]
            .iter()
            .copied()
            .filter(|&m| is_arabic_harakat(m))
            .map(|m| (m, false))
            .collect();
        let positioned = if raw_marks.is_empty() {
            Vec::new()
        } else {
            position_harakat(ch, form, &raw_marks, false)
        };

        out.push(ShapedArabicGlyph {
            glyph: shaped_char,
            source_chars: vec![ch],
            logical_start: i,
            logical_len: marks_end - i,
            form,
            is_ligature: false,
            marks: positioned,
        });
        i = marks_end;
    }

    out
}

/// Convenience helper: shape Arabic text into a presentation-form [`String`], preserving harakat
/// marks immediately after their shaped base glyph (or Lam-Alef ligature).
pub fn shape_arabic_to_string(text: &str) -> String {
    let glyphs = shape_arabic(text);
    let mut out = String::with_capacity(text.len());
    for g in glyphs {
        out.push(g.glyph);
        for m in g.marks {
            out.push(m.mark);
        }
    }
    out
}

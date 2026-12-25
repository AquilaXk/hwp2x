//! Complete Old Hangul (`옛한글`) & Modern Hangul Jamo Geometric Syllable Composer
//! and Hancom PUA (`U+E0BC..=U+F8F7`) Lossless Round-Trip Codec.
//!
//! Clean-room implementation following the Unicode Hangul Jamo (`U+1100..=U+11FF`),
//! Hangul Jamo Extended-A (`U+A960..=U+A97C`), Hangul Jamo Extended-B (`U+D7B0..=U+D7FF`),
//! Hangul Syllables (`U+AC00..=U+D7A3`), Bangjeom tone marks (`U+302E`, `U+302F`),
//! traditional 6-way Korean typographic geometric layout (육벌식), and Hancom/Hanyang
//! Private Use Area (`U+E0BC..=U+F8F7`) lossless round-trip mapping.

/// Total number of Unicode Choseong scalar values (`U+1100..=U+115F` [96] + `U+A960..=U+A97C` [29]).
pub const OLD_CHOSEONG_COUNT: usize = 125;

/// Total number of Unicode Jungseong scalar values (`U+1160..=U+11A7` [72] + `U+D7B0..=U+D7C6` [23]).
pub const OLD_JUNGSEONG_COUNT: usize = 95;

/// Total number of Unicode Jongseong scalar values (`U+11A8..=U+11FF` [88] + `U+D7CB..=U+D7FB` [49]).
pub const OLD_JONGSEONG_COUNT: usize = 137;

/// First code point of the Hancom / Hanyang Old Hangul PUA block (`U+E0BC`).
pub const HANCOM_PUA_START: u32 = 0xE0BC;

/// Last code point of the Hancom / Hanyang Old Hangul PUA block (`U+F8F7`).
pub const HANCOM_PUA_END: u32 = 0xF8F7;

/// Middle Korean Araea (`ㆍ`, `U+119E`).
pub const HANGUL_JUNGSEONG_ARAEA: char = '\u{119E}';

/// Hangul Single Dot Tone Mark (`〮`, `U+302E` — Geoseong / 거성, high tone).
pub const BANGJEOM_SINGLE_DOT: char = '\u{302E}';

/// Hangul Double Dot Tone Mark (`〯`, `U+302F` — Sangseong / 상성, rising tone).
pub const BANGJEOM_DOUBLE_DOT: char = '\u{302F}';

/// Middle Korean Bangjeom (`방점`) pitch accent mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BangjeomTone {
    /// Single dot on the left (`〮`, `U+302E`, 거성 / Geoseong).
    SingleDot,
    /// Double dot on the left (`〯`, `U+302F`, 상성 / Sangseong).
    DoubleDot,
}

impl BangjeomTone {
    /// Parse a Unicode Bangjeom tone mark scalar value.
    #[inline]
    pub const fn from_char(ch: char) -> Option<Self> {
        match ch {
            BANGJEOM_SINGLE_DOT => Some(Self::SingleDot),
            BANGJEOM_DOUBLE_DOT => Some(Self::DoubleDot),
            _ => None,
        }
    }

    /// Return the canonical Unicode scalar value (`U+302E` or `U+302F`).
    #[inline]
    pub const fn to_char(self) -> char {
        match self {
            Self::SingleDot => BANGJEOM_SINGLE_DOT,
            Self::DoubleDot => BANGJEOM_DOUBLE_DOT,
        }
    }
}

/// Primary geometric orientation of a Hangul Jungseong vowel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VowelOrientation {
    /// Vertical vowel placed to the right of Choseong (`ㅏ ㅐ ㅑ ㅒ ㅓ ㅔ ㅕ ㅖ ㅣ`, etc.).
    Vertical,
    /// Horizontal vowel placed underneath Choseong (`ㅗ ㅛ ㅜ ㅠ ㅡ ㆍ ᆢ`, etc.).
    Horizontal,
    /// Compound vowel wrapping both beneath and to the right of Choseong (`ㅘ ㅙ ㅚ ㅝ ㅞ ㅟ ㅢ ㆎ`, etc.).
    Mixed,
}

/// 6-way Korean typographic geometric composition class (VowelOrientation × has_jongseong).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyllableLayoutKind {
    /// Left-right composition without jongseong (e.g., `가`, `나`, `미`, `ᄡᅡ`).
    LeftRight,
    /// Top-bottom composition without jongseong (e.g., `고`, `두`, `ᄆᆞ`, `ᄊᆞ`).
    TopBottom,
    /// Mixed L-wrap composition without jongseong (e.g., `과`, `의`, `ᄊᆞㅣ`).
    MixedNoJong,
    /// Left-right composition with bottom jongseong (e.g., `간`, `말`, `랏`).
    LeftRightWithJong,
    /// Top-bottom composition with bottom jongseong (e.g., `곰`, `훈`, `ᄆᆞᆯ`, `ᄯᅳᆺ`).
    TopBottomWithJong,
    /// Mixed L-wrap composition with bottom jongseong (e.g., `광`, `원`, `됭`).
    MixedWithJong,
}

/// Normalized or pixel-scaled axis-aligned bounding box for a Jamo or tone mark component.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JamoBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl JamoBox {
    #[inline]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[inline]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    /// Scale a normalized `[0.0, 1.0]` Jamo box into pixel coordinates at `(origin_x, origin_y)`
    /// inside an em-box of size `(em_width, em_height)`.
    #[inline]
    pub fn scale(self, origin_x: f64, origin_y: f64, em_width: f64, em_height: f64) -> Self {
        Self {
            x: origin_x + self.x * em_width,
            y: origin_y + self.y * em_height,
            width: self.width * em_width,
            height: self.height * em_height,
        }
    }
}

/// Decomposed Jamo components of a Hangul syllable (Modern or Old Hangul).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OldHangulSyllable {
    /// Leading consonant(s) (`L+`: `U+1100..=U+115F`, `U+A960..=U+A97C`).
    pub choseong: Vec<char>,
    /// Medial vowel(s) (`V+`: `U+1160..=U+11A7`, `U+D7B0..=U+D7C6`).
    pub jungseong: Vec<char>,
    /// Optional trailing consonant(s) (`T*`: `U+11A8..=U+11FF`, `U+D7CB..=U+D7FB`).
    pub jongseong: Vec<char>,
    /// Optional Middle Korean Bangjeom tone mark (`〮` or `〯`).
    pub bangjeom: Option<BangjeomTone>,
    /// Precomposed Modern Hangul NFC scalar (`U+AC00..=U+D7A3`) if losslessly representable.
    pub nfc_modern: Option<char>,
    /// Original source text slice.
    pub source_text: String,
}

impl OldHangulSyllable {
    /// Returns `true` if this syllable requires Old Hangul composition (cannot be represented
    /// solely as a single Modern Hangul NFC syllable without tone mark).
    #[inline]
    pub fn is_old_hangul(&self) -> bool {
        self.nfc_modern.is_none() || self.bangjeom.is_some()
    }

    /// Returns `true` if the syllable contains Middle Korean Araea (`ㆍ` `U+119E` or `ᆢ` `U+11A2`).
    #[inline]
    pub fn has_araea(&self) -> bool {
        self.jungseong
            .iter()
            .any(|&c| matches!(c as u32, 0x119E..=0x11A2 | 0xD7C0..=0xD7C4))
    }

    /// Reconstruct the canonical NFD Jamo string (plus trailing Bangjeom if present).
    pub fn to_jamo_string(&self) -> String {
        let mut s = String::new();
        for &c in &self.choseong {
            s.push(c);
        }
        for &c in &self.jungseong {
            s.push(c);
        }
        for &c in &self.jongseong {
            s.push(c);
        }
        if let Some(tone) = self.bangjeom {
            s.push(tone.to_char());
        }
        s
    }
}

/// Complete 6-way geometric layout of a Hangul syllable in normalized `[0.0, 1.0]` em-box units.
#[derive(Debug, Clone, PartialEq)]
pub struct GeometricSyllableLayout {
    pub syllable: OldHangulSyllable,
    pub orientation: VowelOrientation,
    pub layout_kind: SyllableLayoutKind,
    /// Bounding box for the Choseong (initial consonant cluster).
    pub choseong_box: JamoBox,
    /// Overall bounding box for the Jungseong (medial vowel).
    pub jungseong_box: JamoBox,
    /// For `Mixed*` layouts, the horizontal vowel sub-box (underneath Choseong).
    pub jungseong_horizontal_box: Option<JamoBox>,
    /// For `Mixed*` layouts, the vertical vowel sub-box (to the right of Choseong).
    pub jungseong_vertical_box: Option<JamoBox>,
    /// Bounding box for the Jongseong (final consonant cluster), when present.
    pub jongseong_box: Option<JamoBox>,
    /// Bounding box for the Bangjeom tone mark (left gutter of the syllable cell), when present.
    pub bangjeom_box: Option<JamoBox>,
}

impl GeometricSyllableLayout {
    /// Scale all component boxes to concrete pixel coordinates.
    pub fn scale(&self, origin_x: f64, origin_y: f64, em_width: f64, em_height: f64) -> Self {
        Self {
            syllable: self.syllable.clone(),
            orientation: self.orientation,
            layout_kind: self.layout_kind,
            choseong_box: self
                .choseong_box
                .scale(origin_x, origin_y, em_width, em_height),
            jungseong_box: self
                .jungseong_box
                .scale(origin_x, origin_y, em_width, em_height),
            jungseong_horizontal_box: self
                .jungseong_horizontal_box
                .map(|b| b.scale(origin_x, origin_y, em_width, em_height)),
            jungseong_vertical_box: self
                .jungseong_vertical_box
                .map(|b| b.scale(origin_x, origin_y, em_width, em_height)),
            jongseong_box: self
                .jongseong_box
                .map(|b| b.scale(origin_x, origin_y, em_width, em_height)),
            bangjeom_box: self
                .bangjeom_box
                .map(|b| b.scale(origin_x, origin_y, em_width, em_height)),
        }
    }
}

// ============================================================================
// Complete 125 Choseong / 95 Jungseong / 137 Jongseong Classification & Indexing
// ============================================================================

/// Returns `true` if `ch` is one of the 125 Unicode Hangul Choseong Jamo
/// (`U+1100..=U+115F` or `U+A960..=U+A97C`).
#[inline]
pub const fn is_choseong(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x115F | 0xA960..=0xA97C)
}

/// Returns `true` if `ch` is one of the 95 Unicode Hangul Jungseong Jamo
/// (`U+1160..=U+11A7` or `U+D7B0..=U+D7C6`).
#[inline]
pub const fn is_jungseong(ch: char) -> bool {
    matches!(ch as u32, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6)
}

/// Returns `true` if `ch` is one of the 137 Unicode Hangul Jongseong Jamo
/// (`U+11A8..=U+11FF` or `U+D7CB..=U+D7FB`).
#[inline]
pub const fn is_jongseong(ch: char) -> bool {
    matches!(ch as u32, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB)
}

/// Returns `true` if `ch` is a precomposed Modern Hangul syllable (`U+AC00..=U+D7A3`).
#[inline]
pub const fn is_modern_hangul_syllable(ch: char) -> bool {
    matches!(ch as u32, 0xAC00..=0xD7A3)
}

/// Returns `true` if `ch` is in the Hancom/Hanyang Old Hangul PUA range (`U+E0BC..=U+F8F7`).
#[inline]
pub const fn is_hancom_pua(ch: char) -> bool {
    let cp = ch as u32;
    cp >= HANCOM_PUA_START && cp <= HANCOM_PUA_END
}

/// Map any of the 125 Unicode Choseong scalar values to a dense index `0..125`.
#[inline]
pub const fn choseong_to_index(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp >= 0x1100 && cp <= 0x115F {
        Some((cp - 0x1100) as u8)
    } else if cp >= 0xA960 && cp <= 0xA97C {
        Some((96 + (cp - 0xA960)) as u8)
    } else {
        None
    }
}

/// Inverse of [`choseong_to_index`]: map dense index `0..125` back to its Unicode Choseong scalar.
#[inline]
pub const fn index_to_choseong(idx: u8) -> Option<char> {
    let cp = if idx < 96 {
        0x1100 + idx as u32
    } else if (idx as usize) < OLD_CHOSEONG_COUNT {
        0xA960 + (idx - 96) as u32
    } else {
        return None;
    };
    char::from_u32(cp)
}

/// Map any of the 95 Unicode Jungseong scalar values to a dense index `0..95`.
#[inline]
pub const fn jungseong_to_index(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp >= 0x1160 && cp <= 0x11A7 {
        Some((cp - 0x1160) as u8)
    } else if cp >= 0xD7B0 && cp <= 0xD7C6 {
        Some((72 + (cp - 0xD7B0)) as u8)
    } else {
        None
    }
}

/// Inverse of [`jungseong_to_index`]: map dense index `0..95` back to its Unicode Jungseong scalar.
#[inline]
pub const fn index_to_jungseong(idx: u8) -> Option<char> {
    let cp = if idx < 72 {
        0x1160 + idx as u32
    } else if (idx as usize) < OLD_JUNGSEONG_COUNT {
        0xD7B0 + (idx - 72) as u32
    } else {
        return None;
    };
    char::from_u32(cp)
}

/// Map any of the 137 Unicode Jongseong scalar values to a dense index `0..137`.
#[inline]
pub const fn jongseong_to_index(ch: char) -> Option<u8> {
    let cp = ch as u32;
    if cp >= 0x11A8 && cp <= 0x11FF {
        Some((cp - 0x11A8) as u8)
    } else if cp >= 0xD7CB && cp <= 0xD7FB {
        Some((88 + (cp - 0xD7CB)) as u8)
    } else {
        None
    }
}

/// Inverse of [`jongseong_to_index`]: map dense index `0..137` back to its Unicode Jongseong scalar.
#[inline]
pub const fn index_to_jongseong(idx: u8) -> Option<char> {
    let cp = if idx < 88 {
        0x11A8 + idx as u32
    } else if (idx as usize) < OLD_JONGSEONG_COUNT {
        0xD7CB + (idx - 88) as u32
    } else {
        return None;
    };
    char::from_u32(cp)
}

// ============================================================================
// Modern Hangul NFC Composition / Decomposition (Unicode Standard §3.12)
// ============================================================================

/// Try to NFC-compose a modern `(L, V, Option<T>)` triple into `U+AC00..=U+D7A3`.
#[inline]
pub const fn compose_modern_syllable(l: char, v: char, t: Option<char>) -> Option<char> {
    let l_cp = l as u32;
    let v_cp = v as u32;
    if l_cp < 0x1100 || l_cp > 0x1112 || v_cp < 0x1161 || v_cp > 0x1175 {
        return None;
    }
    let t_idx = match t {
        None => 0u32,
        Some(tc) => {
            let t_cp = tc as u32;
            if t_cp < 0x11A8 || t_cp > 0x11C2 {
                return None;
            }
            (t_cp - 0x11A8) + 1
        }
    };
    let l_idx = l_cp - 0x1100;
    let v_idx = v_cp - 0x1161;
    let s_cp = 0xAC00 + (l_idx * 21 + v_idx) * 28 + t_idx;
    char::from_u32(s_cp)
}

/// Decompose a Modern Hangul syllable (`U+AC00..=U+D7A3`) into `(L, V, Option<T>)`.
#[inline]
pub const fn decompose_modern_syllable(ch: char) -> Option<(char, char, Option<char>)> {
    let cp = ch as u32;
    if cp < 0xAC00 || cp > 0xD7A3 {
        return None;
    }
    let s_index = cp - 0xAC00;
    let l_idx = s_index / (21 * 28);
    let v_idx = (s_index % (21 * 28)) / 28;
    let t_idx = s_index % 28;
    let l = match char::from_u32(0x1100 + l_idx) {
        Some(c) => c,
        None => return None,
    };
    let v = match char::from_u32(0x1161 + v_idx) {
        Some(c) => c,
        None => return None,
    };
    let t = if t_idx == 0 {
        None
    } else {
        char::from_u32(0x11A7 + t_idx)
    };
    Some((l, v, t))
}

// ============================================================================
// 6-Way Vowel Orientation & Geometric Bounding-Box Composer
// ============================================================================

/// Classify any of the 95 Unicode Jungseong vowels (`U+1160..=U+11A7`, `U+D7B0..=U+D7C6`)
/// into its typographic [`VowelOrientation`].
pub const fn classify_vowel_orientation(jung: char) -> VowelOrientation {
    let cp = jung as u32;
    match cp {
        // Pure vertical vowels (right of Choseong):
        // ㅏ ㅐ ㅑ ㅒ ㅓ ㅔ ㅕ ㅖ ㅣ + vertical Old compounds (ㅣㅏ, ㅣㅑ, ㅕㅑ, ㅏㅕ, ㅣㅓ, ㅣㅔ, Filler)
        0x1160..=0x1168 | 0x1175 | 0x1198..=0x1199 | 0x11A5 | 0xD7BA | 0xD7C5..=0xD7C6 => {
            VowelOrientation::Vertical
        }

        // Pure horizontal vowels (below Choseong):
        // ㅗ ㅛ ㅜ ㅠ ㅡ ㆍ(Araea) ᆢ(Double Araea) + horizontal Old compounds
        0x1169
        | 0x116D..=0x116E
        | 0x1172..=0x1173
        | 0x1182..=0x1183
        | 0x118B
        | 0x118D
        | 0x1190
        | 0x1195..=0x1196
        | 0x119E
        | 0x11A0
        | 0x11A2
        | 0xD7B8
        | 0xD7BC..=0xD7BE => VowelOrientation::Horizontal,

        // All remaining Jungseong combine both horizontal & vertical strokes (ㅘ ㅙ ㅚ ㅝ ㅞ ㅟ ㅢ ㆎ etc.)
        _ => VowelOrientation::Mixed,
    }
}

/// Resolve combined [`VowelOrientation`] for a medial vowel sequence (`V+`).
///
/// For example, an uncomposed pair `[ㆍ, ㅣ]` (`U+119E + U+1175`) combines `Horizontal` + `Vertical`
/// into [`VowelOrientation::Mixed`].
pub fn resolve_jungseong_orientation(jungseong: &[char]) -> VowelOrientation {
    if jungseong.is_empty() {
        return VowelOrientation::Vertical;
    }
    let mut has_v = false;
    let mut has_h = false;
    for &j in jungseong {
        match classify_vowel_orientation(j) {
            VowelOrientation::Vertical => has_v = true,
            VowelOrientation::Horizontal => has_h = true,
            VowelOrientation::Mixed => return VowelOrientation::Mixed,
        }
    }
    match (has_h, has_v) {
        (true, true) => VowelOrientation::Mixed,
        (true, false) => VowelOrientation::Horizontal,
        _ => VowelOrientation::Vertical,
    }
}

/// Compute the 6-way [`SyllableLayoutKind`] from [`VowelOrientation`] and jongseong presence.
#[inline]
pub const fn resolve_layout_kind(
    orientation: VowelOrientation,
    has_jongseong: bool,
) -> SyllableLayoutKind {
    match (orientation, has_jongseong) {
        (VowelOrientation::Vertical, false) => SyllableLayoutKind::LeftRight,
        (VowelOrientation::Horizontal, false) => SyllableLayoutKind::TopBottom,
        (VowelOrientation::Mixed, false) => SyllableLayoutKind::MixedNoJong,
        (VowelOrientation::Vertical, true) => SyllableLayoutKind::LeftRightWithJong,
        (VowelOrientation::Horizontal, true) => SyllableLayoutKind::TopBottomWithJong,
        (VowelOrientation::Mixed, true) => SyllableLayoutKind::MixedWithJong,
    }
}

/// Compose the normalized 6-way geometric bounding-box layout for an [`OldHangulSyllable`].
pub fn compose_geometric_layout(syllable: OldHangulSyllable) -> GeometricSyllableLayout {
    let orientation = resolve_jungseong_orientation(&syllable.jungseong);
    let has_jong = !syllable.jongseong.is_empty();
    let layout_kind = resolve_layout_kind(orientation, has_jong);

    let (choseong_box, jungseong_box, jung_h, jung_v, jongseong_box) = match layout_kind {
        // 1. Left-Right, no jongseong (e.g., 나, 미, ᄡᅡ)
        SyllableLayoutKind::LeftRight => (
            JamoBox::new(0.06, 0.08, 0.50, 0.84),
            JamoBox::new(0.60, 0.06, 0.34, 0.88),
            None,
            None,
            None,
        ),
        // 2. Top-Bottom, no jongseong (e.g., 고, ᄆᆞ, ᄊᆞ)
        SyllableLayoutKind::TopBottom => (
            JamoBox::new(0.10, 0.06, 0.80, 0.48),
            JamoBox::new(0.08, 0.58, 0.84, 0.34),
            None,
            None,
            None,
        ),
        // 3. Mixed L-wrap, no jongseong (e.g., 과, 의, ᄊᆞㅣ)
        SyllableLayoutKind::MixedNoJong => (
            JamoBox::new(0.06, 0.06, 0.54, 0.48),
            JamoBox::new(0.06, 0.06, 0.88, 0.88),
            Some(JamoBox::new(0.06, 0.58, 0.60, 0.34)),
            Some(JamoBox::new(0.66, 0.06, 0.28, 0.88)),
            None,
        ),
        // 4. Left-Right with bottom jongseong (e.g., 말, 랏, 간)
        SyllableLayoutKind::LeftRightWithJong => (
            JamoBox::new(0.08, 0.05, 0.48, 0.54),
            JamoBox::new(0.60, 0.05, 0.32, 0.54),
            None,
            None,
            Some(JamoBox::new(0.14, 0.63, 0.72, 0.32)),
        ),
        // 5. Top-Bottom with bottom jongseong (e.g., ᄆᆞᆯ, ᄯᅳᆺ, 훈)
        SyllableLayoutKind::TopBottomWithJong => (
            JamoBox::new(0.14, 0.04, 0.72, 0.34),
            JamoBox::new(0.10, 0.40, 0.80, 0.22),
            None,
            None,
            Some(JamoBox::new(0.14, 0.65, 0.72, 0.31)),
        ),
        // 6. Mixed L-wrap with bottom jongseong (e.g., 광, 원, 됭)
        SyllableLayoutKind::MixedWithJong => (
            JamoBox::new(0.08, 0.04, 0.50, 0.34),
            JamoBox::new(0.08, 0.04, 0.84, 0.58),
            Some(JamoBox::new(0.08, 0.40, 0.56, 0.22)),
            Some(JamoBox::new(0.64, 0.04, 0.28, 0.58)),
            Some(JamoBox::new(0.14, 0.65, 0.72, 0.31)),
        ),
    };

    // Bangjeom tone marks sit in the left tone gutter of the syllable cell.
    let bangjeom_box = syllable.bangjeom.map(|tone| match tone {
        BangjeomTone::SingleDot => JamoBox::new(-0.22, 0.38, 0.16, 0.20),
        BangjeomTone::DoubleDot => JamoBox::new(-0.22, 0.28, 0.16, 0.42),
    });

    GeometricSyllableLayout {
        syllable,
        orientation,
        layout_kind,
        choseong_box,
        jungseong_box,
        jungseong_horizontal_box: jung_h,
        jungseong_vertical_box: jung_v,
        jongseong_box,
        bangjeom_box,
    }
}

/// Segment and compose all Modern Hangul, Old Hangul Conjoining Jamo (`L+ V+ T*`), Bangjeom
/// tone marks (`〮`/`〯`), and Hancom PUA (`U+E0BC..=U+F8F7`) syllables in `text` into
/// [`GeometricSyllableLayout`] items.
pub fn compose_old_hangul_text(text: &str) -> Vec<GeometricSyllableLayout> {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0usize;

    while i < n {
        let ch = chars[i];

        // Case 1: Precomposed Modern Hangul syllable (U+AC00..=U+D7A3) + optional trailing Bangjeom
        if let Some((l, v, t)) = decompose_modern_syllable(ch) {
            let mut end = i + 1;
            let bangjeom = if end < n {
                BangjeomTone::from_char(chars[end]).inspect(|_| {
                    end += 1;
                })
            } else {
                None
            };
            let source_text: String = chars[i..end].iter().collect();
            let syl = OldHangulSyllable {
                choseong: vec![l],
                jungseong: vec![v],
                jongseong: t.into_iter().collect(),
                bangjeom,
                nfc_modern: Some(ch),
                source_text,
            };
            out.push(compose_geometric_layout(syl));
            i = end;
            continue;
        }

        // Case 2: Hancom PUA (U+E0BC..=U+F8F7) + optional trailing Bangjeom
        if is_hancom_pua(ch) {
            let mut end = i + 1;
            let bangjeom = if end < n {
                BangjeomTone::from_char(chars[end]).inspect(|_| {
                    end += 1;
                })
            } else {
                None
            };
            let source_text: String = chars[i..end].iter().collect();
            let syl = match decode_hancom_pua(ch) {
                Some(HancomPuaMapped::CanonicalSyllable {
                    choseong,
                    jungseong,
                    jongseong,
                    ..
                }) => OldHangulSyllable {
                    choseong: vec![choseong],
                    jungseong: vec![jungseong],
                    jongseong: jongseong.into_iter().collect(),
                    bangjeom,
                    nfc_modern: compose_modern_syllable(choseong, jungseong, jongseong),
                    source_text,
                },
                Some(HancomPuaMapped::CanonicalJamo { jamo, .. }) => {
                    let mut cho = Vec::new();
                    let mut jung = Vec::new();
                    let mut jong = Vec::new();
                    if is_choseong(jamo) {
                        cho.push(jamo);
                    } else if is_jungseong(jamo) {
                        jung.push(jamo);
                    } else if is_jongseong(jamo) {
                        jong.push(jamo);
                    }
                    OldHangulSyllable {
                        choseong: cho,
                        jungseong: jung,
                        jongseong: jong,
                        bangjeom,
                        nfc_modern: None,
                        source_text,
                    }
                }
                _ => OldHangulSyllable {
                    choseong: vec!['\u{115F}'],
                    jungseong: vec!['\u{1160}'],
                    jongseong: Vec::new(),
                    bangjeom,
                    nfc_modern: None,
                    source_text,
                },
            };
            out.push(compose_geometric_layout(syl));
            i = end;
            continue;
        }

        // Case 3: Conjoining Jamo sequence L+ V+ T* (+ optional trailing Bangjeom)
        if is_choseong(ch) || is_jungseong(ch) || is_jongseong(ch) {
            let start = i;
            let mut choseong = Vec::new();
            let mut jungseong = Vec::new();
            let mut jongseong = Vec::new();

            if is_choseong(chars[i]) {
                while i < n && is_choseong(chars[i]) {
                    choseong.push(chars[i]);
                    i += 1;
                }
                while i < n && is_jungseong(chars[i]) {
                    jungseong.push(chars[i]);
                    i += 1;
                }
                while i < n && is_jongseong(chars[i]) {
                    jongseong.push(chars[i]);
                    i += 1;
                }
            } else if is_jungseong(chars[i]) {
                while i < n && is_jungseong(chars[i]) {
                    jungseong.push(chars[i]);
                    i += 1;
                }
                while i < n && is_jongseong(chars[i]) {
                    jongseong.push(chars[i]);
                    i += 1;
                }
            } else {
                while i < n && is_jongseong(chars[i]) {
                    jongseong.push(chars[i]);
                    i += 1;
                }
            }

            let bangjeom = if i < n {
                BangjeomTone::from_char(chars[i]).inspect(|_| {
                    i += 1;
                })
            } else {
                None
            };

            let nfc_modern = if choseong.len() == 1 && jungseong.len() == 1 && jongseong.len() <= 1
            {
                compose_modern_syllable(choseong[0], jungseong[0], jongseong.first().copied())
            } else {
                None
            };

            let source_text: String = chars[start..i].iter().collect();
            let syl = OldHangulSyllable {
                choseong,
                jungseong,
                jongseong,
                bangjeom,
                nfc_modern,
                source_text,
            };
            out.push(compose_geometric_layout(syl));
            continue;
        }

        // Case 4: Prefix Bangjeom before a syllable (some texts write 〮/〯 immediately before)
        if let Some(tone) = BangjeomTone::from_char(ch)
            && i + 1 < n
            && (is_modern_hangul_syllable(chars[i + 1])
                || is_choseong(chars[i + 1])
                || is_hancom_pua(chars[i + 1]))
        {
            // Advance past prefix tone mark and attach it to the following syllable.
            let next_layouts =
                compose_old_hangul_text(&chars[(i + 1)..].iter().collect::<String>());
            if let Some(mut first) = next_layouts.into_iter().next() {
                let consumed_next = first.syllable.source_text.chars().count();
                first.syllable.bangjeom = Some(tone);
                first.syllable.source_text = chars[i..(i + 1 + consumed_next)].iter().collect();
                out.push(compose_geometric_layout(first.syllable));
                i += 1 + consumed_next;
                continue;
            }
        }

        // Non-Hangul scalar value: skip
        i += 1;
    }

    out
}

// ============================================================================
// Hancom / Hanyang PUA (U+E0BC..=U+F8F7) Lossless Round-Trip Mapping
// ============================================================================

/// Kind of Jamo represented by a Hanyang PUA standalone Jamo slot (`U+F784..=U+F8F7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PuaJamoKind {
    Choseong,
    Jungseong,
    Jongseong,
}

/// Lossless decoded representation of any Hancom PUA code point in `U+E0BC..=U+F8F7`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HancomPuaMapped {
    /// Canonical precomposed Old Hangul syllable mapping (`U+E0BC..=U+F783`) <-> `(L, V, Option<T>)`.
    CanonicalSyllable {
        pua: char,
        choseong: char,
        jungseong: char,
        jongseong: Option<char>,
    },
    /// Canonical standalone Jamo mapping (`U+F784..=U+F8F7`) <-> Unicode Jamo scalar.
    CanonicalJamo {
        pua: char,
        kind: PuaJamoKind,
        jamo: char,
    },
    /// Preserved PUA scalar inside `U+E0BC..=U+F8F7` without a built-in canonical entry,
    /// guaranteeing 100% lossless round-trip across the entire 6,204-codepoint PUA range.
    PreservedPua(char),
}

impl HancomPuaMapped {
    /// Recover the exact original Hancom PUA code point (`U+E0BC..=U+F8F7`).
    #[inline]
    pub const fn pua_char(self) -> char {
        match self {
            Self::CanonicalSyllable { pua, .. } => pua,
            Self::CanonicalJamo { pua, .. } => pua,
            Self::PreservedPua(pua) => pua,
        }
    }

    /// Render the decoded Unicode representation (Jamo sequence for canonical entries, or
    /// the preserved PUA scalar for unmapped entries).
    pub fn to_unicode_string(self) -> String {
        match self {
            Self::CanonicalSyllable {
                choseong,
                jungseong,
                jongseong,
                ..
            } => {
                let mut s = String::with_capacity(9);
                s.push(choseong);
                s.push(jungseong);
                if let Some(t) = jongseong {
                    s.push(t);
                }
                s
            }
            Self::CanonicalJamo { jamo, .. } => jamo.to_string(),
            Self::PreservedPua(pua) => pua.to_string(),
        }
    }
}

/// Canonical bijective table of classic Hunminjeongeum & Middle Korean Old Hangul syllables
/// in the Hancom/Hanyang PUA syllable block (`U+E0BC..=U+F783`).
///
/// Format: `(pua_codepoint, choseong, jungseong, Option<jongseong>)`.
/// Every PUA codepoint and every `(L, V, T)` triple in this table is strictly unique.
const CANONICAL_PUA_SYLLABLES: &[(u32, char, char, Option<char>)] = &[
    // Araea (ㆍ U+119E) open syllables for all 19 modern Choseong + historic Middle Korean Choseong
    (0xE0BC, '\u{1100}', '\u{119E}', None),             // ᄀᆞ
    (0xE0BD, '\u{1100}', '\u{119E}', Some('\u{11A8}')), // ᄀᆞᆨ
    (0xE0BE, '\u{1100}', '\u{119E}', Some('\u{11AB}')), // ᄀᆞᆫ
    (0xE0BF, '\u{1100}', '\u{119E}', Some('\u{11AF}')), // ᄀᆞᆯ
    (0xE0C0, '\u{1100}', '\u{119E}', Some('\u{11B7}')), // ᄀᆞᆷ
    (0xE0C1, '\u{1100}', '\u{119E}', Some('\u{11BA}')), // ᄀᆞᆺ
    (0xE0C2, '\u{1101}', '\u{119E}', None),             // ᄁᆞ
    (0xE0C3, '\u{1102}', '\u{119E}', None),             // ᄂᆞ
    (0xE0C4, '\u{1102}', '\u{119E}', Some('\u{11AB}')), // ᄂᆞᆫ
    (0xE0C5, '\u{1102}', '\u{119E}', Some('\u{11AF}')), // ᄂᆞᆯ
    (0xE0C6, '\u{1103}', '\u{119E}', None),             // ᄃᆞ
    (0xE0C7, '\u{1103}', '\u{119E}', Some('\u{11AF}')), // ᄃᆞᆯ
    (0xE0C8, '\u{1104}', '\u{119E}', None),             // ᄄᆞ
    (0xE0C9, '\u{1105}', '\u{119E}', None),             // ᄅᆞ
    (0xE0CA, '\u{1105}', '\u{119E}', Some('\u{11AF}')), // ᄅᆞᆯ
    (0xE0CB, '\u{1106}', '\u{119E}', None),             // ᄆᆞ
    (0xE0CC, '\u{1106}', '\u{119E}', Some('\u{11AF}')), // ᄆᆞᆯ
    (0xE0CD, '\u{1106}', '\u{119E}', Some('\u{11B7}')), // ᄆᆞᆷ
    (0xE0CE, '\u{1107}', '\u{119E}', None),             // ᄇᆞ
    (0xE0CF, '\u{1107}', '\u{119E}', Some('\u{11AF}')), // ᄇᆞᆯ
    (0xE0D0, '\u{1108}', '\u{119E}', None),             // ᄈᆞ
    (0xE0D1, '\u{1109}', '\u{119E}', None),             // ᄉᆞ
    (0xE0D2, '\u{1109}', '\u{119E}', Some('\u{11AB}')), // ᄉᆞᆫ
    (0xE0D3, '\u{1109}', '\u{119E}', Some('\u{11AF}')), // ᄉᆞᆯ
    (0xE0D4, '\u{110A}', '\u{119E}', None),             // ᄊᆞ (나랏말ᄊᆞ미)
    (0xE0D5, '\u{110B}', '\u{119E}', None),             // ᄋᆞ
    (0xE0D6, '\u{110B}', '\u{119E}', Some('\u{11AB}')), // ᄋᆞᆫ
    (0xE0D7, '\u{110B}', '\u{119E}', Some('\u{11AF}')), // ᄋᆞᆯ
    (0xE0D8, '\u{110C}', '\u{119E}', None),             // ᄌᆞ
    (0xE0D9, '\u{110D}', '\u{119E}', None),             // ᄍᆞ
    (0xE0DA, '\u{110E}', '\u{119E}', None),             // ᄎᆞ
    (0xE0DB, '\u{110F}', '\u{119E}', None),             // ᄏᆞ
    (0xE0DC, '\u{1110}', '\u{119E}', None),             // ᄐᆞ
    (0xE0DD, '\u{1111}', '\u{119E}', None),             // ᄑᆞ
    (0xE0DE, '\u{1112}', '\u{119E}', None),             // ᄒᆞ
    (0xE0DF, '\u{1112}', '\u{119E}', Some('\u{11AB}')), // ᄒᆞᆫ
    (0xE0E0, '\u{1112}', '\u{119E}', Some('\u{11AF}')), // ᄒᆞᆯ
    // Hunminjeongeum Eonhae classic Old Hangul Choseong clusters (ᄡ, ᄯ, ᄫ, ᅀ, ᅌ, ᅙ, ᄭ, ᄶ)
    (0xE0E1, '\u{1121}', '\u{1161}', None), // ᄡᅡ (나랏말ᄡᅡ미)
    (0xE0E2, '\u{1121}', '\u{119E}', None), // ᄡᆞ (나랏말ᄡᆞ미)
    (0xE0E3, '\u{1121}', '\u{1165}', None), // ᄡᅥ
    (0xE0E4, '\u{1121}', '\u{1173}', None), // ᄡᅳ
    (0xE0E5, '\u{112B}', '\u{1161}', None), // ᄫᅡ (순경음 비읍)
    (0xE0E6, '\u{112B}', '\u{1165}', None), // ᄫᅥ
    (0xE0E7, '\u{112B}', '\u{1175}', None), // ᄫᅵ
    (0xE0E8, '\u{112B}', '\u{119E}', None), // ᄫᆞ
    (0xE0E9, '\u{112D}', '\u{116E}', None), // ᄭᅮ
    (0xE0EA, '\u{112F}', '\u{1173}', None), // ᄯᅳ
    (0xE0EB, '\u{112F}', '\u{1173}', Some('\u{11BA}')), // ᄯᅳᆺ (제 ᄯᅳᆺ을)
    (0xE0EC, '\u{1136}', '\u{1161}', None), // ᄶᅡ
    (0xE0ED, '\u{1140}', '\u{1161}', None), // ᅀᅡ (반치음)
    (0xE0EE, '\u{1140}', '\u{1175}', None), // ᅀᅵ
    (0xE0EF, '\u{1140}', '\u{119E}', None), // ᅀᆞ
    (0xE0F0, '\u{114C}', '\u{1165}', None), // ᅌᅥ (옛이응)
    (0xE0F1, '\u{114C}', '\u{1161}', None), // ᅌᅡ
    (0xE0F2, '\u{1159}', '\u{1165}', None), // ᅙᅥ (여린히읗)
    (0xE0F3, '\u{1159}', '\u{1169}', None), // ᅙᅩ
    // Araea-I (ㆎ U+11A1) & Double Araea (ᆢ U+11A2)
    (0xE0F4, '\u{1100}', '\u{11A1}', None), // ᄀᆡ
    (0xE0F5, '\u{1102}', '\u{11A1}', None), // ᄂᆡ
    (0xE0F6, '\u{1106}', '\u{11A1}', None), // ᄆᆡ
    (0xE0F7, '\u{1109}', '\u{11A1}', None), // ᄉᆡ
    (0xE0F8, '\u{110B}', '\u{11A1}', None), // ᄋᆡ
    (0xE0F9, '\u{1112}', '\u{11A1}', None), // ᄒᆡ
    (0xE0FA, '\u{110B}', '\u{11A2}', None), // ᄋᆢ
];

/// Base offsets of the Hanyang PUA standalone Jamo sub-blocks inside `U+F784..=U+F8F7`:
/// - Choseong: `U+F784..=U+F800` (125 slots -> `choseong_to_index` `0..125`)
/// - Jungseong: `U+F801..=U+F85F` (95 slots -> `jungseong_to_index` `0..95`)
/// - Jongseong: `U+F860..=U+F8E8` (137 slots -> `jongseong_to_index` `0..137`)
const PUA_JAMO_CHO_BASE: u32 = 0xF784;
const PUA_JAMO_JUNG_BASE: u32 = PUA_JAMO_CHO_BASE + OLD_CHOSEONG_COUNT as u32; // 0xF801
const PUA_JAMO_JONG_BASE: u32 = PUA_JAMO_JUNG_BASE + OLD_JUNGSEONG_COUNT as u32; // 0xF860
const PUA_JAMO_JONG_END: u32 = PUA_JAMO_JONG_BASE + OLD_JONGSEONG_COUNT as u32 - 1; // 0xF8E8

/// Decode a Hancom PUA code point (`U+E0BC..=U+F8F7`) losslessly into [`HancomPuaMapped`].
///
/// Returns `None` if `ch` is outside `U+E0BC..=U+F8F7`.
pub fn decode_hancom_pua(ch: char) -> Option<HancomPuaMapped> {
    if !is_hancom_pua(ch) {
        return None;
    }
    let cp = ch as u32;

    // 1. Canonical precomposed Old Hangul syllables (binary search on sorted table)
    if let Ok(pos) = CANONICAL_PUA_SYLLABLES.binary_search_by_key(&cp, |entry| entry.0) {
        let (_, choseong, jungseong, jongseong) = CANONICAL_PUA_SYLLABLES[pos];
        return Some(HancomPuaMapped::CanonicalSyllable {
            pua: ch,
            choseong,
            jungseong,
            jongseong,
        });
    }

    // 2. Bijective standalone Jamo blocks (all 125 Choseong, 95 Jungseong, 137 Jongseong)
    if (PUA_JAMO_CHO_BASE..PUA_JAMO_JUNG_BASE).contains(&cp) {
        let idx = (cp - PUA_JAMO_CHO_BASE) as u8;
        if let Some(jamo) = index_to_choseong(idx) {
            return Some(HancomPuaMapped::CanonicalJamo {
                pua: ch,
                kind: PuaJamoKind::Choseong,
                jamo,
            });
        }
    } else if (PUA_JAMO_JUNG_BASE..PUA_JAMO_JONG_BASE).contains(&cp) {
        let idx = (cp - PUA_JAMO_JUNG_BASE) as u8;
        if let Some(jamo) = index_to_jungseong(idx) {
            return Some(HancomPuaMapped::CanonicalJamo {
                pua: ch,
                kind: PuaJamoKind::Jungseong,
                jamo,
            });
        }
    } else if (PUA_JAMO_JONG_BASE..=PUA_JAMO_JONG_END).contains(&cp) {
        let idx = (cp - PUA_JAMO_JONG_BASE) as u8;
        if let Some(jamo) = index_to_jongseong(idx) {
            return Some(HancomPuaMapped::CanonicalJamo {
                pua: ch,
                kind: PuaJamoKind::Jongseong,
                jamo,
            });
        }
    }

    // 3. Lossless preservation for any other PUA code point in U+E0BC..=U+F8F7
    Some(HancomPuaMapped::PreservedPua(ch))
}

/// Re-encode a [`HancomPuaMapped`] back to its exact Hancom PUA code point (`U+E0BC..=U+F8F7`).
#[inline]
pub const fn encode_hancom_pua(mapped: &HancomPuaMapped) -> char {
    mapped.pua_char()
}

/// Map a canonical Unicode Jamo triple `(choseong, jungseong, jongseong)` directly to its
/// Hancom PUA code point (`U+E0BC..=U+F783`) if present in the canonical syllable table.
pub fn jamo_syllable_to_hancom_pua(
    choseong: char,
    jungseong: char,
    jongseong: Option<char>,
) -> Option<char> {
    CANONICAL_PUA_SYLLABLES
        .iter()
        .find(|&&(_, l, v, t)| l == choseong && v == jungseong && t == jongseong)
        .and_then(|&(cp, _, _, _)| char::from_u32(cp))
}

/// Map any of the 125 Choseong, 95 Jungseong, or 137 Jongseong scalar values to its
/// bijective Hancom PUA standalone Jamo code point in `U+F784..=U+F8E8`.
pub const fn jamo_char_to_hancom_pua(ch: char) -> Option<char> {
    if let Some(idx) = choseong_to_index(ch) {
        return char::from_u32(PUA_JAMO_CHO_BASE + idx as u32);
    }
    if let Some(idx) = jungseong_to_index(ch) {
        return char::from_u32(PUA_JAMO_JUNG_BASE + idx as u32);
    }
    if let Some(idx) = jongseong_to_index(ch) {
        return char::from_u32(PUA_JAMO_JONG_BASE + idx as u32);
    }
    None
}

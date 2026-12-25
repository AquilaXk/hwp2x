//! Hangul Jamo Canonical NFC Composer & Old Hangul (`옛한글`) Fallback Anchor-Box Engine.
//!
//! Implements:
//! 1. **Bit-exact Unicode Hangul Algorithmic NFC Precomposition & NFD Decomposition** using
//!    canonical `SBase` (`U+AC00`), `LBase` (`U+1100`), `VBase` (`U+1161`), `TBase` (`U+11A7`),
//!    `LCount = 19`, `VCount = 21`, `TCount = 28`, `NCount = 588`, `SCount = 11172`.
//! 2. **Old Hangul (`옛한글`) Jamo Segmentation** across Unicode Hangul Jamo (`U+1100..=U+11FF`),
//!    Hangul Jamo Extended-A (`U+A960..=U+A97C`), Hangul Jamo Extended-B (`U+D7B0..=U+D7FB`),
//!    and Middle Korean Bangjeom tone marks (`U+302E` 거성 / `U+302F` 상성).
//! 3. **Fallback Optical Bounding-Box Positioning**: When the active font lacks OpenType
//!    `ccmp` / `ljmo` / `vjmo` / `tjmo` GSUB lookups for non-NFC Old Hangul syllables, computes
//!    non-overlapping normalized `[0, 1] × [0, 1]` em-square bounding boxes and optical anchors
//!    for all 6 traditional Korean geometric patterns (`육벌식`) plus standalone Jamo and dense
//!    multi-consonant cluster refinements in both horizontal and vertical (`세로쓰기`) layouts.

use crate::units::RectPx;

// ============================================================================
// Unicode Canonical Hangul Syllable Constants (Unicode Standard §3.12)
// ============================================================================

/// Start of precomposed Hangul Syllables block (`가`, `U+AC00`).
pub const S_BASE: u32 = 0xAC00;

/// Start of modern Hangul Choseong (Leading consonant) Jamo (`ᄀ`, `U+1100`).
pub const L_BASE: u32 = 0x1100;

/// Start of modern Hangul Jungseong (Medial vowel) Jamo (`ᅡ`, `U+1161`).
pub const V_BASE: u32 = 0x1161;

/// Base offset for modern Hangul Jongseong (Trailing consonant) Jamo (`U+11A7`, 1 before `ᆨ`).
pub const T_BASE: u32 = 0x11A7;

/// Number of modern Choseong Jamo (`U+1100..=U+1112`).
pub const L_COUNT: u32 = 19;

/// Number of modern Jungseong Jamo (`U+1161..=U+1175`).
pub const V_COUNT: u32 = 21;

/// Number of modern Jongseong slots including absent trailing consonant (`0` + `U+11A8..=U+11C2`).
pub const T_COUNT: u32 = 28;

/// Syllables per Choseong (`V_COUNT * T_COUNT = 588`).
pub const N_COUNT: u32 = V_COUNT * T_COUNT;

/// Total precomposed modern Hangul syllables (`L_COUNT * N_COUNT = 11,172`, `U+AC00..=U+D7A3`).
pub const S_COUNT: u32 = L_COUNT * N_COUNT;

/// Choseong filler (`U+115F`).
pub const HANGUL_CHOSEONG_FILLER: char = '\u{115F}';

/// Jungseong filler (`U+1160`).
pub const HANGUL_JUNGSEONG_FILLER: char = '\u{1160}';

/// Middle Korean Araea vowel (`ㆍ`, `U+119E`).
pub const HANGUL_JUNGSEONG_ARAEA: char = '\u{119E}';

/// Hangul Single Dot Tone Mark (`〮`, `U+302E` — Geoseong / 거성).
pub const BANGJEOM_SINGLE_DOT: char = '\u{302E}';

/// Hangul Double Dot Tone Mark (`〯`, `U+302F` — Sangseong / 상성).
pub const BANGJEOM_DOUBLE_DOT: char = '\u{302F}';

// ============================================================================
// Jamo Classification Predicates
// ============================================================================

/// Role of a Unicode scalar value inside a Hangul syllable cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JamoRole {
    /// Leading consonant (`Choseong`, `L`).
    Choseong,
    /// Medial vowel (`Jungseong`, `V`).
    Jungseong,
    /// Trailing consonant (`Jongseong`, `T`).
    Jongseong,
    /// Middle Korean pitch tone mark (`U+302E` or `U+302F`).
    ToneMark,
    /// Precomposed modern Hangul syllable (`U+AC00..=U+D7A3`).
    PrecomposedSyllable,
    /// Not a Hangul conjoining Jamo or precomposed syllable.
    NonJamo,
}

/// Returns `true` if `ch` is a modern precomposable Choseong (`U+1100..=U+1112`).
#[inline]
pub const fn is_modern_l(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x1112)
}

/// Returns `true` if `ch` is a modern precomposable Jungseong (`U+1161..=U+1175`).
#[inline]
pub const fn is_modern_v(ch: char) -> bool {
    matches!(ch as u32, 0x1161..=0x1175)
}

/// Returns `true` if `ch` is a modern precomposable Jongseong (`U+11A8..=U+11C2`).
#[inline]
pub const fn is_modern_t(ch: char) -> bool {
    matches!(ch as u32, 0x11A8..=0x11C2)
}

/// Returns `true` if `ch` is any Unicode Choseong Jamo (`U+1100..=U+115F` or Ext-A `U+A960..=U+A97C`).
#[inline]
pub const fn is_any_choseong(ch: char) -> bool {
    matches!(ch as u32, 0x1100..=0x115F | 0xA960..=0xA97C)
}

/// Returns `true` if `ch` is any Unicode Jungseong Jamo (`U+1160..=U+11A7` or Ext-B `U+D7B0..=U+D7C6`).
#[inline]
pub const fn is_any_jungseong(ch: char) -> bool {
    matches!(ch as u32, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6)
}

/// Returns `true` if `ch` is any Unicode Jongseong Jamo (`U+11A8..=U+11FF` or Ext-B `U+D7CB..=U+D7FB`).
#[inline]
pub const fn is_any_jongseong(ch: char) -> bool {
    matches!(ch as u32, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB)
}

/// Returns `true` if `ch` is a precomposed modern Hangul syllable (`U+AC00..=U+D7A3`).
#[inline]
pub const fn is_precomposed_syllable(ch: char) -> bool {
    let cp = ch as u32;
    cp >= S_BASE && cp < S_BASE + S_COUNT
}

/// Returns `true` if `ch` is a Middle Korean Bangjeom tone mark (`U+302E` or `U+302F`).
#[inline]
pub const fn is_bangjeom_tone(ch: char) -> bool {
    matches!(ch, BANGJEOM_SINGLE_DOT | BANGJEOM_DOUBLE_DOT)
}

/// Classify a Unicode scalar value into its [`JamoRole`].
#[inline]
pub const fn classify_jamo_role(ch: char) -> JamoRole {
    if is_any_choseong(ch) {
        JamoRole::Choseong
    } else if is_any_jungseong(ch) {
        JamoRole::Jungseong
    } else if is_any_jongseong(ch) {
        JamoRole::Jongseong
    } else if is_bangjeom_tone(ch) {
        JamoRole::ToneMark
    } else if is_precomposed_syllable(ch) {
        JamoRole::PrecomposedSyllable
    } else {
        JamoRole::NonJamo
    }
}

/// Returns `true` if `ch` is a complex/wide Old Hangul Choseong cluster (such as `ᄡ`, `ᄯ`, `ᄲ`,
/// `ᄳ`, `ᄴ`, `ᄵ`, `ᄶ`, `ᄸ`, `ᅚ`, or Extended-A clusters) that needs slightly wider horizontal allocation.
#[inline]
pub const fn is_wide_choseong_cluster(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1113..=0x113F | 0x1141..=0x115E | 0xA960..=0xA97C
    )
}

/// Returns `true` if `ch` is a wide/double Jongseong cluster (`ㄳ`, `ㄵ`, `ㄶ`, `ㄺ..ㅀ`, `ㅄ`,
/// or archaic double/triple finals).
#[inline]
pub const fn is_wide_jongseong_cluster(ch: char) -> bool {
    matches!(
        ch as u32,
        0x11AA
            | 0x11AC..=0x11AD
            | 0x11B0..=0x11B6
            | 0x11B9
            | 0x11C3..=0x11FF
            | 0xD7CB..=0xD7FB
    )
}

// ============================================================================
// Bit-Exact Canonical NFC Precomposition & NFD Decomposition Fast-Path
// ============================================================================

/// Compose a modern `(L, V)` pair into a precomposed Hangul LV syllable (`U+AC00..=U+D788`).
///
/// Formula (Unicode §3.12): `S = SBase + (L - LBase) * NCount + (V - VBase) * TCount`.
#[inline]
pub const fn compose_modern_lv(l: char, v: char) -> Option<char> {
    if !is_modern_l(l) || !is_modern_v(v) {
        return None;
    }
    let l_idx = (l as u32) - L_BASE;
    let v_idx = (v as u32) - V_BASE;
    let s = S_BASE + l_idx * N_COUNT + v_idx * T_COUNT;
    char::from_u32(s)
}

/// Attach a modern trailing consonant `T` to a precomposed LV syllable (where `(S - SBase) % TCount == 0`).
#[inline]
pub fn attach_modern_t_to_lv(lv_syllable: char, t: char) -> Option<char> {
    if !is_precomposed_syllable(lv_syllable) || !is_modern_t(t) {
        return None;
    }
    let s_idx = (lv_syllable as u32) - S_BASE;
    if !s_idx.is_multiple_of(T_COUNT) {
        return None;
    }
    let t_idx = (t as u32) - T_BASE;
    char::from_u32(S_BASE + s_idx + t_idx)
}

/// Compose a modern `(L, V, Option<T>)` triple into a precomposed Hangul syllable (`U+AC00..=U+D7A3`).
///
/// Returns `None` for any non-modern (Old Hangul) Jamo or out-of-range code point.
#[inline]
pub const fn compose_modern_lvt(l: char, v: char, t: Option<char>) -> Option<char> {
    if !is_modern_l(l) || !is_modern_v(v) {
        return None;
    }
    let l_idx = (l as u32) - L_BASE;
    let v_idx = (v as u32) - V_BASE;
    let t_idx = match t {
        None => 0,
        Some(tc) => {
            if !is_modern_t(tc) {
                return None;
            }
            (tc as u32) - T_BASE
        }
    };
    let s = S_BASE + l_idx * N_COUNT + v_idx * T_COUNT + t_idx;
    char::from_u32(s)
}

/// Canonically decompose a precomposed modern Hangul syllable (`U+AC00..=U+D7A3`) into `(L, V, Option<T>)`.
#[inline]
pub const fn decompose_modern_syllable(s: char) -> Option<(char, char, Option<char>)> {
    if !is_precomposed_syllable(s) {
        return None;
    }
    let s_idx = (s as u32) - S_BASE;
    let l_idx = s_idx / N_COUNT;
    let v_idx = (s_idx % N_COUNT) / T_COUNT;
    let t_idx = s_idx % T_COUNT;

    let Some(l) = char::from_u32(L_BASE + l_idx) else {
        return None;
    };
    let Some(v) = char::from_u32(V_BASE + v_idx) else {
        return None;
    };
    let t = if t_idx == 0 {
        None
    } else {
        char::from_u32(T_BASE + t_idx)
    };
    Some((l, v, t))
}

/// Fast-path NFC Hangul composition over an arbitrary string.
///
/// Canonically merges `L + V -> LV` and `LV + T -> LVT` for modern Hangul Jamo while
/// leaving all Old Hangul Jamo sequences, Bangjeom tone marks, and other characters untouched.
pub fn nfc_compose_hangul_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev: Option<char> = None;

    for ch in input.chars() {
        if let Some(p) = prev {
            if let Some(lv) = compose_modern_lv(p, ch) {
                prev = Some(lv);
                continue;
            }
            if let Some(lvt) = attach_modern_t_to_lv(p, ch) {
                prev = Some(lvt);
                continue;
            }
            out.push(p);
        }
        prev = Some(ch);
    }

    if let Some(p) = prev {
        out.push(p);
    }
    out
}

/// Canonically NFD-decompose every precomposed modern Hangul syllable in `input` into
/// its constituent `L + V (+ T)` Conjoining Jamo sequence.
pub fn nfd_decompose_hangul_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for ch in input.chars() {
        if let Some((l, v, t)) = decompose_modern_syllable(ch) {
            out.push(l);
            out.push(v);
            if let Some(tc) = t {
                out.push(tc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Map a Hangul Compatibility Jamo (`U+3131..=U+3163`) to its corresponding modern Conjoining
/// Choseong (`L`) if applicable.
pub const fn compat_jamo_to_choseong(ch: char) -> Option<char> {
    match ch {
        'ㄱ' => Some('\u{1100}'),
        'ㄲ' => Some('\u{1101}'),
        'ㄴ' => Some('\u{1102}'),
        'ㄷ' => Some('\u{1103}'),
        'ㄸ' => Some('\u{1104}'),
        'ㄹ' => Some('\u{1105}'),
        'ㅁ' => Some('\u{1106}'),
        'ㅂ' => Some('\u{1107}'),
        'ㅃ' => Some('\u{1108}'),
        'ㅅ' => Some('\u{1109}'),
        'ㅆ' => Some('\u{110A}'),
        'ㅇ' => Some('\u{110B}'),
        'ㅈ' => Some('\u{110C}'),
        'ㅉ' => Some('\u{110D}'),
        'ㅊ' => Some('\u{110E}'),
        'ㅋ' => Some('\u{110F}'),
        'ㅌ' => Some('\u{1110}'),
        'ㅍ' => Some('\u{1111}'),
        'ㅎ' => Some('\u{1112}'),
        _ => None,
    }
}

/// Map a Hangul Compatibility Vowel (`U+314F..=U+3163`) to its modern Conjoining Jungseong (`V`).
pub const fn compat_jamo_to_jungseong(ch: char) -> Option<char> {
    let cp = ch as u32;
    if matches!(cp, 0x314F..=0x3163) {
        char::from_u32(V_BASE + (cp - 0x314F))
    } else {
        None
    }
}

// ============================================================================
// Vowel Geometric Orientation & 6-Way Korean Syllable Box Patterns (육벌식)
// ============================================================================

/// Geometric placement class of a Hangul Jungseong vowel relative to Choseong.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VowelGeometryClass {
    /// Placed to the right of Choseong (`ㅏ ㅐ ㅑ ㅒ ㅓ ㅔ ㅕ ㅖ ㅣ`, etc.).
    RightVertical,
    /// Placed below Choseong (`ㅗ ㅛ ㅜ ㅠ ㅡ ㆍ ᆢ`, etc.).
    BottomHorizontal,
    /// Wraps both beneath and to the right of Choseong (`ㅘ ㅙ ㅚ ㅝ ㅞ ㅟ ㅢ ㆎ`, etc.).
    WrapMixed,
}

/// Classify any Unicode Jungseong (`U+1160..=U+11A7` or Ext-B `U+D7B0..=U+D7C6`) into its
/// [`VowelGeometryClass`] for 6-beol optical box layout.
pub const fn classify_vowel_geometry(v: char) -> VowelGeometryClass {
    match v as u32 {
        // Modern vertical-right vowels: ㅏ ㅐ ㅑ ㅒ ㅓ ㅔ ㅕ ㅖ ㅣ
        0x1161..=0x1168
        | 0x1175
        // Old vertical-right compound vowels (ㅏ-series, ㅓ-series, ㅣ-series)
        | 0x1176..=0x1179
        | 0x118E..=0x1190
        | 0x1193
        | 0x1198..=0x119D
        | 0x11A3..=0x11A7
        | 0xD7B5..=0xD7B9
        | 0xD7C4..=0xD7C6 => VowelGeometryClass::RightVertical,

        // Modern bottom-horizontal vowels: ㅗ ㅛ ㅜ ㅠ ㅡ
        0x1169
        | 0x116D..=0x116E
        | 0x1172..=0x1173
        // Old bottom-horizontal vowels (ㅗ-ㅗ, ㅜ-ㅜ, ㅡ-ㅡ, Araea ㆍ U+119E, Double Araea ᆢ U+11A2)
        | 0x117A..=0x117F
        | 0x1182..=0x1183
        | 0x1186..=0x1187
        | 0x118C..=0x118D
        | 0x1191..=0x1192
        | 0x1195..=0x1197
        | 0x119E..=0x11A0
        | 0x11A2
        | 0xD7B0..=0xD7B4
        | 0xD7C0..=0xD7C1 => VowelGeometryClass::BottomHorizontal,

        // Mixed L-wrap vowels: ㅘ ㅙ ㅚ ㅝ ㅞ ㅟ ㅢ, Araea-i (U+11A1), and compound wrap vowels
        _ => VowelGeometryClass::WrapMixed,
    }
}

/// Geometric syllable composition pattern (6-beol + standalone fallbacks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HangulBoxPattern {
    /// Choseong left, Vertical vowel right, no Jongseong (`가`, `ᄡᅡ`).
    LvRight,
    /// Choseong top, Horizontal vowel bottom, no Jongseong (`고`, `ᄆᆞ`).
    LvBottom,
    /// Choseong top-left, Mixed L-wrap vowel below+right, no Jongseong (`과`, `ᄊᆞㅣ`).
    LvMixed,
    /// Choseong top-left, Vertical vowel top-right, Jongseong bottom (`간`, `ᄡᅡᆺ`).
    LvtRight,
    /// Choseong top, Horizontal vowel middle, Jongseong bottom (`곰`, `ᄆᆞᆯ`, `ᄯᅳᆺ`).
    LvtBottom,
    /// Choseong top-left, Mixed L-wrap vowel middle+right, Jongseong bottom (`광`, `ᅌᅪᆼ`).
    LvtMixed,
    /// Standalone Choseong without vowel or trailing consonant.
    StandaloneL,
    /// Standalone Jungseong without leading consonant.
    StandaloneV,
    /// Standalone Jongseong without leading consonant or vowel.
    StandaloneT,
}

// ============================================================================
// OpenType GSUB Capability Flags & Rendering Strategy
// ============================================================================

/// Flags describing which Hangul OpenType GSUB features the active font exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FontGsubCapabilities {
    /// Glyph Composition/Decomposition (`ccmp`) feature present.
    pub has_ccmp: bool,
    /// Leading Jamo Forms (`ljmo`) feature present.
    pub has_ljmo: bool,
    /// Vowel Jamo Forms (`vjmo`) feature present.
    pub has_vjmo: bool,
    /// Trailing Jamo Forms (`tjmo`) feature present.
    pub has_tjmo: bool,
}

impl FontGsubCapabilities {
    /// Font supports full OpenType Old Hangul shaping (`ccmp` + `ljmo` + `vjmo` + `tjmo`).
    pub const fn full_old_hangul() -> Self {
        Self {
            has_ccmp: true,
            has_ljmo: true,
            has_vjmo: true,
            has_tjmo: true,
        }
    }

    /// Font lacks Old Hangul Jamo GSUB lookups (typical modern-only or fallback font).
    pub const fn none() -> Self {
        Self {
            has_ccmp: false,
            has_ljmo: false,
            has_vjmo: false,
            has_tjmo: false,
        }
    }

    /// Returns `true` if the font has all GSUB features required to shape an Old Hangul cluster
    /// with the specified component presence.
    #[inline]
    pub const fn supports_cluster(self, has_l: bool, has_v: bool, has_t: bool) -> bool {
        let l_ok = !has_l || self.has_ljmo;
        let v_ok = !has_v || self.has_vjmo;
        let t_ok = !has_t || self.has_tjmo;
        l_ok && v_ok && t_ok && (self.has_ccmp || (self.has_ljmo && self.has_vjmo))
    }
}

/// Strategy selected to render a segmented Hangul syllable cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClusterRenderStrategy {
    /// Canonically precomposed into a single modern NFC Hangul syllable (`U+AC00..=U+D7A3`).
    NfcPrecomposed(char),
    /// Handed off to the font's native OpenType `ccmp`/`ljmo`/`vjmo`/`tjmo` GSUB pipeline.
    OpenTypeGsub,
    /// Font lacks required GSUB lookups; render individual Jamo into computed optical anchor boxes.
    FallbackGeometricBoxes,
}

// ============================================================================
// Normalized Em-Square Bounding Boxes & Optical Anchors
// ============================================================================

/// Axis-aligned bounding box in normalized em-square coordinates (`[0.0, 1.0] × [0.0, 1.0]`, Y-down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NormalizedBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl NormalizedBox {
    /// Construct a normalized box with positive dimensions.
    #[inline]
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge (`x + width`).
    #[inline]
    pub fn right(self) -> f64 {
        self.x + self.width
    }

    /// Bottom edge (`y + height`).
    #[inline]
    pub fn bottom(self) -> f64 {
        self.y + self.height
    }

    /// Geometric center `(cx, cy)` in em units.
    #[inline]
    pub fn center(self) -> (f64, f64) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    /// Normalized area (`width * height`).
    #[inline]
    pub fn area(self) -> f64 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    /// Returns `true` if this box lies completely within `[0.0 - eps, 1.0 + eps]²`.
    #[inline]
    pub fn is_within_unit_em(self, eps: f64) -> bool {
        self.x >= -eps
            && self.y >= -eps
            && self.right() <= 1.0 + eps
            && self.bottom() <= 1.0 + eps
            && self.width > 0.0
            && self.height > 0.0
    }

    /// Returns `true` if the open interiors of `self` and `other` overlap by more than `tolerance`.
    #[inline]
    pub fn overlaps(self, other: Self, tolerance: f64) -> bool {
        let ox = self.right().min(other.right()) - self.x.max(other.x);
        let oy = self.bottom().min(other.bottom()) - self.y.max(other.y);
        ox > tolerance && oy > tolerance
    }

    /// Project this normalized em-square box into concrete pixel coordinates.
    #[inline]
    pub fn to_rect_px(self, cell_left_x: f64, cell_top_y: f64, em_w: f64, em_h: f64) -> RectPx {
        RectPx {
            x: cell_left_x + self.x * em_w,
            y: cell_top_y + self.y * em_h,
            width: self.width * em_w,
            height: self.height * em_h,
        }
    }
}

/// Optical positioning anchor point inside the normalized em-square (`[0, 1] × [0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpticalAnchor {
    /// Optical center X (em units).
    pub x_em: f64,
    /// Optical center Y (em units).
    pub y_em: f64,
    /// Local glyph baseline Y within the em-square (em units).
    pub baseline_y_em: f64,
}

/// Computed fallback placement for one Jamo component (`L`, `V`, or `T`) within a syllable cell.
#[derive(Debug, Clone, PartialEq)]
pub struct JamoComponentBox {
    pub role: JamoRole,
    /// One or more Jamo scalar values sharing this slot (e.g., stacked/multi-choseong sequences).
    pub chars: Vec<char>,
    /// Target bounding box inside `[0, 1] × [0, 1]`.
    pub normalized_box: NormalizedBox,
    /// Optical alignment anchor for glyph drawing.
    pub anchor: OpticalAnchor,
    /// Horizontal scale factor to fit this Jamo's natural glyph into `normalized_box.width`.
    pub scale_x: f64,
    /// Vertical scale factor to fit this Jamo's natural glyph into `normalized_box.height`.
    pub scale_y: f64,
    /// `true` if the component is a complex multi-consonant Old Hangul cluster.
    pub is_complex_cluster: bool,
}

/// Flank position for Middle Korean Bangjeom (`방점`, `U+302E`/`U+302F`) pitch tone dots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BangjeomFlank {
    /// Left side of the syllable em-square (canonical Hunminjeongeum vertical & Unicode placement).
    LeftFlank,
    /// Top-left overhang when horizontal compact spacing is requested.
    TopLeft,
}

/// Positioned Bangjeom tone mark attached to a Hangul syllable cluster.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BangjeomAnchor {
    pub tone_char: char,
    /// `1` for Geoseong (`〮`, `U+302E`), `2` for Sangseong (`〯`, `U+302F`).
    pub dot_count: u8,
    pub flank: BangjeomFlank,
    /// Normalized box relative to the syllable em-square (X may be negative on left flank).
    pub normalized_box: NormalizedBox,
    pub anchor: OpticalAnchor,
}

/// A segmented & composed Hangul syllable cluster (modern NFC, OpenType GSUB, or fallback geometric).
#[derive(Debug, Clone, PartialEq)]
pub struct ComposedHangulCluster {
    /// Original UTF-8 slice for this cluster.
    pub source_text: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub char_start: usize,
    pub char_end: usize,
    pub strategy: ClusterRenderStrategy,
    pub pattern: HangulBoxPattern,
    pub vowel_class: Option<VowelGeometryClass>,
    /// Constituent L/V/T placement boxes (populated for fallback geometric rendering and diagnostics).
    pub components: Vec<JamoComponentBox>,
    /// Optional Middle Korean Bangjeom tone mark anchor.
    pub bangjeom: Option<BangjeomAnchor>,
    /// Syllable em-cell width (px).
    pub em_width_px: f64,
    /// Syllable em-cell height (px).
    pub em_height_px: f64,
    /// `true` when laid out inside a vertical (`세로쓰기`) column.
    pub is_vertical: bool,
}

impl ComposedHangulCluster {
    /// Compute concrete pixel-space [`RectPx`] boxes for all L/V/T components given the
    /// syllable em-cell's top-left corner `(cell_left_x, cell_top_y)`.
    pub fn component_rects_px(&self, cell_left_x: f64, cell_top_y: f64) -> Vec<(JamoRole, RectPx)> {
        self.components
            .iter()
            .map(|c| {
                (
                    c.role,
                    c.normalized_box.to_rect_px(
                        cell_left_x,
                        cell_top_y,
                        self.em_width_px,
                        self.em_height_px,
                    ),
                )
            })
            .collect()
    }

    /// Compute the concrete pixel-space [`RectPx`] for the attached Bangjeom tone mark, if any.
    pub fn bangjeom_rect_px(&self, cell_left_x: f64, cell_top_y: f64) -> Option<RectPx> {
        self.bangjeom.map(|b| {
            b.normalized_box.to_rect_px(
                cell_left_x,
                cell_top_y,
                self.em_width_px,
                self.em_height_px,
            )
        })
    }

    /// Returns `true` if no pair of distinct L/V/T component boxes overlap beyond `tolerance`.
    pub fn has_non_overlapping_components(&self, tolerance: f64) -> bool {
        for i in 0..self.components.len() {
            for j in (i + 1)..self.components.len() {
                // In WrapMixed patterns, the L-shaped vowel wraps around Choseong's right and
                // bottom edges, so we compare the Choseong box against the dedicated non-overlapping
                // inner clearance rather than the full L-wrap envelope.
                if matches!(
                    self.pattern,
                    HangulBoxPattern::LvMixed | HangulBoxPattern::LvtMixed
                ) && self.components[i].role == JamoRole::Choseong
                    && self.components[j].role == JamoRole::Jungseong
                {
                    continue;
                }
                if self.components[i]
                    .normalized_box
                    .overlaps(self.components[j].normalized_box, tolerance)
                {
                    return false;
                }
            }
        }
        true
    }
}

/// Build an [`OpticalAnchor`] from a normalized component box and role-specific baseline bias.
#[inline]
fn anchor_for_box(b: NormalizedBox, role: JamoRole) -> OpticalAnchor {
    let (cx, cy) = b.center();
    let baseline_ratio = match role {
        JamoRole::Choseong => 0.84,
        JamoRole::Jungseong => 0.86,
        JamoRole::Jongseong => 0.88,
        JamoRole::ToneMark | JamoRole::PrecomposedSyllable | JamoRole::NonJamo => 0.85,
    };
    OpticalAnchor {
        x_em: cx,
        y_em: cy,
        baseline_y_em: b.y + b.height * baseline_ratio,
    }
}

/// Compute normalized L/V/T bounding boxes for a single Hangul cluster according to the
/// 6-way Korean typographic grid (`육벌식`) with optical adjustments for complex Old Hangul
/// clusters (e.g., wide triple-consonant Choseong, Araea `ㆍ`, and wide Jongseong).
pub fn compute_old_hangul_anchor_boxes(
    l_chars: &[char],
    v_chars: &[char],
    t_chars: &[char],
    is_vertical: bool,
) -> (
    HangulBoxPattern,
    Option<VowelGeometryClass>,
    Vec<JamoComponentBox>,
) {
    let has_l =
        !l_chars.is_empty() && !(l_chars.len() == 1 && l_chars[0] == HANGUL_CHOSEONG_FILLER);
    let has_v =
        !v_chars.is_empty() && !(v_chars.len() == 1 && v_chars[0] == HANGUL_JUNGSEONG_FILLER);
    let has_t = !t_chars.is_empty();

    let vowel_class = if has_v {
        // If multiple Jungseong are present (e.g., bottom vowel + vertical vowel), promote to WrapMixed.
        if v_chars.len() >= 2 {
            let has_vert = v_chars
                .iter()
                .any(|&c| classify_vowel_geometry(c) == VowelGeometryClass::RightVertical);
            let has_horiz = v_chars
                .iter()
                .any(|&c| classify_vowel_geometry(c) == VowelGeometryClass::BottomHorizontal);
            if has_vert && has_horiz {
                Some(VowelGeometryClass::WrapMixed)
            } else {
                Some(classify_vowel_geometry(v_chars[0]))
            }
        } else {
            Some(classify_vowel_geometry(v_chars[0]))
        }
    } else {
        None
    };

    let wide_l = l_chars.len() > 1 || l_chars.iter().any(|&c| is_wide_choseong_cluster(c));
    let wide_t = t_chars.len() > 1 || t_chars.iter().any(|&c| is_wide_jongseong_cluster(c));
    let is_araea = v_chars.contains(&HANGUL_JUNGSEONG_ARAEA) || v_chars.contains(&'\u{11A2}');

    // Vertical writing slightly tightens left-right margins so glyphs center cleanly on the column axis.
    let margin_x = if is_vertical { 0.05 } else { 0.04 };
    let margin_y = 0.04;
    let inner_w = 1.0 - 2.0 * margin_x;
    let inner_h = 1.0 - 2.0 * margin_y;
    let gap = 0.03;

    let pattern = match (has_l, vowel_class, has_t) {
        (true, Some(VowelGeometryClass::RightVertical), false) => HangulBoxPattern::LvRight,
        (true, Some(VowelGeometryClass::BottomHorizontal), false) => HangulBoxPattern::LvBottom,
        (true, Some(VowelGeometryClass::WrapMixed), false) => HangulBoxPattern::LvMixed,
        (true, Some(VowelGeometryClass::RightVertical), true) => HangulBoxPattern::LvtRight,
        (true, Some(VowelGeometryClass::BottomHorizontal), true) => HangulBoxPattern::LvtBottom,
        (true, Some(VowelGeometryClass::WrapMixed), true) => HangulBoxPattern::LvtMixed,
        (true, None, _) => HangulBoxPattern::StandaloneL,
        (false, Some(_), _) => HangulBoxPattern::StandaloneV,
        (false, None, true) => HangulBoxPattern::StandaloneT,
        (false, None, false) => HangulBoxPattern::StandaloneL,
    };

    let mut components = Vec::with_capacity(3);

    match pattern {
        HangulBoxPattern::LvRight => {
            let l_ratio = if wide_l { 0.62 } else { 0.56 };
            let l_w = (inner_w - gap) * l_ratio;
            let v_w = inner_w - gap - l_w;
            let l_box = NormalizedBox::new(margin_x, margin_y + 0.04, l_w, inner_h - 0.08);
            let v_box = NormalizedBox::new(margin_x + l_w + gap, margin_y, v_w, inner_h);
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, false));
        }
        HangulBoxPattern::LvBottom => {
            let l_ratio = if is_araea { 0.62 } else { 0.54 };
            let l_h = (inner_h - gap) * l_ratio;
            let v_h = inner_h - gap - l_h;
            let l_inset = if wide_l { 0.0 } else { 0.06 };
            let l_box =
                NormalizedBox::new(margin_x + l_inset, margin_y, inner_w - 2.0 * l_inset, l_h);
            let v_box = NormalizedBox::new(margin_x, margin_y + l_h + gap, inner_w, v_h);
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, false));
        }
        HangulBoxPattern::LvMixed => {
            // Choseong sits in upper-left quadrant; mixed vowel wraps below and to the right.
            let l_w = inner_w * if wide_l { 0.56 } else { 0.50 };
            let l_h = inner_h * 0.48;
            let l_box = NormalizedBox::new(margin_x, margin_y, l_w, l_h);
            let v_box = NormalizedBox::new(margin_x, margin_y, inner_w, inner_h);
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, true));
        }
        HangulBoxPattern::LvtRight => {
            let upper_h = (inner_h - gap) * 0.60;
            let lower_h = inner_h - gap - upper_h;
            let l_ratio = if wide_l { 0.62 } else { 0.56 };
            let l_w = (inner_w - gap) * l_ratio;
            let v_w = inner_w - gap - l_w;
            let t_inset = if wide_t { 0.0 } else { 0.06 };

            let l_box = NormalizedBox::new(margin_x, margin_y + 0.02, l_w, upper_h - 0.02);
            let v_box = NormalizedBox::new(margin_x + l_w + gap, margin_y, v_w, upper_h);
            let t_box = NormalizedBox::new(
                margin_x + t_inset,
                margin_y + upper_h + gap,
                inner_w - 2.0 * t_inset,
                lower_h,
            );
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, false));
            components.push(build_component(JamoRole::Jongseong, t_chars, t_box, wide_t));
        }
        HangulBoxPattern::LvtBottom => {
            let l_h = (inner_h - 2.0 * gap) * if is_araea { 0.40 } else { 0.36 };
            let v_h = (inner_h - 2.0 * gap) * if is_araea { 0.22 } else { 0.26 };
            let t_h = inner_h - 2.0 * gap - l_h - v_h;
            let l_inset = if wide_l { 0.02 } else { 0.08 };
            let t_inset = if wide_t { 0.0 } else { 0.06 };

            let l_box =
                NormalizedBox::new(margin_x + l_inset, margin_y, inner_w - 2.0 * l_inset, l_h);
            let v_box = NormalizedBox::new(margin_x, margin_y + l_h + gap, inner_w, v_h);
            let t_box = NormalizedBox::new(
                margin_x + t_inset,
                margin_y + l_h + v_h + 2.0 * gap,
                inner_w - 2.0 * t_inset,
                t_h,
            );
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, false));
            components.push(build_component(JamoRole::Jongseong, t_chars, t_box, wide_t));
        }
        HangulBoxPattern::LvtMixed => {
            let upper_h = (inner_h - gap) * 0.62;
            let lower_h = inner_h - gap - upper_h;
            let l_w = inner_w * if wide_l { 0.56 } else { 0.50 };
            let l_h = upper_h * 0.62;
            let t_inset = if wide_t { 0.0 } else { 0.06 };

            let l_box = NormalizedBox::new(margin_x, margin_y, l_w, l_h);
            let v_box = NormalizedBox::new(margin_x, margin_y, inner_w, upper_h);
            let t_box = NormalizedBox::new(
                margin_x + t_inset,
                margin_y + upper_h + gap,
                inner_w - 2.0 * t_inset,
                lower_h,
            );
            components.push(build_component(JamoRole::Choseong, l_chars, l_box, wide_l));
            components.push(build_component(JamoRole::Jungseong, v_chars, v_box, true));
            components.push(build_component(JamoRole::Jongseong, t_chars, t_box, wide_t));
        }
        HangulBoxPattern::StandaloneL => {
            let b = NormalizedBox::new(
                margin_x + 0.08,
                margin_y + 0.08,
                inner_w - 0.16,
                inner_h - 0.16,
            );
            if !l_chars.is_empty() {
                components.push(build_component(JamoRole::Choseong, l_chars, b, wide_l));
            }
        }
        HangulBoxPattern::StandaloneV => {
            let b = NormalizedBox::new(
                margin_x + 0.08,
                margin_y + 0.08,
                inner_w - 0.16,
                inner_h - 0.16,
            );
            if !v_chars.is_empty() {
                components.push(build_component(JamoRole::Jungseong, v_chars, b, false));
            }
        }
        HangulBoxPattern::StandaloneT => {
            let b = NormalizedBox::new(
                margin_x + 0.08,
                margin_y + 0.45,
                inner_w - 0.16,
                inner_h * 0.45,
            );
            if !t_chars.is_empty() {
                components.push(build_component(JamoRole::Jongseong, t_chars, b, wide_t));
            }
        }
    }

    (pattern, vowel_class, components)
}

/// Construct a [`JamoComponentBox`] with derived scale ratios and optical anchor.
fn build_component(
    role: JamoRole,
    chars: &[char],
    normalized_box: NormalizedBox,
    is_complex_cluster: bool,
) -> JamoComponentBox {
    // Each raw Jamo glyph in a fallback font occupies roughly 0.72em × 0.72em; scale to fit box.
    let multi_factor = if chars.len() > 1 {
        1.0 / (chars.len() as f64)
    } else {
        1.0
    };
    let scale_x = (normalized_box.width / 0.72 * multi_factor).clamp(0.28, 1.0);
    let scale_y = (normalized_box.height / 0.72).clamp(0.28, 1.0);
    let anchor = anchor_for_box(normalized_box, role);

    JamoComponentBox {
        role,
        chars: chars.to_vec(),
        normalized_box,
        anchor,
        scale_x,
        scale_y,
        is_complex_cluster,
    }
}

/// Compute the normalized anchor box for a Middle Korean Bangjeom (`〮`/`〯`) tone mark.
///
/// In vertical writing (`세로쓰기`), Bangjeom historically sits on the **left flank** of the
/// syllable em-square (adjacent to the left edge, vertically centered on the upper-middle third).
pub fn compute_bangjeom_anchor(tone_char: char, is_vertical: bool) -> Option<BangjeomAnchor> {
    let dot_count = match tone_char {
        BANGJEOM_SINGLE_DOT => 1,
        BANGJEOM_DOUBLE_DOT => 2,
        _ => return None,
    };

    let (flank, normalized_box) = if is_vertical {
        // Left flank outside the vertical em-square (`x < 0.0`)
        let h = if dot_count == 2 { 0.34 } else { 0.18 };
        (
            BangjeomFlank::LeftFlank,
            NormalizedBox::new(-0.24, 0.50 - h * 0.5, 0.18, h),
        )
    } else {
        let h = if dot_count == 2 { 0.32 } else { 0.16 };
        (
            BangjeomFlank::LeftFlank,
            NormalizedBox::new(-0.20, 0.45 - h * 0.5, 0.16, h),
        )
    };

    let anchor = anchor_for_box(normalized_box, JamoRole::ToneMark);
    Some(BangjeomAnchor {
        tone_char,
        dot_count,
        flank,
        normalized_box,
        anchor,
    })
}

/// Segment an arbitrary string into [`ComposedHangulCluster`]s for every Hangul syllable
/// (modern precomposed, NFD modern Jamo, or Old Hangul `L+ V+ T* M?`), applying:
/// 1. Bit-exact NFC precomposition fast-path when a cluster reduces to a modern syllable (`U+AC00..=U+D7A3`).
/// 2. OpenType GSUB dispatch when `caps` supports the Old Hangul cluster's required features.
/// 3. Fallback optical anchor-box positioning when the font lacks `ccmp`/`ljmo`/`vjmo`/`tjmo`.
///
/// Non-Hangul characters are skipped by this function (returning only Hangul clusters with exact
/// byte/char spans so callers can interleave them seamlessly with other runs).
pub fn segment_and_compose_jamo_clusters(
    text: &str,
    caps: FontGsubCapabilities,
    is_vertical: bool,
    font_size_px: f64,
) -> Vec<ComposedHangulCluster> {
    let em = font_size_px.max(1.0);
    let entries: Vec<(usize, char)> = text.char_indices().collect();
    let n = entries.len();
    let mut clusters = Vec::new();
    let mut i = 0usize;

    while i < n {
        let (byte_start, ch) = entries[i];
        let role = classify_jamo_role(ch);

        match role {
            JamoRole::NonJamo | JamoRole::ToneMark => {
                i += 1;
            }
            JamoRole::PrecomposedSyllable => {
                let start = i;
                let mut syllable = ch;
                i += 1;

                // Attach trailing modern T if `syllable` is LV and followed by a single modern T,
                // OR expand into Old Hangul if followed by an archaic T or extra V/T.
                let mut extra_v: Vec<char> = Vec::new();
                let mut extra_t: Vec<char> = Vec::new();
                while i < n && is_any_jungseong(entries[i].1) {
                    extra_v.push(entries[i].1);
                    i += 1;
                }
                while i < n && is_any_jongseong(entries[i].1) {
                    extra_t.push(entries[i].1);
                    i += 1;
                }
                let mut tone: Option<char> = None;
                if i < n && is_bangjeom_tone(entries[i].1) {
                    tone = Some(entries[i].1);
                    i += 1;
                }

                let byte_end = entries[i - 1].0 + entries[i - 1].1.len_utf8();
                let source_text = text[byte_start..byte_end].to_string();

                if extra_v.is_empty()
                    && extra_t.len() == 1
                    && let Some(merged) = attach_modern_t_to_lv(syllable, extra_t[0])
                {
                    syllable = merged;
                    extra_t.clear();
                }

                let (l0, v0, t0) =
                    decompose_modern_syllable(syllable).unwrap_or(('\u{1100}', '\u{1161}', None));
                let l_vec = vec![l0];
                let mut v_vec = vec![v0];
                v_vec.extend_from_slice(&extra_v);
                let mut t_vec = Vec::new();
                if let Some(tc) = t0 {
                    t_vec.push(tc);
                }
                t_vec.extend_from_slice(&extra_t);

                let (pattern, vowel_class, components) =
                    compute_old_hangul_anchor_boxes(&l_vec, &v_vec, &t_vec, is_vertical);
                let bangjeom = tone.and_then(|tc| compute_bangjeom_anchor(tc, is_vertical));

                let strategy = if extra_v.is_empty() && extra_t.is_empty() {
                    ClusterRenderStrategy::NfcPrecomposed(syllable)
                } else if caps.supports_cluster(true, true, !t_vec.is_empty()) {
                    ClusterRenderStrategy::OpenTypeGsub
                } else {
                    ClusterRenderStrategy::FallbackGeometricBoxes
                };

                clusters.push(ComposedHangulCluster {
                    source_text,
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: i,
                    strategy,
                    pattern,
                    vowel_class,
                    components,
                    bangjeom,
                    em_width_px: em,
                    em_height_px: em,
                    is_vertical,
                });
            }
            JamoRole::Choseong | JamoRole::Jungseong | JamoRole::Jongseong => {
                let start = i;
                let mut l_vec: Vec<char> = Vec::new();
                let mut v_vec: Vec<char> = Vec::new();
                let mut t_vec: Vec<char> = Vec::new();

                while i < n && is_any_choseong(entries[i].1) {
                    l_vec.push(entries[i].1);
                    i += 1;
                }
                while i < n && is_any_jungseong(entries[i].1) {
                    v_vec.push(entries[i].1);
                    i += 1;
                }
                while i < n && is_any_jongseong(entries[i].1) {
                    t_vec.push(entries[i].1);
                    i += 1;
                }
                let mut tone: Option<char> = None;
                if i < n && is_bangjeom_tone(entries[i].1) {
                    tone = Some(entries[i].1);
                    i += 1;
                }

                let byte_end = entries[i - 1].0 + entries[i - 1].1.len_utf8();
                let source_text = text[byte_start..byte_end].to_string();

                let nfc_fast = if l_vec.len() == 1 && v_vec.len() == 1 && t_vec.len() <= 1 {
                    compose_modern_lvt(l_vec[0], v_vec[0], t_vec.first().copied())
                } else {
                    None
                };

                let (pattern, vowel_class, components) =
                    compute_old_hangul_anchor_boxes(&l_vec, &v_vec, &t_vec, is_vertical);
                let bangjeom = tone.and_then(|tc| compute_bangjeom_anchor(tc, is_vertical));

                let strategy = if let Some(syl) = nfc_fast {
                    ClusterRenderStrategy::NfcPrecomposed(syl)
                } else if caps.supports_cluster(
                    !l_vec.is_empty(),
                    !v_vec.is_empty(),
                    !t_vec.is_empty(),
                ) {
                    ClusterRenderStrategy::OpenTypeGsub
                } else {
                    ClusterRenderStrategy::FallbackGeometricBoxes
                };

                clusters.push(ComposedHangulCluster {
                    source_text,
                    byte_start,
                    byte_end,
                    char_start: start,
                    char_end: i,
                    strategy,
                    pattern,
                    vowel_class,
                    components,
                    bangjeom,
                    em_width_px: em,
                    em_height_px: em,
                    is_vertical,
                });
            }
        }
    }

    clusters
}

/// Returns `true` if `text` contains any Old Hangul conjoining Jamo (outside precomposed modern NFC)
/// or Middle Korean Bangjeom tone marks.
pub fn contains_old_hangul_jamo(text: &str) -> bool {
    text.chars().any(|ch| {
        is_bangjeom_tone(ch)
            || matches!(
                ch as u32,
                0x1113..=0x1160
                    | 0x1176..=0x11A7
                    | 0x11C3..=0x11FF
                    | 0xA960..=0xA97C
                    | 0xD7B0..=0xD7FB
            )
    })
}

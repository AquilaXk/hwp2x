//! International Complex Script Shaping, Orthographic Segmentation, Old Hangul
//! Geometric Composition, and Liang Pattern Hyphenation Engine (Wave 16).
//!
//! Modular architecture:
//! - [`arabic_shaping`]: Full Unicode Arabic Contextual Joining (`JoiningType`),
//!   presentation-form shaping (`Isolated`/`Initial`/`Medial`/`Final`), mandatory
//!   Lam-Alef ligatures (`لا`/`لأ`/`لإ`/`لآ`), and Harakat diacritic mark positioning.
//! - [`indic_sea`]: Southeast Asian & Indic orthographic cluster segmentation
//!   (Devanagari/Bengali/Tamil Virama/Halant akshar clusters + Thai/Lao/Khmer/Myanmar
//!   syllable-level word-break boundaries) for clean international line wrapping.
//! - [`hangul_old`]: Complete Old Hangul (`옛한글`) & Modern Hangul Jamo geometric
//!   syllable composer covering all 125 Old Choseong, 95 Old Jungseong, 137 Old Jongseong,
//!   Bangjeom tone marks (`〮`/`〯`), 6-way bounding-box composition, and Hancom PUA
//!   (`U+E0BC..=U+F8F7`) lossless round-trip mapping.
//! - [`hyphenation`]: Clean-room Liang Pattern Hyphenation Engine packed in a compact
//!   flat trie (`Hyphenator`) with built-in English/Latin core patterns,
//!   `left_hyphen_min = 2`, `right_hyphen_min = 3`, soft-hyphen (`U+00AD`) override,
//!   and custom exception dictionary.

pub mod arabic_shaping;
pub mod hangul_old;
pub mod hyphenation;
pub mod indic_sea;

#[cfg(test)]
mod tests;

pub use arabic_shaping::{
    ArabicPresentationForms, ContextualForm, HarakatPlacement, JoiningType, PositionedHarakat,
    ShapedArabicGlyph, classify_harakat, is_arabic_harakat, joining_type,
    mandatory_lam_alef_ligature, position_harakat, presentation_forms, resolve_contextual_forms,
    shape_arabic, shape_arabic_to_string,
};
pub use hangul_old::{
    BANGJEOM_DOUBLE_DOT, BANGJEOM_SINGLE_DOT, BangjeomTone, GeometricSyllableLayout,
    HANCOM_PUA_END, HANCOM_PUA_START, HANGUL_JUNGSEONG_ARAEA, HancomPuaMapped, JamoBox,
    OLD_CHOSEONG_COUNT, OLD_JONGSEONG_COUNT, OLD_JUNGSEONG_COUNT, OldHangulSyllable, PuaJamoKind,
    SyllableLayoutKind, VowelOrientation, choseong_to_index, classify_vowel_orientation,
    compose_geometric_layout, compose_modern_syllable, compose_old_hangul_text, decode_hancom_pua,
    decompose_modern_syllable, encode_hancom_pua, index_to_choseong, index_to_jongseong,
    index_to_jungseong, is_choseong, is_hancom_pua, is_jongseong, is_jungseong,
    is_modern_hangul_syllable, jamo_char_to_hancom_pua, jamo_syllable_to_hancom_pua,
    jongseong_to_index, jungseong_to_index, resolve_jungseong_orientation, resolve_layout_kind,
};
pub use hyphenation::{
    DEFAULT_LEFT_HYPHEN_MIN, DEFAULT_RIGHT_HYPHEN_MIN, ENGLISH_LATIN_CORE_PATTERNS,
    HWP_SOFT_HYPHEN, HyphenBreak, HyphenTrieStats, Hyphenator, SOFT_HYPHEN,
    default_english_hyphenator,
};
pub use indic_sea::{
    ClusterCategory, IndicSeaScript, OrthographicCluster, can_wrap_between_indic_sea,
    detect_indic_sea_script, indic_sea_break_opportunities, segment_indic_sea_clusters,
};

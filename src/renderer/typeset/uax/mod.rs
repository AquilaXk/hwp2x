//! UAX #14/#29, CJK Punctuation Squeeze (`약물 압축`), Optical Hanging Punctuation
//! (`줄끝 내어쓰기`), Dual-Row Warichu (`주석 두줄쓰기`), Bouten (`방점`), and Arabic
//! Kashida Justification Engine (Wave 14).
//!
//! Modular architecture:
//! - [`tables`]: Compact bit-packed two-stage Unicode property tables for branchless O(1)
//!   lookup of all 43 `LineBreakClass` values, `WordBreakClass`, `SentenceBreakClass`,
//!   `EastAsianWidth`, and `CjkPunctClass`.
//! - [`uax14`]: Full UAX #14 Unicode Line Breaking Algorithm (LB1–LB31) + 43×43 pairwise
//!   break matrix + URL-aware & Hancom `BreakLatinWord`/`BreakNonLatinWord` tailoring.
//! - [`uax29`]: Full UAX #29 Word (WB1–WB16) & Sentence (SB1–SB11) segmentation, double-click
//!   selection, word count, abbreviation suppression, and Korean eojeol/particle splitting.
//! - [`cjk_squeeze`]: KLREQ/JLREQ adjacent punctuation squeeze (`약물 압축`), line-start
//!   opening bracket reduction, full/half-width optical kerning, and line-end optical hanging.
//! - [`warichu`]: Balanced dual-row `Warichu` (`주석 두줄쓰기`) line splitter, multi-line
//!   wrapping, `Bouten` (`방점`) horizontal & vertical emphasis marks, and `PaintCommand` emitters.
//! - [`kashida`]: Arabic `Kashida` (`U+0640`) justification respecting Unicode joining classes,
//!   mandatory `Lam-Alef` ligature protection, harakat transparency, and calligraphic priority.

pub mod cjk_squeeze;
pub mod kashida;
pub mod tables;
pub mod uax14;
pub mod uax29;
pub mod warichu;

#[cfg(test)]
mod tests;

pub use cjk_squeeze::{
    CjkSqueezeConfig, CjkSqueezeOutcome, CjkSqueezeReport, GlyphSqueezeAdjustment,
    HangingPunctuationMode, LineStartOpenMode, OpticalHangingResult, SqueezeGlyph, SqueezeStrength,
    adjacent_squeeze_em, apply_cjk_squeeze_to_clusters, char_hanging_allowance_em,
    compute_cjk_squeeze, compute_optical_hanging, is_fullwidth_cjk_punct,
    line_start_open_reduction_em, optical_full_half_kerning_em,
};
pub use kashida::{
    ArabicJoiningType, KASHIDA_CHAR, KashidaConfig, KashidaInsertion, KashidaJustifyResult,
    KashidaOpportunity, KashidaPriority, arabic_joining_type, find_kashida_opportunities,
    is_mandatory_lam_alef, justify_with_kashida,
};
pub use tables::{
    CjkPunctClass, EastAsianWidth, LineBreakClass, PackedCharProps, PropertyTableStats,
    SentenceBreakClass, UnicodePropertyTable, WordBreakClass, char_props, cjk_punct_class,
    east_asian_width, line_break_class, property_table, sentence_break_class, word_break_class,
};
pub use uax14::{
    LineBreakOpportunity, LineBreakPoint, PAIR_TABLE, PairBreakAction, Uax14Config,
    break_opportunity_at_byte, evaluate_all_boundaries, line_break_opportunities,
    line_break_opportunities_with_config, line_breaks_for_para_shape, pair_break_action,
    resolve_lb1,
};
pub use uax29::{
    KoreanEojeolSplit, SentenceBreakConfig, SentenceSegment, WordKind, WordSegment, count_words,
    double_click_word_range, segment_korean_eojeol, segment_sentences,
    segment_sentences_with_config, segment_words, sentence_boundaries, sentence_boundaries_strict,
    sentence_boundaries_with_config, word_boundaries,
};
pub use warichu::{
    BoutenConfig, BoutenGlyphAnchor, BoutenOrientation, BoutenPlacement, BoutenSkipPolicy,
    BoutenStyle, WarichuAlign, WarichuBox, WarichuConfig, WarichuRow, emit_bouten_paint_commands,
    emit_warichu_paint_commands, layout_bouten, layout_warichu, layout_warichu_wrapped,
    split_warichu_two_rows,
};

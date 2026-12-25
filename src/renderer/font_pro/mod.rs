//! Pure-Rust CFF v1.0 / Type 2 CharString OTF outline interpreter, W3C WOFF 1.0
//! encoder/decoder, weighted PANOSE-10 & Korean commercial font substitution engine,
//! and lock-free cache-line-aligned SoA glyph metrics arena (Wave 15).
//!
//! 100% pure Rust, zero `unsafe`, and fully WASM-safe.

pub mod cff;
pub mod metrics_arena;
pub mod panose_match;
pub mod raster_hint;
pub mod woff;

#[cfg(test)]
mod tests;

pub use cff::{
    CffError, CffFont, CffGlyphOutline, CffHeader, CffIndex, FdSelect, FontDict, PrivateDict,
    TopDict, extract_cff_table, subr_bias,
};
pub use metrics_arena::{
    ArenaStats, DEFAULT_ARENA_CAPACITY, GLYPH_FLAG_EMPTY, GLYPH_FLAG_HAS_OUTLINE,
    GLYPH_FLAG_VERTICAL_METRICS, GlyphKey, GlyphMetrics, GlyphMetricsArena, MAX_FONT_SLOTS,
    MAX_GLYPH_ID,
};
pub use panose_match::{
    FontCandidate, KOREAN_FONT_TABLE, KoreanFontEntry, MatchStrategy, PanoseMatchResult,
    PanoseMatcher, PanoseWeights, SubstitutionResolution, compensate_advance_width,
    extract_panose_from_os2, extract_panose_from_sfnt, lookup_korean_font, panose_distance,
    resolve_font_substitution,
};
pub use woff::{
    WOFF_HEADER_SIZE, WOFF_SIGNATURE, WOFF_TABLE_ENTRY_SIZE, WoffDecoded, WoffEncodeOptions,
    WoffError, WoffHeader, WoffStats, WoffTableEntry, decode_woff, inspect_woff_stats,
    parse_woff_header, sfnt_search_params, sfnt_table_checksum, sfnt_to_woff,
    sfnt_to_woff_with_options, woff_to_sfnt,
};

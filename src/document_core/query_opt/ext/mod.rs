//! Query Optimizer v4 Extensions (Wave 15):
//! - [`hql`]: Declarative HWP Query Language (`HQL`) recursive-descent lexer, parser, compiler & executor
//! - [`korean_analyzer`]: Korean morphological stemmer (postpositions & verbal endings with exception guards),
//!   Hangul Jamo decomposition & N-gram tokenizer for high-recall Korean BM25
//! - [`fuzzy_bk`]: 64-bit Myers bit-parallel Levenshtein edit distance (Unicode chars + Hangul Jamo)
//!   & arena-allocated typo-tolerant BK-Tree
//! - [`snapshot_codec`]: Zero-copy deterministic `H2IX` binary index snapshot codec with IEEE CRC-32 checksums.

pub mod fuzzy_bk;
pub mod hql;
pub mod korean_analyzer;
pub mod snapshot_codec;

pub use fuzzy_bk::{
    BkSearchStats, BkTree, FuzzyMatch, MetricSpace, myers_edit_distance_chars,
    myers_edit_distance_jamo, myers_edit_distance_slice,
};
pub use hql::{
    CompiledHql, HqlError, HqlErrorKind, HqlExecutionResult, HqlExecutor, HqlExplainMode, HqlExpr,
    HqlOrderBy, HqlOrderField, HqlQuery, HqlSortDir, HqlSpan, compile_hql, compile_hql_for_index,
    execute_hql, parse_hql,
};
pub use korean_analyzer::{
    AnalyzedToken, KoreanAnalysisResult, KoreanAnalyzer, KoreanAnalyzerConfig,
    hangul_jongseong_index, has_hangul_batchim, is_hangul_syllable,
};
pub use snapshot_codec::{
    ColumnsSnapshotView, H2IX_HEADER_LEN, H2IX_MAGIC, H2IX_VERSION, IndexSnapshotBundle,
    RoaringSnapshotView, SnapshotError, SnapshotHeader, SnapshotKind, crc32_ieee,
    decode_document_columns_snapshot, decode_index_bundle, decode_radix_trie_snapshot,
    decode_range_index_u8_snapshot, decode_range_index_u32_snapshot, decode_roaring_snapshot,
    encode_document_columns_snapshot, encode_index_bundle, encode_radix_trie_snapshot,
    encode_range_index_u8_snapshot, encode_range_index_u32_snapshot, encode_roaring_snapshot,
    inspect_snapshot_header,
};

#[cfg(test)]
mod tests;

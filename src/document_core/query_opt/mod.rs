//! Query Optimizer v4: Roaring Hybrid BitSets, B-Tree Numeric Range Indexes,
//! Compact UTF-8 + Hangul Jamo / Choseong Radix Trie, SoA Columnar Filter Pushdown,
//! Adaptive W-TinyLFU / SLRU Query Cache, Cost-Based Planner with `EXPLAIN ANALYZE`,
//! and Fluent `QueryV4` DX API.

pub mod cache;
pub mod columnar;
pub mod corpus;
pub mod ext;
pub mod fluent;
pub mod planner;
pub mod range_index;
pub mod roaring;
pub mod trie;

/// Spec alias for [`trie`] (`query_opt::prefix_trie`).
pub use trie as prefix_trie;

pub use cache::{AdaptiveCacheStats, AdaptiveQueryCache, CacheKey, CountMinSketch4};
pub use columnar::{
    ColumnarFilter, ColumnarRowInput, ColumnarStatsCatalog, DocumentColumns, HistogramBucket,
    SelectivityHistogram, style_flags,
};
pub use fluent::{QueryClauseBuilder, QueryV4};
pub use planner::{
    DocumentIndexV4, ExplainAnalyzeReport, ExplainOperatorMetrics, ExplainPlanV4,
    PUSHDOWN_THRESHOLD, QueryExprV4, QueryPlannerV4, QueryResultV4, canonical_query_v4_hash,
    rewrite_query_v4,
};
pub use range_index::{
    DocumentRangeIndexes, RangeIndex, RangeIndexBuilder, SKIP_BLOCK_SIZE, SortedRangeIndex,
    pt_to_q4, pt_to_q4_ceil, pt_to_q4_floor,
};
pub use roaring::{
    BITMAP_WORDS, Container, ContainerKind, MAX_ARRAY_LEN, MAX_RUNS_OVER_BITMAP, RoaringBitSet,
    RoaringIter, Run16,
};
pub use trie::{
    AutocompleteSuggestion, IndexedTerm, MatchKind, PrefixTrieIndex, RadixTrie,
    contains_hangul_or_jamo, decompose_hangul_jamo, extract_hangul_choseong, is_choseong_char,
    is_choseong_only,
};

// Re-export Query Optimizer v3 compatible types so callers can seamlessly interop
pub use crate::document_core::query_optimizer::{
    Bm25Result, BoundedRegex, ControlKindFilter, ExplainPlan, QueryExpr, QueryOptions,
    QueryPredicate, QueryResult, ScoredSearchHit, SpatialBox, SpatialIndex, StyleFilter,
};

#[cfg(test)]
mod tests;

//! LLM/AI layout-aware hierarchical chunking, semantic outline tree,
//! multi-format table linearizer, and visual citation grounding (Wave 16).
//!
//! Modularized into:
//! - [`outline_tree`]: Semantic [`DocumentOutlineTree`] combining `StyleDef`,
//!   `ParaShape.heading_level`, Korean public-document/statutory numbering
//!   (`1.`, `가.`, `제1조`, ...), and font-size prominence with stable breadcrumbs.
//! - [`table_linearize`]: 6-format merged-table linearizer (`Otsl`, `Markdown`,
//!   `Html`, `JsonRecords`, `KeyValueTriples`, `NaturalKorean`) with full
//!   `row_span`/`col_span` header & row-fact expansion.
//! - [`chunker`]: Layout-aware & token-budget-aware hierarchical RAG chunker
//!   with accurate CJK/Korean + Latin token estimation, atomic tables/equations,
//!   mega-table header repetition, overlap sentences, SHA-256 [`ChunkId`], and JSONL export.
//! - [`citations`]: Visual citation grounding engine mapping any [`RagChunk`] or
//!   `(section, para, char_start..char_end)` span through [`crate::paint::TextSourceTable`]
//!   to exact [`CitationBox`] rectangles and canonical `hwp2x://` deep-link URIs.

pub mod chunker;
pub mod citations;
pub mod outline_tree;
pub mod table_linearize;

#[cfg(test)]
mod tests;

pub use chunker::{
    ChunkId, ChunkKind, ChunkOptions, RagChunk, SourceSpan, chunk_document,
    chunk_document_to_jsonl, chunk_document_with_outline, chunks_to_jsonl, estimate_tokens,
    split_sentences_with_offsets,
};
pub use citations::{
    CitationBox, GroundedCitation, build_citation_table, coalesce_citation_boxes, format_deep_link,
    format_para_deep_link, format_span_deep_link, ground_chunk, ground_chunks, ground_deep_link,
    ground_document_chunk, ground_span, ground_span_boxes, parse_deep_link,
};
pub use outline_tree::{
    DocumentOutlineTree, HeadingSource, OutlineEntry, OutlineNode, OutlineOptions,
    build_outline_tree, build_outline_tree_with_options,
};
pub use table_linearize::{
    LinearizeFormat, LinearizeOptions, ResolvedTableGrid, TableTriple, extract_table_triples,
    linearize_resolved, linearize_table, linearize_table_with_options,
};

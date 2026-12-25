//! KS X 6101 schema validator, canonical normalizer, structural delta patch & verifier (Wave 16).
//!
//! 100% clean-room, WASM-safe, and deterministic (zero `SystemTime::now()` calls).
//!
//! Modularized into:
//! - [`hwpx_schema`]: KS X 6101 / OWPML HWPX package & XML schema conformance validator
//!   (`mimetype` uncompressed-first, `META-INF/container.xml`, OPF `content.hpf` manifest/spine,
//!   `header.xml` namespaces & IDREF bounds, `section*.xml` `<hp:secPr>` placement).
//! - [`canonicalizer`]: Deterministic canonical document normalizer (`Document`, `DocumentLossless`,
//!   HWPX, HWP5) using [`crate::model::cascade::compact_doc_info`], content-sorted `BinData`,
//!   run coalescing, and ephemeral caret/timestamp stripping.
//! - [`delta_patch`]: Reversible structural delta patch format (`H2DP`) with forward/reverse
//!   operations, SHA-256 pre-state/post-state preconditions, and binary (`H2DP` + CRC32) + JSON codecs.
//! - [`roundtrip_verifier`]: Automated cross-format equivalence & fidelity verifier across
//!   `HWP5 ↔ HWPX ↔ HML ↔ DOCX ↔ ODT ↔ RTF` scoring text, paragraphs, tables, styles, footnotes,
//!   hyperlinks, and images.

pub mod canonicalizer;
pub mod delta_patch;
pub mod hwpx_schema;
pub mod roundtrip_verifier;

#[cfg(test)]
mod tests;

pub use canonicalizer::{
    CanonicalizationReport, CanonicalizeOptions, canonical_document_hash,
    canonical_document_hash_hex, canonicalize_document, canonicalize_document_in_place,
    canonicalize_document_with_options, canonicalize_hwp5_bytes, canonicalize_hwpx_bytes,
    canonicalize_lossless, canonicalize_to_hwp5, canonicalize_to_hwp5_with_options,
    canonicalize_to_hwpx, canonicalize_to_hwpx_with_options,
};
pub use delta_patch::{
    DeltaOp, DeltaPatch, DeltaPatchOptions, H2DP_FLAG_DEFLATE, H2DP_MAGIC, H2DP_SCHEMA_VERSION,
    H2dpHeader, ParaDeltaOp, ParagraphMeta, SectionMeta, TableDeltaOp, TableMeta, VecDeltaOp,
    apply_delta_patch, apply_delta_patch_in_place, compute_delta_patch, decode_delta_patch_binary,
    decode_delta_patch_json, document_state_sha256, documents_exact_equal,
    encode_delta_patch_binary, encode_delta_patch_binary_with_options, encode_delta_patch_json,
    inspect_delta_patch_binary, invert_delta_patch,
};
pub use hwpx_schema::{
    HWPX_MIMETYPE, NS_OCF_CONTAINER, NS_OPF, NS_OWPML_CORE, NS_OWPML_HEAD, NS_OWPML_PARA,
    NS_OWPML_SEC, SchemaIssue, SchemaReport, SchemaSeverity, SchemaStats, SchemaValidationOptions,
    SchemaViolationCode, validate_hwpx_schema, validate_hwpx_schema_with_options,
};
pub use roundtrip_verifier::{
    ChainRoundtripReport, ChainStepResult, CrossFormatMatrixReport, DimensionScore,
    EquivalenceReport, EquivalenceWeights, FormatRoundtripResult, RoundtripFormat,
    compare_documents, compare_documents_with_weights, verify_all_formats_matrix,
    verify_cross_format_chain, verify_single_format_roundtrip,
};

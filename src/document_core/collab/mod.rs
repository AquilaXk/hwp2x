//! Clean-room CRDT/OT real-time collaboration, presence & revision log (Wave 14).
//!
//! Modularized into:
//! - [`crdt`]: YATA/RGA sequence & rich-text CRDT (`ReplicaId`, `Clock`, `ItemId`,
//!   `StateVector`, run-length coalesced `CrdtItem` with mid-run `split_item`,
//!   `FormatMark` LWW rich-text marks, and `CrdtDocument` bridging paragraphs + tables
//!   with `Document` / `DocumentCore`).
//! - [`sync`]: Compact LEB128 varint + CRC-32 binary delta wire protocol
//!   (`encode_state_vector`, `encode_state_as_update`, `apply_update`, `merge_updates`).
//! - [`ot`]: Structured rich-text & table Operational Transform (`DocOp`, `transform`,
//!   `OtDocument`) satisfying TP1 convergence across all operation pairs.
//! - [`presence`]: Deterministic, WASM-safe multi-user `AwarenessState` (peer cursors,
//!   multi-range selections, active IME composing indicator, logical-tick expiry & delta broadcast).
//! - [`audit_log`]: Tamper-evident SHA-256 hash-chained `RevisionLog` with branches,
//!   immutable tags, `verify_chain()`, and `checkout_revision()`.

pub mod audit_log;
pub mod crdt;
pub mod ot;
pub mod presence;
pub mod sync;

#[cfg(test)]
mod tests;

pub use audit_log::{ChainVerificationError, RevisionHash, RevisionLog, RevisionSnapshot};
pub use crdt::{
    Clock, CrdtBlock, CrdtDocument, CrdtIdSeq, CrdtItem, CrdtParagraph, CrdtTable, CrdtText,
    DeleteRange, FormatAttr, FormatAttrKey, FormatMark, FormatOp, FormattedSpan, ItemId, ReplicaId,
    ResolvedFormat, StateVector,
};
pub use ot::{DocOp, OtDocument, OtParagraph, OtTable, apply_doc_op, transform};
pub use presence::{
    AwarenessDelta, AwarenessState, CursorAnchor, DEFAULT_AWARENESS_EXPIRY_TICKS,
    ImeComposingState, PeerPresence, SelectionRange,
};
pub use sync::{
    UpdateApplyStats, apply_text_update, apply_update, decode_state_vector, decode_varint_u64,
    encode_state_as_update, encode_state_vector, encode_text_state_as_update, encode_varint_u64,
    merge_updates,
};

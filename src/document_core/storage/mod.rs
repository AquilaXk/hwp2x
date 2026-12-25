//! High-performance document storage primitives (Wave 15, 100% WASM-safe).
//!
//! - [`piece_table`]: B+ tree [`PieceTable`] with dual immutable `Original` and append-only `Add`
//!   buffers, caching per-node byte, UTF-16, char, and newline metrics for **O(log N)** edits and
//!   coordinate queries on multi-MB buffers.
//! - [`interner`]: Cache-line-aligned (`#[repr(C, align(64))]`) SwissTable-inspired SWAR
//!   [`StringInterner`] (`SymId(u32)`) matching 8 control slots per `u64` instruction over a
//!   contiguous `String` arena.
//! - [`slab_arena`]: Generational bit-packed [`SlabArena`] (`GenIndex { index, generation }`)
//!   with two-level `[u64]` free-slot bitmaps, O(1) `trailing_zeros` allocation, and zero ABA bugs.
//! - [`wal`]: Pure-Rust IEEE CRC32-checksummed, LEB128-framed binary [`WalJournal`] supporting
//!   `Insert`, `Delete`, `Format`, `Checkpoint`, and `Commit` frames, truncated-tail crash
//!   recovery, corruption detection, and snapshot compaction.

pub mod interner;
pub mod piece_table;
pub mod slab_arena;
pub mod wal;

#[cfg(test)]
mod tests;

pub use interner::{
    CACHE_LINE_SLOTS, CTRL_EMPTY, CtrlCacheLine, GROUP_WIDTH, Interner, InternerStats,
    StringInterner, StyleDescriptor, SymId, default_hash_str, h2_tag, swar_match_byte,
    swar_match_empty,
};
pub use piece_table::{
    BufferKind, LineCol, MAX_PIECE_BYTES, Piece, PieceTable, PieceTableError, TextMetrics,
};
pub use slab_arena::{GenIndex, SlabArena, SlabIter};
pub use wal::{
    CompactionStats, MAX_FRAME_PAYLOAD, WAL_HEADER_LEN, WAL_MAGIC, WAL_VERSION, WalError,
    WalJournal, WalOp, WalRecord, WalRecovery, crc32_ieee, decode_uleb128, encode_uleb128,
};

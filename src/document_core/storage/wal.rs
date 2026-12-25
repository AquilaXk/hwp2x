//! Pure-Rust IEEE CRC32-checksummed, LEB128-framed binary Write-Ahead Journal (`WalJournal`).
//!
//! Designed for crash-safe undo, autosave, and incremental document persistence (100% WASM-safe):
//! - **Binary Framing**: 8-byte header (`"HWAL"`, version `u16`, flags `u16`) followed by
//!   append-only frames: `[ULEB128(payload_len)][payload][u32_le(crc32)]`, where the CRC32 covers
//!   both the LEB128 length prefix and the full payload bytes.
//! - **Operations**: `Insert`, `Delete`, `Format`, `Checkpoint`, and `Commit`, each tagged with a
//!   monotonically increasing Log Sequence Number (`lsn`) and transaction/undo-group ID (`tx_id`).
//! - **Crash Recovery**: [`WalJournal::recover_from_bytes`] cleanly strips incomplete mid-frame
//!   tails left by a crash during write while rejecting bit-flip corruption with
//!   [`WalError::ChecksumMismatch`].
//! - **Compaction**: [`WalJournal::compact`] and [`WalJournal::compact_text`] collapse arbitrary
//!   edit history into a single minimal `Checkpoint` frame.

use crate::document_core::storage::piece_table::{PieceTable, PieceTableError};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;

/// 4-byte magic identifier at the start of every WAL stream.
pub const WAL_MAGIC: [u8; 4] = *b"HWAL";

/// Current binary wire format version.
pub const WAL_VERSION: u16 = 1;

/// Byte length of the WAL stream header (`magic[4] + version[2] + flags[2]`).
pub const WAL_HEADER_LEN: usize = 8;

/// Maximum permitted payload length per frame (64 MiB) to defend against corrupt length prefixes.
pub const MAX_FRAME_PAYLOAD: usize = 64 * 1024 * 1024;

const TAG_INSERT: u8 = 1;
const TAG_DELETE: u8 = 2;
const TAG_FORMAT: u8 = 3;
const TAG_CHECKPOINT: u8 = 4;
const TAG_COMMIT: u8 = 5;

/// Compile-time IEEE 802.3 CRC-32 lookup table (reflected polynomial `0xEDB8_8320`).
const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Computes the standard IEEE 802.3 / ISO 3309 CRC-32 checksum in pure Rust.
#[inline]
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Encodes an unsigned 64-bit integer using standard unsigned LEB128.
#[inline]
pub fn encode_uleb128(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

/// Decodes an unsigned LEB128 integer, returning `(value, bytes_consumed)`.
pub fn decode_uleb128(input: &[u8]) -> Result<(u64, usize), WalError> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for (idx, &byte) in input.iter().enumerate() {
        if shift == 63 && byte > 1 {
            return Err(WalError::CorruptFrame {
                offset: idx,
                reason: "ULEB128 overflow (> 64 bits)".to_string(),
            });
        }
        result |= ((byte & 0x7F) as u64) << shift;
        if (byte & 0x80) == 0 {
            return Ok((result, idx + 1));
        }
        shift += 7;
        if shift >= 64 {
            return Err(WalError::CorruptFrame {
                offset: idx,
                reason: "ULEB128 exceeds 10 bytes".to_string(),
            });
        }
    }
    Err(WalError::TruncatedFrame { offset: 0 })
}

/// Errors returned during WAL decoding, verification, recovery, or replay.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WalError {
    #[error("invalid WAL header: {reason}")]
    InvalidHeader { reason: String },

    #[error("truncated WAL frame at byte offset {offset}")]
    TruncatedFrame { offset: usize },

    #[error(
        "CRC32 checksum mismatch at frame offset {offset}: expected 0x{expected:08x}, computed 0x{actual:08x}"
    )]
    ChecksumMismatch {
        offset: usize,
        expected: u32,
        actual: u32,
    },

    #[error("corrupt WAL frame at byte offset {offset}: {reason}")]
    CorruptFrame { offset: usize, reason: String },

    #[error("WAL replay error: {0}")]
    Replay(String),
}

impl From<PieceTableError> for WalError {
    fn from(value: PieceTableError) -> Self {
        WalError::Replay(value.to_string())
    }
}

/// Binary WAL operation variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WalOp {
    /// Insert UTF-8 `text` at `byte_offset`.
    Insert { byte_offset: u64, text: String },
    /// Delete `byte_len` bytes at `byte_offset` (recording `deleted_text` for lossless undo).
    Delete {
        byte_offset: u64,
        byte_len: u64,
        deleted_text: String,
    },
    /// Apply a key/value formatting attribute over `[byte_start, byte_end)`.
    Format {
        byte_start: u64,
        byte_end: u64,
        attr_key: String,
        attr_value: String,
    },
    /// Full document state snapshot checkpoint at `revision`.
    Checkpoint { revision: u64, snapshot: Vec<u8> },
    /// Atomic transaction / undo-group commit boundary.
    Commit { revision: u64, label: String },
}

/// Single decoded WAL record with monotonic LSN and transaction ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalRecord {
    pub lsn: u64,
    pub tx_id: u64,
    pub op: WalOp,
}

/// Outcome returned by [`WalJournal::recover_from_bytes`] and [`WalJournal::recover_salvage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecovery {
    pub journal: WalJournal,
    pub recovered_records: usize,
    pub valid_bytes: usize,
    pub truncated_tail_bytes: usize,
    pub corrupt_frames: usize,
}

/// Summary statistics returned by [`WalJournal::compact`] and [`WalJournal::compact_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionStats {
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub frames_removed: usize,
    pub checkpoint_lsn: u64,
}

fn encode_bytes(data: &[u8], out: &mut Vec<u8>) {
    encode_uleb128(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn decode_bytes<'a>(
    input: &'a [u8],
    pos: &mut usize,
    frame_off: usize,
) -> Result<&'a [u8], WalError> {
    let (len_u64, consumed) =
        decode_uleb128(&input[*pos..]).map_err(|_| WalError::CorruptFrame {
            offset: frame_off,
            reason: "invalid length varint in payload".to_string(),
        })?;
    *pos += consumed;
    let len = usize::try_from(len_u64).map_err(|_| WalError::CorruptFrame {
        offset: frame_off,
        reason: "payload field length overflows usize".to_string(),
    })?;
    if *pos + len > input.len() {
        return Err(WalError::CorruptFrame {
            offset: frame_off,
            reason: "payload field exceeds frame boundary".to_string(),
        });
    }
    let slice = &input[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn decode_string(input: &[u8], pos: &mut usize, frame_off: usize) -> Result<String, WalError> {
    let raw = decode_bytes(input, pos, frame_off)?;
    let s = std::str::from_utf8(raw).map_err(|_| WalError::CorruptFrame {
        offset: frame_off,
        reason: "invalid UTF-8 string in WAL payload".to_string(),
    })?;
    Ok(s.to_owned())
}

fn decode_u64(input: &[u8], pos: &mut usize, frame_off: usize) -> Result<u64, WalError> {
    let (v, consumed) = decode_uleb128(&input[*pos..]).map_err(|_| WalError::CorruptFrame {
        offset: frame_off,
        reason: "invalid ULEB128 integer in payload".to_string(),
    })?;
    *pos += consumed;
    Ok(v)
}

fn encode_record_payload(record: &WalRecord, payload: &mut Vec<u8>) {
    let tag = match &record.op {
        WalOp::Insert { .. } => TAG_INSERT,
        WalOp::Delete { .. } => TAG_DELETE,
        WalOp::Format { .. } => TAG_FORMAT,
        WalOp::Checkpoint { .. } => TAG_CHECKPOINT,
        WalOp::Commit { .. } => TAG_COMMIT,
    };
    payload.push(tag);
    encode_uleb128(record.lsn, payload);
    encode_uleb128(record.tx_id, payload);
    match &record.op {
        WalOp::Insert { byte_offset, text } => {
            encode_uleb128(*byte_offset, payload);
            encode_bytes(text.as_bytes(), payload);
        }
        WalOp::Delete {
            byte_offset,
            byte_len,
            deleted_text,
        } => {
            encode_uleb128(*byte_offset, payload);
            encode_uleb128(*byte_len, payload);
            encode_bytes(deleted_text.as_bytes(), payload);
        }
        WalOp::Format {
            byte_start,
            byte_end,
            attr_key,
            attr_value,
        } => {
            encode_uleb128(*byte_start, payload);
            encode_uleb128(*byte_end, payload);
            encode_bytes(attr_key.as_bytes(), payload);
            encode_bytes(attr_value.as_bytes(), payload);
        }
        WalOp::Checkpoint { revision, snapshot } => {
            encode_uleb128(*revision, payload);
            encode_bytes(snapshot, payload);
        }
        WalOp::Commit { revision, label } => {
            encode_uleb128(*revision, payload);
            encode_bytes(label.as_bytes(), payload);
        }
    }
}

fn decode_record_payload(payload: &[u8], frame_off: usize) -> Result<WalRecord, WalError> {
    if payload.is_empty() {
        return Err(WalError::CorruptFrame {
            offset: frame_off,
            reason: "empty WAL payload".to_string(),
        });
    }
    let tag = payload[0];
    let mut pos = 1usize;
    let lsn = decode_u64(payload, &mut pos, frame_off)?;
    let tx_id = decode_u64(payload, &mut pos, frame_off)?;
    let op = match tag {
        TAG_INSERT => {
            let byte_offset = decode_u64(payload, &mut pos, frame_off)?;
            let text = decode_string(payload, &mut pos, frame_off)?;
            WalOp::Insert { byte_offset, text }
        }
        TAG_DELETE => {
            let byte_offset = decode_u64(payload, &mut pos, frame_off)?;
            let byte_len = decode_u64(payload, &mut pos, frame_off)?;
            let deleted_text = decode_string(payload, &mut pos, frame_off)?;
            WalOp::Delete {
                byte_offset,
                byte_len,
                deleted_text,
            }
        }
        TAG_FORMAT => {
            let byte_start = decode_u64(payload, &mut pos, frame_off)?;
            let byte_end = decode_u64(payload, &mut pos, frame_off)?;
            let attr_key = decode_string(payload, &mut pos, frame_off)?;
            let attr_value = decode_string(payload, &mut pos, frame_off)?;
            WalOp::Format {
                byte_start,
                byte_end,
                attr_key,
                attr_value,
            }
        }
        TAG_CHECKPOINT => {
            let revision = decode_u64(payload, &mut pos, frame_off)?;
            let snapshot = decode_bytes(payload, &mut pos, frame_off)?.to_vec();
            WalOp::Checkpoint { revision, snapshot }
        }
        TAG_COMMIT => {
            let revision = decode_u64(payload, &mut pos, frame_off)?;
            let label = decode_string(payload, &mut pos, frame_off)?;
            WalOp::Commit { revision, label }
        }
        other => {
            return Err(WalError::CorruptFrame {
                offset: frame_off,
                reason: format!("unknown WAL op tag {other}"),
            });
        }
    };
    if pos != payload.len() {
        return Err(WalError::CorruptFrame {
            offset: frame_off,
            reason: format!(
                "trailing unconsumed bytes in payload ({} of {})",
                payload.len() - pos,
                payload.len()
            ),
        });
    }
    Ok(WalRecord { lsn, tx_id, op })
}

fn write_header(buf: &mut Vec<u8>) {
    buf.extend_from_slice(&WAL_MAGIC);
    buf.extend_from_slice(&WAL_VERSION.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // reserved flags
}

fn validate_header(bytes: &[u8]) -> Result<(), WalError> {
    if bytes.len() < WAL_HEADER_LEN {
        return Err(WalError::InvalidHeader {
            reason: format!(
                "stream shorter than {WAL_HEADER_LEN}-byte header ({} bytes)",
                bytes.len()
            ),
        });
    }
    if bytes[0..4] != WAL_MAGIC {
        return Err(WalError::InvalidHeader {
            reason: format!("bad magic {:?}", &bytes[0..4]),
        });
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != WAL_VERSION {
        return Err(WalError::InvalidHeader {
            reason: format!("unsupported WAL version {version} (expected {WAL_VERSION})"),
        });
    }
    Ok(())
}

/// Append-only CRC32-checksummed binary Write-Ahead Undo/Autosave Journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalJournal {
    bytes: Vec<u8>,
    records: Vec<WalRecord>,
    last_lsn: u64,
}

impl Default for WalJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl WalJournal {
    /// Creates an empty [`WalJournal`] initialized with the 8-byte WAL header.
    pub fn new() -> Self {
        let mut bytes = Vec::with_capacity(64);
        write_header(&mut bytes);
        Self {
            bytes,
            records: Vec::new(),
            last_lsn: 0,
        }
    }

    /// Appends a new edit/checkpoint/commit frame to the journal, returning its assigned LSN.
    pub fn append(&mut self, tx_id: u64, op: WalOp) -> u64 {
        self.last_lsn += 1;
        let record = WalRecord {
            lsn: self.last_lsn,
            tx_id,
            op,
        };
        let mut payload = Vec::with_capacity(32);
        encode_record_payload(&record, &mut payload);

        let frame_start = self.bytes.len();
        encode_uleb128(payload.len() as u64, &mut self.bytes);
        self.bytes.extend_from_slice(&payload);
        let crc = crc32_ieee(&self.bytes[frame_start..]);
        self.bytes.extend_from_slice(&crc.to_le_bytes());

        self.records.push(record);
        self.last_lsn
    }

    /// Convenience helper to append an [`WalOp::Insert`] frame.
    pub fn append_insert(&mut self, tx_id: u64, byte_offset: u64, text: impl Into<String>) -> u64 {
        self.append(
            tx_id,
            WalOp::Insert {
                byte_offset,
                text: text.into(),
            },
        )
    }

    /// Convenience helper to append a [`WalOp::Delete`] frame.
    pub fn append_delete(
        &mut self,
        tx_id: u64,
        byte_offset: u64,
        byte_len: u64,
        deleted_text: impl Into<String>,
    ) -> u64 {
        self.append(
            tx_id,
            WalOp::Delete {
                byte_offset,
                byte_len,
                deleted_text: deleted_text.into(),
            },
        )
    }

    /// Convenience helper to append a [`WalOp::Format`] frame.
    pub fn append_format(
        &mut self,
        tx_id: u64,
        byte_start: u64,
        byte_end: u64,
        attr_key: impl Into<String>,
        attr_value: impl Into<String>,
    ) -> u64 {
        self.append(
            tx_id,
            WalOp::Format {
                byte_start,
                byte_end,
                attr_key: attr_key.into(),
                attr_value: attr_value.into(),
            },
        )
    }

    /// Convenience helper to append a [`WalOp::Checkpoint`] frame.
    pub fn append_checkpoint(&mut self, revision: u64, snapshot: Vec<u8>) -> u64 {
        self.append(0, WalOp::Checkpoint { revision, snapshot })
    }

    /// Convenience helper to append a [`WalOp::Commit`] frame.
    pub fn append_commit(&mut self, tx_id: u64, revision: u64, label: impl Into<String>) -> u64 {
        self.append(
            tx_id,
            WalOp::Commit {
                revision,
                label: label.into(),
            },
        )
    }

    /// Raw serialized WAL stream bytes (header + all frames).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Decoded in-memory record list.
    #[inline]
    pub fn records(&self) -> &[WalRecord] {
        &self.records
    }

    /// Highest LSN recorded so far (`0` when empty).
    #[inline]
    pub fn last_lsn(&self) -> u64 {
        self.last_lsn
    }

    /// Number of frames currently in the journal.
    #[inline]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns `true` if no frames have been appended.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Strictly verifies and loads an entire WAL byte stream.
    ///
    /// Fails on header errors, mid-frame truncation, CRC32 mismatches, or corrupt payloads.
    pub fn verify_strict(bytes: &[u8]) -> Result<Self, WalError> {
        let recovery = Self::decode_stream(bytes, false, false)?;
        Ok(recovery.journal)
    }

    /// Crash recovery loader: recovers all complete, CRC32-verified frames and cleanly discards
    /// any incomplete truncated tail left by a mid-write crash.
    ///
    /// Returns `Err(`[`WalError::ChecksumMismatch`]`)` (or [`WalError::CorruptFrame`]) if any complete
    /// frame fails CRC32 integrity verification.
    pub fn recover_from_bytes(bytes: &[u8]) -> Result<WalRecovery, WalError> {
        Self::decode_stream(bytes, true, false)
    }

    /// Best-effort salvage recovery: recovers the maximal valid prefix of frames before either a
    /// truncated tail OR a corrupted frame, recording `corrupt_frames` in [`WalRecovery`].
    pub fn recover_salvage(bytes: &[u8]) -> Result<WalRecovery, WalError> {
        Self::decode_stream(bytes, true, true)
    }

    fn decode_stream(
        bytes: &[u8],
        allow_truncated_tail: bool,
        salvage_corrupt: bool,
    ) -> Result<WalRecovery, WalError> {
        validate_header(bytes)?;
        let mut pos = WAL_HEADER_LEN;
        let mut records = Vec::new();
        let mut last_lsn = 0u64;
        let mut truncated_tail_bytes = 0usize;
        let mut corrupt_frames = 0usize;

        while pos < bytes.len() {
            let frame_start = pos;
            let (payload_len_u64, varint_len) = match decode_uleb128(&bytes[pos..]) {
                Ok(v) => v,
                Err(WalError::TruncatedFrame { .. }) => {
                    if allow_truncated_tail {
                        truncated_tail_bytes = bytes.len() - frame_start;
                        break;
                    }
                    return Err(WalError::TruncatedFrame {
                        offset: frame_start,
                    });
                }
                Err(err) => {
                    if salvage_corrupt {
                        corrupt_frames += 1;
                        truncated_tail_bytes = bytes.len() - frame_start;
                        break;
                    }
                    return Err(err);
                }
            };

            let payload_len = match usize::try_from(payload_len_u64) {
                Ok(n) if n <= MAX_FRAME_PAYLOAD => n,
                _ => {
                    if salvage_corrupt {
                        corrupt_frames += 1;
                        truncated_tail_bytes = bytes.len() - frame_start;
                        break;
                    }
                    return Err(WalError::CorruptFrame {
                        offset: frame_start,
                        reason: format!("frame payload length {payload_len_u64} exceeds limit"),
                    });
                }
            };

            let payload_start = frame_start + varint_len;
            let Some(crc_start) = payload_start.checked_add(payload_len) else {
                return Err(WalError::CorruptFrame {
                    offset: frame_start,
                    reason: "frame offset arithmetic overflow".to_string(),
                });
            };
            let Some(frame_end) = crc_start.checked_add(4) else {
                return Err(WalError::CorruptFrame {
                    offset: frame_start,
                    reason: "frame offset arithmetic overflow".to_string(),
                });
            };

            if frame_end > bytes.len() {
                if allow_truncated_tail {
                    truncated_tail_bytes = bytes.len() - frame_start;
                    break;
                }
                return Err(WalError::TruncatedFrame {
                    offset: frame_start,
                });
            }

            let expected_crc = u32::from_le_bytes([
                bytes[crc_start],
                bytes[crc_start + 1],
                bytes[crc_start + 2],
                bytes[crc_start + 3],
            ]);
            let actual_crc = crc32_ieee(&bytes[frame_start..crc_start]);
            if expected_crc != actual_crc {
                if salvage_corrupt {
                    corrupt_frames += 1;
                    truncated_tail_bytes = bytes.len() - frame_start;
                    break;
                }
                return Err(WalError::ChecksumMismatch {
                    offset: frame_start,
                    expected: expected_crc,
                    actual: actual_crc,
                });
            }

            let record = match decode_record_payload(&bytes[payload_start..crc_start], frame_start)
            {
                Ok(r) => r,
                Err(err) => {
                    if salvage_corrupt {
                        corrupt_frames += 1;
                        truncated_tail_bytes = bytes.len() - frame_start;
                        break;
                    }
                    return Err(err);
                }
            };

            last_lsn = last_lsn.max(record.lsn);
            records.push(record);
            pos = frame_end;
        }

        let valid_bytes = pos;
        let journal = WalJournal {
            bytes: bytes[..valid_bytes].to_vec(),
            records,
            last_lsn,
        };
        let recovered_records = journal.records.len();
        Ok(WalRecovery {
            journal,
            recovered_records,
            valid_bytes,
            truncated_tail_bytes,
            corrupt_frames,
        })
    }

    /// Replays all frames starting from the latest `Checkpoint` (if present) into a [`PieceTable`].
    pub fn replay_into_piece_table(&self) -> Result<PieceTable, WalError> {
        self.replay_internal(false)
    }

    /// Replays only committed transactions (records with `tx_id == 0` or whose `tx_id` has a
    /// matching [`WalOp::Commit`] frame) starting from the latest `Checkpoint`.
    ///
    /// Uncommitted partial transactions left by a crash are automatically rolled back.
    pub fn replay_committed_into_piece_table(&self) -> Result<PieceTable, WalError> {
        self.replay_internal(true)
    }

    /// Convenience helper replaying the journal into a UTF-8 `String`.
    pub fn replay_text(&self) -> Result<String, WalError> {
        Ok(self.replay_into_piece_table()?.to_string())
    }

    fn replay_internal(&self, committed_only: bool) -> Result<PieceTable, WalError> {
        let start_idx = self
            .records
            .iter()
            .rposition(|r| matches!(r.op, WalOp::Checkpoint { .. }))
            .unwrap_or(0);

        let committed_txs: HashSet<u64> = if committed_only {
            self.records[start_idx..]
                .iter()
                .filter_map(|r| match r.op {
                    WalOp::Commit { .. } => Some(r.tx_id),
                    _ => None,
                })
                .collect()
        } else {
            HashSet::new()
        };

        let mut pt = PieceTable::new();
        for rec in &self.records[start_idx..] {
            if committed_only && rec.tx_id != 0 && !committed_txs.contains(&rec.tx_id) {
                continue;
            }
            match &rec.op {
                WalOp::Checkpoint { snapshot, .. } => {
                    let s = std::str::from_utf8(snapshot).map_err(|_| {
                        WalError::Replay("checkpoint snapshot is not valid UTF-8".to_string())
                    })?;
                    pt = PieceTable::from_text(s);
                }
                WalOp::Insert { byte_offset, text } => {
                    pt.insert(*byte_offset as usize, text)?;
                }
                WalOp::Delete {
                    byte_offset,
                    byte_len,
                    ..
                } => {
                    let start = *byte_offset as usize;
                    let end = start
                        .checked_add(*byte_len as usize)
                        .ok_or_else(|| WalError::Replay("delete end overflow".to_string()))?;
                    pt.delete(start..end)?;
                }
                WalOp::Format { .. } | WalOp::Commit { .. } => {}
            }
        }
        Ok(pt)
    }

    /// Compacts all historical frames into a single minimal [`WalOp::Checkpoint`] frame while
    /// advancing the monotonic LSN counter.
    pub fn compact(&mut self, revision: u64, snapshot: Vec<u8>) -> CompactionStats {
        let bytes_before = self.bytes.len();
        let frames_removed = self.records.len();

        self.bytes.clear();
        write_header(&mut self.bytes);
        self.records.clear();

        let checkpoint_lsn = self.append_checkpoint(revision, snapshot);
        CompactionStats {
            bytes_before,
            bytes_after: self.bytes.len(),
            frames_removed,
            checkpoint_lsn,
        }
    }

    /// Replays the current journal into a minimal UTF-8 text snapshot and compacts all preceding
    /// frames into a single [`WalOp::Checkpoint`] frame.
    pub fn compact_text(&mut self, revision: u64) -> Result<CompactionStats, WalError> {
        let snapshot = self.replay_text()?.into_bytes();
        Ok(self.compact(revision, snapshot))
    }
}

//! Zero-copy bitstream codec, OLE2 CFB forensic inspector, MS-OLEPS bidirectional
//! PropertySet codec, and legacy HWP 2.x / 1.5x KSSM importer (Wave 16).
//!
//! Modularized into:
//! - [`bit_reader`]: Zero-copy branchless `BitReader` / `BitWriter` (MSB & LSB, `1..=64` bits),
//!   ULEB128/SLEB128/ZigZag varints, Golomb-Rice coding, canonical Huffman table decoder/encoder,
//!   SWAR 64-bit byte & `u16`-control search, and SWAR-accelerated UTF-16LE ↔ UTF-8 batch transcoder.
//! - [`cfb_inspector`]: Full MS-CFB v3/v4 DIFAT/FAT/MiniFAT/directory forensic inspector,
//!   chain integrity validator, orphaned/unallocated sector detector, per-stream Shannon entropy,
//!   and slack space extractor (`CfbForensicReport`).
//! - [`ole_props`]: Complete MS-OLEPS bidirectional PropertySet codec supporting all standard
//!   `VT_*` types (including `VT_VECTOR` and `VT_BLOB`), multi-section streams, PID 0 dictionaries,
//!   `FILETIME` ↔ ISO-8601, and full 11,172-syllable CP949 & UTF-16LE codecs.
//! - [`hwp2_legacy`]: Clean-room 1990s HWP `V2.10` / `V2.00` / `V1.5x` KSSM/Johab importer
//!   into canonical [`crate::model::Document`].
//!
//! 100% pure safe Rust & WASM-safe.

pub mod bit_reader;
pub mod cfb_inspector;
pub mod hwp2_legacy;
pub mod ole_props;

pub use bit_reader::{
    BitOrder, BitReader, BitWriter, CanonicalHuffmanTable, decode_sleb128, decode_uleb128,
    decode_zigzag_varint, encode_sleb128, encode_uleb128, encode_zigzag_varint, read_golomb_rice,
    read_signed_golomb_rice, swar_count_byte, swar_count_u16_controls, swar_find_any_byte2,
    swar_find_byte, swar_find_u16_control, swar_find_u16_control_le_bytes, utf8_to_utf16le_fast,
    utf8_to_utf16le_into, utf16le_to_utf8_fast, utf16le_to_utf8_into, write_golomb_rice,
    write_signed_golomb_rice, zigzag_decode_i32, zigzag_decode_i64, zigzag_encode_i32,
    zigzag_encode_i64,
};
pub use cfb_inspector::{
    AnomalySeverity, CfbDirectoryEntry, CfbForensicReport, CfbHeaderInfo, ChainIntegrityIssue,
    DifatReport, DirectoryColor, DirectoryObjectType, EntropyClassification, FatReport,
    ForensicAnomaly, ForensicSectorArtifact, MiniFatReport, SlackSpaceSummary, StreamForensicInfo,
    StreamSlackMetadata, compute_shannon_entropy, extract_cfb_stream, inspect_cfb,
    sector_entropy_histogram,
};
pub use hwp2_legacy::{
    HWP2_DOC_INFO_LEN, HWP2_SUMMARY_LEN, HWP15_SIGNATURE, HWP20_SIGNATURE, HWP21_SIGNATURE,
    Hwp2Header, Hwp2ParseResult, Hwp2ParseStats, Hwp2Version, LegacyTextEncoding,
    detect_hwp2_version, encode_hwp2_legacy, encode_hwp15_kssm, parse_hwp2_legacy,
    parse_hwp2_legacy_detailed,
};
pub use ole_props::{
    CP_CP949, CP_EUC_KR, CP_UTF8, CP_UTF16LE, CP_WIN1252, DocumentSummaryProps,
    FMTID_DOC_SUMMARY_INFORMATION, FMTID_SUMMARY_INFORMATION, FMTID_USER_DEFINED_PROPERTIES,
    OlePropertyValue, OleVector, PropertySetSection, PropertySetStream, decode_cp949,
    decode_lpstr_bytes, encode_cp949, encode_lpstr_bytes, encode_ole_property_set,
    filetime_to_iso8601, format_guid, iso8601_to_filetime, parse_ole_property_set,
};

#[cfg(test)]
mod tests;

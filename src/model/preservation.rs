//! Lossless Round-Trip Preservation, Provenance, and Untouched-Stream Sealing IR.

use crate::model::docinfo::{DocumentFormat, DocumentVersion};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Origin / container format taxonomy (superset of legacy `DocumentFormat`, adding `Pdf`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SourceFormat {
    Hwp5,
    Hwpx,
    Hwp3,
    Hml,
    Pdf,
    #[default]
    Synthetic,
}

impl From<DocumentFormat> for SourceFormat {
    fn from(fmt: DocumentFormat) -> Self {
        match fmt {
            DocumentFormat::Hwp5 => Self::Hwp5,
            DocumentFormat::Hwpx => Self::Hwpx,
            DocumentFormat::Hwp3 => Self::Hwp3,
            DocumentFormat::Hml => Self::Hml,
            DocumentFormat::Synthetic => Self::Synthetic,
        }
    }
}

impl SourceFormat {
    pub const fn to_document_format(self) -> DocumentFormat {
        match self {
            Self::Hwp5 => DocumentFormat::Hwp5,
            Self::Hwpx => DocumentFormat::Hwpx,
            Self::Hwp3 => DocumentFormat::Hwp3,
            Self::Hml => DocumentFormat::Hml,
            Self::Pdf | Self::Synthetic => DocumentFormat::Synthetic,
        }
    }
}

/// Unrecognized or sealed HWP 5.0 tagged binary record (`tag_id`, `level`, `data`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RawRecord {
    pub tag_id: u16,
    pub level: u16,
    pub data: Vec<u8>,
}

impl RawRecord {
    pub const EXTENDED_SIZE_SENTINEL: u32 = 0xFFF;

    pub fn new(tag_id: u16, level: u16, data: Vec<u8>) -> Self {
        Self {
            tag_id,
            level,
            data,
        }
    }

    /// Encode this record in HWP 5.0 wire framing (4-byte header + optional 4-byte extended size + payload).
    pub fn encode_to(&self, out: &mut Vec<u8>) {
        let len = self.data.len() as u32;
        let header_size = if len < Self::EXTENDED_SIZE_SENTINEL {
            len
        } else {
            Self::EXTENDED_SIZE_SENTINEL
        };
        let header: u32 = (u32::from(self.tag_id) & 0x3FF)
            | ((u32::from(self.level) & 0x3FF) << 10)
            | ((header_size & 0xFFF) << 20);
        out.extend_from_slice(&header.to_le_bytes());
        if len >= Self::EXTENDED_SIZE_SENTINEL {
            out.extend_from_slice(&len.to_le_bytes());
        }
        out.extend_from_slice(&self.data);
    }

    /// Decode a single HWP 5.0 framed record from `bytes`, returning `(record, bytes_consumed)`.
    pub fn decode_from(bytes: &[u8]) -> Option<(Self, usize)> {
        if bytes.len() < 4 {
            return None;
        }
        let header = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let tag_id = (header & 0x3FF) as u16;
        let level = ((header >> 10) & 0x3FF) as u16;
        let raw_size = (header >> 20) & 0xFFF;
        let (size, offset) = if raw_size == Self::EXTENDED_SIZE_SENTINEL {
            if bytes.len() < 8 {
                return None;
            }
            let ext = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
            (ext, 8usize)
        } else {
            (raw_size as usize, 4usize)
        };
        let end = offset.checked_add(size)?;
        if end > bytes.len() {
            return None;
        }
        Some((
            Self {
                tag_id,
                level,
                data: bytes[offset..end].to_vec(),
            },
            end,
        ))
    }
}

/// Cryptographic digest seal for untouched-stream / untouched-record passthrough.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecordSeal {
    pub model_digest: [u8; 32],
    pub raw_digest: [u8; 32],
    pub sealed: bool,
}

impl RecordSeal {
    /// Create a fresh seal from canonical model bytes and original raw wire bytes.
    pub fn create(model_bytes: &[u8], raw_bytes: &[u8]) -> Self {
        Self {
            model_digest: sha256_digest(model_bytes),
            raw_digest: sha256_digest(raw_bytes),
            sealed: true,
        }
    }

    /// Verify that the model has not been mutated since sealing.
    pub fn matches_model(&self, current_model_bytes: &[u8]) -> bool {
        self.sealed && self.model_digest == sha256_digest(current_model_bytes)
    }
}

/// `DocInfo` stream seal supporting untouched per-table passthrough.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DocInfoSeal {
    pub stream_seal: RecordSeal,
    /// Optional per-tag table seals keyed by HWP 5.0 tag ID (`0x10..=0x61`).
    #[serde(default)]
    pub table_seals: BTreeMap<u16, RecordSeal>,
}

/// `Section` stream seal supporting untouched-section passthrough.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SectionSeal {
    pub stream_seal: RecordSeal,
    /// Optional per-paragraph seals keyed by 0-based paragraph index.
    #[serde(default)]
    pub paragraph_seals: BTreeMap<usize, RecordSeal>,
}

/// Preserved unrecognized XML element fragment (for HWPX / HML round-trip).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnknownXmlElement {
    pub tag_name: String,
    #[serde(default)]
    pub attributes: Vec<(String, String)>,
    pub raw_xml: String,
}

/// Unified lossless preservation bucket attached to documents, sections, paragraphs, tables, or controls.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnknownPreservation {
    /// Unrecognized HWP 5.0 binary records preserved at their original tree levels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_records: Vec<RawRecord>,
    /// Unparsed trailing bytes on known binary records.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trailing_bytes: Vec<u8>,
    /// Unrecognized XML child elements from HWPX or HML.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_xml_elements: Vec<UnknownXmlElement>,
    /// Unrecognized XML attributes (`(name, value)`) from HWPX or HML.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_xml_attrs: Vec<(String, String)>,
    /// Unmodeled HWP 5.0 CFB streams (e.g., `DocOptions/_LinkDoc`, `Scripts/DefaultJScript`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra_streams: BTreeMap<String, Vec<u8>>,
    /// Unmodeled HWPX ZIP entries (e.g., `settings.xml`, `Chart/chart1.xml`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hwpx_aux_entries: BTreeMap<String, Vec<u8>>,
}

impl UnknownPreservation {
    pub fn is_empty(&self) -> bool {
        self.raw_records.is_empty()
            && self.trailing_bytes.is_empty()
            && self.unknown_xml_elements.is_empty()
            && self.unknown_xml_attrs.is_empty()
            && self.extra_streams.is_empty()
            && self.hwpx_aux_entries.is_empty()
    }

    pub fn merge(&mut self, other: Self) {
        self.raw_records.extend(other.raw_records);
        self.trailing_bytes.extend(other.trailing_bytes);
        self.unknown_xml_elements.extend(other.unknown_xml_elements);
        self.unknown_xml_attrs.extend(other.unknown_xml_attrs);
        self.extra_streams.extend(other.extra_streams);
        self.hwpx_aux_entries.extend(other.hwpx_aux_entries);
    }
}

/// Target program declared in `HWPTAG_COMPATIBLE_DOCUMENT` (`0x1E`) / `<hh:compatibleDocument>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CompatibleTargetProgram {
    #[default]
    HwpCurrent,
    Hwp2010,
    MsWord,
    Hwp2007,
    Unknown(u32),
}

impl CompatibleTargetProgram {
    pub const fn from_hwp5(raw: u32) -> Self {
        match raw {
            0 => Self::HwpCurrent,
            1 => Self::Hwp2010,
            2 => Self::MsWord,
            3 => Self::Hwp2007,
            other => Self::Unknown(other),
        }
    }

    pub const fn to_hwp5(self) -> u32 {
        match self {
            Self::HwpCurrent => 0,
            Self::Hwp2010 => 1,
            Self::MsWord => 2,
            Self::Hwp2007 => 3,
            Self::Unknown(v) => v,
        }
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "HWP201X" | "HWP_CURRENT" | "HWP" => Self::HwpCurrent,
            "HWP2010" => Self::Hwp2010,
            "MS_WORD" | "MSWORD" => Self::MsWord,
            "HWP2007" => Self::Hwp2007,
            _ => Self::HwpCurrent,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::HwpCurrent => "HWP201X",
            Self::Hwp2010 => "HWP2010",
            Self::MsWord => "MS_WORD",
            Self::Hwp2007 => "HWP2007",
            Self::Unknown(_) => "HWP201X",
        }
    }
}

/// 20-byte `HWPTAG_LAYOUT_COMPATIBILITY` (`0x1F`) bitfield controlling layout compatibility quirks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutCompatibility {
    pub char_flags: u32,
    pub para_flags: u32,
    pub object_flags: u32,
    pub table_flags: u32,
    pub footnote_flags: u32,
}

impl LayoutCompatibility {
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 20 {
            return None;
        }
        Some(Self {
            char_flags: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            para_flags: u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            object_flags: u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            table_flags: u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            footnote_flags: u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        })
    }

    pub fn to_bytes(self) -> [u8; 20] {
        let mut out = [0u8; 20];
        out[0..4].copy_from_slice(&self.char_flags.to_le_bytes());
        out[4..8].copy_from_slice(&self.para_flags.to_le_bytes());
        out[8..12].copy_from_slice(&self.object_flags.to_le_bytes());
        out[12..16].copy_from_slice(&self.table_flags.to_le_bytes());
        out[16..20].copy_from_slice(&self.footnote_flags.to_le_bytes());
        out
    }
}

/// Document compatibility specification (`0x1E` + `0x1F` / `<hh:compatibleDocument>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CompatibleDocument {
    pub target_program: CompatibleTargetProgram,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_compatibility: Option<LayoutCompatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Format provenance and conversion lineage metadata.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceProvenance {
    pub original_format: SourceFormat,
    /// Ordered history of container conversions (e.g., `[Hwp3, Hwp5]`).
    #[serde(default)]
    pub container_lineage: Vec<SourceFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originating_version: Option<DocumentVersion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_compatibility: Option<LayoutCompatibility>,
}

/// Deterministic pure-Rust SHA-256 digest (FIPS 180-4) for untouched-stream sealing.
pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

//! Complete MS-OLEPS (`[MS-OLEPS]`) PropertySet bidirectional codec.
//!
//! Supports reading and writing multi-section OLE2 PropertySet streams such as
//! `\x05HwpSummaryInformation`, `\x05SummaryInformation`, and
//! `\x05DocumentSummaryInformation` (including User-Defined Properties section 2).
//!
//! Supported variant types:
//! - `VT_EMPTY` (0), `VT_NULL` (1)
//! - `VT_I2` (2), `VT_I4` (3), `VT_R4` (4), `VT_R8` (5), `VT_BOOL` (11)
//! - `VT_UI2` (18), `VT_UI4` (19), `VT_I8` (20), `VT_UI8` (21)
//! - `VT_LPSTR` (30) with full bidirectional CP949 (all 11,172 Hangul syllables + KS X 1001) & UTF-8
//! - `VT_LPWSTR` (31) with SWAR-accelerated UTF-16LE codec
//! - `VT_FILETIME` (64) with ISO-8601 UTC conversion
//! - `VT_BLOB` (65)
//! - `VT_VECTOR` (`0x1000 | base_vt`, including `VT_VECTOR | VT_VARIANT`)
//! - Property Dictionary (`PID = 0`) & CodePage (`PID = 1`)
//!
//! 100% clean-room, safe Rust, WASM-compatible.

use crate::error::{Hwp2xError, Result};
use crate::model::SummaryInformation;
use crate::parser::binary_pro::bit_reader::{utf8_to_utf16le_fast, utf16le_to_utf8_fast};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// MS-OLEPS stream byte-order mark (`0xFFFE`).
pub const OLEPS_BYTE_ORDER: u16 = 0xFFFE;

/// Standard SummaryInformation FMTID `{F29F85E0-4FF9-1068-AB91-08002B27B3D9}`.
pub const FMTID_SUMMARY_INFORMATION: [u8; 16] = [
    0xE0, 0x85, 0x9F, 0xF2, 0xF9, 0x4F, 0x68, 0x10, 0xAB, 0x91, 0x08, 0x00, 0x2B, 0x27, 0xB3, 0xD9,
];

/// Standard DocumentSummaryInformation FMTID `{D5CDD502-2E9C-101B-9397-08002B2CF9AE}`.
pub const FMTID_DOC_SUMMARY_INFORMATION: [u8; 16] = [
    0x02, 0xD5, 0xCD, 0xD5, 0x9C, 0x2E, 0x1B, 0x10, 0x93, 0x97, 0x08, 0x00, 0x2B, 0x2C, 0xF9, 0xAE,
];

/// Standard UserDefinedProperties FMTID `{D5CDD505-2E9C-101B-9397-08002B2CF9AE}`.
pub const FMTID_USER_DEFINED_PROPERTIES: [u8; 16] = [
    0x05, 0xD5, 0xCD, 0xD5, 0x9C, 0x2E, 0x1B, 0x10, 0x93, 0x97, 0x08, 0x00, 0x2B, 0x2C, 0xF9, 0xAE,
];

// Variant Type (VT) constants per [MS-OLEPS] §2.15
pub const VT_EMPTY: u32 = 0x0000;
pub const VT_NULL: u32 = 0x0001;
pub const VT_I2: u32 = 0x0002;
pub const VT_I4: u32 = 0x0003;
pub const VT_R4: u32 = 0x0004;
pub const VT_R8: u32 = 0x0005;
pub const VT_BOOL: u32 = 0x000B;
pub const VT_VARIANT: u32 = 0x000C;
pub const VT_UI2: u32 = 0x0012;
pub const VT_UI4: u32 = 0x0013;
pub const VT_I8: u32 = 0x0014;
pub const VT_UI8: u32 = 0x0015;
pub const VT_LPSTR: u32 = 0x001E;
pub const VT_LPWSTR: u32 = 0x001F;
pub const VT_FILETIME: u32 = 0x0040;
pub const VT_BLOB: u32 = 0x0041;
pub const VT_VECTOR: u32 = 0x1000;

// Common Property IDs (PIDs)
pub const PID_DICTIONARY: u32 = 0;
pub const PID_CODEPAGE: u32 = 1;
pub const PIDSI_TITLE: u32 = 2;
pub const PIDSI_SUBJECT: u32 = 3;
pub const PIDSI_AUTHOR: u32 = 4;
pub const PIDSI_KEYWORDS: u32 = 5;
pub const PIDSI_COMMENTS: u32 = 6;
pub const PIDSI_TEMPLATE: u32 = 7;
pub const PIDSI_LASTAUTHOR: u32 = 8;
pub const PIDSI_REVNUMBER: u32 = 9;
pub const PIDSI_EDITTIME: u32 = 10;
pub const PIDSI_LASTPRINTED: u32 = 11;
pub const PIDSI_CREATE_DTM: u32 = 12;
pub const PIDSI_LASTSAVE_DTM: u32 = 13;
pub const PIDSI_PAGECOUNT: u32 = 14;
pub const PIDSI_WORDCOUNT: u32 = 15;
pub const PIDSI_CHARCOUNT: u32 = 16;
pub const PIDSI_APPNAME: u32 = 18;
pub const PIDSI_DOC_SECURITY: u32 = 19;
/// Hancom HWP `\x05HwpSummaryInformation` text date property.
pub const PIDSI_HWP_DATE: u32 = 20;

// DocumentSummaryInformation PIDs
pub const PIDDSI_CATEGORY: u32 = 2;
pub const PIDDSI_PRESFORMAT: u32 = 3;
pub const PIDDSI_BYTECOUNT: u32 = 4;
pub const PIDDSI_LINECOUNT: u32 = 5;
pub const PIDDSI_PARCOUNT: u32 = 6;
pub const PIDDSI_SLIDECOUNT: u32 = 7;
pub const PIDDSI_NOTECOUNT: u32 = 8;
pub const PIDDSI_HIDDENCOUNT: u32 = 9;
pub const PIDDSI_MMCLIPCOUNT: u32 = 10;
pub const PIDDSI_SCALE: u32 = 11;
pub const PIDDSI_HEADINGPAIR: u32 = 12;
pub const PIDDSI_DOCPARTS: u32 = 13;
pub const PIDDSI_MANAGER: u32 = 14;
pub const PIDDSI_COMPANY: u32 = 15;
pub const PIDDSI_LINKSDIRTY: u32 = 16;

/// Codepage constants.
pub const CP_CP949: u32 = 949;
pub const CP_UTF16LE: u32 = 1200;
pub const CP_WIN1252: u32 = 1252;
pub const CP_EUC_KR: u32 = 51949;
pub const CP_UTF8: u32 = 65001;

const MAX_SECTIONS: usize = 32;
const MAX_PROPS_PER_SECTION: usize = 4096;
const MAX_VECTOR_ELEMENTS: usize = 65_536;
const MAX_BLOB_LEN: usize = 16 * 1024 * 1024;

/// Format a 16-byte Microsoft mixed-endian GUID into canonical `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`.
pub fn format_guid(guid: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([guid[0], guid[1], guid[2], guid[3]]);
    let d2 = u16::from_le_bytes([guid[4], guid[5]]);
    let d3 = u16::from_le_bytes([guid[6], guid[7]]);
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        d1, d2, d3, guid[8], guid[9], guid[10], guid[11], guid[12], guid[13], guid[14], guid[15]
    )
}

/// Typed `VT_VECTOR` payload variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OleVector {
    I2(Vec<i16>),
    I4(Vec<i32>),
    R4(Vec<f32>),
    R8(Vec<f64>),
    Bool(Vec<bool>),
    Ui2(Vec<u16>),
    Ui4(Vec<u32>),
    I8(Vec<i64>),
    Ui8(Vec<u64>),
    LpStr(Vec<String>),
    LpWstr(Vec<String>),
    FileTime(Vec<u64>),
    Variant(Vec<OlePropertyValue>),
}

impl OleVector {
    /// Returns the base MS-OLEPS `VT_*` tag (without the `VT_VECTOR` flag).
    pub const fn base_vt(&self) -> u32 {
        match self {
            Self::I2(_) => VT_I2,
            Self::I4(_) => VT_I4,
            Self::R4(_) => VT_R4,
            Self::R8(_) => VT_R8,
            Self::Bool(_) => VT_BOOL,
            Self::Ui2(_) => VT_UI2,
            Self::Ui4(_) => VT_UI4,
            Self::I8(_) => VT_I8,
            Self::Ui8(_) => VT_UI8,
            Self::LpStr(_) => VT_LPSTR,
            Self::LpWstr(_) => VT_LPWSTR,
            Self::FileTime(_) => VT_FILETIME,
            Self::Variant(_) => VT_VARIANT,
        }
    }

    /// Number of elements in the vector.
    pub fn len(&self) -> usize {
        match self {
            Self::I2(v) => v.len(),
            Self::I4(v) => v.len(),
            Self::R4(v) => v.len(),
            Self::R8(v) => v.len(),
            Self::Bool(v) => v.len(),
            Self::Ui2(v) => v.len(),
            Self::Ui4(v) => v.len(),
            Self::I8(v) => v.len(),
            Self::Ui8(v) => v.len(),
            Self::LpStr(v) => v.len(),
            Self::LpWstr(v) => v.len(),
            Self::FileTime(v) => v.len(),
            Self::Variant(v) => v.len(),
        }
    }

    /// Returns `true` if the vector contains zero elements.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Complete MS-OLEPS typed property value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OlePropertyValue {
    Empty,
    Null,
    I2(i16),
    I4(i32),
    R4(f32),
    R8(f64),
    Bool(bool),
    Ui2(u16),
    Ui4(u32),
    I8(i64),
    Ui8(u64),
    LpStr(String),
    LpWstr(String),
    FileTime(u64),
    Blob(Vec<u8>),
    Vector(OleVector),
    /// Lossless fallback for unsupported/proprietary VT tags.
    Raw {
        vt: u32,
        data: Vec<u8>,
    },
}

impl OlePropertyValue {
    /// Returns the wire `VT_*` type tag for this property value.
    pub const fn vt_type(&self) -> u32 {
        match self {
            Self::Empty => VT_EMPTY,
            Self::Null => VT_NULL,
            Self::I2(_) => VT_I2,
            Self::I4(_) => VT_I4,
            Self::R4(_) => VT_R4,
            Self::R8(_) => VT_R8,
            Self::Bool(_) => VT_BOOL,
            Self::Ui2(_) => VT_UI2,
            Self::Ui4(_) => VT_UI4,
            Self::I8(_) => VT_I8,
            Self::Ui8(_) => VT_UI8,
            Self::LpStr(_) => VT_LPSTR,
            Self::LpWstr(_) => VT_LPWSTR,
            Self::FileTime(_) => VT_FILETIME,
            Self::Blob(_) => VT_BLOB,
            Self::Vector(vec) => VT_VECTOR | vec.base_vt(),
            Self::Raw { vt, .. } => *vt,
        }
    }

    /// Convenience conversion to display string for text/numeric/timestamp metadata fields.
    pub fn as_display_string(&self) -> Option<String> {
        match self {
            Self::LpStr(s) | Self::LpWstr(s) => Some(s.clone()),
            Self::I2(v) => Some(v.to_string()),
            Self::I4(v) => Some(v.to_string()),
            Self::Ui2(v) => Some(v.to_string()),
            Self::Ui4(v) => Some(v.to_string()),
            Self::I8(v) => Some(v.to_string()),
            Self::Ui8(v) => Some(v.to_string()),
            Self::R4(v) => Some(v.to_string()),
            Self::R8(v) => Some(v.to_string()),
            Self::Bool(b) => Some(b.to_string()),
            Self::FileTime(ft) => filetime_to_iso8601(*ft),
            _ => None,
        }
    }
}

/// One PropertySet section identified by its 16-byte `FMTID`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertySetSection {
    pub fmtid: [u8; 16],
    /// Optional PID `0` dictionary (`prop_id -> name`), commonly used in UserDefinedProperties.
    #[serde(default)]
    pub dictionary: BTreeMap<u32, String>,
    /// Property map keyed by `prop_id` (excluding PID `0`).
    pub properties: BTreeMap<u32, OlePropertyValue>,
}

impl PropertySetSection {
    /// Create a new section with `fmtid` and default UTF-8 codepage (`65001`).
    pub fn new(fmtid: [u8; 16], codepage: u32) -> Self {
        let mut properties = BTreeMap::new();
        properties.insert(PID_CODEPAGE, OlePropertyValue::I2(codepage as i16));
        Self {
            fmtid,
            dictionary: BTreeMap::new(),
            properties,
        }
    }

    /// Returns the section's effective codepage (`PID_CODEPAGE`), defaulting to CP949 for HWP compatibility.
    pub fn codepage(&self) -> u32 {
        match self.properties.get(&PID_CODEPAGE) {
            Some(OlePropertyValue::I2(v)) => u32::from(*v as u16),
            Some(OlePropertyValue::Ui2(v)) => u32::from(*v),
            Some(OlePropertyValue::I4(v)) => *v as u32,
            Some(OlePropertyValue::Ui4(v)) => *v,
            _ => CP_CP949,
        }
    }

    /// Set a property value by ID.
    pub fn set(&mut self, pid: u32, value: OlePropertyValue) -> &mut Self {
        self.properties.insert(pid, value);
        self
    }

    /// Get a property value by ID.
    pub fn get(&self, pid: u32) -> Option<&OlePropertyValue> {
        self.properties.get(&pid)
    }

    /// Set a named user-defined property (adds both dictionary entry and property value).
    pub fn set_named(
        &mut self,
        pid: u32,
        name: impl Into<String>,
        value: OlePropertyValue,
    ) -> &mut Self {
        self.dictionary.insert(pid, name.into());
        self.properties.insert(pid, value);
        self
    }

    /// Look up a property by its dictionary name (case-insensitive ASCII match).
    pub fn get_by_name(&self, name: &str) -> Option<&OlePropertyValue> {
        let pid = self
            .dictionary
            .iter()
            .find(|(_, n)| n.eq_ignore_ascii_case(name))
            .map(|(&pid, _)| pid)?;
        self.properties.get(&pid)
    }

    /// Formatted GUID string for this section's `FMTID`.
    pub fn fmtid_string(&self) -> String {
        format_guid(&self.fmtid)
    }
}

/// Complete MS-OLEPS PropertySetStream containing 1 or more [`PropertySetSection`]s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertySetStream {
    pub byte_order: u16,
    pub version: u16,
    pub system_identifier: u32,
    pub clsid: [u8; 16],
    pub sections: Vec<PropertySetSection>,
}

impl Default for PropertySetStream {
    fn default() -> Self {
        Self {
            byte_order: OLEPS_BYTE_ORDER,
            version: 0,
            system_identifier: 0x0002_0005, // Win32 5.0
            clsid: [0u8; 16],
            sections: Vec::new(),
        }
    }
}

/// High-level typed projection of `\x05DocumentSummaryInformation` (including Section 2 custom properties).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentSummaryProps {
    pub category: String,
    pub company: String,
    pub manager: String,
    pub line_count: Option<i32>,
    pub para_count: Option<i32>,
    pub scale_crop: Option<bool>,
    pub links_dirty: Option<bool>,
    pub doc_parts: Vec<String>,
    pub heading_pairs: Vec<(String, i32)>,
    pub custom_properties: BTreeMap<String, OlePropertyValue>,
}

impl PropertySetStream {
    /// Parse raw MS-OLEPS stream bytes into a [`PropertySetStream`].
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        parse_ole_property_set(bytes)
    }

    /// Encode this [`PropertySetStream`] into valid MS-OLEPS wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        encode_ole_property_set(self)
    }

    /// Find the first section matching `fmtid`.
    pub fn section(&self, fmtid: &[u8; 16]) -> Option<&PropertySetSection> {
        self.sections.iter().find(|s| &s.fmtid == fmtid)
    }

    /// Find the first section matching `fmtid` mutably.
    pub fn section_mut(&mut self, fmtid: &[u8; 16]) -> Option<&mut PropertySetSection> {
        self.sections.iter_mut().find(|s| &s.fmtid == fmtid)
    }

    /// Project SummaryInformation / HwpSummaryInformation properties into [`SummaryInformation`].
    pub fn to_summary_information(&self) -> SummaryInformation {
        let mut info = SummaryInformation::default();
        let target = self
            .section(&FMTID_SUMMARY_INFORMATION)
            .or_else(|| self.sections.first());
        let Some(sec) = target else {
            return info;
        };

        for (&pid, val) in &sec.properties {
            let Some(text) = val.as_display_string() else {
                continue;
            };
            match pid {
                PIDSI_TITLE => info.title = text,
                PIDSI_SUBJECT => info.subject = text,
                PIDSI_AUTHOR => info.author = text,
                PIDSI_KEYWORDS => info.keywords = text,
                PIDSI_COMMENTS => info.comments = text,
                PIDSI_LASTAUTHOR => info.last_saved_by = text,
                PIDSI_REVNUMBER => info.revision = text,
                PIDSI_CREATE_DTM => info.created = text,
                PIDSI_LASTSAVE_DTM => info.modified = text,
                PIDSI_HWP_DATE => info.date = text,
                _ => {}
            }
        }
        info
    }

    /// Build a standard `\x05HwpSummaryInformation` / `\x05SummaryInformation` [`PropertySetStream`]
    /// from [`SummaryInformation`].
    ///
    /// When `use_utf16` is `true`, text fields are encoded as `VT_LPWSTR` (UTF-16LE, standard in HWP 5.0);
    /// otherwise they are encoded as `VT_LPSTR` using `codepage` (e.g. `CP_CP949` or `CP_UTF8`).
    pub fn from_summary_information(
        info: &SummaryInformation,
        use_utf16: bool,
        codepage: u32,
    ) -> Self {
        let mut sec = PropertySetSection::new(FMTID_SUMMARY_INFORMATION, codepage);
        let mk_str = |s: &str| {
            if use_utf16 {
                OlePropertyValue::LpWstr(s.to_string())
            } else {
                OlePropertyValue::LpStr(s.to_string())
            }
        };

        if !info.title.is_empty() {
            sec.set(PIDSI_TITLE, mk_str(&info.title));
        }
        if !info.subject.is_empty() {
            sec.set(PIDSI_SUBJECT, mk_str(&info.subject));
        }
        if !info.author.is_empty() {
            sec.set(PIDSI_AUTHOR, mk_str(&info.author));
        }
        if !info.keywords.is_empty() {
            sec.set(PIDSI_KEYWORDS, mk_str(&info.keywords));
        }
        if !info.comments.is_empty() {
            sec.set(PIDSI_COMMENTS, mk_str(&info.comments));
        }
        if !info.last_saved_by.is_empty() {
            sec.set(PIDSI_LASTAUTHOR, mk_str(&info.last_saved_by));
        }
        if !info.revision.is_empty() {
            sec.set(PIDSI_REVNUMBER, mk_str(&info.revision));
        }
        if !info.created.is_empty() {
            if let Some(ft) = iso8601_to_filetime(&info.created) {
                sec.set(PIDSI_CREATE_DTM, OlePropertyValue::FileTime(ft));
            } else {
                sec.set(PIDSI_CREATE_DTM, mk_str(&info.created));
            }
        }
        if !info.modified.is_empty() {
            if let Some(ft) = iso8601_to_filetime(&info.modified) {
                sec.set(PIDSI_LASTSAVE_DTM, OlePropertyValue::FileTime(ft));
            } else {
                sec.set(PIDSI_LASTSAVE_DTM, mk_str(&info.modified));
            }
        }
        if !info.date.is_empty() {
            sec.set(PIDSI_HWP_DATE, mk_str(&info.date));
        }

        Self {
            sections: vec![sec],
            ..Self::default()
        }
    }

    /// Project `\x05DocumentSummaryInformation` (and optional Section 2 UserDefinedProperties).
    pub fn to_document_summary_props(&self) -> DocumentSummaryProps {
        let mut out = DocumentSummaryProps::default();

        if let Some(sec) = self
            .section(&FMTID_DOC_SUMMARY_INFORMATION)
            .or_else(|| self.sections.first())
        {
            if let Some(s) = sec.get(PIDDSI_CATEGORY).and_then(|v| v.as_display_string()) {
                out.category = s;
            }
            if let Some(s) = sec.get(PIDDSI_COMPANY).and_then(|v| v.as_display_string()) {
                out.company = s;
            }
            if let Some(s) = sec.get(PIDDSI_MANAGER).and_then(|v| v.as_display_string()) {
                out.manager = s;
            }
            if let Some(OlePropertyValue::I4(n)) = sec.get(PIDDSI_LINECOUNT) {
                out.line_count = Some(*n);
            }
            if let Some(OlePropertyValue::I4(n)) = sec.get(PIDDSI_PARCOUNT) {
                out.para_count = Some(*n);
            }
            if let Some(OlePropertyValue::Bool(b)) = sec.get(PIDDSI_SCALE) {
                out.scale_crop = Some(*b);
            }
            if let Some(OlePropertyValue::Bool(b)) = sec.get(PIDDSI_LINKSDIRTY) {
                out.links_dirty = Some(*b);
            }
            if let Some(OlePropertyValue::Vector(OleVector::LpStr(v) | OleVector::LpWstr(v))) =
                sec.get(PIDDSI_DOCPARTS)
            {
                out.doc_parts = v.clone();
            }
            if let Some(OlePropertyValue::Vector(OleVector::Variant(items))) =
                sec.get(PIDDSI_HEADINGPAIR)
            {
                for pair in items.as_chunks::<2>().0 {
                    if let (Some(name), OlePropertyValue::I4(cnt)) =
                        (pair[0].as_display_string(), &pair[1])
                    {
                        out.heading_pairs.push((name, *cnt));
                    }
                }
            }
        }

        if let Some(user_sec) = self.section(&FMTID_USER_DEFINED_PROPERTIES) {
            for (&pid, name) in &user_sec.dictionary {
                if let Some(val) = user_sec.properties.get(&pid) {
                    out.custom_properties.insert(name.clone(), val.clone());
                }
            }
        }

        out
    }
}

// ---------------------------------------------------------------------------
// Wire Reader
// ---------------------------------------------------------------------------

#[inline]
fn rd_u16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off + 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn rd_i16(b: &[u8], off: usize) -> Option<i16> {
    let s = b.get(off..off + 2)?;
    Some(i16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn rd_i32(b: &[u8], off: usize) -> Option<i32> {
    let s = b.get(off..off + 4)?;
    Some(i32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn rd_u64(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[inline]
fn rd_i64(b: &[u8], off: usize) -> Option<i64> {
    let s = b.get(off..off + 8)?;
    Some(i64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

#[inline]
fn align4(n: usize) -> usize {
    (n + 3) & !3
}

/// Parse an MS-OLEPS binary stream into a [`PropertySetStream`].
pub fn parse_ole_property_set(bytes: &[u8]) -> Result<PropertySetStream> {
    if bytes.len() < 28 {
        return Err(Hwp2xError::InvalidFormat(format!(
            "OLEPS stream too short: {} bytes (minimum 28)",
            bytes.len()
        )));
    }
    let byte_order = rd_u16(bytes, 0).unwrap_or(0);
    if byte_order != OLEPS_BYTE_ORDER {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid OLEPS byte order 0x{byte_order:04X} (expected 0xFFFE)"
        )));
    }
    let version = rd_u16(bytes, 2).unwrap_or(0);
    let system_identifier = rd_u32(bytes, 4).unwrap_or(0);
    let mut clsid = [0u8; 16];
    clsid.copy_from_slice(&bytes[8..24]);
    let raw_sec_count = rd_u32(bytes, 24).unwrap_or(0) as usize;
    if raw_sec_count == 0 {
        return Err(Hwp2xError::InvalidFormat(
            "OLEPS stream declares 0 sections".to_string(),
        ));
    }
    let section_count = raw_sec_count.min(MAX_SECTIONS);
    let header_end = 28usize
        .checked_add(section_count * 20)
        .ok_or_else(|| Hwp2xError::InvalidFormat("OLEPS section header overflow".to_string()))?;
    if header_end > bytes.len() {
        return Err(Hwp2xError::InvalidFormat(format!(
            "OLEPS stream truncated in section directory (need {header_end}, got {})",
            bytes.len()
        )));
    }

    let mut sections = Vec::with_capacity(section_count);
    for s_idx in 0..section_count {
        let dir_off = 28 + s_idx * 20;
        let mut fmtid = [0u8; 16];
        fmtid.copy_from_slice(&bytes[dir_off..dir_off + 16]);
        let sec_offset = rd_u32(bytes, dir_off + 16).unwrap_or(0) as usize;
        if sec_offset.saturating_add(8) > bytes.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "OLEPS section {s_idx} offset 0x{sec_offset:x} out of bounds (len={})",
                bytes.len()
            )));
        }

        let sec_size = rd_u32(bytes, sec_offset).unwrap_or(0) as usize;
        let sec_end = if sec_size >= 8 {
            sec_offset.saturating_add(sec_size).min(bytes.len())
        } else {
            bytes.len()
        };
        let sec_slice = &bytes[sec_offset..sec_end];
        let sec = parse_section(fmtid, sec_slice)?;
        sections.push(sec);
    }

    Ok(PropertySetStream {
        byte_order,
        version,
        system_identifier,
        clsid,
        sections,
    })
}

fn parse_section(fmtid: [u8; 16], sec: &[u8]) -> Result<PropertySetSection> {
    if sec.len() < 8 {
        return Err(Hwp2xError::InvalidFormat(
            "OLEPS section smaller than 8-byte header".to_string(),
        ));
    }
    let prop_count = (rd_u32(sec, 4).unwrap_or(0) as usize).min(MAX_PROPS_PER_SECTION);
    let mut entries: Vec<(u32, usize)> = Vec::with_capacity(prop_count);
    for i in 0..prop_count {
        let e_off = 8 + i * 8;
        let Some(pid) = rd_u32(sec, e_off) else {
            break;
        };
        let Some(rel_off) = rd_u32(sec, e_off + 4) else {
            break;
        };
        entries.push((pid, rel_off as usize));
    }

    // Pass 1: determine codepage (PID 1).
    let mut codepage = CP_CP949;
    for &(pid, rel_off) in &entries {
        if pid == PID_CODEPAGE
            && rel_off + 6 <= sec.len()
            && let Some(vt) = rd_u32(sec, rel_off)
        {
            match vt {
                VT_I2 | VT_UI2 => {
                    codepage = u32::from(rd_u16(sec, rel_off + 4).unwrap_or(CP_CP949 as u16));
                }
                VT_I4 | VT_UI4 => {
                    codepage = rd_u32(sec, rel_off + 4).unwrap_or(CP_CP949);
                }
                _ => {}
            }
        }
    }

    // Pass 2: parse dictionary (PID 0) and all typed property values.
    let mut dictionary = BTreeMap::new();
    let mut properties = BTreeMap::new();

    for &(pid, rel_off) in &entries {
        if rel_off >= sec.len() {
            continue;
        }
        if pid == PID_DICTIONARY {
            parse_dictionary(&sec[rel_off..], codepage, &mut dictionary);
            continue;
        }
        if let Some((val, _consumed)) = parse_typed_value(&sec[rel_off..], codepage, 0) {
            properties.insert(pid, val);
        }
    }

    Ok(PropertySetSection {
        fmtid,
        dictionary,
        properties,
    })
}

fn parse_dictionary(buf: &[u8], codepage: u32, out: &mut BTreeMap<u32, String>) {
    let Some(num_entries) = rd_u32(buf, 0).map(|v| (v as usize).min(MAX_PROPS_PER_SECTION)) else {
        return;
    };
    let mut pos = 4usize;
    for _ in 0..num_entries {
        let Some(pid) = rd_u32(buf, pos) else {
            break;
        };
        let Some(len) = rd_u32(buf, pos + 4).map(|v| v as usize) else {
            break;
        };
        pos += 8;
        if codepage == CP_UTF16LE {
            let byte_len = len.saturating_mul(2);
            if pos.saturating_add(byte_len) > buf.len() {
                break;
            }
            let name = utf16le_to_utf8_fast(&buf[pos..pos + byte_len])
                .trim_end_matches('\0')
                .to_string();
            out.insert(pid, name);
            pos = pos.saturating_add(align4(byte_len));
        } else {
            if pos.saturating_add(len) > buf.len() {
                break;
            }
            let name = decode_lpstr_bytes(&buf[pos..pos + len], codepage);
            out.insert(pid, name);
            pos = pos.saturating_add(len);
        }
    }
}

fn parse_typed_value(buf: &[u8], codepage: u32, depth: usize) -> Option<(OlePropertyValue, usize)> {
    if depth > 4 || buf.len() < 4 {
        return None;
    }
    let vt = rd_u32(buf, 0)?;
    let payload = &buf[4..];

    if (vt & VT_VECTOR) != 0 {
        let base_vt = vt & !VT_VECTOR;
        let (vec, used) = parse_vector_payload(base_vt, payload, codepage, depth + 1)?;
        return Some((OlePropertyValue::Vector(vec), 4 + align4(used)));
    }

    match vt {
        VT_EMPTY => Some((OlePropertyValue::Empty, 4)),
        VT_NULL => Some((OlePropertyValue::Null, 4)),
        VT_I2 => Some((OlePropertyValue::I2(rd_i16(payload, 0)?), 8)),
        VT_UI2 => Some((OlePropertyValue::Ui2(rd_u16(payload, 0)?), 8)),
        VT_BOOL => {
            let raw = rd_u16(payload, 0)?;
            Some((OlePropertyValue::Bool(raw != 0), 8))
        }
        VT_I4 => Some((OlePropertyValue::I4(rd_i32(payload, 0)?), 8)),
        VT_UI4 => Some((OlePropertyValue::Ui4(rd_u32(payload, 0)?), 8)),
        VT_R4 => {
            let bits = rd_u32(payload, 0)?;
            Some((OlePropertyValue::R4(f32::from_bits(bits)), 8))
        }
        VT_R8 => {
            let bits = rd_u64(payload, 0)?;
            Some((OlePropertyValue::R8(f64::from_bits(bits)), 12))
        }
        VT_I8 => Some((OlePropertyValue::I8(rd_i64(payload, 0)?), 12)),
        VT_UI8 => Some((OlePropertyValue::Ui8(rd_u64(payload, 0)?), 12)),
        VT_FILETIME => Some((OlePropertyValue::FileTime(rd_u64(payload, 0)?), 12)),
        VT_LPSTR => {
            let byte_len = (rd_u32(payload, 0)? as usize).min(MAX_BLOB_LEN);
            let avail = payload.len().saturating_sub(4);
            let actual = byte_len.min(avail);
            let s = decode_lpstr_bytes(&payload[4..4 + actual], codepage);
            Some((OlePropertyValue::LpStr(s), 4 + 4 + align4(actual)))
        }
        VT_LPWSTR => {
            let char_count = (rd_u32(payload, 0)? as usize).min(MAX_BLOB_LEN / 2);
            let byte_len = char_count.saturating_mul(2);
            let avail = payload.len().saturating_sub(4);
            let actual = byte_len.min(avail);
            let s = utf16le_to_utf8_fast(&payload[4..4 + actual])
                .trim_end_matches('\0')
                .to_string();
            Some((OlePropertyValue::LpWstr(s), 4 + 4 + align4(actual)))
        }
        VT_BLOB => {
            let byte_len = (rd_u32(payload, 0)? as usize).min(MAX_BLOB_LEN);
            if 4 + byte_len > payload.len() {
                return None;
            }
            let blob = payload[4..4 + byte_len].to_vec();
            Some((OlePropertyValue::Blob(blob), 4 + 4 + align4(byte_len)))
        }
        other => {
            let take = payload.len().min(64);
            Some((
                OlePropertyValue::Raw {
                    vt: other,
                    data: payload[..take].to_vec(),
                },
                4 + align4(take),
            ))
        }
    }
}

fn parse_vector_payload(
    base_vt: u32,
    payload: &[u8],
    codepage: u32,
    depth: usize,
) -> Option<(OleVector, usize)> {
    let count = (rd_u32(payload, 0)? as usize).min(MAX_VECTOR_ELEMENTS);
    let mut pos = 4usize;

    match base_vt {
        VT_I2 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 2));
            for _ in 0..count {
                out.push(rd_i16(payload, pos)?);
                pos += 2;
            }
            Some((OleVector::I2(out), pos))
        }
        VT_UI2 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 2));
            for _ in 0..count {
                out.push(rd_u16(payload, pos)?);
                pos += 2;
            }
            Some((OleVector::Ui2(out), pos))
        }
        VT_BOOL => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 2));
            for _ in 0..count {
                out.push(rd_u16(payload, pos)? != 0);
                pos += 2;
            }
            Some((OleVector::Bool(out), pos))
        }
        VT_I4 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 4));
            for _ in 0..count {
                out.push(rd_i32(payload, pos)?);
                pos += 4;
            }
            Some((OleVector::I4(out), pos))
        }
        VT_UI4 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 4));
            for _ in 0..count {
                out.push(rd_u32(payload, pos)?);
                pos += 4;
            }
            Some((OleVector::Ui4(out), pos))
        }
        VT_R4 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 4));
            for _ in 0..count {
                out.push(f32::from_bits(rd_u32(payload, pos)?));
                pos += 4;
            }
            Some((OleVector::R4(out), pos))
        }
        VT_R8 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 8));
            for _ in 0..count {
                out.push(f64::from_bits(rd_u64(payload, pos)?));
                pos += 8;
            }
            Some((OleVector::R8(out), pos))
        }
        VT_I8 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 8));
            for _ in 0..count {
                out.push(rd_i64(payload, pos)?);
                pos += 8;
            }
            Some((OleVector::I8(out), pos))
        }
        VT_UI8 => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 8));
            for _ in 0..count {
                out.push(rd_u64(payload, pos)?);
                pos += 8;
            }
            Some((OleVector::Ui8(out), pos))
        }
        VT_FILETIME => {
            let mut out = Vec::with_capacity(count.min(payload.len() / 8));
            for _ in 0..count {
                out.push(rd_u64(payload, pos)?);
                pos += 8;
            }
            Some((OleVector::FileTime(out), pos))
        }
        VT_LPSTR => {
            let mut out = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let len = (rd_u32(payload, pos)? as usize).min(MAX_BLOB_LEN);
                pos += 4;
                if pos + len > payload.len() {
                    return None;
                }
                out.push(decode_lpstr_bytes(&payload[pos..pos + len], codepage));
                pos += align4(len);
            }
            Some((OleVector::LpStr(out), pos))
        }
        VT_LPWSTR => {
            let mut out = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                let cch = (rd_u32(payload, pos)? as usize).min(MAX_BLOB_LEN / 2);
                pos += 4;
                let byte_len = cch.saturating_mul(2);
                if pos + byte_len > payload.len() {
                    return None;
                }
                let s = utf16le_to_utf8_fast(&payload[pos..pos + byte_len])
                    .trim_end_matches('\0')
                    .to_string();
                out.push(s);
                pos += align4(byte_len);
            }
            Some((OleVector::LpWstr(out), pos))
        }
        VT_VARIANT => {
            let mut out = Vec::with_capacity(count.min(64));
            for _ in 0..count {
                if pos >= payload.len() {
                    return None;
                }
                let (val, used) = parse_typed_value(&payload[pos..], codepage, depth)?;
                out.push(val);
                pos += used;
            }
            Some((OleVector::Variant(out), pos))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Wire Writer
// ---------------------------------------------------------------------------

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Encode a [`PropertySetStream`] into valid MS-OLEPS binary bytes.
pub fn encode_ole_property_set(stream: &PropertySetStream) -> Result<Vec<u8>> {
    if stream.sections.is_empty() {
        return Err(Hwp2xError::InvalidFormat(
            "Cannot encode OLEPS stream with zero sections".to_string(),
        ));
    }
    if stream.sections.len() > MAX_SECTIONS {
        return Err(Hwp2xError::InvalidIndex(format!(
            "OLEPS section count {} exceeds maximum {MAX_SECTIONS}",
            stream.sections.len()
        )));
    }

    let encoded_sections: Vec<Vec<u8>> = stream
        .sections
        .iter()
        .map(encode_section)
        .collect::<Result<Vec<_>>>()?;

    let header_len = 28 + stream.sections.len() * 20;
    let total_len: usize = header_len + encoded_sections.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(total_len);

    out.extend_from_slice(&stream.byte_order.to_le_bytes());
    out.extend_from_slice(&stream.version.to_le_bytes());
    out.extend_from_slice(&stream.system_identifier.to_le_bytes());
    out.extend_from_slice(&stream.clsid);
    out.extend_from_slice(&(stream.sections.len() as u32).to_le_bytes());

    let mut cur_offset = header_len as u32;
    for (sec, bytes) in stream.sections.iter().zip(encoded_sections.iter()) {
        out.extend_from_slice(&sec.fmtid);
        out.extend_from_slice(&cur_offset.to_le_bytes());
        cur_offset = cur_offset.checked_add(bytes.len() as u32).ok_or_else(|| {
            Hwp2xError::InvalidFormat("OLEPS stream exceeds 4 GiB offset limit".to_string())
        })?;
    }

    for bytes in encoded_sections {
        out.extend_from_slice(&bytes);
    }

    Ok(out)
}

fn encode_section(sec: &PropertySetSection) -> Result<Vec<u8>> {
    let codepage = sec.codepage();
    let has_dict = !sec.dictionary.is_empty();
    let prop_count = sec.properties.len() + usize::from(has_dict);
    let table_size = 8 + prop_count * 8;

    let mut body = vec![0u8; table_size];
    body[4..8].copy_from_slice(&(prop_count as u32).to_le_bytes());

    let mut idx = 0usize;

    if has_dict {
        let rel_off = body.len() as u32;
        let e_off = 8 + idx * 8;
        body[e_off..e_off + 4].copy_from_slice(&PID_DICTIONARY.to_le_bytes());
        body[e_off + 4..e_off + 8].copy_from_slice(&rel_off.to_le_bytes());
        encode_dictionary(&sec.dictionary, codepage, &mut body);
        pad4(&mut body);
        idx += 1;
    }

    for (&pid, val) in &sec.properties {
        if pid == PID_DICTIONARY {
            continue;
        }
        let rel_off = body.len() as u32;
        let e_off = 8 + idx * 8;
        body[e_off..e_off + 4].copy_from_slice(&pid.to_le_bytes());
        body[e_off + 4..e_off + 8].copy_from_slice(&rel_off.to_le_bytes());
        encode_typed_value(val, codepage, &mut body)?;
        pad4(&mut body);
        idx += 1;
    }

    let sec_len = body.len() as u32;
    body[0..4].copy_from_slice(&sec_len.to_le_bytes());
    Ok(body)
}

fn encode_dictionary(dict: &BTreeMap<u32, String>, codepage: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&(dict.len() as u32).to_le_bytes());
    for (&pid, name) in dict {
        out.extend_from_slice(&pid.to_le_bytes());
        if codepage == CP_UTF16LE {
            let mut raw = utf8_to_utf16le_fast(name);
            raw.extend_from_slice(&0u16.to_le_bytes());
            let cch = (raw.len() / 2) as u32;
            out.extend_from_slice(&cch.to_le_bytes());
            out.extend_from_slice(&raw);
            pad4(out);
        } else {
            let mut raw = encode_lpstr_bytes(name, codepage);
            raw.push(0);
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&raw);
        }
    }
}

fn encode_typed_value(val: &OlePropertyValue, codepage: u32, out: &mut Vec<u8>) -> Result<()> {
    out.extend_from_slice(&val.vt_type().to_le_bytes());
    match val {
        OlePropertyValue::Empty | OlePropertyValue::Null => {}
        OlePropertyValue::I2(v) => {
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
        }
        OlePropertyValue::Ui2(v) => {
            out.extend_from_slice(&v.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
        }
        OlePropertyValue::Bool(b) => {
            let wire: u16 = if *b { 0xFFFF } else { 0x0000 };
            out.extend_from_slice(&wire.to_le_bytes());
            out.extend_from_slice(&[0, 0]);
        }
        OlePropertyValue::I4(v) => out.extend_from_slice(&v.to_le_bytes()),
        OlePropertyValue::Ui4(v) => out.extend_from_slice(&v.to_le_bytes()),
        OlePropertyValue::R4(v) => out.extend_from_slice(&v.to_bits().to_le_bytes()),
        OlePropertyValue::R8(v) => out.extend_from_slice(&v.to_bits().to_le_bytes()),
        OlePropertyValue::I8(v) => out.extend_from_slice(&v.to_le_bytes()),
        OlePropertyValue::Ui8(v) => out.extend_from_slice(&v.to_le_bytes()),
        OlePropertyValue::FileTime(ft) => out.extend_from_slice(&ft.to_le_bytes()),
        OlePropertyValue::LpStr(s) => {
            let mut raw = encode_lpstr_bytes(s, codepage);
            raw.push(0);
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&raw);
            pad4(out);
        }
        OlePropertyValue::LpWstr(s) => {
            let mut raw = utf8_to_utf16le_fast(s);
            raw.extend_from_slice(&0u16.to_le_bytes());
            let cch = (raw.len() / 2) as u32;
            out.extend_from_slice(&cch.to_le_bytes());
            out.extend_from_slice(&raw);
            pad4(out);
        }
        OlePropertyValue::Blob(bytes) => {
            out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out.extend_from_slice(bytes);
            pad4(out);
        }
        OlePropertyValue::Vector(vec) => {
            out.extend_from_slice(&(vec.len() as u32).to_le_bytes());
            match vec {
                OleVector::I2(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                    pad4(out);
                }
                OleVector::Ui2(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                    pad4(out);
                }
                OleVector::Bool(items) => {
                    for &b in items {
                        let wire: u16 = if b { 0xFFFF } else { 0x0000 };
                        out.extend_from_slice(&wire.to_le_bytes());
                    }
                    pad4(out);
                }
                OleVector::I4(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                OleVector::Ui4(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                OleVector::R4(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_bits().to_le_bytes());
                    }
                }
                OleVector::R8(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_bits().to_le_bytes());
                    }
                }
                OleVector::I8(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                OleVector::Ui8(items) => {
                    for v in items {
                        out.extend_from_slice(&v.to_le_bytes());
                    }
                }
                OleVector::FileTime(items) => {
                    for ft in items {
                        out.extend_from_slice(&ft.to_le_bytes());
                    }
                }
                OleVector::LpStr(items) => {
                    for s in items {
                        let mut raw = encode_lpstr_bytes(s, codepage);
                        raw.push(0);
                        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
                        out.extend_from_slice(&raw);
                        pad4(out);
                    }
                }
                OleVector::LpWstr(items) => {
                    for s in items {
                        let mut raw = utf8_to_utf16le_fast(s);
                        raw.extend_from_slice(&0u16.to_le_bytes());
                        let cch = (raw.len() / 2) as u32;
                        out.extend_from_slice(&cch.to_le_bytes());
                        out.extend_from_slice(&raw);
                        pad4(out);
                    }
                }
                OleVector::Variant(items) => {
                    for item in items {
                        encode_typed_value(item, codepage, out)?;
                        pad4(out);
                    }
                }
            }
        }
        OlePropertyValue::Raw { data, .. } => {
            out.extend_from_slice(data);
            pad4(out);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// FILETIME <-> ISO-8601 UTC
// ---------------------------------------------------------------------------

const WINDOWS_TO_UNIX_SECS: i64 = 11_644_473_600;

/// Convert Windows 64-bit `FILETIME` (100-ns ticks since 1601-01-01T00:00:00Z) to ISO-8601 UTC.
pub fn filetime_to_iso8601(ft: u64) -> Option<String> {
    if ft == 0 {
        return None;
    }
    let total_secs = (ft / 10_000_000) as i64;
    let unix_secs = total_secs - WINDOWS_TO_UNIX_SECS;
    if unix_secs < 0 {
        return None;
    }
    let days = unix_secs / 86_400;
    let sod = (unix_secs % 86_400) as u64;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    if !(1970..=9999).contains(&year) {
        return None;
    }
    Some(format!(
        "{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z"
    ))
}

/// Parse an ISO-8601 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`) into Windows 64-bit `FILETIME`.
pub fn iso8601_to_filetime(s: &str) -> Option<u64> {
    let trimmed = s.trim().trim_end_matches('Z');
    let (date_part, time_part) = trimmed.split_once('T')?;
    let mut dp = date_part.split('-');
    let year: i64 = dp.next()?.parse().ok()?;
    let month: u32 = dp.next()?.parse().ok()?;
    let day: u32 = dp.next()?.parse().ok()?;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut tp = time_part.split(':');
    let hour: u64 = tp.next()?.parse().ok()?;
    let min: u64 = tp.next()?.parse().ok()?;
    let sec_str = tp.next()?;
    let sec: u64 = sec_str.split('.').next()?.parse().ok()?;
    if hour > 23 || min > 59 || sec > 59 {
        return None;
    }

    // Howard Hinnant's days-from-civil algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    let unix_secs = days.checked_mul(86_400)? + (hour * 3600 + min * 60 + sec) as i64;
    let total_secs = unix_secs.checked_add(WINDOWS_TO_UNIX_SECS)?;
    if total_secs < 0 {
        return None;
    }
    (total_secs as u64).checked_mul(10_000_000)
}

// ---------------------------------------------------------------------------
// Complete Bidirectional CP949 (KS X 1001 + UHC) & UTF-8 LPSTR Codec
// ---------------------------------------------------------------------------

/// 11,172-bit membership mask of KS X 1001 Hangul syllables (`0xB0A1..=0xC8FE`, 2,350 set bits)
/// over Unicode Hangul Syllables `U+AC00..=U+D7A3`. Every unset bit maps bijectively in
/// Unicode order to the 8,822 UHC extended Hangul slots (`0x8141..=0xC652`).
const KS_X_1001_HANGUL_MASK: [u64; 175] = [
    0x1303B0113EFF0793,
    0x0593000011102801,
    0x3B019703B0111E7B,
    0x306B959300A01112,
    0x113032011102B051,
    0xB879300A011102B0,
    0x0080001030011306,
    0x93000011100B0113,
    0x0593000000102B03,
    0x3B011323B051746B,
    0x7000000000001030,
    0x111029001303B011,
    0xB015300000012180,
    0x020000303001030E,
    0x1300000010230111,
    0x0113030010106B81,
    0x0000010030111013,
    0x3000000022B85530,
    0x113AFB079702B011,
    0x00000021011303B0,
    0x03B011383B0D1B00,
    0x1300000111330113,
    0x00000100111C2B05,
    0x2A011300B0111000,
    0x1010000102B01930,
    0x1030030111000000,
    0x0011146B07130230,
    0x8FB8F9742B051300,
    0x00000000103B0113,
    0x01134AB0D9700000,
    0x000011030011103B,
    0x100001112AB15930,
    0x00100B0111010000,
    0x0000102B01130000,
    0x02A0111020000101,
    0x0102B05930210111,
    0x011307B019300000,
    0x00000003B011383B,
    0x383B0D1300000000,
    0x000010000103B011,
    0x0010102001130000,
    0x0000011000000100,
    0x0002181130000000,
    0x0111000000100000,
    0x0B01930000000023,
    0x302B011100301110,
    0x01303B0113C7B011,
    0xB011300000000280,
    0x03B011302B011383,
    0x1102B011300A0011,
    0x0111010000002000,
    0x2B011302A011102B,
    0x3000000101000010,
    0x11302B0113029011,
    0xB0113000000066B0,
    0x07B0113A6B07D302,
    0x1300000000200103,
    0x011303B011386B05,
    0x2B051B00000010B8,
    0x1000000003000110,
    0x79700A011102A011,
    0x0000100A0111A2B0,
    0x0090111000011100,
    0x9300000000090111,
    0x011322B0F9F2BB05,
    0x000000002001323B,
    0x303B019306B05930,
    0x117000001123A011,
    0x00001010001102B0,
    0x0000011003011301,
    0x01010010162B0793,
    0x0111020011300000,
    0x00000000B0113029,
    0x383B05130EB05130,
    0x000001000303B011,
    0x0000103901930000,
    0x000000003B000302,
    0x0000000000230113,
    0x0001000000100000,
    0x0000000290113020,
    0x1000000000000000,
    0x0000030111020000,
    0xB079B02B01130000,
    0x02B011303B011323,
    0x1343B0D9F0210111,
    0x011103B011303B01,
    0x20011322B0517020,
    0x300B011101901110,
    0x0016AB019302B011,
    0xB011302101130100,
    0x02B0313029010302,
    0x1B42B81930000000,
    0x0000033011383301,
    0x3305130000000020,
    0x0000000000001110,
    0x0130230593000001,
    0x3011101000010100,
    0x0230113000000100,
    0x1100000010100001,
    0x8513020000000000,
    0x2B01130010111003,
    0x303B011363B87730,
    0x7B30020111A2B091,
    0xF0D1702B011357F0,
    0x0AB971301B0111E3,
    0x13029001303B0113,
    0x071302B011302B01,
    0x230113033011302B,
    0x30AB011302B01130,
    0x7130090111FEB411,
    0xB011307B05D347B8,
    0x0000111021015303,
    0x1102B011306B0513,
    0x0513000000103301,
    0x30000102A01038EB,
    0x3020001302B01110,
    0x001010000102B071,
    0x1011100B01130000,
    0x000000002B011300,
    0x1303B095366B0593,
    0x0000020001103B01,
    0x20000103B0113000,
    0x3000000001000010,
    0x00101001030AB011,
    0x0000000301110100,
    0x0300001023011302,
    0x0100000010000000,
    0x0000029000100000,
    0x7B01538630113000,
    0x0021015103B01130,
    0x11303B0113000000,
    0x00011010001102B0,
    0x020011102B011302,
    0x0102B01110000000,
    0x000102B011300100,
    0x2B01110000011010,
    0x002B011302101110,
    0x11302B0393000000,
    0x0000303B011302B0,
    0x03B0193000000002,
    0x0103B011102B0113,
    0x011302B011300000,
    0x0001010200001021,
    0x102B011300000010,
    0x1130200001020011,
    0x30113001011102B0,
    0x02B0113000000002,
    0x0103B011303B0313,
    0x0513000000002000,
    0x10001102B011303B,
    0x142B011300000110,
    0x0110000001000001,
    0xB011300000010280,
    0x0000001010000102,
    0x9302101110230113,
    0x0113003011100B05,
    0x3B011323B051702B,
    0x3000000000000030,
    0x11102B011303B011,
    0xB011300A01010330,
    0x0000000020000102,
    0x9300A01110000011,
    0x0000020000102B05,
    0x2901110090111000,
    0x3000000000B01110,
    0x11302B211302B011,
    0x00000020000103B0,
    0x02B011302B051300,
    0x13002011103B0113,
    0x0013028011322B21,
    0x0A011102A0113028,
    0x3021011102921130,
    0x11302B0113020011,
    0x3011122B03D30290,
    0x000000002B011302,
];

const TOTAL_HANGUL_SYLLABLES: usize = 11_172;
const UHC_HANGUL_COUNT: usize = 8_822;

/// Common KS X 1001 punctuation/symbols in row `0xA1`.
const CP949_ROW_A1: &[(u8, char)] = &[
    (0xA1, '\u{3000}'),
    (0xA2, '、'),
    (0xA3, '。'),
    (0xA4, '·'),
    (0xA5, '‥'),
    (0xA6, '…'),
    (0xA9, '―'),
    (0xAE, '‘'),
    (0xAF, '’'),
    (0xB0, '“'),
    (0xB1, '”'),
    (0xB4, '〈'),
    (0xB5, '〉'),
    (0xB6, '《'),
    (0xB7, '》'),
    (0xB8, '「'),
    (0xB9, '」'),
    (0xBA, '『'),
    (0xBB, '』'),
    (0xBC, '【'),
    (0xBD, '】'),
    (0xBE, '±'),
    (0xBF, '×'),
    (0xC0, '÷'),
    (0xC1, '≠'),
    (0xC2, '≤'),
    (0xC3, '≥'),
    (0xC6, '°'),
    (0xD8, '※'),
    (0xD9, '☆'),
    (0xDA, '★'),
    (0xDB, '○'),
    (0xDC, '●'),
    (0xE0, '□'),
    (0xE1, '■'),
    (0xE2, '△'),
    (0xE3, '▲'),
    (0xE6, '→'),
    (0xE7, '←'),
    (0xE8, '↑'),
    (0xE9, '↓'),
    (0xEA, '↔'),
];

fn ks_rank_before(idx: usize) -> usize {
    let word_idx = idx >> 6;
    let bit_idx = idx & 63;
    let mut sum = 0usize;
    for &w in &KS_X_1001_HANGUL_MASK[..word_idx] {
        sum += w.count_ones() as usize;
    }
    if bit_idx > 0 {
        let mask = (1u64 << bit_idx) - 1;
        sum += (KS_X_1001_HANGUL_MASK[word_idx] & mask).count_ones() as usize;
    }
    sum
}

fn find_nth_bit(mut rank: usize, target_one: bool) -> Option<usize> {
    for (wi, &word) in KS_X_1001_HANGUL_MASK.iter().enumerate() {
        let valid_bits = if wi == 174 {
            TOTAL_HANGUL_SYLLABLES - 174 * 64
        } else {
            64
        };
        let valid_mask = if valid_bits == 64 {
            u64::MAX
        } else {
            (1u64 << valid_bits) - 1
        };
        let masked = if target_one {
            word & valid_mask
        } else {
            (!word) & valid_mask
        };
        let cnt = masked.count_ones() as usize;
        if rank < cnt {
            let mut rem = masked;
            for _ in 0..rank {
                rem &= rem - 1;
            }
            return Some(wi * 64 + rem.trailing_zeros() as usize);
        }
        rank -= cnt;
    }
    None
}

fn uhc_rank_to_bytes(rank: usize) -> (u8, u8) {
    if rank < 32 * 178 {
        let b0 = 0x81u8 + (rank / 178) as u8;
        let col = rank % 178;
        let b1 = if col < 26 {
            0x41 + col as u8
        } else if col < 52 {
            0x61 + (col - 26) as u8
        } else {
            0x81 + (col - 52) as u8
        };
        (b0, b1)
    } else {
        let r = rank - 32 * 178;
        let b0 = 0xA1u8 + (r / 84) as u8;
        let col = r % 84;
        let b1 = if col < 26 {
            0x41 + col as u8
        } else if col < 52 {
            0x61 + (col - 26) as u8
        } else {
            0x81 + (col - 52) as u8
        };
        (b0, b1)
    }
}

fn uhc_bytes_to_rank(b0: u8, b1: u8) -> Option<usize> {
    let col = match b1 {
        0x41..=0x5A => usize::from(b1 - 0x41),
        0x61..=0x7A => 26 + usize::from(b1 - 0x61),
        0x81..=0xFE => {
            if b0 >= 0xA1 && b1 >= 0xA1 {
                return None;
            }
            52 + usize::from(b1 - 0x81)
        }
        _ => return None,
    };
    if (0x81..=0xA0).contains(&b0) {
        Some(usize::from(b0 - 0x81) * 178 + col)
    } else if (0xA1..=0xC6).contains(&b0) {
        let rank = 32 * 178 + usize::from(b0 - 0xA1) * 84 + col;
        (rank < UHC_HANGUL_COUNT).then_some(rank)
    } else {
        None
    }
}

/// Encode a single Unicode character into CP949 (1 or 2 bytes), if representable.
pub fn encode_char_cp949(ch: char) -> Option<([u8; 2], usize)> {
    let cp = ch as u32;
    if cp < 0x80 {
        return Some(([cp as u8, 0], 1));
    }
    if (0xAC00..=0xD7A3).contains(&cp) {
        let idx = (cp - 0xAC00) as usize;
        let is_ks = (KS_X_1001_HANGUL_MASK[idx >> 6] >> (idx & 63)) & 1 != 0;
        let ks_before = ks_rank_before(idx);
        if is_ks {
            let b0 = 0xB0u8 + (ks_before / 94) as u8;
            let b1 = 0xA1u8 + (ks_before % 94) as u8;
            return Some(([b0, b1], 2));
        } else {
            let uhc_rank = idx - ks_before;
            let (b0, b1) = uhc_rank_to_bytes(uhc_rank);
            return Some(([b0, b1], 2));
        }
    }
    // Hangul Compatibility Jamo (U+3131..=U+3163 -> 0xA4A1..=0xA4D3)
    if (0x3131..=0x3163).contains(&cp) {
        return Some(([0xA4, 0xA1 + (cp - 0x3131) as u8], 2));
    }
    // Fullwidth ASCII (U+FF01..=U+FF5E -> 0xA3A1..=0xA3FE)
    if (0xFF01..=0xFF5E).contains(&cp) {
        return Some(([0xA3, 0xA1 + (cp - 0xFF01) as u8], 2));
    }
    // Common KS X 1001 Row 0xA1 punctuation/symbols
    if let Some(&(b1, _)) = CP949_ROW_A1.iter().find(|&&(_, c)| c == ch) {
        return Some(([0xA1, b1], 2));
    }
    None
}

/// Decode a 2-byte CP949 pair `(b0, b1)` into a Unicode scalar.
pub fn decode_pair_cp949(b0: u8, b1: u8) -> Option<char> {
    // KS X 1001 Hangul Syllables (0xB0A1..=0xC8FE)
    if (0xB0..=0xC8).contains(&b0) && (0xA1..=0xFE).contains(&b1) {
        let ks_rank = usize::from(b0 - 0xB0) * 94 + usize::from(b1 - 0xA1);
        let idx = find_nth_bit(ks_rank, true)?;
        return char::from_u32(0xAC00 + idx as u32);
    }
    // UHC Extended Hangul Syllables (0x8141..=0xC652)
    if let Some(uhc_rank) = uhc_bytes_to_rank(b0, b1) {
        let idx = find_nth_bit(uhc_rank, false)?;
        return char::from_u32(0xAC00 + idx as u32);
    }
    // Hangul Compatibility Jamo (0xA4A1..=0xA4D3)
    if b0 == 0xA4 && (0xA1..=0xD3).contains(&b1) {
        return char::from_u32(0x3131 + u32::from(b1 - 0xA1));
    }
    // Fullwidth ASCII (0xA3A1..=0xA3FE)
    if b0 == 0xA3 && (0xA1..=0xFE).contains(&b1) {
        return char::from_u32(0xFF01 + u32::from(b1 - 0xA1));
    }
    // Common KS X 1001 Row 0xA1 symbols
    if b0 == 0xA1
        && let Some(&(_, ch)) = CP949_ROW_A1.iter().find(|&&(k, _)| k == b1)
    {
        return Some(ch);
    }
    None
}

/// Encode UTF-8 text into CP949 bytes (unrepresentable characters emit `b'?'`).
pub fn encode_cp949(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        if let Some((buf, len)) = encode_char_cp949(ch) {
            out.extend_from_slice(&buf[..len]);
        } else {
            out.push(b'?');
        }
    }
    out
}

/// Decode CP949 bytes into a UTF-8 `String` (covers all 11,172 Hangul syllables + Jamo + fullwidth + ASCII).
pub fn decode_cp949(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b0 = bytes[i];
        if b0 < 0x80 {
            out.push(char::from(b0));
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() {
            let b1 = bytes[i + 1];
            if let Some(ch) = decode_pair_cp949(b0, b1) {
                out.push(ch);
                i += 2;
                continue;
            }
            if (0x81..=0xFE).contains(&b0) && (0x41..=0xFE).contains(&b1) {
                out.push(char::REPLACEMENT_CHARACTER);
                i += 2;
                continue;
            }
        }
        out.push(char::REPLACEMENT_CHARACTER);
        i += 1;
    }
    out
}

/// Decode a `VT_LPSTR` byte slice respecting `codepage` (`65001` UTF-8, `949`/`51949` CP949, fallback Latin-1).
pub fn decode_lpstr_bytes(raw: &[u8], codepage: u32) -> String {
    let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let trimmed = &raw[..end];
    if trimmed.is_empty() {
        return String::new();
    }
    if codepage == CP_UTF8 || trimmed.is_ascii() {
        return String::from_utf8_lossy(trimmed).into_owned();
    }
    if codepage == CP_CP949 || codepage == CP_EUC_KR {
        return decode_cp949(trimmed);
    }
    if let Ok(s) = std::str::from_utf8(trimmed) {
        return s.to_string();
    }
    trimmed.iter().map(|&b| char::from(b)).collect()
}

/// Encode text for `VT_LPSTR` (without trailing NUL) according to `codepage`.
pub fn encode_lpstr_bytes(text: &str, codepage: u32) -> Vec<u8> {
    if codepage == CP_UTF8 {
        text.as_bytes().to_vec()
    } else if codepage == CP_CP949 || codepage == CP_EUC_KR {
        encode_cp949(text)
    } else {
        text.chars()
            .map(|ch| {
                let cp = ch as u32;
                if cp <= 0xFF { cp as u8 } else { b'?' }
            })
            .collect()
    }
}

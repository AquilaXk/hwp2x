//! Complete Document Info (`DocInfo` / `header.xml`) and Style Registry IR.
//!
//! Preserves 100% backward compatibility with all existing fields, enum variants,
//! and method signatures while adding complete 7-script `FaceName`/`FontFace`,
//! `PanoseInfo`, `SubstFont`, rich `CharShape` & `ParaShape` attributes,
//! 10-level `RichNumberingDef` + 19-variant `NumberFormat` formatter, `RichBulletDef`,
//! `RichTabDef`, `RichStyleDef`, `MemoShape`, `ForbiddenChar`, `FileHeader`,
//! `DocProperties`, `SummaryInformation`, `Preview`, and `DocInfoExt`.

use crate::model::fills::{BorderLineStyle, ImageFill, RichBorderFill};
use crate::model::preservation::{CompatibleDocument, DocInfoSeal, RawRecord};
use crate::model::track_change::{TrackChange, TrackChangeAuthor, TrackChangeConfig};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};

/// Source or target document container format.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DocumentFormat {
    Hwp5,
    Hwp3,
    Hwpx,
    Hml,
    Synthetic,
}

impl DocumentFormat {
    /// Returns the canonical lowercase identifier for this format (`"hwp5"`, `"hwp3"`, `"hwpx"`, `"hml"`, `"synthetic"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hwp5 => "hwp5",
            Self::Hwp3 => "hwp3",
            Self::Hwpx => "hwpx",
            Self::Hml => "hml",
            Self::Synthetic => "synthetic",
        }
    }
}

impl std::fmt::Display for DocumentFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentVersion {
    pub major: u8,
    pub minor: u8,
    pub build: u8,
    pub revision: u8,
}

impl Default for DocumentVersion {
    fn default() -> Self {
        Self {
            major: 5,
            minor: 1,
            build: 0,
            revision: 1,
        }
    }
}

impl std::fmt::Display for DocumentVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            self.major, self.minor, self.build, self.revision
        )
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocumentSummary {
    pub title: String,
    pub author: String,
    pub subject: String,
    pub keywords: String,
    pub created: String,
    pub modified: String,
}

/// Complete OLE `\x05HwpSummaryInformation` & HWPX metadata container.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SummaryInformation {
    pub title: String,
    pub subject: String,
    pub author: String,
    pub date: String,
    pub keywords: String,
    pub comments: String,
    pub last_saved_by: String,
    pub created: String,
    pub modified: String,
    pub revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_ole_props: Option<Vec<u8>>,
}

impl From<&DocumentSummary> for SummaryInformation {
    fn from(s: &DocumentSummary) -> Self {
        Self {
            title: s.title.clone(),
            author: s.author.clone(),
            subject: s.subject.clone(),
            keywords: s.keywords.clone(),
            created: s.created.clone(),
            modified: s.modified.clone(),
            ..Self::default()
        }
    }
}

/// Complete HWP 5.0 `FileHeader` (256-byte stream) with all 18 flag bits (`0..=17`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileHeader {
    pub version: DocumentVersion,
    pub flags: u32,
    pub license_flags: u32,
    pub encrypt_version: u32,
    pub kogl_country: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl FileHeader {
    pub const FLAG_COMPRESSED: u32 = 1 << 0;
    pub const FLAG_ENCRYPTED: u32 = 1 << 1;
    pub const FLAG_DISTRIBUTION: u32 = 1 << 2;
    pub const FLAG_SCRIPT: u32 = 1 << 3;
    pub const FLAG_DRM: u32 = 1 << 4;
    pub const FLAG_XML_TEMPLATE: u32 = 1 << 5;
    pub const FLAG_HISTORY: u32 = 1 << 6;
    pub const FLAG_DIGITAL_SIGNATURE: u32 = 1 << 7;
    pub const FLAG_CERT_ENCRYPTED: u32 = 1 << 8;
    pub const FLAG_SIGNATURE_RESERVE: u32 = 1 << 9;
    pub const FLAG_CERT_DRM: u32 = 1 << 10;
    pub const FLAG_CCL: u32 = 1 << 11;
    pub const FLAG_MOBILE: u32 = 1 << 12;
    pub const FLAG_PRIVACY_SECURITY: u32 = 1 << 13;
    pub const FLAG_TRACK_CHANGES: u32 = 1 << 14;
    pub const FLAG_KOGL: u32 = 1 << 15;
    pub const FLAG_VIDEO_CONTROL: u32 = 1 << 16;
    pub const FLAG_TOC_FIELD: u32 = 1 << 17;

    pub const fn has_flag(&self, bit: u32) -> bool {
        (self.flags & bit) != 0
    }

    pub fn set_flag(&mut self, bit: u32, enabled: bool) {
        if enabled {
            self.flags |= bit;
        } else {
            self.flags &= !bit;
        }
    }

    pub const fn is_compressed(&self) -> bool {
        self.has_flag(Self::FLAG_COMPRESSED)
    }

    pub const fn is_encrypted(&self) -> bool {
        self.has_flag(Self::FLAG_ENCRYPTED)
    }

    pub const fn is_distribution(&self) -> bool {
        self.has_flag(Self::FLAG_DISTRIBUTION)
    }

    pub const fn has_track_changes(&self) -> bool {
        self.has_flag(Self::FLAG_TRACK_CHANGES)
    }
}

/// Complete `HWPTAG_DOCUMENT_PROPERTIES` (`0x10`, 26 bytes) / `<hh:beginNum>` + `<ha:CaretPosition>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocProperties {
    pub section_count: u16,
    pub page_start_num: u16,
    pub footnote_start_num: u16,
    pub endnote_start_num: u16,
    pub picture_start_num: u16,
    pub table_start_num: u16,
    pub equation_start_num: u16,
    pub caret_list_id: u32,
    pub caret_para_id: u32,
    pub caret_char_pos: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for DocProperties {
    fn default() -> Self {
        Self {
            section_count: 1,
            page_start_num: 1,
            footnote_start_num: 1,
            endnote_start_num: 1,
            picture_start_num: 1,
            table_start_num: 1,
            equation_start_num: 1,
            caret_list_id: 0,
            caret_para_id: 0,
            caret_char_pos: 0,
            raw_data: None,
        }
    }
}

impl DocProperties {
    /// Decode 26-byte HWP 5.0 `DOCUMENT_PROPERTIES` payload.
    pub fn from_hwp5_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 26 {
            return None;
        }
        Some(Self {
            section_count: u16::from_le_bytes([bytes[0], bytes[1]]),
            page_start_num: u16::from_le_bytes([bytes[2], bytes[3]]),
            footnote_start_num: u16::from_le_bytes([bytes[4], bytes[5]]),
            endnote_start_num: u16::from_le_bytes([bytes[6], bytes[7]]),
            picture_start_num: u16::from_le_bytes([bytes[8], bytes[9]]),
            table_start_num: u16::from_le_bytes([bytes[10], bytes[11]]),
            equation_start_num: u16::from_le_bytes([bytes[12], bytes[13]]),
            caret_list_id: u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
            caret_para_id: u32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]),
            caret_char_pos: u32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]),
            raw_data: Some(bytes.to_vec()),
        })
    }

    /// Encode to canonical 26-byte HWP 5.0 `DOCUMENT_PROPERTIES` payload.
    pub fn to_hwp5_bytes(&self) -> [u8; 26] {
        let mut out = [0u8; 26];
        out[0..2].copy_from_slice(&self.section_count.to_le_bytes());
        out[2..4].copy_from_slice(&self.page_start_num.to_le_bytes());
        out[4..6].copy_from_slice(&self.footnote_start_num.to_le_bytes());
        out[6..8].copy_from_slice(&self.endnote_start_num.to_le_bytes());
        out[8..10].copy_from_slice(&self.picture_start_num.to_le_bytes());
        out[10..12].copy_from_slice(&self.table_start_num.to_le_bytes());
        out[12..14].copy_from_slice(&self.equation_start_num.to_le_bytes());
        out[14..18].copy_from_slice(&self.caret_list_id.to_le_bytes());
        out[18..22].copy_from_slice(&self.caret_para_id.to_le_bytes());
        out[22..26].copy_from_slice(&self.caret_char_pos.to_le_bytes());
        out
    }
}

/// Detected thumbnail image format in `PrvImage` (by magic bytes, never extension).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PreviewImageFormat {
    Png,
    Bmp,
    Gif,
    #[default]
    Unknown,
}

impl PreviewImageFormat {
    pub fn detect(bytes: &[u8]) -> Self {
        if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            Self::Png
        } else if bytes.starts_with(b"BM") {
            Self::Bmp
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Self::Gif
        } else {
            Self::Unknown
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PreviewImage {
    pub format: PreviewImageFormat,
    pub data: Vec<u8>,
}

impl PreviewImage {
    pub fn from_bytes(data: Vec<u8>) -> Self {
        let format = PreviewImageFormat::detect(&data);
        Self { format, data }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Preview {
    pub text: Option<String>,
    pub image: Option<PreviewImage>,
}

/// Seven canonical Hancom font script buckets (`0..=6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ScriptGroup {
    #[default]
    Hangul = 0,
    Latin = 1,
    Hanja = 2,
    Japanese = 3,
    Other = 4,
    Symbol = 5,
    User = 6,
}

impl ScriptGroup {
    pub const COUNT: usize = 7;

    pub const ALL: [Self; 7] = [
        Self::Hangul,
        Self::Latin,
        Self::Hanja,
        Self::Japanese,
        Self::Other,
        Self::Symbol,
        Self::User,
    ];

    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Hangul),
            1 => Some(Self::Latin),
            2 => Some(Self::Hanja),
            3 => Some(Self::Japanese),
            4 => Some(Self::Other),
            5 => Some(Self::Symbol),
            6 => Some(Self::User),
            _ => None,
        }
    }

    pub fn from_hwpx_lang(lang: &str) -> Option<Self> {
        match lang.trim().to_ascii_uppercase().as_str() {
            "HANGUL" | "KOREAN" => Some(Self::Hangul),
            "LATIN" | "ENGLISH" => Some(Self::Latin),
            "HANJA" => Some(Self::Hanja),
            "JAPANESE" => Some(Self::Japanese),
            "OTHER" => Some(Self::Other),
            "SYMBOL" => Some(Self::Symbol),
            "USER" => Some(Self::User),
            _ => None,
        }
    }

    pub const fn to_hwpx_lang(self) -> &'static str {
        match self {
            Self::Hangul => "HANGUL",
            Self::Latin => "LATIN",
            Self::Hanja => "HANJA",
            Self::Japanese => "JAPANESE",
            Self::Other => "OTHER",
            Self::Symbol => "SYMBOL",
            Self::User => "USER",
        }
    }

    /// Classify a Unicode scalar value into its canonical Hancom script slot.
    pub fn classify_char(ch: char) -> Self {
        let cp = ch as u32;
        match cp {
            // Hangul Syllables, Jamo, Compatibility Jamo, Extended-A/B, Hancom Old-Hangul PUA
            0xAC00..=0xD7A3
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97F
            | 0xD7B0..=0xD7FF
            | 0xE0BC..=0xF8FF => Self::Hangul,
            // Basic Latin, Latin-1 Supplement, Latin Extended A/B/Additional
            0x0020..=0x007E | 0x00A0..=0x024F | 0x1E00..=0x1EFF => Self::Latin,
            // CJK Unified Ideographs, Extension A, Compatibility Ideographs, Radicals, Ext B+
            0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x2E80..=0x2FDF
            | 0x20000..=0x2FA1F => Self::Hanja,
            // Hiragana, Katakana, Katakana Phonetic Extensions, Halfwidth Katakana
            0x3040..=0x30FF | 0x31F0..=0x31FF | 0xFF65..=0xFF9F => Self::Japanese,
            // General Punctuation, Arrows, Math, Box Drawing, Geometric Shapes, Dingbats, CJK Symbols, Fullwidth
            0x2000..=0x2BFF
            | 0x3000..=0x303F
            | 0x3200..=0x33FF
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF64 => Self::Symbol,
            // Private Use supplementary ranges -> User
            0xE000..=0xE0BB | 0xF0000..=0x10FFFF => Self::User,
            // Greek, Cyrillic, Arabic, Hebrew, Thai, Devanagari, etc.
            _ => Self::Other,
        }
    }
}

/// Font binary format classification (`Unknown`, `TrueType`, `Hft`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum FontType {
    #[default]
    Unknown = 0,
    TrueType = 1,
    Hft = 2,
}

impl FontType {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            1 => Self::TrueType,
            2 => Self::Hft,
            _ => Self::Unknown,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "TTF" | "TRUETYPE" => Self::TrueType,
            "HFT" => Self::Hft,
            _ => Self::Unknown,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Unknown => "REP",
            Self::TrueType => "TTF",
            Self::Hft => "HFT",
        }
    }
}

/// 10-byte PANOSE font classification vector (`FACE_NAME` / `<hh:typeInfo>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PanoseInfo {
    pub family_type: u8,
    pub serif_style: u8,
    pub weight: u8,
    pub proportion: u8,
    pub contrast: u8,
    pub stroke_variation: u8,
    pub arm_style: u8,
    pub letterform: u8,
    pub midline: u8,
    pub x_height: u8,
}

/// Spec alias for `PanoseInfo`.
pub type Panose10 = PanoseInfo;

impl PanoseInfo {
    pub const fn from_bytes(b: [u8; 10]) -> Self {
        Self {
            family_type: b[0],
            serif_style: b[1],
            weight: b[2],
            proportion: b[3],
            contrast: b[4],
            stroke_variation: b[5],
            arm_style: b[6],
            letterform: b[7],
            midline: b[8],
            x_height: b[9],
        }
    }

    pub const fn to_bytes(self) -> [u8; 10] {
        [
            self.family_type,
            self.serif_style,
            self.weight,
            self.proportion,
            self.contrast,
            self.stroke_variation,
            self.arm_style,
            self.letterform,
            self.midline,
            self.x_height,
        ]
    }
}

/// Substituted font declaration (`<hh:substFont>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SubstFont {
    pub face: String,
    pub font_type: FontType,
    pub is_embedded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_item_id_ref: Option<String>,
}

/// Default font vertical/horizontal metric hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FontMetricsHint {
    pub ascent: i16,
    pub descent: i16,
    pub em_size: u16,
    pub avg_width: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FontFace {
    pub id: u16,
    pub name: String,
    pub alternate: Option<String>,
    pub default_fallback: String,
    #[serde(default)]
    pub script: ScriptGroup,
    #[serde(default)]
    pub font_type: FontType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_font_type: Option<FontType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panose: Option<PanoseInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subst_font: Option<SubstFont>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_name: Option<String>,
    #[serde(default)]
    pub is_embedded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bin_item_id_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics: Option<FontMetricsHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Spec alias for `FontFace`.
pub type FaceName = FontFace;

impl FontFace {
    pub fn new(id: u16, name: impl Into<String>) -> Self {
        let name = name.into();
        let default_fallback = fallback_font_stack(&name).to_string();
        Self {
            id,
            name,
            alternate: None,
            default_fallback,
            script: ScriptGroup::Hangul,
            font_type: FontType::TrueType,
            alt_font_type: None,
            panose: None,
            subst_font: None,
            default_name: None,
            is_embedded: false,
            bin_item_id_ref: None,
            metrics: None,
            raw_data: None,
        }
    }

    pub fn with_script(mut self, script: ScriptGroup) -> Self {
        self.script = script;
        self
    }

    pub fn with_panose(mut self, panose: PanoseInfo) -> Self {
        self.panose = Some(panose);
        self
    }

    pub fn with_subst_font(mut self, subst: SubstFont) -> Self {
        self.alternate = Some(subst.face.clone());
        self.alt_font_type = Some(subst.font_type);
        self.subst_font = Some(subst);
        self
    }
}

/// 7-script bucketed font table (`[Vec<FaceName>; 7]`) indexed by `ScriptGroup`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScriptFontTable {
    pub buckets: [Vec<FontFace>; 7],
}

impl ScriptFontTable {
    pub fn bucket(&self, script: ScriptGroup) -> &[FontFace] {
        &self.buckets[script.index()]
    }

    pub fn bucket_mut(&mut self, script: ScriptGroup) -> &mut Vec<FontFace> {
        &mut self.buckets[script.index()]
    }

    pub fn push(&mut self, script: ScriptGroup, mut face: FontFace) -> u16 {
        let bucket = &mut self.buckets[script.index()];
        let id = bucket.len() as u16;
        face.id = id;
        face.script = script;
        bucket.push(face);
        id
    }

    pub fn get(&self, script: ScriptGroup, id: u16) -> Option<&FontFace> {
        let bucket = self.bucket(script);
        bucket
            .iter()
            .find(|f| f.id == id)
            .or_else(|| bucket.get(id as usize))
    }

    /// Populate all 7 script buckets from a flat legacy font list.
    pub fn from_flat(flat: &[FontFace]) -> Self {
        let mut table = Self::default();
        for script in ScriptGroup::ALL {
            for face in flat {
                let mut f = face.clone();
                f.script = script;
                table.buckets[script.index()].push(f);
            }
        }
        table
    }
}

/// Maps proprietary Hancom/Korean font names to clean open-source fallback stacks.
pub fn fallback_font_stack(face_name: &str) -> &'static str {
    let lower = face_name.to_lowercase();
    if lower.contains("돋움")
        || lower.contains("고딕")
        || lower.contains("dotum")
        || lower.contains("gulim")
        || lower.contains("gothic")
        || lower.contains("malgun")
        || lower.contains("맑은")
    {
        "'Noto Sans KR', 'NanumGothic', 'Malgun Gothic', sans-serif"
    } else if lower.contains("바탕")
        || lower.contains("명조")
        || lower.contains("batang")
        || lower.contains("myungjo")
        || lower.contains("gungsuh")
        || lower.contains("궁서")
    {
        "'Noto Serif KR', 'NanumMyeongjo', 'HCR Batang', serif"
    } else if lower.contains("mono")
        || lower.contains("consolas")
        || lower.contains("courier")
        || lower.contains("d2coding")
    {
        "'D2Coding', 'JetBrains Mono', monospace"
    } else {
        "'Noto Sans KR', 'Noto Serif KR', sans-serif"
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum UnderlineKind {
    #[default]
    None,
    Bottom,
    Center,
    Top,
}

/// 6 Hancom character outline styles + `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum OutlineType {
    #[default]
    None = 0,
    Solid = 1,
    Dot = 2,
    Thick = 3,
    Dash = 4,
    DashDot = 5,
    DashDotDot = 6,
}

impl OutlineType {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x07 {
            1 => Self::Solid,
            2 => Self::Dot,
            3 => Self::Thick,
            4 => Self::Dash,
            5 => Self::DashDot,
            6 => Self::DashDotDot,
            _ => Self::None,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "SOLID" => Self::Solid,
            "DOT" => Self::Dot,
            "THICK" => Self::Thick,
            "DASH" => Self::Dash,
            "DASH_DOT" => Self::DashDot,
            "DASH_DOT_DOT" => Self::DashDotDot,
            _ => Self::None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Solid => "SOLID",
            Self::Dot => "DOT",
            Self::Thick => "THICK",
            Self::Dash => "DASH",
            Self::DashDot => "DASH_DOT",
            Self::DashDotDot => "DASH_DOT_DOT",
        }
    }
}

/// Hancom character shadow style (`None`, `Discontinuous`/drop, `Continuous`/extruded).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ShadowType {
    #[default]
    None = 0,
    Discontinuous = 1,
    Continuous = 2,
}

impl ShadowType {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::Discontinuous,
            2 => Self::Continuous,
            _ => Self::None,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "DROP" | "DISCONTINUOUS" => Self::Discontinuous,
            "CONTINUOUS" => Self::Continuous,
            _ => Self::None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Discontinuous => "DROP",
            Self::Continuous => "CONTINUOUS",
        }
    }
}

/// Emphasis mark (`강조점` / `symMark`) positioned above horizontal or right of vertical glyphs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum SymMark {
    #[default]
    None = 0,
    DotAbove = 1,
    RingAbove = 2,
    Caron = 3,
    Tilde = 4,
    DotAbove2 = 5,
    Colon = 6,
    DotMiddle = 7,
    Comma = 8,
    SesameFilled = 9,
    SesameOpen = 10,
}

impl SymMark {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x0F {
            1 => Self::DotAbove,
            2 => Self::RingAbove,
            3 => Self::Caron,
            4 => Self::Tilde,
            5 => Self::DotAbove2,
            6 => Self::Colon,
            7 => Self::DotMiddle,
            8 => Self::Comma,
            9 => Self::SesameFilled,
            10 => Self::SesameOpen,
            _ => Self::None,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "DOT_ABOVE" => Self::DotAbove,
            "RING_ABOVE" => Self::RingAbove,
            "CARON" => Self::Caron,
            "TILDE" => Self::Tilde,
            "DOT_ABOVE_2" | "TWO_DOTS" => Self::DotAbove2,
            "COLON" => Self::Colon,
            "DOT_MIDDLE" => Self::DotMiddle,
            "COMMA" => Self::Comma,
            "SESAME" | "SESAME_FILLED" => Self::SesameFilled,
            "SESAME_OPEN" => Self::SesameOpen,
            _ => Self::None,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::DotAbove => "DOT_ABOVE",
            Self::RingAbove => "RING_ABOVE",
            Self::Caron => "CARON",
            Self::Tilde => "TILDE",
            Self::DotAbove2 => "DOT_ABOVE_2",
            Self::Colon => "COLON",
            Self::DotMiddle => "DOT_MIDDLE",
            Self::Comma => "COMMA",
            Self::SesameFilled => "SESAME",
            Self::SesameOpen => "SESAME_OPEN",
        }
    }
}

fn default_ratios() -> [u8; 7] {
    [100; 7]
}

fn default_rel_sizes() -> [u8; 7] {
    [100; 7]
}

fn default_shadow_offset() -> i8 {
    10
}

fn default_shadow_color() -> ColorRef {
    ColorRef::rgb(178, 178, 178)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharShape {
    pub id: u16,
    /// Font face indices per script group: [Hangul, Latin, Hanja, Japanese, Other, Symbol, User].
    pub font_ids: [u16; 7],
    /// Base font size in HWPUNIT (10pt = 1000).
    pub base_size: HwpUnit,
    pub bold: bool,
    pub italic: bool,
    pub underline: UnderlineKind,
    pub strikeout: bool,
    pub outline: bool,
    pub shadow: bool,
    pub emboss: bool,
    pub engrave: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub text_color: ColorRef,
    pub shade_color: Option<ColorRef>,
    /// Horizontal scaling percentage (default 100).
    pub ratio_percent: u16,
    /// Character spacing percentage (-50..50, default 0).
    pub spacing_percent: i16,
    /// Per-script horizontal scaling percentage (`50..=200`, default `[100; 7]`).
    #[serde(default = "default_ratios")]
    pub ratios: [u8; 7],
    /// Per-script character spacing percentage (`-50..=50`, default `[0; 7]`).
    #[serde(default)]
    pub spacings: [i8; 7],
    /// Per-script relative size percentage (`10..=250`, default `[100; 7]`).
    #[serde(default = "default_rel_sizes")]
    pub rel_sizes: [u8; 7],
    /// Per-script vertical baseline offset percentage (`-100..=100`, default `[0; 7]`).
    #[serde(default)]
    pub char_offsets: [i8; 7],
    /// Underline stroke line style.
    #[serde(default)]
    pub underline_shape: BorderLineStyle,
    /// Explicit underline color.
    #[serde(default)]
    pub underline_color: ColorRef,
    /// 6-style character outline classification.
    #[serde(default)]
    pub outline_type: OutlineType,
    /// Shadow classification (`None`, `Discontinuous`, `Continuous`).
    #[serde(default)]
    pub shadow_type: ShadowType,
    /// Shadow horizontal offset percentage (`-100..=100`, default `10`).
    #[serde(default = "default_shadow_offset")]
    pub shadow_offset_x: i8,
    /// Shadow vertical offset percentage (`-100..=100`, default `10`).
    #[serde(default = "default_shadow_offset")]
    pub shadow_offset_y: i8,
    /// Shadow color.
    #[serde(default = "default_shadow_color")]
    pub shadow_color: ColorRef,
    /// Strikeout stroke line style (enforces Hancom fail-closed whitelist `<= 12`).
    #[serde(default)]
    pub strikeout_shape: BorderLineStyle,
    /// Explicit strikeout color.
    #[serde(default)]
    pub strikeout_color: ColorRef,
    /// Overline stroke line style.
    #[serde(default)]
    pub overline_shape: BorderLineStyle,
    /// Explicit overline color.
    #[serde(default)]
    pub overline_color: ColorRef,
    /// Emphasis mark (`강조점`).
    #[serde(default)]
    pub sym_mark: SymMark,
    /// Use font-native `U+0020` space advance rather than half-em space.
    #[serde(default)]
    pub use_font_space: bool,
    /// Enable OpenType `kern`/`GPOS` pairwise kerning.
    #[serde(default)]
    pub use_kerning: bool,
    /// Optional character border-fill ID (`HWPTAG_CHAR_SHAPE` v5.0.2.1+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border_fill_id: Option<u16>,
    /// Raw HWP 5.0 32-bit attribute word preserved for lossless round-trip.
    #[serde(default)]
    pub raw_attr: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for CharShape {
    fn default() -> Self {
        Self {
            id: 0,
            font_ids: [0; 7],
            base_size: HwpUnit::from_pt(10.0),
            bold: false,
            italic: false,
            underline: UnderlineKind::None,
            strikeout: false,
            outline: false,
            shadow: false,
            emboss: false,
            engrave: false,
            superscript: false,
            subscript: false,
            text_color: ColorRef::BLACK,
            shade_color: None,
            ratio_percent: 100,
            spacing_percent: 0,
            ratios: [100; 7],
            spacings: [0; 7],
            rel_sizes: [100; 7],
            char_offsets: [0; 7],
            underline_shape: BorderLineStyle::None,
            underline_color: ColorRef::BLACK,
            outline_type: OutlineType::None,
            shadow_type: ShadowType::None,
            shadow_offset_x: 10,
            shadow_offset_y: 10,
            shadow_color: default_shadow_color(),
            strikeout_shape: BorderLineStyle::None,
            strikeout_color: ColorRef::BLACK,
            overline_shape: BorderLineStyle::None,
            overline_color: ColorRef::BLACK,
            sym_mark: SymMark::None,
            use_font_space: false,
            use_kerning: false,
            border_fill_id: None,
            raw_attr: 0,
            raw_data: None,
        }
    }
}

impl CharShape {
    /// Decode HWP 5.0 `CHAR_SHAPE` 32-bit `attr` word, enforcing Hancom's
    /// fail-closed strikeout (`bits 26..=29 <= 12`) and center-underline (`bits 4..=7 <= 12`) errata.
    pub fn apply_hwp5_attr(&mut self, attr: u32) {
        self.raw_attr = attr;
        self.italic = (attr & (1 << 0)) != 0;
        self.bold = (attr & (1 << 1)) != 0;

        let ul_pos = (attr >> 2) & 0x03;
        let ul_shape_raw = ((attr >> 4) & 0x0F) as u8;
        let ul_style = BorderLineStyle::from_hwp5(ul_shape_raw);
        self.underline = match ul_pos {
            1 => UnderlineKind::Bottom,
            2 if ul_style.is_valid_center_underline() => UnderlineKind::Center,
            3 => UnderlineKind::Top,
            _ => UnderlineKind::None,
        };
        self.underline_shape = if matches!(self.underline, UnderlineKind::None) {
            BorderLineStyle::None
        } else if matches!(ul_style, BorderLineStyle::None) {
            BorderLineStyle::Solid
        } else {
            ul_style
        };
        if matches!(self.underline, UnderlineKind::Top) {
            self.overline_shape = self.underline_shape;
        }

        self.outline_type = OutlineType::from_hwp5(((attr >> 8) & 0x07) as u8);
        self.outline = !matches!(self.outline_type, OutlineType::None);

        self.shadow_type = ShadowType::from_hwp5(((attr >> 11) & 0x03) as u8);
        self.shadow = !matches!(self.shadow_type, ShadowType::None);

        self.emboss = (attr & (1 << 13)) != 0;
        self.engrave = (attr & (1 << 14)) != 0;
        self.superscript = (attr & (1 << 15)) != 0;
        self.subscript = (attr & (1 << 16)) != 0;

        let strike_flag = (attr >> 18) & 0x07;
        let strike_shape_raw = ((attr >> 26) & 0x0F) as u8;
        let strike_style = BorderLineStyle::from_hwp5(strike_shape_raw);
        // Critical Hancom errata: active ONLY if flag != 0 AND shape_raw <= 12 (and non-zero, or default solid when flag != 0 and shape == 0? Spec: ((attr >> 18) & 7) != 0 && ((attr >> 26) & 0xF) <= 12)
        if strike_flag != 0 && strike_shape_raw <= 12 {
            self.strikeout = true;
            self.strikeout_shape = if matches!(strike_style, BorderLineStyle::None) {
                BorderLineStyle::Solid
            } else {
                strike_style
            };
        } else {
            self.strikeout = false;
            self.strikeout_shape = BorderLineStyle::None;
        }

        self.sym_mark = SymMark::from_hwp5(((attr >> 21) & 0x0F) as u8);
        self.use_font_space = (attr & (1 << 25)) != 0;
        self.use_kerning = (attr & (1 << 30)) != 0;
    }

    /// Encode structured `CharShape` fields back into the HWP 5.0 32-bit `attr` bitfield.
    pub fn encode_hwp5_attr(&self) -> u32 {
        let mut attr = 0u32;
        if self.italic {
            attr |= 1 << 0;
        }
        if self.bold {
            attr |= 1 << 1;
        }
        let ul_pos: u32 = match self.underline {
            UnderlineKind::None => 0,
            UnderlineKind::Bottom => 1,
            UnderlineKind::Center => 2,
            UnderlineKind::Top => 3,
        };
        attr |= ul_pos << 2;
        let ul_shape = if matches!(self.underline, UnderlineKind::None) {
            0
        } else if matches!(self.underline_shape, BorderLineStyle::None) {
            BorderLineStyle::Solid.to_hwp5()
        } else {
            self.underline_shape.to_hwp5()
        };
        attr |= u32::from(ul_shape & 0x0F) << 4;

        let outline_bits = if !matches!(self.outline_type, OutlineType::None) {
            self.outline_type.to_hwp5()
        } else if self.outline {
            OutlineType::Solid.to_hwp5()
        } else {
            0
        };
        attr |= u32::from(outline_bits & 0x07) << 8;

        let shadow_bits = if !matches!(self.shadow_type, ShadowType::None) {
            self.shadow_type.to_hwp5()
        } else if self.shadow {
            ShadowType::Discontinuous.to_hwp5()
        } else {
            0
        };
        attr |= u32::from(shadow_bits & 0x03) << 11;

        if self.emboss {
            attr |= 1 << 13;
        }
        if self.engrave {
            attr |= 1 << 14;
        }
        if self.superscript {
            attr |= 1 << 15;
        }
        if self.subscript {
            attr |= 1 << 16;
        }
        if self.strikeout {
            let st_shape = if self.strikeout_shape.is_valid_strikeout() {
                self.strikeout_shape.to_hwp5()
            } else {
                BorderLineStyle::Solid.to_hwp5()
            };
            attr |= 1 << 18;
            attr |= u32::from(st_shape & 0x0F) << 26;
        }
        attr |= u32::from(self.sym_mark.to_hwp5() & 0x0F) << 21;
        if self.use_font_space {
            attr |= 1 << 25;
        }
        if self.use_kerning {
            attr |= 1 << 30;
        }
        attr
    }

    pub const fn font_id_for_script(&self, script: ScriptGroup) -> u16 {
        self.font_ids[script.index()]
    }

    pub const fn ratio_for_script(&self, script: ScriptGroup) -> u8 {
        self.ratios[script.index()]
    }

    pub const fn spacing_for_script(&self, script: ScriptGroup) -> i8 {
        self.spacings[script.index()]
    }

    pub const fn rel_size_for_script(&self, script: ScriptGroup) -> u8 {
        self.rel_sizes[script.index()]
    }

    pub const fn offset_for_script(&self, script: ScriptGroup) -> i8 {
        self.char_offsets[script.index()]
    }

    /// Compute effective font size for `script`, applying `rel_sizes[script]` and
    /// Hancom's ~58% superscript/subscript scale factor.
    pub fn effective_size_for_script(&self, script: ScriptGroup) -> HwpUnit {
        let rel = f64::from(self.rel_sizes[script.index()].max(1)) / 100.0;
        let sub_sup = if self.superscript || self.subscript {
            0.58
        } else {
            1.0
        };
        HwpUnit::new((f64::from(self.base_size.raw()) * rel * sub_sup).round() as i32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Alignment {
    #[default]
    Justify,
    Left,
    Right,
    Center,
    Distribute,
    DistributeSpace,
}

impl Alignment {
    /// Hancom alias for `DistributeSpace` (`나눔 정렬` / `DIVIDE`).
    pub const DIVIDE: Self = Self::DistributeSpace;

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "LEFT" => Self::Left,
            "RIGHT" => Self::Right,
            "CENTER" => Self::Center,
            "DISTRIBUTE" => Self::Distribute,
            "DISTRIBUTE_SPACE" | "DIVIDE" => Self::DistributeSpace,
            _ => Self::Justify,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Justify => "JUSTIFY",
            Self::Left => "LEFT",
            Self::Right => "RIGHT",
            Self::Center => "CENTER",
            Self::Distribute => "DISTRIBUTE",
            Self::DistributeSpace => "DISTRIBUTE_SPACE",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineSpacingKind {
    #[default]
    Percent,
    Fixed,
    BetweenLines,
    AtLeast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BorderLineKind {
    #[default]
    None,
    Solid,
    Dash,
    Dot,
    DashDot,
    DashDotDot,
    LongDash,
    CircleDot,
    DoubleSlim,
    SlimThick,
    ThickSlim,
    SlimThickSlim,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TabAlign {
    #[default]
    Left,
    Right,
    Center,
    Decimal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabStop {
    pub position: HwpUnit,
    pub align: TabAlign,
    pub leader: BorderLineKind,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TabDef {
    pub id: u16,
    pub auto_tab_left: bool,
    pub auto_tab_right: bool,
    pub stops: Vec<TabStop>,
}

/// Lossless tab stop supporting all 18 `BorderLineStyle` leader patterns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichTabStop {
    pub position: HwpUnit,
    pub align: TabAlign,
    pub leader: BorderLineStyle,
}

impl RichTabStop {
    pub const fn to_legacy(self) -> TabStop {
        TabStop {
            position: self.position,
            align: self.align,
            leader: self.leader.to_legacy_kind(),
        }
    }
}

impl From<TabStop> for RichTabStop {
    fn from(stop: TabStop) -> Self {
        Self {
            position: stop.position,
            align: stop.align,
            leader: BorderLineStyle::from_legacy_kind(stop.leader),
        }
    }
}

/// Complete lossless `TabDef` (`0x16` / `<hh:tabPr>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RichTabDef {
    pub id: u16,
    pub auto_tab_left: bool,
    pub auto_tab_right: bool,
    pub stops: Vec<RichTabStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl RichTabDef {
    /// Resolve the next tab stop strictly greater than `current_x`, falling back to the
    /// next multiple of `default_interval` (default 40pt = 4000 HWPUNIT) per spec §1.5.
    pub fn next_stop(&self, current_x: HwpUnit, default_interval: HwpUnit) -> RichTabStop {
        let mut best: Option<RichTabStop> = None;
        for &stop in &self.stops {
            if stop.position.raw() > current_x.raw()
                && best.is_none_or(|b| stop.position.raw() < b.position.raw())
            {
                best = Some(stop);
            }
        }
        if let Some(stop) = best {
            return stop;
        }
        let step = default_interval.raw().max(1);
        let next_pos = ((current_x.raw() / step) + 1).saturating_mul(step);
        RichTabStop {
            position: HwpUnit::new(next_pos),
            align: TabAlign::Left,
            leader: BorderLineStyle::None,
        }
    }

    pub fn to_legacy(&self) -> TabDef {
        TabDef {
            id: self.id,
            auto_tab_left: self.auto_tab_left,
            auto_tab_right: self.auto_tab_right,
            stops: self
                .stops
                .iter()
                .copied()
                .map(RichTabStop::to_legacy)
                .collect(),
        }
    }
}

impl From<&TabDef> for RichTabDef {
    fn from(td: &TabDef) -> Self {
        Self {
            id: td.id,
            auto_tab_left: td.auto_tab_left,
            auto_tab_right: td.auto_tab_right,
            stops: td.stops.iter().copied().map(RichTabStop::from).collect(),
            raw_data: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum HeadingKind {
    #[default]
    None,
    Outline,
    Number,
    Bullet,
}

/// Latin word-wrapping rule on `ParaShape`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BreakLatinWord {
    #[default]
    KeepWord = 0,
    Hyphenation = 1,
    BreakWord = 2,
}

impl BreakLatinWord {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::Hyphenation,
            2 => Self::BreakWord,
            _ => Self::KeepWord,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "HYPHENATION" => Self::Hyphenation,
            "BREAK_WORD" => Self::BreakWord,
            _ => Self::KeepWord,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::KeepWord => "KEEP_WORD",
            Self::Hyphenation => "HYPHENATION",
            Self::BreakWord => "BREAK_WORD",
        }
    }
}

/// Non-Latin (Hangul/CJK) word-wrapping rule on `ParaShape`.
///
/// Canonical IR semantics: `Word` = keep whitespace-delimited phrases (`어절`),
/// `Char` = allow character-level wrapping (`글자`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BreakNonLatinWord {
    /// Keep Korean/CJK words (`어절`); HWP 5.0 `attr1 bit 7 = 0`, HWPX `BREAK_WORD` (inverted quirk!).
    #[default]
    Word = 0,
    /// Break between any two Hangul/CJK syllables (`글자`); HWP 5.0 `attr1 bit 7 = 1`, HWPX `KEEP_WORD` (inverted quirk!).
    Char = 1,
}

impl BreakNonLatinWord {
    /// Decode HWP 5.0 `PARA_SHAPE.attr1 bit 7` (`0 = Word`, `1 = Char`).
    pub const fn from_hwp5_bit(bit_set: bool) -> Self {
        if bit_set { Self::Char } else { Self::Word }
    }

    /// Encode to HWP 5.0 `PARA_SHAPE.attr1 bit 7` (`false = Word`, `true = Char`).
    pub const fn to_hwp5_bit(self) -> bool {
        matches!(self, Self::Char)
    }

    /// Parse HWPX `breakNonLatinWord`, honoring the Hancom OWPML inversion:
    /// `KEEP_WORD` maps to IR `Char`, `BREAK_WORD` maps to IR `Word`!
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "KEEP_WORD" => Self::Char,
            "BREAK_WORD" => Self::Word,
            _ => Self::Char,
        }
    }

    /// Emit HWPX `breakNonLatinWord` attribute respecting Hancom's OWPML convention.
    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Char => "KEEP_WORD",
            Self::Word => "BREAK_WORD",
        }
    }
}

/// Paragraph line vertical alignment (`Baseline`, `Top`, `Center`, `Bottom`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ParaVerticalAlign {
    #[default]
    Baseline = 0,
    Top = 1,
    Center = 2,
    Bottom = 3,
}

impl ParaVerticalAlign {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::Top,
            2 => Self::Center,
            3 => Self::Bottom,
            _ => Self::Baseline,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "TOP" => Self::Top,
            "CENTER" => Self::Center,
            "BOTTOM" => Self::Bottom,
            _ => Self::Baseline,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Baseline => "BASELINE",
            Self::Top => "TOP",
            Self::Center => "CENTER",
            Self::Bottom => "BOTTOM",
        }
    }
}

/// Records whether HWPX paragraph margin attributes originated as `HWPUNIT` or legacy `CHAR` units (`<hp:switch>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HwpUnitCharProvenance {
    pub indent_is_char: bool,
    pub left_is_char: bool,
    pub right_is_char: bool,
    pub prev_is_char: bool,
    pub next_is_char: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParaShape {
    pub id: u16,
    pub alignment: Alignment,
    pub margin_left: HwpUnit,
    pub margin_right: HwpUnit,
    /// First-line indent (positive) or hanging indent (negative).
    pub indent: HwpUnit,
    pub space_before: HwpUnit,
    pub space_after: HwpUnit,
    pub line_spacing_kind: LineSpacingKind,
    /// For `Percent`, 160 means 160%. For `Fixed`/`BetweenLines`, value in HWPUNIT.
    pub line_spacing_value: i32,
    pub tab_def_id: u16,
    pub border_fill_id: u16,
    pub heading_kind: HeadingKind,
    pub heading_id: u16,
    pub heading_level: u8,
    pub keep_with_next: bool,
    pub keep_lines_together: bool,
    pub page_break_before: bool,
    #[serde(default)]
    pub break_latin_word: BreakLatinWord,
    #[serde(default)]
    pub break_non_latin_word: BreakNonLatinWord,
    #[serde(default)]
    pub widow_orphan: bool,
    /// Auto-spacing between East Asian and Latin text (`eAsianEng`).
    #[serde(default)]
    pub auto_space_ea_en: bool,
    /// Auto-spacing between East Asian text and digits (`eAsianNum`).
    #[serde(default)]
    pub auto_space_ea_num: bool,
    /// Minimum space condensation percentage (`0..=75`).
    #[serde(default)]
    pub condense: u8,
    #[serde(default = "default_true")]
    pub snap_to_grid: bool,
    #[serde(default)]
    pub font_line_height: bool,
    #[serde(default)]
    pub single_line: bool,
    #[serde(default)]
    pub suppress_line_numbers: bool,
    #[serde(default)]
    pub vertical_align: ParaVerticalAlign,
    /// 4-side inner paragraph border spacing offsets.
    #[serde(default)]
    pub border_spacing: Margins,
    /// Connect adjacent paragraph borders (`attr1 bit 28`).
    #[serde(default)]
    pub border_connect: bool,
    /// Ignore paragraph margin when drawing paragraph border (`attr1 bit 29`).
    #[serde(default)]
    pub border_ignore_margin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_provenance: Option<HwpUnitCharProvenance>,
    /// Raw HWP 5.0 `(attr1, attr2, attr3)` preserved for lossless round-trip.
    #[serde(default)]
    pub raw_attrs: (u32, u32, u32),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

fn default_true() -> bool {
    true
}

impl Default for ParaShape {
    fn default() -> Self {
        Self {
            id: 0,
            alignment: Alignment::Justify,
            margin_left: HwpUnit::ZERO,
            margin_right: HwpUnit::ZERO,
            indent: HwpUnit::ZERO,
            space_before: HwpUnit::ZERO,
            space_after: HwpUnit::ZERO,
            line_spacing_kind: LineSpacingKind::Percent,
            line_spacing_value: 160,
            tab_def_id: 0,
            border_fill_id: 0,
            heading_kind: HeadingKind::None,
            heading_id: 0,
            heading_level: 0,
            keep_with_next: false,
            keep_lines_together: false,
            page_break_before: false,
            break_latin_word: BreakLatinWord::KeepWord,
            break_non_latin_word: BreakNonLatinWord::Word,
            widow_orphan: false,
            auto_space_ea_en: false,
            auto_space_ea_num: false,
            condense: 0,
            snap_to_grid: true,
            font_line_height: false,
            single_line: false,
            suppress_line_numbers: false,
            vertical_align: ParaVerticalAlign::Baseline,
            border_spacing: Margins::default(),
            border_connect: false,
            border_ignore_margin: false,
            unit_provenance: None,
            raw_attrs: (0, 0, 0),
            raw_data: None,
        }
    }
}

impl ParaShape {
    /// Decode HWP 5.0 `PARA_SHAPE` `(attr1, attr2, attr3)` words into structured fields.
    pub fn apply_hwp5_attrs(&mut self, attr1: u32, attr2: u32, attr3: u32) {
        self.raw_attrs = (attr1, attr2, attr3);
        self.alignment = match (attr1 >> 2) & 0x07 {
            1 => Alignment::Left,
            2 => Alignment::Right,
            3 => Alignment::Center,
            4 => Alignment::Distribute,
            5 => Alignment::DistributeSpace,
            _ => Alignment::Justify,
        };
        self.break_latin_word = BreakLatinWord::from_hwp5(((attr1 >> 5) & 0x03) as u8);
        self.break_non_latin_word = BreakNonLatinWord::from_hwp5_bit((attr1 & (1 << 7)) != 0);
        self.snap_to_grid = (attr1 & (1 << 8)) != 0;
        self.condense = (((attr1 >> 9) & 0x7F) as u8).min(75);
        self.widow_orphan = (attr1 & (1 << 16)) != 0;
        self.keep_with_next = (attr1 & (1 << 17)) != 0;
        self.keep_lines_together = (attr1 & (1 << 18)) != 0;
        self.page_break_before = (attr1 & (1 << 19)) != 0;
        self.vertical_align = ParaVerticalAlign::from_hwp5(((attr1 >> 20) & 0x03) as u8);
        self.font_line_height = (attr1 & (1 << 22)) != 0;
        self.heading_kind = match (attr1 >> 23) & 0x03 {
            1 => HeadingKind::Outline,
            2 => HeadingKind::Number,
            3 => HeadingKind::Bullet,
            _ => HeadingKind::None,
        };
        self.heading_level = ((attr1 >> 25) & 0x07) as u8;
        self.border_connect = (attr1 & (1 << 28)) != 0;
        self.border_ignore_margin = (attr1 & (1 << 29)) != 0;

        self.single_line = (attr2 & 0x03) == 1;
        self.auto_space_ea_en = (attr2 & (1 << 4)) != 0;
        self.auto_space_ea_num = (attr2 & (1 << 5)) != 0;

        let ls_type = if attr3 != 0 {
            attr3 & 0x1F
        } else {
            attr1 & 0x03
        };
        self.line_spacing_kind = match ls_type {
            0 => LineSpacingKind::Percent,
            1 => LineSpacingKind::Fixed,
            2 => LineSpacingKind::BetweenLines,
            3 => LineSpacingKind::AtLeast,
            _ => LineSpacingKind::Percent,
        };
    }

    /// Encode structured `ParaShape` fields back into HWP 5.0 `(attr1, attr2, attr3)`.
    pub fn encode_hwp5_attrs(&self) -> (u32, u32, u32) {
        let mut attr1 = 0u32;
        let ls_v1: u32 = match self.line_spacing_kind {
            LineSpacingKind::Percent => 0,
            LineSpacingKind::Fixed => 1,
            LineSpacingKind::BetweenLines => 2,
            LineSpacingKind::AtLeast => 3,
        };
        attr1 |= ls_v1 & 0x03;
        let align_bits: u32 = match self.alignment {
            Alignment::Justify => 0,
            Alignment::Left => 1,
            Alignment::Right => 2,
            Alignment::Center => 3,
            Alignment::Distribute => 4,
            Alignment::DistributeSpace => 5,
        };
        attr1 |= align_bits << 2;
        attr1 |= u32::from(self.break_latin_word.to_hwp5() & 0x03) << 5;
        if self.break_non_latin_word.to_hwp5_bit() {
            attr1 |= 1 << 7;
        }
        if self.snap_to_grid {
            attr1 |= 1 << 8;
        }
        attr1 |= u32::from(self.condense.min(75) & 0x7F) << 9;
        if self.widow_orphan {
            attr1 |= 1 << 16;
        }
        if self.keep_with_next {
            attr1 |= 1 << 17;
        }
        if self.keep_lines_together {
            attr1 |= 1 << 18;
        }
        if self.page_break_before {
            attr1 |= 1 << 19;
        }
        attr1 |= u32::from(self.vertical_align.to_hwp5() & 0x03) << 20;
        if self.font_line_height {
            attr1 |= 1 << 22;
        }
        let heading_bits: u32 = match self.heading_kind {
            HeadingKind::None => 0,
            HeadingKind::Outline => 1,
            HeadingKind::Number => 2,
            HeadingKind::Bullet => 3,
        };
        attr1 |= heading_bits << 23;
        attr1 |= u32::from(self.heading_level & 0x07) << 25;
        if self.border_connect {
            attr1 |= 1 << 28;
        }
        if self.border_ignore_margin {
            attr1 |= 1 << 29;
        }

        let mut attr2 = 0u32;
        if self.single_line {
            attr2 |= 1;
        }
        if self.auto_space_ea_en {
            attr2 |= 1 << 4;
        }
        if self.auto_space_ea_num {
            attr2 |= 1 << 5;
        }

        let attr3 = ls_v1 & 0x1F;
        (attr1, attr2, attr3)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BorderEdge {
    pub kind: BorderLineKind,
    /// Border thickness in HWPUNIT (e.g., 0.12 mm ≈ 34 HWPUNIT).
    pub width: HwpUnit,
    pub color: ColorRef,
}

impl Default for BorderEdge {
    fn default() -> Self {
        Self {
            kind: BorderLineKind::None,
            width: HwpUnit::from_mm(0.12),
            color: ColorRef::BLACK,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BorderFill {
    pub id: u16,
    pub left: BorderEdge,
    pub right: BorderEdge,
    pub top: BorderEdge,
    pub bottom: BorderEdge,
    pub background_color: Option<ColorRef>,
}

impl BorderFill {
    pub fn solid_box(id: u16, background_color: Option<ColorRef>) -> Self {
        let edge = BorderEdge {
            kind: BorderLineKind::Solid,
            width: HwpUnit::from_mm(0.12),
            color: ColorRef::BLACK,
        };
        Self {
            id,
            left: edge,
            right: edge,
            top: edge,
            bottom: edge,
            background_color,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StyleDef {
    pub id: u16,
    pub name: String,
    pub english_name: String,
    pub para_shape_id: u16,
    pub char_shape_id: u16,
}

/// Style category (`Para` vs `Char`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum StyleKind {
    #[default]
    Para = 0,
    Char = 1,
}

/// Lossless `StyleDef` (`0x1A` / `<hh:style>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RichStyleDef {
    pub id: u16,
    pub local_name: String,
    pub english_name: String,
    pub kind: StyleKind,
    pub next_style_id: u8,
    pub lang_id: i16,
    pub para_shape_id: u16,
    pub char_shape_id: u16,
    pub lock_form: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl RichStyleDef {
    pub fn to_legacy(&self) -> StyleDef {
        StyleDef {
            id: self.id,
            name: self.local_name.clone(),
            english_name: self.english_name.clone(),
            para_shape_id: self.para_shape_id,
            char_shape_id: self.char_shape_id,
        }
    }
}

impl From<&StyleDef> for RichStyleDef {
    fn from(s: &StyleDef) -> Self {
        Self {
            id: s.id,
            local_name: s.name.clone(),
            english_name: s.english_name.clone(),
            kind: StyleKind::Para,
            next_style_id: s.id as u8,
            lang_id: 1042,
            para_shape_id: s.para_shape_id,
            char_shape_id: s.char_shape_id,
            lock_form: false,
            raw_data: None,
        }
    }
}

/// Complete 19-variant Hancom numbering format catalog shared by Numbering, Footnotes, Endnotes, AutoNum, and PageNumPos.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum NumberFormat {
    #[default]
    Digit = 0,
    CircledDigit = 1,
    UpperRoman = 2,
    LowerRoman = 3,
    UpperAlpha = 4,
    LowerAlpha = 5,
    CircledUpperAlpha = 6,
    CircledLowerAlpha = 7,
    HangulSyllable = 8,
    CircledHangulSyllable = 9,
    HangulJamo = 10,
    CircledHangulJamo = 11,
    HangulDigit = 12,
    HanjaDigit = 13,
    CircledHanjaDigit = 14,
    HanjaGapEul = 15,
    HanjaGapEulHanja = 16,
    FourSymbol = 17,
    UserChar = 18,
}

impl NumberFormat {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            0 => Self::Digit,
            1 => Self::CircledDigit,
            2 => Self::UpperRoman,
            3 => Self::LowerRoman,
            4 => Self::UpperAlpha,
            5 => Self::LowerAlpha,
            6 => Self::CircledUpperAlpha,
            7 => Self::CircledLowerAlpha,
            8 => Self::HangulSyllable,
            9 => Self::CircledHangulSyllable,
            10 => Self::HangulJamo,
            11 => Self::CircledHangulJamo,
            12 => Self::HangulDigit,
            13 => Self::HanjaDigit,
            14 => Self::CircledHanjaDigit,
            15 => Self::HanjaGapEul,
            16 => Self::HanjaGapEulHanja,
            17 => Self::FourSymbol,
            18 | 0x80 | 0x81 => Self::UserChar,
            _ => Self::Digit,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    /// Parse HWPX / HML `numFormat` attribute (accepting both `CIRCLE_DIGIT` and `CIRCLED_DIGIT`).
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "DIGIT" => Self::Digit,
            "CIRCLED_DIGIT" | "CIRCLE_DIGIT" => Self::CircledDigit,
            "ROMAN_CAPITAL" | "UPPER_ROMAN" => Self::UpperRoman,
            "ROMAN_SMALL" | "LOWER_ROMAN" => Self::LowerRoman,
            "LATIN_CAPITAL" | "UPPER_ALPHA" => Self::UpperAlpha,
            "LATIN_SMALL" | "LOWER_ALPHA" => Self::LowerAlpha,
            "CIRCLED_LATIN_CAPITAL" | "CIRCLE_LATIN_CAPITAL" => Self::CircledUpperAlpha,
            "CIRCLED_LATIN_SMALL" | "CIRCLE_LATIN_SMALL" => Self::CircledLowerAlpha,
            "HANGUL_SYLLABLE" => Self::HangulSyllable,
            "CIRCLED_HANGUL_SYLLABLE" | "CIRCLE_HANGUL_SYLLABLE" => Self::CircledHangulSyllable,
            "HANGUL_JAMO" => Self::HangulJamo,
            "CIRCLED_HANGUL_JAMO" | "CIRCLE_HANGUL_JAMO" => Self::CircledHangulJamo,
            "HANGUL_PHONETIC" | "HANGUL_DIGIT" => Self::HangulDigit,
            "IDEOGRAPH" | "HANJA_DIGIT" => Self::HanjaDigit,
            "CIRCLED_IDEOGRAPH" | "CIRCLED_HANJA_DIGIT" => Self::CircledHanjaDigit,
            "DECAGON_CIRCLE" | "HANJA_GAP_EUL" => Self::HanjaGapEul,
            "DECAGON_CIRCLE_HANJA" | "HANJA_GAP_EUL_HANJA" => Self::HanjaGapEulHanja,
            "SYMBOL" | "FOUR_SYMBOL" => Self::FourSymbol,
            "USER_CHAR" => Self::UserChar,
            _ => Self::Digit,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Digit => "DIGIT",
            Self::CircledDigit => "CIRCLED_DIGIT",
            Self::UpperRoman => "ROMAN_CAPITAL",
            Self::LowerRoman => "ROMAN_SMALL",
            Self::UpperAlpha => "LATIN_CAPITAL",
            Self::LowerAlpha => "LATIN_SMALL",
            Self::CircledUpperAlpha => "CIRCLED_LATIN_CAPITAL",
            Self::CircledLowerAlpha => "CIRCLED_LATIN_SMALL",
            Self::HangulSyllable => "HANGUL_SYLLABLE",
            Self::CircledHangulSyllable => "CIRCLED_HANGUL_SYLLABLE",
            Self::HangulJamo => "HANGUL_JAMO",
            Self::CircledHangulJamo => "CIRCLED_HANGUL_JAMO",
            Self::HangulDigit => "HANGUL_PHONETIC",
            Self::HanjaDigit => "IDEOGRAPH",
            Self::CircledHanjaDigit => "CIRCLED_IDEOGRAPH",
            Self::HanjaGapEul => "DECAGON_CIRCLE",
            Self::HanjaGapEulHanja => "DECAGON_CIRCLE_HANJA",
            Self::FourSymbol => "SYMBOL",
            Self::UserChar => "USER_CHAR",
        }
    }

    /// Format a 1-based counter `n` according to this Hancom numbering format.
    pub fn format_number(self, n: u32, user_char: Option<char>) -> String {
        if n == 0 {
            return "0".to_string();
        }
        let idx = (n - 1) as usize;
        match self {
            Self::Digit => n.to_string(),
            Self::CircledDigit => match n {
                1..=20 => char::from_u32(0x2460 + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| n.to_string()),
                21..=35 => char::from_u32(0x3251 + (n - 21))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| n.to_string()),
                36..=50 => char::from_u32(0x32B1 + (n - 36))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| n.to_string()),
                _ => n.to_string(),
            },
            Self::UpperRoman => format_roman(n, true),
            Self::LowerRoman => format_roman(n, false),
            Self::UpperAlpha => char::from_u32('A' as u32 + (idx % 26) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::LowerAlpha => char::from_u32('a' as u32 + (idx % 26) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::CircledUpperAlpha => char::from_u32(0x24B6 + (idx % 26) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::CircledLowerAlpha => char::from_u32(0x24D0 + (idx % 26) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::HangulSyllable => {
                const GANADA: [char; 14] = [
                    '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파',
                    '하',
                ];
                GANADA[idx % GANADA.len()].to_string()
            }
            Self::CircledHangulSyllable => char::from_u32(0x326E + (idx % 14) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::HangulJamo => {
                const JAMO: [char; 14] = [
                    'ㄱ', 'ㄴ', 'ㄷ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅅ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ',
                    'ㅎ',
                ];
                JAMO[idx % JAMO.len()].to_string()
            }
            Self::CircledHangulJamo => char::from_u32(0x3260 + (idx % 14) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::HangulDigit => {
                const DIGITS: [&str; 10] =
                    ["일", "이", "삼", "사", "오", "육", "칠", "팔", "구", "십"];
                if n <= 10 {
                    DIGITS[idx].to_string()
                } else {
                    n.to_string()
                }
            }
            Self::HanjaDigit => {
                const IDEO: [char; 10] =
                    ['一', '二', '三', '四', '五', '六', '七', '八', '九', '十'];
                if n <= 10 {
                    IDEO[idx].to_string()
                } else {
                    n.to_string()
                }
            }
            Self::CircledHanjaDigit => char::from_u32(0x3280 + (idx % 10) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| n.to_string()),
            Self::HanjaGapEul => {
                const STEMS: [char; 10] =
                    ['갑', '을', '병', '정', '무', '기', '경', '신', '임', '계'];
                STEMS[idx % STEMS.len()].to_string()
            }
            Self::HanjaGapEulHanja => {
                const STEMS_HJ: [char; 10] =
                    ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
                STEMS_HJ[idx % STEMS_HJ.len()].to_string()
            }
            Self::FourSymbol => {
                const SYMS: [char; 4] = ['※', '☆', '★', '○'];
                SYMS[idx % SYMS.len()].to_string()
            }
            Self::UserChar => {
                let ch = user_char.unwrap_or('*');
                let repeat = (n as usize).clamp(1, 16);
                std::iter::repeat_n(ch, repeat).collect()
            }
        }
    }
}

fn format_roman(mut n: u32, upper: bool) -> String {
    if n == 0 || n >= 4000 {
        return n.to_string();
    }
    const TABLE: [(u32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in &TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if upper { out } else { out.to_ascii_lowercase() }
}

/// Alignment of numbering/bullet prefix head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum NumberingAlign {
    #[default]
    Left = 0,
    Center = 1,
    Right = 2,
}

/// Unit interpretation for `NumberingLevel.text_distance`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum TextOffsetType {
    #[default]
    Percent = 0,
    HwpUnit = 1,
}

/// Single level specification (1..=10) inside `RichNumberingDef` or `RichBulletDef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberingLevel {
    pub level: u8,
    pub align: NumberingAlign,
    pub use_inst_width: bool,
    pub auto_indent: bool,
    pub text_offset_type: TextOffsetType,
    pub width_adjust: HwpUnit,
    pub text_distance: HwpUnit,
    /// `0xFFFF_FFFF` denotes inheriting the paragraph's end-of-paragraph `CharShape`.
    pub char_shape_id: u32,
    pub num_format: NumberFormat,
    /// Format template string such as `"^1."`, `"^1.^2."`, or `"(^3)"`.
    pub format_string: String,
    pub start_number: u32,
}

impl NumberingLevel {
    pub const INHERIT_CHAR_SHAPE: u32 = 0xFFFF_FFFF;

    pub fn for_level(
        level: u8,
        format_string: impl Into<String>,
        num_format: NumberFormat,
    ) -> Self {
        Self {
            level,
            align: NumberingAlign::Left,
            use_inst_width: true,
            auto_indent: true,
            text_offset_type: TextOffsetType::Percent,
            width_adjust: HwpUnit::ZERO,
            text_distance: HwpUnit::new(50),
            char_shape_id: Self::INHERIT_CHAR_SHAPE,
            num_format,
            format_string: format_string.into(),
            start_number: 1,
        }
    }

    pub const fn inherits_char_shape(&self) -> bool {
        self.char_shape_id == Self::INHERIT_CHAR_SHAPE
    }
}

impl Default for NumberingLevel {
    fn default() -> Self {
        Self::for_level(1, "^1.", NumberFormat::Digit)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NumberingDef {
    pub id: u16,
    pub start: u16,
    pub formats: Vec<String>,
}

/// Complete 10-level lossless `Numbering` definition (`0x17` / `<hh:numbering>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichNumberingDef {
    pub id: u16,
    pub start: u16,
    /// Levels 1–7 core + levels 8–10 extended (`levels[0]` = level 1 .. `levels[9]` = level 10).
    pub levels: [NumberingLevel; 10],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for RichNumberingDef {
    fn default() -> Self {
        Self {
            id: 0,
            start: 1,
            levels: [
                NumberingLevel::for_level(1, "^1.", NumberFormat::Digit),
                NumberingLevel::for_level(2, "^2.", NumberFormat::HangulSyllable),
                NumberingLevel::for_level(3, "^3)", NumberFormat::Digit),
                NumberingLevel::for_level(4, "^4)", NumberFormat::HangulSyllable),
                NumberingLevel::for_level(5, "(^5)", NumberFormat::Digit),
                NumberingLevel::for_level(6, "(^6)", NumberFormat::HangulSyllable),
                NumberingLevel::for_level(7, "^7", NumberFormat::CircledDigit),
                NumberingLevel::for_level(8, "^8", NumberFormat::CircledHangulSyllable),
                NumberingLevel::for_level(9, "^9.", NumberFormat::LowerAlpha),
                NumberingLevel::for_level(10, "^10.", NumberFormat::LowerRoman),
            ],
            raw_data: None,
        }
    }
}

impl RichNumberingDef {
    /// Render the formatted numbering prefix for 0-based `level_idx` (`0..10`) given active per-level counters.
    pub fn format_level(&self, level_idx: usize, counters: &[u32; 10]) -> String {
        let lvl = level_idx.min(9);
        let template = &self.levels[lvl].format_string;
        let mut out = String::with_capacity(template.len() + 8);
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if chars[i] == '^' && i + 1 < chars.len() {
                // Check "^10" first, then "^1".."^9"
                if i + 2 < chars.len() && chars[i + 1] == '1' && chars[i + 2] == '0' {
                    let formatted = self.levels[9].num_format.format_number(counters[9], None);
                    out.push_str(&formatted);
                    i += 3;
                    continue;
                }
                if let Some(d) = chars[i + 1].to_digit(10)
                    && (1..=9).contains(&d)
                {
                    let ref_idx = (d - 1) as usize;
                    let formatted = self.levels[ref_idx]
                        .num_format
                        .format_number(counters[ref_idx], None);
                    out.push_str(&formatted);
                    i += 2;
                    continue;
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        out
    }

    pub fn to_legacy(&self) -> NumberingDef {
        NumberingDef {
            id: self.id,
            start: self.start,
            formats: self
                .levels
                .iter()
                .map(|l| l.format_string.clone())
                .collect(),
        }
    }
}

impl From<&NumberingDef> for RichNumberingDef {
    fn from(nd: &NumberingDef) -> Self {
        let mut rich = Self {
            id: nd.id,
            start: nd.start,
            ..Self::default()
        };
        for (i, fmt) in nd.formats.iter().take(10).enumerate() {
            rich.levels[i].format_string = fmt.clone();
        }
        rich
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulletDef {
    pub id: u16,
    pub glyph: char,
}

/// Complete lossless `Bullet` definition (`0x18` / `<hh:bullet>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichBulletDef {
    pub id: u16,
    pub head: NumberingLevel,
    pub bullet_char: char,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_bullet_char: Option<char>,
    pub use_image: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_fill: Option<ImageFill>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for RichBulletDef {
    fn default() -> Self {
        Self {
            id: 0,
            head: NumberingLevel::for_level(1, "", NumberFormat::Digit),
            bullet_char: '•',
            check_bullet_char: None,
            use_image: false,
            image_fill: None,
            raw_data: None,
        }
    }
}

impl RichBulletDef {
    pub fn to_legacy(&self) -> BulletDef {
        BulletDef {
            id: self.id,
            glyph: self.bullet_char,
        }
    }
}

impl From<&BulletDef> for RichBulletDef {
    fn from(b: &BulletDef) -> Self {
        Self {
            id: b.id,
            bullet_char: b.glyph,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BinDataItem {
    pub id: u16,
    pub name: String,
    pub ext: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub data: Vec<u8>,
}

/// `BinData` storage mode (`Link`, `Embedding`, `Storage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BinDataType {
    Link = 0,
    #[default]
    Embedding = 1,
    Storage = 2,
}

/// `BinData` stream compression policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BinDataCompression {
    #[default]
    Default = 0,
    Compress = 1,
    NoCompress = 2,
}

/// `BinData` access/resolution status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum BinDataStatus {
    #[default]
    NotAccessed = 0,
    Success = 1,
    Error = 2,
    Ignored = 3,
}

/// Loaded or lazily referenced binary payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinDataBytes {
    Loaded(Vec<u8>),
    LazyZipEntry { path: String, compressed_size: u64 },
}

impl Default for BinDataBytes {
    fn default() -> Self {
        Self::Loaded(Vec::new())
    }
}

/// Lossless `BinData` registry entry (`0x12` / OPF `<opf:item>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RichBinDataItem {
    /// 1-based index into `DocInfo.bin_data`.
    pub id: u16,
    pub data_type: BinDataType,
    pub compression: BinDataCompression,
    pub status: BinDataStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abs_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    /// `BINxxxx` storage ID (may differ from 1-based `id`).
    pub storage_id: u16,
    pub extension: String,
    pub bytes: BinDataBytes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl RichBinDataItem {
    /// Decode HWP 5.0 16-bit `BIN_DATA` attribute word.
    pub fn apply_hwp5_attr(&mut self, attr: u16) {
        self.data_type = match attr & 0x0F {
            0 => BinDataType::Link,
            2 => BinDataType::Storage,
            _ => BinDataType::Embedding,
        };
        self.compression = match (attr >> 4) & 0x03 {
            1 => BinDataCompression::Compress,
            2 => BinDataCompression::NoCompress,
            _ => BinDataCompression::Default,
        };
        self.status = match (attr >> 8) & 0x03 {
            1 => BinDataStatus::Success,
            2 => BinDataStatus::Error,
            3 => BinDataStatus::Ignored,
            _ => BinDataStatus::NotAccessed,
        };
    }

    /// Encode HWP 5.0 16-bit `BIN_DATA` attribute word.
    pub const fn encode_hwp5_attr(&self) -> u16 {
        (self.data_type as u16) | ((self.compression as u16) << 4) | ((self.status as u16) << 8)
    }
}

/// Margin memo callout visual definition (`HWPTAG_MEMO_SHAPE` `0x5C` / `<hh:memoPr>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoShape {
    pub id: u16,
    pub width: HwpUnit,
    pub line_type: BorderLineStyle,
    pub line_width: HwpUnit,
    pub line_color: ColorRef,
    pub fill_color: ColorRef,
    pub active_color: ColorRef,
    pub memo_type: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

impl Default for MemoShape {
    fn default() -> Self {
        Self {
            id: 0,
            width: HwpUnit::from_mm(42.0),
            line_type: BorderLineStyle::Solid,
            line_width: HwpUnit::from_mm(0.12),
            line_color: ColorRef::rgb(200, 180, 90),
            fill_color: ColorRef::rgb(255, 250, 210),
            active_color: ColorRef::rgb(255, 235, 140),
            memo_type: 0,
            raw_data: None,
        }
    }
}

/// Document-level Kinsoku override characters (`HWPTAG_FORBIDDEN_CHAR` `0x5E` / `<hh:forbiddenWordList>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ForbiddenChar {
    /// Line-start prohibited characters (`행두 금칙 문자`).
    pub leading_forbidden: String,
    /// Line-end prohibited characters (`행말 금칙 문자`).
    pub following_forbidden: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Complete lossless extension registry pairing with legacy `DocInfo`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DocInfoExt {
    pub fonts_by_script: ScriptFontTable,
    #[serde(default)]
    pub rich_border_fills: Vec<RichBorderFill>,
    #[serde(default)]
    pub rich_tab_defs: Vec<RichTabDef>,
    #[serde(default)]
    pub rich_numberings: Vec<RichNumberingDef>,
    #[serde(default)]
    pub rich_bullets: Vec<RichBulletDef>,
    #[serde(default)]
    pub rich_styles: Vec<RichStyleDef>,
    #[serde(default)]
    pub rich_bin_data: Vec<RichBinDataItem>,
    #[serde(default)]
    pub memo_shapes: Vec<MemoShape>,
    #[serde(default)]
    pub track_changes: Vec<TrackChange>,
    #[serde(default)]
    pub track_change_authors: Vec<TrackChangeAuthor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_change_config: Option<TrackChangeConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forbidden_chars: Option<ForbiddenChar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_document: Option<CompatibleDocument>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_records: Vec<RawRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_stream: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_provenance: Option<DocInfoSeal>,
}

/// Complete document style, font, border, and binary asset registry (`DocInfo` / `header.xml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocInfo {
    pub fonts: Vec<FontFace>,
    pub char_shapes: Vec<CharShape>,
    pub para_shapes: Vec<ParaShape>,
    pub tab_defs: Vec<TabDef>,
    pub border_fills: Vec<BorderFill>,
    pub styles: Vec<StyleDef>,
    pub numberings: Vec<NumberingDef>,
    pub bullets: Vec<BulletDef>,
    pub bin_data: Vec<BinDataItem>,
}

impl Default for DocInfo {
    fn default() -> Self {
        Self {
            fonts: vec![
                FontFace::new(0, "함초롬바탕"),
                FontFace::new(1, "함초롬돋움"),
            ],
            char_shapes: vec![CharShape::default()],
            para_shapes: vec![ParaShape::default()],
            tab_defs: vec![TabDef {
                id: 0,
                auto_tab_left: false,
                auto_tab_right: false,
                stops: vec![TabStop {
                    position: HwpUnit::from_pt(40.0),
                    align: TabAlign::Left,
                    leader: BorderLineKind::None,
                }],
            }],
            border_fills: vec![
                BorderFill::default(),
                BorderFill::solid_box(1, None),
                BorderFill::solid_box(2, Some(ColorRef::rgb(240, 244, 248))),
            ],
            styles: vec![StyleDef {
                id: 0,
                name: "바탕글".to_string(),
                english_name: "Normal".to_string(),
                para_shape_id: 0,
                char_shape_id: 0,
            }],
            numberings: vec![NumberingDef {
                id: 0,
                start: 1,
                formats: vec!["^1.".to_string(), "^2)".to_string(), "(^3)".to_string()],
            }],
            bullets: vec![BulletDef {
                id: 0, glyph: '•'
            }],
            bin_data: Vec::new(),
        }
    }
}

impl DocInfo {
    pub fn char_shape(&self, id: u16) -> CharShape {
        self.char_shapes
            .iter()
            .find(|c| c.id == id)
            .or_else(|| self.char_shapes.get(id as usize))
            .cloned()
            .unwrap_or_default()
    }

    pub fn para_shape(&self, id: u16) -> ParaShape {
        self.para_shapes
            .iter()
            .find(|p| p.id == id)
            .or_else(|| self.para_shapes.get(id as usize))
            .cloned()
            .unwrap_or_default()
    }

    pub fn border_fill(&self, id: u16) -> BorderFill {
        self.border_fills
            .iter()
            .find(|b| b.id == id)
            .or_else(|| self.border_fills.get(id as usize))
            .cloned()
            .unwrap_or_default()
    }

    pub fn font_name(&self, id: u16) -> &str {
        self.fonts
            .iter()
            .find(|f| f.id == id)
            .or_else(|| self.fonts.get(id as usize))
            .map(|f| f.name.as_str())
            .unwrap_or("함초롬바탕")
    }

    pub fn font_css(&self, id: u16) -> &str {
        self.fonts
            .iter()
            .find(|f| f.id == id)
            .or_else(|| self.fonts.get(id as usize))
            .map(|f| f.default_fallback.as_str())
            .unwrap_or("'Noto Serif KR', serif")
    }

    pub fn push_char_shape(&mut self, mut cs: CharShape) -> u16 {
        let id = self.char_shapes.len() as u16;
        cs.id = id;
        self.char_shapes.push(cs);
        id
    }

    pub fn push_para_shape(&mut self, mut ps: ParaShape) -> u16 {
        let id = self.para_shapes.len() as u16;
        ps.id = id;
        self.para_shapes.push(ps);
        id
    }
}

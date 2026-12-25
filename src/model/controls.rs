//! Complete Inline Controls, Semantics, Parameter Sets, RangeTags, and HWP 5.0 CtrlID Catalog.

use crate::model::docinfo::NumberFormat;
use crate::model::paragraph::{FieldControl, FieldKind, Paragraph};
use crate::model::preservation::RawRecord;
use crate::model::section::{ApplyPageTarget, ColDef, PageHidingFlags, RichHeaderFooter};
use crate::model::shapes::RichShapeObject;
use crate::model::table::RichTable;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};

// ── Complete 32 HWP 5.0 Inline Control Character Codes (`0x0000..=0x001F`) ──

pub const CTRL_CHAR_UNUSABLE: u16 = 0;
pub const CTRL_CHAR_RESERVED_EXT_1: u16 = 1;
pub const CTRL_CHAR_SEC_COL_DEF: u16 = 2;
pub const CTRL_CHAR_FIELD_BEGIN: u16 = 3;
pub const CTRL_CHAR_FIELD_END: u16 = 4;
pub const CTRL_CHAR_RESERVED_INLINE_5: u16 = 5;
pub const CTRL_CHAR_RESERVED_INLINE_6: u16 = 6;
pub const CTRL_CHAR_RESERVED_INLINE_7: u16 = 7;
pub const CTRL_CHAR_TITLE_MARK: u16 = 8;
pub const CTRL_CHAR_TAB: u16 = 9;
pub const CTRL_CHAR_LINE_BREAK: u16 = 10;
pub const CTRL_CHAR_DRAWING_TABLE: u16 = 11;
pub const CTRL_CHAR_RESERVED_EXT_12: u16 = 12;
pub const CTRL_CHAR_PARA_BREAK: u16 = 13;
pub const CTRL_CHAR_RESERVED_EXT_14: u16 = 14;
pub const CTRL_CHAR_HIDDEN_COMMENT: u16 = 15;
pub const CTRL_CHAR_HEADER_FOOTER: u16 = 16;
pub const CTRL_CHAR_FOOTNOTE_ENDNOTE: u16 = 17;
pub const CTRL_CHAR_AUTO_NUMBER: u16 = 18;
pub const CTRL_CHAR_RESERVED_INLINE_19: u16 = 19;
pub const CTRL_CHAR_RESERVED_INLINE_20: u16 = 20;
pub const CTRL_CHAR_PAGE_CTRL: u16 = 21;
pub const CTRL_CHAR_BOOKMARK_INDEX: u16 = 22;
pub const CTRL_CHAR_DUTMAL_OVERLAP: u16 = 23;
pub const CTRL_CHAR_HYPHEN: u16 = 24;
pub const CTRL_CHAR_NB_SPACE: u16 = 30;
pub const CTRL_CHAR_FW_SPACE: u16 = 31;

/// Returns `true` if `code` is an 8-WCHAR (16-byte) HWP 5.0 extended control character.
pub const fn is_extended_ctrl_char(code: u16) -> bool {
    matches!(code, 1..=3 | 11 | 12 | 14..=18 | 21..=23)
}

/// Returns `true` if `code` is an 8-WCHAR (16-byte) HWP 5.0 inline control character.
pub const fn is_inline_ctrl_char(code: u16) -> bool {
    matches!(code, 4..=9 | 19 | 20)
}

/// Number of UTF-16LE code units occupied by `code` on the HWP 5.0 `PARA_TEXT` wire.
pub const fn ctrl_char_wire_units(code: u16) -> usize {
    if is_extended_ctrl_char(code) || is_inline_ctrl_char(code) {
        8
    } else {
        1
    }
}

/// Recompute `PARA_HEADER.control_mask` as the bitwise OR of `1 << code` for every
/// control code `0..32` emitted in `PARA_TEXT` (including `FIELD_END` bit 4, `TAB` bit 9, `LINE_BREAK` bit 10).
pub fn compute_control_mask(codes: impl IntoIterator<Item = u16>) -> u32 {
    let mut mask = 0u32;
    for code in codes {
        if code < 32 {
            mask |= 1u32 << code;
        }
    }
    mask
}

// ── Complete 4-Byte HWP 5.0 `CtrlID` Inventory (logical ASCII order) ────────

pub const CTRL_ID_SECD: [u8; 4] = *b"secd";
pub const CTRL_ID_COLD: [u8; 4] = *b"cold";
pub const CTRL_ID_HEAD: [u8; 4] = *b"head";
pub const CTRL_ID_FOOT: [u8; 4] = *b"foot";
pub const CTRL_ID_FN: [u8; 4] = *b"fn  ";
pub const CTRL_ID_EN: [u8; 4] = *b"en  ";
pub const CTRL_ID_ATNO: [u8; 4] = *b"atno";
pub const CTRL_ID_NWNO: [u8; 4] = *b"nwno";
pub const CTRL_ID_PGNP: [u8; 4] = *b"pgnp";
pub const CTRL_ID_PGCT: [u8; 4] = *b"pgct";
pub const CTRL_ID_PGHD: [u8; 4] = *b"pghd";
pub const CTRL_ID_BOKM: [u8; 4] = *b"bokm";
pub const CTRL_ID_IDXM: [u8; 4] = *b"idxm";
pub const CTRL_ID_TCMT: [u8; 4] = *b"tcmt";
pub const CTRL_ID_TDUT: [u8; 4] = *b"tdut";
pub const CTRL_ID_TCPS: [u8; 4] = *b"tcps";
pub const CTRL_ID_MTIT: [u8; 4] = *b"Mtit";
pub const CTRL_ID_MIGN: [u8; 4] = *b"Mign";

pub const CTRL_ID_TBL: [u8; 4] = *b"tbl ";
pub const CTRL_ID_EQED: [u8; 4] = *b"eqed";
pub const CTRL_ID_GSO: [u8; 4] = *b"gso ";
pub const CTRL_ID_FORM: [u8; 4] = *b"form";
pub const CTRL_ID_VID: [u8; 4] = *b"vid ";

pub const CTRL_ID_PIC: [u8; 4] = *b"$pic";
pub const CTRL_ID_OLE: [u8; 4] = *b"$ole";
pub const CTRL_ID_REC: [u8; 4] = *b"$rec";
pub const CTRL_ID_LIN: [u8; 4] = *b"$lin";
pub const CTRL_ID_ELL: [u8; 4] = *b"$ell";
pub const CTRL_ID_ARC: [u8; 4] = *b"$arc";
pub const CTRL_ID_POL: [u8; 4] = *b"$pol";
pub const CTRL_ID_CUR: [u8; 4] = *b"$cur";
pub const CTRL_ID_CON: [u8; 4] = *b"$con";
pub const CTRL_ID_COL: [u8; 4] = *b"$col";
pub const CTRL_ID_TAT: [u8; 4] = *b"$tat";
pub const CTRL_ID_UNK_SHAPE: [u8; 4] = *b"$unk";

pub const CTRL_ID_FLD_CLK: [u8; 4] = *b"%clk";
pub const CTRL_ID_FLD_HLK: [u8; 4] = *b"%hlk";
pub const CTRL_ID_FLD_BMK: [u8; 4] = *b"%bmk";
pub const CTRL_ID_FLD_DTE: [u8; 4] = *b"%dte";
pub const CTRL_ID_FLD_DDT: [u8; 4] = *b"%ddt";
pub const CTRL_ID_FLD_PAT: [u8; 4] = *b"%pat";
pub const CTRL_ID_FLD_MMG: [u8; 4] = *b"%mmg";
pub const CTRL_ID_FLD_XRF: [u8; 4] = *b"%xrf";
pub const CTRL_ID_FLD_FMU: [u8; 4] = *b"%fmu";
pub const CTRL_ID_FLD_SMR: [u8; 4] = *b"%smr";
pub const CTRL_ID_FLD_USR: [u8; 4] = *b"%usr";
pub const CTRL_ID_FLD_MEMO: [u8; 4] = *b"%%me";
pub const CTRL_ID_FLD_CPR: [u8; 4] = *b"%cpr";
pub const CTRL_ID_FLD_TOC: [u8; 4] = *b"%toc";
pub const CTRL_ID_FLD_PROOF_DEL: [u8; 4] = *b"%%*d";
pub const CTRL_ID_FLD_PROOF_CHG: [u8; 4] = *b"%%*c";
pub const CTRL_ID_FLD_UNK: [u8; 4] = *b"%unk";

/// Encode logical 4-byte ASCII `CtrlID` (e.g. `b"tbl "`) into HWP 5.0 LE wire order (`b" lbt"`).
pub const fn ctrl_id_to_wire(id: [u8; 4]) -> [u8; 4] {
    [id[3], id[2], id[1], id[0]]
}

/// Decode HWP 5.0 LE wire bytes (`b" lbt"`) into logical 4-byte ASCII `CtrlID` (`b"tbl "`).
pub const fn ctrl_id_from_wire(wire: [u8; 4]) -> [u8; 4] {
    [wire[3], wire[2], wire[1], wire[0]]
}

/// Ruby / Dutmal (`덧말`) placement relative to main text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum RubyPosition {
    #[default]
    Top = 0,
    Bottom = 1,
    Center = 2,
}

/// Ruby / Dutmal alignment inside the max-width box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum RubyAlign {
    Justify = 0,
    Left = 1,
    Right = 2,
    #[default]
    Center = 3,
    Distribute = 4,
    Divide = 5,
}

/// Ruby / Dutmal annotation (`tdut` / `<hp:dutmal>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RubyText {
    pub main_text: String,
    pub ruby_text: String,
    pub pos_type: RubyPosition,
    pub align: RubyAlign,
    /// Ruby size ratio percentage relative to main text (default `50`).
    pub sz_ratio: u8,
    pub option: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_id_ref: Option<u16>,
}

/// Hancom Korean alias for `RubyText`.
pub type Dutmal = RubyText;

impl Default for RubyText {
    fn default() -> Self {
        Self {
            main_text: String::new(),
            ruby_text: String::new(),
            pos_type: RubyPosition::Top,
            align: RubyAlign::Center,
            sz_ratio: 50,
            option: 0,
            style_id_ref: None,
        }
    }
}

/// Border shape enclosing overlapped characters (`글자 겹침`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CharOverlapBorder {
    #[default]
    None,
    Circle,
    Square,
    Triangle,
    Diamond,
    InverseTriangle,
    Pentagon,
    Hexagon,
}

/// Character overlap / compose control (`tcps` / `<hp:compose>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CharOverlap {
    pub chars: String,
    pub border_type: CharOverlapBorder,
    /// Relative inner character size percentage.
    pub inner_char_size: i16,
    /// Border expansion percentage.
    pub expansion: i16,
    #[serde(default)]
    pub char_shape_ids: Vec<u16>,
}

/// Complete Hancom field taxonomy (covering Date, Formula, ClickHere, Hyperlink, Bookmark, Summary, CrossRef, MailMerge, Bibliography, Index, Memo, TOC, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RichFieldKind {
    ClickHere,
    Hyperlink,
    Bookmark,
    Date,
    DocDate,
    Path,
    MailMerge,
    CrossRef,
    Formula,
    Summary,
    UserInfo,
    Memo,
    PrivateInfoSecurity,
    TableOfContents,
    Bibliography,
    Index,
    ProofreadDelete,
    ProofreadSimpleChange,
    PageNum,
    Unknown(String),
}

impl RichFieldKind {
    /// Decode HWP 5.0 4-byte logical `CtrlID` into `RichFieldKind`.
    pub fn from_ctrl_id(ctrl_id: [u8; 4]) -> Self {
        match ctrl_id {
            CTRL_ID_FLD_CLK => Self::ClickHere,
            CTRL_ID_FLD_HLK => Self::Hyperlink,
            CTRL_ID_FLD_BMK => Self::Bookmark,
            CTRL_ID_FLD_DTE => Self::Date,
            CTRL_ID_FLD_DDT => Self::DocDate,
            CTRL_ID_FLD_PAT => Self::Path,
            CTRL_ID_FLD_MMG => Self::MailMerge,
            CTRL_ID_FLD_XRF => Self::CrossRef,
            CTRL_ID_FLD_FMU => Self::Formula,
            CTRL_ID_FLD_SMR => Self::Summary,
            CTRL_ID_FLD_USR => Self::UserInfo,
            CTRL_ID_FLD_MEMO => Self::Memo,
            CTRL_ID_FLD_CPR => Self::PrivateInfoSecurity,
            CTRL_ID_FLD_TOC => Self::TableOfContents,
            CTRL_ID_FLD_PROOF_DEL => Self::ProofreadDelete,
            CTRL_ID_FLD_PROOF_CHG => Self::ProofreadSimpleChange,
            other => Self::Unknown(String::from_utf8_lossy(&other).into_owned()),
        }
    }

    /// Encode to canonical HWP 5.0 4-byte logical `CtrlID`.
    pub fn to_ctrl_id(&self) -> [u8; 4] {
        match self {
            Self::ClickHere => CTRL_ID_FLD_CLK,
            Self::Hyperlink => CTRL_ID_FLD_HLK,
            Self::Bookmark => CTRL_ID_FLD_BMK,
            Self::Date => CTRL_ID_FLD_DTE,
            Self::DocDate => CTRL_ID_FLD_DDT,
            Self::Path => CTRL_ID_FLD_PAT,
            Self::MailMerge => CTRL_ID_FLD_MMG,
            Self::CrossRef => CTRL_ID_FLD_XRF,
            Self::Formula => CTRL_ID_FLD_FMU,
            Self::Summary => CTRL_ID_FLD_SMR,
            Self::UserInfo => CTRL_ID_FLD_USR,
            Self::Memo => CTRL_ID_FLD_MEMO,
            Self::PrivateInfoSecurity => CTRL_ID_FLD_CPR,
            Self::TableOfContents => CTRL_ID_FLD_TOC,
            Self::ProofreadDelete => CTRL_ID_FLD_PROOF_DEL,
            Self::ProofreadSimpleChange => CTRL_ID_FLD_PROOF_CHG,
            Self::Bibliography | Self::Index | Self::PageNum | Self::Unknown(_) => CTRL_ID_FLD_UNK,
        }
    }

    /// Parse HWPX `<hp:fieldBegin type="...">`.
    pub fn from_hwpx_type(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "CLICK_HERE" => Self::ClickHere,
            "HYPERLINK" => Self::Hyperlink,
            "BOOKMARK" => Self::Bookmark,
            "DATE" => Self::Date,
            "DOC_DATE" => Self::DocDate,
            "PATH" => Self::Path,
            "MAILMERGE" | "MAIL_MERGE" => Self::MailMerge,
            "CROSSREF" | "CROSS_REF" => Self::CrossRef,
            "FORMULA" => Self::Formula,
            "SUMMARY" => Self::Summary,
            "USER_INFO" => Self::UserInfo,
            "MEMO" => Self::Memo,
            "PRIVATE_INFO_SECURITY" => Self::PrivateInfoSecurity,
            "TABLE_OF_CONTENTS" | "TOC" => Self::TableOfContents,
            "BIBLIOGRAPHY" => Self::Bibliography,
            "INDEX" => Self::Index,
            "PAGE_NUM" => Self::PageNum,
            other => Self::Unknown(other.to_string()),
        }
    }

    pub fn to_legacy_kind(&self) -> FieldKind {
        match self {
            Self::ClickHere => FieldKind::ClickHere,
            Self::Hyperlink => FieldKind::Hyperlink,
            Self::Bookmark => FieldKind::Bookmark,
            Self::Formula => FieldKind::Formula,
            Self::Date | Self::DocDate => FieldKind::Date,
            Self::PageNum => FieldKind::PageNum,
            Self::Path => FieldKind::Unknown("PATH".to_string()),
            Self::MailMerge => FieldKind::Unknown("MAIL_MERGE".to_string()),
            Self::CrossRef => FieldKind::Unknown("CROSS_REF".to_string()),
            Self::Summary => FieldKind::Unknown("SUMMARY".to_string()),
            Self::UserInfo => FieldKind::Unknown("USER_INFO".to_string()),
            Self::Memo => FieldKind::Unknown("MEMO".to_string()),
            Self::PrivateInfoSecurity => FieldKind::Unknown("PRIVATE_INFO_SECURITY".to_string()),
            Self::TableOfContents => FieldKind::Unknown("TOC".to_string()),
            Self::Bibliography => FieldKind::Unknown("BIBLIOGRAPHY".to_string()),
            Self::Index => FieldKind::Unknown("INDEX".to_string()),
            Self::ProofreadDelete => FieldKind::Unknown("PROOFREAD_DELETE".to_string()),
            Self::ProofreadSimpleChange => FieldKind::Unknown("PROOFREAD_CHANGE".to_string()),
            Self::Unknown(s) => FieldKind::Unknown(s.clone()),
        }
    }
}

impl From<&FieldKind> for RichFieldKind {
    fn from(k: &FieldKind) -> Self {
        match k {
            FieldKind::ClickHere => Self::ClickHere,
            FieldKind::Hyperlink => Self::Hyperlink,
            FieldKind::Bookmark => Self::Bookmark,
            FieldKind::Formula => Self::Formula,
            FieldKind::Date => Self::Date,
            FieldKind::PageNum => Self::PageNum,
            FieldKind::Unknown(s) => Self::from_hwpx_type(s),
        }
    }
}

/// Typed value inside HWP 5.0 `CTRL_DATA` (`0x57`) / HWPX `<hp:parameters>` parameter sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParameterValue {
    Null,
    BStr(String),
    Int8(i8),
    Int16(i16),
    Int32(i32),
    UInt8(u8),
    UInt16(u16),
    UInt32(u32),
    Bool(bool),
    Binary(Vec<u8>),
    Array(Vec<ParameterValue>),
    Set(ParameterList),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParameterItem {
    pub item_id: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub value: ParameterValue,
}

/// Hancom `ParameterSet` / `ParameterList` (`CTRL_DATA` `0x57` / `<hp:parameters>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ParameterList {
    pub set_id: u16,
    pub items: Vec<ParameterItem>,
}

impl ParameterList {
    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.items.iter().find_map(|item| {
            if item.name.as_deref() == Some(name)
                && let ParameterValue::BStr(s) = &item.value
            {
                return Some(s.as_str());
            }
            None
        })
    }

    pub fn get_by_id(&self, item_id: u16) -> Option<&ParameterValue> {
        self.items
            .iter()
            .find(|item| item.item_id == item_id)
            .map(|item| &item.value)
    }
}

/// Lossless field control (`%clk`, `%hlk`, `%dte`, `%%me`, etc. / `<hp:fieldBegin>`..`<hp:fieldEnd>`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RichFieldControl {
    pub kind: RichFieldKind,
    pub name: String,
    pub command: String,
    pub instruction: String,
    pub text: String,
    pub properties: u32,
    pub extra_properties: u32,
    pub field_id: u32,
    pub ctrl_id: [u8; 4],
    pub instance_id: u32,
    /// Trailing 4-byte `memo_index` on HWP 5.0 field headers.
    pub memo_index: u32,
    pub editable: bool,
    /// `dirty == false` on ClickHere fields suppresses placeholder guide text in `RenderProfile::Print`.
    pub dirty: bool,
    pub guide_residue: bool,
    #[serde(default)]
    pub parameters: ParameterList,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memo_paragraphs: Vec<Paragraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_parameters_xml: Option<String>,
}

impl Default for RichFieldControl {
    fn default() -> Self {
        Self {
            kind: RichFieldKind::ClickHere,
            name: String::new(),
            command: String::new(),
            instruction: String::new(),
            text: String::new(),
            properties: 0,
            extra_properties: 0,
            field_id: 0,
            ctrl_id: CTRL_ID_FLD_CLK,
            instance_id: 0,
            memo_index: 0,
            editable: true,
            dirty: false,
            guide_residue: false,
            parameters: ParameterList::default(),
            memo_paragraphs: Vec::new(),
            raw_parameters_xml: None,
        }
    }
}

impl RichFieldControl {
    pub fn to_legacy(&self) -> FieldControl {
        FieldControl {
            kind: self.kind.to_legacy_kind(),
            name: self.name.clone(),
            command: self.command.clone(),
            instruction: self.instruction.clone(),
            text: self.text.clone(),
        }
    }
}

impl From<&FieldControl> for RichFieldControl {
    fn from(f: &FieldControl) -> Self {
        let kind = RichFieldKind::from(&f.kind);
        let ctrl_id = kind.to_ctrl_id();
        Self {
            kind,
            name: f.name.clone(),
            command: f.command.clone(),
            instruction: f.instruction.clone(),
            text: f.text.clone(),
            ctrl_id,
            dirty: !f.text.is_empty(),
            ..Self::default()
        }
    }
}

/// Matched field span inside a paragraph (`fieldBegin`..`fieldEnd`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FieldRange {
    pub begin_id: u32,
    pub start_pos: u32,
    pub end_pos: u32,
    pub field: RichFieldControl,
}

/// Unmatched `fieldEnd` marker retained for lossless round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanFieldEnd {
    pub pos: u32,
    pub begin_id_ref: u32,
}

/// Auto-numbering counter category (`AutoNum` / `NewNum`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum AutoNumKind {
    #[default]
    Page = 0,
    Footnote = 1,
    Endnote = 2,
    Picture = 3,
    Table = 4,
    Equation = 5,
    TotalPage = 6,
}

impl AutoNumKind {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw & 0x0F {
            0 => Self::Page,
            1 => Self::Footnote,
            2 => Self::Endnote,
            3 => Self::Picture,
            4 => Self::Table,
            5 => Self::Equation,
            6 => Self::TotalPage,
            _ => Self::Page,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Automatic counter insertion (`atno` / `<hp:autoNum>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AutoNum {
    pub kind: AutoNumKind,
    pub format: NumberFormat,
    pub superscript: bool,
    pub assigned_number: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_symbol: Option<char>,
    pub prefix: String,
    pub suffix: String,
}

impl AutoNum {
    /// Format a counter value with prefix, numeral style, and suffix.
    pub fn format_value(&self, value: u32) -> String {
        format!(
            "{}{}{}",
            self.prefix,
            self.format.format_number(value, self.user_symbol),
            self.suffix
        )
    }
}

/// Counter reset control (`nwno` / `<hp:newNum>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NewNum {
    pub kind: AutoNumKind,
    pub number: u16,
}

/// All 11 Hancom page-number placement slots (`0..=10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum PageNumPosition {
    #[default]
    None = 0,
    TopLeft = 1,
    TopCenter = 2,
    TopRight = 3,
    BottomLeft = 4,
    BottomCenter = 5,
    BottomRight = 6,
    OutsideTop = 7,
    OutsideBottom = 8,
    InsideTop = 9,
    InsideBottom = 10,
}

impl PageNumPosition {
    pub const fn from_hwp5(raw: u8) -> Self {
        match raw {
            1 => Self::TopLeft,
            2 => Self::TopCenter,
            3 => Self::TopRight,
            4 => Self::BottomLeft,
            5 => Self::BottomCenter,
            6 => Self::BottomRight,
            7 => Self::OutsideTop,
            8 => Self::OutsideBottom,
            9 => Self::InsideTop,
            10 => Self::InsideBottom,
            _ => Self::None,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Page number placement & decoration control (`pgnp` / `<hp:pageNum>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageNumPos {
    pub format: NumberFormat,
    pub position: PageNumPosition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_symbol: Option<char>,
    pub prefix: String,
    pub suffix: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_char: Option<char>,
    pub dash: bool,
}

impl PageNumPos {
    /// Format a 1-based page number applying `side_char` / `dash` decorators.
    pub fn format_page(&self, page_num: u32) -> String {
        let core = self.format.format_number(page_num, self.user_symbol);
        if let Some(sc) = self.side_char {
            format!("{sc} {core} {sc}")
        } else if self.dash {
            format!("- {core} -")
        } else {
            format!("{}{}{}", self.prefix, core, self.suffix)
        }
    }
}

/// Page start parity control (`pgct` / `<hp:pageNumCtrl>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageNumCtrl {
    pub page_starts_on: ApplyPageTarget,
}

/// Hidden editor-only comment (`tcmt` / `<hp:hiddenComment>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HiddenComment {
    pub paragraphs: Vec<Paragraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Margin memo annotation (`MEMO_LIST` `0x5D` + `%%me` field).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoEntry {
    pub memo_shape_id: u16,
    pub author: String,
    pub timestamp: String,
    pub number: u32,
    pub paragraphs: Vec<Paragraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Named bookmark target (`bokm` / `<hp:bookmark>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BookmarkControl {
    pub name: String,
}

/// Explicit hyperlink anchor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HyperlinkControl {
    pub url: String,
    pub target_type: String,
    pub text: String,
}

/// Index mark (`idxm` / `<hp:indexmark>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct IndexMarkControl {
    pub first_key: String,
    pub second_key: String,
}

/// Semantic tag kind for `PARA_RANGE_TAG` (`0x46`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RangeTagKind {
    Bookmark,
    Hyperlink,
    Markpen,
    TrackChange,
    Other(u8),
}

impl RangeTagKind {
    pub const fn from_u8(raw: u8) -> Self {
        match raw {
            0x01 => Self::Bookmark,
            0x02 => Self::Hyperlink,
            0x03 => Self::Markpen,
            0x04 => Self::TrackChange,
            other => Self::Other(other),
        }
    }

    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Bookmark => 0x01,
            Self::Hyperlink => 0x02,
            Self::Markpen => 0x03,
            Self::TrackChange => 0x04,
            Self::Other(v) => v,
        }
    }
}

/// Paragraph character-range tag (`PARA_RANGE_TAG` `0x46`, 12 bytes per entry).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RangeTag {
    pub start: u32,
    pub end: u32,
    pub tag_type: u8,
    pub data: [u8; 3],
}

impl RangeTag {
    pub const fn kind(&self) -> RangeTagKind {
        RangeTagKind::from_u8(self.tag_type)
    }

    /// Encode `(tag_type, data)` into the HWP 5.0 32-bit `tag_and_data` field
    /// (top byte = `tag_type`, low 24 bits = `data[0..3]` LE).
    pub const fn encode_tag_and_data(&self) -> u32 {
        (self.data[0] as u32)
            | ((self.data[1] as u32) << 8)
            | ((self.data[2] as u32) << 16)
            | ((self.tag_type as u32) << 24)
    }

    /// Decode HWP 5.0 32-bit `tag_and_data` into `(tag_type, data)`.
    pub const fn decode_tag_and_data(raw: u32) -> (u8, [u8; 3]) {
        let tag_type = ((raw >> 24) & 0xFF) as u8;
        let data = [
            (raw & 0xFF) as u8,
            ((raw >> 8) & 0xFF) as u8,
            ((raw >> 16) & 0xFF) as u8,
        ];
        (tag_type, data)
    }

    /// Decode a 12-byte `PARA_RANGE_TAG` binary entry.
    pub fn from_hwp5_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 12 {
            return None;
        }
        let start = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let end = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let tag_and_data = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let (tag_type, data) = Self::decode_tag_and_data(tag_and_data);
        Some(Self {
            start,
            end,
            tag_type,
            data,
        })
    }

    /// Encode to canonical 12-byte `PARA_RANGE_TAG` binary entry.
    pub fn to_hwp5_bytes(&self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..4].copy_from_slice(&self.start.to_le_bytes());
        out[4..8].copy_from_slice(&self.end.to_le_bytes());
        out[8..12].copy_from_slice(&self.encode_tag_and_data().to_le_bytes());
        out
    }
}

/// Preserved 7-unit (14-byte) extended payload of HWP 5.0 inline `TAB` (code `9`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TabExtendedPayload {
    pub pos: u32,
    /// Trailing 7 UTF-16LE code units after code `0x0009` (including closing `0x0009`).
    pub extra_units: [u16; 7],
}

/// Title mark (`Mtit` / `Mign` / `<hp:titleMark>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TitleMark {
    pub pos: u32,
    pub ignore: bool,
}

/// Highlighter / markpen span (`<hp:markpenBegin color>` .. `<hp:markpenEnd>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MarkpenMark {
    pub start: u32,
    pub end: u32,
    pub color: ColorRef,
}

/// Paragraph numbering continuation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum NumberingRestart {
    #[default]
    ContinuePrevious,
    NewStart,
}

/// Unrecognized control preserved verbatim for 100% lossless round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UnknownControl {
    pub ctrl_id: [u8; 4],
    #[serde(default)]
    pub raw_records: Vec<RawRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_xml: Option<String>,
}

/// Complete rich inline control taxonomy covering every HWP 5.0 / HWPX / HWP 3.x / HML control.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RichInlineControl {
    Table(Box<RichTable>),
    Shape(Box<RichShapeObject>),
    Field(Box<RichFieldControl>),
    Ruby(RubyText),
    CharOverlap(CharOverlap),
    AutoNum(AutoNum),
    NewNum(NewNum),
    PageNumPos(PageNumPos),
    PageNumCtrl(PageNumCtrl),
    PageHiding(PageHidingFlags),
    ColumnDef(Box<ColDef>),
    HeaderFooter(Box<RichHeaderFooter>),
    HiddenComment(Box<HiddenComment>),
    Memo(Box<MemoEntry>),
    Bookmark(BookmarkControl),
    Hyperlink(HyperlinkControl),
    IndexMark(IndexMarkControl),
    Unknown(UnknownControl),
}

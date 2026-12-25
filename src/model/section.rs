//! Section, Page Geometry, Multi-Column, Note Shape, Page Border-Fill, Line Numbering,
//! Header/Footer, Master Page, and Watermark IR.
//!
//! Preserves 100% backward compatibility with existing `PageDef`, `ColumnDef`,
//! `ApplyPageTarget`, `HeaderFooter`, `MasterPage`, `VerticalTextMode`, and `Section`.

use crate::model::docinfo::NumberFormat;
use crate::model::fills::{BorderLineStyle, ImageFillMode, RichBorderEdge};
use crate::model::paragraph::Paragraph;
use crate::model::preservation::{RawRecord, SectionSeal};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDef {
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub landscape: bool,
    pub margins: Margins,
    pub header_margin: HwpUnit,
    pub footer_margin: HwpUnit,
    pub gutter: HwpUnit,
}

impl Default for PageDef {
    fn default() -> Self {
        // Hancom default A4 margins: left/right 30mm, top 20mm, bottom 15mm, header/footer 15mm.
        Self {
            width: HwpUnit::A4_WIDTH,
            height: HwpUnit::A4_HEIGHT,
            landscape: false,
            margins: Margins {
                left: HwpUnit::from_mm(30.0),
                right: HwpUnit::from_mm(30.0),
                top: HwpUnit::from_mm(20.0),
                bottom: HwpUnit::from_mm(15.0),
            },
            header_margin: HwpUnit::from_mm(15.0),
            footer_margin: HwpUnit::from_mm(15.0),
            gutter: HwpUnit::ZERO,
        }
    }
}

impl PageDef {
    pub fn effective_width(&self) -> HwpUnit {
        if self.landscape {
            self.height
        } else {
            self.width
        }
    }

    pub fn effective_height(&self) -> HwpUnit {
        if self.landscape {
            self.width
        } else {
            self.height
        }
    }

    pub fn content_width(&self) -> HwpUnit {
        (self.effective_width() - self.margins.left - self.margins.right - self.gutter)
            .max(HwpUnit::from_mm(20.0))
    }

    pub fn content_top(&self) -> HwpUnit {
        self.margins.top + self.header_margin
    }

    pub fn content_bottom(&self) -> HwpUnit {
        (self.effective_height() - self.margins.bottom - self.footer_margin)
            .max(self.content_top() + HwpUnit::from_mm(20.0))
    }

    pub fn content_height(&self) -> HwpUnit {
        (self.content_bottom() - self.content_top()).max(HwpUnit::from_mm(20.0))
    }

    /// Parse HWPX `<hp:pagePr landscape="WIDELY|NARROWLY">`, honoring Hancom's OWPML inversion:
    /// `WIDELY` = Portrait (`false`), `NARROWLY` = Landscape (`true`).
    pub fn landscape_from_hwpx_str(s: &str) -> bool {
        matches!(
            s.trim().to_ascii_uppercase().as_str(),
            "NARROWLY" | "LANDSCAPE" | "TRUE" | "1"
        )
    }

    /// Emit HWPX `<hp:pagePr landscape="...">` honoring Hancom's OWPML convention.
    pub const fn landscape_to_hwpx_str(landscape: bool) -> &'static str {
        if landscape { "NARROWLY" } else { "WIDELY" }
    }
}

/// Page binding / gutter placement mode (`PAGE_DEF.attr bits 1..=2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum PageBinding {
    #[default]
    SingleSided = 0,
    DuplexSided = 1,
    TopFlip = 2,
}

impl PageBinding {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::DuplexSided,
            2 => Self::TopFlip,
            _ => Self::SingleSided,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Complete lossless `PageDef` (`PAGE_DEF` `0x49`, 40 bytes / `<hp:pagePr>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RichPageDef {
    pub page: PageDef,
    pub binding: PageBinding,
    pub raw_attr: u32,
}

impl RichPageDef {
    /// Decode 40-byte HWP 5.0 `PAGE_DEF` (`0x49`) payload.
    pub fn from_hwp5_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 40 {
            return None;
        }
        let rd = |off: usize| -> i32 {
            u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as i32
        };
        let attr = u32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]);
        let page = PageDef {
            width: HwpUnit::new(rd(0)),
            height: HwpUnit::new(rd(4)),
            margins: Margins {
                left: HwpUnit::new(rd(8)),
                right: HwpUnit::new(rd(12)),
                top: HwpUnit::new(rd(16)),
                bottom: HwpUnit::new(rd(20)),
            },
            header_margin: HwpUnit::new(rd(24)),
            footer_margin: HwpUnit::new(rd(28)),
            gutter: HwpUnit::new(rd(32)),
            landscape: (attr & 1) != 0,
        };
        let binding = PageBinding::from_hwp5(((attr >> 1) & 0x03) as u8);
        Some(Self {
            page,
            binding,
            raw_attr: attr,
        })
    }

    /// Encode to canonical 40-byte HWP 5.0 `PAGE_DEF` (`0x49`) payload.
    pub fn to_hwp5_bytes(self) -> [u8; 40] {
        let mut out = [0u8; 40];
        let mut wr = |off: usize, val: i32| {
            out[off..off + 4].copy_from_slice(&(val as u32).to_le_bytes());
        };
        wr(0, self.page.width.raw());
        wr(4, self.page.height.raw());
        wr(8, self.page.margins.left.raw());
        wr(12, self.page.margins.right.raw());
        wr(16, self.page.margins.top.raw());
        wr(20, self.page.margins.bottom.raw());
        wr(24, self.page.header_margin.raw());
        wr(28, self.page.footer_margin.raw());
        wr(32, self.page.gutter.raw());
        let attr = (u32::from(self.page.landscape)) | (u32::from(self.binding.to_hwp5()) << 1);
        out[36..40].copy_from_slice(&attr.to_le_bytes());
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnDef {
    pub count: u16,
    pub gap: HwpUnit,
    pub same_width: bool,
    pub separator_line: bool,
}

impl Default for ColumnDef {
    fn default() -> Self {
        Self {
            count: 1,
            gap: HwpUnit::from_mm(8.0),
            same_width: true,
            separator_line: false,
        }
    }
}

/// Multi-column flow mode (`Newspaper`, `BalancedNewspaper`, `Parallel`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ColumnType {
    #[default]
    Newspaper = 0,
    BalancedNewspaper = 1,
    Parallel = 2,
}

impl ColumnType {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::BalancedNewspaper,
            2 => Self::Parallel,
            _ => Self::Newspaper,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "BALANCED_NEWSPAPER" | "DISTRIBUTE" => Self::BalancedNewspaper,
            "PARALLEL" => Self::Parallel,
            _ => Self::Newspaper,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Newspaper => "NEWSPAPER",
            Self::BalancedNewspaper => "BALANCED_NEWSPAPER",
            Self::Parallel => "PARALLEL",
        }
    }
}

/// Column progression direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum ColumnDirection {
    #[default]
    LeftToRight = 0,
    RightToLeft = 1,
    Mirror = 2,
}

/// Complete lossless `ColDef` (`cold` / `<hp:colPr>`) supporting unequal column widths,
/// HWP 5.0 proportional 32768 weights, and styled column separator rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColDef {
    pub column_type: ColumnType,
    pub count: u16,
    pub direction: ColumnDirection,
    pub same_width: bool,
    pub gap: HwpUnit,
    /// Explicit per-column widths when `same_width == false`.
    pub widths: Vec<HwpUnit>,
    /// Explicit inter-column gaps when `same_width == false`.
    pub gaps: Vec<HwpUnit>,
    /// HWP 5.0 proportional `(width_weight, gap_weight)` pairs summing to `32768`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proportional_weights: Option<Vec<(u16, u16)>>,
    pub separator_line: RichBorderEdge,
    pub raw_attr: u16,
}

impl Default for ColDef {
    fn default() -> Self {
        Self {
            column_type: ColumnType::Newspaper,
            count: 1,
            direction: ColumnDirection::LeftToRight,
            same_width: true,
            gap: HwpUnit::from_mm(8.0),
            widths: Vec::new(),
            gaps: Vec::new(),
            proportional_weights: None,
            separator_line: RichBorderEdge::default(),
            raw_attr: 0,
        }
    }
}

impl ColDef {
    pub const HWP5_PROPORTIONAL_SCALE: i64 = 32_768;

    /// Resolve per-column `(x_offset, width)` spans within `content_width`.
    pub fn resolve_column_spans(&self, content_width: HwpUnit) -> Vec<(HwpUnit, HwpUnit)> {
        let n = usize::from(self.count.max(1));
        if n == 1 {
            return vec![(HwpUnit::ZERO, content_width)];
        }
        if !self.same_width && self.widths.len() == n {
            let mut spans = Vec::with_capacity(n);
            let mut x = 0i32;
            for i in 0..n {
                let w = self.widths[i].raw().max(1);
                spans.push((HwpUnit::new(x), HwpUnit::new(w)));
                let g = self.gaps.get(i).copied().unwrap_or(self.gap).raw().max(0);
                x = x.saturating_add(w).saturating_add(g);
            }
            return spans;
        }
        if !self.same_width
            && let Some(weights) = &self.proportional_weights
            && weights.len() == n
        {
            let total = i64::from(content_width.raw().max(1));
            let mut spans = Vec::with_capacity(n);
            let mut x = 0i32;
            for &(ww, gw) in weights {
                let w = ((total * i64::from(ww)) / Self::HWP5_PROPORTIONAL_SCALE).max(1) as i32;
                let g = ((total * i64::from(gw)) / Self::HWP5_PROPORTIONAL_SCALE).max(0) as i32;
                spans.push((HwpUnit::new(x), HwpUnit::new(w)));
                x = x.saturating_add(w).saturating_add(g);
            }
            return spans;
        }
        let gap = self.gap.raw().max(0);
        let total_gap = gap.saturating_mul((n as i32) - 1);
        let col_w = ((content_width.raw() - total_gap) / (n as i32)).max(1);
        (0..n)
            .map(|i| {
                let x = (i as i32).saturating_mul(col_w.saturating_add(gap));
                (HwpUnit::new(x), HwpUnit::new(col_w))
            })
            .collect()
    }

    pub fn to_legacy(&self) -> ColumnDef {
        ColumnDef {
            count: self.count,
            gap: self.gap,
            same_width: self.same_width,
            separator_line: !matches!(self.separator_line.style, BorderLineStyle::None),
        }
    }
}

impl From<ColumnDef> for ColDef {
    fn from(c: ColumnDef) -> Self {
        let separator_line = if c.separator_line {
            RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::BLACK)
        } else {
            RichBorderEdge::default()
        };
        Self {
            count: c.count,
            gap: c.gap,
            same_width: c.same_width,
            separator_line,
            ..Self::default()
        }
    }
}

/// Footnote / Endnote numbering restart scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum NoteNumberingRule {
    #[default]
    Continue = 0,
    RestartSection = 1,
    RestartPage = 2,
}

impl NoteNumberingRule {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::RestartSection,
            2 => Self::RestartPage,
            _ => Self::Continue,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Footnote horizontal placement policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
#[allow(clippy::enum_variant_names)]
pub enum FootnotePlacement {
    #[default]
    EachColumn = 0,
    MergedColumn = 1,
    RightMostColumn = 2,
}

impl FootnotePlacement {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::MergedColumn,
            2 => Self::RightMostColumn,
            _ => Self::EachColumn,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Endnote flush location policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum EndnotePlacement {
    #[default]
    EndOfDocument = 0,
    EndOfSection = 1,
}

impl EndnotePlacement {
    pub const fn from_hwp5(bits: u8) -> Self {
        if (bits & 0x01) == 1 {
            Self::EndOfSection
        } else {
            Self::EndOfDocument
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Footnote/Endnote separator rule length (`-1 = 1/3 col`, `-2 = 5cm`, `-3 = full col`, `-4 = 2cm`, positive = HWPUNIT).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SeparatorLength {
    #[default]
    OneThirdColumn,
    FiveCm,
    FullColumn,
    TwoCm,
    Custom(HwpUnit),
}

impl SeparatorLength {
    pub const fn from_hwp5_i32(raw: i32) -> Self {
        match raw {
            -1 => Self::OneThirdColumn,
            -2 => Self::FiveCm,
            -3 => Self::FullColumn,
            -4 => Self::TwoCm,
            v if v >= 0 => Self::Custom(HwpUnit::new(v)),
            _ => Self::OneThirdColumn,
        }
    }

    pub const fn to_hwp5_i32(self) -> i32 {
        match self {
            Self::OneThirdColumn => -1,
            Self::FiveCm => -2,
            Self::FullColumn => -3,
            Self::TwoCm => -4,
            Self::Custom(u) => u.raw(),
        }
    }

    pub fn resolve_width(self, column_width: HwpUnit) -> HwpUnit {
        match self {
            Self::OneThirdColumn => HwpUnit::new(column_width.raw() / 3),
            Self::FiveCm => HwpUnit::from_mm(50.0),
            Self::FullColumn => column_width,
            Self::TwoCm => HwpUnit::from_mm(20.0),
            Self::Custom(u) => u.min(column_width),
        }
    }
}

/// Complete `FootnoteShape` (`FOOTNOTE_SHAPE` `0x4A`, 28 bytes / `<hp:footNotePr>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FootnoteShape {
    pub number_format: NumberFormat,
    pub user_char: char,
    pub prefix_char: char,
    pub suffix_char: char,
    pub start_number: u16,
    pub separator_length: SeparatorLength,
    pub separator_margin_top: HwpUnit,
    pub separator_margin_bottom: HwpUnit,
    pub note_spacing: HwpUnit,
    pub separator_line: RichBorderEdge,
    pub numbering: NoteNumberingRule,
    pub placement: FootnotePlacement,
    pub superscript: bool,
    pub beneath_text: bool,
    /// Preserved undocumented 2-byte field inside 28-byte HWP 5.0 `FOOTNOTE_SHAPE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_unknown: Option<u16>,
}

impl Default for FootnoteShape {
    fn default() -> Self {
        Self {
            number_format: NumberFormat::Digit,
            user_char: '\0',
            prefix_char: '\0',
            suffix_char: ')',
            start_number: 1,
            separator_length: SeparatorLength::FiveCm,
            separator_margin_top: HwpUnit::from_mm(5.0),
            separator_margin_bottom: HwpUnit::from_mm(2.0),
            note_spacing: HwpUnit::from_mm(1.5),
            separator_line: RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::BLACK),
            numbering: NoteNumberingRule::Continue,
            placement: FootnotePlacement::EachColumn,
            superscript: true,
            beneath_text: false,
            raw_unknown: Some(0),
        }
    }
}

impl FootnoteShape {
    /// Decode 28-byte HWP 5.0 `FOOTNOTE_SHAPE` (`0x4A`) record.
    pub fn from_hwp5_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 28 {
            return None;
        }
        let attr = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let user_u16 = u16::from_le_bytes([bytes[4], bytes[5]]);
        let prefix_u16 = u16::from_le_bytes([bytes[6], bytes[7]]);
        let suffix_u16 = u16::from_le_bytes([bytes[8], bytes[9]]);
        let start_number = u16::from_le_bytes([bytes[10], bytes[11]]);
        let sep_len = i32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let sep_top = i32::from(u16::from_le_bytes([bytes[16], bytes[17]]));
        let sep_bottom = i32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
        let note_spacing = i32::from(u16::from_le_bytes([bytes[20], bytes[21]]));
        let raw_unknown = u16::from_le_bytes([bytes[22], bytes[23]]);
        let sep_line_type = BorderLineStyle::from_hwp5(bytes[24]);
        let sep_line_width = BorderLineStyle::width_from_hwp5_index(bytes[25]);
        // Note: HWP 5.0 28-byte record ends at offset 28 if color is 2B? Wait:
        // 4 + 2 + 2 + 2 + 2 + 4 + 2 + 2 + 2 + 2 + 1 + 1 = 26, plus color 4B = 30B OR color at 24..28?
        // Spec says: attr(4) + user(2) + prefix(2) + suffix(2) + start(2) + sep_len(4) + sep_top(2)
        // + sep_bot(2) + note_sp(2) + [2B undocumented if len>=30] + type(1) + width(1) + color(4) = 28 or 30!
        // Let's handle both 28-byte (no extra padding before type/width/color -> 4+2+2+2+2+4+2+2+2+1+1+4=28)
        // AND 30-byte (with 2B unknown before type/width/color)!
        let (unknown_opt, line_type, line_width, color) = if bytes.len() >= 30 {
            let color_raw = u32::from_le_bytes([bytes[26], bytes[27], bytes[28], bytes[29]]);
            (
                Some(raw_unknown),
                sep_line_type,
                sep_line_width,
                ColorRef::from_hwp_bgr(color_raw),
            )
        } else {
            let lt = BorderLineStyle::from_hwp5(bytes[22]);
            let lw = BorderLineStyle::width_from_hwp5_index(bytes[23]);
            let color_raw = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
            (None, lt, lw, ColorRef::from_hwp_bgr(color_raw))
        };

        Some(Self {
            number_format: NumberFormat::from_hwp5((attr & 0xFF) as u8),
            user_char: char::from_u32(u32::from(user_u16)).unwrap_or('\0'),
            prefix_char: char::from_u32(u32::from(prefix_u16)).unwrap_or('\0'),
            suffix_char: char::from_u32(u32::from(suffix_u16)).unwrap_or('\0'),
            start_number,
            separator_length: SeparatorLength::from_hwp5_i32(sep_len),
            separator_margin_top: HwpUnit::new(sep_top),
            separator_margin_bottom: HwpUnit::new(sep_bottom),
            note_spacing: HwpUnit::new(note_spacing),
            separator_line: RichBorderEdge {
                style: line_type,
                width: line_width,
                color,
            },
            placement: FootnotePlacement::from_hwp5(((attr >> 8) & 0x03) as u8),
            numbering: NoteNumberingRule::from_hwp5(((attr >> 10) & 0x03) as u8),
            superscript: (attr & (1 << 12)) != 0,
            beneath_text: (attr & (1 << 13)) != 0,
            raw_unknown: unknown_opt,
        })
    }

    /// Encode to HWP 5.0 `FOOTNOTE_SHAPE` (`0x4A`) bytes (28 bytes standard, or 30 bytes when `raw_unknown` is explicitly present).
    pub fn to_hwp5_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(30);
        let mut attr = u32::from(self.number_format.to_hwp5());
        attr |= u32::from(self.placement.to_hwp5() & 0x03) << 8;
        attr |= u32::from(self.numbering.to_hwp5() & 0x03) << 10;
        if self.superscript {
            attr |= 1 << 12;
        }
        if self.beneath_text {
            attr |= 1 << 13;
        }
        out.extend_from_slice(&attr.to_le_bytes());
        out.extend_from_slice(&(self.user_char as u16).to_le_bytes());
        out.extend_from_slice(&(self.prefix_char as u16).to_le_bytes());
        out.extend_from_slice(&(self.suffix_char as u16).to_le_bytes());
        out.extend_from_slice(&self.start_number.to_le_bytes());
        out.extend_from_slice(&self.separator_length.to_hwp5_i32().to_le_bytes());
        out.extend_from_slice(
            &(self.separator_margin_top.raw().clamp(0, 65535) as u16).to_le_bytes(),
        );
        out.extend_from_slice(
            &(self.separator_margin_bottom.raw().clamp(0, 65535) as u16).to_le_bytes(),
        );
        out.extend_from_slice(&(self.note_spacing.raw().clamp(0, 65535) as u16).to_le_bytes());
        if let Some(unk) = self.raw_unknown {
            out.extend_from_slice(&unk.to_le_bytes());
        }
        out.push(self.separator_line.style.to_hwp5());
        out.push(BorderLineStyle::width_to_hwp5_index(
            self.separator_line.width,
        ));
        out.extend_from_slice(&self.separator_line.color.to_hwp_bgr().to_le_bytes());
        out
    }

    /// Format a 1-based footnote marker applying prefix, numeral format, and suffix.
    pub fn format_marker(&self, n: u32) -> String {
        let mut out = String::new();
        if self.prefix_char != '\0' {
            out.push(self.prefix_char);
        }
        let user_opt = (self.user_char != '\0').then_some(self.user_char);
        out.push_str(&self.number_format.format_number(n, user_opt));
        if self.suffix_char != '\0' {
            out.push(self.suffix_char);
        }
        out
    }
}

/// Complete `EndnoteShape` (`<hp:endNotePr>` / second `FOOTNOTE_SHAPE` under `secd`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndnoteShape {
    pub number_format: NumberFormat,
    pub user_char: char,
    pub prefix_char: char,
    pub suffix_char: char,
    pub start_number: u16,
    pub separator_length: SeparatorLength,
    pub separator_margin_top: HwpUnit,
    pub separator_margin_bottom: HwpUnit,
    pub note_spacing: HwpUnit,
    pub separator_line: RichBorderEdge,
    pub numbering: NoteNumberingRule,
    pub placement: EndnotePlacement,
    pub superscript: bool,
    pub beneath_text: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_unknown: Option<u16>,
}

impl Default for EndnoteShape {
    fn default() -> Self {
        Self {
            number_format: NumberFormat::Digit,
            user_char: '\0',
            prefix_char: '\0',
            suffix_char: ')',
            start_number: 1,
            separator_length: SeparatorLength::FiveCm,
            separator_margin_top: HwpUnit::from_mm(5.0),
            separator_margin_bottom: HwpUnit::from_mm(2.0),
            note_spacing: HwpUnit::from_mm(1.5),
            separator_line: RichBorderEdge::solid(HwpUnit::from_mm(0.12), ColorRef::BLACK),
            numbering: NoteNumberingRule::Continue,
            placement: EndnotePlacement::EndOfDocument,
            superscript: true,
            beneath_text: false,
            raw_unknown: Some(0),
        }
    }
}

impl EndnoteShape {
    /// Decode second HWP 5.0 `FOOTNOTE_SHAPE` (`0x4A`) record as `EndnoteShape`.
    pub fn from_hwp5_bytes(bytes: &[u8]) -> Option<Self> {
        let f = FootnoteShape::from_hwp5_bytes(bytes)?;
        let attr = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        Some(Self {
            number_format: f.number_format,
            user_char: f.user_char,
            prefix_char: f.prefix_char,
            suffix_char: f.suffix_char,
            start_number: f.start_number,
            separator_length: f.separator_length,
            separator_margin_top: f.separator_margin_top,
            separator_margin_bottom: f.separator_margin_bottom,
            note_spacing: f.note_spacing,
            separator_line: f.separator_line,
            numbering: f.numbering,
            placement: EndnotePlacement::from_hwp5(((attr >> 8) & 0x03) as u8),
            superscript: f.superscript,
            beneath_text: f.beneath_text,
            raw_unknown: f.raw_unknown,
        })
    }

    /// Encode to HWP 5.0 `FOOTNOTE_SHAPE` (`0x4A`) wire bytes.
    pub fn to_hwp5_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(30);
        let mut attr = u32::from(self.number_format.to_hwp5());
        attr |= u32::from(self.placement.to_hwp5() & 0x03) << 8;
        attr |= u32::from(self.numbering.to_hwp5() & 0x03) << 10;
        if self.superscript {
            attr |= 1 << 12;
        }
        if self.beneath_text {
            attr |= 1 << 13;
        }
        out.extend_from_slice(&attr.to_le_bytes());
        out.extend_from_slice(&(self.user_char as u16).to_le_bytes());
        out.extend_from_slice(&(self.prefix_char as u16).to_le_bytes());
        out.extend_from_slice(&(self.suffix_char as u16).to_le_bytes());
        out.extend_from_slice(&self.start_number.to_le_bytes());
        out.extend_from_slice(&self.separator_length.to_hwp5_i32().to_le_bytes());
        out.extend_from_slice(
            &(self.separator_margin_top.raw().clamp(0, 65535) as u16).to_le_bytes(),
        );
        out.extend_from_slice(
            &(self.separator_margin_bottom.raw().clamp(0, 65535) as u16).to_le_bytes(),
        );
        out.extend_from_slice(&(self.note_spacing.raw().clamp(0, 65535) as u16).to_le_bytes());
        if let Some(unk) = self.raw_unknown {
            out.extend_from_slice(&unk.to_le_bytes());
        }
        out.push(self.separator_line.style.to_hwp5());
        out.push(BorderLineStyle::width_to_hwp5_index(
            self.separator_line.width,
        ));
        out.extend_from_slice(&self.separator_line.color.to_hwp_bgr().to_le_bytes());
        out
    }

    /// Format a 1-based endnote marker applying prefix, numeral format, and suffix.
    pub fn format_marker(&self, n: u32) -> String {
        let mut out = String::new();
        if self.prefix_char != '\0' {
            out.push(self.prefix_char);
        }
        let user_opt = (self.user_char != '\0').then_some(self.user_char);
        out.push_str(&self.number_format.format_number(n, user_opt));
        if self.suffix_char != '\0' {
            out.push(self.suffix_char);
        }
        out
    }
}

/// Page border reference box (`BodyBased` vs `PaperBased`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PageBorderBasis {
    #[default]
    BodyBased,
    PaperBased,
}

/// Page background fill extent (`Paper`, `Page`, `Content`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PageFillArea {
    #[default]
    Paper,
    Page,
    Content,
}

/// Page border & background fill specification (`PAGE_BORDER_FILL` `0x4B`, 14 bytes; 3 slots: `Both`, `Even`, `Odd`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageBorderFill {
    pub apply_to: ApplyPageTarget,
    pub basis: PageBorderBasis,
    pub fill_area: PageFillArea,
    pub border_fill_id: u16,
    pub offsets: Margins,
    pub header_inside: bool,
    pub footer_inside: bool,
    pub text_border: bool,
    pub raw_attr: u32,
}

impl PageBorderFill {
    /// Decode 14-byte HWP 5.0 `PAGE_BORDER_FILL` (`0x4B`) payload.
    pub fn from_hwp5_bytes(apply_to: ApplyPageTarget, bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 14 {
            return None;
        }
        let attr = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let left = i32::from(u16::from_le_bytes([bytes[4], bytes[5]]));
        let right = i32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let top = i32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        let bottom = i32::from(u16::from_le_bytes([bytes[10], bytes[11]]));
        let border_fill_id = u16::from_le_bytes([bytes[12], bytes[13]]);

        let basis = if (attr & 1) != 0 {
            PageBorderBasis::PaperBased
        } else {
            PageBorderBasis::BodyBased
        };
        let header_inside = (attr & (1 << 1)) != 0;
        let footer_inside = (attr & (1 << 2)) != 0;
        let fill_area = match (attr >> 3) & 0x03 {
            1 => PageFillArea::Page,
            2 => PageFillArea::Content,
            _ => PageFillArea::Paper,
        };
        Some(Self {
            apply_to,
            basis,
            fill_area,
            border_fill_id,
            offsets: Margins {
                left: HwpUnit::new(left),
                right: HwpUnit::new(right),
                top: HwpUnit::new(top),
                bottom: HwpUnit::new(bottom),
            },
            header_inside,
            footer_inside,
            text_border: matches!(basis, PageBorderBasis::BodyBased),
            raw_attr: attr,
        })
    }

    /// Encode to canonical 14-byte HWP 5.0 `PAGE_BORDER_FILL` (`0x4B`) payload.
    pub fn to_hwp5_bytes(self) -> [u8; 14] {
        let mut attr = 0u32;
        if matches!(self.basis, PageBorderBasis::PaperBased) {
            attr |= 1 << 0;
        }
        if self.header_inside {
            attr |= 1 << 1;
        }
        if self.footer_inside {
            attr |= 1 << 2;
        }
        let fa: u32 = match self.fill_area {
            PageFillArea::Paper => 0,
            PageFillArea::Page => 1,
            PageFillArea::Content => 2,
        };
        attr |= fa << 3;

        let mut out = [0u8; 14];
        out[0..4].copy_from_slice(&attr.to_le_bytes());
        out[4..6].copy_from_slice(&(self.offsets.left.raw().clamp(0, 65535) as u16).to_le_bytes());
        out[6..8].copy_from_slice(&(self.offsets.right.raw().clamp(0, 65535) as u16).to_le_bytes());
        out[8..10].copy_from_slice(&(self.offsets.top.raw().clamp(0, 65535) as u16).to_le_bytes());
        out[10..12]
            .copy_from_slice(&(self.offsets.bottom.raw().clamp(0, 65535) as u16).to_le_bytes());
        out[12..14].copy_from_slice(&self.border_fill_id.to_le_bytes());
        out
    }
}

/// Line numbering restart rule (`LineNumberShape`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum LineNumberRestart {
    #[default]
    None = 0,
    RestartPage = 1,
    RestartSection = 2,
    Continuous = 3,
}

/// Margin line numbering configuration (`<hp:lineNumberShape>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineNumberShape {
    pub restart_type: LineNumberRestart,
    pub count_by: u32,
    pub distance: HwpUnit,
    pub start_number: u32,
}

impl Default for LineNumberShape {
    fn default() -> Self {
        Self {
            restart_type: LineNumberRestart::None,
            count_by: 1,
            distance: HwpUnit::from_mm(5.0),
            start_number: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ApplyPageTarget {
    #[default]
    Both,
    Even,
    Odd,
}

impl ApplyPageTarget {
    pub fn matches_page(self, page_index_0_based: usize) -> bool {
        let page_num = page_index_0_based + 1;
        match self {
            ApplyPageTarget::Both => true,
            ApplyPageTarget::Odd => page_num % 2 == 1,
            ApplyPageTarget::Even => page_num.is_multiple_of(2),
        }
    }
}

/// Per-page suppression flags (`pghd` / `<hp:pageHiding>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PageHidingFlags {
    pub hide_header: bool,
    pub hide_footer: bool,
    pub hide_master_page: bool,
    pub hide_border: bool,
    pub hide_fill: bool,
    pub hide_page_num: bool,
}

impl PageHidingFlags {
    pub const fn from_hwp5_bits(bits: u32) -> Self {
        Self {
            hide_header: (bits & (1 << 0)) != 0,
            hide_footer: (bits & (1 << 1)) != 0,
            hide_master_page: (bits & (1 << 2)) != 0,
            hide_border: (bits & (1 << 3)) != 0,
            hide_fill: (bits & (1 << 4)) != 0,
            hide_page_num: (bits & (1 << 5)) != 0,
        }
    }

    pub const fn to_hwp5_bits(self) -> u32 {
        let mut bits = 0u32;
        if self.hide_header {
            bits |= 1 << 0;
        }
        if self.hide_footer {
            bits |= 1 << 1;
        }
        if self.hide_master_page {
            bits |= 1 << 2;
        }
        if self.hide_border {
            bits |= 1 << 3;
        }
        if self.hide_fill {
            bits |= 1 << 4;
        }
        if self.hide_page_num {
            bits |= 1 << 5;
        }
        bits
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeaderFooter {
    pub is_footer: bool,
    pub target: ApplyPageTarget,
    pub paragraphs: Vec<Paragraph>,
}

/// Lossless `HeaderFooter` (`head`/`foot` / `<hp:header>`/`<hp:footer>`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RichHeaderFooter {
    pub is_footer: bool,
    pub apply_to: ApplyPageTarget,
    pub text_width: HwpUnit,
    pub text_height: HwpUnit,
    pub list_attr: u32,
    pub paragraphs: Vec<Paragraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_ctrl_extra: Option<Vec<u8>>,
}

impl RichHeaderFooter {
    pub fn to_legacy(&self) -> HeaderFooter {
        HeaderFooter {
            is_footer: self.is_footer,
            target: self.apply_to,
            paragraphs: self.paragraphs.clone(),
        }
    }
}

impl From<&HeaderFooter> for RichHeaderFooter {
    fn from(hf: &HeaderFooter) -> Self {
        Self {
            is_footer: hf.is_footer,
            apply_to: hf.target,
            paragraphs: hf.paragraphs.clone(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasterPage {
    pub target: ApplyPageTarget,
    pub overlap: bool,
    pub is_extension: bool,
    pub paragraphs: Vec<Paragraph>,
}

/// Extended master-page page-selection target (`Both`, `Even`, `Odd`, `LastPage`, `OptionalPage(n)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MasterPageTarget {
    #[default]
    Both,
    Even,
    Odd,
    LastPage,
    OptionalPage(u32),
}

impl MasterPageTarget {
    pub fn matches_page(self, page_index_0_based: usize, total_pages: usize) -> bool {
        let page_num = (page_index_0_based + 1) as u32;
        match self {
            Self::Both => true,
            Self::Odd => page_num % 2 == 1,
            Self::Even => page_num.is_multiple_of(2),
            Self::LastPage => total_pages > 0 && page_index_0_based + 1 == total_pages,
            Self::OptionalPage(target) => page_num == target,
        }
    }

    pub const fn to_legacy(self) -> ApplyPageTarget {
        match self {
            Self::Even => ApplyPageTarget::Even,
            Self::Odd => ApplyPageTarget::Odd,
            Self::Both | Self::LastPage | Self::OptionalPage(_) => ApplyPageTarget::Both,
        }
    }
}

/// Lossless `MasterPage` (`바탕쪽`) supporting `master_front` z-plane and extended targets.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RichMasterPage {
    pub apply_to: MasterPageTarget,
    pub is_extension: bool,
    pub overlap: bool,
    pub replace_base: bool,
    /// When `true` (`pageFront` / "send master page to front on print"), route to `InFrontOfText`.
    pub master_front: bool,
    pub text_width: HwpUnit,
    pub text_height: HwpUnit,
    pub paragraphs: Vec<Paragraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_list_header: Option<Vec<u8>>,
}

impl RichMasterPage {
    pub fn to_legacy(&self) -> MasterPage {
        MasterPage {
            target: self.apply_to.to_legacy(),
            overlap: self.overlap,
            is_extension: self.is_extension,
            paragraphs: self.paragraphs.clone(),
        }
    }
}

/// Page watermark specification (image washout or rotated translucent text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WatermarkSpec {
    Image {
        bin_data_id: u16,
        mode: ImageFillMode,
        brightness: i8,
        contrast: i8,
        alpha: u8,
        behind_text: bool,
    },
    Text {
        text: String,
        font_name: String,
        font_size: HwpUnit,
        color: ColorRef,
        alpha: u8,
        rotation_deg: f64,
        behind_text: bool,
    },
}

/// Section-level auto-number starting counters (`<hp:startNum>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SectionStartNumbers {
    pub page: u16,
    pub picture: u16,
    pub table: u16,
    pub equation: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VerticalTextMode {
    #[default]
    Horizontal,
    /// Vertical text with Latin characters rotated 90 degrees clockwise (영문 눕힘).
    VerticalRotateLatin,
    /// Vertical text with Latin characters upright (영문 세움).
    VerticalUprightLatin,
}

/// Complete lossless `SectionDef` (`secd` / `<hp:secPr>`) with all page furniture & flags.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionDef {
    /// Raw HWP 5.0 32-bit `secd` flags bitfield.
    pub flags: u32,
    pub column_spacing: HwpUnit,
    pub line_grid: HwpUnit,
    pub char_grid: HwpUnit,
    pub default_tab_spacing: HwpUnit,
    pub outline_numbering_id: u16,
    pub memo_shape_id: u16,
    pub start_numbers: SectionStartNumbers,
    pub page_def: RichPageDef,
    pub text_direction: VerticalTextMode,
    pub footnote_shape: FootnoteShape,
    pub endnote_shape: EndnoteShape,
    /// `[0] = Both`, `[1] = Even`, `[2] = Odd`.
    pub page_border_fills: [PageBorderFill; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_number_shape: Option<LineNumberShape>,
    pub col_def: ColDef,
    pub page_hiding: PageHidingFlags,
    pub headers: Vec<RichHeaderFooter>,
    pub footers: Vec<RichHeaderFooter>,
    pub master_pages: Vec<RichMasterPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<WatermarkSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_child_records: Vec<RawRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_stream: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_provenance: Option<SectionSeal>,
}

impl SectionDef {
    pub const FLAG_HIDE_HEADER: u32 = 1 << 0;
    pub const FLAG_HIDE_FOOTER: u32 = 1 << 1;
    pub const FLAG_HIDE_MASTER_PAGE: u32 = 1 << 2;
    pub const FLAG_HIDE_BORDER: u32 = 1 << 3;
    pub const FLAG_HIDE_FILL: u32 = 1 << 4;
    pub const FLAG_HIDE_PAGE_NUM: u32 = 1 << 5;
    pub const FLAG_FIRST_PAGE_BORDER: u32 = 1 << 8;
    pub const FLAG_FIRST_PAGE_FILL: u32 = 1 << 9;
    pub const FLAG_TEXT_DIRECTION_VERTICAL: u32 = 1 << 16;
    pub const FLAG_HIDE_EMPTY_LINE: u32 = 1 << 18;
    pub const FLAG_PAGE_STARTS_ON: u32 = 1 << 20;
    pub const FLAG_SPARSE_ODD_MASTER: u32 = 1 << 31;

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

    /// Resolve active `PageBorderFill` for 0-based `page_index` (preferring specific `Even`/`Odd` over `Both`).
    pub fn resolve_page_border_fill(&self, page_index_0_based: usize) -> &PageBorderFill {
        let specific = if (page_index_0_based + 1).is_multiple_of(2) {
            &self.page_border_fills[1]
        } else {
            &self.page_border_fills[2]
        };
        if specific.border_fill_id != 0 {
            specific
        } else {
            &self.page_border_fills[0]
        }
    }
}

impl Default for SectionDef {
    fn default() -> Self {
        Self {
            flags: 0,
            column_spacing: HwpUnit::from_mm(8.0),
            line_grid: HwpUnit::ZERO,
            char_grid: HwpUnit::ZERO,
            default_tab_spacing: HwpUnit::from_pt(40.0),
            outline_numbering_id: 0,
            memo_shape_id: 0,
            start_numbers: SectionStartNumbers::default(),
            page_def: RichPageDef::default(),
            text_direction: VerticalTextMode::Horizontal,
            footnote_shape: FootnoteShape::default(),
            endnote_shape: EndnoteShape::default(),
            page_border_fills: [
                PageBorderFill {
                    apply_to: ApplyPageTarget::Both,
                    ..PageBorderFill::default()
                },
                PageBorderFill {
                    apply_to: ApplyPageTarget::Even,
                    ..PageBorderFill::default()
                },
                PageBorderFill {
                    apply_to: ApplyPageTarget::Odd,
                    ..PageBorderFill::default()
                },
            ],
            line_number_shape: None,
            col_def: ColDef::default(),
            page_hiding: PageHidingFlags::default(),
            headers: Vec::new(),
            footers: Vec::new(),
            master_pages: Vec::new(),
            watermark: None,
            extra_child_records: Vec::new(),
            raw_stream: None,
            raw_provenance: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Section {
    pub index: usize,
    pub page_def: PageDef,
    pub column_def: ColumnDef,
    #[serde(default)]
    pub vertical_mode: VerticalTextMode,
    pub headers: Vec<HeaderFooter>,
    pub footers: Vec<HeaderFooter>,
    pub master_pages: Vec<MasterPage>,
    pub paragraphs: Vec<Paragraph>,
}

impl Section {
    pub fn new(index: usize) -> Self {
        Self {
            index,
            page_def: PageDef::default(),
            column_def: ColumnDef::default(),
            vertical_mode: VerticalTextMode::Horizontal,
            headers: Vec::new(),
            footers: Vec::new(),
            master_pages: Vec::new(),
            paragraphs: Vec::new(),
        }
    }
}

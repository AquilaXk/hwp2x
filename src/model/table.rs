//! Table and Table Cell IR including lossless extensions (`CellBreakMode`,
//! cell rotation, diagonal borders, zones, captions, and nested tables).
//!
//! Preserves 100% backward compatibility with existing `TextWrapMode`,
//! `VerticalAlign`, `TablePageBreak`, `TableCell`, `TableRow`, and `Table`.

use crate::model::fills::{DiagonalSpec, RichBorderEdge};
use crate::model::paragraph::{InlineControl, Paragraph};
use crate::model::section::VerticalTextMode;
use crate::model::shapes::{Caption, CommonObjAttr};
use crate::units::{HwpUnit, Margins};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TextWrapMode {
    Square,
    Tight,
    Through,
    #[default]
    TopAndBottom,
    BehindText,
    InFrontOfText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VerticalAlign {
    Top,
    #[default]
    Center,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TablePageBreak {
    None,
    #[default]
    Cell,
    Table,
}

/// Explicit multi-page table break policy (`None`, `RowBreak`, `CellBreak`).
///
/// Matches HWP 5.0 `TABLE.attr bits 0..=1`: `0 = None`, `1 = CellBreak`, `2 = RowBreak`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum CellBreakMode {
    None = 0,
    #[default]
    CellBreak = 1,
    RowBreak = 2,
}

impl CellBreakMode {
    /// Decode HWP 5.0 `TABLE.attr bits 0..=1` (`0=None, 1=CellBreak, 2=RowBreak`).
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::None,
            1 => Self::CellBreak,
            2 => Self::RowBreak,
            _ => Self::CellBreak,
        }
    }

    /// Encode to HWP 5.0 `TABLE.attr bits 0..=1`.
    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }

    pub const fn to_legacy(self) -> TablePageBreak {
        match self {
            Self::None => TablePageBreak::None,
            Self::CellBreak => TablePageBreak::Cell,
            Self::RowBreak => TablePageBreak::Table,
        }
    }

    pub const fn from_legacy(tpb: TablePageBreak) -> Self {
        match tpb {
            TablePageBreak::None => Self::None,
            TablePageBreak::Cell => Self::CellBreak,
            TablePageBreak::Table => Self::RowBreak,
        }
    }
}

impl From<TablePageBreak> for CellBreakMode {
    fn from(tpb: TablePageBreak) -> Self {
        Self::from_legacy(tpb)
    }
}

impl From<CellBreakMode> for TablePageBreak {
    fn from(mode: CellBreakMode) -> Self {
        mode.to_legacy()
    }
}

/// Cell text rotation presets (`0°`, `90°`, `270°`, or arbitrary degree).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CellRotation {
    #[default]
    Deg0,
    Deg90,
    Deg270,
    Custom(i16),
}

impl CellRotation {
    pub const fn degrees(self) -> i16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg270 => 270,
            Self::Custom(d) => d,
        }
    }

    pub const fn from_degrees(deg: i16) -> Self {
        match deg.rem_euclid(360) {
            0 => Self::Deg0,
            90 => Self::Deg90,
            270 => Self::Deg270,
            other => Self::Custom(other),
        }
    }
}

/// Cell line wrapping behavior inside `LIST_HEADER.attr bits 19..=20`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum CellLineWrap {
    #[default]
    Break = 0,
    NoBreak = 1,
    Squeeze = 2,
}

impl CellLineWrap {
    pub const fn from_hwp5(bits: u8) -> Self {
        match bits & 0x03 {
            1 => Self::NoBreak,
            2 => Self::Squeeze,
            _ => Self::Break,
        }
    }

    pub const fn to_hwp5(self) -> u8 {
        self as u8
    }
}

/// Styled rectangular zone override inside a table (`TABLE` v5.0.1.0+ / `<hp:cellzoneList>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TableZone {
    pub start_col: u16,
    pub start_row: u16,
    pub end_col: u16,
    pub end_row: u16,
    pub border_fill_id: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TableCell {
    pub col: u16,
    pub row: u16,
    pub col_span: u16,
    pub row_span: u16,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub border_fill_id: u16,
    pub margin: Margins,
    pub vertical_align: VerticalAlign,
    pub is_header: bool,
    /// Optional Hancom table cell formula (e.g., `=SUM(ABOVE)` or `=AVG(A1:A3)`).
    pub formula: Option<String>,
    pub paragraphs: Vec<Paragraph>,
}

impl TableCell {
    pub fn simple(col: u16, row: u16, width: HwpUnit, text: impl Into<String>) -> Self {
        Self {
            col,
            row,
            col_span: 1,
            row_span: 1,
            width,
            height: HwpUnit::from_mm(8.0),
            border_fill_id: 1,
            margin: Margins {
                left: HwpUnit::from_mm(1.8),
                right: HwpUnit::from_mm(1.8),
                top: HwpUnit::from_mm(1.0),
                bottom: HwpUnit::from_mm(1.0),
            },
            vertical_align: VerticalAlign::Center,
            is_header: row == 0,
            formula: None,
            paragraphs: vec![Paragraph::from_text(text)],
        }
    }

    pub fn plain_text(&self) -> String {
        self.paragraphs
            .iter()
            .map(Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Iterate over direct nested `Table` controls embedded inside this cell's paragraphs.
    pub fn nested_tables(&self) -> impl Iterator<Item = &Table> {
        self.paragraphs.iter().flat_map(|p| {
            p.runs.iter().filter_map(|r| match &r.control {
                Some(InlineControl::Table(t)) => Some(t.as_ref()),
                _ => None,
            })
        })
    }
}

/// Complete lossless `TableCell` extension supporting rotation, diagonal borders,
/// vertical writing, list-header flags, field name, protection, and raw tail bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RichTableCell {
    pub cell: TableCell,
    /// Cell text rotation in degrees (`0`, `90`, `270`, etc.).
    pub rotation_deg: i16,
    pub text_direction: VerticalTextMode,
    pub line_wrap: CellLineWrap,
    pub apply_inner_margin: bool,
    pub protect: bool,
    pub editable: bool,
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_name: Option<String>,
    /// Cell-level slash diagonal override (supplements `BorderFill.slash_diagonal`).
    pub diagonal_slash: DiagonalSpec,
    /// Cell-level backslash diagonal override (supplements `BorderFill.backslash_diagonal`).
    pub diagonal_backslash: DiagonalSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagonal_edge: Option<RichBorderEdge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_list_extra: Option<Vec<u8>>,
}

impl RichTableCell {
    /// Decode HWP 5.0 `LIST_HEADER` upper-16-bit `attr` (`text_direction = (attr>>16)&7`,
    /// `line_wrap = (attr>>19)&3`, `vert_align = (attr>>21)&3`).
    pub fn apply_hwp5_list_attr(&mut self, list_attr: u32) {
        let dir = (list_attr >> 16) & 0x07;
        self.text_direction = match dir {
            1 => VerticalTextMode::VerticalRotateLatin,
            2 => VerticalTextMode::VerticalUprightLatin,
            _ => VerticalTextMode::Horizontal,
        };
        self.line_wrap = CellLineWrap::from_hwp5(((list_attr >> 19) & 0x03) as u8);
        self.cell.vertical_align = match (list_attr >> 21) & 0x03 {
            0 => VerticalAlign::Top,
            2 => VerticalAlign::Bottom,
            _ => VerticalAlign::Center,
        };
    }

    /// Encode HWP 5.0 `LIST_HEADER` upper-16-bit `attr`.
    pub const fn encode_hwp5_list_attr(&self) -> u32 {
        let dir: u32 = match self.text_direction {
            VerticalTextMode::Horizontal => 0,
            VerticalTextMode::VerticalRotateLatin => 1,
            VerticalTextMode::VerticalUprightLatin => 2,
        };
        let lw = self.line_wrap.to_hwp5() as u32;
        let va: u32 = match self.cell.vertical_align {
            VerticalAlign::Top => 0,
            VerticalAlign::Center => 1,
            VerticalAlign::Bottom => 2,
        };
        (dir << 16) | (lw << 19) | (va << 21)
    }

    pub const fn rotation(&self) -> CellRotation {
        CellRotation::from_degrees(self.rotation_deg)
    }
}

impl From<TableCell> for RichTableCell {
    fn from(cell: TableCell) -> Self {
        Self {
            cell,
            rotation_deg: 0,
            text_direction: VerticalTextMode::Horizontal,
            line_wrap: CellLineWrap::Break,
            apply_inner_margin: true,
            protect: false,
            editable: true,
            dirty: false,
            field_name: None,
            diagonal_slash: DiagonalSpec::default(),
            diagonal_backslash: DiagonalSpec::default(),
            diagonal_edge: None,
            raw_list_extra: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TableRow {
    pub cells: Vec<TableCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Table {
    pub id: u32,
    pub row_count: u16,
    pub col_count: u16,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub cell_spacing: HwpUnit,
    pub page_break: TablePageBreak,
    pub repeat_header: bool,
    pub treat_as_char: bool,
    pub wrap_mode: TextWrapMode,
    pub outer_margin: Margins,
    pub border_fill_id: u16,
    pub rows: Vec<TableRow>,
}

impl Table {
    pub fn new_grid(id: u32, row_count: u16, col_count: u16, total_width: HwpUnit) -> Self {
        let cols = col_count.max(1);
        let col_w = HwpUnit::new(total_width.raw() / i32::from(cols));
        let mut rows = Vec::with_capacity(row_count as usize);
        for r in 0..row_count {
            let mut cells = Vec::with_capacity(cols as usize);
            for c in 0..cols {
                let mut cell = TableCell::simple(c, r, col_w, "");
                if r == 0 {
                    cell.border_fill_id = 2;
                    cell.is_header = true;
                }
                cells.push(cell);
            }
            rows.push(TableRow { cells });
        }
        Self {
            id,
            row_count,
            col_count: cols,
            width: total_width,
            height: HwpUnit::new(HwpUnit::from_mm(8.0).raw() * i32::from(row_count)),
            cell_spacing: HwpUnit::ZERO,
            page_break: TablePageBreak::Cell,
            repeat_header: true,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            outer_margin: Margins {
                left: HwpUnit::ZERO,
                right: HwpUnit::ZERO,
                top: HwpUnit::from_mm(1.5),
                bottom: HwpUnit::from_mm(1.5),
            },
            border_fill_id: 1,
            rows,
        }
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<&TableCell> {
        self.rows.get(row).and_then(|r| {
            r.cells
                .iter()
                .find(|c| c.col as usize == col)
                .or_else(|| r.cells.get(col))
        })
    }

    pub fn cell_mut(&mut self, row: usize, col: usize) -> Option<&mut TableCell> {
        self.rows.get_mut(row).and_then(|r| {
            let idx = r
                .cells
                .iter()
                .position(|c| c.col as usize == col)
                .unwrap_or(col);
            r.cells.get_mut(idx)
        })
    }
}

/// Complete lossless `Table` extension pairing `CommonObjAttr`, `CellBreakMode`,
/// `repeat_header`, `inner_margin`, `outer_margin`, `border_fill_id`, `zones`,
/// `caption`, `RichTableCell` grid, and raw HWP 5.0 table attributes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RichTable {
    pub id: u32,
    pub common: CommonObjAttr,
    pub row_count: u16,
    pub col_count: u16,
    pub cell_spacing: HwpUnit,
    pub inner_margin: Margins,
    pub outer_margin: Margins,
    pub row_sizes: Vec<u16>,
    pub border_fill_id: u16,
    pub zones: Vec<TableZone>,
    pub break_mode: CellBreakMode,
    pub repeat_header: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<Caption>,
    pub rows: Vec<Vec<RichTableCell>>,
    pub raw_table_attr: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_table_extra: Vec<u8>,
}

impl Default for RichTable {
    fn default() -> Self {
        Self {
            id: 0,
            common: CommonObjAttr::default(),
            row_count: 0,
            col_count: 0,
            cell_spacing: HwpUnit::ZERO,
            inner_margin: Margins::default(),
            outer_margin: Margins::default(),
            row_sizes: Vec::new(),
            border_fill_id: 1,
            zones: Vec::new(),
            break_mode: CellBreakMode::CellBreak,
            repeat_header: true,
            caption: None,
            rows: Vec::new(),
            raw_table_attr: 0,
            raw_table_extra: Vec::new(),
        }
    }
}

impl RichTable {
    /// Decode HWP 5.0 `TABLE` (`0x4D`) 32-bit `attr` (`bits 0..=1 = break_mode`, `bit 2 = repeat_header`).
    pub fn apply_hwp5_table_attr(&mut self, attr: u32) {
        self.raw_table_attr = attr;
        self.break_mode = CellBreakMode::from_hwp5((attr & 0x03) as u8);
        self.repeat_header = (attr & (1 << 2)) != 0;
    }

    /// Encode HWP 5.0 `TABLE` (`0x4D`) 32-bit `attr`.
    pub const fn encode_hwp5_table_attr(&self) -> u32 {
        let mut attr = self.break_mode.to_hwp5() as u32;
        if self.repeat_header {
            attr |= 1 << 2;
        }
        attr
    }

    /// Downcast to legacy `Table`.
    pub fn to_legacy(&self) -> Table {
        Table {
            id: self.id,
            row_count: self.row_count,
            col_count: self.col_count,
            width: self.common.width,
            height: self.common.height,
            cell_spacing: self.cell_spacing,
            page_break: self.break_mode.to_legacy(),
            repeat_header: self.repeat_header,
            treat_as_char: self.common.treat_as_char,
            wrap_mode: self.common.text_wrap,
            outer_margin: self.outer_margin,
            border_fill_id: self.border_fill_id,
            rows: self
                .rows
                .iter()
                .map(|r| TableRow {
                    cells: r.iter().map(|c| c.cell.clone()).collect(),
                })
                .collect(),
        }
    }
}

impl From<&Table> for RichTable {
    fn from(t: &Table) -> Self {
        let mut common = CommonObjAttr {
            treat_as_char: t.treat_as_char,
            width: t.width,
            height: t.height,
            text_wrap: t.wrap_mode,
            out_margin: t.outer_margin,
            ..CommonObjAttr::default()
        };
        common.raw_attr = common.encode_hwp5_attr();
        let row_sizes = t.rows.iter().map(|r| r.cells.len() as u16).collect();
        let rows = t
            .rows
            .iter()
            .map(|r| r.cells.iter().cloned().map(RichTableCell::from).collect())
            .collect();
        let mut rich = Self {
            id: t.id,
            common,
            row_count: t.row_count,
            col_count: t.col_count,
            cell_spacing: t.cell_spacing,
            inner_margin: Margins::default(),
            outer_margin: t.outer_margin,
            row_sizes,
            border_fill_id: t.border_fill_id,
            zones: Vec::new(),
            break_mode: CellBreakMode::from_legacy(t.page_break),
            repeat_header: t.repeat_header,
            caption: None,
            rows,
            raw_table_attr: 0,
            raw_table_extra: Vec::new(),
        };
        rich.raw_table_attr = rich.encode_hwp5_table_attr();
        rich
    }
}

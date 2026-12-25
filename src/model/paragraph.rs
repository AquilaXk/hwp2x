//! Paragraph, Run, LineSeg, InlineControl, and lossless `ParagraphExt` IR.
//!
//! Preserves 100% backward compatibility with all existing structs and enum variants.

use crate::model::controls::{
    FieldRange, MarkpenMark, NumberingRestart, OrphanFieldEnd, ParameterList, RangeTag,
    RichInlineControl, TabExtendedPayload, TitleMark,
};
use crate::model::preservation::UnknownPreservation;
use crate::model::table::{Table, TextWrapMode};
use crate::model::track_change::TrackChangeMarker;
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};

/// Precomputed HWP 5.0 `PARA_LINE_SEG` entry used for vpos correction & layout reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LineSeg {
    pub text_start_pos: u32,
    pub vpos: HwpUnit,
    pub line_height: HwpUnit,
    pub text_height: HwpUnit,
    pub baseline_distance: HwpUnit,
    pub line_spacing: HwpUnit,
    pub column_start_x: HwpUnit,
    pub segment_width: HwpUnit,
    pub flags: u32,
}

impl LineSeg {
    pub const FLAG_PAGE_START: u32 = 1 << 0;
    pub const FLAG_COLUMN_START: u32 = 1 << 1;
    pub const FLAG_EMPTY_SEGMENT: u32 = 1 << 16;
    pub const FLAG_FIRST_LINE_OF_PARA: u32 = 1 << 17;
    pub const FLAG_LAST_LINE_OF_PARA: u32 = 1 << 18;
    pub const FLAG_AUTO_HYPHEN: u32 = 1 << 19;
    pub const FLAG_INDENTED: u32 = 1 << 20;
    pub const FLAG_PARA_SHAPE_APPLIED: u32 = 1 << 21;

    pub const fn is_page_start(&self) -> bool {
        (self.flags & Self::FLAG_PAGE_START) != 0
    }

    pub const fn is_column_start(&self) -> bool {
        (self.flags & Self::FLAG_COLUMN_START) != 0
    }

    pub const fn is_empty_segment(&self) -> bool {
        (self.flags & Self::FLAG_EMPTY_SEGMENT) != 0
    }

    pub const fn is_first_line_of_para(&self) -> bool {
        (self.flags & Self::FLAG_FIRST_LINE_OF_PARA) != 0
    }

    pub const fn is_last_line_of_para(&self) -> bool {
        (self.flags & Self::FLAG_LAST_LINE_OF_PARA) != 0
    }

    pub const fn is_auto_hyphen(&self) -> bool {
        (self.flags & Self::FLAG_AUTO_HYPHEN) != 0
    }

    pub const fn is_indented(&self) -> bool {
        (self.flags & Self::FLAG_INDENTED) != 0
    }

    pub const fn is_para_shape_applied(&self) -> bool {
        (self.flags & Self::FLAG_PARA_SHAPE_APPLIED) != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FieldKind {
    ClickHere,
    Hyperlink,
    Bookmark,
    Formula,
    Date,
    PageNum,
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldControl {
    pub kind: FieldKind,
    pub name: String,
    pub command: String,
    pub instruction: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EquationObject {
    pub script: String,
    pub base_size: HwpUnit,
    pub color: ColorRef,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub treat_as_char: bool,
}

impl EquationObject {
    pub fn new(script: impl Into<String>) -> Self {
        Self {
            script: script.into(),
            base_size: HwpUnit::from_pt(11.0),
            color: ColorRef::BLACK,
            width: HwpUnit::ZERO,
            height: HwpUnit::ZERO,
            treat_as_char: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PictureObject {
    pub bin_item_id: u16,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub treat_as_char: bool,
    pub wrap_mode: TextWrapMode,
    pub alt_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ShapeKind {
    #[default]
    Rectangle,
    Ellipse,
    Line,
    Polygon,
    Arc,
    Curve,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShapeObject {
    pub kind: ShapeKind,
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub x_offset: HwpUnit,
    pub y_offset: HwpUnit,
    pub stroke_color: ColorRef,
    pub stroke_width: HwpUnit,
    pub fill_color: Option<ColorRef>,
    pub points: Vec<(HwpUnit, HwpUnit)>,
    pub treat_as_char: bool,
    pub wrap_mode: TextWrapMode,
    pub paragraphs: Vec<Paragraph>,
}

impl Default for ShapeObject {
    fn default() -> Self {
        Self {
            kind: ShapeKind::Rectangle,
            width: HwpUnit::from_mm(40.0),
            height: HwpUnit::from_mm(20.0),
            x_offset: HwpUnit::ZERO,
            y_offset: HwpUnit::ZERO,
            stroke_color: ColorRef::BLACK,
            stroke_width: HwpUnit::from_mm(0.25),
            fill_color: None,
            points: Vec::new(),
            treat_as_char: false,
            wrap_mode: TextWrapMode::TopAndBottom,
            paragraphs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextBoxObject {
    pub width: HwpUnit,
    pub height: HwpUnit,
    pub border_fill_id: u16,
    pub treat_as_char: bool,
    pub wrap_mode: TextWrapMode,
    pub paragraphs: Vec<Paragraph>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FootnoteObject {
    pub number: u16,
    pub is_endnote: bool,
    pub paragraphs: Vec<Paragraph>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChartKind {
    #[default]
    Column,
    Bar,
    Line,
    Pie,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChartSeries {
    pub name: String,
    pub values: Vec<f64>,
    pub color: Option<ColorRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChartObject {
    pub title: String,
    pub kind: ChartKind,
    pub categories: Vec<String>,
    pub series: Vec<ChartSeries>,
    pub width: HwpUnit,
    pub height: HwpUnit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmfObject {
    pub bin_item_id: u16,
    pub width: HwpUnit,
    pub height: HwpUnit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum InlineControl {
    Table(Box<Table>),
    Equation(EquationObject),
    Picture(PictureObject),
    Shape(Box<ShapeObject>),
    TextBox(Box<TextBoxObject>),
    Field(FieldControl),
    Footnote(Box<FootnoteObject>),
    Chart(Box<ChartObject>),
    Emf(EmfObject),
    Tab,
    LineBreak,
    PageBreak,
    ColumnBreak,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Run {
    pub char_shape_id: u16,
    pub text: String,
    pub control: Option<InlineControl>,
}

impl Run {
    pub fn text(char_shape_id: u16, text: impl Into<String>) -> Self {
        Self {
            char_shape_id,
            text: text.into(),
            control: None,
        }
    }

    pub fn control(char_shape_id: u16, control: InlineControl) -> Self {
        Self {
            char_shape_id,
            text: String::new(),
            control: Some(control),
        }
    }
}

/// Lossless paragraph extension metadata (`PARA_HEADER` break mask, MSB flag,
/// `RangeTag`s, `FieldRange`s, 7-unit `TAB` payloads, track-change markers,
/// rich inline controls, and unknown record preservation).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ParagraphExt {
    /// HWP 5.0 `PARA_HEADER.column_break_mask` (bit 0 section, bit 1 multi-col, bit 2 page, bit 3 column).
    pub column_break_mask: u8,
    /// `PARA_HEADER.char_count` MSB (`0x8000_0000`) — strictly true on the last paragraph of a list scope.
    pub char_count_msb: bool,
    pub is_merged_by_track: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub range_tags: Vec<RangeTag>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub field_ranges: Vec<FieldRange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_field_ends: Vec<OrphanFieldEnd>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tab_extended: Vec<TabExtendedPayload>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_marks: Vec<TitleMark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markpen_marks: Vec<MarkpenMark>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub track_change_markers: Vec<TrackChangeMarker>,
    pub numbering_restart: NumberingRestart,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ctrl_data_records: Vec<ParameterList>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rich_controls: Vec<RichInlineControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_header_extra: Option<Vec<u8>>,
    #[serde(default)]
    pub preservation: UnknownPreservation,
}

impl ParagraphExt {
    pub const BREAK_SECTION: u8 = 1 << 0;
    pub const BREAK_MULTI_COLUMN: u8 = 1 << 1;
    pub const BREAK_PAGE: u8 = 1 << 2;
    pub const BREAK_COLUMN: u8 = 1 << 3;

    pub const fn encode_char_count(raw_count: u32, is_last_in_scope: bool) -> u32 {
        let masked = raw_count & 0x7FFF_FFFF;
        if is_last_in_scope {
            masked | 0x8000_0000
        } else {
            masked
        }
    }

    pub const fn decode_char_count(wire_count: u32) -> (u32, bool) {
        (wire_count & 0x7FFF_FFFF, (wire_count & 0x8000_0000) != 0)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Paragraph {
    pub id: u32,
    pub para_shape_id: u16,
    pub style_id: u16,
    pub page_break: bool,
    pub column_break: bool,
    pub runs: Vec<Run>,
    pub line_segs: Vec<LineSeg>,
}

impl Paragraph {
    pub fn from_text(text: impl Into<String>) -> Self {
        let s = text.into();
        let runs = if s.is_empty() {
            Vec::new()
        } else {
            vec![Run::text(0, s)]
        };
        Self {
            runs,
            ..Self::default()
        }
    }

    pub fn styled_text(para_shape_id: u16, char_shape_id: u16, text: impl Into<String>) -> Self {
        Self {
            para_shape_id,
            runs: vec![Run::text(char_shape_id, text)],
            ..Self::default()
        }
    }

    pub fn with_table(table: Table) -> Self {
        Self {
            runs: vec![Run::control(0, InlineControl::Table(Box::new(table)))],
            ..Self::default()
        }
    }

    pub fn with_equation(eq: EquationObject) -> Self {
        Self {
            runs: vec![Run::control(0, InlineControl::Equation(eq))],
            ..Self::default()
        }
    }

    /// Returns `true` when HWP 5.0 lossless serialization must omit `PARA_TEXT`
    /// (`char_count == 1` trailing para-break only, zero text and zero controls).
    pub fn should_omit_hwp5_para_text(&self) -> bool {
        self.runs
            .iter()
            .all(|r| r.text.is_empty() && r.control.is_none())
    }

    /// Compute the canonical HWP 5.0 `column_break_mask` from legacy `page_break` and `column_break` flags.
    pub const fn column_break_mask(&self) -> u8 {
        let mut mask = 0u8;
        if self.page_break {
            mask |= ParagraphExt::BREAK_PAGE;
        }
        if self.column_break {
            mask |= ParagraphExt::BREAK_COLUMN;
        }
        mask
    }

    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for run in &self.runs {
            if !run.text.is_empty() {
                out.push_str(&run.text);
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Field(f) => {
                        if !f.text.is_empty() {
                            out.push_str(&f.text);
                        } else if !f.instruction.is_empty() {
                            out.push_str(&f.instruction);
                        }
                    }
                    InlineControl::Equation(eq) => {
                        out.push_str(&eq.script);
                    }
                    InlineControl::TextBox(tb) => {
                        for p in &tb.paragraphs {
                            let pt = p.plain_text();
                            if !pt.is_empty() {
                                if !out.is_empty() {
                                    out.push(' ');
                                }
                                out.push_str(&pt);
                            }
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for p in &sh.paragraphs {
                            let pt = p.plain_text();
                            if !pt.is_empty() {
                                if !out.is_empty() {
                                    out.push(' ');
                                }
                                out.push_str(&pt);
                            }
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        out.push_str(&format!("[{}]", fn_obj.number));
                    }
                    InlineControl::Tab => out.push('\t'),
                    InlineControl::LineBreak => out.push('\n'),
                    _ => {}
                }
            }
        }
        out
    }

    pub fn tables(&self) -> impl Iterator<Item = &Table> {
        self.runs.iter().filter_map(|r| match &r.control {
            Some(InlineControl::Table(t)) => Some(t.as_ref()),
            _ => None,
        })
    }

    pub fn tables_mut(&mut self) -> impl Iterator<Item = &mut Table> {
        self.runs.iter_mut().filter_map(|r| match &mut r.control {
            Some(InlineControl::Table(t)) => Some(t.as_mut()),
            _ => None,
        })
    }
}

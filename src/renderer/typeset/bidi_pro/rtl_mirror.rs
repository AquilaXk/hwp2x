//! RTL Document, Table, Paragraph, Tab Stop, List Hang-Indent & Digit Shaping Mirroring Engine.
//!
//! Provides both standalone layout-geometry mirroring and direct clean-room adapters for
//! `crate::model` document primitives (`Table`, `BorderFill`, `RichBorderFill`, `TableZone`,
//! `ParaShape`, `RichTabDef`, `Margins`, `Alignment`, `TabAlign`):
//! - **RTL Table Mirroring**: Reverses visual column order while preserving `col_span` and
//!   `row_span` merged-cell geometry, swaps `left` ↔ `right` borders and cell inner margins,
//!   and flips diagonal slash/backslash borders.
//! - **Paragraph, Margin, Alignment & Tab Mirroring**: Swaps horizontal margins and paragraph
//!   borders, mirrors logical `Left` ↔ `Right` alignment and tab stops relative to container
//!   width, and reverses multi-column strip progression right-to-left.
//! - **List Bullet / Numbering Hang-Indent Mirroring**: Flips the hanging marker gutter from
//!   left to right in RTL, wraps markers with UAX #9 directional isolates (`RLI`/`PDI`), and
//!   formats Arabic-Indic, Extended Arabic-Indic (Persian/Urdu), Arabic Abjad, and Hebrew
//!   Gematria (with traditional `טו`/`טז` substitutions for 15 and 16) list counters.
//! - **Digit Script Conversion & Contextual Shaping**: Bidirectional conversion between
//!   European (`0-9`), Arabic-Indic (`٠١٢٣٤٥٦٧٨٩`), and Extended Arabic-Indic (`۰۱۲۳۴۵۶۷۸۹`)
//!   digits, plus contextual Arabic digit shaping and numeric punctuation localization.

use super::BidiClass;
use super::class_tables::bidi_class;
use crate::model::{
    Alignment, BorderFill, ParaShape, RichBorderFill, RichTabDef, RichTabStop, TabAlign, Table,
    TableZone,
};
use crate::units::{HwpUnit, Margins};
use serde::{Deserialize, Serialize};

/// Unicode Right-to-Left Isolate (`U+2067`).
const CHAR_RLI: char = '\u{2067}';
/// Unicode Left-to-Right Isolate (`U+2066`).
const CHAR_LRI: char = '\u{2066}';
/// Unicode Pop Directional Isolate (`U+2069`).
const CHAR_PDI: char = '\u{2069}';

// ============================================================================
// Core Mirroring Enums & Specs
// ============================================================================

/// Layout mirroring direction (`Ltr` = identity, `Rtl` = horizontally mirrored).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum MirrorDirection {
    #[default]
    Ltr,
    Rtl,
}

impl MirrorDirection {
    #[inline]
    pub const fn is_rtl(self) -> bool {
        matches!(self, Self::Rtl)
    }

    #[inline]
    pub const fn is_ltr(self) -> bool {
        matches!(self, Self::Ltr)
    }
}

/// Target digit script policy for digit conversion & contextual shaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DigitScript {
    /// Western / European ASCII digits (`0123456789`).
    #[default]
    European,
    /// Arabic-Indic digits (`٠١٢٣٤٥٦٧٨٩`, `U+0660..=U+0669`).
    ArabicIndic,
    /// Extended Arabic-Indic / Persian / Urdu digits (`۰۱۲۳۴۵۶۷۸۹`, `U+06F0..=U+06F9`).
    ExtendedArabicIndic,
    /// Contextual shaping: converts ASCII digits following strong Arabic (`AL`) to Arabic-Indic,
    /// leaving digits following Latin/Hangul/Hebrew as European.
    ContextualArabicIndic,
    /// Contextual shaping: converts ASCII digits following strong Arabic (`AL`) to Extended
    /// Arabic-Indic (`۰-۹`), leaving digits following Latin/Hangul/Hebrew as European.
    ContextualExtendedArabicIndic,
}

/// Numbering counter styles commonly used in RTL Arabic, Persian, and Hebrew lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RtlCounterStyle {
    /// Arabic-Indic decimal digits (`١`, `٢`, `٣`, ...).
    #[default]
    ArabicIndicDecimal,
    /// Extended Arabic-Indic decimal digits (`۱`, `۲`, `۳`, ...).
    ExtendedArabicIndicDecimal,
    /// Traditional Arabic Abjad alphabetic numbering (`أ`, `ب`, `ج`, ...).
    ArabicAbjad,
    /// Traditional Hebrew Gematria numbering (`א`, `ב`, ..., `טו`, `טז`, ...).
    HebrewGematria,
    /// Standard European ASCII decimal (`1`, `2`, `3`, ...).
    EuropeanDecimal,
}

// ============================================================================
// Standalone Table Grid & Cell Border Mirroring
// ============================================================================

/// Lightweight border edge specification for standalone layout mirroring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BorderEdgeSpec {
    pub style_code: u8,
    pub width_hwp: i32,
    pub color_rgb: u32,
}

/// Four-sided cell border + diagonal specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CellBorders {
    pub left: BorderEdgeSpec,
    pub right: BorderEdgeSpec,
    pub top: BorderEdgeSpec,
    pub bottom: BorderEdgeSpec,
    pub slash_diagonal: bool,
    pub backslash_diagonal: bool,
}

impl CellBorders {
    /// Mirror `left` ↔ `right` and `slash_diagonal` ↔ `backslash_diagonal` when `dir == Rtl`.
    #[inline]
    pub const fn mirrored(self, dir: MirrorDirection) -> Self {
        if dir.is_ltr() {
            return self;
        }
        Self {
            left: self.right,
            right: self.left,
            top: self.top,
            bottom: self.bottom,
            slash_diagonal: self.backslash_diagonal,
            backslash_diagonal: self.slash_diagonal,
        }
    }
}

/// Input logical cell specification for [`mirror_table_grid`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogicalTableCellSpec {
    pub row: u16,
    pub col: u16,
    pub row_span: u16,
    pub col_span: u16,
    pub width_px: f64,
    pub height_px: f64,
    pub borders: CellBorders,
    pub margin_left_px: f64,
    pub margin_right_px: f64,
    pub margin_top_px: f64,
    pub margin_bottom_px: f64,
    pub label: String,
}

/// Resolved visual table cell produced by [`mirror_table_grid`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirroredTableCell {
    pub logical_row: u16,
    pub logical_col: u16,
    pub visual_col: u16,
    pub row_span: u16,
    pub col_span: u16,
    pub visual_x: f64,
    pub width_px: f64,
    pub height_px: f64,
    pub borders: CellBorders,
    pub margin_left_px: f64,
    pub margin_right_px: f64,
    pub margin_top_px: f64,
    pub margin_bottom_px: f64,
    pub label: String,
}

/// Complete mirrored table layout with visual column widths and positioned cells.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirroredTableLayout {
    pub direction: MirrorDirection,
    pub total_cols: u16,
    pub total_rows: u16,
    pub table_x: f64,
    pub table_width: f64,
    pub column_widths_visual: Vec<f64>,
    pub cells: Vec<MirroredTableCell>,
}

/// Mirror a logical table grid (supporting arbitrary `col_span` / `row_span` merged cells)
/// into visual coordinates, reversing column order, swapping `left` ↔ `right` borders and
/// inner margins, and sorting cells by `(logical_row, visual_col)`.
pub fn mirror_table_grid(
    col_widths: &[f64],
    cells: &[LogicalTableCellSpec],
    table_x: f64,
    dir: MirrorDirection,
) -> MirroredTableLayout {
    let total_cols = col_widths.len() as u16;
    let total_rows = cells
        .iter()
        .map(|c| c.row.saturating_add(c.row_span.max(1)))
        .max()
        .unwrap_or(0);

    // Prefix sums of logical column X offsets.
    let mut logical_col_x = Vec::with_capacity(col_widths.len() + 1);
    let mut acc = 0.0f64;
    logical_col_x.push(0.0);
    for &w in col_widths {
        acc += w.max(0.0);
        logical_col_x.push(acc);
    }
    let table_width = acc;

    let column_widths_visual: Vec<f64> = if dir.is_rtl() {
        col_widths.iter().rev().copied().collect()
    } else {
        col_widths.to_vec()
    };

    let mut mirrored_cells = Vec::with_capacity(cells.len());
    for cell in cells {
        let span_c = cell.col_span.max(1);
        let span_r = cell.row_span.max(1);
        let col_start = (cell.col as usize).min(col_widths.len());
        let col_end = col_start
            .saturating_add(span_c as usize)
            .min(col_widths.len());

        let logical_start_x = logical_col_x.get(col_start).copied().unwrap_or(0.0);
        let computed_span_width =
            (logical_col_x.get(col_end).copied().unwrap_or(table_width) - logical_start_x).max(0.0);
        let effective_w = if cell.width_px > 0.0 {
            cell.width_px
        } else {
            computed_span_width
        };

        let (visual_col, visual_x, m_left, m_right) = if dir.is_rtl() {
            let v_col = total_cols.saturating_sub(cell.col.saturating_add(span_c));
            let v_x = table_x + (table_width - (logical_start_x + effective_w)).max(0.0);
            (v_col, v_x, cell.margin_right_px, cell.margin_left_px)
        } else {
            (
                cell.col,
                table_x + logical_start_x,
                cell.margin_left_px,
                cell.margin_right_px,
            )
        };

        mirrored_cells.push(MirroredTableCell {
            logical_row: cell.row,
            logical_col: cell.col,
            visual_col,
            row_span: span_r,
            col_span: span_c,
            visual_x,
            width_px: effective_w,
            height_px: cell.height_px,
            borders: cell.borders.mirrored(dir),
            margin_left_px: m_left,
            margin_right_px: m_right,
            margin_top_px: cell.margin_top_px,
            margin_bottom_px: cell.margin_bottom_px,
            label: cell.label.clone(),
        });
    }

    mirrored_cells.sort_by_key(|c| (c.logical_row, c.visual_col));

    MirroredTableLayout {
        direction: dir,
        total_cols,
        total_rows,
        table_x,
        table_width,
        column_widths_visual,
        cells: mirrored_cells,
    }
}

// ============================================================================
// Direct `crate::model` Document Adapters
// ============================================================================

/// Mirror a [`Table`] model in-place into a new visual [`Table`] for `dir`.
///
/// When `dir == Rtl`:
/// - Swaps `outer_margin.left` ↔ `outer_margin.right`.
/// - Reverses every cell's column coordinate `col = col_count - (cell.col + cell.col_span)`.
/// - Swaps each cell's inner `margin.left` ↔ `margin.right`.
/// - Reorders each row's cell vector by ascending visual `col`.
pub fn mirror_model_table(table: &Table, dir: MirrorDirection) -> Table {
    let mut out = table.clone();
    if dir.is_ltr() {
        return out;
    }
    out.outer_margin = mirror_model_margins(out.outer_margin, dir);
    let total_cols = out.col_count;
    for row in &mut out.rows {
        for cell in &mut row.cells {
            let span = cell.col_span.max(1);
            cell.col = total_cols.saturating_sub(cell.col.saturating_add(span));
            cell.margin = mirror_model_margins(cell.margin, dir);
        }
        row.cells.sort_by_key(|c| c.col);
    }
    out
}

/// Mirror a [`BorderFill`] (`left` ↔ `right`) when `dir == Rtl`.
pub fn mirror_model_border_fill(bf: &BorderFill, dir: MirrorDirection) -> BorderFill {
    let mut out = bf.clone();
    if dir.is_rtl() {
        std::mem::swap(&mut out.left, &mut out.right);
    }
    out
}

/// Mirror a [`RichBorderFill`] (`left` ↔ `right`, `slash_diagonal` ↔ `backslash_diagonal`)
/// when `dir == Rtl`.
pub fn mirror_model_rich_border_fill(bf: &RichBorderFill, dir: MirrorDirection) -> RichBorderFill {
    let mut out = bf.clone();
    if dir.is_rtl() {
        std::mem::swap(&mut out.left, &mut out.right);
        std::mem::swap(&mut out.slash_diagonal, &mut out.backslash_diagonal);
    }
    out
}

/// Mirror a [`TableZone`] column span across `total_cols` when `dir == Rtl`.
pub fn mirror_model_table_zone(
    zone: TableZone,
    total_cols: u16,
    dir: MirrorDirection,
) -> TableZone {
    if dir.is_ltr() || total_cols == 0 {
        return zone;
    }
    let last_col = total_cols - 1;
    let new_start = last_col.saturating_sub(zone.end_col.min(last_col));
    let new_end = last_col.saturating_sub(zone.start_col.min(last_col));
    TableZone {
        start_col: new_start,
        end_col: new_end,
        ..zone
    }
}

/// Mirror horizontal [`Margins`] (`left` ↔ `right`) when `dir == Rtl`.
#[inline]
pub const fn mirror_model_margins(margins: Margins, dir: MirrorDirection) -> Margins {
    if dir.is_ltr() {
        return margins;
    }
    Margins {
        left: margins.right,
        right: margins.left,
        top: margins.top,
        bottom: margins.bottom,
    }
}

/// Mirror paragraph horizontal [`Alignment`] (`Left` ↔ `Right`) when `dir == Rtl`.
#[inline]
pub const fn mirror_alignment(align: Alignment, dir: MirrorDirection) -> Alignment {
    if dir.is_ltr() {
        return align;
    }
    match align {
        Alignment::Left => Alignment::Right,
        Alignment::Right => Alignment::Left,
        other => other,
    }
}

/// Mirror [`TabAlign`] (`Left` ↔ `Right`, keeping `Center` and `Decimal`) when `dir == Rtl`.
#[inline]
pub const fn mirror_tab_align(align: TabAlign, dir: MirrorDirection) -> TabAlign {
    if dir.is_ltr() {
        return align;
    }
    match align {
        TabAlign::Left => TabAlign::Right,
        TabAlign::Right => TabAlign::Left,
        other => other,
    }
}

/// Mirror a [`ParaShape`] (`margin_left` ↔ `margin_right`, `border_spacing.left` ↔ `right`,
/// and `Left` ↔ `Right` alignment) when `dir == Rtl`.
pub fn mirror_model_para_shape(ps: &ParaShape, dir: MirrorDirection) -> ParaShape {
    let mut out = ps.clone();
    if dir.is_ltr() {
        return out;
    }
    std::mem::swap(&mut out.margin_left, &mut out.margin_right);
    out.border_spacing = mirror_model_margins(out.border_spacing, dir);
    out.alignment = mirror_alignment(out.alignment, dir);
    out
}

/// Mirror a [`RichTabDef`] relative to `content_width` when `dir == Rtl`:
/// swaps `auto_tab_left` ↔ `auto_tab_right`, maps each stop `pos -> content_width - pos`,
/// flips `TabAlign::Left` ↔ `TabAlign::Right`, and sorts stops in ascending position order.
pub fn mirror_model_tab_def(
    tab_def: &RichTabDef,
    content_width: HwpUnit,
    dir: MirrorDirection,
) -> RichTabDef {
    let mut out = tab_def.clone();
    if dir.is_ltr() {
        return out;
    }
    std::mem::swap(&mut out.auto_tab_left, &mut out.auto_tab_right);
    let max_raw = content_width.raw().max(0);
    out.stops = out
        .stops
        .into_iter()
        .map(|stop| RichTabStop {
            position: HwpUnit::new((max_raw - stop.position.raw()).max(0)),
            align: mirror_tab_align(stop.align, dir),
            leader: stop.leader,
        })
        .collect();
    out.stops.sort_by_key(|s| s.position.raw());
    out
}

// ============================================================================
// Pixel-Space Paragraph, Tab Stop, List Hang-Indent & Page Column Mirroring
// ============================================================================

/// Pixel-space paragraph box specification for layout mirroring.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ParagraphMirrorSpec {
    pub margin_left_px: f64,
    pub margin_right_px: f64,
    pub first_line_indent_px: f64,
    pub hanging_indent_px: f64,
    pub border_left_px: f64,
    pub border_right_px: f64,
    pub alignment: Alignment,
}

/// Mirror a [`ParagraphMirrorSpec`] horizontally when `dir == Rtl`.
pub fn mirror_paragraph_spec(
    spec: &ParagraphMirrorSpec,
    dir: MirrorDirection,
) -> ParagraphMirrorSpec {
    if dir.is_ltr() {
        return *spec;
    }
    ParagraphMirrorSpec {
        margin_left_px: spec.margin_right_px,
        margin_right_px: spec.margin_left_px,
        first_line_indent_px: spec.first_line_indent_px,
        hanging_indent_px: spec.hanging_indent_px,
        border_left_px: spec.border_right_px,
        border_right_px: spec.border_left_px,
        alignment: mirror_alignment(spec.alignment, dir),
    }
}

/// Mirror pixel-space tab stop pairs `(x_px, align)` relative to `content_width_px`.
pub fn mirror_tab_positions_px(
    stops: &[(f64, TabAlign)],
    content_width_px: f64,
    dir: MirrorDirection,
) -> Vec<(f64, TabAlign)> {
    if dir.is_ltr() {
        return stops.to_vec();
    }
    let width = content_width_px.max(0.0);
    let mut mirrored: Vec<(f64, TabAlign)> = stops
        .iter()
        .map(|&(pos, align)| ((width - pos).max(0.0), mirror_tab_align(align, dir)))
        .collect();
    mirrored.sort_by(|a, b| a.0.total_cmp(&b.0));
    mirrored
}

/// Resolved geometry for a bulleted or numbered list item with mirrored hanging indent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListHangLayout {
    pub direction: MirrorDirection,
    /// Left visual boundary of the paragraph body text block.
    pub content_left_x: f64,
    /// Right visual boundary of the paragraph body text block.
    pub content_right_x: f64,
    /// Left visual X coordinate of the marker/bullet gutter box.
    pub marker_box_x: f64,
    /// Width of the marker/bullet gutter box.
    pub marker_box_width: f64,
    /// Visual X coordinate where the first line of list body text begins (left edge in LTR,
    /// right edge in RTL).
    pub text_start_x: f64,
    /// Offset of the first line relative to subsequent wrapped lines (signed toward start edge).
    pub first_line_offset_x: f64,
    /// Raw marker string (e.g., `"•"`, `"1."`, `"١."`).
    pub marker_text: String,
    /// Directionally isolated marker string (`RLI ... PDI` in RTL, `LRI ... PDI` in LTR) so
    /// trailing punctuation like `.` or `)` never jumps to the wrong side.
    pub isolated_marker_text: String,
}

/// Wrap a list marker string with UAX #9 directional isolate controls (`RLI`/`LRI` + `PDI`).
pub fn isolate_list_marker(marker: &str, dir: MirrorDirection) -> String {
    let mut out = String::with_capacity(marker.len() + 6);
    out.push(if dir.is_rtl() { CHAR_RLI } else { CHAR_LRI });
    out.push_str(marker);
    out.push(CHAR_PDI);
    out
}

/// Compute mirrored list bullet / numbering hanging-indent geometry.
///
/// - In **LTR**: marker sits on the left (`container_left_x + indent_px`), body text occupies
///   `[container_left_x + indent_px + hang_width_px, container_left_x + container_width]`.
/// - In **RTL**: marker flips to the right (`container_right_x - indent_px - hang_width_px`),
///   body text occupies `[container_left_x, container_right_x - indent_px - hang_width_px]`,
///   and `text_start_x` is the right edge of the body text box.
pub fn mirror_list_hang_layout(
    container_left_x: f64,
    container_width: f64,
    indent_px: f64,
    hang_width_px: f64,
    marker_text: &str,
    dir: MirrorDirection,
) -> ListHangLayout {
    let width = container_width.max(0.0);
    let indent = indent_px.max(0.0);
    let hang = hang_width_px.max(0.0);
    let container_right_x = container_left_x + width;
    let isolated_marker_text = isolate_list_marker(marker_text, dir);

    if dir.is_ltr() {
        let marker_box_x = container_left_x + indent;
        let content_left_x = (marker_box_x + hang).min(container_right_x);
        ListHangLayout {
            direction: dir,
            content_left_x,
            content_right_x: container_right_x,
            marker_box_x,
            marker_box_width: hang,
            text_start_x: content_left_x,
            first_line_offset_x: -hang,
            marker_text: marker_text.to_string(),
            isolated_marker_text,
        }
    } else {
        let marker_box_x = (container_right_x - indent - hang).max(container_left_x);
        let content_right_x = marker_box_x;
        ListHangLayout {
            direction: dir,
            content_left_x: container_left_x,
            content_right_x,
            marker_box_x,
            marker_box_width: hang,
            text_start_x: content_right_x,
            first_line_offset_x: hang,
            marker_text: marker_text.to_string(),
            isolated_marker_text,
        }
    }
}

/// A single column strip in a multi-column page layout.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MirroredColumnStrip {
    pub logical_index: usize,
    pub visual_index: usize,
    pub x: f64,
    pub width: f64,
}

/// Lay out multi-column page strips left-to-right (LTR) or right-to-left (RTL), where
/// `logical_index == 0` is the rightmost column in RTL documents.
pub fn mirror_page_columns(
    col_widths: &[f64],
    gap_px: f64,
    origin_x: f64,
    dir: MirrorDirection,
) -> Vec<MirroredColumnStrip> {
    let n = col_widths.len();
    if n == 0 {
        return Vec::new();
    }
    let gap = gap_px.max(0.0);
    let mut strips = Vec::with_capacity(n);
    let mut cur_x = origin_x;

    if dir.is_ltr() {
        for (idx, &w) in col_widths.iter().enumerate() {
            let width = w.max(0.0);
            strips.push(MirroredColumnStrip {
                logical_index: idx,
                visual_index: idx,
                x: cur_x,
                width,
            });
            cur_x += width + gap;
        }
    } else {
        for (vis_idx, (log_idx, &w)) in col_widths.iter().enumerate().rev().enumerate() {
            let width = w.max(0.0);
            strips.push(MirroredColumnStrip {
                logical_index: log_idx,
                visual_index: vis_idx,
                x: cur_x,
                width,
            });
            cur_x += width + gap;
        }
    }

    strips
}

// ============================================================================
// RTL List Counter Formatters (Arabic-Indic, Extended, Abjad, Hebrew Gematria)
// ============================================================================

/// Format a positive integer counter (`1..`) in an RTL list numbering style.
pub fn format_rtl_counter(value: u32, style: RtlCounterStyle) -> String {
    match style {
        RtlCounterStyle::EuropeanDecimal => value.to_string(),
        RtlCounterStyle::ArabicIndicDecimal => european_to_arabic_indic(&value.to_string()),
        RtlCounterStyle::ExtendedArabicIndicDecimal => {
            european_to_extended_arabic_indic(&value.to_string())
        }
        RtlCounterStyle::ArabicAbjad => format_arabic_abjad(value),
        RtlCounterStyle::HebrewGematria => format_hebrew_gematria(value),
    }
}

/// Traditional Arabic Abjad numeral system (values `1..=1999`, falling back to Arabic-Indic
/// decimal for `0` or `>= 2000`).
fn format_arabic_abjad(value: u32) -> String {
    if value == 0 || value >= 2000 {
        return european_to_arabic_indic(&value.to_string());
    }
    const THOUSANDS: &[(u32, char)] = &[(1000, 'غ')];
    const HUNDREDS: &[(u32, char)] = &[
        (900, 'ظ'),
        (800, 'ض'),
        (700, 'ذ'),
        (600, 'خ'),
        (500, 'ث'),
        (400, 'ت'),
        (300, 'ش'),
        (200, 'ر'),
        (100, 'ق'),
    ];
    const TENS: &[(u32, char)] = &[
        (90, 'ص'),
        (80, 'ف'),
        (70, 'ع'),
        (60, 'س'),
        (50, 'ن'),
        (40, 'م'),
        (30, 'ل'),
        (20, 'ك'),
        (10, 'ي'),
    ];
    const ONES: &[(u32, char)] = &[
        (9, 'ط'),
        (8, 'ح'),
        (7, 'ز'),
        (6, 'و'),
        (5, 'ه'),
        (4, 'د'),
        (3, 'ج'),
        (2, 'ب'),
        (1, 'أ'),
    ];

    let mut rem = value;
    let mut out = String::new();
    for table in [THOUSANDS, HUNDREDS, TENS, ONES] {
        for &(v, ch) in table {
            if rem >= v {
                out.push(ch);
                rem -= v;
                break;
            }
        }
    }
    out
}

/// Traditional Hebrew Gematria numeral system (values `1..=999`, with standard `טו` for 15
/// and `טז` for 16).
fn format_hebrew_gematria(value: u32) -> String {
    if value == 0 || value >= 1000 {
        return value.to_string();
    }
    const HUNDREDS: &[(u32, &str)] = &[(400, "ת"), (300, "ש"), (200, "ר"), (100, "ק")];
    const TENS: &[(u32, char)] = &[
        (90, 'צ'),
        (80, 'פ'),
        (70, 'ע'),
        (60, 'ס'),
        (50, 'נ'),
        (40, 'מ'),
        (30, 'ל'),
        (20, 'כ'),
        (10, 'י'),
    ];
    const ONES: &[(u32, char)] = &[
        (9, 'ט'),
        (8, 'ח'),
        (7, 'ז'),
        (6, 'ו'),
        (5, 'ה'),
        (4, 'ד'),
        (3, 'ג'),
        (2, 'ב'),
        (1, 'א'),
    ];

    let mut rem = value;
    let mut out = String::new();
    for &(v, s) in HUNDREDS {
        while rem >= v {
            out.push_str(s);
            rem -= v;
        }
    }
    // Traditional Jewish convention: 15 = טו (9+6), 16 = טז (9+7).
    if rem == 15 {
        out.push_str("טו");
        return out;
    }
    if rem == 16 {
        out.push_str("טז");
        return out;
    }
    for &(v, ch) in TENS {
        if rem >= v {
            out.push(ch);
            rem -= v;
            break;
        }
    }
    for &(v, ch) in ONES {
        if rem >= v {
            out.push(ch);
            break;
        }
    }
    out
}

// ============================================================================
// European ↔ Arabic-Indic / Extended Arabic-Indic Digit Conversion
// ============================================================================

/// Convert ASCII European digits (`0-9`) to Arabic-Indic digits (`٠١٢٣٤٥٦٧٨٩`).
/// Also normalizes Extended Arabic-Indic digits (`۰-۹`) to Arabic-Indic.
pub fn european_to_arabic_indic(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for ch in text.chars() {
        out.push(map_char_to_arabic_indic(ch));
    }
    out
}

/// Convert ASCII European digits (`0-9`) to Extended Arabic-Indic / Persian digits (`۰۱۲۳۴۵۶۷۸۹`).
/// Also normalizes Arabic-Indic digits (`٠-٩`) to Extended Arabic-Indic.
pub fn european_to_extended_arabic_indic(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for ch in text.chars() {
        out.push(map_char_to_extended_arabic_indic(ch));
    }
    out
}

/// Convert Arabic-Indic (`٠-٩`) and Extended Arabic-Indic (`۰-۹`) digits back to European ASCII (`0-9`).
pub fn arabic_digits_to_european(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        out.push(map_char_to_european_digit(ch));
    }
    out
}

/// Convert digits in `text` according to [`DigitScript`] (including contextual Arabic shaping).
pub fn convert_digits(text: &str, script: DigitScript) -> String {
    match script {
        DigitScript::European => arabic_digits_to_european(text),
        DigitScript::ArabicIndic => european_to_arabic_indic(text),
        DigitScript::ExtendedArabicIndic => european_to_extended_arabic_indic(text),
        DigitScript::ContextualArabicIndic => shape_digits_contextual(text, false),
        DigitScript::ContextualExtendedArabicIndic => shape_digits_contextual(text, true),
    }
}

/// Context-sensitive digit shaping: converts European digits to Arabic-Indic (`extended = false`)
/// or Extended Arabic-Indic (`extended = true`) only when the nearest preceding strong character
/// is `BidiClass::AL` (Arabic/Syriac/Thaana). Digits preceded by Latin, Hangul, CJK, or Hebrew
/// remain European (`0-9`).
fn shape_digits_contextual(text: &str, extended: bool) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut last_strong: Option<BidiClass> = None;

    for ch in text.chars() {
        let cls = bidi_class(ch);
        if cls.is_strong() {
            last_strong = Some(cls);
            out.push(ch);
            continue;
        }
        if ch.is_ascii_digit() && last_strong == Some(BidiClass::AL) {
            if extended {
                out.push(map_char_to_extended_arabic_indic(ch));
            } else {
                out.push(map_char_to_arabic_indic(ch));
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Localize numeric separators and percent signs alongside digit conversion:
/// - To Arabic scripts: decimal `.` -> `٫` (`U+066B`), thousands `,` -> `٬` (`U+066C`) when
///   flanked by digits, and `%` -> `٪` (`U+066A`) when adjacent to a digit.
/// - To European: `٫` -> `.`, `٬` -> `,`, `٪` -> `%`.
pub fn localize_numeric_punctuation(text: &str, script: DigitScript) -> String {
    let converted = convert_digits(text, script);
    let chars: Vec<char> = converted.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(converted.len() + 8);

    let to_arabic = matches!(
        script,
        DigitScript::ArabicIndic
            | DigitScript::ExtendedArabicIndic
            | DigitScript::ContextualArabicIndic
            | DigitScript::ContextualExtendedArabicIndic
    );

    for (i, &ch) in chars.iter().enumerate() {
        let prev_is_arabic_digit = i > 0 && is_arabic_or_extended_digit(chars[i - 1]);
        let next_is_arabic_digit = i + 1 < n && is_arabic_or_extended_digit(chars[i + 1]);

        if to_arabic {
            match ch {
                '.' if prev_is_arabic_digit && next_is_arabic_digit => out.push('\u{066B}'),
                ',' if prev_is_arabic_digit && next_is_arabic_digit => out.push('\u{066C}'),
                '%' if prev_is_arabic_digit || next_is_arabic_digit => out.push('\u{066A}'),
                other => out.push(other),
            }
        } else {
            match ch {
                '\u{066B}' => out.push('.'),
                '\u{066C}' => out.push(','),
                '\u{066A}' => out.push('%'),
                other => out.push(other),
            }
        }
    }

    out
}

#[inline]
const fn is_arabic_or_extended_digit(ch: char) -> bool {
    matches!(ch as u32, 0x0660..=0x0669 | 0x06F0..=0x06F9)
}

#[inline]
fn map_char_to_arabic_indic(ch: char) -> char {
    let cp = ch as u32;
    let digit = match cp {
        0x0030..=0x0039 => cp - 0x0030,
        0x06F0..=0x06F9 => cp - 0x06F0,
        _ => return ch,
    };
    char::from_u32(0x0660 + digit).unwrap_or(ch)
}

#[inline]
fn map_char_to_extended_arabic_indic(ch: char) -> char {
    let cp = ch as u32;
    let digit = match cp {
        0x0030..=0x0039 => cp - 0x0030,
        0x0660..=0x0669 => cp - 0x0660,
        _ => return ch,
    };
    char::from_u32(0x06F0 + digit).unwrap_or(ch)
}

#[inline]
fn map_char_to_european_digit(ch: char) -> char {
    let cp = ch as u32;
    let digit = match cp {
        0x0660..=0x0669 => cp - 0x0660,
        0x06F0..=0x06F9 => cp - 0x06F0,
        _ => return ch,
    };
    char::from_u32(0x0030 + digit).unwrap_or(ch)
}

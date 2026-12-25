//! Table Caption (`표 캡션`) Geometry, Keep-With-Table Glue & Auto-Numbering Engine.
//!
//! Supports:
//! - All 4 Hancom attachment sides ([`CaptionSide::Top`], [`CaptionSide::Bottom`],
//!   [`CaptionSide::Left`], [`CaptionSide::Right`]) with configurable `gap` and
//!   [`CaptionWidthMode`] (`AutoWidth`, `FullSize`, `Explicit`).
//! - Keep-with-table pagination glue preventing orphaned top captions at page bottoms and
//!   orphaned bottom captions at page tops.
//! - Automatic sequential and chapter-prefixed table numbering (`표 1`, `Table 1-1`, etc.)
//!   leveraging all Hancom [`NumberFormat`] variants.
//! - Continuation caption suffixes (`표 1 (계속)`, `Table 1-1 (continued)`) across multi-page slices.

use crate::model::docinfo::NumberFormat;
use crate::model::shapes::{Caption, CaptionSide};
use crate::model::table::VerticalAlign;
use crate::renderer::float_placement::anchor::hwp_unit_to_px;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::nested_solver::CellTextDemand;
use super::{TableMarginsPx, TableNodeId, rect_bottom, rect_right, rect_union};

const CAPTION_EPS: f64 = 1e-6;

/// Default width (px) allocated to `Left`/`Right` side captions when no explicit width is set.
pub const DEFAULT_SIDE_CAPTION_WIDTH_PX: f64 = 120.0;

/// Width determination mode for table captions.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub enum CaptionWidthMode {
    /// Shrink-wrap to natural text width (capped at table width for Top/Bottom or default side cap for Left/Right).
    #[default]
    AutoWidth,
    /// Span the host table's full outer dimension including outer margins (`full_size = true` in HWP).
    FullSize,
    /// Use an explicit pixel width override.
    Explicit(f64),
}

/// Horizontal alignment of a `Top` or `Bottom` caption when narrower than the host table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CaptionHorzAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Formatting template for automatic table sequence numbering and continuation suffixes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionNumberingStyle {
    /// Leading label prefix (e.g., `"표 "` or `"Table "`).
    pub prefix: String,
    /// Trailing delimiter after the number (e.g., `""` or `":"`).
    pub suffix: String,
    /// Separator between chapter number and table index when chapter-prefixed (e.g., `"-"` -> `"1-1"`).
    pub chapter_separator: String,
    /// Include chapter prefix (`Table 1-1` / `표 1-1`) when `true`.
    pub include_chapter_prefix: bool,
    /// Reset table counter to `1` whenever entering a new chapter.
    pub reset_per_chapter: bool,
    /// Hancom numbering format for the table index.
    pub number_format: NumberFormat,
    /// Hancom numbering format for the chapter index.
    pub chapter_format: NumberFormat,
    /// Suffix appended on continuation slices (`slice_index >= 1`), e.g. `" (계속)"`.
    pub continuation_suffix: String,
}

impl Default for CaptionNumberingStyle {
    fn default() -> Self {
        Self::korean_default()
    }
}

impl CaptionNumberingStyle {
    /// Standard Korean institutional style: `"표 1"` and `"표 1 (계속)"`.
    pub fn korean_default() -> Self {
        Self {
            prefix: "표 ".to_string(),
            suffix: String::new(),
            chapter_separator: "-".to_string(),
            include_chapter_prefix: false,
            reset_per_chapter: false,
            number_format: NumberFormat::Digit,
            chapter_format: NumberFormat::Digit,
            continuation_suffix: " (계속)".to_string(),
        }
    }

    /// Korean chapter-prefixed style: `"표 1-1"` and `"표 1-1 (계속)"`.
    pub fn korean_chapter() -> Self {
        Self {
            include_chapter_prefix: true,
            reset_per_chapter: true,
            ..Self::korean_default()
        }
    }

    /// English default style: `"Table 1"` and `"Table 1 (continued)"`.
    pub fn english_default() -> Self {
        Self {
            prefix: "Table ".to_string(),
            suffix: String::new(),
            chapter_separator: "-".to_string(),
            include_chapter_prefix: false,
            reset_per_chapter: false,
            number_format: NumberFormat::Digit,
            chapter_format: NumberFormat::Digit,
            continuation_suffix: " (continued)".to_string(),
        }
    }

    /// English chapter-prefixed style: `"Table 1-1"` and `"Table 1-1 (continued)"`.
    pub fn english_chapter() -> Self {
        Self {
            include_chapter_prefix: true,
            reset_per_chapter: true,
            ..Self::english_default()
        }
    }

    /// Format the base label (e.g. `"표 1"` or `"Table 1-1"`) for `(chapter, seq)`.
    pub fn format_base_label(&self, chapter: u32, seq: u32) -> String {
        let num_str = self.number_format.format_number(seq.max(1), None);
        if self.include_chapter_prefix {
            let chap_str = self.chapter_format.format_number(chapter.max(1), None);
            format!(
                "{}{}{}{}{}",
                self.prefix, chap_str, self.chapter_separator, num_str, self.suffix
            )
        } else {
            format!("{}{}{}", self.prefix, num_str, self.suffix)
        }
    }

    /// Format the continuation label (e.g. `"표 1 (계속)"` or `"Table 1-1 (continued)"`).
    pub fn format_continuation_label(&self, chapter: u32, seq: u32) -> String {
        let base = self.format_base_label(chapter, seq);
        format!("{base}{}", self.continuation_suffix)
    }
}

/// Resolved table sequence number assigned to a specific [`TableNodeId`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedTableNumber {
    pub chapter: u32,
    pub sequence: u32,
    pub base_label: String,
    pub continuation_label: String,
}

/// Stateful document/section table caption auto-numberer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableCaptionNumberer {
    chapter: u32,
    sequence: u32,
    style: CaptionNumberingStyle,
    assigned: BTreeMap<TableNodeId, FormattedTableNumber>,
}

impl Default for TableCaptionNumberer {
    fn default() -> Self {
        Self::new(CaptionNumberingStyle::default())
    }
}

impl TableCaptionNumberer {
    pub fn new(style: CaptionNumberingStyle) -> Self {
        Self {
            chapter: 1,
            sequence: 0,
            style,
            assigned: BTreeMap::new(),
        }
    }

    pub const fn style(&self) -> &CaptionNumberingStyle {
        &self.style
    }

    pub fn set_style(&mut self, style: CaptionNumberingStyle) {
        self.style = style;
    }

    pub const fn current_chapter(&self) -> u32 {
        self.chapter
    }

    pub const fn current_sequence(&self) -> u32 {
        self.sequence
    }

    /// Advance to `chapter` (1-based), resetting the per-chapter table counter when configured.
    pub fn enter_chapter(&mut self, chapter: u32) {
        let next_chap = chapter.max(1);
        if next_chap != self.chapter && self.style.reset_per_chapter {
            self.sequence = 0;
        }
        self.chapter = next_chap;
    }

    /// Reset all counters and cached assignments back to document start.
    pub fn reset(&mut self) {
        self.chapter = 1;
        self.sequence = 0;
        self.assigned.clear();
    }

    /// Allocate (or return already-assigned) table number for `table_id`.
    pub fn assign_number(
        &mut self,
        table_id: TableNodeId,
        override_style: Option<&CaptionNumberingStyle>,
    ) -> FormattedTableNumber {
        if let Some(existing) = self.assigned.get(&table_id) {
            return existing.clone();
        }
        self.sequence = self.sequence.saturating_add(1);
        let eff_style = override_style.unwrap_or(&self.style);
        let formatted = FormattedTableNumber {
            chapter: self.chapter,
            sequence: self.sequence,
            base_label: eff_style.format_base_label(self.chapter, self.sequence),
            continuation_label: eff_style.format_continuation_label(self.chapter, self.sequence),
        };
        self.assigned.insert(table_id, formatted.clone());
        formatted
    }

    /// Look up a previously assigned number without advancing counters.
    pub fn lookup(&self, table_id: TableNodeId) -> Option<&FormattedTableNumber> {
        self.assigned.get(&table_id)
    }

    /// Compose a full caption text line combining the assigned label and optional user title.
    pub fn compose_caption_text(
        &self,
        assigned: Option<&FormattedTableNumber>,
        raw_title: &str,
        is_continuation: bool,
        override_style: Option<&CaptionNumberingStyle>,
    ) -> String {
        let trimmed = raw_title.trim();
        let eff_style = override_style.unwrap_or(&self.style);
        match assigned {
            Some(num) => {
                let label = if is_continuation {
                    &num.continuation_label
                } else {
                    &num.base_label
                };
                if trimmed.is_empty() {
                    label.clone()
                } else if trimmed.starts_with(&num.base_label) {
                    if is_continuation && !trimmed.contains(&eff_style.continuation_suffix) {
                        let tail = trimmed[num.base_label.len()..].trim_start();
                        if tail.is_empty() {
                            num.continuation_label.clone()
                        } else {
                            format!("{} {tail}", num.continuation_label)
                        }
                    } else {
                        trimmed.to_string()
                    }
                } else {
                    format!("{label} {trimmed}")
                }
            }
            None => {
                if trimmed.is_empty() {
                    String::new()
                } else if is_continuation && !trimmed.ends_with(&eff_style.continuation_suffix) {
                    format!("{trimmed}{}", eff_style.continuation_suffix)
                } else {
                    trimmed.to_string()
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Caption Input & Geometry Solution
// ─────────────────────────────────────────────────────────────────────────────

/// Input specification for solving a table caption's geometry and pagination glue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableCaptionInput {
    pub side: CaptionSide,
    pub width_mode: CaptionWidthMode,
    /// Gap in pixels between the table edge and the caption box.
    pub gap: f64,
    /// Raw caption title text (excluding auto-generated prefix unless already present).
    pub raw_text: String,
    pub font_size_px: f64,
    /// Optional explicit line height (defaults to `font_size_px * 1.45` when `None`).
    pub line_height_px: Option<f64>,
    /// Optional explicit measured caption height override.
    pub explicit_height: Option<f64>,
    /// Bind caption to the table during pagination (prevent orphaned top/bottom captions).
    pub keep_with_table: bool,
    /// Emit continuation caption (e.g., `"표 1 (계속)"`) on continuation slices `>= 1`.
    pub repeat_on_continuation: bool,
    /// Automatically assign a sequence number via [`TableCaptionNumberer`].
    pub auto_number: bool,
    /// Optional per-table numbering style override.
    pub custom_style: Option<CaptionNumberingStyle>,
    /// Vertical alignment of `Left`/`Right` captions relative to the host table height.
    pub side_vertical_align: VerticalAlign,
    /// Horizontal alignment of `Top`/`Bottom` captions when narrower than the host table.
    pub horizontal_align: CaptionHorzAlign,
    /// Maximum width available on the page for `Left`/`Right` `FullSize` captions.
    pub max_side_width: f64,
}

impl Default for TableCaptionInput {
    fn default() -> Self {
        Self {
            side: CaptionSide::Top,
            width_mode: CaptionWidthMode::AutoWidth,
            gap: 6.0,
            raw_text: String::new(),
            font_size_px: 12.0,
            line_height_px: None,
            explicit_height: None,
            keep_with_table: true,
            repeat_on_continuation: true,
            auto_number: true,
            custom_style: None,
            side_vertical_align: VerticalAlign::Top,
            horizontal_align: CaptionHorzAlign::Left,
            max_side_width: DEFAULT_SIDE_CAPTION_WIDTH_PX,
        }
    }
}

impl TableCaptionInput {
    /// Convert a lossless model [`Caption`] into a [`TableCaptionInput`].
    pub fn from_model_caption(caption: &Caption, font_size_px: f64) -> Self {
        let raw_text = caption
            .paragraphs
            .iter()
            .map(crate::model::paragraph::Paragraph::plain_text)
            .collect::<Vec<_>>()
            .join(" ");
        let explicit_w = hwp_unit_to_px(caption.width).max(0.0);
        let width_mode = if caption.full_size {
            CaptionWidthMode::FullSize
        } else if explicit_w > CAPTION_EPS {
            CaptionWidthMode::Explicit(explicit_w)
        } else {
            CaptionWidthMode::AutoWidth
        };
        Self {
            side: caption.side,
            width_mode,
            gap: hwp_unit_to_px(caption.gap).max(0.0),
            raw_text,
            font_size_px: font_size_px.max(6.0),
            ..Self::default()
        }
    }
}

/// Complete resolved geometry and labels for a table's caption.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableCaptionLayout {
    pub side: CaptionSide,
    pub table_rect: RectPx,
    pub caption_rect: RectPx,
    /// Tight composite bounding rectangle enclosing both `table_rect` and `caption_rect`.
    pub combined_rect: RectPx,
    pub resolved_caption_width: f64,
    pub resolved_caption_height: f64,
    pub gap: f64,
    pub full_size: bool,
    pub formatted_label: String,
    pub continuation_label: String,
    pub assigned_number: Option<FormattedTableNumber>,
    pub keep_with_table: bool,
    pub repeat_on_continuation: bool,
}

impl TableCaptionLayout {
    /// Atomically translate table, caption, and composite rects by `(dx, dy)`.
    pub fn translate(&mut self, dx: f64, dy: f64) {
        self.table_rect.x += dx;
        self.table_rect.y += dy;
        self.caption_rect.x += dx;
        self.caption_rect.y += dy;
        self.combined_rect.x += dx;
        self.combined_rect.y += dy;
    }

    /// Extra vertical height required above the table on slice 0 (non-zero only for `Top`).
    pub fn top_overhead_height(&self) -> f64 {
        if self.side == CaptionSide::Top {
            self.resolved_caption_height + self.gap
        } else {
            0.0
        }
    }

    /// Extra vertical height required below the final table row (non-zero only for `Bottom`).
    pub fn bottom_reserve_height(&self) -> f64 {
        if self.side == CaptionSide::Bottom && self.keep_with_table {
            self.resolved_caption_height + self.gap
        } else {
            0.0
        }
    }

    /// Extra horizontal width consumed beside the table (`Left` or `Right`).
    pub fn horizontal_overhead_width(&self) -> f64 {
        match self.side {
            CaptionSide::Left | CaptionSide::Right => self.resolved_caption_width + self.gap,
            CaptionSide::Top | CaptionSide::Bottom => 0.0,
        }
    }
}

/// Decision emitted by [`evaluate_caption_pagination_glue`] to prevent orphaned captions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum CaptionPaginationAction {
    /// Caption and table fit cleanly together in the current region.
    KeepInPlace,
    /// `Top` (or side) caption would be stranded without table head/body: defer both to next region.
    DeferTableAndCaptionToNextPage { required_height: f64 },
    /// `Bottom` caption would be stranded alone on the next page: pull final body row down with it.
    PullLastRowWithBottomCaption { reserve_height: f64 },
}

/// Per-slice caption placement produced for each page/column slice of a split table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SliceCaptionPlacement {
    pub rect: RectPx,
    pub label: String,
    pub is_continuation: bool,
    pub side: CaptionSide,
}

/// Solve table caption geometry across all 4 Hancom sides (`Top`, `Bottom`, `Left`, `Right`),
/// computing auto-numbering, natural/full/explicit width, wrapped height, and composite envelope.
pub fn solve_table_caption(
    table_id: TableNodeId,
    table_rect: RectPx,
    outer_margin: TableMarginsPx,
    input: &TableCaptionInput,
    numberer: &mut TableCaptionNumberer,
) -> TableCaptionLayout {
    let assigned = if input.auto_number {
        Some(numberer.assign_number(table_id, input.custom_style.as_ref()))
    } else {
        None
    };

    let formatted_label = numberer.compose_caption_text(
        assigned.as_ref(),
        &input.raw_text,
        false,
        input.custom_style.as_ref(),
    );
    let continuation_label = numberer.compose_caption_text(
        assigned.as_ref(),
        &input.raw_text,
        true,
        input.custom_style.as_ref(),
    );

    let gap = input.gap.max(0.0);
    let mut demand = CellTextDemand::from_text(&formatted_label, input.font_size_px);
    if let Some(lh) = input.line_height_px
        && lh > CAPTION_EPS
    {
        demand.line_height = lh;
    }

    let full_size = matches!(input.width_mode, CaptionWidthMode::FullSize);
    let resolved_w = resolve_caption_box_width(
        table_rect,
        outer_margin,
        input.side,
        input.width_mode,
        demand.max_width,
        demand.min_width,
        input.max_side_width,
    );

    let measured_h = match input.explicit_height {
        Some(eh) if eh > CAPTION_EPS => eh,
        _ => {
            let h = demand.height_for_width(resolved_w.max(1.0));
            if h > CAPTION_EPS {
                h
            } else {
                demand.line_height
            }
        }
    };

    let (resolved_table_rect, caption_rect) = place_caption_around_table(
        table_rect,
        outer_margin,
        input.side,
        resolved_w,
        measured_h,
        gap,
        full_size,
        input.horizontal_align,
        input.side_vertical_align,
    );

    let combined_rect = rect_union(resolved_table_rect, caption_rect);

    TableCaptionLayout {
        side: input.side,
        table_rect: resolved_table_rect,
        caption_rect,
        combined_rect,
        resolved_caption_width: resolved_w,
        resolved_caption_height: measured_h,
        gap,
        full_size,
        formatted_label,
        continuation_label,
        assigned_number: assigned,
        keep_with_table: input.keep_with_table,
        repeat_on_continuation: input.repeat_on_continuation,
    }
}

/// Evaluate Hancom keep-with-table pagination glue for a caption attached to a table.
pub fn evaluate_caption_pagination_glue(
    layout: &TableCaptionLayout,
    remaining_page_height: f64,
    full_page_height: f64,
    min_table_head_height: f64,
    total_table_height: f64,
) -> CaptionPaginationAction {
    if !layout.keep_with_table {
        return CaptionPaginationAction::KeepInPlace;
    }

    match layout.side {
        CaptionSide::Top => {
            let required =
                layout.resolved_caption_height + layout.gap + min_table_head_height.max(0.0);
            if remaining_page_height < required - CAPTION_EPS
                && remaining_page_height < full_page_height - CAPTION_EPS
            {
                CaptionPaginationAction::DeferTableAndCaptionToNextPage {
                    required_height: required,
                }
            } else {
                CaptionPaginationAction::KeepInPlace
            }
        }
        CaptionSide::Bottom => {
            let reserve = layout.resolved_caption_height + layout.gap;
            // If the table itself fits in remaining_page_height, but table + bottom caption overflows,
            // signal the splitter to pull the final row down with the bottom caption.
            if total_table_height <= remaining_page_height + CAPTION_EPS
                && total_table_height + reserve > remaining_page_height + CAPTION_EPS
            {
                CaptionPaginationAction::PullLastRowWithBottomCaption {
                    reserve_height: reserve,
                }
            } else {
                CaptionPaginationAction::KeepInPlace
            }
        }
        CaptionSide::Left | CaptionSide::Right => {
            let required = layout
                .resolved_caption_height
                .min(min_table_head_height.max(layout.resolved_caption_height));
            if remaining_page_height < required - CAPTION_EPS
                && remaining_page_height < full_page_height - CAPTION_EPS
            {
                CaptionPaginationAction::DeferTableAndCaptionToNextPage {
                    required_height: required,
                }
            } else {
                CaptionPaginationAction::KeepInPlace
            }
        }
    }
}

/// Build the exact caption placement and label for a specific page/column slice of a split table.
///
/// - For `Top`: appears on slice 0 with `formatted_label`, and on slices `1..N` with
///   `continuation_label` (`"표 1 (계속)"`) when `repeat_on_continuation == true`.
/// - For `Bottom`: appears on the final slice (and optionally on non-final slices when
///   `repeat_on_continuation == true`).
/// - For `Left`/`Right`: appears on slice 0 (and on continuation slices when `repeat_on_continuation == true`).
pub fn build_slice_caption(
    layout: &TableCaptionLayout,
    slice_table_rect: RectPx,
    slice_index: usize,
    total_slices: usize,
) -> Option<SliceCaptionPlacement> {
    let is_first = slice_index == 0;
    let is_last = slice_index + 1 >= total_slices.max(1);

    let (emit, is_continuation) = match layout.side {
        CaptionSide::Top => {
            if is_first {
                (true, false)
            } else if layout.repeat_on_continuation {
                (true, true)
            } else {
                (false, false)
            }
        }
        CaptionSide::Bottom => {
            if is_last || layout.repeat_on_continuation {
                (true, !is_first)
            } else {
                (false, false)
            }
        }
        CaptionSide::Left | CaptionSide::Right => {
            if is_first {
                (true, false)
            } else if layout.repeat_on_continuation {
                (true, true)
            } else {
                (false, false)
            }
        }
    };

    if !emit {
        return None;
    }

    let label = if is_continuation {
        layout.continuation_label.clone()
    } else {
        layout.formatted_label.clone()
    };

    let w = layout.resolved_caption_width;
    let h = layout.resolved_caption_height;
    let g = layout.gap;
    let dx_offset = layout.caption_rect.x - layout.table_rect.x;

    let rect = match layout.side {
        CaptionSide::Top => RectPx {
            x: slice_table_rect.x + dx_offset,
            y: slice_table_rect.y - g - h,
            width: w,
            height: h,
        },
        CaptionSide::Bottom => RectPx {
            x: slice_table_rect.x + dx_offset,
            y: rect_bottom(slice_table_rect) + g,
            width: w,
            height: h,
        },
        CaptionSide::Left => RectPx {
            x: slice_table_rect.x - g - w,
            y: slice_table_rect.y,
            width: w,
            height: h,
        },
        CaptionSide::Right => RectPx {
            x: rect_right(slice_table_rect) + g,
            y: slice_table_rect.y,
            width: w,
            height: h,
        },
    };

    Some(SliceCaptionPlacement {
        rect,
        label,
        is_continuation,
        side: layout.side,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// Pure Side Geometry Helpers
// ─────────────────────────────────────────────────────────────────────────────

fn resolve_caption_box_width(
    table_rect: RectPx,
    outer_margin: TableMarginsPx,
    side: CaptionSide,
    mode: CaptionWidthMode,
    natural_text_w: f64,
    min_text_w: f64,
    max_side_width: f64,
) -> f64 {
    let table_w = table_rect.width.max(1.0);
    let side_cap = max_side_width.max(24.0);
    match mode {
        CaptionWidthMode::Explicit(w) => w.max(min_text_w.max(1.0)),
        CaptionWidthMode::FullSize => match side {
            CaptionSide::Top | CaptionSide::Bottom => (table_w + outer_margin.horiz()).max(1.0),
            CaptionSide::Left | CaptionSide::Right => side_cap,
        },
        CaptionWidthMode::AutoWidth => match side {
            CaptionSide::Top | CaptionSide::Bottom => {
                if natural_text_w <= CAPTION_EPS {
                    table_w
                } else {
                    natural_text_w.clamp(min_text_w.min(table_w).max(1.0), table_w)
                }
            }
            CaptionSide::Left | CaptionSide::Right => {
                if natural_text_w <= CAPTION_EPS {
                    side_cap
                } else {
                    natural_text_w.clamp(min_text_w.min(side_cap).max(1.0), side_cap)
                }
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn place_caption_around_table(
    table_rect: RectPx,
    outer_margin: TableMarginsPx,
    side: CaptionSide,
    cap_w: f64,
    cap_h: f64,
    gap: f64,
    full_size: bool,
    horz_align: CaptionHorzAlign,
    side_valign: VerticalAlign,
) -> (RectPx, RectPx) {
    match side {
        CaptionSide::Top => {
            let cap_x = align_top_bottom_x(table_rect, outer_margin, cap_w, full_size, horz_align);
            // Keep combined top anchored at original `table_rect.y` by shifting table down cleanly
            // beneath the top caption + gap.
            let caption_rect = RectPx {
                x: cap_x,
                y: table_rect.y,
                width: cap_w,
                height: cap_h,
            };
            let shifted_table = RectPx {
                x: table_rect.x,
                y: table_rect.y + cap_h + gap,
                width: table_rect.width,
                height: table_rect.height,
            };
            (shifted_table, caption_rect)
        }
        CaptionSide::Bottom => {
            let cap_x = align_top_bottom_x(table_rect, outer_margin, cap_w, full_size, horz_align);
            let caption_rect = RectPx {
                x: cap_x,
                y: rect_bottom(table_rect) + gap,
                width: cap_w,
                height: cap_h,
            };
            (table_rect, caption_rect)
        }
        CaptionSide::Left => {
            // Keep combined left anchored at original `table_rect.x` by shifting table right
            // past the left caption + gap.
            let shifted_table = RectPx {
                x: table_rect.x + cap_w + gap,
                y: table_rect.y,
                width: table_rect.width,
                height: table_rect.height,
            };
            let cap_y = align_side_y(shifted_table, cap_h, side_valign);
            let caption_rect = RectPx {
                x: table_rect.x,
                y: cap_y,
                width: cap_w,
                height: cap_h,
            };
            (shifted_table, caption_rect)
        }
        CaptionSide::Right => {
            let cap_y = align_side_y(table_rect, cap_h, side_valign);
            let caption_rect = RectPx {
                x: rect_right(table_rect) + gap,
                y: cap_y,
                width: cap_w,
                height: cap_h,
            };
            (table_rect, caption_rect)
        }
    }
}

fn align_top_bottom_x(
    table_rect: RectPx,
    outer_margin: TableMarginsPx,
    cap_w: f64,
    full_size: bool,
    horz_align: CaptionHorzAlign,
) -> f64 {
    if full_size {
        return table_rect.x - outer_margin.left;
    }
    match horz_align {
        CaptionHorzAlign::Left => table_rect.x,
        CaptionHorzAlign::Center => table_rect.x + (table_rect.width - cap_w) * 0.5,
        CaptionHorzAlign::Right => rect_right(table_rect) - cap_w,
    }
}

fn align_side_y(table_rect: RectPx, cap_h: f64, valign: VerticalAlign) -> f64 {
    match valign {
        VerticalAlign::Top => table_rect.y,
        VerticalAlign::Center => table_rect.y + (table_rect.height - cap_h) * 0.5,
        VerticalAlign::Bottom => rect_bottom(table_rect) - cap_h,
    }
}

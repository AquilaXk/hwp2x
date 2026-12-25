//! Footnote, endnote, margin-memo (`메모`), line-number gutter, and revision-bar (`변경 추적 세로선`)
//! compositor for Layout Engine v2.
//!
//! Provides:
//! - Dynamic footnote/endnote separator lines supporting all 18 Hancom [`BorderLineStyle`]s
//!   with separate continuation-separator styling for split footnotes.
//! - Deterministic multi-page footnote continuation splitting (`FootnoteContinuationPacket`)
//!   enforcing orphan/widow minimums while guaranteeing forward progress on oversized notes.
//! - Collision-free vertical callout box stacking for overlapping margin memos (`메모`) with
//!   forward push-down, bottom-boundary compaction, cluster anchor-error relaxation, and smooth
//!   S-curve cubic Bezier leader connectors to anchor coordinates.
//! - Left/right line-number gutter rendering (`Continuous` / `EachPage` / `EachSection`).
//! - Contiguous revision-bar span merging and gutter emission (`변경 추적 세로선`).

use crate::paint::{
    BorderLineStyle, FillRule, LineCap, LineJoin, PaintBrush, PaintColor, PaintCommand,
    StrokeGeometry, StrokeStyle, TextDecorations, VectorPath,
};
use crate::renderer::layout_v2::compositor::{
    PageMarginsPx, rect_bottom, rect_is_valid, rect_px, rect_right,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Width policy for footnote/endnote separator rules.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FootnoteSeparatorWidth {
    /// Hancom default 5 cm separator rule (`~188.98 px` at 96 DPI), clamped to body width.
    #[default]
    ShortLeft,
    /// One-third of the body width.
    ThirdWidth,
    /// Half of the body width.
    HalfWidth,
    /// Full body width (commonly used for continuation separators).
    FullWidth,
    /// Explicit custom width in CSS pixels.
    CustomPx(f64),
    /// Suppress separator line completely.
    None,
}

impl FootnoteSeparatorWidth {
    /// Resolve separator rule length in px given `body_width_px`.
    pub fn resolve_px(self, body_width_px: f64) -> f64 {
        let bw = body_width_px.max(0.0);
        match self {
            Self::ShortLeft => (5.0_f64 * 96.0 / 2.54).min(bw),
            Self::ThirdWidth => bw / 3.0,
            Self::HalfWidth => bw * 0.5,
            Self::FullWidth => bw,
            Self::CustomPx(w) => {
                if w.is_finite() && w > 0.0 {
                    w.min(bw)
                } else {
                    0.0
                }
            }
            Self::None => 0.0,
        }
    }
}

/// Visual specification for a footnote or endnote separator line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteSeparatorSpec {
    #[serde(default)]
    pub width: FootnoteSeparatorWidth,
    #[serde(default = "default_solid_border")]
    pub style: BorderLineStyle,
    pub stroke_width_px: f64,
    pub color: PaintColor,
    pub space_above_px: f64,
    pub space_below_px: f64,
}

const fn default_solid_border() -> BorderLineStyle {
    BorderLineStyle::Solid
}

impl Default for FootnoteSeparatorSpec {
    fn default() -> Self {
        Self {
            width: FootnoteSeparatorWidth::ShortLeft,
            style: BorderLineStyle::Solid,
            stroke_width_px: 0.75,
            color: PaintColor::rgb(64, 64, 64),
            space_above_px: 6.0,
            space_below_px: 5.0,
        }
    }
}

impl FootnoteSeparatorSpec {
    /// Preset for multi-page continuation footnotes (full-width thin rule).
    pub fn continuation_default() -> Self {
        Self {
            width: FootnoteSeparatorWidth::FullWidth,
            style: BorderLineStyle::Solid,
            stroke_width_px: 0.75,
            color: PaintColor::rgb(64, 64, 64),
            space_above_px: 6.0,
            space_below_px: 5.0,
        }
    }

    /// Total vertical height reserved by the separator and its spacing.
    pub fn total_height_px(&self) -> f64 {
        if self.width == FootnoteSeparatorWidth::None || self.style == BorderLineStyle::None {
            return 0.0;
        }
        self.space_above_px.max(0.0) + self.stroke_width_px.max(0.0) + self.space_below_px.max(0.0)
    }
}

/// Footnote area placement mode on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FootnotePlacementMode {
    #[default]
    EachColumn,
    MergedColumn,
    BeneathText,
}

/// One laid-out line of text within a footnote or endnote entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteLine {
    pub text: String,
    pub font_family: String,
    pub font_size_px: f64,
    pub line_height_px: f64,
    pub width_px: f64,
    pub color: PaintColor,
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
}

impl FootnoteLine {
    pub fn simple(text: impl Into<String>, font_size_px: f64) -> Self {
        let s = text.into();
        let fs = font_size_px.max(6.0);
        let est_w = estimate_text_width_px(&s, fs);
        Self {
            text: s,
            font_family: "Malgun Gothic".to_string(),
            font_size_px: fs,
            line_height_px: fs * 1.35,
            width_px: est_w,
            color: PaintColor::rgb(32, 32, 32),
            bold: false,
            italic: false,
        }
    }
}

/// Single footnote or endnote entry ready for composition and optional cross-page split.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteEntry {
    pub id: u64,
    pub marker: String,
    pub lines: Vec<FootnoteLine>,
    #[serde(default = "default_true")]
    pub allow_split: bool,
    #[serde(default)]
    pub is_continued_from_prev: bool,
    #[serde(default = "default_note_gap")]
    pub space_after_px: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_index: Option<usize>,
}

const fn default_true() -> bool {
    true
}

const fn default_note_gap() -> f64 {
    3.0
}

impl FootnoteEntry {
    pub fn new(id: u64, marker: impl Into<String>, lines: Vec<FootnoteLine>) -> Self {
        Self {
            id,
            marker: marker.into(),
            lines,
            allow_split: true,
            is_continued_from_prev: false,
            space_after_px: 3.0,
            column_index: None,
        }
    }

    pub fn total_height_px(&self) -> f64 {
        let lines_h: f64 = self
            .lines
            .iter()
            .map(|l| l.line_height_px.max(l.font_size_px).max(1.0))
            .sum();
        lines_h + self.space_after_px.max(0.0)
    }
}

/// Overflow footnote lines carried forward from page `N` to page `N + 1`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteContinuationPacket {
    pub source_page_index: usize,
    pub entries: Vec<FootnoteEntry>,
    pub continuation_marker_prefix: String,
}

impl FootnoteContinuationPacket {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn remaining_line_count(&self) -> usize {
        self.entries.iter().map(|e| e.lines.len()).sum()
    }
}

/// Input specification for the page's footnote area.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteAreaSpec {
    #[serde(default)]
    pub placement: FootnotePlacementMode,
    #[serde(default)]
    pub separator: FootnoteSeparatorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_separator: Option<FootnoteSeparatorSpec>,
    /// Maximum vertical height (px) permitted for the footnote area on this page.
    pub max_area_height_px: f64,
    #[serde(default = "default_min_lines")]
    pub min_orphan_lines: usize,
    #[serde(default = "default_min_lines")]
    pub min_widow_lines: usize,
    #[serde(default = "default_marker_indent")]
    pub marker_indent_px: f64,
    /// Optional explicit bottom Y coordinate (defaults to `content_rect.bottom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_bottom_y_px: Option<f64>,
    #[serde(default)]
    pub footnotes: Vec<FootnoteEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carryover: Option<FootnoteContinuationPacket>,
}

const fn default_min_lines() -> usize {
    1
}

const fn default_marker_indent() -> f64 {
    20.0
}

impl Default for FootnoteAreaSpec {
    fn default() -> Self {
        Self {
            placement: FootnotePlacementMode::MergedColumn,
            separator: FootnoteSeparatorSpec::default(),
            continuation_separator: Some(FootnoteSeparatorSpec::continuation_default()),
            max_area_height_px: 260.0,
            min_orphan_lines: 1,
            min_widow_lines: 1,
            marker_indent_px: 20.0,
            area_bottom_y_px: None,
            footnotes: Vec::new(),
            carryover: None,
        }
    }
}

/// Input specification for endnotes placed at the end of a section/document page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EndnoteAreaSpec {
    #[serde(default)]
    pub separator: FootnoteSeparatorSpec,
    pub start_y_px: f64,
    #[serde(default = "default_marker_indent")]
    pub marker_indent_px: f64,
    #[serde(default)]
    pub entries: Vec<FootnoteEntry>,
}

impl Default for EndnoteAreaSpec {
    fn default() -> Self {
        Self {
            separator: FootnoteSeparatorSpec::default(),
            start_y_px: 0.0,
            marker_indent_px: 20.0,
            entries: Vec::new(),
        }
    }
}

/// Margin side for comment callouts (`메모`) or revision bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemoSide {
    #[default]
    Right,
    Left,
    /// Alternating outer edge (right on odd-numbered / 0-indexed even pages, left on opposite).
    Outer,
    /// Alternating inner binding edge.
    Inner,
}

impl MemoSide {
    /// Resolve `Outer`/`Inner` to concrete `Left` or `Right` for `page_index` (0-based).
    pub const fn resolve_for_page(self, page_index: usize) -> Self {
        match self {
            Self::Left => Self::Left,
            Self::Right => Self::Right,
            Self::Outer => {
                if page_index.is_multiple_of(2) {
                    Self::Right
                } else {
                    Self::Left
                }
            }
            Self::Inner => {
                if page_index.is_multiple_of(2) {
                    Self::Left
                } else {
                    Self::Right
                }
            }
        }
    }
}

/// Single margin comment (`메모`) callout item anchored at `(anchor_x, anchor_y)`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginMemoItem {
    pub id: u64,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub lines: Vec<String>,
    pub anchor_x: f64,
    pub anchor_y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_highlight_rect: Option<RectPx>,
    pub accent_color: PaintColor,
    pub background_color: PaintColor,
    pub text_color: PaintColor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_override: Option<MemoSide>,
}

impl MarginMemoItem {
    pub fn new(
        id: u64,
        author: impl Into<String>,
        lines: Vec<String>,
        anchor_x: f64,
        anchor_y: f64,
    ) -> Self {
        Self {
            id,
            author: author.into(),
            timestamp: None,
            lines,
            anchor_x,
            anchor_y,
            anchor_highlight_rect: None,
            accent_color: PaintColor::rgb(230, 145, 20),
            background_color: PaintColor::rgba(255, 251, 232, 245),
            text_color: PaintColor::rgb(42, 42, 42),
            side_override: None,
        }
    }
}

/// Configuration for margin-memo (`메모`) callout boxes and Bezier leader connectors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginMemoSpec {
    pub enabled: bool,
    #[serde(default)]
    pub default_side: MemoSide,
    pub box_width_px: f64,
    pub padding_px: f64,
    pub line_height_px: f64,
    pub header_height_px: f64,
    pub min_gap_px: f64,
    pub corner_radius_px: f64,
    pub margin_inset_px: f64,
    pub font_family: String,
    pub font_size_px: f64,
    pub leader_stroke_width_px: f64,
    /// Horizontal control-point tension factor in `[0.2, 0.8]` for S-curve Bezier leaders.
    pub leader_tension: f64,
    pub show_anchor_dot: bool,
    pub editor_only: bool,
    #[serde(default)]
    pub items: Vec<MarginMemoItem>,
}

impl Default for MarginMemoSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            default_side: MemoSide::Right,
            box_width_px: 112.0,
            padding_px: 6.0,
            line_height_px: 13.0,
            header_height_px: 15.0,
            min_gap_px: 6.0,
            corner_radius_px: 4.0,
            margin_inset_px: 6.0,
            font_family: "Malgun Gothic".to_string(),
            font_size_px: 9.5,
            leader_stroke_width_px: 1.0,
            leader_tension: 0.48,
            show_anchor_dot: true,
            editor_only: false,
            items: Vec::new(),
        }
    }
}

/// Resolved collision-free placement of one margin-memo callout box and its Bezier leader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedMemoBox {
    pub id: u64,
    pub side: MemoSide,
    pub box_rect: RectPx,
    pub ideal_y: f64,
    pub displacement_y: f64,
    pub anchor_point: (f64, f64),
    pub attach_point: (f64, f64),
    pub leader_path: VectorPath,
}

/// Gutter side for line numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineNumberSide {
    #[default]
    Left,
    Right,
}

/// Line numbering counter reset mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LineNumberRestartMode {
    #[default]
    Continuous,
    EachPage,
    EachSection,
}

/// Single body line anchor for line-number emission.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineNumberEntry {
    pub line_index: u32,
    pub baseline_y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_x: Option<f64>,
}

/// Configuration for the line-number gutter compositor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LineNumberGutterSpec {
    pub enabled: bool,
    #[serde(default)]
    pub side: LineNumberSide,
    #[serde(default)]
    pub restart_mode: LineNumberRestartMode,
    pub start_number: u32,
    pub step: u32,
    pub distance_from_body_px: f64,
    pub font_family: String,
    pub font_size_px: f64,
    pub color: PaintColor,
    #[serde(default)]
    pub entries: Vec<LineNumberEntry>,
}

impl Default for LineNumberGutterSpec {
    fn default() -> Self {
        Self {
            enabled: false,
            side: LineNumberSide::Left,
            restart_mode: LineNumberRestartMode::EachPage,
            start_number: 1,
            step: 1,
            distance_from_body_px: 14.0,
            font_family: "Malgun Gothic".to_string(),
            font_size_px: 9.0,
            color: PaintColor::rgb(110, 110, 110),
            entries: Vec::new(),
        }
    }
}

/// Gutter side for track-change vertical revision bars (`변경 추적 세로선`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RevisionBarSide {
    #[default]
    Left,
    Right,
    Outer,
    Inner,
    None,
}

impl RevisionBarSide {
    pub const fn resolve_for_page(self, page_index: usize) -> Self {
        match self {
            Self::Left => Self::Left,
            Self::Right => Self::Right,
            Self::None => Self::None,
            Self::Outer => {
                if page_index.is_multiple_of(2) {
                    Self::Right
                } else {
                    Self::Left
                }
            }
            Self::Inner => {
                if page_index.is_multiple_of(2) {
                    Self::Left
                } else {
                    Self::Right
                }
            }
        }
    }
}

/// Category of tracked revision represented by a margin vertical bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RevisionKind {
    #[default]
    Insertion,
    Deletion,
    FormatChange,
    Moved,
}

/// Raw vertical span of tracked edits on the page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionBarSpan {
    pub y_top: f64,
    pub y_bottom: f64,
    #[serde(default)]
    pub kind: RevisionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<PaintColor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_override: Option<RevisionBarSide>,
}

/// Configuration for track-change margin revision bars (`변경 추적 세로선`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionBarSpec {
    pub enabled: bool,
    #[serde(default)]
    pub default_side: RevisionBarSide,
    pub bar_width_px: f64,
    pub offset_from_body_px: f64,
    pub merge_gap_px: f64,
    pub default_insertion_color: PaintColor,
    pub default_deletion_color: PaintColor,
    pub default_format_color: PaintColor,
    pub default_moved_color: PaintColor,
    #[serde(default)]
    pub spans: Vec<RevisionBarSpan>,
}

impl Default for RevisionBarSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            default_side: RevisionBarSide::Left,
            bar_width_px: 2.0,
            offset_from_body_px: 8.0,
            merge_gap_px: 4.0,
            default_insertion_color: PaintColor::rgb(200, 35, 35),
            default_deletion_color: PaintColor::rgb(175, 45, 45),
            default_format_color: PaintColor::rgb(40, 110, 200),
            default_moved_color: PaintColor::rgb(40, 150, 80),
            spans: Vec::new(),
        }
    }
}

/// Consolidated vertical revision bar emitted after span merging.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedRevisionBar {
    pub side: RevisionBarSide,
    pub x_px: f64,
    pub y_top: f64,
    pub y_bottom: f64,
    pub kind: RevisionKind,
    pub color: PaintColor,
    pub merged_count: usize,
}

/// Combined marginalia specification attached to a [`super::PageCompositionSpec`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginaliaSpec {
    #[serde(default)]
    pub footnotes: FootnoteAreaSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endnotes: Option<EndnoteAreaSpec>,
    #[serde(default)]
    pub memos: MarginMemoSpec,
    #[serde(default)]
    pub line_numbers: LineNumberGutterSpec,
    #[serde(default)]
    pub revision_bars: RevisionBarSpec,
}

/// Result of composing all marginalia elements for a single page.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginaliaLayoutResult {
    /// Commands targeting [`super::CompositionPlane::FootnoteEndnoteArea`].
    pub footnote_endnote_commands: Vec<PaintCommand>,
    /// Commands targeting [`super::CompositionPlane::MarginAnnotations`].
    pub margin_annotation_commands: Vec<PaintCommand>,
    pub placed_memos: Vec<PlacedMemoBox>,
    pub merged_revision_bars: Vec<MergedRevisionBar>,
    pub footnote_area_rect: Option<RectPx>,
    pub placed_footnote_count: usize,
    pub deferred_footnote_count: usize,
    pub used_continuation_separator: bool,
    pub emitted_endnote_count: usize,
    pub emitted_line_number_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_packet: Option<FootnoteContinuationPacket>,
}

/// Result of splitting footnotes against a page's vertical footnote height budget.
#[derive(Debug, Clone, PartialEq)]
pub struct FootnoteSplitOutcome {
    pub placed: Vec<FootnoteEntry>,
    pub overflow: Option<FootnoteContinuationPacket>,
    pub separator_height_px: f64,
    pub total_used_height_px: f64,
    pub is_continuation_page: bool,
    pub deferred_count: usize,
}

/// Split carryover and current-page footnotes against `spec.max_area_height_px`, enforcing
/// orphan/widow minimums while guaranteeing forward progress on oversized entries.
pub fn split_footnotes_for_page(
    page_index: usize,
    spec: &FootnoteAreaSpec,
) -> FootnoteSplitOutcome {
    let mut queue: Vec<FootnoteEntry> = Vec::new();
    let mut is_continuation_page = false;
    let mut continuation_prefix = "(계속) ".to_string();

    if let Some(ref carry) = spec.carryover
        && !carry.entries.is_empty()
    {
        is_continuation_page = true;
        if !carry.continuation_marker_prefix.is_empty() {
            continuation_prefix = carry.continuation_marker_prefix.clone();
        }
        for mut entry in carry.entries.clone() {
            entry.is_continued_from_prev = true;
            queue.push(entry);
        }
    }
    queue.extend(spec.footnotes.iter().cloned());

    if queue.is_empty() {
        return FootnoteSplitOutcome {
            placed: Vec::new(),
            overflow: None,
            separator_height_px: 0.0,
            total_used_height_px: 0.0,
            is_continuation_page: false,
            deferred_count: 0,
        };
    }

    let active_sep = if is_continuation_page {
        spec.continuation_separator.unwrap_or(spec.separator)
    } else {
        spec.separator
    };
    let sep_h = active_sep.total_height_px();
    let max_h = if spec.max_area_height_px.is_finite() && spec.max_area_height_px > sep_h {
        spec.max_area_height_px
    } else {
        sep_h + 120.0
    };
    let mut remaining_h = (max_h - sep_h).max(0.0);

    let min_orphan = spec.min_orphan_lines.max(1);
    let min_widow = spec.min_widow_lines.max(1);

    let mut placed: Vec<FootnoteEntry> = Vec::new();
    let mut overflow_entries: Vec<FootnoteEntry> = Vec::new();
    let mut used_notes_h = 0.0;
    let mut idx = 0;

    while idx < queue.len() {
        let entry = &queue[idx];
        let entry_h = entry.total_height_px();

        if entry_h <= remaining_h + 1e-6 {
            placed.push(entry.clone());
            used_notes_h += entry_h;
            remaining_h = (remaining_h - entry_h).max(0.0);
            idx += 1;
            continue;
        }

        // Entry does not fit completely. Evaluate whether splitting is permitted and feasible.
        let can_split = entry.allow_split && entry.lines.len() >= min_orphan + min_widow;
        let force_split = placed.is_empty() && entry.lines.len() >= 2;

        if can_split || force_split {
            let mut fit_lines = 0usize;
            let mut acc_h = 0.0;
            for line in &entry.lines {
                let lh = line.line_height_px.max(line.font_size_px).max(1.0);
                if acc_h + lh <= remaining_h + 1e-6 {
                    acc_h += lh;
                    fit_lines += 1;
                } else {
                    break;
                }
            }

            // Ensure widow minimum on next page unless forced to place at least 1 line.
            let max_allowed_fit =
                entry
                    .lines
                    .len()
                    .saturating_sub(if force_split { 1 } else { min_widow });
            let effective_fit = fit_lines.min(max_allowed_fit);
            let meets_orphan = effective_fit >= min_orphan || (force_split && effective_fit >= 1);

            if meets_orphan && effective_fit > 0 && effective_fit < entry.lines.len() {
                let mut head = entry.clone();
                head.lines = entry.lines[..effective_fit].to_vec();
                head.space_after_px = 0.0;

                let mut tail = entry.clone();
                tail.lines = entry.lines[effective_fit..].to_vec();
                tail.is_continued_from_prev = true;

                let head_h = head.total_height_px();
                placed.push(head);
                used_notes_h += head_h;

                overflow_entries.push(tail);
                overflow_entries.extend(queue[idx + 1..].iter().cloned());
                break;
            }
        }

        // Cannot split cleanly; if nothing placed yet on this page, force-place the single entry
        // to avoid infinite pagination loops.
        if placed.is_empty() {
            placed.push(entry.clone());
            used_notes_h += entry_h;
            overflow_entries.extend(queue[idx + 1..].iter().cloned());
        } else {
            overflow_entries.extend(queue[idx..].iter().cloned());
        }
        break;
    }

    let deferred_count = overflow_entries.len();
    let overflow = if overflow_entries.is_empty() {
        None
    } else {
        Some(FootnoteContinuationPacket {
            source_page_index: page_index,
            entries: overflow_entries,
            continuation_marker_prefix: continuation_prefix,
        })
    };

    FootnoteSplitOutcome {
        placed,
        overflow,
        separator_height_px: sep_h,
        total_used_height_px: sep_h + used_notes_h,
        is_continuation_page,
        deferred_count,
    }
}

/// Emit Paint IR v2 commands for a [`FootnoteSeparatorSpec`] spanning from `x` at vertical
/// position `y` over `body_width_px`.
pub fn emit_separator_rule(
    x: f64,
    y: f64,
    body_width_px: f64,
    sep: &FootnoteSeparatorSpec,
    out: &mut Vec<PaintCommand>,
) {
    let rule_w = sep.width.resolve_px(body_width_px);
    if rule_w <= 1e-6 || sep.style == BorderLineStyle::None || sep.stroke_width_px <= 0.0 {
        return;
    }
    let line_y = y + sep.space_above_px.max(0.0) + sep.stroke_width_px * 0.5;
    let plan = sep.style.resolve_stroke_plan(
        x,
        line_y,
        x + rule_w,
        line_y,
        sep.stroke_width_px,
        sep.color,
    );

    for pass in plan.strokes {
        match pass.geometry {
            StrokeGeometry::Line { x1, y1, x2, y2 } => {
                out.push(PaintCommand::StrokeLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    stroke: pass.style,
                    color: pass.color,
                    border_style: BorderLineStyle::Solid,
                });
            }
            StrokeGeometry::Path(path) => {
                out.push(PaintCommand::StrokePath {
                    path,
                    stroke: pass.style,
                    color: pass.color,
                });
            }
        }
    }
}

/// Emit a sequence of footnote or endnote entries starting at `(x, start_y)`.
fn emit_note_entries(
    x: f64,
    start_y: f64,
    marker_indent_px: f64,
    continuation_prefix: &str,
    entries: &[FootnoteEntry],
    out: &mut Vec<PaintCommand>,
) -> f64 {
    let mut cur_y = start_y;
    let indent = marker_indent_px.max(0.0);

    for entry in entries {
        for (line_idx, line) in entry.lines.iter().enumerate() {
            let lh = line.line_height_px.max(line.font_size_px).max(1.0);
            let baseline_y = cur_y + line.font_size_px * 0.85;

            if line_idx == 0 {
                let marker_text = if entry.is_continued_from_prev {
                    format!("{continuation_prefix}{}", entry.marker)
                } else {
                    entry.marker.clone()
                };
                if !marker_text.is_empty() {
                    let marker_w = estimate_text_width_px(&marker_text, line.font_size_px * 0.85);
                    out.push(PaintCommand::DrawText {
                        x,
                        y: baseline_y,
                        text: marker_text,
                        font_family: line.font_family.clone(),
                        font_resource_id: None,
                        font_size_px: (line.font_size_px * 0.85).max(5.0),
                        bold: true,
                        italic: false,
                        color: line.color,
                        width_px: marker_w,
                        ratio_percent: 100,
                        spacing_percent: 0,
                        decorations: Box::new(TextDecorations::default()),
                        source_id: None,
                        editor_only: false,
                    });
                }
            }

            if !line.text.is_empty() {
                out.push(PaintCommand::DrawText {
                    x: x + indent,
                    y: baseline_y,
                    text: line.text.clone(),
                    font_family: line.font_family.clone(),
                    font_resource_id: None,
                    font_size_px: line.font_size_px.max(1.0),
                    bold: line.bold,
                    italic: line.italic,
                    color: line.color,
                    width_px: line.width_px.max(0.0),
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: false,
                });
            }

            cur_y += lh;
        }
        cur_y += entry.space_after_px.max(0.0);
    }

    cur_y
}

/// Build a smooth S-curve cubic Bezier leader path connecting `(anchor_x, anchor_y)` to a
/// margin-memo box attachment point `(attach_x, attach_y)`.
pub fn build_memo_leader_path(anchor: (f64, f64), attach: (f64, f64), tension: f64) -> VectorPath {
    let (ax, ay) = anchor;
    let (bx, by) = attach;
    let mut path = VectorPath::with_capacity(4);
    if !ax.is_finite() || !ay.is_finite() || !bx.is_finite() || !by.is_finite() {
        return path;
    }

    let dx = bx - ax;
    let t = tension.clamp(0.2, 0.8);
    // Horizontal exit stub from anchor for readability before curving toward callout box.
    let stub = (dx.abs() * 0.16).min(12.0).copysign(dx);
    let elbow_x = ax + stub;
    let span_x = bx - elbow_x;

    let c1x = elbow_x + span_x * t;
    let c1y = ay;
    let c2x = bx - span_x * t;
    let c2y = by;

    path.move_to(ax, ay);
    if stub.abs() > 0.5 {
        path.line_to(elbow_x, ay);
    }
    path.cubic_to(c1x, c1y, c2x, c2y, bx, by);
    path
}

/// Solve collision-free vertical stacking for margin memos on a single side (`Left` or `Right`).
///
/// Guarantees:
/// - Zero vertical overlap between any two placed callout boxes (`box[i].bottom + gap <= box[i+1].y`).
/// - Strict clamping within `[bounds_top, bounds_bottom]` whenever total required height fits.
/// - Minimal total vertical displacement from anchor Y via forward push-down, backward boundary
///   compaction, and contiguous-cluster spring centering.
pub fn solve_memo_stacking(
    page_index: usize,
    page_width_px: f64,
    content_rect: RectPx,
    spec: &MarginMemoSpec,
) -> Vec<PlacedMemoBox> {
    if !spec.enabled || spec.items.is_empty() {
        return Vec::new();
    }

    let mut left_items: Vec<&MarginMemoItem> = Vec::new();
    let mut right_items: Vec<&MarginMemoItem> = Vec::new();

    for item in &spec.items {
        let side = item
            .side_override
            .unwrap_or(spec.default_side)
            .resolve_for_page(page_index);
        match side {
            MemoSide::Left => left_items.push(item),
            MemoSide::Right | MemoSide::Outer | MemoSide::Inner => right_items.push(item),
        }
    }

    let bounds_top = content_rect.y.max(4.0);
    let bounds_bottom = rect_bottom(content_rect).max(bounds_top + 40.0);

    let mut placed = Vec::with_capacity(spec.items.len());
    if !left_items.is_empty() {
        let avail_left = (content_rect.x - spec.margin_inset_px * 2.0).max(40.0);
        let box_w = spec.box_width_px.min(avail_left).max(36.0);
        let box_x = (content_rect.x - spec.margin_inset_px - box_w).max(2.0);
        placed.extend(solve_single_side_stack(
            &mut left_items,
            MemoSide::Left,
            box_x,
            box_w,
            bounds_top,
            bounds_bottom,
            spec,
        ));
    }
    if !right_items.is_empty() {
        let right_edge = rect_right(content_rect);
        let avail_right = (page_width_px - right_edge - spec.margin_inset_px * 2.0).max(40.0);
        let box_w = spec.box_width_px.min(avail_right).max(36.0);
        let box_x = (right_edge + spec.margin_inset_px).min((page_width_px - box_w - 2.0).max(0.0));
        placed.extend(solve_single_side_stack(
            &mut right_items,
            MemoSide::Right,
            box_x,
            box_w,
            bounds_top,
            bounds_bottom,
            spec,
        ));
    }

    placed
}

fn solve_single_side_stack(
    items: &mut [&MarginMemoItem],
    side: MemoSide,
    box_x: f64,
    box_w: f64,
    bounds_top: f64,
    bounds_bottom: f64,
    spec: &MarginMemoSpec,
) -> Vec<PlacedMemoBox> {
    items.sort_by(|a, b| {
        a.anchor_y
            .total_cmp(&b.anchor_y)
            .then_with(|| a.anchor_x.total_cmp(&b.anchor_x))
            .then_with(|| a.id.cmp(&b.id))
    });

    let gap = spec.min_gap_px.max(0.0);
    let pad = spec.padding_px.max(2.0);
    let header_h = spec.header_height_px.max(10.0);
    let line_h = spec.line_height_px.max(8.0);

    let n = items.len();
    let mut heights: Vec<f64> = Vec::with_capacity(n);
    let mut ideals: Vec<f64> = Vec::with_capacity(n);
    let mut ys: Vec<f64> = Vec::with_capacity(n);

    for item in items.iter() {
        let body_lines = item.lines.len().max(1) as f64;
        let h = pad * 2.0 + header_h + body_lines * line_h;
        let ideal =
            (item.anchor_y - header_h * 0.6).clamp(bounds_top, (bounds_bottom - h).max(bounds_top));
        heights.push(h);
        ideals.push(ideal);
        ys.push(ideal);
    }

    // Pass 1: Forward push-down to eliminate all overlaps top-to-bottom.
    for i in 1..n {
        let min_y = ys[i - 1] + heights[i - 1] + gap;
        if ys[i] < min_y {
            ys[i] = min_y;
        }
    }

    // Pass 2: Backward compaction if bottom box exceeds `bounds_bottom`.
    if let Some(&last_y) = ys.last() {
        let last_bottom = last_y + heights[n - 1];
        if last_bottom > bounds_bottom {
            let excess = last_bottom - bounds_bottom;
            ys[n - 1] -= excess;
            for i in (0..n.saturating_sub(1)).rev() {
                let max_y = ys[i + 1] - gap - heights[i];
                if ys[i] > max_y {
                    ys[i] = max_y;
                }
            }
            // If pushing upward violated `bounds_top`, re-anchor top at `bounds_top` and push down
            // strictly without overlaps (graceful overflow below `bounds_bottom` with 0 collisions).
            if ys[0] < bounds_top {
                ys[0] = bounds_top;
                for i in 1..n {
                    let min_y = ys[i - 1] + heights[i - 1] + gap;
                    if ys[i] < min_y {
                        ys[i] = min_y;
                    }
                }
            }
        }
    }

    // Pass 3: Contiguous-cluster spring relaxation toward mean ideal_y within slack bounds.
    let mut cluster_start = 0usize;
    while cluster_start < n {
        let mut cluster_end = cluster_start;
        while cluster_end + 1 < n {
            let expected_next = ys[cluster_end] + heights[cluster_end] + gap;
            if (ys[cluster_end + 1] - expected_next).abs() <= 1e-4 {
                cluster_end += 1;
            } else {
                break;
            }
        }

        if cluster_end > cluster_start {
            let count = (cluster_end - cluster_start + 1) as f64;
            let mean_err: f64 = (cluster_start..=cluster_end)
                .map(|k| ideals[k] - ys[k])
                .sum::<f64>()
                / count;

            let upper_limit = if cluster_start == 0 {
                bounds_top
            } else {
                ys[cluster_start - 1] + heights[cluster_start - 1] + gap
            };
            let lower_limit = if cluster_end + 1 == n {
                bounds_bottom
            } else {
                ys[cluster_end + 1] - gap
            };

            let max_up = (ys[cluster_start] - upper_limit).max(0.0);
            let max_down = (lower_limit - (ys[cluster_end] + heights[cluster_end])).max(0.0);
            let shift = mean_err.clamp(-max_up, max_down);

            if shift.abs() > 1e-6 {
                for y in &mut ys[cluster_start..=cluster_end] {
                    *y += shift;
                }
            }
        }
        cluster_start = cluster_end + 1;
    }

    let mut out = Vec::with_capacity(n);
    for (i, item) in items.iter().enumerate() {
        let box_rect = rect_px(box_x, ys[i], box_w, heights[i]);
        let attach_x = match side {
            MemoSide::Left => rect_right(box_rect),
            MemoSide::Right | MemoSide::Outer | MemoSide::Inner => box_rect.x,
        };
        let attach_y = box_rect.y + (pad + header_h * 0.5).min(box_rect.height * 0.5);
        let anchor_pt = (item.anchor_x, item.anchor_y);
        let attach_pt = (attach_x, attach_y);
        let leader_path = build_memo_leader_path(anchor_pt, attach_pt, spec.leader_tension);

        out.push(PlacedMemoBox {
            id: item.id,
            side,
            box_rect,
            ideal_y: ideals[i],
            displacement_y: ys[i] - ideals[i],
            anchor_point: anchor_pt,
            attach_point: attach_pt,
            leader_path,
        });
    }

    out
}

/// Emit Paint IR v2 commands for all placed margin-memo callout boxes and their Bezier leaders.
fn emit_memo_boxes(placed: &[PlacedMemoBox], spec: &MarginMemoSpec, out: &mut Vec<PaintCommand>) {
    let mut item_by_id: std::collections::BTreeMap<u64, &MarginMemoItem> =
        std::collections::BTreeMap::new();
    for item in &spec.items {
        item_by_id.insert(item.id, item);
    }

    for pb in placed {
        let Some(&item) = item_by_id.get(&pb.id) else {
            continue;
        };

        // Optional translucent highlight over anchored text span.
        if let Some(hl) = item.anchor_highlight_rect
            && rect_is_valid(hl)
            && hl.width > 0.0
            && hl.height > 0.0
        {
            out.push(PaintCommand::FillRect {
                rect: hl,
                brush: PaintBrush::Solid(item.accent_color.with_alpha(48)),
            });
        }

        // Smooth cubic Bezier leader connector.
        let leader_stroke = StrokeStyle {
            width: spec.leader_stroke_width_px.max(0.5),
            dash_array: vec![3.0, 2.0],
            dash_offset: 0.0,
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: 4.0,
        };
        out.push(PaintCommand::StrokePath {
            path: pb.leader_path.clone(),
            stroke: leader_stroke,
            color: item.accent_color,
        });

        // Optional small dot at the anchor coordinate.
        if spec.show_anchor_dot {
            out.push(PaintCommand::DrawEllipse {
                cx: pb.anchor_point.0,
                cy: pb.anchor_point.1,
                rx: 2.2,
                ry: 2.2,
                fill: Some(PaintBrush::Solid(item.accent_color)),
                stroke: None,
            });
        }

        // Rounded callout card background and border.
        let r = spec.corner_radius_px.max(0.0);
        let card_path = VectorPath::from_rounded_rect(
            pb.box_rect.x,
            pb.box_rect.y,
            pb.box_rect.width,
            pb.box_rect.height,
            r,
            r,
        );
        out.push(PaintCommand::FillPath {
            path: card_path.clone(),
            fill_rule: FillRule::NonZero,
            brush: PaintBrush::Solid(item.background_color),
        });
        out.push(PaintCommand::StrokePath {
            path: card_path,
            stroke: StrokeStyle::solid(0.85),
            color: item.accent_color,
        });

        // Left accent stripe inside the callout card.
        let stripe_rect = rect_px(
            pb.box_rect.x + 1.0,
            pb.box_rect.y + 1.0,
            3.0_f64.min(pb.box_rect.width * 0.2),
            (pb.box_rect.height - 2.0).max(0.0),
        );
        out.push(PaintCommand::FillRect {
            rect: stripe_rect,
            brush: PaintBrush::Solid(item.accent_color),
        });

        // Author header line (+ optional timestamp).
        let text_x = pb.box_rect.x + spec.padding_px + 3.0;
        let header_text = match &item.timestamp {
            Some(ts) if !ts.is_empty() => format!("{} ({ts})", item.author),
            _ => item.author.clone(),
        };
        let header_fs = (spec.font_size_px * 0.92).max(6.0);
        let header_y = pb.box_rect.y + spec.padding_px + header_fs * 0.9;
        let max_text_w = (pb.box_rect.width - spec.padding_px * 2.0 - 4.0).max(10.0);

        out.push(PaintCommand::DrawText {
            x: text_x,
            y: header_y,
            text: header_text.clone(),
            font_family: spec.font_family.clone(),
            font_resource_id: None,
            font_size_px: header_fs,
            bold: true,
            italic: false,
            color: item.accent_color.darken(0.25),
            width_px: estimate_text_width_px(&header_text, header_fs).min(max_text_w),
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: spec.editor_only,
        });

        // Memo body lines.
        let mut line_y =
            pb.box_rect.y + spec.padding_px + spec.header_height_px + spec.font_size_px * 0.85;
        for line in &item.lines {
            if !line.is_empty() {
                out.push(PaintCommand::DrawText {
                    x: text_x,
                    y: line_y,
                    text: line.clone(),
                    font_family: spec.font_family.clone(),
                    font_resource_id: None,
                    font_size_px: spec.font_size_px.max(5.0),
                    bold: false,
                    italic: false,
                    color: item.text_color,
                    width_px: estimate_text_width_px(line, spec.font_size_px).min(max_text_w),
                    ratio_percent: 100,
                    spacing_percent: 0,
                    decorations: Box::new(TextDecorations::default()),
                    source_id: None,
                    editor_only: spec.editor_only,
                });
            }
            line_y += spec.line_height_px.max(spec.font_size_px);
        }
    }
}

/// Emit line-number gutter labels for all matching lines in `spec`.
fn emit_line_numbers(
    content_rect: RectPx,
    spec: &LineNumberGutterSpec,
    out: &mut Vec<PaintCommand>,
) -> usize {
    if !spec.enabled || spec.entries.is_empty() {
        return 0;
    }
    let step = spec.step.max(1);
    let fs = spec.font_size_px.max(5.0);
    let dist = spec.distance_from_body_px.max(4.0);
    let mut emitted = 0usize;

    for (idx, entry) in spec.entries.iter().enumerate() {
        let display_num = match spec.restart_mode {
            LineNumberRestartMode::EachPage => spec.start_number.saturating_add(idx as u32),
            LineNumberRestartMode::Continuous | LineNumberRestartMode::EachSection => {
                spec.start_number.saturating_add(entry.line_index)
            }
        };
        if display_num == 0 || !display_num.is_multiple_of(step) {
            continue;
        }
        let label = display_num.to_string();
        let label_w = estimate_text_width_px(&label, fs);
        let anchor_x = entry.column_x.unwrap_or(content_rect.x);
        let x = match spec.side {
            LineNumberSide::Left => (anchor_x - dist - label_w).max(2.0),
            LineNumberSide::Right => rect_right(content_rect) + dist,
        };

        out.push(PaintCommand::DrawText {
            x,
            y: entry.baseline_y,
            text: label,
            font_family: spec.font_family.clone(),
            font_resource_id: None,
            font_size_px: fs,
            bold: false,
            italic: false,
            color: spec.color,
            width_px: label_w,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(TextDecorations::default()),
            source_id: None,
            editor_only: false,
        });
        emitted += 1;
    }

    emitted
}

/// Merge adjacent or overlapping vertical revision spans (`변경 추적 세로선`) sharing identical
/// resolved side, kind, and color within `spec.merge_gap_px`.
pub fn merge_revision_spans(
    page_index: usize,
    content_rect: RectPx,
    spec: &RevisionBarSpec,
) -> Vec<MergedRevisionBar> {
    if !spec.enabled || spec.spans.is_empty() {
        return Vec::new();
    }

    #[derive(Debug, Clone, Copy)]
    struct NormalizedSpan {
        side: RevisionBarSide,
        kind: RevisionKind,
        color: PaintColor,
        y_top: f64,
        y_bottom: f64,
    }

    let mut normalized: Vec<NormalizedSpan> = Vec::with_capacity(spec.spans.len());
    for span in &spec.spans {
        if !span.y_top.is_finite() || !span.y_bottom.is_finite() {
            continue;
        }
        let side = span
            .side_override
            .unwrap_or(spec.default_side)
            .resolve_for_page(page_index);
        if side == RevisionBarSide::None {
            continue;
        }
        let y_top = span.y_top.min(span.y_bottom);
        let y_bottom = span.y_top.max(span.y_bottom);
        if (y_bottom - y_top) <= 1e-6 {
            continue;
        }
        let color = span.color.unwrap_or(match span.kind {
            RevisionKind::Insertion => spec.default_insertion_color,
            RevisionKind::Deletion => spec.default_deletion_color,
            RevisionKind::FormatChange => spec.default_format_color,
            RevisionKind::Moved => spec.default_moved_color,
        });
        normalized.push(NormalizedSpan {
            side,
            kind: span.kind,
            color,
            y_top,
            y_bottom,
        });
    }

    // Group deterministically by (side, color, kind), then sort by y_top ascending.
    normalized.sort_by(|a, b| {
        (a.side as u8)
            .cmp(&(b.side as u8))
            .then_with(|| {
                (a.color.r, a.color.g, a.color.b, a.color.a)
                    .cmp(&(b.color.r, b.color.g, b.color.b, b.color.a))
            })
            .then_with(|| (a.kind as u8).cmp(&(b.kind as u8)))
            .then_with(|| a.y_top.total_cmp(&b.y_top))
            .then_with(|| a.y_bottom.total_cmp(&b.y_bottom))
    });

    let gap = spec.merge_gap_px.max(0.0);
    let offset = spec.offset_from_body_px.max(1.0);
    let bar_w = spec.bar_width_px.max(0.5);
    let mut merged: Vec<MergedRevisionBar> = Vec::new();

    for span in normalized {
        let x_px = match span.side {
            RevisionBarSide::Left => (content_rect.x - offset - bar_w).max(1.0),
            RevisionBarSide::Right => rect_right(content_rect) + offset,
            RevisionBarSide::Outer | RevisionBarSide::Inner | RevisionBarSide::None => continue,
        };

        if let Some(last) = merged.last_mut()
            && last.side == span.side
            && last.kind == span.kind
            && last.color == span.color
            && span.y_top <= last.y_bottom + gap + 1e-6
        {
            if span.y_bottom > last.y_bottom {
                last.y_bottom = span.y_bottom;
            }
            last.merged_count += 1;
            continue;
        }

        merged.push(MergedRevisionBar {
            side: span.side,
            x_px,
            y_top: span.y_top,
            y_bottom: span.y_bottom,
            kind: span.kind,
            color: span.color,
            merged_count: 1,
        });
    }

    merged
}

/// Compose all marginalia subsystems (footnotes, endnotes, margin memos, line numbers, and
/// revision bars) for a single page.
pub fn compose_marginalia(
    page_index: usize,
    page_width_px: f64,
    page_height_px: f64,
    margins: &PageMarginsPx,
    spec: &MarginaliaSpec,
) -> MarginaliaLayoutResult {
    let content_rect = margins.content_rect(page_width_px, page_height_px);
    let mut result = MarginaliaLayoutResult::default();

    // 1. Footnote area (dynamic separator + multi-page continuation split).
    let split = split_footnotes_for_page(page_index, &spec.footnotes);
    if !split.placed.is_empty() {
        let bottom_y = spec
            .footnotes
            .area_bottom_y_px
            .unwrap_or_else(|| rect_bottom(content_rect));
        let area_top_y = (bottom_y - split.total_used_height_px).max(content_rect.y);
        let active_sep = if split.is_continuation_page {
            spec.footnotes
                .continuation_separator
                .unwrap_or(spec.footnotes.separator)
        } else {
            spec.footnotes.separator
        };

        emit_separator_rule(
            content_rect.x,
            area_top_y,
            content_rect.width,
            &active_sep,
            &mut result.footnote_endnote_commands,
        );

        let prefix = spec
            .footnotes
            .carryover
            .as_ref()
            .map_or("(계속) ", |c| c.continuation_marker_prefix.as_str());
        emit_note_entries(
            content_rect.x,
            area_top_y + split.separator_height_px,
            spec.footnotes.marker_indent_px,
            prefix,
            &split.placed,
            &mut result.footnote_endnote_commands,
        );

        result.footnote_area_rect = Some(rect_px(
            content_rect.x,
            area_top_y,
            content_rect.width,
            split.total_used_height_px,
        ));
        result.placed_footnote_count = split.placed.len();
        result.deferred_footnote_count = split.deferred_count;
        result.used_continuation_separator = split.is_continuation_page;
        result.continuation_packet = split.overflow;
    }

    // 2. Optional endnote area.
    if let Some(ref endnotes) = spec.endnotes
        && !endnotes.entries.is_empty()
    {
        let start_y = endnotes.start_y_px.max(content_rect.y);
        emit_separator_rule(
            content_rect.x,
            start_y,
            content_rect.width,
            &endnotes.separator,
            &mut result.footnote_endnote_commands,
        );
        emit_note_entries(
            content_rect.x,
            start_y + endnotes.separator.total_height_px(),
            endnotes.marker_indent_px,
            "",
            &endnotes.entries,
            &mut result.footnote_endnote_commands,
        );
        result.emitted_endnote_count = endnotes.entries.len();
    }

    // 3. Collision-free margin memos (`메모`) with Bezier leader connectors.
    let placed_memos = solve_memo_stacking(page_index, page_width_px, content_rect, &spec.memos);
    if !placed_memos.is_empty() {
        emit_memo_boxes(
            &placed_memos,
            &spec.memos,
            &mut result.margin_annotation_commands,
        );
        result.placed_memos = placed_memos;
    }

    // 4. Line-number gutter.
    result.emitted_line_number_count = emit_line_numbers(
        content_rect,
        &spec.line_numbers,
        &mut result.margin_annotation_commands,
    );

    // 5. Merged vertical track-change revision bars (`변경 추적 세로선`).
    let bars = merge_revision_spans(page_index, content_rect, &spec.revision_bars);
    let bar_w = spec.revision_bars.bar_width_px.max(0.5);
    for bar in &bars {
        result
            .margin_annotation_commands
            .push(PaintCommand::FillRect {
                rect: rect_px(
                    bar.x_px,
                    bar.y_top,
                    bar_w,
                    (bar.y_bottom - bar.y_top).max(0.0),
                ),
                brush: PaintBrush::Solid(bar.color),
            });
    }
    result.merged_revision_bars = bars;

    result
}

/// Fast deterministic text advance estimate (CJK wide glyphs = 1.0 em, ASCII = 0.56 em).
fn estimate_text_width_px(text: &str, font_size_px: f64) -> f64 {
    let fs = font_size_px.max(1.0);
    let mut units = 0.0;
    for ch in text.chars() {
        if ch.is_ascii() {
            units += 0.56;
        } else {
            units += 1.0;
        }
    }
    (units * fs).max(fs * 0.5)
}

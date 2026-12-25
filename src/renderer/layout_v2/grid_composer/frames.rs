//! Linked text frame threading engine (`Frame A -> Frame B -> Frame C`) across arbitrary
//! pages and rectangles with frame inset margins, vertical alignment, paragraph splitting
//! with orphan/widow constraints, cycle detection, and editor-only overflow warning markers
//! (Wave 17, 100% WASM-safe).

use crate::paint::{
    BorderLineStyle, GroupMetadata, LayerNode, PaintBrush, PaintColor, PaintCommand, SemanticRole,
    StrokeStyle, TextDecorations,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const EPS: f64 = 1e-6;
const MARKER_BADGE_PX: f64 = 10.0;

#[inline]
fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn sanitize_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// Unique identifier for a text frame participating in a linked story thread.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct FrameId(pub u32);

impl FrameId {
    #[inline]
    pub const fn new(id: u32) -> Self {
        Self(id)
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// Inner padding (inset margins) between a frame's outer bounding box and its text area.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameInsets {
    pub left_px: f64,
    pub right_px: f64,
    pub top_px: f64,
    pub bottom_px: f64,
}

impl FrameInsets {
    pub const ZERO: Self = Self {
        left_px: 0.0,
        right_px: 0.0,
        top_px: 0.0,
        bottom_px: 0.0,
    };

    pub const fn new(left_px: f64, right_px: f64, top_px: f64, bottom_px: f64) -> Self {
        Self {
            left_px,
            right_px,
            top_px,
            bottom_px,
        }
    }

    pub const fn uniform(px: f64) -> Self {
        Self {
            left_px: px,
            right_px: px,
            top_px: px,
            bottom_px: px,
        }
    }
}

/// Vertical alignment of composed content inside each linked frame's inset content box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FrameVerticalAlign {
    #[default]
    Top,
    Middle,
    Bottom,
    /// Distribute remaining vertical slack evenly across inter-block (or inter-line) gaps.
    Justified,
}

/// Definition of a single text frame that may be chained to another frame on any page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkedFrameSpec {
    pub id: FrameId,
    /// Arbitrary 0-based page index hosting this frame (supports non-sequential jumps).
    pub page_index: usize,
    /// Outer frame geometry in page-local CSS pixels.
    pub bounds: RectPx,
    #[serde(default)]
    pub insets: FrameInsets,
    #[serde(default)]
    pub vertical_align: FrameVerticalAlign,
    /// Next frame in the overflow thread (`None` terminates the thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_frame: Option<FrameId>,
    /// Clip drawing to the frame's content box.
    #[serde(default = "default_true")]
    pub clip_overflow: bool,
    /// Emit an editor-only `[+]` overset warning marker when text overflows the terminal frame.
    #[serde(default = "default_true")]
    pub show_overflow_marker: bool,
}

fn default_true() -> bool {
    true
}

impl LinkedFrameSpec {
    pub fn new(id: FrameId, page_index: usize, bounds: RectPx) -> Self {
        Self {
            id,
            page_index,
            bounds,
            insets: FrameInsets::ZERO,
            vertical_align: FrameVerticalAlign::Top,
            next_frame: None,
            clip_overflow: true,
            show_overflow_marker: true,
        }
    }

    pub fn with_insets(mut self, insets: FrameInsets) -> Self {
        self.insets = insets;
        self
    }

    pub fn with_vertical_align(mut self, align: FrameVerticalAlign) -> Self {
        self.vertical_align = align;
        self
    }

    pub fn linked_to(mut self, next: FrameId) -> Self {
        self.next_frame = Some(next);
        self
    }

    /// Inner content rectangle obtained by shrinking `bounds` by `insets`.
    pub fn content_rect(&self) -> RectPx {
        let bx = sanitize_coord(self.bounds.x);
        let by = sanitize_coord(self.bounds.y);
        let bw = sanitize_nonneg(self.bounds.width);
        let bh = sanitize_nonneg(self.bounds.height);
        let il = sanitize_nonneg(self.insets.left_px);
        let ir = sanitize_nonneg(self.insets.right_px);
        let it = sanitize_nonneg(self.insets.top_px);
        let ib = sanitize_nonneg(self.insets.bottom_px);

        let width = (bw - il - ir).max(0.0);
        let height = (bh - it - ib).max(0.0);
        let x = bx + il.min(bw);
        let y = by + it.min(bh);
        RectPx {
            x,
            y,
            width,
            height,
        }
    }
}

/// Single shaped line inside a [`ThreadedBlock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadedLine {
    pub height_px: f64,
    #[serde(default)]
    pub width_px: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl ThreadedLine {
    pub fn new(height_px: f64) -> Self {
        Self {
            height_px,
            width_px: 0.0,
            text: None,
        }
    }

    pub fn with_text(height_px: f64, width_px: f64, text: impl Into<String>) -> Self {
        Self {
            height_px,
            width_px,
            text: Some(text.into()),
        }
    }
}

/// Flow block (paragraph or atomic object) threaded through linked text frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadedBlock {
    pub id: usize,
    pub lines: Vec<ThreadedLine>,
    #[serde(default)]
    pub space_before_px: f64,
    #[serde(default)]
    pub space_after_px: f64,
    /// Keep all lines of this block inside a single frame when it fits a fresh frame.
    #[serde(default)]
    pub keep_together: bool,
    /// Keep this block in the same frame as the beginning of the following block when feasible.
    #[serde(default)]
    pub keep_with_next: bool,
    /// Force this block to start at the top of the next linked frame.
    #[serde(default)]
    pub force_frame_break_before: bool,
    /// Minimum lines required at the bottom of a frame before splitting (default 1).
    #[serde(default = "default_one")]
    pub min_orphan_lines: usize,
    /// Minimum lines carried over to the top of the next frame after splitting (default 1).
    #[serde(default = "default_one")]
    pub min_widow_lines: usize,
}

fn default_one() -> usize {
    1
}

impl ThreadedBlock {
    /// Construct a multi-line paragraph block from raw line heights in CSS px.
    pub fn from_line_heights(id: usize, heights: &[f64]) -> Self {
        Self {
            id,
            lines: heights.iter().copied().map(ThreadedLine::new).collect(),
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_together: false,
            keep_with_next: false,
            force_frame_break_before: false,
            min_orphan_lines: 1,
            min_widow_lines: 1,
        }
    }

    /// Construct a single-line indivisible block (e.g. inline graphic or heading line).
    pub fn solid(id: usize, height_px: f64) -> Self {
        Self {
            id,
            lines: vec![ThreadedLine::new(height_px)],
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_together: true,
            keep_with_next: false,
            force_frame_break_before: false,
            min_orphan_lines: 1,
            min_widow_lines: 1,
        }
    }

    /// Total stacked height of lines `start..end`.
    pub fn lines_range_height(&self, start: usize, end: usize) -> f64 {
        let s = start.min(self.lines.len());
        let e = end.min(self.lines.len());
        if s >= e {
            return 0.0;
        }
        self.lines[s..e]
            .iter()
            .map(|l| sanitize_nonneg(l.height_px))
            .sum()
    }
}

/// Concrete page-space placement of a single line inside a composed frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedFrameLine {
    pub block_id: usize,
    pub line_index: usize,
    pub rect: RectPx,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Concrete placement of a full or split [`ThreadedBlock`] inside a single frame.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedFrameBlock {
    pub block_id: usize,
    pub source_index: usize,
    /// `[start_line, end_line)` range of lines from the source block placed in this frame.
    pub line_range: (usize, usize),
    pub rect: RectPx,
    pub lines: Vec<PlacedFrameLine>,
    /// `true` if earlier lines of this block were placed in a preceding frame.
    pub is_continuation: bool,
    /// `true` if remaining lines of this block spill into a subsequent frame (or overset).
    pub continues_to_next: bool,
}

/// Visual indicator kind for linked frame ports and overset text warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverflowMarkerKind {
    /// Terminal frame ran out of vertical space with unplaced overset text (`[+]` badge).
    OversetText,
    /// Out-port indicator showing story flows out to the next linked frame.
    ThreadOutPort,
    /// In-port indicator showing story flowed in from a preceding linked frame.
    ThreadInPort,
}

/// Editor-only visual warning/port marker anchored to a linked text frame corner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverflowWarningMarker {
    pub frame_id: FrameId,
    pub page_index: usize,
    pub kind: OverflowMarkerKind,
    pub marker_rect: RectPx,
    pub hidden_block_count: usize,
    pub hidden_line_count: usize,
    pub message: String,
}

impl OverflowWarningMarker {
    /// Emit backend-agnostic Paint IR v2 commands for this marker.
    /// Wrapped with `editor_only: true` when emitted into a scene tree so print profiles omit it.
    pub fn to_paint_commands(&self) -> Vec<PaintCommand> {
        let (fill, stroke_col, glyph) = match self.kind {
            OverflowMarkerKind::OversetText => (
                PaintColor::rgb(255, 240, 240),
                PaintColor::rgb(204, 34, 34),
                "+",
            ),
            OverflowMarkerKind::ThreadOutPort => (
                PaintColor::rgb(235, 244, 255),
                PaintColor::rgb(32, 102, 196),
                ">",
            ),
            OverflowMarkerKind::ThreadInPort => (
                PaintColor::rgb(235, 244, 255),
                PaintColor::rgb(32, 102, 196),
                ">",
            ),
        };

        let mut cmds = vec![
            PaintCommand::FillRect {
                rect: self.marker_rect,
                brush: PaintBrush::Solid(fill),
            },
            PaintCommand::StrokeRect {
                rect: self.marker_rect,
                stroke: StrokeStyle::solid(1.0),
                color: stroke_col,
            },
        ];

        if self.kind == OverflowMarkerKind::OversetText {
            let cx = self.marker_rect.x + self.marker_rect.width * 0.5;
            let cy = self.marker_rect.y + self.marker_rect.height * 0.5;
            let arm = (self.marker_rect.width.min(self.marker_rect.height) * 0.3).max(1.5);
            cmds.push(PaintCommand::StrokeLine {
                x1: cx - arm,
                y1: cy,
                x2: cx + arm,
                y2: cy,
                stroke: StrokeStyle::solid(1.2),
                color: stroke_col,
                border_style: BorderLineStyle::Solid,
            });
            cmds.push(PaintCommand::StrokeLine {
                x1: cx,
                y1: cy - arm,
                x2: cx,
                y2: cy + arm,
                stroke: StrokeStyle::solid(1.2),
                color: stroke_col,
                border_style: BorderLineStyle::Solid,
            });
        } else {
            cmds.push(PaintCommand::DrawText {
                x: self.marker_rect.x + 2.0,
                y: self.marker_rect.y + self.marker_rect.height - 2.0,
                text: glyph.to_string(),
                font_family: "sans-serif".to_string(),
                font_resource_id: None,
                font_size_px: 8.0,
                bold: true,
                italic: false,
                color: stroke_col,
                width_px: self.marker_rect.width,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: true,
            });
        }

        cmds
    }
}

/// Composed result for a single frame in a linked thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposedFrame {
    pub frame_id: FrameId,
    pub page_index: usize,
    pub outer_bounds: RectPx,
    pub content_bounds: RectPx,
    pub vertical_align: FrameVerticalAlign,
    pub used_height_px: f64,
    pub remaining_height_px: f64,
    pub blocks: Vec<PlacedFrameBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_from: Option<FrameId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_to: Option<FrameId>,
    pub is_overset: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub markers: Vec<OverflowWarningMarker>,
}

/// Record of content that could not fit into the terminal frame of a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OversetRemainder {
    pub block_id: usize,
    pub source_index: usize,
    pub start_line: usize,
    pub total_lines: usize,
    pub remaining_height_px: f64,
}

/// Complete output of threading a story across linked frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameThreadResult {
    /// Resolved linear chain order (`Frame A -> Frame B -> Frame C`).
    pub thread_order: Vec<FrameId>,
    /// `true` if a cycle was detected in `next_frame` links and broken safely.
    pub cycle_detected: bool,
    pub frames: Vec<ComposedFrame>,
    pub overset_blocks: Vec<OversetRemainder>,
    pub overflow_warnings: Vec<OverflowWarningMarker>,
    pub total_lines_placed: usize,
    pub total_lines_overset: usize,
}

impl FrameThreadResult {
    /// Returns `true` if any lines spilled past the end of the frame chain.
    pub fn has_overflow(&self) -> bool {
        !self.overset_blocks.is_empty()
    }

    /// Emit editor-only Paint IR v2 overlay nodes (overset `[+]` warnings and thread ports)
    /// for a given `page_index`, suitable for `PaintPlane::PageForeground`.
    pub fn emit_overlay_nodes(&self, page_index: usize) -> Vec<LayerNode> {
        let mut nodes = Vec::new();
        for frame in &self.frames {
            if frame.page_index != page_index || frame.markers.is_empty() {
                continue;
            }
            let mut cmds = Vec::new();
            for marker in &frame.markers {
                cmds.extend(marker.to_paint_commands());
            }
            if !cmds.is_empty() {
                let mut meta = GroupMetadata::with_role(SemanticRole::Shape).editor_only();
                meta.id = Some(format!("frame-markers-{}", frame.frame_id.raw()));
                meta.label = Some("Linked Frame Thread Markers".to_string());
                nodes.push(LayerNode::Group {
                    transform: None,
                    clip: None,
                    opacity: 1.0,
                    blend_mode: crate::paint::BlendMode::Normal,
                    isolation: false,
                    metadata: Some(meta),
                    children: vec![LayerNode::leaf(cmds)],
                });
            }
        }
        nodes
    }
}

/// Resolve the linear frame traversal chain starting at `start_frame`.
/// Stops cleanly upon reaching `None`, a missing target ID, or a link cycle.
pub fn resolve_thread_order(
    frames: &[LinkedFrameSpec],
    start_frame: FrameId,
) -> (Vec<FrameId>, bool) {
    let by_id: BTreeMap<FrameId, &LinkedFrameSpec> = frames.iter().map(|f| (f.id, f)).collect();
    let mut visited = BTreeSet::new();
    let mut order = Vec::new();
    let mut cycle_detected = false;

    let mut cur = Some(start_frame);
    while let Some(fid) = cur {
        if !visited.insert(fid) {
            cycle_detected = true;
            break;
        }
        let Some(spec) = by_id.get(&fid) else {
            break;
        };
        order.push(fid);
        cur = spec.next_frame;
    }

    (order, cycle_detected)
}

/// Convenience helper that chains frames in slice order (`frames[0] -> frames[1] -> ...`)
/// ignoring existing `next_frame` fields, then threads `blocks` through them.
pub fn compose_sequential_frames(
    frames: &[LinkedFrameSpec],
    blocks: &[ThreadedBlock],
) -> FrameThreadResult {
    if frames.is_empty() {
        return compose_thread(&[], FrameId::new(0), blocks);
    }
    let mut chained: Vec<LinkedFrameSpec> = frames.to_vec();
    for i in 0..chained.len() {
        chained[i].next_frame = chained.get(i + 1).map(|f| f.id);
    }
    let start_id = chained[0].id;
    compose_thread(&chained, start_id, blocks)
}

/// Compose `blocks` across a linked chain of [`LinkedFrameSpec`]s starting at `start_frame`.
///
/// Behavior:
/// - Follows explicit `next_frame` pointers across arbitrary pages/rectangles (with cycle guard).
/// - Respects per-frame `insets`, `vertical_align` (`Top`, `Middle`, `Bottom`, `Justified`),
///   `force_frame_break_before`, `keep_together`, `keep_with_next`, and orphan/widow line bounds.
/// - Splits tall multi-line paragraphs cleanly across consecutive frames.
/// - Emits `ThreadOutPort` / `ThreadInPort` markers on connected frames and an
///   `OverflowMarkerKind::OversetText` marker on the terminal frame whenever text overflows.
pub fn compose_thread(
    frames: &[LinkedFrameSpec],
    start_frame: FrameId,
    blocks: &[ThreadedBlock],
) -> FrameThreadResult {
    let by_id: BTreeMap<FrameId, &LinkedFrameSpec> = frames.iter().map(|f| (f.id, f)).collect();
    let (thread_order, cycle_detected) = resolve_thread_order(frames, start_frame);

    if thread_order.is_empty() {
        let mut overset_blocks = Vec::new();
        let mut total_lines_overset = 0usize;
        for (idx, b) in blocks.iter().enumerate() {
            let line_cnt = b.lines.len();
            if line_cnt > 0 {
                total_lines_overset += line_cnt;
                overset_blocks.push(OversetRemainder {
                    block_id: b.id,
                    source_index: idx,
                    start_line: 0,
                    total_lines: line_cnt,
                    remaining_height_px: b.lines_range_height(0, line_cnt),
                });
            }
        }
        return FrameThreadResult {
            thread_order,
            cycle_detected,
            frames: Vec::new(),
            overset_blocks,
            overflow_warnings: Vec::new(),
            total_lines_placed: 0,
            total_lines_overset,
        };
    }

    let ordered_specs: Vec<&LinkedFrameSpec> = thread_order
        .iter()
        .filter_map(|id| by_id.get(id).copied())
        .collect();

    let mut composed_frames: Vec<ComposedFrame> = Vec::with_capacity(ordered_specs.len());
    let mut block_idx = 0usize;
    let mut line_cursor = 0usize;
    let mut total_lines_placed = 0usize;
    let mut frame_had_inflow = vec![false; ordered_specs.len()];
    let mut frame_had_outflow = vec![false; ordered_specs.len()];

    for f_pos in 0..ordered_specs.len() {
        let spec = ordered_specs[f_pos];
        let content_rect = spec.content_rect();
        let max_h = content_rect.height;
        let next_content_h = ordered_specs
            .get(f_pos + 1)
            .map(|s| s.content_rect().height)
            .unwrap_or(0.0);

        let mut y_cursor = 0.0;
        let mut pending_space_after = 0.0;
        let mut placed_blocks: Vec<PlacedFrameBlock> = Vec::new();

        while block_idx < blocks.len() {
            let blk = &blocks[block_idx];
            if blk.lines.is_empty() {
                block_idx += 1;
                line_cursor = 0;
                continue;
            }

            let is_frame_empty = placed_blocks.is_empty();
            let is_continuation = line_cursor > 0;

            // Honor explicit frame break before a fresh block when current frame already has content.
            if !is_continuation && blk.force_frame_break_before && !is_frame_empty {
                frame_had_outflow[f_pos] = true;
                if f_pos + 1 < ordered_specs.len() {
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            }

            let sb = if is_frame_empty || is_continuation {
                0.0
            } else {
                sanitize_nonneg(blk.space_before_px)
            };
            let gap_before = if is_frame_empty {
                0.0
            } else {
                pending_space_after + sb
            };
            let available = (max_h - y_cursor - gap_before).max(0.0);
            let remaining_lines = blk.lines.len() - line_cursor;
            let whole_remaining_h = blk.lines_range_height(line_cursor, blk.lines.len());

            // Check if the entire remaining block fits cleanly.
            let whole_fits = whole_remaining_h <= available + EPS && max_h > EPS;

            // Check `keep_with_next` lookahead when starting a fresh block in a non-empty frame.
            if whole_fits
                && !is_frame_empty
                && blk.keep_with_next
                && block_idx + 1 < blocks.len()
                && f_pos + 1 < ordered_specs.len()
            {
                let next_blk = &blocks[block_idx + 1];
                if !next_blk.lines.is_empty() && !next_blk.force_frame_break_before {
                    let next_req_lines = next_blk.min_orphan_lines.max(1).min(next_blk.lines.len());
                    let next_req_h = next_blk.lines_range_height(0, next_req_lines);
                    let inter_gap = sanitize_nonneg(blk.space_after_px)
                        + sanitize_nonneg(next_blk.space_before_px);
                    let combined_needed = whole_remaining_h + inter_gap + next_req_h;
                    if combined_needed > available + EPS && combined_needed <= next_content_h + EPS
                    {
                        frame_had_outflow[f_pos] = true;
                        frame_had_inflow[f_pos + 1] = true;
                        break;
                    }
                }
            }

            if whole_fits {
                let start_l = line_cursor;
                let end_l = blk.lines.len();
                let block_y = y_cursor + gap_before;
                let placed = materialize_placed_block(
                    blk,
                    block_idx,
                    start_l,
                    end_l,
                    content_rect,
                    block_y,
                    is_continuation,
                    false,
                );
                y_cursor = block_y + placed.rect.height;
                pending_space_after = sanitize_nonneg(blk.space_after_px);
                total_lines_placed += end_l - start_l;
                placed_blocks.push(placed);

                block_idx += 1;
                line_cursor = 0;
                continue;
            }

            // Does not fit completely. Determine whether to push whole block to next frame
            // (if `keep_together`) or split lines cleanly.
            if max_h <= EPS {
                // Zero-height frame cannot accept any lines; move to next frame.
                if f_pos + 1 < ordered_specs.len() {
                    frame_had_outflow[f_pos] = true;
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            }

            if blk.keep_together && !is_frame_empty && whole_remaining_h <= next_content_h + EPS {
                frame_had_outflow[f_pos] = true;
                if f_pos + 1 < ordered_specs.len() {
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            }

            // Count how many consecutive lines starting at `line_cursor` fit inside `available`.
            let mut fit_count = 0usize;
            let mut acc_h = 0.0;
            for line in &blk.lines[line_cursor..] {
                let lh = sanitize_nonneg(line.height_px);
                if acc_h + lh <= available + EPS {
                    acc_h += lh;
                    fit_count += 1;
                } else {
                    break;
                }
            }

            // Apply orphan/widow constraints when splitting a multi-line paragraph.
            let min_orphan = blk.min_orphan_lines.max(1);
            let min_widow = blk.min_widow_lines.max(1);

            if fit_count > 0 && fit_count < remaining_lines {
                if !is_continuation && fit_count < min_orphan {
                    fit_count = 0;
                } else if remaining_lines - fit_count < min_widow {
                    // Pull extra lines onto next frame so the widow count is satisfied if possible.
                    let adjusted = remaining_lines.saturating_sub(min_widow);
                    if (!is_continuation && adjusted < min_orphan) || adjusted == 0 {
                        fit_count = 0;
                    } else {
                        fit_count = adjusted;
                    }
                }
            }

            // If nothing fit and the frame already has content, spill cleanly to the next frame.
            if fit_count == 0 && !is_frame_empty {
                frame_had_outflow[f_pos] = true;
                if f_pos + 1 < ordered_specs.len() {
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            }

            // If the frame is completely empty and even 1 line exceeds `max_h`:
            // - If a subsequent frame has strictly taller capacity where it might fit, defer to it.
            // - Otherwise, if this is a non-zero height frame and no taller frame exists, stop here
            //   so overset detection accurately reports the overflow instead of silently clipping.
            if fit_count == 0 {
                let taller_ahead = ordered_specs[f_pos + 1..]
                    .iter()
                    .any(|s| s.content_rect().height >= blk.lines[line_cursor].height_px - EPS);
                if taller_ahead {
                    frame_had_outflow[f_pos] = true;
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            }

            let start_l = line_cursor;
            let end_l = line_cursor + fit_count;
            let continues = end_l < blk.lines.len();
            let block_y = y_cursor + gap_before;
            let placed = materialize_placed_block(
                blk,
                block_idx,
                start_l,
                end_l,
                content_rect,
                block_y,
                is_continuation,
                continues,
            );
            y_cursor = block_y + placed.rect.height;
            pending_space_after = if continues {
                0.0
            } else {
                sanitize_nonneg(blk.space_after_px)
            };
            total_lines_placed += fit_count;
            placed_blocks.push(placed);

            if continues {
                line_cursor = end_l;
                frame_had_outflow[f_pos] = true;
                if f_pos + 1 < ordered_specs.len() {
                    frame_had_inflow[f_pos + 1] = true;
                }
                break;
            } else {
                block_idx += 1;
                line_cursor = 0;
            }
        }

        let used_h = y_cursor;
        let remaining_h = (max_h - used_h).max(0.0);
        let is_last_frame = f_pos + 1 == ordered_specs.len();
        let has_remaining_story = block_idx < blocks.len();

        // Apply frame vertical alignment (`Top` / `Middle` / `Bottom` / `Justified`).
        if !placed_blocks.is_empty() && remaining_h > EPS {
            apply_frame_vertical_align(
                &mut placed_blocks,
                spec.vertical_align,
                remaining_h,
                is_last_frame && has_remaining_story,
            );
        }

        let linked_from = if f_pos > 0 {
            Some(ordered_specs[f_pos - 1].id)
        } else {
            None
        };
        let linked_to = ordered_specs.get(f_pos + 1).map(|s| s.id);

        composed_frames.push(ComposedFrame {
            frame_id: spec.id,
            page_index: spec.page_index,
            outer_bounds: spec.bounds,
            content_bounds: content_rect,
            vertical_align: spec.vertical_align,
            used_height_px: used_h,
            remaining_height_px: remaining_h,
            blocks: placed_blocks,
            linked_from,
            linked_to,
            is_overset: false,
            markers: Vec::new(),
        });
    }

    // Collect overset remainder blocks & lines.
    let mut overset_blocks = Vec::new();
    let mut total_lines_overset = 0usize;
    while block_idx < blocks.len() {
        let blk = &blocks[block_idx];
        if line_cursor < blk.lines.len() {
            let rem_lines = blk.lines.len() - line_cursor;
            total_lines_overset += rem_lines;
            overset_blocks.push(OversetRemainder {
                block_id: blk.id,
                source_index: block_idx,
                start_line: line_cursor,
                total_lines: blk.lines.len(),
                remaining_height_px: blk.lines_range_height(line_cursor, blk.lines.len()),
            });
        }
        block_idx += 1;
        line_cursor = 0;
    }

    // Attach thread in/out port markers and terminal overset warning markers.
    let mut overflow_warnings = Vec::new();
    let last_idx = composed_frames.len().saturating_sub(1);
    for (i, frame) in composed_frames.iter_mut().enumerate() {
        let spec = ordered_specs[i];
        let b = frame.outer_bounds;

        if frame_had_inflow[i] && frame.linked_from.is_some() {
            let in_rect = RectPx {
                x: b.x - MARKER_BADGE_PX * 0.5,
                y: b.y + 4.0,
                width: MARKER_BADGE_PX,
                height: MARKER_BADGE_PX,
            };
            frame.markers.push(OverflowWarningMarker {
                frame_id: frame.frame_id,
                page_index: frame.page_index,
                kind: OverflowMarkerKind::ThreadInPort,
                marker_rect: in_rect,
                hidden_block_count: 0,
                hidden_line_count: 0,
                message: format!(
                    "Thread in-port from frame {}",
                    frame.linked_from.map_or(0, FrameId::raw)
                ),
            });
        }

        if frame_had_outflow[i] && frame.linked_to.is_some() {
            let out_rect = RectPx {
                x: b.x + b.width - MARKER_BADGE_PX * 0.5,
                y: b.y + (b.height - MARKER_BADGE_PX - 4.0).max(0.0),
                width: MARKER_BADGE_PX,
                height: MARKER_BADGE_PX,
            };
            frame.markers.push(OverflowWarningMarker {
                frame_id: frame.frame_id,
                page_index: frame.page_index,
                kind: OverflowMarkerKind::ThreadOutPort,
                marker_rect: out_rect,
                hidden_block_count: 0,
                hidden_line_count: 0,
                message: format!(
                    "Thread out-port to frame {}",
                    frame.linked_to.map_or(0, FrameId::raw)
                ),
            });
        }

        if i == last_idx && !overset_blocks.is_empty() {
            frame.is_overset = true;
            if spec.show_overflow_marker {
                let badge_rect = RectPx {
                    x: b.x + (b.width - MARKER_BADGE_PX).max(0.0),
                    y: b.y + (b.height - MARKER_BADGE_PX).max(0.0),
                    width: MARKER_BADGE_PX,
                    height: MARKER_BADGE_PX,
                };
                let warning = OverflowWarningMarker {
                    frame_id: frame.frame_id,
                    page_index: frame.page_index,
                    kind: OverflowMarkerKind::OversetText,
                    marker_rect: badge_rect,
                    hidden_block_count: overset_blocks.len(),
                    hidden_line_count: total_lines_overset,
                    message: format!(
                        "Overset text in frame {}: {} line(s) across {} block(s) hidden",
                        frame.frame_id.raw(),
                        total_lines_overset,
                        overset_blocks.len()
                    ),
                };
                frame.markers.push(warning.clone());
                overflow_warnings.push(warning);
            }
        }
    }

    FrameThreadResult {
        thread_order,
        cycle_detected,
        frames: composed_frames,
        overset_blocks,
        overflow_warnings,
        total_lines_placed,
        total_lines_overset,
    }
}

#[allow(clippy::too_many_arguments)]
fn materialize_placed_block(
    blk: &ThreadedBlock,
    source_index: usize,
    start_l: usize,
    end_l: usize,
    content_rect: RectPx,
    rel_y: f64,
    is_continuation: bool,
    continues_to_next: bool,
) -> PlacedFrameBlock {
    let mut lines = Vec::with_capacity(end_l.saturating_sub(start_l));
    let mut cur_y = content_rect.y + rel_y;
    let start_y = cur_y;

    for (offset, line) in blk.lines[start_l..end_l].iter().enumerate() {
        let lh = sanitize_nonneg(line.height_px);
        let lw = if line.width_px.is_finite() && line.width_px > 0.0 {
            line.width_px.min(content_rect.width)
        } else {
            content_rect.width
        };
        lines.push(PlacedFrameLine {
            block_id: blk.id,
            line_index: start_l + offset,
            rect: RectPx {
                x: content_rect.x,
                y: cur_y,
                width: lw,
                height: lh,
            },
            text: line.text.clone(),
        });
        cur_y += lh;
    }

    PlacedFrameBlock {
        block_id: blk.id,
        source_index,
        line_range: (start_l, end_l),
        rect: RectPx {
            x: content_rect.x,
            y: start_y,
            width: content_rect.width,
            height: (cur_y - start_y).max(0.0),
        },
        lines,
        is_continuation,
        continues_to_next,
    }
}

fn shift_block_y(block: &mut PlacedFrameBlock, dy: f64) {
    block.rect.y += dy;
    for line in &mut block.lines {
        line.rect.y += dy;
    }
}

fn apply_frame_vertical_align(
    placed_blocks: &mut [PlacedFrameBlock],
    align: FrameVerticalAlign,
    remaining_h: f64,
    is_overset: bool,
) {
    match align {
        FrameVerticalAlign::Top => {}
        FrameVerticalAlign::Middle => {
            let dy = remaining_h * 0.5;
            for b in placed_blocks.iter_mut() {
                shift_block_y(b, dy);
            }
        }
        FrameVerticalAlign::Bottom => {
            for b in placed_blocks.iter_mut() {
                shift_block_y(b, remaining_h);
            }
        }
        FrameVerticalAlign::Justified => {
            if is_overset {
                return;
            }
            if placed_blocks.len() > 1 {
                let gaps = (placed_blocks.len() - 1) as f64;
                let step = remaining_h / gaps;
                for (idx, b) in placed_blocks.iter_mut().enumerate().skip(1) {
                    shift_block_y(b, step * (idx as f64));
                }
            } else if let Some(only) = placed_blocks.first_mut()
                && only.lines.len() > 1
            {
                let gaps = (only.lines.len() - 1) as f64;
                let step = remaining_h / gaps;
                for (idx, line) in only.lines.iter_mut().enumerate().skip(1) {
                    line.rect.y += step * (idx as f64);
                }
                only.rect.height += remaining_h;
            }
        }
    }
}

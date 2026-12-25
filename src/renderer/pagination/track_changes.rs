//! Hidden comments, margin memos, ClickHere placeholders, and Track Changes visual engine (Spec §4.5):
//! - `TrackChangeViewMode` (`Final`, `Original`, `Markup` / `AllMarkup`):
//!   - `Final`: insertions rendered as normal text, deletions suppressed
//!   - `Original`: insertions suppressed, deletions rendered as normal text
//!   - `Markup` (`AllMarkup`): insertions rendered with author-colored underline, deletions with
//!     author-colored strikethrough, plus vertical change bars in the page margin
//! - Margin memo callout balloons with anchor highlights, dashed leader lines, and non-overlapping
//!   vertical card stacking (suppressed in `RenderProfile::Print`)
//! - Screen-vs-Print suppression of `HiddenComment`s and unmodified `ClickHere` placeholders

use crate::model::{
    DocInfoExt, FieldControl, HiddenComment, MemoEntry, MemoShape, RichFieldControl, RichFieldKind,
    TrackChange, TrackChangeAuthor, TrackChangeKind, TrackChangeMarker, TrackChangeMarkerKind,
    TrackChangeViewMode,
};
use crate::paint::{
    BlendMode, BorderLineStyle as PaintBorderLineStyle, ControlMarkKind, GroupMetadata, LayerNode,
    PaintBrush, PaintColor, PaintCommand, SemanticRole, StrikeoutSpec, StrikeoutStyle, StrokeStyle,
    TextDecorations, UnderlinePosition, UnderlineSpec, UnderlineStyle,
};
use crate::renderer::layout::{RenderProfile, is_unmodified_clickhere_guide};
use crate::units::{ColorRef, RectPx};
use serde::{Deserialize, Serialize};

/// Canonical alias for `TrackChangeViewMode::Markup` ("All Markup" mode).
pub const TRACK_CHANGE_ALL_MARKUP: TrackChangeViewMode = TrackChangeViewMode::Markup;

/// Deterministic palette of distinct author markup colors when an author lacks an explicit color.
const AUTHOR_PALETTE: [ColorRef; 6] = [
    ColorRef::rgb(200, 30, 50),  // Crimson
    ColorRef::rgb(24, 96, 198),  // Royal Blue
    ColorRef::rgb(22, 134, 68),  // Forest Green
    ColorRef::rgb(132, 48, 178), // Purple
    ColorRef::rgb(198, 98, 18),  // Burnt Orange
    ColorRef::rgb(16, 136, 148), // Teal
];

/// Resolve deterministic markup color for `author_id` from `authors` or fallback palette.
pub fn resolve_author_color(author_id: u32, authors: &[TrackChangeAuthor]) -> PaintColor {
    if let Some(author) = authors.iter().find(|a| a.id == author_id)
        && let Some(c) = author.color
    {
        return PaintColor::from(c);
    }
    let idx = (author_id as usize) % AUTHOR_PALETTE.len();
    PaintColor::from(AUTHOR_PALETTE[idx])
}

/// Visual revision state of a resolved text segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrackedSegmentKind {
    Normal,
    Inserted {
        tc_id: u32,
        author_id: u32,
        color: PaintColor,
    },
    Deleted {
        tc_id: u32,
        author_id: u32,
        color: PaintColor,
    },
}

/// A contiguous slice of paragraph text resolved against track-change markers and view mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedTextSegment {
    pub text: String,
    pub start_char: usize,
    pub end_char: usize,
    pub kind: TrackedSegmentKind,
}

/// Resolve a paragraph's text and [`TrackChangeMarker`]s under `view_mode`.
///
/// Returns `(visible_segments, has_tracked_changes_on_paragraph, primary_change_bar_color)`.
pub fn resolve_track_change_segments(
    text: &str,
    markers: &[TrackChangeMarker],
    track_changes: &[TrackChange],
    authors: &[TrackChangeAuthor],
    view_mode: TrackChangeViewMode,
) -> (Vec<TrackedTextSegment>, bool, Option<PaintColor>) {
    let chars: Vec<char> = text.chars().collect();
    let total_len = chars.len();

    if markers.is_empty() {
        if total_len == 0 {
            return (Vec::new(), false, None);
        }
        return (
            vec![TrackedTextSegment {
                text: text.to_string(),
                start_char: 0,
                end_char: total_len,
                kind: TrackedSegmentKind::Normal,
            }],
            false,
            None,
        );
    }

    // Build matched `(start, end, tc_id, kind)` spans from begin/end markers.
    let mut sorted = markers.to_vec();
    sorted.sort_by_key(|m| m.pos);

    let mut open_inserts: Vec<(u32, usize)> = Vec::new();
    let mut open_deletes: Vec<(u32, usize)> = Vec::new();
    let mut spans: Vec<(usize, usize, u32, TrackChangeKind)> = Vec::new();

    for m in &sorted {
        let pos = (m.pos as usize).min(total_len);
        match m.kind {
            TrackChangeMarkerKind::InsertBegin => open_inserts.push((m.tc_id, pos)),
            TrackChangeMarkerKind::InsertEnd => {
                if let Some(idx) = open_inserts.iter().rposition(|(id, _)| *id == m.tc_id) {
                    let (tc_id, start) = open_inserts.remove(idx);
                    if pos > start {
                        spans.push((start, pos, tc_id, TrackChangeKind::Insert));
                    }
                }
            }
            TrackChangeMarkerKind::DeleteBegin => open_deletes.push((m.tc_id, pos)),
            TrackChangeMarkerKind::DeleteEnd => {
                if let Some(idx) = open_deletes.iter().rposition(|(id, _)| *id == m.tc_id) {
                    let (tc_id, start) = open_deletes.remove(idx);
                    if pos > start {
                        spans.push((start, pos, tc_id, TrackChangeKind::Delete));
                    }
                }
            }
        }
    }
    // Close any unclosed trailing spans at paragraph end.
    for (tc_id, start) in open_inserts {
        if total_len > start {
            spans.push((start, total_len, tc_id, TrackChangeKind::Insert));
        }
    }
    for (tc_id, start) in open_deletes {
        if total_len > start {
            spans.push((start, total_len, tc_id, TrackChangeKind::Delete));
        }
    }

    if spans.is_empty() {
        return (
            vec![TrackedTextSegment {
                text: text.to_string(),
                start_char: 0,
                end_char: total_len,
                kind: TrackedSegmentKind::Normal,
            }],
            false,
            None,
        );
    }

    // Collect boundary split offsets.
    let mut cuts = vec![0usize, total_len];
    for &(s, e, _, _) in &spans {
        cuts.push(s);
        cuts.push(e);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let lookup_author = |tc_id: u32| -> u32 {
        track_changes
            .iter()
            .find(|tc| tc.id == tc_id)
            .map(|tc| tc.author_id)
            .unwrap_or(tc_id)
    };

    let mut out = Vec::new();
    let mut has_changes = false;
    let mut bar_color: Option<PaintColor> = None;

    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b <= a {
            continue;
        }
        let active_span = spans.iter().rev().find(|&&(s, e, _, _)| a >= s && b <= e);
        let seg_text: String = chars[a..b].iter().collect();

        match active_span {
            None => {
                out.push(TrackedTextSegment {
                    text: seg_text,
                    start_char: a,
                    end_char: b,
                    kind: TrackedSegmentKind::Normal,
                });
            }
            Some(&(_, _, tc_id, TrackChangeKind::Insert)) => {
                has_changes = true;
                let author_id = lookup_author(tc_id);
                let color = resolve_author_color(author_id, authors);
                bar_color.get_or_insert(color);
                match view_mode {
                    TrackChangeViewMode::Final => {
                        out.push(TrackedTextSegment {
                            text: seg_text,
                            start_char: a,
                            end_char: b,
                            kind: TrackedSegmentKind::Normal,
                        });
                    }
                    TrackChangeViewMode::Original => {
                        // Hidden in Original view!
                    }
                    TrackChangeViewMode::Markup => {
                        out.push(TrackedTextSegment {
                            text: seg_text,
                            start_char: a,
                            end_char: b,
                            kind: TrackedSegmentKind::Inserted {
                                tc_id,
                                author_id,
                                color,
                            },
                        });
                    }
                }
            }
            Some(&(_, _, tc_id, TrackChangeKind::Delete)) => {
                has_changes = true;
                let author_id = lookup_author(tc_id);
                let color = resolve_author_color(author_id, authors);
                bar_color.get_or_insert(color);
                match view_mode {
                    TrackChangeViewMode::Final => {
                        // Suppressed in Final view!
                    }
                    TrackChangeViewMode::Original => {
                        out.push(TrackedTextSegment {
                            text: seg_text,
                            start_char: a,
                            end_char: b,
                            kind: TrackedSegmentKind::Normal,
                        });
                    }
                    TrackChangeViewMode::Markup => {
                        out.push(TrackedTextSegment {
                            text: seg_text,
                            start_char: a,
                            end_char: b,
                            kind: TrackedSegmentKind::Deleted {
                                tc_id,
                                author_id,
                                color,
                            },
                        });
                    }
                }
            }
            Some(&(_, _, tc_id, TrackChangeKind::Format)) => {
                has_changes = true;
                let author_id = lookup_author(tc_id);
                let color = resolve_author_color(author_id, authors);
                bar_color.get_or_insert(color);
                out.push(TrackedTextSegment {
                    text: seg_text,
                    start_char: a,
                    end_char: b,
                    kind: TrackedSegmentKind::Normal,
                });
            }
        }
    }

    (out, has_changes, bar_color)
}

/// Emit Paint IR v2 `DrawText` + underline/strikethrough commands for tracked text segments on a line.
#[allow(clippy::too_many_arguments)]
pub fn emit_tracked_line_commands(
    segments: &[TrackedTextSegment],
    start_x: f64,
    baseline_y: f64,
    font_family: &str,
    font_size_px: f64,
    base_color: PaintColor,
    measure_width: impl Fn(&str) -> f64,
) -> Vec<PaintCommand> {
    let mut cmds = Vec::new();
    let mut cur_x = start_x;
    let fs = font_size_px.max(6.0);

    for seg in segments {
        if seg.text.is_empty() {
            continue;
        }
        let w = measure_width(&seg.text).max(1.0);
        let (color, decorations) = match seg.kind {
            TrackedSegmentKind::Normal => (base_color, TextDecorations::default()),
            TrackedSegmentKind::Inserted { color, .. } => {
                // Inserted text: author color + underline
                let dec = TextDecorations {
                    underline: Some(UnderlineSpec {
                        position: UnderlinePosition::Bottom,
                        style: UnderlineStyle::Single,
                        color: Some(color),
                    }),
                    ..TextDecorations::default()
                };
                cmds.push(PaintCommand::StrokeLine {
                    x1: cur_x,
                    y1: baseline_y + 1.5,
                    x2: cur_x + w,
                    y2: baseline_y + 1.5,
                    stroke: StrokeStyle::solid(1.0),
                    color,
                    border_style: PaintBorderLineStyle::Solid,
                });
                (color, dec)
            }
            TrackedSegmentKind::Deleted { color, .. } => {
                // Deleted text: author color + strikethrough
                let dec = TextDecorations {
                    strikeout: Some(StrikeoutSpec {
                        style: StrikeoutStyle::Single,
                        color: Some(color),
                    }),
                    ..TextDecorations::default()
                };
                let strike_y = baseline_y - fs * 0.34;
                cmds.push(PaintCommand::StrokeLine {
                    x1: cur_x,
                    y1: strike_y,
                    x2: cur_x + w,
                    y2: strike_y,
                    stroke: StrokeStyle::solid(1.0),
                    color,
                    border_style: PaintBorderLineStyle::Solid,
                });
                (color, dec)
            }
        };

        cmds.push(PaintCommand::DrawText {
            x: cur_x,
            y: baseline_y,
            text: seg.text.clone(),
            font_family: font_family.to_string(),
            font_resource_id: None,
            font_size_px: fs,
            bold: false,
            italic: false,
            color,
            width_px: w,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::new(decorations),
            source_id: None,
            editor_only: false,
        });
        cur_x += w;
    }

    cmds
}

/// Emit a vertical track-change margin bar beside a modified line (`PaintPlane::PageForeground`).
pub fn emit_margin_change_bar(
    margin_x: f64,
    line_top_y: f64,
    line_bottom_y: f64,
    color: PaintColor,
) -> LayerNode {
    let x = margin_x.max(2.0);
    let cmd = PaintCommand::StrokeLine {
        x1: x,
        y1: line_top_y,
        x2: x,
        y2: line_bottom_y.max(line_top_y + 4.0),
        stroke: StrokeStyle::solid(2.0),
        color,
        border_style: PaintBorderLineStyle::Solid,
    };
    LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::TrackChange),
            id: None,
            label: Some("track-change-bar".to_string()),
            z_order: 2,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(vec![cmd])],
    }
}

/// Input anchor and payload for placing a margin memo callout balloon.
#[derive(Debug, Clone)]
pub struct MemoCalloutInput<'a> {
    pub memo: &'a MemoEntry,
    pub anchor_rect: RectPx,
}

/// Positioned right-margin memo callout card geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoCalloutCard {
    pub number: u32,
    pub author: String,
    pub card_rect: RectPx,
    pub anchor_x: f64,
    pub anchor_y: f64,
}

/// Lay out and emit margin memo callout balloons with anchor highlights and dashed leader lines.
///
/// Under `RenderProfile::Print` (when `print_markup == false`), memos are suppressed completely.
pub fn layout_and_emit_memo_balloons(
    inputs: &[MemoCalloutInput<'_>],
    page_width_px: f64,
    content_right_x: f64,
    content_top_y: f64,
    doc_info_ext: Option<&DocInfoExt>,
    profile: RenderProfile,
    print_markup: bool,
) -> (Vec<MemoCalloutCard>, Option<LayerNode>) {
    if inputs.is_empty() || (profile == RenderProfile::Print && !print_markup) {
        return (Vec::new(), None);
    }

    let mut cards = Vec::with_capacity(inputs.len());
    let mut cmds = Vec::new();
    let mut next_min_y = content_top_y;

    let card_x = (content_right_x + 8.0).min((page_width_px - 60.0).max(content_right_x));
    let max_card_w = (page_width_px - card_x - 6.0).max(48.0);

    for item in inputs {
        let shape = doc_info_ext
            .and_then(|ext| {
                ext.memo_shapes
                    .iter()
                    .find(|ms| ms.id == item.memo.memo_shape_id)
                    .or_else(|| ext.memo_shapes.first())
            })
            .cloned()
            .unwrap_or_default();

        let card_w = shape.width.to_px().clamp(48.0, max_card_w);
        let fill_color = PaintColor::from(shape.fill_color);
        let border_color = PaintColor::from(shape.line_color);
        let border_w = shape.line_width.to_px().clamp(0.75, 2.5);

        let body_lines: Vec<String> = item
            .memo
            .paragraphs
            .iter()
            .map(|p| p.plain_text())
            .filter(|s| !s.is_empty())
            .collect();
        let header_line = if item.memo.timestamp.is_empty() {
            format!("[M{}] {}", item.memo.number, item.memo.author)
        } else {
            format!(
                "[M{}] {} ({})",
                item.memo.number, item.memo.author, item.memo.timestamp
            )
        };
        let card_h = 20.0 + (body_lines.len().max(1) as f64) * 14.0 + 8.0;
        let card_y = item.anchor_rect.y.max(next_min_y);
        next_min_y = card_y + card_h + 6.0;

        let card_rect = RectPx {
            x: card_x,
            y: card_y,
            width: card_w,
            height: card_h,
        };

        // 1. Anchor range highlight tint
        let hl_color = fill_color.with_alpha(110);
        cmds.push(PaintCommand::FillRect {
            rect: item.anchor_rect,
            brush: PaintBrush::Solid(hl_color),
        });

        // 2. Dashed connector leader line from anchor right edge to balloon left edge
        let anchor_x = item.anchor_rect.x + item.anchor_rect.width;
        let anchor_y = item.anchor_rect.y + item.anchor_rect.height * 0.5;
        let target_y = card_y + 10.0;
        cmds.push(PaintCommand::StrokeLine {
            x1: anchor_x,
            y1: anchor_y,
            x2: card_x,
            y2: target_y,
            stroke: StrokeStyle::dashed(0.9, vec![3.0, 2.0]),
            color: border_color,
            border_style: PaintBorderLineStyle::Dash,
        });

        // 3. Callout card background & border
        cmds.push(PaintCommand::FillRect {
            rect: card_rect,
            brush: PaintBrush::Solid(fill_color),
        });
        cmds.push(PaintCommand::StrokeRect {
            rect: card_rect,
            stroke: StrokeStyle::solid(border_w),
            color: border_color,
        });

        // 4. Author + timestamp header & body text lines
        let inner_w = (card_w - 8.0).max(16.0);
        cmds.push(PaintCommand::DrawText {
            x: card_x + 4.0,
            y: card_y + 13.0,
            text: header_line,
            font_family: "'Noto Sans KR', sans-serif".to_string(),
            font_resource_id: None,
            font_size_px: 8.5,
            bold: true,
            italic: false,
            color: PaintColor::rgb(71, 85, 105),
            width_px: inner_w,
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::default(),
            source_id: None,
            editor_only: !print_markup,
        });

        let mut ty = card_y + 27.0;
        for line in &body_lines {
            cmds.push(PaintCommand::DrawText {
                x: card_x + 4.0,
                y: ty,
                text: line.clone(),
                font_family: "'Noto Sans KR', sans-serif".to_string(),
                font_resource_id: None,
                font_size_px: 9.0,
                bold: false,
                italic: false,
                color: PaintColor::rgb(30, 41, 59),
                width_px: inner_w,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::default(),
                source_id: None,
                editor_only: !print_markup,
            });
            ty += 14.0;
        }

        cards.push(MemoCalloutCard {
            number: item.memo.number,
            author: item.memo.author.clone(),
            card_rect,
            anchor_x,
            anchor_y,
        });
    }

    let node = LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: Some(SemanticRole::TrackChange),
            id: Some("memo-balloons".to_string()),
            label: Some("memo-balloons".to_string()),
            z_order: 8,
            editor_only: !print_markup,
        }),
        children: vec![LayerNode::leaf(cmds)],
    };

    (cards, Some(node))
}

/// Emit a Screen-only hidden comment indicator (`숨은 설명`), completely suppressed in `Print` mode.
pub fn emit_hidden_comment_indicator(
    comment: &HiddenComment,
    x: f64,
    y: f64,
    profile: RenderProfile,
) -> Option<LayerNode> {
    if profile == RenderProfile::Print {
        return None;
    }
    let summary: String = comment
        .paragraphs
        .iter()
        .map(|p| p.plain_text())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let badge_rect = RectPx {
        x,
        y,
        width: 10.0,
        height: 10.0,
    };
    let cmds = vec![PaintCommand::TextControlMark {
        rect: badge_rect,
        kind: ControlMarkKind::Field,
        color: PaintColor::rgb(124, 58, 237),
    }];
    Some(LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: None,
            id: None,
            label: Some(if summary.is_empty() {
                "hidden-comment".to_string()
            } else {
                format!("hidden-comment:{summary}")
            }),
            z_order: 6,
            editor_only: true,
        }),
        children: vec![LayerNode::leaf(cmds)],
    })
}

/// Returns `true` if a legacy [`FieldControl`] is an unmodified ClickHere placeholder that must be
/// suppressed under `profile`.
pub fn should_suppress_clickhere_field(field: &FieldControl, profile: RenderProfile) -> bool {
    profile == RenderProfile::Print && is_unmodified_clickhere_guide(field)
}

/// Returns `true` if a lossless [`RichFieldControl`] is an unmodified ClickHere placeholder that
/// must be suppressed under `profile`.
pub fn should_suppress_rich_clickhere(field: &RichFieldControl, profile: RenderProfile) -> bool {
    if profile != RenderProfile::Print || field.kind != RichFieldKind::ClickHere {
        return false;
    }
    if !field.dirty {
        return true;
    }
    is_unmodified_clickhere_guide(&field.to_legacy())
}

/// Lookup memo shape helper (exported for tests & layout integration).
pub fn resolve_memo_shape(memo_shape_id: u16, doc_info_ext: Option<&DocInfoExt>) -> MemoShape {
    doc_info_ext
        .and_then(|ext| {
            ext.memo_shapes
                .iter()
                .find(|ms| ms.id == memo_shape_id)
                .or_else(|| ext.memo_shapes.first())
        })
        .cloned()
        .unwrap_or_default()
}

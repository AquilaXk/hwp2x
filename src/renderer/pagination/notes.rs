//! Footnotes & Endnotes pagination engine (`FootnoteShape` / `EndnoteShape`):
//! - Dynamic footnote area budget convergence (fixed-point iteration pushing referencing lines +
//!   footnotes together to the next page so footnotes never collide with body text)
//! - Continuation splitting of long footnotes across pages with full-width continuation separator
//! - `EachColumn` / `MergedColumn` / `RightMostColumn` footnote placement modes
//! - `EndOfSection` / `EndOfDocument` endnote collection & multi-page flush
//! - Configurable separator length (`1/3`, `5cm`, `2cm`, `full`, custom) / style / thickness / color
//! - All 19 `NumberFormat` marker styles (prefix/suffix, superscript) & `Continue`/`RestartSection`/`RestartPage`

use crate::model::{
    BorderLineStyle, EndnotePlacement, EndnoteShape, FootnotePlacement, FootnoteShape,
    NoteNumberingRule, RichBorderEdge, SeparatorLength,
};
use crate::paint::{GroupMetadata, LayerNode, PaintColor, PaintCommand, SemanticRole, Transform2D};
use crate::renderer::pagination::columns::ColumnGeometry;
use crate::renderer::table_layout::borders::emit_border_edge_commands;
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const NOTE_EPS: f64 = 1e-4;

/// Stateful footnote and endnote numbering counters honoring `NoteNumberingRule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCounterState {
    footnote_next: u32,
    endnote_next: u32,
    footnote_started: bool,
    endnote_started: bool,
}

impl Default for NoteCounterState {
    fn default() -> Self {
        Self {
            footnote_next: 1,
            endnote_next: 1,
            footnote_started: false,
            endnote_started: false,
        }
    }
}

impl NoteCounterState {
    pub fn new(footnote_start: u16, endnote_start: u16) -> Self {
        Self {
            footnote_next: u32::from(footnote_start.max(1)),
            endnote_next: u32::from(endnote_start.max(1)),
            footnote_started: false,
            endnote_started: false,
        }
    }

    /// Notify counter state of a new section boundary.
    pub fn on_new_section(&mut self, fn_shape: &FootnoteShape, en_shape: &EndnoteShape) {
        if !self.footnote_started
            || matches!(
                fn_shape.numbering,
                NoteNumberingRule::RestartSection | NoteNumberingRule::RestartPage
            )
        {
            self.footnote_next = u32::from(fn_shape.start_number.max(1));
        }
        if !self.endnote_started
            || matches!(
                en_shape.numbering,
                NoteNumberingRule::RestartSection | NoteNumberingRule::RestartPage
            )
        {
            self.endnote_next = u32::from(en_shape.start_number.max(1));
        }
    }

    /// Notify counter state of a new page boundary (resets footnotes under `RestartPage`).
    pub fn on_new_page(&mut self, fn_shape: &FootnoteShape) {
        if fn_shape.numbering == NoteNumberingRule::RestartPage {
            self.footnote_next = u32::from(fn_shape.start_number.max(1));
        }
    }

    /// Override the next footnote number (e.g. from `NewNum { kind: Footnote }`).
    pub fn reset_footnote(&mut self, n: u16) {
        self.footnote_next = u32::from(n.max(1));
        self.footnote_started = true;
    }

    /// Override the next endnote number (e.g. from `NewNum { kind: Endnote }`).
    pub fn reset_endnote(&mut self, n: u16) {
        self.endnote_next = u32::from(n.max(1));
        self.endnote_started = true;
    }

    /// Allocate the next footnote number and formatted callout marker string.
    pub fn next_footnote(&mut self, fn_shape: &FootnoteShape) -> (u32, String) {
        if !self.footnote_started {
            self.footnote_next = u32::from(fn_shape.start_number.max(1));
            self.footnote_started = true;
        }
        let n = self.footnote_next;
        self.footnote_next = self.footnote_next.saturating_add(1);
        (n, fn_shape.format_marker(n))
    }

    /// Allocate the next endnote number and formatted callout marker string.
    pub fn next_endnote(&mut self, en_shape: &EndnoteShape) -> (u32, String) {
        if !self.endnote_started {
            self.endnote_next = u32::from(en_shape.start_number.max(1));
            self.endnote_started = true;
        }
        let n = self.endnote_next;
        self.endnote_next = self.endnote_next.saturating_add(1);
        (n, en_shape.format_marker(n))
    }
}

/// One visual line of a laid-out footnote or endnote (local `y = 0` relative to line top).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredNoteLine {
    pub height_px: f64,
    pub text: String,
    pub commands: Vec<PaintCommand>,
}

impl MeasuredNoteLine {
    /// Construct a simple text line for a note with local baseline positioning.
    pub fn simple_text(
        text: impl Into<String>,
        font_family: impl Into<String>,
        font_size_px: f64,
        color: PaintColor,
        width_px: f64,
        line_height_px: f64,
    ) -> Self {
        let text = text.into();
        let fs = font_size_px.max(6.0);
        let lh = line_height_px.max(fs * 1.2);
        let baseline = fs * 0.85;
        let cmd = PaintCommand::DrawText {
            x: 0.0,
            y: baseline,
            text: text.clone(),
            font_family: font_family.into(),
            font_resource_id: None,
            font_size_px: fs,
            bold: false,
            italic: false,
            color,
            width_px: width_px.max(0.0),
            ratio_percent: 100,
            spacing_percent: 0,
            decorations: Box::default(),
            source_id: None,
            editor_only: false,
        };
        Self {
            height_px: lh,
            text,
            commands: vec![cmd],
        }
    }
}

/// Complete measured footnote or endnote ready for convergence & pagination.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasuredNote {
    pub number: u32,
    pub marker: String,
    pub is_endnote: bool,
    pub source_col: usize,
    pub lines: Vec<MeasuredNoteLine>,
}

impl MeasuredNote {
    pub fn total_height_px(&self) -> f64 {
        self.lines.iter().map(|l| l.height_px.max(0.0)).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

/// Remainder of a long footnote split across pages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuationNote {
    pub number: u32,
    pub marker: String,
    pub source_col: usize,
    pub remaining_lines: Vec<MeasuredNoteLine>,
}

impl ContinuationNote {
    pub fn total_height_px(&self) -> f64 {
        self.remaining_lines
            .iter()
            .map(|l| l.height_px.max(0.0))
            .sum()
    }
}

/// Candidate body line on a page along with any footnotes referenced on that line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BodyLineNoteRef {
    pub line_index: usize,
    pub height_px: f64,
    pub footnotes: Vec<MeasuredNote>,
}

/// Converged allocation of body lines and footnotes for a single page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FootnotePageConvergence {
    /// Number of leading body lines admitted onto this page.
    pub admitted_body_lines: usize,
    /// Total height consumed by admitted body lines.
    pub body_used_height_px: f64,
    /// Effective body bottom budget (`content_height_px - footnote_area_height_px`).
    pub effective_body_budget_px: f64,
    /// Total height reserved for the footnote area (separator + margins + note lines + spacing).
    pub footnote_area_height_px: f64,
    /// `true` if the first footnote on this page is a continuation split from the previous page.
    pub starts_with_continuation: bool,
    /// Footnote slices (full or split head) placed on this page.
    pub placed_notes: Vec<MeasuredNote>,
    /// Optional trailing continuation slice pushed to the next page when a single footnote overflows.
    pub carryover_to_next_page: Option<ContinuationNote>,
    /// Number of fixed-point iterations executed to reach convergence.
    pub iterations: usize,
}

/// Compute separator vertical overhead (`margin_top + line_width + margin_bottom`) in pixels.
pub fn footnote_separator_overhead_px(shape: &FootnoteShape) -> f64 {
    let top = shape.separator_margin_top.to_px().max(0.0);
    let bot = shape.separator_margin_bottom.to_px().max(0.0);
    let lw = if shape.separator_line.style == BorderLineStyle::None {
        0.0
    } else {
        shape.separator_line.width.to_px().clamp(0.5, 4.0)
    };
    top + lw + bot
}

/// Compute total vertical height of a list of notes including separator overhead and `note_spacing`.
pub fn compute_notes_area_height(notes: &[MeasuredNote], shape: &FootnoteShape) -> f64 {
    if notes.is_empty() {
        return 0.0;
    }
    let sep = footnote_separator_overhead_px(shape);
    let spacing = shape.note_spacing.to_px().max(0.0);
    let lines_h: f64 = notes.iter().map(MeasuredNote::total_height_px).sum();
    let gaps = notes.len().saturating_sub(1) as f64 * spacing;
    sep + lines_h + gaps
}

/// Dynamic footnote budget convergence (Spec §4.2):
///
/// Iteratively solves the coupled constraint between body lines and their bottom footnote area:
/// 1. Starts with any `carryover` continuation footnote from the previous page.
/// 2. Greedily admits body lines while `body_h + fn_area_h <= content_height_px`.
/// 3. Whenever adding a line's footnote references pushes that line across `content_height_px - fn_area_h`:
///    - If at least one body line is already on the page, pushes the referencing line AND its footnotes
///      together onto the next page (preventing orphaned references).
///    - If this is line 0 on an empty page (anti-oscillation rule!), keeps line 0 on the page and
///      splits the overflowing footnote cleanly between visual lines into `(head_on_page, carryover_tail)`.
pub fn converge_page_footnotes(
    body_lines: &[BodyLineNoteRef],
    content_height_px: f64,
    shape: &FootnoteShape,
    carryover: Option<ContinuationNote>,
) -> FootnotePageConvergence {
    let page_h = content_height_px.max(24.0);
    let sep_overhead = footnote_separator_overhead_px(shape);
    let note_spacing = shape.note_spacing.to_px().max(0.0);

    let mut placed_notes: Vec<MeasuredNote> = Vec::new();
    let mut next_carryover: Option<ContinuationNote> = None;
    let mut starts_with_continuation = false;

    // 1. Admit any carryover continuation footnote from the previous page first.
    if let Some(cont) = carryover
        && !cont.remaining_lines.is_empty()
    {
        starts_with_continuation = true;
        let max_fn_h = (page_h - sep_overhead).max(12.0);
        let mut head_lines = Vec::new();
        let mut tail_lines = Vec::new();
        let mut acc_h = 0.0f64;

        for (i, line) in cont.remaining_lines.into_iter().enumerate() {
            let lh = line.height_px.max(1.0);
            if (i == 0 || acc_h + lh <= max_fn_h + NOTE_EPS) && tail_lines.is_empty() {
                acc_h += lh;
                head_lines.push(line);
            } else {
                tail_lines.push(line);
            }
        }

        placed_notes.push(MeasuredNote {
            number: cont.number,
            marker: cont.marker.clone(),
            is_endnote: false,
            source_col: cont.source_col,
            lines: head_lines,
        });

        if !tail_lines.is_empty() {
            // The continuation footnote itself fills the entire page -> no new body lines fit.
            let fn_h = compute_notes_area_height(&placed_notes, shape).min(page_h);
            return FootnotePageConvergence {
                admitted_body_lines: 0,
                body_used_height_px: 0.0,
                effective_body_budget_px: (page_h - fn_h).max(0.0),
                footnote_area_height_px: fn_h,
                starts_with_continuation: true,
                placed_notes,
                carryover_to_next_page: Some(ContinuationNote {
                    number: cont.number,
                    marker: cont.marker,
                    source_col: cont.source_col,
                    remaining_lines: tail_lines,
                }),
                iterations: 1,
            };
        }
    }

    // 2. Monotonic fixed-point convergence over body lines & their referenced footnotes.
    // Because both cumulative body height and cumulative footnote area height are monotonically
    // non-decreasing with prefix length `k`, evaluating prefixes incrementally finds the exact
    // maximal prefix `k` whose combined `body_h(k) + fn_area_h(k) <= page_h`, guaranteeing that
    // rejecting a referencing line + its footnotes never over-rejects earlier lines!
    let base_notes = placed_notes;
    let mut admitted_count = 0usize;
    let mut admitted_body_h = 0.0f64;
    let mut admitted_notes = base_notes.clone();
    let mut iterations = 0usize;

    for bl in body_lines {
        iterations += 1;
        let cand_body_h = admitted_body_h + bl.height_px.max(0.0);
        let mut cand_notes = admitted_notes.clone();
        for note in &bl.footnotes {
            if !note.is_endnote {
                cand_notes.push(note.clone());
            }
        }
        let cand_fn_h = compute_notes_area_height(&cand_notes, shape);
        if cand_body_h + cand_fn_h <= page_h + NOTE_EPS {
            admitted_count += 1;
            admitted_body_h = cand_body_h;
            admitted_notes = cand_notes;
        } else {
            break;
        }
    }

    // 3. Anti-oscillation rule: if even line 0 + its footnote(s) exceed `page_h`, keep line 0 on
    // this page and split its overflowing footnote cleanly between visual lines across pages.
    if admitted_count == 0 && !body_lines.is_empty() {
        let line0 = &body_lines[0];
        let line0_h = line0.height_px.max(0.0);
        let mut fn_budget = (page_h - line0_h).max(sep_overhead + 12.0);
        let mut final_notes = base_notes;
        let mut used_fn_h = compute_notes_area_height(&final_notes, shape);

        for note in &line0.footnotes {
            if note.is_endnote {
                continue;
            }
            let overhead = if final_notes.is_empty() {
                sep_overhead
            } else {
                note_spacing
            };
            let avail_for_note = (fn_budget - used_fn_h - overhead).max(0.0);
            let note_h = note.total_height_px();

            if note_h <= avail_for_note + NOTE_EPS && next_carryover.is_none() {
                used_fn_h += overhead + note_h;
                final_notes.push(note.clone());
            } else if next_carryover.is_none() {
                // Split this footnote between visual lines (always keeping >= 1 line on anchor page).
                let mut head = Vec::new();
                let mut tail = Vec::new();
                let mut acc = 0.0f64;
                for (li, nl) in note.lines.iter().enumerate() {
                    let nlh = nl.height_px.max(1.0);
                    if (li == 0 || acc + nlh <= avail_for_note + NOTE_EPS) && tail.is_empty() {
                        acc += nlh;
                        head.push(nl.clone());
                    } else {
                        tail.push(nl.clone());
                    }
                }
                if !head.is_empty() {
                    used_fn_h += overhead + acc;
                    final_notes.push(MeasuredNote {
                        number: note.number,
                        marker: note.marker.clone(),
                        is_endnote: false,
                        source_col: note.source_col,
                        lines: head,
                    });
                }
                if !tail.is_empty() {
                    next_carryover = Some(ContinuationNote {
                        number: note.number,
                        marker: note.marker.clone(),
                        source_col: note.source_col,
                        remaining_lines: tail,
                    });
                }
                fn_budget = used_fn_h;
            } else if let Some(ref mut co) = next_carryover {
                // Additional footnotes on the same line append to carryover queue lines.
                co.remaining_lines.extend(note.lines.clone());
            }
        }

        let actual_fn_h = compute_notes_area_height(&final_notes, shape);
        return FootnotePageConvergence {
            admitted_body_lines: 1,
            body_used_height_px: line0_h,
            effective_body_budget_px: (page_h - actual_fn_h).max(0.0),
            footnote_area_height_px: actual_fn_h,
            starts_with_continuation,
            placed_notes: final_notes,
            carryover_to_next_page: next_carryover,
            iterations: iterations.max(1),
        };
    }

    let fn_h = compute_notes_area_height(&admitted_notes, shape);
    FootnotePageConvergence {
        admitted_body_lines: admitted_count,
        body_used_height_px: admitted_body_h,
        effective_body_budget_px: (page_h - fn_h).max(0.0),
        footnote_area_height_px: fn_h,
        starts_with_continuation,
        placed_notes: admitted_notes,
        carryover_to_next_page: next_carryover,
        iterations: iterations.max(1),
    }
}

/// Emit a footnote or endnote separator line using all 18 Hancom `BorderLineStyle`s.
pub fn emit_note_separator(
    x0: f64,
    y: f64,
    area_width_px: f64,
    sep_length: SeparatorLength,
    sep_line: RichBorderEdge,
    is_continuation: bool,
) -> Vec<PaintCommand> {
    if sep_line.style == BorderLineStyle::None || area_width_px <= 1.0 {
        return Vec::new();
    }
    let eff_len = if is_continuation {
        // Continuation footnotes use a full-width continuation rule to distinguish from fresh notes.
        area_width_px
    } else {
        sep_length
            .resolve_width(HwpUnit::from_px(area_width_px))
            .to_px()
            .clamp(12.0, area_width_px)
    };
    let mut edge = sep_line;
    if edge.width.raw() <= 0 {
        edge.width = HwpUnit::from_mm(0.12);
    }
    let mut cmds = Vec::new();
    emit_border_edge_commands(x0, y, x0 + eff_len, y, edge, false, 0.0, &mut cmds);
    cmds
}

/// Emit Paint IR v2 `LayerNode`s for a page's footnotes honoring `FootnotePlacement`
/// (`EachColumn`, `MergedColumn`, `RightMostColumn`), separator rules, and continuation state.
pub fn emit_page_footnotes(
    notes: &[MeasuredNote],
    shape: &FootnoteShape,
    geom: &ColumnGeometry,
    content_bottom_y: f64,
    is_continuation: bool,
) -> Vec<LayerNode> {
    if notes.is_empty() {
        return Vec::new();
    }

    let mut groups: BTreeMap<usize, (f64, f64, Vec<&MeasuredNote>)> = BTreeMap::new();
    match shape.placement {
        FootnotePlacement::EachColumn => {
            for note in notes {
                let col_idx = note.source_col.min(geom.count().saturating_sub(1));
                let span = geom.col(col_idx);
                groups
                    .entry(col_idx)
                    .or_insert_with(|| (span.x_px, span.width_px, Vec::new()))
                    .2
                    .push(note);
            }
        }
        FootnotePlacement::MergedColumn => {
            let entry = groups
                .entry(0)
                .or_insert_with(|| (geom.content_x0, geom.content_width, Vec::new()));
            for note in notes {
                entry.2.push(note);
            }
        }
        FootnotePlacement::RightMostColumn => {
            let rm = geom.rightmost_column();
            let entry = groups
                .entry(rm.col_index)
                .or_insert_with(|| (rm.x_px, rm.width_px, Vec::new()));
            for note in notes {
                entry.2.push(note);
            }
        }
    }

    let sep_top = shape.separator_margin_top.to_px().max(0.0);
    let sep_bot = shape.separator_margin_bottom.to_px().max(0.0);
    let sep_lw = if shape.separator_line.style == BorderLineStyle::None {
        0.0
    } else {
        shape.separator_line.width.to_px().clamp(0.5, 4.0)
    };
    let spacing = shape.note_spacing.to_px().max(0.0);

    let mut nodes = Vec::new();
    for (bucket_idx, (x0, width_px, bucket_notes)) in groups {
        let lines_h: f64 = bucket_notes.iter().map(|n| n.total_height_px()).sum();
        let gaps_h = bucket_notes.len().saturating_sub(1) as f64 * spacing;
        let total_h = sep_top + sep_lw + sep_bot + lines_h + gaps_h;
        let top_y = (content_bottom_y - total_h).max(0.0);

        let mut children = Vec::new();
        let sep_y = top_y + sep_top + sep_lw * 0.5;
        let sep_cmds = emit_note_separator(
            x0,
            sep_y,
            width_px,
            shape.separator_length,
            shape.separator_line,
            is_continuation && bucket_idx == 0,
        );
        if !sep_cmds.is_empty() {
            children.push(LayerNode::leaf(sep_cmds));
        }

        let mut cur_y = top_y + sep_top + sep_lw + sep_bot;
        for (ni, note) in bucket_notes.iter().enumerate() {
            if ni > 0 {
                cur_y += spacing;
            }
            for line in &note.lines {
                if !line.commands.is_empty() {
                    children.push(LayerNode::Transform {
                        matrix: Transform2D::translate(x0, cur_y),
                        child: Box::new(LayerNode::leaf(line.commands.clone())),
                    });
                }
                cur_y += line.height_px.max(0.0);
            }
        }

        nodes.push(LayerNode::Group {
            transform: None,
            clip: None,
            opacity: 1.0,
            blend_mode: crate::paint::BlendMode::Normal,
            isolation: false,
            metadata: Some(GroupMetadata {
                role: Some(SemanticRole::Footnote),
                id: Some(format!("footnotes-col-{bucket_idx}")),
                label: Some(if is_continuation {
                    "footnote-continuation".to_string()
                } else {
                    "footnotes".to_string()
                }),
                z_order: 0,
                editor_only: false,
            }),
            children,
        });
    }

    nodes
}

/// Collector for `Endnote` items supporting `EndOfSection` and `EndOfDocument` flush policies.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EndnoteCollector {
    pending: Vec<MeasuredNote>,
}

impl EndnoteCollector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, note: MeasuredNote) {
        self.pending.push(note);
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn should_flush_at_section_end(&self, shape: &EndnoteShape) -> bool {
        !self.pending.is_empty() && shape.placement == EndnotePlacement::EndOfSection
    }

    pub fn drain_all(&mut self) -> Vec<MeasuredNote> {
        std::mem::take(&mut self.pending)
    }
}

/// Paginated endnote slice for a single page (or trailing area on the current page).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndnotePageBlock {
    pub is_continuation: bool,
    pub used_height_px: f64,
    pub node: LayerNode,
}

/// Lay out collected endnotes starting at `(x0, start_y)` on the current page, spilling onto
/// additional pages of `(content_top_y, content_bottom_y)` as needed.
pub fn emit_endnotes_paginated(
    notes: &[MeasuredNote],
    shape: &EndnoteShape,
    x0: f64,
    width_px: f64,
    first_page_start_y: f64,
    content_top_y: f64,
    content_bottom_y: f64,
) -> Vec<EndnotePageBlock> {
    if notes.is_empty() {
        return Vec::new();
    }

    let sep_top = shape.separator_margin_top.to_px().max(0.0);
    let sep_bot = shape.separator_margin_bottom.to_px().max(0.0);
    let sep_lw = if shape.separator_line.style == BorderLineStyle::None {
        0.0
    } else {
        shape.separator_line.width.to_px().clamp(0.5, 4.0)
    };
    let spacing = shape.note_spacing.to_px().max(0.0);

    // Flatten into `(note_idx, is_first_line_of_note, line)` so long endnotes also split cleanly.
    let mut flat: Vec<(usize, bool, &MeasuredNoteLine)> = Vec::new();
    for (ni, note) in notes.iter().enumerate() {
        for (li, line) in note.lines.iter().enumerate() {
            flat.push((ni, li == 0 && ni > 0, line));
        }
    }

    let mut blocks = Vec::new();
    let mut cursor = 0usize;
    let mut page_start_y = first_page_start_y;
    let mut is_cont = false;

    while cursor < flat.len() {
        let sep_y = page_start_y + sep_top + sep_lw * 0.5;
        let mut cur_y = page_start_y + sep_top + sep_lw + sep_bot;

        // If separator + first line won't fit on a partially used first page, jump to fresh page.
        let first_lh = flat[cursor].2.height_px.max(1.0);
        if !is_cont
            && page_start_y > content_top_y + NOTE_EPS
            && cur_y + first_lh > content_bottom_y + NOTE_EPS
        {
            page_start_y = content_top_y;
            is_cont = true;
            continue;
        }

        let mut children = Vec::new();
        let sep_cmds = emit_note_separator(
            x0,
            sep_y,
            width_px,
            shape.separator_length,
            shape.separator_line,
            is_cont,
        );
        if !sep_cmds.is_empty() {
            children.push(LayerNode::leaf(sep_cmds));
        }

        let mut placed_any = false;
        while cursor < flat.len() {
            let (_ni, add_gap, line) = flat[cursor];
            let gap = if placed_any && add_gap { spacing } else { 0.0 };
            let lh = line.height_px.max(1.0);
            if placed_any && cur_y + gap + lh > content_bottom_y + NOTE_EPS {
                break;
            }
            cur_y += gap;
            if !line.commands.is_empty() {
                children.push(LayerNode::Transform {
                    matrix: Transform2D::translate(x0, cur_y),
                    child: Box::new(LayerNode::leaf(line.commands.clone())),
                });
            }
            cur_y += lh;
            cursor += 1;
            placed_any = true;
        }

        blocks.push(EndnotePageBlock {
            is_continuation: is_cont,
            used_height_px: (cur_y - page_start_y).max(0.0),
            node: LayerNode::Group {
                transform: None,
                clip: None,
                opacity: 1.0,
                blend_mode: crate::paint::BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Footnote),
                    id: Some(format!("endnotes-{}", blocks.len())),
                    label: Some("endnotes".to_string()),
                    z_order: 0,
                    editor_only: false,
                }),
                children,
            },
        });

        page_start_y = content_top_y;
        is_cont = true;
    }

    blocks
}

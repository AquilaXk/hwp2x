//! Full Hancom `char_grid` / `line_grid` Snap-to-Grid Layout Solver & Exact 4-Mode
//! Line-Height / Baseline Reconciliation Engine.
//!
//! Integrates with [`crate::renderer::layout_v2::compat`] to provide:
//! - Document-grid geometry (`DocumentGridSpec`) from [`SectionDef`] or explicit `chars_per_line`
//!   / `lines_per_page` manuscript (`원고지`) counts.
//! - Horizontal `char_grid` cluster placement solver supporting both standard Hancom
//!   `HalfWidthLatin` (East Asian locked to column cells, Latin runs packed naturally and
//!   realigned at East Asian boundaries) and `MonospaceManuscript` (`원고지` 1-char-per-cell).
//! - Vertical `line_grid` page-rhythm solver that snaps line advances AND re-aligns line tops
//!   to grid boundaries after variable-height floats/tables, honoring container exemptions
//!   (`TableCell`, `HeaderFooter`, `TextBox`).
//! - Exact 4-mode `LineSpacingKind` (`Percent`, `Fixed`, `BetweenLines`, `AtLeast`) × 4-mode
//!   `ParaVerticalAlign` (`Baseline`, `Top`, `Center`, `Bottom`) mixed-run baseline reconciliation
//!   and HWP 5.0 `PARA_LINE_SEG` reconciliation.

use crate::model::{LineSeg, LineSpacingKind, ParaVerticalAlign, SectionDef};
use crate::renderer::layout_v2::compat::{
    CompatFlags, ComputedLineBox, GridContainerScope, LineMetricsInput, compute_line_metrics,
};
use serde::{Deserialize, Serialize};

const GRID_EPSILON_PX: f64 = 1e-6;

/// Horizontal character-grid snapping policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum CharGridMode {
    /// Standard Hancom document grid: East Asian fullwidth clusters lock to integer `char_pitch`
    /// cells; Latin/numeric runs pack proportionally and snap forward to the next grid column
    /// when transitioning back to East Asian text.
    #[default]
    HalfWidthLatin,
    /// Manuscript paper (`원고지`) mode: every character cluster occupies an integer number
    /// of grid cells and centers optically inside its cell.
    MonospaceManuscript,
}

/// Complete document grid specification for a section or page column.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DocumentGridSpec {
    /// Vertical line-grid pitch in CSS px (`0.0` = disabled).
    pub line_pitch_px: f64,
    /// Horizontal character-grid pitch in CSS px (`0.0` = disabled).
    pub char_pitch_px: f64,
    /// Column horizontal grid origin (px).
    pub grid_origin_x_px: f64,
    /// Column vertical grid origin (px).
    pub grid_origin_y_px: f64,
    pub char_grid_mode: CharGridMode,
}

impl Default for DocumentGridSpec {
    fn default() -> Self {
        Self {
            line_pitch_px: 0.0,
            char_pitch_px: 0.0,
            grid_origin_x_px: 0.0,
            grid_origin_y_px: 0.0,
            char_grid_mode: CharGridMode::HalfWidthLatin,
        }
    }
}

impl DocumentGridSpec {
    /// Construct a [`DocumentGridSpec`] directly from a Hancom [`SectionDef`].
    pub fn from_section_def(sec_def: &SectionDef) -> Self {
        let page = &sec_def.page_def.page;
        Self {
            line_pitch_px: sec_def.line_grid.to_px().max(0.0),
            char_pitch_px: sec_def.char_grid.to_px().max(0.0),
            grid_origin_x_px: (page.margins.left + page.gutter).to_px().max(0.0),
            grid_origin_y_px: page.content_top().to_px().max(0.0),
            char_grid_mode: CharGridMode::HalfWidthLatin,
        }
    }

    /// Construct a grid spec from target `chars_per_line` and `lines_per_page` counts
    /// (e.g. Korean official 38×25 document grid or 20×20 `원고지` manuscript grid).
    pub fn from_counts(
        content_width_px: f64,
        content_height_px: f64,
        chars_per_line: u32,
        lines_per_page: u32,
        mode: CharGridMode,
    ) -> Self {
        let char_pitch_px = if chars_per_line > 0 && content_width_px > 0.0 {
            content_width_px / f64::from(chars_per_line)
        } else {
            0.0
        };
        let line_pitch_px = if lines_per_page > 0 && content_height_px > 0.0 {
            content_height_px / f64::from(lines_per_page)
        } else {
            0.0
        };
        Self {
            line_pitch_px,
            char_pitch_px,
            grid_origin_x_px: 0.0,
            grid_origin_y_px: 0.0,
            char_grid_mode: mode,
        }
    }

    pub fn has_line_grid(&self) -> bool {
        self.line_pitch_px.is_finite() && self.line_pitch_px > 0.5
    }

    pub fn has_char_grid(&self) -> bool {
        self.char_pitch_px.is_finite() && self.char_pitch_px > 0.5
    }

    pub fn max_lines_per_page(&self, content_height_px: f64) -> u32 {
        if !self.has_line_grid() || content_height_px <= 0.0 {
            return 0;
        }
        ((content_height_px + GRID_EPSILON_PX) / self.line_pitch_px).floor() as u32
    }

    pub fn max_chars_per_line(&self, content_width_px: f64) -> u32 {
        if !self.has_char_grid() || content_width_px <= 0.0 {
            return 0;
        }
        ((content_width_px + GRID_EPSILON_PX) / self.char_pitch_px).floor() as u32
    }
}

// ── Horizontal `char_grid` Solver ────────────────────────────────────────────

/// Input glyph/grapheme cluster for horizontal `char_grid` placement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CharGridClusterInput {
    pub ch: char,
    /// Unsnapped horizontal advance (px).
    pub advance_px: f64,
    /// Whether this cluster belongs to an East Asian fullwidth script (Hangul/Hanja/Kana/Fullwidth).
    pub is_easian: bool,
}

impl CharGridClusterInput {
    pub fn from_char(ch: char, advance_px: f64) -> Self {
        Self {
            ch,
            advance_px: advance_px.max(0.0),
            is_easian: is_east_asian_grid_char(ch),
        }
    }
}

/// Solved horizontal placement for a single cluster on a `char_grid` line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CharGridPlacement {
    pub cluster_index: usize,
    /// Optical draw X coordinate (centered inside the allocated grid cell(s), px).
    pub draw_x_px: f64,
    /// Left edge of the allocated slot (px).
    pub slot_start_x_px: f64,
    /// Allocated advance width after grid snapping (px).
    pub slot_width_px: f64,
    /// Number of horizontal grid cells occupied (`0` when packed inside a Latin run).
    pub cells_occupied: u32,
}

/// Complete horizontal `char_grid` line placement solution.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CharGridLineSolution {
    pub placements: Vec<CharGridPlacement>,
    pub total_advance_px: f64,
    pub grid_cells_used: u32,
    pub snapped: bool,
}

/// Solve horizontal `char_grid` cluster positions for a single line.
///
/// Honors `snap_to_grid`, [`CharGridMode`], and [`CompatFlags::do_not_apply_grid_in`].
pub fn solve_char_grid_line(
    clusters: &[CharGridClusterInput],
    grid: &DocumentGridSpec,
    snap_to_grid: bool,
    compat: CompatFlags,
    scope: GridContainerScope,
) -> CharGridLineSolution {
    let active = snap_to_grid && grid.has_char_grid() && !compat.do_not_apply_grid_in(scope);
    let mut placements = Vec::with_capacity(clusters.len());

    if !active {
        let mut cursor_x = 0.0;
        for (idx, c) in clusters.iter().enumerate() {
            let adv = c.advance_px.max(0.0);
            placements.push(CharGridPlacement {
                cluster_index: idx,
                draw_x_px: cursor_x,
                slot_start_x_px: cursor_x,
                slot_width_px: adv,
                cells_occupied: 0,
            });
            cursor_x += adv;
        }
        return CharGridLineSolution {
            placements,
            total_advance_px: cursor_x,
            grid_cells_used: 0,
            snapped: false,
        };
    }

    let pitch = grid.char_pitch_px;
    let mut cursor_x = 0.0;
    let mut in_latin_run = false;

    for (idx, c) in clusters.iter().enumerate() {
        let adv = c.advance_px.max(0.0);
        let snap_individually =
            c.is_easian || matches!(grid.char_grid_mode, CharGridMode::MonospaceManuscript);

        if snap_individually {
            // Re-align cursor to next grid column boundary when leaving a Latin run.
            if in_latin_run {
                let col_idx = ((cursor_x - GRID_EPSILON_PX) / pitch).ceil().max(0.0);
                cursor_x = col_idx * pitch;
                in_latin_run = false;
            }
            let cells = ((adv - GRID_EPSILON_PX) / pitch).ceil().max(1.0) as u32;
            let slot_w = f64::from(cells) * pitch;
            let draw_x = cursor_x + ((slot_w - adv) * 0.5).max(0.0);
            placements.push(CharGridPlacement {
                cluster_index: idx,
                draw_x_px: draw_x,
                slot_start_x_px: cursor_x,
                slot_width_px: slot_w,
                cells_occupied: cells,
            });
            cursor_x += slot_w;
        } else {
            // HalfWidthLatin: pack proportional Latin/numeric clusters naturally.
            in_latin_run = true;
            placements.push(CharGridPlacement {
                cluster_index: idx,
                draw_x_px: cursor_x,
                slot_start_x_px: cursor_x,
                slot_width_px: adv,
                cells_occupied: 0,
            });
            cursor_x += adv;
        }
    }

    let grid_cells_used = ((cursor_x - GRID_EPSILON_PX) / pitch).ceil().max(0.0) as u32;
    CharGridLineSolution {
        placements,
        total_advance_px: cursor_x,
        grid_cells_used,
        snapped: true,
    }
}

/// Returns `true` if `ch` is an East Asian fullwidth character subject to Hancom `char_grid`.
pub const fn is_east_asian_grid_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0xAC00..=0xD7A3
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0x3000..=0x30FF
            | 0xFF00..=0xFF60
    )
}

// ── Vertical `line_grid` Solver ──────────────────────────────────────────────

/// Single line request fed into the vertical `line_grid` page-rhythm solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VerticalLineRequest {
    pub metrics: LineMetricsInput,
    /// Optional explicit Y override (e.g. after a floating table/figure pushes cursor down).
    /// When `line_grid` is active on this line, the solver snaps forward to the next grid row.
    pub forced_min_y_px: Option<f64>,
}

/// Solved vertical position of a single line on a page/column grid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineGridPlacement {
    pub line_index: usize,
    pub top_y_px: f64,
    pub line_height_px: f64,
    pub baseline_y_px: f64,
    /// 0-based vertical grid row where this line begins (`0` when grid inactive).
    pub grid_row_start: u32,
    /// Number of vertical grid rows occupied (`0` when grid inactive).
    pub grid_rows_spanned: u32,
    pub snapped_to_grid: bool,
    /// Extra vertical snap gap inserted above this line to re-align with the page rhythm (px).
    pub realignment_gap_px: f64,
}

/// Solve vertical positions for a sequence of lines under Hancom `line_grid` rhythm rules.
pub fn solve_line_grid_vertical(
    requests: &[VerticalLineRequest],
    grid: &DocumentGridSpec,
    compat: CompatFlags,
) -> Vec<LineGridPlacement> {
    let mut out = Vec::with_capacity(requests.len());
    let mut cursor_y = grid.grid_origin_y_px;

    for (idx, req) in requests.iter().enumerate() {
        if let Some(min_y) = req.forced_min_y_px
            && min_y.is_finite()
            && min_y > cursor_y
        {
            cursor_y = min_y;
        }

        let mut lm = req.metrics;
        if grid.has_line_grid() && lm.line_grid_pitch_px <= 0.0 {
            lm.line_grid_pitch_px = grid.line_pitch_px;
        }
        let computed = compute_line_metrics(&lm, compat);

        let (top_y_px, grid_row_start, realignment_gap_px) =
            if computed.snapped_to_grid && lm.line_grid_pitch_px > 0.5 {
                let pitch = lm.line_grid_pitch_px;
                let rel = (cursor_y - grid.grid_origin_y_px).max(0.0);
                let row = ((rel - GRID_EPSILON_PX) / pitch).ceil().max(0.0);
                let snapped_y = grid.grid_origin_y_px + row * pitch;
                (snapped_y, row as u32, (snapped_y - cursor_y).max(0.0))
            } else {
                (cursor_y, 0, 0.0)
            };

        let baseline_y_px = top_y_px + computed.baseline_offset_px;
        out.push(LineGridPlacement {
            line_index: idx,
            top_y_px,
            line_height_px: computed.line_height_px,
            baseline_y_px,
            grid_row_start,
            grid_rows_spanned: computed.grid_slots_used,
            snapped_to_grid: computed.snapped_to_grid,
            realignment_gap_px,
        });

        cursor_y = top_y_px + computed.line_height_px;
    }

    out
}

// ── Exact 4-Mode Line-Height × 4-Mode Vertical-Align & LineSeg Reconciliation ─

/// Vertical metrics for a single run or inline object on a line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunVerticalMetrics {
    pub run_index: usize,
    pub font_size_px: f64,
    pub ascent_px: f64,
    pub descent_px: f64,
    pub line_gap_px: f64,
    /// Positive = raised above baseline; negative = lowered below baseline.
    pub char_offset_px: f64,
    pub overhang_above_px: f64,
    pub overhang_below_px: f64,
    pub is_inline_object: bool,
}

impl RunVerticalMetrics {
    pub fn text(run_index: usize, font_size_px: f64) -> Self {
        let fs = font_size_px.max(1.0);
        Self {
            run_index,
            font_size_px: fs,
            ascent_px: fs * 0.85,
            descent_px: fs * 0.15,
            line_gap_px: 0.0,
            char_offset_px: 0.0,
            overhang_above_px: 0.0,
            overhang_below_px: 0.0,
            is_inline_object: false,
        }
    }

    pub fn inline_object(run_index: usize, height_px: f64) -> Self {
        let h = height_px.max(1.0);
        Self {
            run_index,
            font_size_px: h,
            ascent_px: h,
            descent_px: 0.0,
            line_gap_px: 0.0,
            char_offset_px: 0.0,
            overhang_above_px: 0.0,
            overhang_below_px: 0.0,
            is_inline_object: true,
        }
    }
}

/// Per-run reconciled baseline position inside a line box.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ReconciledRunBaseline {
    pub run_index: usize,
    /// Distance from the top of the line box to this run's baseline (px).
    pub baseline_offset_px: f64,
    /// Distance from the top of the line box to this run's ink top (px).
    pub ink_top_px: f64,
    /// Distance from the top of the line box to this run's ink bottom (px).
    pub ink_bottom_px: f64,
}

/// Full reconciled line box + per-run baselines for mixed font sizes & [`ParaVerticalAlign`].
#[derive(Debug, Clone, PartialEq)]
pub struct ReconciledLineMetrics {
    pub line_box: ComputedLineBox,
    pub vertical_align: ParaVerticalAlign,
    pub run_baselines: Vec<ReconciledRunBaseline>,
}

/// Reconcile a mixed-run line across all 4 [`LineSpacingKind`] modes (`Percent`, `Fixed`,
/// `BetweenLines`, `AtLeast`), optional `line_grid` snapping, and all 4 [`ParaVerticalAlign`]
/// modes (`Baseline`, `Top`, `Center`, `Bottom`).
#[allow(clippy::too_many_arguments)]
pub fn reconcile_line_runs(
    runs: &[RunVerticalMetrics],
    spacing_kind: LineSpacingKind,
    spacing_value: i32,
    vertical_align: ParaVerticalAlign,
    snap_to_grid: bool,
    line_grid_pitch_px: f64,
    scope: GridContainerScope,
    compat: CompatFlags,
) -> ReconciledLineMetrics {
    let mut max_ascent = 0.0_f64;
    let mut max_descent = 0.0_f64;
    let mut max_line_gap = 0.0_f64;
    let mut max_fs = 1.0_f64;
    let mut max_pos_offset = 0.0_f64;
    let mut min_neg_offset = 0.0_f64;
    let mut max_over_above = 0.0_f64;
    let mut max_over_below = 0.0_f64;
    let mut inline_above = 0.0_f64;
    let mut inline_below = 0.0_f64;

    for r in runs {
        if r.is_inline_object {
            inline_above = inline_above.max(r.ascent_px.max(0.0));
            inline_below = inline_below.max(r.descent_px.max(0.0));
        } else {
            max_ascent = max_ascent.max(r.ascent_px.max(0.5));
            max_descent = max_descent.max(r.descent_px.max(0.0));
            max_line_gap = max_line_gap.max(r.line_gap_px.max(0.0));
            max_fs = max_fs.max(r.font_size_px.max(1.0));
            if r.char_offset_px > 0.0 {
                max_pos_offset = max_pos_offset.max(r.char_offset_px);
            } else if r.char_offset_px < 0.0 {
                min_neg_offset = min_neg_offset.min(r.char_offset_px);
            }
            max_over_above = max_over_above.max(r.overhang_above_px.max(0.0));
            max_over_below = max_over_below.max(r.overhang_below_px.max(0.0));
        }
    }

    if max_ascent <= 0.0 {
        // Line contains only inline objects or is empty.
        max_ascent = (max_fs * 0.85).max(1.0);
        max_descent = max_fs * 0.15;
    }

    let char_offset_px = if max_pos_offset >= -min_neg_offset {
        max_pos_offset
    } else {
        min_neg_offset
    };

    let input = LineMetricsInput {
        font_ascent_px: max_ascent,
        font_descent_px: max_descent,
        font_line_gap_px: max_line_gap,
        nominal_font_size_px: max_fs,
        char_offset_px,
        overhang_above_px: max_over_above,
        overhang_below_px: max_over_below,
        inline_obj_above_px: inline_above,
        inline_obj_below_px: inline_below,
        inline_affect_line_spacing: true,
        spacing_kind,
        spacing_value,
        snap_to_grid,
        line_grid_pitch_px,
        container_scope: scope,
    };

    let line_box = compute_line_metrics(&input, compat);
    let ink_top = line_box.baseline_offset_px - max_ascent.max(inline_above);
    let ink_bottom = ink_top + line_box.ink_height_px;
    let ink_center = ink_top + line_box.ink_height_px * 0.5;

    let mut run_baselines = Vec::with_capacity(runs.len());
    for r in runs {
        let r_asc = r.ascent_px.max(0.0);
        let r_desc = r.descent_px.max(0.0);
        let base_y = match vertical_align {
            ParaVerticalAlign::Baseline => line_box.baseline_offset_px,
            ParaVerticalAlign::Top => ink_top + r_asc,
            ParaVerticalAlign::Center => ink_center + (r_asc - r_desc) * 0.5,
            ParaVerticalAlign::Bottom => ink_bottom - r_desc,
        } - r.char_offset_px;

        run_baselines.push(ReconciledRunBaseline {
            run_index: r.run_index,
            baseline_offset_px: base_y,
            ink_top_px: base_y - r_asc,
            ink_bottom_px: base_y + r_desc,
        });
    }

    ReconciledLineMetrics {
        line_box,
        vertical_align,
        run_baselines,
    }
}

/// Result of reconciling a computed line box with an HWP 5.0 precomputed [`LineSeg`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineSegReconciliation {
    /// Final reconciled line advance height (px).
    pub line_height_px: f64,
    /// Final reconciled baseline offset from line top (px).
    pub baseline_offset_px: f64,
    /// Signed delta `lineseg_advance_px - computed_line_height_px`.
    pub height_delta_px: f64,
    /// Signed delta `lineseg_baseline_px - computed_baseline_offset_px`.
    pub baseline_delta_px: f64,
    /// `true` when the HWP 5.0 `LineSeg` metrics were adopted as the authoritative anchor.
    pub used_lineseg_override: bool,
}

/// Reconcile a freshly calculated [`ComputedLineBox`] against an HWP 5.0 `PARA_LINE_SEG` record.
///
/// When `prefer_lineseg` is `true` and `line_seg` carries valid positive geometry, adopts
/// `line_seg.line_height + line_seg.line_spacing` and `line_seg.baseline_distance` (matching
/// Hancom's native `vpos` baseline rhythm while preserving delta telemetry).
pub fn reconcile_with_lineseg(
    computed: &ComputedLineBox,
    line_seg: &LineSeg,
    prefer_lineseg: bool,
) -> LineSegReconciliation {
    let seg_line_h = line_seg.line_height.to_px().max(0.0);
    let seg_spacing = line_seg.line_spacing.to_px().max(0.0);
    let seg_advance = seg_line_h + seg_spacing;
    let seg_baseline = line_seg.baseline_distance.to_px().max(0.0);

    let seg_valid = seg_line_h > 0.5 && seg_baseline > 0.0;
    let height_delta_px = if seg_valid {
        seg_advance - computed.line_height_px
    } else {
        0.0
    };
    let baseline_delta_px = if seg_valid {
        seg_baseline - computed.baseline_offset_px
    } else {
        0.0
    };

    if prefer_lineseg && seg_valid {
        LineSegReconciliation {
            line_height_px: seg_advance,
            baseline_offset_px: seg_baseline,
            height_delta_px,
            baseline_delta_px,
            used_lineseg_override: true,
        }
    } else {
        LineSegReconciliation {
            line_height_px: computed.line_height_px,
            baseline_offset_px: computed.baseline_offset_px,
            height_delta_px,
            baseline_delta_px,
            used_lineseg_override: false,
        }
    }
}

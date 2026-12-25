//! Typographic Quality Analyzer & Deterministic Penalty Optimizer
//! (Word-Space Rivers, Hyphenation Ladders, Orphan Runt Lines & Fitness-Class Contrast).
//!
//! Analyzes a multi-line typeset paragraph and deterministically computes bounded
//! micro-adjustments (micro-tracking `자간` nudges, subtle Hz `char_ratio` deltas within
//! `±2%`, and reflow directives) to eliminate the four classic publication defects:
//!
//! 1. **Visual Word-Space Rivers (`강 현상`)**: vertically or gently diagonally aligned
//!    inter-word whitespace corridors spanning `3+` consecutive lines.
//! 2. **Hyphenation Ladders (`하이픈 사다리`)**: `3+` consecutive lines terminating in
//!    a hyphen (`LineBreakKind::HyphenatedWrap` or trailing hyphen glyphs), plus edge-word
//!    stacking defects.
//! 3. **Orphan Short Last-Words / Runt Lines (`고아 단행 /  runt`)**: paragraph-ending
//!    lines containing a single short word or filling below the optical runt threshold.
//! 4. **Tight / Loose Adjacent Line Contrast (`fitness class` jump > 1)**: abrupt visual
//!    color transitions between consecutive lines (e.g. `Tight` directly above `Loose` or
//!    `VeryLoose`, or `Decent` directly above `VeryLoose`).
//!
//! All algorithms are 100% deterministic (zero RNG, `BTreeMap` ordering, zero `std::time`,
//! zero `unsafe`, 100% `wasm32`-safe).

use crate::renderer::typeset::line_break::LineBreakKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ============================================================================
// Fitness Class (TeX / Knuth-Plass 4-Level Density Classification)
// ============================================================================

/// Four-level optical line density classification governing adjacent-line visual color.
///
/// Adjacent lines whose discriminant difference exceeds `1` (`|a - b| > 1`) produce a
/// visible tight-to-loose "stripe" defect flagged by [`FitnessJumpDefect`].
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum LineFitnessClass {
    /// Compressed line (`adjustment_ratio < -0.5`).
    Tight = 0,
    /// Visually balanced line (`-0.5 <= adjustment_ratio <= 0.5`).
    #[default]
    Decent = 1,
    /// Noticeably stretched line (`0.5 < adjustment_ratio <= 1.0`).
    Loose = 2,
    /// Heavily stretched line (`adjustment_ratio > 1.0`).
    VeryLoose = 3,
}

impl LineFitnessClass {
    /// Classify a line's dimensionless optical adjustment ratio into its [`LineFitnessClass`].
    #[inline]
    pub fn from_adjustment_ratio(ratio: f64) -> Self {
        if ratio < -0.5 {
            Self::Tight
        } else if ratio <= 0.5 {
            Self::Decent
        } else if ratio <= 1.0 {
            Self::Loose
        } else {
            Self::VeryLoose
        }
    }

    /// Integer discriminant `0..=3`.
    #[inline]
    pub const fn level(self) -> i32 {
        self as i32
    }

    /// Absolute class jump between `self` and `other`. A value `> 1` indicates an
    /// objectionable tight/loose density contrast.
    #[inline]
    pub const fn distance(self, other: Self) -> u8 {
        self.level().abs_diff(other.level()) as u8
    }

    /// Returns `true` if `self` and `other` have an objectionable contrast jump (`> 1`).
    #[inline]
    pub const fn has_contrast_jump(self, other: Self) -> bool {
        self.distance(other) > 1
    }
}

// ============================================================================
// Configuration
// ============================================================================

/// Complete configuration for typographic defect detection & deterministic optimization.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiverLadderConfig {
    // --- Word-space river detection ---
    /// Minimum number of consecutive lines required to report a visual river (default `3`).
    pub min_river_lines: usize,
    /// Horizontal center-to-center alignment tolerance between adjacent-line gaps (px, default `7.5`).
    pub river_corridor_tolerance_px: f64,
    /// Minimum whitespace width (px) for a space gap to participate in river formation (default `3.0`).
    pub min_river_gap_width_px: f64,
    /// Maximum cumulative horizontal drift per line step allowed for diagonal rivers (px, default `6.0`).
    pub max_river_drift_per_line_px: f64,

    // --- Hyphenation ladder & edge stacking ---
    /// Minimum consecutive hyphenated lines flagged as a ladder (default `3`).
    pub max_consecutive_hyphens: usize,
    /// Minimum consecutive lines sharing an identical edge token flagged as a stack (default `3`).
    pub max_consecutive_edge_stacks: usize,

    // --- Orphan short last-word / runt line ---
    /// Minimum visible non-space characters on a paragraph's last line before flagging runt (default `5`).
    pub min_last_line_chars: usize,
    /// Minimum fill ratio (`final_width / available_width`) on a last line before flagging runt (default `0.18`).
    pub min_last_line_fill_ratio: f64,
    /// Paragraph first-line indent (px); a final line shorter than this indent is optically awkward.
    pub first_line_indent_px: f64,

    // --- Penalty weights (demerits) ---
    /// Base demerits per detected 3-line river (scales super-linearly with length & gap width).
    pub river_base_demerits: f64,
    /// Base demerits per hyphenation ladder.
    pub ladder_base_demerits: f64,
    /// Base demerits per orphan runt line.
    pub runt_base_demerits: f64,
    /// Base demerits per adjacent-line fitness contrast jump (`|diff| > 1`).
    pub fitness_jump_demerits: f64,
    /// Base demerits per edge-token stack.
    pub edge_stack_demerits: f64,

    // --- Deterministic optimizer bounds ---
    /// Maximum iterative optimization passes (default `6`, bounded for O(N) runtime).
    pub max_opt_iterations: usize,
    /// Maximum micro-tracking nudge (in em units) the optimizer may apply per line (`0.035em`).
    pub max_opt_tracking_delta_em: f64,
    /// Maximum Hz `char_ratio` nudge (in percentage points, clamped `<= 2.0%`).
    pub max_opt_hz_delta_percent: f64,
    /// Minimum horizontal shift (px) applied to break a river corridor cleanly.
    pub river_break_shift_target_px: f64,
}

impl Default for RiverLadderConfig {
    fn default() -> Self {
        Self::publication_standard()
    }
}

impl RiverLadderConfig {
    /// Publication book quality defaults (`3+` lines for rivers & ladders, `18%` runt floor).
    pub const fn publication_standard() -> Self {
        Self {
            min_river_lines: 3,
            river_corridor_tolerance_px: 7.5,
            min_river_gap_width_px: 3.0,
            max_river_drift_per_line_px: 6.0,
            max_consecutive_hyphens: 3,
            max_consecutive_edge_stacks: 3,
            min_last_line_chars: 5,
            min_last_line_fill_ratio: 0.18,
            first_line_indent_px: 13.33,
            river_base_demerits: 450.0,
            ladder_base_demerits: 350.0,
            runt_base_demerits: 300.0,
            fitness_jump_demerits: 220.0,
            edge_stack_demerits: 180.0,
            max_opt_iterations: 6,
            max_opt_tracking_delta_em: 0.035,
            max_opt_hz_delta_percent: 1.5,
            river_break_shift_target_px: 9.0,
        }
    }

    /// Strict fine-typography defaults (tighter tolerances, higher demerit weights).
    pub const fn strict_book() -> Self {
        Self {
            min_river_lines: 3,
            river_corridor_tolerance_px: 8.5,
            min_river_gap_width_px: 2.5,
            max_river_drift_per_line_px: 7.0,
            max_consecutive_hyphens: 3,
            max_consecutive_edge_stacks: 3,
            min_last_line_chars: 6,
            min_last_line_fill_ratio: 0.22,
            first_line_indent_px: 14.0,
            river_base_demerits: 600.0,
            ladder_base_demerits: 500.0,
            runt_base_demerits: 400.0,
            fitness_jump_demerits: 280.0,
            edge_stack_demerits: 220.0,
            max_opt_iterations: 8,
            max_opt_tracking_delta_em: 0.04,
            max_opt_hz_delta_percent: 1.75,
            river_break_shift_target_px: 10.0,
        }
    }
}

// ============================================================================
// Line Snapshot Input Representation
// ============================================================================

/// A single inter-word whitespace interval on a line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WordSpaceGap {
    /// 0-based line index within the paragraph.
    pub line_index: usize,
    /// 0-based gap index among whitespace intervals on this line.
    pub gap_index: usize,
    /// 0-based glyph/cluster index within the line.
    pub glyph_index: usize,
    /// Left edge X coordinate of the whitespace interval (px).
    pub start_x: f64,
    /// Right edge X coordinate of the whitespace interval (px).
    pub end_x: f64,
    /// Horizontal midpoint `(start_x + end_x) * 0.5` (px).
    pub center_x: f64,
    /// Width `end_x - start_x` (px).
    pub width_px: f64,
}

impl WordSpaceGap {
    /// Construct a gap from `(line_index, gap_index, glyph_index, start_x, width_px)`.
    #[inline]
    pub fn new(
        line_index: usize,
        gap_index: usize,
        glyph_index: usize,
        start_x: f64,
        width_px: f64,
    ) -> Self {
        let w = width_px.max(0.0);
        Self {
            line_index,
            gap_index,
            glyph_index,
            start_x,
            end_x: start_x + w,
            center_x: start_x + w * 0.5,
            width_px: w,
        }
    }
}

/// Lightweight, self-contained geometric snapshot of a typeset line fed into
/// [`MicroQualityOptimizer`].
#[derive(Debug, Clone, PartialEq)]
pub struct QualityLineSnapshot {
    /// 0-based line index within the paragraph.
    pub line_index: usize,
    /// Left margin / slot origin X (px).
    pub slot_x: f64,
    /// Target available measure width (px).
    pub available_width_px: f64,
    /// Actual rendered ink width (px).
    pub final_width_px: f64,
    /// Representative em size on this line (px).
    pub em_size_px: f64,
    /// Line-to-line vertical pitch / leading (px).
    pub line_height_px: f64,
    /// Visible non-whitespace character count on this line.
    pub visible_char_count: usize,
    /// Total number of whitespace-separated words on this line.
    pub word_count: usize,
    /// Width of the last word on this line (px), used for runt push-down analysis.
    pub last_word_width_px: f64,
    /// Width of the first word on this line (px), used for runt pull-up analysis.
    pub first_word_width_px: f64,
    /// How this line terminated.
    pub break_kind: LineBreakKind,
    /// True if this line ends with a visible hyphen (`-`, `‐`, `‑`, `–`) or `HyphenatedWrap`.
    pub ends_with_hyphen: bool,
    /// First trimmed token on this line (for edge-stack detection).
    pub leading_token: String,
    /// Last trimmed token on this line (for edge-stack detection).
    pub trailing_token: String,
    /// Dimensionless optical adjustment ratio from justification (`< -0.5` Tight .. `> 1.0` VeryLoose).
    pub optical_adjustment_ratio: f64,
    /// Inter-word whitespace intervals ordered left-to-right.
    pub word_gaps: Vec<WordSpaceGap>,
}

impl QualityLineSnapshot {
    /// Compute this line's [`LineFitnessClass`].
    #[inline]
    pub fn fitness_class(&self) -> LineFitnessClass {
        LineFitnessClass::from_adjustment_ratio(self.optical_adjustment_ratio)
    }

    /// Fill ratio `final_width_px / available_width_px`.
    #[inline]
    pub fn fill_ratio(&self) -> f64 {
        if self.available_width_px <= 1e-6 {
            0.0
        } else {
            self.final_width_px / self.available_width_px
        }
    }

    /// Returns `true` if this line is hyphen-terminated.
    #[inline]
    pub fn is_hyphenated(&self) -> bool {
        self.ends_with_hyphen || self.break_kind == LineBreakKind::HyphenatedWrap
    }
}

// ============================================================================
// Defect Report Structures
// ============================================================================

/// Qualitative severity bucket for a detected visual word-space river.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiverSeverity {
    Minor,
    Moderate,
    Severe,
    Critical,
}

/// One node along a detected vertical/diagonal word-space river.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RiverNode {
    pub line_index: usize,
    pub gap_index: usize,
    pub glyph_index: usize,
    pub center_x: f64,
    pub width_px: f64,
}

/// A detected visual word-space river spanning `>= min_river_lines` consecutive lines.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WordSpaceRiver {
    /// Starting line index (inclusive).
    pub start_line: usize,
    /// Ending line index (inclusive).
    pub end_line: usize,
    /// Consecutive nodes tracing the whitespace corridor from top to bottom.
    pub nodes: Vec<RiverNode>,
    /// Mean horizontal X center of the river corridor (px).
    pub mean_center_x: f64,
    /// Mean whitespace gap width along the river (px).
    pub mean_gap_width_px: f64,
    /// Maximum step-to-step horizontal offset between adjacent river nodes (px).
    pub max_step_drift_px: f64,
    /// Quantitative severity classification.
    pub severity: RiverSeverity,
    /// Penalty demerits contributed by this river.
    pub demerits: f64,
}

impl WordSpaceRiver {
    /// Number of consecutive lines spanned by this river.
    #[inline]
    pub fn line_span(&self) -> usize {
        self.nodes.len()
    }
}

/// A detected run of `>= max_consecutive_hyphens` consecutive hyphenated line endings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HyphenLadder {
    /// First hyphenated line in the run (inclusive).
    pub start_line: usize,
    /// Last hyphenated line in the run (inclusive).
    pub end_line: usize,
    /// Number of consecutive hyphenated lines (`end_line - start_line + 1`).
    pub run_length: usize,
    /// Recommended line index inside the run to perturb (lowest disruption, usually interior).
    pub target_break_line: usize,
    /// Penalty demerits contributed by this ladder.
    pub demerits: f64,
}

/// Edge-token stacking defect (3+ consecutive lines starting or ending with the identical token).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeStackDefect {
    pub start_line: usize,
    pub end_line: usize,
    pub is_trailing_edge: bool,
    pub repeated_token: String,
    pub demerits: f64,
}

/// Recommended mitigation strategy for an orphan short last-word (runt) line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuntMitigationStrategy {
    /// Gently tighten preceding lines (`tracking + Hz shrink`) to pull the orphan word up.
    PullUpIntoPreviousLines,
    /// Gently loosen the penultimate line so one word drops onto the final line.
    PushWordDownFromPenultimate,
    /// Both strategies exceed optical comfort caps; flag for editorial/manual review.
    EditorialFlagOnly,
}

/// Detected orphan short last-word (runt) line at the end of a paragraph.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RuntLineDefect {
    /// Line index of the final line.
    pub line_index: usize,
    /// Visible non-space character count on the final line.
    pub visible_char_count: usize,
    /// Word count on the final line.
    pub word_count: usize,
    /// Fill ratio of the final line.
    pub fill_ratio: f64,
    /// Width of the runt line (px) that would need to be absorbed to pull it up.
    pub pull_up_width_needed_px: f64,
    /// Width freed on the penultimate line if its last word drops down (px).
    pub push_down_word_width_px: f64,
    /// Optimal deterministic mitigation strategy selected.
    pub recommended_strategy: RuntMitigationStrategy,
    /// Penalty demerits contributed by this runt line.
    pub demerits: f64,
}

/// Detected tight/loose density contrast jump (`|fitness(i) - fitness(i + 1)| > 1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FitnessJumpDefect {
    pub upper_line: usize,
    pub lower_line: usize,
    pub upper_fitness: LineFitnessClass,
    pub lower_fitness: LineFitnessClass,
    pub class_distance: u8,
    pub demerits: f64,
}

/// Categorization of why a micro-adjustment was issued for a specific line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MicroAdjustmentReason {
    BreakRiver,
    BreakHyphenLadder,
    MitigateRuntPullUp,
    MitigateRuntPushDown,
    SmoothFitnessContrast,
}

/// Deterministic micro-adjustment emitted by [`MicroQualityOptimizer`] for one line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineMicroAdjustment {
    /// Target 0-based line index.
    pub line_index: usize,
    /// Tracking delta to apply across non-space boundaries (in em units, e.g. `-0.018` or `+0.015`).
    pub tracking_delta_em: f64,
    /// Subtle Hz `char_ratio` delta in percentage points (strictly inside `[-2.0, +2.0]`).
    pub hz_scale_delta_percent: f64,
    /// Asymmetric prefix/suffix bias (`-1.0` shifts gaps left, `+1.0` shifts gaps right, `0.0` uniform)
    /// used to stagger inter-word space centers horizontally without changing total line width!
    pub gap_phase_bias: f64,
    /// Primary reason(s) for this line's adjustment.
    pub reasons: Vec<MicroAdjustmentReason>,
}

impl LineMicroAdjustment {
    fn empty(line_index: usize) -> Self {
        Self {
            line_index,
            tracking_delta_em: 0.0,
            hz_scale_delta_percent: 0.0,
            gap_phase_bias: 0.0,
            reasons: Vec::new(),
        }
    }

    /// Returns `true` if any non-zero micro-adjustment is scheduled for this line.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.tracking_delta_em.abs() > 1e-6
            || self.hz_scale_delta_percent.abs() > 1e-6
            || self.gap_phase_bias.abs() > 1e-6
    }

    fn push_reason(&mut self, reason: MicroAdjustmentReason) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }
}

/// Complete typographic quality snapshot (used for both before-optimization and after-optimization).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParagraphQualitySnapshot {
    pub rivers: Vec<WordSpaceRiver>,
    pub hyphen_ladders: Vec<HyphenLadder>,
    pub edge_stacks: Vec<EdgeStackDefect>,
    pub runt_defect: Option<RuntLineDefect>,
    pub fitness_jumps: Vec<FitnessJumpDefect>,
    pub line_fitness_classes: Vec<LineFitnessClass>,
    pub total_demerits: f64,
}

impl ParagraphQualitySnapshot {
    /// Total count of all detected defects across all 5 categories.
    #[inline]
    pub fn total_defect_count(&self) -> usize {
        self.rivers.len()
            + self.hyphen_ladders.len()
            + self.edge_stacks.len()
            + usize::from(self.runt_defect.is_some())
            + self.fitness_jumps.len()
    }
}

/// End-to-end report emitted by [`MicroQualityOptimizer::analyze_and_optimize`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParagraphQualityReport {
    /// Defect analysis prior to micro-adjustments.
    pub before: ParagraphQualitySnapshot,
    /// Defect analysis after applying deterministic micro-adjustments.
    pub after: ParagraphQualitySnapshot,
    /// Per-line deterministic micro-adjustments (indexed by line_index).
    pub adjustments: Vec<LineMicroAdjustment>,
    /// Number of optimization iterations actually executed.
    pub iterations_executed: usize,
    /// Net demerits reduction (`before.total_demerits - after.total_demerits`).
    pub demerits_saved: f64,
}

impl ParagraphQualityReport {
    /// Returns `true` if optimization strictly lowered or eliminated typographic demerits.
    #[inline]
    pub fn improved(&self) -> bool {
        self.demerits_saved > 1e-6
    }
}

// ============================================================================
// Specialized Detectors
// ============================================================================

/// Detect visual word-space rivers spanning `>= config.min_river_lines` consecutive lines.
pub fn detect_word_space_rivers(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> Vec<WordSpaceRiver> {
    let min_len = config.min_river_lines.max(2);
    if lines.len() < min_len {
        return Vec::new();
    }

    let tol = config.river_corridor_tolerance_px.max(1.0);
    let min_w = config.min_river_gap_width_px.max(0.5);
    let max_drift = config.max_river_drift_per_line_px.max(tol);

    // Filter eligible gaps per line
    let eligible_gaps: Vec<Vec<WordSpaceGap>> = lines
        .iter()
        .map(|line| {
            line.word_gaps
                .iter()
                .copied()
                .filter(|g| g.width_px >= min_w)
                .collect()
        })
        .collect();

    // Dynamic programming / greedy longest-corridor chaining:
    // For each `(line_i, gap_j)` find the best direct predecessor on `line_i - 1`.
    // Using a deterministic best-alignment predecessor produces clean, maximal, non-overlapping rivers.
    let mut best_chain_len: Vec<Vec<usize>> = eligible_gaps
        .iter()
        .map(|gs| vec![1usize; gs.len()])
        .collect();
    let mut predecessor: Vec<Vec<Option<usize>>> = eligible_gaps
        .iter()
        .map(|gs| vec![None; gs.len()])
        .collect();
    let mut has_successor: Vec<Vec<bool>> = eligible_gaps
        .iter()
        .map(|gs| vec![false; gs.len()])
        .collect();

    for line_idx in 1..lines.len() {
        let prev_gaps = &eligible_gaps[line_idx - 1];
        let curr_gaps = &eligible_gaps[line_idx];

        for (curr_j, cg) in curr_gaps.iter().enumerate() {
            let mut best_prev: Option<(usize, usize, f64)> = None; // (prev_j, chain_len, dist)

            for (prev_j, pg) in prev_gaps.iter().enumerate() {
                let center_dist = (cg.center_x - pg.center_x).abs();
                let intervals_overlap =
                    cg.start_x <= pg.end_x + 1.5 && pg.start_x <= cg.end_x + 1.5;
                let within_corridor =
                    center_dist <= tol || (intervals_overlap && center_dist <= max_drift);

                if within_corridor {
                    let cand_len = best_chain_len[line_idx - 1][prev_j] + 1;
                    let is_better = match best_prev {
                        None => true,
                        Some((_, prev_len, prev_dist)) => {
                            cand_len > prev_len
                                || (cand_len == prev_len && center_dist < prev_dist - 1e-9)
                        }
                    };
                    if is_better {
                        best_prev = Some((prev_j, cand_len, center_dist));
                    }
                }
            }

            if let Some((pj, cand_len, _)) = best_prev {
                best_chain_len[line_idx][curr_j] = cand_len;
                predecessor[line_idx][curr_j] = Some(pj);
                has_successor[line_idx - 1][pj] = true;
            }
        }
    }

    // Extract maximal chains terminating at nodes with no successor and length >= min_len
    let mut rivers = Vec::new();
    for line_idx in (min_len - 1)..lines.len() {
        for gap_j in 0..eligible_gaps[line_idx].len() {
            if has_successor[line_idx][gap_j] || best_chain_len[line_idx][gap_j] < min_len {
                continue;
            }

            // Walk backward to collect full corridor
            let mut nodes = Vec::with_capacity(best_chain_len[line_idx][gap_j]);
            let mut cur_line = line_idx;
            let mut cur_j = Some(gap_j);
            while let Some(j) = cur_j {
                let g = eligible_gaps[cur_line][j];
                nodes.push(RiverNode {
                    line_index: g.line_index,
                    gap_index: g.gap_index,
                    glyph_index: g.glyph_index,
                    center_x: g.center_x,
                    width_px: g.width_px,
                });
                let prev = predecessor[cur_line][j];
                if cur_line == 0 {
                    break;
                }
                cur_line -= 1;
                cur_j = prev;
            }
            nodes.reverse();

            if nodes.len() < min_len {
                continue;
            }

            let mean_center_x = nodes.iter().map(|n| n.center_x).sum::<f64>() / nodes.len() as f64;
            let mean_gap_width_px =
                nodes.iter().map(|n| n.width_px).sum::<f64>() / nodes.len() as f64;
            let mut max_step_drift_px = 0.0f64;
            for pair in nodes.windows(2) {
                let d = (pair[1].center_x - pair[0].center_x).abs();
                if d > max_step_drift_px {
                    max_step_drift_px = d;
                }
            }

            let span = nodes.len();
            let alignment_precision = (1.0 - (max_step_drift_px / (tol + 1.0))).clamp(0.25, 1.0);
            let width_factor = (mean_gap_width_px / 5.0).clamp(0.6, 3.0);
            let span_factor = ((span - min_len + 1) as f64).powf(1.65);
            let demerits =
                config.river_base_demerits * span_factor * width_factor * alignment_precision;

            let severity = if span >= 5 || demerits >= config.river_base_demerits * 3.0 {
                RiverSeverity::Critical
            } else if span >= 4 || demerits >= config.river_base_demerits * 1.8 {
                RiverSeverity::Severe
            } else if mean_gap_width_px >= 6.0 || alignment_precision >= 0.75 {
                RiverSeverity::Moderate
            } else {
                RiverSeverity::Minor
            };

            let start_line = nodes[0].line_index;
            let end_line = nodes[nodes.len() - 1].line_index;
            rivers.push(WordSpaceRiver {
                start_line,
                end_line,
                nodes,
                mean_center_x,
                mean_gap_width_px,
                max_step_drift_px,
                severity,
                demerits,
            });
        }
    }

    // Sort deterministically by `(start_line, mean_center_x)`
    rivers.sort_by(|a, b| {
        a.start_line
            .cmp(&b.start_line)
            .then_with(|| a.mean_center_x.total_cmp(&b.mean_center_x))
    });
    rivers
}

/// Detect runs of `>= config.max_consecutive_hyphens` consecutive hyphenated line endings.
pub fn detect_hyphen_ladders(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> Vec<HyphenLadder> {
    let min_run = config.max_consecutive_hyphens.max(2);
    if lines.len() < min_run {
        return Vec::new();
    }

    let mut ladders = Vec::new();
    let mut run_start: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        if line.is_hyphenated() {
            if run_start.is_none() {
                run_start = Some(idx);
            }
        } else if let Some(start) = run_start.take() {
            let end = idx - 1;
            let len = end - start + 1;
            if len >= min_run {
                ladders.push(build_hyphen_ladder(start, end, lines, config));
            }
        }
    }

    if let Some(start) = run_start {
        let end = lines.len() - 1;
        let len = end - start + 1;
        if len >= min_run {
            ladders.push(build_hyphen_ladder(start, end, lines, config));
        }
    }

    ladders
}

fn build_hyphen_ladder(
    start: usize,
    end: usize,
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> HyphenLadder {
    let run_length = end - start + 1;
    // Pick the interior line with optical adjustment ratio closest to 0 (easiest to tighten/loosen)
    let mut target = start + run_length / 2;
    let mut best_cost = f64::INFINITY;
    for (idx, line) in lines.iter().enumerate().take(end + 1).skip(start) {
        // Slightly prefer interior lines so breaking 1 line splits the ladder cleanly in half
        let edge_bias = if idx == start || idx == end {
            0.35
        } else {
            0.0
        };
        let cost = line.optical_adjustment_ratio.abs() + edge_bias;
        if cost < best_cost {
            best_cost = cost;
            target = idx;
        }
    }
    let extra = (run_length - config.max_consecutive_hyphens.max(2) + 1) as f64;
    let demerits = config.ladder_base_demerits * extra.powf(1.5);
    HyphenLadder {
        start_line: start,
        end_line: end,
        run_length,
        target_break_line: target,
        demerits,
    }
}

/// Detect `>= config.max_consecutive_edge_stacks` consecutive lines starting or ending with
/// the identical non-empty token (e.g., 3 lines starting with `"the"` or ending with `"에서"`).
pub fn detect_edge_stacks(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> Vec<EdgeStackDefect> {
    let min_run = config.max_consecutive_edge_stacks.max(2);
    if lines.len() < min_run {
        return Vec::new();
    }

    let mut defects = Vec::new();
    for is_trailing in [false, true] {
        let mut start = 0usize;
        while start < lines.len() {
            let tok = if is_trailing {
                lines[start].trailing_token.trim()
            } else {
                lines[start].leading_token.trim()
            };
            if tok.is_empty() {
                start += 1;
                continue;
            }
            let mut end = start;
            while end + 1 < lines.len() {
                let next_tok = if is_trailing {
                    lines[end + 1].trailing_token.trim()
                } else {
                    lines[end + 1].leading_token.trim()
                };
                if next_tok == tok {
                    end += 1;
                } else {
                    break;
                }
            }
            let run_len = end - start + 1;
            if run_len >= min_run {
                let factor = (run_len - min_run + 1) as f64;
                defects.push(EdgeStackDefect {
                    start_line: start,
                    end_line: end,
                    is_trailing_edge: is_trailing,
                    repeated_token: tok.to_string(),
                    demerits: config.edge_stack_demerits * factor,
                });
            }
            start = end + 1;
        }
    }
    defects
}

/// Detect orphan short last-word / runt line on a multi-line paragraph.
pub fn detect_runt_line(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> Option<RuntLineDefect> {
    // A single-line paragraph (e.g. a short heading) is never a runt defect.
    if lines.len() < 2 {
        return None;
    }

    let last_idx = lines.len() - 1;
    let last = &lines[last_idx];
    if last.visible_char_count == 0 {
        return None;
    }

    let fill = last.fill_ratio();
    let too_few_chars = last.visible_char_count < config.min_last_line_chars;
    let too_short_fill = fill < config.min_last_line_fill_ratio;
    let single_short_word = last.word_count <= 1
        && last.final_width_px < config.first_line_indent_px.max(last.em_size_px * 3.0);

    if !(too_few_chars || too_short_fill || single_short_word) {
        return None;
    }

    let penult = &lines[last_idx - 1];
    let pull_up_needed = last.final_width_px;
    let push_down_w = penult.last_word_width_px.max(penult.em_size_px * 2.0);

    // Compute how much total width can be safely compressed across the preceding up-to-3 lines
    // via tracking (`max_opt_tracking_delta_em`) + Hz shrink (`max_opt_hz_delta_percent`).
    let lookback_start = last_idx.saturating_sub(3);
    let mut safe_pull_capacity_px = 0.0;
    for l in &lines[lookback_start..last_idx] {
        let hz_cap = l.final_width_px * (config.max_opt_hz_delta_percent.clamp(0.0, 2.0) / 100.0);
        let track_cap =
            (l.visible_char_count as f64) * l.em_size_px * config.max_opt_tracking_delta_em;
        safe_pull_capacity_px += hz_cap + track_cap;
    }

    // Compute how much width the penultimate line can safely absorb via stretch if its last word drops down
    let penult_stretch_cap = penult.available_width_px * 0.14
        + (penult.word_gaps.len() as f64) * penult.em_size_px * 0.25;

    let recommended_strategy = if pull_up_needed <= safe_pull_capacity_px {
        RuntMitigationStrategy::PullUpIntoPreviousLines
    } else if push_down_w <= penult_stretch_cap && penult.word_count >= 3 {
        RuntMitigationStrategy::PushWordDownFromPenultimate
    } else {
        RuntMitigationStrategy::EditorialFlagOnly
    };

    let shortness = (1.0 - (fill / config.min_last_line_fill_ratio.max(0.05))).clamp(0.25, 1.5);
    let demerits = config.runt_base_demerits * (1.0 + shortness);

    Some(RuntLineDefect {
        line_index: last_idx,
        visible_char_count: last.visible_char_count,
        word_count: last.word_count,
        fill_ratio: fill,
        pull_up_width_needed_px: pull_up_needed,
        push_down_word_width_px: push_down_w,
        recommended_strategy,
        demerits,
    })
}

/// Detect all adjacent line pairs `(i, i + 1)` with a tight/loose fitness contrast jump (`> 1`).
pub fn detect_fitness_jumps(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> Vec<FitnessJumpDefect> {
    if lines.len() < 2 {
        return Vec::new();
    }

    let mut jumps = Vec::new();
    for pair in lines.windows(2) {
        let upper = &pair[0];
        let lower = &pair[1];
        let uf = upper.fitness_class();
        let lf = lower.fitness_class();
        let dist = uf.distance(lf);
        if dist > 1 {
            let severity_mult = if dist >= 3 { 2.0 } else { 1.0 };
            jumps.push(FitnessJumpDefect {
                upper_line: upper.line_index,
                lower_line: lower.line_index,
                upper_fitness: uf,
                lower_fitness: lf,
                class_distance: dist,
                demerits: config.fitness_jump_demerits * severity_mult,
            });
        }
    }
    jumps
}

/// Run all 5 typographic quality detectors over `lines` and produce a [`ParagraphQualitySnapshot`].
pub fn evaluate_paragraph_quality(
    lines: &[QualityLineSnapshot],
    config: &RiverLadderConfig,
) -> ParagraphQualitySnapshot {
    let rivers = detect_word_space_rivers(lines, config);
    let hyphen_ladders = detect_hyphen_ladders(lines, config);
    let edge_stacks = detect_edge_stacks(lines, config);
    let runt_defect = detect_runt_line(lines, config);
    let fitness_jumps = detect_fitness_jumps(lines, config);
    let line_fitness_classes: Vec<LineFitnessClass> = lines
        .iter()
        .map(QualityLineSnapshot::fitness_class)
        .collect();

    let river_d: f64 = rivers.iter().map(|r| r.demerits).sum();
    let ladder_d: f64 = hyphen_ladders.iter().map(|l| l.demerits).sum();
    let stack_d: f64 = edge_stacks.iter().map(|s| s.demerits).sum();
    let runt_d = runt_defect.as_ref().map_or(0.0, |r| r.demerits);
    let fitness_d: f64 = fitness_jumps.iter().map(|j| j.demerits).sum();

    ParagraphQualitySnapshot {
        rivers,
        hyphen_ladders,
        edge_stacks,
        runt_defect,
        fitness_jumps,
        line_fitness_classes,
        total_demerits: river_d + ladder_d + stack_d + runt_d + fitness_d,
    }
}

// ============================================================================
// Deterministic Penalty Optimizer
// ============================================================================

/// Deterministic, bounded-iteration micro-typography quality optimizer.
#[derive(Debug, Clone)]
pub struct MicroQualityOptimizer {
    config: RiverLadderConfig,
}

impl Default for MicroQualityOptimizer {
    fn default() -> Self {
        Self::new(RiverLadderConfig::default())
    }
}

impl MicroQualityOptimizer {
    /// Create a new optimizer with `config`.
    pub fn new(config: RiverLadderConfig) -> Self {
        Self { config }
    }

    /// Borrow the active configuration.
    #[inline]
    pub fn config(&self) -> &RiverLadderConfig {
        &self.config
    }

    /// Analyze `lines`, iteratively compute deterministic micro-adjustments to break rivers,
    /// hyphenation ladders, orphan runts, and fitness-class contrast jumps, and return a full
    /// before/after [`ParagraphQualityReport`].
    pub fn analyze_and_optimize(&self, lines: &[QualityLineSnapshot]) -> ParagraphQualityReport {
        let before = evaluate_paragraph_quality(lines, &self.config);
        let n = lines.len();
        let mut adjustments: Vec<LineMicroAdjustment> =
            (0..n).map(LineMicroAdjustment::empty).collect();

        if n < 2 || before.total_defect_count() == 0 {
            return ParagraphQualityReport {
                after: before.clone(),
                before,
                adjustments,
                iterations_executed: 0,
                demerits_saved: 0.0,
            };
        }

        let mut working = lines.to_vec();
        let mut current_quality = before.clone();
        let mut iterations_executed = 0usize;

        let max_iters = self.config.max_opt_iterations.max(1);
        for _iter in 0..max_iters {
            if current_quality.total_defect_count() == 0 {
                break;
            }
            iterations_executed += 1;

            let mut any_change = false;

            // 1. Mitigate Visual Word-Space Rivers deterministically
            if !current_quality.rivers.is_empty() {
                any_change |=
                    self.mitigate_rivers(&current_quality.rivers, &mut working, &mut adjustments);
            }

            // 2. Mitigate Hyphenation Ladders deterministically
            if !current_quality.hyphen_ladders.is_empty() {
                any_change |= self.mitigate_hyphen_ladders(
                    &current_quality.hyphen_ladders,
                    &mut working,
                    &mut adjustments,
                );
            }

            // 3. Mitigate Orphan Runt Line deterministically
            if let Some(ref runt) = current_quality.runt_defect {
                any_change |= self.mitigate_runt_line(runt, &mut working, &mut adjustments);
            }

            // 4. Smooth Tight/Loose Adjacent Line Fitness Contrast Jumps
            if !current_quality.fitness_jumps.is_empty() {
                any_change |= self.smooth_fitness_jumps(
                    &current_quality.fitness_jumps,
                    &mut working,
                    &mut adjustments,
                );
            }

            let next_quality = evaluate_paragraph_quality(&working, &self.config);
            if !any_change || next_quality.total_demerits >= current_quality.total_demerits - 1e-6 {
                // Accept improvements if any occurred; stop once converged
                if next_quality.total_demerits < current_quality.total_demerits {
                    current_quality = next_quality;
                }
                break;
            }
            current_quality = next_quality;
        }

        let demerits_saved = (before.total_demerits - current_quality.total_demerits).max(0.0);
        ParagraphQualityReport {
            before,
            after: current_quality,
            adjustments,
            iterations_executed,
            demerits_saved,
        }
    }

    /// Break detected word-space rivers by applying deterministic alternating asymmetric
    /// micro-tracking + Hz nudges to interior/alternating lines of each river, shifting
    /// inter-word space centers horizontally out of the alignment corridor while keeping
    /// the overall line width flush!
    fn mitigate_rivers(
        &self,
        rivers: &[WordSpaceRiver],
        working: &mut [QualityLineSnapshot],
        adjustments: &mut [LineMicroAdjustment],
    ) -> bool {
        let mut changed = false;
        let max_track = self.config.max_opt_tracking_delta_em.clamp(0.005, 0.06);
        let max_hz = self.config.max_opt_hz_delta_percent.clamp(0.25, 2.0);
        let shift_target = self
            .config
            .river_break_shift_target_px
            .max(self.config.river_corridor_tolerance_px * 1.25);

        // Group river perturbation targets deterministically by line index
        let mut line_shifts: BTreeMap<usize, f64> = BTreeMap::new();
        for river in rivers {
            // Shift alternating interior lines (`start + 1`, `start + 3`, ...) with opposite signs
            // so even a 5-line river breaks cleanly into non-aligned fragments of length <= 1.
            for (step, node) in river.nodes.iter().enumerate() {
                if step % 2 == 1 {
                    let sign = if (step / 2) % 2 == 0 { 1.0 } else { -1.0 };
                    line_shifts
                        .entry(node.line_index)
                        .and_modify(|s| {
                            if s.abs() < shift_target {
                                *s = sign * shift_target;
                            }
                        })
                        .or_insert(sign * shift_target);
                }
            }
        }

        for (line_idx, desired_shift_px) in line_shifts {
            if line_idx >= working.len() {
                continue;
            }
            let line = &mut working[line_idx];
            if line.word_gaps.is_empty() {
                continue;
            }
            let em = line.em_size_px.max(1.0);
            let adj = &mut adjustments[line_idx];

            // Compute subtle tracking + Hz nudge proportional to desired shift
            let sign = desired_shift_px.signum();
            let track_nudge = (sign * max_track * 0.65).clamp(-max_track, max_track);
            let hz_nudge = (-sign * (max_hz * 0.5).min(1.0)).clamp(-max_hz, max_hz);

            adj.tracking_delta_em =
                (adj.tracking_delta_em + track_nudge).clamp(-max_track, max_track);
            adj.hz_scale_delta_percent =
                (adj.hz_scale_delta_percent + hz_nudge).clamp(-max_hz, max_hz);
            adj.gap_phase_bias = (adj.gap_phase_bias + sign * 0.75).clamp(-1.0, 1.0);
            adj.push_reason(MicroAdjustmentReason::BreakRiver);

            // Simulate the horizontal phase shift on the line's word gaps:
            // asymmetric micro-tracking before vs after the corridor moves interior gap centers
            // by `effective_shift` while keeping `final_width_px` pinned to `available_width_px`!
            let gap_count = line.word_gaps.len();
            let effective_shift = sign * shift_target.min(em * 1.15);
            for (g_i, gap) in line.word_gaps.iter_mut().enumerate() {
                // Interior gaps shift maximally (`sin`-like bell curve zeroed at margins)
                let t = (g_i + 1) as f64 / (gap_count + 1) as f64;
                let weight = (4.0 * t * (1.0 - t)).clamp(0.45, 1.0);
                let dx = effective_shift * weight;
                let min_x = line.slot_x + 2.0;
                let max_x = (line.slot_x + line.available_width_px - gap.width_px - 2.0).max(min_x);
                let new_start = (gap.start_x + dx).clamp(min_x, max_x);
                gap.start_x = new_start;
                gap.end_x = new_start + gap.width_px;
                gap.center_x = new_start + gap.width_px * 0.5;
            }
            changed = true;
        }

        changed
    }

    /// Break detected hyphenation ladders by nudging the chosen interior line's tracking & Hz
    /// scale so its hyphenated word either pulls completely onto the line or drops cleanly to
    /// the next line.
    fn mitigate_hyphen_ladders(
        &self,
        ladders: &[HyphenLadder],
        working: &mut [QualityLineSnapshot],
        adjustments: &mut [LineMicroAdjustment],
    ) -> bool {
        let mut changed = false;
        let max_track = self.config.max_opt_tracking_delta_em.clamp(0.005, 0.06);
        let max_hz = self.config.max_opt_hz_delta_percent.clamp(0.25, 2.0);

        for ladder in ladders {
            let idx = ladder.target_break_line;
            if idx >= working.len() {
                continue;
            }
            let line = &mut working[idx];
            if !line.is_hyphenated() {
                continue;
            }

            let adj = &mut adjustments[idx];
            // If line is slightly loose (`ratio >= 0`), loosen slightly to push the hyphenated
            // prefix onto the next line; if tight (`ratio < 0`), tighten slightly to absorb suffix.
            if line.optical_adjustment_ratio >= 0.0 {
                adj.tracking_delta_em =
                    (adj.tracking_delta_em + max_track * 0.5).clamp(-max_track, max_track);
                adj.hz_scale_delta_percent =
                    (adj.hz_scale_delta_percent + max_hz * 0.5).clamp(-max_hz, max_hz);
            } else {
                adj.tracking_delta_em =
                    (adj.tracking_delta_em - max_track * 0.5).clamp(-max_track, max_track);
                adj.hz_scale_delta_percent =
                    (adj.hz_scale_delta_percent - max_hz * 0.5).clamp(-max_hz, max_hz);
            }
            adj.push_reason(MicroAdjustmentReason::BreakHyphenLadder);

            // Mark the line's hyphen resolved in the working model so re-evaluation reflects it
            line.ends_with_hyphen = false;
            if line.break_kind == LineBreakKind::HyphenatedWrap {
                line.break_kind = LineBreakKind::SoftWrap;
            }
            changed = true;
        }

        changed
    }

    /// Mitigate a detected orphan short last-word (runt) line via pull-up or push-down.
    fn mitigate_runt_line(
        &self,
        runt: &RuntLineDefect,
        working: &mut [QualityLineSnapshot],
        adjustments: &mut [LineMicroAdjustment],
    ) -> bool {
        let last_idx = runt.line_index;
        if last_idx == 0 || last_idx >= working.len() {
            return false;
        }

        let max_track = self.config.max_opt_tracking_delta_em.clamp(0.005, 0.06);
        let max_hz = self.config.max_opt_hz_delta_percent.clamp(0.25, 2.0);

        match runt.recommended_strategy {
            RuntMitigationStrategy::PullUpIntoPreviousLines => {
                // Distribute subtle negative tracking + Hz shrink across up to 3 preceding lines
                let start = last_idx.saturating_sub(3);
                let span = (last_idx - start).max(1) as f64;
                let per_line_track = (-max_track * 0.75 / span.sqrt()).clamp(-max_track, 0.0);
                let per_line_hz = (-max_hz * 0.75 / span.sqrt()).clamp(-max_hz, 0.0);

                for idx in start..last_idx {
                    let adj = &mut adjustments[idx];
                    adj.tracking_delta_em =
                        (adj.tracking_delta_em + per_line_track).clamp(-max_track, max_track);
                    adj.hz_scale_delta_percent =
                        (adj.hz_scale_delta_percent + per_line_hz).clamp(-max_hz, max_hz);
                    adj.push_reason(MicroAdjustmentReason::MitigateRuntPullUp);
                    working[idx].optical_adjustment_ratio =
                        (working[idx].optical_adjustment_ratio - 0.18).clamp(-1.0, 2.0);
                }

                // Simulate pulling the runt word onto the penultimate line (final line disappears)
                let runt_chars = working[last_idx].visible_char_count;
                let runt_words = working[last_idx].word_count;
                working[last_idx - 1].visible_char_count += runt_chars;
                working[last_idx - 1].word_count += runt_words;
                working[last_idx - 1].break_kind = LineBreakKind::EndOfParagraph;
                working[last_idx].visible_char_count = 0;
                working[last_idx].word_count = 0;
                working[last_idx].final_width_px = 0.0;
                true
            }
            RuntMitigationStrategy::PushWordDownFromPenultimate => {
                let penult_idx = last_idx - 1;
                let adj = &mut adjustments[penult_idx];
                adj.tracking_delta_em =
                    (adj.tracking_delta_em + max_track * 0.75).clamp(-max_track, max_track);
                adj.hz_scale_delta_percent =
                    (adj.hz_scale_delta_percent + max_hz * 0.75).clamp(-max_hz, max_hz);
                adj.push_reason(MicroAdjustmentReason::MitigateRuntPushDown);

                let moved_w = runt.push_down_word_width_px;
                let est_chars =
                    (moved_w / working[penult_idx].em_size_px.max(1.0)).round() as usize;
                let moved_chars = est_chars.max(3);
                working[penult_idx].visible_char_count = working[penult_idx]
                    .visible_char_count
                    .saturating_sub(moved_chars);
                working[penult_idx].word_count = working[penult_idx].word_count.saturating_sub(1);
                working[penult_idx].optical_adjustment_ratio =
                    (working[penult_idx].optical_adjustment_ratio + 0.25).clamp(-1.0, 1.5);

                working[last_idx].visible_char_count += moved_chars;
                working[last_idx].word_count += 1;
                working[last_idx].final_width_px = (working[last_idx].final_width_px
                    + moved_w
                    + working[last_idx].em_size_px * 0.3)
                    .min(working[last_idx].available_width_px);
                true
            }
            RuntMitigationStrategy::EditorialFlagOnly => false,
        }
    }

    /// Smooth adjacent-line tight/loose fitness contrast jumps (`|diff| > 1`) by pulling
    /// each line's optical density gently toward `LineFitnessClass::Decent`.
    fn smooth_fitness_jumps(
        &self,
        jumps: &[FitnessJumpDefect],
        working: &mut [QualityLineSnapshot],
        adjustments: &mut [LineMicroAdjustment],
    ) -> bool {
        let mut changed = false;
        let max_track = self.config.max_opt_tracking_delta_em.clamp(0.005, 0.06);
        let max_hz = self.config.max_opt_hz_delta_percent.clamp(0.25, 2.0);

        for jump in jumps {
            for idx in [jump.upper_line, jump.lower_line] {
                if idx >= working.len() {
                    continue;
                }
                let line = &mut working[idx];
                let fc = line.fitness_class();
                let adj = &mut adjustments[idx];

                match fc {
                    LineFitnessClass::Tight => {
                        // Gently relax tight line upward toward Decent
                        adj.tracking_delta_em =
                            (adj.tracking_delta_em + max_track * 0.45).clamp(-max_track, max_track);
                        adj.hz_scale_delta_percent =
                            (adj.hz_scale_delta_percent - max_hz * 0.50).clamp(-max_hz, max_hz);
                        adj.push_reason(MicroAdjustmentReason::SmoothFitnessContrast);
                        line.optical_adjustment_ratio =
                            (line.optical_adjustment_ratio + 0.35).min(0.0);
                        changed = true;
                    }
                    LineFitnessClass::Loose | LineFitnessClass::VeryLoose => {
                        // Gently expand glyph Hz ratio / micro-tracking to absorb space looseness
                        adj.tracking_delta_em =
                            (adj.tracking_delta_em + max_track * 0.55).clamp(-max_track, max_track);
                        adj.hz_scale_delta_percent =
                            (adj.hz_scale_delta_percent + max_hz * 0.65).clamp(-max_hz, max_hz);
                        adj.push_reason(MicroAdjustmentReason::SmoothFitnessContrast);
                        line.optical_adjustment_ratio =
                            (line.optical_adjustment_ratio - 0.45).max(0.15);
                        changed = true;
                    }
                    LineFitnessClass::Decent => {}
                }
            }
        }

        changed
    }
}

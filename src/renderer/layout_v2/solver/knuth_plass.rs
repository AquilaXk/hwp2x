//! Knuth-Plass optimal total-fit paragraph line-breaking engine (Wave 16, 100% WASM-safe).
//!
//! Implements the classic Knuth-Plass (1981) dynamic-programming box/glue/penalty line breaker
//! with:
//! - [`KpItem::Box`], [`KpItem::Glue`], and [`KpItem::Penalty`] primitives
//! - Exact adjustment ratio calculation and 4 fitness classes (`0..=3`: Tight, Normal, Loose, VeryLoose)
//! - Consecutive flagged-hyphen demerits (`double_hyphen_demerits`) and adjacent fitness-delta
//!   demerits (`fitness_demerits`)
//! - TeX-style `looseness` (`-k..=+k` line-count targeting)
//! - Variable per-line widths (`LineWidthProfile`) for float wrap corridors and first-line indents
//! - Active-node list pruning (deactivation on `r < -1.0` / forced break, per-`(line, fitness)`
//!   dominance pruning, and `min_demerits + fitness_demerits` threshold pruning)
//! - Multi-pass pretolerance → tolerance → emergency-stretch → graceful overfull fallback so
//!   pathological inputs (long unbreakable tokens, ultra-narrow float corridors) never fail.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Penalty value denoting a prohibited line break (`+∞`).
pub const INF_PENALTY: f64 = 10_000.0;
/// Penalty value denoting a mandatory (forced) line break (`-∞`).
pub const NEG_INF_PENALTY: f64 = -10_000.0;
/// Large finite stretch used for TeX-style paragraph-finishing glue (`\parfillskip`).
pub const INF_STRETCH: f64 = 1.0e7;
/// Sentinel ratio when a line needs stretch/shrink with zero available elasticity.
pub const INF_RATIO: f64 = 1_000.0;
/// Maximum badness cap matching TeX's `10_000`.
pub const MAX_BADNESS: f64 = 10_000.0;

const EPS: f64 = 1e-9;

/// Atomic Knuth-Plass paragraph stream element.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum KpItem {
    /// Non-breakable content box (word, glyph cluster, inline object) of fixed `width`.
    Box { width: f64 },
    /// Stretchable/shrinkable inter-word or inter-item glue.
    /// Legal break point only when immediately preceded by a [`KpItem::Box`].
    Glue {
        width: f64,
        stretch: f64,
        shrink: f64,
    },
    /// Optional or mandatory break point with break-only `width` (e.g. hyphen width),
    /// aesthetic `penalty` (`>= INF_PENALTY` forbids break, `<= NEG_INF_PENALTY` forces break),
    /// and `flagged` marker (e.g. hyphenated break penalizing consecutive hyphens).
    Penalty {
        width: f64,
        penalty: f64,
        flagged: bool,
    },
}

impl KpItem {
    /// Construct a content [`KpItem::Box`].
    #[inline]
    pub const fn box_item(width: f64) -> Self {
        Self::Box { width }
    }

    /// Construct a [`KpItem::Glue`] with explicit natural width, stretchability, and shrinkability.
    #[inline]
    pub const fn glue(width: f64, stretch: f64, shrink: f64) -> Self {
        Self::Glue {
            width,
            stretch,
            shrink,
        }
    }

    /// Construct a [`KpItem::Penalty`].
    #[inline]
    pub const fn penalty(width: f64, penalty: f64, flagged: bool) -> Self {
        Self::Penalty {
            width,
            penalty,
            flagged,
        }
    }

    /// Construct a flagged hyphenation penalty.
    #[inline]
    pub const fn hyphen(width: f64, penalty: f64) -> Self {
        Self::Penalty {
            width,
            penalty,
            flagged: true,
        }
    }

    /// Construct a paragraph-ending finishing glue (`width = 0, stretch = INF_STRETCH, shrink = 0`).
    #[inline]
    pub const fn finishing_glue() -> Self {
        Self::Glue {
            width: 0.0,
            stretch: INF_STRETCH,
            shrink: 0.0,
        }
    }

    /// Construct a mandatory (forced) line break penalty (`penalty = -INF_PENALTY`).
    #[inline]
    pub const fn forced_break() -> Self {
        Self::Penalty {
            width: 0.0,
            penalty: NEG_INF_PENALTY,
            flagged: false,
        }
    }

    #[inline]
    pub fn is_box(&self) -> bool {
        matches!(self, Self::Box { .. })
    }

    #[inline]
    pub fn is_forced_break(&self) -> bool {
        matches!(self, Self::Penalty { penalty, .. } if *penalty <= NEG_INF_PENALTY)
    }

    #[inline]
    pub fn is_flagged_penalty(&self) -> bool {
        matches!(self, Self::Penalty { flagged: true, .. })
    }
}

/// Knuth-Plass line fitness classes `0..=3` classifying visual looseness/tightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum FitnessClass {
    /// Tight line: `r < -0.5`.
    Tight = 0,
    /// Normal line: `-0.5 <= r <= 0.5`.
    Normal = 1,
    /// Loose line: `0.5 < r <= 1.0`.
    Loose = 2,
    /// Very loose line: `r > 1.0`.
    VeryLoose = 3,
}

impl FitnessClass {
    /// Classify an adjustment ratio `r` into fitness class `0..=3`.
    #[inline]
    pub fn from_ratio(r: f64) -> Self {
        if r < -0.5 {
            Self::Tight
        } else if r <= 0.5 {
            Self::Normal
        } else if r <= 1.0 {
            Self::Loose
        } else {
            Self::VeryLoose
        }
    }

    /// Numeric class index `0..=3`.
    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Construct from numeric class index `0..=3` (clamped).
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Tight,
            1 => Self::Normal,
            2 => Self::Loose,
            _ => Self::VeryLoose,
        }
    }

    /// Absolute class delta `|self - other|`.
    #[inline]
    pub const fn delta(self, other: Self) -> u8 {
        self.as_u8().abs_diff(other.as_u8())
    }
}

/// Horizontal span for a single visual line (supporting float wrap corridors).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LineSpan {
    pub left_x: f64,
    pub width: f64,
}

impl LineSpan {
    #[inline]
    pub const fn new(left_x: f64, width: f64) -> Self {
        Self { left_x, width }
    }
}

/// Per-line available width profile supporting uniform columns, hanging/first-line indents,
/// and variable float-wrap corridors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LineWidthProfile {
    /// Constant width for every line in the paragraph.
    Uniform(f64),
    /// Distinct first-line width (e.g. first-line indent) and uniform width for subsequent lines.
    FirstIndent {
        first_line_x: f64,
        first_line_width: f64,
        rest_x: f64,
        rest_width: f64,
    },
    /// Explicit per-line widths (last entry repeats for all subsequent lines).
    Explicit(Vec<f64>),
    /// Explicit per-line `(left_x, width)` spans for wrapping around left/right floats.
    /// Last entry repeats for lines beyond the float's bottom edge.
    FloatWrap(Vec<LineSpan>),
}

impl LineWidthProfile {
    /// Available line width for 0-based `line_index`.
    #[inline]
    pub fn width_for_line(&self, line_index: usize) -> f64 {
        self.span_for_line(line_index).width
    }

    /// Available horizontal [`LineSpan`] `(left_x, width)` for 0-based `line_index`.
    pub fn span_for_line(&self, line_index: usize) -> LineSpan {
        let raw = match self {
            Self::Uniform(w) => LineSpan::new(0.0, *w),
            Self::FirstIndent {
                first_line_x,
                first_line_width,
                rest_x,
                rest_width,
            } => {
                if line_index == 0 {
                    LineSpan::new(*first_line_x, *first_line_width)
                } else {
                    LineSpan::new(*rest_x, *rest_width)
                }
            }
            Self::Explicit(widths) => {
                let w = widths
                    .get(line_index)
                    .or_else(|| widths.last())
                    .copied()
                    .unwrap_or(100.0);
                LineSpan::new(0.0, w)
            }
            Self::FloatWrap(spans) => spans
                .get(line_index)
                .or_else(|| spans.last())
                .copied()
                .unwrap_or(LineSpan::new(0.0, 100.0)),
        };
        LineSpan::new(
            if raw.left_x.is_finite() {
                raw.left_x
            } else {
                0.0
            },
            if raw.width.is_finite() && raw.width > 1.0 {
                raw.width
            } else {
                1.0
            },
        )
    }
}

/// Configuration parameters controlling Knuth-Plass optimal line breaking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KnuthPlassConfig {
    /// Strict first-pass adjustment-ratio tolerance (TeX `\pretolerance` equivalent; `<= 0` skips).
    pub pretolerance: f64,
    /// Primary adjustment-ratio tolerance (TeX `\tolerance` equivalent, default `2.0`).
    pub tolerance: f64,
    /// Extra stretch added to every line during emergency pass when primary tolerance fails.
    pub emergency_stretch: f64,
    /// Base penalty added to every line (`l` in `(l + b + p)^2`, default `10.0`).
    pub line_penalty: f64,
    /// Extra demerits for two consecutive flagged (hyphenated) line breaks (default `10_000.0`).
    pub double_hyphen_demerits: f64,
    /// Extra demerits when the penultimate line ends with a flagged break (default `5_000.0`).
    pub final_hyphen_demerits: f64,
    /// Extra demerits when adjacent lines differ by more than 1 fitness class (default `10_000.0`).
    pub fitness_demerits: f64,
    /// Desired line-count delta relative to the optimal solution (`0` = optimal, `+1` = 1 line
    /// looser, `-1` = 1 line tighter).
    pub looseness: i32,
    /// Upper cap on simultaneously live active nodes before pruning worst demerits.
    pub max_active_nodes: usize,
}

impl Default for KnuthPlassConfig {
    fn default() -> Self {
        Self {
            pretolerance: 1.0,
            tolerance: 2.0,
            emergency_stretch: 48.0,
            line_penalty: 10.0,
            double_hyphen_demerits: 10_000.0,
            final_hyphen_demerits: 5_000.0,
            fitness_demerits: 10_000.0,
            looseness: 0,
            max_active_nodes: 512,
        }
    }
}

/// Which solver pass produced the final break sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum KpPassUsed {
    /// Solved on Pass 1 within `pretolerance`.
    Pretolerance,
    /// Solved on Pass 2 within `tolerance`.
    Tolerance,
    /// Solved on Pass 3 using `emergency_stretch`.
    EmergencyStretch,
    /// Solved via graceful overfull fallback (e.g. unbreakable box wider than line width).
    OverfullFallback,
}

/// A single resolved line break emitted by the Knuth-Plass (or greedy) solver.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct KpLineBreak {
    /// 0-based line index within the paragraph.
    pub line_index: usize,
    /// First item index belonging to this line (after skipping leading glue/non-forced penalties).
    pub start_item: usize,
    /// Break item index ending this line (`items.len()` if terminated by synthetic paragraph end).
    pub break_item: usize,
    /// Horizontal span `(left_x, width)` used for this line.
    pub span: LineSpan,
    /// Natural width of items on this line (including break penalty width if breaking at a penalty).
    pub natural_width: f64,
    /// Computed Knuth-Plass adjustment ratio `r`.
    pub adjustment_ratio: f64,
    /// Line badness `min(10_000, 100 * |r|^3)`.
    pub badness: f64,
    /// Local demerits contributed by this line (including hyphen/fitness transition demerits).
    pub line_demerits: f64,
    /// Fitness class `0..=3` of this line.
    pub fitness: FitnessClass,
    /// Whether this break ended on a flagged penalty (e.g. hyphen).
    pub flagged: bool,
    /// Whether this line exceeded its target width beyond shrink capacity (`r < -1.0`).
    pub is_overfull: bool,
}

/// Complete output of [`solve_knuth_plass`] or [`break_lines_greedy`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KpSolution {
    pub lines: Vec<KpLineBreak>,
    pub total_demerits: f64,
    pub pass_used: KpPassUsed,
    /// Number of active nodes pruned/deactivated during search (diagnostic telemetry).
    pub nodes_pruned: usize,
}

/// Compute Knuth-Plass badness `min(MAX_BADNESS, 100 * |r|^3)` for an adjustment ratio `r`.
#[inline]
pub fn compute_badness(r: f64) -> f64 {
    if !r.is_finite() {
        return MAX_BADNESS;
    }
    let ar = r.abs();
    if ar >= 10.0 {
        MAX_BADNESS
    } else {
        (100.0 * ar * ar * ar).min(MAX_BADNESS)
    }
}

/// Compute local demerits for a line break transition from `(prev_fitness, prev_flagged)` to a new
/// break with `(r, penalty, flagged, is_final_line)`.
#[allow(clippy::too_many_arguments)]
pub fn compute_line_demerits(
    r: f64,
    penalty: f64,
    flagged: bool,
    prev_fitness: FitnessClass,
    prev_flagged: bool,
    is_overfull: bool,
    overflow_px: f64,
    config: &KnuthPlassConfig,
) -> (f64, f64, FitnessClass) {
    let fitness = FitnessClass::from_ratio(r);
    let badness = compute_badness(r);
    let l = config.line_penalty.max(0.0);

    let mut demerits = if is_overfull {
        // High deterministic overfull cost scaling with overflow so least-overfull break wins.
        let base = l + MAX_BADNESS;
        base * base + overflow_px.max(0.0) * 1.0e5
    } else if penalty >= 0.0 {
        let base = l + badness + penalty;
        base * base
    } else if penalty > NEG_INF_PENALTY {
        let base = l + badness;
        base * base - penalty * penalty
    } else {
        let base = l + badness;
        base * base
    };

    if prev_flagged && flagged {
        demerits += config.double_hyphen_demerits.max(0.0);
    }
    if fitness.delta(prev_fitness) > 1 {
        demerits += config.fitness_demerits.max(0.0);
    }

    (demerits, badness, fitness)
}

#[derive(Debug, Clone)]
struct PrefixSums {
    w: Vec<f64>,
    y: Vec<f64>,
    z: Vec<f64>,
}

impl PrefixSums {
    fn build(items: &[KpItem]) -> Self {
        let n = items.len();
        let mut w = Vec::with_capacity(n + 1);
        let mut y = Vec::with_capacity(n + 1);
        let mut z = Vec::with_capacity(n + 1);
        w.push(0.0);
        y.push(0.0);
        z.push(0.0);
        let (mut cw, mut cy, mut cz) = (0.0, 0.0, 0.0);
        for item in items {
            match *item {
                KpItem::Box { width } => {
                    cw += sanitize_nonneg(width);
                }
                KpItem::Glue {
                    width,
                    stretch,
                    shrink,
                } => {
                    cw += sanitize_nonneg(width);
                    cy += sanitize_nonneg(stretch);
                    cz += sanitize_nonneg(shrink);
                }
                KpItem::Penalty { .. } => {
                    // Penalty width is only added when breaking AT that penalty.
                }
            }
            w.push(cw);
            y.push(cy);
            z.push(cz);
        }
        Self { w, y, z }
    }
}

#[inline]
fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Returns `true` if item index `idx` is a legal Knuth-Plass breakpoint.
#[inline]
fn is_legal_breakpoint(items: &[KpItem], idx: usize) -> bool {
    match items[idx] {
        KpItem::Box { .. } => false,
        KpItem::Glue { .. } => idx > 0 && items[idx - 1].is_box(),
        KpItem::Penalty { penalty, .. } => penalty < INF_PENALTY,
    }
}

/// Compute the start index of the next line after breaking at `break_idx`, skipping any
/// discardable trailing glue and non-forced penalties (standard Knuth-Plass rule).
fn next_line_start_after_break(items: &[KpItem], break_idx: usize) -> usize {
    let mut k = break_idx + 1;
    while k < items.len() {
        match items[k] {
            KpItem::Box { .. } => break,
            KpItem::Penalty { penalty, .. } if penalty <= NEG_INF_PENALTY => break,
            KpItem::Glue { .. } | KpItem::Penalty { .. } => k += 1,
        }
    }
    k
}

/// Internal DP node stored in the arena so parent pointers are simple `Option<usize>` indices.
#[derive(Debug, Clone)]
struct DpNode {
    /// Break item index that created this node (`None` for the root node at start of paragraph).
    break_item: Option<usize>,
    /// Index of the first item on the NEXT line starting after this break.
    next_start_item: usize,
    /// Number of lines completed so far (`0` for root).
    line: usize,
    /// Fitness class of the line ending at this node.
    fitness: FitnessClass,
    /// Whether the break ending this node was a flagged penalty.
    flagged: bool,
    /// Cumulative prefix sums at `next_start_item`.
    after_w: f64,
    after_y: f64,
    after_z: f64,
    /// Cumulative total demerits from root to this node.
    total_demerits: f64,
    /// Diagnostics of the line ending at this node.
    line_span: LineSpan,
    natural_width: f64,
    adjustment_ratio: f64,
    badness: f64,
    line_demerits: f64,
    is_overfull: bool,
    /// Arena index of parent node.
    prev: Option<usize>,
}

/// Compute adjustment ratio `(r, actual_width, is_overfull, overflow_px)` for placing items
/// from `active` through `break_idx`.
fn compute_ratio_for_candidate(
    items: &[KpItem],
    sums: &PrefixSums,
    active: &DpNode,
    break_idx: usize,
    desired_width: f64,
    emergency_stretch: f64,
) -> (f64, f64, bool, f64) {
    let pen_w = match items[break_idx] {
        KpItem::Penalty { width, .. } => sanitize_nonneg(width),
        _ => 0.0,
    };
    let actual_w = (sums.w[break_idx] - active.after_w) + pen_w;
    let avail_stretch = (sums.y[break_idx] - active.after_y) + emergency_stretch.max(0.0);
    let avail_shrink = sums.z[break_idx] - active.after_z;

    let diff = desired_width - actual_w;
    if diff.abs() <= EPS {
        return (0.0, actual_w, false, 0.0);
    }

    if diff > 0.0 {
        let r = if avail_stretch > EPS {
            diff / avail_stretch
        } else {
            INF_RATIO
        };
        (r, actual_w, false, 0.0)
    } else {
        let over = -diff;
        if avail_shrink > EPS {
            let r = -over / avail_shrink;
            let is_overfull = r < -1.0 - EPS;
            let overflow_px = if is_overfull {
                (over - avail_shrink).max(0.0)
            } else {
                0.0
            };
            (r, actual_w, is_overfull, overflow_px)
        } else {
            (-INF_RATIO, actual_w, true, over)
        }
    }
}

struct PassOutput {
    arena: Vec<DpNode>,
    terminal_nodes: Vec<usize>,
    nodes_pruned: usize,
}

fn run_kp_pass(
    items: &[KpItem],
    sums: &PrefixSums,
    widths: &LineWidthProfile,
    config: &KnuthPlassConfig,
    threshold: f64,
    emergency_stretch: f64,
    allow_overfull: bool,
) -> PassOutput {
    let mut arena: Vec<DpNode> = Vec::with_capacity(items.len().saturating_mul(2).max(16));
    let root = DpNode {
        break_item: None,
        next_start_item: 0,
        line: 0,
        fitness: FitnessClass::Normal,
        flagged: false,
        after_w: 0.0,
        after_y: 0.0,
        after_z: 0.0,
        total_demerits: 0.0,
        line_span: LineSpan::new(0.0, 0.0),
        natural_width: 0.0,
        adjustment_ratio: 0.0,
        badness: 0.0,
        line_demerits: 0.0,
        is_overfull: false,
        prev: None,
    };
    arena.push(root);

    let mut active: Vec<usize> = vec![0];
    let mut nodes_pruned = 0usize;
    let last_idx = items.len() - 1;

    for b in 0..items.len() {
        if !is_legal_breakpoint(items, b) {
            continue;
        }
        if active.is_empty() {
            break;
        }

        let (penalty, flagged, is_forced) = match items[b] {
            KpItem::Penalty {
                penalty, flagged, ..
            } => (penalty, flagged, penalty <= NEG_INF_PENALTY),
            _ => (0.0, false, false),
        };
        let is_terminal = b == last_idx;

        // Best feasible candidate per `(next_line, fitness_class)`.
        let mut best_by_line_fit: BTreeMap<(usize, u8), DpNode> = BTreeMap::new();
        // Best overfull fallback per `next_line` (used only when `allow_overfull == true` and
        // no feasible candidate exists at this breakpoint for that line).
        let mut best_overfull: Option<DpNode> = None;

        let mut next_active: Vec<usize> = Vec::with_capacity(active.len());

        for &a_idx in &active {
            let a = &arena[a_idx];
            // Never form a line starting past `b`.
            if a.next_start_item > b {
                next_active.push(a_idx);
                continue;
            }

            let span = widths.span_for_line(a.line);
            let (r, actual_w, is_overfull, overflow_px) =
                compute_ratio_for_candidate(items, sums, a, b, span.width, emergency_stretch);

            // Standard Knuth-Plass deactivation: if line is already too wide (`r < -1.0`) or we
            // reached a mandatory break, this active node cannot extend past `b`.
            let deactivate = is_overfull || is_forced;
            if !deactivate {
                next_active.push(a_idx);
            } else {
                nodes_pruned += 1;
            }

            let feasible = (!is_overfull && r <= threshold + EPS)
                || (is_forced && !is_overfull && allow_overfull);

            if feasible {
                let (mut local_d, badness, fitness) = compute_line_demerits(
                    r, penalty, flagged, a.fitness, a.flagged, false, 0.0, config,
                );
                if is_terminal && a.flagged {
                    local_d += config.final_hyphen_demerits.max(0.0);
                }
                let total_d = a.total_demerits + local_d;
                let next_start = next_line_start_after_break(items, b);
                let next_line = a.line + 1;
                let key = (next_line, fitness.as_u8());

                let replace = match best_by_line_fit.get(&key) {
                    Some(existing) => total_d < existing.total_demerits,
                    None => true,
                };
                if replace {
                    if best_by_line_fit.contains_key(&key) {
                        nodes_pruned += 1;
                    }
                    best_by_line_fit.insert(
                        key,
                        DpNode {
                            break_item: Some(b),
                            next_start_item: next_start,
                            line: next_line,
                            fitness,
                            flagged,
                            after_w: sums.w[next_start],
                            after_y: sums.y[next_start],
                            after_z: sums.z[next_start],
                            total_demerits: total_d,
                            line_span: span,
                            natural_width: actual_w,
                            adjustment_ratio: r,
                            badness,
                            line_demerits: local_d,
                            is_overfull: false,
                            prev: Some(a_idx),
                        },
                    );
                } else {
                    nodes_pruned += 1;
                }
            } else if allow_overfull {
                let (mut local_d, badness, fitness) = compute_line_demerits(
                    r.clamp(-INF_RATIO, INF_RATIO),
                    penalty,
                    flagged,
                    a.fitness,
                    a.flagged,
                    is_overfull,
                    overflow_px,
                    config,
                );
                if is_terminal && a.flagged {
                    local_d += config.final_hyphen_demerits.max(0.0);
                }
                let total_d = a.total_demerits + local_d;
                let replace = match &best_overfull {
                    Some(existing) => total_d < existing.total_demerits,
                    None => true,
                };
                if replace {
                    let next_start = next_line_start_after_break(items, b);
                    best_overfull = Some(DpNode {
                        break_item: Some(b),
                        next_start_item: next_start,
                        line: a.line + 1,
                        fitness,
                        flagged,
                        after_w: sums.w[next_start],
                        after_y: sums.y[next_start],
                        after_z: sums.z[next_start],
                        total_demerits: total_d,
                        line_span: span,
                        natural_width: actual_w,
                        adjustment_ratio: r,
                        badness,
                        line_demerits: local_d,
                        is_overfull,
                        prev: Some(a_idx),
                    });
                }
            }
        }

        // If `best_by_line_fit` is empty and all active nodes would die (or we are at a forced
        // break in overfull fallback mode), insert the least-bad overfull/loose fallback node so
        // progress to paragraph end is guaranteed.
        if best_by_line_fit.is_empty()
            && allow_overfull
            && (next_active.is_empty() || is_forced)
            && let Some(fallback_node) = best_overfull
        {
            let key = (fallback_node.line, fallback_node.fitness.as_u8());
            best_by_line_fit.insert(key, fallback_node);
        }

        // Per-line fitness-delta dominance pruning: for a given `next_line`, any fitness class
        // whose `total_demerits > min_line_demerits + fitness_demerits` can never beat the best
        // node of the same line number even after paying a fitness-transition penalty.
        let mut min_per_line: BTreeMap<usize, f64> = BTreeMap::new();
        for (&(line_num, _), node) in &best_by_line_fit {
            min_per_line
                .entry(line_num)
                .and_modify(|m| {
                    if node.total_demerits < *m {
                        *m = node.total_demerits;
                    }
                })
                .or_insert(node.total_demerits);
        }

        let fitness_bound = config.fitness_demerits.max(0.0);
        for ((line_num, _), node) in best_by_line_fit {
            let line_min = min_per_line[&line_num];
            if node.total_demerits <= line_min + fitness_bound + EPS {
                let idx = arena.len();
                arena.push(node);
                next_active.push(idx);
            } else {
                nodes_pruned += 1;
            }
        }

        // Bound active list size if configured (keeping lowest total-demerit nodes).
        let cap = config.max_active_nodes.max(16);
        if next_active.len() > cap && !is_terminal {
            next_active.sort_by(|&i, &j| {
                arena[i]
                    .total_demerits
                    .total_cmp(&arena[j].total_demerits)
                    .then_with(|| arena[i].line.cmp(&arena[j].line))
            });
            nodes_pruned += next_active.len() - cap;
            next_active.truncate(cap);
        }

        active = next_active;
    }

    let terminal_nodes: Vec<usize> = active
        .into_iter()
        .filter(|&idx| arena[idx].break_item == Some(last_idx))
        .collect();

    PassOutput {
        arena,
        terminal_nodes,
        nodes_pruned,
    }
}

/// Choose the optimal terminal node respecting `config.looseness`.
fn select_terminal_node(
    arena: &[DpNode],
    terminal_nodes: &[usize],
    looseness: i32,
) -> Option<usize> {
    if terminal_nodes.is_empty() {
        return None;
    }

    // First find the globally optimal node (minimum total demerits).
    let best_idx = *terminal_nodes.iter().min_by(|&&a, &&b| {
        arena[a]
            .total_demerits
            .total_cmp(&arena[b].total_demerits)
            .then_with(|| arena[a].line.cmp(&arena[b].line))
    })?;

    if looseness == 0 {
        return Some(best_idx);
    }

    let opt_lines = arena[best_idx].line as isize;
    let target_lines = (opt_lines + looseness as isize).max(1) as usize;

    // Pick the terminal node whose line count is closest to `target_lines` (preferring movement
    // in the requested direction of `looseness`), breaking ties by minimum total demerits.
    terminal_nodes.iter().copied().min_by(|&a, &b| {
        let la = arena[a].line;
        let lb = arena[b].line;
        let dir_ok_a = if looseness > 0 {
            la >= arena[best_idx].line
        } else {
            la <= arena[best_idx].line
        };
        let dir_ok_b = if looseness > 0 {
            lb >= arena[best_idx].line
        } else {
            lb <= arena[best_idx].line
        };
        dir_ok_b
            .cmp(&dir_ok_a)
            .then_with(|| la.abs_diff(target_lines).cmp(&lb.abs_diff(target_lines)))
            .then_with(|| arena[a].total_demerits.total_cmp(&arena[b].total_demerits))
    })
}

fn reconstruct_solution(
    arena: &[DpNode],
    terminal_idx: usize,
    orig_len: usize,
    pass_used: KpPassUsed,
    nodes_pruned: usize,
) -> KpSolution {
    let mut chain = Vec::new();
    let mut cur = Some(terminal_idx);
    while let Some(idx) = cur {
        let node = &arena[idx];
        if node.break_item.is_some() {
            chain.push(idx);
        }
        cur = node.prev;
    }
    chain.reverse();

    let mut lines = Vec::with_capacity(chain.len());
    for (line_index, &idx) in chain.iter().enumerate() {
        let node = &arena[idx];
        let start_item = match node.prev {
            Some(p) => arena[p].next_start_item.min(orig_len),
            None => 0,
        };
        let break_item = node.break_item.unwrap_or(orig_len).min(orig_len);
        lines.push(KpLineBreak {
            line_index,
            start_item,
            break_item,
            span: node.line_span,
            natural_width: node.natural_width,
            adjustment_ratio: node.adjustment_ratio,
            badness: node.badness,
            line_demerits: node.line_demerits,
            fitness: node.fitness,
            flagged: node.flagged,
            is_overfull: node.is_overfull,
        });
    }

    KpSolution {
        lines,
        total_demerits: arena[terminal_idx].total_demerits,
        pass_used,
        nodes_pruned,
    }
}

/// Solve optimal total-fit Knuth-Plass paragraph line breaking over `items`.
///
/// Automatically appends TeX-style finishing glue + forced break if `items` does not already end
/// with a forced break, and cascades gracefully through:
/// 1. `pretolerance` pass (when `config.pretolerance > 0.0`)
/// 2. `tolerance` pass
/// 3. `emergency_stretch` pass
/// 4. Overfull-safe fallback pass (guaranteeing a complete solution even when an unbreakable box
///    exceeds the target line width).
pub fn solve_knuth_plass(
    items: &[KpItem],
    widths: &LineWidthProfile,
    config: &KnuthPlassConfig,
) -> KpSolution {
    if items.is_empty() {
        return KpSolution {
            lines: Vec::new(),
            total_demerits: 0.0,
            pass_used: KpPassUsed::Pretolerance,
            nodes_pruned: 0,
        };
    }

    // Ensure the stream terminates with a mandatory break so the DP always has a well-defined sink.
    let owned_buf;
    let stream: &[KpItem] = if items.last().is_some_and(KpItem::is_forced_break) {
        items
    } else {
        let mut buf = Vec::with_capacity(items.len() + 2);
        buf.extend_from_slice(items);
        buf.push(KpItem::finishing_glue());
        buf.push(KpItem::forced_break());
        owned_buf = buf;
        &owned_buf
    };

    let sums = PrefixSums::build(stream);
    let mut total_pruned = 0usize;

    // Pass 1: Pretolerance (tight pass).
    if config.pretolerance > 0.0 && config.looseness == 0 {
        let out = run_kp_pass(
            stream,
            &sums,
            widths,
            config,
            config.pretolerance,
            0.0,
            false,
        );
        total_pruned += out.nodes_pruned;
        if let Some(term) = select_terminal_node(&out.arena, &out.terminal_nodes, 0) {
            return reconstruct_solution(
                &out.arena,
                term,
                items.len(),
                KpPassUsed::Pretolerance,
                total_pruned,
            );
        }
    }

    // Pass 2: Primary tolerance.
    let tol = config.tolerance.max(config.pretolerance).max(0.5);
    {
        let out = run_kp_pass(stream, &sums, widths, config, tol, 0.0, false);
        total_pruned += out.nodes_pruned;
        if let Some(term) = select_terminal_node(&out.arena, &out.terminal_nodes, config.looseness)
        {
            return reconstruct_solution(
                &out.arena,
                term,
                items.len(),
                KpPassUsed::Tolerance,
                total_pruned,
            );
        }
    }

    // Pass 3: Emergency stretch (expands stretchability to eliminate underfull dead ends).
    let emergency = config
        .emergency_stretch
        .max(widths.width_for_line(0) * 0.5)
        .max(24.0);
    {
        let out = run_kp_pass(
            stream,
            &sums,
            widths,
            config,
            tol.max(10.0),
            emergency,
            false,
        );
        total_pruned += out.nodes_pruned;
        if let Some(term) = select_terminal_node(&out.arena, &out.terminal_nodes, config.looseness)
        {
            return reconstruct_solution(
                &out.arena,
                term,
                items.len(),
                KpPassUsed::EmergencyStretch,
                total_pruned,
            );
        }
    }

    // Pass 4: Graceful overfull fallback (handles unbreakable boxes wider than line width).
    let out = run_kp_pass(
        stream,
        &sums,
        widths,
        config,
        INF_RATIO,
        emergency * 4.0,
        true,
    );
    total_pruned += out.nodes_pruned;
    if let Some(term) = select_terminal_node(&out.arena, &out.terminal_nodes, config.looseness) {
        return reconstruct_solution(
            &out.arena,
            term,
            items.len(),
            KpPassUsed::OverfullFallback,
            total_pruned,
        );
    }

    // Final safety guard (unreachable for any non-empty stream ending in a forced break).
    break_lines_greedy(items, widths, config)
}

/// First-fit greedy line breaker scored using the EXACT same Knuth-Plass demerit model.
///
/// Useful both as a fast baseline and for verifying that [`solve_knuth_plass`] achieves strictly
/// lower total demerits on non-trivial paragraphs.
pub fn break_lines_greedy(
    items: &[KpItem],
    widths: &LineWidthProfile,
    config: &KnuthPlassConfig,
) -> KpSolution {
    if items.is_empty() {
        return KpSolution {
            lines: Vec::new(),
            total_demerits: 0.0,
            pass_used: KpPassUsed::OverfullFallback,
            nodes_pruned: 0,
        };
    }

    let owned_buf;
    let stream: &[KpItem] = if items.last().is_some_and(KpItem::is_forced_break) {
        items
    } else {
        let mut buf = Vec::with_capacity(items.len() + 2);
        buf.extend_from_slice(items);
        buf.push(KpItem::finishing_glue());
        buf.push(KpItem::forced_break());
        owned_buf = buf;
        &owned_buf
    };

    let sums = PrefixSums::build(stream);
    let last_idx = stream.len() - 1;
    let mut lines = Vec::new();
    let mut start_idx = 0usize;
    let mut prev_fitness = FitnessClass::Normal;
    let mut prev_flagged = false;
    let mut total_demerits = 0.0;

    while start_idx <= last_idx {
        let line_idx = lines.len();
        let span = widths.span_for_line(line_idx);
        let dummy_active = DpNode {
            break_item: None,
            next_start_item: start_idx,
            line: line_idx,
            fitness: prev_fitness,
            flagged: prev_flagged,
            after_w: sums.w[start_idx],
            after_y: sums.y[start_idx],
            after_z: sums.z[start_idx],
            total_demerits,
            line_span: span,
            natural_width: 0.0,
            adjustment_ratio: 0.0,
            badness: 0.0,
            line_demerits: 0.0,
            is_overfull: false,
            prev: None,
        };

        // Pick the furthest legal breakpoint whose content fits within `span.width` (using shrink
        // if needed, i.e. `r >= -1.0`), stopping immediately at any forced break.
        let mut best_fit: Option<usize> = None;
        let mut first_legal: Option<usize> = None;

        for b in start_idx..=last_idx {
            if !is_legal_breakpoint(stream, b) {
                continue;
            }
            if first_legal.is_none() {
                first_legal = Some(b);
            }
            let (_r, _actual, is_overfull, _over) =
                compute_ratio_for_candidate(stream, &sums, &dummy_active, b, span.width, 0.0);
            let is_forced = stream[b].is_forced_break();
            if !is_overfull {
                best_fit = Some(b);
                if is_forced {
                    break;
                }
            } else {
                // First overfull break encountered: stop scanning further right.
                break;
            }
        }

        let chosen = best_fit.or(first_legal).unwrap_or(last_idx);
        let (r, actual_w, is_overfull, overflow_px) =
            compute_ratio_for_candidate(stream, &sums, &dummy_active, chosen, span.width, 0.0);
        let (penalty, flagged) = match stream[chosen] {
            KpItem::Penalty {
                penalty, flagged, ..
            } => (penalty, flagged),
            _ => (0.0, false),
        };
        let (mut local_d, badness, fitness) = compute_line_demerits(
            r,
            penalty,
            flagged,
            prev_fitness,
            prev_flagged,
            is_overfull,
            overflow_px,
            config,
        );
        if chosen == last_idx && prev_flagged {
            local_d += config.final_hyphen_demerits.max(0.0);
        }
        total_demerits += local_d;

        lines.push(KpLineBreak {
            line_index: line_idx,
            start_item: start_idx.min(items.len()),
            break_item: chosen.min(items.len()),
            span,
            natural_width: actual_w,
            adjustment_ratio: r,
            badness,
            line_demerits: local_d,
            fitness,
            flagged,
            is_overfull,
        });

        prev_fitness = fitness;
        prev_flagged = flagged;

        let next_start = next_line_start_after_break(stream, chosen);
        if next_start <= start_idx || chosen == last_idx {
            break;
        }
        start_idx = next_start;
    }

    KpSolution {
        lines,
        total_demerits,
        pass_used: KpPassUsed::Tolerance,
        nodes_pruned: 0,
    }
}

/// Convenience builder converting a sequence of word widths into a standard Knuth-Plass item stream
/// terminated by finishing glue and a forced break.
pub fn items_from_word_widths(
    word_widths: &[f64],
    space_width: f64,
    space_stretch: f64,
    space_shrink: f64,
) -> Vec<KpItem> {
    if word_widths.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::with_capacity(word_widths.len() * 2 + 1);
    for (i, &w) in word_widths.iter().enumerate() {
        if i > 0 {
            items.push(KpItem::glue(space_width, space_stretch, space_shrink));
        }
        items.push(KpItem::box_item(w));
    }
    items.push(KpItem::finishing_glue());
    items.push(KpItem::forced_break());
    items
}

/// Convenience builder for words with optional intra-word hyphenation syllable widths.
pub fn items_from_hyphenated_words(
    words: &[&[f64]],
    space_width: f64,
    space_stretch: f64,
    space_shrink: f64,
    hyphen_width: f64,
    hyphen_penalty: f64,
) -> Vec<KpItem> {
    if words.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    for (wi, syllables) in words.iter().enumerate() {
        if wi > 0 {
            items.push(KpItem::glue(space_width, space_stretch, space_shrink));
        }
        for (si, &sw) in syllables.iter().enumerate() {
            if si > 0 {
                items.push(KpItem::hyphen(hyphen_width, hyphen_penalty));
            }
            items.push(KpItem::box_item(sw));
        }
    }
    items.push(KpItem::finishing_glue());
    items.push(KpItem::forced_break());
    items
}

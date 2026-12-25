//! Constrained Quadratic / Active-Set Table Column-Width Optimizer.
//!
//! Solves table column widths subject to:
//! - Arbitrary overlapping `col_span` hard lower bounds (`sum_{j in span} w_j + g >= min_span`)
//!   and soft preferred targets (`sum_{j in span} w_j + g >= preferred_span`), plus optional hard
//!   upper caps (`sum_{j in span} w_j + g <= max_span`).
//! - Mixed track specifications: `Fixed(f64)`, `Percent(f64)`, `Auto`, `MinContent`, `MaxContent`,
//!   `MinMax(a, b)`, and `Fr(f64)`.
//! - Exact CSS Tables Level 3 + Hancom proportional slack distribution across track classes.
//! - Zero-width collapse guards protecting non-hidden columns under tight containers or
//!   over-allocated percentages (`sum(percent) > 100%`).
//! - Primal-dual Active-Set QP solver with regularized LDL^T factorization, KKT residual
//!   verification, and bounded Dykstra alternating-projection fallback.
//! - Deterministic integer `HWPUNIT` rounding preserving exact total table width via
//!   Largest-Remainder (Hamilton) or Bresenham cumulative error diffusion, with post-rounding
//!   multi-span minimum preservation.

use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};

const SOLVER_EPS: f64 = 1e-7;
const CHOLESKY_EPS: f64 = 1e-11;
const DEFAULT_MIN_COL_WIDTH_PX: f64 = 8.0;
const DEFAULT_MAX_COL_WIDTH_PX: f64 = 1_000_000.0;

/// Column track sizing specification supporting CSS Tables Level 3, CSS Grid `fr`,
/// and Hancom explicit/auto column declarations.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ColTrackSpec {
    /// Explicit fixed pixel width (`px`).
    Fixed(f64),
    /// Percentage of the available table width (`0.0..=100.0`, though >100% is handled gracefully).
    Percent(f64),
    /// Automatic sizing bounded by `[min_content, max_content]` with proportional slack share.
    #[default]
    Auto,
    /// Shrink-wrap to the column's minimum intrinsic content width.
    MinContent,
    /// Expand to the column's maximum intrinsic content width when budget permits.
    MaxContent,
    /// Clamped intrinsic sizing with explicit minimum and maximum bounds `(min_px, max_px)`.
    MinMax(f64, f64),
    /// Flexible fractional track sharing leftover free space proportionally to weight `fr`.
    Fr(f64),
}

impl ColTrackSpec {
    /// Construct a `Fixed` track from a Hancom [`HwpUnit`] width.
    #[inline]
    pub fn fixed_hwp(unit: HwpUnit) -> Self {
        Self::Fixed(unit.to_px().max(0.0))
    }

    /// Construct a normalized `MinMax(a, b)` ensuring `a <= b` and non-negativity.
    #[inline]
    pub fn min_max(a: f64, b: f64) -> Self {
        let lo = sanitize_non_neg(a);
        let hi = sanitize_non_neg(b).max(lo);
        Self::MinMax(lo, hi)
    }

    /// Construct a sanitized `Fr` track with strictly non-negative weight.
    #[inline]
    pub fn fr(weight: f64) -> Self {
        Self::Fr(sanitize_non_neg(weight))
    }

    /// Return `true` if this track represents a flexible `Fr` track.
    #[inline]
    pub const fn is_fr(self) -> bool {
        matches!(self, Self::Fr(_))
    }

    /// Return `true` if this track is percentage-based.
    #[inline]
    pub const fn is_percent(self) -> bool {
        matches!(self, Self::Percent(_))
    }

    /// Return `true` if this track has an explicit fixed pixel target.
    #[inline]
    pub const fn is_fixed(self) -> bool {
        matches!(self, Self::Fixed(_))
    }

    /// Priority class rank used by CSS Tables Level 3 slack distribution
    /// (lower number = absorbs free space or yields flexibility earlier depending on direction).
    #[inline]
    pub const fn track_class_rank(self) -> u8 {
        match self {
            Self::Fr(_) => 0,
            Self::Auto => 1,
            Self::MaxContent => 2,
            Self::MinMax(_, _) => 3,
            Self::MinContent => 4,
            Self::Percent(_) => 5,
            Self::Fixed(_) => 6,
        }
    }
}

/// Per-column intrinsic content measurements and optional hard bounds.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnIntrinsicBounds {
    /// Minimum unbreakable content width (longest unbreakable word / glyph + padding) in `px`.
    pub min_content_px: f64,
    /// Preferred single-line content width without soft wraps in `px`.
    pub max_content_px: f64,
    /// Optional explicit preferred target override (e.g., from legacy HWP cell width hint) in `px`.
    pub preferred_px: Option<f64>,
    /// Optional explicit hard lower floor in `px`.
    pub hard_min_px: Option<f64>,
    /// Optional explicit hard upper ceiling in `px`.
    pub hard_max_px: Option<f64>,
    /// Relative quadratic stiffness weight (`> 0`); larger weight resists deviation from target.
    pub stiffness: f64,
    /// True if column is explicitly collapsed/hidden (exempt from zero-width rescue).
    pub hidden: bool,
}

impl ColumnIntrinsicBounds {
    /// Create intrinsic bounds from `(min_content_px, max_content_px)`.
    pub fn new(min_content_px: f64, max_content_px: f64) -> Self {
        let lo = sanitize_non_neg(min_content_px);
        let hi = sanitize_non_neg(max_content_px).max(lo);
        Self {
            min_content_px: lo,
            max_content_px: hi,
            preferred_px: None,
            hard_min_px: None,
            hard_max_px: None,
            stiffness: 1.0,
            hidden: false,
        }
    }

    /// Attach a hard minimum width in pixels.
    pub fn with_hard_min(mut self, min_px: f64) -> Self {
        self.hard_min_px = Some(sanitize_non_neg(min_px));
        self
    }

    /// Attach a hard maximum width in pixels.
    pub fn with_hard_max(mut self, max_px: f64) -> Self {
        self.hard_max_px = Some(sanitize_non_neg(max_px));
        self
    }

    /// Attach a quadratic stiffness weight.
    pub fn with_stiffness(mut self, stiffness: f64) -> Self {
        self.stiffness = if stiffness.is_finite() && stiffness > 0.0 {
            stiffness
        } else {
            1.0
        };
        self
    }
}

/// Multi-column `col_span` width constraint covering contiguous columns `[start_col, start_col + col_span)`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanWidthConstraint {
    /// Stable identifier (typically cell index or synthetic constraint index).
    pub id: usize,
    /// Starting 0-based column index.
    pub start_col: usize,
    /// Number of spanned columns (`>= 1`).
    pub col_span: usize,
    /// Hard minimum total width of the spanned columns (including internal cell spacing) in `px`.
    pub min_span_px: f64,
    /// Soft preferred total width target (e.g., max-content of spanning cell) in `px`.
    pub preferred_span_px: f64,
    /// Optional hard upper cap on spanned total width in `px`.
    pub max_span_px: Option<f64>,
    /// Soft penalty weight for falling short of `preferred_span_px`.
    pub soft_weight: f64,
}

impl SpanWidthConstraint {
    /// Construct a span constraint with hard `min_span_px` and soft `preferred_span_px`.
    pub fn new(
        id: usize,
        start_col: usize,
        col_span: usize,
        min_span_px: f64,
        preferred_span_px: f64,
    ) -> Self {
        let min_v = sanitize_non_neg(min_span_px);
        let pref_v = sanitize_non_neg(preferred_span_px).max(min_v);
        Self {
            id,
            start_col,
            col_span: col_span.max(1),
            min_span_px: min_v,
            preferred_span_px: pref_v,
            max_span_px: None,
            soft_weight: 1.0,
        }
    }

    /// Exclusive end column index clamped to `ncols`.
    #[inline]
    pub fn end_col(&self, ncols: usize) -> usize {
        self.start_col
            .saturating_add(self.col_span.max(1))
            .min(ncols)
    }

    /// Attach an optional hard upper bound on the spanned columns.
    pub fn with_max_span(mut self, max_px: f64) -> Self {
        self.max_span_px = Some(sanitize_non_neg(max_px));
        self
    }

    /// Attach a custom quadratic weight for the soft preferred target.
    pub fn with_soft_weight(mut self, weight: f64) -> Self {
        self.soft_weight = if weight.is_finite() && weight > 0.0 {
            weight
        } else {
            1.0
        };
        self
    }
}

/// Zero-width collapse prevention policy for tight containers or excessive percentage sums.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ZeroWidthGuardPolicy {
    /// Enforce `w_j >= min_col_width_px` strictly on every non-hidden column, even if overflowing.
    #[default]
    StrictFloor,
    /// Enforce `min_col_width_px`, shrinking wider columns proportionally to keep exact container width.
    ProportionalRescue,
    /// Allow explicit `Fixed(0.0)` or `Percent(0.0)` columns to stay zero while guarding `Auto`/`Fr`.
    PreserveExplicitZero,
}

/// Policy when declared `Percent` columns sum to more than `100%`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PercentOverflowPolicy {
    /// CSS Tables Level 3 clamping: walk left-to-right and cap each column's percentage to remaining `100%`.
    #[default]
    ClampLeftToRight,
    /// Proportionally normalize all percentages so their sum equals `100%` (reserving room for non-percent columns if configured).
    ProportionalRescale,
    /// Allow raw percentages to overflow the container width.
    AllowOverflow,
}

/// Slack distribution algorithm controlling how excess or deficit width is allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SlackDistributionPolicy {
    /// Strict CSS Tables Level 3 bucketed distribution (`Fr` -> `Auto`/`MaxContent` -> `Percent` -> `Fixed`).
    CssTablesLevel3,
    /// Hancom Word proportional scaling across all non-locked columns.
    HancomProportional,
    /// Hybrid CSS Tables 3 + Hancom proportional slack distribution (recommended default).
    #[default]
    HybridCssHancom,
}

/// Integer `HWPUNIT` rounding mode preserving exact total table width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RoundingStrategy {
    /// Largest-Remainder (Hamilton / Hare-Niemeyer) allocation guaranteeing exact total sum
    /// and minimizing maximum single-column rounding error (`< 1 HWPUNIT`).
    #[default]
    LargestRemainder,
    /// Bresenham / cumulative error-diffusion rounding guaranteeing exact total sum
    /// and bounding cumulative column X-offset drift to `<= 0.5 HWPUNIT`.
    BresenhamErrorDiffusion,
}

/// Solver configuration controlling track sizing, QP tolerances, guards, and HWPUNIT rounding.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConstrainedColConfig {
    /// Available container width budget for the entire table (including cell spacing) in `px`.
    pub container_width_px: f64,
    /// Hancom cell spacing half-gutter in `px` (total spacing overhead = `2 * cell_spacing_px * ncols`).
    pub cell_spacing_px: f64,
    /// Minimum safe pixel width for non-hidden columns under zero-width collapse guards.
    pub min_col_width_px: f64,
    /// Zero-width collapse guard policy.
    pub zero_width_guard: ZeroWidthGuardPolicy,
    /// Policy when `Percent` tracks sum above `100%`.
    pub percent_overflow_policy: PercentOverflowPolicy,
    /// Slack distribution policy when allocating surplus/deficit space.
    pub slack_policy: SlackDistributionPolicy,
    /// Deterministic integer `HWPUNIT` rounding algorithm.
    pub rounding_strategy: RoundingStrategy,
    /// When `true`, bind `sum(w_j) == container_width - spacing` whenever feasible.
    pub fit_exact_container: bool,
    /// Maximum primal-dual active-set QP iterations before invoking Dykstra fallback.
    pub max_active_set_iters: usize,
    /// Maximum Dykstra alternating-projection iterations for fallback feasibility repair.
    pub max_dykstra_iters: usize,
    /// KKT primal/dual optimality tolerance in pixels.
    pub kkt_tolerance: f64,
    /// When `true`, post-check integer `HWPUNIT` widths against hard span minimums and repair 1-unit dips.
    pub enforce_span_min_after_rounding: bool,
}

impl Default for ConstrainedColConfig {
    fn default() -> Self {
        Self {
            container_width_px: 520.0,
            cell_spacing_px: 0.0,
            min_col_width_px: DEFAULT_MIN_COL_WIDTH_PX,
            zero_width_guard: ZeroWidthGuardPolicy::ProportionalRescue,
            percent_overflow_policy: PercentOverflowPolicy::ClampLeftToRight,
            slack_policy: SlackDistributionPolicy::HybridCssHancom,
            rounding_strategy: RoundingStrategy::LargestRemainder,
            fit_exact_container: true,
            max_active_set_iters: 64,
            max_dykstra_iters: 128,
            kkt_tolerance: 1e-6,
            enforce_span_min_after_rounding: true,
        }
    }
}

/// Complete input bundle for [`solve_constrained_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSolveInput {
    pub tracks: Vec<ColTrackSpec>,
    pub intrinsics: Vec<ColumnIntrinsicBounds>,
    pub spans: Vec<SpanWidthConstraint>,
    pub config: ConstrainedColConfig,
}

impl ColumnSolveInput {
    /// Construct an input with default intrinsics for `tracks` and given `container_width_px`.
    pub fn from_tracks(tracks: Vec<ColTrackSpec>, container_width_px: f64) -> Self {
        let intrinsics = vec![ColumnIntrinsicBounds::default(); tracks.len()];
        Self {
            tracks,
            intrinsics,
            spans: Vec::new(),
            config: ConstrainedColConfig {
                container_width_px,
                ..ConstrainedColConfig::default()
            },
        }
    }
}

/// Per-column resolved track summary explaining bounds, target, and final width.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveTrackSummary {
    pub col_index: usize,
    pub spec: ColTrackSpec,
    pub lower_bound_px: f64,
    pub upper_bound_px: f64,
    pub target_px: f64,
    pub solved_px: f64,
    pub solved_hwp: HwpUnit,
    pub stiffness: f64,
    pub lower_bound_active: bool,
    pub upper_bound_active: bool,
    pub rescued_from_collapse: bool,
}

/// Satisfaction report for a single [`SpanWidthConstraint`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpanConstraintStatus {
    pub id: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub min_span_px: f64,
    pub preferred_span_px: f64,
    pub max_span_px: Option<f64>,
    pub solved_span_px: f64,
    pub slack_px: f64,
    pub is_binding: bool,
    pub violated_by_px: f64,
}

/// KKT optimality and convergence telemetry for the Active-Set / Dykstra QP solver.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KktResiduals {
    pub primal_feasibility_err: f64,
    pub dual_feasibility_err: f64,
    pub complementarity_err: f64,
    pub objective_value: f64,
    pub converged: bool,
    pub active_set_iterations: usize,
    pub dykstra_iterations: usize,
    pub active_span_count: usize,
    pub active_lower_bounds: usize,
    pub active_upper_bounds: usize,
}

/// Deterministic integer `HWPUNIT` column widths preserving exact total table width.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoundedHwpWidths {
    pub col_widths_hwp: Vec<HwpUnit>,
    pub col_xs_hwp: Vec<HwpUnit>,
    pub cell_spacing_hwp: HwpUnit,
    pub total_table_width_hwp: HwpUnit,
    pub target_total_hwp: HwpUnit,
    pub exact_sum_preserved: bool,
    pub max_single_col_rounding_err_hwp: f64,
    pub max_cumulative_drift_hwp: f64,
    pub span_repairs_applied: usize,
    pub strategy: RoundingStrategy,
}

/// Full output produced by [`solve_constrained_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConstrainedColResult {
    pub col_widths_px: Vec<f64>,
    pub col_xs_px: Vec<f64>,
    pub total_width_px: f64,
    pub content_budget_px: f64,
    pub spacing_overhead_px: f64,
    pub overflow_px: f64,
    pub hwp_widths: RoundedHwpWidths,
    pub span_reports: Vec<SpanConstraintStatus>,
    pub kkt: KktResiduals,
    pub rescued_columns: Vec<usize>,
    pub effective_tracks: Vec<EffectiveTrackSummary>,
}

/// Normalized linear inequality constraint `sum_{j in start..end} sign * w_j >= rhs`.
#[derive(Debug, Clone, Copy)]
struct SpanIneq {
    start: usize,
    end: usize,
    /// `+1.0` for lower bound `sum w_j >= rhs`, `-1.0` for upper bound `-sum w_j >= -cap`.
    sign: f64,
    rhs: f64,
    is_upper: bool,
}

/// Internal per-column quadratic model: `0.5 * alpha_j * (w_j - target_j)^2` with `[lo_j, hi_j]`.
#[derive(Debug, Clone, Copy)]
struct ColModel {
    spec: ColTrackSpec,
    lo: f64,
    hi: f64,
    target: f64,
    alpha: f64,
    max_content: f64,
    hidden: bool,
    rescued: bool,
}

#[inline]
fn sanitize_non_neg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Compute effective per-column percentages after applying [`PercentOverflowPolicy`].
fn resolve_percent_shares(
    tracks: &[ColTrackSpec],
    policy: PercentOverflowPolicy,
) -> Vec<Option<f64>> {
    let mut raw: Vec<Option<f64>> = tracks
        .iter()
        .map(|t| match *t {
            ColTrackSpec::Percent(p) => Some(sanitize_non_neg(p)),
            _ => None,
        })
        .collect();

    let total_pct: f64 = raw.iter().flatten().sum();
    if total_pct <= 100.0 + SOLVER_EPS {
        return raw;
    }

    match policy {
        PercentOverflowPolicy::AllowOverflow => raw,
        PercentOverflowPolicy::ProportionalRescale => {
            let scale = 100.0 / total_pct;
            for p in raw.iter_mut().flatten() {
                *p *= scale;
            }
            raw
        }
        PercentOverflowPolicy::ClampLeftToRight => {
            let mut remaining = 100.0;
            for p in raw.iter_mut().flatten() {
                let take = (*p).min(remaining).max(0.0);
                *p = take;
                remaining = (remaining - take).max(0.0);
            }
            raw
        }
    }
}

/// Build the initial per-column quadratic model (`[lo, hi]`, `target`, `alpha`) from track specs,
/// intrinsic bounds, container budget, and zero-width collapse guard policy.
fn build_column_models(
    tracks: &[ColTrackSpec],
    intrinsics: &[ColumnIntrinsicBounds],
    content_budget_px: f64,
    config: &ConstrainedColConfig,
) -> Vec<ColModel> {
    let ncols = tracks.len();
    let pct_shares = resolve_percent_shares(tracks, config.percent_overflow_policy);
    let min_guard = sanitize_non_neg(config.min_col_width_px).max(1.0);

    let mut models = Vec::with_capacity(ncols);
    for col in 0..ncols {
        let spec = tracks[col];
        let intr = intrinsics.get(col).copied().unwrap_or_default();
        let min_c = sanitize_non_neg(intr.min_content_px);
        let max_c = sanitize_non_neg(intr.max_content_px).max(min_c);
        let base_stiff = if intr.stiffness.is_finite() && intr.stiffness > 0.0 {
            intr.stiffness
        } else {
            1.0
        };

        if intr.hidden {
            models.push(ColModel {
                spec,
                lo: 0.0,
                hi: 0.0,
                target: 0.0,
                alpha: 100.0,
                max_content: 0.0,
                hidden: true,
                rescued: false,
            });
            continue;
        }

        let explicit_zero = matches!(spec, ColTrackSpec::Fixed(v) if v <= SOLVER_EPS)
            || matches!(spec, ColTrackSpec::Percent(p) if p <= SOLVER_EPS);

        let guard_floor = match config.zero_width_guard {
            ZeroWidthGuardPolicy::StrictFloor | ZeroWidthGuardPolicy::ProportionalRescue => {
                min_guard
            }
            ZeroWidthGuardPolicy::PreserveExplicitZero => {
                if explicit_zero {
                    0.0
                } else {
                    min_guard
                }
            }
        };

        let (mut lo, mut hi, mut target, track_stiff) = match spec {
            ColTrackSpec::Fixed(w) => {
                let fw = sanitize_non_neg(w);
                let eff = fw.max(guard_floor);
                let lo_v = eff.max(min_c.min(eff));
                let hi_v = if config.slack_policy == SlackDistributionPolicy::HancomProportional {
                    DEFAULT_MAX_COL_WIDTH_PX
                } else {
                    (eff * 1.5).max(eff + 100.0).max(max_c)
                };
                (lo_v, hi_v, eff, 12.0)
            }
            ColTrackSpec::Percent(_) => {
                let pct = pct_shares[col].unwrap_or(0.0);
                let pw = (content_budget_px * (pct / 100.0)).max(guard_floor);
                let lo_v = min_c.max(guard_floor).min(pw.max(min_c.max(guard_floor)));
                let hi_v = DEFAULT_MAX_COL_WIDTH_PX;
                (lo_v, hi_v, pw.max(lo_v), 6.0)
            }
            ColTrackSpec::Auto => {
                let lo_v = min_c.max(guard_floor);
                let pref = intr
                    .preferred_px
                    .map(sanitize_non_neg)
                    .unwrap_or_else(|| if max_c > lo_v { max_c } else { lo_v });
                (lo_v, DEFAULT_MAX_COL_WIDTH_PX, pref.max(lo_v), 1.5)
            }
            ColTrackSpec::MinContent => {
                let lo_v = min_c.max(guard_floor);
                let hi_v = (lo_v + 1e-4).max(lo_v);
                (lo_v, hi_v.max(lo_v), lo_v, 10.0)
            }
            ColTrackSpec::MaxContent => {
                let lo_v = min_c.max(guard_floor);
                let target_v = max_c.max(lo_v);
                (lo_v, DEFAULT_MAX_COL_WIDTH_PX, target_v, 4.0)
            }
            ColTrackSpec::MinMax(a, b) => {
                let a_clean = sanitize_non_neg(a);
                let b_clean = sanitize_non_neg(b).max(a_clean);
                let lo_v = a_clean.max(guard_floor);
                let hi_v = b_clean.max(lo_v);
                let pref = intr
                    .preferred_px
                    .map(sanitize_non_neg)
                    .unwrap_or(max_c)
                    .clamp(lo_v, hi_v);
                (lo_v, hi_v, pref, 2.5)
            }
            ColTrackSpec::Fr(weight) => {
                let lo_v = min_c.max(guard_floor);
                let w_clean = sanitize_non_neg(weight).max(1e-3);
                // Fr targets are refined in the dedicated fr-track solver pass below.
                (
                    lo_v,
                    DEFAULT_MAX_COL_WIDTH_PX,
                    lo_v,
                    (0.5 / w_clean).clamp(0.05, 4.0),
                )
            }
        };

        if let Some(hmin) = intr.hard_min_px {
            let hmin_clean = sanitize_non_neg(hmin);
            lo = lo.max(hmin_clean);
        }
        if let Some(hmax) = intr.hard_max_px {
            let hmax_clean = sanitize_non_neg(hmax);
            hi = hi.min(hmax_clean).max(lo);
        } else {
            hi = hi.max(lo);
        }

        let rescued = !explicit_zero && lo > min_c + SOLVER_EPS && min_c < min_guard;
        target = target.clamp(lo, hi);

        models.push(ColModel {
            spec,
            lo,
            hi,
            target,
            alpha: (base_stiff * track_stiff).max(1e-3),
            max_content: max_c,
            hidden: false,
            rescued,
        });
    }

    // Refine `Fr(f64)` target widths using exact CSS Grid frozen-track fr distribution
    // against remaining budget after non-fr baseline claims.
    solve_fr_targets(&mut models, content_budget_px);

    // Run CSS Tables Level 3 + Hancom proportional slack distribution to establish
    // an economically optimal target vector `t` before active-set span QP solving.
    distribute_css_hancom_slack(&mut models, content_budget_px, config.slack_policy);

    models
}

/// Exact CSS Grid `fr` flexible track solver with frozen-track iteration.
///
/// Repeatedly computes the flexible factor `px_per_fr = remaining / sum(fr)` over unfrozen
/// `Fr` tracks, freezing any track whose `w_j * px_per_fr` violates `[lo_j, hi_j]` until all
/// remaining `Fr` tracks sit strictly within their bounds.
pub fn solve_fr_tracks(
    weights: &[f64],
    lowers: &[f64],
    uppers: &[f64],
    free_space_px: f64,
) -> Vec<f64> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let mut frozen = vec![false; n];
    let mut out = vec![0.0; n];
    let mut budget = free_space_px.max(0.0);

    for _ in 0..=n {
        let mut active_fr_sum = 0.0;
        let mut active_count = 0usize;
        for i in 0..n {
            if !frozen[i] {
                let w = sanitize_non_neg(weights[i]);
                active_fr_sum += w;
                active_count += 1;
            }
        }
        if active_count == 0 {
            break;
        }
        // CSS Grid spec: when total flex factor < 1.0, distribute proportionally to `max(1.0, sum)`.
        let denom = if active_fr_sum > SOLVER_EPS {
            active_fr_sum.max(1.0)
        } else {
            active_count as f64
        };

        let mut any_newly_frozen = false;
        for i in 0..n {
            if frozen[i] {
                continue;
            }
            let w = if active_fr_sum > SOLVER_EPS {
                sanitize_non_neg(weights[i])
            } else {
                1.0
            };
            let lo = sanitize_non_neg(lowers.get(i).copied().unwrap_or(0.0));
            let hi = sanitize_non_neg(uppers.get(i).copied().unwrap_or(DEFAULT_MAX_COL_WIDTH_PX))
                .max(lo);
            let trial = budget * (w / denom);
            if trial < lo - SOLVER_EPS {
                out[i] = lo;
                frozen[i] = true;
                budget = (budget - lo).max(0.0);
                any_newly_frozen = true;
            } else if trial > hi + SOLVER_EPS {
                out[i] = hi;
                frozen[i] = true;
                budget = (budget - hi).max(0.0);
                any_newly_frozen = true;
            } else {
                out[i] = trial;
            }
        }
        if !any_newly_frozen {
            break;
        }
    }

    for (i, slot) in out.iter_mut().enumerate().take(n) {
        let lo = sanitize_non_neg(lowers.get(i).copied().unwrap_or(0.0));
        let hi =
            sanitize_non_neg(uppers.get(i).copied().unwrap_or(DEFAULT_MAX_COL_WIDTH_PX)).max(lo);
        *slot = slot.clamp(lo, hi);
    }
    out
}

/// Apply [`solve_fr_tracks`] onto `Fr` columns in `models`.
fn solve_fr_targets(models: &mut [ColModel], content_budget_px: f64) {
    let fr_indices: Vec<usize> = models
        .iter()
        .enumerate()
        .filter_map(|(i, m)| (!m.hidden && m.spec.is_fr()).then_some(i))
        .collect();
    if fr_indices.is_empty() {
        return;
    }

    let non_fr_claim: f64 = models
        .iter()
        .filter(|m| !m.hidden && !m.spec.is_fr())
        .map(|m| m.target)
        .sum();
    let free_for_fr = (content_budget_px - non_fr_claim).max(0.0);

    let weights: Vec<f64> = fr_indices
        .iter()
        .map(|&i| match models[i].spec {
            ColTrackSpec::Fr(w) => sanitize_non_neg(w),
            _ => 1.0,
        })
        .collect();
    let lowers: Vec<f64> = fr_indices.iter().map(|&i| models[i].lo).collect();
    let uppers: Vec<f64> = fr_indices.iter().map(|&i| models[i].hi).collect();

    let solved_fr = solve_fr_tracks(&weights, &lowers, &uppers, free_for_fr);
    for (pos, &col_idx) in fr_indices.iter().enumerate() {
        models[col_idx].target = solved_fr[pos];
    }
}

/// Distribute surplus or deficit width across `models` according to CSS Tables Level 3
/// bucketed rules and/or Hancom proportional slack distribution.
fn distribute_css_hancom_slack(
    models: &mut [ColModel],
    content_budget_px: f64,
    policy: SlackDistributionPolicy,
) {
    if models.is_empty() || content_budget_px <= SOLVER_EPS {
        return;
    }
    let current_sum: f64 = models.iter().map(|m| m.target).sum();
    let delta = content_budget_px - current_sum;
    if delta.abs() <= SOLVER_EPS {
        return;
    }

    if delta > 0.0 {
        // Surplus allocation.
        match policy {
            SlackDistributionPolicy::HancomProportional => {
                distribute_surplus_bucket(models, delta, |_| true, true);
            }
            SlackDistributionPolicy::CssTablesLevel3 | SlackDistributionPolicy::HybridCssHancom => {
                let mut rem = delta;
                // Pass 1: Fr tracks absorb free space first (CSS Grid/Table hybrid).
                rem = distribute_surplus_bucket(models, rem, |m| m.spec.is_fr(), false);
                // Pass 2: Auto / MaxContent / MinMax grow toward max_content_px.
                if rem > SOLVER_EPS {
                    rem = distribute_surplus_to_max_content(models, rem);
                }
                // Pass 3: Auto / MaxContent / MinMax expand proportionally beyond max_content.
                if rem > SOLVER_EPS {
                    rem = distribute_surplus_bucket(
                        models,
                        rem,
                        |m| {
                            matches!(
                                m.spec,
                                ColTrackSpec::Auto
                                    | ColTrackSpec::MaxContent
                                    | ColTrackSpec::MinMax(_, _)
                            )
                        },
                        true,
                    );
                }
                // Pass 4: Percent columns share remaining slack.
                if rem > SOLVER_EPS {
                    rem = distribute_surplus_bucket(models, rem, |m| m.spec.is_percent(), true);
                }
                // Pass 5 (Hybrid / fallback): Fixed columns expand proportionally if still unallocated.
                if rem > SOLVER_EPS {
                    let _ = distribute_surplus_bucket(models, rem, |_| true, true);
                }
            }
        }
    } else {
        // Deficit shrinking: shed excess width down toward `lo` without collapsing below floor.
        let mut deficit = -delta;
        match policy {
            SlackDistributionPolicy::HancomProportional => {
                let _ = shrink_deficit_bucket(models, deficit, |_| true);
            }
            SlackDistributionPolicy::CssTablesLevel3 | SlackDistributionPolicy::HybridCssHancom => {
                // Shrink order: Fr -> Auto/MaxContent/MinMax -> Percent -> Fixed.
                deficit = shrink_deficit_bucket(models, deficit, |m| m.spec.is_fr());
                if deficit > SOLVER_EPS {
                    deficit = shrink_deficit_bucket(models, deficit, |m| {
                        matches!(
                            m.spec,
                            ColTrackSpec::Auto
                                | ColTrackSpec::MaxContent
                                | ColTrackSpec::MinMax(_, _)
                        )
                    });
                }
                if deficit > SOLVER_EPS {
                    deficit = shrink_deficit_bucket(models, deficit, |m| m.spec.is_percent());
                }
                if deficit > SOLVER_EPS {
                    let _ = shrink_deficit_bucket(models, deficit, |_| true);
                }
            }
        }
    }
}

/// Grow `Auto`/`MaxContent`/`MinMax` columns up to their `max_content` ceiling first.
fn distribute_surplus_to_max_content(models: &mut [ColModel], mut remaining: f64) -> f64 {
    let mut headroom_sum = 0.0;
    for m in models.iter() {
        if m.hidden {
            continue;
        }
        if matches!(
            m.spec,
            ColTrackSpec::Auto | ColTrackSpec::MaxContent | ColTrackSpec::MinMax(_, _)
        ) {
            let cap = m.max_content.min(m.hi);
            headroom_sum += (cap - m.target).max(0.0);
        }
    }
    if headroom_sum <= SOLVER_EPS {
        return remaining;
    }
    let ratio = (remaining / headroom_sum).min(1.0);
    let mut used = 0.0;
    for m in models.iter_mut() {
        if m.hidden {
            continue;
        }
        if matches!(
            m.spec,
            ColTrackSpec::Auto | ColTrackSpec::MaxContent | ColTrackSpec::MinMax(_, _)
        ) {
            let cap = m.max_content.min(m.hi);
            let add = (cap - m.target).max(0.0) * ratio;
            m.target += add;
            used += add;
        }
    }
    remaining = (remaining - used).max(0.0);
    remaining
}

/// Distribute `remaining` surplus across columns matching `pred` without exceeding `hi`.
fn distribute_surplus_bucket<F>(
    models: &mut [ColModel],
    mut remaining: f64,
    pred: F,
    weight_by_target: bool,
) -> f64
where
    F: Fn(&ColModel) -> bool,
{
    for _ in 0..8 {
        if remaining <= SOLVER_EPS {
            break;
        }
        let mut weights = Vec::with_capacity(models.len());
        let mut total_w = 0.0;
        for m in models.iter() {
            let room = (m.hi - m.target).max(0.0);
            if !m.hidden && pred(m) && room > SOLVER_EPS {
                let w = if weight_by_target {
                    m.target.max(m.max_content).max(1.0)
                } else {
                    match m.spec {
                        ColTrackSpec::Fr(fr) => sanitize_non_neg(fr).max(1e-3),
                        _ => 1.0,
                    }
                };
                weights.push(w);
                total_w += w;
            } else {
                weights.push(0.0);
            }
        }
        if total_w <= SOLVER_EPS {
            break;
        }
        let mut consumed = 0.0;
        for (m, &w) in models.iter_mut().zip(weights.iter()) {
            if w <= 0.0 {
                continue;
            }
            let want = remaining * (w / total_w);
            let room = (m.hi - m.target).max(0.0);
            let add = want.min(room);
            m.target += add;
            consumed += add;
        }
        if consumed <= SOLVER_EPS {
            break;
        }
        remaining = (remaining - consumed).max(0.0);
    }
    remaining
}

/// Shrink columns matching `pred` proportionally to their shrinkable slack `(target - lo)`.
fn shrink_deficit_bucket<F>(models: &mut [ColModel], mut deficit: f64, pred: F) -> f64
where
    F: Fn(&ColModel) -> bool,
{
    for _ in 0..8 {
        if deficit <= SOLVER_EPS {
            break;
        }
        let mut slack_sum = 0.0;
        for m in models.iter() {
            if !m.hidden && pred(m) {
                slack_sum += (m.target - m.lo).max(0.0);
            }
        }
        if slack_sum <= SOLVER_EPS {
            break;
        }
        let ratio = (deficit / slack_sum).min(1.0);
        let mut reduced = 0.0;
        for m in models.iter_mut() {
            if !m.hidden && pred(m) {
                let slack = (m.target - m.lo).max(0.0);
                let cut = slack * ratio;
                m.target -= cut;
                reduced += cut;
            }
        }
        if reduced <= SOLVER_EPS {
            break;
        }
        deficit = (deficit - reduced).max(0.0);
    }
    deficit
}

/// Normalize multi-column span constraints into linear inequalities over pure column widths
/// (subtracting internal cell spacing `2 * cell_spacing * (span_len - 1)`).
fn build_span_inequalities(
    spans: &[SpanWidthConstraint],
    ncols: usize,
    cell_spacing_px: f64,
    models: &mut [ColModel],
) -> (Vec<SpanIneq>, Vec<SpanWidthConstraint>) {
    let mut ineqs = Vec::new();
    let mut soft_spans = Vec::new();
    let cs = sanitize_non_neg(cell_spacing_px);

    for span in spans {
        if span.start_col >= ncols {
            continue;
        }
        let end = span.end_col(ncols);
        if end <= span.start_col {
            continue;
        }
        let span_len = end - span.start_col;
        let inner_spacing = 2.0 * cs * (span_len.saturating_sub(1) as f64);
        let net_min = (sanitize_non_neg(span.min_span_px) - inner_spacing).max(0.0);
        let net_pref = (sanitize_non_neg(span.preferred_span_px) - inner_spacing).max(net_min);

        if span_len == 1 {
            // Single-column span folds directly into column bounds & preferred target!
            let col = span.start_col;
            if !models[col].hidden {
                models[col].lo = models[col].lo.max(net_min);
                if let Some(max_s) = span.max_span_px {
                    let net_max = sanitize_non_neg(max_s);
                    models[col].hi = models[col].hi.min(net_max).max(models[col].lo);
                } else {
                    models[col].hi = models[col].hi.max(models[col].lo);
                }
                if net_pref > models[col].target {
                    models[col].target = net_pref.min(models[col].hi);
                }
            }
            continue;
        }

        if net_min > SOLVER_EPS {
            ineqs.push(SpanIneq {
                start: span.start_col,
                end,
                sign: 1.0,
                rhs: net_min,
                is_upper: false,
            });
        }
        if let Some(max_s) = span.max_span_px {
            let net_max = (sanitize_non_neg(max_s) - inner_spacing).max(net_min);
            ineqs.push(SpanIneq {
                start: span.start_col,
                end,
                sign: -1.0,
                rhs: -net_max,
                is_upper: true,
            });
        }
        if net_pref > net_min + SOLVER_EPS && span.soft_weight > SOLVER_EPS {
            let mut normalized = *span;
            normalized.min_span_px = net_min;
            normalized.preferred_span_px = net_pref;
            soft_spans.push(normalized);
        }
    }

    // Deduplicate identical `(start, end, is_upper)` inequalities keeping the strictest RHS.
    ineqs.sort_by(|a, b| {
        (a.start, a.end, a.is_upper)
            .cmp(&(b.start, b.end, b.is_upper))
            .then_with(|| b.rhs.total_cmp(&a.rhs))
    });
    let mut deduped: Vec<SpanIneq> = Vec::with_capacity(ineqs.len());
    for ineq in ineqs {
        if let Some(last) = deduped.last()
            && last.start == ineq.start
            && last.end == ineq.end
            && last.is_upper == ineq.is_upper
        {
            continue;
        }
        deduped.push(ineq);
    }

    (deduped, soft_spans)
}

/// Apply soft `preferred_span_px` attraction onto `models[j].target` via damped quadratic
/// Gauss-Seidel updates so spanning cells gently pull their underlying columns toward `preferred`.
fn apply_soft_span_targets(
    models: &mut [ColModel],
    soft_spans: &[SpanWidthConstraint],
    content_budget_px: f64,
    fit_exact_container: bool,
) {
    if soft_spans.is_empty() || models.is_empty() {
        return;
    }
    let ncols = models.len();
    for _pass in 0..4 {
        let mut any_moved = false;
        for span in soft_spans {
            let end = span.end_col(ncols);
            if span.start_col >= end {
                continue;
            }
            let cur_sum: f64 = models[span.start_col..end].iter().map(|m| m.target).sum();
            let deficit = span.preferred_span_px - cur_sum;
            if deficit <= SOLVER_EPS {
                continue;
            }
            // Inverse-stiffness weighted minimum-energy update:
            // Minimizes 0.5 * sum(alpha_j * dw_j^2) + 0.5 * beta * (deficit - sum(dw_j))^2.
            let inv_alpha_sum: f64 = models[span.start_col..end]
                .iter()
                .filter(|m| !m.hidden && m.hi > m.target + SOLVER_EPS)
                .map(|m| 1.0 / m.alpha.max(1e-3))
                .sum();
            if inv_alpha_sum <= SOLVER_EPS {
                continue;
            }
            let beta = span.soft_weight.max(1e-3);
            let lam = (beta * deficit) / (1.0 + beta * inv_alpha_sum);
            for m in &mut models[span.start_col..end] {
                if m.hidden {
                    continue;
                }
                let dw = (lam / m.alpha.max(1e-3)).max(0.0);
                let next = (m.target + dw).clamp(m.lo, m.hi);
                if (next - m.target).abs() > SOLVER_EPS {
                    m.target = next;
                    any_moved = true;
                }
            }
        }
        if !any_moved {
            break;
        }
    }

    // If container width is binding and soft spans pushed sum above budget, gently rebalance
    // non-spanning slack while keeping targets in [lo, hi].
    if fit_exact_container && content_budget_px > SOLVER_EPS {
        let sum_t: f64 = models.iter().map(|m| m.target).sum();
        if sum_t > content_budget_px + SOLVER_EPS {
            let _ = shrink_deficit_bucket(models, sum_t - content_budget_px, |_| true);
        }
    }
}

/// Dense symmetric positive-definite linear solver via regularized Cholesky `L D L^T`
/// (with diagonal Tikhonov jitter fallback for near-rank-deficient active sets).
///
/// Solves `A * x = b` where `A` is `m × m` stored row-major.
pub fn cholesky_ldlt_solve(a: &[f64], b: &[f64], m: usize) -> Option<Vec<f64>> {
    if m == 0 {
        return Some(Vec::new());
    }
    if a.len() != m * m || b.len() != m {
        return None;
    }

    // Try tiny progressive regularization if active constraints are linearly dependent.
    let jitters = [0.0, 1e-10, 1e-7, 1e-4];
    for &jitter in &jitters {
        let mut l = vec![0.0; m * m];
        let mut d = vec![0.0; m];
        let mut ok = true;

        for i in 0..m {
            l[i * m + i] = 1.0;
            for j in 0..i {
                let mut sum = a[i * m + j];
                for k in 0..j {
                    sum -= l[i * m + k] * l[j * m + k] * d[k];
                }
                if d[j].abs() <= CHOLESKY_EPS {
                    ok = false;
                    break;
                }
                l[i * m + j] = sum / d[j];
            }
            if !ok {
                break;
            }
            let mut diag = a[i * m + i] + jitter;
            for k in 0..i {
                let lik = l[i * m + k];
                diag -= lik * lik * d[k];
            }
            if !diag.is_finite() || diag <= CHOLESKY_EPS {
                ok = false;
                break;
            }
            d[i] = diag;
        }

        if !ok {
            continue;
        }

        // Forward substitution: L * y = b
        let mut y = vec![0.0; m];
        for i in 0..m {
            let mut sum = b[i];
            for j in 0..i {
                sum -= l[i * m + j] * y[j];
            }
            y[i] = sum;
        }

        // Diagonal scaling: D * z = y
        let z: Vec<f64> = y.iter().zip(d.iter()).map(|(&yi, &di)| yi / di).collect();

        // Backward substitution: L^T * x = z
        let mut x = vec![0.0; m];
        for i in (0..m).rev() {
            let mut sum = z[i];
            for j in (i + 1)..m {
                sum -= l[j * m + i] * x[j];
            }
            x[i] = sum;
        }

        if x.iter().all(|v| v.is_finite()) {
            return Some(x);
        }
    }
    None
}

/// Active constraint index tag used inside the Primal-Dual Active-Set QP solver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ActiveConstraint {
    /// Total width equality `sum_j w_j = total_eq` (equality: multiplier may have any sign).
    TotalEquality,
    /// Lower bound `w_col >= lo_col` (inequality: multiplier `>= 0`).
    LowerBound(usize),
    /// Upper bound `-w_col >= -hi_col` (inequality: multiplier `>= 0`).
    UpperBound(usize),
    /// Span inequality `ineqs[idx]` (inequality: multiplier `>= 0`).
    Span(usize),
}

/// Evaluate row `c` of the active constraint matrix `A` on column `col`, and its RHS `b_c`.
fn constraint_coeff_and_rhs(
    c: ActiveConstraint,
    models: &[ColModel],
    ineqs: &[SpanIneq],
    total_eq: f64,
) -> (Vec<f64>, f64) {
    let n = models.len();
    let mut row = vec![0.0; n];
    match c {
        ActiveConstraint::TotalEquality => {
            for (j, m) in models.iter().enumerate() {
                if !m.hidden {
                    row[j] = 1.0;
                }
            }
            (row, total_eq)
        }
        ActiveConstraint::LowerBound(col) => {
            row[col] = 1.0;
            (row, models[col].lo)
        }
        ActiveConstraint::UpperBound(col) => {
            row[col] = -1.0;
            (row, -models[col].hi)
        }
        ActiveConstraint::Span(idx) => {
            let sp = ineqs[idx];
            for j in sp.start..sp.end {
                if !models[j].hidden {
                    row[j] = sp.sign;
                }
            }
            (row, sp.rhs)
        }
    }
}

/// Solve the equality-constrained diagonal QP:
/// `min_w 0.5 * sum_j alpha_j * (w_j - t_j)^2` subject to `A w = b`
/// using the Schur complement `(A H^{-1} A^T) lambda = b - A t`, then `w = t + H^{-1} A^T lambda`.
fn solve_equality_subproblem(
    active: &[ActiveConstraint],
    models: &[ColModel],
    ineqs: &[SpanIneq],
    total_eq: f64,
) -> Option<(Vec<f64>, Vec<f64>)> {
    let n = models.len();
    let m = active.len();
    if m == 0 {
        let w = models.iter().map(|cm| cm.target).collect();
        return Some((w, Vec::new()));
    }

    let mut rows = Vec::with_capacity(m);
    let mut rhs = Vec::with_capacity(m);
    for &c in active {
        let (r, b_val) = constraint_coeff_and_rhs(c, models, ineqs, total_eq);
        rows.push(r);
        rhs.push(b_val);
    }

    let inv_h: Vec<f64> = models.iter().map(|cm| 1.0 / cm.alpha.max(1e-4)).collect();

    // Form Schur matrix S = A * H^{-1} * A^T (m x m, symmetric positive semi-definite)
    // and right-hand side r = b - A * t.
    let mut schur = vec![0.0; m * m];
    let mut r_vec = vec![0.0; m];
    for i in 0..m {
        let mut at_i = 0.0;
        for j in 0..n {
            at_i += rows[i][j] * models[j].target;
        }
        r_vec[i] = rhs[i] - at_i;
        for k in i..m {
            let mut dot = 0.0;
            for j in 0..n {
                let aij = rows[i][j];
                let akj = rows[k][j];
                if aij != 0.0 && akj != 0.0 {
                    dot += aij * inv_h[j] * akj;
                }
            }
            schur[i * m + k] = dot;
            schur[k * m + i] = dot;
        }
    }

    let lambda = cholesky_ldlt_solve(&schur, &r_vec, m)?;

    // Recover primal solution: w = t + H^{-1} * A^T * lambda.
    let mut w: Vec<f64> = models.iter().map(|cm| cm.target).collect();
    for (i, &lam_i) in lambda.iter().enumerate() {
        for ((wj, &inv_hj), &aij) in w.iter_mut().zip(inv_h.iter()).zip(rows[i].iter()) {
            if aij != 0.0 {
                *wj += inv_hj * aij * lam_i;
            }
        }
    }

    Some((w, lambda))
}

/// Dykstra's alternating projection onto the intersection of box constraints `[lo, hi]`,
/// span half-spaces `a^T w >= rhs`, and optional total-width hyperplane `sum(w) = total_eq`,
/// weighted by the diagonal metric `H = diag(alpha)`!
///
/// Because Dykstra's algorithm with Boyle-Dykstra dual increments provably converges to the
/// exact weighted Euclidean projection `argmin 0.5 * (w - t)^T H (w - t)` onto any non-empty
/// polyhedron, it serves as both a rock-solid feasibility prover and an exact fallback if the
/// active-set working set encounters degeneracy.
#[allow(clippy::too_many_arguments)]
pub fn project_dykstra_weighted(
    targets: &[f64],
    alphas: &[f64],
    lowers: &[f64],
    uppers: &[f64],
    span_ineqs: &[(usize, usize, f64, f64)], // (start, end, sign, rhs)
    total_eq: Option<f64>,
    max_iters: usize,
    tol: f64,
) -> (Vec<f64>, usize) {
    let n = targets.len();
    if n == 0 {
        return (Vec::new(), 0);
    }

    let mut x = targets.to_vec();
    let inv_a: Vec<f64> = alphas.iter().map(|&a| 1.0 / a.max(1e-4)).collect();

    // Dual increment vectors for: box (1) + each span (k) + optional total equality (1).
    let mut q_box = vec![0.0; n];
    let mut q_spans = vec![vec![0.0; n]; span_ineqs.len()];
    let mut q_eq = vec![0.0; n];

    let mut iters_done = 0usize;
    for iter in 0..max_iters.max(1) {
        iters_done = iter + 1;
        let mut max_step = 0.0_f64;

        // 1. Project onto box [lo, hi] (diagonal metric preserves componentwise clamping!).
        for j in 0..n {
            let y = x[j] + q_box[j];
            let p = y.clamp(lowers[j], uppers[j]);
            q_box[j] = y - p;
            max_step = max_step.max((p - x[j]).abs());
            x[j] = p;
        }

        // 2. Project onto each span half-space: sum_{j in s..e} sign * x_j >= rhs.
        for (k, &(start, end, sign, rhs)) in span_ineqs.iter().enumerate() {
            let mut val = 0.0;
            let mut denom = 0.0;
            for j in start..end {
                let yj = x[j] + q_spans[k][j];
                val += sign * yj;
                denom += inv_a[j];
            }
            if val < rhs && denom > CHOLESKY_EPS {
                let mult = (rhs - val) / denom;
                for j in start..end {
                    let yj = x[j] + q_spans[k][j];
                    let pj = yj + sign * inv_a[j] * mult;
                    q_spans[k][j] = yj - pj;
                    max_step = max_step.max((pj - x[j]).abs());
                    x[j] = pj;
                }
            } else {
                for j in start..end {
                    let yj = x[j] + q_spans[k][j];
                    q_spans[k][j] = 0.0;
                    max_step = max_step.max((yj - x[j]).abs());
                    x[j] = yj;
                }
            }
        }

        // 3. Project onto total-width hyperplane `sum(x_j) = total_eq` if binding.
        if let Some(target_sum) = total_eq {
            let mut sum_y = 0.0;
            let mut denom = 0.0;
            for j in 0..n {
                if uppers[j] > lowers[j] + CHOLESKY_EPS || lowers[j] > 0.0 {
                    let yj = x[j] + q_eq[j];
                    sum_y += yj;
                    denom += inv_a[j];
                }
            }
            if denom > CHOLESKY_EPS {
                let mult = (target_sum - sum_y) / denom;
                for j in 0..n {
                    let yj = x[j] + q_eq[j];
                    let pj = yj + inv_a[j] * mult;
                    q_eq[j] = yj - pj;
                    max_step = max_step.max((pj - x[j]).abs());
                    x[j] = pj;
                }
            }
        }

        if max_step <= tol {
            break;
        }
    }

    (x, iters_done)
}

/// Determine whether the total-width equality `sum(w) = content_budget_px` is feasible
/// alongside all box lower bounds and hard span lower bounds.
///
/// Computes the minimum feasible total width by solving a quick lower-bound pass with
/// `target = lo` and no equality constraint.
fn compute_minimum_feasible_total(models: &[ColModel], ineqs: &[SpanIneq]) -> (f64, Vec<f64>) {
    let n = models.len();
    let lowers: Vec<f64> = models.iter().map(|m| m.lo).collect();
    let uppers: Vec<f64> = models.iter().map(|m| m.hi).collect();
    let alphas = vec![1.0; n];
    let lower_ineqs: Vec<(usize, usize, f64, f64)> = ineqs
        .iter()
        .filter(|sp| !sp.is_upper)
        .map(|sp| (sp.start, sp.end, sp.sign, sp.rhs))
        .collect();

    if lower_ineqs.is_empty() {
        let sum_lo: f64 = lowers.iter().sum();
        return (sum_lo, lowers);
    }

    let (min_w, _) = project_dykstra_weighted(
        &lowers,
        &alphas,
        &lowers,
        &uppers,
        &lower_ineqs,
        None,
        96,
        1e-7,
    );
    let min_sum: f64 = min_w.iter().sum();
    (min_sum, min_w)
}

/// Core Primal-Dual Active-Set QP solver for table column widths with overlapping `col_span`
/// constraints, box bounds `[lo, hi]`, and optional binding total-width equality.
fn solve_active_set_qp(
    models: &[ColModel],
    ineqs: &[SpanIneq],
    total_eq: Option<f64>,
    config: &ConstrainedColConfig,
) -> (Vec<f64>, KktResiduals) {
    let tol = config.kkt_tolerance.max(1e-9);

    let mut active: Vec<ActiveConstraint> = Vec::new();
    if total_eq.is_some() {
        active.push(ActiveConstraint::TotalEquality);
    }
    let eq_val = total_eq.unwrap_or(0.0);

    // Initialize hidden columns as active lower bounds so they stay locked at 0.
    for (j, m) in models.iter().enumerate() {
        if m.hidden {
            active.push(ActiveConstraint::LowerBound(j));
        }
    }

    let mut best_w: Vec<f64> = models.iter().map(|m| m.target).collect();
    let mut best_lambda: Vec<f64> = Vec::new();
    let mut active_iters = 0usize;
    let mut converged = false;

    for iter in 0..config.max_active_set_iters.max(1) {
        active_iters = iter + 1;
        let Some((w, lambda)) = solve_equality_subproblem(&active, models, ineqs, eq_val) else {
            break;
        };
        best_w = w;
        best_lambda = lambda;

        // 1. Check primal feasibility: find most-violated inactive constraint.
        let mut worst_violation = tol;
        let mut worst_constraint: Option<ActiveConstraint> = None;

        for (j, m) in models.iter().enumerate() {
            if m.hidden {
                continue;
            }
            let lo_viol = m.lo - best_w[j];
            if lo_viol > worst_violation && !active.contains(&ActiveConstraint::LowerBound(j)) {
                worst_violation = lo_viol;
                worst_constraint = Some(ActiveConstraint::LowerBound(j));
            }
            let hi_viol = best_w[j] - m.hi;
            if hi_viol > worst_violation && !active.contains(&ActiveConstraint::UpperBound(j)) {
                worst_violation = hi_viol;
                worst_constraint = Some(ActiveConstraint::UpperBound(j));
            }
        }

        for (idx, sp) in ineqs.iter().enumerate() {
            let sum_span: f64 = best_w[sp.start..sp.end].iter().sum();
            let viol = sp.rhs - sp.sign * sum_span;
            if viol > worst_violation && !active.contains(&ActiveConstraint::Span(idx)) {
                worst_violation = viol;
                worst_constraint = Some(ActiveConstraint::Span(idx));
            }
        }

        if let Some(c_add) = worst_constraint {
            // Avoid adding conflicting LowerBound + UpperBound simultaneously when lo < hi.
            match c_add {
                ActiveConstraint::LowerBound(col) => {
                    active.retain(|&c| c != ActiveConstraint::UpperBound(col));
                }
                ActiveConstraint::UpperBound(col) => {
                    active.retain(|&c| c != ActiveConstraint::LowerBound(col));
                }
                _ => {}
            }
            active.push(c_add);
            continue;
        }

        // 2. Primal feasible! Check dual feasibility: any inequality multiplier < -tol?
        let mut min_lam = -tol;
        let mut drop_pos: Option<usize> = None;
        for (pos, (&c, &lam)) in active.iter().zip(best_lambda.iter()).enumerate() {
            if matches!(c, ActiveConstraint::TotalEquality) {
                continue;
            }
            if let ActiveConstraint::LowerBound(col) = c
                && models[col].hidden
            {
                continue;
            }
            if lam < min_lam {
                min_lam = lam;
                drop_pos = Some(pos);
            }
        }

        if let Some(pos) = drop_pos {
            active.remove(pos);
            continue;
        }

        converged = true;
        break;
    }

    // Evaluate primal residual; if active-set did not fully converge (e.g. rank-deficient
    // overlapping spans), invoke Dykstra weighted projection to guarantee exact primal+dual optimality.
    let mut dykstra_iters = 0usize;
    let initial_primal_err = compute_primal_violation(&best_w, models, ineqs, total_eq);
    if !converged || initial_primal_err > tol * 10.0 {
        let targets: Vec<f64> = models.iter().map(|m| m.target).collect();
        let alphas: Vec<f64> = models.iter().map(|m| m.alpha).collect();
        let lowers: Vec<f64> = models.iter().map(|m| m.lo).collect();
        let uppers: Vec<f64> = models.iter().map(|m| m.hi).collect();
        let raw_ineqs: Vec<(usize, usize, f64, f64)> = ineqs
            .iter()
            .map(|sp| (sp.start, sp.end, sp.sign, sp.rhs))
            .collect();

        let (proj_w, d_iters) = project_dykstra_weighted(
            &targets,
            &alphas,
            &lowers,
            &uppers,
            &raw_ineqs,
            total_eq,
            config.max_dykstra_iters,
            tol,
        );
        dykstra_iters = d_iters;
        let proj_err = compute_primal_violation(&proj_w, models, ineqs, total_eq);
        if proj_err <= initial_primal_err + tol {
            best_w = proj_w;
            converged = proj_err <= tol * 100.0;
        }
    }

    // Clamp tiny numerical dust below zero on hidden/box boundaries.
    for (w, m) in best_w.iter_mut().zip(models.iter()) {
        *w = if m.hidden { 0.0 } else { w.max(0.0) };
    }

    let primal_err = compute_primal_violation(&best_w, models, ineqs, total_eq);
    let dual_err = if dykstra_iters == 0 {
        active
            .iter()
            .zip(best_lambda.iter())
            .filter(|&(&c, _)| !matches!(c, ActiveConstraint::TotalEquality))
            .map(|(_, &lam)| (-lam).max(0.0))
            .fold(0.0_f64, f64::max)
    } else {
        0.0
    };
    let comp_err = compute_complementarity_error(&best_w, &active, &best_lambda, models, ineqs);
    let obj: f64 = models
        .iter()
        .zip(best_w.iter())
        .map(|(m, &w)| 0.5 * m.alpha * (w - m.target).powi(2))
        .sum();

    let mut active_spans = 0usize;
    let mut active_lo = 0usize;
    let mut active_hi = 0usize;
    for (j, m) in models.iter().enumerate() {
        if !m.hidden {
            if (best_w[j] - m.lo).abs() <= tol * 10.0 {
                active_lo += 1;
            }
            if (best_w[j] - m.hi).abs() <= tol * 10.0 {
                active_hi += 1;
            }
        }
    }
    for sp in ineqs {
        let sum_span: f64 = best_w[sp.start..sp.end].iter().sum();
        if (sp.sign * sum_span - sp.rhs).abs() <= tol * 10.0 {
            active_spans += 1;
        }
    }

    let kkt = KktResiduals {
        primal_feasibility_err: primal_err,
        dual_feasibility_err: dual_err,
        complementarity_err: comp_err,
        objective_value: obj,
        converged,
        active_set_iterations: active_iters,
        dykstra_iterations: dykstra_iters,
        active_span_count: active_spans,
        active_lower_bounds: active_lo,
        active_upper_bounds: active_hi,
    };

    (best_w, kkt)
}

/// Maximum primal constraint violation across box bounds, span inequalities, and optional equality.
fn compute_primal_violation(
    w: &[f64],
    models: &[ColModel],
    ineqs: &[SpanIneq],
    total_eq: Option<f64>,
) -> f64 {
    let mut max_v = 0.0_f64;
    for (j, m) in models.iter().enumerate() {
        max_v = max_v.max(m.lo - w[j]).max(w[j] - m.hi);
    }
    for sp in ineqs {
        let sum_span: f64 = w[sp.start..sp.end].iter().sum();
        max_v = max_v.max(sp.rhs - sp.sign * sum_span);
    }
    if let Some(eq_val) = total_eq {
        let sum_w: f64 = w.iter().sum();
        max_v = max_v.max((sum_w - eq_val).abs());
    }
    max_v
}

/// Complementary slackness residual `max_i |lambda_i * slack_i|`.
fn compute_complementarity_error(
    w: &[f64],
    active: &[ActiveConstraint],
    lambda: &[f64],
    models: &[ColModel],
    ineqs: &[SpanIneq],
) -> f64 {
    let mut max_c = 0.0_f64;
    for (&c, &lam) in active.iter().zip(lambda.iter()) {
        let slack = match c {
            ActiveConstraint::TotalEquality => 0.0,
            ActiveConstraint::LowerBound(j) => (w[j] - models[j].lo).abs(),
            ActiveConstraint::UpperBound(j) => (models[j].hi - w[j]).abs(),
            ActiveConstraint::Span(idx) => {
                let sp = ineqs[idx];
                let sum_span: f64 = w[sp.start..sp.end].iter().sum();
                (sp.sign * sum_span - sp.rhs).abs()
            }
        };
        max_c = max_c.max((lam * slack).abs());
    }
    max_c
}

/// Deterministically round floating-point column pixel widths to integer `HWPUNIT`s
/// (`1 px = 75 HWPUNIT`) while **preserving exact total table width**!
///
/// Supports:
/// - [`RoundingStrategy::LargestRemainder`] (Hamilton / Hare-Niemeyer method): minimizes max
///   single-column rounding error (`< 1 HWPUNIT`) with deterministic index tie-breaking.
/// - [`RoundingStrategy::BresenhamErrorDiffusion`]: propagates fractional residual left-to-right
///   so cumulative column X coordinates never drift by more than `0.5 HWPUNIT`.
///
/// If `enforce_span_mins` is true, performs an integer conservation repair pass transferring
/// `1 HWPUNIT` from columns with positive slack into any span that dipped below its integer
/// `min_span_hwp`, maintaining the exact total table width invariant!
pub fn round_widths_to_hwp_units(
    col_widths_px: &[f64],
    cell_spacing_px: f64,
    target_total_width_px: f64,
    strategy: RoundingStrategy,
    spans: &[SpanWidthConstraint],
    enforce_span_mins: bool,
) -> RoundedHwpWidths {
    let ncols = col_widths_px.len();
    let cs_hwp = HwpUnit::from_px(sanitize_non_neg(cell_spacing_px));
    let spacing_overhead_hwp = cs_hwp.raw().saturating_mul(2).saturating_mul(ncols as i32);
    let target_total_hwp = HwpUnit::from_px(sanitize_non_neg(target_total_width_px));

    if ncols == 0 {
        return RoundedHwpWidths {
            col_widths_hwp: Vec::new(),
            col_xs_hwp: Vec::new(),
            cell_spacing_hwp: cs_hwp,
            total_table_width_hwp: HwpUnit::ZERO,
            target_total_hwp,
            exact_sum_preserved: target_total_hwp.raw() == 0,
            max_single_col_rounding_err_hwp: 0.0,
            max_cumulative_drift_hwp: 0.0,
            span_repairs_applied: 0,
            strategy,
        };
    }

    let exact_hwp: Vec<f64> = col_widths_px
        .iter()
        .map(|&w| sanitize_non_neg(w) * HwpUnit::PER_PX)
        .collect();
    let exact_col_sum: f64 = exact_hwp.iter().sum();

    // Target sum for the columns themselves (table total minus spacing overhead).
    let raw_target_cols_hwp = (target_total_hwp.raw() - spacing_overhead_hwp).max(0);
    // If table overflowed container, target the rounded exact column sum instead.
    let target_cols_hwp = if (exact_col_sum - f64::from(raw_target_cols_hwp)).abs() > 1.5 {
        exact_col_sum.round().max(0.0) as i32
    } else {
        raw_target_cols_hwp
    };

    // Scale ideal floating HWPUNIT shares smoothly if target_cols_hwp differs slightly from exact_col_sum.
    let scaled_exact: Vec<f64> = if exact_col_sum > SOLVER_EPS {
        let scale = f64::from(target_cols_hwp) / exact_col_sum;
        exact_hwp.iter().map(|&v| v * scale).collect()
    } else {
        vec![f64::from(target_cols_hwp) / (ncols as f64); ncols]
    };

    let mut ints: Vec<i32> = match strategy {
        RoundingStrategy::LargestRemainder => {
            let mut floors: Vec<i32> = scaled_exact.iter().map(|&v| v.floor() as i32).collect();
            let floor_sum: i32 = floors.iter().sum();
            let diff = target_cols_hwp - floor_sum;

            if diff > 0 {
                let mut rems: Vec<(usize, f64)> = scaled_exact
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| (i, v - f64::from(floors[i])))
                    .collect();
                // Deterministic descending remainder order, breaking ties by smaller column index.
                rems.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for &(idx, _) in rems.iter().take(diff as usize) {
                    floors[idx] += 1;
                }
            } else if diff < 0 {
                let mut rems: Vec<(usize, f64)> = scaled_exact
                    .iter()
                    .enumerate()
                    .map(|(i, &v)| (i, v - f64::from(floors[i])))
                    .collect();
                rems.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                let mut to_cut = (-diff) as usize;
                for &(idx, _) in &rems {
                    if to_cut == 0 {
                        break;
                    }
                    if floors[idx] > 0 {
                        floors[idx] -= 1;
                        to_cut -= 1;
                    }
                }
            }
            floors
        }
        RoundingStrategy::BresenhamErrorDiffusion => {
            let mut out = Vec::with_capacity(ncols);
            let mut error_acc = 0.0_f64;
            let mut running_sum = 0_i32;

            for (i, &exact_v) in scaled_exact.iter().enumerate() {
                if i + 1 == ncols {
                    let rem = (target_cols_hwp - running_sum).max(0);
                    out.push(rem);
                } else {
                    let adjusted = exact_v + error_acc;
                    let rounded = adjusted.round().max(0.0) as i32;
                    error_acc = adjusted - f64::from(rounded);
                    running_sum += rounded;
                    out.push(rounded);
                }
            }
            // If last column clamped at 0 due to rounding overshoot, trim from largest column.
            let sum_now: i32 = out.iter().sum();
            if sum_now != target_cols_hwp {
                let mut delta = target_cols_hwp - sum_now;
                while delta != 0 {
                    if delta > 0 {
                        if let Some((idx, _)) = out.iter().enumerate().max_by_key(|&(_, &v)| v) {
                            out[idx] += 1;
                            delta -= 1;
                        } else {
                            break;
                        }
                    } else if let Some((idx, _)) = out
                        .iter()
                        .enumerate()
                        .filter(|&(_, &v)| v > 0)
                        .max_by_key(|&(_, &v)| v)
                    {
                        out[idx] -= 1;
                        delta += 1;
                    } else {
                        break;
                    }
                }
            }
            out
        }
    };

    // Optional integer span-minimum repair pass preserving exact column sum!
    let mut repairs = 0usize;
    if enforce_span_mins && !spans.is_empty() {
        let mut col_locked = vec![false; ncols];
        for span in spans {
            if span.start_col >= ncols {
                continue;
            }
            let end = span.end_col(ncols);
            if end <= span.start_col {
                continue;
            }
            let span_len = end - span.start_col;
            let inner_cs = cs_hwp
                .raw()
                .saturating_mul(2)
                .saturating_mul((span_len - 1) as i32);
            let req_total_hwp = HwpUnit::from_px(sanitize_non_neg(span.min_span_px)).raw();
            let req_cols_hwp = (req_total_hwp - inner_cs).max(0);
            let cur_span_sum: i32 = ints[span.start_col..end].iter().sum();

            if cur_span_sum < req_cols_hwp {
                let mut deficit = req_cols_hwp - cur_span_sum;
                // Donate from non-span unlocked columns with positive excess above their floor.
                while deficit > 0 {
                    let donor = (0..ncols)
                        .filter(|&c| {
                            (c < span.start_col || c >= end) && !col_locked[c] && ints[c] > 1
                        })
                        .max_by(|&a, &b| {
                            let slack_a = f64::from(ints[a]) - scaled_exact[a];
                            let slack_b = f64::from(ints[b]) - scaled_exact[b];
                            slack_a
                                .total_cmp(&slack_b)
                                .then_with(|| ints[a].cmp(&ints[b]))
                        });
                    let Some(donor_col) = donor else {
                        break;
                    };
                    // Pick recipient inside span with largest upward rounding deficit.
                    let recip = (span.start_col..end).max_by(|&a, &b| {
                        let def_a = scaled_exact[a] - f64::from(ints[a]);
                        let def_b = scaled_exact[b] - f64::from(ints[b]);
                        def_a.total_cmp(&def_b).then_with(|| b.cmp(&a))
                    });
                    if let Some(recip_col) = recip {
                        ints[donor_col] -= 1;
                        ints[recip_col] += 1;
                        deficit -= 1;
                        repairs += 1;
                    } else {
                        break;
                    }
                }
                for locked in &mut col_locked[span.start_col..end] {
                    *locked = true;
                }
            }
        }
    }

    // Compute exact column X offsets in HWPUNIT and rounding error metrics.
    let mut col_widths_hwp = Vec::with_capacity(ncols);
    let mut col_xs_hwp = Vec::with_capacity(ncols);
    let mut cursor = cs_hwp.raw();
    let mut max_single_err = 0.0_f64;
    let mut max_cum_drift = 0.0_f64;
    let mut exact_cum = 0.0_f64;
    let mut int_cum = 0_i32;

    for (i, &w_i32) in ints.iter().enumerate() {
        col_xs_hwp.push(HwpUnit::new(cursor));
        col_widths_hwp.push(HwpUnit::new(w_i32));
        cursor = cursor
            .saturating_add(w_i32)
            .saturating_add(cs_hwp.raw().saturating_mul(2));

        let err = (f64::from(w_i32) - scaled_exact[i]).abs();
        max_single_err = max_single_err.max(err);
        exact_cum += scaled_exact[i];
        int_cum += w_i32;
        max_cum_drift = max_cum_drift.max((f64::from(int_cum) - exact_cum).abs());
    }

    let total_table_width_hwp = HwpUnit::new(int_cum.saturating_add(spacing_overhead_hwp));
    let expected_total_hwp = HwpUnit::new(target_cols_hwp.saturating_add(spacing_overhead_hwp));
    let exact_sum_preserved = total_table_width_hwp == expected_total_hwp;

    RoundedHwpWidths {
        col_widths_hwp,
        col_xs_hwp,
        cell_spacing_hwp: cs_hwp,
        total_table_width_hwp,
        target_total_hwp: expected_total_hwp,
        exact_sum_preserved,
        max_single_col_rounding_err_hwp: max_single_err,
        max_cumulative_drift_hwp: max_cum_drift,
        span_repairs_applied: repairs,
        strategy,
    }
}

/// Main entry point: solve constrained table column widths for mixed tracks and arbitrary
/// overlapping `col_span` constraints, returning both `f64` pixel geometry and exact-sum
/// `HWPUNIT` integer geometry with KKT & span diagnostics.
pub fn solve_constrained_columns(input: &ColumnSolveInput) -> ConstrainedColResult {
    let ncols = input.tracks.len();
    let cs = sanitize_non_neg(input.config.cell_spacing_px);
    let spacing_overhead = 2.0 * cs * (ncols as f64);
    let container_w = sanitize_non_neg(input.config.container_width_px);
    let content_budget = (container_w - spacing_overhead).max(0.0);

    if ncols == 0 {
        let hwp =
            round_widths_to_hwp_units(&[], cs, 0.0, input.config.rounding_strategy, &[], false);
        return ConstrainedColResult {
            col_widths_px: Vec::new(),
            col_xs_px: Vec::new(),
            total_width_px: 0.0,
            content_budget_px: content_budget,
            spacing_overhead_px: 0.0,
            overflow_px: 0.0,
            hwp_widths: hwp,
            span_reports: Vec::new(),
            kkt: KktResiduals {
                converged: true,
                ..KktResiduals::default()
            },
            rescued_columns: Vec::new(),
            effective_tracks: Vec::new(),
        };
    }

    // 1. Build per-column track bounds, targets, Fr distribution, and CSS/Hancom slack targets.
    let mut models = build_column_models(
        &input.tracks,
        &input.intrinsics,
        content_budget,
        &input.config,
    );

    // 2. Normalize overlapping span inequalities and apply soft preferred span attraction.
    let (span_ineqs, soft_spans) = build_span_inequalities(&input.spans, ncols, cs, &mut models);
    apply_soft_span_targets(
        &mut models,
        &soft_spans,
        content_budget,
        input.config.fit_exact_container,
    );

    // 3. Check whether `sum(w) == content_budget` is feasible with all lower bounds & spans.
    let (min_feasible_sum, _min_w) = compute_minimum_feasible_total(&models, &span_ineqs);
    let max_feasible_sum: f64 = models.iter().map(|m| m.hi).sum();

    // If `ProportionalRescue` is enabled and only the zero-width guard caused slight overflow,
    // allow shrinking upper-slack columns while keeping rescued floors intact.
    let total_eq = if input.config.fit_exact_container && content_budget > SOLVER_EPS {
        if min_feasible_sum <= content_budget + SOLVER_EPS
            && content_budget <= max_feasible_sum + SOLVER_EPS
        {
            Some(content_budget)
        } else if content_budget > max_feasible_sum + SOLVER_EPS {
            // Relax soft upper bounds proportionally so table fills exact container width unless
            // hard_max_px was explicitly locked on all columns.
            let any_unlocked_upper = models.iter().enumerate().any(|(i, m)| {
                !m.hidden
                    && input
                        .intrinsics
                        .get(i)
                        .and_then(|ib| ib.hard_max_px)
                        .is_none()
                    && !matches!(
                        m.spec,
                        ColTrackSpec::MinMax(_, _) | ColTrackSpec::MinContent
                    )
            });
            if any_unlocked_upper {
                for (i, m) in models.iter_mut().enumerate() {
                    if !m.hidden
                        && input
                            .intrinsics
                            .get(i)
                            .and_then(|ib| ib.hard_max_px)
                            .is_none()
                    {
                        m.hi = m.hi.max(content_budget);
                    }
                }
                Some(content_budget)
            } else {
                None
            }
        } else {
            // Minimum feasible width exceeds container: solve minimum-energy feasible overflow!
            None
        }
    } else {
        None
    };

    // 4. Solve the Constrained Quadratic Program via Active-Set + Dykstra fallback.
    let (col_widths_px, kkt) = solve_active_set_qp(&models, &span_ineqs, total_eq, &input.config);

    // 5. Compute physical X offsets and table width/overflow.
    let mut col_xs_px = Vec::with_capacity(ncols);
    let mut cursor_x = cs;
    for &w in &col_widths_px {
        col_xs_px.push(cursor_x);
        cursor_x += w + 2.0 * cs;
    }
    let col_sum_px: f64 = col_widths_px.iter().sum();
    let total_width_px = col_sum_px + spacing_overhead;
    let overflow_px = (total_width_px - container_w).max(0.0);

    // 6. Deterministic integer HWPUNIT rounding preserving exact total table width!
    let target_round_total = if overflow_px > SOLVER_EPS || !input.config.fit_exact_container {
        total_width_px
    } else if total_eq.is_some() {
        container_w
    } else {
        total_width_px
    };
    let hwp_widths = round_widths_to_hwp_units(
        &col_widths_px,
        cs,
        target_round_total,
        input.config.rounding_strategy,
        &input.spans,
        input.config.enforce_span_min_after_rounding,
    );

    // 7. Build per-span satisfaction reports and per-column summaries.
    let span_reports: Vec<SpanConstraintStatus> = input
        .spans
        .iter()
        .filter(|s| s.start_col < ncols && s.end_col(ncols) > s.start_col)
        .map(|s| {
            let end = s.end_col(ncols);
            let span_len = end - s.start_col;
            let inner_cs = 2.0 * cs * (span_len.saturating_sub(1) as f64);
            let solved_span = col_widths_px[s.start_col..end].iter().sum::<f64>() + inner_cs;
            let slack = solved_span - s.min_span_px;
            let violated_min = (s.min_span_px - solved_span).max(0.0);
            let violated_max = s.max_span_px.map_or(0.0, |mx| (solved_span - mx).max(0.0));
            SpanConstraintStatus {
                id: s.id,
                start_col: s.start_col,
                end_col: end,
                min_span_px: s.min_span_px,
                preferred_span_px: s.preferred_span_px,
                max_span_px: s.max_span_px,
                solved_span_px: solved_span,
                slack_px: slack,
                is_binding: slack.abs() <= 1e-4,
                violated_by_px: violated_min.max(violated_max),
            }
        })
        .collect();

    let mut rescued_columns = Vec::new();
    let mut effective_tracks = Vec::with_capacity(ncols);
    for (col, m) in models.iter().enumerate() {
        if m.rescued {
            rescued_columns.push(col);
        }
        let solved = col_widths_px[col];
        let solved_hwp = hwp_widths
            .col_widths_hwp
            .get(col)
            .copied()
            .unwrap_or(HwpUnit::ZERO);
        effective_tracks.push(EffectiveTrackSummary {
            col_index: col,
            spec: m.spec,
            lower_bound_px: m.lo,
            upper_bound_px: m.hi,
            target_px: m.target,
            solved_px: solved,
            solved_hwp,
            stiffness: m.alpha,
            lower_bound_active: (solved - m.lo).abs() <= 1e-4,
            upper_bound_active: (solved - m.hi).abs() <= 1e-4,
            rescued_from_collapse: m.rescued,
        });
    }

    ConstrainedColResult {
        col_widths_px,
        col_xs_px,
        total_width_px,
        content_budget_px: content_budget,
        spacing_overhead_px: spacing_overhead,
        overflow_px,
        hwp_widths,
        span_reports,
        kkt,
        rescued_columns,
        effective_tracks,
    }
}

/// Compute column X offsets from a slice of column widths and half-spacing `cell_spacing_px`.
pub fn compute_column_xs_px(col_widths_px: &[f64], cell_spacing_px: f64) -> Vec<f64> {
    let cs = sanitize_non_neg(cell_spacing_px);
    let mut xs = Vec::with_capacity(col_widths_px.len());
    let mut cursor = cs;
    for &w in col_widths_px {
        xs.push(cursor);
        cursor += sanitize_non_neg(w) + 2.0 * cs;
    }
    xs
}

/// Compute spanned horizontal extent covering `[start_col, start_col + col_span)` including
/// internal cell spacing gutters.
pub fn spanned_width_px(
    col_widths_px: &[f64],
    start_col: usize,
    col_span: usize,
    cell_spacing_px: f64,
) -> f64 {
    let ncols = col_widths_px.len();
    if start_col >= ncols {
        return 0.0;
    }
    let end = start_col.saturating_add(col_span.max(1)).min(ncols);
    let span_len = end - start_col;
    let sum_w: f64 = col_widths_px[start_col..end].iter().sum();
    let inner_cs = 2.0 * sanitize_non_neg(cell_spacing_px) * (span_len.saturating_sub(1) as f64);
    sum_w + inner_cs
}

//! Multi-Region Continuous Section Flow & Balanced Column Engine.
//!
//! Handles same-page continuous section breaks ([`SectionBreakKind::Continuous`]) alongside
//! [`SectionBreakKind::NextPage`], [`SectionBreakKind::EvenPage`], [`SectionBreakKind::OddPage`],
//! and [`SectionBreakKind::Column`]. Enables seamless transitions such as:
//!
//! ```text
//! 1-column full-width header
//!   --> 3-column balanced continuous zone (binary-search + discrete line-snap)
//!   --> 2-column asymmetric continuous zone
//! ```
//!
//! all on a **single page**, with exact inter-column separator rules, footnote height
//! reservation, keep-chain / widow-orphan respect, and multi-page overflow tail balancing.
//!
//! 100% pure Rust, zero `unsafe`, 100% `wasm32`-safe.

use crate::model::{BorderLineStyle, ColDef, ColumnDirection};
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};

const FLOW_EPS: f64 = 1e-4;
const DEFAULT_MAX_PAGES: usize = 10_000;

/// Section break transition kind governing how a new section/zone begins relative to the
/// preceding flow cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SectionBreakKind {
    /// Start immediately below the previous zone on the **same page** (balancing the previous
    /// multi-column zone above the break if needed) whenever vertical room permits.
    #[default]
    Continuous,
    /// Flush the current page and start at the top of the next physical page.
    NextPage,
    /// Start at the top of the next **even-numbered** 1-based physical page, inserting a
    /// blank filler page if the immediately following page would be odd.
    EvenPage,
    /// Start at the top of the next **odd-numbered** 1-based physical page, inserting a
    /// blank filler page if the immediately following page would be even.
    OddPage,
    /// Advance to the next column inside a multi-column flow (or promote to a new zone/page
    /// when already positioned in the final column).
    Column,
}

/// Strategy used to distribute flow atoms vertically across multiple columns in a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ColumnBalanceStrategy {
    /// Binary-search minimum feasible height + discrete line-snap refinement (exact minimal
    /// balanced zone height).
    #[default]
    BalancedBinarySearch,
    /// Fill column 0 up to available page height before advancing to column 1, etc.
    GreedyFillLeftToRight,
    /// Balance strictly by line/atom count (`ceil(total_atoms / column_count)` per column).
    EqualLineCount,
    /// Weight target column heights proportionally to each column's relative width (useful for
    /// asymmetric editorial layouts where wider columns can absorb proportionally more lines).
    WeightedProportional,
}

/// Declarative column-zone specification for a section or continuous sub-section band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnZoneSpec {
    pub section_id: u32,
    pub break_kind: SectionBreakKind,
    pub column_count: usize,
    /// Explicit per-column widths in pixels (length == `column_count` when populated).
    pub column_widths_px: Vec<f64>,
    /// Explicit inter-column gutter gaps in pixels (length == `column_count.saturating_sub(1)`).
    pub column_gaps_px: Vec<f64>,
    /// Column fill progression direction (`LeftToRight`, `RightToLeft`, `Mirror`).
    pub direction: ColumnDirection,
    /// Height distribution strategy for multi-column bands.
    pub balance_strategy: ColumnBalanceStrategy,
    /// Extra vertical spacing above this zone when preceded by another continuous zone (px).
    pub top_spacing_px: f64,
    /// Extra vertical spacing below this zone before a following continuous zone (px).
    pub bottom_spacing_px: f64,
    /// Inter-column vertical rule width in pixels (`0.0` = no rule).
    pub separator_rule_width_px: f64,
    /// Optional Hancom vertical line-grid pitch for snapping balanced zone heights (px).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_to_line_grid_px: Option<f64>,
    /// Honor `keep_with_next` and `keep_lines_together` constraints during column splits.
    pub respect_keep_with_next: bool,
    /// Honor widow/orphan guards (minimum 2 lines) during column splits.
    pub respect_widow_orphan: bool,
    /// When `true`, scale atom heights proportionally when placed into columns whose width
    /// differs from `atom.reference_width_px`.
    pub scale_asymmetric_heights: bool,
}

impl Default for ColumnZoneSpec {
    fn default() -> Self {
        Self::single_column(0, SectionBreakKind::Continuous, 540.0)
    }
}

impl ColumnZoneSpec {
    /// Build a 1-column full-width zone.
    pub fn single_column(section_id: u32, break_kind: SectionBreakKind, width_px: f64) -> Self {
        Self {
            section_id,
            break_kind,
            column_count: 1,
            column_widths_px: vec![width_px.max(1.0)],
            column_gaps_px: Vec::new(),
            direction: ColumnDirection::LeftToRight,
            balance_strategy: ColumnBalanceStrategy::GreedyFillLeftToRight,
            top_spacing_px: 0.0,
            bottom_spacing_px: 0.0,
            separator_rule_width_px: 0.0,
            snap_to_line_grid_px: None,
            respect_keep_with_next: true,
            respect_widow_orphan: true,
            scale_asymmetric_heights: false,
        }
    }

    /// Build an equal-width N-column balanced zone spanning `total_width_px` with uniform `gap_px`.
    pub fn equal_columns(
        section_id: u32,
        break_kind: SectionBreakKind,
        column_count: usize,
        total_width_px: f64,
        gap_px: f64,
    ) -> Self {
        let n = column_count.max(1);
        let safe_gap = gap_px.max(0.0);
        let total_gaps = safe_gap * ((n - 1) as f64);
        let col_w = ((total_width_px - total_gaps) / (n as f64)).max(1.0);
        Self {
            section_id,
            break_kind,
            column_count: n,
            column_widths_px: vec![col_w; n],
            column_gaps_px: vec![safe_gap; n.saturating_sub(1)],
            direction: ColumnDirection::LeftToRight,
            balance_strategy: if n > 1 {
                ColumnBalanceStrategy::BalancedBinarySearch
            } else {
                ColumnBalanceStrategy::GreedyFillLeftToRight
            },
            top_spacing_px: 0.0,
            bottom_spacing_px: 0.0,
            separator_rule_width_px: 0.0,
            snap_to_line_grid_px: None,
            respect_keep_with_next: true,
            respect_widow_orphan: true,
            scale_asymmetric_heights: false,
        }
    }

    /// Build an asymmetric multi-column zone with explicit per-column widths and inter-column gaps.
    pub fn asymmetric_columns(
        section_id: u32,
        break_kind: SectionBreakKind,
        column_widths_px: Vec<f64>,
        column_gaps_px: Vec<f64>,
    ) -> Self {
        let n = column_widths_px.len().max(1);
        let widths = if column_widths_px.is_empty() {
            vec![540.0]
        } else {
            column_widths_px.into_iter().map(|w| w.max(1.0)).collect()
        };
        let mut gaps = Vec::with_capacity(n.saturating_sub(1));
        for i in 0..n.saturating_sub(1) {
            let g = column_gaps_px.get(i).copied().unwrap_or(16.0).max(0.0);
            gaps.push(g);
        }
        Self {
            section_id,
            break_kind,
            column_count: n,
            column_widths_px: widths,
            column_gaps_px: gaps,
            direction: ColumnDirection::LeftToRight,
            balance_strategy: if n > 1 {
                ColumnBalanceStrategy::BalancedBinarySearch
            } else {
                ColumnBalanceStrategy::GreedyFillLeftToRight
            },
            top_spacing_px: 0.0,
            bottom_spacing_px: 0.0,
            separator_rule_width_px: 0.0,
            snap_to_line_grid_px: None,
            respect_keep_with_next: true,
            respect_widow_orphan: true,
            scale_asymmetric_heights: false,
        }
    }

    /// Construct a [`ColumnZoneSpec`] directly from a canonical model [`ColDef`] and page content width.
    pub fn from_model_col_def(
        section_id: u32,
        break_kind: SectionBreakKind,
        col_def: &ColDef,
        content_width_px: f64,
    ) -> Self {
        let spans = col_def.resolve_column_spans(HwpUnit::from_px(content_width_px.max(1.0)));
        let n = spans.len().max(1);
        let mut widths = Vec::with_capacity(n);
        let mut gaps = Vec::with_capacity(n.saturating_sub(1));
        for i in 0..n {
            let (x_i, w_i) = spans[i];
            widths.push(w_i.to_px().max(1.0));
            if i + 1 < n {
                let (x_next, _) = spans[i + 1];
                let gap_px = (x_next.to_px() - (x_i.to_px() + w_i.to_px())).max(0.0);
                gaps.push(gap_px);
            }
        }
        let sep_w = if matches!(col_def.separator_line.style, BorderLineStyle::None) {
            0.0
        } else {
            col_def.separator_line.width.to_px().max(0.5)
        };
        Self {
            section_id,
            break_kind,
            column_count: n,
            column_widths_px: widths,
            column_gaps_px: gaps,
            direction: col_def.direction,
            balance_strategy: if n > 1 {
                ColumnBalanceStrategy::BalancedBinarySearch
            } else {
                ColumnBalanceStrategy::GreedyFillLeftToRight
            },
            top_spacing_px: 0.0,
            bottom_spacing_px: 0.0,
            separator_rule_width_px: sep_w,
            snap_to_line_grid_px: None,
            respect_keep_with_next: true,
            respect_widow_orphan: true,
            scale_asymmetric_heights: false,
        }
    }

    /// Resolve horizontal `(x_px, width_px)` geometry for every column in reading order on
    /// `physical_page_number` (1-based; used for `ColumnDirection::Mirror`).
    pub fn resolve_column_x_spans(
        &self,
        content_x_px: f64,
        content_width_px: f64,
        physical_page_number: u32,
    ) -> Vec<(f64, f64)> {
        let n = self.column_count.max(1);
        let mut widths: Vec<f64> = if self.column_widths_px.len() == n {
            self.column_widths_px.iter().map(|w| w.max(1.0)).collect()
        } else {
            let default_gap = self
                .column_gaps_px
                .first()
                .copied()
                .unwrap_or(16.0)
                .max(0.0);
            let total_gap = default_gap * ((n - 1) as f64);
            let w = ((content_width_px - total_gap) / (n as f64)).max(1.0);
            vec![w; n]
        };

        let mut gaps: Vec<f64> = Vec::with_capacity(n.saturating_sub(1));
        for i in 0..n.saturating_sub(1) {
            let g = self.column_gaps_px.get(i).copied().unwrap_or(16.0).max(0.0);
            gaps.push(g);
        }

        // Normalize total span to fit inside `content_width_px` if explicit widths overflow.
        let sum_w: f64 = widths.iter().sum();
        let sum_g: f64 = gaps.iter().sum();
        if sum_w + sum_g > content_width_px + FLOW_EPS && sum_w > FLOW_EPS {
            let avail_for_cols = (content_width_px - sum_g).max(n as f64);
            let scale = avail_for_cols / sum_w;
            for w in &mut widths {
                *w = (*w * scale).max(1.0);
            }
        }

        let mut ltr_spans = Vec::with_capacity(n);
        let mut cursor_x = content_x_px;
        for (i, &w) in widths.iter().enumerate().take(n) {
            ltr_spans.push((cursor_x, w));
            cursor_x += w;
            if let Some(&g) = gaps.get(i) {
                cursor_x += g;
            }
        }

        let reverse_order = match self.direction {
            ColumnDirection::LeftToRight => false,
            ColumnDirection::RightToLeft => true,
            ColumnDirection::Mirror => physical_page_number.is_multiple_of(2),
        };
        if reverse_order {
            ltr_spans.reverse();
        }
        ltr_spans
    }

    /// Compute inter-column vertical rule rectangles centered in each gutter between adjacent
    /// columns at vertical span `[y_top_px, y_top_px + height_px]`.
    pub fn compute_separator_rules(
        &self,
        col_spans: &[(f64, f64)],
        y_top_px: f64,
        height_px: f64,
    ) -> Vec<RectPx> {
        if self.separator_rule_width_px <= FLOW_EPS || col_spans.len() < 2 || height_px <= FLOW_EPS
        {
            return Vec::new();
        }
        let mut sorted: Vec<(f64, f64)> = col_spans.to_vec();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));

        let rule_w = self.separator_rule_width_px;
        let mut rules = Vec::with_capacity(sorted.len() - 1);
        for pair in sorted.windows(2) {
            let left_end = pair[0].0 + pair[0].1;
            let right_start = pair[1].0;
            let mid_x = 0.5 * (left_end + right_start);
            rules.push(RectPx {
                x: mid_x - 0.5 * rule_w,
                y: y_top_px,
                width: rule_w,
                height: height_px,
            });
        }
        rules
    }
}

/// A single discrete flow atom (visual line or atomic block) inside a continuous section zone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoneFlowAtom {
    pub block_id: u64,
    pub line_index: usize,
    pub total_lines_in_block: usize,
    pub height_px: f64,
    pub space_before_px: f64,
    pub space_after_px: f64,
    pub keep_with_next: bool,
    pub keep_lines_together: bool,
    pub widow_orphan: bool,
    pub force_column_break_before: bool,
    pub is_atomic: bool,
    /// Footnote height (px) attached to citations on this line (reserved at page bottom).
    pub footnote_height_px: f64,
    /// Optional reference width (px) used when scaling heights across asymmetric columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_width_px: Option<f64>,
}

impl ZoneFlowAtom {
    /// Construct a standard single-line flow atom.
    pub fn line(
        block_id: u64,
        line_index: usize,
        total_lines_in_block: usize,
        height_px: f64,
    ) -> Self {
        Self {
            block_id,
            line_index,
            total_lines_in_block: total_lines_in_block.max(1),
            height_px: height_px.max(0.0),
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            keep_lines_together: false,
            widow_orphan: false,
            force_column_break_before: false,
            is_atomic: false,
            footnote_height_px: 0.0,
            reference_width_px: None,
        }
    }

    /// Expand a multi-line paragraph block into discrete [`ZoneFlowAtom`] lines.
    #[allow(clippy::too_many_arguments)]
    pub fn expand_paragraph(
        block_id: u64,
        line_heights: &[f64],
        space_before_px: f64,
        space_after_px: f64,
        keep_with_next: bool,
        keep_lines_together: bool,
        widow_orphan: bool,
        force_column_break_before: bool,
    ) -> Vec<Self> {
        let total = line_heights.len();
        if total == 0 {
            return Vec::new();
        }
        line_heights
            .iter()
            .enumerate()
            .map(|(idx, &lh)| Self {
                block_id,
                line_index: idx,
                total_lines_in_block: total,
                height_px: lh.max(0.0),
                space_before_px: if idx == 0 {
                    space_before_px.max(0.0)
                } else {
                    0.0
                },
                space_after_px: if idx + 1 == total {
                    space_after_px.max(0.0)
                } else {
                    0.0
                },
                keep_with_next,
                keep_lines_together,
                widow_orphan,
                force_column_break_before: idx == 0 && force_column_break_before,
                is_atomic: false,
                footnote_height_px: 0.0,
                reference_width_px: None,
            })
            .collect()
    }

    /// Compute effective vertical height of this atom in a column of `col_width_px`,
    /// optionally collapsing `space_before_px` when sitting at the top of a column.
    #[inline]
    pub fn effective_height_px(
        &self,
        col_width_px: f64,
        at_column_top: bool,
        collapse_space_before: bool,
        scale_asymmetric: bool,
    ) -> f64 {
        let sb = if at_column_top && collapse_space_before {
            0.0
        } else {
            self.space_before_px.max(0.0)
        };
        let body_h = if scale_asymmetric
            && let Some(ref_w) = self.reference_width_px
            && ref_w > FLOW_EPS
            && col_width_px > FLOW_EPS
        {
            // Proportional area-preserving height estimate capped conservatively.
            let ratio = (ref_w / col_width_px).clamp(0.5, 2.5);
            self.height_px.max(0.0) * ratio
        } else {
            self.height_px.max(0.0)
        };
        sb + body_h + self.space_after_px.max(0.0)
    }
}

/// A section zone plus its ordered list of flow atoms passed into [`ContinuousSectionSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuousSectionInput {
    pub zone: ColumnZoneSpec,
    pub atoms: Vec<ZoneFlowAtom>,
}

/// Geometry of one column inside a laid-out [`BalancedZoneSlice`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ColumnGeometry {
    pub col_index: usize,
    pub x_px: f64,
    pub width_px: f64,
    pub top_y_px: f64,
    /// Allocated balanced zone height (uniform across columns in the zone band).
    pub height_px: f64,
    /// Actual filled content height inside this column (`<= height_px`).
    pub used_height_px: f64,
    /// Number of atoms placed inside this column.
    pub atom_count: usize,
}

/// Placed position of a single [`ZoneFlowAtom`] inside a [`BalancedZoneSlice`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlacedZoneAtom {
    pub atom_index: usize,
    pub block_id: u64,
    pub line_index: usize,
    pub col_index: usize,
    pub x_px: f64,
    pub y_px: f64,
    pub width_px: f64,
    pub height_px: f64,
    pub footnote_height_px: f64,
}

/// Diagnostic trace recording the binary-search + discrete line-snap convergence for a zone.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ColumnBalanceTrace {
    pub iterations: usize,
    pub lower_bound_px: f64,
    pub upper_bound_px: f64,
    pub converged_height_px: f64,
    pub snapped_height_px: f64,
    pub snap_candidates_tested: usize,
    pub max_col_height_px: f64,
    pub min_col_height_px: f64,
    pub imbalance_px: f64,
    pub feasible: bool,
    pub used_line_snap: bool,
}

/// A single laid-out horizontal band belonging to one section zone on one page.
///
/// Multiple `BalancedZoneSlice`s (e.g., 1-col header, 3-col balanced zone, 2-col asymmetric
/// zone) stack seamlessly top-to-bottom on a single [`ContinuousPageLayout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalancedZoneSlice {
    pub section_id: u32,
    pub zone_band_index: usize,
    pub page_index: usize,
    pub break_kind: SectionBreakKind,
    pub y_start_px: f64,
    pub zone_height_px: f64,
    pub columns: Vec<ColumnGeometry>,
    pub placements: Vec<PlacedZoneAtom>,
    pub separator_lines: Vec<RectPx>,
    pub balance_trace: ColumnBalanceTrace,
    /// Additional footnote height introduced by atoms placed in this zone slice.
    pub footnote_reserved_px: f64,
    pub atom_start_index: usize,
    pub atom_end_index: usize,
    pub is_continuation: bool,
    pub has_overflow_remainder: bool,
}

/// One physical page produced by [`ContinuousSectionSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContinuousPageLayout {
    pub page_index: usize,
    /// 1-based physical sheet number (`page_index + 1`).
    pub physical_page_number: u32,
    /// `true` when inserted automatically to satisfy `EvenPage` or `OddPage` parity.
    pub is_blank_filler: bool,
    pub zones: Vec<BalancedZoneSlice>,
    pub total_used_height_px: f64,
    pub remaining_height_px: f64,
    pub footnote_area_height_px: f64,
}

impl ContinuousPageLayout {
    /// Total number of placed flow atoms across all zones on this page.
    pub fn total_placed_atoms(&self) -> usize {
        self.zones.iter().map(|z| z.placements.len()).sum()
    }
}

/// Complete multi-page output from [`ContinuousSectionSolver::layout_sections`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContinuousFlowResult {
    pub pages: Vec<ContinuousPageLayout>,
    pub total_sections: usize,
    pub same_page_transitions: usize,
    pub blank_filler_pages: usize,
    pub total_balanced_zones: usize,
    pub total_footnote_reserved_px: f64,
}

/// Configuration for [`ContinuousSectionSolver`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ContinuousSectionSolverConfig {
    pub page_width_px: f64,
    pub page_height_px: f64,
    pub content_rect: RectPx,
    pub binary_search_iterations: usize,
    pub binary_search_tolerance_px: f64,
    pub min_zone_height_px: f64,
    pub max_pages: usize,
    pub collapse_space_before_at_col_top: bool,
    pub prefer_line_snap: bool,
    pub footnote_separator_height_px: f64,
}

impl Default for ContinuousSectionSolverConfig {
    fn default() -> Self {
        Self {
            page_width_px: 793.7,
            page_height_px: 1122.5,
            content_rect: RectPx {
                x: 75.6,
                y: 75.6,
                width: 642.5,
                height: 971.3,
            },
            binary_search_iterations: 42,
            binary_search_tolerance_px: 0.05,
            min_zone_height_px: 12.0,
            max_pages: DEFAULT_MAX_PAGES,
            collapse_space_before_at_col_top: true,
            prefer_line_snap: true,
            footnote_separator_height_px: 14.0,
        }
    }
}

/// Internal result of simulating column packing for a candidate target height.
#[derive(Debug, Clone)]
struct ColumnPackSimulation {
    fits_all: bool,
    consumed_atoms: usize,
    col_used_heights: Vec<f64>,
    col_atom_counts: Vec<usize>,
    placements: Vec<PlacedZoneAtom>,
    max_col_height_px: f64,
    min_col_height_px: f64,
    imbalance_px: f64,
    footnote_height_px: f64,
}

/// Cohesive group of consecutive atoms that should avoid internal column splits where possible.
#[derive(Debug, Clone, Copy)]
struct AtomRunUnit {
    start_idx: usize,
    end_idx: usize,
    force_col_break_before: bool,
}

/// Continuous multi-region section flow & binary-search balanced column engine.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct ContinuousSectionSolver {
    pub config: ContinuousSectionSolverConfig,
}

impl ContinuousSectionSolver {
    /// Construct a solver with default A4 configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a solver with explicit configuration.
    pub const fn with_config(config: ContinuousSectionSolverConfig) -> Self {
        Self { config }
    }

    /// Solve balanced column placement for a single slice of atoms within `max_avail_height_px`
    /// using binary search + discrete line-snap refinement.
    #[allow(clippy::too_many_arguments)]
    pub fn solve_zone_slice(
        &self,
        zone: &ColumnZoneSpec,
        atoms: &[ZoneFlowAtom],
        atom_global_offset: usize,
        page_index: usize,
        physical_page_number: u32,
        zone_band_index: usize,
        y_start_px: f64,
        max_avail_height_px: f64,
        page_already_has_footnotes: bool,
        allow_empty_page_relaxation: bool,
    ) -> BalancedZoneSlice {
        let col_spans = zone.resolve_column_x_spans(
            self.config.content_rect.x,
            self.config.content_rect.width,
            physical_page_number,
        );
        let n_cols = col_spans.len().max(1);
        let avail_h = max_avail_height_px.max(0.0);

        if atoms.is_empty() {
            let columns = col_spans
                .iter()
                .enumerate()
                .map(|(c, &(cx, cw))| ColumnGeometry {
                    col_index: c,
                    x_px: cx,
                    width_px: cw,
                    top_y_px: y_start_px,
                    height_px: 0.0,
                    used_height_px: 0.0,
                    atom_count: 0,
                })
                .collect();
            return BalancedZoneSlice {
                section_id: zone.section_id,
                zone_band_index,
                page_index,
                break_kind: zone.break_kind,
                y_start_px,
                zone_height_px: 0.0,
                columns,
                placements: Vec::new(),
                separator_lines: Vec::new(),
                balance_trace: ColumnBalanceTrace {
                    feasible: true,
                    ..ColumnBalanceTrace::default()
                },
                footnote_reserved_px: 0.0,
                atom_start_index: atom_global_offset,
                atom_end_index: atom_global_offset,
                is_continuation: atom_global_offset > 0,
                has_overflow_remainder: false,
            };
        }

        // First test full available page height (accounting for footnotes attached to placed atoms).
        let fn_sep = if page_already_has_footnotes {
            0.0
        } else {
            self.config.footnote_separator_height_px.max(0.0)
        };
        let full_sim = self.simulate_pack_with_footnotes(
            zone,
            atoms,
            atom_global_offset,
            &col_spans,
            y_start_px,
            avail_h,
            avail_h,
            fn_sep,
            allow_empty_page_relaxation,
        );

        let (chosen_sim, trace) = if !full_sim.fits_all {
            // Zone overflows this page: take maximum content that fits in `avail_h`.
            let trace = ColumnBalanceTrace {
                iterations: 1,
                lower_bound_px: full_sim.max_col_height_px,
                upper_bound_px: avail_h,
                converged_height_px: full_sim.max_col_height_px,
                snapped_height_px: full_sim.max_col_height_px,
                snap_candidates_tested: 0,
                max_col_height_px: full_sim.max_col_height_px,
                min_col_height_px: full_sim.min_col_height_px,
                imbalance_px: full_sim.imbalance_px,
                feasible: false,
                used_line_snap: false,
            };
            (full_sim, trace)
        } else if n_cols == 1
            || matches!(
                zone.balance_strategy,
                ColumnBalanceStrategy::GreedyFillLeftToRight
            )
        {
            let h = self.apply_grid_snap(zone, full_sim.max_col_height_px, avail_h);
            let trace = ColumnBalanceTrace {
                iterations: 1,
                lower_bound_px: h,
                upper_bound_px: h,
                converged_height_px: full_sim.max_col_height_px,
                snapped_height_px: h,
                snap_candidates_tested: 1,
                max_col_height_px: full_sim.max_col_height_px,
                min_col_height_px: full_sim.min_col_height_px,
                imbalance_px: full_sim.imbalance_px,
                feasible: true,
                used_line_snap: true,
            };
            (full_sim, trace)
        } else if matches!(zone.balance_strategy, ColumnBalanceStrategy::EqualLineCount) {
            let sim =
                self.pack_equal_line_count(zone, atoms, atom_global_offset, &col_spans, y_start_px);
            let snapped = self.apply_grid_snap(zone, sim.max_col_height_px, avail_h);
            let trace = ColumnBalanceTrace {
                iterations: 1,
                lower_bound_px: sim.min_col_height_px,
                upper_bound_px: sim.max_col_height_px,
                converged_height_px: sim.max_col_height_px,
                snapped_height_px: snapped,
                snap_candidates_tested: 1,
                max_col_height_px: sim.max_col_height_px,
                min_col_height_px: sim.min_col_height_px,
                imbalance_px: sim.imbalance_px,
                feasible: true,
                used_line_snap: true,
            };
            (sim, trace)
        } else {
            // BalancedBinarySearch or WeightedProportional: run binary search + discrete line-snap!
            self.solve_balanced_binary_search_with_snap(
                zone,
                atoms,
                atom_global_offset,
                &col_spans,
                y_start_px,
                avail_h,
                fn_sep,
                full_sim,
            )
        };

        let effective_zone_h = trace
            .snapped_height_px
            .max(chosen_sim.max_col_height_px)
            .min(avail_h.max(chosen_sim.max_col_height_px));

        let columns: Vec<ColumnGeometry> = col_spans
            .iter()
            .enumerate()
            .map(|(c, &(cx, cw))| ColumnGeometry {
                col_index: c,
                x_px: cx,
                width_px: cw,
                top_y_px: y_start_px,
                height_px: effective_zone_h,
                used_height_px: chosen_sim.col_used_heights.get(c).copied().unwrap_or(0.0),
                atom_count: chosen_sim.col_atom_counts.get(c).copied().unwrap_or(0),
            })
            .collect();

        let separator_lines =
            zone.compute_separator_rules(&col_spans, y_start_px, effective_zone_h);

        let consumed = chosen_sim.consumed_atoms;
        let has_overflow = consumed < atoms.len();
        let fn_reserved = if chosen_sim.footnote_height_px > FLOW_EPS {
            chosen_sim.footnote_height_px + fn_sep
        } else {
            0.0
        };

        BalancedZoneSlice {
            section_id: zone.section_id,
            zone_band_index,
            page_index,
            break_kind: zone.break_kind,
            y_start_px,
            zone_height_px: effective_zone_h,
            columns,
            placements: chosen_sim.placements,
            separator_lines,
            balance_trace: trace,
            footnote_reserved_px: fn_reserved,
            atom_start_index: atom_global_offset,
            atom_end_index: atom_global_offset + consumed,
            is_continuation: atom_global_offset > 0,
            has_overflow_remainder: has_overflow,
        }
    }

    /// Lay out an ordered sequence of sections (mixing `Continuous`, `NextPage`, `EvenPage`,
    /// `OddPage`, and `Column` breaks) across pages.
    pub fn layout_sections(&self, sections: &[ContinuousSectionInput]) -> ContinuousFlowResult {
        if sections.is_empty() {
            return ContinuousFlowResult::default();
        }

        let content_top = self.config.content_rect.y;
        let content_height = self.config.content_rect.height.max(1.0);
        let max_pages = self.config.max_pages.max(1);

        let mut pages: Vec<ContinuousPageLayout> = Vec::new();
        let mut current_page_idx: usize = 0;
        let mut cursor_y: f64 = content_top;
        let mut current_zones: Vec<BalancedZoneSlice> = Vec::new();
        let mut current_fn_height: f64 = 0.0;
        let mut same_page_transitions: usize = 0;
        let mut blank_filler_pages: usize = 0;
        let mut total_balanced_zones: usize = 0;
        let mut total_fn_reserved: f64 = 0.0;

        let flush_page = |pages: &mut Vec<ContinuousPageLayout>,
                          page_idx: &mut usize,
                          zones: &mut Vec<BalancedZoneSlice>,
                          cursor_y_ref: &mut f64,
                          fn_h_ref: &mut f64| {
            let used_body = (*cursor_y_ref - content_top).max(0.0);
            let total_used = (used_body + *fn_h_ref).min(content_height);
            let rem = (content_height - total_used).max(0.0);
            pages.push(ContinuousPageLayout {
                page_index: *page_idx,
                physical_page_number: (*page_idx + 1) as u32,
                is_blank_filler: false,
                zones: std::mem::take(zones),
                total_used_height_px: total_used,
                remaining_height_px: rem,
                footnote_area_height_px: *fn_h_ref,
            });
            *page_idx += 1;
            *cursor_y_ref = content_top;
            *fn_h_ref = 0.0;
        };

        let insert_blank_filler =
            |pages: &mut Vec<ContinuousPageLayout>, page_idx: &mut usize, blanks: &mut usize| {
                pages.push(ContinuousPageLayout {
                    page_index: *page_idx,
                    physical_page_number: (*page_idx + 1) as u32,
                    is_blank_filler: true,
                    zones: Vec::new(),
                    total_used_height_px: 0.0,
                    remaining_height_px: content_height,
                    footnote_area_height_px: 0.0,
                });
                *page_idx += 1;
                *blanks += 1;
            };

        for (sec_idx, sec_input) in sections.iter().enumerate() {
            let zone_spec = &sec_input.zone;

            // 1. Apply section break transition rules before laying out this section.
            if sec_idx > 0 {
                match zone_spec.break_kind {
                    SectionBreakKind::Continuous => {
                        let top_pad = zone_spec.top_spacing_px.max(0.0);
                        let avail = (content_top + content_height - current_fn_height)
                            - (cursor_y + top_pad);
                        if avail >= self.config.min_zone_height_px && !current_zones.is_empty() {
                            cursor_y += top_pad;
                            same_page_transitions += 1;
                        } else if !current_zones.is_empty() {
                            flush_page(
                                &mut pages,
                                &mut current_page_idx,
                                &mut current_zones,
                                &mut cursor_y,
                                &mut current_fn_height,
                            );
                        }
                    }
                    SectionBreakKind::NextPage => {
                        if !current_zones.is_empty() || pages.is_empty() {
                            flush_page(
                                &mut pages,
                                &mut current_page_idx,
                                &mut current_zones,
                                &mut cursor_y,
                                &mut current_fn_height,
                            );
                        }
                    }
                    SectionBreakKind::EvenPage => {
                        if !current_zones.is_empty() || pages.is_empty() {
                            flush_page(
                                &mut pages,
                                &mut current_page_idx,
                                &mut current_zones,
                                &mut cursor_y,
                                &mut current_fn_height,
                            );
                        }
                        let next_phys = (current_page_idx + 1) as u32;
                        if !next_phys.is_multiple_of(2) && pages.len() < max_pages {
                            insert_blank_filler(
                                &mut pages,
                                &mut current_page_idx,
                                &mut blank_filler_pages,
                            );
                        }
                    }
                    SectionBreakKind::OddPage => {
                        if !current_zones.is_empty() || pages.is_empty() {
                            flush_page(
                                &mut pages,
                                &mut current_page_idx,
                                &mut current_zones,
                                &mut cursor_y,
                                &mut current_fn_height,
                            );
                        }
                        let next_phys = (current_page_idx + 1) as u32;
                        if next_phys.is_multiple_of(2) && pages.len() < max_pages {
                            insert_blank_filler(
                                &mut pages,
                                &mut current_page_idx,
                                &mut blank_filler_pages,
                            );
                        }
                    }
                    SectionBreakKind::Column => {
                        // Try to stay on the same page as a new column band if room exists;
                        // otherwise advance to the next page.
                        let avail = (content_top + content_height - current_fn_height) - cursor_y;
                        if avail >= self.config.min_zone_height_px && !current_zones.is_empty() {
                            same_page_transitions += 1;
                        } else if !current_zones.is_empty() {
                            flush_page(
                                &mut pages,
                                &mut current_page_idx,
                                &mut current_zones,
                                &mut cursor_y,
                                &mut current_fn_height,
                            );
                        }
                    }
                }
            } else if matches!(zone_spec.break_kind, SectionBreakKind::EvenPage) {
                // First section still honors EvenPage if explicitly configured!
                insert_blank_filler(&mut pages, &mut current_page_idx, &mut blank_filler_pages);
            }

            // 2. Lay out section atoms across one or more pages (balancing each slice).
            let mut offset = 0usize;
            if sec_input.atoms.is_empty() {
                let slice = self.solve_zone_slice(
                    zone_spec,
                    &[],
                    0,
                    current_page_idx,
                    (current_page_idx + 1) as u32,
                    current_zones.len(),
                    cursor_y,
                    (content_top + content_height - current_fn_height - cursor_y).max(0.0),
                    current_fn_height > FLOW_EPS,
                    true,
                );
                current_zones.push(slice);
                continue;
            }

            while offset < sec_input.atoms.len() && pages.len() < max_pages {
                let remaining_slice = &sec_input.atoms[offset..];
                let avail = (content_top + content_height - current_fn_height - cursor_y).max(0.0);
                let is_empty_page = current_zones.is_empty();

                // If remaining height on a non-empty page is too small to fit even 1 atom,
                // flush the page first so the zone starts cleanly on the next page.
                if !is_empty_page && avail < self.config.min_zone_height_px {
                    flush_page(
                        &mut pages,
                        &mut current_page_idx,
                        &mut current_zones,
                        &mut cursor_y,
                        &mut current_fn_height,
                    );
                    continue;
                }

                let slice = self.solve_zone_slice(
                    zone_spec,
                    remaining_slice,
                    offset,
                    current_page_idx,
                    (current_page_idx + 1) as u32,
                    current_zones.len(),
                    cursor_y,
                    avail,
                    current_fn_height > FLOW_EPS,
                    is_empty_page,
                );

                let consumed = slice.atom_end_index - slice.atom_start_index;
                if consumed == 0 && !is_empty_page {
                    // Nothing fit in remaining space on a partially filled page: flush and retry.
                    flush_page(
                        &mut pages,
                        &mut current_page_idx,
                        &mut current_zones,
                        &mut cursor_y,
                        &mut current_fn_height,
                    );
                    continue;
                }

                let advance_atoms = consumed.max(1).min(remaining_slice.len());
                let slice_h = slice.zone_height_px;
                let fn_delta = slice.footnote_reserved_px;
                let overflowed = slice.has_overflow_remainder;

                if zone_spec.column_count > 1 && slice.balance_trace.feasible {
                    total_balanced_zones += 1;
                }
                total_fn_reserved += fn_delta;
                current_fn_height += fn_delta;
                cursor_y += slice_h;
                if !overflowed {
                    cursor_y += zone_spec.bottom_spacing_px.max(0.0);
                }
                current_zones.push(slice);
                offset += advance_atoms;

                if overflowed && offset < sec_input.atoms.len() {
                    flush_page(
                        &mut pages,
                        &mut current_page_idx,
                        &mut current_zones,
                        &mut cursor_y,
                        &mut current_fn_height,
                    );
                }
            }
        }

        if !current_zones.is_empty() {
            flush_page(
                &mut pages,
                &mut current_page_idx,
                &mut current_zones,
                &mut cursor_y,
                &mut current_fn_height,
            );
        }

        ContinuousFlowResult {
            pages,
            total_sections: sections.len(),
            same_page_transitions,
            blank_filler_pages,
            total_balanced_zones,
            total_footnote_reserved_px: total_fn_reserved,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_balanced_binary_search_with_snap(
        &self,
        zone: &ColumnZoneSpec,
        atoms: &[ZoneFlowAtom],
        atom_global_offset: usize,
        col_spans: &[(f64, f64)],
        y_start_px: f64,
        max_avail_h: f64,
        fn_sep_px: f64,
        full_sim: ColumnPackSimulation,
    ) -> (ColumnPackSimulation, ColumnBalanceTrace) {
        let n_cols = col_spans.len().max(1);
        let total_fn = full_sim.footnote_height_px;
        let effective_cap = (max_avail_h
            - if total_fn > FLOW_EPS {
                total_fn + fn_sep_px
            } else {
                0.0
            })
        .max(1.0);

        // Compute tight lower bound: max(tallest single atom, total_content_h / n_cols * 0.90).
        let avg_w: f64 = col_spans.iter().map(|(_, w)| *w).sum::<f64>() / (n_cols as f64);
        let mut total_h = 0.0f64;
        let mut max_atom_h = 0.0f64;
        for atom in atoms {
            let h = atom.effective_height_px(
                avg_w,
                false,
                self.config.collapse_space_before_at_col_top,
                zone.scale_asymmetric_heights,
            );
            total_h += h;
            let h_top = atom.effective_height_px(
                avg_w,
                true,
                self.config.collapse_space_before_at_col_top,
                zone.scale_asymmetric_heights,
            );
            max_atom_h = max_atom_h.max(h_top);
        }

        let mut lo = (total_h / (n_cols as f64) * 0.85).max(max_atom_h);
        let mut hi = full_sim.max_col_height_px.min(effective_cap);
        if lo > hi {
            lo = hi;
        }

        let mut best_sim = full_sim;
        let mut iterations = 0usize;
        let max_iters = self.config.binary_search_iterations.clamp(8, 64);
        let tol = self.config.binary_search_tolerance_px.max(1e-3);

        while iterations < max_iters && (hi - lo) > tol {
            iterations += 1;
            let mid = 0.5 * (lo + hi);
            let sim = self.simulate_pack_with_footnotes(
                zone,
                atoms,
                atom_global_offset,
                col_spans,
                y_start_px,
                mid,
                max_avail_h,
                fn_sep_px,
                false,
            );
            if sim.fits_all {
                hi = mid;
                best_sim = sim;
            } else {
                lo = mid;
            }
        }

        let converged_h = hi;
        let mut snapped_h = best_sim.max_col_height_px;
        let mut snap_candidates_tested = 0usize;
        let mut used_line_snap = false;

        if self.config.prefer_line_snap {
            let candidates = self.collect_discrete_snap_candidates(
                zone,
                atoms,
                col_spans,
                lo,
                converged_h,
                max_atom_h,
                effective_cap,
            );
            let mut best_score = (best_sim.max_col_height_px, best_sim.imbalance_px);
            for cand_h in candidates {
                snap_candidates_tested += 1;
                let sim = self.simulate_pack_with_footnotes(
                    zone,
                    atoms,
                    atom_global_offset,
                    col_spans,
                    y_start_px,
                    cand_h,
                    max_avail_h,
                    fn_sep_px,
                    false,
                );
                if sim.fits_all {
                    let score = (sim.max_col_height_px, sim.imbalance_px);
                    let strictly_shorter = score.0 + 1e-3 < best_score.0;
                    let equal_height_better_balance =
                        (score.0 - best_score.0).abs() <= 1e-3 && score.1 + 1e-3 < best_score.1;
                    if strictly_shorter || equal_height_better_balance {
                        best_score = score;
                        best_sim = sim;
                        snapped_h = cand_h.max(best_sim.max_col_height_px);
                        used_line_snap = true;
                    }
                }
            }
        }

        snapped_h = self.apply_grid_snap(
            zone,
            best_sim.max_col_height_px.max(snapped_h),
            effective_cap,
        );
        let trace = ColumnBalanceTrace {
            iterations,
            lower_bound_px: lo,
            upper_bound_px: converged_h,
            converged_height_px: converged_h,
            snapped_height_px: snapped_h,
            snap_candidates_tested,
            max_col_height_px: best_sim.max_col_height_px,
            min_col_height_px: best_sim.min_col_height_px,
            imbalance_px: best_sim.imbalance_px,
            feasible: true,
            used_line_snap,
        };
        (best_sim, trace)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_discrete_snap_candidates(
        &self,
        zone: &ColumnZoneSpec,
        atoms: &[ZoneFlowAtom],
        col_spans: &[(f64, f64)],
        lo_bound: f64,
        hi_bound: f64,
        max_atom_h: f64,
        effective_cap: f64,
    ) -> Vec<f64> {
        let search_lo = (lo_bound - 1.0).max(0.0);
        let search_hi = (hi_bound + max_atom_h * 1.1).min(effective_cap);
        let mut raw_cands: Vec<f64> = Vec::new();
        raw_cands.push(hi_bound.min(effective_cap));

        // Gather discrete prefix sums starting from column-top positions across each distinct width.
        let mut distinct_widths: Vec<f64> = col_spans.iter().map(|(_, w)| *w).collect();
        distinct_widths.sort_by(f64::total_cmp);
        distinct_widths.dedup_by(|a, b| (*a - *b).abs() < 0.5);

        let max_starts = atoms.len().min(32);
        for &w in &distinct_widths {
            for start in 0..max_starts {
                let mut acc = 0.0f64;
                for (offset, atom) in atoms[start..].iter().enumerate() {
                    let h = atom.effective_height_px(
                        w,
                        offset == 0,
                        self.config.collapse_space_before_at_col_top,
                        zone.scale_asymmetric_heights,
                    );
                    acc += h;
                    if acc > search_hi + FLOW_EPS {
                        break;
                    }
                    if acc >= search_lo - FLOW_EPS {
                        raw_cands.push(acc);
                    }
                }
            }
        }

        if let Some(grid) = zone.snap_to_line_grid_px
            && grid > FLOW_EPS
        {
            let snapped_hi = (hi_bound / grid).ceil() * grid;
            if snapped_hi <= effective_cap + FLOW_EPS {
                raw_cands.push(snapped_hi);
            }
        }

        raw_cands.sort_by(f64::total_cmp);
        raw_cands.dedup_by(|a, b| (*a - *b).abs() < 0.02);
        // Cap candidate evaluation for worst-case O(1) overhead on large zones.
        if raw_cands.len() > 24 {
            raw_cands.truncate(24);
        }
        raw_cands
    }

    /// Pack atoms evenly by count (`ceil(N / C)`) for [`ColumnBalanceStrategy::EqualLineCount`].
    fn pack_equal_line_count(
        &self,
        zone: &ColumnZoneSpec,
        atoms: &[ZoneFlowAtom],
        atom_global_offset: usize,
        col_spans: &[(f64, f64)],
        y_start_px: f64,
    ) -> ColumnPackSimulation {
        let n_cols = col_spans.len().max(1);
        let per_col = atoms.len().div_ceil(n_cols);
        let mut col_used = vec![0.0f64; n_cols];
        let mut col_counts = vec![0usize; n_cols];
        let mut placements = Vec::with_capacity(atoms.len());
        let mut total_fn = 0.0f64;

        for (i, atom) in atoms.iter().enumerate() {
            let col = (i / per_col.max(1)).min(n_cols - 1);
            let (cx, cw) = col_spans[col];
            let at_top = col_counts[col] == 0;
            let h = atom.effective_height_px(
                cw,
                at_top,
                self.config.collapse_space_before_at_col_top,
                zone.scale_asymmetric_heights,
            );
            placements.push(PlacedZoneAtom {
                atom_index: atom_global_offset + i,
                block_id: atom.block_id,
                line_index: atom.line_index,
                col_index: col,
                x_px: cx,
                y_px: y_start_px + col_used[col],
                width_px: cw,
                height_px: h,
                footnote_height_px: atom.footnote_height_px.max(0.0),
            });
            col_used[col] += h;
            col_counts[col] += 1;
            total_fn += atom.footnote_height_px.max(0.0);
        }

        let max_h = col_used.iter().copied().fold(0.0f64, f64::max);
        let min_h = col_used.iter().copied().fold(f64::INFINITY, f64::min);
        let min_h = if min_h.is_finite() { min_h } else { 0.0 };

        ColumnPackSimulation {
            fits_all: true,
            consumed_atoms: atoms.len(),
            col_used_heights: col_used,
            col_atom_counts: col_counts,
            placements,
            max_col_height_px: max_h,
            min_col_height_px: min_h,
            imbalance_px: (max_h - min_h).max(0.0),
            footnote_height_px: total_fn,
        }
    }

    /// Pack atoms into `col_spans` under a candidate column target height `target_col_h` while
    /// enforcing footnote height reservation against `total_page_avail_h`.
    #[allow(clippy::too_many_arguments)]
    fn simulate_pack_with_footnotes(
        &self,
        zone: &ColumnZoneSpec,
        atoms: &[ZoneFlowAtom],
        atom_global_offset: usize,
        col_spans: &[(f64, f64)],
        y_start_px: f64,
        target_col_h: f64,
        total_page_avail_h: f64,
        fn_sep_px: f64,
        allow_empty_page_relaxation: bool,
    ) -> ColumnPackSimulation {
        let n_cols = col_spans.len().max(1);
        let runs = build_cohesive_runs(
            atoms,
            zone.respect_keep_with_next,
            zone.respect_widow_orphan,
        );

        // Compute optional weighted column height caps for `WeightedProportional`.
        let col_caps: Vec<f64> = if matches!(
            zone.balance_strategy,
            ColumnBalanceStrategy::WeightedProportional
        ) && n_cols > 1
        {
            let max_w = col_spans.iter().map(|(_, w)| *w).fold(1.0f64, f64::max);
            col_spans
                .iter()
                .map(|(_, w)| {
                    let weight = (0.75 + 0.25 * (*w / max_w)).clamp(0.75, 1.0);
                    (target_col_h * weight).min(total_page_avail_h)
                })
                .collect()
        } else {
            vec![target_col_h.min(total_page_avail_h); n_cols]
        };

        let mut col_idx = 0usize;
        let mut col_used = vec![0.0f64; n_cols];
        let mut col_counts = vec![0usize; n_cols];
        let mut placements: Vec<PlacedZoneAtom> = Vec::with_capacity(atoms.len());
        let mut consumed = 0usize;
        let mut total_fn_h = 0.0f64;
        let mut overflowed = false;

        for run in runs {
            if run.force_col_break_before && col_counts[col_idx] > 0 {
                if col_idx + 1 < n_cols {
                    col_idx += 1;
                } else {
                    overflowed = true;
                    break;
                }
            }

            let mut placed_run = false;
            while col_idx < n_cols {
                let (cx, cw) = col_spans[col_idx];
                let at_col_top = col_counts[col_idx] == 0;
                let (run_h, run_fn_h) = measure_run_in_column(
                    &atoms[run.start_idx..run.end_idx],
                    cw,
                    at_col_top,
                    self.config.collapse_space_before_at_col_top,
                    zone.scale_asymmetric_heights,
                );

                let new_fn_total = total_fn_h + run_fn_h;
                let fn_reserve = if new_fn_total > FLOW_EPS {
                    new_fn_total + fn_sep_px
                } else {
                    0.0
                };
                let max_body_for_page = (total_page_avail_h - fn_reserve).max(0.0);
                let effective_col_cap = col_caps[col_idx].min(max_body_for_page);
                let new_col_y = col_used[col_idx] + run_h;

                if new_col_y <= effective_col_cap + FLOW_EPS {
                    // Entire cohesive run fits cleanly in this column.
                    let mut y = col_used[col_idx];
                    for (local_i, atom) in atoms[run.start_idx..run.end_idx].iter().enumerate() {
                        let atom_at_top = at_col_top && local_i == 0;
                        let ah = atom.effective_height_px(
                            cw,
                            atom_at_top,
                            self.config.collapse_space_before_at_col_top,
                            zone.scale_asymmetric_heights,
                        );
                        placements.push(PlacedZoneAtom {
                            atom_index: atom_global_offset + run.start_idx + local_i,
                            block_id: atom.block_id,
                            line_index: atom.line_index,
                            col_index: col_idx,
                            x_px: cx,
                            y_px: y_start_px + y,
                            width_px: cw,
                            height_px: ah,
                            footnote_height_px: atom.footnote_height_px.max(0.0),
                        });
                        y += ah;
                        col_counts[col_idx] += 1;
                    }
                    col_used[col_idx] = y;
                    total_fn_h = new_fn_total;
                    consumed = run.end_idx;
                    placed_run = true;
                    break;
                }

                if !at_col_top {
                    // Try placing this cohesive run at the top of the next column.
                    col_idx += 1;
                    continue;
                }

                // We are at the top of an empty column and the cohesive run still doesn't fit!
                // If this run has >1 atom (e.g., oversized keep-chain), relax and split line-by-line.
                if run.end_idx - run.start_idx > 1 {
                    let mut sub_idx = run.start_idx;
                    while sub_idx < run.end_idx && col_idx < n_cols {
                        let (scx, scw) = col_spans[col_idx];
                        let s_at_top = col_counts[col_idx] == 0;
                        let atom = &atoms[sub_idx];
                        let ah = atom.effective_height_px(
                            scw,
                            s_at_top,
                            self.config.collapse_space_before_at_col_top,
                            zone.scale_asymmetric_heights,
                        );
                        let afn = atom.footnote_height_px.max(0.0);
                        let next_fn = total_fn_h + afn;
                        let next_fn_res = if next_fn > FLOW_EPS {
                            next_fn + fn_sep_px
                        } else {
                            0.0
                        };
                        let cap =
                            col_caps[col_idx].min((total_page_avail_h - next_fn_res).max(0.0));
                        if col_used[col_idx] + ah <= cap + FLOW_EPS
                            || (allow_empty_page_relaxation && consumed == 0 && s_at_top)
                        {
                            placements.push(PlacedZoneAtom {
                                atom_index: atom_global_offset + sub_idx,
                                block_id: atom.block_id,
                                line_index: atom.line_index,
                                col_index: col_idx,
                                x_px: scx,
                                y_px: y_start_px + col_used[col_idx],
                                width_px: scw,
                                height_px: ah,
                                footnote_height_px: afn,
                            });
                            col_used[col_idx] += ah;
                            col_counts[col_idx] += 1;
                            total_fn_h = next_fn;
                            sub_idx += 1;
                            consumed = sub_idx;
                        } else if !s_at_top {
                            col_idx += 1;
                        } else {
                            break;
                        }
                    }
                    if sub_idx == run.end_idx {
                        placed_run = true;
                    }
                    break;
                }

                // Single oversized atom at top of empty column: emit for forward progress only if
                // allowed on a blank page and nothing else has been consumed yet.
                if allow_empty_page_relaxation && consumed == 0 {
                    let atom = &atoms[run.start_idx];
                    let ah = atom.effective_height_px(
                        cw,
                        true,
                        self.config.collapse_space_before_at_col_top,
                        zone.scale_asymmetric_heights,
                    );
                    placements.push(PlacedZoneAtom {
                        atom_index: atom_global_offset + run.start_idx,
                        block_id: atom.block_id,
                        line_index: atom.line_index,
                        col_index: col_idx,
                        x_px: cx,
                        y_px: y_start_px + col_used[col_idx],
                        width_px: cw,
                        height_px: ah,
                        footnote_height_px: atom.footnote_height_px.max(0.0),
                    });
                    col_used[col_idx] += ah;
                    col_counts[col_idx] += 1;
                    total_fn_h += atom.footnote_height_px.max(0.0);
                    consumed = run.end_idx;
                    placed_run = true;
                }
                break;
            }

            if !placed_run {
                overflowed = true;
                break;
            }
        }

        let fits_all = !overflowed && consumed == atoms.len();
        let max_h = col_used.iter().copied().fold(0.0f64, f64::max);
        let min_h = col_used.iter().copied().fold(f64::INFINITY, f64::min);
        let min_h = if min_h.is_finite() { min_h } else { 0.0 };

        ColumnPackSimulation {
            fits_all,
            consumed_atoms: consumed,
            col_used_heights: col_used,
            col_atom_counts: col_counts,
            placements,
            max_col_height_px: max_h,
            min_col_height_px: min_h,
            imbalance_px: (max_h - min_h).max(0.0),
            footnote_height_px: total_fn_h,
        }
    }

    #[inline]
    fn apply_grid_snap(&self, zone: &ColumnZoneSpec, height_px: f64, cap_px: f64) -> f64 {
        if let Some(grid) = zone.snap_to_line_grid_px
            && grid > FLOW_EPS
            && height_px > FLOW_EPS
        {
            let snapped = (height_px / grid).ceil() * grid;
            if snapped <= cap_px + FLOW_EPS {
                return snapped;
            }
        }
        height_px
    }
}

/// Group consecutive atoms into indivisible cohesive units respecting `keep_lines_together`,
/// `keep_with_next`, and `widow_orphan` (2-line orphan/widow pairs).
fn build_cohesive_runs(
    atoms: &[ZoneFlowAtom],
    respect_keep: bool,
    respect_widow_orphan: bool,
) -> Vec<AtomRunUnit> {
    let n = atoms.len();
    if n == 0 {
        return Vec::new();
    }

    // Mark whether a break is allowed *before* atom `i` (`can_break[0] = true`).
    let mut can_break = vec![true; n];
    for i in 1..n {
        let prev = &atoms[i - 1];
        let curr = &atoms[i];

        if curr.force_column_break_before {
            can_break[i] = true;
            continue;
        }

        let same_block = prev.block_id == curr.block_id;
        if same_block {
            if respect_keep && (prev.keep_lines_together || prev.is_atomic) {
                can_break[i] = false;
                continue;
            }
            if respect_widow_orphan && prev.widow_orphan {
                let total = prev.total_lines_in_block;
                // Orphan guard: cannot split after line 0 when total >= 2.
                if curr.line_index == 1 && total >= 2 {
                    can_break[i] = false;
                    continue;
                }
                // Widow guard: cannot split right before the final line when total >= 2.
                if curr.line_index + 1 == total && total >= 2 {
                    can_break[i] = false;
                    continue;
                }
            }
        } else if respect_keep && prev.keep_with_next {
            // Keep previous block glued to the start (and orphan-guarded prefix) of next block.
            can_break[i] = false;
        }
    }

    let mut runs = Vec::new();
    let mut start = 0usize;
    for (i, &breakable) in can_break.iter().enumerate().skip(1) {
        if breakable {
            runs.push(AtomRunUnit {
                start_idx: start,
                end_idx: i,
                force_col_break_before: atoms[start].force_column_break_before,
            });
            start = i;
        }
    }
    runs.push(AtomRunUnit {
        start_idx: start,
        end_idx: n,
        force_col_break_before: atoms[start].force_column_break_before,
    });
    runs
}

/// Measure total height and total footnote height of a cohesive atom run in a given column width.
fn measure_run_in_column(
    run_atoms: &[ZoneFlowAtom],
    col_width_px: f64,
    at_column_top: bool,
    collapse_space_before: bool,
    scale_asymmetric: bool,
) -> (f64, f64) {
    let mut total_h = 0.0f64;
    let mut total_fn = 0.0f64;
    for (idx, atom) in run_atoms.iter().enumerate() {
        total_h += atom.effective_height_px(
            col_width_px,
            at_column_top && idx == 0,
            collapse_space_before,
            scale_asymmetric,
        );
        total_fn += atom.footnote_height_px.max(0.0);
    }
    (total_h, total_fn)
}

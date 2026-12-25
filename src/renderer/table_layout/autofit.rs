//! Two-pass Min-Content / Max-Content Auto-Fit Column Width Solver (Campaign 2, §2.2.5).
//!
//! Computes exact column widths for HWP tables when `ColumnSizingMode` is `Auto` or
//! `FitContainer`, or when columns omit explicit declared widths:
//! 1. Per-cell intrinsic measurement (`min_content_w`: longest unbreakable word / inline object /
//!    nested table min width + horizontal padding; `max_content_w`: widest unwrapped paragraph
//!    between explicit `LineBreak`s + horizontal padding).
//! 2. Span-ordered constraint propagation: Pass A (`col_span == 1`), then Pass B (`col_span > 1`
//!    sorted by ascending `col_span`), subtracting enclosed `2 * cell_spacing * (col_span - 1)`
//!    and distributing deficits proportionally across non-explicit spanned columns.
//! 3. Target width allocation within `available_width` with Hancom Fixed vs Auto-Fit priority.

use crate::renderer::table_layout::grid::{CellPadding, GridCellEntry, TableGrid};
use crate::renderer::table_layout::sizing::{
    CellContentMetrics, ColumnSizingMode, ColumnWidthConstraint, PositionedTable,
    RowHeightDistribution, compute_axis_offsets, compute_cell_text_box, compute_vertical_offset,
    solve_row_heights,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const AUTOFIT_EPS: f64 = 1e-6;

/// Default lower clamp for proportionally compressed columns under `FitContainer` (spec §2.2.5).
pub const DEFAULT_MIN_COL_PX: f64 = 4.0;

/// Atomic inline measurement unit inside a table cell for intrinsic width computation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InlineWidthAtom {
    /// A contiguous word or run segment.
    /// - `width_px`: full unsplit width of the word.
    /// - `breakable_char_max_px`: if `Some(w)`, the word is allowed to break mid-word (e.g.
    ///   `BreakLatinWord::BreakWord` or CJK character break) so its min-content contribution is `w`.
    Word {
        width_px: f64,
        breakable_char_max_px: Option<f64>,
    },
    /// Collapsible/breakable inter-word whitespace (contributes to `max_content_w`, not `min_content_w`).
    Space { width_px: f64 },
    /// Indivisible inline object (picture, equation, inline shape).
    InlineObject { width_px: f64 },
    /// Recursive nested table with its own solved `(min_content_w, max_content_w)`.
    NestedTable {
        min_content_w: f64,
        max_content_w: f64,
    },
    /// Explicit hard line break or paragraph boundary resetting the unwrapped line accumulator.
    LineBreak,
}

/// Measured intrinsic horizontal width demands for a single cell (indexed by `GridCellEntry::cell_index`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CellIntrinsicDemand {
    /// Minimum outer width (longest unbreakable word/object + horizontal cell padding).
    pub min_content_w: f64,
    /// Preferred unwrapped outer width (longest paragraph line + horizontal cell padding).
    pub max_content_w: f64,
    /// Optional explicit declared cell width override (overrides `GridCellEntry::declared_width` when set).
    pub explicit_width: Option<f64>,
}

impl CellIntrinsicDemand {
    pub fn new(min_content_w: f64, max_content_w: f64) -> Self {
        let min_w = min_content_w.max(0.0);
        let max_w = max_content_w.max(min_w);
        Self {
            min_content_w: min_w,
            max_content_w: max_w,
            explicit_width: None,
        }
    }

    pub fn with_explicit(mut self, explicit_width: f64) -> Self {
        if explicit_width.is_finite() && explicit_width > AUTOFIT_EPS {
            self.explicit_width = Some(explicit_width);
        }
        self
    }
}

/// Compute a cell's [`CellIntrinsicDemand`] from an ordered stream of [`InlineWidthAtom`]s
/// and the cell's horizontal [`CellPadding`].
pub fn measure_cell_intrinsic_from_atoms(
    atoms: &[InlineWidthAtom],
    padding: CellPadding,
) -> CellIntrinsicDemand {
    let mut min_inner = 0.0f64;
    let mut max_inner = 0.0f64;
    let mut cur_line = 0.0f64;

    for atom in atoms {
        match *atom {
            InlineWidthAtom::Word {
                width_px,
                breakable_char_max_px,
            } => {
                let w = width_px.max(0.0);
                let atom_min = breakable_char_max_px
                    .map(|c| c.max(0.0).min(w))
                    .unwrap_or(w);
                min_inner = min_inner.max(atom_min);
                cur_line += w;
                max_inner = max_inner.max(cur_line);
            }
            InlineWidthAtom::Space { width_px } => {
                let w = width_px.max(0.0);
                cur_line += w;
                max_inner = max_inner.max(cur_line);
            }
            InlineWidthAtom::InlineObject { width_px } => {
                let w = width_px.max(0.0);
                min_inner = min_inner.max(w);
                cur_line += w;
                max_inner = max_inner.max(cur_line);
            }
            InlineWidthAtom::NestedTable {
                min_content_w,
                max_content_w,
            } => {
                let nt_min = min_content_w.max(0.0);
                let nt_max = max_content_w.max(nt_min);
                min_inner = min_inner.max(nt_min);
                // Nested table behaves as a block inside the cell.
                max_inner = max_inner.max(cur_line).max(nt_max);
                cur_line = 0.0;
            }
            InlineWidthAtom::LineBreak => {
                max_inner = max_inner.max(cur_line);
                cur_line = 0.0;
            }
        }
    }

    max_inner = max_inner.max(cur_line).max(min_inner);
    let pad_h = padding.horiz();
    CellIntrinsicDemand {
        min_content_w: min_inner + pad_h,
        max_content_w: max_inner + pad_h,
        explicit_width: None,
    }
}

/// Convenience intrinsic measurer for raw cell text honoring Hancom `BreakLatinWord` and
/// `BreakNonLatinWord` policies (using `latin_char_px` for ASCII/Latin and `cjk_char_px` for wide chars).
pub fn measure_cell_intrinsic_from_text(
    text: &str,
    latin_char_px: f64,
    cjk_char_px: f64,
    break_latin_word: bool,
    break_non_latin_word: bool,
    padding: CellPadding,
) -> CellIntrinsicDemand {
    let latin_w = latin_char_px.max(0.0);
    let cjk_w = cjk_char_px.max(0.0);
    let mut atoms = Vec::new();

    for (line_idx, line) in text.split('\n').enumerate() {
        if line_idx > 0 {
            atoms.push(InlineWidthAtom::LineBreak);
        }
        let mut word_w = 0.0f64;
        let mut word_max_char = 0.0f64;
        let mut word_is_latin = true;

        let flush_word =
            |atoms: &mut Vec<InlineWidthAtom>, w: &mut f64, max_c: &mut f64, is_lat: &mut bool| {
                if *w > 0.0 {
                    let breakable = if *is_lat {
                        break_latin_word
                    } else {
                        break_non_latin_word
                    };
                    atoms.push(InlineWidthAtom::Word {
                        width_px: *w,
                        breakable_char_max_px: breakable.then_some(*max_c),
                    });
                    *w = 0.0;
                    *max_c = 0.0;
                    *is_lat = true;
                }
            };

        for ch in line.chars() {
            if ch.is_whitespace() {
                flush_word(
                    &mut atoms,
                    &mut word_w,
                    &mut word_max_char,
                    &mut word_is_latin,
                );
                atoms.push(InlineWidthAtom::Space {
                    width_px: latin_w * 0.5,
                });
                continue;
            }
            let is_wide = is_east_asian_wide(ch);
            let cw = if is_wide { cjk_w } else { latin_w };
            if is_wide {
                // CJK characters break naturally between characters when break_non_latin_word is true.
                if break_non_latin_word {
                    flush_word(
                        &mut atoms,
                        &mut word_w,
                        &mut word_max_char,
                        &mut word_is_latin,
                    );
                    atoms.push(InlineWidthAtom::Word {
                        width_px: cw,
                        breakable_char_max_px: Some(cw),
                    });
                } else {
                    if word_w > 0.0 && word_is_latin {
                        flush_word(
                            &mut atoms,
                            &mut word_w,
                            &mut word_max_char,
                            &mut word_is_latin,
                        );
                    }
                    word_is_latin = false;
                    word_w += cw;
                    word_max_char = word_max_char.max(cw);
                }
            } else {
                if word_w > 0.0 && !word_is_latin {
                    flush_word(
                        &mut atoms,
                        &mut word_w,
                        &mut word_max_char,
                        &mut word_is_latin,
                    );
                }
                word_w += cw;
                word_max_char = word_max_char.max(cw);
            }
        }
        flush_word(
            &mut atoms,
            &mut word_w,
            &mut word_max_char,
            &mut word_is_latin,
        );
    }

    measure_cell_intrinsic_from_atoms(&atoms, padding)
}

#[inline]
fn is_east_asian_wide(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE6F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x20000..=0x2FA1F
    )
}

/// Configuration for [`solve_autofit_columns`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AutoFitConfig {
    /// Available container width in pixels.
    pub available_width: f64,
    /// Optional explicit table target width (e.g. `Table.width` in HWP). When `Some(w)` and
    /// `w > total_max` under `Auto`/`FitContainer`, surplus width is distributed proportionally.
    pub explicit_table_width: Option<f64>,
    /// Table `cell_spacing` in pixels (`2 * cell_spacing` between adjacent cells, `cell_spacing` outer).
    pub cell_spacing: f64,
    /// Sizing policy (`Fixed`, `Auto`, `FitContainer`).
    pub mode: ColumnSizingMode,
    /// Minimum pixel width floor for proportionally compressed columns (default `4.0`).
    pub min_col_px: f64,
    /// When `true` (default), single-column declared cell widths (`GridCellEntry::declared_width`)
    /// act as Hancom explicit column widths under `Fixed` and serve as preferred fixed columns
    /// before flexible columns compress under `Auto`/`FitContainer`.
    pub respect_declared_cell_widths: bool,
}

impl Default for AutoFitConfig {
    fn default() -> Self {
        Self {
            available_width: 600.0,
            explicit_table_width: None,
            cell_spacing: 0.0,
            mode: ColumnSizingMode::Auto,
            min_col_px: DEFAULT_MIN_COL_PX,
            respect_declared_cell_widths: true,
        }
    }
}

/// Diagnostic and geometric output of [`solve_autofit_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoFitColumnSummary {
    /// Resolved per-column min-content widths (after span propagation).
    pub col_min: Vec<f64>,
    /// Resolved per-column max-content widths (after span propagation).
    pub col_max: Vec<f64>,
    /// Per-column explicit widths discovered from constraints, unified splits, or declared cells.
    pub col_explicit: Vec<Option<f64>>,
    /// Total spacing overhead `2 * cell_spacing * col_count`.
    pub spacing_overhead: f64,
    /// Total table min-content width (`sum(col_min) + spacing_overhead`).
    pub total_min: f64,
    /// Total table max-content width (`sum(col_max) + spacing_overhead`).
    pub total_max: f64,
    /// Final solved column widths.
    pub solved_widths: Vec<f64>,
    /// Final total table width (`sum(solved_widths) + spacing_overhead`).
    pub total_width: f64,
    /// `true` if Case 3 proportional compression was triggered to fit within `available_width`.
    pub scaled_to_fit: bool,
}

/// Two-pass Min-Content / Max-Content Auto-Fit Column Width Solver (spec §2.2.5).
///
/// - `grid`: canonical 2D occupancy grid.
/// - `cell_demands`: optional per-cell intrinsic demands indexed by `GridCellEntry::cell_index`.
/// - `column_constraints`: optional per-column explicit/intrinsic constraints indexed by column.
/// - `config`: container width, explicit table width, spacing, and Fixed vs Auto-Fit priority.
pub fn solve_autofit_columns(
    grid: &TableGrid,
    cell_demands: &[CellIntrinsicDemand],
    column_constraints: &[ColumnWidthConstraint],
    config: &AutoFitConfig,
) -> AutoFitColumnSummary {
    let ncols = grid.col_count.max(1);
    let cs = config.cell_spacing.max(0.0);
    let spacing_overhead = 2.0 * cs * (ncols as f64);
    let min_floor = config.min_col_px.max(1.0);

    let mut col_min = vec![0.0f64; ncols];
    let mut col_max = vec![0.0f64; ncols];
    let mut col_explicit: Vec<Option<f64>> = vec![None; ncols];

    // Seed from irregular unified sub-column widths and explicit column constraints.
    if grid.unified_col_widths.len() == ncols {
        for (c, &w) in grid.unified_col_widths.iter().enumerate() {
            if w > AUTOFIT_EPS {
                col_explicit[c] = Some(w);
            }
        }
    }
    for (c, cons) in column_constraints.iter().enumerate().take(ncols) {
        let lo = cons.min_width.max(0.0);
        let hi = cons.max_width.max(lo);
        col_min[c] = col_min[c].max(lo);
        col_max[c] = col_max[c].max(hi);
        if let Some(ew) = cons.explicit_width
            && ew.is_finite()
            && ew > AUTOFIT_EPS
        {
            col_explicit[c] = Some(ew);
        }
    }

    // Pass A: Single-column cells (`col_span == 1`).
    for cell in &grid.cells {
        if cell.col_span != 1 || cell.origin_col >= ncols {
            continue;
        }
        let c = cell.origin_col;
        let demand = cell_demands.get(cell.cell_index).copied();

        if let Some(d) = demand {
            let min_w = d.min_content_w.max(0.0);
            let max_w = d.max_content_w.max(min_w);
            col_min[c] = col_min[c].max(min_w);
            col_max[c] = col_max[c].max(max_w);
            if let Some(ew) = d.explicit_width
                && ew > AUTOFIT_EPS
            {
                col_explicit[c] = Some(col_explicit[c].map_or(ew, |prev| prev.max(ew)));
            }
        }

        if (config.mode == ColumnSizingMode::Fixed || config.respect_declared_cell_widths)
            && cell.declared_width > AUTOFIT_EPS
        {
            col_explicit[c] =
                Some(col_explicit[c].map_or(cell.declared_width, |p| p.max(cell.declared_width)));
        }
    }

    // Fold explicit widths into min/max baselines according to mode:
    // - Under Fixed: explicit width locks both min and max (unless intrinsic min exceeds only when no explicit).
    // - Under Auto / FitContainer: explicit width acts as preferred max (and min floor if no intrinsic demand).
    for c in 0..ncols {
        if let Some(ew) = col_explicit[c] {
            match config.mode {
                ColumnSizingMode::Fixed => {
                    col_min[c] = ew;
                    col_max[c] = ew;
                }
                ColumnSizingMode::Auto | ColumnSizingMode::FitContainer => {
                    if col_max[c] <= AUTOFIT_EPS {
                        col_min[c] = col_min[c].max(ew);
                        col_max[c] = ew;
                    } else {
                        col_max[c] = col_max[c].max(ew);
                        // Preserve intrinsic min_content_w so explicit width can still compress cleanly
                        // down to min_content_w if container is narrow, unless intrinsic min was 0.
                        if col_min[c] <= AUTOFIT_EPS {
                            col_min[c] = ew;
                        }
                    }
                }
            }
        }
        col_max[c] = col_max[c].max(col_min[c]);
    }

    // Pass B: Multi-column spanned cells (`col_span > 1`), sorted by ascending `col_span`.
    let mut spanned_cells: Vec<&GridCellEntry> =
        grid.cells.iter().filter(|c| c.col_span > 1).collect();
    spanned_cells.sort_by_key(|c| (c.col_span, c.origin_row, c.origin_col));

    for cell in spanned_cells {
        let start = cell.origin_col;
        let end = cell.end_col().min(ncols);
        if start >= end {
            continue;
        }
        let span_n = end - start;
        let inner_spacing = 2.0 * cs * (span_n.saturating_sub(1) as f64);

        let demand = cell_demands.get(cell.cell_index).copied();
        let mut req_min = demand.map_or(0.0, |d| d.min_content_w.max(0.0));
        let mut req_max = demand.map_or(0.0, |d| d.max_content_w.max(req_min));

        let cell_explicit = demand.and_then(|d| d.explicit_width).or_else(|| {
            ((config.mode == ColumnSizingMode::Fixed || config.respect_declared_cell_widths)
                && cell.declared_width > AUTOFIT_EPS)
                .then_some(cell.declared_width)
        });
        if let Some(ew) = cell_explicit {
            if config.mode == ColumnSizingMode::Fixed {
                req_min = req_min.max(ew);
                req_max = req_max.max(ew);
            } else {
                req_max = req_max.max(ew);
                if req_min <= AUTOFIT_EPS {
                    req_min = ew;
                }
            }
        }

        let net_min = (req_min - inner_spacing).max(0.0);
        let net_max = (req_max - inner_spacing).max(net_min);

        let cur_min_sum: f64 = col_min[start..end].iter().sum();
        if net_min > cur_min_sum + AUTOFIT_EPS {
            distribute_span_deficit(
                &mut col_min[start..end],
                &col_explicit[start..end],
                net_min - cur_min_sum,
            );
        }

        // Ensure col_max >= col_min before max-content propagation.
        for c in start..end {
            col_max[c] = col_max[c].max(col_min[c]);
        }

        let cur_max_sum: f64 = col_max[start..end].iter().sum();
        if net_max > cur_max_sum + AUTOFIT_EPS {
            distribute_span_deficit(
                &mut col_max[start..end],
                &col_explicit[start..end],
                net_max - cur_max_sum,
            );
        }
    }

    let total_min: f64 = col_min.iter().sum::<f64>() + spacing_overhead;
    let total_max: f64 = col_max.iter().sum::<f64>() + spacing_overhead;

    // Step 3: Target width allocation honoring Hancom Fixed vs Auto-Fit priority.
    let (solved_widths, scaled_to_fit) = allocate_target_widths(
        ncols,
        &col_min,
        &col_max,
        &col_explicit,
        spacing_overhead,
        min_floor,
        config,
    );

    let total_width = solved_widths.iter().sum::<f64>() + spacing_overhead;

    AutoFitColumnSummary {
        col_min,
        col_max,
        col_explicit,
        spacing_overhead,
        total_min,
        total_max,
        solved_widths,
        total_width,
        scaled_to_fit,
    }
}

/// Distribute `deficit` across a spanned slice of columns, preferring non-explicit columns
/// proportionally to their existing values (or equally if all zero), falling back to all
/// columns in the span if every spanned column is explicit.
fn distribute_span_deficit(col_vals: &mut [f64], col_explicit: &[Option<f64>], deficit: f64) {
    if deficit <= AUTOFIT_EPS || col_vals.is_empty() {
        return;
    }

    let flex_indices: Vec<usize> = col_explicit
        .iter()
        .enumerate()
        .filter_map(|(i, ew)| ew.is_none().then_some(i))
        .collect();

    let targets: Vec<usize> = if !flex_indices.is_empty() {
        flex_indices
    } else {
        (0..col_vals.len()).collect()
    };

    let weight_sum: f64 = targets.iter().map(|&i| col_vals[i].max(0.0)).sum();
    if weight_sum > AUTOFIT_EPS {
        for &i in &targets {
            col_vals[i] += deficit * (col_vals[i].max(0.0) / weight_sum);
        }
    } else {
        let share = deficit / (targets.len() as f64);
        for &i in &targets {
            col_vals[i] += share;
        }
    }
}

fn allocate_target_widths(
    ncols: usize,
    col_min: &[f64],
    col_max: &[f64],
    col_explicit: &[Option<f64>],
    spacing_overhead: f64,
    min_floor: f64,
    config: &AutoFitConfig,
) -> (Vec<f64>, bool) {
    let sum_min: f64 = col_min.iter().sum();
    let sum_max: f64 = col_max.iter().sum();

    // Hancom Fixed priority: preserve explicit column widths verbatim, only auto-sizing
    // unresolved columns into the remaining container budget.
    if config.mode == ColumnSizingMode::Fixed {
        let mut solved = vec![0.0f64; ncols];
        let mut explicit_sum = 0.0f64;
        let mut auto_indices = Vec::new();
        for c in 0..ncols {
            if let Some(ew) = col_explicit[c] {
                let w = ew.max(col_min[c]).max(min_floor);
                solved[c] = w;
                explicit_sum += w;
            } else {
                auto_indices.push(c);
            }
        }

        if !auto_indices.is_empty() {
            let target_total = config
                .explicit_table_width
                .filter(|w| w.is_finite() && *w > AUTOFIT_EPS)
                .unwrap_or(config.available_width);
            let rem = (target_total - spacing_overhead - explicit_sum).max(0.0);
            let auto_min: f64 = auto_indices.iter().map(|&c| col_min[c]).sum();
            let auto_max: f64 = auto_indices.iter().map(|&c| col_max[c]).sum();

            if auto_max <= AUTOFIT_EPS {
                let eq = if rem > AUTOFIT_EPS {
                    (rem / (auto_indices.len() as f64)).max(min_floor)
                } else {
                    20.0f64.max(min_floor)
                };
                for c in auto_indices {
                    solved[c] = eq;
                }
            } else if rem <= auto_min + AUTOFIT_EPS {
                for c in auto_indices {
                    solved[c] = col_min[c].max(min_floor);
                }
            } else if rem < auto_max {
                let ratio = (rem - auto_min) / (auto_max - auto_min);
                for c in auto_indices {
                    solved[c] = (col_min[c] + (col_max[c] - col_min[c]) * ratio).max(min_floor);
                }
            } else {
                for c in auto_indices {
                    solved[c] = col_max[c].max(min_floor);
                }
            }
        }

        return (solved, false);
    }

    // Auto and FitContainer modes.
    let avail_cols = (config.available_width - spacing_overhead).max(0.0);
    let explicit_cols_target = config
        .explicit_table_width
        .filter(|w| w.is_finite() && *w > AUTOFIT_EPS)
        .map(|w| (w - spacing_overhead).max(0.0));

    // Effective target budget for Case 1 / Case 2 / Case 3:
    // If available_width is positive, clamp any explicit_table_width to available_width under FitContainer.
    let target_cols = match explicit_cols_target {
        Some(et)
            if config.mode == ColumnSizingMode::FitContainer
                && config.available_width > AUTOFIT_EPS =>
        {
            et.min(avail_cols)
        }
        Some(et) => et,
        None => avail_cols,
    };

    // Degenerate zero-demand table: divide target equally.
    if sum_max <= AUTOFIT_EPS {
        let eq = if target_cols > AUTOFIT_EPS {
            (target_cols / (ncols as f64)).max(min_floor)
        } else {
            20.0f64.max(min_floor)
        };
        return (vec![eq; ncols], false);
    }

    // Case 1: M_max <= W_target -> use col_max, and distribute surplus if explicit_table_width > M_max.
    if sum_max <= target_cols + AUTOFIT_EPS {
        let mut solved: Vec<f64> = col_max.iter().map(|&w| w.max(min_floor)).collect();
        let base_sum: f64 = solved.iter().sum();
        if let Some(et) = explicit_cols_target {
            let clamped_et = if config.mode == ColumnSizingMode::FitContainer
                && config.available_width > AUTOFIT_EPS
            {
                et.min(avail_cols)
            } else {
                et
            };
            if clamped_et > base_sum + AUTOFIT_EPS {
                let surplus = clamped_et - base_sum;
                distribute_span_deficit(&mut solved, col_explicit, surplus);
            }
        }
        return (solved, false);
    }

    // Case 2: M_min <= W_target < M_max -> linear interpolation between col_min and col_max.
    if sum_min <= target_cols + AUTOFIT_EPS {
        let denom = (sum_max - sum_min).max(AUTOFIT_EPS);
        let alpha = ((target_cols - sum_min) / denom).clamp(0.0, 1.0);
        let solved: Vec<f64> = (0..ncols)
            .map(|c| (col_min[c] + (col_max[c] - col_min[c]) * alpha).max(min_floor))
            .collect();
        return (solved, false);
    }

    // Case 3: W_target < M_min.
    // Under FitContainer (or Auto when overflowing available_width), proportionally scale down
    // clamped at `min_floor`.
    let scale_target = if config.available_width > AUTOFIT_EPS {
        avail_cols
    } else {
        target_cols
    };
    if scale_target > AUTOFIT_EPS && sum_min > AUTOFIT_EPS {
        let scale = scale_target / sum_min;
        let solved: Vec<f64> = col_min
            .iter()
            .map(|&w| (w * scale).max(min_floor))
            .collect();
        (solved, true)
    } else {
        let solved: Vec<f64> = col_min.iter().map(|&w| w.max(min_floor)).collect();
        (solved, false)
    }
}

/// Lay out a [`TableGrid`] into a complete [`PositionedTable`] using [`solve_autofit_columns`]
/// for column widths and two-pass [`solve_row_heights`] for row heights.
pub fn position_table_autofit(
    grid: TableGrid,
    cell_demands: &[CellIntrinsicDemand],
    column_constraints: &[ColumnWidthConstraint],
    cell_metrics: &[CellContentMetrics],
    config: &AutoFitConfig,
    row_dist: RowHeightDistribution,
) -> (PositionedTable, AutoFitColumnSummary) {
    let cs = config.cell_spacing.max(0.0);
    let summary = solve_autofit_columns(&grid, cell_demands, column_constraints, config);
    let col_widths = summary.solved_widths.clone();
    let row_heights = solve_row_heights(&grid, cell_metrics, cs, row_dist);

    let (col_xs, total_width) = compute_axis_offsets(&col_widths, cs);
    let (row_ys, total_height) = compute_axis_offsets(&row_heights, cs);

    let mut cell_rects = Vec::with_capacity(grid.cells.len());
    let mut cell_text_boxes = Vec::with_capacity(grid.cells.len());
    let mut cell_valign_offsets = Vec::with_capacity(grid.cells.len());

    for cell in &grid.cells {
        let c0 = cell.origin_col;
        let c1 = cell.end_col().min(col_widths.len());
        let r0 = cell.origin_row;
        let r1 = cell.end_row().min(row_heights.len());

        let x = col_xs.get(c0).copied().unwrap_or(0.0);
        let y = row_ys.get(r0).copied().unwrap_or(0.0);
        let w = if c0 < c1 {
            let sum: f64 = col_widths[c0..c1].iter().sum();
            sum + 2.0 * cs * ((c1 - c0).saturating_sub(1) as f64)
        } else {
            0.0
        };
        let h = if r0 < r1 {
            let sum: f64 = row_heights[r0..r1].iter().sum();
            sum + 2.0 * cs * ((r1 - r0).saturating_sub(1) as f64)
        } else {
            0.0
        };

        let rect = RectPx {
            x,
            y,
            width: w,
            height: h,
        };
        let text_box = compute_cell_text_box(rect, cell.padding, cell.rotation);
        let measured_h = cell_metrics
            .get(cell.cell_index)
            .map_or(0.0, |m| m.content_height.max(0.0));
        let valign_offset =
            compute_vertical_offset(text_box.measure_height, measured_h, cell.vertical_align);

        cell_rects.push(rect);
        cell_text_boxes.push(text_box);
        cell_valign_offsets.push(valign_offset);
    }

    let positioned = PositionedTable {
        grid,
        col_widths,
        col_xs,
        row_heights,
        row_ys,
        cell_rects,
        cell_text_boxes,
        cell_valign_offsets,
        total_width,
        total_height,
        cell_spacing: cs,
    };

    (positioned, summary)
}

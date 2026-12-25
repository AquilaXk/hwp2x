//! Advanced multi-column newspaper & magazine flow composer (Wave 17, 100% WASM-safe).
//!
//! Provides:
//! - Spanning headlines (`ColumnSpan::All` / `ColumnSpan::Count(k)`) slicing 2/3/4-column
//!   newspaper flows into balanced upper and lower column sub-bands (via exact DP
//!   [`balance_columns`]), with optional `CompanionFlow` for asymmetric magazine partial spans.
//! - Split-column callouts (`SplitColumnSpec`) subdividing a single parent column into balanced
//!   mini-columns (pull-quotes, callout boxes, compact multi-column lists).
//! - Dual-rail margin-note placement (`Left`, `Right`, `Outer`, `Inner`, `AutoDual`) with
//!   duplex verso/recto rail flipping, collision avoidance, and upward spring compaction.

use crate::model::FootnotePlacement;
use crate::renderer::layout_v2::solver::balance::{
    ColumnBalanceConfig, ColumnBalanceItem, balance_columns,
};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

const EPS: f64 = 1e-6;

#[inline]
fn sanitize_nonneg(v: f64) -> f64 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn sanitize_coord(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

// ============================================================================
// Part 1: Spanning Headlines, Sub-Band Balancing & Split-Column Callouts
// ============================================================================

/// Column spanning directive for headlines, banners, figures, or callout headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColumnSpan {
    /// Normal single-column item.
    #[default]
    Single,
    /// Span exactly `k` adjacent columns (clamped to `1..=column_count`).
    Count(usize),
    /// Span all columns across the full grid width.
    All,
}

impl ColumnSpan {
    /// Resolve concrete column count spanned within a `total_columns`-column grid.
    #[inline]
    pub fn resolved_span(self, total_columns: usize) -> usize {
        let max_cols = total_columns.max(1);
        match self {
            Self::Single => 1,
            Self::Count(k) => k.clamp(1, max_cols),
            Self::All => max_cols,
        }
    }
}

/// Strategy when a partial span (`1 < k < column_count`) slices a multi-column grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PartialSpanMode {
    /// Clean horizontal band slice: upper balanced band -> `k`-column headline -> lower balanced band.
    #[default]
    SliceBand,
    /// Magazine asymmetric flow: `k`-column headline occupies `[start..start+k]` at band top while
    /// the remaining `N - k` companion columns flow alongside it starting at the headline's top Y.
    CompanionFlow,
}

/// Column width distribution across a newspaper grid.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ColumnWidthSpec {
    #[default]
    Equal,
    /// Proportional weights (e.g., `[1.0, 2.0, 1.0]`).
    Weights(Vec<f64>),
    /// Explicit widths in CSS pixels (scaled proportionally if sum exceeds usable width).
    ExplicitPx(Vec<f64>),
}

/// Configuration for composing multi-column newspaper pages with spanning headlines and callouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewspaperGridConfig {
    /// Page body rectangle available for the multi-column flow.
    pub area: RectPx,
    /// Number of columns (`2`, `3`, `4`, or any `>= 1`).
    pub column_count: usize,
    /// Horizontal gutter between adjacent columns (px).
    pub column_gap_px: f64,
    #[serde(default)]
    pub width_spec: ColumnWidthSpec,
    /// Balance upper and lower column sub-bands using exact DP height balancing (default `true`).
    #[serde(default = "default_true")]
    pub balance_sub_bands: bool,
    /// Vertical breathing space between spanning headlines and adjacent column sub-bands (px).
    #[serde(default = "default_sub_band_gap")]
    pub sub_band_gap_px: f64,
    #[serde(default)]
    pub partial_span_mode: PartialSpanMode,
    #[serde(default)]
    pub footnote_placement: FootnotePlacement,
    #[serde(default = "default_fn_sep")]
    pub footnote_separator_height_px: f64,
    /// Emit vertical separator rule coordinates between columns inside each multi-column sub-band.
    #[serde(default)]
    pub separator_rule: bool,
}

fn default_true() -> bool {
    true
}

fn default_sub_band_gap() -> f64 {
    8.0
}

fn default_fn_sep() -> f64 {
    12.0
}

impl Default for NewspaperGridConfig {
    fn default() -> Self {
        Self {
            area: RectPx {
                x: 40.0,
                y: 40.0,
                width: 600.0,
                height: 800.0,
            },
            column_count: 3,
            column_gap_px: 16.0,
            width_spec: ColumnWidthSpec::Equal,
            balance_sub_bands: true,
            sub_band_gap_px: 8.0,
            partial_span_mode: PartialSpanMode::SliceBand,
            footnote_placement: FootnotePlacement::EachColumn,
            footnote_separator_height_px: 12.0,
            separator_rule: false,
        }
    }
}

impl NewspaperGridConfig {
    /// Compute `(x_px, width_px)` track geometry for each column `0..column_count`.
    pub fn column_x_tracks(&self) -> Vec<(f64, f64)> {
        let n = self.column_count.max(1);
        let ax = sanitize_coord(self.area.x);
        let aw = sanitize_nonneg(self.area.width);
        let gap = sanitize_nonneg(self.column_gap_px);
        let total_gaps = gap * ((n - 1) as f64);
        let usable = (aw - total_gaps).max(0.0);

        let widths: Vec<f64> = match &self.width_spec {
            ColumnWidthSpec::Equal => vec![usable / (n as f64); n],
            ColumnWidthSpec::Weights(ws) => {
                let raw: Vec<f64> = (0..n)
                    .map(|i| ws.get(i).copied().map(sanitize_nonneg).unwrap_or(1.0))
                    .collect();
                let sum: f64 = raw.iter().sum();
                if sum <= EPS {
                    vec![usable / (n as f64); n]
                } else {
                    raw.into_iter().map(|w| usable * (w / sum)).collect()
                }
            }
            ColumnWidthSpec::ExplicitPx(pxs) => {
                let raw: Vec<f64> = (0..n)
                    .map(|i| {
                        pxs.get(i)
                            .copied()
                            .map(sanitize_nonneg)
                            .unwrap_or(usable / (n as f64))
                    })
                    .collect();
                let sum: f64 = raw.iter().sum();
                if sum > usable + EPS && sum > EPS {
                    let scale = usable / sum;
                    raw.into_iter().map(|w| w * scale).collect()
                } else {
                    raw
                }
            }
        };

        let mut tracks = Vec::with_capacity(n);
        let mut cx = ax;
        for w in widths {
            tracks.push((cx, w));
            cx += w + gap;
        }
        tracks
    }

    /// Compute combined `(x_px, width_px)` across `span_cols` contiguous columns starting at `start_col`.
    pub fn span_x_range(&self, start_col: usize, span_cols: usize) -> (f64, f64) {
        let tracks = self.column_x_tracks();
        let n = tracks.len();
        let span = span_cols.clamp(1, n);
        let start = start_col.min(n - span);
        let end = start + span - 1;
        let x0 = tracks[start].0;
        let x1 = tracks[end].0 + tracks[end].1;
        (x0, (x1 - x0).max(0.0))
    }
}

/// Horizontal distribution mode for items inside a split-column callout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SplitCalloutSide {
    /// Balance sub-items across all `sub_columns` mini-columns inside the parent column.
    #[default]
    Balanced,
    /// Pin sub-items into the left mini-column (leaving right mini-column clear).
    Left,
    /// Pin sub-items into the right mini-column (leaving left mini-column clear).
    Right,
}

/// Configuration for splitting a single newspaper column into mini sub-columns (InDesign Split Columns).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitColumnSpec {
    /// Number of sub-columns within the single parent column (typically `2` or `3`).
    pub sub_columns: usize,
    /// Gutter between sub-columns (px).
    pub sub_gap_px: f64,
    /// Uniform padding around the callout box (px).
    pub inset_px: f64,
    #[serde(default)]
    pub side: SplitCalloutSide,
}

impl Default for SplitColumnSpec {
    fn default() -> Self {
        Self {
            sub_columns: 2,
            sub_gap_px: 8.0,
            inset_px: 4.0,
            side: SplitCalloutSide::Balanced,
        }
    }
}

/// Sub-item placed inside a [`FlowItemKind::SplitCallout`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitSubItem {
    pub id: usize,
    pub height_px: f64,
    #[serde(default)]
    pub space_before_px: f64,
    #[serde(default)]
    pub space_after_px: f64,
}

impl SplitSubItem {
    pub const fn new(id: usize, height_px: f64) -> Self {
        Self {
            id,
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
        }
    }
}

/// Role of a block in an advanced multi-column flow.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum FlowItemKind {
    #[default]
    Body,
    SpanningHeadline {
        span: ColumnSpan,
        /// Optional starting column index (`None` defaults to column `0`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_column: Option<usize>,
    },
    SplitCallout {
        spec: SplitColumnSpec,
        sub_items: Vec<SplitSubItem>,
    },
}

/// Input flow element for [`compose_newspaper_columns`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnFlowItem {
    pub id: usize,
    #[serde(default)]
    pub kind: FlowItemKind,
    /// Visual height in px (for `SplitCallout`, computed automatically from sub-items if `<= 0.0`).
    pub height_px: f64,
    #[serde(default)]
    pub space_before_px: f64,
    #[serde(default)]
    pub space_after_px: f64,
    #[serde(default)]
    pub keep_with_next: bool,
    #[serde(default)]
    pub footnote_height_px: f64,
    #[serde(default)]
    pub force_column_break_before: bool,
}

impl ColumnFlowItem {
    pub fn body(id: usize, height_px: f64) -> Self {
        Self {
            id,
            kind: FlowItemKind::Body,
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        }
    }

    pub fn spanning_headline(id: usize, height_px: f64, span: ColumnSpan) -> Self {
        Self {
            id,
            kind: FlowItemKind::SpanningHeadline {
                span,
                start_column: None,
            },
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        }
    }

    pub fn spanning_headline_at(
        id: usize,
        height_px: f64,
        span: ColumnSpan,
        start_column: usize,
    ) -> Self {
        Self {
            id,
            kind: FlowItemKind::SpanningHeadline {
                span,
                start_column: Some(start_column),
            },
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        }
    }

    pub fn split_callout(id: usize, spec: SplitColumnSpec, sub_items: Vec<SplitSubItem>) -> Self {
        let height_px = compute_split_callout_height(&spec, &sub_items);
        Self {
            id,
            kind: FlowItemKind::SplitCallout { spec, sub_items },
            height_px,
            space_before_px: 0.0,
            space_after_px: 0.0,
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        }
    }

    /// Effective visual height used during column balancing and placement.
    pub fn effective_height_px(&self) -> f64 {
        match &self.kind {
            FlowItemKind::SplitCallout { spec, sub_items } => {
                let computed = compute_split_callout_height(spec, sub_items);
                sanitize_nonneg(self.height_px).max(computed)
            }
            _ => sanitize_nonneg(self.height_px),
        }
    }
}

/// Placement of a single mini-column sub-item inside a split-column callout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedSplitSubItem {
    pub sub_item_id: usize,
    pub sub_column_index: usize,
    pub rect: RectPx,
}

/// Concrete placement of a flow item (body block, spanning headline, or split-column callout).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedColumnItem {
    pub item_id: usize,
    pub source_index: usize,
    pub column_index: usize,
    pub span_count: usize,
    pub rect: RectPx,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub split_placements: Vec<PlacedSplitSubItem>,
}

/// Vertical column separator rule line strictly bounded within a single multi-column sub-band.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnRuleLine {
    pub x: f64,
    pub y1: f64,
    pub y2: f64,
}

/// Structural classification of a horizontal band on a composed newspaper page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ColumnBandKind {
    Spanning {
        span_count: usize,
        start_column: usize,
    },
    MultiColumn {
        column_count: usize,
        balanced: bool,
        height_imbalance_px: f64,
    },
}

/// Single horizontal band (either a spanning headline or a balanced multi-column sub-band).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnSubBand {
    pub band_index: usize,
    pub kind: ColumnBandKind,
    pub bounds: RectPx,
    pub items: Vec<PlacedColumnItem>,
    pub column_heights_px: Vec<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub separator_rules: Vec<ColumnRuleLine>,
}

/// Complete composed multi-column page with sub-bands, spanning headlines, and overflow tracking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComposedColumnPage {
    pub bands: Vec<ColumnSubBand>,
    pub total_height_used_px: f64,
    pub overflow_item_indices: Vec<usize>,
    pub column_tracks: Vec<(f64, f64)>,
}

fn compute_split_callout_height(spec: &SplitColumnSpec, sub_items: &[SplitSubItem]) -> f64 {
    let inset = sanitize_nonneg(spec.inset_px);
    if sub_items.is_empty() {
        return inset * 2.0;
    }
    let sub_k = match spec.side {
        SplitCalloutSide::Balanced => spec.sub_columns.max(1),
        SplitCalloutSide::Left | SplitCalloutSide::Right => 1,
    };
    let bal_items: Vec<ColumnBalanceItem> = sub_items
        .iter()
        .map(|s| ColumnBalanceItem {
            id: s.id,
            height_px: sanitize_nonneg(s.height_px),
            space_before_px: sanitize_nonneg(s.space_before_px),
            space_after_px: sanitize_nonneg(s.space_after_px),
            keep_with_next: false,
            footnote_height_px: 0.0,
            force_column_break_before: false,
        })
        .collect();
    let total_sum: f64 = bal_items
        .iter()
        .map(|it| it.height_px + it.space_before_px + it.space_after_px)
        .sum::<f64>()
        .max(1.0);
    let res = balance_columns(
        &bal_items,
        &ColumnBalanceConfig {
            column_count: sub_k,
            max_column_height_px: total_sum + 1.0,
            footnote_placement: FootnotePlacement::EachColumn,
            footnote_separator_height_px: 0.0,
            collapse_space_before_at_column_top: true,
        },
    );
    res.max_column_height_used_px + inset * 2.0
}

fn layout_split_callout_sub_items(
    spec: &SplitColumnSpec,
    sub_items: &[SplitSubItem],
    outer_rect: RectPx,
) -> Vec<PlacedSplitSubItem> {
    if sub_items.is_empty() {
        return Vec::new();
    }
    let sub_cols = spec.sub_columns.max(1);
    let inset = sanitize_nonneg(spec.inset_px);
    let gap = sanitize_nonneg(spec.sub_gap_px);
    let inner_x = outer_rect.x + inset;
    let inner_y = outer_rect.y + inset;
    let inner_w = (outer_rect.width - 2.0 * inset).max(0.0);
    let sub_w = ((inner_w - gap * ((sub_cols - 1) as f64)) / (sub_cols as f64)).max(0.0);

    let sub_x = |c: usize| -> f64 { inner_x + (c as f64) * (sub_w + gap) };

    match spec.side {
        SplitCalloutSide::Left | SplitCalloutSide::Right => {
            let target_col = if spec.side == SplitCalloutSide::Right && sub_cols > 1 {
                sub_cols - 1
            } else {
                0
            };
            let mut y = inner_y;
            let mut out = Vec::with_capacity(sub_items.len());
            for (idx, item) in sub_items.iter().enumerate() {
                if idx > 0 {
                    y += sanitize_nonneg(item.space_before_px);
                }
                let h = sanitize_nonneg(item.height_px);
                out.push(PlacedSplitSubItem {
                    sub_item_id: item.id,
                    sub_column_index: target_col,
                    rect: RectPx {
                        x: sub_x(target_col),
                        y,
                        width: sub_w,
                        height: h,
                    },
                });
                y += h + sanitize_nonneg(item.space_after_px);
            }
            out
        }
        SplitCalloutSide::Balanced => {
            let bal_items: Vec<ColumnBalanceItem> = sub_items
                .iter()
                .map(|s| ColumnBalanceItem {
                    id: s.id,
                    height_px: sanitize_nonneg(s.height_px),
                    space_before_px: sanitize_nonneg(s.space_before_px),
                    space_after_px: sanitize_nonneg(s.space_after_px),
                    keep_with_next: false,
                    footnote_height_px: 0.0,
                    force_column_break_before: false,
                })
                .collect();
            let total_sum: f64 = bal_items
                .iter()
                .map(|it| it.height_px + it.space_before_px + it.space_after_px)
                .sum::<f64>()
                .max(1.0);
            let res = balance_columns(
                &bal_items,
                &ColumnBalanceConfig {
                    column_count: sub_cols,
                    max_column_height_px: total_sum + 1.0,
                    footnote_placement: FootnotePlacement::EachColumn,
                    footnote_separator_height_px: 0.0,
                    collapse_space_before_at_column_top: true,
                },
            );
            let mut out = Vec::with_capacity(sub_items.len());
            for col in &res.columns {
                let mut y = inner_y;
                for (pos, &s_idx) in col.item_indices.iter().enumerate() {
                    let s = &sub_items[s_idx];
                    if pos > 0 {
                        y += sanitize_nonneg(s.space_before_px);
                    }
                    let h = sanitize_nonneg(s.height_px);
                    out.push(PlacedSplitSubItem {
                        sub_item_id: s.id,
                        sub_column_index: col.column_index,
                        rect: RectPx {
                            x: sub_x(col.column_index),
                            y,
                            width: sub_w,
                            height: h,
                        },
                    });
                    y += h + sanitize_nonneg(s.space_after_px);
                }
            }
            out
        }
    }
}

/// Compose a 2/3/4-column (or arbitrary `N`-column) newspaper flow with spanning headlines
/// (`ColumnSpan::All` / `ColumnSpan::Count(k)`), balanced upper/lower column sub-bands,
/// and split-column callouts.
pub fn compose_newspaper_columns(
    items: &[ColumnFlowItem],
    config: &NewspaperGridConfig,
) -> ComposedColumnPage {
    let n_cols = config.column_count.max(1);
    let tracks = config.column_x_tracks();
    let area_x = sanitize_coord(config.area.x);
    let area_y = sanitize_coord(config.area.y);
    let area_w = sanitize_nonneg(config.area.width);
    let area_h = sanitize_nonneg(config.area.height);
    let page_bottom = area_y + area_h;
    let band_gap = sanitize_nonneg(config.sub_band_gap_px);

    let mut bands: Vec<ColumnSubBand> = Vec::new();
    let mut overflow_item_indices: Vec<usize> = Vec::new();
    let mut y_cursor = area_y;
    let mut col_start_overrides: Option<Vec<f64>> = None;

    let mut pending_indices: Vec<usize> = Vec::new();
    let mut aborted_at: Option<usize> = None;

    for (idx, item) in items.iter().enumerate() {
        let span_info = match &item.kind {
            FlowItemKind::SpanningHeadline { span, start_column } => {
                let k = span.resolved_span(n_cols);
                if k > 1 {
                    Some((k, *start_column))
                } else {
                    None
                }
            }
            _ => None,
        };

        let Some((span_k, start_col_opt)) = span_info else {
            pending_indices.push(idx);
            continue;
        };

        // 1. Flush any buffered single-column items into a balanced upper sub-band.
        if !pending_indices.is_empty() {
            let (band_opt, spilled_from) = compose_multicolumn_sub_band(
                items,
                &pending_indices,
                config,
                &tracks,
                bands.len(),
                y_cursor,
                page_bottom,
                col_start_overrides.take(),
            );
            if let Some(band) = band_opt {
                y_cursor = band.bounds.y + band.bounds.height + band_gap;
                bands.push(band);
            }
            if let Some(first_spill) = spilled_from {
                aborted_at = Some(first_spill);
                break;
            }
            pending_indices.clear();
        }

        // 2. Place the spanning headline across `start_col .. start_col + span_k`.
        let sb = if bands.is_empty() {
            0.0
        } else {
            sanitize_nonneg(item.space_before_px)
        };
        let headline_top = y_cursor + sb;
        let headline_h = item.effective_height_px();
        let headline_bottom = headline_top + headline_h;

        if headline_bottom > page_bottom + EPS && !bands.is_empty() {
            aborted_at = Some(idx);
            break;
        }

        let start_col = start_col_opt.unwrap_or(0).min(n_cols - span_k);
        let (hx, hw) = config.span_x_range(start_col, span_k);
        let rect = RectPx {
            x: hx,
            y: headline_top,
            width: hw,
            height: headline_h,
        };

        let mut col_heights = vec![0.0; n_cols];
        for h_slot in col_heights.iter_mut().skip(start_col).take(span_k) {
            *h_slot = headline_h;
        }

        bands.push(ColumnSubBand {
            band_index: bands.len(),
            kind: ColumnBandKind::Spanning {
                span_count: span_k,
                start_column: start_col,
            },
            bounds: RectPx {
                x: area_x,
                y: headline_top,
                width: area_w,
                height: headline_h,
            },
            items: vec![PlacedColumnItem {
                item_id: item.id,
                source_index: idx,
                column_index: start_col,
                span_count: span_k,
                rect,
                split_placements: Vec::new(),
            }],
            column_heights_px: col_heights,
            separator_rules: Vec::new(),
        });

        let after_headline_y = headline_bottom + sanitize_nonneg(item.space_after_px) + band_gap;
        if span_k < n_cols && config.partial_span_mode == PartialSpanMode::CompanionFlow {
            // Spanned columns resume below the headline; companion columns start alongside headline top.
            let mut starts = vec![headline_top; n_cols];
            for s in starts.iter_mut().skip(start_col).take(span_k) {
                *s = after_headline_y;
            }
            col_start_overrides = Some(starts);
            y_cursor = headline_top;
        } else {
            col_start_overrides = None;
            y_cursor = after_headline_y;
        }
    }

    // 3. Flush trailing single-column items as the lower balanced sub-band.
    if aborted_at.is_none() && !pending_indices.is_empty() {
        let (band_opt, spilled_from) = compose_multicolumn_sub_band(
            items,
            &pending_indices,
            config,
            &tracks,
            bands.len(),
            y_cursor,
            page_bottom,
            col_start_overrides.take(),
        );
        if let Some(band) = band_opt {
            bands.push(band);
        }
        if let Some(first_spill) = spilled_from {
            aborted_at = Some(first_spill);
        }
    }

    if let Some(start_spill) = aborted_at {
        overflow_item_indices.extend(start_spill..items.len());
    }

    let total_height_used_px = bands
        .iter()
        .map(|b| (b.bounds.y + b.bounds.height - area_y).max(0.0))
        .fold(0.0_f64, f64::max);

    ComposedColumnPage {
        bands,
        total_height_used_px,
        overflow_item_indices,
        column_tracks: tracks,
    }
}

#[allow(clippy::too_many_arguments)]
fn compose_multicolumn_sub_band(
    all_items: &[ColumnFlowItem],
    indices: &[usize],
    config: &NewspaperGridConfig,
    tracks: &[(f64, f64)],
    band_index: usize,
    band_top_y: f64,
    page_bottom: f64,
    col_start_overrides: Option<Vec<f64>>,
) -> (Option<ColumnSubBand>, Option<usize>) {
    let n_cols = tracks.len().max(1);
    let col_tops: Vec<f64> = col_start_overrides.unwrap_or_else(|| vec![band_top_y; n_cols]);
    let min_top = col_tops.iter().copied().fold(f64::INFINITY, f64::min);
    let max_top = col_tops.iter().copied().fold(0.0_f64, f64::max);
    let remaining_for_tallest = (page_bottom - max_top).max(0.0);

    if remaining_for_tallest <= EPS && band_index > 0 {
        return (None, indices.first().copied());
    }

    let max_col_h = if remaining_for_tallest > EPS {
        remaining_for_tallest
    } else {
        sanitize_nonneg(config.area.height).max(1.0)
    };

    let bal_items: Vec<ColumnBalanceItem> = indices
        .iter()
        .map(|&idx| {
            let it = &all_items[idx];
            ColumnBalanceItem {
                id: it.id,
                height_px: it.effective_height_px(),
                space_before_px: sanitize_nonneg(it.space_before_px),
                space_after_px: sanitize_nonneg(it.space_after_px),
                keep_with_next: it.keep_with_next,
                footnote_height_px: sanitize_nonneg(it.footnote_height_px),
                force_column_break_before: it.force_column_break_before,
            }
        })
        .collect();

    let (col_assignments, imbalance_px, spill_local_idx) = if config.balance_sub_bands {
        let res = balance_columns(
            &bal_items,
            &ColumnBalanceConfig {
                column_count: n_cols,
                max_column_height_px: max_col_h,
                footnote_placement: config.footnote_placement,
                footnote_separator_height_px: config.footnote_separator_height_px,
                collapse_space_before_at_column_top: true,
            },
        );
        let assignments: Vec<Vec<usize>> =
            res.columns.into_iter().map(|c| c.item_indices).collect();
        let spill = res.overflow_item_indices.first().copied();
        (assignments, res.height_imbalance_px, spill)
    } else {
        greedy_fill_columns(&bal_items, n_cols, max_col_h, &col_tops, page_bottom)
    };

    let mut placed_items = Vec::new();
    let mut column_heights = vec![0.0; n_cols];
    let mut band_max_bottom = min_top;

    for (c, local_list) in col_assignments.iter().enumerate() {
        let (cx, cw) = tracks[c];
        let mut cy = col_tops[c];
        let start_cy = cy;

        for (pos, &local_i) in local_list.iter().enumerate() {
            let src_idx = indices[local_i];
            let src_item = &all_items[src_idx];
            if pos > 0 {
                cy += sanitize_nonneg(src_item.space_before_px);
            }
            let h = src_item.effective_height_px();
            let rect = RectPx {
                x: cx,
                y: cy,
                width: cw,
                height: h,
            };
            let split_placements = match &src_item.kind {
                FlowItemKind::SplitCallout { spec, sub_items } => {
                    layout_split_callout_sub_items(spec, sub_items, rect)
                }
                _ => Vec::new(),
            };
            placed_items.push(PlacedColumnItem {
                item_id: src_item.id,
                source_index: src_idx,
                column_index: c,
                span_count: 1,
                rect,
                split_placements,
            });
            cy += h;
            if pos + 1 < local_list.len() {
                cy += sanitize_nonneg(src_item.space_after_px);
            }
        }

        column_heights[c] = (cy - start_cy).max(0.0);
        band_max_bottom = band_max_bottom.max(cy);
    }

    let band_height = (band_max_bottom - min_top).max(0.0);
    let mut separator_rules = Vec::new();
    if config.separator_rule && n_cols > 1 && band_height > EPS {
        for c in 0..(n_cols - 1) {
            let left_edge = tracks[c].0 + tracks[c].1;
            let right_edge = tracks[c + 1].0;
            let rule_x = 0.5 * (left_edge + right_edge);
            let y1 = col_tops[c].max(col_tops[c + 1]);
            let y2 = band_max_bottom;
            if y2 > y1 + EPS {
                separator_rules.push(ColumnRuleLine { x: rule_x, y1, y2 });
            }
        }
    }

    let spilled_src = spill_local_idx.and_then(|li| indices.get(li).copied());
    let band = ColumnSubBand {
        band_index,
        kind: ColumnBandKind::MultiColumn {
            column_count: n_cols,
            balanced: config.balance_sub_bands,
            height_imbalance_px: imbalance_px,
        },
        bounds: RectPx {
            x: sanitize_coord(config.area.x),
            y: min_top,
            width: sanitize_nonneg(config.area.width),
            height: band_height,
        },
        items: placed_items,
        column_heights_px: column_heights,
        separator_rules,
    };

    (Some(band), spilled_src)
}

fn greedy_fill_columns(
    items: &[ColumnBalanceItem],
    n_cols: usize,
    default_cap: f64,
    col_tops: &[f64],
    page_bottom: f64,
) -> (Vec<Vec<usize>>, f64, Option<usize>) {
    let mut cols: Vec<Vec<usize>> = vec![Vec::new(); n_cols];
    let mut col_h: Vec<f64> = vec![0.0; n_cols];
    let mut c = 0usize;
    let mut spill = None;

    for (i, item) in items.iter().enumerate() {
        let mut placed = false;
        while c < n_cols {
            if item.force_column_break_before && !cols[c].is_empty() {
                c += 1;
                continue;
            }
            let cap = (page_bottom - col_tops[c]).max(default_cap);
            let sb = if cols[c].is_empty() {
                0.0
            } else {
                sanitize_nonneg(item.space_before_px)
            };
            let prev_sa = cols[c]
                .last()
                .map(|&pi| sanitize_nonneg(items[pi].space_after_px))
                .unwrap_or(0.0);
            let add = prev_sa + sb + sanitize_nonneg(item.height_px);
            if col_h[c] + add <= cap + EPS || (cols[c].is_empty() && c == 0 && i == 0) {
                col_h[c] += add;
                cols[c].push(i);
                placed = true;
                break;
            }
            c += 1;
        }
        if !placed {
            spill = Some(i);
            break;
        }
    }

    let max_h = col_h.iter().copied().fold(0.0_f64, f64::max);
    let min_h = col_h
        .iter()
        .copied()
        .filter(|&h| h > EPS)
        .fold(f64::INFINITY, f64::min);
    let imbalance = if min_h.is_finite() {
        (max_h - min_h).max(0.0)
    } else {
        0.0
    };
    (cols, imbalance, spill)
}

// ============================================================================
// Part 2: Margin-Note Dual-Rail Placement (Left / Right / Outer / Inner / Auto)
// ============================================================================

/// Preferred margin rail target for a sidenote / marginalia callout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MarginRailSide {
    Left,
    Right,
    /// Duplex outer edge (`Left` on verso/even pages, `Right` on recto/odd pages).
    #[default]
    Outer,
    /// Duplex spine/inner edge (`Right` on verso/even pages, `Left` on recto/odd pages).
    Inner,
    /// Automatically choose whichever rail yields smaller vertical displacement from `anchor_y_px`.
    AutoDual,
}

/// Concrete resolved physical rail side on a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResolvedRailSide {
    Left,
    Right,
}

/// Geometry and collision-resolution parameters for dual-rail marginalia placement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualRailConfig {
    pub left_rail: RectPx,
    pub right_rail: RectPx,
    #[serde(default = "default_note_gap")]
    pub min_vertical_gap_px: f64,
    /// `true` for left-hand verso (even) pages; flips `Outer` -> `Left` and `Inner` -> `Right`.
    #[serde(default)]
    pub is_verso_page: bool,
    /// When `true`, compacts bottom-colliding clusters upward within rail bounds to avoid overflow.
    #[serde(default = "default_true")]
    pub allow_upward_nudge: bool,
}

fn default_note_gap() -> f64 {
    6.0
}

/// Input margin note anchored to a body-text baseline Y coordinate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarginNoteInput {
    pub id: usize,
    pub anchor_y_px: f64,
    pub height_px: f64,
    #[serde(default)]
    pub preferred_side: MarginRailSide,
    #[serde(default)]
    pub priority: i32,
}

/// Final placed margin note on either the left or right margin rail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacedMarginNote {
    pub id: usize,
    pub side: ResolvedRailSide,
    pub anchor_y_px: f64,
    pub rect: RectPx,
    /// Signed vertical displacement `rect.y - anchor_y_px`.
    pub displacement_px: f64,
    pub clipped_at_bottom: bool,
}

/// Output of [`place_dual_rail_margin_notes`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DualRailPlacementResult {
    pub left_notes: Vec<PlacedMarginNote>,
    pub right_notes: Vec<PlacedMarginNote>,
    pub overflow_note_ids: Vec<usize>,
    pub max_displacement_px: f64,
}

/// Place margin notes across left and right rails with deterministic collision avoidance,
/// duplex `Outer`/`Inner` rail resolution, `AutoDual` load balancing, and upward spring compaction.
pub fn place_dual_rail_margin_notes(
    notes: &[MarginNoteInput],
    config: &DualRailConfig,
) -> DualRailPlacementResult {
    if notes.is_empty() {
        return DualRailPlacementResult {
            left_notes: Vec::new(),
            right_notes: Vec::new(),
            overflow_note_ids: Vec::new(),
            max_displacement_px: 0.0,
        };
    }

    let gap = sanitize_nonneg(config.min_vertical_gap_px);
    let mut ordered: Vec<&MarginNoteInput> = notes.iter().collect();
    ordered.sort_by(|a, b| {
        sanitize_coord(a.anchor_y_px)
            .total_cmp(&sanitize_coord(b.anchor_y_px))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut left_bucket: Vec<&MarginNoteInput> = Vec::new();
    let mut right_bucket: Vec<&MarginNoteInput> = Vec::new();
    let mut left_cursor = sanitize_coord(config.left_rail.y);
    let mut right_cursor = sanitize_coord(config.right_rail.y);

    for note in ordered {
        let anchor = sanitize_coord(note.anchor_y_px);
        let h = sanitize_nonneg(note.height_px);
        let resolved = match note.preferred_side {
            MarginRailSide::Left => ResolvedRailSide::Left,
            MarginRailSide::Right => ResolvedRailSide::Right,
            MarginRailSide::Outer => {
                if config.is_verso_page {
                    ResolvedRailSide::Left
                } else {
                    ResolvedRailSide::Right
                }
            }
            MarginRailSide::Inner => {
                if config.is_verso_page {
                    ResolvedRailSide::Right
                } else {
                    ResolvedRailSide::Left
                }
            }
            MarginRailSide::AutoDual => {
                let left_y = anchor.max(left_cursor);
                let right_y = anchor.max(right_cursor);
                let left_disp = (left_y - anchor).abs();
                let right_disp = (right_y - anchor).abs();
                let left_bottom =
                    sanitize_coord(config.left_rail.y) + sanitize_nonneg(config.left_rail.height);
                let right_bottom =
                    sanitize_coord(config.right_rail.y) + sanitize_nonneg(config.right_rail.height);
                let left_fits = left_y + h <= left_bottom + EPS;
                let right_fits = right_y + h <= right_bottom + EPS;

                if left_fits && !right_fits {
                    ResolvedRailSide::Left
                } else if right_fits && !left_fits {
                    ResolvedRailSide::Right
                } else if (left_disp - right_disp).abs() > EPS {
                    if left_disp < right_disp {
                        ResolvedRailSide::Left
                    } else {
                        ResolvedRailSide::Right
                    }
                } else if config.is_verso_page {
                    ResolvedRailSide::Left
                } else {
                    ResolvedRailSide::Right
                }
            }
        };

        match resolved {
            ResolvedRailSide::Left => {
                let placed_y = anchor.max(left_cursor);
                left_cursor = placed_y + h + gap;
                left_bucket.push(note);
            }
            ResolvedRailSide::Right => {
                let placed_y = anchor.max(right_cursor);
                right_cursor = placed_y + h + gap;
                right_bucket.push(note);
            }
        }
    }

    let (left_notes, mut overflow_ids) = solve_single_rail(
        &left_bucket,
        config.left_rail,
        ResolvedRailSide::Left,
        gap,
        config.allow_upward_nudge,
    );
    let (right_notes, right_overflow) = solve_single_rail(
        &right_bucket,
        config.right_rail,
        ResolvedRailSide::Right,
        gap,
        config.allow_upward_nudge,
    );
    overflow_ids.extend(right_overflow);

    let max_displacement_px = left_notes
        .iter()
        .chain(right_notes.iter())
        .map(|n| n.displacement_px.abs())
        .fold(0.0_f64, f64::max);

    DualRailPlacementResult {
        left_notes,
        right_notes,
        overflow_note_ids: overflow_ids,
        max_displacement_px,
    }
}

fn solve_single_rail(
    notes: &[&MarginNoteInput],
    rail: RectPx,
    side: ResolvedRailSide,
    gap: f64,
    allow_upward_nudge: bool,
) -> (Vec<PlacedMarginNote>, Vec<usize>) {
    if notes.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let rail_x = sanitize_coord(rail.x);
    let rail_top = sanitize_coord(rail.y);
    let rail_w = sanitize_nonneg(rail.width);
    let rail_h = sanitize_nonneg(rail.height);
    let rail_bottom = rail_top + rail_h;

    // Pass 1: forward sweep placing each note at `max(anchor_y, prev_bottom + gap)`.
    let mut ys: Vec<f64> = Vec::with_capacity(notes.len());
    let mut cursor = rail_top;
    for note in notes {
        let anchor = sanitize_coord(note.anchor_y_px).max(rail_top);
        let y = anchor.max(cursor);
        let h = sanitize_nonneg(note.height_px);
        ys.push(y);
        cursor = y + h + gap;
    }

    // Pass 2: backward upward spring-compaction pass if last note overflows `rail_bottom`.
    if allow_upward_nudge {
        let last_idx = notes.len() - 1;
        let last_h = sanitize_nonneg(notes[last_idx].height_px);
        let overshoot = (ys[last_idx] + last_h) - rail_bottom;
        if overshoot > EPS {
            ys[last_idx] = (ys[last_idx] - overshoot).max(rail_top);
            for i in (0..last_idx).rev() {
                let h_i = sanitize_nonneg(notes[i].height_px);
                let max_allowed = ys[i + 1] - gap - h_i;
                if ys[i] > max_allowed {
                    ys[i] = max_allowed.max(rail_top);
                }
            }
            // Forward clamp pass to guarantee strict non-overlap if rail is completely saturated.
            for i in 1..notes.len() {
                let prev_bottom = ys[i - 1] + sanitize_nonneg(notes[i - 1].height_px) + gap;
                if ys[i] < prev_bottom {
                    ys[i] = prev_bottom;
                }
            }
        }
    }

    let mut placed = Vec::with_capacity(notes.len());
    let mut overflow_ids = Vec::new();
    for (note, y) in notes.iter().zip(ys) {
        let h = sanitize_nonneg(note.height_px);
        let clipped = y + h > rail_bottom + EPS;
        if clipped {
            overflow_ids.push(note.id);
        }
        placed.push(PlacedMarginNote {
            id: note.id,
            side,
            anchor_y_px: sanitize_coord(note.anchor_y_px),
            rect: RectPx {
                x: rail_x,
                y,
                width: rail_w,
                height: h,
            },
            displacement_px: y - sanitize_coord(note.anchor_y_px),
            clipped_at_bottom: clipped,
        });
    }

    (placed, overflow_ids)
}

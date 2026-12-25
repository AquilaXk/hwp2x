//! Multi-Region Continuous Flow, DP Pagination Chain Solver, Drop-Cap Contour Wrap
//! & Incremental Dirty-Block Relayout Engine (`flow_pro`, Wave 19).
//!
//! Modular architecture:
//! - [`continuous_sections`]: Same-page continuous section breaks (`Continuous`, `NextPage`,
//!   `EvenPage`, `OddPage`, `Column`) supporting seamless 1-col → 3-col balanced → 2-col
//!   asymmetric single-page transitions via binary-search + discrete line-snap balancing.
//! - [`pagination_dp`]: Global Dynamic Programming pagination solver handling `keep_with_next`
//!   chains, `keep_lines_together`, `widow_control` / `orphan_control` (2+ lines), hard
//!   `page_break_before`, heading-keep-with-table bonding, repeated table headers, exact
//!   footnote-citation co-location height reservation, and cubic badness minimization over
//!   lookahead windows.
//! - [`dropcap_wrap`]: Hancom drop-cap (`문단 첫 글자 장식`) multi-line (`2`/`3`/`4`/custom)
//!   wrap & contour exclusion engine with optical cap-height/baseline alignment, rectangular &
//!   glyph-silhouette stepped wrapping, custom polygon inset, margin placement, and spillover.
//! - [`incremental_relayout`]: Versioned content-hash [`BlockLayoutCache`] + page-boundary
//!   checkpoint table delivering O(1)-page incremental relayout with stable-boundary early
//!   convergence (unchanged / shifted / repainted page sets) inside [`FlowIncrementalDiff`].
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero unconditional `std::time`, 100% `wasm32`-safe.

pub mod continuous_sections;
pub mod dropcap_wrap;
pub mod incremental_relayout;
pub mod pagination_dp;

#[cfg(test)]
mod tests;

pub use continuous_sections::{
    BalancedZoneSlice, ColumnBalanceStrategy, ColumnBalanceTrace, ColumnGeometry, ColumnZoneSpec,
    ContinuousFlowResult, ContinuousPageLayout, ContinuousSectionInput, ContinuousSectionSolver,
    ContinuousSectionSolverConfig, PlacedZoneAtom, SectionBreakKind, ZoneFlowAtom,
};
pub use dropcap_wrap::{
    ContourPolygon, DropCapBorderSpec, DropCapEngineConfig, DropCapFontMetrics,
    DropCapGlyphPlacement, DropCapLineExclusion, DropCapLineSpan, DropCapPlacementMode,
    DropCapSpec, DropCapVerticalAlign, DropCapWarning, DropCapWrapEngine, DropCapWrapShape,
    DropCapWrapSolution, GlyphContourTemplate, LineBandSpec, Point2D, is_hangul_or_cjk,
    polygon_from_right_step_profile,
};
pub use incremental_relayout::{
    BlockContentHash, BlockLayoutCache, CachedBlockLayout, DocumentEditOp, FlowIncrementalDiff,
    IncrementalBlockInput, IncrementalBlockSlice, IncrementalPageRecord, IncrementalRelayoutConfig,
    IncrementalRelayoutEngine, PageBoundaryCheckpoint, PageDiffStatus, RepaintReason,
    find_dirty_page_index,
};
pub use pagination_dp::{
    AtomUnit, DpBlockKind, DpBreakReason, DpConstraintRelaxation, DpPageSlice, DpRelaxationKind,
    FootnoteRefSpec, PaginationBlock, PaginationCostWeights, PaginationDpConfig,
    PaginationDpSolution, PaginationDpSolver, PlacedFootnoteSlice,
};

use crate::model::{ColDef, Document, HeadingKind, InlineControl, PageDef};
use crate::paint::fnv1a_64;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const ENGINE_EPS: f64 = 1e-4;

/// Pipeline selection mode for [`FlowProEngine::layout_document`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FlowProMode {
    /// Automatically choose [`Self::ContinuousMultiRegion`] when blocks contain multi-column
    /// zones or continuous/parity section breaks, otherwise [`Self::GlobalDpPagination`].
    #[default]
    Auto,
    /// Force the multi-region continuous balanced-column solver.
    ContinuousMultiRegion,
    /// Force the global dynamic programming pagination chain solver.
    GlobalDpPagination,
}

/// Unified configuration for [`FlowProEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FlowProConfig {
    /// Physical page width in CSS pixels (A4 default: `793.7 px`).
    pub page_width_px: f64,
    /// Physical page height in CSS pixels (A4 default: `1122.5 px`).
    pub page_height_px: f64,
    /// Active content box rectangle inside the physical page.
    pub content_rect: RectPx,
    /// Layout dispatch strategy (`Auto`, `ContinuousMultiRegion`, or `GlobalDpPagination`).
    pub mode: FlowProMode,
    /// Continuous section & binary-search column balancer settings.
    pub continuous_config: ContinuousSectionSolverConfig,
    /// Global DP pagination solver settings.
    pub dp_config: PaginationDpConfig,
    /// Drop-cap wrap & contour exclusion engine settings.
    pub dropcap_config: DropCapEngineConfig,
    /// Incremental relayout cache & convergence settings.
    pub incremental_config: IncrementalRelayoutConfig,
    /// Default body line height (px) used by [`blocks_from_model_document`].
    pub default_line_height_px: f64,
    /// Default baseline ratio (`0.0..=1.0`) for drop-cap vertical band construction.
    pub default_baseline_ratio: f64,
}

impl Default for FlowProConfig {
    fn default() -> Self {
        Self::a4_default()
    }
}

impl FlowProConfig {
    /// Standard Hancom A4 portrait layout (210 × 297 mm, 20 mm margins).
    pub fn a4_default() -> Self {
        let page_w = 793.7;
        let page_h = 1122.5;
        let content_rect = RectPx {
            x: 75.6,
            y: 75.6,
            width: 642.5,
            height: 971.3,
        };
        Self::from_page_and_content(page_w, page_h, content_rect)
    }

    /// Standard US Letter portrait layout (8.5 × 11 in, 1 in margins).
    pub fn letter_default() -> Self {
        let page_w = 816.0;
        let page_h = 1056.0;
        let content_rect = RectPx {
            x: 96.0,
            y: 96.0,
            width: 624.0,
            height: 864.0,
        };
        Self::from_page_and_content(page_w, page_h, content_rect)
    }

    /// Derive a [`FlowProConfig`] directly from a canonical model [`PageDef`].
    pub fn from_page_def(page_def: &PageDef) -> Self {
        let page_w = page_def.effective_width().to_px().max(72.0);
        let page_h = page_def.effective_height().to_px().max(72.0);
        let left_x = (page_def.margins.left.to_px() + page_def.gutter.to_px()).max(0.0);
        let top_y = page_def.content_top().to_px().max(0.0);
        let cw = page_def.content_width().to_px().max(36.0);
        let ch = page_def.content_height().to_px().max(36.0);
        Self::from_page_and_content(
            page_w,
            page_h,
            RectPx {
                x: left_x,
                y: top_y,
                width: cw,
                height: ch,
            },
        )
    }

    /// Construct a synchronized [`FlowProConfig`] where all 4 sub-solvers share the exact
    /// same page and content box dimensions.
    pub fn from_page_and_content(
        page_width_px: f64,
        page_height_px: f64,
        content_rect: RectPx,
    ) -> Self {
        let pw = page_width_px.max(36.0);
        let ph = page_height_px.max(36.0);
        let cr = RectPx {
            x: content_rect.x.max(0.0),
            y: content_rect.y.max(0.0),
            width: content_rect.width.max(16.0),
            height: content_rect.height.max(16.0),
        };
        let continuous_config = ContinuousSectionSolverConfig {
            page_width_px: pw,
            page_height_px: ph,
            content_rect: cr,
            ..ContinuousSectionSolverConfig::default()
        };
        let dp_config = PaginationDpConfig {
            page_height_px: cr.height,
            ..PaginationDpConfig::default()
        };
        let incremental_config = IncrementalRelayoutConfig {
            page_height_px: cr.height,
            content_width_px: cr.width,
            ..IncrementalRelayoutConfig::default()
        };
        Self {
            page_width_px: pw,
            page_height_px: ph,
            content_rect: cr,
            mode: FlowProMode::Auto,
            continuous_config,
            dp_config,
            dropcap_config: DropCapEngineConfig::default(),
            incremental_config,
            default_line_height_px: 19.2,
            default_baseline_ratio: 0.80,
        }
    }

    /// Update page size and uniform margins while synchronizing all sub-solver configurations.
    pub fn with_page_and_margins(
        mut self,
        page_width_px: f64,
        page_height_px: f64,
        margin_left: f64,
        margin_top: f64,
        margin_right: f64,
        margin_bottom: f64,
    ) -> Self {
        let content_rect = RectPx {
            x: margin_left.max(0.0),
            y: margin_top.max(0.0),
            width: (page_width_px - margin_left - margin_right).max(16.0),
            height: (page_height_px - margin_top - margin_bottom).max(16.0),
        };
        let updated = Self::from_page_and_content(page_width_px, page_height_px, content_rect);
        self.page_width_px = updated.page_width_px;
        self.page_height_px = updated.page_height_px;
        self.content_rect = updated.content_rect;
        self.continuous_config.page_width_px = updated.page_width_px;
        self.continuous_config.page_height_px = updated.page_height_px;
        self.continuous_config.content_rect = updated.content_rect;
        self.dp_config.page_height_px = updated.content_rect.height;
        self.incremental_config.page_height_px = updated.content_rect.height;
        self.incremental_config.content_width_px = updated.content_rect.width;
        self
    }
}

/// Unified rich flow block input processed by [`FlowProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowBlock {
    pub block_id: u64,
    pub section_id: u32,
    /// Optional section break initiated by this block (starts a new zone when set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_break: Option<SectionBreakKind>,
    /// Optional column zone specification active from this block onward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column_zone: Option<ColumnZoneSpec>,
    pub kind: DpBlockKind,
    /// Optional text snippet / semantic preview hashed into the content fingerprint.
    pub text_preview: String,
    pub line_heights_px: Vec<f64>,
    pub space_before_px: f64,
    pub space_after_px: f64,
    pub keep_with_next: bool,
    pub keep_lines_together: bool,
    pub widow_lines: usize,
    pub orphan_lines: usize,
    pub page_break_before: bool,
    pub column_break_before: bool,
    pub keep_heading_with_table: bool,
    pub footnotes: Vec<FootnoteRefSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_cap: Option<DropCapSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atomic_height_px: Option<f64>,
    pub preferred_break_before_bonus: f64,
    /// Monotonic edit revision counter hashed into [`BlockContentHash`] so text-only edits
    /// that keep line count identical still invalidate and repaint the block's page!
    pub content_revision: u64,
}

impl FlowBlock {
    /// Create a standard body paragraph block with `line_heights_px`.
    pub fn paragraph(block_id: u64, section_id: u32, line_heights_px: Vec<f64>) -> Self {
        Self {
            block_id,
            section_id,
            section_break: None,
            column_zone: None,
            kind: DpBlockKind::Paragraph,
            text_preview: String::new(),
            line_heights_px,
            space_before_px: 0.0,
            space_after_px: 6.0,
            keep_with_next: false,
            keep_lines_together: false,
            widow_lines: 2,
            orphan_lines: 2,
            page_break_before: false,
            column_break_before: false,
            keep_heading_with_table: false,
            footnotes: Vec::new(),
            drop_cap: None,
            atomic_height_px: None,
            preferred_break_before_bonus: 0.0,
            content_revision: 0,
        }
    }

    /// Create a heading block with `keep_with_next`, `keep_lines_together`, and
    /// `keep_heading_with_table` enabled by default.
    pub fn heading(block_id: u64, section_id: u32, level: u8, line_heights_px: Vec<f64>) -> Self {
        Self {
            block_id,
            section_id,
            section_break: None,
            column_zone: None,
            kind: DpBlockKind::Heading {
                level: level.clamp(1, 6),
            },
            text_preview: String::new(),
            line_heights_px,
            space_before_px: 10.0,
            space_after_px: 6.0,
            keep_with_next: true,
            keep_lines_together: true,
            widow_lines: 2,
            orphan_lines: 2,
            page_break_before: false,
            column_break_before: false,
            keep_heading_with_table: true,
            footnotes: Vec::new(),
            drop_cap: None,
            atomic_height_px: None,
            preferred_break_before_bonus: 25.0,
            content_revision: 0,
        }
    }

    /// Create a splittable table block.
    pub fn table(
        block_id: u64,
        section_id: u32,
        header_height_px: f64,
        row_heights_px: Vec<f64>,
        repeat_header: bool,
    ) -> Self {
        Self {
            block_id,
            section_id,
            section_break: None,
            column_zone: None,
            kind: DpBlockKind::Table {
                header_height_px: header_height_px.max(0.0),
                row_heights_px,
                repeat_header,
                splittable: true,
            },
            text_preview: String::new(),
            line_heights_px: Vec::new(),
            space_before_px: 6.0,
            space_after_px: 8.0,
            keep_with_next: false,
            keep_lines_together: false,
            widow_lines: 0,
            orphan_lines: 0,
            page_break_before: false,
            column_break_before: false,
            keep_heading_with_table: false,
            footnotes: Vec::new(),
            drop_cap: None,
            atomic_height_px: None,
            preferred_break_before_bonus: 0.0,
            content_revision: 0,
        }
    }

    /// Attach a Hancom drop-cap specification to this block.
    pub fn with_drop_cap(mut self, spec: DropCapSpec) -> Self {
        self.drop_cap = Some(spec);
        self
    }

    /// Attach a footnote reference to this block.
    pub fn with_footnote(mut self, footnote: FootnoteRefSpec) -> Self {
        self.footnotes.push(footnote);
        self
    }

    /// Start a new section/column zone at this block.
    pub fn with_section_zone(mut self, zone: ColumnZoneSpec) -> Self {
        self.section_id = zone.section_id;
        self.section_break = Some(zone.break_kind);
        self.column_zone = Some(zone);
        self
    }

    /// Enable `keep_with_next`.
    pub fn with_keep_with_next(mut self) -> Self {
        self.keep_with_next = true;
        self
    }

    /// Enable `keep_lines_together`.
    pub fn with_keep_lines_together(mut self) -> Self {
        self.keep_lines_together = true;
        self
    }

    /// Set explicit widow and orphan line counts.
    pub fn with_widow_orphan(mut self, widow_lines: usize, orphan_lines: usize) -> Self {
        self.widow_lines = widow_lines;
        self.orphan_lines = orphan_lines;
        self
    }

    /// Force a hard page break immediately before this block.
    pub fn with_page_break_before(mut self) -> Self {
        self.page_break_before = true;
        self
    }

    /// Attach preview text for hashing and diagnostics.
    pub fn with_text(mut self, text: impl Into<String>) -> Self {
        self.text_preview = text.into();
        self
    }

    /// Effective discrete vertical line/row heights for uniform height accounting.
    pub fn effective_line_heights(&self) -> Vec<f64> {
        match &self.kind {
            DpBlockKind::Paragraph | DpBlockKind::Heading { .. } => {
                if self.line_heights_px.is_empty() {
                    vec![0.0]
                } else {
                    self.line_heights_px.clone()
                }
            }
            DpBlockKind::Table {
                header_height_px,
                row_heights_px,
                ..
            } => {
                let mut v = Vec::with_capacity(row_heights_px.len() + 1);
                if *header_height_px > ENGINE_EPS {
                    v.push(*header_height_px);
                }
                v.extend(row_heights_px.iter().copied());
                if v.is_empty() {
                    v.push(0.0);
                }
                v
            }
            DpBlockKind::Figure
            | DpBlockKind::Equation
            | DpBlockKind::SectionDivider
            | DpBlockKind::Spacer => vec![self.atomic_height_px.unwrap_or(0.0).max(0.0)],
        }
    }

    /// Compute deterministic [`BlockContentHash`] over all geometric, constraint, text, and
    /// drop-cap fields of this block.
    pub fn content_hash(&self) -> BlockContentHash {
        let lines = self.effective_line_heights();
        let fn_pairs: Vec<(u32, f64)> = self
            .footnotes
            .iter()
            .map(|f| (f.footnote_id, f.body_height_px))
            .collect();
        let dropcap_lines = self
            .drop_cap
            .as_ref()
            .map_or(0, |d| d.line_span.line_count());
        let mut salt_buf = Vec::with_capacity(self.text_preview.len() + 16);
        salt_buf.extend_from_slice(&self.content_revision.to_le_bytes());
        salt_buf.extend_from_slice(self.text_preview.as_bytes());
        if let Some(ref dc) = self.drop_cap {
            salt_buf.extend_from_slice(dc.glyph_text.as_bytes());
        }
        let salt = fnv1a_64(&salt_buf);
        BlockContentHash::compute(
            self.section_id,
            &lines,
            self.space_before_px,
            self.space_after_px,
            self.keep_with_next,
            self.keep_lines_together,
            self.widow_lines,
            self.orphan_lines,
            self.page_break_before,
            &fn_pairs,
            dropcap_lines,
            salt,
        )
    }

    /// Convert this block into a [`PaginationBlock`] for [`PaginationDpSolver`].
    pub fn to_pagination_block(&self, extra_min_height_px: f64) -> PaginationBlock {
        let mut line_heights = self.line_heights_px.clone();
        // If a drop-cap overflows a short paragraph, expand the final line's visual footprint
        // by spillover so downstream blocks do not collide with the drop-cap bottom!
        if extra_min_height_px > ENGINE_EPS
            && matches!(
                self.kind,
                DpBlockKind::Paragraph | DpBlockKind::Heading { .. }
            )
            && let Some(last_lh) = line_heights.last_mut()
        {
            *last_lh += extra_min_height_px;
        }
        PaginationBlock {
            block_id: self.block_id,
            section_idx: self.section_id as usize,
            kind: self.kind.clone(),
            line_heights_px: line_heights,
            space_before_px: self.space_before_px,
            space_after_px: self.space_after_px,
            keep_with_next: self.keep_with_next,
            keep_lines_together: self.keep_lines_together,
            widow_lines: self.widow_lines,
            orphan_lines: self.orphan_lines,
            page_break_before: self.page_break_before,
            column_break_before: self.column_break_before,
            keep_heading_with_table: self.keep_heading_with_table,
            footnotes: self.footnotes.clone(),
            atomic_height_px: self.atomic_height_px,
            preferred_break_before_bonus: self.preferred_break_before_bonus,
        }
    }

    /// Convert this block into an [`IncrementalBlockInput`] for [`IncrementalRelayoutEngine`].
    pub fn to_incremental_input(&self) -> IncrementalBlockInput {
        let lines = self.effective_line_heights();
        let fn_pairs: Vec<(u32, f64)> = self
            .footnotes
            .iter()
            .map(|f| (f.footnote_id, f.body_height_px))
            .collect();
        let dropcap_lines = self
            .drop_cap
            .as_ref()
            .map_or(0, |d| d.line_span.line_count());
        IncrementalBlockInput {
            block_id: self.block_id,
            section_id: self.section_id,
            content_hash: self.content_hash(),
            line_heights_px: lines,
            space_before_px: self.space_before_px,
            space_after_px: self.space_after_px,
            keep_with_next: self.keep_with_next,
            keep_lines_together: self.keep_lines_together,
            widow_lines: self.widow_lines,
            orphan_lines: self.orphan_lines,
            page_break_before: self.page_break_before,
            footnote_heights: fn_pairs,
            dropcap_lines,
        }
    }

    /// Convert this block into discrete [`ZoneFlowAtom`] lines for [`ContinuousSectionSolver`].
    pub fn to_zone_atoms(&self) -> Vec<ZoneFlowAtom> {
        let lines = self.effective_line_heights();
        let mut atoms = ZoneFlowAtom::expand_paragraph(
            self.block_id,
            &lines,
            self.space_before_px,
            self.space_after_px,
            self.keep_with_next,
            self.keep_lines_together,
            self.widow_lines >= 2 || self.orphan_lines >= 2,
            self.column_break_before,
        );
        // Attach footnote heights to their referenced line atoms.
        let total = atoms.len();
        for f in &self.footnotes {
            if total > 0 {
                let idx = f.anchor_line_index.min(total - 1);
                atoms[idx].footnote_height_px += f.body_height_px.max(0.0);
            }
        }
        atoms
    }
}

/// One placed block fragment inside a [`FlowRegion`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedFlowBlock {
    pub block_id: u64,
    pub line_start: usize,
    pub line_end: usize,
    pub bounds: RectPx,
    pub has_drop_cap: bool,
    pub footnote_count: usize,
}

/// A laid-out geometric flow region (one column of a zone band, or the page's footnote region).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowRegion {
    pub region_id: u32,
    pub section_id: u32,
    pub page_index: usize,
    pub zone_index: usize,
    pub column_index: usize,
    pub column_count_in_zone: usize,
    pub bounds: RectPx,
    pub used_height_px: f64,
    pub balance_imbalance_px: f64,
    pub is_footnote_region: bool,
    pub placed_blocks: Vec<PlacedFlowBlock>,
    pub dropcap_placements: Vec<DropCapGlyphPlacement>,
}

/// Complete laid-out page output emitted by [`FlowProEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowPageResult {
    pub page_index: usize,
    /// 1-based physical sheet number (`page_index + 1`).
    pub physical_page_number: u32,
    pub is_blank_filler: bool,
    pub page_rect: RectPx,
    pub content_rect: RectPx,
    pub regions: Vec<FlowRegion>,
    pub separator_rules: Vec<RectPx>,
    pub footnotes: Vec<PlacedFootnoteSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footnote_area_rect: Option<RectPx>,
    pub used_height_px: f64,
    pub remaining_height_px: f64,
    pub badness_cost: f64,
    pub boundary_checkpoint: PageBoundaryCheckpoint,
    pub dropcap_solutions: Vec<(u64, DropCapWrapSolution)>,
}

impl FlowPageResult {
    /// Number of non-footnote body regions on this page.
    pub fn body_region_count(&self) -> usize {
        self.regions
            .iter()
            .filter(|r| !r.is_footnote_region)
            .count()
    }

    /// Number of distinct continuous zone bands stacked vertically on this page.
    pub fn distinct_zone_count(&self) -> usize {
        let mut zones: Vec<usize> = self
            .regions
            .iter()
            .filter(|r| !r.is_footnote_region)
            .map(|r| r.zone_index)
            .collect();
        zones.sort_unstable();
        zones.dedup();
        zones.len()
    }
}

/// Aggregate telemetry returned alongside full or incremental [`FlowProEngine`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct FlowProTelemetry {
    pub total_pages: usize,
    pub total_regions: usize,
    pub total_blocks: usize,
    pub same_page_section_transitions: usize,
    pub blank_filler_pages: usize,
    pub balanced_zones: usize,
    pub co_located_footnotes: usize,
    pub deferred_footnotes: usize,
    pub dropcaps_resolved: usize,
    pub stepped_dropcaps: usize,
    pub keep_chains_preserved: usize,
    pub widow_orphan_violations: usize,
    pub dp_total_cost: f64,
    pub used_windowed_dp: bool,
}

/// Result of a full [`FlowProEngine::layout_document`] pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowProDocumentResult {
    pub pages: Vec<FlowPageResult>,
    pub telemetry: FlowProTelemetry,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dp_solution: Option<PaginationDpSolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous_result: Option<ContinuousFlowResult>,
}

/// Result of an incremental [`FlowProEngine::relayout_incremental`] pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlowProIncrementalResult {
    pub pages: Vec<FlowPageResult>,
    pub diff: FlowIncrementalDiff,
    pub telemetry: FlowProTelemetry,
}

/// Unified high-level layout engine orchestrating continuous multi-region sections,
/// global DP pagination chains, Hancom drop-cap contour wrapping, and O(1)-page incremental
/// dirty-block relayout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowProEngine {
    pub config: FlowProConfig,
    pub continuous_solver: ContinuousSectionSolver,
    pub dp_solver: PaginationDpSolver,
    pub dropcap_engine: DropCapWrapEngine,
    pub incremental_engine: IncrementalRelayoutEngine,
    last_pages: Vec<FlowPageResult>,
    last_blocks: Vec<FlowBlock>,
    last_telemetry: FlowProTelemetry,
}

impl Default for FlowProEngine {
    fn default() -> Self {
        Self::new(FlowProConfig::a4_default())
    }
}

impl FlowProEngine {
    /// Construct a new [`FlowProEngine`] with synchronized sub-solvers.
    pub fn new(config: FlowProConfig) -> Self {
        Self {
            continuous_solver: ContinuousSectionSolver::with_config(config.continuous_config),
            dp_solver: PaginationDpSolver::with_config(config.dp_config),
            dropcap_engine: DropCapWrapEngine::with_config(config.dropcap_config),
            incremental_engine: IncrementalRelayoutEngine::new(config.incremental_config),
            config,
            last_pages: Vec::new(),
            last_blocks: Vec::new(),
            last_telemetry: FlowProTelemetry::default(),
        }
    }

    /// Construct a default A4 engine.
    pub fn with_default_a4() -> Self {
        Self::new(FlowProConfig::a4_default())
    }

    /// Read-only access to pages from the most recent layout pass.
    #[inline]
    pub fn last_pages(&self) -> &[FlowPageResult] {
        &self.last_pages
    }

    /// Read-only access to telemetry from the most recent layout pass.
    #[inline]
    pub fn last_telemetry(&self) -> FlowProTelemetry {
        self.last_telemetry
    }

    /// Current incremental block-layout cache hit ratio (`[0.0, 1.0]`).
    #[inline]
    pub fn cache_hit_rate(&self) -> f64 {
        self.incremental_engine.block_cache.hit_rate()
    }

    /// Reset cached pages, checkpoints, and block cache.
    pub fn reset(&mut self) {
        self.last_pages.clear();
        self.last_blocks.clear();
        self.last_telemetry = FlowProTelemetry::default();
        self.incremental_engine = IncrementalRelayoutEngine::new(self.config.incremental_config);
    }

    /// Directly solve drop-cap contour wrapping for a single [`DropCapSpec`].
    pub fn solve_dropcap(
        &self,
        spec: &DropCapSpec,
        line_bands: &[LineBandSpec],
    ) -> DropCapWrapSolution {
        self.dropcap_engine.solve_dropcap(spec, line_bands)
    }

    /// Run a full document layout, automatically dispatching between continuous multi-region
    /// flow and global DP pagination (or honoring `config.mode`), resolving all drop-caps,
    /// and seeding the incremental checkpoint table for subsequent edits.
    pub fn layout_document(&mut self, blocks: &[FlowBlock]) -> FlowProDocumentResult {
        let use_continuous = match self.config.mode {
            FlowProMode::ContinuousMultiRegion => true,
            FlowProMode::GlobalDpPagination => false,
            FlowProMode::Auto => blocks.iter().any(|b| {
                b.column_zone.as_ref().is_some_and(|z| z.column_count > 1)
                    || matches!(
                        b.section_break,
                        Some(
                            SectionBreakKind::Continuous
                                | SectionBreakKind::EvenPage
                                | SectionBreakKind::OddPage
                                | SectionBreakKind::Column
                        )
                    )
            }),
        };

        if use_continuous {
            self.layout_continuous(blocks)
        } else {
            self.layout_dp(blocks)
        }
    }

    /// Run the multi-region continuous balanced-column pipeline over `blocks`.
    pub fn layout_continuous(&mut self, blocks: &[FlowBlock]) -> FlowProDocumentResult {
        let dropcap_map = self.resolve_block_dropcaps(blocks);
        let section_inputs = self.build_continuous_section_inputs(blocks);
        let cont_result = self.continuous_solver.layout_sections(&section_inputs);

        // Seed incremental checkpoint engine in parallel so future single-paragraph edits converge.
        let inc_inputs: Vec<IncrementalBlockInput> =
            blocks.iter().map(FlowBlock::to_incremental_input).collect();
        let _ = self.incremental_engine.layout_full(&inc_inputs);

        let block_lookup: BTreeMap<u64, &FlowBlock> =
            blocks.iter().map(|b| (b.block_id, b)).collect();
        let page_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: self.config.page_width_px,
            height: self.config.page_height_px,
        };
        let content_rect = self.config.content_rect;

        let mut pages = Vec::with_capacity(cont_result.pages.len());
        let mut total_regions = 0usize;
        let mut co_located_fn = 0usize;
        let mut next_region_id = 1u32;

        for cp in &cont_result.pages {
            let mut regions = Vec::new();
            let mut sep_rules = Vec::new();
            let mut page_footnotes = Vec::new();
            let mut page_dropcaps: Vec<(u64, DropCapWrapSolution)> = Vec::new();

            for zone in &cp.zones {
                sep_rules.extend(zone.separator_lines.iter().copied());
                for col in &zone.columns {
                    let mut placed_blocks: Vec<PlacedFlowBlock> = Vec::new();
                    let mut col_dropcaps: Vec<DropCapGlyphPlacement> = Vec::new();

                    // Group contiguous placed atoms in this column by `block_id`.
                    for atom in zone
                        .placements
                        .iter()
                        .filter(|p| p.col_index == col.col_index)
                    {
                        if atom.footnote_height_px > ENGINE_EPS {
                            co_located_fn += 1;
                            page_footnotes.push(PlacedFootnoteSlice {
                                footnote_id: (page_footnotes.len() + 1) as u32,
                                anchor_block_id: atom.block_id,
                                anchor_line_index: atom.line_index,
                                height_px: atom.footnote_height_px,
                                is_continuation: false,
                                is_complete: true,
                                co_located: true,
                            });
                        }

                        if atom.line_index == 0
                            && let Some(sol) = dropcap_map.get(&atom.block_id)
                        {
                            let mut translated = sol.placement.clone();
                            translated.glyph_rect.x += col.x_px - content_rect.x;
                            translated.glyph_rect.y += atom.y_px;
                            translated.outer_box_rect.x += col.x_px - content_rect.x;
                            translated.outer_box_rect.y += atom.y_px;
                            col_dropcaps.push(translated);
                            if !page_dropcaps.iter().any(|(bid, _)| *bid == atom.block_id) {
                                page_dropcaps.push((atom.block_id, sol.clone()));
                            }
                        }

                        if let Some(last) = placed_blocks.last_mut()
                            && last.block_id == atom.block_id
                            && last.line_end == atom.line_index
                        {
                            last.line_end = atom.line_index + 1;
                            last.bounds.height += atom.height_px;
                            if atom.footnote_height_px > ENGINE_EPS {
                                last.footnote_count += 1;
                            }
                        } else {
                            let has_dc = block_lookup
                                .get(&atom.block_id)
                                .is_some_and(|b| b.drop_cap.is_some());
                            placed_blocks.push(PlacedFlowBlock {
                                block_id: atom.block_id,
                                line_start: atom.line_index,
                                line_end: atom.line_index + 1,
                                bounds: RectPx {
                                    x: atom.x_px,
                                    y: atom.y_px,
                                    width: atom.width_px,
                                    height: atom.height_px,
                                },
                                has_drop_cap: has_dc && atom.line_index == 0,
                                footnote_count: usize::from(atom.footnote_height_px > ENGINE_EPS),
                            });
                        }
                    }

                    regions.push(FlowRegion {
                        region_id: next_region_id,
                        section_id: zone.section_id,
                        page_index: cp.page_index,
                        zone_index: zone.zone_band_index,
                        column_index: col.col_index,
                        column_count_in_zone: zone.columns.len(),
                        bounds: RectPx {
                            x: col.x_px,
                            y: col.top_y_px,
                            width: col.width_px,
                            height: col.height_px,
                        },
                        used_height_px: col.used_height_px,
                        balance_imbalance_px: zone.balance_trace.imbalance_px,
                        is_footnote_region: false,
                        placed_blocks,
                        dropcap_placements: col_dropcaps,
                    });
                    next_region_id += 1;
                }
            }

            let footnote_area_rect = if cp.footnote_area_height_px > ENGINE_EPS {
                let fn_rect = RectPx {
                    x: content_rect.x,
                    y: content_rect.y + content_rect.height - cp.footnote_area_height_px,
                    width: content_rect.width,
                    height: cp.footnote_area_height_px,
                };
                regions.push(FlowRegion {
                    region_id: next_region_id,
                    section_id: cp.zones.last().map_or(0, |z| z.section_id),
                    page_index: cp.page_index,
                    zone_index: cp.zones.len(),
                    column_index: 0,
                    column_count_in_zone: 1,
                    bounds: fn_rect,
                    used_height_px: cp.footnote_area_height_px,
                    balance_imbalance_px: 0.0,
                    is_footnote_region: true,
                    placed_blocks: Vec::new(),
                    dropcap_placements: Vec::new(),
                });
                next_region_id += 1;
                Some(fn_rect)
            } else {
                None
            };

            total_regions += regions.len();
            let checkpoint = self
                .incremental_engine
                .checkpoints()
                .get(cp.page_index)
                .cloned()
                .unwrap_or_else(|| PageBoundaryCheckpoint {
                    page_index: cp.page_index,
                    running_page_number: cp.physical_page_number,
                    ..PageBoundaryCheckpoint::default()
                });

            pages.push(FlowPageResult {
                page_index: cp.page_index,
                physical_page_number: cp.physical_page_number,
                is_blank_filler: cp.is_blank_filler,
                page_rect,
                content_rect,
                regions,
                separator_rules: sep_rules,
                footnotes: page_footnotes,
                footnote_area_rect,
                used_height_px: cp.total_used_height_px,
                remaining_height_px: cp.remaining_height_px,
                badness_cost: 0.0,
                boundary_checkpoint: checkpoint,
                dropcap_solutions: page_dropcaps,
            });
        }

        let stepped_dropcaps = dropcap_map
            .values()
            .filter(|s| s.has_stepped_contour)
            .count();
        let telemetry = FlowProTelemetry {
            total_pages: pages.len(),
            total_regions,
            total_blocks: blocks.len(),
            same_page_section_transitions: cont_result.same_page_transitions,
            blank_filler_pages: cont_result.blank_filler_pages,
            balanced_zones: cont_result.total_balanced_zones,
            co_located_footnotes: co_located_fn,
            deferred_footnotes: 0,
            dropcaps_resolved: dropcap_map.len(),
            stepped_dropcaps,
            keep_chains_preserved: 0,
            widow_orphan_violations: 0,
            dp_total_cost: 0.0,
            used_windowed_dp: false,
        };

        self.last_pages = pages.clone();
        self.last_blocks = blocks.to_vec();
        self.last_telemetry = telemetry;

        FlowProDocumentResult {
            pages,
            telemetry,
            dp_solution: None,
            continuous_result: Some(cont_result),
        }
    }

    /// Run the global Dynamic Programming pagination pipeline over `blocks`.
    pub fn layout_dp(&mut self, blocks: &[FlowBlock]) -> FlowProDocumentResult {
        let dropcap_map = self.resolve_block_dropcaps(blocks);
        let dp_blocks: Vec<PaginationBlock> = blocks
            .iter()
            .map(|b| {
                let spillover = dropcap_map
                    .get(&b.block_id)
                    .map_or(0.0, |sol| sol.spillover_height_px);
                b.to_pagination_block(spillover)
            })
            .collect();
        let dp_sol = self.dp_solver.solve(&dp_blocks);

        let inc_inputs: Vec<IncrementalBlockInput> =
            blocks.iter().map(FlowBlock::to_incremental_input).collect();
        let _ = self.incremental_engine.layout_full(&inc_inputs);

        let page_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: self.config.page_width_px,
            height: self.config.page_height_px,
        };
        let content_rect = self.config.content_rect;
        let collapse_sb = self.config.dp_config.collapse_space_before_at_page_top;

        let mut pages = Vec::with_capacity(dp_sol.pages.len());
        let mut total_regions = 0usize;
        let mut next_region_id = 1u32;

        for dp_page in &dp_sol.pages {
            let mut placed_blocks: Vec<PlacedFlowBlock> = Vec::new();
            let mut region_dropcaps: Vec<DropCapGlyphPlacement> = Vec::new();
            let mut page_dropcaps: Vec<(u64, DropCapWrapSolution)> = Vec::new();
            let mut cursor_y = content_rect.y;
            let page_atoms = &dp_sol.atoms[dp_page.atom_start..dp_page.atom_end];
            let sec_id = page_atoms.first().map_or(0, |a| a.section_idx as u32);

            for (offset, atom) in page_atoms.iter().enumerate() {
                let ah = atom.effective_height_px(offset == 0, collapse_sb);
                if atom.is_block_start
                    && let Some(sol) = dropcap_map.get(&atom.block_id)
                {
                    let mut translated = sol.placement.clone();
                    translated.glyph_rect.y += cursor_y - content_rect.y;
                    translated.outer_box_rect.y += cursor_y - content_rect.y;
                    region_dropcaps.push(translated);
                    page_dropcaps.push((atom.block_id, sol.clone()));
                }

                if let Some(last) = placed_blocks.last_mut()
                    && last.block_id == atom.block_id
                    && last.line_end == atom.sub_index
                {
                    last.line_end = atom.sub_index + 1;
                    last.bounds.height += ah;
                    last.footnote_count += atom.attached_footnotes.len();
                } else {
                    placed_blocks.push(PlacedFlowBlock {
                        block_id: atom.block_id,
                        line_start: atom.sub_index,
                        line_end: atom.sub_index + 1,
                        bounds: RectPx {
                            x: content_rect.x,
                            y: cursor_y,
                            width: content_rect.width,
                            height: ah,
                        },
                        has_drop_cap: atom.is_block_start
                            && dropcap_map.contains_key(&atom.block_id),
                        footnote_count: atom.attached_footnotes.len(),
                    });
                }
                cursor_y += ah;
            }

            let mut regions = vec![FlowRegion {
                region_id: next_region_id,
                section_id: sec_id,
                page_index: dp_page.page_index,
                zone_index: 0,
                column_index: 0,
                column_count_in_zone: 1,
                bounds: RectPx {
                    x: content_rect.x,
                    y: content_rect.y,
                    width: content_rect.width,
                    height: dp_page.body_height_px,
                },
                used_height_px: dp_page.body_height_px,
                balance_imbalance_px: 0.0,
                is_footnote_region: false,
                placed_blocks,
                dropcap_placements: region_dropcaps,
            }];
            next_region_id += 1;

            let total_fn_h = dp_page.footnote_height_px + dp_page.separator_height_px;
            let footnote_area_rect = if total_fn_h > ENGINE_EPS {
                let fn_rect = RectPx {
                    x: content_rect.x,
                    y: content_rect.y + content_rect.height - total_fn_h,
                    width: content_rect.width,
                    height: total_fn_h,
                };
                regions.push(FlowRegion {
                    region_id: next_region_id,
                    section_id: sec_id,
                    page_index: dp_page.page_index,
                    zone_index: 1,
                    column_index: 0,
                    column_count_in_zone: 1,
                    bounds: fn_rect,
                    used_height_px: total_fn_h,
                    balance_imbalance_px: 0.0,
                    is_footnote_region: true,
                    placed_blocks: Vec::new(),
                    dropcap_placements: Vec::new(),
                });
                next_region_id += 1;
                Some(fn_rect)
            } else {
                None
            };

            total_regions += regions.len();
            let checkpoint = self
                .incremental_engine
                .checkpoints()
                .get(dp_page.page_index)
                .cloned()
                .unwrap_or_else(|| PageBoundaryCheckpoint {
                    page_index: dp_page.page_index,
                    running_page_number: (dp_page.page_index + 1) as u32,
                    ..PageBoundaryCheckpoint::default()
                });

            pages.push(FlowPageResult {
                page_index: dp_page.page_index,
                physical_page_number: (dp_page.page_index + 1) as u32,
                is_blank_filler: false,
                page_rect,
                content_rect,
                regions,
                separator_rules: Vec::new(),
                footnotes: dp_page.placed_footnotes.clone(),
                footnote_area_rect,
                used_height_px: dp_page.total_used_height_px,
                remaining_height_px: dp_page.slack_px,
                badness_cost: dp_page.page_badness_cost,
                boundary_checkpoint: checkpoint,
                dropcap_solutions: page_dropcaps,
            });
        }

        let stepped_dropcaps = dropcap_map
            .values()
            .filter(|s| s.has_stepped_contour)
            .count();
        let telemetry = FlowProTelemetry {
            total_pages: pages.len(),
            total_regions,
            total_blocks: blocks.len(),
            same_page_section_transitions: 0,
            blank_filler_pages: 0,
            balanced_zones: 0,
            co_located_footnotes: dp_sol.co_located_footnotes,
            deferred_footnotes: dp_sol.deferred_footnotes,
            dropcaps_resolved: dropcap_map.len(),
            stepped_dropcaps,
            keep_chains_preserved: dp_sol.keep_chains_preserved,
            widow_orphan_violations: dp_sol.widow_orphan_violations,
            dp_total_cost: dp_sol.total_cost,
            used_windowed_dp: dp_sol.used_windowed_solver,
        };

        self.last_pages = pages.clone();
        self.last_blocks = blocks.to_vec();
        self.last_telemetry = telemetry;

        FlowProDocumentResult {
            pages,
            telemetry,
            dp_solution: Some(dp_sol),
            continuous_result: None,
        }
    }

    /// Incrementally re-flow `updated_blocks` after `edits`, copying untouched pages verbatim,
    /// shifting converged tail pages without recomputation, and rebuilding ONLY repainted/added
    /// [`FlowPageResult`]s!
    pub fn relayout_incremental(
        &mut self,
        updated_blocks: &[FlowBlock],
        edits: &[DocumentEditOp],
    ) -> FlowProIncrementalResult {
        let inc_inputs: Vec<IncrementalBlockInput> = updated_blocks
            .iter()
            .map(FlowBlock::to_incremental_input)
            .collect();
        let diff = self
            .incremental_engine
            .relayout_after_edits(&inc_inputs, edits);

        let page_rect = RectPx {
            x: 0.0,
            y: 0.0,
            width: self.config.page_width_px,
            height: self.config.page_height_px,
        };
        let content_rect = self.config.content_rect;

        // Build lookup from status table so we only materialize repainted/added pages!
        let mut new_pages: Vec<FlowPageResult> = Vec::with_capacity(diff.total_pages_after);
        let inc_pages = self.incremental_engine.pages();
        let mut total_regions = 0usize;
        let mut dropcaps_resolved = 0usize;
        let mut stepped_dropcaps = 0usize;

        for (idx, status) in &diff.page_statuses {
            match *status {
                PageDiffStatus::Removed { .. } => {}
                PageDiffStatus::Unchanged => {
                    if let Some(prev_page) = self.last_pages.get(*idx) {
                        total_regions += prev_page.regions.len();
                        new_pages.push(prev_page.clone());
                    } else if let Some(inc_rec) = inc_pages.get(*idx) {
                        let built = self.materialize_incremental_page(
                            inc_rec,
                            updated_blocks,
                            page_rect,
                            content_rect,
                            &mut dropcaps_resolved,
                            &mut stepped_dropcaps,
                        );
                        total_regions += built.regions.len();
                        new_pages.push(built);
                    }
                }
                PageDiffStatus::Shifted {
                    old_page_index,
                    new_page_index,
                    ..
                } => {
                    if let Some(prev_page) = self.last_pages.get(old_page_index) {
                        let mut shifted = prev_page.clone();
                        shifted.page_index = new_page_index;
                        shifted.physical_page_number = (new_page_index + 1) as u32;
                        for r in &mut shifted.regions {
                            r.page_index = new_page_index;
                        }
                        if let Some(inc_rec) = inc_pages.get(new_page_index) {
                            shifted.boundary_checkpoint = inc_rec.checkpoint.clone();
                        }
                        total_regions += shifted.regions.len();
                        new_pages.push(shifted);
                    } else if let Some(inc_rec) = inc_pages.get(new_page_index) {
                        let built = self.materialize_incremental_page(
                            inc_rec,
                            updated_blocks,
                            page_rect,
                            content_rect,
                            &mut dropcaps_resolved,
                            &mut stepped_dropcaps,
                        );
                        total_regions += built.regions.len();
                        new_pages.push(built);
                    }
                }
                PageDiffStatus::Repainted { .. } | PageDiffStatus::Added => {
                    if let Some(inc_rec) = inc_pages.get(*idx) {
                        let built = self.materialize_incremental_page(
                            inc_rec,
                            updated_blocks,
                            page_rect,
                            content_rect,
                            &mut dropcaps_resolved,
                            &mut stepped_dropcaps,
                        );
                        total_regions += built.regions.len();
                        new_pages.push(built);
                    }
                }
            }
        }

        let telemetry = FlowProTelemetry {
            total_pages: new_pages.len(),
            total_regions,
            total_blocks: updated_blocks.len(),
            same_page_section_transitions: 0,
            blank_filler_pages: 0,
            balanced_zones: 0,
            co_located_footnotes: new_pages.iter().map(|p| p.footnotes.len()).sum(),
            deferred_footnotes: 0,
            dropcaps_resolved,
            stepped_dropcaps,
            keep_chains_preserved: 0,
            widow_orphan_violations: 0,
            dp_total_cost: 0.0,
            used_windowed_dp: false,
        };

        self.last_pages = new_pages.clone();
        self.last_blocks = updated_blocks.to_vec();
        self.last_telemetry = telemetry;

        FlowProIncrementalResult {
            pages: new_pages,
            diff,
            telemetry,
        }
    }

    fn materialize_incremental_page(
        &self,
        inc_rec: &IncrementalPageRecord,
        blocks: &[FlowBlock],
        page_rect: RectPx,
        content_rect: RectPx,
        dropcaps_resolved: &mut usize,
        stepped_dropcaps: &mut usize,
    ) -> FlowPageResult {
        let mut placed_blocks = Vec::with_capacity(inc_rec.block_slices.len());
        let mut region_dropcaps = Vec::new();
        let mut page_dropcaps = Vec::new();
        let mut footnotes = Vec::new();

        for slice in &inc_rec.block_slices {
            let mut has_dc = false;
            if let Some(block) = blocks.get(slice.block_idx) {
                if slice.line_start == 0
                    && let Some(ref dc_spec) = block.drop_cap
                {
                    let lines = block.effective_line_heights();
                    let bands = build_line_bands_from_heights(
                        content_rect.x,
                        content_rect.width,
                        content_rect.y + slice.y_top_px,
                        &lines,
                        self.config.default_baseline_ratio,
                    );
                    let sol = self.dropcap_engine.solve_dropcap(dc_spec, &bands);
                    *dropcaps_resolved += 1;
                    if sol.has_stepped_contour {
                        *stepped_dropcaps += 1;
                    }
                    region_dropcaps.push(sol.placement.clone());
                    page_dropcaps.push((block.block_id, sol));
                    has_dc = true;
                }
                if slice.line_start == 0 {
                    for f in &block.footnotes {
                        footnotes.push(PlacedFootnoteSlice {
                            footnote_id: f.footnote_id,
                            anchor_block_id: block.block_id,
                            anchor_line_index: f.anchor_line_index,
                            height_px: f.body_height_px,
                            is_continuation: false,
                            is_complete: true,
                            co_located: true,
                        });
                    }
                }
            }
            placed_blocks.push(PlacedFlowBlock {
                block_id: slice.block_id,
                line_start: slice.line_start,
                line_end: slice.line_end,
                bounds: RectPx {
                    x: content_rect.x,
                    y: content_rect.y + slice.y_top_px,
                    width: content_rect.width,
                    height: slice.height_px,
                },
                has_drop_cap: has_dc,
                footnote_count: usize::from(slice.footnote_height_px > ENGINE_EPS),
            });
        }

        let body_h = (inc_rec.used_height_px - inc_rec.footnote_height_px).max(0.0);
        let mut regions = vec![FlowRegion {
            region_id: (inc_rec.page_index as u32) * 2 + 1,
            section_id: inc_rec.checkpoint.section_id,
            page_index: inc_rec.page_index,
            zone_index: 0,
            column_index: 0,
            column_count_in_zone: 1,
            bounds: RectPx {
                x: content_rect.x,
                y: content_rect.y,
                width: content_rect.width,
                height: body_h,
            },
            used_height_px: body_h,
            balance_imbalance_px: 0.0,
            is_footnote_region: false,
            placed_blocks,
            dropcap_placements: region_dropcaps,
        }];

        let footnote_area_rect = if inc_rec.footnote_height_px > ENGINE_EPS {
            let fn_rect = RectPx {
                x: content_rect.x,
                y: content_rect.y + content_rect.height - inc_rec.footnote_height_px,
                width: content_rect.width,
                height: inc_rec.footnote_height_px,
            };
            regions.push(FlowRegion {
                region_id: (inc_rec.page_index as u32) * 2 + 2,
                section_id: inc_rec.checkpoint.section_id,
                page_index: inc_rec.page_index,
                zone_index: 1,
                column_index: 0,
                column_count_in_zone: 1,
                bounds: fn_rect,
                used_height_px: inc_rec.footnote_height_px,
                balance_imbalance_px: 0.0,
                is_footnote_region: true,
                placed_blocks: Vec::new(),
                dropcap_placements: Vec::new(),
            });
            Some(fn_rect)
        } else {
            None
        };

        FlowPageResult {
            page_index: inc_rec.page_index,
            physical_page_number: (inc_rec.page_index + 1) as u32,
            is_blank_filler: false,
            page_rect,
            content_rect,
            regions,
            separator_rules: Vec::new(),
            footnotes,
            footnote_area_rect,
            used_height_px: inc_rec.used_height_px,
            remaining_height_px: (content_rect.height - inc_rec.used_height_px).max(0.0),
            badness_cost: 0.0,
            boundary_checkpoint: inc_rec.checkpoint.clone(),
            dropcap_solutions: page_dropcaps,
        }
    }

    fn resolve_block_dropcaps(&self, blocks: &[FlowBlock]) -> BTreeMap<u64, DropCapWrapSolution> {
        let mut out = BTreeMap::new();
        let content_rect = self.config.content_rect;
        for block in blocks {
            if let Some(ref dc_spec) = block.drop_cap {
                let lines = block.effective_line_heights();
                let bands = build_line_bands_from_heights(
                    content_rect.x,
                    content_rect.width,
                    0.0,
                    &lines,
                    self.config.default_baseline_ratio,
                );
                let sol = self.dropcap_engine.solve_dropcap(dc_spec, &bands);
                out.insert(block.block_id, sol);
            }
        }
        out
    }

    fn build_continuous_section_inputs(&self, blocks: &[FlowBlock]) -> Vec<ContinuousSectionInput> {
        let mut sections: Vec<ContinuousSectionInput> = Vec::new();
        let default_w = self.config.content_rect.width;

        for block in blocks {
            let starts_new_section = sections.is_empty()
                || block.column_zone.is_some()
                || block.section_break.is_some()
                || sections
                    .last()
                    .is_some_and(|s| s.zone.section_id != block.section_id);

            if starts_new_section {
                let zone = if let Some(ref z) = block.column_zone {
                    z.clone()
                } else {
                    let break_kind = block.section_break.unwrap_or(if sections.is_empty() {
                        SectionBreakKind::Continuous
                    } else {
                        SectionBreakKind::NextPage
                    });
                    ColumnZoneSpec::single_column(block.section_id, break_kind, default_w)
                };
                sections.push(ContinuousSectionInput {
                    zone,
                    atoms: Vec::new(),
                });
            }

            if let Some(active) = sections.last_mut() {
                active.atoms.extend(block.to_zone_atoms());
            }
        }
        sections
    }
}

/// Convert a canonical [`Document`] IR into [`FlowBlock`]s consumable by [`FlowProEngine`].
///
/// Maps section column definitions (`ColDef`), paragraph keep/widow/orphan flags (`ParaShape`),
/// headings, tables (`repeat_header`), equations, and inline footnotes into unified [`FlowBlock`]s.
pub fn blocks_from_model_document(doc: &Document, config: &FlowProConfig) -> Vec<FlowBlock> {
    let mut blocks = Vec::new();
    let mut next_block_id = 1u64;
    let mut next_fn_id = 1u32;
    let base_lh = config.default_line_height_px.max(10.0);
    let content_w = config.content_rect.width.max(60.0);

    for (sec_idx, section) in doc.sections.iter().enumerate() {
        let col_def = ColDef::from(section.column_def);
        let break_kind = if sec_idx == 0 {
            SectionBreakKind::Continuous
        } else {
            SectionBreakKind::NextPage
        };
        let sec_zone =
            ColumnZoneSpec::from_model_col_def(sec_idx as u32, break_kind, &col_def, content_w);

        for (p_idx, para) in section.paragraphs.iter().enumerate() {
            let para_shape = doc
                .doc_info
                .para_shapes
                .get(usize::from(para.para_shape_id));
            let space_before = para_shape.map_or(0.0, |ps| ps.space_before.to_px().max(0.0));
            let space_after = para_shape.map_or(6.0, |ps| ps.space_after.to_px().max(0.0));
            let keep_with_next = para_shape.is_some_and(|ps| ps.keep_with_next);
            let keep_lines = para_shape.is_some_and(|ps| ps.keep_lines_together);
            let page_break = para.page_break || para_shape.is_some_and(|ps| ps.page_break_before);
            let widow_orphan = para_shape.is_none_or(|ps| ps.widow_orphan);
            let is_heading = para_shape.is_some_and(|ps| {
                matches!(ps.heading_kind, HeadingKind::Outline) || ps.heading_level > 0
            });
            let heading_level = para_shape.map_or(1, |ps| ps.heading_level.max(1));

            // Check if this paragraph is a table or equation carrier.
            if let Some(tbl) = para.tables().next() {
                let row_count = tbl.rows.len().max(usize::from(tbl.row_count)).max(1);
                let hdr_h = if tbl.repeat_header && row_count > 1 {
                    base_lh * 1.4
                } else {
                    0.0
                };
                let data_rows = if hdr_h > ENGINE_EPS {
                    row_count.saturating_sub(1)
                } else {
                    row_count
                };
                let mut fb = FlowBlock::table(
                    next_block_id,
                    sec_idx as u32,
                    hdr_h,
                    vec![base_lh * 1.25; data_rows.max(1)],
                    tbl.repeat_header,
                );
                fb.space_before_px = space_before;
                fb.space_after_px = space_after;
                fb.page_break_before = page_break;
                fb.column_break_before = para.column_break;
                if p_idx == 0 {
                    fb.column_zone = Some(sec_zone.clone());
                    fb.section_break = Some(break_kind);
                }
                blocks.push(fb);
                next_block_id += 1;
                continue;
            }

            let text = para.plain_text();
            let est_chars_per_line = (content_w / 10.5).max(12.0);
            let line_count = if !para.line_segs.is_empty() {
                para.line_segs.len()
            } else {
                let char_len = text.chars().count().max(1) as f64;
                (char_len / est_chars_per_line).ceil().max(1.0) as usize
            };
            let line_heights = vec![base_lh; line_count];

            let mut footnotes = Vec::new();
            for run in &para.runs {
                if let Some(InlineControl::Footnote(fn_obj)) = &run.control
                    && !fn_obj.is_endnote
                {
                    let fn_lines = fn_obj.paragraphs.len().max(1) as f64;
                    footnotes.push(FootnoteRefSpec::new(
                        next_fn_id,
                        line_count.saturating_sub(1),
                        fn_lines * (base_lh * 0.85),
                    ));
                    next_fn_id += 1;
                }
            }

            let mut fb = if is_heading {
                FlowBlock::heading(next_block_id, sec_idx as u32, heading_level, line_heights)
            } else {
                FlowBlock::paragraph(next_block_id, sec_idx as u32, line_heights)
            };
            fb.text_preview = text;
            fb.space_before_px = space_before;
            fb.space_after_px = space_after;
            fb.keep_with_next = fb.keep_with_next || keep_with_next;
            fb.keep_lines_together = fb.keep_lines_together || keep_lines;
            fb.widow_lines = if widow_orphan { 2 } else { 0 };
            fb.orphan_lines = if widow_orphan { 2 } else { 0 };
            fb.page_break_before = page_break;
            fb.column_break_before = para.column_break;
            fb.footnotes = footnotes;
            if p_idx == 0 {
                fb.column_zone = Some(sec_zone.clone());
                fb.section_break = Some(break_kind);
            }
            blocks.push(fb);
            next_block_id += 1;
        }
    }

    blocks
}

/// Build [`LineBandSpec`]s from arbitrary per-line heights starting at `start_y_px`.
pub fn build_line_bands_from_heights(
    column_x_px: f64,
    column_width_px: f64,
    start_y_px: f64,
    line_heights_px: &[f64],
    baseline_ratio: f64,
) -> Vec<LineBandSpec> {
    let br = baseline_ratio.clamp(0.45, 0.95);
    let mut y = start_y_px;
    let mut bands = Vec::with_capacity(line_heights_px.len());
    for (idx, &raw_h) in line_heights_px.iter().enumerate() {
        let lh = raw_h.max(1.0);
        let base_off = lh * br;
        let asc = lh * (br * 0.78);
        let desc = (lh - base_off).max(0.0);
        bands.push(LineBandSpec {
            line_index: idx,
            y_top_px: y,
            height_px: lh,
            baseline_offset_px: base_off,
            ascender_px: asc,
            descender_px: desc,
            base_left_x_px: column_x_px,
            base_width_px: column_width_px.max(1.0),
        });
        y += lh;
    }
    bands
}

//! Global Dynamic Programming Pagination Chain Solver.
//!
//! Solves globally optimal page breaks over document block streams (or overlapping lookahead
//! windows for very large documents) while enforcing:
//! - Multi-block `keep_with_next` chains (including Heading → Subheading → Body)
//! - `keep_lines_together` atomic paragraphs (with graceful oversized relaxation)
//! - Configurable `widow_control` and `orphan_control` (`>= 2` lines)
//! - Hard `page_break_before` transitions
//! - Heading-keep-with-table bonding & repeated table header height accounting
//! - Footnote-citation co-location with exact dynamic bottom-area height reservation
//! - Knuth-Plass-style cubic slack badness minimization over lookahead windows
//!
//! 100% pure Rust, zero `unsafe`, 100% `wasm32`-safe.

use serde::{Deserialize, Serialize};

const DP_EPS: f64 = 1e-4;
const INF_COST: f64 = 1.0e18;

/// Structural category of a pagination input block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DpBlockKind {
    /// Splittable body paragraph whose lines are provided in `PaginationBlock::line_heights`.
    Paragraph,
    /// Heading paragraph (`level = 1..=6`), eligible for heading-keep-with-table bonding.
    Heading { level: u8 },
    /// Splittable or atomic table with optional repeating header row height.
    Table {
        header_height_px: f64,
        row_heights_px: Vec<f64>,
        repeat_header: bool,
        splittable: bool,
    },
    /// Indivisible figure/image/shape object.
    Figure,
    /// Indivisible display equation.
    Equation,
    /// Visual section divider or rule.
    SectionDivider,
    /// Pure vertical spacer.
    Spacer,
}

/// Footnote reference anchored to a specific line inside a [`PaginationBlock`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FootnoteRefSpec {
    pub footnote_id: u32,
    /// 0-based line (or table row) index inside the host block carrying the citation marker.
    pub anchor_line_index: usize,
    /// Full laid-out vertical height of this footnote's body in pixels.
    pub body_height_px: f64,
    /// Whether this footnote may split across pages if it alone exceeds available space.
    pub allow_split_across_pages: bool,
    /// Minimum first-page slice height (px) when splitting an oversized footnote.
    pub min_first_slice_px: f64,
}

impl FootnoteRefSpec {
    /// Create a standard non-splitting footnote citation anchored at `anchor_line_index`.
    pub fn new(footnote_id: u32, anchor_line_index: usize, body_height_px: f64) -> Self {
        Self {
            footnote_id,
            anchor_line_index,
            body_height_px: body_height_px.max(0.0),
            allow_split_across_pages: false,
            min_first_slice_px: body_height_px.clamp(0.0, 36.0),
        }
    }

    /// Enable graceful multi-page splitting for very tall footnotes.
    pub fn with_splittable(mut self, min_first_slice_px: f64) -> Self {
        self.allow_split_across_pages = true;
        self.min_first_slice_px = min_first_slice_px.max(12.0);
        self
    }
}

/// High-level document block submitted to [`PaginationDpSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PaginationBlock {
    pub block_id: u64,
    pub section_idx: usize,
    pub kind: DpBlockKind,
    /// Per-line visual heights (px) for `Paragraph` / `Heading`.
    pub line_heights_px: Vec<f64>,
    /// Paragraph/block top margin (px); optionally collapsed at top of a page.
    pub space_before_px: f64,
    /// Paragraph/block bottom margin (px).
    pub space_after_px: f64,
    /// Keep this block glued to the beginning of the immediately following block.
    pub keep_with_next: bool,
    /// Keep all lines of this block together on a single page (relaxes if taller than page).
    pub keep_lines_together: bool,
    /// Minimum lines required at top of next page when splitting (`0` = disabled, typical `2`).
    pub widow_lines: usize,
    /// Minimum lines required at bottom of current page when splitting (`0` = disabled, typical `2`).
    pub orphan_lines: usize,
    /// Hard page break immediately before this block.
    pub page_break_before: bool,
    /// Explicit column break marker (preserved for downstream multi-column layers).
    pub column_break_before: bool,
    /// When `true` and this block is a `Heading` followed by a `Table`, keep heading glued
    /// to the table's header + first data row.
    pub keep_heading_with_table: bool,
    /// Footnotes cited inside this block.
    pub footnotes: Vec<FootnoteRefSpec>,
    /// Explicit height (px) for atomic kinds (`Figure`, `Equation`, `SectionDivider`, `Spacer`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub atomic_height_px: Option<f64>,
    /// Optional break preference bonus subtracted when breaking cleanly *before* this block
    /// (e.g. major headings slightly prefer starting a fresh page over awkward mid-paragraph splits).
    pub preferred_break_before_bonus: f64,
}

impl PaginationBlock {
    /// Construct a body paragraph with uniform or custom line heights.
    pub fn paragraph(block_id: u64, line_heights_px: Vec<f64>) -> Self {
        Self {
            block_id,
            section_idx: 0,
            kind: DpBlockKind::Paragraph,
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
            atomic_height_px: None,
            preferred_break_before_bonus: 0.0,
        }
    }

    /// Construct a heading block (defaults to `keep_with_next`, `keep_lines_together`, and
    /// `keep_heading_with_table`).
    pub fn heading(block_id: u64, level: u8, line_heights_px: Vec<f64>) -> Self {
        Self {
            block_id,
            section_idx: 0,
            kind: DpBlockKind::Heading {
                level: level.clamp(1, 6),
            },
            line_heights_px,
            space_before_px: 12.0,
            space_after_px: 6.0,
            keep_with_next: true,
            keep_lines_together: true,
            widow_lines: 2,
            orphan_lines: 2,
            page_break_before: false,
            column_break_before: false,
            keep_heading_with_table: true,
            footnotes: Vec::new(),
            atomic_height_px: None,
            preferred_break_before_bonus: 25.0,
        }
    }

    /// Construct a splittable table block with header row and data rows.
    pub fn table(
        block_id: u64,
        header_height_px: f64,
        row_heights_px: Vec<f64>,
        repeat_header: bool,
    ) -> Self {
        Self {
            block_id,
            section_idx: 0,
            kind: DpBlockKind::Table {
                header_height_px: header_height_px.max(0.0),
                row_heights_px,
                repeat_header,
                splittable: true,
            },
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
            atomic_height_px: None,
            preferred_break_before_bonus: 0.0,
        }
    }

    /// Construct an indivisible atomic figure block.
    pub fn figure(block_id: u64, height_px: f64) -> Self {
        Self {
            block_id,
            section_idx: 0,
            kind: DpBlockKind::Figure,
            line_heights_px: Vec::new(),
            space_before_px: 6.0,
            space_after_px: 6.0,
            keep_with_next: false,
            keep_lines_together: true,
            widow_lines: 0,
            orphan_lines: 0,
            page_break_before: false,
            column_break_before: false,
            keep_heading_with_table: false,
            footnotes: Vec::new(),
            atomic_height_px: Some(height_px.max(0.0)),
            preferred_break_before_bonus: 0.0,
        }
    }

    /// Attach a footnote reference to this block.
    pub fn with_footnote(mut self, footnote: FootnoteRefSpec) -> Self {
        self.footnotes.push(footnote);
        self
    }

    /// Total uncollapsed height of this block's body (excluding footnotes).
    pub fn total_body_height_px(&self) -> f64 {
        let sb = self.space_before_px.max(0.0);
        let sa = self.space_after_px.max(0.0);
        let core = match &self.kind {
            DpBlockKind::Paragraph | DpBlockKind::Heading { .. } => {
                self.line_heights_px.iter().map(|h| h.max(0.0)).sum()
            }
            DpBlockKind::Table {
                header_height_px,
                row_heights_px,
                ..
            } => header_height_px.max(0.0) + row_heights_px.iter().map(|h| h.max(0.0)).sum::<f64>(),
            DpBlockKind::Figure
            | DpBlockKind::Equation
            | DpBlockKind::SectionDivider
            | DpBlockKind::Spacer => self.atomic_height_px.unwrap_or(0.0).max(0.0),
        };
        sb + core + sa
    }
}

/// Flattened breakable pagination atom generated from [`PaginationBlock`]s.
///
/// Each line of a paragraph or each row of a splittable table becomes one `AtomUnit`, enabling
/// the DP solver to evaluate both inter-block and intra-block breaks uniformly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtomUnit {
    pub atom_idx: usize,
    pub block_idx: usize,
    pub block_id: u64,
    pub section_idx: usize,
    /// 0-based line or table-row index inside `block_idx`.
    pub sub_index: usize,
    /// Total atoms belonging to `block_idx`.
    pub sub_count: usize,
    pub height_px: f64,
    pub space_before_px: f64,
    pub space_after_px: f64,
    pub is_block_start: bool,
    pub is_block_end: bool,
    pub is_table_atom: bool,
    pub is_table_header: bool,
    /// Extra vertical height (px) required if a page starts mid-table at this continuation row.
    pub table_repeat_header_px: f64,
    /// Whether breaking *before* this atom is a hard mandatory page break (`page_break_before`).
    pub hard_page_break_before: bool,
    /// Whether breaking *after* this atom violates a `keep_with_next` bond.
    pub keep_with_next_after: bool,
    /// Whether breaking *after* this atom violates a heading-keep-with-table bond.
    pub heading_table_bond_after: bool,
    /// Whether breaking *after* this atom splits a `keep_lines_together` block.
    pub keep_lines_together_after: bool,
    /// Whether breaking *after* this atom strands a table header without row 1.
    pub table_header_bond_after: bool,
    /// Minimum orphan lines required before a break inside this block.
    pub orphan_lines: usize,
    /// Minimum widow lines required after a break inside this block.
    pub widow_lines: usize,
    /// Bonus subtracted from transition cost when breaking cleanly before this atom.
    pub preferred_break_before_bonus: f64,
    /// Footnote citations anchored on this exact atom.
    pub attached_footnotes: Vec<FootnoteRefSpec>,
}

impl AtomUnit {
    /// Effective vertical height of this atom when placed at the top of a page vs mid-page.
    #[inline]
    pub fn effective_height_px(&self, at_page_top: bool, collapse_space_before: bool) -> f64 {
        let sb = if at_page_top && collapse_space_before {
            0.0
        } else {
            self.space_before_px.max(0.0)
        };
        let repeat_hdr = if at_page_top && self.is_table_atom && !self.is_block_start {
            self.table_repeat_header_px.max(0.0)
        } else {
            0.0
        };
        repeat_hdr + sb + self.height_px.max(0.0) + self.space_after_px.max(0.0)
    }
}

/// Badness and soft-constraint penalty weights guiding the global DP pagination solver.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaginationCostWeights {
    /// Cubic slack penalty multiplier `(slack / page_height)^3 * weight` on non-final pages.
    pub underfill_cubic_weight: f64,
    /// Linear slack penalty multiplier `(slack / page_height) * weight` on non-final pages.
    pub underfill_linear_weight: f64,
    /// Tiny tie-breaking slack weight applied on the final page of the document.
    pub last_page_underfill_weight: f64,
    /// Fixed per-page cost discouraging unnecessary extra pages.
    pub page_count_penalty: f64,
    /// Penalty for splitting a normal paragraph across a page boundary.
    pub paragraph_split_penalty: f64,
    /// Penalty for splitting a table across a page boundary.
    pub table_split_penalty: f64,
    /// Penalty for violating orphan control (`< orphan_lines` at bottom of page).
    pub orphan_violation_penalty: f64,
    /// Penalty for violating widow control (`< widow_lines` at top of next page).
    pub widow_violation_penalty: f64,
    /// Penalty for splitting a `keep_lines_together` block.
    pub keep_lines_violation_penalty: f64,
    /// Penalty for breaking a `keep_with_next` bond.
    pub keep_with_next_violation_penalty: f64,
    /// Penalty for detaching a heading from its immediately following table.
    pub heading_with_table_violation_penalty: f64,
    /// Penalty for stranding a table header row without at least its first data row.
    pub table_header_orphan_penalty: f64,
    /// Penalty for splitting an oversized footnote across pages.
    pub footnote_split_penalty: f64,
    /// Penalty for deferring a footnote away from its citation page (only when unavoidable).
    pub footnote_separation_penalty: f64,
}

impl Default for PaginationCostWeights {
    fn default() -> Self {
        Self {
            underfill_cubic_weight: 600.0,
            underfill_linear_weight: 40.0,
            last_page_underfill_weight: 0.05,
            page_count_penalty: 450.0,
            paragraph_split_penalty: 75.0,
            table_split_penalty: 220.0,
            orphan_violation_penalty: 1.0e6,
            widow_violation_penalty: 1.0e6,
            keep_lines_violation_penalty: 2.0e6,
            keep_with_next_violation_penalty: 3.0e6,
            heading_with_table_violation_penalty: 3.5e6,
            table_header_orphan_penalty: 3.2e6,
            footnote_split_penalty: 4.0e4,
            footnote_separation_penalty: 5.0e6,
        }
    }
}

/// Configuration for [`PaginationDpSolver`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PaginationDpConfig {
    /// Usable vertical body+footnote height per page (px).
    pub page_height_px: f64,
    /// Height of the horizontal footnote separator rule (px).
    pub footnote_separator_height_px: f64,
    /// Vertical gap between body text bottom and footnote separator rule (px).
    pub footnote_top_gap_px: f64,
    /// Maximum fraction of `page_height_px` allowed for footnotes on a single page before
    /// forcing break/split (`0.1..=0.95`).
    pub max_footnote_fraction: f64,
    /// Lookahead window size (in atoms) used when total atoms exceed `max_global_atoms`.
    pub lookahead_window_atoms: usize,
    /// Upper threshold of atom count for running exact full-document global DP.
    pub max_global_atoms: usize,
    /// Whether `space_before_px` collapses to `0.0` at the very top of a page.
    pub collapse_space_before_at_page_top: bool,
    /// Cost/penalty weight vector.
    pub weights: PaginationCostWeights,
}

impl Default for PaginationDpConfig {
    fn default() -> Self {
        Self {
            page_height_px: 960.0,
            footnote_separator_height_px: 12.0,
            footnote_top_gap_px: 8.0,
            max_footnote_fraction: 0.65,
            lookahead_window_atoms: 160,
            max_global_atoms: 2048,
            collapse_space_before_at_page_top: true,
            weights: PaginationCostWeights::default(),
        }
    }
}

/// A footnote slice placed on a specific DP-solved page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlacedFootnoteSlice {
    pub footnote_id: u32,
    pub anchor_block_id: u64,
    pub anchor_line_index: usize,
    pub height_px: f64,
    pub is_continuation: bool,
    pub is_complete: bool,
    /// `true` when placed on the exact same page as its citation marker.
    pub co_located: bool,
}

/// Reason describing why a page ended at its chosen break boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DpBreakReason {
    EndOfDocument,
    ExplicitPageBreak,
    OptimalDpBreak,
    KeepChainPush,
    WidowOrphanAdjustment,
    FootnoteCapacityLimit,
    OversizedRelaxation,
}

/// Category of constraint relaxation incurred only when no strictly feasible break exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DpRelaxationKind {
    OversizedKeepChain,
    KeepLinesTogetherRelaxed,
    WidowGuardRelaxed,
    OrphanGuardRelaxed,
    HeadingTableRelaxed,
    TableHeaderOrphanRelaxed,
    FootnoteSplit,
    FootnoteDeferred,
}

/// Diagnostic record of a soft-constraint relaxation on a DP page.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DpConstraintRelaxation {
    pub block_id: u64,
    pub kind: DpRelaxationKind,
    pub penalty_incurred: f64,
}

/// A single solved page slice produced by [`PaginationDpSolver`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DpPageSlice {
    pub page_index: usize,
    pub atom_start: usize,
    pub atom_end: usize,
    pub body_height_px: f64,
    pub footnote_height_px: f64,
    pub separator_height_px: f64,
    pub repeated_table_header_px: f64,
    pub total_used_height_px: f64,
    pub slack_px: f64,
    pub fill_ratio: f64,
    pub page_badness_cost: f64,
    pub placed_footnotes: Vec<PlacedFootnoteSlice>,
    pub break_reason: DpBreakReason,
    pub constraint_relaxations: Vec<DpConstraintRelaxation>,
}

impl DpPageSlice {
    /// Collect unique `block_id`s appearing on this page in reading order.
    pub fn block_ids(&self, atoms: &[AtomUnit]) -> Vec<u64> {
        let mut ids = Vec::new();
        for atom in &atoms[self.atom_start..self.atom_end.min(atoms.len())] {
            if ids.last().copied() != Some(atom.block_id) {
                ids.push(atom.block_id);
            }
        }
        ids
    }
}

/// Complete solution returned by [`PaginationDpSolver::solve`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PaginationDpSolution {
    pub pages: Vec<DpPageSlice>,
    pub atoms: Vec<AtomUnit>,
    pub total_cost: f64,
    pub total_pages: usize,
    pub co_located_footnotes: usize,
    pub split_footnotes: usize,
    pub deferred_footnotes: usize,
    pub keep_chains_preserved: usize,
    pub widow_orphan_violations: usize,
    pub used_windowed_solver: bool,
}

impl PaginationDpSolution {
    /// Locate the 0-based page index where `block_id` first begins.
    pub fn first_page_of_block(&self, block_id: u64) -> Option<usize> {
        for page in &self.pages {
            if self.atoms[page.atom_start..page.atom_end]
                .iter()
                .any(|a| a.block_id == block_id && a.is_block_start)
            {
                return Some(page.page_index);
            }
        }
        None
    }

    /// Locate the 0-based page index where footnote `footnote_id` was placed.
    pub fn page_of_footnote(&self, footnote_id: u32) -> Option<usize> {
        for page in &self.pages {
            if page
                .placed_footnotes
                .iter()
                .any(|f| f.footnote_id == footnote_id)
            {
                return Some(page.page_index);
            }
        }
        None
    }

    /// Locate the 0-based page index carrying the citation atom for `footnote_id`.
    pub fn page_of_footnote_citation(&self, footnote_id: u32) -> Option<usize> {
        for page in &self.pages {
            if self.atoms[page.atom_start..page.atom_end].iter().any(|a| {
                a.attached_footnotes
                    .iter()
                    .any(|f| f.footnote_id == footnote_id)
            }) {
                return Some(page.page_index);
            }
        }
        None
    }
}

/// Internal evaluation outcome for a candidate page span `[i..j)`.
#[derive(Debug, Clone)]
struct TransitionEval {
    feasible: bool,
    cost: f64,
    body_height_px: f64,
    footnote_height_px: f64,
    separator_height_px: f64,
    repeated_table_header_px: f64,
    total_used_height_px: f64,
    slack_px: f64,
    placed_footnotes: Vec<PlacedFootnoteSlice>,
    break_reason: DpBreakReason,
    relaxations: Vec<DpConstraintRelaxation>,
}

/// Global Dynamic Programming Pagination Solver.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct PaginationDpSolver {
    pub config: PaginationDpConfig,
}

impl PaginationDpSolver {
    /// Construct a new DP pagination solver with default configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct a solver with explicit [`PaginationDpConfig`].
    pub const fn with_config(config: PaginationDpConfig) -> Self {
        Self { config }
    }

    /// Flatten high-level [`PaginationBlock`]s into breakable [`AtomUnit`]s with full
    /// keep-chain, heading-with-table, widow/orphan, and footnote citation metadata.
    pub fn flatten_blocks(&self, blocks: &[PaginationBlock]) -> Vec<AtomUnit> {
        let mut atoms: Vec<AtomUnit> = Vec::new();
        let total_blocks = blocks.len();

        for (b_idx, block) in blocks.iter().enumerate() {
            let next_is_table = b_idx + 1 < total_blocks
                && matches!(blocks[b_idx + 1].kind, DpBlockKind::Table { .. });
            let is_heading = matches!(block.kind, DpBlockKind::Heading { .. });
            let heading_table_bond = is_heading && block.keep_heading_with_table && next_is_table;
            let keep_next_to_following =
                (block.keep_with_next || heading_table_bond) && (b_idx + 1 < total_blocks);

            match &block.kind {
                DpBlockKind::Paragraph | DpBlockKind::Heading { .. } => {
                    let lines: &[f64] = if block.line_heights_px.is_empty() {
                        &[0.0]
                    } else {
                        &block.line_heights_px
                    };
                    let n_lines = lines.len();
                    for (l_idx, &lh) in lines.iter().enumerate() {
                        let is_first = l_idx == 0;
                        let is_last = l_idx + 1 == n_lines;
                        let attached =
                            collect_footnotes_for_line(&block.footnotes, l_idx, is_last, n_lines);
                        atoms.push(AtomUnit {
                            atom_idx: atoms.len(),
                            block_idx: b_idx,
                            block_id: block.block_id,
                            section_idx: block.section_idx,
                            sub_index: l_idx,
                            sub_count: n_lines,
                            height_px: lh.max(0.0),
                            space_before_px: if is_first {
                                block.space_before_px.max(0.0)
                            } else {
                                0.0
                            },
                            space_after_px: if is_last {
                                block.space_after_px.max(0.0)
                            } else {
                                0.0
                            },
                            is_block_start: is_first,
                            is_block_end: is_last,
                            is_table_atom: false,
                            is_table_header: false,
                            table_repeat_header_px: 0.0,
                            hard_page_break_before: is_first && block.page_break_before,
                            keep_with_next_after: is_last && keep_next_to_following,
                            heading_table_bond_after: is_last && heading_table_bond,
                            keep_lines_together_after: !is_last && block.keep_lines_together,
                            table_header_bond_after: false,
                            orphan_lines: block.orphan_lines,
                            widow_lines: block.widow_lines,
                            preferred_break_before_bonus: if is_first {
                                block.preferred_break_before_bonus
                            } else {
                                0.0
                            },
                            attached_footnotes: attached,
                        });
                    }
                }
                DpBlockKind::Table {
                    header_height_px,
                    row_heights_px,
                    repeat_header,
                    splittable,
                } => {
                    let hdr_h = header_height_px.max(0.0);
                    let has_header = hdr_h > DP_EPS;
                    let total_rows = row_heights_px.len();
                    if !*splittable || total_rows == 0 {
                        let full_h = hdr_h + row_heights_px.iter().map(|h| h.max(0.0)).sum::<f64>();
                        atoms.push(AtomUnit {
                            atom_idx: atoms.len(),
                            block_idx: b_idx,
                            block_id: block.block_id,
                            section_idx: block.section_idx,
                            sub_index: 0,
                            sub_count: 1,
                            height_px: full_h,
                            space_before_px: block.space_before_px.max(0.0),
                            space_after_px: block.space_after_px.max(0.0),
                            is_block_start: true,
                            is_block_end: true,
                            is_table_atom: true,
                            is_table_header: has_header,
                            table_repeat_header_px: 0.0,
                            hard_page_break_before: block.page_break_before,
                            keep_with_next_after: keep_next_to_following,
                            heading_table_bond_after: false,
                            keep_lines_together_after: false,
                            table_header_bond_after: false,
                            orphan_lines: 0,
                            widow_lines: 0,
                            preferred_break_before_bonus: block.preferred_break_before_bonus,
                            attached_footnotes: block.footnotes.clone(),
                        });
                    } else {
                        // Emit table header as sub_index 0 (if present), bonded to first data row!
                        let sub_count = total_rows + usize::from(has_header);
                        let repeat_px = if *repeat_header && has_header {
                            hdr_h
                        } else {
                            0.0
                        };
                        let mut sub_idx = 0usize;
                        if has_header {
                            atoms.push(AtomUnit {
                                atom_idx: atoms.len(),
                                block_idx: b_idx,
                                block_id: block.block_id,
                                section_idx: block.section_idx,
                                sub_index: sub_idx,
                                sub_count,
                                height_px: hdr_h,
                                space_before_px: block.space_before_px.max(0.0),
                                space_after_px: 0.0,
                                is_block_start: true,
                                is_block_end: false,
                                is_table_atom: true,
                                is_table_header: true,
                                table_repeat_header_px: 0.0,
                                hard_page_break_before: block.page_break_before,
                                keep_with_next_after: false,
                                heading_table_bond_after: false,
                                keep_lines_together_after: block.keep_lines_together,
                                table_header_bond_after: true,
                                orphan_lines: 0,
                                widow_lines: 0,
                                preferred_break_before_bonus: block.preferred_break_before_bonus,
                                attached_footnotes: Vec::new(),
                            });
                            sub_idx += 1;
                        }
                        for (r_idx, &rh) in row_heights_px.iter().enumerate() {
                            let is_first = !has_header && r_idx == 0;
                            let is_last = r_idx + 1 == total_rows;
                            let attached = collect_footnotes_for_line(
                                &block.footnotes,
                                r_idx,
                                is_last,
                                total_rows,
                            );
                            atoms.push(AtomUnit {
                                atom_idx: atoms.len(),
                                block_idx: b_idx,
                                block_id: block.block_id,
                                section_idx: block.section_idx,
                                sub_index: sub_idx,
                                sub_count,
                                height_px: rh.max(0.0),
                                space_before_px: if is_first {
                                    block.space_before_px.max(0.0)
                                } else {
                                    0.0
                                },
                                space_after_px: if is_last {
                                    block.space_after_px.max(0.0)
                                } else {
                                    0.0
                                },
                                is_block_start: is_first,
                                is_block_end: is_last,
                                is_table_atom: true,
                                is_table_header: false,
                                table_repeat_header_px: repeat_px,
                                hard_page_break_before: is_first && block.page_break_before,
                                keep_with_next_after: is_last && keep_next_to_following,
                                heading_table_bond_after: false,
                                keep_lines_together_after: !is_last && block.keep_lines_together,
                                table_header_bond_after: false,
                                orphan_lines: 0,
                                widow_lines: 0,
                                preferred_break_before_bonus: if is_first {
                                    block.preferred_break_before_bonus
                                } else {
                                    0.0
                                },
                                attached_footnotes: attached,
                            });
                            sub_idx += 1;
                        }
                    }
                }
                DpBlockKind::Figure
                | DpBlockKind::Equation
                | DpBlockKind::SectionDivider
                | DpBlockKind::Spacer => {
                    let h = block.atomic_height_px.unwrap_or(0.0).max(0.0);
                    atoms.push(AtomUnit {
                        atom_idx: atoms.len(),
                        block_idx: b_idx,
                        block_id: block.block_id,
                        section_idx: block.section_idx,
                        sub_index: 0,
                        sub_count: 1,
                        height_px: h,
                        space_before_px: block.space_before_px.max(0.0),
                        space_after_px: block.space_after_px.max(0.0),
                        is_block_start: true,
                        is_block_end: true,
                        is_table_atom: false,
                        is_table_header: false,
                        table_repeat_header_px: 0.0,
                        hard_page_break_before: block.page_break_before,
                        keep_with_next_after: keep_next_to_following,
                        heading_table_bond_after: false,
                        keep_lines_together_after: false,
                        table_header_bond_after: false,
                        orphan_lines: 0,
                        widow_lines: 0,
                        preferred_break_before_bonus: block.preferred_break_before_bonus,
                        attached_footnotes: block.footnotes.clone(),
                    });
                }
            }
        }

        atoms
    }

    /// Solve optimal global pagination over `blocks` using exact DP (or sliding lookahead
    /// windows when atom count exceeds `config.max_global_atoms`).
    pub fn solve(&self, blocks: &[PaginationBlock]) -> PaginationDpSolution {
        let atoms = self.flatten_blocks(blocks);
        if atoms.is_empty() {
            return PaginationDpSolution::default();
        }
        if atoms.len() <= self.config.max_global_atoms {
            self.solve_exact_range(atoms, false)
        } else {
            self.solve_windowed(atoms)
        }
    }

    /// Run exact global DP over `atoms[0..n]`.
    fn solve_exact_range(
        &self,
        atoms: Vec<AtomUnit>,
        used_windowed_solver: bool,
    ) -> PaginationDpSolution {
        let n = atoms.len();
        let mut dp = vec![INF_COST; n + 1];
        let mut parent: Vec<Option<usize>> = vec![None; n + 1];
        let mut best_eval: Vec<Option<TransitionEval>> = vec![None; n + 1];
        dp[0] = 0.0;

        for i in 0..n {
            if dp[i] >= INF_COST * 0.5 {
                continue;
            }
            self.relax_transitions_from(&atoms, i, n, &mut dp, &mut parent, &mut best_eval, true);
        }

        // Reconstruct optimal page chain from `n` back to `0`.
        let mut rev_pages: Vec<(usize, usize, TransitionEval)> = Vec::new();
        let mut cur = n;
        while cur > 0 {
            let prev = parent[cur].unwrap_or(cur.saturating_sub(1));
            let eval = best_eval[cur]
                .clone()
                .unwrap_or_else(|| self.evaluate_page_span(&atoms, prev, cur, cur == n, true));
            rev_pages.push((prev, cur, eval));
            cur = prev;
        }
        rev_pages.reverse();

        self.build_solution(atoms, rev_pages, dp[n], used_windowed_solver)
    }

    /// Sliding-window lookahead DP for massive documents (`atoms.len() > max_global_atoms`).
    ///
    /// Solves exact DP over each window `[cursor..window_end]` (size `lookahead_window_atoms`),
    /// commits the optimal leading page(s), and advances until the end of the document.
    fn solve_windowed(&self, atoms: Vec<AtomUnit>) -> PaginationDpSolution {
        let n = atoms.len();
        let win_size = self.config.lookahead_window_atoms.max(32);
        let mut committed: Vec<(usize, usize, TransitionEval)> = Vec::new();
        let mut total_cost = 0.0f64;
        let mut cursor = 0usize;

        while cursor < n {
            let win_end = (cursor + win_size).min(n);
            let is_doc_end_window = win_end == n;
            let len = win_end - cursor;

            let mut dp = vec![INF_COST; len + 1];
            let mut parent: Vec<Option<usize>> = vec![None; len + 1];
            let mut best_eval: Vec<Option<TransitionEval>> = vec![None; len + 1];
            dp[0] = 0.0;

            for local_i in 0..len {
                if dp[local_i] >= INF_COST * 0.5 {
                    continue;
                }
                let global_i = cursor + local_i;
                self.relax_transitions_windowed(
                    &atoms,
                    cursor,
                    global_i,
                    win_end,
                    is_doc_end_window,
                    &mut dp,
                    &mut parent,
                    &mut best_eval,
                );
            }

            // Reconstruct window chain.
            let mut win_pages: Vec<(usize, usize, TransitionEval)> = Vec::new();
            let mut cur = len;
            while cur > 0 {
                let prev = parent[cur].unwrap_or(cur.saturating_sub(1));
                let eval = best_eval[cur].clone().unwrap_or_else(|| {
                    self.evaluate_page_span(
                        &atoms,
                        cursor + prev,
                        cursor + cur,
                        is_doc_end_window && (cursor + cur == n),
                        true,
                    )
                });
                win_pages.push((cursor + prev, cursor + cur, eval));
                cur = prev;
            }
            win_pages.reverse();

            if is_doc_end_window || win_pages.len() <= 1 {
                for page in win_pages {
                    total_cost += page.2.cost;
                    cursor = page.1;
                    committed.push(page);
                }
            } else {
                // Commit the leading half of pages in the window so boundary decisions benefit
                // from full downstream lookahead!
                let commit_count = (win_pages.len() / 2).max(1);
                for page in win_pages.into_iter().take(commit_count) {
                    total_cost += page.2.cost;
                    cursor = page.1;
                    committed.push(page);
                }
            }
        }

        self.build_solution(atoms, committed, total_cost, true)
    }

    /// Explore all feasible page-end indices `j` reachable from start atom `i` in global DP.
    #[allow(clippy::too_many_arguments)]
    fn relax_transitions_from(
        &self,
        atoms: &[AtomUnit],
        i: usize,
        limit_end: usize,
        dp: &mut [f64],
        parent: &mut [Option<usize>],
        best_eval: &mut [Option<TransitionEval>],
        treat_limit_as_doc_end: bool,
    ) {
        let page_h = self.config.page_height_px.max(1.0);
        let collapse_sb = self.config.collapse_space_before_at_page_top;

        // Incremental scan forward from `i` until adding another atom exceeds `page_h`
        // (or hits a hard `page_break_before`).
        let mut body_acc = 0.0f64;
        let mut fn_acc = 0.0f64;
        let mut any_footnote = false;
        let mut any_feasible_recorded = false;

        for j in (i + 1)..=limit_end {
            let atom = &atoms[j - 1];
            // A hard `page_break_before` on an interior atom `j - 1 > i` terminates page `i`!
            if j > i + 1 && atom.hard_page_break_before {
                break;
            }

            let ah = atom.effective_height_px(j == i + 1, collapse_sb);
            body_acc += ah;
            for f in &atom.attached_footnotes {
                any_footnote = true;
                fn_acc += f.body_height_px.max(0.0);
            }
            let sep_h = if any_footnote {
                self.config.footnote_separator_height_px.max(0.0)
                    + self.config.footnote_top_gap_px.max(0.0)
            } else {
                0.0
            };

            let fits_strictly = body_acc + sep_h + fn_acc <= page_h + DP_EPS;
            if !fits_strictly {
                if j == i + 1 {
                    // Single oversized atom or single line + oversized footnote: relax gracefully!
                    let eval = self.evaluate_page_span(
                        atoms,
                        i,
                        j,
                        treat_limit_as_doc_end && j == limit_end,
                        true,
                    );
                    let cand_cost = dp[i] + eval.cost;
                    if cand_cost < dp[j] {
                        dp[j] = cand_cost;
                        parent[j] = Some(i);
                        best_eval[j] = Some(eval);
                    }
                    any_feasible_recorded = true;
                }
                break;
            }

            let is_last = treat_limit_as_doc_end && j == limit_end;
            let eval = self.evaluate_page_span(atoms, i, j, is_last, false);
            if eval.feasible {
                let cand_cost = dp[i] + eval.cost;
                if cand_cost < dp[j] {
                    dp[j] = cand_cost;
                    parent[j] = Some(i);
                    best_eval[j] = Some(eval);
                }
                any_feasible_recorded = true;
            }
        }

        // Safety fallback: guarantee forward progress from every reachable state `i`.
        if !any_feasible_recorded && i < limit_end {
            let j = i + 1;
            let eval = self.evaluate_page_span(
                atoms,
                i,
                j,
                treat_limit_as_doc_end && j == limit_end,
                true,
            );
            let cand_cost = dp[i] + eval.cost;
            if cand_cost < dp[j] {
                dp[j] = cand_cost;
                parent[j] = Some(i);
                best_eval[j] = Some(eval);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn relax_transitions_windowed(
        &self,
        atoms: &[AtomUnit],
        window_origin: usize,
        global_i: usize,
        window_end: usize,
        is_doc_end_window: bool,
        dp: &mut [f64],
        parent: &mut [Option<usize>],
        best_eval: &mut [Option<TransitionEval>],
    ) {
        let local_i = global_i - window_origin;
        let page_h = self.config.page_height_px.max(1.0);
        let collapse_sb = self.config.collapse_space_before_at_page_top;

        let mut body_acc = 0.0f64;
        let mut fn_acc = 0.0f64;
        let mut any_footnote = false;
        let mut any_recorded = false;

        for global_j in (global_i + 1)..=window_end {
            let atom = &atoms[global_j - 1];
            if global_j > global_i + 1 && atom.hard_page_break_before {
                break;
            }
            let ah = atom.effective_height_px(global_j == global_i + 1, collapse_sb);
            body_acc += ah;
            for f in &atom.attached_footnotes {
                any_footnote = true;
                fn_acc += f.body_height_px.max(0.0);
            }
            let sep_h = if any_footnote {
                self.config.footnote_separator_height_px.max(0.0)
                    + self.config.footnote_top_gap_px.max(0.0)
            } else {
                0.0
            };

            let fits_strictly = body_acc + sep_h + fn_acc <= page_h + DP_EPS;
            let local_j = global_j - window_origin;
            let is_last = is_doc_end_window && global_j == window_end;

            if !fits_strictly {
                if global_j == global_i + 1 {
                    let eval = self.evaluate_page_span(atoms, global_i, global_j, is_last, true);
                    let cand_cost = dp[local_i] + eval.cost;
                    if cand_cost < dp[local_j] {
                        dp[local_j] = cand_cost;
                        parent[local_j] = Some(local_i);
                        best_eval[local_j] = Some(eval);
                    }
                    any_recorded = true;
                }
                break;
            }

            let eval = self.evaluate_page_span(atoms, global_i, global_j, is_last, false);
            if eval.feasible {
                let cand_cost = dp[local_i] + eval.cost;
                if cand_cost < dp[local_j] {
                    dp[local_j] = cand_cost;
                    parent[local_j] = Some(local_i);
                    best_eval[local_j] = Some(eval);
                }
                any_recorded = true;
            }
        }

        if !any_recorded && global_i < window_end {
            let global_j = global_i + 1;
            let local_j = global_j - window_origin;
            let is_last = is_doc_end_window && global_j == window_end;
            let eval = self.evaluate_page_span(atoms, global_i, global_j, is_last, true);
            let cand_cost = dp[local_i] + eval.cost;
            if cand_cost < dp[local_j] {
                dp[local_j] = cand_cost;
                parent[local_j] = Some(local_i);
                best_eval[local_j] = Some(eval);
            }
        }
    }

    /// Evaluate exact geometry, footnote reservation, soft-constraint violations, and badness
    /// cost of placing `atoms[i..j)` on a single page.
    fn evaluate_page_span(
        &self,
        atoms: &[AtomUnit],
        i: usize,
        j: usize,
        is_last_page: bool,
        allow_oversized_relax: bool,
    ) -> TransitionEval {
        let w = &self.config.weights;
        let page_h = self.config.page_height_px.max(1.0);
        let collapse_sb = self.config.collapse_space_before_at_page_top;

        let mut body_h = 0.0f64;
        let mut repeated_hdr_h = 0.0f64;
        let mut raw_fn_h = 0.0f64;
        let mut placed_footnotes: Vec<PlacedFootnoteSlice> = Vec::new();
        let mut relaxations: Vec<DpConstraintRelaxation> = Vec::new();

        for (offset, atom) in atoms[i..j].iter().enumerate() {
            let at_top = offset == 0;
            if at_top && atom.is_table_atom && !atom.is_block_start {
                repeated_hdr_h = atom.table_repeat_header_px.max(0.0);
            }
            body_h += atom.effective_height_px(at_top, collapse_sb);
            for f in &atom.attached_footnotes {
                raw_fn_h += f.body_height_px.max(0.0);
                placed_footnotes.push(PlacedFootnoteSlice {
                    footnote_id: f.footnote_id,
                    anchor_block_id: atom.block_id,
                    anchor_line_index: f.anchor_line_index,
                    height_px: f.body_height_px.max(0.0),
                    is_continuation: false,
                    is_complete: true,
                    co_located: true,
                });
            }
        }

        let sep_h = if !placed_footnotes.is_empty() {
            self.config.footnote_separator_height_px.max(0.0)
                + self.config.footnote_top_gap_px.max(0.0)
        } else {
            0.0
        };

        let mut effective_fn_h = raw_fn_h;
        let mut penalty = w.page_count_penalty;
        let mut break_reason = if is_last_page {
            DpBreakReason::EndOfDocument
        } else if j < atoms.len() && atoms[j].hard_page_break_before {
            DpBreakReason::ExplicitPageBreak
        } else {
            DpBreakReason::OptimalDpBreak
        };

        // Check vertical capacity & footnote fraction constraint.
        let max_fn_cap = page_h * self.config.max_footnote_fraction.clamp(0.15, 0.95);
        let total_needed = body_h + sep_h + effective_fn_h;

        if total_needed > page_h + DP_EPS || (effective_fn_h > max_fn_cap + DP_EPS && j > i + 1) {
            if !allow_oversized_relax {
                return TransitionEval {
                    feasible: false,
                    cost: INF_COST,
                    body_height_px: body_h,
                    footnote_height_px: effective_fn_h,
                    separator_height_px: sep_h,
                    repeated_table_header_px: repeated_hdr_h,
                    total_used_height_px: total_needed,
                    slack_px: 0.0,
                    placed_footnotes,
                    break_reason: DpBreakReason::FootnoteCapacityLimit,
                    relaxations,
                };
            }

            // Single-atom oversized relaxation (guaranteed forward progress on extreme inputs).
            break_reason = DpBreakReason::OversizedRelaxation;
            if !placed_footnotes.is_empty() && body_h + sep_h < page_h {
                let fn_room = (page_h - body_h - sep_h).max(0.0);
                let mut acc_fn = 0.0f64;
                for pf in &mut placed_footnotes {
                    if acc_fn + pf.height_px <= fn_room + DP_EPS {
                        acc_fn += pf.height_px;
                    } else if fn_room > acc_fn + 12.0 {
                        let slice_h = (fn_room - acc_fn).max(0.0);
                        pf.height_px = slice_h;
                        pf.is_complete = false;
                        acc_fn += slice_h;
                        penalty += w.footnote_split_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: pf.anchor_block_id,
                            kind: DpRelaxationKind::FootnoteSplit,
                            penalty_incurred: w.footnote_split_penalty,
                        });
                    } else {
                        pf.height_px = 0.0;
                        pf.co_located = false;
                        pf.is_complete = false;
                        penalty += w.footnote_separation_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: pf.anchor_block_id,
                            kind: DpRelaxationKind::FootnoteDeferred,
                            penalty_incurred: w.footnote_separation_penalty,
                        });
                    }
                }
                effective_fn_h = acc_fn;
            } else if !placed_footnotes.is_empty() {
                for pf in &mut placed_footnotes {
                    pf.height_px = 0.0;
                    pf.co_located = false;
                    pf.is_complete = false;
                    penalty += w.footnote_separation_penalty;
                    relaxations.push(DpConstraintRelaxation {
                        block_id: pf.anchor_block_id,
                        kind: DpRelaxationKind::FootnoteDeferred,
                        penalty_incurred: w.footnote_separation_penalty,
                    });
                }
                effective_fn_h = 0.0;
            }
        }

        let total_used = body_h + sep_h + effective_fn_h;
        let slack_px = (page_h - total_used).max(0.0);
        let slack_ratio = (slack_px / page_h).clamp(0.0, 1.0);

        // 1. Underfill badness (cubic + linear on non-final pages; negligible on final page).
        if is_last_page {
            penalty += slack_ratio * w.last_page_underfill_weight;
        } else if break_reason != DpBreakReason::ExplicitPageBreak {
            let cubic = slack_ratio * slack_ratio * slack_ratio;
            penalty += cubic * w.underfill_cubic_weight + slack_ratio * w.underfill_linear_weight;
        }

        // 2. Break-point typography constraints at the exit boundary `j` (when not end of doc).
        if !is_last_page && j < atoms.len() {
            let last_on_page = &atoms[j - 1];
            let first_on_next = &atoms[j];

            // Preferred break bonus (e.g., breaking cleanly before a major heading).
            if first_on_next.is_block_start && first_on_next.preferred_break_before_bonus > 0.0 {
                penalty = (penalty - first_on_next.preferred_break_before_bonus).max(0.0);
            }

            // Explicit page break clears keep penalties cleanly.
            if !first_on_next.hard_page_break_before {
                let same_block = last_on_page.block_idx == first_on_next.block_idx;

                if same_block {
                    // Splitting inside a block.
                    if last_on_page.is_table_atom {
                        penalty += w.table_split_penalty;
                    } else {
                        penalty += w.paragraph_split_penalty;
                    }

                    // Table header stranded without its first data row.
                    if last_on_page.table_header_bond_after {
                        penalty += w.table_header_orphan_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: last_on_page.block_id,
                            kind: DpRelaxationKind::TableHeaderOrphanRelaxed,
                            penalty_incurred: w.table_header_orphan_penalty,
                        });
                    }

                    // `keep_lines_together` violation.
                    if last_on_page.keep_lines_together_after {
                        penalty += w.keep_lines_violation_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: last_on_page.block_id,
                            kind: DpRelaxationKind::KeepLinesTogetherRelaxed,
                            penalty_incurred: w.keep_lines_violation_penalty,
                        });
                    }

                    // Orphan control: count lines of this block placed on THIS page `[i..j)`.
                    let lines_on_this_page =
                        count_trailing_block_atoms(atoms, i, j, last_on_page.block_idx);
                    if last_on_page.orphan_lines > 0
                        && lines_on_this_page < last_on_page.orphan_lines
                    {
                        penalty += w.orphan_violation_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: last_on_page.block_id,
                            kind: DpRelaxationKind::OrphanGuardRelaxed,
                            penalty_incurred: w.orphan_violation_penalty,
                        });
                    }

                    // Widow control: count lines of this block remaining AFTER `j`.
                    let lines_remaining_after = last_on_page
                        .sub_count
                        .saturating_sub(last_on_page.sub_index + 1);
                    if last_on_page.widow_lines > 0
                        && lines_remaining_after < last_on_page.widow_lines
                    {
                        penalty += w.widow_violation_penalty;
                        relaxations.push(DpConstraintRelaxation {
                            block_id: last_on_page.block_id,
                            kind: DpRelaxationKind::WidowGuardRelaxed,
                            penalty_incurred: w.widow_violation_penalty,
                        });
                    }
                } else if last_on_page.heading_table_bond_after {
                    // Breaking between a heading and its bonded following table.
                    penalty += w.heading_with_table_violation_penalty;
                    relaxations.push(DpConstraintRelaxation {
                        block_id: last_on_page.block_id,
                        kind: DpRelaxationKind::HeadingTableRelaxed,
                        penalty_incurred: w.heading_with_table_violation_penalty,
                    });
                } else if last_on_page.keep_with_next_after {
                    // Breaking a `keep_with_next` bond between distinct blocks.
                    penalty += w.keep_with_next_violation_penalty;
                    relaxations.push(DpConstraintRelaxation {
                        block_id: last_on_page.block_id,
                        kind: DpRelaxationKind::OversizedKeepChain,
                        penalty_incurred: w.keep_with_next_violation_penalty,
                    });
                }
            }
        }

        // Annotate diagnostic reason when a clean break avoided a constraint on the next atom.
        if break_reason == DpBreakReason::OptimalDpBreak
            && !is_last_page
            && j < atoms.len()
            && slack_px > page_h * 0.08
        {
            let next_atom = &atoms[j];
            if next_atom.keep_with_next_after || next_atom.heading_table_bond_after {
                break_reason = DpBreakReason::KeepChainPush;
            } else if !next_atom.attached_footnotes.is_empty() {
                break_reason = DpBreakReason::FootnoteCapacityLimit;
            } else if next_atom.orphan_lines >= 2 || next_atom.widow_lines >= 2 {
                break_reason = DpBreakReason::WidowOrphanAdjustment;
            }
        }

        TransitionEval {
            feasible: true,
            cost: penalty,
            body_height_px: body_h,
            footnote_height_px: effective_fn_h,
            separator_height_px: sep_h,
            repeated_table_header_px: repeated_hdr_h,
            total_used_height_px: total_used,
            slack_px,
            placed_footnotes,
            break_reason,
            relaxations,
        }
    }

    /// Assemble the final [`PaginationDpSolution`] with full aggregate metrics.
    fn build_solution(
        &self,
        atoms: Vec<AtomUnit>,
        raw_pages: Vec<(usize, usize, TransitionEval)>,
        total_cost: f64,
        used_windowed_solver: bool,
    ) -> PaginationDpSolution {
        let page_h = self.config.page_height_px.max(1.0);
        let mut pages = Vec::with_capacity(raw_pages.len());
        let mut co_located = 0usize;
        let mut split_fn = 0usize;
        let mut deferred_fn = 0usize;
        let mut widow_orphan_violations = 0usize;

        for (page_idx, (a_start, a_end, eval)) in raw_pages.into_iter().enumerate() {
            for pf in &eval.placed_footnotes {
                if pf.co_located && pf.is_complete {
                    co_located += 1;
                } else if pf.co_located && !pf.is_complete {
                    split_fn += 1;
                } else {
                    deferred_fn += 1;
                }
            }
            for r in &eval.relaxations {
                if matches!(
                    r.kind,
                    DpRelaxationKind::WidowGuardRelaxed | DpRelaxationKind::OrphanGuardRelaxed
                ) {
                    widow_orphan_violations += 1;
                }
            }
            let fill_ratio = (eval.total_used_height_px / page_h).clamp(0.0, 2.0);
            pages.push(DpPageSlice {
                page_index: page_idx,
                atom_start: a_start,
                atom_end: a_end,
                body_height_px: eval.body_height_px,
                footnote_height_px: eval.footnote_height_px,
                separator_height_px: eval.separator_height_px,
                repeated_table_header_px: eval.repeated_table_header_px,
                total_used_height_px: eval.total_used_height_px,
                slack_px: eval.slack_px,
                fill_ratio,
                page_badness_cost: eval.cost,
                placed_footnotes: eval.placed_footnotes,
                break_reason: eval.break_reason,
                constraint_relaxations: eval.relaxations,
            });
        }

        // Count `keep_with_next` / `heading_table_bond` edges that remained intact on the same page.
        let mut keep_chains_preserved = 0usize;
        for page in &pages {
            let end = page.atom_end.saturating_sub(1);
            if page.atom_start < end {
                for atom in &atoms[page.atom_start..end] {
                    if atom.keep_with_next_after || atom.heading_table_bond_after {
                        keep_chains_preserved += 1;
                    }
                }
            }
        }

        let total_pages = pages.len();
        PaginationDpSolution {
            pages,
            atoms,
            total_cost,
            total_pages,
            co_located_footnotes: co_located,
            split_footnotes: split_fn,
            deferred_footnotes: deferred_fn,
            keep_chains_preserved,
            widow_orphan_violations,
            used_windowed_solver,
        }
    }
}

/// Collect footnote references anchored at `line_idx` (mapping any out-of-range anchor index
/// safely onto the last line of the block so no footnote is ever silently dropped).
fn collect_footnotes_for_line(
    footnotes: &[FootnoteRefSpec],
    line_idx: usize,
    is_last_line: bool,
    total_lines: usize,
) -> Vec<FootnoteRefSpec> {
    if footnotes.is_empty() {
        return Vec::new();
    }
    footnotes
        .iter()
        .filter(|f| {
            f.anchor_line_index == line_idx || (is_last_line && f.anchor_line_index >= total_lines)
        })
        .cloned()
        .collect()
}

/// Count how many contiguous atoms belonging to `block_idx` sit at the tail of `atoms[page_start..page_end)`.
fn count_trailing_block_atoms(
    atoms: &[AtomUnit],
    page_start: usize,
    page_end: usize,
    block_idx: usize,
) -> usize {
    let mut count = 0usize;
    for atom in atoms[page_start..page_end].iter().rev() {
        if atom.block_idx == block_idx {
            count += 1;
        } else {
            break;
        }
    }
    count
}

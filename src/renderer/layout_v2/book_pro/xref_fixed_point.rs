//! Deferred Forward-Reference & Page-Count Fixed-Point Convergence Solver.
//!
//! Capabilities:
//! - Resolves `PAGE`, `NUMPAGES`, `SECTIONPAGES`, `PAGEREF`, `REF` (section/table/figure/equation
//!   label, number, title, full caption, and relative above/below direction), `TOC`/`LOF`/`LOT`/`LOE`
//!   page-count shifts, and back-of-book `INDEX` page-count updates.
//! - Maintains a deterministic [`DependencyGraph`] of chapter-to-anchor and global-counter reads
//!   so unchanged chapters skip re-typesetting (`SkippedClean` / `ShiftOffsetOnly` vs `Retypeset`)
//!   both across convergence passes and during incremental chapter edits.
//! - Iterative fixed-point convergence loop with exact state-snapshot comparison and an
//!   **oscillation detector** that catches arbitrary period-`p` cycles (`p >= 2`, such as
//!   digit-width `9 ↔ 10` wrap ping-pong or TOC `1 ↔ 2` page flip-flops) and resolves them
//!   deterministically to the safe upper-bound page layout.
//! - Seamless bridge to [`crate::renderer::layout_v2::cross_ref::CrossRefTable`] and
//!   [`crate::renderer::layout_v2::cross_ref::ConvergenceReport`].
//!
//! 100% pure Rust (Edition 2024), zero `unsafe`, zero `std::time`, `wasm32`-safe.

use crate::model::NumberFormat;
use crate::paint::fnv1a_64;
use crate::renderer::layout_v2::book_pro::toc_lists::BookListKind;
use crate::renderer::layout_v2::cross_ref::{BookmarkLocation, ConvergenceReport, CrossRefTable};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Default hard upper bound on book-level fixed-point convergence iterations.
pub const DEFAULT_MAX_FIXED_POINT_ITERATIONS: usize = 8;

/// Kind of anchored target inside a composed book.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
pub enum AnchorKind {
    #[default]
    Heading,
    Figure,
    Table,
    Equation,
    Listing,
    Bookmark,
    ChapterStart,
    Custom(String),
}

impl AnchorKind {
    /// Localized default label prefix for `REF` formatting.
    pub fn default_label(&self, korean: bool) -> &str {
        match self {
            Self::Heading => {
                if korean {
                    "절"
                } else {
                    "Section"
                }
            }
            Self::Figure => {
                if korean {
                    "그림"
                } else {
                    "Figure"
                }
            }
            Self::Table => {
                if korean {
                    "표"
                } else {
                    "Table"
                }
            }
            Self::Equation => {
                if korean {
                    "식"
                } else {
                    "Equation"
                }
            }
            Self::Listing => {
                if korean {
                    "코드"
                } else {
                    "Listing"
                }
            }
            Self::Bookmark => {
                if korean {
                    "책갈피"
                } else {
                    "Bookmark"
                }
            }
            Self::ChapterStart => {
                if korean {
                    "장"
                } else {
                    "Chapter"
                }
            }
            Self::Custom(s) => s.as_str(),
        }
    }
}

/// Display formatting mode for a `REF` field targeting a section, table, figure, or equation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RefDisplayMode {
    /// Label + number (e.g., `"표 2-1"`, `"Figure 3.2"`, `"Section 4.1"`).
    #[default]
    LabelAndNumber,
    /// Number only (e.g., `"2-1"`, `"3.2"`).
    NumberOnly,
    /// Title / caption text only.
    TitleOnly,
    /// Full caption (`"표 2-1: 성능 비교"`).
    FullCaption,
    /// Relative directional text (`"위"` / `"아래"` or `"above"` / `"below"`).
    AboveBelow,
}

/// Dynamic pagination / cross-reference field evaluated during fixed-point convergence.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BookFieldKind {
    /// Current display page number (`PAGE`).
    Page {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format_override: Option<NumberFormat>,
    },
    /// Total book page count (`NUMPAGES`).
    NumPages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format_override: Option<NumberFormat>,
    },
    /// Total page count of the current chapter/section (`SECTIONPAGES`).
    SectionPages {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format_override: Option<NumberFormat>,
    },
    /// Display page number of a target anchor (`PAGEREF`).
    PageRef {
        target_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format_override: Option<NumberFormat>,
    },
    /// Label/number/title reference to a section, table, figure, or equation (`REF`).
    Ref {
        target_id: String,
        mode: RefDisplayMode,
    },
    /// Generated TOC / LOF / LOT / LOE block whose page count may grow and shift chapters.
    TocBlock { list_kind: BookListKind },
    /// Back-of-book index block whose page count participates in `NUMPAGES`.
    IndexBlock,
    /// Current chapter number label.
    ChapterNumber,
    /// Current chapter title.
    ChapterTitle,
}

/// A single dynamic field occurrence inside a chapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChapterFieldUsage {
    /// Unique identifier of this field instance inside the chapter (e.g., `"f-ch1-0"`).
    pub field_id: String,
    /// Owning chapter ID.
    pub chapter_id: String,
    /// 0-based page offset within the chapter where the field sits.
    pub local_page_offset: usize,
    /// Field specification.
    pub kind: BookFieldKind,
}

/// Resolved location & metadata of a named anchor inside the book.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorRecord {
    pub anchor_id: String,
    pub kind: AnchorKind,
    pub chapter_id: String,
    /// 0-based page offset within `chapter_id`.
    pub local_page_offset: usize,
    /// 0-based physical page index across the full book.
    pub global_page_index: usize,
    /// 1-based logical display page number.
    pub display_page_number: u32,
    /// Pre-formatted display page string (e.g. `"14"`, `"2-14"`, `"iv"`).
    pub display_page_text: String,
    /// Label word (e.g., `"그림"`, `"Table"`, `"Section"`).
    pub label: String,
    /// Hierarchical or chapter-prefixed number (e.g., `"2.1"`, `"3-4"`).
    pub number_text: String,
    /// Descriptive title or caption text.
    pub title: String,
    /// Vertical offset on the target page (px).
    pub y_px: f64,
}

/// Deterministic symbol table of all anchored destinations in the book.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct AnchorTable {
    pub total_pages: u32,
    pub chapter_page_counts: BTreeMap<String, u32>,
    pub chapter_start_pages: BTreeMap<String, u32>,
    pub list_page_counts: BTreeMap<BookListKind, u32>,
    pub index_page_count: u32,
    pub anchors: BTreeMap<String, AnchorRecord>,
}

impl AnchorTable {
    /// Create a fresh anchor table seeded with an initial total-page estimate.
    pub fn new(estimated_total_pages: u32) -> Self {
        Self {
            total_pages: estimated_total_pages.max(1),
            ..Self::default()
        }
    }

    /// Number of registered anchors.
    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    /// Returns `true` when no anchors have been recorded.
    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// Insert or update an anchor record.
    pub fn upsert(&mut self, record: AnchorRecord) {
        self.anchors.insert(record.anchor_id.clone(), record);
    }

    /// Look up an anchor by ID (with deterministic case-insensitive fallback).
    pub fn get(&self, target_id: &str) -> Option<&AnchorRecord> {
        let trimmed = target_id.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.anchors.get(trimmed).or_else(|| {
            self.anchors
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(trimmed))
                .map(|(_, v)| v)
        })
    }

    /// Resolve a [`BookFieldKind`] into its display string given the caller's chapter & page context.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_field(
        &self,
        usage: &ChapterFieldUsage,
        current_display_page: u32,
        current_global_page: usize,
        default_number_format: NumberFormat,
        korean_locale: bool,
        chapter_number_label: &str,
        chapter_title: &str,
    ) -> (String, bool) {
        match &usage.kind {
            BookFieldKind::Page { format_override } => {
                let fmt = format_override.unwrap_or(default_number_format);
                (fmt.format_number(current_display_page.max(1), None), true)
            }
            BookFieldKind::NumPages { format_override } => {
                let fmt = format_override.unwrap_or(default_number_format);
                (fmt.format_number(self.total_pages.max(1), None), true)
            }
            BookFieldKind::SectionPages { format_override } => {
                let fmt = format_override.unwrap_or(default_number_format);
                let count = self
                    .chapter_page_counts
                    .get(&usage.chapter_id)
                    .copied()
                    .unwrap_or(1)
                    .max(1);
                (fmt.format_number(count, None), true)
            }
            BookFieldKind::PageRef {
                target_id,
                format_override,
            } => match self.get(target_id) {
                Some(anchor) => {
                    let s = if let Some(fmt) = format_override {
                        fmt.format_number(anchor.display_page_number.max(1), None)
                    } else if !anchor.display_page_text.is_empty() {
                        anchor.display_page_text.clone()
                    } else {
                        default_number_format.format_number(anchor.display_page_number.max(1), None)
                    };
                    (s, true)
                }
                None => ("??".to_string(), false),
            },
            BookFieldKind::Ref { target_id, mode } => match self.get(target_id) {
                Some(anchor) => {
                    let s = format_ref_display(anchor, *mode, current_global_page, korean_locale);
                    (s, true)
                }
                None => ("??".to_string(), false),
            },
            BookFieldKind::TocBlock { list_kind } => {
                let pages = self.list_page_counts.get(list_kind).copied().unwrap_or(0);
                (format!("{}:{}p", list_kind.key(), pages), true)
            }
            BookFieldKind::IndexBlock => (format!("index:{}p", self.index_page_count), true),
            BookFieldKind::ChapterNumber => (chapter_number_label.to_string(), true),
            BookFieldKind::ChapterTitle => (chapter_title.to_string(), true),
        }
    }

    /// Export all anchors to the legacy [`CrossRefTable`] used by `layout_v2::flow`.
    pub fn to_legacy_cross_ref_table(
        &self,
        resolved_fields: &BTreeMap<String, String>,
    ) -> CrossRefTable {
        let mut table = CrossRefTable::new(self.total_pages);
        for (idx, anchor) in self.anchors.values().enumerate() {
            table.record_bookmark(BookmarkLocation {
                name: anchor.anchor_id.clone(),
                page_index: anchor.global_page_index,
                page_number: anchor.display_page_number,
                section_index: 0,
                para_index: idx,
                x_px: 0.0,
                y_px: anchor.y_px,
            });
        }
        for (seq, val) in resolved_fields.values().enumerate() {
            table.resolved_fields.insert((0, 0, seq), val.clone());
        }
        table
    }
}

fn format_ref_display(
    anchor: &AnchorRecord,
    mode: RefDisplayMode,
    caller_global_page: usize,
    korean_locale: bool,
) -> String {
    let label = if anchor.label.trim().is_empty() {
        anchor.kind.default_label(korean_locale)
    } else {
        anchor.label.as_str()
    };
    match mode {
        RefDisplayMode::LabelAndNumber => {
            if anchor.number_text.trim().is_empty() {
                label.to_string()
            } else {
                format!("{} {}", label, anchor.number_text.trim())
            }
        }
        RefDisplayMode::NumberOnly => anchor.number_text.trim().to_string(),
        RefDisplayMode::TitleOnly => anchor.title.trim().to_string(),
        RefDisplayMode::FullCaption => {
            let head = if anchor.number_text.trim().is_empty() {
                label.to_string()
            } else {
                format!("{} {}", label, anchor.number_text.trim())
            };
            if anchor.title.trim().is_empty() {
                head
            } else {
                format!("{}: {}", head, anchor.title.trim())
            }
        }
        RefDisplayMode::AboveBelow => {
            if anchor.global_page_index <= caller_global_page {
                if korean_locale {
                    "위".to_string()
                } else {
                    "above".to_string()
                }
            } else if korean_locale {
                "아래".to_string()
            } else {
                "below".to_string()
            }
        }
    }
}

/// Dependency metadata for one chapter in the book.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ChapterDependencyNode {
    pub chapter_id: String,
    /// Anchors defined inside this chapter.
    pub defines_anchors: BTreeSet<String>,
    /// Anchors read by `PAGEREF` / `REF` fields inside this chapter.
    pub reads_anchors: BTreeSet<String>,
    /// True if this chapter uses `NUMPAGES`.
    pub reads_num_pages: bool,
    /// True if this chapter uses `SECTIONPAGES`.
    pub reads_section_pages: bool,
    /// True if this chapter embeds a TOC/LOF/LOT/LOE block.
    pub reads_lists: BTreeSet<BookListKind>,
    /// True if this chapter embeds the back-of-book index.
    pub reads_index: bool,
    /// True if this chapter's own line breaking depends on its start page (e.g., `PAGE` digit width).
    pub sensitive_to_page_offset: bool,
}

/// Directed chapter dependency graph enabling incremental dirty propagation and skip-clean passes.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DependencyGraph {
    /// Ordered list of chapter IDs in book reading order.
    pub chapter_order: Vec<String>,
    /// Per-chapter dependency node.
    pub nodes: BTreeMap<String, ChapterDependencyNode>,
    /// Reverse index: `anchor_id -> defining chapter_id`.
    pub anchor_owners: BTreeMap<String, String>,
    /// Reverse index: `anchor_id -> chapters reading this anchor`.
    pub anchor_readers: BTreeMap<String, BTreeSet<String>>,
}

impl DependencyGraph {
    /// Register a chapter's defined anchors and field usages into the graph.
    pub fn register_chapter(
        &mut self,
        chapter_id: &str,
        defined_anchors: &[String],
        field_usages: &[ChapterFieldUsage],
        sensitive_to_page_offset: bool,
    ) {
        if !self.chapter_order.iter().any(|c| c == chapter_id) {
            self.chapter_order.push(chapter_id.to_string());
        }
        let mut node = ChapterDependencyNode {
            chapter_id: chapter_id.to_string(),
            sensitive_to_page_offset,
            ..ChapterDependencyNode::default()
        };

        for anc in defined_anchors {
            node.defines_anchors.insert(anc.clone());
            self.anchor_owners
                .insert(anc.clone(), chapter_id.to_string());
        }

        for usage in field_usages {
            match &usage.kind {
                BookFieldKind::NumPages { .. } => {
                    node.reads_num_pages = true;
                }
                BookFieldKind::SectionPages { .. } => {
                    node.reads_section_pages = true;
                }
                BookFieldKind::PageRef { target_id, .. } | BookFieldKind::Ref { target_id, .. } => {
                    node.reads_anchors.insert(target_id.clone());
                    self.anchor_readers
                        .entry(target_id.clone())
                        .or_default()
                        .insert(chapter_id.to_string());
                }
                BookFieldKind::TocBlock { list_kind } => {
                    node.reads_lists.insert(*list_kind);
                }
                BookFieldKind::IndexBlock => {
                    node.reads_index = true;
                }
                BookFieldKind::Page { .. } => {
                    node.sensitive_to_page_offset = true;
                }
                BookFieldKind::ChapterNumber | BookFieldKind::ChapterTitle => {}
            }
        }

        self.nodes.insert(chapter_id.to_string(), node);
    }

    /// Compute the transitive set of dirty chapters impacted when `seed_dirty` chapters change
    /// (plus optionally if global `total_pages_changed` or `lists_changed`).
    pub fn propagate_dirty(
        &self,
        seed_dirty: &BTreeSet<String>,
        total_pages_changed: bool,
        changed_anchors: &BTreeSet<String>,
        changed_lists: &BTreeSet<BookListKind>,
    ) -> BTreeSet<String> {
        let mut dirty: BTreeSet<String> = seed_dirty.clone();
        let mut queue: VecDeque<String> = seed_dirty.iter().cloned().collect();

        // Any chapter reading `NUMPAGES` becomes dirty if total page count changed.
        if total_pages_changed {
            for (cid, node) in &self.nodes {
                if node.reads_num_pages && dirty.insert(cid.clone()) {
                    queue.push_back(cid.clone());
                }
            }
        }

        // Any chapter reading a changed anchor becomes dirty.
        for anc in changed_anchors {
            if let Some(readers) = self.anchor_readers.get(anc) {
                for r in readers {
                    if dirty.insert(r.clone()) {
                        queue.push_back(r.clone());
                    }
                }
            }
        }

        // Any chapter embedding a changed TOC/LOF/LOT/LOE becomes dirty.
        if !changed_lists.is_empty() {
            for (cid, node) in &self.nodes {
                if node.reads_lists.iter().any(|l| changed_lists.contains(l))
                    && dirty.insert(cid.clone())
                {
                    queue.push_back(cid.clone());
                }
            }
        }

        // Transitive closure: if a dirty chapter defines anchors read by other chapters, mark readers dirty.
        while let Some(cid) = queue.pop_front() {
            if let Some(node) = self.nodes.get(&cid) {
                for anc in &node.defines_anchors {
                    if let Some(readers) = self.anchor_readers.get(anc) {
                        for reader in readers {
                            if dirty.insert(reader.clone()) {
                                queue.push_back(reader.clone());
                            }
                        }
                    }
                }
            }
        }

        dirty
    }

    /// Return the direct chapters that read any anchor defined by `chapter_id`.
    pub fn downstream_readers_of(&self, chapter_id: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(node) = self.nodes.get(chapter_id) {
            for anc in &node.defines_anchors {
                if let Some(readers) = self.anchor_readers.get(anc) {
                    for r in readers {
                        if r != chapter_id {
                            out.insert(r.clone());
                        }
                    }
                }
            }
        }
        out
    }
}

/// Action taken for a single chapter during a fixed-point pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChapterPassAction {
    /// Chapter inputs changed or pass 1 cold start — full re-typeset executed.
    Retypeset,
    /// Chapter content and internal fields are unchanged, only its global start page shifted.
    ShiftOffsetOnly,
    /// Chapter inputs and global start page are completely unchanged — skipped!
    SkippedClean,
}

/// Details of an oscillation cycle detected during fixed-point iteration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OscillationCycle {
    /// 1-based iteration where the cyclic state was first observed.
    pub first_iteration: usize,
    /// 1-based iteration where the identical state repeated.
    pub repeat_iteration: usize,
    /// Cycle period (`repeat_iteration - first_iteration >= 2`).
    pub period: usize,
    /// Chapters whose page counts varied inside the cycle.
    pub oscillating_chapters: Vec<String>,
    /// Anchors whose display page numbers varied inside the cycle.
    pub oscillating_anchors: Vec<String>,
    /// 1-based iteration chosen as the deterministic monotonic upper-bound winner.
    pub chosen_winning_iteration: usize,
}

/// Terminal outcome of [`FixedPointSolver`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConvergenceStatus {
    /// Exact fixed point reached (two consecutive passes produced identical state).
    Converged { iterations: usize },
    /// Oscillation cycle detected and deterministically stabilized to the upper-bound layout.
    OscillationResolved(OscillationCycle),
    /// Hard iteration limit reached without exact match or detected cycle.
    MaxIterationsReached { iterations: usize },
}

impl ConvergenceStatus {
    /// Returns `true` if the solver reached a clean fixed point (`Converged`).
    pub const fn is_converged(&self) -> bool {
        matches!(self, Self::Converged { .. })
    }

    /// Returns `true` if an oscillation cycle was detected and safely broken.
    pub const fn had_oscillation(&self) -> bool {
        matches!(self, Self::OscillationResolved(_))
    }
}

/// Configuration for [`FixedPointSolver`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedPointConfig {
    /// Maximum fixed-point iterations allowed before stopping (default `8`, clamped `2..=32`).
    pub max_iterations: usize,
    /// Enable dirty dependency graph skipping of untouched chapters on passes `>= 2`.
    pub enable_dirty_skipping: bool,
    /// Enable oscillation cycle detection and monotonic upper-bound stabilization.
    pub enable_oscillation_detector: bool,
    /// Default locale flag for `REF` (`AboveBelow` and label fallbacks).
    pub korean_locale: bool,
    /// Default numbering format when a field has no explicit format override.
    pub default_number_format: NumberFormat,
}

impl Default for FixedPointConfig {
    fn default() -> Self {
        Self {
            max_iterations: DEFAULT_MAX_FIXED_POINT_ITERATIONS,
            enable_dirty_skipping: true,
            enable_oscillation_detector: true,
            korean_locale: true,
            default_number_format: NumberFormat::Digit,
        }
    }
}

/// Input specification for one chapter participating in [`FixedPointSolver::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPointChapterSpec {
    pub chapter_id: String,
    pub chapter_label: String,
    pub chapter_title: String,
    pub page_number_format: NumberFormat,
    /// Optional explicit start page restart (e.g., body chapter 1 restarting at `1`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_page_number: Option<u32>,
    /// Whether this chapter forces starting on an odd/recto physical page (inserts blank verso if needed).
    pub start_on_recto: bool,
    /// Content hash of the chapter's body blocks.
    pub content_hash: u64,
    /// Anchors defined by this chapter.
    pub defined_anchor_ids: Vec<String>,
    /// Dynamic field usages inside this chapter.
    pub field_usages: Vec<ChapterFieldUsage>,
    /// If `true`, shifting `start_page` without changing digit count still requires re-typeset.
    pub sensitive_to_page_offset: bool,
}

/// Context passed to the caller's chapter typesetting callback on each pass.
#[derive(Debug, Clone)]
pub struct ChapterTypesetContext<'a> {
    /// 1-based iteration number (`1, 2, ...`).
    pub iteration: usize,
    /// 0-based physical starting page index of this chapter in the current pass.
    pub start_global_page_index: usize,
    /// 1-based logical starting display page number of this chapter in the current pass.
    pub start_display_page: u32,
    /// Previous pass's resolved [`AnchorTable`] (seeded with estimates on pass 1).
    pub prev_anchors: &'a AnchorTable,
    /// Pre-resolved field values for every [`ChapterFieldUsage`] in this chapter.
    pub resolved_fields: BTreeMap<String, String>,
}

/// Result returned by a chapter typesetting callback for one pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChapterTypesetOutput {
    /// Total physical pages occupied by this chapter (excluding any leading blank verso).
    pub page_count: u32,
    /// Anchor records produced by this chapter (with local page offsets; solver stamps global page!).
    pub anchors: Vec<AnchorRecord>,
    /// Optional list kind page count updated if this chapter hosts a TOC/LOF/LOT/LOE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_list_kind: Option<BookListKind>,
    /// Whether this chapter hosts the back-of-book index.
    #[serde(default)]
    pub is_index_chapter: bool,
}

/// Per-iteration telemetry snapshot recorded in [`FixedPointSolution::pass_history`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassTelemetry {
    pub iteration: usize,
    pub total_pages: u32,
    pub state_hash: u64,
    pub chapter_actions: BTreeMap<String, ChapterPassAction>,
    pub chapter_page_counts: BTreeMap<String, u32>,
    pub chapter_start_pages: BTreeMap<String, u32>,
    pub blank_versos_inserted: usize,
    pub unresolved_ref_count: usize,
}

/// Complete state snapshot stored per pass for convergence and oscillation comparison.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct PassSnapshot {
    iteration: usize,
    state_hash: u64,
    anchor_table: AnchorTable,
    resolved_fields: BTreeMap<String, String>,
    unresolved_targets: BTreeSet<String>,
    blank_verso_before_chapters: BTreeSet<String>,
    chapter_outputs: BTreeMap<String, ChapterTypesetOutput>,
}

/// Complete result produced by [`FixedPointSolver::solve`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixedPointSolution {
    pub status: ConvergenceStatus,
    pub iterations_executed: usize,
    pub total_pages: u32,
    pub anchor_table: AnchorTable,
    pub resolved_fields: BTreeMap<String, String>,
    pub unresolved_targets: Vec<String>,
    pub blank_verso_before_chapters: BTreeSet<String>,
    pub chapter_outputs: BTreeMap<String, ChapterTypesetOutput>,
    pub dependency_graph: DependencyGraph,
    pub pass_history: Vec<PassTelemetry>,
    pub total_retypeset_chapters: usize,
    pub total_skipped_chapters: usize,
    pub total_offset_shifted_chapters: usize,
}

impl FixedPointSolution {
    /// Convert convergence telemetry into the legacy [`ConvergenceReport`] used by `layout_v2`.
    pub fn to_legacy_convergence_report(&self) -> ConvergenceReport {
        let total_pages_per_pass = self.pass_history.iter().map(|p| p.total_pages).collect();
        ConvergenceReport {
            passes_executed: self.iterations_executed,
            converged: self.status.is_converged(),
            total_pages_per_pass,
            dirty_ref_pages: Vec::new(),
        }
    }
}

/// Iterative fixed-point cross-reference & page-count solver with dirty dependency caching
/// and cycle/oscillation detection.
#[derive(Debug, Clone)]
pub struct FixedPointSolver {
    config: FixedPointConfig,
    /// Cached chapter inputs fingerprint -> last [`ChapterTypesetOutput`] across incremental runs.
    chapter_cache: BTreeMap<String, CachedChapterPass>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct CachedChapterPass {
    input_fingerprint: u64,
    start_display_page: u32,
    output: ChapterTypesetOutput,
}

impl Default for FixedPointSolver {
    fn default() -> Self {
        Self::new(FixedPointConfig::default())
    }
}

impl FixedPointSolver {
    /// Create a new [`FixedPointSolver`] with the given [`FixedPointConfig`].
    pub fn new(config: FixedPointConfig) -> Self {
        Self {
            config,
            chapter_cache: BTreeMap::new(),
        }
    }

    /// Borrow the active configuration.
    pub fn config(&self) -> &FixedPointConfig {
        &self.config
    }

    /// Clear cached chapter pass outputs (forces cold full re-typeset on next `solve`).
    pub fn clear_cache(&mut self) {
        self.chapter_cache.clear();
    }

    /// Invalidate specific edited chapters (and transitively invalidate their dependents).
    pub fn invalidate_chapters(&mut self, edited: &[String], graph: &DependencyGraph) {
        let seeds: BTreeSet<String> = edited.iter().cloned().collect();
        let impacted = graph.propagate_dirty(&seeds, false, &BTreeSet::new(), &BTreeSet::new());
        for cid in impacted {
            self.chapter_cache.remove(&cid);
        }
    }

    /// Run the iterative fixed-point convergence loop across `chapters` using `typeset_chapter`.
    ///
    /// - `seed_dirty_chapters`: if `Some`, chapters outside the dirty closure that match their
    ///   cached input fingerprint can skip re-typesetting even on pass 1!
    pub fn solve<F>(
        &mut self,
        chapters: &[FixedPointChapterSpec],
        seed_dirty_chapters: Option<&BTreeSet<String>>,
        mut typeset_chapter: F,
    ) -> FixedPointSolution
    where
        F: FnMut(&FixedPointChapterSpec, &ChapterTypesetContext<'_>) -> ChapterTypesetOutput,
    {
        let max_iters = self.config.max_iterations.clamp(2, 32);

        // Build dependency graph from chapter specs.
        let mut graph = DependencyGraph::default();
        for spec in chapters {
            graph.register_chapter(
                &spec.chapter_id,
                &spec.defined_anchor_ids,
                &spec.field_usages,
                spec.sensitive_to_page_offset,
            );
        }

        // Seed initial anchor table (1 page per chapter estimate if cache empty).
        let mut prev_table = AnchorTable::new(chapters.len().max(1) as u32);
        for spec in chapters {
            let est_pages = self
                .chapter_cache
                .get(&spec.chapter_id)
                .map(|c| c.output.page_count.max(1))
                .unwrap_or(1);
            prev_table
                .chapter_page_counts
                .insert(spec.chapter_id.clone(), est_pages);
        }

        let mut snapshots: Vec<PassSnapshot> = Vec::with_capacity(max_iters);
        let mut seen_hashes: BTreeMap<u64, usize> = BTreeMap::new();
        let mut pass_history: Vec<PassTelemetry> = Vec::with_capacity(max_iters);
        let mut total_retypeset = 0usize;
        let mut total_skipped = 0usize;
        let mut total_shifted = 0usize;

        let initial_dirty: Option<BTreeSet<String>> = seed_dirty_chapters
            .map(|seeds| graph.propagate_dirty(seeds, false, &BTreeSet::new(), &BTreeSet::new()));

        let mut final_status = ConvergenceStatus::MaxIterationsReached {
            iterations: max_iters,
        };
        let mut chosen_snapshot_idx: usize = 0;

        for iter in 1..=max_iters {
            let mut next_table = AnchorTable::new(1);
            let mut next_resolved: BTreeMap<String, String> = BTreeMap::new();
            let mut unresolved: BTreeSet<String> = BTreeSet::new();
            let mut blank_versos: BTreeSet<String> = BTreeSet::new();
            let mut chapter_outputs: BTreeMap<String, ChapterTypesetOutput> = BTreeMap::new();
            let mut chapter_actions: BTreeMap<String, ChapterPassAction> = BTreeMap::new();

            let mut global_page_cursor: usize = 0;
            let mut display_page_cursor: u32 = 1;

            for spec in chapters {
                // Honour StartOnRecto: if physical page index is odd (meaning next 1-based page is even/verso),
                // insert a blank verso page so the chapter opens on an odd/recto page!
                if spec.start_on_recto && global_page_cursor % 2 == 1 {
                    blank_versos.insert(spec.chapter_id.clone());
                    global_page_cursor += 1;
                    if spec.restart_page_number.is_none() {
                        display_page_cursor += 1;
                    }
                }

                let start_display = spec
                    .restart_page_number
                    .unwrap_or(display_page_cursor)
                    .max(1);
                let start_global = global_page_cursor;

                // Resolve all dynamic fields inside this chapter against `prev_table`.
                let mut ch_resolved = BTreeMap::new();
                for usage in &spec.field_usages {
                    let page_here = start_display.saturating_add(usage.local_page_offset as u32);
                    let global_here = start_global.saturating_add(usage.local_page_offset);
                    let (val, ok) = prev_table.resolve_field(
                        usage,
                        page_here,
                        global_here,
                        spec.page_number_format,
                        self.config.korean_locale,
                        &spec.chapter_label,
                        &spec.chapter_title,
                    );
                    if !ok {
                        match &usage.kind {
                            BookFieldKind::PageRef { target_id, .. }
                            | BookFieldKind::Ref { target_id, .. } => {
                                unresolved.insert(target_id.clone());
                            }
                            _ => {}
                        }
                    }
                    ch_resolved.insert(usage.field_id.clone(), val);
                }

                // Compute input fingerprint for dirty-skipping check.
                let input_fp = compute_chapter_input_fingerprint(
                    spec,
                    &ch_resolved,
                    start_display,
                    &prev_table,
                );

                // Determine whether this chapter can skip re-typesetting!
                let explicitly_dirty_pass1 = iter == 1
                    && initial_dirty
                        .as_ref()
                        .is_some_and(|d| d.contains(&spec.chapter_id));
                let can_try_cache = self.config.enable_dirty_skipping && !explicitly_dirty_pass1;

                let (mut output, action) = if can_try_cache
                    && let Some(cached) = self.chapter_cache.get(&spec.chapter_id)
                {
                    if cached.input_fingerprint == input_fp
                        && cached.start_display_page == start_display
                    {
                        total_skipped += 1;
                        (cached.output.clone(), ChapterPassAction::SkippedClean)
                    } else if cached.input_fingerprint == input_fp
                        && !spec.sensitive_to_page_offset
                        && digit_width_equal(cached.start_display_page, start_display)
                    {
                        total_shifted += 1;
                        (cached.output.clone(), ChapterPassAction::ShiftOffsetOnly)
                    } else {
                        total_retypeset += 1;
                        let ctx = ChapterTypesetContext {
                            iteration: iter,
                            start_global_page_index: start_global,
                            start_display_page: start_display,
                            prev_anchors: &prev_table,
                            resolved_fields: ch_resolved.clone(),
                        };
                        let out = typeset_chapter(spec, &ctx);
                        (out, ChapterPassAction::Retypeset)
                    }
                } else {
                    total_retypeset += 1;
                    let ctx = ChapterTypesetContext {
                        iteration: iter,
                        start_global_page_index: start_global,
                        start_display_page: start_display,
                        prev_anchors: &prev_table,
                        resolved_fields: ch_resolved.clone(),
                    };
                    let out = typeset_chapter(spec, &ctx);
                    (out, ChapterPassAction::Retypeset)
                };

                // Ensure valid page count & stamp live global/display page numbers onto every anchor.
                let page_count = output.page_count;
                for anchor in &mut output.anchors {
                    let clamped_off = if page_count > 0 {
                        anchor.local_page_offset.min((page_count - 1) as usize)
                    } else {
                        0
                    };
                    anchor.global_page_index = start_global + clamped_off;
                    anchor.display_page_number = start_display + (clamped_off as u32);
                    anchor.display_page_text = spec
                        .page_number_format
                        .format_number(anchor.display_page_number.max(1), None);
                    next_table.upsert(anchor.clone());
                }

                // Update cache for this chapter.
                self.chapter_cache.insert(
                    spec.chapter_id.clone(),
                    CachedChapterPass {
                        input_fingerprint: input_fp,
                        start_display_page: start_display,
                        output: output.clone(),
                    },
                );

                next_table
                    .chapter_page_counts
                    .insert(spec.chapter_id.clone(), page_count);
                next_table
                    .chapter_start_pages
                    .insert(spec.chapter_id.clone(), start_display);
                if let Some(lk) = output.updated_list_kind {
                    next_table.list_page_counts.insert(lk, page_count);
                }
                if output.is_index_chapter {
                    next_table.index_page_count = page_count;
                }

                for (fid, val) in ch_resolved {
                    next_resolved.insert(fid, val);
                }
                chapter_actions.insert(spec.chapter_id.clone(), action);
                chapter_outputs.insert(spec.chapter_id.clone(), output);

                global_page_cursor += page_count as usize;
                display_page_cursor = start_display.saturating_add(page_count);
            }

            next_table.total_pages = (global_page_cursor as u32).max(1);
            let state_hash = compute_pass_state_hash(&next_table, &next_resolved, &blank_versos);

            pass_history.push(PassTelemetry {
                iteration: iter,
                total_pages: next_table.total_pages,
                state_hash,
                chapter_actions,
                chapter_page_counts: next_table.chapter_page_counts.clone(),
                chapter_start_pages: next_table.chapter_start_pages.clone(),
                blank_versos_inserted: blank_versos.len(),
                unresolved_ref_count: unresolved.len(),
            });

            let snap = PassSnapshot {
                iteration: iter,
                state_hash,
                anchor_table: next_table.clone(),
                resolved_fields: next_resolved,
                unresolved_targets: unresolved,
                blank_verso_before_chapters: blank_versos,
                chapter_outputs,
            };

            // Check exact stabilization against the immediately preceding pass.
            if let Some(prev_snap) = snapshots.last()
                && prev_snap.state_hash == snap.state_hash
                && snapshots_structurally_equal(prev_snap, &snap)
            {
                snapshots.push(snap);
                chosen_snapshot_idx = snapshots.len() - 1;
                final_status = ConvergenceStatus::Converged { iterations: iter };
                break;
            }

            // Check oscillation detector: has this exact state hash appeared earlier (`period >= 2`)?
            if self.config.enable_oscillation_detector
                && let Some(&first_iter_idx) = seen_hashes.get(&state_hash)
            {
                let first_iter = snapshots[first_iter_idx].iteration;
                let period = iter.saturating_sub(first_iter);
                if period >= 2 {
                    let cycle_slice = &snapshots[first_iter_idx..];
                    let (osc_chapters, osc_anchors) = analyze_oscillating_elements(cycle_slice);
                    // Choose the monotonic upper-bound snapshot (largest `total_pages`) so content never clips!
                    let winner_rel = cycle_slice
                        .iter()
                        .enumerate()
                        .max_by_key(|&(rel_idx, s)| {
                            (s.anchor_table.total_pages, std::cmp::Reverse(rel_idx))
                        })
                        .map(|(rel_idx, _)| rel_idx)
                        .unwrap_or(0);
                    let winner_abs = first_iter_idx + winner_rel;
                    let chosen_iter = snapshots[winner_abs].iteration;

                    snapshots.push(snap);
                    chosen_snapshot_idx = winner_abs;
                    final_status = ConvergenceStatus::OscillationResolved(OscillationCycle {
                        first_iteration: first_iter,
                        repeat_iteration: iter,
                        period,
                        oscillating_chapters: osc_chapters,
                        oscillating_anchors: osc_anchors,
                        chosen_winning_iteration: chosen_iter,
                    });
                    break;
                }
            }

            seen_hashes.insert(state_hash, snapshots.len());
            prev_table = next_table;
            snapshots.push(snap);
            chosen_snapshot_idx = snapshots.len() - 1;
        }

        let winner = snapshots
            .get(chosen_snapshot_idx)
            .cloned()
            .unwrap_or_else(|| PassSnapshot {
                iteration: 0,
                state_hash: 0,
                anchor_table: AnchorTable::new(1),
                resolved_fields: BTreeMap::new(),
                unresolved_targets: BTreeSet::new(),
                blank_verso_before_chapters: BTreeSet::new(),
                chapter_outputs: BTreeMap::new(),
            });

        FixedPointSolution {
            status: final_status,
            iterations_executed: pass_history.len(),
            total_pages: winner.anchor_table.total_pages,
            anchor_table: winner.anchor_table,
            resolved_fields: winner.resolved_fields,
            unresolved_targets: winner.unresolved_targets.into_iter().collect(),
            blank_verso_before_chapters: winner.blank_verso_before_chapters,
            chapter_outputs: winner.chapter_outputs,
            dependency_graph: graph,
            pass_history,
            total_retypeset_chapters: total_retypeset,
            total_skipped_chapters: total_skipped,
            total_offset_shifted_chapters: total_shifted,
        }
    }
}

fn digit_width_equal(a: u32, b: u32) -> bool {
    a.to_string().len() == b.to_string().len()
}

fn compute_chapter_input_fingerprint(
    spec: &FixedPointChapterSpec,
    resolved_fields: &BTreeMap<String, String>,
    start_display_page: u32,
    prev_table: &AnchorTable,
) -> u64 {
    let mut buf = Vec::with_capacity(128);
    buf.extend_from_slice(spec.chapter_id.as_bytes());
    buf.push(b'|');
    buf.extend_from_slice(&spec.content_hash.to_le_bytes());
    if spec.sensitive_to_page_offset {
        buf.extend_from_slice(&start_display_page.to_le_bytes());
    }
    for (fid, val) in resolved_fields {
        buf.extend_from_slice(fid.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(val.as_bytes());
        buf.push(b';');
    }
    // Include list/total counters only when this chapter actually reads them.
    let reads_num_pages = spec
        .field_usages
        .iter()
        .any(|u| matches!(u.kind, BookFieldKind::NumPages { .. }));
    if reads_num_pages {
        buf.extend_from_slice(&prev_table.total_pages.to_le_bytes());
    }
    let hosts_generated_list = spec.field_usages.iter().any(|u| {
        matches!(
            u.kind,
            BookFieldKind::TocBlock { .. } | BookFieldKind::IndexBlock
        )
    });
    if hosts_generated_list {
        for (lk, pc) in &prev_table.list_page_counts {
            buf.extend_from_slice(lk.key().as_bytes());
            buf.extend_from_slice(&pc.to_le_bytes());
        }
        buf.extend_from_slice(&prev_table.index_page_count.to_le_bytes());
        for (aid, anc) in &prev_table.anchors {
            buf.extend_from_slice(aid.as_bytes());
            buf.push(b':');
            buf.extend_from_slice(&(anc.global_page_index as u64).to_le_bytes());
            buf.extend_from_slice(&anc.display_page_number.to_le_bytes());
        }
    }
    fnv1a_64(&buf)
}

fn compute_pass_state_hash(
    table: &AnchorTable,
    resolved_fields: &BTreeMap<String, String>,
    blank_versos: &BTreeSet<String>,
) -> u64 {
    let mut buf = Vec::with_capacity(256);
    buf.extend_from_slice(&table.total_pages.to_le_bytes());
    buf.extend_from_slice(&table.index_page_count.to_le_bytes());
    for (cid, pc) in &table.chapter_page_counts {
        buf.extend_from_slice(cid.as_bytes());
        buf.push(b':');
        buf.extend_from_slice(&pc.to_le_bytes());
    }
    for (cid, sp) in &table.chapter_start_pages {
        buf.extend_from_slice(cid.as_bytes());
        buf.push(b'@');
        buf.extend_from_slice(&sp.to_le_bytes());
    }
    for (lk, pc) in &table.list_page_counts {
        buf.extend_from_slice(lk.key().as_bytes());
        buf.extend_from_slice(&pc.to_le_bytes());
    }
    for (aid, anc) in &table.anchors {
        buf.extend_from_slice(aid.as_bytes());
        buf.push(b'#');
        buf.extend_from_slice(&(anc.global_page_index as u64).to_le_bytes());
        buf.extend_from_slice(&anc.display_page_number.to_le_bytes());
        buf.extend_from_slice(anc.display_page_text.as_bytes());
    }
    for (fid, val) in resolved_fields {
        buf.extend_from_slice(fid.as_bytes());
        buf.push(b'=');
        buf.extend_from_slice(val.as_bytes());
    }
    for bv in blank_versos {
        buf.extend_from_slice(b"BV:");
        buf.extend_from_slice(bv.as_bytes());
    }
    fnv1a_64(&buf)
}

fn snapshots_structurally_equal(a: &PassSnapshot, b: &PassSnapshot) -> bool {
    a.anchor_table.total_pages == b.anchor_table.total_pages
        && a.anchor_table.chapter_page_counts == b.anchor_table.chapter_page_counts
        && a.anchor_table.chapter_start_pages == b.anchor_table.chapter_start_pages
        && a.anchor_table.list_page_counts == b.anchor_table.list_page_counts
        && a.anchor_table.index_page_count == b.anchor_table.index_page_count
        && a.resolved_fields == b.resolved_fields
        && a.blank_verso_before_chapters == b.blank_verso_before_chapters
        && a.anchor_table.anchors.len() == b.anchor_table.anchors.len()
        && a.anchor_table
            .anchors
            .iter()
            .zip(b.anchor_table.anchors.iter())
            .all(|((ka, va), (kb, vb))| {
                ka == kb
                    && va.global_page_index == vb.global_page_index
                    && va.display_page_number == vb.display_page_number
                    && va.display_page_text == vb.display_page_text
            })
}

fn analyze_oscillating_elements(cycle: &[PassSnapshot]) -> (Vec<String>, Vec<String>) {
    if cycle.len() < 2 {
        return (Vec::new(), Vec::new());
    }
    let first = &cycle[0];
    let mut osc_chapters = BTreeSet::new();
    let mut osc_anchors = BTreeSet::new();

    for snap in &cycle[1..] {
        for (cid, pc) in &snap.anchor_table.chapter_page_counts {
            if first.anchor_table.chapter_page_counts.get(cid) != Some(pc)
                || first.anchor_table.chapter_start_pages.get(cid)
                    != snap.anchor_table.chapter_start_pages.get(cid)
            {
                osc_chapters.insert(cid.clone());
            }
        }
        for (aid, anc) in &snap.anchor_table.anchors {
            match first.anchor_table.anchors.get(aid) {
                Some(fa)
                    if fa.display_page_number == anc.display_page_number
                        && fa.global_page_index == anc.global_page_index => {}
                _ => {
                    osc_anchors.insert(aid.clone());
                }
            }
        }
    }

    (
        osc_chapters.into_iter().collect(),
        osc_anchors.into_iter().collect(),
    )
}

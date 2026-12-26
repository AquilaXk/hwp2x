pub mod builder;
pub mod commands;
pub mod doclang;
pub mod editing;
pub mod editor;
pub mod forms;
pub mod hit_test;
pub mod hwpctl;
pub mod interactive_ops;
pub mod layout_cache;
pub mod merge;
pub mod queries;
pub mod query_opt;
pub mod query_optimizer;
pub mod rag;
pub mod render_diff;
pub mod scripting;
pub mod security;
pub mod table_calc;

pub use builder::{DocumentBuilder, ParagraphStyle};
pub use commands::{
    CharFormatMods, ControlCodeKind, EditCommand, ParaFormatMods, TrackChangeOp,
    dirty_region_for_command,
};
pub use doclang::{
    DocLangLossReport, export_doclang, export_doclang_xml, export_otsl_tables, parse_doclang,
    parse_doclang_with_vars,
};
pub use hit_test::{
    CaretPos, CaretRect, TextRange, build_text_source_table, caret_geometry, caret_stops,
    extract_selected_text, hit_test_point, move_word_left, move_word_right, select_paragraph,
    select_word, selection_rects,
};
pub use hwpctl::{HwpCtl, ParameterSet, ParameterValue, SUPPORTED_HWPCTL_ACTIONS};
pub use interactive_ops::{
    CHAR_OVERLAP_MAX_SIZE_STEP, CHAR_OVERLAP_MIN_SIZE_STEP, ColumnDefInfo, KoreanSortOrder,
    ParagraphSliceItem, korean_sort_key,
};
pub use layout_cache::{DirtyRegion, IncrementalLayoutStats, LayoutCache, LayoutCacheStats};
pub use merge::{
    ConflictLocation, ConflictPolicy, MergeConflict, MergeResult, merge_documents,
    merge_documents_with_policy,
};
pub use queries::{
    DiffKind, DocumentDiff, DocumentInfo, FieldDiff, MetadataChange, ParagraphDiff, SearchHit,
    TableCellDiff, diff_documents,
};
pub use query_optimizer::{
    AccessStrategy, BitSet, BitSetOnesIter, DocumentIndex, FieldIndexEntry, IndexedEntry, PlanNode,
    QueryBuilder, QueryCache, QueryCacheStats, QueryExpr, QueryOptions, QueryPlan, QueryPlanner,
    QueryResult, ScoredSearchHit, canonical_query_hash, rewrite_query, run_linear_scan,
};
pub use render_diff::{RenderDiffReport, compare_png_bytes};
pub use security::{
    DeepSanitizeOptions, DeepSanitizeReport, InspectReport, InspectValidationSummary, PiiKind,
    PiiMatch, PiiRedactionReport, RedactionReport, SanitizeOptions, SanitizeReport, ThreatCategory,
    ThreatFinding, ThreatReport, ThreatSeverity, inspect_document, redact_document, redact_pii,
    sanitize_document, sanitize_document_deep, scan_threats,
};
pub use table_calc::{
    FormulaClock, FormulaError, FormulaValue, RecalcReport, eval_cell_formula,
    eval_cell_formula_value, recalculate_table, recalculate_table_report,
};

use crate::error::{Hwp2xError, Result};
use crate::model::{Document, Paragraph};
use crate::paint::{PageLayerTree, SelectionRect, TextSourceTable};
use crate::renderer::pagination::LayoutPage;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, RwLock};

/// Default bounded depth for undo/redo history stacks.
pub const DEFAULT_MAX_UNDO_DEPTH: usize = 256;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaretPosition {
    pub section: usize,
    pub paragraph: usize,
    pub char_offset: usize,
}

/// Summary descriptor for an undo or redo frame returned by [`DocumentCore::undo_stack_summary`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoFrameSummary {
    pub index: usize,
    pub label: String,
    pub revision_before: u64,
    pub revision_after: u64,
    pub command_count: usize,
    pub is_delta: bool,
}

/// Structured change notification emitted by committed CQRS mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DocumentEvent {
    Committed {
        label: String,
        revision: u64,
        dirty: DirtyRegion,
    },
    Undone {
        label: String,
        revision: u64,
    },
    Redone {
        label: String,
        revision: u64,
    },
    TransactionRolledBack {
        label: String,
    },
}

#[derive(Debug, Clone)]
enum UndoDelta {
    Paragraph {
        section: usize,
        paragraph: usize,
        saved: Paragraph,
    },
    FullDocument(Box<Document>),
}

#[derive(Debug, Clone)]
struct UndoEntry {
    label: String,
    revision_before: u64,
    revision_after: u64,
    command_count: usize,
    dirty: DirtyRegion,
    delta: UndoDelta,
}

#[derive(Debug, Clone)]
struct ActiveTransaction {
    label: String,
    depth: usize,
    rollback_snapshot: Box<Document>,
    dirty: DirtyRegion,
    command_count: usize,
}

/// CQRS DocumentCore holding canonical document state, monotonic revision counter,
/// atomic transaction batching, bounded delta/snapshot undo/redo history,
/// revision-keyed dirty-region incremental layout caching, lazy indexing,
/// and revision-keyed LRU query caching.
#[derive(Debug)]
pub struct DocumentCore {
    document: Document,
    revision: u64,
    undo_stack: VecDeque<UndoEntry>,
    redo_stack: Vec<UndoEntry>,
    max_undo_depth: usize,
    active_tx: Option<ActiveTransaction>,
    events: Vec<DocumentEvent>,
    pub caret: CaretPosition,
    layout_cache: RwLock<LayoutCache>,
    index_cache: RwLock<Option<Arc<DocumentIndex>>>,
    query_cache: RwLock<QueryCache>,
    text_source_cache: RwLock<Option<(u64, Arc<TextSourceTable>)>>,
}

impl Clone for DocumentCore {
    fn clone(&self) -> Self {
        Self {
            document: self.document.clone(),
            revision: self.revision,
            undo_stack: self.undo_stack.clone(),
            redo_stack: self.redo_stack.clone(),
            max_undo_depth: self.max_undo_depth,
            active_tx: self.active_tx.clone(),
            events: self.events.clone(),
            caret: self.caret,
            layout_cache: RwLock::new(LayoutCache::new()),
            index_cache: RwLock::new(None),
            query_cache: RwLock::new(QueryCache::new()),
            text_source_cache: RwLock::new(None),
        }
    }
}

impl DocumentCore {
    pub fn new(document: Document) -> Self {
        Self {
            document,
            revision: 1,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            max_undo_depth: DEFAULT_MAX_UNDO_DEPTH,
            active_tx: None,
            events: Vec::new(),
            caret: CaretPosition::default(),
            layout_cache: RwLock::new(LayoutCache::new()),
            index_cache: RwLock::new(None),
            query_cache: RwLock::new(QueryCache::new()),
            text_source_cache: RwLock::new(None),
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let doc = crate::parser::parse_bytes(bytes)?;
        Ok(Self::new(doc))
    }

    pub fn from_doclang(src: &str) -> Result<Self> {
        let doc = doclang::parse_doclang(src)?;
        Ok(Self::new(doc))
    }

    pub fn from_doclang_with_vars(src: &str, vars: &BTreeMap<String, String>) -> Result<Self> {
        let doc = doclang::parse_doclang_with_vars(src, vars)?;
        Ok(Self::new(doc))
    }

    pub fn document(&self) -> &Document {
        &self.document
    }

    pub fn document_mut(&mut self) -> &mut Document {
        self.revision += 1;
        self.mark_layout_dirty(DirtyRegion::Full);
        &mut self.document
    }

    pub(crate) fn mark_layout_dirty(&self, dirty: DirtyRegion) {
        self.layout_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .mark_dirty(dirty);
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn max_undo_depth(&self) -> usize {
        self.max_undo_depth
    }

    pub fn set_max_undo_depth(&mut self, max_depth: usize) {
        self.max_undo_depth = max_depth.max(1);
        while self.undo_stack.len() > self.max_undo_depth {
            self.undo_stack.pop_front();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn in_transaction(&self) -> bool {
        self.active_tx.is_some()
    }

    pub fn transaction_depth(&self) -> usize {
        self.active_tx.as_ref().map_or(0, |tx| tx.depth)
    }

    /// Returns a human-readable summary of all frames currently on the undo stack (oldest -> newest).
    pub fn undo_stack_summary(&self) -> Vec<UndoFrameSummary> {
        self.undo_stack
            .iter()
            .enumerate()
            .map(|(index, e)| UndoFrameSummary {
                index,
                label: e.label.clone(),
                revision_before: e.revision_before,
                revision_after: e.revision_after,
                command_count: e.command_count,
                is_delta: matches!(e.delta, UndoDelta::Paragraph { .. }),
            })
            .collect()
    }

    /// Returns a summary of all frames currently on the redo stack.
    pub fn redo_stack_summary(&self) -> Vec<UndoFrameSummary> {
        self.redo_stack
            .iter()
            .enumerate()
            .map(|(index, e)| UndoFrameSummary {
                index,
                label: e.label.clone(),
                revision_before: e.revision_before,
                revision_after: e.revision_after,
                command_count: e.command_count,
                is_delta: matches!(e.delta, UndoDelta::Paragraph { .. }),
            })
            .collect()
    }

    /// Drains accumulated [`DocumentEvent`]s since the previous drain.
    pub fn drain_events(&mut self) -> Vec<DocumentEvent> {
        std::mem::take(&mut self.events)
    }

    /// Begins an atomic transaction batch. Nested calls flatten into the outermost transaction.
    pub fn begin_transaction(&mut self, label: impl Into<String>) {
        if let Some(tx) = &mut self.active_tx {
            tx.depth += 1;
        } else {
            self.active_tx = Some(ActiveTransaction {
                label: label.into(),
                depth: 1,
                rollback_snapshot: Box::new(self.document.clone()),
                dirty: DirtyRegion::Clean,
                command_count: 0,
            });
        }
    }

    /// Commits the current transaction level.
    ///
    /// Nested inner commits return `Ok(false)` and remain buffered until the outermost commit,
    /// which atomically records a single undo frame and bumps `revision` (returning `Ok(true)` if
    /// at least one command executed).
    pub fn commit_transaction(&mut self) -> Result<bool> {
        let Some(tx) = &mut self.active_tx else {
            return Err(Hwp2xError::Command(
                "No active transaction to commit".to_string(),
            ));
        };
        tx.depth -= 1;
        if tx.depth > 0 {
            return Ok(false);
        }
        let Some(finished) = self.active_tx.take() else {
            return Err(Hwp2xError::Command(
                "No active transaction to commit".to_string(),
            ));
        };
        if finished.command_count == 0 {
            return Ok(false);
        }
        let rev_before = self.revision;
        self.revision += 1;
        let rev_after = self.revision;
        let dirty = if finished.dirty == DirtyRegion::Clean {
            DirtyRegion::Full
        } else {
            finished.dirty
        };
        self.push_undo_entry(UndoEntry {
            label: finished.label.clone(),
            revision_before: rev_before,
            revision_after: rev_after,
            command_count: finished.command_count,
            dirty,
            delta: UndoDelta::FullDocument(finished.rollback_snapshot),
        });
        self.redo_stack.clear();
        self.mark_layout_dirty(dirty);
        self.events.push(DocumentEvent::Committed {
            label: finished.label,
            revision: rev_after,
            dirty,
        });
        Ok(true)
    }

    /// Rolls back the active transaction (including any nested scopes), restoring the pre-transaction
    /// document state with zero `revision` increment.
    pub fn rollback_transaction(&mut self) -> Result<bool> {
        let Some(tx) = self.active_tx.take() else {
            return Err(Hwp2xError::Command(
                "No active transaction to rollback".to_string(),
            ));
        };
        self.document = *tx.rollback_snapshot;
        self.events
            .push(DocumentEvent::TransactionRolledBack { label: tx.label });
        Ok(true)
    }

    /// Executes a batch of commands atomically: if any command fails, all preceding mutations in
    /// the batch are rolled back with zero revision increment.
    pub fn execute_batch(
        &mut self,
        label: impl Into<String>,
        cmds: Vec<EditCommand>,
    ) -> Result<()> {
        self.begin_transaction(label);
        for cmd in cmds {
            if let Err(err) = self.execute(cmd) {
                let _ = self.rollback_transaction();
                return Err(err);
            }
        }
        let _ = self.commit_transaction()?;
        Ok(())
    }

    /// Executes a single [`EditCommand`], either buffered inside an active transaction or committed
    /// immediately with compact delta undo/redo capture and dirty-region layout invalidation.
    pub fn execute(&mut self, cmd: EditCommand) -> Result<()> {
        let dirty = commands::dirty_region_for_command(&cmd);
        let label = command_label(&cmd);

        if self.active_tx.is_some() {
            let guard_snapshot = self.document.clone();
            if let Err(e) = commands::apply_command(&mut self.document, &cmd) {
                self.document = guard_snapshot;
                return Err(e);
            }
            if let Some(tx) = &mut self.active_tx {
                tx.dirty = tx.dirty.merge(dirty);
                tx.command_count += 1;
            }
            return Ok(());
        }

        // Choose compact single-paragraph delta when safe (zero DocInfo/cross-para mutation).
        let delta = capture_undo_delta(&self.document, &cmd);
        if let Err(e) = commands::apply_command(&mut self.document, &cmd) {
            restore_delta(&mut self.document, delta);
            return Err(e);
        }

        let rev_before = self.revision;
        self.revision += 1;
        let rev_after = self.revision;
        self.push_undo_entry(UndoEntry {
            label: label.clone(),
            revision_before: rev_before,
            revision_after: rev_after,
            command_count: 1,
            dirty,
            delta,
        });
        self.redo_stack.clear();
        self.mark_layout_dirty(dirty);
        self.events.push(DocumentEvent::Committed {
            label,
            revision: rev_after,
            dirty,
        });
        Ok(())
    }

    fn push_undo_entry(&mut self, entry: UndoEntry) {
        if self.undo_stack.len() >= self.max_undo_depth {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(entry);
    }

    pub fn undo(&mut self) -> bool {
        let Some(mut entry) = self.undo_stack.pop_back() else {
            return false;
        };
        let label = entry.label.clone();
        let dirty = entry.dirty;
        swap_delta(&mut self.document, &mut entry.delta);
        self.revision += 1;
        let rev = self.revision;
        self.redo_stack.push(entry);
        self.mark_layout_dirty(dirty);
        self.events.push(DocumentEvent::Undone {
            label,
            revision: rev,
        });
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(mut entry) = self.redo_stack.pop() else {
            return false;
        };
        let label = entry.label.clone();
        let dirty = entry.dirty;
        swap_delta(&mut self.document, &mut entry.delta);
        self.revision += 1;
        let rev = self.revision;
        self.push_undo_entry(entry);
        self.mark_layout_dirty(dirty);
        self.events.push(DocumentEvent::Redone {
            label,
            revision: rev,
        });
        true
    }

    pub fn hwpctl(&mut self) -> HwpCtl<'_> {
        HwpCtl::new(self)
    }

    // --- Queries ---

    pub fn info(&self) -> DocumentInfo {
        queries::query_info(&self.document)
    }

    pub fn search(&self, query: &str) -> Vec<SearchHit> {
        queries::query_search(&self.document, query)
    }

    pub fn field_list(&self) -> Vec<String> {
        queries::query_field_list(&self.document)
    }

    pub fn get_field_text(&self, name: &str) -> Option<String> {
        queries::query_field_text(&self.document, name)
    }

    pub fn to_plain_text(&self) -> String {
        queries::query_plain_text(&self.document)
    }

    pub fn to_markdown(&self) -> String {
        queries::query_markdown(&self.document)
    }

    pub fn to_html(&self, include_css: bool) -> String {
        queries::query_html(&self.document, include_css)
    }

    pub fn to_doclang(&self) -> String {
        doclang::export_doclang(&self.document)
    }

    pub fn export_otsl_tables(&self) -> Vec<String> {
        doclang::export_otsl_tables(&self.document)
    }

    pub fn validate(
        &self,
        profile: &crate::validator::ValidationProfile,
    ) -> crate::validator::ValidationReport {
        crate::validator::validate_document(&self.document, profile)
    }

    pub fn dump_ir(&self, section: Option<usize>, paragraph: Option<usize>) -> Result<String> {
        queries::query_dump_ir(&self.document, section, paragraph)
    }

    /// Computes a structural diff against another [`DocumentCore`].
    pub fn diff(&self, other: &DocumentCore) -> DocumentDiff {
        queries::diff_documents(&self.document, &other.document)
    }

    /// Performs a structural 3-way merge using `base`, `self` (ours), and `theirs`.
    pub fn merge_with(
        &self,
        base: &Document,
        theirs: &Document,
        policy: ConflictPolicy,
    ) -> MergeResult {
        merge::merge_documents_with_policy(base, &self.document, theirs, policy)
    }

    /// Produces a fast structural and validation inspection report for the document.
    pub fn inspect(&self) -> InspectReport {
        security::inspect_document(&self.document)
    }

    /// Scans the document for hidden text, prompt injection, BiDi/stego Unicode, PII, and scripts/OLE.
    pub fn scan_threats(&self) -> ThreatReport {
        security::scan_threats(&self.document)
    }

    /// Redacts all occurrences of `pattern` with `replacement` across the document.
    /// Pushes an undo snapshot and bumps `revision` when at least one occurrence is replaced.
    pub fn redact(&mut self, pattern: &str, replacement: &str) -> RedactionReport {
        let snapshot = self.document.clone();
        let report = security::redact_document(&mut self.document, pattern, replacement);
        if report.occurrences_replaced > 0 {
            let rev_before = self.revision;
            self.revision += 1;
            self.push_undo_entry(UndoEntry {
                label: format!("Redact({pattern})"),
                revision_before: rev_before,
                revision_after: self.revision,
                command_count: 1,
                dirty: DirtyRegion::Full,
                delta: UndoDelta::FullDocument(Box::new(snapshot)),
            });
            self.redo_stack.clear();
            self.mark_layout_dirty(DirtyRegion::Full);
        }
        report
    }

    /// Irreversibly redacts all detected PII across the document.
    pub fn redact_pii(&mut self, replacement: &str) -> PiiRedactionReport {
        let snapshot = self.document.clone();
        let report = security::redact_pii(&mut self.document, replacement);
        if report.total_redacted > 0 {
            let rev_before = self.revision;
            self.revision += 1;
            self.push_undo_entry(UndoEntry {
                label: "RedactPii".to_string(),
                revision_before: rev_before,
                revision_after: self.revision,
                command_count: 1,
                dirty: DirtyRegion::Full,
                delta: UndoDelta::FullDocument(Box::new(snapshot)),
            });
            self.redo_stack.clear();
            self.mark_layout_dirty(DirtyRegion::Full);
        }
        report
    }

    /// Strips metadata and optional fields/headers/footers according to `opts`.
    /// Pushes an undo snapshot and bumps `revision` when any field or section header/footer changes.
    pub fn sanitize(&mut self, opts: &SanitizeOptions) -> SanitizeReport {
        let snapshot = self.document.clone();
        let report = security::sanitize_document(&mut self.document, opts);
        if report.modified() {
            let rev_before = self.revision;
            self.revision += 1;
            self.push_undo_entry(UndoEntry {
                label: "Sanitize".to_string(),
                revision_before: rev_before,
                revision_after: self.revision,
                command_count: 1,
                dirty: DirtyRegion::Full,
                delta: UndoDelta::FullDocument(Box::new(snapshot)),
            });
            self.redo_stack.clear();
            self.mark_layout_dirty(DirtyRegion::Full);
        }
        report
    }

    /// Performs deep security sanitization (hidden text, BiDi/ZW, scripts/OLE, orphan BinData).
    pub fn sanitize_deep(&mut self, opts: &DeepSanitizeOptions) -> DeepSanitizeReport {
        let snapshot = self.document.clone();
        let report = security::sanitize_document_deep(&mut self.document, opts);
        if report.modified() {
            let rev_before = self.revision;
            self.revision += 1;
            self.push_undo_entry(UndoEntry {
                label: "DeepSanitize".to_string(),
                revision_before: rev_before,
                revision_after: self.revision,
                command_count: 1,
                dirty: DirtyRegion::Full,
                delta: UndoDelta::FullDocument(Box::new(snapshot)),
            });
            self.redo_stack.clear();
            self.mark_layout_dirty(DirtyRegion::Full);
        }
        report
    }

    // --- Interactive Cursor, Selection & Hit-Testing (powered by paint::TextSourceTable) ---

    /// Returns a revision-cached [`TextSourceTable`] aligning visual runs to logical offsets.
    #[allow(dead_code)]
    pub(crate) fn text_source_table(&self) -> Arc<TextSourceTable> {
        {
            let slot = self
                .text_source_cache
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((rev, existing)) = slot.as_ref()
                && *rev == self.revision
            {
                return Arc::clone(existing);
            }
        }
        let pages = self.layout_pages_shared();
        let built = Arc::new(hit_test::build_text_source_table(&self.document, &pages));
        *self
            .text_source_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some((self.revision, Arc::clone(&built)));
        built
    }

    #[allow(dead_code)]
    pub(crate) fn hit_test_point(&self, page: usize, x: f64, y: f64) -> Option<CaretPos> {
        let table = self.text_source_table();
        hit_test::hit_test_point(&table, page, x, y)
    }

    #[allow(dead_code)]
    pub(crate) fn caret_geometry(&self, pos: CaretPos) -> Option<CaretRect> {
        let table = self.text_source_table();
        hit_test::caret_geometry(&table, pos)
    }

    #[allow(dead_code)]
    pub(crate) fn selection_rects(&self, start: CaretPos, end: CaretPos) -> Vec<SelectionRect> {
        let table = self.text_source_table();
        hit_test::selection_rects(&table, start, end)
    }

    #[allow(dead_code)]
    pub(crate) fn move_word_left(&self, pos: CaretPos) -> CaretPos {
        hit_test::move_word_left(&self.document, pos)
    }

    #[allow(dead_code)]
    pub(crate) fn move_word_right(&self, pos: CaretPos) -> CaretPos {
        hit_test::move_word_right(&self.document, pos)
    }

    #[allow(dead_code)]
    pub(crate) fn select_word(&self, pos: CaretPos) -> TextRange {
        hit_test::select_word(&self.document, pos)
    }

    #[allow(dead_code)]
    pub(crate) fn select_paragraph(&self, pos: CaretPos) -> TextRange {
        hit_test::select_paragraph(&self.document, pos)
    }

    // --- Cost-Based Query Optimizer & Revision-Tracked Inverted Index ---

    /// Returns a shared handle to the up-to-date `DocumentIndex` for the current `revision`,
    /// building or rebuilding it lazily only when the revision has changed.
    pub(crate) fn document_index(&self) -> Arc<DocumentIndex> {
        {
            let slot = self.index_cache.read().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = slot.as_ref()
                && existing.revision == self.revision
            {
                return Arc::clone(existing);
            }
        }
        let built = Arc::new(DocumentIndex::build(&self.document, self.revision));
        *self.index_cache.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&built));
        built
    }

    /// Starts a fluent [`QueryBuilder`] DX chain over this document.
    pub fn query(&self) -> QueryBuilder<'_> {
        QueryBuilder::new(self)
    }

    /// Produces a cost-estimated [`QueryPlan`] for `expr`.
    pub(crate) fn plan_query(&self, expr: &QueryExpr) -> QueryPlan {
        let idx = self.document_index();
        QueryPlanner::new(&idx).plan(expr)
    }

    /// Executes `expr` using the revision-keyed LRU query cache and cost-based planner.
    pub fn run_query(&self, expr: &QueryExpr) -> QueryResult {
        self.run_query_with_options(expr, &QueryOptions::default())
    }

    /// Executes `expr` with default options returning an O(1) shared `Arc<QueryResult>` on cache hit.
    #[allow(dead_code)]
    pub(crate) fn run_query_shared(&self, expr: &QueryExpr) -> Arc<QueryResult> {
        self.run_query_with_options_shared(expr, &QueryOptions::default())
    }

    /// Executes `expr` with BM25 scoring, sorting, and pagination options via the revision-keyed
    /// LRU query cache.
    pub fn run_query_with_options(&self, expr: &QueryExpr, opts: &QueryOptions) -> QueryResult {
        (*self.run_query_with_options_shared(expr, opts)).clone()
    }

    /// Executes `expr` with `opts`, returning an O(1) shared `Arc<QueryResult>` directly from
    /// the revision-keyed LRU query cache on repeated queries (sub-microsecond cache hit).
    pub(crate) fn run_query_with_options_shared(
        &self,
        expr: &QueryExpr,
        opts: &QueryOptions,
    ) -> Arc<QueryResult> {
        if let Some(hit) = self
            .query_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get(self.revision, expr, opts)
        {
            return hit;
        }
        let idx = self.document_index();
        let res = QueryPlanner::new(&idx).run_query_with_options(expr, opts);
        let mut cached_copy = res.clone();
        cached_copy.cache_hit = true;
        cached_copy.elapsed_us = 0;
        self.query_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                self.revision,
                expr.clone(),
                opts.clone(),
                Arc::new(cached_copy),
            );
        Arc::new(res)
    }

    /// Executes `expr` with `opts` and returns BM25-scored [`ScoredSearchHit`]s.
    pub fn run_query_scored(&self, expr: &QueryExpr, opts: &QueryOptions) -> Vec<ScoredSearchHit> {
        self.run_query_with_options_shared(expr, opts)
            .scored_hits
            .clone()
    }

    /// Returns telemetry counters (hits, misses, entries, capacity, revision) for the query cache.
    #[allow(dead_code)]
    pub(crate) fn query_cache_stats(&self) -> QueryCacheStats {
        self.query_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .stats()
    }

    /// Executes `expr` using an unindexed linear scan (useful for equivalence checks & benchmarks).
    #[allow(dead_code)]
    pub(crate) fn run_query_linear(&self, expr: &QueryExpr) -> Vec<SearchHit> {
        query_optimizer::run_linear_scan(&self.document, expr)
    }

    // --- Revision-Keyed Incremental Layout & Paint IR Cache ---

    /// Returns paginated `LayoutPage`s using the revision-keyed layout cache.
    #[allow(dead_code)]
    pub(crate) fn layout_pages(&self) -> Vec<LayoutPage> {
        let arc = self.layout_pages_shared();
        (*arc).clone()
    }

    /// Returns an O(1) shared `Arc<Vec<LayoutPage>>` from the revision-keyed layout cache.
    pub(crate) fn layout_pages_shared(&self) -> Arc<Vec<LayoutPage>> {
        self.layout_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_compute_pages(self.revision, &self.document)
    }

    /// Returns the cached total page count without cloning the page layout vector.
    pub fn page_count(&self) -> usize {
        self.layout_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .page_count(self.revision, &self.document)
    }

    /// Builds or fetches from cache the `PageLayerTree` for `page_index` at the current revision.
    #[allow(dead_code)]
    pub(crate) fn build_page_layer_tree(&self, page_index: usize) -> Option<PageLayerTree> {
        self.build_page_layer_tree_shared(page_index)
            .map(|arc| (*arc).clone())
    }

    /// Returns an O(1) shared `Arc<PageLayerTree>` from the revision-keyed layout cache.
    #[allow(dead_code)]
    pub(crate) fn build_page_layer_tree_shared(
        &self,
        page_index: usize,
    ) -> Option<Arc<PageLayerTree>> {
        self.layout_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_compute_layer_tree(self.revision, &self.document, page_index)
    }

    /// Returns telemetry counters (hits, misses, cached revision) for the internal layout cache.
    #[allow(dead_code)]
    pub(crate) fn layout_cache_stats(&self) -> LayoutCacheStats {
        self.layout_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .stats()
    }

    /// Returns incremental dirty-region re-layout telemetry.
    #[allow(dead_code)]
    pub(crate) fn incremental_layout_stats(&self) -> IncrementalLayoutStats {
        self.layout_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .incremental_stats()
    }

    /// Returns the page indices dirtied by the most recent layout computation.
    pub fn dirty_pages(&self) -> Vec<usize> {
        self.layout_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .dirty_pages()
            .to_vec()
    }

    /// Manually clears the layout cache, inverted index cache, query cache, and text-source cache.
    pub fn invalidate_caches(&self) {
        self.layout_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self.index_cache.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.query_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        *self
            .text_source_cache
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    // --- Export helpers ---

    pub fn export_hwp5(&self) -> Result<Vec<u8>> {
        crate::serializer::serialize_hwp5(&self.document)
    }

    pub fn export_hwpx(&self) -> Result<Vec<u8>> {
        crate::serializer::serialize_hwpx(&self.document)
    }

    pub fn export_hml(&self, allow_lossy: bool) -> Result<String> {
        crate::serializer::serialize_hml(&self.document, allow_lossy)
    }
}

/// Captures a compact single-paragraph delta for edits that mutate only one `Paragraph`
/// (without mutating `DocInfo` or other paragraphs/sections), falling back to a full snapshot.
fn capture_undo_delta(doc: &Document, cmd: &EditCommand) -> UndoDelta {
    let para_loc = match cmd {
        EditCommand::InsertText {
            section, paragraph, ..
        }
        | EditCommand::DeleteText {
            section, paragraph, ..
        }
        | EditCommand::ReplaceText {
            section, paragraph, ..
        }
        | EditCommand::SetCharShape {
            section, paragraph, ..
        }
        | EditCommand::SetParaShape {
            section, paragraph, ..
        }
        | EditCommand::InsertControlCode {
            section, paragraph, ..
        }
        | EditCommand::InsertTableRow {
            section, paragraph, ..
        }
        | EditCommand::DeleteTableRow {
            section, paragraph, ..
        }
        | EditCommand::InsertTableColumn {
            section, paragraph, ..
        }
        | EditCommand::DeleteTableColumn {
            section, paragraph, ..
        }
        | EditCommand::MergeTableCells {
            section, paragraph, ..
        }
        | EditCommand::SplitTableCell {
            section, paragraph, ..
        }
        | EditCommand::SetTableColumnWidths {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellText {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellStyle {
            section, paragraph, ..
        }
        | EditCommand::SetTableCellFormula {
            section, paragraph, ..
        }
        | EditCommand::SetTableProperties {
            section, paragraph, ..
        }
        | EditCommand::UpdatePicture {
            section, paragraph, ..
        }
        | EditCommand::DeletePicture {
            section, paragraph, ..
        }
        | EditCommand::InsertShape {
            section, paragraph, ..
        }
        | EditCommand::UpdateShape {
            section, paragraph, ..
        }
        | EditCommand::DeleteShape {
            section, paragraph, ..
        }
        | EditCommand::InsertTextBox {
            section, paragraph, ..
        }
        | EditCommand::UpdateTextBox {
            section, paragraph, ..
        }
        | EditCommand::DeleteTextBox {
            section, paragraph, ..
        }
        | EditCommand::UpdateEquation {
            section, paragraph, ..
        }
        | EditCommand::DeleteEquation {
            section, paragraph, ..
        }
        | EditCommand::InsertChart {
            section, paragraph, ..
        }
        | EditCommand::UpdateChart {
            section, paragraph, ..
        }
        | EditCommand::DeleteChart {
            section, paragraph, ..
        }
        | EditCommand::InsertFootnote {
            section, paragraph, ..
        }
        | EditCommand::InsertEndnote {
            section, paragraph, ..
        }
        | EditCommand::UpdateNote {
            section, paragraph, ..
        }
        | EditCommand::DeleteNote {
            section, paragraph, ..
        }
        | EditCommand::InsertField {
            section, paragraph, ..
        }
        | EditCommand::InsertHyperlink {
            section, paragraph, ..
        }
        | EditCommand::UpdateHyperlink {
            section, paragraph, ..
        }
        | EditCommand::DeleteHyperlink {
            section, paragraph, ..
        }
        | EditCommand::InsertBookmark {
            section, paragraph, ..
        }
        | EditCommand::InsertMemo {
            section, paragraph, ..
        }
        | EditCommand::UpdateMemo {
            section, paragraph, ..
        }
        | EditCommand::DeleteMemo {
            section, paragraph, ..
        }
        | EditCommand::InsertTrackChange {
            section, paragraph, ..
        } => Some((*section, *paragraph)),
        _ => None,
    };

    if let Some((sec, para)) = para_loc
        && let Some(p) = doc.sections.get(sec).and_then(|s| s.paragraphs.get(para))
    {
        return UndoDelta::Paragraph {
            section: sec,
            paragraph: para,
            saved: p.clone(),
        };
    }
    UndoDelta::FullDocument(Box::new(doc.clone()))
}

fn restore_delta(doc: &mut Document, delta: UndoDelta) {
    match delta {
        UndoDelta::Paragraph {
            section,
            paragraph,
            saved,
        } => {
            if let Some(p) = doc
                .sections
                .get_mut(section)
                .and_then(|s| s.paragraphs.get_mut(paragraph))
            {
                *p = saved;
            }
        }
        UndoDelta::FullDocument(prev) => {
            *doc = *prev;
        }
    }
}

fn swap_delta(doc: &mut Document, delta: &mut UndoDelta) {
    match delta {
        UndoDelta::Paragraph {
            section,
            paragraph,
            saved,
        } => {
            if let Some(p) = doc
                .sections
                .get_mut(*section)
                .and_then(|s| s.paragraphs.get_mut(*paragraph))
            {
                std::mem::swap(p, saved);
            }
        }
        UndoDelta::FullDocument(saved_doc) => {
            std::mem::swap(doc, saved_doc.as_mut());
        }
    }
}

fn command_label(cmd: &EditCommand) -> String {
    match cmd {
        EditCommand::InsertText { .. } => "InsertText",
        EditCommand::DeleteText { .. } => "DeleteText",
        EditCommand::ReplaceText { .. } => "ReplaceText",
        EditCommand::ReplaceAll { .. } => "ReplaceAll",
        EditCommand::InsertParagraph { .. } => "InsertParagraph",
        EditCommand::DeleteParagraph { .. } => "DeleteParagraph",
        EditCommand::SplitParagraph { .. } => "SplitParagraph",
        EditCommand::MergeParagraph { .. } => "MergeParagraph",
        EditCommand::MoveParagraph { .. } => "MoveParagraph",
        EditCommand::IndentParagraph { .. } => "IndentParagraph",
        EditCommand::OutdentParagraph { .. } => "OutdentParagraph",
        EditCommand::SetParagraphAlignment { .. } => "SetParagraphAlignment",
        EditCommand::ToggleList { .. } => "ToggleList",
        EditCommand::InsertControlCode { .. } => "InsertControlCode",
        EditCommand::SplitSection { .. } => "SplitSection",
        EditCommand::MergeSection { .. } => "MergeSection",
        EditCommand::SetCharShape { .. } => "SetCharShape",
        EditCommand::SetParaShape { .. } => "SetParaShape",
        EditCommand::ApplyCharFormat { .. } => "ApplyCharFormat",
        EditCommand::ApplyParaFormat { .. } => "ApplyParaFormat",
        EditCommand::ApplyStyle { .. } => "ApplyStyle",
        EditCommand::CreateStyle { .. } => "CreateStyle",
        EditCommand::InsertTable { .. } => "InsertTable",
        EditCommand::InsertTableRow { .. } => "InsertTableRow",
        EditCommand::DeleteTableRow { .. } => "DeleteTableRow",
        EditCommand::InsertTableColumn { .. } => "InsertTableColumn",
        EditCommand::DeleteTableColumn { .. } => "DeleteTableColumn",
        EditCommand::MergeTableCells { .. } => "MergeTableCells",
        EditCommand::SplitTableCell { .. } => "SplitTableCell",
        EditCommand::SetTableColumnWidths { .. } => "SetTableColumnWidths",
        EditCommand::SetTableCellText { .. } => "SetTableCellText",
        EditCommand::SetTableCellStyle { .. } => "SetTableCellStyle",
        EditCommand::SetTableCellBorder { .. } => "SetTableCellBorder",
        EditCommand::SetTableCellShading { .. } => "SetTableCellShading",
        EditCommand::SetTableCellFormula { .. } => "SetTableCellFormula",
        EditCommand::SetTableProperties { .. } => "SetTableProperties",
        EditCommand::SplitTable { .. } => "SplitTable",
        EditCommand::MergeTableWithNext { .. } => "MergeTableWithNext",
        EditCommand::ImportCsvToTable { .. } => "ImportCsvToTable",
        EditCommand::PutFieldText { .. } => "PutFieldText",
        EditCommand::InsertEquation { .. } => "InsertEquation",
        EditCommand::UpdateEquation { .. } => "UpdateEquation",
        EditCommand::DeleteEquation { .. } => "DeleteEquation",
        EditCommand::RecalculateTables => "RecalculateTables",
        EditCommand::InsertPicture { .. } => "InsertPicture",
        EditCommand::UpdatePicture { .. } => "UpdatePicture",
        EditCommand::DeletePicture { .. } => "DeletePicture",
        EditCommand::InsertShape { .. } => "InsertShape",
        EditCommand::UpdateShape { .. } => "UpdateShape",
        EditCommand::DeleteShape { .. } => "DeleteShape",
        EditCommand::InsertTextBox { .. } => "InsertTextBox",
        EditCommand::UpdateTextBox { .. } => "UpdateTextBox",
        EditCommand::DeleteTextBox { .. } => "DeleteTextBox",
        EditCommand::InsertChart { .. } => "InsertChart",
        EditCommand::UpdateChart { .. } => "UpdateChart",
        EditCommand::DeleteChart { .. } => "DeleteChart",
        EditCommand::InsertFootnote { .. } => "InsertFootnote",
        EditCommand::InsertEndnote { .. } => "InsertEndnote",
        EditCommand::UpdateNote { .. } => "UpdateNote",
        EditCommand::DeleteNote { .. } => "DeleteNote",
        EditCommand::SetHeader { .. } => "SetHeader",
        EditCommand::DeleteHeader { .. } => "DeleteHeader",
        EditCommand::SetFooter { .. } => "SetFooter",
        EditCommand::DeleteFooter { .. } => "DeleteFooter",
        EditCommand::SetPageSetup { .. } => "SetPageSetup",
        EditCommand::InsertField { .. } => "InsertField",
        EditCommand::DeleteField { .. } => "DeleteField",
        EditCommand::FillFields { .. } => "FillFields",
        EditCommand::InsertHyperlink { .. } => "InsertHyperlink",
        EditCommand::UpdateHyperlink { .. } => "UpdateHyperlink",
        EditCommand::DeleteHyperlink { .. } => "DeleteHyperlink",
        EditCommand::InsertBookmark { .. } => "InsertBookmark",
        EditCommand::DeleteBookmark { .. } => "DeleteBookmark",
        EditCommand::InsertMemo { .. } => "InsertMemo",
        EditCommand::UpdateMemo { .. } => "UpdateMemo",
        EditCommand::DeleteMemo { .. } => "DeleteMemo",
        EditCommand::InsertTrackChange { .. } => "InsertTrackChange",
        EditCommand::AcceptTrackChange { .. } => "AcceptTrackChange",
        EditCommand::RejectTrackChange { .. } => "RejectTrackChange",
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        Alignment, BorderLineKind, ChartKind, ChartSeries, HeadingKind, ShapeKind, TextWrapMode,
        UnderlineKind, VerticalAlign,
    };
    use crate::units::ColorRef;

    #[test]
    fn document_core_layout_cache_and_index_invalidate_on_edit_and_undo() {
        let mut core = DocumentBuilder::new()
            .title("Cache Integration Test")
            .paragraph("Initial alpha content")
            .field("owner", "Kim")
            .build_core();

        let p1 = core.layout_pages_shared();
        let p2 = core.layout_pages_shared();
        assert!(Arc::ptr_eq(&p1, &p2));
        assert_eq!(core.layout_cache_stats().page_misses, 1);
        assert_eq!(core.layout_cache_stats().page_hits, 1);

        let t1 = core.build_page_layer_tree_shared(0).unwrap();
        let t2 = core.build_page_layer_tree_shared(0).unwrap();
        assert!(Arc::ptr_eq(&t1, &t2));
        assert_eq!(core.layout_cache_stats().tree_hits, 1);

        let q_alpha = QueryExpr::ExactToken("alpha".to_string());
        let q_omega = QueryExpr::ExactToken("omega".to_string());
        assert_eq!(core.run_query(&q_alpha).hits.len(), 1);
        assert_eq!(core.run_query(&q_omega).hits.len(), 0);

        core.execute(EditCommand::InsertParagraph {
            section: 0,
            index: 1,
            text: "Inserted omega paragraph".to_string(),
        })
        .unwrap();

        let p3 = core.layout_pages_shared();
        assert!(!Arc::ptr_eq(&p1, &p3));
        assert_eq!(
            core.layout_cache_stats().cached_revision,
            Some(core.revision())
        );
        assert_eq!(core.run_query(&q_omega).hits.len(), 1);

        assert!(core.undo());
        assert_eq!(core.run_query(&q_omega).hits.len(), 0);
        assert_eq!(core.run_query(&q_alpha).hits.len(), 1);
    }

    #[test]
    fn document_core_redact_and_sanitize_support_undo_and_invalidate_index() {
        let mut core = DocumentBuilder::new()
            .title("Classified Brief")
            .author("Director Park")
            .paragraph("Token secretkey appears here.")
            .field("contact", "secretkey@example.com")
            .build_core();

        let q_secret = QueryExpr::TextContains("secretkey".to_string());
        assert_eq!(core.run_query(&q_secret).hits.len(), 2);

        let rev0 = core.revision();
        let red = core.redact("secretkey", "[MASKED]");
        assert_eq!(red.occurrences_replaced, 2);
        assert_eq!(core.revision(), rev0 + 1);
        assert_eq!(core.run_query(&q_secret).hits.len(), 0);

        let san = core.sanitize(&SanitizeOptions {
            strip_metadata: true,
            clear_fields: true,
            strip_headers_footers: false,
        });
        assert!(san.modified());
        assert!(core.inspect().author.is_empty());
        assert_eq!(core.get_field_text("contact").as_deref(), Some(""));

        assert!(core.undo());
        assert_eq!(core.inspect().author, "Director Park");
        assert!(core.undo());
        assert_eq!(core.run_query(&q_secret).hits.len(), 2);
    }

    #[test]
    fn transactions_nested_flattening_rollback_and_bounded_delta_undo() {
        let mut core = DocumentBuilder::new().paragraph("Hello").build_core();
        core.set_max_undo_depth(3);
        let rev0 = core.revision();

        // Single-paragraph edit uses compact delta undo
        core.execute(EditCommand::InsertText {
            section: 0,
            paragraph: 0,
            char_offset: 5,
            text: " World".into(),
        })
        .unwrap();
        assert_eq!(core.revision(), rev0 + 1);
        let summary = core.undo_stack_summary();
        assert_eq!(summary.len(), 1);
        assert!(summary[0].is_delta);

        // Nested transactions flatten into a single undo frame + single revision bump
        core.begin_transaction("Outer Batch");
        core.execute(EditCommand::InsertParagraph {
            section: 0,
            index: 1,
            text: "Line 2".into(),
        })
        .unwrap();
        core.begin_transaction("Inner Batch");
        core.execute(EditCommand::InsertParagraph {
            section: 0,
            index: 2,
            text: "Line 3".into(),
        })
        .unwrap();
        assert_eq!(core.transaction_depth(), 2);
        assert!(!core.commit_transaction().unwrap()); // inner commit does not bump revision
        assert_eq!(core.revision(), rev0 + 1);
        assert!(core.commit_transaction().unwrap()); // outer commit bumps revision once
        assert_eq!(core.revision(), rev0 + 2);
        assert_eq!(core.undo_stack_summary().len(), 2);
        assert_eq!(core.undo_stack_summary()[1].label, "Outer Batch");
        assert_eq!(core.undo_stack_summary()[1].command_count, 2);

        // Rollback leaves revision and state untouched
        let rev_before_rb = core.revision();
        core.begin_transaction("Doomed");
        core.execute(EditCommand::InsertText {
            section: 0,
            paragraph: 0,
            char_offset: 0,
            text: "BAD ".into(),
        })
        .unwrap();
        core.rollback_transaction().unwrap();
        assert_eq!(core.revision(), rev_before_rb);
        assert_eq!(
            core.document().sections[0].paragraphs[0].plain_text(),
            "Hello World"
        );

        // Atomic execute_batch rolls back completely on failure
        let err = core.execute_batch(
            "AtomicFail",
            vec![
                EditCommand::InsertText {
                    section: 0,
                    paragraph: 0,
                    char_offset: 0,
                    text: "TEMP ".into(),
                },
                EditCommand::DeleteParagraph {
                    section: 99,
                    index: 0,
                },
            ],
        );
        assert!(err.is_err());
        assert_eq!(core.revision(), rev_before_rb);
        assert_eq!(
            core.document().sections[0].paragraphs[0].plain_text(),
            "Hello World"
        );

        // Undo reverts entire flattened transaction atomically & bumps revision monotonically
        assert!(core.undo());
        assert_eq!(core.revision(), rev_before_rb + 1);
        assert_eq!(core.document().sections[0].paragraphs.len(), 1);
        assert!(core.redo());
        assert_eq!(core.revision(), rev_before_rb + 2);
        assert_eq!(core.document().sections[0].paragraphs.len(), 3);

        // Bounded undo stack enforces max_undo_depth = 3
        for idx in 0..5 {
            core.execute(EditCommand::InsertText {
                section: 0,
                paragraph: 0,
                char_offset: 0,
                text: format!("{idx}"),
            })
            .unwrap();
        }
        assert_eq!(core.undo_stack_summary().len(), 3);
    }

    #[test]
    fn rich_edit_commands_cover_paragraphs_styles_tables_objects_and_track_changes() {
        let mut core = DocumentBuilder::new()
            .paragraph("Hello beautiful world")
            .build_core();

        // Char-range formatting (splits run cleanly)
        core.execute(EditCommand::ApplyCharFormat {
            section: 0,
            paragraph: 0,
            start_char: 6,
            end_char: 15,
            mods: CharFormatMods {
                bold: Some(true),
                italic: Some(true),
                underline: Some(UnderlineKind::Bottom),
                strikeout: Some(true),
                font_name: Some("함초롬돋움".into()),
                font_size_pt: Some(14.0),
                text_color: Some(ColorRef::rgb(200, 0, 0)),
                ..CharFormatMods::default()
            },
        })
        .unwrap();
        assert_eq!(core.document().sections[0].paragraphs[0].runs.len(), 3);
        let mid_cs = core
            .document()
            .doc_info
            .char_shape(core.document().sections[0].paragraphs[0].runs[1].char_shape_id);
        assert!(mid_cs.bold && mid_cs.italic && mid_cs.strikeout);

        // Split, move, indent, outdent, alignment, list-toggle, merge
        core.execute(EditCommand::SplitParagraph {
            section: 0,
            paragraph: 0,
            char_offset: 6,
        })
        .unwrap();
        assert_eq!(core.document().sections[0].paragraphs.len(), 2);
        core.execute(EditCommand::MoveParagraph {
            section: 0,
            from: 1,
            to: 0,
        })
        .unwrap();
        core.execute(EditCommand::IndentParagraph {
            section: 0,
            paragraph: 0,
            delta_hu: 1000,
        })
        .unwrap();
        core.execute(EditCommand::OutdentParagraph {
            section: 0,
            paragraph: 0,
            delta_hu: 400,
        })
        .unwrap();
        core.execute(EditCommand::SetParagraphAlignment {
            section: 0,
            paragraph: 0,
            alignment: Alignment::Center,
        })
        .unwrap();
        core.execute(EditCommand::ToggleList {
            section: 0,
            paragraph: 0,
            kind: HeadingKind::Bullet,
            heading_id: 0,
            level: 0,
        })
        .unwrap();
        core.execute(EditCommand::MergeParagraph {
            section: 0,
            paragraph: 0,
        })
        .unwrap();
        assert_eq!(core.document().sections[0].paragraphs.len(), 1);

        // Create & apply style
        core.execute(EditCommand::CreateStyle {
            name: "강조".into(),
            english_name: "Emphasis".into(),
            para_shape_id: 0,
            char_shape_id: 0,
        })
        .unwrap();
        core.execute(EditCommand::ApplyStyle {
            section: 0,
            paragraph: 0,
            style_id: 1,
        })
        .unwrap();

        // Table creation + column insert/delete + merge/split + widths + style/border/shading + formula
        core.execute(EditCommand::InsertTable {
            section: 0,
            paragraph_index: 1,
            rows: 3,
            cols: 2,
        })
        .unwrap();
        core.execute(EditCommand::InsertTableColumn {
            section: 0,
            paragraph: 1,
            table_index: 0,
            at_col: 2,
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellText {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 0,
            col: 0,
            text: "10".into(),
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellText {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 1,
            col: 0,
            text: "20".into(),
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellFormula {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 2,
            col: 0,
            formula: Some("=SUM(ABOVE)".into()),
        })
        .unwrap();
        assert_eq!(
            core.document().sections[0].paragraphs[1]
                .tables()
                .next()
                .unwrap()
                .cell(2, 0)
                .unwrap()
                .plain_text(),
            "30"
        );
        core.execute(EditCommand::MergeTableCells {
            section: 0,
            paragraph: 1,
            table_index: 0,
            r1: 0,
            c1: 1,
            r2: 0,
            c2: 2,
        })
        .unwrap();
        core.execute(EditCommand::SplitTableCell {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 0,
            col: 1,
            split_rows: 1,
            split_cols: 1,
        })
        .unwrap();
        core.execute(EditCommand::SetTableColumnWidths {
            section: 0,
            paragraph: 1,
            table_index: 0,
            widths_hu: vec![10000, 10000, 10000],
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellStyle {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 0,
            col: 0,
            vertical_align: Some(VerticalAlign::Top),
            is_header: Some(true),
            margin_mm: Some(2.0),
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellBorder {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 0,
            col: 0,
            border_kind: BorderLineKind::DoubleSlim,
            width_mm: 0.4,
            color: ColorRef::rgb(0, 0, 128),
        })
        .unwrap();
        core.execute(EditCommand::SetTableCellShading {
            section: 0,
            paragraph: 1,
            table_index: 0,
            row: 0,
            col: 0,
            background_color: Some(ColorRef::rgb(230, 240, 255)),
        })
        .unwrap();
        core.execute(EditCommand::DeleteTableColumn {
            section: 0,
            paragraph: 1,
            table_index: 0,
            col: 2,
        })
        .unwrap();

        // Objects: Picture, Shape, TextBox, Equation, Chart, Footnote, Endnote, Header, Footer,
        // Hyperlink, Bookmark, Memo, Field, TrackChange
        core.execute(EditCommand::InsertPicture {
            section: 0,
            paragraph: 0,
            bytes: vec![0x89, b'P', b'N', b'G'],
            ext: "png".into(),
            width_mm: 40.0,
            height_mm: 30.0,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: "logo".into(),
        })
        .unwrap();
        core.execute(EditCommand::UpdatePicture {
            section: 0,
            paragraph: 0,
            control_index: 0,
            width_mm: Some(50.0),
            height_mm: None,
            wrap_mode: None,
            alt_text: Some("updated logo".into()),
        })
        .unwrap();
        core.execute(EditCommand::InsertShape {
            section: 0,
            paragraph: 0,
            kind: ShapeKind::Rectangle,
            width_mm: 30.0,
            height_mm: 15.0,
            stroke_color: ColorRef::BLACK,
            fill_color: Some(ColorRef::rgb(240, 240, 240)),
            text: Some("Box".into()),
        })
        .unwrap();
        core.execute(EditCommand::InsertTextBox {
            section: 0,
            paragraph: 0,
            width_mm: 60.0,
            height_mm: 20.0,
            border_fill_id: 1,
            text: "Callout".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertChart {
            section: 0,
            paragraph: 0,
            title: "Sales".into(),
            kind: ChartKind::Column,
            categories: vec!["Q1".into()],
            series: vec![ChartSeries {
                name: "S1".into(),
                values: vec![10.0],
                color: None,
            }],
            width_mm: 100.0,
            height_mm: 60.0,
        })
        .unwrap();
        core.execute(EditCommand::InsertFootnote {
            section: 0,
            paragraph: 0,
            text: "FN 1".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertEndnote {
            section: 0,
            paragraph: 0,
            text: "EN 1".into(),
        })
        .unwrap();
        core.execute(EditCommand::SetHeader {
            section: 0,
            target: crate::model::ApplyPageTarget::Both,
            text: "Top".into(),
        })
        .unwrap();
        core.execute(EditCommand::SetFooter {
            section: 0,
            target: crate::model::ApplyPageTarget::Both,
            text: "Bottom".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertHyperlink {
            section: 0,
            paragraph: 0,
            url: "https://example.org".into(),
            display_text: "Site".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertBookmark {
            section: 0,
            paragraph: 0,
            name: "bm1".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertMemo {
            section: 0,
            paragraph: 0,
            author: "Kim".into(),
            text: "Review this".into(),
        })
        .unwrap();

        // Track changes: insert + delete -> accept insert, reject delete -> both stay in text!
        core.execute(EditCommand::InsertTrackChange {
            section: 0,
            paragraph: 0,
            id: 1,
            op: TrackChangeOp::Insert,
            author: "Kim".into(),
            text: " [ADDED]".into(),
        })
        .unwrap();
        core.execute(EditCommand::InsertTrackChange {
            section: 0,
            paragraph: 0,
            id: 2,
            op: TrackChangeOp::Delete,
            author: "Kim".into(),
            text: " [KEPT]".into(),
        })
        .unwrap();
        core.execute(EditCommand::AcceptTrackChange { id: Some(1) })
            .unwrap();
        core.execute(EditCommand::RejectTrackChange { id: Some(2) })
            .unwrap();
        let final_txt = core.document().sections[0].paragraphs[0].plain_text();
        assert!(final_txt.contains("[ADDED]"));
        assert!(final_txt.contains("[KEPT]"));
    }
}

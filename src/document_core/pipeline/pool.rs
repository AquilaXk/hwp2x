//! Lock-free `AtomicUsize` LPT (Longest-Processing-Time-First) work-stealing batch processor.
//!
//! Executes a [`DocumentPipeline`] (or [`PipelineDag`]) across arbitrarily many documents with:
//! - **LPT Scheduling**: sorts work items by descending estimated processing weight so heavy
//!   documents launch first, minimizing multi-core tail latency.
//! - **Lock-Free `AtomicUsize` Dynamic Work-Stealing**: workers claim the next LPT-ranked job
//!   via `AtomicUsize::fetch_add(1, Ordering::AcqRel)` with zero dispatch locks and zero
//!   head-of-line blocking.
//! - **Native Multi-Thread + Transparent WASM Fallback**: uses `std::thread::scope` on native
//!   targets and falls back seamlessly to deterministic sequential execution on `wasm32`.
//! - **Cooperative `AtomicBool` Cancellation & Progress Telemetry**: honors cancellation tokens
//!   cleanly between jobs and invokes user-supplied progress callbacks lock-free.

use crate::document_core::pipeline::cache::{
    DEFAULT_STAGE_CACHE_MAX_BYTES, StageCache, StageCacheStats,
};
use crate::document_core::pipeline::dag::{DagExecutionResult, PipelineDag};
use crate::document_core::pipeline::stages::{
    DocumentPipeline, ErrorMode, PipelineInput, PipelineOutput, Stopwatch,
};
use crate::model::Document;
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A single unit of work submitted to [`run_batch_pipeline`].
#[derive(Debug, Clone)]
pub struct BatchItem {
    pub id: String,
    pub input: PipelineInput,
    /// Optional explicit processing cost weight for LPT ordering.
    /// When `None`, estimated automatically from [`PipelineInput::estimated_work_units`].
    pub estimated_cost: Option<usize>,
}

impl BatchItem {
    /// Creates a [`BatchItem`] from raw encoded bytes (`HWP 5.0`, `HWP 3.x`, `HWPX`, `HML`).
    pub fn from_bytes(id: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        let id = id.into();
        let input = PipelineInput::from_bytes(bytes).with_name(id.clone());
        Self {
            id,
            input,
            estimated_cost: None,
        }
    }

    /// Creates a [`BatchItem`] from an already-parsed canonical [`Document`].
    pub fn from_document(id: impl Into<String>, document: Document) -> Self {
        let id = id.into();
        let input = PipelineInput::from_document(document).with_name(id.clone());
        Self {
            id,
            input,
            estimated_cost: None,
        }
    }

    /// Creates a [`BatchItem`] from an arbitrary [`PipelineInput`].
    pub fn new(id: impl Into<String>, input: PipelineInput) -> Self {
        Self {
            id: id.into(),
            input,
            estimated_cost: None,
        }
    }

    /// Sets an explicit processing cost estimate for LPT scheduling.
    pub fn with_estimated_cost(mut self, cost: usize) -> Self {
        self.estimated_cost = Some(cost);
        self
    }

    /// Returns the effective LPT scheduling weight for this item.
    pub fn effective_cost(&self) -> usize {
        self.estimated_cost
            .unwrap_or_else(|| self.input.estimated_work_units())
    }
}

/// Configuration for [`run_batch_pipeline`] and [`run_batch_dag`].
#[derive(Debug, Clone)]
pub struct BatchConfig {
    /// Worker thread count (`0` = auto-detect via `std::thread::available_parallelism` on native,
    /// always `1` on `wasm32`).
    pub worker_threads: usize,
    /// Sort items by descending estimated processing time before dispatch (LPT).
    pub use_lpt_scheduling: bool,
    /// When `true` and no external [`StageCache`] is passed, allocate a shared batch-scoped
    /// [`StageCache`] with [`Self::cache_max_bytes`].
    pub enable_cache: bool,
    /// Memory ceiling for the auto-allocated batch-scoped [`StageCache`].
    pub cache_max_bytes: usize,
    /// Optional cooperative cancellation flag (`true` requests cancellation of pending jobs).
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

impl Default for BatchConfig {
    fn default() -> Self {
        Self {
            worker_threads: 0,
            use_lpt_scheduling: true,
            enable_cache: true,
            cache_max_bytes: DEFAULT_STAGE_CACHE_MAX_BYTES,
            cancel_flag: None,
        }
    }
}

impl BatchConfig {
    /// Creates a default [`BatchConfig`] (auto-detected threads, LPT on, 64 MiB shared cache).
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures worker thread count (`0` = auto-detect).
    pub fn with_worker_threads(mut self, threads: usize) -> Self {
        self.worker_threads = threads;
        self
    }

    /// Enables or disables LPT (Longest-Processing-Time-First) scheduling.
    pub fn with_lpt_scheduling(mut self, enabled: bool) -> Self {
        self.use_lpt_scheduling = enabled;
        self
    }

    /// Enables or disables the automatic batch-scoped [`StageCache`].
    pub fn with_cache(mut self, enabled: bool) -> Self {
        self.enable_cache = enabled;
        self
    }

    /// Sets the memory ceiling for the automatic batch-scoped [`StageCache`].
    pub fn with_cache_max_bytes(mut self, max_bytes: usize) -> Self {
        self.cache_max_bytes = max_bytes;
        self
    }

    /// Attaches a cooperative [`AtomicBool`] cancellation token.
    pub fn with_cancel_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancel_flag = Some(flag);
        self
    }

    fn effective_workers(&self, item_count: usize) -> usize {
        if item_count == 0 {
            return 0;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let requested = if self.worker_threads == 0 {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
            } else {
                self.worker_threads
            };
            requested.clamp(1, item_count)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = self.worker_threads;
            1
        }
    }
}

/// Execution outcome of an individual [`BatchItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchItemStatus {
    Succeeded,
    Failed,
    Cancelled,
}

/// Real-time progress snapshot delivered to the progress callback after each completed item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchProgress {
    pub completed: usize,
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub last_item_id: String,
    pub last_status: BatchItemStatus,
}

/// Per-item outcome inside [`BatchReport`].
#[derive(Debug, Clone)]
pub struct BatchItemResult {
    pub id: String,
    pub original_index: usize,
    pub scheduled_rank: usize,
    pub worker_id: usize,
    pub status: BatchItemStatus,
    pub output: Option<PipelineOutput>,
    pub error: Option<String>,
    pub elapsed_us: u64,
}

/// Aggregated batch execution report returned by [`run_batch_pipeline`].
#[derive(Debug, Clone)]
pub struct BatchReport {
    /// Per-item results restored to their original submission order.
    pub items: Vec<BatchItemResult>,
    /// Item IDs in the exact LPT dispatch order computed prior to execution.
    pub scheduled_order: Vec<String>,
    pub total_items: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub was_cancelled: bool,
    pub worker_count: usize,
    pub total_elapsed_us: u64,
    pub cache_stats: Option<StageCacheStats>,
}

/// Per-item outcome inside [`BatchDagReport`].
#[derive(Debug, Clone)]
pub struct BatchDagItemResult {
    pub id: String,
    pub original_index: usize,
    pub scheduled_rank: usize,
    pub worker_id: usize,
    pub status: BatchItemStatus,
    pub result: Option<DagExecutionResult>,
    pub error: Option<String>,
    pub elapsed_us: u64,
}

/// Aggregated batch DAG execution report returned by [`run_batch_dag`].
#[derive(Debug, Clone)]
pub struct BatchDagReport {
    pub items: Vec<BatchDagItemResult>,
    pub scheduled_order: Vec<String>,
    pub total_items: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub was_cancelled: bool,
    pub worker_count: usize,
    pub total_elapsed_us: u64,
    pub cache_stats: Option<StageCacheStats>,
}

struct ScheduledEntry {
    original_index: usize,
    scheduled_rank: usize,
    item: BatchItem,
}

fn build_lpt_schedule(items: Vec<BatchItem>, use_lpt: bool) -> (Vec<ScheduledEntry>, Vec<String>) {
    let mut indexed: Vec<(usize, usize, BatchItem)> = items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let cost = item.effective_cost();
            (idx, cost, item)
        })
        .collect();

    if use_lpt {
        // Longest-Processing-Time-First with deterministic tie-breaking by original index.
        indexed.sort_by_key(|(idx, cost, _)| (Reverse(*cost), *idx));
    }

    let scheduled_order: Vec<String> = indexed.iter().map(|(_, _, it)| it.id.clone()).collect();
    let entries: Vec<ScheduledEntry> = indexed
        .into_iter()
        .enumerate()
        .map(|(rank, (orig_idx, _, item))| ScheduledEntry {
            original_index: orig_idx,
            scheduled_rank: rank,
            item,
        })
        .collect();
    (entries, scheduled_order)
}

/// Shared lock-free progress and cancellation tracker across all worker threads.
struct SharedProgress<'a, F: Fn(&BatchProgress) + Send + Sync> {
    total: usize,
    completed: AtomicUsize,
    succeeded: AtomicUsize,
    failed: AtomicUsize,
    cancelled: AtomicUsize,
    cancel_flag: Option<&'a AtomicBool>,
    on_progress: &'a F,
}

impl<'a, F: Fn(&BatchProgress) + Send + Sync> SharedProgress<'a, F> {
    fn is_cancelled(&self) -> bool {
        self.cancel_flag
            .map(|f| f.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    fn record(&self, item_id: &str, status: BatchItemStatus) {
        let completed = self.completed.fetch_add(1, Ordering::AcqRel) + 1;
        let (succeeded, failed, cancelled) = match status {
            BatchItemStatus::Succeeded => (
                self.succeeded.fetch_add(1, Ordering::AcqRel) + 1,
                self.failed.load(Ordering::Acquire),
                self.cancelled.load(Ordering::Acquire),
            ),
            BatchItemStatus::Failed => (
                self.succeeded.load(Ordering::Acquire),
                self.failed.fetch_add(1, Ordering::AcqRel) + 1,
                self.cancelled.load(Ordering::Acquire),
            ),
            BatchItemStatus::Cancelled => (
                self.succeeded.load(Ordering::Acquire),
                self.failed.load(Ordering::Acquire),
                self.cancelled.fetch_add(1, Ordering::AcqRel) + 1,
            ),
        };
        (self.on_progress)(&BatchProgress {
            completed,
            total: self.total,
            succeeded,
            failed,
            cancelled,
            last_item_id: item_id.to_string(),
            last_status: status,
        });
    }
}

/// Runs `pipeline` across `items` using lock-free `AtomicUsize` LPT work-stealing.
pub fn run_batch_pipeline(
    pipeline: &DocumentPipeline,
    items: Vec<BatchItem>,
    config: &BatchConfig,
) -> BatchReport {
    run_batch_pipeline_with_progress(pipeline, items, config, None, |_| {})
}

/// Runs `pipeline` across `items` with an explicit shared [`StageCache`].
pub fn run_batch_pipeline_with_cache(
    pipeline: &DocumentPipeline,
    items: Vec<BatchItem>,
    config: &BatchConfig,
    cache: Option<&StageCache>,
) -> BatchReport {
    run_batch_pipeline_with_progress(pipeline, items, config, cache, |_| {})
}

/// Runs `pipeline` across `items` with an optional shared [`StageCache`] and a real-time
/// progress callback invoked after each completed or cancelled item.
pub fn run_batch_pipeline_with_progress<F>(
    pipeline: &DocumentPipeline,
    items: Vec<BatchItem>,
    config: &BatchConfig,
    external_cache: Option<&StageCache>,
    on_progress: F,
) -> BatchReport
where
    F: Fn(&BatchProgress) + Send + Sync,
{
    let total_sw = Stopwatch::start();
    let total_items = items.len();
    let owned_cache = if external_cache.is_none() && config.enable_cache {
        Some(StageCache::with_max_bytes(config.cache_max_bytes))
    } else {
        None
    };
    let active_cache = external_cache.or(owned_cache.as_ref());

    if total_items == 0 {
        return BatchReport {
            items: Vec::new(),
            scheduled_order: Vec::new(),
            total_items: 0,
            succeeded: 0,
            failed: 0,
            cancelled: 0,
            was_cancelled: config
                .cancel_flag
                .as_ref()
                .map(|f| f.load(Ordering::Acquire))
                .unwrap_or(false),
            worker_count: 0,
            total_elapsed_us: total_sw.elapsed_us(),
            cache_stats: active_cache.map(StageCache::stats),
        };
    }

    let (schedule, scheduled_order) = build_lpt_schedule(items, config.use_lpt_scheduling);
    let worker_count = config.effective_workers(total_items);
    let next_idx = AtomicUsize::new(0);
    let progress = SharedProgress {
        total: total_items,
        completed: AtomicUsize::new(0),
        succeeded: AtomicUsize::new(0),
        failed: AtomicUsize::new(0),
        cancelled: AtomicUsize::new(0),
        cancel_flag: config.cancel_flag.as_deref(),
        on_progress: &on_progress,
    };

    let mut results = execute_batch_schedule(
        &schedule,
        worker_count,
        &next_idx,
        &progress,
        |entry, worker_id| run_one_pipeline_item(pipeline, entry, worker_id, active_cache),
        |entry, worker_id| BatchItemResult {
            id: entry.item.id.clone(),
            original_index: entry.original_index,
            scheduled_rank: entry.scheduled_rank,
            worker_id,
            status: BatchItemStatus::Cancelled,
            output: None,
            error: Some("Cancelled before execution".to_string()),
            elapsed_us: 0,
        },
        |res| res.status,
    );

    results.sort_by_key(|r| r.original_index);
    let succeeded = progress.succeeded.load(Ordering::Acquire);
    let failed = progress.failed.load(Ordering::Acquire);
    let cancelled = progress.cancelled.load(Ordering::Acquire);
    let was_cancelled = progress.is_cancelled() || cancelled > 0;

    BatchReport {
        items: results,
        scheduled_order,
        total_items,
        succeeded,
        failed,
        cancelled,
        was_cancelled,
        worker_count,
        total_elapsed_us: total_sw.elapsed_us(),
        cache_stats: active_cache.map(StageCache::stats),
    }
}

/// Runs a [`PipelineDag`] across a batch of `items` using the same lock-free `AtomicUsize`
/// LPT work-stealing engine, cooperative cancellation, shared [`StageCache`], and progress callback.
pub fn run_batch_dag<F>(
    dag: &PipelineDag,
    items: Vec<BatchItem>,
    config: &BatchConfig,
    external_cache: Option<&StageCache>,
    on_progress: F,
) -> BatchDagReport
where
    F: Fn(&BatchProgress) + Send + Sync,
{
    let total_sw = Stopwatch::start();
    let total_items = items.len();
    let owned_cache = if external_cache.is_none() && config.enable_cache {
        Some(StageCache::with_max_bytes(config.cache_max_bytes))
    } else {
        None
    };
    let active_cache = external_cache.or(owned_cache.as_ref());

    if total_items == 0 {
        return BatchDagReport {
            items: Vec::new(),
            scheduled_order: Vec::new(),
            total_items: 0,
            succeeded: 0,
            failed: 0,
            cancelled: 0,
            was_cancelled: config
                .cancel_flag
                .as_ref()
                .map(|f| f.load(Ordering::Acquire))
                .unwrap_or(false),
            worker_count: 0,
            total_elapsed_us: total_sw.elapsed_us(),
            cache_stats: active_cache.map(StageCache::stats),
        };
    }

    let (schedule, scheduled_order) = build_lpt_schedule(items, config.use_lpt_scheduling);
    let worker_count = config.effective_workers(total_items);
    let next_idx = AtomicUsize::new(0);
    let progress = SharedProgress {
        total: total_items,
        completed: AtomicUsize::new(0),
        succeeded: AtomicUsize::new(0),
        failed: AtomicUsize::new(0),
        cancelled: AtomicUsize::new(0),
        cancel_flag: config.cancel_flag.as_deref(),
        on_progress: &on_progress,
    };

    let mut results = execute_batch_schedule(
        &schedule,
        worker_count,
        &next_idx,
        &progress,
        |entry, worker_id| run_one_dag_item(dag, entry, worker_id, active_cache),
        |entry, worker_id| BatchDagItemResult {
            id: entry.item.id.clone(),
            original_index: entry.original_index,
            scheduled_rank: entry.scheduled_rank,
            worker_id,
            status: BatchItemStatus::Cancelled,
            result: None,
            error: Some("Cancelled before execution".to_string()),
            elapsed_us: 0,
        },
        |res| res.status,
    );

    results.sort_by_key(|r| r.original_index);
    let succeeded = progress.succeeded.load(Ordering::Acquire);
    let failed = progress.failed.load(Ordering::Acquire);
    let cancelled = progress.cancelled.load(Ordering::Acquire);
    let was_cancelled = progress.is_cancelled() || cancelled > 0;

    BatchDagReport {
        items: results,
        scheduled_order,
        total_items,
        succeeded,
        failed,
        cancelled,
        was_cancelled,
        worker_count,
        total_elapsed_us: total_sw.elapsed_us(),
        cache_stats: active_cache.map(StageCache::stats),
    }
}

fn run_one_pipeline_item(
    pipeline: &DocumentPipeline,
    entry: &ScheduledEntry,
    worker_id: usize,
    cache: Option<&StageCache>,
) -> BatchItemResult {
    let sw = Stopwatch::start();
    let out = pipeline.run_detailed(entry.item.input.clone(), cache);
    let elapsed_us = sw.elapsed_us();
    let (status, error) = if out.is_ok() {
        (BatchItemStatus::Succeeded, None)
    } else if pipeline.config().error_mode == ErrorMode::FailFast {
        let msg = out
            .errors
            .first()
            .map(|e| format!("{}: {}", e.stage_name, e.message))
            .unwrap_or_else(|| "Stage execution failed".to_string());
        (BatchItemStatus::Failed, Some(msg))
    } else {
        let joined = out
            .errors
            .iter()
            .map(|e| format!("{}: {}", e.stage_name, e.message))
            .collect::<Vec<_>>()
            .join("; ");
        (BatchItemStatus::Failed, Some(joined))
    };

    BatchItemResult {
        id: entry.item.id.clone(),
        original_index: entry.original_index,
        scheduled_rank: entry.scheduled_rank,
        worker_id,
        status,
        output: Some(out),
        error,
        elapsed_us,
    }
}

fn run_one_dag_item(
    dag: &PipelineDag,
    entry: &ScheduledEntry,
    worker_id: usize,
    cache: Option<&StageCache>,
) -> BatchDagItemResult {
    let sw = Stopwatch::start();
    let exec = match cache {
        Some(c) => dag.execute_with_cache(entry.item.input.clone(), c),
        None => dag.execute(entry.item.input.clone()),
    };
    let elapsed_us = sw.elapsed_us();

    match exec {
        Ok(res) if res.is_ok() => BatchDagItemResult {
            id: entry.item.id.clone(),
            original_index: entry.original_index,
            scheduled_rank: entry.scheduled_rank,
            worker_id,
            status: BatchItemStatus::Succeeded,
            result: Some(res),
            error: None,
            elapsed_us,
        },
        Ok(res) => {
            let msg = res
                .errors
                .iter()
                .map(|e| format!("{}: {}", e.stage_name, e.message))
                .collect::<Vec<_>>()
                .join("; ");
            BatchDagItemResult {
                id: entry.item.id.clone(),
                original_index: entry.original_index,
                scheduled_rank: entry.scheduled_rank,
                worker_id,
                status: BatchItemStatus::Failed,
                result: Some(res),
                error: Some(msg),
                elapsed_us,
            }
        }
        Err(err) => BatchDagItemResult {
            id: entry.item.id.clone(),
            original_index: entry.original_index,
            scheduled_rank: entry.scheduled_rank,
            worker_id,
            status: BatchItemStatus::Failed,
            result: None,
            error: Some(err.to_string()),
            elapsed_us,
        },
    }
}

fn execute_batch_schedule<R, FProg, FRun, FCancel, FStatus>(
    schedule: &[ScheduledEntry],
    worker_count: usize,
    next_idx: &AtomicUsize,
    progress: &SharedProgress<'_, FProg>,
    run_entry: FRun,
    cancel_entry: FCancel,
    status_of: FStatus,
) -> Vec<R>
where
    R: Send,
    FProg: Fn(&BatchProgress) + Send + Sync,
    FRun: Fn(&ScheduledEntry, usize) -> R + Sync,
    FCancel: Fn(&ScheduledEntry, usize) -> R + Sync,
    FStatus: Fn(&R) -> BatchItemStatus + Sync,
{
    let total = schedule.len();

    #[cfg(not(target_arch = "wasm32"))]
    {
        if worker_count > 1 {
            let run_ref = &run_entry;
            let cancel_ref = &cancel_entry;
            let status_ref = &status_of;
            let mut all_results = Vec::with_capacity(total);

            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(worker_count);
                for worker_id in 0..worker_count {
                    handles.push(scope.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next_idx.fetch_add(1, Ordering::AcqRel);
                            if idx >= total {
                                break;
                            }
                            let entry = &schedule[idx];
                            let res = if progress.is_cancelled() {
                                cancel_ref(entry, worker_id)
                            } else {
                                run_ref(entry, worker_id)
                            };
                            let st = status_ref(&res);
                            progress.record(&entry.item.id, st);
                            local.push(res);
                        }
                        local
                    }));
                }

                for handle in handles {
                    if let Ok(local) = handle.join() {
                        all_results.extend(local);
                    }
                }
            });

            return all_results;
        }
    }

    // Sequential path (used on wasm32 or when worker_count == 1).
    let _ = worker_count;
    let mut results = Vec::with_capacity(total);
    loop {
        let idx = next_idx.fetch_add(1, Ordering::AcqRel);
        if idx >= total {
            break;
        }
        let entry = &schedule[idx];
        let res = if progress.is_cancelled() {
            cancel_entry(entry, 0)
        } else {
            run_entry(entry, 0)
        };
        let st = status_of(&res);
        progress.record(&entry.item.id, st);
        results.push(res);
    }
    results
}

//! Declarative multi-stage document pipeline, topological stage DAG, lock-free LPT
//! work-stealing batch processor, and content-addressed SHA-256 stage cache (Wave 17).
//!
//! Modularized into:
//! - [`stages`]: Composable DX [`DocumentPipeline`] builder supporting declarative stage
//!   chains (`Parse`, `NormalizeQuirks`, `BindTemplate`, `RunScript`, `RecalcFormulas`,
//!   `AutoFix`, `Validate`, `ScanThreats`, `RedactPii`, `Sanitize`, `Watermark`,
//!   `Export`, `ExportPdf`, `ExportPng`, `ExportSvg`, `ExportRagJsonl`) with
//!   [`ErrorMode::FailFast`] and [`ErrorMode::CollectAll`] error semantics.
//! - [`dag`]: Topological Stage Dependency DAG ([`PipelineDag`]) supporting parallel
//!   fan-out (e.g. parse once → branch in parallel to PDF + HWPX + RAG JSONL + Validation),
//!   deterministic Kahn cycle detection, and execution plan [`DagPlan::explain`].
//! - [`pool`]: Lock-free `AtomicUsize` LPT (Longest-Processing-Time-First) work-stealing
//!   batch processor ([`run_batch_pipeline`], [`run_batch_dag`]) with native multi-thread
//!   `std::thread::scope`, transparent `wasm32` sequential fallback, `AtomicBool` cooperative
//!   cancellation, and real-time progress callbacks.
//! - [`cache`]: Content-addressed SHA-256 stage artifact cache ([`StageCache`]) with a
//!   strictly bounded LRU memory ceiling preventing redundant re-parsing/re-rendering across
//!   batch jobs and DAG branches.
//!
//! 100% pure-Rust, zero `unsafe`, and 100% WASM-safe.

pub mod cache;
pub mod dag;
pub mod pool;
pub mod stages;

#[cfg(test)]
mod tests;

pub use cache::{
    CachedPayload, DEFAULT_STAGE_CACHE_MAX_BYTES, DEFAULT_STAGE_CACHE_MAX_ENTRIES, StageCache,
    StageCacheKey, StageCacheStats, hash_bytes, hash_document,
};
pub use dag::{
    DagError, DagExecutionResult, DagNodeResult, DagNodeSummary, DagPlan, DagWave, PipelineDag,
};
pub use pool::{
    BatchConfig, BatchDagItemResult, BatchDagReport, BatchItem, BatchItemResult, BatchItemStatus,
    BatchProgress, BatchReport, run_batch_dag, run_batch_pipeline, run_batch_pipeline_with_cache,
    run_batch_pipeline_with_progress,
};
pub use stages::{
    DEFAULT_PII_REPLACEMENT, DocumentPipeline, ErrorMode, PipelineConfig, PipelineInput,
    PipelineOutput, PipelineStage, StageArtifact, StageError, StageStatus, StageTelemetry,
};

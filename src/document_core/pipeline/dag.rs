//! Topological Stage Dependency DAG (`PipelineDag`) with parallel fan-out,
//! deterministic cycle detection, and execution plan explanation.
//!
//! Enables "parse once, branch in parallel" workflows (e.g. `parse -> {pdf, hwpx, rag_jsonl,
//! validate}`) with native `std::thread::scope` wave parallelism and transparent
//! sequential fallback on `wasm32`.

use crate::document_core::pipeline::cache::StageCache;
use crate::document_core::pipeline::stages::{
    ErrorMode, PipelineConfig, PipelineInput, PipelineStage, PipelineState, StageArtifact,
    StageError, StageExecOutcome, StageStatus, Stopwatch, execute_single_stage,
};
use crate::error::Hwp2xError;
use crate::model::Document;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Structured error produced while building, validating, or planning a [`PipelineDag`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum DagError {
    #[error("DAG node '{id}' already exists")]
    DuplicateNode { id: String },

    #[error("DAG references unknown node '{id}'")]
    UnknownNode { id: String },

    #[error("DAG contains a dependency cycle: {}", cycle.join(" -> "))]
    CycleDetected { cycle: Vec<String> },

    #[error("DAG execution failed at node '{node_id}' ({stage_name}): {message}")]
    ExecutionFailed {
        node_id: String,
        stage_name: String,
        message: String,
    },
}

impl From<DagError> for Hwp2xError {
    fn from(err: DagError) -> Self {
        Hwp2xError::Command(err.to_string())
    }
}

/// Summary descriptor for a single node inside a planned [`DagPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagNodeSummary {
    pub id: String,
    pub stage_name: String,
    pub is_mutating: bool,
    pub dependencies: Vec<String>,
    pub dependents: Vec<String>,
    pub wave_index: usize,
}

/// A single parallelizable topological execution wave (all nodes in a wave have their
/// upstream dependencies satisfied by earlier waves).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagWave {
    pub index: usize,
    pub node_ids: Vec<String>,
}

/// Validated, topologically sorted execution plan produced by [`PipelineDag::plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagPlan {
    pub topological_order: Vec<String>,
    pub waves: Vec<DagWave>,
    pub nodes: BTreeMap<String, DagNodeSummary>,
    pub max_parallelism: usize,
    pub critical_path_len: usize,
    pub fan_out_nodes: Vec<String>,
}

impl DagPlan {
    /// Renders a human-readable execution plan explanation detailing topological waves,
    /// fan-out points, dependencies, and parallelism width.
    pub fn explain(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "PipelineDag Execution Plan (nodes={}, waves={}, max_parallelism={}, critical_path={})",
            self.nodes.len(),
            self.waves.len(),
            self.max_parallelism,
            self.critical_path_len
        );
        if !self.fan_out_nodes.is_empty() {
            let _ = writeln!(out, "  Fan-out hubs: {}", self.fan_out_nodes.join(", "));
        }
        for wave in &self.waves {
            let mode = if wave.node_ids.len() > 1 {
                format!("parallel x{}", wave.node_ids.len())
            } else {
                "serial".to_string()
            };
            let _ = writeln!(out, "  Wave {} [{}]:", wave.index, mode);
            for id in &wave.node_ids {
                if let Some(summary) = self.nodes.get(id) {
                    let deps = if summary.dependencies.is_empty() {
                        "none".to_string()
                    } else {
                        summary.dependencies.join(", ")
                    };
                    let mut_flag = if summary.is_mutating { "mut" } else { "ro" };
                    let _ = writeln!(
                        out,
                        "    - {} [stage={}, {}, deps=[{}]]",
                        summary.id, summary.stage_name, mut_flag, deps
                    );
                }
            }
        }
        out
    }
}

/// Execution result for a single node inside [`DagExecutionResult`].
#[derive(Debug, Clone)]
pub struct DagNodeResult {
    pub node_id: String,
    pub stage_name: String,
    pub wave_index: usize,
    pub status: StageStatus,
    pub elapsed_us: u64,
    pub cache_hit: bool,
    pub artifact: Option<StageArtifact>,
    pub document: Option<Document>,
    pub error: Option<String>,
}

/// Complete result of executing a [`PipelineDag`].
#[derive(Debug, Clone)]
pub struct DagExecutionResult {
    pub plan: DagPlan,
    pub nodes: BTreeMap<String, DagNodeResult>,
    pub errors: Vec<StageError>,
    pub total_elapsed_us: u64,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

impl DagExecutionResult {
    /// Returns `true` if every DAG node completed without error.
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns the [`StageArtifact`] emitted by node `node_id`, if present.
    pub fn artifact(&self, node_id: &str) -> Option<&StageArtifact> {
        self.nodes.get(node_id).and_then(|n| n.artifact.as_ref())
    }

    /// Returns the resulting [`Document`] snapshot at node `node_id`, if present.
    pub fn document(&self, node_id: &str) -> Option<&Document> {
        self.nodes.get(node_id).and_then(|n| n.document.as_ref())
    }

    /// Returns the [`DagNodeResult`] for `node_id`.
    pub fn node(&self, node_id: &str) -> Option<&DagNodeResult> {
        self.nodes.get(node_id)
    }
}

#[derive(Debug, Clone)]
struct DagNode {
    stage: PipelineStage,
    dependencies: BTreeSet<String>,
}

/// Topological stage dependency DAG supporting parallel fan-out, cycle detection,
/// plan explanation, and SHA-256 stage caching.
#[derive(Debug, Clone)]
pub struct PipelineDag {
    nodes: BTreeMap<String, DagNode>,
    config: PipelineConfig,
    parallel_fanout: bool,
    max_fanout_threads: usize,
}

impl Default for PipelineDag {
    fn default() -> Self {
        Self::new()
    }
}

impl PipelineDag {
    /// Creates an empty [`PipelineDag`] with parallel fan-out enabled.
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            config: PipelineConfig::default(),
            parallel_fanout: true,
            max_fanout_threads: 0,
        }
    }

    /// Adds a root or standalone stage node identified by `id`.
    pub fn add_node(
        &mut self,
        id: impl Into<String>,
        stage: PipelineStage,
    ) -> std::result::Result<&mut Self, DagError> {
        let id = id.into();
        if self.nodes.contains_key(&id) {
            return Err(DagError::DuplicateNode { id });
        }
        self.nodes.insert(
            id,
            DagNode {
                stage,
                dependencies: BTreeSet::new(),
            },
        );
        Ok(self)
    }

    /// Adds a stage node that depends on all `dependencies` (each dependency must already exist).
    pub fn add_node_after<I, S>(
        &mut self,
        id: impl Into<String>,
        stage: PipelineStage,
        dependencies: I,
    ) -> std::result::Result<&mut Self, DagError>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let id = id.into();
        if self.nodes.contains_key(&id) {
            return Err(DagError::DuplicateNode { id });
        }
        let mut deps = BTreeSet::new();
        for dep in dependencies {
            let dep_id = dep.into();
            if dep_id == id {
                return Err(DagError::CycleDetected {
                    cycle: vec![id.clone(), id],
                });
            }
            if !self.nodes.contains_key(&dep_id) {
                return Err(DagError::UnknownNode { id: dep_id });
            }
            deps.insert(dep_id);
        }
        self.nodes.insert(
            id,
            DagNode {
                stage,
                dependencies: deps,
            },
        );
        Ok(self)
    }

    /// Adds a directed dependency edge `from -> to` (meaning `to` runs after `from`).
    pub fn add_edge(
        &mut self,
        from: impl AsRef<str>,
        to: impl AsRef<str>,
    ) -> std::result::Result<&mut Self, DagError> {
        let from_str = from.as_ref();
        let to_str = to.as_ref();
        if !self.nodes.contains_key(from_str) {
            return Err(DagError::UnknownNode {
                id: from_str.to_string(),
            });
        }
        if !self.nodes.contains_key(to_str) {
            return Err(DagError::UnknownNode {
                id: to_str.to_string(),
            });
        }
        if let Some(target) = self.nodes.get_mut(to_str) {
            target.dependencies.insert(from_str.to_string());
        }
        Ok(self)
    }

    /// Sets the [`ErrorMode`] (`FailFast` or `CollectAll`).
    pub fn with_error_mode(mut self, mode: ErrorMode) -> Self {
        self.config.error_mode = mode;
        self
    }

    /// Sets the underlying [`PipelineConfig`] used when executing stages.
    pub fn with_config(mut self, config: PipelineConfig) -> Self {
        self.config = config;
        self
    }

    /// Enables or disables parallel thread fan-out within topological waves (no-op on `wasm32`).
    pub fn with_parallel_fanout(mut self, enabled: bool) -> Self {
        self.parallel_fanout = enabled;
        self
    }

    /// Caps concurrent fan-out threads per wave (`0` = auto-detect available parallelism).
    pub fn with_max_fanout_threads(mut self, threads: usize) -> Self {
        self.max_fanout_threads = threads;
        self
    }

    /// Returns the number of registered nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no nodes have been added.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Validates acyclicity via deterministic Kahn's algorithm and computes the layered
    /// [`DagPlan`]. Returns [`DagError::CycleDetected`] with an explicit cycle witness if
    /// any cycle exists.
    pub fn plan(&self) -> std::result::Result<DagPlan, DagError> {
        let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
        let mut dependents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for (id, node) in &self.nodes {
            in_degree.insert(id.clone(), node.dependencies.len());
            dependents.entry(id.clone()).or_default();
            for dep in &node.dependencies {
                if !self.nodes.contains_key(dep) {
                    return Err(DagError::UnknownNode { id: dep.clone() });
                }
                dependents
                    .entry(dep.clone())
                    .or_default()
                    .insert(id.clone());
            }
        }

        let mut ready: BTreeSet<String> = in_degree
            .iter()
            .filter(|&(_, &deg)| deg == 0)
            .map(|(id, _)| id.clone())
            .collect();

        let mut waves: Vec<DagWave> = Vec::new();
        let mut topological_order: Vec<String> = Vec::with_capacity(self.nodes.len());
        let mut node_wave: BTreeMap<String, usize> = BTreeMap::new();

        while !ready.is_empty() {
            let current_wave_ids: Vec<String> = ready.iter().cloned().collect();
            ready.clear();
            let wave_idx = waves.len();

            let mut next_ready = BTreeSet::new();
            for id in &current_wave_ids {
                node_wave.insert(id.clone(), wave_idx);
                topological_order.push(id.clone());
                if let Some(children) = dependents.get(id) {
                    for child in children {
                        if let Some(deg) = in_degree.get_mut(child) {
                            *deg = deg.saturating_sub(1);
                            if *deg == 0 {
                                next_ready.insert(child.clone());
                            }
                        }
                    }
                }
            }
            waves.push(DagWave {
                index: wave_idx,
                node_ids: current_wave_ids,
            });
            ready = next_ready;
        }

        if topological_order.len() != self.nodes.len() {
            let cycle = self.find_cycle_path(&in_degree);
            return Err(DagError::CycleDetected { cycle });
        }

        let mut summaries = BTreeMap::new();
        let mut fan_out_nodes = Vec::new();
        for (id, node) in &self.nodes {
            let deps: Vec<String> = node.dependencies.iter().cloned().collect();
            let children: Vec<String> = dependents
                .get(id)
                .map(|s| s.iter().cloned().collect())
                .unwrap_or_default();
            if children.len() > 1 {
                fan_out_nodes.push(id.clone());
            }
            summaries.insert(
                id.clone(),
                DagNodeSummary {
                    id: id.clone(),
                    stage_name: node.stage.name().to_string(),
                    is_mutating: node.stage.is_mutating(),
                    dependencies: deps,
                    dependents: children,
                    wave_index: node_wave.get(id).copied().unwrap_or(0),
                },
            );
        }

        let max_parallelism = waves.iter().map(|w| w.node_ids.len()).max().unwrap_or(0);
        let critical_path_len = waves.len();

        Ok(DagPlan {
            topological_order,
            waves,
            nodes: summaries,
            max_parallelism,
            critical_path_len,
            fan_out_nodes,
        })
    }

    /// Convenience shortcut returning the human-readable execution plan explanation.
    pub fn explain(&self) -> std::result::Result<String, DagError> {
        Ok(self.plan()?.explain())
    }

    fn find_cycle_path(&self, remaining_in_degree: &BTreeMap<String, usize>) -> Vec<String> {
        let cyclic_nodes: BTreeSet<String> = remaining_in_degree
            .iter()
            .filter(|&(_, &deg)| deg > 0)
            .map(|(id, _)| id.clone())
            .collect();

        // Build forward adjacency restricted to nodes remaining after Kahn pruning.
        let mut adj: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for id in &cyclic_nodes {
            adj.entry(id.as_str()).or_default();
        }
        for id in &cyclic_nodes {
            if let Some(node) = self.nodes.get(id) {
                for dep in &node.dependencies {
                    if cyclic_nodes.contains(dep) {
                        adj.entry(dep.as_str()).or_default().push(id.as_str());
                    }
                }
            }
        }

        // Standard 3-color DFS to extract a deterministic cycle witness.
        let mut state: BTreeMap<&str, u8> = BTreeMap::new(); // 0=unvisited, 1=visiting, 2=done
        let mut stack: Vec<&str> = Vec::new();

        fn dfs<'a>(
            u: &'a str,
            adj: &BTreeMap<&'a str, Vec<&'a str>>,
            state: &mut BTreeMap<&'a str, u8>,
            stack: &mut Vec<&'a str>,
        ) -> Option<Vec<String>> {
            state.insert(u, 1);
            stack.push(u);
            if let Some(neighbors) = adj.get(u) {
                for &v in neighbors {
                    match state.get(v).copied().unwrap_or(0) {
                        1 => {
                            if let Some(pos) = stack.iter().position(|&x| x == v) {
                                let mut cyc: Vec<String> =
                                    stack[pos..].iter().map(|s| (*s).to_string()).collect();
                                cyc.push(v.to_string());
                                return Some(cyc);
                            }
                        }
                        0 => {
                            if let Some(cyc) = dfs(v, adj, state, stack) {
                                return Some(cyc);
                            }
                        }
                        _ => {}
                    }
                }
            }
            stack.pop();
            state.insert(u, 2);
            None
        }

        for start in &cyclic_nodes {
            if state.get(start.as_str()).copied().unwrap_or(0) == 0
                && let Some(cyc) = dfs(start.as_str(), &adj, &mut state, &mut stack)
            {
                return cyc;
            }
        }
        cyclic_nodes.into_iter().collect()
    }

    /// Executes the DAG against `input` without a stage cache.
    pub fn execute(
        &self,
        input: PipelineInput,
    ) -> std::result::Result<DagExecutionResult, DagError> {
        self.execute_inner(input, None)
    }

    /// Executes the DAG against `input` using a shared SHA-256 [`StageCache`].
    pub fn execute_with_cache(
        &self,
        input: PipelineInput,
        cache: &StageCache,
    ) -> std::result::Result<DagExecutionResult, DagError> {
        self.execute_inner(input, Some(cache))
    }

    fn execute_inner(
        &self,
        input: PipelineInput,
        cache: Option<&StageCache>,
    ) -> std::result::Result<DagExecutionResult, DagError> {
        let plan = self.plan()?;
        let total_sw = Stopwatch::start();
        let initial_state = PipelineState::from_input(input);

        let mut completed_states: BTreeMap<String, PipelineState> = BTreeMap::new();
        let mut results: BTreeMap<String, DagNodeResult> = BTreeMap::new();
        let mut errors: Vec<StageError> = Vec::new();
        let mut cache_hits = 0usize;
        let mut cache_misses = 0usize;
        let mut halted = false;

        let mut stage_counter = 0usize;

        for wave in &plan.waves {
            if halted {
                for id in &wave.node_ids {
                    if let Some(node) = self.nodes.get(id) {
                        results.insert(
                            id.clone(),
                            DagNodeResult {
                                node_id: id.clone(),
                                stage_name: node.stage.name().to_string(),
                                wave_index: wave.index,
                                status: StageStatus::Skipped,
                                elapsed_us: 0,
                                cache_hit: false,
                                artifact: None,
                                document: None,
                                error: Some("Skipped due to earlier FailFast failure".to_string()),
                            },
                        );
                    }
                }
                continue;
            }

            let mut runnable: Vec<(String, &PipelineStage, PipelineState)> = Vec::new();
            for id in &wave.node_ids {
                let Some(node) = self.nodes.get(id) else {
                    continue;
                };
                // Check whether all upstream dependencies succeeded.
                let failed_dep = node.dependencies.iter().find(|dep_id| {
                    results
                        .get(*dep_id)
                        .map(|r| matches!(r.status, StageStatus::Failed | StageStatus::Skipped))
                        .unwrap_or(true)
                });
                if let Some(dep_id) = failed_dep {
                    let msg =
                        format!("Skipped because upstream dependency '{dep_id}' did not succeed");
                    results.insert(
                        id.clone(),
                        DagNodeResult {
                            node_id: id.clone(),
                            stage_name: node.stage.name().to_string(),
                            wave_index: wave.index,
                            status: StageStatus::Skipped,
                            elapsed_us: 0,
                            cache_hit: false,
                            artifact: None,
                            document: None,
                            error: Some(msg),
                        },
                    );
                    continue;
                }

                let node_state =
                    self.resolve_input_state(&node.dependencies, &initial_state, &completed_states);
                runnable.push((id.clone(), &node.stage, node_state));
            }

            let wave_outcomes = execute_wave_jobs(
                runnable,
                &self.config,
                cache,
                self.parallel_fanout,
                self.max_fanout_threads,
            );

            for (id, final_state, outcome_res, elapsed_us) in wave_outcomes {
                let stage_idx = stage_counter;
                stage_counter += 1;
                let stage_name = self
                    .nodes
                    .get(&id)
                    .map(|n| n.stage.name().to_string())
                    .unwrap_or_default();

                match outcome_res {
                    Ok(StageExecOutcome {
                        artifact,
                        cache_hit,
                        cache_checked,
                        soft_error,
                    }) => {
                        if cache_checked {
                            if cache_hit {
                                cache_hits += 1;
                            } else {
                                cache_misses += 1;
                            }
                        }
                        let doc_snapshot = final_state.document.clone();
                        completed_states.insert(id.clone(), final_state);
                        if let Some(msg) = soft_error {
                            errors.push(StageError {
                                stage_index: stage_idx,
                                stage_name: stage_name.clone(),
                                message: msg.clone(),
                            });
                            results.insert(
                                id.clone(),
                                DagNodeResult {
                                    node_id: id.clone(),
                                    stage_name,
                                    wave_index: wave.index,
                                    status: StageStatus::Failed,
                                    elapsed_us,
                                    cache_hit,
                                    artifact: Some(artifact),
                                    document: doc_snapshot,
                                    error: Some(msg),
                                },
                            );
                            if self.config.error_mode == ErrorMode::FailFast {
                                halted = true;
                            }
                        } else {
                            results.insert(
                                id.clone(),
                                DagNodeResult {
                                    node_id: id.clone(),
                                    stage_name,
                                    wave_index: wave.index,
                                    status: if cache_hit {
                                        StageStatus::CacheHit
                                    } else {
                                        StageStatus::Succeeded
                                    },
                                    elapsed_us,
                                    cache_hit,
                                    artifact: Some(artifact),
                                    document: doc_snapshot,
                                    error: None,
                                },
                            );
                        }
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        errors.push(StageError {
                            stage_index: stage_idx,
                            stage_name: stage_name.clone(),
                            message: msg.clone(),
                        });
                        results.insert(
                            id.clone(),
                            DagNodeResult {
                                node_id: id.clone(),
                                stage_name,
                                wave_index: wave.index,
                                status: StageStatus::Failed,
                                elapsed_us,
                                cache_hit: false,
                                artifact: None,
                                document: None,
                                error: Some(msg),
                            },
                        );
                        if self.config.error_mode == ErrorMode::FailFast {
                            halted = true;
                        }
                    }
                }
            }
        }

        if self.config.error_mode == ErrorMode::FailFast
            && let Some(first_err) = errors.first()
        {
            let failed_id = results
                .values()
                .find(|r| r.status == StageStatus::Failed)
                .map(|r| r.node_id.clone())
                .unwrap_or_default();
            return Err(DagError::ExecutionFailed {
                node_id: failed_id,
                stage_name: first_err.stage_name.clone(),
                message: first_err.message.clone(),
            });
        }

        Ok(DagExecutionResult {
            plan,
            nodes: results,
            errors,
            total_elapsed_us: total_sw.elapsed_us(),
            cache_hits,
            cache_misses,
        })
    }

    fn resolve_input_state(
        &self,
        dependencies: &BTreeSet<String>,
        initial_state: &PipelineState,
        completed_states: &BTreeMap<String, PipelineState>,
    ) -> PipelineState {
        if dependencies.is_empty() {
            return initial_state.clone();
        }
        // Prefer a mutating parent's state when joining multiple branches (e.g. diamond DAGs).
        for dep_id in dependencies.iter().rev() {
            if let Some(node) = self.nodes.get(dep_id)
                && node.stage.is_mutating()
                && let Some(st) = completed_states.get(dep_id)
            {
                return st.clone();
            }
        }
        // Otherwise propagate the first completed parent state (preserving shared paint_cache).
        for dep_id in dependencies {
            if let Some(st) = completed_states.get(dep_id) {
                return st.clone();
            }
        }
        initial_state.clone()
    }
}

type WaveJobOutcome = (
    String,
    PipelineState,
    crate::error::Result<StageExecOutcome>,
    u64,
);

fn execute_wave_jobs(
    jobs: Vec<(String, &PipelineStage, PipelineState)>,
    config: &PipelineConfig,
    cache: Option<&StageCache>,
    parallel_fanout: bool,
    max_fanout_threads: usize,
) -> Vec<WaveJobOutcome> {
    if jobs.len() <= 1 || !parallel_fanout {
        return execute_wave_jobs_sequential(jobs, config, cache);
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        execute_wave_jobs_parallel(jobs, config, cache, max_fanout_threads)
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = max_fanout_threads;
        execute_wave_jobs_sequential(jobs, config, cache)
    }
}

fn execute_wave_jobs_sequential(
    jobs: Vec<(String, &PipelineStage, PipelineState)>,
    config: &PipelineConfig,
    cache: Option<&StageCache>,
) -> Vec<WaveJobOutcome> {
    jobs.into_iter()
        .map(|(id, stage, mut state)| {
            let sw = Stopwatch::start();
            let res = execute_single_stage(stage, &mut state, config, cache);
            (id, state, res, sw.elapsed_us())
        })
        .collect()
}

#[cfg(not(target_arch = "wasm32"))]
fn execute_wave_jobs_parallel(
    jobs: Vec<(String, &PipelineStage, PipelineState)>,
    config: &PipelineConfig,
    cache: Option<&StageCache>,
    max_fanout_threads: usize,
) -> Vec<WaveJobOutcome> {
    let total = jobs.len();
    let default_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let worker_count = if max_fanout_threads == 0 {
        total.min(default_threads).max(1)
    } else {
        total.min(max_fanout_threads).max(1)
    };

    if worker_count <= 1 {
        return execute_wave_jobs_sequential(jobs, config, cache);
    }

    let next_idx = AtomicUsize::new(0);
    let jobs_ref = &jobs;
    let mut indexed_results: Vec<(usize, WaveJobOutcome)> = Vec::with_capacity(total);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let next_ref = &next_idx;
            handles.push(scope.spawn(move || {
                let mut local: Vec<(usize, WaveJobOutcome)> = Vec::new();
                loop {
                    let i = next_ref.fetch_add(1, Ordering::AcqRel);
                    if i >= total {
                        break;
                    }
                    let (ref id, stage, ref base_state) = jobs_ref[i];
                    let mut state = base_state.clone();
                    let sw = Stopwatch::start();
                    let res = execute_single_stage(stage, &mut state, config, cache);
                    local.push((i, (id.clone(), state, res, sw.elapsed_us())));
                }
                local
            }));
        }

        for handle in handles {
            if let Ok(local) = handle.join() {
                indexed_results.extend(local);
            }
        }
    });

    indexed_results.sort_by_key(|(idx, _)| *idx);
    indexed_results.into_iter().map(|(_, item)| item).collect()
}

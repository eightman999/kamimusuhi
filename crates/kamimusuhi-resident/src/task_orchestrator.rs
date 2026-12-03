//! Task plane orchestration: delegating work to external agent harnesses
//! without holding up the conversation.
//!
//! `task_delegate` validates the request, picks an executor and model,
//! records a `delegated` task on the board and returns — the chat turn
//! never waits for the harness. A worker thread then runs the task
//! (bounded by per-node and per-executor concurrency), streams progress to
//! the board, and stores the result as an *external task result* evidence
//! record under `current_state/task-results/` (and `logs/task-results/`
//! for the NAS). The result is what an outside agent reported; the
//! individual reads it through `task_status`, where it becomes ordinary
//! resource-result evidence of that turn. Nothing here writes canonical
//! identity or memory.
//!
//! Executors are configuration (`task_plane.executors` and
//! `task_plane.executors_file`). The file is re-read when it changes, so
//! a harness can be added or removed while tasks are running; a running
//! task keeps the executor it started with.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime};

use kamimusuhi_runtime::agent_exec::history::{
    Battery, EvalCase, Feedback, FeedbackSource, HistoryRecord, Verdict,
};
use kamimusuhi_runtime::agent_exec::{
    self as ax, AgentBilling, ExecutorConfig, ExecutorRegistry, ExecutorSpec, ModelCatalog, RunEnd,
    TaskEvent, TaskEvidenceStore, TaskExecutor, TaskKind, TaskOutcome, TaskPermissions,
    TaskRequest,
};
use kamimusuhi_runtime::route_gate::{ProviderStateBook, RouteLane};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{PathsConfig, RoutingMode, SubAgentBudget, TaskPlaneConfig};
use crate::spool::Spool;
use crate::state::Shared;
use crate::task_ledger::{CostLedger, HistoryStore, Reservation, TOTAL};
use crate::task_worktree::{self, Worktree};
use crate::tasks::{NewTask, TaskBoard, TaskStatus};
use crate::util::{atomic_write, iso8601, run_with_timeout, unix_now};

#[path = "task_workflow.rs"]
mod workflow;

/// Tools the individual gets when this node (or a peer) has a task plane.
pub const TOOL_NAMES: [&str; 6] = [
    "task_delegate",
    "task_status",
    "task_cancel",
    "task_continue",
    "agent_models",
    "agent_health",
];

const OBJECTIVE_CHARS: usize = 8_000;
const CONTEXT_TOTAL_CHARS: usize = 16_000;
const LIST_ITEMS: usize = 10;
const ITEM_CHARS: usize = 500;
/// Result text returned to the individual per `task_status` call.
const STATUS_SUMMARY_CHARS: usize = 4_000;
/// Result files kept locally (the NAS keeps them all via the spool).
const KEEP_RESULTS: usize = 500;
/// Minimum spacing of progress notes on the board.
const NOTE_EVERY: Duration = Duration::from_secs(15);

/// `executors_file` contents. Other top-level keys (`_comment`) are
/// ignored; each executor entry is still strict.
#[derive(Deserialize)]
struct ExecutorsFile {
    #[serde(default)]
    executors: Vec<ExecutorConfig>,
}

pub fn parse_executors_file(bytes: &[u8]) -> Result<Vec<ExecutorConfig>, String> {
    serde_json::from_slice::<ExecutorsFile>(bytes)
        .map(|f| f.executors)
        .map_err(|e| e.to_string())
}

struct RegistryState {
    registry: ExecutorRegistry,
    /// (mtime, length) of `executors_file` when last read.
    file_stamp: Option<(SystemTime, u64)>,
    error: Option<String>,
    loaded_at: u64,
}

#[derive(Default)]
struct Slots {
    total: usize,
    per_executor: HashMap<String, usize>,
    workflow_changed: bool,
}

impl Slots {
    fn admits(&self, executor: &ExecutorSpec, max_total: usize) -> bool {
        self.total < max_total
            && self.per_executor.get(&executor.name).copied().unwrap_or(0) < executor.max_concurrent
    }

    fn reserve(&mut self, executor: &ExecutorSpec, max_total: usize) -> bool {
        if !self.admits(executor, max_total) {
            return false;
        }
        self.total += 1;
        *self.per_executor.entry(executor.name.clone()).or_default() += 1;
        true
    }
}

/// Verified outcomes for one executor. Self-reported success is not enough:
/// only tasks that reached `done` after the normal workspace/verification
/// checks move `verified_ok`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ExecutorStat {
    pub(crate) verified_ok: u64,
    pub(crate) failed: u64,
    avg_duration_total_ms: u64,
    avg_duration_samples: u64,
    pub(crate) in_flight: usize,
}

impl ExecutorStat {
    /// Basis points (0..=10000), or `-1` when there is no verified sample.
    pub(crate) fn success_rate_bps(&self) -> i64 {
        let total = self.verified_ok.saturating_add(self.failed);
        if total == 0 {
            return -1;
        }
        i64::try_from(self.verified_ok.saturating_mul(10_000) / total).unwrap_or(10_000)
    }

    pub(crate) fn avg_duration_ms(&self) -> Option<u64> {
        (self.avg_duration_samples > 0)
            .then(|| self.avg_duration_total_ms / self.avg_duration_samples)
    }
}

pub struct TaskPlane {
    config: TaskPlaneConfig,
    registry: RwLock<RegistryState>,
    catalog: Mutex<ModelCatalog>,
    catalog_path: PathBuf,
    /// Safe executor-name/timestamp metadata; never store the auth error text.
    auth_failures: Mutex<HashMap<String, u64>>,
    auth_failures_path: PathBuf,
    results_dir: PathBuf,
    /// Attributed external evidence ingested from finished results.
    evidence: TaskEvidenceStore,
    /// Cancel flags of queued and running tasks.
    running: Mutex<HashMap<String, Arc<AtomicBool>>>,
    slots: Mutex<Slots>,
    slot_freed: Condvar,
    /// Verified completion statistics and live load, used for workflow
    /// executor ranking. Updated under the same slots → stats lock order.
    executor_stats: Mutex<HashMap<String, ExecutorStat>>,
    /// Shared with the chat router: per-lane success/quality records.
    route_health: Option<Arc<Mutex<ProviderStateBook>>>,
    force_refresh: AtomicBool,
    ledger: CostLedger,
    history: HistoryStore,
    workflows: workflow::Store,
    /// `<root>/worktrees`: one git worktree per write task.
    worktrees_dir: PathBuf,
}

/// Run errors may contain test names such as login_flow; those do not
/// establish an expired executor credential. Discovery has broader rules.
fn task_authentication_failed(error: &str) -> bool {
    let error = error.to_lowercase();
    [
        "not logged in",
        "please log in",
        "sign in required",
        "unauthorized",
        "authentication failed",
        "authentication_error",
        "invalid api key",
        "invalid_api_key",
        "api key expired",
        "api key has expired",
        "api key is expired",
        "api_key_expired",
        "token expired",
        "token has expired",
        "認証期限切れ",
        "apiキーの期限切れ",
    ]
    .iter()
    .any(|part| error.contains(part))
}

fn file_stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn load_specs(config: &TaskPlaneConfig) -> Result<Vec<ExecutorSpec>, String> {
    let mut all = config.executors.clone();
    if let Some(path) = &config.executors_file {
        match std::fs::read(path) {
            Ok(bytes) => {
                all.extend(
                    parse_executors_file(&bytes).map_err(|e| format!("{}: {e}", path.display()))?,
                );
            }
            // A missing file is an empty list: executors can be added by
            // creating it later.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    ax::resolve_all(&all)
}

fn clip(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

fn strings(value: &Value, items: usize, chars: usize) -> Vec<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => vec![clip(s.trim(), chars)],
        Value::Array(list) => list
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(items)
            .map(|s| clip(s, chars))
            .collect(),
        _ => Vec::new(),
    }
}

/// Working-tree state used to prove a read-only task stayed read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeState {
    entries: HashSet<String>,
    diff_hash: u64,
}

fn tree_state(workspace: &Path) -> Option<TreeState> {
    use std::hash::{Hash, Hasher};
    let ws = workspace.to_string_lossy();
    let timeout = Duration::from_secs(20);
    let status = run_with_timeout(
        "git",
        &[
            "-C",
            &ws,
            "status",
            "--porcelain=v1",
            "--untracked-files=all",
        ],
        timeout,
    )
    .filter(|o| o.success)?;
    let diff = run_with_timeout(
        "git",
        &["-C", &ws, "diff", "HEAD", "--no-ext-diff"],
        timeout,
    )
    .map(|o| o.stdout)
    .unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    diff.hash(&mut hasher);
    Some(TreeState {
        entries: status.stdout.lines().map(str::to_owned).collect(),
        diff_hash: hasher.finish(),
    })
}

/// Files whose state changed between two snapshots, and whether anything
/// changed at all (an already-modified file edited again shows only in
/// the diff).
fn tree_changes(before: &TreeState, after: &TreeState) -> (Vec<String>, bool) {
    let mut files: Vec<String> = after
        .entries
        .symmetric_difference(&before.entries)
        .map(|line| line.get(3..).unwrap_or(line).to_owned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    files.sort();
    let changed = !files.is_empty() || before.diff_hash != after.diff_hash;
    (files, changed)
}

impl TaskPlane {
    pub fn new(config: TaskPlaneConfig, paths: &PathsConfig) -> Self {
        let (registry, error) = match load_specs(&config) {
            Ok(specs) => (ExecutorRegistry::from_specs(specs), None),
            Err(e) => (ExecutorRegistry::default(), Some(e)),
        };
        let file_stamp = config.executors_file.as_deref().and_then(file_stamp);
        let catalog_path = paths.cache().join("agent-model-catalog.json");
        let mut catalog = ModelCatalog::load(&catalog_path);
        catalog.retain(&registry.names());
        let auth_failures_path = paths.current_state().join("executor-auth-failures.json");
        let auth_failures = std::fs::read(&auth_failures_path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            auth_failures: Mutex::new(auth_failures),
            auth_failures_path,
            registry: RwLock::new(RegistryState {
                registry,
                file_stamp,
                error,
                loaded_at: unix_now(),
            }),
            catalog: Mutex::new(catalog),
            catalog_path,
            results_dir: paths.current_state().join("task-results"),
            evidence: TaskEvidenceStore::new(paths.current_state().join("task-evidence")),
            running: Mutex::new(HashMap::new()),
            slots: Mutex::new(Slots::default()),
            slot_freed: Condvar::new(),
            executor_stats: Mutex::new(HashMap::new()),
            route_health: None,
            force_refresh: AtomicBool::new(true),
            ledger: CostLedger::load(paths.current_state().join("task-cost-ledger.json")),
            history: HistoryStore::new(paths.current_state()),
            workflows: workflow::Store::new(&paths.current_state().join("task-workflows.sqlite")),
            worktrees_dir: paths.root.join("worktrees"),
            config,
        }
    }

    /// Share the router's provider health book so agent-lane outcomes land
    /// where the route gate reads them. Optional: a bare task plane (tests,
    /// embedders) simply does not publish lane records.
    pub fn with_route_health(mut self, health: Arc<Mutex<ProviderStateBook>>) -> Self {
        self.route_health = Some(health);
        self
    }

    fn budget(&self) -> SubAgentBudget {
        self.config.sub_agent_budget.clone()
    }

    /// Record one verified task outcome on its lane. `provider` is the
    /// `executor:model` label when known; the executor name is recorded too
    /// so per-harness and per-model views both exist. Quality is a
    /// deterministic grade (evaluation pass/fail), never the harness's own
    /// success claim.
    fn observe_lane_outcome(
        &self,
        lane: RouteLane,
        executor: &str,
        model: Option<&str>,
        ok: bool,
        quality: Option<f64>,
    ) {
        let Some(health) = &self.route_health else {
            return;
        };
        let mut health = health.lock().unwrap_or_else(|p| p.into_inner());
        health
            .get_mut(executor)
            .observe_lane_outcome(lane, ok, quality);
        if let Some(model) = model {
            health
                .get_mut(&format!("{executor}:{model}"))
                .observe_lane_outcome(lane, ok, quality);
        }
    }

    /// Discovery can succeed while task authentication is expired. Keep a
    /// separate, persistent fifteen-minute cooldown, unaffected by discovery.
    fn auth_retry_after(&self, executor: &str) -> Option<u64> {
        self.auth_failures
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(executor)
            .copied()
            .filter(|until| *until > unix_now())
    }

    fn record_auth_outcome(&self, executor: &str, outcome: &TaskOutcome) {
        let failed_auth = outcome.end == RunEnd::Failed
            && outcome
                .error
                .as_deref()
                .is_some_and(task_authentication_failed);
        if !failed_auth && outcome.end != RunEnd::Succeeded {
            return;
        }
        let mut failures = self.auth_failures.lock().unwrap_or_else(|p| p.into_inner());
        if failed_auth {
            failures.insert(executor.to_owned(), unix_now() + 900);
        } else {
            failures.remove(executor);
        }
        if let Ok(bytes) = serde_json::to_vec(&*failures) {
            let _ = atomic_write(&self.auth_failures_path, &bytes);
        }
    }

    /// Re-read `executors_file` if it changed. A bad file keeps the
    /// previous executors and reports the error.
    pub fn reload_if_changed(&self) {
        let Some(path) = &self.config.executors_file else {
            return;
        };
        let stamp = file_stamp(path);
        if self
            .registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .file_stamp
            == stamp
        {
            return;
        }
        let mut state = self.registry.write().unwrap_or_else(|p| p.into_inner());
        if state.file_stamp == stamp {
            return;
        }
        state.file_stamp = stamp;
        match load_specs(&self.config) {
            Ok(specs) => {
                state.registry = ExecutorRegistry::from_specs(specs);
                state.error = None;
                state.loaded_at = unix_now();
                self.catalog
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .retain(&state.registry.names());
                self.force_refresh.store(true, Ordering::Relaxed);
            }
            Err(e) => state.error = Some(e),
        }
    }

    pub fn registry(&self) -> ExecutorRegistry {
        self.reload_if_changed();
        self.registry
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .registry
            .clone()
    }

    pub(crate) fn catalog_snapshot(&self) -> ModelCatalog {
        self.catalog
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn allows_write(&self, name: &str) -> bool {
        self.config
            .workspaces
            .iter()
            .any(|w| w.name == name && w.allow_write)
    }

    pub(crate) fn workspace(&self, name: Option<&str>) -> Result<(String, PathBuf), String> {
        let spaces = &self.config.workspaces;
        let ws = match name.filter(|n| !n.is_empty()) {
            Some(n) => spaces.iter().find(|w| w.name == n).ok_or_else(|| {
                format!(
                    "workspace {n} は許可されていない（{}）",
                    spaces
                        .iter()
                        .map(|w| w.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?,
            None if spaces.len() == 1 => &spaces[0],
            None => {
                return Err(format!(
                    "workspace を指定する（{}）",
                    spaces
                        .iter()
                        .map(|w| w.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        };
        let path = ws
            .path
            .canonicalize()
            .map_err(|e| format!("workspace {}: {e}", ws.name))?;
        if !path.is_dir() {
            return Err(format!("workspace {} is not a directory", ws.name));
        }
        Ok((ws.name.clone(), path))
    }

    /// Discover models for executors whose catalog is stale (or all, when
    /// a refresh was requested). Runs on the task-plane thread.
    pub fn refresh_catalog(&self) {
        let force = self.force_refresh.swap(false, Ordering::Relaxed);
        let now = unix_now();
        for executor in self.registry().all() {
            let spec = executor.spec();
            if !spec.enabled || !executor.health().ok {
                continue;
            }
            let stale = self
                .catalog
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .executors
                .get(&spec.name)
                .is_none_or(|e| e.is_stale(spec.catalog_ttl_secs, now));
            if !(force || stale) {
                continue;
            }
            let mut entry = executor.discover(unix_now());
            let mut catalog = self.catalog.lock().unwrap_or_else(|p| p.into_inner());
            // A failed refresh keeps the last good model list.
            if entry.error.is_some()
                && let Some(previous) = catalog.executors.get(&spec.name)
            {
                entry.models.clone_from(&previous.models);
                entry.discovered_at = previous.discovered_at;
            }
            catalog.executors.insert(spec.name.clone(), entry);
            let _ = catalog.save(&self.catalog_path);
        }
    }

    pub fn request_refresh(&self) {
        self.force_refresh.store(true, Ordering::Relaxed);
    }

    fn acquire(&self, executor: &ExecutorSpec, cancel: &AtomicBool) -> bool {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            if slots.reserve(executor, self.config.max_concurrent) {
                self.note_in_flight(&executor.name, 1);
                return true;
            }
            slots = self
                .slot_freed
                .wait_timeout(slots, Duration::from_secs(1))
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }

    fn try_acquire(self: &Arc<Self>, executor: &ExecutorSpec) -> Option<RunSlot> {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots
            .reserve(executor, self.config.max_concurrent)
            .then(|| {
                self.note_in_flight(&executor.name, 1);
                RunSlot::new(self, &executor.name)
            })
    }

    fn release(&self, executor: &str) {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots.total = slots.total.saturating_sub(1);
        if let Some(n) = slots.per_executor.get_mut(executor) {
            *n = n.saturating_sub(1);
        }
        slots.workflow_changed = true;
        drop(slots);
        self.note_in_flight(executor, -1);
        self.slot_freed.notify_all();
    }

    fn note_in_flight(&self, executor: &str, delta: isize) {
        let mut stats = self
            .executor_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let stat = stats.entry(executor.to_owned()).or_default();
        if delta >= 0 {
            stat.in_flight = stat.in_flight.saturating_add(delta.unsigned_abs());
        } else {
            stat.in_flight = stat.in_flight.saturating_sub(delta.unsigned_abs());
        }
    }

    /// Count only outcomes that passed the normal completion checks. Called
    /// once per finished worker, never from a harness's own success string.
    pub(crate) fn record_executor_outcome(
        &self,
        executor: &str,
        verified: bool,
        duration_ms: Option<u64>,
    ) {
        let mut stats = self
            .executor_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let stat = stats.entry(executor.to_owned()).or_default();
        if verified {
            stat.verified_ok = stat.verified_ok.saturating_add(1);
        } else {
            stat.failed = stat.failed.saturating_add(1);
        }
        if let Some(duration) = duration_ms {
            stat.avg_duration_total_ms = stat.avg_duration_total_ms.saturating_add(duration);
            stat.avg_duration_samples = stat.avg_duration_samples.saturating_add(1);
        }
    }

    pub(crate) fn executor_stats_snapshot(&self) -> HashMap<String, ExecutorStat> {
        self.executor_stats
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn notify_workflows(&self) {
        self.slots
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .workflow_changed = true;
        self.slot_freed.notify_all();
    }

    fn wait_for_workflows(&self, interval: Duration) {
        let slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        let (mut slots, _) = self
            .slot_freed
            .wait_timeout_while(slots, interval, |slots| !slots.workflow_changed)
            .unwrap_or_else(|p| p.into_inner());
        slots.workflow_changed = false;
    }

    fn result_path(&self, task_id: &str) -> PathBuf {
        self.results_dir.join(format!("{task_id}.json"))
    }

    pub(crate) fn load_result(&self, task_id: &str) -> Option<Value> {
        std::fs::read(self.result_path(task_id))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }

    fn store_result(&self, spool: &Spool, record: &Value) -> bool {
        let id = record["task_id"].as_str().unwrap_or("unknown");
        let stored = serde_json::to_vec_pretty(record)
            .is_ok_and(|bytes| atomic_write(&self.result_path(id), &bytes).is_ok());
        let mut audit = record.clone();
        if !stored && record.get("workflow").is_some() {
            audit["status"] = json!(TaskStatus::Failed);
            audit["workflow"]["checkpoint_error"] = json!("result_storage_failed");
        }
        let _ = spool.append_sync("logs/task-results", audit);
        // Keep the newest results locally.
        if let Ok(dir) = std::fs::read_dir(&self.results_dir) {
            let mut files: Vec<(SystemTime, PathBuf)> = dir
                .flatten()
                .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
                .collect();
            if files.len() > KEEP_RESULTS {
                files.sort();
                for (_, path) in &files[..files.len() - KEEP_RESULTS] {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        stored
    }

    /// Board-independent view for `/status`.
    pub fn status(&self) -> Value {
        let registry = self.registry();
        let (state_error, loaded_at) = {
            let state = self.registry.read().unwrap_or_else(|p| p.into_inner());
            (state.error.clone(), state.loaded_at)
        };
        let catalog = self.catalog_snapshot();
        let slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        let stats = self.executor_stats_snapshot();
        let executors: Vec<Value> = registry
            .all()
            .iter()
            .map(|e| {
                let health = e.health();
                let entry = catalog.executors.get(&e.spec().name);
                let outcomes = stats.get(&e.spec().name).copied().unwrap_or_default();
                json!({
                    "name": health.executor,
                    "adapter": health.adapter,
                    "enabled": health.enabled,
                    "ok": health.ok && self.auth_retry_after(&e.spec().name).is_none(),
                    "auth_retry_after": self.auth_retry_after(&e.spec().name),
                    "detail": health.detail,
                    "binary": health.binary,
                    "running": slots.per_executor.get(&e.spec().name).copied().unwrap_or(0),
                    "max_concurrent": e.spec().max_concurrent,
                    "outcomes": {
                        "verified_ok": outcomes.verified_ok,
                        "failed": outcomes.failed,
                        "in_flight": outcomes.in_flight,
                        "success_rate_bps": outcomes.success_rate_bps(),
                        "avg_duration_ms": outcomes.avg_duration_ms(),
                    },
                    "default_model": e.spec().default_model,
                    "default_billing": e.spec().default_billing.as_str(),
                    "models": entry.map_or(0, |c| c.models.len()),
                    "catalog_checked": entry.filter(|c| c.checked_at > 0).map(|c| iso8601(c.checked_at)),
                    "catalog_error": entry.and_then(|c| c.error.clone()),
                    "needs_login": self.auth_retry_after(&e.spec().name).is_some() || entry.is_some_and(ax::catalog::CatalogEntry::needs_login),
                    "harness_version": entry.and_then(|c| c.harness_version.clone()),
                    "protocol": e.spec().protocol.as_str(),
                    "can_resume": e.can_resume(),
                    "supervisor": e.supervisor(),
                    "quota": (!e.spec().quota.is_empty()).then(|| e.spec().quota.clone()),
                })
            })
            .collect();
        json!({
            "executors": executors,
            "config_error": state_error,
            "executors_loaded": iso8601(loaded_at),
            "running": slots.total,
            "queued_or_running": self.running.lock().unwrap_or_else(|p| p.into_inner()).len(),
            "max_concurrent": self.config.max_concurrent,
            "routing_mode": self.config.routing_mode.as_str(),
            "quota": self.config.quota,
            "workspaces": self.config.workspaces.iter().map(|w| json!({
                "name": w.name, "description": w.description})).collect::<Vec<_>>(),
        })
    }
}

/// Catalog upkeep: re-read `executors_file` and refresh stale model lists.
pub fn spawn(shared: &Arc<Shared>) {
    let Some(plane) = shared.task_plane.clone() else {
        return;
    };
    workflow::spawn(shared);
    let _ = std::thread::Builder::new()
        .name("task-plane".to_owned())
        .spawn(move || {
            loop {
                plane.reload_if_changed();
                // Start/restart attached servers, stop idle ACP servers.
                for executor in plane.registry().all() {
                    executor.maintain();
                }
                plane.refresh_catalog();
                let started = Instant::now();
                let interval = Duration::from_secs(plane.config.check_interval_secs);
                while started.elapsed() < interval && !plane.force_refresh.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
}

/// Advance all active workflows once. The task-plane thread runs this
/// continuously; tests and embedders may call it directly for deterministic
/// progress.
#[doc(hidden)]
pub fn workflow_tick(shared: &Shared) -> Result<bool, String> {
    let plane = shared
        .task_plane
        .as_ref()
        .ok_or_else(|| "this node has no task plane".to_owned())?;
    plane.reload_if_changed();
    workflow::tick(shared, plane)
}

fn plane(shared: &Shared) -> Result<&Arc<TaskPlane>, (u16, Value)> {
    shared
        .task_plane
        .as_ref()
        .ok_or((404, json!({"error": "this node has no task plane"})))
}

struct RunSlot {
    plane: Arc<TaskPlane>,
    executor: String,
}

impl RunSlot {
    fn new(plane: &Arc<TaskPlane>, executor: &str) -> Self {
        Self {
            plane: Arc::clone(plane),
            executor: executor.to_owned(),
        }
    }
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        self.plane.release(&self.executor);
    }
}

struct RunningTask<'a> {
    plane: &'a TaskPlane,
    task_id: &'a str,
}

impl Drop for RunningTask<'_> {
    fn drop(&mut self) {
        self.plane
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(self.task_id);
        self.plane.notify_workflows();
    }
}

/// Where a task sits in a spawned tree. A root delegation is depth 0 and
/// is its own root; a sub-task names its parent and carries the root's id so
/// depth, fan-out and spend can be bounded and audited together.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLineage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub depth: u32,
}

impl TaskLineage {
    fn from_detail(detail: &Value) -> Self {
        Self {
            root_id: detail["root_id"].as_str().map(str::to_owned),
            parent_id: detail["parent_id"].as_str().map(str::to_owned),
            depth: u32::try_from(detail["depth"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX),
        }
    }

    fn is_sub_task(&self) -> bool {
        self.depth > 0 || self.parent_id.is_some()
    }
}

/// Result of the pre-admission budget check, kept for the audit record.
struct BudgetPass {
    lineage: TaskLineage,
    children: u32,
    spent_usd: Option<f64>,
}

/// Everything a worker needs, detached from `Shared`.
struct Job {
    plane: Arc<TaskPlane>,
    board: Arc<TaskBoard>,
    spool: Arc<Spool>,
    node: String,
    executor: Arc<dyn TaskExecutor>,
    selection: ax::Selection,
    workspace_name: String,
    request: TaskRequest,
    cancel: Arc<AtomicBool>,
    by: String,
    reservation: Reservation,
    eval: Option<(String, EvalCase)>,
    shadow_choice: Option<String>,
    workflow: Option<workflow::RunCheck>,
    slot: Option<RunSlot>,
    /// For write tasks: the worktree to continue in (else a new one).
    reuse_worktree: Option<Worktree>,
    lineage: TaskLineage,
}

/// A task about to be admitted: what to run, where, on what, and why.
struct Start {
    title: String,
    request: TaskRequest,
    workspace_name: String,
    selection: ax::Selection,
    depends_on: Vec<String>,
    by: String,
    continues: Option<String>,
    eval: Option<(String, EvalCase)>,
    shadow_choice: Option<String>,
    reuse_worktree: Option<Worktree>,
    lineage: TaskLineage,
}

fn parse_kind(value: &Value) -> Result<TaskKind, (u16, Value)> {
    match value.as_str() {
        None | Some("") => Ok(TaskKind::General),
        Some(k) => TaskKind::parse(k).ok_or((400, json!({"error": format!("unknown kind {k}")}))),
    }
}

/// Executors with whether each can take work now: installed, and not
/// waiting for the operator to log in.
fn executor_ready(plane: &TaskPlane, executor: &dyn TaskExecutor, catalog: &ModelCatalog) -> bool {
    let name = &executor.spec().name;
    let signed_out = catalog
        .executors
        .get(name)
        .is_some_and(ax::catalog::CatalogEntry::needs_login);
    executor.health().ok && !signed_out && plane.auth_retry_after(name).is_none()
}

fn candidates(
    plane: &TaskPlane,
    registry: &ExecutorRegistry,
    catalog: &ModelCatalog,
) -> Vec<(Arc<dyn TaskExecutor>, bool)> {
    registry
        .all()
        .iter()
        .map(|e| (Arc::clone(e), executor_ready(plane, e.as_ref(), catalog)))
        .collect()
}

fn select_task(
    plane: &TaskPlane,
    kind: TaskKind,
    executor: Option<&str>,
    model: Option<&str>,
    candidates: &[ax::Candidate<'_>],
    catalog: &ModelCatalog,
) -> (Result<ax::Selection, String>, Option<String>) {
    let static_pick = ax::select(kind, executor, model, candidates, catalog);
    if executor.is_some() || model.is_some() {
        return (static_pick, None);
    }
    let historical_pick = match plane.config.routing_mode {
        RoutingMode::Static => None,
        _ => {
            let history = plane.history.snapshot();
            ax::policy::select_by_history(
                kind,
                candidates,
                catalog,
                &ax::history::stats(&history.records, &history.feedback),
                plane.config.history_min_samples,
            )
        }
    };
    let label = |s: &ax::Selection| {
        format!(
            "{}:{}",
            s.executor,
            s.model.as_deref().unwrap_or("(default)")
        )
    };
    match (plane.config.routing_mode, historical_pick) {
        (RoutingMode::History, Some(pick)) => {
            let other = static_pick.as_ref().ok().map(label);
            (Ok(pick), other)
        }
        (RoutingMode::Shadow, Some(pick)) => (static_pick, Some(label(&pick))),
        _ => (static_pick, None),
    }
}

/// A sub-task's lineage from the optional `parent_id` argument. A root
/// delegation has no lineage yet; its own id becomes the root at creation.
fn parent_lineage(shared: &Shared, args: &Value) -> Result<TaskLineage, (u16, Value)> {
    let Some(parent_id) = args["parent_id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return Ok(TaskLineage::default());
    };
    let Some(parent) = shared.tasks.get(parent_id) else {
        return Err((404, json!({"error": format!("no parent task {parent_id}")})));
    };
    if parent.kind != "delegated" {
        return Err((
            400,
            json!({"error": format!("{parent_id} は委譲タスクではない")}),
        ));
    }
    let base = TaskLineage::from_detail(&parent.detail);
    // A root task created before lineage existed is its own root.
    let root = base.root_id.clone().unwrap_or_else(|| parent.id.clone());
    Ok(TaskLineage {
        root_id: Some(root),
        parent_id: Some(parent.id),
        depth: base.depth.saturating_add(1),
    })
}

fn audit_budget(
    spool: &Spool,
    decision: &str,
    task_id: Option<&str>,
    pass: &BudgetPass,
    caps: &SubAgentBudget,
    reason: Option<&str>,
) {
    let _ = spool.append_sync(
        "logs/task-budget",
        json!({
            "at": iso8601(unix_now()),
            "event": decision,
            "task_id": task_id,
            "root_id": pass.lineage.root_id,
            "parent_id": pass.lineage.parent_id,
            "depth": pass.lineage.depth,
            "caps": {
                "max_depth": caps.max_depth,
                "max_children_per_root": caps.max_children_per_root,
                "max_usd_per_root": caps.max_usd_per_root,
            },
            "children": pass.children,
            "spent_usd": pass.spent_usd,
            "reason": reason,
        }),
    );
}

/// Depth, fan-out and subtree-spend caps for a task that spawns sub-tasks.
///
/// Called before admission, so a denied sub-task never takes a slot or a
/// quota reservation. The decision is audited either way. Cost is measured
/// from completed history for the root; a task's own eventual cost is added
/// when it finishes, so the cap stops further spawning rather than
/// predicting every future charge (the ledger's quota remains the hard
/// spend limit).
fn check_sub_agent_budget(
    shared: &Shared,
    plane: &TaskPlane,
    lineage: &TaskLineage,
) -> Result<BudgetPass, (u16, Value)> {
    let caps = plane.budget();
    let mut pass = BudgetPass {
        lineage: lineage.clone(),
        children: 0,
        spent_usd: None,
    };
    if !lineage.is_sub_task() {
        return Ok(pass);
    }
    let Some(root) = lineage.root_id.clone().filter(|root| !root.is_empty()) else {
        let error = json!({"error": "sub-task lineage has no root"});
        let _ = shared.spool.append_sync(
            "logs/task-budget",
            json!({"at": iso8601(unix_now()), "event": "denied", "task_id": null,
                   "root_id": null, "parent_id": pass.lineage.parent_id,
                   "depth": pass.lineage.depth, "reason": "missing_root",
                   "caps": {"max_depth": caps.max_depth,
                            "max_children_per_root": caps.max_children_per_root,
                            "max_usd_per_root": caps.max_usd_per_root}}),
        );
        return Err((400, error));
    };
    pass.children = shared
        .tasks
        .list(true)
        .iter()
        .filter(|task| {
            task["kind"] == "delegated"
                && task["detail"]["root_id"].as_str() == Some(root.as_str())
                && task["id"].as_str() != Some(root.as_str())
        })
        .count()
        .try_into()
        .unwrap_or(u32::MAX);
    if lineage.depth > caps.max_depth {
        audit_budget(
            &shared.spool,
            "denied",
            None,
            &pass,
            &caps,
            Some("max_depth"),
        );
        let error = format!(
            "sub-agent budget: depth {} > max_depth {}",
            lineage.depth, caps.max_depth
        );
        return Err((429, json!({"error": error})));
    }
    if pass.children >= caps.max_children_per_root {
        audit_budget(
            &shared.spool,
            "denied",
            None,
            &pass,
            &caps,
            Some("max_children_per_root"),
        );
        let error = format!(
            "sub-agent budget: {} sub-tasks in root {root} (max {})",
            pass.children, caps.max_children_per_root
        );
        return Err((429, json!({"error": error})));
    }
    if let Some(cap) = caps.max_usd_per_root {
        let spent: f64 = plane
            .history
            .snapshot()
            .records
            .iter()
            .filter(|record| record.root_id.as_deref() == Some(root.as_str()))
            .filter_map(|record| record.usd)
            .sum();
        pass.spent_usd = Some(spent);
        if spent >= cap {
            audit_budget(
                &shared.spool,
                "denied",
                None,
                &pass,
                &caps,
                Some("max_usd_per_root"),
            );
            let error = format!("sub-agent budget: root {root} spent ${spent:.4} (max ${cap:.4})");
            return Err((429, json!({"error": error})));
        }
    }
    Ok(pass)
}

/// The single admission path for delegation, continuation and
/// evaluation: budget and quota checks, the board task, the worker.
fn start_task(
    shared: &Shared,
    plane: &Arc<TaskPlane>,
    start: Start,
) -> Result<Value, (u16, Value)> {
    let admission = admit(plane, &start.selection)?;
    start_admitted_task(shared, plane, start, admission, None)
}

struct Admission {
    executor: Arc<dyn TaskExecutor>,
    reservation: Reservation,
}

fn admit(plane: &TaskPlane, selection: &ax::Selection) -> Result<Admission, (u16, Value)> {
    let Some(executor) = plane.registry().get(&selection.executor) else {
        return Err((
            400,
            json!({"error": format!("executor {} は設定されていない", selection.executor)}),
        ));
    };
    admit_executor(plane, selection, executor)
}

fn admit_executor(
    plane: &TaskPlane,
    selection: &ax::Selection,
    executor: Arc<dyn TaskExecutor>,
) -> Result<Admission, (u16, Value)> {
    let spec = executor.spec();
    if let Some(until) = plane.auth_retry_after(&spec.name) {
        return Err((
            409,
            json!({"error":"executor task authentication failed; use direct tools or wait for authentication repair", "retry_after":until}),
        ));
    }
    let total_quota = plane.config.quota.clone().unwrap_or_default();
    if selection.billing == AgentBilling::Metered
        && !(spec.quota.has_usd_budget() || total_quota.has_usd_budget())
    {
        return Err((
            400,
            json!({"error": format!(
                "{} は従量課金。executor か task_plane の quota に費用上限（max_usd_per_day/month）がない限り使わない",
                selection.executor)}),
        ));
    }
    let reservation = plane
        .ledger
        .reserve(&spec.name, &spec.quota, &total_quota, unix_now())
        .map_err(|e| (429, json!({"error": e})))?;
    Ok(Admission {
        executor,
        reservation,
    })
}

fn start_admitted_task(
    shared: &Shared,
    plane: &Arc<TaskPlane>,
    start: Start,
    admission: Admission,
    workflow: Option<(workflow::RunCheck, RunSlot)>,
) -> Result<Value, (u16, Value)> {
    let Admission {
        executor,
        reservation,
    } = admission;
    // A sub-task is admitted only inside the depth, fan-out and spend caps;
    // a denial refunds the reservation and is audited.
    let mut budget = match check_sub_agent_budget(shared, plane, &start.lineage) {
        Ok(pass) => pass,
        Err(error) => {
            plane.ledger.settle(&reservation, None, None, true);
            return Err(error);
        }
    };
    let spec = executor.spec();
    let selection = start.selection;
    let model_ref = selection
        .model
        .as_deref()
        .map(|m| format!("{}:{m}", selection.executor));
    let mut detail = json!({
        "plane": "task",
        "task_kind": start.request.kind.as_str(),
        "lane": start.request.kind.lane(),
        "executor": selection.executor,
        "protocol": spec.protocol.as_str(),
        "model": selection.model,
        "model_ref": model_ref,
        "billing": selection.billing.as_str(),
        "billing_source": selection.billing_source,
        "routing": selection.reason,
        "shadow_routing": start.shadow_choice,
        "warnings": selection.warnings,
        "workspace": start.workspace_name,
        "permissions": start.request.permissions.as_str(),
        "continues": start.continues,
        "eval": start.eval.as_ref().map(|(run, case)| json!({"run_id": run, "case": case.id})),
        "worktree": start.reuse_worktree.as_ref().map(|w| w.path.display().to_string()),
        "branch": start.reuse_worktree.as_ref().map(|w| w.branch.clone()),
        "base_commit": start.reuse_worktree.as_ref().map(|w| w.base.clone()),
        "parent_id": start.lineage.parent_id,
        "depth": start.lineage.depth,
    });
    if let Some((check, _)) = &workflow {
        detail["workflow_id"] = json!(check.workflow_id);
        detail["workflow_step"] = json!(check.step_id);
    }
    let new = NewTask {
        title: &start.title,
        kind: "delegated",
        node: &shared.config.node.id,
        owner: &start.by,
        status: TaskStatus::Waiting,
        depends_on: start.depends_on,
        detail,
    };
    let (check, slot, task_id) = if let Some((check, slot)) = workflow {
        let id = start.request.task_id.clone();
        if !shared.tasks.create_named(&shared.spool, new, &id) {
            plane.ledger.settle(&reservation, None, None, true);
            return Err((409, json!({"error": "workflow attempt already exists"})));
        }
        (Some(check), Some(slot), id)
    } else {
        (None, None, shared.tasks.create(&shared.spool, new))
    };
    // A root is its own root; a sub-task keeps the root it was given.
    let lineage = TaskLineage {
        root_id: Some(
            start
                .lineage
                .root_id
                .clone()
                .unwrap_or_else(|| task_id.clone()),
        ),
        parent_id: start.lineage.parent_id.clone(),
        depth: start.lineage.depth,
    };
    budget.lineage = lineage.clone();
    audit_budget(
        &shared.spool,
        "admitted",
        Some(&task_id),
        &budget,
        &plane.budget(),
        None,
    );
    shared.tasks.update(
        &shared.spool,
        &task_id,
        None,
        None,
        Some(json!({
            "root_id": lineage.root_id,
            "parent_id": lineage.parent_id,
            "depth": lineage.depth,
            "budget": {
                "max_depth": plane.budget().max_depth,
                "max_children_per_root": plane.budget().max_children_per_root,
                "max_usd_per_root": plane.budget().max_usd_per_root,
            },
        })),
    );
    let mut request = start.request;
    request.task_id.clone_from(&task_id);
    let cancel = Arc::new(AtomicBool::new(false));
    plane
        .running
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(task_id.clone(), Arc::clone(&cancel));
    let reply = json!({
        "task_id": task_id,
        "status": "waiting",
        "executor": selection.executor,
        "model": selection.model.clone().unwrap_or_else(|| "(harness default)".to_owned()),
        "billing": selection.billing.as_str(),
        "routing": selection.reason,
        "warnings": selection.warnings,
        "root_id": lineage.root_id,
        "depth": lineage.depth,
        "message": "タスクに回した。結果は task_status で確認できる（完了を待たずに会話を続けてよい）",
    });
    let job = Job {
        plane: Arc::clone(plane),
        board: Arc::clone(&shared.tasks),
        spool: Arc::clone(&shared.spool),
        node: shared.config.node.id.clone(),
        executor,
        selection,
        workspace_name: start.workspace_name,
        request,
        cancel,
        by: start.by,
        reservation: reservation.clone(),
        eval: start.eval,
        shadow_choice: start.shadow_choice,
        workflow: check,
        slot,
        reuse_worktree: start.reuse_worktree,
        lineage,
    };
    let spawned = std::thread::Builder::new()
        .name(format!("task-{task_id}"))
        .spawn(move || run_job(job));
    if let Err(e) = spawned {
        plane
            .running
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&task_id);
        plane.ledger.settle(&reservation, None, None, true);
        shared.tasks.update(
            &shared.spool,
            &task_id,
            Some(TaskStatus::Failed),
            Some(("system", &format!("worker を起動できない: {e}"))),
            None,
        );
        return Err((
            500,
            json!({"error": format!("could not start worker: {e}")}),
        ));
    }
    Ok(reply)
}

/// `task_delegate`: create the task and return at once.
pub fn delegate(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    delegate_in_turn(shared, args, by, None)
}

/// [`delegate`] from inside a dialogue turn: the task follows that turn.
fn delegate_in_turn(shared: &Shared, args: &Value, by: &str, turn: Option<&str>) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => Arc::clone(p),
        Err(e) => return e,
    };
    if args.get("steps").is_some() {
        return workflow::delegate(shared, &plane, args, by, turn);
    }
    let objective = args["objective"].as_str().unwrap_or("").trim();
    if objective.is_empty() || objective.chars().count() > OBJECTIVE_CHARS {
        return (400, json!({"error": "objective must be 1..8000 chars"}));
    }
    let kind = match parse_kind(&args["kind"]) {
        Ok(k) => k,
        Err(e) => return e,
    };
    let permissions = match args["permissions"].as_str() {
        None | Some("") => TaskPermissions::ReadOnly,
        Some(p) => match TaskPermissions::parse(p) {
            Some(p) => p,
            None => return (400, json!({"error": format!("unknown permissions {p}")})),
        },
    };
    let (workspace_name, workspace) = match plane.workspace(args["workspace"].as_str()) {
        Ok(w) => w,
        Err(e) => return (400, json!({"error": e})),
    };
    if permissions != TaskPermissions::ReadOnly {
        if !plane.allows_write(&workspace_name) {
            return (
                400,
                json!({"error": format!("workspace {workspace_name} は書き込みタスクを許可していない（allow_write）")}),
            );
        }
        if permissions == TaskPermissions::AutonomousWorkspace && by != "operator" {
            return (
                403,
                json!({"error": "autonomous_workspace は操作者だけが指定できる"}),
            );
        }
        if !task_worktree::is_repo(&workspace) {
            return (
                400,
                json!({"error": "書き込みタスクの workspace は git リポジトリの最上位である必要がある"}),
            );
        }
    }
    let registry = plane.registry();
    let catalog = plane.catalog_snapshot();
    let pool = candidates(&plane, &registry, &catalog);
    let cands: Vec<ax::Candidate<'_>> = pool
        .iter()
        .map(|(e, ok)| ax::Candidate {
            spec: e.spec(),
            healthy: *ok,
        })
        .collect();
    let executor_arg = args["executor"]
        .as_str()
        .filter(|e| !e.is_empty() && *e != "auto");
    let model_arg = args["model"].as_str().filter(|m| !m.trim().is_empty());
    let (selection, shadow_choice) =
        select_task(&plane, kind, executor_arg, model_arg, &cands, &catalog);
    let selection = match selection {
        Ok(s) => s,
        Err(e) => return (400, json!({"error": e})),
    };
    let mut context = strings(&args["context"], LIST_ITEMS, ax::policy::CONTEXT_CHARS);
    let mut budget = CONTEXT_TOTAL_CHARS;
    context.retain_mut(|c| {
        let n = c.chars().count();
        if n > budget {
            return false;
        }
        budget -= n;
        true
    });
    let depends_on: Vec<String> = if by == "operator" {
        Vec::new()
    } else {
        turn.map(str::to_owned).into_iter().collect()
    };
    let request = TaskRequest {
        task_id: String::new(),
        kind,
        objective: objective.to_owned(),
        success_criteria: strings(&args["success_criteria"], LIST_ITEMS, ITEM_CHARS),
        workspace,
        context,
        constraints: strings(&args["constraints"], LIST_ITEMS, ITEM_CHARS),
        permissions,
        model: selection.model.clone(),
        resume_session: None,
    };
    let lineage = match parent_lineage(shared, args) {
        Ok(lineage) => lineage,
        Err(error) => return error,
    };
    let start = Start {
        title: format!("委譲: {objective}"),
        request,
        workspace_name,
        selection,
        depends_on,
        by: by.to_owned(),
        continues: None,
        eval: None,
        shadow_choice,
        reuse_worktree: None,
        lineage,
    };
    match start_task(shared, &plane, start) {
        Ok(reply) => (200, reply),
        Err(e) => e,
    }
}

/// `task_continue`: a follow-up instruction in the session of a finished
/// task, on the same harness, model, workspace and permissions.
pub fn continue_task(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    let Ok(_guard) = shared.workspace_mutation.try_lock() else {
        return (
            409,
            json!({"error": "workspace validation/application in progress"}),
        );
    };
    let plane = match plane(shared) {
        Ok(p) => Arc::clone(p),
        Err(e) => return e,
    };
    let original = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let instruction = args["instruction"].as_str().unwrap_or("").trim();
    if instruction.is_empty() || instruction.chars().count() > OBJECTIVE_CHARS {
        return (400, json!({"error": "instruction must be 1..8000 chars"}));
    }
    if !matches!(
        original.status,
        TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
    ) {
        return (
            409,
            json!({"error": format!("{} はまだ終わっていない", original.id)}),
        );
    }
    let detail = &original.detail;
    // The session id comes from the run's result; a task cut before its
    // result was written (restart) still carries `external_session_id`.
    let session = plane
        .load_result(&original.id)
        .and_then(|r| r["session_id"].as_str().map(str::to_owned))
        .or_else(|| detail["external_session_id"].as_str().map(str::to_owned))
        .filter(|s| !s.is_empty());
    let Some(session) = session else {
        return (
            409,
            json!({"error": "外部セッション id がないため続けられない（Devin は protocol: acp が必要）"}),
        );
    };
    let executor_name = detail["executor"].as_str().unwrap_or("");
    let Some(executor) = plane.registry().get(executor_name) else {
        return (
            400,
            json!({"error": format!("executor {executor_name} は設定から外れている")}),
        );
    };
    if !executor.can_resume() {
        return (
            400,
            json!({"error": format!("{executor_name} はセッションを継続できない")}),
        );
    }
    let (workspace_name, workspace) = match plane.workspace(detail["workspace"].as_str()) {
        Ok(w) => w,
        Err(e) => return (400, json!({"error": e})),
    };
    let kind = parse_kind(&detail["task_kind"]).unwrap_or(TaskKind::General);
    let permissions = detail["permissions"]
        .as_str()
        .and_then(TaskPermissions::parse)
        .unwrap_or_default();
    let model = detail["model"].as_str().map(str::to_owned);
    let billing =
        serde_json::from_value(detail["billing"].clone()).unwrap_or(AgentBilling::Unknown);
    let selection = ax::Selection {
        executor: executor_name.to_owned(),
        model: model.clone(),
        billing,
        billing_source: "continued".to_owned(),
        reason: format!("継続: {}", original.id),
        warnings: Vec::new(),
    };
    let request = TaskRequest {
        task_id: String::new(),
        kind,
        objective: instruction.to_owned(),
        success_criteria: Vec::new(),
        workspace,
        context: strings(&args["context"], LIST_ITEMS, ax::policy::CONTEXT_CHARS),
        constraints: Vec::new(),
        permissions,
        model,
        resume_session: Some(session),
    };
    // A write task continues in its own worktree, one task at a time.
    let reuse_worktree = match (
        detail["worktree"].as_str(),
        detail["branch"].as_str(),
        detail["base_commit"].as_str(),
    ) {
        (Some(path), Some(branch), Some(base)) => {
            let path = PathBuf::from(path);
            if !path.is_dir() {
                return (
                    409,
                    json!({"error": "この作業の worktree は反映または破棄済み"}),
                );
            }
            if worktree_busy(shared, &path.display().to_string()) {
                return (
                    409,
                    json!({"error": "同じ worktree で別のタスクが動いている"}),
                );
            }
            Some(Worktree {
                path,
                branch: branch.to_owned(),
                base: base.to_owned(),
            })
        }
        _ => None,
    };
    let start = Start {
        title: format!("継続: {instruction}"),
        request,
        workspace_name,
        selection,
        depends_on: vec![original.id.clone()],
        by: by.to_owned(),
        continues: Some(original.id.clone()),
        eval: None,
        shadow_choice: None,
        reuse_worktree,
        lineage: TaskLineage {
            root_id: Some(
                TaskLineage::from_detail(detail)
                    .root_id
                    .unwrap_or_else(|| original.id.clone()),
            ),
            parent_id: Some(original.id.clone()),
            depth: TaskLineage::from_detail(detail).depth.saturating_add(1),
        },
    };
    match start_task(shared, &plane, start) {
        Ok(reply) => (200, reply),
        Err(e) => e,
    }
}

fn run_job(job: Job) {
    let Job {
        plane,
        board,
        spool,
        node,
        executor,
        selection,
        workspace_name,
        request,
        cancel,
        by,
        reservation,
        eval,
        shadow_choice,
        workflow,
        slot,
        reuse_worktree,
        lineage,
    } = job;
    let mut request = request;
    let task_id = request.task_id.clone();
    let _running = RunningTask {
        plane: &plane,
        task_id: &task_id,
    };
    let spec = executor.spec().clone();
    let finish = |status: TaskStatus, note: &str, detail: Value| {
        board.update(
            &spool,
            &task_id,
            Some(status),
            Some(("system", note)),
            Some(detail),
        );
    };
    let slot = slot.or_else(|| {
        plane
            .acquire(&spec, &cancel)
            .then(|| RunSlot::new(&plane, &spec.name))
    });
    let Some(slot) = slot.filter(|_| !cancel.load(Ordering::Relaxed)) else {
        plane.ledger.settle(&reservation, None, None, true);
        finish(TaskStatus::Cancelled, "開始前に取り消された", json!({}));
        return;
    };
    // A preceding queued task may have discovered expired credentials
    // while this one waited for its slot. Do not run the same broken executor.
    if plane.auth_retry_after(&spec.name).is_some() {
        drop(slot);
        plane.ledger.settle(&reservation, None, None, true);
        finish(
            TaskStatus::Failed,
            "executor authentication failed while queued; use direct tools or repair authentication",
            json!({"authentication_blocked":true}),
        );
        return;
    }
    let started_at = unix_now();
    board.update(
        &spool,
        &task_id,
        Some(TaskStatus::InProgress),
        Some(("system", &format!("{} で開始", spec.name))),
        Some(json!({"started": iso8601(started_at)})),
    );
    // The workspace itself must come out of every task unchanged; a write
    // task works in its own worktree instead.
    let main_workspace = request.workspace.clone();
    let before = tree_state(&main_workspace);
    let writes = request.permissions != TaskPermissions::ReadOnly;
    let worktree = if writes {
        let made = match reuse_worktree {
            Some(wt) => Ok(wt),
            None => task_worktree::create(
                &main_workspace,
                &plane.worktrees_dir.join(&workspace_name),
                &task_id,
            ),
        };
        match made {
            Ok(wt) => {
                board.update(
                    &spool,
                    &task_id,
                    None,
                    Some(("system", &format!("worktree {} で作業", wt.branch))),
                    Some(json!({"worktree": wt.path.display().to_string(),
                                "branch": wt.branch, "base_commit": wt.base})),
                );
                request.workspace.clone_from(&wt.path);
                Some(wt)
            }
            Err(e) => {
                drop(slot);
                plane.ledger.settle(&reservation, None, None, true);
                finish(
                    TaskStatus::Failed,
                    &format!("worktree を作れない: {e}"),
                    json!({}),
                );
                return;
            }
        }
    } else {
        None
    };
    let mut last_note = Instant::now();
    let mut tool_calls: u64 = 0;
    let mut on_event = |event: TaskEvent| match event {
        TaskEvent::Session { id } => {
            board.update(
                &spool,
                &task_id,
                None,
                None,
                Some(json!({"external_session_id": id})),
            );
        }
        TaskEvent::Tool { name, finished } => {
            if finished {
                tool_calls += 1;
            }
            if last_note.elapsed() >= NOTE_EVERY {
                last_note = Instant::now();
                board.update(
                    &spool,
                    &task_id,
                    None,
                    Some(("system", &format!("tool: {name}（完了 {tool_calls} 回）"))),
                    Some(json!({"tool_calls": tool_calls})),
                );
            }
        }
        TaskEvent::Note { text } => {
            if last_note.elapsed() >= NOTE_EVERY {
                last_note = Instant::now();
                board.update(&spool, &task_id, None, Some(("system", &text)), None);
            }
        }
    };
    let outcome: TaskOutcome = executor.run(&request, &cancel, &mut on_event);
    plane.record_auth_outcome(&spec.name, &outcome);
    drop(slot);
    let after = tree_state(&main_workspace);
    let (main_changes, tree_changed) = match (&before, &after) {
        (Some(b), Some(a)) => tree_changes(b, a),
        _ => (Vec::new(), false),
    };
    let violation = tree_changed;
    // A write task's result is its branch: commit what was left, keep the
    // patch next to the evidence.
    let (files_changed, diff_stat, patch_path, capture_error, candidate_head) = match &worktree {
        Some(wt) => match task_worktree::capture(
            wt,
            &format!("task {task_id}: {}", clip(&request.objective, 72)),
        ) {
            Ok(c) => {
                let patch = plane.results_dir.join(format!("{task_id}.patch"));
                let _ = std::fs::create_dir_all(&plane.results_dir);
                let _ = atomic_write(&patch, c.patch.as_bytes());
                (
                    c.files,
                    Some(c.diff_stat),
                    Some(patch.display().to_string()),
                    None,
                    Some(c.head),
                )
            }
            Err(e) => (Vec::new(), None, None, Some(e), None),
        },
        None => (main_changes.clone(), None, None, None, None),
    };
    let finished_at = unix_now();
    let evidence_id = format!("ev-task-{task_id}");
    let verification = workflow.as_ref().map(|check| {
        outcome.end == RunEnd::Succeeded && !violation && check.verify(&outcome.summary)
    });
    let mut status = if violation || capture_error.is_some() {
        TaskStatus::Failed
    } else {
        match outcome.end {
            RunEnd::Succeeded if verification == Some(false) => TaskStatus::Failed,
            RunEnd::Succeeded => TaskStatus::Done,
            RunEnd::Cancelled => TaskStatus::Cancelled,
            RunEnd::Failed | RunEnd::TimedOut => TaskStatus::Failed,
        }
    };
    // Cost: what the harness reported, else an estimate from listed prices
    // for metered models; otherwise unknown.
    let catalog = plane.catalog_snapshot();
    let entry = catalog.executors.get(&spec.name);
    let tokens = {
        let u = &outcome.usage;
        (!u.is_empty()).then(|| u.input_tokens.unwrap_or(0) + u.output_tokens.unwrap_or(0))
    };
    #[allow(clippy::cast_precision_loss)]
    let estimated_usd = match (outcome.reported_cost_usd, selection.billing) {
        (None, AgentBilling::Metered) => selection
            .model
            .as_deref()
            .and_then(|m| entry.and_then(|e| e.find(m)))
            .and_then(|d| d.usd_per_mtok)
            .zip(outcome.usage.input_tokens.zip(outcome.usage.output_tokens))
            .map(|((pi, po), (ti, to))| (ti as f64 * pi + to as f64 * po) / 1_000_000.0),
        _ => None,
    };
    // Plan-covered work costs nothing extra; only metered/unknown usage is
    // money this ledger must account for.
    let ledger_usd = outcome
        .reported_cost_usd
        .or(estimated_usd)
        .or(match selection.billing {
            AgentBilling::Local
            | AgentBilling::FreeTier
            | AgentBilling::Subscription
            | AgentBilling::IncludedCredit => Some(0.0),
            AgentBilling::Metered | AgentBilling::Unknown => None,
        });
    plane.ledger.settle(&reservation, ledger_usd, tokens, false);
    let grade = eval.as_ref().map(|(run, case)| {
        ax::history::grade(
            run,
            case,
            status == TaskStatus::Done,
            &outcome.summary,
            files_changed.len(),
        )
    });
    let lineage_value = json!({
        "root_id": lineage.root_id.clone(),
        "parent_id": lineage.parent_id.clone(),
        "depth": lineage.depth,
    });
    let provenance_value = json!({
        "node": node,
        "requested_by": by,
        "workspace": workspace_name,
        "permissions": request.permissions.as_str(),
        "routing": selection.reason,
        "shadow_routing": shadow_choice,
        "root_id": lineage.root_id.clone(),
        "parent_id": lineage.parent_id.clone(),
        "depth": lineage.depth,
        "harness_version": entry.and_then(|c| c.harness_version.clone()),
        "started_at": iso8601(started_at),
        "finished_at": iso8601(finished_at),
    });
    let mut record = json!({
        "evidence_id": evidence_id,
        "kind": "external_task_result",
        // What an outside agent reported. Not testimony, not a belief.
        "trust": "external_content",
        "task_id": task_id,
        "status": status,
        "end": outcome.end,
        "objective": request.objective,
        "task_kind": request.kind.as_str(),
        "executor": spec.name,
        "adapter": spec.adapter.as_str(),
        "protocol": spec.protocol.as_str(),
        "model": selection.model,
        "model_ref": selection.model.as_deref().map(|m| format!("{}:{m}", spec.name)),
        "billing": selection.billing.as_str(),
        "session_id": outcome.session_id,
        "continued_session": request.resume_session,
        "summary": outcome.summary,
        "error": outcome.error,
        "files_changed": files_changed,
        "workspace_checked": before.is_some() && after.is_some(),
        // The workspace changed during the task: outside the worktree for a
        // write task, at all for a read-only one.
        "read_only_violation": violation,
        "tests": [],
        "tool_activity": outcome.tool_activity,
        "usage": outcome.usage,
        // `null` = not reported by the harness; never read as zero.
        "cost": {"reported_usd": outcome.reported_cost_usd, "estimated_usd": estimated_usd,
                 "billing": selection.billing.as_str()},
        "duration_ms": outcome.duration_ms,
        "exit_code": outcome.exit_code,
        "eval": grade,
        "lineage": lineage_value,
        "provenance": provenance_value,
    });
    // Write tasks: where the work is.
    record["worktree"] = json!(worktree.as_ref().map(|w| w.path.display().to_string()));
    record["branch"] = json!(worktree.as_ref().map(|w| w.branch.clone()));
    record["base_commit"] = json!(worktree.as_ref().map(|w| w.base.clone()));
    record["candidate_head"] = json!(candidate_head);
    record["diff_stat"] = json!(diff_stat);
    record["patch"] = json!(patch_path);
    if let Some(check) = &workflow {
        record["workflow"] = json!({"id": check.workflow_id, "step": check.step_id,
            "artifact_check_passed": verification});
    }
    // Ingest as attributed external evidence (report, diff, log) into the
    // evidence library. This is evidence, never belief: the manifest states
    // that it does not count as validation, and a failure to ingest is
    // recorded rather than turning the harness's own claim into proof.
    match plane.evidence.ingest(&record, finished_at) {
        Ok(outcome) => {
            record["evidence_ingest"] = outcome.summary();
            let _ = spool.append_sync("logs/task-evidence", outcome.manifest.workspace_item());
        }
        Err(error) => {
            record["evidence_ingest"] = json!({
                "error": error.to_string(),
                "counts_as_validation": false,
            });
        }
    }
    let stored = plane.store_result(&spool, &record);
    if workflow.is_some() && !stored {
        status = TaskStatus::Failed;
    }
    if outcome.end != RunEnd::Cancelled {
        // Verified completion only: a harness's own "succeeded" text never
        // gets here unless the normal workspace/artifact checks passed.
        plane.record_executor_outcome(
            &spec.name,
            status == TaskStatus::Done,
            Some(outcome.duration_ms),
        );
        // Per-lane routing evidence: success is the verified outcome, and
        // quality is the deterministic evaluation grade when one exists.
        plane.observe_lane_outcome(
            request.kind.lane(),
            &spec.name,
            selection.model.as_deref(),
            status == TaskStatus::Done,
            grade
                .as_ref()
                .map(|grade| f64::from(u8::from(grade.passed))),
        );
    }
    if outcome.end != RunEnd::Cancelled {
        let history = HistoryRecord {
            task_id: task_id.clone(),
            at: finished_at,
            task_kind: request.kind,
            executor: spec.name.clone(),
            model: selection.model.clone(),
            billing: selection.billing,
            succeeded: status == TaskStatus::Done,
            duration_ms: outcome.duration_ms,
            tool_calls: outcome.tool_activity.len() as u64,
            tokens,
            usd: outcome.reported_cost_usd.or(estimated_usd),
            files_touched: files_changed.len(),
            eval: grade.clone(),
            shadow_choice: shadow_choice.clone(),
            root_id: lineage.root_id.clone(),
            parent_id: lineage.parent_id.clone(),
            depth: lineage.depth,
        };
        plane.history.record(&history);
        let _ = spool.append_sync(
            "logs/task-history",
            serde_json::to_value(&history).unwrap_or(Value::Null),
        );
    }
    // Evaluation branches are graded, not applied.
    if let (Some(wt), Some(_)) = (&worktree, &eval) {
        let _ = task_worktree::remove(&main_workspace, &wt.path, &wt.branch, true);
    }
    let note = if workflow.is_some() && !stored {
        "workflow result could not be saved".to_owned()
    } else if violation {
        format!(
            "workspace 本体が変更された（隔離違反）: {}",
            main_changes.join(", ")
        )
    } else if let Some(error) = &capture_error {
        format!("変更を記録できない: {error}")
    } else if let Some(error) = &outcome.error {
        clip(error, 300)
    } else if verification == Some(false) && outcome.end == RunEnd::Succeeded {
        "workflow result did not pass artifact checks".to_owned()
    } else {
        clip(&outcome.summary, 300)
    };
    finish(
        status,
        &note,
        json!({
            "result_evidence_id": evidence_id,
            "duration_ms": outcome.duration_ms,
            "tool_calls": outcome.tool_activity.len(),
            "usage": outcome.usage,
            "reported_cost_usd": outcome.reported_cost_usd,
            "estimated_cost_usd": estimated_usd,
            "files_changed": files_changed,
            "diff_stat": diff_stat,
            "eval_passed": grade.as_ref().map(|g| g.passed),
            "candidate_head": candidate_head,
        }),
    );
}

fn delegated(shared: &Shared, args: &Value) -> Result<crate::tasks::Task, (u16, Value)> {
    let id = args["id"]
        .as_str()
        .or_else(|| args["task_id"].as_str())
        .unwrap_or("")
        .trim();
    match shared.tasks.get(id) {
        Some(t) if t.kind == "delegated" => Ok(t),
        Some(_) => Err((400, json!({"error": format!("{id} は委譲タスクではない")}))),
        None => Err((404, json!({"error": format!("no task {id}")}))),
    }
}

/// `task_status`: progress, and the result once finished.
pub fn status(shared: &Shared, args: &Value) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let task = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let view = task.view();
    let mut reply = json!({
        "task_id": task.id,
        "status": task.status,
        "title": task.title,
        "executor": view["detail"]["executor"],
        "model": view["detail"]["model"],
        "external_session_id": view["detail"]["external_session_id"],
        "billing": view["detail"]["billing"],
        "root_id": view["detail"]["root_id"],
        "parent_id": view["detail"]["parent_id"],
        "depth": view["detail"]["depth"],
        "created": view["created"],
        "duration_secs": view["duration_secs"],
        "notes": task.notes.iter().rev().take(5).rev().map(|n| json!({
            "at": iso8601(n.at), "by": n.by, "text": n.text})).collect::<Vec<_>>(),
    });
    if let Some(result) = plane.load_result(&task.id) {
        reply["result"] = json!({
            "evidence_id": result["evidence_id"],
            "summary": clip(result["summary"].as_str().unwrap_or(""), STATUS_SUMMARY_CHARS),
            "error": result["error"],
            "files_changed": result["files_changed"],
            "read_only_violation": result["read_only_violation"],
            "branch": result["branch"],
            "diff_stat": result["diff_stat"],
            "usage": result["usage"],
            "cost": result["cost"],
            "session_id": result["session_id"],
            "duration_ms": result["duration_ms"],
        });
        // The ingested bundle is external evidence with provenance; it is
        // never validation of the result.
        reply["result"]["evidence"] = result["evidence_ingest"].clone();
        reply["note"] = json!(
            "外部エージェントの報告であり確定した事実ではない。必要なら根拠を確認してから使う"
        );
    }
    (200, reply)
}

/// `task_cancel`: stop a queued or running delegated task.
pub fn cancel(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let task = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    // The board status is the durable truth — `running` lags a finished
    // task by a few instructions, so check this first.
    if task.status.finished() {
        return (
            409,
            json!({"error": format!("{} はすでに {:?} です", task.id, task.status)}),
        );
    }
    let flag = plane
        .running
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&task.id)
        .cloned();
    let Some(flag) = flag else {
        return (
            409,
            json!({"error": format!("{} は実行中ではない（{:?}）", task.id, task.status)}),
        );
    };
    flag.store(true, Ordering::Relaxed);
    shared.tasks.update(
        &shared.spool,
        &task.id,
        None,
        Some((by, "取り消しを要求")),
        None,
    );
    (200, json!({"task_id": task.id, "cancelling": true}))
}

/// `agent_models`: the cached catalog, filtered. Never blocks on discovery.
pub fn models(shared: &Shared, args: &Value) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let registry = plane.registry();
    let catalog = plane.catalog_snapshot();
    let only = args["executor"]
        .as_str()
        .filter(|e| !e.is_empty() && *e != "auto");
    let query = args["query"]
        .as_str()
        .map(str::to_lowercase)
        .filter(|q| !q.is_empty());
    let billing = args["billing"].as_str().filter(|b| !b.is_empty());
    let auto_only = args["auto_eligible"].as_bool().unwrap_or(false);
    let limit = usize::try_from(args["limit"].as_u64().unwrap_or(40).clamp(1, 200)).unwrap_or(40);
    let mut executors = Vec::new();
    let mut models = Vec::new();
    let mut matched = 0usize;
    let mut pending = false;
    for executor in registry.all() {
        let spec = executor.spec();
        if only.is_some_and(|o| o != spec.name) {
            continue;
        }
        let health = executor.health();
        let entry = catalog.executors.get(&spec.name);
        if entry.is_none() && health.ok {
            pending = true;
        }
        executors.push(json!({
            "executor": spec.name,
            "adapter": spec.adapter.as_str(),
            "ok": health.ok && plane.auth_retry_after(&spec.name).is_none(),
            "auth_retry_after": plane.auth_retry_after(&spec.name),
            "detail": health.detail,
            "default_model": spec.default_model,
            "default_billing": spec.default_billing.as_str(),
            "prefer_for": spec.prefer_for,
            "models": entry.map(|e| e.models.len()),
            "checked": entry.filter(|e| e.checked_at > 0).map(|e| iso8601(e.checked_at)),
            "error": entry.and_then(|e| e.error.clone()),
        }));
        for m in entry.into_iter().flat_map(|e| &e.models) {
            if billing.is_some_and(|b| b != m.billing.as_str())
                || (auto_only && !m.billing.auto_eligible())
            {
                continue;
            }
            if let Some(q) = &query {
                let hay = format!(
                    "{} {} {}",
                    m.id.model,
                    m.aliases.join(" "),
                    m.label.as_deref().unwrap_or("")
                )
                .to_lowercase();
                if !hay.contains(q.as_str()) {
                    continue;
                }
            }
            matched += 1;
            if models.len() >= limit {
                continue;
            }
            let caps = m.capabilities;
            let tags: Vec<&str> = [
                (caps.reasoning, "reasoning"),
                (caps.vision, "vision"),
                (caps.tools, "tools"),
                (caps.long_context, "long_context"),
                (caps.fast, "fast"),
            ]
            .into_iter()
            .filter_map(|(on, tag)| on.then_some(tag))
            .collect();
            models.push(json!({
                "ref": m.id.to_string(),
                "aliases": m.aliases,
                "label": m.label,
                "billing": m.billing.as_str(),
                "context_tokens": m.context_tokens,
                "capabilities": tags,
                "available": m.available,
            }));
        }
    }
    if pending {
        plane.request_refresh();
    }
    (
        200,
        json!({
            "executors": executors,
            "models": models,
            "matched": matched,
            "truncated": matched > models.len(),
            "discovery_pending": pending,
            "hint": "task_delegate の model には ref（executor:model）をそのまま渡せる。metered/unknown は自動選択されない",
        }),
    )
}

/// Whether a queued or running task works in `worktree`.
fn worktree_busy(shared: &Shared, worktree: &str) -> bool {
    shared.tasks.list(false).iter().any(|t| {
        t["kind"] == "delegated"
            && t["detail"]["worktree"].as_str() == Some(worktree)
            && matches!(t["status"].as_str(), Some("waiting" | "in_progress"))
    })
}

/// `apply` / `discard` (operator): merge a finished write task's branch
/// into its workspace (`--no-ff`, clean tree only), or drop it.
pub fn worktree_action(shared: &Shared, args: &Value, by: &str, apply: bool) -> (u16, Value) {
    let Ok(_guard) = shared.workspace_mutation.try_lock() else {
        return (
            409,
            json!({"error": "workspace validation/application in progress"}),
        );
    };
    worktree_action_locked(shared, args, by, apply)
}

pub(crate) fn worktree_action_locked(
    shared: &Shared,
    args: &Value,
    by: &str,
    apply: bool,
) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if by != "operator" {
        return (403, json!({"error": "反映・破棄は操作者だけが行う"}));
    }
    let task = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let (Some(path), Some(branch)) = (
        task.detail["worktree"].as_str(),
        task.detail["branch"].as_str(),
    ) else {
        return (400, json!({"error": "書き込みタスクではない"}));
    };
    if !matches!(
        task.status,
        TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
    ) {
        return (409, json!({"error": "タスクがまだ終わっていない"}));
    }
    if worktree_busy(shared, path) {
        return (
            409,
            json!({"error": "この worktree で続きのタスクが動いている"}),
        );
    }
    let (_, workspace) = match plane.workspace(task.detail["workspace"].as_str()) {
        Ok(w) => w,
        Err(e) => return (400, json!({"error": e})),
    };
    let path = PathBuf::from(path);
    if !path.is_dir() {
        return (409, json!({"error": "既に反映または破棄されている"}));
    }
    let merged = if apply {
        match task_worktree::apply(
            &workspace,
            branch,
            &format!("Merge task {} ({})", task.id, clip(&task.title, 60)),
        ) {
            Ok(commit) => Some(commit),
            Err(e) => return (409, json!({"error": e})),
        }
    } else {
        None
    };
    // After a merge the branch is part of the workspace history; after a
    // discard it goes. The patch stays with the evidence either way.
    if let Err(e) = task_worktree::remove(&workspace, &path, branch, true) {
        return (500, json!({"error": e}));
    }
    let note = match &merged {
        Some(commit) => format!("workspace に反映: {}", &commit[..commit.len().min(12)]),
        None => "worktree とブランチを破棄".to_owned(),
    };
    shared.tasks.update(
        &shared.spool,
        &task.id,
        None,
        Some((by, &note)),
        Some(json!({"applied": merged, "discarded": merged.is_none()})),
    );
    (
        200,
        json!({"ok": true, "task_id": task.id, "merged": merged}),
    )
}

/// `feedback` (operator): accept or reject a result; history-based
/// routing weighs it above the harness's own success report.
pub fn feedback(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if by != "operator" {
        return (403, json!({"error": "feedback is the operator's"}));
    }
    let task = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    let Some(verdict) = args["verdict"].as_str().and_then(Verdict::parse) else {
        return (400, json!({"error": "verdict must be accept or reject"}));
    };
    let note = args["note"].as_str().map(|n| clip(n, ITEM_CHARS));
    plane.history.feedback(&Feedback {
        task_id: task.id.clone(),
        at: unix_now(),
        verdict,
        note: note.clone(),
        source: FeedbackSource::Operator,
    });
    let text = format!(
        "{}{}",
        if verdict == Verdict::Accept {
            "採用"
        } else {
            "不採用"
        },
        note.map(|n| format!(": {n}")).unwrap_or_default()
    );
    shared.tasks.update(
        &shared.spool,
        &task.id,
        None,
        Some((by, &text)),
        Some(json!({"feedback": verdict})),
    );
    (
        200,
        json!({"ok": true, "task_id": task.id, "verdict": verdict}),
    )
}

/// `review`: the individual's judgement of a finished task, collected by
/// the continuity node (`task_review`) after the task ended. Recorded once
/// per task; `unrated` marks it reviewed without a verdict. A verdict
/// counts in the statistics unless the operator gives their own.
/// Reachable only through the node-authenticated `/v1/agents`, never as a
/// model tool: the individual judges in a host-run review turn.
pub fn review(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    if by != "operator" {
        return (403, json!({"error": "reviews are recorded by the host"}));
    }
    let task = match delegated(shared, args) {
        Ok(t) => t,
        Err(e) => return e,
    };
    if !matches!(task.status, TaskStatus::Done | TaskStatus::Failed) {
        return (409, json!({"error": "task has not finished"}));
    }
    if task.detail.get("review").is_some_and(|r| !r.is_null()) {
        return (409, json!({"error": "task was already reviewed"}));
    }
    let verdict = match args["verdict"].as_str() {
        Some("unrated") => None,
        Some(v) => match Verdict::parse(v) {
            Some(v) => Some(v),
            None => {
                return (
                    400,
                    json!({"error": "verdict must be accept, reject or unrated"}),
                );
            }
        },
        None => {
            return (
                400,
                json!({"error": "verdict must be accept, reject or unrated"}),
            );
        }
    };
    let note = args["note"].as_str().map(|n| clip(n, ITEM_CHARS));
    let at = unix_now();
    if let Some(verdict) = verdict {
        plane.history.feedback(&Feedback {
            task_id: task.id.clone(),
            at,
            verdict,
            note: note.clone(),
            source: FeedbackSource::Mio,
        });
    }
    let label = match verdict {
        Some(Verdict::Accept) => "採用",
        Some(Verdict::Reject) => "不採用",
        None => "保留",
    };
    shared.tasks.update(
        &shared.spool,
        &task.id,
        None,
        Some((
            "mio",
            &format!(
                "澪の評価: {label}{}",
                note.as_deref()
                    .map(|n| format!(" — {n}"))
                    .unwrap_or_default()
            ),
        )),
        Some(json!({"review": {"verdict": verdict, "note": note, "at": iso8601(at)}})),
    );
    (
        200,
        json!({"ok": true, "task_id": task.id, "verdict": verdict}),
    )
}

fn stats_view(records: &[HistoryRecord], feedback: &[Feedback]) -> Vec<Value> {
    ax::history::stats(records, feedback)
        .into_iter()
        .map(|row| serde_json::to_value(row).unwrap_or(Value::Null))
        .collect()
}

/// `stats`: outcomes per task kind × executor × model.
pub fn stats(shared: &Shared) -> (u16, Value) {
    match plane(shared) {
        Ok(p) => {
            let history = p.history.snapshot();
            (
                200,
                json!({"routing_mode": p.config.routing_mode.as_str(),
                       "min_samples": p.config.history_min_samples,
                       "stats": stats_view(&history.records, &history.feedback)}),
            )
        }
        Err(e) => e,
    }
}

fn battery(plane: &TaskPlane) -> Result<Battery, String> {
    match &plane.config.battery_file {
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| format!("{}: {e}", path.display()))
            .and_then(|t| Battery::parse(&t)),
        None => Ok(Battery::default_battery()),
    }
}

/// `eval` (operator): run the battery on each target (`executor` or
/// `executor:model`), as ordinary queued, quota-checked tasks.
pub fn eval(shared: &Shared, args: &Value, by: &str) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => Arc::clone(p),
        Err(e) => return e,
    };
    if by != "operator" {
        return (
            403,
            json!({"error": "evaluation runs are started by the operator"}),
        );
    }
    let battery = match battery(&plane) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error": e})),
    };
    let targets: Vec<String> = strings(&args["targets"], 20, 200);
    if targets.is_empty() {
        return (
            400,
            json!({"error": "targets: [\"executor[:model]\", …] is required"}),
        );
    }
    let only: Vec<String> = strings(&args["cases"], 50, 40);
    let (workspace_name, workspace) = match plane.workspace(args["workspace"].as_str()) {
        Ok(w) => w,
        Err(e) => return (400, json!({"error": e})),
    };
    let writable = plane.allows_write(&workspace_name) && task_worktree::is_repo(&workspace);
    let run_id = format!("e{:x}", crate::util::unix_now_ms());
    let registry = plane.registry();
    let catalog = plane.catalog_snapshot();
    let pool = candidates(&plane, &registry, &catalog);
    let cands: Vec<ax::Candidate<'_>> = pool
        .iter()
        .map(|(e, ok)| ax::Candidate {
            spec: e.spec(),
            healthy: *ok,
        })
        .collect();
    let (mut started, mut skipped, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    for target in &targets {
        let (executor, model) = match target.split_once(':') {
            Some((e, m)) => (e, Some(m)),
            None => (target.as_str(), None),
        };
        for case in battery
            .cases
            .iter()
            .filter(|c| only.is_empty() || only.contains(&c.id))
        {
            if case.requires_write && !writable {
                skipped.push(json!({"target": target, "case": case.id,
                                    "reason": "workspace does not allow write tasks"}));
                continue;
            }
            let selection = match ax::select(case.kind, Some(executor), model, &cands, &catalog) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(json!({"target": target, "case": case.id, "error": e}));
                    continue;
                }
            };
            let request = TaskRequest {
                task_id: String::new(),
                kind: case.kind,
                objective: case.objective.clone(),
                success_criteria: case.success_criteria.clone(),
                workspace: workspace.clone(),
                context: Vec::new(),
                constraints: Vec::new(),
                permissions: if case.requires_write {
                    TaskPermissions::WorkspaceWrite
                } else {
                    TaskPermissions::ReadOnly
                },
                model: selection.model.clone(),
                resume_session: None,
            };
            let start = Start {
                title: format!("評価 {} {}: {target}", run_id, case.id),
                request,
                workspace_name: workspace_name.clone(),
                selection,
                depends_on: Vec::new(),
                by: by.to_owned(),
                continues: None,
                eval: Some((run_id.clone(), case.clone())),
                shadow_choice: None,
                reuse_worktree: None,
                lineage: TaskLineage::default(),
            };
            match start_task(shared, &plane, start) {
                Ok(reply) => started.push(json!({"target": target, "case": case.id,
                                                  "task_id": reply["task_id"]})),
                Err((_, e)) => errors.push(json!({"target": target, "case": case.id,
                                                   "error": e["error"]})),
            }
        }
    }
    (
        200,
        json!({"run_id": run_id, "battery": battery.name, "tasks": started,
               "skipped": skipped, "errors": errors}),
    )
}

/// `eval_report`: per-target results of one evaluation run.
pub fn eval_report(shared: &Shared, args: &Value) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let run_id = args["run_id"].as_str().unwrap_or("");
    let history = plane.history.snapshot();
    let pending = shared
        .tasks
        .list(true)
        .iter()
        .filter(|t| {
            t["detail"]["eval"]["run_id"].as_str() == Some(run_id)
                && !matches!(t["status"].as_str(), Some("done" | "failed" | "cancelled"))
        })
        .count();
    (
        200,
        json!({"run_id": run_id, "pending": pending,
               "targets": ax::history::eval_report(run_id, &history.records)}),
    )
}

/// `panel`: everything the desktop Task Plane panel shows, in one call.
pub fn panel(shared: &Shared) -> (u16, Value) {
    let plane = match plane(shared) {
        Ok(p) => p,
        Err(e) => return e,
    };
    // One read of the history: the operator's own verdict here (the
    // individual's is `detail.review`), the stats below.
    let history = plane.history.snapshot();
    let verdicts: HashMap<&str, Verdict> = history
        .feedback
        .iter()
        .filter(|f| f.source == FeedbackSource::Operator)
        .map(|f| (f.task_id.as_str(), f.verdict))
        .collect();
    let mut tasks: Vec<Value> = shared
        .tasks
        .list(false)
        .into_iter()
        .filter(|t| t["kind"] == "delegated")
        .collect();
    tasks.reverse();
    tasks.truncate(100);
    for task in &mut tasks {
        if let Some(notes) = task["notes"].as_array_mut() {
            let keep = notes.len().saturating_sub(5);
            notes.drain(..keep);
        }
        let id = task["id"].as_str().unwrap_or("").to_owned();
        task["result"] = plane.load_result(&id).map_or(Value::Null, |r| {
            let tools = r["tool_activity"].as_array().cloned().unwrap_or_default();
            let tail = tools[tools.len().saturating_sub(30)..].to_vec();
            json!({
                "summary": clip(r["summary"].as_str().unwrap_or(""), 2_000),
                "error": r["error"],
                "usage": r["usage"],
                "cost": r["cost"],
                "files_changed": r["files_changed"],
                "tool_activity": tail,
                "session_id": r["session_id"],
                "evidence_id": r["evidence_id"],
                "read_only_violation": r["read_only_violation"],
                "diff_stat": r["diff_stat"],
                "branch": r["branch"],
                "eval": r["eval"],
                "evidence": r["evidence_ingest"],
                "feedback": verdicts.get(id.as_str()),
            })
        });
    }
    let mut quotas: std::collections::BTreeMap<String, ax::Quota> = plane
        .registry()
        .all()
        .iter()
        .filter(|e| !e.spec().quota.is_empty())
        .map(|e| (e.spec().name.clone(), e.spec().quota.clone()))
        .collect();
    if let Some(q) = &plane.config.quota {
        quotas.insert(TOTAL.to_owned(), q.clone());
    }
    (
        200,
        json!({
            "health": plane.status(),
            "tasks": tasks,
            "ledger": plane.ledger.view(unix_now(), &quotas),
            "stats": stats_view(&history.records, &history.feedback),
        }),
    )
}

/// `agent_health`.
pub fn health(shared: &Shared) -> (u16, Value) {
    match plane(shared) {
        Ok(p) => (200, p.status()),
        Err(e) => e,
    }
}

/// `POST /v1/agents` (operator) and the individual's tools.
pub fn handle(shared: &Shared, request: &Value, by: &str) -> (u16, Value) {
    let action = request["action"].as_str().unwrap_or("health");
    if matches!(action, "status" | "cancel")
        && let Some((node, id)) = workflow::request_id(request)
    {
        if node != shared.config.node.id {
            return (404, json!({"error": "workflow belongs to another node"}));
        }
        return match plane(shared) {
            Ok(p) => workflow::inspect(shared, p, id, by, action == "cancel"),
            Err(error) => error,
        };
    }
    match action {
        "health" => health(shared),
        "models" => models(shared, request),
        "refresh" => match plane(shared) {
            Ok(p) => {
                p.request_refresh();
                (200, json!({"ok": true, "refreshing": true}))
            }
            Err(e) => e,
        },
        "delegate" => delegate(shared, request, by),
        "continue" => continue_task(shared, request, by),
        "status" => status(shared, request),
        "cancel" => cancel(shared, request, by),
        "feedback" => feedback(shared, request, by),
        "review" => review(shared, request, by),
        "apply" => worktree_action(shared, request, by, true),
        "discard" => worktree_action(shared, request, by, false),
        "stats" => stats(shared),
        "eval" => eval(shared, request, by),
        "eval_report" => eval_report(shared, request),
        "panel" => panel(shared),
        other => (400, json!({"error": format!("unknown action {other}")})),
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WorkflowRoute<'a> {
    Unpinned,
    Pinned(&'a str),
}

impl WorkflowRoute<'_> {
    pub(crate) fn allows(self, node: &str) -> bool {
        match self {
            Self::Unpinned => true,
            Self::Pinned(target) => target == node,
        }
    }

    pub(crate) fn peers(self, shared: &Shared) -> Vec<&crate::config::PeerConfig> {
        let mut peers: Vec<_> = shared
            .config
            .peers
            .iter()
            .filter(|peer| self.allows(&peer.id))
            .collect();
        if matches!(self, Self::Unpinned) {
            let health = shared.peers.read().unwrap_or_else(|p| p.into_inner());
            peers.sort_by_key(|peer| match health.get(&peer.id) {
                Some(probe) if probe.healthy => 0,
                Some(probe) if probe.checked_at != 0 => 2,
                _ => 1,
            });
        }
        peers
    }
}

fn workflow_route<'a>(action: &str, request: &'a Value) -> Option<WorkflowRoute<'a>> {
    match action {
        "delegate" if request.get("steps").is_some() => Some(
            request["workflow_node"]
                .as_str()
                .map_or(WorkflowRoute::Unpinned, WorkflowRoute::Pinned),
        ),
        "status" | "cancel" => {
            workflow::request_id(request).map(|(node, _)| WorkflowRoute::Pinned(node))
        }
        _ => None,
    }
}

pub(crate) fn workflow_tool_route<'a>(name: &str, args: &'a Value) -> Option<WorkflowRoute<'a>> {
    workflow_route(tool_action(name), args)
}

/// Operator entry point (`/v1/agents`): this node's task plane, or else
/// the first peer that has one, so a surface connected to a node without
/// executors (the Pi) still sees and drives the task plane. Returns the
/// reply and the node that served it. Forwarded requests carry
/// `local_only` so they are never forwarded again.
pub fn handle_or_forward(shared: &Shared, request: &Value, by: &str) -> (u16, Value, String) {
    let workflow = workflow_route(request["action"].as_str().unwrap_or(""), request);
    if shared.task_plane.is_some()
        && workflow.is_none_or(|route| route.allows(&shared.config.node.id))
        || request["local_only"].as_bool().unwrap_or(false)
    {
        let mut request = request.clone();
        if let Some(map) = request.as_object_mut() {
            map.remove("local_only");
        }
        let (status, reply) = handle(shared, &request, by);
        return (status, reply, shared.config.node.id.clone());
    }
    let mut forwarded = request.clone();
    forwarded["local_only"] = Value::Bool(true);
    let mut last = (
        404,
        json!({"error": "no task plane on this node or its peers"}),
    );
    let peers = workflow.map_or_else(
        || shared.config.peers.iter().collect(),
        |route| route.peers(shared),
    );
    for peer in peers {
        match crate::tools::post_peer(
            &shared.peer_url(peer),
            "/v1/agents",
            &forwarded,
            shared.token.as_deref(),
            // Task-plane actions are admission/status checks, not the
            // work itself; do not hang the caller on a wedged peer.
            Duration::from_secs(60),
        ) {
            // An unanswered workflow admission may already have committed.
            // Never turn its retry into a new workflow on a different node.
            None if workflow.is_some() => {
                return (
                    503,
                    json!({"error": "workflow node did not reply; retry on the same node", "node": peer.id}),
                    peer.id.clone(),
                );
            }
            None | Some((404, _)) => {}
            Some((status, reply)) if status == 200 => return (status, reply, peer.id.clone()),
            Some((status, reply)) if workflow.is_some() => return (status, reply, peer.id.clone()),
            Some(other) => last = other,
        }
    }
    (last.0, last.1, String::new())
}

fn tool_action(name: &str) -> &'static str {
    match name {
        "task_delegate" => "delegate",
        "task_status" => "status",
        "task_cancel" => "cancel",
        "task_continue" => "continue",
        "agent_models" => "models",
        _ => "health",
    }
}

/// Tool-call entry point: wraps replies in the tools' `ok`/`error` shape.
pub fn tool(shared: &Shared, name: &str, args: &Value, turn: Option<&str>) -> (u16, Value) {
    let action = tool_action(name);
    let mut request = if args.is_object() {
        args.clone()
    } else {
        json!({})
    };
    request["action"] = json!(action);
    let (status, reply) = if action == "delegate" {
        delegate_in_turn(shared, &request, "mio", turn)
    } else {
        handle(shared, &request, "mio")
    };
    if status == 200 {
        (200, json!({"ok": true, "result": reply}))
    } else {
        (
            200,
            json!({"ok": false, "error": reply.get("error").cloned().unwrap_or(reply)}),
        )
    }
}

/// Tool definitions (kept small: the individual needs intent, not CLI
/// details).
pub fn definitions() -> Vec<Value> {
    let f = |name: &str, description: &str, parameters: Value| {
        json!({"type": "function", "function": {
            "name": name, "description": description, "parameters": parameters}})
    };
    vec![
        f(
            "task_delegate",
            "Use direct tools for routine inspection. Delegate explicitly requested work or longer work unavailable through direct tools to external agents. Returns a task id immediately. Check later with task_status. For a job with independent parts or dependencies, use steps and a stable idempotency_key. Workflows are read-only. Single tasks may use workspace_write in an isolated branch.",
            json!({"type": "object", "properties": {
                "objective": {"type": "string", "description": "what to find out or do, self-contained"},
                "kind": {"type": "string", "enum": ["research", "coding", "review", "debug", "planning", "background", "general"]},
                "workspace": {"type": "string", "description": "allowed workspace name (agent_health lists them)"},
                "executor": {"type": "string", "description": "auto (default) or an executor name, e.g. opencode"},
                "model": {"type": "string", "description": "model id, or executor:model from agent_models"},
                "success_criteria": {"type": "array", "items": {"type": "string"}},
                "context": {"type": "string", "description": "excerpts the agent needs; never private memories or credentials"},
                "idempotency_key": {"type": "string", "description": "required with steps, stable on retries, letters, digits, hyphen and underscore"},
                "parent_id": {"type": "string", "description": "finished delegated task this work is a sub-task of; depth, fan-out and subtree cost caps apply and are audited"},
                "workflow_node": {"type": "string", "description": "optionally pin the workflow to a configured node"},
                "max_attempts": {"type": "integer", "minimum": 1, "maximum": 3, "description": "applies to workflows; retries can use a different local or free-tier executor"},
                "lease_secs": {"type": "integer", "minimum": 1, "maximum": 86400, "description": "workflow step lease; a running attempt without progress beyond it is cancelled and requeued"},
                "max_rounds": {"type": "integer", "minimum": 1, "maximum": 32, "description": "optional tighter cap on workflow step attempts"},
                "admission_timeout_secs": {"type": "integer", "minimum": 1, "maximum": 3600, "description": "maximum time for each ready step to wait for an executor slot, default 60"},
                "steps": {"type": "array", "minItems": 1, "maxItems": 32, "items": {"type": "object", "properties": {
                    "id": {"type": "string"}, "objective": {"type": "string"},
                    "kind": {"type": "string", "enum": ["research", "coding", "review", "debug", "planning", "background", "general"]},
                    "priority": {"type": "string", "enum": ["critical", "high", "normal", "low"], "description": "higher-priority ready steps dispatch first"},
                    "role": {"type": "string", "enum": ["research", "coding", "review", "verify"], "description": "task role when kind is omitted"},
                    "depends_on": {"type": "array", "items": {"type": "string"}},
                   "success_criteria": {"type": "array", "items": {"type": "string"}},
                    "must_contain_all": {"type": "array", "items": {"type": "string"}, "description": "literal strings the completed report must contain"},
                    "include_dependency_context": {"type": "boolean", "description": "forward excerpts from successful predecessors to this executor"}},
                    "required": ["id", "objective"]}},
                "permissions": {"type": "string", "enum": ["read_only", "workspace_write"],
                                "description": "workspace_write runs in an isolated git worktree/branch; the operator decides whether to merge it"}},
                "required": ["objective"]}),
        ),
        f(
            "task_status",
            "Status of a delegated task or workflow. Workflow status includes step attempts and evidence references.",
            json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
        ),
        f(
            "task_cancel",
            "Cancel a queued or running delegated task or workflow.",
            json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
        ),
        f(
            "task_continue",
            "Give a finished delegated task a follow-up instruction in the same external session (same agent, model and workspace). Returns a new task id at once.",
            json!({"type": "object", "properties": {
                "id": {"type": "string", "description": "the finished task"},
                "instruction": {"type": "string"}},
                "required": ["id", "instruction"]}),
        ),
        f(
            "agent_models",
            "List models the external agents can run, as executor:model refs with billing (local/free_tier/subscription/included_credit/metered/unknown).",
            json!({"type": "object", "properties": {
                "executor": {"type": "string"},
                "query": {"type": "string", "description": "substring of model id/name"},
                "auto_eligible": {"type": "boolean", "description": "only models routing may pick on its own"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200}}}),
        ),
        f(
            "agent_health",
            "Which external agents are available, running tasks, and allowed workspaces.",
            json!({"type": "object", "properties": {}}),
        ),
    ]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
        let mut perms = std::fs::metadata(&path).expect("meta").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&path, perms).expect("chmod");
        path
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git")
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn normal_login_related_test_failures_do_not_block_executor_authentication() {
        for error in [
            "tests::login_flow failed",
            "test authenticate failed",
            "task deadline expired",
            "login.md missing",
        ] {
            assert!(!task_authentication_failed(error), "{error}");
        }
        for error in ["API key has expired", "invalid_api_key", "not logged in"] {
            assert!(task_authentication_failed(error), "{error}");
        }
    }

    #[test]
    fn task_auth_failure_survives_discovery_and_restart_without_storing_errors() {
        let (shared, _dir) = fixture(false);
        let plane = shared.task_plane.as_ref().unwrap();
        plane.refresh_catalog();
        let mut outcome: TaskOutcome = serde_json::from_value(json!({
            "end":"failed","summary":"","error":"API key has expired PRIVATE_DIAGNOSTIC",
            "exit_code":1,"duration_ms":1
        }))
        .unwrap();
        plane.record_auth_outcome("fake", &outcome);
        assert!(plane.auth_retry_after("fake").is_some());
        plane.request_refresh();
        plane.refresh_catalog();
        assert!(!candidates(plane, &plane.registry(), &plane.catalog_snapshot())[0].1);
        let restored = TaskPlane::new(
            shared.config.task_plane.clone().unwrap(),
            &shared.config.paths,
        );
        assert!(restored.auth_retry_after("fake").is_some());
        let stored = std::fs::read_to_string(&plane.auth_failures_path).unwrap();
        assert!(!stored.contains("PRIVATE_DIAGNOSTIC") && !stored.contains("API key"));
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective":"inspect"}),
            None,
        );
        assert_eq!(reply["ok"], false);
        plane
            .auth_failures
            .lock()
            .unwrap()
            .insert("fake".to_owned(), unix_now() - 1);
        assert!(candidates(plane, &plane.registry(), &plane.catalog_snapshot())[0].1);
        outcome.end = RunEnd::Succeeded;
        outcome.error = None;
        plane.record_auth_outcome("fake", &outcome);
        assert!(plane.auth_failures.lock().unwrap().is_empty());
    }

    #[test]
    fn queued_task_skips_executor_after_preceding_auth_failure_and_refunds_reservation() {
        let (shared, dir) = fixture_with(
            false,
            &json!({"max_concurrent":1}),
            &json!({"max_concurrent":1,"timeout_secs":20,"quota":{"max_tasks_per_day":2}}),
        );
        let plane = shared.task_plane.as_ref().unwrap();
        // Keep the first invocation alive until the second has reserved
        // its quota and entered the same executor's waiting queue.
        script(
            dir.path(),
            "fake-agent",
            "if [ \"$1\" = \"--list\" ]; then printf 'fake-1\\n'; exit 0; fi\n\
             printf 'invoked\\n' >> \"$0.started\"\n\
             n=0\n\
             while [ ! -f \"$0.release\" ] && [ \"$n\" -lt 200 ]; do sleep 0.05; n=$((n+1)); done\n\
             printf 'API key has expired\\n' >&2\n\
             exit 1",
        );
        let first = delegate_ok(&shared, json!({"objective":"first inspection"}));
        let started = dir.path().join("fake-agent.started");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !started.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(started.exists(), "first executor did not start");
        let second = delegate_ok(&shared, json!({"objective":"queued inspection"}));
        assert_eq!(
            shared.tasks.get(&second).unwrap().status,
            TaskStatus::Waiting
        );
        let (_, before) = panel(&shared);
        assert_eq!(before["ledger"]["today"]["fake"]["tasks"], 2);
        std::fs::write(dir.path().join("fake-agent.release"), "continue").unwrap();

        let first = wait_finished(&shared, &first);
        let second = wait_finished(&shared, &second);
        assert_eq!(first.status, TaskStatus::Failed);
        assert_eq!(second.status, TaskStatus::Failed);
        assert_eq!(second.detail["authentication_blocked"], true);
        assert!(second.detail.get("started").is_none());
        assert_eq!(std::fs::read_to_string(started).unwrap(), "invoked\n");
        assert!(plane.auth_retry_after("fake").is_some());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !plane.running.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(plane.running.lock().unwrap().is_empty());
        let slots = plane.slots.lock().unwrap();
        assert_eq!(slots.total, 0);
        assert_eq!(slots.per_executor.get("fake").copied().unwrap_or(0), 0);
        drop(slots);
        let (_, after) = panel(&shared);
        assert_eq!(after["ledger"]["today"]["fake"]["tasks"], 1);
    }

    /// A resident with one fake harness. The harness lists `fake-1`,
    /// answers with its arguments, `sleep`s when told to, and writes a
    /// file when told to.
    fn fixture(executors_file: bool) -> (Shared, tempfile::TempDir) {
        fixture_with(executors_file, &json!({}), &json!({}))
    }

    /// `plane_extra` / `executor_extra` are merged into the task plane and
    /// the fake executor configuration.
    fn fixture_with(
        executors_file: bool,
        plane_extra: &Value,
        executor_extra: &Value,
    ) -> (Shared, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ws = dir.path().join("ws");
        std::fs::create_dir(&ws).expect("ws");
        git(&ws, &["init", "-q"]);
        git(
            &ws,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ],
        );
        // Lists models; otherwise answers in opencode's JSON event format
        // with a session id, echoing the model, the resumed session and
        // whether a resident secret leaked into its environment.
        let agent = script(
            dir.path(),
            "fake-agent",
            "if [ \"$1\" = \"--list\" ]; then printf 'fake-1  first\\nfake-2\\nfake-metered\\n'; exit 0; fi\n\
             model=none; session=none\n\
             while [ $# -gt 1 ]; do case \"$1\" in --model) model=$2; shift;; --session) session=$2; shift;; esac; shift; done\n\
             case \"$1\" in *SLEEP*) sleep 30;; esac\n\
             case \"$1\" in *WRITE*) echo x > written.txt;; esac\n\
             printf '{\"type\":\"text\",\"sessionID\":\"s-1\",\"part\":{\"text\":\"model=%s session=%s secret=%s\"}}\\n' \
               \"$model\" \"$session\" \"${CARGO_MANIFEST_DIR:-none}\"",
        );
        let mut executor = json!({
            "name": "fake", "adapter": "generic", "command": agent,
            "discover": {"args": ["--list"], "format": "lines"},
            "run": {"args": ["{prompt}"], "model_args": ["--model", "{model}"],
                    "resume_args": ["--session", "{session}"], "output": "opencode_json"},
            "permission_args": {"read_only": []},
            "default_billing": "local", "default_model": "fake-1",
            "billing": [{"models": "fake-metered", "billing": "metered"}],
            "prefer_for": ["research"]
        });
        for (k, v) in executor_extra.as_object().into_iter().flatten() {
            executor[k] = v.clone();
        }
        let mut plane = json!({
            "workspaces": [{"name": "ws", "path": ws}],
            "check_interval_secs": 3600
        });
        for (k, v) in plane_extra.as_object().into_iter().flatten() {
            if k == "allow_write" {
                plane["workspaces"][0]["allow_write"] = v.clone();
            } else {
                plane[k] = v.clone();
            }
        }
        if executors_file {
            let file = dir.path().join("executors.json");
            std::fs::write(&file, json!({"executors": [executor]}).to_string()).expect("file");
            plane["executors_file"] = json!(file);
        } else {
            plane["executors"] = json!([executor]);
        }
        let config = serde_json::from_value(json!({
            "node": {"id": "test", "role": "cognition", "listen": "127.0.0.1:0"},
            "paths": {"root": dir.path()},
            "task_plane": plane
        }))
        .expect("config");
        let config: crate::config::Config = config;
        config.validate().expect("valid");
        let spool = Spool::new(dir.path().join("spool"), "test").expect("spool");
        let shared = Shared::new(config, spool, 1, None);
        shared.task_plane.as_ref().expect("plane").refresh_catalog();
        (shared, dir)
    }

    fn delegate_ok(shared: &Shared, args: Value) -> String {
        let (_, reply) = tool(shared, "task_delegate", &args, None);
        assert_eq!(reply["ok"], true, "{reply}");
        reply["result"]["task_id"].as_str().expect("id").to_owned()
    }

    #[test]
    fn an_unbacked_promise_is_started_as_a_delegated_task_once() {
        let (shared, _dir) = fixture(false);
        let bg = crate::background::background(
            &shared,
            "turn",
            "me",
            "忘却の仕組みを調べて",
            "調べてみますね。",
            &json!([]),
        );
        let id = bg["task_id"].as_str().expect("commitment").to_owned();
        let (status, reply) = crate::background::start(&shared, &json!({"id": id}), "operator");
        assert_eq!(status, 200, "{reply}");
        let delegated = reply["delegated"]["task_id"].as_str().expect("task id");
        let commitment = shared.tasks.get(&id).expect("commitment");
        assert_eq!(commitment.status, TaskStatus::Done);
        assert_eq!(commitment.detail["delegated"]["id"], delegated);
        assert_eq!(commitment.detail["delegated"]["node"], "test");
        let task = shared.tasks.get(delegated).expect("delegated task");
        assert!(
            task.title.contains("忘却の仕組みを調べて"),
            "{}",
            task.title
        );
        let (status, _) = crate::background::start(&shared, &json!({"id": id}), "operator");
        assert_eq!(status, 409, "a commitment starts once");
    }

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("git");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn write_tasks_run_in_their_own_worktree_and_are_merged_only_on_request() {
        let writable = json!({"permission_args": {"read_only": [], "workspace_write": [],
                                                  "autonomous_workspace": []}});
        // Not allowed on a read-only workspace.
        let (shared, _dir) = fixture_with(false, &json!({}), &writable);
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "WRITE", "permissions": "workspace_write"}),
            None,
        );
        assert!(
            reply["error"]
                .as_str()
                .unwrap_or("")
                .contains("allow_write"),
            "{reply}"
        );

        let (shared, dir) = fixture_with(false, &json!({"allow_write": true}), &writable);
        let ws = dir.path().join("ws");
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "x", "permissions": "autonomous_workspace"}),
            None,
        );
        assert_eq!(reply["ok"], false, "autonomous is the operator's call");

        let id = delegate_ok(
            &shared,
            json!({"objective": "WRITE", "permissions": "workspace_write"}),
        );
        let task = wait_finished(&shared, &id);
        assert_eq!(task.status, TaskStatus::Done, "{task:?}");
        assert!(
            !ws.join("written.txt").exists(),
            "the workspace is untouched"
        );
        let branch = task.detail["branch"].as_str().expect("branch").to_owned();
        let worktree = PathBuf::from(task.detail["worktree"].as_str().expect("worktree"));
        assert!(worktree.join("written.txt").exists());
        assert_eq!(task.detail["files_changed"], json!(["written.txt"]));
        let (_, status) = tool(&shared, "task_status", &json!({"id": id}), None);
        assert!(
            status["result"]["result"]["diff_stat"]
                .as_str()
                .unwrap_or("")
                .contains("written.txt")
        );
        assert_eq!(status["result"]["result"]["read_only_violation"], false);
        let patch = std::fs::read_to_string(
            dir.path()
                .join("current_state/task-results")
                .join(format!("{id}.patch")),
        )
        .expect("patch");
        assert!(patch.contains("+x"));

        // Continuing works in the same worktree and branch.
        let (_, reply) = tool(
            &shared,
            "task_continue",
            &json!({"id": id, "instruction": "続けて"}),
            None,
        );
        let next = reply["result"]["task_id"]
            .as_str()
            .expect("next")
            .to_owned();
        let cont = wait_finished(&shared, &next);
        assert_eq!(cont.detail["branch"], json!(branch));

        // The individual cannot merge; the operator can, into a clean tree.
        let (status, _) = handle(&shared, &json!({"action": "apply", "id": id}), "mio");
        assert_eq!(status, 403);
        let (status, reply) = handle(&shared, &json!({"action": "apply", "id": id}), "operator");
        assert_eq!(status, 200, "{reply}");
        assert!(ws.join("written.txt").exists(), "merged");
        assert!(!worktree.exists());
        assert!(git_out(&ws, &["branch", "--list", &branch]).is_empty());
        let (status, _) = handle(&shared, &json!({"action": "discard", "id": id}), "operator");
        assert_eq!(status, 409, "already applied");

        // Discard drops another task's branch without touching the workspace.
        let other = delegate_ok(
            &shared,
            json!({"objective": "WRITE again", "permissions": "workspace_write"}),
        );
        let t = wait_finished(&shared, &other);
        let other_branch = t.detail["branch"].as_str().expect("branch").to_owned();
        let head = git_out(&ws, &["rev-parse", "HEAD"]);
        let (status, _) = handle(
            &shared,
            &json!({"action": "discard", "id": other}),
            "operator",
        );
        assert_eq!(status, 200);
        assert!(git_out(&ws, &["branch", "--list", &other_branch]).is_empty());
        assert_eq!(git_out(&ws, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn a_finished_task_continues_in_the_same_session() {
        let (shared, _dir) = fixture(false);
        let first = delegate_ok(&shared, json!({"objective": "調べて"}));
        wait_finished(&shared, &first);
        let (_, reply) = tool(
            &shared,
            "task_continue",
            &json!({"id": first, "instruction": "もう少し詳しく"}),
            None,
        );
        assert_eq!(reply["ok"], true, "{reply}");
        let next = reply["result"]["task_id"].as_str().expect("id").to_owned();
        let task = wait_finished(&shared, &next);
        assert_eq!(task.status, TaskStatus::Done, "{task:?}");
        assert_eq!(task.depends_on, vec![first.clone()]);
        assert_eq!(task.detail["continues"], json!(first));
        let (_, status) = tool(&shared, "task_status", &json!({"id": next}), None);
        let summary = status["result"]["result"]["summary"]
            .as_str()
            .expect("summary");
        assert!(summary.contains("session=s-1"), "{summary}");
        assert!(summary.contains("model=fake-1"));
        // A running task cannot be continued.
        let running = delegate_ok(&shared, json!({"objective": "SLEEP"}));
        let (_, busy) = tool(
            &shared,
            "task_continue",
            &json!({"id": running, "instruction": "x"}),
            None,
        );
        assert_eq!(busy["ok"], false);
        tool(&shared, "task_cancel", &json!({"id": running}), None);
        wait_finished(&shared, &running);
    }

    #[test]
    fn quotas_and_metered_budgets_are_enforced() {
        let (shared, _dir) = fixture_with(
            false,
            &json!({}),
            &json!({"quota": {"max_tasks_per_day": 1}, "allow_metered": true}),
        );
        let first = delegate_ok(&shared, json!({"objective": "one"}));
        let (_, second) = tool(&shared, "task_delegate", &json!({"objective": "two"}), None);
        assert_eq!(second["ok"], false);
        assert!(
            second["error"].as_str().unwrap_or("").contains("1/1"),
            "{second}"
        );
        wait_finished(&shared, &first);
        let (_, panel) = handle(&shared, &json!({"action": "panel"}), "operator");
        assert_eq!(panel["ledger"]["today"]["fake"]["tasks"], 1);
        assert_eq!(
            panel["ledger"]["today"]["fake"]["unpriced"], 0,
            "local work costs nothing"
        );
        assert_eq!(panel["ledger"]["quotas"]["fake"]["max_tasks_per_day"], 1);
        // Metered needs an explicit spending budget even with allow_metered.
        let (shared, _dir) = fixture_with(false, &json!({}), &json!({"allow_metered": true}));
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "x", "model": "fake:fake-metered"}),
            None,
        );
        assert!(
            reply["error"].as_str().unwrap_or("").contains("費用上限"),
            "{reply}"
        );
    }

    #[test]
    fn evaluation_runs_grade_and_report() {
        let dir = tempfile::tempdir().expect("battery dir");
        let battery = dir.path().join("battery.json");
        std::fs::write(
            &battery,
            json!({"name": "t", "cases": [
                {"id": "A", "kind": "research", "objective": "a", "must_contain_all": ["model=fake-2"]},
                {"id": "B", "kind": "research", "objective": "b", "must_contain_all": ["nope"]},
                {"id": "W", "kind": "coding", "objective": "w", "requires_write": true}
            ]})
            .to_string(),
        )
        .expect("battery");
        let (shared, _dir) = fixture_with(false, &json!({"battery_file": battery}), &json!({}));
        let (status, run) = handle(
            &shared,
            &json!({"action": "eval", "targets": ["fake:fake-2"]}),
            "operator",
        );
        assert_eq!(status, 200, "{run}");
        assert_eq!(run["tasks"].as_array().expect("tasks").len(), 2);
        assert_eq!(run["skipped"][0]["case"], "W");
        for t in run["tasks"].as_array().expect("tasks") {
            wait_finished(&shared, t["task_id"].as_str().expect("id"));
        }
        let (_, report) = handle(
            &shared,
            &json!({"action": "eval_report", "run_id": run["run_id"]}),
            "operator",
        );
        let target = &report["targets"][0];
        assert_eq!(target["target"], "fake:fake-2");
        assert_eq!(
            (target["cases"].as_u64(), target["passed"].as_u64()),
            (Some(2), Some(1))
        );
        assert_eq!(target["failed_cases"], json!(["B"]));
        // The individual cannot start evaluations.
        let (status, _) = handle(
            &shared,
            &json!({"action": "eval", "targets": ["fake"]}),
            "mio",
        );
        assert_eq!(status, 403);
    }

    #[test]
    fn history_routing_uses_measured_outcomes_and_shadow_only_records() {
        for mode in ["history", "shadow"] {
            let (shared, _dir) = fixture_with(
                false,
                &json!({"routing_mode": mode, "history_min_samples": 2}),
                &json!({}),
            );
            let plane = shared.task_plane.as_ref().expect("plane");
            for i in 0..2 {
                plane.history.record(&HistoryRecord {
                    task_id: format!("h{i}"),
                    at: 1,
                    task_kind: TaskKind::Research,
                    executor: "fake".to_owned(),
                    model: Some("fake-2".to_owned()),
                    billing: AgentBilling::Local,
                    succeeded: true,
                    duration_ms: 10,
                    tool_calls: 0,
                    tokens: None,
                    usd: None,
                    files_touched: 0,
                    eval: None,
                    shadow_choice: None,
                    root_id: None,
                    parent_id: None,
                    depth: 0,
                });
            }
            let id = delegate_ok(&shared, json!({"objective": "x", "kind": "research"}));
            let task = shared.tasks.get(&id).expect("task");
            if mode == "history" {
                assert_eq!(task.detail["model"], "fake-2");
                assert!(
                    task.detail["routing"]
                        .as_str()
                        .unwrap_or("")
                        .starts_with("実績")
                );
            } else {
                assert_eq!(
                    task.detail["model"], "fake-1",
                    "shadow keeps static routing"
                );
                assert_eq!(task.detail["shadow_routing"], "fake:fake-2");
            }
            wait_finished(&shared, &id);
            // Feedback is the operator's and shows in stats.
            let (status, _) = handle(
                &shared,
                &json!({"action": "feedback", "id": id, "verdict": "reject"}),
                "mio",
            );
            assert_eq!(status, 403);
            let (status, _) = handle(
                &shared,
                &json!({"action": "feedback", "id": id, "verdict": "reject"}),
                "operator",
            );
            assert_eq!(status, 200);
            let (_, stats) = handle(&shared, &json!({"action": "stats"}), "operator");
            let rejected: u64 = stats["stats"]
                .as_array()
                .expect("rows")
                .iter()
                .filter_map(|r| r["rejected"].as_u64())
                .sum();
            assert_eq!(rejected, 1);
            let (_, panel) = handle(&shared, &json!({"action": "panel"}), "operator");
            assert_eq!(panel["tasks"][0]["result"]["feedback"], "reject");
            assert!(
                panel["health"]["executors"][0]["can_resume"]
                    .as_bool()
                    .expect("bool")
            );
        }
    }

    fn wait_finished(shared: &Shared, id: &str) -> crate::tasks::Task {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let task = shared.tasks.get(id).expect("task");
            if matches!(
                task.status,
                TaskStatus::Done | TaskStatus::Failed | TaskStatus::Cancelled
            ) {
                return task;
            }
            assert!(
                Instant::now() < deadline,
                "task {id} did not finish: {task:?}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn workflow_fixture() -> (Shared, tempfile::TempDir) {
        let (shared, dir) = fixture_with(
            true,
            &json!({"max_concurrent": 2}),
            &json!({"max_concurrent": 1}),
        );
        let executors = dir.path().join("executors.json");
        let mut config: Value =
            serde_json::from_slice(&std::fs::read(&executors).unwrap()).unwrap();
        let models = config["executors"].as_array_mut().unwrap();
        let mut second = models[0].clone();
        second["name"] = json!("other");
        second["prefer_for"] = json!([]);
        second["command"] = json!(script(
            dir.path(),
            "other-agent",
            "if [ \"$1\" = \"--list\" ]; then echo fake-1; exit 0; fi\n\
             while [ $# -gt 1 ]; do shift; done\n\
             case \"$1\" in *SHORT_DELAY*) sleep 0.65;; esac\n\
             case \"$1\" in *CHECK_CONTEXT*) case \"$1\" in *other-result*) ;; *) exit 5;; esac;; esac\n\
             printf '{\"type\":\"text\",\"part\":{\"text\":\"other-result\"}}\\n'"
        ));
        models.push(second);
        std::fs::write(&executors, config.to_string()).unwrap();
        let primary = config["executors"][0]["command"].as_str().unwrap();
        let body = std::fs::read_to_string(primary).unwrap();
        std::fs::write(primary, body.replace("case \"$1\" in *SLEEP*", concat!(
            "case \"$1\" in *SHORT_DELAY*) sleep 0.65;; esac\n",
            "case \"$1\" in *CHECK_CONTEXT*) case \"$1\" in *other-result*) ;; *) exit 5;; esac;; esac\n",
            "case \"$1\" in *SLEEP*"))).unwrap();
        shared.task_plane.as_ref().unwrap().refresh_catalog();
        (shared, dir)
    }

    fn read_workflow(shared: &Shared, id: &str) -> Value {
        let (status, reply) = handle(shared, &json!({"action": "status", "id": id}), "operator");
        assert_eq!(status, 200, "{reply}");
        reply
    }

    fn workflow_tick(shared: &Shared) {
        workflow::tick(shared, shared.task_plane.as_ref().unwrap()).expect("workflow tick");
    }

    fn wait_workflow_job(shared: &Shared, task_id: &str) -> crate::tasks::Task {
        let deadline = Instant::now() + Duration::from_secs(10);
        let plane = shared.task_plane.as_ref().unwrap();
        loop {
            let task = shared.tasks.get(task_id).expect("task");
            if task.status.finished() && !plane.running.lock().unwrap().contains_key(task_id) {
                return task;
            }
            assert!(Instant::now() < deadline, "{task:?}");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn wait_workflow(shared: &Shared, id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            workflow_tick(shared);
            let reply = read_workflow(shared, id);
            if matches!(
                reply["status"].as_str(),
                Some("done" | "failed" | "cancelled")
            ) {
                return reply;
            }
            assert!(Instant::now() < deadline, "{reply}");
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    #[test]
    fn workflow_uses_two_free_executors_and_then_releases_the_join() {
        let (shared, _dir) = workflow_fixture();
        let graph = json!({"action": "delegate", "objective": "batch", "kind": "research",
            "idempotency_key": "parallel", "steps": [
                {"id": "first", "objective": "SHORT_DELAY first"},
                {"id": "second", "objective": "SHORT_DELAY second"},
                {"id": "join", "objective": "join both", "depends_on": ["first", "second"]}]});
        // Same work on the previous single-task path: both independent requests
        // choose the preferred executor; the caller releases the join itself.
        let baseline = Instant::now();
        let first = delegate_ok(
            &shared,
            json!({"objective": "SHORT_DELAY first", "kind": "research"}),
        );
        let second = delegate_ok(
            &shared,
            json!({"objective": "SHORT_DELAY second", "kind": "research"}),
        );
        assert_eq!(
            wait_workflow_job(&shared, &first).detail["executor"],
            "fake"
        );
        assert_eq!(
            wait_workflow_job(&shared, &second).detail["executor"],
            "fake"
        );
        let join = delegate_ok(
            &shared,
            json!({"objective": "join both", "kind": "research"}),
        );
        assert_eq!(wait_workflow_job(&shared, &join).status, TaskStatus::Done);
        let baseline = baseline.elapsed();

        let manual = Instant::now();
        let first = delegate_ok(
            &shared,
            json!({"objective": "SHORT_DELAY first", "kind": "research", "executor": "fake"}),
        );
        let second = delegate_ok(
            &shared,
            json!({"objective": "SHORT_DELAY second", "kind": "research", "executor": "other"}),
        );
        assert_eq!(wait_workflow_job(&shared, &first).status, TaskStatus::Done);
        assert_eq!(wait_workflow_job(&shared, &second).status, TaskStatus::Done);
        let join = delegate_ok(
            &shared,
            json!({"objective": "join both", "kind": "research"}),
        );
        assert_eq!(wait_workflow_job(&shared, &join).status, TaskStatus::Done);
        let manual = manual.elapsed();

        let shared = Arc::new(shared);
        workflow::spawn(&shared);
        let improved = Instant::now();
        let (status, accepted) = handle(&shared, &graph, "operator");
        assert_eq!(status, 200, "{accepted}");
        let id = accepted["task_id"].as_str().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let running = loop {
            let running = read_workflow(&shared, id);
            if running["steps"][1]["status"] == "running" {
                break running;
            }
            assert!(Instant::now() < deadline, "{running}");
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(running["steps"][0]["attempts"][0]["executor"], "fake");
        assert_eq!(running["steps"][1]["attempts"][0]["executor"], "other");
        assert_eq!(running["steps"][0]["status"], "running");
        assert_eq!(running["steps"][1]["status"], "running");
        assert_eq!(running["steps"][2]["attempts"], json!([]));
        let done = loop {
            let done = read_workflow(&shared, id);
            if matches!(
                done["status"].as_str(),
                Some("done" | "failed" | "cancelled")
            ) {
                break done;
            }
            assert!(Instant::now() < deadline, "{done}");
            std::thread::sleep(Duration::from_millis(15));
        };
        let improved = improved.elapsed();
        assert_eq!(done["status"], "done", "{done}");
        let task_id = done["steps"][2]["attempts"][0]["task_id"].as_str().unwrap();
        let join = shared.tasks.get(task_id).expect("join on board");
        assert_eq!(
            join.depends_on,
            [
                id,
                done["steps"][0]["attempts"][0]["task_id"].as_str().unwrap(),
                done["steps"][1]["attempts"][0]["task_id"].as_str().unwrap()
            ]
        );
        eprintln!(
            "routing workflow fixture: previous_auto={}ms, previous_manual_parallel={}ms, workflow={}ms, vs_auto={:.2}x, vs_manual={:.2}x",
            baseline.as_millis(),
            manual.as_millis(),
            improved.as_millis(),
            baseline.as_secs_f64() / improved.as_secs_f64(),
            manual.as_secs_f64() / improved.as_secs_f64(),
        );
    }

    #[test]
    fn workflow_retries_a_failed_check_and_resumes_from_persisted_evidence() {
        let (shared, dir) = workflow_fixture();
        let graph = json!({"action": "delegate", "objective": "review", "kind": "research",
            "idempotency_key": "review", "max_attempts": 2, "steps": [
                {"id": "check", "objective": "find evidence", "must_contain_all": ["other-result"]},
                {"id": "next", "objective": "CHECK_CONTEXT", "depends_on": ["check"],
                    "include_dependency_context": true}]});
        let (status, accepted) = handle(&shared, &graph, "operator");
        assert_eq!(status, 200, "{accepted}");
        let id = accepted["task_id"].as_str().unwrap();
        workflow_tick(&shared);
        let failed = read_workflow(&shared, id);
        let first_id = failed["steps"][0]["attempts"][0]["task_id"]
            .as_str()
            .unwrap();
        assert_eq!(
            wait_workflow_job(&shared, first_id).status,
            TaskStatus::Failed
        );
        assert_eq!(
            read_workflow(&shared, id)["steps"][1]["attempts"],
            json!([])
        );
        workflow_tick(&shared);
        let retried = read_workflow(&shared, id);
        assert_eq!(
            retried["steps"][0]["attempts"][0]["result"],
            "artifact_check_failed"
        );
        assert_eq!(retried["steps"][0]["attempts"][1]["executor"], "other");
        let second_id = retried["steps"][0]["attempts"][1]["task_id"]
            .as_str()
            .unwrap();
        assert_eq!(
            wait_workflow_job(&shared, second_id).status,
            TaskStatus::Done
        );
        // Simulated restart after the result is durable and before scheduling its successor.
        let config = shared.config.clone();
        let plane = shared.task_plane.as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Arc::strong_count(plane) > 1 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(shared);
        let spool = Spool::new(dir.path().join("spool"), "test").unwrap();
        let shared = Shared::new(config, spool, 2, None);
        let done = wait_workflow(&shared, id);
        assert_eq!(done["status"], "done", "{done}");
        assert_eq!(done["steps"][0]["attempts"].as_array().unwrap().len(), 2);
        assert_eq!(
            done["steps"][0]["checkpoint"]["evidence_id"],
            format!("ev-task-{second_id}")
        );
        assert_eq!(done["steps"][1]["attempts"].as_array().unwrap().len(), 1);
        let (_, replay) = handle(&shared, &graph, "operator");
        assert_eq!(replay["task_id"], id);
        assert_eq!(replay["deduplicated"], true);
    }

    #[test]
    fn workflow_deduplicates_concurrent_requests_and_rejects_cycles_or_writes() {
        let (shared, _dir) = fixture(false);
        let graph = json!({"action": "delegate", "objective": "batch", "idempotency_key": "stable",
            "steps": [{"id": "first", "objective": "read"}, {"id": "second", "objective": "read", "depends_on": ["first"]}]});
        let ((first, accepted), (second, replay)) = std::thread::scope(|scope| {
            let request = || handle(&shared, &graph, "operator");
            let one = scope.spawn(request);
            let two = scope.spawn(request);
            (one.join().unwrap(), two.join().unwrap())
        });
        assert_eq!((first, second), (200, 200));
        assert_eq!(accepted["task_id"], replay["task_id"]);
        assert_ne!(accepted["deduplicated"], replay["deduplicated"]);
        let mut bad = graph.clone();
        bad["objective"] = json!("different plan");
        assert_eq!(handle(&shared, &bad, "operator").0, 409);
        bad["steps"][0]["depends_on"] = json!(["second"]);
        assert_eq!(handle(&shared, &bad, "operator").0, 400);
        bad = graph.clone();
        bad["permissions"] = json!("workspace_write");
        assert_eq!(handle(&shared, &bad, "operator").0, 400);
        let id = accepted["task_id"].as_str().unwrap();
        assert_eq!(
            handle(&shared, &json!({"action": "cancel", "id": id}), "mio").0,
            404
        );
        assert_eq!(
            handle(&shared, &json!({"action": "cancel", "id": id}), "operator").0,
            200
        );
        let cancelled = read_workflow(&shared, id);
        assert_eq!(cancelled["status"], "cancelled");
        assert!(
            cancelled["steps"]
                .as_array()
                .unwrap()
                .iter()
                .all(|step| step["attempts"] == json!([]))
        );
    }

    #[test]
    fn workflow_does_not_retry_an_attempt_with_an_unknown_result() {
        let (shared, _dir) = workflow_fixture();
        let graph = json!({"action": "delegate", "objective": "batch", "kind": "research",
            "idempotency_key": "missing-result", "max_attempts": 2, "steps": [
                {"id": "first", "objective": "read"},
                {"id": "second", "objective": "read", "depends_on": ["first"]}]});
        let (status, accepted) = handle(&shared, &graph, "operator");
        assert_eq!(status, 200, "{accepted}");
        let id = accepted["task_id"].as_str().unwrap();
        workflow_tick(&shared);
        let running = read_workflow(&shared, id);
        let first = running["steps"][0]["attempts"][0]["task_id"]
            .as_str()
            .unwrap();
        assert_eq!(wait_workflow_job(&shared, first).status, TaskStatus::Done);
        let plane = shared.task_plane.as_ref().unwrap();
        // Lose the test artifact before the first scheduler reconciliation.
        std::fs::remove_file(plane.result_path(first)).unwrap();
        let done = wait_workflow(&shared, id);
        assert_eq!(done["status"], "failed", "{done}");
        assert_eq!(done["steps"][0]["reason"], "interrupted_or_result_missing");
        assert_eq!(done["steps"][0]["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(done["steps"][1]["status"], "blocked");
        assert_eq!(done["steps"][1]["attempts"], json!([]));
    }

    #[test]
    fn workflow_tries_another_executor_when_the_preferred_one_reaches_quota() {
        let (shared, dir) = workflow_fixture();
        let path = dir.path().join("executors.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        config["executors"][0]["quota"] = json!({"max_tasks_per_day": 1});
        std::fs::write(path, config.to_string()).unwrap();
        let first = delegate_ok(&shared, json!({"objective": "one", "kind": "research"}));
        assert_eq!(
            wait_workflow_job(&shared, &first).detail["executor"],
            "fake"
        );
        let graph = json!({"action": "delegate", "objective": "batch", "kind": "research",
            "idempotency_key": "after-quota", "steps": [{"id": "step", "objective": "read"}]});
        let (status, accepted) = handle(&shared, &graph, "operator");
        assert_eq!(status, 200, "{accepted}");
        let done = wait_workflow(&shared, accepted["task_id"].as_str().unwrap());
        assert_eq!(done["status"], "done", "{done}");
        assert_eq!(done["steps"][0]["attempts"].as_array().unwrap().len(), 1);
        assert_eq!(done["steps"][0]["attempts"][0]["executor"], "other");
    }

    #[test]
    fn workflow_forwarding_prefers_a_healthy_peer_and_keeps_an_explicit_pin() {
        let (mut shared, _dir) = fixture(false);
        shared.config.peers = serde_json::from_value(json!([
            {"id": "down", "role": "cognition", "url": "http://127.0.0.1:1"},
            {"id": "unknown", "role": "cognition", "url": "http://127.0.0.1:2"},
            {"id": "healthy", "role": "cognition", "url": "http://127.0.0.1:3"}
        ]))
        .unwrap();
        {
            let mut probes = shared.peers.write().unwrap();
            probes
                .entry("down".to_owned())
                .or_default()
                .record(Err("offline".to_owned()), 0);
            probes
                .entry("healthy".to_owned())
                .or_default()
                .record(Ok(json!({})), 1);
        }
        let peer_ids = |route: WorkflowRoute<'_>| {
            route
                .peers(&shared)
                .iter()
                .map(|peer| peer.id.as_str())
                .collect::<Vec<_>>()
        };
        let graph = json!({"steps": []});
        assert_eq!(
            peer_ids(workflow_tool_route("task_delegate", &graph).unwrap()),
            ["healthy", "unknown", "down"]
        );
        let pinned = json!({"steps": [], "workflow_node": "down"});
        assert_eq!(
            peer_ids(workflow_route("delegate", &pinned).unwrap()),
            ["down"]
        );
        let existing = json!({"id": "w.down.1"});
        assert_eq!(
            peer_ids(workflow_tool_route("task_status", &existing).unwrap()),
            ["down"]
        );
    }

    #[test]
    fn delegation_returns_at_once_and_the_result_becomes_evidence() {
        let (shared, _dir) = fixture(false);
        let (status, models) = tool(&shared, "agent_models", &json!({}), None);
        assert_eq!(status, 200);
        let refs: Vec<&str> = models["result"]["models"]
            .as_array()
            .expect("models")
            .iter()
            .filter_map(|m| m["ref"].as_str())
            .collect();
        assert_eq!(
            refs,
            vec!["fake:fake-1", "fake:fake-2", "fake:fake-metered"]
        );

        let started = Instant::now();
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "調べて", "kind": "research"}),
            Some("tturn"),
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "chat must not wait"
        );
        assert_eq!(reply["ok"], true, "{reply}");
        let id = reply["result"]["task_id"].as_str().expect("id").to_owned();
        assert_eq!(reply["result"]["executor"], "fake");
        assert_eq!(reply["result"]["billing"], "local");

        let task = wait_finished(&shared, &id);
        assert_eq!(task.status, TaskStatus::Done, "{task:?}");
        assert_eq!(task.kind, "delegated");
        assert_eq!(task.depends_on, vec!["tturn"]);
        let (_, status) = tool(&shared, "task_status", &json!({"id": id}), None);
        let result = &status["result"]["result"];
        assert_eq!(result["evidence_id"], format!("ev-task-{id}"));
        let summary = result["summary"].as_str().expect("summary");
        assert!(summary.contains("model=fake-1"));
        assert!(
            summary.contains("secret=none"),
            "no resident env leaks: {summary}"
        );
        assert_eq!(result["read_only_violation"], false);
        let record = shared
            .task_plane
            .as_ref()
            .expect("plane")
            .load_result(&id)
            .expect("stored");
        assert_eq!(record["kind"], "external_task_result");
        assert_eq!(record["trust"], "external_content");
        assert_eq!(
            record["cost"]["reported_usd"],
            Value::Null,
            "unknown cost stays unknown"
        );
        assert!(record["provenance"]["started_at"].is_string());
        // The result is ingested as attributed external evidence: report and
        // log materialised, provenance copied, and never counted as
        // validation.
        let evidence = &result["evidence"];
        assert_eq!(evidence["domain"], "EXTERNAL_RESOURCE_RESULT");
        assert_eq!(evidence["counts_as_validation"], false);
        assert_eq!(evidence["deduplicated"], false);
        let manifest_path = evidence["manifest"].as_str().expect("manifest path");
        let manifest: Value =
            serde_json::from_slice(&std::fs::read(manifest_path).expect("manifest")).expect("json");
        assert_eq!(manifest["schema"], "kamimusuhi.task-evidence.v1");
        assert_eq!(manifest["domain"], "EXTERNAL_RESOURCE_RESULT");
        assert_eq!(manifest["trust"], "external_content");
        assert_eq!(manifest["authority"], "external_material");
        assert_eq!(manifest["counts_as_validation"], false);
        assert_eq!(manifest["validation_status"], "unvalidated");
        assert_eq!(manifest["provenance"]["node"], "test");
        assert_eq!(manifest["provenance"]["workspace"], "ws");
        assert_eq!(manifest["provenance"]["executor"], "fake");
        assert_eq!(manifest["provenance"]["root_id"], id);
        let kinds: Vec<&str> = manifest["artifacts"]
            .as_array()
            .expect("artifacts")
            .iter()
            .filter_map(|artifact| artifact["kind"].as_str())
            .collect();
        assert_eq!(kinds, ["report", "log"]);
        // The same task's result is also recorded on its lane: a completed
        // ResearchAgent task with no evaluation grade has success but no
        // quality sample.
        let lane = shared
            .route_health
            .lock()
            .unwrap()
            .get("fake")
            .expect("lane record")
            .lane_record(kamimusuhi_runtime::route_gate::RouteLane::ResearchAgent);
        assert_eq!(lane.samples, 1);
        assert_eq!(lane.success_rate_bps(), Some(10_000));
        assert_eq!(lane.quality_bps(), None);
    }

    fn budget_events(shared: &Shared) -> Vec<Value> {
        let dir = shared.spool.root().join("logs/task-budget").join("test");
        let mut events = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            events.extend(
                text.lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok()),
            );
        }
        events
    }

    #[test]
    fn sub_agent_budget_caps_depth_and_fanout_with_an_audit_trail() {
        let (shared, _dir) = fixture_with(
            false,
            &json!({"sub_agent_budget": {"max_depth": 1, "max_children_per_root": 2}}),
            &json!({}),
        );
        let root = delegate_ok(&shared, json!({"objective": "root"}));
        let child = delegate_ok(&shared, json!({"objective": "child", "parent_id": root}));
        let task = shared.tasks.get(&child).expect("child");
        assert_eq!(task.detail["root_id"], root);
        assert_eq!(task.detail["parent_id"], root);
        assert_eq!(task.detail["depth"], 1);

        // A grandchild is one level too deep.
        let (_, denied) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "grand", "parent_id": child}),
            None,
        );
        assert_eq!(denied["ok"], false, "{denied}");
        assert!(
            denied["error"].as_str().unwrap().contains("max_depth"),
            "{denied}"
        );

        // The root may spawn two children, not three.
        let _second = delegate_ok(&shared, json!({"objective": "child 2", "parent_id": root}));
        let (_, denied) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "child 3", "parent_id": root}),
            None,
        );
        assert_eq!(denied["ok"], false, "{denied}");
        assert!(
            denied["error"].as_str().unwrap().contains("sub-tasks"),
            "{denied}"
        );

        for id in [&root, &child] {
            let _ = wait_finished(&shared, id.as_str());
        }
        let events = budget_events(&shared);
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "admitted" && event["root_id"] == root.as_str()),
            "admission is audited: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "denied" && event["reason"] == "max_depth"),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| event["event"] == "denied"
                    && event["reason"] == "max_children_per_root"),
            "{events:?}"
        );
    }

    #[test]
    fn a_root_spend_cap_stops_further_sub_tasks() {
        let (shared, _dir) = fixture_with(
            false,
            &json!({"sub_agent_budget": {"max_usd_per_root": 0.0}}),
            &json!({}),
        );
        let root = delegate_ok(&shared, json!({"objective": "root"}));
        let (_, denied) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "child", "parent_id": root}),
            None,
        );
        assert_eq!(denied["ok"], false, "{denied}");
        assert!(
            denied["error"].as_str().unwrap().contains("spent"),
            "{denied}"
        );
        let _ = wait_finished(&shared, &root);
        assert!(
            budget_events(&shared)
                .iter()
                .any(|event| event["event"] == "denied" && event["reason"] == "max_usd_per_root"),
            "a spend denial is audited"
        );
    }

    #[test]
    fn metered_and_write_requests_are_refused() {
        let (shared, _dir) = fixture(false);
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "x", "model": "fake:fake-metered"}),
            None,
        );
        assert_eq!(reply["ok"], false);
        assert!(
            reply["error"]
                .as_str()
                .unwrap_or("")
                .contains("allow_metered")
        );
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "x", "permissions": "workspace_write"}),
            None,
        );
        assert_eq!(reply["ok"], false);
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "x", "workspace": "/etc"}),
            None,
        );
        assert_eq!(reply["ok"], false, "only allowlisted workspaces");
    }

    #[test]
    fn running_tasks_can_be_cancelled() {
        let (shared, _dir) = fixture(false);
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "SLEEP"}),
            None,
        );
        let id = reply["result"]["task_id"].as_str().expect("id").to_owned();
        std::thread::sleep(Duration::from_millis(300));
        let (_, cancelled) = tool(&shared, "task_cancel", &json!({"id": id}), None);
        assert_eq!(cancelled["ok"], true, "{cancelled}");
        let task = wait_finished(&shared, &id);
        assert_eq!(task.status, TaskStatus::Cancelled);
        let (_, again) = tool(&shared, "task_cancel", &json!({"id": id}), None);
        assert_eq!(again["ok"], false);
    }

    #[test]
    fn a_read_only_task_that_writes_fails() {
        let (shared, _dir) = fixture(false);
        let (_, reply) = tool(
            &shared,
            "task_delegate",
            &json!({"objective": "WRITE"}),
            None,
        );
        let id = reply["result"]["task_id"].as_str().expect("id").to_owned();
        let task = wait_finished(&shared, &id);
        assert_eq!(task.status, TaskStatus::Failed);
        let (_, status) = tool(&shared, "task_status", &json!({"id": id}), None);
        assert_eq!(status["result"]["result"]["read_only_violation"], true);
        assert_eq!(
            status["result"]["result"]["files_changed"],
            json!(["written.txt"])
        );
    }

    #[test]
    fn executors_file_changes_apply_without_restart() {
        let (shared, dir) = fixture(true);
        let plane = shared.task_plane.as_ref().expect("plane");
        assert_eq!(plane.registry().names(), vec!["fake"]);
        let file = dir.path().join("executors.json");
        // Remove every executor.
        std::fs::write(&file, r#"{"executors": []}"#).expect("write");
        assert!(plane.registry().is_empty());
        // A broken file keeps the last good list and says why.
        std::fs::write(&file, "{").expect("write");
        assert!(plane.registry().is_empty());
        assert!(plane.status()["config_error"].is_string());
        // Adding one back needs no code and no restart.
        std::fs::write(
            &file,
            json!({"executors": [{"name": "oc", "adapter": "opencode", "command": "/bin/echo"}]})
                .to_string(),
        )
        .expect("write");
        assert_eq!(plane.registry().names(), vec!["oc"]);
        assert!(plane.status()["config_error"].is_null());
    }
}

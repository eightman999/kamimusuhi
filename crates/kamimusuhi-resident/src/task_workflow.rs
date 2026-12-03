//! Durable read-only workflows built on the regular task worker.
//!
//! The workflow store owns readiness and checkpoints. The task board mirrors
//! workflow progress and is never used as proof that a step succeeded.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};

use kamimusuhi_core::failure_recall::{ErrorSignature, FailureCase, format_failure_hints};
use kamimusuhi_core::task_dag::{DagNode, DagNodeStatus, JoinPolicy, TaskDag, TaskPriority};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use super::{
    AgentBilling, Arc, CONTEXT_TOTAL_CHARS, Deserialize, Duration, ExecutorStat, ITEM_CHARS,
    LIST_ITEMS, Mutex, NewTask, OBJECTIVE_CHARS, Ordering, Path, PathBuf, Shared, Start, TaskKind,
    TaskPermissions, TaskPlane, TaskRequest, TaskStatus, Value, admit_executor, ax, clip,
    executor_ready, json, parse_kind, select_task, start_admitted_task, strings, unix_now,
};

const MAX_ACTIVE: i64 = 16;
const MAX_STEPS: usize = 32;
const MAX_PARALLEL: usize = 6;
const MAX_ATTEMPTS: usize = 3;
const DEFAULT_ADMISSION_SECS: u64 = 60;
const MAX_ADMISSION_SECS: u64 = 3_600;
/// A running attempt without board progress or heartbeat after this long is
/// considered wedged and is cancelled and requeued. Plans may lower it with
/// `lease_secs`; unattended runs default to a generous window.
const DEFAULT_LEASE_SECS: u64 = 1_800;
const MAX_LEASE_SECS: u64 = 86_400;
const MAX_ROUNDS: u64 = 32;
const EXCERPT_CHARS: usize = 1_200;
/// Closed doors kept per step. The list is deliberately small: it is both an
/// exclusion set and a bounded retry hint.
const MAX_CLOSED_DOORS: usize = 8;
const FAILURE_HINT_TURN_CHARS: usize = 600;
const FAILURE_HINT_CASE_CHARS: usize = 180;

type Reply = (u16, Value);

pub(super) struct Store(Result<Database, String>);

struct Database {
    connection: Mutex<Connection>,
    /// A second resident must not reconcile an attempt that is still running.
    _owner_lock: File,
}

impl Store {
    pub(super) fn new(path: &Path) -> Self {
        let open = || -> Result<Database, String> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
            }
            let owner_lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(path.with_extension("sqlite.lock"))
                .map_err(|error| error.to_string())?;
            owner_lock.try_lock().map_err(|error| error.to_string())?;
            let db = Connection::open(path).map_err(|error| error.to_string())?;
            db.busy_timeout(Duration::from_millis(500))
                .map_err(|error| error.to_string())?;
            db.execute_batch(
                "CREATE TABLE IF NOT EXISTS task_workflows (
                    id INTEGER PRIMARY KEY,
                    owner TEXT NOT NULL,
                    request_key TEXT NOT NULL,
                    active INTEGER NOT NULL,
                    body TEXT NOT NULL,
                    UNIQUE(owner, request_key)
                );
                CREATE INDEX IF NOT EXISTS active_workflows ON task_workflows(active, id);",
            )
            .map_err(|error| error.to_string())?;
            Ok(Database {
                connection: Mutex::new(db),
                _owner_lock: owner_lock,
            })
        };
        Self(open())
    }

    fn connection(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.0
            .as_ref()
            .map(|db| {
                db.connection
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
            })
            .map_err(Clone::clone)
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Step {
    id: String,
    objective: String,
    #[serde(default)]
    kind: Option<TaskKind>,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    success_criteria: Vec<String>,
    #[serde(default)]
    must_contain_all: Vec<String>,
    #[serde(default)]
    include_dependency_context: bool,
    /// `critical` | `high` | `normal` | `low`; feeds `DagNode::priority` so
    /// higher-priority ready steps are admitted first.
    #[serde(default)]
    priority: Option<String>,
    /// `research` | `coding` | `review` | `verify`; selects a task kind when
    /// `kind` is not given.
    #[serde(default)]
    role: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
struct Plan {
    objective: String,
    workspace: Option<String>,
    kind: TaskKind,
    context: Vec<String>,
    constraints: Vec<String>,
    success_criteria: Vec<String>,
    max_attempts: usize,
    admission_timeout_secs: u64,
    /// Zero means the built-in lease. Stored workflows written before leases
    /// existed deserialize to zero and keep working.
    #[serde(default)]
    lease_secs: u64,
    /// Zero means no separate round cap: `max_attempts` bounds each step.
    #[serde(default)]
    max_rounds: usize,
    /// Where this workflow sits when it was spawned by another task.
    /// Steps are one level below it.
    #[serde(default)]
    lineage: super::TaskLineage,
    steps: Vec<Step>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    #[default]
    Pending,
    Running,
    Succeeded,
    Failed,
    Blocked,
    Cancelled,
}

impl Phase {
    fn dag_status(self) -> DagNodeStatus {
        match self {
            Self::Pending => DagNodeStatus::Pending,
            Self::Running => DagNodeStatus::Running,
            Self::Succeeded => DagNodeStatus::Succeeded,
            Self::Failed | Self::Blocked => DagNodeStatus::Failed,
            Self::Cancelled => DagNodeStatus::Cancelled,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct StepState {
    phase: Phase,
    attempts: Vec<Attempt>,
    ready_at: Option<u64>,
    reason: Option<String>,
    checkpoint: Option<Checkpoint>,
    /// Executor/model/reason triples that already failed this step. A retry
    /// avoids them unless nothing else can run.
    #[serde(default)]
    closed_doors: Vec<ClosedDoor>,
}

#[derive(Deserialize, Serialize)]
struct Attempt {
    task_id: String,
    executor: String,
    model: Option<String>,
    billing: AgentBilling,
    admitted_at: u64,
    reconciled_at: Option<u64>,
    duration_ms: Option<u64>,
    result: Option<String>,
    evidence_id: Option<String>,
    /// Lease deadline (unix seconds) refreshed by observed progress.
    #[serde(default)]
    lease_expires_at: Option<u64>,
    #[serde(default)]
    last_heartbeat_at: Option<u64>,
    /// Why this attempt did not succeed; kept short and non-secret.
    #[serde(default)]
    failure_reason: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
struct ClosedDoor {
    executor: String,
    model: Option<String>,
    reason: String,
    at: u64,
}

#[derive(Deserialize, Serialize)]
struct Checkpoint {
    evidence_id: String,
    excerpt: String,
    workspace_checked: bool,
}

#[derive(Deserialize, Serialize)]
struct Workflow {
    node: String,
    owner: String,
    turn: Option<String>,
    workspace_name: String,
    workspace: PathBuf,
    plan: Plan,
    states: Vec<StepState>,
    cancelling: bool,
}

impl Workflow {
    fn active(&self) -> bool {
        self.states
            .iter()
            .any(|state| !state.phase.dag_status().is_terminal())
    }

    fn status(&self) -> TaskStatus {
        if self.active() {
            if self.states.iter().all(|state| state.attempts.is_empty()) {
                TaskStatus::Waiting
            } else {
                TaskStatus::InProgress
            }
        } else if self.cancelling {
            TaskStatus::Cancelled
        } else if self
            .states
            .iter()
            .all(|state| state.phase == Phase::Succeeded)
        {
            TaskStatus::Done
        } else {
            TaskStatus::Failed
        }
    }

    fn graph(&self) -> TaskDag {
        graph(
            &self.plan.steps,
            self.states.iter().map(|state| state.phase.dag_status()),
        )
    }

    fn lease_secs(&self) -> u64 {
        if self.plan.lease_secs == 0 {
            DEFAULT_LEASE_SECS
        } else {
            self.plan.lease_secs
        }
    }

    /// Total attempts a step may consume. A configured `max_rounds` can only
    /// tighten `max_attempts`, never remove the bound.
    fn attempt_limit(&self) -> usize {
        if self.plan.max_rounds == 0 {
            self.plan.max_attempts
        } else {
            self.plan.max_attempts.min(self.plan.max_rounds)
        }
    }

    fn view(&self, id: i64) -> Value {
        let steps: Vec<_> = self
            .plan
            .steps
            .iter()
            .zip(&self.states)
            .map(|(step, state)| {
                json!({
                    "id": step.id,
                    "depends_on": step.depends_on,
                    "priority": step.priority,
                    "role": step.role,
                    "status": state.phase,
                    "reason": state.reason,
                    "attempts": state.attempts,
                    "checkpoint": state.checkpoint,
                    "closed_doors": state.closed_doors,
                })
            })
            .collect();
        json!({"task_id": self.public_id(id), "node": self.node, "kind": "workflow", "title": clip(&self.plan.objective, 80),
            "status": self.status(), "cancelling": self.active() && self.cancelling,
            "steps": steps, "checkpoint_trust": "external_content"})
    }

    fn public_id(&self, id: i64) -> String {
        format!("w.{}.{id}", self.node)
    }

    fn mirror_board(&self, shared: &Shared, id: i64) {
        let id = self.public_id(id);
        let status = self.status();
        let complete = self
            .states
            .iter()
            .filter(|state| state.phase == Phase::Succeeded)
            .count();
        let detail = json!({"workflow_progress": {"verified_steps": complete,
            "total_steps": self.states.len(), "cancelling": self.cancelling}});
        if let Some(existing) = shared.tasks.get(&id) {
            if existing.status != status || existing.detail != detail {
                shared
                    .tasks
                    .update(&shared.spool, &id, Some(status), None, Some(detail));
            }
        } else {
            shared.tasks.create_named(
                &shared.spool,
                NewTask {
                    title: &self.plan.objective,
                    kind: "workflow",
                    node: &shared.config.node.id,
                    owner: &self.owner,
                    status,
                    depends_on: self.turn.clone().into_iter().collect(),
                    detail,
                },
                &id,
            );
        }
    }
}

fn parse_priority(priority: &str) -> Option<TaskPriority> {
    Some(match priority {
        "critical" => TaskPriority::P0Realtime,
        "high" => TaskPriority::P1InteractiveTask,
        "normal" => TaskPriority::P2Autonomy,
        "low" => TaskPriority::P3NightlyBatch,
        _ => return None,
    })
}

fn parse_role(role: &str) -> Option<TaskKind> {
    Some(match role {
        "research" => TaskKind::Research,
        "coding" => TaskKind::Coding,
        "review" | "verify" => TaskKind::Review,
        _ => return None,
    })
}

fn step_kind(step: &Step, plan: &Plan) -> TaskKind {
    step.kind
        .or_else(|| step.role.as_deref().and_then(parse_role))
        .unwrap_or(plan.kind)
}

fn graph(steps: &[Step], statuses: impl IntoIterator<Item = DagNodeStatus>) -> TaskDag {
    TaskDag::new(
        steps
            .iter()
            .zip(statuses)
            .map(|(step, status)| DagNode {
                id: step.id.clone(),
                depends_on: step.depends_on.clone(),
                join: JoinPolicy::All,
                priority: step
                    .priority
                    .as_deref()
                    .and_then(parse_priority)
                    .unwrap_or(TaskPriority::P2Autonomy),
                required_capabilities: BTreeSet::new(),
                status,
                artifact_digest: None,
            })
            .collect(),
    )
}

pub(super) fn request_id(request: &Value) -> Option<(&str, i64)> {
    let id = request["id"]
        .as_str()
        .or_else(|| request["task_id"].as_str())?
        .trim();
    let (node, suffix) = id.strip_prefix("w.")?.split_once('.')?;
    let number: i64 = suffix.parse().ok()?;
    (number > 0 && identifier(node, 64) && number.to_string() == suffix).then_some((node, number))
}

fn identifier(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn bad_request(error: impl Into<String>) -> Reply {
    (400, json!({"error": error.into()}))
}

fn store_error(error: impl std::fmt::Display) -> Reply {
    eprintln!("workflow store: {error}");
    (503, json!({"error": "workflow storage unavailable"}))
}

fn limit(args: &Value, name: &str, default: u64, maximum: u64) -> Result<u64, Reply> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|&n| n > 0 && n <= maximum)
            .ok_or_else(|| bad_request(format!("{name} must be 1..{maximum}"))),
    }
}

fn parse_plan(args: &Value) -> Result<Plan, Reply> {
    if (!args["permissions"].is_null() && args["permissions"].as_str() != Some("read_only"))
        || (!args["executor"].is_null() && args["executor"].as_str() != Some("auto"))
        || !args["model"].is_null()
    {
        return Err(bad_request(
            "workflows require read_only permissions and automatic routing",
        ));
    }
    let objective = args["objective"].as_str().unwrap_or("").trim();
    if objective.is_empty() || objective.chars().count() > OBJECTIVE_CHARS {
        return Err(bad_request("objective must be 1..8000 chars"));
    }
    let Some(raw_steps) = args["steps"]
        .as_array()
        .filter(|list| (1..=MAX_STEPS).contains(&list.len()))
    else {
        return Err(bad_request(format!(
            "steps must be an array of 1..{MAX_STEPS} steps"
        )));
    };
    let mut steps = Vec::with_capacity(raw_steps.len());
    for raw in raw_steps {
        let mut step: Step = serde_json::from_value(raw.clone())
            .map_err(|error| bad_request(format!("invalid workflow step: {error}")))?;
        step.objective = step.objective.trim().to_owned();
        if let Some(priority) = step.priority.as_deref() {
            if parse_priority(priority.trim()).is_none() {
                return Err(bad_request(
                    "step priority must be critical, high, normal or low",
                ));
            }
            step.priority = Some(priority.trim().to_owned());
        }
        if let Some(role) = step.role.as_deref() {
            if parse_role(role.trim()).is_none() {
                return Err(bad_request(
                    "step role must be research, coding, review or verify",
                ));
            }
            step.role = Some(role.trim().to_owned());
        }
        if !identifier(&step.id, 32)
            || step.objective.is_empty()
            || step.objective.chars().count() > OBJECTIVE_CHARS
            || step.depends_on.len() >= MAX_STEPS
            || step.depends_on.iter().collect::<BTreeSet<_>>().len() != step.depends_on.len()
            || [&step.success_criteria, &step.must_contain_all]
                .into_iter()
                .any(|list| {
                    list.len() > LIST_ITEMS
                        || list
                            .iter()
                            .any(|item| item.trim().is_empty() || item.chars().count() > ITEM_CHARS)
                })
        {
            return Err(bad_request(
                "invalid step id, objective, dependencies or artifact checks",
            ));
        }
        steps.push(step);
    }
    graph(&steps, std::iter::repeat(DagNodeStatus::Pending))
        .validate()
        .map_err(|error| bad_request(format!("invalid workflow graph: {error}")))?;
    let lease_secs = match args.get("lease_secs") {
        None => 0,
        Some(_) => limit(args, "lease_secs", DEFAULT_LEASE_SECS, MAX_LEASE_SECS)?,
    };
    let max_rounds = match args.get("max_rounds") {
        None => 0,
        Some(_) => usize::try_from(limit(args, "max_rounds", 1, MAX_ROUNDS)?)
            .expect("maximum rounds fits usize"),
    };
    Ok(Plan {
        objective: objective.to_owned(),
        workspace: args["workspace"].as_str().map(str::to_owned),
        kind: parse_kind(&args["kind"])?,
        context: strings(&args["context"], LIST_ITEMS, ax::policy::CONTEXT_CHARS),
        constraints: strings(&args["constraints"], LIST_ITEMS, ITEM_CHARS),
        success_criteria: strings(&args["success_criteria"], LIST_ITEMS, ITEM_CHARS),
        max_attempts: usize::try_from(limit(args, "max_attempts", 1, MAX_ATTEMPTS as u64)?)
            .expect("maximum attempts fits usize"),
        admission_timeout_secs: limit(
            args,
            "admission_timeout_secs",
            DEFAULT_ADMISSION_SECS,
            MAX_ADMISSION_SECS,
        )?,
        lease_secs,
        max_rounds,
        lineage: super::TaskLineage::default(),
        steps,
    })
}

fn decode(body: &str) -> Result<Workflow, serde_json::Error> {
    serde_json::from_str(body)
}

fn save(db: &Connection, id: i64, workflow: &Workflow) -> Result<(), String> {
    let body = serde_json::to_string(workflow).map_err(|error| error.to_string())?;
    db.execute(
        "UPDATE task_workflows SET active = ?1, body = ?2 WHERE id = ?3",
        params![workflow.active(), body, id],
    )
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub(super) fn delegate(
    shared: &Shared,
    plane: &TaskPlane,
    args: &Value,
    by: &str,
    turn: Option<&str>,
) -> Reply {
    enqueue(shared, plane, args, by, turn).unwrap_or_else(|reply| reply)
}

fn enqueue(
    shared: &Shared,
    plane: &TaskPlane,
    args: &Value,
    by: &str,
    turn: Option<&str>,
) -> Result<Reply, Reply> {
    if let Some(node) = args.get("workflow_node")
        && node.as_str() != Some(shared.config.node.id.as_str())
    {
        return Err((404, json!({"error": "workflow belongs to another node"})));
    }
    let key = args["idempotency_key"]
        .as_str()
        .filter(|key| identifier(key, 80))
        .ok_or_else(|| {
            bad_request(
                "workflow idempotency_key must be 1..80 letters, digits, hyphens or underscores",
            )
        })?;
    let mut plan = parse_plan(args)?;
    plan.lineage = super::parent_lineage(shared, args)?;
    let mut db = plane.workflows.connection().map_err(store_error)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(store_error)?;
    let previous: Option<(i64, String)> = tx
        .query_row(
            "SELECT id, body FROM task_workflows WHERE owner = ?1 AND request_key = ?2",
            params![by, key],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(store_error)?;
    if let Some((id, body)) = previous {
        let workflow = decode(&body).map_err(store_error)?;
        if workflow.plan != plan {
            return Err((
                409,
                json!({"error": "workflow idempotency key already belongs to a different plan"}),
            ));
        }
        let mut reply = workflow.view(id);
        reply["deduplicated"] = json!(true);
        return Ok((200, reply));
    }
    let active: i64 = tx
        .query_row(
            "SELECT count(*) FROM task_workflows WHERE active = 1",
            [],
            |row| row.get(0),
        )
        .map_err(store_error)?;
    if active >= MAX_ACTIVE {
        return Err((429, json!({"error": "too many active workflows"})));
    }
    let (workspace_name, workspace) = plane
        .workspace(plan.workspace.as_deref())
        .map_err(bad_request)?;
    let workflow = Workflow {
        node: shared.config.node.id.clone(),
        owner: by.to_owned(),
        turn: turn.map(str::to_owned),
        workspace_name,
        workspace,
        states: plan.steps.iter().map(|_| StepState::default()).collect(),
        plan,
        cancelling: false,
    };
    let body = serde_json::to_string(&workflow).map_err(store_error)?;
    let id: i64 = tx.query_row(
        "INSERT INTO task_workflows(owner, request_key, active, body) VALUES (?1, ?2, 1, ?3) RETURNING id",
        params![by, key, body], |row| row.get(0),
    ).map_err(store_error)?;
    tx.commit().map_err(store_error)?;
    workflow.mirror_board(shared, id);
    plane.notify_workflows();
    Ok((200, workflow.view(id)))
}

pub(super) fn inspect(
    shared: &Shared,
    plane: &TaskPlane,
    id: i64,
    by: &str,
    cancel: bool,
) -> Reply {
    let run = || -> Result<Reply, Reply> {
        let db = plane.workflows.connection().map_err(store_error)?;
        let body: Option<String> = db
            .query_row(
                "SELECT body FROM task_workflows WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(store_error)?;
        let Some(body) = body else {
            return Err((404, json!({"error": "no such workflow"})));
        };
        let mut workflow = decode(&body).map_err(store_error)?;
        if by != "operator" && by != workflow.owner {
            return Err((404, json!({"error": "no such workflow"})));
        }
        if cancel && workflow.active() {
            workflow.cancelling = true;
            for state in &mut workflow.states {
                if state.phase == Phase::Pending {
                    state.phase = Phase::Cancelled;
                }
            }
            save(&db, id, &workflow).map_err(store_error)?;
            cancel_running(plane, &workflow);
            workflow.mirror_board(shared, id);
            plane.notify_workflows();
        } else if cancel {
            return Err((409, json!({"error": "workflow is already finished"})));
        }
        Ok((200, workflow.view(id)))
    };
    run().unwrap_or_else(|reply| reply)
}

fn cancel_running(plane: &TaskPlane, workflow: &Workflow) {
    let running = plane
        .running
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    for state in &workflow.states {
        if state.phase == Phase::Running
            && let Some(attempt) = state.attempts.last()
            && let Some(cancel) = running.get(&attempt.task_id)
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

pub(super) struct RunCheck {
    pub(super) workflow_id: String,
    pub(super) step_id: String,
    must_contain_all: Vec<String>,
}

impl RunCheck {
    pub(super) fn verify(&self, summary: &str) -> bool {
        !summary.trim().is_empty()
            && self
                .must_contain_all
                .iter()
                .all(|needle| summary.contains(needle))
    }
}

fn can_retry(billing: AgentBilling) -> bool {
    matches!(billing, AgentBilling::Local | AgentBilling::FreeTier)
}

/// Record a failed executor/model/reason triple once, keeping the list small.
fn remember_failure(
    state: &mut StepState,
    outcome: &str,
    error: Option<&str>,
    executor: &str,
    model: Option<&str>,
) {
    let reason = error
        .map(|error| clip(error, FAILURE_HINT_CASE_CHARS))
        .unwrap_or_else(|| outcome.to_owned());
    let door = ClosedDoor {
        executor: executor.to_owned(),
        model: model.map(str::to_owned),
        reason,
        at: unix_now(),
    };
    if !state.closed_doors.iter().any(|existing| {
        existing.executor == door.executor
            && existing.model == door.model
            && existing.reason == door.reason
    }) {
        state.closed_doors.push(door);
        if state.closed_doors.len() > MAX_CLOSED_DOORS {
            state.closed_doors.remove(0);
        }
    }
}

/// Requeue a step after a failed attempt, or fail it once the bounded budget
/// is spent. Never retries an unknown/unsafe outcome.
fn retry_step(state: &mut StepState, limit: usize, outcome: &str) -> bool {
    let retryable = state.attempts.len() < limit
        && state
            .attempts
            .last()
            .is_some_and(|attempt| can_retry(attempt.billing))
        && !matches!(
            outcome,
            "workspace_changed" | "interrupted_or_result_missing"
        );
    if retryable {
        state.phase = Phase::Pending;
        state.ready_at = None;
        true
    } else {
        state.phase = Phase::Failed;
        false
    }
}

/// Bounded, deterministic failure hint for the next attempt. The closed-door
/// list is the only source, so no external text is introduced.
fn failure_hint(state: &StepState) -> Option<String> {
    if state.closed_doors.is_empty() {
        return None;
    }
    let cases: Vec<FailureCase> = state
        .closed_doors
        .iter()
        .map(|door| FailureCase {
            tool_name: door.model.as_deref().map_or_else(
                || door.executor.clone(),
                |model| format!("{}:{model}", door.executor),
            ),
            error_signature: ErrorSignature {
                tokens: vec![clip(&door.reason, FAILURE_HINT_CASE_CHARS)],
            },
            resolution: "別の executor/モデルで再試行する".to_owned(),
        })
        .collect();
    let hints = format_failure_hints(&cases, FAILURE_HINT_TURN_CHARS, FAILURE_HINT_CASE_CHARS);
    (!hints.is_empty()).then(|| {
        format!(
            "prior_failure_hint（同じ失敗を繰り返さない）:\n{}",
            hints.replace('<', "&lt;").replace('>', "&gt;")
        )
    })
}

fn reconcile(shared: &Shared, plane: &TaskPlane, id: i64, workflow: &mut Workflow) -> bool {
    let mut changed = false;
    let owner = workflow.public_id(id);
    let lease_secs = workflow.lease_secs();
    let attempt_limit = workflow.attempt_limit();
    for (step, state) in workflow.plan.steps.iter().zip(&mut workflow.states) {
        if state.phase != Phase::Running {
            continue;
        }
        if state.attempts.is_empty() {
            state.phase = Phase::Failed;
            state.reason = Some("missing_attempt".to_owned());
            changed = true;
            continue;
        }
        let now = unix_now();
        let task_id = state
            .attempts
            .last()
            .map(|attempt| attempt.task_id.clone())
            .unwrap_or_default();
        let board = shared.tasks.get(&task_id);
        let running = plane
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&task_id);
        let observed = board
            .as_ref()
            .map(|task| task.updated_at)
            .unwrap_or(0)
            .max(
                state
                    .attempts
                    .last()
                    .and_then(|attempt| attempt.last_heartbeat_at)
                    .unwrap_or(0),
            )
            .max(
                state
                    .attempts
                    .last()
                    .map(|attempt| attempt.admitted_at)
                    .unwrap_or(0),
            );
        if running {
            let previous = state
                .attempts
                .last()
                .and_then(|attempt| attempt.last_heartbeat_at)
                .unwrap_or(0);
            if observed > previous {
                if let Some(attempt) = state.attempts.last_mut() {
                    attempt.last_heartbeat_at = Some(observed);
                    attempt.lease_expires_at = Some(observed.saturating_add(lease_secs));
                }
                changed = true;
            }
            let deadline = state
                .attempts
                .last()
                .and_then(|attempt| attempt.lease_expires_at)
                .unwrap_or_else(|| observed.saturating_add(lease_secs));
            if now <= deadline {
                continue;
            }
            // Lease expired with no heartbeat or board progress: the worker
            // is wedged. Cancel it, close its door, and requeue within budget.
            let (executor, model) = state
                .attempts
                .last()
                .map(|attempt| (attempt.executor.clone(), attempt.model.clone()))
                .unwrap_or_default();
            if let Some(attempt) = state.attempts.last_mut() {
                attempt.reconciled_at = Some(now);
                attempt.result = Some("timed_out".to_owned());
                attempt.failure_reason = Some("lease_expired".to_owned());
            }
            state.reason = Some("timed_out".to_owned());
            remember_failure(
                state,
                "timed_out",
                Some("lease expired without heartbeat or progress"),
                &executor,
                model.as_deref(),
            );
            let cancel = plane
                .running
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&task_id)
                .cloned();
            if let Some(cancel) = cancel {
                cancel.store(true, Ordering::Relaxed);
            }
            retry_step(state, attempt_limit, "timed_out");
            changed = true;
            continue;
        }
        let result = plane.load_result(&task_id).filter(|result| {
            result["task_id"] == task_id
                && result["workflow"]["id"] == owner
                && result["workflow"]["step"] == step.id
        });
        let cancelled = workflow.cancelling
            || result.as_ref().is_some_and(|r| r["status"] == "cancelled")
            || board
                .as_ref()
                .is_some_and(|task| task.status == TaskStatus::Cancelled);
        let evidence = result
            .as_ref()
            .and_then(|r| r["evidence_id"].as_str())
            .filter(|evidence| *evidence == format!("ev-task-{task_id}"))
            .map(str::to_owned);
        let summary = result
            .as_ref()
            .and_then(|r| r["summary"].as_str())
            .unwrap_or_default();
        let outcome = match (&result, evidence.as_deref()) {
            (Some(result), Some(_))
                if result["status"] == "done"
                    && result["workflow"]["artifact_check_passed"] == true
                    && !summary.trim().is_empty() =>
            {
                state.phase = Phase::Succeeded;
                state.checkpoint = Some(Checkpoint {
                    evidence_id: evidence.clone().unwrap_or_default(),
                    excerpt: clip(summary, EXCERPT_CHARS),
                    workspace_checked: result["workspace_checked"].as_bool().unwrap_or(false),
                });
                "succeeded"
            }
            _ if cancelled => {
                state.phase = Phase::Cancelled;
                "cancelled"
            }
            (Some(result), _) if result["read_only_violation"] == true => "workspace_changed",
            (Some(result), _) if result["end"] == "timed_out" => "timed_out",
            (Some(result), _) if result["end"] == "succeeded" => "artifact_check_failed",
            (Some(_), _) => "worker_failed",
            (None, _)
                if board
                    .as_ref()
                    .is_some_and(|t| t.detail["authentication_blocked"] == true) =>
            {
                "authentication_blocked"
            }
            (None, _) => "interrupted_or_result_missing",
        };
        let failure = result
            .as_ref()
            .and_then(|r| r["error"].as_str())
            .map(|error| clip(error, FAILURE_HINT_CASE_CHARS));
        let (executor, model) = state
            .attempts
            .last()
            .map(|attempt| (attempt.executor.clone(), attempt.model.clone()))
            .unwrap_or_default();
        if let Some(attempt) = state.attempts.last_mut() {
            attempt.evidence_id = evidence;
            attempt.reconciled_at = Some(now);
            attempt.duration_ms = result.as_ref().and_then(|r| r["duration_ms"].as_u64());
            attempt.last_heartbeat_at = Some(observed);
            attempt.result = Some(outcome.to_owned());
            if !matches!(outcome, "succeeded" | "cancelled") {
                attempt.failure_reason =
                    Some(failure.clone().unwrap_or_else(|| outcome.to_owned()));
            }
        }
        state.reason = Some(outcome.to_owned());
        if state.phase == Phase::Running {
            match outcome {
                "succeeded" | "cancelled" => {}
                _ => {
                    remember_failure(
                        state,
                        outcome,
                        failure.as_deref(),
                        &executor,
                        model.as_deref(),
                    );
                    retry_step(state, attempt_limit, outcome);
                }
            }
        }
        changed = true;
    }
    // Propagate failed prerequisites through the DAG, regardless of input order.
    loop {
        let mut blocked = false;
        for (i, step) in workflow.plan.steps.iter().enumerate() {
            if workflow.states[i].phase == Phase::Pending
                && step.depends_on.iter().any(|predecessor| {
                    workflow
                        .plan
                        .steps
                        .iter()
                        .position(|s| &s.id == predecessor)
                        .is_some_and(|j| {
                            let phase = workflow.states[j].phase;
                            phase.dag_status().is_terminal() && phase != Phase::Succeeded
                        })
                })
            {
                workflow.states[i].phase = Phase::Blocked;
                workflow.states[i].reason = Some("dependency_failed".to_owned());
                blocked = true;
            }
        }
        if !blocked {
            return changed;
        }
        changed = true;
    }
}

fn request_for(
    workflow: &Workflow,
    index: usize,
    id: &str,
    selection: &ax::Selection,
) -> (TaskRequest, Vec<String>) {
    let step = &workflow.plan.steps[index];
    let state = &workflow.states[index];
    let task_id = format!("{id}-{}-{}", step.id, state.attempts.len() + 1);
    let mut depends_on = vec![id.to_owned()];
    let mut context = workflow.plan.context.clone();
    for dependency in &step.depends_on {
        let Some(parent) = workflow
            .plan
            .steps
            .iter()
            .position(|step| &step.id == dependency)
        else {
            continue;
        };
        let predecessor = &workflow.states[parent];
        if let Some(attempt) = predecessor.attempts.last() {
            depends_on.push(attempt.task_id.clone());
        }
        if step.include_dependency_context
            && let Some(checkpoint) = &predecessor.checkpoint
        {
            let excerpt = checkpoint.excerpt.replace('<', "&lt;").replace('>', "&gt;");
            context.push(format!(
                "Workflow step {dependency}, external evidence {}.\n{excerpt}",
                checkpoint.evidence_id
            ));
        }
    }
    if let Some(hint) = failure_hint(state) {
        // Insert first so the bounded budget cannot drop the retry hint.
        context.insert(0, hint);
    }
    let mut budget = CONTEXT_TOTAL_CHARS;
    context.retain(|excerpt| {
        let local = excerpt.chars().count();
        if local > budget {
            return false;
        }
        budget -= local;
        true
    });
    (
        TaskRequest {
            task_id,
            kind: step_kind(step, &workflow.plan),
            objective: step.objective.clone(),
            success_criteria: if step.success_criteria.is_empty() {
                workflow.plan.success_criteria.clone()
            } else {
                step.success_criteria.clone()
            },
            workspace: workflow.workspace.clone(),
            context,
            constraints: workflow.plan.constraints.clone(),
            permissions: TaskPermissions::ReadOnly,
            model: selection.model.clone(),
            resume_session: None,
        },
        depends_on,
    )
}

/// Current per-executor occupancy, the load term in ranking.
fn slot_loads(plane: &TaskPlane) -> std::collections::HashMap<String, usize> {
    plane
        .slots
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .per_executor
        .clone()
}

/// Total order over executors: open door first, then free capacity, verified
/// success rate, lower average duration, billing preference, and finally the
/// task-kind preference that static routing already used.
#[allow(clippy::type_complexity)]
fn rank_executor(
    executor: &Arc<dyn ax::TaskExecutor>,
    state: &StepState,
    loads: &std::collections::HashMap<String, usize>,
    stats: &std::collections::HashMap<String, ExecutorStat>,
    kind: TaskKind,
) -> (u8, i64, i64, i64, i64, u8) {
    let spec = executor.spec();
    let open = u8::from(
        !state
            .closed_doors
            .iter()
            .any(|door| door.executor == spec.name),
    );
    let load = loads.get(&spec.name).copied().unwrap_or(0);
    let free = spec.max_concurrent.saturating_sub(load);
    let capacity_bps =
        i64::try_from(free.saturating_mul(10_000) / spec.max_concurrent).unwrap_or(10_000);
    let stat = stats.get(&spec.name).copied().unwrap_or_default();
    let duration_score = match stat.avg_duration_ms() {
        Some(ms) => {
            i64::from(u32::MAX)
                - i64::try_from(ms.min(u64::from(u32::MAX))).unwrap_or(i64::from(u32::MAX))
        }
        None => 0,
    };
    (
        open,
        capacity_bps,
        stat.success_rate_bps(),
        duration_score,
        -i64::from(spec.default_billing.rank()),
        u8::from(spec.prefer_for.contains(&kind)),
    )
}

/// When the closed door names the executor's default model but another
/// auto-eligible model is open, escalate to it instead of repeating the same
/// model. Returns `None` when the default is still usable.
fn alternate_model(
    catalog: &ax::ModelCatalog,
    state: &StepState,
    executor: &str,
    default_model: Option<&str>,
) -> Option<String> {
    let closed: Vec<&str> = state
        .closed_doors
        .iter()
        .filter(|door| door.executor == executor)
        .filter_map(|door| door.model.as_deref())
        .collect();
    let default_closed = default_model.is_some_and(|model| closed.contains(&model));
    if !default_closed {
        return None;
    }
    catalog
        .executors
        .get(executor)?
        .models
        .iter()
        .filter(|model| model.available && model.billing.auto_eligible())
        .filter(|model| !closed.contains(&model.id.model.as_str()))
        .min_by_key(|model| model.billing.rank())
        .map(|model| model.id.model.clone())
}

/// Returns true when the step was admitted. Persist its unique attempt before
/// spawning so a restart can reconcile the result or identify an interruption.
fn dispatch(
    shared: &Shared,
    plane: &Arc<TaskPlane>,
    db: &Connection,
    id: i64,
    workflow: &mut Workflow,
    index: usize,
) -> Result<bool, String> {
    let registry = plane.registry();
    let state = &workflow.states[index];
    let step = &workflow.plan.steps[index];
    let kind = step_kind(step, &workflow.plan);
    let catalog = plane.catalog_snapshot();
    let loads = slot_loads(plane);
    let stats = plane.executor_stats_snapshot();
    let mut usable: Vec<_> = {
        let slots = plane
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .all()
            .iter()
            .filter(|executor| slots.admits(executor.spec(), plane.config.max_concurrent))
            .cloned()
            .collect()
    };
    usable.retain(|executor| executor_ready(plane, executor.as_ref(), &catalog));
    let mut available: Vec<_> = usable
        .iter()
        .filter(|executor| {
            !state
                .closed_doors
                .iter()
                .any(|door| door.executor == executor.spec().name)
        })
        .cloned()
        .collect();
    if available.is_empty() {
        // Nothing open: reuse a closed executor only while the bounded retry
        // budget allows, preferring a different model when one is available.
        if state.attempts.len() >= workflow.attempt_limit() {
            return Ok(false);
        }
        available = usable;
    }
    if available.is_empty() {
        return Ok(false);
    }
    available.sort_by(|a, b| {
        rank_executor(b, state, &loads, &stats, kind)
            .cmp(&rank_executor(a, state, &loads, &stats, kind))
            .then_with(|| a.spec().name.cmp(&b.spec().name))
    });
    while !available.is_empty() {
        let executor = available.remove(0);
        let name = executor.spec().name.clone();
        let model_override = alternate_model(
            &catalog,
            state,
            &name,
            executor.spec().default_model.as_deref(),
        );
        let pool: Vec<_> = registry
            .all()
            .iter()
            .map(|executor| ax::Candidate {
                spec: executor.spec(),
                healthy: executor_ready(plane, executor.as_ref(), &catalog),
            })
            .collect();
        let (selection, shadow_choice) = select_task(
            plane,
            kind,
            Some(&name),
            model_override.as_deref(),
            &pool,
            &catalog,
        );
        let Ok(selection) = selection else {
            continue;
        };
        if !state.attempts.is_empty() && !can_retry(selection.billing) {
            continue;
        }
        let Some(slot) = plane.try_acquire(executor.spec()) else {
            continue;
        };
        let admission = match admit_executor(plane, &selection, executor) {
            Ok(admission) => admission,
            Err(_) => continue,
        };
        let workflow_id = workflow.public_id(id);
        let (request, depends_on) = request_for(workflow, index, &workflow_id, &selection);
        let lineage = super::TaskLineage {
            root_id: Some(
                workflow
                    .plan
                    .lineage
                    .root_id
                    .clone()
                    .unwrap_or_else(|| workflow_id.clone()),
            ),
            parent_id: Some(workflow_id.clone()),
            depth: workflow.plan.lineage.depth.saturating_add(1),
        };
        let check = RunCheck {
            workflow_id,
            step_id: step.id.clone(),
            must_contain_all: step.must_contain_all.clone(),
        };
        let start = Start {
            title: format!("委譲: {}", step.objective),
            request,
            workspace_name: workflow.workspace_name.clone(),
            selection,
            depends_on,
            by: workflow.owner.clone(),
            continues: None,
            eval: None,
            shadow_choice,
            reuse_worktree: None,
            lineage,
        };
        let lease_secs = workflow.lease_secs();
        let state = &mut workflow.states[index];
        state.phase = Phase::Running;
        state.reason = None;
        let admitted_at = unix_now();
        let lease_expires_at = admitted_at.saturating_add(lease_secs);
        state.attempts.push(Attempt {
            task_id: start.request.task_id.clone(),
            executor: start.selection.executor.clone(),
            model: start.selection.model.clone(),
            billing: start.selection.billing,
            admitted_at,
            reconciled_at: None,
            duration_ms: None,
            result: None,
            evidence_id: None,
            lease_expires_at: Some(lease_expires_at),
            last_heartbeat_at: Some(admitted_at),
            failure_reason: None,
        });
        if let Err(error) = save(db, id, workflow) {
            plane
                .ledger
                .settle(&admission.reservation, None, None, true);
            return Err(error);
        }
        let _ = start_admitted_task(shared, plane, start, admission, Some((check, slot)));
        return Ok(true);
    }
    Ok(false)
}

fn tick_one(
    shared: &Shared,
    plane: &Arc<TaskPlane>,
    db: &Connection,
    id: i64,
    workflow: &mut Workflow,
) -> Result<(), String> {
    let mut changed = reconcile(shared, plane, id, workflow);
    if workflow.cancelling {
        cancel_running(plane, workflow);
    } else {
        let graph = workflow.graph();
        let mut inflight = workflow
            .states
            .iter()
            .filter(|state| state.phase == Phase::Running)
            .count();
        for node in graph.ready_nodes() {
            if inflight >= MAX_PARALLEL {
                break;
            }
            let Some(index) = workflow
                .plan
                .steps
                .iter()
                .position(|step| step.id == node.id)
            else {
                continue;
            };
            let state = &mut workflow.states[index];
            if state.ready_at.is_none() {
                state.ready_at = Some(unix_now());
                changed = true;
            }
            if state.ready_at.is_some_and(|ready| {
                unix_now().saturating_sub(ready) >= workflow.plan.admission_timeout_secs
            }) {
                state.phase = Phase::Failed;
                state.reason = Some("admission_timeout".to_owned());
                changed = true;
                continue;
            }
            if !plane
                .workspace(Some(&workflow.workspace_name))
                .is_ok_and(|(_, path)| path == workflow.workspace)
            {
                state.phase = Phase::Failed;
                state.reason = Some("workspace_changed_or_not_allowlisted".to_owned());
                changed = true;
                continue;
            }
            if dispatch(shared, plane, db, id, workflow, index)? {
                inflight += 1;
                // Dispatch already persisted all transitions in the workflow.
                changed = false;
            } else if workflow.states[index].reason.is_none() {
                workflow.states[index].reason =
                    Some("waiting_for_eligible_executor_or_quota".to_owned());
                changed = true;
            }
        }
    }
    if changed {
        save(db, id, workflow)?;
    }
    workflow.mirror_board(shared, id);
    Ok(())
}

pub(super) fn tick(shared: &Shared, plane: &Arc<TaskPlane>) -> Result<bool, String> {
    let db = plane.workflows.connection()?;
    let rows = {
        let mut statement = db
            .prepare("SELECT id, body FROM task_workflows WHERE active = 1 ORDER BY id")
            .map_err(|error| error.to_string())?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|error| error.to_string())?
    };
    let mut active = false;
    for (id, body) in rows {
        let mut workflow = decode(&body).map_err(|error| error.to_string())?;
        tick_one(shared, plane, &db, id, &mut workflow)?;
        active |= workflow.active();
    }
    Ok(active)
}

pub(super) fn spawn(shared: &Arc<Shared>) {
    let Some(plane) = shared.task_plane.clone() else {
        return;
    };
    if let Err(error) = &plane.workflows.0 {
        store_error(error);
        return;
    }
    let weak = Arc::downgrade(shared);
    let _ = std::thread::Builder::new()
        .name("task-workflows".to_owned())
        .spawn(move || {
            while let Some(shared) = weak.upgrade() {
                let interval = match tick(&shared, &plane) {
                    Ok(true) => Duration::from_millis(200),
                    Ok(false) => Duration::from_secs(1),
                    Err(error) => {
                        store_error(error);
                        Duration::from_secs(5)
                    }
                };
                drop(shared);
                plane.wait_for_workflows(interval);
            }
        });
}

#[cfg(test)]
mod task_workflow_tests {
    use super::*;

    fn plain_plan() -> Plan {
        Plan {
            objective: "test".to_owned(),
            workspace: None,
            kind: TaskKind::Research,
            context: Vec::new(),
            constraints: Vec::new(),
            success_criteria: Vec::new(),
            max_attempts: 2,
            admission_timeout_secs: DEFAULT_ADMISSION_SECS,
            lease_secs: 0,
            max_rounds: 0,
            lineage: crate::task_orchestrator::TaskLineage::default(),
            steps: Vec::new(),
        }
    }

    fn workflow_with(plan: Plan) -> Workflow {
        Workflow {
            node: "test".to_owned(),
            owner: "operator".to_owned(),
            turn: None,
            workspace_name: "ws".to_owned(),
            workspace: PathBuf::from("/tmp/ws"),
            states: plan.steps.iter().map(|_| StepState::default()).collect(),
            plan,
            cancelling: false,
        }
    }

    #[test]
    fn priority_and_role_drive_the_dag_node() {
        let mut plan = plain_plan();
        plan.steps = vec![
            Step {
                id: "critical".to_owned(),
                objective: "a".to_owned(),
                kind: None,
                depends_on: Vec::new(),
                success_criteria: Vec::new(),
                must_contain_all: Vec::new(),
                include_dependency_context: false,
                priority: Some("critical".to_owned()),
                role: None,
            },
            Step {
                id: "review".to_owned(),
                objective: "b".to_owned(),
                kind: None,
                depends_on: Vec::new(),
                success_criteria: Vec::new(),
                must_contain_all: Vec::new(),
                include_dependency_context: false,
                priority: Some("low".to_owned()),
                role: Some("verify".to_owned()),
            },
        ];
        let graph = graph(&plan.steps, std::iter::repeat(DagNodeStatus::Pending));
        assert_eq!(graph.nodes()[0].priority, TaskPriority::P0Realtime);
        assert_eq!(graph.nodes()[1].priority, TaskPriority::P3NightlyBatch);
        assert_eq!(step_kind(&plan.steps[1], &plan), TaskKind::Review);
        assert_eq!(graph.ready_nodes()[0].id, "critical");
    }

    #[test]
    fn closed_doors_are_bounded_and_hints_stay_inside_the_budget() {
        let mut state = StepState::default();
        for i in 0..(MAX_CLOSED_DOORS + 4) {
            remember_failure(
                &mut state,
                "worker_failed",
                Some(&format!("failure {i}")),
                &format!("executor-{i}"),
                Some("model-1"),
            );
        }
        assert_eq!(state.closed_doors.len(), MAX_CLOSED_DOORS);
        let hint = failure_hint(&state).expect("hint");
        assert!(hint.contains("prior_failure_hint"));
        assert!(hint.chars().count() <= FAILURE_HINT_TURN_CHARS + 64);
        assert!(
            state
                .closed_doors
                .iter()
                .all(|door| door.executor.starts_with("executor-"))
        );
    }

    #[test]
    fn lease_and_attempt_budget_are_bounded() {
        let workflow = workflow_with(plain_plan());
        assert_eq!(workflow.lease_secs(), DEFAULT_LEASE_SECS);
        assert_eq!(workflow.attempt_limit(), 2);
        let mut plan = plain_plan();
        plan.lease_secs = 1;
        plan.max_rounds = 1;
        let workflow = workflow_with(plan);
        assert_eq!(workflow.lease_secs(), 1);
        assert_eq!(workflow.attempt_limit(), 1);
    }

    #[test]
    fn strict_checkpoint_contract_rejects_empty_or_missing_markers() {
        let check = RunCheck {
            workflow_id: "w.test.1".to_owned(),
            step_id: "s".to_owned(),
            must_contain_all: vec!["evidence".to_owned()],
        };
        assert!(!check.verify(""));
        assert!(!check.verify("   "));
        assert!(!check.verify("no marker"));
        assert!(check.verify("claimed evidence here"));
    }

    #[test]
    fn old_persisted_workflow_bodies_decode_with_defaults() {
        let body = json!({
            "node": "test",
            "owner": "operator",
            "turn": null,
            "workspace_name": "ws",
            "workspace": "/tmp/ws",
            "plan": {
                "objective": "old",
                "workspace": null,
                "kind": "research",
                "context": [],
                "constraints": [],
                "success_criteria": [],
                "max_attempts": 2,
                "admission_timeout_secs": 60,
                "steps": [{
                    "id": "s",
                    "objective": "old step",
                    "depends_on": [],
                    "success_criteria": [],
                    "must_contain_all": [],
                    "include_dependency_context": false
                }]
            },
            "states": [{
                "phase": "running",
                "attempts": [{
                    "task_id": "w.test.1-s-1",
                    "executor": "fake",
                    "model": "fake-1",
                    "billing": "local",
                    "admitted_at": 1,
                    "reconciled_at": null,
                    "duration_ms": null,
                    "result": null,
                    "evidence_id": null
                }],
                "ready_at": 1,
                "reason": null,
                "checkpoint": null
            }],
            "cancelling": false
        })
        .to_string();
        let workflow = decode(&body).expect("decodes");
        assert_eq!(workflow.lease_secs(), DEFAULT_LEASE_SECS);
        assert_eq!(workflow.attempt_limit(), 2);
        assert!(workflow.states[0].closed_doors.is_empty());
        assert!(workflow.states[0].attempts[0].lease_expires_at.is_none());
        assert!(workflow.states[0].attempts[0].last_heartbeat_at.is_none());
        assert!(workflow.states[0].attempts[0].failure_reason.is_none());
        assert!(workflow.plan.steps[0].priority.is_none());
        assert!(workflow.plan.steps[0].role.is_none());
    }
}

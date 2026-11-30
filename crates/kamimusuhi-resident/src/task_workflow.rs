//! Durable read-only workflows built on the regular task worker.
//!
//! The workflow store owns readiness and checkpoints. The task board mirrors
//! workflow progress and is never used as proof that a step succeeded.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};

use kamimusuhi_core::task_dag::{DagNode, DagNodeStatus, JoinPolicy, TaskDag, TaskPriority};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

use super::{
    AgentBilling, Arc, CONTEXT_TOTAL_CHARS, Deserialize, Duration, ITEM_CHARS, LIST_ITEMS, Mutex,
    NewTask, OBJECTIVE_CHARS, Ordering, Path, PathBuf, Shared, Start, TaskKind, TaskPermissions,
    TaskPlane, TaskRequest, TaskStatus, Value, admit_executor, ax, clip, executor_ready, json,
    parse_kind, select_task, start_admitted_task, strings, unix_now,
};

const MAX_ACTIVE: i64 = 16;
const MAX_STEPS: usize = 12;
const MAX_PARALLEL: usize = 3;
const MAX_ATTEMPTS: usize = 3;
const DEFAULT_ADMISSION_SECS: u64 = 60;
const MAX_ADMISSION_SECS: u64 = 3_600;
const EXCERPT_CHARS: usize = 1_200;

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
                    "status": state.phase,
                    "reason": state.reason,
                    "attempts": state.attempts,
                    "checkpoint": state.checkpoint,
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

fn graph(steps: &[Step], statuses: impl IntoIterator<Item = DagNodeStatus>) -> TaskDag {
    TaskDag::new(
        steps
            .iter()
            .zip(statuses)
            .map(|(step, status)| DagNode {
                id: step.id.clone(),
                depends_on: step.depends_on.clone(),
                join: JoinPolicy::All,
                priority: TaskPriority::P2Autonomy,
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
        return Err(bad_request("steps must be an array of 1..12 steps"));
    };
    let mut steps = Vec::with_capacity(raw_steps.len());
    for raw in raw_steps {
        let mut step: Step = serde_json::from_value(raw.clone())
            .map_err(|error| bad_request(format!("invalid workflow step: {error}")))?;
        step.objective = step.objective.trim().to_owned();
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
    let plan = parse_plan(args)?;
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

fn reconcile(shared: &Shared, plane: &TaskPlane, id: i64, workflow: &mut Workflow) -> bool {
    let mut changed = false;
    let owner = workflow.public_id(id);
    for (step, state) in workflow.plan.steps.iter().zip(&mut workflow.states) {
        if state.phase != Phase::Running {
            continue;
        }
        let attempt_count = state.attempts.len();
        let Some(attempt) = state.attempts.last_mut() else {
            state.phase = Phase::Failed;
            state.reason = Some("missing_attempt".to_owned());
            changed = true;
            continue;
        };
        if plane
            .running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&attempt.task_id)
        {
            continue;
        }
        let result = plane.load_result(&attempt.task_id).filter(|result| {
            result["task_id"] == attempt.task_id
                && result["workflow"]["id"] == owner
                && result["workflow"]["step"] == step.id
        });
        let board = shared.tasks.get(&attempt.task_id);
        let cancelled = workflow.cancelling
            || result.as_ref().is_some_and(|r| r["status"] == "cancelled")
            || board
                .as_ref()
                .is_some_and(|task| task.status == TaskStatus::Cancelled);
        let evidence = result
            .as_ref()
            .and_then(|r| r["evidence_id"].as_str())
            .filter(|evidence| *evidence == format!("ev-task-{}", attempt.task_id))
            .map(str::to_owned);
        attempt.evidence_id.clone_from(&evidence);
        attempt.reconciled_at = Some(unix_now());
        attempt.duration_ms = result.as_ref().and_then(|r| r["duration_ms"].as_u64());
        let outcome = match (&result, evidence) {
            (Some(result), Some(evidence_id))
                if result["status"] == "done"
                    && result["workflow"]["artifact_check_passed"] == true =>
            {
                state.phase = Phase::Succeeded;
                state.checkpoint = Some(Checkpoint {
                    evidence_id,
                    excerpt: clip(
                        result["summary"].as_str().unwrap_or_default(),
                        EXCERPT_CHARS,
                    ),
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
        attempt.result = Some(outcome.to_owned());
        state.reason = Some(outcome.to_owned());
        if state.phase == Phase::Running {
            state.phase = if attempt_count < workflow.plan.max_attempts
                && can_retry(attempt.billing)
                && !matches!(
                    outcome,
                    "workspace_changed" | "interrupted_or_result_missing"
                ) {
                state.ready_at = None;
                Phase::Pending
            } else {
                Phase::Failed
            };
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
            kind: step.kind.unwrap_or(workflow.plan.kind),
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
    let mut available: Vec<_> = {
        let slots = plane
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        registry
            .all()
            .iter()
            .filter(|executor| {
                slots.admits(executor.spec(), plane.config.max_concurrent)
                    && !state
                        .attempts
                        .iter()
                        .any(|a| a.executor == executor.spec().name)
            })
            .cloned()
            .collect()
    };
    if available.is_empty() {
        return Ok(false);
    }
    let catalog = plane.catalog_snapshot();
    available.retain(|executor| executor_ready(plane, executor.as_ref(), &catalog));
    let step = &workflow.plan.steps[index];
    let kind = step.kind.unwrap_or(workflow.plan.kind);
    while !available.is_empty() {
        let pool: Vec<_> = available
            .iter()
            .map(|e| ax::Candidate {
                spec: e.spec(),
                healthy: true,
            })
            .collect();
        let (selection, shadow_choice) = select_task(plane, kind, None, None, &pool, &catalog);
        let Ok(selection) = selection else {
            break;
        };
        let Some(chosen) = available
            .iter()
            .position(|e| e.spec().name == selection.executor)
        else {
            break;
        };
        let executor = available.remove(chosen);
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
        };
        let state = &mut workflow.states[index];
        state.phase = Phase::Running;
        state.reason = None;
        state.attempts.push(Attempt {
            task_id: start.request.task_id.clone(),
            executor: start.selection.executor.clone(),
            model: start.selection.model.clone(),
            billing: start.selection.billing,
            admitted_at: unix_now(),
            reconciled_at: None,
            duration_ms: None,
            result: None,
            evidence_id: None,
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

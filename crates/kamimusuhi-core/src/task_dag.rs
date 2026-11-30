//! Hierarchical task DAGs, fleet scheduling and the sister intercom envelope.
//!
//! Wave 4b/5 turns a flat queue of work into an explicit dependency graph, and
//! gives a small heterogeneous fleet a deterministic way to decide what runs
//! where. Three properties are load-bearing.
//!
//! **Validated before used.** A DAG that contains a cycle, a dangling
//! dependency or a duplicate id is rejected rather than silently treated as a
//! partial order. Scheduling over an invalid graph would make readiness
//! depend on whichever node happened to be visited first.
//!
//! **Deterministic.** Readiness and placement are pure functions of the graph
//! and the declared fleet. Every tie is broken by id, so the same inputs
//! always produce the same decision, independent of hash iteration order or
//! the order the caller supplied the fleet in.
//!
//! **Preemption is narrow.** Only a realtime (`P0`) task may displace work,
//! and only background (`P2`/`P3`) work that is already running. Interactive
//! and other realtime work is never sacrificed by this scheduler.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::mutation::UnknownVocabulary;

/// How urgent a node is. Lower sorts first, so `P0Realtime` is the most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPriority {
    /// A person is waiting on the result right now.
    P0Realtime,
    /// An interactive task, but not on the realtime path.
    P1InteractiveTask,
    /// Autonomous background work.
    P2Autonomy,
    /// Nightly batch work; the first thing that may yield.
    P3NightlyBatch,
}

impl TaskPriority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P0Realtime => "p0_realtime",
            Self::P1InteractiveTask => "p1_interactive_task",
            Self::P2Autonomy => "p2_autonomy",
            Self::P3NightlyBatch => "p3_nightly_batch",
        }
    }

    /// Whether this priority may be preempted by realtime work.
    pub const fn is_preemptible_background(self) -> bool {
        matches!(self, Self::P2Autonomy | Self::P3NightlyBatch)
    }
}

impl fmt::Display for TaskPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskPriority {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "p0_realtime" => Self::P0Realtime,
            "p1_interactive_task" => Self::P1InteractiveTask,
            "p2_autonomy" => Self::P2Autonomy,
            "p3_nightly_batch" => Self::P3NightlyBatch,
            other => return Err(UnknownVocabulary::new("task_priority", other)),
        })
    }
}

/// How a node's dependencies are combined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinPolicy {
    /// Every dependency must have succeeded.
    All,
    /// One successful dependency is enough.
    Any,
}

impl JoinPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Any => "any",
        }
    }
}

impl fmt::Display for JoinPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JoinPolicy {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "all" => Self::All,
            "any" => Self::Any,
            other => return Err(UnknownVocabulary::new("join_policy", other)),
        })
    }
}

/// Lifecycle of one DAG node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DagNodeStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    /// Stopped so a higher-priority task could take its slot. Resumable.
    Yielded,
}

impl DagNodeStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Yielded => "yielded",
        }
    }

    /// Whether the node has finished and can never run again in this graph.
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for DagNodeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DagNodeStatus {
    type Err = UnknownVocabulary;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "yielded" => Self::Yielded,
            other => return Err(UnknownVocabulary::new("dag_node_status", other)),
        })
    }
}

/// One unit of work in the graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DagNode {
    pub id: String,
    pub depends_on: Vec<String>,
    pub join: JoinPolicy,
    pub priority: TaskPriority,
    pub required_capabilities: BTreeSet<String>,
    pub status: DagNodeStatus,
    /// Digest of the artifact this node produced, if any.
    pub artifact_digest: Option<String>,
}

/// A validated-or-rejectable directed acyclic graph of task nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDag {
    pub nodes: Vec<DagNode>,
}

impl TaskDag {
    pub fn new(nodes: Vec<DagNode>) -> Self {
        Self { nodes }
    }

    pub fn nodes(&self) -> &[DagNode] {
        &self.nodes
    }

    /// Reject duplicate ids, dangling dependencies and cycles.
    ///
    /// Check order is deliberate: duplicates and missing targets are reported
    /// before cycle detection, because a dangling edge makes cycle detection
    /// meaningless.
    pub fn validate(&self) -> Result<(), DagError> {
        let mut ids = BTreeSet::new();
        for node in &self.nodes {
            if !ids.insert(node.id.as_str()) {
                return Err(DagError::DuplicateNodeId);
            }
        }

        for node in &self.nodes {
            for dependency in &node.depends_on {
                if !ids.contains(dependency.as_str()) {
                    return Err(DagError::MissingDependency);
                }
            }
        }

        // Kahn's algorithm. Any node left with a non-zero indegree is part of,
        // or reachable from, a cycle.
        let mut indegree: BTreeMap<&str, usize> = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), 0usize))
            .collect();
        let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for node in &self.nodes {
            for dependency in &node.depends_on {
                if let Some(count) = indegree.get_mut(node.id.as_str()) {
                    *count += 1;
                }
                dependents
                    .entry(dependency.as_str())
                    .or_default()
                    .push(node.id.as_str());
            }
        }

        let mut ready: BTreeSet<&str> = indegree
            .iter()
            .filter(|(_, count)| **count == 0)
            .map(|(id, _)| *id)
            .collect();
        let mut visited = 0usize;
        while let Some(id) = ready.pop_first() {
            visited += 1;
            if let Some(children) = dependents.get(id) {
                for child in children {
                    if let Some(count) = indegree.get_mut(*child) {
                        *count -= 1;
                        if *count == 0 {
                            ready.insert(*child);
                        }
                    }
                }
            }
        }

        if visited == self.nodes.len() {
            Ok(())
        } else {
            Err(DagError::CycleDetected)
        }
    }

    /// Pending nodes whose dependencies are satisfied, in `(priority, id)` order.
    ///
    /// A node with no dependencies is a root and is ready under either join
    /// policy: there is no dependency left unsatisfied.
    pub fn ready_nodes(&self) -> Vec<&DagNode> {
        let statuses: BTreeMap<&str, DagNodeStatus> = self
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node.status))
            .collect();

        let mut ready: Vec<&DagNode> = self
            .nodes
            .iter()
            .filter(|node| node.status == DagNodeStatus::Pending)
            .filter(|node| dependencies_satisfied(node, &statuses))
            .collect();
        ready.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        ready
    }

    /// Match ready tasks to fleet nodes and decide what, if anything, yields.
    pub fn schedule_next(&self, fleet: &[FleetNode]) -> ScheduleDecision {
        let mut decision = ScheduleDecision::default();
        let mut extra_jobs: BTreeMap<String, usize> = BTreeMap::new();
        let mut yielded_jobs: BTreeMap<String, usize> = BTreeMap::new();
        let mut preempted: BTreeSet<String> = BTreeSet::new();

        // Preemption is only meaningful if there is background work in flight.
        // A running node is the graph's evidence that some slot may yield.
        let background_running = self.nodes.iter().any(|node| {
            node.status == DagNodeStatus::Running && node.priority.is_preemptible_background()
        });

        for task in self.ready_nodes() {
            if let Some(node) = best_node(task, fleet, &extra_jobs, &yielded_jobs) {
                *extra_jobs.entry(node.node_id.clone()).or_insert(0) += 1;
                decision.assignments.push(TaskAssignment {
                    task_id: task.id.clone(),
                    node_id: node.node_id.clone(),
                });
                continue;
            }

            if task.priority != TaskPriority::P0Realtime || !background_running {
                continue;
            }

            let candidate = fleet
                .iter()
                .filter(|node| node.healthy && node.supports(&task.required_capabilities))
                .filter(|node| node.active_jobs > 0)
                .filter(|node| !preempted.contains(&node.node_id))
                .filter(|node| load(node, &extra_jobs, &yielded_jobs) >= node.max_jobs)
                .min_by_key(|node| {
                    node_rank(task.priority, node, load(node, &extra_jobs, &yielded_jobs))
                });

            let Some(node) = candidate else {
                continue;
            };

            // One running background job yields, and the realtime task takes
            // the freed slot. A node is preempted at most once per decision.
            preempted.insert(node.node_id.clone());
            *yielded_jobs.entry(node.node_id.clone()).or_insert(0) += 1;
            *extra_jobs.entry(node.node_id.clone()).or_insert(0) += 1;
            decision.preempt_node_ids.push(node.node_id.clone());
            decision.assignments.push(TaskAssignment {
                task_id: task.id.clone(),
                node_id: node.node_id.clone(),
            });
        }

        decision.preempt_node_ids.sort();
        decision.preempt_node_ids.dedup();
        decision
    }
}

/// Schedule the next round of work. Free-function form of
/// [`TaskDag::schedule_next`].
pub fn schedule_next(dag: &TaskDag, fleet: &[FleetNode]) -> ScheduleDecision {
    dag.schedule_next(fleet)
}

fn dependencies_satisfied(node: &DagNode, statuses: &BTreeMap<&str, DagNodeStatus>) -> bool {
    if node.depends_on.is_empty() {
        return true;
    }
    match node.join {
        JoinPolicy::All => node
            .depends_on
            .iter()
            .all(|dependency| statuses.get(dependency.as_str()) == Some(&DagNodeStatus::Succeeded)),
        JoinPolicy::Any => node
            .depends_on
            .iter()
            .any(|dependency| statuses.get(dependency.as_str()) == Some(&DagNodeStatus::Succeeded)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DagError {
    #[error("task DAG contains a cycle")]
    CycleDetected,
    #[error("task DAG references a dependency that does not exist")]
    MissingDependency,
    #[error("task DAG contains duplicate node ids")]
    DuplicateNodeId,
}

/// One machine in the execution fleet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetNode {
    pub node_id: String,
    pub always_on: bool,
    pub healthy: bool,
    pub capabilities: BTreeSet<String>,
    pub active_jobs: usize,
    pub max_jobs: usize,
}

impl FleetNode {
    /// The topology this deployment actually has: an always-on leader, three
    /// always-on workers, and an on-demand portal that is reached for
    /// interactive work first.
    pub fn canonical_fleet() -> Vec<Self> {
        vec![
            Self {
                node_id: "agents-laptop".to_owned(),
                always_on: true,
                healthy: true,
                capabilities: capability_set(&["orchestrate", "delegate", "review", "generate"]),
                active_jobs: 0,
                max_jobs: 4,
            },
            Self {
                node_id: "imac".to_owned(),
                always_on: true,
                healthy: true,
                capabilities: capability_set(&["generate", "compute", "review"]),
                active_jobs: 0,
                max_jobs: 2,
            },
            Self {
                node_id: "6f".to_owned(),
                always_on: true,
                healthy: true,
                capabilities: capability_set(&["generate", "compute"]),
                active_jobs: 0,
                max_jobs: 2,
            },
            Self {
                node_id: "tb250".to_owned(),
                always_on: true,
                healthy: true,
                capabilities: capability_set(&["generate", "compute", "batch"]),
                active_jobs: 0,
                max_jobs: 2,
            },
            Self {
                node_id: "mac".to_owned(),
                always_on: false,
                healthy: true,
                capabilities: capability_set(&["portal", "interactive", "generate"]),
                active_jobs: 0,
                max_jobs: 1,
            },
        ]
    }

    fn supports(&self, required: &BTreeSet<String>) -> bool {
        required.is_subset(&self.capabilities)
    }
}

fn capability_set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// One task-to-node placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAssignment {
    pub task_id: String,
    pub node_id: String,
}

/// What the scheduler decided for one round.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleDecision {
    pub assignments: Vec<TaskAssignment>,
    /// Nodes whose running background work should yield a slot.
    pub preempt_node_ids: Vec<String>,
}

fn load(
    node: &FleetNode,
    extra_jobs: &BTreeMap<String, usize>,
    yielded_jobs: &BTreeMap<String, usize>,
) -> usize {
    let extra = extra_jobs.get(&node.node_id).copied().unwrap_or(0);
    let yielded = yielded_jobs.get(&node.node_id).copied().unwrap_or(0);
    node.active_jobs
        .saturating_sub(yielded)
        .saturating_add(extra)
}

fn best_node<'a>(
    task: &DagNode,
    fleet: &'a [FleetNode],
    extra_jobs: &BTreeMap<String, usize>,
    yielded_jobs: &BTreeMap<String, usize>,
) -> Option<&'a FleetNode> {
    fleet
        .iter()
        .filter(|node| node.healthy && node.supports(&task.required_capabilities))
        .filter(|node| load(node, extra_jobs, yielded_jobs) < node.max_jobs)
        .min_by_key(|node| node_rank(task.priority, node, load(node, extra_jobs, yielded_jobs)))
}

/// Total order over eligible nodes. Affinity comes first: background work
/// prefers always-on capacity, while realtime and interactive work prefers the
/// on-demand portal. Load and then id make the order total.
fn node_rank(priority: TaskPriority, node: &FleetNode, load: usize) -> (u8, usize, &str) {
    let background = priority.is_preemptible_background();
    let affinity = u8::from(background != node.always_on);
    (affinity, load, node.node_id.as_str())
}

/// Structured message a sister node can send over the intercom.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SisterEnvelopeKind {
    RequestReview {
        artifact_id: String,
        summary: String,
    },
    ShareArtifact {
        artifact_id: String,
        sha256: String,
    },
    ProposeHypothesis {
        topic: String,
        confidence: f64,
    },
    DelegateSubtask {
        task_id: String,
        priority: TaskPriority,
    },
    HandoffEpisode {
        episode_id: String,
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, priority: TaskPriority, status: DagNodeStatus) -> DagNode {
        DagNode {
            id: id.to_owned(),
            depends_on: Vec::new(),
            join: JoinPolicy::All,
            priority,
            required_capabilities: BTreeSet::new(),
            status,
            artifact_digest: None,
        }
    }

    #[test]
    fn validate_rejects_duplicates_and_dangling_dependencies() {
        let duplicate = TaskDag::new(vec![
            node("a", TaskPriority::P0Realtime, DagNodeStatus::Pending),
            node("a", TaskPriority::P1InteractiveTask, DagNodeStatus::Pending),
        ]);
        assert_eq!(duplicate.validate(), Err(DagError::DuplicateNodeId));

        let mut dangling = node("a", TaskPriority::P0Realtime, DagNodeStatus::Pending);
        dangling.depends_on.push("missing".to_owned());
        assert_eq!(
            TaskDag::new(vec![dangling]).validate(),
            Err(DagError::MissingDependency)
        );
    }

    #[test]
    fn ready_nodes_respect_join_policy_and_order() {
        let root = node("root", TaskPriority::P2Autonomy, DagNodeStatus::Succeeded);
        let mut all = node("all", TaskPriority::P0Realtime, DagNodeStatus::Pending);
        all.join = JoinPolicy::All;
        all.depends_on = vec!["root".to_owned()];
        let mut any = node("any", TaskPriority::P0Realtime, DagNodeStatus::Pending);
        any.join = JoinPolicy::Any;
        any.depends_on = vec!["root".to_owned(), "never".to_owned()];
        let never = node("never", TaskPriority::P3NightlyBatch, DagNodeStatus::Failed);

        let dag = TaskDag::new(vec![all, any, never, root]);
        assert!(dag.validate().is_ok());
        let ready: Vec<&str> = dag.ready_nodes().iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ready, vec!["all", "any"]);
    }

    #[test]
    fn background_work_prefers_always_on_capacity() {
        let mut task = node("task", TaskPriority::P2Autonomy, DagNodeStatus::Pending);
        task.required_capabilities.insert("compute".to_owned());
        let dag = TaskDag::new(vec![task]);

        let portal = FleetNode {
            node_id: "mac".to_owned(),
            always_on: false,
            healthy: true,
            capabilities: capability_set(&["compute"]),
            active_jobs: 0,
            max_jobs: 1,
        };
        let worker = FleetNode {
            node_id: "imac".to_owned(),
            always_on: true,
            healthy: true,
            capabilities: capability_set(&["compute"]),
            active_jobs: 0,
            max_jobs: 1,
        };

        let decision = dag.schedule_next(&[portal, worker]);
        assert_eq!(decision.assignments[0].node_id, "imac");
    }

    #[test]
    fn realtime_work_prefers_the_on_demand_portal() {
        let dag = TaskDag::new(vec![node(
            "task",
            TaskPriority::P0Realtime,
            DagNodeStatus::Pending,
        )]);
        let portal = FleetNode {
            node_id: "mac".to_owned(),
            always_on: false,
            healthy: true,
            capabilities: BTreeSet::new(),
            active_jobs: 0,
            max_jobs: 1,
        };
        let worker = FleetNode {
            node_id: "imac".to_owned(),
            always_on: true,
            healthy: true,
            capabilities: BTreeSet::new(),
            active_jobs: 0,
            max_jobs: 1,
        };

        let decision = dag.schedule_next(&[worker, portal]);
        assert_eq!(decision.assignments[0].node_id, "mac");
    }

    #[test]
    fn canonical_fleet_matches_the_declared_topology() {
        let fleet = FleetNode::canonical_fleet();
        let ids: Vec<&str> = fleet.iter().map(|node| node.node_id.as_str()).collect();
        assert_eq!(ids, vec!["agents-laptop", "imac", "6f", "tb250", "mac"]);
        assert!(fleet[..4].iter().all(|node| node.always_on));
        assert!(!fleet[4].always_on);
    }

    #[test]
    fn vocabulary_round_trips() {
        for priority in [
            TaskPriority::P0Realtime,
            TaskPriority::P1InteractiveTask,
            TaskPriority::P2Autonomy,
            TaskPriority::P3NightlyBatch,
        ] {
            assert_eq!(priority.as_str().parse::<TaskPriority>().unwrap(), priority);
        }
        for join in [JoinPolicy::All, JoinPolicy::Any] {
            assert_eq!(join.as_str().parse::<JoinPolicy>().unwrap(), join);
        }
        for status in [
            DagNodeStatus::Pending,
            DagNodeStatus::Running,
            DagNodeStatus::Succeeded,
            DagNodeStatus::Failed,
            DagNodeStatus::Cancelled,
            DagNodeStatus::Yielded,
        ] {
            assert_eq!(status.as_str().parse::<DagNodeStatus>().unwrap(), status);
        }
    }
}

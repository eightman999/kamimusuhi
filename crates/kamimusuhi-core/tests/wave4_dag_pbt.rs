//! Property checks for Wave 4b/5: DAG validation, readiness, fleet scheduling
//! and the structured sister intercom envelope.

use std::collections::{BTreeMap, BTreeSet};

use kamimusuhi_core::task_dag::{
    DagError, DagNode, DagNodeStatus, FleetNode, JoinPolicy, SisterEnvelopeKind, TaskDag,
    TaskPriority, schedule_next,
};
use proptest::prelude::*;

fn arb_priority() -> impl Strategy<Value = TaskPriority> {
    prop_oneof![
        Just(TaskPriority::P0Realtime),
        Just(TaskPriority::P1InteractiveTask),
        Just(TaskPriority::P2Autonomy),
        Just(TaskPriority::P3NightlyBatch),
    ]
}

fn arb_background_priority() -> impl Strategy<Value = TaskPriority> {
    prop_oneof![
        Just(TaskPriority::P2Autonomy),
        Just(TaskPriority::P3NightlyBatch),
    ]
}

fn arb_join() -> impl Strategy<Value = JoinPolicy> {
    prop_oneof![Just(JoinPolicy::All), Just(JoinPolicy::Any)]
}

fn arb_status() -> impl Strategy<Value = DagNodeStatus> {
    prop_oneof![
        Just(DagNodeStatus::Pending),
        Just(DagNodeStatus::Running),
        Just(DagNodeStatus::Succeeded),
        Just(DagNodeStatus::Failed),
        Just(DagNodeStatus::Cancelled),
        Just(DagNodeStatus::Yielded),
    ]
}

fn arb_capabilities() -> impl Strategy<Value = BTreeSet<String>> {
    prop::collection::vec("[a-z]{1,6}", 0..=3).prop_map(|items| items.into_iter().collect())
}

/// A DAG whose edges only point at lower-numbered nodes, so it is always
/// acyclic. The point of the readiness property is not to rediscover cycles.
fn arb_dag() -> impl Strategy<Value = TaskDag> {
    prop::collection::vec(
        (
            prop::collection::vec(0usize..8, 0..=3),
            arb_join(),
            arb_priority(),
            arb_capabilities(),
            arb_status(),
            prop::option::of("[0-9a-f]{1,8}"),
        ),
        1..8,
    )
    .prop_map(|raw| {
        let nodes = raw
            .into_iter()
            .enumerate()
            .map(
                |(
                    index,
                    (dependencies, join, priority, required_capabilities, status, artifact_digest),
                )| {
                    let mut depends_on: Vec<String> = dependencies
                        .into_iter()
                        .filter(|dependency| *dependency < index)
                        .map(|dependency| format!("n{dependency}"))
                        .collect();
                    depends_on.sort();
                    depends_on.dedup();
                    DagNode {
                        id: format!("n{index}"),
                        depends_on,
                        join,
                        priority,
                        required_capabilities,
                        status,
                        artifact_digest,
                    }
                },
            )
            .collect();
        TaskDag::new(nodes)
    })
}

fn arb_fleet() -> impl Strategy<Value = Vec<FleetNode>> {
    prop::collection::vec(
        (
            any::<bool>(),
            any::<bool>(),
            arb_capabilities(),
            0usize..=4,
            0usize..=4,
        ),
        1..6,
    )
    .prop_map(|raw| {
        raw.into_iter()
            .enumerate()
            .map(
                |(index, (always_on, healthy, capabilities, active_jobs, max_jobs))| FleetNode {
                    node_id: format!("f{index}"),
                    always_on,
                    healthy,
                    capabilities,
                    active_jobs,
                    max_jobs,
                },
            )
            .collect()
    })
}

/// A DAG with one guaranteed cycle, and no other validation failure.
fn arb_cycle_dag() -> impl Strategy<Value = TaskDag> {
    (1usize..8, arb_join(), arb_priority(), arb_capabilities()).prop_map(
        |(count, join, priority, capabilities)| {
            let nodes = (0..count)
                .map(|index| {
                    let dependency = if index == 0 { count - 1 } else { index - 1 };
                    DagNode {
                        id: format!("n{index}"),
                        depends_on: vec![format!("n{dependency}")],
                        join,
                        priority,
                        required_capabilities: capabilities.clone(),
                        status: DagNodeStatus::Pending,
                        artifact_digest: None,
                    }
                })
                .collect();
            TaskDag::new(nodes)
        },
    )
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

fn arb_envelope() -> impl Strategy<Value = SisterEnvelopeKind> {
    prop_oneof![
        ("[a-z0-9]{1,8}", "[ -~]{0,20}").prop_map(|(artifact_id, summary)| {
            SisterEnvelopeKind::RequestReview {
                artifact_id,
                summary,
            }
        }),
        ("[a-z0-9]{1,8}", "[0-9a-f]{64}").prop_map(|(artifact_id, sha256)| {
            SisterEnvelopeKind::ShareArtifact {
                artifact_id,
                sha256,
            }
        }),
        // Binary fractions keep the JSON representation exact. Arbitrary f64
        // values are still accepted by the type; the property is about the
        // envelope shape, not the serializer's float formatting.
        (
            "[ -~]{1,20}",
            (0u8..=4).prop_map(|step| f64::from(step) / 4.0)
        )
            .prop_map(
                |(topic, confidence)| SisterEnvelopeKind::ProposeHypothesis { topic, confidence },
            ),
        ("[a-z0-9]{1,8}", arb_priority()).prop_map(|(task_id, priority)| {
            SisterEnvelopeKind::DelegateSubtask { task_id, priority }
        }),
        ("[a-z0-9]{1,8}", "[ -~]{0,20}").prop_map(|(episode_id, reason)| {
            SisterEnvelopeKind::HandoffEpisode { episode_id, reason }
        }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn cycles_are_rejected(dag in arb_cycle_dag()) {
        prop_assert_eq!(dag.validate(), Err(DagError::CycleDetected));
    }

    #[test]
    fn ready_nodes_never_have_unsatisfied_dependencies(dag in arb_dag()) {
        prop_assert!(dag.validate().is_ok());

        let statuses: BTreeMap<&str, DagNodeStatus> = dag
            .nodes()
            .iter()
            .map(|node| (node.id.as_str(), node.status))
            .collect();
        let ready = dag.ready_nodes();
        let ready_ids: BTreeSet<&str> = ready.iter().map(|node| node.id.as_str()).collect();

        for node in &ready {
            prop_assert_eq!(node.status, DagNodeStatus::Pending);
            prop_assert!(
                dependencies_satisfied(node, &statuses),
                "ready node {} has unsatisfied dependencies",
                node.id
            );
        }

        // Readiness is exactly the pending nodes with satisfied dependencies,
        // and its order is the declared (priority, id) total order.
        for node in dag.nodes() {
            if node.status == DagNodeStatus::Pending && dependencies_satisfied(node, &statuses) {
                prop_assert!(ready_ids.contains(node.id.as_str()));
            }
        }
        for window in ready.windows(2) {
            prop_assert!(
                (window[0].priority, window[0].id.as_str())
                    <= (window[1].priority, window[1].id.as_str())
            );
        }
    }

    #[test]
    fn scheduling_is_deterministic(dag in arb_dag(), fleet in arb_fleet()) {
        let first = schedule_next(&dag, &fleet);
        let second = schedule_next(&dag, &fleet);
        prop_assert_eq!(&first, &second);

        // The decision is independent of the order the fleet was supplied in.
        let mut reversed = fleet;
        reversed.reverse();
        let third = schedule_next(&dag, &reversed);
        prop_assert_eq!(&first, &third);
    }

    #[test]
    fn p0_preempts_background_work_when_saturated(
        background_priority in arb_background_priority(),
        capabilities in arb_capabilities(),
        node_count in 1usize..4,
        max_jobs in 1usize..4,
        always_on in any::<bool>(),
    ) {
        let dag = TaskDag::new(vec![
            DagNode {
                id: "p0".to_owned(),
                depends_on: Vec::new(),
                join: JoinPolicy::All,
                priority: TaskPriority::P0Realtime,
                required_capabilities: capabilities.clone(),
                status: DagNodeStatus::Pending,
                artifact_digest: None,
            },
            DagNode {
                id: "background".to_owned(),
                depends_on: Vec::new(),
                join: JoinPolicy::All,
                priority: background_priority,
                required_capabilities: capabilities.clone(),
                status: DagNodeStatus::Running,
                artifact_digest: Some("sha256:00".to_owned()),
            },
        ]);
        let fleet: Vec<FleetNode> = (0..node_count)
            .map(|index| FleetNode {
                node_id: format!("f{index}"),
                always_on,
                healthy: true,
                capabilities: capabilities.clone(),
                active_jobs: max_jobs,
                max_jobs,
            })
            .collect();

        let decision = schedule_next(&dag, &fleet);
        prop_assert!(!decision.preempt_node_ids.is_empty());
        prop_assert!(decision.assignments.iter().any(|item| item.task_id == "p0"));
    }

    #[test]
    fn sister_envelopes_round_trip_through_json(envelope in arb_envelope()) {
        let json = serde_json::to_string(&envelope).unwrap();
        let decoded: SisterEnvelopeKind = serde_json::from_str(&json).unwrap();
        prop_assert_eq!(envelope, decoded);

        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        prop_assert!(value.get("kind").is_some());
    }
}

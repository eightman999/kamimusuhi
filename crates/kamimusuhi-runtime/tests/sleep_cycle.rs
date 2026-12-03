//! The sleep cycle (phase-3 W13): replay promotion through the kernel.
//!
//! Sleep is offline and deterministic: the same store state plans the same
//! consolidation groups, every promotion is a typed `Derive` proposal with
//! derivation provenance submitted through the ordinary proposal → policy →
//! kernel commit path, a covered group is never proposed again, and the cycle
//! fails closed while any other writer holds the identity lease. No model, no
//! network: the fake persona backend is only there to satisfy the config.

use std::path::Path;

use kamimusuhi_core::audit::AuditKind;
use kamimusuhi_core::continuity::ContinuityStore;
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
};
use kamimusuhi_core::ids::{EvidenceId, MemoryId, ProposalId};
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
};
use kamimusuhi_runtime::sleep::{SleepPolicyV0, plan_replay, run_sleep_cycle};
use kamimusuhi_runtime::trace::JsonlTraceSink;
use kamimusuhi_runtime::{ResourceImplementation, Runtime, RuntimeOptions};
use serde_json::{Value, json};

const SUBJECT: &str = "sleep-cycle-subject";
const OTHER_SUBJECT: &str = "other-subject";

fn init(dir: &Path) -> Runtime {
    let runtime = Runtime::init(
        dir,
        RuntimeOptions::deterministic(10),
        ResourceImplementation::FakeA,
    )
    .unwrap();
    let review = runtime.identity_status().unwrap();
    runtime.accept_identity(&review.review_token).unwrap();
    runtime
}

fn append_utterance(runtime: &Runtime, text: &str) -> EvidenceId {
    let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
    runtime
        .store()
        .append(NewEvidence {
            evidence_id,
            individual_id: runtime.individual_id(),
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::UserUtterance,
            origin_class: OriginClass::Reported,
            payload: json!({"text": text}),
            source: EvidenceSource {
                source_id: Some("sleep-cycle-fixture".to_owned()),
                source_sequence: None,
                content_digest: Some(format!("sleep-fixture-{evidence_id}")),
            },
            retention_class: RetentionClass::Standard,
        })
        .unwrap();
    evidence_id
}

/// Activate one episodic capture through the canonical kernel path, citing
/// the given evidence.
fn capture_with_evidence(
    runtime: &Runtime,
    subject: &str,
    text: &str,
    index: usize,
    evidence: EvidenceId,
) -> MemoryId {
    let writer = runtime.claim_writer().unwrap();
    let proposal_id = ProposalId::generate(runtime.ids().as_ref());
    let proposal = MutationProposal {
        proposal_id,
        individual_id: runtime.individual_id(),
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: Some(subject.to_owned()),
        candidate: json!({"text": text, "marker": index}),
        expected_head: runtime.head().unwrap().expected(),
        evidence_refs: vec![evidence],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Reported,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: format!("sleep-fixture-{proposal_id}"),
        created_at: runtime.now(),
    };
    assert!(
        runtime
            .kernel()
            .submit(&proposal)
            .unwrap()
            .receipt()
            .is_some(),
        "the fixture capture must activate"
    );
    MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .about(subject),
    )
    .unwrap()
    .into_iter()
    .find(|memory| memory.record.payload == json!({"text": text, "marker": index}))
    .map(|memory| memory.record.state_record_id)
    .expect("the just-activated capture must be retrievable")
}

/// Activate one episodic capture through the canonical kernel path.
fn capture(runtime: &Runtime, subject: &str, text: &str, index: usize) -> MemoryId {
    let evidence = append_utterance(runtime, text);
    capture_with_evidence(runtime, subject, text, index, evidence)
}

fn current_records(runtime: &Runtime, subject: &str) -> Vec<(MemoryId, String)> {
    MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .about(subject),
    )
    .unwrap()
    .into_iter()
    .map(|memory| (memory.record.state_record_id, memory.record.kind))
    .collect()
}

fn audit_kinds(runtime: &Runtime) -> Vec<(AuditKind, Value)> {
    runtime
        .store()
        .audit_events(runtime.individual_id())
        .unwrap()
        .into_iter()
        .map(|event| (event.kind, event.payload))
        .collect()
}

fn trace_kinds(dir: &Path) -> Vec<String> {
    let path = dir.join(JsonlTraceSink::FILE_NAME);
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|event| event["event_kind"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn sleep_promotes_fragmented_episodic_records_into_a_belief_through_the_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    // Two groups: the subject above the fragmentation floor, another below it.
    let mut upstream = Vec::new();
    for index in 0..4 {
        upstream.push(capture(
            &runtime,
            SUBJECT,
            &format!("記録その{index}"),
            index,
        ));
    }
    capture(&runtime, OTHER_SUBJECT, "ひとりぼっち", 99);

    let report = run_sleep_cycle(&runtime).unwrap();
    assert!(
        !report.triggers.is_empty(),
        "fragmentation and stale index must both trigger"
    );
    assert!(report.indexed_rows > 0, "the index backlog is drained");
    assert_eq!(
        report.planned_groups, 1,
        "the single lone record is never promoted alone"
    );
    assert_eq!(report.activated, 1, "the group promotes exactly one belief");
    assert_eq!(report.rejected, Vec::new());
    assert!(
        report.writer_epoch.is_some(),
        "the cycle fenced older writers"
    );

    // The promoted record is a belief whose provenance names exactly the
    // group's upstream set, persisted in the same commit as the record.
    let records = current_records(&runtime, SUBJECT);
    let belief = records
        .iter()
        .find(|(_, kind)| kind == "belief")
        .map(|(id, _)| *id)
        .expect("the consolidation must have activated a belief");
    let mut edges: Vec<MemoryId> = runtime
        .store()
        .derivations_of(belief)
        .unwrap()
        .into_iter()
        .map(|edge| edge.upstream_state_record_id)
        .collect();
    edges.sort();
    let mut expected = upstream;
    expected.sort();
    assert_eq!(edges, expected);

    // The ordinary audit trail says a belief was derived from those upstreams.
    assert!(audit_kinds(&runtime).iter().any(|(kind, payload)| {
        *kind == AuditKind::BeliefDerived
            && payload["upstream_state_record_ids"]
                .as_array()
                .is_some_and(|ids| ids.len() == 4)
    }));

    // And the cycle itself left a sleep.cycle trace event.
    assert!(
        trace_kinds(dir.path())
            .iter()
            .any(|kind| kind == "sleep.cycle")
    );
}

#[test]
fn the_same_state_always_plans_the_same_groups() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    for index in 0..5 {
        capture(&runtime, SUBJECT, &format!("決定論の記録{index}"), index);
    }
    let policy = SleepPolicyV0::default();
    let first = plan_replay(&runtime, &policy).unwrap();
    let second = plan_replay(&runtime, &policy).unwrap();
    assert!(!first.is_empty());
    assert_eq!(first, second, "planning is deterministic and idempotent");
}

#[test]
fn a_covered_group_is_never_proposed_again() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    for index in 0..3 {
        capture(&runtime, SUBJECT, &format!("冪等の記録{index}"), index);
    }

    let first = run_sleep_cycle(&runtime).unwrap();
    assert_eq!(first.activated, 1);

    // The second run re-plans the same state, finds a current belief already
    // resting on exactly the group's upstream set, and writes nothing.
    let second = run_sleep_cycle(&runtime).unwrap();
    assert!(
        second.already_consolidated >= 1,
        "the covered group must be recognized, not re-proposed: {second:?}"
    );
    assert_eq!(second.submitted, 0);
    assert_eq!(second.activated, 0);
    assert_eq!(
        current_records(&runtime, SUBJECT).len(),
        4,
        "3 captures + 1 belief"
    );
}

#[test]
fn sleep_fails_closed_while_another_writer_holds_the_lease() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    for index in 0..3 {
        capture(&runtime, SUBJECT, &format!("排他の記録{index}"), index);
    }

    // A live turn / writeback holds the exclusive identity lease: sleep is
    // not now, and the cycle must refuse rather than queue behind it.
    let _lease = runtime.try_lock_identity_exclusive().unwrap();
    assert!(run_sleep_cycle(&runtime).is_err(), "sleep must fail closed");
    drop(_lease);

    // With the lease released the same state sleeps cleanly.
    let report = run_sleep_cycle(&runtime).unwrap();
    assert_eq!(report.activated, 1);
}

#[test]
fn replay_never_rests_on_a_superseded_upstream() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    let superseded_evidence = append_utterance(&runtime, "古い方の記録");
    let superseded =
        capture_with_evidence(&runtime, SUBJECT, "古い方の記録", 0, superseded_evidence);
    let survivor = capture(&runtime, SUBJECT, "新しい方の記録", 1);

    // Correct the evidence the old record rests on. Episodic records cannot
    // be superseded by a correction proposal (the policy accepts corrections
    // only in the relationship domain), so the canonical invalidation route
    // is the lineage route: a correction evidence linked to the root, cited
    // by the next proposal, takes the rooted record out of the current view.
    let correction = EvidenceId::generate(runtime.ids().as_ref());
    runtime
        .store()
        .append_with_links(
            NewEvidence {
                evidence_id: correction,
                individual_id: runtime.individual_id(),
                session_id: None,
                turn_id: None,
                kind: EvidenceKind::UserUtterance,
                origin_class: OriginClass::Reported,
                payload: json!({"text": "訂正後の記録"}),
                source: EvidenceSource {
                    source_id: Some("sleep-cycle-fixture".to_owned()),
                    source_sequence: None,
                    content_digest: Some(format!("sleep-correction-{correction}")),
                },
                retention_class: RetentionClass::Standard,
            },
            &[kamimusuhi_core::evidence::NewEvidenceLink {
                from_evidence_id: correction,
                to_evidence_id: superseded_evidence,
                relation: kamimusuhi_core::evidence::EvidenceRelation::Corrects,
            }],
        )
        .unwrap();
    // Submitting a capture that cites the correction evidence is what runs
    // the corrected-roots invalidation inside the commit path.
    let replacement = capture_with_evidence(&runtime, SUBJECT, "訂正後の記録", 2, correction);

    let report = run_sleep_cycle(&runtime).unwrap();
    assert!(report.activated >= 1, "{report:?}");
    // Every promoted belief names only current upstreams: the superseded
    // record is in nobody's derivation edges.
    for (id, kind) in current_records(&runtime, SUBJECT) {
        if kind == "belief" {
            let upstream: Vec<MemoryId> = runtime
                .store()
                .derivations_of(id)
                .unwrap()
                .into_iter()
                .map(|edge| edge.upstream_state_record_id)
                .collect();
            assert!(!upstream.contains(&superseded));
            assert!(upstream.contains(&survivor));
            assert!(upstream.contains(&replacement));
        }
    }
}

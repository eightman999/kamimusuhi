//! The dream cycle (phase-3 W14): deterministic recombination and autonomous
//! self mutation through the kernel.
//!
//! Every dream output leaves as a typed proposal submitted through the
//! ordinary proposal → policy → kernel commit path — dream content can never
//! write canonical state directly, and the self lane is rate-limited,
//! magnitude-bounded, identity-protected and rolled back automatically when
//! the seeded continuity suite regresses. No model, no network.

use std::path::Path;

use kamimusuhi_core::audit::AuditKind;
use kamimusuhi_core::continuity::{ActivationOutcome, ContinuityStore};
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceSource, EvidenceStore, NewEvidence, RetentionClass,
};
use kamimusuhi_core::ids::{EvidenceId, MemoryId, ProposalId};
use kamimusuhi_core::memory::{MemoryQuery, MemoryRepository};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
};
use kamimusuhi_core::self_model::SelfMutationPolicyV1;
use kamimusuhi_runtime::dream::{
    DreamPolicyV0, plan_dreams, run_dream_cycle, run_dream_cycle_with,
};
use kamimusuhi_runtime::trace::JsonlTraceSink;
use kamimusuhi_runtime::{ResourceImplementation, Runtime, RuntimeOptions};
use serde_json::{Value, json};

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

/// One internally generated reflection evidence record, citable by self
/// proposals (the self policy rejects external evidence).
fn narrate_reflection(runtime: &Runtime, payload: Value) -> EvidenceId {
    let evidence_id = EvidenceId::generate(runtime.ids().as_ref());
    runtime
        .store()
        .append(NewEvidence {
            evidence_id,
            individual_id: runtime.individual_id(),
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::Reflection,
            origin_class: OriginClass::Inferred,
            payload,
            source: EvidenceSource {
                source_id: Some("dream-fixture".to_owned()),
                source_sequence: None,
                content_digest: Some(format!("dream-fixture-{evidence_id}")),
            },
            retention_class: RetentionClass::Standard,
        })
        .unwrap();
    evidence_id
}

/// Activate one episodic capture through the canonical kernel path.
fn capture(runtime: &Runtime, subject: &str, text: &str, index: usize) -> MemoryId {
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
                source_id: Some("dream-fixture".to_owned()),
                source_sequence: None,
                content_digest: Some(format!("dream-fixture-{evidence_id}")),
            },
            retention_class: RetentionClass::Standard,
        })
        .unwrap();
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
        evidence_refs: vec![evidence_id],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Reported,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: format!("dream-fixture-{proposal_id}"),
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
    current_records(runtime, subject)
        .into_iter()
        .find(|(_, payload)| payload == &json!({"text": text, "marker": index}))
        .map(|(id, _)| id)
        .expect("the just-activated capture must be retrievable")
}

/// Activate one autonomous self `Fact` through the canonical kernel path (the
/// same lane a dream uses), citing internal reflection evidence. A repeat seed
/// of the same (field, key) supersedes the current value, exactly like a dream
/// revision would.
fn seed_self_value(runtime: &Runtime, field: &str, key: Option<&str>, value: Value) -> MemoryId {
    let reflection = narrate_reflection(
        runtime,
        json!({"event": "dream-fixture-self", "field": field, "key": key}),
    );
    let key_json = key.map(|k| json!(k)).unwrap_or(json!(null));
    let prior = current_self_records(runtime)
        .into_iter()
        .find(|(_, candidate)| candidate["field"] == json!(field) && candidate["key"] == key_json);
    let writer = runtime.claim_writer().unwrap();
    let proposal_id = ProposalId::generate(runtime.ids().as_ref());
    // The declared magnitude must equal what the policy recomputes against the
    // current value: the leaf count for a first entry, the structural distance
    // for a revision. The prior lookup yields whole candidate payloads, so the
    // declared value is nested under `value`.
    let magnitude = kamimusuhi_core::self_model::change_magnitude(
        prior.as_ref().map(|(_, payload)| &payload["value"]),
        &value,
    );
    let candidate = json!({
        "schema": "self_model/v1",
        "field": field,
        "key": key,
        "value": value,
        "magnitude": magnitude,
        "internal_generated": true,
        "origin": "dream",
        "rollback": false,
        "reason": "dream-cycle fixture seed",
    });
    let proposal = MutationProposal {
        proposal_id,
        individual_id: runtime.individual_id(),
        domain: MutationDomain::SelfModel,
        // The first entry is a plain fact; a repeat seed supersedes the
        // current value, and only a correction may supersede — exactly like a
        // dream revision.
        operation: if prior.is_some() {
            MutationOperation::Correction
        } else {
            MutationOperation::Fact
        },
        subject_key: None,
        candidate,
        expected_head: runtime.head().unwrap().expected(),
        evidence_refs: vec![reflection],
        supersedes: prior.as_ref().map(|(id, _)| *id),
        derivation: None,
        origin_class: OriginClass::Inferred,
        requested_by: writer,
        policy_version: SelfMutationPolicyV1::VERSION,
        idempotency_key: format!("dream-fixture-self-{proposal_id}"),
        created_at: runtime.now(),
    };
    let outcome = runtime.kernel().submit(&proposal).unwrap();
    assert!(
        outcome.receipt().is_some(),
        "the fixture self seed {field}/{key:?}={value} must activate: {outcome:?}"
    );
    current_self_records(runtime)
        .into_iter()
        .find(|(_, candidate)| candidate["field"] == json!(field) && candidate["key"] == key_json)
        .map(|(id, _)| id)
        .expect("the just-activated self record must be retrievable")
}

fn current_records(runtime: &Runtime, subject: &str) -> Vec<(MemoryId, Value)> {
    MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id())
            .in_domain(MutationDomain::Episodic)
            .about(subject),
    )
    .unwrap()
    .into_iter()
    .map(|memory| (memory.record.state_record_id, memory.record.payload))
    .collect()
}

fn current_self_records(runtime: &Runtime) -> Vec<(MemoryId, Value)> {
    MemoryRepository::retrieve(
        runtime.store(),
        &MemoryQuery::current(runtime.individual_id()).in_domain(MutationDomain::SelfModel),
    )
    .unwrap()
    .into_iter()
    .map(|memory| (memory.record.state_record_id, memory.record.payload))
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

/// Two episodes that share most tokens and differ in one: low prediction
/// error, so the recombination is an update and routes to a memory belief.
fn seed_update_pair(runtime: &Runtime) -> (MemoryId, MemoryId) {
    (
        capture(runtime, "garden", "the garden was quiet in the morning", 1),
        capture(runtime, "garden", "the garden was quiet in the evening", 2),
    )
}

/// Two episodes that disagree on most tokens while sharing one: high
/// prediction error, so the recombination differentiates and the surfaced
/// contradiction tokens drive the self lane.
fn seed_contradiction_pair(runtime: &Runtime) -> (MemoryId, MemoryId) {
    (
        capture(runtime, "mood", "quiet mornings are calm", 1),
        capture(runtime, "mood", "loud nights are restless", 2),
    )
}

#[test]
fn dream_recombination_activates_labelled_beliefs_through_the_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    seed_update_pair(&runtime);
    seed_update_pair(&runtime);

    let report = run_dream_cycle(&runtime).unwrap();
    assert_eq!(report.hypotheses, 2, "two disjoint pairs are planned");
    assert_eq!(report.memory_dreams, 2, "low-error recombinations route");
    assert_eq!(report.memory_activated, 2, "both beliefs activate");
    assert_eq!(report.rejected, Vec::new());
    assert!(
        report.writer_epoch.is_some(),
        "the cycle fenced older writers"
    );

    // Every activated dream belief is a derived record carrying the permanent
    // internal-generation label, with derivation edges naming its pair.
    let records = current_records(&runtime, "garden");
    let beliefs: Vec<_> = records
        .iter()
        .filter(|(_, payload)| payload["internal_generated"] == json!(true))
        .collect();
    assert_eq!(
        beliefs.len(),
        2,
        "both dream beliefs are labelled: {records:?}"
    );
    for (id, payload) in &beliefs {
        assert_eq!(payload["origin_class"], json!("dream"));
        assert_eq!(payload["via"], json!("dream"));
        let edges = runtime.store().derivations_of(*id).unwrap();
        assert_eq!(edges.len(), 2, "a dream recombination cites its pair");
    }

    // The ordinary audit trail says a belief was derived.
    assert!(
        audit_kinds(&runtime)
            .iter()
            .any(|(kind, _)| *kind == AuditKind::BeliefDerived)
    );

    // And the cycle left a dream.cycle trace event.
    assert!(
        trace_kinds(dir.path())
            .iter()
            .any(|kind| kind == "dream.cycle")
    );
}

#[test]
fn the_same_state_always_plans_the_same_dreams() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    seed_update_pair(&runtime);

    let policy = DreamPolicyV0::default();
    let first = plan_dreams(&runtime, &policy).unwrap();
    let second = plan_dreams(&runtime, &policy).unwrap();
    assert!(!first.is_empty());
    assert_eq!(first, second, "planning is deterministic");
    assert_eq!(
        first[0].hypothesis.verdict,
        kamimusuhi_core::dream::ConsistencyVerdict::Supported,
        "a low-error recombination verifies"
    );
    assert_eq!(
        first[0].hypothesis.route,
        kamimusuhi_core::dream::DreamRoute::Memory
    );
}

#[test]
fn dream_output_cannot_become_raw_canonical_state() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    let writer = runtime.claim_writer().unwrap();

    let build = |operation, origin, version, labelled: bool| {
        let proposal_id = ProposalId::generate(runtime.ids().as_ref());
        let mut candidate = json!({"text": "dreamt content"});
        if labelled {
            candidate["internal_generated"] = json!(true);
            candidate["origin_class"] = json!("dream");
            candidate["via"] = json!("dream");
        }
        MutationProposal {
            proposal_id,
            individual_id: runtime.individual_id(),
            domain: MutationDomain::Episodic,
            operation,
            subject_key: None,
            candidate,
            expected_head: runtime.head().unwrap().expected(),
            evidence_refs: match operation {
                MutationOperation::Derive => Vec::new(),
                _ => vec![narrate_reflection(&runtime, json!({"event": "t"}))],
            },
            supersedes: None,
            derivation: None,
            origin_class: origin,
            requested_by: writer,
            policy_version: version,
            idempotency_key: format!("dream-failclosed-{proposal_id}"),
            created_at: runtime.now(),
        }
    };

    // A dream-labelled capture under the baseline policy version is refused:
    // internal generation never passes for observed experience.
    let outcome = runtime
        .kernel()
        .submit(&build(
            MutationOperation::Capture,
            OriginClass::Dream,
            MutationPolicyV0::VERSION,
            true,
        ))
        .unwrap();
    assert!(matches!(outcome, ActivationOutcome::Rejected(_)));
    if let ActivationOutcome::Rejected(decision) = outcome {
        assert_eq!(decision.reason_code.as_str(), "POLICY_VERSION_MISMATCH");
    }
    // Under the dream lane version, dream content may still only ever become
    // a derived belief — never a capture of something that happened.
    let outcome = runtime
        .kernel()
        .submit(&build(
            MutationOperation::Capture,
            OriginClass::Dream,
            SelfMutationPolicyV1::VERSION,
            true,
        ))
        .unwrap();
    if let ActivationOutcome::Rejected(decision) = outcome {
        assert_eq!(decision.reason_code.as_str(), "UNSUPPORTED_OPERATION");
    } else {
        panic!("a dream capture must be rejected");
    }

    // And a derive proposal without the permanent label is malformed — the
    // kernel refuses it before any policy runs.
    let mut derivationless = build(
        MutationOperation::Derive,
        OriginClass::Dream,
        SelfMutationPolicyV1::VERSION,
        false,
    );
    derivationless.derivation = Some(kamimusuhi_core::belief::DerivationProvenance {
        rule: kamimusuhi_core::belief::DerivationRule::Recombination,
        upstream_state_record_ids: Vec::new(),
    });
    let error = runtime.kernel().submit(&derivationless).unwrap_err();
    assert!(
        error.to_string().contains("at least one upstream"),
        "an unlabelled dream derive must be refused: {error}"
    );

    // Nothing was written: the episodic domain still holds zero records.
    assert!(current_records(&runtime, "garden").is_empty());
    assert!(current_records(&runtime, "mood").is_empty());

    // The ordinary path is unaffected by the policy switch: a plain capture
    // still activates under the baseline version.
    capture(&runtime, "garden", "an ordinary observed capture", 7);
}

#[test]
fn a_dream_never_reproposes_its_own_recombination() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    seed_update_pair(&runtime);

    let first = run_dream_cycle(&runtime).unwrap();
    assert_eq!(first.memory_activated, 1, "{first:?}");

    // The second cycle re-plans the same pair, but the planner sees the
    // current belief already deriving from it and skips it: no re-proposal,
    // no duplicate record — the store's own structure is the firewall.
    let second = run_dream_cycle(&runtime).unwrap();
    assert_eq!(second.already_dreamt, 1, "{second:?}");
    assert_eq!(second.memory_submitted, 0);
    assert_eq!(second.memory_activated, 0);
    assert_eq!(second.rejected, Vec::new());
    assert_eq!(
        current_records(&runtime, "garden").len(),
        3,
        "2 captures + exactly 1 dream belief"
    );
}

#[test]
fn a_regressing_self_revision_is_rolled_back_automatically() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    // A declared value the dream lane will find contradicted...
    seed_self_value(
        &runtime,
        "values",
        None,
        json!(["honesty", "restless nights"]),
    );
    // ...and the contradiction pair whose recombination surfaces the tokens.
    seed_contradiction_pair(&runtime);

    let report = run_dream_cycle(&runtime).unwrap();
    assert_eq!(report.memory_dreams, 0, "the contradiction differentiates");
    assert_eq!(report.self_revisions_planned, 1, "{report:?}");
    assert_eq!(report.self_activated, 1, "{report:?}");
    assert_eq!(
        report.continuity_regressions, 1,
        "removing an asserted value must regress the seeded suite"
    );
    assert_eq!(report.self_rollbacks, 1, "the regression is undone");

    // The self model is back to its prior value: the current record is the
    // rollback correction itself.
    let self_records = current_self_records(&runtime);
    assert_eq!(self_records.len(), 1, "{self_records:?}");
    let (_, rollback_record) = &self_records[0];
    assert_eq!(rollback_record["rollback"], json!(true));
    assert_eq!(
        rollback_record["value"],
        json!(["honesty", "restless nights"]),
        "the prior value was restored: {self_records:?}"
    );

    // Every application is audited, and the rollback is audited as such.
    let audits = audit_kinds(&runtime);
    assert_eq!(
        audits
            .iter()
            .filter(|(kind, _)| *kind == AuditKind::SelfMutationApplied)
            .count(),
        3, // the fixture seed + the revision + the rollback application
        "every self application leaves an audit: {audits:?}"
    );
    assert!(
        audits
            .iter()
            .any(|(kind, _)| *kind == AuditKind::SelfMutationRolledBack),
        "the rollback is audited"
    );
}

#[test]
fn a_revision_the_seeded_suite_does_not_pin_sticks() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    // One declared value the dream lane will find contradicted...
    seed_self_value(
        &runtime,
        "values",
        None,
        json!(["restless nights", "early runs"]),
    );
    // ...and the contradiction pair whose recombination surfaces the tokens.
    seed_contradiction_pair(&runtime);

    // This policy pins no assertions in the seeded scenario, so the revision
    // cannot regress it: the revision sticks and no rollback is proposed.
    let policy = DreamPolicyV0 {
        identity_assertions: 0,
        value_assertions: 0,
        ..DreamPolicyV0::default()
    };
    let report = run_dream_cycle_with(&runtime, &policy).unwrap();
    assert_eq!(report.memory_dreams, 0, "the contradiction differentiates");
    assert_eq!(report.self_revisions_planned, 1);
    assert_eq!(report.self_activated, 1);
    assert_eq!(
        report.continuity_regressions, 0,
        "nothing pinned, nothing regressed: {report:?}"
    );
    assert_eq!(report.self_rollbacks, 0);

    // The contradicted item was removed; the rest of the value stays.
    let self_records = current_self_records(&runtime);
    assert_eq!(self_records.len(), 1, "{self_records:?}");
    let (_, revised) = &self_records[0];
    assert_eq!(revised["value"], json!(["early runs"]));
    assert_eq!(revised["rollback"], json!(false));
}

#[test]
fn the_self_lane_is_rate_limited_by_the_kernel() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = init(dir.path());
    seed_contradiction_pair(&runtime);
    // Two applications already sit inside the window: the policy allows two,
    // so the dream's revision is the third and must be refused.
    seed_self_value(&runtime, "values", Some("wake"), json!(["early runs"]));
    seed_self_value(
        &runtime,
        "values",
        Some("wake"),
        json!(["early runs", "restless nights"]),
    );

    let report = run_dream_cycle(&runtime).unwrap();
    assert_eq!(report.self_submitted, 1);
    assert_eq!(report.self_activated, 0);
    assert_eq!(report.self_rollbacks, 0);
    assert!(
        report
            .rejected
            .iter()
            .any(|(_, reason)| reason == "SELF_RATE_LIMITED"),
        "the third application in the window is rate-limited: {report:?}"
    );
    // The declared value is untouched: the current record is still the second
    // fixture seed, which the rejected revision would have superseded.
    let self_records = current_self_records(&runtime);
    assert_eq!(self_records.len(), 1, "{self_records:?}");
    assert_eq!(
        self_records[0].1["value"],
        json!(["early runs", "restless nights"])
    );
}

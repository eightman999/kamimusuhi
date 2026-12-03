//! W10: retention and deletion enforcement (audit A04).
//!
//! These tests pin the parts the phase-3 plan makes acceptance criteria:
//!
//! - every [`RetentionClass`] has a deterministic window and an inclusive
//!   boundary;
//! - a deletion closes over derived/duplicate evidence, invalidates derived
//!   state and purges the derived full-text index;
//! - deletion only happens through an `episodic.expire` proposal accepted by
//!   the mutation policy and applied inside the activation transaction;
//! - the surviving canonical evidence can rebuild the derived views, and a
//!   deleted record can never support a new fact.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{BOOT_A, INDIVIDUAL, NODE, ROOT_COMMIT, TempDb};
use kamimusuhi_core::audit::AuditKind;
use kamimusuhi_core::continuity::{
    ActivationOutcome, ContinuityKernel, ContinuityStore, NewIndividual, WriterIdentity,
};
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceLookup, EvidenceRelation, EvidenceSource, EvidenceStore, NewEvidence,
    NewEvidenceLink, RetentionClass,
};
use kamimusuhi_core::ids::{
    BootId, CommitId, EvidenceId, IndividualId, MemoryId, NodeId, ProposalId,
};
use kamimusuhi_core::memory::{LifecycleState, MemoryQuery, MemoryRepository};
use kamimusuhi_core::mutation::{
    MutationDomain, MutationOperation, MutationPolicyV0, MutationProposal, OriginClass,
    ProposalAttribution, ReasonCode,
};
use kamimusuhi_core::retention::{
    EvidenceDeletion, RetentionDecision, RetentionPolicyV0, RetentionReason,
};
use kamimusuhi_core::time::{Clock, UtcTimestamp};
use kamimusuhi_store_sqlite::{SqliteStore, StoreConfig};
use kamimusuhi_testkit::{FixedClock, FixedIdGenerator};

type Kernel = ContinuityKernel<SqliteStore, MutationPolicyV0, Arc<FixedClock>>;

fn setup() -> (TempDb, Arc<FixedClock>, Kernel, WriterIdentity) {
    let db = TempDb::new();
    let clock = Arc::new(FixedClock::baseline());
    let store = SqliteStore::open(
        &db.path,
        &StoreConfig::default(),
        clock.clone(),
        Arc::new(FixedIdGenerator::new(1)),
    )
    .unwrap();
    let bootstrap = store
        .create_individual(NewIndividual {
            individual_id: INDIVIDUAL,
            root_commit_id: ROOT_COMMIT,
            node_id: NODE,
            boot_id: BOOT_A,
        })
        .unwrap();
    let kernel = ContinuityKernel::new(store, MutationPolicyV0, clock.clone());
    (db, clock, kernel, bootstrap.writer)
}

fn append(
    store: &SqliteStore,
    id: u128,
    kind: EvidenceKind,
    origin: OriginClass,
    class: RetentionClass,
    text: &str,
) -> EvidenceId {
    let evidence_id = EvidenceId::from_u128(id);
    store
        .append(NewEvidence {
            evidence_id,
            individual_id: INDIVIDUAL,
            session_id: None,
            turn_id: None,
            kind,
            origin_class: origin,
            payload: serde_json::json!({ "text": text }),
            source: EvidenceSource {
                source_id: Some("retention-test".to_owned()),
                source_sequence: Some(id as u64),
                content_digest: None,
            },
            retention_class: class,
        })
        .unwrap();
    evidence_id
}

fn append_derived(
    store: &SqliteStore,
    id: u128,
    from: EvidenceId,
    kind: EvidenceKind,
    class: RetentionClass,
    text: &str,
) -> EvidenceId {
    let evidence_id = EvidenceId::from_u128(id);
    store
        .append_with_links(
            NewEvidence {
                evidence_id,
                individual_id: INDIVIDUAL,
                session_id: None,
                turn_id: None,
                kind,
                origin_class: OriginClass::Inferred,
                payload: serde_json::json!({ "text": text }),
                source: EvidenceSource {
                    source_id: Some("retention-test".to_owned()),
                    source_sequence: Some(id as u64),
                    content_digest: None,
                },
                retention_class: class,
            },
            &[NewEvidenceLink {
                from_evidence_id: evidence_id,
                to_evidence_id: from,
                relation: EvidenceRelation::DerivedFrom,
            }],
        )
        .unwrap();
    evidence_id
}

fn retention_proposal(
    plan: &kamimusuhi_core::retention::RetentionPlan,
    store: &SqliteStore,
    proposal_id: u128,
    key: &str,
    writer: WriterIdentity,
) -> MutationProposal {
    let head = store.load_head(INDIVIDUAL).unwrap();
    MutationProposal::for_retention(
        &plan.decision,
        ProposalAttribution {
            proposal_id: ProposalId::from_u128(proposal_id),
            individual_id: INDIVIDUAL,
            expected_head: head.expected(),
            requested_by: writer,
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: key.to_owned(),
            created_at: head.updated_at,
        },
    )
    .unwrap()
}

#[test]
fn boundary_is_inclusive_for_each_retention_class() {
    for class in [
        RetentionClass::Ephemeral,
        RetentionClass::Standard,
        RetentionClass::Sensitive,
    ] {
        let window = RetentionPolicyV0::DEFAULT
            .window_millis(class)
            .expect("default policy defines a window for every class");
        assert!(window > 0);
        let (_db, clock, kernel, _writer) = setup();
        let store = kernel.store();
        let created_at = clock.now_utc();
        let id = append(
            store,
            0xE1,
            EvidenceKind::UserUtterance,
            OriginClass::Reported,
            class,
            "boundary",
        );

        clock.advance(Duration::from_millis(window - 1));
        let before = store.plan_retention(INDIVIDUAL, class).unwrap();
        assert!(
            before.is_empty(),
            "{class} must not expire one millisecond early"
        );

        clock.advance(Duration::from_millis(1));
        let at_boundary = store.plan_retention(INDIVIDUAL, class).unwrap();
        assert_eq!(
            at_boundary.decision.targets,
            vec![id],
            "{class} expires at exactly one window"
        );
        assert_eq!(at_boundary.decision.closure, vec![id]);
        assert_eq!(at_boundary.decision.reason, RetentionReason::TtlExpired);
        assert_eq!(
            at_boundary.decision.cutoff, created_at,
            "the cutoff at the boundary is the record's own created_at"
        );

        // A second plan at the same instant is byte-for-byte the same decision.
        let again = store.plan_retention(INDIVIDUAL, class).unwrap();
        assert_eq!(at_boundary, again);
    }
}

#[test]
fn enforcement_closes_over_lineage_and_leaves_derived_views_rebuildable() {
    let (_db, clock, kernel, writer) = setup();
    let store = kernel.store();

    // E1 is due (ephemeral); E2 and E3 are ordinary records created later but
    // derived from it. E4 is unrelated and must survive untouched.
    let root = append(
        store,
        0xE1,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Ephemeral,
        "secret original",
    );
    let echo = append_derived(
        store,
        0xE2,
        root,
        EvidenceKind::AgentUtterance,
        RetentionClass::Standard,
        "echo of secret original",
    );
    let summary = append_derived(
        store,
        0xE3,
        echo,
        EvidenceKind::Summary,
        RetentionClass::Standard,
        "summary of echo",
    );
    let survivor = append(
        store,
        0xE4,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Standard,
        "keep this memory",
    );

    // Index the standard utterances: E2 and E4 become searchable, E1 is
    // ephemeral and deliberately never enters the index.
    store.utterance_index_sync(100).unwrap();
    let before = store
        .utterance_index_search(INDIVIDUAL, "retention-test", "secret", 10)
        .unwrap();
    assert!(before.iter().any(|hit| hit.record.evidence_id == echo));

    // Two derived state records: one rooted in E2 (must be invalidated), one
    // rooted in E4 (must stay current).
    let head = store.load_head(INDIVIDUAL).unwrap();
    let proposal_in_head = writer;
    let _ = head;
    let capture_echo = MutationProposal {
        proposal_id: ProposalId::from_u128(0xF1),
        individual_id: INDIVIDUAL,
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: None,
        candidate: serde_json::json!({ "note": "echo episode" }),
        expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
        evidence_refs: vec![echo],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Observed,
        requested_by: proposal_in_head,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: "capture-echo".to_owned(),
        created_at: store.load_head(INDIVIDUAL).unwrap().updated_at,
    };
    let echo_outcome = kernel.submit(&capture_echo).unwrap();
    let echo_receipt = *echo_outcome.receipt().unwrap();

    let capture_survivor = MutationProposal {
        proposal_id: ProposalId::from_u128(0xF2),
        individual_id: INDIVIDUAL,
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: None,
        candidate: serde_json::json!({ "note": "survivor episode" }),
        expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
        evidence_refs: vec![survivor],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Observed,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: "capture-survivor".to_owned(),
        created_at: store.load_head(INDIVIDUAL).unwrap().updated_at,
    };
    let survivor_outcome = kernel.submit(&capture_survivor).unwrap();
    assert!(matches!(survivor_outcome, ActivationOutcome::Activated(_)));

    let mut query = MemoryQuery::current(INDIVIDUAL);
    query.include_non_current = true;
    query.limit = Some(10);
    let states = store.retrieve(&query).unwrap();
    let echo_state = states
        .iter()
        .map(|m| m.record.clone())
        .find(|r| r.evidence_refs.contains(&echo))
        .expect("state record rooted in derived evidence");
    let survivor_state = states
        .iter()
        .map(|m| m.record.clone())
        .find(|r| r.evidence_refs.contains(&survivor))
        .expect("state record rooted in surviving evidence");

    // Advance to the ephemeral boundary and plan.
    clock.advance(Duration::from_millis(
        RetentionPolicyV0::DEFAULT
            .window_millis(RetentionClass::Ephemeral)
            .unwrap(),
    ));
    let plan = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    assert_eq!(plan.decision.targets, vec![root]);
    assert_eq!(plan.decision.closure, vec![root, echo, summary]);
    assert_eq!(plan.state_records_at_risk, vec![echo_state.state_record_id]);
    assert!(
        plan.lineage_receipts_at_risk
            .contains(&echo_receipt.receipt_id)
    );

    let proposal = retention_proposal(&plan, store, 0xF3, "retention-1", writer);
    let outcome = kernel.submit(&proposal).unwrap();
    let retention_receipt = match outcome {
        ActivationOutcome::Activated(receipt) => receipt,
        other => panic!("retention must activate, got {other:?}"),
    };

    // Content is gone; the rows and lineage remain for the audit trail.
    for id in [root, echo, summary] {
        let record = store.get(id).unwrap().expect("tombstone row remains");
        assert!(
            record.payload.get("text").is_none(),
            "deleted text must not survive in {id}"
        );
        assert_eq!(record.payload["retention_deleted"], serde_json::json!(true));
        assert_eq!(record.retention_class, RetentionClass::Ephemeral);
        assert!(store.facts(&[id]).unwrap().get(id).unwrap().deleted);
    }
    let survivor_record = store.get(survivor).unwrap().unwrap();
    assert_eq!(survivor_record.payload["text"], "keep this memory");

    // Ledger: one row per deleted record, each tied to the enforcing receipt.
    let deletions = store.evidence_deletions(INDIVIDUAL).unwrap();
    assert_eq!(deletions.len(), 3);
    assert_eq!(
        deletions.iter().map(|d| d.evidence_id).collect::<Vec<_>>(),
        vec![root, echo, summary]
    );
    for deletion in &deletions {
        assert_eq!(deletion.proposal_id, proposal.proposal_id);
        assert_eq!(deletion.commit_id, retention_receipt.commit_id);
        assert_eq!(deletion.receipt_id, retention_receipt.receipt_id);
    }
    assert_eq!(
        store.evidence_deletion(root).unwrap().unwrap(),
        EvidenceDeletion {
            evidence_id: root,
            individual_id: INDIVIDUAL,
            retention_class: RetentionClass::Ephemeral,
            reason: RetentionReason::TtlExpired,
            is_target: true,
            origin_targets: Vec::new(),
            proposal_id: proposal.proposal_id,
            commit_id: retention_receipt.commit_id,
            receipt_id: retention_receipt.receipt_id,
            deleted_at: clock.now_utc(),
        }
    );
    let derived_deletion = store.evidence_deletion(summary).unwrap().unwrap();
    assert!(!derived_deletion.is_target);
    assert_eq!(derived_deletion.origin_targets, vec![root]);

    // Derived state citing deleted evidence is invalidated and scrubbed; the
    // survivor is untouched and can support a fresh derivation.
    let invalidated = store
        .get_state_record(echo_state.state_record_id)
        .unwrap()
        .unwrap();
    assert_eq!(invalidated.lifecycle_state, LifecycleState::Invalidated);
    assert_eq!(
        invalidated.payload["retention_deleted"],
        serde_json::json!(true)
    );
    assert!(invalidated.payload.get("note").is_none());
    let kept = store
        .get_state_record(survivor_state.state_record_id)
        .unwrap()
        .unwrap();
    assert_eq!(kept.lifecycle_state, LifecycleState::Active);
    assert_eq!(kept.payload["note"], "survivor episode");

    // Audit trail: what, why, and under which lineage receipt.
    let audit = kernel
        .store()
        .audit_events(INDIVIDUAL)
        .unwrap()
        .into_iter()
        .find(|event| event.kind == AuditKind::RetentionEnforced)
        .expect("retention audit event");
    assert_eq!(audit.proposal_id, Some(proposal.proposal_id));
    assert_eq!(audit.commit_id, Some(retention_receipt.commit_id));
    assert_eq!(audit.payload["reason"], "ttl_expired");
    assert_eq!(
        audit.payload["deleted_evidence"],
        serde_json::json!([root, echo, summary])
    );
    assert_eq!(
        audit.payload["invalidated_state_records"],
        serde_json::json!([echo_state.state_record_id])
    );
    assert!(
        audit.payload["lineage_receipts"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(echo_receipt.receipt_id))
    );
    assert_eq!(
        audit.payload["deletion_receipt_id"],
        serde_json::json!(retention_receipt.receipt_id)
    );

    // The derived index was purged and a full rebuild from surviving evidence
    // does not resurrect deleted text, while the survivor remains searchable.
    assert!(
        store
            .utterance_index_search(INDIVIDUAL, "retention-test", "secret", 10)
            .unwrap()
            .is_empty()
    );
    let rebuilt = store.utterance_index_rebuild().unwrap();
    assert!(!rebuilt.pending);
    assert!(
        store
            .utterance_index_search(INDIVIDUAL, "retention-test", "secret", 10)
            .unwrap()
            .is_empty(),
        "rebuild must not re-index tombstoned evidence"
    );
    let hits = store
        .utterance_index_search(INDIVIDUAL, "retention-test", "keep", 10)
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].record.evidence_id, survivor);

    // A deleted record cannot become support for a new fact.
    let forged = MutationProposal {
        proposal_id: ProposalId::from_u128(0xF9),
        individual_id: INDIVIDUAL,
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: None,
        candidate: serde_json::json!({ "note": "resurrect" }),
        expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
        evidence_refs: vec![summary],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Observed,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: "resurrect".to_owned(),
        created_at: clock.now_utc(),
    };
    match kernel.submit(&forged).unwrap() {
        ActivationOutcome::Rejected(decision) => {
            assert_eq!(decision.reason_code, ReasonCode::EvidenceDeleted);
        }
        other => panic!("deleted evidence must be refused, got {other:?}"),
    }

    // The surviving canonical evidence still supports a new derived record.
    let fresh = MutationProposal {
        proposal_id: ProposalId::from_u128(0xFA),
        individual_id: INDIVIDUAL,
        domain: MutationDomain::Episodic,
        operation: MutationOperation::Capture,
        subject_key: None,
        candidate: serde_json::json!({ "note": "rebuilt from survivor" }),
        expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
        evidence_refs: vec![survivor],
        supersedes: None,
        derivation: None,
        origin_class: OriginClass::Observed,
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: "fresh-from-survivor".to_owned(),
        created_at: clock.now_utc(),
    };
    assert!(matches!(
        kernel.submit(&fresh).unwrap(),
        ActivationOutcome::Activated(_)
    ));
}

#[test]
fn forged_cutoff_and_class_are_rejected_by_the_policy() {
    let (_db, clock, kernel, writer) = setup();
    let store = kernel.store();
    let root = append(
        store,
        0xE1,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Ephemeral,
        "secret",
    );
    clock.advance(Duration::from_millis(
        RetentionPolicyV0::DEFAULT
            .window_millis(RetentionClass::Standard)
            .unwrap(),
    ));
    let plan = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    assert_eq!(plan.decision.targets, vec![root]);

    let mut later_cutoff = plan.decision.clone();
    later_cutoff.cutoff = clock.now_utc();
    let proposal = MutationProposal::for_retention(
        &later_cutoff,
        ProposalAttribution {
            proposal_id: ProposalId::from_u128(0xF1),
            individual_id: INDIVIDUAL,
            expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
            requested_by: writer,
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: "later-cutoff".to_owned(),
            created_at: clock.now_utc(),
        },
    )
    .unwrap();
    match kernel.submit(&proposal).unwrap() {
        ActivationOutcome::Rejected(decision) => {
            assert_eq!(decision.reason_code, ReasonCode::RetentionNotDue);
        }
        other => panic!("a cutoff later than the policy must be refused, got {other:?}"),
    }

    let mut wrong_class = plan.decision.clone();
    wrong_class.retention_class = RetentionClass::Standard;
    wrong_class.cutoff = RetentionPolicyV0::DEFAULT
        .cutoff(RetentionClass::Standard, clock.now_utc())
        .unwrap();
    let proposal = MutationProposal::for_retention(
        &wrong_class,
        ProposalAttribution {
            proposal_id: ProposalId::from_u128(0xF2),
            individual_id: INDIVIDUAL,
            expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
            requested_by: writer,
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: "wrong-class".to_owned(),
            created_at: clock.now_utc(),
        },
    )
    .unwrap();
    match kernel.submit(&proposal).unwrap() {
        ActivationOutcome::Rejected(decision) => {
            assert_eq!(decision.reason_code, ReasonCode::RetentionClassMismatch);
        }
        other => panic!("a class mismatch must be refused, got {other:?}"),
    }
}

#[test]
fn activation_rejects_a_closure_that_missed_a_live_descendant() {
    let (_db, clock, kernel, writer) = setup();
    let store = kernel.store();
    let root = append(
        store,
        0xE1,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Ephemeral,
        "secret",
    );
    let echo = append_derived(
        store,
        0xE2,
        root,
        EvidenceKind::AgentUtterance,
        RetentionClass::Standard,
        "echo",
    );
    clock.advance(Duration::from_millis(
        RetentionPolicyV0::DEFAULT
            .window_millis(RetentionClass::Ephemeral)
            .unwrap(),
    ));
    let plan = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    assert_eq!(plan.decision.closure, vec![root, echo]);

    // The policy cannot see the descendant graph beyond its cited closure, so
    // this truncated decision passes policy and must be caught under the write
    // lock by re-deriving the live closure.
    let mut truncated = plan.decision.clone();
    truncated.closure = vec![root];
    let proposal = MutationProposal::for_retention(
        &truncated,
        ProposalAttribution {
            proposal_id: ProposalId::from_u128(0xF1),
            individual_id: INDIVIDUAL,
            expected_head: store.load_head(INDIVIDUAL).unwrap().expected(),
            requested_by: writer,
            policy_version: MutationPolicyV0::VERSION,
            idempotency_key: "truncated".to_owned(),
            created_at: clock.now_utc(),
        },
    )
    .unwrap();
    match kernel.submit(&proposal).unwrap() {
        ActivationOutcome::Rejected(decision) => {
            assert_eq!(decision.reason_code, ReasonCode::RetentionClosureMismatch);
        }
        other => panic!("a truncated closure must be refused, got {other:?}"),
    }

    // Nothing was tombstoned by the rejected attempt.
    assert!(
        store
            .get(root)
            .unwrap()
            .unwrap()
            .payload
            .get("text")
            .is_some()
    );
    assert!(store.evidence_deletions(INDIVIDUAL).unwrap().is_empty());
}

#[test]
fn retention_decision_fingerprint_is_stable() {
    let (_db, clock, kernel, writer) = setup();
    let store = kernel.store();
    append(
        store,
        0xE1,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Ephemeral,
        "secret",
    );
    clock.advance(Duration::from_millis(
        RetentionPolicyV0::DEFAULT
            .window_millis(RetentionClass::Ephemeral)
            .unwrap(),
    ));
    let plan = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    let head = store.load_head(INDIVIDUAL).unwrap();
    let attribution = |proposal_id: u128, key: &str| ProposalAttribution {
        proposal_id: ProposalId::from_u128(proposal_id),
        individual_id: INDIVIDUAL,
        expected_head: head.expected(),
        requested_by: writer,
        policy_version: MutationPolicyV0::VERSION,
        idempotency_key: key.to_owned(),
        created_at: UtcTimestamp::from_unix_millis(1),
    };
    let a = MutationProposal::for_retention(&plan.decision, attribution(0xF1, "a")).unwrap();
    let b = MutationProposal::for_retention(&plan.decision, attribution(0xF2, "b")).unwrap();
    assert_eq!(a.payload_fingerprint(), b.payload_fingerprint());
    assert_eq!(a.operation, MutationOperation::Expire);
    assert_eq!(a.domain, MutationDomain::Episodic);
}

#[test]
fn expired_targets_are_dropped_from_the_next_plan() {
    let (_db, clock, kernel, writer) = setup();
    let store = kernel.store();
    let root = append(
        store,
        0xE1,
        EvidenceKind::UserUtterance,
        OriginClass::Reported,
        RetentionClass::Ephemeral,
        "secret",
    );
    clock.advance(Duration::from_millis(
        RetentionPolicyV0::DEFAULT
            .window_millis(RetentionClass::Ephemeral)
            .unwrap(),
    ));
    let plan = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    let proposal = retention_proposal(&plan, store, 0xF1, "once", writer);
    assert!(matches!(
        kernel.submit(&proposal).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let second = store
        .plan_retention(INDIVIDUAL, RetentionClass::Ephemeral)
        .unwrap();
    assert!(second.is_empty(), "a deleted record is not due twice");
    assert_eq!(
        kernel.store().load_head(INDIVIDUAL).unwrap().generation.0,
        1
    );
    let _ = root;
}

/// A compile-time check that the test file keeps the public retention surface
/// coherent: decisions can be parsed from their proposal candidate.
#[test]
fn decision_round_trips_through_the_proposal_candidate() {
    let decision = RetentionDecision {
        retention_class: RetentionClass::Sensitive,
        reason: RetentionReason::TtlExpired,
        cutoff: UtcTimestamp::from_unix_millis(10),
        targets: vec![EvidenceId::from_u128(1)],
        closure: vec![EvidenceId::from_u128(1), EvidenceId::from_u128(2)],
    };
    let encoded = serde_json::to_value(&decision).unwrap();
    let decoded: RetentionDecision = serde_json::from_value(encoded).unwrap();
    assert_eq!(decoded, decision);
    assert!(decision.is_well_formed());

    let policy = RetentionPolicyV0 {
        ephemeral_max_age_millis: Some(0),
        standard_max_age_millis: None,
        sensitive_max_age_millis: Some(1),
    };
    assert_eq!(
        policy.window_millis(RetentionClass::Ephemeral),
        None,
        "zero is a disabled window, not a delete-everything window"
    );
    assert_eq!(policy.window_millis(RetentionClass::Sensitive), Some(1));
    assert!(!policy.is_due(
        RetentionClass::Standard,
        UtcTimestamp::from_unix_millis(0),
        UtcTimestamp::from_unix_millis(1_000_000)
    ));
}

// Keep the imports used by every test above honest when one case is edited.
#[allow(dead_code)]
fn _type_anchors(
    _: IndividualId,
    _: NodeId,
    _: BootId,
    _: CommitId,
    _: MemoryId,
    _: MutationPolicyV0,
) {
}

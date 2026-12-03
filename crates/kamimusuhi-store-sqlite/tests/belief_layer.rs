//! The belief layer (phase-3 W12): Claim → Belief dependency graph.
//!
//! A claim is canonical state grounded in evidence lineage; a belief is
//! canonical state derived from other state. The distinction is structural:
//! a derive proposal carries `DerivationProvenance`, its durable record is
//! `kind = "belief"`, and its edges live in `state_derivations`. What derives
//! from an upstream record leaves the current view with it — never silent
//! divergence. Every write here goes through the ordinary proposal → policy →
//! kernel commit path.

mod common;

use common::*;
use kamimusuhi_core::audit::AuditKind;
use kamimusuhi_core::belief::{BeliefGraph, DerivationRule, NodeKind};
use kamimusuhi_core::continuity::{ActivationOutcome, ContinuityStore};
use kamimusuhi_core::evidence::{
    EvidenceKind, EvidenceRelation, EvidenceSource, EvidenceStore, NewEvidence, NewEvidenceLink,
    RetentionClass,
};
use kamimusuhi_core::ids::{EvidenceId, MemoryId};
use kamimusuhi_core::memory::{LifecycleState, MemoryQuery, MemoryRepository, StateLookup};
use kamimusuhi_core::mutation::{MutationOperation, MutationProposal, OriginClass, ReasonCode};
use kamimusuhi_store_sqlite::SqliteStore;

const CORRECTION: EvidenceId = EvidenceId::from_u128(0xE2);
const FRESH_UTTERANCE: EvidenceId = EvidenceId::from_u128(0xE3);
const SECOND_UTTERANCE: EvidenceId = EvidenceId::from_u128(0xE4);
const SUBJECT: &str = "user-fixture";

fn assert_activated(kernel: &Kernel, proposal: &MutationProposal) {
    assert!(
        matches!(
            kernel.submit(proposal).unwrap(),
            ActivationOutcome::Activated(_)
        ),
        "expected {} to activate",
        proposal.proposal_id
    );
}

/// The single current state record about the fixture subject (valid while
/// only the claim exists).
fn current_record(store: &SqliteStore) -> MemoryId {
    let records = store
        .retrieve(&MemoryQuery::current(INDIVIDUAL).about(SUBJECT))
        .unwrap();
    assert_eq!(records.len(), 1, "expected exactly one current record");
    records[0].record.state_record_id
}

/// The state record of the most recent activated derivation, read from the
/// belief audit trail.
fn latest_derived_belief(store: &SqliteStore) -> MemoryId {
    let payload = store
        .audit_events(INDIVIDUAL)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == AuditKind::BeliefDerived)
        .last()
        .expect("a BeliefDerived audit event")
        .payload;
    serde_json::from_value(payload["belief_state_record_id"].clone()).unwrap()
}

/// All current records about the fixture subject, as (id, kind) pairs.
fn current_records(store: &SqliteStore) -> Vec<(MemoryId, String)> {
    store
        .retrieve(&MemoryQuery::current(INDIVIDUAL).about(SUBJECT))
        .unwrap()
        .into_iter()
        .map(|m| (m.record.state_record_id, m.record.kind))
        .collect()
}

fn lifecycle_of(store: &SqliteStore, id: MemoryId) -> LifecycleState {
    store
        .state_facts(id)
        .unwrap()
        .expect("record should exist")
        .lifecycle_state
}

fn audit_payloads(store: &SqliteStore, kind: AuditKind) -> Vec<serde_json::Value> {
    store
        .audit_events(INDIVIDUAL)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

fn derivation_row_count(path: &std::path::Path) -> i64 {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.query_row("SELECT COUNT(*) FROM state_derivations", [], |r| r.get(0))
        .unwrap()
}

/// Append a replacement-evidence pair (a Correction evidence and a fresh user
/// utterance). Without a `Corrects` link, only the explicit `supersedes`
/// target leaves the current view.
fn append_correction_evidence(store: &SqliteStore, corrects_root: Option<EvidenceId>) {
    store
        .append(NewEvidence {
            evidence_id: CORRECTION,
            individual_id: INDIVIDUAL,
            session_id: None,
            turn_id: None,
            kind: EvidenceKind::Correction,
            origin_class: OriginClass::Reported,
            payload: serde_json::json!({ "text": "実はほうじ茶ではなかった" }),
            source: EvidenceSource::default(),
            retention_class: RetentionClass::Standard,
        })
        .unwrap();
    if let Some(root) = corrects_root {
        store
            .link(NewEvidenceLink {
                from_evidence_id: CORRECTION,
                to_evidence_id: root,
                relation: EvidenceRelation::Corrects,
            })
            .unwrap();
    }
    store
        .append(user_utterance(FRESH_UTTERANCE, "訂正: 抹茶が好き"))
        .unwrap();
}

/// A Correction proposal replacing `target` with new content.
fn correction_proposal(
    proposal_id: u128,
    expected_head: kamimusuhi_core::continuity::ExpectedHead,
    writer: kamimusuhi_core::continuity::WriterIdentity,
    target: MemoryId,
    evidence: Vec<EvidenceId>,
) -> MutationProposal {
    let mut proposal = relationship_fact(proposal_id, expected_head, writer, "抹茶");
    proposal.operation = MutationOperation::Correction;
    proposal.supersedes = Some(target);
    proposal.evidence_refs = evidence;
    proposal
}

#[test]
fn a_derived_belief_is_persisted_with_edges_and_audit() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            101,
            head.expected(),
            boot.writer,
            DerivationRule::Abstraction,
            vec![claim],
        ),
    );
    let belief = latest_derived_belief(kernel.store());
    assert_ne!(belief, claim);

    // The belief is canonical state of its own, but typed apart from a claim:
    // it cites no evidence and its derivation edges are durable.
    let current = current_records(kernel.store());
    assert!(current.contains(&(belief, "belief".to_owned())));
    assert!(current.contains(&(claim, "fact".to_owned())));

    let edges = kernel.store().derivations_of(belief).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].derived_state_record_id, belief);
    assert_eq!(edges[0].upstream_state_record_id, claim);
    assert_eq!(edges[0].rule, DerivationRule::Abstraction);

    let payloads = audit_payloads(kernel.store(), AuditKind::BeliefDerived);
    assert_eq!(payloads.len(), 1);
    assert_eq!(
        payloads[0]["rule"], "abstraction",
        "audit must name the derivation rule"
    );
    assert_eq!(
        serde_json::from_value::<Vec<MemoryId>>(payloads[0]["upstream_state_record_ids"].clone())
            .unwrap(),
        vec![claim]
    );
}

#[test]
fn a_belief_may_derive_from_another_belief() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            101,
            head.expected(),
            boot.writer,
            DerivationRule::Inference,
            vec![claim],
        ),
    );
    let belief1 = latest_derived_belief(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            102,
            head.expected(),
            boot.writer,
            DerivationRule::Consolidation,
            vec![belief1],
        ),
    );
    let belief2 = latest_derived_belief(kernel.store());

    let edges = kernel.store().derivations_of(belief2).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].upstream_state_record_id, belief1);
    // The whole chain stays grounded: belief2 is two hops from the claim.
    assert_eq!(
        kernel.store().downstream_beliefs(&[claim]).unwrap(),
        vec![belief1, belief2]
    );
}

#[test]
fn derive_citing_an_unknown_record_is_rejected_without_partial_rows() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    let before = row_counts(&db.path);
    let before_derivations = derivation_row_count(&db.path);

    let ghost = MemoryId::from_u128(0xDEAD);
    let proposal = derive_belief(
        100,
        boot.head.expected(),
        boot.writer,
        DerivationRule::Inference,
        vec![ghost],
    );
    let ActivationOutcome::Rejected(decision) = kernel.submit(&proposal).unwrap() else {
        panic!("expected rejection");
    };
    assert_eq!(decision.reason_code, ReasonCode::BeliefOrphan);

    // No state record, no derivation edge, no head movement.
    assert_eq!(kernel.store().load_head(INDIVIDUAL).unwrap(), boot.head);
    assert_eq!(row_counts(&db.path).state_records, before.state_records);
    assert_eq!(derivation_row_count(&db.path), before_derivations);
}

#[test]
fn derive_citing_a_superseded_upstream_is_rejected() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    // Replace the claim with a correction, then try to derive from the old one.
    append_correction_evidence(kernel.store(), None);
    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &correction_proposal(
            101,
            head.expected(),
            boot.writer,
            claim,
            vec![CORRECTION, FRESH_UTTERANCE],
        ),
    );
    assert_eq!(
        lifecycle_of(kernel.store(), claim),
        LifecycleState::Superseded
    );

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    let ActivationOutcome::Rejected(decision) = kernel
        .submit(&derive_belief(
            102,
            head.expected(),
            boot.writer,
            DerivationRule::Inference,
            vec![claim],
        ))
        .unwrap()
    else {
        panic!("expected rejection of a derive from a superseded record");
    };
    assert_eq!(decision.reason_code, ReasonCode::BeliefOrphan);
}

#[test]
fn superseding_an_upstream_invalidates_its_whole_belief_closure() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            101,
            head.expected(),
            boot.writer,
            DerivationRule::Inference,
            vec![claim],
        ),
    );
    let belief1 = latest_derived_belief(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            102,
            head.expected(),
            boot.writer,
            DerivationRule::Consolidation,
            vec![belief1],
        ),
    );
    let belief2 = latest_derived_belief(kernel.store());

    // Supersede the root claim: everything derived from it leaves the current
    // view in the same commit.
    append_correction_evidence(kernel.store(), None);
    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &correction_proposal(
            103,
            head.expected(),
            boot.writer,
            claim,
            vec![CORRECTION, FRESH_UTTERANCE],
        ),
    );

    assert_eq!(
        lifecycle_of(kernel.store(), claim),
        LifecycleState::Superseded
    );
    assert_eq!(
        lifecycle_of(kernel.store(), belief1),
        LifecycleState::Invalidated
    );
    assert_eq!(
        lifecycle_of(kernel.store(), belief2),
        LifecycleState::Invalidated
    );
    // Only the replacement record is left standing; the claim and both derived
    // beliefs left the current view.
    let current = current_records(kernel.store());
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].1, "fact");
    assert_ne!(current[0].0, claim);
    assert_ne!(current[0].0, belief1);
    assert_ne!(current[0].0, belief2);

    // The propagation is audited, never silent.
    let payloads = audit_payloads(kernel.store(), AuditKind::StateSuperseded);
    let belief_payloads: Vec<_> = payloads
        .iter()
        .filter(|p| p["reason"] == "upstream_state_superseded")
        .collect();
    assert_eq!(belief_payloads.len(), 1);
    assert_eq!(
        serde_json::from_value::<Vec<MemoryId>>(
            belief_payloads[0]["invalidated_belief_state_record_ids"].clone()
        )
        .unwrap(),
        vec![belief1, belief2]
    );
}

#[test]
fn correcting_supporting_evidence_invalidates_the_belief_too() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            101,
            head.expected(),
            boot.writer,
            DerivationRule::Inference,
            vec![claim],
        ),
    );
    let belief = latest_derived_belief(kernel.store());

    // Correct the evidence the claim rests on. The claim is invalidated, and
    // the belief derived from it must not stay standing either.
    append_correction_evidence(kernel.store(), Some(EVIDENCE));
    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &correction_proposal(
            102,
            head.expected(),
            boot.writer,
            claim,
            vec![CORRECTION, FRESH_UTTERANCE],
        ),
    );

    // The corrected source takes the claim (its explicit target) and the
    // belief derived from it out of the current view; the belief is
    // invalidated, not superseded — it was never replaced, its grounding
    // left.
    assert_eq!(
        lifecycle_of(kernel.store(), claim),
        LifecycleState::Superseded
    );
    assert_eq!(
        lifecycle_of(kernel.store(), belief),
        LifecycleState::Invalidated
    );
    let current = current_records(kernel.store());
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].1, "fact");
    assert_ne!(current[0].0, belief);
}

#[test]
fn derivations_persist_across_restart() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim = current_record(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            101,
            head.expected(),
            boot.writer,
            DerivationRule::Inference,
            vec![claim],
        ),
    );
    let belief = latest_derived_belief(kernel.store());

    // A restarted process (different ID sequence) reads the same graph.
    let reopened = open(&db.path, 2);
    let edges = reopened.derivations_of(belief).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].derived_state_record_id, belief);
    assert_eq!(edges[0].upstream_state_record_id, claim);
    assert_eq!(edges[0].rule, DerivationRule::Inference);
    assert_eq!(reopened.downstream_beliefs(&[claim]).unwrap(), vec![belief]);

    // The graph layer reads the same durable edges as a claim/belief DAG.
    let mut graph = BeliefGraph::new();
    graph.insert_claim(claim).unwrap();
    graph
        .insert_belief(belief, DerivationRule::Inference, vec![claim])
        .unwrap();
    assert_eq!(
        graph.get(belief),
        Some(NodeKind::Belief {
            rule: DerivationRule::Inference
        })
    );
}

#[test]
fn downstream_beliefs_returns_the_transitive_diamond_closure() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);

    // Two distinct claims about the fixture subject, resting on distinct
    // utterances so both stay active.
    assert_activated(
        &kernel,
        &relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶"),
    );
    let claim1 = current_record(kernel.store());
    kernel
        .store()
        .append(user_utterance(SECOND_UTTERANCE, "玄米茶も好き"))
        .unwrap();
    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    let mut second_fact = relationship_fact(101, head.expected(), boot.writer, "玄米茶");
    second_fact.evidence_refs = vec![SECOND_UTTERANCE];
    assert_activated(&kernel, &second_fact);

    let current = current_records(kernel.store());
    assert_eq!(current.len(), 2);
    let claim2 = current
        .iter()
        .map(|(id, _)| *id)
        .find(|id| *id != claim1)
        .unwrap();

    // Diamond: 3 derives from both, 4 derives from 3.
    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            102,
            head.expected(),
            boot.writer,
            DerivationRule::Consolidation,
            vec![claim1, claim2],
        ),
    );
    let belief3 = latest_derived_belief(kernel.store());

    let head = kernel.store().load_head(INDIVIDUAL).unwrap();
    assert_activated(
        &kernel,
        &derive_belief(
            103,
            head.expected(),
            boot.writer,
            DerivationRule::Abstraction,
            vec![belief3],
        ),
    );
    let belief4 = latest_derived_belief(kernel.store());

    assert_eq!(
        kernel.store().downstream_beliefs(&[claim1]).unwrap(),
        vec![belief3, belief4],
        "the transitive closure crosses both diamond arms"
    );
    assert_eq!(
        kernel.store().downstream_beliefs(&[claim2]).unwrap(),
        vec![belief3, belief4]
    );
    assert_eq!(
        kernel.store().downstream_beliefs(&[belief4]).unwrap(),
        Vec::<MemoryId>::new()
    );
}

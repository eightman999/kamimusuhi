//! Phase-3 W15: writer handoff, stale-write quarantine and lineage rejoin.
//!
//! The split-brain story in three layers:
//! 1. a gracefully released epoch stays fenced (`activate` refuses) until a
//!    fresh claim advances the epoch;
//! 2. two writers that both prepared against the same predecessor can never
//!    both activate: the loser's write is durably quarantined, not dropped;
//! 3. after a partition, a replica adopts the remote lineage: its own fork is
//!    quarantined, the remote fork is imported payload-free and the head ends
//!    at the remote tip under an epoch that fences every cached writer.

mod common;

use std::str::FromStr;

use common::*;
use kamimusuhi_core::audit::AuditKind;
use kamimusuhi_core::belief::{DerivationProvenance, DerivationRule};
use kamimusuhi_core::continuity::{
    ActivationOutcome, ContinuityError, ContinuityStore, Generation, NewIndividual, WriterEpoch,
};
use kamimusuhi_core::ids::{BootId, MemoryId, NodeId};
use kamimusuhi_core::lineage::{LineageError, LineageRelation, compare_lineage};
use kamimusuhi_core::mutation::{Disposition, ReasonCode};
use rusqlite::params;

const NODE_R: NodeId = NodeId::from_u128(0x1E);
const BOOT_R: BootId = BootId::from_u128(0x1B2);

/// A graceful handover: the released epoch is fenced from `activate` even
/// though the numeric epoch has not moved, and a fresh claim restores access.
#[test]
fn t_w15_release_fences_the_epoch_until_a_fresh_claim() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);
    let store = kernel.store();
    let p1 = relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶");
    assert!(matches!(
        kernel.submit(&p1).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    // Release, then try to write with the released identity: kept, not lost.
    // The policy cannot see a release, so this exercises the store's fence
    // inside `activate`.
    store.release_writer_epoch(INDIVIDUAL, boot.writer).unwrap();
    let head = store.load_head(INDIVIDUAL).unwrap();
    let p2 = relationship_fact(101, head.expected(), boot.writer, "玄米茶");
    let ActivationOutcome::Rejected(decision) = kernel.submit(&p2).unwrap() else {
        panic!("the released epoch must be fenced");
    };
    assert_eq!(decision.disposition, Disposition::Quarantine);
    assert_eq!(decision.reason_code, ReasonCode::StaleWriterEpoch);
    let quarantined = store.quarantined_proposals(INDIVIDUAL).unwrap();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(quarantined[0].0.proposal_id, p2.proposal_id);
    assert_eq!(quarantined[0].1.reason_code, ReasonCode::StaleWriterEpoch);

    // Both the release and the quarantine are on the audit ledger.
    let kinds: Vec<AuditKind> = store
        .audit_events(INDIVIDUAL)
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert!(kinds.contains(&AuditKind::WriterEpochReleased));
    assert!(kinds.contains(&AuditKind::StaleWriteQuarantined));

    // A fresh claim is required and then writing works again.
    let fresh = store.claim_writer_epoch(INDIVIDUAL, NODE, BOOT_B).unwrap();
    assert!(fresh.writer_epoch > boot.writer.writer_epoch);
    let head = store.load_head(INDIVIDUAL).unwrap();
    let p3 = relationship_fact(102, head.expected(), fresh, "麦茶");
    assert!(matches!(
        kernel.submit(&p3).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    // Releasing an identity that no longer holds the head epoch is refused.
    assert!(store.release_writer_epoch(INDIVIDUAL, boot.writer).is_err());
}

/// Split-brain reproduction: writer A and writer B both prepare a mutation
/// against the same predecessor. Writer B takes over the epoch, activates its
/// prepared write, and writer A's equally prepared write loses exclusively:
/// durably quarantined with its decision, leaving the lineage un-forked.
#[test]
fn t_w15_two_concurrent_activations_are_exclusive() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);
    let store = kernel.store();

    // Both writers prepare against the same predecessor before either writes.
    let p1 = relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶");
    let takeover = store.claim_writer_epoch(INDIVIDUAL, NODE, BOOT_B).unwrap();
    let p2 = relationship_fact(101, boot.head.expected(), takeover, "玄米茶");

    // Exactly one of the two prepared writes wins.
    assert!(matches!(
        kernel.submit(&p2).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let ActivationOutcome::Rejected(decision) = kernel.submit(&p1).unwrap() else {
        panic!("the losing concurrent activation must not fork the lineage");
    };
    assert_eq!(decision.reason_code, ReasonCode::StaleWriterEpoch);
    assert_eq!(decision.disposition, Disposition::Quarantine);

    // The lineage did not fork: one accepted write on top of the root.
    assert_eq!(store.commits(INDIVIDUAL).unwrap().len(), 2);
    assert_eq!(
        store.load_head(INDIVIDUAL).unwrap().generation,
        Generation(1)
    );
    assert_eq!(store.quarantined_proposals(INDIVIDUAL).unwrap().len(), 1);
}

/// Partition-rejoin recovery: two replicas fork from the same root, both keep
/// writing, and the behind replica adopts the remote lineage. Its fork is
/// quarantined, the remote fork is imported and the head ends at the remote
/// tip under an epoch that fences every cached writer.
#[test]
fn t_w15_partition_rejoin_adopts_the_remote_lineage() {
    let local_db = TempDb::new();
    let remote_db = TempDb::new();

    // Both replicas mint the same individual (shared root commit), then
    // partition and keep writing on their own.
    let local = open(&local_db.path, 1);
    let remote = open(&remote_db.path, 2);
    let local_boot = bootstrap(&local, BOOT_A);
    let remote_boot = {
        let boot = remote
            .create_individual(NewIndividual {
                individual_id: INDIVIDUAL,
                root_commit_id: ROOT_COMMIT,
                node_id: NODE_R,
                boot_id: BOOT_R,
            })
            .unwrap();
        append_fixture_utterance(&remote);
        boot
    };

    // Local fork: one accepted fact. Remote fork: another accepted fact.
    let remote_kernel = kernel(remote);
    let kernel = kernel(local);
    let local = kernel.store();
    let remote = remote_kernel.store();
    let a1 = relationship_fact(
        0x1A00,
        local_boot.head.expected(),
        local_boot.writer,
        "ほうじ茶",
    );
    let r1 = relationship_fact(
        0x1B00,
        remote_boot.head.expected(),
        remote_boot.writer,
        "煎茶",
    );
    assert!(matches!(
        remote_kernel.submit(&r1).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    assert!(matches!(
        kernel.submit(&a1).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    // The export is the lineage receipt bundle that crosses the partition.
    let export = remote.export_lineage(INDIVIDUAL).unwrap();
    assert!(matches!(
        compare_lineage(&local.commits(INDIVIDUAL).unwrap(), &export.commits),
        LineageRelation::Split(_)
    ));

    // The local fork's one accepted record is the quarantine candidate.
    let fork_record = active_state_records(&local_db.path)[0];

    let adoption = local.adopt_lineage(&export).unwrap();
    assert_eq!(
        adoption.adopted_head.commit_id,
        remote.load_head(INDIVIDUAL).unwrap().commit_id
    );
    assert_eq!(adoption.adopted_head.generation, Generation(1));
    // Equal epochs: the bump by one fences both cached writers.
    assert_eq!(adoption.adopted_writer_epoch, WriterEpoch(2));
    assert_eq!(adoption.quarantined_state_record_ids, vec![fork_record]);
    assert!(adoption.restored_state_record_ids.is_empty());
    assert_eq!(adoption.adopted_commits, 1);

    // The chain agrees with the remote replica root for root.
    assert_eq!(
        local.commits(INDIVIDUAL).unwrap(),
        remote.commits(INDIVIDUAL).unwrap()
    );

    // The local fork's rows are gone; its state record stays, quarantined and
    // re-attributed to the fork base. The remote fork's rows are imported.
    let counts = row_counts(&local_db.path);
    assert_eq!(counts.commits, 2);
    assert_eq!(counts.proposals, 1);
    assert_eq!(counts.decisions, 1);
    assert_eq!(counts.receipts, 1);
    assert_eq!(counts.state_records, 1);
    assert_eq!(counts.head_generation, 1);
    {
        let conn = rusqlite::Connection::open(&local_db.path).unwrap();
        let (lifecycle, created): (String, String) = conn
            .query_row(
                "SELECT lifecycle_state, created_commit_id FROM state_records
                 WHERE state_record_id = ?1",
                params![fork_record.to_string()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(lifecycle, "superseded");
        assert_eq!(created, ROOT_COMMIT.to_string());
    }

    // The stale-write quarantine is separate from the fork quarantine: the
    // fork's accepted proposals were deleted, not quarantined.
    assert!(local.quarantined_proposals(INDIVIDUAL).unwrap().is_empty());

    // The cached writer (epoch 1) is fenced and must claim afresh: its stale
    // write is quarantined, then a fresh claim restores access.
    let head = local.load_head(INDIVIDUAL).unwrap();
    let stale = relationship_fact(0x1A01, head.expected(), local_boot.writer, "玄米茶");
    let ActivationOutcome::Rejected(rejection) = kernel.submit(&stale).unwrap() else {
        panic!("the rejoining writer must be fenced until it claims afresh");
    };
    assert_eq!(rejection.reason_code, ReasonCode::StaleWriterEpoch);
    assert_eq!(rejection.disposition, Disposition::Quarantine);

    let fresh = local.claim_writer_epoch(INDIVIDUAL, NODE, BOOT_A).unwrap();
    assert!(fresh.writer_epoch > adoption.adopted_writer_epoch);
    let head = local.load_head(INDIVIDUAL).unwrap();
    let recovered = relationship_fact(0x1A02, head.expected(), fresh, "麦茶");
    assert!(matches!(
        kernel.submit(&recovered).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    // The adoption is on the ledger.
    assert!(
        local
            .audit_events(INDIVIDUAL)
            .unwrap()
            .iter()
            .any(|event| event.kind == AuditKind::LineageAdopted)
    );
}

/// The v11 `derivation_json` column round-trips a derive proposal through an
/// export → adopt cycle, so the payload fingerprint stays faithful.
#[test]
fn t_w15_derivation_round_trips_through_export_and_adopt() {
    let source_db = TempDb::new();
    let target_db = TempDb::new();
    let source = open(&source_db.path, 1);
    let target = open(&target_db.path, 2);
    let boot = bootstrap(&source, BOOT_A);
    target
        .create_individual(NewIndividual {
            individual_id: INDIVIDUAL,
            root_commit_id: ROOT_COMMIT,
            node_id: NODE_R,
            boot_id: BOOT_R,
        })
        .unwrap();
    append_fixture_utterance(&target);

    let kernel = kernel(source);
    let source = kernel.store();
    let p1 = relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶");
    assert!(matches!(
        kernel.submit(&p1).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let upstream = active_state_records(&source_db.path);
    assert_eq!(upstream.len(), 1);

    let head = source.load_head(INDIVIDUAL).unwrap();
    let p2 = derive_belief(
        101,
        head.expected(),
        boot.writer,
        DerivationRule::Inference,
        upstream.clone(),
    );
    assert!(matches!(
        kernel.submit(&p2).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    let export = source.export_lineage(INDIVIDUAL).unwrap();
    assert_eq!(
        export.proposals[1].derivation,
        Some(DerivationProvenance {
            rule: DerivationRule::Inference,
            upstream_state_record_ids: upstream,
        })
    );
    assert!(matches!(
        compare_lineage(&target.commits(INDIVIDUAL).unwrap(), &export.commits),
        LineageRelation::RemoteAhead { .. }
    ));

    let adoption = target.adopt_lineage(&export).unwrap();
    assert_eq!(adoption.adopted_commits, 2);
    assert!(adoption.quarantined_state_record_ids.is_empty());
    // The adopted chain and its paper trail equal the export; only the head's
    // writer epoch differs (the adopt bumped it to fence cached writers).
    let adopted = target.export_lineage(INDIVIDUAL).unwrap();
    assert_eq!(adopted.commits, export.commits);
    assert_eq!(adopted.proposals, export.proposals);
    assert_eq!(adopted.decisions, export.decisions);
    assert_eq!(adopted.receipts, export.receipts);
}

/// A pre-v11 proposal row (no `derivation_json`) still exports: the
/// derivation is reconstructed from the durable graph edges, id order.
#[test]
fn t_w15_pre_v11_derivation_falls_back_to_the_graph() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);
    let store = kernel.store();

    let p1 = relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶");
    assert!(matches!(
        kernel.submit(&p1).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let head = store.load_head(INDIVIDUAL).unwrap();
    let p2 = relationship_fact(101, head.expected(), boot.writer, "玄米茶");
    assert!(matches!(
        kernel.submit(&p2).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let head = store.load_head(INDIVIDUAL).unwrap();
    let upstream = active_state_records(&db.path);
    let p3 = derive_belief(
        102,
        head.expected(),
        boot.writer,
        DerivationRule::Inference,
        upstream.clone(),
    );
    assert!(matches!(
        kernel.submit(&p3).unwrap(),
        ActivationOutcome::Activated(_)
    ));

    // Erase the stored provenance to simulate a pre-v11 row.
    let conn = rusqlite::Connection::open(&db.path).unwrap();
    conn.execute(
        "UPDATE mutation_proposals SET derivation_json = NULL WHERE proposal_id = ?1",
        params![p3.proposal_id.to_string()],
    )
    .unwrap();
    drop(conn);

    let export = store.export_lineage(INDIVIDUAL).unwrap();
    let derivation = export.proposals[2].derivation.clone().unwrap();
    assert_eq!(derivation.rule, DerivationRule::Inference);
    // The graph fallback returns the upstreams in id order.
    let mut expected = upstream;
    expected.sort();
    let mut got = derivation.upstream_state_record_ids.clone();
    got.sort();
    assert_eq!(got, expected);
}

/// Rejoin refusals fail closed: identical, local-ahead and unrelated lineages
/// change nothing.
#[test]
fn t_w15_rejoin_refuses_unadoptable_relations() {
    let db = TempDb::new();
    let store = open(&db.path, 1);
    let boot = bootstrap(&store, BOOT_A);
    let kernel = kernel(store);
    let store = kernel.store();
    let p1 = relationship_fact(100, boot.head.expected(), boot.writer, "ほうじ茶");
    assert!(matches!(
        kernel.submit(&p1).unwrap(),
        ActivationOutcome::Activated(_)
    ));
    let before = row_counts(&db.path);
    let head_before = store.load_head(INDIVIDUAL).unwrap();

    // Local-ahead: the remote chain is a strict prefix of the local chain.
    let remote = open(&TempDb::new().path, 2);
    remote
        .create_individual(NewIndividual {
            individual_id: INDIVIDUAL,
            root_commit_id: ROOT_COMMIT,
            node_id: NODE_R,
            boot_id: BOOT_R,
        })
        .unwrap();
    let local_ahead_export = remote.export_lineage(INDIVIDUAL).unwrap();

    // Identical: the store's own export is its own lineage.
    let identical_export = store.export_lineage(INDIVIDUAL).unwrap();

    // Unrelated: a different root commit is not rejoinable at all.
    let stranger = open(&TempDb::new().path, 3);
    stranger
        .create_individual(NewIndividual {
            individual_id: INDIVIDUAL,
            root_commit_id: kamimusuhi_core::ids::CommitId::from_u128(0x99),
            node_id: NODE_R,
            boot_id: BOOT_R,
        })
        .unwrap();
    let unrelated_export = stranger.export_lineage(INDIVIDUAL).unwrap();

    for (export, expected) in [
        (&local_ahead_export, "local ahead"),
        (&identical_export, "identical"),
        (&unrelated_export, "unrelated"),
    ] {
        let err = store.adopt_lineage(export).unwrap_err();
        let ContinuityError::Lineage(LineageError::NotAdoptable { relation }) = err else {
            panic!("expected NotAdoptable, got {err:?}");
        };
        assert!(relation.starts_with(expected), "relation was {relation}");
    }

    // Nothing moved.
    assert_eq!(row_counts(&db.path), before);
    assert_eq!(store.load_head(INDIVIDUAL).unwrap(), head_before);
    assert!(store.quarantined_proposals(INDIVIDUAL).unwrap().is_empty());
}

// -- helpers ---------------------------------------------------------------

/// The active state records of a store on disk, oldest id first.
fn active_state_records(path: &std::path::Path) -> Vec<MemoryId> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT state_record_id FROM state_records
             WHERE lifecycle_state = 'active' ORDER BY state_record_id",
        )
        .unwrap();
    let ids = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    ids.into_iter()
        .map(|id| MemoryId::from_str(&id).unwrap())
        .collect()
}
